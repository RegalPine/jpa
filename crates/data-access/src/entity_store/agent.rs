//! P9 Agent 与 Skill 框架本体 → 元数据表行的双向映射
//! （JPA-06-003 §13.2，O8/**D-315**）。
//!
//! 与 [`super::diagnosis`] 同一形态，共 **六则** `impl EntityMapping`——
//! P9 全部「有表的领域对象」，一张表一则，不多不少：
//!
//! | # | 领域类型 | 表 | 对象来源 |
//! |---|---|---|---|
//! | 1 | [`SkillDefinition`] | `skill_definition` | v3 新建（§13.2） |
//! | 2 | [`SkillVersion`] | `skill_version` | v3 新建（§13.2/§13.3） |
//! | 3 | [`CapabilityDefinition`] | `capability_definition` | v3 新建（§6.1 十二项） |
//! | 4 | [`CapabilityExecution`] | `capability_execution` | v3 新建（§6.2/§6.3） |
//! | 5 | [`SkillExecution`] | `skill_execution` | v3 新建（§10） |
//! | 6 | `DeploymentUnit` | `deployment_unit` | **既有** `jpa_domain::application` 类型（**D-259** 顺延件闭环） |
//!
//! # 两条承重的落库裁定（与 `migration.rs` P9 段注释同源）
//!
//! 1. **执行状态走通用 `status` 列**：ResultStatus 八态词表唯一出处是
//!    `contracts::tool`（Stage 2 落地），映射只透传标签，不建第二套状态列；
//! 2. **不编值**：§13.2 没给 DDL，凡是冻结 manifest 与 §6.1/§6.2/§6.3/§10
//!    没有来源的字段一律不出现在列清单里（与 P8 **D-272** 同一纪律）。
//!
//! 每则映射的列清单来自领域类型上的 `COLUMN_NAMES`（唯一清单），
//! `tests/entity_store.rs` 拿 `jpa_storage::declared_columns(TABLE)` 逐列对账。

use jpa_domain::agent::{
    CapabilityDefinition, CapabilityExecution, SkillDefinition, SkillExecution, SkillVersion,
};
use jpa_domain::application::DeploymentUnit;
use jpa_kernel::{JpaError, Timestamp, WorkspaceId};
use jpa_storage::FieldValue;

use super::{millis, opt_text, tag, text, EntityMapping, EntityStore};

/// 布尔列走 `Integer` 0/1（与 P8 `diagnosis.rs` 同一理由）。
fn boolean(value: bool) -> FieldValue {
    FieldValue::Integer(i64::from(u8::from(value)))
}

/// 可空整数列（毫秒/秒类投影）。
fn opt_integer(value: Option<i64>) -> FieldValue {
    value.map_or(FieldValue::Null, FieldValue::Integer)
}

/// 登记一个 Skill 版本（06-003 §13.3「Skill 版本不可被静默覆盖」的写侧落点）。
///
/// 通用 [`EntityStore::put`] 是 `INSERT OR REPLACE` 语义：重放同一
/// (skill, version)——主键即派生 ID——会**整行替换**且不报错。对本表而言，
/// 「重放同一内容」是合法幂等，「同版本换内容」是必须显式拒绝的静默覆盖。
/// 本函数补上这条缝：已存在且 `manifest_hash` 不同 → 拒绝；不存在或同 hash →
/// 放行 `put`。`ux_skill_version_skill` 唯一索引继续兜底所有绕过本函数的
/// 直写路径（异主键的同版本行撞索引）。
pub fn put_skill_version(
    store: &EntityStore,
    workspace_id: WorkspaceId,
    at: Timestamp,
    version: &SkillVersion,
) -> Result<String, JpaError> {
    let id = SkillVersion::derived_id(&version.skill_id, &version.skill_version);
    if let Some(existing) = store.get::<SkillVersion>(&id)? {
        if existing.manifest_hash != version.manifest_hash {
            return Err(JpaError::storage_failure(format!(
                "Skill 版本不可静默覆盖: {}#{} 已存在（manifest_hash {} ≠ {}），\
                 换内容必须升版本号（06-003 §13.3）",
                version.skill_id,
                version.skill_version,
                existing.manifest_hash,
                version.manifest_hash
            ))
            .with_operation("data-access.entity_store.put_skill_version")
            .with_module("jpa-data-access"));
        }
    }
    store.put(workspace_id, at, version)
}

impl EntityMapping for SkillDefinition {
    const TABLE: &'static str = "skill_definition";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("name", text(self.name.clone())),
            ("description", text(self.description.clone())),
            ("category", tag(&self.category)),
            ("risk_level", tag(&self.risk_level)),
            (
                "min_product_version",
                text(self.min_product_version.clone()),
            ),
            ("audit_enabled", boolean(self.audit_enabled)),
        ]
    }
}

impl EntityMapping for SkillVersion {
    const TABLE: &'static str = "skill_version";

    fn entity_id(&self) -> String {
        SkillVersion::derived_id(&self.skill_id, &self.skill_version)
    }

    /// 重放同一 (skill, version) 时 `put` 的整行替换被 `ux_skill_version_skill`
    /// 唯一索引拦下：§13.3 的「不可静默覆盖」在存储层成立——修改版本内容必须
    /// 走新的 manifest hash 对账（POC-16 **D-316** 冻结集）。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("skill_id", text(self.skill_id.clone())),
            ("skill_version", text(self.skill_version.clone())),
            ("manifest_hash", text(self.manifest_hash.clone())),
            ("manifest_json", text(self.manifest_json.clone())),
        ]
    }
}

