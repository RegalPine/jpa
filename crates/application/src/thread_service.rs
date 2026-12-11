//! 线程分析用例（P6 计划 §Stage 6.2，WP-P6-001~003 + WP-P3-010/011 的产品出口）。
//!
//! 与 [`crate::memory_service`] / [`crate::gc_service`] 同层同范式：判定全在这里，
//! `app-cli` / `app-desktop` 只做输入输出适配（DoD1），因此两个入口不可能对同一份
//! Thread Dump 给出不同的等待图或不同的死锁候选数。
//!
//! # 入口为什么是 `--file` 而不是 DatasetId
//!
//! 与 **D-87** 同因：线程实体落库要等 `entity_store` 的图侧通道，本轮 thread /
//! lock / trace 三个 service 一律接受文件路径现读现算。差别在于本层的读取通道是
//! **解析层门面**（`jpa_data_format::thread_dump`）而不是自写行扫描——
//! `parser-thread-dump` 已把线程头、四类锁句、ownable 段、死锁段解析成
//! [`jpa_data_format::thread_dump::ThreadBlock`]，本层只做「解析结构 → 领域实体」的
//! 一次映射。Stage 4 在 `analysis-thread/tests/common` 里那份手写读取器是给
//! golden 对账用的独立通道（R-23：期望值不得从被测实现回读），与本层不构成两份真相。
//!
//! # 四条硬纪律（P6 计划 §Stage 4 / §Stage 6.2，逐条有断言）
//!
//! 1. **单次快照不断言长期阻塞**：`snapshot_count < 2` 时死锁等级封顶
//!    [`jpa_analysis_thread::deadlock::SINGLE_SNAPSHOT_CEILING`]，报告首段必须出现
//!    [`ThreadService::disclaimers`] 的第一条。
//! 2. **观测与推断分离**：生命周期迁移是**推断**结果（对齐键是线程名，不是 tid），
//!    每条带关联方法与置信度；本层把 [`LifecycleReport::observation_and_inference_are_separated`]
//!    的结果原样带到产品字段，不在这里改判。
//! 3. **缺段读 ABSENT 不读 0**：`jcmd Thread.print` 不输出 `Locked ownable
//!    synchronizers:` 段（POC-12 实测 jcmd 两段 **0**、`jstack -l` 各 **1** 条，
//!    入口文档 R-31），因此本层按「文本里有没有这一句」而不是「条目是否为空」来
//!    给 [`Presence`]，缺段落 [`AbsentReason::CapabilityMissing`]。
//! 4. **tid 不证身份**：虚拟线程与载体线程的编号空间真实交叠（POC-11 实测四例），
//!    所以差分一律按名配对、歧义名不配对；本层把
//!    [`jpa_analysis_thread::virtual_threads::tid_overlap_proves_identity`] 恒 `false`
//!    写进产品字段，不给调用方覆盖入口。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use jpa_analysis_lock::normalize::{
    self, DumpLockForm, DumpLockLine, LockIndex, OwnableEntry, OwnableSection,
};
use jpa_analysis_thread::lifecycle::{self, DiffInput, LifecycleReport, Snapshot};
use jpa_analysis_thread::pool::{self, PoolTrend};
use jpa_analysis_thread::virtual_threads::{self, MountLedger};
use jpa_analysis_thread::{deadlock, wait_graph};
use jpa_data_format::thread_dump::{split_lines, split_snapshots, MonitorKind, ThreadState};
use jpa_domain::ids::{LockId, ThreadId as EntityThreadId, ThreadPoolId};
use jpa_domain::lock::{CollectionCompleteness, DeadlockCandidate, Lock, LockEvent, LockType};
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::thread::{
    JavaThreadState, Thread, ThreadId as LogicalThreadId, ThreadLifecycleStage, ThreadStateCensus,
    ThreadStateObservation, ThreadType,
};
use jpa_kernel::{
    ClockDomainId, Confidence, ExitCode, JpaError, JvmInstanceId, QualityState, RawUnit, TimeScale,
    Timestamp, Uuid,
};

use crate::service::ApplicationService;
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::thread::{
    CycleSummary, DeadlockSummary, DumpSourceSummary, LifecycleSummary, PoolRow, PoolSummary,
    ThreadAnalysisReport, TransitionSummary, VirtualThreadSummary,
};

/// `Locked ownable synchronizers:` 段标记（与 `parser-thread-dump::grammar` 同字面）。
///
/// 这里必须自己搜一次文本而不是只看 `ThreadBlock::ownable_synchronizers` 是否为空：
/// 空向量同时对应「有这段但没有条目」与「根本没有这段」，而这两者对死锁判定的含义
/// 相反（JPA-04-007 §8.2）。
const OWNABLE_SECTION_MARKER: &str = "Locked ownable synchronizers:";

/// 免责段一：单次快照不断言长期阻塞（JPA-04-007 §11.2、JPA-02-006 §21.4 第 5 条）。
pub const SINGLE_SNAPSHOT_DISCLAIMER: &str =
    "单次 Thread Dump 只给瞬时等待环，本工具因此只输出「死锁候选」，不断言任何线程长期阻塞或被卡住；\
     采样窗口不等于线程生命周期。";

/// 免责段二：时间重叠 ≠ 因果（JPA-04-009 §11、P6 计划 §Stage 6.2）。
pub const OVERLAP_IS_NOT_CAUSALITY_DISCLAIMER: &str =
    "跨域同窗（线程 / 锁 / Profile / GC / Span）只披露共现次数与依据，不推断因果；\
     时间重叠不是调用关系，也不是因果关系。";

/// 免责段三：已观测与推断分区（JPA-02-006 §3.6）。
pub const OBSERVED_VS_INFERRED_DISCLAIMER: &str =
    "本报告的关联与迁移结论分「已观测」与「推断」两桶输出，各自带依据与置信度；\
     无法关联者保持 unlinked，不补齐、不伪造、不把缺失读成不存在。";

/// 三条免责段的固定顺序（报告与 CLI 摘要都必须按此顺序前置）。
#[must_use]
pub fn disclaimers() -> [&'static str; 3] {
    [
        SINGLE_SNAPSHOT_DISCLAIMER,
        OVERLAP_IS_NOT_CAUSALITY_DISCLAIMER,
        OBSERVED_VS_INFERRED_DISCLAIMER,
    ]
}

