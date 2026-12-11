//! POC-11 CLI（JPA-09-004 §14）。
//!
//! `run` 遍历 `fixtures/` 下真实采集到的 GC 日志与线程 dump，产出 §14.1 九项、
//! §14.2 八项、§14.3 虚拟线程身份与 §14.4 五条件的判定，JSON 与 console 同源。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use poc_11_analysis::{gcanalysis, gclog, report, threaddump, vthread, vthread_timing, waitgraph};

use report::{AnalysisReport, Gate, GcSample, Meta, Metric, PinRow, SnapRow, TransRow, Verdict};

struct Args {
    fixtures: PathBuf,
    json: Option<PathBuf>,
    console: Option<PathBuf>,
}

fn parse_args() -> Result<(String, Args), String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        return Err("缺少子命令（run | selftest）".into());
    }
    let cmd = raw[0].clone();
    let mut a = Args {
        fixtures: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures"),
        json: None,
        console: None,
    };
    let mut it = raw[1..].iter();
    while let Some(t) = it.next() {
        let mut val = |n: &str| -> Result<String, String> {
            it.next().cloned().ok_or_else(|| format!("{n} 缺参数值"))
        };
        match t.as_str() {
            "--fixtures" => a.fixtures = PathBuf::from(val("--fixtures")?),
            "--json" => a.json = Some(PathBuf::from(val("--json")?)),
            "--console" => a.console = Some(PathBuf::from(val("--console")?)),
            other => return Err(format!("未知参数 {other}")),
        }
    }
    Ok((cmd, a))
}

fn utc() -> String {
    let s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (s / 86_400) as i64;
    let r = s % 86_400;
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        r / 3600 % 60,
        r / 60 % 60,
        r % 60
    )
}

fn civil(z0: i64) -> (i64, u32, u32) {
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
        .unwrap_or_else(|| "unknown".into())
}

fn java_version(bin: &str) -> String {
    std::process::Command::new(bin)
        .arg("-version")
        .output()
        .ok()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            s.trim().to_string()
        })
        .unwrap_or_else(|| "不可得".into())
}

