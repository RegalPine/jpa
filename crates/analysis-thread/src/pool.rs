//! 线程池的容量、排队、活跃与饱和度（**WP-P6-003**，JPA-04-007 §7.3、JPA-02-006 §15）。
//!
//! 本模块把多份 [`ThreadPoolSnapshot`] 读成**趋势**，并把趋势接到两张判定表上：
//! §7.3 的「饱和三形态」与 §15.4 的「六项诊断输入」。它不是把 JMX 数字抄进报告
//! 的那一层——那一层是 domain 的 `ThreadPool`；本层的职责是回答「这些数字能不能
//! 支撑一个结论」，而在规范给定的门槛下，多数时候答案是**不能**。
//!
//! # 四条不可绕过的纪律
//!
//! | 纪律 | 落点 | 出处 |
//! |---|---|---|
//! | 缺字段读 ABSENT，不参与求差 | [`Direction::Indeterminate`] / [`CounterDelta::Indeterminate`] | `JPA-04-007 §7.1` |
//! | 「活跃数达上限」不能单独断定耗尽 | [`PoolExhaustionEvidence::is_derivable_from_capacity_only`] 恒 `false`，本模块只能产出 [`SaturationVerdict`] | `JPA-02-006 §15.4` 末条 |
//! | 队列积压不能单独断定任务阻塞 | [`PoolTrend::unbounded_backlog_is_not_rejection_risk`] | `JPA-02-006 §11.5` 第 1 条 |
//! | 三种饱和形态不得混为一个「池饱和」 | [`SaturationVerdict`] 无「混合」取值，多形态同时命中时报 [`SaturationVerdict::Ambiguous`] | `JPA-04-007 §7.3` 禁令 2 |
//!
//! # 为什么没有「大量 WAITING」的阈值
//!
//! §7.3 用「worker **大量**停在非锁资源上」描述 `DownstreamResourceWait`，但全规范
//! 没给「大量」的比例门。分析层若自己写一个 `> 0.5`，就是把我猜的阈值当成规范。
//! 因此 [`ExternalEvidence::downstream_resource_wait`] 是**调用方显式给出的判定**，
//! 本模块只负责核对状态分布里确实有对应观测（[`ThreadStateCensus::count_of`]），
//! 不负责决定多少算「大量」。缺该输入时结果是 [`SaturationVerdict::ObservationOnly`]。
//!
//! # 证据引用不在本层伪造
//!
//! [`PoolExhaustionEvidence::may_diagnose`] 要求非空 `evidence`，而 [`EvidenceRef`]
//! 带着 `LockEventSource`（§8.1 三源）。池计数的来源是 JMX/Thread Dump，**由采集侧
//! 才知道**，因此 [`PoolTrend::exhaustion_evidence`] 的 evidence 一律由调用方传入；
//! 本模块自造引用就等于给结论编一个可回溯的假指针（§16）。

use jpa_domain::lock::EvidenceRef;
use jpa_domain::quality::Presence;
use jpa_domain::thread::{
    CauseVerdict, DiagnosticAxis, JavaThreadState, PerformancePhenomenon, PoolExhaustionEvidence,
    PoolReuseConstraint, QueueBound, SaturationShape, StarvationAssessment, StarvationCause,
    StarvationCauseAssessment, ThreadPool, ThreadPoolSnapshot, ThreadStateCensus,
};
use jpa_kernel::{ConfidenceLevel, Duration, Timestamp};

/// 相邻两份快照之间某一计数的变化方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// 后一份更大
    Rising,
    /// 后一份更小
    Falling,
    /// 两份相等
    Flat,
    /// 任一端未采到，或相邻对之间结论不一致 ⇒ **不可判**（不等于「没变化」）
    Indeterminate,
}

impl Direction {
    /// 本方向是否是一个可用结论。
    #[must_use]
    pub const fn is_comparable(self) -> bool {
        !matches!(self, Direction::Indeterminate)
    }

    /// 报告用语。
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Direction::Rising => "上升",
            Direction::Falling => "下降",
            Direction::Flat => "持平",
            Direction::Indeterminate => "不可判（计数缺失或方向不一致）",
        }
    }
}

/// 单调计数器的跨快照差值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterDelta {
    /// 差值（非负）
    Delta(u64),
    /// 后一份小于前一份：计数器回绕、池被重建或 JVM 重启 ⇒ 差值不可用
    Reset,
    /// 任一端未采到
    Indeterminate,
}

impl CounterDelta {
    /// 是否拿到了可用差值。
    #[must_use]
    pub const fn value(self) -> Option<u64> {
        match self {
            CounterDelta::Delta(value) => Some(value),
            CounterDelta::Reset | CounterDelta::Indeterminate => None,
        }
    }
}

/// 调用方补充的、池计数本身给不出的证据（§15.4 六轴里的后三项等）。
///
/// 一律是 `Option<bool>` 而不是 `bool`：`None` 表示「这条证据不存在」，
/// 它必须与「证据表明不成立」（`Some(false)`）区分开——把前者当后者正是
/// §15.1 第 2 条点名的错误。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExternalEvidence {
    /// 是否有队列等待时长证据
    pub queue_wait_duration: Option<bool>,
    /// 是否有单任务执行时长证据
    pub task_execution_duration: Option<bool>,
    /// 是否已判定「worker 大量停在非锁资源上」
    pub downstream_resource_wait: Option<bool>,
    /// 是否有高优先级线程长期占用的证据
    pub high_priority_occupancy: Option<bool>,
    /// 是否有调度资源不足的证据（CPU 饱和、容器限流等）
    pub scheduling_shortfall: Option<bool>,
    /// 是否有锁竞争证据（§12.3：`ProlongedLockContention` 的唯一合法前置）
    pub lock_contention: Option<bool>,
}

impl ExternalEvidence {
    /// 六项里有几项是真给了判定（其余为 `None`）。
    #[must_use]
    pub fn provided(&self) -> usize {
        [
            self.queue_wait_duration,
            self.task_execution_duration,
            self.downstream_resource_wait,
            self.high_priority_occupancy,
            self.scheduling_shortfall,
            self.lock_contention,
        ]
        .into_iter()
        .filter(|slot| slot.is_some())
        .count()
    }
}

/// 饱和度判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaturationVerdict {
    /// 证据唯一地指向一种形态
    Determined(SaturationShape),
    /// 多种形态同时命中：必须补证据后再看，**不得任选一个**写进报告
    Ambiguous(Vec<SaturationShape>),
    /// 证据不足，只能输出观察（各项实测值）
    ObservationOnly(Vec<String>),
}

impl SaturationVerdict {
    /// 能否按「形态」对外结论（`Ambiguous` 与 `ObservationOnly` 都不行）。
    #[must_use]
    pub const fn may_be_reported_as_a_shape(&self) -> bool {
        matches!(self, SaturationVerdict::Determined(_))
    }

    /// 命中的形态（若有）。
    #[must_use]
    pub fn shapes(&self) -> Vec<SaturationShape> {
        match self {
            SaturationVerdict::Determined(shape) => vec![*shape],
            SaturationVerdict::Ambiguous(shapes) => shapes.clone(),
            SaturationVerdict::ObservationOnly(_) => Vec::new(),
        }
    }
}

