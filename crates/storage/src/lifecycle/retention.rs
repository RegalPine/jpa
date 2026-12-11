//! 保留策略与到期判定（JPA-07-005 §15.1 生命周期阶段 + §15.2 策略表）。
//!
//! ## 为什么到期不是一个数据集状态
//!
//! §15.1 的阶段图里有 `Expired`，但 §13.2 规定的存储状态只有七个
//! （CREATED/INGESTING/READY/PARTIAL/CORRUPTED/ARCHIVED/DELETED）。两者的差别是：
//! 状态是**已经发生的事实**，到期是**相对于某个时刻与某份策略的判断**——同一数据集
//! 在 `retain_all()` 下永不到期、在 `standard()` 下可能早已到期。把它落库就等于把
//! 用户可改的配置固化成数据，策略一改就得回补历史行。
//!
//! 因此 [`LifecycleStage`] 是**读侧派生视图**：`to_dataset_state()` 给出对应的存储
//! 状态，[`LifecycleStage::of_dataset`] 从状态反推阶段；`ANALYZED` 与 `EXPIRED` 不写
//! 库。差异登记在交付物清单（§15.1 六阶段 → §13.2 七状态映射）。
//!
//! ## §15.2「以上仅为产品默认策略设计，不代表平台可以未经用户授权自动删除用户数据」
//!
//! 这句话是本模块的实现约束而不是注释：[`RetentionPolicy::evaluate_dataset`] 只产出
//! 判定结论，**不产生任何删除动作**；删除只发生在
//! [`crate::lifecycle::cleanup`] 里且必须带 `user_confirmed`。

use jpa_kernel::Timestamp;

use crate::dataset::{DatasetRecord, DatasetState, DatasetType};
use crate::traits::RetentionPolicy;

/// 一天的毫秒数（到期判定按天，与 §15.2 表格单位一致）。
pub const DAY_MILLIS: i64 = 86_400_000;

/// §15.1 的六个生命周期阶段（派生视图，见模块头）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleStage {
    /// 已创建
    Created,
    /// 使用中（导入中 / 已就绪 / 部分可用）
    Active,
    /// 已分析（派生阶段：存在完成的分析任务，不落库）
    Analyzed,
    /// 已归档
    Archived,
    /// 已到期（派生阶段：由策略判定，不落库）
    Expired,
    /// 已删除（软删除）
    Deleted,
}

impl LifecycleStage {
    /// 全部取值。
    pub const ALL: [LifecycleStage; 6] = [
        LifecycleStage::Created,
        LifecycleStage::Active,
        LifecycleStage::Analyzed,
        LifecycleStage::Archived,
        LifecycleStage::Expired,
        LifecycleStage::Deleted,
    ];

    /// 阶段标签。
    pub const fn label(self) -> &'static str {
        match self {
            LifecycleStage::Created => "CREATED",
            LifecycleStage::Active => "ACTIVE",
            LifecycleStage::Analyzed => "ANALYZED",
            LifecycleStage::Archived => "ARCHIVED",
            LifecycleStage::Expired => "EXPIRED",
            LifecycleStage::Deleted => "DELETED",
        }
    }

    /// 该阶段在存储侧对应的状态（§13.2）。
    ///
    /// `Analyzed` 与 `Expired` 都发生在「就绪且未删除」的窗口里，因此都落 `Ready`：
    /// 反推阶段需要额外信息（分析任务 / 策略），不是从这里读。
    pub const fn to_dataset_state(self) -> DatasetState {
        match self {
            LifecycleStage::Created => DatasetState::Created,
            LifecycleStage::Active | LifecycleStage::Analyzed | LifecycleStage::Expired => {
                DatasetState::Ready
            }
            LifecycleStage::Archived => DatasetState::Archived,
            LifecycleStage::Deleted => DatasetState::Deleted,
        }
    }

    /// 从存储状态反推阶段。
    ///
    /// `INGESTING` / `PARTIAL` 都属于「正在被使用」，`CORRUPTED` 既不在 §15.1 的
    /// 阶段图上也不是终态（还能重导入），因此归 `Active` 并在清理预览里单独排除。
    pub const fn of_dataset(state: DatasetState) -> Self {
        match state {
            DatasetState::Created => LifecycleStage::Created,
            DatasetState::Ingesting | DatasetState::Ready | DatasetState::Partial => {
                LifecycleStage::Active
            }
            DatasetState::Corrupted => LifecycleStage::Active,
            DatasetState::Archived => LifecycleStage::Archived,
            DatasetState::Deleted => LifecycleStage::Deleted,
        }
    }
}

