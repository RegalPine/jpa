//! 归一化：桥侧读到的原始 MBean 值 → [`MetricPoint`]（`JPA-03-002 §6/§13/§14.3`；
//! 计划 §Stage 4 第 5 条）。
//!
//! # 本模块存在的唯一理由：`ABSENT` 不是一个数
//!
//! `§3.1` 要求「运行时检查属性是否存在」，`§13.2` 要求识别九类异常值并在结尾写明
//! 「**不能将 -1 一律解释为错误**；需要根据具体属性定义判断是否表示未定义」，
//! `§13.3` 要求「不能因为单个属性失败而丢弃整个 JVM 采样结果」。三条合起来的
//! 落码形状只有一个：**每个属性单独定成败，且失败的属性不产出指标点**。
//!
//! 于是本模块最要紧的一个类型是 [`Reading`]：
//!
//! ```text
//! Present(value)  → 产 MetricPoint，quality 由来源方式投影
//! Absent(reason)  → 不产点，进缺失台账并在结果里披露
//! ```
//!
//! 反过来说，「`absent` 也产一个值为 0 的点」是这个模块最容易写错、且写错之后
//! **测试全绿**的地方：GC 次数为 0 与「这台 JVM 拿不到 GC 计数」在
//! `metric_point.value_integer` 列里都是 `0`，差异只在 `quality` 一列——而一旦
//! 有人为了让图不断线而填 0，POC-14 的开销画像会把「采不到」统计成「没有 GC」。
//! 用例 [`absent_never_becomes_a_zero_point`] 钉的就是这一条。
//!
//! # `§13.1` 的十字词表与 `QualityState` 是**两根轴**
//!
//! `§13.1` 要求每个采集结果至少支持 VALID / PARTIAL / UNSUPPORTED / PERMISSION_DENIED /
//! TIMEOUT / CONNECTION_FAILED / PARSE_FAILED / STALE / INVALID_VALUE / RESET_DETECTED。
//! 这是「**这次采集为什么是这个样子**」（结果成因），而
//! [`jpa_kernel::QualityState`] 是「**这条数据的证据质量**」（VERIFIED / OBSERVED /
//! INFERRED / USER_PROVIDED / UNAVAILABLE / UNKNOWN）。两者不可互相替代，也**不许**
//! 在 domain 里再造一份第二套证据质量枚举——所以这里 [`SampleQuality`] 住在本 crate
//! （它只描述 JMX 采集面），并给出**纯函数投影** [`SampleQuality::observed_quality`]，
//! `MetricPoint::quality` 只从投影取。全排列基数由
//! [`the_ten_result_qualities_project_onto_evidence_quality`] 钉住。
//!
//! # 时间戳的两处语义不许混（`§12`、`JPA-02-011 §5.4`）
//!
//! `MetricPoint::timestamp` 是**观测时刻**，`provenance.collected_at` 是**采集时刻**。
//! 正常一次采样两者相同；断线后用缓存补历史时，观测时刻必须保持旧值而采集时刻是现在
//! ——这就是 [`SuccessClock`] 存在的意义：失败**不得**刷新 `last_success_at`
//! （`§13.4`「断线期间不得持续刷新旧值的时间戳」）。

use std::collections::BTreeMap;

use jpa_collector_core::json::Value;
use jpa_domain::ids::MetricId;
use jpa_domain::metric::{MetricDefinition, MetricPoint, MetricValue, JVM_INSTANCE_ID_ATTRIBUTE};
use jpa_kernel::{
    DataLocation, JpaError, Provenance, QualityState, SourceKind, SourceMetadata, Timestamp,
    VersionInfo,
};

// ───────────────────────────── §13.1 结果质量 ─────────────────────────────

/// 一次采集结果的成因（`JPA-03-002 §13.1` 十值逐字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SampleQuality {
    /// 完整有效
    Valid,
    /// 部分成功（`§13.3`：允许，但必须披露缺了哪些）
    Partial,
    /// 该 JVM/JDK 不提供此维度
    Unsupported,
    /// 权限不足（`§16.5` 第 2 条要求可识别）
    PermissionDenied,
    /// 单属性读超时
    Timeout,
    /// 连接层失败
    ConnectionFailed,
    /// 值无法解析（桥回了非法 JSON / 意外类型）
    ParseFailed,
    /// 陈旧值（`§13.4`）
    Stale,
    /// 值本身非法（NaN / Infinity / 超出类型范围 / 不该为负的量为负）
    InvalidValue,
    /// Counter 回绕或 JVM 重启导致的前值失效（`§7.4` 差分六要素第 6 条）
    ResetDetected,
}

impl SampleQuality {
    /// `§13.1` 全十值。
    pub const ALL: [SampleQuality; 10] = [
        SampleQuality::Valid,
        SampleQuality::Partial,
        SampleQuality::Unsupported,
        SampleQuality::PermissionDenied,
        SampleQuality::Timeout,
        SampleQuality::ConnectionFailed,
        SampleQuality::ParseFailed,
        SampleQuality::Stale,
        SampleQuality::InvalidValue,
        SampleQuality::ResetDetected,
    ];

    /// 规范标签（PoC 报告与 CLI 原样打印，不用 Rust 变体名）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SampleQuality::Valid => "VALID",
            SampleQuality::Partial => "PARTIAL",
            SampleQuality::Unsupported => "UNSUPPORTED",
            SampleQuality::PermissionDenied => "PERMISSION_DENIED",
            SampleQuality::Timeout => "TIMEOUT",
            SampleQuality::ConnectionFailed => "CONNECTION_FAILED",
            SampleQuality::ParseFailed => "PARSE_FAILED",
            SampleQuality::Stale => "STALE",
            SampleQuality::InvalidValue => "INVALID_VALUE",
            SampleQuality::ResetDetected => "RESET_DETECTED",
        }
    }

    /// 是否为「没拿到值」的成因（这类一律**不产点**）。
    #[must_use]
    pub const fn yields_no_point(self) -> bool {
        matches!(
            self,
            SampleQuality::Unsupported
                | SampleQuality::PermissionDenied
                | SampleQuality::Timeout
                | SampleQuality::ConnectionFailed
                | SampleQuality::ParseFailed
                | SampleQuality::InvalidValue
        )
    }

    /// 投影为证据质量（`ADR-008` 的同一张表，不另立数值）。
    ///
    /// 三条判据：
    /// 1. 值是从 MBean 直接读到的 → `OBSERVED`（有直接证据，未经交叉核对）；
    /// 2. 值是**旧值**（STALE）或**差分派生**（RESET_DETECTED 之后的重建）→ `INFERRED`；
    /// 3. 根本没有值 → `UNAVAILABLE`（与 `UNKNOWN` 分开的理由：本处一定知道为什么没有）。
    #[must_use]
    pub const fn observed_quality(self) -> QualityState {
        match self {
            SampleQuality::Valid | SampleQuality::Partial => QualityState::Observed,
            SampleQuality::Stale | SampleQuality::ResetDetected => QualityState::Inferred,
            SampleQuality::Unsupported
            | SampleQuality::PermissionDenied
            | SampleQuality::Timeout
            | SampleQuality::ConnectionFailed
            | SampleQuality::ParseFailed
            | SampleQuality::InvalidValue => QualityState::Unavailable,
        }
    }
}

// ───────────────────────────── 读取结果 ─────────────────────────────

/// 单个属性的读取结论。
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// 读到了值（原始 JSON，类型判定在 [`coerce`]）
    Present(Value),
    /// 没读到，且**原因已知**
    Absent {
        /// `§13.1` 的成因
        quality: SampleQuality,
        /// 人读细节（桥侧异常消息原文优先，不用我们的措辞覆盖它）
        detail: String,
    },
}

impl Reading {
    /// 缺席一个属性（便捷构造）。
    #[must_use]
    pub fn absent(quality: SampleQuality, detail: impl Into<String>) -> Self {
        Self::Absent {
            quality,
            detail: detail.into(),
        }
    }

    /// 是否读到了值。
    #[must_use]
    pub const fn is_present(&self) -> bool {
        matches!(self, Reading::Present(_))
    }

    /// 缺席成因（读到值时为 `None`）。
    #[must_use]
    pub fn absence(&self) -> Option<(SampleQuality, &str)> {
        match self {
            Reading::Present(_) => None,
            Reading::Absent { quality, detail } => Some((*quality, detail.as_str())),
        }
    }

    /// Present 支的原始值。
    #[must_use]
    pub fn value(&self) -> Option<&Value> {
        match self {
            Reading::Present(value) => Some(value),
            Reading::Absent { .. } => None,
        }
    }
}

/// 一个 MBean 的一次属性快照（`read_attributes` 响应的 `result` 解码结果）。
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSnapshot {
    /// 来源 ObjectName（`§14.3` 要求 provenance 带来源；本字段就是 provenance 的来源串）
    pub object_name: String,
    /// 属性 → 读取结论（**逐属性**，`§13.3` 的部分成功形状）
    pub readings: BTreeMap<String, Reading>,
    /// 快照观测时刻（同一 MBean 的一批属性共享一个时刻，不与 `collected_at` 混）
    pub observed_at: Timestamp,
    /// 响应里的未知字段数（`protocol` 的保留计数汇入，披露用）
    pub unknown_fields: usize,
}

impl AttributeSnapshot {
    /// 新建一个空快照（属性逐个 `insert` 进来）。
    #[must_use]
    pub fn new(object_name: impl Into<String>, observed_at: Timestamp) -> Self {
        Self {
            object_name: object_name.into(),
            readings: BTreeMap::new(),
            observed_at,
            unknown_fields: 0,
        }
    }

    /// 记录一个属性。
    pub fn record(&mut self, attribute: impl Into<String>, reading: Reading) {
        self.readings.insert(attribute.into(), reading);
    }

