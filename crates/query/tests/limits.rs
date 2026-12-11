//! WP-P2-011 验收测试 —— JPA-07-005 §12.5 的六项查询限制与取消能力。
//!
//! ## 这份测试只回答一个问题
//!
//! 「查询超过资源预算时，返回的是明确的限制状态，还是把整个应用卡死」（§12.5 原话）。
//! 所以每个测试都同时断言三件事：
//!
//! 1. **退出被命名**——终态必须是 `Limited(<哪一项>)`，不能是一条空结果或一句泛化错误；
//! 2. **退出是及时的**——用 `Instant` 卡住墙上时间，排队等待、跑完全表都算失败；
//! 3. **退出是诚实的**——拿不到实测数据的限制必须登记为「未执行」，
//!    不许伪造成「检查过且通过」（见 [`unenforced 项`] 那个测试）。
//!
//! ## 两条容易被写坏的断言
//!
//! - **并发不能排队**：`Semaphore::acquire().await` 式实现在预算打满时的表现
//!   恰好就是「应用卡死」，因此这里断言的是**返回延迟**而不是拒绝次数；
//! - **名额必须持有到取数结束**：如果实现只在入队校验时拿一下名额就归还，
//!   `max_concurrency` 会变成报告里的装饰。[`admission_permit_is_held_until_the_fetch_finishes`]
//!   通过在查询运行期间观察 `active() == 1` 来锁死这条语义——回归时会直接失败。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jpa_data_access::PageMode;
use jpa_kernel::{DatasetId, Timestamp, WorkspaceId};
use jpa_query::limits::QueryStatus;
use jpa_query::reader::ScanRequest;
use jpa_query::{
    sample_memory, Budget, CancelToken, LimitKind, MemoryCheck, MemoryReading, QueryLimits,
    QueryOutcome, QueryRequest, QueryService, DEFAULT_MAX_CONCURRENCY, DEFAULT_MAX_DURATION_MS,
    DEFAULT_MAX_MEMORY_BYTES, DEFAULT_MAX_RECORDS, DEFAULT_MAX_SCANNED_BYTES,
};
use jpa_storage::{
    DatasetRecord, DatasetState, DatasetType, EntityRow, FieldValue, OpenOptions, Storage,
    TimeRangeRecord, WorkspaceLayout,
};

/// 从错误里取回被命中的限制维度。
///
/// `JpaError` 刻意不开放诊断读取器——诊断只随 `--json` 序列化输出（kernel 的
/// `ErrorJson.context.diagnostics`）。因此这里按 **CLI 实际拿到的形态**断言：
/// 它同时钉住「limit_kind 能不能到达调用方」这条契约，而不只是内部字段有没有写。
fn limit_kind_of(error: &jpa_kernel::JpaError) -> Option<String> {
    error_json(error)["context"]["diagnostics"]["limit_kind"]
        .as_str()
        .map(str::to_string)
}

/// 错误的语义分类。
///
/// [`jpa_kernel::JpaError::error_code_label`] 给的是**进程退出码**
/// （USAGE_ERROR / RESOURCE_LIMIT / CANCELLED），而 §12.5 关心的是「哪一类失败」。
/// 两者不是一回事：并发超限与参数非法的退出码不同但语义分类也不同，
/// 只断言其中一个会漏掉「分类对、退出码错」这类回归。
fn error_kind_of(error: &jpa_kernel::JpaError) -> Option<String> {
    error_json(error)["error_kind"].as_str().map(str::to_string)
}

fn error_json(error: &jpa_kernel::JpaError) -> serde_json::Value {
    serde_json::to_value(error).expect("错误可序列化")
}

/// 固定的时间基准（Unix 毫秒），避免测试结果随真实时钟漂移。
const T0: i64 = 1_700_000_000_000;

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

/// 一行 `event_record`。
///
/// `event_time` 与 `end_time` 必须同时给：时间谓词是跨区间条件
/// 「`end_time >= 窗口起 AND event_time <= 窗口止`」，缺任一端都会让行被 NULL 比较
/// 吃掉，那时测试证明的是「条件写错了」而不是「限制生效了」。
fn event_row(workspace: WorkspaceId, index: u32) -> EntityRow {
    let at = T0 + i64::from(index) * 10;
    let mut row = EntityRow::new("event_record", format!("ev{index:05}"));
    row.set("workspace_id", FieldValue::Text(workspace.to_string()));
    row.set("event_type", FieldValue::Text("ALLOC".to_string()));
    row.set("event_name", FieldValue::Text(format!("alloc-{index}")));
    row.set("category", FieldValue::Text("jdk.Allocation".to_string()));
    row.set("event_time", FieldValue::timestamp(at));
    row.set("start_time", FieldValue::timestamp(at));
    row.set("end_time", FieldValue::timestamp(at + 5));
    row.set("duration_ns", FieldValue::Integer(5_000_000));
    row.set("created_at", FieldValue::timestamp(at));
    row.set("updated_at", FieldValue::timestamp(at));
    row.set("status", FieldValue::Text("ACTIVE".to_string()));
    row.set("version", FieldValue::Integer(1));
    row
}

