//! §14.3 三项补验（P6 计划 Stage 0.3）。
//!
//! POC-11 原文只验「身份不混淆」，把三件事明写留 P6（报告 §12 限制 6）：
//!
//! 1. **Mount/Unmount 事件时序** —— 靠同一进程的多份快照差分。`jcmd Thread.dump_to_file
//!    -format=json` 的 `threadDump.time` 带微秒级 UTC 时间戳，四份快照即可给出状态迁移。
//! 2. **Pinning 持续时长** —— 不能只判「有 pinning」。同一虚拟线程在连续快照里都 pinned，
//!    得到的是**时长下界**（末次与首次之差）；之后某份快照里它不再 pinned，才追加**上界**。
//! 3. **虚拟线程 × 线程池组合语义** —— 四种载体混布，逐条验「容器归属 ≠ 提交者归属」。
//!
//! **本模块最重要的口径**：单份 JSON 快照里，挂载信息只出现在**载体侧**
//! （`runContinuation` / `Continuation.run`），虚拟线程自己的栈里**没有**载体编号，
//! 也没有 `carrier` 字段。所以「哪个虚拟线程挂在哪条载体上」**不可按身份对齐**，
//! 只能按数量对齐。任何把两者一一对应起来的实现都是在编造时序 —— 这里的
//! `MOUNT_ATTRIBUTION` 常量就是给下游（WP-P6-002）钉住这条禁令的。

use crate::vthread::{self, VThreadReport};
use std::path::Path;

/// 挂载归属的可判定边界（写进报告与 WP-P6-002 的 DoD，不得悄悄放宽）。
pub const MOUNT_ATTRIBUTION: &str =
    "carrier-side-only：单份 JSON 快照只能给出「挂载中的载体条数」，不能给出「某虚拟线程挂在某载体上」";

/// 一份带时间的快照。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub file: String,
    /// epoch 纳秒；`time` 键缺失或格式不认识就是 None（多快照差分直接降级，不补 0）。
    pub time_ns: Option<i64>,
    pub time_raw: Option<String>,
    pub report: VThreadReport,
}

/// 一个线程在某一快照里的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// 快照里没有这个 tid：要么没创建，要么已结束，**两者不可区分**
    Absent,
    /// 虚拟线程，栈里含 `VirtualThread.park*` ⇒ 已卸载
    Unmounted,
    /// 虚拟线程，pinned（`parkOnCarrierThread`）⇒ 载体被钉住
    Pinned,
    /// 虚拟线程，既没 park 也没 pinning ⇒ 正在跑（推断，非观测）
    Busy,
    /// 载体线程，此刻挂着 continuation
    CarrierMounted,
    /// 载体线程，空闲
    CarrierIdle,
    /// 平台线程（既非虚拟也非载体）
    Platform,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Absent => "ABSENT",
            State::Unmounted => "UNMOUNTED",
            State::Pinned => "PINNED",
            State::Busy => "BUSY(推断)",
            State::CarrierMounted => "CARRIER-MOUNTED",
            State::CarrierIdle => "CARRIER-IDLE",
            State::Platform => "PLATFORM",
        }
    }
    pub fn is_virtual(self) -> bool {
        matches!(self, State::Unmounted | State::Pinned | State::Busy)
    }
}

/// 一次状态迁移。`at_ns` 是**迁移发生区间的中点无意义**，所以只给两端点。
#[derive(Debug, Clone)]
pub struct Transition {
    pub tid: String,
    pub name: String,
    pub from: State,
    pub to: State,
    pub from_time_ns: i64,
    pub to_time_ns: i64,
}

impl Transition {
    /// 迁移落在 (from, to] 这个区间里，长度就是唯一能主张的时间量。
    pub fn window_ns(&self) -> i64 {
        self.to_time_ns - self.from_time_ns
    }
}

/// pinning 时长。
#[derive(Debug, Clone)]
pub struct PinSpan {
    pub tid: String,
    pub name: String,
    pub pinned_snapshots: usize,
    /// 首次到末次 pinned 快照的跨度 ⇒ **下界**（真实的 pinning 只会更长）
    pub lower_bound_ns: Option<i64>,
    /// 之后出现「仍在快照里但已不 pinned」⇒ 给出上界；一直 pinned 到最后则 None
    pub upper_bound_ns: Option<i64>,
    /// 上界是靠「它消失了」还是「它不再 pinned」得到的（语义不同，必须区分）
    pub upper_by: &'static str,
    pub still_pinned_at_last_snapshot: bool,
}

