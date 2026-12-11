//! 真实数据导入管线验收（计划 §10 DoD-1/DoD-2、JPA-07-004 §4.6、JPA-07-005 §4.2/§10.4）。
//!
//! 这份文件证明的是**「解析结果真的落进了正式存储，并且每一行都能回到原始字节」**。
//! `data-format` 的 `tests/fixtures_real.rs` 只证明解析器读对了内容，`storage` 的
//! `tests/raw_immutable.rs` 只证明原始文件不可覆盖——中间的「IR → 表行」这一段
//! 只有本文件覆盖，而 DoD-2 的链条恰好断在这一段：定位串是这里写的，行号是这里
//! 数的，`raw_record_id` 是这里回填的。
//!
//! | 计划/规范原文 | 用例 |
//! | --- | --- |
//! | §10「元数据/解析结果/来源三类记录统一入库」 | `an_import_lands_asset_source_task_records_and_locations` |
//! | DoD-2「任意结论可回溯到 file + byte range」 | `located_rows_point_at_coherent_bytes_and_line_numbers` |
//! | DoD-2 的事件级凭据（`raw_record_id`） | `event_rows_reference_an_existing_location` |
//! | JPA-07-005 §10.4 多行块的定位与 payload 不丢失 | `thread_dump_blocks_are_located_as_byte_ranges_and_stay_stable` |
//! | §13.3 重复导入产生新版本而不是覆盖 | `reimporting_the_same_content_reuses_the_asset_and_appends_rows` |
//! | JPA-07-004 §4.6 Sink 契约（空批/收尾后写入） | `the_sink_refuses_empty_batches_and_writes_after_finish` |
//! | JPA-02-012 §21.4 质量问题七字段 | `parser_issues_land_in_data_quality_with_the_seven_fields` |
//! | §21.3 未列码不得就近归类 | `unmapped_issue_codes_stay_unknown_instead_of_being_guessed` |
//! | 「载体过大时承认算不了行号」 | `a_text_carrier_without_image_records_offsets_but_declines_line_numbers` |
//! | §11 损坏输入的负例（不得留下 RUNNING 会话） | `an_unrecognisable_file_fails_without_leaving_a_running_parse_task` |

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_data_access::{
    quality_issue_of, Carrier, DatasetRepository, EntityStore, ImportPipeline, ParsingStatus,
    RecordLocation, SessionRepository, SinkSummary, StorageSink, LINE_IMAGE_LIMIT_BYTES,
};
use jpa_data_format::gc_log::record_type as gc_record_type;
use jpa_data_format::ir::LogPayload;
use jpa_data_format::{
    DataFormat, IssueSeverity, ParseIssue, ParseOptions, ParseSink, ParsedBatch, ParsedPayload,
    ParsedRecord, RecordQuality, SinkError, SourceReference,
};
use jpa_domain::profile::{Sample, Stack};
use jpa_domain::quality::QualityIssue;
use jpa_kernel::{DataSourceId, DatasetId, PageRequest, Timestamp, WorkspaceId, MAX_PAGE_SIZE};

use jpa_storage::{
    ColumnFilter, DatasetState, DatasetType, EntityQuery, EntityRow, OpenOptions, Storage,
    WorkspaceLayout,
};

const T0: i64 = 1_700_000_000_000;
const GC_LOG: &str = "gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log";
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

/// 仓库根（`crates/data-access` 上溯两级）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

/// 取一个真实样本夹具的绝对路径。
fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

struct Env {
    /// 仅在 drop 时回收临时目录，从不被读取
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    storage: Storage,
    workspace_id: WorkspaceId,
}

impl Env {
    fn open() -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        Self {
            dir,
            storage,
            workspace_id: WorkspaceId::new(),
        }
    }

    fn pipeline(&self) -> ImportPipeline {
        ImportPipeline::new(self.storage.clone())
    }

    fn datasets(&self) -> DatasetRepository {
        DatasetRepository::new(self.storage.clone())
    }

    fn sessions(&self) -> SessionRepository {
        SessionRepository::new(self.storage.clone())
    }

    /// 按文本列等值条件取回整表行（跨页累加，避免页上限把断言变成局部真话）。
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

    fn count(&self, table: &str, filters: &[(&str, String)]) -> usize {
        self.rows(table, filters).len()
    }
}

/// 造一条只带定位的记录（Sink 契约用例用，不走解析器）。
fn located_record(offset: u64, length: u64, kind: &str, message: &str) -> ParsedRecord {
    let source = SourceReference::native("src-manual", "gclog", "0.1.0")
        .with_bytes(offset, length)
        .with_record(7);
    ParsedRecord::new(
        format!("man-{kind}-{offset}"),
        source,
        kind,
        ParsedPayload::Log(LogPayload {
            level: Some("info".to_string()),
            tags: vec!["gc".to_string()],
            message: message.to_string(),
        }),
        RecordQuality::verified(),
    )
}

fn manual_sink(env: &Env, carrier: Carrier, image: Option<Vec<u8>>) -> StorageSink {
    StorageSink::new(
        env.storage.clone(),
        env.workspace_id,
        DataSourceId::new(),
        DatasetId::new(),
        "sess-manual",
        "asset-manual",
        carrier,
        image,
        "GC_LOG",
    )
}

// --------------------------------------------------------------------------------------
// DoD-1：三类记录统一入库
// --------------------------------------------------------------------------------------

