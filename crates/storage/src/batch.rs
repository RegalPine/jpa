//! 写入批次与幂等（JPA-07-005 §11.3~§11.5）。
//!
//! 本模块是「跨存储一致性」的可执行载体。核心事实：**没有统一事务**，所以一切
//! 写入都必须经过可判定的中间态，并且每个中间态都要有明确恢复动作：
//!
//! ```text
//! PREPARING ──写临时文件──▶ FILES_WRITTEN ──原子发布──▶ FILE_PUBLISHED ──提交 SQLite──▶ COMMITTED
//!      │                        │                             │
//!      └ 清理临时文件            └ 重算校验后继续或清理          └ 补做数据库提交
//! ```
//!
//! 另外两个从数据库侧看得到、从文件系统看不到的态（`ORPHAN_FILE` / `MISSING_FILE`）
//! 只在恢复扫描时产生，因此它们**不是**正常状态机的一站，而是恢复结论
//! （§11.5「异常恢复」五条），用 [`BatchRecovery`] 表达。
//!
//! 幂等键（§11.4）= `dataset_id + batch_id + source_id + record_id`，落在
//! [`IdempotencyKey`]，四段全部必填——少任一段都会让「重复提交同一批次」在某些
//! 场景下静默产生重复数据。

use serde::{Deserialize, Serialize};

use jpa_kernel::{DataSourceId, DatasetId, TaskId, Timestamp};

use crate::error::{StorageFailure, StorageResult};
use crate::manifest::DatasetManifest;

/// 批次标识（UUIDv7 字符串化后的强类型，避免与 record id 混用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BatchId(jpa_kernel::Uuid);

impl BatchId {
    /// 新生成一个批次标识。
    pub fn new() -> Self {
        Self(jpa_kernel::Uuid::now_v7())
    }

    /// 从字符串解析。
    pub fn parse(input: &str) -> StorageResult<Self> {
        jpa_kernel::Uuid::parse_str(input.trim())
            .map(Self)
            .map_err(|e| {
                StorageFailure::Database(format!("batch_id 非法: {e}"))
                    .into_storage("batch_id.parse")
            })
    }

    /// 文本形式。
    pub fn as_str(&self) -> String {
        self.0.to_string()
    }
}

impl Default for BatchId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for BatchId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.as_str())
    }
}

/// 批次状态（§11.5 流程与恢复条目逐条对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BatchState {
    /// 已登记，尚未写文件
    #[default]
    Preparing,
    /// 临时文件已写完并通过校验（尚未发布）
    FilesWritten,
    /// 文件已原子发布到正式目录，数据库尚未提交
    FilePublished,
    /// 数据库已提交，批次对外可见
    Committed,
    /// 已回滚（临时文件已清理）
    RolledBack,
}

impl BatchState {
    /// 正常流程的五个状态。
    pub const ALL: [BatchState; 5] = [
        BatchState::Preparing,
        BatchState::FilesWritten,
        BatchState::FilePublished,
        BatchState::Committed,
        BatchState::RolledBack,
    ];

    /// 数据库标签。
    pub const fn label(self) -> &'static str {
        match self {
            BatchState::Preparing => "PREPARING",
            BatchState::FilesWritten => "FILES_WRITTEN",
            BatchState::FilePublished => "FILE_PUBLISHED",
            BatchState::Committed => "COMMITTED",
            BatchState::RolledBack => "ROLLED_BACK",
        }
    }

    /// 解析标签。
    pub fn parse(label: &str) -> Option<Self> {
        BatchState::ALL
            .iter()
            .copied()
            .find(|state| state.label() == label)
    }

    /// 该状态的文件是否已经不可见地落在正式目录之外。
    ///
    /// 恢复扫描据此决定「可以安全清理」还是「必须先去校验」。
    pub const fn files_are_temporary(self) -> bool {
        matches!(self, BatchState::Preparing | BatchState::FilesWritten)
    }

    /// 该状态是否已经产生对外可见的数据。
    pub const fn is_visible(self) -> bool {
        matches!(self, BatchState::Committed)
    }

    /// 该状态是否必须走恢复流程（不可自行判定为成功或失败）。
    pub const fn needs_recovery(self) -> bool {
        matches!(
            self,
            BatchState::Preparing | BatchState::FilesWritten | BatchState::FilePublished
        )
    }
}

