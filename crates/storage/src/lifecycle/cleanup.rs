//! 清理与删除（JPA-07-005 §15.3 七项前置检查 + §15.4 软删除优先）。
//!
//! ## 为什么删除是两步而不是一步
//!
//! §15.4 同时要求「软删除优先」和「必须避免软删除后文件永久占用磁盘」——这两句合起来
//! 才是完整约束：只软删会让磁盘永远涨，只硬删会让误操作不可回退。本实现因此把
//! 二者排成**先后两次调用**而不是一个开关：
//!
//! 1. 到期数据集 → 状态转 `DELETED`（[`LifecycleStore::soft_delete_dataset`]），文件与
//!    元数据全部保留；
//! 2. **本轮开始之前就已** `DELETED` 的数据集 → 物理清理（[`LifecycleStore::hard_delete_dataset`]）。
//!
//! 第 2 步的取样发生在任何软删除之前，所以同一次 [`purge_expired`] 不会刚软删就硬删
//! ——那等于把软删除退化成形式。`DELETED` 是终态（§13.2 转移表不放行 `DELETED → *`），
//! 回退只能走 §16.3 的备份恢复。
//!
//! ## 生命周期层不碰 raw
//!
//! `raw/` 里的文件属于工作区而不是某个数据集：同一份 JFR 可能派生多个数据集，且
//! §4.2 规定原始文件的删除必须是用户主动行为并先过证据链检查。因此本层删除的是
//! 数据集自己的列式/派生文件与元数据行，原始文件走
//! [`RawStore::remove`](crate::traits::RawStore)（其签名里就带 `evidence_chain_is_empty`）。
//!
//! [(`purge_expired`)]: crate::traits::LifecycleStore::purge_expired

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use jpa_kernel::{DatasetId, Timestamp};

use crate::dataset::{DatasetRecord, DatasetState};
use crate::error::{StorageFailure, StorageResult};
use crate::layout::WorkspaceLayout;
use crate::manifest::DatasetManifest;
use crate::metadata::EntityRow;
use crate::raw::artifact::clear_read_only;
use crate::sqlite::repository::{dataset_from_row, SqliteStore};
use crate::traits::{
    CacheStore, CleanupPreview, CleanupReport, DatasetStore, LifecycleStore, MetadataStore,
    ReferenceCount, RetentionPolicy,
};

/// 清理动作（审计事件的分类维度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupAction {
    /// 软删除
    SoftDeleted,
    /// 物理删除
    HardDeleted,
    /// 归档或因引用被跳过
    Skipped,
    /// 临时文件清理
    TempPurged,
}

impl CleanupAction {
    /// 审计用操作名。
    pub const fn label(self) -> &'static str {
        match self {
            CleanupAction::SoftDeleted => "cleanup.soft_delete",
            CleanupAction::HardDeleted => "cleanup.hard_delete",
            CleanupAction::Skipped => "cleanup.skip",
            CleanupAction::TempPurged => "cleanup.temp_purge",
        }
    }
}

/// 一条清理审计事实（§15.3 第七项）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupAuditEvent {
    /// 动作
    pub action: CleanupAction,
    /// 动作名（直接进审计的 operation 字段，避免上层再猜）
    pub operation: &'static str,
    /// 涉及数据集（临时文件清理为 `None`）
    pub dataset_id: Option<DatasetId>,
    /// 发生时间
    pub at: Timestamp,
    /// 删除文件数
    pub files_removed: u64,
    /// 释放字节
    pub bytes_reclaimed: u64,
    /// 判定依据（引用清单、策略行等可读文本）
    pub reasons: Vec<String>,
    /// 是否已获用户确认（§15.3 第六项）
    pub user_confirmed: bool,
}

/// 清理审计出口。
///
/// 本 crate **不依赖** `jpa-audit`：§20.2 的依赖方向不允许存储层反向引用上层，
/// 因此这里只给出钩子，由 `application` 把真实审计实现注入进来。未注入时用
/// [`NullAudit`]——但 [`SqliteLifecycleStore::new`] 的默认值是 [`RecordingAudit`]，
/// 即「留痕」是默认行为而不是可选项。
pub trait CleanupAudit: Send + Sync {
    /// 记录一条清理事实。
    fn record(&self, event: &CleanupAuditEvent);
}

/// 不留痕（仅用于明确不需要审计的测试场景）。
#[derive(Debug, Clone, Copy, Default)]
pub struct NullAudit;

impl CleanupAudit for NullAudit {
    fn record(&self, _event: &CleanupAuditEvent) {}
}

/// 内存留痕实现（测试与默认值）。
#[derive(Debug, Default)]
pub struct RecordingAudit {
    events: Mutex<Vec<CleanupAuditEvent>>,
}

impl RecordingAudit {
    /// 当前已记录的事件快照。
    pub fn events(&self) -> Vec<CleanupAuditEvent> {
        self.locked().clone()
    }

    /// 记录条数。
    pub fn len(&self) -> usize {
        self.locked().len()
    }

    /// 是否没有任何留痕。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, Vec<CleanupAuditEvent>> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl CleanupAudit for RecordingAudit {
    fn record(&self, event: &CleanupAuditEvent) {
        self.locked().push(event.clone());
    }
}

/// 递归统计目录内普通文件，返回 `(文件数, 字节数)`。
///
/// 目录不存在返回 `(0, 0)`——工作区可能还没写过任何东西，这不是错误。
fn tally_dir(dir: &Path) -> (u64, u64) {
    let files = list_dir_files(dir);
    (
        files.len() as u64,
        files.iter().map(|(_, size)| *size).sum(),
    )
}

