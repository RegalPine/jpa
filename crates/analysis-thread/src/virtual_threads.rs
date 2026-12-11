//! 虚拟线程、载体线程与挂载区间（**WP-P6-002**，JPA-02-006 §6、JPA-04-007 §6）。
//!
//! 本模块只回答三个问题：谁挂在谁上、挂了多久（**能不能算出来**）、有没有被
//! pin 住。三个问题的答案都受同一条纪律约束：**POC-11 §17 补验的三条实测事实**
//! （`poc/poc-11-analysis/src/vthread_timing.rs` + `fixtures/threaddump/vp-*.json`）。
//!
//! | 实测事实 | 本模块的落点 |
//! |---|---|
//! | 载体的 CPU 时间是**载体**的，一个载体先后跑多个虚拟线程 | [`carrier_cpu_is_attributable_to_virtual_thread`] 恒 `false`，[`attribute_carrier_time`] 只能落在载体上 |
//! | 单份快照的 park/unpark 周期（约 700 ms）远短于采样间隔（2~5 s） | [`MountLedger::durations_are_derivable`]：只有一份快照时**不给时长**，只给 [`MountLedger::mounted_carriers`]（挂载中的载体条数） |
//! | tid 交叠真实存在（20↔21、22↔23、24↔25） | [`TidSpace::overlaps`] + [`tid_overlap_proves_identity`] 恒 `false`：编号重合不能当配对依据 |
//!
//! # 为什么区间而不是事件
//!
//! `JPA-02-006 §6.3` 要求挂载**具有时间范围**，而 Thread Dump 只给瞬时状态。
//! 因此 [`MountLedger`] 的输入是 [`MountInterval`] 序列，`unmounted_at == None`
//! 经 [`MountInterval::is_open`] 显式表达「截至本记录仍未卸载」——**不得当成零时长**。
//! 时长一律走 [`IntervalBounds`]（下界 / 上界 / 是否开放），而不是一个 `Duration`：
//! 把「至少 3 s」写成「3 s」是 P6 计划 §Stage 4 明确禁止的那类越界。
//!
//! # Pinning 的下界与两种上界
//!
//! `pinned == true` 必须带 `pinning_reason`（[`MountInterval::pinning_evidence_is_coherent`]）。
//! 不一致的记录计入 [`PinningCensus::incoherent`] 而不是被丢弃或就地补齐——丢弃会让
//! 「有 pin」这件事从统计里消失，补齐则是凭空造证据（§6.5）。

use std::collections::BTreeSet;

use jpa_domain::thread::{MountInterval, MountState, PinningReason, Thread, ThreadId, ThreadType};
use jpa_kernel::{Duration, Timestamp};

use crate::lifecycle::window_between;

/// 时长累加；溢出时钉在 [`Duration::MAX`]（宁可高估上界也不丢证据）。
fn add(left: Duration, right: Duration) -> Duration {
    left.checked_add(right).unwrap_or(Duration::MAX)
}

/// 载体的 CPU 时间能否归给单个虚拟线程（JPA-02-006 §6.6 第 5 条）。
///
/// 恒 `false`。载体是**共享**执行资源：同一载体在观测窗口内先后运行多个虚拟线程，
/// 把它的 self time 记到某一个虚拟线程名下会同时虚高该虚拟线程、抹平其余虚拟线程。
#[must_use]
pub const fn carrier_cpu_is_attributable_to_virtual_thread() -> bool {
    false
}

/// tid 编号重合能否证明「这是同一个线程」或「这两个线程有绑定关系」。
///
/// 恒 `false`。POC-11 实测虚拟线程的 JVM 逻辑 id 与载体线程的 native tid 分处两个
/// 编号空间且真实交叠（20↔21、22↔23、24↔25），按编号相邻/相等配对会把两个无关
/// 线程当成一对。
#[must_use]
pub const fn tid_overlap_proves_identity() -> bool {
    false
}

/// 一次 CPU 归属请求的裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarrierTimeVerdict {
    /// 时间留在载体上（唯一允许的结论）
    CarrierAttributed {
        /// 载体线程
        carrier: ThreadId,
        /// 载体自身的忙碌时长
        busy: Duration,
    },
    /// 请求把载体的时间归给虚拟线程，被拒绝
    Refused {
        /// 载体线程
        carrier: ThreadId,
        /// 请求归属的虚拟线程；没给目标时为 `None`（此时按无目标拒绝）
        requested: Option<ThreadId>,
        /// 拒绝理由（报告直接引用）
        reason: &'static str,
    },
}

