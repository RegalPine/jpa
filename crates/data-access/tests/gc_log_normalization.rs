//! WP-P3-007 验收用例：GC Log 的「GC 周期 / Pause / Heap Before-After / Collector
//! 归一化」，并与 GD-S03（高频 Young）、GD-S04（Full GC 压力）的 `expected.yaml`
//! **对账到具体数字**（计划 §9 原文要求）。
//!
//! 四条硬纪律决定了本文件的写法：
//!
//! 1. **对账基准来自样本目录，不抄进代码**。`expected.yaml` 的 `lower_bound` 是
//!    采集时就钉死的判定依据（JPA-09-002 §16.3），测试直接读它，样本换版会让
//!    断言立刻变红而不是继续「绿着骗人」。
//! 2. **归一化后的数字必须与文本口径独立交叉**。`text_cycles` 用一套与本仓库
//!    解析器完全无关的排版扫描（只看 `[info][gc ]` 装饰器）重新数一遍周期、
//!    字节与时长，逐 GC ID 与归一化结果对齐——两侧同一口径才算对账，单侧自证
//!    只是把解析器的错误抄进断言。
//! 3. **单位不许猜**。`regions` 与 `UNKNOWN` 单位的堆字段必须**没有** `*_bytes`
//!    属性，而不是有一个 0；这条由 `unit_unknown_usage_never_becomes_zero_bytes`
//!    用合成行钉住（真实样本里 G1 的 `Eden regions: 10->0(10)` 就是这种形态）。
//! 4. **JVM 自己的措辞是唯一的分类依据**。`cycle_type` / `pause_type` /
//!    `execution_mode` 的取值必须落在 JPA-02-005 的枚举里，判不了时落 `UNKNOWN*`
//!    并可计数——静默归入他类会让「这台 JVM 发生了什么回收」变成分析层的臆想。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_data_access::entity_store::gc_log::{
    category_of, cycle_type, cycle_type_of, execution_mode, measurement, normalize, pause_type,
    pause_type_of, planned_gc_categories, GcLogContext, NormalizedGc, DETECTOR, MAPPING_VERSION,
    UNSUPPORTED_CODE,
};
use jpa_data_format::{
    gc_record_type, GcLogParser, MemorySink, MetricPayload, ParseOptions, ParsedPayload,
    ParsedRecord, Parser, ParserInput,
};
use jpa_domain::event::EventCategory;
use jpa_domain::event::{AttributeValue as V, UnifiedEvent};
use jpa_kernel::{DataSourceId, WorkspaceId};

/// 一个场景样本的完整对账基线。
///
/// 数字来自 2026-12-01 采集的 GD-S03 / GD-S04 实测（`verify.sh --index` 已核对），
/// 且每一项都由 `cycle_counts_agree_with_a_direct_text_scan` 与文本侧独立复核一次。
struct Scenario {
    /// 场景编号（写进断言消息，红了要知道是哪个样本变的）
    code: &'static str,
    /// 样本目录名
    dir: &'static str,
    /// `expected.yaml` 里那条 lower_bound 的键名
    bound_key: &'static str,
    /// IR 记录总数（用于「一条都没丢」的闭合断言）
    total_records: u64,
    /// GC 周期数
    cycles: u64,
    young: u64,
    mixed: u64,
    full: u64,
    /// 并发周期（Remark / Cleanup 合并后的措辞）
    concurrent: u64,
    /// 周期级停顿数（`pause_source=CYCLE`）
    cycle_pauses: u64,
    /// 阶段级停顿数（`pause_source=PHASE`）
    phase_pauses: u64,
    /// 最大周期停顿（纳秒）
    max_pause_ns: u64,
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        code: "GD-S03",
        dir: "GD-S03-jdk21-darwin-arm64-young-gc",
        bound_key: "young_gc_count",
        total_records: 41_109,
        cycles: 955,
        young: 955,
        mixed: 0,
        full: 0,
        concurrent: 0,
        cycle_pauses: 955,
        phase_pauses: 4_775,
        max_pause_ns: 19_559_000,
    },
    Scenario {
        code: "GD-S04",
        dir: "GD-S04-jdk21-darwin-arm64-full-gc",
        bound_key: "full_gc_or_pause_count",
        total_records: 92_281,
        cycles: 2_515,
        young: 1_754,
        mixed: 80,
        full: 65,
        concurrent: 616,
        cycle_pauses: 2_515,
        phase_pauses: 9_495,
        max_pause_ns: 28_263_000,
    },
];

/// 仓库根目录。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/data-access 的上两级必须是仓库根")
        .to_path_buf()
}

/// 场景样本的 gc.log 路径。
fn scenario_log(dir: &str) -> PathBuf {
    let path = repo_root().join(format!("tests/fixtures/gclog/{dir}/raw/gc.log"));
    assert!(path.exists(), "缺少场景样本 {}", path.display());
    path
}

/// 解析一份 GC Log 并交回全部 IR 记录。
fn parse_records(path: &Path) -> Vec<ParsedRecord> {
    let parser = GcLogParser::default();
    let mut sink = MemorySink::new();
    parser
        .parse(ParserInput::file(path), ParseOptions::default(), &mut sink)
        .unwrap_or_else(|error| panic!("解析 {} 失败: {error:?}", path.display()));
    sink.records().into_iter().cloned().collect()
}

/// 解析一段合成 GC Log（用于真实样本里不出现的形态）。
fn parse_text(text: &str) -> Vec<ParsedRecord> {
    let parser = GcLogParser::default();
    let mut sink = MemorySink::new();
    parser
        .parse(
            ParserInput::memory(text.to_string()),
            ParseOptions::default(),
            &mut sink,
        )
        .unwrap_or_else(|error| panic!("解析合成 GC Log 失败: {error:?}"));
    sink.records().into_iter().cloned().collect()
}

