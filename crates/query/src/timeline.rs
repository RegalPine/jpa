//! WP-P3-005：JFR 事件时间线查询（计划 §8 的 005 项）。
//!
//! ## 只做 §12.2 里已有的那一类查询
//!
//! 时间线**不是**第十二类查询——`QueryKind::ALL` 的基数由 `tests/limits.rs` 锁定，
//! 规范原文就是十一类。时间线是 [`QueryKind::TimeRange`]（落地表 `event_record`）
//! 的一个**受约束视图**：固定列条件 + 时间排序 + 分组投影。所以本模块构造的是
//! `QueryRequest`，不新增枚举分支，也不自己算 `OFFSET`（分页三分的实现在
//! `jpa-data-access`，两处各写一份迟早分叉——lib 顶部第 1 条已说明理由）。
//!
//! ## 排序键必须补 `id` 末位
//!
//! 只按 `event_time` 排序在 OFFSET 翻页下是不安全的：同一毫秒内 JFR 可以有几十条
//! 事件，SQLite 对这些行的相对顺序没有承诺，第 2 页与第 3 页的边界就会**重复或漏掉**
//! 同毫秒的行。这正是本 crate 文档里点名的「最难查的那类 bug」。补上主键末位以后
//! 排序是全序，翻页才叫翻页。
//!
//! ## 读侧分类只有一条路
//!
//! 点的类别来自 `jpa_data_access::stored_event(row)`——即 WP-P3-004 写进
//! `metadata_json.normalized_event` 的那个领域对象，用的是映射层的同一份分类表。
//! 查询侧另写一套 `JFR_EVENT → EventCategory` 判断的话，写与读就会漂移，表现为
//! 「时间线里的 GC 事件与导入汇总的条数对不上」。没有规范化对象的行**不冒充事件**：
//! 它们是样本桶与未命中桶的原文行，计入 [`TimelineOutcome::unaccounted_events`]。
//!
//! ## chunk 边界与 tick→epoch 的判据（计划 §8 三条断言的落点）
//!
//! - **单调**：按请求方向统计逆序对 [`TimelineOutcome::inversions`]；
//! - **不重不漏**：行主键唯一（[`TimelineOutcome::duplicates`]）＋各 chunk 的点数
//!   之和等于带 chunk 的点数（[`TimelineOutcome::partition_is_exact`]）；
//! - **tick→epoch 一致**：事件时刻必须落在它所属 chunk 的 epoch 窗口内
//!   （[`TimelineOutcome::window_violations`]）。chunk 的窗口来自 chunk 头
//!   （`start_tick + clock_frequency → epoch`，JPA-02-011 §5.3），事件时刻来自同一
//!   套 tick→epoch 换算，两者不一致就说明有一处换算用错了频率或基准。
//!   唯一的例外是**毫秒截断**：窗口上下界与事件时刻各自独立地从纳秒 floor 到毫秒，
//!   因此贴边的末位事件可以比 `start + duration` 晚 1 ms。这 1 ms 单列记账
//!   （[`TimelineOutcome::window_edge_rounding`]）而不是算越界，也不算静默放过——
//!   换算真错时的量级是 10^3 倍以上，1 ms 的贴边与它在数值上没有可比性。

use std::collections::BTreeMap;

use jpa_data_access::PageMode;
use jpa_domain::event::{EventCategory, UnifiedEvent};
use jpa_kernel::{JpaError, QualityState, WorkspaceId};
use jpa_storage::{ColumnFilter, EntityRow, FieldValue, FilterOp, SortSpec};

use crate::limits::{CancelToken, QueryLimits};
use crate::request::{QueryKind, QueryRequest};
use crate::service::{QueryOutcome, QueryService};

/// `event_record.event_type` 的两种载体行（其余类型与时间线无关）。
const EVENT_ROW: &str = "JFR_EVENT";
/// chunk 摘要行：时间窗与边界的唯一权威来源。
const CHUNK_ROW: &str = "JFR_CHUNK";
/// chunk 事件名的固定前缀（`normalizer.rs` 里写成 `jfr.Chunk#{index}`）。
const CHUNK_NAME_PREFIX: &str = "jfr.Chunk#";

