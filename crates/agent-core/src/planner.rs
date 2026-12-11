//! 确定性规划器（JPA-01-013 §10.1 规划流程、§11.1 PFM 路由、§14.2 终止条件）。
//!
//! # 三条硬约束决定了本模块的形状
//!
//! 1. **入口是结构化请求，不是自然语言**（O3 / 入口文档 **D-314**）：
//!    [`StructuredRequest`] 的 `task` 与 `intents` 都由调用方显式填写，本模块
//!    **没有任何**把一句话映射成意图的函数——没有 `parse_intent`、没有
//!    `from_user_text`、没有 `classify`。守护用例
//!    `no_natural_language_entry_point_exists`（`tests/entry_surface.rs`）对
//!    `agent-core`/`agent-skill`/`app-cli` 三个 crate 的源码做符号扫描，出现这类
//!    入口即判红。理由不是「LLM 太贵」这么简单：01-013 §8 末句禁止把「分析数据」
//!    自动扩大为「对生产 JVM 执行主动诊断」，而任何文本→意图的推断在失败时都会
//!    静默地替用户改变意图范围。
//! 2. **同一输入必须产出同一计划**（§10.1 是可复核的流程，不是采样器）：能力选择
//!    来自 [`PFM_DOMAINS`] 常量表，候选排序来自 [`TaskPlan::execution_order`]
//!    （Kahn + 步骤 ID 字典序），预算扣减是整数加法。没有哈希序、没有浮点、没有
//!    时间相关的分支——`planner_is_a_pure_function_of_its_input` 重复 16 次比对
//!    整份计划。
//! 3. **数据面只查真出口，缺数据就终止**（§9.2 末句、§14.2 第 3 条）：
//!    [`DataAvailability`] 只有一个实现真出口 [`ReaderAvailability`]（走
//!    `jpa_query::reader::DataReader::metadata`，即 C4 允许的查询面），
//!    [`DataState::Unconfirmed`] **绝不**折算成「数据缺失」——查不动和拿不到是两
//!    回事，把前者当后者会让一次存储故障伪装成一条合法的诊断结论。
//!
//! # 与邻近模块的分工
//!
//! * 上下文完整性由 [`crate::context::check_completeness`] 负责，本模块只调用它，
//!   不重复一份检查表（两处真相会让 §9.2 表格改动时漏改一处）。
//! * 权限/预算的**强制**在 `guard.rs`（Stage 4）；planner 做的是**申报**——把计划
//!   需要什么写进 [`TaskPlan`] 的对应字段，并在明知办不到时如实终止，而不是产出一
//!   份注定被闸门拒掉的计划。

use std::collections::BTreeMap;

use jpa_domain::agent::{
    AgentContext, AutonomyLevel, ContextSlot, IntentCategory, PlanStatus, PlanStep, ResourceBudget,
    TaskPlan,
};
use jpa_kernel::{DatasetId, ErrorKind};

/// PFM 能力域一行（JPA-01-013 §11.1 表格）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PfmDomain {
    /// 能力域编号（`PFM-01` ～ `PFM-12`）
    pub id: &'static str,
    /// 能力域名（§11.1 第二列）
    pub name: &'static str,
    /// 典型任务（§11.1 第三列原文）
    pub typical_tasks: &'static str,
    /// 该域对应的 capability id（与 `ToolDescriptor::capability_id` 同名同源，
    /// Stage 5/6 的 Skill manifest 必须引用这里的字符串）
    pub capability_ids: &'static [&'static str],
    /// 单步预期耗时（秒）：预算评估用的**申报值**，来自既有 CLI 的同类命令量级，
    /// 不是测量结果——所以它只用于「够不够」判定，不出现在结论里
    pub estimated_seconds: u64,
    /// 是否需要在线采集（§10.2 第 6 条）
    pub requires_online_collection: bool,
    /// 风险等级标签（06-003 的 L0~L4 文本口径）
    pub risk_level: &'static str,
    /// 所需权限标签（与 `ToolDescriptor::required_permissions` 同一词表）
    pub required_permissions: &'static [&'static str],
}

/// §11.1 十二行能力域表——能力选择的**唯一**出处。
///
/// `capability_ids` 首元是该域的规范能力，其余是并列候选（同域可替换实现）；
/// 表内顺序就是并列时的 tie-break 顺序，这一点写在
/// [`PlanOutcome::Planned::tied_steps`] 的 `note` 里，不靠实现细节隐式决定。
pub const PFM_DOMAINS: [PfmDomain; 12] = [
    PfmDomain {
        id: "PFM-01",
        name: "JVM 监控",
        typical_tasks: "JVM 状态、运行指标、趋势查询",
        capability_ids: &["monitor.jvm", "jvm.describe"],
        estimated_seconds: 5,
        requires_online_collection: true,
        risk_level: "L1",
        required_permissions: &["jvm.discover"],
    },
    PfmDomain {
        id: "PFM-02",
        name: "CPU 分析",
        typical_tasks: "CPU Profile、热点线程和热点方法",
        capability_ids: &["profile.cpu", "analysis.cpu_profile"],
        estimated_seconds: 120,
        requires_online_collection: true,
        risk_level: "L2",
        required_permissions: &["profile.analyze"],
    },
    PfmDomain {
        id: "PFM-03",
        name: "内存分析",
        typical_tasks: "Heap、对象引用、支配树和泄漏候选",
        capability_ids: &["analysis.heap"],
        estimated_seconds: 300,
        requires_online_collection: false,
        risk_level: "L2",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-04",
        name: "GC 分析",
        typical_tasks: "GC 频率、停顿、吞吐和内存回收",
        capability_ids: &["analysis.gc"],
        estimated_seconds: 60,
        requires_online_collection: false,
        risk_level: "L1",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-05",
        name: "线程分析",
        typical_tasks: "线程状态、线程池和虚拟线程",
        capability_ids: &["analysis.thread"],
        estimated_seconds: 45,
        requires_online_collection: false,
        risk_level: "L1",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-06",
        name: "锁分析",
        typical_tasks: "锁竞争、死锁和等待分析",
        capability_ids: &["analysis.lock"],
        estimated_seconds: 45,
        requires_online_collection: false,
        risk_level: "L1",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-07",
        name: "方法分析",
        typical_tasks: "方法热点、耗时和调用关系",
        capability_ids: &["analysis.method"],
        estimated_seconds: 90,
        requires_online_collection: false,
        risk_level: "L1",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-08",
        name: "调用链分析",
        typical_tasks: "Trace、Span 和跨服务延迟",
        capability_ids: &["analysis.trace"],
        estimated_seconds: 90,
        requires_online_collection: false,
        risk_level: "L1",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-09",
        name: "JVM 内部分析",
        typical_tasks: "JIT、Safepoint、类加载和 VM Operation",
        capability_ids: &["analysis.jvm_internal"],
        estimated_seconds: 90,
        requires_online_collection: true,
        risk_level: "L2",
        required_permissions: &["jvm.read"],
    },
    PfmDomain {
        id: "PFM-10",
        name: "运行时诊断",
        typical_tasks: "在线诊断、快照和主动采集",
        capability_ids: &["diagnose.online"],
        estimated_seconds: 60,
        requires_online_collection: true,
        // §16.1：主动对目标 JVM 下发动作属于 A3/A4 区间，必须审批。
        risk_level: "L3",
        required_permissions: &["diagnostic.execute", "jvm.read"],
    },
    PfmDomain {
        id: "PFM-11",
        name: "性能根因分析",
        typical_tasks: "跨域假设、证据和根因候选",
        capability_ids: &["diagnose.root_cause"],
        estimated_seconds: 120,
        requires_online_collection: false,
        risk_level: "L2",
        required_permissions: &["dataset.read"],
    },
    PfmDomain {
        id: "PFM-12",
        name: "性能测试",
        typical_tasks: "Benchmark、负载、回归和基线比较",
        capability_ids: &["test.benchmark", "analysis.regression"],
        estimated_seconds: 300,
        requires_online_collection: true,
        risk_level: "L3",
        required_permissions: &["dataset.read", "metrics.read"],
    },
];

