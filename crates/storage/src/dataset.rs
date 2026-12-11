//! Dataset 与版本（JPA-07-005 §13、计划 §8 WP-P2-010）。
//!
//! Dataset 是 P2 之后所有查询与分析的**唯一入口对象**：`query` 只能面向某个
//! `DatasetVersion` 取数（§13.4），这样「分析结果可复现 / 报告引用稳定 / 数据修改
//! 不静默改变历史结论」三条才成立。
//!
//! 七态状态机（§13.2）在本层是**可断言的转移表**而非注释：非法跳转返回
//! [`StorageFailure::IllegalTransition`]，因此不存在「DELETED 又被写回 READY」这类
//! 靠调用方自律避免的错误。

use serde::{Deserialize, Serialize};

use jpa_kernel::{DataSourceId, DatasetId, Timestamp, WorkspaceId};

use crate::error::{StorageFailure, StorageResult};
use crate::manifest::DatasetManifest;
use crate::metadata::{IntegrityState, TimeRangeRecord};

/// Dataset 状态（§13.2 七类，逐字对齐）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DatasetState {
    /// 已创建，尚未导入
    Created,
    /// 正在导入
    Ingesting,
    /// 就绪，可分析
    Ready,
    /// 部分可用（有已知缺口）
    Partial,
    /// 损坏（完整性校验失败）
    Corrupted,
    /// 已归档（文件可能移至冷存储，仍可恢复）
    Archived,
    /// 已删除（软删除优先，§15.4）
    #[default]
    Deleted,
}

impl DatasetState {
    /// §13.2 的七个取值。
    pub const ALL: [DatasetState; 7] = [
        DatasetState::Created,
        DatasetState::Ingesting,
        DatasetState::Ready,
        DatasetState::Partial,
        DatasetState::Corrupted,
        DatasetState::Archived,
        DatasetState::Deleted,
    ];

    /// 数据库存储标签。
    pub const fn label(self) -> &'static str {
        match self {
            DatasetState::Created => "CREATED",
            DatasetState::Ingesting => "INGESTING",
            DatasetState::Ready => "READY",
            DatasetState::Partial => "PARTIAL",
            DatasetState::Corrupted => "CORRUPTED",
            DatasetState::Archived => "ARCHIVED",
            DatasetState::Deleted => "DELETED",
        }
    }

    /// 从数据库标签解析。
    pub fn parse(label: &str) -> Option<Self> {
        DatasetState::ALL
            .iter()
            .copied()
            .find(|state| state.label() == label)
    }

    /// 该状态是否允许被查询接口读取（§17.3「禁止将损坏数据当成完整数据分析」）。
    ///
    /// `Partial` 允许读但必须带缺口声明：拒绝读会让用户以为工具坏了，
    /// 静默读则违反虚假精确（JPA-02-012 §3.6）。
    pub const fn is_queryable(self) -> bool {
        matches!(self, DatasetState::Ready | DatasetState::Partial)
    }

    /// 该状态是否允许再写入数据。
    pub const fn accepts_writes(self) -> bool {
        matches!(self, DatasetState::Created | DatasetState::Ingesting)
    }

    /// 合法转移表。
    ///
    /// 刻意**不放行** `Ready → Created`（重导入必须产生新版本，§13.3）与
    /// `Deleted → *`（删除是终态，恢复走归档而不是改写状态）。
    pub const fn allowed_targets(self) -> &'static [DatasetState] {
        match self {
            DatasetState::Created => &[
                DatasetState::Ingesting,
                DatasetState::Corrupted,
                DatasetState::Deleted,
            ],
            DatasetState::Ingesting => &[
                DatasetState::Ready,
                DatasetState::Partial,
                DatasetState::Corrupted,
                DatasetState::Deleted,
            ],
            DatasetState::Ready => &[
                DatasetState::Partial,
                DatasetState::Corrupted,
                DatasetState::Archived,
                DatasetState::Deleted,
            ],
            DatasetState::Partial => &[
                DatasetState::Ready,
                DatasetState::Corrupted,
                DatasetState::Archived,
                DatasetState::Deleted,
            ],
            DatasetState::Corrupted => &[
                DatasetState::Ingesting,
                DatasetState::Archived,
                DatasetState::Deleted,
            ],
            DatasetState::Archived => &[DatasetState::Ready, DatasetState::Deleted],
            DatasetState::Deleted => &[],
        }
    }

    /// 判定一次跳转是否合法。
    pub fn can_transition_to(self, target: Self) -> bool {
        let targets = self.allowed_targets();
        let mut index = 0;
        while index < targets.len() {
            if targets[index] == target {
                return true;
            }
            index += 1;
        }
        false
    }
}

