//! async-profiler **collapsed 文本**解析（§8.2 输入来源第 1、3 项的公共底座）。
//!
//! ## 格式事实（逐条来自 async-profiler 的输出实现，不掺推测）
//!
//! ```text
//! <root>;…;<leaf> <weight>
//! ```
//!
//! - 帧之间以 `;` 分隔，**顺序是 root → leaf**；
//! - 行尾以空白分隔一个权重（默认是样本计数；`--total` 时是累计值）；
//! - `-t` 在线程模式下把线程名当作**最左边一段**混进帧链里——文本层没有任何
//!   标记说明「这一段是线程不是帧」；
//! - `-d` 在行首加 `<秒>.<小数>:` 时间戳前缀；
//! - **不含** Session / Recording / 采样间隔 / 单位 / 事件类型 / 线程 id 等字段。
//!
//! 最后一条是本模块的设计约束：collapsed 单文件不可能自证 §8.3 的 Session、
//! Recording、Sample Type、Sampling Interval 四个解析面。凡此四处本模块一律产出
//! `Absent` + 理由，由 [`crate::jfr`] 臂或调用方声明补齐，**绝不从帧名猜**。
//!
//! ## 帧形态标注纪律（§8.5-5 / §18.4-6）
//!
//! [`classify_frame`] 把「有显式 marker」与「靠命名习惯猜」分成两档：
//! `native.` / `inline.` / `kernel.` / `[unknown]` 这类 marker 帧标
//! `ObservedMachineFrame` / `RecoveredInlineFrame`；纯靠 `a.b.C.method` 形态猜出来
//! 的 Java 帧一律标 `InferredFrame` 且 `method_reference = None`（文本里没有
//! descriptor），于是 [`Frame::identity_is_admissible`] 为假。这样聚合层拿到的是
//! 「这些帧不能当身份合并」的显式信号，而不是一个看起来能用的假身份。

use std::collections::BTreeMap;

use crate::model::{
    Frame, FrameOrigin, FrameProvenance, FrameType, IntervalKind, ProfileType, Sample,
    SampleWeight, SamplingInterval, Stack, StackOrigin, StackStatus, SymbolizationStatus,
    ThreadAttribution, ThreadRef, WeightOrigin, WeightSemantics, WeightUnit,
};

/// 一条解析失败的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum DefectKind {
    /// 行内没有权重列。
    MissingWeight,
    /// 权重列不是数字。
    NonNumericWeight,
    /// 权重为负（collapsed 不该出现，出现即来源异常）。
    NegativeWeight,
    /// 权重溢出为无穷。
    WeightOverflow,
    /// 帧链里有空段（`a;;b`）或整行无帧——栈形状被破坏。
    EmptyFrame,
    /// 深度超过调用方上限，整行降级为丢弃。
    DepthExceeded,
}

/// 一行缺陷的证据。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LineDefect {
    pub line: usize,
    pub raw: String,
    pub kind: DefectKind,
}

/// 解析选项——**全部由调用方声明**，因为 collapsed 文本给不出这些信息。
///
/// 这本身就是 §8.4「不能只根据字段名称判断其含义」的正面证据：`profile_type`
/// 只能来自外部声明或另一臂（JFR / 采集器参数），文本里没有。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollapsedOptions {
    pub profile_type: ProfileType,
    pub unit: WeightUnit,
    pub semantics: WeightSemantics,
    /// 强制按 `-t` 处理（首段是线程名）。`None` = 自动启发式判定。
    pub thread_per_line: Option<bool>,
    /// 强制按 `-d` 处理（行首时间戳）。`None` = 自动判定。
    pub timestamp_per_line: Option<bool>,
    /// 栈深度上限（超过即降级丢弃并计数）；`None` = 不限。
    pub max_depth: Option<usize>,
}

impl Default for CollapsedOptions {
    fn default() -> Self {
        Self {
            // async-profiler 默认事件是 cpu，但这是**工具默认值**不是**文件证据**，
            // 所以 report 层把该 recording 的 basis 记为 Inferred 而非 Declared。
            profile_type: ProfileType::CpuSampling,
            unit: WeightUnit::Count,
            semantics: WeightSemantics::SampleCount,
            thread_per_line: None,
            timestamp_per_line: None,
            max_depth: None,
        }
    }
}

