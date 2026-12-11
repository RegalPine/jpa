//! 采集件 → 观测向量 + **先定后测**的静态阈值表（P8 入口 R-77 的落点）。
//!
//! 原型臂的边界（必须如实读）：
//!
//! - 本文件的解析器**只服务 PoC**。产品侧走 `crates/parser-jfr` / `parser-gc-log`
//!   / `parser-thread-dump` 的自研解码；JFR 侧这里吃的是 JDK 自带 `jfr` 工具的
//!   **文本导出**（见 `java/collect.sh`），因为 PoC 阶段不引 `jpa-*` crate
//!   （`JPA-09-005 §4.1`）。两臂差分本身就是 `JPA-08-005 §18` 的回归证据（C5）。
//! - 每个字段的缺席都是 `None` 而不是 `Some(0.0)`。**把「没采到」读成「观测为 0」
//!   会同时制造漏报与假阴性的「无异常」**，这是 R-75 最容易被触发的形态。

use crate::scenarios::{AnomalyKind, Artifact, FaultClass, Scenario};
use serde::{Deserialize, Serialize};

/// 一次场景采集抽出的可观察量。全部 `Option`，语义见模块头。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    /// GC 暂停总时长（ms）。
    pub gc_pause_total_ms: Option<f64>,
    /// GC 次数。
    pub gc_count: Option<u64>,
    /// 观测窗口长度（s），用于把计数化成速率。
    pub window_seconds: Option<f64>,
    /// GC 时间占比（0..1）。
    pub gc_time_ratio: Option<f64>,
    /// 回收后堆谷底占用的每分钟变化（字节，可为负）。
    pub heap_valley_bytes_per_second: Option<f64>,
    /// Safepoint 使 Java 线程停住的累计时长（ms）。
    pub safepoint_starved_ms: Option<f64>,
    /// BLOCKED 线程占比（0..1，取多快照均值）。
    pub blocked_thread_ratio: Option<f64>,
    /// 线程快照里出现过的最大线程数。
    pub thread_peak: Option<u64>,
    /// 等待在队列/条件上的 worker 线程数（池饱和代理指标）。
    pub parked_worker_count: Option<u64>,
    /// JFR ExecutionSample 总样本数。
    pub cpu_sample_count: Option<u64>,
    /// 自采样占比最高的方法（栈顶）占全部样本的比例（0..1）。
    pub top_method_self_share: Option<f64>,
    /// 栈顶方法名（用于报告与 Top-K 归因）。
    pub top_method: Option<String>,
    /// 监视器进入事件数（锁竞争证据）。
    pub monitor_enter_count: Option<u64>,
    /// 分配字节速率（B/s），来自 JFR 分配事件或 GC 日志的回收量推算。
    pub allocation_bytes_per_second: Option<f64>,
    /// 直方图里占比最高的类（保留异常的第二证据）。
    pub dominant_class_share: Option<f64>,
    /// 根 Span 的 p99 时长（ms）。
    pub p99_latency_ms: Option<f64>,
    /// 最慢子 Span 时长占父 Span 的比例（下游依赖占比，0..1）。
    pub downstream_share: Option<f64>,
    /// 完成的任务数（吞吐代理）。
    pub completed_requests: Option<u64>,
    /// 实测 JVM major（`meta.txt`），可比较性判定的承重字段。
    pub jvm_major: Option<u32>,
    /// 实测架构。
    pub os_arch: Option<String>,
}

impl Observation {
    /// 把若干件里抽到的量合并（后到不覆盖已有值，除非新值不是 `None`）。
    pub fn merge(&mut self, other: Observation) {
        macro_rules! take {
            ($field:ident) => {
                if other.$field.is_some() {
                    self.$field = other.$field;
                }
            };
        }
        take!(gc_pause_total_ms);
        take!(gc_count);
        take!(window_seconds);
        take!(gc_time_ratio);
        take!(heap_valley_bytes_per_second);
        take!(safepoint_starved_ms);
        take!(blocked_thread_ratio);
        take!(thread_peak);
        take!(parked_worker_count);
        take!(cpu_sample_count);
        take!(top_method_self_share);
        take!(top_method);
        take!(monitor_enter_count);
        take!(allocation_bytes_per_second);
        take!(dominant_class_share);
        take!(p99_latency_ms);
        take!(downstream_share);
        take!(completed_requests);
        take!(jvm_major);
        take!(os_arch);
    }

    /// 这份观测覆盖了场景要求的几件（覆盖率进报告的「证据面」列，
    /// 不得被单一置信度分数掩盖——`JPA-09-005 §4.9` 关键约束第 4 条）。
    pub fn coverage(&self, scenario: &Scenario) -> (usize, usize) {
        let want = scenario.artifacts.len();
        let mut got = 0usize;
        for artifact in scenario.artifacts {
            let present = match artifact {
                Artifact::GcLog => self.gc_count.is_some(),
                Artifact::ThreadDump => self.thread_peak.is_some(),
                Artifact::JfrText => self.cpu_sample_count.is_some(),
                Artifact::Histogram => self.dominant_class_share.is_some(),
                Artifact::Otlp => self.p99_latency_ms.is_some(),
            };
            if present {
                got += 1;
            }
        }
        (got, want)
    }
}

