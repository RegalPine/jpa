//! POC-14 D/E 臂的入口。用法：
//!
//! ```text
//! cargo run --offline --release --bin poc-14-diag-safety -- \
//!     [--out reports/data/POC-14-E-arm] \
//!     [--arm all|e1|e2|e3|cost] [--calls 100000] [--reps 5] [--jdk 21]
//! ```
//!
//! `--out` 的相对路径**不按当前目录解析**，而是锚到 `poc/`（见 `anchor_out`）——
//! `cargo run` 的子进程 CWD 取决于你在哪儿敲命令，早期写死 `../reports/data` 就会
//! 把证据静默归档到仓库根的 `reports/` 去（`poc-02` 已踩过一次）。
//!
//! 退出码：0 全测通过；2 环境不具备（SKIPPED）；1 判据不成立。见 `lib.rs` 头注释。

use std::path::{Path, PathBuf};
use std::process::Command;

use poc_14_diag_safety::agent::Plan;
use poc_14_diag_safety::{arms, jdk, EXIT_FAIL, EXIT_PASS, EXIT_SKIPPED};

fn main() {
    std::process::exit(run());
}

struct Args {
    arm: String,
    out: PathBuf,
    calls: usize,
    reps: usize,
    jdk_request: Option<String>,
}

/// 把相对路径锚到 `poc/`（本 crate 的上一级），与敲命令时的 CWD 无关。
fn anchor_out(manifest: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let starts_with_poc = matches!(
        p.components().next(),
        Some(std::path::Component::Normal(c)) if c == "poc"
    );
    if starts_with_poc {
        // 允许从仓库根抄来的写法：`poc/reports/data/...`。
        let repo = manifest.parent().and_then(|p| p.parent());
        if let Some(repo) = repo {
            return repo.join(p);
        }
    }
    match manifest.parent() {
        Some(poc_dir) => poc_dir.join(p),
        None => p.to_path_buf(),
    }
}

fn parse_args(manifest: &Path) -> Args {
    let argv: Vec<String> = std::env::args().collect();
    let mut a = Args {
        arm: "all".to_string(),
        out: anchor_out(manifest, "reports/data/POC-14-E-arm"),
        calls: 100_000,
        reps: 5,
        jdk_request: Some("21".to_string()),
    };
    let mut i = 1;
    while i < argv.len() {
        match argv[i].as_str() {
            "--arm" => {
                a.arm = argv.get(i + 1).cloned().unwrap_or_default();
                i += 1;
            }
            "--out" => {
                if let Some(v) = argv.get(i + 1) {
                    a.out = anchor_out(manifest, v);
                }
                i += 1;
            }
            "--calls" => {
                a.calls = argv
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(a.calls);
                i += 1;
            }
            "--reps" => {
                a.reps = argv
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(a.reps)
                    .max(1);
                i += 1;
            }
            "--jdk" => {
                a.jdk_request = argv.get(i + 1).cloned();
                i += 1;
            }
            other => {
                eprintln!("未知参数：{other}");
                std::process::exit(EXIT_FAIL);
            }
        }
        i += 1;
    }
    a
}

