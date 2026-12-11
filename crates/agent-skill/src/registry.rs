//! Skill 注册表（JPA-06-003 §5.1「Skill Registry：注册与发现」、§13.3「版本不可被静默覆盖」）。
//!
//! # 覆盖为什么在注册层就不可能
//!
//! 键是 `(id, version)` 二元组（文本形态即
//! [`jpa_domain::agent::SkillVersion::derived_id`]，与存储层唯一索引
//! `ux_skill_version_skill` 同形）。同一 `(id, version)` 再次注册时：
//!
//! * 内容摘要相同 ⇒ 视为重复声明，幂等返回既有登记（重导入不造新行）；
//! * 内容摘要不同 ⇒ 判 [`RegistryError::Conflict`] 并**保留原条目**。
//!
//! 也就是说「改一点就顶掉旧的」这条路在注册层就报错，不需要等到存储层的唯一索引；
//! 两层同判据是为了无论谁先跑，答案都一样（否则会出现「注册通过、入库失败」这种
//! 说不清是哪一侧错的状态）。
//!
//! 同 ID 换版本（`1.0.0` → `1.1.0`）是允许的，但必须**如实回显被取代的版本**
//! （[`Registration::superseded_version`]），并且旧版本仍可精确取到
//! （[`SkillRegistry::get`]）——「发现」走最新版本，「复现」走声明版本。

use std::collections::BTreeMap;

use crate::manifest::SkillManifest;
use crate::validator::{SkillValidator, ValidationFailure};

/// 一条已登记的 Skill。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    /// manifest 本体。
    pub manifest: SkillManifest,
    /// 入库时的内容摘要（`sha256:<hex>`）。
    pub manifest_hash: String,
    /// 注册时的校验失败项：为空表示当时校验通过。
    ///
    /// 保留而不是丢弃，是为了让「装载后校验收紧」的场景可复盘：调用方能区分
    /// 「当初就带病入库」和「当初合法、规则变了」。
    pub validation: Vec<ValidationFailure>,
}

impl Registered {
    /// 是否干净入库。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.validation.is_empty()
    }
}

/// 注册结果的回显。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// `(id, version)` 行 ID。
    pub versioned_id: String,
    /// 本次是否为幂等重复声明（内容完全相同）。
    pub idempotent: bool,
    /// 被本次注册取代的最新版本（同 ID 换版本时非空）。
    pub superseded_version: Option<String>,
}

/// 注册失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// 同一 `(id, version)` 已有不同内容的条目：静默覆盖企图。
    Conflict {
        /// 已存在条目的摘要
        existing_hash: String,
        /// 新条目的摘要
        incoming_hash: String,
    },
    /// 校验未通过（含 `id`/`version` 非法等）。
    Invalid {
        /// 全部失败项（顺序与 [`SkillValidator::validate`] 一致）
        failures: Vec<ValidationFailure>,
    },
}

impl RegistryError {
    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            RegistryError::Conflict {
                existing_hash,
                incoming_hash,
            } => format!(
                "同一 Skill 版本的 manifest 内容不一致（已入库 {existing_hash}，收到 {incoming_hash}）：版本不可被静默覆盖"
            ),
            RegistryError::Invalid { failures, .. } => failures
                .iter()
                .map(ValidationFailure::disclose)
                .collect::<Vec<_>>()
                .join("；"),
        }
    }

    /// 契约错误码。
    #[must_use]
    pub fn code(&self) -> jpa_contracts::tool::ToolErrorCode {
        use jpa_contracts::tool::ToolErrorCode as Code;
        match self {
            RegistryError::Conflict { .. } => Code::SkillVersionUnsupported,
            RegistryError::Invalid { failures, .. } => failures
                .first()
                .map_or(Code::InvalidInput, ValidationFailure::code),
        }
    }
}

/// Skill 注册表。
#[derive(Debug, Clone)]
pub struct SkillRegistry {
    entries: BTreeMap<String, Registered>,
    validator: SkillValidator,
    /// 是否强制校验通过才入库。
    ///
    /// 默认 `true`：注册表是 Skill 面的可信清单，带病入库等于把「已校验」这个
    /// 承诺打折。关掉它只为「先装载、后披露限制」的导入演练存在，且此时失败项
    /// 会留在 [`Registered::validation`] 里如实可查。
    require_clean: bool,
}

impl SkillRegistry {
    /// 用校验器构造（校验器携带引用索引与产品版本，注册表不另存一份）。
    #[must_use]
    pub fn new(validator: SkillValidator) -> Self {
        Self {
            entries: BTreeMap::new(),
            validator,
            require_clean: true,
        }
    }

    /// 允许带校验缺陷入库（仅供导入演练，缺陷如实登记）。
    #[must_use]
    pub fn with_permissive_registration(mut self, permissive: bool) -> Self {
        self.require_clean = !permissive;
        self
    }

