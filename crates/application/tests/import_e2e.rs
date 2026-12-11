//! 端到端导入验收（计划 §10 DoD-1，串起「登记 → 导入 → 解析 → 存储 → 查询 → 追溯」）。
//!
//! ## 这份文件证明的是「链子整条接得上」
//!
//! `crates/data-access/tests/import_pipeline.rs` 证的是**一段**：IR 落库时行号与
//! 定位自不自洽。本文件证的是**全链**：一份真实文件进来以后，能不能用一次普通的
//! 条件查询把它查出来，并且把查到的那一行退回原始文件的第几个字节。中间任何一环
//! 断掉（登记没落库、解析会话停在 RUNNING、定位串没回填、查询谓词不生效），这里都
//! 会红——而单测各自绿着。
//!
//! | 计划/规范原文 | 用例 |
//! | --- | --- |
//! | §10「断言与 `INDEX.csv` 的 `expected_summary` 一致」 | `the_fixture_files_still_satisfy_the_index_expected_summary` |
//! | §10「三类记录统一入库」 | `one_import_lands_registration_parse_metadata_and_records` |
//! | DoD-2「查询结果可回溯到 file + byte range」 | `a_row_returned_by_a_query_walks_back_to_the_exact_bytes` |
//! | §10「GD-001 JFR 用 chunk 元数据 + 外部工具，缺失时显式降级」+ WP-P3-003「主路径改自研」 | `the_jfr_fixture_lands_chunk_metadata_and_degrades_explicitly` |
//! | DoD-3「解析写入不得改动 raw」 | `importing_leaves_the_registered_raw_bytes_untouched` |
//! | §10 合成数据集（GD-P21，可写 `==`） | `the_synthetic_fixture_lands_exactly_the_expected_shape` |
//! | WP-P3-004「八类规范化 + 不支持不得静默丢弃」的写路径 | `normalized_jfr_events_and_samples_reach_the_database` |
//! | JPA-09-005 §4.3「SQLite 不承担高频原始事件唯一存储」（关闭 D-10） | `imported_events_get_a_columnar_copy_that_reconciles_row_by_row` |
//!
//! ## 为什么这里只读 `INDEX.csv` 而不复制一份数字
//!
//! 把 `expected_summary` 抄进测试就会有两份真相：样本更新一次，测试仍绿但清单已错。
//! 本文件解析 `INDEX.csv`，用与 `tests/fixtures/scripts/verify.sh` 相同的口径重算
//! 文件侧度量再逐条求值——样本、清单、断言三者必须同时成立。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_data_access::{
    stored_event, Carrier, ColumnarExporter, DatasetRepository, ImportPipeline, ParsingStatus,
    MAPPING_VERSION, SOURCE_TABLE, UNSUPPORTED_CODE,
};
use jpa_domain::event::EventCategory;
use jpa_kernel::{PageRequest, SourceKind, Timestamp, WorkspaceId, MAX_PAGE_SIZE};
use jpa_storage::{
    BatchState, ColumnFilter, DatasetType, EntityQuery, EntityRow, OpenOptions, Storage,
    WorkspaceLayout,
};

/// 与 GD-002 同一次采集产生的 Thread Dump。
const GC_LOG: &str = "gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log";
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";
const JFR: &str = "jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr";
/// 合成样本（计划 §10 新增，落 `tests/fixtures/events/`）。
const SYNTHETIC: &str = "events/GD-P21-synthetic-gclog-columnar/raw/gc.log";
/// GD-P21 的行数：脚本打印的实测值，也与 `meta.yaml`/`INDEX.csv` 的 record_count 同源。
const SYNTHETIC_LINES: u64 = 6_081;
/// GD-P21 落进 `event_record` 的行数（实测基线）。
///
/// 注意这与文件行数不是一回事：`INDEX.csv` 的 `record_count` 是**文件侧**口径（一行
/// 一条记录），而一行带装饰器的 GC 日志可以展开成多条事件行（`GC_PHASE`、
/// `HEAP_USAGE_SNAPSHOT`、`GENERATION_USAGE`、`SAFEPOINT`…），17 296 / 6 081 ≈ 2.84
/// 行/行。本常量只做哨兵：重新生成夹具、或解析器开始多产/少产记录类型时，这里
/// 会红，提醒同时重定基线。
const SYNTHETIC_LANDED_ROWS: usize = 17_296;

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

/// 打开一个全新的工作区（每个用例一份，互不污染）。
struct Chain {
    dir: tempfile::TempDir,
    storage: Storage,
    workspace_id: WorkspaceId,
    pipeline: ImportPipeline,
}

impl Chain {
    fn open() -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        let workspace_id = WorkspaceId::new();
        let pipeline = ImportPipeline::new(storage.clone());
        Self {
            dir,
            storage,
            workspace_id,
            pipeline,
        }
    }

    /// 工作区根目录——`raw` 登记返回的 `relative_path` 就是相对它的路径
    /// （JPA-07-005 §4.2：落位一律用相对路径入库，避免绝对路径进元数据）。
    fn workspace_path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    /// 跨页累加的等值查询（页上限会让断言退化成「只看了一页的真话」）。
    fn rows(&self, table: &str, filters: &[(&str, String)]) -> Vec<EntityRow> {
        let mut out = Vec::new();
        let mut page = 1_u32;
        loop {
            let mut query = EntityQuery::new(table);
            for (column, value) in filters {
                query = query.with_filter(ColumnFilter::text(*column, value.clone()));
            }
            query = query.with_page(PageRequest::new(page, MAX_PAGE_SIZE).expect("页参数"));
            let got = self
                .storage
                .metadata()
                .query(&query)
                .unwrap_or_else(|error| panic!("查 {table} 失败: {error}"));
            let count = got.items.len();
            out.extend(got.items);
            if count < MAX_PAGE_SIZE as usize {
                return out;
            }
            page += 1;
        }
    }
}

// --------------------------------------------------------------------------------------
// INDEX.csv 对账（计划 §10 的字面要求）
// --------------------------------------------------------------------------------------

/// `INDEX.csv` 的一行（只取本文件用得上的列）。
struct IndexRow {
    id: String,
    file: String,
    expected_summary: String,
}

