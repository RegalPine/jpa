//! 解析器描述符与格式版本（JPA-07-004 §4.2/§4.3/§6.2/§6.3）。

use serde::{Deserialize, Serialize};

/// 数据格式（JPA-07-004 §3.1 的九类解析器）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DataFormat {
    /// JFR 二进制事件流
    Jfr,
    /// HPROF 堆转储
    Hprof,
    /// GC 日志（统一日志与传统格式）
    GcLog,
    /// Thread Dump
    ThreadDump,
    /// CPU Profile（async-profiler / perf）
    CpuProfile,
    /// OpenTelemetry / OTLP
    Otlp,
    /// JMX 快照导出
    JmxSnapshot,
    /// 运行时探针事件
    RuntimeProbe,
    /// 外部工具产出的其它格式
    External,
}

impl DataFormat {
    /// 全部格式（§3.1 共 9 行）。
    pub const ALL: [DataFormat; 9] = [
        DataFormat::Jfr,
        DataFormat::Hprof,
        DataFormat::GcLog,
        DataFormat::ThreadDump,
        DataFormat::CpuProfile,
        DataFormat::Otlp,
        DataFormat::JmxSnapshot,
        DataFormat::RuntimeProbe,
        DataFormat::External,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DataFormat::Jfr => "JFR",
            DataFormat::Hprof => "HPROF",
            DataFormat::GcLog => "GC_LOG",
            DataFormat::ThreadDump => "THREAD_DUMP",
            DataFormat::CpuProfile => "CPU_PROFILE",
            DataFormat::Otlp => "OTLP",
            DataFormat::JmxSnapshot => "JMX_SNAPSHOT",
            DataFormat::RuntimeProbe => "RUNTIME_PROBE",
            DataFormat::External => "EXTERNAL",
        }
    }

    /// 常见扩展名，**只作辅助线索**（§6.1 第 6 条明确不得作为唯一识别依据）。
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            DataFormat::Jfr => &["jfr"],
            DataFormat::Hprof => &["hprof"],
            DataFormat::GcLog => &["log", "gc"],
            DataFormat::ThreadDump => &["txt", "tdump"],
            DataFormat::CpuProfile => &["collapsed", "stack", "html"],
            DataFormat::Otlp => &["json", "pb"],
            DataFormat::JmxSnapshot => &["json"],
            DataFormat::RuntimeProbe => &["ndjson"],
            DataFormat::External => &[],
        }
    }

    /// 解析标签。
    pub fn parse(input: &str) -> Option<DataFormat> {
        Self::ALL
            .iter()
            .copied()
            .find(|kind| kind.label().eq_ignore_ascii_case(input.trim()))
    }
}

/// 版本支持档位（§6.2 要求的四类声明）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VersionSupport {
    /// 完全支持：按规范实装并有测试
    Full,
    /// 兼容支持：未逐字段验证，但结构已知兼容
    Compatible,
    /// 实验性支持：可能出错，结果必须标注风险
    Experimental,
    /// 不支持：必须拒绝解析
    Unsupported,
}

impl VersionSupport {
    /// 全部档位。
    pub const ALL: [VersionSupport; 4] = [
        VersionSupport::Full,
        VersionSupport::Compatible,
        VersionSupport::Experimental,
        VersionSupport::Unsupported,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            VersionSupport::Full => "FULL",
            VersionSupport::Compatible => "COMPATIBLE",
            VersionSupport::Experimental => "EXPERIMENTAL",
            VersionSupport::Unsupported => "UNSUPPORTED",
        }
    }

    /// 是否允许继续解析（§6.2：结构不兼容时必须拒绝）。
    pub const fn allows_parsing(self) -> bool {
        !matches!(self, VersionSupport::Unsupported)
    }
}