/// 裁决一次载体 CPU 时间的归属。
///
/// 没有任何分支能把时间交给虚拟线程，因此调用方拿到的 `CarrierAttributed`
/// 不依赖输入内容——这正是该函数的意义：**归属规则不是启发式**。
#[must_use]
pub fn attribute_carrier_time(
    carrier: ThreadId,
    requested: Option<ThreadId>,
    busy: Duration,
) -> CarrierTimeVerdict {
    match requested {
        Some(target) if target != carrier => CarrierTimeVerdict::Refused {
            carrier,
            requested: Some(target),
            reason: "载体 CPU 时间属于载体自身，不得归给单个虚拟线程（JPA-02-006 §6.6 第 5 条）",
        },
        _ => CarrierTimeVerdict::CarrierAttributed { carrier, busy },
    }
}

/// 两个编号空间的交叠证据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TidSpace {
    /// 空间名（如 `virtual.jvm_thread_id` / `carrier.native_thread_id`）
    pub label: &'static str,
    /// 该空间里出现过的编号
    pub values: BTreeSet<u64>,
}

impl TidSpace {
    /// 由编号序列构造。
    #[must_use]
    pub fn new(label: &'static str, values: impl IntoIterator<Item = u64>) -> Self {
        Self {
            label,
            values: values.into_iter().collect(),
        }
    }

    /// 与另一空间的交叠编号。
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> BTreeSet<u64> {
        self.values.intersection(&other.values).copied().collect()
    }

    /// 两空间能否用于配对：只要存在交叠就**必须拒绝**。
    ///
    /// 没有「先试一下按 tid 配对、不行的局部情行」这种中间态：一旦编号空间
    /// 重合，任何基于编号的推断都失去可靠性，只能退回显式上下文。
    #[must_use]
    pub fn pairing_is_admissible(&self, other: &Self) -> bool {
        self.values.is_disjoint(&other.values)
    }
}

/// 一个虚拟线程的挂载时长区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntervalBounds {
    /// 已确认的下界（闭区间部分之和）
    pub lower: Duration,
    /// 上界；`None` 表示「截至观测截止仍未卸载」，即**没有上界**
    pub upper: Option<Duration>,
    /// 参与统计的开放（未卸载）区间条数
    pub open_intervals: usize,
    /// 参与统计的闭区间条数
    pub closed_intervals: usize,
}

impl IntervalBounds {
    /// 是否拿到了精确时长（下界 == 上界且没有开放区间）。
    #[must_use]
    pub fn is_exact(&self) -> bool {
        self.open_intervals == 0 && self.upper == Some(self.lower)
    }

    /// 时长是否不可得（全是开放区间，且没有观测截止时刻可当下界终点）。
    #[must_use]
    pub fn is_unmeasurable(&self) -> bool {
        self.closed_intervals == 0 && self.upper.is_none()
    }

    /// 报告用语：区分「至少 N」「N」「无法测得」。
    #[must_use]
    pub fn describe(&self) -> String {
        if self.is_unmeasurable() {
            return "挂载时长不可测得：全部区间仍未卸载".to_string();
        }
        match self.upper {
            Some(upper) if upper == self.lower => format!("{} ms", self.lower.as_millis()),
            Some(upper) => format!(
                "至少 {} ms（上界 {} ms）",
                self.lower.as_millis(),
                upper.as_millis()
            ),
            None => format!(
                "至少 {} ms，无上界（观测截止时仍在挂载）",
                self.lower.as_millis()
            ),
        }
    }
}

/// 一次 pinning 盘点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinningCensus {
    /// 声称被 pin 且证据自洽的区间条数
    pub pinned: usize,
    /// `pinned` 与 `pinning_reason` 不一致的区间条数（§6.5 不合格记录）
    pub incoherent: usize,
    /// 已看到卸载 ⇒ pin 时长有上界的条数
    pub unpinned_observed: usize,
    /// 仍未卸载 ⇒ pin 时长**无上界**的条数
    pub still_pinned: usize,
    /// 原因可行动（`Monitor` / `NativeMethod`）的条数
    pub actionable: usize,
}

