//! 中间表示与来源定位（JPA-07-004 §13、§14、§19.2）。
//!
//! IR 的作用是把「原始格式」与「统一数据模型」隔开：解析器只负责产出带定位、
//! 带质量标签的 IR 记录，映射到领域对象由下游完成。这样做的硬收益有两个：
//!
//! 1. 解析问题可定位——每条记录都能回指到 `file + byte range / record index`
//!    （DoD-2 的可追溯要求），而不是只剩一句「解析失败」。
//! 2. 统一模型的演进不反向牵连解析器——新增字段不需要改动八个 Parser。
//!
//! §13.2 的结构在此逐字段实现，并按 §19.2/§19.3 补齐规范正文里要求但结构体未列的
//! 四项：格式版本、解析选项指纹、解析任务标识、产出方式（原生 / 外部工具）。

use jpa_kernel::{
    DataLocation, Duration, LocationKind, Provenance, QualityState, SourceMetadata, Timestamp,
    U64Range,
};
use serde::{Deserialize, Serialize};

use crate::error::ParseIssue;

/// 记录是怎么被产出来的（§19.2「来源明确」）。
///
/// `ExternalTool` 必须与 `NativeParser` 在数据上可区分：JFR 的 record 级解码
/// 曾走 JDK 自带 `jfr` 命令（JPA-ADR-004 边界、风险 R-23），其可信度、可重复性
/// 与自研解析器不同，混为一谈就等于把外部工具的版本信息弄丢。
///
/// WP-P3-003 起自研解码成为主路径，外部工具降为**交叉校验通道**：对照结论既不是
/// 「本仓库读原始字节」也不是「靠外部工具交付事件」，因此必须有自己的档位
/// [`Producer::CrossCheck`]，否则交叉校验记录会伪装成外部工具产出，R-23 无法关闭。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Producer {
    /// 本仓库的解析器直接读原始字节
    NativeParser,
    /// 由外部工具导出后再适配（降级兜底路径，仍是对外交付的数据来源）
    ExternalTool {
        /// 程序名（不含路径，避免泄露用户目录）
        program: String,
        /// 工具版本（能取到时）
        #[serde(default)]
        version: Option<String>,
    },
    /// 由外部工具产出、但**只用于与原生解码对照**的记录（不作为数据来源）
    CrossCheck {
        /// 对照基准程序名
        program: String,
        /// 工具版本（能取到时）
        #[serde(default)]
        version: Option<String>,
    },
}

impl Producer {
    /// 规范标签：`native-parser` / `external-tool` / `cross-check`。
    pub fn label(&self) -> &'static str {
        match self {
            Producer::NativeParser => "native-parser",
            Producer::ExternalTool { .. } => "external-tool",
            Producer::CrossCheck { .. } => "cross-check",
        }
    }

    /// 是否为外部工具产出（下游据此设置 `Provenance.note`）。
    ///
    /// 交叉校验同样依赖外部进程，因此返回 `true`；要区分两者请用 [`Producer::is_cross_check`]。
    pub const fn is_external(&self) -> bool {
        !matches!(self, Producer::NativeParser)
    }

    /// 是否为「只做对照、不作为数据来源」的产出（WP-P3-003 的 provenance 三态判据）。
    pub const fn is_cross_check(&self) -> bool {
        matches!(self, Producer::CrossCheck { .. })
    }

    /// 产出者描述文本，形如 `external-tool: jfr print --json (JDK 21.0.2)`。
    pub fn describe(&self) -> String {
        match self {
            Producer::NativeParser => "native-parser".to_string(),
            Producer::ExternalTool { program, version } => match version {
                Some(text) => format!("external-tool: {program} (JDK {text})"),
                None => format!("external-tool: {program}"),
            },
            Producer::CrossCheck { program, version } => match version {
                Some(text) => format!("cross-check: {program} (JDK {text})"),
                None => format!("cross-check: {program}"),
            },
        }
    }

    /// 溯源说明：外部工具必须写明依据（kernel 要求 `derived` 带依据）。
    pub fn provenance_note(&self) -> String {
        match self {
            Producer::NativeParser => "由 jpa-data-format 原生解析器直接读取原始字节".to_string(),
            Producer::CrossCheck { .. } => {
                format!("仅作交叉校验对照，不作为交付数据来源: {}", self.describe())
            }
            other => format!(
                "数据由外部工具导出后适配，非本仓库解码: {}",
                other.describe()
            ),
        }
    }
}

/// 原始来源引用（JPA-07-004 §13.2 `SourceReference` + §19.2 九项可追溯要素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReference {
    /// 数据源标识
    pub source_id: String,
    /// 文件标识（raw 层登记号，可空：流式输入没有文件）
    #[serde(default)]
    pub file_id: Option<String>,
    /// 字节起点
    #[serde(default)]
    pub byte_offset: Option<u64>,
    /// 字节长度
    #[serde(default)]
    pub byte_length: Option<u64>,
    /// 记录序号
    #[serde(default)]
    pub record_index: Option<u64>,
    /// 解析器标识
    pub parser_id: String,
    /// 解析器版本
    pub parser_version: String,
    /// 格式版本（§6.2 版本识别结果；未知时为 `None` 并带 issue）
    #[serde(default)]
    pub format_version: Option<String>,
    /// 解析选项指纹（§5.3 恢复与 §19.3 可重复性的输入）
    #[serde(default)]
    pub options_fingerprint: Option<String>,
    /// 产出方式
    pub producer: Producer,
}