/// §9.2 六任务 → PFM 能力域的编排表（多域即跨域关联，§15.1）。
pub const TASK_DOMAINS: [(&str, &[&str]); 6] = [
    ("jvm-current-state", &["PFM-01"]),
    ("jfr-offline-analysis", &["PFM-02", "PFM-07"]),
    ("cpu-profile", &["PFM-02"]),
    ("gc-analysis", &["PFM-04"]),
    ("heap-dump-analysis", &["PFM-03"]),
    ("performance-regression", &["PFM-12", "PFM-11"]),
];

/// 按编号取能力域。
#[must_use]
pub fn pfm_by_id(id: &str) -> Option<&'static PfmDomain> {
    /// 常量提升：让表体拥有 `'static` 生命周期，返回值因此可以是引用而非副本。
    const DOMAINS: &[PfmDomain; 12] = &PFM_DOMAINS;
    DOMAINS.iter().find(|domain| domain.id == id)
}

/// 按任务取能力域序列（表内顺序即执行顺序）。
#[must_use]
pub fn pfm_for_task(task: &str) -> Option<&'static [&'static str]> {
    TASK_DOMAINS
        .into_iter()
        .find(|(name, _)| *name == task)
        .map(|(_, domains)| domains)
}

/// 一次数据的可得性（§14.2 第 3 条的输入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataState {
    /// 可读且有内容
    Ready {
        /// 已落库记录数
        record_count: u64,
        /// 归一化层占用字节
        size_bytes: u64,
    },
    /// 数据集存在但当前不可读数（CORRUPTED / 未 READY 等）
    Blocked {
        /// 不可读原因（透传 `DatasetReadMetadata::blocked_reason`）
        reason: String,
    },
    /// 标识解析不出数据集：引用本身无效
    Missing {
        /// 判定依据
        reason: String,
    },
    /// 查询失败但原因与数据存在性无关（存储故障等）
    Unconfirmed {
        /// 失败摘要
        reason: String,
    },
}

impl DataState {
    /// 是否可以作为分析输入直接使用。
    #[must_use]
    pub const fn is_usable(&self) -> bool {
        matches!(self, DataState::Ready { .. })
    }

    /// 是否构成 §14.2 第 3 条「关键数据无法获得」。
    ///
    /// `Unconfirmed` 判否：查不动不等于拿不到，前者需要的是重试与披露，后者才允许
    /// 终止诊断。把两者混同等于用一次 IO 故障伪造一条诊断结论。
    #[must_use]
    pub const fn blocks_analysis(&self) -> bool {
        matches!(self, DataState::Blocked { .. } | DataState::Missing { .. })
    }
}

/// 数据可用性探针（§10.2 第 3 条「必须使用的数据」的真出口）。
pub trait DataAvailability {
    /// 查一个数据集引用（UUID 文本）的当前状态。
    fn state_of(&self, dataset_ref: &str) -> DataState;
}

/// 走 `jpa-query` 读取面的真实现（C4/D-308 允许的 Agent 数据面）。
#[derive(Debug)]
pub struct ReaderAvailability<'a> {
    reader: &'a dyn jpa_query::reader::DataReader,
}

impl<'a> ReaderAvailability<'a> {
    /// 以既有查询读取面构造。
    #[must_use]
    pub const fn new(reader: &'a dyn jpa_query::reader::DataReader) -> Self {
        Self { reader }
    }
}

impl DataAvailability for ReaderAvailability<'_> {
    fn state_of(&self, dataset_ref: &str) -> DataState {
        let Ok(dataset_id) = DatasetId::parse(dataset_ref) else {
            return DataState::Missing {
                reason: format!("引用 {dataset_ref} 不是合法的 RFC 4122 数据集标识"),
            };
        };
        match self.reader.metadata(dataset_id) {
            Ok(metadata) if metadata.queryable => DataState::Ready {
                record_count: metadata.record_count,
                size_bytes: metadata.size_bytes,
            },
            Ok(metadata) => DataState::Blocked {
                reason: metadata
                    .blocked_reason
                    .unwrap_or_else(|| format!("数据集状态 {}", metadata.state)),
            },
            // 只有「输入非法」这一类才代表引用指向的数据不存在；其余（存储故障、
            // 内部错误）一律 `Unconfirmed`，交由披露而不是终止。
            Err(error) if matches!(error.kind(), ErrorKind::InvalidInput) => DataState::Missing {
                reason: error.summary().to_string(),
            },
            Err(error) => DataState::Unconfirmed {
                reason: format!("{:?}：{}", error.kind(), error.summary()),
            },
        }
    }
}

