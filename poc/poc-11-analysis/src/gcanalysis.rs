//! §14.1 的九项 GC 指标。
//!
//! 每项都必须能指回原文行（`Provenance`），并且**明确区分「算出来了」与
//! 「样本里没有这种事件」**——后者要记 `NotPresent`，不能填 0。
//!
//! 九项：
//! 1. GC 周期识别　2. Pause 识别　3. Heap Before/After　4. GC Cause
//! 5. Collector　6. Young/Old/Mixed/Full　7. Allocation Rate
//! 8. Promotion Rate　9. GC Overhead

use crate::gclog::{GcEvent, GcKind, GcLog};
use crate::report::Metric;

/// 单次 GC 的堆回收量（字节）。
pub fn reclaimed(e: &GcEvent) -> Option<u64> {
    match (e.heap_before, e.heap_after) {
        (Some(b), Some(a)) if b >= a => Some(b - a),
        _ => None,
    }
}

/// 1 · GC 周期识别：总周期数 + 有汇总行的完整周期数 + 相邻周期间隔统计。
pub fn cycles(log: &GcLog) -> Metric {
    let total = log.events.len();
    let complete = log.events.iter().filter(|e| !e.incomplete).count();
    // 间隔只在统一格式里有意义（uptime 单调）
    let mut gaps: Vec<f64> = Vec::new();
    let ups: Vec<f64> = log.events.iter().filter_map(|e| e.uptime_s).collect();
    for w in ups.windows(2) {
        if w[1] > w[0] {
            gaps.push(w[1] - w[0]);
        }
    }
    let span = if ups.len() >= 2 {
        ups.last().copied().unwrap_or(0.0) - ups[0]
    } else {
        0.0
    };
    Metric::observed(
        "GC 周期识别",
        format!("{total} 个周期，其中 {complete} 个拿到汇总行；观测跨度 {span:.3} s"),
        (!gaps.is_empty()).then(|| median(&gaps)),
        log.events
            .first()
            .and_then(|e| e.start_prov.clone().or_else(|| e.prov.clone()))
            .into_iter()
            .collect(),
    )
}

/// 2 · Pause 识别：STW 事件的停顿分布；并发周期不计入。
pub fn pauses(log: &GcLog) -> Metric {
    // 判据是「该周期有没有停住过」：pause_ms 只在汇总行或 `Pause *` 相位里写入，
    // 所以纯并发周期自然是 None。用 kind.is_pause() 会把 ZGC 的
    // `Pause Mark Start / Pause Relocate Start` 整批漏掉（本轮实测报 ABSENT）。
    let pauses: Vec<(f64, &GcEvent)> = log
        .events
        .iter()
        .filter_map(|e| e.pause_ms.map(|m| (m, e)))
        .collect();
    if pauses.is_empty() {
        return Metric::absent("Pause 识别", "样本里没有任何带停顿长度的 STW 事件");
    }
    let vals: Vec<f64> = pauses.iter().map(|(m, _)| *m).collect();
    let max = pauses.iter().max_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let prov: Vec<_> = pauses
        .iter()
        .filter_map(|(_, e)| e.prov.clone().or_else(|| e.start_prov.clone()))
        .take(3)
        .collect();
    let mut m = Metric::observed(
        "Pause 识别",
        format!(
            "{} 个 STW 停顿；中位 {:.3} ms，最大 {:.3} ms，合计 {:.3} ms",
            vals.len(),
            median(&vals),
            vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            vals.iter().sum::<f64>()
        ),
        Some(median(&vals)),
        prov,
    );
    m.extra = max.map(|(_, e)| format!("最长停顿属于 {} 号周期（{}）", e.id, e.title));
    m
}

/// 3 · Heap Before / After：逐周期回收量与回收率。
pub fn heap_delta(log: &GcLog) -> Metric {
    let pairs: Vec<(u64, u64, &GcEvent)> = log
        .events
        .iter()
        .filter_map(|e| match (e.heap_before, e.heap_after) {
            (Some(b), Some(a)) => Some((b, a, e)),
            _ => None,
        })
        .collect();
    if pairs.is_empty() {
        return Metric::absent("Heap Before / After", "没有任何周期同时给出前后堆量");
    }
    let reclaimed: Vec<u64> = pairs
        .iter()
        .filter_map(|(b, a, _)| if b >= a { Some(b - a) } else { None })
        .collect();
    let growth = pairs.iter().filter(|(b, a, _)| a > b).count();
    let prov: Vec<_> = pairs
        .iter()
        .filter_map(|(_, _, e)| e.prov.clone())
        .take(3)
        .collect();
    let mut m = Metric::observed(
        "Heap Before / After",
        format!(
            "{} 个周期有前后堆量；回收量中位 {} KiB；堆占用不降反升的周期 {growth} 个（Full GC 前的典型形态）",
            pairs.len(),
            median_u64(&reclaimed) / 1024
        ),
        Some(median_u64(&reclaimed) as f64),
        prov,
    );
    m.extra = Some(format!(
        "首末对比：{} -> {}",
        human(pairs.first().unwrap().0),
        human(pairs.last().unwrap().1)
    ));
    m
}