impl SourceReference {
    /// 构造一条原生解析器的来源引用。
    pub fn native(
        source_id: impl Into<String>,
        parser_id: impl Into<String>,
        parser_version: impl Into<String>,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            file_id: None,
            byte_offset: None,
            byte_length: None,
            record_index: None,
            parser_id: parser_id.into(),
            parser_version: parser_version.into(),
            format_version: None,
            options_fingerprint: None,
            producer: Producer::NativeParser,
        }
    }

    /// 构造一条外部工具产出的来源引用。
    #[allow(clippy::too_many_arguments)]
    pub fn external(
        source_id: impl Into<String>,
        parser_id: impl Into<String>,
        parser_version: impl Into<String>,
        program: impl Into<String>,
        tool_version: Option<String>,
        record_index: Option<u64>,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            file_id: None,
            byte_offset: None,
            byte_length: None,
            record_index,
            parser_id: parser_id.into(),
            parser_version: parser_version.into(),
            format_version: None,
            options_fingerprint: None,
            producer: Producer::ExternalTool {
                program: program.into(),
                version: tool_version,
            },
        }
    }

    /// 补上字节区间定位（文本源按行切块时同样适用）。
    pub fn with_bytes(mut self, offset: u64, length: u64) -> Self {
        self.byte_offset = Some(offset);
        self.byte_length = Some(length);
        self
    }

    /// 补上记录序号。
    pub fn with_record(mut self, index: u64) -> Self {
        self.record_index = Some(index);
        self
    }

    /// 补上文件标识。
    pub fn with_file(mut self, file_id: impl Into<String>) -> Self {
        self.file_id = Some(file_id.into());
        self
    }

    /// 补上格式版本。
    pub fn with_format_version(mut self, version: impl Into<String>) -> Self {
        self.format_version = Some(version.into());
        self
    }

    /// 补上解析选项指纹。
    pub fn with_options_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.options_fingerprint = Some(fingerprint.into());
        self
    }

    /// 定位区间（起、止），缺起点时为 `None`。
    pub fn byte_range(&self) -> Option<(u64, u64)> {
        self.byte_offset
            .map(|start| (start, start + self.byte_length.unwrap_or(0)))
    }

    /// 定位形态（供下游判断可追溯强度）。
    ///
    /// 选择规则不是启发式：有字节区间就给 `BYTE_RANGE`（文本源可逐字节复核），
    /// 只有序号就给 `RECORD_INDEX`（二进制源），两者都没有就承认 `UNKNOWN`——
    /// 定位不全是可追溯断链，必须可见而不是伪装成可复核。
    pub fn location_kind(&self) -> LocationKind {
        if self.byte_offset.is_some() {
            LocationKind::ByteRange
        } else if self.record_index.is_some() {
            LocationKind::RecordIndex
        } else {
            LocationKind::Unknown
        }
    }

    /// 转成 kernel 的 [`DataLocation`]（§19.2 的「原始文件 + 偏移 + 记录编号」）。
    ///
    /// 定位不齐时返回 `None` 而不是给一个含糊的「整个文件」：调用方必须自己
    /// 决定这是丢弃还是报 issue，伪装可复核等于把断链藏进数据里。
    pub fn to_data_location(&self, uri: impl Into<String>) -> Option<DataLocation> {
        let uri = uri.into();
        match self.location_kind() {
            LocationKind::ByteRange => {
                let (start, end) = self.byte_range()?;
                Some(DataLocation::byte_range(
                    uri,
                    U64Range::new(start, end).ok()?,
                ))
            }
            LocationKind::RecordIndex => Some(DataLocation::record_index(uri, self.record_index?)),
            _ => None,
        }
    }

    /// 组装溯源（§19.2）：来源元信息带解析器与格式版本，说明位写明产出方式。
    ///
    /// `source_id` 用 kernel 的随机 ID 占位是不诚实的，因此这里只填显示名，
    /// 真实 `DataSourceId` 由导入登记方（data-access）在入库时替换。
    pub fn to_provenance(&self, uri: &str) -> Option<Provenance> {
        let location = self.to_data_location(uri)?;
        let mut metadata =
            SourceMetadata::new(jpa_kernel::SourceKind::Unknown, self.source_id.clone())
                .with_parser_version(self.parser_version.clone());
        if let Some(version) = &self.format_version {
            metadata = metadata.with_producer_version(version.clone());
        }
        Some(Provenance::captured(metadata, location).with_note(self.producer.provenance_note()))
    }

    /// 该引用是否已具备可复核定位。
    pub fn is_positioned(&self) -> bool {
        self.byte_offset.is_some() || self.record_index.is_some()
    }
}

/// 解析后的时间（§14.4 时间标准化）。
///
/// 三条纪律：
/// - 保留**原始文本**与**原始单位**（§14.1 第 1/3 条），转换结果可被复核；
/// - 时钟域必须显式，不能假设所有来源同域（§14.4）；
/// - 打印精度即精度上界：亚秒位缺失时给出 `precision`，不得默认为纳秒。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedTimestamp {
    /// 原始文本（截断保存，避免把整行搬进 IR）
    #[serde(default)]
    pub raw: Option<String>,
    /// 原始单位
    pub raw_unit: jpa_kernel::RawUnit,
    /// 归一后的内核时间戳（可能为 `None`：单位未知时不得造数）。
    ///
    /// **为何装箱**：kernel 的 `Timestamp` 内嵌 `Option<Provenance>`，实测 648 字节；
    /// 不装箱则 [`ParsedTimestamp`] 760 字节、[`ParsedRecord`] 达 1968 字节，
    /// 一个 4096 条的批次光是结构体占位就 ~8 MB，与 §17.3 的内存上界直接冲突。
    /// 装箱后 [`ParsedRecord`] 实测 688 字节（占大头的是 §13.2 要求的七段溯源
    /// 字符串与 [`SourceReference`] 本身），故下界取 768 而不是任意小数。
    /// 装箱只付一次堆分配，换来 `size_of` 从 KB 级降到几百字节（见
    /// `ir_stays_compact_enough_for_batch_moves`）。
    #[serde(default)]
    pub normalized: Option<Box<Timestamp>>,
    /// 自报精度（能判定时）
    #[serde(default)]
    pub precision: Option<Duration>,
    /// 时钟域标识
    #[serde(default)]
    pub clock_domain: Option<jpa_kernel::ClockDomainId>,
    /// 相对 JVM 启动的单调值（GC 日志的 `[0.003s]` 轴）
    #[serde(default)]
    pub monotonic_nanos: Option<i64>,
    /// 归一依据说明
    #[serde(default)]
    pub conversion_note: Option<String>,
}

