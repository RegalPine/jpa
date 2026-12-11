//! 真 JVM 双通道 Thread Dump 差分（WP-P7-009 的实证面；POC-13 臂 5 / POC-14 F 臂）。
//!
//! # 为什么单测不够
//!
//! `src/thread_dump.rs` 的 31 条用例全部跑在脚本化假源上。它们能证明**判定逻辑**
//! （ABSENT 三分、差分口径、失败分类顺序），但证不了「假源里写的那些形状就是 HotSpot
//! 真产出的形状」。特别是「ownable 段由 `-l` 决定而不是由 jcmd/jstack 决定」这一条——
//! 它推翻了计划 §Stage 5 与 `JPA-04-007:34/:368` 的原文口径（P3 **D-33** 已就地更正，
//! 见 P7 入口文档 **D-156**）。推翻规范原文的结论必须有真机证据，不能只把手工 shell
//! 观察写成代码注释。
//!
//! # 门控（`JPA-07-009 §5.5`）
//!
//! 需要三个环境变量，缺任何一个 ⇒ 打印 `SKIPPED` 并返回（**测试仍为绿**：「本机没装
//! `jstack`」不是代码缺陷）。但台账里这一步是 SKIPPED 而不是 PASS——落账与退出码 2 由
//! `java/smoke.sh` 负责，脚本还要写明「本结论来自缺臂环境」。
//!
//! | 变量 | 含义 |
//! |---|---|
//! | `JPA_TD_PID` | 一台**持有 `java.util.concurrent` 锁**的活 JVM（`com.jpa.smoke.LockTarget`） |
//! | `JPA_TD_JCMD` | `jcmd` 绝对路径 |
//! | `JPA_TD_JSTACK` | `jstack` 绝对路径 |
//! | `JPA_TD_MAJOR` | 目标 major（默认 21；只影响 `-e`，本文件的通道都不带 `-e`） |
//! | `JPA_TD_HELD` | 目标自述的持锁线程数（默认 2 = `LockTarget.HOLDERS`） |
//! | `JPA_TD_ROUNDS` | F 臂重复轮数（默认 3） |
//!
//! 已设置但取值非法（PID 不是数）⇒ **报错**而不是跳过：静默退化成假绿是这一类门控
//! 唯一真正的风险。

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration as StdDuration;

use jpa_collector_attach::discovery::SystemCommandRunner;
use jpa_collector_attach::thread_dump::{
    thread_name_of, CapturePlan, Channel, Completeness, DiffVerdict, DumpFlags, DumpGap,
    DumpOutcome, DumpPair, DumpTool, OwnableAbsence, SeriesCost, ThreadDumpProbe,
    ThreadDumpSnapshot, VirtualThreadVisibility, OWNABLE_HEADER,
};
use jpa_domain::capability::UnavailableReason;
use jpa_kernel::{QualityState, Timestamp};

/// 一次真机采集的全部结论，进程内只跑一遍。
///
/// 复用而不是每个用例各起一轮：`Thread.print` 每轮都要在目标上打一次 safepoint，
/// 六个用例各采一遍等于把停顿翻六倍；更要紧的是相邻两轮的读数可能不一致，那会让
/// 「同一台目标上两通道同构」这条断言到底在测通道差异还是时间差异说不清楚。
struct Fixture {
    /// 目标 PID
    pid: u32,
    /// `jcmd` 路径（后续用例还要单独构造计划，不能只留一次性读数）
    jcmd: PathBuf,
    /// `jstack` 路径
    jstack: PathBuf,
    /// 目标 major
    major: u32,
    /// 三通道归因计划（`jcmd` 裸 / `jcmd -l` / `jstack -l`）
    attribution: DumpPair,
    /// 两通道带 `-l` 的差分（最后一轮）
    pair: DumpPair,
    /// 重复快照开销（POC-14 F 臂，`rounds` 轮累计）
    cost: SeriesCost,
    /// F 臂轮数
    rounds: usize,
}

impl Fixture {
    /// 按「工具 + 是否带 `-l`」在归因结果里取快照。
    fn snapshot(&self, tool: DumpTool, ownable: bool) -> Option<&ThreadDumpSnapshot> {
        find(&self.attribution, tool, ownable)
    }
}

