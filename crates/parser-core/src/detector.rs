//! 格式识别编排（JPA-07-004 §6.1，对应 §20.1 的 `parser-registry/src/detector.rs`）。
//!
//! §6.1 给了六级优先级并留下一句硬约束：**文件扩展名只能作为辅助线索，
//! 不能作为唯一识别依据**。本模块的职责就是把多个解析器各自的一票
//! （[`DetectionResult`]）编排成一个**可审计的结论**，而不是「谁先返回就用谁」。
//!
//! 三条纪律：
//! 1. 同级证据多命中 → 报 [`Detection::Ambiguous`]，**不得静默取第一个**——
//!    取第一个等于用随机顺序决定数据格式；
//! 2. 只有 `Content` / `Extension` 级证据 → [`Detection::Inconclusive`]，
//!    即便候选只有一个也不判定；
//! 3. 落选的候选必须留在结论里（`also_matched`），否则「为什么判成 JFR」无法复核。

use crate::descriptor::{DataFormat, FormatVersion, VersionSupport};
use crate::error::{ParseIssue, ParserError, ParserResult};
use crate::input::ReadSeek;
use crate::result::{DetectEvidence, DetectionResult};
use crate::traits::Parser;

/// 识别层专用问题码。
///
/// §15.3 的十四项标题是「**常见**问题」，且 `ParseIssue.code` 在 §15.2 里就是
/// `String`——因此识别阶段的结论性问题在这里补，不挤占 [`issue_codes::ALL`]
/// 那十四项与规范逐字对应的基数。
pub mod detect_issue {
    /// 多个解析器以同级证据命中
    pub const AMBIGUOUS_FORMAT: &str = "AMBIGUOUS_FORMAT";
    /// 扩展名与实际内容不符
    pub const EXTENSION_MISMATCH: &str = "EXTENSION_MISMATCH";
    /// 没有任何解析器命中
    pub const NO_PARSER: &str = "NO_PARSER";
    /// 仅有辅助线索（内容特征/扩展名），不足以判定
    pub const ONLY_SECONDARY_EVIDENCE: &str = "ONLY_SECONDARY_EVIDENCE";
    /// 判定所依据的解析器在识别过程中出错（该票被丢弃）
    pub const DETECTION_FAILED: &str = "DETECTION_FAILED";

    /// 本模块补充的问题码。
    pub const ALL: [&str; 5] = [
        AMBIGUOUS_FORMAT,
        EXTENSION_MISMATCH,
        ONLY_SECONDARY_EVIDENCE,
        DETECTION_FAILED,
        NO_PARSER,
    ];
}

/// 单个解析器投出的一票。
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// 投出该票的解析器标识
    pub parser_id: String,
    /// 声称的格式
    pub format: DataFormat,
    /// 判定依据（决定排序）
    pub evidence: DetectEvidence,
    /// 识别出的版本
    pub version: Option<FormatVersion>,
    /// 版本档位
    pub support: VersionSupport,
    /// 该解析器自己报告的问题
    pub issues: Vec<ParseIssue>,
    /// 文件自身声明的数据产生时刻（epoch 毫秒）；透传自 [`DetectionResult`]。
    pub source_timestamp_ms: Option<u64>,
}

impl Candidate {
    /// 证据强度名次：0 最强（魔数），5 最弱（扩展名）。
    pub fn rank(&self) -> usize {
        DetectEvidence::BY_PRIORITY
            .iter()
            .position(|level| *level == self.evidence)
            .unwrap_or(usize::MAX)
    }

    /// 证据能否单独判定格式（扩展名与内容特征不能）。
    pub const fn decisive(&self) -> bool {
        self.evidence.is_decisive()
    }

    /// 该候选能否直接进入解析（§6.2：不支持版本不得解析）。
    pub const fn should_parse(&self) -> bool {
        self.support.allows_parsing()
    }

    /// 结论摘要（日志与报告用，不含原文）。
    pub fn summary(&self) -> String {
        format!(
            "{}→{}({})",
            self.parser_id,
            self.format.label(),
            self.evidence.label()
        )
    }
}