/// 数据集类型（§13.1 `Dataset Type`）。
///
/// 取值来自 JPA-02-012 §5.1 的数据分类，不按文件后缀划分——同一份 JFR 既可能
/// 落成 profile 数据集也可能落成 event 数据集，取决于导入时选了哪条解析路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DatasetType {
    /// 指标时间序列
    Metric,
    /// 统一事件
    Event,
    /// Profile 与样本
    Profile,
    /// Trace 与 Span
    Trace,
    /// 线程快照
    Thread,
    /// 堆对象图
    Heap,
    /// GC 事件
    Gc,
    /// 诊断发现与分析结果
    Analysis,
    /// 混合（多来源一次导入）
    Mixed,
    /// 未记录
    #[default]
    Unknown,
}

impl DatasetType {
    /// 全部取值（9 + 未记录）。
    pub const ALL: [DatasetType; 10] = [
        DatasetType::Metric,
        DatasetType::Event,
        DatasetType::Profile,
        DatasetType::Trace,
        DatasetType::Thread,
        DatasetType::Heap,
        DatasetType::Gc,
        DatasetType::Analysis,
        DatasetType::Mixed,
        DatasetType::Unknown,
    ];

    /// 数据库标签。
    pub const fn label(self) -> &'static str {
        match self {
            DatasetType::Metric => "METRIC",
            DatasetType::Event => "EVENT",
            DatasetType::Profile => "PROFILE",
            DatasetType::Trace => "TRACE",
            DatasetType::Thread => "THREAD",
            DatasetType::Heap => "HEAP",
            DatasetType::Gc => "GC",
            DatasetType::Analysis => "ANALYSIS",
            DatasetType::Mixed => "MIXED",
            DatasetType::Unknown => "UNKNOWN",
        }
    }

    /// 解析标签。
    pub fn parse(label: &str) -> Option<Self> {
        DatasetType::ALL
            .iter()
            .copied()
            .find(|kind| kind.label() == label)
    }
}

/// 一条 Dataset 记录（§13.1 十项最小集全部落地）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetRecord {
    /// 1/10 Dataset ID
    pub id: DatasetId,
    /// 所属工作区（§6.1 workspace_id）
    pub workspace_id: WorkspaceId,
    /// 2/10 Dataset Type
    pub dataset_type: DatasetType,
    /// 3/10 来源引用（可多个：一次导入常同时产生 JFR + GC Log）
    pub source_references: Vec<DataSourceId>,
    /// 4/10 模型版本（§25.3「数据模型必须有 Schema Version」）
    pub schema_version: i64,
    /// 5/10 当前 Manifest（存储位置的清单即数据位置）
    pub manifest: Option<DatasetManifest>,
    /// 6/10 记录数
    pub record_count: u64,
    /// 7/10 时间范围
    pub time_range: TimeRangeRecord,
    /// 8/10 JVM 身份（§13.1 要求；跨 JVM 数据集为 None）
    pub jvm_instance_id: Option<jpa_kernel::JvmInstanceId>,
    /// 9/10 数据质量
    pub quality: IntegrityState,
    /// 10/10 数据集版本（§13.3，从 1 起递增）
    pub dataset_version: u64,
    /// 状态
    pub state: DatasetState,
    /// 创建时间
    pub created_at: Timestamp,
    /// 更新时间
    pub updated_at: Timestamp,
    /// 占用字节（含列式文件）
    pub size_bytes: u64,
}