/// 窗口越界判定的毫秒截断容差（模块头「tick→epoch 一致」那条有适用边界的说明）。
pub const EPOCH_TRUNCATION_TOLERANCE_MS: i64 = 1;

/// 时间线分组维度（计划 §8「排序 / 过滤 / 分组 / 时间范围」里的分组）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimelineGroup {
    /// 不分组：全部点进一个桶
    None,
    /// 按事件类别分组（GC / 线程 / 锁 / 类加载 / Safepoint / JIT）
    Category,
    /// 按 chunk 分组——边界审查的默认视角
    Chunk,
    /// 按线程分组（无法归属的点落在 `NO-THREAD`）
    Thread,
}

impl TimelineGroup {
    /// 规范无关的稳定标签（分组键的一部分）。
    pub const fn label(self) -> &'static str {
        match self {
            TimelineGroup::None => "none",
            TimelineGroup::Category => "category",
            TimelineGroup::Chunk => "chunk",
            TimelineGroup::Thread => "thread",
        }
    }

    /// 全部分组维度（守护用例逐条走一遍用）。
    pub const ALL: [TimelineGroup; 4] = [
        TimelineGroup::None,
        TimelineGroup::Category,
        TimelineGroup::Chunk,
        TimelineGroup::Thread,
    ];
}

/// 排序方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimelineOrder {
    /// 时间升序（默认，符合「往回翻是更早」的读图习惯）
    TimeAsc,
    /// 时间降序（取最近 N 条）
    TimeDesc,
}

/// 事件来自哪条解码通道（provenance 在查询侧的投影）。
///
/// 三态必须可区分：`cross-check` 的对照结论不是交付数据，混进时间线就会把
/// 「与 `jfr summary` 对过账」当成「这条事件是这么回事」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SourceChannel {
    /// 自研解码（主路径）
    NativeParser,
    /// 外部 `jfr print --json`（兜底路径）
    ExternalTool,
    /// 交叉校验通道（不作为交付数据）
    CrossCheck,
    /// 行里没有可辨识的 provenance
    Unknown,
}

impl SourceChannel {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            SourceChannel::NativeParser => "native-parser",
            SourceChannel::ExternalTool => "external-tool",
            SourceChannel::CrossCheck => "cross-check",
            SourceChannel::Unknown => "unknown",
        }
    }

    /// 从落库行的 `attributes_json.provenance` 判定。
    #[must_use]
    pub fn of_row(row: &EntityRow) -> Self {
        let text = attribute(row, "provenance").unwrap_or_default();
        if text.contains(Self::NativeParser.label()) {
            Self::NativeParser
        } else if text.contains(Self::CrossCheck.label()) {
            Self::CrossCheck
        } else if text.contains(Self::ExternalTool.label()) {
            Self::ExternalTool
        } else {
            Self::Unknown
        }
    }
}

/// 时间线查询参数。
#[derive(Debug, Clone)]
pub struct TimelineQuery {
    workspace_id: WorkspaceId,
    asset_id: Option<String>,
    categories: Vec<EventCategory>,
    window: Option<(i64, i64)>,
    group: TimelineGroup,
    order: TimelineOrder,
    page: PageMode,
    limits: QueryLimits,
}

impl TimelineQuery {
    /// 新建时间线查询：默认全量、升序、不分组、OFFSET 首页、默认预算。
    #[must_use]
    pub fn new(workspace_id: WorkspaceId) -> Self {
        Self {
            workspace_id,
            asset_id: None,
            categories: Vec::new(),
            window: None,
            group: TimelineGroup::None,
            order: TimelineOrder::TimeAsc,
            page: PageMode::first_page(),
            limits: QueryLimits::default(),
        }
    }