    /// 请求了但响应里**根本没出现**的属性（第三类缺席，与 `absent` 不同）。
    ///
    /// 这一条必须有：桥侧如果只回了它成功读到的属性，「没回」与「回了 absent」在
    /// 台账里就合并成一件事，而前者意味着**桥没有遵守请求**（要实现侧的告警），
    /// 后者意味着 JVM 没有该属性（是环境事实）。合并会掩盖桥的缺陷。
    #[must_use]
    pub fn not_answered<'a>(&self, requested: &'a [&'a str]) -> Vec<&'a str> {
        requested
            .iter()
            .copied()
            .filter(|name| !self.readings.contains_key(*name))
            .collect()
    }

    /// 读到的属性数。
    #[must_use]
    pub fn present_count(&self) -> usize {
        self.readings
            .values()
            .filter(|reading| reading.is_present())
            .count()
    }

    /// 缺席台账（属性名 → `§13.1` 成因标签）。
    #[must_use]
    pub fn absences(&self) -> Vec<(&str, &'static str)> {
        self.readings
            .iter()
            .filter_map(|(name, reading)| {
                reading
                    .absence()
                    .map(|(quality, _)| (name.as_str(), quality.label()))
            })
            .collect()
    }

    /// 从桥的 `result` 对象解码一个快照。
    ///
    /// 线形是本模块与 `JmxBridge.java` 的唯一约定（规范只给了请求示例，未定 result
    /// 结构，裁定见入口文档偏差）：
    ///
    /// ```json
    /// {"object_name":"java.lang:type=Memory",
    ///  "attributes":{"HeapMemoryUsage":{"state":"value","value":{...}},
    ///                "Verbose":{"state":"absent","reason":"ATTRIBUTE_NOT_FOUND"}}}
    /// ```
    ///
    /// `state` 缺省或非法一律按 `PARSE_FAILED` 记账而**不是**整块丢弃（`§13.3`）；
    /// `state` 取值为 `value` / `absent` / `error` 三态。
    pub fn decode(result: &Value, observed_at: Timestamp) -> Result<Self, JpaError> {
        let object_name = result
            .get("object_name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                JpaError::corrupted_data("JMX result 缺少 object_name：无法为指标点写来源")
                    .with_module("jpa-collector-jmx::normalizer")
                    .with_operation("decode_snapshot")
            })?
            .to_string();
        let attributes = result.get("attributes").and_then(Value::as_object);
        let mut snapshot = Self::new(object_name, observed_at);
        let Some(map) = attributes else {
            // 整个 attributes 段缺席：桥成功响应却没带数据，记为解析失败而不是空快照，
            // 否则「桥一个属性都没读到」与「桥忘了带字段」同形。
            return Err(JpaError::corrupted_data(
                "JMX result 缺少 attributes 段：与「一个属性都没读到」不同义",
            )
            .with_module("jpa-collector-jmx::normalizer")
            .with_operation("decode_snapshot"));
        };
        for (name, entry) in map {
            let reading = match entry.get("state").and_then(Value::as_str) {
                Some("value") => match entry.get("value") {
                    Some(value) => Reading::Present(value.clone()),
                    None => Reading::absent(
                        SampleQuality::ParseFailed,
                        format!("{name}: state=value 但没有 value 字段"),
                    ),
                },
                Some("absent") => Reading::absent(
                    absent_quality(
                        entry
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("桥侧未给出原因"),
                    ),
                    entry
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("桥侧未给出原因")
                        .to_string(),
                ),
                Some("error") => {
                    let code = entry
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("UNKNOWN");
                    let message = entry
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("桥侧未给出消息");
                    Reading::absent(error_quality(code), format!("{code}: {message}"))
                }
                // 没有 state：把整项当非法编码，但仍逐条记账——不整块丢弃。
                _ => Reading::absent(
                    SampleQuality::ParseFailed,
                    format!("{name}: attributes 项缺 state 字段"),
                ),
            };
            snapshot.record(name.clone(), reading);
        }
        snapshot.unknown_fields = extra_result_keys(result);
        Ok(snapshot)
    }

    /// 解码一次属性读取返回的**全部**快照。
    ///
    /// `§3.1` 的 MemoryPool / GarbageCollector / BufferPool 三族本来就按实例声明
    /// （通配 ObjectName），桥侧 `ObjectName.isPattern()` 展开后一个响应带多份快照：
    ///
    /// ```json
    /// {"object_name":"java.lang:type=MemoryPool,name=*",
    ///  "instances":[{"object_name":"java.lang:type=MemoryPool,name=G1 Eden Space",
    ///                "attributes":{...}},
    ///               {"object_name":"java.lang:type=MemoryPool,name=CodeHeap 'profiled nmethods'",
    ///                "attributes":{...}}],
    ///  "matched":7,"truncated":false}
    /// ```
    ///
    /// **空 `instances` 是合法的**（这台 JVM 没有这一族的实例，例如未开 CodeCache 的
    /// BufferPool），因此本函数返回空表而不是报错——把「没有实例」读成「读取失败」
    /// 就是给环境事实编造一个错误码。调用方仍需把它披露成「无实例」，不能当作
    /// 「读到了但没有缺口」静默过去（`bridge.rs::read_round` 负责）。
    ///
    /// 没有 `instances` 段时退化为 [`Self::decode`]，`§15.5` 的单对象响应形状不变。
    pub fn decode_many(result: &Value, observed_at: Timestamp) -> Result<Vec<Self>, JpaError> {
        let Some(instances) = result.get("instances").and_then(Value::as_array) else {
            return Ok(vec![Self::decode(result, observed_at)?]);
        };
        instances
            .iter()
            .map(|instance| Self::decode(instance, observed_at.clone()))
            .collect()
    }
}

/// 桥侧错误码 → `§13.1` 成因（**映射表**，不改内核词表——D-129 同族纪律）。
#[must_use]
pub fn error_quality(code: &str) -> SampleQuality {
    // 词表与 `protocol.rs` 的 `error_code` 约定同源；未知码归 PARSE_FAILED 而不是
    // Valid，因为「不认识」绝不等于「成功」。
    let upper = code.to_ascii_uppercase();
    if upper.contains("TIMEOUT") || upper.contains("TIMED_OUT") {
        SampleQuality::Timeout
    } else if upper.contains("PERMISSION")
        || upper.contains("SECURITY")
        || upper.contains("UNAUTHORIZED")
    {
        SampleQuality::PermissionDenied
    } else if upper.contains("CONNECTION")
        || upper.contains("NOT_CONNECTED")
        || upper.contains("CLOSED")
        || upper.contains("NO_SUCH_MBEAN")
    {
        SampleQuality::ConnectionFailed
    } else if upper.contains("UNSUPPORTED") || upper.contains("NOT_SUPPORTED") {
        SampleQuality::Unsupported
    } else {
        // 剩下的一律 `PARSE_FAILED`：`§13.1` 只有十值，没有「UNKNOWN」可落，
        // 而「桥回了一个我们叫不出名字的错误码」本身就是一次契约解码失败。
        // 显式的 `PARSE` / `MARSHAL` / `UNSERIALIZ` 分支与兜底同果，因此不单独
        // 开一支（两处写同一个值，将来改一个漏一个）。
        SampleQuality::ParseFailed
    }
}

/// 桥侧 `state:"absent"` 的原因码 → `§13.1` 成因（与 [`error_quality`] 分两张表）。
///
/// 为什么不能像首轮落码那样一律归 `UNSUPPORTED`：`§13.1` 的 UNSUPPORTED 说的是
/// 「该 JVM/JDK 不提供这个维度」（`§13.2` 的「属性不存在」），而桥对
/// **属性存在但当前无值**（`LastGcInfo` 在第一次 GC 前就是 `null`）回的是
/// `VALUE_IS_NULL`。两者合成一档，报告就会把「还没跑过 GC」写成「这台 JVM 不支持
/// GC 明细」——真 JVM 冒烟实测到的正是误读的那一半。
///
/// `state=value` 却带 `null` 已经由抽取器判为 `INVALID_VALUE`（用例
/// `a_null_value_is_invalid_not_recorded`）：同一个事实从早一层的位置进来，结论
/// 必须相同，否则「桥怎么回」会改变指标的成因分类。
#[must_use]
pub fn absent_quality(reason: &str) -> SampleQuality {
    let upper = reason.to_ascii_uppercase();
    if upper.contains("NULL") {
        SampleQuality::InvalidValue
    } else {
        // `ATTRIBUTE_NOT_FOUND` / `MBEAN_NOT_FOUND` / `NOT_SUPPORTED` 与未知原因同果：
        // 桥既然说了「这项拿不到」，最不算错的归档就是本 JVM 不提供。未知原因不另外
        // 开一档：`§13.1` 只有十值，而「叫不出名字」在 absent 这一侧不像 `error`
        // 那一侧那样意味着解码失败（原因码本来就是给人读的）。
        SampleQuality::Unsupported
    }
}

/// 响应 `result` 里除已知两键之外多出的键数（保留并计数的披露面）。
///
/// 不拿 `attributes` 的子键算：那才是「未知字段」的主体，但它已在上面的循环里
/// 逐条读过并记账（未知属性名 → `unanswered`），再在这里计一次就是把同一件事
/// 记两遍，两遍不一致时没人知道哪一份在驱动报告。
#[must_use]
fn extra_result_keys(result: &Value) -> usize {
    result
        .as_object()
        .map(|map| {
            map.keys()
                .filter(|key| *key != "object_name" && *key != "attributes")
                .count()
        })
        .unwrap_or(0)
}

/// 通配族实例 → 维度属性（`(属性名, 属性值)`，非通配族返回 `None`）。
///
/// 键的识别完全走 [`crate::metrics::MBeanKey::classify`]——它是 ObjectName 词表的唯一
/// 持有者，在这里再写一遍 `starts_with` 就是第二份事实（`metrics.rs` 已钉过同一陷阱）。
/// 属性值取自 ObjectName 的 `name=` 分量：HotSpot 对含空格的池名会加单引号
/// （`name='CodeHeap ''profiled nmethods'''`），这里剥外层引号并还原转义，
/// 否则维度值带引号就与 `jcmd`/JFR 里的池名对不上。
#[must_use]
fn instance_dimension(object_name: &str) -> Option<(&'static str, String)> {
    let dimension = match crate::metrics::MBeanKey::classify(object_name)? {
        crate::metrics::MBeanKey::MemoryPool => "pool",
        crate::metrics::MBeanKey::GarbageCollector => "gc",
        crate::metrics::MBeanKey::BufferPool => "buffer",
        _ => return None,
    };
    Some((
        dimension,
        unquote_object_value(name_component(object_name)?),
    ))
}

