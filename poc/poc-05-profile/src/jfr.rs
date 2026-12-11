//! **JFR `jdk.ExecutionSample` 臂**（§8.2 输入来源第 2 项）——真实 JDK 21 产物到
//! 统一 Profile 模型的映射。
//!
//! ## 这一臂存在的理由
//!
//! collapsed 文本给不出 §8.3 的 Session / Recording / Sample Type / Sampling
//! Interval / Thread(身份) 五个面。JFR 是本机**唯一可得的真实采集器产物**
//! （`tests/fixtures/jfr/GD-S02-*/recording.jfr`，meta.yaml 标 VERIFIED），
//! 所以这五个面必须由这一臂拿出实证，否则 POC-05 只能证「格式解析」而不能证
//! 「采集语义」。
//!
//! ## 语义判定为什么看 `state` 而不是看事件名
//!
//! §8.4 明令「不能只根据字段名称判断其含义」。`jdk.ExecutionSample` 这个名字
//! 在 JDK 里被 CPU 采样与 wall 采样共用（取决于 `jdk.CPULoad` / 配置模板），
//! 单靠事件名判 CPU 就是文档级的错。本模块的判据是**观测证据**：
//!
//! - `state` 直方图全为运行态（`JVM_RUNNING` / `RUNNABLE`）→ CPU 采样；
//! - `state` 出现 `BLOCKED` / `WAITING` / `TIMED_WAITING` → 该录制实际是 wall；
//! - `jdk.ActiveSetting` 里出现 period 声明 → 采样间隔的 `Configured` 口径。
//!
//! 判定结果连同**证据原文**一起进 [`super::model::Recording::profile_type_evidence`]，
//! 读者能复核，而不是只看到一个结论。

use std::collections::BTreeMap;
use std::path::Path;

use poc_03_jfr::decode::{decode_file, DecodeOptions};
use poc_03_jfr::event::Event;

use crate::model::{
    Frame, FrameOrigin, FrameProvenance, FrameType, IntervalKind, ProfileType, Sample,
    SampleWeight, SamplingInterval, Stack, StackOrigin, StackStatus, SymbolizationStatus,
    ThreadAttribution, ThreadRef, WeightOrigin, WeightSemantics, WeightUnit,
};

/// JFR 臂的观测结果。
#[derive(Debug, Clone, Default)]
pub struct JfrArm {
    pub file: String,
    /// 全文件事件数与 `jdk.ExecutionSample` 数（§8.3 第 3 项的基数）。
    pub events_total: u64,
    pub execution_samples: u64,
    pub samples: Vec<Sample>,
    /// 采样间隔（Configured 优先，Actual 由时间戳实测）。
    pub interval: SamplingInterval,
    /// `jdk.ActiveSetting` / `jdk.ActiveRecording` 的设置原文：
    /// （设置名, 值, 所属事件类）。第三条为 `None` 表示**归属不可知**——此时
    /// 不得把该值当作采样周期声明（见 `build_interval` 的说明）。
    pub settings: Vec<(String, String, Option<String>)>,
    /// `state` 值分布——语义判定的核心证据。
    pub state_histogram: BTreeMap<String, u64>,
    pub truncated_stacks: u64,
    pub stacks_absent: u64,
    pub frames_total: u64,
    /// 带 descriptor 的帧数（决定身份可否采纳）。
    pub frames_with_descriptor: u64,
    pub frames_unresolved: u64,
    pub depth_max: usize,
    pub distinct_threads: usize,
    /// 事件类型 → 出现次数（用于说明「本文件里到底有什么」）。
    pub event_names: BTreeMap<String, u64>,
    /// 解码完整性证据（POC-03 已验证的自洽率，这里只引用不重证）。
    pub size_self_consistency: f64,
    pub unsupported_events: u64,
    pub issues: Vec<String>,
    /// 实测字段形（事件类型 → 首个事件的「字段名:值类型」清单，按声明序）。
    /// §8.4 禁止「按字段名判含义」，但**记录字段名本身**是可复核证据的一部分：
    /// 它能证明本臂的取值来自哪些字段，而不是凭空构造。
    pub field_probe: Vec<(String, Vec<String>)>,
}