/// 池画像序列不可用的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrendError {
    /// 一份快照都没有
    Empty,
    /// 序列里混了多个池（跨池求趋势没有意义）
    MixedPools {
        /// 出现的池标识数
        pool_count: usize,
    },
}

/// 同一个线程池的多份快照序列。
///
/// 输入顺序即时间顺序，本类型**不排序**：`Timestamp` 没有 `Ord`（跨时钟域不可比），
/// 排序会静默把不可比的样本当成有序。乱序通过 [`Self::out_of_order`] 报出。
#[derive(Debug, Clone)]
pub struct PoolTrend {
    snapshots: Vec<ThreadPoolSnapshot>,
}

impl PoolTrend {
    /// 建序列。
    #[must_use]
    pub fn new(snapshots: Vec<ThreadPoolSnapshot>) -> Self {
        Self { snapshots }
    }

    /// 快照份数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// 是否没有任何快照。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    /// 是否可用于趋势分析（非空且同池）。
    pub fn validate(&self) -> Result<(), TrendError> {
        if self.snapshots.is_empty() {
            return Err(TrendError::Empty);
        }
        let first = self.snapshots[0].pool.id;
        let distinct = self
            .snapshots
            .iter()
            .filter(|snapshot| snapshot.pool.id != first)
            .count();
        if distinct > 0 {
            return Err(TrendError::MixedPools {
                pool_count: distinct + 1,
            });
        }
        Ok(())
    }

    /// 最后一份快照（输入序的末尾，即调用方声明的「当前」）。
    #[must_use]
    pub fn latest(&self) -> Option<&ThreadPoolSnapshot> {
        self.snapshots.last()
    }

    /// 时间上不可判定的相邻对（任一端取不到归一化纳秒）。
    #[must_use]
    pub fn uncomparable_pairs(&self) -> Vec<(usize, usize)> {
        self.adjacent_where(|left, right| {
            timestamp_order(&left.observed_at, &right.observed_at).is_none()
        })
    }

    /// 时间倒序的相邻对（后一份的时刻更早）。
    #[must_use]
    pub fn out_of_order(&self) -> Vec<(usize, usize)> {
        self.adjacent_where(|left, right| {
            timestamp_order(&left.observed_at, &right.observed_at)
                == Some(core::cmp::Ordering::Greater)
        })
    }