/// 显式给定的可用性表（离线演示与测试用，不是 mock——它把「答案」写成数据）。
#[derive(Debug, Clone, Default)]
pub struct StaticAvailability {
    states: BTreeMap<String, DataState>,
    default: Option<DataState>,
}

impl StaticAvailability {
    /// 空表：所有引用都按 [`DataState::Unconfirmed`] 回答（宁可不判缺失）。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一个引用的状态。
    #[must_use]
    pub fn with(mut self, dataset_ref: impl Into<String>, state: DataState) -> Self {
        self.states.insert(dataset_ref.into(), state);
        self
    }

    /// 未登记引用的兜底回答。
    #[must_use]
    pub fn falling_back_to(mut self, state: DataState) -> Self {
        self.default = Some(state);
        self
    }
}

impl DataAvailability for StaticAvailability {
    fn state_of(&self, dataset_ref: &str) -> DataState {
        self.states.get(dataset_ref).cloned().unwrap_or_else(|| {
            self.default.clone().unwrap_or(DataState::Unconfirmed {
                reason: format!("{dataset_ref} 未在可用性表内"),
            })
        })
    }
}

/// §14.2 七条终止条件（顺序即规范给出的表格顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TerminationReason {
    /// 已形成满足证据要求的结论
    ConclusionReached,
    /// 所有可用分析路径已执行
    AllPathsExecuted,
    /// 关键数据无法获得
    CriticalDataUnavailable,
    /// 资源预算已经耗尽
    BudgetExhausted,
    /// 用户取消任务
    UserCancelled,
    /// 权限不足且无法获得授权
    PermissionUnobtainable,
    /// 继续分析的预期价值低于成本
    ValueBelowCost,
}

impl TerminationReason {
    /// 全部七条（§14.2 七行）。
    pub const ALL: [TerminationReason; 7] = [
        TerminationReason::ConclusionReached,
        TerminationReason::AllPathsExecuted,
        TerminationReason::CriticalDataUnavailable,
        TerminationReason::BudgetExhausted,
        TerminationReason::UserCancelled,
        TerminationReason::PermissionUnobtainable,
        TerminationReason::ValueBelowCost,
    ];

    /// 规范原文口径。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            TerminationReason::ConclusionReached => "已形成满足证据要求的结论",
            TerminationReason::AllPathsExecuted => "所有可用分析路径已执行",
            TerminationReason::CriticalDataUnavailable => "关键数据无法获得",
            TerminationReason::BudgetExhausted => "资源预算已经耗尽",
            TerminationReason::UserCancelled => "用户取消任务",
            TerminationReason::PermissionUnobtainable => "权限不足且无法获得授权",
            TerminationReason::ValueBelowCost => "继续分析的预期价值低于成本",
        }
    }

    /// 稳定标签（落库与 NDJSON 事件用，不掺中文以便三入口对账）。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            TerminationReason::ConclusionReached => "CONCLUSION_REACHED",
            TerminationReason::AllPathsExecuted => "ALL_PATHS_EXECUTED",
            TerminationReason::CriticalDataUnavailable => "CRITICAL_DATA_UNAVAILABLE",
            TerminationReason::BudgetExhausted => "BUDGET_EXHAUSTED",
            TerminationReason::UserCancelled => "USER_CANCELLED",
            TerminationReason::PermissionUnobtainable => "PERMISSION_UNOBTAINABLE",
            TerminationReason::ValueBelowCost => "VALUE_BELOW_COST",
        }
    }

    /// 终止后是否仍应交付已有证据（§14.2 末句：终止不代表一定能找到根因）。
    #[must_use]
    pub const fn must_disclose_open_questions(self) -> bool {
        !matches!(self, TerminationReason::ConclusionReached)
    }
}

/// 七条判据的输入（诊断闭环 §14.1 的实时状态）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoopState {
    /// 条件 1：结论是否已满足证据要求
    pub conclusion_supported: bool,
    /// 条件 2：尚可执行的分析路径条数（0 = 全执行完）
    pub paths_remaining: usize,
    /// 条件 3：关键数据无法获得
    pub critical_data_unavailable: bool,
    /// 条件 4：预算已耗尽
    pub budget_exhausted: bool,
    /// 条件 5：用户取消
    pub user_cancelled: bool,
    /// 条件 6：权限不足且无法获得授权
    pub permission_unobtainable: bool,
    /// 条件 7：继续分析的预期价值低于成本
    pub value_below_cost: bool,
}

impl LoopState {
    /// 按 §14.2 表格顺序取**第一条**成立的终止理由。
    ///
    /// 顺序短路是刻意的：一次运行里常同时成立多条（预算耗尽 + 数据缺失），
    /// 若取「最后一条」或依赖字段声明序，报告措辞会随实现细节漂移。
    #[must_use]
    pub fn termination(&self) -> Option<TerminationReason> {
        if self.conclusion_supported {
            return Some(TerminationReason::ConclusionReached);
        }
        if self.paths_remaining == 0 {
            return Some(TerminationReason::AllPathsExecuted);
        }
        if self.critical_data_unavailable {
            return Some(TerminationReason::CriticalDataUnavailable);
        }
        if self.budget_exhausted {
            return Some(TerminationReason::BudgetExhausted);
        }
        if self.user_cancelled {
            return Some(TerminationReason::UserCancelled);
        }
        if self.permission_unobtainable {
            return Some(TerminationReason::PermissionUnobtainable);
        }
        if self.value_below_cost {
            return Some(TerminationReason::ValueBelowCost);
        }
        None
    }
}

/// 结构化请求（O3 的唯一入口形态）。
///
/// 字段全部由调用方显式填写：`task` 必须是 §9.2 检查表里的任务标识，
/// `intents` 必须是 §8 八类的子集。**本类型不提供 `From<&str>`、不提供
/// `parse`、不提供 `Default`**——存在一个「什么都不填也能成立」的请求，就等于
/// 允许规划器替用户补意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredRequest {
    /// 请求标识（幂等键）
    pub request_id: String,
    /// 会话标识
    pub session_id: String,
    /// 用户给定的目标原文（仅用于计划 `Objective` 字段，不参与任何推断）
    pub objective: String,
    /// 分析范围（§10.3 Scope）
    pub scope: String,
    /// §9.2 检查表内的任务标识
    pub task: String,
    /// §8 意图类别（可多个，§8 末句「一个请求可以包含多个意图」）
    pub intents: Vec<IntentCategory>,
    /// 请求引用的数据集标识（UUID 文本，来自 asset 投影）
    pub dataset_refs: Vec<String>,
    /// 申请到的自主等级上限（§16.1，由平台授予，Agent 不能自填高值生效）
    pub granted_autonomy: AutonomyLevel,
    /// 是否允许在线采集（§8 末句：不得自动扩大为对生产 JVM 主动诊断）
    pub online_collection_allowed: bool,
    /// 已持有的权限标签
    pub granted_permissions: Vec<String>,
    /// 权限是否可以走审批获得（否 ⇒ 直接命中 §14.2 第 6 条）
    pub permission_requestable: bool,
    /// 本次请求申报的预算（会被平台上限夹住）
    pub budget: ResourceBudget,
}

