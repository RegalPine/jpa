//! `jpa jvm` 命令组的端到端验收（P7 计划 §Stage 9.1 黑盒约束）。
//!
//! ## 为什么在库层已有单测还要跑二进制
//!
//! `jpa-application::monitor_service` 的判定由 collector-attach 的 trait 接缝单测覆盖；
//! 本文件证的是**判定能穿过「参数解析 → 组合根调用 → 输出格式 → 退出码」这条真实链路
//! 到达用户**。中间任何一环丢字段（`--jcmd` 没接到、退出码被入口硬编码 0、免责段没前置）
//! 都不会让库测试变红。
//!
//! ## CI 无 JDK 也必须全绿（计划 §Stage 9.1 原文）
//!
//! 三条命令都不 spawn JVM、都不要求目标存在：
//! - `jvm list` 只跑 `ps`（macOS/Linux 恒在），无 JVM 时 `targets` 合法为空；
//! - `jvm capabilities <pid>` 未注 `jcmd`，依赖 Attach 的项记「未探测」而非「不支持」，
//!   `probe_all` 恒定产出 16 项档案（不随环境变化，故可断言条数）；
//! - `jvm describe <不存在的 pid>` 判 `TargetNotFound`（退出码 4），非静默空档案。
//!
//! ## 本文件钉住的契约
//!
//! | 用例 | 钉住 |
//! | --- | --- |
//! | `the_three_jvm_commands_are_reachable_and_well_formed` | §Stage 9.1 三条命令全部可用；`--json` 出单一文档 |
//! | `jvm_list_reports_three_enumeration_arms` | 多路枚举（ps 已验证 / jcmd 未探测 / procfs 状态），不静默择一 |
//! | `jvm_capabilities_always_emits_the_full_16_item_profile` | 未注 jcmd ⇒ 16 项全在档 + jcmd_provided=false |
//! | `jvm_describe_on_an_absent_pid_is_target_not_found` | 未命中判退出码 4（TargetNotFound），非成功空结果 |
//! | `every_jvm_brief_puts_the_three_disclaimers_before_any_count` | §Stage 9.2 免责段前置逐命令 |
//! | `no_jvm_exit_point_leaks_a_command_line` | 命令行含凭据，任何出口都不得出现（脱敏纪律） |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// 三条监控免责段的固定顺序（与 `monitor_service::MONITOR_DISCLAIMERS` 同源）。
const DISCLAIMERS: [&str; 3] = [
    "单次快照只给瞬时值，不断言长期趋势",
    "未实测的 JDK 臂不代表不兼容，仅代表本轮无证据",
    "开销画像仅对本机、本负载、本参数成立，不得外推",
];

/// `probe_all` 恒产出的能力项数（JPA-02-002 §13.4 + POC-02 九项的并集）。
const CAPABILITY_ENTRY_COUNT: usize = 16;

/// 录制夹具（`jpa monitor * --replay` 的假 bridge 数据源，仓库根相对路径）。
const REPLAY: &str = "tests/fixtures/monitor/jdk21-fixture.json";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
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

/// 统一进程调用。`--data-dir` 指绝对临时目录（`ApplicationService::bootstrap` 会建目录，
/// 不留临时件会污染开发者 HOME）。
fn jpa(args: &[&str]) -> Run {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制可构建")
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir.path())
        .args(args)
        .current_dir(repo_root())
        .output()
        .expect("jpa 可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
    }
}

fn json(args: &[&str]) -> Run {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    jpa(&full)
}

#[test]
fn the_three_jvm_commands_are_reachable_and_well_formed() {
    // list：本机无 JVM 也合法（空数组），退出码 0。
    let list = json(&["jvm", "list"]);
    assert_eq!(
        list.code, 0,
        "jvm list 必须成功退出，实得:\n{}",
        list.stdout
    );
    assert_eq!(list.envelope()["ok"], Value::Bool(true));
    assert_eq!(list.data()["exit_code"], "SUCCESS");
    assert!(list.data()["targets"].is_array());
    assert!(list.data()["undetermined"].is_array());

    // capabilities：未注 jcmd 也出一份完整档案。
    let caps = json(&["jvm", "capabilities", "88888888"]);
    assert_eq!(
        caps.code, 0,
        "jvm capabilities 必须成功退出，实得:\n{}",
        caps.stdout
    );
    assert_eq!(caps.data()["exit_code"], "SUCCESS");
    assert_eq!(caps.data()["jcmd_provided"], Value::Bool(false));

    // describe：合法调用即出结构（found 取决于环境）。
    let desc = json(&["jvm", "describe", "88888888"]);
    assert!(
        desc.stdout.starts_with('{'),
        "jvm describe --json 必须是单一 JSON 文档：{}",
        desc.stdout
    );
}

