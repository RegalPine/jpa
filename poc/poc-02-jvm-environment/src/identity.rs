//! JVM 实例身份模型（JPA-02-002 §8.3）与 PID 复用实验（§5.4 第 3 项、§7.6）。
//!
//! 规范口径：PID **只能作为定位句柄**，不能作为实例身份。
//! 本模块把身份定义成五元组，并用「真实启停的短生命周期 JVM」证明：
//! 即使两次运行的 PID 相同（内核复用 PID），实例身份也不会相同。

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use uuid::Uuid;

use crate::capability::{excerpt, CapabilityState, ProbeValue, UnavailableReason};
use crate::env::run;

/// JVM 实例身份五元组（§8.3）。
#[derive(Debug, Clone, Serialize)]
pub struct JvmInstanceIdentity {
    pub jvm_instance_id: String,
    pub host_id: String,
    pub host_id_state: CapabilityState,
    pub pid: u32,
    pub process_start_time: ProbeValue<String>,
    /// 毫秒级启动时刻（epoch ms）。`ps -o lstart` 只有秒级精度，同秒启动的两个实例
    /// 字符串完全相同，必须由 JVM 侧高精度来源补上——这是本轮实测出的关键教训。
    pub start_time_ms: ProbeValue<i64>,
    /// `start_time_ms` 的不确定半宽（ms）。`VM.uptime` 是相对量，反推绝对启动时刻时
    /// 必然吃进 jcmd 的往返延迟，因此该值**只是指纹分量**，不足以支撑先后排序。
    pub start_time_ms_halfwidth_ms: Option<i64>,
    pub pid_namespace: ProbeValue<String>,
    /// 本轮实际可参与区分的身份分量个数
    pub identity_components: usize,
}

impl JvmInstanceIdentity {
    /// 身份指纹：全部可参与区分的分量一起比较。
    ///
    /// `pid_namespace` 一并纳入：容器内外 PID 相同但 namespace 不同时必须判为不同实例
    /// （§5.4 第 5 项）。本平台取不到 namespace 时保留其状态，不假装它参与了区分。
    pub fn fingerprint(&self) -> String {
        format!(
            "host={}({})|pid={}|start={}|startms={}|pidns={}",
            self.host_id,
            self.host_id_state.label(),
            self.pid,
            self.process_start_time.value.clone().unwrap_or_default(),
            self.start_time_ms
                .value
                .map(|ms| ms.to_string())
                .unwrap_or_default(),
            self.pid_namespace.value.clone().unwrap_or_default(),
        )
    }

    /// 反例模型：仅用 PID 作身份，用来量化「只靠 PID 会错得多厉害」。
    pub fn pid_only_key(&self) -> String {
        self.pid.to_string()
    }
}

/// 读取进程启动时间（`ps -o lstart`），作为 PID 复用检测的第二分量。
pub fn process_start_time(pid: u32) -> ProbeValue<String> {
    let exec = run(
        "ps",
        &["-o", "lstart=", "-p", &pid.to_string()],
        Duration::from_secs(3),
    );
    let text = exec.stdout.trim().to_string();
    if exec.ok() && !text.is_empty() {
        ProbeValue::new(
            text,
            CapabilityState::Verified,
            &exec.command,
            "ps 返回非空启动时间；注意 lstart 精度只到 1 s，同秒启动的实例字符串相同",
        )
    } else if text.is_empty() {
        ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &exec.command,
            "进程已退出或 PID 不存在（短命 JVM 的常态）",
        )
    } else {
        ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &exec.command,
            exec.failure(),
        )
    }
}

