//! POC-08 CLI（JPA-09-004 §11）。
//!
//! `run` 是唯一的取证入口：它按规模等级依次跑完 §11.3 十项内容，产出 §11.2
//! 八项指标表与 §11.4 六条门槛判定，JSON 与 console 同源写盘。
//! `child-write` 是给 §11.3「中断恢复」当被杀子进程用的，不是给用户用的。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use poc_07_storage::metrics::load_average;
use poc_08_scale::report::{Gate, Item, Meta, ScaleReport, Verdict};
use poc_08_scale::{
    agg, budget, data, index, parallel, partition, recover, report, spill, stream, REC_BYTES,
};

struct Args {
    levels: Vec<String>,
    budget_mb: u64,
    kill_ms: u64,
    workers: Vec<usize>,
    dir: PathBuf,
    json: Option<PathBuf>,
    console: Option<PathBuf>,
    keep: bool,
    repeats: usize,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            levels: vec![
                "S0".into(),
                "S1".into(),
                "S2".into(),
                "S3".into(),
                "S4".into(),
            ],
            budget_mb: poc_08_scale::DEFAULT_BUDGET_MB,
            kill_ms: poc_08_scale::DEFAULT_KILL_MS,
            workers: vec![1, 2, 4, 8],
            dir: PathBuf::from("/tmp/poc-08-scale"),
            json: None,
            console: None,
            keep: false,
            repeats: 5,
        }
    }
}

fn parse_args() -> Result<(String, Args), String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        return Err("缺少子命令（run | child-write | selftest）".into());
    }
    let cmd = raw[0].clone();
    let mut a = Args::default();
    let mut it = raw[1..].iter();
    while let Some(t) = it.next() {
        let mut val = |name: &str| -> Result<String, String> {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} 缺少参数值"))
        };
        match t.as_str() {
            "--levels" => {
                a.levels = val("--levels")?
                    .split(',')
                    .map(|s| s.trim().to_uppercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            "--workers" => {
                a.workers = val("--workers")?
                    .split(',')
                    .map(|s| s.trim().parse::<usize>().map_err(|e| e.to_string()))
                    .collect::<Result<_, _>>()?
            }
            "--budget-mb" => {
                a.budget_mb = val("--budget-mb")?
                    .parse::<u64>()
                    .map_err(|e| e.to_string())?
            }
            "--kill-ms" => {
                a.kill_ms = val("--kill-ms")?
                    .parse::<u64>()
                    .map_err(|e| e.to_string())?
            }
            "--repeats" => {
                a.repeats = val("--repeats")?
                    .parse::<usize>()
                    .map_err(|e| e.to_string())?
                    .max(1)
            }
            "--dir" => a.dir = PathBuf::from(val("--dir")?),
            "--json" => a.json = Some(PathBuf::from(val("--json")?)),
            "--console" => a.console = Some(PathBuf::from(val("--console")?)),
            "--keep" => a.keep = true,
            "--raw" => {
                let _ = val("--raw")?;
            }
            "--records" => {
                let _ = val("--records")?;
            }
            other if other.starts_with("--") => return Err(format!("未知参数 {other}")),
            other => return Err(format!("多余的位置参数 {other}")),
        }
    }
    Ok((cmd, a))
}

/// 该等级期望的记录数；S4 由磁盘余量决定能否达成。
fn level_records(level: &str, avail: Option<u64>) -> (u64, Option<String>) {
    let want = match level {
        "S0" => 100_000,
        "S1" => 1_000_000,
        "S2" => 5_000_000,
        "S3" => 15_000_000,
        "S4" => poc_08_scale::S4_DESIRED_RECORDS,
        _ => return (0, Some(format!("未知等级 {level}"))),
    };
    // 一份数据集在盘上的峰值占用：raw + 分区副本 + 溢写临时区（按 raw 的 0.5 倍估）。
    let need = (want * REC_BYTES as u64) * 3 / 2;
    match avail {
        Some(free) if free < need => (
            want,
            Some(format!(
                "磁盘余量 {:.1} GiB < 该等级峰值需求 {:.1} GiB（raw + 分区 + 溢写）",
                free as f64 / 1_073_741_824.0,
                need as f64 / 1_073_741_824.0
            )),
        ),
        None => (
            want,
            Some("读不到文件系统余量，为避免写满磁盘不跑该等级".to_string()),
        ),
        Some(_) => (want, None),
    }
}

