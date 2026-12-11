//! WP-P2-011 / WP-P2-013 验收测试 —— DoD-2「跨源时间窗查询 + 每条结果可回溯」。
//!
//! ## 这份测试要证明的两件事
//!
//! **一、跨 GD-001 / GD-002 / GD-003 的时间窗查询是真按数据集分开的。**
//! `event_record` 上**没有** `dataset_id` 列——三个来源的行混在同一张表里，唯一的
//! 归属线索是数据集登记的 `source_references`。如果跨源窗口只按「工作区 + 时间窗」
//! 取数，三份结果会一模一样，而报告把它们当成三个数据集各自的事件分布来读。
//! [`each_dataset_gets_only_its_own_events_in_the_shared_window`] 就是钉这一条的。
//!
//! **二、每条结果都能回到原始文件的字节区间，而且回到的是**它自己**那条记录。**
//! 断言不是「定位串格式对」，而是**把定位串里的 byte range 拿去切文件镜像，切出来
//! 的字节必须正好等于这一行的原始记录**——顺带校验 `event index` 与行号与字节内容
//! 自洽。定位串自己拼自己（用 `RecordLocation::locator()` 当期望值）证明不了任何事，
//! 所以这里期望值全部由测试自己按字节算出来。
//!
//! ## 因果闸门为什么也在这一份里
//!
//! 跨源关联是 DoD-2 唯一会产出「A 与 B 有关」这类结论的地方，而 §15.5 要求
//! 「时间重叠不得升级为因果」。[`overlap_alone_...`] 与
//! [`a_correlation_built_on_an_unsound_time_basis_cannot_be_recorded`] 分别守住
//! 「判定」与「落库」两道关口——只在内存里判对、落库时放行，等于没有闸门。

use std::collections::{HashMap, HashSet};

use jpa_data_access::{RecordLocation, SessionRepository};
use jpa_domain::ids::RelationId;
use jpa_domain::relation::{
    CorrelationClass, CorrelationMethod, CorrelationType, EntityRef, EntityType,
};
use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
use jpa_kernel::{
    ClockDomainId, Confidence, ConfidenceLevel, DataSourceId, DatasetId, Provenance, RawUnit,
    TimeScale, Timestamp, WorkspaceId,
};
use jpa_query::correlation::{EvidenceKinds, GateRejection, TemporalVerdict};
use jpa_query::{
    CancelToken, CausalClaim, CorrelationGate, CorrelationOrigin, CorrelationService,
    MetadataAudit, OverlapObservation, QueryLimits, QueryOutcome, QueryService,
};
use jpa_storage::{
    DatasetRecord, DatasetState, DatasetType, EntityRow, FieldValue, OpenOptions, Storage,
    TimeRangeRecord,
};

/// 固定的时间基准，避免断言随真实时钟漂移。
const T0: i64 = 1_700_000_000_000;

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

/// 把定位里的 `u64` 下标转成切片用的 `usize`。
fn idx(value: u64) -> usize {
    usize::try_from(value).expect("定位偏移在 usize 范围内")
}

/// 一个来源的完整规格（GD-001 JFR / GD-002 GC Log / GD-003 Thread Dump）。
#[derive(Debug, Clone, Copy)]
struct Spec {
    /// 数据集类型
    dataset_type: DatasetType,
    /// 载体文件名
    asset: &'static str,
    /// 事件类型标签，同时是 `raw_record_index.record_type`
    record_type: &'static str,
    /// 记录条数
    events: u32,
    /// 首条事件相对 `T0` 的毫秒偏移
    first_ms: i64,
    /// 相邻事件的毫秒步长
    step_ms: i64,
    /// 二进制载体（JFR chunk）：定长切片、无行号、有 chunk 标识
    binary: bool,
}

const SPECS: [Spec; 3] = [
    Spec {
        dataset_type: DatasetType::Event,
        asset: "recording.jfr",
        record_type: "CPU_SAMPLE",
        events: 4,
        first_ms: 0,
        step_ms: 1_000,
        binary: true,
    },
    Spec {
        dataset_type: DatasetType::Gc,
        asset: "gc.log",
        record_type: "GC_PAUSE",
        events: 3,
        first_ms: 500,
        step_ms: 2_000,
        binary: false,
    },
    Spec {
        dataset_type: DatasetType::Thread,
        asset: "thread-dump.txt",
        record_type: "THREAD_STATE",
        events: 2,
        first_ms: 1_500,
        step_ms: 3_000,
        binary: false,
    },
];

/// 一条已入库事件的全部可核对信息。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    /// `event_record.id`
    event_id: String,
    /// 事件时间（Unix 毫秒）
    at_ms: i64,
    /// 原始字节偏移
    offset: u64,
    /// 原始字节长度
    length: u64,
    /// 文件内事件序号
    event_index: u64,
    /// 行号（文本载体才有）
    line: Option<u64>,
    /// chunk 标识（二进制载体才有）
    chunk: Option<String>,
    /// 该记录在文件镜像里的原文（回溯的最终判据）
    payload: Vec<u8>,
}

/// 一个来源装配完成后的样子。
#[derive(Debug)]
struct Source {
    dataset_id: DatasetId,
    source_id: DataSourceId,
    asset_id: String,
    records: Vec<Record>,
    /// 文件镜像：定位串里的 byte range 就是切它的下标
    image: Vec<u8>,
}

