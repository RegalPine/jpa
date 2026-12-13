//! 两遍流式扫描（WP-P5-003；`JPA-03-007` §6.3 四条禁止、§6.4 两阶段、§6.5 检查点、
//! §8.5 六类引用完整性、§11.5 七项预算）。
//!
//! ## 为什么必须是两遍
//!
//! §6.4 把 heap 解析切成「①结构 + 基础索引 ②引用关系构建」两个阶段，根因是
//! HPROF 的**字段边界依赖全量类元数据**：`INSTANCE_DUMP` 只带一段无类型的字节，
//! 要切出字段就必须拿到该类沿父类链拼起来的字段声明表，而 HotSpot 不保证
//! `CLASS_DUMP` 先于 `INSTANCE_DUMP` 出现。单遍解析只有两种坏选择：猜（静默错数据）
//! 或全部标未解析（等于没交付）。因此默认路径是：
//!
//! ```text
//! 第一遍  文件头 → 顶层记录 → 子记录测长 → 两级索引（类表 / 对象表 / root 集）
//!         ——不产出任何记录，只留索引与账目
//! 第二遍  重开输入 → 同样的遍历 → 按已完整的类表展开字段值 → BatchWriter 流式交付
//! ```
//!
//! 代价说清楚：读两遍磁盘。换来的是字段边界正确、记录里的 `class_name` 与字段
//! `name` 是解析出来的而不是编的，以及 `counts` 与 `metadata.records_total` 天然对齐
//! （只有第二遍写 Sink）。
//!
//! ## 不可重启输入（`ParserInput::Stream`）的降级
//!
//! 流没有第二遍可跑。此时走**单遍模式**：边建索引边产出记录，实例字段一律保持
//! [`HprofInstanceDump::layout_partial`] = true 并带 `ONE_PASS_LAYOUT_UNRESOLVED`
//! issue，`confidence_limit` 写明「字段级引用未经第二遍展开」。这比伪造边界诚实，
//! 也是 [`crate::descriptor::ParserCapabilities::streaming`] 与
//! [`crate::descriptor::ParserCapabilities::requires_index`] 同时为真的原因——
//! `streaming` 说的是「不会整文件读入」，不是「单遍即可得全量」。
//!
//! ## 窗口协议（§6.3「不得把整个文件读入内存」+「不得为每条记录创建大量临时对象」）
//!
//! 段内维护一块滑动窗口 `window`，不变量是
//! `stream.offset() == window_base + window.len()`，且 `remaining`（段内未消费字节）
//! 始终 ≥ `window.len()`。[`crate::heap_records::measure`] 的三态结论直接对应三种动作：
//!
//! | 结论 | 动作 |
//! |---|---|
//! | [`Measured::NeedMore`] | 按 `max(need, GROW_STEP)` 扩容后重试（避免逐字节 O(n²)） |
//! | [`Measured::Whole`] | 补满窗口 → 解析 → `drain(..total)` |
//! | [`Measured::Skippable`] | 只把头部留在窗口里 → 解析头 → `skip_bytes(data_len)`，**元素数据永不进内存** |
//! | `Err(Truncated/Budget/Invalid)` | 中止本段：记 issue + 跳过段内剩余字节，让下一条顶层记录重新对齐（§7.4 第 10 项的失败恢复） |
//!
//! 窗口之外只有两处瞬时分配：被 `total` 截出的实例字段区（仅在需要展开字段时），以及
//! 交给 Sink 的 [`ParsedRecord`] 本身——后者是所有解析器共有的交付形态。
//!
//! ## §11.5 七项预算的落点（逐项，不笼统说「受资源控制」）
//!
//! | 预算 | 落点 |
//! |---|---|
//! | 最大内存 | [`crate::index::Budget`] 吃 `memory_limit_bytes` 的 [`INDEX_BUDGET_PERMILLE`]；窗口另受 [`MAX_SUBRECORD_BYTES`] 约束 |
//! | 最大 CPU | 两遍线性复杂度 + [`ParseOptions::is_cancelled`] 协作式退出（每条顶层记录一次检查） |
//! | 最大磁盘 | 本 crate 不写盘（落库属 `data-access`），**不适用**——见 `lib.rs` 的能力注释 |
//! | 最大时长 | 同 `is_cancelled`；[`Checkpoint`] 让外部监督者能读到「走到哪了」从而安全取消 |
//! | 最大对象数 | 第二级索引预算耗尽即停止插入并置 [`HprofIndex::index_exhausted`] |
//! | 最大引用数 | 引用边**不驻留**：逐条边计数后立即丢弃，只有四分解计数留在账上 |
//! | 最大单记录长度 | 顶层走 `RecordStream::next(max_record_size)`；子记录走 [`MAX_SUBRECORD_BYTES`] |
//!
//! ## 为什么 `input_sha256` 是 `None`
//!
//! §19.3 要可重复性指纹，§6.3 禁止整文件读入——两条在 HPROF 上直接冲突（GB 级 dump
//! 做全量哈希等于把文件再过一遍）。这里选择**遵守 §6.3**，把校验状态放进
//! [`Checkpoint::validation`]（`header-only`）并用 `NO_INPUT_HASH` issue 显式声明缺了
//! 什么，而不是悄悄填一个只覆盖头部的值冒充文件哈希。

use std::io::Read;

use jpa_kernel::{Timestamp, U64Range};
use jpa_parser_core::{
    issue_codes, BatchWriter, HeapRecordDetail, HeapRecordPayload, HprofFieldDescriptor,
    HprofLoadClass, OutcomeCounts, ParseIssue, ParseMetadata, ParseOptions, ParseReport, ParseSink,
    ParsedPayload, ParsedRecord, ParserError, ParserInput, ParserResult, RawPayloadReference,
    RecordQuality, SourceReference, VersionSupport,
};

use crate::heap_records::{
    expand_instance_fields, instance_header_len, measure, parse_primitive_array_header,
    parse_subrecord, HeapSubRecord, Measured, GROW_STEP,
};
use crate::identifier::{is_object_type, Halt, IdentifierSize};
use crate::index::{Budget, HprofIndex, NodeKind, ObjectEntry, DEPTH_UNKNOWN};
use crate::records::{tag_name, RecordStream, TopRecord};
use crate::{hprof_issue, HprofHeaderVersion, HPROF_FORMAT, HPROF_PARSER_ID, HPROF_PARSER_VERSION};

/// 索引预算占 `memory_limit_bytes` 的千分比。
///
/// 留出 25% 给窗口、批缓冲与 [`ParsedRecord`] 本身（单条 688 字节，`batch_size` 默认
/// 上千条就是 MB 级）。宁可让索引提前降级，也不要「索引刚好填满、批缓冲把进程挤爆」。
pub const INDEX_BUDGET_PERMILLE: u64 = 750;

/// 单条 heap 子记录允许进入窗口的最大字节数。
///
/// 顶层记录的 `max_record_size` 管的是整段（`HEAP_DUMP_SEGMENT` 可达 GB 级），子记录
/// 必须另有一道闸：一个声明了 4 GB 字段区的 `INSTANCE_DUMP` 只可能是畸形长度。
pub const MAX_SUBRECORD_BYTES: u64 = 64 * 1024 * 1024;

/// 每多少个 heap 段落一次 §6.5 检查点。
///
/// 取 16 而不是每段一次：真实 dump 的段数可达数千，每段一条 issue 会把
/// `report.issues` 变成日志洪水，反而盖掉真正的降级信息。
pub const CHECKPOINT_EVERY_SEGMENTS: u64 = 16;

/// 索引预算的具体字节数。
pub fn index_budget(options: &ParseOptions) -> u64 {
    options
        .memory_limit_bytes
        .saturating_mul(INDEX_BUDGET_PERMILLE)
        / 1_000
}