fn run(args: &Args, lines: &mut Vec<String>) -> Result<AnalysisReport, String> {
    let gc_dir = args.fixtures.join("gc");
    let td_dir = args.fixtures.join("threaddump");
    let mut limitations = Vec::new();

    // ── §14.1：逐 GC 日志样本 ──
    let mut samples: Vec<GcSample> = Vec::new();
    let mut parsed_any = false;
    let mut names: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&gc_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "log").unwrap_or(false) {
                names.push(p.file_name().unwrap().to_string_lossy().to_string());
            }
        }
    }
    names.sort();
    for name in &names {
        let p = gc_dir.join(name);
        let log = gclog::parse(&p)?;
        parsed_any = true;
        let mut metrics = gcanalysis::analyse(&log);
        // 应用侧自报分配量（负载程序打印的 WORKLOAD 行），用作分配速率的独立对照
        let out_file = p.with_extension("out");
        let (app_bytes, app_batches) = read_workload_line(&out_file);
        let ups: Vec<f64> = log.events.iter().filter_map(|e| e.uptime_s).collect();
        let span = if ups.len() >= 2 {
            ups[ups.len() - 1] - ups[0]
        } else {
            0.0
        };
        gcanalysis::cross_check_alloc(&mut metrics, app_bytes, span);
        lines.push(format!(
            "{name}: {:?} collector={:?} 周期={} 不完整={} safepoint={}",
            log.format,
            log.collector,
            log.events.len(),
            log.incomplete_cycles,
            log.safepoints.len()
        ));
        samples.push(GcSample {
            file: crate_redact(&p.display().to_string()),
            app_allocated_bytes: app_bytes,
            app_batches,
            format: log.format,
            collector: log.collector.clone(),
            lines: log.lines,
            cycles: log.events.len(),
            incomplete_cycles: log.incomplete_cycles,
            safepoints: log.safepoints.len(),
            metrics,
            latency: gcanalysis::latency_linkage(&log),
        });
    }
    if !parsed_any {
        return Err(format!(
            "{} 下没有 .log 样本，先跑 java/collect.sh",
            gc_dir.display()
        ));
    }

    // ── §14.2：逐线程 dump ──
    let mut dumps: Vec<threaddump::DumpStat> = Vec::new();
    let mut all_cycles: Vec<waitgraph::Cycle> = Vec::new();
    let mut cross_notes: Vec<(String, String)> = Vec::new();
    let mut dump_names: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&td_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "txt").unwrap_or(false) {
                dump_names.push(p.file_name().unwrap().to_string_lossy().to_string());
            }
        }
    }
    dump_names.sort();
    for name in &dump_names {
        let p = td_dir.join(name);
        let text = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
        let ts = threaddump::parse_text(name, &text);
        let g = waitgraph::WaitGraph::build(&ts);
        let first = ts.first().map(|t| t.prov.clone());
        let cs = g.cycles(name, first);
        let j = waitgraph::parse_jvm_report(&text);
        let note = waitgraph::cross_check(&cs, &j);
        cross_notes.push((name.clone(), note));
        all_cycles.extend(cs.clone());
        dumps.push(threaddump::stat(
            name,
            &ts,
            cs.len(),
            g.edges(),
            j.declared,
            j.lines.clone(),
        ));
    }
    if dumps.is_empty() {
        return Err(format!("{} 下没有 .txt dump", td_dir.display()));
    }

    // ── §14.3：虚拟线程 ──
    let vp = td_dir.join("virtual.json");
    let vt = if vp.exists() {
        Some(vthread::parse(&vp)?)
    } else {
        None
    };

    // ── §14.3 的 P6 三项补验（多快照时序 / pinning 时长 / 池组合）──
    let supplement = vthread_supplement(&td_dir, &mut limitations);

    // ── §14.2 八项 ──
    let thread_items = thread_metrics(&dumps, &all_cycles, &cross_notes, vt.as_ref(), &td_dir);

    // ── §14.4 五条件 ──
    let gates = gates(
        &samples,
        &dumps,
        &all_cycles,
        &cross_notes,
        vt.as_ref(),
        &mut limitations,
    );

    let overall = {
        let mut o = AnalysisReport::overall(&gates);
        // 补验门槛未全过 → 至少降到 CONDITIONAL：入口门禁不能拿「没跑」当「过了」
        if let Some(sp) = &supplement {
            if sp.gates.iter().any(|g| !g.pass) {
                o = Verdict::FAIL;
            }
        } else {
            o = Verdict::CONDITIONAL;
        }
        o
    };
    limitations.push("GC 日志的分配速率只到**下界**：日志本身不含总分配字节，除非启用 JFR（jdk.ObjectAllocationInNewTLAB）或采样，否则不能用堆增量冒充分配量".to_string());
    limitations.push("JDK 21 只有 Temurin 21.0.13.1 一档；§14.1 要求的「不同 JDK 版本」仅覆盖 21 与 8（传统格式），11/17 本机不可得".to_string());
    limitations.push("线程状态与等待关系来自**单次** Thread.print 快照（生命周期项除外）：跨时刻的状态迁移无法从一份 dump 推出".to_string());
    limitations.push("§14.3 原轮只做身份不混淆的最小验证；Mount/Unmount 时序、pinning 时长、虚拟线程×线程池组合已于 P6 Stage 0.3 补验（见补验判定表），但挂载归属仍只能给载体侧计数（见 mount_attribution 禁令）；完整的虚拟线程能力不在本轮范围".to_string());

    Ok(AnalysisReport {
        meta: Meta {
            poc: "POC-11".into(),
            spec: "JPA-09-004 §14".into(),
            started_utc: utc(),
            git: git_head(),
            java21: java_version(
                "/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home/bin/java",
            ),
            java8: java_version(
                "/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home/bin/java",
            ),
            fixtures_dir: crate_redact(&args.fixtures.display().to_string()),
        },
        gc: samples,
        thread: dumps,
        cycles: all_cycles,
        vthread: vt,
        vthread_supplement: supplement,
        thread_items,
        gates,
        limitations,
        overall,
    })
}

/// 补验夹具里负责产生 pinning 的线程名（与 java/VThreadPools.java 对齐）。
const PINNED_THREAD_NAME: &str = "vt-pinned-window";

