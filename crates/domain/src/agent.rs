//! P9 Agent 与 Skill 框架的领域对象（JPA-06-003 §13.2，O8/**D-315**；
//! JPA-01-013 §8/§9/§10/§22）。
//!
//! Stage 1 放六张新表的持久化对象；Stage 2 追加会话/上下文/计划对象
//! （[`AgentSession`]、[`AgentContext`]、[`TaskPlan`]/[`PlanStep`]/[`PlanStatus`]、
//! [`AutonomyLevel`]、[`IntentCategory`]）。六张表里 `deployment_unit` 映射既有
//! [`crate::application::DeploymentUnit`]（JPA-02-001 §5.1，**D-259** 顺延件闭环），
//! 其余五张在此新建。
//!
//! # 会话与计划**不落新表**
//!
//! `AgentSession`/`TaskPlan` 是 Agent 面的运行对象，O8/**D-315** 的复用裁定不为
//! 它们开第二套表族：调查态复用 `diagnostic_session`/`diagnostic_task`/`hypothesis`
//! （**D-307**），执行事实由 [`CapabilityExecution`]/[`SkillExecution`] 承载。因此本
//! 节的类型**没有** `COLUMN_NAMES`，`data-access` 侧也没有对应映射——加了就是绕过
//! 复用裁定（架构守护的 `EntityMapping` 门槛按 44 类钉死，多出来的映射会被
//! `tests/entity_store.rs` 的目录对账判红）。
//!
//! # 与 storage 目录的列对账
//!
//! 每个类型的 [`COLUMN_NAMES` 列清单]是唯一清单（与 P8 `anomaly`/`root_cause`
//! 同一纪律）：`data-access` 的映射从它取列名，`crates/storage` 的目录声明同源，
//! `tests/entity_store.rs` 用 `jpa_storage::declared_columns` 双向对账。
//!
//! # 两个落库裁定（与 `migration.rs` P9 段注释同源）
//!
//! 1. **执行状态走通用 `status` 列**：`CapabilityExecution`/`SkillExecution` 的
//!    `status` 字段只承载标签（ResultStatus 八态，Stage 2 落
//!    `contracts::tool::ResultStatus` 后由 agent-core 规范化写入），映射侧写
//!    `status_label()`，不在专有列里再造第二套状态词表（C1 明令禁止）。
//! 2. **语义版本与行版本不同名**（**D-271** 同型）：通用 `version` 列承载行
//!    revision，Skill/Capability 的语义版本是 `skill_version` /
//!    `capability_version` 专有列。
//!
//! [COLUMN_NAMES 列清单]: Self::COLUMN_NAMES

use jpa_kernel::Timestamp;
use serde::{Deserialize, Serialize};

/// Skill 基本信息（06-003 §13.2 `skill_definition`）。
///
/// 字段取 manifest 冻结样例的静态面（POC-16 fixtures，**D-316**）；版本历史
/// 不在本行——`skill_version` 表按 (skill_id, skill_version) 唯一承载
/// §13.3「不可静默覆盖」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDefinition {
    /// Skill ID（manifest `skill.id`，如 `jpa.gc-analysis`）。
    pub id: String,
    /// 展示名。
    pub name: String,
    /// 一句话说明。
    pub description: String,
    /// 目录分类（manifest `category`，如 `analysis` / `diagnosis`）。
    pub category: String,
    /// 风险等级标签（manifest `risk_level`，L0~L4）。
    pub risk_level: String,
    /// 兼容的最低产品版本（manifest `compatibility.product.min_version`）。
    pub min_product_version: String,
    /// manifest `audit.enabled`：是否要求调用链审计。
    pub audit_enabled: bool,
}

impl SkillDefinition {
    /// 提升列清单（§13.2 六列减去主键 `id` 与通用列）。
    pub const COLUMN_NAMES: [&'static str; 6] = [
        "name",
        "description",
        "category",
        "risk_level",
        "min_product_version",
        "audit_enabled",
    ];
}

/// Skill 版本历史（06-003 §13.2 `skill_version`、§13.3 版本不可静默覆盖）。
///
/// 行 ID 是 `{skill_id}#{skill_version}` 派生（与 P8 [`crate::anomaly::
/// AnomalyEvidence::derived_id`] 同法）：同一 (skill, version) 重导入不会造出
/// 新行，而「覆盖」会撞唯一索引 `ux_skill_version_skill`——静默覆盖在存储层
/// 直接不可能。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillVersion {
    /// 行 ID（派生，见类型注释）。
    pub id: String,
    /// 所属 Skill。
    pub skill_id: String,
    /// 语义版本（manifest `skill.version`，SemVer 文本）。
    pub skill_version: String,
    /// 完整 manifest 的 sha256（POC-16 **D-316** 冻结集复测的对账锚）。
    pub manifest_hash: String,
    /// 完整 manifest 序列化文本（§13.3「元数据存入 SQLite」——manifest 本身
    /// 是小元数据；大分析数据仍走文件，不在此列）。
    pub manifest_json: String,
}

impl SkillVersion {
    /// 行 ID 派生。
    #[must_use]
    pub fn derived_id(skill_id: &str, skill_version: &str) -> String {
        format!("{skill_id}#{skill_version}")
    }

    /// 提升列清单。
    pub const COLUMN_NAMES: [&'static str; 4] = [
        "skill_id",
        "skill_version",
        "manifest_hash",
        "manifest_json",
    ];
}

/// Capability 元数据（06-003 §6.1 十二项契约 → §13.2 `capability_definition`）。
///
/// 十二项里的「Capability ID」走主键，其余十一项一一成列：schema/前置条件/
/// 权限/预算/错误类型是结构化但**平台侧只透传不解释**的数据，按 §13.3「元数据
/// 存入 SQLite」落 `*_json` 文本列，解析责任在 agent-core router（C4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDefinition {
    /// Capability ID（§6.2 `capability`，如 `analysis.gc`）。
    pub id: String,
    /// 语义版本（§6.1 第 2 项）。
    pub capability_version: String,
    /// 功能说明（第 3 项）。
    pub description: String,
    /// 输入 Schema（第 4 项）。
    pub input_schema_json: String,
    /// 输出 Schema（第 5 项）。
    pub output_schema_json: String,
    /// 前置条件（第 6 项）。
    pub preconditions_json: String,
    /// 权限要求（第 7 项，词表见 security::policy）。
    pub required_permissions_json: String,
    /// 风险等级（第 8 项，L0~L4）。
    pub risk_level: String,
    /// 超时策略（第 9 项）。
    pub timeout_policy: String,
    /// 资源预算（第 10 项）。
    pub resource_budget_json: String,
    /// 错误类型（第 11 项）。
    pub error_types_json: String,
    /// 审计策略（第 12 项）。
    pub audit_policy: String,
}

impl CapabilityDefinition {
    /// 提升列清单（十一项，主键 `id` 走通用列）。
    pub const COLUMN_NAMES: [&'static str; 11] = [
        "capability_version",
        "description",
        "input_schema_json",
        "output_schema_json",
        "preconditions_json",
        "required_permissions_json",
        "risk_level",
        "timeout_policy",
        "resource_budget_json",
        "error_types_json",
        "audit_policy",
    ];
}

/// 能力执行记录（06-003 §6.2 输入 / §6.3 输出 → §13.2 `capability_execution`）。
///
/// 主键 `id` 即 §6.2 要求唯一的 `request_id`：同一请求重放会撞主键而不是静默
/// 成两条执行记录（与 `ux_skill_version_skill` 同一裁定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityExecution {
    /// 请求 ID（§6.2 必须唯一）。
    pub request_id: String,
    /// 被调用的能力。
    pub capability_id: String,
    /// 调用时的能力版本（§6.2 `capability_version`）。
    pub capability_version: String,
    /// 输出任务号（§6.3 `task_id`；同步完成前可缺）。
    pub task_id: Option<String>,
    /// 结果状态标签（ResultStatus 八态；映射侧写通用 `status` 列）。
    pub status: String,
    /// 失败/取消时的错误码（kernel ExitCode 词表）。
    pub error_code: Option<String>,
    /// §6.2 `context.dataset_id` 投影。
    pub dataset_id: Option<String>,
    /// §6.2 `context.jvm_instance_id` 投影。
    pub jvm_instance_id: Option<String>,
    /// §6.2 `execution.timeout_seconds` 投影（平台强制预算之外的请求侧值）。
    pub timeout_seconds: Option<i64>,
    /// 开始时间（epoch 毫秒）。
    pub started_at: Option<i64>,
    /// 结束时间（epoch 毫秒）。
    pub finished_at: Option<i64>,
}