/// collapsed 解析结果。
#[derive(Debug, Clone)]
pub struct CollapsedOutcome {
    pub file: String,
    /// 文件里的实际内容行数（不含末尾换行造成的空元素）。
    pub lines_total: usize,
    /// 空行数——单独配平，不让它冒充「解析失败」。
    pub blank_lines: usize,
    /// 成功产出样本的行数。
    pub lines_parsed: usize,
    pub samples: Vec<Sample>,
    pub defects: Vec<LineDefect>,
    /// 权重合计（保留 f64，不做「四舍五入成整数」的假精确）。
    pub weight_total: f64,
    pub zero_weight_rows: u64,
    /// 含小数权重的行数（§8.5-2 的精度事实）。
    pub fractional_weight_rows: u64,
    pub depth_min: usize,
    pub depth_max: usize,
    pub distinct_frame_text: usize,
    pub distinct_threads: usize,
    /// 帧类型分布（`FrameType` 的 Debug 名 → 出现次数）。
    pub kind_tally: BTreeMap<String, u64>,
    /// 帧来源性质分布——`InferredFrame` 占比就是「文本推断」的度量。
    pub provenance_tally: BTreeMap<String, u64>,
    /// 显式 marker 命中数（`native.` / `inline.` / `kernel.` / `[unknown]` …）。
    pub marker_hits: BTreeMap<&'static str, u64>,
    /// 启发式判定的 `-t` / `-d` 结论（连同依据一起进报告）。
    pub thread_per_line: bool,
    pub timestamp_per_line: bool,
    /// 采样间隔：collapsed 文本恒为 absent，此字段的意义是**把缺口显式留在证据里**。
    pub interval: SamplingInterval,
    pub options: CollapsedOptions,
}

impl CollapsedOutcome {
    /// 每行都必须有归属：要么成样本，要么成缺陷，要么是空行（不允许静默丢失）。
    pub fn accounts_for_every_line(&self) -> bool {
        self.lines_parsed + self.defects.len() + self.blank_lines == self.lines_total
    }

    /// 有多少行没能变成样本（§8.5-6 的偏差证据之一）。
    pub fn lossy_line_count(&self) -> usize {
        self.defects.len()
    }

    /// 有显式 marker 证据的帧数（其余都是命名习惯推断）。
    pub fn marker_frame_count(&self) -> u64 {
        self.marker_hits.values().sum()
    }

    /// 本臂对 §8.3 的 `Sample Type` / `Sampling Interval` 两个面的诚实表态。
    pub fn absent_facet_reason(&self) -> &'static str {
        "collapsed 文本没有事件类型、采样间隔与单位字段；这些只能来自调用方声明或另一臂"
    }
}

