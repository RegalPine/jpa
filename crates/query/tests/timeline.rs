//! WP-P3-005 验收测试 —— 真实 JFR 录制上的时间线（计划 §8 的 005 项）。
//!
//! ## 为什么这份测试必须在真库 + 真样本上跑
//!
//! `src/timeline/tests.rs` 能证的是**请求形态**与**单行解析**，伪造不出「跨 chunk」
//! 这件事：多个 chunk 的时间基准、tick→epoch 换算、chunk 边界处的排序，只有在真实
//! recording.jfr 解出来的行上才有意义。本文件承担计划 §8 的三条断言：
//!
//! | 计划原文 | 用例 |
//! | --- | --- |
//! | 断言跨 chunk 时间单调 | `timeline_is_monotonic_across_chunks` |
//! | chunk 边界事件不重不漏 | `chunk_boundaries_neither_duplicate_nor_drop_events` |
//! | tick→epoch 换算与 JPA-02-011 一致 | `event_times_agree_with_the_chunk_epoch_windows` |
//! | 排序 / 过滤 / 分组 | `grouping_and_category_filters_account_for_every_point` |
//! | 「drain 遇时间/取消命中必须交付钳在剩余额度内的已取回页，新调用方不得重犯」 | `a_record_budget_clamps_...` + `a_deadline_hit_mid_drain_...` |
//!
//! ## 多 chunk 证据从哪来
//!
//! 仓库里的 11 份 JFR 夹具实测全部是**单 chunk**（`jfr summary` 与字节级 chunk 链
//! 两种口径一致，GD-S05 那种 3.9 MB / 60 s 的也只切 1 个 chunk）。拿单 chunk 样本
//! 跑一个叫 `timeline_is_monotonic_across_chunks` 的用例，名字本身就是假的。因此
//! 本文件把两份已归档的真实录制按 chunk 边界**字节拼接**——JFR 的多 chunk 文件本来
//! 就是 chunk 的串接，每个 chunk 自带 metadata 与常量池——构成两 chunk 录制，
//! 并用 `assert!(chunks.len() >= 2)` 把「跨 chunk」这个前提本身钉住：
//! 前提不成立时用例是红，不是默默通过。
//!
//! ## 断言口径
//!
//! 所有「条数」都以导入汇总（`ImportOutcome::summary`）为对照，而不是测试里抄一份
//! 常量——抄数字就等于给同一件事两份真相。闭合等式的形式是
//! 「取回行数 = 各桶之和」，任何一行既没成为点也没被记进某个计数，本文件就会红。

use std::path::{Path, PathBuf};

use jpa_data_access::{ImportOutcome, PageMode};
use jpa_domain::event::EventCategory;
use jpa_kernel::{PageRequest, Timestamp, WorkspaceId, MAX_PAGE_SIZE};
use jpa_query::{
    CancelToken, LimitKind, QueryLimits, QueryService, QueryStatus, TimelineGroup, TimelineOrder,
    TimelineQuery,
};
use jpa_storage::{
    ColumnFilter, DatasetType, EntityQuery, EntityRow, OpenOptions, Storage, WorkspaceLayout,
};

/// 计划 §8 指定的样本：基线录制（实测 1 个 chunk）。
const JFR: &str = "jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr";
/// 第 2 个 chunk 的来源（起始时刻晚于 [`JFR`]，拼在其后构成时间递增的多 chunk 录制）。
const JFR_TAIL: &str = "jfr/GD-S01-jdk21-darwin-arm64-baseline/raw/recording.jfr";
/// 固定的导入基准时刻，避免断言随真实时钟漂移。
const T0: i64 = 1_700_000_000_000;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

/// 一次「导入 → 可查询」的准备：时间线的输入必须是真落库的行，不是夹具常量。
struct Loaded {
    /// 只为保活：`storage` 的文件句柄指向它下面，字段先声明即先析构
    _dir: tempfile::TempDir,
    storage: Storage,
    workspace_id: WorkspaceId,
    asset_id: String,
    /// `event_record` 里本次导入的 `JFR_EVENT` 行数（导入汇总口径）
    event_rows: u64,
    /// `event_record` 里本次导入的 `JFR_CHUNK` 行数
    chunk_rows: u64,
}

impl Loaded {
    fn open() -> Self {
        Self::import(tempfile::tempdir().expect("临时目录"), &fixture(JFR))
    }

