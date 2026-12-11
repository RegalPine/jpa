//! 来源溯源（JPA-02-010 §6、JPA-09-004 §9.5「原始来源可追溯」）。
//!
//! [`Provenance`] 回答三个问题：数据从哪类来源来、落到哪个可复核的位置、
//! 由谁在何时采集。POC-06 的验收要求「file + byte range / event index」可回指，
//! 因此 [`DataLocation`] 必须能表达字节区间与记录序号。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::paging::U64Range;
use crate::source::SourceMetadata;
use crate::timestamp::Timestamp;

/// 定位方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LocationKind {
    /// 整个文件
    File,
    /// 文件内字节区间
    ByteRange,
    /// 记录/事件序号（例如 JFR chunk 内第 n 个事件）
    RecordIndex,
    /// 流式位置（偏移未知但序号已知）
    StreamPosition,
    /// 远端端点（JMX/HTTP）
    RemoteEndpoint,
    /// 合成数据，无真实来源
    Synthetic,
    /// 无法定位
    Unknown,
}

impl LocationKind {
    /// 该定位方式是否可复核（能被人重新打开并核对）。
    pub const fn is_reproducible(self) -> bool {
        matches!(
            self,
            LocationKind::File
                | LocationKind::ByteRange
                | LocationKind::RecordIndex
                | LocationKind::StreamPosition
        )
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            LocationKind::File => "FILE",
            LocationKind::ByteRange => "BYTE_RANGE",
            LocationKind::RecordIndex => "RECORD_INDEX",
            LocationKind::StreamPosition => "STREAM_POSITION",
            LocationKind::RemoteEndpoint => "REMOTE_ENDPOINT",
            LocationKind::Synthetic => "SYNTHETIC",
            LocationKind::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for LocationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 数据在原始载体中的位置。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DataLocation {
    /// 定位方式
    pub kind: LocationKind,
    /// 路径或 URI。不得写入包含凭据的 URL（JPA-02-002 §21.2）
    pub uri: String,
    /// 字节区间（`kind = BYTE_RANGE` 时给出）
    #[serde(default)]
    pub byte_range: Option<U64Range>,
    /// 记录序号（`kind = RECORD_INDEX` 时给出）
    #[serde(default)]
    pub record_index: Option<u64>,
}

impl DataLocation {
    /// 整个文件。
    pub fn file(uri: impl Into<String>) -> Self {
        Self {
            kind: LocationKind::File,
            uri: uri.into(),
            byte_range: None,
            record_index: None,
        }
    }

    /// 文件内字节区间，用于回指原始记录。
    pub fn byte_range(uri: impl Into<String>, range: U64Range) -> Self {
        Self {
            kind: LocationKind::ByteRange,
            uri: uri.into(),
            byte_range: Some(range),
            record_index: None,
        }
    }

    /// 文件内第 n 条记录。
    pub fn record_index(uri: impl Into<String>, index: u64) -> Self {
        Self {
            kind: LocationKind::RecordIndex,
            uri: uri.into(),
            byte_range: None,
            record_index: Some(index),
        }
    }

    /// 远端端点。
    pub fn remote(uri: impl Into<String>) -> Self {
        Self {
            kind: LocationKind::RemoteEndpoint,
            uri: uri.into(),
            byte_range: None,
            record_index: None,
        }
    }

    /// 合成数据标注，`label` 说明生成方式。
    pub fn synthetic(label: impl Into<String>) -> Self {
        Self {
            kind: LocationKind::Synthetic,
            uri: label.into(),
            byte_range: None,
            record_index: None,
        }
    }

    /// 是否可复核（能重新定位到原始载体）。
    pub fn is_reproducible(&self) -> bool {
        !self.uri.is_empty() && self.kind.is_reproducible()
    }
}

impl fmt::Display for DataLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.byte_range, self.record_index) {
            (Some(range), _) => write!(f, "{}#{}", self.uri, range),
            (None, Some(index)) => write!(f, "{}#{}", self.uri, index),
            (None, None) => write!(f, "{}", self.uri),
        }
    }
}