/// 解析 `tests/fixtures/INDEX.csv`。
///
/// 手写而不是引 `csv` crate：一是本文件只需要三列，二是引依赖会让「测试文件」
/// 变成 application 的依赖来源，架构守护看的是 `cargo metadata`，不区分 dev 与
/// normal 之外的意图。字段内的逗号由双引号包裹，按状态机切开。
fn index_rows() -> Vec<IndexRow> {
    let path = repo_root().join("tests/fixtures/INDEX.csv");
    let text = std::fs::read_to_string(&path).expect("INDEX.csv 必须存在");
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = split_csv(lines.next().expect("表头"));
    let column = |name: &str| {
        header
            .iter()
            .position(|field| field == name)
            .unwrap_or_else(|| panic!("INDEX.csv 缺列 {name}"))
    };
    let (i_id, i_file, i_expected) = (column("id"), column("file"), column("expected_summary"));
    lines
        .map(split_csv)
        .filter(|fields| fields.len() == header.len())
        .map(|fields| IndexRow {
            id: fields[i_id].clone(),
            file: fields[i_file].clone(),
            expected_summary: fields[i_expected].clone(),
        })
        .collect()
}

fn split_csv(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    fields.push(current);
    fields
}

/// 按 `verify.sh` 的口径算文件侧度量（DS-GCLOG 与 DS-THREAD 两类）。
///
/// 口径必须与脚本一致，否则「测试通过而样本校验失败」这种分裂会出现。
fn file_metrics(path: &Path, kind: &str) -> BTreeMap<String, u64> {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()));
    let text = String::from_utf8_lossy(&bytes).to_string();
    let mut metrics = BTreeMap::new();
    let lines: Vec<&str> = text.lines().collect();
    let count = |predicate: fn(&str) -> bool| -> u64 {
        u64::try_from(lines.iter().filter(|line| predicate(line)).count()).expect("非负")
    };
    metrics.insert("record_count".to_string(), count(|_| true));
    metrics.insert("log_line_count".to_string(), count(|_| true));
    match kind {
        "gclog" => {
            metrics.insert(
                "gc_pause_count".to_string(),
                count(|line| {
                    ["Pause Young", "Pause Full", "Pause Remark", "Pause Cleanup"]
                        .iter()
                        .any(|needle| line.contains(needle))
                }),
            );
            metrics.insert(
                "safepoint_line_count".to_string(),
                count(|line| line.contains("safepoint")),
            );
            metrics.insert(
                "undecorated_line_count".to_string(),
                count(|line| line.starts_with('#')),
            );
            // 与脚本的 `grep -E '^\[[0-9]{4}-..|\[[0-9]+\.[0-9]+s\]'` 同口径：
            // 统一日志的墙钟装饰器一定以 `[20` 开头且后面还有至少一段方括号。
            metrics.insert(
                "has_unified_decor".to_string(),
                count(|line| line.starts_with("[20") && line.contains("][")),
            );
            // 与脚本同口径：只看 `gc,phases` 行且行末是一个裸数字。`gc,init` 的
            // `CardTable entry size: 512` 也以数字结尾，但那是字节尺寸不是耗时。
            metrics.insert(
                "unit_unknown_line_count".to_string(),
                count(|line| {
                    line.contains("[gc,phases")
                        && line
                            .rsplit(' ')
                            .next()
                            .is_some_and(|tail| tail.parse::<f64>().is_ok())
                }),
            );
        }
        "threaddump" => {
            metrics.insert(
                "thread_count".to_string(),
                count(|line| line.starts_with('"')),
            );
            metrics.insert(
                "record_count".to_string(),
                count(|line| line.starts_with('"')),
            );
            metrics.insert(
                "state_line_count".to_string(),
                count(|line| line.contains("java.lang.Thread.State:")),
            );
            metrics.insert(
                "blocked_count".to_string(),
                count(|line| line.contains("State: BLOCKED")),
            );
            metrics.insert(
                "timed_waiting_count".to_string(),
                count(|line| line.contains("State: TIMED_WAITING")),
            );
            metrics.insert(
                "workload_thread_count".to_string(),
                count(|line| line.starts_with("\"workload-")),
            );
        }
        _ => {}
    }
    metrics
}

/// 求值 `expected_summary`：`{度量} {op} {值}` 以 `;` 分隔，不含运算符的段是说明文字。
///
/// 说明段（GD-P20/GD-P21 开头的 `synthetic（…）`）必须**跳过而不是失败**——它是
/// 给人看的口径声明，不是断言；但一条真断言写错运算符时要能被发现，所以运算符
/// 存在而度量名不存在时直接 panic。
fn assert_expected_summary(id: &str, summary: &str, metrics: &BTreeMap<String, u64>) {
    let mut checked = 0_usize;
    for clause in summary
        .split(';')
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        let Some(op) = ["==", "!=", ">=", "<=", ">", "<"]
            .iter()
            .find(|op| clause.contains(*op))
        else {
            continue;
        };
        let (name, target) = clause.split_once(op).expect("运算符两侧齐备");
        let name = name.trim();
        let target: u64 = target
            .trim()
            .parse()
            .unwrap_or_else(|error| panic!("{id} 的断言 {clause:?} 目标值不是整数: {error}"));
        let actual = *metrics
            .get(name)
            .unwrap_or_else(|| panic!("{id} 的断言用了未实现的度量 {name:?}，口径要补齐"));
        let passed = match *op {
            "==" => actual == target,
            "!=" => actual != target,
            ">=" => actual >= target,
            "<=" => actual <= target,
            ">" => actual > target,
            "<" => actual < target,
            _ => unreachable!("运算符来自上面的白名单"),
        };
        assert!(
            passed,
            "{id} 的 expected_summary 不成立: {name} {op} {target}（实测 {actual}）"
        );
        checked += 1;
    }
    assert!(
        checked > 0,
        "{id} 的 expected_summary 里一条可执行断言都没有，对账等于没做"
    );
}

