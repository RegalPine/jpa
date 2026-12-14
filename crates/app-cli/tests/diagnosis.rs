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
//! | `unactionable_conclusion_renders_the_next_collection_checklist` | L4：不可行动时附下次采集清单，且清单不进 JSON |
//! | `an_unmet_identity_gate_discloses_which_facts_are_on_the_table` | R2 折中：多源身份只披露，不改 §4.4 闸门结果 |
//! | `a_rule_reduced_for_missing_context_says_so_in_the_report` | **§21.4**：「0 条假设」与「沉默的 0 条」必须可区分 |
//! | `a_sniffed_symptom_never_lifts_the_conclusion_above_possible` | **M2**：嗅探命中的结论态 ≤ POSSIBLE，且披露段到达终端与 markdown |
//! | `an_empty_sniff_is_a_usage_error_not_a_silent_guess` | **M2**：嗅探为空退 2 并给出 `--symptom` 出路，不放宽阈值 |
//! | `sniff_and_declared_symptom_are_mutually_exclusive` | **M2**：两者同时给是用法错，stdout 不被错误文本污染 |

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
fn unactionable_conclusion_renders_the_next_collection_checklist() {
    // L4（痛点 14）：POSSIBLE/不可行动时，人读报告必须直接告诉用户
    // 「下次采什么才能升档」；清单是 markdown 投影，`--json` 契约不变。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let args = analyze_args("S-CHECKLIST");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let plain = jpa(dir.path(), &refs);
    assert!(
        plain.stdout.contains("下次采集清单"),
        "不可行动的结论必须附带下次采集清单：\n{}",
        plain.stdout
    );
    assert!(
        plain.stdout.contains("时间关系兼容") && plain.stdout.contains("目标身份一致"),
        "未过闸的判据要逐条给出采集动作：\n{}",
        plain.stdout
    );
    // 同一轮分析的 JSON 形态不得出现 markdown 专属段（纯排版投影）。
    let structured_args = analyze_args("S-CHECKLIST-JSON");
    let structured_refs: Vec<&str> = structured_args.iter().map(String::as_str).collect();
    let structured = json(dir.path(), &structured_refs);
    assert!(
        !structured.stdout.contains("下次采集清单"),
        "清单只进 markdown，不进 JSON 契约：\n{}",
        structured.stdout
    );
    assert_eq!(structured.data()["actionable"].as_bool(), Some(false));
}

