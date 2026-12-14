//! `thread` 域的报告 DTO（C10 / **D-338** 自 `application/src/thread_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::thread::{…}` 保留既有路径。

use jpa_kernel::ExitCode;

/// 来源与口径段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct DumpSourceSummary {
    pub file: String,
    pub snapshot_count: usize,
    pub thread_blocks: usize,
    pub distinct_threads: usize,
    pub duplicate_names: usize,
    pub jdk_major: Option<u32>,
    pub pid: Option<u64>,
    pub lock_count: usize,
    pub lock_event_count: usize,
    pub ownable_sections: usize,
    pub ownable_entries: usize,
    /// ownable 段是否为采集缺口（缺段 ≠ 条目为 0）
    pub ownable_is_gap: bool,
    pub ownable_absent_reason: Option<&'static str>,
    pub jvm_declared_deadlock_sections: u64,
    pub jvm_declared_deadlock_total: Option<u64>,
    pub event_source_counts: Vec<(String, usize)>,
    /// 归一层产出的事件总数（与 `lock_event_count` 同值，但来自账本而不是实体列表）
    pub normalized_events: usize,
    /// 句式不认识的行数（§8.4：不得就近归到最近的一类）
    pub unsupported_line_count: usize,
    /// 找不到线程身份的锁行数
    pub unattributed_line_count: usize,
    /// 等待侧事件数
    pub wait_event_count: usize,
    /// 持有侧事件数
    pub hold_event_count: usize,
    /// `- waiting to lock` 但 JVM 未声明持有者的条数（§19.7 第 5 条）
    pub wait_without_declared_holder: usize,
    /// 同一锁地址指向多个持有者的冲突次数（宁可报冲突不静默择一）
    pub identity_conflicts: usize,
    /// 归一层报出的采集完备度
    pub normalization_completeness: &'static str,
    /// 归一层报出的死锁等级上限
    pub normalization_grade_ceiling: &'static str,
}

/// 生命周期段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LifecycleSummary {
    /// 只有单份快照时为 `true`：此时没有任何迁移可谈，本段只出状态分布
    pub single_snapshot: bool,
    pub before_threads: usize,
    pub after_threads: usize,
    pub window_ms: Option<u64>,
    pub state_changed: usize,
    pub unchanged: usize,
    pub appeared: usize,
    pub vanished: usize,
    pub ambiguous_name: usize,
    pub creation_unobserved: usize,
    pub partial_at_start: usize,
    /// 「消失 ⇒ 终止」的条数——恒 0，非 0 即缺陷（JPA-02-006 §21.2 第 3 条）
    pub absence_derived_terminations: usize,
    pub observation_and_inference_separated: bool,
    pub ambiguous_transitions_are_unpaired: bool,
    pub state_counts: Vec<(String, usize)>,
    pub transitions: Vec<TransitionSummary>,
    /// L3：逐线程的 `cpu=` / `elapsed=` 状态量（按 cpu 降序的 Top-N）。
    ///
    /// 整段 `Option` + `skip_serializing_if`：旧版 JSON 消耗方拿不到该键时行为不变。
    /// 现场痛点是这两个值只存在于原文、需手工抠——本次进产品输出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<Vec<ThreadTimingRow>>,
    /// `threads` 是否因 Top-N 上限被截（非 `true` 时就是全量）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_are_top_n: Option<bool>,
    /// 至少有项计数的线程总数（`threads.len()` ≤ 本值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_with_counters: Option<usize>,
}

/// 一条线程的运行时计数行（L3）。
///
/// 两个计时都是**状态量**（累计值），不是事件时刻：不得拿它算采样间隔，也不得
/// 拿它当 dump 内的事件时间对齐（JPA-02-011 §5.4）。因此行内只给原值 + 来源档位，
/// 不给「忙/闲」「是否热」一类结论。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ThreadTimingRow {
    pub name: String,
    pub state: &'static str,
    pub cpu_time_ms: Option<u64>,
    pub elapsed_ms: Option<u64>,
    /// 计数来源档位（`Observed` = dump 头行字面量解析得到）
    pub source: &'static str,
}

/// 单条迁移（只出前 `top` 条，全量走 JSON 的 `transitions`）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TransitionSummary {
    pub thread: String,
    pub kind: &'static str,
    pub from_state: Option<&'static str>,
    pub to_state: Option<&'static str>,
    pub quality: String,
    pub method: String,
    pub confidence: f32,
    pub basis: String,
}