/// 恢复扫描对单个批次给出的结论（§11.5 异常恢复五条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchRecovery {
    /// PREPARING：临时文件仍在，可安全清理或续写
    CleanOrResumeTemp,
    /// FILES_WRITTEN：临时文件已校验，可继续发布
    PublishThenCommit,
    /// FILE_PUBLISHED：文件已发布但库未提交 → 校验文件后补做提交
    CompleteDatabaseCommit,
    /// COMMITTED：清单与文件都在 → 无操作
    Nothing,
    /// ORPHAN_FILE：磁盘上有文件但没有任何清单引用 → 回收
    ReclaimOrphanFile(String),
    /// MISSING_FILE：清单引用了不存在的文件 → 标记数据集损坏并阻止正常查询
    MarkMissingFile(String),
}

impl BatchRecovery {
    /// 结论标签（写入恢复报告与审计）。
    pub const fn label(&self) -> &'static str {
        match self {
            BatchRecovery::CleanOrResumeTemp => "clean_or_resume_temp",
            BatchRecovery::PublishThenCommit => "publish_then_commit",
            BatchRecovery::CompleteDatabaseCommit => "complete_database_commit",
            BatchRecovery::Nothing => "nothing",
            BatchRecovery::ReclaimOrphanFile(_) => "reclaim_orphan_file",
            BatchRecovery::MarkMissingFile(_) => "mark_missing_file",
        }
    }

    /// 该动作是否会删除数据（§16.4「自动恢复不能删除唯一原始数据」）。
    ///
    /// 只有 `RECLAIM_ORPHAN_FILE` 会删文件，且删的是**没有任何清单引用**的文件；
    /// 原始层文件另有不可变保护，见 [`crate::raw`]。
    pub const fn deletes_data(&self) -> bool {
        matches!(self, BatchRecovery::ReclaimOrphanFile(_))
    }

    /// 该动作是否必须把数据集标记为损坏。
    pub const fn corrupts_dataset(&self) -> bool {
        matches!(self, BatchRecovery::MarkMissingFile(_))
    }
}

/// §11.4 的四段幂等键。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct IdempotencyKey {
    /// 目标数据集
    pub dataset_id: DatasetId,
    /// 批次
    pub batch_id: BatchId,
    /// 来源文件
    pub source_id: DataSourceId,
    /// 记录
    pub record_id: String,
}

impl IdempotencyKey {
    /// 构造幂等键。四段全部必填，因此没有默认值可用。
    pub fn new(
        dataset_id: DatasetId,
        batch_id: BatchId,
        source_id: DataSourceId,
        record_id: impl Into<String>,
    ) -> Self {
        Self {
            dataset_id,
            batch_id,
            source_id,
            record_id: record_id.into(),
        }
    }

    /// 数据库唯一索引使用的稳定文本形式。
    pub fn as_storage_key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.dataset_id, self.batch_id, self.source_id, self.record_id
        )
    }
}

/// 一条批次记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchRecord {
    /// 批次标识
    pub batch_id: BatchId,
    /// 目标数据集
    pub dataset_id: DatasetId,
    /// 数据集版本（批次绑定版本，提交时才推进版本）
    pub dataset_version: u64,
    /// 触发本次写入的任务（离线导入可为 None）
    pub task_id: Option<TaskId>,
    /// 当前状态
    pub state: BatchState,
    /// 待写入的记录数
    pub expected_records: u64,
    /// 已落盘记录数
    pub written_records: u64,
    /// 临时文件相对路径
    pub temp_paths: Vec<String>,
    /// 已发布文件的清单（`FILE_PUBLISHED` 起有值）
    pub manifest: Option<DatasetManifest>,
    /// 批次内容指纹（§17.1 batch hash）
    pub batch_checksum: Option<String>,
    /// 登记时间
    pub created_at: Timestamp,
    /// 最后推进时间
    pub updated_at: Timestamp,
}

