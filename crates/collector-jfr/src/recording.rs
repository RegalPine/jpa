//! JFR Recording 生命周期：七态状态机、`jcmd` 四操作映射、臂差解析与 chunk 交接
//! （`JPA-03-003 §4.1~§4.4`、`§8.5`；P7 计划 §Stage 6；WP-P7-008）。
//!
//! # 本机实测（POC-14 C 臂，JDK 21.0.13.1 arm64 与 JDK 8u202 x86_64）
//!
//! 以下每一条都来自 `poc/reports/data/POC-14-C-arm-{jdk21,jdk8}.txt` 的原文，本模块的
//! 断言字面量与它们同源——**不凭直觉写期望**：
//!
//! 1. **两臂的 `JFR.check` 形状不同**：
//!    - JDK 21：`Recording 1: name=jpa-c maxsize=250.0MB (running)`（id 在冒号前，name 不带引号）
//!    - JDK 8u202：`Recording: recording=1 name="jpa-c" (running)`（无 id 前缀，name 带引号）
//!    只按一种形状写解析，另一臂就会把 name 解析成 `None` 而**静默丢掉身份**。
//! 2. **`name` 不是唯一键**：21 臂与 8 臂都能同名多开（第二次 `JFR.start name=jpa-c` 在
//!    21 上得 `Started recording 2.`、在 8 上得 `Started recording 3.`），随后**两次**
//!    `JFR.stop name=jpa-c` 都回 `Stopped recording "jpa-c".`。因此身份必须是
//!    [`RecordingIdentity`]（name + recording id 复合），[`resolve_identity`] 在多命中时
//!    返回 `Ambiguous` 而不是取第一条，且 [`RecordingController::stop`] 之后必须复查剩余条数。
//! 3. **`JFR.configure` 在 8 上不存在、在 21 上不认 `filename`**：
//!    - 8 臂：`java.lang.IllegalArgumentException: Unknown diagnostic command`（rc=1）
//!      ⇒ 命令级缺席（[`command::JcmdOutcome::CommandUnknown`]）；
//!    - 21 臂：`Unknown argument 'filename' in diagnostic command.`（rc=1）
//!      ⇒ 参数级拒绝。两者**不同义**，混成一个结论就会把「该 JDK 没有 configure」与
//!      「configure 不接受该项」写成同一句假话。
//! 4. **商业门控是 rc=0 的文本**：8 臂未 unlock 时 `JFR.check` 回
//!    `Java Flight Recorder not enabled.` + `Use VM.unlock_commercial_features to enable.`
//!    且 rc=0；`VM.unlock_commercial_features` 回 `Commercial Features now unlocked.`。
//!    JDK 21 上该命令不存在（rc=1 `Unknown diagnostic command`）⇒ 21 无商业门控概念。
//!    **本模块不擅自 unlock**：那是改变目标 JVM 状态的操作，须由上层授权后显式发起
//!    （[`CommercialGate::Gated`] + [`RecordingController::request_commercial_unlock`]）。
//! 5. **失败常常是 rc=0**：`Could not find recording "jpa-c".`、`No available recordings.`、
//!    `File exists`、`No such file or directory` 全都 rc=0。其中前一条属于拒绝、
//!    后一条属于空态（见 [`command::is_empty_notice`]），**判据只能是文本**。
//! 6. **8u202 的 JFR 产物是格式 0.9**：dump 文件（395864 字节）的头部 16 字节
//!    `464c5200 00000009 00000000 00029f5a`（magic + major=0 + minor=9 +
//!    chunkSize=171866），而文件实长 395864 ⇒ **chunkSize ≠ 文件长度**，且链上
//!    下一个偏移（171866）处**没有**魔数 ⇒ 按 `absoluteChunkEnd = start + chunkSize`
//!    前进只会得到 1 块，剩余 223998 字节无法归属（21 臂的产物 chunkSize=360030
//!    恰好等于文件长度，若只拿 21 臂写用例，就会把「相等」误当成规则本身）。
//! 7. **魔数在块体里重复出现**：21 臂那份只有一个 chunk 的文件里 `FLR\0` 出现了 **2** 次
//!    （文件内计数 vs 链上块数 = 1），这正是铁律 D4「扫魔数只用于诊断」的实证——
//!    若按下一个魔数重同步，就会多读出一块不存在的 chunk（用例
//!    `a_magic_byte_inside_a_chunk_body_never_moves_the_chain` 钉住这一点）。
//!
//! # 三条实现纪律
//!
//! - **不解析事件**：本模块只读 chunk 的 16 字节头来定边界与代际，事件语义、type id 的
//!   实际取值、metadata 内容一律交 `parser-jfr`（硬禁边见 [`crate`] 头注释）。
//!   [`TypeIdKey`] 存在的意义就是把「type id 必须按 `(chunk, id)` 键」这条铁律
//!   （`JPA-ADR-005 §5` D3）写成**类型**，而不是写在注释里等人遵守。
//! - **不重同步**：[`walk_chunks`] 只在链上偏移处验魔数，验不过就停并记
//!   [`ChainStop::MagicAbsent`]；**绝不**跳到下一个魔数（D4：扫魔数只用于诊断）。
//! - **不静默补齐**：jcmd 通道把 Create/Configure/Start 折叠成一条 `JFR.start`，
//!   `Get Recording Metadata` 与 `Close Recording` 在 jcmd 上没有等价命令。这些**折叠与
//!   缺席**必须进 [`RecordingController::disclosures`]，不得把状态机画成「已走全七态」。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jpa_collector_core::contract::{ArtifactKind, ArtifactRef};
use jpa_domain::capability::{
    CapabilityEntry, CapabilityKind, CapabilityProbeSource, CapabilityState, UnavailableReason,
};
use jpa_domain::diagnostic::{ImpactSeverity, TargetImpact};
use jpa_kernel::{JpaError, Timestamp};

use crate::command::{is_empty_notice, quote_statement, strip_banner, JcmdOutcome, JcmdReply};
use crate::policy_templates::{parse_start_notice, RecordingPlan, StartNotice};

/// 本模块的错误归属（与 `command.rs` 同一命名风格，便于 `module` 字段定位）。
const MODULE: &str = "jpa-collector-jfr::recording";

fn error(kind: JpaError, operation: &str) -> JpaError {
    kind.with_module(MODULE).with_operation(operation)
}

// ───────────────────────────── §4.1 七态 ─────────────────────────────

/// Recording 状态（`JPA-03-003 §4.1` 状态表的七行，词表逐字取状态图节点名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordingState {
    /// 已创建
    Created,
    /// 已完成配置
    Configured,
    /// 正在录制
    Running,
    /// 已停止录制
    Stopped,
    /// 已导出文件
    Dumped,
    /// 录制失败
    Failed,
    /// 已关闭
    Closed,
}

impl RecordingState {
    /// 七态全集。
    pub const ALL: [RecordingState; 7] = [
        RecordingState::Created,
        RecordingState::Configured,
        RecordingState::Running,
        RecordingState::Stopped,
        RecordingState::Dumped,
        RecordingState::Failed,
        RecordingState::Closed,
    ];

    /// 状态图节点名（大写，与 §4.1 的 mermaid 一致；进报告与落库词表）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            RecordingState::Created => "CREATED",
            RecordingState::Configured => "CONFIGURED",
            RecordingState::Running => "RUNNING",
            RecordingState::Stopped => "STOPPED",
            RecordingState::Dumped => "DUMPED",
            RecordingState::Failed => "FAILED",
            RecordingState::Closed => "CLOSED",
        }
    }

    /// §4.1 状态表的「说明」列原文。
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            RecordingState::Created => "已创建",
            RecordingState::Configured => "已完成配置",
            RecordingState::Running => "正在录制",
            RecordingState::Stopped => "已停止录制",
            RecordingState::Dumped => "已导出文件",
            RecordingState::Failed => "录制失败",
            RecordingState::Closed => "已关闭",
        }
    }

    /// §4.1 状态图的**出边**（十二条边的目标态按来源态分组；书写顺序与状态图一致）。
    ///
    /// 注意两处「看起来该有但其实没有」的边：`CREATED → RUNNING` 与 `DUMPED → STOPPED`。
    /// 前者被禁是有意的——没配置就开录等于用 JVM 的默认配置（撞上 §7.4.6 的
    /// 「无上限」形态）；后者被禁是因为导出后不可能回到「已停止」再导一次，
    /// 重复导出在 jcmd 上是合法的（实测同一 name 可 dump 两次），但**状态机上**
    /// 第二次导出仍是 DUMPED 的自环，不是一次迁移。
    #[must_use]
    pub const fn successors(self) -> &'static [RecordingState] {
        match self {
            RecordingState::Created => &[RecordingState::Configured, RecordingState::Failed],
            RecordingState::Configured => &[RecordingState::Running, RecordingState::Failed],
            RecordingState::Running => &[
                RecordingState::Stopped,
                RecordingState::Closed,
                RecordingState::Failed,
            ],
            RecordingState::Stopped => &[RecordingState::Dumped, RecordingState::Closed],
            RecordingState::Dumped => &[RecordingState::Closed],
            RecordingState::Failed => &[RecordingState::Closed],
            RecordingState::Closed => &[],
        }
    }

    /// 唯一终态：只有 `CLOSED`。
    ///
    /// `FAILED` **不是**终态——§4.1 有 `FAILED → CLOSED` 这条边（失败后仍要关闭以释放
    /// 目标侧资源）。把它当终态就会出现「失败的录制永远关不掉」的死记录。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, RecordingState::Closed)
    }

    /// 该态下录制是否仍占用目标侧资源（chunk 缓冲/repository）。
    #[must_use]
    pub const fn occupies_target(self) -> bool {
        matches!(
            self,
            RecordingState::Created | RecordingState::Configured | RecordingState::Running
        )
    }

    /// 迁移是否合法（§4.1 状态图的边集）。
    #[must_use]
    pub fn can_transition(from: RecordingState, to: RecordingState) -> bool {
        if from == to {
            // 同态自环只允许 DUMPED（实测同一录制可重复 dump）。
            return matches!(from, RecordingState::Dumped);
        }
        from.successors().contains(&to)
    }
}

/// 操作来源（§4.1 末句「状态必须记录状态变更时间和**操作来源**」的第二元）。
///
/// 不复用 `SecurityContext` 的身份类型：这里回答的是「这次迁移是谁触发的」，
/// 与「谁有权触发」不同轴（同族裁定见入口文档 D-129/D-134）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OperationSource {
    /// 用户命令
    User,
    /// 诊断任务（`jpa-task` 编排）
    Task,
    /// 平台策略自动（预算、到期）
    PolicyAutomation,
    /// 目标自身（JVM 退出）
    TargetLifecycle,
    /// 未记来源：§4.1 末句的违例形态，必须能在数据里查出来
    Unknown,
}

impl OperationSource {
    /// 全部取值。
    pub const ALL: [OperationSource; 5] = [
        OperationSource::User,
        OperationSource::Task,
        OperationSource::PolicyAutomation,
        OperationSource::TargetLifecycle,
        OperationSource::Unknown,
    ];

    /// 词表标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            OperationSource::User => "USER",
            OperationSource::Task => "TASK",
            OperationSource::PolicyAutomation => "POLICY_AUTOMATION",
            OperationSource::TargetLifecycle => "TARGET_LIFECYCLE",
            OperationSource::Unknown => "UNKNOWN",
        }
    }

    /// 是否足以支撑「谁改的」这条审计结论（`UNKNOWN` 不行）。
    #[must_use]
    pub const fn is_attributable(self) -> bool {
        !matches!(self, OperationSource::Unknown)
    }
}

/// 一次状态迁移的记录（§4.1 末句的两元 + 证据正文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChange {
    /// 来源态（首条为 `None` = 进入 CREATED）
    pub from: Option<RecordingState>,
    /// 目标态
    pub to: RecordingState,
    /// 变更时间（§4.1 第一元）
    pub at: Timestamp,
    /// 操作来源（§4.1 第二元）
    pub source: OperationSource,
    /// 判据正文摘要（jcmd 回显，脱敏后使用）
    pub evidence: String,
}

/// §4.4 的六种自动结束方式（原文六条逐项对应，不多不少）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AutoEndReason {
    /// 按持续时间结束
    Duration,
    /// 按文件大小结束
    FileSize,
    /// 按事件数量结束
    EventCount,
    /// 按资源预算结束
    ResourceBudget,
    /// 用户主动结束
    UserRequested,
    /// JVM 退出时结束
    TargetExit,
}

impl AutoEndReason {
    /// §4.4 的全部六项。
    pub const ALL: [AutoEndReason; 6] = [
        AutoEndReason::Duration,
        AutoEndReason::FileSize,
        AutoEndReason::EventCount,
        AutoEndReason::ResourceBudget,
        AutoEndReason::UserRequested,
        AutoEndReason::TargetExit,
    ];

    /// §4.4 的条目原文。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            AutoEndReason::Duration => "按持续时间结束",
            AutoEndReason::FileSize => "按文件大小结束",
            AutoEndReason::EventCount => "按事件数量结束",
            AutoEndReason::ResourceBudget => "按资源预算结束",
            AutoEndReason::UserRequested => "用户主动结束",
            AutoEndReason::TargetExit => "JVM 退出时结束",
        }
    }

    /// 触发证据缺失时的占位原因（§4.4 末句「应明确记录触发原因」⇒ 无证据就是违例）。
    #[must_use]
    pub const fn is_inferred_from_absence(self) -> bool {
        // jcmd 只在 dump/start 的回显里带限额信息，从不主动播报「因 X 结束」。
        // 因此凡是由「条目消失」推出来的结束原因，都属于**推断**而不是观测。
        !matches!(self, AutoEndReason::UserRequested)
    }
}

