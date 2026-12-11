//! 报告装配（§22.1 结构、§22.2 结论分类、§22.3 证据要求）。
//!
//! 一个贯穿全模块的纪律：任何指标都区分 **Observed / Absent** 两态。
//! 「样本里没有这种事件」和「算出来是 0」是两件事，混在一起会让
//! §14.1 的九项看起来全都达标。

use serde::Serialize;

use crate::gcanalysis::LatencyLinkage;
use crate::gclog::LogFormat;
use crate::threaddump::DumpStat;
use crate::vthread::VThreadReport;
use crate::waitgraph::Cycle;

/// 判定用语（JPA-09-001 §16.5 / JPA-09-004 §22.2）。
///
/// 变体保持全大写：JSON 证据里读者要找的就是规范里的字面量。
#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    PASS,
    FAIL,
    CONDITIONAL,
    NOT_RUN,
    UNSUPPORTED,
}

/// 一条指标。
#[derive(Debug, Clone, Serialize)]
pub struct Metric {
    pub name: String,
    /// 观测结论（含数字与单位）。
    pub summary: String,
    pub value: Option<f64>,
    /// 指回原文的行级出处。
    pub provenance: Vec<crate::Provenance>,
    pub extra: Option<String>,
    /// 有值则说明「本样本无法给出该指标」及原因。
    pub absent_reason: Option<String>,
}

impl Metric {
    pub fn observed(
        name: &str,
        summary: impl Into<String>,
        value: Option<f64>,
        provenance: Vec<crate::Provenance>,
    ) -> Self {
        Self {
            name: name.into(),
            summary: summary.into(),
            value,
            provenance,
            extra: None,
            absent_reason: None,
        }
    }

    pub fn absent(name: &str, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            name: name.into(),
            summary: String::new(),
            value: None,
            provenance: Vec::new(),
            extra: None,
            absent_reason: Some(reason),
        }
    }

    pub fn is_absent(&self) -> bool {
        self.absent_reason.is_some()
    }
}

/// 一条门槛判定。
#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    pub id: u32,
    pub name: String,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Gate {
    pub fn pass(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::PASS,
            evidence: evidence.into(),
        }
    }
    pub fn fail(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::FAIL,
            evidence: evidence.into(),
        }
    }
    pub fn conditional(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::CONDITIONAL,
            evidence: evidence.into(),
        }
    }
    pub fn not_run(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::NOT_RUN,
            evidence: evidence.into(),
        }
    }
    pub fn unsupported(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::UNSUPPORTED,
            evidence: evidence.into(),
        }
    }
}

/// 单个 GC 日志样本的分析结果。
#[derive(Debug, Clone, Serialize)]
pub struct GcSample {
    pub file: String,
    /// 应用侧自报的分配字节（来自负载程序的 WORKLOAD 行）。
    /// 这是分配速率指标的**独立对照**：GC 日志推出来的只是下界，两者相差
    /// 多少必须写进报告，不能只报一个好看的数字。
    pub app_allocated_bytes: Option<u64>,
    pub app_batches: Option<u64>,
    pub format: LogFormat,
    pub collector: Option<String>,
    pub lines: usize,
    pub cycles: usize,
    pub incomplete_cycles: usize,
    pub safepoints: usize,
    pub metrics: Vec<Metric>,
    pub latency: LatencyLinkage,
}

/// §14.3 P6 补验：一份快照的原始计数（定序与时长区间都只能来这些数字）。
#[derive(Debug, Clone, Serialize)]
pub struct SnapRow {
    pub file: String,
    pub time: Option<String>,
    pub time_ns: Option<i64>,
    pub threads: usize,
    pub virtual_threads: usize,
    pub carriers: usize,
    pub mounted: usize,
    pub pinned: usize,
    pub via_marker: usize,
    pub via_stack: usize,
}

/// 一次状态迁移。时间只给**区间宽度**，不给「迁移发于几点」。
#[derive(Debug, Clone, Serialize)]
pub struct TransRow {
    pub tid: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub window_ns: i64,
}