/// 按通道形状取快照。用 `(tool, ownable)` 而不是下标，通道顺序将来改动时用例不会错位。
fn find(pair: &DumpPair, tool: DumpTool, ownable: bool) -> Option<&ThreadDumpSnapshot> {
    pair.outcomes.iter().find_map(|outcome| {
        let snapshot = outcome.snapshot()?;
        (snapshot.channel.tool == tool && snapshot.channel.flags.ownable == ownable)
            .then_some(snapshot)
    })
}

/// 缺失即跳过（`None`），取值非法即 panic。
fn gate(var: &str) -> Option<String> {
    match std::env::var(var) {
        Ok(value) if !value.trim().is_empty() => Some(value),
        _ => {
            eprintln!(
                "SKIPPED：{var} 未设置 ⇒ 没有真机目标。按 JPA-07-009 §5.5 记 SKIPPED 而非 PASS，\
                 且本结论来自缺臂环境。"
            );
            None
        }
    }
}

fn fixture() -> Option<&'static Fixture> {
    static FIXTURE: OnceLock<Option<Fixture>> = OnceLock::new();
    FIXTURE.get_or_init(build).as_ref()
}

/// 把一轮的开销并进累计值。不写进 `SeriesCost` 是因为 crate 内的 `observe` 面向的是
/// 「一组快照」，而跨轮累计是集成侧的口径。
fn merge(cost: &mut SeriesCost, round: &SeriesCost) {
    cost.captured += round.captured;
    cost.absent += round.absent;
    cost.total += round.total;
    cost.slowest = cost.slowest.max(round.slowest);
    cost.bytes += round.bytes;
}

fn build() -> Option<Fixture> {
    let raw_pid = gate("JPA_TD_PID")?;
    let pid: u32 = raw_pid.trim().parse().unwrap_or_else(|err| {
        panic!("JPA_TD_PID={raw_pid} 不是合法 PID（{err}）：宁可红，也不许静默跳过")
    });
    let jcmd = PathBuf::from(gate("JPA_TD_JCMD")?);
    let jstack = PathBuf::from(gate("JPA_TD_JSTACK")?);
    let major = gate("JPA_TD_MAJOR").map_or(21, |value| value.trim().parse().unwrap_or(21));
    let rounds = gate("JPA_TD_ROUNDS")
        .map_or(3, |value| value.trim().parse().unwrap_or(3))
        .max(1);

    let runner = SystemCommandRunner;
    let now = Timestamp::now();
    let attribution_plan = CapturePlan {
        channels: &Channel::ATTRIBUTION_CHANNELS,
        jcmd: Some(jcmd.clone()),
        jstack: Some(jstack.clone()),
        major,
        timeout: StdDuration::from_secs(30),
    };
    let attribution = ThreadDumpProbe::new(&runner, attribution_plan).capture_all(pid, now.clone());

    // 差分只在两路都带 `-l` 时成立，所以单独一条两通道计划（`ATTRIBUTION_CHANNELS` 的
    // 前三路里含裸 jcmd，`diff()` 对它会直接给 NotComparable）。
    let pair_channels = [
        Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING),
        Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING),
    ];
    let pair_plan = CapturePlan {
        channels: &pair_channels,
        jcmd: Some(jcmd.clone()),
        jstack: Some(jstack.clone()),
        major,
        timeout: StdDuration::from_secs(30),
    };
    let probe = ThreadDumpProbe::new(&runner, pair_plan);
    let mut cost = SeriesCost::default();
    let mut pair = probe.capture_all(pid, now);
    merge(&mut cost, &SeriesCost::observe(&pair));
    for _ in 1..rounds {
        pair = probe.capture_all(pid, Timestamp::now());
        merge(&mut cost, &SeriesCost::observe(&pair));
    }

    Some(Fixture {
        pid,
        // 路径要留在 Fixture 里：后续用例还要单独构造采集计划（模拟缺臂、探测非法 PID）。
        jcmd,
        jstack,
        major,
        attribution,
        pair,
        cost,
        rounds,
    })
}

fn held_expected() -> usize {
    std::env::var("JPA_TD_HELD")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(2)
}