    /// 限定到某个数据资产（一次导入）。不限定会把工作区里所有导入的事件混在一条
    /// 时间线上——那是三个 JVM 的时间线，不是一个。
    #[must_use]
    pub fn for_asset(mut self, asset_id: impl Into<String>) -> Self {
        self.asset_id = Some(asset_id.into());
        self
    }

    /// 只看这些类别（空表示不过滤）。
    #[must_use]
    pub fn of_categories(mut self, categories: impl IntoIterator<Item = EventCategory>) -> Self {
        self.categories = categories.into_iter().collect();
        self
    }

    /// 时间窗（Unix 毫秒，闭区间）。
    #[must_use]
    pub fn within(mut self, start: i64, end: i64) -> Self {
        self.window = Some((start, end));
        self
    }

    /// 分组维度。
    #[must_use]
    pub fn grouped_by(mut self, group: TimelineGroup) -> Self {
        self.group = group;
        self
    }

    /// 排序方向。
    #[must_use]
    pub fn ordered(mut self, order: TimelineOrder) -> Self {
        self.order = order;
        self
    }

    /// 分页形态。带自定义排序时只能是 OFFSET（游标形态按 `rowid` 推进，与时间排序
    /// 同时存在会得到「按 A 推进、按 B 展示」的错页），本层直接拒绝而不是悄悄丢排序。
    #[must_use]
    pub fn with_page(mut self, page: PageMode) -> Self {
        self.page = page;
        self
    }

    /// 指定预算。
    #[must_use]
    pub fn with_limits(mut self, limits: QueryLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 分组维度。
    #[must_use]
    pub const fn group(&self) -> TimelineGroup {
        self.group
    }

    /// 排序方向。
    #[must_use]
    pub const fn order(&self) -> TimelineOrder {
        self.order
    }

    /// 编译成 §12.2 的时间范围请求（本模块唯一的取数入口，便于断言下推形态）。
    #[must_use]
    pub fn request(&self) -> QueryRequest {
        let mut request = QueryRequest::new(QueryKind::TimeRange, self.workspace_id)
            // 时间线只关心两类载体行；类型表 / 摘要 / 交叉校验行不进时间线，
            // 但它们是 `event_record` 里真实存在的行，因此用列条件下推而不是
            // 取回来再丢弃——后者会把预算花在没人看的行上。
            .with_filter(ColumnFilter {
                column: "event_type".to_string(),
                op: FilterOp::In(vec![
                    FieldValue::Text(EVENT_ROW.to_string()),
                    FieldValue::Text(CHUNK_ROW.to_string()),
                ]),
            });
        if let Some(asset) = &self.asset_id {
            request = request.with_filter(ColumnFilter::text("asset_id", asset.clone()));
        }
        if let Some((start, end)) = self.window {
            request = request.with_time(start, end);
        }
        let (primary, tie) = match self.order {
            TimelineOrder::TimeAsc => (SortSpec::asc("event_time"), SortSpec::asc("id")),
            TimelineOrder::TimeDesc => (SortSpec::desc("event_time"), SortSpec::asc("id")),
        };
        request
            .with_order(primary)
            .with_order(tie)
            .with_page(self.page.clone())
            .with_limits(self.limits.clone())
    }

    /// 类别过滤为什么不在 SQL 里：`event_record.event_type` 存的是**载体记录类型**
    /// （`JFR_EVENT`），事件类别在 `metadata_json.normalized_event` 里，SQLite 侧
    /// 没有可下推的列。本层因此在内存里过滤，并把这件事显式说给调用方——
    /// 「按类别过滤」与「按时间窗过滤」的开销不是一个量级。
    #[must_use]
    pub fn filter_note(&self) -> Option<&'static str> {
        if self.categories.is_empty() {
            None
        } else {
            Some("类别过滤在内存侧进行（类别不是可下推列），预算按取回行数计")
        }
    }
}