/// 测试用上下文（每条记录走同一身份，才看得出 ID 派生是否稳定）。
fn context() -> GcLogContext {
    GcLogContext::new(
        WorkspaceId::new(),
        DataSourceId::new(),
        "file:///probe/gc.log",
    )
}

/// 事件类别的稳定短名（只供本文件的输出与断言拼键，不是第二套分类口径）。
fn category_name(category: EventCategory) -> &'static str {
    match category {
        EventCategory::GcEvent => "GC",
        EventCategory::JvmEvent => "JVM",
        EventCategory::SafepointEvent => "SAFEPOINT",
        EventCategory::ClassLoadingEvent => "CLASSLOAD",
        EventCategory::JitEvent => "JIT",
        EventCategory::ThreadEvent => "THREAD",
        EventCategory::LockEvent => "LOCK",
        EventCategory::ApplicationEvent => "APP",
        EventCategory::TraceEvent => "TRACE",
        EventCategory::CustomEvent => "CUSTOM",
        EventCategory::Unknown => "UNKNOWN",
    }
}

/// 一条规范化事件的属性索引（同名取首次出现，本层不产重名键）。
fn attributes(event: &UnifiedEvent) -> BTreeMap<String, V> {
    event
        .payload
        .attributes
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// 取文本属性。
fn text_of(attrs: &BTreeMap<String, V>, key: &str) -> Option<String> {
    match attrs.get(key) {
        Some(V::Text(value)) => Some(value.clone()),
        _ => None,
    }
}

/// 取带单位整数属性，返回 `(数值, 单位)`。
fn integer_of(attrs: &BTreeMap<String, V>, key: &str) -> Option<(i64, String)> {
    match attrs.get(key) {
        Some(V::Integer { value, unit }) => Some((*value, unit.clone())),
        _ => None,
    }
}

/// 取 `duration_ns`（本层写成 `Duration` 变体，不是裸整数）。
fn duration_of(attrs: &BTreeMap<String, V>) -> Option<i64> {
    match attrs.get("duration_ns") {
        Some(V::Duration { nanos, unit }) if unit == "ns" => Some(*nanos),
        _ => None,
    }
}

/// 把一个场景的全部记录归一化后按记录类型分桶。
struct Normalized {
    /// 记录类型 → 规范化事件
    by_type: BTreeMap<String, Vec<UnifiedEvent>>,
    /// 未规范化（`None`）的记录类型 → 条数
    skipped: BTreeMap<String, u64>,
    /// 显式不支持（质量行）条数
    unsupported: u64,
    /// IR 记录总数
    total: u64,
    /// 记录类型 → 该类型的第一条原始记录（供 `category_of` 互检，不再重跑解析）
    first_record: BTreeMap<String, ParsedRecord>,
}

fn normalize_all(path: &Path) -> Normalized {
    let ctx = context();
    let mut out = Normalized {
        by_type: BTreeMap::new(),
        skipped: BTreeMap::new(),
        unsupported: 0,
        total: 0,
        first_record: BTreeMap::new(),
    };
    for record in parse_records(path) {
        out.total += 1;
        out.first_record
            .entry(record.record_type.clone())
            .or_insert_with(|| record.clone());
        match normalize(&record, &ctx) {
            Some(NormalizedGc::Event(event)) => {
                out.by_type
                    .entry(record.record_type.clone())
                    .or_default()
                    .push(event);
            }
            Some(NormalizedGc::Unsupported(_)) => out.unsupported += 1,
            None => {
                *out.skipped.entry(record.record_type.clone()).or_insert(0) += 1;
            }
        }
    }
    out
}

// --------------------------------------------------------------------------------------
// 文本侧独立口径（纪律 2）
// --------------------------------------------------------------------------------------

/// `[gc ]` 行的一次周期停顿在原文里的样子。
#[derive(Debug, Clone, Default)]
struct TextCycle {
    gc_id: u64,
    /// 动作名（`Pause Young` / `Pause Full` / …）
    action: String,
    /// 括号里的档位（`Normal` / `Mixed` / `Prepare Mixed` / `Concurrent Start`）
    level: String,
    before: Option<u64>,
    after: Option<u64>,
    capacity: Option<u64>,
    duration_ns: Option<u64>,
}

/// `10M` / `32768K` / `2G` / `512` → 字节（文本侧自己算，不调用解析器）。
fn text_size(token: &str) -> Option<u64> {
    let trimmed = token.trim();
    let (number, factor) = match trimmed.chars().last()? {
        'K' => (&trimmed[..trimmed.len() - 1], 1024_u64),
        'M' => (&trimmed[..trimmed.len() - 1], 1024 * 1024),
        'G' => (&trimmed[..trimmed.len() - 1], 1024 * 1024 * 1024),
        _ => (trimmed, 1),
    };
    number.parse::<u64>().ok().map(|value| value * factor)
}

/// 从 `10M->2M(192M)` 取三段字节。
fn text_usage(line: &str) -> (Option<u64>, Option<u64>, Option<u64>) {
    let Some(arrow) = line.find("->") else {
        return (None, None, None);
    };
    let before = text_size(line[..arrow].split_whitespace().last().unwrap_or(""));
    let rest = &line[arrow + 2..];
    let open = rest.find('(');
    let after = text_size(&rest[..open.unwrap_or(rest.len())]);
    let capacity = open.and_then(|start| {
        let tail = &rest[start + 1..];
        let close = tail.find(')')?;
        text_size(&tail[..close])
    });
    (before, after, capacity)
}

/// 行尾的 `1.933ms` → 纳秒（只取最后一个空白分句，整行不是数字）。
fn text_duration(line: &str) -> Option<u64> {
    let token = line
        .trim_end()
        .strip_suffix("ms")?
        .split_whitespace()
        .last()?;
    let value: f64 = token.parse().ok()?;
    if value.is_finite() && value >= 0.0 {
        Some((value * 1_000_000.0).round() as u64)
    } else {
        None
    }
}

/// 只扫 `[info][gc ]`（装饰器去空格后恰为 `gc`）的收尾行。
///
/// 这条口径与解析器无关：`gc,start` 是开始行、`gc,phases` 是阶段行、`gc+cpu`/
/// `gc,task` 是统计行，都不算一次停顿。
fn text_cycles(path: &Path) -> Vec<TextCycle> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(after_info) = line.split_once("[info]").map(|(_, rest)| rest) else {
            continue;
        };
        let Some(close) = after_info.find(']') else {
            continue;
        };
        if after_info[1..close].trim() != "gc" {
            continue;
        }
        let body = &after_info[close + 1..];
        let Some(pause) = body.find("Pause ") else {
            continue;
        };
        let phrase = &body[pause..];
        let action = if phrase.starts_with("Pause Young") {
            "Pause Young"
        } else if phrase.starts_with("Pause Full") {
            "Pause Full"
        } else if phrase.starts_with("Pause Remark") {
            "Pause Remark"
        } else if phrase.starts_with("Pause Cleanup") {
            "Pause Cleanup"
        } else {
            "Pause"
        };
        let level = match (phrase.find('('), phrase.find(')')) {
            (Some(open), Some(close)) if close > open => phrase[open + 1..close].trim().to_string(),
            _ => String::new(),
        };
        let gc_id = body
            .split_once("GC(")
            .and_then(|(_, rest)| rest.split_once(')'))
            .and_then(|(id, _)| id.parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        let (before, after, capacity) = text_usage(body);
        out.push(TextCycle {
            gc_id,
            action: action.to_string(),
            level,
            before,
            after,
            capacity,
            duration_ns: text_duration(body),
        });
    }
    out
}

