//! 数据生命周期服务（JPA-07-005 §15、§16；WP-P2-010）。
//!
//! ## 与 `storage::lifecycle` 的分工
//!
//! 存储层已经实现了到期判定、软删除、归档与物理清理（`LifecycleStore`）。本层不加
//! 第二套判定逻辑——**两份状态机必然漂移**——而是补上存储层刻意不做的四件决策：
//!
//! 1. **软删除优先**（§15.4）：[`LifecycleService::request_delete`] 只软删除。
//!    要物理删除必须再走一次带 `user_confirmed = true` 的显式调用，中间隔着
//!    一次引用检查。跳过这一步的接口不存在，因此「一个 bug 调用删掉用户数据」
//!    在这条路径上没有入口。
//! 2. **引用闸门**（§15.3、JPA-02-012 §25.3）：被 finding / evidence / 报告 /
//!    运行中任务引用的数据集**不得**物理删除，即使已到期。
//!    [`LifecycleService::delete_gate`] 把 `ReferenceCount` 翻成可展示的拒绝理由。
//! 3. **恢复编排**（§16.3/§16.4）：备份恢复与崩溃恢复是两件事。
//!    [`LifecycleService::restore_backup`] 走备份（需要用户确认，会覆盖当前库），
//!    [`LifecycleService::recover_workspace`] 走崩溃扫描（不改数据，只处置中间态）。
//!    两者混成一个「repair」入口是最危险的设计：用户以为在修索引，实际在回滚三天数据。
//! 4. **归档即转列式**（ADR-004 N3、JPA-09-005 §4.3 关键约束）：
//!    [`LifecycleService::archive_to_columnar`] 先走导出+逐行对账，再转状态。
//!    存储层的 `archive()` 只改状态而不知道「归档值不值得转列式」，那是服务层的决策。
//!
//! ## 审计留痕
//!
//! 清理动作会经过存储层的 [`jpa_storage::CleanupAudit`] 口子。本层提供
//! [`LifecycleService::with_cleanup_audit`]，把审计实现交给装配层（`application`
//! 有 `crates/audit`，存储层不能反向依赖）。

use jpa_kernel::{DatasetId, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{
    BackupManifest, BackupTarget, CleanupAudit, CleanupPreview, CleanupReport, DatasetState,
    RecoveryReport, ReferenceCount, RetentionPolicy, Storage,
};

use crate::columnar_export::{ColumnarExporter, ExportOutcome};
use crate::dataset_repository::storage_error;

/// 删除请求的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// 已软删除（数据仍在盘上，可恢复）
    SoftDeleted(DatasetId),
    /// 数据集不存在
    NotFound(DatasetId),
    /// 已是删除态，未重复操作
    AlreadyDeleted(DatasetId),
}

/// 物理删除的闸门结论。
///
/// 判据完全取自 [`ReferenceCount::can_hard_delete`] 与 [`ReferenceCount::blockers`]，
/// 本层不重数一遍引用——重数就会产生第二个口径，而两个口径的差值总是由用户承担。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteGate {
    /// 无引用，允许物理删除
    Clear,
    /// 被引用阻止（存储层给出的中文清单）
    Blocked(Vec<String>),
}

impl DeleteGate {
    /// 由引用计数构造。
    #[must_use]
    pub fn from_references(count: &ReferenceCount) -> Self {
        if count.can_hard_delete() {
            DeleteGate::Clear
        } else {
            DeleteGate::Blocked(count.blockers())
        }
    }

    /// 是否放行。
    #[must_use]
    pub const fn is_clear(&self) -> bool {
        matches!(self, DeleteGate::Clear)
    }

    /// 人类可读的拒绝理由（CLI 与报告直接引用）。
    #[must_use]
    pub fn reason(&self) -> Option<String> {
        match self {
            DeleteGate::Clear => None,
            DeleteGate::Blocked(items) => Some(format!(
                "数据集仍被引用（{}），按 §15.3 拒绝物理删除",
                items.join("、")
            )),
        }
    }
}

/// 生命周期编排服务。
#[derive(Debug, Clone)]
pub struct LifecycleService {
    storage: Storage,
}

impl LifecycleService {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 当前生效的保留策略。
    #[must_use]
    pub fn policy(&self) -> RetentionPolicy {
        self.storage.lifecycle().policy()
    }

    /// 替换保留策略（装配期调用；运行中替换只影响后续判定）。
    pub fn set_policy(&mut self, policy: RetentionPolicy) -> &mut Self {
        self.storage.with_retention(policy);
        self
    }

    /// 接上审计实现（每次清理动作留痕，§15.3 第七项）。
    pub fn with_cleanup_audit(&mut self, audit: std::sync::Arc<dyn CleanupAudit>) -> &mut Self {
        self.storage.with_cleanup_audit(audit);
        self
    }