impl CapabilityExecution {
    /// 提升列清单（`status` 走通用列，不在此清单）。
    pub const COLUMN_NAMES: [&'static str; 9] = [
        "capability_id",
        "capability_version",
        "task_id",
        "error_code",
        "dataset_id",
        "jvm_instance_id",
        "timeout_seconds",
        "started_at",
        "finished_at",
    ];
}

/// Skill 执行记录（06-003 §10 invocation 生命周期 → §13.2 `skill_execution`）。
///
/// `stage` 记录生命周期到达的最深步骤（validate → route → permission → execute
/// → normalize → audit）；失败在哪一步由 `status` + `error_code` 承载，审计事件
/// 本体走 `audit` 事件流（C3，不建 `skill_audit_event` 表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillExecution {
    /// 行 ID。
    pub id: String,
    /// 被调用的 Skill。
    pub skill_id: String,
    /// 调用时的 Skill 版本。
    pub skill_version: String,
    /// 触发本执行的请求。
    pub request_id: String,
    /// 归属的 Agent 会话（可缺：CLI 直调不经会话）。
    pub session_id: Option<String>,
    /// 生命周期最深到达步骤。
    pub stage: String,
    /// 结果状态标签（ResultStatus 八态；映射侧写通用 `status` 列）。
    pub status: String,
    /// 失败/取消时的错误码。
    pub error_code: Option<String>,
    /// 开始时间（epoch 毫秒）。
    pub started_at: Option<i64>,
    /// 结束时间（epoch 毫秒）。
    pub finished_at: Option<i64>,
}

impl SkillExecution {
    /// 生命周期的六个步骤，按到达顺序（§10 原文顺序，供 router 校验合法值）。
    pub const STAGES: [&'static str; 6] = [
        "validate",
        "route",
        "permission",
        "execute",
        "normalize",
        "audit",
    ];

    /// 提升列清单（`status` 走通用列，不在此清单）。
    pub const COLUMN_NAMES: [&'static str; 8] = [
        "skill_id",
        "skill_version",
        "request_id",
        "session_id",
        "stage",
        "error_code",
        "started_at",
        "finished_at",
    ];
}

// =====================================================================================
// Stage 2（JPA-01-013 §9）：上下文模型——六类投影 × 五分法可信度
// =====================================================================================

/// 上下文可信度五分法（JPA-01-013 §9.3「上下文必须区分」的五档）。
///
/// 判定类枚举 ⇒ **不带** `#[serde(other)]`：兜底吞掉未知标签等于凭空造出一档
/// 从未出现过的可信度（`crates/domain/tests/enum_cardinality.rs` 对判定类的统一
/// 要求，同 [`crate::lock::DeadlockGrade`] 口径）。
///
/// # 为什么这不是第三套可信度词表
///
/// 本层已有两枚相邻但不重合的取值表：[`jpa_kernel::ConfidenceLevel`]（数值置信度
/// 五档，回答「有多可信」）与 [`jpa_kernel::ProvenanceOrigin`]（数据来源七类，
/// 回答「数据从哪种工具来」）。§9.3 要的是第三问——「这条上下文**是谁给的、
/// 确认了没有**」，前两枚都答不了它（`UserProvided` 只对应 `ProvenanceOrigin::
/// UserProvided` 的一半，`Inherited`/`Unconfirmed` 在来源表里根本没有 counterpart）。
/// 架构守护 `the_correlation_confidence_vocabulary_has_exactly_one_owner` 禁的是
/// 再造 `Confidence`/`ConfidenceLevel`，本类型不越界，也不参与关联三元组。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContextTrust {
    /// 用户明确提供的信息（§9.3 第 1 档）
    UserProvided,
    /// 平台查询获得的信息（§9.3 第 2 档）
    PlatformQueried,
    /// 历史任务中继承的信息（§9.3 第 3 档，复用前必须复核，见
    /// [`ContextTrust::needs_revalidation`]）
    Inherited,
    /// Agent 推断的信息（§9.3 第 4 档）
    Inferred,
    /// 尚未确认的信息（§9.3 第 5 档）
    Unconfirmed,
}

impl ContextTrust {
    /// 全部取值（§9.3 五档，无兜底）。
    pub const ALL: [ContextTrust; 5] = [
        ContextTrust::UserProvided,
        ContextTrust::PlatformQueried,
        ContextTrust::Inherited,
        ContextTrust::Inferred,
        ContextTrust::Unconfirmed,
    ];

    /// §9.3 五分法的持久化标签。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "USER_PROVIDED",
        "PLATFORM_QUERIED",
        "INHERITED",
        "INFERRED",
        "UNCONFIRMED",
    ];

    /// 标签文本（与 [`ContextTrust::SPEC_TAGS`] 同源）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ContextTrust::UserProvided => "USER_PROVIDED",
            ContextTrust::PlatformQueried => "PLATFORM_QUERIED",
            ContextTrust::Inherited => "INHERITED",
            ContextTrust::Inferred => "INFERRED",
            ContextTrust::Unconfirmed => "UNCONFIRMED",
        }
    }

    /// 能否作为高风险动作（L3/L4）的唯一依据。
    ///
    /// 只有「用户明确提供」与「平台查询获得」两档是被证实的事实；
    /// `Inferred`/`Unconfirmed` 驱动高风险动作等于让 Agent 用自己的猜测换授权
    /// （O9 的 domain 面表述，闸门本身在 `agent-core::guard`）。
    #[must_use]
    pub const fn may_drive_high_risk_action(self) -> bool {
        matches!(
            self,
            ContextTrust::UserProvided | ContextTrust::PlatformQueried
        )
    }

    /// 继承而来的上下文必须复核（§9.3 末句：继承时应检查目标 JVM、时间窗口和
    /// 数据版本是否仍然适用）。`Inherited` 之外的档位没有「继承」这一步。
    #[must_use]
    pub const fn needs_revalidation(self) -> bool {
        matches!(self, ContextTrust::Inherited)
    }
}

/// 上下文六类投影（JPA-01-013 §9.1 的六棵子树）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContextSlot {
    /// User Context：用户身份、权限、约束
    User,
    /// Target Context：JVM 实例、应用、主机或容器、运行环境
    Target,
    /// Analysis Context：分析目标、时间窗口、指标范围、数据源
    Analysis,
    /// Session Context：当前会话、历史任务、用户反馈
    Session,
    /// Asset Context：原始分析文件、Profile、Trace、性能基线
    Asset,
    /// Execution Context：当前计划、任务状态、执行步骤、资源预算、审批状态
    Execution,
}

impl ContextSlot {
    /// 全部投影（§9.1 六类）。
    pub const ALL: [ContextSlot; 6] = [
        ContextSlot::User,
        ContextSlot::Target,
        ContextSlot::Analysis,
        ContextSlot::Session,
        ContextSlot::Asset,
        ContextSlot::Execution,
    ];

    /// §9.1 六类投影的持久化标签。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "USER",
        "TARGET",
        "ANALYSIS",
        "SESSION",
        "ASSET",
        "EXECUTION",
    ];

    /// 完整性检查表里用的短标签（小写，与 [`REQUIRED_CONTEXT`] 的第一列同源）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ContextSlot::User => "user",
            ContextSlot::Target => "target",
            ContextSlot::Analysis => "analysis",
            ContextSlot::Session => "session",
            ContextSlot::Asset => "asset",
            ContextSlot::Execution => "execution",
        }
    }

    /// 按短标签解析（结构化请求携带，不做自然语言解析——**O3**）。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.label() == text)
    }
}