/// §14.3 的 P6 三项补验：读 `vp-*.json` 多快照，给出时序 / 时长 / 组合三段与五条门槛。
///
/// 快照不足两份、或 `threadDump.time` 拿不到 ⇒ 返回 None 并落 limitation，
/// 绝不拿一份快照冒充「时序已验」（那正是 POC-11 §12 限制 6 当初留到 P6 的原因）。
fn vthread_supplement(
    td_dir: &Path,
    limitations: &mut Vec<String>,
) -> Option<report::VthreadSupplement> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(td_dir) {
        for e in rd.flatten() {
            let p = e.path();
            let name = p
                .file_name()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.starts_with("vp-") && p.extension().map(|x| x == "json").unwrap_or(false) {
                paths.push(p);
            }
        }
    }
    paths.sort();
    if paths.len() < 2 {
        limitations.push(format!(
            "§14.3 P6 补验未跑：vp-*.json 只有 {} 份，多快照差分的三项（时序/时长/组合）均无从谈起，先跑 java/collect-vp.sh",
            paths.len()
        ));
        return None;
    }
    let snaps = match vthread_timing::load_sorted(&paths) {
        Ok(v) => v,
        Err(e) => {
            limitations.push(format!("§14.3 P6 补验降级：{e}"));
            return None;
        }
    };
    let trans = vthread_timing::transitions(&snaps);
    let pins = vthread_timing::pin_spans(&snaps);
    let pool = vthread_timing::pool_semantics(&snaps);
    // 标记臂只能在构造件上跑：本机 JDK 21 的 JSON 不输出 virtual 键。
    // 拿真实快照跑标记臂会退化成栈帧臂，那恰好是要测的反面。
    let marker_arm = marker_arm_report();
    let stack_arm = &snaps[0].report;
    let gates = vthread_timing::evaluate(&snaps, &trans, &pins, &pool, &marker_arm, stack_arm)
        .into_iter()
        .map(|g| report::VGate {
            id: g.id.to_string(),
            name: g.name.to_string(),
            pass: g.pass,
            evidence: g.evidence,
        })
        .collect::<Vec<_>>();
    let (inter, files) = vthread_timing::tid_interleave_kept(&snaps);
    let secs = pin_secs(&td_dir.join("vp-meta.txt"));
    let hit = secs.and_then(|s| {
        let p = pins.iter().find(|p| p.name == PINNED_THREAD_NAME)?;
        let truth = s as i64 * 1_000_000_000;
        let lo = p.lower_bound_ns?;
        Some(lo <= truth && p.upper_bound_ns.map(|u| truth <= u).unwrap_or(false))
    });
    if inter == 0 {
        limitations.push(
            "P6 补验夹具本轮没出现 tid 交叠证据：不能据此改成野判「按 tid 猜身份安全」".to_string(),
        );
    }
    Some(report::VthreadSupplement {
        snapshots: snaps
            .iter()
            .map(|s| SnapRow {
                file: crate_redact(&s.file),
                time: s.time_raw.clone(),
                time_ns: s.time_ns,
                threads: s.report.total_threads,
                virtual_threads: s.report.virtual_threads,
                carriers: s.report.carriers,
                mounted: s.report.mounted,
                pinned: s.report.pinned,
                via_marker: s.report.via_marker,
                via_stack: s.report.via_stack,
            })
            .collect(),
        transitions: trans
            .iter()
            .map(|t| TransRow {
                tid: t.tid.clone(),
                name: t.name.clone(),
                from: t.from.label().to_string(),
                to: t.to.label().to_string(),
                window_ns: t.window_ns(),
            })
            .collect(),
        pins: pins
            .iter()
            .map(|p| PinRow {
                tid: p.tid.clone(),
                name: p.name.clone(),
                pinned_snapshots: p.pinned_snapshots,
                lower_bound_ns: p.lower_bound_ns,
                upper_bound_ns: p.upper_bound_ns,
                upper_by: p.upper_by.to_string(),
                still_pinned_at_last_snapshot: p.still_pinned_at_last_snapshot,
            })
            .collect(),
        containers: pool.rows.clone(),
        violations: pool.violations.clone(),
        mount_attribution: vthread_timing::MOUNT_ATTRIBUTION.to_string(),
        tid_interleave: inter,
        tid_interleave_files: files,
        app_truth_pin_secs: secs,
        app_truth_hits_interval: hit,
        gates,
    })
}

