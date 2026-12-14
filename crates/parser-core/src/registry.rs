//! 解析器注册表与工厂（JPA-07-004 §20.1 `parser-registry/src/{registry,factory}.rs`）。
//!
//! 注册表是「格式 → 解析器」的唯一入口，因此它也是 §6.1 那条硬约束的
//! **强制执行点**：`parse*` 自动入口在未拿到决定性证据时必须失败，
//! 而不是「按扩展名猜一个试试」。需要跳过识别时只能走显式入口
//! [`ParserRegistry::parse_with`]，从而在调用处留下可 grep 的痕迹。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::descriptor::{DataFormat, ParserDescriptor, VersionSupport};
use crate::detector::{detect_issue, extension_matches, Detection, FormatDetector};
use crate::error::{ParseIssue, ParserError, ParserResult};
use crate::input::{ParserInput, ReadSeek};
use crate::options::ParseOptions;
use crate::result::{ParseReport, ValidationResult};
use crate::sink::ParseSink;
use crate::traits::Parser;

/// 解析器注册表。
///
/// 内部按 `id` 排序保存，使 `formats()/descriptors()` 的输出与注册顺序无关——
/// 否则同一批解析器换个注册顺序就会让报告里的清单变化，无法做快照比对。
#[derive(Default)]
pub struct ParserRegistry {
    parsers: Vec<Arc<dyn Parser>>,
    detector: FormatDetector,
}

impl ParserRegistry {
    /// 空注册表。
    pub const fn new() -> Self {
        Self {
            parsers: Vec::new(),
            detector: FormatDetector::new(),
        }
    }

    /// 注册一个解析器。
    ///
    /// 重复 `id` 必须被拒：工厂按 id 取实例，静默覆盖会让「用的是哪个解析器」
    /// 这一审计事实失真（§19.1 的 `parser_id/parser_version` 就不可信了）。
    pub fn register(&mut self, parser: Arc<dyn Parser>) -> ParserResult<&mut Self> {
        let descriptor = parser.descriptor();
        if descriptor.id.is_empty() {
            return Err(ParserError::InvalidFormat(
                "解析器描述符缺少 id".to_string(),
            ));
        }
        if self.get(&descriptor.id).is_some() {
            return Err(ParserError::InvalidFormat(format!(
                "解析器标识重复: {}",
                descriptor.id
            )));
        }
        self.parsers.push(parser);
        self.parsers
            .sort_by(|left, right| left.descriptor().id.cmp(&right.descriptor().id));
        Ok(self)
    }

    /// 已注册数量。
    // `Vec::len` 在 `const` 上下文仅从 1.87 稳定，本 crate MSRV = 1.85。
    pub fn len(&self) -> usize {
        self.parsers.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.parsers.is_empty()
    }

    /// 全部解析器标识。
    pub fn ids(&self) -> Vec<String> {
        self.parsers
            .iter()
            .map(|parser| parser.descriptor().id)
            .collect()
    }

    /// 全部描述符（能力声明的可观测入口，§4.3）。
    pub fn descriptors(&self) -> Vec<ParserDescriptor> {
        self.parsers
            .iter()
            .map(|parser| parser.descriptor())
            .collect()
    }

    /// 已覆盖的格式（去重、按标签排序）。
    pub fn formats(&self) -> Vec<DataFormat> {
        let mut out = self
            .parsers
            .iter()
            .map(|parser| parser.format())
            .collect::<Vec<_>>();
        out.sort_by_key(|format| format.label());
        out.dedup_by_key(|format| format.label());
        out
    }

    /// 按 id 取解析器（工厂入口之一）。
    pub fn get(&self, id: &str) -> Option<Arc<dyn Parser>> {
        self.parsers
            .iter()
            .find(|parser| parser.descriptor().id == id)
            .map(Arc::clone)
    }

    /// 按格式取解析器（可能多个，全部返回）。
    pub fn for_format(&self, format: DataFormat) -> Vec<Arc<dyn Parser>> {
        self.parsers
            .iter()
            .filter(|parser| parser.format() == format)
            .map(Arc::clone)
            .collect()
    }