/// §8.2 第 3 条点名的回归断言的真机版：固定目标只改标志。
#[test]
fn the_long_listed_flag_decides_ownable_on_a_real_jvm() {
    let Some(fix) = fixture() else { return };
    let plain = fix
        .snapshot(DumpTool::Jcmd, false)
        .expect("归因计划第一路必须是裸 jcmd");
    let jcmd_long = fix
        .snapshot(DumpTool::Jcmd, true)
        .expect("归因计划第二路必须是 jcmd -l");
    let jstack_long = fix
        .snapshot(DumpTool::JStack, true)
        .expect("归因计划第三路必须是 jstack -l");

    // 裸 jcmd：缺席原因必须是「未使用 -l」，既不是「不支持」也不是「无持有」。
    assert_eq!(plain.ownable(), OwnableAbsence::FlagMissing);
    let probe = plain.ownable().probe("jcmd Thread.print", "真机归因计划");
    assert!(
        probe.value.is_none() && !probe.is_available(),
        "缺 -l 必须读成 ABSENT 而不是 0（读到 Some(0) 就是把手段缺口写成事实）：{probe:?}"
    );
    assert_eq!(plain.counts.ownable_headers, 0);
    assert!(
        !plain.text.contains(OWNABLE_HEADER),
        "裸 jcmd 的正文里竟有 ownable 段头，说明本机行为与实测第 1 条不符"
    );

    // 带 -l 的两路都必须真的有段。
    assert!(jcmd_long.text.contains(OWNABLE_HEADER));
    assert!(jstack_long.text.contains(OWNABLE_HEADER));
    assert!(
        jcmd_long.counts.ownable_headers > 0 && jstack_long.counts.ownable_headers > 0,
        "带 -l 却一条段头都没有：{} / {}",
        jcmd_long.counts.ownable_headers,
        jstack_long.counts.ownable_headers
    );
    // 关键归因：同一工具只加一个 `-l`，段头数从 0 变成 >0。
    assert!(
        jcmd_long.counts.ownable_headers > plain.counts.ownable_headers,
        "归因失败：jcmd 加 -l 后段头数没变（{} → {}），决定因素就不是 -l",
        plain.counts.ownable_headers,
        jcmd_long.counts.ownable_headers
    );
    // 实测第 2 条：两通道带 -l 同构（段头与持有条目都相等）。
    assert_eq!(
        jcmd_long.counts.ownable_headers, jstack_long.counts.ownable_headers,
        "两条 -l 通道给出的段头数不同"
    );
    assert_eq!(
        jcmd_long.counts.ownable_held_rows, jstack_long.counts.ownable_held_rows,
        "两条 -l 通道给出的持有条目数不同"
    );
}

/// 实测第 2/3 条：两通道带 `-l` 同构，唯一差异是 jcmd 多一条 `<pid>:` 行。
#[test]
fn two_long_listed_channels_agree_apart_from_the_pid_line() {
    let Some(fix) = fixture() else { return };
    match fix.pair.diff() {
        DiffVerdict::Consistent { line_delta } => {
            assert_eq!(
                line_delta, 1,
                "两通道都带 -l 且计数一致，行数差却不是 1 ⇒ 差分口径需要复核（实测第 3 条）"
            );
        }
        DiffVerdict::Diverged {
            thread_block_delta,
            ownable_delta,
            held_delta,
        } => panic!(
            "同一台静态目标上两通道不一致：块差 {thread_block_delta} / 段头差 {ownable_delta} / 持有差 {held_delta}"
        ),
        DiffVerdict::NotComparable { reason } => panic!("两条都带 -l 却判为不可比对：{reason}"),
    }
    let left = fix.pair.outcomes[0].snapshot().expect("jcmd 路必须成功");
    let right = fix.pair.outcomes[1].snapshot().expect("jstack 路必须成功");
    let pid_line = format!("{}:", fix.pid);
    assert!(
        left.text.starts_with(&pid_line),
        "jcmd 正文首行应是 `{pid_line}`（实测第 3 条），实际是 {:?}",
        left.text.lines().next()
    );
    assert!(!right.text.starts_with(&pid_line));
    // VM 版本行两通道都有且逐字相同，否则 identity 分量组第 5 项的两个来源合不上。
    assert_eq!(
        left.counts.vm_version_line, right.counts.vm_version_line,
        "两条通道报的不是同一个 VM 版本"
    );
    assert!(left.counts.vm_version_line.is_some());
}