/// 4 · GC Cause：原因分布。
pub fn causes(log: &GcLog) -> Metric {
    let mut by: std::collections::BTreeMap<String, usize> = Default::default();
    let mut unknown = 0usize;
    for e in &log.events {
        match &e.cause {
            Some(c) => *by.entry(c.clone()).or_default() += 1,
            None => unknown += 1,
        }
    }
    if by.is_empty() {
        return Metric::absent("GC Cause", "所有周期都没有解析出触发原因");
    }
    let top: Vec<String> = by
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .into_iter()
        .take(6)
        .collect();
    let prov: Vec<_> = log
        .events
        .iter()
        .filter_map(|e| e.start_prov.clone())
        .take(3)
        .collect();
    let mut m = Metric::observed(
        "GC Cause",
        format!(
            "{} 种原因：{}；无原因 {} 个",
            by.len(),
            top.join(", "),
            unknown
        ),
        None,
        prov,
    );
    m.extra = Some(format!("{:?}", by));
    m
}

/// 5 · Collector：`Using X` 声明 + 参数侧证据。
pub fn collector(log: &GcLog) -> Metric {
    match &log.collector {
        Some(c) => Metric::observed(
            "Collector",
            format!("声明为 {c}；日志格式 {:?}", log.format),
            None,
            log.collector_prov.clone().into_iter().collect(),
        ),
        None => Metric::absent(
            "Collector",
            format!(
                "没有 Using 行（格式 {:?}）；JDK 8 传统格式需从 CommandLine flags 判读",
                log.format
            ),
        ),
    }
}

/// 6 · Young / Old / Mixed / Full 分类计数。
pub fn classes(log: &GcLog) -> Metric {
    let mut n = std::collections::BTreeMap::<&'static str, usize>::new();
    for e in &log.events {
        *n.entry(e.kind.name()).or_default() += 1;
    }
    let parts: Vec<String> = n.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let prov: Vec<_> = log
        .events
        .iter()
        .filter(|e| e.kind == GcKind::Full)
        .filter_map(|e| e.prov.clone())
        .take(2)
        .chain(
            log.events
                .iter()
                .filter(|e| e.kind == GcKind::Mixed)
                .filter_map(|e| e.prov.clone())
                .take(2),
        )
        .collect();
    Metric::observed("Young/Mixed/Full 分类", parts.join(", "), None, prov)
}

/// 7 · Allocation Rate：单位时间分配字节数。
///
/// 算法约束：**只用堆变化下界**，即「相邻两次 GC 之间的堆峰值增幅」。
/// GC 日志本身不含总分配量（分配在两次采样之间可能被回收），所以这里给出的是
/// **下界**，绝不自称精确值——这一条在报告 §12 里单列。
pub fn allocation_rate(log: &GcLog) -> Metric {
    let ev: Vec<&GcEvent> = log
        .events
        .iter()
        .filter(|e| e.heap_before.is_some() && e.uptime_s.is_some())
        .collect();
    if ev.len() < 2 {
        return Metric::absent("Allocation Rate", "完整周期不足 2 个，无法算区间分配");
    }
    let mut lower = 0u64;
    for w in ev.windows(2) {
        let prev_after = w[0].heap_after.unwrap_or(0) as i64;
        let next_before = w[1].heap_before.unwrap_or(0) as i64;
        if next_before > prev_after {
            lower += (next_before - prev_after) as u64;
        }
    }
    let span = ev.last().unwrap().uptime_s.unwrap_or(0.0) - ev[0].uptime_s.unwrap_or(0.0);
    if span <= 0.0 {
        return Metric::absent("Allocation Rate", "uptime 跨度非正");
    }
    let per_s = lower as f64 / span;
    let mut m = Metric::observed(
        "Allocation Rate",
        format!(
            "≥ {:.1} MiB/s（下界：只用堆增量，日志本身不含总分配量）",
            per_s / 1_048_576.0
        ),
        Some(per_s),
        ev.iter().filter_map(|e| e.prov.clone()).take(2).collect(),
    );
    m.extra = Some(format!("跨度 {span:.3} s，堆增量合计 {}", human(lower)));
    m
}