    /// 清理预览：只读，不删任何东西（§15.3「提供清理预览」）。
    pub fn preview(&self, now: Timestamp) -> Result<CleanupPreview, JpaError> {
        self.storage
            .lifecycle()
            .preview_cleanup(now)
            .map_err(|error| storage_error("lifecycle.preview", &error))
    }

    /// 列出工作区数据集（含已软删除，供 UI 区分「看不见」与「已删除」）。
    pub fn list(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<Vec<jpa_storage::DatasetRecord>, JpaError> {
        self.storage
            .datasets()
            .list(workspace_id, None)
            .map_err(|error| storage_error("lifecycle.list", &error))
    }

    /// 请求删除：**只做软删除**，绝不物理删。
    ///
    /// 已处于 `DELETED` 时返回 [`DeleteOutcome::AlreadyDeleted`] 而不是报错——
    /// 「再删一次」在批处理里是常态，报错会让整个清理任务因为一个幂等动作失败。
    pub fn request_delete(
        &self,
        dataset_id: DatasetId,
        at: Timestamp,
    ) -> Result<DeleteOutcome, JpaError> {
        let Some(record) = self
            .storage
            .datasets()
            .get(dataset_id)
            .map_err(|error| storage_error("lifecycle.get", &error))?
        else {
            return Ok(DeleteOutcome::NotFound(dataset_id));
        };
        if record.state == DatasetState::Deleted {
            return Ok(DeleteOutcome::AlreadyDeleted(dataset_id));
        }
        let done = self
            .storage
            .lifecycle()
            .soft_delete_dataset(dataset_id, at)
            .map_err(|error| storage_error("lifecycle.soft_delete", &error))?;
        Ok(if done {
            DeleteOutcome::SoftDeleted(dataset_id)
        } else {
            DeleteOutcome::NotFound(dataset_id)
        })
    }

    /// 物理删除前的引用闸门（只读）。
    pub fn delete_gate(&self, dataset_id: DatasetId) -> Result<DeleteGate, JpaError> {
        let count = self.references(dataset_id)?;
        Ok(DeleteGate::from_references(&count))
    }

    /// 引用计数明细。
    pub fn references(&self, dataset_id: DatasetId) -> Result<ReferenceCount, JpaError> {
        self.storage
            .lifecycle()
            .reference_count(dataset_id)
            .map_err(|error| storage_error("lifecycle.references", &error))
    }

    /// 物理删除：必须显式带用户确认，且必须先过引用闸门。
    ///
    /// 两道闸门都在本层拦，而不是指望存储层：存储层的 `user_confirmed` 只有一条，
    /// 引用检查与确认检查分开返回，调用方才有能力把「为什么不能删」讲清楚。
    pub fn purge_dataset(
        &self,
        dataset_id: DatasetId,
        user_confirmed: bool,
    ) -> Result<bool, JpaError> {
        if !user_confirmed {
            return Err(JpaError::permission_denied(
                "物理删除需要用户显式确认（§15.4 软删除优先，未确认不得回收磁盘）",
            )
            .with_operation("data-access.lifecycle.purge")
            .with_module("jpa-data-access")
            .with_target(dataset_id.to_string()));
        }
        let gate = self.delete_gate(dataset_id)?;
        if let Some(reason) = gate.reason() {
            return Err(JpaError::permission_denied(reason)
                .with_operation("data-access.lifecycle.purge")
                .with_module("jpa-data-access")
                .with_target(dataset_id.to_string()));
        }
        self.storage
            .lifecycle()
            .hard_delete_dataset(dataset_id, true)
            .map_err(|error| storage_error("lifecycle.hard_delete", &error))
    }

    /// 归档数据集：状态转 `ARCHIVED`，文件保留（§15.1）。
    pub fn archive(&self, dataset_id: DatasetId, at: Timestamp) -> Result<bool, JpaError> {
        self.storage
            .lifecycle()
            .archive(dataset_id, at)
            .map_err(|error| storage_error("lifecycle.archive", &error))
    }

    /// 归档即转列式（ADR-004 N3）：先导出列式 part 并逐行对账，
    /// 再把数据集转 `ARCHIVED`，返回导出结论（part 数、字节数、对账结果）。
    ///
    /// 两个必须注意的口径：
    /// - **顺序不可颠倒**：导出会给数据集提交新版本，新版本从 `CREATED` 走回导入时
    ///   声明的那个完整性档位（原本 `READY` 的回 `READY`，原本 `PARTIAL` 的**仍是**
    ///   `PARTIAL`，见 [`ColumnarExporter`] 对 JPA-02-012 §3.6 的处理），而
    ///   [`ColumnarExporter::export`] 对 `ARCHIVED`/`DELETED` 直接拒绝（终态不接新写）。
    ///   先归档再转列式会必然失败——这是想要的行为：归档后的数据不该被一个后台
    ///   动作静默复活；要重做就先 [`LifecycleService::restore_dataset`]；
    /// - **不开合并**（[`ColumnarExporter::with_merge`]）：合并会先写一份副本再把旧
    ///   part 留下等回收，归档瞬间占用反而变大。归档场景真正需要的是「少而大的 part」，
    ///   那由 `rows_per_part` 控制，所以下面用默认 part 尺寸而不是先分片再合。
    ///
    /// 存储层的 `archive()` 会先校「盘上文件齐」再写侧车清单、最后回读比对（§15.1），
    /// 所以本方法产出的列式 part 必然进入归档证据；`archive()` 本身仍是纯状态转换。
    pub fn archive_to_columnar(
        &self,
        dataset_id: DatasetId,
        at: Timestamp,
    ) -> Result<ExportOutcome, JpaError> {
        let outcome = ColumnarExporter::new(self.storage.clone()).export(dataset_id, at.clone())?;
        self.archive(dataset_id, at)?;
        Ok(outcome)
    }

    /// 从归档恢复为可查询态（`ARCHIVED → READY`）。
    pub fn restore_dataset(&self, dataset_id: DatasetId, at: Timestamp) -> Result<(), JpaError> {
        self.storage
            .datasets()
            .set_state(dataset_id, DatasetState::Ready, at)
            .map_err(|error| storage_error("lifecycle.restore_dataset", &error))?;
        // 归档期间缓存里可能留着「不可查询」的旧判定，恢复后必须失效
        self.storage.cache().invalidate_dataset(&dataset_id);
        Ok(())
    }

    /// 执行到期清理（一次调用做完「到期软删 + 已软删的物理回收」）。
    pub fn purge_expired(
        &self,
        now: Timestamp,
        user_confirmed: bool,
    ) -> Result<CleanupReport, JpaError> {
        self.storage
            .lifecycle()
            .purge_expired(now, user_confirmed)
            .map_err(|error| storage_error("lifecycle.purge_expired", &error))
    }

    /// 备份工作区（§16.1 七类对象）。
    pub fn backup(
        &self,
        targets: &[BackupTarget],
        at: Timestamp,
    ) -> Result<BackupManifest, JpaError> {
        self.storage
            .backup()
            .backup(targets, at)
            .map_err(|error| storage_error("lifecycle.backup", &error))
    }

    /// 列出历史备份。
    pub fn backups(&self) -> Result<Vec<BackupManifest>, JpaError> {
        self.storage
            .backup()
            .list()
            .map_err(|error| storage_error("lifecycle.backups", &error))
    }

    /// 从备份恢复（**覆盖当前库**，因此必须带用户确认）。
    pub fn restore_backup(
        &self,
        backup_id: &str,
        user_confirmed: bool,
    ) -> Result<RecoveryReport, JpaError> {
        if !user_confirmed {
            return Err(JpaError::permission_denied(
                "从备份恢复会覆盖当前数据库，需要用户显式确认（§16.3）",
            )
            .with_operation("data-access.lifecycle.restore_backup")
            .with_module("jpa-data-access"));
        }
        self.storage
            .backup()
            .restore(backup_id, true)
            .map_err(|error| storage_error("lifecycle.restore", &error))
    }

    /// 崩溃恢复：先扫描、再执行自动动作。
    ///
    /// 与 [`LifecycleService::restore_backup`] 的区别写在模块头：这里不覆盖任何
    /// 已提交数据，只处置 §11.5 的中间态。
    pub fn recover_workspace(
        &self,
        at: Timestamp,
    ) -> Result<jpa_storage::RecoveryOutcome, JpaError> {
        self.storage
            .recovery()
            .run(&at)
            .map_err(|error| storage_error("lifecycle.recover", &error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_passes_the_storage_blockers_through_verbatim() {
        let mut count = ReferenceCount::default();
        assert!(DeleteGate::from_references(&count).is_clear());
        assert!(DeleteGate::from_references(&count).reason().is_none());
        count.findings = 2;
        count.running_tasks = 1;
        let gate = DeleteGate::from_references(&count);
        assert!(!gate.is_clear());
        let reason = gate.reason().expect("被引用时应有理由");
        assert!(reason.contains("Finding×2"), "{reason}");
        assert!(reason.contains("运行中任务×1"), "{reason}");
        // 快照共享阻止删除但不计入 total()：闸门必须走 can_hard_delete 而不是 total
        let shared = ReferenceCount {
            shared_snapshots: 1,
            ..ReferenceCount::default()
        };
        assert_eq!(shared.total(), 0);
        assert!(!DeleteGate::from_references(&shared).is_clear());
    }

    #[test]
    fn delete_outcome_distinguishes_absent_from_already_deleted() {
        let id = DatasetId::new();
        assert_ne!(
            DeleteOutcome::NotFound(id),
            DeleteOutcome::AlreadyDeleted(id)
        );
        assert_eq!(
            DeleteOutcome::SoftDeleted(id),
            DeleteOutcome::SoftDeleted(id)
        );
    }
}