/// 读 `expected.yaml` 的 `lower_bound` 段（与 `parser-jfr` 读 golden 同一手法，
/// 不引入 YAML 依赖：只需要键与整数值）。
fn lower_bounds(dir: &str) -> BTreeMap<String, u64> {
    let path = repo_root().join(format!("tests/fixtures/gclog/{dir}/expected.yaml"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("样本 {dir} 必须自带判定依据: {error}"));
    let mut out = BTreeMap::new();
    let mut inside = false;
    for line in text.lines() {
        if line.trim_start().starts_with("lower_bound:") {
            inside = true;
            continue;
        }
        if inside {
            if !line.starts_with(' ') && !line.is_empty() {
                break; // 退到下一段（analysis_must）
            }
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim();
                if key.is_empty() || key == "lower_bound" {
                    continue;
                }
                // 去掉行尾注释再解析
                let value = value.split('#').next().unwrap_or("").trim();
                if let Ok(number) = value.parse::<u64>() {
                    out.insert(key.to_string(), number);
                }
            }
        }
    }
    out
}

// --------------------------------------------------------------------------------------
// 计划 §9 四项：GC 周期 / Pause / Heap Before-After / Collector
// --------------------------------------------------------------------------------------

/// **GC 周期**归一化：逐场景对账到具体数字，且记录不丢不重。
#[test]
fn gc_cycles_normalize_to_the_baseline_counts() {
    for scenario in SCENARIOS {
        let path = scenario_log(scenario.dir);
        let normalized = normalize_all(&path);
        let tag = scenario.code;

        assert_eq!(
            normalized.total, scenario.total_records,
            "{tag}: IR 记录总数变了"
        );
        assert_eq!(
            normalized.unsupported, 0,
            "{tag}: 真实样本不该出现载荷形态不符的行"
        );
        // 唯一允许不规范化的记录类型是 UNPARSED_LINE（模块头给了双计理由）
        for (record_type, count) in &normalized.skipped {
            assert_eq!(
                record_type.as_str(),
                gc_record_type::UNPARSED_LINE,
                "{tag}: {record_type} 被静默跳过（只有 UNPARSED_LINE 允许）, 共 {count} 条"
            );
        }

        let cycles = &normalized.by_type[gc_record_type::GC_EVENT];
        assert_eq!(cycles.len() as u64, scenario.cycles, "{tag}: GC 周期数");
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for event in cycles {
            assert_eq!(
                event.event_type,
                EventCategory::GcEvent,
                "{tag}: 周期必须落 GC 类"
            );
            let attrs = attributes(event);
            assert_eq!(
                text_of(&attrs, "gc_kind").as_deref(),
                Some("CYCLE"),
                "{tag}: 周期记录的 gc_kind"
            );
            *counts
                .entry(text_of(&attrs, "cycle_type").unwrap_or_default())
                .or_insert(0) += 1;
        }
        let want = [
            (cycle_type::YOUNG, scenario.young),
            (cycle_type::MIXED, scenario.mixed),
            (cycle_type::FULL, scenario.full),
            (cycle_type::CONCURRENT, scenario.concurrent),
            (cycle_type::UNKNOWN, 0),
            (cycle_type::OLD, 0),
            (cycle_type::METADATA, 0),
        ];
        for (label, expected) in want {
            assert_eq!(
                counts.get(label).copied().unwrap_or(0),
                expected,
                "{tag}: cycle_type={label} 计数漂移（实测 {:?}）",
                counts
            );
        }
        // 周期总数必须由四类相加得出，不能有第五类「其它」把差异吃掉
        assert_eq!(
            counts.values().sum::<u64>(),
            scenario.cycles,
            "{tag}: 分类计数与周期总数不闭合"
        );
    }
}

