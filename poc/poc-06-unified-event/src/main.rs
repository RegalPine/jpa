//! POC-06：统一事件数据模型验证（JPA-09-004 §9）。
//!
//! 实验问题：JFR / GC Log / Thread Dump / Trace 四类来源能否塞进同一个事件模型，
//! 并且**不丢时间语义、不丢原始位置、不伪造关联**？
//!
//! 本程序不做任何模拟填充：
//! - GD-001 由真实 `jfr print --json` 从 Golden fixture 的 `recording.jfr` 导出后逐事件解析；
//! - GD-002 / GD-003 直接读原始文本并按字节区间记录来源；
//! - GD-P20 是本项目手写的 synthetic OTLP（仅作模型可行性，不作 Golden 验收）；
//! - §9.5 的五条通过条件全部由程序断言给出，且可追溯性是**重新读出字节区间逐字节比对**。
//!
//! 用法：
//!   cargo run --release -p poc-06-unified-event -- \
//!     --fixtures ../tests/fixtures --out reports/data [--keep-dump]

mod gclog;
mod jfr;
mod model;
mod otlp;
mod source;
mod store;
mod threaddump;
mod timeconv;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use model::{ComparableState, EventLink, EventType, SourceKind, UnifiedEvent, UnlinkedRecord};
use source::TextSource;
use store::{EventStore, Query};

/// 需要导出的 JFR 事件类型（覆盖 §9.2 八类中的 JFR 侧全部来源）。
const JFR_EVENTS: &str = "jdk.ExecutionSample,jdk.NativeMethodSample,jdk.ObjectAllocationSample,\
jdk.PromoteObjectInNewPLAB,jdk.PromoteObjectOutsidePLAB,jdk.GarbageCollection,jdk.GCHeapSummary,\
jdk.G1HeapSummary,jdk.SafepointBegin,jdk.ExecuteVMOperation,jdk.GCPhasePause,jdk.GCPhasePauseLevel1,\
jdk.ThreadStart,jdk.ThreadEnd,jdk.JavaMonitorEnter,jdk.ThreadPark,jdk.ThreadSleep,jdk.CPULoad,\
jdk.ThreadCPULoad,jdk.CompilerStatistics,jdk.JavaThreadStatistics,jdk.ClassLoadingStatistics,\
jdk.AllocationRequiringGC";

/// 默认时间窗（GD-001/002/003 同一次 workload 运行）：22:29:04.000 – 22:29:05.200 (+0800)。
/// 该窗刻意收窄到 1.2 s，用于检验「一次查询命中四种来源」。
const WINDOW_FROM_MS: i64 = 1_795_876_144_000;
const WINDOW_TO_MS: i64 = 1_795_876_145_200;

struct Check {
    id: &'static str,
    title: &'static str,
    passed: bool,
    detail: String,
}

impl Check {
    fn verdict(&self) -> &'static str {
        if self.passed {
            "PASS"
        } else {
            "FAIL"
        }
    }
}

/// 64 位 FNV-1a 校验和：用于证明「同一份 .jfr 重放 jfr print 得到同一字节流」。
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn arg_value(argv: &[String], flag: &str) -> Option<String> {
    let at = argv.iter().position(|a| a == flag)?;
    argv.get(at + 1).cloned()
}

fn has_flag(argv: &[String], flag: &str) -> bool {
    argv.iter().any(|a| a == flag)
}

/// 定位 `jfr` 可执行文件：显式参数 > 环境变量 > Homebrew openjdk@21 > PATH。
fn locate_jfr(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(env) = std::env::var("JFR_BIN") {
        let path = PathBuf::from(env);
        if path.is_file() {
            return Some(path);
        }
    }
    let brew = PathBuf::from("/opt/homebrew/opt/openjdk@21/bin/jfr");
    if brew.is_file() {
        return Some(brew);
    }
    let out = Command::new("which").arg("jfr").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let found = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let path = PathBuf::from(found);
    path.is_file().then_some(path)
}

fn first_existing(base: &Path, candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(|c| base.join(c))
        .find(|p| p.is_file())
}

fn write_text(out_dir: &Path, name: &str, content: &str) -> std::io::Result<()> {
    std::fs::write(out_dir.join(name), content)
}

fn write_json<T: serde::Serialize>(out_dir: &Path, name: &str, value: &T) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(out_dir.join(name), text)
}