/// 自动结束的完整记录（原因 + 证据 + 时刻）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoEndRecord {
    /// 触发原因
    pub reason: AutoEndReason,
    /// 证据正文（jcmd 回显或本端判定依据；空串视为「未记录」）
    pub evidence: String,
    /// 判定时刻
    pub at: Timestamp,
}

impl AutoEndRecord {
    /// 触发原因是否被明确记录（§4.4 末句的判定）。
    #[must_use]
    pub fn reason_is_recorded(&self) -> bool {
        !self.evidence.trim().is_empty()
    }
}

/// Recording 身份：`name` + JDK 侧录制编号的**复合键**。
///
/// 只用 name 在实测中就会歧义（见模块头第 2 条）；只用编号则无法跨进程重启对齐
/// （8 臂重启后编号从 1 重来）。两者都留 `Option` 是因为**首次 start 的回显只有
/// 编号**、而 `JFR.dump` 的回显只有 name（`Dumped recording "jpa-c"`）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordingIdentity {
    /// 用户给的名字（可能带空格与引号，实测 `name="jpa-c"`）
    pub name: Option<String>,
    /// JDK 侧编号（`Started recording N.` / `Recording 1:` / `recording=1`）
    pub recording_id: Option<u64>,
}

impl RecordingIdentity {
    /// 只知名字（start 之前）。
    #[must_use]
    pub fn by_name(name: impl Into<String>) -> Self {
        Self {
            name: Some(name.into()),
            recording_id: None,
        }
    }

    /// 名字 + 编号（start 回显与 check 条目对齐之后）。
    #[must_use]
    pub const fn resolved(name: Option<String>, recording_id: Option<u64>) -> Self {
        Self { name, recording_id }
    }

    /// 两个分量是否都拿到（只有都为 Some 才谈得上「唯一命中」）。
    #[must_use]
    pub fn is_resolved(&self) -> bool {
        self.name.is_some() && self.recording_id.is_some()
    }

    /// 展示串（不含路径与 pid，可直接进报告）。
    #[must_use]
    pub fn display(&self) -> String {
        match (&self.name, self.recording_id) {
            (Some(name), Some(id)) => format!("{name}#{id}"),
            (Some(name), None) => format!("{name}#<id 未知>"),
            (None, Some(id)) => format!("<name 未知>#{id}"),
            (None, None) => "<身份未定>".to_string(),
        }
    }

    /// 身份未定时的披露语句（`None` = 已定）。
    #[must_use]
    pub fn gap_note(&self) -> Option<String> {
        if self.is_resolved() {
            return None;
        }
        Some(format!(
            "Recording 身份不完整（{}）：jcmd 通道只在 start 回显里给编号、只在 dump 回显里给 \
             name，缺一个分量时不得声称已唯一定位该录制",
            self.display()
        ))
    }
}

/// 身份解析结果（歧义必须**说出来**，不得取第一条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityResolution {
    /// 唯一命中
    Unique(RecordingIdentity),
    /// 多条命中（实测同名可多开）
    Ambiguous {
        /// name 原文
        name: String,
        /// 命中的编号（升序）
        ids: Vec<u64>,
    },
    /// 无命中（已停止并清理、或从未启动）
    Absent {
        /// name 原文
        name: String,
    },
}

impl IdentityResolution {
    /// 是否可直接引用（歧义与缺席都不行）。
    #[must_use]
    pub fn is_unique(&self) -> bool {
        matches!(self, IdentityResolution::Unique(_))
    }

    /// 歧义/缺席时必须写进披露的语句（`Unique` 返回 `None`）。
    #[must_use]
    pub fn disclosure(&self) -> Option<String> {
        match self {
            IdentityResolution::Unique(_) => None,
            IdentityResolution::Ambiguous { name, ids } => {
                let count = ids.len();
                Some(format!(
                    "name={name} 命中 {count} 条录制（id {ids:?}）：jcmd 的 JFR.stop/JFR.dump **按 \
                     name 选择**，实测两次 stop 同名都回 `Stopped recording \"{name}\".`，因此无法\
                     保证操作落在期望的那条上——必须先用 id 消歧再发操作"
                ))
            }
            IdentityResolution::Absent { name } => Some(format!(
                "name={name} 在当前 JFR.check 里无对应条目：不得把「查不到」读成「已停止」，\
                 也可能是从未启动或目标 JVM 已更换（pid 复用）"
            )),
        }
    }
}

/// 一条 `JFR.check` 条目（两臂形状的并集，缺的字段留 `None` 而不是零值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckEntry {
    /// 行内 `Recording N:` 形式的编号（21 臂）
    pub leading_id: Option<u64>,
    /// `recording=N` 形式的编号（8 臂）
    pub recording_attr: Option<u64>,
    /// `name=` 值（8 臂带引号）
    pub name: Option<String>,
    /// name 原文是否带引号（形状指纹：带引号 = 8 臂形态）
    pub name_quoted: bool,
    /// 除 name/recording 之外的限额字段（如 `maxsize=250.0MB`、`duration=30s`）
    pub limits: BTreeMap<String, String>,
    /// 括号里的状态词（`running` / `stopped` / `dumped`）
    pub state_word: Option<String>,
    /// 原始行（进证据用）
    pub raw: String,
}

impl CheckEntry {
    /// 生效编号：优先 `recording=`（8 臂显式），否则行内 `Recording N:`（21 臂）。
    #[must_use]
    pub fn id(&self) -> Option<u64> {
        self.recording_attr.or(self.leading_id)
    }

    /// 是否处于录制中。
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.state_word
            .as_deref()
            .is_some_and(|word| word.eq_ignore_ascii_case("running"))
    }

    /// 本条目对应的复合身份。
    #[must_use]
    pub fn identity(&self) -> RecordingIdentity {
        RecordingIdentity::resolved(self.name.clone(), self.id())
    }

    /// 限额字段的原文（`maxsize=250.0MB` 一类），用于「上限是否真在目标侧生效」的核对。
    #[must_use]
    pub fn limit_text(&self) -> String {
        if self.limits.is_empty() {
            return "无".to_string();
        }
        self.limits
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// 一次 `JFR.check` 的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSnapshot {
    /// 条目（可能为空）
    pub entries: Vec<CheckEntry>,
    /// 是否为「没有录制」的空态（`No available recordings.`）
    pub empty_notice: bool,
    /// 是否完全无法解析（既无条目也非空态 ⇒ 未知，不当成空）
    pub unparsed: bool,
    /// 正文（已去横幅）
    pub body: String,
}

impl CheckSnapshot {
    /// 按 name 过滤后的条目（升序按编号，保证 `Ambiguous.ids` 稳定可断言）。
    #[must_use]
    pub fn entries_named(&self, name: &str) -> Vec<&CheckEntry> {
        let mut hits: Vec<&CheckEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.name.as_deref() == Some(name))
            .collect();
        hits.sort_by_key(|entry| entry.id().unwrap_or(u64::MAX));
        hits
    }

    /// 录制中的条目数。
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.is_running())
            .count()
    }
}

/// 解析 `JFR.check` 正文。
///
/// 逐行而不是整段匹配：两臂一行一条录制，且 21 臂会先给「空态提示」的两行文本
/// （`No available recordings.` + 空行 + `Use jcmd <pid> JFR.start to start a recording.`）。
#[must_use]
pub fn parse_check_body(body: &str) -> CheckSnapshot {
    let trimmed = body.trim();
    let empty_notice = trimmed.contains("No available recordings");
    let mut entries = Vec::new();
    for line in trimmed.lines() {
        let line = line.trim();
        if let Some(entry) = parse_check_line(line) {
            entries.push(entry);
        }
    }
    let unparsed = entries.is_empty() && !empty_notice && !trimmed.is_empty();
    CheckSnapshot {
        entries,
        empty_notice,
        unparsed,
        body: trimmed.to_string(),
    }
}

/// 解析单行（不是条目行返回 `None`，例如提示语 `Use JFR.check without options …`）。
///
/// 按**字节下标**扫描而不是 `char_indices` 迭代：值里可能含多字节字符（`name="堆分析"`），
/// 按字符数推进会把字节偏移当成字符数，从而跳到非字符边界上 panic。
fn parse_check_line(line: &str) -> Option<CheckEntry> {
    let trimmed = line.trim();
    let head = trimmed.strip_prefix("Recording")?;
    let (after_head, rest) = head.split_once(':')?;
    let leading_id = after_head.trim().parse::<u64>().ok();
    let mut entry = CheckEntry {
        leading_id,
        recording_attr: None,
        name: None,
        name_quoted: false,
        limits: BTreeMap::new(),
        state_word: None,
        raw: trimmed.to_string(),
    };
    let mut rest = rest.trim();
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix('(') {
            let Some(end) = inner.find(')') else { break };
            entry.state_word = Some(inner[..end].to_string());
            rest = inner[end + 1..].trim_start();
            continue;
        }
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim();
        // 只认字母数字键：括号说明、下一行的残留都不配当 key（宁可少读也不误读）。
        if key.is_empty() || !key.chars().all(|ch| ch.is_ascii_alphanumeric()) {
            break;
        }
        let value_start = eq + 1;
        let (value, quoted, consumed) = read_token(&rest[value_start..]);
        rest = rest[value_start + consumed..].trim_start();
        entry.name_quoted |= quoted;
        match key {
            "name" => entry.name = Some(value),
            "recording" => entry.recording_attr = value.parse::<u64>().ok(),
            _ => {
                entry.limits.insert(key.to_string(), value);
            }
        }
    }
    Some(entry)
}

/// 读一个值 token：带引号则取到闭合引号（实测 8 臂 `name="jpa-c"`，而规范允许的
/// `name="My Recording"` 含空格，按空白切词会把它截成 `"` 与 `My`）。
/// 返回 `(值, 是否带引号, 消耗字符数)`。
fn read_token(text: &str) -> (String, bool, usize) {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return (String::new(), false, 0);
    };
    if first == '"' {
        let mut value = String::new();
        let mut consumed = 1;
        for ch in chars {
            consumed += ch.len_utf8();
            if ch == '"' {
                return (value, true, consumed);
            }
            value.push(ch);
        }
        // 引号未闭合：按剩余全部处理，值里保留已读部分（不 panic，也不吞掉后面的字段）
        return (value, true, consumed);
    }
    let mut value = String::new();
    let mut consumed = 0;
    for ch in text.chars() {
        if ch.is_whitespace() {
            break;
        }
        consumed += ch.len_utf8();
        value.push(ch);
    }
    (value, false, consumed)
}

/// 解析一次 `JFR.check` 的结果（只在 [`JcmdOutcome::Executed`] 时调用）。
#[must_use]
pub fn parse_check(reply: &JcmdReply) -> CheckSnapshot {
    parse_check_body(strip_banner(&reply.stdout))
}

/// 按 name 在快照里定位身份（歧义与缺席都返回可披露的结论）。
#[must_use]
pub fn resolve_identity(name: &str, snapshot: &CheckSnapshot) -> IdentityResolution {
    let hits = snapshot.entries_named(name);
    match hits.len() {
        0 => IdentityResolution::Absent {
            name: name.to_string(),
        },
        1 => IdentityResolution::Unique(hits[0].identity()),
        _ => IdentityResolution::Ambiguous {
            name: name.to_string(),
            ids: hits.iter().filter_map(|entry| entry.id()).collect(),
        },
    }
}

/// 解析 `Started recording N. …` 回显里的编号（两臂同形，实测 `Started recording 1.` /
/// `Started recording 3.`）。
#[must_use]
pub fn parse_started_id(body: &str) -> Option<u64> {
    let marker = "Started recording";
    let at = body.find(marker)? + marker.len();
    // 实测两臂回显都是 `Started recording <id>.`（id 前有一个空格）：不按空白截断
    // 就会把空串送去 parse，结果恒为 None——录制编号自此永远进不了身份复合键。
    let rest = body[at..].trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// `JFR.dump` 回显的解析结果（§8.5 的导出证据来源）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpReply {
    /// 回显里的录制名（`Dumped recording "jpa-c",` —— 带引号）
    pub recording_name: Option<String>,
    /// 回显里的体积文本（`386.6 kB`），单位是 JDK 自己写的
    pub declared_size_text: Option<String>,
    /// 落盘路径（实测在**单独一行**，且前面有一个空白行）
    pub path: PathBuf,
    /// 原始正文
    pub body: String,
}