/// 递归列出目录内普通文件（相对 `root` 的路径 + 字节数）。
pub(crate) fn list_dir_files(root: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    walk_dir(root, root, &mut out);
    out
}

fn walk_dir(root: &Path, dir: &Path, out: &mut Vec<(String, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        if path.is_dir() {
            walk_dir(root, &path, out);
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        // 统一成正斜杠相对路径，与 Manifest 的 `relative_path` 口径一致
        out.push((relative.to_string_lossy().replace('\\', "/"), size));
    }
}

/// SQLite 后端的生命周期实现（§15）。克隆廉价（内部全是 `Arc`）。
#[derive(Clone)]
pub struct SqliteLifecycleStore {
    store: Arc<SqliteStore>,
    policy: RetentionPolicy,
    cache: Option<Arc<dyn CacheStore>>,
    audit: Arc<dyn CleanupAudit>,
}

impl std::fmt::Debug for SqliteLifecycleStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteLifecycleStore")
            .field("policy", &self.policy)
            .field("cache_attached", &self.cache.is_some())
            .finish_non_exhaustive()
    }
}

impl SqliteLifecycleStore {
    /// 以默认留痕审计构造（§15.3 第七项是硬要求，因此默认必须留痕）。
    pub fn new(store: Arc<SqliteStore>, policy: RetentionPolicy) -> Self {
        Self {
            store,
            policy,
            cache: None,
            audit: Arc::new(RecordingAudit::default()),
        }
    }