#[test]
fn an_import_lands_asset_source_task_records_and_locations() {
    let env = Env::open();
    let outcome = env
        .pipeline()
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("导入 GC Log");

    // 1) 来源之资产：raw 层必须认得它，且副本真的在盘上
    let raw = env.storage.raw().expect("原始层");
    assert_eq!(
        outcome.size_bytes,
        std::fs::metadata(fixture(GC_LOG)).expect("夹具可读").len(),
        "登记的字节数必须等于输入文件大小"
    );
    assert!(
        outcome.fingerprint.starts_with("sha256:"),
        "指纹要带算法前缀，否则跨来源无法比对"
    );
    assert!(
        raw.verify(&outcome.asset_id)
            .expect("校验资产")
            .is_analyzable(),
        "刚登记的原始副本必须校验通过"
    );

    // 2) 来源之会话：`data_source` 行存在且指向同一份内容
    let import = env
        .sessions()
        .import_session(env.workspace_id, outcome.source_id)
        .expect("查导入会话")
        .expect("导入会话必须落库");
    assert_eq!(
        import.fingerprint.as_deref(),
        Some(outcome.fingerprint.as_str())
    );
    assert_eq!(import.dataset_id, Some(outcome.dataset_id));
    assert_eq!(import.source_type, "FILE");

    // 3) 元数据之解析会话：终态、计数与 Sink 一致
    let parse = env
        .sessions()
        .parsing_session(&outcome.parse_session_id)
        .expect("查解析会话")
        .expect("解析会话必须落库");
    assert!(
        parse.status.is_terminal(),
        "导入结束后解析会话不得停在 RUNNING，实际 {}",
        parse.status.label()
    );
    assert_eq!(parse.parser_id, outcome.parser_id);
    // 会话计的是解析器的成功/失败条数，Sink 计的是落库行数：每一条「成功」
    // 都必须真的落了库（PARTIAL 既不算成功也不算失败，所以只能卡上界）
    assert!(parse.records_total > 0, "完成会话的成功记录数不得为零");
    assert!(
        parse.records_total <= outcome.summary.rows_written,
        "报了 {} 条成功却只落 {} 行",
        parse.records_total,
        outcome.summary.rows_written
    );
    assert_eq!(parse.dataset_id, Some(outcome.dataset_id));
    assert!(parse.completed_at.is_some(), "终态会话必须有完成时刻");

    // 4) 解析结果 + 回溯定位：表里的行数要等于 Sink 的计数
    let events = env.count("event_record", &[("asset_id", outcome.asset_id.clone())]);
    let locations = env.count(
        "raw_record_index",
        &[("asset_id", outcome.asset_id.clone())],
    );
    assert_eq!(
        events as u64, outcome.summary.rows_written,
        "事件行数与累计不符"
    );
    assert_eq!(
        locations as u64, outcome.summary.distinct_locations,
        "定位表行数必须等于「不同定位」的累计数（同一行同类型的多条记录共用一条定位）"
    );
    assert!(
        outcome.summary.distinct_locations <= outcome.summary.located,
        "定位可以多对一折叠，但不能凭空多出来：{} > {}",
        outcome.summary.distinct_locations,
        outcome.summary.located
    );
    // 类别列存的是数据类别（格式标签），不是资产 ID
    assert_eq!(
        env.rows(
            "event_record",
            &[
                ("asset_id", outcome.asset_id.clone()),
                ("category", "GC_LOG".to_string())
            ],
        )
        .len(),
        events,
        "每条事件行的 category 都该是识别出的格式标签"
    );
    let sample = &env.rows("event_record", &[("asset_id", outcome.asset_id.clone())])[0];
    let ingested = sample
        .integer("ingestion_time")
        .expect("入库时刻必须落库（双时间轴的入库侧）");
    assert!(
        ingested > T0,
        "ingestion_time 是入库时刻而非事件时间，实际 {ingested}"
    );
    assert_eq!(
        sample.integer("created_at"),
        Some(ingested),
        "created_at 与 ingestion_time 同源，不得被事件时间占位"
    );
    assert!(events > 0, "一份真实 GC Log 不可能一条记录都落不下来");

    // 5) 数据集侧：状态推进且来源挂上
    let dataset = env
        .datasets()
        .require(outcome.dataset_id, "test.get")
        .expect("数据集应在库");
    assert_eq!(dataset.state, outcome.state);
    assert_ne!(
        dataset.state,
        DatasetState::Corrupted,
        "成功导入不得落成 Corrupted"
    );
    assert!(
        dataset.source_references.contains(&outcome.source_id),
        "§13.1：数据集要知道自己由哪个来源构成"
    );
    assert_eq!(dataset.record_count, outcome.summary.rows_written);
}

// --------------------------------------------------------------------------------------
// DoD-2：结论回溯到 file + byte range
// --------------------------------------------------------------------------------------

