//! 报告装配（§22.1 结构、§22.2 结论分类、§22.3 证据要求）。

use serde::Serialize;

#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    PASS,
    FAIL,
    CONDITIONAL,
    NOT_RUN,
    UNSUPPORTED,
}

#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    pub id: u32,
    pub name: String,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Gate {
    pub fn new(id: u32, verdict: Verdict, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict,
            evidence: evidence.into(),
        }
    }
    pub fn pass(id: u32, name: &str, e: impl Into<String>) -> Self {
        Self::new(id, Verdict::PASS, name, e)
    }
    pub fn fail(id: u32, name: &str, e: impl Into<String>) -> Self {
        Self::new(id, Verdict::FAIL, name, e)
    }
    pub fn conditional(id: u32, name: &str, e: impl Into<String>) -> Self {
        Self::new(id, Verdict::CONDITIONAL, name, e)
    }
    pub fn not_run(id: u32, name: &str, e: impl Into<String>) -> Self {
        Self::new(id, Verdict::NOT_RUN, name, e)
    }
}

/// 单页 × 单规模的渲染实测。
#[derive(Debug, Clone, Serialize)]
pub struct PageRow {
    pub page: String,
    pub size_label: String,
    pub rows: usize,
    pub frames: usize,
    pub median_ms: f64,
    pub worst_ms: f64,
    pub max_shapes: usize,
    /// 每帧平均从数据源读到的行数（trace 计数）
    pub rows_per_frame: f64,
    /// 每帧平均**渲染**的行数（页面自报，虚拟化有效性的直接观测量）
    pub rendered_per_frame: f64,
    /// 每帧平均触发的分析函数次数（必须为 0）
    pub analysis_per_frame: f64,
    pub budget_rows: usize,
    pub rss_after_mb: f64,
}

/// 并发实验结果。
#[derive(Debug, Clone, Serialize)]
pub struct ConcurrencyRow {
    pub page: String,
    pub idle_median_ms: f64,
    pub busy_median_ms: f64,
    pub degradation: f64,
    pub blocking_waits: u64,
    pub results_delivered: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct EguiReport {
    pub meta: Meta,
    pub pages: Vec<PageRow>,
    pub concurrency: Vec<ConcurrencyRow>,
    /// §18.4 九项技术的逐项状态
    pub techniques: Vec<Gate>,
    /// §18.2 八页覆盖情况
    pub coverage: Vec<Gate>,
    pub gates: Vec<Gate>,
    pub limitations: Vec<String>,
    pub overall: Verdict,
}

#[derive(Debug, Clone, Serialize)]
pub struct Meta {
    pub poc: String,
    pub spec: String,
    pub started_utc: String,
    pub git: String,
    pub egui_version: String,
    pub screen: String,
    pub row_height: f32,
    pub viewport_h: f32,
    pub host: String,
}

impl EguiReport {
    pub fn overall(gates: &[Gate]) -> Verdict {
        if gates.iter().any(|g| g.verdict == Verdict::FAIL) {
            Verdict::FAIL
        } else if gates.iter().all(|g| g.verdict == Verdict::PASS) {
            Verdict::PASS
        } else {
            Verdict::CONDITIONAL
        }
    }