    fn adjacent_where(
        &self,
        mut keep: impl FnMut(&ThreadPoolSnapshot, &ThreadPoolSnapshot) -> bool,
    ) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for index in 0..self.snapshots.len().saturating_sub(1) {
            if keep(&self.snapshots[index], &self.snapshots[index + 1]) {
                out.push((index, index + 1));
            }
        }
        out
    }

    /// 观测窗口（首尾时刻之差）；不可比时 `None`，**不补 0**。
    ///
    /// 只有一份快照时也返回 `None`：那不是一个「零长的窗口」而是一个时刻。
    /// 返 `Some(0)` 会让 [`PoolExhaustionEvidence::may_diagnose`] 的窗口条件
    /// 被单点采样误判为已满足，而 §15.2 对「任务无法及时开始」的定义需要一个跨时间窗口。
    #[must_use]
    pub fn observation_window(&self) -> Option<Duration> {
        if self.snapshots.len() < 2 {
            return None;
        }
        let (Some(first), Some(last)) = (self.snapshots.first(), self.snapshots.last()) else {
            return None;
        };
        crate::lifecycle::window_between(&first.observed_at, &last.observed_at)
    }

    /// 某字段的相邻对方向序列。
    fn field_directions(&self, field: impl Fn(&ThreadPool) -> &Presence<u64>) -> Vec<Direction> {
        self.snapshots
            .windows(2)
            .map(|pair| direction_between(field(&pair[0].pool), field(&pair[1].pool)))
            .collect()
    }

    /// 多对方向的聚合：任何一对不可判、或相邻结论不一致，整体就是不可判。
    fn aggregate(directions: &[Direction]) -> Direction {
        let Some((first, rest)) = directions.split_first() else {
            return Direction::Indeterminate;
        };
        if !first.is_comparable() {
            return Direction::Indeterminate;
        }
        if rest.iter().all(|direction| direction == first) {
            *first
        } else {
            Direction::Indeterminate
        }
    }

    /// 逐对方向（保留细节，供报告说明「先升后降」这种非单调情形）。
    #[must_use]
    pub fn queue_directions(&self) -> Vec<Direction> {
        self.field_directions(|pool| &pool.queue_size)
    }

    /// 队列长度趋势（聚合逐对方向）。
    #[must_use]
    pub fn queue_direction(&self) -> Direction {
        Self::aggregate(&self.queue_directions())
    }

    /// 活跃线程数趋势。
    #[must_use]
    pub fn active_direction(&self) -> Direction {
        Self::aggregate(&self.field_directions(|pool| &pool.active_count))
    }

    /// 当前线程数趋势。
    #[must_use]
    pub fn current_size_direction(&self) -> Direction {
        Self::aggregate(&self.field_directions(|pool| &pool.current_size))
    }

    /// 拒绝计数的增量。
    #[must_use]
    pub fn rejected_delta(&self) -> CounterDelta {
        self.counter_delta(|pool| &pool.rejected_task_count)
    }

    /// 已完成任务计数的增量。
    #[must_use]
    pub fn completed_delta(&self) -> CounterDelta {
        self.counter_delta(|pool| &pool.completed_task_count)
    }

    fn counter_delta(&self, field: impl Fn(&ThreadPool) -> &Presence<u64>) -> CounterDelta {
        // 一份快照的 first 与 last 是同一条，求差得到 0——那会被读成「两次采样之间
        // 没发生拒绝」，而单点采样根本给不出「之间」。与 observation_window 同一纪律。
        if self.snapshots.len() < 2 {
            return CounterDelta::Indeterminate;
        }
        let (Some(first), Some(last)) = (self.snapshots.first(), self.snapshots.last()) else {
            return CounterDelta::Indeterminate;
        };
        match (
            field(&first.pool).value().copied(),
            field(&last.pool).value().copied(),
        ) {
            (Some(before), Some(after)) if after >= before => CounterDelta::Delta(after - before),
            (Some(_), Some(_)) => CounterDelta::Reset,
            _ => CounterDelta::Indeterminate,
        }
    }

    /// 最新快照里尚未采到的 §11.1 数值字段数（0 才可能是「完整池画像」）。
    #[must_use]
    pub fn absent_field_count(&self) -> usize {
        self.latest()
            .map_or(ThreadPool::NUMERIC_FIELDS, |snapshot| {
                snapshot.pool.absent_field_count()
            })
    }

    /// 拒绝风险是否可作为报告项：只有「有界队列 + 活跃达上限 + 队列在增长」三者齐备。
    ///
    /// 无界队列的积压不构成拒绝风险（§7.3 第 2 行），因此 [`Self::queue_bound`] 为
    /// `Unbounded` 时本方法必须为 `false`。
    #[must_use]
    pub fn rejection_risk_is_reportable(&self) -> bool {
        let Some(latest) = self.latest() else {
            return false;
        };
        latest.queue_bound == QueueBound::Bounded
            && latest.is_at_maximum_capacity()
            && self.queue_direction() == Direction::Rising
    }

    /// 「无界队列积压」能否被当成拒绝前兆（§11.5 第 1 条：**不能**）。
    #[must_use]
    pub fn unbounded_backlog_is_not_rejection_risk(&self) -> bool {
        let Some(latest) = self.latest() else {
            return true;
        };
        latest.queue_bound != QueueBound::Bounded || !self.rejection_risk_is_reportable()
    }

    /// 最新快照的队列容量语义。
    #[must_use]
    pub fn queue_bound(&self) -> Option<QueueBound> {
        self.latest().map(|snapshot| snapshot.queue_bound)
    }

    /// 单份快照能否给出趋势（不能：至少两份，且时间必须可比）。
    #[must_use]
    pub fn trend_is_available(&self) -> bool {
        self.snapshots.len() >= 2
            && self.validate().is_ok()
            && self.uncomparable_pairs().is_empty()
            && self.out_of_order().is_empty()
    }

    /// 饱和度判定（§7.3 三形态）。
    #[must_use]
    pub fn saturation(
        &self,
        census: Option<&ThreadStateCensus>,
        external: &ExternalEvidence,
    ) -> SaturationVerdict {
        let mut reasons: Vec<String> = Vec::new();
        let mut hits: Vec<SaturationShape> = Vec::new();
        let Some(latest) = self.latest() else {
            return SaturationVerdict::ObservationOnly(vec![
                "没有任何线程池快照，容量与排队均无从判定".to_string(),
            ]);
        };
        let at_maximum = latest.is_at_maximum_capacity();
        let queue = self.queue_direction();
        if at_maximum && queue == Direction::Rising {
            hits.push(SaturationShape::CapacityShortfall);
        } else {
            reasons.push(format!(
                "容量不足判据未满足：活跃达上限={at_maximum}，队列趋势={}",
                queue.describe()
            ));
        }
        if !at_maximum && external.task_execution_duration == Some(true) {
            hits.push(SaturationShape::SlowTaskExecution);
        } else if external.task_execution_duration.is_none() {
            reasons.push("没有单任务执行时长证据，无法判定「任务执行缓慢」形态".to_string());
        }
        if external.downstream_resource_wait == Some(true) {
            let parked_observed = census.is_some_and(any_parked_observed);
            if parked_observed {
                hits.push(SaturationShape::DownstreamResourceWait);
            } else {
                reasons.push(
                    "下游等待已被判定成立，但状态分布里没有 WAITING/TIMED_WAITING 观测可佐证"
                        .to_string(),
                );
            }
        } else if external.downstream_resource_wait.is_none() {
            reasons.push(
                "缺少「worker 停在非锁资源」的显式判定，下游等待形态不予推断（规范未给数量阈值）"
                    .to_string(),
            );
        }
        match hits.len() {
            0 => {
                reasons.push("三形态均无充分证据：本次只输出观察".to_string());
                SaturationVerdict::ObservationOnly(reasons)
            }
            1 => SaturationVerdict::Determined(hits[0]),
            _ => SaturationVerdict::Ambiguous(hits),
        }
    }

    /// 组装 §15.2 的耗尽证据容器：登记能拿到依据的诊断轴与观测窗口。
    ///
    /// `evidence` 由调用方提供（见模块头「证据引用不在本层伪造」）。因此仅有
    /// JMX 计数时 [`PoolExhaustionEvidence::may_diagnose`] 必然为 `false`，
    /// 这与 §12.2「少于三项依据只输出观察」是同一件事的两个侧面。
    ///
    /// 没有快照时返回 `None`：§15.2 的第一列是 `pool_id`，无池身份就构造不出
    /// 一条合法记录，拿零值顶位会造成一条「什么都没观测却说观察到了」的行。
    #[must_use]
    pub fn exhaustion_evidence(
        &self,
        census: Option<&ThreadStateCensus>,
        external: &ExternalEvidence,
        evidence: &[EvidenceRef],
    ) -> Option<PoolExhaustionEvidence> {
        let latest = self.latest()?;
        let mut evidence_item = PoolExhaustionEvidence::from_snapshot(latest);
        evidence_item.observation_window = self.observation_window();
        evidence_item.evidence = evidence.to_vec();
        if latest.pool.active_count.value().is_some() {
            evidence_item.record_axis(DiagnosticAxis::ActiveWorker);
        }
        if latest.pool.rejected_task_count.value().is_some() {
            evidence_item.record_axis(DiagnosticAxis::RejectionCount);
        }
        if census.is_some() {
            evidence_item.record_axis(DiagnosticAxis::WorkerThreadState);
        }
        if external.queue_wait_duration.is_some() {
            evidence_item.record_axis(DiagnosticAxis::QueueWaitDuration);
        }
        if external.task_execution_duration.is_some() {
            evidence_item.record_axis(DiagnosticAxis::TaskExecutionDuration);
        }
        if external.downstream_resource_wait.is_some() || external.scheduling_shortfall.is_some() {
            evidence_item.record_axis(DiagnosticAxis::DownstreamWaitBehavior);
        }
        Some(evidence_item)
    }

    /// 逐项核对 §15.1 的五个饥饿原因（§12.2 要求逐项给出，缺一项即清单不完整）。
    ///
    /// 没有证据的一项落 [`CauseVerdict::EvidenceInsufficient`]，**不落**
    /// `NotEstablished`：后者是「有反证」，写进报告就是把「没查」说成「不是」。
    #[must_use]
    pub fn assess_starvation(
        &self,
        thread_id: Option<jpa_domain::ids::ThreadId>,
        census: Option<&ThreadStateCensus>,
        external: &ExternalEvidence,
        contention_refs: Vec<EvidenceRef>,
    ) -> StarvationAssessment {
        let latest = self.latest();
        let parked = census.map(any_parked_observed).unwrap_or(false);
        let verdict_for = |cause: StarvationCause| -> (CauseVerdict, String) {
            match cause {
                StarvationCause::PoolWorkersFullyOccupied => match latest {
                    None => (
                        CauseVerdict::EvidenceInsufficient,
                        "没有池快照，活跃/上限无从判定".to_string(),
                    ),
                    Some(snapshot) => match (
                        snapshot.pool.active_count.value().copied(),
                        snapshot.pool.maximum_size.value().copied(),
                    ) {
                        (Some(active), Some(maximum)) => {
                            let occupied = maximum > 0 && active >= maximum;
                            (
                                if occupied {
                                    CauseVerdict::Established
                                } else {
                                    CauseVerdict::NotEstablished
                                },
                                format!("active_count={active}，maximum_size={maximum}"),
                            )
                        }
                        _ => (
                            CauseVerdict::EvidenceInsufficient,
                            "active_count 或 maximum_size 未采到（ABSENT 不等于 0）".to_string(),
                        ),
                    },
                },
                StarvationCause::ProlongedLockContention => match external.lock_contention {
                    None => (
                        CauseVerdict::EvidenceInsufficient,
                        "没有锁竞争证据；§12.3 禁止仅凭状态分布断定锁竞争".to_string(),
                    ),
                    Some(given) => (
                        if given {
                            CauseVerdict::Established
                        } else {
                            CauseVerdict::NotEstablished
                        },
                        format!("锁竞争证据 {} 条", contention_refs.len()),
                    ),
                },
                StarvationCause::DownstreamResourceWait => {
                    match external.downstream_resource_wait {
                        None => (
                            CauseVerdict::EvidenceInsufficient,
                            "规范未给「大量」的阈值，需要调用方显式判定".to_string(),
                        ),
                        Some(given) => (
                            if given {
                                CauseVerdict::Established
                            } else {
                                CauseVerdict::NotEstablished
                            },
                            format!("状态分布里 WAITING/TIMED_WAITING 观测存在={parked}"),
                        ),
                    }
                }
                StarvationCause::HighPriorityOccupancy => match external.high_priority_occupancy {
                    None => (
                        CauseVerdict::EvidenceInsufficient,
                        "没有优先级维度证据".to_string(),
                    ),
                    Some(given) => (
                        if given {
                            CauseVerdict::Established
                        } else {
                            CauseVerdict::NotEstablished
                        },
                        "优先级占用由调用方判定".to_string(),
                    ),
                },
                StarvationCause::SchedulingShortfall => match external.scheduling_shortfall {
                    None => (
                        CauseVerdict::EvidenceInsufficient,
                        "没有 CPU 饱和/容器限流等调度证据".to_string(),
                    ),
                    Some(given) => (
                        if given {
                            CauseVerdict::Established
                        } else {
                            CauseVerdict::NotEstablished
                        },
                        "调度资源不足由调用方判定".to_string(),
                    ),
                },
            }
        };
        let causes = StarvationCause::ALL
            .iter()
            .map(|cause| {
                let (verdict, basis) = verdict_for(*cause);
                StarvationCauseAssessment {
                    cause: *cause,
                    verdict,
                    basis,
                }
            })
            .collect();
        StarvationAssessment {
            thread_id,
            pool_id: latest.map(|snapshot| snapshot.pool.id),
            causes,
            state_census: census.cloned(),
            contention_refs,
            schema_version: jpa_domain::schema_version(),
        }
    }
}