#[test]
fn located_rows_point_at_coherent_bytes_and_line_numbers() {
    let env = Env::open();
    let path = fixture(GC_LOG);
    let outcome = env
        .pipeline()
        .import_file(&path, env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("导入 GC Log");
    let carrier = std::fs::read(&path).expect("读原始文件");
    // 每条定位对应的「结论侧证据」：事件名 + `attributes_json` 里带字母的短值。
    // 拿它们去原始字节里找，是把「库里的这条结论」与「文件里的这段字节」对
    // 起来的最硬证据——偏移对了却读不出正文，说明指错了地方。
    // 按 `raw_record_id` 一次建索引：逐行再查库会让这条断言只在小样本上跑得动。
    let evidence: BTreeMap<String, Vec<String>> = env
        .rows("event_record", &[("asset_id", outcome.asset_id.clone())])
        .iter()
        .filter_map(|row| {
            let raw_id = row
                .text("raw_record_id")
                .filter(|value| !value.is_empty())?;
            let mut tokens = Vec::new();
            if let Some(name) = row.text("event_name").filter(|value| usable_token(value)) {
                tokens.push(name.to_string());
            }
            if let Some(json) = row.text("attributes_json") {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
                    if let Some(map) = value.as_object() {
                        for item in map.values().filter_map(|v| v.as_str()) {
                            if usable_token(item) {
                                tokens.push(item.to_string());
                            }
                        }
                    }
                }
            }
            (!tokens.is_empty()).then(|| (raw_id.to_string(), tokens))
        })
        .collect();
    assert!(
        evidence.len() > 100,
        "绝大多数事件行都应携带可比对的文字证据，实际只凑出 {} 条",
        evidence.len()
    );

    let rows = env.rows(
        "raw_record_index",
        &[("asset_id", outcome.asset_id.clone())],
    );
    assert_eq!(
        rows.len() as u64,
        outcome.summary.distinct_locations,
        "定位表行数与不同定位数必须相等"
    );
    let mut checked_content = 0_usize;
    let mut missed = 0_usize;
    let mut multi_line = 0_usize;
    let mut log_line_rows = 0_usize;

    for row in &rows {
        let offset = row.integer("record_offset").expect("定位行必须有偏移");
        let length = row.integer("record_length").expect("定位行必须有长度");
        assert!(offset >= 0 && length > 0, "偏移与长度必须非负且长度非零");
        let end = (offset + length) as usize;
        assert!(
            end <= carrier.len(),
            "byte range 越过文件末尾: {offset}..{end} / {}",
            carrier.len()
        );

        // 行号必须由同一份镜像独立复算得到（不是解析器序号的别名）
        let expected_line = 1 + carrier[..offset as usize]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        assert_eq!(
            row.integer("line_number").map(|value| value as usize),
            Some(expected_line),
            "行号与偏移不自洽（§10.4：两者必须同源）"
        );

        let slice = &carrier[offset as usize..end];
        assert!(!slice.iter().all(|byte| byte.is_ascii_whitespace()));
        let kind = row.text("record_type").unwrap_or_default().to_string();
        if kind == gc_record_type::UNPARSED_LINE {
            // 单行记录的区间不得跨行（解析器的 `byte_end` 含行末换行，去掉它之后不该再有换行）
            let inner = if slice.last() == Some(&b'\n') {
                &slice[..slice.len() - 1]
            } else {
                slice
            };
            assert!(
                !inner.contains(&b'\n'),
                "UNPARSED_LINE 的 byte range 跨行了: {offset}+{length}"
            );
            log_line_rows += 1;
        } else if slice.contains(&b'\n') {
            multi_line += 1;
        }
        // 内容级回溯：只要有一个证据 token 出现在切出的字节里就算对上
        let key = format!("{}:{offset}:{kind}", outcome.asset_id);
        if let Some(tokens) = evidence.get(&key) {
            let text = String::from_utf8_lossy(slice).to_string();
            if tokens.iter().any(|token| text.contains(token)) {
                checked_content += 1;
            } else {
                missed += 1;
            }
        }
    }
    assert!(
        checked_content >= 100,
        "内容级回溯只核了 {checked_content} 行，不足以证明定位可用"
    );
    assert!(
        checked_content > missed,
        "定位指向的内容对不上结论的行比对的还多：核中 {checked_content}，未中 {missed}"
    );
    assert!(
        multi_line >= 1,
        "没有一条记录覆盖多行，说明跨行合并（§9.4）的定位没被核到"
    );
    // 本案夹具是全统一日志，没产生 UNPARSED_LINE 也要说明这一点——否则「没核到」会被
    // 当成「核过了」
    if log_line_rows == 0 {
        assert!(
            outcome.summary.count_of(gc_record_type::UNPARSED_LINE) == 0,
            "解析器报了 UNPARSED_LINE 却没落定位行，回溯这里有缺口"
        );
    }
}

/// 能用来做内容比对的文本：非空、含字母、没被 `truncate` 加省略号。
fn usable_token(text: &str) -> bool {
    !text.is_empty() && text.chars().count() < 200 && text.chars().any(|c| c.is_ascii_alphabetic())
}

#[test]
fn event_rows_reference_an_existing_location() {
    let env = Env::open();
    let outcome = env
        .pipeline()
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("导入 GC Log");

    let indexed: Vec<String> = env
        .rows(
            "raw_record_index",
            &[("asset_id", outcome.asset_id.clone())],
        )
        .iter()
        .filter_map(|row| row.text("id").map(str::to_string))
        .collect();
    let events = env.rows("event_record", &[("asset_id", outcome.asset_id.clone())]);
    let mut with_location = 0_usize;
    for event in &events {
        let raw_id = event.text("raw_record_id").unwrap_or_default();
        if raw_id.is_empty() {
            continue;
        }
        with_location += 1;
        assert!(
            indexed.iter().any(|id| id == raw_id),
            "事件指向的定位 {raw_id} 不在 raw_record_index 里，回溯断链"
        );
    }
    assert_eq!(
        with_location as u64, outcome.summary.located,
        "有定位的事件行数要等于定位累计数"
    );
    assert!(
        outcome.summary.fully_traceable(),
        "GC Log 是文本载体，每条记录都该有 byte range"
    );
}