/// 一条记录在文件镜像里的原文。
fn payload_of(spec: &Spec, event_id: &str, at_ms: i64) -> Vec<u8> {
    if spec.binary {
        // JFR 记录定长：尾部补零模拟 chunk 内的事件体
        let head = format!("{event_id}@{at_ms}");
        let width = 64;
        let mut bytes = vec![0_u8; width];
        bytes[..head.len()].copy_from_slice(head.as_bytes());
        bytes
    } else {
        format!("{event_id}@{at_ms}\n").into_bytes()
    }
}

/// 建库：三个数据集 + 九个事件行 + 九条 `raw_record_index` 定位。
fn build() -> (Storage, WorkspaceId, Vec<Source>) {
    let storage = Storage::in_memory(&OpenOptions::default()).expect("打开内存库");
    let workspace = WorkspaceId::new();
    let sessions = SessionRepository::new(storage.clone());
    let mut sources = Vec::new();

    for spec in SPECS {
        let source_id = DataSourceId::new();
        let dataset_id = DatasetId::new();
        let mut image: Vec<u8> = Vec::new();
        let mut records: Vec<Record> = Vec::new();
        let mut rows: Vec<EntityRow> = Vec::new();
        let mut locations: Vec<RecordLocation> = Vec::new();

        for index in 0..spec.events {
            let at_ms = T0 + spec.first_ms + i64::from(index) * spec.step_ms;
            let event_id = format!("{}-{}", spec.record_type.to_lowercase(), index);
            let line = image.iter().filter(|byte| **byte == b'\n').count() as u64 + 1;
            let offset = image.len() as u64;
            let body = payload_of(&spec, &event_id, at_ms);
            let length = body.len() as u64;
            image.extend_from_slice(&body);

            let raw_record_id = format!("{}:{offset}:{}", spec.asset, spec.record_type);
            records.push(Record {
                event_id: event_id.clone(),
                at_ms,
                offset,
                length,
                event_index: u64::from(index),
                line: (!spec.binary).then_some(line),
                chunk: spec.binary.then(|| "chunk-0".to_string()),
                payload: body.clone(),
            });

            let mut row = EntityRow::new("event_record", event_id.clone());
            row.set("workspace_id", FieldValue::Text(workspace.to_string()));
            row.set("event_type", FieldValue::Text(spec.record_type.to_string()));
            row.set("event_name", FieldValue::Text(event_id.clone()));
            row.set("category", FieldValue::Text(spec.asset.to_string()));
            row.set("event_time", FieldValue::timestamp(at_ms));
            row.set("start_time", FieldValue::timestamp(at_ms));
            row.set("end_time", FieldValue::timestamp(at_ms + 5));
            row.set("duration_ns", FieldValue::Integer(5_000_000));
            row.set("source_id", FieldValue::Text(source_id.to_string()));
            row.set("asset_id", FieldValue::Text(spec.asset.to_string()));
            row.set("raw_record_id", FieldValue::Text(raw_record_id.clone()));
            row.set("created_at", FieldValue::timestamp(at_ms));
            row.set("updated_at", FieldValue::timestamp(at_ms));
            row.set("status", FieldValue::Text("ACTIVE".to_string()));
            row.set("version", FieldValue::Integer(1));
            rows.push(row);

            locations.push(RecordLocation {
                asset_id: spec.asset.to_string(),
                record_offset: offset,
                record_length: length,
                record_type: spec.record_type.to_string(),
                event_index: Some(u64::from(index)),
                line_number: (!spec.binary).then_some(line),
                chunk_id: spec.binary.then(|| "chunk-0".to_string()),
            });
        }

        let first = records.first().expect("每个来源至少一条事件");
        let last = records.last().expect("每个来源至少一条事件");
        let mut dataset =
            DatasetRecord::created(dataset_id, workspace, spec.dataset_type, 1, ts(T0 - 10_000));
        dataset.state = DatasetState::Ready;
        dataset.source_references = vec![source_id];
        dataset.record_count = records.len() as u64;
        dataset.time_range = TimeRangeRecord::closed(first.at_ms - 1, last.at_ms + 5);
        storage.datasets().create(&dataset).expect("登记数据集");
        storage.metadata().put_many(&rows).expect("写入事件行");
        sessions.index_locations(&locations).expect("写入记录定位");

        sources.push(Source {
            dataset_id,
            source_id,
            asset_id: spec.asset.to_string(),
            records,
            image,
        });
    }
    (storage, workspace, sources)
}

/// 窗口覆盖三个来源的全部事件。
const FULL_START: i64 = T0 - 1_000;
const FULL_END: i64 = T0 + 100_000;

fn cross(
    service: &QueryService,
    sources: &[Source],
    start: i64,
    end: i64,
    workspace: WorkspaceId,
) -> Result<Vec<(DatasetId, QueryOutcome)>, jpa_kernel::JpaError> {
    let ids: Vec<DatasetId> = sources.iter().map(|source| source.dataset_id).collect();
    service.cross_source_window(
        &ids,
        start,
        end,
        workspace,
        &QueryLimits::default(),
        &CancelToken::new(),
    )
}

