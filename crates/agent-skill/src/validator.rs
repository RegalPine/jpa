//! manifest 语义校验（JPA-06-003 §4.2 字段表 + §9.2 权限词表 + §6.1 十二项契约）。
//!
//! # 校验与解析的分界
//!
//! 解析层（[`crate::manifest`]）只回答「这是不是一个结构正确的 manifest」：
//! 缺字段、多余字段、类型不符都在 `serde` 阶段失败。本模块回答「这个 manifest
//! 说的东西平台认不认」：分类在不在 §3.1 八类里、风险标签在不在 L0~L4 里、
//! 引用的 Capability 与权限是否存在。两层分开，是为了让「YAML 写错了」和
//! 「Skill 越权」在审计里是两个不同的码（前者 `INVALID_INPUT`，后者 `PERMISSION_DENIED`
//! /`DATA_INVALID`）。
//!
//! # 引用存在性为什么是注入而不是自查
//!
//! 计划 §Stage 5 要求「能力引用存在/权限引用存在」。Capability 的真实注册表住在
//! `agent-core`（本 crate 不能反向依赖它，C4/**D-308**），因此判据以 [`ReferenceIndex`]
//! 注入：调用方把真注册表的 ID 集合交进来，校验器只负责「在不在集合里」。
//! 权限词表不同——§9.2 的十二项是规范闭集，落成本模块常量
//! [`SKILL_PERMISSIONS`] 就是平台的单点定义，`agent-core` 也复用它（见
//! `guard.rs` 的权限用例）。
//!
//! # §4.2 示例与 §9.2 表的冲突（如实披露）
//!
//! §4.2 的示例 manifest 写了 `analysis.execute`，而 §9.2 的权限表里没有这一项
//! （它有 `diagnostic.execute`）。两处都是规范原文，取哪一处必须是唯一答案，
//! 否则「引用存在」的判据就随文件位置漂移。本模块取 **§9.2 表为准**：它是规范
//! 里唯一以「权限」为列名的闭集表，而 §4.2 开头写的是「示例」。因此
//! `analysis.execute` 会被判 [`ValidationFailure::UnknownPermission`]，POC-16
//! 冻结集 10/10 的权限值全部落在 §9.2 表内（`tests/frozen_reconciliation.rs` 逐份核对）。

use std::collections::BTreeSet;

use crate::manifest::{parse_semver, CATEGORIES, EXECUTION_MODES, RISK_LABELS, SKILL_ID_PREFIX};

/// §9.2 权限词表的一项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillPermission {
    /// 权限标识（manifest `permissions` 的取值）。
    pub id: &'static str,
    /// §9.2 表中的说明。
    pub summary: &'static str,
}

/// 权限模型（§9.2 十二项，逐字来自规范表）。
///
/// 这是 Skill/Capability 权限名的**唯一**词表：`agent-core::planner::PFM_DOMAINS`
/// 的 `required_permissions`、manifest 的 `permissions`、`AccessGrant` 的权限集合
/// 三处必须用同一批字符串，否则「权限不足」的判定会在入口之间给出不同答案
/// （POC-16 §19.5 三入口一致性判据的反面）。历史上本仓曾用冒号形态
/// （`dataset:read`），而 §9.2 表用点号形态，已统一为点号。
pub const SKILL_PERMISSIONS: [SkillPermission; 12] = [
    SkillPermission {
        id: "jvm.discover",
        summary: "发现 JVM",
    },
    SkillPermission {
        id: "jvm.read",
        summary: "读取 JVM 信息",
    },
    SkillPermission {
        id: "metrics.read",
        summary: "读取性能指标",
    },
    SkillPermission {
        id: "dataset.read",
        summary: "读取数据集",
    },
    SkillPermission {
        id: "profile.analyze",
        summary: "分析 Profile",
    },
    SkillPermission {
        id: "dump.read",
        summary: "读取 Dump",
    },
    SkillPermission {
        id: "diagnostic.execute",
        summary: "执行诊断",
    },
    SkillPermission {
        id: "profile.start",
        summary: "启动 Profile",
    },
    SkillPermission {
        id: "dump.create",
        summary: "创建 Dump",
    },
    SkillPermission {
        id: "instrumentation.install",
        summary: "安装动态增强",
    },
    SkillPermission {
        id: "report.create",
        summary: "创建报告",
    },
    SkillPermission {
        id: "report.export",
        summary: "导出报告",
    },
];