    /// 两份真实录制拼成的**两 chunk** 录制：「跳 chunk」的断言必须有真边界可跨。
    fn two_chunks() -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let mut bytes = std::fs::read(fixture(JFR)).expect("读 GD-001");
        bytes.extend_from_slice(&std::fs::read(fixture(JFR_TAIL)).expect("读 GD-S01"));
        let joined = dir.path().join("two-chunks.jfr");
        std::fs::write(&joined, bytes).expect("写合成录制");
        Self::import(dir, &joined)
    }

    fn import(dir: tempfile::TempDir, path: &Path) -> Self {
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        let workspace_id = WorkspaceId::new();
        let pipeline = jpa_data_access::ImportPipeline::new(storage.clone());
        let outcome: ImportOutcome = pipeline
            .import_file(
                path,
                workspace_id,
                DatasetType::Event,
                Timestamp::from_unix_millis(T0),
            )
            .expect("导入 JFR 录制");
        let event_rows = outcome.summary.count_of("JFR_EVENT");
        let chunk_rows = outcome.summary.count_of("JFR_CHUNK");
        Self {
            _dir: dir,
            storage,
            workspace_id,
            asset_id: outcome.asset_id,
            event_rows,
            chunk_rows,
        }
    }

    /// 时间线服务。预算不在这里——`drain()` 用的是 `request.limits`，
    /// 服务级那份只决定并发额度；把预算忘在请求上是本文件第一轮就碰到的坑。
    fn service(&self) -> QueryService {
        QueryService::new(self.storage.clone(), QueryLimits::default())
    }

    /// 绕过查询层直接数落库行（闭合等式的独立一侧，不能用 `timeline()` 的产出自证）。
    fn rows_of(&self, event_type: &str) -> Vec<EntityRow> {
        let mut out = Vec::new();
        let mut page = 1_u32;
        loop {
            let query = EntityQuery::new("event_record")
                .with_filter(ColumnFilter::text("asset_id", self.asset_id.clone()))
                .with_filter(ColumnFilter::text("event_type", event_type.to_string()))
                .with_page(PageRequest::new(page, MAX_PAGE_SIZE).expect("页参数"));
            let got = self
                .storage
                .metadata()
                .query(&query)
                .expect("查 event_record");
            let count = got.items.len();
            out.extend(got.items);
            if count < MAX_PAGE_SIZE as usize {
                break;
            }
            page += 1;
        }
        out
    }
}

/// 宽预算：完整性类用例要的是「取完」。默认 64 MiB 内存增量上限在
/// debug 测试二进制里不够用——一万多条事件行连同 `attributes_json` 与规范化
/// 对象同时驻留，光取回就超 64 MiB，于是「局部结果」被当成「全量」来断言。
fn wide_limits() -> QueryLimits {
    QueryLimits {
        max_records: 200_000,
        max_duration_ms: 60_000,
        max_scanned_bytes: 1 << 30,
        max_memory_bytes: 1 << 30,
        ..QueryLimits::default()
    }
}

/// 全量时间线：OFFSET 大页 + 宽预算，目标是「一行不漏地取回」。
fn full_timeline(loaded: &Loaded, group: TimelineGroup) -> jpa_query::TimelineOutcome {
    let service = loaded.service();
    let query = TimelineQuery::new(loaded.workspace_id)
        .for_asset(loaded.asset_id.clone())
        .grouped_by(group)
        .with_page(PageMode::Offset {
            page: 1,
            page_size: MAX_PAGE_SIZE,
        })
        .with_limits(wide_limits());
    let outcome = service
        .timeline(&query, &CancelToken::new())
        .expect("时间线查询应当成功");
    assert!(
        !outcome.query.status.is_limited(),
        "宽预算下仍被截断（{}），后面的完整性断言看的只是部分结果",
        outcome.query.status.describe()
    );
    outcome
}