impl ParsedTimestamp {
    /// 事件时间是否可用。
    pub const fn is_usable(&self) -> bool {
        self.normalized.is_some()
    }
}

/// 记录质量（§13.2 `RecordQuality` + §15.1 维度）。
///
/// `state` 用 kernel 的 [`QualityState`] 表达「可信度强度」，
/// `partial` 单独表达「这条记录是否残缺」——二者不可互相推导：
/// 一条 `OBSERVED` 的完整记录和一条 `VERIFIED` 的残缺记录是两种事实。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RecordQuality {
    /// 可信度（kernel 统一口径）
    #[serde(default)]
    pub state: QualityState,
    /// 是否部分成功（§9.6 不完整事件必须标 PARTIAL）
    #[serde(default)]
    pub partial: bool,
    /// 完整性比例 0~100（未知时 `None`，不得用 0 冒充「全缺」）
    #[serde(default)]
    pub completeness_percent: Option<u8>,
    /// 该记录携带的问题
    #[serde(default)]
    pub issues: Vec<ParseIssue>,
    /// 不确定性说明（§14.1 第 8 条：不确定信息不得伪装为确定事实）
    #[serde(default)]
    pub uncertainty: Vec<String>,
}

impl RecordQuality {
    /// 一条干净记录。
    pub fn verified() -> Self {
        Self {
            state: QualityState::Verified,
            ..Self::default()
        }
    }

    /// 标记为部分成功并附原因。
    pub fn partial(mut self, reason: impl Into<String>) -> Self {
        self.partial = true;
        self.uncertainty.push(reason.into());
        self
    }

    /// 追加问题；`is_blocking` 的问题自动把可信度降到 `Observed` 以下。
    pub fn with_issue(mut self, issue: ParseIssue) -> Self {
        if issue.severity.is_blocking() && self.state == QualityState::Verified {
            self.state = QualityState::Observed;
            self.partial = true;
        }
        self.issues.push(issue);
        self
    }

    /// 是否存在阻断级问题。
    pub fn has_blocking_issue(&self) -> bool {
        self.issues.iter().any(|issue| issue.severity.is_blocking())
    }

    /// §15.2 状态标签：`PARTIAL` / `VERIFIED` / `OBSERVED` / …
    pub fn label(&self) -> &'static str {
        if self.partial {
            "PARTIAL"
        } else {
            match self.state {
                QualityState::Verified => "VERIFIED",
                QualityState::Observed => "OBSERVED",
                QualityState::Inferred => "INFERRED",
                QualityState::UserProvided => "USER_PROVIDED",
                QualityState::Conflicted => "CONFLICTED",
                QualityState::Unavailable => "UNAVAILABLE",
                QualityState::Unknown => "UNKNOWN",
            }
        }
    }
}

/// 未知字段的原文引用（§13.2 `Unknown(RawPayloadReference)` + §13.3 五条策略）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPayloadReference {
    /// 原始字节起点
    #[serde(default)]
    pub byte_offset: Option<u64>,
    /// 原始字节长度
    #[serde(default)]
    pub byte_length: Option<u64>,
    /// 原始类型标识（JFR type id、HPROF record tag、OTLP 消息名等）
    #[serde(default)]
    pub type_tag: Option<String>,
    /// 未识别字段名（§13.3「记录字段名称和类型」）
    #[serde(default)]
    pub unknown_fields: Vec<String>,
    /// 原始值摘要（截断，不含敏感内容）
    #[serde(default)]
    pub digest: Option<String>,
}

impl RawPayloadReference {
    /// 按 §13.3 声明一条未知字段，附带应记录的 `UNKNOWN_SEMANTIC_FIELD` 问题码。
    pub fn with_unknown_fields(byte_offset: u64, byte_length: u64, fields: Vec<String>) -> Self {
        Self {
            byte_offset: Some(byte_offset),
            byte_length: Some(byte_length),
            type_tag: None,
            unknown_fields: fields,
            digest: None,
        }
    }
}

/// 载荷（JPA-07-004 §13.2 `ParsedPayload`）。
///
/// P2 只有三个解析器落地（JFR / GC Log / Thread Dump），其余变体是**接入位**：
/// 变体齐备但不实装，比只实装三个再让下游 `match` 时才发现缺分支要好。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", tag = "kind")]
pub enum ParsedPayload {
    /// JVM 内部事件（含 GC 事件、安全点、编译）
    JvmEvent(JvmEventPayload),
    /// 堆对象记录
    HeapRecord(HeapRecordPayload),
    /// 线程快照
    ThreadSnapshot(ThreadSnapshotPayload),
    /// Profile 样本
    ProfileSample(ProfileSamplePayload),
    /// Trace Span
    TraceSpan(TraceSpanPayload),
    /// 指标
    Metric(MetricPayload),
    /// 日志行
    Log(LogPayload),
    /// 未识别载荷（保留定位，§13.3）
    Unknown(RawPayloadReference),
}

