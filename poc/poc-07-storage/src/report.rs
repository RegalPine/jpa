//! §10.5 八指标的汇总与输出（JSON / console **同源**）。
//!
//! 同源是硬要求：报告里任何一处数字都必须能在 JSON 里找到同一个值。
//! 早期 PoC 常见错误是 console 现算一遍、JSON 另一遍，最后两份报告结论不同。
//! 因此这里只做一次 `build()`，console 与 JSON 都是它的投影。
//!
//! 输出脱敏：所有落盘文本都过 [`redact`]，把用户主目录换成 `$HOME`
//! （计划 §12 的 console 脱敏口径；报告要进仓库，不能带个人路径）。

use std::path::Path;

use serde::Serialize;

use crate::scenarios::{ArmSummary, ScenarioOutcome};

/// 八指标名（顺序即报告表顺序，`JPA-09-004` §10.5）。
pub const METRICS: [&str; 8] = [
    "写入吞吐",
    "查询延迟",
    "文件大小",
    "内存峰值",
    "CPU",
    "索引构建",
    "恢复时间",
    "数据完整性",
];

/// 门槛规则类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Rule {
    /// 吞吐下限（行/秒）：比**中位耗时**换算的 `rows_per_sec`，不比 min
    /// ——`POC-07-实验报告.md` §9.3 第 1 条。
    ThroughputMin,
    /// 延迟上限（毫秒）：比 **p95**——§9.2 的「3 次 max 近似 p95」与
    /// ≥ 20 样本的真实 p95 在代码里是同一个字段（见 `scenarios::percentile`）。
    LatencyP95Max,
}

/// §9.2 DoD-4 门槛表的一行。
#[derive(Debug, Clone, Copy)]
pub struct Threshold {
    /// 臂名
    pub arm: &'static str,
    /// 场景名
    pub scenario: &'static str,
    /// 规则
    pub rule: Rule,
    /// 门槛值（行/秒 或 毫秒）
    pub limit: f64,
    /// 基线实测值（写进报告便于回溯，来源 = S0 正序主基准中位数）
    pub basis: &'static str,
    /// 是否参与判定。§9.3 第 3 条：C 臂吞吐跨轮 38% 波动，只作数量级下界。
    pub judged: bool,
}

/// **§9.2 门槛表逐字入码**（D-11）。
///
/// 为什么必须写进代码而不是留在报告里：`POC-07-实验报告.md` §9.5 登记了
/// 一个门禁设计缺陷——`ScenarioOutcome::ok` 取自 `verdict.passed`，语义是
/// **结果正确性**，不编码性能门槛，所以「门禁 `12-poc-07` 退出码 0」当时
/// 只能证明三臂跑通、不能证明 DoD-4 通过。把门槛搬进来后，超门槛直接
/// 非零退出，`ok` 与 DoD-4 才算同一件事。
///
/// 数值来源：基线 = S0 正序主基准中位数（吞吐 × 0.7 / 延迟 × 1.3）。
/// 改动存储层的任何 WP 都必须在同机器同参数复跑并与本表比对（ADR-004）。
pub const THRESHOLDS: [Threshold; 15] = [
    // —— A-sqlite：7 项 ——
    Threshold {
        arm: "A-sqlite",
        scenario: "bulk-write",
        rule: Rule::ThroughputMin,
        limit: 1_024_272.0,
        basis: "1 463 245 行/秒",
        judged: true,
    },
    Threshold {
        arm: "A-sqlite",
        scenario: "time-range",
        rule: Rule::LatencyP95Max,
        limit: 50.36,
        basis: "36.64 ms（max 38.74）",
        judged: true,
    },
    Threshold {
        arm: "A-sqlite",
        scenario: "thread-filter",
        rule: Rule::LatencyP95Max,
        limit: 7.29,
        basis: "5.56 ms（max 5.61）",
        judged: true,
    },
    Threshold {
        arm: "A-sqlite",
        scenario: "method-filter",
        rule: Rule::LatencyP95Max,
        limit: 96.27,
        basis: "73.56 ms（max 74.05）",
        judged: true,
    },
    Threshold {
        arm: "A-sqlite",
        scenario: "trace-lookup",
        rule: Rule::LatencyP95Max,
        limit: 0.12,
        basis: "0.02 ms（max 0.09）",
        judged: true,
    },
    Threshold {
        arm: "A-sqlite",
        scenario: "multi-condition",
        rule: Rule::LatencyP95Max,
        limit: 0.81,
        basis: "0.21 ms（max 0.62）",
        judged: true,
    },
    Threshold {
        arm: "A-sqlite",
        scenario: "concurrent-read",
        rule: Rule::LatencyP95Max,
        limit: 22.10,
        basis: "14.65 ms（max 17.00）",
        judged: true,
    },
    // —— B-hybrid：7 项 ——
    Threshold {
        arm: "B-hybrid",
        scenario: "bulk-write",
        rule: Rule::ThroughputMin,
        limit: 255_322.0,
        basis: "364 746 行/秒",
        judged: true,
    },
    Threshold {
        arm: "B-hybrid",
        scenario: "time-range",
        rule: Rule::LatencyP95Max,
        limit: 29.54,
        basis: "22.52 ms（max 22.72）",
        judged: true,
    },
    Threshold {
        arm: "B-hybrid",
        scenario: "thread-filter",
        rule: Rule::LatencyP95Max,
        limit: 148.58,
        basis: "114.25 ms（max 114.29）",
        judged: true,
    },
    Threshold {
        arm: "B-hybrid",
        scenario: "method-filter",
        rule: Rule::LatencyP95Max,
        limit: 232.71,
        basis: "170.13 ms（max 179.01）",
        judged: true,
    },
    Threshold {
        arm: "B-hybrid",
        scenario: "trace-lookup",
        rule: Rule::LatencyP95Max,
        limit: 161.69,
        basis: "120.84 ms（max 124.38）",
        judged: true,
    },
    Threshold {
        arm: "B-hybrid",
        scenario: "multi-condition",
        rule: Rule::LatencyP95Max,
        limit: 25.79,
        basis: "19.61 ms（max 19.84）",
        judged: true,
    },
    Threshold {
        arm: "B-hybrid",
        scenario: "concurrent-read",
        rule: Rule::LatencyP95Max,
        limit: 181.91,
        basis: "133.61 ms（max 139.93）",
        judged: true,
    },
    // —— C-memory：只登记不判定（§9.3 第 3 条）——
    Threshold {
        arm: "C-memory",
        scenario: "bulk-write",
        rule: Rule::ThroughputMin,
        limit: 16_684_079.0,
        basis: "23 834 399 行/秒（跨轮 38.3% 波动）",
        judged: false,
    },
];

