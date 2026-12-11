//! 存储句柄聚合（JPA-07-005 §20.3「业务层仅依赖 Storage Core」）。
//!
//! ## 为什么需要这一层
//!
//! §20.3 的「业务层仅依赖 Storage Core」如果只写在文档里，靠 review 维持，那么
//! 迟早会有人在 `application` 里 `use jpa_storage::sqlite::SqliteStore` 然后直接
//! 拼 SQL。本模块把这条约束变成**类型系统层面**的事实：
//!
//! - 后端类型（`SqliteStore` / `RawFileStore` / `ColumnarEngine` / `LruCache` …）
//!   全部是 `pub(crate)`， crate 外无法命名；
//! - [`Storage`] 是唯一可构造的入口，它只返回 `&dyn XxxStore`；
//! - 因此业务层能拿到的只有 trait、值类型与错误类型，拿不到连接。
//!
//! ## 后端选择
//!
//! 本轮只实装 SQLite + 自研列式 + 文件 raw（ADR-004 结论）。[`Storage::capabilities`]
//! 因此不是装饰：内存库（测试用）没有文件层，`raw / columnar / backup` 三项为
//! `false`，调用方必须据此降级，而不是等一个 `Unsupported` 错误。
//!
//! ## 列式写入句柄为什么按数据集版本构造
//!
//! [`Storage::columnar`] 每次返回一个新的 `Box<dyn ColumnarStore>`：一个数据集版本
//! 一份清单是 §11.5 提交点的前提，把句柄做成全局单例会允许两个数据集的 part 混进
//! 同一份清单。返回 `Box<dyn …>` 而不是 `ColumnarEngine`，是为了让具体类型继续留在
//! crate 内。

use std::sync::Arc;

use jpa_kernel::{DatasetId, Timestamp};

use crate::batch::{BatchId, BatchRecord};
use crate::cache::LruCache;
use crate::columnar::ColumnarEngine;
use crate::dataset::DatasetRecord;
use crate::error::{StorageFailure, StorageResult, SUPPORTED_SCHEMA_VERSION};
use crate::index::SqliteIndexStore;
use crate::layout::WorkspaceLayout;
use crate::lifecycle::cleanup::{CleanupAudit, SqliteLifecycleStore};
use crate::lifecycle::recovery::CrashRecovery;
use crate::manifest::DatasetManifest;
use crate::raw::RawFileStore;
use crate::sqlite::connection::{OpenOptions, SqliteHandles};
use crate::sqlite::consistency::SqliteConsistency;
use crate::sqlite::repository::SqliteStore;
use crate::traits::{
    BackupStore, BatchStore, CacheStore, ColumnarStore, ConsistencyReport, ConsistencyStore,
    DatasetStore, IndexStore, LifecycleStore, MetadataStore, RawStore, RetentionPolicy,
    SchemaStore, StorageCapabilities,
};

/// 存储层聚合句柄：一个工作区一个实例，内部持有「一写多读」连接编排。
///
/// 可以廉价 `clone`（内部全是 `Arc`），克隆体共享同一个数据库与同一份缓存。
#[derive(Debug, Clone)]
pub struct Storage {
    /// 工作区目录；内存库为 `None`
    layout: Option<WorkspaceLayout>,
    /// 连接编排
    handles: Arc<SqliteHandles>,
    /// 元数据 / 数据集 / 批次 / schema / 备份后端
    store: Arc<SqliteStore>,
    /// raw 不可变层（需要工作区目录）
    raw: Option<RawFileStore>,
    /// 索引管理
    index: Arc<SqliteIndexStore>,
    /// 缓存
    cache: Arc<LruCache>,
    /// 生命周期
    lifecycle: SqliteLifecycleStore,
    /// 一致性校验
    consistency: SqliteConsistency,
}

impl Storage {
    /// 打开（或创建）工作区存储：建目录 + 建库 + 迁移到当前 schema 版本。
    pub fn open(layout: &WorkspaceLayout, options: &OpenOptions) -> StorageResult<Self> {
        layout
            .ensure()
            .map_err(|e| StorageFailure::Io(format!("初始化工作区目录失败: {e}")))?;
        let handles = SqliteHandles::open(&layout.database(), options)?.shared();
        Ok(Self::assemble(Some(layout.clone()), handles))
    }