/// 识别结论。
#[derive(Debug, Clone, PartialEq)]
pub enum Detection {
    /// 已判定：存在决定性证据，且最高等级只由一种格式命中
    Decided {
        /// 选中的候选
        chosen: Candidate,
        /// 同批命中的落选候选（留档以便复核判定理由）
        also_matched: Vec<Candidate>,
    },
    /// 多命中：最高等级证据被两种以上格式占有
    Ambiguous {
        /// 并列候选
        candidates: Vec<Candidate>,
    },
    /// 证据不足：只有内容特征/扩展名
    Inconclusive {
        /// 辅助线索候选
        candidates: Vec<Candidate>,
        /// 未判定的原因
        reason: String,
    },
    /// 无任何命中
    Unrecognized {
        /// 识别过程中被丢弃的失败票
        failures: Vec<ParseIssue>,
    },
}

impl Detection {
    /// 是否已判定。
    pub const fn is_decided(&self) -> bool {
        matches!(self, Detection::Decided { .. })
    }

    /// 已判定时返回选中的候选。
    pub fn chosen(&self) -> Option<&Candidate> {
        match self {
            Detection::Decided { chosen, .. } => Some(chosen),
            _ => None,
        }
    }

    /// 判定出的格式（未判定为 `None`）。
    pub fn format(&self) -> Option<DataFormat> {
        self.chosen().map(|candidate| candidate.format)
    }

    /// 命中候选（选中优先，含落选）。
    ///
    /// 刻意不提供「只返回落选项」的访问器：调用方真正需要的是「本次识别
    /// 一共考虑过哪些票」，按索引去区分选中与落选容易出错。
    pub fn matched(&self) -> Vec<&Candidate> {
        match self {
            Detection::Decided {
                chosen,
                also_matched,
            } => {
                let mut out = vec![chosen];
                out.extend(also_matched.iter());
                out
            }
            Detection::Ambiguous { candidates } | Detection::Inconclusive { candidates, .. } => {
                candidates.iter().collect()
            }
            Detection::Unrecognized { .. } => Vec::new(),
        }
    }