    /// 校验器。
    #[must_use]
    pub const fn validator(&self) -> &SkillValidator {
        &self.validator
    }

    /// 注册一个 Skill。
    pub fn register(&mut self, manifest: SkillManifest) -> Result<Registration, RegistryError> {
        let failures = self.validator.validate(&manifest);
        if !failures.is_empty() && self.require_clean {
            return Err(RegistryError::Invalid { failures });
        }
        let versioned_id = manifest.versioned_id();
        let manifest_hash = manifest.manifest_hash();
        if let Some(existing) = self.entries.get(&versioned_id) {
            if existing.manifest_hash == manifest_hash {
                // 同一份 manifest 重导入：幂等，不造新行。
                return Ok(Registration {
                    versioned_id,
                    idempotent: true,
                    superseded_version: None,
                });
            }
            // 同 `(id, version)` 不同内容：拒绝并保留原条目（§13.3）。
            return Err(RegistryError::Conflict {
                existing_hash: existing.manifest_hash.clone(),
                incoming_hash: manifest_hash,
            });
        }
        let superseded_version = self
            .versions(&manifest.skill.id)
            .last()
            .map(|(version, _)| (*version).to_string());
        self.entries.insert(
            versioned_id.clone(),
            Registered {
                manifest,
                manifest_hash,
                validation: failures,
            },
        );
        Ok(Registration {
            versioned_id,
            idempotent: false,
            superseded_version,
        })
    }

    /// 精确取某个版本（复现路径：报告里写的是调用时的版本）。
    #[must_use]
    pub fn get(&self, id: &str, version: &str) -> Option<&Registered> {
        self.entries
            .get(&jpa_domain::agent::SkillVersion::derived_id(id, version))
    }

    /// 取某 Skill 的最新注册版本（发现路径）。
    ///
    /// 「最新」按语义版本数值比较而非注册顺序：先把 `1.0.0` 后装 `0.9.0` 的
    /// 装载顺序不该让 `0.9.0` 变成可发现的版本。
    #[must_use]
    pub fn latest(&self, id: &str) -> Option<&Registered> {
        self.versions(id).last().map(|(_, entry)| *entry)
    }

    /// 某 Skill 的全部版本（按语义版本升序；同版本不可能有两条，见 [`Self::register`]）。
    #[must_use]
    pub fn versions(&self, id: &str) -> Vec<(&str, &Registered)> {
        let mut out: Vec<(&str, &Registered)> = self
            .entries
            .values()
            .filter(|entry| entry.manifest.skill.id == id)
            .map(|entry| (entry.manifest.skill.version.as_str(), entry))
            .collect();
        out.sort_by(|left, right| {
            crate::manifest::compare_versions(left.0, right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.0.cmp(right.0))
        });
        out
    }

    /// 发现全部 Skill：每个 ID 只给最新的一条，按 ID 升序。
    #[must_use]
    pub fn discover(&self) -> Vec<&Registered> {
        let mut ids: Vec<&String> = self
            .entries
            .values()
            .map(|entry| &entry.manifest.skill.id)
            .collect();
        ids.sort();
        ids.dedup();
        ids.into_iter().filter_map(|id| self.latest(id)).collect()
    }

    /// 按 Capability 反查封装它的 Skill（§4.4「一个 Capability 可被多个 Skill 使用」）。
    #[must_use]
    pub fn find_by_capability(&self, capability_id: &str) -> Vec<&Registered> {
        let mut out: Vec<&Registered> = self
            .discover()
            .into_iter()
            .filter(|entry| {
                entry
                    .manifest
                    .skill
                    .capabilities
                    .iter()
                    .any(|capability| capability == capability_id)
            })
            .collect();
        out.sort_by_key(|entry| entry.manifest.skill.id.clone());
        out
    }

    /// 条目总数（含同一 Skill 的多个版本）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否空表。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validator::ReferenceIndex;

    fn manifest_with(version: &str, risk: &str) -> SkillManifest {
        let yaml = format!(
            r#"skill:
  id: jpa.gc-analysis
  name: GC Analysis
  version: {version}
  description: Analyze GC events.
  category: diagnosis
  compatibility:
    product:
      min_version: 2.0.0
  capabilities:
    - analysis.gc
  permissions:
    - dataset.read
  risk_level: {risk}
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
"#
        );
        SkillManifest::from_yaml(&yaml).unwrap()
    }

    fn registry() -> SkillRegistry {
        SkillRegistry::new(SkillValidator::new(
            ReferenceIndex::new().with_capabilities(["analysis.gc"]),
            "2.0.0",
        ))
    }