    /// 内存库（单测与只读分析用）：没有文件层能力。
    pub fn in_memory(options: &OpenOptions) -> StorageResult<Self> {
        let handles = SqliteHandles::in_memory(options)?.shared();
        Ok(Self::assemble(None, handles))
    }

    fn assemble(layout: Option<WorkspaceLayout>, handles: Arc<SqliteHandles>) -> Self {
        let store = Arc::new(SqliteStore::new(handles.clone()));
        let metadata: Arc<dyn MetadataStore> = store.clone();
        let raw = layout
            .clone()
            .map(|layout| RawFileStore::new(metadata, layout))
            .transpose();
        let index = Arc::new(SqliteIndexStore::new(handles.clone()));
        let cache = Arc::new(LruCache::default());
        // 生命周期必须拿到缓存句柄：§14.4「数据可见性一变，旧结果不得再被命中」。
        // 不接线的话清理/归档跑完，缓存里的旧行还能被查询命中。
        let lifecycle =
            SqliteLifecycleStore::new(store.clone(), retention_policy()).with_cache(cache.clone());
        let consistency = SqliteConsistency::new(SqliteStore::new(handles.clone()));
        Self {
            layout,
            handles,
            store,
            // raw 构造失败（例如目录不可写）不在这里 panic：留到真正用到时报错，
            // 否则 `doctor` 连「数据库可用」都报不出来。`capabilities` 会如实把
            // raw 报成 false，所以这里吞掉错误不会造成「说有能力却调不通」。
            raw: raw.unwrap_or(None),
            index,
            cache,
            lifecycle,
            consistency,
        }
    }

    /// 工作区目录；内存库返回 `None`。
    pub fn layout(&self) -> Option<&WorkspaceLayout> {
        self.layout.as_ref()
    }

    /// 各能力可用性。
    pub fn capabilities(&self) -> StorageCapabilities {
        let files = self.layout.is_some();
        StorageCapabilities {
            metadata: true,
            migration: true,
            raw: self.raw.is_some(),
            columnar: files,
            index: true,
            cache: true,
            lifecycle: true,
            backup: files && self.handles.is_file_backed(),
        }
    }

    /// 元数据读写（§6）。
    pub fn metadata(&self) -> &dyn MetadataStore {
        self.store.as_ref()
    }

    /// 数据集与版本（§13）。
    pub fn datasets(&self) -> &dyn DatasetStore {
        self.store.as_ref()
    }

    /// 写入批次与幂等（§11）。
    pub fn batches(&self) -> &dyn BatchStore {
        self.store.as_ref()
    }

    /// schema 目录与迁移（§21）。
    pub fn schemas(&self) -> &dyn SchemaStore {
        self.store.as_ref()
    }

    /// 备份与恢复（§16）。
    pub fn backup(&self) -> &dyn BackupStore {
        self.store.as_ref()
    }

    /// 一致性校验（§17.1）。
    pub fn consistency(&self) -> &dyn ConsistencyStore {
        &self.consistency
    }

    /// 上一份一致性报告（`doctor` 展示历史用，§17.1 末段）。
    ///
    /// 不直接返回 `&SqliteConsistency`：那会把后端具体类型放进对外签名，与
    /// 本模块开头「业务层只拿到 trait」的约束冲突。
    pub fn last_consistency_report(
        &self,
        dataset_id: DatasetId,
    ) -> StorageResult<Option<ConsistencyReport>> {
        self.consistency.last_report(dataset_id)
    }

    /// 索引管理（§10.2）。
    pub fn index(&self) -> &dyn IndexStore {
        self.index.as_ref()
    }

    /// 缓存（§14）。
    pub fn cache(&self) -> &dyn CacheStore {
        self.cache.as_ref()
    }

    /// 生命周期：保留、清理、归档（§15）。
    pub fn lifecycle(&self) -> &dyn LifecycleStore {
        &self.lifecycle
    }