    /// 结论置信度标签（进报告，便于「识别可信度」被下游看到而不是被吞掉）。
    pub const fn confidence(&self) -> &'static str {
        match self {
            Detection::Decided { chosen, .. } => match chosen.evidence {
                DetectEvidence::Magic => "HIGH",
                DetectEvidence::Structure | DetectEvidence::Header => "MEDIUM",
                // 理论上不会走到：非决定性证据不会判定
                _ => "LOW",
            },
            Detection::Ambiguous { .. } => "AMBIGUOUS",
            Detection::Inconclusive { .. } => "LOW",
            Detection::Unrecognized { .. } => "NONE",
        }
    }

    /// 结论层面的问题（歧义/仅辅助线索都要留痕）。
    pub fn issues(&self) -> Vec<ParseIssue> {
        let mut out = Vec::new();
        match self {
            Detection::Decided { also_matched, .. } => {
                for candidate in also_matched {
                    out.push(ParseIssue::warning(
                        detect_issue::AMBIGUOUS_FORMAT,
                        format!("同时命中但证据等级较低，未采纳：{}", candidate.summary()),
                    ));
                }
            }
            Detection::Ambiguous { candidates } => out.push(ParseIssue::error(
                detect_issue::AMBIGUOUS_FORMAT,
                format!(
                    "同级证据被多个格式命中（{}），必须由调用方显式指定格式",
                    candidates
                        .iter()
                        .map(Candidate::summary)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
            Detection::Inconclusive { reason, .. } => {
                out.push(ParseIssue::error(
                    detect_issue::ONLY_SECONDARY_EVIDENCE,
                    reason.clone(),
                ));
            }
            Detection::Unrecognized { failures } => {
                out.push(ParseIssue::error(
                    detect_issue::NO_PARSER,
                    "没有解析器能以决定性证据识别该输入",
                ));
                out.extend(failures.iter().cloned());
            }
        }
        out
    }

    /// 取判定结果；未判定则报错（§6.1 末句的强制执行点）。
    pub fn require_decided(self) -> ParserResult<Candidate> {
        match self {
            Detection::Decided { chosen, .. } if chosen.should_parse() => Ok(chosen),
            Detection::Decided { chosen, .. } => Err(ParserError::UnsupportedVersion(format!(
                "识别为 {}（{}），但版本档位 {} 不允许解析",
                chosen.format.label(),
                chosen.parser_id,
                chosen.support.label()
            ))),
            Detection::Ambiguous { candidates } => Err(ParserError::InvalidFormat(format!(
                "格式歧义：{}；请显式指定解析器",
                candidates
                    .iter()
                    .map(Candidate::summary)
                    .collect::<Vec<_>>()
                    .join(" | ")
            ))),
            Detection::Inconclusive { reason, .. } => Err(ParserError::InvalidFormat(reason)),
            Detection::Unrecognized { failures } => Err(ParserError::InvalidFormat(format!(
                "无法识别数据格式（丢弃失败票 {} 张）",
                failures.len()
            ))),
        }
    }
}

/// 六级识别编排器（§6.1）。
#[derive(Debug, Clone, Copy, Default)]
pub struct FormatDetector;

impl FormatDetector {
    /// 新建。
    pub const fn new() -> Self {
        Self
    }

    /// 对已就绪的读取器逐票收集（每票之前回到文件头，避免上一个解析器把流读走）。
    pub fn collect(
        &self,
        parsers: &[std::sync::Arc<dyn Parser>],
        input: &mut dyn ReadSeek,
    ) -> (Vec<Candidate>, Vec<ParseIssue>) {
        let mut candidates = Vec::new();
        let mut failures = Vec::new();
        for parser in parsers {
            if input.seek(std::io::SeekFrom::Start(0)).is_err() {
                // 无法复位：后续票全部作废，明确报错而不是拿错位的数据继续判
                failures.push(ParseIssue::error(
                    detect_issue::DETECTION_FAILED,
                    format!("输入不可复位，跳过 {}", parser.id()),
                ));
                continue;
            }
            match parser.detect(input) {
                Ok(detection) => candidates.push(Candidate::from_detection(parser.id(), detection)),
                // 「不是我的格式」是正常回答，丢弃即可
                Err(ParserError::InvalidFormat(_)) => {}
                // IO/取消是全局故障，记为失败票并让调用方看见
                Err(error) => failures.push(ParseIssue::error(
                    detect_issue::DETECTION_FAILED,
                    format!("{} 识别失败：{error}", parser.id()),
                )),
            }
        }
        (candidates, failures)
    }

    /// 把候选集合按 §6.1 优先级归约为结论。
    pub fn conclude(&self, mut candidates: Vec<Candidate>, failures: Vec<ParseIssue>) -> Detection {
        // 证据等级升序（越小越强），同级按解析器 ID 排序，保证结论与注册顺序无关
        candidates.sort_by(|left, right| {
            left.rank()
                .cmp(&right.rank())
                .then_with(|| left.parser_id.cmp(&right.parser_id))
        });

        if candidates.is_empty() {
            return Detection::Unrecognized { failures };
        }

        let best_rank = candidates[0].rank();
        if !candidates[0].decisive() {
            return Detection::Inconclusive {
                reason: format!(
                    "仅有辅助线索（{}），按 §6.1 不得单独判定格式",
                    candidates[0].evidence.label()
                ),
                candidates,
            };
        }

        // 同一最强证据等级上出现了多种格式 → 歧义
        let tied: Vec<Candidate> = candidates
            .iter()
            .filter(|candidate| candidate.rank() == best_rank)
            .cloned()
            .collect();
        let mut formats: Vec<DataFormat> = tied.iter().map(|candidate| candidate.format).collect();
        formats.sort_by_key(|format| format.label());
        formats.dedup_by_key(|format| format.label());
        if formats.len() > 1 {
            return Detection::Ambiguous { candidates: tied };
        }

        let chosen = tied
            .into_iter()
            .next()
            .expect("tied 非空：best_rank 来自 candidates[0]");
        let also_matched = candidates
            .into_iter()
            .filter(|candidate| candidate.parser_id != chosen.parser_id)
            .collect();
        Detection::Decided {
            chosen,
            also_matched,
        }
    }

    /// 收集 + 归约（不带扩展名线索的纯内容识别）。
    pub fn detect(
        &self,
        parsers: &[std::sync::Arc<dyn Parser>],
        input: &mut dyn ReadSeek,
    ) -> Detection {
        let (candidates, failures) = self.collect(parsers, input);
        self.conclude(candidates, failures)
    }

    /// 追加扩展名这一票（第 6 级，**只能作为辅助线索**）。
    ///
    /// 刻意只在内容识别**没拿到决定性证据**时才补充扩展名候选：否则会出现
    /// 「魔数已判定 JFR，扩展名 .log 又投一票 GC_LOG」的假歧义。
    pub fn with_extension_hint(
        &self,
        detection: Detection,
        by_extension: Vec<(String, DataFormat)>,
    ) -> Detection {
        match detection {
            Detection::Unrecognized { failures: _ } if !by_extension.is_empty() => {
                let candidates = by_extension
                    .into_iter()
                    .map(|(parser_id, format)| Candidate {
                        parser_id,
                        format,
                        evidence: DetectEvidence::Extension,
                        version: None,
                        support: VersionSupport::Experimental,
                        issues: Vec::new(),
                        // 扩展名线索不带内容读取，无采集时刻可言
                        source_timestamp_ms: None,
                    })
                    .collect();
                Detection::Inconclusive {
                    reason: "只有文件扩展名可用，按 §6.1 只能作为辅助线索".to_string(),
                    candidates,
                }
            }
            Detection::Inconclusive {
                mut candidates,
                reason,
            } => {
                for (parser_id, format) in by_extension {
                    if candidates.iter().any(|held| held.parser_id == parser_id) {
                        continue;
                    }
                    candidates.push(Candidate {
                        parser_id,
                        format,
                        evidence: DetectEvidence::Extension,
                        version: None,
                        support: VersionSupport::Experimental,
                        issues: vec![ParseIssue::warning(
                            detect_issue::EXTENSION_MISMATCH,
                            "该候选仅由扩展名得出，内容未确认".to_string(),
                        )],
                        source_timestamp_ms: None,
                    });
                }
                Detection::Inconclusive { candidates, reason }
            }
            other => other,
        }
    }
}

impl Candidate {
    /// 由解析器的 [`DetectionResult`] 构造候选。
    pub fn from_detection(parser_id: String, detection: DetectionResult) -> Self {
        let DetectionResult {
            format,
            evidence,
            version,
            support,
            issues,
            source_timestamp_ms,
        } = detection;
        Self {
            parser_id,
            format,
            evidence,
            version,
            support,
            issues,
            source_timestamp_ms,
        }
    }
}

/// 按扩展名匹配解析器（第 6 级线索）。
pub fn extension_matches(
    path: &std::path::Path,
    parsers: &[std::sync::Arc<dyn Parser>],
) -> Vec<(String, DataFormat)> {
    let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
        return Vec::new();
    };
    parsers
        .iter()
        .filter(|parser| {
            let format = parser.format();
            !format.extensions().is_empty() && format.extensions().contains(&ext)
        })
        .map(|parser| (parser.id(), parser.format()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{FormatVersion, ParserCapabilities, ParserDescriptor};
    use crate::error::issue_codes;
    use crate::input::read_head;
    use crate::options::ParseOptions;
    use crate::result::{OutcomeCounts, ParseMetadata, ParseReport, ValidationResult};
    use crate::sink::ParseSink;
    use jpa_kernel::Timestamp;
    use std::sync::Arc;

    /// 按魔数前缀识别的最小桩：前缀 → 格式 → 证据等级。
    struct Stub {
        id: &'static str,
        magic: &'static [u8],
        format: DataFormat,
        evidence: DetectEvidence,
    }

    impl Parser for Stub {
        fn descriptor(&self) -> ParserDescriptor {
            ParserDescriptor::new(self.id, self.id, "0.1.0", self.format)
                .with_capabilities(ParserCapabilities::NONE)
        }

        fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
            let head = read_head(input, self.magic.len().max(1))?;
            if head.starts_with(self.magic) {
                Ok(DetectionResult {
                    format: self.format,
                    evidence: self.evidence,
                    version: Some(FormatVersion::numeric(1, 0)),
                    support: VersionSupport::Full,
                    issues: Vec::new(),
                    source_timestamp_ms: None,
                })
            } else {
                Err(ParserError::InvalidFormat(format!("{} 不匹配", self.id)))
            }
        }

        fn validate(
            &self,
            _input: &mut dyn ReadSeek,
            _options: &ParseOptions,
        ) -> ParserResult<ValidationResult> {
            Ok(ValidationResult::default())
        }

        fn parse(
            &self,
            _input: crate::input::ParserInput,
            _options: ParseOptions,
            sink: &mut dyn ParseSink,
        ) -> ParserResult<ParseReport> {
            let at = Timestamp::now();
            let counts = OutcomeCounts::default();
            let mut metadata =
                ParseMetadata::started("p-1", "s-1", self.id, "0.1.0", self.format, 0, at.clone());
            metadata.finish(at, &counts, 0);
            sink.write_metadata(metadata.clone())?;
            sink.finish()?;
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

    fn stub(
        id: &'static str,
        magic: &'static [u8],
        format: DataFormat,
        evidence: DetectEvidence,
    ) -> Arc<dyn Parser> {
        Arc::new(Stub {
            id,
            magic,
            format,
            evidence,
        })
    }

    fn detector_with(parsers: Vec<Arc<dyn Parser>>) -> Vec<Arc<dyn Parser>> {
        // 注册顺序刻意打乱：结论不得依赖它
        let mut list = parsers;
        list.reverse();
        list
    }

    #[test]
    fn magic_wins_over_structure_regardless_of_registration_order() {
        let parsers = detector_with(vec![
            stub(
                "by-structure",
                b"HEAD",
                DataFormat::GcLog,
                DetectEvidence::Structure,
            ),
            stub("by-magic", b"HEAD", DataFormat::Jfr, DetectEvidence::Magic),
        ]);
        let mut input = std::io::Cursor::new(b"HEAD-rest".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        let chosen = detection.chosen().expect("应当判定");
        assert_eq!(chosen.format, DataFormat::Jfr, "§6.1 第 1 优先是魔数");
        assert_eq!(chosen.evidence, DetectEvidence::Magic);
        assert_eq!(chosen.parser_id, "by-magic");
        assert_eq!(detection.confidence(), "HIGH");
        // 落选的一票必须留档，否则「为什么判成 JFR」无法复核
        assert_eq!(detection.matched().len(), 2);
    }

    #[test]
    fn extension_alone_never_decides() {
        let parsers = vec![stub(
            "ext-only",
            b"ZZZ",
            DataFormat::ThreadDump,
            DetectEvidence::Extension,
        )];
        let mut input = std::io::Cursor::new(b"ZZZ-body".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        assert!(
            !detection.is_decided(),
            "扩展名/内容特征不足以判定，哪怕只有一个候选"
        );
        assert!(matches!(detection, Detection::Inconclusive { .. }));
        assert!(
            detection.require_decided().is_err(),
            "§6.1 末句必须被强制执行"
        );
    }

    #[test]
    fn content_evidence_alone_is_inconclusive() {
        let parsers = vec![stub(
            "by-content",
            b"AB",
            DataFormat::GcLog,
            DetectEvidence::Content,
        )];
        let mut input = std::io::Cursor::new(b"AB".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        assert!(matches!(detection, Detection::Inconclusive { .. }));
        assert_eq!(detection.confidence(), "LOW");
        assert!(detection
            .issues()
            .iter()
            .any(|issue| issue.code == detect_issue::ONLY_SECONDARY_EVIDENCE));
    }

    #[test]
    fn same_rank_different_format_reports_ambiguity_not_first_wins() {
        let parsers = vec![
            stub("a", b"SAME", DataFormat::Jfr, DetectEvidence::Magic),
            stub("b", b"SAME", DataFormat::Hprof, DetectEvidence::Magic),
        ];
        let mut input = std::io::Cursor::new(b"SAME".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        match &detection {
            Detection::Ambiguous { candidates } => {
                assert_eq!(candidates.len(), 2);
                assert_eq!(detection.confidence(), "AMBIGUOUS");
                assert!(detection.clone().require_decided().is_err());
                assert!(detection
                    .issues()
                    .iter()
                    .any(|issue| issue.code == detect_issue::AMBIGUOUS_FORMAT));
            }
            other => panic!("同级多命中必须报歧义：{other:?}"),
        }
    }

    #[test]
    fn same_rank_same_format_is_not_ambiguous() {
        let parsers = vec![
            stub("a", b"SAME", DataFormat::Jfr, DetectEvidence::Magic),
            stub("b", b"SAME", DataFormat::Jfr, DetectEvidence::Magic),
        ];
        let mut input = std::io::Cursor::new(b"SAME".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        assert!(
            detection.is_decided(),
            "同一格式的两个解析器命中只是备选，不是歧义"
        );
        assert_eq!(detection.format(), Some(DataFormat::Jfr));
    }

    #[test]
    fn no_candidate_is_unrecognized_and_failures_survive() {
        let parsers = vec![stub("a", b"MAGIC", DataFormat::Jfr, DetectEvidence::Magic)];
        let mut input = std::io::Cursor::new(b"nothing".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        assert!(matches!(detection, Detection::Unrecognized { .. }));
        assert_eq!(detection.confidence(), "NONE");
        assert!(detection
            .issues()
            .iter()
            .any(|issue| issue.code == detect_issue::NO_PARSER));
    }

    #[test]
    fn extension_hint_only_fills_in_when_content_says_nothing() {
        let detector = FormatDetector::new();
        let hint = vec![("gc-log".to_string(), DataFormat::GcLog)];
        // 内容已判定 → 扩展名不得制造假歧义
        let decided = Detection::Decided {
            chosen: Candidate {
                parser_id: "jfr".to_string(),
                format: DataFormat::Jfr,
                evidence: DetectEvidence::Magic,
                version: None,
                support: VersionSupport::Full,
                issues: Vec::new(),
                source_timestamp_ms: None,
            },
            also_matched: Vec::new(),
        };
        assert!(matches!(
            detector.with_extension_hint(decided, hint.clone()),
            Detection::Decided { .. }
        ));
        // 无命中 → 退化为「只有辅助线索」，仍不判定
        let nothing = Detection::Unrecognized {
            failures: Vec::new(),
        };
        let hinted = detector.with_extension_hint(nothing, hint);
        match &hinted {
            Detection::Inconclusive { candidates, .. } => {
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].evidence, DetectEvidence::Extension);
            }
            other => panic!("扩展名线索应让结论变成证据不足：{other:?}"),
        }
        assert!(hinted.require_decided().is_err());
    }

    #[test]
    fn rank_follows_the_six_level_spec_order() {
        let expected = [
            DetectEvidence::Magic,
            DetectEvidence::Structure,
            DetectEvidence::Header,
            DetectEvidence::VersionField,
            DetectEvidence::Content,
            DetectEvidence::Extension,
        ];
        assert_eq!(DetectEvidence::BY_PRIORITY, expected);
        for (index, evidence) in expected.into_iter().enumerate() {
            let candidate = Candidate {
                parser_id: "x".to_string(),
                format: DataFormat::External,
                evidence,
                version: None,
                support: VersionSupport::Full,
                issues: Vec::new(),
                source_timestamp_ms: None,
            };
            assert_eq!(candidate.rank(), index, "{} 名次不符", evidence.label());
            assert_eq!(candidate.decisive(), evidence.is_decisive());
        }
    }

    #[test]
    fn io_failure_becomes_a_visible_failed_vote() {
        struct Broken;
        impl Parser for Broken {
            fn descriptor(&self) -> ParserDescriptor {
                ParserDescriptor::new("broken", "broken", "0.1.0", DataFormat::External)
            }
            fn detect(&self, _input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
                Err(ParserError::Io(std::io::Error::other("读不动")))
            }
            fn validate(
                &self,
                _input: &mut dyn ReadSeek,
                _options: &ParseOptions,
            ) -> ParserResult<ValidationResult> {
                Ok(ValidationResult::default())
            }
            fn parse(
                &self,
                _input: crate::input::ParserInput,
                _options: ParseOptions,
                _sink: &mut dyn ParseSink,
            ) -> ParserResult<ParseReport> {
                Err(ParserError::Cancelled)
            }
        }
        let parsers = vec![Arc::new(Broken) as Arc<dyn Parser>];
        let mut input = std::io::Cursor::new(b"whatever".to_vec());
        let detection = FormatDetector::new().detect(&parsers, &mut input);
        match detection {
            Detection::Unrecognized { failures } => {
                assert_eq!(failures.len(), 1, "IO 故障不得被当成「不是我的格式」吞掉");
                assert_eq!(failures[0].code, detect_issue::DETECTION_FAILED);
            }
            other => panic!("应当仍报未识别但保留失败票：{other:?}"),
        }
    }

    #[test]
    fn issue_codes_are_upper_snake_and_disjoint_from_the_spec_fourteen() {
        for code in detect_issue::ALL {
            assert_eq!(code.to_uppercase(), code);
            assert!(
                !issue_codes::ALL.contains(&code),
                "识别层码不得与 §15.3 重名"
            );
        }
    }
}