/// 解析一个 `.jfr` 文件并抽出 ExecutionSample 族。
pub fn load(path: &Path) -> Result<JfrArm, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取失败：{e}"))?;
    let decoded = decode_file(&bytes, &DecodeOptions::default()).map_err(|e| e.to_string())?;

    let mut arm = JfrArm {
        file: path.display().to_string(),
        events_total: decoded.stats.total,
        size_self_consistency: decoded.size_self_consistency(),
        unsupported_events: decoded.stats.unsupported_total(),
        event_names: decoded.event_names.clone(),
        ..Default::default()
    };

    // 字段实形取证：报告里能反查到「这一臂到底给了哪些字段」
    for want in [
        EXEC_SAMPLE,
        "jdk.ActiveSetting",
        "jdk.ActiveRecording",
        "jdk.CPULoad",
    ] {
        if let Some(e) = decoded.events.iter().find(|e| e.type_name == want) {
            arm.field_probe.push((
                want.to_string(),
                e.values
                    .iter()
                    .map(|(k, v)| format!("{k}:{}", poc_03_jfr::value::Value::kind(v)))
                    .collect(),
            ));
        }
    }

    // 先扫配置类事件：它们是「这份录制到底是什么采样」的声明级证据。
    // 实测 GD-S02：`jdk.ActiveSetting` 的字段是 `eventThread/stackTrace/id/name/value`，
    // 其中 `name` 只是**设置短名**（`period`、`enabled`、`threshold`…），所属事件类
    // 在 `id` 指向的 `jdk.types.ActiveSettingDescriptor` 里；POC-03 把 `id` 解成 `long`
    // （不解析常量池引用），所以本臂拿不到归属，必须记 `None` 而不是猜一个。
    for e in &decoded.events {
        if e.type_name != "jdk.ActiveSetting" && e.type_name != "jdk.ActiveRecording" {
            continue;
        }
        let name = e
            .get("name")
            .and_then(poc_03_jfr::value::Value::as_str)
            .unwrap_or("");
        let value = match e.get("value").and_then(poc_03_jfr::value::Value::as_str) {
            Some(v) => v,
            None => continue,
        };
        // 只有设置名本身就是全限定形态（`jdk.ExecutionSample#period`）才能确定归属。
        let owner = name
            .split_once('#')
            .filter(|(_, leaf)| !leaf.is_empty())
            .map(|(ev, _)| ev.to_string());
        arm.settings
            .push((name.to_string(), value.to_string(), owner));
    }

    let mut per_thread_ts: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut thread_names: BTreeMap<String, ()> = BTreeMap::new();

    for e in decoded.events.iter().filter(|e| e.type_name == EXEC_SAMPLE) {
        arm.execution_samples += 1;
        let frames = e.frames();
        let state = e
            .get("state")
            .and_then(poc_03_jfr::value::Value::as_str)
            .unwrap_or("")
            .to_string();
        *arm.state_histogram.entry(state.clone()).or_insert(0) += 1;

        let stack = to_stack(
            e,
            &frames,
            &mut arm.frames_total,
            &mut arm.frames_with_descriptor,
            &mut arm.frames_unresolved,
        );
        if stack.frames.is_empty() {
            arm.stacks_absent += 1;
        }
        if matches!(stack.stack_status, StackStatus::Truncated) {
            arm.truncated_stacks += 1;
        }
        arm.depth_max = arm.depth_max.max(stack.frames.len());

        // `jdk.ExecutionSample` 的线程字段叫 `sampledThread`，而 POC-03 的
        // `Event::thread_struct()` 只认 eventThread/thread/newThread/parentThread——
        // 直接调它会全线返回 None（本 PoC 首轮实测撞上的坑）。
        let th = thread_of(e);
        let at = |k: &str| th.and_then(|t| t.get(k));
        let java_name = at("javaName")
            .and_then(poc_03_jfr::value::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let os_name = at("osName")
            .and_then(poc_03_jfr::value::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(n) = java_name.as_ref().or(os_name.as_ref()) {
            thread_names.insert(n.to_string(), ());
        }
        let tid = at("osThreadId")
            .and_then(poc_03_jfr::value::Value::as_i64)
            .or_else(|| at("javaThreadId").and_then(poc_03_jfr::value::Value::as_i64));
        let virtual_flag = at("virtual").and_then(poc_03_jfr::value::Value::as_bool);
        if let Some(id) = tid {
            per_thread_ts.entry(id).or_default().push(e.start_nanos);
        }
        // 归属方式必须跟实际拿到的证据走：只有拿到线程 id（或至少线程名）才配
        // Direct；什么都没拿到还写 Direct，就是在为「线程级结论」伪造资格。
        let attribution = if tid.is_some() || java_name.is_some() || os_name.is_some() {
            ThreadAttribution::Direct
        } else {
            ThreadAttribution::Unattributed
        };
        // JFR 事件不给 weight：**一条事件就是一个样本**。权重的单位（Count）与
        // 语义（SampleCount）由事件类型定义决定，属声明级映射，故 unit_inferred=false。
        arm.samples.push(Sample {
            sample_id: format!("{}#{}", arm.file, e.position),
            recording_id: format!("jfr#{}", arm.file),
            thread: ThreadRef {
                id: tid,
                java_name,
                os_name,
                virtual_flag,
                attribution,
            },
            stack,
            weight: SampleWeight {
                value: 1.0,
                unit: WeightUnit::Count,
                semantics: WeightSemantics::SampleCount,
                origin: WeightOrigin::Raw,
                raw: "<1 event = 1 sample>".to_string(),
                unit_inferred: false,
            },
            timestamp_ns: Some(e.start_nanos),
            raw_type: e.type_name.clone(),
            raw_state: Some(state),
        });
    }

    arm.distinct_threads = thread_names.len();
    if arm.execution_samples > 0 && arm.distinct_threads == 0 && per_thread_ts.is_empty() {
        arm.issues.push(
            "本文件的 jdk.ExecutionSample 未给出可用线程身份（sampledThread 解不成结构）：\
             Thread 面降为 Unattributed，逐线程实测周期不可得"
                .to_string(),
        );
    }
    arm.interval = build_interval(&arm, &mut per_thread_ts);
    // 归属不明的 period 声明必须变成书面结论，而不是默默丢弃（§8.5-2 可回溯）。
    // 实测本文件有 60+ 条 ActiveSetting，逐条写进一句话会让报告不可读，故按
    // 「取值×次数」聚合后只列前几项（排序键固定，保证跨轮可复现）。
    let mut homeless: BTreeMap<String, u64> = BTreeMap::new();
    for (n, v, o) in &arm.settings {
        let h = n.to_ascii_lowercase();
        if o.is_none() && (h.contains("period") || h.contains("interval")) {
            *homeless.entry(format!("{n}={v}")).or_insert(0) += 1;
        }
    }
    if !homeless.is_empty() {
        let kinds = homeless.len();
        let total_n: u64 = homeless.values().sum();
        let mut top: Vec<(String, u64)> = homeless.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let shown: Vec<String> = top
            .iter()
            .take(6)
            .map(|(k, c)| format!("{k}×{c}"))
            .collect();
        arm.issues.push(format!(
            "采样周期声明不可归属（共 {total_n} 条、{kinds} 种取值）：{}……。`jdk.ActiveSetting.name` 只给短名（`period` 同时属于多个事件类），所属事件类需解析 `id`→ActiveSettingDescriptor（POC-03 把 id 解成 long、未支持），故本臂取 {:?} 口径 {:?}ns 而非 Configured",
            shown.join(", "),
            arm.interval.kind,
            arm.interval.period_ns
        ));
    }
    if arm.execution_samples == 0 {
        arm.issues.push(
            "本文件没有 jdk.ExecutionSample：说明录制模板未开 CPU 采样，不能作为 POC-05 的实证输入"
                .to_string(),
        );
    }
    Ok(arm)
}

/// JFR 里 CPU/wall 采样共用事件名，故判定必须走 state 证据。
pub const EXEC_SAMPLE: &str = "jdk.ExecutionSample";

/// 取本事件的线程结构。`jdk.ExecutionSample` 用 `sampledThread`，其它事件类
/// 用 POC-03 认识的四个名字；两边都试，取第一个能解成结构的。
fn thread_of(e: &Event) -> Option<&poc_03_jfr::value::StructValue> {
    [
        "sampledThread",
        "eventThread",
        "thread",
        "newThread",
        "parentThread",
    ]
    .iter()
    .find_map(|k| e.struct_of(k))
}

/// 归一化 `jdk.ThreadState` 取值：实测 GD-S02 给出的是 `STATE_RUNNABLE` 这种
/// 带前缀形态，而 HotSpot 内部叫 `RUNNABLE`——不剥前缀则词表全不命中，
/// 进而把「一个态都不认得」误判成「全非运行态 → Off-CPU」。
fn normalize_state(s: &str) -> String {
    let t = s.trim().to_ascii_uppercase();
    t.strip_prefix("STATE_").unwrap_or(&t).to_string()
}

/// 运行态取值集合（已剥 `STATE_` 前缀的 HotSpot `JavaThread` 对外字符串）。
const RUNNING_STATES: [&str; 3] = ["JVM_RUNNING", "RUNNABLE", "AT_NATIVE"];

/// 非运行态取值集合——出现它们就说明这份录制不是纯 CPU 采样。
const NON_RUNNING_STATES: [&str; 8] = [
    "BLOCKED",
    "WAITING",
    "TIMED_WAITING",
    "PARKED",
    "SLEEPING",
    "AT_SAFEPOINT",
    "NEW",
    "TERMINATED",
];

/// 按 §8.4 的证据判定 Profile 类型。返回（类型，依据，置信来源）。
pub fn classify_profile_type(arm: &JfrArm) -> (ProfileType, Vec<String>) {
    let mut evidence: Vec<String> = Vec::new();
    let total: u64 = arm.state_histogram.values().sum();
    if total == 0 {
        evidence.push("state 字段无任何取值：无法据事件类型名之外的证据判定".to_string());
        return (ProfileType::Unknown, evidence);
    }
    for (state, n) in &arm.state_histogram {
        evidence.push(format!(
            "state={state} 出现 {n} 次（占 {:.1}%）",
            *n as f64 * 100.0 / total as f64
        ));
    }
    let hits = |list: &[&str]| -> u64 {
        arm.state_histogram
            .iter()
            .filter(|(s, _)| list.iter().any(|x| &normalize_state(s) == x))
            .map(|(_, n)| n)
            .sum()
    };
    let non_running = hits(&NON_RUNNING_STATES);
    let running = hits(&RUNNING_STATES);
    // 两边都不命中 = 取值不在已知词表里。把它单独计数而不是当作「非运行态」，
    // 否则一个全新的 JDK 态就会把 CPU 录制误判成 Off-CPU。
    let unrecognized = total.saturating_sub(running + non_running);
    evidence.push(format!(
        "运行态合计 {running}，非运行态合计 {non_running}，词表外取值合计 {unrecognized}"
    ));

    let t = if unrecognized == total {
        // 一个态都认不出来：只能报「语义未判定」，不得把「不认识」当「非运行」。
        evidence.push("state 取值全部不在已知词表内，无判据可用".to_string());
        ProfileType::Unknown
    } else if non_running == 0 && running > 0 {
        // 无任何非运行态证据 ⇒ CPU；词表外取值只降低置信，不改写结论
        ProfileType::CpuSampling
    } else if running == 0 && non_running > 0 {
        ProfileType::OffCpuProfiling
    } else if running > 0 && non_running > 0 {
        // 混有阻塞/等待：这是 wall-clock 语义（CPU 采样不会给出非运行态样本）
        ProfileType::WallClockSampling
    } else {
        ProfileType::Unknown
    };
    (t, evidence)
}

/// 采样间隔：声明值取自 `jdk.ActiveSetting`，实测值取自每线程相邻样本时间差中位数。
fn build_interval(arm: &JfrArm, per_thread_ts: &mut BTreeMap<i64, Vec<i64>>) -> SamplingInterval {
    // 1. 实测：逐线程排序后取相邻差，避免把「不同线程交错」当成周期
    let mut deltas: Vec<u64> = Vec::new();
    for ts in per_thread_ts.values_mut() {
        ts.sort_unstable();
        for w in ts.windows(2) {
            let d = w[1] - w[0];
            if d > 0 {
                deltas.push(d as u64);
            }
        }
    }
    let observed = median(&deltas);

    // 2. 声明：只认**能确定归属于 `jdk.ExecutionSample`** 的 period/interval 设置。
    //    归属不明的短名（如 `period=1000 ms`）不足以支撑「采集器声明了周期」：
    //    `jdk.CPULoad` 与 `jdk.ExecutionSample` 都有周期类设置，拿错就是伪造声明，
    //    故此时退回实测口径（Actual）。
    let declared = arm
        .settings
        .iter()
        .filter(|(n, _, owner)| {
            let hay = n.to_ascii_lowercase();
            owner
                .as_deref()
                .is_some_and(|o| o.eq_ignore_ascii_case("jdk.ExecutionSample"))
                && (hay.contains("period") || hay.contains("interval"))
        })
        .find_map(|(n, v, owner)| {
            parse_duration_ns(v).map(|ns| {
                (
                    ns,
                    format!("{}/period", owner.clone().unwrap_or_default()),
                    n.clone(),
                )
            })
        });

    let kind = if declared.is_some() {
        IntervalKind::Configured
    } else if observed.is_some() {
        IntervalKind::Actual
    } else {
        IntervalKind::Unknown
    };
    SamplingInterval {
        kind,
        period_ns: declared.clone().map(|(ns, _, _)| ns).or(observed),
        evidence: match &declared {
            Some((_, k, n)) => Some(format!("{k}#{n} 原文声明")),
            None => observed.map(|_| "逐线程相邻样本时间差中位数实测".to_string()),
        },
        observed_median_ns: observed,
        observed_pairs: deltas.len(),
    }
}

fn median(v: &[u64]) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    Some(s[s.len() / 2])
}

