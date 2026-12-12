//! WP-P2-009 集成测试：三份 Golden 样本与 `tests/fixtures/INDEX.csv` 的**逐条对账**。
//!
//! 计划 §10 的原话是「断言与 `tests/fixtures/INDEX.csv` 的 `expected_summary`
//! 一致」。把这句话当契约而不是建议来做，本文件因此有三个刻意的设计：
//!
//! 1. **期望值从 CSV 读，不抄进代码**。单元测试里手写 `>= 3` 的断言会在
//!    fixture 换版后继续「绿着骗人」；直接解析 INDEX.csv 才能让清单与测试同步。
//! 2. **不认识的 clause key 必须失败**。若清单新增一条 `something_count>=5`
//!    而测试静默略过，验收就变成了「跑过一部分断言」。
//!    `every_index_clause_key_is_understood` 专门堵这个洞。
//! 3. **文件身份先验**：size + sha256 不符就先炸，避免「解析了一个被改过的样本
//!    还以为在验收 Golden」。
//!
//! GD-001 的 record 级解码走外部 `jfr` 工具（计划 §10 的裁定），因此那个 fixture
//! 分两条路径：工具在场时与 `jfr summary` 的逐类型计数对账；工具缺席时**断言降级
//! 证据本身**（`PartialResult` + 显式 `JFR_UNSUPPORTED_EVENT_TYPE`），绝不当成跳过。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_data_format::{
    gc_record_type, jfr_issue, jfr_record_type, parse_summary, scan_chunks, thread_record_type,
    BuiltinParsers, GcLogParser, JfrParser, JfrTool, MemorySink, ParseOptions, ParsedPayload,
    Parser, ParserInput, ParserRegistry, ThreadDumpParser,
};
use sha2::{Digest, Sha256};

/// INDEX.csv 全文内嵌：清单缺失时**编译期**就报错，而不是运行时静默跳过对账。
const INDEX_CSV: &str = include_str!("../../../tests/fixtures/INDEX.csv");

/// 本文件对账的三个 fixture。
const P2_FIXTURES: [&str; 3] = ["GD-001", "GD-002", "GD-003"];

/// 仓库根目录（`CARGO_MANIFEST_DIR` 是 `crates/data-format`）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/data-format 的上两级必须是仓库根")
        .to_path_buf()
}

/// INDEX.csv 里本文件关心的列。
struct FixtureRow {
    id: String,
    kind: String,
    file: String,
    size_bytes: Option<u64>,
    sha256: Option<String>,
    record_count: Option<u64>,
    quality: String,
    status: String,
    expected_summary: String,
}

/// 引号感知的 CSV 拆分（`-Xlog:gc*,gc+age=trace,safepoint` 这类值含逗号）。
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                out.push(std::mem::take(&mut current));
            }
            other => current.push(other),
        }
    }
    out.push(current);
    out
}

/// 解析清单表体（按表头名取列，列序变化不影响对账）。
fn index_rows() -> Vec<FixtureRow> {
    let mut lines = INDEX_CSV.lines();
    let header = lines
        .next()
        .expect("INDEX.csv 必须有表头")
        .split(',')
        .map(str::to_string)
        .collect::<Vec<_>>();
    let column = |name: &str| {
        header
            .iter()
            .position(|head| head == name)
            .unwrap_or_else(|| panic!("INDEX.csv 缺少列 {name}"))
    };
    let id_at = column("id");
    let type_at = column("type");
    let file_at = column("file");
    let size_at = column("size_bytes");
    let sha_at = column("sha256");
    let count_at = column("record_count");
    let quality_at = column("quality");
    let status_at = column("status");
    let expected_at = column("expected_summary");

    lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let fields = csv_fields(line);
            let number =
                |index: usize| fields.get(index).and_then(|v| v.trim().parse::<u64>().ok());
            let text = |index: usize| {
                fields
                    .get(index)
                    .map(|value| value.trim().to_string())
                    .unwrap_or_default()
            };
            FixtureRow {
                id: text(id_at),
                kind: text(type_at),
                file: text(file_at),
                size_bytes: number(size_at),
                sha256: fields
                    .get(sha_at)
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| v.trim().to_string()),
                record_count: number(count_at),
                quality: text(quality_at),
                status: text(status_at),
                expected_summary: text(expected_at),
            }
        })
        .collect()
}

fn fixture_row(id: &str) -> FixtureRow {
    index_rows()
        .into_iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("INDEX.csv 里没有 {id} 行——验收清单被改了，测试必须炸"))
}

/// 解析样本路径：新格式相对 `tests/fixtures/`，早期 PLANNED 行写的是仓库根路径。
fn resolve(relative: &str) -> PathBuf {
    let under_fixtures = repo_root().join("tests/fixtures").join(relative);
    if under_fixtures.exists() {
        return under_fixtures;
    }
    let under_root = repo_root().join(relative);
    if under_root.exists() {
        return under_root;
    }
    panic!("清单声明的样本不存在: {relative}（两种根路径都没找到）")
}

fn sha256_of(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("读 {path:?} 失败: {error}"));
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 比较算子（`expected_summary` 里出现的六种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bound {
    Ge(u64),
    Gt(u64),
    Le(u64),
    Lt(u64),
    Eq(u64),
    Ne(u64),
}

impl Bound {
    fn holds(self, actual: u64) -> bool {
        match self {
            Bound::Ge(v) => actual >= v,
            Bound::Gt(v) => actual > v,
            Bound::Le(v) => actual <= v,
            Bound::Lt(v) => actual < v,
            Bound::Eq(v) => actual == v,
            Bound::Ne(v) => actual != v,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Bound::Ge(_) => ">=",
            Bound::Gt(_) => ">",
            Bound::Le(_) => "<=",
            Bound::Lt(_) => "<",
            Bound::Eq(_) => "==",
            Bound::Ne(_) => "!=",
        }
    }

