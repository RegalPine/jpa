//! 报告装配：§8.3 十二解析面 + §8.5 六条通过条件 + §8.2 三臂覆盖。
//!
//! 三条贯穿全模块的纪律：
//!
//! 1. **每个解析面都区分「观测到 / 部分观测 / 该来源根本表达不了 / 没跑」**。
//!    把「collapsed 给不出采样间隔」写成 PASS 是最典型的 PoC 造假，这里用
//!    [`FacetStatus::NotExpressible`] 显式记账。
//! 2. **指标必带出处**。每条证据都指回 `文件:行` 或 `事件名#字段`，读者能复核。
//! 3. **诚实判级**。本机无 async-profiler 二进制，§8.2 第一臂只能 NOT_RUN；
//!    据此整体判 CONDITIONAL 并逐条列限制，不写 PASS（JPA-09-005 §4.5 门禁口径：
//!    退出码 0=PASS、2=CONDITIONAL 均算通过，但报告文字不得越级）。

use serde::Serialize;

use crate::collapsed::CollapsedOutcome;
use crate::jfr::JfrArm;
use crate::model::{
    ProfileSession, ProfileType, QualitySummary, Recording, SampleWeight, SemanticBasis, SourceKind,
};

/// 可加性结论在报告层也要能直接被下游 `use`，故重导出。
pub use crate::model::SumVerdict;
use crate::semantics::{self, CountKinds, SemanticCall};

/// 判定用语（JPA-09-001 §16.5 / JPA-09-004 §22.2）。变体保持全大写：
/// JSON 证据里读者要找的就是规范里的字面量。
#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    PASS,
    FAIL,
    CONDITIONAL,
    NOT_RUN,
    UNSUPPORTED,
}

/// 一个解析面的可观测性状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FacetStatus {
    /// 至少一臂给出了直接证据
    Observed,
    /// 只能由外部声明/启发式补齐（值可用但非采集器声明）
    Partial,
    /// 该来源在格式层面根本表达不了，且无其它臂补位
    NotExpressible,
    /// 本轮没有输入可跑
    NotRun,
}

/// §8.3 一个解析面的记录。
#[derive(Debug, Clone, Serialize)]
pub struct Facet {
    pub index: u32,
    pub name: &'static str,
    pub status: FacetStatus,
    /// 逐臂结论（`collapsed` / `jfr` / `handcrafted` / `async-profiler`）。
    pub by_arm: Vec<(String, FacetStatus, String)>,
    pub note: String,
}

/// 一条门槛判定。
#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    pub id: u32,
    pub name: &'static str,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Gate {
    fn pass(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::PASS,
            evidence: evidence.into(),
        }
    }
    fn fail(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::FAIL,
            evidence: evidence.into(),
        }
    }
    fn conditional(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::CONDITIONAL,
            evidence: evidence.into(),
        }
    }
    fn not_run(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::NOT_RUN,
            evidence: evidence.into(),
        }
    }
}

/// 一轮 POC-05 的完整结论。
#[derive(Debug, Clone, Serialize)]
pub struct Poc05Report {
    pub meta: Meta,
    /// §8.2 三臂覆盖情况。
    pub arms: Vec<ArmCoverage>,
    /// §8.3 十二解析面。
    pub facets: Vec<Facet>,
    /// 统一模型侧的量化事实。
    pub counts: Vec<(String, CountKinds)>,
    pub call: SemanticCall,
    /// 负对照臂的语义结论（故意声明为其它 Profile 类型的夹具）。
    /// 它们不参与主体裁决，只用来证明「异型不相加」能被真实数据测出。
    pub controls: Vec<(String, SemanticCall)>,
    pub quality: Vec<(String, QualitySummary)>,
    /// Stage 0.1 golden 表头与本轮解析结果的对账（空 = 未做）。
    pub golden: Vec<GoldenCheck>,
    /// §8.5 六条通过条件。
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
    pub fixtures_dir: String,
    pub jfr_file: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArmCoverage {
    pub arm: &'static str,
    pub status: Verdict,
    pub detail: String,
}

/// 输入：三臂的实测结果。
pub struct Inputs<'a> {
    pub async_profiler: Option<&'a CollapsedOutcome>,
    pub collapsed: &'a CollapsedOutcome,
    pub handcrafted: &'a [(&'a str, &'a CollapsedOutcome)],
    pub jfr: Option<&'a JfrArm>,
    /// collapsed 的 profile_type 是谁声明的（`None` = 不声明，用于负例）。
    pub declared_by: Option<&'a str>,
}