impl DatasetRecord {
    /// 新建一个 CREATED 态数据集：版本 1、记录数 0、时间范围未知。
    pub fn created(
        id: DatasetId,
        workspace_id: WorkspaceId,
        dataset_type: DatasetType,
        schema_version: i64,
        at: Timestamp,
    ) -> Self {
        Self {
            id,
            workspace_id,
            dataset_type,
            source_references: Vec::new(),
            schema_version,
            manifest: None,
            record_count: 0,
            time_range: TimeRangeRecord::unknown(),
            jvm_instance_id: None,
            quality: IntegrityState::Unknown,
            dataset_version: 1,
            state: DatasetState::Created,
            created_at: at.clone(),
            updated_at: at,
            size_bytes: 0,
        }
    }

    /// 转移到目标状态；非法跳转直接拒绝。
    pub fn transition_to(&mut self, target: DatasetState) -> StorageResult<()> {
        if !self.state.can_transition_to(target) {
            return Err(StorageFailure::IllegalTransition {
                from: self.state.label().to_string(),
                to: target.label().to_string(),
            }
            .into_storage("dataset.transition"));
        }
        self.state = target;
        Ok(())
    }

    /// 记录一次导入结果并推进状态。
    ///
    /// `complete == true` 落 READY，否则落 PARTIAL —— 由调用方（导入器）显式声明，
    /// 本层不做「看记录数猜完整性」的启发式（JPA-02-012 §3.6）。
    pub fn mark_ingested(
        &mut self,
        records: u64,
        size_bytes: u64,
        time_range: TimeRangeRecord,
        complete: bool,
        at: Timestamp,
    ) -> StorageResult<()> {
        if !self.state.accepts_writes() {
            // 允许从 PARTIAL/READY 追加（新版本场景由 new_version 处理），这里只拦终态
            if matches!(self.state, DatasetState::Deleted | DatasetState::Archived) {
                return Err(StorageFailure::IllegalTransition {
                    from: self.state.label().to_string(),
                    to: "INGESTED".to_string(),
                }
                .into_storage("dataset.mark_ingested"));
            }
        }
        self.record_count = records;
        self.size_bytes = size_bytes;
        self.time_range = time_range;
        self.updated_at = at;
        let target = if complete {
            DatasetState::Ready
        } else {
            DatasetState::Partial
        };
        // 同态重记（READY → READY / PARTIAL → PARTIAL）不是非法跳转：
        // §11.3 允许一个版本由多个批次构成，每批提交都重记一次累计结果，
        // 判成非法跳转会让「向已就绪的数据集追加第二个批次」永远做不了。
        // 真正的非法跳转（如 DELETED → READY）仍由下面的状态机拦住。
        if self.state == target {
            return Ok(());
        }
        // 若当前仍是 CREATED，先走 INGESTING，保证状态机路径与真实过程一致
        if self.state == DatasetState::Created {
            self.transition_to(DatasetState::Ingesting)?;
        }
        self.transition_to(target)
    }

    /// 依据 Manifest 推导完整性（§17.1 的 Manifest 校验项）。
    ///
    /// 只判两件确定事实：记录数是否吻合、时间范围是否自洽。不做概率推断。
    pub fn integrity_from_manifest(&self, manifest: &DatasetManifest) -> IntegrityState {
        if manifest.record_count != self.record_count {
            return IntegrityState::Invalid;
        }
        if !self.time_range.is_coherent() {
            return IntegrityState::Invalid;
        }
        if manifest.files.is_empty() && self.record_count > 0 {
            return IntegrityState::Invalid;
        }
        if self.state == DatasetState::Partial {
            return IntegrityState::Partial;
        }
        IntegrityState::Valid
    }

    /// 产生新版本（§13.3「重新解析不应覆盖旧版本」）。
    ///
    /// 返回的记录版本 +1、状态回到 CREATED，其余身份字段继承。
    pub fn new_version(&self, at: Timestamp) -> Self {
        Self {
            id: self.id,
            workspace_id: self.workspace_id,
            dataset_type: self.dataset_type,
            source_references: self.source_references.clone(),
            schema_version: self.schema_version,
            manifest: None,
            record_count: 0,
            time_range: TimeRangeRecord::unknown(),
            jvm_instance_id: self.jvm_instance_id,
            quality: IntegrityState::Unknown,
            dataset_version: self.dataset_version + 1,
            state: DatasetState::Created,
            created_at: at.clone(),
            updated_at: at,
            size_bytes: 0,
        }
    }