/// 建好库并写入 `count` 行事件的内存存储。
fn seeded(count: u32) -> (Storage, WorkspaceId) {
    let storage = Storage::in_memory(&OpenOptions::default()).expect("打开内存库");
    let workspace = WorkspaceId::new();
    let rows: Vec<EntityRow> = (0..count)
        .map(|index| event_row(workspace, index))
        .collect();
    storage.metadata().put_many(&rows).expect("写入事件行");
    (storage, workspace)
}

/// 覆盖全部已写入事件的窗口 + 指定分页形态与预算。
fn window(workspace: WorkspaceId, page: PageMode, limits: QueryLimits) -> QueryRequest {
    QueryRequest::time_range(workspace, T0 - 1_000, T0 + 100_000_000)
        .with_page(page)
        .with_limits(limits)
}

/// KEYSET 首页（游标推进键固定为 `rowid`）。
fn keyset(page_size: u32) -> PageMode {
    PageMode::Keyset {
        cursor: None,
        page_size,
    }
}

fn ids(outcome: &QueryOutcome) -> HashSet<String> {
    outcome
        .rows
        .iter()
        .filter_map(|row| row.text("id").map(str::to_string))
        .collect()
}

fn expected_ids(count: u32) -> HashSet<String> {
    (0..count).map(|index| format!("ev{index:05}")).collect()
}

/// 列式分块文件的行（表名 `event` 是列式 schema 的标识，与元数据表 `event_record` 无关）。
fn part_rows(count: u32) -> Vec<EntityRow> {
    (0..count)
        .map(|index| {
            let mut row = EntityRow::new("event", format!("p{index:05}"));
            row.set(
                "event_time",
                FieldValue::timestamp(T0 + i64::from(index) * 10),
            );
            row.set(
                "end_time",
                FieldValue::timestamp(T0 + i64::from(index) * 10 + 5),
            );
            row.set("kind", FieldValue::Text(format!("k{}", index % 3)));
            row
        })
        .collect()
}

// ------------------------------------------------------------ 预算配置本身

#[test]
fn six_spec_dimensions_are_named_and_only_five_are_numeric() {
    assert_eq!(
        LimitKind::ALL.len(),
        6,
        "§12.5 列了六项限制，少一项就是能力缺口"
    );
    let labels: Vec<&str> = LimitKind::ALL.iter().map(|kind| kind.label()).collect();
    for expected in [
        "MAX_RECORDS",
        "MAX_SCANNED_BYTES",
        "MAX_DURATION",
        "MAX_MEMORY",
        "MAX_CONCURRENCY",
        "CANCELLED",
    ] {
        assert!(labels.contains(&expected), "缺 {expected}，实际 {labels:?}");
    }
    let unique: HashSet<&str> = labels.iter().copied().collect();
    assert_eq!(unique.len(), labels.len(), "标签不得重复");

    let defaults = QueryLimits::default();
    // 第六项「取消能力」由 CancelToken 承担。把它算成数值预算会让
    // 「五项配置 + 一个令牌」被误读成「六项可调参数」。
    assert_eq!(defaults.numeric_limit_count(), 5);
    assert_eq!(defaults.max_records, DEFAULT_MAX_RECORDS);
    assert_eq!(defaults.max_scanned_bytes, DEFAULT_MAX_SCANNED_BYTES);
    assert_eq!(defaults.max_duration_ms, DEFAULT_MAX_DURATION_MS);
    assert_eq!(defaults.max_memory_bytes, DEFAULT_MAX_MEMORY_BYTES);
    assert_eq!(defaults.max_concurrency, DEFAULT_MAX_CONCURRENCY);
    assert!(defaults.validate().is_ok());

    // 「用户不要了」与「资源不够」必须分开：前者是正常控制流，
    // 记成资源超限会让一次主动取消在报告里看起来像故障。
    assert!(!LimitKind::Cancelled.is_resource_limit());
    for kind in LimitKind::ALL {
        if kind != LimitKind::Cancelled {
            assert!(kind.is_resource_limit(), "{kind:?} 属于资源限制");
        }
    }

    // 两份会让任何查询都进不来的配置必须在入口就被否定，
    // 否则表现是「查询全都失败」，排查方向会被带到存储层去。
    assert!(QueryLimits::zeroed().validate().is_err());
    assert!(QueryLimits {
        max_concurrency: 0,
        ..QueryLimits::default()
    }
    .validate()
    .is_err());
    assert!(QueryLimits {
        max_duration_ms: 0,
        ..QueryLimits::default()
    }
    .validate()
    .is_err());
}

