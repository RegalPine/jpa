//! 双通道 Thread Dump 采集（JPA-WP-P7-009；计划 §Stage 5；`JPA-04-007 §8.2`）。
//!
//! # 本模块只做一件事：把两段原文安全地取回来，并说清每段缺了什么
//!
//! **不解析**。线程块、栈帧、monitor 地址、`Locked ownable synchronizers` 的条目语义
//! 全部归 `jpa-parser-thread-dump`（计划 §Stage 1 的依赖禁边：collector 不得依赖
//! parser-\*）。本模块里的计数只服务两个目的——**完整性判定**与**两通道差分**。
//! 锁对象地址、锁类名、栈帧结构一个都不往外传；唯一的例外是持有归因里的**线程名**，
//! 而它只是块首行原文的投影（不推断、不解析，见实测第 7 条），且正文本身就是逐字交
//! 给 parser 的，名字并不是新增泄漏面。
//!
//! # 七条实测事实（2026-12-04 本机，JDK 21.0.13.1+2 Temurin arm64 + JDK 8u202 x86_64）
//!
//! 这七条决定了下面的类型形状，写错就是把结论造假：
//!
//! 1. **ownable 段由 `-l` 决定，不由命令决定**。固定同一进程只改标志：
//!    `jcmd Thread.print` **0** / `jcmd Thread.print -l` **15** / `jstack` **0** /
//!    `jstack -l` **15**；JDK 8u202 同为 0/14/0/14。⇒ 计划 §Stage 5 写的
//!    「ownable synchronizers 只有 `jstack -l` 才输出」是 POC-11 首轮**双变量混淆**
//!    的残留，P3 **D-33** 已就地更正，`JPA-04-007 §8.2` 的原文行尚未回写
//!    （见 P7 入口文档 **D-156**）。ABSENT 纪律本身完全成立，只是挂靠点从
//!    「缺 `jstack`」改成「缺 `-l`」。
//! 2. **两通道带 `-l` 时给出同构结果**（22 线程块 / 15 段头 / 1 条持有，完全相等）。
//!    所以双通道不是「各拿一半」，而是**交叉核对**——它的真价值在第 3 条。
//! 3. **`jcmd` 首行多一条 `<pid>:`**，其余形状相同（两通道都有时间戳行与
//!    `Full thread dump …` 行）。行数差恒为 **1**，且**不是**内容差异。
//! 4. **JDK 21 的 `Thread.print` 只接受 `-l` 与 `-e`；`virtual` 不是合法参数**
//!    （实测 `Unknown argument 'virtual'`）。4 台虚拟线程在**两通道快照里 0 出现**
//!    ⇒ 「Thread Dump 含虚拟线程标记」在本平台**拿不到**，必须读 ABSENT，
//!    不得读成「目标没有虚拟线程」（`JPA-04-007 §1` 第 3 条）。真机
//!    （`com.jpa.smoke.LockTarget`，`virtuals_mode=ofVirtual`）另有一条陷阱：快照里
//!    **能** grep 到 `VirtualThread` 字样，但命中的是载体辅助线程
//!    `"VirtualThread-unparker"`（两通道各 1 行），而带 `virtual` 修饰的线程块是 0 个
//!    ⇒ 计数判据必须是**线程块首行的 `virtual` token**，不能是文本 grep，否则
//!    会把「0 台可见」报成「1 台可见」，正好违反同一规范条的「逻辑线程与载体
//!    线程分离」。
//! 5. **失败判定只能靠退出码**：不存在的 PID 时 `jcmd` rc=**1** 且 **stdout 里带完整
//!    `AttachNotSupportedException` 栈**；而成功的 dump 正文里也能 grep 到 `exception`
//!    字样。⇒ 既不能用「stdout 含 Exception」判失败，也不能用「stdout 非空」判成功。
//! 6. **`-XX:+DisableAttachMechanism` 的形状与「进程不存在」不同**：前者是
//!    `The VM does not support the attach mechanism`，后者是
//!    `state is not ready to participate in attach handshake`。两者必须分开归类，
//!    否则「目标主动禁用」会被统计成「目标已退出」——那正是最需要被诊断的一类实例。
//! 7. **持有条目数 ≠ 目标装载的 holder 数**。同一台 `LockTarget`（自述 `holders=2`），
//!    不起代理时 `jcmd Thread.print -l` 数出 **2** 条持有，而本工具为拿本地连接器起过
//!    JMX 代理后再数是 **3** 条——多出来那把属于代理自己拉起的
//!    `"RMI TCP Accept-0"`。⇒ 持有数必须**归因到线程名**（[`SectionCounts::held_by_thread`]），
//!    不能只留一个总量：总量断言会在真机上飘（本轮真机第一条红就是这个），而归因既能
//!    钉住「目标自述的 holder 全看得见」，又能如实披露「诊断动作对被测快照的自污染」
//!    （`JPA-05-007` 要求的对目标可见影响）。另注意 `- parking to wait for` 是等锁不是
//!    持锁（[`lists_thread`] 用来区分「无持有」与「不在快照里」）。
//!
//! # `JPA-04-007 §8.2` 四条硬性要求的落点
//!
//! | 规范条 | 落点 |
//! |---|---|
//! | 1 采集契约显式声明 Synchronizer 需 `-l` | [`DEFAULT_CHANNELS`] + [`plan_satisfies_long_listing`] |
//! | 2 缺段产出 ABSENT 且带三种原因之一 | [`OwnableAbsence`]（`FlagMissing` / `UnsupportedByTool` / 有段但无持有） |
//! | 3 回归断言钉住该差异 | 用例 `the_long_listed_flag_decides_ownable_not_the_tool` |
//! | 4 任一源缺段则归一结果标 PARTIAL 并披露 | [`CapturePlan::completeness`] → [`Completeness::Partial`] |

use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

use jpa_domain::capability::{ProbeValue, UnavailableReason};
use jpa_kernel::{JpaError, QualityState, Timestamp};

use crate::discovery::{CommandOutput, CommandRunner};

/// `Locked ownable synchronizers` 的段标题（`JPA-04-007 §8.1` 表末行）。
pub const OWNABLE_HEADER: &str = "Locked ownable synchronizers:";

/// 段内「该线程无持有」的占位行（与真实持有条目互斥，用来分 ABSENT 的原因）。
pub const OWNABLE_NONE_ROW: &str = "- None";

/// JVM 自检死锁段的标题串（POC-11 夹具 `deadlock-l.txt` 实测 1 处）。
pub const DEADLOCK_HEADER: &str = "Found one Java-level deadlock";

/// `jstack` 的 VM 版本行前缀（identity 分量组第 5 项的唯一直接来源之一）。
pub const VM_VERSION_PREFIX: &str = "Full thread dump ";

/// `-XX:+DisableAttachMechanism` 的目标侧回执串（实测第 6 条）。
pub const DISABLED_MARKER: &str = "does not support the attach mechanism";

/// 进程不存在 / 已退时的回执串（实测第 6 条的另一半）。
pub const GONE_MARKER: &str = "not ready to participate in attach handshake";

/// 属主或权限不符的回执串。真拿到才用，不许凭「attach 失败」就套上去。
pub const PERMISSION_MARKER: &str = "Only attach connections from the same uid";

/// 单次快照的字节上限。超过就截断并标 PARTIAL——不是静默丢弃（§8.2 第 4 条）。
pub const MAX_DUMP_BYTES: usize = 32 * 1024 * 1024;

/// 单通道快照的默认等待上限。`jcmd` 在目标 safepoint 卡住时会一直挂着，
/// 无超时的采集会把整个诊断流程拖死（`discovery.rs` 同一纪律）。
pub const DEFAULT_TIMEOUT: StdDuration = StdDuration::from_secs(30);

/// 采集工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpTool {
    /// `jcmd <pid> Thread.print […]`
    Jcmd,
    /// `jstack […] <pid>`
    JStack,
}

impl DumpTool {
    /// 通道标签（进来源命令与证据串）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Jcmd => "jcmd",
            Self::JStack => "jstack",
        }
    }

    /// 两通道全集（`DEFAULT_CHANNELS` 的基数锚点）。
    pub const ALL: [DumpTool; 2] = [Self::Jcmd, Self::JStack];
}

/// 快照标志位。**只有 `ownable` 会改变数据可得性**（实测第 1 条），
/// `extended` 只增加每线程的 `allocated=` / `defined_classes=` 字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DumpFlags {
    /// `-l`：输出 `Locked ownable synchronizers` 段
    pub ownable: bool,
    /// `-e`：扩展线程信息（JDK 8 的 `Thread.print` **不支持**，见 [`DumpFlags::supported_by`]）
    pub extended: bool,
}

impl DumpFlags {
    /// 带 `-l` 的标志（唯一合法的 ownable 采集形态）。
    pub const LONG_LISTING: Self = Self {
        ownable: true,
        extended: false,
    };

    /// 不带任何标志的裸快照。
    pub const PLAIN: Self = Self {
        ownable: false,
        extended: false,
    };

    /// 该标志组合在这台 JDK 上是否被工具接受（实测第 4/5 条）。
    ///
    /// 这不是装饰：把 `-e` 发给 JDK 8 的 `Thread.print` 会得到一条
    /// `Unknown argument` 而不是 dump，若不预判就会被记成「采集失败」。
    #[must_use]
    pub const fn supported_by(self, tool: DumpTool, major: u32) -> bool {
        if !self.extended {
            return true;
        }
        match tool {
            // JDK 8 的 Thread.print 只列了 -l；jstack 8u202 连 -e 都没有（只有 -l/-F/-m）。
            DumpTool::Jcmd => major >= 21,
            DumpTool::JStack => major >= 21,
        }
    }
}