    /// 替换保留策略（§15.2「策略可配置」）。
    pub fn with_retention(&mut self, policy: RetentionPolicy) -> &mut Self {
        // 走 `with_policy` 而不是重建：重建会把已注入的缓存/审计丢回默认值
        self.lifecycle = self.lifecycle.clone().with_policy(policy);
        self
    }

    /// 注入清理审计出口（§15.3 第七项）。
    ///
    /// 本 crate 不依赖 `jpa-audit`（§20.2 依赖方向），因此审计实现由 `application`
    /// 注入；不注入时默认是 [`crate::RecordingAudit`]，即「留痕」仍会发生，只是
    /// 留在内存里。传 [`crate::NullAudit`] 可显式关闭留痕（仅测试场景）。
    pub fn with_cleanup_audit(&mut self, audit: Arc<dyn CleanupAudit>) -> &mut Self {
        self.lifecycle = self.lifecycle.clone().with_audit(audit);
        self
    }

    /// raw 不可变层（§4.2）。内存库返回 `Unsupported`。
    pub fn raw(&self) -> StorageResult<&dyn RawStore> {
        match self.raw.as_ref() {
            Some(store) => Ok(store),
            None => Err(StorageFailure::Unsupported(
                "当前存储后端没有文件层，raw 登记不可用".to_string(),
            )
            .into_storage("storage.raw")),
        }
    }

    /// 为某数据集版本打开列式写入句柄（§8.1/§11.5）。
    pub fn columnar(
        &self,
        dataset_id: DatasetId,
        version: u64,
        schema_id: impl Into<String>,
        at: Timestamp,
    ) -> StorageResult<Box<dyn ColumnarStore + '_>> {
        let layout = self.layout.as_ref().ok_or_else(|| {
            StorageFailure::Unsupported("内存库没有列式文件目录".to_string())
                .into_storage("storage.columnar")
        })?;
        Ok(Box::new(ColumnarEngine::new(
            layout.clone(),
            dataset_id,
            version,
            schema_id,
            at,
        )))
    }

    /// 崩溃恢复编排（§16.4 / §11.5）。
    pub fn recovery(&self) -> CrashRecovery {
        CrashRecovery::new(self.store.clone(), self.index.clone())
    }

    /// 数据库文件路径（诊断输出用；内存库为 `:memory:`）。
    pub fn database_path(&self) -> std::path::PathBuf {
        self.handles.path().to_path_buf()
    }

    /// 当前 schema 版本是否已到位（启动自检用）。
    pub fn is_migrated(&self) -> StorageResult<bool> {
        Ok(self.schemas().schema_version()? >= SUPPORTED_SCHEMA_VERSION)
    }

    /// 提交一个数据集版本：先校验清单，再落库（§11.5 提交点）。
    ///
    /// 清单不自洽时**不写库**——否则会出现「数据库说有三个文件、盘上一个都没有」
    /// 这种最危险的中间态。
    ///
    /// 「自洽」只覆盖清单内部（行数合计、路径相对性、校验和格式），它证明不了
    /// 文件真的在盘上：崩溃在「列式已写、SQLite 未提交」之前、或有人手工删过
    /// `datasets/`，拿旧清单重提交在纯内存校验里一路通过。因此这里额外核对
    /// **数据文件存在性**（§11.5 第 3 步）；索引与派生产物属于可重建/可缺失项，
    /// 不参与这道闸门。
    pub fn commit_manifest(
        &self,
        record: &DatasetRecord,
        manifest: &DatasetManifest,
    ) -> StorageResult<()> {
        manifest.ensure_ready_to_commit()?;
        if manifest.dataset_id != record.id || manifest.version != record.dataset_version {
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::Manifest,
                format!(
                    "清单指向 {}/v{}，与要提交的数据集版本 {}/v{} 不符",
                    manifest.dataset_id, manifest.version, record.id, record.dataset_version
                ),
            )
            .into_storage("storage.commit"));
        }
        if let Some(layout) = self.layout.as_ref() {
            let missing = crate::columnar::missing_parts(layout, manifest);
            if !missing.is_empty() {
                return Err(StorageFailure::Integrity(
                    crate::error::IntegrityTarget::FileHash,
                    format!(
                        "清单声明的列式文件不在盘上，拒绝提交这个版本：{}",
                        missing.join(", ")
                    ),
                )
                .into_storage("storage.commit"));
            }
            let missing_raw: Vec<&str> = manifest
                .files
                .iter()
                .filter(|entry| entry.kind == crate::manifest::DatasetFileKind::Raw)
                .filter(|entry| !layout.root().join(&entry.relative_path).exists())
                .map(|entry| entry.relative_path.as_str())
                .collect();
            if !missing_raw.is_empty() {
                return Err(StorageFailure::Integrity(
                    crate::error::IntegrityTarget::FileHash,
                    format!("清单声明的原始文件不在盘上：{}", missing_raw.join(", ")),
                )
                .into_storage("storage.commit"));
            }
        }
        let mut next = record.clone();
        next.manifest = Some(manifest.clone());
        next.record_count = manifest.record_count;
        next.size_bytes = manifest.total_size();
        // 提交点必须同时落 `dataset` 主行与 `dataset_version` 版本行：只写版本行会让
        // `datasets().get()` 读回旧记录数，也让 `crash_scan` 的清单缺失判定看不见这份
        // 清单（它遍历主行）。主行不存在时由同一条 upsert 顺手建出，避免调用方背隐藏前置条件。
        self.store.commit_dataset_version(&next, Timestamp::now())
    }

    /// 读取某批次登记（幂等复放与恢复都要看它，§11.4）。
    pub fn batch(&self, batch_id: BatchId) -> StorageResult<Option<BatchRecord>> {
        self.batches().get(batch_id)
    }
}

