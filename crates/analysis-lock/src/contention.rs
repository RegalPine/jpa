//! 等待时间、持有时间与竞争热点（**WP-P6-005**，JPA-04-007 §9、JPA-02-006 §13）。
//!
//! 本模块把归一后的 [`LockEvent`] 配成 [`LockContention`] 记录，并按
//! [`JPA-04-007 §9.1`] 的**四口径**分别汇总。它最核心的一件事不是算出多少个数，
//! 而是拒绝把不该合的数字合起来。
//!
//! # §9.1 四口径：并存，不平均
//!
//! | 口径 | 来源 | 语义 | 本层落点 |
//! |---|---|---|---|
//! | `ACTUAL` | JFR 事件自报 duration | **下界**（低于阈值的事件不发） | [`WaitTimeCaliber::is_a_lower_bound`] |
//! | `SAMPLED_ESTIMATE` | 采样 profiler 的 wall-clock 命中 | 估算，**必须带采样间隔** | [`ContentionInput::sampling_interval`] 缺 ⇒ 不产出该口径 |
//! | `SNAPSHOT_INTERVAL_INFERRED` | 两次 Thread Dump 同一等待关系仍成立 | **下界**，分辨率 = 快照间隔 | [`RepeatObservation`] |
//! | `JVM_REPORTED` | JVM 自述（死锁段、`ThreadMXBean`） | 依实现与版本，方向未知 | [`WaitTimeCaliber::semantics_depend_on_the_implementation`] |
//!
//! 四者**不得汇总为同一个数字**（§9.1 末段）：[`ContentionReport::totals_by_caliber`]
//! 是分口径输出，[`ContentionReport::publishable_total`] 只在恰好命中单一口径时给数，
//! [`cross_caliber_total_may_be_published`] 恒 `false`。
//!
//! # 单次快照一条记录都不可进统计
//!
//! [`caliber_of`] 在等待关系未被两次快照同时看到时返回
//! [`WaitTimeCaliber::Unknown`]，而 [`LockContention::is_aggregatable`] 排除 Unknown。
//! 于是「单次 dump 的竞争热点排行」在类型层面就是空集——这正好是 §9.4 与
//! `JPA-02-006 §21.4` 第 5 条要的结论：**单次线程快照不能证明持续锁竞争**。
//!
//! # 持有时间给不出精确值
//!
//! §8.1 的六行归一语义里**没有**「释放」事件（JFR 有 `jdk.JavaMonitorEnter` 而没有
//! monitor exit）。因此 [`hold_time_is_exactly_measurable`] 恒 `false`，持有区间只能
//! 被**括住**（[`hold_bounds`] 给下界、上界视是否再次观测而定），不得写成「持有了
//! 3.2 s」。

use std::collections::BTreeMap;

use jpa_domain::ids::{ContentionId, LockId, ThreadId};
use jpa_domain::lock::{
    ContentionType, EvidenceRef, LockContention, LockEvent, LockEventKind, LockEventSource,
    WaitTimeCaliber,
};
use jpa_kernel::{Duration, EvidenceId, Timestamp};

/// 来源 → 时长口径（§9.1 四行的代码表达）。
///
/// `relation_is_repeated` 表示「同一 `(锁, 等待者)` 在两份快照里都看到了等待」——
/// 这是 [`WaitTimeCaliber::SnapshotIntervalInferred`] 的定义本身。拿不到这个条件时
/// 返回 [`WaitTimeCaliber::Unknown`]：把单次观测标成「两次之间仍成立」是在声称一个
/// 并不存在的观测。
#[must_use]
pub const fn caliber_of(source: LockEventSource, relation_is_repeated: bool) -> WaitTimeCaliber {
    match source {
        LockEventSource::Jfr => WaitTimeCaliber::Actual,
        LockEventSource::VmSelfReport => WaitTimeCaliber::VmReported,
        LockEventSource::ThreadDumpText | LockEventSource::OwnableSynchronizers => {
            if relation_is_repeated {
                WaitTimeCaliber::SnapshotIntervalInferred
            } else {
                WaitTimeCaliber::Unknown
            }
        }
        // 未记录来源的事件本身就不合格，不得给它编一个口径。
        LockEventSource::Unknown => WaitTimeCaliber::Unknown,
    }
}

/// 跨口径的总等待时间能否对外发布（§9.1 末段：**不能**）。
#[must_use]
pub const fn cross_caliber_total_may_be_published() -> bool {
    false
}

/// 持有时间能否被精确测得（恒 `false`，理由见模块头的 §8.1 事件清单核对）。
#[must_use]
pub const fn hold_time_is_exactly_measurable() -> bool {
    false
}