/// 溯源产生方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProvenanceOrigin {
    /// 直接从目标采集
    Captured,
    /// 由其他事实推导
    Derived,
    /// 由关联算法建立
    Correlated,
    /// 估算得到
    Estimated,
    /// 用户显式提供
    UserProvided,
    /// 合成数据
    Synthetic,
    /// 来源不明
    Unknown,
}

impl ProvenanceOrigin {
    /// 全部取值。
    pub const ALL: [ProvenanceOrigin; 7] = [
        ProvenanceOrigin::Captured,
        ProvenanceOrigin::Derived,
        ProvenanceOrigin::Correlated,
        ProvenanceOrigin::Estimated,
        ProvenanceOrigin::UserProvided,
        ProvenanceOrigin::Synthetic,
        ProvenanceOrigin::Unknown,
    ];

    /// 是否为「未经推导的原始事实」。
    pub const fn is_raw(self) -> bool {
        matches!(self, ProvenanceOrigin::Captured)
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ProvenanceOrigin::Captured => "CAPTURED",
            ProvenanceOrigin::Derived => "DERIVED",
            ProvenanceOrigin::Correlated => "CORRELATED",
            ProvenanceOrigin::Estimated => "ESTIMATED",
            ProvenanceOrigin::UserProvided => "USER_PROVIDED",
            ProvenanceOrigin::Synthetic => "SYNTHETIC",
            ProvenanceOrigin::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for ProvenanceOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 一条数据的完整溯源记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// 产生方式
    pub origin: ProvenanceOrigin,
    /// 来源元信息（含五类版本）
    #[serde(default)]
    pub source: Option<SourceMetadata>,
    /// 原始位置
    #[serde(default)]
    pub location: Option<DataLocation>,
    /// 采集时间（与事件时间分离，JPA-02-011 §5.4）。
    /// 使用 `Box` 断开 `Timestamp ↔ Provenance` 的相互包含，避免无限尺寸递归。
    #[serde(default)]
    pub collected_at: Option<Box<Timestamp>>,
    /// 补充说明；不得包含完整命令行或环境变量
    #[serde(default)]
    pub note: Option<String>,
}

impl Provenance {
    /// 由采集器直接产生。
    pub fn captured(source: SourceMetadata, location: DataLocation) -> Self {
        Self {
            origin: ProvenanceOrigin::Captured,
            source: Some(source),
            location: Some(location),
            collected_at: Some(Box::new(Timestamp::now())),
            note: None,
        }
    }

    /// 由既有事实推导，必须写明推导依据。
    pub fn derived(basis: impl Into<String>) -> Self {
        Self {
            origin: ProvenanceOrigin::Derived,
            source: None,
            location: None,
            collected_at: None,
            note: Some(basis.into()),
        }
    }

    /// 由关联算法建立。
    pub fn correlated(method: impl Into<String>) -> Self {
        Self {
            origin: ProvenanceOrigin::Correlated,
            source: None,
            location: None,
            collected_at: None,
            note: Some(method.into()),
        }
    }

    /// 合成数据，用于演示与模型可行性验证，不作为验收证据。
    pub fn synthetic(reason: impl Into<String>) -> Self {
        Self {
            origin: ProvenanceOrigin::Synthetic,
            source: None,
            location: Some(DataLocation::synthetic("synthetic")),
            collected_at: None,
            note: Some(reason.into()),
        }
    }

    /// 用户显式提供。
    pub fn user_provided(note: impl Into<String>) -> Self {
        Self {
            origin: ProvenanceOrigin::UserProvided,
            source: None,
            location: None,
            collected_at: None,
            note: Some(note.into()),
        }
    }

    /// 来源不明：显式建模，禁止用空值伪装。
    pub fn unknown() -> Self {
        Self {
            origin: ProvenanceOrigin::Unknown,
            source: None,
            location: None,
            collected_at: None,
            note: None,
        }
    }

    /// 是否可回指原始载体（POC-06 §9.5 断言之一）。
    pub fn is_traceable(&self) -> bool {
        self.location
            .as_ref()
            .is_some_and(DataLocation::is_reproducible)
    }