/// 一条采集通道 = 工具 + 标志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel {
    /// 工具
    pub tool: DumpTool,
    /// 标志
    pub flags: DumpFlags,
}

impl Channel {
    /// 构造通道。
    #[must_use]
    pub const fn new(tool: DumpTool, flags: DumpFlags) -> Self {
        Self { tool, flags }
    }

    /// 计划 §Stage 5 规定的默认双通道：`jcmd Thread.print`（裸）+ `jstack -l`。
    ///
    /// 保留裸 `jcmd` 一路**不是**疏漏：它正是「缺 `-l` ⇒ 该段 ABSENT」的对照臂，
    /// 有了它，`UnsupportedByTool` 与 `FlagMissing` 才能在真机上分开验证。
    pub const DEFAULT_CHANNELS: [Channel; 2] = [
        Channel {
            tool: DumpTool::Jcmd,
            flags: DumpFlags::PLAIN,
        },
        Channel {
            tool: DumpTool::JStack,
            flags: DumpFlags::LONG_LISTING,
        },
    ];

    /// 只取 ownable 段的三通道（第三路 `jcmd Thread.print -l` 用来把归因钉在标志上）。
    pub const ATTRIBUTION_CHANNELS: [Channel; 3] = [
        Channel {
            tool: DumpTool::Jcmd,
            flags: DumpFlags::PLAIN,
        },
        Channel {
            tool: DumpTool::Jcmd,
            flags: DumpFlags::LONG_LISTING,
        },
        Channel {
            tool: DumpTool::JStack,
            flags: DumpFlags::LONG_LISTING,
        },
    ];

    /// 该通道是否要求 `-l`。
    #[must_use]
    pub const fn requests_ownable(self) -> bool {
        self.flags.ownable
    }

    /// 实际执行的 argv（**不含** program 自身）。
    ///
    /// 参数顺序按实测：`jcmd <pid> Thread.print [-l] [-e]`，`jstack [-l] [-e] <pid>`。
    /// 反过来写（`jstack <pid> -l`）会被 jstack 当成两个 PID 参数报错。
    #[must_use]
    pub fn argv(self, pid: u32) -> Vec<String> {
        let mut args = Vec::with_capacity(4);
        match self.tool {
            DumpTool::Jcmd => {
                args.push(pid.to_string());
                args.push("Thread.print".to_string());
                if self.flags.ownable {
                    args.push("-l".to_string());
                }
                if self.flags.extended {
                    args.push("-e".to_string());
                }
            }
            DumpTool::JStack => {
                if self.flags.ownable {
                    args.push("-l".to_string());
                }
                if self.flags.extended {
                    args.push("-e".to_string());
                }
                args.push(pid.to_string());
            }
        }
        args
    }

    /// 来源命令串（D-33 改写后的采集约束：「在 dump 头部记来源命令」）。
    #[must_use]
    pub fn provenance(self, program: &Path, pid: u32) -> String {
        let args = self.argv(pid);
        let mut line = program.display().to_string();
        for arg in &args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    }
}

/// 采集不可得的分类。
///
/// 四类必须分开，因为**处置动作完全不同**：换环境 / 换手段 / 放弃本轮 / 提示用户重选目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpGap {
    /// 工具本身不存在（本机没有 `jstack`）⇒ 调用方按 SKIPPED 处理，不得记 PASS
    /// （`JPA-07-009 §5.5`）。
    ToolMissing { program: String, detail: String },
    /// 目标主动禁用 attach（`-XX:+DisableAttachMechanism`）
    DisabledByTarget,
    /// 目标已退出或 PID 不对应一台 JVM
    TargetGone,
    /// 权限不足（真拿到同 uid 限制串才算）
    PermissionDenied,
    /// 命令超时被 kill
    Timeout { millis: u64 },
    /// 其余失败（带原文，不得只留「失败」二字）
    ProbeFailed { detail: String },
    /// 正文超限被截断
    Truncated { bytes: usize },
}

impl DumpGap {
    /// 规范要求的 ABSENT 原因。
    ///
    /// `ToolMissing` 与 `Timeout` 落在 `ServiceNotRunning` 之外，统一走 `ProbeFailed`
    /// 会把「本机没装 jstack」写成可重试；这里逐条给值，不共用一个兜底。
    /// 注意不写 `const`：`ToolMissing` / `ProbeFailed` / `Timeout` 带 String 与元组载荷，
    /// 析构不能在 const 求值里完成（E0493）。收 `&self` 而不是 `self`，调用方才拿得到
    /// 原文 detail。
    #[must_use]
    pub fn reason(&self) -> UnavailableReason {
        match self {
            Self::ToolMissing { .. } => UnavailableReason::NotSupportedOnPlatform,
            Self::DisabledByTarget => UnavailableReason::DisabledByTarget,
            Self::TargetGone => UnavailableReason::ProbeFailed,
            Self::PermissionDenied => UnavailableReason::PermissionDenied,
            Self::Timeout { .. } => UnavailableReason::ProbeFailed,
            Self::ProbeFailed { .. } => UnavailableReason::ProbeFailed,
            Self::Truncated { .. } => UnavailableReason::ProbeFailed,
        }
    }

    /// 是否属于「换手段才能解决」——重试同一个命令没有意义（实测第 6 条的分流依据）。
    #[must_use]
    pub fn needs_other_channel(&self) -> bool {
        matches!(self, Self::ToolMissing { .. } | Self::DisabledByTarget)
    }

    /// 是否属于「依赖缺失」而非「采集失败」：门禁据此写 SKIPPED（退出码 2）而不是 FAIL。
    #[must_use]
    pub fn is_dependency_gap(&self) -> bool {
        matches!(self, Self::ToolMissing { .. })
    }

    /// 短标签（进表格与 JSON）。
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::ToolMissing { .. } => "TOOL_MISSING",
            Self::DisabledByTarget => "DISABLED_BY_TARGET",
            Self::TargetGone => "TARGET_GONE",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::Timeout { .. } => "TIMEOUT",
            Self::ProbeFailed { .. } => "PROBE_FAILED",
            Self::Truncated { .. } => "TRUNCATED",
        }
    }
}

/// 把一次非零退出的输出归成 [`DumpGap`]（实测第 5/6 条）。
///
/// 顺序是刻意的：**先** `DisabledByTarget`，**后** `TargetGone`。两者的消息里都含
/// `attach`，但禁用的回执也出现在「PID 恰好属于一台禁用 attach 的活 JVM」时——
/// 把它判成进程已退就把最有诊断价值的实例从统计表里抹掉了（POC-02 的 B 臂同一结论）。
#[must_use]
pub fn classify_failure(output: &CommandOutput) -> DumpGap {
    let haystack = format!("{}{}", output.stdout, output.stderr);
    if haystack.contains(DISABLED_MARKER) {
        return DumpGap::DisabledByTarget;
    }
    if haystack.contains(GONE_MARKER) || haystack.contains("No such process") {
        return DumpGap::TargetGone;
    }
    if haystack.contains(PERMISSION_MARKER) || haystack.contains("Permission denied") {
        return DumpGap::PermissionDenied;
    }
    DumpGap::ProbeFailed {
        detail: output.failure(),
    }
}

/// 段落存在性探针的读数（**只有计数与一行原文**，不含语义解析结果）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SectionCounts {
    /// 以 `"` 开头的线程块首行数
    pub thread_blocks: usize,
    /// `Locked ownable synchronizers:` 出现次数
    pub ownable_headers: usize,
    /// 段内 `- None` 行数
    pub ownable_none_rows: usize,
    /// 段内真实持有条目行数
    pub ownable_held_rows: usize,
    /// 死锁段标题出现次数
    pub deadlock_headers: usize,
    /// 虚拟线程标记行数：**只数带 `virtual` 修饰的线程块首行**，不数文本提及。
    ///
    /// 真机实测恒为 0（未挂载的虚拟线程不列出），而文本 grep 会命中 1 行
    /// `"VirtualThread-unparker"`——那是载体辅助线程，不是虚拟线程本身。
    pub virtual_marker_rows: usize,
    /// 提及 `VirtualThread` 字样的行数（载体辅助线程与栈帧），只用于 ABSENT 披露。
    pub carrier_helper_rows: usize,
    /// 持有条目按线程名的归因，按首次出现顺序；无名可归的行记到空名条目下。
    ///
    /// 为什么要这一列而不是只看 `ownable_held_rows`：真机实测「持有条目数 == 目标装载
    /// 的 holder 数」这条断言**不成立**。本工具为拿本地连接器而启动的 JMX 代理会往目标
    /// 里再塞一台 `"RMI TCP Accept-0"`，它也持有一把 `ReentrantLock$NonfairSync`（本机
    /// JDK 21.0.13.1 实测：目标自述 2 个 holder，dump 里数出 3 条持有）。只有归因到线程名，
    /// 才能既钉住「目标自述的 holder 全都看得见」，又如实说出「多出来那把是诊断动作自己
    /// 注入的」——后者本身就是 `JPA-05-007` 要披露的对目标的可见影响。
    pub held_by_thread: Vec<(String, usize)>,
    /// `Full thread dump …` 行的原文（两通道都有，实测第 3 条）
    pub vm_version_line: Option<String>,
    /// 正文字节数
    pub bytes: usize,
}