/// 高精度启动时刻（epoch ms）。
///
/// 实测排除了三条路：
/// - `ps -o lstart` 只有秒级（同秒启动的两个实例完全相同）；
/// - macOS 无 `kern.proc.pid.<pid>` OID，libc 的 apple target 也不导出 `kinfo_proc`；
/// - `jcmd <pid> VM.up_time` 不存在（Unknown diagnostic command）。
///
/// 可用的是 `jcmd <pid> VM.uptime`，输出形如 `5.307 s`（毫秒精度），
/// 用 `now - uptime` 反推启动时刻。attach 被禁用时该探针必然拿不到，如实记状态。
/// 返回 `(值, 不确定半宽 ms)`：半宽取 jcmd 往返耗时，取不到值时为 None。
pub fn precise_start_time(jcmd: Option<&Path>, pid: u32) -> (ProbeValue<i64>, Option<i64>) {
    let Some(jcmd) = jcmd else {
        return (
            ProbeValue::absent(
                CapabilityState::Unavailable,
                UnavailableReason::NotSupportedOnPlatform,
                "jcmd <pid> VM.uptime",
                "本轮未提供 jcmd 路径，无法取得毫秒级启动时刻".to_string(),
            ),
            None,
        );
    };
    let exec = crate::probe::jcmd_command(jcmd, pid, "VM.uptime");
    let out = exec.stdout.trim().to_string();
    match parse_uptime_millis(&out) {
        Some(uptime_ms) => {
            let started = now_epoch_ms() - uptime_ms;
            (
                ProbeValue::new(
                    started,
                    CapabilityState::Verified,
                    &exec.invocation,
                    format!(
                        "VM.uptime={uptime_ms} ms（毫秒精度）；jcmd 往返 {} ms 计入误差，启动时刻不确定半宽约 ±{} ms",
                        exec.elapsed_ms,
                        exec.elapsed_ms
                    ),
                ),
                Some(i64::try_from(exec.elapsed_ms).unwrap_or(i64::MAX)),
            )
        }
        None => {
            let reason = if exec.looks_attach_disabled() {
                UnavailableReason::DisabledByTarget
            } else if exec.looks_permission_denied() {
                UnavailableReason::PermissionDenied
            } else {
                // attach 失败但输出里没有权限特征串：不能凭空归因给权限，如实记探针失败。
                UnavailableReason::ProbeFailed
            };
            let detail = if out.is_empty() {
                exec.failure.clone()
            } else {
                out
            };
            (
                ProbeValue::absent(
                    CapabilityState::Unknown,
                    reason,
                    &exec.invocation,
                    excerpt(&detail, 160),
                ),
                None,
            )
        }
    }
}

/// 解析 `VM.uptime` 输出：`5.307 s` / `0.123 s`。
fn parse_uptime_millis(text: &str) -> Option<i64> {
    let line = text
        .lines()
        .find(|l| l.contains('.') && l.trim_end().ends_with('s'))?;
    let seconds: f64 = line.split_whitespace().next()?.parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some((seconds * 1000.0).round() as i64)
}

/// epoch 毫秒：不引额外时间库。
pub fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// PID namespace：Linux 读 ns inode，其它平台明确记不可用。
pub fn pid_namespace(pid: u32) -> ProbeValue<String> {
    let path = Path::new("/proc").join(pid.to_string()).join("ns/pid");
    if !Path::new("/proc").exists() {
        return ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "readlink /proc/<pid>/ns/pid",
            format!(
                "本平台无 /proc，PID namespace 语义不存在：{}",
                path.display()
            ),
        );
    }
    match std::fs::read_link(&path) {
        Ok(link) => ProbeValue::new(
            link.to_string_lossy().to_string(),
            CapabilityState::Verified,
            &format!("readlink {}", path.display()),
            String::new(),
        ),
        Err(err) => {
            let reason = if err.kind() == std::io::ErrorKind::PermissionDenied {
                UnavailableReason::PermissionDenied
            } else {
                UnavailableReason::ProbeFailed
            };
            ProbeValue::absent(
                CapabilityState::Unknown,
                reason,
                &format!("readlink {}", path.display()),
                err.to_string(),
            )
        }
    }
}

/// 参与身份判定的分量清单（宿主、PID、启动时间、PID namespace、实例 UUID）。
fn component_count(
    host: &ProbeValue<String>,
    start: &ProbeValue<String>,
    start_ms: &ProbeValue<i64>,
    ns: &ProbeValue<String>,
) -> usize {
    let mut n = 1; // jvm_instance_id 自身恒可区分
    if host.value.is_some() {
        n += 1;
    }
    n += 1; // pid 恒可得（但不足以单独作身份）
    if start.value.is_some() {
        n += 1;
    }
    if start_ms.value.is_some() {
        n += 1;
    }
    if ns.value.is_some() {
        n += 1;
    }
    n
}

/// 用真实探针构造一次实例身份。`jcmd` 为 None 时不尝试 attach 侧高精度探针。
pub fn build_with(host: &ProbeValue<String>, pid: u32, jcmd: Option<&Path>) -> JvmInstanceIdentity {
    let start = process_start_time(pid);
    let (start_ms, start_ms_halfwidth) = precise_start_time(jcmd, pid);
    let ns = pid_namespace(pid);
    let components = component_count(host, &start, &start_ms, &ns);
    let (host_id, host_state) = match &host.value {
        Some(id) => (id.clone(), host.state),
        None => ("<unknown>".to_string(), host.state),
    };
    JvmInstanceIdentity {
        // §7.5 明令禁止用 PID 当身份，这里用 UUIDv7：时间有序，可与事件时间轴对齐
        jvm_instance_id: Uuid::now_v7().to_string(),
        host_id,
        host_id_state: host_state,
        pid,
        process_start_time: start,
        start_time_ms: start_ms,
        start_time_ms_halfwidth_ms: start_ms_halfwidth,
        pid_namespace: ns,
        identity_components: components,
    }
}