    pub fn render(&self) -> Vec<String> {
        let mut o = Vec::new();
        o.push(format!(
            "POC-15 egui 大数据可视化验证 · egui {} · 屏幕 {} · 行高 {} · 视口 {}",
            self.meta.egui_version, self.meta.screen, self.meta.row_height, self.meta.viewport_h
        ));
        o.push(format!("环境：{}", crate::redact(&self.meta.host)));
        o.push("帧时口径：Context::run_ui 的 CPU 墙钟（不含 GPU 光栅化与呈现）".to_string());
        o.push(String::new());
        o.push("── §18.2/§18.3 四页 × 三规模 ──".to_string());
        for r in &self.pages {
            o.push(format!(
                "{:<14} {:>5} · 数据 {:>9} 行 · 帧数 {} · 中位 {:>7.3} ms · 最差 {:>7.3} ms · 图元 {:>6} · 每帧读行 {:>6.1}/预算 {} · 每帧分析 {:>4.1} · RSS {:.0} MB",
                r.page,
                r.size_label,
                r.rows,
                r.frames,
                r.median_ms,
                r.worst_ms,
                r.max_shapes,
                r.rows_per_frame,
                r.budget_rows,
                r.analysis_per_frame,
                r.rss_after_mb
            ));
        }
        o.push(String::new());
        o.push("── 后台并发（§18.4 Background Computation / §18.5 第 3 条）──".to_string());
        for c in &self.concurrency {
            o.push(format!(
                "{:<14} 独占中位 {:.3} ms → 并发中位 {:.3} ms · 劣化 {:.2}× · 帧内同步阻塞 {} 次 · 后台结果送达 {} 批",
                c.page, c.idle_median_ms, c.busy_median_ms, c.degradation, c.blocking_waits, c.results_delivered
            ));
        }
        for (title, items) in [
            ("── §18.4 关键技术（九项）──", &self.techniques),
            ("── §18.2 页面覆盖（八页）──", &self.coverage),
            ("── §18.5 通过条件（五条）──", &self.gates),
        ] {
            o.push(String::new());
            o.push(title.to_string());
            for g in items {
                o.push(format!(
                    "[{:>13}] #{} {}",
                    format!("{:?}", g.verdict),
                    g.id,
                    g.name
                ));
                o.push(format!(
                    "               {}",
                    crate::redact(&g.evidence).replace('\n', "\n               ")
                ));
            }
        }
        o.push(String::new());
        o.push(format!("整体结论：{:?}", self.overall));
        for l in &self.limitations {
            o.push(format!("  - 限制：{}", crate::redact(l)));
        }
        o
    }

    pub fn to_json(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        crate::redact(&serde_json::to_string_pretty(&v).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(id: u32, v: Verdict) -> Gate {
        Gate::new(id, v, "x", "")
    }

    #[test]
    fn any_fail_makes_overall_fail() {
        assert_eq!(
            EguiReport::overall(&[g(1, Verdict::PASS), g(2, Verdict::FAIL)]),
            Verdict::FAIL
        );
        assert_eq!(EguiReport::overall(&[g(1, Verdict::PASS)]), Verdict::PASS);
        assert_eq!(
            EguiReport::overall(&[g(1, Verdict::PASS), g(2, Verdict::NOT_RUN)]),
            Verdict::CONDITIONAL
        );
    }

    #[test]
    fn render_carries_frame_time_caveat_and_no_home_path() {
        let home = std::env::var("HOME").unwrap_or_default();
        let r = EguiReport {
            meta: Meta {
                poc: "POC-15".into(),
                spec: "JPA-09-004 §18".into(),
                started_utc: "x".into(),
                git: "x".into(),
                egui_version: "0.37".into(),
                screen: "1440x900".into(),
                row_height: 20.0,
                viewport_h: 600.0,
                host: format!("Darwin {home} arm64"),
            },
            pages: vec![],
            concurrency: vec![],
            techniques: vec![Gate::not_run(3, "Cache", "本轮未验")],
            coverage: vec![Gate::not_run(3, "Flame Graph", "属 P4/P5")],
            gates: vec![Gate::pass(1, "不要求全量渲染", "ok")],
            limitations: vec![format!("含主目录 {home}")],
            overall: Verdict::CONDITIONAL,
        };
        let text = r.render().join("\n");
        assert!(text.contains("不含 GPU 光栅化"), "{text}");
        assert!(text.contains("NOT_RUN"));
        assert!(!home.is_empty() && !text.contains(&home), "泄漏主目录");
        assert!(!r.to_json().contains(&home));
    }
}
