//! §21 数据质量运行框架（WP-P2-012）。
//!
//! ## 与 `jpa-domain` 的分工
//!
//! 九维度、十一类问题、七字段评估模型都在 `jpa-domain::quality`（WP-P2-004 实装，
//! `tests/enum_cardinality.rs` 锁基数、`tests/serde_contract.rs` 锁序列化）。本模块
//! 补的是规范里明确属于「框架」而不是「模型」的三件事：
//!
//! 1. **七字段的强制路径**——[`QualityFinding`] 只带 4 个字段，剩下 3 个由
//!    [`QualityFinding::into_assessment`] 补齐。少一个字段就构造不出
//!    [`domain::QualityAssessment`]，于是「先记下来、检测方法以后再补」在类型上不可能；
//! 2. **落库与回读**——`data_quality` 表的写入/查询/聚合；
//! 3. **§21.3 十一类 ∪ JPA-09-002 七项的覆盖视图**——[`UnionIssue::coverage`] 逐项
//!    给出落点与是否为扩展，这是差异登记唯一可核对的形式。
//!
//! ## §21.5「Quality ≠ Confidence」的落地方式
//!
//! 不是写一句注释，而是**不提供转换接口**：[`QualityView`] 没有 `to_confidence()`，
//! [`domain::QualityAssessment::resulting_state`] 也不读任何置信度字段。质量结论只
//! 决定「这份数据能不能对外给结论」这一件事（[`QualityView::gates_publication`]），
//! 数值置信度由证据链另行给出。二者的关系是**并列**，不是**换算**。

use jpa_domain::ids::QualityAssessmentId;
use jpa_domain::quality::{
    IssueSeverity, QualityAssessment, QualityDimension, QualityIssue, QualityReport,
};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_kernel::{
    DataSourceId, DatasetId, JpaError, QualityState, Timestamp, VersionComponent, VersionInfo,
    WorkspaceId,
};
use jpa_storage::{ColumnFilter, EntityRow, FieldValue, SortSpec, Storage};

use crate::request::QueryError;

/// `data_quality` 表名。
pub const TABLE: &str = "data_quality";

/// §21.4 七字段的字段名清单（基数与顺序的比对基准）。
pub const SEVEN_FIELDS: [&str; 7] = [
    "subject",
    "dimension",
    "issue",
    "severity",
    "detection_method",
    "assessed_at",
    "algorithm_version",
];

/// 序列化标签取值（枚举都以 SCREAMING_SNAKE_CASE 落库，反向查找靠它）。
fn tag<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// 按标签反查维度。
#[must_use]
pub fn dimension_from_tag(text: &str) -> Option<QualityDimension> {
    QualityDimension::ALL
        .into_iter()
        .find(|dimension| tag(dimension) == text)
}

/// 按标签反查问题。
#[must_use]
pub fn issue_from_tag(text: &str) -> Option<QualityIssue> {
    QualityIssue::ALL
        .into_iter()
        .find(|issue| tag(issue) == text)
}

/// 问题来源（§21.3 原文 / JPA-09-002 / 两者都有）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueOrigin {
    /// JPA-02-012 §21.3 十一类之一
    Spec21_3,
    /// JPA-09-002 七项之一，且与 §21.3 同名同义
    Both,
    /// JPA-09-002 七项之一，但 §21.3 没有对应项（本层扩展）
    Extension,
}

impl IssueOrigin {
    /// 标签。
    pub const fn label(self) -> &'static str {
        match self {
            IssueOrigin::Spec21_3 => "SPEC_21_3",
            IssueOrigin::Both => "SPEC_21_3+JPA09_002",
            IssueOrigin::Extension => "JPA09_002_EXTENSION",
        }
    }
}

/// 一份「§21.3 十一类 ∪ JPA-09-002 七项」的覆盖条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnionIssue {
    /// 落到的枚举值
    pub issue: QualityIssue,
    /// 来源标注
    pub origin: IssueOrigin,
    /// JPA-09-002 的原文写法（`None` 表示只出现在 §21.3）
    pub jpa09_002: Option<&'static str>,
    /// 是否为本层扩展
    pub is_extension: bool,
}