/// PID 复用场景下「这两条记录是不是同一个 JVM 实例」的三态判定。
///
/// 这是 JPA-02-011 §5.4 的三态口径（可比较 / 已映射可比较 / 不可确定）在身份域的落地：
/// §7.6 只说了「PID 相同不代表 JVMInstance 相同」，但没有说反过来怎么办——
/// 当启动时刻的差异落在探针不确定度以内时，**既不能判为同一实例，也不能判为不同**，
/// 只能记 `Indeterminate`。把它强行归入任何一侧都是伪证。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReuseDecision {
    /// 同一次观测会话内的同一定位句柄，或全部分量在不确定度外一致
    SameInstance,
    /// 至少一个身份分量在不确定度外不一致
    DifferentInstance,
    /// 可用分量的差异不大于测量误差，无法判定
    Indeterminate,
}

impl ReuseDecision {
    pub fn label(self) -> &'static str {
        match self {
            ReuseDecision::SameInstance => "SAME_INSTANCE",
            ReuseDecision::DifferentInstance => "DIFFERENT_INSTANCE",
            ReuseDecision::Indeterminate => "INDETERMINATE",
        }
    }
}

/// 一个判定用例：结论 + 依据 + 是否实测。
#[derive(Debug, Clone, Serialize)]
pub struct ReuseDecisionCase {
    pub label: String,
    pub decision: ReuseDecision,
    pub reason: String,
    /// true = 两个参与方均来自真实启停的 JVM；false = 模型层构造（强行对齐 PID）
    pub measured: bool,
}

/// PID 复用判定规则（JPA-02-002 §7.6 / §8.3）。
///
/// 规则本身必须是确定性的，不能依赖本轮恰好拿到了多大的时间差：
/// 1. 同会话（同一个被持续跟踪的进程对象）→ SAME_INSTANCE；
/// 2. host 不同 → DIFFERENT_INSTANCE；
/// 3. PID 不同 → DIFFERENT_INSTANCE（本来就是两个进程对象）；
/// 4. PID 相同：任一侧缺少启动时间证据 → INDETERMINATE；秒级字符串不同且差值 ≥ 1 s
///    → DIFFERENT_INSTANCE；否则比毫秒级：|Δ| > 不确定半宽 → DIFFERENT_INSTANCE，
///    |Δ| ≤ 不确定半宽 → INDETERMINATE（绝不默认 SAME_INSTANCE）。
pub fn decide_reuse(
    a: &JvmInstanceIdentity,
    b: &JvmInstanceIdentity,
    same_observation_session: bool,
) -> (ReuseDecision, String) {
    if same_observation_session {
        return (
            ReuseDecision::SameInstance,
            format!("同一次探测会话内的 pid={}，属同一个进程对象", a.pid),
        );
    }
    if a.host_id != b.host_id {
        return (
            ReuseDecision::DifferentInstance,
            format!("host 不同：{} ≠ {}", a.host_id, b.host_id),
        );
    }
    if a.pid != b.pid {
        return (
            ReuseDecision::DifferentInstance,
            format!("pid 不同：{} ≠ {}", a.pid, b.pid),
        );
    }
    let (Some(sa), Some(sb)) = (&a.process_start_time.value, &b.process_start_time.value) else {
        return (
            ReuseDecision::Indeterminate,
            format!(
                "pid={} 相同但至少一侧无启动时间证据，不得归并为同一实例",
                a.pid
            ),
        );
    };
    if sa != sb {
        return (
            ReuseDecision::DifferentInstance,
            format!("pid={} 相同但秒级启动时刻不同：{} ≠ {}", a.pid, sa, sb),
        );
    }
    let (Some(x), Some(y)) = (a.start_time_ms.value, b.start_time_ms.value) else {
        return (
            ReuseDecision::Indeterminate,
            format!(
                "pid={} 与秒级启动时刻均相同，且毫秒级分量缺失（{} / {}）",
                a.pid,
                a.start_time_ms.state.label(),
                b.start_time_ms.state.label()
            ),
        );
    };
    let delta = (x - y).abs();
    let halfwidth = match (a.start_time_ms_halfwidth_ms, b.start_time_ms_halfwidth_ms) {
        (Some(h1), Some(h2)) => Some(h1.max(h2)),
        (Some(h1), None) | (None, Some(h1)) => Some(h1),
        (None, None) => None,
    };
    match halfwidth {
        Some(h) if delta > h => (
            ReuseDecision::DifferentInstance,
            format!("pid={} 同秒启动，但毫秒级差 Δ={delta} ms > 不确定半宽±{h} ms", a.pid),
        ),
        Some(h) => (
            ReuseDecision::Indeterminate,
            format!(
                "pid={} 同秒启动且 Δ={delta} ms ≤ 不确定半宽±{h} ms：探针精度不足以判定，保持为两个独立实例并记不确定",
                a.pid
            ),
        ),
        None => (
            ReuseDecision::Indeterminate,
            format!("pid={} 同秒启动，但不确定半宽未测得，不得归并", a.pid),
        ),
    }
}

