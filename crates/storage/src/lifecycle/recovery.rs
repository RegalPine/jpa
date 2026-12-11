//! 崩溃恢复处置（§16.4 启动检查 → 可执行动作）。
//!
//! [`crate::sqlite::backup`] 负责**发现**（`crash_scan` 的七项）与 §16.3 的**从备份恢复**；
//! 本模块负责把发现转成处置，并守住 §16.4 末句那条硬约束：
//!
//! > 自动恢复不能删除唯一原始数据。
//!
//! 落地方式是给每个动作打上「能否自动执行」的标记（[`RecoveryAction::is_auto`]）：
//!
//! - **自动执行**：清理 `temp/` 残留、回滚未发布的批次、补做数据库提交、把清单
//!   引用了缺失文件的数据集降级、重建可重建索引、WAL 检查点；
//! - **只报告不动手**：孤立文件（磁盘上有、清单里没有）。孤立文件可能是用户手动
//!   放进 `raw/` 的唯一副本，也可能是上一版清单的残留——本层**没有信息**区分二者，
//!   所以按最保守处理：报出来让人决定。这条判断不是保守主义，而是 §4.2「原始文件
//!   不得被覆盖/静默删除」的直接推论。
//!
//! 「补做数据库提交」能自动执行的前提是批次里带着清单：`FILE_PUBLISHED` 的语义就是
//! 「文件已发布、库未提交」，此时唯一正确的动作是把 §11.5 第 5~7 步跑完，而不是回滚
//! 已经发布的文件（那会造成「文件消失但用户以为成功」）。

use std::sync::Arc;

use jpa_kernel::{DatasetId, Timestamp};

use crate::batch::{BatchId, BatchRecord, BatchRecovery, BatchState};
use crate::dataset::DatasetState;
use crate::error::StorageResult;
use crate::sqlite::repository::SqliteStore;
use crate::traits::{BackupStore, BatchStore, CrashScan, DatasetStore, IndexStore};

/// 一条恢复动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    /// 清理临时文件（数量）
    PurgeTempFiles(u64),
    /// 重建缺失/不完整索引（索引名）
    RebuildIndexes(Vec<String>),
    /// 回滚未发布的批次并清理其临时文件
    RollbackBatch(BatchId, BatchRecovery),
    /// 补做数据库提交（§11.5 第 5~7 步）
    CompleteCommit(BatchId),
    /// 把数据集降级（原因写进报告）
    MarkDataset(DatasetId, DatasetState),
    /// WAL 残留需要检查点
    CheckpointWal,
    /// 保留孤立文件并报告（数量）
    PreserveOrphans(u64),
}

impl RecoveryAction {
    /// 动作标签（进恢复报告与审计）。
    pub fn label(&self) -> &'static str {
        match self {
            RecoveryAction::PurgeTempFiles(_) => "purge_temp_files",
            RecoveryAction::RebuildIndexes(_) => "rebuild_indexes",
            RecoveryAction::RollbackBatch(..) => "rollback_batch",
            RecoveryAction::CompleteCommit(_) => "complete_database_commit",
            RecoveryAction::MarkDataset(..) => "mark_dataset",
            RecoveryAction::CheckpointWal => "wal_checkpoint",
            RecoveryAction::PreserveOrphans(_) => "preserve_orphans",
        }
    }

    /// 是否允许自动执行（§16.4 末句的判定落点）。
    pub const fn is_auto(&self) -> bool {
        match self {
            RecoveryAction::PurgeTempFiles(_)
            | RecoveryAction::RebuildIndexes(_)
            | RecoveryAction::RollbackBatch(..)
            | RecoveryAction::CompleteCommit(_)
            | RecoveryAction::MarkDataset(..)
            | RecoveryAction::CheckpointWal => true,
            // 孤立文件可能是唯一原始数据，自动删除不可接受
            RecoveryAction::PreserveOrphans(_) => false,
        }
    }

    /// 该动作是否删除数据（自动路径只允许删临时文件）。
    pub const fn deletes_data(&self) -> bool {
        matches!(
            self,
            RecoveryAction::PurgeTempFiles(_) | RecoveryAction::RollbackBatch(..)
        )
    }
}

