//! **R6** 的入口侧回归：Windows 控制台码页切换必须是**条件性**的（痛点 18 的降级方案）。
//!
//! # 这一组用例钉的是「不伤害」而不是「切得动」
//!
//! 计划 R6 的回归点写的是两条既有基线：`parity.rs` 的「stdout 单一 JSON + stderr 为空」
//! 与 CI 三平台字节输出不变。本文件把它们拆成能被指名道姓反驳的三条：
//!
//! 1. **stdout 被重定向时一个字节都不动**——R6 的闸门必须认得出管道；
//! 2. **`JPA_FORCE_UTF8_CONSOLE=1` 也不得改变机器输出**——逃生口只影响显示，
//!    不能成为第二条通往「stdout 混进人读文本」的路；
//! 3. **`--out` 落盘是 UTF-8 无 BOM**——这才是痛点 18 的正解，控制台切换只是兜底。
//!
//! 真机上「tty + 非 UTF-8 码页 ⇒ 切到 65001」这一段依赖交互式控制台，CI 上拿不到
//! tty，因此它的判据以 [`jpa_kernel::should_switch`] 的真值表形式在 kernel 单测里钉住
//! （`console::tests::the_gate_requires_a_codepage_utf8_gap_and_a_reason`），
//! 本文件不假装能测到它。
//!
//! # 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `a_redirected_stdout_gets_no_extra_bytes_and_no_hint` | 重定向 ⇒ stdout 原样 + stderr 无编码提示 |
//! | `the_force_switch_does_not_touch_machine_readable_output` | 强制开关下 `--json` 仍是单一文档、stderr 仍无提示 |
//! | `out_files_are_utf8_without_a_bom` | 报告落盘一律 UTF-8 无 BOM（人读侧的正解） |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

const HPROF_ID8: &str = "hprof/synthetic/synthetic-h0-id8.hprof";
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

struct Run {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl Run {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// `env` 参数按 (k, v) 追加到进程环境——强制档要靠它。
fn jpa(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jpa"));
    cmd.arg("--data-dir").arg(dir);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let output = cmd.args(args).output().expect("jpa 二进制可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// `assert_cmd` 默认把 stdout 接到管道，因此这里的 `is_terminal()` 恒为 `false`——
/// 正是本文件要利用的条件：不需要伪造 tty，也能证明「重定向不切」。
#[test]
fn a_redirected_stdout_gets_no_extra_bytes_and_no_hint() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let dump = fixture(THREAD_DUMP);
    let run = jpa(
        dir.path(),
        &[
            "report",
            "thread",
            "--file",
            &dump.display().to_string(),
            "--format",
            "markdown",
        ],
        &[],
    );
    assert!(
        matches!(run.code, 0 | 17),
        "线程报告在基线夹具上应退 0/17，实得 {}：\n{}",
        run.code,
        run.stderr
    );
    // 提示只在真实终端上给：管道里多一行 stderr 就会破 parity 的「stderr 为空」
    assert!(
        !run.stderr.contains("提示：") && !run.stderr.contains("--out FILE"),
        "重定向时不得写编码提示：\n{}",
        run.stderr
    );
    // stdout 必须是干净的正文，首行就是报告的 H1
    let text = run.text();
    assert!(
        text.starts_with("# JPA ") || text.starts_with("{"),
        "stdout 首部出现了非正文内容：\n{}",
        text.chars().take(120).collect::<String>()
    );
    assert!(
        text.chars().any(|ch| ch as u32 >= 0x4E00),
        "中文正文原样进 stdout（R6 不改字节）：\n{}",
        text.chars().take(120).collect::<String>()
    );
}

#[test]
fn the_force_switch_does_not_touch_machine_readable_output() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let dump = fixture(HPROF_ID8);
    let run = jpa(
        dir.path(),
        &[
            "--json",
            "report",
            "memory",
            "--file",
            &dump.display().to_string(),
            "--top",
            "5",
            "--format",
            "json",
        ],
        &[("JPA_FORCE_UTF8_CONSOLE", "1")],
    );
    assert!(
        matches!(run.code, 0 | 17),
        "强制档不得改变退出码，实得 {}：\n{}",
        run.code,
        run.stderr
    );
    let doc: Value = serde_json::from_slice(&run.stdout)
        .unwrap_or_else(|error| panic!("强制档下 stdout 仍是单一 JSON 文档: {error}"));
    assert_eq!(doc["kind"], "jpa-memory-report");
    assert!(
        !run.stderr.contains("提示："),
        "提示的闸门是 tty，不是强制开关：\n{}",
        run.stderr
    );
}

#[test]
fn out_files_are_utf8_without_a_bom() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 路径字符串先绑定到局部变量：写 `&fixture(..).display().to_string()` 借的是
    // 语句级临时量，跳出那一行就是空悬引用。
    let hprof = fixture(HPROF_ID8);
    let hprof_arg = hprof.display().to_string();
    let dump = fixture(THREAD_DUMP);
    let dump_arg = dump.display().to_string();
    let cases: [(&str, Vec<&str>); 2] = [
        (
            "memory.md",
            vec![
                "report", "memory", "--file", &hprof_arg, "--top", "5", "--format", "markdown",
            ],
        ),
        (
            "thread.md",
            vec![
                "report", "thread", "--file", &dump_arg, "--format", "markdown",
            ],
        ),
    ];
    for (name, args) in cases {
        let out = dir.path().join(name);
        let out_arg = out.display().to_string();
        let mut argv = args.clone();
        argv.extend(["--out", &out_arg]);
        let run = jpa(dir.path(), &argv, &[]);
        assert!(
            matches!(run.code, 0 | 17),
            "{name} 的上游命令应退 0/17，实得 {}：\n{}",
            run.code,
            run.stderr
        );
        let bytes = std::fs::read(&out).unwrap_or_else(|err| panic!("{name} 应落盘: {err}"));
        assert!(
            !bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
            "{name} 带了 UTF-8 BOM——下游 grep/pandoc 会把首行当乱码"
        );
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|err| panic!("{name} 必须是 UTF-8（痛点 18 的正解）: {err}"));
        assert!(
            text.starts_with("# JPA "),
            "{name} 首行应是报告 H1：\n{}",
            text.chars().take(80).collect::<String>()
        );
    }
}
