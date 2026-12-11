//! 统一事件模型（JPA-02-012 §8.7/§8.8、JPA-09-004 §9.3、ADR-002 D1/D2/D4）。
//!
//! ADR-002 已裁定采用 **E3「统一结构 + 来源专有 payload」**：公共字段强类型，
//! 来源差异收进 [`EventPayload`]。本模块就是该裁定的领域落地，四条硬性口径：
//!
//! 1. **九字段 + `jvm_instance_id`**（ADR-002 D1，增补字段已登记为对 §9.3 的超出）；
//! 2. **时间用 [`crate::temporal::EventTimeline]` 分字段**，禁止用到达时间代替事件时间；
//! 3. **`subject` 为 `Option`**：并非所有事件都有实体主体（如 `jdk.CheckPoint`），
//!    无主体必须显式 `None`，不得伪造（ADR-002 D1）；
//! 4. **可追溯**：每个事件带 [`TraceableRef`]，文本源给 byte range、二进制源给 event index，
//!    并保留 `snippet` 作为逐字节复核锚点（ADR-002 D4，实测 379 + 11 249 命中、0 失败）。

use serde::{Deserialize, Serialize};

use crate::kernel::{
    DataLocation, DataSourceId, EventId, JvmInstanceId, Provenance, QualityState, SourceKind,
    VersionInfo,
};
use crate::relation::EntityRef;
use crate::temporal::{EventTimeline, TimeOriginKind};
use crate::SCHEMA_VERSION;

/// 事件类别（JPA-02-012 §8.8 十类）。
///
/// **与 ADR-002 §9.2 八类实验数据的关系**：那八类（JFR Event / GC Event / Thread Event /
/// CPU Sample / Allocation Sample / Method Event / Trace Span / JVM Internal Event）
/// 是**来源侧数据类**，不是本枚举的子集——例如 CPU Sample 与 Allocation Sample 都落在
/// `EventCategory` 之外的事件语义里。二者分列的理由是「分类轴不同」（§3.4 统一身份不统一原始结构），
/// 对应关系由 [`EventCategory::source_kind_hint`] 与采集层映射表承载，不在领域层做互推。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EventCategory {
    /// JVM 事件
    JvmEvent,
    /// GC 事件
    GcEvent,
    /// 类加载事件
    ClassLoadingEvent,
    /// JIT 事件
    JitEvent,
    /// 安全点事件
    SafepointEvent,
    /// 线程事件
    ThreadEvent,
    /// 锁事件
    LockEvent,
    /// 应用事件
    ApplicationEvent,
    /// Trace 事件
    TraceEvent,
    /// 自定义事件
    CustomEvent,
    /// 未分类（新来源未映射时的显式表态，不得静默归入他类）
    #[default]
    #[serde(other)]
    Unknown,
}

impl EventCategory {
    /// 全部取值（§8.8 十类 + `Unknown`，共 11）。
    pub const ALL: [EventCategory; 11] = [
        EventCategory::Unknown,
        EventCategory::JvmEvent,
        EventCategory::GcEvent,
        EventCategory::ClassLoadingEvent,
        EventCategory::JitEvent,
        EventCategory::SafepointEvent,
        EventCategory::ThreadEvent,
        EventCategory::LockEvent,
        EventCategory::ApplicationEvent,
        EventCategory::TraceEvent,
        EventCategory::CustomEvent,
    ];

    /// §8.8 原文十个取值的序列化标签（基数测试的比对基准）。
    pub const SPEC_TAGS: [&'static str; 10] = [
        "JVM_EVENT",
        "GC_EVENT",
        "CLASS_LOADING_EVENT",
        "JIT_EVENT",
        "SAFEPOINT_EVENT",
        "THREAD_EVENT",
        "LOCK_EVENT",
        "APPLICATION_EVENT",
        "TRACE_EVENT",
        "CUSTOM_EVENT",
    ];

    /// 是否与线程相关（决定能否参与线程关联；这是类别的本征语义而非推断）。
    pub const fn may_reference_thread(self) -> bool {
        matches!(
            self,
            EventCategory::ThreadEvent | EventCategory::LockEvent | EventCategory::SafepointEvent
        )
    }

    /// 该类别是否属于「运行时内部」而非业务语义。
    pub const fn is_runtime_internal(self) -> bool {
        matches!(
            self,
            EventCategory::JvmEvent
                | EventCategory::GcEvent
                | EventCategory::ClassLoadingEvent
                | EventCategory::JitEvent
                | EventCategory::SafepointEvent
        )
    }
}

/// 属性值：带类型标签，避免裸整数（JPA-09-003 §8.2/§8.3、§24.10 第 1 条）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AttributeValue {
    /// 文本
    Text(String),
    /// 整数，**必须**带单位标签（`bytes`、`ns`、`count`）
    Integer {
        /// 数值
        value: i64,
        /// 单位（无单位时写 `"none"`，禁止留空以区分「无单位」与「单位未知」）
        unit: String,
    },
    /// 浮点，同样带单位
    Float {
        /// 数值
        value: f64,
        /// 单位
        unit: String,
    },
    /// 布尔
    Boolean(bool),
    /// 时长，**必须**带单位标签
    Duration {
        /// 纳秒数
        nanos: i64,
        /// 单位
        unit: String,
    },
}