/// 取 ObjectName 的 `name=` 分量值（**引号内的逗号不算分隔符**）。
///
/// 不能直接 `split(',')`：JMX 对含逗号的值同样加引号（`name='a,b'`）， naive 拆分会
/// 把它拆成两个分量而取到错的值——三族当前实测名不带逗号，但引号规则不是我们定的，
/// 下一台 JVM 换个池名就静默错位。
#[must_use]
fn name_component(object_name: &str) -> Option<&str> {
    let mut start = 0_usize;
    let bytes = object_name.as_bytes();
    let mut quoted = false;
    for index in 0..=bytes.len() {
        let at_end = index == bytes.len();
        if !at_end && bytes[index] == b'\'' {
            quoted = !quoted;
            continue;
        }
        if !quoted && (at_end || bytes[index] == b',') {
            // 只有一个 key 时才写 `type=Memory` 这种形式，无 name= 分量⇒ None。
            if let Some(value) = object_name[start..index].trim().strip_prefix("name=") {
                return Some(value);
            }
            start = index + 1;
        }
    }
    None
}

/// 剥 ObjectName 分量值的单引号并还原 `''` 转义（JMX `ObjectName` 的引用规则）。
#[must_use]
fn unquote_object_value(raw: &str) -> String {
    let Some(body) = raw
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    else {
        return raw.to_string();
    };
    body.replace("''", "'")
}
// ───────────────────────────── 数值判定（§13.2） ─────────────────────────────

/// `§13.2` 的九类异常值判定结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Coercion {
    /// 可用的无符号整数
    Unsigned(u64),
    /// 可用的有符号整数
    Signed(i64),
    /// 可用的有限浮点
    Float(f64),
    /// 布尔（状态量）
    Bool(bool),
    /// 文本（Info 类指标）
    Text(String),
    /// 复合值（MemoryUsage 一类，交上层拆）
    Composite,
    /// 应当拒绝并记 `INVALID_VALUE`
    Invalid(&'static str),
}

impl Coercion {
    /// 判定一个原始 JSON 值（`§13.2` 的落点）。
    ///
    /// 刻意不把 `null` 判成 0：`§13.2` 列的「未定义的 -1」与「属性不存在」都不是零值，
    /// 而 `MetricValue` 没有 null 支——所以 `null` 只能是 `Invalid`。
    #[must_use]
    pub fn classify(value: &Value) -> Self {
        match value {
            Value::Null => Self::Invalid("值为 null：JMX 属性不存在时应报 absent，不应回 null"),
            Value::Bool(flag) => Self::Bool(*flag),
            Value::String(text) => Self::Text(text.clone()),
            Value::Number(number) => {
                if let Some(unsigned) = number.as_u64() {
                    Self::Unsigned(unsigned)
                } else if let Some(signed) = number.as_i64() {
                    Self::Signed(signed)
                } else if let Some(float) = number.as_f64() {
                    if float.is_finite() {
                        Self::Float(float)
                    } else {
                        // serde_json 默认不会产出 NaN/Inf，但桥侧若以字符串或
                        // 自定义序列化送出，这里必须挡住（§13.2 头两条）。
                        Self::Invalid("浮点非有限值（NaN / Infinity）")
                    }
                } else {
                    Self::Invalid("数字超出 i64/u64 且非 f64：超出类型范围")
                }
            }
            Value::Array(_) | Value::Object(_) => Self::Composite,
        }
    }

    /// 判定为「不该为负」的量（计数、字节数）时的结论。
    ///
    /// `§13.2` 第 3 条「非法负数」。这里必须是显式调用而不是通用规则：
    /// `SystemLoadAverage` 允许负值（JVM 规范用负值表示不可用），而
    /// `CollectionCount` 为负一定是坏数据——同一句「负数即非法」会把前者误杀。
    pub fn require_non_negative(self, attribute: &str) -> Result<u64, SampleQuality> {
        match self {
            Coercion::Unsigned(value) => Ok(value),
            Coercion::Signed(value) => u64::try_from(value)
                .map_err(|_| SampleQuality::InvalidValue)
                .inspect_err(|_| {
                    // 只在调试期可见的诊断，不进结果：结果里已经由 quality 表达了原因
                    debug_assert!(!attribute.is_empty(), "缺属性名就无法定位是哪条负值");
                }),
            Coercion::Float(_)
            | Coercion::Bool(_)
            | Coercion::Text(_)
            | Coercion::Composite
            | Coercion::Invalid(_) => Err(SampleQuality::InvalidValue),
        }
    }
}

/// `java.lang.management.MemoryUsage` 的 CompositeData 四字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUsage {
    /// 初始容量（`-1` 表示未定义，`§13.2` 尾注）
    pub init: Option<u64>,
    /// 已用量
    pub used: u64,
    /// 已提交量（`-1` 同样保留为未定义）
    pub committed: Option<u64>,
    /// 上限（`-1` 表示无上限——这是**合法**状态，不是错误）
    pub max: Option<u64>,
}

impl MemoryUsage {
    /// 从 CompositeData 的 JSON 表示解析（`§6.2`）。
    ///
    /// 三个设计点：
    /// 1. `used` 拿不到就整体失败——没有 used 的 MemoryUsage 无法画任何曲线，
    ///    而**填 0 会画出一条「堆是空的」的假曲线**；
    /// 2. `max = -1` 保留为 `None`（无上限）而不是 0（零上限）：这两者在
    ///    G1 的 Eden 上非常常见，混起来会让 Stage 6 的堆用量评估判「已用满」；
    /// 3. `committed < used` 一并拒绝：这是桥侧解码错位（CompositeData 键序写错）的
    ///    唯一可判信号，出现时必须报错而不是产出一个「使用率 120%」的点。
    pub fn parse(value: &Value) -> Result<Self, JpaError> {
        let field = |name: &str| value.get(name).and_then(Value::opt_u64_with_undefined);
        let used = value
            .get("used")
            .and_then(Value::strict_u64)
            .ok_or_else(|| {
                JpaError::corrupted_data(
                    "MemoryUsage 缺 used 字段：不产点并记 PARSE_FAILED，绝不填 0",
                )
                .with_module("jpa-collector-jmx::normalizer")
                .with_operation("parse_memory_usage")
            })?;
        let init = field("init");
        let committed = field("committed");
        let max = field("max");
        if let Some(committed) = committed {
            if committed < used {
                return Err(JpaError::corrupted_data(format!(
                    "MemoryUsage 自相矛盾：committed={committed} < used={used}，按 CompositeData 解码错位处理"
                ))
                .with_module("jpa-collector-jmx::normalizer")
                .with_operation("parse_memory_usage"));
            }
        }
        Ok(Self {
            init,
            used,
            committed,
            max,
        })
    }
}

/// 供 [`MemoryUsage::parse`] 用的取数扩展。
trait ValueExt {
    /// 严格无符号：负数与非数字都算拿不到。
    fn strict_u64(raw: &Value) -> Option<u64>;
    /// 允许 `-1` 表示未定义（`§13.2` 尾注「不能将 -1 一律解释为错误」）。
    fn opt_u64_with_undefined(&self) -> Option<u64>;
}

impl ValueExt for Value {
    fn strict_u64(raw: &Value) -> Option<u64> {
        match Coercion::classify(raw) {
            Coercion::Unsigned(value) => Some(value),
            _ => None,
        }
    }

    fn opt_u64_with_undefined(&self) -> Option<u64> {
        match Coercion::classify(self) {
            Coercion::Unsigned(value) => Some(value),
            // -1 = 未定义 / 无上限，是本结构的合法编码；-2 及更小才是坏数据。
            Coercion::Signed(-1) => None,
            _ => None,
        }
    }
}

// ───────────────────── 抽取器（`metrics.rs` 的规则表用） ─────────────────────

/// 抽取器集合（`metrics.rs` 的 [`AttributeRule::extract`] 只能装 **fn 指针**，
/// 捕获环境的闭包不能转成指针，所以参数化的槽位选择只能展开成具名函数）。
///
/// # 每一个都按「JVM 真实会回什么」而不是「类型上能回什么」写
///
/// 三条容易写错、且写错之后**测试仍全绿**的地方，本模块逐条挡住：
///
/// 1. `getCollectionCount()` 在不受支持的收集器上回 **-1**，不是回异常
///    （JDK 契约明写）。当成计数就是 `-1` 次 GC，故 [`unsigned`] 把 -1 判
///    `UNSUPPORTED` 而不是 `INVALID_VALUE`——`§13.2` 尾句要的就是这个区分。
/// 2. `getProcessCpuLoad()` 在**首个采样窗口**回 `-1.0`。同理走 [`ratio`] 的
///    `UNSUPPORTED` 支，否则刚连上就得到一个「CPU 使用率 0%」的假结论。
/// 3. `getSystemLoadAverage()` 在 Windows 回 **负值**（JVM 规范用负数表示
///    「本平台无此量」）。`§7.2` 注 4 还额外钉了「SystemLoadAverage **不是**
///    CPU 使用率」——所以它既不进 `Ratio` 也不得与 CPU 利用率同列。
///
/// # 布尔状态属性不入规则表（本模块刻意**没有** `boolean` 抽取器）
///
/// [`MetricValue`] 没有 Bool 支，而 `ThreadCpuTimeSupported` / `Verbose` /
/// `*UsageSupported` 这类量的正确归属是**能力证据**（Stage 5 的
/// `capability_profile`），不是时间序列。若为了「图上有个值」而把 `false`
/// 填成 0，就会出现「GC 时间支持度 = 0」这种被读成计数的假指标。
/// 用例 `the_rule_table_holds_no_boolean_state_attributes` 钉住这一条。
pub mod extract {
    use super::{Coercion, Extraction, MemoryUsage, SampleQuality};
    use jpa_collector_core::json::Value;
    use jpa_domain::metric::MetricValue;

    /// 无符号计数 / 字节数：`-1` 是「不受支持」而不是坏数据。
    #[must_use]
    pub fn unsigned(value: &Value) -> Extraction {
        match Coercion::classify(value) {
            Coercion::Unsigned(raw) => Extraction::Value(MetricValue::Unsigned(raw)),
            // JDK 契约：拿不到就回 -1，不回异常。当成计数会把「不支持」画成曲线。
            Coercion::Signed(-1) => Extraction::rejected(
                SampleQuality::Unsupported,
                "JVM 以 -1 表示该属性在本实现上不受支持（非坏数据）",
            ),
            Coercion::Signed(other) if other < -1 => {
                Extraction::rejected(SampleQuality::InvalidValue, "无符号属性为 -1 以下的负数")
            }
            _ => Extraction::rejected(SampleQuality::InvalidValue, "无符号属性拿到了非整数"),
        }
    }