/// 默认保留策略（§15.2 表格）。
///
/// 直接取 [`RetentionPolicy::default`]：那张表的数字已经在 `traits.rs` 的
/// `Default` 实装里落了一次真相，这里再抄一份就成了双份真相。
fn retention_policy() -> RetentionPolicy {
    RetentionPolicy::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_key;
    use crate::dataset::{DatasetState, DatasetType};
    use crate::metadata::{EntityRow, FieldValue};
    use crate::traits::CacheKind;
    use jpa_kernel::WorkspaceId;

    fn temp_storage(tag: &str) -> (Storage, WorkspaceLayout) {
        let dir = std::env::temp_dir().join(format!("jpa-handle-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(dir);
        let storage = Storage::open(&layout, &OpenOptions::default()).unwrap();
        (storage, layout)
    }

    #[test]
    fn open_creates_layout_and_reports_full_capabilities() {
        let (storage, layout) = temp_storage("caps");
        let caps = storage.capabilities();
        assert_eq!(caps, StorageCapabilities::all_enabled());
        assert_eq!(caps.enabled_count(), 8);
        assert_eq!(storage.layout(), Some(&layout));
        assert!(
            storage.is_migrated().unwrap(),
            "open 必须把 schema 带到当前版本"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 生命周期与缓存的接线必须在句柄层面成立（§14.4）。
    ///
    /// `SqliteLifecycleStore` 支持 `with_cache`，但只有 `Storage::assemble` 真的把
    /// 这份 LRU 注进去，删除才会让缓存失效——否则能力层是通的、装配层是断的。
    #[test]
    fn cleanup_through_handle_invalidates_the_handle_cache() {
        let (storage, layout) = temp_storage("cache-inval");
        let id = DatasetId::new();
        let mut record = DatasetRecord::created(
            id,
            WorkspaceId::new(),
            DatasetType::Heap,
            1,
            Timestamp::now(),
        );
        record.state = DatasetState::Ready;
        storage.datasets().create(&record).unwrap();
        let key = cache_key(CacheKind::Query, &id, 1, "rows");
        storage
            .cache()
            .insert(CacheKind::Query, &key, b"stale")
            .unwrap();
        assert!(
            storage.cache().get(CacheKind::Query, &key).is_some(),
            "前置条件：缓存里得有该数据集的条目"
        );
        assert!(storage.lifecycle().hard_delete_dataset(id, true).unwrap());
        assert!(
            storage.cache().get(CacheKind::Query, &key).is_none(),
            "旧结果不得在数据集被删除后仍可命中"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn memory_backend_degrades_instead_of_failing_late() {
        let storage = Storage::in_memory(&OpenOptions::default()).unwrap();
        let caps = storage.capabilities();
        assert!(caps.metadata && caps.index && caps.cache && caps.lifecycle);
        assert!(!caps.raw && !caps.columnar && !caps.backup, "{caps:?}");
        // 能力为 false 的入口必须给出可判定的错误，而不是静默返回空
        assert!(matches!(
            storage.raw().err().map(|e| e.failure),
            Some(StorageFailure::Unsupported(_))
        ));
        let error = storage
            .columnar(DatasetId::new(), 1, "event", Timestamp::now())
            .err()
            .expect("内存库写不了列式文件");
        assert!(matches!(error.failure, StorageFailure::Unsupported(_)));
    }

    #[test]
    fn trait_objects_round_trip_metadata_and_datasets() {
        let (storage, layout) = temp_storage("traits");
        let row = EntityRow::new("jvm_instance", "jvm-1");
        storage.metadata().put(&row).unwrap();
        let read = storage.metadata().get("jvm_instance", "jvm-1").unwrap();
        assert_eq!(
            read.map(|row| row.id().unwrap_or_default().to_string())
                .as_deref(),
            Some("jvm-1")
        );

        let record = DatasetRecord::created(
            DatasetId::new(),
            WorkspaceId::new(),
            DatasetType::Gc,
            SUPPORTED_SCHEMA_VERSION,
            Timestamp::now(),
        );
        storage.datasets().create(&record).unwrap();
        assert_eq!(
            storage
                .datasets()
                .get(record.id)
                .unwrap()
                .unwrap()
                .dataset_type,
            DatasetType::Gc
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn columnar_handle_writes_a_real_part_and_commit_checks_the_manifest() {
        let (storage, layout) = temp_storage("columnar");
        let id = DatasetId::new();
        let rows: Vec<EntityRow> = (0..5_i64)
            .map(|index| {
                let mut row = EntityRow::new("event", format!("e{index}"));
                row.set("event_time", FieldValue::Integer(1_000 + index));
                row
            })
            .collect();
        let engine = storage.columnar(id, 1, "event", Timestamp::now()).unwrap();
        let manifest = engine
            .write("datasets/event/a.col", "event", &rows, 64, Timestamp::now())
            .unwrap();
        assert_eq!(manifest.record_count, 5);
        assert_eq!(engine.scan(&manifest, &[], &[]).unwrap().len(), 5);

        // 提交点：清单没落库前数据集读不到，落库后一致
        let mut record = DatasetRecord::created(
            id,
            WorkspaceId::new(),
            DatasetType::Event,
            SUPPORTED_SCHEMA_VERSION,
            Timestamp::now(),
        );
        storage.datasets().create(&record).unwrap();
        storage.commit_manifest(&record, &manifest).unwrap();
        record.manifest = Some(manifest.clone());
        let report = storage
            .consistency()
            .check(Some(id), Timestamp::now())
            .unwrap();
        assert!(report.is_consistent(), "{:?}", report.failed);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn commit_manifest_refuses_a_record_count_that_does_not_add_up() {
        let (storage, layout) = temp_storage("commit");
        let id = DatasetId::new();
        let record = DatasetRecord::created(
            id,
            WorkspaceId::new(),
            DatasetType::Event,
            SUPPORTED_SCHEMA_VERSION,
            Timestamp::now(),
        );
        storage.datasets().create(&record).unwrap();
        let mut manifest = DatasetManifest::new(id, 1, "event", Timestamp::now());
        manifest.record_count = 7;
        let error = storage
            .commit_manifest(&record, &manifest)
            .expect_err("声明与文件不符的清单必须被挡在提交点外");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(crate::error::IntegrityTarget::Manifest, _)
            ),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn recovery_and_index_handles_are_reachable_from_the_facade() {
        let (storage, layout) = temp_storage("recovery");
        assert_eq!(
            storage.index().declared().len(),
            crate::sqlite::migration::INDEXES.len()
        );
        assert!(
            storage.index().ensure().unwrap() == 0,
            "open 后索引应已建齐"
        );
        let scan = storage.recovery().scan().unwrap();
        assert!(scan.is_clean(), "{scan:?}");
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
