//! 识别、校验与解析结果（JPA-07-004 §4.1 返回值、§18.3、§19.1）。

use jpa_kernel::{PartialResult, Timestamp, U64Range};
use serde::{Deserialize, Serialize};

use crate::descriptor::{DataFormat, FormatVersion, VersionSupport};
use crate::error::ParseIssue;

/// 识别依据（§6.1 六级优先级，越靠前越强）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DetectEvidence {
    /// 文件魔数（第 1 优先）
    Magic,
    /// 文件结构特征（第 2）
    Structure,
    /// 格式头字段（第 3）
    Header,
    /// 版本字段（第 4）
    VersionField,
    /// 内容特征（第 5）
    Content,
    /// 文件扩展名（第 6，**只能作辅助线索**）
    Extension,
}

impl DetectEvidence {
    /// 按 §6.1 识别优先级从先到后排列。
    pub const BY_PRIORITY: [DetectEvidence; 6] = [
        DetectEvidence::Magic,
        DetectEvidence::Structure,
        DetectEvidence::Header,
        DetectEvidence::VersionField,
        DetectEvidence::Content,
        DetectEvidence::Extension,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DetectEvidence::Magic => "MAGIC",
            DetectEvidence::Structure => "STRUCTURE",
            DetectEvidence::Header => "HEADER",
            DetectEvidence::VersionField => "VERSION_FIELD",
            DetectEvidence::Content => "CONTENT",
            DetectEvidence::Extension => "EXTENSION",
        }
    }

    /// 是否足以单独判定格式（扩展名与内容特征不足以，必须叠加其它证据）。
    pub const fn is_decisive(self) -> bool {
        matches!(
            self,
            DetectEvidence::Magic | DetectEvidence::Structure | DetectEvidence::Header
        )
    }
}

/// 格式识别结果（§4.1 `detect` 返回）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectionResult {
    /// 识别出的格式
    pub format: DataFormat,
    /// 判定依据
    pub evidence: DetectEvidence,
    /// 识别出的版本（未知为 `None`）
    #[serde(default)]
    pub version: Option<FormatVersion>,
    /// 版本档位（未知版本按 §6.2 记为实验性而不是「支持」）
    pub support: VersionSupport,
    /// 该结论带来的问题（如「扩展名与魔数不符」）
    #[serde(default)]
    pub issues: Vec<ParseIssue>,
    /// 文件自身声明的数据产生时刻（epoch 毫秒）。HPROF 取文件头时间戳
    /// （`JPA-07-004` §8 Header）；无可靠来源时为 `None`——**不得**用文件系统
    /// mtime 顶替，那是拷贝时刻不是采集时刻。
    #[serde(default)]
    pub source_timestamp_ms: Option<u64>,
}

impl DetectionResult {
    /// 是否应继续解析。
    pub fn should_parse(&self) -> bool {
        self.support.allows_parsing()
    }
}

/// 解析前校验结果（§4.1 `validate` 返回）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ValidationResult {
    /// 输入是否可用
    pub ok: bool,
    /// 输入体量（流式未知时 `None`）
    #[serde(default)]
    pub input_size: Option<u64>,
    /// 预估记录数（用于进度与资源预估）
    #[serde(default)]
    pub estimated_records: Option<u64>,
    /// 发现的问题
    #[serde(default)]
    pub issues: Vec<ParseIssue>,
}

/// 记录数四分（§18.3「必须报告成功/失败/跳过/未知记录数」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct OutcomeCounts {
    /// 成功产出记录数
    pub success: u64,
    /// 失败记录数
    pub failed: u64,
    /// 跳过记录数（不认识但可安全略过）
    pub skipped: u64,
    /// 未知记录数（§13.3 保留原文的那部分）
    pub unknown: u64,
}

impl OutcomeCounts {
    /// 总记录数。
    pub const fn total(&self) -> u64 {
        self.success + self.failed + self.skipped + self.unknown
    }

    /// 是否全部成功。
    pub const fn is_clean(&self) -> bool {
        self.failed == 0 && self.skipped == 0 && self.unknown == 0
    }
}