impl ParsedPayload {
    /// 结构化标量字段的只读视图（只有 [`ParsedPayload::JvmEvent`] 携带）。
    ///
    /// 追溯断言、报告渲染、字段完整性检查都需要一个不必 `match` 八个变体的入口。
    /// 其余变体返回 `None` 而不是空切片——「没有字段这一概念」与「有零个字段」
    /// 是两件事，混淆会让下游把缺字段读成字段为空。
    pub fn fields(&self) -> Option<&[(String, String)]> {
        match self {
            ParsedPayload::JvmEvent(event) => Some(&event.fields),
            // P6 WP-P6-009：OTLP Span 的属性与结构事实经此进 `attributes_json`。
            // 放行前 `import_pipeline::attributes_json` 对 TraceSpan 恒返回 `None`，
            // 于是「解出了 Span」但「属性一片空白」——首轮 POC-12 的假绿形态（D-98）。
            ParsedPayload::TraceSpan(span) => Some(&span.fields),
            _ => None,
        }
    }

    /// 查找单个字段（§14.2 关联检查与 §15.4 报告的常用入口）。
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields().and_then(|fields| {
            fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        })
    }
}

/// JVM/GC 事件载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct JvmEventPayload {
    /// 事件类型原文（如 `jdk.GarbageCollection`、`Pause Full`）
    pub event_name: String,
    /// 事件类型标识（JFR type id 等；名称未知时仍有值）
    #[serde(default)]
    pub type_id: Option<i64>,
    /// 归属 JVM 实例标识（未关联时为 `None`，§14.1 第 8 条）
    #[serde(default)]
    pub jvm_instance_id: Option<String>,
    /// 持续时长（**只有原始数据给出时才填**，不得由首尾时间推算）
    #[serde(default)]
    pub duration: Option<Duration>,
    /// 时间（双时间轴在此共存）
    #[serde(default)]
    pub timestamp: Option<ParsedTimestamp>,
    /// 结构化标量字段，单位在名字里显式给出（如 `heap_before_mb`）
    #[serde(default)]
    pub fields: Vec<(String, String)>,
}

/// 堆对象记录载荷（P3 WP-P3-003 登记接入位，P5 WP-P5-002 实装）。
///
/// 前四个字段是 §13.2 的原始形状，**一行未改**：`storage` 与 `report` 已按
/// 这四字段检索，改动即破坏已有数据集。P5 新增的三项全部是
/// `#[serde(default)]` 的可选位，旧 JSON 缺字段时读回为「无细节」而不是读失败。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HeapRecordPayload {
    /// 对象标识
    pub object_id: String,
    /// 类标识
    #[serde(default)]
    pub class_id: Option<String>,
    ///  shallow 字节数
    #[serde(default)]
    pub shallow_size: Option<u64>,
    /// 是否为 GC Root
    #[serde(default)]
    pub is_gc_root: bool,
    /// 数值形态的对象标识（HPROF identifier 原值；[`HeapRecordPayload::object_id`]
    /// 是它的十进制串）。ID 宽度取自文件头，**不得假定 32 或 64 位**（JPA-03-007 §3.3）。
    #[serde(default)]
    pub object_key: u64,
    /// 数值形态的类标识（0 = 本记录不归属任何类，如 `ROOT_UNKNOWN`）
    #[serde(default)]
    pub class_key: u64,
    /// 子记录级细节。`None` = 该记录不是 heap 子记录（或本版本未建模，见
    /// [`HeapRecordDetail::Unmodeled`] 的显式声明）。
    #[serde(default)]
    pub detail: Option<Box<HeapRecordDetail>>,
}

/// heap 子记录的格式细节（JPA-03-007 §3.5 二十类 + §3.6 扩展记录）。
///
/// 装箱的理由与 [`ParsedTimestamp::normalized`] 同源：一个数千万对象的 dump 里
/// 每条 heap 记录都要过一遍这个结构体，不装箱则 [`ParsedPayload`] 的档位从 256 字节
/// 跳到 KB 级，与 §17.3 的内存上界直接冲突（`ir_stays_compact_enough_for_batch_moves`
/// 会当场拦下）。
///
/// **`Unmodeled` 与「没有细节」是两件事**：未建模的子记录必须带原始记录位置落进
/// 这一档（§3.6 第 3/4 条「未识别扩展必须保留原始记录位置」「不支持的记录不能被
/// 伪装成已解析数据」），而不是静默产出一条四字段全空的 heap 记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE", tag = "kind")]
pub enum HeapRecordDetail {
    /// `CLASS_DUMP`（§7.1 十项必填）
    ClassDump(HprofClassDump),
    /// `INSTANCE_DUMP`（§7.3 四项 + 字段值）
    InstanceDump(HprofInstanceDump),
    /// `OBJECT_ARRAY_DUMP`（§7.4：元素引用必须进入引用模型）
    ObjectArray(HprofObjectArray),
    /// `PRIMITIVE_ARRAY_DUMP`（§7.5：八种基本类型，元素数据可按需解析）
    PrimitiveArray(HprofPrimitiveArray),
    /// `PRIMITIVE_ARRAY_NODATA_DUMP`：声明了元素数但**没有**数据字节
    PrimitiveArrayNoData {
        /// 声明的元素个数
        element_count: u64,
        /// 元素类型码
        element_type: u8,
    },
    /// 九类标准 Root + §3.5 点名的六类 HotSpot Root（§9.2 模型七项）
    GcRoot(HprofGcRoot),
    /// `CLASS_DUMP_INFO` / `GC_ROOT_INFO` 等 §3.6 扩展记录
    Extension(HprofExtensionRecord),
    /// 顶层 `LOAD_CLASS`：类名的**唯一权威来源**（JPA-03-007 §7.2）。
    ///
    /// 它不是 heap 子记录，但它描述的是堆里的 class object，因此走同一个
    /// `HeapRecordPayload` 通道而不是新建一个载荷变体（P4 的先例是「加字段
    /// 而不是换载荷变体」，避免八个解析器跟着改）。
    LoadClass(HprofLoadClass),
    /// tag 未建模：只保留定位，不产出任何语义
    Unmodeled(RawPayloadReference),
}