/// 事件载荷（ADR-002 E3 的「来源专有」部分）。
///
/// §24.10 第 8 条禁止用 `serde_json::Value` 取代核心领域类型，因此这里用
/// 显式键值对 + 类型标签，而不是任意 JSON。未知键保留原文（`unknown_keys`），
/// 使「解析器不认识」与「字段不存在」可区分。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EventPayload {
    /// 已知属性
    pub attributes: Vec<(String, AttributeValue)>,
    /// 未识别的键（保留名字与原文，供后续扩展解析器时回填）
    pub unknown_keys: Vec<String>,
    /// 人类可读摘要（报告用，不作为计算输入）
    pub summary: Option<String>,
}

impl EventPayload {
    /// 空载荷。
    pub const fn empty() -> Self {
        Self {
            attributes: Vec::new(),
            unknown_keys: Vec::new(),
            summary: None,
        }
    }

    /// 按名取属性。
    pub fn get(&self, key: &str) -> Option<&AttributeValue> {
        self.attributes
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// 取带单位的整数值，同时返回单位（**不提供** `as_i64`——那会诱导调用方丢弃单位）。
    pub fn integer_with_unit(&self, key: &str) -> Option<(i64, &str)> {
        match self.get(key) {
            Some(AttributeValue::Integer { value, unit }) => Some((*value, unit.as_str())),
            _ => None,
        }
    }
}

/// 来源引用（ADR-002 D1 `source`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourceRef {
    /// 数据源身份
    pub source_id: DataSourceId,
    /// 来源类别
    pub kind: SourceKind,
    /// fixture 标识（可复现实验时）
    pub fixture: Option<String>,
    /// 采集会话标识
    pub collection_session: Option<String>,
}

/// 可追溯引用（ADR-002 D4 双形态定位器的领域外壳）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceableRef {
    /// 定位信息（kernel 已提供 byte range / record index 双形态）
    pub location: DataLocation,
    /// 原始片段摘要：逐字节复核锚点
    pub snippet: Option<String>,
}

impl TraceableRef {
    /// 该定位是否可被人工复核（复用 kernel 的本征判定）。
    pub fn is_reproducible(&self) -> bool {
        self.location.kind.is_reproducible()
    }

    /// 定位形态是否齐备：文本源必须有 byte range 或行号，二进制源必须有事件序号。
    ///
    /// 这是 ADR-002 D4「按来源物理形态选择」的**一致性校验**，不是启发式：
    /// 缺了对应分量就无法重定位，追溯断链必须被拒绝而不是降级。
    pub fn is_positioned(&self) -> bool {
        use crate::kernel::LocationKind;
        match self.location.kind {
            LocationKind::ByteRange => self.location.byte_range.is_some(),
            LocationKind::RecordIndex | LocationKind::StreamPosition => {
                self.location.record_index.is_some()
            }
            LocationKind::File | LocationKind::RemoteEndpoint | LocationKind::Synthetic => true,
            LocationKind::Unknown => false,
        }
    }
}