/// 解析 `Dumped recording "x", N kB written to:\n\n<path>`（两臂同形，实测）。
///
/// 路径取「`written to:` 之后的第一个非空行」：不能按最后一行取，因为 8 臂的正文
/// 后面还可能跟提示语，也不能从 `written to:` 同一行取——实测该行之后就是换行。
#[must_use]
pub fn parse_dump_reply(body: &str) -> Option<DumpReply> {
    let marker = "written to:";
    let at = body.find(marker)?;
    let head = &body[..at];
    let tail = &body[at + marker.len()..];
    let path_line = tail.lines().map(str::trim).find(|line| !line.is_empty())?;
    // 只收绝对路径：相对路径会在目标 CWD 里解析，登记段的包含校验也无从谈起。
    if path_line.is_empty() || !(path_line.starts_with('/') || path_line.contains(":\\")) {
        return None;
    }
    let text = head.trim();
    let recording_name = extract_quoted(text).map(str::to_string);
    let declared_size_text = extract_declared_size(text);
    Some(DumpReply {
        recording_name,
        declared_size_text,
        path: PathBuf::from(path_line),
        body: body.trim().to_string(),
    })
}

/// 取正文里第一处双引号之间的文本。
fn extract_quoted(text: &str) -> Option<&str> {
    let start = text.find('"')? + 1;
    let end = text[start..].find('"')? + start;
    Some(&text[start..end])
}

/// 取 `, 386.6 kB` 这一段体积文本（逗号之后到行尾之前）。
///
/// `head` 已经在 `written to:` 之前截断，故不能再找 " written to"（首版就是在这里
/// 恒返回 `None`，导致体积核对整条形同虚设）。同时验证首 token 确实是数：
/// 回显形状变了（如未来 JDK 写成 `386.6 kB (compressed)`）时宁可报缺也不编。
fn extract_declared_size(text: &str) -> Option<String> {
    let after = text.rsplit_once(',')?.1.trim();
    let size = after.split(" written to").next()?.trim();
    if size.is_empty() {
        return None;
    }
    let (number, _) = size.split_once(char::is_whitespace)?;
    number.parse::<f64>().ok()?;
    Some(size.to_string())
}

/// 把 JDK 的体积文本换成字节（实测 `386.6 kB` ↔ 真实 395864 字节，差 14 < 1 KiB）。
///
/// 单位按 **1024** 解释：`kB` 是 JDK 的写法，数值与 `bytes/1024` 的四位有效小数一致，
/// 若按 1000 解释会得到 386600 而不是 395864（差 2.3%，会把健康的产物判成体积不符）。
#[must_use]
pub fn parse_declared_bytes(text: &str) -> Option<u64> {
    let (number, unit) = text.trim().split_once(char::is_whitespace)?;
    let value: f64 = number.parse().ok()?;
    let scale = match unit.trim().to_ascii_lowercase().as_str() {
        "b" => 1.0,
        "kb" => 1024.0,
        "mb" => 1024.0 * 1024.0,
        "gb" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    // JDK 给的是**四舍五入后**的近似值，故这里也四舍五入回整数。f64 → u64 没有
    // `TryFrom`（NaN 无法定义），必须先有限性与范围检查再转。
    let bytes = value * scale;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes.round() as u64)
}

/// 导出完整性（§8.5「导出必须记录文件完整性和录制时间范围」的可判定形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactCompleteness {
    /// 摘要在位且体积与回显相符
    Verified,
    /// 摘要在位但体积与回显不符（差值超容差）
    SizeMismatch {
        /// 回显换算字节
        declared: u64,
        /// 实测字节
        actual: u64,
        /// 差值
        delta: u64,
    },
    /// 没有 sha256（上层未注入）：只能报「完整性未验证」，不得报 Verified
    IntegrityMissing,
    /// 产物不存在
    Missing,
}

impl ArtifactCompleteness {
    /// 是否可当成「完整产物」对外引用。
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        matches!(self, ArtifactCompleteness::Verified)
    }

    /// 披露语句（`Verified` 不需要）。
    #[must_use]
    pub fn disclosure(&self) -> Option<String> {
        match self {
            ArtifactCompleteness::Verified => None,
            ArtifactCompleteness::SizeMismatch {
                declared,
                actual,
                delta,
            } => Some(format!(
                "JFR 产物体积与回显不符：回显换算 {declared} 字节，实测 {actual} 字节（差 {delta}）。\
                 可能有多块未落全或截断，须交 parser-jfr 按 chunk 表判定"
            )),
            ArtifactCompleteness::IntegrityMissing => Some(
                "JFR 产物未登记 sha256：本 crate 不自建摘要算法（上层注入），完整性未验证"
                    .to_string(),
            ),
            ArtifactCompleteness::Missing => {
                Some("JFR.dump 回显了路径但产物不存在".to_string())
            }
        }
    }
}

/// 产物权限位（实测 **JFR dump 是 0644、heap dump 是 0600**，两者敏感面不同）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactPermissions {
    /// 权限位低 9 位（0o644 → 420）
    pub mode: u32,
}

impl ArtifactPermissions {
    /// 从 `stat` 的 mode 构造（只保留 rwx 九位）。
    #[must_use]
    pub const fn from_mode(mode: u32) -> Self {
        Self { mode: mode & 0o777 }
    }

    /// 其他用户是否可读（JFR 产物实测为 true，属必须披露的敏感面）。
    #[must_use]
    pub const fn world_readable(&self) -> bool {
        self.mode & 0o004 != 0
    }

    /// 其他用户是否可写。
    #[must_use]
    pub const fn world_writable(&self) -> bool {
        self.mode & 0o002 != 0
    }

    /// 八进制文本（进报告）。
    #[must_use]
    pub fn octal(&self) -> String {
        format!("{:04o}", self.mode)
    }

    /// 敏感面披露：JFR 产物里可能含类名、方法名、命令行与主机名。
    #[must_use]
    pub fn disclosure(&self) -> Option<String> {
        if !self.world_readable() {
            return None;
        }
        Some(format!(
            "产物权限 {} 对本机其他用户可读（实测 JDK 21 与 8 两臂的 JFR dump 都是 0644，\
             而 heap dump 是 0600）：录制内容含类/方法名、命令行与主机标识，落盘目录必须\
             自带隔离，或事后收紧权限",
            self.octal()
        ))
    }
}

/// §8.5 的导出凭据：路径 + 完整性 + 时间范围 + 权限 + 代际。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpReceipt {
    /// 录制身份（从 dump 回显的 name 与 check 的编号合并而来）
    pub identity: RecordingIdentity,
    /// 回显里的体积文本（原样保留，不做二次加工）
    pub declared_size_text: Option<String>,
    /// 回显换算字节
    pub declared_bytes: Option<u64>,
    /// 实测字节（`None` = 产物不存在或未 stat）
    pub actual_bytes: Option<u64>,
    /// 上层注入的 sha256（本 crate 不实现摘要）
    pub sha256: Option<String>,
    /// 时间范围（§8.5 第二元）；jcmd **不**给范围，只有本端 dump 时刻，
    /// 故 `started_at` 取自 start 的状态变更时刻，`ended_at` 取自本次导出时刻。
    pub recorded_from: Option<Timestamp>,
    /// 导出时刻
    pub recorded_to: Timestamp,
    /// 权限位
    pub permissions: Option<ArtifactPermissions>,
    /// 完整性判定
    pub completeness: ArtifactCompleteness,
    /// 上层的允许落点根目录校验后的产物路径（以 **JVM 回显**为准，回显不可解时用请求路径）
    pub path: PathBuf,
    /// 导出通道：`Dumped` = `JFR.dump` 落盘；`Repository` = 目标侧 repository（未实现）
    pub channel: DumpChannel,
}

/// 导出通道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpChannel {
    /// `JFR.dump filename=…`（本机实测两臂唯一可用的通道）
    JcmdDump,
    /// 目标 repository（需 RecordingStream/repository 命令，本 Stage 未交付，D-171）
    Repository,
}

impl DumpReceipt {
    /// 完整性判定（把体积与摘要两条证据合成一个结论）。
    #[must_use]
    pub fn judge_completeness(
        declared_bytes: Option<u64>,
        actual_bytes: Option<u64>,
        sha256: Option<String>,
    ) -> ArtifactCompleteness {
        let Some(actual) = actual_bytes else {
            return ArtifactCompleteness::Missing;
        };
        let Some(declared) = declared_bytes else {
            // 回显没给体积（8 臂 heap dump 即如此）时不能判「相符」，只能退化成
            // 「有摘要就行」——但摘要也缺时就彻底未验证。
            return if sha256.is_some() {
                ArtifactCompleteness::Verified
            } else {
                ArtifactCompleteness::IntegrityMissing
            };
        };
        let delta = u64::max(declared, actual) - u64::min(declared, actual);
        if delta > VOLUME_TOLERANCE_BYTES {
            return ArtifactCompleteness::SizeMismatch {
                declared,
                actual,
                delta,
            };
        }
        if sha256.is_none() {
            return ArtifactCompleteness::IntegrityMissing;
        }
        ArtifactCompleteness::Verified
    }

    /// 时间范围是否被明确记录（§8.5 判定）。
    #[must_use]
    pub fn has_time_range(&self) -> bool {
        self.recorded_from.is_some() && self.recorded_to.unix_millis().is_some()
    }

    /// 缺项披露（完整性 + 时间范围 + 权限三项，逐项给语句）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(note) = self.completeness.disclosure() {
            notes.push(note);
        }
        if !self.has_time_range() {
            notes.push(
                "导出凭据缺录制时间范围（§8.5）：jcmd 不回显时间范围，须由 start 时刻与本端 \
                 `jfr summary` 的 Start 字段补齐，二者都缺时不得声称时间范围已记录"
                    .to_string(),
            );
        }
        if let Some(permissions) = self.permissions {
            if let Some(note) = permissions.disclosure() {
                notes.push(note);
            }
        } else {
            notes.push("未登记产物权限位：无法判断是否对本机其他用户可读".to_string());
        }
        if let Some(note) = self.identity.gap_note() {
            notes.push(note);
        }
        notes
    }

    /// 转成交接用的 `ArtifactRef`（上层把它写进 `raw_artifact`）。
    #[must_use]
    pub fn to_artifact(&self) -> ArtifactRef {
        ArtifactRef {
            kind: ArtifactKind::JfrRecording,
            path: self.path.clone(),
            size: self.actual_bytes.map(jpa_kernel::DataSize::from_bytes),
            sha256: self.sha256.clone(),
        }
    }
}

/// 体积容差：JDK 回显是四位有效十进制小数（`386.6 kB`），故 1 KiB 以内的差属舍入。
pub const VOLUME_TOLERANCE_BYTES: u64 = 1024;

// ───────────────────────── chunk 交接（铁律 D3/D4）─────────────────────────

/// JFR chunk 魔数（`FLR\0`）。
pub const CHUNK_MAGIC: [u8; 4] = [b'F', b'L', b'R', 0];

/// chunk 头部长度（实测取前 16 字节即可定代际与块长）。
pub const CHUNK_HEADER_BYTES: usize = 16;

/// 单块头部（只含**边界**所需的字段，事件语义一律不在此处）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkHeader {
    /// 块起始偏移
    pub offset: u64,
    /// 格式主版本（21 臂实测 2，8u202 实测 0）
    pub major: u16,
    /// 格式次版本（21 臂 1，8u202 9）
    pub minor: u16,
    /// 头部声明的块长（**前进量**，与文件长度可以不等）
    pub chunk_size: u64,
}

impl ChunkHeader {
    /// 绝对块尾 = `start + chunkSize`（计划 §Stage 6 原文）。
    #[must_use]
    pub const fn absolute_end(&self) -> u64 {
        self.offset.wrapping_add(self.chunk_size)
    }

    /// 格式串（`2.1` / `0.9`）。
    #[must_use]
    pub fn format_text(&self) -> String {
        format!("{}.{}", self.major, self.minor)
    }
}

/// chunk 链停止的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainStop {
    /// 链正好覆盖到文件尾
    Complete,
    /// 链在链上偏移处没拿到魔数（**不得**跳去下一个魔数）
    MagicAbsent {
        /// 断链偏移
        at: u64,
    },
    /// 文件不足一个头部长度
    Truncated {
        /// 剩余字节
        remaining: u64,
    },
    /// 头部声明的块长为零或负（畸形，前进会死循环）
    NonPositiveSize {
        /// 畸形块的位置
        at: u64,
    },
    /// 头部声明的块长越过文件尾（截断的最后一块）
    ExtendsPastEof {
        /// 块起点
        at: u64,
        /// 声明终点
        declared_end: u64,
    },
    /// 超过块数上限（防止畸形文件把内存交给目标产物）
    GuardExceeded,
}

impl ChainStop {
    /// 是否为「正常结束」。
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        matches!(self, ChainStop::Complete)
    }

    /// 诊断语句（进交接说明，不参与解析决策）。
    #[must_use]
    pub fn disclosure(&self) -> Option<String> {
        match self {
            ChainStop::Complete => None,
            ChainStop::MagicAbsent { at } => Some(format!(
                "chunk 链在偏移 {at} 处魔数缺失：按铁律 D4 **停止前进**，不扫魔数重同步；\
                 该偏移之后交 parser-jfr 判截断"
            )),
            ChainStop::Truncated { remaining } => Some(format!(
                "文件尾部只剩 {remaining} 字节，不足一个 {CHUNK_HEADER_BYTES} 字节头部"
            )),
            ChainStop::NonPositiveSize { at } => {
                Some(format!("偏移 {at} 的块头部声明块长 <= 0：畸形，链在此停止"))
            }
            ChainStop::ExtendsPastEof { at, declared_end } => Some(format!(
                "偏移 {at} 的块声明终点 {declared_end} 越过文件尾：最后一块被截断"
            )),
            ChainStop::GuardExceeded => Some(format!(
                "块数超过上限 {MAX_CHUNK_GUARD}：判定为畸形文件，停止遍历"
            )),
        }
    }
}