/// 单轮短生命周期 JVM 的观测记录。
#[derive(Debug, Clone, Serialize)]
pub struct ReuseSample {
    pub round: usize,
    pub pid: u32,
    pub spawned_at_wall: String,
    pub identity: JvmInstanceIdentity,
    pub java_version_output: String,
    /// 身份探针是否在进程存活期间完成（退出后回读 ps/jcmd 必然拿不到启动时间）
    pub probed_while_alive: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PidReuseVerdict {
    pub rounds: usize,
    pub distinct_pids: usize,
    /// 本轮是否真的观测到内核复用 PID（不可强求，属环境行为）
    pub observed_pid_repeat: bool,
    /// 是否构造出了「PID 相同」的两个样本
    pub model_collision_constructed: bool,
    /// 五元组指纹能否区分它们
    pub full_key_separates: bool,
    /// 只用 PID 会不会碰撞
    pub pid_only_key_collides: bool,
    /// 启动时间分量能否区分（PID 相同时的唯一可用判据）
    pub start_time_separates: bool,
    /// 高精度（毫秒）启动时刻能否区分——秒级不行的时候靠它
    pub start_time_ms_separates: bool,
    /// 区分依据的实测细节（写进报告当证据）
    pub separation_detail: String,
    /// 两个碰撞样本毫秒级启动时刻的绝对差（ms）；任一侧取不到则为 None
    pub start_ms_delta: Option<i64>,
    /// 两侧不确定半宽取大者（ms）——jcmd 往返延迟，决定该分量能不能用于排序
    pub start_ms_uncertainty_halfwidth_ms: Option<i64>,
    /// `start_ms_delta` 是否落在不确定半宽之内：为真时，毫秒分量**只能区分、不能排序**
    pub start_ms_delta_within_uncertainty: bool,
    /// 碰撞构造用的是哪两个实例（必须取存活实例，否则拿不到启动时间）
    pub collision_basis: String,
    pub distinct_instance_ids: usize,
    pub sample_fingerprints: Vec<String>,
    /// 多少轮是在进程存活期间完成身份探针的
    pub probed_while_alive_rounds: usize,
    /// 相邻两轮短命 JVM 实测到的毫秒级启动时刻差（ms）
    pub measured_start_ms_gaps: Vec<i64>,
    /// 在上述实测差距下，五元组指纹实际区分开的对数
    pub measured_pairs_separated: usize,
    /// 实测最小启动间隔（ms）——决定区分力的上限
    pub min_measured_gap_ms: Option<i64>,
    /// PID 复用归并规则的判定用例（实测 + 构造两类，标注区分）
    pub reuse_decisions: Vec<ReuseDecisionCase>,
    /// 全部观测样本的 jvmInstanceId 是否互不相同（身份不复用的硬条件）
    pub instance_ids_separate: bool,
    /// 归并规则是否存在「默认归为同一实例」的路径（必须为 false）
    pub merge_defaults_to_same: bool,
}

/// PID 复用实验（§5.4 第 2/3 项）：顺序启停 `rounds` 个短命 JVM。
///
/// 结论分三层，避免「本轮恰好没复现出 PID 复用」被误读成实验无效：
/// 1. 观测层：真实 PID 是否重复出现；每个实例是否都分到了不同的 jvmInstanceId；
/// 2. 精度层：实测相邻启动间隔 vs 探针不确定半宽——量化「第 2 分量到底多有区分力」；
/// 3. 规则层：`decide_reuse` 在实测对 + 构造碰撞上的三态输出（不依赖环境时序，可重现）。
pub fn pid_reuse_experiment(
    java: &Path,
    jcmd: Option<&Path>,
    classes: Option<&Path>,
    rounds: usize,
    host: &ProbeValue<String>,
    live: &[JvmInstanceIdentity],
) -> (Vec<ReuseSample>, PidReuseVerdict) {
    let mut samples: Vec<ReuseSample> = Vec::new();

    for round in 1..=rounds {
        let spawned = spawn_short_jvm(java, classes);
        let Some((pid, started_at_wall, mut child)) = spawned else {
            samples.push(ReuseSample {
                round,
                pid: 0,
                spawned_at_wall: wall_clock_utc(),
                identity: build_with(host, 0, None),
                java_version_output: "启动失败：未获得子进程".to_string(),
                probed_while_alive: false,
            });
            continue;
        };
        // 给 JVM 走到能应答 attach 的时刻，否则 VM.uptime 会因尚未启动而失败
        std::thread::sleep(Duration::from_millis(260));
        // 关键修正：身份探针必须在进程**存活期间**做。早期版本等 `-version` 跑完才回读，
        // 八轮样本的启动时间分量全部为空，五元组根本没有机会展示区分力。
        let identity = build_with(host, pid, jcmd);
        let probed_while_alive = identity.process_start_time.value.is_some();
        let _ = child.kill();
        let _ = child.wait();
        samples.push(ReuseSample {
            round,
            pid,
            spawned_at_wall: started_at_wall,
            java_version_output: describe_round_target(java, classes),
            probed_while_alive,
            identity,
        });
        // 让内核有机会回收并重复使用 PID
        std::thread::sleep(Duration::from_millis(120));
    }

    let mut pids: Vec<u32> = samples.iter().map(|s| s.pid).collect();
    let observed_pid_repeat = pids.len() != {
        pids.sort_unstable();
        pids.dedup();
        pids.len()
    };
    let distinct_pids = pids.len();

    // 精度层：相邻两轮的毫秒级启动时刻差，以及按不确定半宽能否真正区分
    let mut measured_start_ms_gaps: Vec<i64> = Vec::new();
    let mut measured_pairs_separated = 0usize;
    for w in samples.windows(2) {
        let (a, b) = (&w[0].identity, &w[1].identity);
        if let (Some(x), Some(y)) = (a.start_time_ms.value, b.start_time_ms.value) {
            let gap = (x - y).abs();
            let halfwidth = match (a.start_time_ms_halfwidth_ms, b.start_time_ms_halfwidth_ms) {
                (Some(h1), Some(h2)) => Some(h1.max(h2)),
                (Some(h1), None) | (None, Some(h1)) => Some(h1),
                (None, None) => None,
            };
            measured_start_ms_gaps.push(gap);
            if halfwidth.is_some_and(|h| gap > h) {
                measured_pairs_separated += 1;
            }
        }
    }
    let min_measured_gap_ms = measured_start_ms_gaps.iter().min().copied();
    let probed_while_alive_rounds = samples.iter().filter(|s| s.probed_while_alive).count();

    // 模型层：人为构造 PID 碰撞。
    // 必须拿**存活实例**的身份来碰撞：短命 JVM 在我们回读 ps 前就退了，
    // 启动时间分量为空，碰撞后指纹当然一样——那只能证明模型没取到证据，不能证明模型有效。
    // 优先选两个都拿到毫秒级启动时刻的实例，避免「一边有值一边 None」的弱证据。
    let pool: Vec<JvmInstanceIdentity> = if live.len() >= 2 {
        live.to_vec()
    } else {
        samples.iter().map(|s| s.identity.clone()).collect()
    };
    let precise: Vec<&JvmInstanceIdentity> = pool
        .iter()
        .filter(|i| i.start_time_ms.value.is_some())
        .collect();
    let (pair, basis) = if precise.len() >= 2 {
        (
            vec![precise[0].clone(), precise[1].clone()],
            "两个存活且均有毫秒级启动时刻的 JVM 实例",
        )
    } else if pool.len() >= 2 {
        (pool.clone(), "两个存活 JVM 实例（毫秒级启动时刻不完整）")
    } else {
        (pool.clone(), "两轮短命 JVM（启动时间未取到）")
    };
    let (
        full_key_separates,
        pid_only_key_collides,
        start_time_separates,
        start_time_ms_separates,
        separation_detail,
        start_ms_delta,
        start_ms_halfwidth,
    ) = match (pair.first(), pair.get(1)) {
        (Some(a), Some(b)) => {
            let mut forced = b.clone();
            forced.pid = a.pid;
            // 分离量与探针不确定度对比：Δ 小于半宽时，只能说「指纹不同」，
            // 不能说「实例 1 比实例 2 先启动」——本轮实测正是这种情况。
            let delta = match (a.start_time_ms.value, b.start_time_ms.value) {
                (Some(x), Some(y)) => Some((x - y).abs()),
                _ => None,
            };
            let halfwidth = match (a.start_time_ms_halfwidth_ms, b.start_time_ms_halfwidth_ms) {
                (Some(x), Some(y)) => Some(x.max(y)),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            };
            let mut detail = format!(
                    "实例1(pid={}): start={} startms={}({}) | 实例2(pid={}, 强行对齐 PID={}): start={} startms={}({})",
                    a.pid,
                    a.process_start_time.value.clone().unwrap_or_default(),
                    a.start_time_ms.value.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
                    a.start_time_ms.state.label(),
                    b.pid,
                    a.pid,
                    b.process_start_time.value.clone().unwrap_or_default(),
                    b.start_time_ms.value.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
                    b.start_time_ms.state.label(),
                );
            match (delta, halfwidth) {
                (Some(d), Some(h)) if d <= h => {
                    detail.push_str(&format!(
                        "；毫秒分量Δ={d} ms ≤ 不确定半宽±{h} ms → 该分量只用于指纹区分，不得用于启动先后排序"
                    ));
                }
                (Some(d), Some(h)) => {
                    detail.push_str(&format!(
                        "；毫秒分量Δ={d} ms > 不确定半宽±{h} ms → 该分量可兼作排序依据"
                    ));
                }
                (Some(d), None) => {
                    detail.push_str(&format!("；毫秒分量Δ={d} ms，但不确定半宽未测得"));
                }
                _ => {}
            }
            (
                a.fingerprint() != forced.fingerprint(),
                a.pid_only_key() == forced.pid_only_key(),
                a.process_start_time.value != forced.process_start_time.value,
                a.start_time_ms.value != forced.start_time_ms.value,
                detail,
                delta,
                halfwidth,
            )
        }
        _ => (
            false,
            false,
            false,
            false,
            "样本不足，无法构造碰撞".to_string(),
            None,
            None,
        ),
    };
    let start_ms_within_uncertainty = match (start_ms_delta, start_ms_halfwidth) {
        (Some(d), Some(h)) => d <= h,
        _ => false,
    };

    // 规则层：把实测对与构造对一起送进 decide_reuse，记录三态输出。
    let mut reuse_decisions: Vec<ReuseDecisionCase> = Vec::new();
    let mut cross_session_same = false;
    for w in samples.windows(2) {
        let (a, b) = (&w[0].identity, &w[1].identity);
        let (decision, reason) = decide_reuse(a, b, false);
        if decision == ReuseDecision::SameInstance {
            cross_session_same = true;
        }
        reuse_decisions.push(ReuseDecisionCase {
            label: format!("实测：轮次 {} vs 轮次 {}", w[0].round, w[1].round),
            decision,
            reason,
            measured: true,
        });
    }
    if let Some(first) = samples.first() {
        let (decision, reason) = decide_reuse(&first.identity, &first.identity, true);
        reuse_decisions.push(ReuseDecisionCase {
            label: format!("实测：轮次 {} 自身、同会话", first.round),
            decision,
            reason,
            measured: true,
        });
    }
    if let (Some(a), Some(b)) = (pair.first(), pair.get(1)) {
        let mut forced = b.clone();
        forced.pid = a.pid;
        let (decision, reason) = decide_reuse(a, &forced, false);
        reuse_decisions.push(ReuseDecisionCase {
            label: "构造：强行对齐 PID（保留实测启动时刻）".to_string(),
            decision,
            reason,
            measured: false,
        });
        // 构造「同秒启动但毫秒差超出半宽」：把右侧往后的偏移拉到 10× 半宽，
        // 用来验证规则的 DIFFERENT 分支真能触发（而不是只靠环境巧合）。
        if let (Some(h), Some(ms)) = (start_ms_halfwidth, a.start_time_ms.value) {
            let mut far = forced.clone();
            far.start_time_ms.value = Some(ms + h * 10);
            let (decision, reason) = decide_reuse(a, &far, false);
            if decision == ReuseDecision::SameInstance {
                cross_session_same = true;
            }
            reuse_decisions.push(ReuseDecisionCase {
                label: format!("构造：同 PID、同秒、毫秒差={} ms（10× 半宽）", h * 10),
                decision,
                reason,
                measured: false,
            });
        }
    }
    // 构造「启动时间证据缺失」：短命样本退出后回读就是这种情况
    if let (Some(a), Some(b)) = (pair.first(), samples.first()) {
        let mut blind = b.identity.clone();
        blind.pid = a.pid;
        blind.process_start_time = ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            "ps -o lstart -p <pid>",
            "构造：回读时进程已退出，启动时间不可得".to_string(),
        );
        let (decision, reason) = decide_reuse(a, &blind, false);
        if decision == ReuseDecision::SameInstance {
            cross_session_same = true;
        }
        reuse_decisions.push(ReuseDecisionCase {
            label: "构造：同 PID、对侧无启动时间证据".to_string(),
            decision,
            reason,
            measured: false,
        });
    }