impl SectionCounts {
    /// 对正文做纯计数扫描。
    ///
    /// 这里刻意不用 `grapheme`/`unicode` 处理，也不 trim 后再比：段落判定必须与
    /// `parser-thread-dump` 看到的**同一批字节**一致，否则两边的「段在不在」会分叉。
    #[must_use]
    pub fn scan(text: &str) -> Self {
        let mut counts = Self {
            bytes: text.len(),
            ..Self::default()
        };
        let mut in_ownable = false;
        // 当前线程块的名字；栈帧与段内容都归到它头上，遇到下一个块首行才换。
        let mut current_thread: Option<String> = None;
        for line in text.lines() {
            let is_block = line.starts_with('"');
            if is_block {
                counts.thread_blocks += 1;
                in_ownable = false;
                current_thread = thread_name_of(line).map(str::to_owned);
            }
            if let Some(index) = line.find(OWNABLE_HEADER) {
                counts.ownable_headers += 1;
                // 标题可能与内容同行（`Locked ownable synchronizers: - None` 不出现，
                // 但标题行尾带空白会出现），故只从该串之后开始判段内。
                in_ownable = true;
                let tail = &line[index + OWNABLE_HEADER.len()..];
                if tail.trim().starts_with(OWNABLE_NONE_ROW) {
                    counts.ownable_none_rows += 1;
                    in_ownable = false;
                }
                continue;
            }
            if in_ownable {
                let trimmed = line.trim_start();
                if trimmed.starts_with("- <0x") {
                    counts.ownable_held_rows += 1;
                    let owner = current_thread.clone().unwrap_or_default();
                    match counts
                        .held_by_thread
                        .iter_mut()
                        .find(|(name, _)| *name == owner)
                    {
                        Some((_, held)) => *held += 1,
                        None => counts.held_by_thread.push((owner, 1)),
                    }
                } else if trimmed.starts_with(OWNABLE_NONE_ROW) {
                    counts.ownable_none_rows += 1;
                } else if !trimmed.is_empty() {
                    // 段结束（下一行是栈帧或空行后的新块）。
                    in_ownable = false;
                }
            }
            if line.contains(DEADLOCK_HEADER) {
                counts.deadlock_headers += 1;
            }
            if let Some(rest) = line.strip_prefix(VM_VERSION_PREFIX) {
                counts.vm_version_line = Some(rest.trim_end().to_string());
            }
            if is_block && has_virtual_modifier(line) {
                counts.virtual_marker_rows += 1;
            }
            if line.contains("VirtualThread") || line.contains("virtual thread") {
                counts.carrier_helper_rows += 1;
            }
        }
        counts
    }

    /// 某个线程名持有多少条 ownable synchronizer（没出现过就是 0）。
    ///
    /// 这里返回 0 有两种形状，调用方得自己分清：「这台线程确实无持有」与「这台线程
    /// 根本不在快照里」。后者用 [`lists_thread`] 判别——把「看不见」读成「没持锁」
    /// 正是 `JPA-04-007 §8.2` 第 2 条禁止的那种混淆。
    #[must_use]
    pub fn holds_of(&self, name: &str) -> usize {
        self.held_by_thread
            .iter()
            .find(|(held, _)| held == name)
            .map_or(0, |(_, held)| *held)
    }
}

/// 正文里是否出现过这个名字的线程块（与它有没有持锁无关）。
///
/// 不存进 [`SectionCounts`] 是故意的：完整名字表在一万台线程的快照上会多出一份与正文
/// 同量级的常驻内存，而它只用于少量定向查询（测试与报告里的归属核对）。
#[must_use]
pub fn lists_thread(text: &str, name: &str) -> bool {
    text.lines()
        .filter(|line| line.starts_with('"'))
        .any(|line| thread_name_of(line) == Some(name))
}

/// 线程块首行里的线程名（第一对双引号之间的原文）。
///
/// 只数引号之间的内容，不做转义处理：HotSpot 的块首行形如
/// `"name" #12 [pid] daemon prio=5 …`，名字里出现转义引号在实测两臂都没遇到，
/// 而真要出现也只会归出一个偏短的名字，不会把别的线程算进来。
#[must_use]
pub fn thread_name_of(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// 线程块首行是否带「这是一台虚拟线程」的修饰 token。
///
/// 只看名字引号之后的独立 `virtual` token，不看名字里含不含 `VirtualThread`：真机两
/// 通道里唯一的 `VirtualThread` 命中是载体辅助线程 `"VirtualThread-unparker"`，
/// 把它算成「可见虚拟线程 1 台」就违反 `JPA-04-007 §1` 第 3 条（逻辑线程与载体线程
/// 分离），而那恰好是把 ABSENT 遮成 Available 的一种写法。
#[must_use]
pub fn has_virtual_modifier(line: &str) -> bool {
    let Some(after_quote) = line.strip_prefix('"') else {
        return false;
    };
    let Some(close) = after_quote.find('"') else {
        return false;
    };
    after_quote[close + 1..]
        .split_whitespace()
        .any(|token| token == "virtual" || token == "virtual,")
}

/// `Locked ownable synchronizers` 段的缺席原因（`JPA-04-007 §8.2` 第 2 条的三分）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnableAbsence {
    /// 有段：`headers` 是段头数，`held` 是真实持有条目数。
    ///
    /// `held == 0` 且 `headers > 0` 就是第三种原因——**该线程确实无持有**，
    /// 它与 ABSENT 的区别是「查过且为空」，可以参与统计（计数 0 合法）。
    Present { headers: usize, held: usize },
    /// 第一种原因：**未使用 `-l`**。不得读成「没有显式锁持有」。
    FlagMissing,
    /// 第二种原因：**用了 `-l` 但工具一条段头都没给**（版本或实现不支持）。
    UnsupportedByTool,
}

impl OwnableAbsence {
    /// 按实测形状归类。
    #[must_use]
    pub fn judge(flags: DumpFlags, counts: &SectionCounts) -> Self {
        if !flags.ownable {
            return Self::FlagMissing;
        }
        if counts.ownable_headers == 0 {
            return Self::UnsupportedByTool;
        }
        Self::Present {
            headers: counts.ownable_headers,
            held: counts.ownable_held_rows,
        }
    }

    /// 投影成带出处的探测值。
    #[must_use]
    pub fn probe(
        self,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> ProbeValue<usize> {
        let method = method.into();
        match self {
            // 两通道实测都是「段头数」而非「线程数」，此处 value 取段头数并把它写进
            // evidence，避免与 parser 的「持有条目数」混用同一个字段名。
            Self::Present { headers, held } => {
                let detail = format!("{}（持有 {} 条）", evidence.into(), held);
                ProbeValue::new(headers, QualityState::Observed, method, detail)
            }
            Self::FlagMissing => ProbeValue::absent(
                jpa_domain::capability::CapabilityState::Unavailable,
                UnavailableReason::ProbeFailed,
                method,
                "未使用 -l：该段不由本通道产出，不得读成无持有（JPA-04-007 §8.2 第 2 条）",
            ),
            Self::UnsupportedByTool => ProbeValue::absent(
                jpa_domain::capability::CapabilityState::Unavailable,
                UnavailableReason::NotSupportedOnPlatform,
                method,
                "已使用 -l 但工具未输出任何段头：版本或实现不支持",
            ),
        }
    }
}

/// 虚拟线程可见性（实测第 4 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualThreadVisibility {
    /// 快照里出现了虚拟线程标记行。
    Marked(usize),
    /// 快照里一条都没有：**这不等于目标没有虚拟线程**。
    ///
    /// JDK 21 的两通道快照都不列出未挂载的虚拟线程（真机实测 4 台 parked 虚拟线程
    /// 0 出现），且 `Thread.print` 不接受 `virtual` 参数。故这一路只能读 ABSENT，要
    /// 虚拟线程视角必须换 JFR 一类的持续观测手段。
    ///
    /// `carrier_helper_rows` 是把「为什么文本里看得到 VirtualThread 却算 0 台」说清：
    /// 那几行是载体辅助线程，不是虚拟线程本身。
    NotVisible {
        /// 提及 `VirtualThread` 字样的载体/调度辅助行数
        carrier_helper_rows: usize,
    },
}

impl VirtualThreadVisibility {
    #[must_use]
    pub fn judge(counts: &SectionCounts) -> Self {
        if counts.virtual_marker_rows > 0 {
            Self::Marked(counts.virtual_marker_rows)
        } else {
            Self::NotVisible {
                carrier_helper_rows: counts.carrier_helper_rows,
            }
        }
    }

    /// ABSENT 原因固定为「该通道不输出」而非「不支持/未探测」——`OutOfScope` 是这里
    /// 唯一不撒谎的既有枚举项（`UnavailableReason` 六类里没有「手段不产出该维度」）。
    /// 口径差异登记为 **D-157**。
    #[must_use]
    pub fn probe(self, method: impl Into<String>) -> ProbeValue<usize> {
        let method = method.into();
        match self {
            Self::Marked(rows) => {
                ProbeValue::new(rows, QualityState::Observed, method, "标记行计数")
            }
            Self::NotVisible {
                carrier_helper_rows,
            } => ProbeValue::absent(
                jpa_domain::capability::CapabilityState::Unavailable,
                UnavailableReason::OutOfScope,
                method,
                format!(
                    "Thread Dump 两通道均不列出未挂载的虚拟线程（真机实测 0/4）；快照里 \
                     {carrier_helper_rows} 行 VirtualThread 字样来自载体辅助线程而不是\
                     虚拟线程本身：不得读成目标无虚拟线程"
                ),
            ),
        }
    }
}

