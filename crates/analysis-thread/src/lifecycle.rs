//! 线程生命周期与状态迁移（**WP-P6-001**，JPA-04-007 §5~§7、JPA-02-006 §7）。
//!
//! 本模块做一件事：把「同一批线程在两个时刻的观测」折算成**事件流**，并且让每一条
//! 事件都能回答「这是看到的还是推出来的」。第二问是 JPA-02-006 §3.6 的原文要求
//! （观测与推断分离），也是本模块与「直接把 `Thread.state` 抄进表」的唯一区别。
//!
//! # 三条不可绕过的语义
//!
//! | 事实 | 落点 |
//! |---|---|
//! | 状态迁移在双快照之间**看不见过程**，只看得见两端 | [`TransitionKind::StateChanged`] 的 `quality` 恒为 [`QualityState::Inferred`] |
//! | 后一份快照里没有这个线程 ≠ 它结束了 | [`TransitionKind::Vanished`]，**不产出** `Terminated` 事件 |
//! | `RUNNABLE` 不蕴含正在消耗 CPU | [`state_implies_cpu_running`] 恒 `false`（与 domain 两处同名判定同一口径） |
//!
//! 第二条是最容易写错的一条。POC-11 的 `vthread_timing.rs` 把「快照里没有这个 tid」
//! 命名为 `Absent` 并写明「要么没创建，要么已结束，**两者不可区分**」——本模块沿用
//! 同一判定：只有实体自己带 `lifecycle_state == Terminated` 或 `termination_time`
//! 时才出 `Terminated`（此时是**观测**，不是推断）。
//!
//! # 为什么事件流是「差分」而不是「时间线」
//!
//! Thread Dump 给的是瞬时切片，不是事件源（JPA-02-006 §21.2 第 3 条：采样窗口 ≠
//! 生命周期）。因此 [`diff`] 的输入是两份 [`Snapshot`]，输出是「两端之差」，且
//! [`LifecycleReport::window`] 显式带出差分跨度——没有窗口的迁移数无法被下游判断
//! 是瞬时抖动还是持续状态。
//!
//! # 产出的事件可直接落 §17 的 `thread_lifecycle_event` 表
//!
//! [`LifecycleReport::to_events`] 把每条迁移翻成 domain 的
//! [`ThreadLifecycleEvent`]（§17 八列逐一对应）。这一层转换必须存在：Stage 1 建了
//! 那张表，若无人写就是「建了表但没人用」，比不建更容易被误读成已交付。

use jpa_domain::ids::ThreadId;
use jpa_domain::lock::CollectionCompleteness;
use jpa_domain::relation::CorrelationMethod;
use jpa_domain::thread::{
    JavaThreadState, Thread, ThreadLifecycleEvent, ThreadLifecycleEventType, ThreadLifecycleStage,
    ThreadRuntimeCounters,
};
use jpa_kernel::{Confidence, Duration, QualityState, Timestamp};

/// 推断类迁移的置信度取值（构造失败时**宁可低报**，回落到 `ZERO`）。
fn conf(value: f32) -> Confidence {
    Confidence::new(value).unwrap_or(Confidence::ZERO)
}

/// 一份线程快照（同一时刻对同一 JVM 的一组线程观测）。
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// 本次观测时刻
    pub observed_at: Timestamp,
    /// 快照内的线程实体
    pub threads: Vec<Thread>,
}

/// 一份快照的按名索引（**名字不唯一时必须能报出来**）。
#[derive(Debug)]
pub struct NameIndex<'a> {
    /// 名字 → 首个使用该名的线程实体
    pub by_name: std::collections::BTreeMap<&'a str, &'a Thread>,
    /// 被多于一个线程使用的名字
    pub ambiguous: std::collections::BTreeSet<&'a str>,
    /// 重复条目数（同名线程多出的份数）
    pub duplicate_entries: usize,
}

impl NameIndex<'_> {
    /// 取名字对应的线程。
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Thread> {
        self.by_name.get(name).copied()
    }

    /// 该名字是否歧义（同名多实例）。
    #[must_use]
    pub fn is_ambiguous(&self, name: &str) -> bool {
        self.ambiguous.contains(name)
    }
}

impl Snapshot {
    /// 按线程名建索引（名字可重复：JVM 允许同名线程）。
    ///
    /// 首次出现的实体入索引，但歧义名会同时记入 [`NameIndex::ambiguous`]——
    /// 差分阶段据此**拒绝配对**，而不是拿“碰巧第一个”当作同一个线程。
    #[must_use]
    pub fn index_by_name(&self) -> NameIndex<'_> {
        let mut index = NameIndex {
            by_name: std::collections::BTreeMap::new(),
            ambiguous: std::collections::BTreeSet::new(),
            duplicate_entries: 0,
        };
        for thread in &self.threads {
            let Some(name) = thread.thread_name.as_deref() else {
                continue;
            };
            if index.by_name.insert(name, thread).is_some() {
                index.ambiguous.insert(name);
                index.duplicate_entries += 1;
            }
        }
        index
    }
}

