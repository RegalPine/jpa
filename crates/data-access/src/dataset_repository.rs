//! Dataset 仓储（JPA-07-005 §13、JPA-09-003 §4.3.2；WP-P2-010）。
//!
//! ## 本层存在的理由
//!
//! `jpa-storage` 的 [`DatasetStore`] 已经实现了七态状态机、版本与快照，但它只认
//! 「表 + 行」。`application` 需要的是另外三件在存储层刻意不做的事：
//!
//! 1. **按 ID 取不到就报错**，而不是回 `None` 让每个调用方各写一套提示语——
//!    错误文案与 `ExitCode::TargetNotFound` 必须统一，否则 CLI 与 Desktop 对同一
//!    种失败给不同退出码；
//! 2. **写路径的前置校验顺序**：`CREATED → INGESTING → READY` 这条路径上，
//!    「先推进状态再写数据」与「先写数据再推进状态」是两种语义。本层固定为
//!    **数据落库成功才推进**（§11.5 第 5~7 步的提交点在 [`Storage::commit_manifest`]），
//!    因此不存在「状态是 READY 但记录数是 0」的窗口；
//! 3. **可查询性判定**（§13.2 + §17.3）：`PARTIAL` 允许读但必须带缺口声明。
//!    这个判定如果散落在各查询实现里，就一定会有人写成 `state == READY`，
//!    把「有已知缺口的数据」变成「查不到数据」。
//!
//! ## 版本语义（§13.3）
//!
//! 重新导入**不覆盖**历史版本：[`DatasetRepository::publish_new_version`] 复制身份字段、
//! 版本 +1、状态回到 `CREATED`，旧版本行留在 `dataset_version` 表里。因此
//! [`DatasetRepository::version`] 可以取到任意历史版本的记录，分析结果引用
//! `(dataset_id, dataset_version)` 就能稳定复现（§13.4）。