    fn limit(self) -> u64 {
        match self {
            Bound::Ge(v)
            | Bound::Gt(v)
            | Bound::Le(v)
            | Bound::Lt(v)
            | Bound::Eq(v)
            | Bound::Ne(v) => v,
        }
    }
}

/// 把 `a>=3;b==1` 拆成具名条件（顺序保留，报错时能指到第几条）。
fn parse_clauses(text: &str) -> Vec<(String, Bound)> {
    text.split(';')
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
        .map(|clause| {
            for (token, build) in [
                (">=", Bound::Ge as fn(u64) -> Bound),
                ("<=", Bound::Le as fn(u64) -> Bound),
                ("!=", Bound::Ne as fn(u64) -> Bound),
                ("==", Bound::Eq as fn(u64) -> Bound),
                (">", Bound::Gt as fn(u64) -> Bound),
                ("<", Bound::Lt as fn(u64) -> Bound),
            ] {
                if let Some((key, raw)) = clause.split_once(token) {
                    let value = raw.trim().parse::<u64>().unwrap_or_else(|error| {
                        panic!("条件 `{clause}` 的阈值不是非负整数: {error}")
                    });
                    return (key.trim().to_string(), build(value));
                }
            }
            panic!("条件 `{clause}` 里没有可识别的比较符");
        })
        .collect()
}

/// 用实测值逐条核对待定条件；key 不存在时报出**全部可用 key**。
fn assert_clauses(fixture_id: &str, expected_summary: &str, metrics: &BTreeMap<String, u64>) {
    let clauses = parse_clauses(expected_summary);
    assert!(
        !clauses.is_empty(),
        "{fixture_id} 的 expected_summary 是空的"
    );
    let available: Vec<&str> = metrics.keys().map(String::as_str).collect();
    for (index, (key, bound)) in clauses.iter().enumerate() {
        let Some(actual) = metrics.get(key) else {
            panic!(
                "{fixture_id} 第 {} 条条件要求 `{key}{}`，但解析器侧没有这个指标；可用指标: {available:?}",
                index + 1,
                bound.label()
            );
        };
        assert!(
            bound.holds(*actual),
            "{fixture_id} 的 {key}={actual} 不满足 `{key}{}{}`",
            bound.label(),
            bound.limit()
        );
    }
}

/// GC Log（GD-002）的指标。
fn gc_log_metrics(path: &Path) -> BTreeMap<String, u64> {
    let text = std::fs::read_to_string(path).expect("GC 日志应是 UTF-8");
    let mut sink = MemorySink::new();
    let report = GcLogParser::new()
        .parse(ParserInput::file(path), ParseOptions::default(), &mut sink)
        .expect("GD-002 解析应成功");
    let mut out = BTreeMap::new();
    out.insert("log_line_count".to_string(), text.lines().count() as u64);
    out.insert(
        "gc_pause_count".to_string(),
        sink.records_of_type(gc_record_type::GC_PAUSE).len() as u64,
    );
    out.insert(
        "gc_event_count".to_string(),
        sink.records_of_type(gc_record_type::GC_EVENT).len() as u64,
    );
    out.insert(
        "safepoint_line_count".to_string(),
        sink.records_of_type(gc_record_type::SAFEPOINT).len() as u64,
    );
    out.insert(
        "unmapped_line_count".to_string(),
        sink.records_of_type(gc_record_type::UNPARSED_LINE).len() as u64,
    );
    out.insert("record_count".to_string(), sink.record_count() as u64);
    // 统一装饰判定：`format_version` 前缀是 `UNIFIED-` 即为 JDK 9+ 统一日志
    let unified = report
        .metadata
        .format_version
        .as_deref()
        .is_some_and(|version| version.starts_with("UNIFIED"));
    out.insert("has_unified_decor".to_string(), u64::from(unified));
    out
}

/// Thread Dump（GD-003）的指标。
fn thread_dump_metrics(path: &Path) -> BTreeMap<String, u64> {
    let text = std::fs::read_to_string(path).expect("线程转储应是 UTF-8");
    let mut sink = MemorySink::new();
    ThreadDumpParser::new()
        .parse(ParserInput::file(path), ParseOptions::default(), &mut sink)
        .expect("GD-003 解析应成功");
    let mut out = BTreeMap::new();
    out.insert("dump_line_count".to_string(), text.lines().count() as u64);
    // 逐条记录数与汇总字段分开存：两者相等才是「汇总没说谎」的证据
    let snapshots = sink
        .records_of_type(thread_record_type::THREAD_SNAPSHOT)
        .len() as u64;
    out.insert("thread_snapshot_records".to_string(), snapshots);
    out.insert("record_count".to_string(), sink.record_count() as u64);
    // 快照记录上的汇总字段是 INDEX.csv 断言的直接落点（见 thread_dump.rs §10 文档）
    let snapshot = sink
        .records_of_type(thread_record_type::THREAD_DUMP_SNAPSHOT)
        .into_iter()
        .next()
        .expect("必须有一条 THREAD_DUMP_SNAPSHOT 汇总记录");
    for key in [
        "thread_count",
        "state_line_count",
        "blocked_count",
        "timed_waiting_count",
        "runnable_count",
    ] {
        if let Some(value) = snapshot.payload.field(key) {
            if let Ok(parsed) = value.parse::<u64>() {
                out.insert(key.to_string(), parsed);
            }
        }
    }
    // 工作负载线程数：命名前缀是采集脚本约定的 `workload-`。
    // 线程名在 `ThreadSnapshot` 载荷的结构字段上，不在通用 `fields()` 里
    // （`fields()` 只对 `JvmEvent` 有效），所以这里必须匹配变体而不是 `field()`。
    let workload = sink
        .records_of_type(thread_record_type::THREAD_SNAPSHOT)
        .into_iter()
        .filter(|record| {
            matches!(&record.payload, ParsedPayload::ThreadSnapshot(payload)
                if payload.thread_name.starts_with("workload"))
        })
        .count() as u64;
    out.insert("workload_thread_count".to_string(), workload);
    out.insert(
        "thread_snapshot_count".to_string(),
        sink.records_of_type(thread_record_type::THREAD_SNAPSHOT)
            .len() as u64,
    );
    out
}

