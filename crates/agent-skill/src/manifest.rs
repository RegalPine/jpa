//! Skill manifest 模型（JPA-06-003 §4.2，C1/**D-305** 双格式同源的唯一源）。
//!
//! # 为什么结构体在这里而不是两处
//!
//! 计划 §Stage 5 与入口文档 **D-305** 裁定：`manifest.yaml` 是 Skill 元数据的唯一源，
//! `manifest.json` 由**同一个** `SkillManifest` 结构体序列化产出。若为两种格式各建
//! 一套模型，漂移只会出现在没人读的那一侧——因此本模块只有 `SkillManifest` 一个
//! 模型，`from_yaml`/`from_json` 解到它，`to_json_pretty`/`to_yaml` 从它出，
//! 对账判据是「两种格式解析成同一结构体值」＋「结构体输出的 JSON 与冻结 JSON
//! 逐字节相同」（后者由 `tests/frozen_reconciliation.rs` 钉住）。
//!
//! # 字段严格性
//!
//! 全部结构带 `#[serde(deny_unknown_fields)]`：拼错的字段（`risk_level` 写成
//! `risklevel`）若被静默忽略，导出的 Skill 包里就会带一个平台从不认识的键，
//! 而 manifest 的合法字段名只有 §4.2 表里那些。缺字段同样是错误——不给 `required`
//! 的输入声明等于让平台猜调用方意图。
//!
//! # 与 §9.2 权限表的关系
//!
//! `permissions` 的取值域不在本模块，见 [`crate::validator::SKILL_PERMISSIONS`]
//! （§9.2 是唯一权限词表，本 crate 是它在 Skill 面的单点落码处）。

use serde::{Deserialize, Serialize};

/// 风险等级标签词表（06-003 §6.1 第 8 项、§18.3 第 6 项「恶意 Skill 元数据」判据）。
///
/// 这是全平台 Skill/Capability 元数据侧风险标签的**唯一**词表：平台的数值风险等级
/// 住在 `jpa-security`（`RiskLevel` R0~R4），本层不建第二套枚举，只承载 manifest 里
/// 的标签文本与其派生判据（[`risk_requires_approval`]）。`agent-core::guard` 复用
/// 本常量，不再各写一份 `["L0"..]`。
pub const RISK_LABELS: [&str; 5] = ["L0", "L1", "L2", "L3", "L4"];

/// L3/L4 需要显式审批（§9.3 高风险操作清单的下界，判据单点）。
///
/// `agent-core::tools::risk_requires_approval` 与 `guard::risk_requires_approval`
/// 都委托到这里——闸门与 manifest 校验若各判一次，就会出现「manifest 说不用批、
/// 闸门说必须批」的两套账。
#[must_use]
pub fn risk_requires_approval(label: &str) -> bool {
    matches!(label, "L3" | "L4")
}

/// 能力分类词表（§3.1 八类，表中原词转小写即 manifest 取值）。
///
/// §3.1 末句「这些分类是 Skill 能力分类，不是新增 PFM 业务能力域」——因此本表
/// 不参与 `agent-core::planner::PFM_DOMAINS` 的十二域映射，只用于 manifest 字段合法性。
pub const CATEGORIES: [&str; 8] = [
    "environment",
    "observation",
    "profiling",
    "diagnosis",
    "analysis",
    "investigation",
    "testing",
    "reporting",
];

/// 执行模式词表（§5.3 五行「必须支持以下执行模式」）。
///
/// 冻结集十个 Skill 全部声明 `request_response`；本表仍是合法取值域，因为 §5.3
/// 把五种模式都列为必须支持，只认 `request_response` 等于把规范收窄。
pub const EXECUTION_MODES: [&str; 5] = [
    "request_response",
    "async_task",
    "workflow",
    "streaming",
    "interactive_approval",
];

/// Skill ID 必须携带的前缀（§4.2 示例 `jpa.cpu-analysis`；POC-16 冻结集 10/10 同形）。
pub const SKILL_ID_PREFIX: &str = "jpa.";

/// manifest 顶层包装（§4.2 示例的 `skill:` 键）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillManifest {
    /// §4.2 的 `skill` 段。
    pub skill: SkillBody,
}