#[test]
fn thread_dump_blocks_are_located_as_byte_ranges_and_stay_stable() {
    let env = Env::open();
    let path = fixture(THREAD_DUMP);
    let outcome = env
        .pipeline()
        .import_file(&path, env.workspace_id, DatasetType::Thread, ts(T0))
        .expect("导入 Thread Dump");
    let carrier = std::fs::read(&path).expect("读原始文件");

    let rows = env.rows(
        "raw_record_index",
        &[("asset_id", outcome.asset_id.clone())],
    );
    assert!(!rows.is_empty(), "Thread Dump 的定位行不得为空");
    let mut multi_line = 0_usize;
    for row in &rows {
        let offset = row.integer("record_offset").expect("偏移") as usize;
        let length = row.integer("record_length").expect("长度") as usize;
        assert!(offset + length <= carrier.len(), "byte range 越过文件末尾");
        let expected = 1 + carrier[..offset]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        assert_eq!(
            row.integer("line_number").map(|value| value as usize),
            Some(expected),
            "行号必须由镜像数出来"
        );
        if carrier[offset..offset + length].contains(&b'\n') {
            multi_line += 1;
        }
    }
    // 一个线程块占多行（栈帧 + 锁行），定位必须能覆盖整个块
    assert!(
        multi_line >= 5,
        "只有 {multi_line} 条定位覆盖多行，怀疑线程块被拆成了单行定位"
    );

    // 线程快照的结构化内容不得在落库时丢失（payload_json）
    let snapshots = env.rows(
        "event_record",
        &[
            ("asset_id", outcome.asset_id.clone()),
            ("event_type", "THREAD_SNAPSHOT".to_string()),
        ],
    );
    assert!(!snapshots.is_empty(), "线程快照行必须落库");
    let mut carried_frames = 0_usize;
    for row in &snapshots {
        let payload = row
            .extension("payload_json")
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        assert!(!payload.is_empty(), "非 JvmEvent 载荷不得静默丢弃");
        let parsed: serde_json::Value = serde_json::from_str(&payload).expect("payload 是 JSON");
        // `ParsedPayload` 用内部标签序列化（`#[serde(tag = "kind")]`），所以变体名
        // 在 `kind` 字段里，字段本身扁平铺在顶层
        assert_eq!(
            parsed["kind"].as_str(),
            Some("THREAD_SNAPSHOT"),
            "载荷变体必须可识别"
        );
        assert!(parsed["thread_name"].is_string(), "线程名要能读回");
        assert!(
            parsed["java_state"].is_string() || parsed["java_state"].is_null(),
            "线程状态要么是可读字符串要么是未给出"
        );
        if parsed["frames"]
            .as_array()
            .is_some_and(|frames| !frames.is_empty())
        {
            carried_frames += 1;
        }
    }
    assert!(
        carried_frames >= 1,
        "没有一条快照带回了栈帧，线程分析将无数据可用"
    );
}

// --------------------------------------------------------------------------------------
// §13.3 重复导入
// --------------------------------------------------------------------------------------

#[test]
fn reimporting_the_same_content_reuses_the_asset_and_appends_rows() {
    let env = Env::open();
    let pipeline = env.pipeline();
    let first = pipeline
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("首次导入");
    let second = pipeline
        .import_file(
            &fixture(GC_LOG),
            env.workspace_id,
            DatasetType::Gc,
            ts(T0 + 1_000),
        )
        .expect("二次导入");

    assert!(second.deduplicated, "同内容应命中去重，不再产生第二份副本");
    assert_eq!(first.asset_id, second.asset_id, "去重后仍指认同一资产");
    assert_eq!(first.fingerprint, second.fingerprint);
    assert_ne!(
        first.parse_session_id, second.parse_session_id,
        "两次解析是两个会话，历史不能被覆盖"
    );
    assert_ne!(first.dataset_id, second.dataset_id, "两次导入是两个数据集");

    // 去重语义的实测落点：`register_import` 按内容指纹复用既有 `data_source` 且不
    // 改写它，所以两次导入**共享同一来源行**；事件行只能靠主键前缀
    // `{parse_session_id}` 区分——它们必须是追加而不是覆盖。
    assert_eq!(
        first.source_id, second.source_id,
        "同一份内容不该在工作区里造出两个互相矛盾的来源（§4.2）"
    );
    let import = env
        .sessions()
        .import_session(env.workspace_id, first.source_id)
        .expect("查来源")
        .expect("来源已落库");
    assert_eq!(
        import.dataset_id,
        Some(first.dataset_id),
        "去重路径不重写既有行，归属仍是首次登记的数据集"
    );

    let ids: Vec<String> = env
        .rows("event_record", &[("asset_id", first.asset_id.clone())])
        .iter()
        .filter_map(|row| row.text("id").map(str::to_string))
        .collect();
    let from_first = ids
        .iter()
        .filter(|id| id.starts_with(&format!("{}:", first.parse_session_id)))
        .count();
    let from_second = ids
        .iter()
        .filter(|id| id.starts_with(&format!("{}:", second.parse_session_id)))
        .count();
    assert_eq!(
        from_first as u64, first.summary.rows_written,
        "首次导入的行不得被二次导入吃掉"
    );
    assert_eq!(
        from_second as u64, second.summary.rows_written,
        "二次导入要追加一整批新行"
    );
    assert_eq!(
        ids.len(),
        from_first + from_second,
        "两批行之外不得有第三批（主键前缀不认的行说明落库口径不一致）"
    );
}

// --------------------------------------------------------------------------------------
// JPA-07-004 §4.6：Sink 契约
// --------------------------------------------------------------------------------------