/// 格式版本（§4.2 `FormatVersion`）。
///
/// `raw` 保留来源原文（如 `2.1`、`JDK 8 unified-logging 前缀格式`），
/// `major/minor` 只在可数值化时给出——未知结构不许伪造。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FormatVersion {
    /// 主版本（无数值主版本时为 `None`）
    #[serde(default)]
    pub major: Option<u32>,
    /// 次版本
    #[serde(default)]
    pub minor: Option<u32>,
    /// 原文标识
    pub raw: String,
}

impl FormatVersion {
    /// 由主辅版本号构造（`raw` 自动填为 `major.minor`）。
    pub fn numeric(major: u32, minor: u32) -> Self {
        Self {
            major: Some(major),
            minor: Some(minor),
            raw: format!("{major}.{minor}"),
        }
    }

    /// 附原文标识。
    pub fn with_raw(mut self, raw: impl Into<String>) -> Self {
        self.raw = raw.into();
        self
    }

    /// 仅原文（无法数值化时使用）。
    pub fn opaque(raw: impl Into<String>) -> Self {
        Self {
            major: None,
            minor: None,
            raw: raw.into(),
        }
    }
}

/// 一条版本声明（§6.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportedVersion {
    /// 版本
    pub version: FormatVersion,
    /// 档位
    pub support: VersionSupport,
    /// 判定依据（必须写清是「实测过」还是「按结构推断」）
    pub basis: String,
}

/// 输入类型（§4.2 `input_types`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InputType {
    /// 文件路径
    File,
    /// 流式读取
    Stream,
    /// 内存中的完整字节
    Memory,
}

/// 能力声明（JPA-07-004 §4.3，7 项）。
///
/// 「能力声明必须基于真实实现，不允许为了统一接口而虚报能力」——因此这里
/// 不提供 `default()` 全真的构造，只提供 [`ParserCapabilities::none`]，
/// 每个解析器逐项显式打开自己真正做到的那几项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParserCapabilities {
    /// 可流式解析（不把整个输入读进内存）
    pub streaming: bool,
    /// 可增量解析（多次调用只处理新增部分）
    pub incremental: bool,
    /// 可随机访问（按偏移跳读）
    pub random_access: bool,
    /// 可并行解析（分片可并发）
    pub parallel: bool,
    /// 可断点恢复（§5.3 九项前置齐备）
    pub resumable: bool,
    /// 可产出部分结果（§18.3）
    pub partial_result: bool,
    /// 需要先建索引
    pub requires_index: bool,
}

impl ParserCapabilities {
    /// 全部为假——新解析器从此出发逐项点亮。
    pub const NONE: Self = Self {
        streaming: false,
        incremental: false,
        random_access: false,
        parallel: false,
        resumable: false,
        partial_result: false,
        requires_index: false,
    };

    /// 同上，方法形式便于链式书写。
    pub const fn none() -> Self {
        Self::NONE
    }

    /// 已声明能力的标签列表（诊断输出用，避免「以为支持」）。
    pub fn declared(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.streaming {
            out.push("STREAMING");
        }
        if self.incremental {
            out.push("INCREMENTAL");
        }
        if self.random_access {
            out.push("RANDOM_ACCESS");
        }
        if self.parallel {
            out.push("PARALLEL");
        }
        if self.resumable {
            out.push("RESUMABLE");
        }
        if self.partial_result {
            out.push("PARTIAL_RESULT");
        }
        if self.requires_index {
            out.push("REQUIRES_INDEX");
        }
        out
    }
}

/// 解析器元数据（JPA-07-004 §4.2 `ParserDescriptor`，8 项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParserDescriptor {
    /// 解析器唯一标识（入库字段，参与来源引用）
    pub id: String,
    /// 展示名
    pub name: String,
    /// 解析器自身版本（§19.3 可重复性要素）
    pub version: String,
    /// 目标格式
    pub format: DataFormat,
    /// 版本支持矩阵
    pub supported_versions: Vec<SupportedVersion>,
    /// 支持的输入类型
    pub input_types: Vec<InputType>,
    /// 能力声明
    pub capabilities: ParserCapabilities,
}