/// 引用边四分解计数。
///
/// 字段名与口径**逐字对齐** `tests/fixtures/scripts/hprof-census.py` 的
/// `edges_instance / edges_object_array / edges_static / edges_class_link`
/// （P3 **D-36** 的词表纪律：口径不一致会让活体对照全线误判）。三条已核对的细节：
/// 对象数组只计**非 null** 元素、实例字段只计 `type == object && value != 0`、
/// `class_link` 含 super / loader / signers / protectionDomain 四项非零目标。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeCounts {
    /// 实例字段引用边
    pub instance_field: u64,
    /// 对象数组元素引用边
    pub object_array: u64,
    /// 类静态字段引用边
    pub static_field: u64,
    /// 类结构边（父类 / 加载器 / signers / 保护域）
    pub class_link: u64,
}

impl EdgeCounts {
    /// 原始边总数（P5 入口 **R-50** 的 `raw`；= `resolved + dangling`）。
    pub const fn total(&self) -> u64 {
        self.instance_field + self.object_array + self.static_field + self.class_link
    }

    /// 合并另一份计数（保持可加性；本版本单线程确定序，此入口供对账与后续分片）。
    pub const fn merge(self, other: Self) -> Self {
        Self {
            instance_field: self.instance_field + other.instance_field,
            object_array: self.object_array + other.object_array,
            static_field: self.static_field + other.static_field,
            class_link: self.class_link + other.class_link,
        }
    }
}

/// §6.5 的六项安全检查点。
///
/// 它是**可观测性**接口而不是续跑接口：本轮没有实现「从检查点恢复解析」
/// （[`ParseOptions::resume_offset`] 对 HPROF 无效——段内子记录边界无法仅凭字节偏移
/// 重建，必须先跑完类表），因此 `capabilities.resumable` 保持 false。检查点的作用是让
/// 外部监督者能判断「卡在哪、走了多远、当前结论可不可信」，从而安全取消
/// （§11.5 的「暂停 / 取消 / 受控降级」三选一）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// 当前文件偏移
    pub file_offset: u64,
    /// 已解析记录数（顶层 + heap 子记录）
    pub records_parsed: u64,
    /// 当前解析阶段（`index` / `emit` / `single-pass`）
    pub stage: &'static str,
    /// 已完成索引分区数（HPROF 的分区 = 已扫完的 heap 段数）
    pub index_partitions_done: u64,
    /// 已观察对象数（§6.5 第 2 项）
    pub objects: u64,
    /// 已计量引用边总数（§6.5 第 3 项，四分解的和）
    pub edges: u64,
    /// 预算已用字节（§6.5 第 5 项）
    pub budget_used: u64,
    /// 累计 issue 数（§6.5 第 6 项）
    pub issues: u64,
    /// 数据集版本（本 crate 的解析器版本，与 `metadata.parser_version` 同值）
    pub dataset_version: &'static str,
    /// 校验状态（恒为 `header-only`：没有全文件哈希，见模块头）
    pub validation: &'static str,
}

impl Checkpoint {
    /// 稳定文本（写进 issue，便于日志侧正则提取 §6.5 六项字段）。
    ///
    /// 六项名称逐字对齐 §6.5：`segments / objects / edges / bytes / budget / issues`；
    /// `stage / dataset / validation` 作为辅助元信息附在后面。
    pub fn label(&self) -> String {
        format!(
            "segments={} objects={} edges={} bytes={} budget={} issues={} stage={} dataset={} validation={}",
            self.index_partitions_done,
            self.objects,
            self.edges,
            self.file_offset,
            self.budget_used,
            self.issues,
            self.stage,
            self.dataset_version,
            self.validation,
        )
    }
}

/// 扫描账目（两遍共用：第一遍的 issue 会带到第二遍）。
#[derive(Debug, Default)]
struct Tally {
    counts: OutcomeCounts,
    issues: Vec<ParseIssue>,
    top_records: u64,
    sub_records: u64,
    segments: u64,
    /// 已读但**不落库**的结构性顶层记录数（UTF8 / STACK_* / THREAD_* / HEAP_DUMP_END 等）
    structural: u64,
    aborted_segments: u64,
    truncated_segments: u64,
    unknown_tags: u64,
    edges: EdgeCounts,
    resolved_edges: u64,
    dangling_edges: u64,
    /// 因索引预算耗尽而**根本没去判定**的边数（M-6）。
    ///
    /// 少了这一项，预算耗尽的样本会把 `dangling_edges` 报成 0，而 0 在读者眼里
    /// 等于「引用完整」——实际是「没数」。
    unassessed_edges: u64,
    layout_partial: u64,
    last_byte: u64,
    first_bad: Option<u64>,
    cancelled: bool,
    exhausted: bool,
}

impl Tally {
    /// 记一次降级：同时保留「首个出错位置」用于 §18.3 第 5 项的受影响范围。
    fn note_bad(&mut self, at: u64) {
        self.first_bad = Some(self.first_bad.map_or(at, |first| first.min(at)));
    }
}

/// 一遍扫描的执行体。
///
/// 泛型参数是输入读取器：`ParserInput::reader()` 给出的 `Box<dyn Read + '_>`。
/// 两遍各构造一个 `Scanner`，因此两个借用互不重叠（这是不用闭包工厂的原因——
/// `impl Fn() -> R` 会把 `input` 的可变借用拖满整个函数体）。
struct Scanner<'o, R: Read> {
    stream: RecordStream<R>,
    index: HprofIndex,
    tally: Tally,
    options: &'o ParseOptions,
    source: SourceReference,
    idsize: IdentifierSize,
    /// 文件头声明的版本串（`metadata.format_version`）
    format: String,
    /// 文件头版本对应的档位（§6.2：未确认档位不得升成 Full）
    support: VersionSupport,
    /// 单遍模式（流式输入）：字段布局保持未展开
    one_pass: bool,
    /// 本遍是否持有**可写**索引（`false` = 索引是上一遍借来的，只读）。
    ///
    /// 这是 D-385 / M-3 的闸门。两遍扫描的第二遍走 `reuse_index` 复用第一遍建好的
    /// 索引，但 `handle_subrecord` 与顶层记录分支过去照样往里 `note_*`，于是
    /// `objects_observed`、`dropped_objects`、`integrity.unknown_classes` 与预算
    /// `used` 全按两遍累加。`dropped_objects` 伤得最重：第一遍把预算装满之后，
    /// 第二遍从头 charge 失败到底，连**已经索引**的对象也被追加成「丢弃」——
    /// 真实样本上报出的丢弃数因此比实际高一个量级，而丢弃数正是「对象表是否
    /// 完整」的唯一判据。
    index_writable: bool,
    window: Vec<u8>,
    seq: u64,
}

/// `Halt` → 「这次解析没法继续」的硬错误（仅用于文件头与顶层流彻底读不动的场合）。
fn fatal_error(halt: &Halt) -> ParserError {
    match halt {
        Halt::Truncated { at, want, got } => ParserError::CorruptedData(format!(
            "文件在偏移 {at} 处截断：需要 {want} 字节，实际只剩 {got}"
        )),
        Halt::Invalid { at, what } => {
            ParserError::InvalidFormat(format!("文件头非法（{what} @ 偏移 {at}）"))
        }
        Halt::Budget { at, needed, budget } => ParserError::ResourceLimitExceeded(format!(
            "偏移 {at} 处需要 {needed} 字节，预算只有 {budget}"
        )),
        Halt::SubrecordOverflow { at } => {
            ParserError::InvalidRecord(format!("偏移 {at} 的子记录长度溢出"))
        }
    }
}

/// `Halt` 的一句话说明（进 issue 文本，让降级原因可复核而不是只剩一个码）。
fn describe(halt: &Halt) -> String {
    match halt {
        Halt::Truncated { at, want, got } => format!("truncated@{at}：需要 {want} 只剩 {got}"),
        Halt::Invalid { at, what } => format!("{what}@{at}"),
        Halt::Budget { at, needed, budget } => {
            format!("长度溢出或超预算@{at}：需要 {needed} 只有 {budget}")
        }
        Halt::SubrecordOverflow { at } => format!("子记录长度溢出@{at}"),
    }
}

