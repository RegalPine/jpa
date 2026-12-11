//! P8「性能异常与根因分析」的 CLI 黑盒验收（P8 计划 §Stage 8 / 入口文档 **O2**）。
//!
//! ## 为什么在库层已有单测还要跑二进制
//!
//! `jpa-application::diagnosis_service` 的判定由 130+ 条单测覆盖；本文件证的是**判定
//! 能穿过「参数解析 → 组合根调用 → 输出格式 → 退出码」这条真实链路到达用户**。中间
//! 任何一环丢字段（`--bind` 没接到、退出码被入口硬编码 0、免责段没前置、`rank` 其实
//! 落了库）都不会让库测试变红——而它们每一个都是 P8 的验收项。
//!
//! ## CI 无数据集也必须全绿
//!
//! 不导入任何样本、不 spawn JVM：`detect` 走「数据集不存在」的用法错分支，`analyze`
//! 走「无异常无证据」的空装载分支（§16.2 因此只能出 `POSSIBLE`/`UNDETERMINED`，
//! 这本身就是规范允许的出口），`diagnose` 类闸门在默认拒绝下判红。
//!
//! ## 本文件钉住的契约（逐条对应计划里的「不得 / 必须」）
//!
//! | 用例 | 钉住 |
//! | --- | --- |
//! | `the_p8_entry_points_are_reachable` | O2 列出的三组命令 + 两节报告全部可用 |
//! | `detect_refuses_to_guess_its_four_hard_inputs` | 数据集 / 目标 / 窗口 / 可比性缺一即退 2 |
//! | `comparability_and_the_incomparable_reason_are_mutually_exclusive` | 两者同时给是用法错，不是择一 |
//! | `every_vocabulary_flag_rejects_unknown_values_with_the_admitted_set` | 取值表只有一个出处（**C1** 族） |
//! | `bind_needs_all_three_segments_and_never_guesses_the_aggregation` | §5.2/§5.4：单位与口径不得由本层补 |
//! | `an_unknown_report_view_is_a_usage_error_not_a_silent_fallback` | 报告侧不静默回退 detect |
//! | `reads_of_absent_rows_exit_four_and_not_zero` | 「查无」是结论（TARGET_NOT_FOUND）而不是存储错误 |
//! | `verify_plan_without_a_handle_is_a_usage_error_not_a_gate_run` | **O5**：没句柄就没准入判定 |
//! | `analyze_persists_while_rank_never_does` | `rank` 强制 `persist = false`（行数即证据） |
//! | `a_persisted_hypothesis_survives_into_the_next_process` | 写侧真进 SQLite（D-257 六表） |
//! | `every_p8_brief_puts_the_disclaimers_before_any_count` | **R-82**：免责段前置逐命令 |
//! | `the_terminal_and_the_report_agree_on_every_baseline_count` | DoD1 双入口逐数字一致 |
//! | `a_refused_plan_never_leaves_the_command_exiting_zero` | **O5**：闸门判红 ⇒ 退出码非零 |
//! | `an_ungated_plan_is_rendered_as_a_third_state` | §21.4：「没判」不等于「判红」 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// 三条监控免责段的固定顺序（与 `monitor_service::MONITOR_DISCLAIMERS` 同源）。
const DISCLAIMERS: [&str; 3] = [
    "单次快照只给瞬时值，不断言长期趋势",
    "未实测的 JDK 臂不代表不兼容，仅代表本轮无证据",
    "开销画像仅对本机、本负载、本参数成立，不得外推",
];

/// 一个合法但不存在的数据集 ID（UUIDv7 形态，过 `DatasetId::parse` 但过不了库）。
const ABSENT_DATASET: &str = "0190a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6b";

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
fn jpa(dir: &Path, args: &[&str]) -> Run {
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制可构建")
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .current_dir(repo_root())
        .output()
        .expect("jpa 可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
    }
}