/// 一次差分检出的迁移种类。
///
/// 与 [`ThreadLifecycleEventType`] 不是一一对应，这是刻意的：`Appeared` 与
/// `Vanished` 是**观测现象**，它们到 `Created` / `Terminated` 的映射需要额外依据
/// （前者要看 `creation_time`，后者要看 `is_terminated()`），把两者合成一个枚举
/// 就等于在类型层面抹掉「现象」与「结论」的分界（§3.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TransitionKind {
    /// 两份快照都存在且状态不同
    StateChanged,
    /// 两份快照都存在且状态相同
    Unchanged,
    /// 只在后一份出现
    Appeared,
    /// 只在前一份出现
    Vanished,
    /// 实体自报已终止（后一份里仍出现但带终止标记）
    Terminated,
    /// 名字歧义（同名多实例）导致**不能配对**，因此不出迁移结论
    Ambiguous,
}

impl TransitionKind {
    /// 本类迁移是否需要推断（§3.6：需要推断的必须带方法与置信度）。
    #[must_use]
    pub const fn requires_inference(self) -> bool {
        !matches!(self, TransitionKind::Terminated)
    }
}

/// 一条状态迁移。
#[derive(Debug, Clone, PartialEq)]
pub struct StateTransition {
    /// 线程实体身份
    pub thread_id: ThreadId,
    /// 线程名（无名为 `None`，此时按身份引用）
    pub thread_name: Option<String>,
    /// 迁移种类
    pub kind: TransitionKind,
    /// 映射到 §7.2 的事件类型（`Unchanged` 不产出事件，见 `to_events`）
    pub event_type: ThreadLifecycleEventType,
    /// 前一份的观测状态
    pub from_state: Option<JavaThreadState>,
    /// 后一份的观测状态
    pub to_state: Option<JavaThreadState>,
    /// 前一份的生命周期阶段
    pub from_stage: ThreadLifecycleStage,
    /// 后一份的生命周期阶段
    pub to_stage: ThreadLifecycleStage,
    /// 事件时刻（取后一份的观测时刻）
    pub at: Timestamp,
    /// 关联方法（`IntervalOverlap` = 同名线程在两端各自出现，靠身份键对齐）
    pub method: CorrelationMethod,
    /// 置信度
    pub confidence: Confidence,
    /// 观测 / 推断
    pub quality: QualityState,
    /// 依据（人话版，报告直接引用）
    pub basis: String,
}

/// 一次双快照差分的完整输出。
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleReport {
    /// 全部迁移（按线程名定序，无名者按身份串）
    pub transitions: Vec<StateTransition>,
    /// 差分窗口（后减前）；取不到归一化纳秒时为 `None`，**不补 0**
    pub window: Option<Duration>,
    /// 前一份的线程数
    pub before_threads: usize,
    /// 后一份的线程数
    pub after_threads: usize,
    /// 同名线程出现在多处的份数（两份快照各自统计后相加）
    pub ambiguous_name_count: usize,
    /// 只有创建迹象、没有创建事实的线程数
    pub creation_unobserved: usize,
    /// 窗口起点前就存在的线程数（创建时间缺失 ⇒ §7.3 生命周期不完整）
    pub partial_at_start: usize,
}

impl LifecycleReport {
    /// 指定种类的迁移条数。
    #[must_use]
    pub fn count_of(&self, kind: TransitionKind) -> usize {
        self.transitions
            .iter()
            .filter(|item| item.kind == kind)
            .count()
    }

    /// 是否做到了「观测与推断分离」（§3.6 的机械形式）。
    ///
    /// 判据有两条：① 每条推断类迁移都必须写明关联方法且不得是 `Unknown`
    /// （方法缺失即无法复核）；② 观测类置信度不得高于推断类所允许的档位——
    /// 这里等价地检查「推断类不得带满置信度」。
    #[must_use]
    pub fn observation_and_inference_are_separated(&self) -> bool {
        self.transitions.iter().all(|item| {
            item.method != CorrelationMethod::Unknown
                && (!item.kind.requires_inference()
                    || (item.quality == QualityState::Inferred && item.confidence.value() < 1.0))
        })
    }

    /// 是否有「靠名字猜中同一个线程」的记录（同名多实例时必须为 0）。
    ///
    /// [`TransitionKind::Ambiguous`] 本身不配对，但它仍会带着一份 `from_state`
    /// 进入报告——这里确保它没有被当成一次真实迁移。
    #[must_use]
    pub fn ambiguous_transitions_are_unpaired(&self) -> bool {
        self.transitions
            .iter()
            .all(|item| item.kind != TransitionKind::Ambiguous || item.from_state.is_none())
    }

    /// 是否有「靠消失断定线程结束」的记录（JPA-02-006 §21.2 第 3 条：**必须为 0**）。
    #[must_use]
    pub fn absence_derived_termination_count(&self) -> usize {
        self.transitions
            .iter()
            .filter(|item| item.event_type == ThreadLifecycleEventType::Terminated)
            .filter(|item| item.kind == TransitionKind::Vanished)
            .count()
    }