/// 清单里的事件级别名 → JFR 原文事件类型（`jfr summary` 的计数口径）。
const ALIAS_EVENTS: [(&str, &str); 2] = [
    ("gc_pause_count", "jdk.GarbageCollection"),
    ("jdk_execution_sample_count", "jdk.ExecutionSample"),
];

/// JFR（GD-001）的指标：chunk 级原生 + record 级外部工具。
///
/// 第二个返回值显式告知外部工具是否在场，测试据此选择断言分支——而不是
/// 用 `return;` 假装跑过（计划 §10：工具缺失必须降级且可见）。
fn jfr_metrics(path: &Path) -> (BTreeMap<String, u64>, Option<JfrTool>) {
    let bytes = std::fs::read(path).expect("JFR 样本应可读");
    let scan = scan_chunks(&bytes);
    let mut out = BTreeMap::new();
    out.insert("chunk_count".to_string(), scan.chunks.len() as u64);
    out.insert("chunk_magic_hits".to_string(), scan.magic_hits as u64);
    let tool = JfrTool::discover();
    if let Some(tool) = tool.clone() {
        let summary = parse_summary(
            &tool
                .summary(path)
                .unwrap_or_else(|error| panic!("jfr summary 失败: {error}")),
        );
        out.insert(
            "record_count".to_string(),
            summary
                .event_counts
                .iter()
                .map(|(_, count, _)| *count)
                .sum(),
        );
        // 清单里的别名按具名事件类型解析（而不是把 `jdk.Xxx` 直接当 key）
        for (alias, event_type) in ALIAS_EVENTS {
            if let Some((_, count, _)) = summary
                .event_counts
                .iter()
                .find(|(name, _, _)| name == event_type)
            {
                out.insert((*alias).to_string(), *count);
            }
        }
    }
    (out, tool)
}

#[test]
fn index_csv_declares_the_three_p2_fixtures_as_verified_and_collected() {
    let rows = index_rows();
    for id in P2_FIXTURES {
        let row = rows
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("INDEX.csv 缺少 {id}"));
        // 只有 COLLECTED + VERIFIED 的行才是可验收的 Golden
        assert_eq!(row.status, "COLLECTED", "{id} 尚未采集到位");
        assert_eq!(row.quality, "VERIFIED", "{id} 的取样未经核对");
        assert!(
            !row.expected_summary.trim().is_empty(),
            "{id} 没有 expected_summary，无法验收"
        );
    }
    // 类型分布也要对得上计划：GD-001 JFR、GD-002 GC Log、GD-003 Thread Dump
    let kinds: Vec<String> = P2_FIXTURES.iter().map(|id| fixture_row(id).kind).collect();
    assert_eq!(kinds, vec!["DS-JFR", "DS-GCLOG", "DS-THREAD"]);
}

#[test]
fn fixture_files_match_their_declared_size_and_digest() {
    for id in P2_FIXTURES {
        let row = fixture_row(id);
        let path = resolve(&row.file);
        let size = std::fs::metadata(&path)
            .unwrap_or_else(|error| panic!("{id} 的样本不可读: {error}"))
            .len();
        assert_eq!(
            Some(size),
            row.size_bytes,
            "{id} 实际字节数与清单不符: {path:?}"
        );
        let digest = sha256_of(&path);
        assert_eq!(
            Some(digest.as_str()),
            row.sha256.as_deref(),
            "{id} 的 sha256 与清单不符——样本被改过，本次对账不作数"
        );
    }
}

#[test]
fn gd002_gc_log_satisfies_every_index_clause() {
    let row = fixture_row("GD-002");
    let path = resolve(&row.file);
    let metrics = gc_log_metrics(&path);
    assert_clauses("GD-002", &row.expected_summary, &metrics);
    // 清单的 record_count 列是行数口径，必须与实测一致（否则上面的对账在骗人）
    assert_eq!(
        metrics.get("log_line_count").copied(),
        row.record_count,
        "GD-002 的行数应与清单 record_count 一致"
    );
}

#[test]
fn gd003_thread_dump_satisfies_every_index_clause() {
    let row = fixture_row("GD-003");
    let path = resolve(&row.file);
    let metrics = thread_dump_metrics(&path);
    assert_clauses("GD-003", &row.expected_summary, &metrics);
    // 汇总字段与逐条记录必须互相印证：快照说 N 个线程，就得数出 N 个快照记录
    assert_eq!(
        metrics.get("thread_count").copied(),
        metrics.get("thread_snapshot_count").copied(),
        "GD-003 的快照汇总字段与逐条 THREAD_SNAPSHOT 数量不符"
    );
    // 线程头数量与清单 record_count 同源（44 个线程头）
    assert_eq!(
        metrics.get("thread_count").copied(),
        row.record_count,
        "GD-003 的线程数应与清单 record_count 一致"
    );
    // 状态行数不能超过线程头数（JVM 只对部分线程输出 java 状态行）
    assert!(
        metrics["state_line_count"] <= metrics["thread_count"],
        "GD-003 状态行数 {:?} 不应大于线程头数 {:?}",
        metrics["state_line_count"],
        metrics["thread_count"]
    );
}