/// 时间线上的一个点。
#[derive(Debug, Clone, PartialEq)]
pub struct TimelinePoint {
    /// 落库行主键（去重与回溯的锚）
    pub row_id: String,
    /// 事件时刻（Unix 毫秒）。只有已归一到 epoch 的时间才会成为点
    pub at: i64,
    /// 结束时刻（带时长的事件才有）
    pub end: Option<i64>,
    /// 事件类别（来自 WP-P3-004 的映射，不是本层重算）
    pub category: EventCategory,
    /// 原始事件类型名
    pub name: Option<String>,
    /// 所属 chunk 序号（外部工具通道没有）
    pub chunk: Option<u32>,
    /// 线程归属列
    pub thread: Option<String>,
    /// 解码通道
    pub channel: SourceChannel,
    /// 质量状态
    pub quality: QualityState,
    /// 规范化后的领域事件本体（分组与展示要用的字段都在里面）
    pub event: UnifiedEvent,
}

/// 一个 chunk 的 epoch 时间窗（来自 chunk 头）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkWindow {
    /// chunk 序号
    pub index: u32,
    /// 摘要行主键
    pub row_id: String,
    /// 起始时刻（Unix 毫秒）
    pub start: i64,
    /// 结束时刻（chunk 头没给时长时为 `None`）
    pub end: Option<i64>,
}

/// 一条越界证据：事件时刻不在所属 chunk 的窗口内。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowViolation {
    /// 越界点所在行
    pub row_id: String,
    /// 所属 chunk
    pub chunk: u32,
    /// 事件时刻
    pub at: i64,
    /// chunk 窗口
    pub window: (i64, Option<i64>),
    /// 早于窗口起点还是晚于终点
    pub side: ViolationSide,
    /// 超出窗口多少毫秒（必然大于 [`EPOCH_TRUNCATION_TOLERANCE_MS`]，否则不会成案）。
    /// 带上它是为了让「差 1 ms 的截断」与「差 10 分钟的时基错误」在证据里一眼可辨——
    /// 只报「越界」会让人以为所有越界同等严重。
    pub overflow_ms: i64,
}

/// 越界方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ViolationSide {
    /// 早于 chunk 起始
    Before,
    /// 晚于 chunk 结束
    After,
}

/// 一个分组桶。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineBucket {
    /// 分组键（类别标签 / `chunk-N` / 线程号 / `ALL`）
    pub key: String,
    /// 点数
    pub points: usize,
    /// 桶内最早时刻
    pub first_at: i64,
    /// 桶内最晚时刻
    pub last_at: i64,
}

/// 时间线查询产出。
#[derive(Debug, Clone)]
pub struct TimelineOutcome {
    /// 时间线点（已按请求方向排序、已按类别过滤）
    pub points: Vec<TimelinePoint>,
    /// chunk 窗口（按序号升序）
    pub chunks: Vec<ChunkWindow>,
    /// 分组桶（按键字典序）
    pub buckets: Vec<TimelineBucket>,
    /// `JFR_EVENT` 行里没有规范化对象的条数（样本桶 / 未命中桶的原文行）
    pub unaccounted_events: usize,
    /// `JFR_CHUNK` 行里给不出可用窗口的条数（名字不带序号或没有 epoch 起点）
    pub chunk_rows_without_window: usize,
    /// 被类别过滤掉的点数（必须记账，否则「过滤后变少」与「取数变少」无法区分）
    pub filtered_out: usize,
    /// 时间戳未归一因而没有成为点的规范化事件条数
    pub without_time: usize,
    /// 相对请求方向的逆序对数（0 = 跨 chunk 单调）
    pub inversions: usize,
    /// 重复行主键数
    pub duplicates: usize,
    /// 相邻两个**有归属**的点分属不同 chunk 的次数（边界审查的计数基准）
    pub transitions: usize,
    /// 事件时刻落在所属 chunk 窗口之外的证据
    pub window_violations: Vec<WindowViolation>,
    /// 落在窗口边界外侧但在毫秒截断容差之内的点数（如实记账，不当成通过）
    pub window_edge_rounding: usize,
    /// 底层一次查询的完整产出（预算、状态、定位、下推证据的唯一真相在这里）
    pub query: QueryOutcome,
}