/// 只有线程维度证据时的置信度上限（§7.4）。
///
/// 直接取 [`PoolReuseConstraint::CEILING`]，不在分析层再写一遍 `Medium`：GD-P25
/// 那类「线程池复用跨请求」的负样本要求 CLI、报告、分析三处给出同一个上限。
#[must_use]
pub fn thread_only_evidence_ceiling() -> ConfidenceLevel {
    PoolReuseConstraint::CEILING
}

/// 池复用反证的原文措辞（§7.4 要求随结论输出，不得改写）。
#[must_use]
pub fn pool_reuse_counter_evidence() -> &'static str {
    PoolReuseConstraint::counter_evidence_wording()
}

/// 线程维度证据能否支撑高于上限的置信度（恒 `false`）。
#[must_use]
pub fn thread_only_evidence_may_exceed_ceiling() -> bool {
    PoolReuseConstraint::allows_exceeding_ceiling()
}

/// 线程身份本身能否当一个请求上下文（§7.4：**不能**）。
///
/// 线程池的 worker 是**复用**资源：GD-P25 的 C3 负样本里同一个 `biz-pool-0`
/// 先后服务 `trace_a` 与 `trace_b` 共 6 个 Span。拿「Span 落在这个线程上」当
/// 「Span 属于这个请求」，下一次复用就会把两个请求粘在一起。真正的绑定只能来
/// 自显式上下文（OTel Context / `ForkJoinPool` 任务包裹等）。
#[must_use]
pub const fn thread_identity_may_bind_a_request_context() -> bool {
    false
}

/// 一次归属结论可发布的置信度上限（§7.4）。
///
/// 有显式上下文时不受本约束封顶（返回 [`ConfidenceLevel::High`]，上限仍由证据
/// 质本身决定）；没有时一律 [`PoolReuseConstraint::CEILING`]。**不提供调用方
/// 可自行传入覆盖值的变体**——一旦能覆盖，上限就只是建议而不是约束。
#[must_use]
pub fn attribution_ceiling(has_explicit_context: bool) -> ConfidenceLevel {
    if has_explicit_context {
        ConfidenceLevel::High
    } else {
        PoolReuseConstraint::CEILING
    }
}

/// 三件事能否互相冒充（§12.1：**不得**）。
#[must_use]
pub fn phenomenon_implies_another(
    left: PerformancePhenomenon,
    right: PerformancePhenomenon,
) -> bool {
    left.implies(right)
}

/// 池类型的归一化标签。
///
/// **不引入封闭枚举**：§11.1 只给了 `pool_type` 这个属性名，没给取值域，凭空造
/// `ThreadPoolType` 就是把我自己想的清单当成规范。这里只做**无损**的文本规范化
/// （去首尾空白、去 `0x…` 运行时标识尾巴、去泛型实参），原文一律保留在
/// [`PoolTypeLabel::raw`]，`JDK 25` 新增的池类型不会被退化成 `Unknown`。
#[must_use]
pub fn normalize_pool_type(raw: &str) -> PoolTypeLabel<'_> {
    let trimmed = raw.trim();
    let without_suffix = trimmed
        .split('@')
        .next()
        .unwrap_or(trimmed)
        .split('<')
        .next()
        .unwrap_or(trimmed)
        .trim();
    let bare = without_suffix.rsplit('.').next().unwrap_or(without_suffix);
    PoolTypeLabel {
        raw: trimmed,
        normalized: bare.to_string(),
    }
}

/// 池类型的归一化结果（原文 + 可比较标签）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolTypeLabel<'a> {
    /// 采集到的原文
    pub raw: &'a str,
    /// 用于跨来源对齐的标签（无信息丢失，只有格式差异被抹平）
    pub normalized: String,
}

/// 已知池命名模式表（**M1 痛点 8**，JPA-04-007 §7.1 的「按名分组」线索）。
///
/// 通配语法只认两个记号，**刻意不做正则**（可审计：每条都能被用例逐条打，见
/// [`tests`](mod@self) 里的表自反用例）：
///
/// | 记号 | 含义 |
/// |---|---|
/// | `*` | 任意一段字符（可为空），**非贪婪取最左** |
/// | `#` | 一段非空 ASCII 数字 |
///
/// 模式一律**锚定线程名开头**（这是前缀表而不是搜索表）。计划原文写的
/// `pool-N-thread-` 在这里落成 `pool-#-thread-`：`N` 是 JDK 源码里的序号占位
/// 而不是字面量，本表不引入第三种记号去猜字母含义。
///
/// **后七条来自 41 号现场**（两个服务各两份 dump，共 1 123 条线程，旧三级口径
/// 只能给其中 344 条分出组，其余 779 条全落 `(ungrouped)`）：TongWeb 同时跑 NIO 与
/// NIO2 两套 connector，旧表只写了 `http-nio2-*-exec-`，于是一整排
/// `http-nio-…-exec-#` 全部落 `(ungrouped)`；Nacos 客户端的线程名是
/// `com.alibaba.nacos.…` 与 `Nacos-…` 两种写法；Netty 3 的 worker 叫
/// `New I/O worker N`（空格分隔序号，不在原来的分隔符集里）。本表只拆
/// **名字形状**，不判断它是不是一个线程池：`Thread-#`、`Gang worker#`（GC 内部线程）
/// 故意不收，宁可留在 `(ungrouped)` 也不能把 JVM 内部线程说成一个池。
pub const KNOWN_POOL_PREFIXES: &[&str] = &[
    "http-nio2-*-exec-",
    "lettuce-*",
    "HikariPool-*",
    "ForkJoinPool.commonPool-worker-",
    "pool-#-thread-",
    "http-nio-*-exec-",
    "http-nio-*-ClientPoller-",
    "com.alibaba.nacos.*",
    "Nacos-*",
    "New I/O *",
    "grpc-default-executor-",
    "SimplePauseDetectorThread_",
];