#[test]
fn jvm_list_reports_three_enumeration_arms() {
    // 多路枚举：ps 臂恒在，jcmd 未提供记未探测，/proc 视平台。分歧不得静默择一。
    let list = json(&["jvm", "list"]);
    let list_data = list.data();
    let hits = list_data["source_hits"]
        .as_array()
        .expect("source_hits 必须是数组");
    assert_eq!(
        hits.len(),
        3,
        "枚举臂必须恰为三条（ps / jcmd -l / /proc）：{hits:?}"
    );
    let by_source: Vec<(&str, &Value, &str)> = hits
        .iter()
        .map(|h| {
            (
                h["source"].as_str().unwrap(),
                &h["hits"],
                h["state"].as_str().unwrap(),
            )
        })
        .collect();
    // ps 臂在 macOS/Linux 上应 Verified 且有命中数（>= 1，因为进程表非空）。
    let ps = by_source
        .iter()
        .find(|(s, _, _)| *s == "ps")
        .expect("必须有 ps 臂");
    // 两臂断言的是**同一个纪律的两种形态**：命中数只能来自实测，缺能力时必须是
    // null（不可得），既不得是数字也不得是 0。
    #[cfg(unix)]
    {
        assert!(
            ps.1.as_u64().is_some_and(|n| n >= 1),
            "ps 臂必须给出命中数而非 null：{ps:?}"
        );
    }
    // **`cfg(unix)` 门控的理由**：`ps` 是 POSIX 外部命令，Windows 上根本没有这一臂的
    // 能力（实测 `("ps", Null, "Unavailable")`）。补 `Get-Process`/Toolhelp 属于另一套
    // 判据，拿它冒充「ps 实测」等于伪造等价物（R-84）。
    #[cfg(windows)]
    {
        assert_eq!(
            ps.1,
            &Value::Null,
            "无 ps 能力的平台必须记为不可得，不得给出数字：{ps:?}"
        );
        assert_eq!(
            ps.2, "Unavailable",
            "不可得的落点要有状态标注，不能静默留在 Verified：{ps:?}"
        );
    }
    // 未提供 jcmd ⇒ Attach-API 臂不得谎报命中（hits=null 表未探测/不可得）。
    let jcmd = by_source
        .iter()
        .find(|(s, _, _)| *s == "jcmd -l")
        .expect("必须有 jcmd -l 臂");
    assert_eq!(
        jcmd.1,
        &Value::Null,
        "未注 jcmd 时命中数不得是数字：{jcmd:?}"
    );
}

#[test]
fn jvm_capabilities_always_emits_the_full_16_item_profile() {
    let caps = json(&["jvm", "capabilities", "88888888"]);
    let caps_data = caps.data();
    let entries = caps_data["profile"]["entries"]
        .as_array()
        .expect("profile.entries 必须是数组");
    assert_eq!(
        entries.len(),
        CAPABILITY_ENTRY_COUNT,
        "probe_all 必须恒产出 {CAPABILITY_ENTRY_COUNT} 项档案（未探测也要在档），实得 {}",
        entries.len()
    );
    // 每一项都得有 kind + state，不得有空档。
    for entry in entries {
        assert!(entry["kind"].is_string(), "能力项必须有名：{entry:?}");
        assert!(entry["state"].is_string(), "能力项必须有状态：{entry:?}");
    }
}

#[test]
fn jvm_describe_on_an_absent_pid_is_target_not_found() {
    // 选一个几乎不可能存在的 PID。
    let desc = json(&["jvm", "describe", "999999999"]);
    assert_eq!(
        desc.code, 4,
        "未命中的 describe 必须退出码 4（TargetNotFound），实得 {}:\n{}",
        desc.code, desc.stdout
    );
    assert_eq!(desc.data()["found"], Value::Bool(false));
    assert_eq!(desc.data()["exit_code"], "TARGET_NOT_FOUND");
    assert_eq!(
        desc.envelope()["ok"],
        Value::Bool(false),
        "非零退出码必须让 ok=false"
    );
}