use jpa_kernel::{DatasetId, ExitCode, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{
    DatasetManifest, DatasetRecord, DatasetSnapshot, DatasetState, DatasetType, Storage,
    SUPPORTED_SCHEMA_VERSION,
};

/// 把存储层错误包成本层的 `JpaError`（保留原文，不重新编码错误分类）。
pub(crate) fn storage_error(operation: &str, error: &jpa_storage::StorageError) -> JpaError {
    JpaError::storage_failure(error.to_string())
        .with_operation(format!("data-access.{operation}"))
        .with_module("jpa-data-access")
}

/// 数据集不存在时的统一错误（CLI/Desktop 共用同一条退出码路径）。
pub(crate) fn not_found(what: &str, id: &str, operation: &str) -> JpaError {
    JpaError::invalid_input(format!("{what}不存在: {id}"))
        .with_exit_code(ExitCode::TargetNotFound)
        .with_operation(format!("data-access.{operation}"))
        .with_module("jpa-data-access")
        .with_target(id.to_string())
}

/// 面向领域对象的 Dataset 仓储。
///
/// 廉价 `clone`：内部 [`Storage`] 句柄全是 `Arc`，克隆体共享同一工作区数据库。
#[derive(Debug, Clone)]
pub struct DatasetRepository {
    storage: Storage,
}

impl DatasetRepository {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 底层存储句柄（生命周期服务与导入事务需要共用同一个）。
    #[must_use]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// 新建数据集并落库，返回登记后的记录。
    ///
    /// `schema_version` 取 [`SUPPORTED_SCHEMA_VERSION`]：数据行与表结构版本同源，
    /// 避免出现「表已迁移到 v2、新数据集仍写 v1 标签」这种无法回溯的组合。
    pub fn create(
        &self,
        workspace_id: WorkspaceId,
        dataset_type: DatasetType,
        at: Timestamp,
    ) -> Result<DatasetRecord, JpaError> {
        let record = DatasetRecord::created(
            DatasetId::new(),
            workspace_id,
            dataset_type,
            SUPPORTED_SCHEMA_VERSION,
            at,
        );
        self.storage
            .datasets()
            .create(&record)
            .map_err(|error| storage_error("dataset.create", &error))?;
        Ok(record)
    }

    /// 按 ID 读取。
    pub fn get(&self, id: DatasetId) -> Result<Option<DatasetRecord>, JpaError> {
        self.storage
            .datasets()
            .get(id)
            .map_err(|error| storage_error("dataset.get", &error))
    }

    /// 按 ID 读取，取不到即报 `TARGET_NOT_FOUND`。
    pub fn require(&self, id: DatasetId, operation: &str) -> Result<DatasetRecord, JpaError> {
        self.get(id)?
            .ok_or_else(|| not_found("数据集", &id.to_string(), operation))
    }

    /// 读取指定历史版本（§13.3：版本不覆盖，所以必须可按版本取）。
    pub fn get_version(
        &self,
        id: DatasetId,
        version: u64,
    ) -> Result<Option<DatasetRecord>, JpaError> {
        self.storage
            .datasets()
            .get_version(id, version)
            .map_err(|error| storage_error("dataset.get_version", &error))
    }

    /// 读取指定历史版本，取不到即报错。
    pub fn require_version(
        &self,
        id: DatasetId,
        version: u64,
        operation: &str,
    ) -> Result<DatasetRecord, JpaError> {
        self.get_version(id, version)?.ok_or_else(|| {
            JpaError::invalid_input(format!(
                "数据集 {id} 没有版本 v{version}（历史版本不会被覆盖，缺行即为从未产生）"
            ))
            .with_exit_code(ExitCode::TargetNotFound)
            .with_operation(format!("data-access.{operation}"))
            .with_module("jpa-data-access")
            .with_target(id.to_string())
        })
    }

    /// 列出工作区内的数据集；`state` 为 `None` 时列全部（含已软删除）。
    pub fn list(
        &self,
        workspace_id: WorkspaceId,
        state: Option<DatasetState>,
    ) -> Result<Vec<DatasetRecord>, JpaError> {
        self.storage
            .datasets()
            .list(workspace_id, state)
            .map_err(|error| storage_error("dataset.list", &error))
    }

    /// 当前版本号。
    pub fn version(&self, id: DatasetId) -> Result<u64, JpaError> {
        Ok(self.require(id, "dataset.version")?.dataset_version)
    }

    /// 推进状态（合法性由存储层状态机校验，非法跳转返回错误而非静默忽略）。
    pub fn transition(
        &self,
        id: DatasetId,
        target: DatasetState,
        at: Timestamp,
    ) -> Result<DatasetRecord, JpaError> {
        self.storage
            .datasets()
            .set_state(id, target, at)
            .map_err(|error| storage_error("dataset.transition", &error))
    }

    /// 登记一次导入结果并把状态推进到 `READY` / `PARTIAL`。
    ///
    /// `complete` 由调用方（导入器）显式给出，本层不猜：`record_count > 0` 既不
    /// 证明完整也不证明有缺口（§3.6 虚假精确禁止）。
    pub fn mark_ingested(
        &self,
        id: DatasetId,
        records: u64,
        size_bytes: u64,
        time_range: jpa_storage::TimeRangeRecord,
        complete: bool,
        at: Timestamp,
    ) -> Result<DatasetRecord, JpaError> {
        let mut record = self.require(id, "dataset.mark_ingested")?;
        record
            .mark_ingested(records, size_bytes, time_range, complete, at)
            .map_err(|error| storage_error("dataset.mark_ingested", &error))?;
        // 必须整行写回：`set_state` 只动状态列，用它落导入结果会把记录数、
        // 字节数与时间范围留在旧值上——状态说 READY，数字却还是导入前的。
        self.persist(&record, "dataset.mark_ingested")?;
        self.require(id, "dataset.mark_ingested")
    }

    /// 关联来源（一次导入常同时产生 JFR + GC Log，因此是多对多）。
    pub fn attach_sources(
        &self,
        id: DatasetId,
        sources: &[jpa_kernel::DataSourceId],
        at: Timestamp,
    ) -> Result<DatasetRecord, JpaError> {
        let mut record = self.require(id, "dataset.attach_sources")?;
        for source in sources {
            if !record.source_references.contains(source) {
                record.source_references.push(*source);
            }
        }
        record.updated_at = at;
        self.persist(&record, "dataset.attach_sources")?;
        self.require(id, "dataset.attach_sources")
    }

    /// 整行落库：主行 + 当前版本行同步更新。
    ///
    /// 存储层没有「更新任意字段」的入口（§6.1 通用字段由仓储填），本层的每次
    /// 字段变更都必须同时反映到主行与版本行，否则 `get()` 与 `get_version()` 会
    /// 给出同一版本的两套数字。
    fn persist(&self, record: &DatasetRecord, operation: &str) -> Result<(), JpaError> {
        let store = self.storage.datasets();
        store
            .create(record)
            .map_err(|error| storage_error(operation, &error))?;
        store
            .put_version(record)
            .map_err(|error| storage_error(operation, &error))
    }

    /// 提交清单（§11.5 提交点，含文件存在性闸门）。
    pub fn commit(
        &self,
        record: &DatasetRecord,
        manifest: &DatasetManifest,
    ) -> Result<(), JpaError> {
        self.storage
            .commit_manifest(record, manifest)
            .map_err(|error| storage_error("dataset.commit", &error))
    }

    /// 当前清单。
    pub fn manifest(&self, id: DatasetId) -> Result<Option<DatasetManifest>, JpaError> {
        self.storage
            .datasets()
            .current_manifest(id)
            .map_err(|error| storage_error("dataset.manifest", &error))
    }

    /// 产生新版本并落库（§13.3：旧版本行保留）。
    pub fn publish_new_version(
        &self,
        id: DatasetId,
        at: Timestamp,
    ) -> Result<DatasetRecord, JpaError> {
        let current = self.require(id, "dataset.new_version")?;
        // 先把当前状态钉进版本行，再让主行前进。顺序反过来会让 v{n} 的
        // 最终形态（含清单与记录数）永远拿不到，§13.3 的「旧版本可回溯」就空了。
        self.storage
            .datasets()
            .put_version(&current)
            .map_err(|error| storage_error("dataset.new_version", &error))?;
        let next = current.new_version(at);
        self.persist(&next, "dataset.new_version")?;
        Ok(next)
    }

    /// 固化并保存快照，把快照绑定到某个分析任务（§13.4）。
    ///
    /// 无清单且无记录的数据集不构成可复现快照——此时返回错误而不是 `None`，
    /// 因为调用方是在「声明这次分析可复现」的语境下调用它的。
    pub fn pin_snapshot(
        &self,
        id: DatasetId,
        analysis_task_id: Option<jpa_kernel::TaskId>,
        at: Timestamp,
    ) -> Result<DatasetSnapshot, JpaError> {
        let record = self.require(id, "dataset.pin_snapshot")?;
        let manifest = self.manifest(id)?.ok_or_else(|| {
            JpaError::invalid_input(format!(
                "数据集 {id} 尚未提交清单，无法固化可复现快照（§13.4）"
            ))
            .with_operation("data-access.dataset.pin_snapshot")
            .with_module("jpa-data-access")
        })?;
        let mut snapshot = DatasetSnapshot::take(&record, manifest, at).ok_or_else(|| {
            JpaError::invalid_input(format!("数据集 {id} 是空的，快照没有意义"))
                .with_operation("data-access.dataset.pin_snapshot")
                .with_module("jpa-data-access")
        })?;
        snapshot.analysis_task_id = analysis_task_id;
        self.storage
            .datasets()
            .save_snapshot(&snapshot)
            .map_err(|error| storage_error("dataset.pin_snapshot", &error))?;
        Ok(snapshot)
    }

    /// 读取快照。
    pub fn snapshot(
        &self,
        id: DatasetId,
        version: u64,
    ) -> Result<Option<DatasetSnapshot>, JpaError> {
        self.storage
            .datasets()
            .load_snapshot(id, version)
            .map_err(|error| storage_error("dataset.snapshot", &error))
    }

    /// 快照是否仍与当前版本一致（分析结果是否已过期）。
    pub fn snapshot_is_current(&self, snapshot: &DatasetSnapshot) -> Result<bool, JpaError> {
        Ok(self
            .get(snapshot.dataset_id)?
            .is_some_and(|record| snapshot.still_matches(&record)))
    }

    /// 按类型统计（§10.2 索引的存在理由，也是 doctor 的体检项）。
    pub fn count_by_type(&self) -> Result<Vec<(DatasetType, u64)>, JpaError> {
        self.storage
            .datasets()
            .count_by_type()
            .map_err(|error| storage_error("dataset.count_by_type", &error))
    }

    /// 判定该数据集能否被查询，并给出**读侧必须一并返回**的口径。
    ///
    /// 返回类型刻意把 `confidence_limit` 做成字段而不是让调用方去 `match` 状态：
    /// 只要拿到可查询判定，缺口声明就已经在手上了，没有「忘了带说明」这条路可走。
    pub fn queryability(&self, id: DatasetId) -> Result<Queryability, JpaError> {
        let record = self.require(id, "dataset.queryability")?;
        if !record.is_queryable() {
            return Err(JpaError::invalid_input(format!(
                "数据集 {id} 处于 {}，不可查询（§13.2 只有 READY / PARTIAL 可对外读数）",
                record.state.label()
            ))
            .with_operation("data-access.dataset.queryability")
            .with_module("jpa-data-access")
            .with_target(id.to_string()));
        }
        Ok(Queryability {
            state: record.state,
            record_count: record.record_count,
            confidence_limit: match record.state {
                DatasetState::Partial => Some(
                    "数据集标记为 PARTIAL：本次结论只覆盖已导入部分，缺口范围见清单与解析会话"
                        .to_string(),
                ),
                _ => None,
            },
        })
    }
}

/// 一次可查询性判定的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queryability {
    /// 判定时的状态
    pub state: DatasetState,
    /// 记录数
    pub record_count: u64,
    /// 读侧必须附带的可信度上限；`None` 表示无已知缺口声明
    pub confidence_limit: Option<String>,
}

impl Queryability {
    /// 是否为「完整可用」（READY 且无缺口声明）。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.state == DatasetState::Ready && self.confidence_limit.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queryability_only_admits_ready_and_partial() {
        // 状态集合本身的可查询性判定不依赖数据库，先用纯函数覆盖四态
        assert!(DatasetState::Ready.is_queryable());
        assert!(DatasetState::Partial.is_queryable());
        assert!(!DatasetState::Created.is_queryable());
        assert!(!DatasetState::Corrupted.is_queryable());
        assert!(!DatasetState::Deleted.is_queryable());
    }

    #[test]
    fn partial_state_carries_a_confidence_limit_shape() {
        let partial = Queryability {
            state: DatasetState::Partial,
            record_count: 10,
            confidence_limit: Some("PARTIAL".to_string()),
        };
        assert!(!partial.is_complete());
        assert_eq!(partial.record_count, 10);
        assert!(DatasetState::parse("PARTIAL") == Some(DatasetState::Partial));
    }
}
