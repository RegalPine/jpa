//! POC-09 CLI：`run` / `selftest` / `resource`。
//!
//! 退出码：0 全通过 / 2 有 CONDITIONAL、NOT_RUN（限制逐条披露）/ 1 有 FAIL。
//! 与 quality-gate 的 `run_poc` 判据配套：除了 rc，还要求判定表标题出现在日志里。

use std::path::PathBuf;
use std::process::exit;

use poc_09_objectgraph::run;

fn usage() -> ! {
    eprintln!("用法：");
    eprintln!("  poc-09-objectgraph run <hprof> --golden <yaml> [--ref-script <py>]");
    eprintln!("      [--policy strong|weak-in] [--header N] [--array-header N] [--synthetic]");
    eprintln!("      [--top N] [--census-json <file>] [--resource-log <file>] [--compare-policy]");
    eprintln!("  poc-09-objectgraph selftest");
    eprintln!("  poc-09-objectgraph resource [hprof...] [--quick] [--synthetic]");
    exit(64)
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(sub) = argv.first() else { usage() };
    let rest: Vec<String> = argv[1..].to_vec();
    let rc = match sub.as_str() {
        "run" | "selftest" => {
            let a = match run::parse_args(sub, &rest) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("参数错误：{e}");
                    usage()
                }
            };
            let (console, failed, not_run) = if sub == "run" {
                run::cmd_run(&a)
            } else {
                run::cmd_selftest()
            };
            println!("{console}");
            println!("SUMMARY|{sub}|failed={failed}|not_run={not_run}");
            if failed > 0 {
                1
            } else if not_run > 0 {
                2
            } else {
                0
            }
        }
        "resource" => {
            let mut files: Vec<PathBuf> = Vec::new();
            let mut argv2: Vec<String> = Vec::new();
            for t in &rest {
                if t.ends_with(".hprof") {
                    files.push(PathBuf::from(t));
                } else {
                    argv2.push(t.clone());
                }
            }
            let mut a = match run::parse_args("resource", &argv2) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("参数错误：{e}");
                    usage()
                }
            };
            if let Some(f) = files.first() {
                a.file = f.clone();
            }
            let (console, failed, not_run) = run::cmd_resource(&a, &files);
            println!("{console}");
            println!("SUMMARY|resource|failed={failed}|not_run={not_run}");
            if failed > 0 {
                1
            } else if not_run > 0 {
                2
            } else {
                0
            }
        }
        _ => usage(),
    };
    exit(rc)
}