/// 标记臂构造件：只靠 `"virtual"` 键定身份，栈里**没有** `VirtualThread.run`。
/// 真实 JDK 21 不输出该键，所以标记臂只能在合成 JSON 上跑（这本身是要登记的限制）。
fn marker_arm_report() -> vthread::VThreadReport {
    let text = r#"{"threadDump":{"time":"2026-12-03T03:58:47.795236Z","threadContainers":[
      {"container":"<root>","threadCount":"2","threads":[
        {"tid":"50","virtual":true,"name":"mk-vt","stack":["App.lambda$0(App.java:12)"]},
        {"tid":"51","virtual":false,"name":"mk-plat","stack":["java.base/java.lang.Thread.sleep0(Native Method)"]}
      ]},
      {"container":"ForkJoinPool-1/jdk.internal.vm.SharedThreadContainer@1","threadCount":"1","threads":[
        {"tid":"21","virtual":false,"name":"ForkJoinPool-1-worker-1","stack":["java.base/java.lang.VirtualThread.runContinuation(VirtualThread.java:245)","java.base/java.util.concurrent.ForkJoinPool.runWorker(ForkJoinPool.java:1809)"]}
      ]}
    ]}}"#;
    vthread::parse_text("constructed-marker-arm.json", text).unwrap()
}

/// 从 vp-meta.txt 里读应用自述的 PIN_SECS（独立对照，不进任何计算）。
fn pin_secs(path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("PIN_SECS=") {
            return v.trim().parse().ok();
        }
    }
    None
}

/// 读负载程序自报的 `WORKLOAD ... allocated_bytes=N batches=M` 行。
fn read_workload_line(path: &Path) -> (Option<u64>, Option<u64>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return (None, None);
    };
    let mut bytes = None;
    let mut batches = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("WORKLOAD ") {
            for kv in rest.split_whitespace() {
                if let Some(v) = kv.strip_prefix("allocated_bytes=") {
                    bytes = v.parse().ok();
                } else if let Some(v) = kv.strip_prefix("batches=") {
                    batches = v.parse().ok();
                }
            }
        }
    }
    (bytes, batches)
}

fn crate_redact(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() => s.replace(&h, "$HOME"),
        _ => s.to_string(),
    }
}