/// 定位串 → `(asset, offset, length, 尾部标记)`。
///
/// 期望值一律由测试自己按字节算出，绝不用 `RecordLocation::locator()` 拼一份再比——
/// 自己拼自己只能证明「同一个函数两次返回一样」。
fn split_locator(locator: &str) -> (String, u64, u64, String) {
    let (head, tail) = match locator.split_once('#') {
        Some((head, tail)) => (head, format!("#{tail}")),
        None => (locator, String::new()),
    };
    let (asset, rest) = head
        .split_once('@')
        .unwrap_or_else(|| panic!("定位串缺 `asset@` 前缀: {locator}"));
    let (offset, length) = rest
        .split_once('+')
        .unwrap_or_else(|| panic!("定位串缺 `@offset+len`: {locator}"));
    (
        asset.to_string(),
        offset.parse().expect("偏移是十进制整数"),
        length.parse().expect("长度是十进制整数"),
        tail,
    )
}

fn locator_by_row(outcome: &QueryOutcome) -> HashMap<String, String> {
    outcome
        .locators
        .iter()
        .map(|locator| (locator.row_id.clone(), locator.locator.clone()))
        .collect()
}

fn row_ids(outcome: &QueryOutcome) -> HashSet<String> {
    outcome
        .rows
        .iter()
        .filter_map(|row| row.text("id").map(str::to_string))
        .collect()
}

fn outcome_for(outcomes: &[(DatasetId, QueryOutcome)], dataset: DatasetId) -> &QueryOutcome {
    outcomes
        .iter()
        .find(|(id, _)| *id == dataset)
        .map(|(_, outcome)| outcome)
        .expect("结果里必须有这个数据集")
}

fn reference(kind: EntityType, id: &str) -> EntityRef {
    EntityRef::new(kind, id).expect("非空 ID")
}

// ------------------------------------------------- DoD-2：跨源窗口 + 逐行回溯

#[test]
fn every_row_traces_back_to_the_record_it_came_from() {
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    let outcomes = cross(&service, &sources, FULL_START, FULL_END, workspace).expect("跨源查询");
    assert_eq!(outcomes.len(), 3, "三个数据集必须各返回一份结果");

    let mut seen_assets: HashSet<String> = HashSet::new();
    let mut seen_ranges: HashSet<(String, u64, u64)> = HashSet::new();
    for source in &sources {
        let outcome = outcome_for(&outcomes, source.dataset_id);
        assert_eq!(
            outcome.len(),
            source.records.len(),
            "{} 的事件行数应与登记一致",
            source.asset_id
        );
        assert!(
            outcome.all_rows_traceable(),
            "{} 的每行都要有定位，实际 {}/{} 未解析",
            source.asset_id,
            outcome.locators.len(),
            outcome.len()
        );
        let locators = locator_by_row(outcome);
        for record in &source.records {
            let locator = locators
                .get(&record.event_id)
                .unwrap_or_else(|| panic!("{} 没有定位", record.event_id));
            let (asset, offset, length, tail) = split_locator(locator);
            assert_eq!(asset, source.asset_id, "定位指到了别的文件: {locator}");
            assert_eq!(
                (offset, length),
                (record.offset, record.length),
                "byte range 与登记不符: {locator}"
            );
            // ★ 真正的判据：拿 byte range 去切文件镜像，切出来的必须正是这一行
            let slice = &source.image[idx(offset)..idx(offset + length)];
            assert_eq!(
                slice,
                &record.payload[..],
                "{} 的 [{offset}, {offset}+{length}) 切出来的不是这一行的原文",
                record.event_id
            );
            // event index 标记必须落在同一条记录上
            assert!(
                tail.starts_with(&format!("#event={}", record.event_index)),
                "定位串缺 event index: {locator}"
            );
            // 行号 / chunk 也必须与字节内容自洽（文本按 '\n' 计数，二进制按 chunk 切片）
            if let Some(line) = record.line {
                let derived = source.image[..idx(offset)]
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count() as u64
                    + 1;
                assert_eq!(derived, line, "行号与字节内容不符: {locator}");
                assert!(
                    tail.contains(&format!(":line={line}")),
                    "文本载体的定位应带行号: {locator}"
                );
            } else {
                assert!(
                    tail.contains(":chunk=chunk-0"),
                    "二进制载体的定位应带 chunk: {locator}"
                );
                assert!(!tail.contains(":line="), "定长切片不该有行号: {locator}");
            }
            seen_assets.insert(asset.clone());
            assert!(
                seen_ranges.insert((asset.clone(), offset, length)),
                "两个不同来源的行给出了同一个物理定位: {locator}"
            );
        }
    }
    assert_eq!(seen_assets.len(), 3, "三份结果必须分别落在三个载体文件上");
    assert_eq!(
        seen_ranges.len(),
        sources
            .iter()
            .map(|source| source.records.len())
            .sum::<usize>(),
        "逐行定位彼此不同"
    );
}

#[test]
fn the_byte_range_locator_points_back_through_the_event_index_too() {
    // DoD-2 的反向入口：给「资产 + 第几个事件」→ 同一个 byte range。
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    let outcomes = cross(&service, &sources, FULL_START, FULL_END, workspace).expect("跨源查询");
    for source in &sources {
        let locators = locator_by_row(outcome_for(&outcomes, source.dataset_id));
        for record in &source.records {
            let located = service
                .locate_event(&source.asset_id, record.event_index)
                .expect("反查不应报错")
                .unwrap_or_else(|| {
                    panic!(
                        "{} 的第 {} 个事件反查不到",
                        source.asset_id, record.event_index
                    )
                });
            assert_eq!(located.record_offset, record.offset);
            assert_eq!(located.record_length, record.length);
            assert_eq!(located.asset_id, source.asset_id);
            let (asset, offset, length, _) = split_locator(
                locators
                    .get(&record.event_id)
                    .unwrap_or_else(|| panic!("{} 没有定位", record.event_id)),
            );
            assert_eq!(
                (asset.as_str(), offset, length),
                (
                    located.asset_id.as_str(),
                    located.record_offset,
                    located.record_length
                ),
                "正向逐行定位与按序号反查给出了两个不同的物理位置"
            );
        }
    }
}