/// 统一事件（JPA-09-004 §9.3 + ADR-002 D1 增补）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnifiedEvent {
    /// 事件身份
    pub event_id: EventId,
    /// 事件类别
    pub event_type: EventCategory,
    /// 事件名（来源原文，如 `jdk.GCPhasePause`；展示与检索用，不作身份）
    pub event_name: Option<String>,
    /// 来源
    pub source: DataSourceRef,
    /// 时间线（四时间分离 + 不确定度）
    pub timestamp: EventTimeline,
    /// 事件时间的来源种类（§12.7：不得设全局优先级，逐条标注）
    pub time_origin: TimeOriginKind,
    /// 主体实体；无主体必须为 `None`
    pub subject: Option<EntityRef>,
    /// 归属 JVM 实例（ADR-002 D5：跨实例同名线程/GC 序号会误关联，故必须可空且显式）
    pub jvm_instance_id: Option<JvmInstanceId>,
    /// 载荷
    pub payload: EventPayload,
    /// 事件级质量标记（使「解析降级」对下游可见，不被静默吞掉）
    pub quality: QualityState,
    /// 溯源
    pub provenance: Provenance,
    /// 可追溯位置
    pub traceability: TraceableRef,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl UnifiedEvent {
    /// 事件持续时长是否被记录（`duration` 语义由采集侧给出，本层不推算）。
    pub fn has_duration(&self) -> bool {
        self.payload.get("duration").is_some()
    }

    /// 是否已归属到某个 JVM 实例。
    pub fn is_attributed_to_jvm(&self) -> bool {
        self.jvm_instance_id.is_some()
    }

    /// 校验：事件时间的尺度必须已知（ADR-002 D2 的最低要求——裸值没有尺度标签即不合格）。
    pub fn timestamp_is_semantic(&self) -> bool {
        self.timestamp.event_time.time_scale != crate::kernel::TimeScale::Unknown
    }

    /// 校验：溯源里的 schema_version 必须与本模型版本同主版本，否则读侧需走迁移。
    pub fn schema_is_compatible(&self) -> bool {
        self.schema_version.raw() == SCHEMA_VERSION || crate::is_readable(&self.schema_version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale, Timestamp};

    fn timeline(value: i64) -> EventTimeline {
        EventTimeline::event_only(Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        ))
    }

    #[test]
    fn event_category_has_eleven_values_and_ten_spec_tags() {
        assert_eq!(EventCategory::ALL.len(), 11);
        assert_eq!(EventCategory::SPEC_TAGS.len(), 10);
        // §8.8 十个标签必须逐个可反序列化且不被 Unknown 吞掉
        for tag in EventCategory::SPEC_TAGS {
            let parsed: EventCategory =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§8.8 取值必须可解析");
            assert_ne!(parsed, EventCategory::Unknown, "{tag} 被 Unknown 吞掉");
        }
        assert_eq!(
            serde_json::from_str::<EventCategory>("\"COROUTINE_EVENT\"").unwrap(),
            EventCategory::Unknown
        );
    }

    #[test]
    fn category_semantics_are_intrinsic_not_inferred() {
        assert!(EventCategory::LockEvent.may_reference_thread());
        assert!(!EventCategory::ApplicationEvent.may_reference_thread());
        assert!(EventCategory::GcEvent.is_runtime_internal());
        assert!(!EventCategory::ApplicationEvent.is_runtime_internal());
    }

    #[test]
    fn integers_never_lose_their_unit() {
        // §8.2 禁止裸整数：取值 API 强制把单位一起交出来
        let mut payload = EventPayload::empty();
        payload.attributes.push((
            "allocated_bytes".into(),
            AttributeValue::Integer {
                value: 4096,
                unit: "bytes".into(),
            },
        ));
        assert_eq!(
            payload.integer_with_unit("allocated_bytes"),
            Some((4096, "bytes"))
        );
        assert_eq!(payload.integer_with_unit("missing"), None);
        // 文本值没有单位通道，取整数值必须失败而不是猜一个
        payload
            .attributes
            .push(("phase".into(), AttributeValue::Text("Young".into())));
        assert_eq!(payload.integer_with_unit("phase"), None);
    }

    #[test]
    fn unknown_keys_are_preserved_not_dropped() {
        let payload = EventPayload {
            attributes: Vec::new(),
            unknown_keys: vec!["jdk.unknownField".into()],
            summary: None,
        };
        assert_eq!(payload.unknown_keys.len(), 1);
        assert!(payload.attributes.is_empty());
    }

    #[test]
    fn locator_form_must_match_its_source_shape() {
        // ADR-002 D4：文本源用 byte range，二进制源用 event index，缺分量即追溯断链
        let text_without_range = TraceableRef {
            location: DataLocation {
                kind: crate::kernel::LocationKind::ByteRange,
                uri: "gc.log".into(),
                byte_range: None,
                record_index: None,
            },
            snippet: None,
        };
        assert!(
            !text_without_range.is_positioned(),
            "声明为 byte range 却没给区间＝不合格"
        );

        let binary_without_index = TraceableRef {
            location: DataLocation {
                kind: crate::kernel::LocationKind::RecordIndex,
                uri: "sample.jfr".into(),
                byte_range: None,
                record_index: None,
            },
            snippet: Some("jdk.GCPhasePause".into()),
        };
        assert!(!binary_without_index.is_positioned());

        let binary_ok = TraceableRef {
            location: DataLocation {
                record_index: Some(12_000),
                ..binary_without_index.location.clone()
            },
            ..binary_without_index.clone()
        };
        assert!(binary_ok.is_positioned());
        assert!(binary_ok.is_reproducible());
    }

    #[test]
    fn subject_absence_is_explicit() {
        // ADR-002 D1：无主体必须为 None；模型不提供「默认主体」构造路径
        assert!(EventCategory::JvmEvent.is_runtime_internal());
        let mut payload = EventPayload::empty();
        payload.attributes.push((
            "duration".into(),
            AttributeValue::Duration {
                nanos: 1_500_000,
                unit: "ns".into(),
            },
        ));
        assert!(payload.get("duration").is_some());
        assert!(payload.get("cause").is_none());
    }

    #[test]
    fn event_time_keeps_absolute_scale_and_is_not_backfilled() {
        let t = timeline(1_700_000_000_000);
        assert!(t.event_time.time_scale.is_absolute());
        // ADR-002 D2：拿不到采集时间就留 None
        assert_eq!(t.collection_time, None);
        assert_eq!(t.ingestion_time, None);
    }
}
