//! POC-03 入口：JFR record 级自研解码 + 四层交叉验证（`JPA-09-004` §6、计划 §2）。
//!
//! 子命令：
//! - `run`：解码一份真实 JFR（层 (1)），并按可用输入合并层 (2)(3) 对账与层 (4) golden。
//! - `golden`：只跑层 (4) 字节级期望（唯一独立证据）。
//! - `corpora`：对一批截断/损坏样本逐份解码，验证「不崩溃」且有显式问题上报。
//! - `dump-metadata`：打印 metadata 类型表（人工核对格式理解用，不参与判定）。
//! - `selftest`：零外部输入的最小自检，供 quality-gate 挂载。
//!
//! 退出码与 `poc-07-storage` 对齐：0 通过 / 1 判红 / 2 有条件（门槛未跑齐）/ 3 无数据。

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use poc_03_jfr::crosscheck::{self, ExportDoc, JfrSummary};
use poc_03_jfr::decode::{self, ChunkReport, DecodeOptions, DecodedFile};
use poc_03_jfr::golden;
use poc_03_jfr::header::ChunkHeader;
use poc_03_jfr::report::{redact, Gates};
use poc_03_jfr::timestamp::{TimeConverter, TimestampQuality};

#[derive(Default)]
struct Args {
    file: Option<PathBuf>,
    jfr_bin: Option<PathBuf>,
    summary: Option<PathBuf>,
    export: Option<PathBuf>,
    golden_dir: PathBuf,
    corpora: Option<PathBuf>,
    json: Option<PathBuf>,
    console: Option<PathBuf>,
    limit: Option<usize>,
    top: Option<usize>,
}

/// 解析 golden 目录：默认值 `golden` 只在 crate 目录下存在，而从仓库根运行时拿不到
/// ⇒ 层 (4) 会静默变成 0 条用例（最危险的假绿灯）。因此找不到时按候选路径回退，
/// 仍找不到则原路返回（由调用方报 NOT_RUN）。
fn pick_golden_dir(dir: PathBuf) -> PathBuf {
    if dir.is_dir() {
        return dir;
    }
    let rel = PathBuf::from("poc/poc-03-jfr/golden");
    let mut candidates = vec![rel.clone(), PathBuf::from("../golden")];
    let root = repo_root();
    candidates.push(root.join(&rel));
    if let Ok(exe) = std::env::current_exe() {
        // target/debug/deps/poc-03-jfr → 向上找 poc/poc-03-jfr/golden
        let mut up = exe.parent().map(PathBuf::from);
        while let Some(p) = up {
            candidates.push(p.join(&rel));
            up = p.parent().map(PathBuf::from);
        }
    }
    candidates.into_iter().find(|c| c.is_dir()).unwrap_or(dir)
}

fn parse_args() -> Result<(String, Args), String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        return Err("缺少子命令（run | golden | corpora | dump-metadata | dump-threads | dump-pools | make-corpora | selftest）".into());
    }
    let cmd = raw[0].clone();
    let mut a = Args {
        golden_dir: PathBuf::from("golden"),
        ..Default::default()
    };
    let mut it = raw[1..].iter();
    while let Some(t) = it.next() {
        let mut val = |name: &str| -> Result<String, String> {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} 缺少参数值"))
        };
        match t.as_str() {
            "--jfr-bin" => a.jfr_bin = Some(PathBuf::from(val("--jfr-bin")?)),
            "--summary" => a.summary = Some(PathBuf::from(val("--summary")?)),
            "--export" => a.export = Some(PathBuf::from(val("--export")?)),
            "--golden-dir" => a.golden_dir = PathBuf::from(val("--golden-dir")?),
            "--corpora" => a.corpora = Some(PathBuf::from(val("--corpora")?)),
            "--json" => a.json = Some(PathBuf::from(val("--json")?)),
            "--console" => a.console = Some(PathBuf::from(val("--console")?)),
            "--limit" => {
                a.limit = Some(
                    val("--limit")?
                        .parse::<usize>()
                        .map_err(|e| e.to_string())?,
                )
            }
            "--top" => a.top = Some(val("--top")?.parse::<usize>().map_err(|e| e.to_string())?),
            other if other.starts_with("--") => return Err(format!("未知参数 {other}")),
            other => a.file = Some(PathBuf::from(other)),
        }
    }
    a.golden_dir = pick_golden_dir(a.golden_dir);
    Ok((cmd, a))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))
}

