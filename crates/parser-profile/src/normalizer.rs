//! 语义映射（JPA-07-004 §8.3 十二个解析项、§8.4 五类采样语义）。
//!
//! 本文件把语法层的行变成 `ParsedRecord`。**映射到领域对象不在这里**——
//! 解析层不依赖 `jpa-domain`（架构守护 `domain_objects_own_a_real_persistence_channel`
//! 逐包锁死），`ParsedRecord → domain::profile::*` 的单一真相住在
//! `crates/data-access/src/entity_store/profile.rs`。
//!
//! 三条不可让的纪律写进了代码形状里：
//!
//! 1. **采样语义不得按字段名判定**（§8.4）。collapsed 文本里没有 `cpu` / `wall`
//!    字段，权重列也推不出单位。因此 profile-type 与 weight-unit 只能是
//!    **调用方显式声明**或 `UNDECLARED`；解析器绝不因为文件名含 `cpu` 就填 CPU。
//! 2. **推断不得伪装直接采集**（§18.4 第 6 条）。`-t` 前导线程名是否成立由调用方
//!    声明；未声明时首帧留在栈里，线程归属一律 `UNDECIDED` 而不是猜一个。
//! 3. **栈走独立 `PROFILE_STACK_TRACE` 通道，且必须先于引用它的样本落流**。
//!    这与 `entity_store/jfr.rs:340` 已登记的「栈关联走批量通道」限制同构：
//!    样本只带 `stack_id`，不复制整条链，否则十万样本会把同一深栈抄十万遍。

use crate::frames::{ChainOrder, ChainProfile};
use crate::grammar::WeightToken;
use crate::{record_type, PROFILE_PARSER_ID, PROFILE_PARSER_VERSION};
use jpa_kernel::QualityState;
use jpa_parser_core::sink::BatchWriter;
use jpa_parser_core::truncate_text;
use jpa_parser_core::{
    issue_codes, JvmEventPayload, LogPayload, OutcomeCounts, ParseIssue, ParseSink, ParsedPayload,
    ParsedRecord, ParsedTimestamp, ProfileSamplePayload, RecordQuality, SourceReference,
};

/// 声明的 profile 类型（§8.4：只接受显式声明，不接受猜测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeclaredProfileType {
    /// CPU 采样（on-CPU）
    Cpu,
    /// wall-clock 采样
    Wall,
    /// 分配采样
    Allocation,
    /// 锁采样
    Lock,
    /// 调用方未声明（**默认档**：没声明就等于没声明，不允许默认成 CPU）
    #[default]
    Undeclared,
}

impl DeclaredProfileType {
    /// 全部取值（供枚举基数守护）。
    pub const ALL: [DeclaredProfileType; 5] = [
        DeclaredProfileType::Cpu,
        DeclaredProfileType::Wall,
        DeclaredProfileType::Allocation,
        DeclaredProfileType::Lock,
        DeclaredProfileType::Undeclared,
    ];

    /// 规范标签（进 IR 字段）。
    pub const fn label(self) -> &'static str {
        match self {
            DeclaredProfileType::Cpu => "CPU",
            DeclaredProfileType::Wall => "WALL",
            DeclaredProfileType::Allocation => "ALLOCATION",
            DeclaredProfileType::Lock => "LOCK",
            DeclaredProfileType::Undeclared => "UNDECLARED",
        }
    }

    /// 从文本解析声明值（CLI / meta.yaml 走这里，未知值落 `Undeclared` 而不是报错）。
    pub fn parse(input: &str) -> Option<Self> {
        let lower = input.trim().to_ascii_lowercase();
        Some(match lower.as_str() {
            "cpu" | "on-cpu" | "itimer" | "cycles" => Self::Cpu,
            "wall" | "wall-clock" | "wallclock" => Self::Wall,
            "alloc" | "allocation" | "itimer-alloc" => Self::Allocation,
            "lock" => Self::Lock,
            _ => return None,
        })
    }
}