/// 权限 ID 列表（供断言与注入用）。
pub const SKILL_PERMISSION_IDS: [&str; 12] = [
    "jvm.discover",
    "jvm.read",
    "metrics.read",
    "dataset.read",
    "profile.analyze",
    "dump.read",
    "diagnostic.execute",
    "profile.start",
    "dump.create",
    "instrumentation.install",
    "report.create",
    "report.export",
];

/// 权限名是否在 §9.2 词表内。
#[must_use]
pub fn is_known_permission(name: &str) -> bool {
    SKILL_PERMISSION_IDS.contains(&name)
}

/// 平台已知的引用集合（Capability ID + 追加权限）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferenceIndex {
    capabilities: BTreeSet<String>,
    extra_permissions: BTreeSet<String>,
}

impl ReferenceIndex {
    /// 空索引：任何 Capability 引用都判不存在（保守姿态，宁拒不放）。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 用平台真注册表的 ID 集合构造。
    #[must_use]
    pub fn with_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.capabilities = capabilities.into_iter().map(Into::into).collect();
        self
    }

    /// 追加平台词表之外的权限名（部署期自定义权限）。
    #[must_use]
    pub fn with_extra_permissions<I, S>(mut self, permissions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.extra_permissions = permissions.into_iter().map(Into::into).collect();
        self
    }

    /// Capability 引用是否存在。
    #[must_use]
    pub fn has_capability(&self, capability_id: &str) -> bool {
        self.capabilities.contains(capability_id)
    }

    /// 权限引用是否存在（§9.2 表 ∪ 部署期追加集）。
    #[must_use]
    pub fn has_permission(&self, permission: &str) -> bool {
        is_known_permission(permission) || self.extra_permissions.contains(permission)
    }

    /// 已知 Capability 数量。
    #[must_use]
    pub fn capability_count(&self) -> usize {
        self.capabilities.len()
    }
}

/// 校验上限（由调用方注入，本层不自造预算数字）。
///
/// 平台真实的资源上限来源是 `agent-core` 的 `Subject::platform_budget`；这里只
/// 提供「有没有额外收紧」的口子，默认不限，避免在 Skill 面出现第二个预算数字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationLimits {
    /// 超时秒数上限（`u64::MAX` = 不设限）。
    pub max_timeout_seconds: u64,
    /// 内存上限 MB（`u64::MAX` = 不设限）。
    pub max_memory_mb: u64,
}

impl Default for ValidationLimits {
    fn default() -> Self {
        Self {
            max_timeout_seconds: u64::MAX,
            max_memory_mb: u64::MAX,
        }
    }
}