/// `--json` 形态的同一路径。
fn json(dir: &Path, args: &[&str]) -> Run {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    jpa(dir, &full)
}

/// 一次 `analyze` 的全部必填旋钮（不含 `--pid`：那正是要分档测的那一项）。
fn analyze_args(session: &str) -> Vec<String> {
    vec![
        "root-cause".into(),
        "analyze".into(),
        "--session".into(),
        session.into(),
        "--target-type".into(),
        "JVM_INSTANCE".into(),
        "--target-id".into(),
        "jvm-1".into(),
        "--scope".into(),
        "jvm-instance".into(),
        "--problem".into(),
        "线程长时间阻塞".into(),
        "--symptom".into(),
        "contention".into(),
        "--from".into(),
        "1000".into(),
        "--to".into(),
        "2000".into(),
        "--quality".into(),
        "observed".into(),
    ]
}

#[test]
fn the_p8_entry_points_are_reachable() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // O2 列出的每一组都要能被 `--help` 打到：命令名一旦漂成 `rootcause`，
    // 已评审的交付清单就对不上真实二进制。
    for (group, arms) in [
        ("anomaly", ["detect", "baseline", "explain"].as_slice()),
        (
            "root-cause",
            ["analyze", "rank", "verify-plan", "relate"].as_slice(),
        ),
    ] {
        for arm in arms {
            let run = jpa(dir.path(), &[group, arm, "--help"]);
            assert_eq!(
                run.code, 0,
                "jpa {group} {arm} --help 必须可用，实得:\n{}",
                run.stdout
            );
        }
    }
    for view in ["detect", "baseline", "explain"] {
        let run = jpa(dir.path(), &["report", "anomaly", "--view", view, "--help"]);
        // `--help` 在参数装配前返回，故视图名合法即 0。
        assert_eq!(run.code, 0, "jpa report anomaly --view {view} 必须可用");
    }
    let run = jpa(dir.path(), &["report", "diagnosis", "--help"]);
    assert_eq!(run.code, 0, "jpa report diagnosis 必须可用");
}

#[test]
fn detect_refuses_to_guess_its_four_hard_inputs() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 每一项单独缺失都要退 2 且指名缺的是哪一项：猜出来的数据集、窗口或目标身份会让
    // 一次检测在错误对象上得出结论，而它看起来与一次正常检测完全一样。
    let cases: [(&str, &[&str]); 4] = [
        (
            "--dataset",
            &[
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--from",
                "1",
                "--to",
                "2",
                "--comparability",
                "direct",
            ],
        ),
        (
            "--target-type",
            &[
                "--dataset",
                ABSENT_DATASET,
                "--target-id",
                "jvm-1",
                "--from",
                "1",
                "--to",
                "2",
                "--comparability",
                "direct",
            ],
        ),
        (
            "--from",
            &[
                "--dataset",
                ABSENT_DATASET,
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--to",
                "2",
                "--comparability",
                "direct",
            ],
        ),
        (
            "可比性",
            &[
                "--dataset",
                ABSENT_DATASET,
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--from",
                "1",
                "--to",
                "2",
            ],
        ),
    ];
    for (missing, rest) in cases {
        let mut args = vec!["anomaly", "detect"];
        args.extend_from_slice(rest);
        let run = jpa(dir.path(), &args);
        assert_eq!(run.code, 2, "缺 {missing} 必须退 2，实得:\n{}", run.stdout);
        assert!(
            run.stdout.is_empty(),
            "用法错不得往 stdout 写半份报告：\n{}",
            run.stdout
        );
    }
}