/// 一次恢复执行的结论。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryOutcome {
    /// 启动检查发现
    pub scan: CrashScan,
    /// 计划动作（含不可自动执行项）
    pub plan: Vec<RecoveryAction>,
    /// 已清理的临时文件数
    pub temp_removed: u64,
    /// 已重建的索引数
    pub indexes_rebuilt: u32,
    /// 已回滚的批次
    pub batches_rolled_back: Vec<BatchId>,
    /// 已补做提交的批次
    pub batches_committed: Vec<BatchId>,
    /// 已降级的数据集及其新状态
    pub datasets_marked: Vec<(DatasetId, DatasetState)>,
    /// 保留但需人工处置的孤立文件数
    pub orphans_preserved: u64,
    /// 未能自动完成的事项及原因
    pub needs_attention: Vec<String>,
    /// 本次恢复的执行时刻（§16.4 动作必须可追溯）
    pub recovered_at: Option<Timestamp>,
}

impl RecoveryOutcome {
    /// 是否已无需人工介入。
    pub fn is_resolved(&self) -> bool {
        self.needs_attention.is_empty() && self.orphans_preserved == 0
    }

    /// 计划中可自动执行的动作数。
    pub fn auto_action_count(&self) -> usize {
        self.plan.iter().filter(|action| action.is_auto()).count()
    }
}

/// 崩溃恢复编排器。
pub struct CrashRecovery {
    store: Arc<SqliteStore>,
    index: Arc<dyn IndexStore>,
}

impl std::fmt::Debug for CrashRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrashRecovery").finish_non_exhaustive()
    }
}

impl CrashRecovery {
    /// 绑定元数据仓储与索引管理。
    pub fn new(store: Arc<SqliteStore>, index: Arc<dyn IndexStore>) -> Self {
        Self { store, index }
    }

    /// 索引管理入口（恢复后供 doctor 复用）。
    pub fn index(&self) -> &Arc<dyn IndexStore> {
        &self.index
    }

    /// 只做检查不做处置（`jpa doctor` 的入口）。
    pub fn scan(&self) -> StorageResult<CrashScan> {
        BackupStore::crash_scan(&*self.store)
    }

    /// 检查 + 生成计划。
    pub fn plan(&self) -> StorageResult<(CrashScan, Vec<RecoveryAction>)> {
        let scan = self.scan()?;
        let plan = self.plan_for(&scan)?;
        Ok((scan, plan))
    }