#[test]
fn every_jvm_brief_puts_the_three_disclaimers_before_any_count() {
    for args in [
        vec!["jvm", "list"],
        vec!["jvm", "capabilities", "88888888"],
        vec!["jvm", "describe", "88888888"],
    ] {
        let run = jpa(&args);
        // 免责段必须出现。
        for line in DISCLAIMERS {
            assert!(
                run.stdout.contains(line),
                "`jpa {}` 的人读摘要缺少免责段「{line}」：\n{}",
                args.join(" "),
                run.stdout
            );
        }
        // 「## 免责声明」必须排在任何计数（含数字的结论行）之前。
        let head = run
            .stdout
            .find("## 免责声明")
            .unwrap_or_else(|| panic!("`jpa {}` 无免责段标题：\n{}", args.join(" "), run.stdout));
        // 三条免责段整体必须在首个「已确认 / 能力条目 / pid」类计数之前。
        let first_count = ["已确认 JVM", "能力条目", "退出码"]
            .iter()
            .filter_map(|needle| run.stdout.find(needle))
            .min()
            .unwrap_or(usize::MAX);
        assert!(
            head < first_count,
            "`jpa {}` 免责段（@{head}）未前置于计数（@{first_count}）：\n{}",
            args.join(" "),
            run.stdout
        );
    }
}

#[test]
fn no_jvm_exit_point_leaks_a_command_line() {
    // 命令行含凭据，JSON 与人读两个出口都不得带出 `command_line` 字段或整段命令行。
    for args in [vec!["jvm", "list"], vec!["jvm", "describe", "88888888"]] {
        let run = json(&args);
        assert!(
            !run.stdout.contains("command_line"),
            "`jpa {} --json` 不得输出 command_line 字段：\n{}",
            args.join(" "),
            run.stdout
        );
        let brief = jpa(&args);
        // 常见凭据注入面：以 `-D` 开头的 JVM 系统属性、`--password` 之类不得整段回显。
        assert!(
            !brief.stdout.contains("--password") && !brief.stdout.contains("-Djavax.net"),
            "`jpa {}` 摘要疑似回显了完整命令行：\n{}",
            args.join(" "),
            brief.stdout
        );
    }
}

// ───────────────────────── monitor 组（§Stage 9.1：sample / watch / series） ─────────────────────────

/// 判定一条 monitor 结果是否为「命令跑通」的合法退出（0 成功 / 17 部分成功）。
///
/// 背压丢点会把单次快照判成 PartialSuccess（§Test Plan「含 Partial Result」），这是
/// 正确行为而不是失败；真正的缺陷是 panic 或硬编码 0，故只排除这两者。
fn is_clean_monitor_exit(code: i32) -> bool {
    code == 0 || code == 17
}