/// 最多遍历多少块（上限本身是防 DoS，实测两臂产物都是 1~2 块）。
pub const MAX_CHUNK_GUARD: usize = 64;

/// chunk 表（交接给 `parser-jfr` 的**边界**信息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkTable {
    /// 链上的块（按偏移升序）
    pub chunks: Vec<ChunkHeader>,
    /// 文件总长
    pub file_size: u64,
    /// 停止原因
    pub stop: ChainStop,
    /// 魔数出现次数（**仅诊断**：`None` = 未统计；本模块**从不**用该值前进）
    pub magic_occurrences: Option<u64>,
}

impl ChunkTable {
    /// 按 `chunkSize` 遍历 chunk 链。
    ///
    /// `read_at(offset, len)` 返回 `None` 表示读不到（越界或 IO 失败）——此时按
    /// [`ChainStop::Truncated`] 停止，**不猜**。用回调而不是直接收 `&Path`：一是让
    /// 用例能在内存里造拼接文件，二是让上层可以传「只读头部」的受限句柄，
    /// 避免为了取边界把整个（可能几 GB 的）产物读进内存。
    #[must_use]
    pub fn walk<F>(file_size: u64, mut read_at: F) -> Self
    where
        F: FnMut(u64, usize) -> Option<Vec<u8>>,
    {
        let mut chunks = Vec::new();
        let mut offset: u64 = 0;
        let mut stop = ChainStop::Complete;
        while chunks.len() < MAX_CHUNK_GUARD {
            if offset >= file_size {
                stop = ChainStop::Complete;
                break;
            }
            if file_size - offset < CHUNK_HEADER_BYTES as u64 {
                stop = ChainStop::Truncated {
                    remaining: file_size - offset,
                };
                break;
            }
            let Some(head) = read_at(offset, CHUNK_HEADER_BYTES) else {
                stop = ChainStop::Truncated {
                    remaining: file_size - offset,
                };
                break;
            };
            if head.len() < CHUNK_HEADER_BYTES || head[..4] != CHUNK_MAGIC {
                stop = ChainStop::MagicAbsent { at: offset };
                break;
            }
            let major = u16::from_be_bytes([head[4], head[5]]);
            let minor = u16::from_be_bytes([head[6], head[7]]);
            let chunk_size = u64::from_be_bytes([
                head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15],
            ]);
            if chunk_size == 0 {
                chunks.push(ChunkHeader {
                    offset,
                    major,
                    minor,
                    chunk_size,
                });
                stop = ChainStop::NonPositiveSize { at: offset };
                break;
            }
            let end = offset.wrapping_add(chunk_size);
            chunks.push(ChunkHeader {
                offset,
                major,
                minor,
                chunk_size,
            });
            if end > file_size {
                stop = ChainStop::ExtendsPastEof {
                    at: offset,
                    declared_end: end,
                };
                break;
            }
            offset = end;
        }
        if chunks.len() >= MAX_CHUNK_GUARD && offset < file_size {
            stop = ChainStop::GuardExceeded;
        }
        Self {
            chunks,
            file_size,
            stop,
            magic_occurrences: None,
        }
    }

    /// 从真实文件读头部（只用 16 字节 seek 读，不整档载入）。
    #[must_use]
    pub fn from_file(path: &Path, file_size: u64) -> (Self, Option<String>) {
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(err) => {
                return (
                    Self {
                        chunks: Vec::new(),
                        file_size,
                        stop: ChainStop::Truncated { remaining: 0 },
                        magic_occurrences: None,
                    },
                    Some(format!("产物不可读：{err}")),
                )
            }
        };
        let table = Self::walk(file_size, |offset, len| {
            use std::io::{Read, Seek, SeekFrom};
            if file.seek(SeekFrom::Start(offset)).is_err() {
                return None;
            }
            let mut buffer = vec![0u8; len];
            match file.read_exact(&mut buffer) {
                Ok(()) => Some(buffer),
                Err(_) => None,
            }
        });
        let note = table.stop.disclosure();
        (table, note)
    }

    /// 补上魔数出现次数（**只作诊断**：写它不会改变任何前进决策）。
    #[must_use]
    pub fn with_magic_occurrences(mut self, occurrences: u64) -> Self {
        self.magic_occurrences = Some(occurrences);
        self
    }

    /// 尾部剩余字节（链停止时未被任何块覆盖的部分）。
    #[must_use]
    pub fn trailing_bytes(&self) -> u64 {
        let covered = self
            .chunks
            .last()
            .map_or(0, |last| u64::min(last.absolute_end(), self.file_size));
        self.file_size.saturating_sub(covered)
    }

    /// 块数。
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// 链上出现的格式代际（升序去重；拼接文件里可能混代）。
    #[must_use]
    pub fn formats(&self) -> BTreeSet<String> {
        self.chunks
            .iter()
            .map(|chunk| chunk.format_text())
            .collect()
    }

    /// 最严的代际判定（任一块是 0.9 即整档按不可读处理）。
    #[must_use]
    pub fn format_verdict(&self) -> JfrFormatVerdict {
        let mut verdict = JfrFormatVerdict::Empty;
        for chunk in &self.chunks {
            let item = JfrFormat::classify(chunk.major, chunk.minor);
            verdict = match (verdict, item) {
                (JfrFormatVerdict::Empty, next) => JfrFormatVerdict::Uniform(next),
                (JfrFormatVerdict::Uniform(prev), next) if prev == next => {
                    JfrFormatVerdict::Uniform(next)
                }
                (JfrFormatVerdict::Uniform(prev), next) => JfrFormatVerdict::Mixed {
                    first: prev,
                    second: next,
                },
                (mixed, _) => mixed,
            };
        }
        verdict
    }

    /// 造一个 `(chunk, type id)` 复合键（铁律 D3 的类型化入口）。
    ///
    /// `chunk_index` 越界即拒：让「忘了带 chunk 维度」在编译期之后的**第一次**调用
    /// 就炸，而不是等到两个不同块的同 id 在下游被合并成一个类型。
    pub fn type_key(&self, chunk_index: u32, type_id: u64) -> Result<TypeIdKey, JpaError> {
        let index = usize::try_from(chunk_index).unwrap_or(usize::MAX);
        if index >= self.chunks.len() {
            return Err(error(
                JpaError::invalid_input(format!(
                    "chunk 下标 {chunk_index} 越界（本表只有 {} 块）：type id 是**录制内**编号，\
                     跨块引用必须先定位到块",
                    self.chunks.len()
                )),
                "type_key",
            ));
        }
        Ok(TypeIdKey {
            chunk_index,
            type_id,
        })
    }

    /// 交接说明（给 `parser-jfr` 的一句话摘要 + 全部披露项）。
    #[must_use]
    pub fn handoff_notes(&self) -> Vec<String> {
        let mut notes = vec![format!(
            "chunk 表：{} 块，file_size={}，trailing={}，stop={:?}",
            self.chunks.len(),
            self.file_size,
            self.trailing_bytes(),
            self.stop
        )];
        if let Some(note) = self.stop.disclosure() {
            notes.push(note);
        }
        if let Some(occurrences) = self.magic_occurrences {
            notes.push(format!(
                "文件内魔数出现 {occurrences} 次 vs 链上块数 {}：差值只用于诊断（铁律 D4），\
                 前进量始终是 chunkSize",
                self.chunks.len()
            ));
        }
        match self.format_verdict() {
            JfrFormatVerdict::Uniform(format) => {
                notes.push(format!("格式代际 {}", format.label()));
                if let Some(note) = format.disclosure() {
                    notes.push(note);
                }
            }
            JfrFormatVerdict::Mixed { first, second } => notes.push(format!(
                "拼接文件混代际：{} 与 {}（须分块判定可读性，不得用第一块代表全档）",
                first.label(),
                second.label()
            )),
            JfrFormatVerdict::Empty => {
                notes.push("chunk 表为空：产物可能是 0 字节或非 JFR 文件".to_string())
            }
        }
        notes
    }
}

/// JFR 格式代际判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum JfrFormat {
    /// 0.9（JDK 8u202 实测）：JDK 21 的 `jfr` 工具直接拒读，8 又不带 `jfr` ⇒ **可录不可读**
    V0,
    /// 1.x
    V1,
    /// 2.x（JDK 21 实测 2.1）
    V2,
    /// 其他主版本：未验证过，不得放行也不得判死
    Unverified,
}

impl JfrFormat {
    /// 按头部 major/minor 分类。次版本不参与分类（0.9 与 0.5 同样不可读），
    /// 但必须留在 [`ChunkHeader`] 里供报告写 `0.9` 这种精确代际。
    #[must_use]
    pub const fn classify(major: u16, minor: u16) -> Self {
        match (major, minor) {
            (0, _) => Self::V0,
            (1, _) => Self::V1,
            (2, _) => Self::V2,
            _ => Self::Unverified,
        }
    }

    /// 代际标签（含次版本的由 [`ChunkHeader::format_text`] 负责，这里只给主代）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            JfrFormat::V0 => "0.x",
            JfrFormat::V1 => "1.x",
            JfrFormat::V2 => "2.x",
            JfrFormat::Unverified => "未知主版本",
        }
    }

    /// 本项目的解码链是否可能读到（真正的可用性由 `parser-jfr` 判定，这里只给**预判**）。
    ///
    /// 判 `false` 的唯一依据是实测：JDK 21 的 `jfr summary` 对 8u202 产物回
    /// `File version 0.9. Only … 1.x and 2.x`（POC-13/14 证据），故 0.x 必须显式
    /// 出 `UNSUPPORTED` + 原因串，而不是让上层拿到一个解析失败。
    #[must_use]
    pub const fn is_decodable(&self) -> bool {
        matches!(self, JfrFormat::V1 | JfrFormat::V2)
    }

    /// 不可读时的原因串（可解码返回 `None`）。
    #[must_use]
    pub fn disclosure(self) -> Option<String> {
        match self {
            JfrFormat::V1 | JfrFormat::V2 => None,
            JfrFormat::V0 => Some(
                "JFR 格式 0.x（JDK 8u202 实测 0.9）：可录不可读——JDK 21 的 jfr 工具按 \
                 `Only versions 1.x and 2.x` 拒读，JDK 8 不带 jfr 工具（D-169）"
                    .to_string(),
            ),
            JfrFormat::Unverified => {
                Some("JFR 主版本不在已验证集合（0/1/2）内：按未验证处理，不得当成支持".to_string())
            }
        }
    }
}

/// 整档代际结论（拼接文件可能混代）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JfrFormatVerdict {
    /// 无块
    Empty,
    /// 全档同代
    Uniform(JfrFormat),
    /// 混代（必须分块判）
    Mixed {
        /// 第一块的代际
        first: JfrFormat,
        /// 首个不同的代际
        second: JfrFormat,
    },
}

impl JfrFormatVerdict {
    /// 整档是否可解码（混代按不可解码处理，直到分块判定完成）。
    #[must_use]
    pub const fn is_decodable(&self) -> bool {
        matches!(self, JfrFormatVerdict::Uniform(format) if format.is_decodable())
    }
}

/// `(chunk, type id)` 复合键（铁律 D3 的最小类型化表达）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeIdKey {
    /// 块下标（本表内升序）
    pub chunk_index: u32,
    /// 录制内 type id
    pub type_id: u64,
}

impl TypeIdKey {
    /// 展示串（`chunk0/type 114`）。
    #[must_use]
    pub fn label(self) -> String {
        format!("chunk{}/type {}", self.chunk_index, self.type_id)
    }
}

// ───────────────────────────── 臂差与门控 ─────────────────────────────

/// 商业特性门控状态（**由实测文本判定，不按 JDK 版本号猜**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommercialGate {
    /// 未解锁（8 臂实测：`Java Flight Recorder not enabled.`）
    Gated {
        /// JDK 给出的解锁命令原文（照抄，不改写成我们的动词）
        unlock_hint: &'static str,
    },
    /// 已解锁（8 臂 `VM.unlock_commercial_features` 之后）
    Unlocked,
    /// 无商业门控概念（21 臂：`VM.unlock_commercial_features` 回 Unknown diagnostic command）
    NotPresent,
    /// 未探测
    Unknown,
}

impl CommercialGate {
    /// 门控下 JFR 是否可用（`Gated` 为 false：未解锁前发 `JFR.start` 就是注定失败的一次操作）。
    #[must_use]
    pub const fn blocks_recording(self) -> bool {
        matches!(self, CommercialGate::Gated { .. })
    }

    /// 是否阻塞「直接开录」这一步（未探测也算阻塞：**宁可多问一次**）。
    #[must_use]
    pub const fn must_probe_first(self) -> bool {
        matches!(self, CommercialGate::Gated { .. } | CommercialGate::Unknown)
    }