/// 门槛表的逐项判定结果。
#[derive(Debug, Clone, Serialize)]
pub struct GateRow {
    /// 臂
    pub arm: &'static str,
    /// 场景
    pub scenario: &'static str,
    /// 规则（可读文本）
    pub rule: String,
    /// 门槛值
    pub limit: f64,
    /// 基线实测值（直接从 [`THRESHOLDS`] 带过来，console 与 JSON 都要能回溯）
    pub basis: &'static str,
    /// 实测值（未采集为 NaN）
    pub observed: f64,
    /// `Some(true/false)` = 参与判定的结果；`None` = 不参与或不可判
    pub passed: Option<bool>,
    /// 判定用的观测口径 + 告警（分布未定 / 样本不足）
    pub detail: String,
}

/// 门槛判定汇总。
#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    /// 本表是否适用于本次规模（§9.2 的门槛只在 1 000 000 行主基准上成立）
    pub applicable: bool,
    /// 不适用时的原因
    pub reason: String,
    /// 逐项结果
    pub rows: Vec<GateRow>,
    /// 参与判定且未通过数
    pub failed: usize,
    /// 参与判定但未采集/跑失败数（不能当成通过）
    pub missing: usize,
    /// 分布未定（max/min 差 > 30%）的项数（§9.3 第 2 条）
    pub unsettled: usize,
    /// p95 口径说明（样本不足时它是 max 的近似）
    pub p95_basis: String,
    /// 汇总判定
    pub verdict: String,
}