/// JVM 自述的死锁段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeadlockReport {
    /// JVM 报了 N 处。
    Reported(usize),
    /// JVM 没报。
    ///
    /// 「没报」**不等于**「没有死锁」：`Thread.print` 的自检只覆盖 monitor 环与部分
    /// ownable synchronizer（`JPA-05-003:905`），且单次快照只能给候选
    /// （`JPA-04-007 §1` 第 5/6 条）。
    NotReported,
}

/// 一次成功的快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDumpSnapshot {
    /// 采集通道
    pub channel: Channel,
    /// 实际执行的来源命令（D-33 的头部要求）
    pub command: String,
    /// 目标 PID
    pub pid: u32,
    /// 采集时刻
    pub taken_at: Timestamp,
    /// 命令耗时（POC-14 F 臂的开销面）
    pub elapsed: StdDuration,
    /// 退出码（成功路径上恒为 0，但保留原值以便复核「0 是怎么来的」）
    pub status: i32,
    /// dump 正文（原样，未加工）
    pub text: String,
    /// 段落计数
    pub counts: SectionCounts,
    /// 正文被截断时的字节数（`None` = 未截断）
    pub truncated_at: Option<usize>,
}

impl ThreadDumpSnapshot {
    /// ownable 段判定。
    #[must_use]
    pub fn ownable(&self) -> OwnableAbsence {
        OwnableAbsence::judge(self.channel.flags, &self.counts)
    }

    /// 虚拟线程可见性。
    #[must_use]
    pub fn virtual_threads(&self) -> VirtualThreadVisibility {
        VirtualThreadVisibility::judge(&self.counts)
    }

    /// 死锁段。
    #[must_use]
    pub fn deadlock(&self) -> DeadlockReport {
        if self.counts.deadlock_headers > 0 {
            DeadlockReport::Reported(self.counts.deadlock_headers)
        } else {
            DeadlockReport::NotReported
        }
    }

    /// 是否带 `-l`。
    #[must_use]
    pub const fn requests_ownable(&self) -> bool {
        self.channel.requests_ownable()
    }

    /// 交给 `parser-thread-dump` 的文档：来源命令头 + 原文（实测第 3 条的形状）。
    ///
    /// 头部用 `#` 起行——`parser-thread-dump` 的 grammar 把非 `"` 开头的行当作文本行，
    /// 所以加注不会污染线程块；这也是「在 dump 头部记来源命令」的最低侵入写法。
    #[must_use]
    pub fn to_document(&self) -> String {
        let mut doc = format!(
            "# source: {}\n# taken_at: {}\n",
            self.command, self.taken_at
        );
        if let Some(bytes) = self.truncated_at {
            doc.push_str(&format!("# TRUNCATED at {bytes} bytes\n"));
        }
        doc.push_str(&self.text);
        doc
    }
}

/// 一次采集的结果（成功或分类后的缺口）。
///
/// 成功一路要背整份正文（`ThreadDumpSnapshot` 里含 `String`），而缺口只需两个小值；
/// 不打箱就是一个 `Vec<DumpOutcome>` 里每条都按最大变体算——1000 轮重复快照的开销
/// 统计面（POC-14 F 臂）会把几百字节的花费付在「没拿到」那几条上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpOutcome {
    /// 取回一段正文
    Captured(Box<ThreadDumpSnapshot>),
    /// 没取到，且能说清为什么
    Absent {
        /// 通道
        channel: Channel,
        /// 分类
        gap: DumpGap,
    },
}

impl DumpOutcome {
    /// 成功时取快照。
    #[must_use]
    pub fn snapshot(&self) -> Option<&ThreadDumpSnapshot> {
        match self {
            Self::Captured(snapshot) => Some(snapshot),
            Self::Absent { .. } => None,
        }
    }
    /// 是否为依赖缺失（门禁据此写 SKIPPED 而不是 FAIL）。
    #[must_use]
    pub fn is_dependency_gap(&self) -> bool {
        matches!(self, Self::Absent { gap, .. } if gap.is_dependency_gap())
    }
}

/// 差分结论（实测第 1/2/3 条的落点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffVerdict {
    /// 两通道的线程块数与 ownable 段头数一致（行数差实测恰为 1，来自 `<pid>:` 头）
    Consistent {
        /// 行数差（实测恒为 1）
        line_delta: i64,
    },
    /// 该段本就不该由某一路产出（缺 `-l`），不参与差分
    NotComparable {
        /// 缺的是哪一路的什么
        reason: &'static str,
    },
    /// 真的不一致：两通道对同一目标给出了不同的线程数或持有条目数
    Diverged {
        /// 线程块差
        thread_block_delta: i64,
        /// ownable 段头差
        ownable_delta: i64,
        /// 持有条目差
        held_delta: i64,
    },
}

/// 一次双通道采集。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpPair {
    /// 逐通道结果，顺序与 [`CapturePlan::channels`] 一致
    pub outcomes: Vec<DumpOutcome>,
    /// 目标 PID
    pub pid: u32,
    /// 本轮开始时刻
    pub started_at: Timestamp,
    /// 本轮总耗时
    pub elapsed: StdDuration,
}

impl DumpPair {
    /// 成功通道数。
    #[must_use]
    pub fn captured(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| o.snapshot().is_some())
            .count()
    }

    /// 缺口清单（§8.2 第 4 条要求「披露是哪一源缺」）。
    #[must_use]
    pub fn gaps(&self) -> Vec<(&Channel, &DumpGap)> {
        self.outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                DumpOutcome::Absent { channel, gap } => Some((channel, gap)),
                DumpOutcome::Captured(_) => None,
            })
            .collect()
    }

    /// 完整性三态。
    #[must_use]
    pub fn completeness(&self) -> Completeness {
        let gaps = self.gaps();
        if gaps.is_empty() {
            return Completeness::Complete;
        }
        if self.captured() == 0 {
            return Completeness::Nothing;
        }
        Completeness::Partial(
            gaps.into_iter()
                .map(|(channel, gap)| format!("{} → {}", channel.tool.label(), gap.label()))
                .collect(),
        )
    }

    /// 至少一路带 `-l`（§8.2 第 1 条的采集契约声明）。
    #[must_use]
    pub fn has_long_listing(&self) -> bool {
        self.outcomes.iter().any(|outcome| {
            outcome
                .snapshot()
                .is_some_and(|snapshot| snapshot.requests_ownable())
        })
    }

    /// 两通道差分。只在**两条都成功且都带 `-l`** 时才做数值比对，否则给
    /// `NotComparable`——把「一路没带 `-l`」算成「两路差 15 条」是纯错误结论。
    #[must_use]
    pub fn diff(&self) -> DiffVerdict {
        let snapshots: Vec<&ThreadDumpSnapshot> =
            self.outcomes.iter().filter_map(|o| o.snapshot()).collect();
        if snapshots.len() != 2 {
            // 三通道计划（ATTRIBUTION_CHANNELS）不参与差分：它的作用是给归因做对照，
            // 而差分只能是两者。理由写进去，否则读的人以为「没差出东西 = 一致」。
            return DiffVerdict::NotComparable {
                reason: "参与差分的成功通道数不是两条（三通道计划只取前两条参与两两核对）",
            };
        }
        let left = snapshots[0];
        let right = snapshots[1];
        if !(left.requests_ownable() && right.requests_ownable()) {
            return DiffVerdict::NotComparable {
                reason: "至少一路未使用 -l，ownable 段本就不由该路产出（实测第 1 条）",
            };
        }
        let delta = |a: usize, b: usize| {
            i64::try_from(a).unwrap_or(i64::MAX) - i64::try_from(b).unwrap_or(i64::MAX)
        };
        let thread_block_delta = delta(left.counts.thread_blocks, right.counts.thread_blocks);
        let ownable_delta = delta(left.counts.ownable_headers, right.counts.ownable_headers);
        let held_delta = delta(
            left.counts.ownable_held_rows,
            right.counts.ownable_held_rows,
        );
        if thread_block_delta == 0 && ownable_delta == 0 && held_delta == 0 {
            DiffVerdict::Consistent {
                // 实测第 3 条：jcmd 比 jstack 多一条 `<pid>:` 行。
                line_delta: i64::try_from(left.text.lines().count()).unwrap_or(i64::MAX)
                    - i64::try_from(right.text.lines().count()).unwrap_or(i64::MAX),
            }
        } else {
            DiffVerdict::Diverged {
                thread_block_delta,
                ownable_delta,
                held_delta,
            }
        }
    }
}

/// 完整性（§8.2 第 4 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Completeness {
    /// 全通道到手
    Complete,
    /// 部分到手，带每一缺口的 `通道 → 原因`
    Partial(Vec<String>),
    /// 一条都没到手
    Nothing,
}

impl Completeness {
    /// 归一结果该打的质量标签。
    #[must_use]
    pub const fn quality(&self) -> QualityState {
        match self {
            Self::Complete => QualityState::Verified,
            Self::Partial(_) | Self::Nothing => QualityState::Inferred,
        }
    }
}

/// 采集计划。
pub struct CapturePlan<'a> {
    /// 通道清单
    pub channels: &'a [Channel],
    /// `jcmd` 路径
    pub jcmd: Option<PathBuf>,
    /// `jstack` 路径
    pub jstack: Option<PathBuf>,
    /// 目标 JDK major（决定标志可用性）
    pub major: u32,
    /// 单通道超时
    pub timeout: StdDuration,
}