fn run() -> i32 {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let args = parse_args(&manifest);
    let Some(home) = jdk::locate(args.jdk_request.as_deref()) else {
        println!(
            "SKIPPED: 本机找不到满足请求的 JDK（request={:?}；POC14_JDK / JAVA_HOME / java_home 全部落空）",
            args.jdk_request
        );
        return EXIT_SKIPPED;
    };
    if jdk::jvmti_header(&home.home).is_none() {
        println!(
            "SKIPPED: {} 无 include/jvmti.h，编不出 agent",
            home.home.display()
        );
        return EXIT_SKIPPED;
    }
    let Some(dylib) = locate_dylib(&manifest) else {
        println!(
            "SKIPPED: 找不到 libjpa_agent_jvmti.dylib（先 `cargo build --offline -p jpa-agent-jvmti`，\
             或用 POC14_AGENT 指路）"
        );
        return EXIT_SKIPPED;
    };
    if let Err(e) = std::fs::create_dir_all(&args.out) {
        println!("FAIL: 建不出目录 {}：{e}", args.out.display());
        return EXIT_FAIL;
    }

    // 夹具：同一份源，两臂只差编译选项——E2 与 E1 的唯一差异必须是「有没有 LineNumberTable」。
    //
    // `-encoding UTF-8` 不是装饰：**JDK 8 的 javac 用平台默认字符集**，在 `LC_ALL=C`
    // 下就是 US-ASCII，而夹具注释里有中文，不显式指定就编不过（本轮 JDK 8 臂实测踩到）。
    // JDK 18+ 起 javac 默认 UTF-8，所以这一条只在旧臂上暴露。
    let src = manifest.join("java").join("TraceTarget.java");
    let g_dir = args.out.join("classes-g");
    let nog_dir = args.out.join("classes-nog");
    let encoding = |opt: &str| {
        vec![
            opt.to_string(),
            "-encoding".to_string(),
            "UTF-8".to_string(),
        ]
    };
    for (flags, dir) in [(encoding("-g"), &g_dir), (encoding("-g:none"), &nog_dir)] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            println!("FAIL: 建不出 {}：{e}", dir.display());
            return EXIT_FAIL;
        }
        let out = Command::new(home.javac())
            .args(&flags)
            .arg("-d")
            .arg(dir)
            .arg(&src)
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                println!(
                    "FAIL: javac {} 失败：{}",
                    flags.join(" "),
                    String::from_utf8_lossy(&o.stderr)
                );
                return EXIT_FAIL;
            }
            Err(e) => {
                println!("SKIPPED: javac 不可执行：{e}");
                return EXIT_SKIPPED;
            }
        }
    }
    // `-g` 与 `-g:none` 的产物字节差是「LineNumberTable 真的有无」的直接证据。
    let size_g = dir_size(&g_dir);
    let size_nog = dir_size(&nog_dir);
    println!(
        "夹具：{}（-g）vs {size_nog} B（-g:none）；JDK={}；agent={}",
        fmt_size(size_g),
        home.version,
        dylib.display()
    );

    let base = Plan {
        agent_dylib: dylib.clone(),
        class_dir: g_dir.clone(),
        main_class: "TraceTarget".into(),
        probe_class: "TraceTarget".into(),
        probe_name: "work".into(),
        probe_sig: "(I)J".into(),
        calls: 12,
        busy_ms: 1500,
        // E 臂不预热：E1 的判据是 `records == 2 * calls`，多一轮调用就多 24 条事件。
        warm_calls: 0,
    };

    let mut verdicts: Vec<arms::Verdict> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();

    if args.arm == "all" || args.arm == "e1" {
        match arms::e1(&home, &base, &args.out) {
            Ok(v) => verdicts.push(v),
            Err(e) => skipped.push(format!("E1: {e}")),
        }
    }
    if args.arm == "all" || args.arm == "e2" {
        let p = Plan {
            class_dir: nog_dir.clone(),
            calls: 12,
            // 必须给补扫留窗口：JVMTI 把 ClassLoad 发在类准备之前，探针的定论
            // 只能来自「类准备之后的那一次方法入口」——目标跑得太快就会停在
            // `pending`（未定论）而不是 `unsupported`（已定论不支持）。这一条本身就是
            // 一个必须被披露的语义（偏差 **D-209**）。窗口里跑的是**未被追踪**的
            // `tick()`，所以不会给 E2 的「零记录」判据掺进假事件。
            busy_ms: 1500,
            warm_calls: 0,
            agent_dylib: dylib.clone(),
            main_class: "TraceTarget".into(),
            probe_class: "TraceTarget".into(),
            probe_name: "work".into(),
            probe_sig: "(I)J".into(),
        };
        match arms::e2(&home, &p, &args.out) {
            Ok(v) => verdicts.push(v),
            Err(e) => skipped.push(format!("E2: {e}")),
        }
    }
    if args.arm == "all" || args.arm == "e3" {
        let p = Plan {
            calls: 20,
            busy_ms: 6000,
            ..base.clone()
        };
        match arms::e3(&home, &p, &args.out) {
            Ok(v) => verdicts.push(v),
            Err(e) => skipped.push(format!("E3: {e}")),
        }
    }
    if args.arm == "all" || args.arm == "cost" {
        match arms::cost(&home, &base, &args.out, args.calls, args.reps) {
            Ok(vs) => verdicts.extend(vs),
            Err(e) => skipped.push(format!("cost: {e}")),
        }
    }

    // 所有臂跑完、报告落盘之前统一洗（PD-55 的「任何出口之前必须先跑脱敏」）。
    let washed = redact_tree(&args.out);
    let report = serde_json::json!({
        "jdk_home": home.home,
        "jdk_version": home.version,
        "agent_dylib": dylib,
        "redacted_files": washed,
        "fixture_bytes": { "g": size_g, "nog": size_nog },
        "calls": args.calls,
        "reps": args.reps,
        "verdicts": verdicts,
        "skipped": skipped,
    });
    let report_path = args.out.join("POC-14-E-arm.json");
    if let Err(e) = std::fs::write(
        &report_path,
        redact(&serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string())),
    ) {
        println!("FAIL: 写报告失败：{e}");
        return EXIT_FAIL;
    }

    let mut failed = 0usize;
    for v in &verdicts {
        let ok = v.passed();
        if !ok {
            failed += 1;
        }
        println!(
            "{} {:<18} 判据 {} 条，未成立 {} 条",
            if ok { "PASS" } else { "FAIL" },
            v.arm,
            v.checks.len(),
            v.checks.iter().filter(|c| !c.ok).count()
        );
        for c in &v.checks {
            if !c.ok {
                println!("   ✗ {}：{}", c.name, c.evidence);
            }
        }
    }
    for s in &skipped {
        println!("SKIP {s}");
    }
    println!("报告：{}", report_path.display());
    if !skipped.is_empty() && verdicts.is_empty() {
        return EXIT_SKIPPED;
    }
    if failed > 0 {
        return EXIT_FAIL;
    }
    EXIT_PASS
}