/// §15.2 表格的一行——与 [`RetentionPolicy`] 的十个字段一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyKey {
    /// 原始 JFR
    RawJfr,
    /// HPROF
    Hprof,
    /// GC 日志
    GcLog,
    /// Thread Dump
    ThreadDump,
    /// Profile
    Profile,
    /// Trace
    Trace,
    /// 临时解析文件（按布尔开关而非天数）
    Temp,
    /// 索引（可重建）
    Index,
    /// 报告
    Report,
    /// 审计记录
    Audit,
}

impl PolicyKey {
    /// §15.2 的十行。
    pub const ALL: [PolicyKey; 10] = [
        PolicyKey::RawJfr,
        PolicyKey::Hprof,
        PolicyKey::GcLog,
        PolicyKey::ThreadDump,
        PolicyKey::Profile,
        PolicyKey::Trace,
        PolicyKey::Temp,
        PolicyKey::Index,
        PolicyKey::Report,
        PolicyKey::Audit,
    ];

    /// 表格里的名称。
    pub const fn label(self) -> &'static str {
        match self {
            PolicyKey::RawJfr => "raw_jfr",
            PolicyKey::Hprof => "hprof",
            PolicyKey::GcLog => "gc_log",
            PolicyKey::ThreadDump => "thread_dump",
            PolicyKey::Profile => "profile",
            PolicyKey::Trace => "trace",
            PolicyKey::Temp => "temp",
            PolicyKey::Index => "index",
            PolicyKey::Report => "report",
            PolicyKey::Audit => "audit",
        }
    }

    /// 数据集类型 → 策略行。
    ///
    /// `METRIC` / `EVENT` / `MIXED` / `UNKNOWN` 在 §15.2 里没有独立行，它们的事实
    /// 来源就是 JFR，因此按原始 JFR 策略；`ANALYSIS` 是派生数据但同样落到最保守的
    /// 一行——宁可多留也不替用户决定丢掉分析输入。
    pub const fn of_dataset_type(kind: DatasetType) -> Self {
        match kind {
            DatasetType::Heap => PolicyKey::Hprof,
            DatasetType::Gc => PolicyKey::GcLog,
            DatasetType::Thread => PolicyKey::ThreadDump,
            DatasetType::Profile => PolicyKey::Profile,
            DatasetType::Trace => PolicyKey::Trace,
            DatasetType::Metric
            | DatasetType::Event
            | DatasetType::Mixed
            | DatasetType::Analysis
            | DatasetType::Unknown => PolicyKey::RawJfr,
        }
    }

    /// 文件名 → 策略行（raw 层的到期判定按实际文件形态而不是数据集类型）。
    ///
    /// 一个 `Profile` 数据集可能同时挂着 `.jfr` 与 `.log`，删哪个留哪个必须能分开判。
    pub fn of_file_name(file_name: &str) -> Self {
        let suffix = file_name.rsplit('.').next().unwrap_or_default();
        match suffix.to_ascii_lowercase().as_str() {
            "hprof" => PolicyKey::Hprof,
            "log" | "gclog" => PolicyKey::GcLog,
            "tdump" | "threaddump" => PolicyKey::ThreadDump,
            "jfr" | "bin" => PolicyKey::Profile,
            "json" | "xml" | "csv" => PolicyKey::Report,
            _ => PolicyKey::RawJfr,
        }
    }

    /// 该行的数据是否可重建（§15.2「索引：可重建，按需保留」）。
    ///
    /// 可重建意味着：到期后可以直接物理清理而不必先进归档，也不参与
    /// 「不得删除唯一原始数据」的保护（§16.4 末句）。
    pub const fn is_rebuildable(self) -> bool {
        matches!(self, PolicyKey::Index | PolicyKey::Temp)
    }

    /// 该行是否受「唯一原始数据」保护（§16.4 / §4.2）。
    pub const fn protects_sole_copy(self) -> bool {
        matches!(
            self,
            PolicyKey::RawJfr | PolicyKey::Hprof | PolicyKey::GcLog | PolicyKey::ThreadDump
        )
    }
}