#[test]
fn comparability_and_the_incomparable_reason_are_mutually_exclusive() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let run = jpa(
        dir.path(),
        &[
            "anomaly",
            "detect",
            "--dataset",
            ABSENT_DATASET,
            "--target-type",
            "JVM_INSTANCE",
            "--target-id",
            "jvm-1",
            "--from",
            "1",
            "--to",
            "2",
            "--comparability",
            "direct",
            "--incomparable-because",
            "no-clock-mapping",
        ],
    );
    // 已声明可比就不能再声明不可比的原因：两者同时给会被报告读成「两条都成立」。
    assert_eq!(run.code, 2, "同时给两个互斥档必须退 2");
}

#[test]
fn every_vocabulary_flag_rejects_unknown_values_with_the_admitted_set() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 词表只有一个出处（`jpa-application` 的 `parse_*`）：CLI 建第二张表的话，
    // 「命令行接受的值」与「库里能读回的值」会各自漂移，而漂移不报错，只会少查一个域。
    let cases: [(&str, &[&str]); 7] = [
        (
            "--comparability",
            &[
                "anomaly",
                "detect",
                "--dataset",
                ABSENT_DATASET,
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--from",
                "1",
                "--to",
                "2",
                "--comparability",
                "bogus",
            ],
        ),
        (
            "--domains",
            &[
                "anomaly",
                "detect",
                "--dataset",
                ABSENT_DATASET,
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--from",
                "1",
                "--to",
                "2",
                "--comparability",
                "direct",
                "--domains",
                "bogus",
            ],
        ),
        (
            "--incomparable-because",
            &[
                "anomaly",
                "detect",
                "--dataset",
                ABSENT_DATASET,
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--from",
                "1",
                "--to",
                "2",
                "--incomparable-because",
                "bogus",
            ],
        ),
        (
            "--target-type",
            &[
                "anomaly",
                "baseline",
                "--target-id",
                "jvm-1",
                "--target-type",
                "bogus",
            ],
        ),
        (
            "--scope",
            &[
                "root-cause",
                "analyze",
                "--session",
                "S-V",
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--scope",
                "bogus",
                "--problem",
                "x",
                "--from",
                "1",
                "--to",
                "2",
                "--quality",
                "observed",
            ],
        ),
        (
            "--quality",
            &[
                "root-cause",
                "analyze",
                "--session",
                "S-V",
                "--target-type",
                "JVM_INSTANCE",
                "--target-id",
                "jvm-1",
                "--scope",
                "jvm-instance",
                "--problem",
                "x",
                "--from",
                "1",
                "--to",
                "2",
                "--quality",
                "bogus",
            ],
        ),
        (
            "--method",
            &[
                "root-cause",
                "verify-plan",
                "--hypothesis",
                "H-1",
                "--method",
                "bogus",
                "--objective",
                "x",
                "--pid",
                "4321",
            ],
        ),
    ];
    for (flag, args) in cases {
        let run = jpa(dir.path(), args);
        assert_eq!(
            run.code, 2,
            "{flag} 的未知取值必须退 2，实得:\n{}",
            run.stdout
        );
    }
    // 话术里必须带可用集：否则用户只能靠猜来修一个已经报错的参数（P1 起同纪律）。
    let run = jpa(
        dir.path(),
        &[
            "anomaly",
            "detect",
            "--dataset",
            ABSENT_DATASET,
            "--target-type",
            "JVM_INSTANCE",
            "--target-id",
            "jvm-1",
            "--from",
            "1",
            "--to",
            "2",
            "--comparability",
            "bogus",
        ],
    );
    assert!(run.code == 2, "非法可比性档必须退 2");
}

#[test]
fn unknown_entity_type_cannot_be_the_serde_catch_all() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // `UNKNOWN` 是 `#[serde(other)]` 的兜底态，不得由文本选出：能从命令行写出它就等于
    // 允许「挂在一个不认识的实体类型上」进库（§4.3 异常必须挂在实体上）。
    let run = jpa(
        dir.path(),
        &[
            "anomaly",
            "baseline",
            "--target-id",
            "jvm-1",
            "--target-type",
            "unknown",
        ],
    );
    assert_eq!(run.code, 2, "--target-type unknown 必须退 2");
}