impl<'a> CapturePlan<'a> {
    /// 默认双通道 + 30 s 超时。
    #[must_use]
    pub fn new(jcmd: Option<PathBuf>, jstack: Option<PathBuf>, major: u32) -> Self {
        Self {
            channels: &Channel::DEFAULT_CHANNELS,
            jcmd,
            jstack,
            major,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 采集契约里是否至少有一路带 `-l`（§8.2 第 1 条）。
    #[must_use]
    pub fn long_listing_declared(&self) -> bool {
        self.channels.iter().any(|c| c.requests_ownable())
    }

    /// 某通道在这台 JDK 上是否可用（标志不支持 ⇒ 不可用）。
    #[must_use]
    pub fn channel_supported(&self, channel: Channel) -> bool {
        channel.flags.supported_by(channel.tool, self.major)
    }
}

/// 校验默认通道组合满足 §8.2 第 1 条（导出给上层与用例复用，不在运行时才发现问题）。
#[must_use]
pub const fn plan_satisfies_long_listing(channels: &[Channel]) -> bool {
    let mut index = 0;
    while index < channels.len() {
        if channels[index].flags.ownable {
            return true;
        }
        index += 1;
    }
    false
}

/// 探针。
pub struct ThreadDumpProbe<'a, R: CommandRunner> {
    /// 命令执行面
    pub runner: &'a R,
    /// 采集计划
    pub plan: CapturePlan<'a>,
}

impl<'a, R: CommandRunner> ThreadDumpProbe<'a, R> {
    /// 构造探针。
    #[must_use]
    pub fn new(runner: &'a R, plan: CapturePlan<'a>) -> Self {
        Self { runner, plan }
    }

    /// 通道对应的程序路径；不存在就是 `ToolMissing`（不是「采集失败」）。
    fn program(&self, tool: DumpTool) -> Option<&Path> {
        let path = match tool {
            DumpTool::Jcmd => self.plan.jcmd.as_deref(),
            DumpTool::JStack => self.plan.jstack.as_deref(),
        };
        path.filter(|p| p != &Path::new(""))
    }

    /// 采集一路。
    #[must_use]
    pub fn capture(&self, channel: Channel, pid: u32, at: Timestamp) -> DumpOutcome {
        let absent = |gap: DumpGap| DumpOutcome::Absent { channel, gap };
        if !self.plan.channel_supported(channel) {
            return absent(DumpGap::ProbeFailed {
                detail: format!(
                    "{} 在 JDK {} 上不接受该标志组合（实测第 4/5 条），不发命令",
                    channel.tool.label(),
                    self.plan.major
                ),
            });
        }
        let Some(program) = self.program(channel.tool) else {
            return absent(DumpGap::ToolMissing {
                program: channel.tool.label().to_string(),
                detail: "本轮未给出该工具的绝对路径".to_string(),
            });
        };
        let program_path = program.to_path_buf();
        let argv = channel.argv(pid);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let command = program.display().to_string();
        let started = Instant::now();
        let output = match self.runner.run(&command, &args, self.plan.timeout) {
            Ok(output) => output,
            Err(crate::discovery::DiscoveryError::Spawn { detail, .. }) => {
                return absent(DumpGap::ToolMissing {
                    program: command,
                    detail,
                });
            }
            Err(crate::discovery::DiscoveryError::Timeout { millis, .. }) => {
                return absent(DumpGap::Timeout { millis });
            }
        };
        let elapsed = started.elapsed();
        if !output.ok() {
            return absent(classify_failure(&output));
        }
        let mut text = output.stdout;
        let truncated_at = if text.len() > MAX_DUMP_BYTES {
            let mut cut = MAX_DUMP_BYTES;
            // 截在字符边界上会把 UTF-8 切成非法串，后续 `lines()` 直接 panic。
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            Some(cut)
        } else {
            None
        };
        let counts = SectionCounts::scan(&text);
        DumpOutcome::Captured(Box::new(ThreadDumpSnapshot {
            channel,
            command: channel.provenance(&program_path, pid),
            pid,
            taken_at: at,
            elapsed,
            status: output.status.unwrap_or(0),
            text,
            counts,
            truncated_at,
        }))
    }

    /// 按计划采集全部通道。
    ///
    /// 逐通道串行而不是并发：`Thread.print` 会在目标上触发一次 safepoint，
    /// 并发发两轮只是把停顿翻倍，并不会让快照更同步（`JPA-04-007 §1` 第 5 条的
    /// 「单次快照只能给候选」在开销侧同样成立）。
    #[must_use]
    pub fn capture_all(&self, pid: u32, at: Timestamp) -> DumpPair {
        let started = Instant::now();
        let outcomes = self
            .plan
            .channels
            .iter()
            .map(|channel| self.capture(*channel, pid, at.clone()))
            .collect();
        DumpPair {
            outcomes,
            pid,
            started_at: at,
            elapsed: started.elapsed(),
        }
    }
}

/// 一组重复快照的开销量（POC-14 **F 臂**的数据面）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeriesCost {
    /// 成功轮数
    pub captured: usize,
    /// 缺口轮数
    pub absent: usize,
    /// 累计耗时
    pub total: StdDuration,
    /// 最慢一轮
    pub slowest: StdDuration,
    /// 累计正文字节
    pub bytes: usize,
}

impl SeriesCost {
    /// 从一组快照累计。
    #[must_use]
    pub fn observe(pair: &DumpPair) -> Self {
        let mut cost = Self::default();
        for outcome in &pair.outcomes {
            match outcome {
                DumpOutcome::Captured(snapshot) => {
                    cost.captured += 1;
                    cost.total += snapshot.elapsed;
                    cost.slowest = cost.slowest.max(snapshot.elapsed);
                    cost.bytes += snapshot.counts.bytes;
                }
                DumpOutcome::Absent { .. } => cost.absent += 1,
            }
        }
        cost
    }

    /// 平均单轮耗时（毫秒，向下取整）。无成功轮时给 0 而不是 panic。
    #[must_use]
    pub fn mean_millis(&self) -> u64 {
        if self.captured == 0 {
            return 0;
        }
        // 一轮最多几十秒、一千轮也不会满 u64 毫秒，但仍取饱和而不 panic：
        // 开销统计写成一个会 panic 的转换本身就是缺陷。
        u64::try_from(self.total.as_millis() / u128::from(self.captured as u64)).unwrap_or(u64::MAX)
    }
}