/// **文本侧交叉**：装饰器扫描出的周期数、分类、字节、时长与归一化结果逐项相等。
#[test]
fn cycle_counts_agree_with_a_direct_text_scan() {
    for scenario in SCENARIOS {
        let path = scenario_log(scenario.dir);
        let text = text_cycles(&path);
        assert_eq!(
            text.len() as u64,
            scenario.cycles,
            "{}: 文本侧周期数与基线不符（样本换版了？）",
            scenario.code
        );

        // 文本侧分类
        let mut text_young = 0_u64;
        let mut text_mixed = 0_u64;
        let mut text_full = 0_u64;
        let mut text_concurrent = 0_u64;
        let mut text_max_ns = 0_u64;
        for cycle in &text {
            match cycle_type_of(&cycle.action, &cycle.level) {
                cycle_type::YOUNG => text_young += 1,
                cycle_type::MIXED => text_mixed += 1,
                cycle_type::FULL => text_full += 1,
                cycle_type::CONCURRENT => text_concurrent += 1,
                other => panic!("{}: 文本侧措辞 {other} 未被枚举覆盖", scenario.code),
            }
            text_max_ns = text_max_ns.max(cycle.duration_ns.unwrap_or(0));
        }
        assert_eq!(
            text_young, scenario.young,
            "{}: 文本侧年轻代计数",
            scenario.code
        );
        assert_eq!(
            text_mixed, scenario.mixed,
            "{}: 文本侧混合回收计数",
            scenario.code
        );
        assert_eq!(
            text_full, scenario.full,
            "{}: 文本侧整堆回收计数",
            scenario.code
        );
        assert_eq!(
            text_concurrent, scenario.concurrent,
            "{}: 文本侧并发周期计数",
            scenario.code
        );
        assert_eq!(
            text_max_ns, scenario.max_pause_ns,
            "{}: 文本侧最大停顿与基线不符",
            scenario.code
        );

        // 逐 (GC ID, 动作) 对齐归一化结果：G1 的 Remark / Cleanup 与并发周期
        // 共用同一个 GC ID（JDK 自己就这么编号），所以上下文必须带上动作名
        let normalized = normalize_all(&path);
        let mut index: BTreeMap<(u64, String), Vec<&TextCycle>> = BTreeMap::new();
        for cycle in &text {
            index
                .entry((cycle.gc_id, cycle.action.clone()))
                .or_default()
                .push(cycle);
        }
        let cycles = &normalized.by_type[gc_record_type::GC_EVENT];
        for event in cycles {
            let attrs = attributes(event);
            let Some((gc_id, _)) = integer_of(&attrs, "gc_id") else {
                panic!("{}: 周期事件没有 gc_id 属性", scenario.code);
            };
            let action = text_of(&attrs, "action").unwrap_or_default();
            let matches = index
                .get(&(gc_id as u64, action.clone()))
                .unwrap_or_else(|| {
                    panic!(
                        "{}/GC({gc_id}) {action}: 文本侧找不到对应的 `[gc ]` 收尾行",
                        scenario.code
                    )
                });
            assert_eq!(
                matches.len(),
                1,
                "{}/GC({gc_id}) {action}: 文本侧有 {} 行同键收尾行，口径未锁定",
                scenario.code,
                matches.len()
            );
            let cycle = matches[0];
            for (key, expected) in [
                ("heap_before_bytes", cycle.before),
                ("heap_after_bytes", cycle.after),
                ("heap_capacity_bytes", cycle.capacity),
            ] {
                let measured = integer_of(&attrs, key).map(|(value, _)| value as u64);
                assert_eq!(
                    measured,
                    expected,
                    "{}: GC({gc_id}) 的 {key} 与原文 {} 不一致",
                    scenario.code,
                    expected.map_or_else(|| "无使用量".to_string(), |value| format!("{value} B"))
                );
            }
            if let Some(expected) = cycle.duration_ns {
                assert_eq!(
                    duration_of(&attrs).map(|value| value as u64),
                    Some(expected),
                    "{}: GC({gc_id}) 的 duration_ns 与原文 ms 不一致",
                    scenario.code
                );
            }
        }
    }
}

/// **expected.yaml 对账**：`lower_bound` 必须被归一化后的数字满足。
#[test]
fn normalized_numbers_satisfy_the_expected_yaml_bounds() {
    for scenario in SCENARIOS {
        let bounds = lower_bounds(scenario.dir);
        let path = scenario_log(scenario.dir);
        let normalized = normalize_all(&path);
        let cycles = &normalized.by_type[gc_record_type::GC_EVENT];
        let counted = |label: &str| {
            cycles
                .iter()
                .filter(|event| text_of(&attributes(event), "cycle_type").as_deref() == Some(label))
                .count() as u64
        };

        // GD-S03: young_gc_count；GD-S04: full_gc_or_pause_count
        let bound = *bounds.get(scenario.bound_key).unwrap_or_else(|| {
            panic!("{}: expected.yaml 缺 {}", scenario.code, scenario.bound_key)
        });
        let measured = if scenario.bound_key.starts_with("young") {
            counted(cycle_type::YOUNG)
        } else {
            counted(cycle_type::FULL) + counted(cycle_type::MIXED)
        };
        assert!(
            measured >= bound,
            "{}: {} 归一化后为 {measured}，低于 expected.yaml 的 {bound}",
            scenario.code,
            scenario.bound_key
        );

        if let Some(bound_ms) = bounds.get("max_pause_ms") {
            let max_ns = cycles
                .iter()
                .filter_map(|event| duration_of(&attributes(event)))
                .max()
                .unwrap_or(0) as u64;
            assert_eq!(
                max_ns, scenario.max_pause_ns,
                "{}: 归一化最大停顿与基线不符",
                scenario.code
            );
            assert!(
                max_ns / 1_000_000 >= *bound_ms,
                "{}: 最大停顿 {} ms 低于 expected.yaml 的 {bound_ms} ms",
                scenario.code,
                max_ns / 1_000_000
            );
        }
    }
}