#[test]
fn each_dataset_gets_only_its_own_events_in_the_shared_window() {
    // 这条锁死「跨源」二字的实质：同一个窗口、同一张 event_record，
    // 三个数据集必须各拿各的行。按工作区 + 时间窗取数会让三份结果完全相同。
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    let outcomes = cross(&service, &sources, FULL_START, FULL_END, workspace).expect("跨源查询");

    let mut per_dataset: Vec<HashSet<String>> = Vec::new();
    for source in &sources {
        let outcome = outcome_for(&outcomes, source.dataset_id);
        let ids = row_ids(outcome);
        let sid = source.source_id.to_string();
        assert_eq!(
            ids,
            source
                .records
                .iter()
                .map(|record| record.event_id.clone())
                .collect::<HashSet<String>>(),
            "{} 拿到的不是自己的事件集",
            source.asset_id
        );
        for row in &outcome.rows {
            assert_eq!(
                row.text("source_id"),
                Some(sid.as_str()),
                "结果里混进了别的来源的行"
            );
        }
        per_dataset.push(ids);
    }
    // 两两不相交，合起来是全量
    for left in 0..per_dataset.len() {
        for right in left + 1..per_dataset.len() {
            assert!(
                per_dataset[left].is_disjoint(&per_dataset[right]),
                "数据集 {left} 与 {right} 返回了相同的事件行"
            );
        }
    }
    let union: HashSet<&String> = per_dataset.iter().flat_map(|set| set.iter()).collect();
    assert_eq!(union.len(), 9, "三源合计应为 4 + 3 + 2 = 9 行");
}

#[test]
fn a_narrower_window_returns_fewer_rows_per_source_and_stays_traceable() {
    // 窗口只截到每个来源的前两条：按数据集裁剪 + 逐行回溯必须同时成立。
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    let end = T0 + 2_000;
    let outcomes = cross(&service, &sources, FULL_START, end, workspace).expect("跨源查询");
    let mut total = 0_usize;
    for source in &sources {
        let outcome = outcome_for(&outcomes, source.dataset_id);
        let expected: HashSet<String> = source
            .records
            .iter()
            .filter(|record| record.at_ms + 5 >= FULL_START && record.at_ms <= end)
            .map(|record| record.event_id.clone())
            .collect();
        assert_eq!(
            row_ids(outcome),
            expected,
            "{} 的窗口裁剪不对",
            source.asset_id
        );
        assert!(outcome.all_rows_traceable(), "裁剪后的结果仍须逐行可回溯");
        total += outcome.len();
    }
    assert!(
        total > 0 && total < 9,
        "窗口应只截掉一部分行，实际 {total} 行"
    );
}

#[test]
fn derived_rows_are_counted_as_untraceable_instead_of_claiming_success() {
    // 解析产物里必然有派生行（聚合、推断）。它们没有原始记录可回：必须计入
    // `unresolved_locators` 并让 `all_rows_traceable()` 为假，而不是悄悄少给定位。
    let (storage, workspace, sources) = build();
    let gc = sources
        .iter()
        .find(|source| source.asset_id == "gc.log")
        .expect("gc.log");
    let mut aggregated = EntityRow::new("event_record", "derived-gc-summary");
    aggregated.set("workspace_id", FieldValue::Text(workspace.to_string()));
    aggregated.set("event_type", FieldValue::Text("GC_PAUSE".to_string()));
    aggregated.set("event_name", FieldValue::Text("gc-summary".to_string()));
    aggregated.set("source_id", FieldValue::Text(gc.source_id.to_string()));
    aggregated.set("raw_record_id", FieldValue::Text(String::new()));
    aggregated.set("event_time", FieldValue::timestamp(T0 + 500));
    aggregated.set("end_time", FieldValue::timestamp(T0 + 6_000));
    aggregated.set("created_at", FieldValue::timestamp(T0));
    aggregated.set("updated_at", FieldValue::timestamp(T0));
    aggregated.set("status", FieldValue::Text("ACTIVE".to_string()));
    aggregated.set("version", FieldValue::Integer(1));

    // 另一行声称有原始记录，但那条定位根本不存在（悬空引用）
    let mut dangling = aggregated.clone();
    dangling.set("id", FieldValue::Text("derived-dangling".to_string()));
    dangling.set(
        "raw_record_id",
        FieldValue::Text("gc.log:999999:GC_PAUSE".to_string()),
    );
    storage
        .metadata()
        .put_many(&[aggregated, dangling])
        .expect("写入派生行");

    let service = QueryService::new(storage, QueryLimits::default());
    let outcomes = cross(&service, &sources, FULL_START, FULL_END, workspace).expect("跨源查询");
    let outcome = outcome_for(&outcomes, gc.dataset_id);
    assert_eq!(outcome.len(), gc.records.len() + 2, "两行派生行都应被查到");
    assert_eq!(outcome.unresolved_locators, 2, "两行都无法回溯");
    assert_eq!(
        outcome.locators.len() + outcome.unresolved_locators,
        outcome.len(),
        "定位数 + 未解析数必须等于行数，不能有三本账"
    );
    assert!(
        !outcome.all_rows_traceable(),
        "有派生行时不得声称全部可回溯"
    );
    // 原始行依旧可回溯：派生行的存在不能污染已有证据
    let locators = locator_by_row(outcome);
    for record in &gc.records {
        assert!(
            locators.contains_key(&record.event_id),
            "{} 的定位丢了",
            record.event_id
        );
    }
}