impl TimelineOutcome {
    /// 跨 chunk 是否时间单调。
    #[must_use]
    pub fn is_monotonic(&self) -> bool {
        self.inversions == 0 && self.duplicates == 0
    }

    /// 各 chunk 的点数（不含无 chunk 归属的点）。
    #[must_use]
    pub fn points_per_chunk(&self) -> BTreeMap<u32, usize> {
        let mut out = BTreeMap::new();
        for point in &self.points {
            if let Some(index) = point.chunk {
                *out.entry(index).or_insert(0) += 1;
            }
        }
        out
    }

    /// chunk 归属是否恰好划分了所有带归属的点（不重不漏的划分侧）。
    #[must_use]
    pub fn partition_is_exact(&self) -> bool {
        let owned: usize = self.points.iter().filter(|p| p.chunk.is_some()).count();
        self.points_per_chunk().values().sum::<usize>() == owned
    }

    /// 没有 chunk 归属的点数（回落外部工具通道的如实记账）。
    #[must_use]
    pub fn points_without_chunk(&self) -> usize {
        self.points.iter().filter(|p| p.chunk.is_none()).count()
    }

    /// 出现过的解码通道集合。
    #[must_use]
    pub fn channels(&self) -> BTreeMap<&'static str, usize> {
        let mut out = BTreeMap::new();
        for point in &self.points {
            *out.entry(point.channel.label()).or_insert(0) += 1;
        }
        out
    }

    /// 某个 chunk 的全部点。
    #[must_use]
    pub fn points_of_chunk(&self, index: u32) -> Vec<&TimelinePoint> {
        self.points
            .iter()
            .filter(|point| point.chunk == Some(index))
            .collect()
    }

    /// 一行摘要，供报告与 CLI。
    pub fn summary(&self) -> String {
        format!(
            "时间线: {} 点 / {} chunk, 分组 {}, 逆序 {}, 重复 {}, 越界 {}(贴边 {}), {}",
            self.points.len(),
            self.chunks.len(),
            self.buckets.len(),
            self.inversions,
            self.duplicates,
            self.window_violations.len(),
            self.window_edge_rounding,
            self.query.status.describe()
        )
    }
}