/// §14.2 八项：身份 / 状态 / 生命周期 / 等待 / Monitor / Synchronizer / 锁拥有 / 死锁候选
fn thread_metrics(
    dumps: &[threaddump::DumpStat],
    cycles: &[waitgraph::Cycle],
    cross: &[(String, String)],
    vt: Option<&vthread::VThreadReport>,
    td_dir: &Path,
) -> Vec<Metric> {
    let mut out = Vec::new();
    let total: usize = dumps.iter().map(|d| d.threads).sum();

    // 1 身份：name / java_tid(#n) / nid / prio / daemon 是否齐全
    let mut missing_id = 0usize;
    // nid 唯一性只能在**同一份 dump 内**判：跨 dump（不同进程）的 nid 必然重复，
    // 拿全局集合统计「重复次数」得到的是无意义的数字（上一版就是 167 次）。
    let mut dup_within = 0usize;
    let mut dumps_checked = 0usize;
    for d in dumps {
        let mut seen_nid: std::collections::BTreeMap<u64, usize> = Default::default();
        for t in &d.threads_detail {
            if t.nid.is_none() || t.java_tid.is_none() {
                missing_id += 1;
            }
            if let Some(n) = t.nid {
                *seen_nid.entry(n).or_default() += 1;
            }
        }
        dup_within += seen_nid.values().filter(|v| **v > 1).sum::<usize>();
        dumps_checked += 1;
    }
    let dup_nid = dup_within;
    out.push(Metric::observed(
        "线程身份",
        format!(
            "{dumps_checked} 份 dump 共 {total} 个线程条目；身份字段（#序号 + nid + prio）齐备 {} 个；同一份 dump 内 nid 冲突 {dup_nid} 次（跨 dump 的 nid 重复属不同进程，不计）",
            total - missing_id
        ),
        Some((total - missing_id) as f64),
        dumps.iter().filter_map(|d| d.threads_detail.first().map(|t| t.prov.clone())).collect(),
    ));

    // 2 状态：状态直方图 + 非 Java 线程单列
    let mut hist: std::collections::BTreeMap<String, usize> = Default::default();
    for d in dumps {
        for (k, v) in &d.state_hist {
            *hist.entry(k.clone()).or_default() += v;
        }
    }
    let parts: Vec<String> = hist.iter().map(|(k, v)| format!("{k}={v}")).collect();
    out.push(Metric::observed(
        "线程状态",
        format!("{} 种状态：{}", hist.len(), parts.join(", ")),
        None,
        vec![],
    ));

    // 3 生命周期：靠 lifecycle 样本的两次快照差集
    let a = td_dir.join("lifecycle-1.txt");
    let b = td_dir.join("lifecycle-2.txt");
    if a.exists() && b.exists() {
        let ta = threaddump::parse_text("lifecycle-1.txt", &std::fs::read_to_string(&a).unwrap());
        let tb = threaddump::parse_text("lifecycle-2.txt", &std::fs::read_to_string(&b).unwrap());
        let n1: std::collections::BTreeSet<String> = ta.iter().map(|t| t.name.clone()).collect();
        let n2: std::collections::BTreeSet<String> = tb.iter().map(|t| t.name.clone()).collect();
        let gone: Vec<&String> = n1.difference(&n2).collect();
        let born: Vec<&String> = n2.difference(&n1).collect();
        out.push(Metric::observed(
            "线程生命周期",
            format!(
                "两次快照（{t1} → {t2} 线程）：结束 {gone} 个 {goneN:?}，新增 {born} 个 {bornN:?}；elapsed 字段同时提供存活时长",
                t1 = n1.len(),
                t2 = n2.len(),
                gone = gone.len(),
                goneN = gone.iter().take(3).map(|s| s.as_str()).collect::<Vec<_>>(),
                born = born.len(),
                bornN = born_names(&born)
            ),
            Some(gone.len() as f64),
            vec![],
        ));
    } else {
        out.push(Metric::absent(
            "线程生命周期",
            "缺少 lifecycle-1/2 两次快照，无法给出线程起止证据",
        ));
    }

    // 4 等待：等待关系计数（monitor 竞争 vs wait/notify 分列）
    let mut wtl = 0usize;
    let mut won = 0usize;
    for d in dumps {
        for t in &d.threads_detail {
            if t.waiting_to_lock.is_some() {
                wtl += 1;
            }
            if t.waiting_on.is_some() {
                won += 1;
            }
        }
    }
    out.push(Metric::observed(
        "线程等待",
        format!("monitor 竞争（waiting to lock）{wtl} 处；等待通知（waiting on / parking to wait for）{won} 处；两类分开计数，不混用"),
        Some(wtl as f64),
        vec![],
    ));

    // 5 Monitor
    let locked: usize = dumps.iter().map(|d| d.locked_monitors).sum();
    out.push(Metric::observed(
        "Monitor",
        format!("`- locked <addr>` 共 {locked} 处（含持有对象与其类型名）"),
        Some(locked as f64),
        vec![],
    ));

    // 6 Synchronizer
    let own: usize = dumps.iter().map(|d| d.ownable).sum();
    out.push(Metric::observed(
        "Synchronizer",
        format!(
            "Locked ownable synchronizers 条目 {own} 处（ReentrantLock / AQS 类，与 monitor 分列）"
        ),
        Some(own as f64),
        vec![],
    ));

    // 7 锁拥有关系
    let edges: usize = dumps.iter().map(|d| d.wait_edges).sum();
    out.push(Metric::observed(
        "锁拥有关系",
        format!("等待图建成 {edges} 条 waiter→lock 边，锁→持有者映射覆盖所有 `- locked` 对象"),
        Some(edges as f64),
        vec![],
    ));

    // 8 死锁候选
    let agree = cross
        .iter()
        .filter(|(_, n)| n.starts_with("一致") || n == "双方一致：无死锁")
        .count();
    let mut m = Metric::observed(
        "死锁候选",
        format!(
            "检出 {} 个等待环；与 JVM 自身结论一致 {agree}/{} 份 dump",
            cycles.len(),
            cross.len()
        ),
        Some(cycles.len() as f64),
        cycles.iter().filter_map(|c| c.provenance.clone()).collect(),
    );
    m.extra = Some(
        cross
            .iter()
            .map(|(f, n)| format!("{f}: {n}"))
            .collect::<Vec<_>>()
            .join(" | "),
    );
    out.push(m);

    // §14.3 附在八项之后，便于对照
    if let Some(v) = vt {
        out.push(Metric::observed(
            "虚拟线程身份（§14.3）",
            format!(
                "虚拟 {} / 载体 {} / 平台 {}；挂载 {} 未挂载 {} pinned {}；tid 交叠 {tid} 例但身份零重叠",
                v.virtual_threads,
                v.carriers,
                v.platform_threads,
                v.mounted,
                v.unmounted,
                v.pinned,
                tid = v.tid_interleave_examples
            ),
            None,
            vec![],
        ));
    }
    out
}