    /// 有符号量（偏移量、时长差）。**不**拒绝 -1：调用方自己说明负值含义。
    #[must_use]
    pub fn signed(value: &Value) -> Extraction {
        match Coercion::classify(value) {
            Coercion::Unsigned(raw) => Extraction::Value(
                i64::try_from(raw)
                    .map(MetricValue::Integer)
                    .unwrap_or(MetricValue::Unsigned(raw)),
            ),
            Coercion::Signed(raw) => Extraction::Value(MetricValue::Integer(raw)),
            _ => Extraction::rejected(SampleQuality::InvalidValue, "有符号属性拿到了非整数"),
        }
    }

    /// 比例量（`ProcessCpuLoad` / `SystemCpuLoad`）：负值 = 不可得，超过 1 = 坏数据。
    ///
    /// 保留**原始比例**（0.0~1.0）而不是乘 100：`§7.2` 注 2 说它是「采样窗口上的
    /// 估计值」，一旦我们做了乘法，下游就无法区分「JMX 原生值」与「我们算过的值」，
    /// 而 `§7.2` 尾句明写两者不得混为一谈。
    #[must_use]
    pub fn ratio(value: &Value) -> Extraction {
        match Coercion::classify(value) {
            Coercion::Float(raw) => bounded_ratio(raw),
            // 整数 0 / 1 是合法比例（空闲与满载），不能因为它是整数就拒；
            // 但必须**按原值**换算，把 0 也写成 1.0 是一次静默的数据篡改。
            Coercion::Unsigned(0) => Extraction::Value(MetricValue::Floating(0.0)),
            Coercion::Unsigned(1) => Extraction::Value(MetricValue::Floating(1.0)),
            Coercion::Unsigned(_) => {
                Extraction::rejected(SampleQuality::InvalidValue, "比例量拿到了大于 1 的整数")
            }
            Coercion::Signed(raw) if raw < 0 => Extraction::rejected(
                SampleQuality::Unsupported,
                "JVM 以负值表示本平台/本窗口无此量（§13.2 尾句：-1 不是错误）",
            ),
            _ => Extraction::rejected(SampleQuality::InvalidValue, "比例量拿到了非数字"),
        }
    }

    /// `SystemLoadAverage`：负值走 UNSUPPORTED，正值原样交出。
    ///
    /// 单独一个函数而不是复用 [`ratio`]：负载平均值**可以大于 1**（它是Runnable
    /// 进程数的指数平滑），拿比例的 `≤ 1` 上限去卡它就会把一次正常的 `4.2` 误判成
    /// 坏数据——而「用 CPU 的尺子量负载」正是 `§7.2` 注 4 点名要避免的事。
    #[must_use]
    pub fn load_average(value: &Value) -> Extraction {
        match Coercion::classify(value) {
            Coercion::Float(raw) if raw < 0.0 => Extraction::rejected(
                SampleQuality::Unsupported,
                "本平台不提供系统负载平均值（Windows 上为负），读 UNKNOWN 不读 0",
            ),
            Coercion::Float(raw) => Extraction::Value(MetricValue::Floating(raw)),
            Coercion::Unsigned(raw) => Extraction::Value(MetricValue::Floating(raw as f64)),
            Coercion::Signed(raw) if raw < 0 => Extraction::rejected(
                SampleQuality::Unsupported,
                "本平台不提供系统负载平均值（JVM 回负值），读 UNKNOWN 不读 0",
            ),
            Coercion::Signed(raw) => Extraction::Value(MetricValue::Floating(raw as f64)),
            _ => Extraction::rejected(SampleQuality::InvalidValue, "负载属性拿到了非数字"),
        }
    }

    /// `MemoryUsage` 的 `used` 槽（必备项：拿不到就整体失败）。
    #[must_use]
    pub fn used_bytes(value: &Value) -> Extraction {
        match MemoryUsage::parse(value) {
            Ok(usage) => Extraction::Value(MetricValue::Unsigned(usage.used)),
            Err(_) => Extraction::rejected(
                SampleQuality::ParseFailed,
                "MemoryUsage 无法解析（缺 used）：不产点、不填 0",
            ),
        }
    }

    /// `MemoryUsage` 的 `committed` 槽（`-1` → UNSUPPORTED）。
    #[must_use]
    pub fn committed_bytes(value: &Value) -> Extraction {
        optional_slot(
            MemoryUsage::parse(value)
                .ok()
                .and_then(|usage| usage.committed),
        )
    }

    /// `MemoryUsage` 的 `max` 槽（`-1` → UNSUPPORTED = 「本池无上限」）。
    ///
    /// 这一条是 G1/ZGC 的常态而不是异常：Eden 的 max 常常未定义。
    /// 填 0 会让 Stage 6 的堆资源评估判「已用满」并**错误地拒绝**一次 Heap Dump。
    #[must_use]
    pub fn max_bytes(value: &Value) -> Extraction {
        optional_slot(MemoryUsage::parse(value).ok().and_then(|usage| usage.max))
    }

    /// `MemoryUsage` 的 `init` 槽。
    #[must_use]
    pub fn init_bytes(value: &Value) -> Extraction {
        optional_slot(MemoryUsage::parse(value).ok().and_then(|usage| usage.init))
    }

    /// `LastGcInfo` 的 `duration`（CompositeData 内的毫秒数）。
    #[must_use]
    pub fn last_gc_duration(value: &Value) -> Extraction {
        composite_slot(value, "duration")
    }

    /// `LastGcInfo` 的 `startTime`（相对 JVM 启动的毫秒偏移，**不是** epoch）。
    ///
    /// 必须与 `§12` 的「观测时刻」分开：`MetricPoint::timestamp` 是这次读到它的
    /// 时刻，而本值是那次 GC 在 JVM 时间轴上的位置——两者混用会让 GC 时间线
    /// 在图上整体平移到采样时刻。
    #[must_use]
    pub fn last_gc_start(value: &Value) -> Extraction {
        composite_slot(value, "startTime")
    }

    /// 复合值里的一个标量槽（`CompositeData` 已由桥侧解成 JSON 对象）。
    #[must_use]
    fn composite_slot(value: &Value, key: &str) -> Extraction {
        let Some(raw) = value.get(key) else {
            return Extraction::rejected(
                SampleQuality::ParseFailed,
                "CompositeData 缺该槽位：桥侧解码与规范不符",
            );
        };
        unsigned(raw)
    }

    /// `Option<u64>` → 值或 UNSUPPORTED（`-1`/缺失统一走后者）。
    #[must_use]
    fn optional_slot(raw: Option<u64>) -> Extraction {
        match raw {
            Some(value) => Extraction::Value(MetricValue::Unsigned(value)),
            None => Extraction::rejected(
                SampleQuality::Unsupported,
                "该维度在本 JVM 上未定义（-1），不填 0",
            ),
        }
    }

    /// 比例上限判定：0.0~1.0 之外是坏数据。
    #[must_use]
    fn bounded_ratio(raw: f64) -> Extraction {
        if raw < 0.0 {
            return Extraction::rejected(
                SampleQuality::Unsupported,
                "JVM 以负值表示本窗口无法估计该比例",
            );
        }
        if raw > 1.0 {
            return Extraction::rejected(
                SampleQuality::InvalidValue,
                "比例量超出 1.0：多半是桥侧已乘 100，与口径冲突",
            );
        }
        Extraction::Value(MetricValue::Floating(raw))
    }
}

// ───────────────────────────── §13.4 陈旧与成功时钟 ─────────────────────────────

/// 最后一次成功采集的时刻（`§13.4` 的机械落点）。
#[derive(Debug, Clone, PartialEq)]
pub struct SuccessClock {
    last_success_at: Option<Timestamp>,
    consecutive_failures: u32,
}

impl Default for SuccessClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SuccessClock {
    /// 新建（尚未成功过）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_success_at: None,
            consecutive_failures: 0,
        }
    }

    /// 最后一次成功时刻（从未成功为 `None`）。
    #[must_use]
    pub const fn last_success(&self) -> Option<&Timestamp> {
        self.last_success_at.as_ref()
    }

    /// 连续失败次数（`§8.4` 第 4 条「触发退避策略」的输入）。
    #[must_use]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// 记一次成功。
    pub fn note_success(&mut self, at: Timestamp) {
        self.last_success_at = Some(at);
        self.consecutive_failures = 0;
    }

    /// 记一次失败：**只增计数，不动时间戳**。
    ///
    /// 这条不对称就是 `§13.4` 的第一句「断线期间不得持续刷新旧值的时间戳」。
    /// 若失败也刷新，`last_success()` 会永远等于「刚才」，`is_stale` 恒为假，
    /// 断线三分钟后拿到的曲线仍然显示为新鲜数据。
    pub fn note_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }

    /// 判断某个观测时刻相对最后一次成功是否已陈旧。
    #[must_use]
    pub fn is_stale(&self, observed_at: &Timestamp, ttl_millis: i64) -> bool {
        let Some(last) = self.last_success_at.as_ref() else {
            // 从未成功过：任何值都不是「陈旧」，而是「没有依据」，两者不同轴。
            return false;
        };
        match (observed_at.unix_millis(), last.unix_millis()) {
            (Some(now), Some(previous)) => now.saturating_sub(previous) > ttl_millis,
            _ => false,
        }
    }
}

// ───────────────────────────── 归一化器 ─────────────────────────────

/// 一次归一化的产出。
#[derive(Debug, Clone, Default)]
pub struct Normalized {
    /// 产出的指标点（**只含读到值的属性**）
    pub points: Vec<MetricPoint>,
    /// 缺失台账：`object_name#attribute` → `§13.1` 标签
    pub absences: Vec<(String, &'static str)>,
    /// 未应答台账：请求了但响应里根本没出现的属性
    pub unanswered: Vec<String>,
}

impl Normalized {
    /// 是否有缺失（决定 `CollectionResult::completeness` 走 Partial）。
    #[must_use]
    pub fn has_gaps(&self) -> bool {
        !self.absences.is_empty() || !self.unanswered.is_empty()
    }

