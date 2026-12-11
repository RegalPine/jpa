//! `timeline` 的层内用例：请求构造、行解析、以及三个不需要真库就能判死的算子。
//!
//! 跨 chunk 的真实数据交给 `tests/timeline.rs`——那里才有真正的多 chunk 边界，
//! 本文件伪造不出「跳 chunk」这件事。但「伪造不出数据集」不等于「伪造不出输入」：
//! 排序/越界/分组三个算子的入参只是（时刻、chunk、行主键），这里用最小输入钉住它们
//! 真的会报反例，否则集成测试里的 `is_empty()` 可能只是因为从不检测。

use jpa_kernel::{WorkspaceId, MAX_PAGE_SIZE};
use jpa_storage::{EntityRow, FieldValue, FilterOp};

use super::*;

fn ws() -> WorkspaceId {
    WorkspaceId::new()
}

fn event_row(table: &str, id: &str) -> EntityRow {
    // `EntityRow::new` 已经把主键写进 `id` 列，不重复塞
    EntityRow::new(table, id)
}

#[test]
fn the_request_pushes_carrier_type_asset_and_window_and_sorts_by_time_then_id() {
    let query = TimelineQuery::new(ws())
        .for_asset("asset-1")
        .within(1_000, 2_000)
        .ordered(TimelineOrder::TimeDesc);
    let request = query.request();
    // 不新增第十二类查询：时间线是 §12.2 时间范围查询的受约束视图
    assert_eq!(request.kind, QueryKind::TimeRange);
    assert_eq!(request.schema().table, "event_record");
    assert!(matches!(request.page, PageMode::Offset { .. }));

    let compiled = request.compile().expect("时间线请求必须能编译");
    let asset = compiled
        .query
        .filters
        .iter()
        .find(|filter| filter.column == "asset_id")
        .expect("必须按资产隔离，否则三个 JVM 的事件会挤在同一条时间线上");
    assert_eq!(asset.op, FilterOp::Eq(FieldValue::Text("asset-1".into())));
    let carrier = compiled
        .query
        .filters
        .iter()
        .find(|filter| filter.column == "event_type")
        .expect("载体行类型必须下推");
    let FilterOp::In(values) = &carrier.op else {
        panic!("两类载体行应是 IN 条件，实际 {:?}", carrier.op);
    };
    assert_eq!(values.len(), 2, "只取事件行与 chunk 行");
    assert!(
        compiled
            .query
            .filters
            .iter()
            .any(|filter| filter.column == "event_time"),
        "时间窗必须下推到时间列，不能取回来再筛"
    );
    // 排序必须是全序：只有 `event_time` 时同毫秒的行在翻页边界上会重复或漏掉
    let order = compiled
        .query
        .order
        .iter()
        .map(|sort| (sort.column.as_str(), sort.ascending))
        .collect::<Vec<_>>();
    assert_eq!(order, vec![("event_time", false), ("id", true)]);
}

#[test]
fn cursor_paged_timelines_are_rejected_instead_of_silently_losing_the_order() {
    // 游标形态按 `rowid` 推进，与时间排序同时存在会得到「按 A 推进、按 B 展示」，
    // 表现为翻页越界——本层沿用 P2 的判据直接拒绝（`QueryError::OrderOnCursorPage`）。
    for page in [
        PageMode::Keyset {
            cursor: None,
            page_size: 100,
        },
        PageMode::Streaming { batch_size: 500 },
    ] {
        let error = TimelineQuery::new(ws())
            .with_page(page)
            .request()
            .validate()
            .expect_err("游标/流式分页不得带自定义排序");
        assert!(
            matches!(error, crate::request::QueryError::OrderOnCursorPage { .. }),
            "错误必须点名是排序与分页形态冲突，实际 {error}"
        );
    }
}