/// **Pause** 归一化：周期级与阶段级必须分得开，否则「停顿次数」胖 6 倍。
#[test]
fn pauses_split_into_cycle_and_phase_sources() {
    for scenario in SCENARIOS {
        let normalized = normalize_all(&scenario_log(scenario.dir));
        let pauses = &normalized.by_type[gc_record_type::GC_PAUSE];
        let mut sources: BTreeMap<String, u64> = BTreeMap::new();
        let mut types: BTreeMap<String, u64> = BTreeMap::new();
        for event in pauses {
            let attrs = attributes(event);
            assert_eq!(event.event_type, EventCategory::GcEvent);
            assert_eq!(
                text_of(&attrs, "gc_kind").as_deref(),
                Some("PAUSE"),
                "{}: 停顿事件的 gc_kind",
                scenario.code
            );
            let source = text_of(&attrs, "pause_source").unwrap_or_else(|| {
                panic!(
                    "{}: GC_PAUSE 没有 pause_source（周期级与阶段级会混在一起计数）",
                    scenario.code
                )
            });
            assert!(
                source == "CYCLE" || source == "PHASE",
                "{}: 未知 pause_source {source}",
                scenario.code
            );
            *sources.entry(source).or_insert(0) += 1;
            let kind = text_of(&attrs, "pause_type").unwrap_or_default();
            assert!(
                pause_type::ALL.contains(&kind.as_str()),
                "{}: pause_type {kind} 不在 §6.3 枚举里",
                scenario.code
            );
            *types.entry(kind).or_insert(0) += 1;
            assert_eq!(
                text_of(&attrs, "execution_mode").as_deref(),
                Some(execution_mode::STOP_THE_WORLD),
                "{}: GC_PAUSE 必然是 STW",
                scenario.code
            );
        }
        assert_eq!(
            sources.get("CYCLE").copied().unwrap_or(0),
            scenario.cycle_pauses,
            "{}: 周期级停顿数（应等于 GC 周期数 {}）",
            scenario.code,
            scenario.cycles
        );
        assert_eq!(
            sources.get("PHASE").copied().unwrap_or(0),
            scenario.phase_pauses,
            "{}: 阶段级停顿数",
            scenario.code
        );
        assert_eq!(
            scenario.cycle_pauses, scenario.cycles,
            "{}: 基线本身要求一次周期至多一条周期级停顿",
            scenario.code
        );
        // 周期级停顿的分类必须全部可判定（有措辞），阶段级允许 OTHER
        let cycle_types: BTreeMap<String, u64> = pauses
            .iter()
            .filter(|event| text_of(&attributes(event), "pause_source").as_deref() == Some("CYCLE"))
            .fold(BTreeMap::new(), |mut acc, event| {
                *acc.entry(text_of(&attributes(event), "pause_type").unwrap_or_default())
                    .or_insert(0) += 1;
                acc
            });
        assert!(
            !cycle_types.contains_key(pause_type::UNKNOWN),
            "{}: 周期级停顿出现了 UNKNOWN_PAUSE（措辞没透传到 GC_PAUSE）{:?}",
            scenario.code,
            cycle_types
        );
        assert!(!types.is_empty(), "{}: 没有任何停顿被分类", scenario.code);
    }
}

/// **Heap Before-After** 归一化：三段字节 + 回收量 + 度量语义标注。
#[test]
fn heap_usage_normalizes_to_bytes_with_collector_semantics() {
    for scenario in SCENARIOS {
        let normalized = normalize_all(&scenario_log(scenario.dir));
        let cycles = &normalized.by_type[gc_record_type::GC_EVENT];
        let mut with_bytes = 0_u64;
        for event in cycles {
            let attrs = attributes(event);
            let unit = text_of(&attrs, "heap_before_unit").unwrap_or_default();
            let before = integer_of(&attrs, "heap_before");
            let Some((before_bytes, bytes_unit)) = integer_of(&attrs, "heap_before_bytes") else {
                // 原文没给可换算单位时，必须保留原值与原单位而不是造 0
                assert!(
                    unit == "regions" || unit == "UNKNOWN",
                    "{}: 单位 {unit} 可换算却没有 *_bytes（原值 {:?}）",
                    scenario.code,
                    before
                );
                assert!(
                    !attrs.contains_key("heap_reclaimed_bytes"),
                    "{}: 换不出字节却造出了回收量",
                    scenario.code
                );
                continue;
            };
            assert_eq!(
                bytes_unit, "bytes",
                "{}: 字节属性必须自带 bytes 单位",
                scenario.code
            );
            assert_eq!(
                integer_of(&attrs, "heap_after").is_some(),
                integer_of(&attrs, "heap_after_bytes").is_some(),
                "{}: before/after 的字节口径不成对",
                scenario.code
            );
            let after_bytes = integer_of(&attrs, "heap_after_bytes").map(|(value, _)| value);
            assert_eq!(
                integer_of(&attrs, "heap_reclaimed_bytes"),
                after_bytes.map(|after| (before_bytes - after, "bytes".to_string())),
                "{}: 回收量必须等于 before - after",
                scenario.code
            );
            assert_eq!(
                text_of(&attrs, "measurement_semantics").as_deref(),
                Some(measurement::COLLECTOR_REPORTED),
                "{}: GC 日志的堆数字是收集器自报，不是我们观测的",
                scenario.code
            );
            with_bytes += 1;
        }
        assert_eq!(
            with_bytes, scenario.cycles,
            "{}: 每次周期停顿都应带可换算的堆三元组",
            scenario.code
        );
        // 使用量指标落 JvmEvent（EventCategory 没有内存类，见模块头理由）
        for record_type in [
            gc_record_type::HEAP_USAGE_SNAPSHOT,
            gc_record_type::GENERATION_USAGE,
            gc_record_type::METASPACE_USAGE,
        ] {
            let metrics = &normalized.by_type[record_type];
            assert!(!metrics.is_empty(), "{record_type} 没有产出");
            for event in metrics {
                assert_eq!(event.event_type, EventCategory::JvmEvent);
                let attrs = attributes(event);
                assert!(
                    attrs.contains_key("metric_name") && attrs.contains_key("metric_value"),
                    "{}: 指标事件缺 metric_name/metric_value",
                    scenario.code
                );
                assert!(
                    attrs.contains_key("metric_unit"),
                    "{}: 指标事件必须带单位（哪怕值是 UNKNOWN）",
                    scenario.code
                );
                assert_eq!(
                    text_of(&attrs, "measurement_semantics").as_deref(),
                    Some(measurement::COLLECTOR_REPORTED)
                );
            }
        }
    }
}

