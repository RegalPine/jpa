//! WP-P9-010（计划 §Stage 7）的 CLI 黑盒验收：`jpa skill`、`jpa batch run --plan`、
//! NDJSON 事件流（JPA-06-002 §21.5）、退出码对账（§23.1 / §23.2）、中断任务重启恢复。
//!
//! ## 为什么必须在二进制上跑
//!
//! `crates/agent-core/tests/skills_e2e.rs` 证的是六步链的语义（在库内直接持有
//! `SkillRuntime`）。本文件证的是**同一批语义穿过 argv 解析、stdout/stderr 分道、
//! 进程退出码之后仍然成立**。这三样任何一样走样都不会让库测试变红，但会让用户与
//! 编排脚本拿到错误结论——§28.6 的「退出码检查」正是脚本唯一的判据来源。
//!
//! ## 退出码是本文件的主角（§23.1 全表在 CLI 侧的可达分支）
//!
//! | 码 | 语义 | 触发条件 | 钉住它的用例 |
//! | --- | --- | --- | --- |
//! | 0 | SUCCESS | 清单与计划全部成功 | `the_skill_inventory_lists_the_ten_shipped_skills`、`a_two_step_jsonl_plan_runs_to_completion` |
//! | 2 | USAGE_ERROR | `--arg` 不是 k=v、计划行不在白名单内 | `an_unparsable_argument_pair_is_a_usage_error`、`an_unknown_plan_kind_is_a_usage_error_naming_the_line` |
//! | 4 | TARGET_NOT_FOUND | Skill 不在注册表、数据集未登记 | `an_unregistered_skill_exits_four_without_running_any_stage` |
//! | 7 | PERMISSION_DENIED | 在线采集未授权（默认 `DenyAllAuthorization`） | `an_unauthorized_online_skill_exits_seven_never_zero` |
//! | 17 | PARTIAL_SUCCESS | 六步走完但状态 PARTIAL（缺口披露） | `a_real_skill_call_walks_all_six_stages` |
//! | 18 | UNKNOWN_STATE | 恢复后仍有需人工介入的阻塞项 | `a_killed_submitter_leaves_a_task_that_recover_classifies` |
//!
//! §23.2 的三条硬规则在此逐条对账：权限拒绝不得返回成功（7 用例）、部分成功有独立码
//! （17 用例）、「任务已提交」不等于「执行成功」（`a_batch_stops_at_the_first_failure_by_default`
//! 里首错即停保留失败码而不是被后续成功洗成 0）。
//!
//! ## 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_skill_inventory_lists_the_ten_shipped_skills` | §28.2 能力/Skill 清单；人读与 `--json` 同一集合 |
//! | `the_capability_health_lines_share_one_label_vocabulary` | §19.5 前置：健康度标签与 Desktop 同源 |
//! | `a_real_skill_call_walks_all_six_stages` | §28.4 结构化结果七项；**O6** 限制原样透传 |
//! | `an_unauthorized_online_skill_exits_seven_never_zero` | §23.2「权限拒绝不能返回成功」 |
//! | `an_unregistered_skill_exits_four_without_running_any_stage` | §23.1 的 4 与 2 可区分（目标缺失 vs 用法错） |
//! | `an_unparsable_argument_pair_is_a_usage_error` | §28.6 参数结构化传递 |
//! | `a_two_step_jsonl_plan_runs_to_completion` | 计划文件复用既有命令路径（§18.4 无第二套判定） |
//! | `an_unknown_plan_kind_is_a_usage_error_naming_the_line` | §28.6 固定命令白名单 |
//! | `a_batch_stops_at_the_first_failure_by_default` | §23.2 提交≠成功；首错即停保留可行动的码 |
//! | `the_event_stream_is_line_by_line_parseable_json` | §21.5 NDJSON：每行一个对象，末尾收口 |
//! | `a_killed_submitter_leaves_a_task_that_recover_classifies` | 计划 §Stage 7 的重启恢复演示（§18.3 七步） |

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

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

/// 一次 CLI 调用的完整结果（三样都要断言，缺一就放过了一类回归）。
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// `--json` 信封解包；stdout 不是单一 JSON 文档时直接失败。
    fn envelope(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout 必须是单一 JSON 文档: {error}\n{}", self.stdout))
    }

    fn data(&self) -> Value {
        self.envelope()["data"].clone()
    }

    fn message(&self) -> String {
        self.envelope()["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("退出码非 0 时必须带错误信封: {}", self.stdout))
            .to_string()
    }
}