/// 竞争的锁类型维度（§13.5 六类，按事件语义推导）。
#[must_use]
pub const fn contention_type_of(kind: LockEventKind) -> ContentionType {
    match kind {
        LockEventKind::MonitorEnterAttempt | LockEventKind::MonitorAwait => {
            ContentionType::MonitorEnterContention
        }
        LockEventKind::MonitorWait | LockEventKind::AqsConditionWait => {
            ContentionType::ConditionWait
        }
        LockEventKind::ThreadPark => ContentionType::AqsQueueWait,
        LockEventKind::OwnableSynchronizerHold => ContentionType::ExplicitLockContention,
        // 未识别的行不得被就近塞进某一类（§8.4）。
        LockEventKind::MonitorHold | LockEventKind::Unknown => ContentionType::UnknownContention,
    }
}

/// 两次快照之间仍然成立的等待关系（§9.1 第三行的入口条件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatObservation {
    /// 被等的锁
    pub lock_id: LockId,
    /// 等待者
    pub waiter: ThreadId,
    /// 两次快照的间隔（即下界分辨率）
    pub interval: Duration,
}

/// 一次配对的输入。
#[derive(Debug)]
pub struct ContentionInput<'a> {
    /// 归一后的事件（来自 `normalize` 或 JFR 已落库集合）
    pub events: &'a [LockEvent],
    /// 本份快照的观测时刻（事件没带 `attempt_at` 时的等待起点）
    pub observed_at: &'a Timestamp,
    /// 跨快照重复的等待关系；空集合即「只有单次快照」
    pub repeats: &'a [RepeatObservation],
    /// 采样间隔；`SAMPLED_ESTIMATE` 口径必须带它（§9.1 第 2 行）
    pub sampling_interval: Option<Duration>,
}

/// 一把锁上的热点画像。
///
/// **排行按观测到的竞争条数而不是时长的平均**：四口径的数性质不同（精确值、
/// 下界、估算、依实现），对它们取平均等于造一个没有口径的数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHotspot {
    /// 被竞争的锁
    pub lock_id: LockId,
    /// 竞争记录条数
    pub contention_count: usize,
    /// 不同等待者数量
    pub distinct_waiters: usize,
    /// 是否至少有一条记录的持有者是已知的
    pub owner_is_known: bool,
    /// 参与本锁的口径集合（多个即说明本锁的时长不可合并）
    pub calibers: Vec<WaitTimeCaliber>,
    /// 可发布的下界（纳秒）；跨口径时为 `None`
    pub lower_bound_ns: Option<u64>,
    /// 等待形态分布（`contention_type` 计数，按条数降序、同数按枚举定序）。
    ///
    /// 本榜的排序键是「观测到的竞争条数」，而条数不区分两种完全不同的事：
    /// **监视器获取阻塞**（`waiting to lock`，这是争用）与**条件等待**
    /// （`Object.wait()` / `Condition.await()`，线程在等被唤醒，不是被锁挡住）。
    /// 单次快照下热点榜几乎只会命中后者，不给这一列就是把「一堆线程在等」
    /// 读成「锁竞争激烈」（JPA-04-007 §12.6 / §13.5）。
    pub contention_types: Vec<(ContentionType, usize)>,
}

impl LockHotspot {
    /// 本锁的时长能否合成一个数：只有全部记录同口径且该口径不是 Unknown 才行。
    #[must_use]
    pub fn has_a_single_caliber(&self) -> bool {
        self.calibers.len() == 1 && self.calibers[0] != WaitTimeCaliber::Unknown
    }

    /// 本锁上是否**至少观测到一条**获取阻塞形态（`blocks_on_acquire()` 为真的那两档）。
    ///
    /// 为假时，`contention_count` 全部来自「等被唤醒 / 等许可 / 队列性质不明」的等待，
    /// 它只说明有多少线程挂在这把锁相关的条件上，不说明锁把谁挡住了。
    /// 不做反断（为真也不等于争用严重），因为同锁上的条件等待与获取阻塞可以共存。
    #[must_use]
    pub fn acquisition_blocking_is_observed(&self) -> bool {
        self.contention_types
            .iter()
            .any(|(kind, count)| *count > 0 && kind.blocks_on_acquire())
    }
}

/// 一个口径下的汇总。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaliberTotal {
    /// 口径
    pub caliber: WaitTimeCaliber,
    /// 该口径下的记录条数
    pub records: usize,
    /// 该口径内的时长合计（纳秒）；无任何可得时长时为 `None`
    pub sum_ns: Option<u64>,
    /// 该口径是否整体只能读成下界
    pub all_are_lower_bounds: bool,
}