    #[test]
    fn same_version_different_content_cannot_overwrite() {
        // §13.3 的正面判据：同 (id, version) 改了 risk_level 再注册 ⇒ 拒，且原条目不动。
        let mut registry = registry();
        registry.register(manifest_with("1.0.0", "L1")).unwrap();
        let error = registry
            .register(manifest_with("1.0.0", "L0"))
            .expect_err("静默覆盖必须报错");
        assert!(matches!(error, RegistryError::Conflict { .. }));
        assert!(error.disclose().contains("静默覆盖"));
        assert_eq!(
            error.code(),
            jpa_contracts::tool::ToolErrorCode::SkillVersionUnsupported
        );
        assert_eq!(
            registry
                .get("jpa.gc-analysis", "1.0.0")
                .unwrap()
                .manifest
                .skill
                .risk_level,
            "L1",
            "被拒的注册不得改动原条目"
        );
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn identical_reimport_is_idempotent() {
        let mut registry = registry();
        let first = registry.register(manifest_with("1.0.0", "L1")).unwrap();
        let second = registry.register(manifest_with("1.0.0", "L1")).unwrap();
        assert!(!first.idempotent && second.idempotent);
        assert_eq!(registry.len(), 1, "重导入不造新行");
    }

    #[test]
    fn new_version_is_kept_alongside_the_old_one() {
        let mut registry = registry();
        registry.register(manifest_with("1.0.0", "L1")).unwrap();
        let second = registry.register(manifest_with("1.1.0", "L1")).unwrap();
        assert_eq!(second.superseded_version.as_deref(), Some("1.0.0"));
        assert_eq!(registry.len(), 2, "换版本不是覆盖，两条都要在");
        assert_eq!(
            registry
                .latest("jpa.gc-analysis")
                .unwrap()
                .manifest
                .version(),
            "1.1.0"
        );
        // 旧版本仍可精确复现。
        assert_eq!(
            registry
                .get("jpa.gc-analysis", "1.0.0")
                .unwrap()
                .manifest
                .version(),
            "1.0.0"
        );
    }

    #[test]
    fn discovery_orders_by_semver_not_insertion() {
        let mut registry = registry();
        registry.register(manifest_with("1.0.0", "L1")).unwrap();
        registry.register(manifest_with("0.9.0", "L1")).unwrap();
        registry.register(manifest_with("1.10.0", "L1")).unwrap();
        assert_eq!(
            registry
                .latest("jpa.gc-analysis")
                .unwrap()
                .manifest
                .version(),
            "1.10.0",
            "1.10.0 数值上大于 1.9.0，字典序会把 1.9 判成最新"
        );
        let listed: Vec<&str> = registry
            .versions("jpa.gc-analysis")
            .iter()
            .map(|(version, _)| *version)
            .collect();
        assert_eq!(listed, vec!["0.9.0", "1.0.0", "1.10.0"]);
        // discover 每个 ID 只给一条。
        assert_eq!(registry.discover().len(), 1);
    }

    #[test]
    fn invalid_manifest_is_not_registered() {
        let mut registry = registry();
        let mut broken = manifest_with("1.0.0", "L1");
        broken.skill.permissions = vec!["dataset:read".to_string()];
        let error = registry.register(broken).unwrap_err();
        assert!(matches!(error, RegistryError::Invalid { .. }));
        assert_eq!(
            error.code(),
            jpa_contracts::tool::ToolErrorCode::PermissionDenied
        );
        assert!(registry.is_empty());
    }

    #[test]
    fn permissive_mode_records_the_defect_instead_of_hiding_it() {
        let mut registry = registry().with_permissive_registration(true).clone();
        let mut broken = manifest_with("1.0.0", "L1");
        broken.skill.risk_level = "L9".to_string();
        registry.register(broken).unwrap();
        let entry = registry.get("jpa.gc-analysis", "1.0.0").unwrap();
        assert!(!entry.is_clean());
        assert_eq!(
            entry.validation,
            vec![ValidationFailure::UnknownRisk {
                risk_level: "L9".to_string()
            }]
        );
    }

    #[test]
    fn capability_lookup_returns_every_wrapping_skill() {
        // §4.4：一个 Capability 可被多个 Skill 复用，反查必须给全。
        let mut registry = registry();
        registry.register(manifest_with("1.0.0", "L1")).unwrap();
        let mut other = manifest_with("1.0.0", "L1");
        other.skill.id = "jpa.performance-regression".to_string();
        registry.register(other).unwrap();
        let users: Vec<&str> = registry
            .find_by_capability("analysis.gc")
            .iter()
            .map(|entry| entry.manifest.id())
            .collect();
        assert_eq!(users, vec!["jpa.gc-analysis", "jpa.performance-regression"]);
        assert!(registry.find_by_capability("analysis.none").is_empty());
    }
}