/// 目标自述的装载数必须在 dump 里数得出来，否则「差分」是 0 == 0 的假绿。
///
/// 断言为什么按线程名而不按总量（真机跑出的第一个碰撞）：总量对不上并非解析错——
/// 本工具为了拿本地连接器已在目标里起了 JMX 代理，代理自己的 `"RMI TCP Accept-0"`
/// 也持有一把 `ReentrantLock`（JDK 21 臂实测 3 条 vs 目标自述 2 个，JDK 8 臂则是 2 条）。
/// 「持有条目 == holder 数」这种写法会把工具自己的可见影响当成被测负载的，既脆又失真。
#[test]
fn the_held_locks_the_target_claims_are_countable() {
    let Some(fix) = fixture() else { return };
    let long = fix
        .snapshot(DumpTool::Jcmd, true)
        .expect("jcmd -l 必须成功");
    let expected = held_expected();
    let block_names: Vec<&str> = long
        .text
        .lines()
        .filter(|line| line.starts_with('"'))
        .filter_map(thread_name_of)
        .collect();
    // 1. 目标自述的每一台 holder 都必须「看得见且真持有」。
    for index in 0..expected {
        let name = format!("lock-holder-{index}");
        assert!(
            block_names.contains(&name.as_str()),
            "目标自述装了 {name}，快照里却没有这台线程"
        );
        assert_eq!(
            long.counts.holds_of(&name),
            1,
            "{name} 应当恰好持有一条 ownable synchronizer"
        );
    }
    // 2. 等锁线程必须看得见但不得被算成持有（AQS 与 monitor 是两个实体）。
    let waiters: Vec<&&str> = block_names
        .iter()
        .filter(|name| name.starts_with("lock-waiter-"))
        .collect();
    assert!(
        !waiters.is_empty(),
        "快照里一台 lock-waiter-* 都没有，说明目标负载没起对"
    );
    for name in &waiters {
        assert_eq!(
            long.counts.holds_of(name),
            0,
            "{name} 在等锁而不是持锁：`parking to wait for` 不得进持有计数"
        );
    }
    // 3. 多出来的持有条目必须能归因到「不是负载线程」的头上，并写进报告。
    let (injected_rows, injected): (usize, Vec<&str>) = long
        .counts
        .held_by_thread
        .iter()
        .filter(|(name, _)| !name.starts_with("lock-holder-"))
        .map(|(name, held)| (name.as_str(), *held))
        .fold((0, Vec::new()), |mut acc, (name, held)| {
            acc.1.push(name);
            acc.0 += held;
            acc
        });
    let holder_rows: usize = long
        .counts
        .held_by_thread
        .iter()
        .filter(|(name, _)| name.starts_with("lock-holder-"))
        .map(|(_, held)| held)
        .sum();
    assert_eq!(
        holder_rows, expected,
        "lock-holder-* 的持有条目总和必须正好等于目标自述的 holder 数"
    );
    assert_eq!(
        long.counts.ownable_held_rows,
        holder_rows + injected_rows,
        "归因与总量不自洽：持有 {} 条，归因却是 {:?}",
        long.counts.ownable_held_rows,
        long.counts.held_by_thread
    );
    eprintln!(
        "自持锁注入：目标自述 holder {expected} 台，快照持有 {} 条，其中非负载线程 {injected:?}",
        long.counts.ownable_held_rows
    );
    assert!(
        long.counts.ownable_none_rows + long.counts.ownable_held_rows
            <= long.counts.ownable_headers,
        "段内行数超过段头数，说明扫描把不属于该段的行算了进来"
    );
    assert!(
        long.counts.ownable_headers <= long.counts.thread_blocks,
        "段头数多于线程块数：扫描把非线程行当成了块首（{} > {}）",
        long.counts.ownable_headers,
        long.counts.thread_blocks
    );
    // AQS 等待写作 `parking to wait for`，与 monitor 的 `waiting to lock` 是两个不同
    // 实体（JPA-04-007 §8.3）。目标只用 ReentrantLock，所以前者必须有。
    assert!(
        long.text.contains("parking to wait for"),
        "等锁线程在 dump 里没有 AQS 等待形状，说明目标负载没起对"
    );

    // 虚拟线程：真机拿不到就必须读 ABSENT，不许读成 0（实测第 4 条）。
    // 真机陷阱：快照里能 grep 到 `VirtualThread` 字样（载体辅助线程），旧判据
    // 就会把 0 台报成 1 台，所以这里两分支都要真断到。
    match long.virtual_threads() {
        VirtualThreadVisibility::NotVisible {
            carrier_helper_rows,
        } => {
            let probe = long.virtual_threads().probe("jcmd Thread.print -l");
            assert!(
                probe.value.is_none() && !probe.is_available(),
                "虚拟线程不可见却带着数值：{probe:?}"
            );
            assert_eq!(
                probe.reason,
                Some(UnavailableReason::OutOfScope),
                "虚拟线程 ABSENT 的口径应为 OutOfScope（D-157）"
            );
            // 目标自述装了 4 台虚拟线程，而带 `virtual` 修饰的线程块为 0；
            // 如果哪天机器上真列出了虚拟线程，这条就会红，提醒重新审订口径。
            println!(
                "真机虚拟线程可见性：0 台列出（目标自述 4 台），载体辅助字样 {carrier_helper_rows} 行"
            );
        }
        VirtualThreadVisibility::Marked(rows) => {
            // 别的 JDK 可能列出未挂载虚拟线程；这里只要求「有标记就给计数」，
            // 不把本机的 0 写成普适断言——那正是下一轮的假红来源。
            assert!(rows > 0);
        }
    }
}