    /// 人读说明。
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            CommercialGate::Gated { .. } => "JFR 存在但被商业特性门控（需显式授权后解锁）",
            CommercialGate::Unlocked => "商业特性已解锁",
            CommercialGate::NotPresent => "该 JDK 无商业门控概念",
            CommercialGate::Unknown => "未探测门控状态",
        }
    }

    /// 从一次 `JFR.check` 的回复推断门控。
    ///
    /// 判据顺序有讲究：`Java Flight Recorder not enabled` 优先于「有条目」，因为
    /// 门控未开时正文**只有**这两行提示；而 21 臂的空态提示里没有该串。
    #[must_use]
    pub fn from_check_reply(outcome: &JcmdOutcome, reply: &JcmdReply) -> Self {
        let body = strip_banner(&reply.stdout);
        if body.contains("Java Flight Recorder not enabled") {
            return CommercialGate::Gated {
                unlock_hint: "VM.unlock_commercial_features",
            };
        }
        if matches!(outcome, JcmdOutcome::CommandUnknown) {
            return CommercialGate::NotPresent;
        }
        if body.contains("No available recordings") || body.contains("Recording") {
            // 能读到录制列表说明门控不在挡（21 臂恒真，8 臂仅在 unlock 后为真）
            return CommercialGate::Unlocked;
        }
        CommercialGate::Unknown
    }
}

/// `jcmd help` 未实测的项一律记「未探测」，因此臂能力表是**行为学**的：
/// 只登记本机拿到过原文的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JfrArmProfile {
    /// 门控状态
    pub gate: CommercialGate,
    /// `JFR.configure` 是否可用（8 臂 CommandUnknown ⇒ false）
    pub configure_available: Option<bool>,
    /// 已实测「该臂不认」的选项（21 臂 `filename`、8 臂 `-overwrite`/`-gz` 一类）
    pub rejected_options: BTreeSet<String>,
    /// 已实测「该臂认」的选项
    pub accepted_options: BTreeSet<String>,
    /// 判定依据原文摘要
    pub evidence: Vec<String>,
}

impl JfrArmProfile {
    /// 初值：只带门控，其余未探测。
    #[must_use]
    pub const fn new(gate: CommercialGate) -> Self {
        Self {
            gate,
            configure_available: None,
            rejected_options: BTreeSet::new(),
            accepted_options: BTreeSet::new(),
            evidence: Vec::new(),
        }
    }

    /// 记录一次「选项被拒」的行为学证据。
    pub fn note_rejected(&mut self, option: &str, evidence: impl Into<String>) {
        self.rejected_options.insert(option.to_string());
        self.evidence.push(evidence.into());
    }

    /// 记录一次「选项被接受」的行为学证据。
    pub fn note_accepted(&mut self, option: &str, evidence: impl Into<String>) {
        self.accepted_options.insert(option.to_string());
        self.evidence.push(evidence.into());
    }

    /// 某项是否可用（未探测返回 `None`，与「不支持」区分开——§16.4 七态的落点）。
    #[must_use]
    pub fn option_supported(&self, option: &str) -> Option<bool> {
        if self.accepted_options.contains(option) {
            return Some(true);
        }
        if self.rejected_options.contains(option) {
            return Some(false);
        }
        None
    }

    /// 探测过、且**只**探测过这些项 ⇒ 其余项必须披露为未探测。
    #[must_use]
    pub fn unprobed_note(&self) -> Option<String> {
        if self.accepted_options.is_empty() && self.rejected_options.is_empty() {
            return Some(
                "本臂未逐项探测 JFR 选项（只有 plan 的字段被拒时才产生证据）：不得据此断言\
                 该 JDK 支持全部选项"
                    .to_string(),
            );
        }
        None
    }
}

// ───────────────────────────── §4.2 八操作映射 ─────────────────────────────

/// §4.2 列出的八个生命周期操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordingOperation {
    /// Create Recording
    Create,
    /// Configure Recording
    Configure,
    /// Start Recording
    Start,
    /// Stop Recording
    Stop,
    /// Dump Recording
    Dump,
    /// Close Recording
    Close,
    /// Get Recording Status
    GetStatus,
    /// Get Recording Metadata
    GetMetadata,
}

impl RecordingOperation {
    /// §4.2 的八项全集（顺序与规范列表一致）。
    pub const ALL: [RecordingOperation; 8] = [
        RecordingOperation::Create,
        RecordingOperation::Configure,
        RecordingOperation::Start,
        RecordingOperation::Stop,
        RecordingOperation::Dump,
        RecordingOperation::Close,
        RecordingOperation::GetStatus,
        RecordingOperation::GetMetadata,
    ];

    /// 规范条目的原文。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            RecordingOperation::Create => "Create Recording",
            RecordingOperation::Configure => "Configure Recording",
            RecordingOperation::Start => "Start Recording",
            RecordingOperation::Stop => "Stop Recording",
            RecordingOperation::Dump => "Dump Recording",
            RecordingOperation::Close => "Close Recording",
            RecordingOperation::GetStatus => "Get Recording Status",
            RecordingOperation::GetMetadata => "Get Recording Metadata",
        }
    }

    /// 本 Stage 的 jcmd 命令名；`None` = jcmd 通道**没有**对应命令（必须披露，不得留空）。
    ///
    /// 三条缺席的裁定理由：
    /// - `Create`：jcmd 没有独立的 create，`JFR.start` 一步把 create+configure+start
    ///   折叠掉（实测回显直接是 `Started recording N.`）。映射到 `JFR.start` 会让
    ///   「发了两次命令」这种假事实进报告，故记缺席 + 折叠披露。
    /// - `Close`：21 臂无 close；8 臂 `JFR.stop` 有 `discard=true` 语义（本机未实测该参数，
    ///   故只记「未探测」而**不**照抄社区说法）。
    /// - `GetMetadata`：`JFR.check` 给的是运行态摘要，不是 §4.2 意义的元数据（事件族与
    ///   阈值等属 `jfr summary` / metadata，那是解析层的活）。
    #[must_use]
    pub const fn jcmd_command(self) -> Option<&'static str> {
        match self {
            RecordingOperation::Create => None,
            RecordingOperation::Configure => Some("JFR.configure"),
            RecordingOperation::Start => Some("JFR.start"),
            RecordingOperation::Stop => Some("JFR.stop"),
            RecordingOperation::Dump => Some("JFR.dump"),
            RecordingOperation::Close => None,
            RecordingOperation::GetStatus => Some("JFR.check"),
            RecordingOperation::GetMetadata => None,
        }
    }

    /// 缺席操作的披露语句（映射到命令的操作返回 `None`）。
    #[must_use]
    pub const fn absence_note(self) -> Option<&'static str> {
        match self {
            RecordingOperation::Create => Some(
                "JPA-03-003 §4.2 的 Create Recording 在 jcmd 通道无独立命令：实测 JFR.start \
                 一步折叠 create+configure+start（回显 `Started recording N.`），故状态机的 \
                 CREATED→CONFIGURED→RUNNING 只能经观测推断，不得声称逐态执行过",
            ),
            RecordingOperation::Close => Some(
                "JPA-03-003 §4.2 的 Close Recording 在 jcmd 通道无独立命令：JFR.stop 是否等价于 \
                 关闭（释放 repository）本机未实测，故状态机停在 STOPPED/DUMPED 并披露未关闭",
            ),
            RecordingOperation::GetMetadata => Some(
                "JPA-03-003 §4.2 的 Get Recording Metadata 在 jcmd 通道无对应命令：JFR.check \
                 只给运行态摘要；元数据须由 `jfr summary`/parser-jfr 提供，本 crate 不交付",
            ),
            _ => None,
        }
    }

    /// 本次实现在该操作上**实际做过的动作**（供追溯矩阵逐条回填）。
    #[must_use]
    pub const fn implemented_by(self) -> &'static str {
        match self {
            RecordingOperation::Create => "RecordingController::start（折叠实现，见 absence_note）",
            RecordingOperation::Configure => "RecordingController::configure",
            RecordingOperation::Start => "RecordingController::start",
            RecordingOperation::Stop => "RecordingController::stop",
            RecordingOperation::Dump => "RecordingController::dump",
            RecordingOperation::Close => "RecordingController::close（无等价命令时只记披露）",
            RecordingOperation::GetStatus => "RecordingController::status",
            RecordingOperation::GetMetadata => "RecordingController::metadata（字段缺失记 ABSENT）",
        }
    }
}

// ───────────────────────────── §4.3 影响约束 ─────────────────────────────

/// §4.3 列出的六项「可能影响 JVM 运行状态或资源消耗」的操作（原文六条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImpactConstraint {
    /// 启动高事件量 Recording
    HighEventVolume,
    /// 开启高频 Stack Trace 事件
    HighFrequencyStackTrace,
    /// 开启高频对象分配事件
    HighFrequencyAllocation,
    /// 开启高频锁竞争事件
    HighFrequencyLockContention,
    /// 延长 Recording 时长
    ExtendedDuration,
    /// 持续输出大规模事件文件
    ContinuousLargeOutput,
}

impl ImpactConstraint {
    /// §4.3 的全部六项。
    pub const ALL: [ImpactConstraint; 6] = [
        ImpactConstraint::HighEventVolume,
        ImpactConstraint::HighFrequencyStackTrace,
        ImpactConstraint::HighFrequencyAllocation,
        ImpactConstraint::HighFrequencyLockContention,
        ImpactConstraint::ExtendedDuration,
        ImpactConstraint::ContinuousLargeOutput,
    ];

    /// §4.3 的条目原文。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ImpactConstraint::HighEventVolume => "启动高事件量 Recording",
            ImpactConstraint::HighFrequencyStackTrace => "开启高频 Stack Trace 事件",
            ImpactConstraint::HighFrequencyAllocation => "开启高频对象分配事件",
            ImpactConstraint::HighFrequencyLockContention => "开启高频锁竞争事件",
            ImpactConstraint::ExtendedDuration => "延长 Recording 时长",
            ImpactConstraint::ContinuousLargeOutput => "持续输出大规模事件文件",
        }
    }

    /// 该约束是否被这份 plan 命中（**逐条给判据**，不是拍一个 severity）。
    #[must_use]
    pub fn hits(self, plan: &RecordingPlan) -> bool {
        match self {
            ImpactConstraint::HighEventVolume => {
                plan.expected_event_rate_per_sec
                    .is_some_and(|rate| rate >= 10_000)
                    || plan.enabled_events.len() >= 20
            }
            ImpactConstraint::HighFrequencyStackTrace => matches!(
                plan.stack_trace,
                crate::policy_templates::StackTraceSetting::All
            ),
            ImpactConstraint::HighFrequencyAllocation => plan
                .enabled_events
                .iter()
                .any(|event| event.starts_with("jdk.ObjectAllocation")),
            ImpactConstraint::HighFrequencyLockContention => plan
                .enabled_events
                .iter()
                .any(|event| event.starts_with("jdk.JavaMonitor")),
            ImpactConstraint::ExtendedDuration => plan
                .duration
                .is_some_and(|duration| duration.as_secs() > 300),
            ImpactConstraint::ContinuousLargeOutput => plan
                .max_size
                .is_some_and(|size| size.as_bytes() >= 512 * 1024 * 1024),
        }
    }
}

/// 由 plan 生成 §4.3 的影响记录（`TargetImpact` 落库用）。
///
/// `may_pause_target` 取 `Some(true)` 是有意的保守：JFR 本身按安全点采样的事件族
/// （如栈追踪）会引入停顿，而规范 §4.3 末句要求「必须受 JPA-05 安全规范约束」——
/// 填 `false` 等于替目标担保「不会停」。
#[must_use]
pub fn impact_of_plan(plan: &RecordingPlan) -> TargetImpact {
    let hits: Vec<ImpactConstraint> = ImpactConstraint::ALL
        .iter()
        .copied()
        .filter(|constraint| constraint.hits(plan))
        .collect();
    let severity = if hits.is_empty() {
        ImpactSeverity::Low
    } else if hits.contains(&ImpactConstraint::HighEventVolume)
        || hits.contains(&ImpactConstraint::ContinuousLargeOutput)
    {
        ImpactSeverity::High
    } else {
        ImpactSeverity::Moderate
    };
    let notes = if hits.is_empty() {
        format!(
            "§4.3 六项影响约束均未命中（模板 {}，档 {}）；仍按 Low 记录，因为 JFR 采样本身\
             不是零开销",
            plan.template.label(),
            plan.template.grade().label()
        )
    } else {
        format!(
            "命中 §4.3 约束 {} 项：{}",
            hits.len(),
            hits.iter()
                .map(|constraint| constraint.label())
                .collect::<Vec<_>>()
                .join(" / ")
        )
    };
    TargetImpact {
        severity,
        may_pause_target: Some(true),
        affected_threads: None,
        estimated_bytes: plan.max_size.map(|size| size.as_bytes()),
        estimated_duration_ms: plan
            .duration
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
        authorized_risk_tier: None,
        notes: Some(notes),
    }
}

// ───────────────────────────── 能力探针 ─────────────────────────────