/// 阈值表：**每个数字都带推导出处**，且只在标定分片上动过（R-77）。
///
/// 纪律：改这里必须同时改注释里的出处，否则 `selftest::every_threshold_has_a_written_provenance`
/// 判红——因为「出处写不出来的阈值」等于「为凑指标编的阈值」。
#[derive(Debug, Clone, Copy)]
pub struct Thresholds {
    /// GC 时间占比上限。**出处**：`JPA-04-011 §8.3` 的吞吐类阈值族 + 业界通用的
    /// 「GC 开销 5% 目标」（低延迟服务口径），取 §20 场景 S02 的期望抬高方向。
    pub gc_time_ratio: f64,
    /// 每分钟 GC 次数上限。**出处**：`JPA-04-011 §8.2` 频率类阈值，取 S02 的
    /// 「高频」字面语义（每分钟一次以上即已偏离交互式服务的常态）。
    pub gc_per_minute: f64,
    /// 栈顶方法自采样占比上限。**出处**：`JPA-04-011 §14` CPU 域检测器段
    /// （单方法自采样 ≥ 30% 视为热点，与 `analysis-cpu` 的既有 hotspot 判定同值）。
    pub top_method_share: f64,
    /// BLOCKED 线程占比上限。**出处**：`JPA-04-011 §14` 线程/锁域检测器段，
    /// 与 `analysis-lock` 的竞争强度分级下界一致。
    pub blocked_ratio: f64,
    /// 下游 Span 占比上限。**出处**：`JPA-04-012 §10` 的「跨实体归因优先」规则
    /// （超过半数时长来自子 Span 时，本服务不应被判为根因）。
    pub downstream_share: f64,
    /// Safepoint 停顿累计上限（ms）。**出处**：`JPA-04-011 §14` GC 域段：
    /// 与 GC 暂停分列的 STW 时长，100 ms 量级即足以抬高尾延迟。
    pub safepoint_starved_ms: f64,
    /// 堆谷底上升速率上限（B/s）。**出处**：`JPA-04-011 §14` 内存域段：
    /// 回收后谷底持续上升即保留异常的定义性特征，取正值即告警（不做经验外推）。
    pub heap_valley_bytes_per_second: f64,
    /// p99 延迟上限（ms）。**出处**：`JPA-04-011 §8.3` 时延类阈值；
    /// **仅在取得同环境基线时才生效**（见 `comparability`）。
    pub p99_latency_ms: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            gc_time_ratio: 0.05,
            gc_per_minute: 60.0,
            top_method_share: 0.30,
            blocked_ratio: 0.20,
            downstream_share: 0.50,
            safepoint_starved_ms: 100.0,
            heap_valley_bytes_per_second: 0.0,
            p99_latency_ms: 200.0,
        }
    }
}

/// 可比较性（`JPA-09-005 §4.9` 关键约束第 1 条的硬门）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparability {
    /// 有同环境基线，可比。
    Comparable,
    /// 基线缺席或环境不一致：**不得**据此判定性能回归。
    NotComparable,
}

/// 采集件名：GC 日志（双臂同名不同格式，见 `observe_gc_log`）。
pub fn artifact_name_gc_log() -> &'static str {
    crate::artifact::GC_LOG
}

impl Thresholds {
    /// 每个阈值的**书面出处**（R-77 的可检面）：字段名 → 规范节号。
    ///
    /// 这条清单不是注释的复制品，而是被 `selftest::every_threshold_has_a_written_provenance`
    /// 逐字段核对的数据：新增一个阈值却不登记出处，该用例当场判红。
    pub fn provenance() -> [(&'static str, &'static str); 8] {
        [
            ("gc_time_ratio", "JPA-04-011 §8.3 吞吐类阈值"),
            ("gc_per_minute", "JPA-04-011 §8.2 频率类阈值"),
            ("top_method_share", "JPA-04-011 §14 CPU 域检测器"),
            ("blocked_ratio", "JPA-04-011 §14 线程/锁域检测器"),
            ("downstream_share", "JPA-04-012 §10 跨实体归因优先"),
            (
                "safepoint_starved_ms",
                "JPA-04-011 §14 GC 域（STW 与 GC 分列）",
            ),
            (
                "heap_valley_bytes_per_second",
                "JPA-04-011 §14 内存域检测器",
            ),
            (
                "p99_latency_ms",
                "JPA-04-011 §8.3 时延类阈值（仅可比时生效）",
            ),
        ]
    }
}

/// 一个命中：哪个异常类、哪个根因候选、强度、以及**它靠哪些字段成立**。
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub kind: AnomalyKind,
    pub fault: FaultClass,
    /// 观测值相对阈值的超出倍数（无阈值类为 1.0），用于排序。
    pub strength: f64,
    /// 成立所依赖的字段名（进报告的证据面，不得只留一个分数）。
    pub evidence: &'static [&'static str],
}