impl UnionIssue {
    /// 覆盖清单：§21.3 的十一项 + JPA-09-002 七项里 §21.3 未覆盖的部分。
    ///
    /// JPA-09-002 的七项必须**逐项可追踪**：直接丢弃「Duplicate Data」这类条目，
    /// 等于让验收清单上少一项而没人发现；把它就近归到「Missing Data」，则是把
    /// 两个不同的问题说成同一个。所以这里既做并集也保留来源。
    #[must_use]
    pub fn coverage() -> Vec<Self> {
        let mut out: Vec<Self> = QualityIssue::SPEC_TAGS
            .iter()
            .filter_map(|text| issue_from_tag(text))
            .map(|issue| Self {
                issue,
                origin: IssueOrigin::Spec21_3,
                jpa09_002: None,
                is_extension: false,
            })
            .collect();
        for name in QualityIssue::JPA09_002_ITEMS {
            let Some(issue) = QualityIssue::from_jpa09_002(name) else {
                continue;
            };
            match out.iter_mut().find(|entry| entry.issue == issue) {
                Some(existing) => {
                    existing.origin = IssueOrigin::Both;
                    existing.jpa09_002 = Some(name);
                }
                None => out.push(Self {
                    issue,
                    origin: IssueOrigin::Extension,
                    jpa09_002: Some(name),
                    is_extension: true,
                }),
            }
        }
        out
    }

    /// §21.3 原文条目数。
    pub const SPEC_ITEMS: usize = 11;
    /// JPA-09-002 原文条目数。
    pub const JPA09_002_ITEMS: usize = 7;
}

/// 一条待补全的质量发现（§21.4 前四字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityFinding {
    /// 1/7 数据对象
    pub subject: EntityRef,
    /// 2/7 质量维度
    pub dimension: QualityDimension,
    /// 3/7 问题类型
    pub issue: QualityIssue,
    /// 4/7 严重程度
    pub severity: IssueSeverity,
}

impl QualityFinding {
    /// 发现阶段的四元组。
    #[must_use]
    pub fn new(
        entity_type: EntityType,
        entity_id: impl Into<String>,
        dimension: QualityDimension,
        issue: QualityIssue,
        severity: IssueSeverity,
    ) -> Option<Self> {
        Some(Self {
            subject: EntityRef::new(entity_type, entity_id)?,
            dimension,
            issue,
            severity,
        })
    }

    /// 补齐剩下三个必填字段，得到可复核的完整评估。
    ///
    /// 返回 `None` 的两条路径都是「这条评价无法复核」：检测方法为空（等于没说
    /// 怎么查出来的），对象类型 `Unknown`（等于不知道该评价谁）。宁可构造失败。
    pub fn into_assessment(
        self,
        assessment_id: QualityAssessmentId,
        detection_method: impl Into<String>,
        assessed_at: Timestamp,
        algorithm_version: VersionInfo,
    ) -> Option<QualityAssessment> {
        QualityAssessment::new(
            assessment_id,
            self.subject,
            self.dimension,
            self.issue,
            self.severity,
            detection_method,
            assessed_at,
            algorithm_version,
        )
    }
}

/// 质量框架的运行态视图（§21.5 的一侧）。
#[derive(Debug, Clone, PartialEq)]
pub struct QualityView {
    /// 汇总报告
    pub report: QualityReport,
    /// 综合质量状态（取最弱的一条落点）
    pub state: QualityState,
    /// 参与汇总的评估条数
    pub assessments: usize,
    /// 最严重的等级
    pub max_severity: IssueSeverity,
}

impl QualityView {
    /// 质量结论对「能否对外给结论」的闸门。
    ///
    /// 注意它返回的是**可发布性**而不是一个被压低的置信度数值：§21.5 禁止把
    /// Quality 折算成 Confidence，因为一个「数据不完整」的结论可能对应高置信度
    /// （很确定这份数据缺了 30%），也可能对应低置信度（不确定缺了多少）。
    #[must_use]
    pub fn gates_publication(&self) -> bool {
        !matches!(
            self.state,
            QualityState::Unavailable | QualityState::Conflicted
        )
    }