/// **Collector** 归一化：每次周期都标注收集器，`gc,init` 保留原文措辞。
#[test]
fn collector_is_normalized_on_cycles_and_metadata() {
    let mut saw_version = false;
    let mut saw_collector_raw = false;
    for scenario in SCENARIOS {
        let normalized = normalize_all(&scenario_log(scenario.dir));
        for event in &normalized.by_type[gc_record_type::GC_EVENT] {
            let attrs = attributes(event);
            assert_eq!(
                text_of(&attrs, "collector").as_deref(),
                Some("G1"),
                "{}: 样本按 -XX:+UseG1GC 采集，周期必须标出收集器",
                scenario.code
            );
        }
        for event in &normalized.by_type[gc_record_type::GC_DIAGNOSTIC_METADATA] {
            let attrs = attributes(event);
            assert_eq!(event.event_type, EventCategory::JvmEvent);
            assert_eq!(
                text_of(&attrs, "gc_kind").as_deref(),
                Some("METADATA"),
                "gc,init 是配置声明，不是回收动作"
            );
            // 元数据行随装饰器内容而变（Version / CPUs / Heap Max Capacity…），
            // `Version:` 行与 `Using G1` 行是两条记录，所以只能在全集上核
            // 「声明过版本」与「留下了收集器原文」两件事实各自存在
            if attrs.contains_key("jdk_version") {
                saw_version = true;
            }
            if attrs.contains_key("collector_raw") {
                saw_collector_raw = true;
            }
        }
    }
    assert!(saw_version, "两个样本都没能从 gc,init 提出 JDK 版本");
    assert!(
        saw_collector_raw,
        "收集器原文（`Using G1`）必须被保留，否则 Collector 无法溯源"
    );
}

/// 每一类记录都有落位：分类表与 `category_of` 一张表，且枚举取值可达。
#[test]
fn every_record_type_has_a_domain_slot() {
    let normalized = normalize_all(&scenario_log(SCENARIOS[1].dir));
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (record_type, events) in &normalized.by_type {
        let first = &events[0];
        seen.insert(
            record_type.clone(),
            category_name(first.event_type).to_string(),
        );
        assert_eq!(
            category_name(category_of(&normalized.first_record[record_type])),
            category_name(first.event_type),
            "{record_type}: `category_of` 与实际落位不一致（两份真相）"
        );
    }
    let want = [
        (gc_record_type::GC_EVENT, "GC"),
        (gc_record_type::GC_PAUSE, "GC"),
        (gc_record_type::GC_PHASE, "GC"),
        (gc_record_type::CONCURRENT_PHASE, "GC"),
        (gc_record_type::SAFEPOINT, "SAFEPOINT"),
        (gc_record_type::GC_DIAGNOSTIC_METADATA, "JVM"),
        (gc_record_type::HEAP_USAGE_SNAPSHOT, "JVM"),
        (gc_record_type::GENERATION_USAGE, "JVM"),
        (gc_record_type::METASPACE_USAGE, "JVM"),
    ];
    for (record_type, category) in want {
        assert_eq!(
            seen.get(record_type).map(String::as_str),
            Some(category),
            "记录类型 {record_type} 的落位与模块头表格不符（已见 {:?}）",
            seen
        );
    }
    // 阶段记录：`CONCURRENT_PHASE` 天然并发，`GC_PHASE` 按措辞判定
    for event in &normalized.by_type[gc_record_type::CONCURRENT_PHASE] {
        let attrs = attributes(event);
        assert_eq!(
            text_of(&attrs, "execution_mode").as_deref(),
            Some(execution_mode::CONCURRENT)
        );
        assert_eq!(
            text_of(&attrs, "gc_kind").as_deref(),
            Some("CONCURRENT_PHASE")
        );
    }
    for event in normalized
        .by_type
        .values()
        .flatten()
        .chain(normalized.by_type[gc_record_type::GC_EVENT].iter())
    {
        let attrs = attributes(event);
        for key in ["cycle_type", "pause_type", "execution_mode"] {
            if let Some(value) = text_of(&attrs, key) {
                let table: &[&str] = match key {
                    "cycle_type" => &cycle_type::ALL,
                    "pause_type" => &pause_type::ALL,
                    _ => &execution_mode::ALL,
                };
                assert!(
                    table.contains(&value.as_str()),
                    "{key} 取值 {value} 不在本体枚举里"
                );
            }
        }
    }
}

/// 同一条记录重复归一化必须得到同一事件 ID（幂等重导入的前提）。
#[test]
fn normalization_is_idempotent_and_traceable() {
    let records = parse_records(&scenario_log(SCENARIOS[0].dir));
    let ctx = context();
    let mut checked = 0;
    for record in &records {
        let Some(NormalizedGc::Event(first)) = normalize(record, &ctx) else {
            continue;
        };
        let Some(NormalizedGc::Event(second)) = normalize(record, &ctx) else {
            unreachable!();
        };
        assert_eq!(first.event_id, second.event_id, "ID 必须由内容派生");
        assert!(
            matches!(first.source.kind, jpa_kernel::SourceKind::GcLog),
            "来源类型必须是 GC Log"
        );
        let metadata = first
            .provenance
            .source
            .as_ref()
            .expect("事件必须带着它从哪来");
        assert_eq!(metadata.id, ctx.source_id, "事件必须回指数据源");
        assert_eq!(metadata.kind, jpa_kernel::SourceKind::GcLog);
        assert_eq!(first.source.source_id, ctx.source_id);
        assert_eq!(first.schema_version, jpa_domain::schema_version());
        assert!(
            first.provenance.location.is_some(),
            "规范化事件必须保留原文定位"
        );
        assert!(
            !first.provenance.note.as_deref().unwrap_or("").is_empty(),
            "追溯说明不能为空"
        );
        checked += 1;
        if checked >= 50 {
            break;
        }
    }
    assert!(checked >= 50, "只核到 {checked} 条事件，样本可能变了");
}

