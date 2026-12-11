//! 数据来源描述（JPA-09-003 §8.4 五类版本、JPA-02-002 §5 数据源）。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::datasize::DataSize;
use crate::id::DataSourceId;
use crate::quality::QualityState;
use crate::version::{VersionComponent, VersionInfo};

/// 来源类别。与 JPA-09-003 §4.4 的解析器矩阵一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceKind {
    /// JFR 二进制事件流
    Jfr,
    /// GC 日志
    GcLog,
    /// 线程转储（jstack / thread dump）
    ThreadDump,
    /// HPROF 堆转储
    HeapDump,
    /// JMX MBean 采样
    Jmx,
    /// Attach / Dynamic MBean 探测
    Attach,
    /// OpenTelemetry Trace（OTLP）
    OtlpTrace,
    /// 操作系统进程观测（ps / procfs）
    ProcessStat,
    /// 平台采样器（perf / async-profiler）
    PerfSample,
    /// 报告或导出产物（JSON/CSV）
    Report,
    /// 测试或演示用的合成数据
    Synthetic,
    /// 未能识别的来源
    Unknown,
}

impl SourceKind {
    /// 全部类别。
    pub const ALL: [SourceKind; 12] = [
        SourceKind::Jfr,
        SourceKind::GcLog,
        SourceKind::ThreadDump,
        SourceKind::HeapDump,
        SourceKind::Jmx,
        SourceKind::Attach,
        SourceKind::OtlpTrace,
        SourceKind::ProcessStat,
        SourceKind::PerfSample,
        SourceKind::Report,
        SourceKind::Synthetic,
        SourceKind::Unknown,
    ];

    /// 稳定标签，用于 JSON 字段与 CLI 过滤。
    pub const fn label(self) -> &'static str {
        match self {
            SourceKind::Jfr => "JFR",
            SourceKind::GcLog => "GC_LOG",
            SourceKind::ThreadDump => "THREAD_DUMP",
            SourceKind::HeapDump => "HEAP_DUMP",
            SourceKind::Jmx => "JMX",
            SourceKind::Attach => "ATTACH",
            SourceKind::OtlpTrace => "OTLP_TRACE",
            SourceKind::ProcessStat => "PROCESS_STAT",
            SourceKind::PerfSample => "PERF_SAMPLE",
            SourceKind::Report => "REPORT",
            SourceKind::Synthetic => "SYNTHETIC",
            SourceKind::Unknown => "UNKNOWN",
        }
    }

    /// 是否为离线文件类来源（可重复解析，无需目标进程存活）。
    pub const fn is_offline_file(self) -> bool {
        matches!(
            self,
            SourceKind::Jfr
                | SourceKind::GcLog
                | SourceKind::ThreadDump
                | SourceKind::HeapDump
                | SourceKind::Report
                | SourceKind::OtlpTrace
        )
    }

    /// 是否为在线来源（依赖运行中的 JVM 实例）。
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            SourceKind::Jmx | SourceKind::Attach | SourceKind::ProcessStat | SourceKind::PerfSample
        )
    }

    /// 解析标签。
    pub fn parse(input: &str) -> Option<SourceKind> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.label().eq_ignore_ascii_case(input.trim()))
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 数据来源元信息，携带 JPA-09-003 §8.4 要求的五类版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMetadata {
    /// 数据源标识
    pub id: DataSourceId,
    /// 来源类别
    pub kind: SourceKind,
    /// 人类可读名称（文件名、JVM 主类等），不得包含完整命令行（JPA-02-002 §21.2）
    pub display_name: String,
    /// Schema 版本
    #[serde(default)]
    pub schema_version: Option<VersionInfo>,
    /// 产出方版本
    #[serde(default)]
    pub producer_version: Option<VersionInfo>,
    /// 解析器版本
    #[serde(default)]
    pub parser_version: Option<VersionInfo>,
    /// 数据集版本
    #[serde(default)]
    pub dataset_version: Option<VersionInfo>,
    /// 引擎版本
    #[serde(default)]
    pub engine_version: Option<VersionInfo>,
    /// 采集质量状态
    pub quality: QualityState,
    /// 来源体量（已知时）
    #[serde(default)]
    pub size: Option<DataSize>,
}

impl SourceMetadata {
    /// 以最小信息构造，五类版本显式标记为「未采集」。
    pub fn new(kind: SourceKind, display_name: impl Into<String>) -> Self {
        Self {
            id: DataSourceId::new(),
            kind,
            display_name: display_name.into(),
            schema_version: Some(VersionInfo::unknown(VersionComponent::Schema)),
            producer_version: Some(VersionInfo::unknown(VersionComponent::Producer)),
            parser_version: Some(VersionInfo::unknown(VersionComponent::Parser)),
            dataset_version: Some(VersionInfo::unknown(VersionComponent::Dataset)),
            engine_version: Some(VersionInfo::unknown(VersionComponent::Engine)),
            quality: QualityState::Unknown,
            size: None,
        }
    }