/// 静态阈值检测（`JPA-04-011 §8`）+ 规则式多指标关联（§13）。
///
/// 返回的候选**按强度降序**，强度相同则按 `kind.label()` 字典序——这是全序，
/// 目的是让「两次运行结果不同」不可能来自遍历顺序（R-78）。
pub fn detect(obs: &Observation, th: &Thresholds, comparability: Comparability) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();

    if let Some(ratio) = obs.gc_time_ratio {
        if ratio >= th.gc_time_ratio {
            hits.push(Hit {
                kind: AnomalyKind::GcOverhead,
                fault: FaultClass::GcPressure,
                strength: ratio / th.gc_time_ratio,
                evidence: &["gc_time_ratio", "gc_pause_total_ms"],
            });
        }
    }
    if let (Some(count), Some(window)) = (obs.gc_count, obs.window_seconds) {
        if window > 0.0 {
            let per_minute = count as f64 * 60.0 / window;
            if per_minute >= th.gc_per_minute {
                hits.push(Hit {
                    kind: AnomalyKind::AllocationRate,
                    fault: FaultClass::GcPressure,
                    strength: per_minute / th.gc_per_minute,
                    evidence: &["gc_count", "window_seconds"],
                });
            }
        }
    }
    if let Some(rate) = obs.heap_valley_bytes_per_second {
        if rate > th.heap_valley_bytes_per_second {
            hits.push(Hit {
                kind: AnomalyKind::HeapPressure,
                fault: FaultClass::MemoryRetention,
                strength: 1.0 + rate.max(0.0) / 1_048_576.0,
                evidence: &["heap_valley_bytes_per_second", "dominant_class_share"],
            });
        }
    }
    if let Some(share) = obs.top_method_self_share {
        if share >= th.top_method_share {
            hits.push(Hit {
                kind: AnomalyKind::CpuUtilization,
                fault: FaultClass::CpuHotSpot,
                strength: share / th.top_method_share,
                evidence: &["top_method_self_share", "cpu_sample_count"],
            });
            // 同一个栈顶证据同时支撑「方法热点」：这是 §13 的规则式组合，
            // 不是第二次测量——故强度与 CPU 项相同但 kind 不同。
            hits.push(Hit {
                kind: AnomalyKind::MethodHotspot,
                fault: FaultClass::MethodInvocationOverhead,
                strength: share / th.top_method_share * 0.9,
                evidence: &["top_method_self_share", "top_method"],
            });
        }
    }
    if let Some(ratio) = obs.blocked_thread_ratio {
        if ratio >= th.blocked_ratio {
            hits.push(Hit {
                kind: AnomalyKind::ThreadBlockage,
                fault: FaultClass::LockContention,
                strength: ratio / th.blocked_ratio,
                evidence: &["blocked_thread_ratio", "monitor_enter_count"],
            });
        }
    }
    if let (Some(parked), Some(peak)) = (obs.parked_worker_count, obs.thread_peak) {
        if peak > 0 && parked >= 4 && parked as f64 / peak as f64 >= 0.3 {
            hits.push(Hit {
                kind: AnomalyKind::ThreadPoolSaturation,
                fault: FaultClass::ThreadPoolSaturation,
                strength: parked as f64 / 4.0,
                evidence: &["parked_worker_count", "thread_peak"],
            });
        }
    }
    if let Some(ms) = obs.safepoint_starved_ms {
        if ms >= th.safepoint_starved_ms {
            hits.push(Hit {
                kind: AnomalyKind::SafepointStall,
                fault: FaultClass::SafepointStall,
                strength: ms / th.safepoint_starved_ms,
                evidence: &["safepoint_starved_ms"],
            });
        }
    }
    if let Some(share) = obs.downstream_share {
        if share >= th.downstream_share {
            // 下游占比高时，本服务侧**不应**产出自身根因：这是跨实体归因优先规则。
            hits.push(Hit {
                kind: AnomalyKind::LatencyDegradation,
                fault: FaultClass::DownstreamDependencyLatency,
                strength: share / th.downstream_share,
                evidence: &["downstream_share", "p99_latency_ms"],
            });
        }
    }
    // p99 只在可比时生效：不可比就报「尾延迟异常」正是 §4.9 明令禁止的那件事。
    if comparability == Comparability::Comparable {
        if let Some(p99) = obs.p99_latency_ms {
            if p99 >= th.p99_latency_ms {
                let already = hits
                    .iter()
                    .any(|h| h.kind == AnomalyKind::LatencyDegradation);
                if !already {
                    hits.push(Hit {
                        kind: AnomalyKind::LatencyDegradation,
                        fault: FaultClass::ThreadPoolSaturation,
                        strength: p99 / th.p99_latency_ms,
                        evidence: &["p99_latency_ms", "parked_worker_count"],
                    });
                }
            }
        }
    }

    hits.sort_by(|a, b| {
        b.strength
            .partial_cmp(&a.strength)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.kind.label().cmp(b.kind.label()))
            .then_with(|| a.fault.label().cmp(b.fault.label()))
    });
    hits
}