#[test]
fn the_sink_refuses_empty_batches_and_writes_after_finish() {
    let env = Env::open();
    let mut sink = manual_sink(&env, Carrier::Binary, None);

    let empty = ParsedBatch::new(0, ts(T0));
    let error = sink
        .write_batch(empty)
        .expect_err("空批次必须被拒（批次数与行数要能对上）");
    assert!(
        matches!(error, SinkError::Rejected(_)),
        "空批的失败语义是 Rejected，实际 {error:?}"
    );

    let mut batch = ParsedBatch::new(1, ts(T0));
    batch.push(located_record(0, 32, "GC_EVENT", "Pause Young"));
    sink.write_batch(batch).expect("正常批次应写入成功");

    sink.finish().expect("收尾");
    let mut late = ParsedBatch::new(2, ts(T0));
    late.push(located_record(32, 32, "GC_EVENT", "Late"));
    let error = sink
        .write_batch(late)
        .expect_err("收尾之后不得再静默收数据");
    assert!(
        matches!(error, SinkError::Closed),
        "收尾后的写入必须是 Closed，实际 {error:?}"
    );
    // 仓内约定是收尾幂等（`MemorySink`/`CountingSink` 一致）：重复 `finish()`
    // 不报错，真正的保护在于收尾之后不得再静默收数据
    sink.finish().expect("重复收尾应幂等返回成功");
    let error = sink
        .write_batch(ParsedBatch::new(3, ts(T0)))
        .expect_err("空批在收尾后仍必须被拒");
    assert!(
        matches!(error, SinkError::Closed),
        "收尾后的优先级是 Closed 而不是 Rejected，实际 {error:?}"
    );

    let summary = sink.summary();
    assert_eq!(summary.records, 1);
    assert_eq!(summary.batches, 1);
    assert_eq!(summary.rows_written, 1);
    assert_eq!(summary.located, 1);
    assert_eq!(summary.distinct_locations, 1, "一条记录对应一条不同定位");
    assert_eq!(summary.unlocated, 0);
}

#[test]
fn parser_issues_land_in_data_quality_with_the_seven_fields() {
    let env = Env::open();
    let mut sink = manual_sink(&env, Carrier::Text, None);
    let issue = ParseIssue::error("FILE_TRUNCATED", "输入在记录中途结束")
        .at(SourceReference::native("src-manual", "gclog", "0.1.0").with_bytes(4_096, 128));
    sink.write_issue(issue).expect("问题应落库");

    let rows = env.rows("data_quality", &[("issue", "PARTIAL_CAPTURE".to_string())]);
    assert_eq!(rows.len(), 1, "一条问题对应一行质量记录");
    let row = &rows[0];
    // §21.4 七字段逐项非空：对象 / 维度 / 问题 / 严重度 / 检测方法 / 评估时间 / 算法版本
    for column in [
        "subject_entity_type",
        "subject_entity_id",
        "dimension",
        "issue",
        "severity",
        "detection_method",
        "algorithm_version",
    ] {
        let value = row.text(column).unwrap_or_default();
        assert!(!value.is_empty(), "§21.4 字段 {column} 不得为空");
    }
    assert!(row.integer("evaluated_at").unwrap_or(0) > 0);
    assert_eq!(row.text("subject_entity_type"), Some("DATA_SOURCE"));
    assert_eq!(row.text("dimension"), Some("COMPLETENESS"));
    assert_eq!(row.text("severity"), Some(IssueSeverity::Error.label()));
    assert!(
        row.text("subject_entity_id")
            .unwrap_or_default()
            .contains("sess-manual"),
        "质量问题要能回到产生它的解析会话"
    );
    assert!(
        row.text("detection_method")
            .unwrap_or_default()
            .contains("gclog"),
        "检测方法要写明是哪个解析器报的"
    );
    let detail: serde_json::Value =
        serde_json::from_str(row.text("detail_json").unwrap_or_default()).expect("detail 是 JSON");
    assert_eq!(detail["code"], "FILE_TRUNCATED");
    assert_eq!(detail["byte_offset"], 4_096);
    assert_eq!(sink.summary().issues, 1);
    assert_eq!(sink.summary().quality_rows, 1);
}

#[test]
fn unmapped_issue_codes_stay_unknown_instead_of_being_guessed() {
    // §21.3 的类别语义与解析器错误码不同构：映射不到的必须落 UNKNOWN，
    // 就近归类会让质量统计出现「看起来有依据」的假数。
    assert_eq!(
        quality_issue_of("NO_SUCH_CODE_ANYWHERE"),
        QualityIssue::Unknown
    );
    assert_eq!(quality_issue_of(""), QualityIssue::Unknown);
    assert_eq!(quality_issue_of("parse_error"), QualityIssue::Unknown);
    // 映射得到的逐项钉住（这些是管线里真实用到的码）
    assert_eq!(
        quality_issue_of("FILE_TRUNCATED"),
        QualityIssue::PartialCapture
    );
    assert_eq!(
        quality_issue_of("UNSUPPORTED_VERSION"),
        QualityIssue::SourceIncompatibility
    );
    assert_eq!(
        quality_issue_of("CHECKSUM_MISMATCH"),
        QualityIssue::CorruptedData
    );
    assert_eq!(
        quality_issue_of("MISSING_TIME_DECOR"),
        QualityIssue::UnknownClockDomain
    );
    assert_eq!(
        quality_issue_of("DROPPED_SAMPLE"),
        QualityIssue::DroppedSample
    );
}