    /// 把迁移翻成 §17 `thread_lifecycle_event` 表的领域对象。
    ///
    /// `Unchanged` 不产出事件：一条「状态没变」的记录不是生命周期事件，写进表里
    /// 会让「事件数」这个指标失去含义。`Ambiguous` 同样不产出：身份没对上时
    /// 写进表的就是假数据。
    #[must_use]
    pub fn to_events(
        &self,
        completeness: CollectionCompleteness,
        source: &str,
    ) -> Vec<ThreadLifecycleEvent> {
        self.transitions
            .iter()
            .filter(|item| {
                !matches!(
                    item.kind,
                    TransitionKind::Unchanged | TransitionKind::Ambiguous
                )
            })
            .enumerate()
            .map(|(index, item)| ThreadLifecycleEvent {
                // §17 主键，逐条唯一即可；拿 `Debug` 全量渲染会造出上千字节的键，
                // 而表里这一列是 `TEXT PRIMARY KEY`，键本身不该承载内容。
                observation_id: format!("lifecycle:{}:{}", item.thread_id, index),
                thread_id: item.thread_id,
                event_type: item.event_type,
                occurred_at: item.at.clone(),
                // 本模块不建模挂载关系（那是 `virtual_threads` 的职责），因此载体
                // 一律留 `None`；`carrier_absence_is_expected()` 只允许虚拟线程的
                // Mount/Unmount 事件缺载体，本模块不产出这两类事件。
                carrier_thread_id: None,
                observed_state: item.to_state.or(item.from_state),
                source_id: None,
                completeness,
                source: source.to_string(),
                quality: item.quality,
                schema_version: jpa_domain::schema_version(),
            })
            .collect()
    }
}

/// `RUNNABLE` 是否意味着正在消耗 CPU（JPA-02-006 §8.2：**不保证**）。
///
/// 恒 `false`。它与 [`jpa_domain::thread::ThreadStateCensus::runnable_implies_cpu_running`]
/// 是同一纪律的两个侧面（那边管计数，这边管单条状态）。
#[must_use]
pub const fn state_implies_cpu_running(_state: JavaThreadState) -> bool {
    false
}

/// Java 状态 → 生命周期阶段（§7.1 七阶段）。
///
/// 只覆盖 JVM 明确给出的对应关系；`None`（没观测）落 `Unknown` 而不是 `Runnable`。
#[must_use]
pub const fn stage_of(state: Option<JavaThreadState>) -> ThreadLifecycleStage {
    match state {
        Some(JavaThreadState::New) => ThreadLifecycleStage::Created,
        Some(JavaThreadState::Runnable) => ThreadLifecycleStage::Runnable,
        Some(JavaThreadState::Blocked) => ThreadLifecycleStage::Blocked,
        Some(JavaThreadState::Waiting) => ThreadLifecycleStage::Waiting,
        Some(JavaThreadState::TimedWaiting) => ThreadLifecycleStage::TimedWaiting,
        Some(JavaThreadState::Terminated) => ThreadLifecycleStage::Terminated,
        Some(JavaThreadState::Unknown) | None => ThreadLifecycleStage::Unknown,
    }
}

/// 一条线程的头行计数行（L3，JPA-01-006 §9 线程 CPU 分析）。
///
/// 与 [`state_implies_cpu_running`] 同一条纪律：累计 cpu 大不蕴含此刻在跑，
/// `RUNNABLE` 也不蕴含在耗 CPU。因此本行只排布原文给出的两个量与它们的来源档位，
/// **不给「忙 / 闲」「热线程」一类判定**（JPA-01-006 §9.5：不得用线程状态或
/// 采样数量伪造 CPU 结论；判定本身属根因层，JPA-04-012）。
#[derive(Debug, Clone)]
pub struct ThreadCounterRow<'a> {
    /// 线程名原文（同名多条目已按「最后一次观测」折叠，与 [`NameIndex`] 同一对齐
    /// 键：名字而不是 tid）
    pub name: &'a str,
    /// 最后一次观测到的状态；`None` = 没观测到（ABSENT），与 `Some(Unknown)` 不同
    pub state: Option<JavaThreadState>,
    /// 头行的 cpu / elapsed 状态量
    pub counters: ThreadRuntimeCounters,
}

/// [`counter_census`] 的产物：一份已排好序的观测表。
#[derive(Debug, Clone)]
pub struct CounterCensus<'a> {
    /// cpu 降序 → elapsed 降序 → 名字升序的全部行
    pub rows: Vec<ThreadCounterRow<'a>>,
}

impl CounterCensus<'_> {
    /// 至少有一项计数的线程数（去重后、截断前）。
    #[must_use]
    pub fn thread_count(&self) -> usize {
        self.rows.len()
    }

    /// 取前 `limit` 行；第二项回答「是否真的截了」——截断必须被披露而不是静默。
    #[must_use]
    pub fn top(&self, limit: usize) -> (&[ThreadCounterRow<'_>], bool) {
        let (head, _) = self.rows.split_at(limit.min(self.rows.len()));
        (head, self.rows.len() > limit)
    }
}