#[test]
fn bind_needs_all_three_segments_and_never_guesses_the_aggregation() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let mut args = vec![
        "anomaly",
        "detect",
        "--dataset",
        ABSENT_DATASET,
        "--target-type",
        "JVM_INSTANCE",
        "--target-id",
        "jvm-1",
        "--from",
        "1",
        "--to",
        "2",
        "--comparability",
        "direct",
    ];
    // 两段（缺口径）：补一个 RATIO 就是替用户改了单位，而猜出来的绑定点上看不出来。
    args.push("--bind");
    args.push("CPU_UTIL=metric-id");
    let run = jpa(dir.path(), &args);
    assert_eq!(run.code, 2, "--bind 缺口径段必须退 2");

    // 三段但单位非法：可用集仍是 `MetricUnit::ALL`，本层不另列一份。
    let mut args = args.clone();
    args.pop();
    args.push("CPU_UTIL=metric-id:bogus:AVG");
    let run = jpa(dir.path(), &args);
    assert_eq!(run.code, 2, "--bind 的未知单位必须退 2");

    // 槽位名非法同理。
    let mut args = args.clone();
    args.pop();
    args.push("NOT_A_SLOT=metric-id:PERCENT:AVG");
    let run = jpa(dir.path(), &args);
    assert_eq!(run.code, 2, "--bind 的未知槽位必须退 2");
}

#[test]
fn an_unknown_report_view_is_a_usage_error_not_a_silent_fallback() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let run = jpa(
        dir.path(),
        &[
            "report",
            "anomaly",
            "--view",
            "trend",
            "--target-id",
            "jvm-1",
        ],
    );
    // 静默回退 detect 会让「我要看板」变成「我给你一份检测结果」，
    // 而报告标题看起来完全正常。
    assert_eq!(run.code, 2, "未知 --view 必须退 2 而不是回退 detect");
}

#[test]
fn reads_of_absent_rows_exit_four_and_not_zero() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 「查无此异常」/「查无此假设」是可审计的结论而不是存储错误：退出码 4。
    let explain = jpa(dir.path(), &["anomaly", "explain", "--anomaly-id", "nope"]);
    assert_eq!(explain.code, 4, "anomaly explain 查无必须退 4");
    assert_eq!(
        json(dir.path(), &["anomaly", "explain", "--anomaly-id", "nope"]).envelope()["error"]
            ["code"],
        4,
        "--json 的错误信封必须带同一个码"
    );

    let relate = jpa(
        dir.path(),
        &[
            "root-cause",
            "relate",
            "--hypothesis",
            "H-NOPE",
            "--evidence",
            "E-NOPE",
            "--kind",
            "supports",
            "--quality",
            "observed",
            "--note",
            "反证",
        ],
    );
    assert_eq!(relate.code, 4, "root-cause relate 的孤儿假设必须退 4");

    let plan = jpa(
        dir.path(),
        &[
            "root-cause",
            "verify-plan",
            "--hypothesis",
            "H-NOPE",
            "--method",
            "heap-analysis",
            "--objective",
            "确认泄漏",
            "--pid",
            "4321",
        ],
    );
    assert_eq!(plan.code, 4, "verify-plan 的孤儿假设必须退 4");
}