    /// 是否可被查询接口读取。
    pub const fn is_queryable(&self) -> bool {
        self.state.is_queryable()
    }
}

/// 数据集快照（§13.4：分析任务绑定明确的 Dataset Version）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetSnapshot {
    /// 数据集
    pub dataset_id: DatasetId,
    /// 被冻结的版本号
    pub dataset_version: u64,
    /// 该版本的 Manifest（快照即清单，事后无需再查数据库即可复现）
    pub manifest: DatasetManifest,
    /// 快照时间
    pub taken_at: Timestamp,
    /// 绑定该快照的分析任务
    pub analysis_task_id: Option<jpa_kernel::TaskId>,
}

impl DatasetSnapshot {
    /// 由当前数据集与其 Manifest 固化一份快照。
    pub fn take(
        dataset: &DatasetRecord,
        manifest: DatasetManifest,
        taken_at: Timestamp,
    ) -> Option<Self> {
        // 没有 Manifest 或记录数为 0 的数据集不构成可复现快照
        if manifest.files.is_empty() && dataset.record_count == 0 {
            return None;
        }
        Some(Self {
            dataset_id: dataset.id,
            dataset_version: dataset.dataset_version,
            manifest,
            taken_at,
            analysis_task_id: None,
        })
    }

    /// 快照与数据集当前版本是否仍一致（用于「分析结果是否已过期」判定）。
    pub fn still_matches(&self, dataset: &DatasetRecord) -> bool {
        self.dataset_id == dataset.id && self.dataset_version == dataset.dataset_version
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::{ClockDomainId, RawUnit, VersionComponent, VersionInfo};

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_raw(
            millis,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScaleFix::unix(),
        )
    }

    /// 小助手：避免在测试里重复写尺度枚举名。
    struct TimeScaleFix;
    impl TimeScaleFix {
        fn unix() -> jpa_kernel::TimeScale {
            jpa_kernel::TimeScale::UnixTime
        }
    }

    fn dataset() -> DatasetRecord {
        DatasetRecord::created(
            DatasetId::new(),
            WorkspaceId::new(),
            DatasetType::Gc,
            1,
            ts(100),
        )
    }

    #[test]
    fn dataset_state_is_seven_valued() {
        assert_eq!(DatasetState::ALL.len(), 7, "§13.2 是七态");
        for state in DatasetState::ALL {
            assert_eq!(DatasetState::parse(state.label()), Some(state));
        }
        assert_eq!(
            DatasetState::ALL
                .iter()
                .map(|s| s.label())
                .collect::<Vec<_>>()
                .len(),
            7
        );
    }

    #[test]
    fn illegal_transitions_are_rejected() {
        let mut record = dataset();
        assert_eq!(record.state, DatasetState::Created);
        // CREATED 不能直接 READY：必须经过 INGESTING
        assert!(record.transition_to(DatasetState::Ready).is_err());
        // CREATED 不能 ARCHIVED
        assert!(record.transition_to(DatasetState::Archived).is_err());
        record
            .transition_to(DatasetState::Ingesting)
            .expect("CREATED → INGESTING 合法");
        record
            .transition_to(DatasetState::Ready)
            .expect("INGESTING → READY 合法");
        // READY 不能回到 CREATED：重导入必须产生新版本（§13.3）
        assert!(record.transition_to(DatasetState::Created).is_err());
    }

    #[test]
    fn deleted_is_terminal() {
        let mut record = dataset();
        record
            .transition_to(DatasetState::Deleted)
            .expect("CREATED → DELETED 合法");
        for target in DatasetState::ALL {
            assert!(
                !record.state.can_transition_to(target),
                "DELETED 是终态，不得转向 {target:?}"
            );
        }
    }