/// 把线程实体的头行计数折成一张可展示的表（L3）。
///
/// 三条口径写在本层而不是渲染层，四个命令才能共用同一张表：
///
/// 1. **同名取最后一次观测**：`cpu=` / `elapsed=` 是累计量（JPA-02-011 §5.4），
///    多快照输入里取首份的值必然偏小，会把最忙的线程压到表尾。
/// 2. **cpu 降序 → elapsed 降序 → 名字升序**：末位 tie-break 是必需的，否则同一
///    份输入两次运行可能出不同顺序，下游的「逐字节相同」断言直接破。
///    `None` 计数按 0 参与排序（行仍在表里，只是没值）。
/// 3. **无计数的线程不进表**：它们是「原文没写」而不是「写了 0」，
///    与 [`ThreadRuntimeCounters::from_nanos`] 落 `None` 的
///    口径一致；缺多少由调用方拿线程总数减 [`CounterCensus::thread_count`] 披露。
#[must_use]
pub fn counter_census(threads: &[Thread]) -> CounterCensus<'_> {
    let mut latest: std::collections::BTreeMap<&str, ThreadCounterRow<'_>> =
        std::collections::BTreeMap::new();
    for thread in threads {
        let Some(counters) = thread.runtime_counters else {
            continue;
        };
        let Some(name) = thread.thread_name.as_deref() else {
            continue;
        };
        latest.insert(
            name,
            ThreadCounterRow {
                name,
                state: observed_state(thread),
                counters,
            },
        );
    }
    let mut rows: Vec<ThreadCounterRow<'_>> = latest.into_values().collect();
    rows.sort_by(|a, b| {
        b.counters
            .cpu_time_ms
            .unwrap_or_default()
            .cmp(&a.counters.cpu_time_ms.unwrap_or_default())
            .then_with(|| {
                b.counters
                    .elapsed_ms
                    .unwrap_or_default()
                    .cmp(&a.counters.elapsed_ms.unwrap_or_default())
            })
            .then_with(|| a.name.cmp(b.name))
    });
    CounterCensus { rows }
}

/// 双快照差分的输入。
#[derive(Debug)]
pub struct DiffInput<'a> {
    /// 前一份快照
    pub before: &'a Snapshot,
    /// 后一份快照
    pub after: &'a Snapshot,
    /// 采集窗口起点（用于 §7.3 的「创建时间可能被窗口边界遮蔽」判定）
    pub window_start: Option<&'a Timestamp>,
}

/// 对两份快照做生命周期差分。
///
/// 对齐键是**线程名**而不是 tid：POC-11 实测 tid 交叠（20↔21、22↔23、24↔25），
/// 按 tid 配对会把两个不同线程当成同一个。名字歧义（同名多线程）时不猜，计入
/// [`LifecycleReport::ambiguous_name_count`] 并让该线程只出不含配对的记录。
#[must_use]
pub fn diff(input: &DiffInput<'_>) -> LifecycleReport {
    let before_index = input.before.index_by_name();
    let after_index = input.after.index_by_name();
    let window = window_between(&input.before.observed_at, &input.after.observed_at);

    let mut transitions: Vec<StateTransition> = Vec::new();
    let mut creation_unobserved = 0usize;

    for thread in &input.after.threads {
        let name = thread.thread_name.as_deref();
        // 歧义名不配对：JVM 允许同名线程，“名字对上了”不等于“同一个线程”。
        let pairable = name
            .is_some_and(|key| !before_index.is_ambiguous(key) && !after_index.is_ambiguous(key));
        let previous = if pairable {
            name.and_then(|key| before_index.get(key))
        } else {
            None
        };
        let to_state = observed_state(thread);
        match previous {
            Some(before_thread) => {
                let from_state = observed_state(before_thread);
                let terminated = thread.is_terminated();
                let kind = if terminated {
                    TransitionKind::Terminated
                } else if from_state != to_state {
                    TransitionKind::StateChanged
                } else {
                    TransitionKind::Unchanged
                };
                transitions.push(make(
                    thread,
                    kind,
                    from_state,
                    to_state,
                    stage_of(from_state),
                    stage_of(to_state),
                    input.after.observed_at.clone(),
                    basis_for(kind, from_state, to_state),
                ));
            }
            None if name.is_some_and(|key| before_index.get(key).is_some() && !pairable) => {
                // 同名的确在前一份里出现过，但名字不唯一 ⇒ 不推断迁移。
                transitions.push(make(
                    thread,
                    TransitionKind::Ambiguous,
                    None,
                    to_state,
                    ThreadLifecycleStage::Unknown,
                    stage_of(to_state),
                    input.after.observed_at.clone(),
                    format!(
                        "名“{}”在快照里对应多个线程，无法断言本条与前一份的哪一条是同一个",
                        name.unwrap_or_default()
                    ),
                ));
            }
            None => {
                // 新出现：只有 `creation_time` 真正落在窗口内才算看到创建事实。
                let observed_creation = creation_observed_in_window(
                    thread,
                    input.window_start,
                    &input.after.observed_at,
                );
                let kind = TransitionKind::Appeared;
                let mut item = make(
                    thread,
                    kind,
                    None,
                    to_state,
                    ThreadLifecycleStage::Unknown,
                    stage_of(to_state),
                    input.after.observed_at.clone(),
                    if observed_creation {
                        "后一份快照出现且创建时刻落在窗口内".to_string()
                    } else {
                        "后一份快照出现，但没看到创建事件——可能是窗口内新建，也可能是前一次采样漏采"
                            .to_string()
                    },
                );
                if !observed_creation {
                    // 没看到创建事实 ⇒ 不能断定「已创建」，只能报「新观测到」。
                    item.event_type = ThreadLifecycleEventType::Unknown;
                    creation_unobserved += 1;
                }
                transitions.push(item);
            }
        }
    }

    for thread in &input.before.threads {
        let Some(name) = thread.thread_name.as_deref() else {
            continue;
        };
        if after_index.get(name).is_some() {
            continue;
        }
        // 消失只报现象。除非实体自身带终止标记，否则不得写成 Terminated。
        let kind = if thread.is_terminated() {
            TransitionKind::Terminated
        } else {
            TransitionKind::Vanished
        };
        let from_state = observed_state(thread);
        transitions.push(make(
            thread,
            kind,
            from_state,
            None,
            stage_of(from_state),
            ThreadLifecycleStage::Unknown,
            input.after.observed_at.clone(),
            if kind == TransitionKind::Terminated {
                "前一份快照已带终止标记，后一份不再出现".to_string()
            } else {
                "后一份快照没有这个线程：可能是结束，也可能是没采到——两者不可区分".to_string()
            },
        ));
    }

    transitions.sort_by(|a, b| {
        a.thread_name
            .as_deref()
            .unwrap_or("")
            .cmp(b.thread_name.as_deref().unwrap_or(""))
            .then_with(|| a.thread_id.to_string().cmp(&b.thread_id.to_string()))
    });

    let partial_at_start = input
        .after
        .threads
        .iter()
        .filter(|thread| thread.lifecycle_is_partial_at_start(input.window_start))
        .count()
        + input
            .before
            .threads
            .iter()
            .filter(|thread| thread.lifecycle_is_partial_at_start(input.window_start))
            .count();

    LifecycleReport {
        transitions,
        window,
        before_threads: input.before.threads.len(),
        after_threads: input.after.threads.len(),
        ambiguous_name_count: before_index.duplicate_entries + after_index.duplicate_entries,
        creation_unobserved,
        partial_at_start,
    }
}