/// 声明的权重单位。
///
/// `Unknown` 是**有效值**而不是失败态：collapsed 不给单位是常态，把它记成
/// `Unknown` 才能让下游的「不同单位不得相加」有判据可取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeclaredWeightUnit {
    /// 纳秒
    Nanos,
    /// 样本计数
    Samples,
    /// 字节
    Bytes,
    /// 未声明（**默认档**）
    #[default]
    Unknown,
}

impl DeclaredWeightUnit {
    /// 全部取值。
    pub const ALL: [DeclaredWeightUnit; 4] = [
        DeclaredWeightUnit::Nanos,
        DeclaredWeightUnit::Samples,
        DeclaredWeightUnit::Bytes,
        DeclaredWeightUnit::Unknown,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DeclaredWeightUnit::Nanos => "NANOS",
            DeclaredWeightUnit::Samples => "SAMPLES",
            DeclaredWeightUnit::Bytes => "BYTES",
            DeclaredWeightUnit::Unknown => "UNKNOWN",
        }
    }

    /// 从文本解析声明值。
    pub fn parse(input: &str) -> Option<Self> {
        let lower = input.trim().to_ascii_lowercase();
        Some(match lower.as_str() {
            "ns" | "nanos" | "nanosecond" | "nanoseconds" => Self::Nanos,
            "samples" | "count" | "hits" | "samples_per_event" => Self::Samples,
            "bytes" | "b" => Self::Bytes,
            _ => return None,
        })
    }
}

/// 一次解析内的累计观测（会话级事实，全部来自实际行，不含估计值）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Tally {
    /// 三档结果计数（§4.5 的 `max_errors` 与降级判定都读它）
    pub counts: OutcomeCounts,
    /// 已入账样本数
    pub samples: u64,
    /// 唯一栈链数
    pub stacks: u64,
    /// 权重合计（饱和加，只含合法非负整数权重）
    pub weight_total: u64,
    /// 最大帧深度
    pub depth_max: usize,
    /// 零权重样本数（§火焰图宽度：零宽节点必须显式处理）
    pub zero_weight: u64,
    /// 权重非法（负数 / 小数 / inf）行数
    pub bad_weight: u64,
    /// 被丢弃为样本、只留原文的行数
    pub foreign_lines: u64,
    /// 注释行数
    pub comment_lines: u64,
}

/// 一条栈链的稳定标识与它在流里的位置。
#[derive(Debug, Clone)]
pub struct StackEntry {
    /// 栈标识（本来源内唯一）
    pub stack_id: String,
    /// 帧链（已按 `ChainOrder` 保持原文顺序）
    pub frames: Vec<String>,
    /// 形态汇总
    pub profile: ChainProfile,
}

/// 一次 `parse` 调用内的会话状态。
///
/// 与 `parser-thread-dump` 的 `Session` 同构：把 `source_id / format_version /
/// options` 收在一处，保证所有记录上的溯源口径一致。
pub(crate) struct Session {
    /// `options.fingerprint()` 是一次 SHA-256 加 64 次 `format!`，整份输入内不会变，
    /// 因此会话开始时算一次，逐记录的来源引用只克隆它（原先是每条记录算一次）。
    pub(crate) options_fingerprint: String,
    pub(crate) source_id: String,
    pub(crate) format_version: String,
    /// 调用方是否声明「首字段是线程名」
    pub(crate) thread_prefix: bool,
    pub(crate) profile_type: DeclaredProfileType,
    pub(crate) weight_unit: DeclaredWeightUnit,
    pub(crate) seq: u64,
    pub(crate) tally: Tally,
    pub(crate) issues: Vec<ParseIssue>,
    /// 链文本 → 栈标识（去重表，内存上界由唯一链数决定而不是样本数）
    pub(crate) chains: std::collections::HashMap<String, String>,
}