/// 装配报告。
pub fn build(meta: Meta, ins: &Inputs<'_>) -> Poc05Report {
    let mut limitations = Vec::new();

    // --- §8.2 三臂覆盖 ------------------------------------------------------
    let mut arms = vec![match ins.async_profiler {
        Some(o) => ArmCoverage {
            arm: "async-profiler-binary",
            status: Verdict::PASS,
            detail: format!(
                "真实产物 {} 行，解析出 {} 条样本",
                o.lines_total,
                o.samples.len()
            ),
        },
        None => {
            limitations.push(
                "本机无 async-profiler 二进制也无网络：§8.2 第一臂 NOT_RUN。本轮的 collapsed \
                 语义证据全部来自合成/手工文本，只能证明**格式解析与模型映射**成立，\
                 不能证明真实采集器的字段填法。"
                    .to_string(),
            );
            ArmCoverage {
                arm: "async-profiler-binary",
                status: Verdict::NOT_RUN,
                detail: "二进制不可得（无网络、无本地安装）".to_string(),
            }
        }
    }];

    arms.push(ArmCoverage {
        arm: "jfr-execution-sample",
        status: match ins.jfr {
            Some(a) if a.execution_samples > 0 => Verdict::PASS,
            Some(_) => Verdict::FAIL,
            None => Verdict::NOT_RUN,
        },
        detail: match ins.jfr {
            Some(a) => format!(
                "{}：全事件 {} 条，jdk.ExecutionSample {} 条，唯一线程 {}，最大深度 {}，栈截断 {}，无栈 {}",
                crate::redact(&a.file),
                a.events_total,
                a.execution_samples,
                a.distinct_threads,
                a.depth_max,
                a.truncated_stacks,
                a.stacks_absent
            ),
            None => "未提供 .jfr 输入".to_string(),
        },
    });

    arms.push(ArmCoverage {
        arm: "collapsed-text",
        status: if ins.collapsed.samples.is_empty() {
            Verdict::FAIL
        } else {
            Verdict::PASS
        },
        detail: format!(
            "{}：{} 行 → {} 样本（缺陷 {}），权重合计 {}，深度 {}~{}，线程前缀={}，时间戳前缀={}",
            crate::redact(&ins.collapsed.file),
            ins.collapsed.lines_total,
            ins.collapsed.samples.len(),
            ins.collapsed.defects.len(),
            ins.collapsed.weight_total,
            ins.collapsed.depth_min,
            ins.collapsed.depth_max,
            ins.collapsed.thread_per_line,
            ins.collapsed.timestamp_per_line
        ),
    });

    for (name, o) in ins.handcrafted {
        arms.push(ArmCoverage {
            arm: "hand-crafted",
            status: if o.samples.is_empty() && !o.defects.is_empty() {
                Verdict::PASS
            } else if o.samples.is_empty() {
                Verdict::FAIL
            } else {
                Verdict::PASS
            },
            detail: format!(
                "{name}：{} 样本 / {} 缺陷 / marker 帧 {}",
                o.samples.len(),
                o.defects.len(),
                o.marker_frame_count()
            ),
        });
    }

    // --- §8.3 十二解析面 ---------------------------------------------------
    let facets = build_facets(ins);

    // --- 语义裁决（§8.4）--------------------------------------------------
    // 主体 = 主 collapsed 文件 + JFR 臂。声明为其它类型的变体是**负对照**
    // （GD-P13 / hc-05 故意用 wall 语义，用于测「相加被拒」那条），它们与主体
    // 不同型是预期事实而非证据冲突；混进主体只会让裁决永远落在 Unknown。
    let subject = ins.collapsed.options.profile_type;
    let mut calls: Vec<SemanticCall> =
        vec![semantics::from_collapsed(ins.collapsed, ins.declared_by)];
    let mut controls: Vec<(String, SemanticCall)> = Vec::new();
    for (name, o) in ins.handcrafted {
        let c = semantics::from_collapsed(o, ins.declared_by);
        if o.options.profile_type == subject {
            calls.push(c);
        } else {
            controls.push(((*name).to_string(), c));
        }
    }
    if let Some(a) = ins.jfr {
        calls.push(semantics::from_jfr(a));
    }
    if !controls.is_empty() {
        limitations.push(format!(
            "{} 个负对照文件被排除出主体语义裁决（它们声明的类型不是 {:?}），已逐件给出自己的结论",
            controls.len(),
            subject
        ));
    }
    // 名字线索：文件名叫 cpu.collapsed。它参与裁决的方式只能是「被证据推翻」，
    // 这正是 §8.4 要的行为（见 semantics::resolve 的负例测试）。
    let name_hint = ProfileType::CpuSampling;
    let call = semantics::resolve(&[("collapsed 文件名 cpu.collapsed", name_hint)], &calls);

    // --- 计数族与质量摘要 --------------------------------------------------
    let mut counts = vec![(
        "collapsed".to_string(),
        CountKinds::from_samples(&ins.collapsed.samples),
    )];
    for (name, o) in ins.handcrafted {
        counts.push((name.to_string(), CountKinds::from_samples(&o.samples)));
    }
    if let Some(a) = ins.jfr {
        counts.push(("jfr".to_string(), CountKinds::from_samples(&a.samples)));
    }

    let mut quality = Vec::new();
    quality.push((
        "collapsed".to_string(),
        QualitySummary::from_samples(&ins.collapsed.samples, loss_of_collapsed(ins.collapsed)),
    ));
    for (name, o) in ins.handcrafted {
        quality.push((
            name.to_string(),
            QualitySummary::from_samples(&o.samples, loss_of_collapsed(o)),
        ));
    }
    if let Some(a) = ins.jfr {
        quality.push((
            "jfr".to_string(),
            QualitySummary::from_samples(&a.samples, crate::jfr::loss_of(a)),
        ));
    }

    // --- §8.5 六条通过条件 -------------------------------------------------
    let gates = build_gates(ins, &call, &counts, &quality, &facets, &mut limitations);

    let overall = Poc05Report::overall(&gates, &arms);

    Poc05Report {
        meta,
        arms,
        facets,
        counts,
        call,
        controls,
        quality,
        golden: Vec::new(),
        gates,
        limitations,
        overall,
    }
}

/// collapsed 臂的偏差记录：文本能观测到的只有「行没变成样本」与「marker 帧」。
fn loss_of_collapsed(o: &CollapsedOutcome) -> crate::model::SamplingLoss {
    crate::model::SamplingLoss {
        lost_count: None,
        lost_ratio: None,
        reason: Some(
            "collapsed 文本不含丢样声明；可观测偏差只有解析失败行与不可走栈 marker".to_string(),
        ),
        estimable: Some(false),
        estimation_method: None,
        truncated_stacks: o
            .samples
            .iter()
            .filter(|s| matches!(s.stack.stack_status, crate::model::StackStatus::Truncated))
            .count() as u64,
        unwalkable_frames: o
            .samples
            .iter()
            .flat_map(|s| s.stack.frames.iter())
            .filter(|f| matches!(f.frame_type, crate::model::FrameType::UnknownFrame))
            .count() as u64,
        dropped_lines: o.defects.len() as u64,
    }
}