/// 一条带可信度标注的上下文事实（§9.1 叶节点 + §9.3 档位）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFact {
    /// 所属投影
    pub slot: ContextSlot,
    /// 键（如 `jvm_instance`、`time_window`）
    pub key: String,
    /// 值：规范化后的文本形态（结构化对象由产生它的一侧序列化，domain 不解释
    /// 语义，避免在本层长出第二套数据模型）
    pub value: String,
    /// 可信度档位——**构造时必填**，没有默认值：默认成 `UserProvided` 会让推断
    /// 冒充用户输入，默认成 `Unconfirmed` 则会让「已确认事实」永远降级。
    pub trust: ContextTrust,
    /// 出处回指（数据集 ID / 任务 ID / 会话 ID），`None` 表示无法回指
    pub origin: Option<String>,
}

/// §9.2 上下文完整性检查表：六类任务的必需上下文（(投影标签, 键)）。
///
/// 表本身写死为规范原文的六行，**不从代码反推**：planner 在数据缺失时必须
/// 「询问用户或说明限制，而不是自行构造数据」（§9.2 末句），而这条纪律只有
/// 在必需项清单是外部常量时才无法被实现者悄悄放宽。
pub const REQUIRED_CONTEXT: [(&str, &[(&str, &str)]); 6] = [
    (
        "jvm-current-state",
        &[("target", "jvm_instance"), ("user", "access_scope")],
    ),
    (
        "jfr-offline-analysis",
        &[("analysis", "jfr_file"), ("asset", "parser_support")],
    ),
    (
        "cpu-profile",
        &[
            ("target", "jvm_instance"),
            ("analysis", "time_window"),
            ("user", "collect_permission"),
        ],
    ),
    ("gc-analysis", &[("analysis", "gc_data")]),
    (
        "heap-dump-analysis",
        &[("analysis", "heap_dump_file"), ("asset", "dump_version")],
    ),
    (
        "performance-regression",
        &[
            ("asset", "baseline_dataset"),
            ("asset", "comparison_dataset"),
            ("session", "environment_info"),
        ],
    ),
];

/// 按任务名取必需上下文表（未知任务返回 `None`，由调用方判「无法规划」）。
#[must_use]
pub fn required_context_for(task: &str) -> Option<&'static [(&'static str, &'static str)]> {
    REQUIRED_CONTEXT
        .into_iter()
        .find(|(name, _)| *name == task)
        .map(|(_, required)| required)
}

/// Agent 上下文：六类投影的事实集合（§9.1）。
///
/// # 为什么是追加而不是覆盖
///
/// §13.3「调查上下文变更应保留必要历史」：同一 `(slot, key)` 的多次写入全部保留，
/// [`AgentContext::find`] 取**最后**一条作为当前值，历史条目的可信度不因为
/// 后续推断而被静默改写。若需要「丢弃历史」，那是产品决策，本层不提供该 API。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentContext {
    /// 按写入顺序保存的事实（顺序即历史）
    facts: Vec<ContextFact>,
}

impl AgentContext {
    /// 空上下文。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 全部事实（写入顺序）。
    #[must_use]
    pub fn facts(&self) -> &[ContextFact] {
        &self.facts
    }

    /// 是否没有任何事实。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    /// 追加一条事实。
    pub fn insert(&mut self, fact: ContextFact) {
        self.facts.push(fact);
    }

    /// 当前值：同一 `(slot, key)` 的最后一条。
    #[must_use]
    pub fn find(&self, slot: ContextSlot, key: &str) -> Option<&ContextFact> {
        self.facts
            .iter()
            .rev()
            .find(|fact| fact.slot == slot && fact.key == key)
    }

    /// 某一类投影的全部事实。
    #[must_use]
    pub fn projection(&self, slot: ContextSlot) -> Vec<&ContextFact> {
        self.facts.iter().filter(|fact| fact.slot == slot).collect()
    }

    /// 尚未经确认或仅为推断的事实（展示侧必须与观测分离，O6/§13.5）。
    #[must_use]
    pub fn unverified(&self) -> Vec<&ContextFact> {
        self.facts
            .iter()
            .filter(|fact| {
                matches!(
                    fact.trust,
                    ContextTrust::Inferred | ContextTrust::Unconfirmed
                )
            })
            .collect()
    }

    /// §9.2 完整性检查：返回该任务缺失的 `(投影标签, 键)` 清单。
    ///
    /// 未知任务名 ⇒ 返回 `None`（不是「必需项为空」）：把「没查过」当成「查过且
    /// 不缺」正是静默绕过完整性门禁的那条路。
    #[must_use]
    pub fn missing_for(&self, task: &str) -> Option<Vec<(&'static str, &'static str)>> {
        let required = required_context_for(task)?;
        Some(
            required
                .iter()
                .filter(|(slot, key)| {
                    ContextSlot::from_label(slot).is_none_or(|slot| self.find(slot, key).is_none())
                })
                .map(|(slot, key)| (*slot, *key))
                .collect(),
        )
    }

    /// 该任务的必需上下文是否**全部**到位（缺失项存在即为 `false`）。
    #[must_use]
    pub fn is_complete_for(&self, task: &str) -> bool {
        self.missing_for(task)
            .is_some_and(|missing| missing.is_empty())
    }
}

// =====================================================================================
// Stage 2（JPA-01-013 §8/§10/§16/§22）：意图、自主等级、计划与状态
// =====================================================================================

/// 意图类别八类（JPA-01-013 §8 表格）。
///
/// **只登记、不解析**（计划 **O3**）：本层不提供任何「文本 → 意图」的入口，
/// 没有 `parse`/`classify` 之类的方法，只有 [`IntentCategory::from_label`]——
/// 意图必须由结构化请求显式携带。理由是 §8 的示例列本质是自然语言问句，
/// 而本轮不接 `LanguageModel` 类接口；`agent-core` 另有一条守护用例
/// `no_natural_language_entry_point_exists` 反向钉住这一点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IntentCategory {
    /// 解释技术概念或数据含义
    Explain,
    /// 查询当前或历史指标
    Query,
    /// 分析特定数据
    Analyze,
    /// 定位性能异常原因
    Diagnose,
    /// 比较两个时间段或版本
    Compare,
    /// 验证假设或优化效果
    Verify,
    /// 生成结构化报告
    Report,
    /// 执行采集或诊断任务
    ExecuteAction,
}

impl IntentCategory {
    /// 全部类别（§8 八行）。
    pub const ALL: [IntentCategory; 8] = [
        IntentCategory::Explain,
        IntentCategory::Query,
        IntentCategory::Analyze,
        IntentCategory::Diagnose,
        IntentCategory::Compare,
        IntentCategory::Verify,
        IntentCategory::Report,
        IntentCategory::ExecuteAction,
    ];

    /// §8 表格的八行标签。
    pub const SPEC_TAGS: [&'static str; 8] = [
        "EXPLAIN",
        "QUERY",
        "ANALYZE",
        "DIAGNOSE",
        "COMPARE",
        "VERIFY",
        "REPORT",
        "EXECUTE_ACTION",
    ];

    /// 标签文本（结构化请求携带的形态）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            IntentCategory::Explain => "EXPLAIN",
            IntentCategory::Query => "QUERY",
            IntentCategory::Analyze => "ANALYZE",
            IntentCategory::Diagnose => "DIAGNOSE",
            IntentCategory::Compare => "COMPARE",
            IntentCategory::Verify => "VERIFY",
            IntentCategory::Report => "REPORT",
            IntentCategory::ExecuteAction => "EXECUTE_ACTION",
        }
    }

    /// 按标签解析；未知标签返回 `None` 而不落进某个默认类别（§8 八类封闭）。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.label() == text)
    }

    /// 是否会触达目标 JVM（§8 末句：不得把「分析数据」自动扩大为「对生产 JVM
    /// 执行主动诊断」——扩大的动作只有这一类）。
    #[must_use]
    pub const fn touches_target(self) -> bool {
        matches!(self, IntentCategory::ExecuteAction)
    }
}