/// 线程分析的入口旋钮（CLI `jpa thread *` 与 Desktop 共用）。
#[derive(Debug, Clone)]
pub struct ThreadAnalyzeOptions {
    /// 主 Thread Dump 文本路径（一份文件里可以有多份快照，按 `Full thread dump` 切分）
    pub file: PathBuf,
    /// 第二份快照路径；`None` 时只用主文件里切出的快照
    pub second_file: Option<PathBuf>,
}

impl Default for ThreadAnalyzeOptions {
    fn default() -> Self {
        Self {
            file: PathBuf::new(),
            second_file: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 解析层 → 领域实体（三个 service 共用）
// ---------------------------------------------------------------------------

/// FNV-1a 128 位：把「线程名 / 锁地址」稳定映射成实体身份。
///
/// 不用随机 UUID：同一份 dump 在不同次运行里必须指认同一个线程，否则「按内容定位」
/// 只是注释里的一句话（Stage 4 的 golden 对账同此口径）。
fn fnv128(tag: &str, value: &str) -> u128 {
    const PRIME: u128 = 0x0000_0100_0000_0000_0000_0000_0000_01b3;
    let mut hash: u128 = 0xcbf2_9ce4_8422_2325_86c4_291c_c542_8afa;
    for byte in tag
        .bytes()
        .chain(std::iter::once(b':'))
        .chain(value.bytes())
    {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

pub(crate) fn entity_thread_id(name: &str) -> EntityThreadId {
    EntityThreadId::from_uuid(Uuid::from_u128(fnv128("thread", name)))
}

pub(crate) fn entity_lock_id(address: &str) -> LockId {
    LockId::from_uuid(Uuid::from_u128(fnv128("lock", address)))
}

/// 解析器状态七档 → 领域状态六档 + Unknown。
///
/// 逐档映射而不是 `as`：`New` 与 `Unknown` 在两侧都存在但语义不同（前者是 JVM
/// 明确写了 `java.lang.Thread.State: NEW`，后者是没写状态行）。
fn domain_state(state: ThreadState) -> JavaThreadState {
    match state {
        ThreadState::New => JavaThreadState::New,
        ThreadState::Runnable => JavaThreadState::Runnable,
        ThreadState::Blocked => JavaThreadState::Blocked,
        ThreadState::Waiting => JavaThreadState::Waiting,
        ThreadState::TimedWaiting => JavaThreadState::TimedWaiting,
        ThreadState::Terminated => JavaThreadState::Terminated,
        ThreadState::Unknown => JavaThreadState::Unknown,
    }
}

/// 生命周期阶段由观测状态推出（JPA-02-006 §7.1 的阶段与 §8.1 的状态不是一一对应，
/// 这里只取规范给了的那部分：无状态行 ⇒ `Unknown`）。
fn lifecycle_stage(state: Option<ThreadState>) -> ThreadLifecycleStage {
    match state {
        Some(ThreadState::New) => ThreadLifecycleStage::Started,
        Some(ThreadState::Runnable) => ThreadLifecycleStage::Runnable,
        Some(ThreadState::Blocked) => ThreadLifecycleStage::Blocked,
        Some(ThreadState::Waiting) => ThreadLifecycleStage::Waiting,
        Some(ThreadState::TimedWaiting) => ThreadLifecycleStage::TimedWaiting,
        Some(ThreadState::Terminated) => ThreadLifecycleStage::Terminated,
        Some(ThreadState::Unknown) | None => ThreadLifecycleStage::Unknown,
    }
}

/// 线程名 → 主类型。双路径判定（POC-11 §276 要求两侧都有实现）：
/// 标记优先（名字里的 `virtual-` / `VirtualThread`），缺失退回栈帧。
fn thread_type(name: &str, frames_mention_virtual: bool) -> ThreadType {
    if name.starts_with("virtual-") || name.contains("VirtualThread") || frames_mention_virtual {
        ThreadType::Virtual
    } else if is_internal_thread(name) {
        ThreadType::Internal
    } else {
        ThreadType::Platform
    }
}

/// JVM 内部线程名单（`"VM Thread"` 一类不带 `#javaThreadId` 的头）。
fn is_internal_thread(name: &str) -> bool {
    matches!(
        name,
        "VM Thread"
            | "VM Periodic Task Thread"
            | "G1 Service"
            | "G1 Main Marker"
            | "Reference Handler"
            | "Finalizer"
            | "Signal Dispatcher"
    ) || name.starts_with("GC Thread#")
        || name.starts_with("G1 Conc#")
        || name.starts_with("G1 Refine#")
        || name.starts_with("CompilerThread")
}

/// 一份 dump 的领域化产物：三个 service 的共同输入。
///
/// 之所以把「线程 / 锁 / 事件 / 等待图」放在一起而不是各算各的：`thread deadlock`、
/// `lock contention`、`trace link` 必须看到**同一张图**，分别建图会出现「同一份数据
/// 两个等待边数」的分裂。
pub(crate) struct DumpBundle {
    /// 参与本次分析的快照份数（一份文件里的多份快照也计数）
    pub snapshot_count: usize,
    /// 主文件路径（错误归属与报告来源字段用它）
    pub file_label: String,
    /// 本次观测归属的 JVM 实例身份（按主文件内容派生，跨运行稳定）
    pub jvm: JvmInstanceId,
    /// 全部快照的线程实体（按快照序拼接）
    pub threads: Vec<Thread>,
    /// 逐快照的线程清单（生命周期差分的输入）
    pub snapshots: Vec<Snapshot>,
    /// 锁实体（按对象地址去重）
    pub locks: Vec<Lock>,
    /// 三源归一后的锁事件
    pub events: Vec<LockEvent>,
    /// 由事件建的等待图
    pub built: wait_graph::BuiltGraph,
    /// 归一账本的口径计数
    pub ledger: LedgerFacts,
    /// JVM 自述的死锁段数（`Found one Java-level deadlock` 出现次数）
    pub self_report_sections: u64,
    /// JVM 自述的死锁总数（`Found N deadlock.`）；未写为 `None`
    pub declared_total: Option<u64>,
    /// JDK 主版本号（标题行给出；`None` = 标题行缺失）
    pub jdk_major: Option<u32>,
    /// 首行 PID
    pub pid: Option<u64>,
    /// `Locked ownable synchronizers:` 段出现次数（**不是**条目数）
    pub ownable_sections: usize,
    /// ownable 段里的持有条目数
    pub ownable_entries: usize,
    /// 线程块总数（跨快照）
    pub thread_blocks: usize,
    /// 最后一份快照的状态分布
    pub state_counts: Vec<(JavaThreadState, usize)>,
    /// 最后一份快照按池名分组的线程数（池键 → 条数）
    pub pool_groups: Vec<(String, usize)>,
    /// 判为虚拟线程的条数（最后一份快照）
    pub virtual_threads: usize,
    /// 栈里出现 `parkOnCarrierThread` 的条数（pinning 的文本侧线索，只作下界）
    pub pinned_frame_hits: usize,
    /// 名字重复的线程条数（同名多线程 ⇒ 差分不配对）
    pub duplicate_names: usize,
    /// 逐快照的「等待中的 (线程名, 锁地址)」集合下标与快照 `observed_at` 对齐。
    ///
    /// 之所以按**名字 + 地址**而不是按实体标识存：两份快照里同名线程会指认成同一个
    /// 实体（`lifecycle::diff` 的对齐规则），但重复等待关系的判定要求「同一关系在两次
    /// 观测里都成立」，用集合交集表达最直接（JPA-04-007 §9.1 第三行）。
    pub wait_pairs: Vec<BTreeSet<(String, String)>>,
    /// 逐快照时间行原文解出的朴素 epoch 纳秒（无时区口径）；解不出为 `None`。
    ///
    /// 它是 §9.1 第三行「快照间隔」的唯一出处。用 `None` 而不是拿序号补一个间隔，
    /// 是因为序号间隔是文档结构而不是观测量。
    pub snapshot_naive_ns: Vec<Option<i64>>,
}

/// 归一账本里要进产品视图的那几项。
#[derive(Debug, Clone)]
pub(crate) struct LedgerFacts {
    pub events: usize,
    pub unsupported_count: usize,
    pub unattributed_count: usize,
    pub wait_count: usize,
    pub hold_count: usize,
    pub wait_without_declared_holder: usize,
    pub identity_conflicts: usize,
    pub ownable_is_gap: bool,
    pub ownable_absent_reason: Option<&'static str>,
    pub completeness: &'static str,
    pub grade_ceiling: &'static str,
    pub source_counts: Vec<(String, usize)>,
}

impl DumpBundle {
    /// 读文件 → 解析 → 领域化 → 归一 → 建图。
    ///
    /// 任何一步的失败都映射到 `JpaError`，由入口层翻退出码；本函数不吞错也不降级，
    /// 「读不到文件」与「读到但没锁行」是两件必须可分的事。
    pub(crate) fn load(options: &ThreadAnalyzeOptions) -> Result<Self, JpaError> {
        let operation = "thread.analyze";
        let mut inputs: Vec<(PathBuf, String)> = Vec::new();
        for path in Some(&options.file)
            .into_iter()
            .chain(options.second_file.as_ref())
        {
            let text = fs::read_to_string(path).map_err(|error| {
                JpaError::invalid_input(format!("无法读取 {}: {error}", path.display()))
                    .with_operation(operation.to_string())
            })?;
            inputs.push((path.clone(), text));
        }
        if inputs.is_empty() {
            return Err(JpaError::invalid_input("没有可用的 Thread Dump 文件")
                .with_operation(operation.to_string()));
        }

        let jvm = JvmInstanceId::from_uuid(Uuid::from_u128(fnv128("jvm-dump", &inputs[0].1)));
        let mut out = DumpBundle {
            snapshot_count: 0,
            file_label: inputs[0].0.display().to_string(),
            jvm,
            threads: Vec::new(),
            snapshots: Vec::new(),
            locks: Vec::new(),
            events: Vec::new(),
            built: wait_graph::BuiltGraph {
                graph: empty_graph(),
                provenance: BTreeMap::new(),
                dangling_edge_count: 0,
                holder_conflict_count: 0,
                unresolvable_thread_count: 0,
            },
            ledger: LedgerFacts {
                events: 0,
                unsupported_count: 0,
                unattributed_count: 0,
                wait_count: 0,
                hold_count: 0,
                wait_without_declared_holder: 0,
                identity_conflicts: 0,
                ownable_is_gap: false,
                ownable_absent_reason: None,
                completeness: "PARTIAL",
                grade_ceiling: "CANDIDATE",
                source_counts: Vec::new(),
            },
            self_report_sections: 0,
            declared_total: None,
            jdk_major: None,
            pid: None,
            ownable_sections: 0,
            ownable_entries: 0,
            thread_blocks: 0,
            state_counts: Vec::new(),
            pool_groups: Vec::new(),
            virtual_threads: 0,
            pinned_frame_hits: 0,
            duplicate_names: 0,
            wait_pairs: Vec::new(),
            snapshot_naive_ns: Vec::new(),
        };

        // 第一趟：线程实体 + 地址集合 + 锁行原文（owned，供第二趟借出 &str）。
        let mut addresses: BTreeSet<String> = BTreeSet::new();
        let mut lock_rows: Vec<RawLockRow> = Vec::new();
        let mut ownable_rows: Vec<RawOwnableRow> = Vec::new();
        let mut last_snapshot: Vec<Thread> = Vec::new();

        for (path, text) in &inputs {
            let lines = split_lines(text);
            let parsed = split_snapshots(&lines);
            if out.jdk_major.is_none() {
                out.jdk_major = parsed.first().and_then(|s| s.jdk_major);
                out.pid = parsed.first().and_then(|s| s.pid);
            }
            out.ownable_sections += text.matches(OWNABLE_SECTION_MARKER).count();
            out.self_report_sections += parsed
                .iter()
                .map(|snapshot| snapshot.deadlocks.len() as u64)
                .sum::<u64>();
            out.declared_total = parsed
                .iter()
                .filter_map(|snapshot| snapshot.deadlock_declared_total)
                .next()
                .or(out.declared_total);

            for snapshot in &parsed {
                out.snapshot_count += 1;
                let naive_ns = timeline_naive_ns(snapshot.time_raw);
                let observed_at = match naive_ns {
                    Some(value) => Timestamp::from_raw(
                        value,
                        RawUnit::Nanosecond,
                        ClockDomainId::new("threaddump:time-line"),
                        TimeScale::SourceRelative,
                    ),
                    None => document_anchor(snapshot.index),
                };
                out.snapshot_naive_ns.push(naive_ns);
                let mut snapshot_wait_pairs: BTreeSet<(String, String)> = BTreeSet::new();
                let mut snapshot_threads = Vec::with_capacity(snapshot.blocks.len());
                let mut seen: BTreeSet<String> = BTreeSet::new();
                for block in &snapshot.blocks {
                    let name = block.header.name.clone();
                    if !seen.insert(name.clone()) {
                        out.duplicate_names += 1;
                    }
                    out.thread_blocks += 1;
                    let mentions_virtual = block
                        .frames
                        .iter()
                        .any(|frame| frame.method.contains("VirtualThread"));
                    let pinned = block
                        .frames
                        .iter()
                        .any(|frame| frame.method.contains("parkOnCarrierThread"));
                    if pinned {
                        out.pinned_frame_hits += 1;
                    }
                    let state = block.java_state;
                    let entity = make_thread(
                        &name,
                        &nvm_label(path, snapshot.index, &name),
                        block,
                        state,
                        mentions_virtual,
                        observed_at.clone(),
                        &out.jvm,
                    );
                    if state == Some(ThreadState::Unknown) || state.is_none() {
                        // 无状态行不是 UNKNOWN 状态，而是「没观测到」：实体保持
                        // last_observation = None，交给差分层报 unobserved。
                    }
                    for row in collect_lock_rows(block, &entity.id) {
                        if let Some(address) = row.address.clone() {
                            addresses.insert(address);
                        }
                        lock_rows.push(row);
                    }
                    for row in collect_ownable_rows(block, &entity.id) {
                        if let Some(address) = row.address.clone() {
                            addresses.insert(address);
                        }
                        out.ownable_entries += 1;
                        ownable_rows.push(row);
                    }
                    for line in block
                        .waiting_to_lock
                        .iter()
                        .chain(&block.waiting_on)
                        .chain(&block.parking_on)
                    {
                        snapshot_wait_pairs.insert((name.clone(), line.address.to_string()));
                    }
                    out.threads.push(entity.clone());
                    snapshot_threads.push(entity);
                }
                out.snapshots.push(Snapshot {
                    observed_at,
                    threads: snapshot_threads.clone(),
                });
                out.wait_pairs.push(snapshot_wait_pairs);
                last_snapshot = snapshot_threads;
            }
        }

        out.locks = addresses
            .iter()
            .map(|addr| make_lock(addr.as_str()))
            .collect();
        let index = LockIndex::build(&out.locks);

        // 第二趟：把 owned 原文借给解析层的输入结构。
        let dump_lines: Vec<DumpLockLine<'_>> = lock_rows
            .iter()
            .map(|row| DumpLockLine {
                thread: row.thread,
                form: row.form,
                address: row.address.as_deref(),
                class: row.class.as_deref(),
                holder_declared: row.holder.as_deref(),
                lineno: row.lineno,
                raw: &row.raw,
            })
            .collect();
        let ownable_entries: Vec<OwnableEntry<'_>> = ownable_rows
            .iter()
            .map(|row| OwnableEntry {
                thread: row.thread,
                address: row.address.as_deref(),
                class: row.class.as_deref(),
                lineno: row.lineno,
                raw: &row.raw,
            })
            .collect();
        let ownable = if out.ownable_sections > 0 {
            OwnableSection::measured(ownable_entries)
        } else {
            // jcmd Thread.print 整段不输出（R-31）：这是采集能力缺口，不是「没有持锁」。
            OwnableSection::absent(AbsentReason::CapabilityMissing)
        };
        let observed_at = out.snapshots.last().map_or_else(
            || document_anchor(0),
            |snapshot| snapshot.observed_at.clone(),
        );
        let ledger = normalize::normalize(&normalize::NormalizeInput {
            observed_at: &observed_at,
            jfr_events: &[],
            dump_lines: &dump_lines,
            ownable: &ownable,
            index: &index,
            confidence: snapshot_confidence(),
        });

        out.built = wait_graph::build(&wait_graph::GraphInput {
            threads: &out.threads,
            locks: &out.locks,
            events: &ledger.events,
            observed_at: observed_at.clone(),
            max_depth: MAX_WAIT_DEPTH,
        });
        out.events = ledger.events.clone();
        out.ledger = LedgerFacts {
            events: ledger.events.len(),
            unsupported_count: ledger.unsupported_count,
            unattributed_count: ledger.unattributed_count,
            wait_count: ledger.wait_count,
            hold_count: ledger.hold_count,
            wait_without_declared_holder: ledger.wait_without_declared_holder,
            identity_conflicts: ledger.identity_conflicts,
            ownable_is_gap: ledger.ownable_is_gap,
            ownable_absent_reason: ledger.ownable_absent_reason.map(absent_reason_label),
            completeness: completeness_label(ledger.completeness()),
            grade_ceiling: grade_label(ledger.deadlock_grade_ceiling()),
            source_counts: ledger
                .source_counts
                .iter()
                .map(|(source, count)| (format!("{source:?}"), *count))
                .collect(),
        };

        let mut grouped: BTreeMap<String, usize> = BTreeMap::new();
        let mut states: BTreeMap<JavaThreadState, usize> = BTreeMap::new();
        for thread in &last_snapshot {
            if thread.identity.thread_type == ThreadType::Virtual {
                out.virtual_threads += 1;
            }
            if let Some(observation) = &thread.last_observation {
                *states.entry(observation.observed_state).or_default() += 1;
            }
            *grouped
                .entry(pool_key(thread.thread_name.as_deref().unwrap_or("")))
                .or_default() += 1;
        }
        out.state_counts = states.into_iter().collect();
        out.pool_groups = grouped.into_iter().collect();
        Ok(out)
    }

    /// 最后一份快照的状态计数（`PoolTrend::saturation` 的佐证输入）。
    pub(crate) fn census(&self) -> Option<ThreadStateCensus> {
        let observed_at = self.snapshots.last()?.observed_at.clone();
        Some(ThreadStateCensus {
            observed_at,
            entries: self
                .state_counts
                .iter()
                .map(|(state, count)| (*state, *count as u64))
                .collect(),
            total_threads: Presence::measured(
                self.state_counts
                    .iter()
                    .map(|(_, count)| *count as u64)
                    .sum(),
            ),
            source_id: None,
            completeness: CollectionCompleteness::Partial,
            schema_version: jpa_domain::schema_version(),
        })
    }
}

/// 等待图遍历深度上界。与 `analysis-thread` 的 `MAX_CYCLE_BUDGET` 同族：
/// 真实 dump 的环长度量级是 2~10，超过几百必然是在病态图上打转。
const MAX_WAIT_DEPTH: u32 = 256;

/// 一条锁行的 owned 副本（第二趟再借出 `&str`）。
#[derive(Debug, Clone)]
struct RawLockRow {
    thread: EntityThreadId,
    form: DumpLockForm,
    address: Option<String>,
    class: Option<String>,
    holder: Option<String>,
    lineno: u64,
    raw: String,
}

/// ownable 段一条持有记录的 owned 副本。
#[derive(Debug, Clone)]
struct RawOwnableRow {
    thread: EntityThreadId,
    address: Option<String>,
    class: Option<String>,
    lineno: u64,
    raw: String,
}

fn collect_lock_rows(
    block: &jpa_data_format::thread_dump::ThreadBlock<'_>,
    id: &EntityThreadId,
) -> Vec<RawLockRow> {
    let mut out = Vec::new();
    let mut push = |kind: MonitorKind, line: &jpa_data_format::thread_dump::MonitorLine<'_>| {
        let Some(form) = dump_form(kind) else {
            return;
        };
        out.push(RawLockRow {
            thread: *id,
            form,
            address: Some(line.address.to_string()),
            class: line.class.map(str::to_string),
            holder: line.holder.as_ref().and_then(|holder| holder.name.clone()),
            lineno: line.lineno,
            raw: line.raw.to_string(),
        });
    };
    for line in &block.locked_monitors {
        push(MonitorKind::Held, line);
    }
    for line in &block.waiting_to_lock {
        push(MonitorKind::WaitingToLock, line);
    }
    for line in &block.waiting_on {
        push(MonitorKind::WaitingOn, line);
    }
    for line in &block.parking_on {
        push(MonitorKind::Parking, line);
    }
    out
}

fn collect_ownable_rows(
    block: &jpa_data_format::thread_dump::ThreadBlock<'_>,
    id: &EntityThreadId,
) -> Vec<RawOwnableRow> {
    block
        .ownable_synchronizers
        .iter()
        .map(|line| RawOwnableRow {
            thread: *id,
            address: Some(line.address.to_string()),
            class: line.class.map(str::to_string),
            lineno: line.lineno,
            raw: line.raw.to_string(),
        })
        .collect()
}

/// 解析器的四类监视器句式 → 归一层句式。两者一一对应，没有就近归类。
fn dump_form(kind: MonitorKind) -> Option<DumpLockForm> {
    match kind {
        MonitorKind::Held => Some(DumpLockForm::Locked),
        MonitorKind::WaitingToLock => Some(DumpLockForm::WaitingToLock),
        MonitorKind::WaitingOn => Some(DumpLockForm::WaitingOn),
        MonitorKind::Parking => Some(DumpLockForm::ParkingToWaitFor),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_thread(
    name: &str,
    _observation_tag: &str,
    block: &jpa_data_format::thread_dump::ThreadBlock<'_>,
    state: Option<ThreadState>,
    mentions_virtual: bool,
    observed_at: Timestamp,
    jvm: &JvmInstanceId,
) -> Thread {
    let logical = LogicalThreadId {
        jvm_instance_id: *jvm,
        // `#36` 缺失（JVM 内部线程）时不猜号，落 0 并保留名字用于展示：
        // 身份按名对齐的规则在 `lifecycle::diff` 里，本层不另建一套。
        jvm_thread_id: block.header.java_thread_id.unwrap_or(0),
        thread_type: thread_type(name, mentions_virtual),
        native_thread_id: block
            .header
            .native_thread_id
            .as_deref()
            .and_then(|value| value.parse::<u64>().ok()),
    };
    let mut entity = Thread::new(entity_thread_id(name), logical);
    entity.thread_name = Some(name.to_string());
    entity.daemon = block.header.daemon;
    entity.priority = block.header.priority;
    entity.is_internal = is_internal_thread(name);
    entity.lifecycle_state = lifecycle_stage(state);
    if let Some(state) = state {
        entity.last_observation = Some(ThreadStateObservation::new(
            id_tag("obs", name, &observed_at),
            entity.identity.clone(),
            domain_state(state),
            observed_at,
            QualityState::Observed,
            snapshot_confidence(),
        ));
    }
    entity
}

fn make_lock(address: &str) -> Lock {
    let mut lock = Lock::new(entity_lock_id(address), address, LockType::Unknown);
    lock.object_reference = Some(address.to_string());
    lock
}

fn make_pool(
    key: &str,
    count: usize,
    observed_at: &Timestamp,
) -> jpa_domain::thread::ThreadPoolSnapshot {
    let label = pool::normalize_pool_type(key);
    jpa_domain::thread::ThreadPoolSnapshot {
        observation_id: id_tag("pool", key, observed_at),
        pool: jpa_domain::thread::ThreadPool {
            id: ThreadPoolId::from_uuid(Uuid::from_u128(fnv128("pool", key))),
            pool_name: Some(key.to_string()),
            pool_type: Some(label.normalized.clone()),
            runtime_id: None,
            // 线程维度只给得出「在池的线程条数」：core/max/active/queue/completed/
            // rejected 六项一律 ABSENT，读成 0 就是 §7.1 点名的错误。
            current_size: Presence::measured(count as u64),
            ..jpa_domain::thread::ThreadPool::new(ThreadPoolId::from_uuid(Uuid::from_u128(fnv128(
                "pool", key,
            ))))
        },
        observed_at: observed_at.clone(),
        queue_bound: jpa_domain::thread::QueueBound::Unknown,
        source_id: None,
        completeness: CollectionCompleteness::Partial,
        schema_version: jpa_domain::schema_version(),
    }
}

fn id_tag(tag: &str, key: &str, at: &Timestamp) -> String {
    let millis = at
        .unix_millis()
        .or_else(|| at.normalized_nanos().map(|ns| ns / 1_000_000))
        .unwrap_or(0);
    format!("{tag}:{key}:{millis}")
}

/// 文档内锚点：单调时钟 + JVM 域，**不可归一化到 epoch**。
///
/// Thread Dump 的时间行 `2026-01-05 10:00:00` 没有时区口径，硬套 UTC 会造一个
/// 假的绝对时刻。用单调相对锚点的好处是：所有需要绝对时间的推导（窗口时长、
/// 等待下界）都会因为 `normalized_nanos() == None` 而**主动给不出**，
/// 而不是给出一个编出来的数。
pub(crate) fn document_anchor(index: u64) -> Timestamp {
    Timestamp::from_raw(
        i64::try_from(index).unwrap_or(i64::MAX),
        RawUnit::Tick,
        ClockDomainId::new("threaddump:document"),
        TimeScale::Monotonic,
    )
}

/// 把 dump 的时间行原文解成**朴素** epoch 纳秒（`2026-12-01 10:45:26`）。
///
/// 只接受这一种字面，缺字段或越界一律 `None`：JVM 不写时区，硬按 UTC 解释会造一个
/// 假的绝对时刻；但**同一台机器上的两次时间行之差**是真实观测量，正好是
/// JPA-04-007 §9.1 第三行要的快照间隔。因此本函数返回的是朴素值，构造时刻时配
/// `SourceRelative` 尺度——它能自己和自己比，不能与绝对尺度冒充可比。
#[must_use]
pub(crate) fn timeline_naive_ns(time_raw: Option<&str>) -> Option<i64> {
    let text = time_raw?.trim();
    let (date, clock) = text.split_once(' ')?;
    let mut numbers = [0i64; 6];
    let mut taken = 0usize;
    for piece in date.split('-').chain(clock.split(':')) {
        if taken >= numbers.len() {
            return None;
        }
        numbers[taken] = piece.parse().ok()?;
        taken += 1;
    }
    if taken != numbers.len() {
        return None;
    }
    let [year, month, day, hour, minute, second] = numbers;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Civil-from-days（Howard Hinnant 算法）：把 y-m-d 换成自 1970-01-01 的天数。
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    seconds.checked_mul(1_000_000_000)
}

/// 快照型观测的置信度：一次 dump 是**直接观测**但不是**持续事实**，取 `Medium`。
fn snapshot_confidence() -> Confidence {
    Confidence::new(0.6).unwrap_or(Confidence::ZERO)
}

/// 死锁结论等级词汇（不进领域枚举，避免在应用层再建一套）。
pub(crate) fn grade_label(grade: jpa_domain::lock::DeadlockGrade) -> &'static str {
    match grade {
        jpa_domain::lock::DeadlockGrade::Confirmed => "CONFIRMED",
        jpa_domain::lock::DeadlockGrade::Candidate => "CANDIDATE",
        jpa_domain::lock::DeadlockGrade::PotentialCircularWait => "POTENTIAL_CIRCULAR_WAIT",
        jpa_domain::lock::DeadlockGrade::IncompleteGraph => "INCOMPLETE_GRAPH",
    }
}

pub(crate) fn completeness_label(completeness: CollectionCompleteness) -> &'static str {
    match completeness {
        CollectionCompleteness::Complete => "COMPLETE",
        CollectionCompleteness::Partial => "PARTIAL",
        CollectionCompleteness::Unusable => "UNUSABLE",
        CollectionCompleteness::Unknown => "UNKNOWN",
    }
}

fn absent_reason_label(reason: AbsentReason) -> &'static str {
    match reason {
        AbsentReason::CapabilityMissing => "CAPABILITY_MISSING",
        AbsentReason::NotRequested => "NOT_REQUESTED",
        AbsentReason::UnsupportedVersion => "UNSUPPORTED_VERSION",
        AbsentReason::KnownEmpty => "KNOWN_EMPTY",
        AbsentReason::Unrecorded => "UNRECORDED",
    }
}

fn nvm_label(path: &Path, snapshot_index: u64, name: &str) -> String {
    let file = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    format!("{file}#{snapshot_index}:{name}")
}

fn empty_graph() -> jpa_domain::lock::WaitForGraph {
    let mut graph =
        jpa_domain::lock::WaitForGraph::new(document_anchor(0), CollectionCompleteness::Partial);
    graph.max_depth = MAX_WAIT_DEPTH;
    graph
}

/// 线程名 → 池键。
///
/// 只做**结构切分**不做语义判断：`biz-pool-3-thread-7` → `biz-pool-3`；切不出编号尾巴
/// 的线程归 `"(ungrouped)"` 而不是硬塞进某个池。池成员关系的正牌来源是 JMX
/// `ThreadPoolMXBean`，从名字猜只能当**观测线索**——这一条写进报告的口径说明。
fn pool_key(name: &str) -> String {
    const WORKER_WORDS: [&str; 6] = [
        "thread",
        "worker",
        "PoolThread",
        "ExecutiveThread",
        "SchedulerThread",
        "SocketReader",
    ];
    let tokens: Vec<&str> = name.split('-').collect();
    if tokens.len() >= 3 {
        let last = tokens[tokens.len() - 1];
        let second = tokens[tokens.len() - 2];
        if !last.is_empty()
            && last.chars().all(|c| c.is_ascii_digit())
            && (WORKER_WORDS.contains(&second) || second.chars().all(|c| c.is_ascii_digit()))
        {
            let prefix = tokens[..tokens.len() - 2].join("-");
            if !prefix.is_empty() {
                return prefix;
            }
        }
    }
    "(ungrouped)".to_string()
}

// ---------------------------------------------------------------------------
// 产品视图（派生 Serialize，算法层中间产物不直接进契约）
// ---------------------------------------------------------------------------

/// 线程用例入口。
#[derive(Debug, Default)]
pub struct ThreadService {
    _priv: (),
}

impl ThreadService {
    /// 从 [`ApplicationService`] 构造（与 cpu/memory/gc service 同范式）。
    pub fn from_service(_service: &ApplicationService) -> Result<Self, JpaError> {
        Ok(Self { _priv: () })
    }

    /// 三条免责段（顺序固定，报告与摘要都必须前置）。
    #[must_use]
    pub fn disclaimers() -> Vec<String> {
        disclaimers().into_iter().map(str::to_string).collect()
    }

    /// 一次读完 thread dump 并出四段产品视图。
    pub fn analyze(
        &self,
        options: &ThreadAnalyzeOptions,
    ) -> Result<ThreadAnalysisReport, JpaError> {
        let bundle = DumpBundle::load(options)?;
        let observed_at = bundle.snapshots.last().map_or_else(
            || document_anchor(0),
            |snapshot| snapshot.observed_at.clone(),
        );
        let census = bundle.census();

        // 1) 生命周期差分：取最后两份快照（多于两份时更靠后的那一对才是「当前」）。
        let diff: Option<LifecycleReport> = if bundle.snapshots.len() >= 2 {
            let count = bundle.snapshots.len();
            Some(lifecycle::diff(&DiffInput {
                before: &bundle.snapshots[count - 2],
                after: &bundle.snapshots[count - 1],
                window_start: None,
            }))
        } else {
            None
        };

        // 2) 虚拟线程身份审计。
        let intervals: Vec<jpa_domain::thread::MountInterval> = Vec::new();
        let violations = virtual_threads::audit_identity(&bundle.threads, &intervals);
        let ledger = MountLedger::new(intervals, None, bundle.snapshot_count);
        let bounds = ledger.bounds_total();

        // 3) 池趋势：线程文本只能给 current_size，其余六项 ABSENT。
        let trend = PoolTrend::new(
            bundle
                .pool_groups
                .iter()
                .map(|(key, count)| make_pool(key, *count, &observed_at))
                .collect(),
        );
        let external = pool::ExternalEvidence::default();
        let verdict = trend.saturation(census.as_ref(), &external);
        let ceiling = pool::thread_only_evidence_ceiling();

        // 4) 等待图与死锁候选。
        let detected = deadlock::detect(&deadlock::DeadlockInput {
            built: &bundle.built,
            snapshot_count: bundle.snapshot_count as u64,
            jvm_self_report_sections: Some(bundle.self_report_sections),
            threads: &bundle.threads,
            locks: &bundle.locks,
        });
        let grade = detected
            .candidates
            .first()
            .map(|candidate| candidate.grade)
            .unwrap_or(deadlock::SINGLE_SNAPSHOT_CEILING);

        let mut notes = Vec::new();
        if bundle.ownable_sections == 0 {
            notes.push(
                "本批文本没有 `Locked ownable synchronizers:` 段（jcmd Thread.print 不输出该段），\
                 因此 AQS 侧持有关系读 ABSENT 而不是 0，死锁等级封顶 CANDIDATE。"
                    .to_string(),
            );
        }
        if diff.is_none() {
            notes.push(
                "只有一份线程快照：生命周期差分不产出（无迁移可谈），本段只出状态分布。"
                    .to_string(),
            );
        }
        if bundle.duplicate_names > 0 {
            notes.push(format!(
                "有 {} 个线程名在同快照内重复，差分对这些名字不配对（JPA-02-006 §4.2 身份不唯一）。",
                bundle.duplicate_names
            ));
        }
        if trend.validate().is_err() {
            notes.push(
                "线程池计数全部缺失，趋势不可比较：本段只出「按名分组的线程条数」这一观测线索。"
                    .to_string(),
            );
        }

        let partial = detected.graph_completeness != CollectionCompleteness::Complete
            || bundle.ownable_sections == 0;
        let exit_code = if partial {
            ExitCode::PartialSuccess
        } else {
            ExitCode::Success
        };

        Ok(ThreadAnalysisReport {
            source: DumpSourceSummary {
                file: bundle.file_label.clone(),
                snapshot_count: bundle.snapshot_count,
                thread_blocks: bundle.thread_blocks,
                distinct_threads: bundle.threads.len(),
                duplicate_names: bundle.duplicate_names,
                jdk_major: bundle.jdk_major,
                pid: bundle.pid,
                lock_count: bundle.locks.len(),
                lock_event_count: bundle.events.len(),
                ownable_sections: bundle.ownable_sections,
                ownable_entries: bundle.ownable_entries,
                ownable_is_gap: bundle.ledger.ownable_is_gap,
                ownable_absent_reason: bundle.ledger.ownable_absent_reason,
                jvm_declared_deadlock_sections: bundle.self_report_sections,
                jvm_declared_deadlock_total: bundle.declared_total,
                event_source_counts: bundle.ledger.source_counts.clone(),
                normalized_events: bundle.ledger.events,
                unsupported_line_count: bundle.ledger.unsupported_count,
                unattributed_line_count: bundle.ledger.unattributed_count,
                wait_event_count: bundle.ledger.wait_count,
                hold_event_count: bundle.ledger.hold_count,
                wait_without_declared_holder: bundle.ledger.wait_without_declared_holder,
                identity_conflicts: bundle.ledger.identity_conflicts,
                normalization_completeness: bundle.ledger.completeness,
                normalization_grade_ceiling: bundle.ledger.grade_ceiling,
            },
            lifecycle: summarize_lifecycle(&bundle, diff.as_ref()),
            virtual_threads: VirtualThreadSummary {
                virtual_threads: bundle.virtual_threads,
                carrier_threads: bundle
                    .threads
                    .iter()
                    .filter(|thread| thread.identity.thread_type == ThreadType::Platform)
                    .count(),
                mounted_carriers: ledger.mounted_carriers().len(),
                snapshot_count: bundle.snapshot_count,
                durations_are_derivable: ledger.durations_are_derivable(),
                bounds_total: bounds.describe(),
                pinning_still_pinned: ledger.pinning().still_pinned,
                pinning_frame_hits: bundle.pinned_frame_hits,
                identity_violations: violations.iter().map(|item| format!("{item:?}")).collect(),
                tid_overlap_proves_identity: virtual_threads::tid_overlap_proves_identity(),
                carrier_cpu_is_attributable:
                    virtual_threads::carrier_cpu_is_attributable_to_virtual_thread(),
                note: "挂载时长需要跨快照的 mount/unmount 证据；单次快照只给「挂载中的载体条数」，\
                       pinning 只给下界（P6 入口文档 R-62）。"
                    .to_string(),
            },
            pools: PoolSummary {
                pools: bundle
                    .pool_groups
                    .iter()
                    .map(|(key, count)| PoolRow {
                        key: key.clone(),
                        type_label: pool::normalize_pool_type(key).normalized.clone(),
                        thread_count: *count,
                        states: Vec::new(),
                    })
                    .collect(),
                evidence_ceiling: format!("{ceiling:?}"),
                may_exceed_ceiling: pool::thread_only_evidence_may_exceed_ceiling(),
                counters_all_absent: bundle.pool_groups.iter().all(|(_, count)| *count > 0)
                    && trend.absent_field_count() > 0,
                absent_field_count: trend.absent_field_count(),
                saturation_verdict: format!("{verdict:?}"),
                saturation_shapes: verdict
                    .shapes()
                    .iter()
                    .map(|shape| format!("{shape:?}"))
                    .collect(),
                unbounded_backlog_is_not_rejection_risk: trend
                    .unbounded_backlog_is_not_rejection_risk(),
                counter_evidence: pool::pool_reuse_counter_evidence().to_string(),
            },
            deadlock: DeadlockSummary {
                cycle_count: detected.cycle_count,
                cycle_thread_count: detected.cycle_thread_count,
                grade: grade_label(grade),
                graph_completeness: completeness_label(detected.graph_completeness),
                excluded_edge_count: detected.excluded_edge_count,
                holder_conflict_count: bundle.built.holder_conflict_count,
                unresolvable_thread_count: bundle.built.unresolvable_thread_count,
                dangling_edge_count: bundle.built.dangling_edge_count,
                budget_valid: detected.budget_valid,
                truncated: detected.truncated,
                jvm_self_report_sections: bundle.self_report_sections,
                agrees_with_jvm_self_report: detected.agrees_with_jvm_self_report(),
                negative_is_assertable: detected.negative_is_assertable(),
                single_snapshot_ceiling: grade_label(deadlock::SINGLE_SNAPSHOT_CEILING),
                counter_evidence: deadlock::COUNTER_EVIDENCE.to_string(),
                cycles: detected.candidates.iter().map(summarize_cycle).collect(),
            },
            disclaimers: Self::disclaimers(),
            confidence_limit: format!("{ceiling:?}"),
            partial,
            notes,
            exit_code,
        })
    }
}

fn summarize_lifecycle(bundle: &DumpBundle, diff: Option<&LifecycleReport>) -> LifecycleSummary {
    let state_counts = bundle
        .state_counts
        .iter()
        .map(|(state, count)| (state_label(*state).to_string(), *count))
        .collect();
    let Some(report) = diff else {
        return LifecycleSummary {
            single_snapshot: true,
            before_threads: 0,
            after_threads: bundle
                .snapshots
                .last()
                .map_or(0, |snapshot| snapshot.threads.len()),
            window_ms: None,
            state_changed: 0,
            unchanged: 0,
            appeared: 0,
            vanished: 0,
            ambiguous_name: bundle.duplicate_names,
            creation_unobserved: 0,
            partial_at_start: 0,
            absence_derived_terminations: 0,
            observation_and_inference_separated: true,
            ambiguous_transitions_are_unpaired: true,
            state_counts,
            transitions: Vec::new(),
        };
    };
    LifecycleSummary {
        single_snapshot: false,
        before_threads: report.before_threads,
        after_threads: report.after_threads,
        window_ms: report.window.map(|window| window.as_millis() as u64),
        state_changed: report.count_of(lifecycle::TransitionKind::StateChanged),
        unchanged: report.count_of(lifecycle::TransitionKind::Unchanged),
        appeared: report.count_of(lifecycle::TransitionKind::Appeared),
        vanished: report.count_of(lifecycle::TransitionKind::Vanished),
        ambiguous_name: report.ambiguous_name_count,
        creation_unobserved: report.creation_unobserved,
        partial_at_start: report.partial_at_start,
        absence_derived_terminations: report.absence_derived_termination_count(),
        observation_and_inference_separated: report.observation_and_inference_are_separated(),
        ambiguous_transitions_are_unpaired: report.ambiguous_transitions_are_unpaired(),
        state_counts,
        transitions: report
            .transitions
            .iter()
            .map(|item| TransitionSummary {
                thread: item.thread_name.clone().unwrap_or_default(),
                kind: transition_kind(item.kind),
                from_state: item.from_state.map(state_label),
                to_state: item.to_state.map(state_label),
                quality: quality_label(item.quality),
                method: format!("{:?}", item.method),
                confidence: item.confidence.value(),
                basis: item.basis.clone(),
            })
            .collect(),
    }
}

fn summarize_cycle(candidate: &DeadlockCandidate) -> CycleSummary {
    CycleSummary {
        grade: grade_label(candidate.grade),
        deadlock_type: format!("{:?}", candidate.deadlock_type),
        node_count: candidate.cycle.len(),
        hop_count: candidate.hops.len(),
        edge_count: candidate.edges.len(),
        counter_evidence: candidate.counter_evidence.clone(),
        self_report: format!("{:?}", candidate.self_report),
    }
}

fn transition_kind(kind: lifecycle::TransitionKind) -> &'static str {
    match kind {
        lifecycle::TransitionKind::StateChanged => "STATE_CHANGED",
        lifecycle::TransitionKind::Unchanged => "UNCHANGED",
        lifecycle::TransitionKind::Appeared => "APPEARED",
        lifecycle::TransitionKind::Vanished => "VANISHED",
        lifecycle::TransitionKind::Ambiguous => "AMBIGUOUS",
        lifecycle::TransitionKind::Terminated => "TERMINATED",
    }
}

fn quality_label(quality: QualityState) -> String {
    format!("{quality:?}")
}

fn state_label(state: JavaThreadState) -> &'static str {
    match state {
        JavaThreadState::New => "NEW",
        JavaThreadState::Runnable => "RUNNABLE",
        JavaThreadState::Blocked => "BLOCKED",
        JavaThreadState::Waiting => "WAITING",
        JavaThreadState::TimedWaiting => "TIMED_WAITING",
        JavaThreadState::Terminated => "TERMINATED",
        JavaThreadState::Unknown => "UNKNOWN",
    }
}