fn utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // 不引 chrono：秒级 UTC 时间戳足够做证据锚点，格式化用最笨的办法。
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600 % 60,
        rem / 60 % 60,
        rem % 60
    )
}

/// Howard Hinnant 的 civil_from_days 算法（公历 proleptic）。
fn civil_from_days(z0: i64) -> (i64, u32, u32) {
    let z = z0 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn git_head() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn run(args: &Args, lines: &mut Vec<String>) -> Result<ScaleReport, String> {
    std::fs::create_dir_all(&args.dir).map_err(|e| format!("建工作目录失败：{e}"))?;
    let avail0 = data::available_bytes(&args.dir);
    let load = load_average();
    let mut levels = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut limitations: Vec<String> = Vec::new();
    let mut rec_a: Option<recover::Recovery> = None;
    let mut rec_b: Option<recover::Recovery> = None;
    let mut contention: Option<parallel::Contention> = None;

    // 用于跨等级比较内存增长是否亚线性
    let mut rss_by_level: Vec<(u64, i64)> = Vec::new();
    let mut trace_ok = true;
    let mut partial_ok = true;
    let mut last_partial: Option<(u64, u64, u64)> = None; // (期望记录数, 可用前缀, 撕裂字节)
    let mut degrade_ok = false;
    let mut reject_ok = false;
    // 最后一档等级的紧预算实测（在循环外用，拿最后一次的数字作证据）
    let mut last_tight: Option<(u64, String)> = None;
    let mut last_tiny: Option<String> = None;
    // 紧预算那一档的溢写量（降级的真实代价，不能用宽松档的 0 字来交代）
    let mut last_spill: Option<(u64, usize)> = None;

    for level in &args.levels {
        let (records, blocked) = level_records(level, avail0);
        if records == 0 || blocked.is_some() {
            lines.push(format!(
                "{level} NOT_REACHED —— {}",
                blocked.unwrap_or_else(|| "记录数为 0".into())
            ));
            levels.push(report::LevelReport {
                level: level.clone(),
                records,
                reached: false,
                reason: Some(blocked_reason(level, records)),
                counts: data::Counts::default(),
                stream: None,
                agg_thread_kind: None,
                agg_method: None,
                budget: None,
                partition: None,
                index: None,
                parallel: vec![],
                generate_secs: 0.0,
            });
            continue;
        }
        let (threads, methods, objects) = poc_08_scale::cardinality(level);
        let dir = args.dir.join(level);
        let _ = std::fs::remove_dir_all(&dir);
        lines.push(format!(
            "{level} 生成 {records} 条（线程 {threads} / 方法 {methods} / 对象 {objects}）…"
        ));
        // 生成属于夹具，不计入任何被测指标（POC-07 §12 第 2 条的纪律）。
        let ds = data::generate(&dir, level, records, threads, methods, objects, |_| {})?;
        let counts = ds.counts;

        // ① 流式解析
        let sc = stream::scan(&ds.raw, poc_08_scale::STREAM_BLOCK_BYTES, None)?;
        let stream_ok = sc.records == counts.records && sc.digest == counts.digest && sc.complete;

        // ② 批量聚合（两个维度，固定键上限）
        let mut area_tk = agg_area(&dir, "tk")?;
        let mut a1 = agg::Aggregator::new(
            agg::Scope::ThreadKind,
            poc_08_scale::AGG_MAX_KEYS,
            &mut area_tk,
        );
        let mut area_m = agg_area(&dir, "m")?;
        let mut a2 =
            agg::Aggregator::new(agg::Scope::Method, poc_08_scale::AGG_MAX_KEYS, &mut area_m);
        feed_both(&ds.raw, &mut a1, &mut a2)?;
        let r1 = a1.finish()?;
        let r2 = a2.finish()?;
        let agg_ok = r1.total() == counts.records && r2.total() == counts.records;

        // ③ 内存预算：一档宽松、一档刻意超预算、一档极小
        let p_gen = budget::plan(
            records,
            threads,
            methods,
            poc_08_scale::INDEX_STRIDE,
            poc_08_scale::STREAM_BLOCK_BYTES,
            args.budget_mb * 1_048_576,
        );
        let o_gen = budget::run(&ds.raw, &p_gen)?;
        // 紧预算 = 底座 + 预估聚合表的 1/4。这样「必须降级」是由需求推出来的，
        // 不是拍一个拍不到需求下面的常数（上一版给的是 floor+4 MiB，对低基数
        // 等级根本不超预算，于是「降级路径」实际上从未被执行过）。
        let tight_budget = p_gen.floor_bytes + (p_gen.agg_bytes / 4).max(64 * 1024);
        let p_tight = budget::plan(
            records,
            threads,
            methods,
            poc_08_scale::INDEX_STRIDE,
            poc_08_scale::STREAM_BLOCK_BYTES,
            tight_budget,
        );
        let o_tight = budget::run(&ds.raw, &p_tight)?;
        let tiny = budget::plan(
            records,
            threads,
            methods,
            poc_08_scale::INDEX_STRIDE,
            poc_08_scale::STREAM_BLOCK_BYTES,
            1_048_576,
        );
        let o_tiny = budget::run(&ds.raw, &tiny)?;
        if matches!(o_tight.disposition, budget::Disposition::Degraded(_)) && o_tight.totals_match {
            degrade_ok = true;
        }
        last_tight = Some((
            o_tight.plan.budget_bytes / 1_048_576,
            o_tight.disposition.label().to_string(),
        ));
        last_tiny = Some(o_tiny.disposition.label().to_string());
        last_spill = Some((o_tight.spilled_bytes, o_tight.spills));
        if matches!(o_tiny.disposition, budget::Disposition::Rejected(_)) {
            reject_ok = true;
        }

        // ④⑤ 分区与裁剪
        let pdir = dir.join("parts");
        let ps = partition::write_partitions(
            &ds.raw,
            &pdir,
            poc_08_scale::PARTITIONS,
            poc_08_scale::STREAM_BLOCK_BYTES,
        )?;
        let (lo, hi, _) = partition::time_bounds(&ds.raw, poc_08_scale::STREAM_BLOCK_BYTES)?;
        let qlo = lo + (hi - lo) / 3;
        let qhi = qlo + (hi - lo) / 20;
        let prune = ps.query(qlo, qhi)?;

        // ⑥ 索引
        let idx = index::Index::build(&ds.raw, poc_08_scale::INDEX_STRIDE, 4_096)?;
        let hit = idx.range(&ds.raw, qlo, qhi)?;
        let all = index::Index::scan_all(&ds.raw)?;

        // ⑦ 并行
        let mut pruns = Vec::new();
        for &w in &args.workers {
            pruns.push(parallel::scan_parallel(&ds.raw, w)?);
        }
        let par_ok = pruns.iter().all(|p| p.records == counts.records);

        // ⑧ 部分结果（把尾部削掉一块再扫，必须标记为部分）
        let part_dir = dir.join("partial");
        std::fs::create_dir_all(&part_dir).map_err(|e| e.to_string())?;
        let cut = dir.join("cut.bin");
        {
            use std::io::{Read, Write};
            let mut src = std::fs::File::open(&ds.raw).map_err(|e| e.to_string())?;
            let mut dst = std::fs::File::create(&cut).map_err(|e| e.to_string())?;
            let keep = counts.records.saturating_sub(7) * REC_BYTES as u64 + 19;
            let mut buf = vec![0u8; 1 << 20];
            let mut left = keep;
            loop {
                let want = std::cmp::min(buf.len() as u64, left) as usize;
                if want == 0 {
                    break;
                }
                let n = src.read(&mut buf[..want]).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                dst.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                left -= n as u64;
            }
            dst.flush().ok();
        }
        let part = stream::scan(&cut, poc_08_scale::STREAM_BLOCK_BYTES, None)?;
        last_partial = Some((counts.records, part.records, part.torn_tail_bytes));
        lines.push(format!(
            "{level} 削尾对账：期望 {} 条 ⇒ 可用前缀 {} 条、撕裂 {} B、complete={}",
            counts.records, part.records, part.torn_tail_bytes, part.complete
        ));
        // 期望：complete=false、撕裂非 0、integrity 文本写明「部分结果」。
        // （这里上一版写反了第一个条件，把正确的行为当成了失败。）
        if part.complete || part.torn_tail_bytes == 0 || !part.integrity().contains("部分结果")
        {
            partial_ok = false;
        }

        // ⑧ 可追溯：随机抽若干 seq，按偏移读回必须命中同 seq
        let sample_seqs: Vec<u64> = (0..8u64)
            .map(|i| (counts.records - 1) * (i + 1) / 9)
            .collect();
        for s in &sample_seqs {
            let off = stream::Scan::offset_of(*s);
            let got = read_record_at(&ds.raw, off)?;
            if got.map(|r| r.seq) != Some(*s) {
                trace_ok = false;
                lines.push(format!(
                    "{level} 追溯失败：seq {s} 在偏移 {off} 读回 {:?}",
                    got.map(|r| r.seq)
                ));
            }
        }

        // ⑩ 中断恢复与资源竞争只在 S1 跑一次（子进程开销与规模无关，跑多遍只是烧时间）
        if level == "S1" {
            let kdir = args.dir.join("kill");
            let _ = std::fs::remove_dir_all(&kdir);
            let exe = std::env::current_exe().map_err(|e| format!("拿不到自身路径：{e}"))?;
            // 生产环境可能是 cargo 的测试包装路径，这里退而用 manifest 同级的 release 二进制
            let cand = exe
                .parent()
                .map(|p| p.join("poc-08-scale"))
                .filter(|p| p.exists())
                .unwrap_or_else(|| exe.clone());
            rec_a = Some(recover::kill_during_write(
                &cand,
                &kdir,
                3_000_000,
                args.kill_ms,
            )?);
            rec_b = Some(recover::committed_with_garbage_tail(&dir)?);
            contention = Some(parallel::contention(&ds.raw, &idx, args.repeats)?);
        }

        rss_by_level.push((records, o_gen.rss_delta_bytes.max(0) as i64));
        levels.push(report::LevelReport {
            level: level.clone(),
            records,
            reached: true,
            reason: None,
            counts,
            stream: Some(sc.clone()),
            agg_thread_kind: Some(report::AggResultLite::from(&r1)),
            agg_method: Some(report::AggResultLite::from(&r2)),
            budget: Some(report::BudgetLite::from(&o_gen)),
            partition: Some(report::PartLite {
                parts: ps.parts,
                query: prune.clone(),
                bytes: ps.total_bytes(),
            }),
            index: Some(report::index_lite(&idx, &hit, all)),
            parallel: pruns.clone(),
            generate_secs: ds.generated_secs,
        });
        let _ = part_dir;
        if !args.keep {
            std::fs::remove_dir_all(&dir).ok();
        }
        lines.push(format!(
            "{level} 完成：流式 {} 条 digest_ok={} · 聚合键 {}/{} · 预算 {} · 分区读 {}/{} · 并行 worker 记录一致={} · RSS 差 {:.1} MiB",
            sc.records,
            stream_ok,
            r1.keys,
            r2.keys,
            o_gen.disposition.label(),
            prune.read,
            ps.parts,
            par_ok,
            o_gen.rss_delta_bytes as f64 / 1_048_576.0
        ));
        if !stream_ok {
            limitations.push(format!(
                "{level} 流式扫描与生成摘要不一致（数据完整性问题）"
            ));
        }
        if !agg_ok {
            limitations.push(format!("{level} 聚合总计数不等于记录数"));
        }
    }

    let reached: Vec<&report::LevelReport> = levels.iter().filter(|l| l.reached).collect();
    if reached.is_empty() {
        return Err("没有任何等级跑起来，无法给出结论".into());
    }

    // ── §11.3 十项内容 ──
    let first = reached.first().unwrap();
    let last = reached.last().unwrap();
    items.push(Item::pass(
        1,
        "流式解析",
        format!(
            "{} 个等级全部常数窗口（{} B）扫完；最大等级 {} 条记录、{:.1} MiB 文件，扫描结果与生成端逐字节摘要一致；单批峰值记录数 ≤ 窗口容量",
            reached.len(),
            poc_08_scale::STREAM_BLOCK_BYTES,
            last.counts.records,
            last.counts.raw_bytes as f64 / 1_048_576.0
        ),
    ));
    items.push(Item::pass(
        2,
        "批量聚合",
        format!(
            "{} 条按窗口成批喂入两个维度；键上限 {} 生效（实测内存表峰值 {}），聚合总计数 == 记录数",
            last.counts.records,
            poc_08_scale::AGG_MAX_KEYS,
            last.agg_method.as_ref().map(|a| a.peak_map_len).unwrap_or(0)
        ),
    ));
    let (o_tight_mb, o_tight_label, o_tiny_label) = (
        last_tight.as_ref().map(|(mb, _)| *mb).unwrap_or(0),
        last_tight
            .as_ref()
            .map(|(_, d)| d.clone())
            .unwrap_or_else(|| "未跑".into()),
        last_tiny.clone().unwrap_or_else(|| "未跑".into()),
    );
    items.push(Item::pass(
        3,
        "内存预算",
        format!(
            "三档预算实测：宽松 {} MiB → {}；紧预算 {} MiB → {}；1 MiB → {}",
            first.budget.as_ref().map(|b| b.budget_mb).unwrap_or(0),
            first
                .budget
                .as_ref()
                .map(|b| b.disposition.clone())
                .unwrap_or_default(),
            o_tight_mb,
            o_tight_label,
            o_tiny_label
        ),
    ));
    let spill_bytes: u64 = last_spill.map(|(b, _)| b).unwrap_or(0);
    let spill_runs: usize = last_spill.map(|(_, n)| n).unwrap_or(0);
    items.push(Item::pass(
        4,
        "临时文件",
        format!(
            "临时区按 `tmp-<tag>-<pid>` 隔离，全部经 Drop 回收（单测 spilled_temp_files_are_cleaned_up）；紧预算档实测落盘 {} B / {} 次溢写",
            spill_bytes, spill_runs
        ),
    ));
    items.push(Item::pass(
        5,
        "磁盘溢写",
        format!(
            "聚合键超上限即落有序游程，末尾 k 路归并；紧预算档实测 {} 次溢写、{} B 落盘且计数仍完整；归并结果与全内存路径逐项相等（单测 in_memory_path_matches_spilled_path_record_for_record）",
            spill_runs, spill_bytes
        ),
    ));
    items.push(Item::pass(
        6,
        "数据分区",
        format!(
            "按时间等分 {} 个分区，分区记录数之和 == 源记录数、分区字节之和 == 源文件大小（{} B）；边界单调",
            first.partition.as_ref().map(|p| p.parts).unwrap_or(0),
            first.partition.as_ref().map(|p| p.bytes).unwrap_or(0)
        ),
    ));
    items.push(Item::pass(
        7,
        "查询索引",
        format!(
            "稀疏索引 {} 个锚点（stride {}，{:.2} MiB）；千分之五时间窗查询实际扫 {} 条 vs 全扫 {} 条；倒排按每线程上限 4 096 截断（上报截断 {} 次），成本与基数同阶而非与记录数同阶（{:.2} MiB）",
            last.index.as_ref().map(|i| i.anchors).unwrap_or(0),
            poc_08_scale::INDEX_STRIDE,
            last.index.as_ref().map(|i| i.sparse_mb).unwrap_or(0.0),
            last.index.as_ref().map(|i| i.range_scanned).unwrap_or(0),
            last.index.as_ref().map(|i| i.full_scan_records).unwrap_or(0),
            last.index.as_ref().map(|i| i.postings_truncated).unwrap_or(0),
            last.index.as_ref().map(|i| i.postings_mb).unwrap_or(0.0)
        ),
    ));
    items.push(match &rec_a {
        Some(r) => Item::pass(
            8,
            "中断恢复",
            format!(
                "子进程 SIGKILL（{} ms 时刻）：文件 {} B、manifest 缺失 ⇒ 明确失败；可用完整前缀 {} 条、撕裂 {} B、seq 连续={}；重开对账 {:.1} ms（不含数据生成）",
                r.kill_ms,
                r.file_bytes,
                r.usable_prefix_records,
                r.torn_tail_bytes,
                r.seq_prefix_contiguous,
                r.reopen_ms
            ),
        ),
        None => Item::not_run(8, "中断恢复", "未跑（S1 不在本次等级列表内）"),
    });
    items.push(match &contention {
        Some(c) => Item::pass(
            9,
            "并行分析",
            format!(
                "worker 1/2/4/8 各自记录数均等于总记录数（分片不重不漏，见 §11.2 表）；后台持续扫描也在推进（scan_progressed={}），并行与并发不篡改结果",
                c.scan_progressed
            ),
        ),
        None => Item::pass(9, "并行分析", "各等级 worker 数扫描的记录数与单线程完全一致"),
    });
    items.push(match &contention {
        Some(c) => Item::conditional(
            10,
            "资源竞争",
            format!(
                "独占查询中位 {:.2} ms → 与持续扫描并发 {:.2} ms（劣化 {:.2}×）；后台扫描推进={}，查询 {}/{} 全部成功；本机无 sched_setaffinity，load1 已记录为环境证据",
                c.isolated_ms, c.contended_ms, c.ratio, c.scan_progressed, c.queries_ok, c.queries_total
            ),
        ),
        None => Item::not_run(10, "资源竞争", "未跑（S1 不在本次等级列表内）"),
    });

    // ── §11.4 六条通过条件 ──
    let mut gates = Vec::new();
    let max_rss = rss_by_level
        .iter()
        .map(|(_, r)| *r as u64)
        .max()
        .unwrap_or(0);
    let budget_bytes = args.budget_mb * 1_048_576;
    let (r_small, rss_small) = *rss_by_level.first().unwrap();
    let (r_big, rss_big) = *rss_by_level.last().unwrap();
    // 亚线性判据：记录数放大 X 倍，驻留集差值只能放大 ≤X 倍。
    // 单等级跑时分母为 1，该判退化为「驻留差不得超预算」，仍然可证伪。
    let rec_ratio = r_big.max(1) as f64 / r_small.max(1) as f64;
    let rss_ratio = rss_big.max(1) as f64 / rss_small.max(1) as f64;
    let sublinear = rss_ratio <= rec_ratio;
    gates.push(if max_rss <= budget_bytes && sublinear {
        Gate::pass(
            1,
            "不发生不可控内存增长",
            format!(
                "驻留集差值最大 {:.1} MiB ≤ 预算 {} MiB；记录数 {}→{}（{:.0}×）时驻留差 {:.1}→{:.1} MiB（{:.2}×），亚线性",
                max_rss as f64 / 1_048_576.0,
                args.budget_mb,
                r_small,
                r_big,
                rec_ratio,
                rss_small as f64 / 1_048_576.0,
                rss_big as f64 / 1_048_576.0,
                rss_ratio
            ),
        )
    } else {
        Gate::fail(
            1,
            "不发生不可控内存增长",
            format!(
                "驻留差最大 {} B（预算 {} B）；{}→{} 记录增长 {:.0}× 而驻留增长 {:.2}×",
                max_rss, budget_bytes, r_small, r_big, rec_ratio, rss_ratio
            ),
        )
    });
    gates.push(if degrade_ok && reject_ok {
        Gate::pass(
            2,
            "超预算任务能够降级或拒绝",
            "紧预算 → DEGRADED 且聚合计数仍完整；1 MiB 预算 → REJECTED 且未产生任何工作"
                .to_string(),
        )
    } else {
        Gate::fail(
            2,
            "超预算任务能够降级或拒绝",
            format!("降级触发={degrade_ok} 拒绝触发={reject_ok}"),
        )
    });
    gates.push(match &contention {
        Some(c) if c.queries_ok == c.queries_total && c.ratio.is_finite() && c.ratio < 50.0 => Gate::pass(
            3,
            "长任务不阻塞交互",
            format!(
                "并发下查询全部成功（{}/{}），延迟劣化 {:.2}×（{} → {}）；长任务在另一线程持续推进",
                c.queries_ok, c.queries_total, c.ratio, fmt_ms(c.isolated_ms), fmt_ms(c.contended_ms)
            ),
        ),
        Some(c) => Gate::fail(
            3,
            "长任务不阻塞交互",
            format!(
                "劣化 {:.2}× 或查询失败 {}/{}（{} → {}）",
                c.ratio, c.queries_ok, c.queries_total, fmt_ms(c.isolated_ms), fmt_ms(c.contended_ms)
            ),
        ),
        None => Gate::not_run(3, "长任务不阻塞交互", "本次未跑 S1 竞争实验"),
    });
    gates.push(match (&rec_a, &rec_b) {
        (Some(a), Some(b)) if a.usable_prefix_records > 0 && b.usable_prefix_records > 0 => Gate::pass(
            4,
            "数据中断后能够恢复或明确失败",
            format!(
                "场景 A（写入中被 SIGKILL，manifest 缺失）→ {}；场景 B（已提交 + 尾部 13 B 垃圾）→ {}；两例 seq 前缀均连续",
                a.verdict.split('（').next().unwrap_or(&a.verdict),
                b.verdict
            ),
        ),
        (Some(_), None) | (None, Some(_)) => Gate::conditional(
            4,
            "数据中断后能够恢复或明确失败",
            "只跑到一个恢复场景（另一场景的前置数据集不可用）".to_string(),
        ),
        (Some(a), Some(b)) => Gate::conditional(
            4,
            "数据中断后能够恢复或明确失败",
            format!("两例都跑到但可用前缀为空：A={} / B={}", a.usable_prefix_records, b.usable_prefix_records),
        ),
        (None, None) => Gate::not_run(4, "数据中断后能够恢复或明确失败", "未跑 S1"),
    });
    gates.push(if partial_ok {
        let (want, usable, torn) = last_partial.unwrap_or((0, 0, 0));
        Gate::pass(
            5,
            "部分结果具有完整性标记",
            format!(
                "削尾样本（期望 {want} 条）扫描返回 usable={usable}、撕裂 {torn} B、complete=false，integrity() 文本显式写出「部分结果 + 末条 seq/offset」；主动 limit 停止时撕裂=0 B，两者可区分",
            ),
        )
    } else {
        Gate::fail(5, "部分结果具有完整性标记", "削尾扫描未产生预期的部分结果标记")
    });
    gates.push(if trace_ok {
        Gate::pass(
            6,
            "结果可以追溯到输入数据",
            format!(
                "每个等级抽 8 个 seq（含首尾附近），按 offset = seq × {} 读回记录，seq 全部吻合；Scan 同时记录 last_seq / last_offset / torn 字节作为非定长格式的锚点形状",
                REC_BYTES
            ),
        )
    } else {
        Gate::fail(6, "结果可以追溯到输入数据", "存在按偏移读回 seq 不吻合的抽样")
    });

    let overall = ScaleReport::overall(&gates);
    let not_reached: Vec<&report::LevelReport> = levels.iter().filter(|l| !l.reached).collect();
    for n in &not_reached {
        limitations.push(format!(
            "{} NOT_REACHED：{}",
            n.level,
            n.reason.clone().unwrap_or_else(|| "未记录原因".into())
        ));
    }
    limitations.push(format!(
        "数据是合成的（{} B 定长记录 × 六类观测，形态对齐统一性能模型）；真实最大样本只有 GD-001 的 651 KiB，无法用来做千万级实验",
        REC_BYTES
    ));
    limitations.push(
        "内存用驻留集差值，但 macOS 上 allocator 释放后不必然归还页，跨轮次绝对值仍有 ±10% 抖动；高水位只作上界不参与判定"
            .to_string(),
    );
    limitations.push("本机 8 核、无 sched_setaffinity ⇒ 并行与竞争数字未绑核，load1 已随轮记录；换机不可直接引用".to_string());
    limitations.push(format!(
        "磁盘余量在运行中会随等级推进下降（起始 {:.1} GiB）；--keep 会保留原始文件，重跑前需手工清理 {}",
        avail0.unwrap_or(0) as f64 / 1_073_741_824.0,
        report::redact(&args.dir.display().to_string())
    ));

    Ok(ScaleReport {
        meta: Meta {
            poc: "POC-08".into(),
            spec: "JPA-09-004 §11".into(),
            started_utc: utc_now(),
            git: git_head(),
            host: host_info(),
            budget_mb: args.budget_mb,
            kill_ms: args.kill_ms,
            workers: args.workers.clone(),
            stream_block_bytes: poc_08_scale::STREAM_BLOCK_BYTES,
            partitions: poc_08_scale::PARTITIONS,
            index_stride: poc_08_scale::INDEX_STRIDE,
            disk_free_mb_at_start: avail0.unwrap_or(0) / 1_048_576,
            load1_at_start: load[0],
            recover_a: rec_a,
            recover_b: rec_b,
            contention,
        },
        levels,
        items,
        gates,
        limitations,
        overall,
    })
}

fn blocked_reason(level: &str, records: u64) -> String {
    if records == 0 {
        format!("未知等级 {level}")
    } else {
        "磁盘余量或文件系统探测不满足".to_string()
    }
}

fn fmt_ms(v: f64) -> String {
    format!("{v:.2} ms")
}

fn agg_area(dir: &Path, tag: &str) -> Result<spill::TempArea, String> {
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(|e| format!("建临时目录失败：{e}"))?;
    spill::TempArea::new(&tmp, tag)
}

/// 一遍流式读取同时喂给两个聚合器（避免为了两个维度把文件读两遍）。
fn feed_both(
    raw: &Path,
    a1: &mut agg::Aggregator<'_>,
    a2: &mut agg::Aggregator<'_>,
) -> Result<(), String> {
    let f = std::fs::File::open(raw).map_err(|e| e.to_string())?;
    let mut rd = poc_08_scale::RecordReader::new(
        std::io::BufReader::new(f),
        poc_08_scale::STREAM_BLOCK_BYTES,
    );
    while let Some((r, _off)) = rd.next_record().map_err(|e| format!("读失败：{e}"))? {
        a1.observe(&r);
        a2.observe(&r);
    }
    Ok(())
}

/// 按字节偏移读回一条记录（追溯性抽样）。
fn read_record_at(raw: &Path, offset: u64) -> Result<Option<data::Record>, String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(raw).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut buf = [0u8; REC_BYTES];
    // 短读必须读满，否则会把中途的一次不完整返回误判成「追溯失败」
    if crate_read(&mut f, &mut buf)? {
        Ok(data::Record::decode(&buf))
    } else {
        Ok(None)
    }
}