#[test]
fn a_text_carrier_without_image_records_offsets_but_declines_line_numbers() {
    let env = Env::open();
    let mut sink = manual_sink(&env, Carrier::Text, None);
    let mut batch = ParsedBatch::new(1, ts(T0));
    batch.push(located_record(10, 20, "UNPARSED_LINE", "no image here"));
    sink.write_batch(batch).expect("应落库");
    sink.finish().expect("收尾");

    let summary = sink.summary();
    assert_eq!(summary.located, 1, "byte range 仍然可用，定位不该整体作废");
    assert_eq!(summary.lines_skipped, 1, "没有镜像就要承认算不了行号");
    assert!(summary.fully_traceable(), "行号缺失不影响 byte range 回溯");

    let rows = env.rows(
        "raw_record_index",
        &[("asset_id", "asset-manual".to_string())],
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].integer("record_offset"), Some(10));
    assert_eq!(rows[0].integer("line_number"), None);
}

#[test]
fn line_numbers_are_computed_from_the_image_when_present() {
    let env = Env::open();
    // 第 3 行才有记录：镜像在位时行号必须是 3，而不是记录序号 1
    let image = b"first\nsecond\nthird line here\nfourth\n".to_vec();
    let mut sink = manual_sink(&env, Carrier::Text, Some(image));
    let mut batch = ParsedBatch::new(1, ts(T0));
    batch.push(located_record(13, 15, "UNPARSED_LINE", "third line here"));
    sink.write_batch(batch).expect("应落库");
    assert_eq!(sink.summary().lines_skipped, 0);
    assert_eq!(sink.summary().located, 1);

    let rows = env.rows(
        "raw_record_index",
        &[("asset_id", "asset-manual".to_string())],
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].integer("line_number"), Some(3));
    assert_eq!(rows[0].integer("event_index"), Some(7));
    assert_eq!(rows[0].integer("record_offset"), Some(13));
    assert_eq!(rows[0].integer("record_length"), Some(15));
}

// --------------------------------------------------------------------------------------
// 负例（计划 §11：损坏输入本轮覆盖导入器）
// --------------------------------------------------------------------------------------

#[test]
fn an_unrecognisable_file_fails_without_leaving_a_running_parse_task() {
    let env = Env::open();
    let dir = tempfile::tempdir().expect("临时目录");
    let junk = dir.path().join("mystery.bin");
    std::fs::write(&junk, b"\x00\x01not a jvm artifact at all\x00").expect("写入垃圾输入");

    let result = env
        .pipeline()
        .import_file(&junk, env.workspace_id, DatasetType::Mixed, ts(T0));
    assert!(result.is_err(), "无法识别的输入不得假装成功");

    // 资产登记可以留下（失败也要知道试过哪个文件），但会话与结果不得留
    let sessions = env.rows("parse_task", &[]);
    assert!(
        sessions.is_empty(),
        "识别失败不该起解析会话，实际留了 {} 行",
        sessions.len()
    );
    assert_eq!(env.count("data_source", &[]), 0, "识别失败不该登记来源");
    assert_eq!(env.count("event_record", &[]), 0, "识别失败不该落任何事件");
    for row in &sessions {
        let status = row.text("status").unwrap_or_default();
        assert_ne!(
            status,
            ParsingStatus::Running.label(),
            "不得留下 RUNNING 会话"
        );
    }
}

#[test]
fn the_pipeline_reports_the_recognised_format_and_carrier_kind() {
    let env = Env::open();
    let gc = env
        .pipeline()
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("导入 GC Log");
    assert_eq!(gc.format, DataFormat::GcLog);
    assert!(Carrier::of_format(DataFormat::GcLog).is_text());
    assert!(
        !Carrier::of_format(DataFormat::Jfr).is_text(),
        "JFR 是二进制载体"
    );
    assert!(
        gc.image_available,
        "文本载体且小于 {} 时应当读到镜像",
        LINE_IMAGE_LIMIT_BYTES
    );
    assert!(gc.summary.by_type.contains_key(gc_record_type::GC_EVENT));
    assert!(gc.rows_written() > 0, "落库行数就是报告给上游的计数");
}

#[test]
fn a_dataset_gains_a_source_and_a_parse_task_per_import() {
    let env = Env::open();
    let pipeline = env.pipeline();
    let dataset = env
        .datasets()
        .create(env.workspace_id, DatasetType::Mixed, ts(T0))
        .expect("建数据集");
    let first = pipeline
        .import_into(
            &dataset,
            &fixture(GC_LOG),
            env.workspace_id,
            Some(ParseOptions::default()),
            ts(T0),
        )
        .expect("追加 GC Log");
    let second = pipeline
        .import_into(
            &dataset,
            &fixture(THREAD_DUMP),
            env.workspace_id,
            None,
            ts(T0 + 1_000),
        )
        .expect("追加 Thread Dump");

    assert_eq!(first.dataset_id, second.dataset_id);
    assert_ne!(first.source_id, second.source_id, "两个文件是两个来源");
    let sessions = env
        .sessions()
        .sessions_for_dataset(first.dataset_id)
        .expect("查数据集的会话");
    assert_eq!(sessions.len(), 2, "两次导入两个解析会话");
    let refreshed = env
        .datasets()
        .require(first.dataset_id, "test.refresh")
        .expect("读回");
    assert!(
        refreshed.source_references.contains(&first.source_id),
        "第一次导入的来源也要挂在数据集上"
    );
    assert!(
        refreshed.source_references.contains(&second.source_id),
        "第二次导入的来源要挂上（同一数据集的多来源场景，§13.1）"
    );
}