fn fmt_ms(ms: i64) -> String {
    // 固定按 +08:00 展示，与 fixture 的时区一致（不做本地化，保证报告可复现）
    let total_s = ms.div_euclid(1000) + 8 * 3600;
    let frac = ms.rem_euclid(1000);
    let days = total_s.div_euclid(86_400);
    let secs = total_s.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{frac:03}+08:00")
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 从 `1795876144000..1795876145200` 这类区间反推 workload 运行窗口，供报告引用。
fn window_label(events: &[UnifiedEvent]) -> String {
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for e in events {
        lo = lo.min(e.timestamp.event_time_epoch_ms);
        hi = hi.max(e.timestamp.event_time_epoch_ms);
    }
    format!("{} – {}", fmt_ms(lo), fmt_ms(hi))
}

/// §9.5 第 2 条复核：文本源按字节区间重读，JFR 按事件序号重放切片。
struct TraceAudit {
    checked: usize,
    byte_range_hits: usize,
    index_hits: usize,
    failures: Vec<String>,
}

fn audit_traceability(
    events: &[UnifiedEvent],
    sources: &BTreeMap<String, TextSource>,
    jfr_text: &str,
    jfr_ranges: &[(usize, usize)],
) -> TraceAudit {
    let mut audit = TraceAudit {
        checked: 0,
        byte_range_hits: 0,
        index_hits: 0,
        failures: Vec::new(),
    };
    for e in events {
        audit.checked += 1;
        // snippet 可能是 anchor() 截断后的产物，比对截断前的前缀
        let prefix = e.source.snippet.split("…(截断").next().unwrap_or("");
        if let (Some(start), Some(end)) = (e.source.byte_start, e.source.byte_end) {
            let Some(src) = sources.get(e.source.fixture_id) else {
                audit
                    .failures
                    .push(format!("{}: 找不到来源文件 {}", e.event_id, e.source.file));
                continue;
            };
            let raw = src.slice(start, end);
            if raw.is_empty() || !raw.starts_with(prefix) {
                audit.failures.push(format!(
                    "{} {} [{}..{}) 字节区间与 snippet 不一致：重读得到「{}」",
                    e.event_id,
                    e.source.fixture_id,
                    start,
                    end,
                    raw.chars().take(40).collect::<String>()
                ));
            } else {
                audit.byte_range_hits += 1;
            }
        } else if let Some(idx) = e.source.event_index {
            match jfr_ranges.get(idx) {
                Some((start, end)) => {
                    let raw = &jfr_text[*start..*end];
                    if raw.starts_with(prefix) || prefix.starts_with(raw) {
                        audit.index_hits += 1;
                    } else {
                        audit.failures.push(format!(
                            "{}: JFR 事件序号 {idx} 重放结果与 snippet 不一致（切片起「{}」，snippet 起「{}」）",
                            e.event_id,
                            raw.chars().take(40).collect::<String>(),
                            prefix.chars().take(40).collect::<String>()
                        ));
                    }
                }
                None => audit
                    .failures
                    .push(format!("{}: JFR 事件序号 {idx} 越界", e.event_id)),
            }
        } else {
            audit.failures.push(format!(
                "{}: 既无字节区间也无事件序号，无法追溯",
                e.event_id
            ));
        }
    }
    audit
}

fn type_count(events: &[UnifiedEvent], t: EventType) -> usize {
    events.iter().filter(|e| e.event_type == t).count()
}

fn source_count(events: &[UnifiedEvent], s: SourceKind) -> usize {
    events.iter().filter(|e| e.source.kind == s).count()
}

/// 发现 fixture 根目录。
///
/// 两个约束叠在一起才写成这样：
/// 1. 必须与进程 CWD 无关——早期写死 `"../tests/fixtures"`，从仓库根跑时它指到
///    仓库外，四个来源全部读空，却仍输出一份「0 事件」的报告。
/// 2. 必须保持**相对路径**返回——证据文件里不能出现用户主目录（JPA-02-002 §21.2），
///    所以从常见工作目录依次试探，而不是拿 `env!("CARGO_MANIFEST_DIR")` 去 canonicalize。
fn discover_fixtures(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            return Some(pb);
        }
        return None;
    }
    [
        "tests/fixtures",
        "../tests/fixtures",
        "../../tests/fixtures",
        "../../../tests/fixtures",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_dir())
}

/// 发现证据归档目录。不显式指定时从 fixture 位置反推仓库根：
/// `<repo>/tests/fixtures` 往上两级就是 `<repo>`，归档固定落在 `<repo>/poc/reports/data`。
/// 同样保持相对路径，不把用户主目录写进证据文件。
fn discover_out_dir(explicit: Option<&str>, fixtures: &Path) -> PathBuf {
    if let Some(p) = explicit {
        return PathBuf::from(p);
    }
    match fixtures.ancestors().nth(2) {
        Some(repo) => repo.join("poc/reports/data"),
        None => PathBuf::from("poc/reports/data"),
    }
}