// ------------------------------------------------- 入参非法：报错而不是空结果

#[test]
fn an_inverted_window_is_rejected_before_any_dataset_is_touched() {
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    // 列表里放一个不存在的数据集：若窗口校验发生在取数之后，报错内容会变成「数据集不存在」
    let mut ids: Vec<DatasetId> = sources.iter().map(|source| source.dataset_id).collect();
    ids.push(DatasetId::new());
    let error = service
        .cross_source_window(
            &ids,
            T0 + 5_000,
            T0,
            workspace,
            &QueryLimits::default(),
            &CancelToken::new(),
        )
        .expect_err("起点晚于终点必须被拒");
    assert!(error.to_string().contains("跨源时间窗非法"), "{error}");
    assert_eq!(
        error.error_code_label(),
        "USAGE_ERROR",
        "参数非法必须走用法错误退出码"
    );
    // 名额没有泄漏：查询在拿名额之前就返回了
    assert_eq!(service.concurrency().active(), 0, "并发名额未随早退归还");
}

#[test]
fn a_window_outside_a_dataset_span_names_the_dataset_instead_of_returning_empty() {
    // 「这个窗口里没数据」与「这个数据集不覆盖这个窗口」是两个完全不同的结论。
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    let dump = sources
        .iter()
        .find(|source| source.asset_id == "thread-dump.txt")
        .expect("线程快照");
    let error = cross_single(&service, dump, T0 + 90_000, T0 + 99_000, workspace)
        .expect_err("完全不相交的窗口必须报错");
    let text = error.to_string();
    assert!(text.contains("不相交"), "{text}");
    assert!(
        text.contains(&dump.dataset_id.to_string()),
        "报错必须点名是哪个数据集: {text}"
    );
    // 报错要给出数据集自己的时间跨度，否则调用方无法判断是窗口选错还是数据缺段
    let last = dump.records.last().expect("至少一条事件");
    assert!(text.contains(&(last.at_ms + 5).to_string()), "{text}");
}

#[test]
fn a_dataset_without_registered_sources_is_refused_not_read_as_the_whole_workspace() {
    // 没有来源引用就无法界定数据集范围；退化成全工作区取数会把别的数据集的行算到它头上。
    let (storage, workspace, sources) = build();
    let mut blank = DatasetRecord::created(
        DatasetId::new(),
        workspace,
        DatasetType::Mixed,
        1,
        ts(T0 - 10_000),
    );
    blank.state = DatasetState::Ready;
    blank.time_range = TimeRangeRecord::closed(T0, T0 + 10_000);
    storage.datasets().create(&blank).expect("建集");
    let service = QueryService::new(storage, QueryLimits::default());
    let error = service
        .cross_source_window(
            &[blank.id],
            FULL_START,
            FULL_END,
            workspace,
            &QueryLimits::default(),
            &CancelToken::new(),
        )
        .expect_err("未登记来源的数据集不得参与跨源查询");
    assert!(error.to_string().contains("没有登记来源引用"), "{error}");
    // 其余三源仍然正常：拒绝是逐个数据集的，不是整个接口的
    let outcomes = cross(&service, &sources, FULL_START, FULL_END, workspace).expect("跨源查询");
    assert_eq!(outcomes.len(), 3);
}

#[test]
fn a_non_queryable_dataset_is_named_by_state() {
    // §13.2：只有 READY / PARTIAL / ARCHIVED 可读数。CREATED 态给空结果等于
    // 让调用方以为「这个数据集在这个窗口里没有事件」。
    let (storage, workspace, _sources) = build();
    let half = DatasetRecord::created(
        DatasetId::new(),
        workspace,
        DatasetType::Gc,
        1,
        ts(T0 - 10_000),
    );
    storage.datasets().create(&half).expect("建集");
    let service = QueryService::new(storage, QueryLimits::default());
    let error = service
        .cross_source_window(
            &[half.id],
            FULL_START,
            FULL_END,
            workspace,
            &QueryLimits::default(),
            &CancelToken::new(),
        )
        .expect_err("CREATED 态不得读数");
    assert!(error.to_string().contains("CREATED"), "{error}");
}