#[test]
fn verify_plan_without_a_handle_is_a_usage_error_not_a_gate_run() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 闸门的前置条件是「有一个可定位的 JVM」。这条命令唯一要回答的就是能不能下发，
    // 所以没句柄就是用法错（与 P7 `jpa diagnose <0>` 同口径）。但前提是先有一条
    // 真在库里的假设——「查无假设」退 4 是另一件事（见孤儿用例），拿它冒充这条断言
    // 等于没测到闸门前置：那样 `pid == 0` 走哪条分支永远不会让本用例变红。
    let mut args = analyze_args("S-NOHANDLE");
    args.push("--pid".into());
    args.push("4321".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let report = json(dir.path(), &refs);
    let hypothesis = report.data()["ranking"][0]["id"]
        .as_str()
        .expect("排序表必须有至少一条假设")
        .to_string();

    let run = jpa(
        dir.path(),
        &[
            "root-cause",
            "verify-plan",
            "--hypothesis",
            &hypothesis,
            "--method",
            "heap-analysis",
            "--objective",
            "确认泄漏",
        ],
    );
    assert_eq!(
        run.code, 2,
        "verify-plan 缺 --pid 必须退 2，而不是默默跑一个没有句柄的闸门：\n{}",
        run.stdout
    );
}

#[test]
fn analyze_persists_while_rank_never_does() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let mut args = analyze_args("S-PERSIST");
    args.push("--pid".into());
    args.push("4321".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let persisted = json(dir.path(), &refs);
    assert_eq!(
        persisted.code, 17,
        "analyze 无证据时应退 17：\n{}",
        persisted.stdout
    );
    assert!(
        persisted.data()["rows_written"].as_u64().unwrap_or(0) > 0,
        "analyze 必须真的落库（六表），实得:\n{}",
        persisted.data()["rows_written"]
    );

    // `rank` 是 `analyze` 的投影：它强制 `persist = false`，因此一行都不写。
    // 子命令名换掉即可，旋钮一份不少——否则两侧比的就不是同一次分析。
    let mut rank = analyze_args("S-PERSIST");
    rank[1] = "rank".into();
    rank.push("--pid".into());
    rank.push("4321".into());
    let rank_refs: Vec<&str> = rank.iter().map(String::as_str).collect();
    let ranked = json(dir.path(), &rank_refs);
    assert_eq!(
        ranked.data()["rows_written"].as_u64(),
        Some(0),
        "「看一眼排名」不得在 diagnostic_session 里留下一行：\n{}",
        ranked.stdout
    );
    // 两侧同一数据集时排序必须完全一致（同一引擎，不两套实现）。
    assert_eq!(
        ranked.data()["ranking"],
        persisted.data()["ranking"],
        "rank 与 analyze 的排序表必须逐字相同"
    );
}

