//! 解析器统一接口（JPA-07-004 §4.1）。
//!
//! 四个方法的签名逐字对齐规范：`detect` / `validate` 收随机访问读取器，
//! `parse` 收 [`ParserInput`] + [`ParseOptions`] + `&mut dyn `[`ParseSink`]。
//!
//! §4.1 末句「实际实现允许针对流式、索引式和随机访问式格式采用不同的内部接口，
//! 但对外应保持统一的任务管理和结果语义」——因此内部怎么切块随格式决定，
//! 但**返回值必须是 [`ParseReport`] 且降级必须体现在报告里**，不允许用
//! `Ok` 掩盖部分失败。

use crate::descriptor::{DataFormat, ParserDescriptor};
use crate::error::ParseIssue;
use crate::error::ParserResult;
use crate::input::{ParserInput, ReadSeek};
use crate::options::ParseOptions;
use crate::result::{DetectionResult, ParseReport, ValidationResult};
use crate::sink::ParseSink;

/// 数据格式解析器（JPA-07-004 §4.1 `Parser`）。
pub trait Parser: Send + Sync {
    /// 解析器元数据（能力声明必须属实，§4.3）。
    fn descriptor(&self) -> ParserDescriptor;

    /// 判断输入是否属于本格式（§6.1 六级识别）。
    fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult>;

    /// 解析前验证（§7：体量、结构完整性、资源预估）。
    fn validate(
        &self,
        input: &mut dyn ReadSeek,
        options: &ParseOptions,
    ) -> ParserResult<ValidationResult>;

    /// 正式解析：产出经 Sink 交付，摘要在返回值里（§13.1）。
    fn parse(
        &self,
        input: ParserInput,
        options: ParseOptions,
        sink: &mut dyn ParseSink,
    ) -> ParserResult<ParseReport>;

    /// 便捷方法：格式标识（注册表分派常用）。
    fn format(&self) -> DataFormat {
        self.descriptor().format
    }

    /// 便捷方法：解析器标识。
    fn id(&self) -> String {
        self.descriptor().id
    }
}

/// 「尽力把问题交给 Sink 留存」的适配。
///
/// 单独抽出来是因为 §15.2 要求问题**留存**，而 Sink 拒绝问题时（如已关闭）
/// 不该让整次解析失败——那会把已经写好的数据一起废掉；正确做法是报告里
/// 仍然带上这条 issue 并标注未留存。
pub trait IssueRelay {
    /// 尽力写入问题，返回是否成功。失败方必须把 issue 保留在报告里。
    fn relay_issue(&mut self, issue: ParseIssue) -> bool;
}

impl<S: ParseSink> IssueRelay for S {
    fn relay_issue(&mut self, issue: ParseIssue) -> bool {
        self.write_issue(issue).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{FormatVersion, ParserCapabilities, VersionSupport};
    use crate::error::ParserError;
    use crate::input::read_head;
    use crate::result::{DetectEvidence, OutcomeCounts, ParseMetadata};
    use crate::sink::{MemorySink, ParsedBatch};
    use jpa_kernel::Timestamp;

    /// 最小可用解析器：验证接口对 object-safe 且降级能被报告表达。
    struct StubParser;

    impl Parser for StubParser {
        fn descriptor(&self) -> ParserDescriptor {
            ParserDescriptor::new("stub", "Stub", "0.1.0", DataFormat::External)
                .with_version(FormatVersion::numeric(1, 0), VersionSupport::Full, "实测过")
                .with_capabilities(ParserCapabilities {
                    streaming: true,
                    partial_result: true,
                    ..ParserCapabilities::NONE
                })
        }

        fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
            let head = read_head(input, 4)?;
            if head.starts_with(b"STUB") {
                Ok(DetectionResult {
                    format: DataFormat::External,
                    evidence: DetectEvidence::Magic,
                    version: Some(FormatVersion::numeric(1, 0)),
                    support: VersionSupport::Full,
                    issues: Vec::new(),
                    source_timestamp_ms: None,
                })
            } else {
                Err(ParserError::InvalidFormat("不是 STUB 输入".to_string()))
            }
        }

        fn validate(
            &self,
            input: &mut dyn ReadSeek,
            _options: &ParseOptions,
        ) -> ParserResult<ValidationResult> {
            let head = read_head(input, 4)?;
            Ok(ValidationResult {
                ok: head.starts_with(b"STUB"),
                input_size: None,
                estimated_records: Some(0),
                issues: Vec::new(),
            })
        }

        fn parse(
            &self,
            input: ParserInput,
            options: ParseOptions,
            sink: &mut dyn ParseSink,
        ) -> ParserResult<ParseReport> {
            let size = input.size_hint().unwrap_or(0);
            let at = Timestamp::now();
            let mut metadata = ParseMetadata::started(
                "parse-stub",
                "src-stub",
                "stub",
                "0.1.0",
                DataFormat::External,
                size,
                at.clone(),
            );
            let counts = OutcomeCounts::default();
            metadata.finish(at.clone(), &counts, size);
            // 空批次会被 MemorySink 拒绝：stub 不造记录，因此不写批，只写元数据
            sink.write_metadata(metadata.clone())?;
            sink.finish()?;
            debug_assert!(options.batch_size > 0);
            Ok(ParseReport {
                counts,
                affected_range: None,
                confidence_limit: None,
                metadata,
                issues: Vec::new(),
                batches_written: 0,
                support: VersionSupport::Full,
            })
        }
    }