    /// 由检查结果推导动作清单。
    fn plan_for(&self, scan: &CrashScan) -> StorageResult<Vec<RecoveryAction>> {
        let mut plan = Vec::new();
        if scan.temp_files > 0 {
            plan.push(RecoveryAction::PurgeTempFiles(scan.temp_files));
        }
        if !scan.incomplete_indexes.is_empty() {
            plan.push(RecoveryAction::RebuildIndexes(
                scan.incomplete_indexes.clone(),
            ));
        }
        // 批次：按 §11.5 五条结论分别决定「补做」还是「回滚」
        let mut in_flight = std::collections::BTreeSet::new();
        for batch_id in &scan.incomplete_batches {
            let Some(batch) = BatchStore::get(&*self.store, *batch_id)? else {
                plan.push(RecoveryAction::RollbackBatch(
                    *batch_id,
                    BatchRecovery::CleanOrResumeTemp,
                ));
                continue;
            };
            in_flight.insert(batch.dataset_id);
            let action = batch.recovery_action(self.batch_files_exist(&batch));
            match action {
                BatchRecovery::CompleteDatabaseCommit => {
                    plan.push(RecoveryAction::CompleteCommit(*batch_id))
                }
                BatchRecovery::MarkMissingFile(_) => {
                    plan.push(RecoveryAction::MarkDataset(
                        batch.dataset_id,
                        DatasetState::Corrupted,
                    ));
                    plan.push(RecoveryAction::RollbackBatch(*batch_id, action));
                }
                other => plan.push(RecoveryAction::RollbackBatch(*batch_id, other)),
            }
        }
        // 清单未完成的数据集：降到 PARTIAL（仍可查但必须带缺口声明）。
        // 但「还挂着未完批次」的数据集除外：它的终态由批次自己的 §11.5 结论
        // 决定，否则补提交（READY）之后紧跟一条降级会把成功写成缺口。
        for dataset_id in &scan.incomplete_manifests {
            if in_flight.contains(dataset_id) {
                continue;
            }
            plan.push(RecoveryAction::MarkDataset(
                *dataset_id,
                DatasetState::Partial,
            ));
        }
        if scan.missing_files > 0 {
            // 有清单引用了不存在的文件 → 受影响的数据集必须脱离可查询状态
            for record in self.datasets_with_missing_files()? {
                plan.push(RecoveryAction::MarkDataset(record.0, record.1));
            }
        }
        if scan.orphan_files > 0 {
            plan.push(RecoveryAction::PreserveOrphans(scan.orphan_files));
        }
        // WAL checkpoint 不属于 §16.4 列出的七项启动检查：只要数据库以 WAL
        // 模式打开就会存在 `.wal`，把它当成崩溃证据会让干净工作区每次
        // 启动都产生一个动作。它只是本轮确实写了中间态之后的收尾加固，
        // 因此放在计划末尾且仅在有其它动作时执行。
        if scan.wal_present && !plan.is_empty() {
            plan.push(RecoveryAction::CheckpointWal);
        }
        Ok(plan)
    }

    /// 批次登记的临时文件是否还在。
    fn batch_files_exist(&self, batch: &BatchRecord) -> bool {
        let Some(layout) = self.store.layout() else {
            // 内存库没有文件层：批次文件一律视为不存在，恢复走回滚而不是补提交
            return false;
        };
        if batch.temp_paths.is_empty() {
            // 没登记临时文件的批次，其发布产物由清单描述——这里只看清单
            return batch
                .manifest
                .as_ref()
                .map(|manifest| {
                    manifest
                        .files
                        .iter()
                        .all(|entry| layout.root().join(&entry.relative_path).exists())
                })
                .unwrap_or(true);
        }
        batch
            .temp_paths
            .iter()
            .all(|path| layout.root().join(path).exists())
    }

    /// 找出「清单引用了不存在文件」的数据集，返回应降级的目标状态。
    fn datasets_with_missing_files(&self) -> StorageResult<Vec<(DatasetId, DatasetState)>> {
        let Some(layout) = self.store.layout() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for row in self.store.all_rows("dataset")? {
            let Some(raw) = row.text("manifest_json") else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<crate::manifest::DatasetManifest>(raw) else {
                continue;
            };
            let Some(id) = DatasetId::parse(row.id().unwrap_or_default()).ok() else {
                continue;
            };
            // 只看数据文件：索引是可重建资产（§15.2），它的缺失不构成损坏
            let missing = manifest
                .data_files()
                .any(|entry| !layout.root().join(&entry.relative_path).exists());
            if missing {
                // §17.3：数据文件缺失必须让数据集脱离可查询状态（不是 PARTIAL，
                // 因为缺口大小未知，无法声明「少哪一段」）
                out.push((id, DatasetState::Corrupted));
            }
        }
        Ok(out)
    }

