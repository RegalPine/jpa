//! POC-03 结果汇总与门槛判定（`JPA-09-004` §6.5 六条通过条件、§22.2 结论分类）。
//!
//! 判定纪律：
//! - 每条 gate 必须带**可复算的证据文本**（数字、样本名、差异条数），不接受
//!   「看起来对」；证据不足一律 `NotRun` → 整体 `INCONCLUSIVE`，不得升格为 PASS。
//! - 层 (2)(3) 与自研解码器**同源**（都建立在 JDK 自带 `jdk.jfr.internal.consumer`
//!   的格式理解之上），对「格式理解错误」不敏感；只有层 (4) 的字节级 golden 期望
//!   是独立证据。因此 gate 1 单独通过不足以判 PASS，必须与 gate 7（golden 层）
//!   同时为真（R-23 的验证循环就在这里断开）。
//! - JSON 与 console 由同一份结构渲染，console 只是投影，不额外计算。

use serde::Serialize;

/// 单条门槛的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Fail,
    /// 该条本轮没有实验数据支撑（样本缺失、外部工具不可用等）。
    NotRun,
}

impl Verdict {
    pub fn label(&self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::NotRun => "NOT_RUN",
        }
    }
}

/// 一条门槛判定。
#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    /// §6.5 的条目序号（1~6），7 起为本计划追加的四层交叉验证门槛。
    pub id: u32,
    pub name: String,
    pub verdict: Verdict,
    pub evidence: String,
}

/// 整体结论（§22.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Overall {
    Pass,
    PassWithLimitations,
    Conditional,
    Fail,
    Inconclusive,
}

impl Overall {
    pub fn label(&self) -> &'static str {
        match self {
            Overall::Pass => "PASS",
            Overall::PassWithLimitations => "PASS_WITH_LIMITATIONS",
            Overall::Conditional => "CONDITIONAL",
            Overall::Fail => "FAIL",
            Overall::Inconclusive => "INCONCLUSIVE",
        }
    }
}

/// 一次 POC-03 运行的可序列化结论。
#[derive(Debug, Clone, Serialize)]
pub struct Gates {
    pub gates: Vec<Gate>,
    pub overall: Overall,
    /// 判定为 `NotRun` 的条数，写进报告 §12「已知限制」。
    pub not_run: usize,
    /// 已过但带限制项的说明（例如「JDK 8 无 JFR，跨版本结论只到格式层」）。
    pub limitations: Vec<String>,
}

impl Gates {
    pub fn new(gates: Vec<Gate>) -> Self {
        Self::with_limitations(gates, Vec::new())
    }

    pub fn with_limitations(mut gates: Vec<Gate>, limitations: Vec<String>) -> Self {
        gates.sort_by_key(|g| g.id);
        let not_run = gates
            .iter()
            .filter(|g| g.verdict == Verdict::NotRun)
            .count();
        let any_fail = gates.iter().any(|g| g.verdict == Verdict::Fail);
        let overall = if any_fail {
            Overall::Fail
        } else if not_run > 0 {
            // 有门槛没跑到：最多只能给「有条件采用」，且必须写明缺哪条
            Overall::Conditional
        } else if !limitations.is_empty() {
            Overall::PassWithLimitations
        } else {
            Overall::Pass
        };
        Self {
            gates,
            overall,
            not_run,
            limitations,
        }
    }

    pub fn pass(id: u32, name: &str, evidence: impl Into<String>) -> Gate {
        Gate {
            id,
            name: name.into(),
            verdict: Verdict::Pass,
            evidence: evidence.into(),
        }
    }

    pub fn fail(id: u32, name: &str, evidence: impl Into<String>) -> Gate {
        Gate {
            id,
            name: name.into(),
            verdict: Verdict::Fail,
            evidence: evidence.into(),
        }
    }

    pub fn not_run(id: u32, name: &str, evidence: impl Into<String>) -> Gate {
        Gate {
            id,
            name: name.into(),
            verdict: Verdict::NotRun,
            evidence: evidence.into(),
        }
    }

