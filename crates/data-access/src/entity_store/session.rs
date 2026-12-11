//! 采集会话投影 → `collection_session` 行的映射（**D-119** 的闭环落点）。
//!
//! 只有**一则**：`CollectionSession` 的表是 P7 Stage 1 建的，本轮**不加不减列**
//! （追溯矩阵 §3.9 的 D-119 行原文）。
//!
//! # 这一则为什么拖了两个里程碑
//!
//! P7 [`super::metric`] 头部记的挂账理由是「会话的行由 collector-core 的状态机产生，
//! 而 collector-* 依架构守护不得依赖 data-access，映射只能住在 data-access」。
//! 那个约束至今成立，但**它不等于映射建不出来**——缺的只是一个两侧都看得见的类型。
//! 同一条 `JPA-09-003 §4.4` 依赖方向在 P8 被写成 `domain::anomaly` 的三则登记类型
//! （见那个模块头：「P7 的 `collection_session` 就是因此挂账 D-119，本轮不得重犯」），
//! 本层就用同一个解：[`jpa_domain::diagnostic::CollectionSessionRecord`] 是会话的
//! **落库投影**（P7 `CapabilityProfileRow` 同法），写侧是
//! `collector_core::contract::CollectionSession::to_record()`，读侧是本文件的
//! `EntityMapping`，三者都不引入新依赖边。
//!
//! # 三条落库裁定
//!
//! 1. **`status` 通用列恒 NULL**：本表有专列 `session_state` 承载十三态标签
//!    （`JPA-03-004 §4.3` 的图就是词表）。与 [`super::diagnosis`] 里
//!    `performance_anomaly.lifecycle_state` 的处理完全同法——同一个事实不占两列。
//! 2. **`requested_at` 不写**：§4.2 十字段里没有「请求提交时刻」，`Started At` 是
//!    会话出生时刻。用 `started_at` 冒充会让 §16.4 的「排队等待」永远为 0，
//!    而留 NULL 至少能被读成「未采集」。**`duration_ms` 同理只能现算**
//!    （[`jpa_domain::diagnostic::CollectionSessionRecord::duration_ms`]）：
//!    未结束的会话落 NULL，不用查询时刻倒推一个会随时间变化的数。
//! 3. **`dropped_count` 的 NULL 与 0 分列**：`migration.rs` 的列注释原文是
//!    「NULL 与 0 的区分即『未发生背压丢弃』与『确实丢了 0 条』在报告里必须是两回事」。
//!    因此无结果的会话落 NULL 而**不写 0**，`artifact_count` 反过来总是写整数
//!    （零产物本身是事实）。这两列形态不同是刻意的，不是笔误。

use jpa_domain::diagnostic::CollectionSessionRecord;
use jpa_storage::FieldValue;

use super::{json_column, millis, opt_text, text, EntityMapping};

impl EntityMapping for CollectionSessionRecord {
    const TABLE: &'static str = "collection_session";

    fn entity_id(&self) -> String {
        self.session_id.to_string()
    }

    /// 会话态住在专列 `session_state`，故通用 `status` 列留 NULL（裁定 1）。
    fn status_label(&self) -> Option<FieldValue> {
        None
    }

    /// 清单逐列对 `CollectionSessionRecord::COLUMN_NAMES`，由
    /// `tests/entity_store.rs::wp_p8_d119_*` 与 `declared_columns("collection_session")` 双向对账。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            // 幂等键：唯一索引 `ux_collection_session_request` 的列，空串会在库里
            // 与第二条会话冲突，因此类型侧就是非 `Option` 的 `String`。
            ("session_id", text(self.session_id.to_string())),
            ("request_id", text(self.request_id.clone())),
            // §4.2 的 Operation 落本列（表里没有 operation 列），改名理由写在类型上。
            ("collector_kind", text(self.operation.clone())),
            (
                "jvm_instance_id",
                opt_text(&self.jvm_instance_id.as_ref().map(ToString::to_string)),
            ),
            // `jvm_instance_id` 落 NULL 而不落 "0"：`0` 是一个真实存在过的进程号，
            // 未校验出身份时写 0 会把「不知道」读成「PID 是 0」。
            (
                "target_pid",
                FieldValue::Integer(i64::from(self.target_pid)),
            ),
            ("session_state", text(self.session_state.clone())),
            ("protocol_version", opt_text(&self.protocol_version)),
            ("started_at", millis(Some(&self.started_at))),
            ("ended_at", millis(self.ended_at.as_ref())),
            // CancelReason 是 serde SCREAMING_SNAKE_CASE 枚举，直接取其标签；
            // 它与 `error_code` 分列是刻意的（「谁让我停」≠「我为什么停」）。
            ("cancel_reason", opt_text(&self.cancel_reason.map(label_of))),
            ("error_code", opt_text(&self.error_code)),
            ("error_message", opt_text(&self.error_message)),
            ("artifact_count", count(self.artifact_count)),
            (
                "dropped_count",
                self.dropped_count.map_or(FieldValue::Null, count),
            ),
            // 预算快照整段进 JSON：它的七个上界各是一列还是一个小对象，规范没有规定，
            // 而拆成七列会让「本次会话生效的预算」在跨版本读取时无法判断缺列的语义
            // （缺列 = 不设限 还是 = 未声明？）。声明式对象整体存、整体读回。
            (
                "budget_json",
                self.budget.as_ref().map_or(FieldValue::Null, json_column),
            ),
            (
                "duration_ms",
                self.duration_ms()
                    .map_or(FieldValue::Null, FieldValue::Integer),
            ),
        ]
    }
}

/// `CancelReason` 的落盘标签走 serde 词表（六态 + `Unknown` 兜底，**D-269** 同源纪律）。
fn label_of(reason: jpa_domain::diagnostic::CancelReason) -> String {
    match serde_json::to_value(reason) {
        Ok(serde_json::Value::String(label)) => label,
        _ => "UNKNOWN".to_owned(),
    }
}

/// 整数列（SQLite 无布尔与无符号区分，`u64` 计数走 `i64`）。
fn count(value: u64) -> FieldValue {
    FieldValue::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}