/// 十二面的逐臂结论。
fn build_facets(ins: &Inputs<'_>) -> Vec<Facet> {
    let mut v = Vec::new();
    let jfr_ok = ins.jfr.is_some_and(|a| a.execution_samples > 0);
    let jfr_note =
        |f: fn(&JfrArm) -> String| ins.jfr.map(f).unwrap_or_else(|| "无 JFR 输入".to_string());

    // 1. Profile Session
    v.push(Facet {
        index: 1,
        name: "Profile Session",
        // 会话边界只有 JFR 臂给得出：该臂缺席时本面是「整轮表达不了」，
        // 不是「跑了一半」——必须落 NotExpressible，否则读者会以为补工作量即可。
        status: if jfr_ok { FacetStatus::Partial } else { FacetStatus::NotExpressible },
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::NotExpressible,
                "文本里没有会话概念：一次导出即一个会话，只能由调用方赋 id".into(),
            ),
            (
                "jfr".into(),
                if jfr_ok { FacetStatus::Observed } else { FacetStatus::NotRun },
                jfr_note(|a| format!("chunk 数与 jfr#{} recording 可构成会话边界（{} 条样本）", a.events_total, a.execution_samples)),
            ),
        ],
        note: "会话级信息（起止时间、采集参数、环境）只能由 JFR 侧提供；collapsed 侧必须显式记 NotExpressible".into(),
    });

    // 2. Recording
    v.push(Facet {
        index: 2,
        name: "Recording",
        status: if jfr_ok {
            FacetStatus::Observed
        } else {
            FacetStatus::Partial
        },
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::Partial,
                format!(
                    "由文件合成为 recording（{}），id 是人为分配",
                    ins.collapsed.options.profile_type_label()
                ),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| {
                    format!(
                        "recording 边界由 chunk 头给出；文件 {}",
                        crate::redact(&a.file)
                    )
                }),
            ),
        ],
        note: "产品侧对应 `data-access/src/entity_store/jfr.rs` 已落地的 Recording 映射".into(),
    });

    // 3. Sample
    v.push(Facet {
        index: 3,
        name: "Sample",
        status: FacetStatus::Observed,
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::Observed,
                format!(
                    "{} 行 → {} 条样本",
                    ins.collapsed.lines_total,
                    ins.collapsed.samples.len()
                ),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| format!("{} 条 jdk.ExecutionSample", a.execution_samples)),
            ),
        ],
        note: "两臂产出同一 `model::Sample` 类型，是 §8.5-1 的直接证据".into(),
    });

    // 4. Weight
    v.push(Facet {
        index: 4,
        name: "Weight",
        status: FacetStatus::Observed,
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::Observed,
                format!(
                    "尾列原样保留（合计 {}，小数行 {}），单位标 unit_inferred=true",
                    ins.collapsed.weight_total, ins.collapsed.fractional_weight_rows
                ),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::Partial
                },
                jfr_note(|a| {
                    format!(
                        "事件无 weight 字段：1 事件 = 1 样本（Count/SampleCount，共 {} 条）",
                        a.execution_samples
                    )
                }),
            ),
        ],
        note: "§8.5-2：值 + 单位 + 语义 + 来源 + 原文五要素齐备，且文本来源的单位明确标为推断"
            .into(),
    });

    // 5. Sample Type
    v.push(Facet {
        index: 5,
        name: "Sample Type",
        status: if jfr_ok {
            FacetStatus::Observed
        } else {
            FacetStatus::NotExpressible
        },
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::NotExpressible,
                ins.collapsed.absent_facet_reason().into(),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| {
                    format!(
                        "raw_type={} 原样保留（只记录不解释）；判定走 state 直方图（{} 种取值）",
                        a.samples
                            .first()
                            .map(|s| s.raw_type.as_str())
                            .unwrap_or(crate::jfr::EXEC_SAMPLE),
                        a.state_histogram.len()
                    )
                }),
            ),
        ],
        note: "事件类型名一律「记录不解释」，语义由 §8.4 证据判据负责".into(),
    });

    // 6. Sampling Interval
    v.push(Facet {
        index: 6,
        name: "Sampling Interval",
        status: if ins.jfr.and_then(|a| a.interval.period_ns).is_some() {
            FacetStatus::Observed
        } else if jfr_ok {
            FacetStatus::Partial
        } else {
            FacetStatus::NotExpressible
        },
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::NotExpressible,
                "文本无周期字段".into(),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| {
                    format!(
                        "kind={:?} 声明={:?} 实测中位={:?}（配对 {} 次）",
                        a.interval.kind,
                        a.interval.period_ns,
                        a.interval.observed_median_ns,
                        a.interval.observed_pairs
                    )
                }),
            ),
        ],
        note: "不同采样周期不得直接比原始 count（POC-10 §13.4 依赖此字段）".into(),
    });

    // 7. Thread
    v.push(Facet {
        index: 7,
        name: "Thread",
        status: if jfr_direct(ins.jfr) {
            FacetStatus::Observed
        } else {
            FacetStatus::Partial
        },
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::Partial,
                format!(
                    "-t 判定={}，线程 {} 个，一律 ThreadAttribution::Mapped（无 id）",
                    ins.collapsed.thread_per_line, ins.collapsed.distinct_threads
                ),
            ),
            (
                "jfr".into(),
                if jfr_direct(ins.jfr) {
                    FacetStatus::Observed
                } else if jfr_ok {
                    FacetStatus::Partial
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| {
                    let at = a
                        .samples
                        .first()
                        .map(|s| s.thread.attribution)
                        .unwrap_or(crate::model::ThreadAttribution::Unknown);
                    format!(
                        "线程 {} 个，归属={:?}（解不出线程结构时只能 Unattributed），virtual={:?}",
                        a.distinct_threads,
                        at,
                        a.samples.first().and_then(|s| s.thread.virtual_flag)
                    )
                }),
            ),
        ],
        note: "§16.2.5：Mapped 不具备线程级结论资格，报告必须把它算进 unattributed".into(),
    });

    // 8. Stack
    v.push(Facet {
        index: 8,
        name: "Stack",
        status: FacetStatus::Observed,
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::Observed,
                format!(
                    "深度 {}~{}，来源标 ReconstructedFromText",
                    ins.collapsed.depth_min, ins.collapsed.depth_max
                ),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| {
                    format!(
                        "最大深度 {}，来源 DirectCapture，leaf→root 已翻转为 root→leaf",
                        a.depth_max
                    )
                }),
            ),
        ],
        note: "两臂帧序方向相反，收敛到同一约定是本次验证的关键发现（见报告 §结论）".into(),
    });

    // 9. Frame
    v.push(Facet {
        index: 9,
        name: "Frame",
        status: FacetStatus::Observed,
        by_arm: vec![
            (
                "collapsed".into(),
                FacetStatus::Partial,
                format!(
                    "类型分布 {:?}；无 descriptor ⇒ 多数帧 identity_is_admissible=false",
                    ins.collapsed.kind_tally
                ),
            ),
            (
                "jfr".into(),
                if jfr_ok {
                    FacetStatus::Observed
                } else {
                    FacetStatus::NotRun
                },
                jfr_note(|a| {
                    format!(
                        "帧 {} 个，带 descriptor {} 个（{:.0}%），未解析 {}",
                        a.frames_total,
                        a.frames_with_descriptor,
                        pct(a.frames_with_descriptor, a.frames_total),
                        a.frames_unresolved
                    )
                }),
            ),
        ],
        note: "§18.1-5：只有类名+方法名不足以确立身份；descriptor 缺失必须反映成不可采纳".into(),
    });

    // 10. Native Frame
    let native_hits: usize = std_iter(ins)
        .into_iter()
        .filter(|(_, o)| {
            ["native.", "Java_", "cpp-signature", "kernel"]
                .iter()
                .any(|m| o.marker_hits.contains_key(m))
        })
        .count();
    v.push(Facet {
        index: 10,
        name: "Native Frame",
        status: if native_hits > 0 { FacetStatus::Observed } else { FacetStatus::Partial },
        by_arm: vec![
            ("collapsed".into(), if native_hits > 0 { FacetStatus::Observed } else { FacetStatus::Partial }, format!("marker 命中 {:?}；有 native./Java_/C++ 签名/内核四种形态", ins.collapsed.marker_hits)),
            ("jfr".into(), if jfr_ok { FacetStatus::Partial } else { FacetStatus::NotRun }, jfr_note(|a| format!("jdk.ExecutionSample 只给 Java 帧（本文件 Java 帧占比 {:.0}%），native 栈需 jfr-sync/async-profiler", pct(a.frames_with_descriptor, a.frames_total)))),
            ("handcrafted".into(), if native_hits > 0 { FacetStatus::Observed } else { FacetStatus::NotRun }, format!("{native_hits} 个变体含 native/kernel 证据")),
        ],
        note: "JFR CPU 采样不含原生栈是采集器能力边界，不是解析缺陷".into(),
    });

    // 11. Java Frame
    v.push(Facet {
        index: 11,
        name: "Java Frame",
        status: FacetStatus::Observed,
        by_arm: vec![
            ("collapsed".into(), FacetStatus::Partial, "FQN 命名习惯推断 ⇒ InferredFrame（不得当直接采集）".into()),
            ("jfr".into(), if jfr_ok { FacetStatus::Observed } else { FacetStatus::NotRun }, jfr_note(|_| "class/method/descriptor/line 四要素齐备，帧型 MethodFrame + ObservedMachineFrame".into())),
        ],
        note: "同一 `Frame` 结构在两臂的差别被 inline_status 与 method_reference 显式承载".into(),
    });

    // 12. Inline Frame
    let inline_evidence: u64 = std_iter(ins)
        .into_iter()
        .map(|(_, o)| o.marker_hits.get("inline.").copied().unwrap_or(0))
        .sum();
    v.push(Facet {
        index: 12,
        name: "Inline Frame",
        status: if inline_evidence > 0 { FacetStatus::Partial } else { FacetStatus::NotExpressible },
        by_arm: vec![
            ("collapsed".into(), if inline_evidence > 0 { FacetStatus::Observed } else { FacetStatus::NotExpressible }, format!("inline. marker 命中 {inline_evidence} 次 ⇒ RecoveredInlineFrame，与物理帧可区分")),
            ("jfr".into(), FacetStatus::NotExpressible, "jdk.types.Frame 无内联标记字段：本臂给不出内联证据".into()),
            ("async-profiler-binary".into(), FacetStatus::NotRun, "无二进制，无法验证 `--output=collapsed` 的真实内联 marker 形态".into()),
        ],
        note: "§8.5-5 只能靠 marker 约定成立 ⇒ 本面是本轮判 CONDITIONAL 的直接原因".into(),
    });

    v
}