/// 一条线程名按表命中的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolKeyMatch<'a> {
    /// 命中的模式原文（披露口径用：说明这个键是按哪条模式切的）
    pub pattern: &'a str,
    /// 池键 = 模式消费掉的那段名字去掉尾巴序号
    pub key: &'a str,
}

/// 池键提取（M1）：先按 [`KNOWN_POOL_PREFIXES`] 匹配，未命中再试 `extra`。
///
/// 返回 `None` 表示表里一条都没命中——**由调用方决定**退回通用切分还是报未分组
/// （`jpa-application` 的 `pool_key` 走前者）。本层不做「猜一个池名」这种事：
/// 池成员关系的正牌来源是 JMX `ThreadPoolMXBean`，从名字切只能当观测线索。
#[must_use]
pub fn classify_pool<'a>(name: &'a str, extra: &[&'a str]) -> Option<PoolKeyMatch<'a>> {
    KNOWN_POOL_PREFIXES
        .iter()
        .copied()
        .chain(extra.iter().copied())
        .find_map(|pattern| {
            let consumed = pattern_consumed_len(pattern, name)?;
            let key = trim_index_tail(name.get(..consumed)?);
            (!key.is_empty()).then_some(PoolKeyMatch { pattern, key })
        })
}

/// 模式的一个片段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    /// 字面量（必须**紧贴**当前位置命中）
    Text(&'a str),
    /// `*`
    Any,
    /// `#`
    Digits,
}

/// 拆模式：空的字面量段丢弃（`a**b` 与 `a*b` 等价）。
fn tokenize(pattern: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut last = 0usize;
    for (index, mark) in pattern.char_indices() {
        if mark != '*' && mark != '#' {
            continue;
        }
        if index > last {
            out.push(Token::Text(&pattern[last..index]));
        }
        out.push(if mark == '*' {
            Token::Any
        } else {
            Token::Digits
        });
        last = index + mark.len_utf8();
    }
    if last < pattern.len() {
        out.push(Token::Text(&pattern[last..]));
    }
    out
}

/// 模式在线程名里消费到的字节位置；`None` = 不匹配。
///
/// `*` 吞到**下一个字面量出现处**（最左），因此表里不写「`*` 后还跟通配」这类
/// 需要回溯的形态；写出来也只是变慢，不会误命中别的名。
fn pattern_consumed_len(pattern: &str, name: &str) -> Option<usize> {
    let tokens = tokenize(pattern);
    let bytes = name.as_bytes();
    let mut cursor = 0usize;
    let mut index = 0usize;
    while index < tokens.len() {
        match tokens[index] {
            Token::Text(literal) => {
                if !name.get(cursor..)?.starts_with(literal) {
                    return None;
                }
                cursor += literal.len();
            }
            Token::Digits => {
                let start = cursor;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                if cursor == start {
                    return None;
                }
            }
            Token::Any => {
                let tail = name.get(cursor..)?;
                // 吞到下一个字面量开始处；后面没字面量了就吞到名字结尾
                let mut advance = tail.len();
                for token in &tokens[index + 1..] {
                    if let Token::Text(literal) = token {
                        if !literal.is_empty() {
                            advance = tail.find(literal)?;
                        }
                        break;
                    }
                }
                cursor += advance;
            }
        }
        index += 1;
    }
    Some(cursor)
}

/// 去掉尾巴上的分隔符与**最多一段**序号。
///
/// 只剥一段：`lettuce-nioEventLoop-4-1` → `lettuce-nioEventLoop-4`，继续剥会得到
/// `lettuce-nioEventLoop`，那把不同 event loop 组并成了一个池。
///
/// 分隔符集含空格与点（**D-现场 41**）：`New I/O worker 33`（Netty 3）与
/// `com.alibaba.nacos.client.identify.watcher.0` 都把序号接在空格/点后面，只认
/// `-` `_` 时整个名字会当成一个池键，33 条 worker 就散成 33 行。
/// 加入这两符不影响已有条目：`HikariPool-1 connection adder` 的尾段 `adder`
/// 不是数字，仍原样保留（本文件末的 `pool_keys_drop_the_worker_index_but_keep_the_pool_identity`
/// 钉着这一条）。
fn trim_index_tail(mut key: &str) -> &str {
    key = key.trim_end_matches(['-', '_', ' ', '.']);
    if let Some((head, tail)) = key.rsplit_once(['-', '_', ' ', '.']) {
        if !head.is_empty() && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return head;
        }
    }
    key
}

/// 相邻时刻的可比性结论。`None` 表示算不出（跨时钟域或未归一化）。
fn timestamp_order(left: &Timestamp, right: &Timestamp) -> Option<core::cmp::Ordering> {
    let (Some(a), Some(b)) = (left.normalized_nanos(), right.normalized_nanos()) else {
        return None;
    };
    Some(a.cmp(&b))
}

/// 两端计数的方向；任一端 ABSENT 即不可判。
fn direction_between(left: &Presence<u64>, right: &Presence<u64>) -> Direction {
    let (Some(before), Some(after)) = (left.value().copied(), right.value().copied()) else {
        return Direction::Indeterminate;
    };
    match before.cmp(&after) {
        core::cmp::Ordering::Less => Direction::Rising,
        core::cmp::Ordering::Greater => Direction::Falling,
        core::cmp::Ordering::Equal => Direction::Flat,
    }
}

