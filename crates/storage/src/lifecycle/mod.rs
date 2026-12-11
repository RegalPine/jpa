//! 数据生命周期（JPA-07-005 §15 保留与清理、§16.3/§16.4 恢复）。
//!
//! 四个子模块按 §20.1 的命名拆分，职责边界是「谁有权改变数据的可见性」：
//!
//! | 模块 | 职责 | 是否写库 | 是否删文件 |
//! |---|---|---|---|
//! | [`retention`] | §15.2 策略表 + 到期判定 | 否 | 否 |
//! | [`cleanup`] | §15.3 七项前置检查 + §15.4 软/物理删除 | 是 | 是 |
//! | [`archive`] | 归档侧车清单（归档后仍能自证） | 否 | 否 |
//! | [`recovery`] | §16.4 崩溃检查的处置编排 | 是 | 仅临时文件 |
//!
//! ## §15.3 七项前置检查的实现位置
//!
//! 1. 检查引用关系 → [`cleanup::SqliteLifecycleStore::reference_count`]
//!    （`analysis_task` / `evidence` / `report` 的显式列）；
//! 2. 检查正在运行的任务 → 同上，`analysis_task.completed_at IS NULL`；
//! 3. 检查报告引用 → 同上 `reports`；
//! 4. 检查是否存在共享数据集 → 同上 `shared_snapshots`（`dataset_snapshot` 成员）；
//! 5. 提供清理预览 → [`LifecycleStore::preview_cleanup`](crate::traits::LifecycleStore)；
//! 6. 支持用户确认 → 所有写路径都带 `user_confirmed`，未确认落 `Conflict`；
//! 7. 记录审计信息 → [`cleanup::CleanupAudit`] 钩子（本 crate 不依赖 `jpa-audit`，
//!    由上层注入实现，保持 §20.2 的依赖方向）。
//!
//! ## 与 `sqlite::backup` 的分工
//!
//! §16.3 的**十步恢复**已在 [`crate::sqlite::backup`] 内实现（它需要读备份库）；
//! 本模块的 [`recovery`] 负责 §16.4 的**启动检查处置**：把 [`CrashScan`](crate::traits::CrashScan)
//! 的七项发现转成可执行动作，并守住「自动恢复不能删除唯一原始数据」这条硬约束。

pub(crate) mod archive;
pub(crate) mod cleanup;
pub(crate) mod recovery;
pub(crate) mod retention;
