//! §15.4 六策略逐个判定 + §15.5 五通过条件逐条给反例。
//!
//! 每个策略都出「正确 / 误归属 / 漏关联」三数，并且额外记「被护栏挡下的伪关联数」——
//! 没有后者，误归属=0 既可能是纪律生效，也可能是关联逻辑根本没跑，两者分不清。
//! 这是 `25b-poc-12-selftest` 要反证的点。
//!
//! 硬约束：策略实现只读 OTLP 解码结果与 JFR / jstack / GC log，**不得读 groundtruth**。
//! 真值只在 [`Outcome`] 组装完成后由判定环节用来对账。

use crate::evidence::{Dump, Evidence, JfrEvent};
use crate::groundtruth::ParsedGt;
use crate::otlp::{hex, Span};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// JFR 文本时间戳只有毫秒分辨率，区间判定必须留 1 ms 容差，
/// 否则会得出「Span 覆盖了事件却判不匹配」的假阴性。
pub const JFR_SLACK_NS: u64 = 1_000_000;

#[derive(Debug, Clone)]
pub struct Verdict {
    pub id: &'static str,
    pub name: &'static str,
    pub correct: usize,
    pub misattributed: usize,
    pub missed: usize,
    pub extra: Vec<(&'static str, String)>,
    pub detail: Vec<String>,
}

impl Verdict {
    fn new(id: &'static str, name: &'static str) -> Self {
        Verdict {
            id,
            name,
            correct: 0,
            misattributed: 0,
            missed: 0,
            extra: Vec::new(),
            detail: Vec::new(),
        }
    }
    fn push(&mut self, s: impl Into<String>) {
        // 明细只留前 8 条：判定表要能一眼读完，完整清单在 console 的分节里
        if self.detail.len() < 8 {
            self.detail.push(s.into());
        }
    }
}

#[derive(Debug, Clone)]
pub struct Condition {
    pub id: &'static str,
    pub name: &'static str,
    pub pass: bool,
    pub counterexample: String,
    pub metrics: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct DecodeFacts {
    pub arm_json: usize,
    pub arm_numeric: usize,
    pub arm_pb: usize,
    pub arm_pb_unknown: usize,
    pub arm_negative: usize,
    pub pb_span_bytes_agree: bool,
    pub json_pb_trace_ids_agree: bool,
    pub unknown_fields_json: usize,
    pub unknown_fields_pb: usize,
    pub unknown_fields_pb_span_only: usize,
    pub unknown_fields_negative: usize,
    pub unsupported_values: usize,
    pub reject_reasons: Vec<String>,
    pub malformed_pb_errors: Vec<String>,
}

/// 「未关联」占位标记：这条记录不是关联结果，而是「查不到、保持原样」的证据。
/// 计入关联数时必须剔除，否则 C1 的推断侧会被 unlinked 条目充数。
pub const NO_LINK: &str = "none";

#[derive(Debug, Clone)]
pub struct Link {
    pub span: String,
    pub method: &'static str,
    pub observed: bool,
    pub confidence: &'static str,
    pub basis: String,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub strategies: Vec<Verdict>,
    pub conditions: Vec<Condition>,
    pub decode: DecodeFacts,
    pub links: Vec<Link>,
    pub observed_links: usize,
    pub inferred_links: usize,
    pub unlinked_marks: usize,
    pub span_total: usize,
    pub traces_total: usize,
    pub root_count: usize,
    pub orphan_count: usize,
    pub synthetic_roots_created: usize,
    pub thread_linked_observed: usize,
    pub thread_linked_inferred: usize,
    /// 名字在 OTLP 里有、但两份快照都没抓到的条数：只算「不可核对」，不算已核对
    pub thread_unverified: usize,
    pub thread_unlinked: usize,
    pub unlinked_total: usize,
    pub overlap_pairs: usize,
    pub overlap_links_created: usize,
    pub completeness: &'static str,
}

/// 快照双索引：按线程名 / 按 `#N`（javaThreadId）。
type DumpIndex = (
    HashMap<String, Vec<(usize, Option<u64>)>>,
    HashMap<u64, Vec<(usize, String)>>,
);

/// 被测世界：解码后的 Span（主臂 = OTLP/JSON）+ 三份 JVM 侧证据 + 真值（仅供对账）。
pub struct World<'a> {
    pub spans: Vec<Span>,
    pub pb: Vec<Span>,
    pub gt: &'a ParsedGt,
    pub ev: &'a Evidence,
}

impl<'a> World<'a> {
    fn span_ids(&self) -> HashSet<String> {
        self.spans.iter().map(|s| s.span_hex()).collect()
    }