/// 顶层 `LOAD_CLASS` 记录（class object id ↔ 类名）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HprofLoadClass {
    /// Class Object ID
    pub class_key: u64,
    /// 类加载序号
    pub class_serial: u32,
    /// 触发加载的栈轨迹序号
    pub stack_serial: u32,
    /// 类名的 string id（指向 `UTF8` 记录）
    pub name_string_key: u64,
    /// 已解析的类名（字符串表被预算裁掉时为 `None`，**不得编一个名字**）
    #[serde(default)]
    pub name: Option<String>,
    /// 本记录的原始字节位置
    #[serde(default)]
    pub source_record_offset: u64,
}

/// `CLASS_DUMP` 主体（JPA-03-007 §7.1 十项）。
///
/// **类名不在 CLASS_DUMP 里**：它只来自顶层 `LOAD_CLASS` 记录的 name string id，
/// `CLASS_DUMP_INFO`（0xFE）是 HotSpot 的旁路补充。把 CLASS_DUMP 的某个 id 字段
/// 当类名读会得到一个不存在的类名（POC-04 实测教训）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HprofClassDump {
    /// Class Object ID
    pub class_key: u64,
    /// Stack Trace Serial
    pub stack_serial: u32,
    /// Super Class Object ID（0 = `java.lang.Object`）
    pub super_class_key: u64,
    /// Class Loader Object ID（0 = bootstrap）
    pub class_loader_key: u64,
    /// Signers（0 = 无）
    pub signers_key: u64,
    /// Protection Domain（0 = 无）
    pub protection_domain_key: u64,
    /// 保留位一（HPROF 原样保留，不解释）
    pub reserved_a: u64,
    /// 保留位二
    pub reserved_b: u64,
    /// Instance Size（**不含对象头**，不得直接当 shallow size 用，§7.6）
    pub instance_size: u32,
    /// 已解析的类名（来自 `LOAD_CLASS`/`CLASS_DUMP_INFO` 的字符串）。
    ///
    /// `CLASS_DUMP` 本身**没有**名字字段，因此无对应加载记录时就是 `None`。
    #[serde(default)]
    pub class_name: Option<String>,
    /// 类名的 string id（0 = 本 dump 没有给出）
    #[serde(default)]
    pub name_string_key: u64,
    /// Constant Pool
    #[serde(default)]
    pub constant_pool: Vec<HprofConstantPoolEntry>,
    /// Static Fields
    #[serde(default)]
    pub static_fields: Vec<HprofFieldValue>,
    /// Instance Fields（字段声明表，不是值）
    #[serde(default)]
    pub instance_fields: Vec<HprofFieldDescriptor>,
    /// 本类在 heap 段内声明时的原始字节位置（§3.6 第 3 条）
    #[serde(default)]
    pub source_record_offset: u64,
}

/// Constant Pool 条目：只保留索引与类型，值按原字节宽度截入 `value`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HprofConstantPoolEntry {
    /// 池内索引
    pub index: u16,
    /// 类型码（2 = object，4..11 = 基本类型）
    pub type_code: u8,
    /// 值的原始数值（object 类型时为被引用对象 ID）
    pub value: u64,
}

/// 字段描述符（名字 + 类型；名字是 UTF8 记录的 string id，不是内联串）。
///
/// 与 [`HprofFieldValue`] 同理不带 `Copy`：`name` 是回填的可选串。描述符表只在
/// `CLASS_DUMP` 的实例字段声明区出现（一个类一份），不在每对象热路径上，
/// 因此按值克隆的成本可忽略（JPA-03-007 §7.1 第 9 项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HprofFieldDescriptor {
    /// 字段名 string id
    pub name_string_key: u64,
    /// 类型码
    pub type_code: u8,
    /// 已解析的字段名（来自 `UTF8` 记录；查不到时为 `None`，**不得写成数字串**）
    #[serde(default)]
    pub name: Option<String>,
}

/// 字段值（静态字段与实例字段共用一种形状）。
///
/// 这里刻意**不派生 `Copy`**——[`Self::name`] 是堆分配的字符串。数千万对象的 dump
/// 里每条 `INSTANCE_DUMP` 都携带一个字段值向量，但向量本身已经是堆分配，
/// 去掉 `Copy` 只影响显式 `*v` 解引用写法，不改变内存上界（§17.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HprofFieldValue {
    /// 字段名 string id
    pub name_string_key: u64,
    /// 类型码
    pub type_code: u8,
    /// 已解析的字段名（来自 `UTF8` 记录；查不到时为 `None`）。
    ///
    /// 下游的 `domain::memory::ObjectField` 必须有名字，因此这个字段在展开
    /// 实例字段时由索引回填；名字不可得时保留 `None` 而不是写成数字串。
    #[serde(default)]
    pub name: Option<String>,
    /// 原始数值（`type_code == 2` 时为被引用对象 ID）
    pub value: u64,
}

impl HprofFieldValue {
    /// 该值是否是一条对象引用（§8.1 引用类型的判据之一）。
    pub const fn is_object(&self) -> bool {
        self.type_code == 2
    }

    /// 被引用对象 ID；非引用值返回 `None`（**不得把 0 读成「引用了空对象」**，
    /// 引用 null 与没有引用是两件事）。
    pub const fn object_key(&self) -> Option<u64> {
        if self.type_code == 2 && self.value != 0 {
            Some(self.value)
        } else {
            None
        }
    }
}

