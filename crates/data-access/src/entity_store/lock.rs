//! 线程锁本体 → 元数据表行的双向映射（WP-P6-004~006 / WP-P6-001，JPA-04-007 §17）。
//!
//! 与 [`super::hprof`] 同一形态：`impl EntityMapping` 住在分文件里，
//! [`super`] 只留 P2/P4 时期已经稳定的十八则，避免一个 1 000 行的映射清单
//! 让后来者找不到「这张表的列到底在哪份代码里定义」。
//!
//! # 为什么只有三则
//!
//! `JPA-04-007 §17` 只开三张领域表，本文件就必须恰好有三条 `EntityMapping`：
//!
//! | 表 | 主键 | 领域对象 |
//! |---|---|---|
//! | `lock_event` | `event_id` | [`LockEvent`] |
//! | `lock_contention` | `contention_id` | [`LockContention`] |
//! | `thread_lifecycle_event` | `observation_id` | [`ThreadLifecycleEvent`] |
//!
//! 于是下面三类对象**刻意不落独立行**，这不是遗漏而是规范裁定：
//!
//! - `Lock`：§17 无 `lock` 表。锁身份随 `lock_event.lock_id` 与竞争行的
//!   `lock_id` 出现，锁自身（`lock_type` / `implementation_name`）随事件与
//!   竞争的 `metadata_json` 携带。为它建表等于替规范加一张 §17 没有的表。
//! - `WaitForGraph` / `DeadlockCandidate`：§17 约束 3 明写「死锁结论不落独立
//!   表，作为 `Finding` 落既有 Finding 表并在 payload 内携带逐跳证据引用」。
//!   本层若另建一张 `wait_for_graph`，就把「单一结论载体」变成了两处真相。
//! - `ThreadPool` / `ThreadPoolSnapshot` / `PoolExhaustionEvidence`：§17 未开表，
//!   池的观测属分析层中间产物，随 `thread_lifecycle_event` 与 Finding payload 落库。
//!
//! # 三条落库纪律（§17 约束 1~2）
//!
//! 1. **可空列不得用 0 或默认值代替 ABSENT**：[`Presence::Absent`] 一律落
//!    `NULL`，`Presence::Measured(0)` 才落 `0`。这两列在 SQL 里同形而语义相反，
//!    一旦把「没采到」写成 0，§7.3 的饱和度指标会当场失真。
//! 2. **`lock_contention.evidence_ref` 非空是落库前置条件**（§17 约束 2）：
//!    [`EntityMapping::status_label`] 同时把「有证据」与「无证据」写成可查询的
//!    两档标签，让不合规的行在不解 `metadata_json` 的前提下就能被清点出来。
//! 3. **`confidence` 落 REAL 而不是 TEXT**：`Confidence` 的 serde 输出是
//!    `{value, level}` 对象，把它整枚塞进文本列会让「按置信度过滤」退化成
//!    字符串比较。列类型在 `migration.rs` 已定为 REAL，此处取 `value()`。

use jpa_domain::lock::{LockContention, LockEvent};
use jpa_domain::thread::ThreadLifecycleEvent;
use jpa_storage::FieldValue;

use super::{json_column, millis, opt_tag, opt_text, tag, text, EntityMapping};

impl EntityMapping for LockEvent {
    const TABLE: &'static str = "lock_event";

    fn entity_id(&self) -> String {
        self.event_id.clone()
    }

    /// 状态列写归一来源：§8.1 的三源 + §11.1 的 VM 自述是排查「哪一路没采到」
    /// 的第一检索轴，不值得为它另开一列（§17 的 `source_id` 指的是数据集）。
    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.source))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("event_id", text(self.event_id.clone())),
            ("lock_id", text(self.lock_id.to_string())),
            ("thread_id", text(self.thread_id.to_string())),
            ("kind", tag(&self.kind)),
            ("attempt_at", millis(self.attempt_at.as_ref())),
            // ABSENT 落 NULL：`Presence::Measured(ts)` 才是「知道获取时刻」。
            ("acquired_at", millis(self.acquired_at.value())),
            (
                "duration_ns",
                self.duration_ns
                    .value()
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(*v as i64)),
            ),
            (
                "source_id",
                opt_text(&self.source_id.as_ref().map(ToString::to_string)),
            ),
            (
                "confidence",
                FieldValue::Real(f64::from(self.confidence.value())),
            ),
        ]
    }
}