impl Session {
    /// 记录 ID 发号器（前缀 `pr` = profile record）。
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("pr-{}", self.seq)
    }

    /// 构造带完整定位的来源引用。
    fn reference(&self, byte_start: u64, byte_end: u64, record_index: u64) -> SourceReference {
        SourceReference::native(&self.source_id, PROFILE_PARSER_ID, PROFILE_PARSER_VERSION)
            .with_bytes(byte_start, byte_end.saturating_sub(byte_start))
            .with_record(record_index)
            .with_format_version(&self.format_version)
            .with_options_fingerprint(self.options_fingerprint.clone())
    }

    /// 交付记录并更新三档计数（口径与其余解析器逐字一致）。
    pub(crate) fn emit(
        &mut self,
        writer: &mut BatchWriter<'_, dyn ParseSink + '_>,
        records: Vec<ParsedRecord>,
        at: &jpa_kernel::Timestamp,
    ) -> jpa_parser_core::ParserResult<()> {
        for record in records {
            if record.quality.has_blocking_issue() {
                self.tally.counts.failed += 1;
            } else if record.is_partial() {
                self.tally.counts.unknown += 1;
            } else if record.quality.state == QualityState::Observed {
                // 兜底行只保留了原文、「它是什么」仍未定：算成 success 会虚报解析成功率
                self.tally.counts.unknown += 1;
            } else {
                self.tally.counts.success += 1;
            }
            writer.push(record, at.clone())?;
        }
        Ok(())
    }

    /// 事件型记录（SESSION / RECORDING / STACK_TRACE 共用通道）。
    fn event_record(
        &mut self,
        kind: &str,
        byte_start: u64,
        byte_end: u64,
        record_index: u64,
        fields: Vec<(String, String)>,
        quality: RecordQuality,
    ) -> ParsedRecord {
        let reference = self.reference(byte_start, byte_end, record_index);
        let event = JvmEventPayload {
            event_name: kind.to_string(),
            type_id: None,
            jvm_instance_id: None,
            duration: None,
            timestamp: None,
            fields,
        };
        ParsedRecord::new(
            self.next_id(),
            reference,
            kind,
            ParsedPayload::JvmEvent(event),
            quality,
        )
    }

    /// §8.3 第 1 项：会话记录（一份 collapsed 文件 = 一次采集会话的导出物）。
    pub(crate) fn session_record(
        &mut self,
        byte_end: u64,
        line_count: u64,
        timestamp: Option<ParsedTimestamp>,
    ) -> ParsedRecord {
        let mut fields = vec![
            (
                "collector".to_string(),
                "async-profiler (collapsed export)".to_string(),
            ),
            ("line_count".to_string(), line_count.to_string()),
            (
                "thread_prefix_declared".to_string(),
                if self.thread_prefix { "true" } else { "false" }.to_string(),
            ),
            (
                "profile_type".to_string(),
                self.profile_type.label().to_string(),
            ),
            (
                "weight_unit".to_string(),
                self.weight_unit.label().to_string(),
            ),
            (
                "chain_order".to_string(),
                ChainOrder::RootFirst.label().to_string(),
            ),
        ];
        if let Some(timestamp) = &timestamp {
            if timestamp.raw.is_some() {
                fields.push((
                    "session_time_raw".to_string(),
                    timestamp.raw.clone().unwrap_or_default(),
                ));
            }
        }
        let quality = RecordQuality {
            // 会话记录是从文件级事实**推导**出的容器，不是文件里直接读到的一行；
            // 它不能占 `Observed` 档——`emit` 里 `Observed` 是「只留了原文、它是什么
            // 仍未定」的兜底行计数口径，给会话用会让每份输入白得一条 unknown。
            state: QualityState::Inferred,
            ..RecordQuality::default()
        }
        .with_issue(ParseIssue::info(
            issue_codes::MISSING_REQUIRED_FIELD,
            "collapsed 导出物不含采集起止时间与采样间隔，会话时间只能来自外部声明（§8.3 第 6/7 项）",
        ));
        self.event_record(
            record_type::PROFILE_SESSION,
            0,
            byte_end.max(1),
            0,
            fields,
            quality,
        )
    }

    /// §8.3 第 2 项：Recording 记录（实际入账的结构事实，全部可复核）。
    pub(crate) fn recording_record(&mut self, byte_end: u64) -> ParsedRecord {
        let fields = vec![
            ("sample_count".to_string(), self.tally.samples.to_string()),
            (
                "unique_stack_count".to_string(),
                self.tally.stacks.to_string(),
            ),
            (
                "weight_total".to_string(),
                self.tally.weight_total.to_string(),
            ),
            ("depth_max".to_string(), self.tally.depth_max.to_string()),
            (
                "weight_unit".to_string(),
                self.weight_unit.label().to_string(),
            ),
            (
                "profile_type".to_string(),
                self.profile_type.label().to_string(),
            ),
            (
                "sampling_interval_declared".to_string(),
                "false".to_string(),
            ),
        ];
        self.event_record(
            record_type::PROFILE_RECORDING,
            0,
            byte_end.max(1),
            0,
            fields,
            RecordQuality::verified(),
        )
    }

    /// §8.3 第 9 项：栈记录（独立批量通道，逐帧索引进 fields，无损）。
    ///
    /// 为什么不复制进样本：一条 50 层深栈 × 十万样本 = 五百万次字符串复制，
    /// 与 §17.3 的内存上界直接冲突；`entity_store/jfr.rs:340` 对 JFR 走的就是
    /// 同一条「栈单独成批」的既有做法。
    pub(crate) fn stack_record(&mut self, entry: &StackEntry, lineno: u64) -> ParsedRecord {
        let mut fields = vec![
            ("stack_id".to_string(), entry.stack_id.clone()),
            ("depth".to_string(), entry.frames.len().to_string()),
            (
                "chain_order".to_string(),
                ChainOrder::RootFirst.label().to_string(),
            ),
        ];
        fields.extend(entry.profile.fields());
        fields.extend(
            entry
                .frames
                .iter()
                .enumerate()
                .map(|(index, frame)| (format!("frame[{index}]"), frame.clone())),
        );
        self.event_record(
            record_type::PROFILE_STACK_TRACE,
            0,
            1,
            lineno,
            fields,
            RecordQuality::verified(),
        )
    }

    /// §8.3 第 3/4/5/8 项：样本记录（权重 + 栈引用 + 线程归属证据）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_record(
        &mut self,
        collapse: &crate::grammar::Collapse<'_>,
        stack_id: &str,
        thread_hint: Option<&str>,
        byte_start: u64,
        byte_end: u64,
        lineno: u64,
        weight: Option<u64>,
    ) -> ParsedRecord {
        let reference = self.reference(byte_start, byte_end, lineno);
        let mut quality = RecordQuality::verified();
        if weight.is_none() {
            quality = quality.with_issue(ParseIssue::error(
                crate::pp_issue::WEIGHT_NOT_SUMMABLE,
                format!(
                    "权重列 `{}` 不是可相加的非负整数，本样本未进入权重合计（§8.4）",
                    collapse.weight_raw
                ),
            ));
        } else if self.profile_type == DeclaredProfileType::Undeclared {
            // 类型未声明不影响这条样本自身能不能入账，但必须让它带着不确定性走
            quality = quality.with_issue(ParseIssue::warning(
                crate::pp_issue::PROFILE_TYPE_UNDECLARED,
                "collapsed 不含采样事件类型，profile_type 未由调用方声明，跨源相加将被拒绝",
            ));
        }
        let attribution = match (self.thread_prefix, thread_hint) {
            (true, Some(_)) => "DECLARED_PREFIX",
            (true, None) => "EMPTY_AFTER_PREFIX",
            (false, _) => "UNDECIDED",
        };
        let payload = ProfileSamplePayload {
            sample_type: self.profile_type.label().to_string(),
            weight: weight.map(|value| value as i64),
            weight_unit: Some(self.weight_unit.label().to_string()),
            stack_id: Some(stack_id.to_string()),
            thread_hint: thread_hint.map(|hint| truncate_text(hint, 256)),
            thread_attribution: Some(attribution.to_string()),
        };
        ParsedRecord::new(
            self.next_id(),
            reference,
            record_type::PROFILE_SAMPLE,
            ParsedPayload::ProfileSample(payload),
            quality,
        )
    }

    /// §13.3 兜底：未识别行按原文保留，绝不静默丢弃。
    pub(crate) fn log_record(
        &mut self,
        text: &str,
        byte_start: u64,
        byte_end: u64,
        lineno: u64,
        scope: &str,
    ) -> ParsedRecord {
        let reference = self.reference(byte_start, byte_end, lineno);
        let quality = RecordQuality {
            state: QualityState::Observed,
            ..RecordQuality::default()
        }
        .with_issue(ParseIssue::warning(
            issue_codes::UNKNOWN_RECORD_TYPE,
            format!("{scope}该行不符合 collapsed 结构，已按原文保留"),
        ));
        ParsedRecord::new(
            self.next_id(),
            reference,
            record_type::LOG_LINE,
            ParsedPayload::Log(LogPayload {
                level: None,
                tags: Vec::new(),
                message: truncate_text(text, 512),
            }),
            quality,
        )
    }
}