/// 把门槛表对照实测 outcomes 打分。
///
/// 三条口径直接继承 §9.3：吞吐比中位数、延迟比 p95、C 臂不判定。
/// 另外两条是本函数自己的安全约束：
/// - **未采集不算通过**（缺场景 → `missing`，verdict 降为 PASS_WITH_LIMITATIONS）；
/// - **规模不匹配时不做判定**（§9.2 的门槛值是 1M 行的，20 万行自测跑不出可比数字）。
pub fn evaluate_gate(arms: &[ArmSummary], rows: usize) -> Gate {
    let applicable = rows >= crate::MAIN_ROWS;
    let mut out = Gate {
        applicable,
        reason: String::new(),
        rows: Vec::new(),
        failed: 0,
        missing: 0,
        unsettled: 0,
        p95_basis: String::new(),
        verdict: "NOT_APPLICABLE".to_string(),
    };
    if !applicable {
        out.reason = format!(
            "本次规模 {rows} 行 < 主基准 {} 行，§9.2 门槛不适用（只做数据正确性检查）",
            crate::MAIN_ROWS
        );
        return out;
    }
    let mut min_samples = usize::MAX;
    let mut max_samples = 0usize;
    for th in THRESHOLDS {
        let observed = arms
            .iter()
            .find(|a| a.arm == th.arm)
            .and_then(|a| find(a, th.scenario));
        let (value, detail) = match (observed, th.rule) {
            (Some(o), Rule::ThroughputMin) => (
                if o.ok { Some(o.rows_per_sec) } else { None },
                format!(
                    "中位 {:.2} ms → 吞吐；p50/min/max {} / {} / {}",
                    o.median_ms, o.median_ms, o.min_ms, o.max_ms
                ),
            ),
            (Some(o), Rule::LatencyP95Max) => (
                if o.ok { Some(o.p95_ms) } else { None },
                format!(
                    "p95 {:.2} ms（样本 {}，min {:.2}）",
                    o.p95_ms, o.repeats, o.min_ms
                ),
            ),
            (None, _) => (None, "该臂/场景未采集".to_string()),
        };
        let mut detail = detail;
        let mut passed = None;
        if let Some(o) = observed {
            if o.ok && o.repeats > 0 {
                min_samples = min_samples.min(o.repeats);
                max_samples = max_samples.max(o.repeats);
            }
            // §9.3 第 2 条：max/min 差 > 30% 只能标「分布未定」，不得据此调参。
            if o.ok && o.min_ms > 0.0 && (o.max_ms - o.min_ms) / o.min_ms > 0.30 {
                out.unsettled += 1;
                detail.push_str("；分布未定（max/min 差 > 30%，不得据此调参）");
            }
        }
        // `value` 己在上方按 `o.ok` 过滤过，这里不再重复判断（重复判断会
        // 让「跑失败」与「未采集」两条路径在不同处得出不同结论）。
        if let Some(value) = value {
            if th.judged {
                let ok = match th.rule {
                    Rule::ThroughputMin => value >= th.limit,
                    Rule::LatencyP95Max => value <= th.limit,
                };
                passed = Some(ok);
                if ok {
                    let margin = match th.rule {
                        Rule::ThroughputMin => (value / th.limit - 1.0) * 100.0,
                        Rule::LatencyP95Max => (1.0 - value / th.limit) * 100.0,
                    };
                    detail.push_str(&format!("；✓ 余量 {margin:.1}%"));
                } else {
                    out.failed += 1;
                    let over = match th.rule {
                        Rule::ThroughputMin => (1.0 - value / th.limit) * 100.0,
                        Rule::LatencyP95Max => (value / th.limit - 1.0) * 100.0,
                    };
                    detail.push_str(&format!("；✗ 超门槛 {over:.1}%"));
                }
            } else {
                detail.push_str("；仅参考（§9.3 第 3 条：C 臂不参与判定）");
            }
        } else if th.judged {
            out.missing += 1;
        }
        out.rows.push(GateRow {
            arm: th.arm,
            scenario: th.scenario,
            basis: th.basis,
            rule: match th.rule {
                Rule::ThroughputMin => format!("≥ {:.0} 行/秒", th.limit),
                Rule::LatencyP95Max => format!("≤ {:.2} ms", th.limit),
            },
            limit: th.limit,
            observed: value.unwrap_or(f64::NAN),
            passed,
            detail,
        });
    }
    out.p95_basis = if max_samples >= 20 {
        format!("真实 p95（样本 {min_samples}~{max_samples}，≥ 20）")
    } else {
        format!(
            "p95 由 {min_samples}~{max_samples} 样本近似（n=3 时等于 max，未达 §12 第 3 条的 ≥ 20 样本）"
        )
    };
    out.verdict = if out.failed > 0 {
        "FAIL"
    } else if out.missing > 0 {
        "PASS_WITH_LIMITATIONS"
    } else {
        "PASS"
    }
    .to_string();
    out
}

/// 一行指标：一个指标 × 一个臂。
#[derive(Debug, Clone, Serialize)]
pub struct MetricRow {
    /// 指标名（[`METRICS`] 之一）
    pub metric: &'static str,
    /// 臂名
    pub arm: &'static str,
    /// 值（字符串化，保留单位；便于 console 直接排表）
    pub value: String,
    /// 数值（可排序时给出，否则 NaN）
    pub number: f64,
    /// 该值的出处场景，便于回查
    pub source: String,
}

/// 实验元信息。
#[derive(Debug, Clone, Serialize)]
pub struct Meta {
    /// epoch 毫秒
    pub generated_at_unix_ms: u64,
    /// `uname -srm`
    pub host: String,
    /// `rustc --version`
    pub rustc: String,
    /// 逻辑核数
    pub cores: usize,
    /// 总内存字节
    pub mem_bytes: u64,
    /// 规模（行数）
    pub rows: usize,
    /// 每场景重复次数
    pub repeats: usize,
    /// 列式块行数
    pub block_rows: usize,
    /// 数据集根目录（已脱敏）
    pub root: String,
    /// 臂序（`forward` = A→B→C，`reverse` = 反序控制实验）。跨轮对比时
    /// 必须知道臂序，否则无法区分「性能漂移」与「同进程串行副作用」（R-28）。
    pub arm_order: String,
    /// 实验开始时的 load average（1 / 5 / 15 分钟）
    pub load_avg_start: [f64; 3],
    /// 实验结束时的 load average（1 / 5 / 15 分钟）
    pub load_avg_end: [f64; 3],
}