/// 从观测向量给出的根因候选序列（去重后按首次出现序，Top-K 用）。
pub fn ranked_faults(hits: &[Hit]) -> Vec<FaultClass> {
    let mut out: Vec<FaultClass> = Vec::new();
    for hit in hits {
        if !out.contains(&hit.fault) {
            out.push(hit.fault);
        }
    }
    out
}

/* ------------------------------------------------------------------ 解析面 */

/// 把 "1024K"/"128M"/"1G"/"0.0059 secs"/"5.432ms" 之类归一成字节或毫秒。
fn parse_bytes(token: &str) -> Option<f64> {
    let token = token.trim().trim_end_matches(['.', ',']);
    let (num, unit) = token.split_at(
        token
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(token.len()),
    );
    let value: f64 = num.parse().ok()?;
    let scale = match unit.trim() {
        "B" | "" => 1.0,
        "K" | "kB" => 1024.0,
        "M" | "mB" | "MB" => 1024.0 * 1024.0,
        "G" | "GB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some(value * scale)
}

/// 取 `head` 末尾连续数值字面量的起始下标。
///
/// 为什么不直接写 `head.rfind(非数值字符)? + 1`：整串都是数字时 `rfind` 返回
/// `None`，`?` 会让解析函数**提前报「读不出」**，于是 `5.432ms` 这种「数字就在
/// 开头」的行被静默丢弃（首轮实测就死在这里：GC 停顿全读不出来，
/// gc_time_ratio 永远为 None，S02 高频率 GC 臂变成 NOT_RUN 而不是 FAIL）。
fn trailing_number_start(head: &str, allow_sign: bool) -> usize {
    head.char_indices()
        .rev()
        .find(|(_, c)| !(c.is_ascii_digit() || *c == '.' || (allow_sign && *c == '-')))
        .map(|(index, c)| index + c.len_utf8())
        .unwrap_or(0)
}

fn parse_millis(text: &str) -> Option<f64> {
    let lower = text.to_lowercase();
    if let Some(pos) = lower.find("ms") {
        let head = lower[..pos].trim();
        let start = trailing_number_start(head, true);
        return head[start..].parse().ok();
    }
    // 秒级写法有两种：JDK 8 GC 行用 `secs]`，safepoint 汇总行用 `seconds`
    // （均实测）。只接一种等于把另一个臂的停顿全当作 0。
    for unit in [" secs", " seconds"] {
        if let Some(pos) = lower.find(unit) {
            let head = lower[..pos].trim();
            let start = trailing_number_start(head, true);
            if let Ok(secs) = head[start..].parse::<f64>() {
                return Some(secs * 1000.0);
            }
        }
    }
    None
}

/// JDK 8 `-XX:+PrintGCApplicationStoppedTime` 的汇总行用词。
///
/// **实测取自本机 Oracle 1.8.0_202 的真实输出**（不是从文档记的）：
/// `Total time for which application threads were stopped: 0.0209733 seconds, Stopping threads took: 0.0000215 seconds`
///
/// 首轮曾把它写成 `Total time during which Java threads were blocked:`——那是
/// 一个**不存在的字符串**，safepoint 臂会静默归零而不是报错（⇒ P8 入口文档 D-259）。
pub const SAFEPOINT_STOPPED_PREFIX: &str = "Total time for which application threads were stopped:";
/// JDK 9+ `-Xlog:safepoint` 打的是**逐条事件行**而不是汇总行（实测 Temurin 21）：
/// `Safepoint "ParallelGCFailedAllocation", Time since last: 49249250 ns, Reaching safepoint: 4041 ns, Cleanup: 2959 ns, At safepoint: 1358708 ns, Leaving safepoint: 792 ns, Total: 1366500 ns`
pub const SAFEPOINT_EVENT_PREFIX: &str = "Safepoint \"";
/// 逐条事件行的总时长字段。
pub const SAFEPOINT_TOTAL_FIELD: &str = "Total:";

/// GC 相关 safepoint operation 的**名字子串**表（HotSpot 的 operation 名：
/// `ParallelGCFailedAllocation` / `G1CollectForAllocation` / `G1PauseRemark` /
/// `GenCollectForAllocation` / `CGCUnlock` / `WeakQueueProcessing` / `UpdateRS`）。
///
/// 按名字而不是按数值区分，因为「停顿由谁造成」就是由 operation 名定义的。
/// 判错的后果仅在 GC_PRESSURE 与 SAFEPOINT_STALL 之间归属（两者均为 S09/S10
/// 可接受集成员），不会凭空造出不存在的异常。
fn is_gc_safepoint(reason: &str) -> bool {
    ["GC", "Collect", "Pause", "WeakQueue", "UpdateRS", "CGC"]
        .iter()
        .any(|marker| reason.contains(marker))
}

/// 从逐条 safepoint 事件行取 `(operation 名, 非 GC 停顿毫数)`。
/// GC 原因的停顿返回 0——那部分已经计入 `gc_pause_total_ms`，
/// 再加进 safepoint 就是把同一次停顿**统计两次**并冒充成两种根因。
fn non_gc_safepoint_ms(line: &str) -> f64 {
    let Some((_, rest)) = line.split_once(SAFEPOINT_EVENT_PREFIX) else {
        return 0.0;
    };
    let Some(reason) = rest.split('"').next() else {
        return 0.0;
    };
    if is_gc_safepoint(reason) {
        return 0.0;
    }
    let Some((_, tail)) = rest.rsplit_once(SAFEPOINT_TOTAL_FIELD) else {
        return 0.0;
    };
    // `1366500 ns` → 1.3665 ms
    parse_nanos(tail).map(|ns| ns / 1_000_000.0).unwrap_or(0.0)
}

/// `1366500 ns` → `1366500.0`（只接纳秒单位，本行不会出现 ms）。
fn parse_nanos(text: &str) -> Option<f64> {
    let lower = text.trim().to_lowercase();
    let pos = lower.find("ns")?;
    let head = lower[..pos].trim();
    head[trailing_number_start(head, false)..].parse().ok()
}

/// GC 日志双臂（`JPA-04-011 §14` GC 域；格式差正是 R-81 的实测素材）。
/// - JDK 9+ 统一日志：`[0.123s][info][gc] GC(0) Pause Young (Normal) 24M->3M(128M) 5.432ms`
/// - JDK 8 Parallel：`[GC (Allocation Failure) [PSYoungGen: 32768K->4096K(37888K)] 32768K->4104K(125952K), 0.0059000 secs]`
/// - Safepoint JDK 8：`Total time for which application threads were stopped: 0.0209733 seconds, …`
/// - Safepoint JDK 21：`Safepoint "ParallelGCFailedAllocation", … Total: 1366500 ns`
///
/// 两种 safepoint 形式都必须接：只接一种会让 safepoint 臂在其中一个 JDK 上
/// **静默归零**而不是报错（⇒ R-81）。采集侧须用 `-Xlog:gc*,safepoint:file=…`
/// 把两个 channel 归到同一个 `gc.log`，否则 JDK 21 臂读不到 safepoint 行。
pub fn observe_gc_log(text: &str) -> Observation {
    let mut obs = Observation::default();
    let mut total_ms = 0.0f64;
    let mut count = 0u64;
    let mut last_uptime = 0.0f64;
    let mut starved_ms = 0.0f64;
    // 回收后堆谷底序列（用于单调性判定）。
    let mut valleys: Vec<(f64, f64)> = Vec::new();

    for line in text.lines() {
        if let Some(pos) = line.find(SAFEPOINT_STOPPED_PREFIX) {
            starved_ms += parse_millis(&line[pos..]).unwrap_or(0.0);
        } else {
            starved_ms += non_gc_safepoint_ms(line);
        }
        // 统一日志的 uptime 前缀 `[12.345s]`。
        if let Some(ms) = unified_pause_ms(line) {
            total_ms += ms;
            count += 1;
            if let Some(uptime) = unified_uptime(line) {
                last_uptime = uptime.max(last_uptime);
                if let Some(valley) = unified_valley_bytes(line) {
                    valleys.push((uptime, valley));
                }
            }
            continue;
        }
        if line.contains("[GC ") || line.contains("[Full GC ") {
            if let Some(ms) = jdk8_pause_ms(line) {
                total_ms += ms;
                count += 1;
            }
        }
    }

    if count > 0 {
        obs.gc_count = Some(count);
        obs.gc_pause_total_ms = Some(total_ms);
        // 窗口至少取最后一个暂停的 uptime；没有 uptime 时按「每条 1s」的保守口径
        // 会失真，故宁可留 None 让上层落 NOT_COMPARABLE。
        if last_uptime > 0.0 {
            obs.window_seconds = Some(last_uptime);
            obs.gc_time_ratio = Some((total_ms / 1000.0) / last_uptime);
        }
    }
    if starved_ms > 0.0 {
        obs.safepoint_starved_ms = Some(starved_ms);
    }
    obs.heap_valley_bytes_per_second = valley_slope(&valleys);
    obs
}

fn unified_uptime(line: &str) -> Option<f64> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find('s')?;
    rest[..end].parse().ok()
}