/// pinning 时长：下界 + 两种语义的上界。
#[derive(Debug, Clone, Serialize)]
pub struct PinRow {
    pub tid: String,
    pub name: String,
    pub pinned_snapshots: usize,
    pub lower_bound_ns: Option<i64>,
    pub upper_bound_ns: Option<i64>,
    pub upper_by: String,
    pub still_pinned_at_last_snapshot: bool,
}

/// 补验门槛行（与 §14.4 的五条分开计，不要误读成改了原结论）。
#[derive(Debug, Clone, Serialize)]
pub struct VGate {
    pub id: String,
    pub name: String,
    pub pass: bool,
    pub evidence: String,
}

/// §14.3 的 P6 补验整块（计划 Stage 0.3 三项）。
#[derive(Debug, Clone, Serialize)]
pub struct VthreadSupplement {
    pub snapshots: Vec<SnapRow>,
    pub transitions: Vec<TransRow>,
    pub pins: Vec<PinRow>,
    pub containers: Vec<crate::vthread_timing::ContainerRow>,
    pub violations: Vec<String>,
    /// 挂载归属的可判定边界（禁令原文，下游 WP-P6-002 要读它）
    pub mount_attribution: String,
    pub tid_interleave: usize,
    pub tid_interleave_files: Vec<String>,
    /// 应用侧自述的 pinning 秒数（独立对照：差分区间必须夹住它）
    pub app_truth_pin_secs: Option<u64>,
    pub app_truth_hits_interval: Option<bool>,
    pub gates: Vec<VGate>,
}

/// 整轮报告。
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisReport {
    pub meta: Meta,
    pub gc: Vec<GcSample>,
    pub thread: Vec<DumpStat>,
    pub cycles: Vec<Cycle>,
    pub vthread: Option<VThreadReport>,
    /// §14.3 的 P6 三项补验。夹具缺席时是 None，并在 limitations 里显式声明。
    pub vthread_supplement: Option<VthreadSupplement>,
    /// §14.2 八项
    pub thread_items: Vec<Metric>,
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
    pub java21: String,
    pub java8: String,
    pub fixtures_dir: String,
}