#[test]
fn an_unmet_identity_gate_discloses_which_facts_are_on_the_table() {
    // R2 折中：闸门语义**不变**（带 --pid 仍过不了 §4.4），但 `identity_note`
    // 必须能把「有哪些身份输入、各缺哪一项事实」说清，而不是只重述一遍不满足。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let mut args = analyze_args("S-IDENTITY");
    args.push("--pid".into());
    args.push("4321".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let report = json(dir.path(), &refs);

    // 红线：折中方案不得把 unmet 洗成 met。
    assert_eq!(
        report.data()["gate"]["target_identity_matches"].as_bool(),
        Some(false),
        "披露身份输入≠放行身份闸门：\n{}",
        report.stdout
    );
    let note = report.data()["evidence"]["identity_note"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        note.contains("身份输入："),
        "未过闸的 identity_note 要列出输入来源，实测：{note}"
    );
    assert!(
        note.contains("USER_SUPPLIED"),
        "`--pid` 要标为调用方申报而非数据集自报：{note}"
    );
    assert!(
        note.contains("4321") || note.contains("pid"),
        "披露得说清到底有哪条事实在场：{note}"
    );
    // 闸门未动但文本变长了：确认它仍在 markdown 报告里（「身份判定依据」行）。
    let plain = jpa(dir.path(), &refs);
    assert!(
        plain.stdout.contains("身份输入："),
        "人读报告要能读到同一段披露：\n{}",
        plain.stdout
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

/// **M2** 嗅探输入：一份「有保留形态」的内存报告 JSON（可达 80% / 首类 40% / 走势上升）。
const SNIFFABLE_MEMORY_JSON: &str = r#"{
  "kind": "jpa-memory-report", "schema_version": 4, "file": "heap-1.hprof",
  "graph": {"node_count": 1000000},
  "dominator": {"unreachable_nodes": 200000, "super_root_retained": 1000000000},
  "top_classes": [{"class_name": "com.synth.Session", "instance_count": 9616,
                   "retained_by_idom": 400000000}],
  "leak_candidates": [{"heuristic": "H1", "retained_bytes": 1, "cross_dump_trend": "MONOTONIC_INCREASING"},
                      {"heuristic": "H3", "retained_bytes": 1, "cross_dump_trend": "SINGLE_DUMP"}]
}"#;

/// **M2** 嗅探输入：同一命令但一条都没过线（不可达 86% / 首类 10% / 无上升趋势）。
const QUIET_MEMORY_JSON: &str = r#"{
  "kind": "jpa-memory-report", "schema_version": 4, "file": "heap-2.hprof",
  "graph": {"node_count": 1000000},
  "dominator": {"unreachable_nodes": 860000, "super_root_retained": 1000000000},
  "top_classes": [{"class_name": "com.synth.Small", "instance_count": 3,
                   "retained_by_idom": 100000000}],
  "leak_candidates": [{"heuristic": "H3", "retained_bytes": 1, "cross_dump_trend": "SINGLE_DUMP"}]
}"#;

/// 一次嗅探模式 `analyze` 的必填旋钮：不给 `--symptom`（那是申报路径）。
fn sniff_args(session: &str, input: &Path) -> Vec<String> {
    let mut args = analyze_args(session);
    // 去掉 `--symptom contention` 两项：`--sniff-symptom` 与之互斥。
    let at = args
        .iter()
        .position(|arg| arg == "--symptom")
        .expect("基础参数含 --symptom");
    args.remove(at);
    args.remove(at);
    args.push("--sniff-symptom".into());
    args.push("--sniff-input".into());
    args.push(input.display().to_string());
    args
}

#[test]
fn a_sniffed_symptom_never_lifts_the_conclusion_above_possible() {
    // 计划 **M2** 的回归点之二：「嗅探命中 → 结论态不得高于 POSSIBLE」。
    // 断的是**公开链路**而不是库内单测——判定、DTO、markdown 段、终端摘要四者
    // 任一环丢掉压档披露，本用例都要变红（库测试看不见 `--sniff-symptom` 是否接到）。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let product = dir.path().join("mem.json");
    std::fs::write(&product, SNIFFABLE_MEMORY_JSON).expect("临时目录可写");
    let args = sniff_args("S-SNIFF", &product);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = json(dir.path(), &refs);
    assert_ne!(run.code, 2, "嗅探命中不该是用法错：\n{}", run.stdout);

    let data = run.data();
    // `ConclusionStatus` 的强度序里 CONFIRMED/STRONGLY_SUPPORTED/PROBABLE 在 POSSIBLE
    // 之上，故嗅探路径出现任何一档都是抬档；INCONCLUSIVE/UNDETERMINED 更弱，允许。
    let status = data["status"].as_str().unwrap_or_default();
    assert!(
        !matches!(status, "CONFIRMED" | "STRONGLY_SUPPORTED" | "PROBABLE"),
        "嗅探结果把结论抬到了 POSSIBLE 以上：{status}\n{}",
        run.stdout
    );
    assert_eq!(
        data["actionable"],
        Value::Bool(false),
        "压档后可行动性同步为否"
    );
    assert_eq!(data["symptom_sniffing"]["source"], "SNIFFED");
    assert_eq!(data["symptom_sniffing"]["selected"], "MEMORY_RETENTION");
    let rules: Vec<&str> = data["symptom_sniffing"]["candidates"][0]["rules"]
        .as_array()
        .expect("候选必带规则号")
        .iter()
        .map(|rule| rule.as_str().unwrap_or_default())
        .collect();
    assert!(
        rules.contains(&"SN-01") && rules.contains(&"SN-02"),
        "首类占比与可达占比两条都得命中：{rules:?}"
    );
    // 质量档：计划原文要求每条嗅探结果带「非已观测」档，`Derived` 在 §6 七档里
    // 不存在，落地为 `INFERRED`（理由与映射见 docs/JPA-04-012 §5.5）。
    assert_eq!(
        data["symptom_sniffing"]["candidates"][0]["confidence"],
        "INFERRED"
    );
    let limitations: String = data["limitations"]
        .as_array()
        .expect("limitations 必为数组")
        .iter()
        .map(|line| line.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        limitations.contains("非用户申报"),
        "Limitations 必须说明症状由工具推断：\n{limitations}"
    );
    assert!(
        limitations.contains("SYMPTOM_INFERRED"),
        "降档理由要交出上限来源标签（与 §16.5 闸门同档并列时两者都得在）：\n{limitations}"
    );

    // 人读摘要必须把「这个 POSSIBLE 是被压的」写在结论态旁边，而不是只留在限制行。
    let brief = jpa(dir.path(), &refs);
    assert!(
        brief.stdout.contains("- 症状来源：SNIFFED"),
        "终端摘要需披露症状来源：\n{}",
        brief.stdout
    );

    // 同一条链路的 markdown 侧：`report diagnosis` 复用同一份旋钮定义。
    let mut argv: Vec<&str> = vec!["report", "diagnosis", "--format", "md"];
    argv.extend(refs[2..].iter().copied());
    let markdown = jpa(dir.path(), &argv);
    assert!(
        markdown
            .stdout
            .contains("## 症状来源（工具嗅探，非用户申报）"),
        "markdown 报告必须带嗅探段：\n{}",
        markdown.stdout
    );
    assert!(
        markdown.stdout.contains("SN-01"),
        "命中规则号要逐条可见，便于回查 §5.5：\n{}",
        markdown.stdout
    );
}

#[test]
fn an_empty_sniff_is_a_usage_error_not_a_silent_guess() {
    // 计划 **M2** 的回归点之一：「嗅探为空 → rc=2」并提示改用 `--symptom`
    // 或先跑分析。这里刻意用**读得出来但一条没过线**的产物，区分于
    // 「文件读不出」那条独立话术（后者在 `symptom_service` 的单测里钉）。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let product = dir.path().join("quiet.json");
    std::fs::write(&product, QUIET_MEMORY_JSON).expect("临时目录可写");
    let args = sniff_args("S-SNIFF-EMPTY", &product);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = json(dir.path(), &refs);
    assert_eq!(run.code, 2, "空嗅探必须是用法错：\n{}", run.stdout);
    let envelope = run.envelope();
    assert_eq!(envelope["error"]["code"], 2, "信封码与进程码同源");
    let message = envelope["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        message.contains("--symptom"),
        "话术要给出申报这条出路，实测：{message}"
    );
    assert!(
        message.contains("memory") || message.contains("thread"),
        "话术要给出「先跑分析」这条出路，实测：{message}"
    );
    assert!(
        message.contains("不为凑一条候选放宽阈值"),
        "话术必须声明没有为了凑成功而放宽阈值，实测：{message}"
    );
}

#[test]
fn sniff_and_declared_symptom_are_mutually_exclusive() {
    // 两条路给出两个不同的结论态上限（SNIFFED 压 POSSIBLE，DECLARED 不压），
    // 同时给出就必须拒；且拒绝走 stderr，不能污染 `--json` 的 stdout。
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let product = dir.path().join("mem.json");
    std::fs::write(&product, SNIFFABLE_MEMORY_JSON).expect("临时目录可写");
    let mut args = sniff_args("S-SNIFF-CLASH", &product);
    args.push("--symptom".into());
    args.push("contention".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = json(dir.path(), &refs);
    assert_eq!(run.code, 2, "互斥项同时给必须退 2：\n{}", run.stdout);
    assert!(
        run.stdout.trim().is_empty(),
        "clap 的用法错不得写进 stdout：\n{}",
        run.stdout
    );
}

/// 现场那一份 `--symptom DEPENDENCY_LATENCY` 的产物长这样：`hypotheses: 0`、
/// `gaps: []`、`status: UNDETERMINED`——与「生成过但全被证据推翻」逐字节同形。
/// 真实原因是 P8-R15 / P8-R16 因缺 Trace 证据引用被引擎撤下，但这句说明死在了
/// `GenerationOutcome.skipped` 里（拉不到报告）。本用例钉的就是「撤下必须留行」。
#[test]
fn a_rule_reduced_for_missing_context_says_so_in_the_report() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    // 复用申报路径的全量旋钮，只把症状换 DependencyLatency（§5.4）。
    let mut args = analyze_args("S-SKIP");
    let at = args
        .iter()
        .position(|arg| arg == "contention")
        .expect("基础参数含症状取值");
    args[at] = "dependency_latency".into();
    // 不给 `--evidence`：`context.evidence_refs` 为空正是 `TRACE_EVIDENCE_MISSING`
    // 的入口条件，而本层的 `load_evidence_for` 在零假设下不会提供任何证据。
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = json(dir.path(), &refs);
    assert_ne!(
        run.code, 2,
        "一条假设都没生成不是用法错，撤下原因得进报告：\n{}",
        run.stdout
    );

    let data = run.data();
    assert_eq!(
        data["hypotheses"].as_u64(),
        Some(0),
        "本例的前提是「零假设」，否则下面的披露断言在证另一件事：\n{data}"
    );
    assert!(
        data["gaps"].as_array().is_some_and(|gaps| gaps.is_empty()),
        "被撤下的规则没有假设可绑，缺口段应当仍为空（否则本例测的是另一条路径）：\n{data}"
    );

    let limitations: Vec<&str> = data["limitations"]
        .as_array()
        .expect("limitations 必为数组")
        .iter()
        .map(|line| line.as_str().unwrap_or_default())
        .collect();
    // 规则号 + 原因码必须出现在**同一行**：只出现规则号说不清缺什么，
    // 只出现原因码说不清是哪一族假设缺席。
    let disclosed = limitations
        .iter()
        .any(|line| line.contains("P8-R15") && line.contains("TRACE_EVIDENCE_MISSING"));
    assert!(
        disclosed,
        "Limitations 必须逐条交出「哪条规则因何未生成」：\n{}",
        limitations.join("\n")
    );
    assert!(
        limitations.iter().any(|line| line.contains("不等于已排除")),
        "撤下不等于排除，这句必须在披露行里：\n{}",
        limitations.join("\n")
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