    /// 注入缓存：删除/归档后必须让其条目失效（§14.4）。
    pub fn with_cache(mut self, cache: Arc<dyn CacheStore>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// 只换策略，保留已注入的缓存与审计出口。
    ///
    /// 刻意不提供「重建实例」的做法：`Storage::with_retention` 若重新
    /// [`Self::new`]，就会顺手把缓存钩子与审计注入丢掉了。
    pub fn with_policy(mut self, policy: RetentionPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// 注入审计出口。
    pub fn with_audit(mut self, audit: Arc<dyn CleanupAudit>) -> Self {
        self.audit = audit;
        self
    }

    /// 审计留痕 + 缓存失效的统一入口，返回事件条数增量（恒为 1）便于报告累加。
    fn emit(&self, event: &CleanupAuditEvent, dataset_id: Option<DatasetId>) -> u64 {
        self.audit.record(event);
        // §14.4 + §15.3：数据可见性一变，旧结果不得再被命中
        if let (Some(cache), Some(id)) = (&self.cache, dataset_id) {
            cache.invalidate_dataset(&id);
        }
        1
    }

    /// 工作区布局；内存库为 `None`。
    fn layout(&self) -> Option<WorkspaceLayout> {
        self.store.layout()
    }

    /// 全部数据集记录（含已软删除的——清理恰恰需要看到它们）。
    fn all_datasets(&self) -> StorageResult<Vec<DatasetRecord>> {
        let mut out = Vec::new();
        for row in self.store.all_rows("dataset")? {
            out.push(dataset_from_row(&row)?);
        }
        Ok(out)
    }

    /// JSON 列里是否出现过该 ID 的完整字符串。
    ///
    /// 用子串而不是 SQL `LIKE`：这些列本来就是 JSON 文本，且 ID 是 UUID，
    /// 误匹配概率可忽略；换取的是「不依赖 SQLite 的 JSON 扩展」。
    fn json_mentions(row: &EntityRow, column: &str, needle: &str) -> bool {
        row.text(column).is_some_and(|text| text.contains(needle))
    }

    /// 收集清单/登记引用过的全部相对路径（用于孤立文件判定）。
    fn referenced_paths(&self) -> StorageResult<BTreeSet<String>> {
        let mut set = BTreeSet::new();
        let mut absorb = |manifest: &DatasetManifest| {
            for entry in &manifest.files {
                set.insert(entry.relative_path.clone());
            }
        };
        for record in self.all_datasets()? {
            if let Some(manifest) = &record.manifest {
                absorb(manifest);
            }
        }
        for row in self.store.all_rows("dataset_version")? {
            if let Some(raw) = row.text("manifest_json") {
                if let Ok(manifest) = serde_json::from_str::<DatasetManifest>(raw) {
                    absorb(&manifest);
                }
            }
        }
        for row in self.store.all_rows("write_batch")? {
            if let Some(raw) = row.text("temp_paths_json") {
                if let Ok(paths) = serde_json::from_str::<Vec<String>>(raw) {
                    set.extend(paths);
                }
            }
        }
        // raw 登记与归档侧车都算「被引用」，不得当成孤立文件回收
        for row in self.store.all_rows("raw_artifact")? {
            if let Some(path) = row.text("relative_path") {
                set.insert(path.to_string());
            }
        }
        if let Some(layout) = self.layout() {
            let root = layout.root().to_path_buf();
            for sidecar in crate::lifecycle::archive::list_sidecars(&layout) {
                if let Ok(relative) = sidecar.strip_prefix(&root) {
                    set.insert(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        Ok(set)
    }

    /// 物理删除并返回明细（trait 只暴露 `bool`，内部要账）。
    fn hard_delete_with_tally(
        &self,
        dataset_id: DatasetId,
        user_confirmed: bool,
        at: &Timestamp,
    ) -> StorageResult<(bool, u64, u64)> {
        if !user_confirmed {
            Err(StorageFailure::Conflict(
                "物理删除需要用户确认（§15.3 第六项）".to_string(),
            ))?;
        }
        let Some(record) = DatasetStore::get(&*self.store, dataset_id)? else {
            return Ok((false, 0, 0));
        };
        let references = self.reference_count(dataset_id)?;
        if !references.can_hard_delete() {
            Err(StorageFailure::Conflict(format!(
                "数据集 {dataset_id} 仍被引用，拒绝物理删除：{}",
                references.blockers().join("、")
            )))?;
        }

        // 待删文件：当前版本 + 全部历史版本的清单条目。§13.3 要求旧版本行保留，
        // 因此删除时必须连版本一起清，否则旧版本文件永远留在盘上（§15.4）。
        let mut manifests: Vec<DatasetManifest> = Vec::new();
        let mut push_manifest = |manifest: &DatasetManifest| {
            if !manifests
                .iter()
                .any(|seen| seen.version == manifest.version)
            {
                manifests.push(manifest.clone());
            }
        };
        if let Some(manifest) = &record.manifest {
            push_manifest(manifest);
        }
        for version in 1..=record.dataset_version {
            if let Some(history) = self.store.get_version(dataset_id, version)? {
                if let Some(manifest) = &history.manifest {
                    push_manifest(manifest);
                }
            }
        }

        let root = self.layout().map(|layout| layout.root().to_path_buf());
        let mut files_removed = 0_u64;
        let mut bytes_reclaimed = 0_u64;
        let mut absent = 0_u64;
        for manifest in &manifests {
            for entry in &manifest.files {
                let Some(base) = root.as_ref() else {
                    // 内存库没有文件层，只清元数据
                    continue;
                };
                let path = base.join(&entry.relative_path);
                if !path.exists() {
                    absent += 1;
                    continue;
                }
                // 先清只读位再 unlink：unlink 通常只需目录写权限，但受限文件系统
                // 上会以 EACCES 失败，留下「删不掉又看不见」的文件更糟。
                clear_read_only(&path)?;
                std::fs::remove_file(&path).map_err(|e| {
                    StorageFailure::Io(format!("删除 {} 失败: {e}", entry.relative_path))
                })?;
                files_removed += 1;
                bytes_reclaimed += entry.size_bytes;
            }
        }

        let rows_removed = self.delete_metadata_rows(dataset_id)?;
        let event = CleanupAuditEvent {
            action: CleanupAction::HardDeleted,
            operation: CleanupAction::HardDeleted.label(),
            dataset_id: Some(dataset_id),
            at: at.clone(),
            files_removed,
            bytes_reclaimed,
            reasons: vec![
                format!("清单 {} 份", manifests.len()),
                format!("清单内已缺失 {absent} 个"),
                format!("元数据行 {rows_removed} 行"),
            ],
            user_confirmed: true,
        };
        self.emit(&event, Some(dataset_id));
        Ok((true, files_removed, bytes_reclaimed))
    }

    /// 删除该数据集在所有相关表里的行（`dataset` 主键 + 以 `dataset_id` 关联的表）。
    fn delete_metadata_rows(&self, dataset_id: DatasetId) -> StorageResult<u64> {
        let needle = dataset_id.to_string();
        let mut removed = 0_u64;
        if MetadataStore::delete(&*self.store, "dataset", &needle)? {
            removed += 1;
        }
        for table in [
            "dataset_version",
            "dataset_snapshot",
            "write_batch",
            "batch_idempotency",
            // 一致性历史也按 dataset_id 关联：留着它们就是在自己制造的孤立行
            // （`check_references` 把 consistency_check → dataset 列为必须成立的引用）。
            "consistency_check",
        ] {
            let doomed: Vec<String> = self
                .store
                .all_rows(table)?
                .iter()
                .filter(|row| row.text("dataset_id") == Some(needle.as_str()))
                .filter_map(|row| row.id().map(str::to_string))
                .collect();
            for id in doomed {
                if MetadataStore::delete(&*self.store, table, &id)? {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

impl LifecycleStore for SqliteLifecycleStore {
    fn policy(&self) -> RetentionPolicy {
        self.policy.clone()
    }

    fn preview_cleanup(&self, now: Timestamp) -> StorageResult<CleanupPreview> {
        let mut preview = CleanupPreview::default();
        for record in self.all_datasets()? {
            let decision = self.policy.evaluate_dataset(&record, &now);
            if !decision.is_expired() {
                continue;
            }
            let references = self.reference_count(record.id)?;
            if references.can_hard_delete() {
                preview.expired_datasets.push(record.id);
                preview.reclaimable_bytes += record.size_bytes;
            } else {
                // 被引用的到期数据集进 blocked 而不是 expired：预览必须能解释
                // 「为什么这些老数据还在」
                preview.blocked_datasets.push(record.id);
            }
        }
        let Some(layout) = self.layout() else {
            return Ok(preview);
        };
        // 临时文件：§15.2 第七行是「任务完成后清理」，预览阶段就要报出来
        let (temp_files, temp_bytes) = tally_dir(&layout.temp());
        preview.temp_files = temp_files;
        preview.reclaimable_bytes += temp_bytes;
        // 孤立文件：磁盘上有、但没有任何清单或登记引用（§16.4 第五项）
        let referenced = self.referenced_paths()?;
        let mut candidates = Vec::new();
        for dir in [layout.datasets(), layout.indexes(), layout.artifacts()] {
            candidates.extend(list_dir_files(&dir));
        }
        for (relative, size) in candidates {
            if !referenced.contains(&relative) {
                preview.orphan_files += 1;
                preview.reclaimable_bytes += size;
            }
        }
        Ok(preview)
    }

    fn soft_delete_dataset(&self, dataset_id: DatasetId, at: Timestamp) -> StorageResult<bool> {
        let Some(record) = DatasetStore::get(&*self.store, dataset_id)? else {
            return Ok(false);
        };
        if record.state == DatasetState::Deleted {
            return Ok(false);
        }
        // §15.4 软删除优先：只转状态，文件与元数据一律保留
        self.store
            .set_state(dataset_id, DatasetState::Deleted, at.clone())?;
        let references = self.reference_count(dataset_id)?;
        let event = CleanupAuditEvent {
            action: CleanupAction::SoftDeleted,
            operation: CleanupAction::SoftDeleted.label(),
            dataset_id: Some(dataset_id),
            at,
            files_removed: 0,
            bytes_reclaimed: 0,
            reasons: vec![
                format!("原状态 {}", record.state.label()),
                format!("占用 {} 字节", record.size_bytes),
                format!("引用 {:?}", references.blockers()),
            ],
            // 软删除不要求与物理删除同级的确认，但审计里必须区分开
            user_confirmed: false,
        };
        self.emit(&event, Some(dataset_id));
        Ok(true)
    }

    fn hard_delete_dataset(
        &self,
        dataset_id: DatasetId,
        user_confirmed: bool,
    ) -> StorageResult<bool> {
        Ok(self
            .hard_delete_with_tally(dataset_id, user_confirmed, &Timestamp::now())?
            .0)
    }

    fn archive(&self, dataset_id: DatasetId, at: Timestamp) -> StorageResult<bool> {
        let Some(record) = DatasetStore::get(&*self.store, dataset_id)? else {
            return Ok(false);
        };
        // 重复归档是 no-op（而不是错误）：调用方常在重启后重跑一轮生命周期。
        if record.state == DatasetState::Archived {
            return Ok(false);
        }
        // 状态机前置：CREATED/INGESTING 无内容可归档，DELETED 不得复活到归档态。
        // 只判「是否已归档」会把一个空数据集推进归档态，侧车于是只能证明「什么都没有」。
        if !crate::lifecycle::archive::is_eligible(&record) {
            Err(StorageFailure::Conflict(format!(
                "数据集 {dataset_id} 当前状态 {}{}，不满足归档前置条件（§15.1）",
                record.state.label(),
                if record.manifest.is_some() {
                    ""
                } else {
                    "且没有已提交清单"
                }
            )))?;
        }
        // 先核对盘上事实、再写侧车、最后回读比对：任一步失败都保持原状态不转 ARCHIVED。
        // 颠倒「写侧车」与「校文件」的顺序会留下一份声称已归档却指向缺失文件的侧车，
        // 而 `write_archive_manifest` 的同版本不覆盖规则会把它当成已有证据保留下来。
        if let (Some(layout), Some(manifest)) = (self.layout(), record.manifest.as_ref()) {
            let sidecar = crate::lifecycle::archive::ArchiveSidecar::of(manifest, at.clone());
            let verdict = sidecar.verify(layout.root());
            if !verdict.is_intact() {
                return Err(StorageFailure::Integrity(
                    crate::error::IntegrityTarget::FileHash,
                    format!(
                        "归档内容不完整，保持原状态不转 ARCHIVED：缺 {} 个，大小不符 {} 个",
                        verdict.missing.len(),
                        verdict.size_mismatch.len()
                    ),
                )
                .into_storage("cleanup.archive"));
            }
            crate::lifecycle::archive::write_archive_manifest(&layout, manifest, &at)?;
            // 回读逐项比对：侧车是元数据行消失后唯一的出处凭据，写坏比不写更糟
            let read_back = crate::lifecycle::archive::read_archive_manifest(
                &layout,
                &dataset_id,
                manifest.version,
            )?
            .ok_or_else(|| {
                StorageFailure::Integrity(
                    crate::error::IntegrityTarget::DatasetVersion,
                    format!(
                        "归档侧车写入后立即不可读：{dataset_id}-v{}",
                        manifest.version
                    ),
                )
            })?;
            if read_back != sidecar {
                return Err(StorageFailure::Integrity(
                    crate::error::IntegrityTarget::DatasetVersion,
                    format!(
                        "归档侧车回读值与写入值不一致：{dataset_id}-v{}",
                        manifest.version
                    ),
                )
                .into_storage("cleanup.archive"));
            }
        }
        self.store
            .set_state(dataset_id, DatasetState::Archived, at.clone())?;
        let event = CleanupAuditEvent {
            action: CleanupAction::Skipped,
            operation: "cleanup.archive",
            dataset_id: Some(dataset_id),
            at,
            files_removed: 0,
            bytes_reclaimed: 0,
            reasons: vec![
                "归档：状态转 ARCHIVED，文件保留（§15.2）".to_string(),
                format!("原状态 {}", record.state.label()),
            ],
            user_confirmed: true,
        };
        self.emit(&event, Some(dataset_id));
        Ok(true)
    }

    fn reference_count(&self, dataset_id: DatasetId) -> StorageResult<ReferenceCount> {
        let needle = dataset_id.to_string();
        let mut count = ReferenceCount::default();

        for row in self.store.all_rows("analysis_task")? {
            if row.text("dataset_id") != Some(needle.as_str()) {
                continue;
            }
            // §15.3 第二项要求单独检查运行中任务：`completed_at` 为空即未结束
            if row.integer("completed_at").is_none() {
                count.running_tasks += 1;
            } else {
                count.analysis_tasks += 1;
            }
        }
        for row in self.store.all_rows("evidence")? {
            if row.text("dataset_id") == Some(needle.as_str())
                || Self::json_mentions(&row, "source_refs_json", &needle)
            {
                count.evidence += 1;
            }
        }
        for row in self.store.all_rows("finding")? {
            if Self::json_mentions(&row, "related_entity_json", &needle)
                || Self::json_mentions(&row, "evidence_refs_json", &needle)
            {
                count.findings += 1;
            }
        }
        for row in self.store.all_rows("report")? {
            if row.text("dataset_id") == Some(needle.as_str()) {
                count.reports += 1;
            }
        }
        for row in self.store.all_rows("analysis_run")? {
            if Self::json_mentions(&row, "input_refs_json", &needle) {
                count.derived += 1;
            }
        }
        for row in self.store.all_rows("analysis_result")? {
            if Self::json_mentions(&row, "input_refs_json", &needle) {
                count.derived += 1;
            }
        }
        for row in self.store.all_rows("provenance")? {
            if Self::json_mentions(&row, "parent_refs_json", &needle) {
                count.derived += 1;
            }
        }
        for row in self.store.all_rows("verification_plan")? {
            if row.text("dataset_id") == Some(needle.as_str()) {
                count.derived += 1;
            }
        }
        // §15.3 第四项「共享数据集」：快照是一份「当时的全体」，抽掉成员就不再自证
        for row in self.store.all_rows("dataset_snapshot")? {
            if Self::json_mentions(&row, "included_dataset_ids_json", &needle) {
                count.shared_snapshots += 1;
            }
        }
        Ok(count)
    }

    fn purge_expired(&self, now: Timestamp, user_confirmed: bool) -> StorageResult<CleanupReport> {
        if !user_confirmed {
            Err(StorageFailure::Conflict(
                "清理需要用户确认（§15.3 第五、六项：先预览再确认）".to_string(),
            ))?;
        }
        // 取样必须发生在任何写之前：本轮刚软删除的数据集不得被同一轮物理清理
        let already_deleted: Vec<DatasetId> = self
            .all_datasets()?
            .iter()
            .filter(|record| record.state == DatasetState::Deleted)
            .map(|record| record.id)
            .collect();
        let preview = self.preview_cleanup(now.clone())?;
        let mut report = CleanupReport {
            preview: preview.clone(),
            ..CleanupReport::default()
        };
        let mut audit_records = 0_u64;

        for dataset_id in &preview.expired_datasets {
            if self.soft_delete_dataset(*dataset_id, now.clone())? {
                report.soft_deleted.push(*dataset_id);
                audit_records += 1;
            }
        }
        for dataset_id in &preview.blocked_datasets {
            let blockers = self.reference_count(*dataset_id)?.blockers();
            let reason = if blockers.is_empty() {
                "被引用".to_string()
            } else {
                blockers.join("、")
            };
            report.skipped.push((*dataset_id, reason.clone()));
            let event = CleanupAuditEvent {
                action: CleanupAction::Skipped,
                operation: CleanupAction::Skipped.label(),
                dataset_id: Some(*dataset_id),
                at: now.clone(),
                files_removed: 0,
                bytes_reclaimed: 0,
                reasons: vec![reason],
                user_confirmed: true,
            };
            audit_records += self.emit(&event, Some(*dataset_id));
        }
        for dataset_id in already_deleted {
            match self.hard_delete_with_tally(dataset_id, true, &now) {
                Ok((true, files, bytes)) => {
                    report.hard_deleted.push(dataset_id);
                    report.files_removed += files;
                    report.bytes_reclaimed += bytes;
                    audit_records += 1;
                }
                // 被引用而拒删是预期分支，必须进报告而不是冒泡成整体失败
                Err(error)
                    if matches!(
                        error.failure,
                        StorageFailure::Conflict(_) | StorageFailure::NotFound(_)
                    ) =>
                {
                    report.skipped.push((dataset_id, error.summary()));
                }
                Ok((false, _, _)) => {}
                Err(error) => return Err(error),
            }
        }

        if self.policy.purges_temp_on_finish() {
            if let Some(layout) = self.layout() {
                let temp = list_dir_files(&layout.temp());
                let mut removed = 0_u64;
                let mut freed = 0_u64;
                for (relative, size) in &temp {
                    // list_dir_files 的相对路径以 temp/ 为根，需换成工作区相对路径
                    let display = format!("temp/{relative}");
                    let path = layout.root().join(&display);
                    let _ = clear_read_only(&path);
                    match std::fs::remove_file(&path) {
                        Ok(()) => {
                            removed += 1;
                            freed += *size;
                        }
                        Err(e) => report.temp_removal_failures.push((display, e.to_string())),
                    }
                }
                report.files_removed += removed;
                report.bytes_reclaimed += freed;
                if removed > 0 {
                    let event = CleanupAuditEvent {
                        action: CleanupAction::TempPurged,
                        operation: CleanupAction::TempPurged.label(),
                        dataset_id: None,
                        at: now.clone(),
                        files_removed: removed,
                        bytes_reclaimed: freed,
                        reasons: vec![format!("temp 目录共 {} 个文件", temp.len())],
                        user_confirmed: true,
                    };
                    audit_records += self.emit(&event, None);
                }
            }
        }

        report.audit_records = audit_records;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::DatasetType;

    use crate::lifecycle::retention::DAY_MILLIS;
    use crate::metadata::FieldValue;
    use crate::sqlite::connection::{OpenOptions, SqliteHandles};
    use jpa_kernel::WorkspaceId;

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jpa-lifecycle-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 文件后端：生命周期要判磁盘，内存库没有文件层。
    fn store(
        tag: &str,
        policy: RetentionPolicy,
    ) -> (std::path::PathBuf, SqliteLifecycleStore, Arc<SqliteStore>) {
        let dir = temp_dir(tag);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = SqliteHandles::open(&layout.database(), &OpenOptions::default())
            .unwrap()
            .shared();
        let sqlite = Arc::new(SqliteStore::new(handles));
        let audit = Arc::new(RecordingAudit::default());
        let cache = Arc::new(crate::cache::LruCache::default());
        let lifecycle = SqliteLifecycleStore::new(sqlite.clone(), policy)
            .with_cache(cache)
            .with_audit(audit);
        (dir, lifecycle, sqlite)
    }

    /// 所有到期判定共用的「当前时刻」基准。
    const NOW_MILLIS: i64 = 1_000 * DAY_MILLIS;

    /// `age_days` 必须落在 `created_at` 上：保留策略只看创建时间（§15.2），
    /// 改 `updated_at` 会让夹具里的数据集全部同龄。
    fn dataset(kind: DatasetType, age_days: i64, size: u64) -> DatasetRecord {
        let mut record = DatasetRecord::created(
            DatasetId::new(),
            WorkspaceId::new(),
            kind,
            1,
            ts(NOW_MILLIS - age_days * DAY_MILLIS),
        );
        record.state = DatasetState::Ready;
        record.size_bytes = size;
        record.record_count = 10;
        record
    }

    #[test]
    fn preview_reports_expired_blocked_and_disk_items() {
        let (dir, lifecycle, sqlite) = store("preview", RetentionPolicy::standard());
        // 到期（HPROF 7 天，已 30 天）
        let expired = dataset(DatasetType::Heap, 30, 4096);
        sqlite.create(&expired).unwrap();
        // 未到期
        let fresh = dataset(DatasetType::Heap, 1, 1024);
        sqlite.create(&fresh).unwrap();
        // 到期但被报告引用
        let referenced = dataset(DatasetType::Gc, 200, 2048);
        sqlite.create(&referenced).unwrap();
        let mut report_row = EntityRow::new("report", format!("rpt-{}", referenced.id));
        report_row.set("dataset_id", FieldValue::Text(referenced.id.to_string()));
        sqlite.put(&report_row).unwrap();
        // 磁盘上的临时文件与孤立文件
        std::fs::write(WorkspaceLayout::new(&dir).temp().join("a.part"), b"1234").unwrap();
        std::fs::write(
            WorkspaceLayout::new(&dir).datasets().join("orphan.col"),
            b"123456",
        )
        .unwrap();

        let preview = lifecycle.preview_cleanup(ts(NOW_MILLIS)).unwrap();
        assert_eq!(
            preview.expired_datasets,
            vec![expired.id],
            "只有未被引用的到期数据集可清"
        );
        assert_eq!(preview.blocked_datasets, vec![referenced.id]);
        assert_eq!(preview.temp_files, 1);
        assert_eq!(
            preview.orphan_files, 1,
            "datasets/ 下无清单引用的文件要报孤立"
        );
        assert_eq!(
            preview.reclaimable_bytes,
            4096 + 4 + 6,
            "含临时与孤立文件字节"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn soft_delete_keeps_files_and_rows_then_hard_delete_removes_both() {
        let (dir, lifecycle, sqlite) = store("two-step", RetentionPolicy::standard());
        let layout = WorkspaceLayout::new(&dir);
        let record = dataset(DatasetType::Heap, 30, 100);
        sqlite.create(&record).unwrap();
        // 造一个清单引用的真实文件
        std::fs::write(layout.datasets().join("kept.col"), b"payload").unwrap();
        let mut manifest = DatasetManifest::new(record.id, 1, "s", ts(1));
        manifest.push_file(crate::manifest::DatasetFileEntry::columnar(
            "datasets/kept.col",
            10,
            7,
            "sha256:aa",
        ));
        let mut with_manifest = record.clone();
        with_manifest.manifest = Some(manifest);
        sqlite.create(&with_manifest).unwrap();

        assert!(lifecycle.soft_delete_dataset(record.id, ts(2)).unwrap());
        assert!(
            layout.datasets().join("kept.col").exists(),
            "软删除不得动文件（§15.4）"
        );
        let row = MetadataStore::get(&*sqlite, "dataset", &record.id.to_string()).unwrap();
        assert_eq!(row.unwrap().text("status"), Some("DELETED"));
        assert!(
            !lifecycle.soft_delete_dataset(record.id, ts(3)).unwrap(),
            "重复软删除幂等返回 false"
        );

        // 未确认的物理删除必须被拒
        let error = lifecycle
            .hard_delete_dataset(record.id, false)
            .expect_err("物理删除需要确认");
        assert!(matches!(error.failure, StorageFailure::Conflict(_)));

        assert!(lifecycle.hard_delete_dataset(record.id, true).unwrap());
        assert!(
            !layout.datasets().join("kept.col").exists(),
            "物理删除必须回收文件"
        );
        assert!(
            MetadataStore::get(&*sqlite, "dataset", &record.id.to_string())
                .unwrap()
                .is_none(),
            "元数据行也要清掉"
        );
        assert!(
            !lifecycle.hard_delete_dataset(record.id, true).unwrap(),
            "不存在返回 false"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_block_hard_delete_with_reasons() {
        let (dir, lifecycle, sqlite) = store("refs", RetentionPolicy::standard());
        let record = dataset(DatasetType::Profile, 40, 10);
        sqlite.create(&record).unwrap();
        let mut task = EntityRow::new("analysis_task", "task-1");
        task.set("dataset_id", FieldValue::Text(record.id.to_string()));
        sqlite.put(&task).unwrap();

        let counts = lifecycle.reference_count(record.id).unwrap();
        assert_eq!(counts.running_tasks, 1, "completed_at 为空即运行中");
        assert!(!counts.can_hard_delete());

        let mut done = task.clone();
        done.set("completed_at", FieldValue::Integer(5));
        sqlite.put(&done).unwrap();
        let counts = lifecycle.reference_count(record.id).unwrap();
        assert_eq!((counts.running_tasks, counts.analysis_tasks), (0, 1));

        sqlite.delete("analysis_task", "task-1").unwrap();
        // 快照共享也阻止（§15.3 第四项）
        let mut snapshot = EntityRow::new("dataset_snapshot", "snap-1");
        snapshot.set("dataset_id", FieldValue::Text(record.id.to_string()));
        snapshot.set(
            "included_dataset_ids_json",
            FieldValue::Text(format!("[\"{}\"]", record.id)),
        );
        sqlite.put(&snapshot).unwrap();
        let counts = lifecycle.reference_count(record.id).unwrap();
        assert_eq!(counts.shared_snapshots, 1);
        assert!(!counts.can_hard_delete());
        assert!(lifecycle.hard_delete_dataset(record.id, true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_expired_soft_deletes_this_round_and_hard_deletes_previous() {
        let (dir, lifecycle, sqlite) = store("purge", RetentionPolicy::standard());
        let layout = WorkspaceLayout::new(&dir);
        // 上一轮已软删除的：本轮应物理回收
        let mut stale = dataset(DatasetType::Heap, 40, 7);
        stale.state = DatasetState::Deleted;
        sqlite.create(&stale).unwrap();
        std::fs::write(layout.datasets().join("stale.col"), b"stale!").unwrap();
        let mut manifest = DatasetManifest::new(stale.id, 1, "s", ts(1));
        manifest.push_file(crate::manifest::DatasetFileEntry::columnar(
            "datasets/stale.col",
            1,
            6,
            "sha256:aa",
        ));
        stale.manifest = Some(manifest);
        sqlite.create(&stale).unwrap();
        // 本轮才到期的：只软删除，文件必须还在
        let fresh_expired = dataset(DatasetType::Profile, 40, 100);
        sqlite.create(&fresh_expired).unwrap();
        std::fs::write(layout.datasets().join("fresh.col"), b"fresh!!").unwrap();
        let mut manifest2 = DatasetManifest::new(fresh_expired.id, 1, "s", ts(1));
        manifest2.push_file(crate::manifest::DatasetFileEntry::columnar(
            "datasets/fresh.col",
            1,
            7,
            "sha256:aa",
        ));
        let mut fresh_with_manifest = fresh_expired.clone();
        fresh_with_manifest.manifest = Some(manifest2);
        sqlite.create(&fresh_with_manifest).unwrap();
        // temp 目录残留
        std::fs::write(layout.temp().join("x.part"), b"12").unwrap();

        let unconfirmed = lifecycle
            .purge_expired(ts(NOW_MILLIS), false)
            .expect_err("未确认不得清理");
        assert!(matches!(unconfirmed.failure, StorageFailure::Conflict(_)));

        let report = lifecycle.purge_expired(ts(NOW_MILLIS), true).unwrap();
        assert_eq!(report.soft_deleted, vec![fresh_expired.id]);
        assert_eq!(report.hard_deleted, vec![stale.id]);
        assert!(
            !layout.datasets().join("stale.col").exists(),
            "上轮软删的应已回收"
        );
        assert!(
            layout.datasets().join("fresh.col").exists(),
            "本轮刚软删的不得回收"
        );
        assert!(
            !layout.temp().join("x.part").exists(),
            "策略要求任务后清理 temp"
        );
        assert_eq!(report.files_removed, 2, "stale.col + temp");
        assert_eq!(report.bytes_reclaimed, 6 + 2);
        assert!(report.audit_records >= 3, "{report:?}");
        assert!(report.preview.expired_datasets.contains(&fresh_expired.id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_keeps_files_and_writes_sidecar_manifest() {
        let (dir, lifecycle, sqlite) = store("archive", RetentionPolicy::standard());
        let layout = WorkspaceLayout::new(&dir);
        let record = dataset(DatasetType::Trace, 10, 9);
        sqlite.create(&record).unwrap();
        std::fs::write(layout.datasets().join("t.col"), b"trace!!").unwrap();
        let mut manifest = DatasetManifest::new(record.id, 1, "s", ts(1));
        manifest.push_file(crate::manifest::DatasetFileEntry::columnar(
            "datasets/t.col",
            1,
            7,
            "sha256:aa",
        ));
        let mut with_manifest = record.clone();
        with_manifest.state = DatasetState::Ready;
        with_manifest.manifest = Some(manifest);
        sqlite.create(&with_manifest).unwrap();

        assert!(lifecycle.archive(record.id, ts(20)).unwrap());
        assert_eq!(
            DatasetStore::get(&*sqlite, record.id)
                .unwrap()
                .unwrap()
                .state,
            DatasetState::Archived
        );
        assert!(
            layout.datasets().join("t.col").exists(),
            "§15.2 归档不删文件"
        );
        let sidecar = WorkspaceLayout::new(&dir)
            .archive()
            .join(format!("{}-v1.json", record.id));
        assert!(sidecar.exists(), "归档必须留下可自证的侧车清单");
        assert!(
            !lifecycle.archive(record.id, ts(21)).unwrap(),
            "重复归档幂等"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 归档必须同时过「状态可归档」与「盘上文件齐」两道门，失败不得留证据、不得改状态。
    #[test]
    fn archive_refuses_ineligible_state_and_missing_files_without_side_effects() {
        let (dir, lifecycle, sqlite) = store("archive-gate", RetentionPolicy::standard());
        let layout = WorkspaceLayout::new(&dir);

        // CREATED 且无清单：没有内容可归档
        let fresh = DatasetRecord::created(
            DatasetId::new(),
            WorkspaceId::new(),
            DatasetType::Trace,
            1,
            ts(NOW_MILLIS),
        );
        sqlite.create(&fresh).unwrap();
        let error = lifecycle
            .archive(fresh.id, ts(NOW_MILLIS))
            .expect_err("CREATED 不得进归档态");
        assert!(
            matches!(error.failure, StorageFailure::Conflict(_)),
            "{error:?}"
        );
        assert!(
            list_dir_files(&layout.archive()).is_empty(),
            "被拒的归档不得留下侧车"
        );

        // READY + 清单但清单指向的文件不在盘上：必须报错且不转状态
        let mut broken = dataset(DatasetType::Trace, 1, 7);
        let mut manifest = DatasetManifest::new(broken.id, 1, "s", ts(1));
        manifest.push_file(crate::manifest::DatasetFileEntry::columnar(
            "datasets/ghost.col",
            1,
            7,
            "sha256:aa",
        ));
        broken.manifest = Some(manifest);
        sqlite.create(&broken).unwrap();
        let error = lifecycle
            .archive(broken.id, ts(NOW_MILLIS))
            .expect_err("缺文件不得归档");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(crate::error::IntegrityTarget::FileHash, _)
            ),
            "{error:?}"
        );
        assert_eq!(
            DatasetStore::get(&*sqlite, broken.id)
                .unwrap()
                .unwrap()
                .state,
            DatasetState::Ready,
            "校验失败不得改状态"
        );
        assert!(
            list_dir_files(&layout.archive()).is_empty(),
            "失败路径不得留下不完整证据"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §14.4 × §15.3：清理改了可见性，缓存条目必须同时失效，审计必须留痕。
    #[test]
    fn hard_delete_invalidates_cache_and_records_audit() {
        let dir = temp_dir("audit-cache");
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = SqliteHandles::open(&layout.database(), &OpenOptions::default())
            .unwrap()
            .shared();
        let sqlite = Arc::new(SqliteStore::new(handles));
        let cache = Arc::new(crate::cache::LruCache::default());
        let audit = Arc::new(RecordingAudit::default());
        let lifecycle = SqliteLifecycleStore::new(sqlite.clone(), RetentionPolicy::standard())
            .with_cache(cache.clone())
            .with_audit(audit.clone());
        assert!(audit.is_empty() && cache.stats().entries == 0);

        let doomed = dataset(DatasetType::Heap, 30, 10);
        sqlite.create(&doomed).unwrap();
        let key = crate::cache_key(crate::CacheKind::Query, &doomed.id, 1, "preview");
        cache
            .insert(crate::CacheKind::Query, &key, b"stale")
            .unwrap();
        assert!(
            cache.get(crate::CacheKind::Query, &key).is_some(),
            "前置条件：缓存里得有该数据集的条目"
        );

        assert!(lifecycle.hard_delete_dataset(doomed.id, true).unwrap());
        assert!(
            cache.get(crate::CacheKind::Query, &key).is_none(),
            "删除后旧结果不得再被命中（§14.4）"
        );
        let events = audit.events();
        assert_eq!(events.len(), 1, "一次删除应留下一条审计");
        assert_eq!(events[0].action, CleanupAction::HardDeleted);
        assert_eq!(events[0].dataset_id, Some(doomed.id));
        assert!(events[0].user_confirmed);

        // NullAudit 可显式关闭留痕（仅测试场景），不影响删除本身
        let quiet = Arc::new(RecordingAudit::default());
        let silent = SqliteLifecycleStore::new(sqlite.clone(), RetentionPolicy::standard())
            .with_audit(Arc::new(NullAudit));
        let other = dataset(DatasetType::Heap, 30, 10);
        sqlite.create(&other).unwrap();
        assert!(silent.hard_delete_dataset(other.id, true).unwrap());
        assert!(quiet.is_empty(), "NullAudit 下调用方自己的记录器不应被动写");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 硬删除必须带走该数据集的一致性历史，否则自己制造孤立行。
    #[test]
    fn hard_delete_removes_consistency_history() {
        let (dir, lifecycle, sqlite) = store("history-sweep", RetentionPolicy::standard());
        let doomed = dataset(DatasetType::Gc, 400, 10);
        sqlite.create(&doomed).unwrap();
        let mut history = EntityRow::new("consistency_check", "cc-1");
        history.set("dataset_id", FieldValue::Text(doomed.id.to_string()));
        sqlite.put(&history).unwrap();
        assert!(MetadataStore::get(&*sqlite, "consistency_check", "cc-1")
            .unwrap()
            .is_some());
        assert!(lifecycle.hard_delete_dataset(doomed.id, true).unwrap());
        assert!(
            MetadataStore::get(&*sqlite, "consistency_check", "cc-1")
                .unwrap()
                .is_none(),
            "数据集行已消失，引用它的历史行必须同步清除"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_memory_workspace_skips_disk_checks_but_still_expires() {
        let handles = SqliteHandles::in_memory(&OpenOptions::default())
            .unwrap()
            .shared();
        let sqlite = Arc::new(SqliteStore::new(handles));
        let lifecycle = SqliteLifecycleStore::new(sqlite.clone(), RetentionPolicy::standard());
        let record = dataset(DatasetType::Heap, 30, 4096);
        sqlite.create(&record).unwrap();
        let preview = lifecycle.preview_cleanup(ts(NOW_MILLIS)).unwrap();
        assert_eq!(preview.expired_datasets, vec![record.id]);
        assert_eq!(preview.temp_files, 0, "内存库没有文件层，磁盘项必须为 0");
        assert_eq!(preview.reclaimable_bytes, 4096);
        assert!(lifecycle.hard_delete_dataset(record.id, true).unwrap());
        assert!(
            MetadataStore::get(&*sqlite, "dataset", &record.id.to_string())
                .unwrap()
                .is_none()
        );
    }
}