fn unified_pause_ms(line: &str) -> Option<f64> {
    if !line.contains("Pause") && !line.contains("Garbage Collection") {
        return None;
    }
    let idx = line.rfind("ms")?;
    let head = line[..idx].trim();
    let start = trailing_number_start(head, false);
    head[start..].parse().ok()
}

fn unified_valley_bytes(line: &str) -> Option<f64> {
    let arrow = line.find("->")?;
    let tail = &line[arrow + 2..];
    let end = tail.find('(').unwrap_or(tail.len());
    parse_bytes(&tail[..end])
}

fn jdk8_pause_ms(line: &str) -> Option<f64> {
    let secs = line.rfind("secs]")?;
    let head = line[..secs].trim();
    let start = trailing_number_start(head, false);
    let value: f64 = head[start..].parse().ok()?;
    Some(value * 1000.0)
}

/// 谷底上升速率：把 (uptime, 回收后占用) 序列按中位斜率算，抗单点噪声。
fn valley_slope(points: &[(f64, f64)]) -> Option<f64> {
    if points.len() < 4 {
        return None;
    }
    let mut slopes: Vec<f64> = Vec::new();
    for pair in points.windows(2) {
        let dt = pair[1].0 - pair[0].0;
        if dt > 0.0 {
            slopes.push((pair[1].1 - pair[0].1) / dt);
        }
    }
    if slopes.is_empty() {
        return None;
    }
    slopes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(slopes[slopes.len() / 2])
}