/// 自主性等级 A0~A4（JPA-01-013 §16.1 表）。
///
/// # 等级由平台判定，Agent 不得自升（计划 **O9**）
///
/// [`AutonomyLevel::AGENT_SELF_CEILING`] 是 Agent 侧可以**声称**的上限（A1）：
/// A2 及以上必须经平台闸门（权限、预算、审批）判定。本层只表达「上限是多少」，
/// 真正的授予动作住在 `application`/`agent-core` 侧——本 crate 里没有任何
/// 「把等级抬高」的 API，这是 O9 在类型面上的可执行形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutonomyLevel {
    /// 只读解释：解释已有数据和知识
    A0,
    /// 只读查询：查询已授权的 JVM 指标和分析结果
    A1,
    /// 低风险采集：执行受控、低开销数据采集
    A2,
    /// 主动诊断：执行具有一定资源开销的诊断任务
    A3,
    /// 高风险运行时操作：动态追踪、插桩或其他可能影响目标 JVM 的操作
    A4,
}

impl AutonomyLevel {
    /// 全部等级（§16.1 五档）。
    pub const ALL: [AutonomyLevel; 5] = [
        AutonomyLevel::A0,
        AutonomyLevel::A1,
        AutonomyLevel::A2,
        AutonomyLevel::A3,
        AutonomyLevel::A4,
    ];

    /// §16.1 表格的等级标签。
    pub const SPEC_TAGS: [&'static str; 5] = ["A0", "A1", "A2", "A3", "A4"];

    /// Agent 可自称的上限（A1）：§16.1「A0、A1 默认可在对应数据访问权限内运行」，
    /// A2 起必须「检查目标权限、资源预算和采集策略」或授权。
    pub const AGENT_SELF_CEILING: AutonomyLevel = AutonomyLevel::A1;

    /// 等级标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            AutonomyLevel::A0 => "A0",
            AutonomyLevel::A1 => "A1",
            AutonomyLevel::A2 => "A2",
            AutonomyLevel::A3 => "A3",
            AutonomyLevel::A4 => "A4",
        }
    }

    /// 按标签解析。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.label() == text)
    }

    /// 序位（0..=4），供闸门比较。
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            AutonomyLevel::A0 => 0,
            AutonomyLevel::A1 => 1,
            AutonomyLevel::A2 => 2,
            AutonomyLevel::A3 => 3,
            AutonomyLevel::A4 => 4,
        }
    }

    /// 是否需要用户授权（§16.1：A3 按任务风险授权、A4 必须明确审批）。
    #[must_use]
    pub const fn requires_approval(self) -> bool {
        matches!(self, AutonomyLevel::A3 | AutonomyLevel::A4)
    }

    /// 是否需要平台侧检查权限/预算/采集策略（§16.1 第 2 条，A2 及以上）。
    #[must_use]
    pub const fn requires_platform_gate(self) -> bool {
        self.rank() >= AutonomyLevel::A2.rank()
    }
}

/// 资源预算（JPA-01-013 §10.3「Resource Budget」+ §14.2 终止条件第 4 条）。
///
/// `Option` 字段表达的是「该维度不设限」，而不是「设限为 0」——后者会让一次
/// 忘记填写变成一次全员拒绝（§24.10 第 6 条同一口径：不得用零值冒充未知）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceBudget {
    /// 超时上限（秒）
    pub timeout_seconds: u64,
    /// 内存上限（字节），`None` = 不设限
    pub max_memory_bytes: Option<u64>,
    /// 输出字节上限（06-003 §15.1 的输出规模维度，与平台
    /// `ResourceLimits::max_output_bytes` 同单位）；`None` = 不设限
    pub max_output_bytes: Option<u64>,
}

impl ResourceBudget {
    /// 逐项比较，返回**超过** `ceiling` 的维度名（顺序稳定，便于审计与测试）。
    ///
    /// `ceiling` 是平台强制上限：Agent 侧提交的预算只能在它之下（§6.2「Agent
    /// 不得通过参数自行提高资源预算上限」的 domain 面判据）。
    #[must_use]
    pub fn exceeded_dimensions(&self, ceiling: &ResourceBudget) -> Vec<&'static str> {
        let mut exceeded = Vec::new();
        if self.timeout_seconds > ceiling.timeout_seconds {
            exceeded.push("timeout_seconds");
        }
        if let (Some(got), Some(limit)) = (self.max_memory_bytes, ceiling.max_memory_bytes) {
            if got > limit {
                exceeded.push("max_memory_bytes");
            }
        }
        if let (Some(got), Some(limit)) = (self.max_output_bytes, ceiling.max_output_bytes) {
            if got > limit {
                exceeded.push("max_output_bytes");
            }
        }
        exceeded
    }

    /// 是否在平台上限之内（等价于 [`ResourceBudget::exceeded_dimensions`] 为空）。
    #[must_use]
    pub fn within(&self, ceiling: &ResourceBudget) -> bool {
        self.exceeded_dimensions(ceiling).is_empty()
    }
}

/// 计划步骤（JPA-01-013 §10.3「Steps」+「Dependencies」+ §10.2 第 6/9 条）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    /// 步骤 ID（计划内唯一）
    pub id: String,
    /// 本步骤要回答的问题（§10.2 第 2 条）
    pub objective: String,
    /// 选用的能力 ID；`None` = 汇总/判断类步骤，不调用能力
    pub capability_id: Option<String>,
    /// 依赖的前序步骤 ID（§10.3「Dependencies」的**唯一**落点：不在
    /// `TaskPlan` 上再造一份边表，否则两处真相）
    pub depends_on: Vec<String>,
    /// 是否需要在线采集（§10.2 第 6 条）
    pub requires_online_collection: bool,
    /// 本步骤所需自主等级（§16.1）
    pub autonomy_required: AutonomyLevel,
    /// 风险等级标签（06-003 的 L0~L4 文本；平台侧 R0~R4 由
    /// `jpa-security::policy::RiskLevel` 承载，映射在 agent-core 闸门做，
    /// 本层不建第二套风险词表）
    pub risk_level: String,
    /// 是否需要审批（O9：高风险只产出审批请求对象，不执行）
    pub needs_approval: bool,
}

/// 任务状态十二态（JPA-01-013 §22.1）+ 状态流转边集（§22.2）。
///
/// 判定类枚举 ⇒ 无兜底变体。名字用 `PlanStatus` 而不是再造一枚 `TaskStatus`：
/// §22.1 的状态词表描述的是「一次 Agent 任务从创建到结束」的生命周期，而本轮
/// 一个计划对应一次任务，两处用同一张表才不会长出第二套状态（C1 的同一纪律）。
/// `task::TaskState` 是内部任务调度器的状态，二者不同层：那一张回答「线程池里
/// 这个 job 跑到哪了」，本表回答「Agent 这次任务需不需要补上下文/审批」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlanStatus {
    /// 已创建
    Created,
    /// 等待上下文补充
    ContextPending,
    /// 规划中
    Planning,
    /// 等待用户审批
    ApprovalPending,
    /// 已准备执行
    Ready,
    /// 执行中
    Running,
    /// 部分完成
    PartialCompleted,
    /// 全部完成
    Completed,
    /// 执行失败
    Failed,
    /// 已取消
    Cancelled,
    /// 执行超时
    Timeout,
    /// 被权限或依赖阻塞
    Blocked,
}

impl PlanStatus {
    /// 全部状态（§22.1 十二行）。
    pub const ALL: [PlanStatus; 12] = [
        PlanStatus::Created,
        PlanStatus::ContextPending,
        PlanStatus::Planning,
        PlanStatus::ApprovalPending,
        PlanStatus::Ready,
        PlanStatus::Running,
        PlanStatus::PartialCompleted,
        PlanStatus::Completed,
        PlanStatus::Failed,
        PlanStatus::Cancelled,
        PlanStatus::Timeout,
        PlanStatus::Blocked,
    ];

    /// §22.1 表格的状态标签。
    pub const SPEC_TAGS: [&'static str; 12] = [
        "CREATED",
        "CONTEXT_PENDING",
        "PLANNING",
        "APPROVAL_PENDING",
        "READY",
        "RUNNING",
        "PARTIAL_COMPLETED",
        "COMPLETED",
        "FAILED",
        "CANCELLED",
        "TIMEOUT",
        "BLOCKED",
    ];