/// 解析元数据（JPA-07-004 §19.1 `ParseMetadata`，12 项逐字段实现）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParseMetadata {
    /// 本次解析标识
    pub parse_id: String,
    /// 数据源标识
    pub source_id: String,
    /// 解析器标识
    pub parser_id: String,
    /// 解析器版本
    pub parser_version: String,
    /// 格式
    pub format: DataFormat,
    /// 格式版本
    #[serde(default)]
    pub format_version: Option<String>,
    /// 开始时间（epoch 毫秒）
    pub started_at: i64,
    /// 结束时间（未完成时 `None`）
    #[serde(default)]
    pub completed_at: Option<i64>,
    /// 输入体量
    pub input_size: u64,
    /// 已处理字节（**不等于 input_size 即为截断或中断**）
    pub processed_bytes: u64,
    /// 记录总数
    pub records_total: u64,
    /// 成功记录数
    pub records_success: u64,
    /// 失败记录数
    pub records_failed: u64,
    /// 跳过记录数
    pub records_skipped: u64,
    /// 解析选项指纹（§19.3 可重复性）
    #[serde(default)]
    pub options_fingerprint: Option<String>,
    /// 输入文件哈希（§19.3 可重复性）
    #[serde(default)]
    pub input_sha256: Option<String>,
    /// 产出方式标签（`native-parser` / `external-tool`）
    #[serde(default)]
    pub producer_label: Option<String>,
}

impl ParseMetadata {
    /// 构造一份开始记录（结束时间与统计稍后回填）。
    pub fn started(
        parse_id: impl Into<String>,
        source_id: impl Into<String>,
        parser_id: impl Into<String>,
        parser_version: impl Into<String>,
        format: DataFormat,
        input_size: u64,
        at: Timestamp,
    ) -> Self {
        let millis = at.unix_millis().unwrap_or(0);
        Self {
            parse_id: parse_id.into(),
            source_id: source_id.into(),
            parser_id: parser_id.into(),
            parser_version: parser_version.into(),
            format,
            format_version: None,
            started_at: millis,
            completed_at: None,
            input_size,
            processed_bytes: 0,
            records_total: 0,
            records_success: 0,
            records_failed: 0,
            records_skipped: 0,
            options_fingerprint: None,
            input_sha256: None,
            producer_label: None,
        }
    }

    /// 收尾：填结束时间并把计数一次性对齐（避免半成品元数据）。
    pub fn finish(&mut self, at: Timestamp, counts: &OutcomeCounts, processed_bytes: u64) {
        self.completed_at = Some(at.unix_millis().unwrap_or(0));
        self.processed_bytes = processed_bytes;
        self.records_total = counts.total();
        self.records_success = counts.success;
        self.records_failed = counts.failed;
        self.records_skipped = counts.skipped;
    }

    /// 是否完整处理了输入。
    pub fn consumed_everything(&self) -> bool {
        self.input_size == 0 || self.processed_bytes >= self.input_size
    }

    /// 未完成的输入占比（0~100，用于 PARTIAL 说明）。
    pub fn unprocessed_percent(&self) -> u8 {
        if self.input_size == 0 {
            return 0;
        }
        let remaining = self.input_size.saturating_sub(self.processed_bytes);
        let percent = (remaining * 100) / self.input_size;
        u8::try_from(percent).unwrap_or(100)
    }
}

/// 解析结果报告（§4.1 `parse` 返回 + §18.3 六项必报）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParseReport {
    /// 四分计数
    pub counts: OutcomeCounts,
    /// 受影响的数据范围（§18.3 第 5 项）
    #[serde(default)]
    pub affected_range: Option<U64Range>,
    /// 结果可信度限制说明（§18.3 第 6 项）
    #[serde(default)]
    pub confidence_limit: Option<String>,
    /// 解析元数据
    pub metadata: ParseMetadata,
    /// 全部问题（含 INFO/WARNING）
    #[serde(default)]
    pub issues: Vec<ParseIssue>,
    /// 已写入 Sink 的批次数
    pub batches_written: u64,
    /// 识别到的格式版本档位
    pub support: VersionSupport,
}

impl ParseReport {
    /// 是否为部分成功（§5.1 的 PARTIAL 状态来源）。
    pub fn is_partial(&self) -> bool {
        !self.counts.is_clean()
            || !self.metadata.consumed_everything()
            || self.support == VersionSupport::Experimental
    }