impl<'o, R: Read> Scanner<'o, R> {
    /// 打开输入并读文件头（失败即整次解析失败——没有可降级的数据）。
    fn open(
        reader: R,
        options: &'o ParseOptions,
        source_id: &str,
        budget: Budget,
        one_pass: bool,
    ) -> Result<Self, Halt> {
        let stream = RecordStream::open(reader)?;
        let header = stream.header();
        let idsize = header.identifier_size;
        let format = header.format.clone();
        // §6.2：版本尾未确认（不在 1.0.0~1.0.3）时按实验性处理，不得默认放行成 Full
        let support = HprofHeaderVersion::from_label(&format)
            .map(HprofHeaderVersion::support)
            .unwrap_or(VersionSupport::Experimental);
        let mut source = SourceReference::native(source_id, HPROF_PARSER_ID, HPROF_PARSER_VERSION);
        source.format_version = Some(format.clone());
        source.options_fingerprint = Some(options.fingerprint());
        Ok(Self {
            index: HprofIndex::new(idsize, budget),
            stream,
            tally: Tally::default(),
            options,
            source,
            idsize,
            format,
            support,
            one_pass,
            index_writable: true,
            window: Vec::new(),
            seq: 0,
        })
    }

    /// 换上一遍建好的索引（第二遍复用，不重建）。
    ///
    /// 复用即只读：上一遍已经把「观察过哪些对象/字符串/类」记完账，这一遍再记一次
    /// 就是把同一批对象数两遍（见字段 `index_writable` 的说明）。
    fn reuse_index(&mut self, index: HprofIndex) {
        self.index = index;
        self.index_writable = false;
    }

    /// 索引写入的唯一入口：借来索引的那一遍返回 `None`。
    ///
    /// **只挡「观察类」记账**（`note_*` 与按记录条数累加的 `integrity.unknown_classes`）。
    /// 只在展开字段那一遍才算得出的事实——`integrity.layout_mismatch` 是其一，它住在
    /// `writer.is_some()` 的分支里——不走这条路，否则会被整段丢掉。
    fn index_mut(&mut self) -> Option<&mut HprofIndex> {
        self.index_writable.then_some(&mut self.index)
    }

    fn take_index(&mut self) -> HprofIndex {
        std::mem::replace(
            &mut self.index,
            HprofIndex::new(self.idsize, Budget::new(0)),
        )
    }