/// 一次到期判定结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryDecision {
    /// 策略未对该行设上限（`None` = 按工作区策略 / 永久保留）
    NoLimit {
        /// 对应的 §15.2 行
        key: PolicyKey,
    },
    /// 时间轴不可比：创建时间未归一化到 epoch 时**不判到期**
    ///
    /// 用一个只有单调时钟的时间戳算「过了多少天」会得出假结论，而假结论在这里
    /// 会导致误删（JPA-02-011 §5.4 的不可判定语义）。
    Indeterminate {
        /// 对应的 §15.2 行
        key: PolicyKey,
        /// 策略上限
        limit_days: u32,
    },
    /// 已判定
    Judged {
        /// 对应的 §15.2 行
        key: PolicyKey,
        /// 策略上限
        limit_days: u32,
        /// 已存在天数（向下取整）
        age_days: i64,
        /// 是否到期（`age_days > limit_days`，等于上限当天仍算未到期）
        expired: bool,
    },
}

impl ExpiryDecision {
    /// 结论是否为「到期」。`NoLimit` 与 `Indeterminate` 都不是。
    pub const fn is_expired(self) -> bool {
        matches!(self, ExpiryDecision::Judged { expired: true, .. })
    }

    /// 该行的策略上限。
    pub const fn limit_days(self) -> Option<u32> {
        match self {
            ExpiryDecision::NoLimit { .. } => None,
            ExpiryDecision::Indeterminate { limit_days, .. }
            | ExpiryDecision::Judged { limit_days, .. } => Some(limit_days),
        }
    }

    /// 已存在天数（不可判定时为 `None`）。
    pub const fn age_days(self) -> Option<i64> {
        match self {
            ExpiryDecision::Judged { age_days, .. } => Some(age_days),
            _ => None,
        }
    }

    /// 是否给出了可执行结论（用于 doctor 输出区分「没到期」与「判不了」）。
    pub const fn is_determinable(self) -> bool {
        !matches!(self, ExpiryDecision::Indeterminate { .. })
    }
}

/// 把 §15.2 的表格接到 [`RetentionPolicy`] 上。
///
/// 写成同 crate 内的 inherent impl 而不是扩展 trait：调用方拿到 `RetentionPolicy`
/// 就能判定，不需要额外 `use` 一个 trait 才能编译（策略对象要能被上层随意构造）。
impl RetentionPolicy {
    /// 某一行的保留天数（`Temp` 行没有天数概念，恒为 `None`）。
    pub fn limit_for(&self, key: PolicyKey) -> Option<u32> {
        match key {
            PolicyKey::RawJfr => self.raw_jfr_days,
            PolicyKey::Hprof => self.hprof_days,
            PolicyKey::GcLog => self.gc_log_days,
            PolicyKey::ThreadDump => self.thread_dump_days,
            PolicyKey::Profile => self.profile_days,
            PolicyKey::Trace => self.trace_days,
            PolicyKey::Index => self.index_days,
            PolicyKey::Report => self.report_days,
            PolicyKey::Audit => self.audit_days,
            PolicyKey::Temp => None,
        }
    }

    /// 年龄起点：只有双方都是**绝对时间尺度**才可计算。
    ///
    /// `Timestamp::unix_millis()` 对单调时钟也会返回已归一化的纳秒值，但那个值
    /// 不是 epoch 锚点——拿它跟墙钟 `now` 相减会得到一个“看起来合法”的天数并
    /// 触发真删除。保留判定是破坏性操作的唯一输入，因此按 fail-closed 处理：
    /// 尺度为单调 / 相对 / 未知时返回 `None`，由调用方落 `Indeterminate`。
    fn age_millis(created_at: &Timestamp, now: &Timestamp) -> Option<i64> {
        if !created_at.time_scale.is_absolute() || !now.time_scale.is_absolute() {
            return None;
        }
        let (start, end) = (created_at.unix_millis()?, now.unix_millis()?);
        Some(end.saturating_sub(start))
    }

    /// 按行与创建时间判定。
    pub fn decide(
        &self,
        key: PolicyKey,
        created_at: &Timestamp,
        now: &Timestamp,
    ) -> ExpiryDecision {
        let Some(limit_days) = self.limit_for(key) else {
            return ExpiryDecision::NoLimit { key };
        };
        let Some(age) = Self::age_millis(created_at, now) else {
            return ExpiryDecision::Indeterminate { key, limit_days };
        };
        ExpiryDecision::Judged {
            key,
            limit_days,
            age_days: age.div_euclid(DAY_MILLIS),
            // 边界口径：保留 N 天 = 第 N 天内仍保留，超过 N 天才到期
            expired: age > (limit_days as i64).saturating_mul(DAY_MILLIS),
        }
    }

