//! 三源归一（**WP-P6-004**，JPA-04-007 §8、JPA-02-006 §12）。
//!
//! `JPA-04-007 §8.1` 给了三个来源，且**逐源声明了能力边界**。本模块的职责是把它们
//! 归成同一张 `lock_event` 表（§17 九列），同时把每一源的边界**原样带到输出里**——
//! 边界一旦在归一过程中被抹平，下游就无法区分「没有竞争」与「这个源看不出竞争」。
//!
//! | 来源 | 输入形态 | 归一后 [`LockEventKind`] | 本层保留的边界 |
//! |---|---|---|---|
//! | JFR | 已落库的 domain [`LockEvent`] | 由 `parser-jfr::normalizer` 定好 | 直接透传，**不再分类** |
//! | Thread Dump 文本 | [`DumpLockLine`]（四条句式） | `MonitorAwait` / `MonitorHold` / `MonitorWait` / `AqsConditionWait` | 无时长、持有者只转述 JVM 说过的 |
//! | ownable synchronizers | [`OwnableSection`]（`Presence`） | `OwnableSynchronizerHold` | **缺段读 ABSENT**（§8.2） |
//!
//! # 两条不可绕过的纪律
//!
//! 1. **四条句式不得归成一条正则**（lib 层已核实事实 2）。`waiting to lock` 与
//!    `locked` 方向相反，合成一条会让等待图建出反向边；`waiting on`（`Object.wait`）
//!    与 `parking to wait for`（`Condition.await`）在 §12.6 是**两个不同实体**。
//!    因此 [`DumpLockForm`] 是四个独立变体 + 一个 `Unrecognized`，而不是一个
//!    `Option<bool>` 加一个标志位。
//! 2. **ownable 缺段读 ABSENT，不读 0**（POC-12 实测：jcmd 臂 ownable 段数 **0**、
//!    `jstack -l` 臂各 **1 条**）。后果不是少一条数据，而是 `ReentrantLock` 的持有者
//!    凭空消失、把「有环」读成「无环」。[`NormalizedLedger::completeness`] 因此把
//!    缺段直接转成 [`DeadlockGrade`] 上限。
//!
//! # 锁身份不在本层发明
//!
//! §4.3 第 3 条：`<0x…>` 对象引用**不是身份**，缺失时身份退化为
//! `(class, identity_hash, 快照批次)` 三元组且必须显式标注。退化由接入层决定并落在
//! [`Lock::identity_is_downgraded`]，本层只查 [`LockIndex`]：查不到的地址计入
//! [`NormalizedLedger::unattributed_count`] 并**不产出事件**——给一条没有身份的锁
//! 造一个 `LockId`，等于把「不知道是哪把锁」洗成「这是一把锁」。
//!
//! # HPROF 不作为锁事件来源
//!
//! §8.1 末行：HPROF 快照无等待历史，只能作对象身份旁证。因此本模块的输入类型里
//! **没有** HPROF 通道（[`hprof_is_not_a_lock_event_source`] 恒 `true` 用于钉住这条）。

use std::collections::BTreeMap;

use jpa_domain::ids::{LockId, ThreadId};
use jpa_domain::lock::{
    CollectionCompleteness, DeadlockGrade, Lock, LockEvent, LockEventKind, LockEventSource,
};
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_kernel::{Confidence, Duration, Timestamp};

/// HPROF 能否作为锁事件来源（JPA-04-007 §8.1 末行：**不能**）。
#[must_use]
pub const fn hprof_is_not_a_lock_event_source() -> bool {
    true
}

/// 缺 ownable 段能否读成「没有显式锁被持有」（§8.2：**不能**）。
#[must_use]
pub const fn absent_ownable_may_be_read_as_zero() -> bool {
    false
}