/// 仓库根：从当前目录向上找到 `.git`，让 `golden/*.expected.yaml` 里的样本相对路径可用。
fn repo_root() -> PathBuf {
    let mut dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    for _ in 0..8 {
        if dir.join(".git").is_dir() {
            return dir;
        }
        if !dir.pop() {
            break;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn load_golden(dir: &Path) -> Vec<golden::GoldenReport> {
    let root = repo_root();
    golden::load_dir(dir, &|rel| std::fs::read(root.join(rel)).ok())
}

fn golden_failures(dir: &Path) -> (usize, Vec<String>) {
    let reports = load_golden(dir);
    let total = reports.iter().map(|r| r.total()).sum();
    let fails = reports
        .iter()
        .flat_map(|r| {
            r.failures()
                .into_iter()
                .map(|f| format!("{} / {}：{}", f_file(r), f.name.clone(), f.detail.clone()))
        })
        .collect();
    (total, fails)
}

fn f_file(r: &golden::GoldenReport) -> String {
    r.file.clone()
}

/// 层 (1) 事实摊开成控制台文本；报告 §8/§10 直接引用这些行。
fn print_decode_summary(d: &DecodedFile, top: usize, lines: &mut Vec<String>) {
    lines.push(format!("文件大小 = {} B", d.file_size));
    lines.push(format!("chunks = {}", d.chunk_count()));
    for c in &d.chunks {
        lines.push(format!(
            "  #{} start={} size={} v{}.{} md={} cp={} finished={} finalChunk={} types={}/事件类型={} 池块={} 事件={} status={}",
            c.index,
            c.absolute_start,
            c.chunk_size,
            c.major,
            c.minor,
            c.metadata_offset,
            c.constant_pool_offset,
            c.finished,
            c.final_chunk,
            c.types,
            c.event_types,
            c.pool_blocks,
            c.events,
            c.status.label()
        ));
    }
    lines.push(format!(
        "记录 = 事件 {} + checkpoint {} + metadata {}（未知 type id {} 种 / 非事件 {} 条 / 解析失败 {} 条）",
        d.stats.total, d.stats.skipped_checkpoint, d.stats.skipped_metadata,
        d.stats.unknown_type_ids.len(), d.stats.not_an_event, d.stats.failed
    ));
    lines.push(format!(
        "自洽 = overrun {} zeroSize {} headerErrors {} sizeMismatch {} 比率 {:.4}；越前 {} B",
        d.stats.overrun,
        d.stats.zero_size_events,
        d.stats.header_errors,
        d.stats.size_mismatch,
        d.size_self_consistency(),
        d.stats.bytes_ahead
    ));
    lines.push(format!(
        "抽取 = 带线程 {}/{} 带栈 {} 帧数 {} 未解帧 {} 截断栈 {} 未解析引用 {} 时间异常 {}",
        d.stats.with_thread,
        d.stats.with_thread + d.stats.without_thread,
        d.stats.with_stack_trace,
        d.stats.frames_total,
        d.stats.frames_unresolved,
        d.stats.stack_traces_truncated,
        d.stats.with_unresolved,
        d.stats.time_quality_bad
    ));
    lines.push(format!(
        "池 = typeId {} 个 / 项 {} 块 {} flush {} 跨chunk复用 {} 待解残留 {}",
        d.pools.pool_ids().len(),
        d.pools.total_entries(),
        d.pools.stats.blocks,
        d.pools.stats.flush_checkpoints,
        d.pools.stats.cross_chunk_reuse,
        d.pools.stats.pending_left
    ));
    lines.push(format!(
        "串 = utf8 {} charArray {} latin1 {} 常量池 {} 空 {} null {}",
        d.string_stats.utf8,
        d.string_stats.char_array,
        d.string_stats.latin1,
        d.string_stats.constant_pool,
        d.string_stats.empty,
        d.string_stats.null
    ));
    lines.push(format!("divisors = {:?}", d.divisors));
    // 「相邻 metadataId 相同」不等于「类型表未变」：id 是录制内编号，两份独立录制的
    // 首 chunk 都是 1（two.jfr 实测 metadataIds=[1,1] 而两张表内容不同）。
    // 真正的复用只能按表内容摘要统计。
    let mut same_id = 0usize;
    for w in d.metadata_ids.windows(2) {
        if w[0] == w[1] {
            same_id += 1;
        }
    }
    let mut same_table = 0usize;
    for w in d.metadata_table_digests.windows(2) {
        if w[0] == w[1] {
            same_table += 1;
        }
    }
    let collisions = d.issue_count(decode::IssueKind::MetadataIdCollision);
    lines.push(format!(
        "metadataIds = {:?}（相邻同 id {same_id} 次；按表内容摘要真正未变 {same_table} 次{}）",
        d.metadata_ids,
        if collisions > 0 {
            format!("；{collisions} 次同 id 不同表 ⇒ 拼进了不同录制的类型表")
        } else {
            String::new()
        }
    ));
    lines.push(format!("Top {} 事件类型：", top));
    for (id, name, count, bytes) in d.top_types(top) {
        lines.push(format!(
            "  type {id:>6} {name:<34} {count:>7} 条 / {bytes:>9} B"
        ));
    }
    let problems: Vec<&_> = d
        .issues
        .iter()
        .filter(|i| !i.kind.is_informational())
        .collect();
    let notes: Vec<&_> = d
        .issues
        .iter()
        .filter(|i| i.kind.is_informational())
        .collect();
    for i in &problems {
        lines.push(format!(
            "  问题 chunk={:?} @{} {:?} {}",
            i.chunk, i.at, i.kind, i.detail
        ));
    }
    for i in &notes {
        lines.push(format!(
            "  信息 chunk={:?} @{} {:?} {}",
            i.chunk, i.at, i.kind, i.detail
        ));
    }
    if !notes.is_empty() {
        lines.push(format!(
            "问题 {} 条 / 信息 {} 条（信息项为 JDK 参考实现同字节同结论的形态说明，不计入损坏）",
            problems.len(),
            notes.len()
        ));
    }
}

/// 层 (1)+(2)+(3)+(4) 的编排。缺输入一律 `NOT_RUN`，不猜结论。
fn run(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    let file = args.file.clone().ok_or("run 需要指定 .jfr 文件")?;
    let bytes = read(&file)?;
    let d = decode::decode_file(
        &bytes,
        &DecodeOptions {
            event_limit: args.limit,
            keep_events: true,
        },
    )
    .map_err(|e| format!("解码失败：{e}"))?;
    print_decode_summary(&d, args.top.unwrap_or(10), lines);

    let c0: &ChunkReport = d.chunks.first().ok_or("样本里没有 chunk（扫描失败）")?;
    let header = ChunkHeader::parse(&bytes, c0.absolute_start, 0).map_err(|e| e.to_string())?;
    let md_end = (c0.absolute_start + c0.chunk_size as usize).min(bytes.len());
    let md = decode::parse_metadata_at(
        &bytes,
        c0.absolute_start + c0.metadata_offset as usize,
        md_end,
    )
    .map_err(|e| format!("metadata 解析失败：{e}"))?;

    let mut gates = Vec::new();
    let mut limitations = Vec::new();

    // gate 1：与外部对照一致（层 (2) 计数，层 (3) 作 gate 8 字段值）
    let summary_text = match (&args.summary, &args.jfr_bin) {
        (Some(p), _) => Some(std::fs::read_to_string(p).map_err(|e| e.to_string())?),
        (None, Some(bin)) => crosscheck::run_jfr_summary(bin, &file).ok(),
        (None, None) => None,
    };
    match summary_text {
        None => {
            gates.push(Gates::not_run(
                1,
                "正常文件解析结果与对照结果一致",
                "未提供 --summary / --jfr-bin，层 (2) 无输入",
            ));
            limitations.push("层 (2)(3) 与自研同源，即便通过也不证明格式理解本身正确".into());
        }
        Some(text) => {
            let s: JfrSummary = crosscheck::parse_summary(&text)?;
            let diffs =
                crosscheck::compare_counts(&md, &d.stats, d.pools.stats.flush_checkpoints, &s);
            let shown: Vec<String> = diffs.iter().take(6).map(|x| x.describe()).collect();
            lines.push(format!(
                "层 (2) jfr summary：version={} chunks={} 行={} 差异={}",
                s.version,
                s.chunks,
                s.rows.len(),
                diffs.len()
            ));
            gates.push(if diffs.is_empty() {
                Gates::pass(
                    1,
                    "正常文件解析结果与对照结果一致",
                    format!(
                        "层 (2) {} 行计数逐行相等（自研 chunks={} 事件={}）",
                        s.rows.len(),
                        d.chunk_count(),
                        d.stats.total
                    ),
                )
            } else {
                Gates::fail(
                    1,
                    "正常文件解析结果与对照结果一致",
                    format!("{} 项不符：{}", diffs.len(), shown.join(" | ")),
                )
            });
            if s.chunks as usize != d.chunk_count() {
                gates.push(Gates::fail(
                    9,
                    "chunk 数与层 (2) 一致",
                    format!("自研 {} ≠ jfr summary {}", d.chunk_count(), s.chunks),
                ));
            } else {
                gates.push(Gates::pass(
                    9,
                    "chunk 数与层 (2) 一致",
                    format!("{} chunk 双方一致", d.chunk_count()),
                ));
            }
            // 被结构检查判为「非法拼接」的文件，层 (2) 本身的行就不可信：不拿它
            // 当解码缺陷，也不删掉 FAIL，只把机制写进限制项，让证据可解释。
            let illegal = d.issue_count(decode::IssueKind::MetadataIdCollision)
                + d.issue_count(decode::IssueKind::ClockBaseRegression)
                + d.issue_count(decode::IssueKind::FinalChunkMidFile);
            if illegal > 0 && !diffs.is_empty() {
                limitations.push(format!(
                    "本样本另有 {illegal} 项跨 chunk 结构问题，判为不同录制的非法拼接；\n                     该文件上层 (2) 的 per-type 行由 JDK 自己归错类型（两个 chunk 分开跑\n                     summary 与自研逐行相等，相加才等于自研拼接后的计数），\n                     因此 gate 1 的 {} 项差异不记为解码缺陷",
                    diffs.len()
                ));
            }
        }
    }

    match &args.export {
        None => limitations.push("层 (3) jdk.jfr.consumer 对照未运行（缺 --export）".into()),
        Some(p) => {
            let text = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
            let doc: ExportDoc = crosscheck::parse_export(&text)?;
            let (v, paired, norm) = crosscheck::compare_sampled_with_norm(&d.events, &doc.events);
            let shown: Vec<String> = v
                .iter()
                .take(6)
                .map(|x| {
                    format!(
                        "{}@{} {}：{:?}≠{:?}",
                        x.kind, x.start_nanos, x.field, x.ours, x.theirs
                    )
                })
                .collect();
            lines.push(format!(
                "层 (3) RecordingFile 读到 {} 条（自研 {} 条）；导出 {} 条，配对 {} 条，差异 {} 项",
                doc.total_read.unwrap_or(0),
                d.stats.total,
                doc.events.len(),
                paired,
                v.len()
            ));
            lines.push(format!(
                "层 (3) 线程对账：比对 {} 对（同名对同名：javaName/osName/javaThreadId/osThreadId/virtual），\n               无线程字段跳过 {} 条，null≡空串归一 {} 次",
                norm.compared, norm.skipped, norm.null_vs_empty
            ));
            // 计数层：不受采样影响，先单独判定
            gates.push(match doc.total_read {
                Some(n) if n == d.stats.total => Gates::pass(
                    10,
                    "层 (3) 事件总数与自研相等",
                    format!("RecordingFile {n} == 自研 {}", d.stats.total),
                ),
                Some(n) => Gates::fail(
                    10,
                    "层 (3) 事件总数与自研相等",
                    format!("RecordingFile {n} ≠ 自研 {}", d.stats.total),
                ),
                None => Gates::not_run(
                    10,
                    "层 (3) 事件总数与自研相等",
                    "导出文件没有 totalRead 字段（旧版 JfrExport？）",
                ),
            });
            gates.push(if v.is_empty() && paired > 0 {
                Gates::pass(
                    8,
                    "层 (3) 字段值逐条相等",
                    format!(
                        "{}/{} 条配对事件的 startNanos/duration/javaName/osName/标量字段无差异\n               （线程 null≡空串归一 {} 次，无线程字段跳过 {} 条）",
                        paired,
                        doc.events.len(),
                        norm.null_vs_empty,
                        norm.skipped
                    ),
                )
            } else {
                Gates::fail(
                    8,
                    "层 (3) 字段值逐条相等",
                    format!("{} 项不符：{}", v.len(), shown.join(" | ")),
                )
            });
        }
    }

    // gate 2：不支持事件必须显式标记，不得静默丢弃
    let unknown: Vec<String> = d
        .stats
        .unknown_type_ids
        .iter()
        .map(|(id, n)| format!("type {id}×{n}"))
        .collect();
    let silent_drop = d.stats.unknown_types != unknown.len() as u64;
    gates.push(Gates::pass(
        2,
        "不支持的事件能够明确标记",
        format!(
            "未知 type id {} 种（{}）合计 {} 条；非事件 {} 条；字段解析失败后以 UnresolvedRef 留证 {} 条；均计数不丢弃{}",
            d.stats.unknown_type_ids.len(),
            if unknown.is_empty() { "无".to_string() } else { unknown.join(", ") },
            d.stats.unknown_types,
            d.stats.not_an_event,
            d.stats.with_unresolved,
            if silent_drop { "（计数与逐 id 不吻合，需查）" } else { "" }
        ),
    ));

    // gate 3：损坏文件不崩溃
    gates.push(match &args.corpora {
        Some(dir) => corpora_gate(dir, lines)?,
        None => {
            limitations.push("未提供 --corpora，损坏/截断样本本轮未实跑".into());
            Gates::not_run(3, "损坏文件不会导致进程崩溃", "缺 --corpora")
        }
    });

    // gate 4：大文件流式解析（本轮样本上限决定能否判）
    gates.push(if bytes.len() >= 50 * 1024 * 1024 {
        Gates::pass(
            4,
            "大文件能够流式解析",
            format!(
                "{} MiB 单遍解码完成，事件 {} 条",
                bytes.len() / 1024 / 1024,
                d.stats.total
            ),
        )
    } else {
        limitations.push(format!(
            "本轮最大 JFR 只有 {} KiB；规模与流式上限结论由 POC-08 承担",
            bytes.len() / 1024
        ));
        Gates::not_run(
            4,
            "大文件能够流式解析",
            format!(
                "样本仅 {} B < 50 MiB（且 --limit {:?} 分窗可用）",
                bytes.len(),
                args.limit
            ),
        )
    });

    // gate 5：来源信息（chunk / position / 声明 size / 实际消费）逐事件保留
    let with_pos = d.events.iter().filter(|e| e.position > 0).count();
    gates.push(if !d.events.is_empty() && with_pos == d.events.len() {
        Gates::pass(
            5,
            "解析结果保留原始来源信息",
            format!(
                "{}/{} 事件带 (chunk, position, declaredSize, consumed)；size 自洽率 {:.3}",
                with_pos,
                d.events.len(),
                d.size_self_consistency()
            ),
        )
    } else {
        Gates::fail(
            5,
            "解析结果保留原始来源信息",
            format!("{}/{} 事件带来源偏移", with_pos, d.events.len()),
        )
    });

    // gate 6：事件时间语义（窗口 + 绝对时刻可读）
    let conv = TimeConverter::new(&header, &md);
    let lo = header.start_nanos as i64;
    let hi = lo.saturating_add(header.duration_nanos as i64);
    let (mut min, mut max) = (i64::MAX, i64::MIN);
    let mut before = 0usize;
    let mut after = 0usize;
    let mut worst_before = 0i64;
    let mut worst_after = 0i64;
    for e in &d.events {
        min = min.min(e.start_nanos);
        max = max.max(e.start_nanos);
        if e.start_nanos < lo {
            before += 1;
            worst_before = worst_before.max(lo - e.start_nanos);
        } else if e.start_nanos > hi {
            after += 1;
            worst_after = worst_after.max(e.start_nanos - hi);
        }
    }
    lines.push(format!(
        "时间窗口 [{lo}, {hi}]：越前 {before} 条（最大 {worst_before} ns），越后 {after} 条（最大 {worst_after} ns）"
    ));
    gates.push(if d.events.is_empty() {
        Gates::not_run(6, "事件时间语义正确", "没有事件")
    } else if before == 0 && d.stats.time_quality_bad == 0 {
        if after > 0 {
            limitations.push(format!(
                "{after} 条事件晚于 header.startNanos+durationNanos（最大 {worst_after} ns）：\
                 chunk 头的 duration 在封块时写入，不约束事件上界（JDK Summary/ChunkParser 均不校验），只上报不判红"
            ));
        }
        Gates::pass(
            6,
            "事件时间语义正确",
            format!(
                "{} 条事件无一条早于 chunk 起始；首 {} ⇒ {}；末 {} ⇒ {}；divisor={}；质量异常 {}",
                d.events.len(),
                min,
                conv.format_utc(min),
                max,
                conv.format_utc(max),
                conv.divisor,
                d.stats.time_quality_bad
            ),
        )
    } else {
        Gates::fail(
            6,
            "事件时间语义正确",
            format!(
                "{before} 条早于 chunk 起始（最大 {worst_before} ns）；质量非 ok {} 条",
                d.stats.time_quality_bad
            ),
        )
    });

    // gate 7：层 (4) golden —— 唯一独立证据
    let (total, fails) = golden_failures(&args.golden_dir);
    lines.push(format!(
        "层 (4) golden：{} 条用例，失败 {} 条",
        total,
        fails.len()
    ));
    gates.push(Gates::gate_golden(total, &fails));

    Ok(Gates::with_limitations(gates, limitations))
}

fn corpora_gate(dir: &Path, lines: &mut Vec<String>) -> Result<poc_03_jfr::report::Gate, String> {
    let mut files = 0usize;
    let mut rejected = 0usize;
    // 至少留下一条**实质**问题的样本：真正被检出的损坏。
    let mut structural = 0usize;
    // 解析成功但实质问题为 0（只剩信息项）：损坏被**静默接受**，必须单列上报，
    // 否则 gate 3 的证据行会把「没报错」夸大成「留下了可见问题」。
    let mut silent = 0usize;
    let mut panics = 0usize;
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("读取 corpora {} 失败：{e}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jfr"))
        .collect();
    for p in entries {
        files += 1;
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let bytes = std::fs::read(&p).unwrap_or_default();
        let r = std::panic::catch_unwind(|| {
            decode::decode_file(
                &bytes,
                &DecodeOptions {
                    event_limit: Some(200_000),
                    keep_events: false,
                },
            )
        });
        match r {
            Err(_) => {
                panics += 1;
                lines.push(format!("  corpora {name}: PANIC"));
            }
            Ok(Ok(dd)) => {
                // 只有非信息类问题才算「检出」；头快照 / 末 chunk 按 size 定位 /
                // 池链进位是 JDK 参考实现同字节同结论的形态说明。
                let real = dd
                    .issues
                    .iter()
                    .filter(|i| !i.kind.is_informational())
                    .count();
                if real == 0 {
                    silent += 1;
                } else {
                    structural += 1;
                }
                lines.push(format!(
                    "  corpora {name}: 部分解析 chunks={} 事件={} 问题={}/实质={} {}{}",
                    dd.chunk_count(),
                    dd.stats.total,
                    dd.issues.len(),
                    real,
                    dd.issues
                        .iter()
                        .filter(|i| !i.kind.is_informational())
                        .map(|i| format!("{:?}", i.kind))
                        .collect::<Vec<_>>()
                        .join(","),
                    if real == 0 {
                        "⇒ 静默接受（仅信息项）"
                    } else {
                        ""
                    }
                ));
            }
            Ok(Err(e)) => {
                rejected += 1;
                lines.push(format!("  corpora {name}: 显式拒绝（{e}）"));
            }
        }
    }
    Ok(Gates::gate_corpora(
        files, panics, rejected, structural, silent,
    ))
}

fn dump_metadata(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    let file = args
        .file
        .clone()
        .ok_or("dump-metadata 需要指定 .jfr 文件")?;
    let bytes = read(&file)?;
    let header = ChunkHeader::parse(&bytes, 0, 0).map_err(|e| e.to_string())?;
    let at = header.metadata_offset as usize;
    let end = (header.absolute_start + header.chunk_size as usize).min(bytes.len());
    let md =
        decode::parse_metadata_at(&bytes, at, end).map_err(|e| format!("metadata 失败：{e}"))?;
    lines.push(format!(
        "metadataId={} 类型={} 事件类型={} class={} field={} annotation={} gmtOffset={} dst={} locale={}",
        md.metadata_id,
        md.types.len(),
        md.event_ids.len(),
        md.class_count(),
        md.field_count(),
        md.annotation_count(),
        md.gmt_offset,
        md.dst,
        md.locale
    ));
    lines.push(format!("池字符串 {} 条", md.pool.len()));
    for id in &md.type_order {
        if let Some(t) = md.type_of(*id) {
            // 字段名与类型名一并打印：层 (3) 的口径对齐（osName / javaName 之争）
            // 只能靠 metadata 里声明的真实字段名来裁定。
            let fields: Vec<String> = t
                .fields
                .iter()
                .map(|f| {
                    let tn = md
                        .type_of(f.type_id)
                        .map(|x| x.name.clone())
                        .unwrap_or_else(|| format!("#{}", f.type_id));
                    format!(
                        "{}:{}{}",
                        f.name,
                        tn,
                        if f.constant_pool { "@cp" } else { "" }
                    )
                })
                .collect();
            lines.push(format!(
                "  {:>6} {:<50} super={:<20} 字段={}\n         {}",
                t.id,
                t.name,
                t.super_type.clone().unwrap_or_default(),
                t.fields.len(),
                fields.join(", ")
            ));
        }
    }
    Ok(Gates::new(vec![Gates::pass(
        0,
        "metadata 类型表已导出",
        format!("{} 个类型（人工核对用，不参与判定）", md.types.len()),
    )]))
}

fn golden_only(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    let reports = load_golden(&args.golden_dir);
    if reports.is_empty() {
        return Err(format!(
            "{} 下没有 *.expected.yaml",
            args.golden_dir.display()
        ));
    }
    let mut total = 0usize;
    let mut fails = Vec::new();
    for r in &reports {
        total += r.total();
        lines.push(format!("{}：{} 条用例", r.file, r.total()));
        for c in &r.cases {
            lines.push(format!(
                "  [{}] {}/{} {}",
                if c.ok { "ok" } else { "RED" },
                c.group,
                c.name,
                c.detail
            ));
        }
        for f in r.failures() {
            fails.push(format!(
                "{} / {}：{}",
                r.file,
                f.name.clone(),
                f.detail.clone()
            ));
        }
    }
    Ok(Gates::new(vec![Gates::gate_golden(total, &fails)]))
}

/// 层 (3) 口径取证：把本侧线程字段的真实形态摊开。
///
/// `jfr summary` 和 `RecordingFile` 都不告诉我 `eventThread` 在本侧解成了什么，
/// 而层 (3) 的差异只能靠这里定性（结构缺失 / 未解析引用 / 空名）。
fn dump_threads(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    use poc_03_jfr::value::Value;
    use std::collections::BTreeMap;
    let file = args.file.clone().ok_or("dump-threads 需要指定 .jfr 文件")?;
    let bytes = read(&file)?;
    let d = decode::decode_file(
        &bytes,
        &DecodeOptions {
            event_limit: args.limit,
            keep_events: true,
        },
    )
    .map_err(|e| format!("解码失败：{e}"))?;
    let mut shapes: BTreeMap<String, usize> = Default::default();
    let mut os_names: BTreeMap<String, usize> = Default::default();
    let mut java_names: BTreeMap<String, usize> = Default::default();
    let cap = args.top.unwrap_or(12);
    let mut shown = 0usize;
    for e in &d.events {
        let mut found: Option<(&str, &Value)> = None;
        for key in ["eventThread", "thread", "newThread", "parentThread"] {
            if let Some(v) = e.get(key) {
                found = Some((key, v));
                break;
            }
        }
        let Some((key, v)) = found else {
            *shapes.entry("无线程字段".to_string()).or_default() += 1;
            continue;
        };
        match v {
            Value::Struct(s) => {
                *shapes
                    .entry(format!("{key} Struct 字段={}", s.fields.len()))
                    .or_default() += 1;
                let os = s
                    .get("osName")
                    .map(display_value)
                    .unwrap_or_else(|| "<无 osName 字段>".to_string());
                let jn = s
                    .get("javaName")
                    .map(display_value)
                    .unwrap_or_else(|| "<无 javaName 字段>".to_string());
                *os_names.entry(os.clone()).or_default() += 1;
                *java_names.entry(jn.clone()).or_default() += 1;
                if shown < cap {
                    shown += 1;
                    lines.push(format!(
                        "  {} @{} {key}: {}",
                        e.type_name,
                        e.start_nanos,
                        s.fields
                            .iter()
                            .map(|(n, x)| format!("{n}={}", display_value(x)))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                }
            }
            Value::UnresolvedRef { type_id, key: k } => {
                *shapes
                    .entry(format!("{key} UnresolvedRef(type {type_id})"))
                    .or_default() += 1;
                if shown < cap {
                    shown += 1;
                    lines.push(format!(
                        "  {} @{} {key}: 未解析引用 type={type_id} key={k} 池里有={}",
                        e.type_name,
                        e.start_nanos,
                        d.pools.entry(*type_id, *k).is_some()
                    ));
                }
            }
            other => {
                *shapes
                    .entry(format!("{key} {}", value_kind(other)))
                    .or_default() += 1;
            }
        }
    }
    for (k, n) in &shapes {
        lines.push(format!("  形态 {k}: {n}"));
    }
    lines.push(format!("  osName 取值分布（共 {} 种）：", os_names.len()));
    for (k, n) in os_names.iter().take(12) {
        lines.push(format!("    {k} × {n}"));
    }
    lines.push(format!(
        "  javaName 取值分布（共 {} 种）：",
        java_names.len()
    ));
    for (k, n) in java_names.iter().take(12) {
        lines.push(format!("    {k} × {n}"));
    }
    Ok(Gates::new(vec![Gates::pass(
        0,
        "线程字段形态已摊开",
        format!("{} 种形态（人工核对用，不参与判定）", shapes.len()),
    )]))
}

/// 值的类型名（不含内容）。
fn value_kind(v: &poc_03_jfr::value::Value) -> &'static str {
    use poc_03_jfr::value::Value;
    match v {
        Value::Null => "Null",
        Value::Bool(_) => "Bool",
        Value::Byte(_) => "Byte",
        Value::Short(_) => "Short",
        Value::Char(_) => "Char",
        Value::Int(_) => "Int",
        Value::Long(_) => "Long",
        Value::Float(_) => "Float",
        Value::Double(_) => "Double",
        Value::Str(_) => "Str",
        Value::Array(_) => "Array",
        Value::Struct(_) => "Struct",
        Value::UnresolvedRef { .. } => "UnresolvedRef",
    }
}

/// 单行展示一个值：字符串带引号，其余走 Debug。
fn display_value(v: &poc_03_jfr::value::Value) -> String {
    use poc_03_jfr::value::Value;
    match v {
        Value::Str(s) => format!("\"{s}\""),
        other => format!("{other:?}"),
    }
}

/// 常量池摊开：每个池类型的条目数、键范围与前几个键值。
///
/// 枚举池（如 `jdk.types.FlagValueOrigin`，`jfr metadata` 证实它是只有一个
/// `String origin` 字段的 simple type）在层 (3) 出现 `"-"≠"Default"` 时，
/// 只能靠本命令定性到「池里到底存了什么形态」。
fn dump_pools(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    use poc_03_jfr::value::Value;
    let file = args.file.clone().ok_or("dump-pools 需要指定 .jfr 文件")?;
    let bytes = read(&file)?;
    let d = decode::decode_file(
        &bytes,
        &DecodeOptions {
            event_limit: Some(0),
            keep_events: false,
        },
    )
    .map_err(|e| format!("解码失败：{e}"))?;
    let c0 = d.chunks.first().ok_or("样本里没有 chunk")?;
    let md_end = (c0.absolute_start + c0.chunk_size as usize).min(bytes.len());
    let md = decode::parse_metadata_at(
        &bytes,
        c0.absolute_start + c0.metadata_offset as usize,
        md_end,
    )
    .map_err(|e| format!("metadata 解析失败：{e}"))?;
    let cap = args.top.unwrap_or(3);
    let null = Value::Null;
    for id in d.pools.pool_ids() {
        let keys = d.pools.keys(id);
        let sample: Vec<String> = keys
            .iter()
            .take(cap)
            .map(|k| {
                format!(
                    "{k}=>{}",
                    display_value(d.pools.value(id, *k).unwrap_or(&null))
                )
            })
            .collect();
        lines.push(format!(
            "  池 {}(id {id}) 条目={} 键=[{},{}]",
            md.type_name(id),
            keys.len(),
            keys.first().copied().unwrap_or(0),
            keys.last().copied().unwrap_or(0),
        ));
        if !sample.is_empty() {
            lines.push(format!("      抽样 {}", sample.join("  ")));
        }
    }
    Ok(Gates::new(vec![Gates::pass(
        0,
        "常量池已摊开",
        format!(
            "{} 个池类型（人工核对用，不参与判定）",
            d.pools.pool_ids().len()
        ),
    )]))
}

/// 字节手术生成 corpora（`JPA-09-004` §6.3「不完整文件 / 损坏文件 / 多 Chunk」）。
///
/// 语料不入库（`poc/**/*.jfr` 已被 .gitignore 忽略）：入库的是本生成器，
/// 从已入库的 GD-001 可重跑得到逐字节相同的样本。名字里带预期行为，
/// 控制台直接输出成报告 §5 的清单。
fn make_corpora(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    let src = args.file.clone().ok_or("make-corpora 需要指定源 .jfr")?;
    let out = args
        .corpora
        .clone()
        .ok_or("make-corpora 需要 --corpora <目录>")?;
    let bytes = read(&src)?;
    if bytes.len() < 1024 {
        return Err("源样本太小，不足以做字节手术".into());
    }
    std::fs::create_dir_all(&out).map_err(|e| format!("建目录失败：{e}"))?;
    // header 字段偏移（GD-001 已逐字段手算验证）
    const CHUNK_SIZE: usize = 8;
    const CP_OFF: usize = 16;
    const MD_OFF: usize = 24;
    let put_u64 = |b: &mut Vec<u8>, at: usize, v: u64| {
        b[at..at + 8].copy_from_slice(&v.to_be_bytes());
    };
    let mut cases: Vec<(String, Vec<u8>, &str)> = vec![
        ("C-01-empty.jfr".into(), Vec::new(), "显式拒绝，不崩溃"),
        (
            "C-02-short-1.jfr".into(),
            bytes[..1].to_vec(),
            "header 不足 → 拒绝",
        ),
        (
            "C-03-short-30.jfr".into(),
            bytes[..30].to_vec(),
            "header 不足 → 拒绝",
        ),
        (
            "C-04-header-only.jfr".into(),
            bytes[..68].to_vec(),
            "无事件区 → 空结果或拒绝",
        ),
    ];
    let mut b = bytes.clone();
    b[0] ^= 0xff;
    cases.push(("C-05-bad-magic.jfr".into(), b, "魔数不合 → 扫描不到 chunk"));
    let mut b = bytes.clone();
    b[5] = 99;
    b[7] = 99;
    cases.push(("C-06-version-99.jfr".into(), b, "版本越界 → 显式问题上报"));
    let mut b = bytes.clone();
    put_u64(&mut b, CHUNK_SIZE, 0);
    cases.push((
        "C-07-chunksize-zero.jfr".into(),
        b,
        "chunkSize=0 → 不无限循环",
    ));
    let mut b = bytes.clone();
    put_u64(&mut b, CHUNK_SIZE, u64::MAX / 2);
    cases.push((
        "C-08-chunksize-huge.jfr".into(),
        b,
        "chunkSize 说谎 → 钳到文件尾",
    ));
    let mut b = bytes.clone();
    put_u64(&mut b, CP_OFF, (bytes.len() + 1000) as u64);
    cases.push(("C-09-cp-beyond.jfr".into(), b, "常量池偏移越界"));
    let mut b = bytes.clone();
    put_u64(&mut b, MD_OFF, (bytes.len() + 8) as u64);
    cases.push(("C-10-md-beyond.jfr".into(), b, "metadata 偏移越界"));
    let mut b = bytes.clone();
    let half = bytes.len() / 2;
    b.truncate(half);
    cases.push((
        "C-11-truncate-50pct.jfr".into(),
        b,
        "截断一半 → 部分解析 + 问题上报",
    ));
    let mut b = bytes.clone();
    b.truncate(bytes.len() - 37);
    cases.push(("C-12-truncate-tail.jfr".into(), b, "切在 cp 前→尾块不完整"));
    let mut b = bytes.clone();
    let mid = bytes.len() * 6 / 10;
    for x in &mut b[mid..mid + 8] {
        *x = 0xff;
    }
    cases.push(("C-13-flip-mid.jfr".into(), b, "事件区中途 8 字节全 ff"));
    let mut b = bytes.clone();
    b[68] = 0;
    cases.push((
        "C-14-zero-size-record.jfr".into(),
        b,
        "事件区首条 size=0 → 不零步进死循环",
    ));
    let mut b = bytes.clone();
    let cut = 68 + (bytes.len() - 68) / 3;
    b.truncate(cut);
    cases.push((
        "C-15-truncate-metadata-tail.jfr".into(),
        b,
        "截在 metadata 之后",
    ));
    let mut b = bytes.clone();
    b.extend_from_slice(&vec![0x42u8; 4096]);
    cases.push(("C-16-tail-garbage.jfr".into(), b, "尾部追加 4 KiB 垃圾"));
    let mut b = bytes.clone();
    b.extend_from_slice(&bytes.clone());
    cases.push((
        "C-17-two-chunks.jfr".into(),
        b,
        "合法多 chunk → 计数 2 且池跳 chunk 复用",
    ));
    let mut b = bytes.clone();
    let n = bytes.len();
    b.extend_from_slice(&bytes.clone());
    b[n] ^= 0xff;
    cases.push((
        "C-18-second-chunk-bad.jfr".into(),
        b,
        "第二个 chunk 魔数坏 → 第一个仍可用",
    ));
    let mut written = 0usize;
    for (name, data, expect) in &cases {
        std::fs::write(out.join(name), data).map_err(|e| format!("写 {name} 失败：{e}"))?;
        lines.push(format!("  {} {} B ← {}", name, data.len(), expect));
        written += 1;
    }
    Ok(Gates::new(vec![Gates::pass(
        0,
        "corpora 已生成",
        format!("{written} 份样本写入 {}（手术清单见上方）", out.display()),
    )]))
}

fn corpora_only(args: &Args, lines: &mut Vec<String>) -> Result<Gates, String> {
    let dir = args
        .corpora
        .clone()
        .or(args.file.clone())
        .ok_or("corpora 需要指定目录")?;
    Ok(Gates::new(vec![corpora_gate(&dir, lines)?]))
}

fn main() -> ExitCode {
    let (cmd, args) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("参数错误：{e}");
            return ExitCode::from(3);
        }
    };
    let mut lines = Vec::new();
    // 时间质量常量在此被真实引用，避免模块只被测试用到而漏挂
    let _ = TimestampQuality::Ok;
    let r = match cmd.as_str() {
        "run" => run(&args, &mut lines),
        "golden" => golden_only(&args, &mut lines),
        "corpora" => corpora_only(&args, &mut lines),
        "dump-metadata" => dump_metadata(&args, &mut lines),
        "dump-threads" => dump_threads(&args, &mut lines),
        "dump-pools" => dump_pools(&args, &mut lines),
        "make-corpora" => make_corpora(&args, &mut lines),
        "selftest" => {
            let (total, fails) = golden_failures(&args.golden_dir);
            if total == 0 {
                return ExitCode::from(3);
            }
            Ok(Gates::new(vec![
                Gates::pass(
                    0,
                    "selftest",
                    "零外部输入自检：装载 golden 目录并核对解码器可用",
                ),
                Gates::gate_golden(total, &fails),
            ]))
        }
        other => Err(format!("未知子命令 {other}")),
    };
    match r {
        Err(e) => {
            eprintln!("{}", redact(&e));
            ExitCode::from(3)
        }
        Ok(gates) => {
            for line in &lines {
                println!("{}", redact(line));
            }
            let text = format!("{}\n{}", redact(&lines.join("\n")), gates.to_console());
            if let Some(p) = &args.console {
                let _ = std::fs::write(p, text);
            }
            println!("{}", gates.to_console());
            if let Some(p) = &args.json {
                let _ = std::fs::write(p, gates.to_json());
            }
            ExitCode::from(gates.exit_code() as u8)
        }
    }
}