#[test]
fn chunk_rows_become_epoch_windows_and_nothing_else() {
    let mut good = event_row("event_record", "chunk-0");
    good.set("event_type", FieldValue::Text(CHUNK_ROW.to_string()));
    good.set("event_name", FieldValue::Text("jfr.Chunk#3".to_string()));
    good.set("event_time", FieldValue::timestamp(1_700_000_000_000));
    good.set("end_time", FieldValue::timestamp(1_700_000_009_000));
    let window = chunk_window(&good).expect("chunk 摘要行应给出窗口");
    assert_eq!(window.index, 3);
    assert_eq!(window.start, 1_700_000_000_000);
    assert_eq!(window.end, Some(1_700_000_009_000));

    // 名字不带序号的行不是 chunk 摘要：宁可少一条窗口，也不能猜一个序号
    let mut bogus = good.clone();
    bogus.set(
        "event_name",
        FieldValue::Text("jdk.GarbageCollection".to_string()),
    );
    assert!(chunk_window(&bogus).is_none());
    // 终点不晚于起点 = 时长不可信，只能给出起点
    let mut single = good.clone();
    single.set("end_time", FieldValue::timestamp(1_700_000_000_000));
    assert_eq!(chunk_window(&single).expect("仍可解析").end, None);
    // 没有时间列就没有窗口（chunk 头时间无效时解析器本就不落 event_time）
    let mut mute = event_row("event_record", "chunk-x");
    mute.set("event_name", FieldValue::Text("jfr.Chunk#9".to_string()));
    assert!(chunk_window(&mute).is_none());
}

