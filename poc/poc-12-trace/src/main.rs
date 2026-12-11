//! POC-12 主流程：读夹具 → 两编码解码 → 六策略 + 五条件判定 → 打判定表。
//!
//! 退出码沿用门禁语义：0=PASS、2=PASS_WITH_LIMITATIONS（算通过但须登记限制）、1=FAIL。

use poc_12_trace::correlate::{self, DecodeFacts};
use poc_12_trace::evidence::{self, Evidence};
use poc_12_trace::groundtruth;
use poc_12_trace::otlp;
use poc_12_trace::report;
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = args
        .iter()
        .position(|a| a == "--fixtures")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(poc_12_trace::fixtures_dir);
    if args.iter().any(|a| a == "selftest") {
        let r = run_selftest(arg_path(&args, "--console"));
        if let Err(e) = r {
            eprintln!("POC-12 构造面自测判红：{e}");
            std::process::exit(1);
        }
        eprintln!("POC-12 构造面自测全绿");
        return;
    }
    let console = arg_path(&args, "--console");
    if let Err(e) = run(&dir, console) {
        eprintln!("POC-12 运行失败：{e}");
        std::process::exit(1);
    }
}

/// `selftest` 子命令：不读夹具，只跑构造面反证表（门禁 25b 步）。
///
/// `--console` 让判定表原件与门禁步骤日志同源（同 22/23/24 步的口径）：
/// 先落表再判红，失败时原件仍得留下现场。
fn run_selftest(console: Option<PathBuf>) -> Result<(), String> {
    let checks = poc_12_trace::selftest::run();
    let text = poc_12_trace::selftest::render(&checks);
    println!("{text}");
    if let Some(c) = console {
        std::fs::write(&c, &text).map_err(|e| format!("写 console 失败 {}: {e}", c.display()))?;
    }
    let bad = checks.iter().filter(|c| !c.ok).count();
    if bad > 0 {
        return Err(format!("构造面自测 {} 条未过", bad));
    }
    Ok(())
}

fn arg_path(args: &[String], flag: &str) -> Option<PathBuf> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
}