/// Thread Dump 文本里锁语句的句式（§8.1 第 2 源的四条独立写法）。
///
/// `Unrecognized` 是第五个而不是「四个之一的近似」：§8.4 要求无法归一的行保留原文
/// 并计数，就近归类会把 JDK 新写法静默读成一个既有语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DumpLockForm {
    /// `- waiting to lock <0x…> (a X)`：Monitor 争用
    WaitingToLock,
    /// `- locked <0x…> (a X)`：Monitor 持有
    Locked,
    /// `- waiting on <0x…> (a X)`：`Object.wait` 条件等待
    WaitingOn,
    /// `- parking to wait for  <0x…> (a X)`：AQS / `LockSupport.park`
    ParkingToWaitFor,
    /// 未识别句式
    Unrecognized,
}

impl DumpLockForm {
    /// 全部取值。
    pub const ALL: [DumpLockForm; 5] = [
        DumpLockForm::WaitingToLock,
        DumpLockForm::Locked,
        DumpLockForm::WaitingOn,
        DumpLockForm::ParkingToWaitFor,
        DumpLockForm::Unrecognized,
    ];

    /// JVM 写出的关键字原文（报告引用时与本层的分类一一对照）。
    #[must_use]
    pub const fn marker(self) -> &'static str {
        match self {
            DumpLockForm::WaitingToLock => "waiting to lock",
            DumpLockForm::Locked => "locked",
            DumpLockForm::WaitingOn => "waiting on",
            DumpLockForm::ParkingToWaitFor => "parking to wait for",
            DumpLockForm::Unrecognized => "",
        }
    }

    /// 归一语义。`Unrecognized` 落 [`LockEventKind::Unknown`] 而不是就近挑一个。
    #[must_use]
    pub const fn normalized_kind(self) -> LockEventKind {
        match self {
            DumpLockForm::WaitingToLock => LockEventKind::MonitorAwait,
            DumpLockForm::Locked => LockEventKind::MonitorHold,
            DumpLockForm::WaitingOn => LockEventKind::MonitorWait,
            DumpLockForm::ParkingToWaitFor => LockEventKind::AqsConditionWait,
            DumpLockForm::Unrecognized => LockEventKind::Unknown,
        }
    }

    /// 是否为等待侧。
    #[must_use]
    pub const fn is_wait(self) -> bool {
        matches!(
            self,
            DumpLockForm::WaitingToLock | DumpLockForm::WaitingOn | DumpLockForm::ParkingToWaitFor
        )
    }

    /// 是否为持有侧。
    #[must_use]
    pub const fn is_hold(self) -> bool {
        matches!(self, DumpLockForm::Locked)
    }
}

/// Thread Dump 里的一条锁语句。
#[derive(Debug, Clone)]
pub struct DumpLockLine<'a> {
    /// 该行的动作主体（§19.7 第 1 条：线程身份，不含线程名）
    pub thread: ThreadId,
    /// 句式
    pub form: DumpLockForm,
    /// `<0x…>` 里的地址原文；未识别句式可能没有
    pub address: Option<&'a str>,
    /// `(a java.lang.Object)` 里的类型原文
    pub class: Option<&'a str>,
    /// JVM 在同一行里写出的持有者（`held by thread 37`）；没写就是 `None`
    pub holder_declared: Option<&'a str>,
    /// 行号（逐锁行记录，不是线程头行号）
    pub lineno: u64,
    /// 原文（供复核）
    pub raw: &'a str,
}

impl DumpLockLine<'_> {
    /// 定位串：句式 + 行号，报告可直接指到原文那一行。
    #[must_use]
    pub fn locator(&self) -> String {
        format!("threaddump:{}:line:{}", self.form.marker(), self.lineno)
    }
}

/// ownable synchronizers 段里的一条持有记录。
#[derive(Debug, Clone)]
pub struct OwnableEntry<'a> {
    /// 持有者线程
    pub thread: ThreadId,
    /// `<0x…>` 地址（`- <0x7f…> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)`）
    pub address: Option<&'a str>,
    /// 同步器类型原文
    pub class: Option<&'a str>,
    /// 行号
    pub lineno: u64,
    /// 原文
    pub raw: &'a str,
}