#[test]
fn the_summary_counts_are_self_consistent_with_the_stored_rows() {
    let env = Env::open();
    let outcome = env
        .pipeline()
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("导入 GC Log");
    let summary: &SinkSummary = &outcome.summary;
    let events = env.rows("event_record", &[("asset_id", outcome.asset_id.clone())]);
    let with_time = events
        .iter()
        .filter(|row| row.integer("event_time").is_some())
        .count();
    assert_eq!(
        with_time as u64 + summary.without_time,
        summary.rows_written,
        "有时间/没时间的划分必须覆盖全部行"
    );
    assert_eq!(
        summary.by_type.values().sum::<u64>(),
        summary.records,
        "按类型的计数之和要等于记录数"
    );
    if let Some((start, end)) = summary.time_span {
        assert!(start <= end, "时间跨度不能倒挂");
        let stored_start = events
            .iter()
            .filter_map(|row| row.integer("event_time"))
            .min()
            .expect("有跨度就该有事件时间");
        assert_eq!(stored_start, start, "跨度起点要等于库里最小的 event_time");
        let stored_end = events
            .iter()
            .filter_map(|row| row.integer("end_time"))
            .max()
            .expect("有跨度就该有结束时间");
        assert_eq!(stored_end, end, "跨度终点要等于库里最大的 end_time");
    }
    // §24.4：写了 event_time 就必须写清时钟域
    for row in events
        .iter()
        .filter(|row| row.integer("event_time").is_some())
    {
        assert!(
            !row.text("clock_domain_id").unwrap_or_default().is_empty(),
            "有事件时间却没有时钟域的行: {}",
            row.text("id").unwrap_or_default()
        );
    }
}

#[test]
fn locations_can_be_walked_back_from_the_asset_id() {
    let env = Env::open();
    let outcome = env
        .pipeline()
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("导入 GC Log");
    let sessions = env.sessions();
    let locations: Vec<RecordLocation> = sessions
        .locations_for_asset(&outcome.asset_id)
        .expect("列出定位");
    assert_eq!(
        locations.len() as u64,
        outcome.summary.distinct_locations,
        "列出的定位条数要等于不同定位数"
    );
    // 按偏移升序（§10.4 的回溯入口要能给「第 N 个字节处是哪条记录」用）
    for pair in locations.windows(2) {
        assert!(pair[0].record_offset <= pair[1].record_offset);
    }
    let first = locations.first().expect("至少一条定位");
    assert_eq!(first.asset_id, outcome.asset_id);
    let locator = first.locator();
    assert!(
        locator.contains(&outcome.asset_id) && locator.contains("+"),
        "定位串要能自解释: {locator}"
    );
    let roundtrip = sessions
        .locate(&outcome.asset_id, first.event_index.unwrap_or(0))
        .expect("按事件序号回溯")
        .expect("同一条定位应能按序号找回");
    assert_eq!(roundtrip.record_offset, first.record_offset);
    assert_eq!(roundtrip.record_type, first.record_type);
}

#[test]
fn importing_the_same_asset_twice_keeps_location_rows_shared() {
    let env = Env::open();
    let pipeline = env.pipeline();
    let first = pipeline
        .import_file(&fixture(GC_LOG), env.workspace_id, DatasetType::Gc, ts(T0))
        .expect("首次导入");
    let second = pipeline
        .import_file(
            &fixture(GC_LOG),
            env.workspace_id,
            DatasetType::Gc,
            ts(T0 + 2_000),
        )
        .expect("二次导入");
    // 定位表的主键是 (asset, offset, record_type)：同一份物理内容只该有一套定位行
    let shared = env.count("raw_record_index", &[("asset_id", first.asset_id.clone())]);
    assert_eq!(
        shared, second.summary.distinct_locations as usize,
        "二次导入不得摸出第二套定位行"
    );
    assert_eq!(shared, first.summary.distinct_locations as usize);
    assert!(
        shared < second.summary.located as usize,
        "本案要验的正是「多条事件行折叠到同一物理定位」，没折叠就没能验到：{shared}/{}",
        second.summary.located
    );
    assert!(
        env.sessions()
            .parsing_session(&second.parse_session_id)
            .expect("查会话")
            .expect("二次会话存在")
            .status
            .is_terminal(),
        "二次导入结束后会话必须落终态，不得停在 RUNNING"
    );
}

// --------------------------------------------------------------------------------------
// WP-P4-001：collapsed 端到端落库（样本 + 栈，按数据集归属可取回）
// --------------------------------------------------------------------------------------

const COLLAPSED_CPU: &str = "profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed";
const COLLAPSED_WALL: &str = "profile/GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed";