impl BatchRecord {
    /// 登记一个批次，状态为 PREPARING（§11.5 第 1 步）。
    pub fn preparing(
        batch_id: BatchId,
        dataset_id: DatasetId,
        dataset_version: u64,
        expected_records: u64,
        at: Timestamp,
    ) -> Self {
        Self {
            batch_id,
            dataset_id,
            dataset_version,
            task_id: None,
            state: BatchState::Preparing,
            expected_records,
            written_records: 0,
            temp_paths: Vec::new(),
            manifest: None,
            batch_checksum: None,
            created_at: at.clone(),
            updated_at: at,
        }
    }

    /// 校验状态跳转合法性。
    fn ensure_transition(from: BatchState, to: BatchState) -> StorageResult<()> {
        let allowed: &[BatchState] = match from {
            BatchState::Preparing => &[BatchState::FilesWritten, BatchState::RolledBack],
            BatchState::FilesWritten => &[BatchState::FilePublished, BatchState::RolledBack],
            BatchState::FilePublished => &[BatchState::Committed, BatchState::RolledBack],
            BatchState::Committed | BatchState::RolledBack => &[],
        };
        if allowed.contains(&to) {
            Ok(())
        } else {
            Err(StorageFailure::IllegalTransition {
                from: from.label().to_string(),
                to: to.label().to_string(),
            }
            .into_storage("batch.transition"))
        }
    }

    /// 内部状态跳转：只做状态机合法性校验，不做载荷校验。
    fn set_state(&mut self, target: BatchState, at: Timestamp) -> StorageResult<()> {
        if self.state != target {
            Self::ensure_transition(self.state, target)?;
            self.state = target;
        }
        self.updated_at = at;
        Ok(())
    }

    /// 推进到不携带提交义务的状态（回滚、临时文件写完）。
    ///
    /// `FILE_PUBLISHED` 与 `COMMITTED` **不能**从这里进入：两者各自要求
    /// 「清单已附」与「清单记录数与已写数一致」，绕开 [`BatchRecord::files_are_published`]
    /// / [`BatchRecord::committed`] 直达提交态就等于允许无 Manifest 提交，
    /// §11.5 的提交点会退化成一句状态字符串改写。
    pub fn advance_to(&mut self, target: BatchState, at: Timestamp) -> StorageResult<()> {
        if matches!(target, BatchState::FilePublished | BatchState::Committed) {
            return Err(StorageFailure::IllegalTransition {
                from: self.state.label().to_string(),
                to: format!("{}（须经专用提交方法）", target.label()),
            }
            .into_storage("batch.advance_to"));
        }
        self.set_state(target, at)
    }

    /// 记录一个临时文件。
    pub fn record_temp_file(&mut self, relative_path: impl Into<String>) {
        let path = relative_path.into();
        if !self.temp_paths.contains(&path) {
            self.temp_paths.push(path);
        }
    }