#[test]
fn timeline_is_monotonic_across_chunks() {
    let loaded = Loaded::two_chunks();
    let outcome = full_timeline(&loaded, TimelineGroup::Chunk);
    eprintln!(
        "两 chunk 录制实测: 事件行 {} / chunk 行 {} / 点 {} / chunk {} / 无归属点 {}",
        loaded.event_rows,
        loaded.chunk_rows,
        outcome.points.len(),
        outcome.chunks.len(),
        outcome.points_without_chunk()
    );
    // 前提本身要钉住：只有一个 chunk 时本用例的名字就是空许诺，必须红而不是默默通过
    assert!(
        outcome.chunks.len() >= 2,
        "只解析出 {} 个 chunk 窗口，构不出「跨 chunk」：拼接失败或解析器断在 chunk 链上",
        outcome.chunks.len()
    );
    assert!(
        !outcome.points.is_empty(),
        "时间线上一个点都没有：WP-P3-004 的规范化没有落库，或载体行类型条件写错了"
    );
    assert_eq!(
        outcome.duplicates, 0,
        "同一行主键出现两次：排序不是全序，OFFSET 翻页就会重复取行"
    );
    assert_eq!(
        outcome.inversions, 0,
        "升序时间线里出现逆序对：跨 chunk 的时间没有归一到同一时基"
    );
    assert!(outcome.is_monotonic());

    // 每个 chunk 都得真的贡献点：否则「跨 chunk 单调」只是在一条
    // 单侧空集的时间线上成立，与单调无关。
    let per_chunk = outcome.points_per_chunk();
    assert_eq!(
        per_chunk.len(),
        outcome.chunks.len(),
        "有 chunk 窗口却没出现在点集里（窗口 {} 个 vs 有数据的 chunk {} 个）：第 2 个 chunk 根本没被解出来",
        outcome.chunks.len(),
        per_chunk.len()
    );
    for window in &outcome.chunks {
        assert!(
            per_chunk.contains_key(&window.index),
            "chunk {} 一个事件都没归属到",
            window.index
        );
    }
    // 跨 chunk 的硬判据：前一个 chunk 的最晚一刻必须不晚于后一个 chunk 的最早一刻。
    // 这条比「全局无逆序」更直白，因为它把责任定到具体哪两个 chunk 上。
    let mut previous: Option<(u32, i64)> = None;
    for window in &outcome.chunks {
        let points = outcome.points_of_chunk(window.index);
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            continue;
        };
        // 取 i64 而不是引用：上面的 `points` 只是一个临时集合，把两个端点抄下来
        // 后本段不再依赖它
        let (first_at, last_at) = (first.at, last.at);
        if let Some((prev_index, prev_last)) = previous {
            assert!(
                prev_last <= first_at,
                "chunk {prev_index} 的末点 {prev_last} 晚于 chunk {} 的首点 {first_at}：跨 chunk 顺序错了",
                window.index
            );
        }
        previous = Some((window.index, last_at));
    }

    // chunk 序号序列必须非降——这是「单调」在边界侧的第二个判据：时间对了但
    // 归属乱序，说明排序键与 chunk 判定用的是两套时间。
    let mut last: Option<(u32, usize)> = None;
    for (ordinal, point) in outcome.points.iter().enumerate() {
        let Some(index) = point.chunk else { continue };
        if let Some((previous, at)) = last {
            assert!(
                previous <= index,
                "chunk 归属乱序：第 {at} 点属 chunk {previous}，第 {ordinal} 点却属 chunk {index}"
            );
        }
        last = Some((index, ordinal));
    }

    // 降序方向同样成立：只测升序等于只证明了 SQL 的 `ORDER BY` 有一半。
    let service = loaded.service();
    let descending = service
        .timeline(
            &TimelineQuery::new(loaded.workspace_id)
                .for_asset(loaded.asset_id.clone())
                .ordered(TimelineOrder::TimeDesc)
                .with_page(PageMode::Offset {
                    page: 1,
                    page_size: MAX_PAGE_SIZE,
                })
                .with_limits(wide_limits()),
            &CancelToken::new(),
        )
        .expect("降序时间线");
    assert_eq!(
        descending.inversions, 0,
        "降序方向出现逆序对：`event_time DESC` 没有被下推"
    );
    assert_eq!(
        descending.points.len(),
        outcome.points.len(),
        "同一批点在两个方向上数量不同：排序影响了一致性判定"
    );
    assert_eq!(
        descending.points.first().expect("降序首点").at,
        outcome.points.last().expect("升序末点").at,
        "两个方向的首末点必须互为端点"
    );
}