/// `skill` 段本体。字段声明顺序就是 JSON 输出顺序（与 POC-16 冻结集逐字节对齐）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillBody {
    /// Skill ID（如 `jpa.gc-analysis`）。
    pub id: String,
    /// 展示名。
    pub name: String,
    /// 语义版本（SemVer 文本）。
    pub version: String,
    /// 一句话说明。
    pub description: String,
    /// 能力分类（取值域 [`CATEGORIES`]）。
    pub category: String,
    /// 兼容性声明。
    pub compatibility: Compatibility,
    /// 封装的 Capability ID 列表（§4.4：一个 Skill 可封装多个）。
    pub capabilities: Vec<String>,
    /// 所需权限（取值域 §9.2，见 [`crate::validator::SKILL_PERMISSIONS`]）。
    pub permissions: Vec<String>,
    /// 风险等级标签（取值域 [`RISK_LABELS`]）。
    pub risk_level: String,
    /// 输入参数声明。
    pub inputs: Vec<InputSpec>,
    /// 输出声明。
    pub outputs: Vec<OutputSpec>,
    /// 执行配置。
    pub execution: ExecutionSpec,
    /// 资源预算。
    pub resources: ResourceSpec,
    /// 审计配置。
    pub audit: AuditSpec,
}

/// `compatibility` 段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    /// 产品兼容声明。
    pub product: ProductCompatibility,
}

/// `compatibility.product` 段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductCompatibility {
    /// 最低产品版本（YAML 里 `2.0.0` 是普通标量，按字符串读入）。
    pub min_version: String,
}

/// `inputs[]` 元素。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    /// 参数名。
    pub name: String,
    /// 类型标签（`type` 是 Rust 关键字，落字段名用 `kind`）。
    #[serde(rename = "type")]
    pub kind: String,
    /// 是否必填。
    pub required: bool,
}

/// `outputs[]` 元素。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSpec {
    /// 输出名。
    pub name: String,
    /// 类型标签。
    #[serde(rename = "type")]
    pub kind: String,
}

/// `execution` 段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSpec {
    /// 执行模式（取值域 [`EXECUTION_MODES`]）。
    pub mode: String,
    /// 超时秒数。
    pub timeout_seconds: u64,
}

/// `resources` 段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSpec {
    /// 内存上限（MB）。
    pub max_memory_mb: u64,
    /// CPU 上限（百分比，1~100）。
    pub max_cpu_percent: u8,
}

/// `audit` 段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSpec {
    /// 是否要求调用链审计（§9.1 第九条「操作可审计」）。
    pub enabled: bool,
}

/// 解析/序列化失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestSyntaxError {
    /// YAML 语法或类型不符。
    Yaml(String),
    /// JSON 语法或类型不符。
    Json(String),
    /// 读写文件失败。
    Io(String),
}

impl ManifestSyntaxError {
    /// 平台错误码（与 `agent-core` 的拒绝码同源判据：语法问题算 `INVALID_INPUT`）。
    #[must_use]
    pub const fn code(&self) -> jpa_contracts::tool::ToolErrorCode {
        jpa_contracts::tool::ToolErrorCode::InvalidInput
    }

    /// 披露文案（不含原文以外的敏感内容，消息本体已过 serde 的错误文本裁剪）。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            ManifestSyntaxError::Yaml(detail) => format!("manifest.yaml 解析失败：{detail}"),
            ManifestSyntaxError::Json(detail) => format!("manifest.json 解析失败：{detail}"),
            ManifestSyntaxError::Io(detail) => format!("manifest 文件读写失败：{detail}"),
        }
    }
}

impl std::fmt::Display for ManifestSyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.disclose())
    }
}

impl std::error::Error for ManifestSyntaxError {}

impl SkillManifest {
    /// 解析 YAML（唯一源，C1/**D-305**）。
    pub fn from_yaml(text: &str) -> Result<Self, ManifestSyntaxError> {
        serde_yaml_ng::from_str(text).map_err(|error| ManifestSyntaxError::Yaml(error.to_string()))
    }

    /// 解析 JSON（由同一结构体反序列化，不建第二套模型）。
    pub fn from_json(text: &str) -> Result<Self, ManifestSyntaxError> {
        serde_json::from_str(text).map_err(|error| ManifestSyntaxError::Json(error.to_string()))
    }