/// `INSTANCE_DUMP`（JPA-03-007 §7.3 四项）。
///
/// `layout_partial` 是 §7.3 末段「字段解析必须结合类定义及父类字段布局」的诚实位：
/// 父类链上只要有一个 CLASS_DUMP 缺失，剩余字节就无法逐字段归属，此时按
/// 「已知前缀 + 尾部未归属字节数」落库并把记录标 PARTIAL，而不是猜字段。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HprofInstanceDump {
    /// Object ID
    pub object_key: u64,
    /// Class Object ID
    pub class_key: u64,
    /// Instance Data Length
    pub instance_data_length: u32,
    /// 已按布局解析出的字段值（自本类向超类方向）
    #[serde(default)]
    pub field_values: Vec<HprofFieldValue>,
    /// 布局不完整：类定义或父类链缺字段声明
    #[serde(default)]
    pub layout_partial: bool,
    /// 未能归属到字段的尾部字节数（不得丢弃，也不得硬塞给最后一个字段）
    #[serde(default)]
    pub unattributed_bytes: u32,
    /// 本记录的原始字节位置
    #[serde(default)]
    pub source_record_offset: u64,
}

/// `OBJECT_ARRAY_DUMP`（§7.4 四项）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HprofObjectArray {
    /// Array Object ID
    pub object_key: u64,
    /// Array Class ID
    pub array_class_key: u64,
    /// Array Length
    pub element_count: u64,
    /// Element Object IDs（保留顺序与重复，null 元素为 0）
    #[serde(default)]
    pub element_keys: Vec<u64>,
    /// 本记录的原始字节位置
    #[serde(default)]
    pub source_record_offset: u64,
}

/// `PRIMITIVE_ARRAY_DUMP`（§7.5 八种基本类型）。
///
/// §7.5 末段明令「数组元素数据可以按需解析，避免大型数组造成内存峰值」，因此这里
/// **只存定位与度量，不存元素字节**：元素值需要时按 `data_byte_offset` 回读原始文件。
/// 把 int[] 的元素解成 `Vec<u64>` 常驻内存，正是 6.3 条禁止项要避免的写法。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HprofPrimitiveArray {
    /// Array Object ID
    pub object_key: u64,
    /// 元素类型码（4..11）
    pub element_type: u8,
    /// 元素类型名（`boolean`/`char`/`float`/`double`/`byte`/`short`/`int`/`long`）
    pub element_type_name: String,
    /// 元素个数
    pub element_count: u64,
    /// 单元素字节数
    pub element_size: u64,
    /// 元素数据的原始字节起点（§3.6 第 3 条：保留原始记录位置）
    pub data_byte_offset: u64,
    /// 元素数据的原始字节长度（= count × size，越出段边界时为 0 并带 issue）
    pub data_byte_length: u64,
    /// 本记录（子记录头）的原始字节位置
    pub source_record_offset: u64,
}

/// GC Root 记录（JPA-03-007 §9.2 模型七项）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HprofGcRoot {
    /// Root 记录 tag（保留原值以便回溯具体 JVM 实现）
    pub tag: u8,
    /// Root 类型名，与 `tests/fixtures/scripts/hprof-census.py` 的词表**逐字对齐**
    /// （`jni_global` / `java_frame` / …）；词表不一致会让活体对照全线误判（P3 D-36）。
    pub kind: String,
    /// Object ID
    pub object_key: u64,
    /// Thread Serial
    #[serde(default)]
    pub thread_serial: Option<u32>,
    /// Stack Trace Serial
    #[serde(default)]
    pub stack_serial: Option<u32>,
    /// JNI Global Reference ID（仅 `ROOT_JNI_GLOBAL`；宽度同样取自 header）
    #[serde(default)]
    pub jni_global_ref_key: Option<u64>,
    /// 本记录的原始字节位置（§9.2 `Source Record`）
    pub source_record_offset: u64,
}

/// §3.6 的 HotSpot 扩展记录（独立建模，不参与标准记录解析）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HprofExtensionRecord {
    /// 扩展 tag
    pub tag: u8,
    /// 扩展名（`CLASS_DUMP_INFO` / `GC_ROOT_INFO` / …）
    pub name: String,
    /// 原始字节起点（§3.6 第 3 条硬要求）
    pub source_record_offset: u64,
    /// 原始字节长度
    pub byte_length: u64,
    /// 可提取的标识（CLASS_DUMP_INFO 的 class id；无法提取时 `None`）
    #[serde(default)]
    pub primary_key: Option<u64>,
    /// 可提取的字符串（CLASS_DUMP_INFO 解析出的类名；无法提取时 `None`）
    #[serde(default)]
    pub primary_text: Option<String>,
    /// CLASS_DUMP_INFO 携带的类名 string id（0 = 本记录不带）。
    ///
    /// 必须单独保留：部分类只有 CLASS_DUMP_INFO 而没有 LOAD_CLASS，丢了名字
    /// 就再也回不来（§3.6 第 2 条「类名的补充来源」）。
    #[serde(default)]
    pub name_string_key: u64,
}

/// 线程快照载荷。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ThreadSnapshotPayload {
    /// 线程名（**不得单独作为身份**，§10.4）
    pub thread_name: String,
    /// Java 线程 ID
    #[serde(default)]
    pub java_thread_id: Option<u64>,
    /// 本地线程 ID
    #[serde(default)]
    pub native_thread_id: Option<String>,
    /// JVM 线程状态（§10.3 七档之一，或 `NO_JAVA_STATE`）
    #[serde(default)]
    pub java_state: Option<String>,
    /// 是否守护线程
    #[serde(default)]
    pub daemon: Option<bool>,
    /// 优先级
    #[serde(default)]
    pub priority: Option<u32>,
    /// 栈帧（自上而下，保留顺序）
    #[serde(default)]
    pub frames: Vec<String>,
    /// 栈是否被截断
    #[serde(default)]
    pub stack_truncated: bool,
    /// 锁行原文（`- waiting to lock <0x..> (held by ..)` 等）
    #[serde(default)]
    pub lock_lines: Vec<String>,
    /// 线程种类（§10.5 三档）
    #[serde(default)]
    pub thread_kind: Option<ThreadKind>,
    /// 快照序号（多份 dump 时的上下文，§10.4）
    #[serde(default)]
    pub snapshot_index: Option<u64>,
}