/// Thread Dump 多快照 → 阻塞占比与池饱和代理。
///
/// 状态行形如 `"pool-1-thread-3" #17 prio=5 os_prio=31 tid=0x... nid=0x... waiting on condition`
/// 与紧随其后的 `java.lang.Thread.State: BLOCKED (on object monitor)`。
pub fn observe_thread_dumps(dumps: &[String]) -> Observation {
    let mut obs = Observation::default();
    if dumps.is_empty() {
        return obs;
    }
    let mut ratios: Vec<f64> = Vec::new();
    let mut peaks: Vec<u64> = Vec::new();
    let mut parked: Vec<u64> = Vec::new();

    for dump in dumps {
        let mut total = 0u64;
        let mut blocked = 0u64;
        let mut waiting_workers = 0u64;
        for line in dump.lines() {
            if line.starts_with('"') {
                total += 1;
                // 挂起的 worker：**逐线程判定**。HotSpot 的 `waiting on condition`
                // 写在线程抬头行上，早先按整份 dump 做 `contains` 会把「任意一处有
                // waiting」算成「每个 worker 都挂起」，凭空抬高饱和代理。
                let worker =
                    line.contains("pool-") || line.contains("worker") || line.contains("http-nio");
                if worker && line.contains("waiting on condition") {
                    waiting_workers += 1;
                }
            }
            if line
                .trim_start()
                .starts_with("java.lang.Thread.State: BLOCKED")
            {
                blocked += 1;
            }
        }
        if total > 0 {
            ratios.push(blocked as f64 / total as f64);
            peaks.push(total);
            parked.push(waiting_workers);
        }
    }
    if ratios.is_empty() {
        return obs;
    }
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    obs.blocked_thread_ratio = Some(ratios[ratios.len() / 2]);
    obs.thread_peak = peaks.iter().max().copied();
    obs.parked_worker_count = parked.iter().max().copied();
    obs
}

/// `jfr print --events jdk.ExecutionSample,jdk.JavaMonitorEnter` 文本臂。
///
/// 只数样本与栈顶：栈帧第一段即自采样方法。
pub fn observe_jfr_text(text: &str) -> Observation {
    let mut obs = Observation::default();
    let mut samples = 0u64;
    let mut monitors = 0u64;
    let mut tops: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut in_stack = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("jdk.ExecutionSample {") {
            samples += 1;
            in_stack = false;
            continue;
        }
        if trimmed.starts_with("jdk.JavaMonitorEnter") {
            monitors += 1;
            continue;
        }
        if trimmed.starts_with("stackTrace = [") {
            in_stack = true;
            continue;
        }
        if in_stack {
            if trimmed.starts_with(']') || trimmed == "..." || trimmed.starts_with("...") {
                in_stack = false;
                continue;
            }
            // 帧行形如 `com.foo.Bar.spin(Bar.java:42)`。
            if let Some(open) = trimmed.find('(') {
                let frame = trimmed[..open].to_string();
                if !frame.is_empty() {
                    *tops.entry(frame).or_insert(0) += 1;
                    in_stack = false;
                }
            }
        }
    }

    if samples > 0 {
        obs.cpu_sample_count = Some(samples);
        // 并列时取字典序最小者，保证确定性（R-78 同纪律）。
        let best = tops
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(name, count)| (name.clone(), *count));
        if let Some((name, count)) = best {
            obs.top_method_self_share = Some(count as f64 / samples as f64);
            obs.top_method = Some(name);
        }
    }
    if monitors > 0 {
        obs.monitor_enter_count = Some(monitors);
    }
    obs
}

/// `jcmd GC.class_histogram` → 主导类占比（保留异常的第二证据）。
pub fn observe_histogram(text: &str) -> Observation {
    let mut obs = Observation::default();
    let mut total_bytes = 0.0f64;
    let mut top_bytes = 0.0f64;
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // 形如 `1:  12000  1440000  [B`
        if cols.len() >= 4 && cols[0].ends_with(':') {
            if let Ok(bytes) = cols[2].parse::<f64>() {
                total_bytes += bytes;
                if bytes > top_bytes {
                    top_bytes = bytes;
                }
            }
        }
    }
    if total_bytes > 0.0 {
        obs.dominant_class_share = Some(top_bytes / total_bytes);
    }
    obs
}