    /// 标签文本。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            PlanStatus::Created => "CREATED",
            PlanStatus::ContextPending => "CONTEXT_PENDING",
            PlanStatus::Planning => "PLANNING",
            PlanStatus::ApprovalPending => "APPROVAL_PENDING",
            PlanStatus::Ready => "READY",
            PlanStatus::Running => "RUNNING",
            PlanStatus::PartialCompleted => "PARTIAL_COMPLETED",
            PlanStatus::Completed => "COMPLETED",
            PlanStatus::Failed => "FAILED",
            PlanStatus::Cancelled => "CANCELLED",
            PlanStatus::Timeout => "TIMEOUT",
            PlanStatus::Blocked => "BLOCKED",
        }
    }

    /// 按标签解析。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.label() == text)
    }

    /// §22.2 的出边集合，逐条照抄状态图，**不多不少**。
    ///
    /// 多一条边就是给「绕过审批」开门：例如 `RUNNING → APPROVAL_PENDING` 不在
    /// §22.2 里，执行中的任务不能回头补审批，只能经 `BLOCKED` 重走规划。
    #[must_use]
    pub const fn allowed_next(self) -> &'static [PlanStatus] {
        use PlanStatus::{
            ApprovalPending, Blocked, Cancelled, Completed, ContextPending, Created, Failed,
            PartialCompleted, Planning, Ready, Running, Timeout,
        };
        match self {
            Created => &[ContextPending, Planning],
            ContextPending => &[Planning],
            Planning => &[ApprovalPending, Ready],
            ApprovalPending => &[Ready, Blocked],
            Ready => &[Running],
            Running => &[PartialCompleted, Completed, Failed, Cancelled, Timeout],
            PartialCompleted => &[Running],
            Blocked => &[Planning],
            Completed | Failed | Cancelled | Timeout => &[],
        }
    }

    /// 该转移是否合法（§22.2）。
    #[must_use]
    pub fn can_transition_to(self, next: Self) -> bool {
        self.allowed_next().contains(&next)
    }

    /// 是否终态（§22.2 里连到 `[*]` 的四个）。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            PlanStatus::Completed
                | PlanStatus::Failed
                | PlanStatus::Cancelled
                | PlanStatus::Timeout
        )
    }
}

/// 任务计划（JPA-01-013 §10.3 十二项 + §10.4 动态调整三件）。
///
/// # §10.3 十二项的落点
///
/// | 规范字段 | 本类型落点 |
/// |---|---|
/// | Plan ID | [`TaskPlan::id`] |
/// | Objective | [`TaskPlan::objective`] |
/// | Scope | [`TaskPlan::scope`] |
/// | Context | [`TaskPlan::context`] |
/// | Steps | [`TaskPlan::steps`] |
/// | Dependencies | [`PlanStep::depends_on`]（步骤级唯一出处） |
/// | Required Capabilities | [`TaskPlan::required_capabilities`] |
/// | Required Data | [`TaskPlan::required_data`] |
/// | Permission Requirements | [`TaskPlan::permission_requirements`] |
/// | Resource Budget | [`TaskPlan::resource_budget`] |
/// | Risk Level | [`TaskPlan::risk_level`] |
/// | Acceptance Criteria | [`TaskPlan::acceptance_criteria`] |
///
/// 「Dependencies」不单独建字段是刻意的：边只有一份时才可能出现「步骤说依赖
/// A、计划说依赖 B」的双真相（`tests` 里有一条用例专门钉这件事）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPlan {
    /// 计划 ID
    pub id: String,
    /// 任务目标
    pub objective: String,
    /// 分析范围
    pub scope: String,
    /// 执行上下文
    pub context: AgentContext,
    /// 任务步骤（依赖边的唯一载体）
    pub steps: Vec<PlanStep>,
    /// 所需能力
    pub required_capabilities: Vec<String>,
    /// 所需数据
    pub required_data: Vec<String>,
    /// 权限要求
    pub permission_requirements: Vec<String>,
    /// 资源预算
    pub resource_budget: ResourceBudget,
    /// 风险等级标签（L0~L4）
    pub risk_level: String,
    /// 完成条件
    pub acceptance_criteria: Vec<String>,
    /// 当前状态（§22.1）
    pub status: PlanStatus,
    /// 修订号：初版 0，每次 [`TaskPlan::revised`] 加一
    pub revision: u32,
    /// 本计划替代的上一版计划 ID（§10.4「保留原始计划」）
    pub supersedes: Option<String>,
    /// 计划变更原因（§10.4「记录计划变更原因」）
    pub change_reason: Option<String>,
}

impl TaskPlan {
    /// 步骤 ID 是否唯一（重复 ID 会让依赖边指向两条步骤）。
    #[must_use]
    pub fn duplicated_step_ids(&self) -> Vec<&str> {
        let mut seen = std::collections::BTreeSet::new();
        let mut dup = Vec::new();
        for step in &self.steps {
            if !seen.insert(step.id.as_str()) {
                dup.push(step.id.as_str());
            }
        }
        dup
    }

    /// 引用了不存在步骤的依赖边 `(步骤 ID, 缺失依赖)`。
    #[must_use]
    pub fn unresolved_dependencies(&self) -> Vec<(String, String)> {
        let ids: std::collections::BTreeSet<&str> =
            self.steps.iter().map(|step| step.id.as_str()).collect();
        self.steps
            .iter()
            .flat_map(|step| {
                step.depends_on
                    .iter()
                    .filter(|dep| !ids.contains(dep.as_str()))
                    .map(move |dep| (step.id.clone(), dep.clone()))
            })
            .collect()
    }

    /// **确定性全序**拓扑（Kahn + 每层按步骤 ID 字典序取下一个）。
    ///
    /// 同一条计划重复求解必须得到同一顺序（计划 §Stage 3 DoD 的「确定性、全序」）；
    /// 存在环时返回 `None` 而不是给一个任意顺序——「规划不出来」必须显式失败。
    #[must_use]
    pub fn execution_order(&self) -> Option<Vec<String>> {
        if !self.duplicated_step_ids().is_empty() || !self.unresolved_dependencies().is_empty() {
            return None;
        }
        use std::collections::BTreeMap;
        let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for step in &self.steps {
            indegree.entry(step.id.as_str()).or_insert(0);
            for dep in &step.depends_on {
                *indegree.entry(step.id.as_str()).or_insert(0) += 1;
                dependents
                    .entry(dep.as_str())
                    .or_default()
                    .push(step.id.as_str());
            }
        }
        let mut ready: std::collections::BTreeSet<&str> = indegree
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut order = Vec::with_capacity(self.steps.len());
        while let Some(current) = ready.pop_first() {
            order.push(current.to_string());
            for next in dependents.get(current).into_iter().flatten() {
                let entry = indegree.get_mut(next).expect("依赖指向的步骤必在表内");
                *entry -= 1;
                if *entry == 0 {
                    ready.insert(*next);
                }
            }
        }
        (order.len() == self.steps.len()).then_some(order)
    }

    /// 是否需要审批：任一步骤标记需要，或所需自主等级达到 A3/A4（O9）。
    #[must_use]
    pub fn requires_approval(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.needs_approval || (step.autonomy_required.requires_approval()))
    }

    /// §10.2 第 6 条：本计划是否需要在线采集。
    #[must_use]
    pub fn requires_online_collection(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.requires_online_collection)
    }

    /// 步骤级声明的依赖全集 `(步骤 ID, 依赖 ID)`。
    #[must_use]
    pub fn declared_dependencies(&self) -> Vec<(&str, &str)> {
        self.steps
            .iter()
            .flat_map(|step| {
                step.depends_on
                    .iter()
                    .map(move |dep| (step.id.as_str(), dep.as_str()))
            })
            .collect()
    }

    /// §10.4 动态调整：产出**新**计划对象，原始计划不被改动。
    ///
    /// 新对象 `revision + 1`、`supersedes` 指向旧 ID、`change_reason` 必填、
    /// 状态回到 [`PlanStatus::Planning`]（新增高风险动作必须重新审批——留在
    /// `Ready`/`Running` 就是「利用动态规划绕过原有审批边界」，§10.4 末句禁止）。
    #[must_use]
    pub fn revised(&self, reason: impl Into<String>) -> TaskPlan {
        TaskPlan {
            id: format!("{}#{}", self.id, self.revision + 1),
            context: self.context.clone(),
            status: PlanStatus::Planning,
            revision: self.revision + 1,
            supersedes: Some(self.id.clone()),
            change_reason: Some(reason.into()),
            ..self.clone()
        }
    }
}