/// `jpa cpu analyze --dataset` 的全部前提都在这条链上：解析器读出栈 → 映射成领域
/// 对象 → 落 `profile_sample_index`/`stack_trace` 并带上 `dataset_id` → 原样取回。
/// 任一段断掉，P4 的「真实数据验收」就只剩合成数据，那正是 §13.5 明令不能接受的。
#[test]
fn a_collapsed_import_lands_dataset_scoped_samples_and_stacks() {
    let env = Env::open();
    let outcome = env
        .pipeline()
        .import_file(
            &fixture(COLLAPSED_CPU),
            env.workspace_id,
            DatasetType::Profile,
            ts(T0),
        )
        .expect("导入 collapsed");
    let summary = &outcome.summary;

    assert!(
        summary.normalized_samples > 0,
        "collapsed 的每一行都要产出样本，0 说明 Profile 上下文没挂上写路径"
    );
    assert!(
        summary.normalized_stacks > 0,
        "火焰图唯一的输入是栈，0 行 stack_trace 会让 WP-P4-007 只能拿合成数据验收"
    );

    let dataset = outcome.dataset_id.to_string();
    let sample_rows = env.rows("profile_sample_index", &[("dataset_id", dataset.clone())]);
    assert_eq!(
        sample_rows.len() as u64,
        summary.normalized_samples,
        "落库行数与 Sink 计数不符：数据集视角看到的样本比导入声称的少"
    );
    let stack_rows = env.rows("stack_trace", &[("dataset_id", dataset.clone())]);
    assert_eq!(
        stack_rows.len() as u64,
        summary.normalized_stacks,
        "落库行数与 Sink 计数不符:数据集视角看到的栈比导入声称的少"
    );

    // 提升列必须真的有值：`validate_columns` 只保证列存在，不保证「有列没值」
    for row in sample_rows.iter().chain(stack_rows.iter()) {
        let recording = row
            .text("recording_id")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| panic!("recording_id 列没落值，跨 Recording 判据只能靠解 JSON"));
        // §6.1 必填项：样本与栈都指向同一个 Recording（同一份资产派生）
        assert_eq!(
            recording,
            sample_recording_of(row).unwrap_or_else(|| panic!("metadata_json 里没有 recording_id")),
            "提升列与对象内容不一致（列/对象对账口径）"
        );
    }
}

/// 从行的 `metadata_json` 里读 `recording_id`，用于与提升列对账。
fn sample_recording_of(row: &EntityRow) -> Option<String> {
    let raw = row.text("metadata_json")?;
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get("recording_id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// 归属必须能区分数据集：两份 collapsed 各进各的数据集，取数时互不串门。
/// 这条负例是 `--dataset` 语义的全部价值所在——拿全表样本做聚合会把 CPU 与 wall
/// 混在一次求和里，正是 §13.4 第 5 条禁止的。
#[test]
fn dataset_attribution_keeps_two_collapsed_imports_apart() {
    let env = Env::open();
    let cpu = env
        .pipeline()
        .import_file(
            &fixture(COLLAPSED_CPU),
            env.workspace_id,
            DatasetType::Profile,
            ts(T0),
        )
        .expect("导入 CPU collapsed");
    let wall = env
        .pipeline()
        .import_file(
            &fixture(COLLAPSED_WALL),
            env.workspace_id,
            DatasetType::Profile,
            ts(T0 + 1_000),
        )
        .expect("导入 wall collapsed");
    assert_ne!(
        cpu.dataset_id, wall.dataset_id,
        "两次新建导入应是两个数据集"
    );

    let entities = EntityStore::new(env.storage.clone());
    let cpu_samples = entities
        .find::<Sample>("dataset_id", cpu.dataset_id.to_string())
        .expect("按数据集取 CPU 样本");
    let wall_samples = entities
        .find::<Sample>("dataset_id", wall.dataset_id.to_string())
        .expect("按数据集取 wall 样本");
    assert_eq!(cpu_samples.len() as u64, cpu.summary.normalized_samples);
    assert_eq!(wall_samples.len() as u64, wall.summary.normalized_samples);
    assert!(
        !cpu_samples.is_empty() && !wall_samples.is_empty(),
        "两路 collapsed 都必须落样本，否则本用例只是在验空集"
    );

    // 取回来的对象要能直接用：权重语义按来源分离（CPU 计数 vs wall 时长），
    // 这是分析层 `may_sum_with` 拒绝跨路相加的唯一依据。
    let recordings = |samples: &[Sample]| -> Vec<String> {
        let mut ids: Vec<String> = samples
            .iter()
            .map(|sample| sample.recording_id.to_string())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    };
    let (cpu_recordings, wall_recordings) = (recordings(&cpu_samples), recordings(&wall_samples));
    assert_eq!(cpu_recordings.len(), 1, "一份资产只该有一个 Recording");
    assert_eq!(wall_recordings.len(), 1);
    assert_ne!(
        cpu_recordings[0], wall_recordings[0],
        "不同资产的 Recording 必须不同，否则跨文件混聚在类型层就堵不住"
    );
}

/// 栈要**无损**取回：火焰图宽度来自权重，而形状完全来自帧序列。
#[test]
fn stacks_round_trip_with_their_frames_intact() {
    let env = Env::open();
    let outcome = env
        .pipeline()
        .import_file(
            &fixture(COLLAPSED_CPU),
            env.workspace_id,
            DatasetType::Profile,
            ts(T0),
        )
        .expect("导入 collapsed");
    let entities = EntityStore::new(env.storage.clone());
    let stacks = entities
        .find::<Stack>("dataset_id", outcome.dataset_id.to_string())
        .expect("按数据集取栈");
    assert!(!stacks.is_empty());
    for stack in &stacks {
        assert!(
            !stack.frames.is_empty(),
            "栈取回来却没有帧，说明 metadata_json 只留了计数"
        );
        assert!(
            stack.counts_are_consistent(),
            "§18.4-1：帧数与帧序列、frame_index 顺序必须自洽"
        );
    }
    // 最深的栈要真的最深：collapsed 的 `main;a;b;c` 是 4 帧，若落库时被截成 1 帧，
    // 火焰图会画出一根柱子而单元测试照样全绿。
    assert!(
        stacks.iter().map(|stack| stack.frames.len()).max() >= Some(4),
        "夹具里最长的栈没被完整取回"
    );
}