impl PinningCensus {
    /// pin 时长是否全部可界定。
    #[must_use]
    pub const fn durations_are_bounded(self) -> bool {
        self.still_pinned == 0
    }

    /// 是否存在「只给下界」的 pin 证据（P6 入口文档 R-62）。
    #[must_use]
    pub const fn has_unbounded_share(self) -> bool {
        self.still_pinned > 0
    }
}

/// 挂载区间账本。
///
/// `snapshot_count` 是本账覆盖的快照份数：**只有一份快照时任何时长都不可得**
/// （park/unpark 周期远短于采样间隔），此时只允许报告「挂载中的载体条数」。
#[derive(Debug, Clone)]
pub struct MountLedger {
    intervals: Vec<MountInterval>,
    observed_through: Option<Timestamp>,
    snapshot_count: usize,
}

impl MountLedger {
    /// 建账。`observed_through` 是观测截止时刻（取不到时为 `None`，此时开放区间
    /// 连下界都给不出，**不补 0**）。
    #[must_use]
    pub fn new(
        intervals: Vec<MountInterval>,
        observed_through: Option<Timestamp>,
        snapshot_count: usize,
    ) -> Self {
        Self {
            intervals,
            observed_through,
            snapshot_count,
        }
    }

    /// 区间条数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.intervals.len()
    }

    /// 是否没有任何挂载证据。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
    }

    /// 覆盖的快照份数。
    #[must_use]
    pub const fn snapshot_count(&self) -> usize {
        self.snapshot_count
    }

    /// 时长是否可推导：至少两份快照，且存在已卸载的闭区间。
    #[must_use]
    pub fn durations_are_derivable(&self) -> bool {
        self.snapshot_count >= 2 && self.intervals.iter().any(|interval| !interval.is_open())
    }

    /// 当前仍挂载的载体（按 JVM 线程 id 定序，单份快照下唯一允许的口径）。
    ///
    /// 返回去重有序的 `Vec` 而不是集合：`ThreadId` 只有 `Eq + Hash`（它含
    /// `thread_type` 参与身份，§4.2），没定 `Ord`，而报告里的载体清单必须
    /// 跨运行可重复。
    #[must_use]
    pub fn mounted_carriers(&self) -> Vec<ThreadId> {
        let mut seen = BTreeSet::new();
        let mut carriers = Vec::new();
        for interval in self
            .intervals
            .iter()
            .filter(|interval| interval.is_open() && interval.state == MountState::Mounted)
        {
            let key = (
                interval.carrier_thread.jvm_instance_id.to_string(),
                interval.carrier_thread.jvm_thread_id,
            );
            if seen.insert(key) {
                carriers.push(interval.carrier_thread.clone());
            }
        }
        carriers.sort_by_key(|identity| identity.jvm_thread_id);
        carriers
    }

    /// 某个虚拟线程的挂载时长区间。
    #[must_use]
    pub fn bounds_for(&self, virtual_thread: &ThreadId) -> IntervalBounds {
        self.bounds_where(|interval| &interval.virtual_thread == virtual_thread)
    }

    /// 全部区间的合计时长区间。
    #[must_use]
    pub fn bounds_total(&self) -> IntervalBounds {
        self.bounds_where(|_| true)
    }

    fn bounds_where(&self, mut keep: impl FnMut(&MountInterval) -> bool) -> IntervalBounds {
        let mut lower = Duration::ZERO;
        let mut open = 0usize;
        let mut closed = 0usize;
        for interval in self.intervals.iter().filter(|interval| keep(interval)) {
            if let Some(unmounted) = interval.unmounted_at.as_ref() {
                // 两端都能归一化才算得出一段确定的时长；算不出就是**证据缺口**，
                // 既不计入下界也不计入上界（拿 0 参与求和会把缺口伪装成「挂载很快」）。
                if let Some(span) = window_between(&interval.mounted_at, unmounted) {
                    lower = add(lower, span);
                }
                closed += 1;
            } else {
                open += 1;
            }
        }
        // 开放区间的尾巴：以观测截止为上界终点。**任一段算不出**就整个放弃上界
        // ——拿能算的那几段相加会低估，低估的上界比没有上界更误导。
        let mut open_tail = Some(Duration::ZERO);
        if open > 0 {
            match self.observed_through.as_ref() {
                None => open_tail = None,
                Some(through) => {
                    for interval in self
                        .intervals
                        .iter()
                        .filter(|interval| keep(interval) && interval.is_open())
                    {
                        match window_between(&interval.mounted_at, through) {
                            Some(span) => open_tail = open_tail.map(|acc| add(acc, span)),
                            None => {
                                open_tail = None;
                                break;
                            }
                        }
                    }
                }
            }
        }
        let upper = match open_tail {
            None if open > 0 => None,
            _ if open == 0 => Some(lower),
            Some(tail) if self.snapshot_count >= 2 => Some(add(lower, tail)),
            _ => None,
        };
        IntervalBounds {
            lower,
            upper,
            open_intervals: open,
            closed_intervals: closed,
        }
    }

    /// pinning 盘点。
    #[must_use]
    pub fn pinning(&self) -> PinningCensus {
        let mut census = PinningCensus {
            pinned: 0,
            incoherent: 0,
            unpinned_observed: 0,
            still_pinned: 0,
            actionable: 0,
        };
        for interval in &self.intervals {
            if !interval.pinning_evidence_is_coherent() {
                census.incoherent += 1;
                continue;
            }
            if !interval.pinned {
                continue;
            }
            census.pinned += 1;
            if interval.pinning_reason.is_some_and(|reason| {
                reason == PinningReason::Monitor || reason == PinningReason::NativeMethod
            }) {
                census.actionable += 1;
            }
            if interval.is_open() {
                census.still_pinned += 1;
            } else {
                census.unpinned_observed += 1;
            }
        }
        census
    }

    /// 同一载体上时间交叠的挂载区间对（`(先行下标, 交叠者下标)`）。
    ///
    /// 一个载体在同一时刻只能运行一个虚拟线程，因此检出交叠就是**证据冲突**，
    /// 必须报出来而不是静默取其一。任一端时间不可归一化时不判（宁缺勿错）。
    #[must_use]
    pub fn carrier_overlaps(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (left_index, left) in self.intervals.iter().enumerate() {
            for (right_index, right) in self.intervals.iter().enumerate().skip(left_index + 1) {
                if left.carrier_thread != right.carrier_thread {
                    continue;
                }
                let (Some(l0), Some(l1), Some(r0), Some(r1)) = (
                    left.mounted_at.normalized_nanos(),
                    left.unmounted_at
                        .as_ref()
                        .and_then(Timestamp::normalized_nanos),
                    right.mounted_at.normalized_nanos(),
                    right
                        .unmounted_at
                        .as_ref()
                        .and_then(Timestamp::normalized_nanos),
                ) else {
                    continue;
                };
                if l0 < r1 && r0 < l1 {
                    out.push((left_index, right_index));
                }
            }
        }
        out
    }
}

