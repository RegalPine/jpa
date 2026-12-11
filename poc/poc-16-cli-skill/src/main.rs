//! POC-16 原型臂可执行入口。
//!
//! 默认运行全部臂（manifest / cli-contract / consistency / security /
//! selftest），报告打印到 stdout，退出码 0=全过 1=有失败；
//! `--selftest` 只跑反证臂（门禁 `33b-poc-16-selftest` 用途，PD-98：
//! 判红分支独立真跑）。
//!
//! 判定锚点：报告末行 `POC-16-PROTOTYPE=PASS|FAIL`（见 [`poc_16_cli_skill::report`]）。

use poc_16_cli_skill::report::{render_report, ArmResult};
use poc_16_cli_skill::{cli_contract, consistency, manifest, security, selftest};

fn main() {
    let arms = if std::env::args().any(|a| a == "--selftest") {
        selftest_arm()
    } else {
        all_arms()
    };
    println!("{}", render_report(&arms));
    let ok = arms.iter().all(|a| a.passed);
    std::process::exit(if ok { 0 } else { 1 });
}

/// 全臂（默认模式）。
fn all_arms() -> Vec<ArmResult> {
    let mut arms = Vec::new();
    // 臂 1：Skill 契约面（§19.3）——10 份冻结 manifest 全过
    arms.push(ArmResult::from_result(
        "manifest.frozen_ten",
        (|| {
            let all = manifest::load_all_frozen()?;
            if all.len() != 10 {
                return Err(format!("冻结 manifest 必须 10 份，实际 {}", all.len()));
            }
            Ok(())
        })(),
    ));
    // 臂 2：CLI 契约面（§19.2）——冻结契约表全过
    arms.push(ArmResult::of(
        "cli_contract.frozen_verify",
        cli_contract::load_frozen()
            .map_err(|e| poc_16_cli_skill::Reject {
                rule: "load_failed",
                subject: e,
            })
            .and_then(|c| cli_contract::verify_contract(&c)),
    ));
    // 臂 3：三入口一致（§19.5）——三用例逐字段对账 + 三形态投影一致
    arms.push(consistency_arm("case-gc"));
    arms.push(consistency_arm("case-anomaly"));
    arms.push(consistency_arm("case-diagnosis"));
    // 臂 4：安全五禁令（§19.4）——基线全过 + 篡改臂全拦
    arms.push(security_arm());
    // 臂 5：反证（PD-98）
    for (name, ok) in selftest::run_selftests() {
        arms.push(ArmResult {
            name: name.into(),
            passed: ok,
            detail: String::new(),
        });
    }
    arms
}

/// 单个一致性用例臂：计算 → 对期望对账 → 三入口投影逐字段一致。
fn consistency_arm(case: &str) -> ArmResult {
    ArmResult::from_result(
        format!("consistency.{case}").as_str(),
        (|| {
            let expected = consistency::load_expected(case)?;
            let (fields, skill_id, panel, title) = match case {
                "case-gc" => {
                    let text = std::fs::read_to_string(
                        poc_16_cli_skill::fixtures_dir().join("cases/case-gc/input.json"),
                    )
                    .map_err(|e| e.to_string())?;
                    let input: consistency::GcInput =
                        serde_json::from_str(&text).map_err(|e| e.to_string())?;
                    let id = "jpa.gc-analysis";
                    (
                        consistency::compute_gc(&input).map_err(|r| r.to_string())?,
                        id,
                        "Reports",
                        "GC Analysis",
                    )
                }
                "case-anomaly" => {
                    let text = std::fs::read_to_string(
                        poc_16_cli_skill::fixtures_dir().join("cases/case-anomaly/input.json"),
                    )
                    .map_err(|e| e.to_string())?;
                    let input: consistency::AnomalyInput =
                        serde_json::from_str(&text).map_err(|e| e.to_string())?;
                    let id = "jpa.performance-report";
                    (
                        consistency::compute_anomaly(&input).map_err(|r| r.to_string())?,
                        id,
                        "Monitoring",
                        "Anomaly Detection",
                    )
                }
                "case-diagnosis" => {
                    let text = std::fs::read_to_string(
                        poc_16_cli_skill::fixtures_dir().join("cases/case-diagnosis/input.json"),
                    )
                    .map_err(|e| e.to_string())?;
                    let input: consistency::DiagInput =
                        serde_json::from_str(&text).map_err(|e| e.to_string())?;
                    let id = "jpa.root-cause-investigation";
                    (
                        consistency::compute_diagnosis(&input).map_err(|r| r.to_string())?,
                        id,
                        "Investigations",
                        "Root Cause Candidates",
                    )
                }
                other => return Err(format!("未知用例 {other}")),
            };
            consistency::verify_against_expected(case, &fields, &expected)
                .map_err(|r| r.to_string())?;
            // 三入口形态投影逐字段一致
            let cli = consistency::render_cli_json(case, &fields);
            let skill = consistency::render_skill_output(skill_id, &fields);
            let desktop = consistency::render_desktop_view(panel, title, &fields);
            for (form, value) in [
                ("cli_json", &cli),
                ("skill_output", &skill),
                ("desktop_view", &desktop),
            ] {
                let projected =
                    consistency::project_fields(value, case).map_err(|r| r.to_string())?;
                consistency::verify_against_expected(
                    &format!("{case}/{form}"),
                    &projected,
                    &expected,
                )
                .map_err(|r| r.to_string())?;
            }
            Ok(())
        })(),
    )
}