/// lifecycle 新增线程名的截断显示。
fn born_names<'a>(v: &[&'a String]) -> Vec<&'a str> {
    v.iter().take(3).map(|s| s.as_str()).collect()
}

/// §14.4 五条件。
fn gates(
    samples: &[GcSample],
    dumps: &[threaddump::DumpStat],
    cycles: &[waitgraph::Cycle],
    cross: &[(String, String)],
    vt: Option<&vthread::VThreadReport>,
    limitations: &mut Vec<String>,
) -> Vec<Gate> {
    let mut g = Vec::new();

    // 1 线程状态语义正确：每个线程都有合法的六态之一（或明确标注非 Java 线程）
    let unknown: Vec<String> = dumps
        .iter()
        .flat_map(|d| d.threads_detail.iter())
        .filter(|t| t.state == threaddump::JavaState::NotJavaThread && t.nid.is_some())
        // VM / GC 原生线程没有 java.lang.Thread.State 行，属预期缺省，不算语义错误
        .filter(|t| !(t.name.starts_with("VM ") || t.name.starts_with("G1 ") || t.name.starts_with("GC Thread") || t.name.starts_with("Service Thread") || t.name.starts_with("CompilerThread") || t.name.starts_with("Notification Thread") || t.name.starts_with("DestroyJavaVM")))
        .map(|t| t.name.clone())
        .take(5)
        .collect();
    let java_total: usize = dumps.iter().map(|d| d.java_threads).sum();
    g.push(if unknown.is_empty() && java_total > 0 {
        Gate::pass(
            1,
            "线程状态语义正确",
            format!(
                "{java_total} 个 Java 线程全部落在六态之内；VM/原生线程（{} 个）单独标注为「非 Java 线程」，不与 Java 状态混算",
                dumps.iter().map(|d| d.vm_threads).sum::<usize>()
            ),
        )
    } else {
        Gate::fail(1, "线程状态语义正确", format!("无法归类的线程：{unknown:?}"))
    });

    // 2 RUNNABLE 不解释为正在执行 CPU
    let bad: Vec<String> = dumps
        .iter()
        .flat_map(|d| d.threads_detail.iter())
        .filter(|t| t.state == threaddump::JavaState::Runnable)
        .filter(|t| t.cpu_implied().0)
        .map(|t| t.name.clone())
        .collect();
    // 优先展示停在 native I/O 的样本（最直接的「RUNNABLE 但没在跑 CPU」证据）
    let mut evidence: Vec<String> = dumps
        .iter()
        .flat_map(|d| d.runnable_samples.clone())
        .collect();
    evidence.sort_by(|a, b| {
        b.starts_with("[native I/O]")
            .cmp(&a.starts_with("[native I/O]"))
    });
    evidence.truncate(3);
    g.push(if bad.is_empty() && !evidence.is_empty() {
        Gate::pass(
            2,
            "RUNNABLE 不被直接解释为 CPU 正在执行",
            format!(
                "所有 RUNNABLE 线程的 `cpu_implied()` 均须由 cpu/elapsed 证据支持；本轮存在 RUNNABLE 但 CPU 占比≈0 的实例 {evidence:?} ⇒ 单凭状态断言被禁用"
            ),
        )
    } else if evidence.is_empty() {
        Gate::not_run(2, "RUNNABLE 不被直接解释为 CPU 正在执行", "样本里没有 RUNNABLE 线程，无法验证该断言")
    } else {
        Gate::fail(2, "RUNNABLE 不被直接解释为 CPU 正在执行", format!("有 {bad:?} 线程被状态推出了 CPU 使用"))
    });

    // 3 死锁检测具有等待环证据
    let both = cycles.iter().any(|c| c.hops.len() >= 2);
    let disagree: Vec<&String> = cross
        .iter()
        .filter(|(_, n)| n.starts_with("分歧") || n.contains("缺陷"))
        .map(|(_, n)| n)
        .collect();
    g.push(if both && disagree.is_empty() {
        let longest = cycles.iter().map(|c| c.len).max().unwrap_or(0);
        Gate::pass(
            3,
            "死锁检测具有等待环证据",
            format!(
                "检出 {} 个环（最长 {longest} 元），每个环都带 thread→lock→owner 逐跳文本与 dump 行号；与 JVM 自身 `Found ... deadlock` 段落逐份一致",
                cycles.len()
            ),
        )
    } else {
        Gate::fail(
            3,
            "死锁检测具有等待环证据",
            format!("环数={}，与 JVM 分歧 {disagree:?}", cycles.len()),
        )
    });

    // 4 虚拟线程与载体线程不混淆
    g.push(match vt {
        Some(v) if v.virtual_threads > 0 && v.carriers > 0 && v.anomalies.is_empty() => Gate::pass(
            4,
            "虚拟线程和 Carrier Thread 不混淆",
            format!(
                "虚拟 {} 个、载体 {} 个、平台 {} 个，三集合零重叠；tid 相邻交叠 {} 例证明「按 tid 猜」必错，判定一律按栈帧（{}）",
                v.virtual_threads,
                v.carriers,
                v.platform_threads,
                v.tid_interleave_examples,
                "VirtualThread.run / runContinuation / parkOnCarrierThread"
            ),
        ),
        Some(v) => Gate::unsupported(
            4,
            "虚拟线程和 Carrier Thread 不混淆",
            format!("样本不足或存在异常：{:?}（虚拟 {} 载体 {}）", v.anomalies, v.virtual_threads, v.carriers),
        ),
        None => Gate::not_run(4, "虚拟线程和 Carrier Thread 不混淆", "没有 virtual.json 样本"),
    });

    // 5 GC Pause 与请求延迟的关系保持证据化表达
    let linked = samples
        .iter()
        .all(|s| s.latency.claim.contains("不可断言") && !s.latency.request_data_available);
    let with_prov = samples.iter().all(|s| {
        s.metrics.iter().filter(|m| !m.is_absent()).all(|m| {
            m.name == "Collector"
                || m.name == "GC Cause"
                || m.name == "Young/Mixed/Full 分类"
                || !m.provenance.is_empty()
        })
    });
    limitations.push("本轮所有 GC 样本都没有请求侧（HTTP/RPC）延迟数据 ⇒ 第 5 条只能验「不做越界断言」，不能验「关联正确」".to_string());
    g.push(if linked && with_prov {
        Gate::pass(
            5,
            "GC Pause 与请求延迟的关系保持证据化表达",
            format!(
                "{} 份样本的每一项停顿/堆指标都带行级出处；且全部显式声明「无请求侧数据，不得把 GC 停顿写成请求延迟」",
                samples.len()
            ),
        )
    } else {
        Gate::fail(
            5,
            "GC Pause 与请求延迟的关系保持证据化表达",
            format!("linked={linked} with_prov={with_prov}"),
        )
    });

    g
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
        "selftest" => {
            lines.push("selftest 由 cargo test 覆盖".into());
            Ok(0)
        }
        "run" => match run(&args, &mut lines) {
            Ok(rep) => {
                let rendered = rep.render();
                // 运行日志与报告同源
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