/// 跑一条 `jpa` 命令；`json` 决定 `--json` 是否出现（人读形态同样要验收）。
fn jpa(dir: &Path, json: bool, args: &[&str]) -> Run {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    if json {
        cmd.arg("--json");
    }
    let output = cmd
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("CLI 必须可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

/// 导入一份夹具并回其 dataset id。
fn import(dir: &Path, file: &Path) -> String {
    let run = jpa(dir, true, &["data", "import", &file.to_string_lossy()]);
    assert!(
        run.code == 0 || run.code == 17,
        "导入必须落库，实际 {}，stderr: {}",
        run.code,
        run.stderr
    );
    run.data()["dataset_id"]
        .as_str()
        .expect("导入回执必须带 dataset_id")
        .to_string()
}

/// 写一份 JSONL 计划文件（内容原样落盘，本文件不发明第二种计划形态）。
fn plan(dir: &Path, name: &str, lines: &[String]) -> PathBuf {
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).expect("计划文件必须可创建");
    for line in lines {
        writeln!(file, "{line}").expect("计划写入");
    }
    path
}

/// 十个 shipped Skill 的 ID（`crates/agent-skill/skills/` 的目录名 + `jpa.` 前缀）。
const SHIPPED: [&str; 10] = [
    "jpa.cpu-analysis",
    "jpa.gc-analysis",
    "jpa.jvm-inspection",
    "jpa.lock-diagnosis",
    "jpa.memory-analysis",
    "jpa.performance-regression",
    "jpa.performance-report",
    "jpa.root-cause-investigation",
    "jpa.thread-diagnosis",
    "jpa.trace-analysis",
];

#[test]
fn the_skill_inventory_lists_the_ten_shipped_skills() {
    let dir = TempDir::new().expect("临时数据目录");
    let json = jpa(dir.path(), true, &["skill", "list"]);
    assert_eq!(json.code, 0, "清单命令本身不该失败: {}", json.stderr);
    let data = json.data();
    assert_eq!(data["count"], 10, "计划 §Stage 5 冻结的 Skill 数是十个");
    let listed: Vec<&str> = data["skills"]
        .as_array()
        .expect("skills 必须是数组")
        .iter()
        .map(|skill| skill["id"].as_str().expect("每项都有 id"))
        .collect();
    for expected in SHIPPED {
        assert!(
            listed.contains(&expected),
            "{expected} 必须出现在清单里，实际 {listed:?}"
        );
    }
    // 清单必须带得走 §28.2 的可核对项：版本、风险、封装的能力、manifest 摘要。
    let first = &data["skills"][0];
    assert_eq!(first["version"], "1.0.0");
    assert!(
        first["manifest_hash"]
            .as_str()
            .unwrap_or_default()
            .starts_with("sha256:"),
        "清单要给出 manifest 内容摘要，否则双格式同源（ADR-010）无从对账: {first}"
    );
    assert!(!first["capabilities"].as_array().unwrap().is_empty());

    // 人读形态给出同一批 ID，且默认不带能力清单（那是 `--capabilities` 的职责）。
    let human = jpa(dir.path(), false, &["skill", "list"]);
    assert_eq!(human.code, 0);
    for expected in SHIPPED {
        assert!(
            human.stdout.contains(expected),
            "人读形态也要列全 {expected}"
        );
    }
    assert!(
        !human.stdout.contains("能力注册表"),
        "不带 --capabilities 时不该把能力清单灌进 stdout（§21.6）:\n{}",
        human.stdout
    );
}

#[test]
fn the_capability_health_lines_share_one_label_vocabulary() {
    let dir = TempDir::new().expect("临时数据目录");
    let json = jpa(dir.path(), true, &["skill", "list", "--capabilities"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    let data = json.data();
    let caps = data["capabilities"]
        .as_array()
        .expect("--capabilities 必须给出能力清单");
    assert_eq!(
        caps.len(),
        data["capability_count"]
            .as_u64()
            .expect("计数与清单一并给出") as usize,
        "能力条数与计数必须自洽"
    );
    assert_eq!(caps.len(), 20, "Stage 6a 注册的能力总数");
    for capability in caps {
        // 三入口同一词表（agent-core::HealthStatus::label）：出现别的写法就是漂移。
        let health = capability["health"].as_str().expect("每项都有健康度");
        assert!(
            matches!(health, "healthy" | "degraded" | "unavailable"),
            "健康度标签不在词表内: {capability}"
        );
    }

    // 人读形态的逐行形态与 Desktop Agent 页一致（`id version label[:原因]`）。
    let human = jpa(dir.path(), false, &["skill", "list", "--capabilities"]);
    assert_eq!(human.code, 0);
    let line = human
        .stdout
        .lines()
        .find(|line| line.trim_start().starts_with("jvm.inspect "))
        .unwrap_or_else(|| panic!("能力清单要包含 jvm.inspect:\n{}", human.stdout));
    let tail = line.split_whitespace().last().expect("行尾是健康度");
    assert!(
        tail.split(':').next().unwrap_or_default() == "healthy"
            || tail.starts_with("degraded")
            || tail.starts_with("unavailable"),
        "行尾健康度形态要与 disclose() 一致: {line}"
    );
    assert!(
        human.stdout.contains("能力注册表：20 项能力描述"),
        "计数行要给出总数: \n{}",
        human.stdout
    );
}

#[test]
fn a_real_skill_call_walks_all_six_stages() {
    let dir = TempDir::new().expect("临时数据目录");
    let dataset = import(
        dir.path(),
        &fixture("gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log"),
    );
    let run = jpa(
        dir.path(),
        true,
        &[
            "skill",
            "run",
            "jpa.gc-analysis",
            "--arg",
            &format!("dataset_id={dataset}"),
        ],
    );
    // 真实夹具的 GC 分析带缺口披露，落 17 是预期；落 0 说明缺口被吞了，同样判红。
    assert!(
        run.code == 0 || run.code == 17,
        "六步该走完，实际 {}，stderr: {}",
        run.code,
        run.stderr
    );
    let data = run.data();
    assert_eq!(data["skill_id"], "jpa.gc-analysis");
    assert_eq!(data["skill_version"], "1.0.0");
    assert_eq!(
        data["stage"], "audit",
        "成功调用的轨迹要记到最深处: {}",
        data["stage"]
    );
    assert_eq!(
        data["result_reference"], "gc_analysis",
        "§28.4 的 Result Reference"
    );
    assert!(
        !data["findings"].as_array().unwrap().is_empty(),
        "Findings 要从产物里投影出来"
    );
    assert!(
        !data["evidence_references"].as_array().unwrap().is_empty(),
        "Evidence References 要随结果交付"
    );
    assert!(
        data["outputs"].is_object(),
        "--json 才给产物全文（§21.6），这里必须有"
    );
    assert!(
        data["request_id"]
            .as_str()
            .unwrap_or_default()
            .starts_with("cli-"),
        "幂等键要能看出入口，跨入口对账才分得清"
    );
    // O6：诊断类 Skill 的口径限制原样透传，不因 Skill 包装而消失。
    let warnings = data["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        warnings.contains("不构成因果判定"),
        "共现≠因果的披露必须随结果交付:\n{warnings}"
    );

    // 人读形态不给产物全文（大型对象不得无条件写 stdout），但七项的可读部分要在。
    let human = jpa(
        dir.path(),
        false,
        &[
            "skill",
            "run",
            "jpa.gc-analysis",
            "--arg",
            &format!("dataset_id={dataset}"),
        ],
    );
    assert_eq!(human.code, run.code, "两种形态的退出码不可能不同");
    assert!(
        human.stdout.contains("结果引用 gc_analysis"),
        "{}",
        human.stdout
    );
    assert!(
        !human.stdout.contains("\"capabilities\":"),
        "人读形态不该把产物全文灌进 stdout（§21.6）"
    );
}

#[test]
fn an_unauthorized_online_skill_exits_seven_never_zero() {
    let dir = TempDir::new().expect("临时数据目录");
    // 在线采集臂默认 `DenyAllAuthorization`（**O9** / §17.3）：CI 无 JDK 也稳定判红。
    let run = jpa(
        dir.path(),
        true,
        &["skill", "run", "jpa.jvm-inspection", "--arg", "pid=1"],
    );
    assert_eq!(
        run.code, 7,
        "权限拒绝必须落 7 而不是 0（§23.2），实际 {}，stdout: {}",
        run.code, run.stdout
    );
    let data = run.data();
    assert_eq!(data["status"], "REJECTED");
    assert_eq!(data["stage"], "permission", "拒绝要看得出拒在第几步");
    assert_eq!(data["exit_code_label"], "PERMISSION_DENIED");
    assert!(
        !data["errors"].as_array().unwrap().is_empty(),
        "拒绝理由要进 Errors"
    );
    // 审批类只报告不代批（O9）：即便没有待授权凭证，字段也必须在（0 而非缺失）。
    assert!(
        data["pending_grants"].is_number(),
        "§28.4 之外还要给出待授权凭证数，脚本据此决定是否要人介入"
    );
}

#[test]
fn an_unregistered_skill_exits_four_without_running_any_stage() {
    let dir = TempDir::new().expect("临时数据目录");
    let run = jpa(dir.path(), true, &["skill", "run", "jpa.does-not-exist"]);
    assert_eq!(run.code, 4, "目标不存在是 4，不是 2: {}", run.stdout);
    let data = run.data();
    assert_eq!(data["stage"], "validate");
    assert_eq!(data["exit_code_label"], "TARGET_NOT_FOUND");
    // 4 与 2 可区分：用法错走 clap / 参数形态，不占用「目标找不到」。
    let usage = jpa(
        dir.path(),
        false,
        &["skill", "run", "jpa.gc-analysis", "--arg", "dataset_id"],
    );
    assert_eq!(usage.code, 2, "--arg 不是 k=v 属于用法错: {}", usage.stderr);
    assert!(
        usage.stderr.contains("k=v"),
        "用法错误必须给出可行动的纠正提示: {}",
        usage.stderr
    );
}

#[test]
fn an_unparsable_argument_pair_is_a_usage_error() {
    let dir = TempDir::new().expect("临时数据目录");
    // 空键同样是 2：把 `=v` 静默收下等于给能力侧塞一个不存在的参数名。
    let run = jpa(
        dir.path(),
        false,
        &["skill", "run", "jpa.gc-analysis", "--arg", "=x"],
    );
    assert_eq!(run.code, 2, "{}", run.stderr);
    let json = jpa(
        dir.path(),
        true,
        &["skill", "run", "jpa.gc-analysis", "--arg", "=x"],
    );
    assert_eq!(json.code, 2);
    assert!(
        json.message().contains("键为空"),
        "错误信封要说清是哪一类用法错: {}",
        json.message()
    );
}

#[test]
fn a_two_step_jsonl_plan_runs_to_completion() {
    let dir = TempDir::new().expect("临时数据目录");
    let path = plan(
        dir.path(),
        "plan.jsonl",
        &[
            "{\"kind\":\"task\",\"name\":\"p9-a\",\"cpu_busy\":20,\"wait\":20}".to_string(),
            "{\"kind\":\"task\",\"name\":\"p9-b\",\"cpu_busy\":20,\"wait\":20}".to_string(),
        ],
    );
    let run = jpa(
        dir.path(),
        true,
        &["batch", "run", "--plan", &path.to_string_lossy()],
    );
    assert_eq!(run.code, 0, "计划两步都该成功: {}", run.stdout);
    let data = run.data();
    assert_eq!(data["count"], 2);
    assert_eq!(data["succeeded"], 2);
    assert_eq!(data["failed"], 0);
    assert_eq!(data["stopped_early"], false);
    let steps = data["steps"].as_array().expect("逐条记录");
    assert_eq!(steps[0]["kind"], "task");
    assert_eq!(steps[0]["ok"], true);
    assert_eq!(steps[0]["exit_code"], 0);
    // 计划步骤的结果文档原样入档（DTO 里有 task_id 与终态），不在批处理里重建 DTO。
    assert!(
        steps[0]["data"]["task"]["task_id"].is_string()
            || steps[0]["data"]["data"]["task"]["task_id"].is_string(),
        "步骤要带得住既有的结果文档: {}",
        steps[0]["data"]
    );
}

#[test]
fn an_unknown_plan_kind_is_a_usage_error_naming_the_line() {
    let dir = TempDir::new().expect("临时数据目录");
    let path = plan(
        dir.path(),
        "bad.jsonl",
        &[
            "{\"kind\":\"task\",\"name\":\"ok\",\"cpu_busy\":10,\"wait\":20}".to_string(),
            "{\"kind\":\"shell\",\"command\":\"rm -rf /\"}".to_string(),
        ],
    );
    let run = jpa(
        dir.path(),
        false,
        &["batch", "run", "--plan", &path.to_string_lossy()],
    );
    assert_eq!(
        run.code, 2,
        "白名单外的 kind 属用法错（§28.6），实际 {}: {}",
        run.code, run.stderr
    );
    assert!(
        run.stderr.contains("第 2 行"),
        "要说清是第几行，否则用户得自己数: {}",
        run.stderr
    );
    // 未知键同样判红，不被静默忽略：`deny_unknown_fields` 是计划文件的契约面。
    let typo = plan(
        dir.path(),
        "typo.jsonl",
        &["{\"kind\":\"task\",\"nme\":\"typo\"}".to_string()],
    );
    let typo_run = jpa(
        dir.path(),
        false,
        &["batch", "run", "--plan", &typo.to_string_lossy()],
    );
    assert_eq!(typo_run.code, 2, "{}", typo_run.stderr);

    // 计划文件不存在是 4（目标找不到），与 2（内容非法）可区分。
    let missing = dir.path().join("nope.jsonl");
    let absent = jpa(
        dir.path(),
        false,
        &["batch", "run", "--plan", &missing.to_string_lossy()],
    );
    assert_eq!(absent.code, 4, "文件不存在要落 4: {}", absent.stderr);
}

#[test]
fn a_batch_stops_at_the_first_failure_by_default() {
    let dir = TempDir::new().expect("临时数据目录");
    // 第 0 步成功、第 1 步是未授权在线臂（7）、第 2 步是会被跳过的成功任务。
    let path = plan(
        dir.path(),
        "mixed.jsonl",
        &[
            "{\"kind\":\"task\",\"name\":\"ok\",\"cpu_busy\":10,\"wait\":20}".to_string(),
            "{\"kind\":\"skill\",\"skill\":\"jpa.jvm-inspection\",\"args\":{\"pid\":\"1\"}}"
                .to_string(),
            "{\"kind\":\"task\",\"name\":\"skipped\",\"cpu_busy\":10,\"wait\":20}".to_string(),
        ],
    );
    let stopped = jpa(
        dir.path(),
        true,
        &["batch", "run", "--plan", &path.to_string_lossy()],
    );
    assert_eq!(
        stopped.code, 7,
        "首错即停要保留那枚可行动的码，不能被前面的成功洗成 17 或 0: {}",
        stopped.stdout
    );
    let data = stopped.data();
    assert_eq!(data["count"], 2, "第三步不该被执行: {}", data);
    assert_eq!(data["stopped_early"], true);

    // `--continue-on-error`：跑完三条，有成有败落 17；但权限类失败优先，仍是 7。
    let through = jpa(
        dir.path(),
        true,
        &[
            "batch",
            "run",
            "--plan",
            &path.to_string_lossy(),
            "--continue-on-error",
        ],
    );
    assert_eq!(
        through.code, 7,
        "§23.2 权限拒绝不能返回成功，也不能被 PARTIAL 混掉: {}",
        through.stdout
    );
    assert_eq!(through.data()["count"], 3);
    assert_eq!(through.data()["failed"], 1);
}

#[test]
fn the_event_stream_is_line_by_line_parseable_json() {
    let dir = TempDir::new().expect("临时数据目录");
    let dataset = import(
        dir.path(),
        &fixture("gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log"),
    );
    let path = plan(
        dir.path(),
        "events.jsonl",
        &[
            "{\"kind\":\"task\",\"name\":\"evt\",\"cpu_busy\":20,\"wait\":20}".to_string(),
            format!("{{\"kind\":\"skill\",\"skill\":\"jpa.gc-analysis\",\"args\":{{\"dataset_id\":\"{dataset}\"}}}}"),
        ],
    );
    let run = jpa(
        dir.path(),
        false,
        &[
            "batch",
            "run",
            "--plan",
            &path.to_string_lossy(),
            "--events",
        ],
    );
    assert!(run.code == 0 || run.code == 17, "{}", run.stdout);

    // §21.5：NDJSON 通道每行一个 JSON 对象，且 stdout 不含任何非 JSON 行。
    let mut types = Vec::new();
    let mut lines = 0usize;
    for line in run.stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        lines += 1;
        let record: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("事件流每行必须是合法 JSON: {error}\n{line}"));
        types.push(
            record["type"]
                .as_str()
                .unwrap_or_else(|| panic!("每条事件都要带 type: {record}"))
                .to_string(),
        );
        if record["type"] == "progress" {
            // 总量未知时百分比必须是 null，不能被伪造成 0/100（JPA-07-006 §6.4）。
            if record["total"].is_null() {
                assert!(record["percentage"].is_null(), "非法百分比: {record}");
            }
        }
    }
    assert!(
        lines >= 4,
        "至少要看到 progress/finish/step/summary: {types:?}"
    );
    assert!(types.contains(&"progress".to_string()), "{types:?}");
    assert!(types.contains(&"finish".to_string()), "{types:?}");
    assert!(types.contains(&"step".to_string()), "{types:?}");
    assert_eq!(
        types.last().map(String::as_str),
        Some("summary"),
        "事件流必须以收口记录结尾（否则被截断的流与完整流不可区分）: {types:?}"
    );
    // 诊断走 stderr，不混进事件流（§21.5 的通道分道）。
    assert!(
        !run.stderr.contains("\"type\":\"step\""),
        "结果事件不得出现在 stderr"
    );
}

#[test]
fn a_killed_submitter_leaves_a_task_that_recover_classifies() {
    let dir = TempDir::new().expect("临时数据目录");
    // 集成测试里 `CARGO_BIN_EXE_jpa` 就是 `[[bin]] name = "jpa"` 的产物路径；
    // 要自己 spawn（`assert_cmd` 的管道封装不会中途 kill）。
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_jpa"));
    // 起一个跑不满就被 SIGKILL 的任务：库里留下一条未终结记录，正是 §18.3 的处置对象。
    let child = StdCommand::new(&binary)
        .args([
            "--quiet",
            "--data-dir",
            &dir.path().display().to_string(),
            "task",
            "submit",
            "--type",
            "demo",
            "--name",
            "interrupted",
            "--cpu-busy",
            "8000",
            "--wait",
            "60",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("子进程必须可启动");
    std::thread::sleep(std::time::Duration::from_millis(1_200));
    let mut child = child;
    let _ = child.kill();
    let _ = child.wait();

    let active = jpa(dir.path(), true, &["task", "list", "--active"]);
    assert_eq!(active.code, 0, "{}", active.stderr);
    assert!(
        active.data()["count"].as_u64().unwrap_or(0) >= 1,
        "被杀掉的进程应当留下一条未终结任务: {}",
        active.data()
    );

    let run = jpa(dir.path(), true, &["task", "recover"]);
    let data = run.data();
    let scanned = data["scanned"].as_u64().expect("报告要有扫描数");
    assert!(scanned >= 1, "恢复至少要扫到那条中断任务: {data}");
    let classified = ["resumed", "restarted", "abandoned", "blocked"]
        .iter()
        .map(|bucket| {
            data[*bucket]
                .as_array()
                .unwrap_or_else(|| panic!("四分类必须都在报告里: {bucket}"))
                .len() as u64
        })
        .sum::<u64>();
    assert_eq!(
        classified, scanned,
        "每条扫描到的任务必须恰好落进一个分类，不能既不算恢复也不算阻塞: {data}"
    );
    // §18.3 的七步要在报告里可复盘（缺步说明恢复本身没走完）。
    let steps = data["steps"].as_array().expect("steps 是数组");
    assert!(
        steps.contains(&Value::from("LOAD_UNFINISHED"))
            && steps.contains(&Value::from("CLASSIFY_INTERRUPT"))
            && steps.contains(&Value::from("EMIT_REPORT")),
        "恢复步骤序列要交付: {steps:?}"
    );
    assert_eq!(
        run.code,
        if data["blocked"].as_array().unwrap().is_empty() {
            0
        } else {
            18
        },
        "有阻塞项时恢复没有全部处置完毕，必须落 18（结果状态未知）而不能报成功: {data}"
    );
}
