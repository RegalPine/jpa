//! 统一事件模型（JPA-09-004 §9.3、JPA-02-011 §5、JPA-02-012）。
//!
//! 三条不可妥协的语义，对应 §9.5 的通过条件：
//! 1. 事件时间与采集时间**分字段存放**，永不合并成一个数；
//! 2. 每个事件都必须能回指原始字节位置（文本源）或记录内序号（二进制源）；
//! 3. 关联关系必须带 `method` + `confidence`，拿不到就留 `unlinked`。

use serde::{Deserialize, Serialize};

/// 事件类型。覆盖 §9.2 要求的八类输入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EventType {
    /// CPU 采样（JFR jdk.ExecutionSample）
    CpuSample,
    /// 分配采样（JFR `jdk.ObjectAllocationSample` / `jdk.PromoteObjectInNewPLAB` / `jdk.PromoteObjectOutsidePLAB`）
    AllocationSample,
    /// GC 事件（JFR jdk.GarbageCollection / GC Log 行）
    GcEvent,
    /// 线程事件（Thread Dump 线程段）
    ThreadEvent,
    /// 方法事件（线程栈帧派生，非 enter/exit 语义）
    MethodEvent,
    /// Trace Span（OTLP JSON）
    TraceSpan,
    /// JVM 内部事件（Safepoint / VM operation / GC phase）
    JvmInternalEvent,
    /// 其它 JFR 事件（周期度量类，§9.2 单列的「JFR Event」）
    JfrEvent,
}

impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            EventType::CpuSample => "CPU_SAMPLE",
            EventType::AllocationSample => "ALLOCATION_SAMPLE",
            EventType::GcEvent => "GC_EVENT",
            EventType::ThreadEvent => "THREAD_EVENT",
            EventType::MethodEvent => "METHOD_EVENT",
            EventType::TraceSpan => "TRACE_SPAN",
            EventType::JvmInternalEvent => "JVM_INTERNAL_EVENT",
            EventType::JfrEvent => "JFR_EVENT",
        }
    }

    /// §9.2 要求的八类实验数据是否全部有真实样本，在 §8 结果里逐项判定。
    pub fn all() -> [EventType; 8] {
        [
            EventType::CpuSample,
            EventType::AllocationSample,
            EventType::GcEvent,
            EventType::ThreadEvent,
            EventType::MethodEvent,
            EventType::TraceSpan,
            EventType::JvmInternalEvent,
            EventType::JfrEvent,
        ]
    }
}

/// 数据来源类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceKind {
    Jfr,
    GcLog,
    ThreadDump,
    OtlpTrace,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::Jfr => "JFR",
            SourceKind::GcLog => "GC_LOG",
            SourceKind::ThreadDump => "THREAD_DUMP",
            SourceKind::OtlpTrace => "OTLP_TRACE",
        }
    }
}

/// 可追溯引用：文本源给字节区间，二进制源给记录序号。
#[derive(Debug, Clone, Serialize)]
pub struct SourceLocator {
    pub kind: SourceKind,
    pub fixture_id: &'static str,
    pub file: String,
    /// 文本源：起始字节偏移
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_start: Option<usize>,
    /// 文本源：结束字节偏移
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_end: Option<usize>,
    /// 文本源：行号（1 起）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_no: Option<usize>,
    /// 二进制源：记录序号
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_index: Option<usize>,
    /// 溯源锚点片段，用于复核定位是否真的对得上
    pub snippet: String,
}