#[test]
fn an_impossible_budget_is_rejected_at_validation_not_after_a_hang() {
    let (storage, workspace) = seeded(10);
    let service = QueryService::new(storage, QueryLimits::default());
    let started = Instant::now();
    let error = service
        .fetch_page(
            &window(workspace, PageMode::first_page(), QueryLimits::zeroed()),
            &CancelToken::new(),
        )
        .expect_err("zeroed 的 max_duration_ms = 0 等价于「立即取消」，应当被拒");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "非法预算必须当场拒绝"
    );
    assert_eq!(error.error_code_label(), "USAGE_ERROR");
    assert_eq!(error_kind_of(&error), Some("INVALID_INPUT".to_string()));
    assert!(
        error.summary().contains("MAX_DURATION") || error.summary().contains("max_duration"),
        "{error}"
    );
    // 校验失败同样要归还名额：漏归还的表现是「跑了几次坏请求之后服务再也查不动了」
    assert_eq!(service.concurrency().active(), 0);
}

// ------------------------------------------------------------ 第 5 项：并发

#[test]
fn concurrency_exhaustion_is_rejected_immediately_not_queued() {
    let (storage, workspace) = seeded(20);
    let limits = QueryLimits {
        max_concurrency: 1,
        ..QueryLimits::default()
    };
    let service = QueryService::new(storage, limits);
    let held = service.concurrency().try_acquire().expect("第一个名额");

    let started = Instant::now();
    let error = service
        .fetch_page(
            &window(workspace, PageMode::first_page(), QueryLimits::default()),
            &CancelToken::new(),
        )
        .expect_err("名额被占时必须被拒，而不是排队等待");
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_millis(200),
        "等了 {waited:?} 才失败 —— 说明实现在排队，那正是 §12.5 要避免的卡死"
    );
    assert_eq!(error.error_code_label(), "RESOURCE_LIMIT");
    assert_eq!(
        error_kind_of(&error),
        Some("RESOURCE_EXHAUSTED".to_string())
    );
    assert_eq!(limit_kind_of(&error), Some("MAX_CONCURRENCY".to_string()));
    assert_eq!(service.concurrency().rejected(), 1);
    assert_eq!(
        service.concurrency().active(),
        1,
        "名额仍由 `held` 占据，被拒的请求没有偷偷占位"
    );

    drop(held);
    assert_eq!(
        service.concurrency().active(),
        0,
        "Permit 的 Drop 必须归还名额"
    );
    let outcome = service
        .fetch_page(
            &window(workspace, PageMode::first_page(), QueryLimits::default()),
            &CancelToken::new(),
        )
        .expect("归还名额后同一服务应当可以查询");
    assert_eq!(outcome.status, QueryStatus::Complete);
    assert_eq!(service.concurrency().peak(), 1, "预算为 1，峰值不得超过");
}

#[test]
fn concurrent_drains_on_a_shared_budget_never_exceed_it() {
    // 四个入口共享同一份并发额度（try_clone 复用 Arc），预算 2。
    // 断言的是不变式「峰值 ≤ 上限」，而不是具体的拒绝次数——后者取决于调度，
    // 写死会让测试在别的机器上假失败。
    let (storage, workspace) = seeded(200);
    let limits = QueryLimits {
        max_concurrency: 2,
        ..QueryLimits::default()
    };
    let service = Arc::new(QueryService::new(storage, limits.clone()));
    let token = CancelToken::new();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let worker = Arc::clone(&service);
        let worker_token = token.clone();
        let workspace_id = workspace;
        handles.push(std::thread::spawn(move || {
            let mut done = 0_usize;
            // 多轮循环制造真实的并发重叠，单轮太短容易全部错开而测不出互斥。
            for _ in 0..40 {
                let request = window(workspace_id, keyset(8), QueryLimits::default());
                match worker.drain(&request, &worker_token) {
                    Ok(outcome) => done += outcome.len(),
                    Err(_) => continue,
                }
            }
            done
        }));
    }
    let total: usize = handles
        .into_iter()
        .map(|h| h.join().expect("worker 不得 panic"))
        .sum();
    assert!(
        service.concurrency().peak() <= 2,
        "峰值并发 {} 突破了预算 2",
        service.concurrency().peak()
    );
    assert!(
        service.concurrency().rejected() > 0,
        "四路抢两个名额必然有拒绝"
    );
    assert_eq!(service.concurrency().active(), 0, "全部归还");
    // 被拒的那几轮返回 0 行，因此总行数只作下界断言：它证明查询确实在跑，
    // 而不是从一开始就被全部拒掉。
    assert!(total > 0, "并发路径上一条结果都没有，说明名额永远抢不到");
}