    let mut ids: Vec<String> = samples
        .iter()
        .map(|s| s.identity.jvm_instance_id.clone())
        .collect();
    let total_ids = ids.len();
    ids.sort();
    ids.dedup();

    (
        samples.clone(),
        PidReuseVerdict {
            rounds,
            distinct_pids,
            observed_pid_repeat,
            model_collision_constructed: samples.len() >= 2 || pair.len() >= 2,
            full_key_separates,
            pid_only_key_collides,
            start_time_separates,
            start_time_ms_separates,
            separation_detail,
            start_ms_delta,
            start_ms_uncertainty_halfwidth_ms: start_ms_halfwidth,
            start_ms_delta_within_uncertainty: start_ms_within_uncertainty,
            collision_basis: format!("{basis}（存活实例 {} 个）", live.len()),
            distinct_instance_ids: ids.len(),
            sample_fingerprints: samples.iter().map(|s| s.identity.fingerprint()).collect(),
            probed_while_alive_rounds,
            measured_start_ms_gaps,
            measured_pairs_separated,
            min_measured_gap_ms,
            reuse_decisions,
            instance_ids_separate: ids.len() == total_ids && total_ids >= 2,
            merge_defaults_to_same: cross_session_same,
        },
    )
}

/// 本轮启动的目标描述（写进证据文件，说明该 PID 确实是一个 JVM）。
fn describe_round_target(java: &Path, classes: Option<&Path>) -> String {
    match classes {
        Some(dir) => format!(
            "{} -cp {} DemoJvm 1（存活期探针，输出丢弃）",
            java.display(),
            dir.display()
        ),
        None => "{} -version（无 DemoJvm class 时的兜底，进程几乎立即退出）"
            .replace("{}", &java.display().to_string()),
    }
}