/// 把 `10 ms` / `20M` / `1 s` 这类 JFR 设置原文换算成纳秒；不认的形态返回 None
/// （宁可不给值也不猜单位）。
pub fn parse_duration_ns(raw: &str) -> Option<u64> {
    let t = raw.trim().to_ascii_lowercase().replace(',', ".");
    let (num, mul) = t
        .strip_suffix("ns")
        .map(|v| (v, 1u64))
        .or_else(|| t.strip_suffix("us").map(|v| (v, 1_000)))
        .or_else(|| t.strip_suffix("ms").map(|v| (v, 1_000_000)))
        .or_else(|| t.strip_suffix('s').map(|v| (v, 1_000_000_000)))
        .or_else(|| t.strip_suffix('m').map(|v| (v, 60_000_000_000)))?;
    num.trim()
        .parse::<f64>()
        .ok()
        .filter(|f| *f > 0.0)
        .map(|f| (f * mul as f64).round() as u64)
}

/// `jdk.types.Frame` → 统一模型帧。
fn map_frame(idx: usize, f: &poc_03_jfr::event::Frame) -> (Frame, bool /* has_descriptor */) {
    let has_descriptor = !f.descriptor.is_empty();
    let unresolved = f.unresolved || f.malformed;
    (
        Frame {
            frame_index: idx as u32,
            frame_type: if unresolved && f.class.is_empty() && f.method.is_empty() {
                FrameType::UnknownFrame
            } else {
                FrameType::MethodFrame
            },
            frame_origin: FrameOrigin::Jvm,
            // JFR 的 `jdk.types.Frame` 没有内联标记字段：本臂只能给「机器栈上观测到的
            // 帧」这一档，`RecoveredInlineFrame` 永不出现（有测试锁住）。把它伪装成
            // 能区分内联，就是拿假证据过 §8.5-5。
            inline_status: FrameProvenance::ObservedMachineFrame,
            symbolization_status: if unresolved {
                SymbolizationStatus::Failed
            } else {
                SymbolizationStatus::Resolved
            },
            symbol_name: Some(if f.class.is_empty() {
                f.method.clone()
            } else {
                format!("{}.{}", f.class, f.method)
            }),
            // 有 descriptor 才构成可采纳身份（§18.1-5：类名+方法名不足以区分重载）
            method_reference: has_descriptor
                .then(|| format!("{}#{}{}", f.class, f.method, f.descriptor))
                .or_else(|| {
                    (!f.file.is_empty()).then(|| format!("{}#{}@{}", f.class, f.method, f.file))
                }),
            instruction_pointer: None,
            evidence: format!("JFR jdk.types.Frame line={}", f.line),
        },
        has_descriptor,
    )
}