/// 创建时刻是否真正被观测到：必须落在 `(window_start, after]` 区间内。
///
/// 只看「有没有 `creation_time`」是不够的——窗口起点之前就已创建的线程在本次
/// 快照里首次出现，只说明「这次才采到」，不说明「它刚被创建」。拿窗口起点当
/// 创建时间是 `JPA-02-006 §7.3` 的禁令；任一端取不到归一化纳秒都算没看到（返回
/// `false`而不是猜测）。
#[must_use]
fn creation_observed_in_window(
    thread: &Thread,
    window_start: Option<&Timestamp>,
    after: &Timestamp,
) -> bool {
    let Some(created) = thread.creation_time.as_ref() else {
        return false;
    };
    let Some(start) = window_start else {
        return false;
    };
    let (Some(created_at), Some(start_at), Some(end_at)) = (
        created.normalized_nanos(),
        start.normalized_nanos(),
        after.normalized_nanos(),
    ) else {
        return false;
    };
    created_at > start_at && created_at <= end_at
}

/// 取实体上最后一次观测到的状态（§3.6：状态是观测记录，不是常驻字段）。
fn observed_state(thread: &Thread) -> Option<JavaThreadState> {
    if let Some(observation) = thread.last_observation.as_ref() {
        return Some(observation.observed_state);
    }
    // 退回实体上的生命周期阶段。`Unknown` 必须落成 `None`（ABSENT）而不是
    // `Some(Unknown)`：前者是「没观测到」，后者是「观测到但认不出来」，
    // 两者在报告里含义不同（§4.4 的 ABSENT 护栏）。
    match thread.lifecycle_state {
        ThreadLifecycleStage::Created | ThreadLifecycleStage::Started => Some(JavaThreadState::New),
        ThreadLifecycleStage::Runnable => Some(JavaThreadState::Runnable),
        ThreadLifecycleStage::Blocked => Some(JavaThreadState::Blocked),
        ThreadLifecycleStage::Waiting => Some(JavaThreadState::Waiting),
        ThreadLifecycleStage::TimedWaiting => Some(JavaThreadState::TimedWaiting),
        ThreadLifecycleStage::Terminated => Some(JavaThreadState::Terminated),
        ThreadLifecycleStage::Unknown => None,
    }
}

/// 两个时刻之间的窗口。取不到归一化纳秒时返回 `None`（算不出 ≠ 0）。
///
/// `pub(crate)` 是给 [`crate::virtual_threads`] 复用的：挂载区间的时长与差分窗口
/// 必须是同一条时间口径，写两份实现就会有两份可能不一致的「算不出」判定。
pub(crate) fn window_between(before: &Timestamp, after: &Timestamp) -> Option<Duration> {
    let (Some(a), Some(b)) = (before.normalized_nanos(), after.normalized_nanos()) else {
        return None;
    };
    let span = b.checked_sub(a)?;
    (span >= 0).then(|| Duration::from_nanos(span))
}