impl StructuredRequest {
    /// 已持有某权限？
    #[must_use]
    pub fn holds(&self, permission: &str) -> bool {
        self.granted_permissions
            .iter()
            .any(|held| held == permission)
    }
}

/// 一处并列候选（同一步可替换的能力实现）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiedStep {
    /// 步骤 ID
    pub step_id: String,
    /// 并列的能力 ID（表内顺序即优先级）
    pub candidates: Vec<String>,
    /// 并列说明（会进报告，让用户知道这不是随机选择）
    pub note: String,
}

/// 一步的预算扣减账目（预算耗尽判定必须可复核）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetLine {
    /// 步骤 ID
    pub step_id: String,
    /// 该步申报耗时（秒）
    pub estimated_seconds: u64,
    /// 扣减后剩余（秒）
    pub remaining_seconds: u64,
}

/// 规划结果（§10.1 的四个出口 + §14.2 的终止出口）。
///
/// 尺寸说明：`Planned` 内联整个 `TaskPlan` 聚合，明显大于其余变体。这里装箱它而
/// 非放宽门禁——计划一旦生成就被 `SessionLedger::attach_plan` 整体接管并反复
/// 改版（§10.3 的 `revision`/`supersedes`），移出栈热点的成本只有构造那一次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanOutcome {
    /// 计划成立（高风险步骤存在时仍需审批——由 `SessionLedger::attach_plan`
    /// 把它停在 `APPROVAL_PENDING`，本模块不自行放行）
    Planned {
        /// 生成的计划
        plan: Box<TaskPlan>,
        /// 逐步预算账目
        budget_lines: Vec<BudgetLine>,
        /// 并列候选（无并列时为空）
        tied_steps: Vec<TiedStep>,
        /// 规划期已确认的数据面依据（含「状态未确认」的如实披露）
        evidence: Vec<String>,
    },
    /// 上下文不全（§9.2 两条出口，问题与限制并列给出，不自行补数据）
    Incomplete {
        /// 被检查的任务
        task: String,
        /// 出口一：需要向用户询问的内容
        questions: Vec<String>,
        /// 出口二：不询问时须披露的限制
        limitations: Vec<String>,
    },
    /// 规划阶段即命中 §14.2 终止条件（不产出计划，如实终止并列出未解决问题）
    Terminated {
        /// 命中的终止理由
        reason: TerminationReason,
        /// 已经拿到的依据（§14.2 末句：终止也要输出当前证据）
        evidence: Vec<String>,
        /// 未解决问题
        open_questions: Vec<String>,
    },
}

/// 规划器（无状态：所有输入来自参数，所有输出进返回值）。
#[derive(Debug, Clone, Default)]
pub struct Planner {
    ceiling: ResourceBudget,
}

impl Planner {
    /// 以平台强制预算上限构造（来自 `crate::context::platform_budget`）。
    #[must_use]
    pub fn new(ceiling: ResourceBudget) -> Self {
        Self { ceiling }
    }

    /// 平台上限。
    #[must_use]
    pub const fn ceiling(&self) -> &ResourceBudget {
        &self.ceiling
    }