/// `stackTrace` → [`Stack`]。帧序在 JFR 里是 **leaf → root**，与 collapsed 相反，
/// 这一处翻转是「多来源一契约」最容易做错的地方，故显式 reverse 并有断言。
fn to_stack(
    e: &Event,
    frames: &[poc_03_jfr::event::Frame],
    frames_total: &mut u64,
    frames_with_descriptor: &mut u64,
    frames_unresolved: &mut u64,
) -> Stack {
    let truncated = e.stack_trace_truncated().unwrap_or(false);
    let declared = frames.len() as u32;
    let mut out = Vec::with_capacity(frames.len());
    for (i, f) in frames.iter().rev().enumerate() {
        let (frame, hd) = map_frame(i, f);
        *frames_total += 1;
        if hd {
            *frames_with_descriptor += 1;
        }
        if frame.symbolization_status == SymbolizationStatus::Failed {
            *frames_unresolved += 1;
        }
        out.push(frame);
    }
    Stack {
        stack_id: format!("jfr:{}", e.position),
        frame_count: declared,
        stack_depth: Some(declared),
        stack_status: if out.is_empty() {
            StackStatus::UnwindFailed
        } else if truncated {
            StackStatus::Truncated
        } else {
            StackStatus::Complete
        },
        truncation_reason: truncated.then(|| "JFR stackTrace.truncated = true".to_string()),
        symbolization_status: if frames_unresolved_hit(frames) {
            SymbolizationStatus::Partial
        } else {
            SymbolizationStatus::Resolved
        },
        origin: StackOrigin::DirectCapture,
        frames: out,
        recording_id: format!("jfr:{}", e.chunk),
    }
}