    /// 工厂：按格式创建解析器。
    ///
    /// 同格式多解析器时报错而不是挑第一个——那等于把选择权交给注册顺序。
    pub fn create(&self, format: DataFormat) -> ParserResult<Arc<dyn Parser>> {
        match self.for_format(format).as_slice() {
            [] => Err(ParserError::InvalidFormat(format!(
                "没有解析器支持格式 {}（已注册 {:?}）",
                format.label(),
                self.formats()
                    .iter()
                    .map(|held| held.label())
                    .collect::<Vec<_>>()
            ))),
            [only] => Ok(Arc::clone(only)),
            many => Err(ParserError::InvalidFormat(format!(
                "格式 {} 有 {} 个候选解析器（{}），请用 parse_with 显式指定",
                format.label(),
                many.len(),
                many.iter()
                    .map(|parser| parser.descriptor().id)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// 只读访问识别器。
    pub const fn detector(&self) -> &FormatDetector {
        &self.detector
    }

    /// 识别（不解析）。`path` 用于提供扩展名这一第 6 级线索，可为 `None`。
    pub fn detect(&self, input: &mut dyn ReadSeek, path: Option<&Path>) -> Detection {
        let detection = self.detector.detect(&self.parsers, input);
        match path {
            Some(file) => self
                .detector
                .with_extension_hint(detection, extension_matches(file, &self.parsers)),
            None => detection,
        }
    }

    /// 识别文件（§6.1 完整六级：内容证据优先，扩展名仅补足）。
    pub fn detect_file(&self, path: &Path) -> ParserResult<Detection> {
        let mut file = std::fs::File::open(path).map_err(|error| {
            ParserError::Io(std::io::Error::new(
                error.kind(),
                format!("无法打开输入: {}", sanitize(path)),
            ))
        })?;
        Ok(self.detect(&mut file, Some(path)))
    }

    /// 识别并返回解析器实例。
    pub fn parser_for(&self, path: &Path) -> ParserResult<(Arc<dyn Parser>, Detection)> {
        let detection = self.detect_file(path)?;
        let candidate = detection.clone().require_decided()?;
        let parser = self
            .get(&candidate.parser_id)
            .ok_or_else(|| ParserError::InvalidFormat("识别结果指向未注册的解析器".to_string()))?;
        Ok((parser, detection))
    }

    /// 自动识别并解析。
    ///
    /// - [`ParserInput::File`]：先按 §6.1 识别，再交给选中的解析器；
    /// - [`ParserInput::Memory`]：同上，无扩展名线索；
    /// - [`ParserInput::Stream`]：**拒绝**——不可随机访问的流无法公平地跑完
    ///   六个级别的识别，必须走 [`ParserRegistry::parse_with`]。
    pub fn parse(
        &self,
        input: ParserInput,
        options: ParseOptions,
        sink: &mut dyn ParseSink,
    ) -> ParserResult<ParseReport> {
        let (parser, detection) = match &input {
            ParserInput::File { path } => {
                let (parser, detection) = self.parser_for(path)?;
                (parser, Some(detection))
            }
            ParserInput::Memory { data } => {
                let mut cursor = std::io::Cursor::new(data.clone());
                let detection = self.detect(&mut cursor, None);
                let candidate = detection.clone().require_decided()?;
                (
                    self.get(&candidate.parser_id).ok_or_else(|| {
                        ParserError::InvalidFormat("识别结果指向未注册的解析器".to_string())
                    })?,
                    Some(detection),
                )
            }
            ParserInput::Stream { .. } => {
                return Err(ParserError::InvalidFormat(
                    "流式输入不可随机访问，无法执行 §6.1 六级识别；请显式指定解析器".to_string(),
                ))
            }
        };
        let report = self.run(parser, input, options, sink)?;
        // 识别阶段的结论性问题必须进入报告，否则「怎么选的解析器」丢了
        if let Some(detection) = detection {
            let issues = detection.issues();
            if !issues.is_empty() {
                return Ok(ParseReport {
                    issues: merge_issues(report.issues, issues),
                    ..report
                });
            }
        }
        Ok(report)
    }

    /// 显式指定解析器解析（跳过识别，用于已知格式与流式输入）。
    pub fn parse_with(
        &self,
        parser_id: &str,
        input: ParserInput,
        options: ParseOptions,
        sink: &mut dyn ParseSink,
    ) -> ParserResult<ParseReport> {
        let parser = self.get(parser_id).ok_or_else(|| {
            ParserError::InvalidFormat(format!(
                "未注册的解析器: {parser_id}（已注册 {:?}）",
                self.ids()
            ))
        })?;
        self.run(parser, input, options, sink)
    }

    /// 解析前校验（§4.1 `validate`），同样先做识别。
    pub fn validate(&self, path: &Path, options: &ParseOptions) -> ParserResult<ValidationResult> {
        let (parser, _) = self.parser_for(path)?;
        let mut file = std::fs::File::open(path)
            .map_err(|error| ParserError::Io(std::io::Error::new(error.kind(), sanitize(path))))?;
        parser.validate(&mut file, options)
    }

    /// 单文件的「识别 + 校验 + 解析」汇总，供 CLI `jpa import` 一阶段调用。
    ///
    /// 校验走默认预算；需要让体检反映用户真实预算（`--memory-limit`）时走
    /// [`ParserRegistry::inspect_with`]（P9 **D-389**：体检与执行用的是两套预算，
    /// 于是前者永远说 `ready: true`）。
    pub fn inspect(&self, path: &Path) -> ParserResult<Inspection> {
        self.inspect_with(path, &ParseOptions::default())
    }

    /// 同 [`ParserRegistry::inspect`]，但校验阶段套用调用方的预算。
    pub fn inspect_with(&self, path: &Path, options: &ParseOptions) -> ParserResult<Inspection> {
        let detection = self.detect_file(path)?;
        let candidate = detection.clone().require_decided()?;
        let parser = self
            .get(&candidate.parser_id)
            .ok_or_else(|| ParserError::InvalidFormat("识别结果指向未注册的解析器".to_string()))?;
        let mut file = std::fs::File::open(path)
            .map_err(|error| ParserError::Io(std::io::Error::new(error.kind(), sanitize(path))))?;
        let validation = parser.validate(&mut file, options)?;
        Ok(Inspection {
            path: path.to_path_buf(),
            detection,
            validation,
            parser_version: parser.descriptor().version,
            capabilities: parser.descriptor().capabilities,
        })
    }

    fn run(
        &self,
        parser: Arc<dyn Parser>,
        input: ParserInput,
        options: ParseOptions,
        sink: &mut dyn ParseSink,
    ) -> ParserResult<ParseReport> {
        parser.parse(input, options, sink)
    }
}

impl std::fmt::Debug for ParserRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ParserRegistry")
            .field("parsers", &self.ids())
            .finish_non_exhaustive()
    }
}

/// 一文件的识别 + 校验结论（不含数据本身，可安全进日志）。
#[derive(Debug, Clone)]
pub struct Inspection {
    /// 被检查的文件
    pub path: PathBuf,
    /// 识别结论
    pub detection: Detection,
    /// 校验结论
    pub validation: ValidationResult,
    /// 选中解析器的版本（§19.1 要求落审计）
    pub parser_version: String,
    /// 选中解析器的能力声明（§4.3 不得虚报，此处可观测）
    pub capabilities: crate::descriptor::ParserCapabilities,
}

impl Inspection {
    /// 是否可以直接进入解析（已判定 + 校验通过 + 版本允许）。
    pub fn ready(&self) -> bool {
        self.detection.is_decided()
            && self.validation.ok
            && self
                .detection
                .chosen()
                .is_some_and(|candidate| candidate.support != VersionSupport::Unsupported)
    }

    /// 结论性问题（识别 + 校验两路合并）。
    pub fn issues(&self) -> Vec<ParseIssue> {
        merge_issues(self.detection.issues(), self.validation.issues.clone())
    }
}

/// 合并两路 issue：按 `issue_id` 去重，保持先内容后校验的顺序。
fn merge_issues(mut primary: Vec<ParseIssue>, secondary: Vec<ParseIssue>) -> Vec<ParseIssue> {
    for issue in secondary {
        if !primary
            .iter()
            .any(|held| held.code == issue.code && held.message == issue.message)
        {
            primary.push(issue);
        }
    }
    primary
}

/// 路径脱敏：只保留文件名，避免把用户主目录写进错误信息（JPA-07-001 §13.2）。
fn sanitize(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<path>".to_string())
}

/// 便捷构造：识别失败的统一 issue（供上层自行编排时复用）。
pub fn unrecognized_issue(input: &Path) -> ParseIssue {
    ParseIssue::error(
        detect_issue::NO_PARSER,
        format!("无法识别 {}", sanitize(input)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{FormatVersion, ParserCapabilities};
    use crate::input::read_head;
    use crate::result::{
        DetectEvidence, DetectionResult, OutcomeCounts, ParseMetadata, ParseReport,
    };
    use crate::sink::MemorySink;
    use jpa_kernel::Timestamp;

    struct Stub {
        id: &'static str,
        magic: &'static [u8],
        format: DataFormat,
        support: VersionSupport,
    }

    impl Parser for Stub {
        fn descriptor(&self) -> ParserDescriptor {
            ParserDescriptor::new(self.id, self.id, "9.9.9", self.format)
                .with_version(FormatVersion::numeric(1, 0), self.support, "测试桩声明")
                .with_capabilities(ParserCapabilities {
                    streaming: true,
                    ..ParserCapabilities::NONE
                })
        }

        fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
            let head = read_head(input, self.magic.len().max(1))?;
            if head.starts_with(self.magic) {
                Ok(DetectionResult {
                    format: self.format,
                    evidence: DetectEvidence::Magic,
                    version: Some(FormatVersion::numeric(1, 0)),
                    support: self.support,
                    issues: Vec::new(),
                    source_timestamp_ms: None,
                })
            } else {
                Err(ParserError::InvalidFormat("不匹配".to_string()))
            }
        }

        fn validate(
            &self,
            _input: &mut dyn ReadSeek,
            _options: &ParseOptions,
        ) -> ParserResult<ValidationResult> {
            Ok(ValidationResult {
                ok: true,
                input_size: None,
                estimated_records: Some(1),
                issues: Vec::new(),
            })
        }

        fn parse(
            &self,
            input: ParserInput,
            _options: ParseOptions,
            sink: &mut dyn ParseSink,
        ) -> ParserResult<ParseReport> {
            let size = input.size_hint().unwrap_or(0);
            let at = Timestamp::now();
            let counts = OutcomeCounts {
                success: 1,
                ..OutcomeCounts::default()
            };
            let mut metadata = ParseMetadata::started(
                "p-reg",
                "s-reg",
                self.id,
                "9.9.9",
                self.format,
                size,
                at.clone(),
            );
            metadata.finish(at, &counts, size);
            sink.write_metadata(metadata.clone())?;
            sink.finish()?;
            Ok(ParseReport {
                counts,
                affected_range: None,
                confidence_limit: None,
                metadata,
                issues: Vec::new(),
                batches_written: 0,
                support: self.support,
            })
        }
    }

    fn stub(id: &'static str, magic: &'static [u8], format: DataFormat) -> Arc<dyn Parser> {
        Arc::new(Stub {
            id,
            magic,
            format,
            support: VersionSupport::Full,
        })
    }

    fn registry() -> ParserRegistry {
        let mut registry = ParserRegistry::new();
        registry
            .register(stub("jfr", b"FLR\x00", DataFormat::Jfr))
            .and_then(|registry| registry.register(stub("gclog", b"[0.004s]", DataFormat::GcLog)))
            .expect("注册应当成功");
        registry
    }

    /// 每个测试独占一个临时目录，避免并行时互相看到对方的文件。
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jpa-registry-{}-{}",
            tag,
            jpa_kernel::Uuid::now_v7()
        ));
        std::fs::create_dir_all(&dir).expect("临时目录应可创建");
        dir
    }

    /// 取回错误。不用 `expect_err` 是因为 `Arc<dyn Parser>` 不要求 `Debug`，
    /// 而让 `Parser` 多一个 `Debug` 超 trait 会偏离 §4.1 的签名。
    fn expect_failure<T, E>(label: &str, outcome: Result<T, E>) -> E {
        match outcome {
            Ok(_) => panic!("{label}"),
            Err(error) => error,
        }
    }

    #[test]
    fn duplicate_id_is_refused_because_factory_lookup_would_lie() {
        let mut registry = ParserRegistry::new();
        registry
            .register(stub("same", b"A", DataFormat::Jfr))
            .unwrap();
        let error = registry
            .register(stub("same", b"B", DataFormat::Hprof))
            .expect_err("重复 id 必须被拒");
        assert!(
            error.to_string().contains("重复"),
            "错误信息要说明原因: {error}"
        );
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn ordering_is_independent_of_registration_order() {
        let mut left = ParserRegistry::new();
        left.register(stub("zzz", b"L", DataFormat::Jfr)).unwrap();
        left.register(stub("aaa", b"R", DataFormat::GcLog)).unwrap();
        let mut right = ParserRegistry::new();
        right
            .register(stub("aaa", b"R", DataFormat::GcLog))
            .unwrap();
        right.register(stub("zzz", b"L", DataFormat::Jfr)).unwrap();
        assert_eq!(left.ids(), right.ids());
        assert_eq!(left.formats(), right.formats());
    }

    #[test]
    fn factory_requires_an_explicit_choice_when_a_format_has_two_parsers() {
        let mut registry = ParserRegistry::new();
        registry
            .register(stub("jfr-a", b"FLR\x00", DataFormat::Jfr))
            .and_then(|registry| registry.register(stub("jfr-b", b"FLR\x00", DataFormat::Jfr)))
            .unwrap();
        let error = expect_failure(
            "两个同格式候选不得静默取第一个",
            registry.create(DataFormat::Jfr),
        );
        assert!(
            error.to_string().contains("parse_with"),
            "要给出补救入口: {error}"
        );
        assert_eq!(registry.get("jfr-b").unwrap().id(), "jfr-b");
        let unsupported = expect_failure("未覆盖的格式必须报错", registry.create(DataFormat::Otlp));
        assert!(
            unsupported.to_string().contains("OTLP"),
            "要点名格式: {unsupported}"
        );
    }

    #[test]
    fn auto_parse_picks_the_parser_whose_magic_matches() {
        let registry = registry();
        let dir = temp_dir("auto");
        let path = dir.join("rec.jfr");
        std::fs::write(&path, b"FLR\x00rest").unwrap();
        let mut sink = MemorySink::new();
        let report = registry
            .parse(ParserInput::file(&path), ParseOptions::default(), &mut sink)
            .unwrap();
        assert_eq!(report.metadata.parser_id, "jfr");
        assert!(sink.finished());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extension_alone_does_not_start_a_parse() {
        let registry = registry();
        let dir = temp_dir("ext-only");
        // 扩展名说是 JFR，内容没有任何解析器能以决定性证据命中
        let path = dir.join("mislabelled.jfr");
        std::fs::write(&path, b"plain text, no magic at all").unwrap();
        let error = registry
            .parse(
                ParserInput::file(&path),
                ParseOptions::default(),
                &mut MemorySink::new(),
            )
            .expect_err("§6.1 末句：扩展名不得作为唯一识别依据");
        assert!(matches!(error, ParserError::InvalidFormat(_)));
        let detection = registry.detect_file(&path).unwrap();
        assert!(
            !detection.is_decided(),
            "扩展名线索只能得出「证据不足」: {detection:?}"
        );
        assert!(detection
            .issues()
            .iter()
            .any(|issue| issue.code == detect_issue::ONLY_SECONDARY_EVIDENCE));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stream_input_must_be_parsed_with_an_explicit_parser() {
        let registry = registry();
        let mut sink = MemorySink::new();
        let error = registry
            .parse(
                ParserInput::stream(std::io::Cursor::new(b"FLR\x00x".to_vec())),
                ParseOptions::default(),
                &mut sink,
            )
            .expect_err("不可随机访问的流不能跑六级识别");
        assert!(
            error.to_string().contains("显式"),
            "要说明补救方式: {error}"
        );
        let report = registry
            .parse_with(
                "jfr",
                ParserInput::stream(std::io::Cursor::new(b"FLR\x00x".to_vec())),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap();
        assert_eq!(report.metadata.parser_id, "jfr");
        let miss = expect_failure(
            "未注册的 id 必须报错",
            registry.parse_with(
                "nope",
                ParserInput::memory("x"),
                ParseOptions::default(),
                &mut MemorySink::new(),
            ),
        );
        assert!(miss.to_string().contains("nope"), "要指名道姓: {miss}");
    }

    #[test]
    fn unsupported_version_stops_before_parsing() {
        let mut registry = ParserRegistry::new();
        registry
            .register(Arc::new(Stub {
                id: "old",
                magic: b"OLD",
                format: DataFormat::External,
                support: VersionSupport::Unsupported,
            }))
            .unwrap();
        let error = registry
            .parse(
                ParserInput::memory(b"OLD-data".to_vec()),
                ParseOptions::default(),
                &mut MemorySink::new(),
            )
            .expect_err("§6.2：不支持的版本必须拒绝解析");
        assert!(
            matches!(error, ParserError::UnsupportedVersion(_)),
            "错误分类要落在版本而不是格式上: {error}"
        );
    }

    #[test]
    fn inspection_reports_the_chosen_parser_version_and_capability_claim() {
        let registry = registry();
        let dir = temp_dir("inspect");
        let path = dir.join("gc.log");
        std::fs::write(&path, b"[0.004s][info][gc] GC(0) Pause Young").unwrap();
        let inspection = registry.inspect(&path).unwrap();
        assert!(inspection.ready(), "已判定且校验通过应可解析");
        assert_eq!(inspection.parser_version, "9.9.9", "§19.1 要留解析器版本");
        assert_eq!(
            inspection.capabilities.declared(),
            vec!["STREAMING"],
            "能力声明原样透出，便于核对是否虚报"
        );
        assert_eq!(inspection.detection.format(), Some(DataFormat::GcLog));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn io_errors_never_leak_the_home_directory() {
        let registry = registry();
        let error = registry
            .detect_file(Path::new("/Users/vip/private/missing.jfr"))
            .expect_err("不存在的文件必须报错");
        let text = error.to_string();
        assert!(
            !text.contains("vip") && !text.contains("private"),
            "路径必须脱敏: {text}"
        );
        assert!(text.contains("missing.jfr"), "仍要能看到是哪个文件: {text}");
    }
}