    /// 序列化为 JSON（两空格缩进 + 结尾换行，与 POC-16 冻结集逐字节同形）。
    ///
    /// # Errors
    ///
    /// 结构体字段全部是 `String`/整数/布尔，正常输入不会失败；失败只可能来自
    /// 自定义 `Serialize` 实现，因此这里返回 `Result` 而不是 `expect`。
    pub fn to_json_pretty(&self) -> Result<String, ManifestSyntaxError> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|error| ManifestSyntaxError::Json(error.to_string()))?;
        Ok(format!("{text}\n"))
    }

    /// 序列化为 YAML。
    ///
    /// # Errors
    ///
    /// 同 [`Self::to_json_pretty`]。
    pub fn to_yaml(&self) -> Result<String, ManifestSyntaxError> {
        serde_yaml_ng::to_string(self).map_err(|error| ManifestSyntaxError::Yaml(error.to_string()))
    }

    /// Skill ID。
    #[must_use]
    pub fn id(&self) -> &str {
        &self.skill.id
    }

    /// Skill 版本。
    #[must_use]
    pub fn version(&self) -> &str {
        &self.skill.version
    }

    /// 注册表行 ID（`(id, version)` 二元组的文本形态，同
    /// [`jpa_domain::agent::SkillVersion::derived_id`]）。
    #[must_use]
    pub fn versioned_id(&self) -> String {
        jpa_domain::agent::SkillVersion::derived_id(self.id(), self.version())
    }

    /// 规范化 JSON 文本（入库与导出共用同一形态，避免「存的是压缩版、比的是缩进版」）。
    #[must_use]
    pub fn canonical_json(&self) -> String {
        self.to_json_pretty().unwrap_or_default()
    }

    /// manifest 内容摘要：`sha256:<64 位小写 hex>`（JPA-07-005 §17.1 要求校验和
    /// 自带算法前缀；`domain::SkillVersion::manifest_hash` 存的就是这个形态）。
    #[must_use]
    pub fn manifest_hash(&self) -> String {
        format!("sha256:{}", sha256_hex(self.canonical_json().as_bytes()))
    }

    /// Skill ID 与目录名的对应关系（§4.1 目录布局：`skills/<目录名>/manifest.yaml`）。
    ///
    /// 目录名必须是去掉 `jpa.` 前缀后的 ID 尾巴，否则「装载顺序」会随文件系统
    /// 大小写敏感性变化而给出不同的 Skill。
    #[must_use]
    pub fn expected_dir_name(&self) -> Option<&str> {
        self.skill.id.strip_prefix(SKILL_ID_PREFIX)
    }
}

/// 语义版本解析（`1.2.3`；缺位补零，`v` 前缀容忍，第四段不参与比较）。
///
/// 这是平台唯一的版本比较基元：`agent-core::tools::parse_version`（Capability
/// 注册与「按产品版本启用」）与本 crate 的 manifest 校验都走它。不用字典序比较
/// 版本：`10.0.0` 字典序小于 `9.0.0`，会把 2.0.0 时代的能力判成未启用。
#[must_use]
pub fn parse_semver(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().trim_start_matches('v').splitn(4, '.');
    let mut next = |slot: &mut Option<u64>| match parts.next() {
        Some(raw) => match raw.parse::<u64>() {
            Ok(value) => {
                *slot = Some(value);
                true
            }
            Err(_) => false,
        },
        None => {
            *slot = Some(0);
            true
        }
    };
    let (mut major, mut minor, mut patch) = (None, None, None);
    if !next(&mut major) || !next(&mut minor) || !next(&mut patch) {
        return None;
    }
    // 第四段（构建号）不参与比较：规范只给三段语义版本。
    Some((major?, minor?, patch?))
}

/// 语义版本比较（`None` = 任一文本不可解析）。
#[must_use]
pub fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    let (lm, ln, lp) = parse_semver(left)?;
    let (rm, rn, rp) = parse_semver(right)?;
    Some((lm, ln, lp).cmp(&(rm, rn, rp)))
}

