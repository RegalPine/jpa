//! 导入事务：§11.5 跨存储一致性的两阶段登记（WP-P2-010）。
//!
//! ## 要解决的问题
//!
//! 一次导入同时动两类存储：**列式文件**（`datasets/` 下的分块文件）与
//! **SQLite 元数据**（`dataset` / `dataset_version` / `write_batch`）。两者之间
//! 没有统一事务（§11.5 原文），所以崩溃时必然存在中间态。本层不假装能消除窗口，
//! 而是把窗口**收窄成可判定的状态**并在崩溃后可确定恢复：
//!
//! ```text
//! 1 register(PREPARING)     ── 库里已有批次行，盘上无数据 → 清理临时文件即可
//! 2 files_are_written       ── 临时文件已校验，未发布 → 继续发布或清理
//! 3 files_are_published     ── 文件在正式目录，库未提交 → 校验后补做提交
//! 4 batches().commit(...)   ── 单事务写 Manifest + 批次状态 + 数据集版本
//! ```
//!
//! 第 4 步是**唯一的复合原子操作**（见 `BatchStore::commit`），因此
//! 「列式已写、SQLite 未提交」的窗口只存在于 3→4 之间，而该状态在
//! `write_batch.state = FILE_PUBLISHED` 上可见，`scan_incomplete()` 能扫到。
//!
//! ## 幂等（§11.4）
//!
//! [`IdempotencyKey`] 是四段键（数据集 / 批次 / 来源 / 记录）。同一个批次重放时
//! [`ImportTransaction::begin`] 返回 [`BeginOutcome::Replay`]，调用方据此跳过而不是
//! 再写一遍——重复导入产生新记录是 §4.2 的行为，重放同一批次产生重复数据则是缺陷。
//!
//! ## 为什么这里不直接写列式文件
//!
//! 写文件属于列式后端的职责（当前实装是 `jpa-storage::ColumnarEngine`，它持有
//! schema 与块参数；`jpa-data-format::ColumnarBackend` 是保留给 Arrow 的替换点，
//! 见 WP-P2-009 与 R-22/R-25）。本层只管**登记与推进**，接收者交回清单。
//! 这样列式后端换成 Arrow 时，两阶段登记与恢复逻辑不用改。
//!
//! 调用方参考：本层不写文件，因此单独使用它不会产出任何东西。现有的两个真实
//! 写入方是 `import_pipeline`（导入）与 [`crate::columnar_export`]（按需导出）。

use jpa_kernel::{DataSourceId, DatasetId, JpaError, Timestamp};
use jpa_storage::{
    BatchId, BatchRecord, BatchRecovery, BatchState, DatasetManifest, DatasetRecord,
    IdempotencyKey, Storage,
};

use crate::dataset_repository::storage_error;

/// `begin()` 的三种结论。
///
/// `Fresh` 装的是 `Box`：`ImportTransaction` 内嵌整条 `BatchRecord`（含清单与临时路径
/// 向量），而 `Replay` 只有一个 16 字节的 ID。不装箱的话，「跳过重放」这条最常见
/// 的轻路径也要按最重变体的尺寸分配栈空间。
#[derive(Debug, Clone)]
pub enum BeginOutcome {
    /// 新批次，已登记为 `PREPARING`
    Fresh(Box<ImportTransaction>),
    /// 同幂等键已提交过，调用方应跳过
    Replay(BatchId),
}

/// 一个进行中的导入批次（两阶段登记的句柄）。
///
/// `Drop` 不做任何事：中间态的处置必须是显式调用（`abort` 或走完 `commit`），
/// 靠析构函数回滚会让「提前 return」悄悄删掉已经发布到正式目录的文件。
#[derive(Debug, Clone)]
pub struct ImportTransaction {
    storage: Storage,
    record: BatchRecord,
}

impl ImportTransaction {
    /// 第 1 步：登记批次。
    ///
    /// 同 ID 批次已存在时按既有状态决定：已提交 → 视为重放；未提交 → 复用它继续
    /// （这让「崩溃后重新执行同一次导入」不需要调用方先手工清理批次行）。
    pub fn begin(
        storage: &Storage,
        dataset_id: DatasetId,
        dataset_version: u64,
        batch_id: BatchId,
        expected_records: u64,
        at: Timestamp,
    ) -> Result<BeginOutcome, JpaError> {
        let store = storage.batches();
        if let Some(existing) = store
            .get(batch_id)
            .map_err(|error| storage_error("import.get", &error))?
        {
            return if existing.state == BatchState::Committed {
                Ok(BeginOutcome::Replay(batch_id))
            } else {
                Ok(BeginOutcome::Fresh(Box::new(Self {
                    storage: storage.clone(),
                    record: existing,
                })))
            };
        }
        let draft =
            BatchRecord::preparing(batch_id, dataset_id, dataset_version, expected_records, at);
        let record = store
            .register(&draft)
            .map_err(|error| storage_error("import.register", &error))?;
        Ok(BeginOutcome::Fresh(Box::new(Self {
            storage: storage.clone(),
            record,
        })))
    }