/// 线程种类（§10.5：虚拟线程 ≠ 平台线程，Carrier 状态不可外推）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThreadKind {
    /// 平台线程
    Platform,
    /// 虚拟线程
    Virtual,
    /// 载体线程（挂载虚拟线程的平台线程）
    Carrier,
    /// 未标注
    Unmarked,
}

impl ThreadKind {
    /// 全部取值。
    pub const ALL: [ThreadKind; 4] = [
        ThreadKind::Platform,
        ThreadKind::Virtual,
        ThreadKind::Carrier,
        ThreadKind::Unmarked,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ThreadKind::Platform => "PLATFORM",
            ThreadKind::Virtual => "VIRTUAL",
            ThreadKind::Carrier => "CARRIER",
            ThreadKind::Unmarked => "UNMARKED",
        }
    }
}

/// Profile 样本载荷（P4 WP-P4-001 实装）。
///
/// 后两个字段是 P4 加的，均为 `#[serde(default)]` 的 `Option`：**加字段而不是
/// 换载荷变体**，是因为 collapsed 与 JFR 两条来源都要往这里投，而线程归属
/// 证据（JPA-02-003 §18.4 第 6 条：推断帧不得伪装直接采集）必须与权重、栈引用
/// 同记录落地，否则下游只能把「没证据」读成「没线程」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProfileSamplePayload {
    /// 采样事件类型原文
    pub sample_type: String,
    /// 样本权重（次数或纳秒，单位在 `weight_unit`）
    #[serde(default)]
    pub weight: Option<i64>,
    /// 权重单位
    #[serde(default)]
    pub weight_unit: Option<String>,
    /// 栈标识
    #[serde(default)]
    pub stack_id: Option<String>,
    /// 线程名原文（仅在调用方声明线程前缀时有值；**不**是线程身份）
    #[serde(default)]
    pub thread_hint: Option<String>,
    /// 线程归属判定档位：`DECLARED_PREFIX` / `EMPTY_AFTER_PREFIX` / `UNDECIDED` / `DIRECT`
    #[serde(default)]
    pub thread_attribution: Option<String>,
}

/// Trace Span 载荷（接入位 P3 登记，**P6 WP-P6-009 实装**——OTLP 是第一个真消费者）。
///
/// 前四个字段是 §13.2 的原始形状，**一行未改**：`data-access` 的
/// `import_pipeline::fill_entities` 已按 `trace_id` / `span_id` 落统一事件列，
/// `event_name` 也回落到 `record_type:span_id`。P6 新增的五项全部是
/// `#[serde(default)]` 的可选位（与 [`HeapRecordPayload`] 的 P5 扩法同构），
/// 旧数据集读回为「无细节」而不是读失败。
///
/// **为什么不放 [`ParsedTimestamp`]**：`Span` 的必需时间语义是「Unix 纳秒原文」，
/// 而 `ParsedTimestamp` 实测 160 字节，塞进来会把本结构推到 360 字节、
/// 撞破 `ir_stays_compact_enough_for_batch_moves` 的 256 上界。归一时间戳由
/// 解析器写在 [`ParsedRecord::timestamp`] 上（`import_pipeline::time_of` 读的正是
/// 那一处），载荷只保留 `Option<u64>` 的原始纳秒——**缺失就是 `None`**，
/// 不得用 0 冒充 epoch（GD-P27 的 `zero_start_time_span_count` 与
/// `missing_required_field_span_count` 两个口径并存正是为此）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TraceSpanPayload {
    /// trace 标识（规范化 hex 小写；原文书写风格见 `jpa.otlp.id_style`）
    pub trace_id: String,
    /// span 标识
    pub span_id: String,
    /// 父 span 标识
    #[serde(default)]
    pub parent_span_id: Option<String>,
    /// 名称
    #[serde(default)]
    pub name: Option<String>,
    /// 归属 JVM 实例标识（Resource 给不出可对上的标识时保持 `None`，
    /// **不得**拿 service.name 或主机名硬凑——GD-P20 / GD-P25 的
    /// `resource_has_jvm_instance_id == false` 断言的就是这个不凑）
    #[serde(default)]
    pub jvm_instance_id: Option<String>,
    /// `Span.kind` 的规范标签（`UNSPECIFIED` / `INTERNAL` / `SERVER` / `CLIENT` /
    /// `PRODUCER` / `CONSUMER` / `UNKNOWN`）
    #[serde(default)]
    pub kind: Option<String>,
    /// `startTimeUnixNano` 原文；缺失为 `None`（不读 0）
    #[serde(default)]
    pub start_unix_ns: Option<u64>,
    /// `endTimeUnixNano` 原文；缺失为 `None`
    #[serde(default)]
    pub end_unix_ns: Option<u64>,
    /// 结构化字段，单位在名字里显式给出（属性原文 + `jpa.otlp.*` 私有命名空间的
    /// 结构事实；`attributes_json` 的唯一来源）
    #[serde(default)]
    pub fields: Vec<(String, String)>,
}

/// 指标载荷（接入位，P3 实装）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MetricPayload {
    /// 指标名
    pub name: String,
    /// 数值原文（保留原始小数位，不猜单位）
    pub value: String,
    /// 单位
    #[serde(default)]
    pub unit: Option<String>,
}

/// 日志行载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LogPayload {
    /// 级别原文
    #[serde(default)]
    pub level: Option<String>,
    /// 标签原文（统一日志的 `[gc,init ]`）
    #[serde(default)]
    pub tags: Vec<String>,
    /// 正文（截断保存）
    pub message: String,
}