    #[test]
    fn corrupted_dataset_is_not_queryable_but_recoverable() {
        let mut record = dataset();
        record.transition_to(DatasetState::Ingesting).unwrap();
        record.transition_to(DatasetState::Ready).unwrap();
        record.transition_to(DatasetState::Corrupted).unwrap();
        assert!(!record.is_queryable());
        // 重新解析：CORRUPTED → INGESTING 合法，且必须走新版本
        record
            .transition_to(DatasetState::Ingesting)
            .expect("损坏后可重新导入");
        let next = record.new_version(ts(200));
        assert_eq!(next.dataset_version, record.dataset_version + 1);
        assert_eq!(next.state, DatasetState::Created);
    }

    #[test]
    fn mark_ingested_drives_state_by_explicit_completeness() {
        let mut record = dataset();
        record
            .mark_ingested(1000, 4096, TimeRangeRecord::closed(10, 20), true, ts(150))
            .expect("CREATED 导入完成");
        assert_eq!(record.state, DatasetState::Ready);
        assert_eq!(record.record_count, 1000);

        let mut partial = dataset();
        partial
            .mark_ingested(800, 3072, TimeRangeRecord::closed(10, 20), false, ts(150))
            .expect("CREATED 部分导入");
        assert_eq!(partial.state, DatasetState::Partial);
        assert!(partial.is_queryable(), "PARTIAL 可读但必须带缺口声明");
    }

    #[test]
    fn integrity_from_manifest_catches_count_mismatch() {
        let mut record = dataset();
        record
            .mark_ingested(10, 100, TimeRangeRecord::closed(1, 5), true, ts(50))
            .unwrap();
        let mut manifest =
            DatasetManifest::new(record.id, record.dataset_version, "schema-1", ts(60));
        manifest.push_file(crate::manifest::DatasetFileEntry::columnar(
            "data/part-0.col",
            10,
            100,
            "sha256:abc",
        ));
        assert_eq!(
            record.integrity_from_manifest(&manifest),
            IntegrityState::Valid
        );
        // 记录数不符 → 必须 Invalid（不得降级为 Partial 蒙混过关）
        record.record_count = 9;
        assert_eq!(
            record.integrity_from_manifest(&manifest),
            IntegrityState::Invalid
        );
        // 空清单且有记录 → Invalid
        record.record_count = 10;
        let empty = DatasetManifest::new(record.id, record.dataset_version, "schema-1", ts(60));
        assert_eq!(
            record.integrity_from_manifest(&empty),
            IntegrityState::Invalid
        );
    }

    #[test]
    fn snapshot_freezes_version_and_detects_drift() {
        let mut record = dataset();
        record
            .mark_ingested(3, 30, TimeRangeRecord::closed(0, 3), true, ts(30))
            .unwrap();
        let mut manifest = DatasetManifest::new(record.id, 1, "schema-1", ts(31));
        manifest.push_file(crate::manifest::DatasetFileEntry::columnar(
            "p.col", 3, 30, "sha256:x",
        ));
        let snapshot =
            DatasetSnapshot::take(&record, manifest.clone(), ts(32)).expect("有文件有记录即可快照");
        assert!(snapshot.still_matches(&record));
        // 数据集产生新版本后，旧快照不再匹配（分析结果应标记为基于旧版本）
        let v2 = record.new_version(ts(40));
        assert!(!snapshot.still_matches(&v2));
        // 空数据集不可快照
        let blank = dataset();
        assert!(DatasetSnapshot::take(
            &blank,
            DatasetManifest::new(blank.id, 1, "s", ts(1)),
            ts(1)
        )
        .is_none());
    }

    #[test]
    fn dataset_type_labels_round_trip() {
        assert_eq!(DatasetType::ALL.len(), 10);
        for kind in DatasetType::ALL {
            assert_eq!(DatasetType::parse(kind.label()), Some(kind));
        }
        assert_eq!(DatasetType::default(), DatasetType::Unknown);
        // 版本信息只用于来源标注，不参与状态判定
        let version = VersionInfo::new(VersionComponent::Schema, "1.0.0");
        assert_eq!(version.raw(), "1.0.0");
    }
}