/// 状态分布里是否有「被 JVM 挂起」的观测（`WAITING`/`TIMED_WAITING`/`BLOCKED`）。
///
/// 只回答「有没有观测到」，不回答「有多少」——后者需要规范未提供的阈值。
fn any_parked_observed(census: &ThreadStateCensus) -> bool {
    [
        JavaThreadState::Waiting,
        JavaThreadState::TimedWaiting,
        JavaThreadState::Blocked,
    ]
    .iter()
    .filter_map(|state| census.count_of(*state))
    .sum::<u64>()
        > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::lock::CollectionCompleteness;
    use jpa_domain::quality::AbsentReason;
    use jpa_domain::thread::QueueBound;
    use jpa_kernel::Uuid;

    fn pool_id(seed: u64) -> jpa_domain::ids::ThreadPoolId {
        jpa_domain::ids::ThreadPoolId::from_uuid(Uuid::from_u128(u128::from(seed) << 16 | 0x706f))
    }

    fn millis(value: i64) -> Timestamp {
        Timestamp::from_unix_millis(value)
    }

    fn ms(value: i64) -> Duration {
        Duration::from_nanos(value * 1_000_000)
    }

    fn measured(value: u64) -> Presence<u64> {
        Presence::measured(value)
    }

    fn absent() -> Presence<u64> {
        Presence::absent(AbsentReason::CapabilityMissing)
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot(
        at: i64,
        pool: jpa_domain::ids::ThreadPoolId,
        active: Presence<u64>,
        maximum: Presence<u64>,
        queue: Presence<u64>,
        rejected: Presence<u64>,
        completed: Presence<u64>,
        queue_bound: QueueBound,
    ) -> ThreadPoolSnapshot {
        ThreadPoolSnapshot {
            observation_id: format!("pool-obs-{at}"),
            pool: ThreadPool {
                id: pool,
                pool_name: Some("biz-pool".to_string()),
                pool_type: Some("java.util.concurrent.ThreadPoolExecutor@7a1".to_string()),
                runtime_id: Some("7a1".to_string()),
                core_size: measured(4),
                maximum_size: maximum,
                current_size: measured(8),
                active_count: active,
                queue_size: queue,
                completed_task_count: completed,
                rejected_task_count: rejected,
                schema_version: jpa_domain::schema_version(),
            },
            observed_at: millis(at),
            queue_bound,
            source_id: None,
            completeness: CollectionCompleteness::Partial,
            schema_version: jpa_domain::schema_version(),
        }
    }

    fn trend(snapshots: Vec<ThreadPoolSnapshot>) -> PoolTrend {
        PoolTrend::new(snapshots)
    }

    #[test]
    fn a_growth_of_queue_at_maximum_is_a_capacity_shortfall() {
        let id = pool_id(1);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(8),
                measured(8),
                measured(10),
                measured(0),
                measured(100),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                id,
                measured(8),
                measured(8),
                measured(50),
                measured(0),
                measured(120),
                QueueBound::Bounded,
            ),
        ]);
        assert!(series.trend_is_available());
        assert_eq!(series.queue_direction(), Direction::Rising);
        assert_eq!(
            series.saturation(None, &ExternalEvidence::default()),
            SaturationVerdict::Determined(SaturationShape::CapacityShortfall)
        );
        assert!(series.rejection_risk_is_reportable());
    }

    #[test]
    fn an_unbounded_backlog_is_never_reported_as_rejection_risk() {
        // §11.5 第 1 条：积压不等于阻塞/拒绝前兆。同一组数字换个队列语义结论就变。
        let id = pool_id(2);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(8),
                measured(8),
                measured(10),
                measured(0),
                measured(100),
                QueueBound::Unbounded,
            ),
            snapshot(
                2_000,
                id,
                measured(8),
                measured(8),
                measured(50),
                measured(0),
                measured(120),
                QueueBound::Unbounded,
            ),
        ]);
        assert!(
            !series.rejection_risk_is_reportable(),
            "无界队列增长不构成拒绝风险"
        );
        assert!(series.unbounded_backlog_is_not_rejection_risk());
        let latest = series.latest().expect("两份快照");
        assert!(
            !latest.size_at_maximum_alone_proves_exhaustion()
                && !latest.backlog_alone_proves_blocking(),
            "两条恒假禁令必须仍然恒假"
        );
    }

    #[test]
    fn an_absent_counter_is_indeterminate_not_zero() {
        let id = pool_id(3);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(4),
                measured(8),
                absent(),
                measured(0),
                measured(10),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                id,
                measured(6),
                measured(8),
                absent(),
                measured(0),
                measured(20),
                QueueBound::Bounded,
            ),
        ]);
        assert_eq!(series.queue_direction(), Direction::Indeterminate);
        assert_eq!(
            series.active_direction(),
            Direction::Rising,
            "其他字段仍可读"
        );
        assert!(
            !series
                .saturation(None, &ExternalEvidence::default())
                .may_be_reported_as_a_shape(),
            "队列读不到时不得猜出容量不足"
        );
        assert_eq!(series.absent_field_count(), 1, "只有 queue_size 缺");
    }

    #[test]
    fn saturation_without_any_threshold_guessing_stays_an_observation() {
        let id = pool_id(4);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(2),
                measured(8),
                measured(0),
                measured(0),
                measured(10),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                id,
                measured(3),
                measured(8),
                measured(0),
                measured(0),
                measured(20),
                QueueBound::Bounded,
            ),
        ]);
        let verdict = series.saturation(None, &ExternalEvidence::default());
        assert!(
            !verdict.may_be_reported_as_a_shape(),
            "活跃未满、队列没增长、没有外部证据 ⇒ 只能输出观察"
        );
        assert!(verdict.shapes().is_empty());
        let SaturationVerdict::ObservationOnly(reasons) = verdict else {
            panic!("预期只输出观察：{verdict:?}");
        };
        assert!(
            reasons.iter().any(|reason| reason.contains("阈值")),
            "降级必须说明缺什么：{reasons:?}"
        );
    }

    #[test]
    fn two_shapes_at_once_are_reported_as_ambiguous_not_picked() {
        let id = pool_id(5);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(8),
                measured(8),
                measured(10),
                measured(0),
                measured(100),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                id,
                measured(8),
                measured(8),
                measured(50),
                measured(0),
                measured(120),
                QueueBound::Bounded,
            ),
        ]);
        let external = ExternalEvidence {
            task_execution_duration: Some(true),
            downstream_resource_wait: Some(true),
            ..ExternalEvidence::default()
        };
        let census = census_with(1_000, &[(JavaThreadState::Waiting, 6)]);
        let verdict = series.saturation(Some(&census), &external);
        // 容量不足命中；「任务执行缓慢」要求 active 未满 ⇒ 不命中；下游等待命中。
        assert_eq!(
            verdict,
            SaturationVerdict::Ambiguous(vec![
                SaturationShape::CapacityShortfall,
                SaturationShape::DownstreamResourceWait
            ])
        );
        assert!(!verdict.may_be_reported_as_a_shape());
    }

    fn census_with(at: i64, entries: &[(JavaThreadState, u64)]) -> ThreadStateCensus {
        ThreadStateCensus {
            observed_at: millis(at),
            entries: entries.to_vec(),
            total_threads: measured(10),
            source_id: None,
            completeness: CollectionCompleteness::Complete,
            schema_version: jpa_domain::schema_version(),
        }
    }

    #[test]
    fn counters_that_move_backwards_are_a_reset_not_a_negative() {
        let id = pool_id(6);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(4),
                measured(8),
                measured(0),
                measured(30),
                measured(100),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                id,
                measured(4),
                measured(8),
                measured(0),
                measured(3),
                measured(20),
                QueueBound::Bounded,
            ),
        ]);
        assert_eq!(series.rejected_delta(), CounterDelta::Reset);
        assert_eq!(series.completed_delta(), CounterDelta::Reset);
        assert_eq!(
            series.rejected_delta().value(),
            None,
            "回退的计数器不得给出差值"
        );
    }

    #[test]
    fn mixed_pool_series_is_refused() {
        let series = trend(vec![
            snapshot(
                1_000,
                pool_id(7),
                measured(4),
                measured(8),
                measured(0),
                measured(0),
                measured(0),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                pool_id(8),
                measured(4),
                measured(8),
                measured(0),
                measured(0),
                measured(0),
                QueueBound::Bounded,
            ),
        ]);
        assert_eq!(
            series.validate(),
            Err(TrendError::MixedPools { pool_count: 2 })
        );
        assert!(!series.trend_is_available());
    }

    #[test]
    fn reversed_timestamps_are_reported_not_silently_sorted() {
        let id = pool_id(9);
        let series = trend(vec![
            snapshot(
                2_000,
                id,
                measured(4),
                measured(8),
                measured(50),
                measured(0),
                measured(100),
                QueueBound::Bounded,
            ),
            snapshot(
                1_000,
                id,
                measured(4),
                measured(8),
                measured(10),
                measured(0),
                measured(80),
                QueueBound::Bounded,
            ),
        ]);
        assert_eq!(series.out_of_order(), vec![(0, 1)]);
        assert!(!series.trend_is_available(), "乱序序列不能当成趋势用");
    }

    #[test]
    fn pool_counts_alone_cannot_reach_a_diagnosis() {
        // §12.2：少于三项依据只输出观察；本层还不替调用方造 evidence 引用。
        let id = pool_id(10);
        let series = trend(vec![
            snapshot(
                1_000,
                id,
                measured(8),
                measured(8),
                measured(10),
                measured(1),
                measured(100),
                QueueBound::Bounded,
            ),
            snapshot(
                2_000,
                id,
                measured(8),
                measured(8),
                measured(50),
                measured(4),
                measured(120),
                QueueBound::Bounded,
            ),
        ]);
        let evidence = series
            .exhaustion_evidence(None, &ExternalEvidence::default(), &[])
            .expect("有快照就能组装证据容器");
        assert!(evidence.axes_are_unique());
        assert_eq!(evidence.axes.len(), 2, "只有活跃数与拒绝计数两项");
        assert_eq!(evidence.observation_window, Some(ms(1_000)));
        assert!(!evidence.may_diagnose());
        assert!(evidence.only_observation_is_producible());
        assert!(!evidence.is_derivable_from_capacity_only());

        let with_census = series
            .exhaustion_evidence(
                Some(&census_with(2_000, &[(JavaThreadState::Blocked, 3)])),
                &ExternalEvidence {
                    queue_wait_duration: Some(true),
                    ..ExternalEvidence::default()
                },
                &[],
            )
            .expect("同上");
        assert_eq!(with_census.axes.len(), 4);
        assert!(
            !with_census.may_diagnose(),
            "轴数够了但没有证据引用，仍不得出诊断"
        );
    }

    /// 零份快照：五项全是证据不足，一项都不「成立」。
    #[test]
    fn starvation_census_covers_every_cause_with_three_state_verdicts() {
        let series = trend(Vec::new());
        let assessment =
            series.assess_starvation(None, None, &ExternalEvidence::default(), Vec::new());
        assert!(
            assessment.covers_every_cause(),
            "§12.2 要求逐项核对五个原因"
        );
        assert_eq!(
            assessment.insufficient_cause_count(),
            5,
            "什么都没给时五项都是证据不足"
        );
        assert!(
            !assessment.names_an_established_cause(),
            "「没查」不得写成「成立」"
        );
        assert!(assessment.contention_cause_is_properly_evidenced());
        assert_eq!(assessment.pool_id, None, "没有快照时不能给评估挂一个池标识");
    }

    /// 计数齐备时 `PoolWorkersFullyOccupied` 判 Established——这是三态里
    /// 「有证据且成立」的那一极，必须真的能到达，否则三态只是两态。
    #[test]
    fn measured_counters_move_a_cause_out_of_the_insufficient_bucket() {
        let id = pool_id(13);
        let series = trend(vec![snapshot(
            1_000,
            id,
            measured(8),
            measured(8),
            measured(50),
            measured(4),
            measured(120),
            QueueBound::Bounded,
        )]);
        let assessment =
            series.assess_starvation(None, None, &ExternalEvidence::default(), Vec::new());
        assert_eq!(
            assessment.insufficient_cause_count(),
            4,
            "活跃/上限都测到了，池这一项不再属于证据不足"
        );
        assert!(assessment.names_an_established_cause());
        assert_eq!(assessment.pool_id, Some(id));
        let occupied = assessment
            .causes
            .iter()
            .find(|item| item.cause == StarvationCause::PoolWorkersFullyOccupied)
            .expect("covers_every_cause 已核对");
        assert_eq!(occupied.verdict, CauseVerdict::Established);
        assert!(
            occupied.basis.contains("active_count=8"),
            "结论要带上依据的实测值：{}",
            occupied.basis
        );
    }

    /// ABSENT 推不出「不成立」：计数没采到只能停在证据不足。
    #[test]
    fn an_absent_active_count_leaves_the_pool_cause_insufficient() {
        let id = pool_id(14);
        let series = trend(vec![snapshot(
            1_000,
            id,
            absent(),
            absent(),
            absent(),
            absent(),
            absent(),
            QueueBound::Unknown,
        )]);
        let assessment =
            series.assess_starvation(None, None, &ExternalEvidence::default(), Vec::new());
        let occupied = assessment
            .causes
            .iter()
            .find(|item| item.cause == StarvationCause::PoolWorkersFullyOccupied)
            .expect("covers_every_cause 已核对");
        assert_eq!(
            occupied.verdict,
            CauseVerdict::EvidenceInsufficient,
            "缺字段读 ABSENT，不得当成「活跃数没达上限」"
        );
        assert_eq!(assessment.insufficient_cause_count(), 5);
    }

    /// 声称锁竞争成立却没给证据引用 ⇒ 不合格（§12.3）。
    #[test]
    fn contention_cause_needs_an_evidence_reference_not_just_a_claim() {
        let series = trend(Vec::new());
        let external = ExternalEvidence {
            lock_contention: Some(true),
            high_priority_occupancy: Some(false),
            ..ExternalEvidence::default()
        };
        let assessed = series.assess_starvation(None, None, &external, Vec::new());
        assert_eq!(
            assessed.insufficient_cause_count(),
            3,
            "给了判定的两项不再是证据不足"
        );
        assert!(assessed.names_an_established_cause());
        assert!(
            !assessed.contention_cause_is_properly_evidenced(),
            "声称锁竞争成立却没给证据引用 ⇒ 不合格"
        );
    }

    #[test]
    fn thread_only_evidence_is_capped_by_the_spec_ceiling() {
        // GD-P25 的池复用负样本用的就是这同一份上限。
        assert_eq!(thread_only_evidence_ceiling(), ConfidenceLevel::Medium);
        assert!(!thread_only_evidence_may_exceed_ceiling());
        assert_eq!(
            pool_reuse_counter_evidence(),
            "线程池复用可能跨请求错误归属"
        );
        assert!(PoolReuseConstraint::prefer_explicit_context_over_thread_inference());
        for left in PerformancePhenomenon::ALL {
            for right in PerformancePhenomenon::ALL {
                assert!(
                    !phenomenon_implies_another(left, right),
                    "{left:?} 不得冒充 {right:?}"
                );
            }
        }
    }

    #[test]
    fn pool_type_normalization_keeps_the_original_text() {
        // 造枚举会把新池类型退化成 Unknown；这里只做无损格式归一。
        let label = normalize_pool_type("  java.util.concurrent.ThreadPoolExecutor@7a1 ");
        assert_eq!(label.normalized, "ThreadPoolExecutor");
        assert_eq!(label.raw, "java.util.concurrent.ThreadPoolExecutor@7a1");
        let generic =
            normalize_pool_type("java.util.concurrent.ScheduledThreadPoolExecutor$Worker");
        assert_eq!(generic.normalized, "ScheduledThreadPoolExecutor$Worker");
        let unknown = normalize_pool_type("com.acme.MyBrandNewPool");
        assert_eq!(
            unknown.normalized, "MyBrandNewPool",
            "未知类型必须原样可比，不退化成 Unknown"
        );
    }

    #[test]
    fn a_single_snapshot_gives_no_trend() {
        let id = pool_id(12);
        let series = trend(vec![snapshot(
            1_000,
            id,
            measured(8),
            measured(8),
            measured(50),
            measured(4),
            measured(120),
            QueueBound::Bounded,
        )]);
        assert!(!series.trend_is_available(), "一份快照给不出趋势");
        assert_eq!(series.observation_window(), None);
        assert_eq!(series.queue_direction(), Direction::Indeterminate);
        assert_eq!(series.rejected_delta(), CounterDelta::Indeterminate);
    }

    /// 表自反：每一条模式都得能命中一个用同一张模式拼出来的真实线程名。
    /// 模式写错（比如 `pool-N-thread-` 那种字面量 `N`）时这条直接指出是哪一条。
    #[test]
    fn every_known_pool_pattern_still_matches_a_realistic_thread_name() {
        let probe = [
            ("http-nio2-*-exec-", "http-nio2-8080-exec-12"),
            ("lettuce-*", "lettuce-nioEventLoop-4-1"),
            ("HikariPool-*", "HikariPool-1 housekeeper"),
            (
                "ForkJoinPool.commonPool-worker-",
                "ForkJoinPool.commonPool-worker-9",
            ),
            ("pool-#-thread-", "pool-3-thread-7"),
            ("http-nio-*-exec-", "http-nio-0.0.0.0-8089-exec-10"),
            (
                "http-nio-*-ClientPoller-",
                "http-nio-0.0.0.0-8089-ClientPoller-0",
            ),
            (
                "com.alibaba.nacos.*",
                "com.alibaba.nacos.client.naming.updater",
            ),
            ("Nacos-*", "Nacos-Watch-Task-Scheduler-1"),
            ("New I/O *", "New I/O worker 33"),
            ("grpc-default-executor-", "grpc-default-executor-0"),
            ("SimplePauseDetectorThread_", "SimplePauseDetectorThread_1"),
        ];
        assert_eq!(
            probe.len(),
            KNOWN_POOL_PREFIXES.len(),
            "表里多/少一条模式时这里必须同步"
        );
        for (pattern, name) in probe {
            assert!(KNOWN_POOL_PREFIXES.contains(&pattern), "{pattern} 不在表里");
            let hit = classify_pool(name, &[pattern])
                .unwrap_or_else(|| panic!("{name} 未命中 {pattern}"));
            assert!(!hit.key.is_empty(), "{name} 的池键为空");
            assert!(name.starts_with(hit.key), "{name} 的池键不是名字前缀");
        }
    }

    #[test]
    fn pool_keys_drop_the_worker_index_but_keep_the_pool_identity() {
        assert_eq!(
            classify_pool("http-nio2-8080-exec-12", &[]).map(|m| m.key),
            Some("http-nio2-8080-exec")
        );
        // 同池的不同 worker 必须并成一个键
        assert_eq!(
            classify_pool("http-nio2-8080-exec-7", &[]).map(|m| m.key),
            Some("http-nio2-8080-exec")
        );
        // 不同端口不并：那是两个 connector 池
        assert_ne!(
            classify_pool("http-nio2-9090-exec-1", &[]).map(|m| m.key),
            classify_pool("http-nio2-8080-exec-1", &[]).map(|m| m.key)
        );
        // 只剥一段序号，否则不同 event loop 组会被当成一个池
        assert_eq!(
            classify_pool("lettuce-nioEventLoop-4-1", &[]).map(|m| m.key),
            Some("lettuce-nioEventLoop-4")
        );
        assert_eq!(
            classify_pool("pool-3-thread-7", &[]).map(|m| m.key),
            Some("pool-3-thread")
        );
        assert_eq!(
            classify_pool("ForkJoinPool.commonPool-worker-9", &[]).map(|m| m.key),
            Some("ForkJoinPool.commonPool-worker")
        );
        // 尾字母不是序号就不剥
        assert_eq!(
            classify_pool("HikariPool-1 connection adder", &[]).map(|m| m.key),
            Some("HikariPool-1 connection adder")
        );
    }

    /// 41 号现场的四族（旧表一条都不认）。这里放的全是**现场真实名字**而不是编的
    /// 形状：四个快照共 1 123 条线程，旧三级口径只分得出 344 条，新表后降到 690 条。
    #[test]
    fn the_field_pool_families_from_case_41_group_as_pools() {
        let cases = [
            // TongWeb 同时跑两套 connector，旧表只有 nio2 那一行
            (
                "http-nio-0.0.0.0-8089-exec-10",
                "http-nio-0.0.0.0-8089-exec",
            ),
            ("http-nio-0.0.0.0-8089-exec-7", "http-nio-0.0.0.0-8089-exec"),
            (
                "http-nio-0.0.0.0-8089-ClientPoller-0",
                "http-nio-0.0.0.0-8089-ClientPoller",
            ),
            // nio2 仍走原来那条模式，不被新条目抢走
            (
                "http-nio2-0.0.0.0-8089-exec-12",
                "http-nio2-0.0.0.0-8089-exec",
            ),
            // Nacos 客户端的两种写法（现场最大的一族，51 条）
            (
                "com.alibaba.nacos.client.naming.updater",
                "com.alibaba.nacos.client.naming.updater",
            ),
            (
                "com.alibaba.nacos.client.identify.watcher.0",
                "com.alibaba.nacos.client.identify.watcher",
            ),
            ("Nacos-Watch-Task-Scheduler-1", "Nacos-Watch-Task-Scheduler"),
            // Netty 3：序号接在空格后面，旧分隔符集剔不掉
            ("New I/O worker 33", "New I/O worker"),
            ("New I/O worker 4", "New I/O worker"),
            ("New I/O boss 3", "New I/O boss"),
            ("grpc-default-executor-0", "grpc-default-executor"),
            ("SimplePauseDetectorThread_1", "SimplePauseDetectorThread"),
        ];
        for (name, key) in cases {
            assert_eq!(
                classify_pool(name, &[]).map(|m| m.key),
                Some(key),
                "{name} 的池键不是 {key}"
            );
        }
        // 反向：表外的名字不得被收。GC 内部线程与匿名线程不是线程池，
        // 把它们折成一个「池」就是把 JVM 自己的线程报成应用配错的池。
        for name in [
            "Gang worker0 (Parallel GC Threads)",
            "G1 Concurrent Refinement Thread#0",
            "C2 CompilerThread0",
            "Thread-7",
        ] {
            assert!(
                classify_pool(name, &[]).is_none(),
                "{name} 不是线程池，不该被表认成池"
            );
        }
    }

    #[test]
    fn a_name_outside_the_table_is_not_forced_into_a_pool_key() {
        for name in ["main", "DestroyJavaVM", "Signal Dispatcher"] {
            assert!(
                classify_pool(name, &[]).is_none(),
                "{name} 不该被猜成池成员"
            );
        }
        // 调用方补的模式走同一套语义，且只在内置表未命中时才轮到它
        let extra = ["tongweb-*-pool-"];
        assert_eq!(
            classify_pool("tongweb-thread-pool-3", &extra).map(|m| (m.pattern, m.key)),
            Some(("tongweb-*-pool-", "tongweb-thread-pool"))
        );
        assert_eq!(
            classify_pool("pool-3-thread-7", &["pool-*"]).map(|m| m.pattern),
            Some("pool-#-thread-"),
            "内置表优先，补充项不得悄悄改写既有键口径"
        );
    }
}