/// 本测试是「名额持有到取数结束」这条语义的回归守护。
///
/// 曾经写坏的样子：`admit()` 取到 permit 后立刻 `drop`，于是 `max_concurrency`
/// 只在微秒级的校验窗口里生效，实际取数完全不受限。这里不是靠「拒绝次数」
/// 发现它的——那个量在两种实现下都可能很好看——而是直接在**取数进行中**读
/// `active()`：permit 与取数同生命周期才可能读到 1。
#[test]
fn admission_permit_is_held_until_the_fetch_finishes() {
    // 6000 行 / 每批 5 行 = 1200 次往返，足够让取数过 admit 之后仍在跑。
    let (storage, workspace) = seeded(6_000);
    let limits = QueryLimits {
        max_concurrency: 1,
        max_duration_ms: 60_000,
        ..QueryLimits::default()
    };
    let service = Arc::new(QueryService::new(storage, limits.clone()));
    let token = CancelToken::new();
    let request = window(workspace, keyset(5), limits);
    let worker_service = Arc::clone(&service);
    let worker_token = token.clone();
    let started = Instant::now();
    let worker = std::thread::spawn(move || worker_service.drain(&request, &worker_token));

    // 自旋等「查询已拿到名额」。permit 若从未能获取，这里会一直转到超时。
    let mut acquired = false;
    while started.elapsed() < Duration::from_secs(5) {
        if service.concurrency().active() == 1 {
            acquired = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(acquired, "从未观察到名额被获取，并发计数可能从未生效");

    // 关键一跳：等取数真正进入批次循环后再看。如果 permit 在 admit 里就被归还，
    // 此处必然读到 0（而查询还在跑几百毫秒）。
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(
        service.concurrency().active(),
        1,
        "取数进行中名额已被归还 —— max_concurrency 形同装饰"
    );

    let cancelled_at = Instant::now();
    token.cancel();
    let outcome = worker
        .join()
        .expect("worker 不得 panic")
        .expect("取消应当产出部分结果而不是硬错误");
    let latency = cancelled_at.elapsed();
    assert!(
        latency < Duration::from_secs(2),
        "取消后过了 {latency:?} 才退出 —— 取消粒度失效"
    );
    assert!(outcome.status.is_limited());
    assert_eq!(
        outcome.status.hit().map(|hit| hit.kind),
        Some(LimitKind::Cancelled)
    );
    assert!(
        (outcome.rows.len() as u64) < 6_000,
        "读完了全表说明取消没能打断多页循环"
    );
    assert!(!outcome.rows.is_empty(), "已取回的部分行要保留");
    assert_eq!(service.concurrency().active(), 0, "查询结束必须归还名额");
}

// ------------------------------------------------------------ 第 6 项：取消

#[test]
fn a_cancelled_token_stops_the_query_before_any_storage_round_trip() {
    let (storage, workspace) = seeded(10);
    let service = QueryService::new(storage, QueryLimits::default());
    let token = CancelToken::new();
    token.cancel();
    assert!(token.is_cancelled());
    assert!(token.check().is_err());

    for (name, result) in [
        (
            "fetch_page",
            service.fetch_page(
                &window(workspace, PageMode::first_page(), QueryLimits::default()),
                &token,
            ),
        ),
        (
            "drain",
            service.drain(
                &window(workspace, keyset(2), QueryLimits::default()),
                &token,
            ),
        ),
    ] {
        let error = result.expect_err(&format!("{name} 不得执行已取消的请求"));
        // 取消必须是 CANCELLED 而不是 RESOURCE_EXHAUSTED：调用方靠错误码区分
        // 「用户按了停止」与「机器不够」，混成一个就没法正确处理。
        assert_eq!(error.error_code_label(), "CANCELLED", "{name} 的错误码");
        assert_eq!(limit_kind_of(&error), Some("CANCELLED".to_string()));
    }
    assert_eq!(service.concurrency().active(), 0);
    assert_eq!(
        service.concurrency().rejected(),
        0,
        "取消不是资源超限，不该计入并发拒绝"
    );
}

#[test]
fn cancel_beats_an_elapsed_deadline_in_the_reported_reason() {
    let token = CancelToken::new();
    token.cancel();
    let budget = Budget::new(
        QueryLimits {
            max_duration_ms: 1,
            max_memory_bytes: 0,
            ..QueryLimits::default()
        },
        token,
    );
    // 让时间预算也真实越界，这样「两个都命中」才是成立的前提。
    std::thread::sleep(Duration::from_millis(3));
    assert!(budget.check_time().is_err());
    // 顺序有意义：用户意图优先。把取消报成超时会诱导调用方去放宽预算。
    assert_eq!(
        budget.check_deadline().map(|hit| hit.kind),
        Some(LimitKind::Cancelled)
    );
}

// ------------------------------------------------------------ 第 1 项：记录数

#[test]
fn record_budget_returns_partial_rows_and_never_skips() {
    let (storage, workspace) = seeded(10);
    let service = QueryService::new(storage, QueryLimits::default());
    let limits = QueryLimits {
        max_records: 6,
        ..QueryLimits::default()
    };
    let outcome = service
        .drain(&window(workspace, keyset(4), limits), &CancelToken::new())
        .expect("预算截断返回部分结果，不是错误");

    assert_eq!(outcome.len(), 6);
    assert!(outcome.is_partial());
    assert_eq!(
        outcome.status.hit().map(|hit| hit.kind),
        Some(LimitKind::Records)
    );
    assert_eq!(outcome.status.hit().map(|hit| hit.allowed), Some(6));
    assert_eq!(outcome.status.hit().map(|hit| hit.used), Some(6));
    assert_eq!(outcome.usage.records, 6);
    assert!(outcome.has_more, "被截断时必须声明还有下一批");
    assert_eq!(outcome.mode, "KEYSET");
    let cursor = outcome.cursor.clone().expect("截断后仍要给出游标");
    assert_eq!(cursor.column, "rowid");

    // 关键性质：续查必须覆盖剩下的全部行。实现里被丢掉的那几行不能被游标跳过，
    // 宁可下一页重复一次，也不能漏读——漏读会让「全量导出」静默缺一块。
    let follow_up = QueryRequest::time_range(workspace, T0 - 1_000, T0 + 100_000_000)
        .with_page(PageMode::Keyset {
            cursor: outcome.cursor.clone(),
            page_size: 4,
        })
        .with_limits(QueryLimits::default());
    let rest = service
        .drain(&follow_up, &CancelToken::new())
        .expect("续查");
    let merged: HashSet<String> = ids(&outcome).union(&ids(&rest)).cloned().collect();
    assert_eq!(merged, expected_ids(10), "两次合起来必须覆盖全表");
    assert!(
        ids(&rest).contains("ev00005"),
        "被截断的那批的最后一行必须在续查里重新出现: {:?}",
        ids(&rest)
    );
}

#[test]
fn a_small_query_completes_without_being_truncated() {
    let (storage, workspace) = seeded(10);
    let service = QueryService::new(storage, QueryLimits::default());
    let outcome = service
        .drain(
            &window(workspace, keyset(4), QueryLimits::default()),
            &CancelToken::new(),
        )
        .expect("小查询应完整取回");
    assert_eq!(outcome.status, QueryStatus::Complete);
    assert!(!outcome.is_partial());
    assert_eq!(outcome.len(), 10);
    assert!(!outcome.has_more);
    assert_eq!(outcome.round_trips, 3, "10 行 / 每批 4 行 = 3 次往返");
    assert_eq!(ids(&outcome), expected_ids(10));
    assert_eq!(outcome.status.describe(), "COMPLETE");
    assert_eq!(outcome.usage.records, 10, "用量记账要等于实际返回行数");
}

#[test]
fn an_exhausted_record_budget_reports_limited_even_when_data_remains() {
    let (storage, workspace) = seeded(10);
    let service = QueryService::new(storage, QueryLimits::default());
    let limits = QueryLimits {
        max_records: 0,
        ..QueryLimits::default()
    };
    // max_records = 0 是合法配置（「一行都不许返回」），因此它必须给出
    // 明确状态而不是 panic 或空结果冒充「查不到」。
    let outcome = service
        .drain(&window(workspace, keyset(4), limits), &CancelToken::new())
        .expect("零记录预算是合法配置");
    assert!(outcome.is_empty());
    assert_eq!(
        outcome.status.hit().map(|hit| hit.kind),
        Some(LimitKind::Records)
    );
    assert_eq!(outcome.status.describe(), "LIMITED(MAX_RECORDS)");
    assert!(outcome.has_more, "还有数据没给出去就要说");
}

// ------------------------------------------------------------ 第 3 项：执行时间

#[test]
fn elapsed_budget_stops_a_long_drain_instead_of_running_it_out() {
    let (storage, workspace) = seeded(5_000);
    let service = QueryService::new(storage, QueryLimits::default());
    let limits = QueryLimits {
        max_duration_ms: 1,
        ..QueryLimits::default()
    };
    let started = Instant::now();
    let outcome = service
        .drain(&window(workspace, keyset(1), limits), &CancelToken::new())
        .expect("超时截断返回部分结果");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "1ms 预算却跑了 {elapsed:?}：截止检查没有生效"
    );
    assert_eq!(
        outcome.status.hit().map(|hit| hit.kind),
        Some(LimitKind::Elapsed)
    );
    assert!(outcome.usage.elapsed_ms >= 1);
    assert!((outcome.rows.len() as u64) < 5_000);
    // 交付不变式是「已完成几次往返就必须交出几行」（本页宽 1），而不是「任何预算下都
    // 至少返回一行」。后者是一条依赖墙钟抖动的假设：重载下线程可能在第一次
    // `check_deadline()` 之前就被调度出去，此时确实一行都没取回，空结果加
    // LIMITED(MAX_DURATION) 才是正确交付。上一版把它写成非空断言，于是在全库
    // 并行负载下出现假红（2026-11-30 复现一次；单独重跑 7/7 绿）。
    assert_eq!(
        outcome.rows.len() as u64,
        outcome.round_trips as u64,
        "已完成 {} 次往返却交付 {} 行：已取回的部分不得整批丢弃",
        outcome.round_trips,
        outcome.rows.len()
    );
    // 被时间预算截断时必须声明还有下一批：5 000 行只回了 1 行却被当成「查完了」
    // 就是漏读（`drain()` 的截止分支与 `query()` 同一口径）。
    assert!(outcome.has_more, "因时间预算截断时必须声明还有下一批");
    // 升级成硬错误时必须是 TIMEOUT：CLI 靠它决定「放宽预算重试」还是「停止」。
    let hit = outcome.status.hit().cloned().expect("已命中时间预算");
    assert!(hit.is_resource_limit());
    let error = hit.into_error("drain");
    // 超时必须能被识别成 TIMEOUT：CLI 靠它决定「放宽预算重试」还是「停止」。
    assert_eq!(error.error_code_label(), "TIMEOUT");
    assert_eq!(error_kind_of(&error), Some("TIMEOUT".to_string()));
    assert_eq!(limit_kind_of(&error), Some("MAX_DURATION".to_string()));
}

/// 稳定地落进「页已取回、记账时才撞上超时」这条分支。
///
/// 上面的 1ms 用例只能靠抖动碰到它；这里用 30ms：首轮开头必定通过截止检查
/// （才刚开始），一次单行往返只需微秒级，因此 `round_trips >= 1`；而 5 000 行
/// 的单行翻页需数百毫秒，绝跑不完。旧实现会在这条分支里丢弃已取回的整页，
/// 使「已完成的往返」与「交付的行数」脱钩。
#[test]
fn a_deadline_hit_after_a_completed_fetch_still_delivers_that_page() {
    let (storage, workspace) = seeded(5_000);
    let service = QueryService::new(storage, QueryLimits::default());
    let limits = QueryLimits {
        max_duration_ms: 30,
        ..QueryLimits::default()
    };
    let outcome = service
        .drain(&window(workspace, keyset(1), limits), &CancelToken::new())
        .expect("超时截断返回部分结果");

    assert_eq!(
        outcome.status.hit().map(|hit| hit.kind),
        Some(LimitKind::Elapsed),
        "30ms 预算下应因时间被截断"
    );
    assert!(
        outcome.round_trips >= 1,
        "至少完成一次往返，否则本用例没有覆盖目标分支"
    );
    assert!(
        !outcome.rows.is_empty(),
        "已取回的页必须交付：完成 {} 次往返却一行都没返回就是整批丢弃",
        outcome.round_trips
    );
    assert_eq!(
        outcome.rows.len() as u64,
        outcome.round_trips as u64,
        "页宽 1 时交付行数必须等于已完成的往返数"
    );
    assert_eq!(
        outcome.usage.records,
        outcome.rows.len() as u64,
        "用量记账要等于实际交付行数，否则调用方看不到真实开销"
    );
    assert!((outcome.rows.len() as u64) < 5_000, "必须确实被截断");
    assert!(outcome.has_more, "被截断后仍要说还有下一批");
}

// ------------------------------------------------------------ 第 2 项：扫描量

#[test]
fn scanned_bytes_is_enforced_on_the_columnar_path_and_declared_unenforced_otherwise() {
    let dir = tempfile::tempdir().expect("临时目录");
    let layout = WorkspaceLayout::new(dir.path());
    layout.ensure().expect("建立工作区目录布局");
    let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开存储");
    let workspace = WorkspaceId::new();
    let dataset_id = DatasetId::new();

    let engine = storage
        .columnar(dataset_id, 1, "event", ts(T0))
        .expect("列式写入句柄");
    engine
        .write("parts/a.col", "event", &part_rows(100), 8, ts(T0))
        .expect("写入第一个分块文件");
    let manifest = engine
        .write("parts/b.col", "event", &part_rows(100), 8, ts(T0 + 1_000))
        .expect("写入第二个分块文件");
    // 两个真实文件的字节数，**按清单顺序**取：扫描流就是按这个顺序逐文件推进的，
    // 排序后的「较小值」不代表第一个文件，拿它做预算会让两个场景的期望错位。
    let sizes: Vec<u64> = manifest
        .files
        .iter()
        .map(|entry| entry.size_bytes)
        .collect();
    assert_eq!(sizes.len(), 2, "清单里应该有两个数据文件");
    assert!(
        sizes.iter().all(|size| *size > 1),
        "分块文件必须占真实字节: {sizes:?}"
    );
    let mut record = DatasetRecord::created(dataset_id, workspace, DatasetType::Event, 1, ts(T0));
    record.manifest = Some(manifest);
    record.record_count = 200;
    record.state = DatasetState::Ready;
    record.time_range = TimeRangeRecord::closed(T0, T0 + 1_990);
    storage.datasets().create(&record).expect("登记数据集");

    let service = QueryService::new(storage.clone(), QueryLimits::default());
    // 场景 A：预算刚好够第一个文件。第二个文件必须被读完、被记账，但它的行不能返回。
    let tight = QueryLimits {
        max_scanned_bytes: sizes[0],
        ..QueryLimits::default()
    };
    let scan = service
        .scan(&ScanRequest::new(dataset_id), &tight, &CancelToken::new())
        .expect("扫描超限返回部分结果");
    assert_eq!(
        scan.status.hit().map(|hit| hit.kind),
        Some(LimitKind::ScannedBytes)
    );
    assert_eq!(
        scan.status.hit().map(|hit| hit.allowed),
        Some(sizes[0]),
        "预算就是调用方给的那个值"
    );
    assert!(
        scan.usage.scanned_bytes > sizes[0],
        "超限后的用量含被拒那一批"
    );
    assert_eq!(
        scan.pushdown.files_scanned, 2,
        "第二个文件已经被真的读出来了，必须出现在扫描现场里"
    );
    assert_eq!(scan.files.len(), 2, "读过哪几个文件要能回溯");
    assert!(
        scan.rows.len() <= 100,
        "超限那一批的行不能交付: 实际 {} 行",
        scan.rows.len()
    );
    assert_eq!(
        scan.usage.scanned_bytes,
        sizes[0] + sizes[1],
        "用量 = 两个真实文件的字节数之和"
    );
    assert!(
        scan.audit.was_enforced(LimitKind::ScannedBytes),
        "列式路径拿得到真实扫描量，必须登记为已执行"
    );
    assert!(
        scan.audit.is_complete(),
        "列式路径六项应全部执行：{}",
        scan.audit.describe()
    );

    // 场景 B：预算连第一个字节都不够。超限也必须点出「是哪个文件越的界」，
    // 否则报告会出现「扫了 N 字节但一个文件都没扫」这种自相矛盾的现场。
    let impossible = QueryLimits {
        max_scanned_bytes: 1,
        ..QueryLimits::default()
    };
    let first_only = service
        .scan(
            &ScanRequest::new(dataset_id),
            &impossible,
            &CancelToken::new(),
        )
        .expect("最小预算仍要给出可解释的现场");
    assert_eq!(
        first_only.status.hit().map(|hit| hit.kind),
        Some(LimitKind::ScannedBytes)
    );
    assert_eq!(first_only.pushdown.files_scanned, 1, "只有第一个文件被读过");
    assert_eq!(first_only.files.len(), 1);
    assert_eq!(first_only.files[0], scan.files[0], "首个文件必须是同一个");
    assert!(
        first_only.rows.is_empty(),
        "越界那一批的行不能交付: 实际 {} 行",
        first_only.rows.len()
    );
    assert_eq!(first_only.usage.scanned_bytes, sizes[0]);
    assert_eq!(first_only.pushdown.records_in_store, 100);

    // 元数据表路径没有「扫描字节」这个可观测量。把它记成「已执行且通过」
    // 等于伪造证据，因此必须出现在 unenforced 里并带上原因。
    let rows: Vec<EntityRow> = (0..5).map(|index| event_row(workspace, index)).collect();
    storage.metadata().put_many(&rows).expect("写入元数据行");
    let meta = service
        .fetch_page(
            &window(workspace, PageMode::first_page(), QueryLimits::default()),
            &CancelToken::new(),
        )
        .expect("元数据查询");
    assert!(!meta.audit.is_complete());
    assert!(!meta.audit.was_enforced(LimitKind::ScannedBytes));
    let unenforced = meta
        .audit
        .unenforced
        .iter()
        .find(|item| item.kind == LimitKind::ScannedBytes)
        .expect("必须登记未执行项");
    assert!(!unenforced.reason.is_empty(), "未执行要说明为什么");
    assert!(meta.audit.describe().contains("MAX_SCANNED_BYTES"));
    assert!(
        meta.audit.was_enforced(LimitKind::Records),
        "其余五项在元数据路径上都是真执行了的"
    );
    assert!(
        meta.pushdown
            .applied
            .iter()
            .any(|entry| entry.starts_with("event_time")),
        "时间谓词要留下下推证据: {:?}",
        meta.pushdown.applied
    );
    assert_eq!(meta.time_semantics, Some(jpa_query::TimeSemantics::Event));
}

// ------------------------------------------------------------ 第 4 项：内存

#[test]
fn the_memory_probe_reports_its_own_source_or_says_it_cannot_measure() {
    // 这条是环境能力声明：§12.5 的内存结论必须建立在实测之上，
    // 因此先锁死「实测到底可不可得」，后面的三态断言才有意义。
    match sample_memory() {
        MemoryReading::Measured { bytes, source } => {
            assert!(bytes > 0, "一个活进程不可能常驻 0 字节");
            assert!(!source.is_empty(), "探针来源要进证据链，否则结论无法复核");
        }
        MemoryReading::Unavailable { reason } => {
            assert!(!reason.is_empty(), "测不到必须说明原因");
        }
    }
}

#[test]
fn memory_check_is_three_state_and_never_claims_an_unmeasured_pass() {
    let baseline_available = sample_memory().is_measured();
    let budget = Budget::new(QueryLimits::default(), CancelToken::new());
    assert_eq!(
        budget.usage().memory_baseline_measured,
        baseline_available,
        "基线是否已知必须与探针能力一致：填 0 冒充基线会让增量计算出一个假数字"
    );

    // 1 字节预算 + 真实分配：绝大多数平台上这会命中超限；
    // 万一增量小于页粒度而报「在预算内」，那个 Within 也必须来自实测而不是猜测。
    let tight = Budget::new(
        QueryLimits {
            max_memory_bytes: 1,
            ..QueryLimits::default()
        },
        CancelToken::new(),
    );
    let ballast = vec![7u8; 8 << 20];
    std::hint::black_box(&ballast);
    match tight.check_memory() {
        MemoryCheck::Exceeded { hit, reading } => {
            assert!(reading.is_measured(), "Exceeded 只能来自实测");
            assert_eq!(hit.kind, LimitKind::Memory);
            assert_eq!(hit.allowed, 1);
            assert!(hit.used > 0, "超限量必须是实测增量");
            assert!(hit.is_resource_limit());
            assert_eq!(hit.into_error("drain").error_code_label(), "RESOURCE_LIMIT");
        }
        MemoryCheck::Within(reading) => {
            assert!(reading.is_measured(), "Within 必须来自实测：{reading:?}");
        }
        MemoryCheck::Unverified { reason } => {
            assert!(!reason.is_empty(), "第三态必须说明为什么没执行");
        }
    }
    std::hint::black_box(&ballast);
}

#[test]
fn a_query_outcome_states_a_memory_verdict_of_some_kind() {
    let (storage, workspace) = seeded(50);
    let service = QueryService::new(storage, QueryLimits::default());
    let outcome = service
        .drain(
            &window(workspace, keyset(10), QueryLimits::default()),
            &CancelToken::new(),
        )
        .expect("查询完成");
    // 反向不变式：只有实测到超限才允许把状态写成 Limited(Memory)。
    if matches!(outcome.status.hit(), Some(hit) if hit.kind == LimitKind::Memory) {
        assert!(
            matches!(outcome.memory, MemoryCheck::Exceeded { .. }),
            "状态说内存超限，内存结论却支持这一点"
        );
    }
    assert_eq!(
        outcome.memory.is_within(),
        matches!(outcome.memory, MemoryCheck::Within(_))
    );
}

// ------------------------------------------------------------ 汇总：六项都能命名

#[test]
fn every_limit_kind_that_fires_is_named_in_the_outcome() {
    let (storage, workspace) = seeded(300);
    let service = QueryService::new(storage, QueryLimits::default());
    let mut named: HashSet<LimitKind> = HashSet::new();

    let records = service
        .drain(
            &window(
                workspace,
                keyset(8),
                QueryLimits {
                    max_records: 5,
                    ..QueryLimits::default()
                },
            ),
            &CancelToken::new(),
        )
        .expect("records");
    named.extend(records.status.hit().map(|hit| hit.kind));

    let elapsed = service
        .drain(
            &window(
                workspace,
                keyset(1),
                QueryLimits {
                    max_duration_ms: 1,
                    ..QueryLimits::default()
                },
            ),
            &CancelToken::new(),
        )
        .expect("elapsed");
    named.extend(elapsed.status.hit().map(|hit| hit.kind));

    let cancelled_token = CancelToken::new();
    cancelled_token.cancel();
    let cancelled = service
        .fetch_page(
            &window(workspace, PageMode::first_page(), QueryLimits::default()),
            &cancelled_token,
        )
        .expect_err("cancelled");
    assert_eq!(
        limit_kind_of(&cancelled),
        Some("CANCELLED".to_string()),
        "取消同样要能被命名"
    );
    named.insert(LimitKind::Cancelled);

    // ScannedBytes 与 Memory 分别由专测覆盖（前者要列式文件，后者要真实增量），
    // Concurrency 由上面两个并发专测覆盖：这里断言的是「每一项都有具名退出」这件事
    // 在本 crate 里成立，而不是指望一次调用触发全部六项。
    for kind in [LimitKind::Records, LimitKind::Elapsed, LimitKind::Cancelled] {
        assert!(named.contains(&kind), "{kind:?} 的退出没有被命名");
    }
    assert!(records.is_partial() && elapsed.is_partial());
    assert_eq!(service.concurrency().active(), 0, "全程没有名额泄漏");
}