/// 8 · Promotion Rate：老年代增长速率（分代收集器才有意义）。
pub fn promotion_rate(log: &GcLog) -> Metric {
    let olds: Vec<(String, u64, u64, f64)> = log
        .events
        .iter()
        .filter_map(|e| {
            let g = e
                .generations
                .iter()
                .find(|(n, ..)| n == "Old regions" || n == "Tenured" || n == "ParOldGen")?;
            Some((g.0.clone(), g.1, g.2, e.uptime_s.unwrap_or(0.0)))
        })
        .collect();
    if olds.len() < 2 {
        return Metric::absent(
            "Promotion Rate",
            format!(
                "分代明细不足（只取到 {} 条老年代记录；无分代收集器本就没有这项）",
                olds.len()
            ),
        );
    }
    let span = olds.last().unwrap().3 - olds[0].3;
    // 只统计净增长（老年代可能因 Full GC 回落，回落不是晋升）
    let mut promoted = 0i64;
    for w in olds.windows(2) {
        if w[1].2 > w[0].2 {
            promoted += (w[1].2 - w[0].2) as i64;
        }
    }
    let age_sum: u64 = log.events.iter().filter_map(|e| e.promoted_bytes).sum();
    let rate = if span > 0.0 {
        promoted as f64 / span
    } else {
        0.0
    };
    let mut m = Metric::observed(
        "Promotion Rate",
        format!(
            "老年代净增 {} / {:.3} s = {:.1} KiB/s；age-table 记账字节合计 {}",
            human(promoted.max(0) as u64),
            span,
            rate / 1024.0,
            human(age_sum)
        ),
        Some(rate),
        log.events
            .iter()
            .filter(|e| !e.generations.is_empty())
            .filter_map(|e| e.prov.clone())
            .take(2)
            .collect(),
    );
    m.extra = Some(format!(
        "代名 {:?}",
        olds.iter()
            .map(|(n, ..)| n.as_str())
            .collect::<std::collections::HashSet<_>>()
    ));
    m
}

/// 9 · GC Overhead：STW 时间占观测跨度的比例。
pub fn overhead(log: &GcLog) -> Metric {
    let pause_ms: f64 = log.events.iter().filter_map(|e| e.pause_ms).sum();
    let ups: Vec<f64> = log.events.iter().filter_map(|e| e.uptime_s).collect();
    if ups.len() < 2 || pause_ms <= 0.0 {
        return Metric::absent("GC Overhead", "停顿合计为 0 或跨度不足");
    }
    let span_ms = (ups.last().unwrap() - ups[0]) * 1000.0;
    if span_ms <= 0.0 {
        return Metric::absent("GC Overhead", "uptime 跨度为 0（样本太短）");
    }
    let pct = pause_ms / span_ms * 100.0;
    let mut m = Metric::observed(
        "GC Overhead",
        format!(
            "STW 合计 {:.3} ms ÷ 观测跨度 {:.3} ms = {:.3}%",
            pause_ms, span_ms, pct
        ),
        Some(pct),
        log.events
            .iter()
            .filter(|e| e.pause_ms.is_some())
            .filter_map(|e| e.prov.clone())
            .take(2)
            .collect(),
    );
    m.extra = Some(format!(
        "跨度取自首末周期 uptime（{} → {}），**不等于应用运行总时长**",
        ups[0],
        ups.last().unwrap()
    ));
    m
}