/// 把 collapsed + 手工变体串成一个可迭代面（避免十二处各写一遍循环）。
fn std_iter<'a>(ins: &'a Inputs<'a>) -> Vec<(&'a str, &'a CollapsedOutcome)> {
    let mut v = vec![("collapsed", ins.collapsed)];
    for (n, o) in ins.handcrafted {
        v.push((n, o));
    }
    v
}

/// JFR 臂是否真的拿到了线程身份——决定 Thread 面是 Observed 还是 Partial。
/// 不能因为「这是 JFR，它本应有线程」就记 Observed。
fn jfr_direct(a: Option<&JfrArm>) -> bool {
    a.into_iter()
        .flat_map(|x| x.samples.iter())
        .any(|s| s.thread.attribution.qualifies_for_thread_conclusion())
}

fn pct(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 * 100.0 / total as f64
    }
}

/// §8.5 六条通过条件。
fn build_gates(
    ins: &Inputs<'_>,
    call: &SemanticCall,
    counts: &[(String, CountKinds)],
    quality: &[(String, QualitySummary)],
    facets: &[Facet],
    limitations: &mut Vec<String>,
) -> Vec<Gate> {
    let mut gates = Vec::new();

    // 1. 不同来源能映射到统一模型
    //    「输入缺席」与「跑了但没产出」必须分开：前者记 NOT_RUN（本轮无法验证，
    //    进限制清单），后者才是 FAIL（判据被真实数据证伪）。混为一谈会让
    //    退出码与报告口径说谎（§8.2 的三臂是验证目标，不是可选附件）。
    let collapsed_has = !ins.collapsed.samples.is_empty();
    let mapped = collapsed_has && ins.jfr.is_some_and(|a| !a.samples.is_empty());
    gates.push(if mapped {
        Gate::pass(
            1,
            "不同来源映射到统一模型",
            format!(
                "collapsed {} 条 + jfr {} 条样本落到同一 `model::Sample`；栈来源分别标 ReconstructedFromText / DirectCapture",
                ins.collapsed.samples.len(),
                ins.jfr.map(|a| a.samples.len()).unwrap_or(0)
            ),
        )
    } else if ins.jfr.is_none() {
        Gate::not_run(
            1,
            "不同来源映射到统一模型",
            "只有 collapsed 单臂有输入：JFR 臂缺席，跨来源统一未经真实数据验证（记限制，不记缺陷）",
        )
    } else {
        Gate::fail(1, "不同来源映射到统一模型", "至少一臂没有产出样本，映射未被真实数据验证")
    });

    // 2. Sample Weight 保留原始单位和解释方式
    let all_valid = std_iter(ins)
        .iter()
        .flat_map(|(_, o)| o.samples.iter().map(|s| &s.weight))
        .chain(
            ins.jfr
                .into_iter()
                .flat_map(|a| a.samples.iter().map(|s| &s.weight)),
        )
        .all(SampleWeight::is_valid);
    let raw_kept = std_iter(ins)
        .iter()
        .flat_map(|(_, o)| o.samples.iter())
        .all(|s| !s.weight.raw.is_empty());
    let inferred_marked = ins.collapsed.samples.iter().all(|s| s.weight.unit_inferred);
    gates.push(if all_valid && raw_kept && inferred_marked {
        Gate::pass(
            2,
            "Weight 保留原始单位与解释方式",
            format!(
                "权重全部 is_valid；collapsed 原文留存的 raw 非空；文本来源 unit_inferred=true（共 {} 条）",
                ins.collapsed.samples.len()
            ),
        )
    } else {
        Gate::fail(
            2,
            "Weight 保留原始单位与解释方式",
            format!("all_valid={all_valid} raw_kept={raw_kept} inferred_marked={inferred_marked}"),
        )
    });

    // 3. Sample Count 与 Invocation Count 严格区分
    let invocation_absent = counts.iter().all(|(_, c)| c.invocation_count.is_none());
    let counts_differ_at = counts
        .iter()
        .filter(|(_, c)| c.sample_count != c.distinct_stack_count)
        .count();
    gates.push(if !invocation_absent {
        Gate::fail(
            3,
            "Sample Count 与 Invocation Count 严格区分",
            "存在把样本数当调用次数的产出",
        )
    } else if counts_differ_at > 0 {
        Gate::pass(
            3,
            "Sample Count 与 Invocation Count 严格区分",
            format!(
                "invocation_count 恒为 None 且带原因；样本数≠栈链数的事实被度量到（{} 处不同）",
                counts_differ_at
            ),
        )
    } else {
        // 两个计数本轮碰巧相等 ⇒ 分离规则已实施但无正例证明它们会分开，
        // 只能判 CONDITIONAL，不得写成“已区分”。
        Gate::conditional(
            3,
            "Sample Count 与 Invocation Count 严格区分",
            "invocation_count 恒为 None 且带原因，但本轮每个来源的样本数恰等于唯一栈链数，未出现「多采样同一路径」正例",
        )
    });

    // 4. CPU Profile 与 Wall-clock Profile 不混用
    //    真实对照优先：手工变体里那批 wall 文件是**真实输入**，拿它比拿内存构造
    //    的假会话更有说服力（§8.5-4 要的是「实际数据不会混聚」而非单测通过）。
    let cpu = crate::collapsed::parse(
        "main;a;hot 10\nmain;b 1\n",
        "cpu",
        &crate::collapsed::CollapsedOptions::default(),
    );
    let wall = crate::collapsed::parse(
        "io-1;block;lock_wait 500\n",
        "wall",
        &crate::collapsed::CollapsedOptions {
            profile_type: crate::model::ProfileType::WallClockSampling,
            unit: crate::model::WeightUnit::Millisecond,
            semantics: crate::model::WeightSemantics::WallTimeEstimate,
            ..Default::default()
        },
    );
    let real_wall = ins
        .handcrafted
        .iter()
        .find(|(_, o)| {
            o.options.profile_type != ins.collapsed.options.profile_type && !o.samples.is_empty()
        })
        .map(|(n, o)| ((*n).to_string(), session_of(o)));
    let (s_cpu, s_wall, wall_src) = match real_wall {
        Some((n, w)) => (
            match ins.jfr {
                Some(a) => session_of_jfr(a),
                None => session_of(&cpu),
            },
            w,
            format!("真实文件 {n}"),
        ),
        None => (
            session_of(&cpu),
            session_of(&wall),
            "内存构造会话".to_string(),
        ),
    };
    let rejected = s_cpu.may_sum_with(&s_wall);
    let same_ok = {
        // 同型同语义：允许（证明不是一律拒绝）
        let mut c2 = s_cpu.clone();
        c2.id = "cpu-2".into();
        c2.recordings[0].id = "cpu-2".into();
        c2.samples
            .iter_mut()
            .for_each(|s| s.recording_id = "cpu-2".into());
        s_cpu.may_sum_with(&c2).is_allowed()
    };
    gates.push(match rejected {
        SumVerdict::Rejected(reasons) if same_ok => Gate::pass(
            4,
            "CPU 与 Wall-clock 不混用",
            format!(
                "跨 profile_type 相加被拒（{wall_src}；理由 {} 条：{}）；同型相加放行",
                reasons.len(),
                reasons.join(" / ")
            ),
        ),
        SumVerdict::Rejected(reasons) => Gate::conditional(
            4,
            "CPU 与 Wall-clock 不混用",
            format!(
                "跨类型被拒（{}）但同型放行未成立，判据过严",
                reasons.join(" / ")
            ),
        ),
        SumVerdict::Allowed => {
            Gate::fail(4, "CPU 与 Wall-clock 不混用", "跨 profile_type 相加被放行")
        }
    });

    // 5. Inline Frame 与物理栈帧能够区分
    let inline_hits: u64 = std_iter(ins)
        .iter()
        .map(|(_, o)| o.marker_hits.get("inline.").copied().unwrap_or(0))
        .sum();
    gates.push(if inline_hits == 0 {
        Gate::not_run(5, "Inline Frame 与物理栈帧可区分", "本轮没有内联帧输入")
    } else {
        // 区分能力在文本臂上已被实测（marker → RecoveredInlineFrame），但
        // 「采集器真的会给这种 marker」尚未验证，故只能 CONDITIONAL。
        Gate::conditional(
            5,
            "Inline Frame 与物理栈帧可区分",
            format!(
                "marker 命中 {inline_hits} 次即可区分（同栈内 RecoveredInlineFrame 与 InferredFrame 并存）；但真实工具的内联 marker 形态未验证（async-profiler NOT_RUN），JFR 亦无内联字段——结论限于「模型能表达」而非「采集器给了」"
            ),
        )
    });
    limitations.push(
        "§8.5-5 只证明统一模型能区分内联与物理帧（靠显式 marker）；JFR `jdk.types.Frame` \
         无内联字段、async-profiler 产物未采集，故真实采集器的内联可用性仍未验证。"
            .to_string(),
    );

    // 6. 丢样和采样偏差能够被记录
    let any_evidence = quality.iter().all(|(_, q)| q.loss.has_any_evidence());
    gates.push(if any_evidence && !quality.is_empty() {
        Gate::pass(
            6,
            "丢样与采样偏差可记录",
            format!(
                "全部 {} 个来源的 SamplingLoss 均留有证据（丢样计数一律 None 而非 0）",
                quality.len()
            ),
        )
    } else {
        Gate::fail(6, "丢样与采样偏差可记录", "存在未记录偏差的来源")
    });

    // 语义判定的额外限制
    if call.basis != SemanticBasis::Declared {
        limitations.push(format!(
            "§8.4 语义判定最终 basis={:?}，未达到 Declared：因为 async-profiler 采集参数不可得，profile_type 只能来自文件外部声明或 state 直方图观测。",
            call.basis
        ));
    }
    if let Some(n) = &call.overridden_name {
        limitations.push(format!(
            "名字线索被证据推翻（{n}）——这正是 §8.4 要求的行为，已记录不视为缺陷"
        ));
    }

    let not_expressible = facets
        .iter()
        .filter(|f| f.status == FacetStatus::NotExpressible)
        .count();
    if not_expressible > 0 {
        limitations.push(format!(
            "{not_expressible} 个解析面在至少一臂上属于「格式表达不了」，已逐面写明补位臂"
        ));
    }
    gates
}