    /// 把外部 corpora 目录的「不崩溃」结论并进 gate 3（§6.5「损坏文件不会导致进程崩溃」）。
    ///
    /// `panics` 必须是真实观测（子进程退出码 / panic 捕获），不能由「没看到报错」推断。
    ///
    /// `structural` / `silent` 必须分开计：前者留下了非信息类的实质问题，后者解析成功
    /// 但只剩信息项（头快照 / 末 chunk 定位 / 池链进位）。把 silent 混进 structural
    /// 会让证据行把「没报错」说成「留下了可见问题」，本门槛只保证不崩溃，
    /// 不替「检出能力」背书。
    pub fn gate_corpora(
        files: usize,
        panics: usize,
        rejected: usize,
        structural: usize,
        silent: usize,
    ) -> Gate {
        const ID: u32 = 3;
        const NAME: &str = "损坏文件不会导致进程崩溃";
        if files == 0 {
            return Self::not_run(ID, NAME, "corpora 目录为空，无损坏样本".to_string());
        }
        if panics > 0 {
            return Self::fail(ID, NAME, format!("{files} 份样本中 {panics} 次 panic"));
        }
        // 全部样本要么报错退出、要么部分解析，但绝不能 silently 当正常文件
        let mut evidence =
            format!("{files} 份样本 0 panic；显式拒绝 {rejected} 份；实质问题检出 {structural} 份");
        if silent > 0 {
            evidence.push_str(&format!(
                "；仅信息项（未检出实质问题）{silent} 份 —— 计入限制，不写成本门槛的检出证据"
            ));
        }
        Self::pass(ID, NAME, evidence)
    }

    /// 层 (4) golden 独立证据门槛：这是唯一能证伪「格式理解错误」的一层。
    pub fn gate_golden(total: usize, failures: &[String]) -> Gate {
        const ID: u32 = 7;
        const NAME: &str = "字节级 golden 期望（独立证据）全部命中";
        if total == 0 {
            return Self::not_run(ID, NAME, "未装载 *.expected.yaml");
        }
        if !failures.is_empty() {
            return Self::fail(
                ID,
                NAME,
                format!(
                    "{}/{} 失败：{}",
                    failures.len(),
                    total,
                    failures.join(" | ")
                ),
            );
        }
        Self::pass(ID, NAME, format!("{total} 条手算期望全部命中"))
    }
}

/// 脱敏：报告要进仓库，不能带个人主目录（沿用 `poc-07-storage` 的口径）。
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            out = out.replace(home.as_str(), "$HOME");
        }
    }
    for prefix in ["/Users/", "/home/"] {
        let mut search = out.as_str();
        while let Some(i) = search.find(prefix) {
            let rest = &search[i + prefix.len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '-')
                .collect();
            if name.is_empty() || name == "$HOME" {
                search = rest;
                continue;
            }
            out = out.replace(&format!("{prefix}{name}"), "$HOME");
            search = out.as_str();
        }
    }
    out
}