/// 虚拟线程段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct VirtualThreadSummary {
    pub virtual_threads: usize,
    pub carrier_threads: usize,
    pub mounted_carriers: usize,
    pub snapshot_count: usize,
    /// 单份快照 ⇒ 任何挂载时长都给不出（R-62）
    pub durations_are_derivable: bool,
    pub bounds_total: String,
    pub pinning_still_pinned: usize,
    pub pinning_frame_hits: usize,
    /// 身份违规清单（`audit_identity` 原样带出）
    pub identity_violations: Vec<String>,
    pub tid_overlap_proves_identity: bool,
    pub carrier_cpu_is_attributable: bool,
    pub note: String,
}

/// 线程池段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct PoolSummary {
    pub pools: Vec<PoolRow>,
    /// 只有线程维度证据时的置信度上限（`PoolReuseConstraint::CEILING`）
    pub evidence_ceiling: String,
    pub may_exceed_ceiling: bool,
    /// 六项池计数是否全缺（线程文本给不出它们，恒 `true` 是事实而不是缺陷）
    pub counters_all_absent: bool,
    pub absent_field_count: usize,
    pub saturation_verdict: String,
    pub saturation_shapes: Vec<String>,
    pub unbounded_backlog_is_not_rejection_risk: bool,
    pub counter_evidence: String,
}

/// 一个池的线程侧画像。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct PoolRow {
    pub key: String,
    pub type_label: String,
    pub thread_count: usize,
    pub states: Vec<(String, usize)>,
    /// M1：产出这个键的命名模式原文（`*`/`#` 通配，非正则）。
    ///
    /// 退回通用切分或落入 `(ungrouped…)` 时为 `None` —— 没命中的东西不能伪装成命中。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

impl PoolRow {
    /// 「命名模式」列的取值：说清这个池键是怎么来的。
    ///
    /// 括号开头的键说明两种切分都没命中，写成「通用切分」会把
    /// 「认不出」读成「按通用规则认出来了」。
    #[must_use]
    pub fn pattern_cell(&self) -> &str {
        match self.pattern.as_deref() {
            Some(pattern) => pattern,
            None if self.key.starts_with('(') => "未分组",
            None => "通用切分",
        }
    }
}

/// 栈观测段（**M1** 痛点 5、6、7、8）：一次扫描的汇总 + 逐线程行。
///
/// 本段只回答「栈里看见了什么」：等待形态分桶、命中的中间件包前缀、两类帧是否同栈。
/// 没有任何「因此线程被卡住 / 连接池耗尽」的推论——那属于根因层且受
/// `JPA-04-012 §16.5` 的闸门约束。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct StackObservationSummary {
    /// 本次扫描过的线程块数（每一份快照均计入，不只最后一份）
    pub scanned_threads: usize,
    /// 扫描的栈帧总数
    pub scanned_frames: usize,
    /// 栈顶等待形态 → 线程条数（最后一份快照，按机器标签稳定排序）
    pub wait_buckets: Vec<(String, usize)>,
    /// 组件指纹 → 命中的线程条数
    pub components: Vec<(String, usize)>,
    /// 同栈共现的线程条数（`co_occurrence == true` 的行数）
    pub co_occurrence_threads: usize,
    /// 逐线程的栈模式观测行（按头行累计 cpu 降序，Top-N）
    pub observations: Vec<StackPatternRow>,
    /// `observations` 是否因 Top-N 上限被截
    pub truncated: bool,
    /// 命中已知池命名模式的线程条数（M1 痛点 8 的分组口径）
    pub pool_pattern_hits: usize,
    /// 调用方补充的池命名模式（原样回显，便于复现分组结果）
    pub extra_pool_prefixes: Vec<String>,
    /// 口径说明（与 `note` 同位：不进判定，只说怎么读的）
    pub note: String,
}

/// 一条线程的栈模式观测行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct StackPatternRow {
    pub thread: String,
    /// 栈顶等待形态的机器标签（`SOCKET_READ` 一类）
    pub wait_bucket: &'static str,
    /// 这条栈命中的组件标签（声明序）
    pub components: Vec<String>,
    /// 模式机器名（`transaction_boundary_with_remote_io_frames`）
    pub pattern: &'static str,
    pub transactional_frame_idx: Option<usize>,
    pub remote_io_frame_idx: Option<usize>,
    /// 两类帧是否同栈（事实字段，不是判定）
    pub co_occurrence: bool,
    /// 依据原文（命中了哪两帧 / 没命中哪一侧）
    pub basis: String,
}