fn frames_unresolved_hit(frames: &[poc_03_jfr::event::Frame]) -> bool {
    frames.iter().any(|f| f.unresolved || f.malformed)
}

/// §8.5-6：JFR 臂能记录哪些丢样与偏差。
pub fn loss_of(arm: &JfrArm) -> crate::model::SamplingLoss {
    crate::model::SamplingLoss {
        // JFR 不报告「丢了几个样本」，只报告栈被截断/为空——这是采集器能力边界，
        // 必须写 None 而不是写 0（写 0 等于谎称「无丢样」）。
        lost_count: None,
        lost_ratio: None,
        reason: Some("JFR 不提供样本级丢样计数；可观测的偏差只有 truncated 栈与空栈".to_string()),
        estimable: Some(true),
        estimation_method: Some("以 truncated 栈数 / 空栈数 折算栈完整性损失".to_string()),
        truncated_stacks: arm.truncated_stacks,
        // 「无法走栈的帧」在本臂只能由未解析帧代表（`unresolved`/`malformed`）；
        // 拿空栈数充当会把「栈缺失」与「栈内某帧不可解析」混为一谈。
        unwalkable_frames: arm.frames_unresolved,
        dropped_lines: arm.frames_total - arm.frames_with_descriptor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm_with(states: &[(&str, u64)]) -> JfrArm {
        let mut a = JfrArm::default();
        for (s, n) in states {
            a.state_histogram.insert((*s).to_string(), *n);
        }
        a
    }

    #[test]
    fn all_running_states_mean_cpu_sampling() {
        let (t, ev) = classify_profile_type(&arm_with(&[("JVM_RUNNING", 100)]));
        assert_eq!(t, ProfileType::CpuSampling);
        assert!(ev.iter().any(|e| e.contains("state=JVM_RUNNING")));
    }

    #[test]
    fn blocked_states_mean_the_recording_is_not_pure_cpu() {
        // 这是 §8.4「不按字段名判定」的核心负例：事件名一样，state 分布不一样
        let (t, ev) = classify_profile_type(&arm_with(&[("JVM_RUNNING", 60), ("BLOCKED", 40)]));
        assert_eq!(t, ProfileType::WallClockSampling);
        assert!(ev.iter().any(|e| e.contains("非运行态合计 40")));
    }

    #[test]
    fn only_parked_states_mean_off_cpu() {
        let (t, _) = classify_profile_type(&arm_with(&[("PARKED", 9), ("WAITING", 1)]));
        assert_eq!(t, ProfileType::OffCpuProfiling);
    }

    #[test]
    fn no_state_evidence_yields_unknown_not_cpu() {
        let (t, ev) = classify_profile_type(&JfrArm::default());
        assert_eq!(t, ProfileType::Unknown, "无证据时必须显式 Unknown");
        assert_eq!(ev.len(), 1);
    }

    #[test]
    fn duration_parser_refuses_bare_numbers() {
        assert_eq!(parse_duration_ns("10 ms"), Some(10_000_000));
        assert_eq!(parse_duration_ns("1s"), Some(1_000_000_000));
        assert_eq!(parse_duration_ns("500us"), Some(500_000));
        // 裸数字的单位无法从原文判定，返回 None 而不是猜成 ms
        assert_eq!(parse_duration_ns("10"), None);
        assert_eq!(parse_duration_ns("abc"), None);
    }

    #[test]
    fn interval_prefers_declared_and_keeps_observed() {
        let mut a = JfrArm::default();
        a.settings.push((
            "period".into(),
            "10 ms".into(),
            Some("jdk.ExecutionSample".into()),
        ));
        let mut per_thread: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        per_thread.insert(1, vec![0, 9_000_000, 18_000_000]);
        let i = build_interval(&a, &mut per_thread);
        assert_eq!(i.kind, IntervalKind::Configured);
        assert_eq!(i.period_ns, Some(10_000_000));
        assert_eq!(i.observed_median_ns, Some(9_000_000));
        assert!(
            i.declared_differs_from_actual(),
            "声明 10ms 实测 9ms 必须报冲突"
        );
    }

    #[test]
    fn setting_without_owner_is_not_a_declared_period() {
        // 实测形态：GD-S02 的 `name=period, value=1000 ms` 无法确定属于哪个事件类。
        // 把它当采集器声明的采样周期 = 伪造 Configured，必须退回 Actual。
        let mut a = JfrArm::default();
        a.settings.push(("period".into(), "1000 ms".into(), None));
        let mut per: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        per.insert(7, vec![0, 10_000_000, 20_000_000]);
        let i = build_interval(&a, &mut per);
        assert_eq!(i.kind, IntervalKind::Actual);
        assert_eq!(i.period_ns, Some(10_000_000));
        assert_eq!(i.observed_median_ns, Some(10_000_000));
        assert!(!i.declared_differs_from_actual());
    }

    #[test]
    fn real_jfr_state_prefix_still_means_cpu() {
        // GD-S02 实测：`state` 给的是 `STATE_RUNNABLE`（带前缀）而非 `RUNNABLE`。
        // 不剥前缀时它两边都不命中，会被旧逻辑误判成 Off-CPU。
        let (t, ev) = classify_profile_type(&arm_with(&[("STATE_RUNNABLE", 10_371)]));
        assert_eq!(t, ProfileType::CpuSampling);
        assert!(ev.iter().any(|e| e.contains("词表外取值合计 0")));
    }

    #[test]
    fn unknown_state_vocabulary_refuses_to_become_off_cpu() {
        let (t, ev) = classify_profile_type(&arm_with(&[("STATE_SOMETHING_NEW", 10)]));
        // 词表外取值不等于「非运行态」：宁可不判，不成全一个错的结论
        assert_eq!(t, ProfileType::Unknown);
        assert!(ev.iter().any(|e| e.contains("词表外取值合计 10")));
    }

    #[test]
    fn loss_never_claims_zero_when_collector_is_silent() {
        let a = JfrArm {
            execution_samples: 10,
            truncated_stacks: 3,
            frames_total: 20,
            frames_with_descriptor: 12,
            ..Default::default()
        };
        let l = loss_of(&a);
        assert_eq!(l.lost_count, None, "JFR 没报丢样计数，填 0 就是说谎");
        assert!(l.reason.is_some());
        assert_eq!(l.truncated_stacks, 3);
        assert_eq!(l.dropped_lines, 8);
        assert!(l.has_any_evidence());
    }

    #[test]
    fn jfr_frames_never_claim_recovered_inline() {
        let f = poc_03_jfr::event::Frame {
            class: "com.acme.Svc".into(),
            method: "run".into(),
            descriptor: "()V".into(),
            line: 42,
            file: "Svc.java".into(),
            unresolved: false,
            malformed: false,
        };
        let (m, hd) = map_frame(0, &f);
        assert!(hd);
        assert_eq!(m.inline_status, FrameProvenance::ObservedMachineFrame);
        assert!(m.identity_is_admissible(), "有 descriptor 即构成可采纳身份");
        // 无 descriptor 的帧（JFR 常量池缺失时会出现）身份必须不采纳
        let g = poc_03_jfr::event::Frame {
            descriptor: String::new(),
            file: String::new(),
            ..f
        };
        let (m2, _) = map_frame(0, &g);
        assert!(!m2.identity_is_admissible() || m2.method_reference.is_none());
    }

    #[test]
    #[ignore = "取证用：需要真实 GD-S02 夹具，手工 `cargo test -- --ignored --nocapture`"]
    fn probe_real_chains() {
        let root = crate::repo_root();
        let dir = root.join("tests/fixtures/jfr");
        let mut p: Option<std::path::PathBuf> = None;
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().starts_with("GD-S02") {
                let c = e.path().join("raw/recording.jfr");
                if c.is_file() {
                    p = Some(c);
                }
            }
        }
        let a = load(&p.unwrap()).unwrap();
        let mut chains: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
        for s in &a.samples {
            let k: Vec<String> = s
                .stack
                .frames
                .iter()
                .map(|f| f.symbol_name.clone().unwrap_or_default())
                .collect();
            *chains.entry(k.join(";")).or_insert(0) += 1;
        }
        println!("distinct={} total={}", chains.len(), a.samples.len());
        let mut v: Vec<(String, u64)> = chains.into_iter().collect();
        v.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
        for (k, n) in v.iter().take(6) {
            println!("{n}\t{k}");
        }
    }
}