/// 生成一条迁移记录，并把「观测 / 推断」一次性定死。
fn make(
    thread: &Thread,
    kind: TransitionKind,
    from_state: Option<JavaThreadState>,
    to_state: Option<JavaThreadState>,
    from_stage: ThreadLifecycleStage,
    to_stage: ThreadLifecycleStage,
    at: Timestamp,
    basis: String,
) -> StateTransition {
    let (event_type, confidence) = match kind {
        // 实体自报终止是观测事实，给满置信度（`CERTAIN` 仍 < 1.0 的档位由 kernel 决定）。
        TransitionKind::Terminated => (ThreadLifecycleEventType::Terminated, Confidence::CERTAIN),
        TransitionKind::StateChanged => (ThreadLifecycleEventType::StateChanged, conf(0.8)),
        TransitionKind::Unchanged => (ThreadLifecycleEventType::StateChanged, conf(0.8)),
        TransitionKind::Appeared => (ThreadLifecycleEventType::Created, conf(0.6)),
        // 消失不等于结束：这条只能停在 `Unknown`，等调用方拿别的依据来补。
        TransitionKind::Vanished => (ThreadLifecycleEventType::Unknown, conf(0.5)),
        // 身份都对不上，事件类型更无从谈起——给最低推断档。
        TransitionKind::Ambiguous => (ThreadLifecycleEventType::Unknown, conf(0.3)),
    };
    StateTransition {
        thread_id: thread.id,
        thread_name: thread.thread_name.clone(),
        kind,
        event_type,
        from_state,
        to_state,
        from_stage,
        to_stage,
        at,
        method: CorrelationMethod::IdentityKey,
        confidence,
        quality: if kind.requires_inference() {
            QualityState::Inferred
        } else {
            QualityState::Observed
        },
        basis,
    }
}

fn basis_for(
    kind: TransitionKind,
    from_state: Option<JavaThreadState>,
    to_state: Option<JavaThreadState>,
) -> String {
    match kind {
        TransitionKind::StateChanged => format!(
            "两端观测到不同状态：{} → {}",
            state_label(from_state),
            state_label(to_state)
        ),
        TransitionKind::Unchanged => format!("两端状态一致：{}", state_label(to_state)),
        TransitionKind::Terminated => "实体带终止标记".to_string(),
        // `Appeared` / `Vanished` / `Ambiguous` 的依据需要窗口与创建时刻信息，因此在调用方
        // 组装；这里不返回空串，是为了让“走了错分支”在输出里可见而不是静默。
        TransitionKind::Appeared | TransitionKind::Vanished | TransitionKind::Ambiguous => {
            "依据由差分主循环组装".to_string()
        }
    }
}