    fn take_issues(&mut self) -> Vec<ParseIssue> {
        std::mem::take(&mut self.tally.issues)
    }

    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("hprof-{}", self.seq)
    }

    fn checkpoint(&self, stage: &'static str) -> Checkpoint {
        Checkpoint {
            file_offset: self.stream.offset(),
            records_parsed: self.tally.top_records + self.tally.sub_records,
            stage,
            index_partitions_done: self.tally.segments,
            objects: self.index.objects_observed,
            edges: self.tally.edges.total(),
            budget_used: self.index.budget_used(),
            issues: self.tally.issues.len() as u64,
            dataset_version: HPROF_PARSER_VERSION,
            validation: "header-only",
        }
    }

    /// 把一条记录交给 Sink；`writer = None` 表示本遍只建索引不落库。
    ///
    /// 计数口径沿用 `parser-gc-log/src/normalizer.rs:297` 的既有约定：一条记录只进
    /// **一个**桶——`quality.partial` 的记录进 `unknown`（它产出了，但结论不完全可信），
    /// 完整的进 `success`。同时进两个桶会让 `counts.total() > records_total`，
    /// `metadata` 的记录数对账直接失真。
    fn emit(
        &mut self,
        writer: &mut Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
        record_type: &str,
        payload: HeapRecordPayload,
        quality: RecordQuality,
        offset: u64,
        length: u64,
        at: &Timestamp,
    ) -> ParserResult<()> {
        let reference = self
            .source
            .clone()
            .with_bytes(offset, length)
            .with_record(self.tally.top_records + self.tally.sub_records);
        let record = ParsedRecord::new(
            self.next_id(),
            reference,
            record_type,
            ParsedPayload::HeapRecord(payload),
            quality,
        );
        let partial = record.is_partial();
        match writer {
            Some(sink) => {
                sink.push(record, at.clone())?;
                if partial {
                    self.tally.counts.unknown += 1;
                } else {
                    self.tally.counts.success += 1;
                }
            }
            None => drop(record),
        }
        Ok(())
    }

    /// 跑一遍。`writer` 为 `Some` 时同时落库（第二遍 / 单遍模式）。
    fn run(
        &mut self,
        mut writer: Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
        at: &Timestamp,
    ) -> ParserResult<()> {
        let stage = if writer.is_some() {
            if self.one_pass {
                "single-pass"
            } else {
                "emit"
            }
        } else {
            "index"
        };
        loop {
            if self.options.is_cancelled() {
                self.tally.cancelled = true;
                return Ok(());
            }
            let record = match self.stream.next(self.options.max_record_size) {
                Ok(None) => {
                    self.tally.exhausted = true;
                    return Ok(());
                }
                Ok(Some(record)) => record,
                Err(halt) => return Err(fatal_error(&halt)),
            };
            self.tally.top_records += 1;
            self.tally.last_byte = self.stream.offset();
            match record {
                TopRecord::Utf8 { key, text, .. } => {
                    if let Some(index) = self.index_mut() {
                        index.note_string(key, &text);
                    }
                    self.tally.structural += 1;
                }
                TopRecord::LoadClass(load) => {
                    if let Some(index) = self.index_mut() {
                        index.note_load_class(
                            load.class_object_key,
                            load.serial,
                            load.name_string_key,
                        );
                    }
                    if writer.is_some() {
                        self.emit_load_class(&load, &mut writer, at)?;
                    }
                }
                TopRecord::StackFrame(_)
                | TopRecord::StackTrace(_)
                | TopRecord::ThreadEvent(_)
                | TopRecord::UnloadClass { .. } => {
                    // 栈轨迹与线程事件属后续 WP（对象图不需要）；计入 structural 而不是
                    // 丢弃——否则「读了多少」与「交了多少」的差额无法解释（§18.3 第 1 项）。
                    self.tally.structural += 1;
                }
                TopRecord::HeapSegment {
                    length, payload_at, ..
                } => {
                    self.tally.segments += 1;
                    self.walk_segment(length, payload_at, &mut writer, at)?;
                    if self.tally.cancelled || self.tally.exhausted {
                        return Ok(());
                    }
                    if self.tally.segments % CHECKPOINT_EVERY_SEGMENTS == 0 {
                        let label = self.checkpoint(stage).label();
                        self.tally.issues.push(ParseIssue::info(
                            hprof_issue::CHECKPOINT,
                            format!("解析检查点：{label}"),
                        ));
                    }
                }
                TopRecord::HeapDumpEnd { .. } | TopRecord::Other { .. } => {
                    self.tally.structural += 1;
                }
                TopRecord::Unknown {
                    tag,
                    at: record_at,
                    length,
                } => {
                    // §3.4 第 5 条：未知记录必须**落库留痕**而不是 continue。
                    self.tally.unknown_tags += 1;
                    self.tally.note_bad(record_at);
                    self.tally.issues.push(ParseIssue::warning(
                        issue_codes::UNKNOWN_RECORD_TYPE,
                        format!(
                            "未知顶层记录 tag 0x{tag:02X}（偏移 {record_at}，声明长度 {length}）：已跳过并保留原始位置"
                        ),
                    ));
                    let payload = HeapRecordPayload {
                        object_id: format!("record@{record_at}"),
                        class_id: None,
                        shallow_size: None,
                        is_gc_root: false,
                        object_key: 0,
                        class_key: 0,
                        detail: Some(Box::new(HeapRecordDetail::Unmodeled(RawPayloadReference {
                            byte_offset: Some(record_at),
                            byte_length: Some(u64::from(length)),
                            type_tag: Some(format!("TOP_0x{tag:02X}")),
                            unknown_fields: Vec::new(),
                            digest: None,
                        }))),
                    };
                    self.emit(
                        &mut writer,
                        &format!("HPROF_{}", tag_name(tag)),
                        payload,
                        RecordQuality::verified().partial("顶层记录类型未建模，仅保留原始位置"),
                        record_at,
                        u64::from(length),
                        at,
                    )?;
                }
                TopRecord::TooLarge {
                    tag,
                    at: record_at,
                    length,
                    budget,
                } => {
                    self.tally.counts.failed += 1;
                    self.tally.note_bad(record_at);
                    if let Some(sink) = writer.as_mut() {
                        sink.mark_dropped(1);
                    }
                    self.tally.issues.push(ParseIssue::error(
                        issue_codes::RESOURCE_LIMIT_EXCEEDED,
                        format!(
                            "{} 记录声明长度 {length} 超过单记录上限 {budget}（偏移 {record_at}）：已跳过，未按声明量分配内存",
                            tag_name(tag)
                        ),
                    ));
                }
                TopRecord::MalformedBody {
                    tag,
                    at: record_at,
                    length,
                    reason,
                } => {
                    self.tally.counts.failed += 1;
                    self.tally.note_bad(record_at);
                    if let Some(sink) = writer.as_mut() {
                        sink.mark_dropped(1);
                    }
                    let code = match &reason {
                        Halt::Truncated { .. } => issue_codes::FILE_TRUNCATED,
                        _ => issue_codes::INVALID_RECORD_LENGTH,
                    };
                    self.tally.issues.push(ParseIssue::error(
                        code,
                        format!(
                            "{} 记录（偏移 {record_at}，声明长度 {length}）体解析失败：{}；已按声明长度对齐并继续",
                            tag_name(tag),
                            describe(&reason)
                        ),
                    ));
                }
            }
        }
    }

    /// 顶层 `LOAD_CLASS` 落库（类名的唯一权威来源，§7.2）。
    fn emit_load_class(
        &mut self,
        load: &crate::records::LoadClassRecord,
        writer: &mut Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
        at: &Timestamp,
    ) -> ParserResult<()> {
        let name = self
            .index
            .string_of(load.name_string_key)
            .map(str::to_string);
        let resolved = name.is_some();
        let payload = HeapRecordPayload {
            object_id: load.class_object_key.to_string(),
            class_id: name.clone(),
            // 类对象没有 HPROF 给出的 shallow 值（对象头口径属分析层，§7.6）
            shallow_size: None,
            is_gc_root: self.is_root(load.class_object_key),
            object_key: load.class_object_key,
            class_key: 0,
            detail: Some(Box::new(HeapRecordDetail::LoadClass(HprofLoadClass {
                class_key: load.class_object_key,
                class_serial: load.serial,
                stack_serial: load.stack_serial,
                name_string_key: load.name_string_key,
                name,
                source_record_offset: load.at,
            }))),
        };
        let quality = if resolved {
            RecordQuality::verified()
        } else {
            RecordQuality::verified()
                .partial("类名 string id 未解析（字符串表未覆盖该 id 或被预算裁掉）")
        };
        let length = 9 + 4 + 4 + self.idsize.bytes() as u64 * 2;
        self.emit(
            writer,
            "HPROF_LOAD_CLASS",
            payload,
            quality,
            load.at,
            length,
            at,
        )
    }

    /// 该 objId 是否已被至少一条 root 记录指向。
    fn is_root(&self, object_key: u64) -> bool {
        self.index
            .objects()
            .get(&object_key)
            .is_some_and(|entry| entry.is_gc_root)
    }

    /// 遍历一个 heap 段（§6.3 的分块入口）。
    fn walk_segment(
        &mut self,
        length: u32,
        payload_at: u64,
        writer: &mut Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
        at: &Timestamp,
    ) -> ParserResult<()> {
        // §6.3 窗口不变量：`stream.offset() == base + window.len()`，且
        // `window.len() ≤ remaining`。一旦 `pull` 超出 `remaining`，游标就跨到
        // 下一条顶层记录（JDK 21 实测：首个 HEAP_DUMP_SEGMENT 只有 22 KiB，
        // `pull(GROW_STEP=8 KiB)` 会把下一段的头部吸进窗口，段尾 drain 剩 N 个
        // 字节被 `window.clear()` 当空气抛掉，顶层流随后在 `tag 0x00` 处错位）。
        // 所以所有 `pull(want)` 都以 `remaining - window.len()` 为上限。`pull_capped`
        // 在 cap=0 时返回 `Ok(true)`——窗口已满即为「读到位」，不是截断。
        self.window.clear();
        let mut base = payload_at;
        let mut remaining = u64::from(length);
        loop {
            if remaining == 0 {
                return Ok(());
            }
            if self.window.is_empty() && !self.pull_capped(1, remaining)? {
                return self.report_truncated(base, "读不到下一条子记录的 tag", writer);
            }
            match measure(&self.window, remaining, base, self.idsize) {
                Ok(Measured::NeedMore { need }) => {
                    if !self.pull_capped(need.max(GROW_STEP), remaining)? {
                        return self.report_truncated(base, "子记录测长所需的字节读不满", writer);
                    }
                }
                Ok(Measured::Whole { total }) => {
                    if total > MAX_SUBRECORD_BYTES {
                        return self.skip_oversized(base, total, writer);
                    }
                    while (self.window.len() as u64) < total {
                        let gap =
                            usize::try_from(total - self.window.len() as u64).unwrap_or(usize::MAX);
                        if !self.pull_capped(gap.max(GROW_STEP), remaining)? {
                            return self.report_truncated(
                                base,
                                &format!("子记录读不满声明长度 {total}"),
                                writer,
                            );
                        }
                    }
                    let taken = usize::try_from(total).unwrap_or(self.window.len());
                    // 实例字段区先截出来：`handle_sub` 需要 `&mut self`，
                    // 直接借用 `self.window` 会形成冲突。只有「需要展开字段的实例」付这一次分配。
                    let fields = self.instance_field_bytes(&self.window[..taken], writer)?;
                    let parsed = parse_subrecord(&self.window[..taken], base, self.idsize);
                    match parsed {
                        Ok(sub) => {
                            self.handle_sub(&sub, fields.as_deref(), base, total, writer, at)?;
                        }
                        Err(reason) => return self.abort_segment(base, remaining, &reason),
                    }
                    self.window.drain(..taken);
                    base += total;
                    remaining -= total;
                    self.tally.sub_records += 1;
                    self.tally.last_byte = base;
                }
                Ok(Measured::Skippable { header, data_len }) => {
                    while (self.window.len() as u64) < header {
                        if !self.pull_capped(GROW_STEP, remaining)? {
                            return self.report_truncated(
                                base,
                                &format!("数组头部读不满（需要 {header} 字节）"),
                                writer,
                            );
                        }
                    }
                    let taken = usize::try_from(header).unwrap_or(self.window.len());
                    let parsed =
                        parse_primitive_array_header(&self.window[..taken], base, self.idsize);
                    match parsed {
                        Ok(array) => {
                            let sub = HeapSubRecord::Primitive(array);
                            self.handle_sub(&sub, None, base, header, writer, at)?;
                        }
                        Err(reason) => return self.abort_segment(base, remaining, &reason),
                    }
                    self.window.drain(..taken);
                    base += header;
                    remaining -= header;
                    // 元素数据永不进内存（§7.5 按需解析）
                    if remaining >= data_len {
                        // 关键：窗口里可能已经缓冲了部分甚至全部数据字节（`pull(GROW_STEP)`
                        // 一次读 8 KiB），必须先吃窗口再向流请求剩余，否则会把窗口里的字节
                        // 当空气，把游标推到段末尾之后——表现是「数组元素数据读不满」。
                        let in_window = (self.window.len() as u64).min(data_len);
                        self.window.drain(..in_window as usize);
                        let rest = data_len - in_window;
                        if rest > 0 {
                            match self.stream.skip_bytes(rest) {
                                Ok(skipped) if skipped == rest => {}
                                _ => {
                                    self.tally.truncated_segments += 1;
                                    self.tally.note_bad(base);
                                    self.tally.issues.push(ParseIssue::error(
                                        issue_codes::FILE_TRUNCATED,
                                        format!("数组元素数据读不满（声明 {data_len} 字节）"),
                                    ));
                                    self.tally.exhausted = true;
                                    return Ok(());
                                }
                            }
                        }
                        base += data_len;
                        remaining -= data_len;
                    } else {
                        self.tally.truncated_segments += 1;
                        self.tally.note_bad(base);
                        self.tally.issues.push(ParseIssue::error(
                            issue_codes::FILE_TRUNCATED,
                            format!(
                                "数组声明的 {data_len} 字节数据超出段剩余 {remaining}：中止本段"
                            ),
                        ));
                        return Ok(());
                    }
                    self.tally.sub_records += 1;
                    self.tally.last_byte = base;
                }
                Err(reason) => return self.abort_segment(base, remaining, &reason),
            }
        }
    }

    /// 往窗口里补最多 `want` 字节，**同时以 `remaining` 为硬上限**——不得越过段边界。
    ///
    /// 若 `window.len() == remaining`，返回 `Ok(true)`（窗口已满即「读到位」）。
    /// `Ok(false)` 只在「窗口未满且流读不到更多」时给出，此时调用方判定截断。
    fn pull_capped(&mut self, want: usize, remaining: u64) -> ParserResult<bool> {
        debug_assert!(
            (self.window.len() as u64) <= remaining,
            "walk_segment 的不变量 window.len() ≤ remaining 被破坏"
        );
        let cap = usize::try_from(remaining - self.window.len() as u64).unwrap_or(usize::MAX);
        if cap == 0 {
            return Ok(true);
        }
        self.pull(want.min(cap))
    }

    /// 往窗口里补最多 `want` 字节；`false` = 读不到更多了（截断）。
    ///
    /// 复用 `window` 的容量：`resize` + `truncate` 而不是每轮新建 `Vec`，
    /// 这是 §6.3「不得为每条记录创建大量临时对象」在窗口层面的落法。
    fn pull(&mut self, want: usize) -> ParserResult<bool> {
        let start = self.window.len();
        // want 可以来自畸形的声明长度；上限由调用方的 MAX_SUBRECORD_BYTES 把住，
        // 这里再兜一层 usize 溢出（32 位平台上 `gap` 可能是 usize::MAX）。
        let end = start.saturating_add(want.min(MAX_SUBRECORD_BYTES as usize));
        self.window.resize(end, 0);
        match self.stream.read_into(&mut self.window[start..]) {
            Ok(0) => {
                self.window.truncate(start);
                Ok(false)
            }
            Ok(n) => {
                self.window.truncate(start + n);
                Ok(true)
            }
            Err(_) => {
                self.window.truncate(start);
                Ok(false)
            }
        }
    }

    /// 实例字段区：`[header, header + instance_data_length)`。
    ///
    /// 只在「本遍要落库」且「不是单遍模式」时截取——单遍模式根本不展开字段，
    /// 纯建索引的那一遍也不需要，两条都省掉这次拷贝。
    fn instance_field_bytes(
        &self,
        buf: &[u8],
        writer: &Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
    ) -> ParserResult<Option<Vec<u8>>> {
        if writer.is_none() || self.one_pass {
            return Ok(None);
        }
        let Some(&tag) = buf.first() else {
            return Ok(None);
        };
        if tag != crate::heap_records::heap_tag::INSTANCE_DUMP
            && tag != crate::heap_records::heap_tag::GC_UNREACHABLE
        {
            return Ok(None);
        }
        let prefix = instance_header_len(self.idsize.bytes());
        // `instance_header_len` = 1 tag + id + 4 stack + id + 4 length ——
        // 长度字段位于 header 的**尾部**（`prefix - 4..prefix`），不是尾部之后。读错
        // 一位会把字段区的首字节当成长度（真件里造成全量实例只展开 1 个字段）。
        let Some(declared) = buf.get(prefix.saturating_sub(4)..prefix) else {
            return Ok(None);
        };
        let length =
            u32::from_be_bytes([declared[0], declared[1], declared[2], declared[3]]) as usize;
        let start = prefix;
        let end = (prefix + length).min(buf.len());
        if end <= start {
            return Ok(Some(Vec::new()));
        }
        Ok(Some(buf[start..end].to_vec()))
    }

    /// 长度成立但过大：按声明边界跳过并显式声明未解析（§3.6 第 4 条）。
    fn skip_oversized(
        &mut self,
        base: u64,
        total: u64,
        writer: &mut Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
    ) -> ParserResult<()> {
        self.tally.counts.skipped += 1;
        self.tally.note_bad(base);
        if let Some(sink) = writer.as_mut() {
            sink.mark_dropped(1);
        }
        self.tally.issues.push(ParseIssue::warning(
            issue_codes::RESOURCE_LIMIT_EXCEEDED,
            format!(
                "偏移 {base} 的子记录长度 {total} 超过窗口上限 {MAX_SUBRECORD_BYTES}：已按边界跳过，未解析其内容"
            ),
        ));
        let in_window = self.window.len() as u64;
        if in_window >= total {
            let taken = usize::try_from(total).unwrap_or(self.window.len());
            self.window.drain(..taken);
            return Ok(());
        }
        self.window.clear();
        if self.stream.skip_bytes(total - in_window).is_err() {
            self.tally.truncated_segments += 1;
            self.tally.issues.push(ParseIssue::error(
                issue_codes::FILE_TRUNCATED,
                "跳过超大子记录时到达文件末尾",
            ));
            self.tally.exhausted = true;
        }
        Ok(())
    }

    /// 段内失败恢复：记降级 + 跳过段内剩余字节，让下一条顶层记录的边界重新对齐。
    fn abort_segment(&mut self, base: u64, remaining: u64, reason: &Halt) -> ParserResult<()> {
        self.tally.aborted_segments += 1;
        self.tally.note_bad(base);
        let code = match reason {
            Halt::Truncated { .. } => issue_codes::FILE_TRUNCATED,
            Halt::Invalid { .. } => issue_codes::UNKNOWN_RECORD_TYPE,
            _ => issue_codes::INVALID_RECORD_LENGTH,
        };
        self.tally.issues.push(ParseIssue::error(
            code,
            format!(
                "偏移 {base} 的子记录无法定长（{}）：中止本段并跳过剩余 {} 字节",
                describe(reason),
                remaining
            ),
        ));
        // 子记录没有长度字段 ⇒ 无法在本段内继续定位，只能整段弃掉
        let left = remaining.saturating_sub(self.window.len() as u64);
        self.window.clear();
        if left > 0 && self.stream.skip_bytes(left).is_err() {
            self.tally.truncated_segments += 1;
            self.tally.issues.push(ParseIssue::error(
                issue_codes::FILE_TRUNCATED,
                "中止段后跳过剩余字节时到达文件末尾：后续记录无法定位",
            ));
            self.tally.exhausted = true;
        }
        Ok(())
    }

    /// 段内读到文件末尾（不是段本身坏，而是输入断了）。
    fn report_truncated(
        &mut self,
        base: u64,
        why: &str,
        _writer: &mut Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
    ) -> ParserResult<()> {
        self.tally.truncated_segments += 1;
        self.tally.note_bad(base);
        self.tally.issues.push(ParseIssue::error(
            issue_codes::FILE_TRUNCATED,
            format!("段在偏移 {base} 处提前结束：{why}"),
        ));
        self.tally.exhausted = true;
        Ok(())
    }

    /// 处理一条子记录：先更新索引（**只有建索引那一遍写**，见 `index_mut`），再按模式落库。
    fn handle_sub(
        &mut self,
        sub: &HeapSubRecord,
        fields: Option<&[u8]>,
        base: u64,
        total: u64,
        writer: &mut Option<&mut BatchWriter<'_, dyn ParseSink + '_>>,
        at: &Timestamp,
    ) -> ParserResult<()> {
        match sub {
            HeapSubRecord::Class(dump) => {
                if let Some(index) = self.index_mut() {
                    index.note_class_dump(dump);
                    index.note_object(ObjectEntry {
                        object_key: dump.class_key,
                        class_key: 0,
                        record_offset: dump.source_record_offset,
                        // HPROF 不给类对象的 shallow；对象头口径由分析层按 JPA-04-004 决定
                        shallow: 0,
                        kind: NodeKind::Class,
                        depth: DEPTH_UNKNOWN,
                        is_gc_root: false,
                    });
                }
                let links = [
                    dump.super_class_key,
                    dump.class_loader_key,
                    dump.signers_key,
                    dump.protection_domain_key,
                ];
                self.tally.edges.class_link += links.iter().filter(|key| **key != 0).count() as u64;
                for target in links.iter().filter(|key| **key != 0) {
                    self.account_edge(*target);
                }
                let statics: Vec<u64> = dump
                    .static_fields
                    .iter()
                    .filter(|field| is_object_type(field.type_code) && field.value != 0)
                    .map(|field| field.value)
                    .collect();
                self.tally.edges.static_field += statics.len() as u64;
                for target in statics {
                    self.account_edge(target);
                }
                if writer.is_none() {
                    return Ok(());
                }
                let name = self.index.class_name(dump.class_key).map(str::to_string);
                let mut payload_class = dump.clone();
                payload_class.class_name = name.clone();
                if payload_class.name_string_key == 0 {
                    payload_class.name_string_key = self
                        .index
                        .classes()
                        .get(&dump.class_key)
                        .map_or(0, |entry| entry.name_string_key);
                }
                self.fill_static_names(&mut payload_class.static_fields);
                self.fill_descriptor_names(&mut payload_class.instance_fields);
                let payload = HeapRecordPayload {
                    object_id: dump.class_key.to_string(),
                    class_id: name,
                    shallow_size: None,
                    is_gc_root: self.is_root(dump.class_key),
                    object_key: dump.class_key,
                    class_key: 0,
                    detail: Some(Box::new(HeapRecordDetail::ClassDump(payload_class))),
                };
                self.emit(
                    writer,
                    sub.record_type(),
                    payload,
                    RecordQuality::verified(),
                    dump.source_record_offset,
                    total,
                    at,
                )?;
            }
            HeapSubRecord::Instance(instance) => {
                let shallow = u64::from(instance.instance_data_length);
                if let Some(index) = self.index_mut() {
                    index.note_object(ObjectEntry {
                        object_key: instance.object_key,
                        class_key: instance.class_key,
                        record_offset: instance.source_record_offset,
                        shallow,
                        kind: NodeKind::Instance,
                        depth: DEPTH_UNKNOWN,
                        is_gc_root: false,
                    });
                    if instance.class_key != 0 && !index.has_class(instance.class_key) {
                        index.integrity.unknown_classes += 1;
                    }
                }
                if writer.is_none() {
                    return Ok(());
                }
                let class_name = self
                    .index
                    .class_name(instance.class_key)
                    .map(str::to_string);
                let mut dump = instance.clone();
                let mut reason = String::new();
                if self.one_pass {
                    // 单遍没有完整类表：字段边界不可判，明确留 PARTIAL
                    dump.layout_partial = true;
                    self.tally.layout_partial += 1;
                    reason.push_str("单遍扫描：字段布局未展开（无第二遍）");
                } else if let Some(data) = fields {
                    match self.index.layout_names_for(instance.class_key) {
                        Some((types, names)) => {
                            let (mut values, consumed) =
                                expand_instance_fields(data, &types, &names, self.idsize);
                            let mut refs = 0u64;
                            for field in &mut values {
                                field.name = self.name_of(field.name_string_key);
                                if is_object_type(field.type_code) && field.value != 0 {
                                    refs += 1;
                                    self.account_edge(field.value);
                                }
                            }
                            self.tally.edges.instance_field += refs;
                            let left = data.len().saturating_sub(consumed);
                            dump.field_values = values;
                            // `unattributed_bytes` 是 u32：真实 dump 的单实例字段区不会
                            // 超过 4 GB，但畸形长度必须饱和而不是回绕成小数字。
                            dump.unattributed_bytes = dump
                                .unattributed_bytes
                                .saturating_add(u32::try_from(left).unwrap_or(u32::MAX));
                            dump.layout_partial = left > 0;
                            if left > 0 {
                                self.index.integrity.layout_mismatch += 1;
                                self.tally.layout_partial += 1;
                                reason.push_str("实例字节数与字段布局不符");
                            }
                        }
                        None => {
                            dump.layout_partial = true;
                            self.tally.layout_partial += 1;
                            reason.push_str("父类链不完整，字段边界不可判");
                        }
                    }
                } else {
                    dump.layout_partial = true;
                    self.tally.layout_partial += 1;
                    reason.push_str("子记录体未截出字段区");
                }
                let partial = dump.layout_partial;
                let payload = HeapRecordPayload {
                    object_id: dump.object_key.to_string(),
                    class_id: class_name,
                    shallow_size: Some(shallow),
                    is_gc_root: self.is_root(dump.object_key),
                    object_key: dump.object_key,
                    class_key: dump.class_key,
                    detail: Some(Box::new(HeapRecordDetail::InstanceDump(dump))),
                };
                let quality = if partial {
                    RecordQuality::verified().partial(reason)
                } else {
                    RecordQuality::verified()
                };
                self.emit(
                    writer,
                    sub.record_type(),
                    payload,
                    quality,
                    instance.source_record_offset,
                    total,
                    at,
                )?;
            }
            HeapSubRecord::ObjectArray(array) => {
                let shallow = array.element_count * self.idsize.bytes() as u64;
                if let Some(index) = self.index_mut() {
                    index.note_object(ObjectEntry {
                        object_key: array.object_key,
                        class_key: array.array_class_key,
                        record_offset: array.source_record_offset,
                        shallow,
                        kind: NodeKind::ObjectArray,
                        depth: DEPTH_UNKNOWN,
                        is_gc_root: false,
                    });
                    if array.array_class_key != 0 && !index.has_class(array.array_class_key) {
                        index.integrity.unknown_classes += 1;
                    }
                }
                let non_null = array.element_keys.iter().filter(|key| **key != 0).count() as u64;
                self.tally.edges.object_array += non_null;
                for key in array.element_keys.iter().filter(|key| **key != 0) {
                    self.account_edge(*key);
                }
                if writer.is_none() {
                    return Ok(());
                }
                let payload = HeapRecordPayload {
                    object_id: array.object_key.to_string(),
                    class_id: self
                        .index
                        .class_name(array.array_class_key)
                        .map(str::to_string),
                    shallow_size: Some(shallow),
                    is_gc_root: self.is_root(array.object_key),
                    object_key: array.object_key,
                    class_key: array.array_class_key,
                    detail: Some(Box::new(HeapRecordDetail::ObjectArray(array.clone()))),
                };
                let quality = if array.element_keys.len() as u64 != array.element_count {
                    RecordQuality::verified().partial("元素 id 数与声明元素数不符")
                } else {
                    RecordQuality::verified()
                };
                self.emit(
                    writer,
                    sub.record_type(),
                    payload,
                    quality,
                    array.source_record_offset,
                    total,
                    at,
                )?;
            }
            HeapSubRecord::Primitive(array) => {
                if let Some(index) = self.index_mut() {
                    index.note_object(ObjectEntry {
                        object_key: array.object_key,
                        class_key: 0,
                        record_offset: array.source_record_offset,
                        shallow: array.data_byte_length,
                        kind: NodeKind::PrimitiveArray,
                        depth: DEPTH_UNKNOWN,
                        is_gc_root: false,
                    });
                }
                if writer.is_none() {
                    return Ok(());
                }
                let payload = HeapRecordPayload {
                    object_id: array.object_key.to_string(),
                    // 基本类型数组的「类」是 `[B` / `[I` 这类签名；用元素类型名给出可读形态
                    class_id: Some(format!("[{}", array.element_type_name)),
                    shallow_size: Some(array.data_byte_length),
                    is_gc_root: self.is_root(array.object_key),
                    object_key: array.object_key,
                    class_key: 0,
                    detail: Some(Box::new(HeapRecordDetail::PrimitiveArray(array.clone()))),
                };
                self.emit(
                    writer,
                    sub.record_type(),
                    payload,
                    RecordQuality::verified(),
                    array.source_record_offset,
                    total,
                    at,
                )?;
            }
            HeapSubRecord::PrimitiveNoData {
                object_key,
                element_count,
                element_type,
            } => {
                if let Some(index) = self.index_mut() {
                    index.note_object(ObjectEntry {
                        object_key: *object_key,
                        class_key: 0,
                        record_offset: base,
                        // 无数据字节：shallow 按 0 计，**不得**按声明元素数 × 宽度记账
                        shallow: 0,
                        kind: NodeKind::PrimitiveArray,
                        depth: DEPTH_UNKNOWN,
                        is_gc_root: false,
                    });
                }
                if writer.is_none() {
                    return Ok(());
                }
                let payload = HeapRecordPayload {
                    object_id: object_key.to_string(),
                    class_id: None,
                    shallow_size: Some(0),
                    is_gc_root: self.is_root(*object_key),
                    object_key: *object_key,
                    class_key: 0,
                    detail: Some(Box::new(HeapRecordDetail::PrimitiveArrayNoData {
                        element_count: *element_count,
                        element_type: *element_type,
                    })),
                };
                self.emit(
                    writer,
                    sub.record_type(),
                    payload,
                    RecordQuality::verified().partial("声明了元素数但没有元素数据（废弃记录）"),
                    base,
                    total,
                    at,
                )?;
            }
            HeapSubRecord::Root(root) | HeapSubRecord::RootFromExtension(root) => {
                if let Some(index) = self.index_mut() {
                    index.note_root(root.object_key, &root.kind);
                }
                if writer.is_none() {
                    return Ok(());
                }
                let payload = HeapRecordPayload {
                    object_id: root.object_key.to_string(),
                    class_id: None,
                    shallow_size: None,
                    is_gc_root: true,
                    object_key: root.object_key,
                    class_key: 0,
                    detail: Some(Box::new(HeapRecordDetail::GcRoot(root.clone()))),
                };
                self.emit(
                    writer,
                    "HPROF_GC_ROOT",
                    payload,
                    RecordQuality::verified(),
                    root.source_record_offset,
                    total,
                    at,
                )?;
            }
            HeapSubRecord::Extension(ext) => {
                if ext.tag == crate::heap_records::heap_tag::CLASS_DUMP_INFO {
                    if let Some(key) = ext.primary_key {
                        if let Some(index) = self.index_mut() {
                            index.note_class_dump_info(key, ext.name_string_key);
                        }
                    }
                }
                if writer.is_none() {
                    return Ok(());
                }
                let text = self
                    .index
                    .string_of(ext.name_string_key)
                    .map(str::to_string);
                let mut record = ext.clone();
                record.primary_text = text;
                let object_id = record.primary_key.map_or_else(
                    || format!("record@{}", record.source_record_offset),
                    |key| key.to_string(),
                );
                let payload = HeapRecordPayload {
                    object_id,
                    class_id: None,
                    shallow_size: None,
                    is_gc_root: false,
                    object_key: record.primary_key.unwrap_or(0),
                    class_key: 0,
                    detail: Some(Box::new(HeapRecordDetail::Extension(record))),
                };
                self.emit(
                    writer,
                    "HPROF_EXTENSION",
                    payload,
                    RecordQuality::verified().partial("HotSpot 扩展记录：语义按 §3.6 有限支持"),
                    ext.source_record_offset,
                    total,
                    at,
                )?;
            }
        }
        Ok(())
    }

    /// 一条边的目标能否在对象表里定位（**R-50** 的 `resolved` 口径）。
    ///
    /// 索引被预算裁掉时目标**必然**查不到，那不代表引用悬空——此时不计入
    /// `dangling_edges`，改由 [`HprofIndex::index_exhausted`] 触发整体降级说明。
    /// 但**必须单独记一笔**（M-6）：只降级不计数，读到的 `dangling_edges = 0`
    /// 就成了「引用完整」的假证据，而它真实含义是「这批边没判过」。
    fn account_edge(&mut self, target: u64) {
        if self.index.index_exhausted {
            self.tally.unassessed_edges += 1;
            return;
        }
        if self.index.objects().contains_key(&target) {
            self.tally.resolved_edges += 1;
        } else {
            self.tally.dangling_edges += 1;
        }
    }

    /// string id → 文本（查不到返回 `None`，不得编一个名字，§14.1）。
    fn name_of(&mut self, key: u64) -> Option<String> {
        if key == 0 {
            return None;
        }
        self.index.string_of(key).map(str::to_string)
    }

    fn fill_static_names(&mut self, fields: &mut [crate::ir::HprofFieldValue]) {
        for field in fields {
            field.name = self.name_of(field.name_string_key);
        }
    }

    fn fill_descriptor_names(&mut self, fields: &mut [HprofFieldDescriptor]) {
        for field in fields {
            field.name = self.name_of(field.name_string_key);
        }
    }

    /// 第一遍收尾：补全类名与继承深度（§7.2 类层次必须等全表就位才能算）。
    fn after_index(&mut self) {
        self.index.finalize_names();
        self.index.finalize_depths();
        self.index.finalize_object_depths();
    }

    /// 最后一遍收尾：把索引里的完整性事实并进账目（§8.5 六类逐条）。
    fn after_emit(&mut self) {
        self.index.count_dangling_roots();
        // §8.5 第 2 类的计数过去**没有任何写入点**：`Integrity::dangling_references`
        // 声明了却没人填，于是「引用悬空」只留一条 INVALID_REFERENCE warning，
        // 不参与 `is_degraded()` 的快照 PARTIAL 判定。
        // 该缺口此前被 M-3 掩盖——第二遍重复 `note_object` 把 `duplicate_objects`
        // 灌成非零，任何 dump 都恰好「降级」了；闸门装上之后才露出真面目。
        // `unassessed_edges` 刻意**不并进**此数（M-6）：未判定不等于悬空。
        self.index.integrity.dangling_references = self.tally.dangling_edges;
        let integrity = self.index.integrity;
        let edges = self.tally.edges.total();
        if integrity.dangling_roots > 0 {
            self.tally.issues.push(ParseIssue::warning(
                issue_codes::INVALID_REFERENCE,
                format!(
                    "{} 条 GC Root 指向不存在的对象（§8.5 第 1 类）",
                    integrity.dangling_roots
                ),
            ));
        }
        if self.tally.dangling_edges > 0 {
            self.tally.issues.push(ParseIssue::warning(
                issue_codes::INVALID_REFERENCE,
                format!(
                    "引用边双口径：raw={edges} resolved={} dangling={}（§8.5 第 2 类；R-50 要求两个口径同时保留）",
                    self.tally.resolved_edges, self.tally.dangling_edges
                ),
            ));
        }
        if self.tally.unassessed_edges > 0 {
            // M-6：索引预算耗尽后这批边一条都没判，`dangling_edges = 0` 因此
            // 不是「引用完整」的证据，而是「没数」。不写这一句，降级样本的读者
            // 会把 0 当成 §8.5 第 2 类干净。
            self.tally.issues.push(ParseIssue::warning(
                issue_codes::RESOURCE_LIMIT_EXCEEDED,
                format!(
                    "引用边判定中断：raw={edges} resolved={} dangling={} 未判定={}（索引预算耗尽后不再查表）。\
                     dangling=0 在此只说明未判定，不构成引用完整的证据（§8.5 第 2 类）",
                    self.tally.resolved_edges,
                    self.tally.dangling_edges,
                    self.tally.unassessed_edges
                ),
            ));
        }
        for (label, count) in [
            (
                "引用了无 CLASS_DUMP 的类的记录数",
                integrity.unknown_classes,
            ),
            ("同一 objId 重复声明", integrity.duplicate_objects),
            ("父类链成环或超深", integrity.super_chain_cycles),
            ("实例字节数与字段布局不符", integrity.layout_mismatch),
            ("objId 为 0 的无效声明", integrity.null_object_ids),
        ] {
            if count > 0 {
                self.tally.issues.push(ParseIssue::warning(
                    issue_codes::INVALID_REFERENCE,
                    format!("{label}：{count} 条（§8.5）"),
                ));
            }
        }
        if self.index.dropped_strings > 0 || self.index.dropped_objects > 0 {
            self.tally.issues.push(ParseIssue::error(
                issue_codes::RESOURCE_LIMIT_EXCEEDED,
                format!(
                    "索引预算耗尽：丢弃字符串 {} 条、对象条目 {} 条；引用路径与支配树分析需重新导入（§11.5）",
                    self.index.dropped_strings, self.index.dropped_objects
                ),
            ));
        }
        if integrity.is_degraded() {
            // §8.5 末段：任一类完整性问题都要把快照标 PARTIAL——落库侧读 `quality`，
            // 报告侧读 `counts.unknown` + `confidence_limit`，两条都不得静默。
            self.tally.issues.push(ParseIssue::warning(
                hprof_issue::INTEGRITY_DEGRADED,
                format!(
                    "引用完整性共 {} 项问题，快照判 PARTIAL（§8.5）",
                    integrity.total()
                ),
            ));
        }
    }
}