/// 权重是否可入账（负数、`inf`、`NaN`、小数全部拒绝——§8.4）。
pub fn summable_weight(token: &WeightToken) -> Option<u64> {
    match token {
        WeightToken::Integer(value) if *value >= 0 => Some(*value as u64),
        WeightToken::Decimal(value)
            if value.fract() == 0.0 && *value >= 0.0 && value.is_finite() =>
        {
            Some(*value as u64)
        }
        _ => None,
    }
}

/// 把一行的链按线程前缀声明切开。
///
/// 返回 `(线程提示, 帧链)`：未声明前缀时线程提示为 `None`、整串都是帧。
/// 这里不做任何「这个 token 看起来像线程名」的启发式，理由见模块头第 2 条。
pub fn split_thread_prefix<'a>(
    chain: &[&'a str],
    declared: bool,
) -> (Option<&'a str>, Vec<&'a str>) {
    if declared && !chain.is_empty() {
        // 声明了 `-t`，首段就是线程名——即使整行只有一个段也不能把它退回成帧：
        // 否则调用方的声明会在单帧行上静默失效，帧链会被多算一帧。
        (Some(chain[0]), chain[1..].to_vec())
    } else {
        (None, chain.to_vec())
    }
}

/// 栈去重表查询：命中已有链时复用 `stack_id`，否则登记新链。
///
/// 返回 `(stack_id, 是否新登记)`。键取帧链的**规范化拼接**（用 `\0` 连接，
/// 避免帧内含 `;` 时两条不同链撞键）。
pub fn intern_chain(
    chains: &mut std::collections::HashMap<String, String>,
    frames: &[String],
    next_seq: u64,
) -> (String, bool) {
    let key = frames.join("\0");
    match chains.get(&key) {
        Some(existing) => (existing.clone(), false),
        None => {
            let id = format!("stk-{}", chains.len() + 1);
            let _ = next_seq;
            chains.insert(key, id.clone());
            (id, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar::collapse_line;
    use jpa_parser_core::ParseOptions;
    #[test]
    fn declared_values_are_parsed_case_insensitively_and_never_guessed() {
        assert_eq!(
            DeclaredProfileType::parse("CPU"),
            Some(DeclaredProfileType::Cpu)
        );
        assert_eq!(
            DeclaredProfileType::parse("wall-clock"),
            Some(DeclaredProfileType::Wall)
        );
        assert_eq!(
            DeclaredProfileType::parse("itimer"),
            Some(DeclaredProfileType::Cpu)
        );
        // 文件名含 cpu 不等于声明了 cpu
        assert_eq!(DeclaredProfileType::parse("profile-cpu-run1"), None);
        assert_eq!(
            DeclaredWeightUnit::parse("ns"),
            Some(DeclaredWeightUnit::Nanos)
        );
        assert_eq!(DeclaredWeightUnit::parse("counts"), None);
    }

    #[test]
    fn labels_are_stable_across_all_variants() {
        let types: Vec<&str> = DeclaredProfileType::ALL
            .iter()
            .map(|value| value.label())
            .collect();
        assert_eq!(
            types,
            vec!["CPU", "WALL", "ALLOCATION", "LOCK", "UNDECLARED"]
        );
        let units: Vec<&str> = DeclaredWeightUnit::ALL
            .iter()
            .map(|value| value.label())
            .collect();
        assert_eq!(units, vec!["NANOS", "SAMPLES", "BYTES", "UNKNOWN"]);
    }

    #[test]
    fn only_non_negative_summable_weights_enter_the_total() {
        assert_eq!(summable_weight(&WeightToken::Integer(7)), Some(7));
        assert_eq!(summable_weight(&WeightToken::Integer(-1)), None);
        assert_eq!(summable_weight(&WeightToken::Decimal(3.0)), Some(3));
        assert_eq!(summable_weight(&WeightToken::Decimal(1.5)), None);
        assert_eq!(summable_weight(&WeightToken::Decimal(f64::INFINITY)), None);
        assert_eq!(summable_weight(&WeightToken::Decimal(f64::NAN)), None);
        assert_eq!(summable_weight(&WeightToken::NotNumeric), None);
    }

    #[test]
    fn thread_prefix_splitting_is_declared_not_inferred() {
        let chain = ["worker-1", "task", "compute"];
        let (hint, frames) = split_thread_prefix(&chain, true);
        assert_eq!(hint, Some("worker-1"));
        assert_eq!(frames, vec!["task", "compute"]);
        // 未声明：整串都是帧，线程归属保持 UNDECIDED
        let (hint, frames) = split_thread_prefix(&chain, false);
        assert_eq!(hint, None);
        assert_eq!(frames.len(), 3);
        // 声明了就一律兑现：单段行 `main 5` 在 `-t` 产物里是「线程 main，
        // 栈为空」。把它退回成帧等于让调用方的声明在一部分行上静默失效，
        // 且会把栈深多算一帧。空栈由调用方按「前缀后无帧」留原文，不造记录。
        let single = ["main"];
        let (hint, frames) = split_thread_prefix(&single, true);
        assert_eq!(hint, Some("main"));
        assert!(frames.is_empty());
    }

    #[test]
    fn chain_interning_is_deduplicated_and_frames_are_not_lost() {
        let mut table = std::collections::HashMap::new();
        let a = vec!["main".to_string(), "a".to_string()];
        let b = vec!["main".to_string(), "b".to_string()];
        let (id_a, fresh) = intern_chain(&mut table, &a, 0);
        assert!(fresh);
        assert_eq!(id_a, "stk-1");
        let (again, fresh) = intern_chain(&mut table, &a, 0);
        assert!(!fresh);
        assert_eq!(again, id_a, "同一链必须复用同一 stack_id");
        let (id_b, _) = intern_chain(&mut table, &b, 0);
        assert_ne!(id_a, id_b);
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn semicolon_inside_a_frame_does_not_collide_the_intern_key() {
        let mut table = std::collections::HashMap::new();
        let one = intern_chain(&mut table, &["a;b".to_string(), "c".to_string()], 0).0;
        let two = intern_chain(&mut table, &["a".to_string(), "b;c".to_string()], 0).0;
        assert_ne!(one, two, "`a;b;c` 的两种切法必须是不同栈");
    }

    #[test]
    fn stack_record_carries_every_frame_in_order() {
        let frames = vec!["main".to_string(), "a".to_string(), "b".to_string()];
        let entry = StackEntry {
            stack_id: "stk-1".to_string(),
            frames: frames.clone(),
            profile: ChainProfile::of(frames.iter().map(String::as_str)),
        };
        let mut session = fixture_session();
        let record = session.stack_record(&entry, 3);
        assert_eq!(record.record_type, record_type::PROFILE_STACK_TRACE);
        let owned = owned_fields(&record);
        assert_eq!(owned.iter().find(|(k, _)| k == "depth").unwrap().1, "3");
        for (index, frame) in frames.iter().enumerate() {
            let value = owned
                .iter()
                .find(|(k, _)| k == &format!("frame[{index}]"))
                .unwrap()
                .1
                .clone();
            assert_eq!(value, *frame);
        }
    }

    #[test]
    fn undeclared_profile_type_is_recorded_as_an_issue_not_as_cpu() {
        let mut session = fixture_session();
        session.profile_type = DeclaredProfileType::Undeclared;
        let collapse = collapse_line("main;a 5").unwrap();
        let record = session.sample_record(&collapse, "stk-1", None, 0, 10, 1, Some(5));
        let payload = sample_payload(&record);
        assert_eq!(
            payload.sample_type, "UNDECLARED",
            "未声明必须写成 UNDECLARED，不得默认 CPU"
        );
        assert_eq!(payload.thread_attribution.as_deref(), Some("UNDECIDED"));
        assert!(payload.thread_hint.is_none());
        assert!(record
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == crate::pp_issue::PROFILE_TYPE_UNDECLARED));
    }

    #[test]
    fn non_summable_weight_is_a_blocking_issue_not_a_zero() {
        let mut session = fixture_session();
        let collapse = collapse_line("main;a -3").unwrap();
        let record = session.sample_record(&collapse, "stk-1", None, 0, 10, 1, None);
        assert!(record.quality.has_blocking_issue());
        assert_eq!(record.quality.label(), "PARTIAL");
        let payload = sample_payload(&record);
        assert_eq!(payload.weight, None, "非法权重必须是 None，不能是 0");
        assert!(
            record
                .quality
                .issues
                .iter()
                .any(|issue| issue.message.contains("-3")),
            "权重原文必须能在问题文本里被复核"
        );
    }

    #[test]
    fn declared_prefix_lands_in_the_payload_not_in_the_stack() {
        let mut session = fixture_session();
        session.thread_prefix = true;
        let collapse = collapse_line("worker-1;task;compute 20").unwrap();
        let (hint, frames) = split_thread_prefix(&collapse.chain, true);
        assert_eq!(frames.len(), 2);
        let record = session.sample_record(&collapse, "stk-1", hint, 0, 20, 3, Some(20));
        let payload = sample_payload(&record);
        assert_eq!(payload.thread_hint.as_deref(), Some("worker-1"));
        assert_eq!(
            payload.thread_attribution.as_deref(),
            Some("DECLARED_PREFIX")
        );
        assert_eq!(payload.weight, Some(20));
        assert_eq!(payload.stack_id.as_deref(), Some("stk-1"));
    }

    fn owned_fields(record: &ParsedRecord) -> Vec<(String, String)> {
        match &record.payload {
            ParsedPayload::JvmEvent(event) => event.fields.clone(),
            other => panic!("expected an event payload, got {other:?}"),
        }
    }

    fn sample_payload(record: &ParsedRecord) -> ProfileSamplePayload {
        match &record.payload {
            ParsedPayload::ProfileSample(payload) => payload.clone(),
            other => panic!("expected a profile-sample payload, got {other:?}"),
        }
    }

    fn fixture_session() -> Session {
        Session {
            options_fingerprint: ParseOptions::default().fingerprint(),
            source_id: "src".to_string(),
            format_version: "collapsed-1".to_string(),
            thread_prefix: false,
            profile_type: DeclaredProfileType::Cpu,
            weight_unit: DeclaredWeightUnit::Samples,
            seq: 0,
            tally: Tally::default(),
            issues: Vec::new(),
            chains: std::collections::HashMap::new(),
        }
    }
}