impl OwnableEntry<'_> {
    /// 定位串。
    #[must_use]
    pub fn locator(&self) -> String {
        format!("threaddump:ownable:line:{}", self.lineno)
    }
}

/// `Locked ownable synchronizers:` 段整体。
///
/// 用 [`Presence`] 而不是 `Vec`：POC-12 实测 jcmd 臂**根本不输出**该段。`Vec::new()`
/// 无法区分「输出了但是空的」与「没这段」，而这两者对死锁判定的含义相反。
#[derive(Debug, Clone)]
pub struct OwnableSection<'a> {
    /// 段落本身
    pub entries: Presence<Vec<OwnableEntry<'a>>>,
}

impl<'a> OwnableSection<'a> {
    /// 采到了该段（含「采到且为空」——那是 [`AbsentReason::KnownEmpty`] 级别的观测）。
    #[must_use]
    pub fn measured(entries: Vec<OwnableEntry<'a>>) -> Self {
        Self {
            entries: Presence::measured(entries),
        }
    }

    /// 没采到该段，必须带原因。
    #[must_use]
    pub fn absent(reason: AbsentReason) -> Self {
        Self {
            entries: Presence::absent(reason),
        }
    }

    /// 是否为缺口（Absent 且原因不是「确实为空」）。
    ///
    /// [`AbsentReason::KnownEmpty`] 是一个**肯定性观测**（该 JVM 确实没有线程持有显式锁），
    /// 它不构成 §8.2 说的采集缺口，因此不得拉低完备度。
    #[must_use]
    pub fn is_a_gap(&self) -> bool {
        match &self.entries {
            Presence::Measured(_) => false,
            Presence::Absent(reason) => !reason.is_a_finding(),
        }
    }

    /// 缺口原因（采到了则为 `None`）。
    #[must_use]
    pub fn absent_reason(&self) -> Option<AbsentReason> {
        match &self.entries {
            Presence::Measured(_) => None,
            Presence::Absent(reason) => Some(*reason),
        }
    }

    /// 条目切片；缺段时为空切片，但 [`Self::is_a_gap`] 仍为真。
    #[must_use]
    pub fn entries(&self) -> &[OwnableEntry<'a>] {
        self.entries.value().map_or(&[], Vec::as_slice)
    }
}

/// 地址 → 已分配锁身份。
///
/// 身份由接入层分配（§4.3），本层只做查表。同一地址对应两个 `LockId` 时不覆盖、
/// 计入 [`LockIndex::conflicts`]——§10.3 把「锁标识冲突不可消解」列为 `UNUSABLE`，
/// 静默择一会把一个不可判的场景读成一个确定的图。
#[derive(Debug)]
pub struct LockIndex<'a> {
    by_address: BTreeMap<&'a str, LockId>,
    /// 冲突地址数（同一地址挂到两个及以上锁身份）
    pub conflicts: usize,
}

impl<'a> LockIndex<'a> {
    /// 由 `Lock` 集合建索引。键取 `object_reference`，缺失时退回 `runtime_id`。
    pub fn build(locks: &'a [Lock]) -> Self {
        let mut by_address: BTreeMap<&'a str, LockId> = BTreeMap::new();
        let mut conflicts = 0usize;
        for lock in locks {
            let key = lock
                .object_reference
                .as_deref()
                .unwrap_or(lock.runtime_id.as_str());
            if let Some(previous) = by_address.insert(key, lock.id) {
                if previous != lock.id {
                    conflicts += 1;
                }
            }
        }
        Self {
            by_address,
            conflicts,
        }
    }

    /// 查身份。
    #[must_use]
    pub fn lookup(&self, address: &str) -> Option<LockId> {
        self.by_address.get(address).copied()
    }