    /// 结构化请求 → 计划（§10.1 全流程）。
    ///
    /// `availability` 是数据可得性的唯一真出口：本模块不缓存它的答复，也不在缺
    /// 答复时自行判定「数据存在」。
    pub fn plan(
        &self,
        request: &StructuredRequest,
        context: &AgentContext,
        availability: &dyn DataAvailability,
    ) -> PlanOutcome {
        // 第 1 步：上下文检查（§10.1「上下文完整?」）。
        let verdict = crate::context::check_completeness(context, &request.task);
        if !verdict.is_actionable() {
            return PlanOutcome::Incomplete {
                task: request.task.clone(),
                questions: verdict.questions(),
                limitations: verdict.limitations(),
            };
        }

        // 第 2 步：申报预算不得越权（§6.2「Agent 不得自行提高资源预算上限」）。
        let exceeded = request.budget.exceeded_dimensions(&self.ceiling);
        if !exceeded.is_empty() {
            return PlanOutcome::Terminated {
                reason: TerminationReason::BudgetExhausted,
                evidence: vec![format!(
                    "平台上限 timeout_seconds={} memory_bytes={:?} output_bytes={:?}",
                    self.ceiling.timeout_seconds,
                    self.ceiling.max_memory_bytes,
                    self.ceiling.max_output_bytes
                )],
                open_questions: exceeded
                    .into_iter()
                    .map(|dimension| format!("申报预算的 {dimension} 维度高于平台强制上限"))
                    .collect(),
            };
        }

        // 第 3 步：能力路由（§10.1「选择分析能力」）。
        let Some(domain_ids) = pfm_for_task(&request.task) else {
            return PlanOutcome::Incomplete {
                task: request.task.clone(),
                questions: vec![format!(
                    "任务 {} 不在 §11.1 的 PFM 编排表内，请确认要分析什么",
                    request.task
                )],
                limitations: vec!["本模块不为未知任务编造能力序列".to_string()],
            };
        };

        // 第 4 步：逐域做数据/权限/在线采集三重检查（§10.2 第 3/6/8 条）。
        let mut steps: Vec<PlanStep> = Vec::new();
        let mut budget_lines = Vec::new();
        let mut tied_steps = Vec::new();
        let mut required_capabilities = Vec::new();
        let mut required_data = Vec::new();
        let mut permission_requirements: Vec<String> = Vec::new();
        let mut acceptance_criteria: Vec<String> = Vec::new();
        let mut evidence: Vec<String> = Vec::new();
        let mut remaining = request.budget.timeout_seconds;

        for domain_id in domain_ids.iter().copied() {
            let Some(domain) = pfm_by_id(domain_id) else {
                continue;
            };
            let step_id = format!("{}-{}", domain.id, domain.name);

            // 4a 数据可用性：离线域必须有可读数据集（§14.2 第 3 条）。
            if !domain.requires_online_collection {
                for reference in &request.dataset_refs {
                    match availability.state_of(reference) {
                        DataState::Ready { record_count, .. } => evidence.push(format!(
                            "{}: 数据集 {reference} 可读数（{record_count} 条）",
                            domain.id
                        )),
                        DataState::Blocked { reason } | DataState::Missing { reason } => {
                            return PlanOutcome::Terminated {
                                reason: TerminationReason::CriticalDataUnavailable,
                                evidence,
                                open_questions: vec![
                                    format!("{} 依赖数据集 {reference}：{reason}", domain.id),
                                    "缺数据时本模块不构造占位数据（§9.2）".to_string(),
                                ],
                            };
                        }
                        DataState::Unconfirmed { reason } => {
                            evidence.push(format!(
                                "{}: 数据集 {reference} 状态未确认（{reason}）",
                                domain.id
                            ));
                        }
                    }
                }
            }

            // 4b 在线采集扩大禁止（§8 末句）。
            if domain.requires_online_collection && !request.online_collection_allowed {
                return PlanOutcome::Terminated {
                    reason: TerminationReason::PermissionUnobtainable,
                    evidence,
                    open_questions: vec![format!(
                        "{} 需要在线采集，但请求未授权对目标执行主动采集；本模块不扩大意图范围",
                        domain.id
                    )],
                };
            }

            // 4c 权限（§14.2 第 6 条：不足且无法获得授权才终止）。
            let mut needs_approval = domain.risk_level_is_high();
            for permission in domain.required_permissions {
                if !request.holds(permission) {
                    if !request.permission_requestable {
                        return PlanOutcome::Terminated {
                            reason: TerminationReason::PermissionUnobtainable,
                            evidence,
                            open_questions: vec![format!(
                                "{} 需要权限 {permission}，且该权限不可申请",
                                domain.id
                            )],
                        };
                    }
                    needs_approval = true;
                    permission_requirements.push((*permission).to_string());
                }
            }

            // 4d 预算扣减（§14.2 第 4/7 条）。
            if domain.estimated_seconds > remaining {
                return PlanOutcome::Terminated {
                    reason: TerminationReason::BudgetExhausted,
                    evidence,
                    open_questions: vec![format!(
                        "{} 预期 {}s，剩余预算 {remaining}s",
                        domain.id, domain.estimated_seconds
                    )],
                };
            }
            if !self.value_gate(domain.estimated_seconds, remaining, domain_ids.len()) {
                return PlanOutcome::Terminated {
                    reason: TerminationReason::ValueBelowCost,
                    evidence,
                    open_questions: vec![format!(
                        "{} 预期 {}s 将耗尽剩余预算 {remaining}s，无余量完成 §14.1 的汇总与验证出口",
                        domain.id, domain.estimated_seconds
                    )],
                };
            }
            remaining -= domain.estimated_seconds;
            budget_lines.push(BudgetLine {
                step_id: step_id.clone(),
                estimated_seconds: domain.estimated_seconds,
                remaining_seconds: remaining,
            });

            // 4e 能力选择与并列候选（§10.1「选择分析能力」）。
            let primary = domain.capability_ids[0];
            required_capabilities.push(primary.to_string());
            if domain.capability_ids.len() > 1 {
                tied_steps.push(TiedStep {
                    step_id: step_id.clone(),
                    candidates: domain
                        .capability_ids
                        .iter()
                        .map(|capability| (*capability).to_string())
                        .collect(),
                    note: format!(
                        "{} 的候选实现按 §11.1 表内声明序取 {primary}，其余为并列可替换项",
                        domain.id
                    ),
                });
            }
            steps.push(PlanStep {
                id: step_id,
                objective: format!("{}：{}", domain.name, domain.typical_tasks),
                capability_id: Some(primary.to_string()),
                depends_on: steps
                    .last()
                    .map(|last: &PlanStep| last.id.clone())
                    .into_iter()
                    .collect(),
                requires_online_collection: domain.requires_online_collection,
                autonomy_required: if needs_approval {
                    AutonomyLevel::A3
                } else if domain.requires_online_collection {
                    AutonomyLevel::A2
                } else {
                    AutonomyLevel::A1
                },
                risk_level: domain.risk_level.to_string(),
                needs_approval,
            });
            for reference in &request.dataset_refs {
                let fact_label = format!("{}:{}", ContextSlot::Asset.label(), reference);
                if !required_data.contains(&fact_label) {
                    required_data.push(fact_label);
                }
            }
            acceptance_criteria.push(format!("{} 给出可复核的观测与结论", domain.id));
        }

        // 第 5 步：汇总步骤（§10.1「汇总证据 → 验证假设 → 生成结论」）。
        let summarize_dep = steps.last().map(|last| last.id.clone());
        steps.push(PlanStep {
            id: "summarize".to_string(),
            objective: "汇总证据并给出结论与未解决问题".to_string(),
            capability_id: None,
            depends_on: summarize_dep.into_iter().collect(),
            requires_online_collection: false,
            autonomy_required: AutonomyLevel::A0,
            risk_level: "L0".to_string(),
            needs_approval: false,
        });
        acceptance_criteria
            .push("输出结论或如实说明不确定性与未解决问题（§14.2 末句）".to_string());

        let mut required_capabilities_dedup: Vec<String> = Vec::new();
        for capability in required_capabilities {
            if !required_capabilities_dedup.contains(&capability) {
                required_capabilities_dedup.push(capability);
            }
        }
        let permission_requirements_dedup = {
            let mut sorted = permission_requirements.clone();
            sorted.sort();
            sorted.dedup();
            sorted
        };

        let plan = TaskPlan {
            id: format!("plan-{}-{}", request.session_id, request.task),
            objective: request.objective.clone(),
            scope: request.scope.clone(),
            context: context.clone(),
            steps,
            required_capabilities: required_capabilities_dedup,
            required_data,
            permission_requirements: permission_requirements_dedup,
            resource_budget: request.budget.clone(),
            risk_level: max_risk_level(
                &domain_ids
                    .iter()
                    .filter_map(|id| pfm_by_id(id))
                    .collect::<Vec<_>>(),
            ),
            acceptance_criteria,
            status: PlanStatus::Planning,
            revision: 0,
            supersedes: None,
            change_reason: None,
        };
        PlanOutcome::Planned {
            plan: Box::new(plan),
            budget_lines,
            tied_steps,
            evidence,
        }
    }