    /// 文件写完并给出指纹与清单，推进到 FILES_WRITTEN。
    pub fn files_are_written(
        &mut self,
        written: u64,
        checksum: impl Into<String>,
        at: Timestamp,
    ) -> StorageResult<()> {
        // 记录数不足不允许宣告写完：这会让「解析器提前退出」被当成成功批次
        if written < self.expected_records {
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::RecordCount,
                format!(
                    "批次 {} 期望 {} 条，实际 {} 条",
                    self.batch_id, self.expected_records, written
                ),
            )
            .into_storage("batch.files_are_written"));
        }
        self.written_records = written;
        self.batch_checksum = Some(checksum.into());
        self.set_state(BatchState::FilesWritten, at)
    }

    /// 文件已原子发布，附清单，推进到 FILE_PUBLISHED。
    pub fn files_are_published(
        &mut self,
        manifest: DatasetManifest,
        at: Timestamp,
    ) -> StorageResult<()> {
        manifest.ensure_ready_to_commit()?;
        if manifest.record_count != self.written_records {
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::Manifest,
                format!(
                    "批次清单记录数 {} 与已写记录数 {} 不符",
                    manifest.record_count, self.written_records
                ),
            )
            .into_storage("batch.files_are_published"));
        }
        self.manifest = Some(manifest);
        self.set_state(BatchState::FilePublished, at)
    }

    /// 数据库提交完成。
    pub fn committed(&mut self, at: Timestamp) -> StorageResult<()> {
        // 没有清单的批次不能宣告提交：提交点必须有可校验的清单（§11.5 第 5 步）
        if self.manifest.is_none() {
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::Manifest,
                format!("批次 {} 缺少清单，无法提交", self.batch_id),
            )
            .into_storage("batch.committed"));
        }
        self.set_state(BatchState::Committed, at)
    }

    /// 恢复扫描给出的结论（§11.5 五条异常恢复）。
    ///
    /// `file_exists` 描述清单引用的文件当前是否存在；不存在即 `MISSING_FILE`。
    pub fn recovery_action(&self, referenced_files_exist: bool) -> BatchRecovery {
        if !referenced_files_exist && self.manifest.is_some() {
            return BatchRecovery::MarkMissingFile(self.batch_id.as_str());
        }
        match self.state {
            BatchState::Preparing => BatchRecovery::CleanOrResumeTemp,
            BatchState::FilesWritten => BatchRecovery::PublishThenCommit,
            BatchState::FilePublished => BatchRecovery::CompleteDatabaseCommit,
            BatchState::Committed => BatchRecovery::Nothing,
            BatchState::RolledBack => BatchRecovery::CleanOrResumeTemp,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::DatasetFileEntry;
    use jpa_kernel::{ClockDomainId, RawUnit, TimeScale};

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_raw(
            millis,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn batch() -> BatchRecord {
        BatchRecord::preparing(BatchId::new(), DatasetId::new(), 1, 2, ts(0))
    }

    fn manifest_for(record: &BatchRecord, files: usize) -> DatasetManifest {
        let mut manifest =
            DatasetManifest::new(record.dataset_id, record.dataset_version, "s", ts(1));
        for index in 0..files {
            manifest.push_file(DatasetFileEntry::columnar(
                format!("data/batch-{}.col", index),
                1,
                128,
                "sha256:aa",
            ));
        }
        manifest
    }

    #[test]
    fn batch_state_labels_round_trip_and_cover_five_steps() {
        assert_eq!(BatchState::ALL.len(), 5);
        for state in BatchState::ALL {
            assert_eq!(BatchState::parse(state.label()), Some(state));
        }
        assert_eq!(BatchState::default(), BatchState::Preparing);
        assert!(BatchState::Preparing.files_are_temporary());
        assert!(
            !BatchState::FilePublished.files_are_temporary(),
            "已发布即非临时"
        );
        assert!(BatchState::Committed.is_visible());
        assert!(!BatchState::RolledBack.is_visible());
    }

    #[test]
    fn happy_path_walks_all_four_steps_in_order() {
        let mut record = batch();
        record.record_temp_file("tmp/batch/a.col");
        record.record_temp_file("tmp/batch/a.col");
        assert_eq!(record.temp_paths.len(), 1, "重复登记同一临时文件不应翻倍");

        // 顺序倒着走必须失败
        assert!(record.committed(ts(1)).is_err());

        record.files_are_written(2, "sha256:batch", ts(1)).unwrap();
        assert_eq!(record.state, BatchState::FilesWritten);
        assert!(record.batch_checksum.is_some());

        let manifest = manifest_for(&record, 2);
        record.files_are_published(manifest.clone(), ts(2)).unwrap();
        assert_eq!(record.state, BatchState::FilePublished);
        assert!(record.manifest.is_some());

        record.committed(ts(3)).unwrap();
        assert_eq!(record.state, BatchState::Committed);
        // 提交后不可再推进
        assert!(record.advance_to(BatchState::RolledBack, ts(4)).is_err());
    }

    #[test]
    fn short_write_is_not_treated_as_success() {
        let mut record = batch();
        let error = record
            .files_are_written(1, "sha256:batch", ts(1))
            .expect_err("少写一条不得宣告写完");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::CorruptedData);
        assert!(record.temp_paths.is_empty());
    }

    #[test]
    fn commit_requires_manifest_and_count_agreement() {
        let mut record = batch();
        record.files_are_written(2, "sha256:b", ts(1)).unwrap();
        // 无清单直接提交
        assert!(record.advance_to(BatchState::FilePublished, ts(2)).is_err());
        let mut short = manifest_for(&record, 1);
        // 清单记录数 1，已写 2 → 不符
        short.record_count = 1;
        let error = record
            .files_are_published(short, ts(2))
            .expect_err("清单与批次不符");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::CorruptedData);
    }

    #[test]
    fn recovery_actions_match_spec_five_cases() {
        let record = batch();
        assert_eq!(
            record.recovery_action(true),
            BatchRecovery::CleanOrResumeTemp
        );

        let mut written = batch();
        written.files_are_written(2, "sha256:b", ts(1)).unwrap();
        assert_eq!(
            written.recovery_action(true),
            BatchRecovery::PublishThenCommit
        );

        let mut published = written.clone();
        published
            .files_are_published(manifest_for(&written, 2), ts(2))
            .unwrap();
        assert_eq!(
            published.recovery_action(true),
            BatchRecovery::CompleteDatabaseCommit
        );

        let mut committed = published.clone();
        committed.committed(ts(3)).unwrap();
        assert_eq!(committed.recovery_action(true), BatchRecovery::Nothing);

        // 清单引用文件丢失 → MISSING_FILE，且必须导致损坏标记
        let missing = published.recovery_action(false);
        assert!(matches!(missing, BatchRecovery::MarkMissingFile(_)));
        assert!(missing.corrupts_dataset());
        assert!(!missing.deletes_data());

        // ORPHAN_FILE 是扫描产物而非批次状态
        let orphan = BatchRecovery::ReclaimOrphanFile("data/x.col".into());
        assert!(orphan.deletes_data());
        assert!(!orphan.corrupts_dataset());
        assert_eq!(orphan.label(), "reclaim_orphan_file");
    }

    #[test]
    fn idempotency_key_needs_all_four_segments() {
        let dataset = DatasetId::new();
        let batch = BatchId::new();
        let source = DataSourceId::new();
        let key = IdempotencyKey::new(dataset, batch, source, "rec-1");
        assert_eq!(
            key.as_storage_key(),
            format!("{dataset}|{batch}|{source}|rec-1")
        );
        // 同键必须得到同字符串（唯一索引靠它去重）
        assert_eq!(
            key.as_storage_key(),
            IdempotencyKey::new(dataset, batch, source, "rec-1").as_storage_key()
        );
        // 任一段不同即为不同键
        assert_ne!(
            key.as_storage_key(),
            IdempotencyKey::new(dataset, batch, DataSourceId::new(), "rec-1").as_storage_key()
        );
        assert_ne!(
            key.as_storage_key(),
            IdempotencyKey::new(dataset, batch, source, "rec-2").as_storage_key()
        );
        assert_eq!(batch, BatchId::parse(&batch.as_str()).unwrap());
    }
}