#[test]
fn a_cancelled_token_stops_the_cross_source_query_and_is_reported_as_cancelled() {
    let (storage, workspace, sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    let token = CancelToken::new();
    token.cancel();
    let ids: Vec<DatasetId> = sources.iter().map(|source| source.dataset_id).collect();
    let error = service
        .cross_source_window(
            &ids,
            FULL_START,
            FULL_END,
            workspace,
            &QueryLimits::default(),
            &token,
        )
        .expect_err("已取消的令牌必须让查询失败而不是返回空集");
    assert_eq!(error.error_code_label(), "CANCELLED", "{error}");
    assert_eq!(service.concurrency().active(), 0, "取消路径泄漏并发名额");
}

// ------------------------------------------------- §15.4/§15.5 因果闸门

#[test]
fn overlap_alone_yields_coincidence_and_can_never_be_recorded_as_causation() {
    let left = reference(EntityType::Event, "cpu-sample-0");
    let right = reference(EntityType::Event, "gc-pause-0");
    let observation = OverlapObservation::from_millis(
        &left,
        &right,
        T0,
        T0 + 2_000,
        T0 + 1_000,
        T0 + 3_000,
        ClockDomainId::host_wall_clock(),
        1_000_000,
    );
    assert!(observation.overlaps(), "两段区间确实重叠");
    let evidence = EvidenceKinds {
        overlap: true,
        ..Default::default()
    };
    let mut outcome = CorrelationGate::decide(
        &observation,
        &evidence,
        RelationId::new(),
        Confidence::new_or_level(0.9, ConfidenceLevel::High),
    )
    .expect("重叠证据足以建立巧合关联");
    assert_eq!(
        outcome.correlation.relation_type,
        CorrelationType::TemporalCoincidence
    );
    assert!(
        !outcome.correlation.causal,
        "§15.5：仅有重叠时 causal 必须为 false"
    );
    assert!(!CorrelationGate::would_claim_causation(&outcome));
    assert!(
        outcome
            .not_upgraded
            .as_ref()
            .is_some_and(|text| text.contains("因果")),
        "必须写明为什么这不是一条因果关联: {:?}",
        outcome.not_upgraded
    );
    // 声明的 0.9 必须被压到 `Medium` 带之下：巧合不该独自支撑对外结论
    assert!(outcome.capped, "声明置信度应被上限压制");
    assert!(
        outcome.applied_confidence < ConfidenceLevel::Medium.lower_bound(),
        "巧合的置信度不得进入可支撑结论的带: {}",
        outcome.applied_confidence
    );
    assert!(
        !Confidence::new_or_level(outcome.applied_confidence, ConfidenceLevel::VeryLow)
            .supports_conclusion()
    );
    // 即便调用方手工补上因果主张，落库路径也必须拒绝
    outcome.correlation.assert_causal();
    let rejection = CausalClaim::try_from_metadata(&outcome.correlation)
        .expect_err("时间类关联主张因果即不一致");
    assert!(
        matches!(
            rejection,
            jpa_query::CausalRejection::TemporalOnly {
                relation_type: CorrelationType::TemporalCoincidence
            }
        ),
        "{rejection}"
    );
}

#[test]
fn a_cross_clock_overlap_without_a_mapping_produces_no_correlation_at_all() {
    // GD-001 JFR 是 JVM 相对时钟、GD-002 GC Log 是宿主墙钟：没有已验证映射时
    // 「看起来重叠」不能进入模型——凭空造关联比不造关联危险得多。
    let jfr = reference(EntityType::Event, "jfr-sample-0");
    let gc = reference(EntityType::Event, "gc-pause-0");
    let jvm_domain = ClockDomainId::new("jvm:instance-a");
    let mut left = ObservationWindow::new(
        Timestamp::from_raw(
            0,
            RawUnit::Millisecond,
            jvm_domain.clone(),
            TimeScale::JvmRelative,
        ),
        Timestamp::from_raw(
            2_000,
            RawUnit::Millisecond,
            jvm_domain,
            TimeScale::JvmRelative,
        ),
        BoundaryType::ClosedClosed,
    );
    left.alignment_reference = Some(ClockDomainId::new("jvm:instance-a"));
    let mut right = ObservationWindow::new(ts(T0), ts(T0 + 1_000), BoundaryType::ClosedClosed);
    right.alignment_reference = Some(ClockDomainId::host_wall_clock());
    let observation = OverlapObservation::measure(&jfr, &gc, &left, &right, None);
    assert!(
        matches!(observation.verdict, TemporalVerdict::Indeterminate { .. }),
        "跨钟域无映射必须判为不可确定，实际 {:?}",
        observation.verdict
    );
    assert!(!observation.basis_is_sound(), "时间基础不可靠");
    assert!(!observation.overlaps(), "不可确定时不得声称重叠");
    let reason = observation
        .indeterminate_reason()
        .expect("必须给出不可确定的原因");
    assert!(!reason.is_empty());

    let rejection = CorrelationGate::decide(
        &observation,
        &EvidenceKinds {
            overlap: true,
            ..Default::default()
        },
        RelationId::new(),
        Confidence::new_or_level(0.9, ConfidenceLevel::High),
    )
    .expect_err("只有时间重叠且重叠不可确定时不得建立关联");
    assert!(
        matches!(&rejection, GateRejection::TimeNotComparable { reason } if *reason == observation.indeterminate_reason().unwrap()),
        "拒绝原因必须把不可比较的依据带出来: {rejection}"
    );
}

#[test]
fn a_temporal_correlation_with_an_unsound_time_basis_cannot_be_persisted() {
    // 即便证据里有非时间项让闸门放行，只要关联类型仍是时间类而时间不可确定，
    // 落库校验（§16.2）也必须拦住——否则闸门只是建议。
    let jfr = reference(EntityType::Event, "jfr-sample-1");
    let gc = reference(EntityType::Event, "gc-pause-1");
    let jvm_domain = ClockDomainId::new("jvm:instance-b");
    let mut left = ObservationWindow::new(
        Timestamp::from_raw(
            0,
            RawUnit::Millisecond,
            jvm_domain.clone(),
            TimeScale::JvmRelative,
        ),
        Timestamp::from_raw(
            2_000,
            RawUnit::Millisecond,
            jvm_domain,
            TimeScale::JvmRelative,
        ),
        BoundaryType::ClosedClosed,
    );
    left.alignment_reference = Some(ClockDomainId::new("jvm:instance-b"));
    let right = ObservationWindow::new(ts(T0), ts(T0 + 1_000), BoundaryType::ClosedClosed);
    let observation = OverlapObservation::measure(&jfr, &gc, &left, &right, None);
    let mut outcome = CorrelationGate::decide(
        &observation,
        &EvidenceKinds {
            same_source: true,
            ..Default::default()
        },
        RelationId::new(),
        Confidence::new_or_level(0.8, ConfidenceLevel::High),
    )
    .expect("有非时间证据时闸门可以放行一条关联");
    assert!(
        outcome.correlation.relation_type.is_temporal_correlation(),
        "同源载体在本模型里仍落成时间类关联: {:?}",
        outcome.correlation.relation_type
    );
    assert_eq!(
        outcome.correlation.comparability,
        Some(ComparableState::Indeterminate(
            jpa_kernel::IndeterminateReason::RelativeWithoutAnchor
        ))
    );
    outcome.correlation.provenance = Some(Provenance::correlated("同一采集会话，载体同源"));
    let service =
        CorrelationService::new(Storage::in_memory(&OpenOptions::default()).expect("内存库"));
    let error = service
        .record(
            &outcome.correlation,
            Some(&outcome),
            &CorrelationOrigin::default(),
        )
        .expect_err("时间基础不可确定的时间类关联不得落库");
    assert!(
        error.to_string().contains("可确定的时间比较"),
        "报错要指出败在时间比较基础上: {error}"
    );
    assert!(
        error.to_string().contains("16.2"),
        "报错要带出规范依据，便于回溯是哪个约束拦的: {error}"
    );
}

#[test]
fn recorded_correlations_round_trip_and_group_into_the_four_classes() {
    let (storage, workspace, sources) = build();
    let service = CorrelationService::new(storage.clone());
    let origin = CorrelationOrigin {
        workspace_id: workspace,
        source_id: Some(sources[1].source_id),
        asset_id: Some(sources[1].asset_id.clone()),
        raw_record_id: Some(format!("{}:0:GC_PAUSE", sources[1].asset_id)),
        provenance: None,
    };
    let thread = reference(EntityType::Thread, "main");
    let gc_event = reference(EntityType::Event, "gc-pause-0");
    let cpu_event = reference(EntityType::Event, "cpu_sample-0");

    // 三类各一条：身份 / 时间（巧合）/ 线程
    let cases: [(EntityRef, EntityRef, EvidenceKinds); 3] = [
        (
            thread.clone(),
            gc_event.clone(),
            EvidenceKinds {
                identity_key: true,
                overlap: true,
                ..Default::default()
            },
        ),
        (
            gc_event.clone(),
            cpu_event.clone(),
            EvidenceKinds {
                overlap: true,
                ..Default::default()
            },
        ),
        (
            thread.clone(),
            cpu_event.clone(),
            EvidenceKinds {
                thread_context: true,
                precedence: true,
                ..Default::default()
            },
        ),
    ];
    let mut recorded = 0_usize;
    for (left, right, evidence) in cases {
        let observation = OverlapObservation::from_millis(
            &left,
            &right,
            T0,
            T0 + 2_000,
            T0 + 1_000,
            T0 + 3_000,
            ClockDomainId::host_wall_clock(),
            1_000_000,
        );
        let mut outcome = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.9, ConfidenceLevel::High),
        )
        .expect("三条关联的证据都足够");
        assert!(
            CorrelationService::validate(&outcome.correlation).is_err(),
            "缺溯源的关联在 §15.3 审计里就是不完整的，不得静默放行"
        );
        outcome.correlation.provenance = Some(Provenance::correlated("跨源窗口重叠判定"));
        service
            .record(&outcome.correlation, Some(&outcome), &origin)
            .expect("补上溯源后应能落库");
        recorded += 1;
    }
    assert_eq!(recorded, 3);

    // 双向可查：从任一端实体出发都能找回自己参与的全部关联
    let from_thread = service
        .list_for_entity(workspace, &thread)
        .expect("按线程实体查关联");
    let from_cpu = service
        .list_for_entity(workspace, &cpu_event)
        .expect("按 CPU 事件查关联");
    assert_eq!(from_thread.len(), 2, "线程参与两条");
    assert_eq!(from_cpu.len(), 2, "CPU 事件参与两条（左端一条、右端一条）");

    let buckets = service.classify(workspace).expect("四类分组");
    assert_eq!(buckets.total(), 3);
    assert_eq!(buckets.count_of(CorrelationClass::Identity), 1);
    assert_eq!(buckets.count_of(CorrelationClass::Temporal), 1);
    assert_eq!(buckets.count_of(CorrelationClass::Thread), 1);
    assert_eq!(buckets.count_of(CorrelationClass::Source), 0);
    assert_eq!(
        buckets.count_of(CorrelationClass::Unknown),
        0,
        "不该有落库后认不出类别的关联"
    );
    for class in jpa_query::FOUR_CLASSES {
        assert!(
            [
                CorrelationClass::Identity,
                CorrelationClass::Temporal,
                CorrelationClass::Thread,
                CorrelationClass::Source
            ]
            .contains(&class),
            "FOUR_CLASSES 里出现了第五类: {class:?}"
        );
    }

    let (total, complete) = service.audit_all(workspace).expect("元数据审计");
    assert_eq!((total, complete), (3, 3), "§15.3 十一项必须逐项落定");

    // 读回的行仍然带着 `causal == false`——因果主张不会在存储里悄悄长出来
    let page = storage
        .metadata()
        .query(&jpa_storage::EntityQuery::new("correlation"))
        .expect("查关联表");
    assert_eq!(page.items.len(), 3);
    for row in &page.items {
        let metadata = CorrelationService::from_row(row).expect("行可读回成合格关联");
        assert!(
            !metadata.causal,
            "落库后又主张因果: {:?}",
            metadata.relation_type
        );
        assert!(metadata.causality_is_consistent());
        assert!(metadata.has_evidence(), "读回的关联必须仍带复核依据");
        assert!(
            MetadataAudit::of(&metadata).is_complete(),
            "读回后十一项不该缺项"
        );
        assert_ne!(metadata.correlation_method, CorrelationMethod::Unknown);
    }
}