/// OTLP/JSON（POC-12 同格式）→ p99 与下游占比。
pub fn observe_otlp_json(text: &str) -> Observation {
    let mut obs = Observation::default();
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return obs,
    };
    let mut durations: Vec<f64> = Vec::new();
    let mut shares: Vec<f64> = Vec::new();
    let mut completed = 0u64;

    let mut spans: Vec<serde_json::Value> = Vec::new();
    if let Some(rs) = value.get("resourceSpans").and_then(|v| v.as_array()) {
        for resource in rs {
            if let Some(ss) = resource.get("scopeSpans").and_then(|v| v.as_array()) {
                for scope in ss {
                    if let Some(list) = scope.get("spans").and_then(|v| v.as_array()) {
                        for span in list {
                            spans.push(span.clone());
                        }
                    }
                }
            }
        }
    }
    let by_id: std::collections::BTreeMap<String, f64> = spans
        .iter()
        .filter_map(|s| Some((s.get("spanId")?.as_str()?.to_string(), span_ms(s)?)))
        .collect();
    for span in spans.iter() {
        let Some(ms) = span_ms(span) else { continue };
        completed += 1;
        let parent = span
            .get("parentSpanId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if parent.is_empty() {
            durations.push(ms);
        } else if let Some(parent_ms) = by_id.get(parent) {
            if *parent_ms > 0.0 {
                shares.push(ms / parent_ms);
            }
        }
    }
    // **无条件写入**：`observe_otlp` 只在采集件在位时才被调用，因此 0 个完成请求
    // 是一个**真实观测**而不是「没采到」。把它折成 None 就丢了「Trace 里一个 span
    // 都没落」这个强信号（与「缺席不得当 0」是同一条纪律的两个方向）。
    obs.completed_requests = Some(completed);
    if !durations.is_empty() {
        durations.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((durations.len() as f64 - 1.0) * 0.99).round() as usize;
        obs.p99_latency_ms = Some(durations[idx.min(durations.len() - 1)]);
    }
    if !shares.is_empty() {
        shares.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        obs.downstream_share = Some(*shares.last().unwrap());
    }
    obs
}

fn span_ms(span: &serde_json::Value) -> Option<f64> {
    let start: u128 = span.get("startTimeUnixNano")?.as_str()?.parse().ok()?;
    let end: u128 = span.get("endTimeUnixNano")?.as_str()?.parse().ok()?;
    if end < start {
        return None;
    }
    Some((end - start) as f64 / 1_000_000.0)
}