    /// 索引条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_address.len()
    }

    /// 是否没有任何锁身份。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_address.is_empty()
    }
}

/// 归一的三件输入 + 观测时刻。
#[derive(Debug)]
pub struct NormalizeInput<'a> {
    /// 本次快照的观测时刻（`attempt_at` 留空时的唯一时间锚点，写进定位串之外）
    pub observed_at: &'a Timestamp,
    /// 来源一：JFR 已归一事件
    pub jfr_events: &'a [LockEvent],
    /// 来源二：Thread Dump 文本锁行
    pub dump_lines: &'a [DumpLockLine<'a>],
    /// 来源三：ownable synchronizers 段
    pub ownable: &'a OwnableSection<'a>,
    /// 锁身份表
    pub index: &'a LockIndex<'a>,
    /// 本层事件的置信度（快照型由调用方给，本层不自定权重）
    pub confidence: Confidence,
}

/// 归一结果账本。
#[derive(Debug, Clone)]
pub struct NormalizedLedger {
    /// 本次归一的观测时刻（后续算两次快照间隔的基准）
    pub observed_at: Timestamp,
    /// 归一后的事件（§17 `lock_event` 行）
    pub events: Vec<LockEvent>,
    /// §8.4 无法归一的行数（含未识别句式）
    pub unsupported_count: usize,
    /// 地址在身份表里查不到的行数（不产出事件）
    pub unattributed_count: usize,
    /// 等待侧行数
    pub wait_count: usize,
    /// 持有侧行数
    pub hold_count: usize,
    /// 有等待但 JVM 未在同一行写出持有者的行数
    pub wait_without_declared_holder: usize,
    /// ownable 段是否为采集缺口
    pub ownable_is_gap: bool,
    /// ownable 段缺口原因
    pub ownable_absent_reason: Option<AbsentReason>,
    /// 锁身份冲突数
    pub identity_conflicts: usize,
    /// 逐源事件计数
    pub source_counts: BTreeMap<LockEventSource, usize>,
}

impl NormalizedLedger {
    /// 到下一个观测时刻的区间；任一端取不到归一化纳秒时返回 `None`（**不补 0**）。
    ///
    /// 这个间隔是把一条快照型等待关系从「存在」推成
    /// [`WaitTimeCaliber::SnapshotIntervalInferred`](jpa_domain::lock::WaitTimeCaliber::SnapshotIntervalInferred)
    /// 下界的**唯一**合法来源（§9.1）：单次快照连这个间隔都没有，因此什么时长都给不出。
    #[must_use]
    pub fn interval_until(&self, later: &Timestamp) -> Option<Duration> {
        let (Some(first), Some(second)) = (
            self.observed_at.normalized_nanos(),
            later.normalized_nanos(),
        ) else {
            return None;
        };
        let delta = second.checked_sub(first)?.max(0);
        Some(Duration::from_nanos(delta))
    }

    /// 事件总数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// 是否一条都没有。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// 某源的条数。
    #[must_use]
    pub fn count_of(&self, source: LockEventSource) -> usize {
        self.source_counts.get(&source).copied().unwrap_or(0)
    }

    /// 采集完备度（§10.3 三档）。
    ///
    /// 分档只看**证据面**，不看有没有找到环：`Partial` 不是说「大概是死锁」，
    /// 而是说「没有环这个结论不成立」。
    #[must_use]
    pub fn completeness(&self) -> CollectionCompleteness {
        if self.identity_conflicts > 0 {
            return CollectionCompleteness::Unusable;
        }
        if self.ownable_is_gap
            || self.unattributed_count > 0
            || self.wait_without_declared_holder > 0
        {
            return CollectionCompleteness::Partial;
        }
        CollectionCompleteness::Complete
    }