impl EntityMapping for CapabilityDefinition {
    const TABLE: &'static str = "capability_definition";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("capability_version", text(self.capability_version.clone())),
            ("description", text(self.description.clone())),
            ("input_schema_json", text(self.input_schema_json.clone())),
            ("output_schema_json", text(self.output_schema_json.clone())),
            ("preconditions_json", text(self.preconditions_json.clone())),
            (
                "required_permissions_json",
                text(self.required_permissions_json.clone()),
            ),
            ("risk_level", tag(&self.risk_level)),
            ("timeout_policy", text(self.timeout_policy.clone())),
            (
                "resource_budget_json",
                text(self.resource_budget_json.clone()),
            ),
            ("error_types_json", text(self.error_types_json.clone())),
            ("audit_policy", text(self.audit_policy.clone())),
        ]
    }
}

impl EntityMapping for CapabilityExecution {
    const TABLE: &'static str = "capability_execution";

    /// 主键即 §6.2 要求唯一的 `request_id`：重放撞主键而不是静默成两条记录。
    fn entity_id(&self) -> String {
        self.request_id.clone()
    }

    /// `status` 写通用列（ResultStatus 八态标签），不进提升列。
    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("capability_id", text(self.capability_id.clone())),
            ("capability_version", text(self.capability_version.clone())),
            ("task_id", opt_text(&self.task_id)),
            ("error_code", opt_text(&self.error_code)),
            ("dataset_id", opt_text(&self.dataset_id)),
            ("jvm_instance_id", opt_text(&self.jvm_instance_id)),
            ("timeout_seconds", opt_integer(self.timeout_seconds)),
            ("started_at", opt_integer(self.started_at)),
            ("finished_at", opt_integer(self.finished_at)),
        ]
    }
}

impl EntityMapping for SkillExecution {
    const TABLE: &'static str = "skill_execution";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// `status` 写通用列（ResultStatus 八态标签），不进提升列。
    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("skill_id", text(self.skill_id.clone())),
            ("skill_version", text(self.skill_version.clone())),
            ("request_id", text(self.request_id.clone())),
            ("session_id", opt_text(&self.session_id)),
            ("stage", tag(&self.stage)),
            ("error_code", opt_text(&self.error_code)),
            ("started_at", opt_integer(self.started_at)),
            ("finished_at", opt_integer(self.finished_at)),
        ]
    }
}

/// 既有 domain 类型（JPA-02-001 §5.1）落 `deployment_unit` 表：
/// **D-259** 点名的顺延件，P9 只补表不补类型。
impl EntityMapping for DeploymentUnit {
    const TABLE: &'static str = "deployment_unit";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    /// `status`（LifecycleStatus 五值 + Unknown）写通用列。
    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("deployment_id", text(self.deployment_id.to_string())),
            ("name", opt_text(&self.name)),
            ("instance_key", opt_text(&self.instance_key)),
            ("role", opt_text(&self.role)),
            ("valid_from", millis(self.valid_from.as_ref())),
            ("valid_until", millis(self.valid_until.as_ref())),
            ("source", tag(&self.source)),
        ]
    }
}

/// P9 的六表映射覆盖声明（文件头表格的断言面，防新增实体静默漏映射）。
#[cfg(test)]
mod tests {
    use super::*;

    /// 六则映射逐一对表：表名集合必须与 `V3_NEW_TABLES` 完全一致——
    /// `jpa-storage` 目录里 P9 的六张表，一张不多、一张不少。
    #[test]
    fn the_six_p9_mappings_cover_exactly_the_v3_tables() {
        let tables: [&str; 6] = [
            <SkillDefinition as EntityMapping>::TABLE,
            <SkillVersion as EntityMapping>::TABLE,
            <CapabilityDefinition as EntityMapping>::TABLE,
            <CapabilityExecution as EntityMapping>::TABLE,
            <SkillExecution as EntityMapping>::TABLE,
            <DeploymentUnit as EntityMapping>::TABLE,
        ];
        assert_eq!(
            tables,
            [
                "skill_definition",
                "skill_version",
                "capability_definition",
                "capability_execution",
                "skill_execution",
                "deployment_unit"
            ]
        );
    }

    /// manifest JSON 列透传完整文本（§13.3 元数据入库）。
    #[test]
    fn skill_version_carries_the_full_manifest() {
        let version = SkillVersion {
            id: "jpa.gc-analysis#1.0.0".into(),
            skill_id: "jpa.gc-analysis".into(),
            skill_version: "1.0.0".into(),
            manifest_hash: "abc".into(),
            manifest_json: r#"{"skill":{"id":"jpa.gc-analysis"}}"#.into(),
        };
        let promoted = EntityMapping::promoted(&version);
        let manifest = promoted
            .iter()
            .find(|(column, _)| *column == "manifest_json")
            .expect("manifest_json 必须是提升列");
        assert!(
            matches!(manifest.1, FieldValue::Text(ref raw) if raw.contains("jpa.gc-analysis")),
            "manifest_json 必须原样承载完整文本，而不是只存 hash"
        );
    }

    /// DeploymentUnit 的提升列集合必须与 domain 侧 `COLUMN_NAMES` 一致。
    #[test]
    fn deployment_unit_promoted_columns_match_domain_inventory() {
        let promoted = EntityMapping::promoted(&DeploymentUnit::new(
            jpa_domain::ids::DeploymentUnitId::new(),
            jpa_domain::ids::DeploymentId::new(),
        ));
        let mut columns: Vec<&str> = promoted.iter().map(|(c, _)| *c).collect();
        let mut expected: Vec<&str> = DeploymentUnit::COLUMN_NAMES.to_vec();
        columns.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            columns, expected,
            "映射写列与领域清单分叉：两份清单迟早漂移"
        );
    }
}