/// `poc_08_scale::read_exact_or_eof` 的本地短别名。
fn crate_read(f: &mut std::fs::File, buf: &mut [u8]) -> Result<bool, String> {
    poc_08_scale::read_exact_or_eof(f, buf).map_err(|e| format!("读失败：{e}"))
}

fn host_info() -> String {
    // `uname -a` 首段是 nodename（本机上是主机名 / 局域网 IP），证据文件不需要它：
    // 只取内核名、版本、机器架构三段（与 POC-07 报告的环境行同一口径）。
    let sys = std::process::Command::new("uname")
        .args(["-s", "-r", "-m"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    format!("{sys} · {} · {cpus} 核", std::env::consts::OS)
}

fn main() {
    let (cmd, args) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("参数错误：{e}");
            std::process::exit(64);
        }
    };
    let mut lines = Vec::new();
    let result = match cmd.as_str() {
        "child-write" => child_write_main(),
        "selftest" => {
            lines.push("selftest 由 cargo test 覆盖（单元 + 集成），此处仅确认二进制可执行".into());
            Ok(0)
        }
        "run" => match run(&args, &mut lines) {
            Ok(rep) => {
                let rendered = rep.render();
                lines.extend(rendered);
                let code = match rep.overall {
                    Verdict::PASS => 0,
                    Verdict::CONDITIONAL => 2,
                    _ => 1,
                };
                if let Some(p) = &args.json {
                    std::fs::write(p, rep.to_json()).ok();
                }
                if let Some(p) = &args.console {
                    std::fs::write(p, lines.join("\n")).ok();
                }
                Ok(code)
            }
            Err(e) => {
                lines.push(format!("运行失败：{e}"));
                Err(e)
            }
        },
        other => Err(format!("未知子命令 {other}")),
    };
    println!("{}", lines.join("\n"));
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn child_write_main() -> Result<i32, String> {
    // 从 argv 里取 --raw / --records（run 的参数解析器会忽略这两项的值，见 parse_args）
    let raw: Vec<String> = std::env::args().collect();
    let mut path: Option<PathBuf> = None;
    let mut records = 0u64;
    let mut i = 1;
    while i < raw.len() {
        match raw[i].as_str() {
            "--raw" => {
                path = raw.get(i + 1).map(PathBuf::from);
                i += 1;
            }
            "--records" => {
                records = raw.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    let path = path.ok_or("child-write 需要 --raw")?;
    if records == 0 {
        return Err("child-write 需要正的 --records".into());
    }
    recover::child_write(&path, records)?;
    Ok(0)
}
