//! `jpa memory` / `jpa gc` 命令组的端到端验收（P5 计划 §Stage 7.1，WP-P5-005~011 出口）。
//!
//! ## 为什么库层有 81 个 lib 测试还要在二进制上再跑
//!
//! `jpa-application` 的单测证的是服务判定本身；本文件证的是**判定能穿过
//! 「参数解析 → 服务调用 → 输出格式 → 退出码」这条真实链路到达用户**。中间任何一环
//! 丢字段（`--policy` 没接到、退出码被入口层硬编码 0）都不会让库测试变红。
//!
//! ## 红线断言是本文件的主角
//!
//! P5 计划裁定 §5 / §7 / Stage 5.3：**只出 LeakCandidate，不出「泄漏」结论**。
//! 这条纪律在文案层必须逐出口验证——parser、service、report 三层都过了线，
//! 但 CLI 的人读摘要自己拼字符串也可能把禁词写进去。
//!
//! ## 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `memory_analyze_parses_the_synthetic_dump_and_carries_the_summary` | §Stage 7.1 D-87 文件入口可用；解析计数与 golden 构造值一致 |
//! | `leak_candidates_carry_reason_and_disproof_and_never_say_leak` | Stage 5.3 候选双件套 + 文案红线逐出口验证 |
//! | `the_policy_knob_is_wired_through_and_rejects_unknown_labels` | --policy 接通 + 未知取值退 2 并列出合法集 |
//! | `memory_report_markdown_has_disclaimer_before_numbers` | Stage 7.2 报告免责声明在数字之前 |
//! | `memory_json_conflict_with_markdown_format_is_a_usage_error` | JPA-06-002 §23 --json 信封单一文档 |
//! | `gc_metrics_splits_arms_by_family_and_discloses_unknown` | §6.1 分臂出数 + Unknown 臂显式披露 + DISCLAIMER 进 caveats |
//! | `gc_metrics_empty_window_is_data_incomplete_not_zero` | 空集是合法答复，DataIncomplete 而非伪装 0 |
//! | `gc_report_markdown_never_merges_families` | 报告层同样分臂呈现 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// Stage 0.1 双臂合成件之一（identifier_size=8）。
const HPROF_ID8: &str = "hprof/synthetic/synthetic-h0-id8.hprof";
/// 合成 GC Log（带 G1 臂与大量事件）。
const GC_LOG: &str = "events/GD-P21-synthetic-gclog-columnar/raw/gc.log";

/// 合成件 `synthetic-h0-id8.hprof` 的期望退出码：**PARTIAL_SUCCESS(17)**，不是 0。
///
/// 该件 169 个节点里有 45 个不可达（44 真不可达 + 虚拟根），支配树判 `Degraded`。
/// **D-397**「exit_code 纳入支配树降级」之后，`decide_exit_code` 对任何非 `Accepted`
/// 的支配树一律退 `PartialSuccess`——与 `--policy` 无关（strong_only / strong_soft /
/// all_refs 实测都是 45 不可达 → 17）。旧断言写死「合法输入退出码 0」是 D-397 之前
/// 的口径；0 只在支配树 `Accepted` 时才出现。改这里的期望值前，先确认用例读到的
/// `data["dominator"]["verdict"]` 仍是 `Degraded`（否则是 fixture 变了，另当别论）。
const EXIT_PARTIAL_SUCCESS: i32 = 17;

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
    stdout: String,
}

impl Run {
    fn envelope(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout 必须是单一 JSON 文档: {error}\n{}", self.stdout))
    }

    fn data(&self) -> Value {
        self.envelope()["data"].clone()
    }
}

fn jpa() -> Command {
    Command::cargo_bin("jpa").expect("jpa 二进制可构建")
}

/// 一次调用的独立数据目录。
///
/// 不带 `--data-dir` 时 `jpa` 落回 `default_home().join(".jpa")`——机器上**真实的用户库**。
/// 本文件曾是 `app-cli/tests/` 里唯一不隔离的测试件（其余各件都带 `--data-dir`）：并发跑时
/// 多个 `jpa` 进程争同一个 `tasks.sqlite3`，Windows 的强制文件锁让迁移第一步就
/// `user_version 写入失败: database is locked`（退出码 15 STORAGE_FAILURE），而 Linux 的
/// POSIX 建议锁不会报——同一处隔离缺失在两个平台上的可见度不同（R-84「可编译≠可运行」）。
/// 顺带不再把临时件写进开发者 HOME。目录在本函数返回时删除：断言只读 stdout，
/// 子进程此时已退出，库连接也随之关闭。
fn isolated_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("临时数据目录可建")
}

fn run_memory_json(args: &[&str]) -> Run {
    let dir = isolated_dir();
    let assert = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("memory")
        .arg("analyze")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .args(args)
        .current_dir(repo_root())
        .assert()
        .success_or_display();
    let code = assert.get_output().status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    Run { code, stdout }
}

fn run_gc_json(args: &[&str]) -> Run {
    let dir = isolated_dir();
    let assert = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("gc")
        .arg("metrics")
        .arg("--file")
        .arg(fixture(GC_LOG))
        .args(args)
        .current_dir(repo_root())
        .assert()
        .success_or_display();
    let code = assert.get_output().status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    Run { code, stdout }
}