/// 死锁段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct DeadlockSummary {
    pub cycle_count: usize,
    pub cycle_thread_count: usize,
    pub grade: &'static str,
    pub graph_completeness: &'static str,
    pub excluded_edge_count: u64,
    pub holder_conflict_count: u64,
    pub unresolvable_thread_count: u64,
    pub dangling_edge_count: u64,
    pub budget_valid: bool,
    pub truncated: bool,
    pub jvm_self_report_sections: u64,
    pub agrees_with_jvm_self_report: bool,
    pub negative_is_assertable: bool,
    pub single_snapshot_ceiling: &'static str,
    pub counter_evidence: String,
    pub cycles: Vec<CycleSummary>,
}

/// 一个环的逐跳。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct CycleSummary {
    pub grade: &'static str,
    pub deadlock_type: String,
    pub node_count: usize,
    pub hop_count: usize,
    pub edge_count: usize,
    pub counter_evidence: String,
    pub self_report: String,
}

/// 两次快照按（线程名, 栈顶帧）配对的横向对比（**M3**）。
///
/// 本结构是 `jpa-application` 从 `jpa_analysis_thread::timeline::ThreadDiff`
/// 折出来的产品视图——`jpa-report` 不依赖 `jpa-analysis-thread`（Cargo.toml
/// 写明的三条依赖纪律之一），所以差值算在 application，这里只摆事实。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ThreadCrossDumpSection {
    /// 基线侧标签（第一个入参那一侧）
    pub baseline_label: String,
    /// 对比侧标签
    pub current_label: String,
    /// 差分行（变化优先度排序后截断的 Top-N）
    pub rows: Vec<ThreadDeltaRow>,
    /// 截断前的总行数
    pub total_rows: usize,
    /// 未列出的行数（截断必须披露）
    pub truncated_rows: usize,
    /// 各形态档的行数（按机器标签）
    pub verdict_counts: Vec<(&'static str, usize)>,
    pub baseline_thread_count: usize,
    pub current_thread_count: usize,
    pub thread_count_delta_signed: i64,
    /// 栈顶等待桶在两次的读数差
    pub wait_bucket_deltas: Vec<WaitBucketDeltaRow>,
    /// 可比性档（取两侧更严的一档）
    pub comparability: String,
    /// 基线侧时刻反而更晚：只披露、不换序
    pub swapped: bool,
    /// 口径说明
    pub note: String,
}

/// 一个（线程名, 栈顶帧）键的差分行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ThreadDeltaRow {
    pub name: String,
    /// 栈顶帧；无栈为 `null`（**不等于**「没在等」）
    pub stack_top_frame: Option<String>,
    pub baseline_occurrences: Option<u64>,
    pub current_occurrences: Option<u64>,
    pub occurrences_delta_signed: i64,
    /// 该侧观测到的等待形态标签集（去重升序）；长度 > 1 = 同键一组的形态不齐
    pub baseline_wait_buckets: Vec<&'static str>,
    pub current_wait_buckets: Vec<&'static str>,
    pub baseline_cpu_time_ms: Option<u64>,
    pub current_cpu_time_ms: Option<u64>,
    /// 任一侧缺头行计数则为 `null`，不当 0 算
    pub cpu_time_delta_signed: Option<i64>,
    /// `SAME_POSITION | MOVED | BASELINE_ONLY | CURRENT_ONLY`
    pub verdict: &'static str,
}

/// 一个等待桶在两次的读数。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct WaitBucketDeltaRow {
    pub bucket: &'static str,
    pub baseline_threads: usize,
    pub current_threads: usize,
    pub threads_delta_signed: i64,
}

/// `jpa thread` 的完整产物。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ThreadAnalysisReport {
    pub source: DumpSourceSummary,
    pub lifecycle: LifecycleSummary,
    pub virtual_threads: VirtualThreadSummary,
    pub pools: PoolSummary,
    pub deadlock: DeadlockSummary,
    /// M1：栈顶分桶 / 组件指纹 / 栈模式观测（四剖面与 `report generate` 共用同一份）。
    ///
    /// 整段 `Option` + `skip_serializing_if`：文本里没有栈帧时不产出该键，
    /// 旧版 JSON 消耗方行为不变。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacks: Option<StackObservationSummary>,
    /// M3：两次快照按（线程名, 栈顶帧）配对的横向对比。
    ///
    /// 只在确实拿到两份快照时产出；`None` 时本键不进 JSON，单快照输出逐字节不变。
    /// 它与 `lifecycle` 的迁移段不是同一件事：那边按线程名配对且看状态，
    /// 本段按（名字, 栈顶帧）配对且看形态构成。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cross_dump: Option<ThreadCrossDumpSection>,
    pub disclaimers: Vec<String>,
    /// 关联置信度上限（人读标签；三处入口同一个词）
    pub confidence_limit: String,
    pub partial: bool,
    pub notes: Vec<String>,
    pub exit_code: ExitCode,
}