    /// 执行计划：只跑 `is_auto()` 为真的动作，其余进 `needs_attention`。
    pub fn run(&self, at: &Timestamp) -> StorageResult<RecoveryOutcome> {
        let (scan, plan) = self.plan()?;
        let mut outcome = RecoveryOutcome {
            scan: scan.clone(),
            plan: plan.clone(),
            recovered_at: Some(at.clone()),
            ..RecoveryOutcome::default()
        };
        for action in plan {
            match action {
                RecoveryAction::PurgeTempFiles(_) => self.purge_temp(&mut outcome),
                RecoveryAction::CheckpointWal => {
                    let conn = self.store.handles().lock_writer()?;
                    crate::sqlite::connection::checkpoint(&conn, false)?;
                    drop(conn);
                }
                RecoveryAction::RebuildIndexes(_) => {
                    outcome.indexes_rebuilt = self.index.ensure()?;
                }
                RecoveryAction::RollbackBatch(batch_id, _) => {
                    self.rollback_batch(batch_id, at, &mut outcome)?;
                }
                RecoveryAction::CompleteCommit(batch_id) => {
                    self.complete_commit(batch_id, at.clone(), &mut outcome)?;
                }
                RecoveryAction::MarkDataset(dataset_id, target) => {
                    self.mark_dataset(dataset_id, target, at.clone(), &mut outcome)?;
                }
                RecoveryAction::PreserveOrphans(count) => {
                    outcome.orphans_preserved += count;
                    outcome.needs_attention.push(format!(
                        "{count} 个孤立文件已保留：自动删除可能毁掉唯一原始数据（§16.4）"
                    ));
                }
            }
        }
        Ok(outcome)
    }

    /// 清理 `temp/` 下的一切（本层写临时文件的唯一位置是 §5.2 的 `temp/`）。
    ///
    /// 单个文件删不掉**不算恢复失败**：记进 `needs_attention` 后继续跑后续动作，
    /// 否则一个残留临时文件会把整轮启动检查中断在半路。
    fn purge_temp(&self, outcome: &mut RecoveryOutcome) {
        let Some(layout) = self.store.layout() else {
            return;
        };
        let files = crate::lifecycle::cleanup::list_dir_files(&layout.temp());
        let mut removed = 0_u64;
        for (relative, _size) in files {
            let path = layout.temp().join(&relative);
            let _ = crate::raw::artifact::clear_read_only(&path);
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => outcome
                    .needs_attention
                    .push(format!("临时文件 {relative} 删除失败：{e}")),
            }
        }
        outcome.temp_removed += removed;
    }

    /// 回滚批次：先删它自己的临时文件，再转 `ROLLED_BACK`。
    fn rollback_batch(
        &self,
        batch_id: BatchId,
        at: &Timestamp,
        outcome: &mut RecoveryOutcome,
    ) -> StorageResult<()> {
        let Some(mut batch) = BatchStore::get(&*self.store, batch_id)? else {
            outcome
                .needs_attention
                .push(format!("批次 {batch_id} 在库中不存在，仅清理临时目录"));
            return Ok(());
        };
        if let Some(layout) = self.store.layout() {
            for relative in &batch.temp_paths {
                let path = layout.root().join(relative);
                let _ = crate::raw::artifact::clear_read_only(&path);
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => outcome
                        .needs_attention
                        .push(format!("批次 {batch_id} 临时文件 {relative} 未删除: {e}")),
                }
            }
        }
        batch.advance_to(BatchState::RolledBack, at.clone())?;
        self.store.advance(&batch, at.clone())?;
        outcome.batches_rolled_back.push(batch_id);
        Ok(())
    }

    /// 补做数据库提交（§11.5 第 5~7 步）。
    fn complete_commit(
        &self,
        batch_id: BatchId,
        at: Timestamp,
        outcome: &mut RecoveryOutcome,
    ) -> StorageResult<()> {
        let Some(batch) = BatchStore::get(&*self.store, batch_id)? else {
            outcome
                .needs_attention
                .push(format!("批次 {batch_id} 不存在，无法补做提交"));
            return Ok(());
        };
        let Some(manifest) = batch.manifest.clone() else {
            outcome
                .needs_attention
                .push(format!("批次 {batch_id} 缺清单，拒绝补做提交"));
            return Ok(());
        };
        let Some(dataset) = DatasetStore::get(&*self.store, batch.dataset_id)? else {
            outcome.needs_attention.push(format!(
                "数据集 {} 不存在，批次 {batch_id} 无法补做提交",
                batch.dataset_id
            ));
            return Ok(());
        };
        // 清单引用的文件必须真在盘上，否则补提交就是把缺口写成「成功」
        if !self.batch_files_exist(&batch) {
            outcome.needs_attention.push(format!(
                "批次 {batch_id} 的发布文件不完整，改为标记数据集损坏"
            ));
            self.mark_dataset(batch.dataset_id, DatasetState::Corrupted, at, outcome)?;
            return Ok(());
        }
        // 补提交不重新判定完整性：导入器在崩前把数据集判成 PARTIAL（已知有缺口）时，
        // 恢复只能把「未写完的提交」补完，不得顺手抬成 READY——那会把一次数据事故
        // 洗成一次成功。停在 CREATED/INGESTING 才说明判定还没落库，此时文件已全部
        // 发布且清单自洽，按完成提交。CORRUPTED 不在此列：状态机会直接拒掉进
        // READY/PARTIAL 的任何跳转（§13.2），恢复路径不能拿损坏态当跳板。
        let complete = !matches!(dataset.state, DatasetState::Partial);
        self.store
            .commit(batch_id, &manifest, &dataset, complete, at.clone())?;
        outcome.batches_committed.push(batch_id);
        Ok(())
    }

    /// 降级数据集状态（按 §13.2 转移表挑一个合法目标）。
    fn mark_dataset(
        &self,
        dataset_id: DatasetId,
        wanted: DatasetState,
        at: Timestamp,
        outcome: &mut RecoveryOutcome,
    ) -> StorageResult<()> {
        let Some(record) = DatasetStore::get(&*self.store, dataset_id)? else {
            outcome
                .needs_attention
                .push(format!("数据集 {dataset_id} 不存在，跳过状态降级"));
            return Ok(());
        };
        if record.state == wanted {
            return Ok(());
        }
        let target = pick_target(record.state, wanted);
        let Some(target) = target else {
            outcome.needs_attention.push(format!(
                "数据集 {dataset_id} 处于 {}，无法转到 {wanted:?}，需人工处置",
                record.state.label()
            ));
            return Ok(());
        };
        self.store.set_state(dataset_id, target, at)?;
        outcome.datasets_marked.push((dataset_id, target));
        Ok(())
    }
}