    /// 死锁结论等级上限（§11.3「等级受图完备度上限约束」）。
    ///
    /// 这是本模块对上层最有用的一个输出：未加 `-l` 的 dump 拿不到显式锁持有者，
    /// 于是即使环检测找到环，也只能报 `CANDIDATE`。
    #[must_use]
    pub fn deadlock_grade_ceiling(&self) -> DeadlockGrade {
        self.completeness().deadlock_grade_ceiling()
    }
}

/// 把三源归一成一批 [`LockEvent`]。
///
/// JFR 侧**原样透传**：`jdk.JavaMonitorEnter` / `jdk.JavaMonitorWait` / `jdk.ThreadPark`
/// 的分类已经在 `parser-jfr::normalizer` 落好，这里再分一次就会出现「同一事实两个
/// 写入点」的漂移面（§8.1 第 1 行）。
pub fn normalize(input: &NormalizeInput<'_>) -> NormalizedLedger {
    let mut events: Vec<LockEvent> = Vec::new();
    let mut source_counts: BTreeMap<LockEventSource, usize> = BTreeMap::new();
    let mut unsupported_count = 0usize;
    let mut unattributed_count = 0usize;
    let mut wait_count = 0usize;
    let mut hold_count = 0usize;
    let mut wait_without_declared_holder = 0usize;

    let mut record = |event: LockEvent| {
        *source_counts.entry(event.source).or_insert(0) += 1;
        events.push(event);
    };

    for event in input.jfr_events {
        record(event.clone());
    }

    for line in input.dump_lines {
        let kind = line.form.normalized_kind();
        let Some(lock_id) = line.address.and_then(|address| input.index.lookup(address)) else {
            // 没地址或身份表里没有 ⇒ 无法落 `lock_event.lock_id`，只计数不产出。
            unattributed_count += 1;
            continue;
        };
        if line.form.is_wait() {
            wait_count += 1;
            if line.holder_declared.is_none() {
                wait_without_declared_holder += 1;
            }
        } else if line.form.is_hold() {
            hold_count += 1;
        }

        let mut event = LockEvent::new(
            format!("dump:{}:{}", line.thread, line.lineno),
            lock_id,
            line.thread,
            kind,
            LockEventSource::ThreadDumpText,
            input.confidence,
        );
        event.locator = Some(line.locator());
        event.raw_text = Some(line.raw.to_string());
        // 快照行的时间语义：`waiting to lock` 说明本刻**尚未**获取——那是观测事实，
        // 落 `KnownEmpty`；其余形态拿不到获取时刻，属采集手段边界，落
        // `CapabilityMissing`。两者都是 Absent，但只有前者不是缺口（§15.1 第 2 条）。
        event.acquired_at = match line.form {
            DumpLockForm::WaitingToLock
            | DumpLockForm::WaitingOn
            | DumpLockForm::ParkingToWaitFor => Presence::absent(AbsentReason::KnownEmpty),
            _ => Presence::absent(AbsentReason::CapabilityMissing),
        };
        // 单份快照给不出任何时长（§9.1：快照型口径只能给区间下界，而这里连两次
        // 快照都还没有），一律 ABSENT 而不是 0。
        event.duration_ns = Presence::absent(AbsentReason::CapabilityMissing);
        if kind == LockEventKind::Unknown {
            unsupported_count += 1;
        }
        record(event);
    }

    for entry in input.ownable.entries() {
        let Some(lock_id) = entry
            .address
            .and_then(|address| input.index.lookup(address))
        else {
            unattributed_count += 1;
            continue;
        };
        let mut event = LockEvent::new(
            format!("ownable:{}:{}", entry.thread, entry.lineno),
            lock_id,
            entry.thread,
            LockEventKind::OwnableSynchronizerHold,
            LockEventSource::OwnableSynchronizers,
            input.confidence,
        );
        event.locator = Some(entry.locator());
        event.raw_text = Some(entry.raw.to_string());
        // 持有者由 JVM 直接写出，但「何时拿到」该段不提供 ⇒ 时刻仍是缺口。
        event.acquired_at = Presence::absent(AbsentReason::CapabilityMissing);
        event.duration_ns = Presence::absent(AbsentReason::CapabilityMissing);
        hold_count += 1;
        record(event);
    }

    NormalizedLedger {
        observed_at: input.observed_at.clone(),
        events,
        unsupported_count,
        unattributed_count,
        wait_count,
        hold_count,
        wait_without_declared_holder,
        ownable_is_gap: input.ownable.is_a_gap(),
        ownable_absent_reason: input.ownable.absent_reason(),
        identity_conflicts: input.index.conflicts,
        source_counts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::lock::LockType;
    use jpa_kernel::Uuid;

    fn thread_id(seed: u64) -> ThreadId {
        ThreadId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x6c6f_636b))
    }

    fn lock_id(seed: u64) -> LockId {
        LockId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x006c))
    }

    fn lock(seed: u64, address: &str, lock_type: LockType) -> Lock {
        let mut item = Lock::new(lock_id(seed), address.to_string(), lock_type);
        item.object_reference = Some(address.to_string());
        item
    }

    fn line<'a>(
        thread: u64,
        form: DumpLockForm,
        address: Option<&'a str>,
        holder: Option<&'a str>,
        lineno: u64,
    ) -> DumpLockLine<'a> {
        DumpLockLine {
            thread: thread_id(thread),
            form,
            address,
            class: Some("java.lang.Object"),
            holder_declared: holder,
            lineno,
            raw: "- waiting to lock <0x00000000c0ffee00> (a java.lang.Object)",
        }
    }

    fn measured(value: u64) -> Presence<u64> {
        Presence::measured(value)
    }

    #[test]
    fn the_four_dump_forms_do_not_collapse_into_one() {
        // 四条句式必须落到四个不同的归一语义，且等待侧与持有侧不会互相顶替。
        let kinds: Vec<LockEventKind> = DumpLockForm::ALL
            .iter()
            .copied()
            .filter(|form| *form != DumpLockForm::Unrecognized)
            .map(DumpLockForm::normalized_kind)
            .collect();
        assert_eq!(kinds.len(), 4, "四条句式四种语义，不得有两者同值");
        for (left, right) in kinds.iter().zip(kinds.iter().skip(1)) {
            assert_ne!(left, right);
        }
        for form in DumpLockForm::ALL {
            let kind = form.normalized_kind();
            assert_eq!(
                kind.is_wait(),
                form.is_wait(),
                "{form:?} 的等待侧判定不一致"
            );
            assert_eq!(
                kind.is_hold(),
                form.is_hold(),
                "{form:?} 的持有侧判定不一致"
            );
        }
        assert_eq!(
            DumpLockForm::Unrecognized.normalized_kind(),
            LockEventKind::Unknown,
            "未识别句式不得就近归成一个既有语义"
        );
    }

    #[test]
    fn a_missing_ownable_section_is_absent_not_zero() {
        let locks = vec![lock(1, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[line(
                1,
                DumpLockForm::WaitingToLock,
                Some("0xc0ffee00"),
                None,
                12,
            )],
            ownable: &OwnableSection::absent(AbsentReason::CapabilityMissing),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert!(ledger.ownable_is_gap);
        assert_eq!(
            ledger.count_of(LockEventSource::OwnableSynchronizers),
            0,
            "缺段没有事件，但这不等于「没有持有者」"
        );
        assert_eq!(ledger.completeness(), CollectionCompleteness::Partial);
        assert_eq!(
            ledger.deadlock_grade_ceiling(),
            DeadlockGrade::Candidate,
            "jcmd 臂缺 ownable 段时死锁结论封顶 CANDIDATE"
        );
        assert!(!absent_ownable_may_be_read_as_zero());
    }

    #[test]
    fn known_empty_is_an_observation_not_a_gap() {
        // `-l` 采到了、但确实没有线程持有显式锁：这是观测事实，不拉低完备度。
        let locks = vec![lock(2, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[],
            ownable: &OwnableSection::measured(Vec::new()),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert!(!ledger.ownable_is_gap);
        assert_eq!(ledger.ownable_absent_reason, None);
        assert!(ledger.is_empty());
    }

    #[test]
    fn an_absent_reason_of_known_empty_does_not_lower_completeness() {
        let locks = vec![lock(3, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[],
            ownable: &OwnableSection::absent(AbsentReason::KnownEmpty),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert!(
            !ledger.ownable_is_gap,
            "「确实没有」是 finding，不是采集缺口"
        );
        assert_eq!(ledger.completeness(), CollectionCompleteness::Complete);
    }

    #[test]
    fn jfr_events_pass_through_without_reclassification() {
        let source = LockEvent::new(
            "jfr-1",
            lock_id(9),
            thread_id(9),
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            Confidence::CERTAIN,
        );
        let locks: Vec<Lock> = Vec::new();
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: std::slice::from_ref(&source),
            dump_lines: &[],
            ownable: &OwnableSection::measured(Vec::new()),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert_eq!(ledger.events.len(), 1);
        assert_eq!(ledger.events[0], source, "JFR 侧分类不在本层重做");
        assert_eq!(ledger.count_of(LockEventSource::Jfr), 1);
    }

    #[test]
    fn unrecognized_lines_keep_the_raw_text_and_are_counted() {
        let locks = vec![lock(4, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[line(
                1,
                DumpLockForm::Unrecognized,
                Some("0xc0ffee00"),
                None,
                77,
            )],
            ownable: &OwnableSection::measured(Vec::new()),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert_eq!(ledger.unsupported_count, 1, "§8.4 要求计数而不是静默丢弃");
        assert_eq!(ledger.events.len(), 1);
        assert_eq!(ledger.events[0].kind, LockEventKind::Unknown);
        assert!(
            ledger.events[0]
                .raw_text
                .as_deref()
                .is_some_and(|raw| raw.contains("waiting to lock")),
            "原文引用必须保留"
        );
    }

    #[test]
    fn an_address_without_an_identity_is_not_invented() {
        let locks = vec![lock(5, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[line(
                1,
                DumpLockForm::WaitingToLock,
                Some("0xdeadbeef"),
                Some("thread 2"),
                20,
            )],
            ownable: &OwnableSection::measured(Vec::new()),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert_eq!(ledger.unattributed_count, 1);
        assert!(
            ledger.is_empty(),
            "查不到身份的地址不得被造一个 LockId 落库"
        );
        assert_eq!(ledger.completeness(), CollectionCompleteness::Partial);
    }

    #[test]
    fn snapshot_lines_never_carry_a_duration() {
        let locks = vec![lock(6, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[
                line(1, DumpLockForm::WaitingToLock, Some("0xc0ffee00"), None, 3),
                line(2, DumpLockForm::Locked, Some("0xc0ffee00"), None, 4),
                line(3, DumpLockForm::WaitingOn, Some("0xc0ffee00"), None, 5),
                line(
                    4,
                    DumpLockForm::ParkingToWaitFor,
                    Some("0xc0ffee00"),
                    None,
                    6,
                ),
            ],
            ownable: &OwnableSection::measured(Vec::new()),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert_eq!(ledger.events.len(), 4);
        assert_eq!(ledger.wait_count, 3);
        assert_eq!(ledger.hold_count, 1);
        for event in &ledger.events {
            assert!(
                event.duration_ns.is_absent(),
                "单份快照给不出时长，不得补 0：{:?}",
                event.duration_ns
            );
        }
        // 「等待中」是观测到的事实（本刻尚未获取），不是「没采到」。
        let awaiting = &ledger
            .events
            .iter()
            .find(|event| event.kind == LockEventKind::MonitorAwait)
            .expect("上面已断言有等待事件");
        assert_eq!(
            awaiting.acquired_at,
            Presence::absent(AbsentReason::KnownEmpty)
        );
        let holding = &ledger
            .events
            .iter()
            .find(|event| event.kind == LockEventKind::MonitorHold)
            .expect("同上");
        assert_eq!(
            holding.acquired_at,
            Presence::absent(AbsentReason::CapabilityMissing),
            "持有行不含获取时刻，这是采集手段边界"
        );
        assert_eq!(ledger.wait_without_declared_holder, 3);
    }

    #[test]
    fn every_event_carries_a_locator_pointing_at_the_lock_line() {
        let locks = vec![lock(7, "0xc0ffee00", LockType::Monitor)];
        let index = LockIndex::build(&locks);
        let at = Timestamp::from_unix_millis(1_000);
        let entry = OwnableEntry {
            thread: thread_id(8),
            address: Some("0xc0ffee00"),
            class: Some("java.util.concurrent.locks.ReentrantLock$NonfairSync"),
            lineno: 91,
            raw: "- <0x00000000c0ffee00> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)",
        };
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[line(
                1,
                DumpLockForm::WaitingToLock,
                Some("0xc0ffee00"),
                Some("thread 8"),
                42,
            )],
            ownable: &OwnableSection::measured(vec![entry]),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert_eq!(ledger.hold_count, 1);
        assert_eq!(ledger.count_of(LockEventSource::OwnableSynchronizers), 1);
        for event in &ledger.events {
            assert!(event.is_traceable(), "{:?} 无法回溯", event.event_id);
            let locator = event.locator.clone().unwrap_or_default();
            assert!(
                locator.contains("line:") && !locator.contains("line:0x"),
                "定位串要指向锁行本身：{locator}"
            );
        }
        // 等待行自带 `held by`、ownable 段也采到了 ⇒ §10.3 的 `COMPLETE`。
        // 本模块必须有一条测试走到完整图，否则「Partial」会被误读成一个从未
        // 满足过的死条件。
        assert_eq!(ledger.completeness(), CollectionCompleteness::Complete);
        assert_eq!(
            ledger.deadlock_grade_ceiling(),
            DeadlockGrade::Confirmed,
            "图完整时上限才允许到 CONFIRMED（能不能到是环检测的事）"
        );
    }

    #[test]
    fn no_hprof_channel_exists_in_the_three_sources() {
        // §8.1 末行：HPROF 无等待历史。三源 + 自述 + Unknown 五值里没有 HPROF。
        assert!(hprof_is_not_a_lock_event_source());
        assert_eq!(LockEventSource::ALL.len(), 5);
        assert!(!LockEventSource::SPEC_TAGS
            .iter()
            .any(|tag| tag.contains("HPROF")));
        assert!(measured(0).is_measured(), "0 是合法观测值，与缺段不同型");
    }

    #[test]
    fn conflicting_lock_identities_make_the_graph_unusable() {
        // 同一地址挂两个 LockId ⇒ §10.3 的「锁标识冲突不可消解」。
        let first = lock(10, "0xc0ffee00", LockType::Monitor);
        let mut second = Lock::new(lock_id(11), "0xc0ffee00", LockType::ExplicitLock);
        second.object_reference.clone_from(&first.object_reference);
        let locks = vec![first, second];
        let index = LockIndex::build(&locks);
        assert_eq!(index.conflicts, 1);
        let at = Timestamp::from_unix_millis(1_000);
        let input = NormalizeInput {
            observed_at: &at,
            jfr_events: &[],
            dump_lines: &[],
            ownable: &OwnableSection::measured(Vec::new()),
            index: &index,
            confidence: Confidence::CERTAIN,
        };
        let ledger = normalize(&input);
        assert_eq!(ledger.completeness(), CollectionCompleteness::Unusable);
        assert_eq!(
            ledger.deadlock_grade_ceiling(),
            DeadlockGrade::IncompleteGraph,
            "身份都不可信时不得给出任何死锁结论档"
        );
    }
}