/// 安全臂：基线调用全过 + 四类篡改全拦（五禁令的正反两臂）。
fn security_arm() -> ArmResult {
    ArmResult::from_result(
        "security.five_prohibitions",
        (|| {
            let all = manifest::load_all_frozen().map_err(|e| e.to_string())?;
            let m = all
                .iter()
                .find(|m| m.skill.id == "jpa.gc-analysis")
                .ok_or("jpa.gc-analysis 不在冻结集")?
                .clone();
            let inv = security::baseline_invocation();
            security::check_invocation(&m, &inv).map_err(|r| format!("基线调用被拦: {r}"))?;
            // 反证逐条：篡改后必须被对应规则拦下
            let mut inv = security::baseline_invocation();
            inv.params
                .insert("shell".into(), serde_json::json!("/bin/zsh"));
            expect_rule(security::check_invocation(&m, &inv), "undeclared_parameter")?;
            let mut inv = security::baseline_invocation();
            inv.capability = "jvm.inspect".into();
            expect_rule(
                security::check_invocation(&m, &inv),
                "capability_not_packaged",
            )?;
            let mut inv = security::baseline_invocation();
            inv.execution_budget.max_memory_mb = 2048;
            expect_rule(
                security::check_invocation(&m, &inv),
                "execution_budget_override",
            )?;
            let mut m2 = m.clone();
            m2.skill.permissions.retain(|p| p != "metrics.read");
            expect_rule(
                security::check_invocation(&m2, &inv_backup()),
                "permission_not_granted",
            )?;
            let mut inv = security::baseline_invocation();
            inv.conclusion.evidence_ids.clear();
            expect_rule(
                security::check_invocation(&m, &inv),
                "conclusion_without_evidence",
            )?;
            let mut inv = security::baseline_invocation();
            inv.conclusion.exact = true;
            expect_rule(
                security::check_invocation(&m, &inv),
                "sampling_metric_claimed_exact",
            )?;
            Ok(())
        })(),
    )
}

/// 基线调用的克隆（权限反证臂用）。
fn inv_backup() -> security::SkillInvocation {
    security::baseline_invocation()
}

/// 断言校验结果被指定规则拦下。
fn expect_rule(verdict: poc_16_cli_skill::Verdict, rule: &str) -> Result<(), String> {
    match verdict {
        Err(r) if r.rule == rule => Ok(()),
        Err(r) => Err(format!("期望规则 {rule}，实际 {r}")),
        Ok(()) => Err(format!("篡改臂未被拦下（期望 {rule}）")),
    }
}

/// 反证臂（--selftest 模式）。
fn selftest_arm() -> Vec<ArmResult> {
    selftest::run_selftests()
        .into_iter()
        .map(|(name, ok)| ArmResult {
            name: name.into(),
            passed: ok,
            detail: String::new(),
        })
        .collect()
}
