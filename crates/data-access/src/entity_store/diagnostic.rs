//! 诊断任务本体 → `diagnostic_task` 行的双向映射（WP-P7-010 / WP-P7-012，
//! JPA-05-001 §7.1、§4.8）。
//!
//! 与 [`super::metric`]、[`super::lock`] 同一形态，只有**一则**：`DiagnosticPlan`
//! 不落独立行。理由是 §7.1 把计划定为任务的组成字段而不是独立实体，且
//! `migration.rs` 的 P7 四表里没有 `diagnostic_plan` 表——为它建表等于替规范
//! 加一张没有的表（与 [`super::lock`] 头「为什么只有三则」同一条纪律）。
//! 计划的完整形态在 `metadata_json`，`budget_json` 只提升其中的预算子段。
//!
//! # 三段引用只落 ID，不落内容
//!
//! [`super::super`] 的表设计注释已钉住：`authorization_ref` / `audit_ref`
//! 是**引用列**。本层把它们各自的 2~3 个子引用整体序列化成 JSON 而不是拆列，
//! 有两个原因：
//!
//! 1. 拆列就得改 `TableSpec`，而表在 Stage 1 已定稿（**D-119** 同条纪律）；
//! 2. 更本质的是——`AuthorizationRef::policy_version` 记录的是「授权判定时生效的
//!    策略版本」，它与 `token_ref` 必须**同读同写**才有审计意义。拆成两列之后
//!    只按 `token_ref` 过滤的查询会把「有令牌但策略版本对不上」的行当成合规行。
//!
//! 因此这里的取舍是「列可查性」让位于「引用不可拆」。**明文令牌仍然不落**：
//! `token_ref` 是标识而不是凭据（JPA-05-008 §6.6）。
//!
//! # 三条落库纪律
//!
//! 1. **`target_pid` 落 INTEGER 且可空**：`None` 表示「尚未定位到进程」，
//!    落 `0` 会被 `WHERE target_pid = 0` 读成一个真实存在过的进程。
//! 2. **`confidence` 缺值落 NULL 不落 0.0**：`0.0` 是「有结论且完全不可信」，
//!    `NULL` 是「还没有结论」，在 §4.8 的影响评估复核里是两回事。
//! 3. **`status` 列写授权状态**：WP-P7-012 的「未授权执行」反证用例需要一条
//!    不解 `metadata_json` 就能点出违规行的 SQL（PD-25 族纪律：只有正例的
//!    门禁等于没门禁）。

use jpa_domain::diagnostic::DiagnosticTask;
use jpa_storage::FieldValue;

use super::{json_column, millis, opt_tag, opt_text, tag, text, EntityMapping};

impl EntityMapping for DiagnosticTask {
    const TABLE: &'static str = "diagnostic_task";

    fn entity_id(&self) -> String {
        self.task_id.to_string()
    }

    /// `AUTHORIZED` / `UNAUTHORIZED` 两档。判定取自
    /// [`jpa_domain::diagnostic::AuthorizationRef::is_granted`]，本层不复算条件——
    /// 复算就会让「列说授权了、对象说不一致」成为可能。
    fn status_label(&self) -> Option<FieldValue> {
        Some(text(if self.authorization.is_granted() {
            "AUTHORIZED"
        } else {
            "UNAUTHORIZED"
        }))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("diagnostic_task_id", text(self.task_id.to_string())),
            // 调度侧身份可空：`CREATED`/`VALIDATING`/`REJECTED` 三段都可能在
            // 还没有 task 行时被记录（字段注释已钉）。这是「不建第二套调度器」
            // 的反证面——本表不自带调度状态。
            (
                "task_ref",
                opt_text(&self.task_ref.as_ref().map(ToString::to_string)),
            ),
            (
                "jvm_instance_id",
                opt_text(&self.target_jvm_instance.as_ref().map(ToString::to_string)),
            ),
            (
                "target_pid",
                self.observed_pid
                    .map_or(FieldValue::Null, |pid| FieldValue::Integer(i64::from(pid))),
            ),
            ("diagnostic_type", tag(&self.diagnostic_type)),
            ("phase", tag(&self.phase)),
            ("authorization_ref", json_column(&self.authorization)),
            ("audit_ref", json_column(&self.audit)),
            // §4.8 要求「当时预计影响是什么」可回查，因此整枚影响评估入列，
            // 而不是只提 severity——只有 severity 就无法复核「评估是否真的做了」。
            ("target_impact_json", json_column(&self.impact)),
            ("budget_json", json_column(&self.plan.budget)),
            // 单值列只存首个引用（§7.1 的 `Result References` 是复数）：
            // 完整清单在 `metadata_json`，本列只承担「有没有产物」的可查性。
            (
                "artifact_ref",
                opt_text(&self.primary_result_reference().map(str::to_owned)),
            ),
            ("requested_at", millis(Some(&self.requested_at))),
            ("started_at", millis(self.started_at.as_ref())),
            ("finished_at", millis(self.finished_at.as_ref())),
            ("cancel_reason", opt_tag(&self.cancel_reason)),
            ("error_code", opt_text(&self.error_code)),
            (
                "confidence",
                self.confidence
                    .as_ref()
                    .map_or(FieldValue::Null, |c| FieldValue::Real(f64::from(c.value()))),
            ),
        ]
    }
}