/// 解析一份 HPROF 堆转储，把统一记录交付给 Sink（`HprofParser::parse` 的实现体）。
pub fn parse(
    input: &mut ParserInput,
    options: &ParseOptions,
    sink: &mut dyn ParseSink,
) -> ParserResult<ParseReport> {
    options.validate()?;
    let started = Timestamp::now();
    let source_id = input.label();
    let input_size = input.size_hint().unwrap_or(0);
    // 流式输入没有第二遍（§4.4：Stream 无偏移、无法随机访问）
    let one_pass = matches!(input, ParserInput::Stream { .. });
    let mut issues: Vec<ParseIssue> = Vec::new();
    if one_pass {
        issues.push(ParseIssue::warning(
            hprof_issue::ONE_PASS_LAYOUT_UNRESOLVED,
            "输入是不可重启的流：无法执行第二遍扫描，实例字段布局保持未展开（记录仍可用，引用路径需重新导入文件）",
        ));
    }
    issues.push(ParseIssue::info(
        hprof_issue::NO_INPUT_HASH,
        "按 §6.3 未做全文件哈希：ParseMetadata.input_sha256 为空，校验状态只有文件头（§19.3 的可重复性指纹因此弱化）",
    ));

    let mut writer = BatchWriter::new(sink, options, started.clone());
    let (index, tally, format, support) = if one_pass {
        let mut scanner = Scanner::open(
            input.reader(),
            options,
            &source_id,
            Budget::new(index_budget(options)),
            true,
        )
        .map_err(|halt| fatal_error(&halt))?;
        scanner.run(Some(&mut writer), &started)?;
        scanner.after_index();
        scanner.after_emit();
        let tally = std::mem::take(&mut scanner.tally);
        (
            scanner.take_index(),
            tally,
            scanner.format.clone(),
            scanner.support,
        )
    } else {
        let mut first = Scanner::open(
            input.reader(),
            options,
            &source_id,
            Budget::new(index_budget(options)),
            false,
        )
        .map_err(|halt| fatal_error(&halt))?;
        first.run(None, &started)?;
        first.after_index();
        let cancelled = first.tally.cancelled;
        let carried = first.take_issues();
        let format = first.format.clone();
        let support = first.support;
        let index = first.take_index();
        drop(first);
        if cancelled {
            writer.flush(started.clone())?;
            return Err(ParserError::Cancelled);
        }
        let mut second = Scanner::open(input.reader(), options, &source_id, Budget::new(0), false)
            .map_err(|halt| fatal_error(&halt))?;
        second.reuse_index(index);
        second.tally.issues = carried;
        second.run(Some(&mut writer), &started)?;
        second.after_emit();
        let tally = std::mem::take(&mut second.tally);
        (second.take_index(), tally, format, support)
    };

    if tally.cancelled {
        writer.flush(started.clone())?;
        return Err(ParserError::Cancelled);
    }

    let counts = tally.counts;
    issues.extend(tally.issues.iter().cloned());
    if tally.structural > 0 {
        issues.push(ParseIssue::info(
            hprof_issue::STRUCTURAL_RECORDS,
            format!(
                "{} 条顶层记录（UTF8 / 栈轨迹 / 线程事件等）已读取但不承载对象图信息，未落库（§3.4 第 5 条的「记录」在此指计入账目）",
                tally.structural
            ),
        ));
    }
    if tally.aborted_segments > 0 {
        issues.push(ParseIssue::error(
            hprof_issue::SEGMENT_ABORTED,
            format!(
                "{} 个 heap 段因无法定长的子记录被中止（§7.4 第 10 项的失败恢复）：段内剩余字节已跳过，对象图不完整",
                tally.aborted_segments
            ),
        ));
    }
    if index.index_exhausted {
        issues.push(ParseIssue::warning(
            hprof_issue::INDEX_EXHAUSTED,
            format!(
                "第二级索引在 {} 字节处停止插入（丢弃对象 {} 条）：对象表不再完整，落库侧需按 PARTIAL 处理",
                index.used_bytes(),
                index.dropped_objects
            ),
        ));
    }

    let confidence_limit = build_confidence_limit(&tally, &index, one_pass);
    let affected_range = match tally.first_bad {
        Some(first) => U64Range::new(first, tally.last_byte.max(first)).ok(),
        None => None,
    };

    let mut metadata = ParseMetadata::started(
        format!("hprof-{}", started.unix_millis().unwrap_or(0)),
        source_id,
        HPROF_PARSER_ID,
        HPROF_PARSER_VERSION,
        HPROF_FORMAT,
        input_size,
        started.clone(),
    );
    metadata.format_version = Some(format);
    metadata.options_fingerprint = Some(options.fingerprint());
    metadata.input_sha256 = None;
    metadata.producer_label = Some("hotspot:GC.heap_dump / jcmd GC.heap_dump".to_string());
    metadata.finish(started.clone(), &counts, tally.last_byte);

    let batches_written = writer.flushed();
    writer.finish(metadata.clone(), started)?;

    Ok(ParseReport {
        counts,
        affected_range,
        confidence_limit,
        metadata,
        issues,
        batches_written,
        support,
    })
}