#[test]
fn gd001_jfr_satisfies_every_index_clause_or_proves_degradation() {
    let row = fixture_row("GD-001");
    let path = resolve(&row.file);
    let (metrics, tool) = jfr_metrics(&path);
    // chunk_count 是原生层指标，任何环境都必须成立
    assert_clauses("GD-001", "chunk_count>=1", &metrics);
    let Some(tool) = tool else {
        // 工具不在场：断言「降级是显式的」而不是「测试跳过了」
        let mut sink = MemorySink::new();
        let report = JfrParser::new()
            .parse(
                jpa_data_format::ParserInput::file(&path),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("chunk 级原生解析不应因外部工具缺失而失败");
        let unsupported = sink.records_of_type(jfr_record_type::UNSUPPORTED_EVENT_TYPE);
        let events = sink.records_of_type(jfr_record_type::EVENT);
        assert!(report.is_partial(), "工具缺失时报告必须标为部分成功");
        // 降级证据有**两种形态**，取决于自研 record 解码是否交付了事件
        // （`parser-jfr/src/parser.rs::build_confidence_limit` 的 WP-P3-003 口径）：
        // 自研也没解出事件 ⇒ 十类逐条 `JFR_UNSUPPORTED_EVENT_TYPE`；解出了事件 ⇒
        // 缺的只是交叉校验通道，此时**不得**再产出 Unsupported（`parser-jfr` 的
        // `native_output_prevents_false_full_degradation` 钉住反向那一半）。
        // 本例原先只写第一支，于是「原生层够用」被当成缺陷判红（本轮 Windows 实测）。
        if events.is_empty() {
            assert!(
                !unsupported.is_empty(),
                "两条通道都拿不到事件时必须逐类显式产出 Unsupported 记录，不得静默丢弃"
            );
        } else {
            assert!(
                unsupported.is_empty(),
                "自研已解出 {} 条事件，不得再声称十类全不支持",
                events.len()
            );
            let limit = report
                .confidence_limit
                .clone()
                .unwrap_or_else(|| panic!("工具缺失却没写置信度上界：{report:?}"));
            assert!(
                limit.contains("交叉校验"),
                "解出事件时降级必须写成缺交叉校验，而不是缺事件：{limit}"
            );
        }
        let partial = report.to_partial_result();
        assert_ne!(
            partial.completeness,
            jpa_kernel::ResultCompliance::Complete,
            "降级结论必须能传导到 kernel 的 PartialResult"
        );
        eprintln!("外部 `jfr` 工具不可得，GD-001 的 record 级条件未对账（已断言降级证据）");
        return;
    };
    assert_clauses("GD-001", &row.expected_summary, &metrics);
    // 清单的 record_count 列必须与 `jfr summary` 的逐类型计数之和一致：
    // 这一步证明「清单不是随手填的」。
    assert_eq!(
        metrics.get("record_count").copied(),
        row.record_count,
        "GD-001 的记录数与 `jfr summary` 汇总不符"
    );
    let _ = tool;
}

#[test]
fn gd001_parser_event_counts_agree_with_the_tool_summary() {
    let row = fixture_row("GD-001");
    let path = resolve(&row.file);
    let Some(tool) = JfrTool::discover() else {
        // 无工具时本测试没有对账对象；把原因写进断言而不是静默返回
        let mut sink = MemorySink::new();
        let report = JfrParser::new()
            .parse(
                jpa_data_format::ParserInput::file(&path),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("原生层解析必须可用");
        assert!(
            !sink.records_of_type(jfr_record_type::CHUNK).is_empty(),
            "降级路径下 chunk 记录仍要产出"
        );
        assert!(report.is_partial());
        eprintln!("`jfr` 不可得，跳过与 summary 的对账（降级已在其它测试断言）");
        return;
    };
    let summary = parse_summary(&tool.summary(&path).expect("jfr summary 应成功"));
    // 只解这两类：与 summary 的逐类型计数直接对账，且避免把 18 666 条全量灌进测试
    let events = ["jdk.GarbageCollection", "jdk.ExecutionSample"];
    let mut sink = MemorySink::new();
    let report = JfrParser::with_events(events.iter().copied())
        .parse(
            jpa_data_format::ParserInput::file(&path),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("GD-001 解析应成功");
    for event_type in events {
        let expected = summary
            .event_counts
            .iter()
            .find(|(name, _, _)| name == event_type)
            .map(|(_, count, _)| *count)
            .unwrap_or_else(|| panic!("summary 里没有 {event_type}，对账前提失效"));
        let actual = sink
            .records_of_type(jfr_record_type::EVENT)
            .into_iter()
            .filter(|record| {
                matches!(&record.payload, ParsedPayload::JvmEvent(payload)
                    if payload.event_name == event_type)
            })
            .count() as u64;
        assert_eq!(
            actual, expected,
            "解析器产出的 {event_type} 条数必须等于 `jfr summary` 的计数"
        );
    }
    // 溯源三态（WP-P3-003）：主路径已改为自研解码，事件与 chunk 都带
    // `native-parser`；外部 `jfr summary` 只能以 `cross-check` 的身份出现，
    // 不得再作为交付数据来源（计划 §8「关闭 R-23 的前提条件」）。
    for record in sink.records_of_type(jfr_record_type::EVENT) {
        assert_eq!(
            record.source.producer.label(),
            "native-parser",
            "主路径已切自研，事件仍标 external-tool 说明兜底门控失效"
        );
    }
    for record in sink.records_of_type(jfr_record_type::CHUNK) {
        assert_eq!(record.source.producer.label(), "native-parser");
    }
    // 真正的「与 tool summary 对账」现在由交叉校验记录承载：逐类相等才算一致，
    // 不允许汇总成一句「基本一致」。
    let cross = sink.records_of_type(jfr_record_type::CROSS_CHECK);
    assert_eq!(
        cross.len(),
        1,
        "外部工具在场时必须产出一条交叉校验记录，实际 {}",
        cross.len()
    );
    let cross = &cross[0];
    assert_eq!(
        cross.source.producer.label(),
        "cross-check",
        "对照记录不得伪装成交付数据来源"
    );
    let field = |key: &str| {
        cross
            .payload
            .field(key)
            .unwrap_or_else(|| panic!("交叉校验记录缺字段 {key}"))
            .to_string()
    };
    for event_type in events {
        assert!(
            cross.payload.field(&format!("diff_{event_type}")).is_none(),
            "{event_type} 两侧计数不一致：{}",
            cross
                .payload
                .field(&format!("diff_{event_type}"))
                .unwrap_or_default()
        );
    }
    assert_eq!(
        field("types_mismatched"),
        "0",
        "请求的两类必须逐类相等，实测 matched={} / summary_only={} / native_only={}",
        field("types_matched"),
        field("types_summary_only"),
        field("types_native_only")
    );
    assert!(
        field("types_matched").parse::<u64>().unwrap_or(0) >= 2,
        "至少两类要逐类对得上：{}",
        field("types_matched")
    );
    // `jfr summary` 会把两类东西也算成「事件」：零计数的已启用类型，以及
    // `jdk.Checkpoint` / `jdk.Metadata` 这两个 **chunk 内部结构**。后者不属于
    // §7.8 的 `JFR_EVENT` 区（它们分别进 `JFR_CHUNK` 的解码摘要与类型表链），
    // 因此不会出现在 `decoded.event_names` 里——`summary_only > 0` 本身不是丢数据，
    // 但必须逐条卡住原因：非零项只能落在这两个结构名上，多出任何一个都是
    // 自研漏解了一类真实事件（R-23 要防的正是这种情况）。
    let structural = ["jdk.Checkpoint", "jdk.Metadata"];
    let unexplained: Vec<(&str, &str)> = cross
        .payload
        .fields()
        .unwrap_or_default()
        .iter()
        .filter(|(key, _)| key.starts_with("summary_only_"))
        .filter(|(_, value)| value != "0")
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .filter(|(key, _)| {
            !structural.contains(&key.strip_prefix("summary_only_").unwrap_or_default())
        })
        .collect();
    assert!(
        unexplained.is_empty(),
        "外部工具报出而自研未解、且不属于已知结构类的事件类型：{unexplained:?}"
    );
    assert!(
        field("reference_program").contains("jfr"),
        "对照基准必须指名程序：{}",
        field("reference_program")
    );
    // 兜底通道不得重复产出事件：自研已交全部事件时 `jfr print --json` 应被跳过
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::EXTERNAL_FALLBACK_SKIPPED),
        "自研已交事件时必须留下「未走 print 兜底」的痕迹，否则无法区分两条通道"
    );
    // §7.7 的已知缺口：栈轨迹不区分 JIT 内联帧（自研与外部同样带不出 inline），所以
    // 带栈记录必然被标 partial。这里断言「部分成功可归因」而不是
    // 「不该部分成功」——后者是对实现的假期望。
    assert!(
        report.is_partial(),
        "含 ExecutionSample 栈时报告应带 §7.7 缺口标记"
    );
    let limit = report
        .confidence_limit
        .clone()
        .unwrap_or_else(|| panic!("部分成功必须给出可信度上限说明"));
    assert!(
        limit.contains("内联") || limit.contains("inline"),
        "可信度上限要指名缺口原因: {limit}"
    );
    let stacks = sink.records_of_type(jfr_record_type::STACK_TRACE);
    assert!(!stacks.is_empty(), "有栈事件应产出 STACK_TRACE 记录");
    assert!(
        stacks.iter().all(|record| record.is_partial()),
        "每份外部栈都必须自带缺口标记，不能只靠报告级说明"
    );
}

#[test]
fn every_index_clause_key_is_understood() {
    // 反漂移：清单里出现的 key 必须落在本文件已实现的指标名集合内。
    // 新增条件却不加实装，就会在这里失败，而不是被静默略过。
    let known: BTreeMap<&str, Vec<&str>> = BTreeMap::from([
        (
            "GD-001",
            vec![
                "chunk_count",
                "chunk_magic_hits",
                "record_count",
                "gc_pause_count",
                "jdk_execution_sample_count",
            ],
        ),
        (
            "GD-002",
            vec![
                "gc_pause_count",
                "log_line_count",
                "safepoint_line_count",
                "has_unified_decor",
            ],
        ),
        (
            "GD-003",
            vec![
                "thread_count",
                "state_line_count",
                "blocked_count",
                "workload_thread_count",
                "timed_waiting_count",
            ],
        ),
    ]);
    for id in P2_FIXTURES {
        let row = fixture_row(id);
        let allowed = known
            .get(id)
            .expect("本文件应登记每个 fixture 的可用指标名");
        for (key, _) in parse_clauses(&row.expected_summary) {
            assert!(
                allowed.iter().any(|known| *known == key),
                "{id} 的清单条件用了未被实装理解的 key `{key}`；允许集合: {allowed:?}"
            );
        }
    }
    // GD-V 段的四条 key 同样必须被本文件实装理解（否则矩阵只在 shell 侧校得上，
    // Rust 侧的 `assert_clauses` 形同虚设）
    for (id, ..) in GC_V_ARMS {
        let row = fixture_row(id);
        for (key, _) in parse_clauses(&row.expected_summary) {
            assert!(
                GC_V_KEYS.contains(&key.as_str()),
                "{id} 的清单条件用了矩阵度量之外的 key `{key}`；允许集合: {GC_V_KEYS:?}"
            );
        }
    }
}

#[test]
fn registry_routes_each_real_file_to_its_own_parser() {
    // §6 的识别编排必须在真实样本上成立，而不只在合成小串上
    let registry = ParserRegistry::with_builtin_parsers();
    let mut routed = Vec::new();
    for (id, expected) in [
        ("GD-001", jpa_data_format::JFR_PARSER_ID),
        ("GD-002", jpa_data_format::GC_LOG_PARSER_ID),
        ("GD-003", jpa_data_format::THREAD_DUMP_PARSER_ID),
        // P4 WP-P4-002：第四路必须也在**入库夹具**上被路由到，而不是只在合成小串上
        ("GD-P12", jpa_data_format::PROFILE_PARSER_ID),
        // P6 WP-P6-009：两个编码各取一件真件。门面装配的第六个解析器必须能在
        // **入库文件**上被选中：仅在合成字节上证明「注册表里有它」不等于「它能接待真数据」
        ("GD-P25", jpa_data_format::OTLP_PARSER_ID),
        ("GD-P26", jpa_data_format::OTLP_PARSER_ID),
    ] {
        let row = fixture_row(id);
        let path = resolve(&row.file);
        let inspection = registry
            .inspect(&path)
            .unwrap_or_else(|error| panic!("{id} inspect 失败: {error}"));
        let chosen = inspection
            .detection
            .chosen()
            .unwrap_or_else(|| panic!("{id} 未被任何内置解析器判定: {:?}", inspection.detection));
        assert_eq!(chosen.parser_id, expected, "{id} 被路由到了错误的解析器");
        assert!(
            inspection.ready(),
            "{id} 应可直接进入解析: validation={:?} support={:?}",
            inspection.validation,
            chosen.support
        );
        routed.push(chosen.parser_id.clone());
    }
    assert_eq!(routed.len(), 6);
    // 内置清单与注册表内容必须一致（漏装/多装都会在这里暴露）
    let mut ids = registry.ids();
    ids.sort();
    let mut builtin = ParserRegistry::builtin_ids()
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    builtin.sort();
    assert_eq!(ids, builtin, "注册表内容与内置清单不一致");
    // P5 Stage 1：清单从 4 个变 5 个（+ parser-hprof）；P6 Stage 1：再变 **6 个**
    // （+ parser-otel）。P6 Stage 3 起 OTLP 两个编码也进本用例：它们的识别证据是
    // `Structure`（无魔数，`JPA-03-009 §18.2` 第 1 条）而非魔数级，因此「被选中」本身
    // 就是双门槛判据在真件上成立的证据。HPROF 样本不在此列：它的路由与逐数
    // 对账住在 `parser-hprof::tests/real_dump.rs`，不能拿门面层的路由报解析正确。
    assert_eq!(registry.len(), 6);
}

// ================================================================ WP-P3-006：GC Log 版本矩阵
//
// GD-S 段十份样本全是「JDK 21 + G1 + unified」，版本矩阵只有一个格子被真实数据
// 证明过。GD-V1~V6 是 `scripts/collect-gc-variants.sh` 采的**真实**日志（Legacy
// JDK 8 ×{Parallel,G1} + Unified JDK 21 ×{Parallel,ZGC,Shenandoah,Serial}），
// 不是 synthetic——JPA-09-002 §16.3 与夹具 README §2.6 都禁止用合成样本充当
// 解析器正确性的验收依据。

/// 矩阵六臂可用的度量 key 集合（与 `verify.sh` 的 DS-GCLOG 分支同名）。
const GC_V_KEYS: [&str; 4] = [
    "collector_pause_count",
    "legacy_pause_count",
    "has_unified_decor",
    "unparsed_line_count",
];

/// 六臂先验：`INDEX.csv` 登记的 JDK 主版、收集器、格式世代，加上首轮实跑的
/// `GC_EVENT` / `GC_PAUSE` / `UNPARSED_LINE` 条数。
///
/// 收集器与格式的权威来源是采集时的 JVM 参数（`meta.yaml.jvm_flags`），而**不是**
/// 解析器的自我判断——两条独立证据在这里对账，才有「矩阵被真实数据证明」的意义。
/// 三个条数则把当前实解写死：Golden 样本不可变（夹具 README §2.4），将来
/// 改动让计数变化时必须是一次有意识的重定基线，而不是悄悄绿过去。
///
/// **P9 Stage 7d 的一次有意识重定（入口文档 D-334 / D-341）**：`GD-V1` 的
/// `pauses` 由首轮基线 **0** 改为 **338**。0 不是「这份日志没有停顿」，而是
/// `grammar.rs` 的两处 jdk8 缺陷（时长被 `[Times: … secs]` 吃掉、秒表被要求带
/// `s` 后缀）让 `duration_ns` 恒为 `None`，`Session::cycle_records` 因此一条
/// `GC_PAUSE` 都不发。修法落地后重测，六臂里只有 GD-V1 变了数（GD-V2 仍 150、
/// UNIFIED 四臂不变），且 `338` 与文本侧独立计数逐字相等：`python3` 正则
/// `,\s*[0-9]+\.[0-9]+\s*secs\]` 在 338 条 `[GC …]` 行上命中 338 次，即
/// 「一行就是一轮 stop-the-world」——pauses == events 是 Legacy Parallel 的正确
/// 形态，不是双计（双计只发生在 `pause_source=PHASE` 与 CYCLE 混加时，见 D-331）。
/// `INDEX.csv` 对 GD-V1 的条件是区间（`legacy_pause_count>=304`），不受影响。
const GC_V_ARMS: [(&str, u32, &str, &str, u64, u64, u64); 6] = [
    //   id       jdk  收集器        格式      events pauses unparsed
    ("GD-V1", 8, "PARALLEL", "LEGACY", 338, 338, 13),
    ("GD-V2", 8, "G1", "LEGACY", 750, 150, 3_309),
    ("GD-V3", 21, "PARALLEL", "UNIFIED", 500, 500, 0),
    ("GD-V4", 21, "ZGC", "UNIFIED", 151, 453, 0),
    ("GD-V5", 21, "SHENANDOAH", "UNIFIED", 384, 384, 0),
    ("GD-V6", 21, "SERIAL", "UNIFIED", 304, 304, 0),
];

/// 与 `tests/fixtures/scripts/verify.sh` 的 `compute_metrics`（DS-GCLOG 分支）
/// **逐字同式**的四条正则。改一边必须改另一边：登记表条件由两侧共同复核，
/// 定义分叉时断言不是「变松」而是「没人校得上」。
fn gc_log_text_metrics(text: &str) -> BTreeMap<String, u64> {
    use regex::Regex;
    let collector_pause = Regex::new(r"GC\([0-9]+\) Pause .*[0-9]\.[0-9]+ms$").expect("正则合法");
    let legacy_pause = Regex::new(r"\[(Full )?GC ").expect("正则合法");
    let unified_decor =
        Regex::new(r"^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T|\[[0-9]+\.[0-9]+s\]").expect("正则合法");
    // awk 的其余两条跳过规则（带装饰后紧跟数字冒号、传统 `1.234: [` 前缀）
    let decorated_lead = Regex::new(r"^\[[^]]*\][[:space:]]*[0-9]+\.[0-9]+:").expect("正则合法");
    let uptime_lead = Regex::new(r"^[0-9]+\.[0-9]+:[[:space:]]*\[").expect("正则合法");

    let mut metrics = BTreeMap::new();
    let mut collector = 0_u64;
    let mut legacy = 0_u64;
    let mut decor = 0_u64;
    let mut unparsed = 0_u64;
    for line in text.lines() {
        if collector_pause.is_match(line) {
            collector += 1;
        }
        if legacy_pause.is_match(line) {
            legacy += 1;
        }
        if unified_decor.is_match(line) {
            decor += 1;
        }
        // 与 awk 的 `next` 顺序一致：空行与五种已知前缀都不算未映射行
        if line.trim().is_empty()
            || unified_decor.is_match(line)
            || decorated_lead.is_match(line)
            || uptime_lead.is_match(line)
            || legacy_pause.is_match(line)
        {
            continue;
        }
        unparsed += 1;
    }
    metrics.insert("collector_pause_count".to_string(), collector);
    metrics.insert("legacy_pause_count".to_string(), legacy);
    metrics.insert("has_unified_decor".to_string(), decor);
    metrics.insert("unparsed_line_count".to_string(), unparsed);
    metrics
}

/// 找出记录上某个字段的取值分布（收集器识别、单位有无都走这里）。
fn field_values(records: &[&jpa_data_format::ParsedRecord], name: &str) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for record in records {
        if let Some(value) = record.payload.field(name) {
            *out.entry(value.to_string()).or_insert(0) += 1;
        }
    }
    out
}