/// 把一个 collapsed 结果装成会话（用于 gate 4 的可加性判据实测）。
pub fn session_of(o: &CollapsedOutcome) -> ProfileSession {
    let rec = Recording {
        id: o.options.profile_type_label().to_string(),
        source: SourceKind::CollapsedText,
        profile_type: o.options.profile_type,
        profile_type_basis: SemanticBasis::Inferred,
        profile_type_evidence: vec![o.absent_facet_reason().to_string()],
        interval: o.interval.clone(),
        raw_event_type: None,
        sample_count: o.samples.len() as u64,
    };
    ProfileSession {
        id: o.file.clone(),
        recordings: vec![rec],
        samples: o.samples.clone(),
        quality: QualitySummary::from_samples(&o.samples, loss_of_collapsed(o)),
        defects: o
            .defects
            .iter()
            .map(|d| format!("L{}: {:?}", d.line, d.kind))
            .collect(),
    }
}

/// JFR 臂装成会话。
pub fn session_of_jfr(a: &JfrArm) -> ProfileSession {
    let (t, ev) = crate::jfr::classify_profile_type(a);
    let rec = Recording {
        id: format!("jfr#{}", a.file),
        source: SourceKind::JfrExecutionSample,
        profile_type: t,
        profile_type_basis: if a.interval.kind == crate::model::IntervalKind::Configured {
            SemanticBasis::Declared
        } else {
            SemanticBasis::Inferred
        },
        profile_type_evidence: ev,
        interval: a.interval.clone(),
        raw_event_type: Some(crate::jfr::EXEC_SAMPLE.to_string()),
        sample_count: a.execution_samples,
    };
    ProfileSession {
        id: format!("jfr:{}", a.file),
        recordings: vec![rec],
        samples: a.samples.clone(),
        quality: QualitySummary::from_samples(&a.samples, crate::jfr::loss_of(a)),
        defects: a.issues.clone(),
    }
}

