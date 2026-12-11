//! POC-05 CLI（JPA-09-004 §8）。
//!
//! `run` 装载三臂输入（§8.2），产出 §8.3 十二解析面与 §8.5 六条通过条件的判定，
//! JSON 与 console 同源。`selftest` 只跑内置字符串，不需要任何夹具文件——用于
//! 门禁里「无外部输入也必须能证明解析器行为」的那一档。
//!
//! 退出码沿用 PoC 既有口径（POC-03/08/11/15 一致）：`0=PASS`、`2=CONDITIONAL`、
//! `3=参数或输入错误`、`1=FAIL`。门禁步骤把 0 与 2 都算通过，但报告文字不得越级。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use poc_05_profile::{collapsed, jfr, model, report, semantics};

use report::{Inputs, Meta, Poc05Report, Verdict};

struct Args {
    fixtures: PathBuf,
    profile_dir: PathBuf,
    jfr: Option<PathBuf>,
    json: Option<PathBuf>,
    console: Option<PathBuf>,
}

fn parse_args() -> Result<(String, Args), String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        return Err("缺少子命令（run | selftest）".into());
    }
    let cmd = raw[0].clone();
    let root = poc_05_profile::repo_root();
    let mut a = Args {
        fixtures: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/handcrafted"),
        profile_dir: root.join("tests/fixtures/profile"),
        jfr: None,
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
            "--profile-dir" => a.profile_dir = PathBuf::from(val("--profile-dir")?),
            "--jfr" => a.jfr = Some(PathBuf::from(val("--jfr")?)),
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

/// 在 `tests/fixtures/profile/` 下找 GD-Pxx 的 collapsed 主文件。
fn find_collapsed(dir: &Path, id: &str) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        if !name.starts_with(id) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(p.join("raw")) else {
            continue;
        };
        for f in files.flatten() {
            let fp = f.path();
            if fp.extension().and_then(|s| s.to_str()) == Some("collapsed") {
                return Some(fp);
            }
        }
    }
    None
}

/// 找 `tests/fixtures/jfr/GD-S02-*/raw/recording.jfr`。
fn find_jfr(dir: &Path) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        if !name.starts_with("GD-S02") {
            continue;
        }
        let cand = p.join("raw/recording.jfr");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn wall_opts() -> collapsed::CollapsedOptions {
    collapsed::CollapsedOptions {
        profile_type: model::ProfileType::WallClockSampling,
        unit: model::WeightUnit::Millisecond,
        // GD-P13 meta.yaml 明写「weight = 墙钟毫秒」：配 `SampleCount` 语义会造出
        // 「毫秒的样本计数」这种非法权重（`unit_is_compatible` 直接拒）。
        semantics: model::WeightSemantics::WallTimeEstimate,
        ..Default::default()
    }
}

/// 手工变体各自需要的声明（§8.4：语义由外部声明给出，文本给不出）。
fn handcrafted_spec() -> Vec<(&'static str, collapsed::CollapsedOptions)> {
    vec![
        ("hc-01-inline-native.collapsed", Default::default()),
        ("hc-02-truncated-unwalkable.collapsed", Default::default()),
        ("hc-03-thread-prefix.collapsed", Default::default()),
        ("hc-04-malformed.collapsed", Default::default()),
        ("hc-05-wall-clock.collapsed", wall_opts()),
    ]
}