/// 启一个能存活约 1 s 的 JVM：优先 `DemoJvm 1`，缺 class 目录时退回 `java -version`。
///
/// **不在这里等子进程退出**：调用方必须在进程存活期间完成身份探针，否则 `ps -o lstart`
/// 与 `jcmd VM.uptime` 都拿不到任何东西。输出统一丢弃（写进 /dev/null），
/// 避免管道缓冲区满把被测进程阻塞住。
fn spawn_short_jvm(
    java: &Path,
    classes: Option<&Path>,
) -> Option<(u32, String, std::process::Child)> {
    use std::process::Stdio;

    let started_at_wall = wall_clock_utc();
    let mut command = std::process::Command::new(java);
    match classes {
        Some(dir) => {
            command.args(["-Xmx64m", "-cp"]);
            command.arg(dir);
            command.args(["DemoJvm", "1"]);
        }
        None => {
            command.arg("-version");
        }
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    Some((child.id(), started_at_wall, child))
}

/// 墙钟锚点：不引额外时间库，直接用系统 `date`。
pub fn wall_clock_utc() -> String {
    let exec = run(
        "date",
        &["-u", "+%Y-%m-%dT%H:%M:%SZ"],
        Duration::from_secs(2),
    );
    if exec.ok() {
        exec.stdout.trim().to_string()
    } else {
        "<时间不可得>".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::{CapabilityState, ProbeValue, UnavailableReason};

    /// 构造一个可控身份，只填与判定相关的分量。
    fn fixture(
        host: &str,
        pid: u32,
        start: Option<&str>,
        start_ms: Option<i64>,
        halfwidth: Option<i64>,
    ) -> JvmInstanceIdentity {
        let process_start_time = match start {
            Some(s) => {
                ProbeValue::new(s.to_string(), CapabilityState::Verified, "ps -o lstart", "")
            }
            None => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "ps -o lstart",
                "进程已退出",
            ),
        };
        let (start_time_ms, start_time_ms_halfwidth_ms) = match start_ms {
            Some(ms) => (
                ProbeValue::new(ms, CapabilityState::Verified, "jcmd VM.uptime", ""),
                halfwidth,
            ),
            None => (
                ProbeValue::absent(
                    CapabilityState::Unavailable,
                    UnavailableReason::DisabledByTarget,
                    "jcmd VM.uptime",
                    "attach 被禁用",
                ),
                None,
            ),
        };
        JvmInstanceIdentity {
            jvm_instance_id: format!("uuid-{pid}"),
            host_id: host.to_string(),
            host_id_state: CapabilityState::Verified,
            pid,
            process_start_time,
            start_time_ms,
            start_time_ms_halfwidth_ms,
            pid_namespace: ProbeValue::absent(
                CapabilityState::Unavailable,
                UnavailableReason::NotSupportedOnPlatform,
                "readlink /proc/<pid>/ns/pid",
                "macOS 无此路径",
            ),
            identity_components: 3,
        }
    }

    #[test]
    fn same_session_is_the_only_same_instance_answer() {
        let a = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        let (decision, _) = decide_reuse(&a, &a, true);
        assert_eq!(decision, ReuseDecision::SameInstance);
    }

    #[test]
    fn different_host_or_pid_separates() {
        let a = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        let b = fixture(
            "HOST-B",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        assert_eq!(
            decide_reuse(&a, &b, false).0,
            ReuseDecision::DifferentInstance
        );

        let c = fixture(
            "HOST-A",
            101,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        assert_eq!(
            decide_reuse(&a, &c, false).0,
            ReuseDecision::DifferentInstance
        );
    }

    #[test]
    fn reused_pid_with_different_second_resolution_is_different() {
        let a = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        let b = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:03 2026"),
            Some(4000),
            Some(120),
        );
        assert_eq!(
            decide_reuse(&a, &b, false).0,
            ReuseDecision::DifferentInstance
        );
    }

    #[test]
    fn reused_pid_ms_gap_beyond_halfwidth_is_different() {
        let a = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        let mut b = a.clone();
        b.jvm_instance_id = "uuid-2".to_string();
        b.start_time_ms.value = Some(1000 + 121);
        b.start_time_ms_halfwidth_ms = Some(120);
        assert_eq!(
            decide_reuse(&a, &b, false).0,
            ReuseDecision::DifferentInstance
        );
    }

    #[test]
    fn reused_pid_ms_gap_within_halfwidth_is_indeterminate_not_same() {
        // 本轮实测到的真实形态：Δ=0 或 1 ms，而半宽≈119 ms
        let a = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(119),
        );
        let mut b = a.clone();
        b.jvm_instance_id = "uuid-2".to_string();
        b.start_time_ms.value = Some(1001);
        b.start_time_ms_halfwidth_ms = Some(119);
        assert_eq!(decide_reuse(&a, &b, false).0, ReuseDecision::Indeterminate);
    }

    #[test]
    fn missing_evidence_never_merges() {
        let a = fixture(
            "HOST-A",
            100,
            Some("Mon Nov 30 07:00:00 2026"),
            Some(1000),
            Some(120),
        );
        // 对侧无启动时间（进程已退出后回读）
        let blind = fixture("HOST-A", 100, None, None, None);
        assert_eq!(
            decide_reuse(&a, &blind, false).0,
            ReuseDecision::Indeterminate
        );
        // 秒级相同但毫秒级缺失
        let coarse = fixture("HOST-A", 100, Some("Mon Nov 30 07:00:00 2026"), None, None);
        assert_eq!(
            decide_reuse(&a, &coarse, false).0,
            ReuseDecision::Indeterminate
        );
    }

    #[test]
    fn cross_session_never_answers_same_instance() {
        // 对 §7.6「PID 相同不代表 JVMInstance 相同」的硬性约束：
        // 只要不是同一探测会话，无论分量怎么组合，都不能归并为同一实例。
        let starts = [Some("Mon Nov 30 07:00:00 2026"), None];
        let mss = [Some(1000i64), Some(1001), Some(999_999), None];
        let widths = [Some(0i64), Some(119), None];
        for s in starts {
            for ms in mss {
                for w in widths {
                    let a = fixture("HOST-A", 100, s, ms, w);
                    let mut b = a.clone();
                    b.jvm_instance_id = "uuid-2".to_string();
                    b.start_time_ms.value = ms.map(|v| v + 1);
                    assert_ne!(
                        decide_reuse(&a, &b, false).0,
                        ReuseDecision::SameInstance,
                        "start={s:?} ms={ms:?} width={w:?}"
                    );
                }
            }
        }
    }
}