impl ParserDescriptor {
    /// 构造描述符。
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        version: impl Into<String>,
        format: DataFormat,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            version: version.into(),
            format,
            supported_versions: Vec::new(),
            input_types: vec![InputType::File, InputType::Stream, InputType::Memory],
            capabilities: ParserCapabilities::NONE,
        }
    }

    /// 追加一条版本声明。
    pub fn with_version(
        mut self,
        version: FormatVersion,
        support: VersionSupport,
        basis: impl Into<String>,
    ) -> Self {
        self.supported_versions.push(SupportedVersion {
            version,
            support,
            basis: basis.into(),
        });
        self
    }

    /// 设置能力声明。
    pub fn with_capabilities(mut self, capabilities: ParserCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// 查某版本的档位；未登记的版本按 §6.2 视为**实验性**（结构兼容可尝试，
    /// 但必须标风险），而不是默默当成完全支持或一律拒绝。
    pub fn support_of(&self, version: &FormatVersion) -> VersionSupport {
        if let Some(found) = self
            .supported_versions
            .iter()
            .find(|entry| entry.version == *version)
        {
            return found.support;
        }
        // 数值主版本命中时按主版本判定（次版本新增一般是兼容的）
        if let Some(major) = version.major {
            if let Some(found) = self
                .supported_versions
                .iter()
                .find(|entry| entry.version.major == Some(major))
            {
                return match found.support {
                    VersionSupport::Full => VersionSupport::Experimental,
                    other => other,
                };
            }
        }
        VersionSupport::Experimental
    }

    /// 某档位下的全部版本声明。
    pub fn versions_at(&self, support: VersionSupport) -> Vec<&FormatVersion> {
        self.supported_versions
            .iter()
            .filter(|entry| entry.support == support)
            .map(|entry| &entry.version)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_has_nine_entries_matching_the_classifier_table() {
        assert_eq!(DataFormat::ALL.len(), 9, "§3.1 表格共九类解析器");
        for format in DataFormat::ALL {
            assert_eq!(DataFormat::parse(format.label()), Some(format));
        }
    }

    #[test]
    fn capabilities_start_empty_and_are_labelled() {
        let none = ParserCapabilities::none();
        assert!(
            none.declared().is_empty(),
            "虚报能力从默认值开始，故默认全假"
        );
        let caps = ParserCapabilities {
            streaming: true,
            partial_result: true,
            ..ParserCapabilities::NONE
        };
        assert_eq!(caps.declared(), vec!["STREAMING", "PARTIAL_RESULT"]);
    }

    #[test]
    fn unregistered_version_is_experimental_not_supported() {
        let descriptor = ParserDescriptor::new("gclog", "GC Log", "0.1.0", DataFormat::GcLog)
            .with_version(
                FormatVersion::numeric(1, 0),
                VersionSupport::Full,
                "GD-002 实测",
            );
        assert_eq!(
            descriptor.support_of(&FormatVersion::numeric(1, 0)),
            VersionSupport::Full
        );
        assert_eq!(
            descriptor.support_of(&FormatVersion::numeric(1, 3)),
            VersionSupport::Experimental,
            "同主版本未登记的次版本必须降为实验性"
        );
        assert_eq!(
            descriptor.support_of(&FormatVersion::numeric(9, 0)),
            VersionSupport::Experimental,
            "未知主版本不得静默当作支持"
        );
        assert_eq!(
            descriptor.support_of(&FormatVersion::opaque("legacy-jdk8")),
            VersionSupport::Experimental
        );
    }

    #[test]
    fn unsupported_version_blocks_parsing() {
        assert!(!VersionSupport::Unsupported.allows_parsing());
        assert!(VersionSupport::Experimental.allows_parsing());
        assert_eq!(VersionSupport::ALL.len(), 4);
    }
}