/// 把缺口写成 `JpaError`（编排层用；采集面本身不返回 `Result`，因为
/// 「某一路没拿到」是正常结论而不是函数失败）。
#[must_use]
pub fn gap_error(channel: Channel, gap: &DumpGap) -> JpaError {
    let detail = match gap {
        DumpGap::ToolMissing { program, detail } => {
            format!("{} 不可用（{program}）：{detail}", channel.tool.label())
        }
        DumpGap::DisabledByTarget => "目标以 -XX:+DisableAttachMechanism 禁用了 attach".to_string(),
        DumpGap::TargetGone => "目标 PID 不对应一台可 attach 的 JVM".to_string(),
        DumpGap::PermissionDenied => "attach 权限不足（同 uid 限制）".to_string(),
        DumpGap::Timeout { millis } => format!("采集超时（{millis} ms）被 kill"),
        DumpGap::ProbeFailed { detail } => detail.clone(),
        DumpGap::Truncated { bytes } => format!("正文超过 {bytes} 字节被截断"),
    };
    JpaError::internal_failure(detail)
        .with_module("jpa-collector-attach::thread_dump")
        .with_operation(channel.tool.label())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ScriptedRunner;

    const PID: u32 = 81933;

    /// 实测形状的最小可用 dump：`jcmd` 首行是 `<pid>:`，其余两通道同构。
    fn dump(with_pid_line: bool, blocks: usize, ownable: bool) -> String {
        let mut text = String::new();
        if with_pid_line {
            text.push_str(&format!("{PID}:\n"));
        }
        text.push_str("2026-12-04 19:28:30\n");
        text.push_str(
            "Full thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)\n",
        );
        for index in 0..blocks {
            text.push_str(&format!(
                "\"worker-{index}\" #{index} daemon prio=5 tid=0x00000001 nid={index} runnable\n"
            ));
            text.push_str("\tat com.example.Work.run(Work.java:10)\n");
            if ownable {
                if index == 0 {
                    text.push_str("Locked ownable synchronizers:\n\t- <0x0000007f8aa00000> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)\n");
                } else {
                    text.push_str("Locked ownable synchronizers:\n\t- None\n");
                }
            }
            text.push('\n');
        }
        text
    }

    fn probe<'a>(
        runner: &'a ScriptedRunner,
        plan: CapturePlan<'a>,
    ) -> ThreadDumpProbe<'a, ScriptedRunner> {
        ThreadDumpProbe::new(runner, plan)
    }

    fn plan<'a>(channels: &'a [Channel]) -> CapturePlan<'a> {
        CapturePlan {
            channels,
            jcmd: Some(PathBuf::from("/jdk/bin/jcmd")),
            jstack: Some(PathBuf::from("/jdk/bin/jstack")),
            major: 21,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    fn scripted_jcmd(
        runner: &ScriptedRunner,
        channel: Channel,
        stdout: String,
        status: Option<i32>,
    ) {
        let argv = channel.argv(PID);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        runner.with(
            "/jdk/bin/jcmd",
            &args,
            CommandOutput {
                status,
                stdout,
                stderr: String::new(),
                command: format!("/jdk/bin/jcmd {}", args.join(" ")),
            },
        );
    }

    fn scripted_jstack(
        runner: &ScriptedRunner,
        channel: Channel,
        stdout: String,
        status: Option<i32>,
    ) {
        let argv = channel.argv(PID);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        runner.with(
            "/jdk/bin/jstack",
            &args,
            CommandOutput {
                status,
                stdout,
                stderr: String::new(),
                command: format!("/jdk/bin/jstack {}", args.join(" ")),
            },
        );
    }

    // ───────────────────── argv 形状（实测第 3 条）─────────────────────

    #[test]
    fn jcmd_puts_the_pid_before_the_command_and_jstack_puts_it_last() {
        let jcmd = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        let jstack = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        assert_eq!(jcmd.argv(PID), ["81933", "Thread.print", "-l"]);
        assert_eq!(jstack.argv(PID), ["-l", "81933"]);
    }

    #[test]
    fn an_unsupported_flag_combination_is_not_even_sent() {
        // JDK 8 的 Thread.print 只列了 -l（实测第 5 条）：发 -e 只会拿到 Unknown argument，
        // 而把它记成「采集失败」就污染了 POC-13 的 §16.4 七态表。
        let runner = ScriptedRunner::new();
        let channel = Channel {
            tool: DumpTool::Jcmd,
            flags: DumpFlags {
                ownable: true,
                extended: true,
            },
        };
        let mut plan = plan(std::slice::from_ref(&channel));
        plan.major = 8;
        let outcome = probe(&runner, plan).capture(channel, PID, Timestamp::now());
        assert!(matches!(
            outcome,
            DumpOutcome::Absent {
                gap: DumpGap::ProbeFailed { .. },
                ..
            }
        ));
        assert!(
            runner.calls().is_empty(),
            "不支持的标志不该发命令：{:?}",
            runner.calls()
        );
    }

    #[test]
    fn a_missing_tool_path_is_a_dependency_gap_not_a_failure() {
        // JPA-07-009 §5.5：依赖缺失记 SKIPPED，不得记 PASS，也不得从清单里删。
        let runner = ScriptedRunner::new();
        let mut plan = plan(&Channel::DEFAULT_CHANNELS);
        plan.jstack = None;
        let pair = probe(&runner, plan).capture_all(PID, Timestamp::now());
        assert!(pair.outcomes[1].is_dependency_gap());
        assert!(!pair.outcomes[0].is_dependency_gap());
    }

    // ────────────────── §8.2 第 2 条：ABSENT 的三种原因 ──────────────────

    #[test]
    fn the_long_listed_flag_decides_ownable_not_the_tool() {
        // §8.2 第 3 条点名的回归断言（POC-11 里同名用例的采集侧对应）。
        // 三臂只改一个变量：jcmd 裸 / jcmd -l / jstack -l。
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        let long = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        let stack = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, plain, dump(true, 3, false), Some(0));
        scripted_jcmd(&runner, long, dump(true, 3, true), Some(0));
        scripted_jstack(&runner, stack, dump(false, 3, true), Some(0));
        let p = probe(&runner, plan(&Channel::ATTRIBUTION_CHANNELS));
        let pair = p.capture_all(PID, Timestamp::now());
        let absence: Vec<OwnableAbsence> = pair
            .outcomes
            .iter()
            .map(|o| o.snapshot().expect("captured").ownable())
            .collect();
        assert_eq!(absence[0], OwnableAbsence::FlagMissing);
        assert_eq!(
            absence[1],
            OwnableAbsence::Present {
                headers: 3,
                held: 1
            }
        );
        assert_eq!(
            absence[2],
            OwnableAbsence::Present {
                headers: 3,
                held: 1
            }
        );
        assert_eq!(absence[1], absence[2], "实测第 2 条：两通道带 -l 时同构");
    }

    #[test]
    fn a_flag_missing_absence_is_not_reported_as_no_locks_held() {
        // 裸 jcmd 的 ownable=0 必须走 ABSENT，绝不能投影成计数 0——
        // 否则「ReentrantLock 的持有关系恒为无，看起来正常而实际是缺失」（§8.2 引的原始风险）。
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        scripted_jcmd(&runner, plain, dump(true, 22, false), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&plain)))
            .capture(plain, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        let value = snapshot.ownable().probe("jcmd", snapshot.command.clone());
        assert_eq!(value.value, None, "ABSENT 不得带值");
        assert_eq!(value.reason, Some(UnavailableReason::ProbeFailed));
        assert!(
            value.evidence.contains("未使用 -l"),
            "原因必须落到 §8.2 的三分之一：{}",
            value.evidence
        );
    }

    #[test]
    fn asking_for_long_listing_on_an_unsupporting_jvm_is_a_different_absence() {
        // 用了 -l 却一条段头都没有 ⇒ 版本不支持，与「未使用 -l」必须分开。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, long, dump(true, 5, false), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(snapshot.ownable(), OwnableAbsence::UnsupportedByTool);
        let value = snapshot.ownable().probe("jcmd", String::new());
        assert_eq!(
            value.reason,
            Some(UnavailableReason::NotSupportedOnPlatform)
        );
    }

    #[test]
    fn empty_sections_with_long_listing_mean_nothing_held() {
        // 第三种原因：段在、持有为空。这一路的 0 是**合法计数**，可以参与统计。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        let mut text = dump(false, 4, false);
        for _ in 0..4 {
            text.push_str("Locked ownable synchronizers:\n\t- None\n");
        }
        scripted_jstack(&runner, long, text, Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(
            snapshot.ownable(),
            OwnableAbsence::Present {
                headers: 4,
                held: 0
            }
        );
        let value = snapshot.ownable().probe("jstack", String::new());
        assert_eq!(value.value, Some(4), "查过且为空是有效结论，不是 ABSENT");
        assert!(value.is_available());
    }

    #[test]
    fn section_headers_are_counted_not_averaged_against_thread_blocks() {
        // 实测：22 个线程块只对应 15 条段头（VM 内部线程没有该段）。
        // 因此「段头数 == 线程块数」**不能**当完整性判据，写死它就会在真机上假红。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, long, dump(true, 22, true), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(snapshot.counts.thread_blocks, 22);
        assert_eq!(snapshot.counts.ownable_headers, 22);
        // 真实场景（15/22）用一条纯计数用例钉住「不等于」这个事实本身。
        let mut sparse = dump(true, 22, false);
        for index in 0..15 {
            let head = format!(
                "Locked ownable synchronizers:\n\t- {}\n",
                if index == 0 {
                    "<0x0000007f8aa00000> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)"
                } else {
                    "None"
                }
            );
            sparse.push_str(&head);
        }
        let counts = SectionCounts::scan(&sparse);
        assert_eq!((counts.thread_blocks, counts.ownable_headers), (22, 15));
        assert_eq!(
            (counts.ownable_none_rows, counts.ownable_held_rows),
            (14, 1)
        );
    }

    // ─────── 实测第 7 条：持有条目必须能归因到线程名 ───────

    /// 真机原文简化版（JDK 21.0.13.1，`LockTarget holders=2 waiters=3`，且本工具已在
    /// 目标上起过本地管理代理）：`RMI TCP Accept-0` 不是负载线程，但它真持有一把锁。
    const AGENT_ACCEPT_BLOCK: &str = "\"RMI TCP Accept-0\" #36 [24595] daemon prio=9 os_prio=31 cpu=0.36ms elapsed=2.12s tid=0x0000000ad0d96300 nid=24595 runnable  [0x00000001716f6000]\n   java.lang.Thread.State: RUNNABLE\n\tat sun.rmi.transport.tcp.TCPTransport.accept(java.rmi@21.0.13.1/TCPTransport.java:510)\n\n   Locked ownable synchronizers:\n\t- <0x00000005a9a6d9a8> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)\n\n";

    /// 一台 holder：持有行在段内，栈帧里是 `Thread.sleep`。
    fn holder_block(index: usize) -> String {
        format!(
            "\"lock-holder-{index}\" #2{index} daemon prio=5 os_prio=31 cpu=0.11ms elapsed=26.44s tid=0x0000000ad0d3aa00 nid=2841{index} waiting on condition  [0x0000000170072000]\n   java.lang.Thread.State: TIMED_WAITING (sleeping)\n\tat java.lang.Thread.sleep(java.base@21.0.13.1/Thread.java:509)\n\n   Locked ownable synchronizers:\n\t- <0x00000005aa51609{index}> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)\n\n"
        )
    }

    /// 一台 waiter：AQS 等待写作 `parking to wait for`，不得被数成持有。
    fn waiter_block(index: usize) -> String {
        format!(
            "\"lock-waiter-{index}\" #2{index} daemon prio=5 os_prio=31 tid=0x0000000acf40000{index} nid=4326{index} waiting on condition  [0x000000017048a000]\n   java.lang.Thread.State: WAITING (parking)\n\tat jdk.internal.misc.Unsafe.park(java.base@21.0.13.1/Native Method)\n\t- parking to wait for  <0x00000005aa516090> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)\n\tat java.util.concurrent.locks.ReentrantLock.lock(java.base@21.0.13.1/ReentrantLock.java:322)\n\n   Locked ownable synchronizers:\n\t- None\n\n"
        )
    }

    #[test]
    fn held_rows_are_attributed_to_the_thread_that_claims_them() {
        let text = format!(
            "{PID}:\n{}{}{}{}{}",
            "Full thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)\n",
            holder_block(0),
            holder_block(1),
            waiter_block(0),
            AGENT_ACCEPT_BLOCK
        );
        let counts = SectionCounts::scan(&text);
        assert_eq!(
            counts.ownable_held_rows, 3,
            "真机就是这个数：目标只装了 2 个 holder，第三条来自诊断动作自己注入的线程"
        );
        assert_eq!(
            counts.held_by_thread,
            vec![
                ("lock-holder-0".to_string(), 1),
                ("lock-holder-1".to_string(), 1),
                ("RMI TCP Accept-0".to_string(), 1),
            ],
            "归因要按出现顺序完整留下，否则报告说不出多出来那把是谁的"
        );
        assert_eq!(counts.holds_of("lock-holder-1"), 1);
        assert_eq!(
            counts.holds_of("lock-waiter-0"),
            0,
            "parking to wait for 是等锁，不是持锁（JPA-04-007 §8.3 两个实体）"
        );
        assert_eq!(counts.holds_of("不存在的线程"), 0);
    }

    #[test]
    fn an_absent_thread_and_an_idle_thread_are_different_facts() {
        let text = format!(
            "{PID}:\n{}{}{}",
            "Full thread dump\n",
            holder_block(0),
            waiter_block(0)
        );
        let counts = SectionCounts::scan(&text);
        assert_eq!(counts.holds_of("lock-waiter-0"), 0);
        assert!(
            lists_thread(&text, "lock-waiter-0"),
            "它在快照里，只是确实无持有——这是第三种缺席原因"
        );
        assert_eq!(counts.holds_of("RMI TCP Accept-0"), 0);
        assert!(
            !lists_thread(&text, "RMI TCP Accept-0"),
            "代理没起过的时候它根本不存在，不能拿它的 0 当「无持有」证据"
        );
        assert_eq!(thread_name_of("\"main\" #1 prio=5 tid=0x1"), Some("main"));
        assert_eq!(thread_name_of("   java.lang.Thread.State: RUNNABLE"), None);
        assert_eq!(thread_name_of("\"未闭合"), None);
        // 非线程块的首行不参与 `lists_thread`，否则栈帧里提一句线程名就算看见了。
        assert!(!lists_thread(
            "\tat lock-waiter-0.run(W.java:1)\n",
            "lock-waiter-0"
        ));
    }

    // ─────────────── 实测第 4 条：虚拟线程不能从这两通道拿 ───────────────

    /// 真机抓回的形状（JDK 21.0.13.1+2，`LockTarget` 装了 4 台 parked 虚拟线程）：
    /// 全文唯一含 `VirtualThread` 的行是载体辅助线程，而没有任何线程块带 `virtual` 修饰。
    const CARRIER_HELPER_LINE: &str = "\"VirtualThread-unparker\" #33 [35587] daemon prio=5 os_prio=31 cpu=0.08ms elapsed=31.15s tid=0x0000000b3ed6b100 nid=35587 waiting on condition  [0x0000000170e8e000]\n";

    #[test]
    fn a_carrier_helper_mention_is_not_a_visible_virtual_thread() {
        // 这是真机跑出的第一个碰撞：旧判据按文本 grep 会数出 1 行，于是把
        // 「0 台可见」报成「1 台可见」并且给出 Available——正是 §1 第 3 条禁止的读法。
        let mut text = dump(false, 3, true);
        text.push_str(CARRIER_HELPER_LINE);
        let counts = SectionCounts::scan(&text);
        assert_eq!(
            counts.carrier_helper_rows, 1,
            "字样计数要留住，否则 ABSENT 披露不出口径差异从哪来"
        );
        assert_eq!(
            counts.virtual_marker_rows, 0,
            "载体辅助线程不能被数成虚拟线程"
        );
        assert_eq!(
            VirtualThreadVisibility::judge(&counts),
            VirtualThreadVisibility::NotVisible {
                carrier_helper_rows: 1
            }
        );
        let value = VirtualThreadVisibility::judge(&counts).probe("jstack -l");
        assert_eq!(value.value, None, "不可见不得带计数");
        assert_eq!(value.reason, Some(UnavailableReason::OutOfScope));
        assert!(
            value.evidence.contains("来自载体辅助线程"),
            "披露要说清那 1 行是什么：{}",
            value.evidence
        );
    }

    #[test]
    fn a_thread_block_marked_virtual_is_counted_as_visible() {
        // 反方向也要钉住：真有 `virtual` 修饰 token 时必须数出来，不能永远是 ABSENT。
        assert!(has_virtual_modifier(
            "\"busy-vt-0\" #22 [41001] daemon prio=5 os_prio=31 cpu=1.00ms virtual"
        ));
        assert!(!has_virtual_modifier(CARRIER_HELPER_LINE.trim_end()));
        assert!(!has_virtual_modifier(""));
        assert!(!has_virtual_modifier("\"未闭合"));
        assert!(!has_virtual_modifier(
            "\tat java.lang.VirtualThread.run(VirtualThread.java:1541)"
        ));
        let mut text = dump(false, 2, true);
        text.push_str("\"busy-vt-0\" #22 [41001] daemon prio=5 os_prio=31 cpu=1.00ms virtual\n");
        let counts = SectionCounts::scan(&text);
        assert_eq!(counts.virtual_marker_rows, 1);
        assert_eq!(
            VirtualThreadVisibility::judge(&counts),
            VirtualThreadVisibility::Marked(1)
        );
        assert!(VirtualThreadVisibility::Marked(1)
            .probe("jcmd -l")
            .is_available());
    }

    #[test]
    fn a_dump_without_virtual_markers_is_absent_not_zero() {
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jstack(&runner, long, dump(false, 6, true), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(
            snapshot.virtual_threads(),
            VirtualThreadVisibility::NotVisible {
                carrier_helper_rows: 0
            }
        );
        let value = snapshot.virtual_threads().probe("jstack -l");
        assert_eq!(value.value, None);
        assert!(
            value.evidence.contains("不得读成目标无虚拟线程"),
            "ABSENT 文案要挡住下游把它当计数 0：{}",
            value.evidence
        );
    }

    // ─────────────── 实测第 5/6 条：失败判定的两个坑 ───────────────

    #[test]
    fn exception_text_in_the_body_does_not_make_a_dump_fail() {
        // 成功 dump 的正文里能 grep 到 4 处 exception（实测），所以判据只能是退出码。
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        let mut text = dump(true, 2, false);
        text.push_str("Exception in thread \"bg\" java.lang.RuntimeException: boom\n");
        scripted_jcmd(&runner, plain, text, Some(0));
        let outcome = probe(&runner, plan(std::slice::from_ref(&plain))).capture(
            plain,
            PID,
            Timestamp::now(),
        );
        assert!(outcome.snapshot().is_some(), "rc=0 就是成功：{outcome:?}");
    }

    #[test]
    fn a_nonzero_status_fails_even_when_stdout_holds_a_full_dump() {
        // 反向：非零退出 + 满正文也判失败。jcmd 对坏 PID 就是「rc=1 且 stdout 非空」。
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        scripted_jcmd(&runner, plain, dump(true, 20, false), Some(1));
        let outcome = probe(&runner, plan(std::slice::from_ref(&plain))).capture(
            plain,
            PID,
            Timestamp::now(),
        );
        assert!(outcome.snapshot().is_none());
    }

    #[test]
    fn a_disabled_attach_target_is_not_read_as_an_exited_process() {
        // 实测第 6 条：两串不同，分类必须不同——禁用 attach 的实例正是最需要诊断的那类
        // （POC-02 B 臂同一结论）。顺序错就会把它统计成「目标已退出」。
        let disabled = CommandOutput {
            status: Some(1),
            stdout: "88493:\ncom.sun.tools.attach.AttachNotSupportedException: The VM does not support the attach mechanism\n".to_string(),
            stderr: String::new(),
            command: "jcmd 88493 Thread.print".to_string(),
        };
        let gone = CommandOutput {
            status: Some(1),
            stdout: "999999:\ncom.sun.tools.attach.AttachNotSupportedException: pid: 999999, state is not ready to participate in attach handshake!\n".to_string(),
            stderr: String::new(),
            command: "jcmd 999999 Thread.print".to_string(),
        };
        assert_eq!(classify_failure(&disabled), DumpGap::DisabledByTarget);
        assert_eq!(classify_failure(&gone), DumpGap::TargetGone);
        assert!(DumpGap::DisabledByTarget.needs_other_channel());
        assert!(!DumpGap::TargetGone.needs_other_channel());
    }

    #[test]
    fn a_dead_target_is_a_gap_that_still_leaves_the_other_channel_reported() {
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(
            &runner,
            plain,
            format!("{PID}:\n{DISABLED_MARKER}\n"),
            Some(1),
        );
        scripted_jstack(&runner, long, dump(false, 3, true), Some(0));
        let pair =
            probe(&runner, plan(&Channel::DEFAULT_CHANNELS)).capture_all(PID, Timestamp::now());
        assert_eq!(
            pair.outcomes[0],
            DumpOutcome::Absent {
                channel: plain,
                gap: DumpGap::DisabledByTarget
            }
        );
        assert_eq!(pair.captured(), 1);
        // §8.2 第 4 条：PARTIAL 必须披露是哪一源缺。
        match pair.completeness() {
            Completeness::Partial(gaps) => assert_eq!(
                gaps,
                vec!["jcmd → DISABLED_BY_TARGET".to_string()],
                "缺口串要能直接进报告"
            ),
            other => panic!("应为 PARTIAL，实为 {other:?}"),
        }
        assert_eq!(pair.completeness().quality(), QualityState::Inferred);
    }

    #[test]
    fn nothing_captured_is_nothing_not_partial() {
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, plain, "boom".to_string(), Some(1));
        scripted_jstack(&runner, long, "boom".to_string(), Some(1));
        let pair =
            probe(&runner, plan(&Channel::DEFAULT_CHANNELS)).capture_all(PID, Timestamp::now());
        assert_eq!(pair.completeness(), Completeness::Nothing);
        assert!(!pair.has_long_listing());
    }

    // ─────────────── 实测第 1/2/3 条：两通道差分 ───────────────

    #[test]
    fn a_bare_channel_makes_the_pair_not_comparable_rather_than_diverged() {
        // 默认双通道就含一路裸 jcmd。把它算成「两路差 3 条 ownable」是纯错误结论，
        // 所以差分只在两路都带 -l 时才做。
        let runner = ScriptedRunner::new();
        let plain = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, plain, dump(true, 4, false), Some(0));
        scripted_jstack(&runner, long, dump(false, 4, true), Some(0));
        let pair =
            probe(&runner, plan(&Channel::DEFAULT_CHANNELS)).capture_all(PID, Timestamp::now());
        assert!(matches!(pair.diff(), DiffVerdict::NotComparable { .. }));
        assert!(pair.has_long_listing(), "§8.2 第 1 条：至少一路带 -l");
    }

    #[test]
    fn two_long_listed_channels_agree_and_the_line_delta_is_the_pid_header() {
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        let stack = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, long, dump(true, 4, true), Some(0));
        scripted_jstack(&runner, stack, dump(false, 4, true), Some(0));
        // 不切 `ATTRIBUTION_CHANNELS[..2]`：那两条是「jcmd 裸 + jcmd -l」，
        // 本用例要的是「两路都带 -l」才能进数值比对。
        let channels = [long, stack];
        let pair = probe(&runner, plan(&channels)).capture_all(PID, Timestamp::now());
        assert_eq!(pair.captured(), 2, "两路都要真的跑成");
        assert_eq!(pair.diff(), DiffVerdict::Consistent { line_delta: 1 });
    }

    #[test]
    fn divergent_thread_counts_are_reported_not_reconciled() {
        // 两通道对同一 PID 给出不同线程数 ⇒ 只能是快照时刻不同或某路被截。
        // 取平均、取较大者、或「以 jcmd 为准」都是造结论。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        let stack = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, long, dump(true, 4, true), Some(0));
        scripted_jstack(&runner, stack, dump(false, 6, true), Some(0));
        let channels = [long, stack];
        let pair = probe(&runner, plan(&channels)).capture_all(PID, Timestamp::now());
        assert_eq!(
            pair.diff(),
            DiffVerdict::Diverged {
                thread_block_delta: -2,
                ownable_delta: -2,
                held_delta: 0,
            }
        );
    }

    #[test]
    fn a_dead_target_leaves_the_pair_not_comparable() {
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        let stack = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jcmd(&runner, long, "boom".to_string(), Some(1));
        scripted_jstack(&runner, stack, dump(false, 2, true), Some(0));
        let channels = [long, stack];
        let pair = probe(&runner, plan(&channels)).capture_all(PID, Timestamp::now());
        assert!(matches!(pair.diff(), DiffVerdict::NotComparable { .. }));
    }

    // ─────────────── 交给 parser 的形状：原文不动 ───────────────

    #[test]
    fn the_document_keeps_the_body_byte_identical_and_names_the_source_command() {
        // D-33 的采集约束是「在 dump 头部记来源命令」，不是「改写正文」。
        // 正文一旦被加工过，parser 的 golden 断言就不再对应用户真正拿到的 dump。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        let body = dump(false, 3, true);
        scripted_jstack(&runner, long, body.clone(), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        let doc = snapshot.to_document();
        assert!(doc.ends_with(&body), "正文必须逐字保留");
        assert!(
            doc.contains(&format!("# source: /jdk/bin/jstack -l {PID}")),
            "来源命令要能直接复跑：{doc}"
        );
        assert_eq!(snapshot.status, 0);
    }

    #[test]
    fn the_report_carries_no_parsed_thread_or_lock_identity() {
        // 「collector 不解析」的可执行边界。线程名允许以「块首行原文的投影」形式出现在
        // 持有归因里（实测第 7 条：不留归因就只好看总量，而总量在真机上会飘），但锁
        // 身份与锁语义一律不得进计数结构——它们是 `jpa-parser-thread-dump` 的产出。
        let body = dump(true, 3, true);
        let counts = SectionCounts::scan(&body);
        let dbg = format!("{counts:?}");
        assert!(!dbg.contains("NonfairSync"), "计数结构泄漏了锁类名：{dbg}");
        assert!(
            !dbg.contains("0x0000007f8aa00000"),
            "计数结构泄漏了锁对象地址：{dbg}"
        );
        // 归因只能是原文的投影：每个名字都得能在正文里找到同名的线程块首行。
        for (name, held) in &counts.held_by_thread {
            assert!(
                body.contains(&format!("\"{name}\"")),
                "归因凭空造出了线程名：{name}"
            );
            assert!(*held > 0, "归因里不该出现零持有条目：{name}");
        }
        assert_eq!(
            counts
                .held_by_thread
                .iter()
                .map(|(_, held)| held)
                .sum::<usize>(),
            counts.ownable_held_rows,
            "归因与总量必须自洽，否则两个口径会各自飘"
        );
    }

    #[test]
    fn an_overlong_body_is_truncated_and_flagged_not_dropped() {
        // §8.2 第 4 条：缺段要披露。截断同样是「不完整」，必须显式标记。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        let mut big = "Full thread dump X\n".to_string();
        big.push_str(&"あ".repeat(MAX_DUMP_BYTES / 3 + 16));
        scripted_jstack(&runner, long, big, Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert!(snapshot.truncated_at.is_some());
        assert!(snapshot.text.len() <= MAX_DUMP_BYTES);
        assert!(snapshot.to_document().contains("# TRUNCATED"));
        // 截断必须落在字符边界上（`lines()` 不能 panic）。
        assert!(snapshot.text.is_char_boundary(snapshot.text.len()));
    }

    // ─────────────── POC-14 F 臂：开销面 ───────────────

    #[test]
    fn the_series_cost_accumulates_only_successful_rounds() {
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        let stack = Channel::new(DumpTool::Jcmd, DumpFlags::LONG_LISTING);
        scripted_jstack(&runner, long, dump(false, 2, true), Some(0));
        scripted_jcmd(&runner, stack, "boom".to_string(), Some(1));
        let channels = [long, stack];
        let pair = probe(&runner, plan(&channels)).capture_all(PID, Timestamp::now());
        let cost = SeriesCost::observe(&pair);
        assert_eq!(cost.captured, 1);
        assert_eq!(cost.absent, 1);
        assert_eq!(
            cost.bytes,
            pair.outcomes[0].snapshot().expect("s").counts.bytes
        );
        assert_eq!(cost.mean_millis(), 0);
        assert!(cost.slowest <= cost.total);
    }

    #[test]
    fn the_default_pair_always_declares_long_listing() {
        // §8.2 第 1 条的静态面：不等跑起来才发现「两路都没 -l」。
        assert!(plan_satisfies_long_listing(&Channel::DEFAULT_CHANNELS));
        assert!(plan_satisfies_long_listing(&Channel::ATTRIBUTION_CHANNELS));
        let naked = [Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN)];
        assert!(!plan_satisfies_long_listing(&naked));
    }

    #[test]
    fn the_deadlock_section_absence_is_not_read_as_no_deadlock() {
        // §1 第 5/6 条：单次快照只能给候选，JVM 没报 ≠ 没死锁。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jstack(&runner, long, dump(false, 2, true), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(snapshot.deadlock(), DeadlockReport::NotReported);

        let mut text = dump(false, 2, true);
        text.push_str("Found one Java-level deadlock:\n=============================\n");
        scripted_jstack(&runner, long, text, Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(snapshot.deadlock(), DeadlockReport::Reported(1));
    }

    #[test]
    fn the_vm_version_line_survives_for_the_identity_layer() {
        // identity 分量组第 5 项（JVM 版本串）要靠这一行；两通道都给（实测第 3 条），
        // 所以任一通道失败都不该让它变成 None。
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        scripted_jstack(&runner, long, dump(false, 1, true), Some(0));
        let snapshot = probe(&runner, plan(std::slice::from_ref(&long)))
            .capture(long, PID, Timestamp::now())
            .snapshot()
            .expect("captured")
            .clone();
        assert_eq!(
            snapshot.counts.vm_version_line.as_deref(),
            Some("OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)")
        );
    }

    #[test]
    fn a_timeout_from_the_runner_becomes_a_typed_gap() {
        let runner = ScriptedRunner::new();
        let long = Channel::new(DumpTool::JStack, DumpFlags::LONG_LISTING);
        let argv = long.argv(PID);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        runner.timeout("/jdk/bin/jstack", &args, 30_000);
        let outcome =
            probe(&runner, plan(std::slice::from_ref(&long))).capture(long, PID, Timestamp::now());
        assert_eq!(
            outcome,
            DumpOutcome::Absent {
                channel: long,
                gap: DumpGap::Timeout { millis: 30_000 }
            }
        );
    }

    #[test]
    fn gap_errors_name_the_module_and_the_tool() {
        let channel = Channel::new(DumpTool::Jcmd, DumpFlags::PLAIN);
        let error = gap_error(channel, &DumpGap::DisabledByTarget);
        let text = format!("{error}");
        assert!(text.contains("DisableAttachMechanism"), "{text}");
    }
}