/// 完整报告。
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// 元信息
    pub meta: Meta,
    /// 三臂汇总
    pub arms: Vec<ArmSummary>,
    /// 八指标表
    pub metrics: Vec<MetricRow>,
    /// 结论条目（§10.6 六项分类逐条给出）
    pub conclusions: Vec<String>,
    /// §9.2 门槛判定（D-11：与八指标同源，门禁直接读它的 failed 计数判红）
    pub gate: Gate,
}

/// 取一个场景（同臂内按名查）。
fn find<'a>(arm: &'a ArmSummary, scenario: &str) -> Option<&'a ScenarioOutcome> {
    arm.outcomes.iter().find(|o| o.scenario == scenario)
}

/// 中位查询延迟（五个查询场景的加权：按命中行数归一后的 p50 之和没有意义，
/// 因此取**单场景中位数的最大值**作为「最差查询」并另记均值）。
fn query_latency(arm: &ArmSummary) -> (f64, f64) {
    let queries = [
        "time-range",
        "thread-filter",
        "method-filter",
        "trace-lookup",
        "multi-condition",
    ];
    let mut worst = 0.0f64;
    let mut sum = 0.0f64;
    let mut n = 0usize;
    for name in queries {
        if let Some(outcome) = find(arm, name) {
            if outcome.ok {
                worst = worst.max(outcome.median_ms);
                sum += outcome.median_ms;
                n += 1;
            }
        }
    }
    let mean = if n > 0 { sum / n as f64 } else { 0.0 };
    (worst, mean)
}

/// 内存峰值（MiB）：该臂所有场景 + 索引构建的**驻留集增量**最大值。
/// 故意不用 `ru_maxrss`：它是进程生命周期高水位，三臂同进程按 A→B→C 跑会
/// 把后跑的臂一并抬高；也不用驻留集绝对值：前臂释放的页未必归还 OS。
/// 两者都登记在臂注里，但判定口径只能是区间增量。
fn rss_delta_max(arm: &ArmSummary) -> f64 {
    arm.outcomes
        .iter()
        .map(|o| o.rss_delta_mib)
        .fold(arm.index_rss_delta_mib, f64::max)
}

/// 总 CPU 秒。
fn cpu_total(arm: &ArmSummary) -> f64 {
    arm.outcomes.iter().map(|o| o.cpu_secs).sum::<f64>() + arm.index_cpu_secs
}

/// 把三臂汇总折成八指标表。
pub fn build(meta: Meta, arms: Vec<ArmSummary>, conclusions: Vec<String>) -> Report {
    let gate = evaluate_gate(&arms, meta.rows);
    let mut metrics = Vec::new();
    for arm in &arms {
        let bulk = find(arm, "bulk-write");
        let small = find(arm, "small-batch-insert");
        let (worst, mean) = query_latency(arm);
        let crash = find(arm, "crash-recovery");
        let rows: Vec<(&'static str, String, f64, String)> = vec![
            (
                METRICS[0],
                format!("{:.0} 行/秒", bulk.map(|o| o.rows_per_sec).unwrap_or(0.0)),
                bulk.map(|o| o.rows_per_sec).unwrap_or(f64::NAN),
                "bulk-write".to_string(),
            ),
            (
                METRICS[1],
                format!("最差 {:.1} ms / 均值 {:.1} ms", worst, mean),
                worst,
                "time-range…multi-condition".to_string(),
            ),
            (
                METRICS[2],
                human_bytes(arm.data_bytes),
                arm.data_bytes as f64,
                "数据集目录递归求和".to_string(),
            ),
            (
                METRICS[3],
                format!("{:.1} MiB", rss_delta_max(arm)),
                rss_delta_max(arm),
                format!(
                    "驻留集增量峰值；进程高水位 {:.0} MiB 仅作上界",
                    arm.high_water_mib
                ),
            ),
            (
                METRICS[4],
                format!("{:.2} 核秒", cpu_total(arm)),
                cpu_total(arm),
                "全部场景 + 索引".to_string(),
            ),
            (
                METRICS[5],
                format!("{:.0} ms", arm.index_ms),
                arm.index_ms,
                if arm.arm == "B-hybrid" {
                    "manifest 提交点"
                } else {
                    "CREATE INDEX"
                }
                .to_string(),
            ),
            (
                METRICS[6],
                match crash {
                    Some(o) if o.ok => format!("{:.0} ms（恢复 {} 行）", o.median_ms, o.rows),
                    Some(o) => format!("失败：{}", o.note),
                    None => "未采集".to_string(),
                },
                crash.map(|o| o.median_ms).unwrap_or(f64::NAN),
                "crash-recovery".to_string(),
            ),
            (
                METRICS[7],
                if arm.integrity_ok {
                    format!("一致（{:016x}）", arm.checksum)
                } else {
                    format!(
                        "不一致：读回 {:016x} 期望 {:016x}",
                        arm.checksum, arm.expected_checksum
                    )
                },
                if arm.integrity_ok { 1.0 } else { 0.0 },
                "全量扫描 FNV-1a".to_string(),
            ),
        ];
        for (metric, value, number, source) in rows {
            metrics.push(MetricRow {
                metric,
                arm: arm.arm,
                value,
                number,
                source,
            });
        }
        // 小批量单独成行：它决定「采集线程能否边采边写」。
        metrics.push(MetricRow {
            metric: METRICS[0],
            arm: arm.arm,
            value: format!(
                "小批量 {:.0} 行/秒（100 行/批）",
                small.map(|o| o.rows_per_sec).unwrap_or(0.0)
            ),
            number: small.map(|o| o.rows_per_sec).unwrap_or(f64::NAN),
            source: "small-batch-insert".to_string(),
        });
    }
    Report {
        meta,
        arms,
        metrics,
        conclusions,
        gate,
    }
}