#[test]
fn the_fixture_files_still_satisfy_the_index_expected_summary() {
    let rows = index_rows();
    let mut reconciled = 0_usize;
    for row in &rows {
        let kind = match row.id.as_str() {
            "GD-002" | "GD-P21" => "gclog",
            "GD-003" => "threaddump",
            // GD-001 的度量需要 `jfr summary`（外部工具），GD-P10~P19 是 PLANNED
            // 占位行（file 列指向尚不存在的目录），都不该在这里被强行求值。
            _ => continue,
        };
        let path = repo_root().join("tests/fixtures").join(&row.file);
        assert!(path.exists(), "{} 的文件列指向了不存在的路径", row.id);
        let metrics = file_metrics(&path, kind);
        // INDEX.csv 里的 `expected_summary` 现在全是文件层可算的度量，因此**不再
        // 跳过任何一条**：`assert_expected_summary` 用了未实现的度量名会直接 panic，
        // 这比“挑几条能算的核”强——添加新度量时不会遗下没人执行的断言。
        // （解析侧事实不写在 `expected_summary` 里，而是另走下面的 issue 码断言。）
        assert_expected_summary(&row.id, &row.expected_summary, &metrics);
        reconciled += 1;
    }
    assert_eq!(
        reconciled, 3,
        "本轮应对账 GD-002/GD-003/GD-P21 三份纯文本样本"
    );
    // GD-001 的度量靠外部 `jfr summary`，由 `tests/fixtures/scripts/verify.sh` 对账；
    // 本文件里它走 `the_jfr_fixture_lands_chunk_metadata_and_degrades_explicitly`。
}

// --------------------------------------------------------------------------------------
// DoD-1：三类记录统一入库
// --------------------------------------------------------------------------------------