/// 裸 SHA-256 十六进制（小写，64 字符）。
///
/// 不带 `sha256:` 前缀是刻意的：导出清单要和 `shasum -a 256 -c` /
/// `frozen-manifests.sha256` 直接互认，而那些清单就是裸 hex。入库用的
/// [`SkillManifest::manifest_hash`] 才带前缀（§17.1）。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// 依赖面备注（入口文档 C4/**D-308** + 本轮 **D-318**）：
//
// 本 crate 的外部依赖只有三项——`serde_yaml_ng`（YAML，唯一新增项）、`serde_json`
// （JSON，workspace 依赖表既有项，`float_roundtrip` 特性由 workspace 统一给出，
// **D-283** 的数值精度纪律因此不会被本 crate 绕开）、`sha2`（sha256 清单，同为
// workspace 既有项，已被 13 个 crate 使用）。三者都不新增 lockfile 条目，
// 因此不触碰 O7「零新增依赖白名单」。

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"skill:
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
    - metrics.read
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

    #[test]
    fn yaml_round_trip_preserves_every_field() {
        let manifest = SkillManifest::from_yaml(SAMPLE).expect("合法 manifest 必须可解析");
        assert_eq!(manifest.id(), "jpa.gc-analysis");
        assert_eq!(manifest.skill.execution.timeout_seconds, 120);
        assert_eq!(manifest.skill.resources.max_cpu_percent, 50);
        let back = SkillManifest::from_yaml(&manifest.to_yaml().unwrap()).unwrap();
        assert_eq!(back, manifest, "YAML 往返不得丢字段或改值");
    }

    #[test]
    fn unquoted_yaml_versions_are_read_as_strings() {
        // `2.0.0` 在 YAML 里是普通标量（两个点，不是合法浮点），必须按字符串进模型。
        let manifest = SkillManifest::from_yaml(SAMPLE).unwrap();
        assert_eq!(manifest.skill.compatibility.product.min_version, "2.0.0");
        assert_eq!(manifest.skill.version, "1.0.0");
    }

    #[test]
    fn unknown_field_is_rejected_rather_than_ignored() {
        let typo = SAMPLE.replace("risk_level:", "risklevel:");
        let error = SkillManifest::from_yaml(&typo).unwrap_err();
        assert!(
            error.disclose().contains("risklevel"),
            "拼错的字段要报得出名字：{}",
            error.disclose()
        );
    }

    #[test]
    fn missing_required_input_field_is_rejected() {
        let stripped = SAMPLE.replace("      required: true\n", "");
        assert!(SkillManifest::from_yaml(&stripped).is_err());
    }

    #[test]
    fn semver_parsing_is_numeric_not_lexicographic() {
        assert!(compare_versions("10.0.0", "9.0.0").unwrap() == std::cmp::Ordering::Greater);
        assert_eq!(parse_semver("v2.0"), Some((2, 0, 0)));
        assert_eq!(parse_semver("2.0.0.1"), Some((2, 0, 0)));
        assert_eq!(parse_semver("2.x.0"), None);
        assert_eq!(parse_semver(""), None);
    }

    #[test]
    fn risk_labels_and_approval_boundary() {
        assert_eq!(RISK_LABELS, ["L0", "L1", "L2", "L3", "L4"]);
        assert!(!risk_requires_approval("L2"));
        assert!(risk_requires_approval("L3") && risk_requires_approval("L4"));
    }

    #[test]
    fn manifest_hash_is_tagged_and_stable() {
        let manifest = SkillManifest::from_yaml(SAMPLE).unwrap();
        let hash = manifest.manifest_hash();
        assert_eq!(hash, manifest.manifest_hash(), "同一内容必须给出同一摘要");
        assert!(hash.starts_with("sha256:"), "{hash}");
        assert_eq!(hash.len(), "sha256:".len() + 64);
        // 改一个字段就要换摘要（版本不可静默覆盖的判据基座）。
        let mut moved = manifest.clone();
        moved.skill.risk_level = "L2".to_string();
        assert_ne!(moved.manifest_hash(), manifest.manifest_hash());
    }

    #[test]
    fn expected_dir_name_strips_the_skill_prefix() {
        let manifest = SkillManifest::from_yaml(SAMPLE).unwrap();
        assert_eq!(manifest.expected_dir_name(), Some("gc-analysis"));
        assert_eq!(manifest.versioned_id(), "jpa.gc-analysis#1.0.0");
    }
}