impl EntityMapping for LockContention {
    const TABLE: &'static str = "lock_contention";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    /// §17 约束 2 把「evidence 非空」定为落库前置条件。这里不是拒绝写入
    /// （本层无校验职责），而是把它写成一列可查的标签：不合规的行必须能被
    /// 一条 SQL 点出来，而不是等到 P3 查询时才发现。
    fn status_label(&self) -> Option<FieldValue> {
        Some(text(if self.evidence_is_present() {
            "EVIDENCED"
        } else {
            "EVIDENCE_MISSING"
        }))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("contention_id", text(self.id.to_string())),
            ("lock_id", text(self.lock_id.to_string())),
            // owner 可空（§19.6）：NULL 表示「只知道谁在等」，不是「无人持有」。
            (
                "owner_thread_id",
                opt_text(&self.owner_thread_id.as_ref().map(ToString::to_string)),
            ),
            ("waiter_thread_id", text(self.waiter_thread_id.to_string())),
            ("start_time", millis(Some(&self.start_time))),
            ("end_time", millis(self.end_time.as_ref())),
            (
                "wait_duration_ns",
                self.wait_duration_ns
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(v as i64)),
            ),
            ("contention_type", tag(&self.contention_type)),
            // 四口径必须落列：§9.4「快照不外推成持续竞争」的核对就靠这一列筛。
            ("caliber", tag(&self.caliber)),
            ("evidence_ref", json_column(&self.evidence)),
        ]
    }
}

impl EntityMapping for ThreadLifecycleEvent {
    const TABLE: &'static str = "thread_lifecycle_event";