/// 把应用侧自报分配量并进「Allocation Rate」指标的说明里。
///
/// 两个口径不一致是**正常且必须披露**的：GC 日志只能给出「两次 GC 之间的堆增量」，
/// 而应用计数包含被标量替换/提前回收的分配。差多少个数量级要写出来。
pub fn cross_check_alloc(ms: &mut [Metric], app_bytes: Option<u64>, span_s: f64) {
    let Some(app) = app_bytes else {
        if let Some(m) = ms.iter_mut().find(|m| m.name == "Allocation Rate") {
            m.extra = m
                .extra
                .clone()
                .map(|x| format!("{x}；无应用侧对照计数，该下界未经交叉验证"));
        }
        return;
    };
    let Some(m) = ms.iter_mut().find(|m| m.name == "Allocation Rate") else {
        return;
    };
    let lower = m.value.unwrap_or(0.0);
    let app_rate = app as f64 / span_s.max(1e-9);
    let ratio = if app_rate > 0.0 {
        lower / app_rate
    } else {
        f64::NAN
    };
    m.extra = Some(format!(
        "{}；应用侧自报分配 {} / {:.3} s = {:.1} MiB/s，两口径比 {:.2}×{} ⇒ {}",
        m.extra.clone().unwrap_or_default(),
        human(app),
        span_s,
        app_rate / 1_048_576.0,
        ratio,
        if ratio.is_finite() && (ratio > 10.0 || ratio < 0.1) {
            "（相差一个数量级级，说明堆增量法不可当作分配量使用）"
        } else {
            ""
        },
        if ratio.is_finite() && ratio > 10.0 {
            "堆增量法显著高估，必须改用 JFR 分配事件"
        } else if ratio.is_finite() {
            "两口径同数量级，下界可用"
        } else {
            "无法比较"
        }
    ));
}

/// 跑完九项。
pub fn analyse(log: &GcLog) -> Vec<Metric> {
    vec![
        cycles(log),
        pauses(log),
        heap_delta(log),
        causes(log),
        collector(log),
        classes(log),
        allocation_rate(log),
        promotion_rate(log),
        overhead(log),
    ]
}

/// GC 停顿与请求延迟的关系（§14.4 第 5 条）。
///
/// 结论必须是**有边界的**：GC 日志 + safepoint 日志能证明「应用被停顿了多久」，
/// 但**不能**证明「某个用户请求延迟是多少」——那需要请求侧数据。这里显式产出
/// 一个 `LatencyLinkage`，把可断言与不可断言分开写。
#[derive(Debug, Clone, serde::Serialize)]
pub struct LatencyLinkage {
    pub stw_total_ms: f64,
    pub stw_events: usize,
    pub safepoint_total_ms: f64,
    /// 与 GC 事件重叠的 safepoint 数（按 uptime 对齐）
    pub matched_safepoints: usize,
    /// 是否具备请求侧数据（本轮全部样本都没有）
    pub request_data_available: bool,
    pub claim: String,
}

pub fn latency_linkage(log: &GcLog) -> LatencyLinkage {
    let stw: Vec<f64> = log.events.iter().filter_map(|e| e.pause_ms).collect();
    let sp_total_ms: f64 = log
        .safepoints
        .iter()
        .map(|s| s.total_ns as f64 / 1_000_000.0)
        .sum();
    let mut matched = 0usize;
    for s in &log.safepoints {
        if let Some(t) = s.uptime_s {
            // 同一 uptime 上既有 GC 停顿又有 safepoint ⇒ 可关联（不是相等）
            if log
                .events
                .iter()
                .any(|e| e.uptime_s.map(|u| (u - t).abs() < 0.001).unwrap_or(false))
            {
                matched += 1;
            }
        }
    }
    LatencyLinkage {
        stw_total_ms: stw.iter().sum(),
        stw_events: stw.len(),
        safepoint_total_ms: sp_total_ms,
        matched_safepoints: matched,
        request_data_available: false,
        claim: format!(
            "可断言：GC 造成 {nstw} 次 STW、合计 {:.3} ms，其中 {matched} 次与 safepoint 记录时刻对齐（safepoint 合计 {:.3} ms）。不可断言：任何「用户请求延迟 = GC 停顿」的等式——本轮样本没有请求侧数据，两者只能作为**共因证据**并列呈现。",
            stw.iter().sum::<f64>(),
            sp_total_ms,
            nstw = stw.len()
        ),
    }
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[s.len() / 2]
}