/// §18.3 第 6 项：把本轮所有降级原因汇成一句可审计的限制说明。
///
/// 只列**成立**的项，且顺序固定（降级严重度从高到低）——`confidence_limit` 会进
/// 报告与 UI，措辞抖动会让跨轮对比看不出真实变化。
fn build_confidence_limit(tally: &Tally, index: &HprofIndex, one_pass: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if one_pass {
        parts.push("单遍扫描：实例字段未展开".to_string());
    }
    if index.index_exhausted {
        parts.push(format!(
            "索引预算耗尽（丢弃对象 {} 条）",
            index.dropped_objects
        ));
    }
    if tally.aborted_segments > 0 {
        parts.push(format!("{} 个 heap 段被中止", tally.aborted_segments));
    }
    if tally.truncated_segments > 0 {
        parts.push(format!("{} 个段读到文件末尾", tally.truncated_segments));
    }
    if !tally.exhausted {
        parts.push("输入未读到尽头".to_string());
    }
    if tally.layout_partial > 0 {
        parts.push(format!("{} 个实例布局不完整", tally.layout_partial));
    }
    if tally.dangling_edges > 0 {
        parts.push(format!("{} 条引用悬空", tally.dangling_edges));
    }
    if tally.unknown_tags > 0 {
        parts.push(format!("{} 条未知顶层记录", tally.unknown_tags));
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("；"))
}