    /// 数据集到期判定（§15.2 按数据类型给保留期）。
    ///
    /// 已软删除的数据集不再判定——它对磁盘的占用由清理流程负责，而不是策略。
    pub fn evaluate_dataset(&self, record: &DatasetRecord, now: &Timestamp) -> ExpiryDecision {
        let key = PolicyKey::of_dataset_type(record.dataset_type);
        if record.state == DatasetState::Deleted {
            return ExpiryDecision::NoLimit { key };
        }
        self.decide(key, &record.created_at, now)
    }

    /// 单个原始文件的到期判定。
    pub fn evaluate_file(
        &self,
        file_name: &str,
        created_at: &Timestamp,
        now: &Timestamp,
    ) -> ExpiryDecision {
        self.decide(PolicyKey::of_file_name(file_name), created_at, now)
    }

    /// 临时解析文件是否在任务完成后立即清理（§15.2 第七行是布尔而不是天数）。
    pub fn purges_temp_on_finish(&self) -> bool {
        self.purge_temp_on_finish
    }

    /// 逐行列出策略（供 `jpa doctor` 与配置页展示，避免上层再抄一份表格）。
    pub fn table(&self) -> Vec<(PolicyKey, Option<u32>)> {
        PolicyKey::ALL
            .iter()
            .copied()
            .map(|key| (key, self.limit_for(key)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::DatasetType;
    use crate::traits::RetentionPolicy;
    use jpa_kernel::{ClockDomainId, DatasetId, RawUnit, TimeScale, WorkspaceId};

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_raw(
            millis,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn record(kind: DatasetType, age_days: i64) -> DatasetRecord {
        let mut record =
            DatasetRecord::created(DatasetId::new(), WorkspaceId::new(), kind, 1, ts(0));
        record.updated_at = ts(age_days * DAY_MILLIS);
        record
    }

    #[test]
    fn stage_table_maps_to_six_spec_stages() {
        assert_eq!(LifecycleStage::ALL.len(), 6, "§15.1 六个阶段");
        for stage in LifecycleStage::ALL {
            let back = LifecycleStage::of_dataset(stage.to_dataset_state());
            match stage {
                // ANALYZED / EXPIRED 是派生阶段，往返必然收敛到 ACTIVE
                LifecycleStage::Analyzed | LifecycleStage::Expired => {
                    assert_eq!(back, LifecycleStage::Active, "{stage:?}");
                }
                other => assert_eq!(back, other, "{stage:?} 往返必须稳定"),
            }
        }
        assert_eq!(
            LifecycleStage::of_dataset(DatasetState::Ingesting),
            LifecycleStage::Active
        );
        assert_eq!(
            LifecycleStage::of_dataset(DatasetState::Corrupted),
            LifecycleStage::Active,
            "损坏不是终态：还能重新导入，因此不单独占一个阶段"
        );
    }

    #[test]
    fn policy_table_covers_every_spec_row() {
        assert_eq!(PolicyKey::ALL.len(), 10, "§15.2 十行");
        let standard = RetentionPolicy::standard();
        // 除报告与审计（默认不自动缩短）外，其余行都应给出天数
        assert_eq!(standard.limit_for(PolicyKey::RawJfr), Some(30));
        assert_eq!(standard.limit_for(PolicyKey::Hprof), Some(7));
        assert_eq!(standard.limit_for(PolicyKey::GcLog), Some(90));
        assert_eq!(standard.limit_for(PolicyKey::ThreadDump), Some(30));
        assert_eq!(standard.limit_for(PolicyKey::Profile), Some(30));
        assert_eq!(standard.limit_for(PolicyKey::Trace), Some(7));
        assert_eq!(standard.limit_for(PolicyKey::Index), Some(7));
        assert_eq!(standard.limit_for(PolicyKey::Report), None, "报告默认保留");
        assert_eq!(standard.limit_for(PolicyKey::Audit), None, "审计按审计策略");
        assert_eq!(
            standard.limit_for(PolicyKey::Temp),
            None,
            "临时文件按布尔开关"
        );
        assert!(standard.purges_temp_on_finish());
        assert_eq!(standard.table().len(), 10);
    }

    #[test]
    fn dataset_type_maps_to_policy_row() {
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Heap),
            PolicyKey::Hprof
        );
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Gc),
            PolicyKey::GcLog
        );
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Thread),
            PolicyKey::ThreadDump
        );
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Trace),
            PolicyKey::Trace
        );
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Profile),
            PolicyKey::Profile
        );
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Event),
            PolicyKey::RawJfr
        );
        assert_eq!(
            PolicyKey::of_dataset_type(DatasetType::Analysis),
            PolicyKey::RawJfr,
            "派生分析结果按最保守行保留，不替用户决定丢弃"
        );
        for kind in DatasetType::ALL {
            // 每个数据集类型都必须落到表格里的某一行，且该行可取上限
            let key = PolicyKey::of_dataset_type(kind);
            assert!(PolicyKey::ALL.contains(&key), "{kind:?} → {key:?}");
        }
    }

    #[test]
    fn file_name_maps_to_policy_row() {
        assert_eq!(PolicyKey::of_file_name("app.jfr"), PolicyKey::Profile);
        assert_eq!(PolicyKey::of_file_name("heap.hprof"), PolicyKey::Hprof);
        assert_eq!(PolicyKey::of_file_name("gc.log"), PolicyKey::GcLog);
        assert_eq!(PolicyKey::of_file_name("thread.jfr"), PolicyKey::Profile);
        assert_eq!(PolicyKey::of_file_name("NO_SUFFIX"), PolicyKey::RawJfr);
        assert_eq!(PolicyKey::of_file_name("report.JSON"), PolicyKey::Report);
    }

    #[test]
    fn expiry_boundary_keeps_the_last_full_day() {
        let policy = RetentionPolicy::standard();
        // HPROF 7 天：第 7 天当天仍保留，第 8 天到期
        let on_limit = policy.evaluate_dataset(&record(DatasetType::Heap, 7), &ts(7 * DAY_MILLIS));
        assert!(!on_limit.is_expired(), "等于上限不得判为到期：{on_limit:?}");
        assert_eq!(on_limit.age_days(), Some(7));
        let past = policy.evaluate_dataset(&record(DatasetType::Heap, 8), &ts(8 * DAY_MILLIS));
        assert!(past.is_expired(), "超过上限必须到期：{past:?}");
        assert_eq!(past.limit_days(), Some(7));
    }

    #[test]
    fn retain_all_never_expires_and_deleted_datasets_are_skipped() {
        let keep = RetentionPolicy::retain_all();
        assert!(!keep.has_expiry(), "retain_all 不得有任何按天数的限制");
        let decision = keep.evaluate_dataset(
            &record(DatasetType::Trace, 10_000),
            &ts(10_000 * DAY_MILLIS),
        );
        assert!(
            matches!(decision, ExpiryDecision::NoLimit { .. }),
            "retain_all 不得判出到期：{decision:?}"
        );
        assert!(!decision.is_expired());

        // 已软删除的行不再参与策略判定（磁盘回收由清理流程处理）
        let mut gone = record(DatasetType::Heap, 100);
        gone.state = DatasetState::Deleted;
        assert!(matches!(
            RetentionPolicy::standard().evaluate_dataset(&gone, &ts(100 * DAY_MILLIS)),
            ExpiryDecision::NoLimit { .. }
        ));
    }

    #[test]
    fn unnormalizable_clock_is_indeterminate_not_expired() {
        let policy = RetentionPolicy::standard();
        let monotonic = Timestamp::from_monotonic_nanos(1_000, ClockDomainId::host_wall_clock());
        let mut aged = record(DatasetType::Heap, 400);
        aged.created_at = monotonic;
        let decision = policy.evaluate_dataset(&aged, &ts(400 * DAY_MILLIS));
        assert!(
            matches!(decision, ExpiryDecision::Indeterminate { .. }),
            "只有单调时钟锚点时不得判到期，否则会误删：{decision:?}"
        );
        assert!(!decision.is_expired());
        assert!(!decision.is_determinable());
    }

    #[test]
    fn rebuildable_and_sole_copy_rows_are_distinguished() {
        assert!(PolicyKey::Index.is_rebuildable());
        assert!(PolicyKey::Temp.is_rebuildable());
        assert!(!PolicyKey::Hprof.is_rebuildable());
        assert!(PolicyKey::Hprof.protects_sole_copy());
        assert!(PolicyKey::GcLog.protects_sole_copy());
        assert!(
            !PolicyKey::Trace.protects_sole_copy(),
            "Trace 数据集是采集后的派生数据，原始文件行才有唯一副本保护"
        );
        assert!(!PolicyKey::Index.protects_sole_copy());
    }
}