/// Agent 会话（JPA-01-013 §9 上下文 + §22 状态模型的持有者）。
///
/// 与 `diagnostic_session` 的关系（**D-307** 复用裁定）：调查类会话的**落库**走
/// 既有 `diagnostic_session` 表，本类型是运行期内存对象，不为它开第二张表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    /// 会话 ID
    pub id: String,
    /// 会话目标（用户请求的结构化表述）
    pub objective: String,
    /// 结构化意图（§8 八类，可多选：「一个请求可以包含多个意图」）
    pub intents: Vec<IntentCategory>,
    /// 上下文
    pub context: AgentContext,
    /// 当前计划
    pub plan: Option<TaskPlan>,
    /// 会话状态（§22.1）
    pub status: PlanStatus,
    /// Agent 申请的自主等级
    pub requested_autonomy: AutonomyLevel,
    /// 平台已授予的自主等级——**永远不小于申请值才有意义**，且只能由平台侧写入
    /// （O9：Agent 不得自升等级；本字段在 domain 内不可变，授予走
    /// [`AgentSession::grant_autonomy`]）
    pub granted_autonomy: AutonomyLevel,
    /// 会话开始时间
    pub started_at: Timestamp,
    /// 最近更新时间
    pub updated_at: Timestamp,
}

impl AgentSession {
    /// 新建会话：初态 [`PlanStatus::Created`]，授予等级初值
    /// [`AutonomyLevel::A0`]（只读解释），申请等级同为 A0。
    #[must_use]
    pub fn new(id: impl Into<String>, objective: impl Into<String>, at: Timestamp) -> Self {
        Self {
            id: id.into(),
            objective: objective.into(),
            intents: Vec::new(),
            context: AgentContext::new(),
            plan: None,
            status: PlanStatus::Created,
            requested_autonomy: AutonomyLevel::A0,
            granted_autonomy: AutonomyLevel::A0,
            started_at: at.clone(),
            updated_at: at,
        }
    }

    /// 平台侧授予等级：只接受**不降级**的授予（降等级走新会话，不改写历史），
    /// 返回是否实际生效。Agent 侧调用它没有意义也没有禁止——禁止住在
    /// `agent-core::guard` 的闸门与 `no_...` 守护用例里（O9/O10）。
    pub fn grant_autonomy(&mut self, level: AutonomyLevel, at: Timestamp) -> bool {
        if level.rank() < self.granted_autonomy.rank() {
            return false;
        }
        self.granted_autonomy = level;
        self.updated_at = at;
        true
    }

    /// 状态转移（§22.2）：非法转移返回 `false` 且不改动任何字段。
    pub fn transition_to(&mut self, next: PlanStatus, at: Timestamp) -> bool {
        if !self.status.can_transition_to(next) {
            return false;
        }
        self.status = next;
        self.updated_at = at;
        true
    }

    /// Agent 申请更高自主等级：只记录申请值，**授予值不动**（O9）。
    pub fn request_autonomy(&mut self, level: AutonomyLevel) {
        self.requested_autonomy = level;
    }

    /// 申请是否已被授予（未授予时高风险步骤只能产出审批请求）。
    #[must_use]
    pub fn autonomy_granted_as_requested(&self) -> bool {
        self.granted_autonomy.rank() >= self.requested_autonomy.rank()
    }

    /// 是否已进入终态。
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 六类落库对象的列清单不得与通用列重名：`migration.rs` 的
    /// `duplicate_column` 在建库期也会拦，这里在 domain 侧提前报出准确名字。
    #[test]
    fn column_names_never_clash_with_the_common_columns() {
        const COMMON: [&str; 8] = [
            "id",
            "workspace_id",
            "created_at",
            "updated_at",
            "status",
            "version",
            "schema_version",
            "metadata_json",
        ];
        let all: Vec<&[&'static str]> = vec![
            &SkillDefinition::COLUMN_NAMES,
            &SkillVersion::COLUMN_NAMES,
            &CapabilityDefinition::COLUMN_NAMES,
            &CapabilityExecution::COLUMN_NAMES,
            &SkillExecution::COLUMN_NAMES,
        ];
        for names in all {
            for name in names {
                assert!(
                    !COMMON.contains(name),
                    "列 {name} 与通用列重名（D-271：语义版本走 skill_version/capability_version）"
                );
            }
        }
    }

    /// 派生 ID 稳定且可分：同一 Skill 的不同版本必须得到不同行 ID。
    #[test]
    fn skill_version_derived_id_separates_versions() {
        let a = SkillVersion::derived_id("jpa.gc-analysis", "1.0.0");
        let b = SkillVersion::derived_id("jpa.gc-analysis", "1.1.0");
        assert_ne!(a, b);
        assert_eq!(SkillVersion::derived_id("jpa.gc-analysis", "1.0.0"), a);
    }

    /// serde 往返（落库 JSON 通道的最小保证）。
    #[test]
    fn entities_round_trip_through_serde() {
        let skill = SkillDefinition {
            id: "jpa.gc-analysis".into(),
            name: "GC Analysis".into(),
            description: "Analyze GC events".into(),
            category: "diagnosis".into(),
            risk_level: "L1".into(),
            min_product_version: "2.0.0".into(),
            audit_enabled: true,
        };
        let raw = serde_json::to_string(&skill).unwrap();
        let back: SkillDefinition = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, skill);