// ---------------------------------------------------------------------------
// Golden 表头对账（Stage 0.1 数据集 ↔ 本轮解析器）
// ---------------------------------------------------------------------------

/// `tests/golden/profile/*.yaml` 的表头字段。
///
/// 不引入 yaml 依赖：只取顶层（不缩进、非注释、非列表项）的 `key: value`。golden 表
/// 的深层结构（逐帧 Self/Total）由 POC-10 消费，本轮只对「解析器能不能把夹具读成
/// 表头声称的那样」取证——这一步不一致就意味着数据集或解析器有一方错，必须当场响。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GoldenHeader {
    pub id: String,
    /// golden 里的 `profile_type` 原文（`CPU` / `WALL_CLOCK`）。
    pub profile_type: String,
    pub unit: String,
    pub total_weight: f64,
    pub stack_count: u64,
    pub depth_max: u64,
}

impl GoldenHeader {
    pub fn parse(text: &str) -> Option<Self> {
        let mut kv = std::collections::BTreeMap::<String, String>::new();
        for line in text.lines() {
            // 只认顶格键：缩进行属于 `frames:` 子树，`- ` 行属于列表。
            if line.is_empty()
                || line.starts_with(' ')
                || line.starts_with('-')
                || line.starts_with('#')
            {
                continue;
            }
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let v = v.trim();
            if !v.is_empty() {
                kv.insert(k.trim().to_string(), v.to_string());
            }
        }
        let num = |k: &str| kv.get(k).and_then(|v| v.trim().parse::<f64>().ok());
        Some(Self {
            id: kv.get("id")?.clone(),
            profile_type: kv.get("profile_type")?.clone(),
            unit: kv.get("unit")?.clone(),
            total_weight: num("total_weight")?,
            stack_count: num("stack_count")? as u64,
            depth_max: num("depth_max")? as u64,
        })
    }

    /// golden 的词表（`CPU` / `WALL_CLOCK` / …）→ 模型词表。对不上就是「名字不是
    /// 证据」（P3 D-36 教训的同族：两套词表默默分叉）。
    fn means(&self, t: ProfileType) -> bool {
        matches!(
            (self.profile_type.as_str(), t),
            ("CPU", ProfileType::CpuSampling)
                | ("WALL_CLOCK", ProfileType::WallClockSampling)
                | ("ALLOC", ProfileType::AllocationSampling)
                | ("LOCK", ProfileType::LockContentionSampling)
                | ("OFF_CPU", ProfileType::OffCpuProfiling)
                | ("NATIVE", ProfileType::NativeProfiling)
                | ("MIXED", ProfileType::MixedProfiling)
        )
    }
}

/// 一份 golden 与一份解析结果的对账结论。
#[derive(Debug, Clone, Serialize)]
pub struct GoldenCheck {
    pub id: String,
    pub file: String,
    /// 不一致项（空 = 完全一致）。
    pub mismatches: Vec<String>,
    pub observed: String,
}