/// agent 产物：`POC14_AGENT` 优先，其次产品 workspace 的 release / debug 目标目录。
fn locate_dylib(manifest: &Path) -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("POC14_AGENT") {
        let p = PathBuf::from(v);
        if p.exists() {
            return Some(p);
        }
    }
    let root = manifest.parent()?.parent()?;
    for profile in ["release", "debug"] {
        let p = root
            .join("target")
            .join(profile)
            .join("libjpa_agent_jvmti.dylib");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| std::fs::metadata(e.path()).ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

fn fmt_size(n: u64) -> String {
    format!("{n} B")
}

/// 归档件脱敏（偏差 **D-221**）：`/Users/<段>`、`/home/<段>` 一律洗成字面 `$HOME`，
/// 后半段路径保留——与 `scripts/quality-gate.sh` 的 `REDACT_RULES`（`s|/Users/[^/[:space:]":,;)]*|$HOME|g`）
/// 逐字对齐。规则一旦两处漂移，「门禁 15-redact-scan PASS」就不再证明证据件干净（PD-55 同族）。
///
/// 必须在**本进程写盘前**做而不是指望门禁：`java-*.err` 是子进程直接重定向落盘的，
/// 绝对路径（`-agentpath:` 回显、JVM 的 loaded dynamically 警告）从不经过这里的代码。
fn redact(text: &str) -> String {
    fn is_delim(c: char) -> bool {
        matches!(c, '/' | '\"' | ':' | ',' | ';' | ')') || c.is_whitespace()
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let prefix = if rest.starts_with("/Users/") || rest.starts_with("/home/") {
            7
        } else {
            0
        };
        if prefix == 0 {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        out.push_str("$HOME");
        let body = &rest[prefix..];
        let cut = body.find(is_delim).unwrap_or(body.len());
        rest = &body[cut..];
    }
    out
}

/// 收口脱敏：把 `dir` 下的文本件就地重写一遍（跳过二进制目录 `classes-*`）。
/// 返回洗过的文件数，供 stdout 披露——「脱敏跑过」这件事本身也要留证据（D-180）。
fn redact_tree(dir: &Path) -> usize {
    let mut washed = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue; // 非文本件（.class 等）不洗也不报错
        };
        let clean = redact(&raw);
        if clean != raw && std::fs::write(&path, &clean).is_ok() {
            washed += 1;
        }
    }
    washed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 上一版把产物写到了仓库根的 `reports/`（从 `poc/` 跑 `cargo run` 时
    /// `../reports/data` 正好解到那里）。这一条就是那个错误的回归保护。
    #[test]
    fn relative_out_is_anchored_to_poc_not_cwd() {
        let manifest = Path::new("/repo/poc/poc-14-diag-safety");
        assert_eq!(
            anchor_out(manifest, "reports/data/POC-14-E-arm"),
            PathBuf::from("/repo/poc/reports/data/POC-14-E-arm")
        );
        // 从仓库根抄来的写法也得落在同一个地方，不得变成 `poc/poc/...`。
        assert_eq!(
            anchor_out(manifest, "poc/reports/data/X"),
            PathBuf::from("/repo/poc/reports/data/X")
        );
        assert_eq!(
            anchor_out(manifest, "/tmp/whatever"),
            PathBuf::from("/tmp/whatever")
        );
    }

    /// D-221：拿本轮真机证据里的实际字样做正向断言——只洗掉用户名那一段，
    /// 后面的仓库相对路径是证据的可读性所在，不得连坐洗掉。
    #[test]
    fn redact_washes_home_prefix_and_keeps_the_rest() {
        assert_eq!(
            redact("/Users/alice/Documents/JPA/target/release/libjpa_agent_jvmti.dylib"),
            "$HOME/Documents/JPA/target/release/libjpa_agent_jvmti.dylib"
        );
        assert_eq!(redact("/home/bob/x"), "$HOME/x");
    }

    /// 终止符集合必须与门禁 sed 的字符类 `[^/[:space:]":,;)]` 一致：
    /// 多一个少一个都会造成「本件自认为洗干净了、扫描面仍报泄漏」（或反向的静默漏洗）。
    #[test]
    fn redact_stops_at_the_same_delimiters_as_the_gate_sed_rule() {
        assert_eq!(redact("\"/Users/alice\"").as_str(), "\"$HOME\"");
        assert_eq!(redact("path=/Users/alice:other"), "path=$HOME:other");
        assert_eq!(redact("/Users/alice,next"), "$HOME,next");
        assert_eq!(redact("/Users/alice;next"), "$HOME;next");
        assert_eq!(
            redact("(loaded /Users/alice/a.dylib)"),
            "(loaded $HOME/a.dylib)"
        );
        assert_eq!(redact("/Users/alice next"), "$HOME next");
    }

    /// 反例：不匹配的文本必须逐字不变。`/usr/` 与 `/Users/` 只差大小写，
    /// 把「保守起见多洗一点」写成代码就会破坏证据的可读性。
    #[test]
    fn redact_leaves_unrelated_text_untouched() {
        for s in [
            "/usr/bin/java",
            "/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home",
            "$HOME/already-washed",
            "",
            "phase=final ring=65536",
        ] {
            assert_eq!(redact(s), s, "不该被动：{s:?}");
        }
    }

    /// 幂等：收口脱敏与报告写出会叠加两次，第二次不得把 `$HOME` 再变形。
    #[test]
    fn redact_is_idempotent() {
        let once = redact("dylib=/Users/alice/Documents/JPA/target/a.dylib");
        assert_eq!(redact(&once), once);
        assert_eq!(once, "dylib=$HOME/Documents/JPA/target/a.dylib");
    }

    /// UTF-8 安全：证据件里有中文注释与 `→` 一类多字节字符，逐字节切片会 panic。
    #[test]
    fn redact_survives_multibyte_text() {
        let s = "夹具：/Users/alice/poc/中文 — 命中→上报 \u{1f600} \"/Users/alice\"";
        let r = redact(s);
        assert!(r.contains("夹具：$HOME/poc/中文"), "{r}");
        assert!(r.contains("\"$HOME\""), "{r}");
        assert!(r.contains('\u{1f600}'), "{r}");
    }
}