/// 身份一致性缺陷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityViolation {
    /// 被当作载体的线程自己是虚拟线程（§6.6 第 1 条：载体必须是独立实体）
    CarrierIsVirtual {
        /// 涉事线程
        carrier: ThreadId,
    },
    /// 挂载记录里的虚拟线程一侧在实体表上是平台/内部/原生线程（标记与关系矛盾）
    MountSideIsNotVirtual {
        /// 涉事线程
        thread: ThreadId,
    },
    /// 载体线程在实体表里根本不存在（引用悬空）
    CarrierAbsentFromEntities {
        /// 涉事线程
        carrier: ThreadId,
    },
    /// 虚拟线程一侧在实体表里不存在（引用悬空）
    MountSideAbsentFromEntities {
        /// 涉事线程
        thread: ThreadId,
    },
    /// 一条挂载关系两侧指向同一个线程（载体不能是自己）
    SelfMount {
        /// 涉事线程
        thread: ThreadId,
    },
}

/// 审计挂载关系与线程身份是否自洽。
///
/// 注意两件事。其一，`ThreadType` 没有 `Carrier` 取值（五值枚举），因此**载体身份
/// 只能从 [`MountInterval::carrier_thread`] 反推**——反推出来的载体若被标成
/// `Virtual`，就是关系侧与实体侧打架。其二，[`ThreadId`] 把 `thread_type` 纳入
/// 身份（§4.2），所以“类型标不一致”的两条记录**按 `Eq` 根本对不上**；如果直接
/// 拿 `==` 查表，打架会被误报成「实体不存在」，真正的矛盾反而看不见。这里因此
/// 按 `(JVM 实例, JVM 线程 id)` 配对，再单独比类型。
#[must_use]
pub fn audit_identity(threads: &[Thread], intervals: &[MountInterval]) -> Vec<IdentityViolation> {
    let find = |wanted: &ThreadId| {
        threads.iter().find(|thread| {
            thread.identity.jvm_instance_id == wanted.jvm_instance_id
                && thread.identity.jvm_thread_id == wanted.jvm_thread_id
        })
    };
    let mut violations = Vec::new();
    for interval in intervals {
        if interval.virtual_thread.jvm_instance_id == interval.carrier_thread.jvm_instance_id
            && interval.virtual_thread.jvm_thread_id == interval.carrier_thread.jvm_thread_id
        {
            violations.push(IdentityViolation::SelfMount {
                thread: interval.virtual_thread.clone(),
            });
        }
        match find(&interval.carrier_thread) {
            None => violations.push(IdentityViolation::CarrierAbsentFromEntities {
                carrier: interval.carrier_thread.clone(),
            }),
            Some(carrier) => {
                if carrier.identity.thread_type == ThreadType::Virtual
                    || interval.carrier_thread.thread_type == ThreadType::Virtual
                {
                    violations.push(IdentityViolation::CarrierIsVirtual {
                        carrier: interval.carrier_thread.clone(),
                    });
                }
            }
        }
        match find(&interval.virtual_thread) {
            None => violations.push(IdentityViolation::MountSideAbsentFromEntities {
                thread: interval.virtual_thread.clone(),
            }),
            Some(mounted) => {
                if !mounted.identity.thread_type.has_carrier() {
                    violations.push(IdentityViolation::MountSideIsNotVirtual {
                        thread: mounted.identity.clone(),
                    });
                }
            }
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::thread::{MountState, ThreadType};
    use jpa_kernel::{JvmInstanceId, Uuid};

    fn jvm() -> JvmInstanceId {
        JvmInstanceId::from_uuid(Uuid::from_u128(0x6a70_615f_7674_6872_6561_645f_3031))
    }

    fn identity(seed: u64, thread_type: ThreadType) -> ThreadId {
        ThreadId {
            jvm_instance_id: jvm(),
            jvm_thread_id: seed,
            thread_type,
            native_thread_id: None,
        }
    }

    fn millis(value: i64) -> Timestamp {
        Timestamp::from_unix_millis(value)
    }

    fn ms(value: i64) -> Duration {
        Duration::from_nanos(value * 1_000_000)
    }

    fn interval(virtual_seed: u64, carrier_seed: u64, from: i64, to: Option<i64>) -> MountInterval {
        MountInterval {
            virtual_thread: identity(virtual_seed, ThreadType::Virtual),
            carrier_thread: identity(carrier_seed, ThreadType::Platform),
            mounted_at: millis(from),
            unmounted_at: to.map(millis),
            state: if to.is_some() {
                MountState::Unmounted
            } else {
                MountState::Mounted
            },
            pinned: false,
            pinning_reason: None,
        }
    }

    #[test]
    fn carrier_cpu_never_moves_to_a_virtual_thread() {
        // §6.6 第 5 条：归属规则不是启发式，任何输入都不得把时间交给虚拟线程。
        assert!(!carrier_cpu_is_attributable_to_virtual_thread());
        let carrier = identity(1, ThreadType::Platform);
        let virtual_thread = identity(20, ThreadType::Virtual);
        let busy = ms(500);

        let verdict = attribute_carrier_time(carrier.clone(), Some(virtual_thread.clone()), busy);
        assert!(
            matches!(verdict, CarrierTimeVerdict::Refused { .. }),
            "把载体时间归给虚拟线程必须被拒绝：{verdict:?}"
        );
        assert_eq!(
            attribute_carrier_time(carrier.clone(), None, busy),
            CarrierTimeVerdict::CarrierAttributed { carrier, busy },
            "没有归属请求时时间留在载体上"
        );
    }

    #[test]
    fn a_closed_interval_gives_an_exact_span() {
        let ledger = MountLedger::new(
            vec![interval(20, 1, 1_000, Some(1_400))],
            Some(millis(2_000)),
            2,
        );
        let bounds = ledger.bounds_for(&identity(20, ThreadType::Virtual));
        assert_eq!(bounds.closed_intervals, 1);
        assert_eq!(bounds.open_intervals, 0);
        assert!(bounds.is_exact(), "两端齐备的区间必须给精确时长");
        assert_eq!(bounds.lower, ms(400));
        assert_eq!(bounds.upper, Some(ms(400)));
        assert!(ledger.durations_are_derivable());
    }

    #[test]
    fn a_single_snapshot_yields_no_durations_only_a_carrier_census() {
        // POC-11 实测：park/unpark 周期约 700 ms 而快照间隔 2~5 s，单份快照给不出时长。
        let ledger = MountLedger::new(vec![interval(20, 1, 1_000, None)], Some(millis(1_000)), 1);
        assert!(
            !ledger.durations_are_derivable(),
            "只有一份快照时任何时长都是猜测"
        );
        let bounds = ledger.bounds_for(&identity(20, ThreadType::Virtual));
        assert!(bounds.is_unmeasurable(), "{bounds:?}");
        assert_eq!(
            ledger.mounted_carriers(),
            vec![identity(1, ThreadType::Platform)],
            "单份快照仍允许报告「挂载中的载体条数」"
        );
    }

    #[test]
    fn an_open_interval_is_a_lower_bound_not_a_duration() {
        // 两份快照下开放区间给「至少」，且不得被写成精确值。
        let ledger = MountLedger::new(
            vec![
                interval(20, 1, 1_000, Some(1_400)),
                interval(21, 1, 1_500, None),
            ],
            Some(millis(2_000)),
            2,
        );
        let bounds = ledger.bounds_total();
        assert_eq!(bounds.lower, ms(400), "下界只累计已确认段");
        assert!(!bounds.is_exact(), "有开放区间时不得声称精确");
        assert!(bounds.upper.is_some(), "有观测截止时应给上界：{bounds:?}");
        assert!(bounds.describe().contains("至少"), "报告用语必须带「至少」");
    }

    #[test]
    fn missing_observation_through_leaves_the_tail_unbounded() {
        let ledger = MountLedger::new(vec![interval(20, 1, 1_000, None)], None, 2);
        let bounds = ledger.bounds_total();
        assert_eq!(bounds.upper, None, "没有观测截止就没有上界");
        assert!(bounds.is_unmeasurable());
    }

    #[test]
    fn pinned_without_a_reason_is_counted_as_incoherent() {
        let mut pinned = interval(20, 1, 1_000, Some(1_200));
        pinned.pinned = true;
        pinned.pinning_reason = None;
        let mut coherent = interval(21, 1, 1_000, None);
        coherent.pinned = true;
        coherent.pinning_reason = Some(PinningReason::Monitor);
        let ledger = MountLedger::new(vec![pinned, coherent], Some(millis(2_000)), 2);

        let census = ledger.pinning();
        assert_eq!(census.incoherent, 1, "缺原因的记录不得当成「没被 pin」");
        assert_eq!(census.pinned, 1);
        assert_eq!(census.actionable, 1);
        assert_eq!(census.still_pinned, 1);
        assert!(census.has_unbounded_share() && !census.durations_are_bounded());
    }

    #[test]
    fn still_pinned_at_the_last_snapshot_has_no_upper_bound() {
        // POC-11 `still_pinned_at_last_snapshot_has_no_upper_bound` 的同口径断言。
        let mut pinned = interval(20, 1, 1_000, None);
        pinned.pinned = true;
        pinned.pinning_reason = Some(PinningReason::NativeMethod);
        let ledger = MountLedger::new(vec![pinned], Some(millis(5_000)), 2);
        let census = ledger.pinning();
        assert_eq!(census.unpinned_observed, 0);
        assert_eq!(census.still_pinned, 1, "只能报下界");
    }

    #[test]
    fn one_carrier_never_holds_two_virtual_threads_at_once() {
        let ledger = MountLedger::new(
            vec![
                interval(20, 1, 1_000, Some(1_500)),
                interval(21, 1, 1_400, Some(1_800)),
                interval(22, 2, 1_000, Some(1_500)),
            ],
            Some(millis(2_000)),
            2,
        );
        assert_eq!(
            ledger.carrier_overlaps(),
            vec![(0, 1)],
            "同一载体的区间交叠是证据冲突；不同载体互不相干"
        );
    }

    #[test]
    fn unnormalized_bounds_are_not_judged_as_overlap() {
        // 时间取不到时「不判」而不是「判成不交叠」——交叠清单为空要说得清为什么为空。
        let mut left = interval(20, 1, 1_000, None);
        left.unmounted_at = None;
        let ledger = MountLedger::new(vec![left, interval(21, 1, 1_100, Some(1_200))], None, 2);
        assert!(ledger.carrier_overlaps().is_empty());
    }

    #[test]
    fn identity_and_relationship_must_agree() {
        let mut virtual_thread = Thread::new(
            jpa_domain::ids::ThreadId::from_uuid(Uuid::from_u128(0x1_0001)),
            identity(20, ThreadType::Virtual),
        );
        virtual_thread.thread_name = Some("virtual-20".to_string());
        let mut carrier = Thread::new(
            jpa_domain::ids::ThreadId::from_uuid(Uuid::from_u128(0x1_0002)),
            identity(1, ThreadType::Platform),
        );
        carrier.thread_name = Some("carrier-1".to_string());
        let clean = MountLedger::new(vec![interval(20, 1, 1_000, Some(1_200))], None, 2);
        assert!(
            audit_identity(&[virtual_thread.clone(), carrier.clone()], &clean.intervals).is_empty()
        );

        // 载体被标成虚拟线程 → 打架。
        let mixed = vec![MountInterval {
            virtual_thread: identity(20, ThreadType::Virtual),
            carrier_thread: identity(1, ThreadType::Virtual),
            mounted_at: millis(1_000),
            unmounted_at: Some(millis(1_200)),
            state: MountState::Unmounted,
            pinned: false,
            pinning_reason: None,
        }];
        let violations = audit_identity(&[virtual_thread.clone(), carrier.clone()], &mixed);
        assert!(
            violations
                .iter()
                .any(|violation| matches!(violation, IdentityViolation::CarrierIsVirtual { .. })),
            "载体标成 Virtual 必须报出（类型参与身份，按 Eq 对不上会误报成缺实体）：{violations:?}"
        );
        assert!(
            !violations.iter().any(|violation| matches!(
                violation,
                IdentityViolation::CarrierAbsentFromEntities { .. }
            )),
            "载体实体确实存在，不得同时报成悬空：{violations:?}"
        );

        // 两侧指向同一个线程 → 自挂载（载体不能是自己）。
        let selfish = vec![MountInterval {
            virtual_thread: identity(20, ThreadType::Virtual),
            carrier_thread: identity(20, ThreadType::Virtual),
            mounted_at: millis(1_000),
            unmounted_at: Some(millis(1_200)),
            state: MountState::Unmounted,
            pinned: false,
            pinning_reason: None,
        }];
        let violations = audit_identity(&[virtual_thread.clone(), carrier.clone()], &selfish);
        assert!(
            violations
                .iter()
                .any(|violation| matches!(violation, IdentityViolation::SelfMount { .. })),
            "{violations:?}"
        );

        // 引用了实体表里没有的载体 → 悬空。
        let dangling = vec![MountInterval {
            virtual_thread: identity(20, ThreadType::Virtual),
            carrier_thread: identity(99, ThreadType::Platform),
            mounted_at: millis(1_000),
            unmounted_at: Some(millis(1_200)),
            state: MountState::Unmounted,
            pinned: false,
            pinning_reason: None,
        }];
        let violations = audit_identity(&[virtual_thread, carrier], &dangling);
        assert!(violations.iter().any(|violation| matches!(
            violation,
            IdentityViolation::CarrierAbsentFromEntities { .. }
        )));
    }

    #[test]
    fn overlapping_tid_spaces_refuse_pairing() {
        // POC-11 实测交叠（20↔21、22↔23、24↔25）常驻：编号重合不能用来猜身份。
        assert!(!tid_overlap_proves_identity());
        let virtual_ids = TidSpace::new("virtual.jvm_thread_id", [20u64, 21, 22, 23, 24, 25]);
        let carrier_ids = TidSpace::new("carrier.native_thread_id", [21, 23, 25, 30]);
        let overlap = virtual_ids.overlaps(&carrier_ids);
        assert_eq!(overlap.into_iter().collect::<Vec<_>>(), vec![21, 23, 25]);
        assert!(
            !virtual_ids.pairing_is_admissible(&carrier_ids),
            "存在交叠时不得按 tid 配对"
        );
        let disjoint = TidSpace::new("carrier.native_thread_id", [40, 41]);
        assert!(virtual_ids.pairing_is_admissible(&disjoint));
    }
}