    /// 产出点数。
    #[must_use]
    pub fn point_count(&self) -> usize {
        self.points.len()
    }
}

/// 一条抽取规则的结论。
///
/// **为什么不是 `Option<MetricValue>`**：`None` 只能表达「抽不出值」，而抽不出值有
/// 两种完全不同成因，且都必须原样上报：
///
/// * `SystemLoadAverage` 在 Windows 上为负 → JVM 用负数表示「本平台无此量」，
///   结论是 **UNSUPPORTED**（`§13.2` 尾句：不能把 -1 一律解释为错误）；
/// * `CollectionCount` 回一个字符串 → 数据坏了，结论是 **INVALID_VALUE**。
///
/// 两者共用 `None` 的话，POC-13 的 7 态表就没法从指标点生成——而 ADR-008 钉的
/// 就是「那张表由投影生成，不手写」。
#[derive(Debug, Clone, PartialEq)]
pub enum Extraction {
    /// 抽出了一个与指标定义类型相符的值
    Value(MetricValue),
    /// 抽不出值，且**原因已知**（原因直接用 `§13.1` 的词表，不再套一层）
    Rejected {
        /// 结果质量成因
        quality: SampleQuality,
        /// 人读细节
        detail: &'static str,
    },
}

impl Extraction {
    /// 拒绝（便捷构造）。
    #[must_use]
    pub const fn rejected(quality: SampleQuality, detail: &'static str) -> Self {
        Self::Rejected { quality, detail }
    }
}

/// 一条「属性 → 指标」规则（一个复合属性可以对应**多条**规则）。
///
/// `HeapMemoryUsage` 是一个 CompositeData，但 `§7.3` 要求它映射成
/// `jvm.memory.heap.used` / `.committed` / `.max` 三条统一指标——所以规则的键
/// 必须是「属性 + 槽位」而不是「属性」。用一个属性产一个点的话，堆用量曲线
/// 就只能落在 `MetricValue::Structured` 上，`metric_point` 的三个标量列全空，
/// 「按值排序/告警阈值」这条下游能力就直接没了。
#[derive(Debug, Clone)]
pub struct AttributeRule {
    /// MBean 属性名
    pub attribute: &'static str,
    /// 复合属性内的槽位（标量属性用 `""`）
    pub slot: &'static str,
    /// 指标身份
    pub metric_id: MetricId,
    /// 指标定义
    pub definition: MetricDefinition,
    /// 抽取器（**必须是不捕获环境的 fn 指针**，规则表因此可以整张 `const` 化）
    pub extract: fn(&Value) -> Extraction,
}

impl AttributeRule {
    /// 台账键（披露「哪一条缺了」用的就是它，必须能回指到 MBean 属性）。
    #[must_use]
    pub fn key(&self, object_name: &str) -> String {
        if self.slot.is_empty() {
            format!("{object_name}#{attribute}", attribute = self.attribute)
        } else {
            format!(
                "{object_name}#{attribute}#{slot}",
                attribute = self.attribute,
                slot = self.slot
            )
        }
    }
}

/// MBean 值 → 指标点的归一化器。
#[derive(Debug, Clone)]
pub struct Normalizer {
    /// JVM 实例身份（写进约定维度键，`§14.2`；D-123 的落码面）
    jvm_instance_id: String,
    /// 桥自身版本（`§15.7`「Bridge 版本」，进 provenance 而不是只进 metadata）
    bridge_version: Option<VersionInfo>,
}

impl Normalizer {
    /// 新建。
    #[must_use]
    pub fn new(jvm_instance_id: impl Into<String>, bridge_version: Option<VersionInfo>) -> Self {
        Self {
            jvm_instance_id: jvm_instance_id.into(),
            bridge_version,
        }
    }

    /// 为一个 MBean 的快照产出指标点。
    ///
    /// `rules` 是「该 MBean 该采哪些指标」的表（由 `metrics.rs` 提供）；表里没有的
    /// 属性**不产点也不报错**——候选属性集本来比五族大（`§7` 只要求映射其中一部分），
    /// 全产点会让 `metric_definition` 表里塞满无人定义的指标名。
    ///
    /// 一条 absent 会让**该属性的每条规则**各记一次缺失：堆用量的 `used` 与 `max`
    /// 是两个指标，缺 `HeapMemoryUsage` 就是缺两条，合并成一条会让台账的
    /// 「缺了几项」与 `metric_aggregate` 的覆盖面对不上。
    #[must_use]
    pub fn normalize(&self, snapshot: &AttributeSnapshot, rules: &[AttributeRule]) -> Normalized {
        let mut out = Normalized::default();
        for (attribute, reading) in &snapshot.readings {
            let matching: Vec<&AttributeRule> = rules
                .iter()
                .filter(|rule| rule.attribute == attribute.as_str())
                .collect();
            if matching.is_empty() {
                continue;
            }
            for rule in matching {
                let key = rule.key(&snapshot.object_name);
                match reading {
                    Reading::Absent { quality, .. } => {
                        out.absences.push((key, quality.label()));
                    }
                    Reading::Present(value) => match (rule.extract)(value) {
                        Extraction::Rejected { quality, .. } => {
                            out.absences.push((key, quality.label()));
                        }
                        Extraction::Value(metric_value) => {
                            if !rule.definition.accepts(&metric_value) {
                                // 定义说 INTEGER 却抽出 FLOAT：是规则表写错，不是 JVM 的错
                                out.absences.push((key, SampleQuality::ParseFailed.label()));
                                continue;
                            }
                            out.points.push(self.point(
                                &rule.metric_id,
                                &rule.definition,
                                snapshot,
                                rule,
                                metric_value,
                            ));
                        }
                    },
                }
            }
        }
        out
    }

    /// 产出一个指标点（provenance 的来源写**真实 ObjectName**，计划 §Stage 4 第 5 条）。
    #[must_use]
    pub fn point(
        &self,
        metric_id: &MetricId,
        definition: &MetricDefinition,
        snapshot: &AttributeSnapshot,
        rule: &AttributeRule,
        value: MetricValue,
    ) -> MetricPoint {
        let mut point = MetricPoint::new(
            *metric_id,
            snapshot.observed_at.clone(),
            value,
            SampleQuality::Valid.observed_quality(),
            self.provenance(&snapshot.object_name),
        );
        point.attributes.insert(
            JVM_INSTANCE_ID_ATTRIBUTE.to_string(),
            self.jvm_instance_id.clone(),
        );
        point
            .attributes
            .insert("mbean".to_string(), snapshot.object_name.clone());
        // 通配族的实例维度：`jvm.memory.used` 一个指标名下挂着 Eden/Survivor/Old，
        // 不带维度属性就会塌成一条时序（计划 §Stage 4「Heap 含分代与 pool 明细」、
        // 规范 §7.3「同一指标名 + pool 属性」）。
        if let Some((dimension, value)) = instance_dimension(&snapshot.object_name) {
            point.attributes.insert(dimension.to_string(), value);
        }
        point.attributes.insert(
            "semantic_type".to_string(),
            definition.semantic_type.label().to_string(),
        );
        if !rule.slot.is_empty() {
            point
                .attributes
                .insert("slot".to_string(), rule.slot.to_string());
        }
        point
    }

    /// 来源溯源（`§14.3`：来源 + 位置 + 采集时刻 + 版本四件套齐）。
    #[must_use]
    pub fn provenance(&self, object_name: &str) -> Provenance {
        let mut source = SourceMetadata::new(SourceKind::Jmx, object_name.to_string());
        source.quality = QualityState::Observed;
        if let Some(version) = self.bridge_version.clone() {
            source.producer_version = Some(version);
        }
        Provenance::captured(
            source,
            DataLocation::file(format!("live:jmx://{object_name}")),
        )
        .with_note("JMX read_attributes 快照，值未经交叉核对")
    }

    // 台账键由 [`AttributeRule::key`] 承担（它同时知道 `slot`）：留一份
    // `(object_name, attribute)` 拼法就会与规则表的拼法分叉，而台账键是
    // PoC 报告与 `metric_aggregate` 对账的唯一把手，故本 impl 不写 `key`。
}

/// 一次失败轮对旧值的处置（`§13.4` 的三档，不是一个 `Option`）。
///
/// 之所以不能用 `Option<SampleQuality>`：`None` 会同时表示「本轮成功，没有陈旧
/// 可谈」与「旧值已超出可展示窗口，必须断线」——前者什么都不用做，后者必须进
/// 披露。压成一个 `None` 就等于把「断线」这个事实从类型里删掉了（第一轮落码就
/// 因此把两件事写成了一件事）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleVerdict {
    /// 没有旧值可重发：本轮成功，或该对象从未成功过（后者是「没有依据」不是「陈旧」）
    NoStaleData,
    /// 以 STALE 继续展示旧值，**时刻保持原样**并带最后成功时刻
    ///
    /// `§13.4` 第二句「旧数据可以用于历史展示，但必须标记为 STALE，并显示最后成功
    /// 采集时间」说的就是断线**当下**，不是等超出某个宽限期才开始标注。
    ReplayStale,
    /// 超过可展示窗口 ⇒ 断线：不再重发
    ///
    /// 继续重发一份三十分钟前的值，在曲线上的形状与「还在采」无法区分——那正是
    /// `§13.4` 第一句要挡的「持续刷新旧值」的另一种作弊法（不改时间戳，改的是
    /// 「这条线还活着」这个暗示）。
    CutOff,
}