    fn entity_id(&self) -> String {
        self.observation_id.clone()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.quality))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("observation_id", text(self.observation_id.clone())),
            ("thread_id", text(self.thread_id.to_string())),
            ("event_type", tag(&self.event_type)),
            ("occurred_at", millis(Some(&self.occurred_at))),
            // 载体可空（§17）：非虚拟线程没有载体，落 NULL 而不是 0。
            (
                "carrier_thread_id",
                opt_text(&self.carrier_thread_id.as_ref().map(ToString::to_string)),
            ),
            // `state` 为 NULL 表示「本事件不涉及状态迁移」，不是 UNKNOWN。
            ("state", opt_tag(&self.observed_state)),
            (
                "source_id",
                opt_text(&self.source_id.as_ref().map(ToString::to_string)),
            ),
            // §21.2 第 4 条：生命周期不完整必须能在列上筛出来，而不是只写在
            // `metadata_json` 里等人去解析。
            ("completeness", tag(&self.completeness)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::{LockId, ThreadId};
    use jpa_domain::kernel::{ClockDomainId, Confidence, RawUnit, TimeScale, Timestamp};
    use jpa_domain::lock::LockEventKind;
    use jpa_domain::lock::LockEventSource;
    use jpa_domain::lock::LockType;
    use jpa_domain::prelude::{CollectionCompleteness, Presence, QualityState};
    use jpa_domain::thread::{JavaThreadState, ThreadLifecycleEventType};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    #[test]
    fn promoted_columns_match_the_spec_table_names() {
        // 列名必须与 `migration.rs` 的 TableSpec 逐字同名：写错的列名不会静默
        // 通过，SQLite 会以 `no such column` 失败，但那条错误发生在运行时且
        // 不指名是哪一列——所以这里静态钉一遍（与 P5 `hprof.rs` 同一口径）。
        let event = LockEvent::new(
            "lock-event-1",
            LockId::new(),
            ThreadId::new(),
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            Confidence::new(0.8).expect("置信度可构造"),
        );
        assert_eq!(
            event
                .promoted()
                .iter()
                .map(|(column, _)| *column)
                .collect::<Vec<_>>(),
            vec![
                "event_id",
                "lock_id",
                "thread_id",
                "kind",
                "attempt_at",
                "acquired_at",
                "duration_ns",
                "source_id",
                "confidence",
            ],
            "lock_event 的提升列必须与 §17 逐字同名同序"
        );
        assert_eq!(LockEvent::TABLE, "lock_event");

        let contention = LockContention::new(
            jpa_domain::ids::ContentionId::new(),
            LockId::new(),
            ThreadId::new(),
            ts(1),
        );
        assert_eq!(
            contention
                .promoted()
                .iter()
                .map(|(column, _)| *column)
                .collect::<Vec<_>>(),
            vec![
                "contention_id",
                "lock_id",
                "owner_thread_id",
                "waiter_thread_id",
                "start_time",
                "end_time",
                "wait_duration_ns",
                "contention_type",
                "caliber",
                "evidence_ref",
            ],
            "lock_contention 的提升列必须与 §17 逐字同名同序"
        );

        let lifecycle = ThreadLifecycleEvent {
            observation_id: "obs-1".into(),
            thread_id: ThreadId::new(),
            event_type: ThreadLifecycleEventType::StateChanged,
            occurred_at: ts(1),
            carrier_thread_id: None,
            observed_state: Some(JavaThreadState::Blocked),
            source_id: None,
            completeness: CollectionCompleteness::Complete,
            source: "test".into(),
            quality: QualityState::Observed,
            schema_version: jpa_domain::schema_version(),
        };
        assert_eq!(
            lifecycle
                .promoted()
                .iter()
                .map(|(column, _)| *column)
                .collect::<Vec<_>>(),
            vec![
                "observation_id",
                "thread_id",
                "event_type",
                "occurred_at",
                "carrier_thread_id",
                "state",
                "source_id",
                "completeness",
            ],
            "thread_lifecycle_event 的提升列必须与 §17 逐字同名同序"
        );
    }

    #[test]
    fn absent_never_becomes_zero_in_a_column() {
        // §17 约束 1：可空列不得用 0 或默认值代替 ABSENT。
        let mut event = LockEvent::new(
            "lock-event-2",
            LockId::new(),
            ThreadId::new(),
            LockEventKind::ThreadPark,
            LockEventSource::ThreadDumpText,
            Confidence::ZERO,
        );
        let columns = event.promoted();
        let lookup = |name: &str| {
            columns
                .iter()
                .find(|(column, _)| *column == name)
                .map(|(_, value)| value)
                .expect("列必须存在")
        };
        assert_eq!(lookup("attempt_at"), &FieldValue::Null);
        assert_eq!(lookup("acquired_at"), &FieldValue::Null);
        assert_eq!(lookup("duration_ns"), &FieldValue::Null);

        event.acquired_at = Presence::measured(ts(2));
        event.duration_ns = Presence::measured(0);
        let columns = event.promoted();
        let lookup = |name: &str| {
            columns
                .iter()
                .find(|(column, _)| *column == name)
                .map(|(_, value)| value)
                .expect("列必须存在")
        };
        // `Measured(0)` 是合法观测值，必须落 0 而不是 NULL——反过来也一样：
        // 若哪天有人把 ABSENT 兜底成 0，本断言与上一条会同时失效。
        assert_eq!(lookup("duration_ns"), &FieldValue::Integer(0));
        assert_ne!(lookup("acquired_at"), &FieldValue::Null);
    }

    #[test]
    fn contention_without_evidence_is_queryably_labelled() {
        let lock = LockId::new();
        let bare = LockContention::new(
            jpa_domain::ids::ContentionId::new(),
            lock,
            ThreadId::new(),
            ts(1),
        );
        assert_eq!(bare.status_label(), Some(text("EVIDENCE_MISSING")));
        // owner 未知是常态（§19.6），落 NULL 而不是「无人持有」。
        let columns = bare.promoted();
        assert_eq!(
            columns
                .iter()
                .find(|(column, _)| *column == "owner_thread_id")
                .map(|(_, value)| value),
            Some(&FieldValue::Null)
        );

        let mut evidenced = bare.clone();
        evidenced.push_evidence(
            jpa_domain::lock::EvidenceRef::new(
                jpa_domain::kernel::EvidenceId::new(),
                LockEventSource::OwnableSynchronizers,
                "jstack -l #3",
            )
            .expect("非空定位串即可构成证据引用"),
        );
        assert_eq!(evidenced.status_label(), Some(text("EVIDENCED")));
    }

    #[test]
    fn table_names_are_the_three_declared_by_the_spec() {
        // §17 只开三张表。有人加第四张（例如给 `Lock` 建 `lock` 表）就是替规范
        // 加实体，必须先回写 §17 —— 本断言让这件事在编译期之外的最早发生。
        assert_eq!(LockEvent::TABLE, "lock_event");
        assert_eq!(LockContention::TABLE, "lock_contention");
        assert_eq!(ThreadLifecycleEvent::TABLE, "thread_lifecycle_event");
        assert_eq!(LockType::ALL.len(), 9, "锁形态基数变化必须同步 §19.1");
    }
}