#[test]
fn chunk_boundaries_neither_duplicate_nor_drop_events() {
    // 同样跑在两 chunk 录制上：单 chunk 时 `transitions + 1 == per_chunk.len()`
    // 只是 `0 + 1 == 1` 的恒等，证实不了「边界处不重不漏」。
    let loaded = Loaded::two_chunks();
    let outcome = full_timeline(&loaded, TimelineGroup::None);
    // 独立口径：直接从库里数，不用解析器的汇总计数——两者来路不同，
    // 只有同时成立才能说「落库 + 取回」都没丢行。
    assert_eq!(
        loaded.rows_of("JFR_EVENT").len() as u64,
        loaded.event_rows,
        "导入汇总与库里行数不一致（汇总 {}）",
        loaded.event_rows
    );
    assert_eq!(
        loaded.rows_of("JFR_CHUNK").len() as u64,
        loaded.chunk_rows,
        "chunk 行的汇总与库里行数不一致（汇总 {}）",
        loaded.chunk_rows
    );

    // 取回的行必须被完整划分：chunk 窗口 + 无窗口 chunk 行 + 点 + 无规范化对象 +
    // 时间未归一 + 重复。任何一项漏计，闭合等式就会差出几行。
    let accounted = outcome.chunks.len()
        + outcome.chunk_rows_without_window
        + outcome.points.len()
        + outcome.unaccounted_events
        + outcome.without_time
        + outcome.duplicates;
    assert_eq!(
        accounted,
        outcome.query.rows.len(),
        "取回 {} 行却只解释了 {accounted} 行：有一类行既没进时间线也没被记账",
        outcome.query.rows.len()
    );
    // 与导入汇总对照（独立口径：汇总来自解析器计数，不经过查询层）
    assert_eq!(
        outcome.chunks.len() + outcome.chunk_rows_without_window,
        loaded.chunk_rows as usize,
        "chunk 行取回数与导入汇总不符：载体行类型条件或资产过滤漏了行"
    );
    assert_eq!(
        outcome.points.len() + outcome.unaccounted_events + outcome.without_time,
        loaded.event_rows as usize,
        "事件行取回数与导入汇总不符：不重不漏的前提是没漏行"
    );
    // 分组划分侧：各 chunk 的点数之和 = 带 chunk 归属的点数（重复计入会让它变大）
    assert!(
        outcome.partition_is_exact(),
        "chunk 分组不是划分：某个点被算进了两个 chunk"
    );
    let per_chunk = outcome.points_per_chunk();
    assert_eq!(
        outcome.transitions + 1,
        per_chunk.len(),
        "相邻 chunk 切换次数 {} 与出现过的 chunk 数 {} 不匹配：边界处点序乱了",
        outcome.transitions,
        per_chunk.len()
    );
    for (index, points) in &per_chunk {
        assert!(*points > 0, "chunk {index} 被记为出现过却没有点");
    }
    // 每个 chunk 的点都来自那条 chunk 行，不存在的 chunk 号不许凭空出现
    let declared: Vec<u32> = outcome.chunks.iter().map(|chunk| chunk.index).collect();
    for index in per_chunk.keys() {
        assert!(
            declared.contains(index),
            "点归属的 chunk {index} 没有对应的 chunk 摘要行"
        );
    }
}

#[test]
fn event_times_agree_with_the_chunk_epoch_windows() {
    let loaded = Loaded::two_chunks();
    let outcome = full_timeline(&loaded, TimelineGroup::Chunk);
    assert!(
        outcome.window_violations.is_empty(),
        "有 {} 个事件时刻落在所属 chunk 的 epoch 窗口之外，首例 {:?}",
        outcome.window_violations.len(),
        outcome.window_violations.first()
    );
    // 贴边量必须在截断能解释的范围里：否则「零越界」可能只是容差把真错一并吞了。
    assert!(
        outcome.window_edge_rounding <= outcome.chunks.len(),
        "毫秒截断贴边点有 {} 个，而 chunk 只有 {} 个：超出『每 chunk 末位一条』的量级就不是截断",
        outcome.window_edge_rounding,
        outcome.chunks.len()
    );
    // chunk 窗口自身要自洽：序号连续、起点非降、互不重叠。
    // 这三条来自 JFR 的分片语义（后一个 chunk 的 header 在前一个之后），
    // 若 tick→epoch 用了错误的 clock_frequency，最先破的就是这里。
    let mut previous: Option<&jpa_query::ChunkWindow> = None;
    for window in &outcome.chunks {
        // 首个窗口必须是 chunk 0：拿 `Option` 直接比对会让「第一条」与
        // 「序号从 1 起」看起来同形，而后者才是这里真正要拒的模式。
        let expected = previous.map_or(0, |prev| prev.index + 1);
        assert_eq!(
            window.index,
            expected,
            "chunk 序号不连续或乱序：{} 之后是 {}",
            previous.map_or(-1, |prev| i64::from(prev.index)),
            window.index
        );
        if let Some(prev) = previous {
            assert!(
                window.start >= prev.start,
                "chunk {} 的起点早于 chunk {}：两个 chunk 的时基不一致",
                window.index,
                prev.index
            );
            if let Some(prev_end) = prev.end {
                assert!(
                    window.start >= prev_end,
                    "chunk {} 的起点落在 chunk {} 的窗口之内：chunk 时长或起点换算有一处错了",
                    window.index,
                    prev.index
                );
            }
        }
        previous = Some(window);
    }
    // 录制是过去发生的，因此 epoch 必须落在毫秒级的合理区间里：把 tick 当成
    // 毫秒直接用（数量级小了 10^3~10^6）会停在 0，拿错频率会停在另一个量级。
    const LOWER: i64 = 1_577_836_800_000; // 2020-01-01 UTC
    const UPPER: i64 = 4_102_444_800_000; // 2100-01-01 UTC
    for window in &outcome.chunks {
        assert!(
            window.start > LOWER && window.start < UPPER,
            "chunk {} 的 epoch 起点 {} 不像毫秒级 Unix 时间",
            window.index,
            window.start
        );
        if let Some(end) = window.end {
            assert!(
                end < UPPER,
                "chunk {} 的 epoch 终点 {end} 超出合理区间：时长换算错了",
                window.index
            );
        }
    }
    for point in &outcome.points {
        assert!(
            point.at > LOWER && point.at < UPPER,
            "事件时刻 {} 不在毫秒级 epoch 区间内：tick→epoch 与 JPA-02-011 不一致",
            point.at
        );
    }
}