#[test]
fn the_three_monitor_commands_replay_the_recorded_jmx_session() {
    // sample：一轮快照，假 bridge 必须交出非空的统一指标点。
    let sample = json(&["monitor", "sample", "99999", "--replay", REPLAY]);
    assert!(
        is_clean_monitor_exit(sample.code),
        "monitor sample 跑通应退 0/17，实得 {}:\n{}",
        sample.code,
        sample.stdout
    );
    let data = sample.data();
    assert!(
        data["point_count"].as_u64().is_some_and(|n| n > 0),
        "假 bridge 必须采到点（契约面没接上就是 0）：{}",
        data["point_count"]
    );
    assert!(data["points"].as_array().is_some_and(|p| !p.is_empty()));

    // watch：连续采样只给汇总，不回填全量点。
    let watch = json(&[
        "monitor",
        "watch",
        "99999",
        "--rounds",
        "2",
        "--interval-ms",
        "1",
        "--replay",
        REPLAY,
    ]);
    assert!(
        is_clean_monitor_exit(watch.code),
        "monitor watch 跑通应退 0/17，实得 {}:\n{}",
        watch.code,
        watch.stdout
    );
    assert_eq!(watch.data()["rounds_requested"], serde_json::json!(2));

    // series：按指标聚成曲线。
    let series = json(&[
        "monitor",
        "series",
        "99999",
        "--rounds",
        "2",
        "--interval-ms",
        "1",
        "--replay",
        REPLAY,
    ]);
    assert!(
        is_clean_monitor_exit(series.code),
        "monitor series 跑通应退 0/17，实得 {}:\n{}",
        series.code,
        series.stdout
    );
    assert!(
        series.data()["series"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "series 必须聚出至少一条曲线：{}",
        series.data()["series"]
    );
}

#[test]
fn monitor_replay_carries_points_from_multiple_mbean_families() {
    // 夹具覆盖 Memory / Threading / ClassLoading / OperatingSystem / Runtime 五族，
    // 归一化必须交出明显多于「只有一个对象」的点（缺陷回归：某一族没接上会点数骤减）。
    let sample = json(&["monitor", "sample", "99999", "--replay", REPLAY]);
    let sample_data = sample.data();
    let points = sample_data["points"].as_array().expect("points 必须是数组");
    assert!(
        points.len() >= 8,
        "五族夹具应采到 >=8 个点，实得 {}（多半是某族断链）",
        points.len()
    );
    // 每个点都必须带 quality 与 value，不得有半截点混进来。
    for point in points {
        assert!(point["quality"].is_string(), "点必须带质量态：{point:?}");
        assert!(point["value"].is_object(), "点必须带值：{point:?}");
    }
}

#[test]
fn monitor_series_rows_are_time_ordered() {
    let series = json(&[
        "monitor",
        "series",
        "99999",
        "--rounds",
        "3",
        "--interval-ms",
        "1",
        "--replay",
        REPLAY,
    ]);
    let rows = {
        let series_data = series.data();
        // 借用必须比 `rows` 活得久，故整块 clone 出一个拥有所有权的数组。
        series_data["series"]
            .as_array()
            .expect("series 必须是数组")
            .clone()
    };
    for row in rows {
        let stamps: Vec<i64> = row["samples"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["timestamp_ms"].as_i64())
            .collect();
        let mut sorted = stamps.clone();
        sorted.sort_unstable();
        assert_eq!(stamps, sorted, "曲线采样必须时间有序：{stamps:?}");
    }
}

#[test]
fn monitor_without_jdk_is_a_clean_error_not_a_panic() {
    // 无 `--replay` 且无 JDK 装配：Live 臂必须在组合根就明确拒绝（ConfigError 3），
    // 交回单一 JSON 错误信封，绝不 panic、绝不起半个子进程。
    let run = json(&["monitor", "sample", "99999"]);
    assert!(
        run.stdout.starts_with('{'),
        "stdout 必须是单一 JSON 文档：{}",
        run.stdout
    );
    assert_eq!(run.envelope()["ok"], Value::Bool(false));
    assert!(
        !is_clean_monitor_exit(run.code),
        "无桥时不得伪装成跑通，实得 {}",
        run.code
    );
    assert!(run.envelope()["error"]["message"].is_string());
}

#[test]
fn a_zero_pid_monitor_call_is_a_usage_error() {
    let run = json(&["monitor", "sample", "0", "--replay", REPLAY]);
    assert_eq!(
        run.code, 2,
        "PID=0 必须是参数错误（退出码 2），实得 {}:\n{}",
        run.code, run.stdout
    );
    assert_eq!(run.envelope()["ok"], Value::Bool(false));
}

#[test]
fn every_monitor_brief_puts_the_three_disclaimers_before_any_count() {
    for args in [
        vec!["monitor", "sample", "99999", "--replay", REPLAY],
        vec![
            "monitor", "watch", "99999", "--rounds", "1", "--replay", REPLAY,
        ],
        vec![
            "monitor", "series", "99999", "--rounds", "1", "--replay", REPLAY,
        ],
    ] {
        let run = jpa(&args);
        for line in DISCLAIMERS {
            assert!(
                run.stdout.contains(line),
                "`jpa {}` 摘要缺少免责段「{line}」：\n{}",
                args.join(" "),
                run.stdout
            );
        }
        let head = run
            .stdout
            .find("## 免责声明")
            .unwrap_or_else(|| panic!("`jpa {}` 无免责段标题：\n{}", args.join(" "), run.stdout));
        let first_count = ["采到点", "完成轮次", "曲线"]
            .iter()
            .filter_map(|needle| run.stdout.find(needle))
            .min()
            .unwrap_or(usize::MAX);
        assert!(
            head < first_count,
            "`jpa {}` 免责段（@{head}）未前置于计数（@{first_count}）：\n{}",
            args.join(" "),
            run.stdout
        );
    }
}

// ───────────────────────── report monitoring 节（§Stage 9.2） ─────────────────────────

#[test]
fn report_monitoring_json_is_a_single_monitor_report_document() {
    // `report monitoring` 走监控报告渲染层，`--format json` 下 stdout 必须是单一文档。
    let run = jpa(&[
        "report",
        "monitoring",
        "99999",
        "--replay",
        REPLAY,
        "--format",
        "json",
    ]);
    let value: Value = serde_json::from_str(&run.stdout).unwrap_or_else(|error| {
        panic!(
            "report monitoring --format json 必须是单一 JSON：{error}\n{}",
            run.stdout
        )
    });
    assert_eq!(value["kind"], "jpa-monitor-report");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["command"], "sample");
    assert!(value["report"]["points"].is_array());
}