impl CaliberTotal {
    /// 报告用语：下界型口径必须带「至少」。
    #[must_use]
    pub fn wording(&self) -> String {
        match (self.sum_ns, self.all_are_lower_bounds) {
            (Some(total), true) => format!("至少 {} ms（下界型口径）", total / 1_000_000),
            (Some(total), false) => format!("{} ms", total / 1_000_000),
            (None, _) => "该口径无可得时长".to_string(),
        }
    }
}

/// 一次竞争的持有区间（**只能括住，不能测得**）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldBound {
    /// 锁
    pub lock_id: LockId,
    /// 持有者
    pub thread: ThreadId,
    /// 已确认的下界
    pub lower: Option<Duration>,
    /// 上界；三源没有释放事件，因此恒 `None`
    pub upper: Option<Duration>,
    /// 是否只被一份快照看到（此时连下界都给不出）
    pub single_observation: bool,
}

impl HoldBound {
    /// 是否为精确时长（恒 `false`，与 [`hold_time_is_exactly_measurable`] 同判）。
    #[must_use]
    pub fn is_exact(&self) -> bool {
        false
    }

    /// 报告用语。
    #[must_use]
    pub fn wording(&self) -> String {
        if self.single_observation {
            return "持有时长不可测得：只在一份快照里看到".to_string();
        }
        match self.lower {
            Some(lower) => format!("至少持有 {} ms", lower.as_millis()),
            None => "持有时长不可测得：两次观测时刻不可比".to_string(),
        }
    }
}

/// 一次被观测到的持有事实（两次快照对同一 `(锁, 线程)` 的观测）。
#[derive(Debug, Clone)]
pub struct HoldObservation<'a> {
    /// 锁
    pub lock_id: LockId,
    /// 持有者
    pub thread: ThreadId,
    /// 首次看到持有的时刻
    pub first_seen: &'a Timestamp,
    /// 再次看到持有的时刻；`None` 表示只有单次观测
    pub last_seen: Option<&'a Timestamp>,
}