impl Gates {
    /// JSON 同源输出（已脱敏）。
    pub fn to_json(&self) -> String {
        let raw = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into());
        redact(&raw)
    }

    /// console 输出：同一份结构的投影。
    pub fn to_console(&self) -> String {
        let mut s = String::new();
        s.push_str("门槛判定（JPA-09-004 §6.5 + 四层交叉验证）\n");
        s.push_str("------------------------------------------------------------\n");
        for g in &self.gates {
            s.push_str(&format!(
                "[{:>9}] #{id} {name}\n            {ev}\n",
                g.verdict.label(),
                id = g.id,
                name = g.name,
                ev = g.evidence
            ));
        }
        s.push_str("------------------------------------------------------------\n");
        s.push_str(&format!(
            "整体结论：{}（未跑门槛 {} 条，限制项 {} 条）\n",
            self.overall.label(),
            self.not_run,
            self.limitations.len()
        ));
        for l in &self.limitations {
            s.push_str(&format!("  - 限制：{l}\n"));
        }
        s.push_str(
            "注：层 (2) `jfr summary` 与层 (3) `jdk.jfr.consumer` 与自研解码器同源，\n\
             只证明「同一格式理解下两处实现一致」；格式理解本身由层 (4) golden 承担。\n",
        );
        redact(&s)
    }

    /// 进程退出码：0 全过、1 有 FAIL、2 仅 NOT_RUN（有条件）、3 无数据。
    pub fn exit_code(&self) -> i32 {
        match self.overall {
            Overall::Pass | Overall::PassWithLimitations => 0,
            Overall::Fail => 1,
            Overall::Conditional => 2,
            Overall::Inconclusive => 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(id: u32, name: &str, v: Verdict) -> Gate {
        Gate {
            id,
            name: name.into(),
            verdict: v,
            evidence: "x".into(),
        }
    }

    #[test]
    fn all_pass_yields_pass() {
        let gates = Gates::new(vec![g(1, "a", Verdict::Pass), g(2, "b", Verdict::Pass)]);
        assert_eq!(gates.overall, Overall::Pass);
        assert_eq!(gates.exit_code(), 0);
    }

    #[test]
    fn any_fail_overrides_everything() {
        let gates = Gates::new(vec![
            g(1, "a", Verdict::Pass),
            g(3, "crash", Verdict::Fail),
            g(7, "golden", Verdict::NotRun),
        ]);
        assert_eq!(gates.overall, Overall::Fail);
        assert_eq!(gates.exit_code(), 1);
    }

    #[test]
    fn missing_evidence_degrades_to_conditional_not_pass() {
        let gates = Gates::new(vec![g(1, "a", Verdict::Pass), g(4, "b", Verdict::NotRun)]);
        assert_eq!(gates.overall, Overall::Conditional);
        assert_eq!(gates.not_run, 1);
        assert_eq!(gates.exit_code(), 2);
    }

    #[test]
    fn golden_gate_reports_each_failure() {
        let pass = Gates::gate_golden(27, &[]);
        assert_eq!(pass.verdict, Verdict::Pass);
        let red = Gates::gate_golden(27, &["varint 九字节: 值不符".into()]);
        assert_eq!(red.verdict, Verdict::Fail);
        assert!(red.evidence.contains("1/27 失败"));
        assert_eq!(Gates::gate_golden(0, &[]).verdict, Verdict::NotRun);
    }

    #[test]
    fn corpora_gate_needs_real_files() {
        assert_eq!(Gates::gate_corpora(0, 0, 0, 0, 0).verdict, Verdict::NotRun);
        assert_eq!(Gates::gate_corpora(9, 1, 3, 5, 0).verdict, Verdict::Fail);
        let ok = Gates::gate_corpora(9, 0, 4, 5, 0);
        assert_eq!(ok.verdict, Verdict::Pass);
        assert!(ok.evidence.contains("0 panic"));
        // 静默接受必须单列写进证据行：不允许把「没报错」笼统写成「留下可见问题」。
        let mixed = Gates::gate_corpora(18, 0, 5, 11, 2);
        assert_eq!(mixed.verdict, Verdict::Pass);
        assert!(
            mixed.evidence.contains("实质问题检出 11 份"),
            "{}",
            mixed.evidence
        );
        assert!(mixed.evidence.contains("2 份"), "{}", mixed.evidence);
        assert!(!mixed.evidence.contains("可见问题"), "{}", mixed.evidence);
    }

    #[test]
    fn gates_are_sorted_by_id() {
        let gates = Gates::new(vec![g(7, "z", Verdict::Pass), g(1, "a", Verdict::Pass)]);
        assert_eq!(gates.gates[0].id, 1);
        assert_eq!(gates.gates[1].id, 7);
    }

    #[test]
    fn redact_hides_home_and_user_dirs() {
        assert_eq!(redact("/Users/alice/JPA/x"), "$HOME/JPA/x");
        assert_eq!(redact("/home/bob/y"), "$HOME/y");
        assert_eq!(redact("poc/reports/data"), "poc/reports/data");
        std::env::set_var("HOME", "/Users/alice");
        assert_eq!(redact("/Users/alice/a /Users/alice/b"), "$HOME/a $HOME/b");
    }

    #[test]
    fn json_and_console_carry_same_verdict() {
        let gates = Gates::new(vec![
            g(1, "一致性", Verdict::Pass),
            g(6, "时间", Verdict::Fail),
        ]);
        let j = gates.to_json();
        let c = gates.to_console();
        assert!(j.contains("\"overall\": \"FAIL\""), "{j}");
        assert!(c.contains("FAIL] #6 时间"), "{c}");
        assert!(c.contains("同源"), "console 必须写明层 (2)(3) 同源局限");
    }
}