fn main() -> Result<(), std::io::Error> {
    let argv: Vec<String> = std::env::args().collect();
    let fixtures = match discover_fixtures(arg_value(&argv, "--fixtures").as_deref()) {
        Some(f) => f,
        None => {
            // 失败必须响：没找到输入时不能输出一份“0 事件但全部通过”的报告。
            eprintln!(
                "找不到 fixture 根目录（当前 CWD={}）。请用 --fixtures <dir> 显式指定。",
                std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            );
            std::process::exit(2);
        }
    };
    let out_dir = discover_out_dir(arg_value(&argv, "--out").as_deref(), &fixtures);
    let keep_dump = has_flag(&argv, "--keep-dump");
    // 全量统一事件约 21 MB，属可重放的派生物；默认只归档分层样本 + 聚合计数，
    // 需要逐字节归档时显式传 --full-events（报告里如实记这一取舍）。
    let full_events = has_flag(&argv, "--full-events");
    std::fs::create_dir_all(&out_dir).expect("输出目录必须可建");

    println!("== POC-06 统一事件数据模型验证 ==");
    println!("fixture 根目录：{}", fixtures.display());
    println!("输出目录：{}", out_dir.display());

    let begin = std::time::Instant::now();
    let mut checks: Vec<Check> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // ---------- 1. GD-001 JFR：真实 jfr print 导出 → 逐事件解析 ----------
    println!("\n[1/5] GD-001 JFR");
    let jfr_bin = locate_jfr(arg_value(&argv, "--jfr").as_deref());
    let jfr_recording = first_existing(
        &fixtures,
        &["jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr"],
    );
    let mut jfr_text = String::new();
    let mut jfr_ranges: Vec<(usize, usize)> = Vec::new();
    let mut jfr_events: Vec<UnifiedEvent> = Vec::new();
    let mut jfr_dump_meta = serde_json::json!({"status": "UNAVAILABLE", "reason": "未找到 jfr 可执行文件或 recording.jfr"});

    match (&jfr_bin, &jfr_recording) {
        (Some(bin), Some(rec)) => {
            println!("  jfr = {}", bin.display());
            let started = std::time::Instant::now();
            let out = Command::new(bin)
                .arg("print")
                .arg("--json")
                .arg("--events")
                .arg(JFR_EVENTS)
                .arg(rec)
                .output();
            match out {
                Ok(o) if o.status.success() => {
                    let bytes = o.stdout;
                    let checksum = fnv1a64(&bytes);
                    jfr_text = String::from_utf8_lossy(&bytes).to_string();
                    let dump_bytes = jfr_text.len();
                    let elapsed = started.elapsed();
                    println!(
                        "  导出成功：{} 字节，耗时 {} ms，FNV-1a={checksum:016x}",
                        dump_bytes,
                        elapsed.as_millis()
                    );
                    let dump = jfr::JfrDump::new("recording.jfr", "GD-001", &jfr_text);
                    jfr_ranges = dump.ranges.clone();
                    let stats = jfr::parse(
                        &dump,
                        &format!("{} print --json (JDK 21.0.2)", bin.display()),
                        "poc-06/jfr.rs 字节区间 + serde_json 逐事件",
                        "JFR-JSON-JDK21",
                    );
                    jfr_events = stats.events;
                    let skipped = stats.skipped_types;
                    println!(
                        "  顶层事件对象 {} 个 → 采纳 {} 条统一事件，未映射类型 {} 种",
                        jfr_ranges.len(),
                        jfr_events.len(),
                        skipped.len()
                    );
                    jfr_dump_meta = serde_json::json!({
                        "status": "OK",
                        "jfr_binary": bin.display().to_string(),
                        "recording": rec.display().to_string(),
                        "events_filter": JFR_EVENTS.split(',').collect::<Vec<_>>(),
                        "dump_bytes": dump_bytes,
                        "dump_fnv1a64": format!("{checksum:016x}"),
                        "export_ms": elapsed.as_millis(),
                        "top_level_objects": jfr_ranges.len(),
                        "adopted_events": jfr_events.len(),
                        "unparsable_time": stats.unparsable_time,
                        "peak_payload_bytes": stats.peak_payload_bytes,
                        "skipped_types": skipped,
                    });
                    if keep_dump {
                        write_text(&out_dir, "POC-06-GD-001-jfr-json-dump.json", &jfr_text).ok();
                    }
                    // 只留 3 个原始事件对象作为 dump 结构证据，避免把 28 MB 塞进仓库
                    let sample: Vec<String> = jfr_ranges
                        .iter()
                        .take(3)
                        .map(|(s, e)| jfr_text[*s..*e].to_string())
                        .collect();
                    write_text(
                        &out_dir,
                        "POC-06-GD-001-jfr-event-sample.json",
                        &format!("[\n{}\n]", sample.join(",\n")),
                    )
                    .ok();
                }
                Ok(o) => {
                    let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    println!("  jfr print 失败：{msg}");
                    notes.push(format!("GD-001 导出失败：{msg}"));
                    jfr_dump_meta = serde_json::json!({"status": "FAILED", "stderr": msg});
                }
                Err(e) => {
                    println!("  无法执行 jfr：{e}");
                    notes.push(format!("无法执行 jfr：{e}"));
                    jfr_dump_meta = serde_json::json!({"status": "FAILED", "error": e.to_string()});
                }
            }
        }
        _ => {
            println!("  jfr 或 recording.jfr 缺失，GD-001 记 UNAVAILABLE");
            notes.push("GD-001 缺失：jfr 可执行文件或 recording.jfr 未找到".to_string());
        }
    }

    // ---------- 2. GD-002 GC Log / GD-003 Thread Dump / GD-P20 OTLP ----------
    println!("\n[2/5] 文本来源解析（字节区间定位）");
    let gc_source =
        TextSource::load(&fixtures.join("gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log"));
    let td_source = TextSource::load(
        &fixtures.join("threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt"),
    );
    let otlp_source = TextSource::load(&fixtures.join("trace/GD-P20-synthetic-otlp-spans.json"));

    let mut gc_events: Vec<UnifiedEvent> = Vec::new();
    let mut td_events: Vec<UnifiedEvent> = Vec::new();
    let mut span_events: Vec<UnifiedEvent> = Vec::new();
    let mut gc_meta = serde_json::json!({"status": "UNAVAILABLE"});
    let mut td_meta = serde_json::json!({"status": "UNAVAILABLE"});
    let mut otlp_meta = serde_json::json!({"status": "UNAVAILABLE"});

    if let Ok(src) = gc_source.as_ref() {
        let parsed = gclog::parse(src);
        gc_meta = serde_json::json!({
            "status": "OK",
            "file": src.path,
            "bytes": src.bytes.len(),
            "line_count": parsed.line_count,
            "events": parsed.events.len(),
            "undecorated_lines": parsed.undecorated_lines,
            "monotonic_to_wallclock_anchor_span_ns": parsed
                .anchor_min_ns
                .zip(parsed.anchor_max_ns)
                .map(|(lo, hi)| hi - lo),
            "anchor_min_ns": parsed.anchor_min_ns,
            "anchor_max_ns": parsed.anchor_max_ns,
        });
        println!(
            "  GD-002 GC Log：{} 行 → {} 条事件（非装饰行 {}）",
            parsed.line_count,
            parsed.events.len(),
            parsed.undecorated_lines
        );
        gc_events = parsed.events;
    } else if let Err(e) = gc_source.as_ref() {
        notes.push(format!("GD-002 读取失败：{e}"));
    }

    if let Ok(src) = td_source.as_ref() {
        let parsed = threaddump::parse(src);
        td_meta = serde_json::json!({
            "status": "OK",
            "file": src.path,
            "bytes": src.bytes.len(),
            "pid": parsed.pid,
            "dump_wall": parsed.dump_wall,
            "vm_line": parsed.vm_line,
            "thread_count": parsed.thread_count,
            "events": parsed.events.len(),
            "state_counts": parsed.state_counts,
            "blocked_threads": parsed.blocked_threads,
        });
        println!(
            "  GD-003 Thread Dump：pid={:?} dump={:?} → {} 个线程段 / {} 条事件，BLOCKED={}",
            parsed.pid,
            parsed.dump_wall,
            parsed.thread_count,
            parsed.events.len(),
            parsed
                .state_counts
                .iter()
                .find(|(k, _)| k == "BLOCKED")
                .map(|(_, v)| *v)
                .unwrap_or(0)
        );
        td_events = parsed.events;
    } else if let Err(e) = td_source.as_ref() {
        notes.push(format!("GD-003 读取失败：{e}"));
    }

    if let Ok(src) = otlp_source.as_ref() {
        let parsed = otlp::parse(src);
        otlp_meta = serde_json::json!({
            "status": "OK",
            "file": src.path,
            "bytes": src.bytes.len(),
            "span_total": parsed.span_total,
            "events": parsed.events.len(),
            "without_thread_attr": parsed.without_thread_attr,
            "origin": "SYNTHETIC (self-generated，不作为 Golden 验收)",
        });
        println!(
            "  GD-P20 synthetic OTLP：{} 个 span → {} 条事件（无 thread.name 属性 {} 条）",
            parsed.span_total,
            parsed.events.len(),
            parsed.without_thread_attr
        );
        span_events = parsed.events;
    } else if let Err(e) = otlp_source.as_ref() {
        notes.push(format!("GD-P20 读取失败：{e}"));
    }

    // ---------- 3. 统一入库 + §9.5 第 1 条：统一查询 ----------
    println!("\n[3/5] 统一模型入库与查询");
    let mut store = EventStore::default();
    store.push_all(jfr_events.clone());
    store.push_all(gc_events.clone());
    store.push_all(td_events.clone());
    store.push_all(span_events.clone());
    println!("  合计 {} 条统一事件", store.total());

    let all = store.query(&Query::all());
    let window = store.query(&Query {
        types: None,
        sources: None,
        from_ms: Some(WINDOW_FROM_MS),
        to_ms: Some(WINDOW_TO_MS),
        thread_key: None,
        limit: 12,
        offset: 0,
    });
    let worker = store.query(&Query {
        types: None,
        sources: None,
        from_ms: None,
        to_ms: None,
        thread_key: Some("workload-worker-2".to_string()),
        limit: 12,
        offset: 0,
    });
    println!(
        "  全量查询 matched={} returned={} 用时 {} µs",
        all.matched, all.returned, all.microsecond_cost
    );
    println!(
        "  1.2 s 窗口查询命中 {} 条，来源分布 {:?}",
        window.matched,
        window
            .by_source
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!(
        "  线程 workload-worker-2 查询命中 {} 条，来源分布 {:?}",
        worker.matched,
        worker
            .by_source
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    );

    // C0 是“实验真的跑起来了”的门：没这个前置检查时，一次路径错配的
    // 空运行会直接把 C1–C5 全判失败，报告的根因就被淹没在五条失败里。
    let loaded_kinds = [
        SourceKind::Jfr,
        SourceKind::GcLog,
        SourceKind::ThreadDump,
        SourceKind::OtlpTrace,
    ]
    .iter()
    .filter(|k| source_count(&store.events, **k) > 0)
    .count();
    checks.push(Check {
        id: "C0",
        title: "四个来源全部载入且事件数 > 0（后续四条的前提）",
        passed: store.total() > 0 && loaded_kinds == 4,
        detail: format!(
            "统一事件总数 {}，非空来源 {}/4 类（Jfr={} GcLog={} ThreadDump={} OtlpTrace={}）；fixture 根={}",
            store.total(),
            loaded_kinds,
            source_count(&store.events, SourceKind::Jfr),
            source_count(&store.events, SourceKind::GcLog),
            source_count(&store.events, SourceKind::ThreadDump),
            source_count(&store.events, SourceKind::OtlpTrace),
            fixtures.display()
        ),
    });

    checks.push(Check {
        id: "C1",
        title: "§9.5-1 四种来源可进入同一查询体系（一次窄窗查询命中全部 4 类来源，且全量可枚举）",
        passed: window.by_source.len() >= 4 && all.matched == store.total() && store.total() > 0,
        detail: format!(
            "全量 {} 条一次查询枚举完毕（{} µs）；{} – {} 的 1.2 s 窗口命中 {} 条，覆盖 {} 类来源（{}）；按线程键 workload-worker-2 命中 {} 条，覆盖 {} 类来源",
            store.total(),
            all.microsecond_cost,
            fmt_ms(WINDOW_FROM_MS),
            fmt_ms(WINDOW_TO_MS),
            window.matched,
            window.by_source.len(),
            window.by_source.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join(", "),
            worker.matched,
            worker.by_source.len(),
        ),
    });

    // ---------- 4. §9.5 第 2/3 条：可追溯性 + 时间不混淆 ----------
    println!("\n[4/5] 可追溯性与时间语义复核");
    // 按 fixture_id 归集文本源，供追溯复核重新读出字节区间
    let mut sources: BTreeMap<String, TextSource> = BTreeMap::new();
    for (id, res, events) in [
        ("GD-002", gc_source.as_ref(), &gc_events),
        ("GD-003", td_source.as_ref(), &td_events),
        ("GD-P20", otlp_source.as_ref(), &span_events),
    ] {
        if let (Ok(src), true) = (res, !events.is_empty()) {
            sources.insert(
                id.to_string(),
                TextSource {
                    path: src.path.clone(),
                    bytes: src.bytes.clone(),
                },
            );
        }
    }
    let audit = audit_traceability(&store.events, &sources, &jfr_text, &jfr_ranges);
    println!(
        "  追溯复核：检查 {} 条，字节区间命中 {}，事件序号命中 {}，失败 {}",
        audit.checked,
        audit.byte_range_hits,
        audit.index_hits,
        audit.failures.len()
    );
    for f in audit.failures.iter().take(5) {
        println!("    ! {f}");
    }

    let mut lag_positive = 0usize;
    let mut raw_kept = 0usize;
    let mut ns_available = 0usize;
    let mut collected_min = i64::MAX;
    let mut collected_max = i64::MIN;
    for e in &store.events {
        if e.timestamp.ingest_lag_ms > 0 {
            lag_positive += 1;
        }
        if !e.timestamp.raw_value.is_empty() {
            raw_kept += 1;
        }
        if e.timestamp.event_time_epoch_ns.is_some() {
            ns_available += 1;
        }
        collected_min = collected_min.min(e.timestamp.collected_at_epoch_ms);
        collected_max = collected_max.max(e.timestamp.collected_at_epoch_ms);
    }
    let (ev_lo, ev_hi) = store.time_range_ms();
    let event_spread_ms = ev_hi - ev_lo;
    let collected_spread_ms = collected_max - collected_min;
    println!(
        "  事件时间跨度 {} ms，采集时间跨度 {} ms（两者不得混用）",
        event_spread_ms, collected_spread_ms
    );

    checks.push(Check {
        id: "C2",
        title: "§9.5-2 每个事件可追溯回原始位置（文本源 file+byte range，二进制源 file+event index）",
        passed: audit.checked > 0 && audit.failures.is_empty() && audit.checked == audit.byte_range_hits + audit.index_hits,
        detail: format!(
            "对 {} 条事件逐条重读原始位置并与记录的 snippet 比对：文本源命中 {}（GD-002/GD-003/GD-P20），二进制源按事件序号重放切片命中 {}（GD-001），不一致 {} 条；示例：{}",
            audit.checked,
            audit.byte_range_hits,
            audit.index_hits,
            audit.failures.len(),
            store
                .events
                .iter()
                .find(|e| e.source.byte_start.is_some())
                .map(|e| format!("{} [{}..{}) 行 {}", e.source.fixture_id, e.source.byte_start.unwrap(), e.source.byte_end.unwrap(), e.source.line_no.unwrap_or(0)))
                .unwrap_or_default()
        ),
    });

    checks.push(Check {
        id: "C3",
        title: "§9.5-3 事件时间与采集时间不混淆（分字段、保留原始值与尺度、跨度显著不同）",
        passed: lag_positive == store.total() && raw_kept == store.total() && event_spread_ms >= 1000 && collected_spread_ms * 10 < event_spread_ms,
        detail: format!(
            "{} 条全部满足 ingest_lag_ms>0（事件时间 ≠ 采集时间）；原始值与单位标签保留率 {}/{}（如 \"{}\"/{}）；纳秒精度可得 {}/{} 条（拿不到写 None，不以毫秒补零冒充）；事件时间跨度 {} ms（{}），采集时间跨度仅 {} ms——两者若混用，跨度会退化为本次解析耗时",
            lag_positive,
            raw_kept,
            store.total(),
            store.events.first().map(|e| e.timestamp.raw_value.clone()).unwrap_or_default(),
            store.events.first().map(|e| format!("{:?}", e.timestamp.raw_scale)).unwrap_or_default(),
            ns_available,
            store.total(),
            event_spread_ms,
            window_label(&store.events),
            collected_spread_ms,
        ),
    });

    // 三态可比较性：Thread Dump（1 s 不确定度）与 JFR（1 ms 不确定度）同秒时不可判定
    let mut tri = BTreeMap::<String, usize>::new();
    let mut indeterminate_examples: Vec<String> = Vec::new();
    for td in &td_events {
        for jfr in store
            .events
            .iter()
            .filter(|e| e.source.kind == SourceKind::Jfr)
        {
            let state = store::compare_time(&jfr.timestamp, &td.timestamp);
            *tri.entry(format!("{state:?}")).or_default() += 1;
            if state == ComparableState::Indeterminate && indeterminate_examples.len() < 3 {
                indeterminate_examples.push(format!(
                    "JFR {} ({}, 不确定 ±{} ns) ↔ ThreadDump {} ({}, 不确定 ±{} ns)，差值 {} ns",
                    jfr.payload
                        .get("jfr_type")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("?"),
                    fmt_ms(jfr.timestamp.event_time_epoch_ms),
                    jfr.timestamp.uncertainty_ns.unwrap_or(0),
                    td.subject
                        .as_ref()
                        .map(|s| s.key.clone())
                        .unwrap_or_default(),
                    fmt_ms(td.timestamp.event_time_epoch_ms),
                    td.timestamp.uncertainty_ns.unwrap_or(0),
                    (jfr.timestamp
                        .event_time_epoch_ns
                        .unwrap_or(jfr.timestamp.event_time_epoch_ms * 1_000_000)
                        - td.timestamp
                            .event_time_epoch_ns
                            .unwrap_or(td.timestamp.event_time_epoch_ms * 1_000_000))
                    .abs()
                ));
            }
        }
    }
    // 跨源配对（四种来源两两组合，各取一次）
    let mut pair_states: Vec<String> = Vec::new();
    let representatives: Vec<(&'static str, Option<&UnifiedEvent>)> = vec![
        (
            "GD-001",
            store
                .events
                .iter()
                .find(|e| e.source.kind == SourceKind::Jfr),
        ),
        (
            "GD-002",
            store
                .events
                .iter()
                .find(|e| e.source.kind == SourceKind::GcLog),
        ),
        (
            "GD-003",
            store
                .events
                .iter()
                .find(|e| e.source.kind == SourceKind::ThreadDump),
        ),
        (
            "GD-P20",
            store
                .events
                .iter()
                .find(|e| e.source.kind == SourceKind::OtlpTrace),
        ),
    ];
    for i in 0..representatives.len() {
        for j in (i + 1)..representatives.len() {
            if let ((ka, Some(a)), (kb, Some(b))) = (representatives[i], representatives[j]) {
                pair_states.push(format!(
                    "{ka}↔{kb} = {:?}",
                    store::compare_time(&a.timestamp, &b.timestamp)
                ));
            }
        }
    }
    println!("  跨源时间三态分布 {:?}", tri);
    notes.push(format!(
        "Thread Dump × JFR 共 {} 对比较，三态分布 {:?}",
        tri.values().sum::<usize>(),
        tri
    ));

    // ---------- 5. §9.5 第 4/5 条：关联与 unlinked ----------
    println!("\n[5/5] 跨源关联");
    let mut unlinked: Vec<UnlinkedRecord> = Vec::new();
    let index = store::index_threads(&store.events);
    let thread_links = store::link_threads(&index, &mut unlinked);
    let multi_source_threads = index.by_name.iter().filter(|(_, s)| s.len() >= 2).count();
    let jfr_td_overlap = index
        .by_name
        .iter()
        .filter(|(_, s)| {
            s.iter().any(|x| x.source == "GD-001") && s.iter().any(|x| x.source == "GD-003")
        })
        .count();
    let triple_links = thread_links.iter().filter(|l| l.confidence > 0.9).count();
    let (gc_links, gc_logged, gc_unmatched) = store::link_gc_cycles(&store.events, &mut unlinked);
    let (sp_links, sp_tried) = store::link_safepoints(&store.events, &mut unlinked);
    let span_links = store::link_spans(&store.events, &mut unlinked);

    let gc_hits = gc_links.iter().filter(|l| l.confidence > 0.9).count();
    let sp_hits = sp_links.iter().filter(|l| l.confidence > 0.5).count();
    let mut links: Vec<EventLink> = Vec::new();
    links.extend(thread_links.clone());
    links.extend(gc_links.clone());
    links.extend(sp_links.clone());
    links.extend(span_links.clone());

    let ids: BTreeSet<&str> = store.events.iter().map(|e| e.event_id.as_str()).collect();
    let dangling: Vec<&EventLink> = links
        .iter()
        .filter(|l| {
            l.to_event
                .as_deref()
                .map(|t| !ids.contains(t))
                .unwrap_or(false)
        })
        .collect();
    let missing_basis: usize = links
        .iter()
        .filter(|l| {
            l.method.is_empty() || l.evidence.is_empty() || !(0.0..=1.0).contains(&l.confidence)
        })
        .count();
    println!(
        "  关联 {} 条（线程 {}，GC {}，Safepoint {}，Span {}）；unlinked {} 条",
        links.len(),
        thread_links.len(),
        gc_links.len(),
        sp_links.len(),
        span_links.len(),
        unlinked.len()
    );

    checks.push(Check {
        id: "C4",
        title: "§9.5-4 关联关系携带依据与置信度（method + confidence + evidence，且目标真实存在）",
        passed: !links.is_empty() && dangling.is_empty() && missing_basis == 0 && triple_links > 0 && gc_hits > 0,
        detail: format!(
            "{} 条关联全部带 method/confidence/evidence（缺依据 {} 条，悬空目标 {} 条）；线程关联 {} 条（其中名称+javaThreadId+nid 三重一致的高置信 {} 条，跨 GD-001/GD-003 同名线程 {} 个）；GC 周期关联 {} 条（其中 gcId+墙钟窗口+cause 文本三重背书 {} 条；GC 日志侧 {} 条带 gcId 的记录，JFR 无对应 gcId 的 {} 条）；Safepoint 关联 {} 条（尝试 {} 条）；Span 关联 {} 条；置信度取值集合 {:?}",
            links.len(),
            missing_basis,
            dangling.len(),
            thread_links.len(),
            triple_links,
            jfr_td_overlap,
            gc_links.len(),
            gc_hits,
            gc_logged,
            gc_unmatched,
            sp_hits,
            sp_tried,
            span_links.len(),
            {
                let mut c: Vec<String> = links.iter().map(|l| format!("{:.2}", l.confidence)).collect();
                c.sort();
                c.dedup();
                c
            }
        ),
    });

    // 先固化几个「必须存在于 unlinked 里」的反例标志（后续要可变借 store.events）
    let has_orphan_span = store.events.iter().any(|e| {
        e.payload
            .get("parent_span_id")
            .and_then(serde_json::Value::as_str)
            == Some("ffffffffffffffff")
    });
    let has_ghost_thread = store.events.iter().any(|e| {
        e.subject
            .as_ref()
            .map(|s| s.key == "thread:ghost-thread-not-present")
            .unwrap_or(false)
    });
    let single_source_unlinked = unlinked.iter().filter(|u| u.event_type == "THREAD").count();
    // 下面的列举项是「关键反例」，彼此**可以重叠**：ghost 线程本身就是「仅单来源出现的线程」
    // 里的一条，subject=None 的 span 也包含在孤儿 span 里。早期版本直接把这几项相加去
    // 解释 unlinked 总数，得到 54 而真实是 60（漏了 Safepoint 一类），证据文案自己不成立。
    // 因此这里另算一份按 event_type 的互斥分区，并把「分区合计 == 总数」放进判定条件。
    let mut unlinked_by_type: BTreeMap<&str, usize> = BTreeMap::new();
    for u in &unlinked {
        *unlinked_by_type.entry(u.event_type).or_insert(0) += 1;
    }
    let partition_total: usize = unlinked_by_type.values().sum();
    let linked_ids: BTreeSet<&str> = links.iter().map(|l| l.from_event.as_str()).collect();
    let contradicted: Vec<&UnlinkedRecord> = unlinked
        .iter()
        .filter(|u| u.event_type == "TRACE_SPAN" && linked_ids.contains(&u.event_id.as_str()))
        .collect();

    // JVM 实例归属：绑定三条真实来源；GD-P20 无身份输入，刻意不绑定
    let same_jdk = store
        .events
        .iter()
        .any(|e| e.provenance.schema_version.contains("JDK21"));
    let linkage = store::link_jvm_instance(
        &mut store.events,
        jfr_td_overlap,
        gc_hits,
        sp_hits,
        same_jdk,
    );
    let trace_bound = store
        .events
        .iter()
        .filter(|e| e.source.kind == SourceKind::OtlpTrace)
        .filter(|e| e.jvm_instance_id.is_some())
        .count();
    println!(
        "  JVM 实例归属 {}（confidence {:.2}）绑定 {:?}，不绑定 {:?}；GD-P20 被绑定 {trace_bound} 条",
        linkage.jvm_instance_id, linkage.confidence, linkage.bound_sources, linkage.unbound_sources
    );

    checks.push(Check {
        id: "C5",
        title: "§9.5-5 无法关联者显式保留为 unlinked（不强配、不丢弃）",
        passed: unlinked.len() >= 4
            && has_orphan_span
            && has_ghost_thread
            && single_source_unlinked > 0
            && contradicted.is_empty()
            && trace_bound == 0
            && partition_total == unlinked.len(),
        detail: format!(
            "unlinked {} 条，按事件类型互斥分区 {:?}（合计 {}）。关键反例（彼此可重叠，不可相加）：仅单来源出现的线程 {} 条；parentSpanId 指向不存在 span 的孤儿 {} 条；thread.name 在本机任何来源都不存在的 {} 条；无 thread.name 属性（subject=None）的 span {} 条；GC 日志有 gcId 而 JFR 无对应 {} 条。同一事件既被记 unlinked 又拿到正向关联的矛盾数 {}；synthetic Trace 的 {} 条 span 全部保持 jvm_instance_id=None",
            unlinked.len(),
            unlinked_by_type,
            partition_total,
            single_source_unlinked,
            unlinked.iter().filter(|u| u.reason.contains("ffffffffffffffff")).count(),
            unlinked.iter().filter(|u| u.reason.contains("ghost-thread-not-present")).count(),
            store.events.iter().filter(|e| e.event_type == EventType::TraceSpan && e.subject.is_none()).count(),
            gc_unmatched,
            contradicted.len(),
            source_count(&store.events, SourceKind::OtlpTrace),
        ),
    });

    // ---------- §9.2 八类逐项判定 ----------
    let mut category_rows: Vec<(String, usize, String, &'static str)> = Vec::new();
    for t in EventType::all() {
        let n = type_count(&store.events, t);
        let origin: Vec<&'static str> = {
            let mut v: Vec<&'static str> = store
                .events
                .iter()
                .filter(|e| e.event_type == t)
                .map(|e| e.source.fixture_id)
                .collect();
            v.sort();
            v.dedup();
            v
        };
        category_rows.push((
            t.as_str().to_string(),
            n,
            origin.join(","),
            if n > 0 { "PASS" } else { "INCONCLUSIVE" },
        ));
    }
    println!("\n  §9.2 八类事件覆盖：");
    for (name, n, origin, verdict) in &category_rows {
        println!("    {name:<22} {n:>6} 条  来源 {origin:<28} {verdict}");
    }

    // ---------- 落盘 ----------
    // 事件归档：全量（--full-events）或分层样本
    let per_group = if full_events { usize::MAX } else { 30 };
    let mut seen_group: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut lines: Vec<String> = Vec::new();
    let mut group_stats: BTreeMap<(String, String), usize> = BTreeMap::new();
    for e in &store.events {
        let key = (
            e.source.fixture_id.to_string(),
            e.event_type.as_str().to_string(),
        );
        *group_stats.entry(key.clone()).or_default() += 1;
        let n = seen_group.entry(key).or_default();
        if *n < per_group {
            *n += 1;
            if let Ok(s) = serde_json::to_string(e) {
                lines.push(s);
            }
        }
    }
    let event_file = if full_events {
        "POC-06-unified-events.jsonl"
    } else {
        "POC-06-unified-events.sample.jsonl"
    };
    write_text(&out_dir, event_file, &format!("{}\n", lines.join("\n")))?;
    let events_bytes = std::fs::metadata(out_dir.join(event_file))
        .map(|m| m.len())
        .unwrap_or(0);
    write_json(
        &out_dir,
        "POC-06-event-stats.json",
        &serde_json::json!({
            "mode": if full_events { "FULL" } else { "STRATIFIED_SAMPLE_30_PER_GROUP" },
            "archived_file": event_file,
            "archived_bytes": events_bytes,
            "total_events": store.total(),
            "regenerate": "cargo run --release -p poc-06-unified-event -- --fixtures ../tests/fixtures --out reports/data --full-events",
            "by_fixture_and_type": group_stats
                .into_iter()
                .map(|((f, t), n)| serde_json::json!({"fixture": f, "type": t, "events": n}))
                .collect::<Vec<_>>(),
        }),
    )?;
    write_json(
        &out_dir,
        "POC-06-links.json",
        &serde_json::json!({
            "links": links,
            "unlinked": unlinked,
            "jvm_instance": {
                "jvm_instance_id": linkage.jvm_instance_id,
                "bound_sources": linkage.bound_sources,
                "unbound_sources": linkage.unbound_sources,
                "confidence": linkage.confidence,
                "evidence": linkage.evidence,
            },
        }),
    )?;
    write_json(
        &out_dir,
        "POC-06-traceability.json",
        &serde_json::json!({
            "checked": audit.checked,
            "byte_range_hits": audit.byte_range_hits,
            "event_index_hits": audit.index_hits,
            "failures": audit.failures,
            "method": "文本源：重新读出 [byte_start, byte_end) 与记录的 snippet 前缀逐字节比对；JFR：按 event_index 重新切出原始事件对象比对",
        }),
    )?;
    write_json(&out_dir, "POC-06-jfr-dump.json", &jfr_dump_meta)?;
    write_json(
        &out_dir,
        "POC-06-sources.json",
        &serde_json::json!({"GD-002": gc_meta, "GD-003": td_meta, "GD-P20": otlp_meta}),
    )?;
    write_json(
        &out_dir,
        "POC-06-thread-index.json",
        &serde_json::json!({
            "distinct_thread_names": index.by_name.len(),
            "multi_source_names": multi_source_threads,
            "entries": index
                .by_name
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        serde_json::json!(v
                            .iter()
                            .map(|s| serde_json::json!({
                                "source": s.source,
                                "events": s.events,
                                "java_thread_id": s.java_thread_id,
                                "os_thread_id": s.os_thread_id,
                                "representative_event": s.representative_event,
                            }))
                            .collect::<Vec<serde_json::Value>>()),
                    )
                })
                .collect::<serde_json::Map<String, serde_json::Value>>(),
        }),
    )?;

    let wall = begin.elapsed();
    let summary = render_summary(
        &store,
        &checks,
        &category_rows,
        &audit,
        &tri,
        &indeterminate_examples,
        &pair_states,
        &links,
        &unlinked,
        &all,
        &window,
        &worker,
        &linkage,
        events_bytes,
        event_file,
        wall,
        &notes,
    );
    write_text(&out_dir, "POC-06-summary.txt", &summary)?;

    println!("\n== §9.5 判定 ==");
    for c in &checks {
        println!("  {} {} —— {}", c.verdict(), c.id, c.title);
        println!("      {}", c.detail);
    }
    let overall = if checks.iter().all(|c| c.passed) {
        "PASS"
    } else {
        "FAIL"
    };
    let any_inconclusive = category_rows
        .iter()
        .any(|(_, _, _, v)| *v == "INCONCLUSIVE");
    let final_verdict = match (overall, any_inconclusive) {
        ("PASS", false) => "PASS",
        ("PASS", true) => "PASS_WITH_LIMITATIONS",
        _ => "FAIL",
    };
    println!(
        "\n总判定：{final_verdict}（墙钟 {} ms），统一事件 {} 条，关联 {} 条，unlinked {} 条",
        wall.as_millis(),
        store.total(),
        links.len(),
        unlinked.len()
    );
    println!("产出：{}", out_dir.display());

    // 结论必须能从退出码读出来：否则 scripts/quality-gate.sh 只看 exit 0 就记 PASS，
    // 本仓就出现过一次 0 事件运行被判为通过的事故。
    if final_verdict == "FAIL" {
        eprintln!("POC-06 总判定 FAIL，退出码 1");
        std::process::exit(1);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_summary(
    store: &EventStore,
    checks: &[Check],
    category_rows: &[(String, usize, String, &'static str)],
    audit: &TraceAudit,
    tri: &BTreeMap<String, usize>,
    indeterminate: &[String],
    pair_states: &[String],
    links: &[EventLink],
    unlinked: &[UnlinkedRecord],
    all: &store::QueryResult,
    window: &store::QueryResult,
    worker: &store::QueryResult,
    linkage: &store::InstanceLinkage,
    events_bytes: u64,
    event_file: &str,
    wall: std::time::Duration,
    notes: &[String],
) -> String {
    let mut out: Vec<String> = Vec::new();
    out.push("POC-06 统一事件数据模型验证 —— 运行摘要".to_string());
    out.push(format!(
        "生成时刻(+0800)：{}",
        fmt_ms(model::now_epoch_ms())
    ));
    out.push(format!("总墙钟：{} ms", wall.as_millis()));
    out.push(format!(
        "统一事件总数：{}（归档 {}，{} 字节）",
        store.total(),
        event_file,
        events_bytes
    ));
    out.push(String::new());
    out.push("【来源分布】".to_string());
    for s in [
        SourceKind::Jfr,
        SourceKind::GcLog,
        SourceKind::ThreadDump,
        SourceKind::OtlpTrace,
    ] {
        out.push(format!(
            "  {:<12} {:>6} 条",
            s.as_str(),
            source_count(&store.events, s)
        ));
    }
    out.push(String::new());
    out.push("【§9.2 八类覆盖】".to_string());
    for (name, n, origin, verdict) in category_rows {
        out.push(format!("  {name:<22} {n:>6} 条  {origin:<28} {verdict}"));
    }
    out.push(String::new());
    out.push("【统一查询】".to_string());
    // 必须用全量查询自己的耗时：早期版本这里误用了 `window.microsecond_cost`（窗口查询
    // 只命中 458 条，天然快一个量级），会让「全量枚举 79 µs」这种不成立的数字进入证据。
    out.push(format!(
        "  全量：matched={} 用时={} µs",
        all.matched, all.microsecond_cost
    ));
    out.push(format!(
        "  1.2 s 窗口（{} – {}）：{} 条，来源 {:?}",
        fmt_ms(WINDOW_FROM_MS),
        fmt_ms(WINDOW_TO_MS),
        window.matched,
        window.by_source
    ));
    out.push(format!(
        "  按线程 workload-worker-2：{} 条，来源 {:?}",
        worker.matched, worker.by_source
    ));
    out.push(format!("  窗口内类型分布：{:?}", window.by_type));
    for line in &window.samples {
        out.push(format!("    · {line}"));
    }
    out.push(String::new());
    out.push("【可追溯性复核】".to_string());
    out.push(format!(
        "  检查 {} 条：字节区间命中 {}，事件序号命中 {}，失败 {}（判定依据：重新读出与记录 snippet 逐字节比对）",
        audit.checked, audit.byte_range_hits, audit.index_hits, audit.failures.len()
    ));
    for f in &audit.failures {
        out.push(format!("    ! {f}"));
    }
    out.push(String::new());
    out.push("【跨源时间可比较性三态】".to_string());
    for (k, v) in tri {
        out.push(format!("  {k:<14} {v}"));
    }
    out.push(format!(
        "  四源代表事件两两判定：{}",
        pair_states.join(" | ")
    ));
    out.push("  不可判定样例（Thread Dump 秒级 vs JFR 毫秒级）：".to_string());
    for e in indeterminate {
        out.push(format!("    · {e}"));
    }
    out.push(String::new());
    out.push("【关联明细（每种方法最多 2 条）】".to_string());
    let mut seen: Vec<&'static str> = Vec::new();
    for l in links {
        if seen.iter().filter(|m| **m == l.method).count() >= 2 {
            continue;
        }
        seen.push(l.method);
        out.push(format!(
            "  [{:?} {:.2}] {} ← {}",
            l.relation, l.confidence, l.method, l.evidence
        ));
    }
    out.push(String::new());
    out.push(format!(
        "【unlinked 明细（共 {} 条，最多列 25）】",
        unlinked.len()
    ));
    for u in unlinked.iter().take(25) {
        out.push(format!(
            "  {} {} 候选={} 原因：{}",
            u.event_type,
            &u.event_id[..8.min(u.event_id.len())],
            u.candidate_count,
            u.reason
        ));
    }
    out.push(String::new());
    out.push("【JVM 实例归属】".to_string());
    out.push(format!("  jvm_instance_id={}", linkage.jvm_instance_id));
    out.push(format!(
        "  confidence={:.2} 绑定={:?} 不绑定={:?}",
        linkage.confidence, linkage.bound_sources, linkage.unbound_sources
    ));
    for e in &linkage.evidence {
        out.push(format!("    · {e}"));
    }
    out.push(String::new());
    out.push("【§9.5 五条判定】".to_string());
    for c in checks {
        out.push(format!("  {} {}", c.verdict(), c.title));
        out.push(format!("      {}", c.detail));
    }
    if !notes.is_empty() {
        out.push(String::new());
        out.push("【备注 / 限制】".to_string());
        for n in notes {
            out.push(format!("  - {n}"));
        }
    }
    out.join("\n") + "\n"
}