#[test]
fn grouping_and_category_filters_account_for_every_point() {
    let loaded = Loaded::open();
    let ungrouped = full_timeline(&loaded, TimelineGroup::None);
    assert_eq!(
        ungrouped.buckets.len(),
        1,
        "不分组时应当只有一个 ALL 桶，实际 {:?}",
        ungrouped.buckets
    );
    assert_eq!(ungrouped.buckets[0].points, ungrouped.points.len());

    // 四种分组维度都必须恰好划分全部点（`TimelineGroup::ALL` 是守护用例的清单源）
    for group in TimelineGroup::ALL {
        let outcome = full_timeline(&loaded, group);
        let sum: usize = outcome.buckets.iter().map(|bucket| bucket.points).sum();
        assert_eq!(
            sum,
            outcome.points.len(),
            "{:?} 分组的桶点数之和 {} 与总点数 {} 不等：有分组键被算了两次",
            group,
            sum,
            outcome.points.len()
        );
        let keys: Vec<&str> = outcome
            .buckets
            .iter()
            .map(|bucket| bucket.key.as_str())
            .collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted, "{group:?} 分组的桶没有按键稳定排序");
        for bucket in &outcome.buckets {
            assert!(
                bucket.first_at <= bucket.last_at,
                "桶 {} 的区间反了：{} > {}",
                bucket.key,
                bucket.first_at,
                bucket.last_at
            );
        }
        if matches!(group, TimelineGroup::Chunk) {
            assert!(
                outcome
                    .buckets
                    .iter()
                    .any(|bucket| bucket.key.starts_with("chunk-")),
                "按 chunk 分组却没有任何 `chunk-N` 桶"
            );
        }
    }

    // 类别过滤：过滤掉的条数必须被记进 `filtered_out`，否则「过滤后变少」与
    // 「取数变少」这两种完全不同的事故看起来一模一样。
    let service = loaded.service();
    let query = TimelineQuery::new(loaded.workspace_id)
        .for_asset(loaded.asset_id.clone())
        .of_categories([EventCategory::GcEvent])
        .with_page(PageMode::Offset {
            page: 1,
            page_size: MAX_PAGE_SIZE,
        })
        .with_limits(wide_limits());
    assert!(
        query.filter_note().is_some(),
        "类别过滤必须声明自己在内存侧"
    );
    let filtered = service
        .timeline(&query, &CancelToken::new())
        .expect("类别过滤的时间线");
    assert_eq!(
        filtered.points.len() + filtered.filtered_out,
        ungrouped.points.len(),
        "过滤后 {} 点 + 记为丢弃 {} 点 ≠ 全量 {} 点",
        filtered.points.len(),
        filtered.filtered_out,
        ungrouped.points.len()
    );
    assert!(
        filtered
            .points
            .iter()
            .all(|point| point.category == EventCategory::GcEvent),
        "类别过滤后仍有别的事件混在时间线里"
    );
    assert_eq!(filtered.chunks.len(), loaded.chunk_rows as usize);
}