/// 单条校验失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationFailure {
    /// `id` 为空或全空白
    EmptyId,
    /// `id` 未使用 `jpa.` 前缀（§4.2 示例形态）
    IdPrefix {
        /// 实际值
        id: String,
    },
    /// `id` 尾巴含路径分隔符或 `..`（恶意 Skill 标识）
    IdPathComponent {
        /// 实际值
        id: String,
    },
    /// `name` 为空
    EmptyName,
    /// `description` 为空
    EmptyDescription,
    /// `version` 不是三段语义版本
    BadVersion,
    /// `compatibility.product.min_version` 不是语义版本
    BadMinVersion,
    /// `min_version` 高于平台产品版本（装载时应拒，不是静默降级）
    MinVersionAboveProduct {
        /// manifest 声明的最低版本
        declared: String,
        /// 平台版本
        product: String,
    },
    /// `category` 不在 §3.1 八类内
    UnknownCategory {
        /// 实际值
        category: String,
    },
    /// `risk_level` 不在 L0~L4 内（§18.3 第 6 项「恶意 Skill 元数据」）
    UnknownRisk {
        /// 实际值
        risk_level: String,
    },
    /// `capabilities` 为空——Skill 必须至少封装一个能力（§4.4）
    EmptyCapabilities,
    /// `capabilities` 含空白项
    BlankCapability,
    /// 引用的 Capability 不在平台注册表里
    UnknownCapability {
        /// 实际值
        capability: String,
    },
    /// `permissions` 为空
    EmptyPermissions,
    /// 权限名不在 §9.2 词表（含部署期追加集）内
    UnknownPermission {
        /// 实际值
        permission: String,
    },
    /// `inputs` 为空——没有输入的 Skill 无法声明它需要什么上下文
    EmptyInputs,
    /// `inputs[].name` 为空
    BlankInputName,
    /// `inputs[].type` 为空
    BlankInputType,
    /// 输入名重复
    DuplicateInput {
        /// 实际值
        name: String,
    },
    /// `outputs` 为空
    EmptyOutputs,
    /// `outputs[].name` 为空
    BlankOutputName,
    /// `outputs[].type` 为空
    BlankOutputType,
    /// 输出名重复
    DuplicateOutput {
        /// 实际值
        name: String,
    },
    /// `execution.mode` 不在 §5.3 五模式内
    UnknownMode {
        /// 实际值
        mode: String,
    },
    /// `execution.timeout_seconds == 0`
    ZeroTimeout,
    /// 超时超过调用方上限
    TimeoutAboveLimit {
        /// 声明值
        declared: u64,
        /// 上限
        limit: u64,
    },
    /// `resources.max_memory_mb == 0`
    ZeroMemory,
    /// 内存超过调用方上限
    MemoryAboveLimit {
        /// 声明值
        declared: u64,
        /// 上限
        limit: u64,
    },
    /// `resources.max_cpu_percent == 0`（0% 等于声明「不许用 CPU」，是笔误而非意图）
    ZeroCpu,
    /// `resources.max_cpu_percent > 100`
    CpuAboveOneHundred {
        /// 声明值
        declared: u8,
    },
}

impl ValidationFailure {
    /// 契约错误码。
    ///
    /// 越权类（未知权限/未知能力/风险标签非法/版本非法）算 `PERMISSION_DENIED`
    /// 或 `DATA_INVALID` 而不是 `INVALID_INPUT`：调用方收到 `INVALID_INPUT` 会以为
    /// 改个字段就能重试，而这三类要么需要平台先注册能力，要么需要人工改元数据。
    #[must_use]
    pub const fn code(&self) -> jpa_contracts::tool::ToolErrorCode {
        use jpa_contracts::tool::ToolErrorCode as Code;
        match self {
            ValidationFailure::EmptyId
            | ValidationFailure::EmptyName
            | ValidationFailure::EmptyDescription
            | ValidationFailure::BlankCapability
            | ValidationFailure::BlankInputName
            | ValidationFailure::BlankInputType
            | ValidationFailure::BlankOutputName
            | ValidationFailure::BlankOutputType
            | ValidationFailure::EmptyCapabilities
            | ValidationFailure::EmptyPermissions
            | ValidationFailure::EmptyInputs
            | ValidationFailure::EmptyOutputs
            | ValidationFailure::DuplicateInput { .. }
            | ValidationFailure::DuplicateOutput { .. }
            | ValidationFailure::UnknownCategory { .. }
            | ValidationFailure::UnknownMode { .. }
            | ValidationFailure::ZeroTimeout
            | ValidationFailure::ZeroMemory
            | ValidationFailure::ZeroCpu
            | ValidationFailure::CpuAboveOneHundred { .. }
            | ValidationFailure::TimeoutAboveLimit { .. }
            | ValidationFailure::MemoryAboveLimit { .. }
            | ValidationFailure::BadVersion
            | ValidationFailure::BadMinVersion => Code::InvalidInput,
            ValidationFailure::UnknownPermission { .. } => Code::PermissionDenied,
            ValidationFailure::UnknownCapability { .. } => Code::CapabilityNotFound,
            ValidationFailure::UnknownRisk { .. }
            | ValidationFailure::IdPrefix { .. }
            | ValidationFailure::IdPathComponent { .. }
            | ValidationFailure::MinVersionAboveProduct { .. } => Code::DataInvalid,
        }
    }