    /// 一行摘要。
    pub fn describe(&self) -> String {
        format!(
            "质量: {}（最高严重度 {}，评估 {} 条）",
            self.state.label(),
            self.max_severity.label(),
            self.assessments
        )
    }
}

/// 覆盖自检结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityScaffold {
    /// §21.2 维度数
    pub dimensions: usize,
    /// §21.3 问题数
    pub spec_issues: usize,
    /// JPA-09-002 条目数
    pub jpa09_002_items: usize,
    /// 并集条数
    pub union_len: usize,
    /// 扩展条数
    pub extensions: usize,
    /// 七字段清单长度
    pub required_fields: usize,
}

impl QualityScaffold {
    /// 本层骨架清单（验收报告直接引用，避免各处手抄数字）。
    #[must_use]
    pub fn inspect() -> Self {
        let coverage = UnionIssue::coverage();
        Self {
            dimensions: QualityDimension::SPEC_TAGS.len(),
            spec_issues: QualityIssue::SPEC_TAGS.len(),
            jpa09_002_items: QualityIssue::JPA09_002_ITEMS.len(),
            union_len: coverage.len(),
            extensions: coverage.iter().filter(|entry| entry.is_extension).count(),
            required_fields: SEVEN_FIELDS.len(),
        }
    }
}

/// 质量评估的落库与聚合框架。
#[derive(Debug, Clone)]
pub struct QualityFramework {
    storage: Storage,
}

impl QualityFramework {
    /// 复用已打开的工作区。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 评估 → `data_quality` 行。
    fn to_row(assessment: &QualityAssessment, workspace_id: WorkspaceId) -> EntityRow {
        let mut row = EntityRow::new(TABLE, assessment.assessment_id.to_string());
        row.set("workspace_id", FieldValue::Text(workspace_id.to_string()));
        row.set("status", FieldValue::Text("ASSESSED".to_string()));
        row.set(
            "created_at",
            FieldValue::Integer(assessment.assessed_at.unix_millis().unwrap_or(0)),
        );
        row.set(
            "updated_at",
            FieldValue::Integer(assessment.assessed_at.unix_millis().unwrap_or(0)),
        );
        row.set(
            "subject_entity_type",
            FieldValue::Text(tag(&assessment.subject.entity_type)),
        );
        row.set(
            "subject_entity_id",
            FieldValue::Text(assessment.subject.entity_id.clone()),
        );
        row.set("dimension", FieldValue::Text(tag(&assessment.dimension)));
        row.set("issue", FieldValue::Text(tag(&assessment.issue)));
        row.set("severity", FieldValue::Text(tag(&assessment.severity)));
        row.set(
            "detection_method",
            FieldValue::Text(assessment.detection_method.clone()),
        );
        row.set(
            "evaluated_at",
            FieldValue::Integer(assessment.assessed_at.unix_millis().unwrap_or(0)),
        );
        row.set(
            "algorithm_version",
            FieldValue::Text(assessment.algorithm_version.raw().to_string()),
        );
        // `detail_json` 装可选定位信息：受影响数/量、数据集、来源、说明。
        // 刻意不铺平成列——这几项并非每条评估都有，做成列会让「NULL」同时表示
        // 「没有」和「没统计」，而这两者在 §21.4 里含义不同。
        let detail = serde_json::json!({
            "affected_count": assessment.affected_count,
            "affected_size": assessment.affected_size.map(|size| size.to_string()),
            "dataset_id": assessment.dataset_id.map(|id| id.to_string()),
            "source_id": assessment.source_id.map(|id| id.to_string()),
            "note": assessment.note,
            "schema_version": assessment.schema_version.raw(),
        });
        row.set("detail_json", FieldValue::Text(detail.to_string()));
        row
    }