/// 一条解析记录（JPA-07-004 §13.2 `ParsedRecord`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedRecord {
    /// 记录标识（本批内唯一）
    pub record_id: String,
    /// 来源引用
    pub source: SourceReference,
    /// 时间
    #[serde(default)]
    pub timestamp: Option<ParsedTimestamp>,
    /// 记录类型原文
    pub record_type: String,
    /// 载荷
    pub payload: ParsedPayload,
    /// 质量
    pub quality: RecordQuality,
}

impl ParsedRecord {
    /// 构造一条记录。
    pub fn new(
        record_id: impl Into<String>,
        source: SourceReference,
        record_type: impl Into<String>,
        payload: ParsedPayload,
        quality: RecordQuality,
    ) -> Self {
        Self {
            record_id: record_id.into(),
            source,
            timestamp: match &payload {
                ParsedPayload::JvmEvent(event) => event.timestamp.clone(),
                _ => None,
            },
            record_type: record_type.into(),
            payload,
            quality,
        }
    }

    /// 是否为部分成功记录。
    pub const fn is_partial(&self) -> bool {
        self.quality.partial
    }

    /// 事件的 epoch 纳秒（可用于排序；未归一时为 `None`）。
    pub fn event_nanos(&self) -> Option<i64> {
        self.timestamp
            .as_ref()
            .and_then(|value| value.normalized.as_deref())
            .and_then(Timestamp::normalized_nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> SourceReference {
        SourceReference::native("src-1", "gclog", "0.1.0")
    }

    #[test]
    fn external_producer_is_distinguishable_in_labels_and_notes() {
        let native = Producer::NativeParser;
        let external = Producer::ExternalTool {
            program: "jfr print --json".to_string(),
            version: Some("21.0.2".to_string()),
        };
        assert_eq!(native.label(), "native-parser");
        assert_eq!(external.label(), "external-tool");
        assert!(external.is_external() && !native.is_external());
        assert!(external.provenance_note().contains("外部工具"));
        assert_eq!(
            external.describe(),
            "external-tool: jfr print --json (JDK 21.0.2)"
        );
    }

    #[test]
    fn location_kind_follows_available_locator_components() {
        assert_eq!(
            reference().with_bytes(100, 40).location_kind(),
            LocationKind::ByteRange
        );
        assert_eq!(
            reference().with_record(7).location_kind(),
            LocationKind::RecordIndex
        );
        assert_eq!(
            reference().location_kind(),
            LocationKind::Unknown,
            "无定位必须承认不可复核"
        );
        assert!(!reference().is_positioned());
        assert!(reference().to_data_location("raw/gc.log").is_none());
        let located = reference()
            .with_bytes(100, 40)
            .to_data_location("raw/gc.log");
        assert_eq!(located.map(|value| value.byte_range).unwrap(), {
            U64Range::new(100, 140).ok()
        });
        let provenance = reference()
            .with_record(3)
            .to_provenance("raw/recording.jfr")
            .expect("有序号即可定位");
        assert!(provenance.is_traceable());
        assert!(provenance.note.unwrap().contains("原生解析器"));
    }

    #[test]
    fn blocking_issue_downgrades_verified_quality() {
        let quality = RecordQuality::verified().with_issue(ParseIssue::error(
            crate::error::issue_codes::FILE_TRUNCATED,
            "尾部截断",
        ));
        assert!(quality.partial, "阻断级问题必须让降级可见");
        assert_eq!(quality.label(), "PARTIAL");
        assert!(quality.has_blocking_issue());
    }

    #[test]
    fn partial_flag_wins_over_confidence_label() {
        let quality = RecordQuality {
            state: QualityState::Verified,
            partial: true,
            ..RecordQuality::default()
        };
        assert_eq!(
            quality.label(),
            "PARTIAL",
            "§9.6 残缺记录必须标 PARTIAL，即使其余字段可信"
        );
    }

    #[test]
    fn serde_tag_keeps_payload_variants_distinguishable() {
        let record = ParsedRecord::new(
            "rec-1",
            reference().with_record(0),
            "jdk.GarbageCollection",
            ParsedPayload::JvmEvent(JvmEventPayload {
                event_name: "jdk.GarbageCollection".to_string(),
                type_id: Some(258),
                ..Default::default()
            }),
            RecordQuality::verified(),
        );
        let text = serde_json::to_string(&record).unwrap();
        assert!(text.contains("\"kind\":\"JVM_EVENT\""), "{text}");
        let back: ParsedRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(back, record, "IR 必须能无损往返（§19.3 可重复性）");
    }
}

#[cfg(test)]
mod size_guards {
    use super::*;

    /// **架构守护**：IR 必须适合成批 `move`。
    ///
    /// 解析产出的量级是百万记录（JPA-08-004），`Vec<ParsedRecord>` 每次 resize
    /// 都会整块搬一次；结构体占位尺寸直接决定内存峰值与缓存命中。
    #[test]
    fn ir_stays_compact_enough_for_batch_moves() {
        assert!(
            std::mem::size_of::<ParsedTimestamp>() <= 160,
            "ParsedTimestamp = {} 字节，归一时间戳必须装箱",
            std::mem::size_of::<ParsedTimestamp>()
        );
        assert!(
            std::mem::size_of::<ParsedPayload>() <= 256,
            "ParsedPayload = {} 字节，大载荷变体必须装箱",
            std::mem::size_of::<ParsedPayload>()
        );
        assert!(
            std::mem::size_of::<ParsedRecord>() <= 768,
            "ParsedRecord = {} 字节，一批 {} 条就会占 {} MB",
            std::mem::size_of::<ParsedRecord>(),
            4096,
            std::mem::size_of::<ParsedRecord>() as u64 * 4096 / (1024 * 1024)
        );
    }
}