/// 人类可读字节。
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

/// 脱敏：把用户主目录替换成 `$HOME`。报告要进仓库，不能带个人路径。
pub fn redact(text: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut out = text.to_string();
    if !home.is_empty() {
        out = out.replace(home.as_str(), "$HOME");
    }
    for prefix in ["/Users/", "/home/"] {
        if let Some(index) = out.find(prefix) {
            let tail = &out[index + prefix.len()..];
            if let Some(end) = tail.find('/').or(Some(tail.len())) {
                let name = &tail[..end];
                if !name.is_empty() && name != "$HOME" {
                    out = out.replace(&format!("{prefix}{name}"), "$HOME");
                }
            }
        }
    }
    out
}

impl Report {
    /// JSON 输出（已脱敏）。
    pub fn json(&self) -> String {
        let text = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string());
        redact(&text)
    }

    /// 门禁退出码：只有「适用且真有超门槛」才判红。
    ///
    /// 为什么 `missing` 不判红：`--arms B-hybrid` 的单臂复测（R-28 就要跑这个）
    /// 会天然缺另外两臂的 14 项，拿它判 FAIL 会把控制实验变成假阳。这种情况
    /// 给 `PASS_WITH_LIMITATIONS` 并把 `missing` 计数量写进报告，由人裁定覆盖范围。
    pub fn gate_exit_code(&self) -> i32 {
        if self.gate.applicable && self.gate.failed > 0 {
            3
        } else {
            0
        }
    }

    /// console 输出（与 JSON 同源，已脱敏）。
    pub fn console(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "POC-07 存储选型实验　规模 {} 行　重复 {} 次　块 {} 行\n",
            self.meta.rows, self.meta.repeats, self.meta.block_rows
        ));
        out.push_str(&format!(
            "环境 {} / {} / {} 核\n\n",
            self.meta.host, self.meta.rustc, self.meta.cores
        ));
        out.push_str("八指标（§10.5）\n");
        out.push_str(&format!(
            "{:<10}{:<22}{:<22}{:<22}\n",
            "指标", "A-sqlite", "B-hybrid", "C-memory"
        ));
        out.push_str(&format!(
            "{:<10}{:<22}{:<22}{:<22}\n",
            "----------",
            "----------------------",
            "----------------------",
            "----------------------"
        ));
        for metric in METRICS {
            let mut cells = Vec::with_capacity(ARMS_LEN);
            for arm in ["A-sqlite", "B-hybrid", "C-memory"] {
                let cell = self
                    .metrics
                    .iter()
                    .find(|row| row.metric == metric && row.arm == arm)
                    .map(|row| row.value.clone())
                    .unwrap_or_else(|| "—".to_string());
                cells.push(truncate(&cell, 21));
            }
            out.push_str(&format!(
                "{:<10}{:<22}{:<22}{:<22}\n",
                metric, cells[0], cells[1], cells[2]
            ));
        }
        out.push_str("\n十场景明细（§10.4）\n");
        for arm in &self.arms {
            out.push_str(&format!(
                "\n[{}] 数据集 {}　{}",
                arm.arm,
                human_bytes(arm.data_bytes),
                arm.note
            ));
            out.push('\n');
            for outcome in &arm.outcomes {
                out.push_str(&format!(
                    "  {:<20} p50 {:>10.2} ms  行 {:>9}  {:>12} 行/秒  {}",
                    outcome.scenario,
                    outcome.median_ms,
                    outcome.rows,
                    outcome.rows_per_sec.round(),
                    if outcome.ok { "OK" } else { "FAIL" }
                ));
                if !outcome.note.is_empty() {
                    out.push_str(&format!("　{}", outcome.note));
                }
                out.push('\n');
            }
        }
        out.push_str("\n§9.2 DoD-4 门槛判定（D-11：超门槛直接非零退出）\n");
        out.push_str(&format!(
            "判定口径：{}　汇总：{}\n",
            if self.gate.applicable {
                self.gate.p95_basis.as_str()
            } else {
                self.gate.reason.as_str()
            },
            self.gate.verdict
        ));
        out.push_str(&format!(
            "{:<10}{:<19}{:<17}{:>13}{:>13}  {}\n",
            "臂", "场景", "门槛", "基线", "实测", "判定"
        ));
        for row in &self.gate.rows {
            let observed = if row.observed.is_nan() {
                "未采集".to_string()
            } else {
                format!("{:.2}", row.observed)
            };
            let mark = match row.passed {
                Some(true) => "✓",
                Some(false) => "✗",
                None => "—",
            };
            out.push_str(&format!(
                "{:<10}{:<19}{:<17}{:>13}{:>13}  {} {}",
                row.arm,
                row.scenario,
                truncate(&row.rule, 16),
                truncate(row.basis, 12),
                truncate(&observed, 12),
                mark,
                truncate(&row.detail, 60)
            ));
            out.push('\n');
        }
        out.push_str(&format!(
            "未通过 {} 项；未采集 {} 项；分布未定 {} 项\n",
            self.gate.failed, self.gate.missing, self.gate.unsettled
        ));
        out.push_str("\n结论（自动草稿，含 §10.6 六项分类）\n");
        // 不自动编号：§10.6 的四条本身带「1) … 6)」，再加一层会变成「3. 1) …」。
        for line in &self.conclusions {
            out.push_str(&format!("- {line}\n"));
        }
        redact(&out)
    }

    /// 落盘：`<stem>.json` + `<stem>.txt`（同源两份）。
    pub fn write_to(&self, dir: &Path, stem: &str) -> std::io::Result<(String, String)> {
        std::fs::create_dir_all(dir)?;
        let json_path = dir.join(format!("{stem}.json"));
        let text_path = dir.join(format!("{stem}.txt"));
        std::fs::write(&json_path, self.json())?;
        std::fs::write(&text_path, self.console())?;
        Ok((
            json_path.display().to_string(),
            text_path.display().to_string(),
        ))
    }
}