/// 实测第 5 条：失败回执的 stdout 里也带整段异常文本，成功判据只能是退出码。
#[test]
fn a_pid_that_is_not_an_attachable_jvm_is_a_gap_not_a_dump() {
    let Some(fix) = fixture() else { return };
    let runner = SystemCommandRunner;
    let channels = [Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING)];
    let plan = CapturePlan {
        channels: &channels,
        jcmd: Some(fix.jcmd.clone()),
        jstack: None,
        major: fix.major,
        timeout: StdDuration::from_secs(30),
    };
    // 一个不可能属于可 attach JVM 的 PID：attach 层会失败，并把异常栈打到 stdout。
    let outcome =
        ThreadDumpProbe::new(&runner, plan).capture(channels[0], u32::MAX, Timestamp::now());
    // 借位匹配：`let-else` 的 else 分支里还要读 `outcome`，按值匹配会把它 move 掉。
    let DumpOutcome::Absent { gap, .. } = &outcome else {
        let snapshot = outcome.snapshot().expect("上一行已排除缺口");
        panic!(
            "PID {} 竟被当成可采集目标（正文 {} 字节）——成功判据用错了（正文非空 ≠ 成功）",
            snapshot.pid, snapshot.counts.bytes
        );
    };
    assert!(
        !gap.is_dependency_gap(),
        "目标不可达被误分类成依赖缺失（{gap:?}）：门禁会把这一步记成 SKIPPED 而不是 FAIL"
    );
    assert!(
        !matches!(gap, DumpGap::ToolMissing { .. }),
        "jcmd 路径真实存在，不该报 TOOL_MISSING：{gap:?}"
    );
    if matches!(gap, DumpGap::ProbeFailed { detail } if detail.is_empty()) {
        panic!("ProbeFailed 必须带原文，不许只留「失败」二字");
    }
}

/// §8.2 第 4 条 + `JPA-07-009 §5.5` 的接口：单源缺失 ⇒ PARTIAL 并披露是哪一路。
#[test]
fn an_unavailable_tool_is_a_partial_result_with_a_dependency_gap() {
    let Some(fix) = fixture() else { return };
    let runner = SystemCommandRunner;
    let plan = CapturePlan {
        channels: &Channel::DEFAULT_CHANNELS,
        jcmd: Some(fix.jcmd.clone()),
        // 刻意不给 jstack：模拟「本机没装」那一类臂缺失。
        jstack: None,
        major: fix.major,
        timeout: StdDuration::from_secs(30),
    };
    // 两个口径必须分开：计划侧的契约声明（§8.2 第 1 条）仍然成立，而结果侧确实
    // 一个 -l 样本也没拿到——正是这个落差让 PARTIAL 成为必需而不是装饰。
    assert!(
        plan.long_listing_declared(),
        "§8.2 第 1 条：采集契约必须显式声明至少一路带 -l，与本机装了什么无关"
    );
    let pair = ThreadDumpProbe::new(&runner, plan).capture_all(fix.pid, Timestamp::now());
    let gaps = pair.gaps();
    assert_eq!(gaps.len(), 1, "只少了 jstack，缺口数应是 1：{gaps:?}");
    let (channel, gap) = gaps[0];
    assert_eq!(channel.tool, DumpTool::JStack);
    assert!(
        gap.is_dependency_gap(),
        "未提供路径必须是依赖缺口（SKIPPED）而不是采集失败（FAIL）：{gap:?}"
    );
    assert!(
        gap.needs_other_channel(),
        "换手段（另一路）才解决，重试同一条命令没有意义"
    );
    assert_eq!(
        pair.completeness(),
        Completeness::Partial(vec!["jstack → TOOL_MISSING".to_string()]),
        "PARTIAL 必须披露缺的是哪一路的什么（§8.2 第 4 条）"
    );
    assert_eq!(
        pair.completeness().quality(),
        QualityState::Inferred,
        "缺一路就不能给 Verified"
    );
    assert!(
        !pair.has_long_listing(),
        "缺的正是唯一带 -l 的那一路，结果侧就不该声称有 -l：把计划声明当成本轮读数，\
         PARTIAL 就会被读成完整"
    );
    // 另一路（裸 jcmd）成功且不是依赖缺口——同一轮里两种性质必须分得开。
    let dependency_gaps = fix
        .pair
        .outcomes
        .iter()
        .filter(|outcome| outcome.is_dependency_gap())
        .count();
    assert_eq!(dependency_gaps, 0, "两路 -l 的真采集里不该有依赖缺口");
}