/// 载荷形态与记录类型不一致时必须落质量行并写明来源，而不是拼个假事件。
#[test]
fn payload_contract_mismatch_becomes_a_quality_row() {
    let records = parse_records(&scenario_log(SCENARIOS[0].dir));
    let cycle = records
        .iter()
        .find(|record| record.record_type == gc_record_type::GC_EVENT)
        .expect("GD-S03 必须有 GC 周期记录")
        .clone();
    // 把事件体换成指标体：记录类型说它是一轮 GC，载荷却不给字段
    let mut broken = cycle.clone();
    broken.payload = ParsedPayload::Metric(MetricPayload {
        name: "heap".to_string(),
        value: "10".to_string(),
        unit: Some("MiB".to_string()),
    });
    let ctx = context();
    let Some(NormalizedGc::Unsupported(item)) = normalize(&broken, &ctx) else {
        panic!("载荷形态不符必须显式表态为质量行");
    };
    assert_eq!(item.code, UNSUPPORTED_CODE);
    assert_eq!(item.mapping_version, MAPPING_VERSION);
    assert_eq!(item.detector, DETECTOR);
    assert_eq!(item.category, "payload-mismatch");
    assert_eq!(item.count, 1);
    assert_eq!(item.record_id, broken.record_id, "质量行要能指回原文行");
    assert!(
        item.reason.contains("JvmEvent"),
        "原因要写清期望形态: {}",
        item.reason
    );
    // 正常那条不该被判成不支持（同一份内容换个载荷就变，说明门控有效）
    assert!(matches!(
        normalize(&cycle, &ctx),
        Some(NormalizedGc::Event(_))
    ));
}