trait AssertExt {
    fn success_or_display(self) -> assert_cmd::assert::Assert;
}

impl AssertExt for assert_cmd::assert::Assert {
    fn success_or_display(self) -> assert_cmd::assert::Assert {
        self
    }
}

// ---------------------------------------------------------------------------
// jpa memory analyze
// ---------------------------------------------------------------------------

#[test]
fn memory_analyze_parses_the_synthetic_dump_and_carries_the_summary() {
    let run = run_memory_json(&["--top", "5"]);
    // 退出码不是 0：合成件 45/169 不可达 → 支配树 Degraded → D-397 退 PARTIAL_SUCCESS。
    // 这条与下面的 dominator.verdict 互锁——verdict 若变 Accepted，本断言会先红，提示 fixture 变了。
    assert_eq!(
        run.code, EXIT_PARTIAL_SUCCESS,
        "支配树降级应退 PARTIAL_SUCCESS(17)，实得 {}: {}",
        run.code, run.stdout
    );
    let data = run.data();
    // golden synthetic-h0-id8.expected.yaml：instances=106 / obj_arrays=18 /
    // primitive_arrays=15 / class_dumps=29 / root 记录=27 / 根对象=24。
    // 这些数字来自构造（gen-synthetic-hprof.py），不是印象值。
    assert_eq!(data["parse"]["instance_dumps"], 106);
    assert_eq!(data["parse"]["object_arrays"], 18);
    assert_eq!(data["parse"]["primitive_arrays"], 15);
    assert_eq!(data["parse"]["class_dumps"], 29);
    assert_eq!(data["parse"]["gc_roots"], 27);
    // 图阶段：168 个真实对象 + 1 个支配树虚拟根 = 169。
    assert_eq!(data["graph"]["node_count"], 169);
    assert_eq!(data["graph"]["root_count"], 24);
    assert_eq!(data["graph"]["policy"], "StrongOnly");
    assert_eq!(data["graph"]["verdict"], "Accepted");
    // 支配树：golden reachable=124；45 = 44 unreachable + 虚拟根。
    assert_eq!(data["dominator"]["reachable_nodes"], 124);
    assert_eq!(data["dominator"]["unreachable_nodes"], 45);
    // 与上面的退出码互锁：正是这个 Degraded 让 decide_exit_code 退 PARTIAL_SUCCESS(17)。
    assert!(
        data["dominator"]["verdict"]
            .as_str()
            .is_some_and(|v| v.starts_with("Degraded")),
        "支配树必须判 Degraded（退出码 17 的前提）: {}",
        data["dominator"]["verdict"]
    );
    // Top-N：--top 生效（不超过 N），但真实行数由 dump 里的 class 分组数决定
    //（合成件只有 2 个可分组 class：索引 0 与未映射类）。
    let top = data["top_classes"]
        .as_array()
        .map(Vec::len)
        .expect("top_classes 数组存在");
    assert!((1..=5).contains(&top), "--top 5 必须生效（实际 {top}）");
    // dataset_id 在文件入口（D-87）下必须是 null，而不是编一个假 ID。
    assert!(data["dataset_id"].is_null());
}

#[test]
fn leak_candidates_carry_reason_and_disproof_and_never_say_leak() {
    let run = run_memory_json(&[]);
    let data = run.data();
    let candidates = data["leak_candidates"].as_array().expect("候选数组存在");
    // 文案红线：任何字段都不允许出现结论级禁词（Stage 5.3）。
    for c in candidates {
        for key in ["heuristic", "confidence", "reason", "disproof"] {
            let text = c[key].as_str().unwrap_or_default().to_ascii_lowercase();
            for forbidden in [
                "内存泄漏",
                "确认为泄漏",
                "is a leak",
                "memory leak",
                "确认泄漏",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "候选 {key} 越过红线（出现 {forbidden}）: {text}"
                );
            }
        }
        // 候选双件套：依据 + 反证逐条必备（允许空，但字段必须在）。
        assert!(c["reason"].is_string(), "reason 字段必须在: {c}");
        assert!(c["disproof"].is_string(), "disproof 字段必须在: {c}");
    }
    // 引用强度分布必须披露（JPA-02-004 §4.3）。
    assert!(
        data["strength_counts"].is_object(),
        "strength_counts 必须进 JSON"
    );
}