    /// §14.2 第 7 条的成本闸门：单步若把剩余预算吃干，就再无余量走
    /// §14.1 的「汇总证据 → 验证假设 → 生成结论」出口，此时继续分析的价值
    /// 低于成本。判据是整数比较（`>=` 剩余），不用比例阈值——阈值需要一个
    /// 规范里没有的数字，而「不留汇总余量」是 §14.1 明文要求的。
    #[must_use]
    pub fn value_gate(&self, step_seconds: u64, remaining_seconds: u64, domains: usize) -> bool {
        // 只有一个域时允许用满预算（该步就是全部路径，无「继续分析」可言）。
        domains <= 1 || step_seconds < remaining_seconds
    }
}

/// 风险等级取最大（L0~L4 文本，比较末位数字）。
fn max_risk_level(domains: &[&PfmDomain]) -> String {
    domains
        .iter()
        .map(|domain| domain.risk_level)
        .max_by_key(|level| {
            level
                .chars()
                .last()
                .unwrap_or('0')
                .to_digit(10)
                .unwrap_or(0)
        })
        .unwrap_or("L0")
        .to_string()
}

/// 一个域是否需要审批（L3 及以上，或需在线采集）。
impl PfmDomain {
    /// L3/L4：会改变目标状态或对生产 JVM 下发动作（§16.1 的审批区间）。
    #[must_use]
    pub fn risk_level_is_high(self) -> bool {
        // L3/L4：会改变目标状态或对生产 JVM 下发动作。
        matches!(self.risk_level, "L3" | "L4")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::agent::{ContextFact, ContextTrust, REQUIRED_CONTEXT};
    use jpa_kernel::JpaError;
    use jpa_query::reader::{
        DataReader, DatasetReadMetadata, FoundRecord, LookupRequest, RecordStream, ScanRequest,
    };

    fn fact(slot: ContextSlot, key: &str, value: &str) -> ContextFact {
        ContextFact {
            slot,
            key: key.to_string(),
            value: value.to_string(),
            trust: ContextTrust::PlatformQueried,
            origin: None,
        }
    }

    /// 按 §9.2 检查表把某任务的必需上下文一次性填满（值都是占位串，
    /// 因为完整性检查只看键在不在，不看值——这也是 §9.2 表格的口径）。
    fn context_for(task: &str) -> AgentContext {
        let mut ctx = AgentContext::new();
        let (_, required) = REQUIRED_CONTEXT
            .into_iter()
            .find(|(name, _)| *name == task)
            .expect("§9.2 检查表内的任务");
        for (slot_label, key) in required {
            let slot = ContextSlot::from_label(slot_label).expect("§9.1 六类投影");
            ctx.insert(fact(slot, key, "v"));
        }
        ctx
    }

    fn request(task: &str) -> StructuredRequest {
        StructuredRequest {
            request_id: "req-1".to_string(),
            session_id: "sess-1".to_string(),
            objective: "定位接口响应变慢".to_string(),
            scope: "本会话目标 JVM".to_string(),
            task: task.to_string(),
            intents: vec![IntentCategory::Diagnose],
            dataset_refs: vec![],
            granted_autonomy: AutonomyLevel::A2,
            online_collection_allowed: true,
            granted_permissions: vec![
                "jvm.discover".to_string(),
                "profile.analyze".to_string(),
                "dataset.read".to_string(),
            ],
            permission_requestable: true,
            budget: ResourceBudget {
                timeout_seconds: 600,
                max_memory_bytes: Some(512 * 1_048_576),
                max_output_bytes: Some(1_048_576),
            },
        }
    }

    fn planner() -> Planner {
        Planner::new(ResourceBudget {
            timeout_seconds: 3_600,
            // 平台上限：2 GiB 内存 / 8 MiB 输出（请求侧的 512 MiB / 1 MiB 在其下）。
            max_memory_bytes: Some(2 * 1_073_741_824),
            max_output_bytes: Some(8 * 1_048_576),
        })
    }

    /// 空可用性表：一切引用都答「未确认」，用于隔离数据面变量。
    fn probe() -> StaticAvailability {
        StaticAvailability::new()
    }

    fn valid_uuid() -> String {
        DatasetId::nil().to_string()
    }

    #[test]
    fn pfm_table_has_twelve_rows_and_routes_the_six_tasks() {
        assert_eq!(PFM_DOMAINS.len(), 12);
        for index in 1..=12 {
            let id = format!("PFM-{index:02}");
            let domain = pfm_by_id(&id).unwrap_or_else(|| panic!("{id} 必须可查"));
            assert!(!domain.capability_ids.is_empty(), "{id} 至少一个能力");
            assert!(domain.estimated_seconds > 0, "{id} 的申报耗时不得为零");
            assert!(
                domain.risk_level.starts_with('L'),
                "{id} 用 06-003 的 L 标签"
            );
        }
        for (task, domains) in TASK_DOMAINS {
            let routed = pfm_for_task(task).expect("任务必须在编排表内");
            assert_eq!(routed.len(), domains.len());
            for domain in routed {
                assert!(pfm_by_id(domain).is_some(), "{task} 路由到未知域 {domain}");
            }
        }
        assert!(pfm_for_task("guess-my-intent").is_none());
    }

    #[test]
    fn incomplete_context_short_circuits_before_any_plan_is_built() {
        let outcome = planner().plan(&request("gc-analysis"), &AgentContext::new(), &probe());
        let PlanOutcome::Incomplete {
            questions,
            limitations,
            ..
        } = outcome
        else {
            panic!("空上下文必须走 §9.2 两条出口，实际 {outcome:?}");
        };
        assert_eq!(questions.len(), 1);
        assert_eq!(limitations.len(), 1);
    }

    #[test]
    fn unknown_task_never_fabricates_a_capability_sequence() {
        let outcome = planner().plan(&request("unknown-task"), &AgentContext::new(), &probe());
        assert!(matches!(outcome, PlanOutcome::Incomplete { .. }));
    }

    #[test]
    fn declared_budget_above_ceiling_terminates_as_budget_exhausted() {
        let mut req = request("gc-analysis");
        req.budget.timeout_seconds = 10_000;
        let outcome = planner().plan(&req, &context_for("gc-analysis"), &probe());
        let PlanOutcome::Terminated {
            reason,
            open_questions,
            ..
        } = outcome
        else {
            panic!("越权预算必须终止，实际 {outcome:?}");
        };
        assert_eq!(reason, TerminationReason::BudgetExhausted);
        assert!(open_questions
            .iter()
            .any(|item| item.contains("timeout_seconds")));
    }

    /// §14.2 第 3 条：离线域依赖的数据不可读 ⇒ 终止，且检查确实打到了探针。
    #[test]
    fn blocked_data_terminates_as_data_unavailable() {
        let mut req = request("gc-analysis");
        req.dataset_refs = vec![valid_uuid()];
        let availability = StaticAvailability::new().with(
            valid_uuid(),
            DataState::Blocked {
                reason: "CORRUPTED".to_string(),
            },
        );
        let outcome = planner().plan(&req, &context_for("gc-analysis"), &availability);
        let PlanOutcome::Terminated {
            reason,
            open_questions,
            evidence,
        } = outcome
        else {
            panic!("离线域缺数据必须终止，实际 {outcome:?}");
        };
        assert_eq!(reason, TerminationReason::CriticalDataUnavailable);
        assert!(open_questions.iter().any(|item| item.contains("CORRUPTED")));
        assert!(
            open_questions
                .iter()
                .any(|item| item.contains("不构造占位数据")),
            "{open_questions:?}"
        );
        assert!(evidence.is_empty(), "缺数据时不得编造证据面");
    }

    /// `Unconfirmed` 只披露、不终止（查不动 ≠ 拿不到）。
    #[test]
    fn unconfirmed_data_is_disclosed_not_terminated() {
        let mut req = request("gc-analysis");
        req.dataset_refs = vec![valid_uuid()];
        let outcome = planner().plan(&req, &context_for("gc-analysis"), &probe());
        match &outcome {
            PlanOutcome::Planned { evidence, .. } => {
                assert!(
                    evidence.iter().any(|item| item.contains("未确认")),
                    "未确认要写进证据面：{evidence:?}"
                );
            }
            other => panic!("未确认不得终止诊断，实际 {other:?}"),
        }
    }

    #[test]
    fn unobtainable_permission_terminates_but_requestable_one_only_needs_approval() {
        let mut req = request("heap-dump-analysis");
        req.dataset_refs = vec![valid_uuid()];
        let availability = StaticAvailability::new().with(
            valid_uuid(),
            DataState::Ready {
                record_count: 10,
                size_bytes: 100,
            },
        );
        req.granted_permissions.clear();
        req.permission_requestable = false;
        let outcome = planner().plan(&req, &context_for("heap-dump-analysis"), &availability);
        let PlanOutcome::Terminated {
            reason, evidence, ..
        } = outcome
        else {
            panic!("实际 {outcome:?}");
        };
        assert_eq!(reason, TerminationReason::PermissionUnobtainable);
        assert!(
            evidence.iter().any(|item| item.contains("可读数")),
            "终止也要交出已确认的证据（§14.2 末句）：{evidence:?}"
        );

        req.permission_requestable = true;
        let outcome = planner().plan(&req, &context_for("heap-dump-analysis"), &availability);
        let PlanOutcome::Planned { plan, .. } = outcome else {
            panic!("可申请权限应产计划并走审批，实际 {outcome:?}");
        };
        assert!(plan.requires_approval(), "缺权限但可申请 ⇒ needs_approval");
        assert!(!plan.permission_requirements.is_empty());
    }

    /// §8 末句：未授权在线采集时不得把离线分析扩大成主动诊断。
    #[test]
    fn online_collection_is_never_added_without_being_allowed() {
        let mut req = request("jvm-current-state");
        req.online_collection_allowed = false;
        let outcome = planner().plan(&req, &context_for("jvm-current-state"), &probe());
        let PlanOutcome::Terminated {
            reason,
            open_questions,
            ..
        } = outcome
        else {
            panic!("实际 {outcome:?}");
        };
        assert_eq!(reason, TerminationReason::PermissionUnobtainable);
        assert!(open_questions
            .iter()
            .any(|item| item.contains("不扩大意图范围")));
        assert!(!context_for("jvm-current-state").is_empty());
    }

    #[test]
    fn multi_domain_task_reports_tied_candidates_instead_of_silently_picking() {
        let outcome = planner().plan(
            &request("jfr-offline-analysis"),
            &context_for("jfr-offline-analysis"),
            &probe(),
        );
        let PlanOutcome::Planned {
            plan,
            tied_steps,
            budget_lines,
            ..
        } = outcome
        else {
            panic!("实际 {outcome:?}");
        };
        assert!(!tied_steps.is_empty(), "PFM-02 有两个候选实现");
        assert!(tied_steps[0].candidates.len() >= 2);
        assert!(tied_steps[0].note.contains("表内声明序"));
        assert_eq!(plan.steps.len(), 3, "两个域 + 汇总步");
        assert_eq!(budget_lines.len(), 2);
        assert_eq!(
            plan.execution_order().expect("必须排出全序").len(),
            plan.steps.len()
        );
    }

    #[test]
    fn planner_is_a_pure_function_of_its_input() {
        let base = planner().plan(
            &request("performance-regression"),
            &context_for("performance-regression"),
            &probe(),
        );
        for _ in 0..16 {
            let again = planner().plan(
                &request("performance-regression"),
                &context_for("performance-regression"),
                &probe(),
            );
            assert_eq!(base, again, "同输入必须同输出");
        }
    }

    #[test]
    fn seven_termination_conditions_short_circuit_in_spec_order() {
        assert_eq!(TerminationReason::ALL.len(), 7);
        let all = LoopState {
            conclusion_supported: true,
            paths_remaining: 0,
            critical_data_unavailable: true,
            budget_exhausted: true,
            user_cancelled: true,
            permission_unobtainable: true,
            value_below_cost: true,
        };
        assert_eq!(
            all.termination(),
            Some(TerminationReason::ConclusionReached),
            "全成立时取表格第一条"
        );
        let cases = [
            (
                LoopState {
                    paths_remaining: 0,
                    ..Default::default()
                },
                TerminationReason::AllPathsExecuted,
            ),
            (
                LoopState {
                    critical_data_unavailable: true,
                    paths_remaining: 1,
                    ..Default::default()
                },
                TerminationReason::CriticalDataUnavailable,
            ),
            (
                LoopState {
                    budget_exhausted: true,
                    paths_remaining: 1,
                    ..Default::default()
                },
                TerminationReason::BudgetExhausted,
            ),
            (
                LoopState {
                    user_cancelled: true,
                    paths_remaining: 1,
                    ..Default::default()
                },
                TerminationReason::UserCancelled,
            ),
            (
                LoopState {
                    permission_unobtainable: true,
                    paths_remaining: 1,
                    ..Default::default()
                },
                TerminationReason::PermissionUnobtainable,
            ),
            (
                LoopState {
                    value_below_cost: true,
                    paths_remaining: 1,
                    ..Default::default()
                },
                TerminationReason::ValueBelowCost,
            ),
        ];
        for (index, (loop_state, expected)) in cases.into_iter().enumerate() {
            assert_eq!(
                loop_state.termination(),
                Some(expected),
                "第 {} 条判据不符",
                index + 2
            );
            assert!(expected.must_disclose_open_questions());
        }
        assert_eq!(
            LoopState {
                paths_remaining: 3,
                ..Default::default()
            }
            .termination(),
            None,
            "条件都不成立时不得终止"
        );
        assert!(!TerminationReason::ConclusionReached.must_disclose_open_questions());
        for reason in TerminationReason::ALL {
            assert!(!reason.tag().is_empty());
            assert!(!reason.label().is_empty());
        }
    }

    #[test]
    fn budget_lines_are_a_replayable_ledger() {
        let outcome = planner().plan(
            &request("jfr-offline-analysis"),
            &context_for("jfr-offline-analysis"),
            &probe(),
        );
        let PlanOutcome::Planned { budget_lines, .. } = outcome else {
            panic!("实际 {outcome:?}");
        };
        let mut remaining = 600_u64;
        for line in &budget_lines {
            remaining -= line.estimated_seconds;
            assert_eq!(
                line.remaining_seconds, remaining,
                "{} 的账目对不上",
                line.step_id
            );
        }
        assert!(remaining > 0, "必须留有余量");
    }

    #[test]
    fn value_gate_allows_only_steps_that_leave_room_for_summarisation() {
        let planner = planner();
        assert!(
            planner.value_gate(300, 300, 1),
            "单域可用满预算：它就是全部路径"
        );
        assert!(planner.value_gate(100, 300, 2), "留有余量");
        assert!(
            !planner.value_gate(300, 300, 2),
            "多域时吃干预算 ⇒ 无余量走 §14.1 汇总出口"
        );
    }

    #[test]
    fn max_risk_level_reads_the_trailing_digit() {
        let domains = [
            pfm_by_id("PFM-04").unwrap(),
            pfm_by_id("PFM-10").unwrap(),
            pfm_by_id("PFM-01").unwrap(),
        ];
        assert_eq!(max_risk_level(&domains), "L3");
        assert_eq!(max_risk_level(&[]), "L0");
        assert!(pfm_by_id("PFM-10").unwrap().risk_level_is_high());
        assert!(!pfm_by_id("PFM-01").unwrap().risk_level_is_high());
    }

    /// 真出口映射：查询面的四种答复各自落到哪个 `DataState`。
    #[test]
    fn reader_availability_maps_the_query_surface() {
        #[derive(Debug)]
        struct Probe {
            queryable: bool,
            storage_failure: bool,
        }
        impl DataReader for Probe {
            fn metadata(&self, dataset_id: DatasetId) -> Result<DatasetReadMetadata, JpaError> {
                if self.storage_failure {
                    return Err(JpaError::storage_failure("盘不可达"));
                }
                Ok(DatasetReadMetadata {
                    dataset_id,
                    version: 1,
                    dataset_type: "jfr".to_string(),
                    state: if self.queryable { "READY" } else { "CORRUPTED" }.to_string(),
                    queryable: self.queryable,
                    blocked_reason: if self.queryable {
                        None
                    } else {
                        Some("未 READY".to_string())
                    },
                    record_count: 7,
                    size_bytes: 42,
                    time_span: None,
                    source_references: vec!["src-1".to_string()],
                    data_files: 1,
                    manifest_fingerprint: None,
                })
            }

            fn scan(&self, _request: &ScanRequest) -> Result<RecordStream, JpaError> {
                unreachable!("本用例只查元信息")
            }

            fn lookup(&self, _request: &LookupRequest) -> Result<Option<FoundRecord>, JpaError> {
                unreachable!("本用例只查元信息")
            }
        }

        let id = valid_uuid();
        let ready = ReaderAvailability::new(&Probe {
            queryable: true,
            storage_failure: false,
        });
        assert_eq!(
            ready.state_of(&id),
            DataState::Ready {
                record_count: 7,
                size_bytes: 42
            }
        );
        assert!(ready.state_of(&id).is_usable());

        let blocked = ReaderAvailability::new(&Probe {
            queryable: false,
            storage_failure: false,
        });
        assert_eq!(
            blocked.state_of(&id),
            DataState::Blocked {
                reason: "未 READY".to_string()
            }
        );
        assert!(blocked.state_of(&id).blocks_analysis());

        let broken = ReaderAvailability::new(&Probe {
            queryable: true,
            storage_failure: true,
        });
        let state = broken.state_of(&id);
        assert!(
            matches!(state, DataState::Unconfirmed { .. }),
            "存储故障不得折算成数据缺失：{state:?}"
        );
        assert!(!state.blocks_analysis());

        // 非 UUID 引用：标识本身就无效。
        assert!(matches!(
            ready.state_of("dataset-2026-11-22"),
            DataState::Missing { .. }
        ));
        // 合法 UUID 但工作区里没有：reader 报 InvalidInput ⇒ Missing。
        #[derive(Debug)]
        struct Absent;
        impl DataReader for Absent {
            fn metadata(&self, _dataset_id: DatasetId) -> Result<DatasetReadMetadata, JpaError> {
                Err(JpaError::invalid_input("数据集不存在"))
            }

            fn scan(&self, _request: &ScanRequest) -> Result<RecordStream, JpaError> {
                unreachable!()
            }

            fn lookup(&self, _request: &LookupRequest) -> Result<Option<FoundRecord>, JpaError> {
                unreachable!()
            }
        }
        let absent = ReaderAvailability::new(&Absent);
        assert!(matches!(
            absent.state_of(&id),
            DataState::Missing { reason } if reason.contains("不存在")
        ));
    }
}