/// 时间尺度与钟域（JPA-02-011 §5.2/§5.3）。
/// 枚举按规范**完整**列出；POC-06 四个来源只跑到其中一部分，
/// 未命中的变体不得为了消告警而删掉（模型完整性就是这个实验要交付的东西）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[allow(dead_code)]
pub enum ClockDomain {
    /// JVM 单调纳秒计时（相对启动）
    JvmMonotonic,
    /// OS 墙钟（可能被 NTP 校正）
    SystemWallclock,
    /// 采集器本地钟
    CollectorWallclock,
    /// 由来源无法判定
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[allow(dead_code)]
pub enum TimeScale {
    EpochMillis,
    EpochMicros,
    EpochNanos,
    MonotonicMillis,
    MonotonicNanos,
    UptimeNanos,
    RelativeSeconds,
    Unknown,
}

/// 事件时间与采集时间，严格分离。
#[derive(Debug, Clone, Serialize)]
pub struct EventTimestamp {
    /// 统一查询用的毫秒索引（由原始值映射而来）
    pub event_time_epoch_ms: i64,
    /// 可得时的纳秒精度时刻；拿不到就是 None（绝不拿毫秒补零冒充）
    pub event_time_epoch_ns: Option<i64>,
    /// 原始值与原始单位，绝不预先折算成裸整数（JPA-09-003 §8.2）
    pub raw_value: String,
    pub raw_scale: TimeScale,
    pub clock_domain: ClockDomain,
    /// 该时间戳的可信精度（纳秒），未知给 None
    pub precision_ns: Option<i64>,
    /// 不确定半宽（纳秒）
    pub uncertainty_ns: Option<i64>,
    /// 本工具读取该来源的时刻（≠ 事件发生时刻）
    pub collected_at_epoch_ms: i64,
    /// 事件时间与采集时间之差（毫秒），仅用于展示，不参与比较
    pub ingest_lag_ms: i64,
    /// 与其它源比较时的可比较性三态（对齐 kernel Timestamp::compare）
    pub comparable: ComparableState,
}

/// 跨源时间比较的三态结论（JPA-02-011 §5.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ComparableState {
    /// 同钟域同尺度，可直接比较
    Direct,
    /// 已按基准映射后可比较（带不确定度）
    Mapped,
    /// 不足以判定先后
    Indeterminate,
}

/// 主体引用（线程/方法/对象/Trace）。
#[derive(Debug, Clone, Serialize)]
pub struct EntityRef {
    pub kind: &'static str,
    pub key: String,
    /// 该引用是如何得到的
    pub method: &'static str,
}

/// 数据质量。
#[derive(Debug, Clone, Serialize)]
pub struct DataQuality {
    /// VERIFIED / OBSERVED / INFERRED / UNKNOWN / UNAVAILABLE / CONFLICTED
    pub state: &'static str,
    /// 完整度：该事件字段是否齐备
    pub completeness: f32,
    pub notes: Vec<String>,
}

/// 出处（谁在什么时候用什么版本产出的）。
#[derive(Debug, Clone, Serialize)]
pub struct Provenance {
    pub producer: String,
    pub schema_version: String,
    pub parser: String,
    /// GOLDEN_FIXTURE / SELF_LIVE / SYNTHETIC
    pub origin: &'static str,
    /// 本工具执行采集/解析的时刻
    pub observed_at_epoch_ms: i64,
}

/// 统一事件（§9.3 最小模型的落地形态）。
#[derive(Debug, Clone, Serialize)]
pub struct UnifiedEvent {
    pub event_id: String,
    pub event_type: EventType,
    pub source: SourceLocator,
    pub timestamp: EventTimestamp,
    pub subject: Option<EntityRef>,
    pub payload: serde_json::Value,
    pub quality: DataQuality,
    pub provenance: Provenance,
    /// 归属的 JVM 实例（POC-02 的身份模型），取不到就是 None + 说明
    pub jvm_instance_id: Option<String>,
}

/// 关联关系：必须带依据与置信度（§9.5 第 4 条）。
#[derive(Debug, Clone, Serialize)]
pub struct EventLink {
    pub from_event: String,
    pub to_event: Option<String>,
    pub to_entity: String,
    pub relation: &'static str,
    pub method: &'static str,
    pub confidence: f32,
    pub evidence: String,
}

/// 未建立关联的显式记录，禁止用「强行配一个」来消掉它（§9.5 第 5 条）。
#[derive(Debug, Clone, Serialize)]
pub struct UnlinkedRecord {
    pub event_id: String,
    pub event_type: &'static str,
    pub reason: String,
    pub candidate_count: usize,
}

pub fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 由 UUIDv7 生成事件 ID：时间有序，天然可与事件时间轴对齐。
pub fn new_event_id() -> String {
    uuid::Uuid::now_v7().to_string()
}