/// 容器分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Root,
    VirtualPerTask,
    PlatformPool,
    CarrierScheduler,
    Other,
}

pub fn kind_of(container: &str) -> ContainerKind {
    if container == "<root>" {
        ContainerKind::Root
    } else if container.contains("ThreadPerTaskExecutor") {
        ContainerKind::VirtualPerTask
    } else if container.contains("SharedThreadContainer") {
        ContainerKind::CarrierScheduler
    } else if container.contains("ThreadPoolExecutor")
        || container.contains("ScheduledThreadPoolExecutor")
    {
        ContainerKind::PlatformPool
    } else {
        ContainerKind::Other
    }
}

pub fn kind_label(k: ContainerKind) -> &'static str {
    match k {
        ContainerKind::Root => "root",
        ContainerKind::VirtualPerTask => "virtual-per-task",
        ContainerKind::PlatformPool => "platform-pool",
        ContainerKind::CarrierScheduler => "carrier-scheduler",
        ContainerKind::Other => "other",
    }
}

/// 单个容器在一份快照里的成员构成。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ContainerRow {
    pub container: String,
    pub kind: &'static str,
    /// 峰值成员数（跨快照只取峰值，不累加）
    pub members: usize,
    pub virtual_members: usize,
    /// 载体线程总数（含空闲）——只有「挂载中」会被误读成「载体就这么多」
    pub carrier_members: usize,
    pub carrier_mounted_members: usize,
    pub platform_members: usize,
    /// 成员名全为空串（虚拟线程默认匿名）
    pub all_names_empty: bool,
    /// 该容器在几份快照里出现过（只在还在的快照里计数，结束就不再增长）
    pub snapshots_seen: usize,
}

/// 组合语义结论。
#[derive(Debug, Clone)]
pub struct PoolSemantics {
    pub rows: Vec<ContainerRow>,
    /// 平台池容器里出现的虚拟线程数（必须为 0：容器归属 ≠ 提交者归属）
    pub virtual_in_platform_pool: usize,
    /// 挂载中的载体是否只出现在 carrier-scheduler 类容器（必须为 true）
    pub mounted_only_in_scheduler: bool,
    /// `virtual-per-task` 容器成员是否全是虚拟线程（空容器算 true，但另计）
    pub per_task_all_virtual: bool,
    pub per_task_containers: usize,
    pub per_task_members: usize,
    pub per_task_empty_containers: usize,
    /// 违规清单：非空即说明组合语义判错
    pub violations: Vec<String>,
}

/// 读一份快照。
pub fn load(path: &Path) -> Result<Snapshot, String> {
    let report = vthread::parse(path)?;
    Ok(Snapshot {
        file: report.file.clone(),
        time_ns: report.dump_time_ns,
        time_raw: report.dump_time.clone(),
        report,
    })
}

/// 读多份并按快照时间排序。时间拿不到时**不猜顺序**，直接返回错误让调用方降级。
pub fn load_sorted(paths: &[std::path::PathBuf]) -> Result<Vec<Snapshot>, String> {
    let mut v = Vec::new();
    for p in paths {
        v.push(load(p)?);
    }
    if v.iter().any(|s| s.time_ns.is_none()) {
        return Err("有快照缺 threadDump.time，无法给迁移定序（不得按文件名猜顺序）".to_string());
    }
    v.sort_by_key(|s| s.time_ns.unwrap_or(0));
    Ok(v)
}

/// 取某线程在该快照里的状态；不在就是 `Absent`。
pub fn state_of(report: &VThreadReport, tid: &str, name: &str) -> State {
    match report
        .threads
        .iter()
        .find(|t| t.tid == tid && t.name == name)
    {
        None => State::Absent,
        Some(t) => {
            if t.carrier {
                if t.mounted {
                    State::CarrierMounted
                } else {
                    State::CarrierIdle
                }
            } else if !t.virtual_ {
                State::Platform
            } else if t.pinned {
                State::Pinned
            } else if t.parked {
                State::Unmounted
            } else {
                State::Busy
            }
        }
    }
}