/// `UNPARSED_LINE` 不归本层表态：它的质量行已由解析器落库，再写就是双计。
#[test]
fn unparsed_lines_are_not_normalized_twice() {
    let text = "\
[2026-12-01T10:41:05.778+0800][0.004s][info][gc,init] Version: 21.0.13.1+2-LTS (release)
[2026-12-01T10:41:05.778+0800][0.004s][info][gc     ] Using G1
[2026-12-01T10:41:05.890+0800][0.116s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)
[2026-12-01T10:41:05.892+0800][0.118s][info][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.933ms
这行不是 GC 日志，解析器必须记账而不是猜
";
    let ctx = context();
    let mut unparsed = 0;
    let mut cycles = 0;
    for record in parse_text(text) {
        match normalize(&record, &ctx) {
            None => {
                assert_eq!(
                    record.record_type,
                    gc_record_type::UNPARSED_LINE,
                    "唯一允许返回 None 的类型是 UNPARSED_LINE，实际 {}",
                    record.record_type
                );
                unparsed += 1;
            }
            Some(NormalizedGc::Event(_)) => {
                if record.record_type == gc_record_type::GC_EVENT {
                    cycles += 1;
                }
            }
            Some(NormalizedGc::Unsupported(item)) => {
                panic!("合成行不该出现质量行: {} / {}", item.category, item.reason)
            }
        }
    }
    assert_eq!(cycles, 1, "合成样本应有 1 次 GC 周期");
    assert_eq!(unparsed, 1, "非 GC 行必须落成 UNPARSED_LINE");
}

/// 单位不可换算时**不写字节属性**，绝不写 0（JPA-07-004 §14.3）。
#[test]
fn unit_unknown_usage_never_becomes_zero_bytes() {
    // G1 的 `Eden regions: 10->0(10)` 是区域计数，`Some pool: 10->2(192)` 没写单位；
    // 两者都不能换算成字节。真实样本里这两种形态都存在，这里用合成行钉住语义。
    let text = "\
[2026-12-01T10:41:05.778+0800][0.004s][info][gc,init] Version: 21.0.13.1+2-LTS (release)
[2026-12-01T10:41:05.890+0800][0.116s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)
[2026-12-01T10:41:05.891+0800][0.117s][info][gc,phases] GC(0) Eden regions: 10->0(10)
[2026-12-01T10:41:05.891+0800][0.117s][info][gc,heap  ] GC(0) Some pool: 10->2(192)
[2026-12-01T10:41:05.892+0800][0.118s][info][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.933ms
";
    let ctx = context();
    let mut regions_seen = 0;
    let mut unknown_seen = 0;
    let mut cycle_attrs = None;
    for record in parse_text(text) {
        let Some(NormalizedGc::Event(event)) = normalize(&record, &ctx) else {
            continue;
        };
        let attrs = attributes(&event);
        if record.record_type == gc_record_type::GC_EVENT {
            cycle_attrs = Some(attrs);
            continue;
        }
        let unit = text_of(&attrs, "metric_unit").unwrap_or_default();
        if unit == "regions" || unit == "UNKNOWN" {
            assert!(
                !attrs.contains_key("metric_bytes"),
                "单位 {unit} 换不出字节，却写了 metric_bytes = {:?}",
                attrs.get("metric_bytes")
            );
            assert!(
                integer_of(&attrs, "metric_value").is_some() || attrs.contains_key("metric_value"),
                "原值必须保留：不能换算不等于丢弃"
            );
            if unit == "regions" {
                regions_seen += 1;
            } else {
                unknown_seen += 1;
            }
        }
    }
    assert!(regions_seen > 0, "合成行没有产出 regions 单位的指标");
    assert!(unknown_seen > 0, "合成行没有产出 UNKNOWN 单位的指标");
    // 同一轮的堆三元组写的是 M，必须能换算成字节（两条规则互不干扰）
    let attrs = cycle_attrs.expect("GC 周期事件应规范化成功");
    assert_eq!(
        integer_of(&attrs, "heap_before_bytes").map(|(value, _)| value),
        Some(10 * 1024 * 1024)
    );
    assert_eq!(text_of(&attrs, "heap_before_unit").as_deref(), Some("MiB"));
}

/// 归一化清单四项（计划 §9）都在，枚举与本体规范同步。
#[test]
fn planned_gc_category_list_covers_the_four_named_items() {
    let items = planned_gc_categories();
    assert_eq!(items.len(), 4, "计划 §9 点名四项归一化");
    let names: Vec<&str> = items.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        vec!["GC 周期", "Pause", "Heap Before-After", "Collector"],
        "清单必须与计划 §9 原文同序同名"
    );
    assert!(MAPPING_VERSION.starts_with("gc-log-normalize/"));
    // 枚举必须与 JPA-02-005 一致：§19.2 七档、§6.3 七档、§19.4 五档
    assert_eq!(cycle_type::ALL.len(), 7);
    assert_eq!(pause_type::ALL.len(), 7);
    assert_eq!(execution_mode::ALL.len(), 5);
    // 每个档位都必须有真实措辞能判出来，否则枚举里有死槽（本体规范声明了但实现不产出）
    let witnesses: [(&str, &str); 7] = [
        (cycle_type::YOUNG, "Pause Young (Normal)"),
        (cycle_type::OLD, "Pause Old"),
        (cycle_type::MIXED, "Pause Young (Mixed)"),
        (cycle_type::FULL, "Pause Full"),
        (cycle_type::CONCURRENT, "Concurrent Mark Cycle"),
        (cycle_type::METADATA, "Metadata GC Clear Strings"),
        (cycle_type::UNKNOWN, "Mystery Collection"),
    ];
    for (want, action) in witnesses {
        assert_eq!(
            cycle_type_of(action, ""),
            want,
            "措辞 {action} 应判出 {want}"
        );
    }
    // 档位也可以只出现在 Pause 级别上（JDK 8 传统格式没有动作名可看）
    assert_eq!(cycle_type_of("Pause Young", "Mixed"), cycle_type::MIXED);
}

/// 措辞不在已知档位里时必须显式 UNKNOWN，禁止并入他类。
#[test]
fn unrecognized_action_words_stay_unknown() {
    assert_eq!(cycle_type_of("Mystery Collection", ""), cycle_type::UNKNOWN);
    assert_eq!(cycle_type_of("Pause Young", ""), cycle_type::YOUNG);
    assert_eq!(cycle_type_of("Pause Full", ""), cycle_type::FULL);
    assert_eq!(cycle_type_of("Full GC", ""), cycle_type::FULL);
    assert_eq!(cycle_type_of("GC", ""), cycle_type::YOUNG);
    assert_eq!(cycle_type_of("Mixed Mark Cycle", ""), cycle_type::MIXED);
    // G1 的 Mixed 写在括号档位里而不是动作名里（实测 JDK 21 输出）
    assert_eq!(cycle_type_of("Pause Young", "Mixed"), cycle_type::MIXED);
    // `Prepare Mixed` 是「下一次才 Mixed」的年轻代停顿，不算混合回收
    assert_eq!(
        cycle_type_of("Pause Young", "Prepare Mixed"),
        cycle_type::YOUNG
    );
    assert_eq!(
        cycle_type_of("Garbage Collection", ""),
        cycle_type::CONCURRENT
    );
    assert_eq!(
        cycle_type_of("Pause Remark", ""),
        cycle_type::CONCURRENT,
        "Remark 只存在于并发标记周期（JPA-02-005 §6.3）"
    );
    assert_eq!(
        cycle_type_of("Metadata GC Threshold", ""),
        cycle_type::METADATA
    );
    assert_eq!(cycle_type_of("Pause Old", ""), cycle_type::OLD);
    // pause_type：有措辞但无档位 → OTHER；没措辞 → UNKNOWN
    assert_eq!(pause_type_of("Pause Young (Mixed)"), pause_type::EVACUATION);
    assert_eq!(
        pause_type_of("Evacuate Collection Set:"),
        pause_type::EVACUATION
    );
    assert_eq!(
        pause_type_of("Pre Evacuate Collection Set:"),
        pause_type::EVACUATION
    );
    assert_eq!(pause_type_of("Pause Remark"), pause_type::REMARK);
    assert_eq!(pause_type_of("Pause Cleanup"), pause_type::FINAL_MARK);
    assert_eq!(pause_type_of("Pause Full"), pause_type::FULL_GC);
    assert_eq!(pause_type_of("Init Mark"), pause_type::INITIAL_MARK);
    assert_eq!(pause_type_of("Merge Heap Roots:"), pause_type::OTHER);
    assert_eq!(pause_type_of(""), pause_type::UNKNOWN);
    assert_eq!(pause_type_of("   "), pause_type::UNKNOWN);
}

/// 三桶必有去处：每一条 IR 记录要么被规范化，要么显式跳过，要么落质量行。
///
/// 这条是 §11 计数四式在本层的版本——三个桶相加不等于记录总数，就意味着
/// 「有行规完就丢了」（计划 §8 WP-P3-004 定的纪律同样管着 WP-P3-007）。
#[test]
fn every_record_lands_in_exactly_one_bucket() {
    for scenario in SCENARIOS {
        let normalized = normalize_all(&scenario_log(scenario.dir));
        let events: u64 = normalized
            .by_type
            .values()
            .map(|items| items.len() as u64)
            .sum();
        let skipped: u64 = normalized.skipped.values().sum();
        assert_eq!(
            events + skipped + normalized.unsupported,
            normalized.total,
            "{}: 三桶不闭合（事件 {events} + 跳过 {skipped} + 质量行 {} ≠ 总数 {}）",
            scenario.code,
            normalized.unsupported,
            normalized.total
        );
        assert_eq!(
            normalized.total, scenario.total_records,
            "{}: 记录总数",
            scenario.code
        );
        // 真实样本上没有任何一行应该进质量桶（进了就是分类表缺项）
        assert_eq!(
            normalized.unsupported, 0,
            "{}: 出现了未规范化行",
            scenario.code
        );
        assert_eq!(skipped, 0, "{}: 出现了解析器无法处理的行", scenario.code);
    }
}