fn run(dir: &Path, console: Option<PathBuf>) -> Result<(), String> {
    let inputs = poc_12_trace::Inputs::load(dir)?;

    // ── 1. 三种编码（JSON / 数值枚举 JSON / Protobuf）各自解码 ──
    let json = otlp::decode_json(&inputs.json).map_err(|e| format!("otlp-trace.json: {e}"))?;
    let numeric =
        otlp::decode_json(&inputs.numeric).map_err(|e| format!("otlp-trace-numeric.json: {e}"))?;
    let pb = otlp::decode_protobuf(&inputs.pb).map_err(|e| format!("otlp-trace.pb: {e}"))?;
    let pb_unknown = otlp::decode_protobuf(&inputs.pb_unknown)
        .map_err(|e| format!("otlp-trace-unknown.pb: {e}"))?;
    let flat = |v: &[otlp::ExportTrace]| -> Vec<otlp::Span> {
        v.iter()
            .flat_map(|e| e.scopes.iter().flat_map(|s| s.spans.clone()))
            .collect()
    };
    let spans_json = flat(&json);
    let spans_numeric = flat(&numeric);
    let spans_pb = flat(&pb);
    let spans_pb_unknown = flat(&pb_unknown);

    // 负样本件：允许逐条拒绝，但必须报出拒绝原因，不得静默吞掉
    let (neg_traces, rejects) = otlp::decode_json_lenient(&inputs.negative);
    let spans_neg = flat(&neg_traces);

    // 畸形 Protobuf：截断 / 超长 length / 非法 wire type 都必须返回错误而不是 panic
    let mut malformed = Vec::new();
    for (name, bytes) in [
        ("截断尾字节", inputs.pb[..inputs.pb.len() / 2].to_vec()),
        ("length 越界", vec![0x0a, 0xff, 0xff, 0xff, 0x7f, 0x01]),
        ("非法 wire type 6", vec![0x0e, 0x01]),
        ("零长度 tag", vec![0x00]),
    ] {
        let r = std::panic::catch_unwind(|| otlp::decode_protobuf(&bytes));
        match r {
            Err(_) => malformed.push(format!("{name}: PANIC（不可接受）")),
            Ok(Err(e)) => malformed.push(format!("{name}: Err({e})")),
            Ok(Ok(v)) => malformed.push(format!(
                "{name}: Ok({} 条)",
                v.iter().map(|x| x.span_count()).sum::<usize>()
            )),
        }
    }

    let gt = groundtruth::parse(&inputs.groundtruth)?;

    // ── 2. 证据解析 ──
    let offset = evidence::tz_offset_from_gclog(&inputs.gclog);
    let mut jfr_events = Vec::new();
    for (_kind, text) in &inputs.jfr {
        jfr_events.extend(evidence::parse_jfr(text));
    }
    let rebased = offset
        .map(|o| evidence::rebase_jfr(&mut jfr_events, o))
        .unwrap_or(false);
    let dumps = inputs
        .dumps
        .iter()
        .map(|(label, text)| {
            evidence::parse_dump(label.strip_suffix(".txt").unwrap_or(label), text)
        })
        .collect();
    let gc = evidence::parse_gclog(&inputs.gclog);
    let ev = Evidence {
        jfr: jfr_events,
        dumps,
        gc: gc.clone(),
        jfr_rebased: rebased,
    };

    // ── 3. 解码面事实 ──
    let mut df = DecodeFacts {
        arm_json: spans_json.len(),
        arm_numeric: spans_numeric.len(),
        arm_pb: spans_pb.len(),
        arm_pb_unknown: spans_pb_unknown.len(),
        arm_negative: spans_neg.len(),
        ..Default::default()
    };
    let keys = |v: &[otlp::Span]| -> std::collections::BTreeSet<String> {
        v.iter()
            .map(|s| format!("{}:{}", s.trace_hex(), s.span_hex()))
            .collect()
    };
    df.pb_span_bytes_agree = keys(&spans_json) == keys(&spans_pb);
    df.json_pb_trace_ids_agree = spans_json
        .iter()
        .map(|s| s.trace_hex())
        .collect::<std::collections::BTreeSet<_>>()
        == spans_pb
            .iter()
            .map(|s| s.trace_hex())
            .collect::<std::collections::BTreeSet<_>>();
    df.unknown_fields_json = json.iter().map(|e| e.unknown_total()).sum();
    df.unknown_fields_pb = pb_unknown.iter().map(|e| e.unknown_total()).sum();
    df.unknown_fields_pb_span_only = spans_pb_unknown.iter().map(|s| s.unknown_field_count).sum();
    df.unknown_fields_negative = neg_traces.iter().map(|e| e.unknown_total()).sum();
    df.unsupported_values = spans_json
        .iter()
        .map(|s| s.unsupported_value_count)
        .sum::<usize>()
        + spans_pb
            .iter()
            .map(|s| s.unsupported_value_count)
            .sum::<usize>();
    df.reject_reasons = rejects
        .iter()
        .map(|r| format!("#{} {}", r.index, r.reason))
        .collect();
    df.malformed_pb_errors = malformed;

    // 三种编码必须给同一批 Span：不一致就说明某个编码路径有偏，后面的关联结论全部不可信
    if !(df.arm_json == df.arm_numeric && df.arm_json == df.arm_pb && df.pb_span_bytes_agree) {
        return Err(format!(
            "三编码 Span 集不一致：json={} numeric={} pb={} 集合一致={}",
            df.arm_json, df.arm_numeric, df.arm_pb, df.pb_span_bytes_agree
        ));
    }
    if df.arm_json != gt.exported_span_count {
        return Err(format!(
            "解码 Span 数 {} ≠ 应用自述导出数 {}",
            df.arm_json, gt.exported_span_count
        ));
    }

    // ── 4. 关联判定 ──
    let out = correlate::evaluate(spans_json.clone(), spans_pb.clone(), &gt, &ev, df);
    let ctx = report::Ctx {
        gt: &gt,
        ev: &ev,
        meta: &inputs.meta,
    };
    // 时间轴不可用是硬失败：所有窗口关联会集体退化成「全部未归属」，
    // 那种情况下表的 0 是测量失效而不是结论。
    if !rebased {
        return Err(format!(
            "JFR 时间轴不可用（GC log 时区偏移={offset:?}）：拒绝在时间轴未对齐时输出关联结论"
        ));
    }
    let text = report::render(&out, &ctx);
    println!("{text}");
    if let Some(c) = console {
        std::fs::create_dir_all(c.parent().unwrap_or(std::path::Path::new(".")))
            .map_err(|e| format!("建目录失败 {}: {e}", c.display()))?;
        std::fs::write(&c, &text).map_err(|e| format!("写 console 失败 {}: {e}", c.display()))?;
    }

    let mis: usize = out.strategies.iter().map(|s| s.misattributed).sum();
    let cond_fail = out.conditions.iter().filter(|c| !c.pass).count();
    let verdict = report::verdict_of(&out, &ctx);
    let limits = report::limitations(&out, &ctx);
    if mis > 0 || cond_fail > 0 {
        eprintln!("POC-12 判红：误归属 {mis} 条，未达条件 {cond_fail} 条");
        std::process::exit(1);
    }
    if verdict == "PASS_WITH_LIMITATIONS" {
        eprintln!(
            "POC-12 PASS_WITH_LIMITATIONS：{} 条限制须逐条进报告与风险表",
            limits.len()
        );
        std::process::exit(2);
    }
    eprintln!("POC-12 PASS");
    Ok(())
}
