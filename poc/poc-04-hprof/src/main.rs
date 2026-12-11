//! POC-04 命令行入口（quality-gate 的 23/23b 步骤调这两个子命令）。

use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ! {
    eprintln!(
        "用法：\n  poc-04-hprof run      [--root DIR] [--scale] [--top N] [--console FILE] [--json FILE]\n  poc-04-hprof selftest [--console FILE] [--json FILE]"
    );
    std::process::exit(64)
}

fn parse(
    args: &[String],
) -> (
    String,
    PathBuf,
    bool,
    usize,
    Option<PathBuf>,
    Option<PathBuf>,
) {
    let mut sub = String::new();
    let mut root = PathBuf::from(".");
    let mut scale = false;
    let mut top = 15usize;
    let mut console = None;
    let mut json = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "run" | "selftest" if sub.is_empty() => sub = a.clone(),
            "--root" => root = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--scale" => scale = true,
            "--top" => top = it.next().unwrap_or_else(|| usage()).parse().unwrap_or(15),
            "--console" => console = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--json" => json = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--help" | "-h" => usage(),
            other if sub.is_empty() => {
                eprintln!("未知子命令：{other}");
                usage()
            }
            other => {
                eprintln!("未知参数：{other}");
                usage()
            }
        }
    }
    (sub, root, scale, top, console, json)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (sub, root, scale, top, console, json) = parse(&args);
    let summary = match sub.as_str() {
        "run" => match poc_04_hprof::run(&root, scale, top) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("FAIL {e}");
                return ExitCode::from(1);
            }
        },
        "selftest" => poc_04_hprof::selftest(),
        _ => usage(),
    };
    print!("{}", summary.console);
    if let Some(p) = &console {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(p, &summary.console) {
            eprintln!("! 控制台产物写入失败 {p:?}: {e}");
        }
    }
    if let Some(p) = &json {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(p, &summary.json) {
            eprintln!("! JSON 产物写入失败 {p:?}: {e}");
        }
    }
    // 退出码纪律（沿用 P4 的 21/22 先例）：0 = 全通过；2 = 有 NOT_RUN/NOT_MEASURED
    //（夹具缺席的 CONDITIONAL）；1 = 真失败。门禁只接受 0 与 2。
    if summary.failed > 0 {
        ExitCode::from(1)
    } else if summary.not_run > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}