/// JFR 控制面能力探针（`CapabilityKind::JfrControl`）。
///
/// 判据全部来自**实际发过的命令**，不用版本号推断（`domain::capability` 的
/// 「分类本身是事实陈述」纪律）：
/// - 门控未开 → `Unavailable` + `DisabledByTarget`（是目标侧的门，不是平台没有）；
/// - `JFR.check` 连命令都不认 → `Unavailable` + `NotSupportedOnPlatform`；
/// - 有条目或空态提示 → `Observed`（本端读到了回显，但没有第二来源交叉验证）。
#[must_use]
pub fn probe_jfr_control(
    outcome: &JcmdOutcome,
    reply: &JcmdReply,
    method: impl Into<String>,
) -> CapabilityEntry {
    let kind = CapabilityKind::JfrControl;
    let method = method.into();
    let gate = CommercialGate::from_check_reply(outcome, reply);
    let entry = match &gate {
        CommercialGate::Gated { unlock_hint } => CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::DisabledByTarget,
            method,
            format!("JFR.check 回 `Java Flight Recorder not enabled.`，需 {unlock_hint}（JDK 8u202 实测）"),
        ),
        CommercialGate::NotPresent
        | CommercialGate::Unknown
            if matches!(outcome, JcmdOutcome::CommandUnknown) =>
        {
            CapabilityEntry::blocked(
                kind,
                CapabilityState::Unavailable,
                UnavailableReason::NotSupportedOnPlatform,
                method,
                "JFR 命令族在该 JVM 上不存在（Unknown diagnostic command）".to_string(),
            )
        }
        _ => CapabilityEntry::available(
            kind,
            CapabilityState::Observed,
            method,
            format!("JFR.check 返回：{}", reply.body().trim()),
        ),
    };
    entry.with_source(CapabilityProbeSource::Jcmd)
}

/// JFR 事件流/产物可读性探针（`CapabilityKind::JfrStream`）。
///
/// 本条是 collector-jfr 的**交付面**（`collector-attach::capabilities.rs` 里它被记为
/// `NotProbed`，理由是那个 crate 不得依赖 parser-*；本 crate 读得到 16 字节头部，
/// 所以判定在这里做）。注意 `JfrStream` 在 `domain::capability` 里的后果描述是
/// 「已产出的 JFR 文件仍不可解析」——正对应 8u202 的 0.9 代际。
#[must_use]
pub fn probe_jfr_stream(table: &ChunkTable, method: impl Into<String>) -> CapabilityEntry {
    let kind = CapabilityKind::JfrStream;
    let verdict = table.format_verdict();
    let evidence = format!(
        "chunk 表 {} 块，格式 {:?}，trailing={} 字节，stop={:?}",
        table.chunk_count(),
        verdict,
        table.trailing_bytes(),
        table.stop
    );
    let entry = match verdict {
        JfrFormatVerdict::Empty => CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::ProbeFailed,
            method,
            format!("无 chunk 头部可判：{evidence}"),
        ),
        JfrFormatVerdict::Uniform(format) if format.is_decodable() => CapabilityEntry::available(
            kind,
            CapabilityState::Observed,
            method,
            format!("{format:?} 代际在已验证集合内（解码本身由 parser-jfr 判定）：{evidence}"),
        ),
        JfrFormatVerdict::Uniform(format) => CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            method,
            format!(
                "{}：{evidence}",
                format
                    .disclosure()
                    .unwrap_or_else(|| "代际不在可解码集合".to_string())
            ),
        ),
        JfrFormatVerdict::Mixed { first, second } => CapabilityEntry::blocked(
            kind,
            CapabilityState::Conflicted,
            UnavailableReason::ProbeFailed,
            method,
            format!(
                "拼接文件混代际（{first:?} 与 {second:?}）：整档可读性不可判，须分块处理：{evidence}"
            ),
        ),
    };
    entry.with_source(CapabilityProbeSource::Jcmd)
}

// ───────────────────────────── 控制器 ─────────────────────────────

/// 命令通道（抽成 trait 才能在没有 JDK 的 CI 里跑全套生命周期用例；
/// 真机形态是 [`crate::command::JcmdChannel`]）。
pub trait RecordingTransport {
    /// 执行一条语句。实现方**必须**保证：失败要么返回 `Err`，要么返回可分类的
    /// [`JcmdReply`]（rc=0 但正文是拒绝的那种形态正是本模块的核心难点）。
    fn run(&mut self, pid: u32, statement: &str) -> Result<JcmdReply, JpaError>;
}

/// 一次操作的返回值（状态 + 是否真的动了目标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationEffect {
    /// 已发命令且被 JVM 接受
    Applied,
    /// 未发命令（折叠、缺席或门控阻塞）
    Skipped {
        /// 原因（进披露）
        reason: &'static str,
    },
    /// 发了但被 JVM 拒绝
    Rejected,
}

impl OperationEffect {
    /// 是否改变了对目标的假设。
    #[must_use]
    pub const fn touched_target(&self) -> bool {
        matches!(self, OperationEffect::Applied)
    }
}

/// 一次操作的完整结果（含必须披露的折叠、缺席与臂差）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationResult {
    /// 对应 §4.2 的操作
    pub operation: RecordingOperation,
    /// 效果
    pub effect: OperationEffect,
    /// 迁移后的状态
    pub state: RecordingState,
    /// 实际发出的语句（未发则 `None`）
    pub statement: Option<String>,
    /// 分类结论
    pub outcome: Option<JcmdOutcome>,
    /// 必须写进报告的披露
    pub disclosures: Vec<String>,
}

impl OperationResult {
    /// 是否成功（`Applied` 才算）。
    #[must_use]
    pub const fn is_applied(&self) -> bool {
        matches!(self.effect, OperationEffect::Applied)
    }
}

/// Recording 生命周期控制器。
///
/// 它做三件事：发命令（经 [`RecordingTransport`]）、按 §4.1 推进状态机、把**所有
/// 折叠与缺席**攒进 `disclosures`。它不做预算判定（那是
/// [`crate::policy_templates::evaluate`]）也不做解析。
#[derive(Debug, Clone)]
pub struct RecordingController<T> {
    transport: T,
    pid: u32,
    machine: RecordingMachine,
    gate: CommercialGate,
    arm: JfrArmProfile,
    disclosures: Vec<String>,
    last_snapshot: Option<CheckSnapshot>,
    last_receipt: Option<DumpReceipt>,
}

/// §4.1 状态机（与控制器分开，便于纯逻辑用例不造 transport）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingMachine {
    identity: RecordingIdentity,
    state: RecordingState,
    changes: Vec<StateChange>,
    auto_end: Option<AutoEndRecord>,
}

impl RecordingMachine {
    /// 新建（进入 CREATED，首条历史记录 `from = None`）。
    #[must_use]
    pub fn new(identity: RecordingIdentity) -> Self {
        let at = Timestamp::now();
        Self {
            identity,
            state: RecordingState::Created,
            changes: vec![StateChange {
                from: None,
                to: RecordingState::Created,
                at,
                source: OperationSource::User,
                evidence: String::new(),
            }],
            auto_end: None,
        }
    }

    /// 当前状态。
    #[must_use]
    pub const fn state(&self) -> RecordingState {
        self.state
    }

    /// 身份。
    #[must_use]
    pub const fn identity(&self) -> &RecordingIdentity {
        &self.identity
    }

    /// 合并 start 回显的编号（`None` = 回显里没有编号，不动已有身份）。
    pub fn adopt_started_id(&mut self, recording_id: Option<u64>) {
        if let Some(id) = recording_id {
            self.identity.recording_id = Some(id);
        }
    }

    /// 迁移（非法迁移直接报错，并把「当前态 / 期望态 / 合法出边」写进错误里）。
    pub fn transition(
        &mut self,
        to: RecordingState,
        source: OperationSource,
        evidence: impl Into<String>,
    ) -> Result<(), JpaError> {
        if !RecordingState::can_transition(self.state, to) {
            // 合法出边用 `label()` 而不是 `{:?}`：报告与用户看到的是状态图上的
            // 大写节点名（CREATED/CONFIGURED/…），Debug 形态会把它们写成驼峰。
            let exits: Vec<&'static str> =
                self.state.successors().iter().map(|s| s.label()).collect();
            return Err(error(
                JpaError::invalid_input(format!(
                    "非法状态迁移 {} → {}（§4.1 状态图的合法出边：{exits:?}）",
                    self.state.label(),
                    to.label()
                )),
                "transition",
            )
            .with_diagnostic("current", self.state.label())
            .with_diagnostic("requested", to.label()));
        }
        let from = self.state;
        self.state = to;
        self.changes.push(StateChange {
            from: Some(from),
            to,
            at: Timestamp::now(),
            source,
            evidence: evidence.into(),
        });
        Ok(())
    }

    /// 记自动结束原因（§4.4 末句）。
    pub fn note_auto_end(&mut self, reason: AutoEndReason, evidence: impl Into<String>) {
        self.auto_end = Some(AutoEndRecord {
            reason,
            evidence: evidence.into(),
            at: Timestamp::now(),
        });
    }

    /// 自动结束记录。
    #[must_use]
    pub const fn auto_end(&self) -> Option<&AutoEndRecord> {
        self.auto_end.as_ref()
    }

    /// 迁移历史。
    #[must_use]
    pub fn history(&self) -> &[StateChange] {
        &self.changes
    }

    /// §4.1 末句合规性：每条历史记录都必须有时间与**可归因**的来源。
    ///
    /// 返回第一条违例（`None` = 全部合规）。用「返回违例」而不是 `bool`，是因为
    /// 门禁要把违例的那一步点名——`false` 不告诉你是第几条。
    #[must_use]
    pub fn first_unattributed_change(&self) -> Option<&StateChange> {
        self.changes
            .iter()
            .find(|change| change.at.unix_millis().is_none() || !change.source.is_attributable())
    }

    /// 录制开始的时刻（首条进入 RUNNING 的记录）。
    #[must_use]
    pub fn running_since(&self) -> Option<Timestamp> {
        self.changes
            .iter()
            .find(|change| change.to == RecordingState::Running)
            .map(|change| change.at.clone())
    }

    /// 最近一次状态变更的时刻。
    #[must_use]
    pub fn last_change_at(&self) -> Option<Timestamp> {
        self.changes.last().map(|change| change.at.clone())
    }
}

/// 目标侧不交付某操作的三种原因（计划 Test Plan「缺属性读 ABSENT 不读 0」的镜像）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absence {
    /// jcmd 通道根本没有这条命令（结构性缺席）
    ChannelGap,
    /// 该臂不认该参数（臂差，实测 `Unknown argument 'filename'`）
    ArmGap,
    /// 本 Stage 未交付（RecordingStream/repository，D-171）
    NotDelivered,
}

impl Absence {
    /// 词表标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Absence::ChannelGap => "CHANNEL_GAP",
            Absence::ArmGap => "ARM_GAP",
            Absence::NotDelivered => "NOT_DELIVERED",
        }
    }
}

/// `Get Recording Metadata` 的字段态（**ABSENT 而不是零值**）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue<T> {
    /// 实测拿到
    Present(T),
    /// 明确缺席（附原因）
    Absent(Absence, String),
}

impl<T> FieldValue<T> {
    /// 是否拿到值。
    #[must_use]
    pub fn is_present(&self) -> bool {
        matches!(self, FieldValue::Present(_))
    }

    /// 取值。
    #[must_use]
    pub fn value(&self) -> Option<&T> {
        match self {
            FieldValue::Present(value) => Some(value),
            FieldValue::Absent(..) => None,
        }
    }
}

/// `Get Recording Metadata` 在本通道的可得信息（每项独立判 ABSENT）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingMetadata {
    /// 录制名
    pub name: FieldValue<String>,
    /// JDK 侧编号
    pub recording_id: FieldValue<u64>,
    /// 限额（`maxsize=250.0MB` 一类）
    pub limits: FieldValue<BTreeMap<String, String>>,
    /// 事件族清单（jcmd 不回显 ⇒ 恒 `Absent`）
    pub event_families: FieldValue<Vec<String>>,
    /// 元数据说明
    pub notes: Vec<String>,
}

/// `JFR.start` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartOutcome {
    /// 操作结果
    pub result: OperationResult,
    /// 上限形态（复用 policy_templates 的判定）
    pub notice: StartNotice,
    /// 合并后的身份
    pub identity: RecordingIdentity,
}