fn median_u64(v: &[u64]) -> u64 {
    if v.is_empty() {
        return 0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[s.len() / 2]
}

pub fn human(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b >= K * K * K {
        format!("{:.2} GiB", b / (K * K * K))
    } else if b >= K * K {
        format!("{:.2} MiB", b / (K * K))
    } else if b >= K {
        format!("{:.1} KiB", b / K)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gclog::{parse, LogFormat};

    fn fixture(name: &str) -> Option<GcLog> {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/gc")
            .join(name);
        p.exists().then(|| parse(&p).expect("解析真样本不应失败"))
    }

    #[test]
    fn nine_metrics_all_return_a_verdict() {
        let log = match fixture("g1-promote.log") {
            Some(l) => l,
            None => return,
        };
        let ms = analyse(&log);
        assert_eq!(ms.len(), 9);
        for m in &ms {
            // 每项要么有观测值，要么显式说明为什么没有——不允许空字符串
            assert!(
                !m.summary.is_empty() || m.absent_reason.is_some(),
                "{:?}",
                m.name
            );
        }
        // 分类项必须出现 Young；Mixed/Full 是否存在取决于样本，不做无依据断言
        let cls = ms
            .iter()
            .find(|m| m.name == "Young/Mixed/Full 分类")
            .unwrap();
        assert!(cls.summary.contains("Young"), "{}", cls.summary);
    }

    #[test]
    fn mixed_and_full_are_distinguishable_across_fixtures() {
        // §14.1 第 6 项要求 Young/Old/Mixed/Full 能分开：Mixed 与 Full 各靠专项样本，
        // 这里跨样本验总量，避免「只测了 Young 就说分类可用」。
        let mut kinds: std::collections::BTreeSet<&'static str> = Default::default();
        for name in ["g1-churn.log", "g1-mixed.log", "g1-full.log", "g1-hum.log"] {
            if let Some(l) = fixture(name) {
                for e in &l.events {
                    if !e.incomplete {
                        kinds.insert(e.kind.name());
                    }
                }
            }
        }
        assert!(kinds.contains("Young"), "{kinds:?}");
        assert!(kinds.contains("Full"), "缺少 Full GC 样本：{kinds:?}");
        assert!(kinds.contains("Mixed"), "缺少 Mixed GC 样本：{kinds:?}");
        assert!(kinds.contains("Concurrent"), "缺少并发周期样本：{kinds:?}");
    }

    #[test]
    fn io_thread_runnable_has_no_cpu_evidence() {
        // §14.4 第 2 条的实证锚点：阻塞在 socket read 的线程状态是 RUNNABLE，
        // 但 cpu/elapsed 比≈0，因此绝不能把状态直接翻译成「正在用 CPU」。
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        let p = dir.join("io.txt");
        if !p.exists() {
            return;
        }
        let ts = crate::threaddump::parse(&p).unwrap();
        let io = ts
            .iter()
            .find(|t| t.name == "io-read")
            .expect("io-read 应在样本里");
        assert_eq!(io.state, crate::threaddump::JavaState::Runnable);
        let (implied, why) = io.cpu_implied();
        assert!(!implied, "RUNNABLE 的 socket read 被当成了 CPU 使用：{why}");
        assert!(io.cpu_ratio().unwrap() < 0.01, "{:?}", io.cpu_ratio());
    }

    #[test]
    fn allocation_rate_is_declared_as_a_lower_bound() {
        let log = match fixture("g1-churn.log") {
            Some(l) => l,
            None => return,
        };
        let m = allocation_rate(&log);
        assert!(
            m.summary.contains("下界"),
            "分配速率必须自称下界：{}",
            m.summary
        );
        assert!(m.value.unwrap_or(0.0) > 0.0);
    }

    #[test]
    fn promotion_rate_absent_for_non_generational() {
        // ZGC 没有分代明细：必须是 absent，而不是 0
        let log = match fixture("zgc-churn.log") {
            Some(l) => l,
            None => return,
        };
        let m = promotion_rate(&log);
        assert!(
            m.absent_reason.is_some(),
            "ZGC 不该凭空造出晋升速率：{}",
            m.summary
        );
    }

    #[test]
    fn legacy_collector_absence_is_reported_not_guessed() {
        let log = match fixture("jdk8-serial.log") {
            Some(l) => l,
            None => return,
        };
        let m = collector(&log);
        // JDK 8 传统格式没有 `Using X` 行：要报 absent 并指出要从 flags 判读
        assert!(
            m.absent_reason.is_some() || m.summary.contains("Legacy"),
            "{:?}",
            m
        );
        assert_eq!(log.format, LogFormat::Legacy);
    }

    #[test]
    fn latency_linkage_refuses_to_equate_pause_with_request_latency() {
        let log = match fixture("g1-churn.log") {
            Some(l) => l,
            None => return,
        };
        let l = latency_linkage(&log);
        assert!(!l.request_data_available);
        assert!(l.claim.contains("不可断言"), "{}", l.claim);
        assert!(l.stw_total_ms > 0.0);
    }

    #[test]
    fn overhead_uses_span_from_events_not_wallclock() {
        let log = match fixture("parallel-churn.log") {
            Some(l) => l,
            None => return,
        };
        let m = overhead(&log);
        assert!(m.summary.contains("%"), "{}", m.summary);
        assert!(m.extra.unwrap_or_default().contains("不等于应用运行总时长"));
    }
}
