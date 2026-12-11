//! 臂结果汇总与报告渲染（门禁 `33-poc-16` grep 的锚点在本文件）。
//!
//! 报告末行固定输出 `POC-16-PROTOTYPE=PASS` 或 `POC-16-PROTOTYPE=FAIL`：
//! 全部臂通过才 PASS，任何一臂失败即 FAIL（不掩盖、不降级）。
//! 实验报告（`poc/reports/POC-16-实验报告.md` 原型臂节）引用本输出作为
//! 判定证据；正式臂（Stage 9）沿用同一报告骨架复测同一冻结集。

/// 单臂结果。
#[derive(Debug, Clone)]
pub struct ArmResult {
    /// 臂名（可 grep，如 `consistency.case-gc`）
    pub name: String,
    /// 是否通过
    pub passed: bool,
    /// 通过则空；失败则第一条拒绝（`reject[rule]: subject`）
    pub detail: String,
}

impl ArmResult {
    /// 由 Verdict 构造（Ok→过，Err→带规则名）。
    pub fn of(name: &str, verdict: crate::Verdict) -> Self {
        match verdict {
            Ok(()) => Self {
                name: name.into(),
                passed: true,
                detail: String::new(),
            },
            Err(r) => Self {
                name: name.into(),
                passed: false,
                detail: r.to_string(),
            },
        }
    }

    /// 由 Result 构造（失败信息为 Err 文本）。
    pub fn from_result(name: &str, result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self {
                name: name.into(),
                passed: true,
                detail: String::new(),
            },
            Err(e) => Self {
                name: name.into(),
                passed: false,
                detail: e,
            },
        }
    }
}

/// 总判定：全过 PASS，任一失败 FAIL。
pub fn verdict(arms: &[ArmResult]) -> &'static str {
    if arms.iter().all(|a| a.passed) {
        "PASS"
    } else {
        "FAIL"
    }
}

/// 渲染报告（末行 `POC-16-PROTOTYPE=<VERDICT>`，供门禁 grep）。
pub fn render_report(arms: &[ArmResult]) -> String {
    let mut lines = Vec::new();
    lines.push("POC-16 原型臂报告（JPA-09-004 §19；冻结集 fixtures/，Stage 0 冻结）".to_string());
    for a in arms {
        let mark = if a.passed { "PASS" } else { "FAIL" };
        if a.passed {
            lines.push(format!("[{mark}] arm={}", a.name));
        } else {
            lines.push(format!("[{mark}] arm={} detail={}", a.name, a.detail));
        }
    }
    lines.push(format!("POC-16-PROTOTYPE={}", verdict(arms)));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_pass_renders_pass_line() {
        let arms = vec![ArmResult::of("a", Ok(())), ArmResult::of("b", Ok(()))];
        let report = render_report(&arms);
        assert!(report.ends_with("POC-16-PROTOTYPE=PASS"));
        assert!(report.contains("[PASS] arm=a"));
    }

    #[test]
    fn any_fail_renders_fail_line_with_detail() {
        let arms = vec![
            ArmResult::of("a", Ok(())),
            ArmResult::of(
                "b",
                Err(crate::Reject {
                    rule: "unknown_capability",
                    subject: "shell.exec".into(),
                }),
            ),
        ];
        let report = render_report(&arms);
        assert!(report.ends_with("POC-16-PROTOTYPE=FAIL"));
        assert!(report.contains("[FAIL] arm=b"));
        assert!(report.contains("reject[unknown_capability]: shell.exec"));
    }
}