/// 由持有观测序列算出括住区间。
///
/// 同一 `(锁, 线程)` 的多条观测合并成一条；顺序无关，取两端时刻。
#[must_use]
pub fn hold_bounds(observations: &[HoldObservation<'_>]) -> Vec<HoldBound> {
    let mut grouped: BTreeMap<(String, String), Vec<&HoldObservation<'_>>> = BTreeMap::new();
    for item in observations {
        grouped
            .entry((item.lock_id.to_string(), item.thread.to_string()))
            .or_default()
            .push(item);
    }
    let mut out = Vec::new();
    for (_, items) in grouped {
        let Some(first_item) = items.first() else {
            continue;
        };
        let stamps: Vec<&Timestamp> = items
            .iter()
            .flat_map(|item| {
                let mut both = vec![item.first_seen];
                both.extend(item.last_seen);
                both
            })
            .collect();
        let lower = bracket_span(&stamps);
        let distinct_observations = stamps.len();
        out.push(HoldBound {
            lock_id: first_item.lock_id,
            thread: first_item.thread,
            // 三源没有释放事件 ⇒ 上界永远是 None；这里保留字段是为了让「有上界」
            // 这件事在类型上可见为「未发生」，而不是「没建模」。
            upper: None,
            lower,
            single_observation: distinct_observations < 2,
        });
    }
    out
}

/// 两端时刻之差；任一端不可归一或只有一个点时返回 `None`（不补 0）。
fn bracket_span(stamps: &[&Timestamp]) -> Option<Duration> {
    let mut values: Vec<i64> = stamps
        .iter()
        .filter_map(|stamp| stamp.normalized_nanos())
        .collect();
    if values.len() < 2 {
        return None;
    }
    values.sort_unstable();
    let delta = values.last()?.checked_sub(*values.first()?)?;
    if delta <= 0 {
        return None;
    }
    Some(Duration::from_nanos(delta))
}

/// 竞争记录集合。
#[derive(Debug, Clone)]
pub struct ContentionReport {
    /// 可落库的竞争记录（每条都带非空证据）
    pub records: Vec<LockContention>,
    /// 因拿不到定位信息而无法建证据、被拒的记录数
    pub rejected_without_evidence: usize,
    /// 口径未记录因而不可进统计的记录数
    pub uncalibrated: usize,
    /// 仍未闭合的等待数
    pub open_waits: usize,
    /// 只有单次快照、没有任何时长可给时为 `true`
    pub snapshot_only: bool,
}

impl ContentionReport {
    /// 可进入热点统计的记录。
    #[must_use]
    pub fn aggregatable(&self) -> Vec<&LockContention> {
        self.records
            .iter()
            .filter(|item| item.is_aggregatable())
            .collect()
    }

    /// 分口径汇总（§9.1 末段的直接实现：分组而不是求和）。
    #[must_use]
    pub fn totals_by_caliber(&self) -> Vec<CaliberTotal> {
        let mut grouped: BTreeMap<WaitTimeCaliber, Vec<&LockContention>> = BTreeMap::new();
        for item in self.records.iter().filter(|item| item.is_aggregatable()) {
            grouped.entry(item.caliber).or_default().push(item);
        }
        grouped
            .into_iter()
            .map(|(caliber, items)| {
                let mut sum: Option<u64> = None;
                for item in &items {
                    let Some(value) = item.wait_duration_ns else {
                        continue;
                    };
                    sum = Some(sum.unwrap_or(0).saturating_add(value));
                }
                CaliberTotal {
                    caliber,
                    records: items.len(),
                    sum_ns: sum,
                    all_are_lower_bounds: items.iter().all(|item| item.caliber.is_a_lower_bound()),
                }
            })
            .collect()
    }

    /// 可对外发布的总时长：仅当恰好命中单一口径。
    #[must_use]
    pub fn publishable_total(&self) -> Option<CaliberTotal> {
        let mut totals = self.totals_by_caliber();
        if totals.len() == 1 {
            totals.pop()
        } else {
            None
        }
    }

    /// 热点排行：按竞争条数降序，同数时按锁标识定序（跨运行可重复）。
    #[must_use]
    pub fn hotspots(&self, top: usize) -> Vec<LockHotspot> {
        let mut grouped: BTreeMap<String, Vec<&LockContention>> = BTreeMap::new();
        for item in &self.records {
            grouped
                .entry(item.lock_id.to_string())
                .or_default()
                .push(item);
        }
        let mut spots: Vec<LockHotspot> = grouped
            .into_values()
            .filter_map(|items| {
                let first = items.first()?;
                let mut calibers: Vec<WaitTimeCaliber> =
                    items.iter().map(|item| item.caliber).collect();
                calibers.sort();
                calibers.dedup();
                let mut waiters: Vec<String> = items
                    .iter()
                    .map(|item| item.waiter_thread_id.to_string())
                    .collect();
                waiters.sort();
                waiters.dedup();
                let single = calibers.len() == 1 && calibers[0] != WaitTimeCaliber::Unknown;
                let lower_bound_ns = single.then(|| {
                    items
                        .iter()
                        .filter_map(|item| item.wait_duration_ns)
                        .fold(0u64, u64::saturating_add)
                });
                // 形态分布：`BTreeMap` 先把同型折成一档，再按「条数降序 + 枚举升序」
                // 定序，因此同一份输入永远得到同一个串（排行可复现）。
                let mut forms: BTreeMap<ContentionType, usize> = BTreeMap::new();
                for item in &items {
                    *forms.entry(item.contention_type).or_default() += 1;
                }
                let mut contention_types: Vec<(ContentionType, usize)> =
                    forms.into_iter().collect();
                contention_types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                Some(LockHotspot {
                    lock_id: first.lock_id,
                    contention_count: items.len(),
                    distinct_waiters: waiters.len(),
                    owner_is_known: items.iter().any(|item| item.owner_thread_id.is_some()),
                    calibers,
                    lower_bound_ns,
                    contention_types,
                })
            })
            .collect();
        spots.sort_by(|a, b| {
            b.contention_count
                .cmp(&a.contention_count)
                .then_with(|| a.lock_id.to_string().cmp(&b.lock_id.to_string()))
        });
        spots.into_iter().take(top).collect()
    }

    /// 某把锁能否被说成「持续竞争」（§9.4：**不能**只凭快照）。
    #[must_use]
    pub fn sustained_contention_is_assertable(&self, lock_id: LockId) -> bool {
        self.records
            .iter()
            .filter(|item| item.lock_id == lock_id)
            .any(LockContention::supports_sustained_contention_claim)
    }

    /// 竞争记录是否一条都进不了统计（单次快照的典型结果）。
    #[must_use]
    pub fn nothing_is_aggregatable(&self) -> bool {
        self.records.iter().all(|item| !item.is_aggregatable())
    }
}

/// 把等待侧事件配成竞争记录。
///
/// 等待侧与持有侧的划分沿用 domain 的 [`LockEventKind::is_wait`] /
/// [`LockEventKind::is_hold`]，本层不另立一套判定。持有者只取**同一把锁上**的
/// 持有事件；找不到就把 `owner_thread_id` 留 `None`（§19.7 第 5 条：Lock Owner
/// 允许未知），不从「最近持有过」去猜。
#[must_use]
pub fn correlate(input: &ContentionInput<'_>) -> ContentionReport {
    let mut holders: BTreeMap<String, Vec<ThreadId>> = BTreeMap::new();
    for event in input.events {
        if event.kind.is_hold() {
            holders
                .entry(event.lock_id.to_string())
                .or_default()
                .push(event.thread_id);
        }
    }

    let mut records: Vec<LockContention> = Vec::new();
    let mut rejected_without_evidence = 0usize;
    let mut uncalibrated = 0usize;
    let mut open_waits = 0usize;
    let snapshot_only = input.repeats.is_empty();

    for event in input.events.iter().filter(|item| item.kind.is_wait()) {
        let repeat = input
            .repeats
            .iter()
            .find(|item| item.lock_id == event.lock_id && item.waiter == event.thread_id);
        let caliber = caliber_of(event.source, repeat.is_some());
        let mut contention = LockContention::new(
            ContentionId::new(),
            event.lock_id,
            event.thread_id,
            event
                .attempt_at
                .clone()
                .unwrap_or_else(|| input.observed_at.clone()),
        );
        contention.caliber = caliber;
        contention.contention_type = contention_type_of(event.kind);
        contention.owner_thread_id = holders
            .get(&event.lock_id.to_string())
            .and_then(|owners| owners.iter().find(|owner| **owner != event.thread_id))
            .copied();

        if let Some(holder) = &event.acquired_at.value() {
            contention.end_time = Some((*holder).clone());
        } else {
            open_waits += 1;
        }
        contention.wait_duration_ns = match caliber {
            // JFR 自报值是下界：保留数值但口径标成下界型，不得参与精确统计措辞。
            WaitTimeCaliber::Actual => event.duration_ns.value().copied(),
            // 下界就是两次快照的间隔本身，分辨率也由它决定（§9.1 第三行）。
            WaitTimeCaliber::SnapshotIntervalInferred => {
                repeat.and_then(|item| u64::try_from(item.interval.as_nanos()).ok())
            }
            WaitTimeCaliber::SampledEstimate => input
                .sampling_interval
                .and_then(|interval| u64::try_from(interval.as_nanos()).ok()),
            WaitTimeCaliber::VmReported => event.duration_ns.value().copied(),
            WaitTimeCaliber::Unknown => {
                uncalibrated += 1;
                None
            }
        };

        let locator = event
            .locator
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| event.event_id.clone());
        match EvidenceRef::new(EvidenceId::new(), event.source, locator) {
            Some(reference) => {
                contention.push_evidence(reference);
                records.push(contention);
            }
            None => {
                // 没有定位信息 ⇒ 建不出可回溯证据 ⇒ §17 约束 2 不满足，不落库。
                rejected_without_evidence += 1;
            }
        }
    }

    ContentionReport {
        records,
        rejected_without_evidence,
        uncalibrated,
        open_waits,
        snapshot_only,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::LockId;
    use jpa_kernel::{Confidence, Uuid};

    fn repeat(lock: LockId, waiter: u64, interval: Duration) -> RepeatObservation {
        RepeatObservation {
            lock_id: lock,
            waiter: thread_id(waiter),
            interval,
        }
    }

    /// kernel 的 `Duration::from_secs` 返回 `Result`，测试里直接走纳秒构造。
    fn secs(value: i64) -> Duration {
        Duration::from_nanos(value * 1_000_000_000)
    }

    fn repeats_for(lock: LockId, waiter: u64) -> Vec<RepeatObservation> {
        vec![repeat(lock, waiter, secs(1))]
    }

    fn thread_id(seed: u64) -> ThreadId {
        ThreadId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x636e_746e))
    }

    fn lock_id(seed: u64) -> LockId {
        LockId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x006c))
    }

    fn event(seed: u64, kind: LockEventKind, source: LockEventSource, locator: &str) -> LockEvent {
        let mut item = LockEvent::new(
            format!("evt-{seed}"),
            lock_id(1),
            thread_id(seed),
            kind,
            source,
            Confidence::CERTAIN,
        );
        item.locator = Some(locator.to_string());
        item
    }

    fn millis(value: i64) -> Timestamp {
        Timestamp::from_unix_millis(value)
    }

    #[test]
    fn a_single_snapshot_yields_no_aggregatable_record() {
        let wait = event(
            1,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "threaddump:waiting to lock:line:12",
        );
        let report = correlate(&ContentionInput {
            events: &[wait],
            observed_at: &millis(1_000),
            repeats: &[],
            sampling_interval: None,
        });
        assert!(report.snapshot_only);
        assert_eq!(report.records.len(), 1, "记录仍然产出，等待关系确实被看到");
        assert_eq!(report.records[0].caliber, WaitTimeCaliber::Unknown);
        assert_eq!(report.uncalibrated, 1);
        assert!(
            report.nothing_is_aggregatable(),
            "单次快照的竞争热点排行必须是空集"
        );
        assert_eq!(
            report.hotspots(10)[0].calibers,
            vec![WaitTimeCaliber::Unknown]
        );
        assert!(!report.sustained_contention_is_assertable(lock_id(1)));
    }

    #[test]
    fn two_snapshots_turn_a_wait_into_a_lower_bound() {
        let wait = event(
            2,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "threaddump:waiting to lock:line:12",
        );
        let repeats = [repeat(lock_id(1), 2, secs(2))];
        let report = correlate(&ContentionInput {
            events: &[wait],
            observed_at: &millis(1_000),
            repeats: &repeats,
            sampling_interval: None,
        });
        let record = &report.records[0];
        assert_eq!(record.caliber, WaitTimeCaliber::SnapshotIntervalInferred);
        assert!(record.caliber.is_a_lower_bound());
        assert_eq!(record.wait_duration_ns, Some(2_000_000_000));
        assert!(record.is_aggregatable());
        assert_eq!(report.open_waits, 1, "没有获取时刻 ⇒ 等待仍开放");
        assert!(record.is_open());
        assert!(
            !report.sustained_contention_is_assertable(lock_id(1)),
            "§9.4：快照型来源不得外推成持续竞争"
        );
    }

    #[test]
    fn a_jfr_duration_is_a_lower_bound_not_an_exact_wait() {
        let mut wait = event(
            3,
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            "jfr:event:2048",
        );
        wait.duration_ns = jpa_domain::quality::Presence::measured(1_500_000_000);
        wait.acquired_at = jpa_domain::quality::Presence::measured(millis(3_000));
        let report = correlate(&ContentionInput {
            events: &[wait],
            observed_at: &millis(3_000),
            repeats: &[],
            sampling_interval: None,
        });
        let record = &report.records[0];
        assert_eq!(record.caliber, WaitTimeCaliber::Actual);
        assert!(
            record.caliber.is_a_lower_bound(),
            "§9.1：JFR 自报 duration 受阈值影响，是下界"
        );
        assert_eq!(record.wait_duration_ns, Some(1_500_000_000));
        assert!(!record.is_open());
        assert!(report.sustained_contention_is_assertable(lock_id(1)));
        assert_eq!(
            record.contention_type,
            ContentionType::MonitorEnterContention
        );
    }

    #[test]
    fn the_four_calibers_never_sum_into_one_number() {
        assert!(!cross_caliber_total_may_be_published());
        let mut jfr = event(
            4,
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            "jfr:event:1",
        );
        jfr.duration_ns = jpa_domain::quality::Presence::measured(1_000_000_000);
        let mut vm = event(
            5,
            LockEventKind::MonitorAwait,
            LockEventSource::VmSelfReport,
            "threaddump:deadlock-section:line:88",
        );
        vm.duration_ns = jpa_domain::quality::Presence::measured(4_000_000_000);
        let dump = event(
            6,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "threaddump:waiting to lock:line:12",
        );
        let repeats = [repeat(lock_id(1), 6, secs(1))];
        let report = correlate(&ContentionInput {
            events: &[jfr, vm, dump],
            observed_at: &millis(1_000),
            repeats: &repeats,
            sampling_interval: None,
        });
        let totals = report.totals_by_caliber();
        assert_eq!(totals.len(), 3, "三个口径必须并存而不是合成一个总数");
        assert!(report.publishable_total().is_none(), "多口径时不得给出总数");
        for total in &totals {
            assert_eq!(total.records, 1);
            if total.caliber == WaitTimeCaliber::Actual {
                assert!(total.all_are_lower_bounds);
                assert!(total.wording().starts_with("至少"));
            }
            if total.caliber == WaitTimeCaliber::VmReported {
                assert!(
                    !total.all_are_lower_bounds,
                    "§9.1：JVM_REPORTED 只说「依实现与版本」，不得替它主张方向"
                );
                assert!(total.caliber.semantics_depend_on_the_implementation());
            }
        }
    }

    #[test]
    fn a_single_caliber_does_publish_a_total() {
        let mut first = event(
            7,
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            "jfr:event:1",
        );
        first.duration_ns = jpa_domain::quality::Presence::measured(1_000_000_000);
        let mut second = event(
            8,
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            "jfr:event:2",
        );
        second.duration_ns = jpa_domain::quality::Presence::measured(2_000_000_000);
        let report = correlate(&ContentionInput {
            events: &[first, second],
            observed_at: &millis(1_000),
            repeats: &[],
            sampling_interval: None,
        });
        let total = report.publishable_total().expect("同一口径可以给合计");
        assert_eq!(total.caliber, WaitTimeCaliber::Actual);
        assert_eq!(total.sum_ns, Some(3_000_000_000));
        assert_eq!(total.records, 2);
    }

    #[test]
    fn an_unknown_owner_stays_unknown() {
        let wait = event(
            9,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "threaddump:waiting to lock:line:12",
        );
        let report = correlate(&ContentionInput {
            events: &[wait],
            observed_at: &millis(1_000),
            repeats: &repeats_for(lock_id(1), 9),
            sampling_interval: None,
        });
        assert_eq!(
            report.records[0].owner_thread_id, None,
            "§19.7 第 5 条：拿不到就留未知，不得猜一个线程"
        );
    }

    #[test]
    fn a_holder_on_the_same_lock_is_used_and_self_lock_is_skipped() {
        let holder = event(
            10,
            LockEventKind::MonitorHold,
            LockEventSource::ThreadDumpText,
            "threaddump:locked:line:5",
        );
        let self_wait = event(
            10,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "threaddump:waiting to lock:line:6",
        );
        let report = correlate(&ContentionInput {
            events: &[holder, self_wait],
            observed_at: &millis(1_000),
            repeats: &repeats_for(lock_id(1), 10),
            sampling_interval: None,
        });
        assert_eq!(
            report.records[0].owner_thread_id, None,
            "同一线程既等又持同一把锁时不得把自我持有当阻塞者（POC-11 selflock 反例）"
        );
    }

    #[test]
    fn a_record_without_a_locator_still_carries_its_event_id() {
        // 证据引用不能为空（§17 约束 2）；没有行号时退回事件标识，仍是一个可回溯指针。
        let mut wait = LockEvent::new(
            "evt-no-locator",
            lock_id(1),
            thread_id(11),
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            Confidence::CERTAIN,
        );
        wait.locator = None;
        wait.source_id = None;
        wait.raw_text = None;
        assert!(!wait.is_traceable(), "构造完确实是一条无溯源记录");
        let report = correlate(&ContentionInput {
            events: &[wait],
            observed_at: &millis(1_000),
            repeats: &repeats_for(lock_id(1), 11),
            sampling_interval: None,
        });
        assert_eq!(report.rejected_without_evidence, 0);
        assert!(report.records[0].evidence_is_present());
        assert_eq!(report.records[0].evidence[0].locator, "evt-no-locator");
    }

    #[test]
    fn an_empty_locator_is_refused_and_the_record_is_dropped() {
        let mut wait = event(
            12,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "   ",
        );
        wait.event_id = String::new();
        let report = correlate(&ContentionInput {
            events: &[wait],
            observed_at: &millis(1_000),
            repeats: &repeats_for(lock_id(1), 12),
            sampling_interval: None,
        });
        assert_eq!(
            report.rejected_without_evidence, 1,
            "空白定位串等于没有证据"
        );
        assert!(report.records.is_empty());
    }

    #[test]
    fn hold_time_is_bounded_not_measured() {
        assert!(!hold_time_is_exactly_measurable());
        let lock = lock_id(1);
        let first = millis(1_000);
        let second = millis(4_000);
        let bounds = hold_bounds(&[
            HoldObservation {
                lock_id: lock,
                thread: thread_id(13),
                first_seen: &first,
                last_seen: Some(&second),
            },
            HoldObservation {
                lock_id: lock,
                thread: thread_id(14),
                first_seen: &first,
                last_seen: None,
            },
        ]);
        assert_eq!(bounds.len(), 2, "两把持有关系按 (锁, 线程) 分开计");
        let both = bounds
            .iter()
            .find(|item| item.thread == thread_id(13))
            .expect("同上");
        assert_eq!(both.lower, Some(secs(3)));
        assert_eq!(both.upper, None, "三源没有释放事件，上界永远给不出");
        assert!(!both.is_exact());
        assert!(both.wording().starts_with("至少持有 3000 ms"));
        let single = bounds
            .iter()
            .find(|item| item.thread == thread_id(14))
            .expect("同上");
        assert!(single.single_observation);
        assert_eq!(single.lower, None, "一个时刻不是一个区间，不补 0");
        assert!(single.wording().contains("不可测得"));
    }

    #[test]
    fn hotspots_rank_by_observed_count_not_by_an_averaged_duration() {
        let hot = lock_id(20);
        let cold = lock_id(21);
        let mut events = Vec::new();
        for index in 0..3 {
            let mut item = event(
                30 + index,
                LockEventKind::MonitorEnterAttempt,
                LockEventSource::Jfr,
                "jfr:event:hot",
            );
            item.lock_id = hot;
            item.duration_ns = jpa_domain::quality::Presence::measured(1_000_000);
            events.push(item);
        }
        let mut item = event(
            40,
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            "jfr:event:cold",
        );
        item.lock_id = cold;
        item.duration_ns = jpa_domain::quality::Presence::measured(9_000_000_000);
        events.push(item);
        let report = correlate(&ContentionInput {
            events: &events,
            observed_at: &millis(1_000),
            repeats: &[],
            sampling_interval: None,
        });
        let spots = report.hotspots(2);
        assert_eq!(spots.len(), 2);
        assert_eq!(
            spots[0].lock_id, hot,
            "竞争条数多的排前面，不是单次时长大的"
        );
        assert_eq!(spots[0].contention_count, 3);
        assert_eq!(spots[0].distinct_waiters, 3);
        assert!(spots[0].has_a_single_caliber());
        assert_eq!(spots[0].lower_bound_ns, Some(3_000_000));
        assert_eq!(spots[1].lower_bound_ns, Some(9_000_000_000));
    }

    /// 41 号现场的坑：单次快照的热点榜几乎全是 `waiting on condition` / `parking to
    /// wait for`，榜上只有「竞争条数」就是把「一堆线程在等」印成「锁竞争激烈」。
    #[test]
    fn a_hotspot_row_separates_condition_waits_from_acquire_blocking() {
        let mixed = lock_id(22);
        let mut events = Vec::new();
        for seed in 60..64 {
            let mut waiter = event(
                seed,
                LockEventKind::MonitorWait,
                LockEventSource::ThreadDumpText,
                "threaddump:waiting on condition:line:7",
            );
            waiter.lock_id = mixed;
            events.push(waiter);
        }
        let mut blocker = event(
            70,
            LockEventKind::MonitorAwait,
            LockEventSource::ThreadDumpText,
            "threaddump:waiting to lock:line:8",
        );
        blocker.lock_id = mixed;
        events.push(blocker);
        let report = correlate(&ContentionInput {
            events: &events,
            observed_at: &millis(1_000),
            repeats: &[],
            sampling_interval: None,
        });
        let spots = report.hotspots(1);
        let spot = &spots[0];
        assert_eq!(spot.contention_count, 5);
        assert_eq!(
            spot.contention_types,
            vec![
                (ContentionType::ConditionWait, 4),
                (ContentionType::MonitorEnterContention, 1),
            ],
            "条数降序，且 `waiting to lock` 与 `waiting on condition` 不得折进同一档"
        );
        assert_eq!(
            spot.contention_types
                .iter()
                .map(|(_, count)| count)
                .sum::<usize>(),
            spot.contention_count,
            "形态分布是同一批记录的另一种切法，账面必须闭合"
        );
        assert!(spot.acquisition_blocking_is_observed());

        // 纯条件等待：条数再高也支撑不了「锁把谁挡住了」
        let only = lock_id(23);
        let waits: Vec<LockEvent> = (80..83)
            .map(|seed| {
                let mut item = event(
                    seed,
                    LockEventKind::AqsConditionWait,
                    LockEventSource::ThreadDumpText,
                    "threaddump:parking to wait for:line:9",
                );
                item.lock_id = only;
                item
            })
            .collect();
        let report = correlate(&ContentionInput {
            events: &waits,
            observed_at: &millis(1_000),
            repeats: &[],
            sampling_interval: None,
        });
        let spots = report.hotspots(10);
        assert_eq!(spots.len(), 1);
        assert_eq!(spots[0].contention_count, 3);
        assert_eq!(
            spots[0].contention_types,
            vec![(ContentionType::ConditionWait, 3)]
        );
        assert!(
            !spots[0].acquisition_blocking_is_observed(),
            "§13.5：`AqsConditionWait` 落在 CONDITION_WAIT，它不是获取阻塞"
        );
    }

    #[test]
    fn mixing_calibers_on_one_lock_withdraws_the_duration() {
        let mut jfr = event(
            50,
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            "jfr:event:1",
        );
        jfr.duration_ns = jpa_domain::quality::Presence::measured(1_000_000_000);
        let dump = event(
            51,
            LockEventKind::AqsConditionWait,
            LockEventSource::ThreadDumpText,
            "threaddump:parking to wait for:line:9",
        );
        let report = correlate(&ContentionInput {
            events: &[jfr, dump],
            observed_at: &millis(1_000),
            repeats: &repeats_for(lock_id(1), 51),
            sampling_interval: None,
        });
        let spots = report.hotspots(1);
        assert_eq!(spots[0].calibers.len(), 2);
        assert!(
            !spots[0].has_a_single_caliber() && spots[0].lower_bound_ns.is_none(),
            "同一把锁上混了两个口径 ⇒ 不给合并时长"
        );
    }
}