fn run(a: &Args, lines: &mut Vec<String>) -> Result<Poc05Report, String> {
    // --- 臂①：async-profiler 真实产物（本机不可得）--------------------------
    let async_profiler = None;

    // --- 臂②/③：合成 collapsed（GD-P12 CPU / GD-P13 wall）------------------
    let cpu_path = find_collapsed(&a.profile_dir, "GD-P12")
        .ok_or_else(|| "未找到 GD-P12 collapsed 夹具".to_string())?;
    let cpu_text = poc_05_profile::read(&cpu_path)?;
    let cpu = collapsed::parse(
        &cpu_text,
        &cpu_path.display().to_string(),
        &Default::default(),
    );

    // --- 臂③：手工变体 ---------------------------------------------------
    let mut hc: Vec<(String, collapsed::CollapsedOutcome)> = Vec::new();
    for (name, opts) in handcrafted_spec() {
        let p = a.fixtures.join(name);
        match poc_05_profile::read(&p) {
            Ok(text) => hc.push((name.to_string(), collapsed::parse(&text, name, &opts))),
            Err(e) => lines.push(format!("! 手工变体缺失：{e}（记入限制，不阻断）")),
        }
    }
    let mut issues: Vec<String> = Vec::new();

    // GD-P13（wall）在此一次性解析：既供 §8.5-4 的真实异型对照，也供 golden 对账。
    let wall = find_collapsed(&a.profile_dir, "GD-P13")
        .and_then(|p| poc_05_profile::read(&p).ok().map(|t| (p, t)))
        .map(|(p, t)| collapsed::parse(&t, &p.display().to_string(), &wall_opts()));

    // --- 臂②：JFR ExecutionSample（真实 JDK 21 产物）----------------------
    let jfr_path = a
        .jfr
        .clone()
        .or_else(|| find_jfr(&poc_05_profile::repo_root().join("tests/fixtures/jfr")));
    let arm = match jfr_path.as_deref() {
        Some(p) => match jfr::load(p) {
            Ok(arm) => {
                lines.push(format!(
                    "JFR 臂：{} 事件 / {} 条 jdk.ExecutionSample / state 分布 {:?}",
                    arm.events_total, arm.execution_samples, arm.state_histogram
                ));
                lines.push(format!(
                    "采样间隔：kind={:?} 值={:?}ns 实测中位={:?}ns（配对 {}）",
                    arm.interval.kind,
                    arm.interval.period_ns,
                    arm.interval.observed_median_ns,
                    arm.interval.observed_pairs
                ));
                if arm.interval.declared_differs_from_actual() {
                    lines.push("  ! 声明周期与实测周期不一致（已记为质量事实）".to_string());
                }
                for i in &arm.issues {
                    lines.push(format!("  ! {i}"));
                }
                for (t, fields) in &arm.field_probe {
                    lines.push(format!("  字段实形 {t}: {}", fields.join(", ")));
                }
                Some(arm)
            }
            Err(e) => {
                issues.push(format!("JFR 臂解析失败：{e}"));
                None
            }
        },
        None => {
            issues.push("未找到 GD-S02 recording.jfr：JFR 臂 NOT_RUN".to_string());
            None
        }
    };

    let hc_refs: Vec<(&str, &collapsed::CollapsedOutcome)> =
        hc.iter().map(|(n, o)| (n.as_str(), o)).collect();

    let meta = Meta {
        poc: "POC-05".into(),
        spec: "JPA-09-004 §8".into(),
        started_utc: utc(),
        git: git_head(),
        fixtures_dir: a.profile_dir.display().to_string(),
        jfr_file: jfr_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "（缺失）".into()),
    };

    let mut r = report::build(
        meta,
        &Inputs {
            async_profiler,
            collapsed: &cpu,
            handcrafted: &hc_refs,
            jfr: arm.as_ref(),
            declared_by: Some("tests/fixtures/profile/GD-P12*/meta.yaml + GD-P13*/meta.yaml"),
        },
    );
    r.limitations.append(&mut issues);
    r.overall = Poc05Report::overall(&r.gates, &r.arms);

    // --- Golden 表头对账 ---------------------------------------------------
    // 这步把「Stage 0.1 数据集」与「本轮解析器」接上：不一致则本轮结论作废，
    // 因为 POC-10 与产品侧回归都要拿同一批 golden 当唯一真相。
    let gdir = poc_05_profile::repo_root().join("tests/golden/profile");
    for (id, o) in [("GD-P12", Some(&cpu)), ("GD-P13", wall.as_ref())] {
        let Some(o) = o else { continue };
        let path = gdir.join(format!("{id}.yaml"));
        match poc_05_profile::read(&path)
            .ok()
            .and_then(|t| report::GoldenHeader::parse(&t))
        {
            Some(g) => {
                let c = report::golden_check(&g, o);
                if !c.ok() {
                    r.overall = Verdict::FAIL;
                    r.limitations.push(format!(
                        "golden {id} 与解析结果不一致（{}），本轮结论按 FAIL 处理",
                        c.mismatches.join(" / ")
                    ));
                }
                r.golden.push(c);
            }
            None => {
                r.overall = Verdict::FAIL;
                r.limitations
                    .push(format!("golden {id}.yaml 不可读或表头缺字段，无法对账"));
            }
        }
    }

    // 交叉核对：GD-P12 / GD-P13 的权威表头（tests/golden/profile/*.yaml）
    lines.push(format!("解析面：{}", r.facets.len()));
    lines.push(format!(
        "语义裁决：{:?}（basis={:?}）",
        r.call.profile_type, r.call.basis
    ));
    if let Some(x) = &r.call.overridden_name {
        lines.push(format!("  名字线索被推翻：{x}"));
    }
    let sess_cpu = report::session_of(&cpu);
    lines.push(format!(
        "统一模型：会话 {} · recording {} · 样本 {} · 缺陷 {}",
        sess_cpu.id,
        sess_cpu.recordings.len(),
        sess_cpu.samples.len(),
        sess_cpu.defects.len()
    ));
    if let Some(a2) = arm.as_ref() {
        let s = report::session_of_jfr(a2);
        lines.push(format!(
            "JFR 会话：profile_type={:?} basis={:?} 样本 {}",
            s.recordings[0].profile_type,
            s.recordings[0].profile_type_basis,
            s.samples.len()
        ));
        // §8.5-4 的真实两臂交叉：CPU(JFR) 与 wall(GD-P13) 不得相加
        if let Some(w) = wall.as_ref() {
            let v = s.may_sum_with(&report::session_of(w));
            lines.push(format!(
                "JFR(CPU) + GD-P13(wall) 相加判定：{}",
                match v {
                    report::SumVerdict::Allowed => "ALLOWED（缺陷！）".to_string(),
                    report::SumVerdict::Rejected(rs) => format!("REJECTED：{}", rs.join(" / ")),
                }
            ));
        }
    }
    Ok(r)
}