    /// 登记一条记录的幂等键；返回 `false` 表示该记录已导入过，调用方应跳过它。
    pub fn claim_record(&self, source_id: DataSourceId, record_id: &str) -> Result<bool, JpaError> {
        let key = IdempotencyKey::new(
            self.record.dataset_id,
            self.record.batch_id,
            source_id,
            record_id,
        );
        let store = self.storage.batches();
        if store
            .idempotency_seen(&key)
            .map_err(|error| storage_error("import.seen", &error))?
        {
            return Ok(false);
        }
        store
            .mark_idempotency(&key, self.record.batch_id)
            .map_err(|error| storage_error("import.mark", &error))
    }

    /// 当前批次记录。
    #[must_use]
    pub fn record(&self) -> &BatchRecord {
        &self.record
    }

    /// 批次 ID。
    #[must_use]
    pub fn batch_id(&self) -> BatchId {
        self.record.batch_id
    }

    /// 记下临时文件（§11.5 第 2 步的可观测部分：恢复时需要知道该清理什么）。
    pub fn record_temp_file(&mut self, relative_path: impl Into<String>) {
        self.record.record_temp_file(relative_path);
    }

    /// 第 2 步：临时文件写完并校验通过。
    ///
    /// `written < expected` 会被 [`BatchRecord::files_are_written`] 拒绝——解析器
    /// 提前退出不能被记成成功批次，这是「假绿」最常见的入口。
    pub fn mark_files_written(
        &mut self,
        written: u64,
        checksum: impl Into<String>,
        at: Timestamp,
    ) -> Result<(), JpaError> {
        self.record
            .files_are_written(written, checksum, at.clone())
            .map_err(|error| storage_error("import.files_written", &error))?;
        self.storage
            .batches()
            .advance(&self.record, at)
            .map_err(|error| storage_error("import.advance", &error))
    }

    /// 第 3 步：文件已原子发布到正式目录，清单就绪（库仍未提交）。
    pub fn mark_files_published(
        &mut self,
        manifest: &DatasetManifest,
        at: Timestamp,
    ) -> Result<(), JpaError> {
        self.record
            .files_are_published(manifest.clone(), at.clone())
            .map_err(|error| storage_error("import.published", &error))?;
        self.storage
            .batches()
            .advance(&self.record, at)
            .map_err(|error| storage_error("import.advance", &error))
    }

    /// 第 4 步：提交点。一个事务里写 Manifest、批次状态与数据集版本。
    ///
    /// 注意闸门边界：[`jpa_storage::BatchStore::commit`] 只校**清单自洽**（条目计数、
    /// 行数合计、就绪判定），**不查文件是否真的在盘上**——它拿不到工作区布局。
    /// 「数据库说有三个文件、盘上一个都没有」这条最危险的组合只能由握着 `layout`
    /// 的调用方拦住（见 [`crate::columnar_export::ColumnarExporter::export`] 的在盘检查，
    /// 以及 [`RecoveryPlanner::scan`] 把已发生的该状态判为 `MarkMissingFile`）。
    ///
    /// `complete` 直接透传给存储层（JPA-02-012 §3.6）：**只有新的导入才能声明
    /// `true`**。列式导出不产生新数据，它必须把导出前已落库的完整性判定原样带过
    /// 提交点，否则一次后台重排会把 `PARTIAL` 数据集静默变成「完整可用」。
    pub fn commit(
        mut self,
        dataset: &DatasetRecord,
        manifest: &DatasetManifest,
        complete: bool,
        at: Timestamp,
    ) -> Result<BatchRecord, JpaError> {
        self.record
            .committed(at.clone())
            .map_err(|error| storage_error("import.committed", &error))?;
        self.storage
            .batches()
            .commit(
                self.record.batch_id,
                manifest,
                dataset,
                complete,
                at.clone(),
            )
            .map_err(|error| storage_error("import.commit", &error))?;
        self.storage
            .batches()
            .advance(&self.record, at)
            .map_err(|error| storage_error("import.advance", &error))?;
        Ok(self.record)
    }