#[test]
fn report_monitoring_markdown_leads_with_the_three_disclaimers() {
    // Markdown 形态：三条免责段必须排在任何计数之前（§Stage 9.2）。
    let run = jpa(&[
        "report",
        "monitoring",
        "99999",
        "--view",
        "series",
        "--rounds",
        "1",
        "--replay",
        REPLAY,
        "--format",
        "markdown",
    ]);
    for line in DISCLAIMERS {
        assert!(
            run.stdout.contains(line),
            "report monitoring Markdown 缺免责段「{line}」：\n{}",
            run.stdout
        );
    }
    let head = run
        .stdout
        .find("## 免责声明")
        .expect("report monitoring Markdown 必须有免责声明段");
    let first_count = run
        .stdout
        .find("采到点数")
        .expect("report monitoring Markdown 必须有计数段");
    assert!(
        head < first_count,
        "report monitoring 免责段（@{head}）未前置于计数（@{first_count}）：\n{}",
        run.stdout
    );
}

// ───────────────────────── jpa diagnose（§Stage 9.1c 六命令）─────────────────────────

/// 计划点名的六条诊断命令（逐字顺序）。
const SIX_DIAGNOSE: [&str; 6] = [
    "thread-dump",
    "heap-dump",
    "jfr-start",
    "jfr-stop",
    "method-trace",
    "cancel",
];

#[test]
fn all_six_diagnose_commands_are_reachable_and_refused_without_jdk() {
    // CI 无 JDK、无真 JVM：六命令都必须可跑到闸门，且默认拒绝下判非零退出码 + 带审计引用 ID。
    for op in SIX_DIAGNOSE {
        let run = json(&["diagnose", op, "4321"]);
        assert_ne!(
            run.code, 0,
            "jpa diagnose {op} 默认拒绝下必须非零退出：\n{}",
            run.stdout
        );
        let data = run.data();
        assert_eq!(
            data["admitted"],
            Value::Bool(false),
            "jpa diagnose {op} 未授权不得 admitted=true：\n{}",
            run.stdout
        );
        assert!(
            data["audit_ref"].is_string() && data["audit_ref"].as_str().unwrap().len() > 8,
            "计划硬要求：未授权也要打印审计引用 ID（{op}）：\n{}",
            run.stdout
        );
        assert!(
            data["refusals"].as_array().is_some_and(|r| !r.is_empty()),
            "jpa diagnose {op} 必须有拒因（{op}）：\n{}",
            run.stdout
        );
    }
}

#[test]
fn an_unauthorized_diagnose_exits_nonzero_and_prints_an_audit_ref() {
    // heap-dump 属高危 + 高影响档：默认拒绝下至少挂在用户授权与权限验证两环。
    let run = json(&["diagnose", "heap-dump", "4321"]);
    let data = run.data();
    let refusals: Vec<&str> = data["refusals"]
        .as_array()
        .expect("refusals 是数组")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        refusals.contains(&"PERMISSION_CHECK"),
        "heap-dump 权限验证必须判红，实得 {refusals:?}"
    );
    assert!(
        refusals.contains(&"USER_AUTHORIZATION"),
        "heap-dump 高影响档须先授权，用户授权必须判红，实得 {refusals:?}"
    );
    // 人读摘要也要打印「审计引用 ID」一行（不 --json 时同样满足硬要求）。
    let brief = jpa(&["diagnose", "heap-dump", "4321"]);
    assert!(
        brief.stdout.contains("审计引用 ID：") && !brief.stdout.contains("审计引用 ID：（无）"),
        "人读摘要必须打印非空审计引用 ID：\n{}",
        brief.stdout
    );
}