impl<T: RecordingTransport> RecordingController<T> {
    /// 以给定传输层与 pid 构造（初态 CREATED，门控未探测）。
    #[must_use]
    pub fn new(transport: T, pid: u32, name: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            transport,
            pid,
            machine: RecordingMachine::new(RecordingIdentity::by_name(name)),
            gate: CommercialGate::Unknown,
            arm: JfrArmProfile::new(CommercialGate::Unknown),
            disclosures: Vec::new(),
            last_snapshot: None,
            last_receipt: None,
        }
    }

    /// 状态机引用。
    #[must_use]
    pub const fn machine(&self) -> &RecordingMachine {
        &self.machine
    }

    /// 当前状态。
    #[must_use]
    pub fn state(&self) -> RecordingState {
        self.machine.state()
    }

    /// 身份。
    #[must_use]
    pub const fn identity(&self) -> &RecordingIdentity {
        &self.machine.identity
    }

    /// 门控状态。
    #[must_use]
    pub const fn gate(&self) -> CommercialGate {
        self.gate
    }

    /// 臂能力表。
    #[must_use]
    pub const fn arm(&self) -> &JfrArmProfile {
        &self.arm
    }

    /// 累计披露（折叠、缺席、体积不符、权限…）。
    #[must_use]
    pub fn disclosures(&self) -> &[String] {
        &self.disclosures
    }

    /// 最近一次 check 快照。
    #[must_use]
    pub const fn last_snapshot(&self) -> Option<&CheckSnapshot> {
        self.last_snapshot.as_ref()
    }

    /// 最近一次导出凭据。
    #[must_use]
    pub const fn last_receipt(&self) -> Option<&DumpReceipt> {
        self.last_receipt.as_ref()
    }

    fn push_disclosure(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.disclosures.contains(&note) {
            self.disclosures.push(note);
        }
    }

    /// 发一条语句并把 rc=0 的拒绝形态翻译成 `Err`（所有操作共用的收口）。
    fn call(&mut self, statement: &str) -> Result<(JcmdReply, JcmdOutcome), JpaError> {
        let reply = self.transport.run(self.pid, statement)?;
        let outcome = reply.outcome();
        Ok((reply, outcome))
    }

    /// §4.2 Get Recording Status（`JFR.check`）。
    ///
    /// 这是唯一能安全重复调用的操作，因此也用它来**探测门控**：8 臂未 unlock 时
    /// check 回的就是门控提示，不需要额外发一条会改状态的操作。
    pub fn status(&mut self, source: OperationSource) -> Result<CheckSnapshot, JpaError> {
        let statement = "JFR.check".to_string();
        let (reply, outcome) = self.call(&statement)?;
        match &outcome {
            JcmdOutcome::CommandUnknown => {
                self.gate = CommercialGate::NotPresent;
                self.arm = JfrArmProfile::new(CommercialGate::NotPresent);
                return Err(error(
                    JpaError::unsupported_version(
                        "该 JVM 不提供 JFR 命令族（jcmd 回 Unknown diagnostic command）：\
                         JFR 控制不可用，须改用其他手段（GC 日志 / JFR 由应用内启用）",
                    ),
                    "status",
                )
                .with_diagnostic("statement", statement)
                .with_diagnostic("body", reply.body().to_string()));
            }
            JcmdOutcome::TargetUnreachable { needle } => {
                return Err(error(
                    JpaError::invalid_input(format!(
                        "目标不可达（判据 {needle}），JFR.check 未到达 JVM"
                    )),
                    "status",
                )
                .with_diagnostic("statement", statement));
            }
            _ => {}
        }
        self.gate = CommercialGate::from_check_reply(&outcome, &reply);
        self.arm.gate = self.gate;
        let body = reply.body();
        let mut snapshot = if is_empty_notice(body) {
            CheckSnapshot {
                entries: Vec::new(),
                empty_notice: true,
                unparsed: false,
                body: body.trim().to_string(),
            }
        } else {
            parse_check_body(body)
        };
        if snapshot.unparsed && self.gate.blocks_recording() {
            // 门控未开时正文只有那两行提示，**不是「解析失败」**：把它改回已解释，
            // 否则一次正常的门控探测会额外背一条「无法解析」的假披露。
            snapshot.unparsed = false;
            self.push_disclosure(
                "JFR.check 无条目是因为目标侧商业门控（Java Flight Recorder not enabled），\
                 不是回显不可解析"
                    .to_string(),
            );
        }
        if snapshot.unparsed {
            self.push_disclosure(format!(
                "JFR.check 正文无法解析成条目（既无 `Recording` 开头的行，也非空态提示）：\
                 按未知处理，不当成「没有录制」。正文：{}",
                snapshot.body
            ));
        }
        if snapshot.empty_notice {
            // 实测：空态提示 rc=0，且这是**正常初态**，不是失败。
            if self.machine.state() == RecordingState::Running {
                // RUNNING 却查不到条目：录制没了（目标重启或自动结束），必须记原因。
                self.machine.note_auto_end(
                    AutoEndReason::TargetExit,
                    format!("JFR.check 回 No available recordings 而本端状态仍是 RUNNING：{body}"),
                );
                self.push_disclosure(
                    "本端记为 RUNNING 但目标已无该录制：已按 §4.4「JVM 退出时结束」推断触发\
                     原因（推断而非观测，见 AutoEndReason::is_inferred_from_absence），\
                     不得对外声称录制正常结束"
                        .to_string(),
                );
                // 走 transition 而不是直接改字段：§4.1 末句要「变更时间 + 操作来源」，
                // 绕过 transition 就会漏一条历史，审计面上一致性无法证明。
                self.machine
                    .transition(RecordingState::Stopped, source, "JFR.check 空态")?;
            }
        } else if let Some(entry) = snapshot
            .entries
            .iter()
            .find(|entry| entry.name == self.machine.identity().name)
        {
            self.machine.adopt_started_id(entry.id());
        }
        self.last_snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// §4.2 Create + Configure + Start 的实际入口（`JFR.start`）。
    ///
    /// 门控阻塞时**不发命令**直接返回错误：实测未 unlock 时 `JFR.start` 仍会被 JVM
    /// 接受并失败（rc=0 + 文本），白跑一次 attach 还会把「我们没授权」混进「目标没开」。
    pub fn start(
        &mut self,
        plan: &RecordingPlan,
        supported_options: &[&str],
        source: OperationSource,
    ) -> Result<StartOutcome, JpaError> {
        if self.gate.blocks_recording() {
            return Err(error(
                JpaError::permission_denied(format!(
                    "JFR 被目标侧商业门控挡住（{}）：须显式发起 unlock 并留审计，本控制器\
                     **不擅自**改变目标 JVM 状态",
                    self.gate.description()
                )),
                "start",
            )
            .with_diagnostic("unlock_hint", "VM.unlock_commercial_features"));
        }
        let name = self
            .machine
            .identity()
            .name
            .clone()
            .unwrap_or_else(|| "jpa".to_string());
        let (pairs, dropped) = plan.jcmd_pairs(supported_options)?;
        let mut statement_pairs: Vec<(&str, String)> = vec![("name", name.clone())];
        statement_pairs.extend(pairs);
        let statement = quote_statement(
            "JFR.start",
            &statement_pairs
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect::<Vec<(&str, &str)>>(),
        )?;
        let mut disclosures = Vec::new();
        if !dropped.is_empty() {
            disclosures.push(format!(
                "本臂不提供的 JFR 选项已丢弃并披露（不是静默降频）：{}",
                dropped.join(",")
            ));
        }
        for operation in [RecordingOperation::Create, RecordingOperation::Configure] {
            if let Some(note) = operation.absence_note() {
                disclosures.push(note.to_string());
            }
        }
        if let Some(note) = self.arm.unprobed_note() {
            disclosures.push(note);
        }
        let (reply, outcome) = self.call(&statement)?;
        let effect = match &outcome {
            JcmdOutcome::Executed => OperationEffect::Applied,
            JcmdOutcome::CommandUnknown => {
                disclosures.push(
                    "JFR.start 在该 JVM 上是 Unknown diagnostic command ⇒ UNSUPPORTED（不是\
                     参数写错，也不是权限问题）"
                        .to_string(),
                );
                OperationEffect::Rejected
            }
            other => {
                disclosures.push(format!("JFR.start 未成功：{other:?}"));
                OperationEffect::Rejected
            }
        };
        let body = reply.body().to_string();
        let notice = parse_start_notice(&body);
        match &notice {
            StartNotice::JdkSubstituted { substituted } => disclosures.push(format!(
                "JDK 替用户补了上限（{substituted}）：§7.4.6 要求的是**用户显式**配置，\
                 且 §7.5 末条禁止静默改变已启动录制的配置 ⇒ 必须披露而不是当成合规"
            )),
            StartNotice::Unbounded => disclosures.push(
                "JVM 回显 `No limit (duration/maxsize/maxage) in use.`：无界录制，违反 §7.4.6"
                    .to_string(),
            ),
            StartNotice::Unknown => disclosures.push(format!(
                "JFR.start 回显无法识别上限形态，按未确认处理。正文：{body}"
            )),
            StartNotice::Bounded => {}
        }
        let identity = RecordingIdentity::resolved(
            Some(name),
            parse_started_id(&body).or(self.machine.identity().recording_id),
        );
        let result = OperationResult {
            operation: RecordingOperation::Start,
            effect,
            state: self.machine.state(),
            statement: Some(statement),
            outcome: Some(outcome.clone()),
            disclosures,
        };
        if !result.is_applied() {
            self.machine
                .transition(RecordingState::Failed, source, body.clone())
                .ok();
            self.disclosures.extend(result.disclosures.clone());
            return Err(error(
                JpaError::unsupported_version(format!(
                    "JFR Recording 启动失败（UNSUPPORTED + 真实原因串）：{}",
                    result
                        .outcome
                        .as_ref()
                        .map_or_else(|| body.clone(), |outcome| format!("{outcome:?}"))
                )),
                "start",
            )
            .with_diagnostic("statement", result.statement.clone().unwrap_or_default())
            .with_diagnostic("body", body));
        }
        self.machine.adopt_started_id(identity.recording_id);
        // §4.1 **没有** CREATED → RUNNING 这条边，而 jcmd 通道把 Create/Configure/Start
        // 折叠成一条命令。折叠必须补记成一次 CONFIGURED 迁移并披露「该态由折叠推断」，
        // 否则要么违反状态图（等于私改规范），要么留下一段查不到来源的空档（模块纪律第 3 条）。
        if self.machine.state() == RecordingState::Created {
            self.machine.transition(
                RecordingState::Configured,
                source,
                "JFR.start 折叠：Create/Configure 未单独发命令",
            )?;
            self.push_disclosure(
                "CONFIGURED 由折叠命令补记（不是一次独立的 JFR.configure）：审计上须按推断读"
                    .to_string(),
            );
        }
        self.machine
            .transition(RecordingState::Running, source, body)?;
        for note in &result.disclosures {
            self.push_disclosure(note.clone());
        }
        Ok(StartOutcome {
            result,
            notice,
            identity,
        })
    }

    /// §4.2 Configure Recording（`JFR.configure`）。
    ///
    /// 两臂行为不同且**都必须实测**：8 臂整条命令不存在（`CommandUnknown`），21 臂命令
    /// 在但 `filename` 不认（`Rejected("Unknown argument")`）。本函数把两种缺席分别登记为
    /// [`Absence::ChannelGap`] 与 [`Absence::ArmGap`]，返回 `Ok(None)` 而不是 `Err`——
    /// 配置没做成不等于录制不能启动（start 自带 settings）。
    pub fn configure(
        &mut self,
        pairs: &[(&str, &str)],
        source: OperationSource,
    ) -> Result<Option<OperationResult>, JpaError> {
        let statement = quote_statement("JFR.configure", pairs)?;
        let (reply, outcome) = self.call(&statement)?;
        let body = reply.body().to_string();
        let result = match &outcome {
            JcmdOutcome::Executed => {
                self.machine
                    .transition(RecordingState::Configured, source, body)?;
                OperationResult {
                    operation: RecordingOperation::Configure,
                    effect: OperationEffect::Applied,
                    state: self.machine.state(),
                    statement: Some(statement),
                    outcome: Some(outcome),
                    disclosures: Vec::new(),
                }
            }
            JcmdOutcome::CommandUnknown => {
                self.arm.configure_available = Some(false);
                OperationResult {
                    operation: RecordingOperation::Configure,
                    effect: OperationEffect::Skipped {
                        reason: Absence::ChannelGap.label(),
                    },
                    state: self.machine.state(),
                    statement: Some(statement),
                    outcome: Some(outcome),
                    disclosures: vec![format!(
                        "{}：JFR.configure 在该臂不存在（8 臂实测 Unknown diagnostic command），\
                         故 §4.1 的 CONFIGURED 态不可达，只能由 start 折叠推进",
                        Absence::ChannelGap.label()
                    )],
                }
            }
            JcmdOutcome::Rejected { needle, detail } => {
                for (key, _) in pairs {
                    if !key.starts_with('-') {
                        self.arm.note_rejected(key, format!("{needle}：{detail}"));
                    }
                }
                OperationResult {
                    operation: RecordingOperation::Configure,
                    effect: OperationEffect::Rejected,
                    state: self.machine.state(),
                    statement: Some(statement),
                    outcome: Some(outcome.clone()),
                    disclosures: vec![format!(
                        "{}：参数被拒（判据 {needle}，{detail}）——这是**臂差**，不等于命令不存在",
                        Absence::ArmGap.label()
                    )],
                }
            }
            other => OperationResult {
                operation: RecordingOperation::Configure,
                effect: OperationEffect::Rejected,
                state: self.machine.state(),
                statement: Some(statement),
                outcome: Some(other.clone()),
                disclosures: vec![format!("JFR.configure 通道异常：{other:?}")],
            },
        };
        for note in &result.disclosures {
            self.push_disclosure(note.clone());
        }
        Ok(Some(result))
    }

    /// §4.2 Dump Recording（`JFR.dump`，**filename 强制显式**）。
    ///
    /// 不给 filename 的话产物会落到**目标**默认位置（21 臂实测目标 CWD 的
    /// `hotspot-pid-*.jfr`，含 PID 属脱敏面；本轮受控臂未复现 ⇒ 按未确认可复现处理，
    /// 见入口文档），既拿不到路径也管不住落点。因此这里直接拒空路径。
    pub fn dump(
        &mut self,
        path: &Path,
        allowed_root: Option<&Path>,
        actual_bytes: Option<u64>,
        sha256: Option<String>,
        permissions: Option<ArtifactPermissions>,
        source: OperationSource,
    ) -> Result<DumpReceipt, JpaError> {
        if !path.is_absolute() {
            return Err(error(
                JpaError::invalid_input(format!(
                    "JFR.dump 的 filename 必须是绝对路径：相对路径会在**目标 JVM 的工作目录**里\
                     解析（不是本端目录）：{}",
                    path.display()
                )),
                "dump",
            ));
        }
        if let Some(root) = allowed_root {
            if !path.starts_with(root) {
                let root_text = root.display().to_string();
                return Err(error(
                    JpaError::permission_denied(format!(
                        "JFR 产物路径 {} 不在允许的落点 {root_text} 内：拒绝写出会话目录之外的\
                         文件（heap dump 同规则，JPA-03-007 §4.5）",
                        path.display()
                    )),
                    "dump",
                )
                .with_diagnostic("allowed_root", root_text));
            }
        }
        let name = self.machine.identity().name.clone().ok_or_else(|| {
            error(
                JpaError::invalid_input(
                    "dump 前必须已知录制 name：身份缺 name 时 JFR.dump 会按 name 选择失败",
                ),
                "dump",
            )
        })?;
        let statement = quote_statement(
            "JFR.dump",
            &[
                ("name", name.as_str()),
                ("filename", &path.to_string_lossy()),
            ],
        )?;
        let (reply, outcome) = self.call(&statement)?;
        let body = reply.body().to_string();
        if !matches!(outcome, JcmdOutcome::Executed) {
            self.push_disclosure(format!("JFR.dump 未成功：{outcome:?}；正文：{body}"));
            return Err(error(
                JpaError::invalid_input(format!(
                    "JFR.dump 失败（判据 {:?}）：{body}",
                    match &outcome {
                        JcmdOutcome::Rejected { needle, .. } => *needle,
                        JcmdOutcome::CommandUnknown => "Unknown diagnostic command",
                        _ => "通道层",
                    }
                )),
                "dump",
            )
            .with_diagnostic("statement", statement));
        }
        let parsed = parse_dump_reply(&body);
        let declared_size_text = parsed
            .as_ref()
            .and_then(|item| item.declared_size_text.clone());
        let declared_bytes = declared_size_text.as_deref().and_then(parse_declared_bytes);
        let recorded_to = Timestamp::now();
        let receipt = DumpReceipt {
            identity: RecordingIdentity::resolved(
                parsed
                    .as_ref()
                    .and_then(|item| item.recording_name.clone())
                    .or(Some(name)),
                self.machine.identity().recording_id,
            ),
            declared_size_text,
            declared_bytes,
            actual_bytes,
            completeness: DumpReceipt::judge_completeness(
                declared_bytes,
                actual_bytes,
                sha256.clone(),
            ),
            sha256,
            recorded_from: self.machine.running_since(),
            recorded_to,
            permissions,
            path: parsed
                .as_ref()
                .map(|item| item.path.clone())
                .unwrap_or_else(|| path.to_path_buf()),
            channel: DumpChannel::JcmdDump,
        };
        for note in receipt.disclosures() {
            self.push_disclosure(note);
        }
        if parsed.is_none() {
            self.push_disclosure(format!(
                "JFR.dump 回显无法解析出路径（正文：{body}）：登记段按**请求路径**记账，\
                 并在披露里说明该路径未经 JVM 确认"
            ));
        }
        if self.machine.state() == RecordingState::Running {
            // 实测两臂都可以在 RUNNING 时 dump（`JFR.dump` 不要求先 stop）。
            // §4.1 却只给了 STOPPED → DUMPED 一条入边，故这里先停再记 DUMPED，
            // 而不是私自加边——加边等于改规范状态图。
            self.machine
                .transition(RecordingState::Stopped, source, body.clone())?;
        }
        self.machine
            .transition(RecordingState::Dumped, source, body)?;
        self.last_receipt = Some(receipt.clone());
        Ok(receipt)
    }

    /// §4.2 Stop Recording（`JFR.stop`）+ **停止后复查剩余条数**。
    ///
    /// 复查是必需的：实测同名两条录制时两次 `JFR.stop` 都回成功，只看回显会以为
    /// 「已经停干净了」。
    pub fn stop(&mut self, source: OperationSource) -> Result<OperationResult, JpaError> {
        let name =
            self.machine.identity().name.clone().ok_or_else(|| {
                error(JpaError::invalid_input("stop 前必须已知录制 name"), "stop")
            })?;
        let statement = quote_statement("JFR.stop", &[("name", name.as_str())])?;
        let (reply, outcome) = self.call(&statement)?;
        let body = reply.body().to_string();
        let mut disclosures = Vec::new();
        let effect = match &outcome {
            JcmdOutcome::Executed => {
                disclosures.push(format!("已发 JFR.stop name={name}，回显：{body}"));
                OperationEffect::Applied
            }
            JcmdOutcome::Rejected { needle, detail } => {
                disclosures.push(format!(
                    "JFR.stop 被拒（判据 {needle}）：{detail}——注意实测 rc=0 也会走到这里，\
                     退出码不可信"
                ));
                OperationEffect::Rejected
            }
            other => {
                disclosures.push(format!("JFR.stop 通道结论：{other:?}"));
                OperationEffect::Rejected
            }
        };
        // 复查（同一条 JFR.check）：剩余同名条数。**必须复查**：实测同名两条录制时
        // 两次 JFR.stop 都回成功，只看回显会以为已经停干净。
        let (check_reply, check_outcome) = self.call("JFR.check")?;
        if matches!(check_outcome, JcmdOutcome::Executed) {
            let snapshot = parse_check_body(check_reply.body());
            let hits = snapshot.entries_named(&name);
            if hits.is_empty() {
                disclosures.push(format!("复查通过：JFR.check 里已无 name={name} 的条目"));
            } else {
                disclosures.push(format!(
                    "复查发现仍有 {} 条 name={name} 的录制（id {:?}）：jcmd 的 stop **按 name \
                     选择**，同名多开时一次 stop 不能停干净",
                    hits.len(),
                    hits.iter()
                        .filter_map(|entry| entry.id())
                        .collect::<Vec<_>>()
                ));
            }
        } else {
            disclosures.push("复查失败：JFR.check 不可用，无法确认是否真的停止".to_string());
        }
        if effect == OperationEffect::Applied
            && RecordingState::can_transition(self.machine.state(), RecordingState::Stopped)
        {
            self.machine
                .transition(RecordingState::Stopped, source, body.clone())?;
        }
        for note in &disclosures {
            self.push_disclosure(note.clone());
        }
        Ok(OperationResult {
            operation: RecordingOperation::Stop,
            effect,
            state: self.machine.state(),
            statement: Some(statement),
            outcome: Some(outcome),
            disclosures,
        })
    }

    /// §4.2 Close Recording（**无 jcmd 等价命令**，只记披露）。
    ///
    /// 返回 `Skipped` 而不是伪造一次成功：状态机停在 STOPPED/DUMPED 时，
    /// 上层必须知道「目标侧资源未显式释放」。
    pub fn close(&mut self) -> OperationResult {
        let note = RecordingOperation::Close
            .absence_note()
            .unwrap_or("Close 无 jcmd 等价命令")
            .to_string();
        self.push_disclosure(note.clone());
        OperationResult {
            operation: RecordingOperation::Close,
            effect: OperationEffect::Skipped {
                reason: Absence::ChannelGap.label(),
            },
            state: self.machine.state(),
            statement: None,
            outcome: None,
            disclosures: vec![note],
        }
    }

    /// §4.2 Get Recording Metadata（每项独立判 ABSENT）。
    #[must_use]
    pub fn metadata(&self) -> RecordingMetadata {
        let snapshot = self.last_snapshot.clone();
        let name = self
            .identity()
            .name
            .clone()
            .map(FieldValue::Present)
            .unwrap_or_else(|| {
                FieldValue::Absent(
                    Absence::ChannelGap,
                    "start 回显里没有 name，且没有 check 快照可补".to_string(),
                )
            });
        let recording_id = self
            .identity()
            .recording_id
            .map(FieldValue::Present)
            .unwrap_or_else(|| {
                FieldValue::Absent(
                    Absence::ChannelGap,
                    "jcmd 的 dump 回显只有 name，编号只在 start/check 里给".to_string(),
                )
            });
        let limits = match snapshot.as_ref().and_then(|item| {
            item.entries
                .iter()
                .find(|entry| entry.name == self.identity().name)
        }) {
            Some(entry) if !entry.limits.is_empty() => FieldValue::Present(entry.limits.clone()),
            _ => FieldValue::Absent(
                Absence::ChannelGap,
                "JFR.check 未回显限额字段（实测 21 臂给 maxsize，8 臂不给）".to_string(),
            ),
        };
        let mut notes = vec![RecordingOperation::GetMetadata
            .absence_note()
            .unwrap_or_default()
            .to_string()];
        if let Some(item) = snapshot.as_ref().filter(|item| item.empty_notice) {
            notes.push(format!(
                "元数据来自一次空态 check（正文：{}）：所有字段按缺席处理",
                item.body
            ));
        }
        RecordingMetadata {
            name,
            recording_id,
            limits,
            event_families: FieldValue::Absent(
                Absence::NotDelivered,
                "事件族清单属 jfr summary / parser-jfr，本 crate 不交付（D-171）".to_string(),
            ),
            notes,
        }
    }

    /// 显式请求解锁商业特性（**只在拿到授权后由上层调用**）。
    ///
    /// 这是本模块唯一会改变目标 JVM 全局状态的方法，因此：
    /// - 只在门控为 `Gated` 时发命令（21 臂上没有该命令，白跑一次会把
    ///   `Unknown diagnostic command` 记成一次失败）；
    /// - 回显必须留证据（`Commercial Features now unlocked.`），并把门控翻成 `Unlocked`。
    pub fn request_commercial_unlock(
        &mut self,
        source: OperationSource,
    ) -> Result<OperationResult, JpaError> {
        if !self.gate.blocks_recording() {
            return Ok(OperationResult {
                operation: RecordingOperation::Configure,
                effect: OperationEffect::Skipped {
                    reason: "门控未在挡（或为 NotPresent）：不发起会改目标状态的操作",
                },
                state: self.machine.state(),
                statement: None,
                outcome: None,
                disclosures: vec![format!(
                    "未发 VM.unlock_commercial_features：当前门控状态 {}",
                    self.gate.description()
                )],
            });
        }
        let statement = "VM.unlock_commercial_features".to_string();
        let (reply, outcome) = self.call(&statement)?;
        let body = reply.body().to_string();
        let effect = match &outcome {
            JcmdOutcome::Executed => {
                if body.contains("Commercial Features now unlocked") {
                    self.gate = CommercialGate::Unlocked;
                    self.arm.gate = CommercialGate::Unlocked;
                    OperationEffect::Applied
                } else {
                    self.push_disclosure(format!(
                        "VM.unlock_commercial_features 回显不含预期确认串，门控状态保持未确认：{body}"
                    ));
                    OperationEffect::Rejected
                }
            }
            other => {
                self.push_disclosure(format!("VM.unlock_commercial_features 结论：{other:?}"));
                OperationEffect::Rejected
            }
        };
        let _ = source;
        Ok(OperationResult {
            operation: RecordingOperation::Configure,
            effect,
            state: self.machine.state(),
            statement: Some(statement),
            outcome: Some(outcome),
            disclosures: vec![format!(
                "已请求解锁商业特性（改目标全局状态，须留审计）：门控 → {}",
                self.gate.description()
            )],
        })
    }
}