    /// 使用既有标识构造，用于 fixture 与回归测试的可重复性。
    pub fn with_id(mut self, id: DataSourceId) -> Self {
        self.id = id;
        self
    }

    /// 设置 Schema 版本。
    pub fn with_schema_version(mut self, raw: impl Into<String>) -> Self {
        self.schema_version = Some(VersionInfo::new(VersionComponent::Schema, raw));
        self
    }

    /// 设置产出方版本。
    pub fn with_producer_version(mut self, raw: impl Into<String>) -> Self {
        self.producer_version = Some(VersionInfo::new(VersionComponent::Producer, raw));
        self
    }

    /// 设置解析器版本。
    pub fn with_parser_version(mut self, raw: impl Into<String>) -> Self {
        self.parser_version = Some(VersionInfo::new(VersionComponent::Parser, raw));
        self
    }

    /// 设置数据集版本。
    pub fn with_dataset_version(mut self, raw: impl Into<String>) -> Self {
        self.dataset_version = Some(VersionInfo::new(VersionComponent::Dataset, raw));
        self
    }

    /// 设置引擎版本。
    pub fn with_engine_version(mut self, raw: impl Into<String>) -> Self {
        self.engine_version = Some(VersionInfo::new(VersionComponent::Engine, raw));
        self
    }

    /// 设置质量状态。
    pub fn with_quality(mut self, quality: QualityState) -> Self {
        self.quality = quality;
        self
    }

    /// 设置来源体量。
    pub fn with_size(mut self, size: DataSize) -> Self {
        self.size = Some(size);
        self
    }

    /// 五类版本是否都已赋值（不论是否为 UNKNOWN），用于验收「版本可追溯」。
    pub fn has_all_version_slots(&self) -> bool {
        self.schema_version.is_some()
            && self.producer_version.is_some()
            && self.parser_version.is_some()
            && self.dataset_version.is_some()
            && self.engine_version.is_some()
    }

    /// 已解析出主版本号的槽位数量，用于 `doctor` 报告版本采集完整度。
    pub fn resolved_version_count(&self) -> usize {
        [
            &self.schema_version,
            &self.producer_version,
            &self.parser_version,
            &self.dataset_version,
            &self.engine_version,
        ]
        .into_iter()
        .flatten()
        .filter(|v| v.is_parsed())
        .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_distinct_and_classified() {
        assert_eq!(SourceKind::ALL.len(), 12);
        for k in SourceKind::ALL {
            assert!(!(k.is_offline_file() && k.is_live()), "{k} 分类互斥");
            assert_eq!(SourceKind::parse(k.label()), Some(k));
        }
        assert!(SourceKind::Jfr.is_offline_file());
        assert!(SourceKind::Jmx.is_live());
        assert!(
            !SourceKind::Synthetic.is_offline_file(),
            "合成数据不得伪装成离线文件来源"
        );
        assert_eq!(SourceKind::parse("jfr"), Some(SourceKind::Jfr));
        assert_eq!(SourceKind::parse("heapdump"), None);
    }

    #[test]
    fn new_marks_all_five_versions_as_uncollected() {
        let md = SourceMetadata::new(SourceKind::Jfr, "recording.jfr");
        assert!(md.has_all_version_slots());
        assert_eq!(md.resolved_version_count(), 0, "未采集时不得虚报版本");
        assert_eq!(md.quality, QualityState::Unknown);
        assert!(md.id.is_v7());
    }

    #[test]
    fn builder_records_versions_and_size() {
        let md = SourceMetadata::new(SourceKind::GcLog, "gc.log")
            .with_schema_version("1.0")
            .with_producer_version("17.0.10+7")
            .with_parser_version("0.2.0")
            .with_dataset_version("snapshot-01")
            .with_engine_version("0.2.0")
            .with_quality(QualityState::Observed)
            .with_size(DataSize::from_kib(12).unwrap());
        assert_eq!(
            md.resolved_version_count(),
            4,
            "snapshot-01 非数值版本不计入"
        );
        assert_eq!(md.schema_version.as_ref().unwrap().major(), Some(1));
        assert_eq!(md.size.unwrap().as_bytes(), 12 * 1024);
        assert!(md.quality.supports_conclusion());
    }

    #[test]
    fn serde_roundtrip_keeps_version_labels() {
        let md = SourceMetadata::new(SourceKind::ThreadDump, "threads.txt")
            .with_parser_version("0.2.0")
            .with_quality(QualityState::Inferred);
        let json = serde_json::to_string(&md).unwrap();
        assert!(json.contains("\"kind\":\"THREAD_DUMP\""), "{json}");
        assert!(json.contains("\"component\":\"PARSER\""), "{json}");
        assert!(json.contains("\"quality\":\"INFERRED\""), "{json}");
        let back: SourceMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(back, md);
    }
}