impl AnalysisReport {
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
            "POC-11 GC 与线程分析验证 · JDK21={} · JDK8={}",
            self.meta.java21, self.meta.java8
        ));
        o.push(format!(
            "样本目录：{}",
            crate::redact(&self.meta.fixtures_dir)
        ));
        o.push(String::new());
        o.push("── §14.1 GC 九项（逐样本）──".to_string());
        for s in &self.gc {
            o.push(format!(
                "◆ {} · {:?} · collector={:?} · {} 行 · {} 周期（不完整 {}）· {} safepoint",
                crate::redact(&s.file),
                s.format,
                s.collector,
                s.lines,
                s.cycles,
                s.incomplete_cycles,
                s.safepoints
            ));
            for m in &s.metrics {
                if m.is_absent() {
                    o.push(format!(
                        "   [ABSENT] {:<22} —— {}",
                        m.name,
                        m.absent_reason.clone().unwrap_or_default()
                    ));
                } else {
                    let src = if m.provenance.is_empty() {
                        "无行级出处".to_string()
                    } else {
                        m.provenance
                            .iter()
                            .map(|p| crate::redact(&p.short()))
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    o.push(format!(
                        "   [ OK   ] {:<22} {} [{}]",
                        m.name, m.summary, src
                    ));
                    if let Some(x) = &m.extra {
                        o.push(format!("            └ {}", crate::redact(x)));
                    }
                }
            }
            o.push(format!(
                "   Pause↔延迟：{}",
                crate::redact(&s.latency.claim)
            ));
        }
        o.push(String::new());
        o.push("── §14.2 线程八项 ──".to_string());
        for m in &self.thread_items {
            if m.is_absent() {
                o.push(format!(
                    "[ABSENT] {:<22} —— {}",
                    m.name,
                    m.absent_reason.clone().unwrap_or_default()
                ));
            } else {
                o.push(format!("[ OK   ] {:<22} {}", m.name, m.summary));
                if let Some(x) = &m.extra {
                    o.push(format!("          └ {}", crate::redact(x)));
                }
            }
        }
        o.push(String::new());
        o.push("── 线程 dump 逐份 ──".to_string());
        for d in &self.thread {
            o.push(format!(
                "◆ {} · 线程 {} · 状态 {} 种 · BLOCKED {} · WAITING/TIMED_WAITING {} · monitor 持有条目 {} · ownable {} · 等待边 {} · 自研环 {} · JVM 声明 {}",
                crate::redact(&d.file),
                d.threads,
                d.state_kinds,
                d.blocked,
                d.waiting,
                d.locked_monitors,
                d.ownable,
                d.wait_edges,
                d.cycles_found,
                if d.jvm_declares_deadlock { "有死锁" } else { "无死锁" }
            ));
            if !d.runnable_samples.is_empty() {
                o.push(format!(
                    "   RUNNABLE 但无法证明在 CPU 上跑的样本：{}",
                    d.runnable_samples.join(" / ")
                ));
            }
        }
        o.push(String::new());
        o.push("── 等待环证据 ──".to_string());
        if self.cycles.is_empty() {
            o.push("（本轮未检出任何环——死锁样本缺失，属于覆盖不足而非「没有死锁」）".to_string());
        }
        for c in &self.cycles {
            o.push(format!(
                "◆ {} · 长度 {} · 来自 {}",
                crate::redact(&c.file),
                c.len,
                c.source
            ));
            for step in &c.hops {
                o.push(format!("   {}", crate::redact(step)));
            }
            if let Some(p) = &c.provenance {
                o.push(format!("   出处：{}", crate::redact(&p.short())));
            }
        }
        if let Some(v) = &self.vthread {
            o.push(String::new());
            o.push("── §14.3 虚拟线程 ──".to_string());
            o.push(format!(
                "◆ 虚拟线程 {} 个（挂载 {} / 未挂载 {} / pinned {}）· 载体 {} 个 · 平台线程 {} 个 · tid 交叠 {} 例",
                v.virtual_threads,
                v.mounted,
                v.unmounted,
                v.pinned,
                v.carriers,
                v.platform_threads,
                v.tid_interleave_examples
            ));
            o.push(format!(
                "   身份判定依据：{}",
                crate::redact(&v.identity_rule)
            ));
            for x in &v.anomalies {
                o.push(format!("   ! {}", crate::redact(x)));
            }
        }
        o.push(String::new());
        o.push(format!("── {} ──", crate::vthread_timing::GATE_TITLE));
        match &self.vthread_supplement {
            None => o.push(
                "   [NOT_RUN] 缺 vp-*.json 多快照夹具，三项补验未跑（先跑 java/collect-vp.sh）"
                    .to_string(),
            ),
            Some(sp) => {
                o.push(format!(
                    "◆ 快照 {} 份（定序只看 threadDump.time，不看文件名）",
                    sp.snapshots.len()
                ));
                for s in &sp.snapshots {
                    o.push(format!(
                        "   {} · time={} · epoch_ns={:?} · 线程 {} / 虚拟 {} / 载体 {} / 挂载 {} / pinned {} · 标记臂 {} 栈帧臂 {}",
                        crate::redact(&s.file),
                        s.time.clone().unwrap_or_else(|| "ABSENT".into()),
                        s.time_ns,
                        s.threads,
                        s.virtual_threads,
                        s.carriers,
                        s.mounted,
                        s.pinned,
                        s.via_marker,
                        s.via_stack
                    ));
                }
                o.push(format!(
                    "◆ 状态迁移 {} 条（只给区间宽度，不给迁移时刻）",
                    sp.transitions.len()
                ));
                for t in &sp.transitions {
                    o.push(format!(
                        "   tid={} {} : {} -> {} （区间 {:.3} s）",
                        t.tid,
                        crate::redact(&t.name),
                        t.from,
                        t.to,
                        t.window_ns as f64 / 1e9
                    ));
                }
                o.push(format!("◆ pinning 时长 {} 段", sp.pins.len()));
                for p in &sp.pins {
                    o.push(format!(
                        "   tid={} {} · pinned×{} 快照 · 下界={} 上界={}（{}）{}",
                        p.tid,
                        crate::redact(&p.name),
                        p.pinned_snapshots,
                        p.lower_bound_ns
                            .map(|v| format!("{:.3} s", v as f64 / 1e9))
                            .unwrap_or_else(|| "ABSENT（单快照不可测）".into()),
                        p.upper_bound_ns
                            .map(|v| format!("{:.3} s", v as f64 / 1e9))
                            .unwrap_or_else(|| "ABSENT（到最后仍钉住）".into()),
                        crate::redact(&p.upper_by),
                        if p.still_pinned_at_last_snapshot {
                            "[末快照仍钉住]"
                        } else {
                            ""
                        }
                    ));
                }
                if let (Some(secs), Some(hit)) = (sp.app_truth_pin_secs, sp.app_truth_hits_interval)
                {
                    o.push(format!(
                        "   独立对照：应用自述 pinning {secs} s ⇒ 落在差分区间内={hit}（不命中则差分不可信）"
                    ));
                }
                o.push(format!(
                    "◆ 容器组合语义：{} 个容器（挂载归属边界：{}）",
                    sp.containers.len(),
                    crate::redact(&sp.mount_attribution)
                ));
                for c in &sp.containers {
                    o.push(format!(
                        "   {:<18} {:<52} 快照×{} 成员 {} （虚拟 {} / 载体 {} 其中挂载 {} / 平台 {}）{}",
                        c.kind,
                        crate::redact(&c.container),
                        c.snapshots_seen,
                        c.members,
                        c.virtual_members,
                        c.carrier_members,
                        c.carrier_mounted_members,
                        c.platform_members,
                        if c.all_names_empty {
                            "成员名全空（虚拟线程默认匿名）"
                        } else {
                            ""
                        }
                    ));
                }
                o.push(format!(
                    "   tid 交叠证据：{} 例 {}",
                    sp.tid_interleave,
                    sp.tid_interleave_files.join(" ")
                ));
                if sp.violations.is_empty() {
                    o.push("   组合违规：无".to_string());
                } else {
                    for v in &sp.violations {
                        o.push(format!("   违规：{}", crate::redact(v)));
                    }
                }
                let pass = sp.gates.iter().filter(|g| g.pass).count();
                for g in &sp.gates {
                    o.push(format!(
                        "[{:>4}] {} {}",
                        if g.pass { "PASS" } else { "FAIL" },
                        g.id,
                        g.name
                    ));
                    o.push(format!(
                        "            {}",
                        crate::redact(&g.evidence).replace('\n', "\n            ")
                    ));
                }
                o.push(format!(
                    "   汇总：补验门槛 {}/{} PASS",
                    pass,
                    sp.gates.len()
                ));
            }
        }
        o.push(String::new());
        o.push("── §14.4 通过条件 ──".to_string());
        o.push("-".repeat(60));
        for g in &self.gates {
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
        o.push("-".repeat(60));
        o.push(format!("整体结论：{:?}", self.overall));
        for l in &self.limitations {
            o.push(format!("  - 限制：{}", crate::redact(l)));
        }
        o
    }

    pub fn to_json(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        match std::env::var("HOME") {
            Ok(home) if !home.is_empty() => serde_json::to_string_pretty(&v)
                .unwrap_or_default()
                .replace(&home, "$HOME"),
            _ => serde_json::to_string_pretty(&v).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_report(gates: Vec<Gate>) -> AnalysisReport {
        AnalysisReport {
            meta: Meta {
                poc: "POC-11".into(),
                spec: "JPA-09-004 §14".into(),
                started_utc: "2026-12-01T00:00:00Z".into(),
                git: "test".into(),
                java21: "21".into(),
                java8: "8".into(),
                fixtures_dir: "/tmp/x".into(),
            },
            gc: vec![],
            thread: vec![],
            cycles: vec![],
            vthread: None,
            vthread_supplement: None,
            thread_items: vec![],
            gates,
            limitations: vec![],
            overall: Verdict::PASS,
        }
    }

    #[test]
    fn any_fail_gate_makes_overall_fail() {
        assert_eq!(
            AnalysisReport::overall(&[Gate::pass(1, "a", ""), Gate::fail(2, "b", "x")]),
            Verdict::FAIL
        );
        assert_eq!(
            AnalysisReport::overall(&[Gate::pass(1, "a", "")]),
            Verdict::PASS
        );
        assert_eq!(
            AnalysisReport::overall(&[Gate::pass(1, "a", ""), Gate::not_run(2, "b", "")]),
            Verdict::CONDITIONAL
        );
    }

    #[test]
    fn metric_absent_and_observed_are_distinguishable() {
        let a = Metric::absent("Promotion Rate", "ZGC 无分代明细");
        assert!(a.is_absent());
        assert!(a.value.is_none());
        let o = Metric::observed("Promotion Rate", "0.0 KiB/s", Some(0.0), vec![]);
        assert!(!o.is_absent());
        // 「算出来是 0」与「样本里没有」必须是不同状态
        assert_ne!(o.is_absent(), a.is_absent());
    }

    #[test]
    fn render_marks_empty_cycles_as_coverage_gap() {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut r = empty_report(vec![Gate::pass(1, "状态语义", "ok")]);
        r.overall = AnalysisReport::overall(&r.gates);
        let text = r.render().join("\n");
        assert!(text.contains("未检出任何环"), "{text}");
        assert!(text.contains("覆盖不足"), "{text}");
        assert!(!home.is_empty() && !text.contains(&home));
    }

    /// 补验表标题必须出现在渲染输出里：门禁靠它判「真跑了」而不是空跑。
    #[test]
    fn supplement_section_is_always_rendered_with_its_title() {
        let mut rep = empty_report(vec![Gate::pass(1, "a", "")]);
        let no_fixture = rep.render().join("\n");
        assert!(
            no_fixture.contains(crate::vthread_timing::GATE_TITLE),
            "缺夹具也要把表头打出来（NOT_RUN），不然门禁探针会退化成看运气"
        );
        assert!(
            no_fixture.contains("[NOT_RUN] 缺 vp-*.json"),
            "{no_fixture}"
        );
        rep.vthread_supplement = Some(VthreadSupplement {
            snapshots: vec![SnapRow {
                file: "vp-1.json".into(),
                time: Some("2026-12-03T03:58:47.795236Z".into()),
                time_ns: Some(1_796_270_327_795_236_000),
                threads: 22,
                virtual_threads: 7,
                carriers: 4,
                mounted: 1,
                pinned: 1,
                via_marker: 0,
                via_stack: 22,
            }],
            transitions: vec![TransRow {
                tid: "21".into(),
                name: "ForkJoinPool-1-worker-1".into(),
                from: "CARRIER-MOUNTED".into(),
                to: "CARRIER-IDLE".into(),
                window_ns: 20_131_000_000,
            }],
            pins: vec![PinRow {
                tid: "23".into(),
                name: "vt-pinned-window".into(),
                pinned_snapshots: 3,
                lower_bound_ns: Some(8_319_064_000),
                upper_bound_ns: Some(28_449_707_000),
                upper_by: "thread-vanished".into(),
                still_pinned_at_last_snapshot: false,
            }],
            containers: vec![],
            violations: vec![],
            mount_attribution: crate::vthread_timing::MOUNT_ATTRIBUTION.into(),
            tid_interleave: 13,
            tid_interleave_files: vec![],
            app_truth_pin_secs: Some(12),
            app_truth_hits_interval: Some(true),
            gates: vec![VGate {
                id: "V3".into(),
                name: "n".into(),
                pass: false,
                evidence: "e".into(),
            }],
        });
        let out = rep.render().join("\n");
        // 时长只能以区间出现，写了点估计就是越界主张
        assert!(out.contains("8.319 s") && out.contains("28.450 s"), "{out}");
        assert!(out.contains("12 s ⇒ 落在差分区间内=true"), "{out}");
        assert!(out.contains("carrier-side-only"), "{out}");
        assert!(out.contains("[FAIL] V3"), "{out}");
        assert!(out.contains("补验门槛 0/1 PASS"), "{out}");
    }
}