#[test]
fn an_over_budget_diagnose_refuses_at_resource_budget() {
    // 事件速率远超全局上限：即便权限先拦，admit 也一条不落地跑完八项，RESOURCE_BUDGET 必现。
    let run = json(&[
        "diagnose",
        "method-trace",
        "4321",
        "--max-event-rate",
        "1000000000",
    ]);
    let data = run.data();
    let refusals: Vec<&str> = data["refusals"]
        .as_array()
        .expect("refusals 是数组")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        refusals.contains(&"RESOURCE_BUDGET"),
        "超预算必须触发资源预算要素判红，实得 {refusals:?}：\n{}",
        run.stdout
    );
    assert_ne!(run.code, 0, "超预算必须非零退出");
}

#[test]
fn a_zero_pid_diagnose_is_a_usage_error_not_a_gate_run() {
    // PID 0 没到闸门，是用法错：退 2（USAGE_ERROR），不是闸门拒绝的 8/9。
    let run = json(&["diagnose", "thread-dump", "0"]);
    assert_eq!(run.code, 2, "PID 0 必须是用法错退 2：\n{}", run.stdout);
}

#[test]
fn report_diagnostics_json_envelope_is_well_formed() {
    let run = jpa(&[
        "report",
        "diagnostics",
        "--operation",
        "heap-dump",
        "4321",
        "--format",
        "json",
    ]);
    let doc: Value = serde_json::from_str(&run.stdout).unwrap_or_else(|e| {
        panic!(
            "report diagnostics --format json 必须是单一文档: {e}\n{}",
            run.stdout
        )
    });
    assert_eq!(doc["kind"], "jpa-diagnostic-report");
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["command"], "heap-dump");
    assert_ne!(doc["conclusion"]["code"].as_i64().unwrap_or(0), 0);
    assert!(doc["report"]["audit_ref"].is_string());
}

#[test]
fn report_diagnostics_markdown_leads_with_the_three_disclaimers() {
    let run = jpa(&[
        "report",
        "diagnostics",
        "--operation",
        "method-trace",
        "4321",
        "--format",
        "markdown",
    ]);
    for line in DISCLAIMERS {
        assert!(
            run.stdout.contains(line),
            "report diagnostics Markdown 缺免责段「{line}」：\n{}",
            run.stdout
        );
    }
    let head = run
        .stdout
        .find("## 免责声明")
        .expect("report diagnostics Markdown 必须有免责声明段");
    let gate = run
        .stdout
        .find("## 安全闸门")
        .expect("report diagnostics Markdown 必须有安全闸门段");
    assert!(
        head < gate,
        "report diagnostics 免责段（@{head}）未前置于闸门段（@{gate}）：\n{}",
        run.stdout
    );
}

#[test]
fn every_diagnose_brief_puts_the_three_disclaimers_before_the_gate_line() {
    // 六命令的人读摘要都先出三条免责段，再出准入计数（§Stage 9.2 前置纪律）。
    for op in SIX_DIAGNOSE {
        let run = jpa(&["diagnose", op, "4321"]);
        let head = run
            .stdout
            .find("## 免责声明")
            .unwrap_or_else(|| panic!("diagnose {op} 摘要缺免责声明段：\n{}", run.stdout));
        let gate = run
            .stdout
            .find("- 准入：")
            .unwrap_or_else(|| panic!("diagnose {op} 摘要缺准入行：\n{}", run.stdout));
        assert!(
            head < gate,
            "diagnose {op} 免责段未前置于准入行：\n{}",
            run.stdout
        );
        for line in DISCLAIMERS {
            assert!(
                run.stdout.contains(line),
                "diagnose {op} 摘要缺免责段「{line}」：\n{}",
                run.stdout
            );
        }
    }
}