    /// 回滚：把批次标记为已回滚并交出需要清理的临时文件相对路径。
    ///
    /// 刻意**不**在这里删文件：删除动作属于生命周期服务（要写审计、要过引用检查），
    /// 事务只管状态。
    pub fn abort(&mut self, at: Timestamp) -> Result<Vec<String>, JpaError> {
        let temp = self.record.temp_paths.clone();
        self.record
            .advance_to(BatchState::RolledBack, at.clone())
            .map_err(|error| storage_error("import.rollback", &error))?;
        self.storage
            .batches()
            .advance(&self.record, at)
            .map_err(|error| storage_error("import.advance", &error))?;
        Ok(temp)
    }
}

/// 中间态恢复：把「列式已写、SQLite 未提交」的批次按 §11.5 五条结论处置。
#[derive(Debug, Clone)]
pub struct RecoveryPlanner {
    storage: Storage,
}

/// 一条待处置批次及其结论。
#[derive(Debug, Clone, PartialEq)]
pub struct PendingBatch {
    /// 批次记录
    pub record: BatchRecord,
    /// 恢复结论
    pub action: BatchRecovery,
}

impl PendingBatch {
    /// 是否需要人工介入（补提交与标记损坏都可能影响用户可见数据）。
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.action,
            BatchRecovery::CompleteDatabaseCommit | BatchRecovery::MarkMissingFile(_)
        )
    }
}

impl RecoveryPlanner {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 扫描所有未完成批次并给出结论。
    ///
    /// 无副作用：只读 `write_batch` 与目录实况，不做任何状态推进，因此可以在
    /// 每次启动时重复调用。
    ///
    /// `referenced_files_exist` 由**盘上实况**决定而不是由批次自称：崩溃在
    /// `FILE_PUBLISHED` 之后时文件必须真的还在，否则结论是「标记损坏」而不是
    /// 「补做提交」。
    pub fn scan(&self) -> Result<Vec<PendingBatch>, JpaError> {
        let incomplete = self
            .storage
            .batches()
            .scan_incomplete()
            .map_err(|error| storage_error("recovery.scan", &error))?;
        let mut out = Vec::with_capacity(incomplete.len());
        for record in incomplete {
            let exists = match record.manifest.as_ref() {
                Some(manifest) => self.files_present(manifest)?,
                None => self.temp_present(&record),
            };
            let action = record.recovery_action(exists);
            out.push(PendingBatch { record, action });
        }
        Ok(out)
    }

    /// 执行可自动完成的动作：`FILES_WRITTEN` 且文件在 → 交给调用方补发布；
    /// `PREPARING` 且无文件 → 直接标记回滚。返回已处置的批次数。
    ///
    /// `FILE_PUBLISHED` 的补提交**不在这里做**，因为它需要完整的数据集记录
    /// （版本、记录数），那是导入器的上下文而不是恢复扫描能凭空补出的。
    /// 把这条边界写死，是为了不让恢复悄悄编造数据集字段。
    pub fn auto_resolve(&self, pending: &[PendingBatch], at: Timestamp) -> Result<usize, JpaError> {
        let mut resolved = 0;
        for item in pending {
            match item.action {
                BatchRecovery::CleanOrResumeTemp => {
                    let mut record = item.record.clone();
                    record
                        .advance_to(BatchState::RolledBack, at.clone())
                        .map_err(|error| storage_error("recovery.rollback", &error))?;
                    self.storage
                        .batches()
                        .advance(&record, at.clone())
                        .map_err(|error| storage_error("recovery.advance", &error))?;
                    resolved += 1;
                }
                BatchRecovery::Nothing => resolved += 1,
                _ => {}
            }
        }
        Ok(resolved)
    }

    /// 清单声明的文件是否都在盘上。
    fn files_present(&self, manifest: &DatasetManifest) -> Result<bool, JpaError> {
        let Some(layout) = self.storage.layout() else {
            // 内存存储没有目录概念：交由存储层的清单校验判定
            return Ok(true);
        };
        Ok(manifest
            .files
            .iter()
            .all(|entry| layout.root().join(&entry.relative_path).exists()))
    }

    /// 临时文件是否还在。
    fn temp_present(&self, record: &BatchRecord) -> bool {
        let Some(layout) = self.storage.layout() else {
            return !record.temp_paths.is_empty();
        };
        record
            .temp_paths
            .iter()
            .all(|path| layout.root().join(path).exists())
    }
}