/// 解析一段 collapsed 文本。
///
/// `file` 只用于证据标注（报告里的可追溯路径），不参与内容判断。
pub fn parse(text: &str, file: &str, opts: &CollapsedOptions) -> CollapsedOutcome {
    let lines: Vec<&str> = text.split('\n').collect();
    // 文件以 \n 结尾时最后一个空元素不是真实行
    let total = if text.is_empty() {
        0
    } else if text.ends_with('\n') {
        lines.len() - 1
    } else {
        lines.len()
    };

    let thread_per_line = opts
        .thread_per_line
        .unwrap_or_else(|| detect_thread_prefix(&lines));
    let timestamp_per_line = opts
        .timestamp_per_line
        .unwrap_or_else(|| detect_timestamp_prefix(&lines));

    let mut samples: Vec<Sample> = Vec::new();
    let mut defects: Vec<LineDefect> = Vec::new();
    let mut kind_tally: BTreeMap<String, u64> = BTreeMap::new();
    let mut prov_tally: BTreeMap<String, u64> = BTreeMap::new();
    let mut markers: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut distinct: BTreeMap<String, ()> = BTreeMap::new();
    let mut threads: BTreeMap<String, ()> = BTreeMap::new();
    let mut weight_total = 0f64;
    let mut zero_rows = 0u64;
    let mut frac_rows = 0u64;
    let mut dmin = usize::MAX;
    let mut dmax = 0usize;
    let mut blank = 0usize;

    for (idx, raw) in lines.iter().enumerate().take(total) {
        let lineno = idx + 1;
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        let (body, ts) = split_timestamp(line, timestamp_per_line);
        let Some((chain, weight_tok)) = split_weight(body) else {
            // 两种情态必须分开：整行没空白分隔符 = 缺权重；有分隔符但帧链为空 = 栈缺失
            let kind = if body.contains(' ') || body.contains('\t') {
                DefectKind::EmptyFrame
            } else {
                DefectKind::MissingWeight
            };
            defects.push(defect(lineno, line, kind));
            continue;
        };
        let weight = match parse_weight(weight_tok, opts) {
            Ok(w) => w,
            Err(k) => {
                defects.push(defect(lineno, line, k));
                continue;
            }
        };
        if !weight.value.is_finite() {
            defects.push(defect(lineno, line, DefectKind::WeightOverflow));
            continue;
        }
        if weight.value == 0.0 {
            zero_rows += 1;
        }
        if weight.raw.contains('.') {
            frac_rows += 1;
        }

        let mut segs = chain.split(';');
        let mut thread = ThreadRef::unattributed();
        let mut frames: Vec<Frame> = Vec::new();
        let mut empty_frame = false;

        if thread_per_line {
            match segs.next() {
                Some(first) => {
                    let t = first.trim();
                    if t.is_empty() {
                        empty_frame = true;
                    } else {
                        // `-t` 只给线程**名**，不给 id、不给 Java/OS 区分 → Mapped
                        thread = ThreadRef {
                            id: None,
                            java_name: Some(t.to_string()),
                            os_name: None,
                            virtual_flag: None,
                            attribution: ThreadAttribution::Mapped,
                        };
                        threads.insert(t.to_string(), ());
                    }
                }
                None => empty_frame = true,
            }
        }

        for seg in segs {
            let text = seg.trim();
            if text.is_empty() {
                empty_frame = true;
                continue;
            }
            let cls = classify_frame(text);
            *kind_tally
                .entry(format!("{:?}", cls.frame_type))
                .or_insert(0) += 1;
            *prov_tally
                .entry(format!("{:?}", cls.inline_status))
                .or_insert(0) += 1;
            if let Some(m) = cls.marker {
                *markers.entry(m).or_insert(0) += 1;
            }
            distinct.insert(text.to_string(), ());
            frames.push(Frame {
                frame_index: frames.len() as u32,
                frame_type: cls.frame_type,
                frame_origin: cls.frame_origin,
                inline_status: cls.inline_status,
                symbolization_status: cls.symbolization_status,
                symbol_name: Some(text.to_string()),
                method_reference: cls.method_reference,
                instruction_pointer: None,
                evidence: cls.evidence.to_string(),
            });
        }

        if empty_frame || frames.is_empty() {
            // 整行只有线程段（`worker-1 5`）也是栈缺失：它给不出任何帧
            defects.push(defect(lineno, line, DefectKind::EmptyFrame));
            continue;
        }
        if let Some(limit) = opts.max_depth {
            if frames.len() > limit {
                defects.push(defect(lineno, line, DefectKind::DepthExceeded));
                continue;
            }
        }

        let unwalkable = frames
            .iter()
            .any(|f| matches!(f.frame_type, FrameType::UnknownFrame));
        let depth = frames.len();
        let recording_id = format!("{}#1", opts.profile_type_label());
        let stack = Stack {
            stack_id: format!("{file}:{lineno}"),
            // collapsed 没有「采集器声明的帧数」这一层：声明值即实际值；
            // 截断只可能来自 marker（[unknown] 等），此处如实映射。
            frame_count: depth as u32,
            stack_depth: Some(depth as u32),
            stack_status: if unwalkable {
                StackStatus::UnwindFailed
            } else {
                StackStatus::Complete
            },
            truncation_reason: unwalkable.then(|| "存在无法走栈的帧（marker 标记）".to_string()),
            symbolization_status: if unwalkable {
                SymbolizationStatus::Partial
            } else {
                SymbolizationStatus::Resolved
            },
            origin: StackOrigin::ReconstructedFromText,
            frames,
            recording_id: recording_id.clone(),
        };
        weight_total += weight.value;
        dmin = dmin.min(depth);
        dmax = dmax.max(depth);
        samples.push(Sample {
            sample_id: format!("{file}:{lineno}"),
            recording_id,
            thread,
            stack,
            weight,
            timestamp_ns: ts,
            raw_type: format!("{:?}", opts.profile_type),
            raw_state: None,
        });
    }

    let out = CollapsedOutcome {
        file: file.to_string(),
        lines_total: total,
        blank_lines: blank,
        lines_parsed: samples.len(),
        samples,
        defects,
        weight_total,
        zero_weight_rows: zero_rows,
        fractional_weight_rows: frac_rows,
        depth_min: if dmin == usize::MAX { 0 } else { dmin },
        depth_max: dmax,
        distinct_frame_text: distinct.len(),
        distinct_threads: threads.len(),
        kind_tally,
        provenance_tally: prov_tally,
        marker_hits: markers,
        thread_per_line,
        timestamp_per_line,
        interval: SamplingInterval {
            kind: IntervalKind::Unknown,
            period_ns: None,
            evidence: None,
            observed_median_ns: None,
            observed_pairs: 0,
        },
        options: opts.clone(),
    };
    debug_assert!(
        out.accounts_for_every_line(),
        "行配平失败：parsed={} defects={} blank={} total={}",
        out.lines_parsed,
        out.defects.len(),
        out.blank_lines,
        out.lines_total
    );
    out
}