impl GoldenCheck {
    pub fn ok(&self) -> bool {
        self.mismatches.is_empty()
    }
}

/// 把一份 collapsed 解析结果与同名的 golden 表头对账。
pub fn golden_check(g: &GoldenHeader, o: &CollapsedOutcome) -> GoldenCheck {
    let mut mismatches = Vec::new();
    if !g.means(o.options.profile_type) {
        mismatches.push(format!(
            "profile_type：golden={} 解析={:?}",
            g.profile_type, o.options.profile_type
        ));
    }
    if (g.total_weight - o.weight_total).abs() > f64::EPSILON {
        mismatches.push(format!(
            "total_weight：golden={} 解析={}",
            g.total_weight, o.weight_total
        ));
    }
    if g.stack_count as usize != o.samples.len() {
        mismatches.push(format!(
            "stack_count：golden={} 解析={}",
            g.stack_count,
            o.samples.len()
        ));
    }
    if g.depth_max as usize != o.depth_max {
        mismatches.push(format!(
            "depth_max：golden={} 解析={}",
            g.depth_max, o.depth_max
        ));
    }
    GoldenCheck {
        id: g.id.clone(),
        file: o.file.clone(),
        mismatches,
        observed: format!(
            "样本 {} / 权重 {} / 最大深度 {} / 声明类型 {:?}",
            o.samples.len(),
            o.weight_total,
            o.depth_max,
            o.options.profile_type
        ),
    }
}