#[test]
fn the_confidence_ceiling_is_monotonic_in_evidence_strength() {
    // §15.4：证据越弱，允许声称的确定性越低。巧合与统计共现不得进入 `Medium` 带，
    // 而纯时间关系可以更高——这条排序是闸门上限的全部依据，不能被写成常数。
    let coincidence = jpa_query::confidence_ceiling(CorrelationType::TemporalCoincidence);
    let statistical = jpa_query::confidence_ceiling(CorrelationType::TimeSeriesCorrelation);
    let overlap = jpa_query::confidence_ceiling(CorrelationType::TemporalOverlap);
    let unknown = jpa_query::confidence_ceiling(CorrelationType::Unknown);
    assert!(
        coincidence < ConfidenceLevel::Medium.lower_bound(),
        "巧合上限 {coincidence}"
    );
    assert!(
        statistical < ConfidenceLevel::Medium.lower_bound(),
        "统计共现上限 {statistical}"
    );
    assert!(overlap > coincidence, "时间重叠的证据强于巧合");
    assert_eq!(unknown, 0.0, "类型未记录就没有可信度可言");
    // 上限必须真的压得住：声明 0.9 的巧合，落库读到的是被压后的值
    let (storage, workspace, sources) = build();
    let service = CorrelationService::new(storage);
    let (left, right) = (
        reference(EntityType::Event, "ceil-a"),
        reference(EntityType::Event, "ceil-b"),
    );
    let observation = OverlapObservation::from_millis(
        &left,
        &right,
        T0,
        T0 + 2_000,
        T0 + 1_000,
        T0 + 3_000,
        ClockDomainId::host_wall_clock(),
        500_000,
    );
    let mut outcome = CorrelationGate::decide(
        &observation,
        &EvidenceKinds {
            overlap: true,
            ..Default::default()
        },
        RelationId::new(),
        Confidence::new_or_level(0.9, ConfidenceLevel::High),
    )
    .expect("巧合关联可建立");
    outcome.correlation.provenance = Some(Provenance::correlated("上限验证"));
    service
        .record(
            &outcome.correlation,
            Some(&outcome),
            &CorrelationOrigin {
                workspace_id: workspace,
                source_id: Some(sources[0].source_id),
                asset_id: Some(sources[0].asset_id.clone()),
                raw_record_id: None,
                provenance: None,
            },
        )
        .expect("落库");
    let buckets = service.classify(workspace).expect("分组");
    let stored = buckets.temporal.first().expect("巧合关联应落在时间类");
    assert!(stored.confidence.value() <= coincidence + f32::EPSILON);
    assert!(!stored.confidence.supports_conclusion());
}