impl QueryService {
    /// 执行一次时间线查询。
    ///
    /// 取数一律走 [`QueryService::drain`]：预算的六项限制、时间/取消命中时
    /// 「已取回页钳在剩余额度内交付」这条 P2 收尾契约都在那里。本层**不**自己
    /// 循环翻页——写第二套推进逻辑就等于给分页语义两个真相。
    pub fn timeline(
        &self,
        query: &TimelineQuery,
        cancel: &CancelToken,
    ) -> Result<TimelineOutcome, JpaError> {
        let request = query.request();
        let outcome = self.drain(&request, cancel)?;
        let mut points: Vec<TimelinePoint> = Vec::new();
        let mut chunks: Vec<ChunkWindow> = Vec::new();
        let mut unaccounted_events = 0_usize;
        let mut chunk_rows_without_window = 0_usize;
        let mut without_time = 0_usize;
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut duplicates = 0_usize;
        for row in &outcome.rows {
            let row_id = row.text("id").unwrap_or_default().to_string();
            if !seen.insert(row_id.clone()) {
                duplicates += 1;
                continue;
            }
            if row.text("event_type").unwrap_or_default() == CHUNK_ROW {
                // 解不出窗口的 chunk 行也必须记账：`continue` 而不计数会让
                // 「取回行数 = 各桶之和」这条闭合等式凭空少几行。
                match chunk_window(row) {
                    Some(window) => chunks.push(window),
                    None => chunk_rows_without_window += 1,
                }
                continue;
            }
            let Some(event) = jpa_data_access::stored_event(row) else {
                // 没有规范化对象的 `JFR_EVENT` 行：它已经落进样本桶或未命中桶，
                // 时间线不能拿原文行冒充一个统一事件。
                unaccounted_events += 1;
                continue;
            };
            let Some(at) = event_millis(&event) else {
                without_time += 1;
                continue;
            };
            points.push(TimelinePoint {
                row_id,
                at,
                // 终点取原文行的 `end_time` 列：它由写入侧从载荷自带的 duration 算出
                // （`import_pipeline::time_of`），本层不拿首尾时间反推时长
                // （JPA-02-012 对 `duration` 的同一约束）。
                end: row.integer("end_time").filter(|end| *end > at),
                category: event.event_type,
                name: event.event_name.clone(),
                chunk: chunk_index_of(row),
                thread: optional_text(row, "thread_id"),
                channel: SourceChannel::of_row(row),
                quality: event.quality,
                event,
            });
        }
        // 类别过滤在内存侧：见 `TimelineQuery::filter_note`
        let mut filtered_out = 0_usize;
        if !query.categories.is_empty() {
            let wanted = query.categories.clone();
            points.retain(|point| {
                let keep = wanted.contains(&point.category);
                if !keep {
                    filtered_out += 1;
                }
                keep
            });
        }
        chunks.sort_by_key(|window| window.index);
        // 三个判定只需要（时刻 / chunk 归属 / 行主键），因此这里把点拆成最小输入
        // 再算：拿 `TimelinePoint` 当参数的话，层内用例就得先伪造一个完整的
        // `UnifiedEvent` 才能测越界与逆序判定（而这两个判定恰恰最容易错）。
        let times: Vec<i64> = points.iter().map(|point| point.at).collect();
        let inversions = count_inversions(&times, query.order);
        // 只在「有 chunk 归属」的子序列上数切换：无归属的点（外部工具通道）当邻域
        // 会把 `0 → 无 → 0` 算成两次切换，那不再是在看 chunk 边界。
        let owned: Vec<u32> = points.iter().filter_map(|point| point.chunk).collect();
        let transitions = owned.windows(2).filter(|pair| pair[0] != pair[1]).count();
        let (window_violations, window_edge_rounding) = check_chunk_windows(
            points
                .iter()
                .map(|point| (point.row_id.as_str(), point.chunk, point.at)),
            &chunks,
        );
        let buckets = build_buckets(&points, query.group);
        Ok(TimelineOutcome {
            points,
            chunks,
            buckets,
            unaccounted_events,
            chunk_rows_without_window,
            filtered_out,
            without_time,
            inversions,
            duplicates,
            transitions,
            window_violations,
            window_edge_rounding,
            query: outcome,
        })
    }
}

// --------------------------------------------------------------------------------------
// 内部：行 → 点/窗口
// --------------------------------------------------------------------------------------