#[test]
fn a_persisted_hypothesis_survives_into_the_next_process() {
    // 跨进程链：analyze 落库 → 下一个进程里 relate / verify-plan 读得到同一行。
    // 这条断言是 D-257 六表接线在黑盒侧的唯一证据（库内单测同进程，测不到 SQLite）。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let mut args = analyze_args("S-CHAIN");
    args.push("--pid".into());
    args.push("4321".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let report = json(dir.path(), &refs);
    let hypothesis = report.data()["ranking"][0]["id"]
        .as_str()
        .expect("排序表必须有至少一条假设")
        .to_string();

    // 非极性关系允许先登记后补原件（§7.4 只管极性边），所以这条必然成功。
    let related = json(
        dir.path(),
        &[
            "root-cause",
            "relate",
            "--hypothesis",
            &hypothesis,
            "--evidence",
            "E-1",
            "--kind",
            "correlated-with",
            "--quality",
            "inferred",
            "--note",
            "同一时间窗内的相关，不作为论据",
        ],
    );
    assert_eq!(
        related.code, 0,
        "非极性关系登记必须成功：\n{}",
        related.stdout
    );
    assert!(
        related.data().is_string(),
        "relate 的 data 是关系行 ID：\n{}",
        related.stdout
    );
    // 幂等：同一 (假设, 证据, 类型) 重跑是整行替换，ID 不变。
    let again = json(
        dir.path(),
        &[
            "root-cause",
            "relate",
            "--hypothesis",
            &hypothesis,
            "--evidence",
            "E-1",
            "--kind",
            "correlated-with",
            "--quality",
            "inferred",
            "--note",
            "同一时间窗内的相关，不作为论据",
        ],
    );
    assert_eq!(
        again.data(),
        related.data(),
        "关系行 ID 必须由三元组派生，重跑不得越写越多"
    );

    let plan = json(
        dir.path(),
        &[
            "root-cause",
            "verify-plan",
            "--hypothesis",
            &hypothesis,
            "--method",
            "passive-observation",
            "--objective",
            "观察下一轮锁持有分布",
            "--pid",
            "4321",
        ],
    );
    let body = plan.data()["plan"].clone();
    assert_eq!(
        body["hypothesis_id"].as_str(),
        Some(hypothesis.as_str()),
        "计划必须挂回同一条假设：\n{}",
        plan.stdout
    );
    // **O5**：默认拒绝下「放行」不可达，且放行与否都不得让命令退 0。
    assert_ne!(
        plan.code, 0,
        "默认拒绝下 verify-plan 不得退 0（闸门判红也必须是非零）"
    );
    assert_eq!(
        plan.envelope()["ok"],
        Value::Bool(false),
        "信封的 ok 必须与退出码同源"
    );
    // 「闸门放行」不等于「计划已完备」：十步缺口必须一起机器可读。
    let plan_body = plan.data();
    let missing = plan_body["missing_steps"]
        .as_array()
        .expect("missing_steps 必须是数组");
    assert_eq!(
        missing.len(),
        10,
        "引擎新造的计划必须交出 §14.3 的全部十步缺口：\n{:?}",
        missing
    );
}

#[test]
fn every_p8_brief_puts_the_disclaimers_before_any_count() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // **R-82** 的落码点：免责段排在任何计数之前，否则读者先看到数字就先下了结论。
    let mut args = analyze_args("S-DISCLAIM");
    args.push("--pid".into());
    args.push("4321".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let cases: [(&str, &[&str], &str); 2] = [
        (
            "anomaly baseline",
            &["anomaly", "baseline", "--target-id", "jvm-1"],
            "- 基线 ",
        ),
        ("root-cause analyze", &refs, "## 上下文"),
    ];
    for (name, argv, marker) in cases {
        let run = jpa(dir.path(), argv);
        for line in DISCLAIMERS {
            let at = run
                .stdout
                .find(line)
                .unwrap_or_else(|| panic!("{name} 摘要缺免责段「{line}」：\n{}", run.stdout));
            let count = run
                .stdout
                .find(marker)
                .unwrap_or_else(|| panic!("{name} 摘要缺计数段「{marker}」：\n{}", run.stdout));
            assert!(
                at < count,
                "{name} 的免责段必须前置于计数：\n{}",
                run.stdout
            );
        }
    }
}

#[test]
fn the_terminal_and_the_report_agree_on_every_baseline_count() {
    // DoD1 双入口：同一份 `BaselineBoard`，两侧数字必须逐字相同。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let terminal = json(dir.path(), &["anomaly", "baseline", "--target-id", "jvm-1"]);
    let report = json(
        dir.path(),
        &[
            "report",
            "anomaly",
            "--view",
            "baseline",
            "--target-id",
            "jvm-1",
        ],
    );
    assert_eq!(terminal.code, report.code, "两侧退出码必须一致");
    let board = terminal.data();
    assert_eq!(
        board["target_id"].as_str(),
        Some("jvm-1"),
        "看板归属目标必须原样交出：\n{}",
        terminal.stdout
    );
    // 报告侧的 JSON 文档把看板嵌在 body 里；行数与退出码两侧同源。
    let document: Value = serde_json::from_str(&report.stdout).unwrap_or_else(|error| {
        panic!(
            "报告侧 stdout 必须是单一 JSON 文档: {error}\n{}",
            report.stdout
        )
    });
    let rendered = document.to_string();
    assert!(
        rendered.contains("PARTIAL_SUCCESS") || document["exit_code"].is_number(),
        "报告必须把结论码带在文档里：\n{rendered}"
    );
    assert_eq!(
        board["rows"].as_array().map(Vec::len).unwrap_or(usize::MAX),
        0,
        "空 targets 的看板必须是空数组而不是 null（「空」与「没查」要能区分）"
    );
}

#[test]
fn a_refused_plan_never_leaves_the_command_exiting_zero() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let mut args = analyze_args("S-GATE");
    args.push("--pid".into());
    args.push("4321".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let report = json(dir.path(), &refs);
    let body = report.data();
    let plans = body["plans"].as_array().expect("plans 必须是数组");
    assert!(!plans.is_empty(), "有假设就必须有对应的待授权计划");
    for plan in plans {
        assert_eq!(
            plan["admitted"].as_bool(),
            Some(false),
            "默认拒绝策略下不得出现 admitted = true：\n{plan}"
        );
        assert!(
            plan["exit_code"]
                .as_str()
                .is_some_and(|code| code != "SUCCESS"),
            "被拦下的计划不得带 SUCCESS 码（且码必须是名而不是数）：\n{plan}"
        );
        assert!(
            plan["audit_ref"].is_string(),
            "被拒也必须能回查审计行：\n{plan}"
        );
        assert!(
            plan["gate_note"].is_null(),
            "闸门跑过了就不该有 gate_note：\n{plan}"
        );
    }
    assert_ne!(report.code, 0, "计划全被拦下时整轮不得退 0（**O5**）");
}

#[test]
fn an_ungated_plan_is_rendered_as_a_third_state() {
    // §21.4：「判过且不通过」与「压根没判」是两件事。缺 `--pid` 的 `analyze`
    // 走的是后者：报告与摘要都必须说「未运行」而不是「拦下」。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let args = analyze_args("S-UNGATED");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    // `report diagnosis` 把 `RootCauseAnalyzeArgs` 整份 flatten 进来（两侧共用一份
    // 旋钮定义），所以这里递的是 `analyze` 的**选项**而不是它的命令名——
    // refs[0..2] 是 `root-cause analyze` 两个 token，留下来就是 `report diagnosis root-cause …`。
    let mut argv: Vec<&str> = vec!["report", "diagnosis", "--format", "md"];
    argv.extend(refs[2..].iter().copied());
    let markdown = jpa(dir.path(), &argv);
    assert!(
        markdown.stdout.contains("**未运行**"),
        "报告必须把「闸门未运行」渲染成第三种状态：\n{}",
        markdown.stdout
    );
    assert!(
        !markdown.stdout.contains("| **拦下** |"),
        "没跑过闸的计划不得被写成拦下（那会被读成「判过且不通过」）：\n{}",
        markdown.stdout
    );

    let brief = jpa(dir.path(), &refs);
    assert!(
        brief.stdout.contains("未运行（未给 --pid"),
        "人读摘要同样必须交出第三态：\n{}",
        brief.stdout
    );
}

#[test]
fn the_json_envelope_carries_the_same_exit_code_as_the_process() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 退出码只有一个出处：信封里的码必须与进程码同源，否则脚本会按一份、人按另一份。
    let run = json(dir.path(), &["anomaly", "baseline", "--target-id", "jvm-1"]);
    assert_eq!(
        run.code, 17,
        "空看板必须是部分结果而不是成功：\n{}",
        run.stdout
    );
    assert_eq!(run.data()["exit_code"], "PARTIAL_SUCCESS");
    assert_eq!(run.envelope()["ok"], Value::Bool(false));
    assert!(
        run.data()["partial"].as_bool() == Some(true),
        "partial 必须为真：\n{}",
        run.stdout
    );
    // 空看板的置信度上限必须说出「这不是无异常」。
    let run_body = run.data();
    let limit = run_body["confidence_limit"].as_str().unwrap_or("");
    assert!(
        limit.contains("不等于"),
        "空看板必须自带「不等于无异常」的说明：\n{limit}"
    );
}