#[test]
fn the_policy_knob_is_wired_through_and_rejects_unknown_labels() {
    // 合法标签：strong_soft 接通后 policy 字段必须反映出来。
    let run = run_memory_json(&["--policy", "strong_soft"]);
    // 退出码仍是 PARTIAL_SUCCESS：换 policy 不改变合成件 45 不可达 → 支配树 Degraded 的事实。
    assert_eq!(
        run.code, EXIT_PARTIAL_SUCCESS,
        "strong_soft 下支配树仍降级 → PARTIAL_SUCCESS(17)"
    );
    assert_eq!(run.data()["graph"]["policy"], "StrongSoft");
    // 连字符写法同收（CLI 层归一化，不逼用户背下划线）。
    let run = run_memory_json(&["--policy", "all-refs"]);
    assert_eq!(run.data()["graph"]["policy"], "AllReferences");
    // 未知标签：退 2 + 列出合法集（JPA-06-002 §23 参数错误必须可行动）。
    let dir = isolated_dir();
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("memory")
        .arg("analyze")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .arg("--policy")
        .arg("custom")
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(out.status.code(), Some(2), "custom 不是内建策略");
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("错误信封是 JSON");
    let message = envelope["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("strong_only"),
        "错误必须列出合法集: {message}"
    );
    assert!(
        message.contains("all_refs"),
        "错误必须列出合法集: {message}"
    );
}

#[test]
fn memory_report_markdown_has_disclaimer_before_numbers() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("memory")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    // report 出口同样透传分析层的 PARTIAL_SUCCESS（支配树 Degraded），不是 0。
    assert_eq!(
        out.status.code(),
        Some(EXIT_PARTIAL_SUCCESS),
        "报告出口应透传 PARTIAL_SUCCESS(17)"
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let disclaimer = text.find("## 免责声明").expect("免责声明段存在");
    let summary = text.find("## 摘要").expect("摘要段存在");
    assert!(disclaimer < summary, "免责声明必须在数字之前");
    assert!(text.contains("堆快照的静态视图"));
    assert!(text.contains("LeakCandidate"));
    // Markdown 也必须守住红线。
    assert!(!text.contains("已确认内存泄漏"));
}

#[test]
fn memory_json_conflict_with_markdown_format_is_a_usage_error() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("memory")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .arg("--format")
        .arg("markdown")
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(
        out.status.code(),
        Some(2),
        "--json 与 --format markdown 冲突是用法错误"
    );
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("错误信封是 JSON");
    assert!(envelope["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("--format json"),);
}

// ---------------------------------------------------------------------------
// jpa gc metrics
// ---------------------------------------------------------------------------

#[test]
fn gc_metrics_splits_arms_by_family_and_discloses_unknown() {
    let run = run_gc_json(&[]);
    let data = run.data();
    // 合成 GC Log 的 collector 字段可归族（G1）+ 有识别不了的记录。
    let arms = data["arms"].as_array().expect("arms 数组存在");
    assert!(!arms.is_empty(), "合成日志必须出至少一个臂");
    let families: Vec<&str> = arms.iter().filter_map(|a| a["family"].as_str()).collect();
    assert!(
        families.contains(&"G1"),
        "合成日志的 G1 臂必须出现: {families:?}"
    );
    assert!(
        families.contains(&"Unknown"),
        "识别不了的记录必须落 Unknown 臂，绝不默认 Serial: {families:?}"
    );
    // 每个臂至少有 event_count；G1 臂的 cause 分布必须是字符串标签。
    for arm in arms {
        assert!(arm["event_count"].as_u64().unwrap_or(0) > 0);
        if let Some(causes) = arm["cause_counts"].as_array() {
            for pair in causes {
                assert!(pair[0].is_string(), "cause 标签必须是字符串: {pair}");
            }
        }
    }
    // DISCLAIMER 原文必须进 caveats（Stage 6.2 硬纪律）。
    let caveats = data["caveats"].as_array().expect("caveats 数组存在");
    assert!(
        caveats.iter().any(|c| {
            c.as_str()
                .is_some_and(|text| text.contains("不构成因果判定"))
        }),
        "DISCLAIMER 原文必须进 caveats"
    );
    // 窗口未声明是 Partial，不是 Success。
    assert_eq!(data["exit_code"], "PARTIAL_SUCCESS");
}

#[test]
fn gc_metrics_empty_window_is_data_incomplete_not_zero() {
    // 窗口设成远古时段：全部事件落在窗外，仍必须给结构化答复。
    let run = run_gc_json(&["--window-start", "1000", "--window-end", "2000"]);
    assert_eq!(run.code, 12, "空集是 DataIncomplete，不是解析失败");
    let data = run.data();
    assert_eq!(data["analyzed_events"], 0);
    assert_eq!(data["exit_code"], "DATA_INCOMPLETE");
    let caveats = data["caveats"].as_array().expect("caveats 数组存在");
    assert!(
        caveats
            .iter()
            .any(|c| c.as_str().is_some_and(|t| t.contains("事件样本 = 0"))),
        "空集必须在 caveats 里说明"
    );
}

#[test]
fn gc_report_markdown_never_merges_families() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("gc")
        .arg("--file")
        .arg(fixture(GC_LOG))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(out.status.code(), Some(17), "窗口未声明 = Partial");
    let text = String::from_utf8_lossy(&out.stdout);
    // 分臂表格：每行一个 family，不合并（JPA-08-002）。
    assert!(text.contains("| G1 |"), "G1 臂必须独立成行");
    assert!(text.contains("| Unknown |"), "Unknown 臂必须独立成行");
    // 免责声明 + 统计窗口段齐备。
    assert!(text.contains("## 免责声明"));
    assert!(text.contains("## 统计窗口"));
    assert!(text.contains("window_start_ms = N/A"));
}