/// drain 同型用例之一：`Records` 命中必须**恰好**交付到额度上限，不多不少。
///
/// 这条与 P2 的 `records_quota_is_enforced` 同一形状，差别在页宽：时间线默认走
/// 大页，截断发生在「一页取回来以后」，因此它同时钉住了「剩下的行不属于本次
/// 结果，但游标不得推进过它们」。
#[test]
fn a_record_budget_clamps_the_delivery_to_the_remaining_allowance() {
    let loaded = Loaded::open();
    let service = loaded.service();
    let query = TimelineQuery::new(loaded.workspace_id)
        .for_asset(loaded.asset_id.clone())
        .with_page(PageMode::Offset {
            page: 1,
            page_size: 200,
        })
        // 只收紧行额度，其余方向一律给宽：否则先命中的会是内存或时间而不是 RECORDS
        .with_limits(QueryLimits {
            max_records: 550,
            ..wide_limits()
        });
    let outcome = service
        .timeline(&query, &CancelToken::new())
        .expect("截断的时间线");
    assert_eq!(
        outcome.query.rows.len(),
        550,
        "550 行额度下交付了 {} 行：既可能超额度也可能整批丢弃",
        outcome.query.rows.len()
    );
    assert_eq!(outcome.query.usage.records, 550);
    assert!(
        matches!(outcome.query.status, QueryStatus::Limited(ref hit) if hit.kind == LimitKind::Records),
        "状态必须是 Limited(RECORDS)，实际 {}",
        outcome.query.status.describe()
    );
    assert!(outcome.query.has_more, "被额度截断时必须声明还有下一批");
    // 截断侧同样要账目闭合
    let accounted = outcome.chunks.len()
        + outcome.chunk_rows_without_window
        + outcome.points.len()
        + outcome.unaccounted_events
        + outcome.without_time
        + outcome.duplicates;
    assert_eq!(accounted, 550, "被截断的取回同样不能凭空消失行");
    assert_eq!(
        outcome.inversions, 0,
        "部分结果内部也必须单调，否则续页拼起来就不是时间线"
    );
}

/// drain 同型用例之二：时间命中时**已取回的页必须交付**（P2 收尾已修的契约）。
///
/// 页宽取 1 是有意的：`rows.len() == round_trips` 是一条与调度无关的恒等式，
/// 而「任何预算下都至少返回一行」依赖墙钟抖动，重载下会假红
/// （`tests/limits.rs` 同一注释，2026-11-30 复现过一次）。
#[test]
fn a_deadline_hit_mid_drain_still_delivers_the_fetched_pages() {
    let loaded = Loaded::open();
    let service = loaded.service();
    let query = TimelineQuery::new(loaded.workspace_id)
        .for_asset(loaded.asset_id.clone())
        .with_page(PageMode::Offset {
            page: 1,
            page_size: 1,
        })
        // 只收紧时间预算：行额度与内存都给宽，保证命中的是 ELAPSED
        .with_limits(QueryLimits {
            max_duration_ms: 30,
            ..wide_limits()
        });
    let outcome = service
        .timeline(&query, &CancelToken::new())
        .expect("超时的时间线");
    assert_eq!(
        outcome.query.rows.len() as u64,
        u64::from(outcome.query.round_trips),
        "已完成 {} 次往返却交付 {} 行：已取回的页被整批丢弃了",
        outcome.query.round_trips,
        outcome.query.rows.len()
    );
    assert_eq!(
        outcome.query.usage.records,
        outcome.query.rows.len() as u64,
        "用量记账要等于实际交付行数，否则调用方看不到真实开销"
    );
    assert!(
        (outcome.query.rows.len() as u64) < loaded.event_rows,
        "30ms 预算不可能取完 {} 行，取完了说明截止检查没生效",
        loaded.event_rows
    );
    assert_eq!(
        outcome.query.status.hit().map(|hit| hit.kind),
        Some(LimitKind::Elapsed),
        "状态必须是 Limited(ELAPSED)，实际 {}",
        outcome.query.status.describe()
    );
    assert!(outcome.query.has_more, "因时间预算截断时必须声明还有下一批");
    // 部分结果内部的账目同样必须闭合（时间线是新的调用方，本条就是它「不得重犯」的证据）
    let accounted = outcome.chunks.len()
        + outcome.chunk_rows_without_window
        + outcome.points.len()
        + outcome.unaccounted_events
        + outcome.without_time
        + outcome.duplicates;
    assert_eq!(
        accounted,
        outcome.query.rows.len(),
        "超时截断后 {} 行只解释了 {accounted} 行",
        outcome.query.rows.len()
    );
}