        let execution = SkillExecution {
            id: "se-1".into(),
            skill_id: "jpa.gc-analysis".into(),
            skill_version: "1.0.0".into(),
            request_id: "req-1".into(),
            session_id: Some("sess-1".into()),
            stage: SkillExecution::STAGES[3].to_string(),
            status: "COMPLETED".into(),
            error_code: None,
            started_at: Some(1_700_000_000_000),
            finished_at: Some(1_700_000_005_000),
        };
        let raw = serde_json::to_string(&execution).unwrap();
        let back: SkillExecution = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, execution);
    }

    /// 生命周期六步顺序是 §10 原文顺序，router 的校验以本顺序为准。
    #[test]
    fn invocation_stages_are_the_six_s10_steps_in_order() {
        assert_eq!(
            SkillExecution::STAGES,
            [
                "validate",
                "route",
                "permission",
                "execute",
                "normalize",
                "audit"
            ]
        );
    }

    // —— Stage 2：上下文 / 意图 / 自主等级 / 计划与状态 ——

    /// 构造一条事实的简写（测试专用，避免六处重复字面量掩盖真实断言）。
    fn fact(slot: ContextSlot, key: &str, trust: ContextTrust) -> ContextFact {
        ContextFact {
            slot,
            key: key.to_string(),
            value: format!("{key}-value"),
            trust,
            origin: None,
        }
    }

    /// §9.3 五分法的两把闸：只有被证实的两档能驱动高风险动作，继承档必须复核。
    #[test]
    fn context_trust_gates_high_risk_and_inheritance() {
        assert_eq!(ContextTrust::ALL.len(), 5);
        assert_eq!(ContextTrust::SPEC_TAGS.len(), 5);
        let drives: Vec<&str> = ContextTrust::ALL
            .iter()
            .filter(|trust| trust.may_drive_high_risk_action())
            .map(|trust| trust.label())
            .collect();
        assert_eq!(
            ContextTrust::ALL
                .iter()
                .filter(|trust| !trust.may_drive_high_risk_action())
                .count(),
            3,
            "推断/未确认/继承三档都不得独自驱动高风险动作"
        );
        assert_eq!(drives, vec!["USER_PROVIDED", "PLATFORM_QUERIED"]);
        // 只有 Inherited 触发「继承时复核」这一条 §9.3 末句的义务。
        let revalidate: Vec<ContextTrust> = ContextTrust::ALL
            .iter()
            .copied()
            .filter(|trust| trust.needs_revalidation())
            .collect();
        assert_eq!(revalidate, vec![ContextTrust::Inherited]);
    }

    /// §9.2 的纪律是「缺失 → 询问或说明限制，而不是自行构造数据」：本层能给的
    /// 只有**缺失清单**，没有任何补默认值的 API；未知任务名判 `None` 而不是空表。
    #[test]
    fn agent_context_reports_missing_and_keeps_history() {
        // 六行检查表逐行可用，且每行的投影标签都在六类之内。
        assert_eq!(REQUIRED_CONTEXT.len(), 6);
        for (task, required) in REQUIRED_CONTEXT {
            assert_eq!(
                required_context_for(task).map(|r| r.len()),
                Some(required.len())
            );
            for (slot, _) in required {
                assert!(
                    ContextSlot::from_label(slot).is_some(),
                    "检查表里的投影标签 {slot} 不在 §9.1 六类之内"
                );
            }
        }
        assert!(required_context_for("不存在的任务").is_none());

        let mut ctx = AgentContext::new();
        assert!(ctx.is_empty());
        assert_eq!(
            ctx.missing_for("gc-analysis"),
            Some(vec![("analysis", "gc_data")]),
            "空上下文必须报出全部必需项，而不是静默通过"
        );
        assert!(!ctx.is_complete_for("gc-analysis"));

        ctx.insert(fact(
            ContextSlot::Analysis,
            "gc_data",
            ContextTrust::PlatformQueried,
        ));
        assert!(ctx.is_complete_for("gc-analysis"));

        // 变更保留历史（§13.3）：同键二次写入不抹掉第一条。
        ctx.insert(fact(
            ContextSlot::Analysis,
            "gc_data",
            ContextTrust::Inferred,
        ));
        assert_eq!(ctx.facts().len(), 2, "上下文变更必须保留历史，不得原地覆盖");
        assert_eq!(
            ctx.find(ContextSlot::Analysis, "gc_data").unwrap().trust,
            ContextTrust::Inferred,
            "当前值取最后写入"
        );
        // 推断/未确认单独成列，供展示侧与观测分离（§13.5）。
        assert_eq!(ctx.unverified().len(), 1);
        assert_eq!(ctx.projection(ContextSlot::Analysis).len(), 2);
        assert!(ctx.projection(ContextSlot::User).is_empty());
    }

    /// A0~A4 的闸门单调：Agent 自称上限 A1，A2 起要平台检查，A3/A4 要审批。
    #[test]
    fn autonomy_levels_gate_platform_checks_and_approval() {
        assert_eq!(AutonomyLevel::ALL.len(), 5);
        assert_eq!(AutonomyLevel::AGENT_SELF_CEILING, AutonomyLevel::A1);
        for level in AutonomyLevel::ALL {
            assert_eq!(
                level.requires_platform_gate(),
                level.rank() >= 2,
                "{level:?}"
            );
            assert_eq!(level.requires_approval(), level.rank() >= 3, "{level:?}");
            assert!(
                level.rank() <= AutonomyLevel::AGENT_SELF_CEILING.rank()
                    || level.requires_platform_gate(),
                "{level:?} 超过自称上限却没有平台闸门，等于给了 Agent 自升的通道"
            );
        }
        assert_eq!(AutonomyLevel::from_label("A4"), Some(AutonomyLevel::A4));
        assert_eq!(AutonomyLevel::from_label("A5"), None);
        // 序与 rank 一致，闸门比较靠 Ord。
        assert!(AutonomyLevel::A4 > AutonomyLevel::A2);
    }

    /// §8 八类意图是封闭词表：自然语言问句**不是**标签（O3 的类型面证据——本层
    /// 只有 `from_label`，没有任何解析入口，所以中文问句必然解析失败）。
    #[test]
    fn intent_categories_are_the_eight_registered_labels_only() {
        assert_eq!(IntentCategory::ALL.len(), 8);
        assert_eq!(IntentCategory::SPEC_TAGS.len(), 8);
        for intent in IntentCategory::ALL {
            assert_eq!(IntentCategory::from_label(intent.label()), Some(intent));
        }
        for question in [
            "为什么发生 Full GC？",
            "当前堆内存使用多少？",
            "分析这份 JFR 文件",
        ] {
            assert!(
                IntentCategory::from_label(question).is_none(),
                "自由文本 {question} 被当成了意图标签，说明本层长出了自然语言入口"
            );
        }
        // 只有「执行动作」触达目标 JVM（§8 末句禁止把分析扩大为主动诊断）。
        let touching: Vec<&str> = IntentCategory::ALL
            .iter()
            .filter(|intent| intent.touches_target())
            .map(|intent| intent.label())
            .collect();
        assert_eq!(touching, vec!["EXECUTE_ACTION"]);
    }

    /// §22.2 的边集逐条照抄：十二条状态的出边总数恰好 16，四个终态无出边。
    #[test]
    fn plan_status_transitions_are_the_s22_2_edge_set_exactly() {
        assert_eq!(PlanStatus::ALL.len(), 12);
        assert_eq!(PlanStatus::SPEC_TAGS.len(), 12);
        let total: usize = PlanStatus::ALL
            .iter()
            .map(|status| status.allowed_next().len())
            .sum();
        assert_eq!(
            total, 15,
            "§22.2 的状态图给出 15 条状态间转移边（另有四条连到 [*]），\n             多一条边就是给「绕过审批」开门"
        );
        for status in PlanStatus::ALL {
            assert_eq!(
                status.is_terminal(),
                status.allowed_next().is_empty(),
                "{status:?} 的终态判定与出边集合不一致"
            );
            assert!(
                !status.allowed_next().contains(&status),
                "{status:?} 不得自环：§22.2 没有自环边"
            );
        }
        // 三条「看着合理但规范没给」的边必须判否。
        assert!(!PlanStatus::Running.can_transition_to(PlanStatus::ApprovalPending));
        assert!(!PlanStatus::Created.can_transition_to(PlanStatus::Running));
        assert!(!PlanStatus::Completed.can_transition_to(PlanStatus::Planning));
        // 而 BLOCKED → PLANNING（重走规划）在。
        assert!(PlanStatus::Blocked.can_transition_to(PlanStatus::Planning));
    }

    /// 拓扑序必须确定、全序，且环/悬挂依赖显式失败（不给「随便排一个」的余地）。
    fn sample_plan() -> TaskPlan {
        let step = |id: &str, deps: &[&str], autonomy: AutonomyLevel, approval: bool| PlanStep {
            id: id.to_string(),
            objective: format!("step {id}"),
            capability_id: Some(format!("cap.{id}")),
            depends_on: deps.iter().map(|dep| (*dep).to_string()).collect(),
            requires_online_collection: autonomy.requires_platform_gate(),
            autonomy_required: autonomy,
            risk_level: "L2".to_string(),
            needs_approval: approval,
        };
        TaskPlan {
            id: "plan-1".to_string(),
            objective: "定位响应时间上升".to_string(),
            scope: "order-service / 2026-11-22".to_string(),
            context: AgentContext::new(),
            steps: vec![
                step("collect", &[], AutonomyLevel::A2, false),
                step("cpu", &["collect"], AutonomyLevel::A1, false),
                step("gc", &["collect"], AutonomyLevel::A1, false),
                step("correlate", &["cpu", "gc"], AutonomyLevel::A3, true),
                step("report", &["correlate"], AutonomyLevel::A0, false),
            ],
            required_capabilities: vec!["profile.cpu".to_string(), "analysis.gc".to_string()],
            required_data: vec!["dataset-001".to_string()],
            permission_requirements: vec!["jfr:collect".to_string()],
            resource_budget: ResourceBudget {
                timeout_seconds: 120,
                max_memory_bytes: Some(512 * 1024 * 1024),
                max_output_bytes: Some(10_000),
            },
            risk_level: "L2".to_string(),
            acceptance_criteria: vec!["给出可复核的主因".to_string()],
            status: PlanStatus::Planning,
            revision: 0,
            supersedes: None,
            change_reason: None,
        }
    }

    #[test]
    fn task_plan_execution_order_is_total_and_deterministic() {
        let plan = sample_plan();
        let first = plan.execution_order().expect("菱形依赖应当排出全序");
        assert_eq!(first.len(), plan.steps.len(), "全序必须覆盖每一步");
        assert_eq!(
            first,
            vec!["collect", "cpu", "gc", "correlate", "report"],
            "同层并列按步骤 ID 字典序：cpu 在 gc 之前"
        );
        for _ in 0..8 {
            assert_eq!(
                plan.execution_order(),
                Some(first.clone()),
                "重复求解必须同序"
            );
        }
        // 位置约束：依赖者一定在被依赖者之后。
        let position = |id: &str| first.iter().position(|step| step == id).unwrap();
        for (step, dep) in plan.declared_dependencies() {
            assert!(position(dep) < position(step), "{step} 排在依赖 {dep} 之前");
        }

        // 环 → None（而不是给一个任意顺序）。
        let mut cyclic = sample_plan();
        cyclic.steps[0].depends_on.push("report".to_string());
        assert_eq!(cyclic.execution_order(), None, "含环的计划必须规划失败");

        // 悬挂依赖 → None；重复 ID → None。
        let mut dangling = sample_plan();
        dangling.steps[1].depends_on.push("nope".to_string());
        assert_eq!(dangling.execution_order(), None);
        assert!(!dangling.unresolved_dependencies().is_empty());
        let mut duplicated = sample_plan();
        duplicated.steps[1].id = "collect".to_string();
        assert_eq!(duplicated.execution_order(), None);
        assert_eq!(duplicated.duplicated_step_ids(), vec!["collect"]);
    }

    /// §10.3 十二项必须各有落点，且「Dependencies」只有一处真相：序列化出来的
    /// 计划对象里**不存在**顶层 `dependencies` 键。
    #[test]
    fn task_plan_has_one_dependency_owner_and_the_twelve_spec_fields() {
        let plan = sample_plan();
        let raw = serde_json::to_string(&plan).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let object = value.as_object().expect("计划序列化成对象");
        // 12 项规范字段 + 状态 + §10.4 三件（revision / supersedes / change_reason）。
        assert_eq!(object.len(), 15, "字段集变化必须同步规范条款说明");
        assert!(
            !object.contains_key("dependencies"),
            "依赖只能住在 PlanStep::depends_on，第二处边表会造成双真相"
        );
        for field in [
            "id",
            "objective",
            "scope",
            "context",
            "steps",
            "required_capabilities",
            "required_data",
            "permission_requirements",
            "resource_budget",
            "risk_level",
            "acceptance_criteria",
        ] {
            assert!(object.contains_key(field), "§10.3 字段 {field} 没有落点");
        }
        // Dependencies 的落点在步骤里，且边数与声明一致。
        let edge_count = plan
            .steps
            .iter()
            .map(|step| step.depends_on.len())
            .sum::<usize>();
        assert_eq!(plan.declared_dependencies().len(), edge_count);
        assert_eq!(edge_count, 5);
        // 审批与在线采集是步骤级事实的聚合（O9 / §10.2 第 6 条）。
        assert!(plan.requires_approval(), "A3 步骤必须让计划需要审批");
        assert!(plan.requires_online_collection());
    }

    /// 预算比较逐维度报名，且平台上限之内的预算判通过。
    #[test]
    fn resource_budget_reports_every_exceeded_dimension() {
        let ceiling = ResourceBudget {
            timeout_seconds: 300,
            max_memory_bytes: Some(1_024),
            max_output_bytes: Some(100),
        };
        assert!(ResourceBudget {
            timeout_seconds: 300,
            ..Default::default()
        }
        .within(&ceiling));
        let over = ResourceBudget {
            timeout_seconds: 600,
            max_memory_bytes: Some(4_096),
            max_output_bytes: None,
        };
        assert_eq!(
            over.exceeded_dimensions(&ceiling),
            vec!["timeout_seconds", "max_memory_bytes"],
            "超项顺序必须稳定可审计，且 None（不设限）不算超"
        );
        assert!(!over.within(&ceiling));
    }

    /// §10.4 动态调整：原始计划不动，新计划带原因、指回旧版并退回规划态重走审批。
    #[test]
    fn revising_a_plan_keeps_the_original_and_reopens_planning() {
        let original = TaskPlan {
            status: PlanStatus::Running,
            ..sample_plan()
        };
        let revised = original.revised("中间结果显示 GC 压力才是主因，追加 heap 分析");
        assert_eq!(original.status, PlanStatus::Running, "原始计划不得被改写");
        assert_eq!(original.revision, 0);
        assert_eq!(revised.revision, 1);
        assert_eq!(revised.supersedes.as_deref(), Some("plan-1"));
        assert_eq!(revised.status, PlanStatus::Planning, "改版必须重走审批边界");
        assert!(revised.change_reason.is_some(), "§10.4 要求记录变更原因");
        assert_ne!(revised.id, original.id);
        assert_eq!(revised.steps.len(), original.steps.len());
    }

    /// 会话侧的 O9 可执行形式：申请只改申请值，授予不得降级，非法转移不改状态。
    #[test]
    fn session_records_requests_but_only_the_platform_grants() {
        let start = Timestamp::from_unix_millis(1_700_000_000_000);
        let mut session = AgentSession::new("sess-1", "为什么接口响应变慢", start.clone());
        assert_eq!(session.status, PlanStatus::Created);
        assert_eq!(session.granted_autonomy, AutonomyLevel::A0);
        assert!(
            session.autonomy_granted_as_requested(),
            "初建时申请=授予=A0"
        );

        // 申请 A4：授予值一律不动，且「申请未被满足」必须可判定。
        session.request_autonomy(AutonomyLevel::A4);
        assert_eq!(session.requested_autonomy, AutonomyLevel::A4);
        assert_eq!(
            session.granted_autonomy,
            AutonomyLevel::A0,
            "申请不等于授予"
        );
        assert!(!session.autonomy_granted_as_requested());

        // 平台授予：可升不可降。
        let later = Timestamp::from_unix_millis(1_700_000_010_000);
        assert!(session.grant_autonomy(AutonomyLevel::A2, later.clone()));
        assert_eq!(session.granted_autonomy, AutonomyLevel::A2);
        assert!(!session.grant_autonomy(AutonomyLevel::A0, later.clone()));
        assert_eq!(
            session.granted_autonomy,
            AutonomyLevel::A2,
            "降级授予被拒：撤回权限走新会话，不改写已有会话的历史"
        );
        assert_eq!(session.updated_at, later);

        // 状态推进走 §22.2 边集：非法转移返回 false 且不改状态。
        assert!(!session.transition_to(PlanStatus::Completed, later.clone()));
        assert_eq!(session.status, PlanStatus::Created);
        assert!(session.transition_to(PlanStatus::Planning, later.clone()));
        assert_eq!(session.status, PlanStatus::Planning);
        assert!(!session.is_terminal());
    }

    /// Stage 2 对象的 serde 往返（会话 = 上下文 + 计划的完整嵌套），并核对标签
    /// 形态是 SCREAMING_SNAKE_CASE：落 JSON 的标签一旦改名，历史会话全部失效。
    #[test]
    fn stage_two_objects_round_trip_through_serde() {
        let mut ctx = AgentContext::new();
        ctx.insert(fact(
            ContextSlot::Target,
            "jvm_instance",
            ContextTrust::PlatformQueried,
        ));
        ctx.insert(fact(
            ContextSlot::Analysis,
            "time_window",
            ContextTrust::Inherited,
        ));
        let mut session = AgentSession::new(
            "sess-2",
            "比较两个版本的 CPU Profile",
            Timestamp::from_unix_millis(1_700_000_000_000),
        );
        session.intents = vec![IntentCategory::Compare, IntentCategory::Report];
        session.context = ctx.clone();
        let plan = sample_plan();
        session.plan = Some(plan.clone());

        let raw = serde_json::to_string(&session).unwrap();
        let back: AgentSession = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, session, "会话嵌套必须完整往返");
        assert!(
            raw.contains("\"PLATFORM_QUERIED\"") && raw.contains("\"PLANNING\""),
            "{raw}"
        );

        let ctx_raw = serde_json::to_string(&session.context).unwrap();
        let ctx_back: AgentContext = serde_json::from_str(&ctx_raw).unwrap();
        assert_eq!(ctx_back, session.context);
        let plan_raw = serde_json::to_string(&plan).unwrap();
        let plan_back: TaskPlan = serde_json::from_str(&plan_raw).unwrap();
        assert_eq!(plan_back.execution_order(), plan.execution_order());
    }
}