    #[test]
    fn trait_object_is_usable_and_defaults_read_the_descriptor() {
        let parser: Box<dyn Parser> = Box::new(StubParser);
        assert_eq!(parser.format(), DataFormat::External);
        assert_eq!(parser.id(), "stub");
        // §4.3 能力不得虚报：stub 只声明自己做得到的两件事
        assert_eq!(
            parser.descriptor().capabilities.declared(),
            vec!["STREAMING", "PARTIAL_RESULT"]
        );
    }

    #[test]
    fn detect_reads_only_the_head_and_rejects_other_magic() {
        let parser = StubParser;
        let mut memory = std::io::Cursor::new(b"STUB-payload".to_vec());
        let detection = parser.detect(&mut memory).unwrap();
        assert_eq!(detection.format, DataFormat::External);
        assert_eq!(detection.evidence, DetectEvidence::Magic);
        assert!(detection.should_parse());
        let mut wrong = std::io::Cursor::new(b"FLR\x00other".to_vec());
        assert!(matches!(
            parser.detect(&mut wrong),
            Err(ParserError::InvalidFormat(_))
        ));
    }

    #[test]
    fn parse_through_trait_object_delivers_metadata() {
        let parser: Box<dyn Parser> = Box::new(StubParser);
        let mut sink = MemorySink::new();
        let report = parser
            .parse(
                ParserInput::memory("STUB"),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap();
        assert!(sink.finished());
        assert_eq!(sink.metadata().len(), 1);
        assert_eq!(report.metadata.input_size, 4);
        assert_eq!(report.batches_written, 0);
        // 零记录但完整处理输入 → 报告不是 PARTIAL，但结果确实是 EMPTY，
        // 二者的区别由 to_partial_result 之外留给上层判定，这里只锁住不误报降级
        assert!(!report.is_partial());
    }

    #[test]
    fn validate_reports_not_ok_for_foreign_input() {
        let parser = StubParser;
        let mut wrong = std::io::Cursor::new(b"FLR\x00".to_vec());
        let result = parser
            .validate(&mut wrong, &ParseOptions::default())
            .unwrap();
        assert!(!result.ok, "结构不符必须报不可用，不能留给 parse 再崩");
    }

    #[test]
    fn issue_relay_reports_failure_after_close() {
        let mut sink = MemorySink::new();
        assert!(sink.relay_issue(ParseIssue::warning("UNKNOWN_SEMANTIC_FIELD", "x")));
        sink.finish().unwrap();
        assert!(
            !sink.relay_issue(ParseIssue::warning("UNKNOWN_SEMANTIC_FIELD", "y")),
            "关闭后的写入必须被拒并让调用方知道"
        );
        assert_eq!(sink.issues().len(), 1);
    }

    #[test]
    fn empty_batch_never_reaches_a_sink() {
        let mut sink = MemorySink::new();
        let report = ParsedBatch::new(0, Timestamp::now());
        assert!(report.is_empty());
        assert!(sink.write_batch(report).is_err());
    }
}