fn defect(line: usize, raw: &str, kind: DefectKind) -> LineDefect {
    LineDefect {
        line,
        raw: raw.to_string(),
        kind,
    }
}

impl CollapsedOptions {
    /// recording id / 报告里用的短标签（公开：report 层需要它做会话 id）。
    pub fn profile_type_label(&self) -> &'static str {
        match self.profile_type {
            ProfileType::CpuSampling => "cpu",
            ProfileType::WallClockSampling => "wall",
            ProfileType::AllocationSampling => "alloc",
            ProfileType::LockContentionSampling => "lock",
            ProfileType::OffCpuProfiling => "offcpu",
            ProfileType::NativeProfiling => "native",
            ProfileType::MixedProfiling => "mixed",
            ProfileType::Unknown => "unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// 行切分
// ---------------------------------------------------------------------------

/// 取最后一个空白分隔的列作为权重（帧名本身可能含空格，例如 C++ 模板实参）。
fn split_weight(line: &str) -> Option<(&str, &str)> {
    let end = line.trim_end();
    let split = end
        .char_indices()
        .rev()
        .find(|(_, c)| *c == ' ' || *c == '\t')?
        .0;
    let (chain, w) = end.split_at(split);
    let w = w.trim();
    if chain.is_empty() || w.is_empty() {
        return None;
    }
    Some((chain, w))
}

/// 权重列 → [`SampleWeight`]。小数**不截断**（截断会让 Self/Total 对不上账）。
///
/// 单位与语义一律取自调用方声明（`opts`）并标 `unit_inferred = true`——
/// 这正是 §8.5-2「保留原始单位和解释方式」在纯文本来源上的落地方式：
/// 与其假装文本里有单位，不如把「单位是谁给的」写成字段。
fn parse_weight(tok: &str, opts: &CollapsedOptions) -> Result<SampleWeight, DefectKind> {
    if tok.is_empty()
        || !tok
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E'))
    {
        return Err(DefectKind::NonNumericWeight);
    }
    let Ok(v) = tok.parse::<f64>() else {
        return Err(DefectKind::NonNumericWeight);
    };
    if v < 0.0 {
        return Err(DefectKind::NegativeWeight);
    }
    Ok(SampleWeight {
        value: v,
        unit: opts.unit,
        semantics: opts.semantics,
        origin: WeightOrigin::Raw,
        raw: tok.to_string(),
        unit_inferred: true,
    })
}

/// `-d` 形态：`1701234567.5:main;a 3` → `("main;a 3", Some(epoch 纳秒))`。
fn split_timestamp(line: &str, enabled: bool) -> (&str, Option<i64>) {
    if !enabled {
        return (line, None);
    }
    let Some(colon) = line.find(':') else {
        return (line, None);
    };
    let head = &line[..colon];
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return (line, None);
    }
    let Ok(secs) = head.parse::<f64>() else {
        return (line, None);
    };
    let ns = secs * 1e9;
    if !ns.is_finite() || ns <= 0.0 || ns > i64::MAX as f64 {
        return (line, None);
    }
    (&line[colon + 1..], Some(ns.round() as i64))
}

/// 启发式：全部行的首段都像线程名，且线程名不止一个 → 认为是 `-t` 产物。
fn detect_thread_prefix(lines: &[&str]) -> bool {
    let mut seen = 0usize;
    let mut hit = 0usize;
    let mut names: BTreeMap<String, ()> = BTreeMap::new();
    for l in lines {
        let t = l.trim_end_matches('\r').trim();
        if t.is_empty() {
            continue;
        }
        let Some((chain, _)) = split_weight(t) else {
            continue;
        };
        let Some(first) = chain.split(';').next() else {
            continue;
        };
        seen += 1;
        if looks_like_thread_name(first.trim()) {
            hit += 1;
            names.insert(first.trim().to_string(), ());
        }
    }
    // 要求「每行都命中」且「线程名不唯一」——单线程文件里首段命中也可能是类名
    seen > 0 && hit == seen && names.len() > 1
}

/// 线程名形态：JDK / 线程池命名习惯。**这是启发式，判定结果只配 `Mapped`**。
fn looks_like_thread_name(s: &str) -> bool {
    if s.is_empty() || s.contains('.') || s.contains('/') {
        return false;
    }
    if s == "main" || s.starts_with("pool-") || s.starts_with("Thread-") {
        return true;
    }
    if s.starts_with("ForkJoinPool") || s.starts_with("JavaThread") {
        return true;
    }
    // `worker-1` / `io-2` / `http-nio-8080-exec-5`：以 `-数字` 结尾且前面还有 `-`
    match s.rsplit_once('-') {
        Some((head, tail)) => {
            !head.is_empty()
                && !tail.is_empty()
                && tail.bytes().all(|b| b.is_ascii_digit())
                && head.contains('-')
        }
        None => false,
    }
}

/// 启发式：有任一行的冒号前是「数字 + 小数点」形态 → 认为是 `-d` 产物。
fn detect_timestamp_prefix(lines: &[&str]) -> bool {
    lines.iter().any(|l| {
        let t = l.trim_end_matches('\r');
        match t.find(':') {
            Some(i) if i > 0 => {
                let head = &t[..i];
                head.contains('.') && head.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            }
            _ => false,
        }
    })
}

// ---------------------------------------------------------------------------
// 帧形态分类（§8.3 第 9~11 项的唯一判据入口）
// ---------------------------------------------------------------------------

/// 一帧的形态判定结果。
pub struct FrameClass {
    pub frame_type: FrameType,
    pub frame_origin: FrameOrigin,
    pub inline_status: FrameProvenance,
    pub symbolization_status: SymbolizationStatus,
    pub method_reference: Option<String>,
    /// 命中的显式 marker（用于报告统计有多少帧是「有证据」的）。
    pub marker: Option<&'static str>,
    /// 判定依据的一句话说明（进 JSON 证据，便于人工复核）。
    pub evidence: &'static str,
}

/// async-profiler / HotSpot 保留的桩帧名前缀。
const JVM_INTERNAL: [&str; 6] = [
    "Interpreter",
    "Collapsible",
    "adapter",
    "anon:",
    "deoptimization",
    "runtime_stub",
];

/// async-profiler 表示「栈展开失败/无法解析」的伪帧标记。
const UNWALKABLE_MARKERS: [&str; 5] = [
    "[unknown]",
    "[unknown_Java]",
    "[not_walkable]",
    "[break_stack]",
    "[missing]",
];

const fn cls(
    frame_type: FrameType,
    frame_origin: FrameOrigin,
    inline_status: FrameProvenance,
    symbolization_status: SymbolizationStatus,
    marker: Option<&'static str>,
    evidence: &'static str,
) -> FrameClass {
    FrameClass {
        frame_type,
        frame_origin,
        inline_status,
        symbolization_status,
        method_reference: None,
        marker,
        evidence,
    }
}

/// 把 collapsed 帧文本判成帧形态。
///
/// 优先级：**显式 marker > 命名习惯启发 > Unknown**。返回 `UnknownFrame` 不是失败，
/// 而是「本文本给不出形态证据」的显式表态——它会让
/// [`Frame::identity_is_admissible`] 为假，从而阻断误合并。
pub fn classify_frame(text: &str) -> FrameClass {
    // 1. 栈展开失败的官方出口
    for marker in UNWALKABLE_MARKERS {
        if text.eq_ignore_ascii_case(marker) || text.starts_with(marker) {
            return cls(
                FrameType::UnknownFrame,
                FrameOrigin::Unknown,
                FrameProvenance::Unknown,
                SymbolizationStatus::Failed,
                Some(marker),
                "async-profiler 栈展开失败标记",
            );
        }
    }
    // 2. 显式 inline marker：§8.5-5「Inline Frame 与物理栈帧能区分」的正例入口
    if text.starts_with("inline.") {
        return cls(
            FrameType::MethodFrame,
            FrameOrigin::Jvm,
            FrameProvenance::RecoveredInlineFrame,
            SymbolizationStatus::Resolved,
            Some("inline."),
            "显式 inline. marker：内联帧，非物理栈帧",
        );
    }
    // 3. 显式 native / 内核 marker
    if text.starts_with("native.") {
        return cls(
            FrameType::NativeFrame,
            FrameOrigin::Native,
            FrameProvenance::ObservedMachineFrame,
            SymbolizationStatus::Resolved,
            Some("native."),
            "显式 native. marker：原生符号",
        );
    }
    if text.starts_with("kernel.") || text.starts_with("[kernel") || text.starts_with("vmlinux") {
        return cls(
            FrameType::KernelFrame,
            FrameOrigin::Kernel,
            FrameProvenance::ObservedMachineFrame,
            SymbolizationStatus::Resolved,
            Some("kernel"),
            "内核符号形态：KernelFrame",
        );
    }
    // 4. JVM 桩帧
    if JVM_INTERNAL.iter().any(|p| text.starts_with(p)) {
        return cls(
            FrameType::JvmInternalFrame,
            FrameOrigin::Jvm,
            FrameProvenance::ObservedMachineFrame,
            SymbolizationStatus::Resolved,
            Some("jvm-internal"),
            "JVM 解释器/编译器桩帧（官方保留名）",
        );
    }
    // 5. JNI 符号（`Java_` 前缀是 JNI 导出命名规则，属可定位 native 证据）
    if text.starts_with("Java_") {
        return cls(
            FrameType::NativeFrame,
            FrameOrigin::Native,
            FrameProvenance::ObservedMachineFrame,
            SymbolizationStatus::Resolved,
            Some("Java_"),
            "JNI 导出符号命名规则：native 帧",
        );
    }
    // 6. JVM 内部类描述符形态 `com/foo/Bar.method` → Java（仍无 descriptor）
    if text.contains('/') {
        return cls(
            FrameType::MethodFrame,
            FrameOrigin::Jvm,
            FrameProvenance::InferredFrame,
            SymbolizationStatus::Resolved,
            None,
            "含 `/` 的内部类形态：Java 帧（无 descriptor，身份不采纳）",
        );
    }
    // 7. C++ 形态（`::` 或带括号参数表）→ native
    if text.contains("::") || (text.contains('(') && text.contains(')')) {
        return cls(
            FrameType::NativeFrame,
            FrameOrigin::Native,
            FrameProvenance::ObservedMachineFrame,
            SymbolizationStatus::Resolved,
            Some("cpp-signature"),
            "C++ 签名形态：native 帧",
        );
    }
    // 8. 点分且存在「小写包名 + 大写类名」段 → Java 命名习惯（纯启发）
    if looks_like_java_fqn(text) {
        return cls(
            FrameType::MethodFrame,
            FrameOrigin::Jvm,
            FrameProvenance::InferredFrame,
            SymbolizationStatus::Resolved,
            None,
            "点分 FQN 命名习惯：推断 Java 帧（Inferred，不得当直接采集）",
        );
    }
    // 9. 兜底：形态不可判
    cls(
        FrameType::UnknownFrame,
        FrameOrigin::Unknown,
        FrameProvenance::Unknown,
        SymbolizationStatus::Partial,
        None,
        "文本形态给不出帧类型证据",
    )
}

/// `a.b.C.method` / `java.util.Map.get` 形态：至少两段、首段小写、中间存在大写段。
fn looks_like_java_fqn(s: &str) -> bool {
    let segs: Vec<&str> = s.split('.').collect();
    if segs.len() < 2 {
        return false;
    }
    let head_ok = segs[0].starts_with(|c: char| c.is_ascii_lowercase() || c == '_');
    let has_class = segs[..segs.len() - 1]
        .iter()
        .any(|x| x.starts_with(|c: char| c.is_ascii_uppercase()));
    head_ok && has_class
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Sample {
        let o = parse(text, "t", &CollapsedOptions::default());
        assert_eq!(o.samples.len(), 1, "defects={:?}", o.defects);
        o.samples.into_iter().next().unwrap()
    }

    fn kinds(s: &Sample) -> Vec<FrameType> {
        s.stack.frames.iter().map(|f| f.frame_type).collect()
    }

    #[test]
    fn parses_chain_and_weight() {
        let s = one("main;a;b;leaf 10");
        assert_eq!(s.stack.frames.len(), 4);
        assert_eq!(s.weight.value, 10.0);
        assert_eq!(s.stack.frame_count, 4);
        // 顺序 root → leaf
        assert_eq!(s.stack.frames[0].symbol_name.as_deref(), Some("main"));
        assert_eq!(s.stack.leaf().unwrap().symbol_name.as_deref(), Some("leaf"));
        // 文本里没有单位声明
        assert!(s.weight.unit_inferred);
        assert_eq!(s.weight.raw, "10");
    }

    #[test]
    fn frames_may_contain_spaces_but_weight_is_last_column() {
        let s = one("main;std::vector<int, std::allocator<int> >::push_back 3");
        assert_eq!(s.weight.value, 3.0);
        assert_eq!(s.stack.frames.len(), 2);
        assert_eq!(s.stack.frames[1].frame_type, FrameType::NativeFrame);
    }

    #[test]
    fn markers_beat_naming_heuristics() {
        let s = one("main;jni;native.Java_java_lang_System_arraycopy 4");
        assert_eq!(
            kinds(&s),
            vec![
                FrameType::UnknownFrame,
                FrameType::UnknownFrame,
                FrameType::NativeFrame
            ]
        );
        // `main` / `jni` 既不是 FQN 也不是 marker → 形态不可判，身份不采纳
        assert!(!s.stack.frames[0].identity_is_admissible());
    }

    #[test]
    fn inline_marker_is_distinguishable_from_physical_frames() {
        // 父帧写成完整 FQN：它同样是 MethodFrame，但 provenance 是 InferredFrame，
        // 与 inline. marker 的 RecoveredInlineFrame 分属两档（`main`/`jni` 这类裸
        // 标识符形态不可判，另见 markers_beat_naming_heuristics）。
        let s =
            one("java.util.HashMap.put;java.util.HashMap.get;inline.java.util.HashMap.getNode 6");
        let leaf = s.stack.leaf().unwrap();
        assert_eq!(leaf.frame_type, FrameType::MethodFrame);
        assert_eq!(leaf.inline_status, FrameProvenance::RecoveredInlineFrame);
        assert!(!leaf.is_direct_observation());
        let parent = &s.stack.frames[1];
        assert_eq!(parent.frame_type, FrameType::MethodFrame);
        assert_eq!(parent.inline_status, FrameProvenance::InferredFrame);
        // 同一栈内两档 provenance 必须同时存在且不相等，否则 §8.5-5 无从区分
        assert_ne!(leaf.inline_status, parent.inline_status);
    }

    #[test]
    fn java_fqn_is_inferred_not_observed() {
        let s = one("java.util.HashMap.get;java.util.HashMap.putVal 7");
        for f in &s.stack.frames {
            assert_eq!(f.frame_type, FrameType::MethodFrame);
            assert_eq!(f.inline_status, FrameProvenance::InferredFrame);
            assert!(!f.is_direct_observation());
            // 没有 descriptor：重载会被误并，故身份不可采纳
            assert!(!f.identity_is_admissible());
        }
    }

    #[test]
    fn unwalkable_marker_marks_stack_failed_and_keeps_text() {
        let s = one("main;[unknown];leaf 1");
        assert_eq!(s.stack.stack_status, StackStatus::UnwindFailed);
        assert!(s.stack.truncation_reason.is_some());
        assert!(s.stack.counts_are_consistent());
        // §18.4-4：符号解析失败不得丢掉原始文本
        assert_eq!(s.stack.frames[1].symbol_name.as_deref(), Some("[unknown]"));
        assert!(s.stack.frames[1].symbolization_is_lossless());
    }

    #[test]
    fn missing_weight_is_a_defect_not_a_silent_zero() {
        let o = parse("main;a;b\n", "t", &CollapsedOptions::default());
        assert!(o.samples.is_empty());
        assert_eq!(o.defects.len(), 1);
        assert_eq!(o.defects[0].kind, DefectKind::MissingWeight);
        assert_eq!(o.defects[0].line, 1);
    }

    #[test]
    fn non_numeric_negative_and_overflow_weights_are_rejected() {
        for (line, kind) in [
            ("main;a abc", DefectKind::NonNumericWeight),
            ("main;a -3", DefectKind::NegativeWeight),
            ("main;a 1e999", DefectKind::WeightOverflow),
        ] {
            let o = parse(line, "t", &CollapsedOptions::default());
            assert!(o.samples.is_empty(), "{line} 不该产出样本");
            assert_eq!(o.defects[0].kind, kind, "{line}");
        }
    }

    #[test]
    fn fractional_weight_is_preserved_not_truncated() {
        // 强行取整会让 Self/Total 与源数据对不上账，必须留住小数
        let o = parse(
            "main;a 12.5\nmain;b 12.5\n",
            "t",
            &CollapsedOptions::default(),
        );
        assert_eq!(o.samples.len(), 2);
        assert_eq!(o.weight_total, 25.0);
        assert_eq!(o.fractional_weight_rows, 2);
    }

    #[test]
    fn zero_weight_rows_are_kept_and_counted() {
        let o = parse("main;a 0\nmain;b 5\n", "t", &CollapsedOptions::default());
        assert_eq!(o.samples.len(), 2, "零权重是合法数据，只是宽度为 0");
        assert_eq!(o.zero_weight_rows, 1);
    }

    #[test]
    fn empty_frame_segment_breaks_the_chain_and_is_reported() {
        let o = parse("main;;leaf 3\n", "t", &CollapsedOptions::default());
        assert!(o.samples.is_empty());
        assert_eq!(o.defects[0].kind, DefectKind::EmptyFrame);
    }

    #[test]
    fn bare_weight_without_frames_is_a_stack_gap_not_missing_weight() {
        let o = parse(" 9\n", "t", &CollapsedOptions::default());
        assert!(o.samples.is_empty());
        assert_eq!(o.defects[0].kind, DefectKind::EmptyFrame);
        assert!(o.accounts_for_every_line());
    }

    #[test]
    fn every_line_is_accounted_for() {
        let text = "main;a 1\n\nno weight here\nmain;b\nmain;c 2\n";
        let o = parse(text, "t", &CollapsedOptions::default());
        assert!(
            o.accounts_for_every_line(),
            "parsed={} defects={} blank={} total={}",
            o.lines_parsed,
            o.defects.len(),
            o.blank_lines,
            o.lines_total
        );
        assert_eq!(o.lines_total, 5, "末尾换行不算一行");
        assert_eq!(o.blank_lines, 1);
        assert_eq!(o.lines_parsed, 2);
    }

    #[test]
    fn thread_prefix_is_detected_and_marked_mapped() {
        let text = "pool-1-thread-1;a;b 3\npool-2-thread-1;a;c 4\n";
        let o = parse(text, "t", &CollapsedOptions::default());
        assert!(o.thread_per_line, "应识别出 -t 形态");
        assert_eq!(o.samples.len(), 2);
        assert_eq!(o.distinct_threads, 2);
        for s in &o.samples {
            // 线程名是从帧链借来的，只配 Mapped，不配 Direct
            assert_eq!(s.thread.attribution, ThreadAttribution::Mapped);
            assert!(!s.thread.attribution.qualifies_for_thread_conclusion());
            assert!(s.thread.id.is_none());
        }
        assert_eq!(o.samples[0].stack.frames.len(), 2, "线程段不得混进帧链");
    }

    #[test]
    fn thread_prefix_detection_does_not_fire_on_class_names() {
        // 首段都是 FQN → 不得误判成 -t
        let text = "java.util.HashMap.get;a 3\njava.io.FileInputStream.read;b 4\n";
        let o = parse(text, "t", &CollapsedOptions::default());
        assert!(!o.thread_per_line);
        assert_eq!(o.samples[0].stack.frames.len(), 2);
    }

    #[test]
    fn timestamp_prefix_is_parsed_into_epoch_nanos() {
        let text = "1701234567.5:main;a 3\n1701234567.75:main;b 4\n";
        let o = parse(text, "t", &CollapsedOptions::default());
        assert!(o.timestamp_per_line);
        assert_eq!(o.samples.len(), 2);
        assert_eq!(o.samples[0].timestamp_ns, Some(1_701_234_567_500_000_000));
        assert_eq!(
            o.samples[0].stack.frames[0].symbol_name.as_deref(),
            Some("main")
        );
    }

    #[test]
    fn depth_limit_degrades_the_line_instead_of_truncating_silently() {
        let o = parse(
            "a;b;c;d 1\n",
            "t",
            &CollapsedOptions {
                max_depth: Some(2),
                ..Default::default()
            },
        );
        assert!(o.samples.is_empty());
        assert_eq!(o.defects[0].kind, DefectKind::DepthExceeded);
    }

    #[test]
    fn interval_and_sample_type_are_explicitly_absent() {
        let o = parse("main;a 1\n", "t", &CollapsedOptions::default());
        assert_eq!(o.interval.period_ns, None);
        assert_eq!(o.interval.kind, IntervalKind::Unknown);
        assert!(o.absent_facet_reason().contains("没有事件类型"));
    }

    #[test]
    fn declared_units_flow_into_every_weight() {
        let opts = CollapsedOptions {
            profile_type: ProfileType::WallClockSampling,
            unit: WeightUnit::Millisecond,
            semantics: WeightSemantics::SampleCount,
            ..Default::default()
        };
        let o = parse("io-1;handle;read 120\n", "wall", &opts);
        assert_eq!(o.samples[0].weight.unit, WeightUnit::Millisecond);
        assert_eq!(o.samples[0].recording_id, "wall#1");
        // CPU 与 wall 两份文件的权重不可相加（§8.5-4 的入口判据）
        let cpu = parse("main;a 120\n", "cpu", &CollapsedOptions::default());
        assert!(!cpu.samples[0].weight.summable_with(&o.samples[0].weight));
    }

    #[test]
    fn tallies_distinguish_inferred_from_marker_frames() {
        let o = parse(
            "main;a;inline.x.Y_get;native.z 4\ncom.acme.Svc.run;x 1\n",
            "t",
            &CollapsedOptions::default(),
        );
        assert_eq!(o.marker_hits.get("inline.").copied(), Some(1));
        assert_eq!(o.marker_hits.get("native.").copied(), Some(1));
        assert!(o.provenance_tally.contains_key("InferredFrame"));
        assert!(o.kind_tally.contains_key("MethodFrame"));
        assert_eq!(o.marker_frame_count(), 2);
        assert_eq!(o.depth_max, 4);
        assert_eq!(o.depth_min, 2);
    }
}