const ARMS_LEN: usize = 3;

/// 截断到 `max` 个字符（按字符而非字节，中文列宽才不会切坏 UTF-8）。
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个能过门槛的完整三臂汇总（1M 行，门槛表全部有对应场景）。
    fn passing_arms() -> Vec<ArmSummary> {
        // 预留一半余量：门槛表改了这些用例也会跟着改，不需要手工追平。
        let latency: std::collections::HashMap<(&'static str, &'static str), f64> = THRESHOLDS
            .iter()
            .filter(|t| t.rule == Rule::LatencyP95Max)
            .map(|t| ((t.arm, t.scenario), t.limit * 0.5))
            .collect();
        let throughput: std::collections::HashMap<&'static str, f64> = THRESHOLDS
            .iter()
            .filter(|t| t.rule == Rule::ThroughputMin)
            .map(|t| (t.arm, t.limit * 2.0))
            .collect();
        let mut arms = Vec::new();
        for arm in ARMS_ITER {
            let mut outcomes = Vec::new();
            for scenario in SCENARIO_ITER {
                let ms = latency
                    .get(&(arm, scenario))
                    .copied()
                    .unwrap_or(1.0 + scenario.len() as f64);
                outcomes.push(ScenarioOutcome {
                    scenario,
                    arm,
                    repeats: 24,
                    median_ms: ms * 0.7,
                    min_ms: ms * 0.5,
                    max_ms: ms,
                    p95_ms: ms,
                    samples_ms: vec![ms; 24],
                    load_avg_1m: 3.0,
                    rows_per_sec: throughput.get(arm).copied().unwrap_or(1_000.0),
                    rows: 1_000_000,
                    cpu_secs: 1.0,
                    rss_delta_mib: 1.0,
                    ok: true,
                    note: String::new(),
                });
            }
            arms.push(ArmSummary {
                arm,
                outcomes,
                ..Default::default()
            });
        }
        arms
    }

    const ARMS_ITER: [&str; 3] = ["A-sqlite", "B-hybrid", "C-memory"];
    const SCENARIO_ITER: [&str; 9] = [
        "bulk-write",
        "time-range",
        "thread-filter",
        "method-filter",
        "trace-lookup",
        "multi-condition",
        "concurrent-read",
        "small-batch-insert",
        "write-read-parallel",
    ];

    #[test]
    fn thresholds_table_covers_fourteen_judged_rows_and_excludes_c() {
        // §9.2 表格是 A 7 项 + B 7 项 = 14 项参与判定，C 只登记不判定。
        let judged: Vec<&Threshold> = THRESHOLDS.iter().filter(|t| t.judged).collect();
        assert_eq!(judged.len(), 14);
        assert!(judged.iter().all(|t| t.arm != "C-memory"));
        assert_eq!(THRESHOLDS.len(), 15);
        // B concurrent-read 是 R-28 的那一项，门槛值必须与报告 §9.2 逐字相同。
        let b_conc = THRESHOLDS
            .iter()
            .find(|t| t.arm == "B-hybrid" && t.scenario == "concurrent-read")
            .unwrap();
        assert_eq!(b_conc.limit, 181.91);
        assert_eq!(b_conc.rule, Rule::LatencyP95Max);
    }

    #[test]
    fn gate_passes_when_every_arm_is_within_thresholds() {
        let gate = evaluate_gate(&passing_arms(), 1_000_000);
        assert!(gate.applicable);
        assert_eq!(gate.failed, 0, "全部达标却判红: {gate:?}");
        assert_eq!(gate.missing, 0);
        assert_eq!(gate.verdict, "PASS");
    }

    #[test]
    fn gate_fails_when_b_concurrent_read_exceeds_p95() {
        // 复现 §9.5 的最终轮：B concurrent-read 中位 202.56 / max 241.29。
        // 当时门禁退出码是 0（D-11），现在必须非零。
        let mut arms = passing_arms();
        let b = arms.iter_mut().find(|a| a.arm == "B-hybrid").unwrap();
        let outcome = b
            .outcomes
            .iter_mut()
            .find(|o| o.scenario == "concurrent-read")
            .unwrap();
        outcome.p95_ms = 241.29;
        let gate = evaluate_gate(&arms, 1_000_000);
        assert_eq!(gate.failed, 1, "应只判红 B concurrent-read: {gate:?}");
        assert_eq!(gate.verdict, "FAIL");
        let row = gate
            .rows
            .iter()
            .find(|r| r.arm == "B-hybrid" && r.scenario == "concurrent-read")
            .unwrap();
        assert_eq!(row.passed, Some(false));
        assert!(row.detail.contains("超门槛"), "{}", row.detail);
        let report = build(sample_meta(), arms, Vec::new());
        assert_eq!(report.gate_exit_code(), 3, "超门槛必须非零退出");
        assert!(report.console().contains("§9.2 DoD-4 门槛判定"));
    }

    #[test]
    fn throughput_gate_compares_median_derived_value_not_minimum() {
        // §9.3 第 1 条：A bulk-write 单轮最差 1 096 ms（≈ 912 411 行/秒）低于
        // 门槛，但中位数远高于门槛。rows_per_sec 由中位耗时换算，所以不得判红。
        let mut arms = passing_arms();
        let a = arms.iter_mut().find(|x| x.arm == "A-sqlite").unwrap();
        let bulk = a
            .outcomes
            .iter_mut()
            .find(|o| o.scenario == "bulk-write")
            .unwrap();
        bulk.median_ms = 683.0;
        bulk.max_ms = 1_096.0;
        bulk.rows_per_sec = 1_463_245.0;
        let gate = evaluate_gate(&arms, 1_000_000);
        let row = gate
            .rows
            .iter()
            .find(|r| r.arm == "A-sqlite" && r.scenario == "bulk-write")
            .unwrap();
        assert_eq!(row.passed, Some(true), "拿 min 判会误报 A 退化");
    }

    #[test]
    fn c_arm_never_fails_the_gate() {
        // §9.3 第 3 条：C 跨轮 38% 波动、余量仅 0.2%，拿它做回归必假阳。
        let mut arms = passing_arms();
        let c = arms.iter_mut().find(|a| a.arm == "C-memory").unwrap();
        for outcome in &mut c.outcomes {
            outcome.rows_per_sec = 1.0;
            outcome.p95_ms = 9_999.0;
        }
        let gate = evaluate_gate(&arms, 1_000_000);
        assert_eq!(gate.failed, 0, "C 臂不参与判定: {gate:?}");
        let row = gate.rows.iter().find(|r| r.arm == "C-memory").unwrap();
        assert_eq!(row.passed, None);
        assert!(row.detail.contains("不参与判定"), "{}", row.detail);
    }

    #[test]
    fn gate_reports_missing_scenarios_instead_of_passing_silently() {
        // 只跑一臂（R-28 控制实验的常态）时不得宣布 PASS。
        let arms = vec![passing_arms().swap_remove(1)];
        let gate = evaluate_gate(&arms, 1_000_000);
        assert_eq!(gate.missing, 7, "A 臂 7 项未采集: {gate:?}");
        assert_eq!(gate.failed, 0);
        assert_eq!(gate.verdict, "PASS_WITH_LIMITATIONS");
        // 但未采集不能静默成「通过」：退出码仍为 0，由清单的 PASS_WITH_LIMITATIONS 承接。
        assert_eq!(build(sample_meta(), arms, Vec::new()).gate_exit_code(), 0);
    }

    #[test]
    fn gate_is_not_applicable_below_main_scale() {
        // selftest 跑 2 万行：拿 1M 的门槛判它会必红，必须显式不适用。
        let gate = evaluate_gate(&passing_arms(), 20_000);
        assert!(!gate.applicable);
        assert_eq!(gate.verdict, "NOT_APPLICABLE");
        assert!(gate.reason.contains("不适用"), "{}", gate.reason);
    }

    #[test]
    fn unsettled_distribution_is_flagged_not_silently_used() {
        // §9.3 第 2 条：max/min 差 > 30% 要标「分布未定」，不得据此调参。
        let mut arms = passing_arms();
        let b = arms.iter_mut().find(|a| a.arm == "B-hybrid").unwrap();
        let outcome = b
            .outcomes
            .iter_mut()
            .find(|o| o.scenario == "method-filter")
            .unwrap();
        outcome.min_ms = 100.0;
        outcome.max_ms = 200.0;
        outcome.p95_ms = 120.0;
        let gate = evaluate_gate(&arms, 1_000_000);
        assert!(gate.unsettled >= 1);
        let row = gate
            .rows
            .iter()
            .find(|r| r.arm == "B-hybrid" && r.scenario == "method-filter")
            .unwrap();
        assert!(row.detail.contains("分布未定"), "{}", row.detail);
        assert_eq!(row.passed, Some(true), "分布未定不等于不达标");
    }

    #[test]
    fn p95_basis_records_sample_shortfall() {
        // R-28 的核心：报告必须自己能说清「这个 p95 是不是真 p95」。
        let gate = evaluate_gate(&passing_arms(), 1_000_000);
        assert!(gate.p95_basis.contains("真实 p95"), "{}", gate.p95_basis);
        let mut arms = passing_arms();
        for arm in &mut arms {
            for outcome in &mut arm.outcomes {
                outcome.repeats = 3;
            }
        }
        let gate = evaluate_gate(&arms, 1_000_000);
        assert!(gate.p95_basis.contains("未达"), "{}", gate.p95_basis);
    }

    fn sample_meta() -> Meta {
        Meta {
            generated_at_unix_ms: 0,
            host: "test".to_string(),
            rustc: "test".to_string(),
            cores: 1,
            mem_bytes: 0,
            rows: 1_000_000,
            repeats: 24,
            block_rows: 65_536,
            root: "t".to_string(),
            arm_order: "forward".to_string(),
            load_avg_start: [1.0, 2.0, 3.0],
            load_avg_end: [1.5, 2.0, 3.0],
        }
    }

    #[test]
    fn human_bytes_scales() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MiB");
    }

    #[test]
    fn redact_hides_home_and_user_dirs() {
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            assert!(!redact(&format!("路径 {home}/x")).contains(&home));
        }
        assert_eq!(redact("/Users/alice/JPA/x"), "$HOME/JPA/x");
        assert_eq!(redact("/home/bob/y"), "$HOME/y");
        assert_eq!(redact("无路径"), "无路径");
    }

    #[test]
    fn truncate_keeps_characters_not_bytes() {
        assert_eq!(truncate("中文很长的一串字", 5), "中文很长…");
        assert_eq!(truncate("短", 5), "短");
    }

    #[test]
    fn build_produces_eight_metrics_per_arm() {
        let meta = Meta {
            generated_at_unix_ms: 0,
            host: "test".to_string(),
            rustc: "test".to_string(),
            cores: 1,
            mem_bytes: 0,
            rows: 10,
            repeats: 1,
            block_rows: 10,
            root: "t".to_string(),
            arm_order: "forward".to_string(),
            load_avg_start: [1.0, 2.0, 3.0],
            load_avg_end: [1.0, 2.0, 3.0],
        };
        let arm = ArmSummary {
            arm: "A-sqlite",
            dir: "t".to_string(),
            data_bytes: 1024,
            rows: 10,
            index_ms: 1.0,
            index_cpu_secs: 0.5,
            checksum: 7,
            expected_checksum: 7,
            recovery_ms: 2.0,
            integrity_ok: true,
            note: String::new(),
            high_water_mib: 100.0,
            index_rss_delta_mib: 1.0,
            outcomes: vec![ScenarioOutcome {
                scenario: "bulk-write",
                arm: "A-sqlite",
                repeats: 1,
                median_ms: 5.0,
                min_ms: 5.0,
                max_ms: 5.0,
                p95_ms: 5.0,
                samples_ms: vec![5.0],
                load_avg_1m: 2.5,
                rows_per_sec: 2000.0,
                rows: 10,
                cpu_secs: 0.1,
                rss_delta_mib: 12.0,
                ok: true,
                note: String::new(),
            }],
        };
        let report = build(meta, vec![arm], vec!["结论".to_string()]);
        assert_eq!(report.metrics.len(), 9); // 8 指标 + 小批量补充行
        assert!(report.console().contains("八指标"));
        assert!(
            report.json().contains("\"integrity_ok\":true")
                || report.json().contains("\"integrity_ok\": true")
        );
        // 10 行 < 主基准规模 → 门槛不适用，不得因样本少而判红（selftest 同口径）。
        assert!(!report.gate.applicable);
        assert_eq!(report.gate_exit_code(), 0);
    }
}