#[test]
fn provenance_text_maps_to_the_three_channels_without_merging_them() {
    for (note, expected) in [
        ("native-parser (JDK 21)", SourceChannel::NativeParser),
        (
            "external-tool: jfr print --json",
            SourceChannel::ExternalTool,
        ),
        ("cross-check: jfr summary", SourceChannel::CrossCheck),
        ("", SourceChannel::Unknown),
        ("human prose", SourceChannel::Unknown),
    ] {
        let mut row = event_row("event_record", "e-1");
        row.set(
            "attributes_json",
            FieldValue::Text(format!(r#"{{"provenance":"{note}"}}"#)),
        );
        assert_eq!(
            SourceChannel::of_row(&row),
            expected,
            "provenance {note:?} 必须映射到 {expected:?}"
        );
    }
}

#[test]
fn chunk_index_comes_from_the_record_and_missing_stays_missing() {
    let mut row = event_row("event_record", "e-2");
    row.set(
        "attributes_json",
        FieldValue::Text(r#"{"chunk_index":"2"}"#.to_string()),
    );
    assert_eq!(chunk_index_of(&row), Some(2));
    // 外部 `jfr print --json` 的输出没有 chunk 概念：返回 `None` 是如实记账，
    // 拿 0 兜底会把所有外部通道事件都算成第一个 chunk 的。
    let external = event_row("event_record", "e-3");
    assert_eq!(chunk_index_of(&external), None);
    let mut junk = event_row("event_record", "e-4");
    junk.set(
        "attributes_json",
        FieldValue::Text(r#"{"chunk_index":"0x2"}"#.to_string()),
    );
    assert_eq!(chunk_index_of(&junk), None);
}

#[test]
fn inversions_are_counted_relative_to_the_requested_direction() {
    // 同一列数据在两个方向上的逆序数必须互相反映：只测升序等于只证明了
    // `ORDER BY` 的一半，方向写反会得到「永远 0 逆序」的假绿。
    assert_eq!(count_inversions(&[1, 2, 3, 4], TimelineOrder::TimeAsc), 0);
    assert_eq!(count_inversions(&[1, 3, 2, 4], TimelineOrder::TimeAsc), 1);
    assert_eq!(count_inversions(&[4, 3, 2, 1], TimelineOrder::TimeDesc), 0);
    assert_eq!(count_inversions(&[4, 2, 3, 1], TimelineOrder::TimeDesc), 1);
    // 并列不算逆序：同毫秒是 JFR 的常态，拿 `<=` 会把正常数据报成满屏脏数据
    assert_eq!(count_inversions(&[7, 7, 7], TimelineOrder::TimeAsc), 0);
    assert_eq!(count_inversions(&[7, 7, 7], TimelineOrder::TimeDesc), 0);
}

#[test]
fn points_outside_their_chunk_window_are_reported_on_the_side_they_break() {
    let chunks = vec![
        ChunkWindow {
            index: 0,
            row_id: "chunk-0".to_string(),
            start: 1_000,
            end: Some(2_000),
        },
        ChunkWindow {
            index: 1,
            row_id: "chunk-1".to_string(),
            start: 2_000,
            end: None,
        },
    ];
    let (violations, rounding) = check_chunk_windows(
        [
            ("well-before", Some(0u32), 900),
            ("inside", Some(0), 1_500),
            ("well-after", Some(0), 2_100),
            // 无终点窗口只能卡下界；无归属的点不参与越界判定（它没有参照系）
            ("open", Some(1), 9_999),
            ("orphan", None, 1_500),
            // chunk 号在窗口集合里找不到时不猜：报不出窗口就不是本层的越界
            ("ghost", Some(7), 1_500),
        ]
        .into_iter(),
        &chunks,
    );
    let reported: Vec<(&str, ViolationSide, i64)> = violations
        .iter()
        .map(|violation| {
            (
                violation.row_id.as_str(),
                violation.side,
                violation.overflow_ms,
            )
        })
        .collect();
    assert_eq!(
        reported,
        vec![
            ("well-before", ViolationSide::Before, 100),
            ("well-after", ViolationSide::After, 100)
        ],
        "越界证据必须只报真的越界点，并且说清是哪一侧、超出多少"
    );
    assert_eq!(rounding, 0, "没有贴边输入时不应产生截断记账");
    // 一个 chunk 窗口都没有时不产生越界：这不是「全通过」而是「无法判定」，
    // 集成测试靠自己的 chunk 数断言拦住它。
    let (none, _) = check_chunk_windows([("x", Some(0), 1)].into_iter(), &[]);
    assert!(none.is_empty());
}

#[test]
fn the_millisecond_truncation_tolerance_is_bookkept_rather_than_forgiven() {
    // 窗口上下界与事件时刻各自独立地从纳秒 floor 到毫秒，贴边的末位事件可以
    // 比 `start + duration` 晚 1 ms。本层只放过这 1 ms，但必须把它记下来：
    // 静默吞掉等于把判据的松紧交给一个看不见的常数。
    assert_eq!(EPOCH_TRUNCATION_TOLERANCE_MS, 1);
    let chunks = vec![ChunkWindow {
        index: 0,
        row_id: "chunk-0".to_string(),
        start: 1_000,
        end: Some(2_000),
    }];
    let (violations, rounding) = check_chunk_windows(
        [
            ("edge-before", Some(0u32), 999),
            ("edge-after", Some(0), 2_001),
            // 容差之外 1 ms 就必须成案，否则这条界线画得没有意义
            ("over-before", Some(0), 998),
            ("over-after", Some(0), 2_002),
        ]
        .into_iter(),
        &chunks,
    );
    assert_eq!(rounding, 2, "两侧各一个贴边点应被记为截断");
    let reported: Vec<(&str, i64)> = violations
        .iter()
        .map(|violation| (violation.row_id.as_str(), violation.overflow_ms))
        .collect();
    assert_eq!(
        reported,
        vec![("over-before", 2), ("over-after", 2)],
        "越容差 1 ms 就必须成案并带上超出量"
    );
}

#[test]
fn grouping_keys_are_stable_labels_and_never_invent_a_value() {
    // 这些断言钉的是「报告里出现的分组名」：类别用 §8.8 原文标签，
    // 无 chunk 归属与无线程归属各自有自己的桶，不与 0 号混在一起。
    assert_eq!(TimelineGroup::ALL.len(), 4);
    assert_eq!(
        TimelineGroup::Chunk.label(),
        "chunk",
        "分组维度标签会进报告，改名等于改契约"
    );
    assert_eq!(SourceChannel::NativeParser.label(), "native-parser");
    // 默认分页形态必须是 OFFSET：它是唯一允许时间排序的形态，也是预算
    // 「每轮取一页」能成立的前提
    let query = TimelineQuery::new(ws());
    assert!(matches!(
        query.request().page,
        PageMode::Offset {
            page: 1,
            page_size
        } if page_size > 0 && page_size <= MAX_PAGE_SIZE
    ));
}