/// 多快照差分：对每个出现过的线程给出迁移序列。
pub fn transitions(snaps: &[Snapshot]) -> Vec<Transition> {
    let mut out = Vec::new();
    // 线程键：tid + name。只按 tid 会在跨快照 tid 复用时串人（POC-11 的交叠纪律）
    let mut keys: Vec<(String, String)> = Vec::new();
    for s in snaps {
        for t in &s.report.threads {
            let k = (t.tid.clone(), t.name.clone());
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    keys.sort();
    for (tid, name) in keys {
        let mut prev: Option<(State, i64)> = None;
        for s in snaps {
            let Some(now) = s.time_ns else { continue };
            let st = state_of(&s.report, &tid, &name);
            if let Some((p, pt)) = prev {
                if p != st {
                    out.push(Transition {
                        tid: tid.clone(),
                        name: name.clone(),
                        from: p,
                        to: st,
                        from_time_ns: pt,
                        to_time_ns: now,
                    });
                }
            }
            prev = Some((st, now));
        }
    }
    out
}

/// pinning 时长：逐虚拟线程扫连续 pinned 段。
pub fn pin_spans(snaps: &[Snapshot]) -> Vec<PinSpan> {
    let mut out = Vec::new();
    let mut vt: Vec<(String, String)> = Vec::new();
    for s in snaps {
        for t in s.report.threads.iter().filter(|t| t.virtual_) {
            let k = (t.tid.clone(), t.name.clone());
            if !vt.contains(&k) {
                vt.push(k);
            }
        }
    }
    vt.sort();
    for (tid, name) in vt {
        let times: Vec<i64> = snaps.iter().filter_map(|s| s.time_ns).collect();
        if times.len() != snaps.len() {
            continue;
        }
        let states: Vec<State> = snaps
            .iter()
            .map(|s| state_of(&s.report, &tid, &name))
            .collect();
        let first = states.iter().position(|x| *x == State::Pinned);
        let Some(f) = first else { continue };
        let mut last = f;
        for (i, st) in states.iter().enumerate().skip(f) {
            if *st == State::Pinned {
                last = i;
            } else {
                break;
            }
        }
        let lower = if last > f {
            Some(times[last] - times[f])
        } else {
            None
        };
        let mut upper = None;
        let mut upper_by = "not-observed";
        for (i, st) in states.iter().enumerate().skip(last + 1) {
            match *st {
                State::Pinned => {}
                State::Absent => {
                    upper = Some(times[i] - times[f]);
                    upper_by = "thread-vanished（无法区分「pinning 解除」与「线程终止」）";
                    break;
                }
                _ => {
                    upper = Some(times[i] - times[f]);
                    upper_by = "unpinned-still-alive";
                    break;
                }
            }
        }
        out.push(PinSpan {
            tid,
            name,
            pinned_snapshots: last - f + 1,
            lower_bound_ns: lower,
            upper_bound_ns: upper,
            upper_by,
            still_pinned_at_last_snapshot: last + 1 == states.len(),
        });
    }
    out
}

/// 组合语义：逐容器统计成员身份，并跑三条禁令。
pub fn pool_semantics(snaps: &[Snapshot]) -> PoolSemantics {
    let mut rows: Vec<ContainerRow> = Vec::new();
    let mut violations = Vec::new();
    let mut virtual_in_platform_pool = 0usize;
    let mut mounted_only_in_scheduler = true;
    let mut per_task_all_virtual = true;
    let mut per_task_containers = 0usize;
    let mut per_task_members = 0usize;
    let mut per_task_empty = 0usize;
    // 逐份快照都要跑禁令：只看末份会漏掉「早先快照里存在、后来已结束」的容器组合，
    // 而本夹具里 virtual-per-task 容器恰恰只在前三份可见。
    let mut per_task_seen: Vec<String> = Vec::new();
    for (si, s) in snaps.iter().enumerate() {
        let mut seen_containers: Vec<String> = Vec::new();
        for t in &s.report.threads {
            if !seen_containers.contains(&t.container) {
                seen_containers.push(t.container.clone());
            }
        }
        let mut snap_pool_virtual = 0usize;
        let mut snap_per_task_members = 0usize;
        // 空容器也要数（`threadCount: 0` 的容器不出现在 threads 里，但从 report 无从得知，
        // 所以这里只按实际有成员的容器出表，空容器在报告里明写「不可见」而不是算 0 个）。
        for cname in &seen_containers {
            let members: Vec<_> = s
                .report
                .threads
                .iter()
                .filter(|t| &t.container == cname)
                .collect();
            let k = kind_of(cname);
            let vcnt = members.iter().filter(|t| t.virtual_).count();
            let mnt = members.iter().filter(|t| t.mounted).count();
            let plat = members.iter().filter(|t| !t.virtual_ && !t.carrier).count();
            let all_empty = !members.is_empty() && members.iter().all(|t| t.name.is_empty());
            let cmnt = members.iter().filter(|t| t.carrier).count();
            match rows.iter_mut().find(|r| &r.container == cname) {
                // 跨快照只取峰值：同一线程会在多份快照里重复出现，累加是假数字
                Some(r) => {
                    r.members = r.members.max(members.len());
                    r.virtual_members = r.virtual_members.max(vcnt);
                    r.carrier_members = r.carrier_members.max(cmnt);
                    r.carrier_mounted_members = r.carrier_mounted_members.max(mnt);
                    r.platform_members = r.platform_members.max(plat);
                    r.all_names_empty &= all_empty;
                    r.snapshots_seen += 1;
                }
                None => rows.push(ContainerRow {
                    container: cname.clone(),
                    kind: kind_label(k),
                    members: members.len(),
                    virtual_members: vcnt,
                    carrier_members: cmnt,
                    carrier_mounted_members: mnt,
                    platform_members: plat,
                    all_names_empty: all_empty,
                    snapshots_seen: 1,
                }),
            }
            match k {
                ContainerKind::PlatformPool => {
                    snap_pool_virtual += vcnt;
                    if vcnt > 0 {
                        violations.push(format!(
                        "平台池容器 {cname} 里出现 {vcnt} 个虚拟线程（容器归属被当成了提交者归属）"
                    ));
                    }
                }
                ContainerKind::CarrierScheduler => {
                    if plat > 0 {
                        violations.push(format!(
                        "carrier-scheduler 容器 {cname} 里出现 {plat} 个平台线程（载体身份判错）"
                    ));
                    }
                }
                ContainerKind::VirtualPerTask => {
                    if !per_task_seen.contains(cname) {
                        per_task_seen.push(cname.clone());
                        per_task_containers += 1;
                    }
                    snap_per_task_members += members.len();
                    if members.is_empty() {
                        per_task_empty += 1;
                    }
                    let not_vt = members.iter().filter(|t| !t.virtual_).count();
                    if not_vt > 0 {
                        per_task_all_virtual = false;
                        violations.push(format!(
                            "virtual-per-task 容器 {cname} 里混进 {not_vt} 个非虚拟线程"
                        ));
                    }
                }
                _ => {}
            }
            if mnt > 0 && k != ContainerKind::CarrierScheduler {
                mounted_only_in_scheduler = false;
                violations.push(format!(
                    "快照 #{} 里挂载中的载体出现在非 scheduler 容器 {cname}（{mnt} 个）",
                    si + 1
                ));
            }
        }
        if snap_pool_virtual > virtual_in_platform_pool {
            virtual_in_platform_pool = snap_pool_virtual;
        }
        if snap_per_task_members > per_task_members {
            per_task_members = snap_per_task_members;
        }
    }
    PoolSemantics {
        rows,
        virtual_in_platform_pool,
        mounted_only_in_scheduler,
        per_task_all_virtual,
        per_task_containers,
        per_task_members,
        per_task_empty_containers: per_task_empty,
        violations,
    }
}

/// 补验门槛：五条，每条都必须机器可检。
#[derive(Debug, Clone)]
pub struct Gate {
    pub id: &'static str,
    pub name: &'static str,
    pub pass: bool,
    pub evidence: String,
}

pub const GATE_TITLE: &str = "POC-11 §14.3 P6 补验判定表";

/// 汇总判定。`marker_arm` 是构造面标记臂的结果（真实 JDK 21 给不出标记，
/// 所以标记臂只能在合成 JSON 上验，这一条本身就是限制披露的一部分）。
pub fn evaluate(
    snaps: &[Snapshot],
    trans: &[Transition],
    pins: &[PinSpan],
    pool: &PoolSemantics,
    marker_arm: &VThreadReport,
    stack_arm: &VThreadReport,
) -> Vec<Gate> {
    let timed: Vec<i64> = snaps.iter().filter_map(|s| s.time_ns).collect();
    let strict = timed.windows(2).all(|w| w[1] > w[0]);
    let g1 = Gate {
        id: "V1",
        name: "快照自带 time 且严格递增（迁移定序的依据不是文件名）",
        pass: timed.len() == snaps.len() && snaps.len() >= 2 && strict,
        evidence: format!(
            "快照 {} 份，带时间 {} 份，严格递增={}",
            snaps.len(),
            timed.len(),
            strict
        ),
    };
    let vt_trans = trans
        .iter()
        .filter(|t| t.from.is_virtual() || t.to.is_virtual())
        .count();
    let cd_trans = trans
        .iter()
        .filter(|t| {
            matches!(
                t.from,
                State::CarrierMounted | State::CarrierIdle | State::Absent
            ) || matches!(t.to, State::CarrierMounted | State::CarrierIdle)
        })
        .count();
    let g2 = Gate {
        id: "V2",
        name: "Mount/Unmount 时序被多快照差分捕获（不是恒等映射）",
        pass: !trans.is_empty() && cd_trans + vt_trans > 0,
        evidence: format!(
            "迁移 {} 条（虚拟侧 {}，载体侧 {}）；挂载归属边界={}",
            trans.len(),
            vt_trans,
            cd_trans,
            MOUNT_ATTRIBUTION
        ),
    };
    let g3 = Gate {
        id: "V3",
        name: "Pinning 给出时长下界，不写点估计",
        pass: pins.iter().any(|p| p.lower_bound_ns.unwrap_or(0) > 0),
        evidence: if pins.is_empty() {
            "本轮快照里没有 pinned 虚拟线程（ABSENT，不写 0）".to_string()
        } else {
            pins.iter()
                .map(|p| {
                    format!(
                        "{}(tid={}) pinned×{} 下界={}ns 上界={}ns({})",
                        p.name,
                        p.tid,
                        p.pinned_snapshots,
                        p.lower_bound_ns.unwrap_or(0),
                        p.upper_bound_ns.unwrap_or(0),
                        p.upper_by
                    )
                })
                .collect::<Vec<_>>()
                .join("；")
        },
    };
    let g4 = Gate {
        id: "V4",
        name: "身份双路径都有用例：标记优先、标记缺席退回栈帧",
        pass: marker_arm.via_marker == marker_arm.total_threads
            && marker_arm.total_threads > 0
            && stack_arm.via_stack == stack_arm.total_threads
            && stack_arm.total_threads > 0,
        evidence: format!(
            "标记臂 via_marker={}/{}，栈帧臂 via_stack={}/{}（本机 JDK 21 实测无 virtual 标记，标记臂只能在构造件上跑）",
            marker_arm.via_marker,
            marker_arm.total_threads,
            stack_arm.via_stack,
            stack_arm.total_threads
        ),
    };
    let g5 = Gate {
        id: "V5",
        name: "容器组合语义无违规（容器归属 ≠ 提交者归属）",
        pass: !snaps.is_empty()
            && pool.violations.is_empty()
            && pool.virtual_in_platform_pool == 0
            && pool.mounted_only_in_scheduler
            && pool.per_task_all_virtual,
        evidence: format!(
            "容器 {} 个（virtual-per-task {} 个 / 成员 {} 个，其中空容器 {} 个不可见），平台池内虚拟线程={}，挂载只在 scheduler={}，违规={:?}",
            pool.rows.len(),
            pool.per_task_containers,
            pool.per_task_members,
            pool.per_task_empty_containers,
            pool.virtual_in_platform_pool,
            pool.mounted_only_in_scheduler,
            pool.violations
        ),
    };
    vec![g1, g2, g3, g4, g5]
}

/// tid 交叠证据必须常驻：这是 POC-11 钉下的纪律，防止后续为省事改成按 tid 区间猜身份。
pub fn tid_interleave_kept(snaps: &[Snapshot]) -> (usize, Vec<String>) {
    let mut n = 0usize;
    let mut ex = Vec::new();
    for s in snaps {
        n += s.report.tid_interleave_examples;
        if s.report.tid_interleave_examples > 0 {
            ex.push(format!("{}:{}", s.file, s.report.tid_interleave_examples));
        }
    }
    (n, ex)
}