/// 负控制：默认计划（`jcmd` 裸 + `jstack -l`）在真机上**必须**判为不可比对。
///
/// 这条是整套双通道口径里最容易退化成假结论的一处：计划 §Stage 5 写定的默认两路
/// 本身标志就不对等，拿它做数值比对就是把「少一个 `-l`」读成「两条通道差 N 条锁」——
/// POC-11 首轮的错误结论就是这个形状（P3 D-33）。
#[test]
fn the_default_plan_is_not_numerically_comparable_on_a_real_jvm() {
    let Some(fix) = fixture() else { return };
    let runner = SystemCommandRunner;
    let plan = CapturePlan {
        channels: &Channel::DEFAULT_CHANNELS,
        jcmd: Some(fix.jcmd.clone()),
        jstack: Some(fix.jstack.clone()),
        major: fix.major,
        timeout: StdDuration::from_secs(30),
    };
    let pair = ThreadDumpProbe::new(&runner, plan).capture_all(fix.pid, Timestamp::now());
    assert_eq!(
        pair.captured(),
        2,
        "两路都得真采到手，否则这条反证不成立：{:?}",
        pair.gaps()
    );
    match pair.diff() {
        DiffVerdict::NotComparable { reason } => assert!(
            reason.contains("-l"),
            "不可比对的理由必须指向标志而不是别的：{reason}"
        ),
        other => panic!("默认计划被判成可比对（{other:?}）：这就是把标志差异读成通道差异"),
    }
    // 两路的 ownable 读数本就不同源：一路是 FlagMissing，一路是有段。
    let plain = find(&pair, DumpTool::Jcmd, false).expect("默认计划第一路是裸 jcmd");
    let long = find(&pair, DumpTool::JStack, true).expect("默认计划第二路是 jstack -l");
    assert_eq!(plain.ownable(), OwnableAbsence::FlagMissing);
    assert!(
        matches!(long.ownable(), OwnableAbsence::Present { headers, .. } if headers > 0),
        "带 -l 的 jstack 却没有段：{:?}",
        long.ownable()
    );
}

/// POC-14 **F 臂**（Thread Dump 开销）的可复跑数据面。
#[test]
fn repeated_snapshots_have_a_measurable_cost() {
    let Some(fix) = fixture() else { return };
    assert_eq!(
        fix.cost.captured + fix.cost.absent,
        fix.rounds * 2,
        "F 臂统计的样本数与计划不符：{:#?} / rounds={}",
        fix.cost,
        fix.rounds
    );
    assert_eq!(
        fix.cost.absent, 0,
        "真机重复快照一旦出现缺口就不该拿来算开销均值（会把超时当快样本）：{:#?}",
        fix.cost
    );
    assert!(
        fix.cost.bytes > 0 && fix.cost.mean_millis() > 0,
        "开销读数为 0 说明耗时根本没接上：{:#?}",
        fix.cost
    );
    assert!(
        fix.cost.total >= fix.cost.slowest,
        "累计耗时小于最慢单轮，统计口径错了：{:#?}",
        fix.cost
    );
    println!(
        "F 臂：{} 轮 × 2 通道，均值 {} ms，最慢 {:?}，累计正文 {} 字节",
        fix.rounds,
        fix.cost.mean_millis(),
        fix.cost.slowest,
        fix.cost.bytes
    );
}