/// `meta.txt` → JVM 自述（可比较性判定与 R-81 的可复现证据）。
pub fn observe_meta(text: &str) -> Observation {
    let mut obs = Observation::default();
    for line in text.lines() {
        let mut parts = line.splitn(2, '=');
        let (Some(key), Some(value)) = (parts.next(), parts.next()) else {
            continue;
        };
        match key.trim() {
            "jvm_major" => obs.jvm_major = value.trim().parse().ok(),
            "os_arch" => obs.os_arch = Some(value.trim().to_string()),
            "window_seconds" => obs.window_seconds = value.trim().parse().ok(),
            _ => {}
        }
    }
    obs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_constant_series_yields_zero_spread() {
        // 常数谷底序列：斜率 0 ⇒ 不得判保留异常（阈值是「> 0」，不是「>= 0」）。
        let points: Vec<(f64, f64)> = (0..8).map(|i| (i as f64, 1000.0)).collect();
        assert_eq!(valley_slope(&points), Some(0.0));
        let obs = Observation {
            heap_valley_bytes_per_second: Some(0.0),
            ..Default::default()
        };
        let hits = detect(&obs, &Thresholds::default(), Comparability::Comparable);
        assert!(
            !hits.iter().any(|h| h.kind == AnomalyKind::HeapPressure),
            "谷底不增长却判了保留异常"
        );
    }

    #[test]
    fn not_comparable_suppresses_the_latency_verdict_but_not_the_others() {
        // §4.9 关键约束第 1 条的硬门：不可比时 p99 再高也不得判回归；
        // 而 GC 类是绝对量，不受可比较性影响（否则任何离线首轮都检不出东西）。
        let obs = Observation {
            p99_latency_ms: Some(5000.0),
            gc_time_ratio: Some(0.40),
            gc_count: Some(10),
            ..Default::default()
        };
        let th = Thresholds::default();
        let blocked = detect(&obs, &th, Comparability::NotComparable);
        assert!(!blocked
            .iter()
            .any(|h| h.kind == AnomalyKind::LatencyDegradation));
        assert!(blocked.iter().any(|h| h.kind == AnomalyKind::GcOverhead));
        let open = detect(&obs, &th, Comparability::Comparable);
        assert!(open
            .iter()
            .any(|h| h.kind == AnomalyKind::LatencyDegradation));
    }

    #[test]
    fn missing_artifacts_never_become_a_zero_observation() {
        // 把「没采到」读成 0 会同时造出假阴性与假阳性，这里逐字段验缺席语义。
        let obs = Observation::default();
        let hits = detect(&obs, &Thresholds::default(), Comparability::Comparable);
        assert!(hits.is_empty(), "空观测不得产出任何异常：{hits:?}");
    }

    #[test]
    fn ranking_is_a_total_order_and_deterministic() {
        let obs = Observation {
            gc_time_ratio: Some(0.30),
            top_method_self_share: Some(0.60),
            blocked_thread_ratio: Some(0.50),
            gc_count: Some(120),
            window_seconds: Some(60.0),
            ..Default::default()
        };
        let th = Thresholds::default();
        let first = detect(&obs, &th, Comparability::Comparable);
        let second = detect(&obs, &th, Comparability::Comparable);
        assert_eq!(first, second, "同一输入两次排序必须逐元素相同");
        let pairs: Vec<&Hit> = first.iter().zip(second.iter()).map(|(a, _)| a).collect();
        assert!(!pairs.is_empty());
        for pair in pairs.windows(2) {
            assert!(
                pair[0].strength >= pair[1].strength,
                "排序非降序：{} 在 {} 之前",
                pair[0].kind.label(),
                pair[1].kind.label()
            );
        }
    }

    /// 秒→毫秒的换算必然带入二进制浮点误差（`0.0059 * 1000.0 = 5.8999999999999995`），
    /// 所以 `secs` 路径只能用容差断言；写 `assert_eq!` 会把一个正确实现判红。
    /// 报告侧统一以 `{:.3}` 输出，1e-9 的差不会改变任何一位展示。
    fn ms_close(got: Option<f64>, want: f64) -> bool {
        got.is_some_and(|v| (v - want).abs() < 1e-9)
    }

    #[test]
    fn byte_and_millisecond_tokens_parse_on_both_gc_log_dialects() {
        assert_eq!(parse_bytes("1440000"), Some(1_440_000.0));
        assert_eq!(parse_bytes("128M"), Some(128.0 * 1024.0 * 1024.0));
        assert_eq!(parse_millis("5.432ms"), Some(5.432));
        assert!(ms_close(parse_millis("0.0059000 secs"), 5.9));
        let unified = "[12.345s][info][gc] GC(4) Pause Young (Normal) (G1 Evacuation Pause) 96M->8M(128M) 5.400ms\n";
        let obs = observe_gc_log(unified);
        assert_eq!(obs.gc_count, Some(1));
        assert_eq!(obs.gc_pause_total_ms, Some(5.4));
        let jdk8 = "[GC (Allocation Failure) [PSYoungGen: 32768K->4096K(37888K)] 32768K->4104K(125952K), 0.0059000 secs]\n";
        assert!(ms_close(observe_gc_log(jdk8).gc_pause_total_ms, 5.9));
    }

    #[test]
    fn a_leading_number_without_a_separator_still_parses() {
        // 回归护栏：`rfind(非数值字符)? + 1` 在「整串就是数字」时返回 None，
        // 会把 `5.432ms` 读成解析失败，于是 GC 面全线静默缺席（NOT_RUN 而不是 FAIL）。
        assert_eq!(parse_millis("5.432ms"), Some(5.432));
        assert!(ms_close(parse_millis("5.9 secs"), 5900.0));
        // 无任何分隔符的 jdk8 行（uptime 被剪掉后的裸值）。
        assert!(ms_close(jdk8_pause_ms("0.0059000secs]"), 5.9));
        // 真正的非法输入仍须报 None，不得把空串当成 0。
        assert_eq!(parse_millis("ms"), None);
        assert_eq!(parse_millis("abc"), None);
    }

    #[test]
    fn safepoint_stall_reads_both_the_jdk8_summary_and_the_jdk21_events() {
        // 两条用词均**实测**自本机 JDK（P8 入口文档 §4 环境事实）：JDK 8 打汇总行、
        // JDK 21 打逐条事件行。只接一种意味着 S09 在另一个臂上永远不报 safepoint。
        let jdk8 = "Total time for which application threads were stopped: 0.0054320 seconds, Stopping threads took: 0.0000021 seconds\n";
        assert!(ms_close(observe_gc_log(jdk8).safepoint_starved_ms, 5.432));

        let jdk21 = "[0.062s][info][safepoint] Safepoint \"RevokeBias\", Time since last: 49249250 ns, Reaching safepoint: 4041 ns, Cleanup: 2959 ns, At safepoint: 1358708 ns, Leaving safepoint: 792 ns, Total: 1366500 ns\n";
        assert!(ms_close(observe_gc_log(jdk21).safepoint_starved_ms, 1.3665));

        // 关键反证：GC 原因的 safepoint 不得计入 safepoint 饥饿——那部分已经是
        // gc_pause_total_ms，再计一次就是把同一次停顿冒充成两种根因。
        let gc_event = "[0.062s][info][safepoint] Safepoint \"ParallelGCFailedAllocation\", Time since last: 49249250 ns, Reaching safepoint: 4041 ns, Cleanup: 2959 ns, At safepoint: 1358708 ns, Leaving safepoint: 792 ns, Total: 1366500 ns\n";
        let only_gc = observe_gc_log(gc_event);
        assert_eq!(
            only_gc.safepoint_starved_ms, None,
            "GC 停顿被重复计入 safepoint"
        );
        // 混合：一件 GC + 一件 RevokeBias → 只累计非 GC 那件。
        let mixed = observe_gc_log(&format!("{gc_event}{jdk21}"));
        assert!(ms_close(mixed.safepoint_starved_ms, 1.3665));
    }
}
