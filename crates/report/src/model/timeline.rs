//! 时间轴聚合的产品视图（**M3**，`jpa report timeline`）。
//!
//! 与同层其他 DTO 一样：**这里没有 I/O、没有解析、没有判定**。数据形状在
//! `jpa-application::timeline_service` 折好，本层只是它能被排版的那副样子。
//!
//! # 为什么这一段的输入是「已分析 JSON」而不是原始 dump
//!
//! 计划 M3 的关键决策是**不新建顶层命令**、也不把 K 份 dump 的重分析塞进
//! `memory analyze`：`--baseline` 已经明码标价「两次完整分析」。时间轴要能吃
//! **K 份**（现场是 4 份）而不吃掉 K 倍流水线，唯一的入口就是复用已经落盘的
//! 分析产物。因此本段的每个数字都能回溯到某一份 JSON 里的同名字段，
//! 时间轴本身不产生任何新观测。
//!
//! # 排轴纪律
//!
//! [`TimelineReport::ordering_basis`] 只有两档：全部输入都带
//! `header_timestamp_ms` 时是 `HEADER_TIMESTAMP`，否则是 `FILE_NAME`。
//! **没有第三档**：把「一部分有时间、一部分没有」混进时间轴排序，等于让
//! 缺时刻的那份按字符串挤到一个随机位置——那种轴比不排更危险。

use serde::Serialize;

use jpa_kernel::ExitCode;

/// 一份输入在时间轴上占的位置。
#[derive(Debug, Clone, Serialize)]
#[allow(missing_docs)]
pub struct TimelinePoint {
    /// 输入 JSON 的路径（回执，便于逐份回查）
    pub source: String,
    /// `MEMORY | THREAD | LOCK`
    pub domain: &'static str,
    /// 文件头声明的采集时刻（epoch 毫秒）；缺省 = 该份 JSON 里没写
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// 排轴后的显示标签
    pub label: String,
    // —— 内存侧读数（THREAD 点为 `None`，不是 0）——
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_nodes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreachable_nodes: Option<u64>,
    /// 不可达占比（千分比整数）；分母为 0 时 `None`，不硬算成 0
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreachable_permille: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reachable_bytes: Option<u64>,
    /// 该份 `top_classes[0]` 的类名（**不是**「最大的泄漏点」，只是直方图首档）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_class_retained: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_count: Option<u64>,
    // —— 线程侧读数（MEMORY 点为 `None`）——
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_blocks: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distinct_threads: Option<u64>,
    // —— 锁侧读数（MEMORY / THREAD 点为 `None`）——
    /// 该份认出的锁把数（`graph.lock_count`）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_count: Option<u64>,
    /// 该份进入统计的竞争条数（`contention.records`）。
    ///
    /// 这是一个**不区分等待性质**的计数：获取阻塞（`MONITOR_ENTER_CONTENTION`）
    /// 与条件等待（`CONDITION_WAIT`）在这里是同一个数。要把这一刀切开只能看锁报告
    /// 热点榜的 `wait_forms` / `acquisition_blocking_is_observed`（v2），本层不重切。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contention_records: Option<u64>,
    /// 热点榜行数（`contention.hotspots` 的长度）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotspot_locks: Option<u64>,
    /// 最挤那把锁上的不同等待者数（`max(contention.hotspots[].distinct_waiters)`）。
    /// 热点榜为空时是 `None`——「一把锁都没进榜」与「榜上有锁但都没人等」是两件事
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_distinct_waiters: Option<u64>,
}

/// 一条序列的走势行（类档或候选键在 K 份上的读数）。
#[derive(Debug, Clone, Serialize)]
#[allow(missing_docs)]
pub struct TrendRow {
    /// 走势主体的可读标识：类名，或 `启发式/类名/路径签名` 三段串
    pub key: String,
    /// 与 [`TimelineReport::points`] 同长的读数序列；该份里没有这项时为 `None`
    /// （**不是 0**：「没出现」与「降到 0」是两件事）
    pub series: Vec<Option<u64>>,
    /// `MONOTONIC_INCREASING | MONOTONIC_DECREASING | FLUCTUATING | FLAT`
    pub trend: &'static str,
    /// 末点 − 首点；只有一处读数时为 `None`
    pub delta_signed: Option<i64>,
    /// 该序列是否被 Top-N 截断影响过（截断副产物的走势不可当结论）
    pub truncated_input: bool,
}

/// 一份输入的读取回执。
#[derive(Debug, Clone, Serialize)]
#[allow(missing_docs)]
pub struct InputReceipt {
    /// 路径
    pub path: String,
    /// `MEMORY | THREAD | LOCK`
    pub domain: &'static str,
    /// 是否成功读出并纳入时间轴
    pub ok: bool,
    /// 读不出时说明缺了哪一项；读得出时说明用到的口径
    pub detail: String,
}

/// 时间轴聚合的完整产物。
#[derive(Debug, Clone, Serialize)]
#[allow(missing_docs)]
pub struct TimelineReport {
    /// 排好序的逐份读数
    pub points: Vec<TimelinePoint>,
    /// 不可达占比走势（复用内存报告的段形状，同一套标签）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reachability: Option<super::memory::ReachabilityTrendSection>,
    /// 类档走势（现场「Session 涨到 9616」那条）
    pub class_trends: Vec<TrendRow>,
    /// 候选匹配键走势（`MONOTONIC_DECREASING` 即命中反证条件）
    pub candidate_trends: Vec<TrendRow>,
    /// 排轴依据（`HEADER_TIMESTAMP | FILE_NAME`）
    pub ordering_basis: &'static str,
    /// 逐份输入的读取回执（含被跳过的，不静默丢）
    pub inputs: Vec<InputReceipt>,
    /// 口径说明
    pub notes: Vec<String>,
    /// 退出码：有输入读不出即 PARTIAL_SUCCESS，全部读不出是 DATA_INCOMPLETE
    pub exit_code: ExitCode,
}

impl TimelineReport {
    /// 纳入时间轴的内存侧份数。
    #[must_use]
    pub fn memory_count(&self) -> usize {
        self.points
            .iter()
            .filter(|point| point.domain == "MEMORY")
            .count()
    }

    /// 纳入时间轴的线程侧份数。
    #[must_use]
    pub fn thread_count(&self) -> usize {
        self.points
            .iter()
            .filter(|point| point.domain == "THREAD")
            .count()
    }

    /// 纳入时间轴的锁侧份数。
    ///
    /// 刻意不叫 `lock_count()`：那与 [`TimelinePoint::lock_count`] 撞名，而后者数的
    /// 是**一份报告里有几把锁**。份数与把数共用一个词是本层最不该犯的错。
    #[must_use]
    pub fn lock_input_count(&self) -> usize {
        self.points
            .iter()
            .filter(|point| point.domain == "LOCK")
            .count()
    }
}