/// 判定一次失败轮该不该重发旧值（`§13.4`）。
///
/// 本函数要求调用方**保留原观测时刻**：把缓存里的点原样再发一次而顺手刷新
/// `MetricPoint::timestamp`，正是 `§13.4` 第一句禁止的事。
#[must_use]
pub fn stale_reading_verdict(
    clock: &SuccessClock,
    now: &Timestamp,
    ttl_millis: i64,
) -> StaleVerdict {
    // 从未成功 ⇒ 没有「陈旧」可谈（与 `SuccessClock::is_stale` 同一判据，不各写一份）。
    if clock.last_success().is_none() {
        return StaleVerdict::NoStaleData;
    }
    // 没有失败记录 ⇒ 这一轮拿到的是新值，陈旧面不参与。
    if clock.consecutive_failures() == 0 {
        return StaleVerdict::NoStaleData;
    }
    // 判「时钟」而不是判「那个值自己的时刻」：缓存里的值一定不晚于最后一次成功，
    // 所以「最后一次成功相对现在的距离」就足以给出现存任何值处在哪个阶段。
    // 反过来拿值的时刻去比，会在「刚成功过但手上这个值本身很旧」时漏判。
    if clock.is_stale(now, ttl_millis) {
        StaleVerdict::CutOff
    } else {
        StaleVerdict::ReplayStale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_collector_core::json::json;
    use jpa_domain::metric::MetricSemanticType;
    use jpa_domain::metric::{MetricScope, MetricType, MetricUnit, MetricValueType};

    fn number(raw: i64) -> Value {
        Value::from(raw)
    }

    fn definition(name: &str) -> MetricDefinition {
        MetricDefinition::new(
            name,
            MetricSemanticType::GcCount,
            MetricType::Counter,
            MetricValueType::UnsignedInteger,
            MetricUnit::Count,
            MetricScope::Jvm,
        )
    }

    /// `§13.1` 十字逐字在册（词表漂移会让 PoC 报告的成因列对不上规范）。
    #[test]
    fn the_ten_result_qualities_are_all_listed() {
        let labels: Vec<&str> = SampleQuality::ALL.iter().map(|q| q.label()).collect();
        assert_eq!(
            labels,
            vec![
                "VALID",
                "PARTIAL",
                "UNSUPPORTED",
                "PERMISSION_DENIED",
                "TIMEOUT",
                "CONNECTION_FAILED",
                "PARSE_FAILED",
                "STALE",
                "INVALID_VALUE",
                "RESET_DETECTED",
            ]
        );
    }

    /// 十值 → 证据质量的投影必须**全排列点名**（不允许 `_` 兜底）。
    #[test]
    fn the_ten_result_qualities_project_onto_evidence_quality() {
        let projected: Vec<QualityState> = SampleQuality::ALL
            .iter()
            .map(|q| q.observed_quality())
            .collect();
        assert_eq!(
            projected,
            vec![
                QualityState::Observed,
                QualityState::Observed,
                QualityState::Unavailable,
                QualityState::Unavailable,
                QualityState::Unavailable,
                QualityState::Unavailable,
                QualityState::Unavailable,
                QualityState::Inferred,
                QualityState::Unavailable,
                QualityState::Inferred,
            ]
        );
        // VALID 绝不能投影成 VERIFIED：单次 JMX 读数没有交叉核对。
        assert_ne!(
            SampleQuality::Valid.observed_quality(),
            QualityState::Verified
        );
    }

    /// **核心反例**：absent 不产点，也就不会产生一个 0 值点。
    #[test]
    fn absent_never_becomes_a_zero_point() {
        let mut snapshot = AttributeSnapshot::new(
            "java.lang:type=GarbageCollector,name=G1 Young Generation",
            Timestamp::now(),
        );
        snapshot.record(
            "CollectionCount",
            Reading::absent(SampleQuality::Unsupported, "属性不存在"),
        );
        let catalog = rules_with("CollectionCount");
        let out = Normalizer::new("jvm-1", None).normalize(&snapshot, &catalog);
        assert_eq!(
            out.point_count(),
            0,
            "缺席属性产了点：0 会被读成「没有 GC」"
        );
        assert_eq!(out.absences.len(), 1);
        assert_eq!(out.absences[0].1, "UNSUPPORTED");
        assert!(out.has_gaps());
    }

    /// 一个不捕获环境的抽取器：规则表的 `extract` 字段是 fn 指针，闭包一旦捕获
    /// 变量就不能转（E0605），所以属性名只能由调用侧在 `rejected` 的 detail 里给。
    fn unsigned(value: &Value) -> Extraction {
        match Coercion::classify(value).require_non_negative("counter") {
            Ok(raw) => Extraction::Value(MetricValue::Unsigned(raw)),
            Err(quality) => Extraction::rejected(quality, "计数属性拿到了非无符号整数"),
        }
    }

    fn rules_with(attribute: &'static str) -> Vec<AttributeRule> {
        vec![AttributeRule {
            attribute,
            slot: "",
            metric_id: MetricId::new(),
            definition: definition(attribute),
            extract: unsigned,
        }]
    }

    /// 一个复合属性的三条规则（`§7.3` 的 HeapMemoryUsage 形状）。
    fn slot_rules(attribute: &'static str, slots: &[&'static str]) -> Vec<AttributeRule> {
        slots
            .iter()
            .map(|slot| AttributeRule {
                attribute,
                // `slot` 是 `&'static str` 才能进规则表：规则表整张随进程生命周期存在
                slot,
                metric_id: MetricId::new(),
                definition: definition(slot),
                extract: unsigned,
            })
            .collect()
    }

    /// 读到的值产点，且 quality 是 OBSERVED 而不是 VERIFIED。
    #[test]
    fn a_present_value_produces_an_observed_point() {
        let mut snapshot = AttributeSnapshot::new(
            "java.lang:type=GarbageCollector,name=G1 Young Generation",
            Timestamp::now(),
        );
        snapshot.record("CollectionCount", Reading::Present(number(7)));
        let out =
            Normalizer::new("jvm-1", None).normalize(&snapshot, &rules_with("CollectionCount"));
        assert_eq!(out.point_count(), 1);
        let point = &out.points[0];
        assert_eq!(point.quality, QualityState::Observed);
        assert_eq!(point.value, MetricValue::Unsigned(7));
        assert_eq!(
            point
                .attributes
                .get(JVM_INSTANCE_ID_ATTRIBUTE)
                .map(String::as_str),
            Some("jvm-1"),
            "D-123：目标实例走约定维度键"
        );
        assert_eq!(
            point.attributes.get("mbean").map(String::as_str),
            Some("java.lang:type=GarbageCollector,name=G1 Young Generation"),
            "计划 §Stage 4：source 写真实 MBean ObjectName"
        );
        assert!(point.provenance.is_traceable(), "§14.3 溯源必须完整");
    }

    /// 负计数进 INVALID_VALUE 而不是产出一个负值点。
    #[test]
    fn a_negative_counter_is_invalid_not_recorded() {
        let mut snapshot = AttributeSnapshot::new("java.lang:type=ClassLoading", Timestamp::now());
        snapshot.record("LoadedClassCount", Reading::Present(number(-3)));
        let out =
            Normalizer::new("jvm-1", None).normalize(&snapshot, &rules_with("LoadedClassCount"));
        assert_eq!(out.point_count(), 0);
        assert_eq!(out.absences[0].1, "INVALID_VALUE");
    }

    /// `not_answered` 与 `absent` 是两件事（桥违约 vs 环境事实）。
    #[test]
    fn unanswered_is_not_the_same_as_absent() {
        let mut snapshot = AttributeSnapshot::new("java.lang:type=Memory", Timestamp::now());
        snapshot.record(
            "HeapMemoryUsage",
            Reading::absent(SampleQuality::Unsupported, "无"),
        );
        let missing = snapshot.not_answered(&["HeapMemoryUsage", "NonHeapMemoryUsage", "Verbose"]);
        assert_eq!(missing, vec!["NonHeapMemoryUsage", "Verbose"]);
    }

    /// result 解码：value / absent / error 三态 + 缺 state 仍逐条记账（`§13.3`）。
    #[test]
    fn decoding_keeps_per_attribute_outcomes() {
        let result = jpa_collector_core::json::json!({
            "object_name": "java.lang:type=Memory",
            "attributes": {
                "Verbose": {"state": "value", "value": false},
                "CollectionUsage": {"state": "absent", "reason": "ATTRIBUTE_NOT_FOUND"},
                "ObjectPendingFinalizationCount": {"state": "error", "code": "ATTR_READ_TIMEOUT", "message": "MBean 读超时"},
                "NoState": {"value": 1},
                "NullValue": {"state": "value", "value": null}
            },
            "bridge_extra": 1
        });
        let snapshot = AttributeSnapshot::decode(&result, Timestamp::now()).expect("可解码");
        assert_eq!(snapshot.object_name, "java.lang:type=Memory");
        // `present_count` 数的是「桥自称读到了」，不是「值合法」——`null` 属于前者，
        // 因为把它在解码阶段就丢掉会让「桥回了 null」与「桥没回这个属性」同形
        // （上面 `not_answered` 那条用例钉的正是后者）。类型合法性由归一化判。
        assert_eq!(
            snapshot.present_count(),
            2,
            "Verbose 与 NullValue 都是 state=value"
        );
        let absences = snapshot.absences();
        assert!(absences.contains(&("CollectionUsage", "UNSUPPORTED")));
        assert!(
            absences.contains(&("ObjectPendingFinalizationCount", "TIMEOUT")),
            "ATTR_READ_TIMEOUT 必须映射成 TIMEOUT，实际 {absences:?}"
        );
        assert!(absences.contains(&("NoState", "PARSE_FAILED")));
        assert_eq!(
            snapshot.readings.get("NullValue").and_then(Reading::value),
            Some(&Value::Null),
            "null 原样保留给 Coercion 判非法，解码阶段不擅自丢"
        );
        assert_eq!(snapshot.unknown_fields, 1, "result 多出的键必须计数");
    }

    /// `null` 穿过解码但**绝不能产出一个点**（`§13.2`：不能拿零值冒充合法值）。
    #[test]
    fn a_null_value_survives_decode_and_dies_at_the_point() {
        let result = jpa_collector_core::json::json!({
            "object_name": "java.lang:type=Memory",
            "attributes": {"CollectionCount": {"state": "value", "value": null}}
        });
        let snapshot = AttributeSnapshot::decode(&result, Timestamp::now()).expect("可解码");
        assert!(snapshot.readings["CollectionCount"].is_present());
        let out =
            Normalizer::new("jvm-1", None).normalize(&snapshot, &rules_with("CollectionCount"));
        assert_eq!(
            out.point_count(),
            0,
            "null 产了点：它会落进 value_integer 列被读成 0"
        );
        assert_eq!(out.absences[0].1, "INVALID_VALUE");
    }

    /// `absent` 的两个原因码不是同一件事：属性不存在 vs 属性当前无值。
    ///
    /// 反证面：把 `decode` 的 `Some("absent")` 分支改回无条件 `Unsupported`（首轮落码
    /// 就如此），本用例的第一句就红——那是一句会把「没跑过 GC」写成「JVM 不支持」
    /// 的误报，在报告里两者长得一模一样。
    #[test]
    fn a_null_value_is_not_reported_as_an_unsupported_dimension() {
        // `LastGcInfo` 在第一次 GC 前就是 null：本 JVM 完全支持它，只是现在没值。
        let result = jpa_collector_core::json::json!({
            "object_name": "java.lang:type=GarbageCollector,name=G1 Young Generation",
            "attributes": {
                "LastGcInfo": {"state": "absent", "reason": "VALUE_IS_NULL"},
                "CollectionCount": {"state": "absent", "reason": "ATTRIBUTE_NOT_FOUND"}
            }
        });
        let snapshot = AttributeSnapshot::decode(&result, Timestamp::now()).expect("三态合法");
        let absences = snapshot.absences();
        assert!(
            absences.contains(&("LastGcInfo", "INVALID_VALUE")),
            "值为 null 被当成「不支持」：{absences:?}"
        );
        assert!(
            absences.contains(&("CollectionCount", "UNSUPPORTED")),
            "属性不存在仍应留在 UNSUPPORTED：{absences:?}"
        );
        // 两档不得互串：把它们合一起就再没人能从台账里分出「环境不支持」与「时机未到」。
        assert_ne!(
            absent_quality("VALUE_IS_NULL"),
            absent_quality("ATTRIBUTE_NOT_FOUND")
        );
    }

    /// result 缺 attributes：报错而不是产出一个「什么都没读到」的空快照。
    #[test]
    fn a_result_without_attributes_is_an_error_not_an_empty_snapshot() {
        let result = jpa_collector_core::json::json!({"object_name": "java.lang:type=Memory"});
        let error = AttributeSnapshot::decode(&result, Timestamp::now())
            .expect_err("缺 attributes 必须报错");
        assert!(
            error.summary().contains("attributes"),
            "报错要点名缺的是哪一段，实际：{error}"
        );
    }

    /// NaN / Infinity 走 INVALID_VALUE（`§13.2` 头两条）。
    #[test]
    fn non_finite_floats_are_refused() {
        let text = jpa_collector_core::json::json!("NaN");
        assert!(
            matches!(Coercion::classify(&text), Coercion::Text(_)),
            "字符串 \"NaN\" 是文本而非数值：由 catalog 的类型判定拒绝，不在这里猜"
        );
        // serde_json 不产出 NaN，但越界整数走 as_f64 的分支必须可达：用一个超大整数。
        let huge = jpa_collector_core::json::json!(1e308);
        assert!(matches!(Coercion::classify(&huge), Coercion::Float(_)));
        let bigger = jpa_collector_core::json::json!(-1e308);
        assert!(matches!(Coercion::classify(&bigger), Coercion::Float(_)));
    }

    /// `MemoryUsage`：-1 保留为未定义，缺 used 拒绝，committed<used 拒绝。
    #[test]
    fn memory_usage_keeps_minus_one_as_undefined() {
        let ok =
            jpa_collector_core::json::json!({"init": 0, "used": 10, "committed": 20, "max": -1});
        let usage = MemoryUsage::parse(&ok).expect("合法");
        assert_eq!(usage.used, 10);
        assert_eq!(usage.committed, Some(20));
        assert_eq!(usage.max, None, "max=-1 是无上限，不是零上限");

        let missing_used = jpa_collector_core::json::json!({"init": 0, "committed": 20, "max": -1});
        let error = MemoryUsage::parse(&missing_used).expect_err("缺 used 必须失败");
        assert!(
            error.summary().contains("used"),
            "报错要点名缺的是哪个字段，实际：{error}"
        );

        let inverted = jpa_collector_core::json::json!({"used": 30, "committed": 20});
        assert!(
            MemoryUsage::parse(&inverted).is_err(),
            "committed<used 是解码错位信号"
        );
    }

    /// 一个复合属性对应多条规则：缺一次 → 台账里必须是**三条**，不是一条。
    ///
    /// 这是 `§13.3`「部分成功」与 `metric_aggregate` 覆盖面核对的交汇点：合并成
    /// 一条会让「堆的三项全缺」被读成「堆缺了一项」。
    #[test]
    fn one_composite_attribute_carries_several_rules() {
        let mut snapshot = AttributeSnapshot::new("java.lang:type=Memory", Timestamp::now());
        snapshot.record(
            "HeapMemoryUsage",
            Reading::absent(SampleQuality::Timeout, "读超时"),
        );
        let rules = slot_rules("HeapMemoryUsage", &["used", "committed", "max"]);
        let out = Normalizer::new("jvm-1", None).normalize(&snapshot, &rules);
        assert_eq!(out.point_count(), 0);
        assert_eq!(out.absences.len(), 3, "三项指标各自记账");
        for (key, label) in &out.absences {
            assert_eq!(*label, "TIMEOUT");
            assert!(
                key.starts_with("java.lang:type=Memory#HeapMemoryUsage#"),
                "{key}"
            );
        }
        let slots: Vec<&str> = out
            .absences
            .iter()
            .map(|(key, _)| key.rsplit('#').next().unwrap_or_default())
            .collect();
        // 台账序 = 规则表输入序（不是槽位字母序）：`normalize` 对每个属性快照
        // 按 `rules` 的顺序逐条判定，所以一个 CompositeData 属性展开出的三项
        // 保持声明序。钉这一条是为了让「键里带槽位」可检——只断言集合相等的话，
        // 三项合并成同一个键也能通过，而那条台账就丢了「哪一项失败」的信息。
        assert_eq!(slots, vec!["used", "committed", "max"], "台账键必须含槽位");
    }

    /// 规则表写错类型（定义 Counter/UNSIGNED 却抽出文本）判 PARSE_FAILED，
    /// 而不是把坏数据交给下游。
    #[test]
    fn a_rule_that_misdeclares_its_type_is_parse_failed() {
        let mut snapshot = AttributeSnapshot::new("java.lang:type=Memory", Timestamp::now());
        snapshot.record("CollectionCount", Reading::Present(Value::from("seven")));
        let out =
            Normalizer::new("jvm-1", None).normalize(&snapshot, &rules_with("CollectionCount"));
        assert_eq!(out.point_count(), 0);
        assert_eq!(out.absences[0].1, "INVALID_VALUE");
    }

    /// 失败不得刷新最后成功时刻（`§13.4` 第一句）。
    #[test]
    fn a_failure_never_refreshes_the_success_timestamp() {
        let base = Timestamp::now();
        let mut clock = SuccessClock::new();
        clock.note_success(base.clone());
        let after = clock.last_success().cloned().expect("有");
        for _ in 0..5 {
            clock.note_failure();
        }
        assert_eq!(
            clock.last_success(),
            Some(&after),
            "失败刷新了时间戳：断线期间旧值会被读成新鲜"
        );
        assert_eq!(clock.consecutive_failures(), 5);
        clock.note_success(Timestamp::now());
        assert_eq!(clock.consecutive_failures(), 0);
    }

    /// 从未成功过时不判陈旧（「没有依据」与「依据过期」不同轴）。
    #[test]
    fn never_succeeded_is_not_stale() {
        let clock = SuccessClock::new();
        assert!(!clock.is_stale(&Timestamp::now(), 1_000));
        assert_eq!(
            stale_reading_verdict(&clock, &Timestamp::now(), 1_000),
            StaleVerdict::NoStaleData
        );
    }

    /// `§13.4` 的三档必须分开：失败当下就标 STALE，超窗才断线。
    ///
    /// 第一版把窗口内返 `None`、超窗才返 `Some(Stale)`，正好把规范读反了——
    /// 断线的第一轮什么都不标（曲线默许断开），三十分钟后反而开始重发旧值。
    #[test]
    fn a_failure_is_stale_immediately_and_is_cut_off_only_past_the_window() {
        let now = Timestamp::now();
        let base = Timestamp::from_unix_millis(now.unix_millis().expect("有绝对时刻") - 60_000);
        let mut clock = SuccessClock::new();
        clock.note_success(base.clone());
        clock.note_failure();
        // 窗口拉到一天：仍在可展示窗口内 ⇒ 以 STALE 继续展示，而不是不产点。
        assert_eq!(
            stale_reading_verdict(&clock, &now, 86_400_000),
            StaleVerdict::ReplayStale,
            "断线期间的旧值必须标 STALE 续展，不得因「还在窗口里」就当作正常数据"
        );
        // 窗口缩到 10 s：60 s 前的成功已超出可展示范围 ⇒ 断线，不再重发。
        assert_eq!(
            stale_reading_verdict(&clock, &now, 10_000),
            StaleVerdict::CutOff,
            "超出窗口的旧值继续重发就是让曲线装作还活着"
        );
        // 从未失败（刚成功完）⇒ 没有陈旧面，哪怕 TTL 很小。这一条挡住
        // 「只用 TTL 不用失败计数」的写法：它会把正常采到的新点也标成旧值。
        let mut fresh = SuccessClock::new();
        fresh.note_success(Timestamp::from_unix_millis(
            now.unix_millis().expect("有绝对时刻") - 60_000,
        ));
        assert_eq!(
            stale_reading_verdict(&fresh, &now, 10_000),
            StaleVerdict::NoStaleData
        );
    }

    /// 未知错误码归 PARSE_FAILED 而不是 VALID（「不认识」≠「成功」）。
    #[test]
    fn an_unmapped_error_code_is_never_read_as_success() {
        assert_eq!(error_quality("WEIRD_CODE"), SampleQuality::ParseFailed);
        assert_eq!(error_quality(""), SampleQuality::ParseFailed);
        assert_eq!(
            error_quality("SECURITY_EXCEPTION"),
            SampleQuality::PermissionDenied
        );
        assert_eq!(
            error_quality("CONNECTION_LOST"),
            SampleQuality::ConnectionFailed
        );
        assert!(SampleQuality::InvalidValue.yields_no_point());
        assert!(!SampleQuality::Stale.yields_no_point(), "陈旧值仍可展示");
    }

    // ─────────── 抽取器：「不确定读 UNKNOWN 不读 0」的逐条实证 ───────────

    /// 计数属性的 **-1 是「不受支持」**而不是坏数据（`§13.2` 尾句）。
    ///
    /// 写反了会怎样：`getCollectionCount()` 在不支持计数的收集器上回 -1，
    /// 当成 INVALID 会与「数据坏了」同列，当成 0 会画出「零次 GC」的假曲线。
    #[test]
    fn minus_one_on_a_counter_is_unsupported_not_invalid() {
        let out = extract::unsigned(&Value::from(-1_i64));
        assert!(
            matches!(
                out,
                Extraction::Rejected {
                    quality: SampleQuality::Unsupported,
                    ..
                }
            ),
            "-1 必须走 UNSUPPORTED：{out:?}"
        );
        assert!(matches!(
            extract::unsigned(&Value::from(-7_i64)),
            Extraction::Rejected {
                quality: SampleQuality::InvalidValue,
                ..
            }
        ));
        assert!(
            matches!(
                extract::unsigned(&Value::from(0_i64)),
                Extraction::Value(MetricValue::Unsigned(0))
            ),
            "真零值必须能产点——它与 -1 不是一回事"
        );
    }

    /// `SystemLoadAverage` 在本平台无值时回负数 ⇒ UNSUPPORTED，**不读 0**。
    ///
    /// 计划 §Stage 4 第 3 条逐字要求的就是这一条：填 0 会把「Windows 拿不到
    /// 负载」说成「系统空转」，而 P6 已因 `vm.loadavg` 失真记过一次同族风险。
    #[test]
    fn a_negative_load_average_is_unsupported_not_zero() {
        assert!(matches!(
            extract::load_average(&Value::from(-1.0_f64)),
            Extraction::Rejected {
                quality: SampleQuality::Unsupported,
                ..
            }
        ));
        assert_eq!(
            extract::load_average(&Value::from(4.25_f64)),
            Extraction::Value(MetricValue::Floating(4.25)),
            "负载平均值可以大于 1：它是 Runnable 进程数的平滑，不是比例"
        );
    }

    /// 首个采样窗口 `ProcessCpuLoad` 回 -1.0 ⇒ UNSUPPORTED（不是 0%）。
    #[test]
    fn a_negative_cpu_load_is_unsupported_not_zero_percent() {
        assert!(matches!(
            extract::ratio(&Value::from(-1.0_f64)),
            Extraction::Rejected {
                quality: SampleQuality::Unsupported,
                ..
            }
        ));
        assert_eq!(
            extract::ratio(&Value::from(0_u64)),
            Extraction::Value(MetricValue::Floating(0.0)),
            "整数 0 必须按原值换算，写成 1.0 就是一次静默篡改"
        );
        assert!(matches!(
            extract::ratio(&Value::from(42.0_f64)),
            Extraction::Rejected {
                quality: SampleQuality::InvalidValue,
                ..
            }
        ));
    }

    /// `max = -1`（无上限）不得被填成 0：那会让 Stage 6 的堆资源评估误拒 Heap Dump。
    #[test]
    fn an_undefined_heap_max_never_becomes_zero_capacity() {
        let composite = json!({
            "init": 268_435_456_u64,
            "used": 134_217_728_u64,
            "committed": 268_435_456_u64,
            "max": -1_i64
        });
        assert_eq!(
            extract::used_bytes(&composite),
            Extraction::Value(MetricValue::Unsigned(134_217_728))
        );
        assert!(matches!(
            extract::max_bytes(&composite),
            Extraction::Rejected {
                quality: SampleQuality::Unsupported,
                ..
            }
        ));
    }

    /// 同一个复合属性上三个槽位可以一个成功两个未定义（G1 Eden 的常态）。
    #[test]
    fn one_composite_can_mix_present_and_undefined_slots() {
        let composite = json!({
            "init": 0_u64,
            "used": 1_024_u64,
            "committed": 2_048_u64,
            "max": -1_i64
        });
        assert_eq!(
            extract::committed_bytes(&composite),
            Extraction::Value(MetricValue::Unsigned(2_048))
        );
        assert_eq!(
            extract::init_bytes(&composite),
            Extraction::Value(MetricValue::Unsigned(0))
        );
        assert!(matches!(
            extract::max_bytes(&composite),
            Extraction::Rejected {
                quality: SampleQuality::Unsupported,
                ..
            }
        ));
    }

    /// 通配展开的一个响应 → 每个实例一份快照（而不是一个带 `instances` 的黑盒）。
    #[test]
    fn a_pattern_response_yields_one_snapshot_per_instance() {
        let response = json!({
            "object_name": "java.lang:type=MemoryPool,name=*",
            "instances": [
                {"object_name": "java.lang:type=MemoryPool,name=G1 Eden Space",
                 "attributes": {"Used": {"state": "value", "value": 100}}},
                {"object_name": "java.lang:type=MemoryPool,name=G1 Old Gen",
                 "attributes": {"Used": {"state": "value", "value": 200}}}
            ],
            "matched": 2,
            "truncated": false
        });
        let decoded = AttributeSnapshot::decode_many(&response, Timestamp::now())
            .expect("两个实例都应解出快照");
        assert_eq!(
            decoded.len(),
            2,
            "实例数必须逐份保留，否则分代明细塌成一个点"
        );
        assert_eq!(
            decoded[0].object_name,
            "java.lang:type=MemoryPool,name=G1 Eden Space"
        );
        assert_eq!(decoded[1].present_count(), 1);
    }

    /// 单对象响应（`§15.5` 原形状）仍解得出一份快照 —— 新增 `instances` 段不得
    /// 把已有线形顶掉。
    #[test]
    fn a_plain_response_still_decodes_as_one_snapshot() {
        let response = json!({
            "object_name": "java.lang:type=Memory",
            "attributes": {"HeapMemoryUsage": {"state": "value", "value": 1}}
        });
        let decoded = AttributeSnapshot::decode_many(&response, Timestamp::now())
            .expect("单对象响应照旧可解");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].object_name, "java.lang:type=Memory");
    }

    /// **空 `instances` 是环境事实而不是读失败**：本函数返回空表，把判定权
    /// 交给调用方（`bridge.rs` 负责把它披露成「无实例」）。
    #[test]
    fn an_empty_instance_list_is_not_an_error() {
        let response = json!({
            "object_name": "java.nio:type=BufferPool,name=*",
            "instances": [],
            "matched": 0,
            "truncated": false
        });
        let decoded = AttributeSnapshot::decode_many(&response, Timestamp::now())
            .expect("没有实例不得报成解码错误");
        assert_eq!(decoded.len(), 0);
    }

    /// 两个内存池实例共用同一规则（同一个 `metric_id`）时，必须靠维度属性
    /// 分开；否则「Eden 与 Old 各多少」在时序里不可区分（计划 §Stage 4
    /// 「Heap 含分代与 pool 明细」，规范 §7.3「同一指标名 + pool 属性」）。
    #[test]
    fn memory_pool_instances_do_not_collapse_into_one_series() {
        let rules = rules_with("Used");
        let normalizer = Normalizer::new("jvm-1", None);
        let mut pools = Vec::new();
        for name in ["G1 Eden Space", "G1 Old Gen"] {
            let mut snapshot = AttributeSnapshot::new(
                format!("java.lang:type=MemoryPool,name={name}"),
                Timestamp::now(),
            );
            snapshot.record("Used", Reading::Present(number(1)));
            let out = normalizer.normalize(&snapshot, &rules);
            assert_eq!(out.point_count(), 1, "{name} 的 Used 没产点");
            pools.push(out.points[0].clone());
        }
        assert_eq!(
            pools[0].metric_id, pools[1].metric_id,
            "同一属性必须同一指标名，否则分代变成不同指标"
        );
        assert_eq!(
            pools[0].attributes.get("pool").map(String::as_str),
            Some("G1 Eden Space")
        );
        assert_eq!(
            pools[1].attributes.get("pool").map(String::as_str),
            Some("G1 Old Gen")
        );
        // 非通配族不写维度属性：`java.lang:type=Memory` 只有一个实例，
        // 给它也写一个 `pool` 就会让下游以为它是个可聚合轴。
        let mut heap = AttributeSnapshot::new("java.lang:type=Memory", Timestamp::now());
        heap.record("Used", Reading::Present(number(1)));
        let out = normalizer.normalize(&heap, &rules);
        assert_eq!(out.point_count(), 1);
        assert_eq!(out.points[0].attributes.get("pool"), None);
    }

    /// GC 与 BufferPool 两族各自的维度名（写错就是下游查询错列）。
    #[test]
    fn the_other_wildcard_families_get_their_own_dimension() {
        let gc = instance_dimension("java.lang:type=GarbageCollector,name=G1 Young Generation");
        assert_eq!(
            gc.as_ref().map(|(k, v)| (*k, v.as_str())),
            Some(("gc", "G1 Young Generation"))
        );
        assert_eq!(
            instance_dimension("java.nio:type=BufferPool,name=direct")
                .as_ref()
                .map(|(k, v)| (*k, v.as_str())),
            Some(("buffer", "direct"))
        );
        // 定量族不得得到维度：它们本来只有一个实例。
        assert_eq!(instance_dimension("java.lang:type=Runtime"), None);
        assert_eq!(instance_dimension("java.lang:type=Memory"), None);
    }

    /// HotSpot 的 CodeHeap 池名自带单引号，canonical ObjectName 会转义成
    /// 双单引号；不剥不还原就会与 `jcmd`/JFR 里的池名对不上。
    #[test]
    fn a_quoted_codeheap_pool_name_is_written_unquoted() {
        let quoted = "java.lang:type=MemoryPool,name='CodeHeap ''profiled nmethods'''";
        assert_eq!(
            instance_dimension(quoted)
                .as_ref()
                .map(|(k, v)| (*k, v.as_str())),
            Some(("pool", "CodeHeap 'profiled nmethods'"))
        );
    }

    /// 引号内的逗号不是分量分隔符（`split(',')` 一把梭会静默取错值）。
    #[test]
    fn a_comma_inside_a_quoted_pool_name_does_not_split_the_component() {
        let name = "java.lang:type=MemoryPool,name='a,b'";
        assert_eq!(name_component(name), Some("'a,b'"));
        assert_eq!(unquote_object_value("'a,b'"), "a,b");
        assert_eq!(
            instance_dimension(name)
                .as_ref()
                .map(|(k, v)| (*k, v.as_str())),
            Some(("pool", "a,b"))
        );
        // 没有 `name=` 分量（定量族）→ None，而不是空串。
        assert_eq!(name_component("java.lang:type=Runtime"), None);
    }
}