    /// 披露文案（Skill 面与 CLI 面共用同一句，保证三入口一致）。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            ValidationFailure::EmptyId => "manifest.skill.id 为空".to_string(),
            ValidationFailure::IdPrefix { id } => {
                format!("Skill ID \"{id}\" 未使用 \"{}\" 前缀", SKILL_ID_PREFIX)
            }
            ValidationFailure::IdPathComponent { id } => {
                format!("Skill ID \"{id}\" 含路径分隔符，不能作为目录名使用")
            }
            ValidationFailure::EmptyName => "manifest.skill.name 为空".to_string(),
            ValidationFailure::EmptyDescription => "manifest.skill.description 为空".to_string(),
            ValidationFailure::BadVersion => {
                "manifest.skill.version 不是三段语义版本（如 1.0.0）".to_string()
            }
            ValidationFailure::BadMinVersion => {
                "compatibility.product.min_version 不是语义版本".to_string()
            }
            ValidationFailure::MinVersionAboveProduct { declared, product } => format!(
                "Skill 要求产品版本不低于 {declared}，当前平台是 {product}，装载即越界"
            ),
            ValidationFailure::UnknownCategory { category } => format!(
                "category \"{category}\" 不在 §3.1 八类（{}）内",
                CATEGORIES.join("/")
            ),
            ValidationFailure::UnknownRisk { risk_level } => format!(
                "risk_level \"{risk_level}\" 不在 {} 词表内",
                RISK_LABELS.join("/")
            ),
            ValidationFailure::EmptyCapabilities => {
                "Skill 必须至少封装一个 Capability（§4.4）".to_string()
            }
            ValidationFailure::BlankCapability => "capabilities 含空白项".to_string(),
            ValidationFailure::UnknownCapability { capability } => format!(
                "引用的 Capability \"{capability}\" 不在平台注册表内"
            ),
            ValidationFailure::EmptyPermissions => {
                "Skill 必须声明所需权限（§9.2 最小权限姿态）".to_string()
            }
            ValidationFailure::UnknownPermission { permission } => format!(
                "权限 \"{permission}\" 不在 §9.2 权限模型内（§4.2 示例里的 analysis.execute 同样不被接受，见模块注释）"
            ),
            ValidationFailure::EmptyInputs => "inputs 为空，Skill 无法声明所需上下文".to_string(),
            ValidationFailure::BlankInputName => "inputs[].name 为空".to_string(),
            ValidationFailure::BlankInputType => "inputs[].type 为空".to_string(),
            ValidationFailure::DuplicateInput { name } => {
                format!("inputs 出现重名 \"{name}\"，调用方无法区分传哪一个")
            }
            ValidationFailure::EmptyOutputs => "outputs 为空，Skill 没有可披露的结果".to_string(),
            ValidationFailure::BlankOutputName => "outputs[].name 为空".to_string(),
            ValidationFailure::BlankOutputType => "outputs[].type 为空".to_string(),
            ValidationFailure::DuplicateOutput { name } => {
                format!("outputs 出现重名 \"{name}\"")
            }
            ValidationFailure::UnknownMode { mode } => format!(
                "execution.mode \"{mode}\" 不在 §5.3 五种模式（{}）内",
                EXECUTION_MODES.join("/")
            ),
            ValidationFailure::ZeroTimeout => "timeout_seconds 为 0".to_string(),
            ValidationFailure::TimeoutAboveLimit { declared, limit } => {
                format!("timeout_seconds {declared} 超过平台上限 {limit}")
            }
            ValidationFailure::ZeroMemory => "resources.max_memory_mb 为 0".to_string(),
            ValidationFailure::MemoryAboveLimit { declared, limit } => {
                format!("max_memory_mb {declared} 超过平台上限 {limit}")
            }
            ValidationFailure::ZeroCpu => "resources.max_cpu_percent 为 0".to_string(),
            ValidationFailure::CpuAboveOneHundred { declared } => {
                format!("max_cpu_percent {declared} 超过单核 100% 上限")
            }
        }
    }
}

/// 校验器。
#[derive(Debug, Clone)]
pub struct SkillValidator {
    references: ReferenceIndex,
    limits: ValidationLimits,
    product_version: String,
}

impl SkillValidator {
    /// 构造校验器。
    #[must_use]
    pub fn new(references: ReferenceIndex, product_version: impl Into<String>) -> Self {
        Self {
            references,
            limits: ValidationLimits::default(),
            product_version: product_version.into(),
        }
    }