impl Poc05Report {
    /// 整体结论：任一 FAIL 即 FAIL；有任一非 PASS（含 NOT_RUN 臂）则降 CONDITIONAL。
    ///
    /// 注意这里把**臂覆盖**也算进去：async-profiler 臂 NOT_RUN 时，即便六条门禁
    /// 全过也只能判 CONDITIONAL——§8.2 的输入来源是验证目标的一部分，不是可选附件。
    pub fn overall(gates: &[Gate], arms: &[ArmCoverage]) -> Verdict {
        if gates.iter().any(|g| g.verdict == Verdict::FAIL) {
            Verdict::FAIL
        } else if gates.iter().all(|g| g.verdict == Verdict::PASS)
            && arms.iter().all(|a| a.status == Verdict::PASS)
        {
            Verdict::PASS
        } else {
            Verdict::CONDITIONAL
        }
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

    pub fn render(&self) -> Vec<String> {
        let mut o = Vec::new();
        o.push(format!(
            "POC-05 CPU Profile 解析验证 · {}",
            crate::redact(&self.meta.jfr_file)
        ));
        o.push(format!(
            "夹具目录：{}",
            crate::redact(&self.meta.fixtures_dir)
        ));
        o.push(String::new());
        o.push("── §8.2 输入来源三臂 ──".to_string());
        for a in &self.arms {
            o.push(format!(
                "[{:>13}] {:<24} {}",
                format!("{:?}", a.status),
                a.arm,
                crate::redact(&a.detail)
            ));
        }
        o.push(String::new());
        o.push("── §8.3 十二解析面 ──".to_string());
        for f in &self.facets {
            o.push(format!(
                "{:>2}. {:<18} {:<15} {}",
                f.index,
                f.name,
                format!("{:?}", f.status),
                crate::redact(&f.note)
            ));
            for (arm, st, detail) in &f.by_arm {
                o.push(format!(
                    "      · {arm:<24} {st:?}  {}",
                    crate::redact(detail)
                ));
            }
        }
        o.push(String::new());
        o.push("── §8.4 采样语义裁决 ──".to_string());
        o.push(format!(
            "profile_type={:?} basis={:?} overridden_name={:?}",
            self.call.profile_type, self.call.basis, self.call.overridden_name
        ));
        o.push(format!("口径：{}", self.call.profile_type.caveat()));
        for e in &self.call.evidence {
            o.push(format!("   证据：{}", crate::redact(e)));
        }
        if !self.controls.is_empty() {
            o.push("   负对照（不参与主体裁决）：".to_string());
            for (n, c) in &self.controls {
                o.push(format!(
                    "   · {n:<34} {:?} basis={:?}",
                    c.profile_type, c.basis
                ));
            }
        }
        o.push(String::new());
        o.push("── 计数族（§8.5-3）──".to_string());
        for (name, c) in &self.counts {
            o.push(format!("   {name:<22} {}", c.claim()));
        }
        o.push(String::new());
        if !self.golden.is_empty() {
            o.push("── Golden 表头对账（tests/golden/profile）──".to_string());
            for g in &self.golden {
                o.push(format!(
                    "   {:<9} {} —— {}",
                    g.id,
                    g.observed,
                    if g.ok() {
                        "一致".to_string()
                    } else {
                        format!(
                            "不一致 {} 项：{}",
                            g.mismatches.len(),
                            g.mismatches.join(" / ")
                        )
                    }
                ));
            }
            o.push(String::new());
        }
        o.push("── 质量摘要 ──".to_string());
        for (name, q) in &self.quality {
            o.push(format!(
                "   {name:<22} 样本 {} · 线程不确定 {} · 身份不可采纳帧 {} · 推断帧 {} · 非法权重 {} · 截断栈 {} · 无法走栈帧 {} · 丢弃行 {}",
                q.total_samples,
                q.unattributed_samples,
                q.non_admissible_identity_frames,
                q.inferred_frames,
                q.invalid_weights,
                q.loss.truncated_stacks,
                q.loss.unwalkable_frames,
                q.loss.dropped_lines
            ));
        }
        o.push(String::new());
        o.push("── §8.5 通过条件 ──".to_string());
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collapsed::CollapsedOptions;

    fn fixture_inputs() -> (
        crate::collapsed::CollapsedOutcome,
        Vec<(String, crate::collapsed::CollapsedOutcome)>,
    ) {
        let cpu = crate::collapsed::parse(
            "main;a;b;c 10\nmain;a;b;d 5\nworker-1;task;compute 20\n",
            "cpu.collapsed",
            &CollapsedOptions::default(),
        );
        let hc = vec![
            (
                "inline-native".to_string(),
                crate::collapsed::parse(
                    "main;jni;inline.java.util.HashMap_get 6\nmain;jni;native.Java_java_lang_System_arraycopy 4\n",
                    "hc1",
                    &CollapsedOptions::default(),
                ),
            ),
            (
                "truncated".to_string(),
                crate::collapsed::parse(
                    "main;[unknown];leaf 2\n",
                    "hc2",
                    &CollapsedOptions::default(),
                ),
            ),
        ];
        (cpu, hc)
    }

    fn meta() -> Meta {
        Meta {
            poc: "POC-05".into(),
            spec: "JPA-09-004 §8".into(),
            started_utc: "2026-12-01T00:00:00Z".into(),
            git: "test".into(),
            fixtures_dir: "/tmp/x".into(),
            jfr_file: "/tmp/x/recording.jfr".into(),
        }
    }

    #[test]
    fn twelve_facets_and_six_gates_are_all_emitted() {
        let (cpu, hc) = fixture_inputs();
        let hc_refs: Vec<(&str, &CollapsedOutcome)> =
            hc.iter().map(|(n, o)| (n.as_str(), o)).collect();
        let r = build(
            meta(),
            &Inputs {
                async_profiler: None,
                collapsed: &cpu,
                handcrafted: &hc_refs,
                jfr: None,
                declared_by: Some("unit-test"),
            },
        );
        assert_eq!(r.facets.len(), 12, "§8.3 十二面必须逐一出表");
        assert_eq!(r.gates.len(), 6, "§8.5 六条通过条件必须逐一出表");
        // 无 JFR 输入 → 第一臂 NOT_RUN + 无真实映射 → 不得判 PASS
        assert_eq!(r.overall, Verdict::CONDITIONAL);
        assert_eq!(
            r.gates.iter().find(|g| g.id == 1).map(|g| g.verdict),
            Some(Verdict::NOT_RUN),
            "输入缺席记 NOT_RUN；FAIL 只留给「跑了且判据被证伪」"
        );
        assert!(r
            .limitations
            .iter()
            .any(|l| l.contains("JFR") || l.contains("跨来源")));
    }

    #[test]
    fn no_arm_produces_a_not_run_facet_silently() {
        let (cpu, hc) = fixture_inputs();
        let hc_refs: Vec<(&str, &CollapsedOutcome)> =
            hc.iter().map(|(n, o)| (n.as_str(), o)).collect();
        let r = build(
            meta(),
            &Inputs {
                async_profiler: None,
                collapsed: &cpu,
                handcrafted: &hc_refs,
                jfr: None,
                declared_by: None,
            },
        );
        // 无声明 ⇒ 语义面必须落 NotExpressible/Partial，不许 Observed
        assert_eq!(r.call.profile_type, crate::model::ProfileType::Unknown);
        assert!(r
            .facets
            .iter()
            .any(|f| f.status == FacetStatus::NotExpressible));
    }

    #[test]
    fn cross_type_sum_is_rejected_and_same_type_allowed() {
        let cpu = crate::collapsed::parse("main;a 3\n", "cpu", &CollapsedOptions::default());
        let wall = crate::collapsed::parse(
            "io-1;block 3\n",
            "wall",
            &CollapsedOptions {
                profile_type: crate::model::ProfileType::WallClockSampling,
                unit: crate::model::WeightUnit::Millisecond,
                ..Default::default()
            },
        );
        let v = session_of(&cpu).may_sum_with(&session_of(&wall));
        assert!(!v.is_allowed());
    }

    #[test]
    fn render_and_json_carry_the_caveat_and_are_home_redacted() {
        let (cpu, hc) = fixture_inputs();
        let hc_refs: Vec<(&str, &CollapsedOutcome)> =
            hc.iter().map(|(n, o)| (n.as_str(), o)).collect();
        let r = build(
            meta(),
            &Inputs {
                async_profiler: None,
                collapsed: &cpu,
                handcrafted: &hc_refs,
                jfr: None,
                declared_by: Some("x"),
            },
        );
        let text = r.render().join("\n");
        let json = r.to_json();
        assert!(text.contains("整体结论"));
        assert!(json.contains("facets"));
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            assert!(!text.contains(&home) && !json.contains(&home));
        }
    }

    #[test]
    fn golden_header_reads_top_level_keys_only() {
        // golden 表里 `frames:` 子树的缩进行不能被当成表头（否则 `self: 1` 会捣乱）。
        let text = [
            "# 注释",
            "id: GD-X",
            "profile_type: CPU",
            "unit: samples",
            "total_weight: 385",
            "stack_count: 17",
            "depth_max: 50",
            "frames:",
            "  a:       { self: 1,   total: 2 }",
            "notes: |",
            "  不该被读",
        ]
        .join("\n");
        let g = GoldenHeader::parse(&text).expect("表头完整");
        assert_eq!(g.id, "GD-X");
        assert_eq!(g.total_weight, 385.0);
        assert_eq!((g.stack_count, g.depth_max), (17, 50));
    }

    #[test]
    fn golden_mismatch_is_reported_not_swallowed() {
        let g = GoldenHeader {
            id: "GD-X".into(),
            profile_type: "CPU".into(),
            unit: "samples".into(),
            total_weight: 385.0,
            stack_count: 17,
            depth_max: 50,
        };
        let o = crate::collapsed::parse(
            "main;a 10\nmain;b 5\n",
            "cpu.collapsed",
            &CollapsedOptions::default(),
        );
        let c = golden_check(&g, &o);
        assert!(!c.ok());
        let keys: Vec<&str> = c
            .mismatches
            .iter()
            .map(|m| m.split('：').next().unwrap_or_default())
            .collect();
        // 权重、栈数、深度三项全不一致，必须逐项都报出来（只报第一项会掩盖后面的坑）
        assert_eq!(
            keys,
            vec!["total_weight", "stack_count", "depth_max"],
            "{:?}",
            c
        );
        // 声明类型与 golden 不一致时必须响（词表分叉是 P3 D-36 的同族坑）
        let w = crate::collapsed::parse(
            "main;a 10\n",
            "w",
            &CollapsedOptions {
                profile_type: crate::model::ProfileType::WallClockSampling,
                unit: crate::model::WeightUnit::Millisecond,
                semantics: crate::model::WeightSemantics::WallTimeEstimate,
                ..Default::default()
            },
        );
        assert!(golden_check(&g, &w)
            .mismatches
            .iter()
            .any(|m| m.starts_with("profile_type")));
    }
}
