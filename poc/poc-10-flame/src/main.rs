//! POC-10 命令行入口。
//!
//! 退出码沿用既有门禁语义：`0`=PASS、`2`=CONDITIONAL（都算通过）、`1`=FAIL。
//! `selftest` 只跑小规模的表解析 + 守卫链路，用于质量门禁的防空跑校验。

use std::path::PathBuf;

use poc_05_profile::collapsed::CollapsedOptions;
use poc_05_profile::model::{ProfileType, WeightSemantics, WeightUnit};
use poc_10_flame::report::{self, render};

struct Args {
    golden_dir: PathBuf,
    profile_dir: PathBuf,
    json: Option<PathBuf>,
    console: Option<PathBuf>,
    frames: usize,
    scales: Vec<usize>,
    quick: bool,
}

fn parse_args(v: &[String]) -> Result<Args, String> {
    let root = poc_10_flame::repo_root();
    let mut a = Args {
        golden_dir: root.join("tests/golden/profile"),
        profile_dir: root.join("tests/fixtures/profile"),
        json: None,
        console: None,
        frames: 12,
        scales: vec![1_000, 10_000, 100_000, 1_000_000],
        quick: false,
    };
    let mut i = 0;
    while i < v.len() {
        match v[i].as_str() {
            "--json" => {
                i += 1;
                a.json = v.get(i).map(PathBuf::from);
            }
            "--console" => {
                i += 1;
                a.console = v.get(i).map(PathBuf::from);
            }
            "--frames" => {
                i += 1;
                a.frames = v
                    .get(i)
                    .and_then(|s| s.parse().ok())
                    .filter(|n| *n >= 2)
                    .ok_or("--frames 需要 >=2 的整数")?;
            }
            "--scales" => {
                i += 1;
                a.scales = v
                    .get(i)
                    .map(|s| {
                        s.split(',')
                            .filter_map(|x| x.trim().replace('_', "").parse::<usize>().ok())
                            .collect()
                    })
                    .unwrap_or_default();
                if a.scales.len() < 2 {
                    return Err("--scales 需要至少两个规模（逗号分隔）".into());
                }
            }
            "--quick" => a.quick = true,
            _ => return Err(format!("未知参数 {}", v[i])),
        }
        i += 1;
    }
    Ok(a)
}

fn wall_opts() -> CollapsedOptions {
    CollapsedOptions {
        profile_type: ProfileType::WallClockSampling,
        unit: WeightUnit::Millisecond,
        semantics: WeightSemantics::WallTimeEstimate,
        ..Default::default()
    }
}

/// 两份夹具的加载规格。口径必须与期望表的 `profile_type` / `unit` 逐字一致。
fn specs() -> Vec<(&'static str, &'static str, &'static str, CollapsedOptions)> {
    vec![
        (
            "GD-P12",
            "GD-P12-jdk21-macos-aarch64-cpu",
            "cpu.collapsed",
            CollapsedOptions::default(),
        ),
        (
            "GD-P13",
            "GD-P13-jdk21-macos-aarch64-wall",
            "wallclock.collapsed",
            wall_opts(),
        ),
    ]
}

fn load(a: &Args) -> Result<Vec<report::Source>, String> {
    let mut out = Vec::new();
    for (id, sub, file, opts) in specs() {
        let path = report::find(&a.profile_dir.join(sub), file)
            .or_else(|| report::find(&a.profile_dir, file))
            .ok_or_else(|| {
                format!(
                    "{id}：未在 {} 找到 {file}",
                    poc_05_profile::redact(&a.profile_dir.display().to_string())
                )
            })?;
        let g = a.golden_dir.join(format!("{id}.yaml"));
        if !g.is_file() {
            return Err(format!(
                "{id}：期望表 {} 不存在",
                poc_05_profile::redact(&g.display().to_string())
            ));
        }
        out.push(report::load_source(id, &path, &g, opts)?);
    }
    Ok(out)
}

fn emit(a: &Args, text: &str, json: &str) {
    if let Some(p) = &a.console {
        if std::fs::write(p, text).is_err() {
            eprintln!("console 证据写入失败：{}", p.display());
        }
    }
    if let Some(p) = &a.json {
        if std::fs::write(p, json).is_err() {
            eprintln!("JSON 证据写入失败：{}", p.display());
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mode = argv.first().map(String::as_str).unwrap_or("run");
    let a = match parse_args(&argv[1..]) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("参数错误：{e}");
            std::process::exit(1);
        }
    };

    let code = match mode {
        "selftest" => {
            let r = report::selftest();
            match r {
                Ok(rep) => {
                    let text = format!("[selftest]\n{}", render(&rep));
                    print!("{text}");
                    emit(&a, &text, &rep.to_json());
                    if rep.overall == poc_05_profile::report::Verdict::FAIL {
                        1
                    } else {
                        2
                    }
                }
                Err(e) => {
                    eprintln!("selftest 失败：{e}");
                    1
                }
            }
        }
        "run" => match load(&a) {
            Ok(sources) => {
                let scales: Vec<usize> = if a.quick {
                    a.scales.iter().copied().filter(|n| *n <= 10_000).collect()
                } else {
                    a.scales.clone()
                };
                let frames = if a.quick { a.frames.min(4) } else { a.frames };
                let rep = report::run(sources, frames, &scales, a.quick);
                let text = render(&rep);
                print!("{text}");
                emit(&a, &text, &rep.to_json());
                rep.exit_code()
            }
            Err(e) => {
                eprintln!("数据加载失败：{e}");
                1
            }
        },
        other => {
            eprintln!("未知子命令 {other}（可用：run | selftest）");
            1
        }
    };
    std::process::exit(code);
}