// ------------------------------------------------- 摘要口径一致

#[test]
fn the_summary_line_agrees_with_the_traceability_counters() {
    let (storage, workspace, _sources) = build();
    let service = QueryService::new(storage, QueryLimits::default());
    // 不带来源条件的 `drain` 是**全工作区**取数：九行混在一起，每行仍要能回溯。
    // 与 `cross_source_window` 的对比恰好说明后者的来源过滤不是多余的。
    let outcome = service
        .drain(
            &jpa_query::QueryRequest::time_range(workspace, FULL_START, FULL_END)
                .with_limits(QueryLimits::default()),
            &CancelToken::new(),
        )
        .expect("整工作区取数");
    assert_eq!(outcome.len(), 9, "三源合计九行");
    assert!(outcome.all_rows_traceable());
    let summary = outcome.summary();
    // 摘要里的「定位 a/b」必须与结构体字段一致，否则报告与对象各说一套
    let expected = format!("定位 {}/{}", outcome.locators.len(), outcome.len());
    assert!(summary.contains(&expected), "{summary} 里没有 {expected}");
    assert_eq!(
        outcome.locators.len() + outcome.unresolved_locators,
        outcome.len()
    );
}

/// 单数据集窗口查询（便于断言报错点名哪个数据集）。
fn cross_single(
    service: &QueryService,
    source: &Source,
    start: i64,
    end: i64,
    workspace: WorkspaceId,
) -> Result<Vec<(DatasetId, QueryOutcome)>, jpa_kernel::JpaError> {
    service.cross_source_window(
        &[source.dataset_id],
        start,
        end,
        workspace,
        &QueryLimits::default(),
        &CancelToken::new(),
    )
}