/// 内置字符串自检：不读任何夹具，证明解析与守卫逻辑本身成立。
fn selftest(lines: &mut Vec<String>) -> Result<Poc05Report, String> {
    let cpu = collapsed::parse(
        "main;a;b;c 10\nmain;a;b;d 5\ncom.acme.Svc.run;x 3\n",
        "inline-cpu",
        &Default::default(),
    );
    let hc = [
        (
            "hc-inline".to_string(),
            collapsed::parse(
                "main;jni;inline.java.util.HashMap_get 6\n",
                "i",
                &Default::default(),
            ),
        ),
        (
            "hc-unwalk".to_string(),
            collapsed::parse("main;[unknown];leaf 1\n", "u", &Default::default()),
        ),
        (
            "hc-malformed".to_string(),
            collapsed::parse("main;a\nmain;b zzz\nmain;;c 1\n", "m", &Default::default()),
        ),
    ];
    let wall = collapsed::parse("io-1;block;wait 500\n", "w", &wall_opts());

    lines.push(format!(
        "collapsed 自检：{} 样本 / {} 缺陷 / 权重 {} / 深度 {}~{}",
        cpu.samples.len(),
        cpu.defects.len(),
        cpu.weight_total,
        cpu.depth_min,
        cpu.depth_max
    ));
    lines.push(format!(
        "wall 自检：{} 样本 / 单位 {:?}（与 CPU 权重不可相加：{}）",
        wall.samples.len(),
        wall.samples[0].weight.unit,
        !wall.samples[0].weight.summable_with(&cpu.samples[0].weight)
    ));
    lines.push(format!(
        "畸形自检：{:?}",
        hc[2].1.defects.iter().map(|d| d.kind).collect::<Vec<_>>()
    ));

    // 可加性：跨类型拒、同型放
    let cross = report::session_of(&cpu).may_sum_with(&report::session_of(&wall));
    lines.push(format!("跨 profile_type 相加：{}", verdict_text(&cross)));
    let mut cpu2 = report::session_of(&cpu);
    cpu2.id = "cpu-2".into();
    cpu2.recordings[0].id = "cpu-2".into();
    cpu2.samples
        .iter_mut()
        .for_each(|s| s.recording_id = "cpu-2".into());
    lines.push(format!(
        "同型相加：{}",
        verdict_text(&report::session_of(&cpu).may_sum_with(&cpu2))
    ));

    // 计数区分
    let c = semantics::CountKinds::from_samples(&cpu.samples);
    lines.push(format!("计数：{}", c.claim()));
    assert_eq!(c.invocation_count, None, "Profile 数据不得产出调用次数");
    assert_eq!(c.sample_count, 3);
    assert_eq!(c.distinct_stack_count, 3);

    let hc_refs: Vec<(&str, &collapsed::CollapsedOutcome)> =
        hc.iter().map(|(n, o)| (n.as_str(), o)).collect();
    let meta = Meta {
        poc: "POC-05".into(),
        spec: "JPA-09-004 §8".into(),
        started_utc: utc(),
        git: git_head(),
        fixtures_dir: "（内置字符串）".into(),
        jfr_file: "（selftest 不读夹具）".into(),
    };
    let mut r = report::build(
        meta,
        &Inputs {
            async_profiler: None,
            collapsed: &cpu,
            handcrafted: &hc_refs,
            jfr: None,
            declared_by: Some("selftest 内置声明"),
        },
    );
    r.overall = Poc05Report::overall(&r.gates, &r.arms);
    r.limitations
        .push("selftest 不读夹具文件，用于门禁的无外部输入档".to_string());
    Ok(r)
}