    /// 映射到 kernel 的 [`PartialResult`]，使「解析降级」能沿调用链上传（不静默）。
    ///
    /// 失败单元必须非空：kernel 把「无失败单元」判为 EMPTY 而不是 PARTIAL，
    /// 所以上下文不完整时要自己补一个单元素描述哪个单元坏了。
    pub fn to_partial_result(&self) -> PartialResult {
        if self.counts.is_clean() && self.metadata.consumed_everything() {
            return PartialResult::complete();
        }
        let mut reasons: Vec<String> = self
            .issues
            .iter()
            .filter(|issue| issue.severity.is_blocking())
            .map(|issue| format!("{}: {}", issue.code, issue.message))
            .collect();
        if let Some(limit) = &self.confidence_limit {
            reasons.push(limit.clone());
        }
        let mut failed_units: Vec<String> = self
            .issues
            .iter()
            .filter(|issue| issue.severity.is_blocking())
            .map(|issue| issue.issue_id.clone())
            .collect();
        if !self.metadata.consumed_everything() {
            reasons.push(format!(
                "输入未处理完：{} 字节中已处理 {} 字节",
                self.metadata.input_size, self.metadata.processed_bytes
            ));
            failed_units.push(format!("parse:{}", self.metadata.parse_id));
        }
        if self.support == VersionSupport::Experimental {
            reasons.push("格式版本未在支持矩阵内，按实验性处理".to_string());
        }
        if self.counts.skipped > 0 || self.counts.unknown > 0 {
            reasons.push(format!(
                "跳过 {} 条、未知 {} 条",
                self.counts.skipped, self.counts.unknown
            ));
        }
        PartialResult::partial(failed_units, self.affected_range, reasons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::ResultCompliance;

    fn meta() -> ParseMetadata {
        ParseMetadata::started(
            "parse-1",
            "src-1",
            "gclog",
            "0.1.0",
            DataFormat::GcLog,
            1000,
            Timestamp::from_unix_millis(1_700_000_000_000),
        )
    }

    #[test]
    fn evidence_priority_orders_magic_first_and_extension_last() {
        assert_eq!(DetectEvidence::BY_PRIORITY.len(), 6);
        assert_eq!(DetectEvidence::BY_PRIORITY[0], DetectEvidence::Magic);
        assert_eq!(DetectEvidence::BY_PRIORITY[5], DetectEvidence::Extension);
        assert!(DetectEvidence::Magic < DetectEvidence::Extension);
        assert!(
            !DetectEvidence::Extension.is_decisive(),
            "§6.1：扩展名不得单独判定"
        );
        assert!(!DetectEvidence::Content.is_decisive());
        assert!(DetectEvidence::Magic.is_decisive());
    }

    #[test]
    fn finish_aligns_counts_and_marks_consumption() {
        let mut metadata = meta();
        assert!(!metadata.consumed_everything(), "刚开始时已处理 0 字节");
        assert_eq!(metadata.unprocessed_percent(), 100);
        metadata.finish(
            Timestamp::from_unix_millis(1_700_000_000_500),
            &OutcomeCounts {
                success: 10,
                skipped: 2,
                ..Default::default()
            },
            1000,
        );
        assert_eq!(metadata.records_total, 12);
        assert_eq!(metadata.records_skipped, 2);
        assert!(metadata.consumed_everything());
        assert!(metadata.completed_at.is_some());
    }

    #[test]
    fn partial_report_carries_reasons_into_kernel_result() {
        let metadata = meta();
        let report = ParseReport {
            counts: OutcomeCounts {
                success: 3,
                failed: 1,
                skipped: 0,
                unknown: 0,
            },
            affected_range: U64Range::new(900, 1000).ok(),
            confidence_limit: Some("尾部一轮 GC 只有开始没有结束".to_string()),
            metadata,
            issues: vec![ParseIssue::error("FILE_TRUNCATED", "尾部截断")],
            batches_written: 1,
            support: VersionSupport::Full,
        };
        assert!(report.is_partial());
        let partial = report.to_partial_result();
        assert!(partial.failed_count() >= 1);
        assert!(partial
            .reasons
            .iter()
            .any(|reason| reason.contains("尾部截断") || reason.contains("只有开始")));
    }

    #[test]
    fn clean_report_is_not_partial() {
        let mut metadata = meta();
        metadata.finish(
            Timestamp::from_unix_millis(1_700_000_000_500),
            &OutcomeCounts {
                success: 5,
                ..Default::default()
            },
            1000,
        );
        let report = ParseReport {
            counts: OutcomeCounts {
                success: 5,
                ..Default::default()
            },
            affected_range: None,
            confidence_limit: None,
            metadata,
            issues: Vec::new(),
            batches_written: 1,
            support: VersionSupport::Full,
        };
        assert!(!report.is_partial());
        assert_eq!(
            report.to_partial_result().completeness,
            ResultCompliance::Complete
        );
    }
}