/// 读 `attributes_json` 里的一个字段（解析器随原文落库的属性）。
fn attribute(row: &EntityRow, key: &str) -> Option<String> {
    let raw = row.text("attributes_json")?;
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn optional_text(row: &EntityRow, column: &str) -> Option<String> {
    row.text(column)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

/// chunk 摘要行 → epoch 窗口。
fn chunk_window(row: &EntityRow) -> Option<ChunkWindow> {
    let name = row.text("event_name").unwrap_or_default();
    let index = name.strip_prefix(CHUNK_NAME_PREFIX)?.parse::<u32>().ok()?;
    let start = row.integer("event_time")?;
    Some(ChunkWindow {
        index,
        row_id: row.text("id").unwrap_or_default().to_string(),
        start,
        end: row.integer("end_time").filter(|end| *end > start),
    })
}

/// 事件行的 chunk 序号（外部工具通道没有这个字段，返回 `None` 是如实记账）。
fn chunk_index_of(row: &EntityRow) -> Option<u32> {
    attribute(row, "chunk_index").and_then(|text| text.parse::<u32>().ok())
}

/// 事件的 epoch 毫秒：只认已归一到 Unix 时间的点。
///
/// 映射层在时间未知时造的是 `RawUnit::Unknown + TimeScale::Unknown` 的显式形态
/// （见 `entity_store::jfr::unknown_timestamp`），这里靠 `unix_millis()` 把它挡在
/// 时间线之外，而不是拿入库时刻补一个假点。
fn event_millis(event: &UnifiedEvent) -> Option<i64> {
    event
        .timestamp
        .event_time
        .unix_millis()
        .filter(|_| event.timestamp.event_time.is_normalized())
}

/// 逆序对数（相对请求方向）。输入是已按请求方向排好的时刻序列。
fn count_inversions(times: &[i64], order: TimelineOrder) -> usize {
    times
        .windows(2)
        .filter(|pair| match order {
            TimelineOrder::TimeAsc => pair[1] < pair[0],
            TimelineOrder::TimeDesc => pair[1] > pair[0],
        })
        .count()
}

/// 事件时刻是否落在所属 chunk 的 epoch 窗口内（容差外的才算越界）。
///
/// 返回 `(越界证据, 贴边但在截断容差内的点数)`：第二项是记账而不是丢弃，
/// 否则「1 ms 容差」会变成一条谁能悄悄放过多少点的口子。
fn check_chunk_windows<'a>(
    points: impl Iterator<Item = (&'a str, Option<u32>, i64)>,
    chunks: &[ChunkWindow],
) -> (Vec<WindowViolation>, usize) {
    if chunks.is_empty() {
        return (Vec::new(), 0);
    }
    let mut rounding = 0_usize;
    let violations = points
        .filter_map(|(row_id, index, at)| {
            let index = index?;
            let window = chunks.iter().find(|chunk| chunk.index == index)?;
            // 上界缺失时只能卡下界；两侧取更近的那一侧的超出量
            let (side, overflow_ms) = match (at < window.start, window.end) {
                (true, _) => (ViolationSide::Before, window.start - at),
                (false, Some(end)) if at > end => (ViolationSide::After, at - end),
                _ => return None,
            };
            if overflow_ms <= EPOCH_TRUNCATION_TOLERANCE_MS {
                rounding += 1;
                return None;
            }
            Some(WindowViolation {
                row_id: row_id.to_string(),
                chunk: index,
                at,
                window: (window.start, window.end),
                side,
                overflow_ms,
            })
        })
        .collect();
    (violations, rounding)
}

/// 分组桶。
fn build_buckets(points: &[TimelinePoint], group: TimelineGroup) -> Vec<TimelineBucket> {
    // 先用三元组累计再成桶：`or_insert_with` 里拿不到当前点的 `at` 以外的信息，
    // 直接构造 `TimelineBucket` 会把「初始化」与「累加」混成一个分支。
    let mut map: BTreeMap<String, (usize, i64, i64)> = BTreeMap::new();
    for point in points {
        let entry = map
            .entry(bucket_key(point, group))
            .or_insert((0, point.at, point.at));
        entry.0 += 1;
        entry.1 = entry.1.min(point.at);
        entry.2 = entry.2.max(point.at);
    }
    map.into_iter()
        .map(|(key, (points, first_at, last_at))| TimelineBucket {
            key,
            points,
            first_at,
            last_at,
        })
        .collect()
}

fn bucket_key(point: &TimelinePoint, group: TimelineGroup) -> String {
    match group {
        TimelineGroup::None => "ALL".to_string(),
        TimelineGroup::Category => category_tag(point.category),
        TimelineGroup::Chunk => match point.chunk {
            Some(index) => format!("chunk-{index}"),
            None => "chunk-unknown".to_string(),
        },
        TimelineGroup::Thread => point
            .thread
            .clone()
            .unwrap_or_else(|| "NO-THREAD".to_string()),
    }
}

/// 类别的序列化标签（与 §8.8 原文一致，不另发明一套名字）。
fn category_tag(category: EventCategory) -> String {
    serde_json::to_value(category)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "UNKNOWN".to_string())
}

#[cfg(test)]
mod tests;