fn verdict_text(v: &report::SumVerdict) -> String {
    match v {
        report::SumVerdict::Allowed => "ALLOWED".to_string(),
        report::SumVerdict::Rejected(rs) => format!("REJECTED：{}", rs.join(" / ")),
    }
}

fn exit_code(v: Verdict) -> i32 {
    match v {
        Verdict::PASS => 0,
        Verdict::CONDITIONAL => 2,
        Verdict::FAIL => 1,
        Verdict::NOT_RUN | Verdict::UNSUPPORTED => 3,
    }
}

fn main() -> std::process::ExitCode {
    let (cmd, args) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("参数错误：{e}");
            return std::process::ExitCode::from(3);
        }
    };
    let mut lines = Vec::new();
    let r = match cmd.as_str() {
        "run" => run(&args, &mut lines),
        "selftest" => selftest(&mut lines),
        other => Err(format!("未知子命令 {other}")),
    };
    match r {
        Err(e) => {
            eprintln!("{}", poc_05_profile::redact(&e));
            std::process::ExitCode::from(3)
        }
        Ok(rep) => {
            let text = rep.render();
            for l in &lines {
                println!("{}", poc_05_profile::redact(l));
            }
            for l in &text {
                println!("{}", l);
            }
            if let Some(p) = &args.console {
                let _ = std::fs::write(p, text.join("\n"));
            }
            if let Some(p) = &args.json {
                let _ = std::fs::write(p, rep.to_json());
            }
            println!("\n退出码 {}（{:?}）", exit_code(rep.overall), rep.overall);
            std::process::ExitCode::from(exit_code(rep.overall) as u8)
        }
    }
}