/// 在 §13.2 转移表里找一个合法目标：优先用户想要的状态，其次 `CORRUPTED`，都不行则放弃。
///
/// 不发明「强制改状态」的后门——状态机是 §13.2 的硬约束，恢复流程也不能绕。
fn pick_target(current: DatasetState, wanted: DatasetState) -> Option<DatasetState> {
    if current.can_transition_to(wanted) {
        return Some(wanted);
    }
    if current.can_transition_to(DatasetState::Corrupted) {
        return Some(DatasetState::Corrupted);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{DatasetRecord, DatasetType};
    use crate::index::SqliteIndexStore;
    use crate::layout::WorkspaceLayout;
    use crate::manifest::{DatasetFileEntry, DatasetManifest};
    use crate::sqlite::connection::{OpenOptions, SqliteHandles};
    use crate::sqlite::migration::INDEXES;
    use jpa_kernel::WorkspaceId;

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    struct Fixture {
        dir: std::path::PathBuf,
        layout: WorkspaceLayout,
        sqlite: Arc<SqliteStore>,
        recovery: CrashRecovery,
    }

    fn fixture(tag: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("jpa-recovery-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = SqliteHandles::open(&layout.database(), &OpenOptions::default())
            .unwrap()
            .shared();
        let sqlite = Arc::new(SqliteStore::new(handles.clone()));
        let index: Arc<dyn IndexStore> = Arc::new(SqliteIndexStore::new(handles));
        let recovery = CrashRecovery::new(sqlite.clone(), index);
        Fixture {
            dir,
            layout,
            sqlite,
            recovery,
        }
    }

    fn dataset(kind: DatasetType) -> DatasetRecord {
        let mut record = DatasetRecord::created(
            DatasetId::new(),
            WorkspaceId::new(),
            kind,
            crate::error::SUPPORTED_SCHEMA_VERSION,
            ts(1),
        );
        // 导入进行中的数据集才可能有未完批次
        record.state = DatasetState::Ingesting;
        record
    }

    #[test]
    fn clean_workspace_needs_no_action() {
        let fx = fixture("clean");
        let (scan, plan) = fx.recovery.plan().unwrap();
        assert!(scan.is_clean(), "{scan:?}");
        assert!(plan.is_empty(), "干净工作区不该产生动作：{plan:?}");
        let outcome = fx.recovery.run(&ts(2)).unwrap();
        assert!(outcome.is_resolved());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn crash_mid_commit_is_completed_not_rolled_back() {
        let fx = fixture("mid-commit");
        let record = dataset(DatasetType::Profile);
        fx.sqlite.create(&record).unwrap();
        // 文件已发布到 datasets/，批次停在 FILE_PUBLISHED
        std::fs::write(fx.layout.datasets().join("pub.col"), b"published").unwrap();
        let mut manifest = DatasetManifest::new(record.id, 1, "s", ts(1));
        manifest.push_file(DatasetFileEntry::columnar(
            "datasets/pub.col",
            9,
            9,
            "sha256:aa",
        ));
        let mut batch = BatchRecord::preparing(BatchId::new(), record.id, 1, 9, ts(1));
        fx.sqlite.register(&batch).unwrap();
        // 沿真实状态机推到 FILE_PUBLISHED（模拟「rename 成功但数据库提交未落地」）：
        // 直接跳状态会让 written_records 留在 0，清单校验就该报错而不是被绕过
        batch.files_are_written(9, "sha256:aa", ts(1)).unwrap();
        fx.sqlite.advance(&batch, ts(1)).unwrap();
        batch.files_are_published(manifest, ts(2)).unwrap();
        let published = batch.clone();
        fx.sqlite.advance(&published, ts(2)).unwrap();

        let (scan, plan) = fx.recovery.plan().unwrap();
        assert_eq!(scan.incomplete_batches.len(), 1);
        assert!(
            plan.iter()
                .any(|action| matches!(action, RecoveryAction::CompleteCommit(_))),
            "已发布文件必须补做提交而不是回滚：{plan:?}"
        );

        let outcome = fx.recovery.run(&ts(3)).unwrap();
        assert_eq!(outcome.batches_committed, vec![batch.batch_id]);
        assert!(outcome.batches_rolled_back.is_empty());
        assert!(
            outcome.datasets_marked.is_empty(),
            "补提交同时不应降级数据集：plan={plan:?} outcome={outcome:?}"
        );
        assert!(
            fx.layout.datasets().join("pub.col").exists(),
            "补提交不得删文件"
        );
        let reread = DatasetStore::get(&*fx.sqlite, record.id).unwrap().unwrap();
        assert_eq!(reread.record_count, 9, "补提交要把记录数写回数据集");
        assert_eq!(reread.state, DatasetState::Ready, "补提交后数据集必须可查");
        assert_eq!(reread.dataset_version, 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn preparing_batch_is_rolled_back_and_temp_is_purged() {
        let fx = fixture("preparing");
        let record = dataset(DatasetType::Gc);
        fx.sqlite.create(&record).unwrap();
        let mut batch = BatchRecord::preparing(BatchId::new(), record.id, 1, 5, ts(1));
        std::fs::write(fx.layout.temp().join("half.col"), b"junk").unwrap();
        batch.record_temp_file("temp/half.col");
        fx.sqlite.register(&batch).unwrap();

        let outcome = fx.recovery.run(&ts(2)).unwrap();
        assert_eq!(outcome.batches_rolled_back, vec![batch.batch_id]);
        assert!(
            !fx.layout.temp().join("half.col").exists(),
            "回滚要清临时文件"
        );
        assert_eq!(
            BatchStore::get(&*fx.sqlite, batch.batch_id)
                .unwrap()
                .unwrap()
                .state,
            BatchState::RolledBack
        );
        assert_eq!(outcome.temp_removed, 1, "temp 目录残留一并清理");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn missing_files_downgrade_dataset_and_orphans_are_preserved() {
        let fx = fixture("missing");
        let mut record = dataset(DatasetType::Heap);
        record.state = DatasetState::Ready;
        let mut manifest = DatasetManifest::new(record.id, 1, "s", ts(1));
        manifest.push_file(DatasetFileEntry::columnar(
            "datasets/gone.col",
            3,
            3,
            "sha256:aa",
        ));
        record.manifest = Some(manifest);
        record.record_count = 3;
        fx.sqlite.create(&record).unwrap();
        // 一个没有任何清单引用的孤立文件
        std::fs::write(fx.layout.datasets().join("orphan.col"), b"orphan").unwrap();

        let scan = fx.recovery.scan().unwrap();
        assert_eq!(scan.missing_files, 1);
        assert_eq!(scan.orphan_files, 1);

        let outcome = fx.recovery.run(&ts(5)).unwrap();
        assert!(
            outcome
                .datasets_marked
                .iter()
                .any(|(id, state)| *id == record.id && *state == DatasetState::Corrupted),
            "清单引用缺失文件必须降级为损坏：{:?}",
            outcome.datasets_marked
        );
        assert_eq!(outcome.orphans_preserved, 1, "孤立文件只报告不删除");
        assert!(
            fx.layout.datasets().join("orphan.col").exists(),
            "§16.4 不得删唯一数据"
        );
        assert!(!outcome.is_resolved());
        assert!(outcome
            .needs_attention
            .iter()
            .any(|item| item.contains("孤立")));
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn incomplete_indexes_are_rebuilt_and_state_machine_is_not_bypassed() {
        let fx = fixture("indexes");
        fx.recovery.index().ensure().unwrap();
        let name = INDEXES[0].name;
        fx.recovery.index().drop_index(name).unwrap();
        let outcome = fx.recovery.run(&ts(6)).unwrap();
        assert!(outcome.indexes_rebuilt >= 1, "{outcome:?}");

        // 转移表不可绕过：DELETED 是终态，恢复不得把它拉回 READY
        let mut record = dataset(DatasetType::Profile);
        record.state = DatasetState::Deleted;
        fx.sqlite.create(&record).unwrap();
        let mut outcome = RecoveryOutcome::default();
        fx.recovery
            .mark_dataset(record.id, DatasetState::Partial, ts(7), &mut outcome)
            .unwrap();
        assert!(outcome.datasets_marked.is_empty());
        assert!(outcome
            .needs_attention
            .iter()
            .any(|item| item.contains("人工")));
        assert_eq!(
            DatasetStore::get(&*fx.sqlite, record.id)
                .unwrap()
                .unwrap()
                .state,
            DatasetState::Deleted,
            "终态不得被恢复流程改写"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn action_classification_holds_the_hard_constraint() {
        assert!(RecoveryAction::PurgeTempFiles(3).is_auto());
        assert!(RecoveryAction::RebuildIndexes(vec!["i".into()]).is_auto());
        assert!(
            !RecoveryAction::PreserveOrphans(1).is_auto(),
            "孤立文件不得自动删"
        );
        assert!(
            !RecoveryAction::CheckpointWal.deletes_data(),
            "检查点不删数据"
        );
        assert!(
            RecoveryAction::RollbackBatch(BatchId::new(), BatchRecovery::CleanOrResumeTemp)
                .deletes_data()
        );
        assert_eq!(
            RecoveryAction::PurgeTempFiles(1).label(),
            "purge_temp_files"
        );
        assert_eq!(RecoveryAction::CheckpointWal.label(), "wal_checkpoint");
        assert_eq!(
            RecoveryAction::PreserveOrphans(2).label(),
            "preserve_orphans",
            "保留项必须有独立标签，否则审计里看不出它被保留了"
        );
        assert_eq!(
            pick_target(DatasetState::Ready, DatasetState::Partial),
            Some(DatasetState::Partial)
        );
        assert_eq!(
            pick_target(DatasetState::Created, DatasetState::Partial),
            Some(DatasetState::Corrupted),
            "CREATED 不能直接 PARTIAL，退到损坏而不是失败"
        );
        assert_eq!(
            pick_target(DatasetState::Deleted, DatasetState::Partial),
            None
        );
    }
}