/// 状态的可读标签（`None` 显式写成 `ABSENT`，不写成 `UNKNOWN`）。
fn state_label(state: Option<JavaThreadState>) -> &'static str {
    match state {
        Some(JavaThreadState::New) => "NEW",
        Some(JavaThreadState::Runnable) => "RUNNABLE",
        Some(JavaThreadState::Blocked) => "BLOCKED",
        Some(JavaThreadState::Waiting) => "WAITING",
        Some(JavaThreadState::TimedWaiting) => "TIMED_WAITING",
        Some(JavaThreadState::Terminated) => "TERMINATED",
        Some(JavaThreadState::Unknown) => "UNKNOWN",
        None => "ABSENT",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::thread::{ThreadStateObservation, ThreadType};
    use jpa_kernel::{ClockDomainId, JvmInstanceId, RawUnit, TimeScale, Uuid};

    /// 固定身份的 JVM（避免 `Uuid::now_v7` 把断言变成随机）。
    fn jvm() -> JvmInstanceId {
        JvmInstanceId::from_uuid(Uuid::from_u128(0x6a70_615f_6c69_6665_6379_5f6a_766d_5f31))
    }

    fn logical(seed: u64) -> jpa_domain::thread::ThreadId {
        jpa_domain::thread::ThreadId {
            jvm_instance_id: jvm(),
            jvm_thread_id: seed,
            thread_type: ThreadType::Platform,
            native_thread_id: None,
        }
    }

    fn entity_id(seed: u64) -> ThreadId {
        ThreadId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x6c69_6665))
    }

    fn millis(value: i64) -> Timestamp {
        Timestamp::from_unix_millis(value)
    }

    /// 一个带观测状态的线程实体（状态只从 `last_observation` 来，§3.6）。
    fn thread(seed: u64, name: &str, state: JavaThreadState, at: Timestamp) -> Thread {
        let identity = logical(seed);
        let mut entity = Thread::new(entity_id(seed), identity.clone());
        entity.thread_name = Some(name.to_string());
        entity.last_observation = Some(ThreadStateObservation::new(
            format!("obs-{seed}"),
            identity,
            state,
            at,
            QualityState::Observed,
            Confidence::CERTAIN,
        ));
        entity
    }

    fn snapshot(at: i64, threads: Vec<Thread>) -> Snapshot {
        Snapshot {
            observed_at: millis(at),
            threads,
        }
    }

    fn run(before: Snapshot, after: Snapshot, window_start: Option<Timestamp>) -> LifecycleReport {
        let window = window_start.as_ref().unwrap_or(&before.observed_at);
        diff(&DiffInput {
            before: &before,
            after: &after,
            window_start: Some(window),
        })
    }

    #[test]
    fn every_java_state_denies_cpu_attribution() {
        // JPA-02-006 §8.2：`RUNNABLE` 可能是阻塞在 native I/O，恒不得蕴含 CPU。
        for state in JavaThreadState::ALL {
            assert!(
                !state_implies_cpu_running(state),
                "{state:?} 不得蕴含正在跑 CPU"
            );
        }
    }

    #[test]
    fn absent_state_maps_to_unknown_stage_not_runnable() {
        assert_eq!(stage_of(None), ThreadLifecycleStage::Unknown);
        assert_eq!(
            stage_of(Some(JavaThreadState::Runnable)),
            ThreadLifecycleStage::Runnable
        );
    }

    fn counters(cpu_ns: Option<i64>, elapsed_ns: Option<i64>) -> ThreadRuntimeCounters {
        ThreadRuntimeCounters::from_nanos(cpu_ns, elapsed_ns, QualityState::Observed)
            .expect("至少一项有值")
    }

    /// L3 的三条口径必须钉在本层：同名取最后一次观测、cpu 降序且名字兼做
    /// tie-break、没计数的线程不进表。
    #[test]
    fn counter_census_keeps_the_last_observation_and_orders_by_cpu() {
        let mut compiler = thread(1, "compiler", JavaThreadState::Runnable, millis(1_000));
        compiler.runtime_counters = Some(counters(Some(20_000_000), Some(2_000_000_000)));
        let mut worker_before = thread(2, "worker-1", JavaThreadState::Runnable, millis(1_000));
        worker_before.runtime_counters = Some(counters(Some(1_000_000), Some(1_000_000_000)));
        let mut worker_after = thread(3, "worker-1", JavaThreadState::Blocked, millis(2_000));
        worker_after.runtime_counters = Some(counters(Some(8_000_000), Some(2_000_000_000)));
        let mut tie_b = thread(4, "tie-b", JavaThreadState::Waiting, millis(2_000));
        tie_b.runtime_counters = Some(counters(None, Some(3_000_000_000)));
        let mut tie_a = thread(5, "tie-a", JavaThreadState::Waiting, millis(2_000));
        tie_a.runtime_counters = Some(counters(None, Some(3_000_000_000)));
        let quiet = thread(6, "quiet", JavaThreadState::New, millis(2_000));

        let entities = vec![compiler, worker_before, worker_after, tie_b, tie_a, quiet];
        let census = counter_census(&entities);
        let names: Vec<&str> = census.rows.iter().map(|row| row.name).collect();
        assert_eq!(
            names,
            ["compiler", "worker-1", "tie-a", "tie-b"],
            "排序口径不是 cpu 降序 + 名字 tie-break，或同名没折叠"
        );
        assert_eq!(census.thread_count(), 4, "无计数的线程不得进表");
        let worker = &census.rows[1];
        assert_eq!(
            worker.counters.cpu_time_ms,
            Some(8),
            "同名线程必须取最后一次观测的累计值"
        );
        assert_eq!(
            worker.state,
            Some(JavaThreadState::Blocked),
            "状态也得跟着最后一次观测走"
        );
        assert_eq!(
            census.rows[2].state,
            Some(JavaThreadState::Waiting),
            "cpu 缺失不得把行挤到表尾之外"
        );
        let (head, truncated) = census.top(2);
        assert_eq!(head.len(), 2);
        assert!(truncated, "4 行取 2 行必须报截断");
        assert!(!census.top(4).1, "没越上限却报了截断");
        assert_eq!(census.top(0).0.len(), 0, "limit 0 只能给空表");
    }

    #[test]
    fn a_state_change_between_snapshots_is_inferred_not_observed() {
        let before = snapshot(
            1_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(1_000),
            )],
        );
        let after = snapshot(
            2_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Blocked,
                millis(2_000),
            )],
        );
        let report = run(before, after, None);

        assert_eq!(report.count_of(TransitionKind::StateChanged), 1);
        let item = &report.transitions[0];
        assert_eq!(item.quality, QualityState::Inferred, "迁移过称看不到");
        assert_eq!(item.confidence.value(), 0.8);
        assert_eq!(item.from_state, Some(JavaThreadState::Runnable));
        assert_eq!(item.to_state, Some(JavaThreadState::Blocked));
        assert_eq!(item.method, CorrelationMethod::IdentityKey);
        assert_eq!(
            report.window.map(|span| span.as_nanos()),
            Some(1_000_000_000)
        );
        assert!(report.observation_and_inference_are_separated());
        assert_eq!(
            report
                .to_events(CollectionCompleteness::Complete, "test")
                .len(),
            1
        );
    }

    #[test]
    fn an_unchanged_snapshot_produces_no_lifecycle_event() {
        let before = snapshot(
            1_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(1_000),
            )],
        );
        let after = snapshot(
            2_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(2_000),
            )],
        );
        let report = run(before, after, None);

        assert_eq!(report.count_of(TransitionKind::Unchanged), 1);
        assert!(report
            .to_events(CollectionCompleteness::Complete, "test")
            .is_empty());
    }

    #[test]
    fn disappearance_is_never_read_as_termination() {
        // JPA-02-006 §21.2 第 3 条：「快照里没有」与「已结束」不可区分。
        let before = snapshot(
            1_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(1_000),
            )],
        );
        let after = snapshot(2_000, Vec::new());
        let report = run(before, after, None);

        assert_eq!(report.count_of(TransitionKind::Vanished), 1);
        assert_eq!(report.absence_derived_termination_count(), 0);
        let events = report.to_events(CollectionCompleteness::Partial, "test");
        assert_eq!(
            events.len(),
            1,
            "消失作现象仍要落表，但不能带 Terminated 类型"
        );
        assert_eq!(events[0].event_type, ThreadLifecycleEventType::Unknown);
        assert_eq!(events[0].quality, QualityState::Inferred);
        assert_eq!(events[0].completeness, CollectionCompleteness::Partial);
    }

    #[test]
    fn only_an_explicit_flag_makes_termination_an_observation() {
        let mut done = thread(1, "worker-1", JavaThreadState::Terminated, millis(2_000));
        done.lifecycle_state = ThreadLifecycleStage::Terminated;
        done.termination_time = Some(millis(1_900));
        let before = snapshot(
            1_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(1_000),
            )],
        );
        let after = snapshot(2_000, vec![done]);
        let report = run(before, after, None);

        assert_eq!(report.count_of(TransitionKind::Terminated), 1);
        let item = &report.transitions[0];
        assert_eq!(
            item.quality,
            QualityState::Observed,
            "实体自报终止是观测事实"
        );
        assert_eq!(item.confidence, Confidence::CERTAIN);
        assert_eq!(report.absence_derived_termination_count(), 0);
    }

    #[test]
    fn appearance_counts_as_creation_only_with_an_in_window_timestamp() {
        let in_window = {
            let mut entity = thread(7, "worker-7", JavaThreadState::Runnable, millis(1_500));
            entity.creation_time = Some(millis(1_500));
            entity
        };
        let before_window = {
            let mut entity = thread(8, "worker-8", JavaThreadState::Runnable, millis(1_500));
            entity.creation_time = Some(millis(500));
            entity
        };
        let untracked = thread(9, "worker-9", JavaThreadState::Runnable, millis(1_500));

        let before = snapshot(1_000, Vec::new());
        let after = snapshot(2_000, vec![in_window, before_window, untracked]);
        let report = run(before, after, Some(millis(1_000)));

        assert_eq!(report.count_of(TransitionKind::Appeared), 3);
        // 只有创建时刻真正落在 (window_start, after] 内的才能说「看到创建」。
        let created = report
            .transitions
            .iter()
            .filter(|item| item.event_type == ThreadLifecycleEventType::Created)
            .count();
        assert_eq!(created, 1, "窗口起点之前创建的线程不是本次创建");
        assert_eq!(report.creation_unobserved, 2);
        assert!(report.observation_and_inference_are_separated());
    }

    #[test]
    fn duplicate_names_are_reported_instead_of_paired() {
        // 同名线程在两份快照里各有两个实例：“哪个变成哪个”不可知。
        let before = snapshot(
            1_000,
            vec![
                thread(
                    1,
                    "pool-1-thread-1",
                    JavaThreadState::Runnable,
                    millis(1_000),
                ),
                thread(
                    2,
                    "pool-1-thread-1",
                    JavaThreadState::Blocked,
                    millis(1_000),
                ),
            ],
        );
        let after = snapshot(
            2_000,
            vec![
                thread(
                    1,
                    "pool-1-thread-1",
                    JavaThreadState::Blocked,
                    millis(2_000),
                ),
                thread(
                    2,
                    "pool-1-thread-1",
                    JavaThreadState::Runnable,
                    millis(2_000),
                ),
            ],
        );
        let report = run(before, after, None);

        assert_eq!(
            report.count_of(TransitionKind::StateChanged),
            0,
            "歧义名不得被当成迁移"
        );
        assert_eq!(report.count_of(TransitionKind::Ambiguous), 2);
        assert_eq!(report.ambiguous_name_count, 2, "两份快照各有一组重复");
        assert!(report.ambiguous_transitions_are_unpaired());
        assert!(
            report
                .to_events(CollectionCompleteness::Complete, "test")
                .is_empty(),
            "身份没对上时落表就是假数据"
        );
    }

    #[test]
    fn window_is_absent_when_the_clock_cannot_be_normalized() {
        // “算不出”与“0 跳度”是两件事，必须保留 `None`。
        let raw = Timestamp::from_raw(
            42,
            RawUnit::Unknown,
            ClockDomainId::host_monotonic(),
            TimeScale::Monotonic,
        );
        assert_eq!(raw.normalized_nanos(), None, "前提：未知单位无法归一化");
        let before = Snapshot {
            observed_at: raw,
            threads: Vec::new(),
        };
        let after = snapshot(2_000, Vec::new());
        let report = diff(&DiffInput {
            before: &before,
            after: &after,
            window_start: None,
        });
        assert_eq!(report.window, None);
    }

    #[test]
    fn unobserved_creation_time_marks_the_lifecycle_partial() {
        // §7.3：创建时间缺失且窗口起点存在 ⇒ 生命周期不完整（不拿窗口起点当创建时间）。
        let before = snapshot(
            1_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(1_000),
            )],
        );
        let after = snapshot(
            2_000,
            vec![thread(
                1,
                "worker-1",
                JavaThreadState::Runnable,
                millis(2_000),
            )],
        );
        let report = run(before, after, Some(millis(1_000)));

        assert_eq!(
            report.partial_at_start, 2,
            "两份快照里的同一线程都算进创建时间缺失"
        );
        assert_eq!(
            report.transitions[0].kind,
            TransitionKind::Unchanged,
            "不完整不等于没迁移，也不能反过来抹掉已观测的事实"
        );
    }
}