    /// 是否记录了版本信息，用于 `doctor` 的数据可复现性检查。
    pub fn has_versions(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(SourceMetadata::has_all_version_slots)
    }

    /// 附带来源元信息。
    pub fn with_source(mut self, source: SourceMetadata) -> Self {
        self.source = Some(source);
        self
    }

    /// 附带位置信息。
    pub fn with_location(mut self, location: DataLocation) -> Self {
        self.location = Some(location);
        self
    }

    /// 附带采集时间。
    pub fn with_collected_at(mut self, at: Timestamp) -> Self {
        self.collected_at = Some(Box::new(at));
        self
    }

    /// 附带说明。
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

impl Default for Provenance {
    fn default() -> Self {
        Self::unknown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::SourceKind;

    fn fixture() -> SourceMetadata {
        SourceMetadata::new(SourceKind::Jfr, "recording.jfr").with_parser_version("0.2.0")
    }

    #[test]
    fn byte_range_location_is_reproducible_and_displayable() {
        let range = U64Range::new(4096, 5120).unwrap();
        let loc = DataLocation::byte_range("golden/recording.jfr", range);
        assert!(loc.is_reproducible());
        assert_eq!(loc.to_string(), "golden/recording.jfr#4096..=5120");
        assert_eq!(loc.byte_range, Some(range));
        assert_eq!(loc.kind, LocationKind::ByteRange);
    }

    #[test]
    fn synthetic_and_remote_are_not_reproducible() {
        assert!(!DataLocation::synthetic("gen").is_reproducible());
        assert!(!DataLocation::remote("service:jmx:rmi://x").is_reproducible());
        assert!(
            !DataLocation::file("").is_reproducible(),
            "空 URI 不算可回指"
        );
        assert!(DataLocation::file("gc.log").is_reproducible());
        assert!(DataLocation::record_index("gc.log", 42).is_reproducible());
    }

    #[test]
    fn captured_provenance_carries_versions_and_time() {
        let p = Provenance::captured(
            fixture(),
            DataLocation::byte_range("recording.jfr", U64Range::new(0, 99).unwrap()),
        );
        assert_eq!(p.origin, ProvenanceOrigin::Captured);
        assert!(p.origin.is_raw());
        assert!(p.is_traceable());
        assert!(p.has_versions());
        assert!(p.collected_at.is_some());
    }

    #[test]
    fn derived_provenance_needs_no_location_but_keeps_note() {
        let p = Provenance::derived("由 GC 日志区间长度推导");
        assert!(!p.is_traceable(), "推导结果不得声称可回指原始载体");
        assert_eq!(p.origin, ProvenanceOrigin::Derived);
        assert!(p.note.as_deref().unwrap().contains("GC"));
        assert!(Provenance::correlated("time-window±5ms").note.is_some());
        assert_eq!(Provenance::unknown(), Provenance::default());
        assert!(!Provenance::unknown().has_versions());
    }

    #[test]
    fn origin_labels_are_unique_and_raw_is_only_captured() {
        assert_eq!(ProvenanceOrigin::ALL.len(), 7);
        let mut labels: Vec<&str> = ProvenanceOrigin::ALL.iter().map(|o| o.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 7, "标签必须唯一");
        assert!(ProvenanceOrigin::Derived.label() == "DERIVED");
        assert!(!ProvenanceOrigin::Estimated.is_raw());
        assert!(!ProvenanceOrigin::Correlated.is_raw());
    }

    #[test]
    fn serde_roundtrip_keeps_optional_slots() {
        let p = Provenance::captured(fixture(), DataLocation::record_index("recording.jfr", 7))
            .with_note("fixture");
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"origin\":\"CAPTURED\""), "{json}");
        assert!(json.contains("\"kind\":\"RECORD_INDEX\""), "{json}");
        let back: Provenance = serde_json::from_str(&json).unwrap();
        assert_eq!(back, p);
        let minimal: Provenance = serde_json::from_str(r#"{"origin":"UNKNOWN"}"#).unwrap();
        assert_eq!(minimal, Provenance::unknown());
    }
}