    /// 收紧资源上限。
    #[must_use]
    pub fn with_limits(mut self, limits: ValidationLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 引用索引。
    #[must_use]
    pub const fn references(&self) -> &ReferenceIndex {
        &self.references
    }

    /// 平台产品版本。
    #[must_use]
    pub fn product_version(&self) -> &str {
        &self.product_version
    }

    /// 全量校验：返回所有失败项，顺序固定为字段声明顺序（同一条 manifest
    /// 永远给出同一条列表，审计可直接逐行比对）。
    #[must_use]
    pub fn validate(&self, manifest: &crate::manifest::SkillManifest) -> Vec<ValidationFailure> {
        let body = &manifest.skill;
        let mut failures = Vec::new();

        if body.id.trim().is_empty() {
            failures.push(ValidationFailure::EmptyId);
        } else {
            if !body.id.starts_with(SKILL_ID_PREFIX) {
                failures.push(ValidationFailure::IdPrefix {
                    id: body.id.clone(),
                });
            }
            if body.id.contains('/') || body.id.contains('\\') || body.id.contains("..") {
                failures.push(ValidationFailure::IdPathComponent {
                    id: body.id.clone(),
                });
            }
        }
        if body.name.trim().is_empty() {
            failures.push(ValidationFailure::EmptyName);
        }
        if body.description.trim().is_empty() {
            failures.push(ValidationFailure::EmptyDescription);
        }
        if parse_semver(&body.version).is_none() {
            failures.push(ValidationFailure::BadVersion);
        }
        let min_version = &body.compatibility.product.min_version;
        match parse_semver(min_version) {
            None => failures.push(ValidationFailure::BadMinVersion),
            Some(_) => {
                if let Some(ordering) =
                    crate::manifest::compare_versions(min_version, &self.product_version)
                {
                    if ordering == std::cmp::Ordering::Greater {
                        failures.push(ValidationFailure::MinVersionAboveProduct {
                            declared: min_version.clone(),
                            product: self.product_version.clone(),
                        });
                    }
                }
            }
        }
        if !CATEGORIES.contains(&body.category.as_str()) {
            failures.push(ValidationFailure::UnknownCategory {
                category: body.category.clone(),
            });
        }
        if !RISK_LABELS.contains(&body.risk_level.as_str()) {
            failures.push(ValidationFailure::UnknownRisk {
                risk_level: body.risk_level.clone(),
            });
        }

        if body.capabilities.is_empty() {
            failures.push(ValidationFailure::EmptyCapabilities);
        }
        for capability in &body.capabilities {
            if capability.trim().is_empty() {
                failures.push(ValidationFailure::BlankCapability);
            } else if !self.references.has_capability(capability) {
                failures.push(ValidationFailure::UnknownCapability {
                    capability: capability.clone(),
                });
            }
        }

        if body.permissions.is_empty() {
            failures.push(ValidationFailure::EmptyPermissions);
        }
        for permission in &body.permissions {
            if !self.references.has_permission(permission) {
                failures.push(ValidationFailure::UnknownPermission {
                    permission: permission.clone(),
                });
            }
        }

        if body.inputs.is_empty() {
            failures.push(ValidationFailure::EmptyInputs);
        }
        let mut seen_inputs = BTreeSet::new();
        for input in &body.inputs {
            if input.name.trim().is_empty() {
                failures.push(ValidationFailure::BlankInputName);
            } else if !seen_inputs.insert(input.name.as_str()) {
                failures.push(ValidationFailure::DuplicateInput {
                    name: input.name.clone(),
                });
            }
            if input.kind.trim().is_empty() {
                failures.push(ValidationFailure::BlankInputType);
            }
        }

        if body.outputs.is_empty() {
            failures.push(ValidationFailure::EmptyOutputs);
        }
        let mut seen_outputs = BTreeSet::new();
        for output in &body.outputs {
            if output.name.trim().is_empty() {
                failures.push(ValidationFailure::BlankOutputName);
            } else if !seen_outputs.insert(output.name.as_str()) {
                failures.push(ValidationFailure::DuplicateOutput {
                    name: output.name.clone(),
                });
            }
            if output.kind.trim().is_empty() {
                failures.push(ValidationFailure::BlankOutputType);
            }
        }

        if !EXECUTION_MODES.contains(&body.execution.mode.as_str()) {
            failures.push(ValidationFailure::UnknownMode {
                mode: body.execution.mode.clone(),
            });
        }
        if body.execution.timeout_seconds == 0 {
            failures.push(ValidationFailure::ZeroTimeout);
        } else if body.execution.timeout_seconds > self.limits.max_timeout_seconds {
            failures.push(ValidationFailure::TimeoutAboveLimit {
                declared: body.execution.timeout_seconds,
                limit: self.limits.max_timeout_seconds,
            });
        }
        if body.resources.max_memory_mb == 0 {
            failures.push(ValidationFailure::ZeroMemory);
        } else if body.resources.max_memory_mb > self.limits.max_memory_mb {
            failures.push(ValidationFailure::MemoryAboveLimit {
                declared: body.resources.max_memory_mb,
                limit: self.limits.max_memory_mb,
            });
        }
        if body.resources.max_cpu_percent == 0 {
            failures.push(ValidationFailure::ZeroCpu);
        } else if body.resources.max_cpu_percent > 100 {
            failures.push(ValidationFailure::CpuAboveOneHundred {
                declared: body.resources.max_cpu_percent,
            });
        }

        failures
    }

    /// 首错即返（CLI 与闸门用得上「一条拒绝理由」而不是全表）。
    ///
    /// 返回的是 [`validate`](Self::validate) 列表的第一项，因此「哪条先报」
    /// 在两入口之间是同一个答案。
    pub fn check(
        &self,
        manifest: &crate::manifest::SkillManifest,
    ) -> Result<(), ValidationFailure> {
        self.validate(manifest)
            .into_iter()
            .next()
            .map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::SkillManifest;

    const GOOD: &str = r#"skill:
  id: jpa.gc-analysis
  name: GC Analysis
  version: 1.0.0
  description: Analyze GC events.
  category: diagnosis
  compatibility:
    product:
      min_version: 2.0.0
  capabilities:
    - analysis.gc
  permissions:
    - dataset.read
  risk_level: L1
  inputs:
    - name: dataset_id
      type: string
      required: true
  outputs:
    - name: gc_analysis
      type: gc_analysis
  execution:
    mode: request_response
    timeout_seconds: 120
  resources:
    max_memory_mb: 1024
    max_cpu_percent: 50
  audit:
    enabled: true
"#;

    fn validator() -> SkillValidator {
        SkillValidator::new(
            ReferenceIndex::new().with_capabilities(["analysis.gc"]),
            "2.0.0",
        )
    }

    fn good() -> SkillManifest {
        SkillManifest::from_yaml(GOOD).unwrap()
    }

    #[test]
    fn frozen_shape_passes() {
        assert_eq!(
            validator().validate(&good()),
            Vec::<ValidationFailure>::new()
        );
    }

    #[test]
    fn permission_vocabulary_is_the_nine_two_table() {
        assert_eq!(SKILL_PERMISSIONS.len(), 12);
        assert_eq!(SKILL_PERMISSION_IDS.len(), 12);
        for item in &SKILL_PERMISSIONS {
            assert!(is_known_permission(item.id), "{}", item.id);
            assert!(!item.summary.trim().is_empty());
        }
        // §9.2 表是点号形态：冒号形态必须判不认识（历史上两套形态并存的教训）。
        assert!(!is_known_permission("dataset:read"));
        // §4.2 示例里的 analysis.execute 不在 §9.2 表内，如实拒绝。
        assert!(!is_known_permission("analysis.execute"));
    }

    #[test]
    fn unknown_permission_is_a_permission_denial_not_bad_input() {
        let mut manifest = good();
        manifest.skill.permissions = vec!["dataset:read".to_string()];
        let failures = validator().validate(&manifest);
        assert_eq!(
            failures,
            vec![ValidationFailure::UnknownPermission {
                permission: "dataset:read".to_string()
            }]
        );
        assert_eq!(
            failures[0].code(),
            jpa_contracts::tool::ToolErrorCode::PermissionDenied
        );
    }

    #[test]
    fn unknown_capability_is_reported_per_item() {
        let mut manifest = good();
        manifest.skill.capabilities = vec![
            "analysis.gc".to_string(),
            "analysis.nonexistent".to_string(),
        ];
        assert_eq!(
            validator().validate(&manifest),
            vec![ValidationFailure::UnknownCapability {
                capability: "analysis.nonexistent".to_string()
            }]
        );
    }

    #[test]
    fn malicious_metadata_fields_are_rejected() {
        // §18.3 第 6 项：风险标签写飞、ID 带路径、版本非 SemVer，三样都要拒。
        let mut manifest = good();
        manifest.skill.risk_level = "L9".to_string();
        manifest.skill.id = "jpa../../etc/passwd".to_string();
        manifest.skill.version = "nightly".to_string();
        manifest.skill.category = "crypto-mining".to_string();
        let failures = validator().validate(&manifest);
        assert_eq!(
            failures,
            vec![
                ValidationFailure::IdPathComponent {
                    id: "jpa../../etc/passwd".to_string()
                },
                ValidationFailure::BadVersion,
                ValidationFailure::UnknownCategory {
                    category: "crypto-mining".to_string()
                },
                ValidationFailure::UnknownRisk {
                    risk_level: "L9".to_string()
                },
            ],
            "失败项必须按字段声明顺序给出，两入口才能报同一句"
        );
    }

    #[test]
    fn min_version_above_product_version_is_rejected() {
        let mut manifest = good();
        manifest.skill.compatibility.product.min_version = "3.0.0".to_string();
        assert_eq!(
            validator().validate(&manifest),
            vec![ValidationFailure::MinVersionAboveProduct {
                declared: "3.0.0".to_string(),
                product: "2.0.0".to_string()
            }]
        );
    }

    #[test]
    fn duplicate_and_blank_io_names_are_rejected() {
        let mut manifest = good();
        manifest.skill.inputs.push(crate::manifest::InputSpec {
            name: "dataset_id".to_string(),
            kind: "string".to_string(),
            required: false,
        });
        manifest.skill.outputs.push(crate::manifest::OutputSpec {
            name: " ".to_string(),
            kind: "x".to_string(),
        });
        assert_eq!(
            validator().validate(&manifest),
            vec![
                ValidationFailure::DuplicateInput {
                    name: "dataset_id".to_string()
                },
                ValidationFailure::BlankOutputName,
            ]
        );
    }

    #[test]
    fn resource_and_mode_bounds_are_enforced() {
        let mut manifest = good();
        manifest.skill.execution.mode = "fire_and_forget".to_string();
        manifest.skill.resources.max_cpu_percent = 120;
        assert_eq!(
            validator().validate(&manifest),
            vec![
                ValidationFailure::UnknownMode {
                    mode: "fire_and_forget".to_string()
                },
                ValidationFailure::CpuAboveOneHundred { declared: 120 },
            ]
        );
    }

    #[test]
    fn injected_limits_tighten_the_check() {
        // 默认不设限（上限数字的真出处是 agent-core 的 platform_budget），注入后才收紧。
        let tight = SkillValidator::new(
            ReferenceIndex::new().with_capabilities(["analysis.gc"]),
            "2.0.0",
        )
        .with_limits(ValidationLimits {
            max_timeout_seconds: 60,
            max_memory_mb: 512,
        });
        assert!(tight.check(&good()).is_err());
        assert_eq!(
            tight.validate(&good()),
            vec![
                ValidationFailure::TimeoutAboveLimit {
                    declared: 120,
                    limit: 60
                },
                ValidationFailure::MemoryAboveLimit {
                    declared: 1024,
                    limit: 512
                },
            ]
        );
        assert_eq!(
            validator().validate(&good()),
            Vec::<ValidationFailure>::new(),
            "同一份 manifest 在未收紧时必须通过，证明收紧来自注入而非本层自造数字"
        );
    }

    #[test]
    fn check_returns_the_same_first_failure_as_validate() {
        let mut manifest = good();
        manifest.skill.description = String::new();
        manifest.skill.risk_level = "L9".to_string();
        let all = validator().validate(&manifest);
        assert_eq!(validator().check(&manifest).unwrap_err(), all[0]);
    }

    #[test]
    fn empty_reference_index_refuses_every_capability() {
        // 保守姿态：没注入注册表时不能默认放行。
        let bare = SkillValidator::new(ReferenceIndex::new(), "2.0.0");
        assert_eq!(
            bare.validate(&good()),
            vec![ValidationFailure::UnknownCapability {
                capability: "analysis.gc".to_string()
            }]
        );
    }
}