    /// `data_quality` 行 → 评估。
    ///
    /// 读不回七字段就报错而不是给 `None`：一条躺在库里的残缺评估会被
    /// [`QualityFramework::view`] 静默计入条数，那比读不出来更糟。
    fn from_row(row: &EntityRow) -> Result<QualityAssessment, JpaError> {
        let dimension = row
            .text("dimension")
            .and_then(dimension_from_tag)
            .ok_or_else(|| corrupt("dimension"))?;
        let issue = row
            .text("issue")
            .and_then(issue_from_tag)
            .ok_or_else(|| corrupt("issue"))?;
        let severity = row
            .text("severity")
            .and_then(IssueSeverity::parse)
            .ok_or_else(|| corrupt("severity"))?;
        let entity_type = row
            .text("subject_entity_type")
            .and_then(|text| {
                EntityType::ALL
                    .into_iter()
                    .find(|candidate| tag(candidate) == text)
            })
            .ok_or_else(|| corrupt("subject_entity_type"))?;
        let subject = EntityRef::new(
            entity_type,
            row.text("subject_entity_id")
                .unwrap_or_default()
                .to_string(),
        )
        .ok_or_else(|| corrupt("subject_entity_id"))?;
        let detection_method = row
            .text("detection_method")
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| corrupt("detection_method"))?
            .to_string();
        let assessed_at = Timestamp::from_unix_millis(
            row.integer("evaluated_at")
                .or_else(|| row.integer("created_at"))
                .unwrap_or(0),
        );
        let algorithm_version = VersionInfo::new(
            VersionComponent::Engine,
            row.text("algorithm_version").unwrap_or("0.0.0").to_string(),
        );
        let assessment_id = QualityAssessmentId::new();
        let mut assessment = QualityAssessment::new(
            assessment_id,
            subject,
            dimension,
            issue,
            severity,
            detection_method,
            assessed_at,
            algorithm_version,
        )
        .ok_or_else(|| corrupt("QualityAssessment::new 拒绝了该组合"))?;
        // 回读用库里的稳定标识覆盖临时 ID；解不开就保留临时值（宁可不复用身份，
        // 也不能把一条评估的 ID 归到另一条上）。
        if let Some(text) = row.text("id") {
            if let Ok(stable) = QualityAssessmentId::parse(text) {
                assessment.assessment_id = stable;
            }
        }
        // 可选定位信息从 `detail_json` 还原。解析失败不报错：那一项是可选的，
        // 但也不能把它当成「无影响」——保持 `None` 就是保持「未统计」。
        if let Some(detail) = row
            .text("detail_json")
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        {
            assessment.affected_count = detail
                .get("affected_count")
                .and_then(serde_json::Value::as_u64);
            assessment.dataset_id = detail
                .get("dataset_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|text| DatasetId::parse(text).ok());
            assessment.source_id = detail
                .get("source_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|text| DataSourceId::parse(text).ok());
            assessment.note = detail
                .get("note")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
        }
        Ok(assessment)
    }

    /// 写入一条评估。
    pub fn record(
        &self,
        assessment: &QualityAssessment,
        workspace_id: WorkspaceId,
    ) -> Result<(), JpaError> {
        if !assessment.is_complete() {
            return Err(QueryError::InvalidLimits(
                "七字段不齐的评估不得落库：它无法被复核".to_string(),
            )
            .into_error("quality.record"));
        }
        self.storage
            .metadata()
            .put(&Self::to_row(assessment, workspace_id))
            .map_err(|error| JpaError::storage_failure(error.to_string()))
    }

    /// 批量写入（单事务）。
    pub fn record_many(
        &self,
        assessments: &[QualityAssessment],
        workspace_id: WorkspaceId,
    ) -> Result<u64, JpaError> {
        let rows: Vec<EntityRow> = assessments
            .iter()
            .map(|assessment| Self::to_row(assessment, workspace_id))
            .collect();
        self.storage
            .metadata()
            .put_many(&rows)
            .map_err(|error| JpaError::storage_failure(error.to_string()))
    }

    /// 列出某对象的全部评估。
    pub fn list_for(
        &self,
        workspace_id: WorkspaceId,
        entity_type: EntityType,
        entity_id: &str,
    ) -> Result<Vec<QualityAssessment>, JpaError> {
        let query = jpa_storage::EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_filter(ColumnFilter::text("subject_entity_type", tag(&entity_type)))
            .with_filter(ColumnFilter::text("subject_entity_id", entity_id))
            .with_sort(SortSpec::asc(crate::reader::ROWID))
            .with_page(
                jpa_kernel::PageRequest::new(1, jpa_kernel::MAX_PAGE_SIZE).unwrap_or_default(),
            );
        self.query_assessments(&query)
    }

    /// 列出某维度的全部评估。
    pub fn list_by_dimension(
        &self,
        workspace_id: WorkspaceId,
        dimension: QualityDimension,
    ) -> Result<Vec<QualityAssessment>, JpaError> {
        let query = jpa_storage::EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_filter(ColumnFilter::text("dimension", tag(&dimension)))
            .with_sort(SortSpec::asc(crate::reader::ROWID))
            .with_page(
                jpa_kernel::PageRequest::new(1, jpa_kernel::MAX_PAGE_SIZE).unwrap_or_default(),
            );
        self.query_assessments(&query)
    }

    /// 某数据集相关的全部评估（按 `detail_json.dataset_id` 收敛）。
    ///
    /// 这里必须走逐行过滤而不是 SQL `LIKE`：`detail_json` 是扩展列，谓词下推它
    /// 等于把 JSON 文本当结构化字段比较，一个 id 前缀相同的数据集就会被误收。
    pub fn list_for_dataset(
        &self,
        workspace_id: WorkspaceId,
        dataset_id: DatasetId,
    ) -> Result<Vec<QualityAssessment>, JpaError> {
        let query = jpa_storage::EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_sort(SortSpec::asc(crate::reader::ROWID))
            .with_page(
                jpa_kernel::PageRequest::new(1, jpa_kernel::MAX_PAGE_SIZE).unwrap_or_default(),
            );
        Ok(self
            .query_assessments(&query)?
            .into_iter()
            .filter(|assessment| assessment.dataset_id == Some(dataset_id))
            .collect())
    }

    fn query_assessments(
        &self,
        query: &jpa_storage::EntityQuery,
    ) -> Result<Vec<QualityAssessment>, JpaError> {
        let page = self
            .storage
            .metadata()
            .query(query)
            .map_err(|error| JpaError::storage_failure(error.to_string()))?;
        page.items.iter().map(Self::from_row).collect()
    }

    /// 聚合视图（§21.4 多条评估 → 一份可对外声明的质量结论）。
    pub fn view(&self, assessments: &[QualityAssessment]) -> QualityView {
        let report = QualityReport::from_assessments(assessments);
        // 综合状态取**最弱**落点：一条 Unavailable 就足以让整批数据不能对外，
        // 求平均会把「有一条彻底坏掉」抹平成「整体还行」。
        // 强弱序取 `QualityState::ALL` 的声明顺序（kernel 文档明写「由弱到强」），
        // 不在本层另拟一套序。
        let state = assessments
            .iter()
            .map(QualityAssessment::resulting_state)
            .min_by_key(|state| {
                u8::try_from(
                    QualityState::ALL
                        .iter()
                        .position(|candidate| candidate == state)
                        .unwrap_or(0),
                )
                .unwrap_or(0)
            })
            .unwrap_or(QualityState::Verified);
        QualityView {
            max_severity: report.max_severity,
            assessments: assessments.len(),
            report,
            state,
        }
    }

    /// 骨架清单。
    #[must_use]
    pub fn scaffold(&self) -> QualityScaffold {
        QualityScaffold::inspect()
    }
}

/// 行内容无法还原成合格评估。
fn corrupt(column: &str) -> JpaError {
    JpaError::corrupted_data(format!(
        "data_quality 行的 {column} 无法还原成合格的七字段评估"
    ))
    .with_operation("query.quality.from_row")
    .with_module("jpa-query")
}

/// 给 `Timestamp` 找一个「评估时刻」的缺省值。
#[must_use]
pub fn now_or(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

/// 构造一条评估的便捷入口（含可选定位信息）。
///
/// 单独提供这个函数是因为 `QualityAssessment::new` 有八个参数，调用方每次都要
/// 现编一个 `detection_method` 文案；本函数把「谁检测的」这一必填项显式提到签名里，
/// 不给默认值。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn assessment_of(
    finding: QualityFinding,
    detection_method: impl Into<String>,
    assessed_at: Timestamp,
    algorithm_version: impl Into<String>,
    dataset_id: Option<DatasetId>,
    source_id: Option<DataSourceId>,
    affected_count: Option<u64>,
) -> Option<QualityAssessment> {
    let mut assessment = finding.into_assessment(
        QualityAssessmentId::new(),
        detection_method,
        assessed_at,
        VersionInfo::new(VersionComponent::Engine, algorithm_version),
    )?;
    assessment.dataset_id = dataset_id;
    assessment.source_id = source_id;
    assessment.affected_count = affected_count;
    Some(assessment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::Severity;

    fn finding() -> QualityFinding {
        QualityFinding::new(
            EntityType::Event,
            "event-1",
            QualityDimension::Completeness,
            QualityIssue::MissingData,
            Severity::High,
        )
        .expect("四元组")
    }

    #[test]
    fn seven_fields_are_all_required_before_persisting() {
        // 发现阶段只有四字段，缺后三项就构造不出评估（§21.4「必须关联」）
        let draft = finding();
        assert!(
            draft
                .clone()
                .into_assessment(
                    QualityAssessmentId::new(),
                    "   ",
                    now_or(1),
                    VersionInfo::new(VersionComponent::Engine, "1.0.0"),
                )
                .is_none(),
            "检测方法是空串不得构造出评估"
        );
        assert!(
            draft
                .into_assessment(
                    QualityAssessmentId::new(),
                    "对比事件表行数与采集声明",
                    now_or(1),
                    VersionInfo::new(VersionComponent::Engine, "1.0.0"),
                )
                .is_some(),
            "补齐后三项即可构造"
        );
    }

    #[test]
    fn union_coverage_keeps_both_sources_and_marks_extensions() {
        let coverage = UnionIssue::coverage();
        // §21.3 的十一项必须一项不少
        assert_eq!(
            coverage
                .iter()
                .filter(|entry| matches!(entry.origin, IssueOrigin::Spec21_3 | IssueOrigin::Both))
                .count(),
            UnionIssue::SPEC_ITEMS
        );
        // JPA-09-002 的七项必须逐项可追踪
        for name in QualityIssue::JPA09_002_ITEMS {
            assert!(
                coverage.iter().any(|entry| entry.jpa09_002 == Some(name)),
                "JPA-09-002 的 {name} 在并集里没有落点"
            );
        }
        // 四项扩展必须被标注为扩展，而不是混进规范内条目
        let extensions: Vec<QualityIssue> = coverage
            .iter()
            .filter(|entry| entry.is_extension)
            .map(|entry| entry.issue)
            .collect();
        assert_eq!(extensions.len(), 4, "{extensions:?}");
        assert!(extensions.contains(&QualityIssue::DuplicateData));
        assert!(extensions.contains(&QualityIssue::InvalidUnit));
        assert_eq!(
            coverage.len(),
            UnionIssue::SPEC_ITEMS + 4,
            "并集 = 11 项规范内 + 4 项扩展"
        );
    }

    #[test]
    fn scaffold_reports_the_expected_cardinality() {
        let scaffold = QualityScaffold::inspect();
        assert_eq!(scaffold.dimensions, 9, "§21.2 九维度");
        assert_eq!(scaffold.spec_issues, 11, "§21.3 十一类问题");
        assert_eq!(scaffold.jpa09_002_items, 7);
        assert_eq!(scaffold.required_fields, 7, "§21.4 七字段");
        assert_eq!(scaffold.extensions, 4);
    }

    #[test]
    fn quality_state_is_not_derived_from_confidence() {
        // §21.5：同一份质量结论不得因为置信度不同而给出不同落点。
        // 这里用「无置信度入参」来证明：`resulting_state()` 的签名里根本没有
        // Confidence，反向亦然——QualityView 没有任何产出 Confidence 的方法。
        let assessment = assessment_of(
            finding(),
            "对比 GC Log 区间与事件表行数",
            now_or(1_700_000_000_000),
            "1.0.0",
            None,
            None,
            Some(12),
        )
        .expect("七字段构造");
        assert_eq!(assessment.resulting_state(), QualityState::Observed);
        let view = QualityFramework::new(in_memory()).view(std::slice::from_ref(&assessment));
        assert_eq!(view.state, QualityState::Observed);
        assert!(view.gates_publication(), "不完整仍是可讨论的观测");
        assert_eq!(
            view.report.dimension_count(QualityDimension::Completeness),
            1
        );
    }

    #[test]
    fn fatal_issue_blocks_publication_and_worst_state_wins() {
        let mut fatal = assessment_of(
            QualityFinding::new(
                EntityType::Event,
                "event-2",
                QualityDimension::Parseability,
                QualityIssue::CorruptedData,
                Severity::Critical,
            )
            .expect("四元组"),
            "SHA-256 与清单不符",
            now_or(2),
            "1.0.0",
            None,
            None,
            None,
        )
        .expect("构造");
        fatal.note = Some("整条记录进不了分析".to_string());
        let benign = assessment_of(
            finding(),
            "行数对账",
            now_or(3),
            "1.0.0",
            None,
            None,
            Some(1),
        )
        .expect("构造");
        let view = QualityFramework::new(in_memory()).view(&[benign.clone(), fatal.clone()]);
        assert_eq!(
            view.state,
            QualityState::Unavailable,
            "一条致命必须压过一条可讨论，取最弱而不是取平均"
        );
        assert!(!view.gates_publication());
        assert_eq!(view.report.max_severity, Severity::Critical);
    }

    #[test]
    fn persisted_assessment_round_trips_all_seven_fields() {
        let storage = migrated();
        let framework = QualityFramework::new(storage.clone());
        let workspace = WorkspaceId::new();
        let assessment = assessment_of(
            QualityFinding::new(
                EntityType::Thread,
                "thread-7",
                QualityDimension::Timeliness,
                QualityIssue::InvalidTimestamp,
                Severity::Medium,
            )
            .expect("四元组"),
            "检查事件时间是否落在采集时间之内",
            now_or(1_700_000_000_123),
            "0.3.0",
            None,
            None,
            Some(3),
        )
        .expect("构造");
        framework.record(&assessment, workspace).expect("落库");
        let back = framework
            .list_for(workspace, EntityType::Thread, "thread-7")
            .expect("回读");
        assert_eq!(back.len(), 1);
        let read = &back[0];
        assert_eq!(read.dimension, QualityDimension::Timeliness);
        assert_eq!(read.issue, QualityIssue::InvalidTimestamp);
        assert_eq!(read.severity, Severity::Medium);
        assert_eq!(read.subject.entity_id, "thread-7");
        assert_eq!(read.detection_method, "检查事件时间是否落在采集时间之内");
        assert_eq!(read.assessed_at.unix_millis(), Some(1_700_000_000_123));
        assert_eq!(read.algorithm_version.raw(), "0.3.0");
        assert!(read.is_complete());
    }

    #[test]
    fn incomplete_assessment_is_refused_before_write() {
        let storage = migrated();
        let framework = QualityFramework::new(storage);
        let mut broken =
            assessment_of(finding(), "方法名", now_or(1), "1.0.0", None, None, None).expect("构造");
        broken.dimension = QualityDimension::Unknown;
        let error = framework
            .record(&broken, WorkspaceId::new())
            .expect_err("七字段不齐不得落库");
        assert!(error.to_string().contains("七字段"), "{error}");
    }

    #[test]
    fn tag_lookup_rejects_invented_labels() {
        assert_eq!(dimension_from_tag("NOT_A_DIMENSION"), None);
        assert_eq!(
            issue_from_tag("MISSING_DATA").unwrap(),
            QualityIssue::MissingData
        );
        // Unknown 也在枚举里，但它在质量语义上不代表任何问题
        assert_eq!(issue_from_tag("UNKNOWN").unwrap(), QualityIssue::Unknown);
    }

    fn in_memory() -> Storage {
        Storage::in_memory(&jpa_storage::OpenOptions::default()).expect("内存库")
    }

    /// 内存库已含 schema：`OpenOptions::default().auto_migrate == true`，
    /// `Storage::in_memory` 内部就走 `migrate_to_schema`（JPA-07-005 §5.1）。
    fn migrated() -> Storage {
        in_memory()
    }
}