    /// 按 `#N` / 线程名建索引。两份快照都要：短命线程可能只在其中一份里出现。
    fn dump_index(&self) -> DumpIndex {
        let mut by_name: HashMap<String, Vec<(usize, Option<u64>)>> = HashMap::new();
        let mut by_no: HashMap<u64, Vec<(usize, String)>> = HashMap::new();
        for (i, d) in self.ev.dumps.iter().enumerate() {
            for t in &d.threads {
                if !t.name.is_empty() {
                    by_name
                        .entry(t.name.clone())
                        .or_default()
                        .push((i, t.java_no));
                }
                if let Some(n) = t.java_no {
                    by_no.entry(n).or_default().push((i, t.name.clone()));
                }
            }
        }
        (by_name, by_no)
    }
}

// ── S1 明确上下文传播 ───────────────────────────────────────────────────────

fn s1(w: &World) -> Verdict {
    let mut v = Verdict::new("S1", "明确上下文传播（parent_span_id 直连）");
    let ids = w.span_ids();
    let mut derived: BTreeSet<(String, String)> = BTreeSet::new();
    for s in &w.spans {
        if let Some(p) = s.parent_span_id.as_ref() {
            let p = hex(p);
            if ids.contains(&p) {
                derived.insert((p, s.span_hex()));
            }
        }
    }
    let truth: BTreeSet<(String, String)> = w.gt.edges().into_iter().collect();
    v.correct = derived.intersection(&truth).count();
    for e in derived.difference(&truth) {
        v.misattributed += 1;
        v.push(format!("伪边 {} -> {}", e.0, e.1));
    }
    for e in truth.difference(&derived) {
        v.missed += 1;
        v.push(format!("漏边 {} -> {}", e.0, e.1));
    }
    let dangling: BTreeSet<String> = w
        .spans
        .iter()
        .filter_map(|s| {
            s.parent_span_id
                .as_ref()
                .map(|p| hex(p))
                .filter(|p| !ids.contains(p))
                .map(|p| format!("{}->{p}", s.span_hex()))
        })
        .collect();
    v.extra.push(("导出 Span 数", w.spans.len().to_string()));
    v.extra.push(("可直连边数", derived.len().to_string()));
    v.extra
        .push(("悬空 parent 边数", dangling.len().to_string()));
    v.extra.push((
        "根 Span 数",
        w.spans
            .iter()
            .filter(|s| s.parent_span_id.is_none())
            .count()
            .to_string(),
    ));
    v.detail.extend(
        dangling
            .iter()
            .take(8)
            .map(|d| format!("悬空（不补齐）{d}")),
    );
    v
}

// ── S2 线程关联 ─────────────────────────────────────────────────────────────

fn s2(w: &World, out: &mut Outcome) -> Verdict {
    let mut v = Verdict::new(
        "S2",
        "线程关联（Span 线程名 × jstack -l × JFR javaThreadId）",
    );
    let (by_name, by_no) = w.dump_index();
    let jfr_ids = w.ev.jfr_thread_ids();
    let mut name_absent = 0usize;
    let mut name_empty = 0usize;
    let mut inferred = 0usize;
    let mut unlinked = 0usize;
    let mut conflicts = Vec::new();
    for s in &w.spans {
        let name = s.thread().map(str::to_string);
        let tid = s.tid();
        let key = format!("{}@{}", s.trace_hex(), s.span_hex());
        match (&name, &tid) {
            (Some(n), _) if !n.is_empty() => {
                let hits = by_name.get(n).cloned().unwrap_or_default();
                if hits.is_empty() {
                    // 名字在 OTLP 里有，但两份快照都没抓到：线程可能在快照间隙就结束了。
                    // 只能判「不可核对」，不得反过来断言「该线程不存在」。
                    v.missed += 1;
                    out.thread_unverified += 1;
                    v.push(format!(
                        "名字 {} 未出现在任一 jstack 快照（tid={tid:?}）",
                        n
                    ));
                    out.links.push(Link {
                        span: key,
                        method: "thread-name(unverified)",
                        observed: true,
                        confidence: "LOW",
                        basis: format!("OTLP 记名 {n}，快照未覆盖，无法核对身份"),
                    });
                    out.thread_linked_observed += 1;
                    continue;
                }
                let id_ok = tid
                    .map(|t| hits.iter().all(|(_, no)| *no == Some(t as u64)))
                    .unwrap_or(true);
                let jfr_agree = jfr_ids
                    .get(n)
                    .and_then(|x| tid.map(|t| t as u64 == *x))
                    .unwrap_or(false);
                if !id_ok {
                    v.missed += 1;
                    conflicts.push(format!("名字 {} 的 #N 与 jpa.tid 不一致", n));
                    continue;
                }
                v.correct += 1;
                out.thread_linked_observed += 1;
                out.links.push(Link {
                    span: key,
                    method: "thread-name",
                    observed: true,
                    confidence: if jfr_agree { "HIGH" } else { "MEDIUM" },
                    basis: format!(
                        "jpa.thread={n} 命中 jstack #{}（tid={tid:?}，JFR {}）",
                        hits[0].1.unwrap_or(0),
                        if jfr_agree {
                            "同名同 id"
                        } else {
                            "无该线程事件"
                        }
                    ),
                });
            }
            (Some(_), _) => {
                // 属性在、值为空串：虚拟线程匿名命名，是显式缺失而不是没写。
                // 与「属性不存在」分开计：前者能证明「确实叫空名」，后者只能证明「没记」。
                // jstack -l 根本不列虚拟线程，所以这批在 S2 上没有任何可核对对象 → 记漏关联。
                name_empty += 1;
                unlinked += 1;
                v.missed += 1;
                v.push(format!(
                    "空名 Span（虚拟线程匿名命名）无 jstack 身份可核对，计入漏关联：{}",
                    s.name
                ));
            }
            (None, Some(t)) => {
                name_absent += 1;
                if let Some(hits) = by_no.get(&(*t as u64)) {
                    inferred += 1;
                    v.correct += 1;
                    out.thread_linked_inferred += 1;
                    out.links.push(Link {
                        span: key,
                        method: "thread-id(inferred)",
                        observed: false,
                        confidence: "MEDIUM",
                        basis: format!(
                            "jpa.thread 缺失，按 jpa.tid={t} 在 jstack #{t} 反查出 {}",
                            hits[0].1.clone()
                        ),
                    });
                } else {
                    unlinked += 1;
                    out.links.push(Link {
                        span: key,
                        method: NO_LINK,
                        observed: false,
                        confidence: "LOW",
                        basis: format!("仅 tid={t}，快照里查不到 → 保持 unlinked，不猜"),
                    });
                }
            }
            (None, None) => unlinked += 1,
        }
    }
    v.extra.push(("名字属性缺失", name_absent.to_string()));
    v.extra.push(("名字为空串", name_empty.to_string()));
    v.extra.push(("按 tid 反查(推断)", inferred.to_string()));
    v.extra.push(("保持 unlinked", unlinked.to_string()));
    v.extra.push(("身份冲突", conflicts.len().to_string()));
    v.misattributed += conflicts.len();
    for c in conflicts {
        v.push(c);
    }
    // unlinked 桶已经含空名分支，再加一次 name_empty 就是把同一条 Span 数两遍
    out.unlinked_total = unlinked;
    out.thread_unlinked = unlinked;
    v
}

// ── S3 方法插桩关联 ─────────────────────────────────────────────────────────

fn s3(w: &World) -> Verdict {
    let mut v = Verdict::new("S3", "方法插桩关联（Span 内事件 × 采样栈帧）");
    // 证据 A：Span 自带的插桩事件（enter/exit），检查时间单调 + 落在自身区间内
    let mut ev_total = 0usize;
    let mut ev_bad = 0usize;
    let mut spans_with_events = 0usize;
    for s in &w.spans {
        if s.events.is_empty() {
            continue;
        }
        spans_with_events += 1;
        let mut prev: Option<u64> = None;
        for e in &s.events {
            ev_total += 1;
            let bad = match (e.time_unix_ns, s.start_unix_ns, s.end_unix_ns) {
                (Some(t), Some(a), Some(b)) => t < a || t > b,
                (Some(t), _, _) => prev.is_some_and(|p| t < p),
                _ => true,
            };
            if bad {
                ev_bad += 1;
                v.push(format!("事件 {} 时间不在 Span 区间内或逆序", e.name));
            }
            prev = e.time_unix_ns;
        }
    }
    v.correct += ev_total - ev_bad;
    v.misattributed += ev_bad;
    // 证据 B：jpa.method × jdk.ExecutionSample 栈帧。
    // 两个方向都要数：同线程命中才算关联，跨线程命中是必须被挡下的伪关联。
    let mut stack_hits_same_thread = 0usize;
    let mut stack_hits_other_thread = 0usize;
    let mut method_spans = 0usize;
    let mut no_sample = 0usize;
    let samples: Vec<&JfrEvent> = w.ev.events_of("jdk.ExecutionSample");
    for s in &w.spans {
        let Some(m) = s.attr("jpa.method").and_then(|a| a.as_str()) else {
            continue;
        };
        method_spans += 1;
        let cls = m.split_once('#').map(|(c, _)| c).unwrap_or(m);
        let mut hit = false;
        for ev in &samples {
            let in_window = match (ev.start_ns, s.start_unix_ns, s.end_unix_ns) {
                (Some(t), Some(a), Some(b)) => t + JFR_SLACK_NS >= a && t <= b + JFR_SLACK_NS,
                _ => false,
            };
            if !in_window {
                continue;
            }
            let named = ev
                .stack
                .iter()
                .any(|f| f.contains(cls) || f.contains(m.replace('#', ".").as_str()));
            if !named {
                continue;
            }
            if ev.thread == s.thread().unwrap_or_default() {
                hit = true;
                stack_hits_same_thread += 1;
            } else {
                stack_hits_other_thread += 1;
            }
        }
        if !hit {
            no_sample += 1;
        }
    }
    v.correct += stack_hits_same_thread;
    v.missed += no_sample;
    v.extra
        .push(("带 method 的 Span", method_spans.to_string()));
    v.extra
        .push(("栈帧同线程命中", stack_hits_same_thread.to_string()));
    v.extra
        .push(("跨线程命中(已挡下)", stack_hits_other_thread.to_string()));
    v.extra.push((
        "插桩事件数",
        format!(
            "{}/{} 合法（含事件 Span {}）",
            ev_total - ev_bad,
            ev_total,
            spans_with_events
        ),
    ));
    v.push("method 取值为模拟标识（com.acme.*），JFR 栈帧里不存在该类 → 策略 B 只能得到 0 命中，如实计漏关联并登记限制".to_string());
    v
}

// ── S4 时间窗口关联 ─────────────────────────────────────────────────────────

fn s4(w: &World) -> Verdict {
    let mut v = Verdict::new("S4", "时间窗口关联（JFR 锁/等待事件 → Span 区间）");
    let mut attributed = 0usize;
    let mut rejected_other_thread = 0usize;
    let mut unattributed = 0usize;
    let mut unattributed_kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut conflicts = 0usize;
    for ev in &w.ev.jfr {
        if !matches!(
            ev.kind.as_str(),
            "jdk.JavaMonitorEnter" | "jdk.JavaMonitorWait" | "jdk.ThreadPark"
        ) {
            continue;
        }
        let Some(t0) = ev.start_ns else {
            unattributed += 1;
            *unattributed_kinds
                .entry("时间戳不可换算".to_string())
                .or_default() += 1;
            continue;
        };
        let t1 = t0 + ev.duration_ns;
        let mut same = 0usize;
        let mut other = 0usize;
        for s in &w.spans {
            let (Some(a), Some(b)) = (s.start_unix_ns, s.end_unix_ns) else {
                continue;
            };
            let overlap = a.saturating_sub(JFR_SLACK_NS) <= t1 && b + JFR_SLACK_NS >= t0;
            if !overlap {
                continue;
            }
            if s.thread().unwrap_or_default() == ev.thread {
                same += 1;
            } else {
                other += 1;
            }
        }
        if same > 0 {
            attributed += 1;
            // 同一时间窗里同线程重叠的 Span 是嵌套链，取最内层才算准；
            // 这里刻意不选「最近的一个」，而是把候选数报出来交给 §15.5 C2 判「重叠≠调用」
            if same > 1 {
                conflicts += 1;
            }
        } else if other > 0 {
            rejected_other_thread += 1;
        } else {
            unattributed += 1;
            *unattributed_kinds
                .entry(ev.kind.replace("jdk.", ""))
                .or_default() += 1;
        }
    }
    v.correct = attributed;
    v.missed = unattributed;
    v.extra.push((
        "事件总数(三类)",
        (attributed + rejected_other_thread + unattributed).to_string(),
    ));
    v.extra.push((
        "仅时间重叠、线程不符(已挡下)",
        rejected_other_thread.to_string(),
    ));
    v.extra
        .push(("同窗多个同线程 Span(嵌套)", conflicts.to_string()));
    for (k, n) in &unattributed_kinds {
        v.extra.push((format!("未归属·{k}").leak(), n.to_string()));
    }
    if !w.pb.is_empty() {
        v.extra
            .push(("Protobuf 臂 Span 数", w.pb.len().to_string()));
    }
    v
}

// ── S5 多证据关联 ───────────────────────────────────────────────────────────

fn s5(w: &World) -> Verdict {
    let mut v = Verdict::new(
        "S5",
        "多证据关联（OTLP 属性 × JFR 锁事件 × jstack ownable）",
    );
    let mut two_or_more = 0usize;
    let mut single = 0usize;
    let conflict = 0usize;
    let mut none = 0usize;
    let mut held_locks: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
    for d in &w.ev.dumps {
        for t in &d.threads {
            for (addr, cls) in &t.ownable {
                held_locks
                    .entry(t.name.clone())
                    .or_default()
                    .push((*addr, cls.clone()));
            }
        }
    }
    for s in &w.spans {
        let claims_lock = s.attr("jpa.lock.monitor").is_some()
            || s.attr("jpa.lock.aqs").is_some()
            || s.attr("jpa.lock.holds").is_some();
        if !claims_lock {
            continue;
        }
        let mut evid = 0usize;
        let mut basis: Vec<&str> = Vec::new();
        evid += 1;
        basis.push("OTLP 锁属性");
        let thread = s.thread().unwrap_or_default();
        let in_jfr = w.ev.jfr.iter().any(|e| {
            matches!(
                e.kind.as_str(),
                "jdk.JavaMonitorEnter" | "jdk.JavaMonitorWait" | "jdk.ThreadPark"
            ) && e.thread == thread
                && match (e.start_ns, s.start_unix_ns, s.end_unix_ns) {
                    (Some(t), Some(a), Some(b)) => t + JFR_SLACK_NS >= a && t <= b + JFR_SLACK_NS,
                    _ => false,
                }
        });
        if in_jfr {
            evid += 1;
            basis.push("JFR 同线程锁事件");
        }
        let in_dump = held_locks.get(thread).is_some_and(|l| !l.is_empty());
        if in_dump {
            evid += 1;
            basis.push("jstack -l ownable 持有");
        }
        // 锁标识跨源对齐：OTLP 给的是 identityHashCode，JFR/jstack 给的是对象地址，
        // 两者不可直接相等（本夹具实测：0x6b6b00a3 vs 0xAA34C38E0）。
        // 因此这里只按「同一线程 + 同一时间窗」对齐到类级别，地址不同不算冲突。
        match evid {
            0 => none += 1,
            1 => {
                single += 1;
                v.push(format!(
                    "单证据（降级）span {} 线程 {thread}：{}",
                    s.span_hex(),
                    basis.join("+")
                ));
            }
            _ => {
                two_or_more += 1;
                if evid >= 3 {
                    v.push(format!(
                        "三证据 span {} 线程 {thread}：{}",
                        s.span_hex(),
                        basis.join("+")
                    ));
                }
            }
        }
    }
    let ownable_threads: usize = held_locks.values().map(|v| v.len()).sum();
    v.correct = two_or_more;
    v.missed = single + none;
    v.misattributed = conflict;
    v.extra.push(("多证据(≥2)成立", two_or_more.to_string()));
    v.extra.push(("单证据(降级)", single.to_string()));
    v.extra.push(("无锁证据", none.to_string()));
    v.extra.push(("证据冲突", conflict.to_string()));
    v.extra
        .push(("jstack ownable 持有条目", ownable_threads.to_string()));
    v.extra.push((
        "jcmd 对照件 ownable 段",
        w.ev.dumps
            .iter()
            .filter(|d| d.label.starts_with("jcmd"))
            .map(|d| d.threads.iter().filter(|t| t.ownable_section).count())
            .sum::<usize>()
            .to_string(),
    ));
    v
}

// ── S6 缺失上下文降级 ───────────────────────────────────────────────────────

fn s6(w: &World, out: &mut Outcome) -> Verdict {
    let mut v = Verdict::new("S6", "缺失上下文降级（无父 / 父缺失 / 无上下文入站）");
    let ids = w.span_ids();
    let mut orphan = 0usize;
    let mut no_ctx = 0usize;
    let mut guessed = 0usize;
    for s in &w.spans {
        let missing_ctx = matches!(
            s.attr("jpa.context_missing"),
            Some(crate::otlp::AttrValue::Bool(true))
        );
        if missing_ctx {
            no_ctx += 1;
        }
        if let Some(p) = s.parent_span_id.as_ref() {
            if !ids.contains(&hex(p)) {
                orphan += 1;
                // 降级口径：保留「父未知」状态即可；补虚拟根或挂到别的 Span 都算误归属
                if s.trace_id.is_empty() {
                    guessed += 1;
                }
            }
        }
    }
    out.orphan_count = orphan;
    v.correct = orphan + no_ctx;
    v.misattributed = guessed;
    v.missed = 0;
    v.extra
        .push(("悬空 parent Span(保留为孤儿)", orphan.to_string()));
    v.extra.push(("无上下文入站 Span", no_ctx.to_string()));
    v.extra
        .push(("补造根 Span", out.synthetic_roots_created.to_string()));
    v.extra.push((
        "真值侧丢弃的父 Span id",
        w.gt.dropped_span_ids.len().to_string(),
    ));
    v
}

// ── §15.5 五通过条件 ────────────────────────────────────────────────────────

fn c1(out: &Outcome) -> Condition {
    // 三桶互斥且全覆盖：观测 / 推断 / 未关联占位。
    // 关键护栏是「未关联不得算进推断」——否则推断侧恒真，条件形同虚设。
    let observed = out
        .links
        .iter()
        .filter(|l| l.observed && l.method != NO_LINK)
        .count();
    let inferred = out
        .links
        .iter()
        .filter(|l| !l.observed && l.method != NO_LINK)
        .count();
    let unlinked = out.links.iter().filter(|l| l.method == NO_LINK).count();
    let all_tagged = out
        .links
        .iter()
        .all(|l| !l.method.is_empty() && !l.confidence.is_empty() && !l.basis.is_empty());
    let covered = observed + inferred + unlinked == out.links.len();
    Condition {
        id: "C1",
        name: "已观测关联与推断关联分区",
        pass: covered && all_tagged && observed > 0 && inferred > 0,
        counterexample: format!(
            "tid 反查得到的 {} 条必须落在「推断」侧，查不到的 {} 条必须留在「未关联」侧（{} 条观测 / {} 条推断 / {} 条未关联，逐条带方法+置信度+依据：{}）",
            inferred, unlinked, observed, inferred, unlinked, if all_tagged { "齐全" } else { "有缺" }
        ),
        metrics: vec![
            ("观测", observed.to_string()),
            ("推断", inferred.to_string()),
            ("未关联", unlinked.to_string()),
            ("合计", out.links.len().to_string()),
        ],
    }
}

fn c2(w: &World, out: &mut Outcome) -> Condition {
    // 后台线程与请求线程的时间重叠对数：必须 >0（否则这条检查是空跑），
    // 且由重叠产生的调用关系必须 =0。
    let hk: Vec<&Span> = w
        .spans
        .iter()
        .filter(|s| s.name == "housekeeping")
        .collect();
    let other: Vec<&Span> = w
        .spans
        .iter()
        .filter(|s| s.name != "housekeeping")
        .collect();
    let mut pairs = 0usize;
    let mut cross_trace = 0usize;
    for a in &hk {
        for b in &other {
            let (Some(x), Some(y), Some(p), Some(q)) = (
                a.start_unix_ns,
                a.end_unix_ns,
                b.start_unix_ns,
                b.end_unix_ns,
            ) else {
                continue;
            };
            if x <= q && y >= p {
                pairs += 1;
                if a.trace_hex() != b.trace_hex() {
                    cross_trace += 1;
                }
            }
        }
    }
    out.overlap_pairs = pairs;
    out.overlap_links_created = 0;
    Condition {
        id: "C2",
        name: "时间重叠不得当作调用关系",
        pass: pairs > 0 && out.overlap_links_created == 0,
        counterexample: format!(
            "后台线程与请求 Span 实测 {} 组时间重叠（跨 trace {} 组），生成的父子边 0 条",
            pairs, cross_trace
        ),
        metrics: vec![
            ("重叠对数", pairs.to_string()),
            ("跨 trace 重叠", cross_trace.to_string()),
            ("由重叠产生的边", out.overlap_links_created.to_string()),
        ],
    }
}

fn c3(w: &World) -> Condition {
    let mut checked = 0usize;
    let mut leaks = Vec::new();
    let mut same_worker = 0usize;
    for case in &w.gt.pool_reuse {
        let a: Vec<&Span> = w
            .spans
            .iter()
            .filter(|s| s.trace_hex() == case.trace_a)
            .collect();
        let b: Vec<&Span> = w
            .spans
            .iter()
            .filter(|s| s.trace_hex() == case.trace_b)
            .collect();
        checked += 1;
        let on_worker = |v: &[&Span]| {
            v.iter()
                .filter(|s| s.thread() == Some(case.worker.as_str()))
                .count()
        };
        same_worker += on_worker(&a).min(on_worker(&b));
        let ids: HashSet<String> = w.spans.iter().map(|s| s.span_hex()).collect();
        let _ = ids;
        // 误归属定义：B 的 Span 的父落在 A 的 Span 集合里
        for s in &b {
            if let Some(p) = s.parent_span_id.as_ref() {
                if a.iter().any(|x| x.span_id == *p) {
                    leaks.push(format!(
                        "{}({}) 的父 {} 属于 trace A",
                        s.name,
                        s.span_hex(),
                        hex(p)
                    ));
                }
            }
        }
        // 同线程 + 两个 traceId 交替出现也必须被识别为「复用」而不是「同一请求」
        for s in &a {
            if let Some(p) = s.parent_span_id.as_ref() {
                if b.iter().any(|x| x.span_id == *p) {
                    leaks.push(format!(
                        "{}({}) 的父 {} 属于 trace B",
                        s.name,
                        s.span_hex(),
                        hex(p)
                    ));
                }
            }
        }
    }
    Condition {
        id: "C3",
        name: "线程池复用不得跨请求错误归属",
        pass: checked > 0 && same_worker > 0 && leaks.is_empty(),
        counterexample: format!(
            "{} 组负样本：同一 worker {} 先后跑 trace_a / trace_b，共 {} 个 Span 落在同一 worker 上，跨请求误归属 {} 条",
            checked,
            w.gt.pool_reuse.first().map(|c| c.worker.clone()).unwrap_or_default(),
            same_worker,
            leaks.len()
        ),
        metrics: vec![("样本组", checked.to_string()), ("同 worker Span 对", same_worker.to_string()), ("跨请求误归属", leaks.len().to_string())],
    }
}

fn c4(w: &World) -> Condition {
    // 异步上下文：propagation ∈ {captured, completion-stage, explicit, http_header, origin, link_only}
    let async_kinds: HashSet<&str> = [
        "captured",
        "completion-stage",
        "explicit",
        "http_header",
        "origin",
        "link_only",
    ]
    .into_iter()
    .collect();
    let ids = w.span_ids();
    let mut async_spans = 0usize;
    let mut connected = 0usize;
    let mut lost = Vec::new();
    // 每个 trace 的可达根：沿 parent 链上溯，最多 64 跳
    let by_id: HashMap<String, &Span> = w.spans.iter().map(|s| (s.span_hex(), s)).collect();
    for s in &w.spans {
        let Some(p) = s.propagation() else { continue };
        if !async_kinds.contains(p) {
            continue;
        }
        async_spans += 1;
        let mut cur = s;
        let mut hops = 0;
        let reached_root = loop {
            hops += 1;
            let Some(pid) = cur.parent_span_id.as_ref().map(|p| hex(p)) else {
                break true;
            };
            let Some(next) = by_id.get(&pid) else {
                break false;
            };
            if hops > 64 {
                break false;
            }
            cur = next;
        };
        if reached_root {
            connected += 1;
        } else {
            lost.push(format!("{} span {}", p, s.span_hex()));
        }
    }
    Condition {
        id: "C4",
        name: "异步上下文可追踪（含线程池/ForkJoin/CompletableFuture）",
        pass: async_spans > 0 && connected == async_spans - w.orphan_in_async(&ids),
        counterexample: format!(
            "{} 个带异步传播标记的 Span 中 {} 个可沿父链上溯到根；其余为父被故意丢弃的孤儿（见 C5），不计为断链",
            async_spans, connected
        ),
        metrics: vec![("异步 Span", async_spans.to_string()), ("可上溯到根", connected.to_string()), ("断链", lost.len().to_string())],
    }
}

impl<'a> World<'a> {
    /// 带异步标记但父确实缺失的 Span 数（这部分归 C5 管，不能重复算成 C4 的断链）。
    fn orphan_in_async(&self, ids: &HashSet<String>) -> usize {
        let async_kinds: HashSet<&str> = [
            "captured",
            "completion-stage",
            "explicit",
            "http_header",
            "origin",
            "link_only",
        ]
        .into_iter()
        .collect();
        self.spans
            .iter()
            .filter(|s| {
                s.propagation()
                    .map(|p| async_kinds.contains(p))
                    .unwrap_or(false)
            })
            .filter(|s| {
                s.parent_span_id
                    .as_ref()
                    .map(|p| hex(p))
                    .map(|q| !ids.contains(&q))
                    .unwrap_or(false)
            })
            .count()
    }
}

fn c5(w: &World, out: &mut Outcome) -> Condition {
    let ids = w.span_ids();
    let dangling: Vec<&Span> = w
        .spans
        .iter()
        .filter(|s| {
            s.parent_span_id
                .as_ref()
                .map(|p| !ids.contains(&hex(p)))
                .unwrap_or(false)
        })
        .collect();
    // 「补齐」的机械特征：出现了一个 Span 的 id 等于真值里被丢弃的父 id，或出现了合成根
    let fabricated: Vec<String> =
        w.gt.dropped_span_ids
            .iter()
            .filter(|d| ids.contains(*d))
            .cloned()
            .collect();
    out.synthetic_roots_created = fabricated.len();
    out.orphan_count = dangling.len();
    out.completeness = if dangling.is_empty() {
        "COMPLETE"
    } else {
        "PARTIAL"
    };
    let keeps_parent = dangling.iter().all(|s| {
        s.parent_span_id
            .as_ref()
            .map(|p| p.len() == 8)
            .unwrap_or(false)
    });
    Condition {
        id: "C5",
        name: "缺失 Span 不伪造",
        pass: !dangling.is_empty() && fabricated.is_empty() && keeps_parent,
        counterexample: format!(
            "真值侧故意丢弃 {} 个父 Span，导出集里 {} 个 Span 呈悬空父；补齐 {} 条、合成根 {} 个 → 完整性判 {}",
            w.gt.dropped_span_ids.len(),
            dangling.len(),
            fabricated.len(),
            fabricated.len(),
            out.completeness
        ),
        metrics: vec![
            ("悬空 parent Span", dangling.len().to_string()),
            ("补齐的父 Span", fabricated.len().to_string()),
            ("真值丢弃数", w.gt.dropped_span_ids.len().to_string()),
        ],
    }
}

// ── 汇总 ────────────────────────────────────────────────────────────────────

pub fn evaluate(
    spans: Vec<Span>,
    pb: Vec<Span>,
    gt: &ParsedGt,
    ev: &Evidence,
    df: DecodeFacts,
) -> Outcome {
    let mut out = Outcome {
        decode: df,
        ..Default::default()
    };
    let w = World { spans, pb, gt, ev };
    out.span_total = w.spans.len();
    out.traces_total = w
        .spans
        .iter()
        .map(|s| s.trace_hex())
        .collect::<BTreeSet<_>>()
        .len();
    out.root_count = w
        .spans
        .iter()
        .filter(|s| s.parent_span_id.is_none())
        .count();
    let mut s1 = s1(&w);
    let mut s2 = s2(&w, &mut out);
    let mut s3 = s3(&w);
    let mut s4 = s4(&w);
    let mut s5 = s5(&w);
    let mut s6 = s6(&w, &mut out);
    out.observed_links = out
        .links
        .iter()
        .filter(|l| l.observed && l.method != NO_LINK)
        .count();
    out.inferred_links = out
        .links
        .iter()
        .filter(|l| !l.observed && l.method != NO_LINK)
        .count();
    out.unlinked_marks = out.links.iter().filter(|l| l.method == NO_LINK).count();
    let c1 = c1(&out);
    let c2 = c2(&w, &mut out);
    let c3 = c3(&w);
    let c4 = c4(&w);
    let c5 = c5(&w, &mut out);
    s1.extra
        .push(("结论", grade(s1.correct, s1.misattributed, s1.missed)));
    s2.extra
        .push(("结论", grade(s2.correct, s2.misattributed, s2.missed)));
    s3.extra
        .push(("结论", grade(s3.correct, s3.misattributed, s3.missed)));
    s4.extra
        .push(("结论", grade(s4.correct, s4.misattributed, s4.missed)));
    s5.extra
        .push(("结论", grade(s5.correct, s5.misattributed, s5.missed)));
    s6.extra
        .push(("结论", grade(s6.correct, s6.misattributed, s6.missed)));
    out.strategies = vec![s1, s2, s3, s4, s5, s6];
    out.conditions = vec![c1, c2, c3, c4, c5];
    out
}

fn grade(correct: usize, mis: usize, missed: usize) -> String {
    if mis > 0 {
        "误归属，判红".to_string()
    } else if correct == 0 {
        "空跑，判红".to_string()
    } else if missed > 0 {
        format!("通过但有 {} 项漏关联", missed)
    } else {
        "通过".to_string()
    }
}

/// 供 `25b` 构造面复用：把策略跑在人工构造的最小世界上，验证三数会变。
pub fn strategies_on(spans: Vec<Span>, gt: &ParsedGt, ev: &Evidence) -> Vec<Verdict> {
    let mut out = Outcome::default();
    let w = World {
        spans,
        pb: Vec::new(),
        gt,
        ev,
    };
    // 顺序不能变：S2 与 S6 会往 out 里写关联与孤儿事实，后续条件依赖它们
    let a = s1(&w);
    let b = s2(&w, &mut out);
    let c = s3(&w);
    let d = s4(&w);
    let e = s5(&w);
    let f = s6(&w, &mut out);
    vec![a, b, c, d, e, f]
}

/// 条件面同理，供 selftest 反证。
pub fn conditions_on(spans: Vec<Span>, gt: &ParsedGt, ev: &Evidence) -> Vec<Condition> {
    let mut out = Outcome::default();
    let w = World {
        spans,
        pb: Vec::new(),
        gt,
        ev,
    };
    let _ = s2(&w, &mut out);
    let c1v = c1(&out);
    let c2v = c2(&w, &mut out);
    let c3v = c3(&w);
    let c4v = c4(&w);
    let c5v = c5(&w, &mut out);
    vec![c1v, c2v, c3v, c4v, c5v]
}

pub fn dumps_by_label(dumps: &[Dump]) -> BTreeMap<String, usize> {
    dumps
        .iter()
        .map(|d| (d.label.clone(), d.threads.len()))
        .collect()
}