#[test]
fn gc_log_version_matrix_is_parsed_and_reconciled() {
    let mut rows: Vec<String> = Vec::new();
    let mut arms_parsed = 0_usize;
    let mut generations = std::collections::BTreeSet::new();
    let mut collectors = std::collections::BTreeSet::new();

    for (id, major, collector, generation, want_events, want_pauses, want_unparsed) in GC_V_ARMS {
        let row = fixture_row(id);
        assert_eq!(row.kind, "DS-GCLOG", "{id} 应是 GC Log 样本");
        assert_eq!(
            (row.quality.as_str(), row.status.as_str()),
            ("VERIFIED", "COLLECTED"),
            "{id} 未经 verify.sh 判定不得进矩阵"
        );
        let path = resolve(&row.file);
        let bytes =
            std::fs::read(&path).unwrap_or_else(|error| panic!("读 {path:?} 失败: {error}"));
        if let Some(size) = row.size_bytes {
            assert_eq!(size as usize, bytes.len(), "{id} 的 size_bytes 与磁盘不符");
        }
        if let Some(sha) = &row.sha256 {
            assert_eq!(sha, &sha256_of(&path), "{id} 的 sha256 与磁盘不符");
        }
        let text =
            String::from_utf8(bytes.clone()).unwrap_or_else(|_| panic!("{id} 应是 UTF-8 文本日志"));

        // ---- 原始文本侧：登记表条件必须用与 verify.sh 同式的定义复核
        let metrics = gc_log_text_metrics(&text);
        assert_clauses(id, &row.expected_summary, &metrics);
        assert_eq!(
            metrics.get("has_unified_decor").copied().unwrap_or(0) > 0,
            generation == "UNIFIED",
            "{id} 的装饰器行数与登记世代不符: {metrics:?}"
        );

        // ---- 解析侧：六臂都必须解得开，且版本识别与采集参数一致
        let mut sink = MemorySink::new();
        let report = GcLogParser::new()
            .parse(ParserInput::file(&path), ParseOptions::default(), &mut sink)
            .unwrap_or_else(|error| panic!("{id}（jdk{major}/{collector}）解析失败: {error}"));
        arms_parsed += 1;
        generations.insert(generation.to_string());
        collectors.insert(collector.to_string());
        assert_eq!(
            GcLogParser::jdk_major(&text),
            Some(major),
            "{id} 的 JDK 主版识别与登记不符"
        );
        let version = report
            .metadata
            .format_version
            .clone()
            .unwrap_or_else(|| panic!("{id} 必须报告 format_version"));
        assert!(
            version.starts_with(generation),
            "{id} 判为 {} 但格式版本是 {version}",
            generation
        );

        let events = sink.records_of_type(gc_record_type::GC_EVENT);
        assert!(
            !events.is_empty(),
            "{id} 没解出任何 GC 周期，矩阵这一格是空的"
        );
        let seen = field_values(&events, "collector");
        assert_eq!(
            seen.keys().cloned().collect::<Vec<_>>(),
            vec![collector.to_string()],
            "{id} 的收集器识别应与采集参数一致（实测分布 {seen:?}）"
        );

        // ---- 未映射行：不得丢弃、不得静默，且必须逐行带自己的质量记录
        let unparsed = sink.records_of_type(gc_record_type::UNPARSED_LINE);
        for record in &unparsed {
            let ParsedPayload::Log(log) = &record.payload else {
                panic!("{id} 的 UNPARSED_LINE 应带原文载荷");
            };
            assert!(!log.message.trim().is_empty(), "{id} 有一条空原文行");
            assert_eq!(
                record
                    .quality
                    .issues
                    .iter()
                    .filter(|issue| issue.code == jpa_data_format::gc_issue::UNPARSED_LINE)
                    .count(),
                1,
                "未映射行必须逐条留质量记录，否则进不了数据质量报告"
            );
        }
        // 报告级汇总的条数必须与逐行记录数一致（两处计数分叉=有一处是编的）
        let claimed = report
            .issues
            .iter()
            .find(|issue| {
                issue.code == jpa_data_format::gc_issue::UNPARSED_LINE
                    && issue.message.contains("行未映射为")
            })
            .map(|issue| {
                issue
                    .message
                    .split_whitespace()
                    .next()
                    .and_then(|head| head.parse::<u64>().ok())
                    .unwrap_or_else(|| panic!("{id} 的汇总条数解析不出: {}", issue.message))
            })
            .unwrap_or(0);
        assert_eq!(
            claimed,
            unparsed.len() as u64,
            "{id} 的汇总条数与逐行记录数不符"
        );

        let pauses = sink.records_of_type(gc_record_type::GC_PAUSE);
        assert_eq!(
            events.len() as u64,
            want_events,
            "{id} 的 GC 周期数变了（实测 {}，基线 {want_events}）",
            events.len()
        );
        assert_eq!(
            pauses.len() as u64,
            want_pauses,
            "{id} 的停顿记录数变了（实测 {}，基线 {want_pauses}）",
            pauses.len()
        );
        assert_eq!(
            unparsed.len() as u64,
            want_unparsed,
            "{id} 的未映射行记录数变了（实测 {}，基线 {want_unparsed}）",
            unparsed.len()
        );
        // 两条独立算法必须落在同一个数上：verify.sh 的 awk 跳过规则 vs 解析器的
        // 语法映射。它们不相等就是「有一侧在骗人」，而不是「口径略有差异」。
        assert_eq!(
            metrics["unparsed_line_count"],
            unparsed.len() as u64,
            "{id} 的未映射行在原文侧与解析侧数不同：文本 {} vs 记录 {}",
            metrics["unparsed_line_count"],
            unparsed.len()
        );
        if generation == "UNIFIED" {
            // unified 四臂：一条 `GC(N) Pause …ms` 行 → 一条 `GC_PAUSE` 记录
            assert_eq!(
                pauses.len() as u64,
                metrics["collector_pause_count"],
                "{id} 的停顿记录没对上原文的 collector pause 行：{} vs {}",
                pauses.len(),
                metrics["collector_pause_count"]
            );
        } else {
            // legacy 两臂：一行一轮 GC → 一条 `GC_EVENT`（ZGC 式的多 pause 不存在）
            assert_eq!(
                events.len() as u64,
                metrics["legacy_pause_count"],
                "{id} 的周期记录没对上传统格式的 GC 行数：{} vs {}",
                events.len(),
                metrics["legacy_pause_count"]
            );
        }

        rows.push(format!(
            "{id} jdk{major}/{collector}/{generation}: lines={} collector_pause={} legacy_pause={} unparsed_text={} events={} phases={} pauses={} safepoints={} unparsed_records={} issues={}",
            text.lines().count(),
            metrics["collector_pause_count"],
            metrics["legacy_pause_count"],
            metrics["unparsed_line_count"],
            events.len(),
            sink.records_of_type(gc_record_type::GC_PHASE).len(),
            pauses.len(),
            sink.records_of_type(gc_record_type::SAFEPOINT).len(),
            unparsed.len(),
            report.issues.len(),
        ));
    }

    println!("== WP-P3-006 GC Log 版本矩阵（真实采集） ==");
    for line in &rows {
        println!("  {line}");
    }
    assert_eq!(arms_parsed, GC_V_ARMS.len(), "六臂必须全部解得开");
    assert_eq!(
        generations,
        std::collections::BTreeSet::from(["LEGACY".to_string(), "UNIFIED".to_string()]),
        "矩阵必须同时覆盖 Legacy 与 Unified 两代"
    );
    assert_eq!(
        collectors.len(),
        5,
        "矩阵应覆盖五种收集器字样集（Parallel/G1 两套代际 + ZGC/Shenandoah/Serial）"
    );
    // ZGC 是非分代收集器：一轮 GC 带 3 个 pause（Mark Start / Mark End / Relocate Start），
    // 所以周期数并不等于 pause 数。这一条把「不同收集器的 pause 定义不同」钉在用例里，
    // 避免下游拿 `GC_PAUSE` 条数直接当回收次数用。
    assert!(
        GC_V_ARMS.iter().any(|arm| arm.2 == "ZGC" && arm.5 > arm.4),
        "ZGC 臂应保留「一轮多个 pause」的真实形状"
    );
}