#[test]
fn one_import_lands_registration_parse_metadata_and_records() {
    let chain = Chain::open();
    let before = std::fs::metadata(fixture(GC_LOG)).expect("夹具").len();
    let outcome = chain
        .pipeline
        .import_file(
            &fixture(GC_LOG),
            chain.workspace_id,
            DatasetType::Gc,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("导入 GD-002");

    // —— 登记：资产 + 来源 ——
    let raw = chain.storage.raw().expect("原始层");
    assert!(
        raw.verify(&outcome.asset_id).expect("校验").is_analyzable(),
        "登记完的原始副本必须立即可校验"
    );
    let import = chain
        .pipeline
        .sessions()
        .import_session(chain.workspace_id, outcome.source_id)
        .expect("查来源")
        .expect("来源必须落库");
    assert_eq!(
        import.fingerprint.as_deref(),
        Some(outcome.fingerprint.as_str())
    );

    // —— 解析：会话落终态且计数与落库一致 ——
    let parse = chain
        .pipeline
        .sessions()
        .parsing_session(&outcome.parse_session_id)
        .expect("查解析会话")
        .expect("解析会话必须落库");
    assert_eq!(
        parse.status,
        ParsingStatus::Completed,
        "干净样本应判 Completed"
    );
    assert!(parse.records_total > 0);
    assert!(parse.completed_at.is_some());

    // —— 存储：事件行 + 定位行 ——
    let events = chain.rows("event_record", &[("asset_id", outcome.asset_id.clone())]);
    let locations = chain.rows(
        "raw_record_index",
        &[("asset_id", outcome.asset_id.clone())],
    );
    assert_eq!(events.len() as u64, outcome.summary.rows_written);
    assert_eq!(locations.len() as u64, outcome.summary.distinct_locations);
    assert_eq!(
        outcome.size_bytes, before,
        "登记的字节数必须等于输入文件大小"
    );

    // —— 数据集：状态与来源挂载 ——
    let dataset = chain
        .pipeline
        .datasets()
        .require(outcome.dataset_id, "e2e.get")
        .expect("数据集应在库");
    assert!(
        dataset.source_references.contains(&outcome.source_id),
        "§13.1：数据集要知道自己由哪个来源构成"
    );
}

// --------------------------------------------------------------------------------------
// DoD-2：一次普通查询拿到的行，能退回原始字节
// --------------------------------------------------------------------------------------

#[test]
fn a_row_returned_by_a_query_walks_back_to_the_exact_bytes() {
    let chain = Chain::open();
    let path = fixture(GC_LOG);
    let carrier = std::fs::read(&path).expect("读原始文件");
    let outcome = chain
        .pipeline
        .import_file(
            &path,
            chain.workspace_id,
            DatasetType::Gc,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("导入 GD-002");

    // 定位表按 `id` 建索引，避免逐行回库（那是 483 次查询，会把本测例跑成基准）。
    let indexed: BTreeMap<String, (i64, i64, Option<i64>)> = chain
        .rows(
            "raw_record_index",
            &[("asset_id", outcome.asset_id.clone())],
        )
        .iter()
        .filter_map(|row| {
            let id = row.text("id")?.to_string();
            Some((
                id,
                (
                    row.integer("record_offset")?,
                    row.integer("record_length")?,
                    row.integer("line_number"),
                ),
            ))
        })
        .collect();

    // 查询侧：按 event_type 过滤——这正是 P3 分析要用的入口。
    let queried = chain.rows("event_record", &[("event_type", "GC_EVENT".to_string())]);
    assert!(
        !queried.is_empty(),
        "一条 GC 事件都查不到，说明查询谓词或落库口径有问题"
    );

    let mut walked = 0_usize;
    for row in &queried {
        let raw_id = row.text("raw_record_id").unwrap_or_default();
        assert!(!raw_id.is_empty(), "GC 事件行必须带回定位串");
        let (asset, offset, kind) = parse_locator_id(raw_id).expect("定位串形态 {raw_id}");
        assert_eq!(asset, outcome.asset_id, "定位串指向的必须是本次导入的资产");
        assert_eq!(kind, "GC_EVENT", "定位类型要与事件类型一致");
        let (located_offset, length, line_number) = *indexed
            .get(raw_id)
            .unwrap_or_else(|| panic!("{raw_id} 在 raw_record_index 里查不到，回溯断链"));
        assert_eq!(located_offset, offset as i64);
        assert!(length > 0, "定位长度为 0 等于没有定位");

        let slice = &carrier[offset..offset + length as usize];
        let text = String::from_utf8_lossy(slice).to_string();
        // 内容级证据：GC Log 的每一条周期记录都以 `GC(<id>)` 开头，周期号存在
        // `attributes_json.gc_id` 里。两者对得上，才能说“这条结论确实来自这段字节”。
        let gc_id = serde_json::from_str::<serde_json::Value>(
            row.text("attributes_json").unwrap_or_default(),
        )
        .ok()
        .and_then(|value| {
            value
                .get("gc_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
        if let Some(id) = gc_id.filter(|value| value != "UNKNOWN") {
            assert!(
                text.contains(&format!("GC({id})")),
                "定位 {raw_id} 切出的字节里没有 GC({id})，偏移指错了地方"
            );
            walked += 1;
        }
        // 行号要能被独立复算（不靠解析器的序号）
        if let Some(line) = line_number {
            let recomputed = 1 + carrier[..offset]
                .iter()
                .filter(|byte| **byte == b'\n')
                .count();
            assert_eq!(line as usize, recomputed, "行号与偏移不自洽: {raw_id}");
        }
    }
    assert!(
        walked >= queried.len() / 2,
        "只核了 {walked}/{} 条查询结果的字节内容，证据太薄",
        queried.len()
    );
}

fn parse_locator_id(id: &str) -> Option<(String, usize, String)> {
    let (asset, rest) = id.split_once(':')?;
    let (offset, kind) = rest.split_once(':')?;
    Some((asset.to_string(), offset.parse().ok()?, kind.to_string()))
}

// --------------------------------------------------------------------------------------
// §10 合成数据集：因为行数是已知的，这里敢写 `==`
// --------------------------------------------------------------------------------------

#[test]
fn the_synthetic_fixture_lands_exactly_the_expected_shape() {
    let chain = Chain::open();
    let outcome = chain
        .pipeline
        .import_file(
            &fixture(SYNTHETIC),
            chain.workspace_id,
            DatasetType::Gc,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("导入 GD-P21");

    // 文件侧：行数就是 INDEX.csv 声明的那个数（脚本与夹具不能各自漂）
    assert_eq!(
        outcome.size_bytes,
        std::fs::metadata(fixture(SYNTHETIC)).expect("夹具").len()
    );
    assert_eq!(
        SYNTHETIC_LINES,
        std::fs::read_to_string(fixture(SYNTHETIC))
            .expect("读夹具")
            .lines()
            .count() as u64,
        "测试里的行数常量已与夹具失配，要同步脚本、meta.yaml、INDEX.csv"
    );

    // 库侧：三类计数自洽
    let summary = &outcome.summary;
    assert_eq!(summary.records, summary.rows_written, "每条记录都该落一行");
    assert_eq!(summary.by_type.values().sum::<u64>(), summary.records);
    assert_eq!(summary.unlocated, 0, "文本载体的每条记录都有 byte range");
    assert!(
        summary.distinct_locations <= summary.located,
        "定位可以多对一折叠：{} > {}",
        summary.distinct_locations,
        summary.located
    );

    // 刻意掺入的边界必须可见，而不是被通知成「干净」。合成本样本的价值就在于
    // 这些数字可以事先知道（脚本里写死的），因此全部写 `==`。
    assert_eq!(
        summary.count_of("UNPARSED_LINE"),
        3,
        "3 行无装饰器必须原文保留"
    );
    assert_eq!(
        summary.count_of("GC_EVENT"),
        402,
        "400 个 Young 周期 + 2 个 Full 周期"
    );
    assert_eq!(
        summary.count_of("SAFEPOINT"),
        459,
        "399 随周期 + 60 独立触发"
    );
    assert_eq!(
        summary.without_time, 3,
        "无装饰器行没有可用时间，必须计入 without_time 而不是被归零"
    );
    assert!(
        summary.partial >= 1,
        "那个刻意未闭合的周期必须让降级可见（实测 partial={})",
        summary.partial
    );
    // 问题行必须真的落进 `data_quality`（§15.2「独立留存」）
    let codes = issue_codes(&chain);
    assert_eq!(codes.get("UNPARSED_LINE").copied(), Some(3));
    assert_eq!(codes.get("CYCLE_UNCLOSED").copied(), Some(1));
    assert_eq!(codes.get("DURATION_NOT_REPORTED").copied(), Some(1));
    // 本样本里唯一「没有 GC ID」的行是第 2 行的 `[gc] Using G1`——那本来就是 JVM 的
    // 配置声明，不是缺字段的阶段行（WP-P3-007 的 Collector 归一化要拿它当原文依据），
    // 所以下游把它归 `GC_DIAGNOSTIC_METADATA` 后不再报 MISSING_REQUIRED_FIELD。
    assert_eq!(
        codes.get("MISSING_REQUIRED_FIELD").copied(),
        None,
        "声明行不该再被当成「缺必填字段」"
    );
    assert_eq!(
        summary.count_of("GC_DIAGNOSTIC_METADATA"),
        7,
        "6 行 gc,init + 1 行 `[gc] Using G1` 声明"
    );
    assert_eq!(codes.get("UNIT_UNKNOWN").copied(), Some(2));
    // 400 = 每条 `gc,age` 行的 `(max threshold 15)` 语法位。这是 JDK 21 的真实输出，
    // 而解析器按 §9.3「没见过的语法位不硬塞进已知语义」报 WARNING（风险 R-26 已登记：
    // 该报法在开 `gc+age` 的日志上是每行一条噪声）。这里钉住当前实测条数做哨兵：
    // 将来给 `gc,age` 补上语义映射，本断言会红，提醒同时重定基线。
    assert_eq!(codes.get("UNKNOWN_SEMANTIC_FIELD").copied(), Some(400));
    assert_eq!(
        summary.issues,
        codes.values().sum::<u64>(),
        "`SinkSummary::issues` 与 `data_quality` 行数必须同数"
    );
    assert_eq!(
        outcome.state,
        jpa_storage::DatasetState::Partial,
        "有已知缺口时不得把数据集判成完整可用"
    );
    assert!(
        outcome.state.is_queryable(),
        "PARTIAL 仍然可查（只是不得冒充完整），实际 {:?}",
        outcome.state
    );

    // 时间跨度必须与文件里的单调轴同向（合成本样本刻意不含轮转/漂移）
    let (start, end) = summary.time_span.expect("合成样本应归一出时间跨度");
    assert!(start < end, "时间跨度倒挂: {start} >= {end}");
}

/// 本次导入落进 `data_quality` 的问题码分布（从 `detail_json.code` 读回）。
///
/// 表里的 `issue` 列存的是 §21.3 质量问题类，而多数解析器码故意落 `UNKNOWN`
/// （不猜映射），所以能区分问题的只有 `detail_json` 里原样保留的 `code`。
fn issue_codes(chain: &Chain) -> BTreeMap<String, u64> {
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    for row in chain.rows("data_quality", &[]) {
        let detail = row.text("detail_json").unwrap_or("{}").to_string();
        let code = serde_json::from_str::<serde_json::Value>(&detail)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .and_then(|code| code.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "?".to_string());
        *out.entry(code).or_insert(0) += 1;
    }
    out
}

// --------------------------------------------------------------------------------------
// §10 JFR 边界：chunk 元数据原生 + 事件主路径自研解码（WP-P3-003）
// --------------------------------------------------------------------------------------

#[test]
fn the_jfr_fixture_lands_chunk_metadata_and_degrades_explicitly() {
    let chain = Chain::open();
    let outcome = chain
        .pipeline
        .import_file(
            &fixture(JFR),
            chain.workspace_id,
            DatasetType::Event,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("导入 GD-001");

    // chunk 级元数据是纯 Rust 路径，无论外部工具在不在都必须落库
    let chunks = outcome.summary.count_of("JFR_CHUNK");
    assert!(
        chunks >= 1,
        "INDEX.csv 声明 chunk_count>=1，实测落库 {chunks}"
    );
    assert!(
        outcome.summary.count_of("JFR_EVENT_TYPE") >= 1,
        "事件类型计数是 P3 选事件的依据，不得因为解不了事件体就连类型一起丢"
    );

    let events = outcome.summary.count_of("JFR_EVENT");
    if events == 0 {
        // 降级路径：自研解不出且没有 `jfr print --json` 时必须可见（问题行或
        // Unsupported 行），而且解析会话只能判 PARTIAL——记成 Completed 就是假装成功。
        assert!(
            outcome.summary.issues > 0
                || outcome.summary.count_of("JFR_UNSUPPORTED_EVENT_TYPE") > 0,
            "两条通道都拿不到事件时必须留下痕迹，不能静默交出一份空事件集"
        );
        let parse = chain
            .pipeline
            .sessions()
            .parsing_session(&outcome.parse_session_id)
            .expect("查会话")
            .expect("会话已落库");
        assert_ne!(
            parse.status,
            ParsingStatus::Completed,
            "无事件解码时不得判 Completed"
        );
    } else {
        // WP-P3-003 把主路径从 `external-tool` 切到了自研解码，因此事件行的回溯
        // 能力取决于它是哪条通道产出的（计划 §8：provenance 必须区分三态）：
        //   · native-parser → `event_record` 带 `with_bytes(position, declared_size)`，
        //     因此 `raw_record_id` 必须非空且偏移等于载荷里的 `event_position_bytes`；
        //   · external-tool → 只有记录序号，`raw_record_id` 必须为空——填任何东西都是
        //     伪造回溯。
        // 两类行按 provenance 分派断言，而不是拿「本机有没有 jfr」去猜，这样有外部
        // 工具、无外部工具、自研兜底三种环境跑的是同一份判据。
        let rows = chain.rows("event_record", &[("event_type", "JFR_EVENT".to_string())]);
        assert_eq!(rows.len() as u64, events);
        let anchored = chain.rows("event_record", &[("event_type", "JFR_CHUNK".to_string())]);
        assert!(
            anchored
                .iter()
                .all(|row| !row.text("raw_record_id").unwrap_or_default().is_empty()),
            "chunk 行必须带 byte range，否则 JFR 文件没有任何字节级锚点"
        );
        let mut native_rows = 0_usize;
        let mut external_rows = 0_usize;
        for row in &rows {
            assert_eq!(
                row.text("asset_id").unwrap_or_default(),
                outcome.asset_id,
                "事件行必须指回本次导入的资产"
            );
            let attributes: serde_json::Value =
                serde_json::from_str(row.text("attributes_json").unwrap_or_default())
                    .expect("事件行的 attributes_json 必须是 JSON 对象");
            let provenance = attributes
                .get("provenance")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let raw = row.text("raw_record_id").unwrap_or_default().to_string();
            if provenance.contains("external-tool") {
                external_rows += 1;
                assert!(
                    raw.is_empty(),
                    "外部工具解出的事件没有 chunk 内偏移，填入任何值都是伪造回溯"
                );
                continue;
            }
            native_rows += 1;
            assert!(
                provenance.contains("native-parser"),
                "事件行的 provenance 只能是两种数据来源之一，实测 {provenance:?}"
            );
            // 三段式 `{asset}:{offset}:{record_type}` 必须与解析器给的字节位同源
            let mut parts = raw.splitn(3, ':');
            let (asset, offset, record_type) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            assert_eq!(asset, outcome.asset_id, "回溯串第一段必须是资产 id");
            assert_eq!(record_type, "JFR_EVENT", "回溯串第三段是记录类型");
            let offset_text = attributes
                .get("event_position_bytes")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            assert_eq!(
                offset, offset_text,
                "落库偏移必须等于解析器记录的 chunk 内偏移，否则回溯指向错误字节"
            );
        }
        assert!(
            native_rows > 0,
            "主路径必须是自研解码：{external_rows} 行全来自外部工具说明兜底没被门控住"
        );
        // 事件 → chunk 的父子链：自研事件带 `chunk_index`，定位表必须把它换算成
        // chunk 记录 id（此前 IR 有字段但落库没接，链子在库里是断的）。
        let locations = chain.rows(
            "raw_record_index",
            &[("asset_id", outcome.asset_id.clone())],
        );
        let linked = locations
            .iter()
            .filter(|row| {
                row.text("record_type").unwrap_or_default() == "JFR_EVENT"
                    && !row.text("chunk_id").unwrap_or_default().is_empty()
            })
            .count();
        assert_eq!(
            linked, native_rows,
            "自研事件行都要在定位表里带上 chunk 归属，外部工具行则必须为空"
        );
        assert_eq!(
            outcome.summary.located + outcome.summary.unlocated,
            outcome.summary.records,
            "定位不完整的条数必须全量记账"
        );
        assert!(
            outcome.summary.located >= native_rows as u64 + chunks,
            "自研事件可字节回溯，located 至少覆盖事件行与 chunk 行（实测 {}）",
            outcome.summary.located
        );
        // `unlocated` 只应来自真正没有偏移的行（回落外部工具的事件、以及类型表/汇总
        // 这类本身不对应字节的记录），不能拿它当「事件全部不可回溯」的旧口径。
        assert!(
            outcome.summary.unlocated >= external_rows as u64,
            "回落外部工具的事件必定计入 unlocated，少计说明定位计数与落库行不一致"
        );
        assert!(
            outcome.summary.unlocated < outcome.summary.records,
            "主路径切自研后事件已带 byte range，unlocated 仍等于总行数说明偏移没落库"
        );
        // §15.2 的档位规则必须能同时解释两种环境：逐行 provenance INFO 是
        // 外部工具路径才产生的东西，自研主路径下 `notes` 归零才是对的；
        // 解析器层的诚实性声明则必须落在会话的 `confidence_limit` 上。
        assert!(
            outcome.summary.notes == 0 || external_rows > 0,
            "notes={} 而回落外部工具的事件行={external_rows}，自研主路径不应再产生逐行 INFO",
            outcome.summary.notes
        );
        let parse = chain
            .pipeline
            .sessions()
            .parsing_session(&outcome.parse_session_id)
            .expect("查会话")
            .expect("会话已落库");
        assert!(
            parse
                .confidence_limit
                .as_deref()
                .unwrap_or_default()
                .contains("内联"),
            "会话必须带自研解码的诚实性限制（§7.7 内联帧缺口不因改通道而关闭），实测 {:?}",
            parse.confidence_limit
        );
    }
    assert!(
        outcome.summary.rows_written > 0,
        "JFR 导入一行都没落，说明连 chunk 头都没读出来"
    );
}

// --------------------------------------------------------------------------------------
// WP-P3-004：规范化三桶必须真的到库里（单元测试只证明映射对，不证明写路径接上了）
// --------------------------------------------------------------------------------------

/// 计划 §8 的 004 项要求「八类事件规范化 + 每类不支持都显式产出 `Unsupported`，
/// 不得静默丢弃」。`entity_store::jfr` 的九条单测只覆盖映射本身；本用例覆盖的是
/// **接线**：`StorageSink` 是否真的把三个桶分别写进了 `event_record` /
/// `profile_sample_index` / `data_quality`，以及写进去的东西能否按同一口径读回。
///
/// 判据全部是「表行数 == 汇总计数」这类可证伪的等式，而不是 `> 0`——历史上
/// 「映射写好了但 Sink 没调用」正是靠 `> 0` 蒙混过关的。
#[test]
fn normalized_jfr_events_and_samples_reach_the_database() {
    let chain = Chain::open();
    let outcome = chain
        .pipeline
        .import_file(
            &fixture(JFR),
            chain.workspace_id,
            DatasetType::Event,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("导入 GD-001");

    let event_rows = outcome.summary.count_of("JFR_EVENT");
    if event_rows == 0 {
        // 两条通道都解不出事件时没有规范化可言，本用例的判据退化为「必须有痕迹」，
        // 那部分由 `the_jfr_fixture_lands_chunk_metadata_and_degrades_explicitly` 负责。
        assert_eq!(outcome.summary.normalized_events, 0);
        assert_eq!(outcome.summary.normalized_samples, 0);
        return;
    }

    // 桶一：事件随 IR 行进 `metadata_json.normalized_event`，不另占 `event_record` 行
    let stamped = chain.rows(
        "event_record",
        &[("transformation_version", MAPPING_VERSION.to_string())],
    );
    assert_eq!(
        stamped.len() as u64,
        outcome.summary.normalized_events,
        "带映射版本的行数必须等于规范化计数，不等说明写库与计数分了两份真相"
    );
    assert!(
        outcome.summary.normalized_events < event_rows,
        "事件桶等于全部 JFR_EVENT 行说明分类表没起作用"
    );
    // 读回必须走映射层的同一个函数：查询侧另写一套 `JFR_EVENT → EventCategory`
    // 判断的话，时间线的分类会与写库时漂移。
    let sample_row = stamped
        .iter()
        .find_map(stored_event)
        .expect("映射版本行必须能读回规范化事件");
    assert_ne!(
        sample_row.event_type,
        EventCategory::CustomEvent,
        "读回的事件类别应是八类之一，拿到兜底值说明序列化丢了字段"
    );
    assert_eq!(
        sample_row.source.kind,
        SourceKind::Jfr,
        "规范化事件的来源种类必须写死为 JFR，不能靠读侧猜"
    );

    // 桶二：样本落 `profile_sample_index`，且提升列真的填上了
    let stored_samples = chain.rows("profile_sample_index", &[]);
    assert_eq!(
        stored_samples.len() as u64,
        outcome.summary.normalized_samples,
        "样本表行数必须等于样本桶计数"
    );
    assert!(
        stored_samples.iter().all(|row| {
            matches!(
                row.text("sample_type").unwrap_or_default(),
                "CPU_SAMPLE" | "ALLOCATION_SAMPLE"
            )
        }),
        "落库样本的类型只能是两类采样，出现其它值说明分类或提升列写错"
    );
    assert!(
        stored_samples
            .iter()
            .all(|row| row.text("weight_unit").unwrap_or_default() != "UNKNOWN"),
        "权重单位丢失（JPA-02-003 §18.3-1 要求单位必填）"
    );
    assert!(
        stored_samples
            .iter()
            .all(|row| row.integer("sample_time").is_some()),
        "样本时刻没有落成可查询的整数列，时间线将无法排序"
    );
    let threaded = stored_samples
        .iter()
        .filter(|row| !row.text("thread_id").unwrap_or_default().is_empty())
        .count();
    assert!(
        threaded > 0,
        "样本表一列线程归属都没有：要么映射没带线程引用，要么 `promoted()` 漏了该列"
    );

    // 桶三：未命中全部转写 `data_quality`，逐类可查
    let quality = chain.rows(
        "data_quality",
        &[("algorithm_version", MAPPING_VERSION.to_string())],
    );
    assert_eq!(
        quality.len() as u64,
        outcome.summary.unsupported_rows,
        "`data_quality` 行数必须等于未命中计数"
    );
    let unsupported_types = outcome.summary.count_of("JFR_UNSUPPORTED_EVENT_TYPE");
    assert_eq!(
        outcome.summary.unsupported_rows,
        event_rows - outcome.summary.normalized_events - outcome.summary.normalized_samples
            + unsupported_types,
        "三桶必须闭合到 JFR 记录总数：事件 + 样本 + 未命中 = JFR_EVENT，"
    );
    let mut counted = 0_u64;
    for row in &quality {
        let detail: serde_json::Value =
            serde_json::from_str(row.text("detail_json").unwrap_or_default())
                .expect("未命中行的 detail_json 必须是 JSON 对象");
        assert_eq!(
            detail.get("code").and_then(serde_json::Value::as_str),
            Some(UNSUPPORTED_CODE),
            "映射层的未命中必须用自己的 code，与解析器的 UNKNOWN_RECORD_TYPE 分开"
        );
        assert_eq!(
            row.text("issue").unwrap_or_default(),
            "UNSUPPORTED_EVENT",
            "质量维度标签要与 §21.3 原文一致"
        );
        assert_eq!(row.text("dimension").unwrap_or_default(), "COVERAGE");
        let category = detail
            .get("category")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        counted += detail
            .get("count")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        // 每条未命中都要能在分类计数里找到（否则报告里看不到是哪类没覆盖）
        assert!(
            outcome
                .summary
                .unsupported_by_category
                .contains_key(&category),
            "分类 {category} 没进 unsupported_by_category"
        );
    }
    assert_eq!(
        counted,
        outcome
            .summary
            .unsupported_by_category
            .values()
            .sum::<u64>(),
        "逐行 detail_json.count 之和必须等于汇总的分类计数"
    );
}

// --------------------------------------------------------------------------------------
// DoD-3：导入不得动原始副本
// --------------------------------------------------------------------------------------

#[test]
fn importing_leaves_the_registered_raw_bytes_untouched() {
    let chain = Chain::open();
    let path = fixture(THREAD_DUMP);
    let source_before = std::fs::read(&path).expect("读输入");
    let raw = chain.storage.raw().expect("原始层");
    let at = Timestamp::from_unix_millis(1_700_000_000_000);
    let registration = raw
        .register(&path.to_string_lossy(), chain.workspace_id, at.clone())
        .expect("登记资产");
    let copy_before =
        std::fs::read(chain.workspace_path(&registration.relative_path)).expect("读副本");

    let outcome = chain
        .pipeline
        .import_file(&path, chain.workspace_id, DatasetType::Thread, at)
        .expect("导入 GD-003");

    assert_eq!(
        std::fs::read(chain.workspace_path(&registration.relative_path)).expect("再读副本"),
        copy_before,
        "解析写入不得改动 raw 副本（DoD-3）"
    );
    assert_eq!(
        std::fs::read(&path).expect("再读输入"),
        source_before,
        "输入文件必须只读"
    );
    assert!(
        raw.verify(&outcome.asset_id).expect("校验").is_analyzable(),
        "导入后的资产指纹仍必须与登记时一致"
    );
    assert_eq!(
        outcome.fingerprint, registration.fingerprint,
        "同内容应得到同指纹"
    );

    // Thread Dump 的结构事实：线程快照必须落库且能从库里读回栈
    let snapshots = chain.rows(
        "event_record",
        &[
            ("asset_id", outcome.asset_id.clone()),
            ("event_type", "THREAD_SNAPSHOT".to_string()),
        ],
    );
    assert!(
        snapshots.len() >= 10,
        "INDEX.csv 声明 thread_count>=10，实际落库 {} 个快照",
        snapshots.len()
    );
    let with_frames = snapshots
        .iter()
        .filter(|row| {
            row.extension("payload_json")
                .and_then(|value| value.as_str().map(str::to_string))
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some_and(|payload| {
                    payload
                        .get("frames")
                        .and_then(|f| f.as_array())
                        .is_some_and(|f| !f.is_empty())
                })
        })
        .count();
    assert!(with_frames > 0, "栈帧在落库时丢了，线程分析将无数据可用");
}

/// `Carrier` 在本层只是分类用的，这里顺手证一下它的判定与导入结果一致，
/// 免得载体判断变成一个没人用的枚举。
#[test]
fn the_carrier_classification_matches_what_the_pipeline_actually_did() {
    let chain = Chain::open();
    let text = chain
        .pipeline
        .import_file(
            &fixture(GC_LOG),
            chain.workspace_id,
            DatasetType::Gc,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("导入 GC Log");
    assert!(Carrier::of_format(text.format).is_text());
    assert!(text.image_available, "文本载体应当读到行镜像");
    assert_eq!(text.summary.lines_skipped, 0, "读到镜像就不该跳过行号");
}

// --------------------------------------------------------------------------------------
// D-10 关闭证据：真实导入的事件行必须能产出一份逐行相等的列式副本
// --------------------------------------------------------------------------------------

/// `JPA-09-005` §4.3 的关键约束是「SQLite 不承担高频原始事件的唯一存储」。这句话
/// 只有当**产品真实路径产生的数据**确实能被导出成列式副本时才成立，否则它只是格式
/// 层的一相情愿（这正是偏差 D-10 的实质：格式齐全、没有调用方）。
///
/// 与 `crates/data-access/tests/columnar_export.rs` 的分工是清楚的：那份文件用合成行
/// 把导出器的每条分支都钉住（合并、写失败回滚、断电点、归档闸门），但它构造的数据集
/// 永远是 `READY`、永远没有解析缺口。这里用 GD-P21 真实导入产物，因此多证两件事：
/// - 解析降级产生的 `PARTIAL` 数据集**不会因为一次导出被宣称完整可用**（§15.2）；
/// - 关系层里带 NULL 的真实行（无装饰器行没有时间戳）在对账里两侧同数。
#[test]
fn imported_events_get_a_columnar_copy_that_reconciles_row_by_row() {
    let chain = Chain::open();
    let at = Timestamp::from_unix_millis(1_700_000_000_000);
    let imported = chain
        .pipeline
        .import_file(
            &fixture(SYNTHETIC),
            chain.workspace_id,
            DatasetType::Gc,
            at.clone(),
        )
        .expect("导入 GD-P21");

    // 关系层侧的行数是唯一权威：它就是导出器要搬的东西。先拿库内实况，而不是拿
    // 导入汇总的数字——两者若已分叉，说明「落了几行」这件事有两套定义。
    let landed = chain.rows(
        "event_record",
        &[("source_id", imported.source_id.to_string())],
    );
    assert_eq!(
        landed.len() as u64,
        imported.rows_written(),
        "`event_record` 实数 {} 行与导入汇总 {} 行不符",
        landed.len(),
        imported.rows_written()
    );
    // 这个夹具里刻意有 3 行无装饰器输出，它们没有时间列 → 落库是 NULL。对账两侧对
    // NULL 的读取语义本来就不同（关系层物化键、列式层不写回），所以这批行是对
    // 「NULL 归一」的真实检验：没归一就会在这里红。
    let without_time = landed
        .iter()
        .filter(|row| {
            row.get("event_time")
                .is_none_or(|value| matches!(value, jpa_storage::FieldValue::Null))
        })
        .count();
    assert_eq!(
        without_time, 3,
        "夹具声明 3 行无装饰器，NULL 行必须真的带 NULL 落库"
    );

    let datasets = DatasetRepository::new(chain.storage.clone());
    // 故意不用 65 536 行/块的大形状：2 000 行/part 能把真实数据切成多个 part，
    // 「分块」在本用例里就是可断言的事实而不是只写在规格里。
    const ROWS_PER_PART: usize = 2_000;
    let exporter =
        ColumnarExporter::new(chain.storage.clone()).with_part_shape(ROWS_PER_PART as u32, 64);
    let plan = exporter.plan(imported.dataset_id).expect("预演导出");
    assert_eq!(plan.rows, landed.len() as u64, "预演必须数到与库内相同的行");
    assert_eq!(
        plan.rows, SYNTHETIC_LANDED_ROWS as u64,
        "落库行数与实测基线不符（重新生成夹具或解析器新增记录类型都会碰到这里）"
    );
    assert_eq!(
        plan.parts as usize, 9,
        "{SYNTHETIC_LANDED_ROWS} 行按 2 000/part 应切 9 个 part（尾 part 1 296 行）"
    );
    assert_eq!(
        plan.sources,
        vec![imported.source_id],
        "导出范围必须来自数据集登记的来源，而不是全表扫"
    );

    let exported = exporter
        .export(imported.dataset_id, at.clone())
        .expect("导出列式副本");
    assert_eq!(exported.rows_exported, landed.len() as u64);
    assert_eq!(exported.parts.len(), plan.parts as usize);
    assert!(exported.size_bytes > 0, "列式副本不可能是 0 字节");
    // 尾 part 的行数必须如实：17 296 = 8×2 000 + 1 296，不能出现「最后一个 part
    // 被块行数下限（64）掩盖成整块」这类四舍五入。
    let last = exported.manifest.files.last().expect("清单至少一个 part");
    assert_eq!(
        last.record_count as usize,
        SYNTHETIC_LANDED_ROWS - 8 * ROWS_PER_PART,
        "尾 part 的行数就是尾巴那 1 296 行"
    );
    assert_eq!(
        exported.manifest.record_count, exported.rows_exported,
        "清单声明的总行数必须等于实际导出行数"
    );
    for part in &exported.parts {
        assert!(
            chain.workspace_path(part).exists(),
            "清单声明的 {part} 不在盘上（§11.5 第 3 步的闸门失效了）"
        );
    }
    assert!(
        exported.reconciliation.matches(),
        "列式副本与关系层逐行摘要不一致：{}",
        exported
            .reconciliation
            .describe()
            .unwrap_or_else(|| "（无理由，说明两侧本就相等）".to_string())
    );

    // 两阶段登记必须走完，不能停在「文件已发布」
    let batch = chain
        .storage
        .batch(exported.batch_id)
        .expect("查批次")
        .expect("批次行存在");
    assert_eq!(batch.state, BatchState::Committed);
    assert_eq!(batch.written_records, exported.rows_exported);

    // §13.3：导出落到新版本，旧版本行不被覆盖
    let record = datasets
        .require(imported.dataset_id, "test")
        .expect("回读数据集");
    assert_eq!(record.dataset_version, exported.version);
    assert_eq!(
        record.state, imported.state,
        "列式导出只是改变物理布局，无权重新判定数据完整性：导出前 {:?}，导出后 {:?}",
        imported.state, record.state
    );
    let v1 = chain
        .storage
        .datasets()
        .get_version(imported.dataset_id, 1)
        .expect("查 v1")
        .expect("v1 行必须保留");
    assert!(v1.manifest.is_none(), "导入产生的 v1 不得被导出改写");

    // 谓词下推在真实数据上必须与关系层同数——这是「列式可以替代 SQLite 承担高频
    // 扫描」的实质证据，而不只是文件写得出来。
    let engine = chain
        .storage
        .columnar(
            imported.dataset_id,
            exported.version,
            SOURCE_TABLE,
            at.clone(),
        )
        .expect("列式读句柄");
    let relational_gc = chain.rows(
        "event_record",
        &[
            ("source_id", imported.source_id.to_string()),
            ("event_type", "GC_EVENT".to_string()),
        ],
    );
    let columnar_gc = engine
        .scan(
            &exported.manifest,
            &[ColumnFilter::text("event_type", "GC_EVENT")],
            &[],
        )
        .expect("按下推扫描");
    assert_eq!(
        columnar_gc.len(),
        relational_gc.len(),
        "同一谓词两侧不同数：列式 {}，关系层 {}",
        columnar_gc.len(),
        relational_gc.len()
    );
    assert_eq!(
        relational_gc.len(),
        402,
        "GD-P21 声明 400 个 Young + 2 个 Full 周期，谓词读回数已变（夹具或落库漂移）"
    );

    // 副本不是唯一存储：删掉列式文件后关系层依然可查，反之原始数据也仍在 raw 里，
    // 因此「SQLite 不承担唯一存储」这一条同时要求副本可重建。
    let rebuilt = exporter
        .export(
            imported.dataset_id,
            Timestamp::from_unix_millis(1_700_000_060_000),
        )
        .expect("二次导出（副本可重建）");
    assert!(rebuilt.reconciliation.matches());
    assert_eq!(rebuilt.rows_exported, exported.rows_exported);
}