/// 用例专用：把 POC-14 C 臂记录的 16 字节 chunk 头十六进制串还原成 [`ChunkHeader`]。
///
/// 为什么只给 `#[cfg(test)]`：产物头的唯一合法来源是真实文件（经
/// [`ChunkTable::from_file`]），从 hex 直接构造头会让「解析」这一步被绕过，
/// 留在 `pub` 面上等于给了后续代码一条不读文件就能编出链路的捷径。
#[cfg(test)]
pub(super) fn chunk_header_from_hex_for_test(hex: &str) -> ChunkHeader {
    let text: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(text.len(), CHUNK_HEADER_BYTES * 2, "chunk 头固定 16 字节");
    let mut bytes = [0u8; CHUNK_HEADER_BYTES];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).expect("hex 串");
    }
    assert_eq!(&bytes[0..4], &CHUNK_MAGIC, "魔数必须是 FLR\\0");
    ChunkHeader {
        offset: 0,
        major: u16::from_be_bytes([bytes[4], bytes[5]]),
        minor: u16::from_be_bytes([bytes[6], bytes[7]]),
        chunk_size: u64::from_be_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]),
    }
}

/// 用例专用的计划构造：模板 + 一组固定上限，**不**经过预算与门禁评估链路。
///
/// 事件速率只给 `FullDiagnostic`（50000 条/秒）与 `LowOverhead`（100 条/秒），
/// 目的是让 [`ImpactConstraint`] 的六项既能命中一条、也能全不命中——只测命中侧
/// 的用例等于没测（PD-25 族纪律）。
#[cfg(test)]
pub(super) fn fake_plan_for_test(
    template: crate::policy_templates::PlatformTemplate,
) -> RecordingPlan {
    use crate::policy_templates::PlatformTemplate;
    let mut plan = RecordingPlan::from_template(
        template,
        jpa_kernel::Duration::from_secs(60).expect("60 秒"),
        jpa_kernel::DataSize::from_mib(64).expect("64 MiB"),
    );
    plan.expected_event_rate_per_sec = match template {
        PlatformTemplate::FullDiagnostic => Some(50_000),
        PlatformTemplate::LowOverhead => Some(100),
        _ => None,
    };
    plan
}

#[cfg(test)]
mod tests;
