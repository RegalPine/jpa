//! `jpa-parser-hprof` —— HPROF 堆转储解析器（JPA-09-003 §4.5；P5 计划 Stage 1 建档）。
//!
//! 规范依据：`JPA-03-007` §3.2~§3.6（Header / identifier size / Record / 二十类
//! heap 子记录 / HotSpot 扩展记录）、`JPA-07-004` §7（HPROF 解析项与降级要求）、
//! §6.1（六级识别）、§4.3（**能力声明必须属实**）。
//!
//! ## 本 crate 当前的交付状态
//!
//! **这是 Stage 1 的脚手架，不是可用的解析器。** 现在只交付两件事：
//!
//! 1. [`HprofParser`] 的注册与识别——按 `JPA-03-007` §3.2 的**文件头魔数**给出决定性
//!    证据，因此 `.hprof` 输入会被正确路由到本解析器而不是「找不到解析器」；
//! 2. 档位诚实性——识别结果一律带 [`VersionSupport::Unsupported`]，`validate` 返回
//!    `ok = false`，`parse` 直接拒绝并点名 WP-P5-001~003。
//!
//! 理由：`JPA-07-004` §4.3 禁止「能力声明不属实」。把 `capabilities` 点亮成
//! `streaming = true` 而 `parse` 什么都没实现，等于让注册表替调用方撒一次谎；
//! 反过来若 `detect` 拒绝认领，`.hprof` 就会在导入链路上表现为「未知格式」，
//! 与「已识别但尚未支持」是两条完全不同的诊断结论。P4 的
//! `DataFormat::CpuProfile` + html 扩展名（P4 入口文档 **D-P4-04**）是同一教训。
//!
//! | WP | 主题 | 交付轮 |
//! |---|---|---|
//! | WP-P5-001 | 格式识别与 Header/identifier size | Stage 3.1（本文件的 `detect` 升级为 `detector.rs` 六级全量） |
//! | WP-P5-002 | 记录遍历与二十类 heap 子记录建模 | Stage 3.1（`records.rs` / `heap_records.rs`） |
//! | WP-P5-003 | 两遍流式扫描、两级索引、失败恢复 | Stage 3.1（`stream.rs`） |
//! | WP-P5-004 | `ParsedRecord → domain::memory::*` 落库 | Stage 3.2（`data-access`，不在本 crate） |
//!
//! ## 三条由 POC-04 实测校准、写代码前必须知道的硬事实
//!
//! 证据：`poc/reports/POC-04-实验报告.md` §8/§10，原始件 `poc/reports/data/POC-04-*.txt`。
//!
//! 1. **identifier size 只能取自 header，不得假定 4 或 8**（`JPA-03-007` §3.3 原文）。
//!    POC-04 实测 JDK 8 x86_64 与 JDK 21 aarch64 的**真实 dump 同为 8 字节**——压缩
//!    oop 不影响 HPROF 的标识宽度，因此 32 位臂只由合成件覆盖（P5 入口文档 **D-82**）。
//! 2. **引用边数有两个口径，且必须同时保留**：`raw = resolved + dangling`。
//!    GD-P10 实测 `136 277 = 135 682 + 595`（另有 2 条 Root 记录悬空）。只报一个
//!    口径会让直方图与支配树的数字对不上（P5 入口文档 **R-50**，本轮已实际发生一次）。
//! 3. **超大数组要先与段内剩余长度对账再分配**，不得按声明的元素数直接 `vec!`。
//!    POC-04 的 E4 正是拿这条判负的（畸形件声明元素数 > 段内剩余）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// 解析层契约经 crate 根同名可达，与其余三个解析器 crate 保持同一写法。
pub use jpa_parser_core::{descriptor, error, input, ir, options, result, sink, traits};

pub use jpa_parser_core::{
    read_head, sha256_hex, BatchWriter, Candidate, DataFormat, DetectEvidence, Detection,
    DetectionResult, FormatDetector, FormatVersion, InputType, Inspection, IssueSeverity,
    MemorySink, OutcomeCounts, ParseIssue, ParseMetadata, ParseOptions, ParseReport, ParseSink,
    ParsedBatch, ParsedRecord, Parser, ParserCapabilities, ParserError, ParserInput,
    ParserRegistry, ParserResult, SupportedVersion, ValidationResult, VersionSupport,
};

pub mod detector;
pub mod heap_records;
pub mod identifier;
pub mod index;
pub mod records;
pub mod stream;

/// 内置解析器标识（入库字段，参与来源引用；`JPA-07-004` §19.1）。
pub const HPROF_PARSER_ID: &str = "hprof";

/// 解析器自身版本（与其余四个解析器同口径取 crate 版本，不是格式版本）。
pub const HPROF_PARSER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 本解析器声称支持的格式。
pub const HPROF_FORMAT: DataFormat = DataFormat::Hprof;

/// 本 crate 补充的问题码（与 `jpa_parser_core::detector::detect_issue` 同层写法）。
///
/// 只放「HPROF 特有、其他四个解析器不会有」的事实；通用问题一律走
/// `jpa_parser_core::issue_codes`（同一个结论在两个码上重复登记会让
/// `JPA-08-001` 的问题分类统计失真）。
pub mod hprof_issue {
    /// 格式已识别但解析能力尚未交付（Stage 1 脚手架期间的唯一出口）。
    pub const CAPABILITY_NOT_DELIVERED: &str = "CAPABILITY_NOT_DELIVERED";
    /// 文件头魔数不合法：不是 HPROF，或不是 `JAVA PROFILE 1.0.x` 的任一已知变体。
    pub const BAD_MAGIC: &str = "BAD_MAGIC";
    /// 只有文件头这一条决定性证据，首个顶层记录的 tag/length 未能自洽校验
    /// （`JPA-07-004` §6.1 的第 2 级证据缺失，档位因此只能给 Experimental）。
    pub const HEADER_ONLY_EVIDENCE: &str = "HEADER_ONLY_EVIDENCE";
    /// 解析进度检查点（`JPA-03-007` §6.5 六项：偏移 / 记录数 / 阶段 /
    /// 索引分区 / 数据集版本 / 校验状态）。
    pub const CHECKPOINT: &str = "CHECKPOINT";
    /// 输入是不可重启的流，无法跑第二遍扫描，实例字段布局保持未展开。
    pub const ONE_PASS_LAYOUT_UNRESOLVED: &str = "ONE_PASS_LAYOUT_UNRESOLVED";
    /// 按 §6.3 的内存上界未做全文件哈希，`ParseMetadata.input_sha256` 为空
    /// （§19.3 与 §6.3 冲突的裁定结果，必须显式声明而不是静默留空）。
    pub const NO_INPUT_HASH: &str = "NO_INPUT_HASH";
    /// UTF8 / 栈轨迹 / 线程事件等结构性顶层记录已读取但不承载对象图信息。
    pub const STRUCTURAL_RECORDS: &str = "STRUCTURAL_RECORDS";
    /// heap 段内出现无法定长的子记录，本段被中止并跳过剩余字节（§7.4 第 10 项）。
    pub const SEGMENT_ABORTED: &str = "SEGMENT_ABORTED";
    /// 第二级索引因 §11.5 内存预算耗尽而停止插入，对象表不完整。
    pub const INDEX_EXHAUSTED: &str = "INDEX_EXHAUSTED";
    /// 引用完整性存在问题（§8.5 六类任一项非零），快照判 PARTIAL。
    pub const INTEGRITY_DEGRADED: &str = "INTEGRITY_DEGRADED";
    /// 未知顶层 tag 或 HotSpot 私有区间（0x41..0x43）：显式记为未建模，
    /// 不得伪装成已解析（`JPA-03-007` §3.4 第 5 条 + P4 **D-71** 同口径）。
    pub const UNKNOWN_TOP_RECORD: &str = "UNKNOWN_TOP_RECORD";
    /// 子记录长度超出 `§11.5` 第 7 项的单记录长度预算，已跳过并保留位置。
    pub const SUBRECORD_OVER_BUDGET: &str = "SUBRECORD_OVER_BUDGET";
    /// 记录头合法但 payload 越出段边界（§3.4 第 2/3 条的 length 校验失败）。
    pub const RECORD_LENGTH_MISMATCH: &str = "RECORD_LENGTH_MISMATCH";
    /// 文件末尾在记录边界处截断（§7.4 第 9 项：尾部不完整不得当合法结束）。
    pub const TRUNCATED_INPUT: &str = "TRUNCATED_INPUT";

    /// 本模块补充的问题码全集（供守护测试核对没有游离码）。
    pub const ALL: [&str; 14] = [
        CAPABILITY_NOT_DELIVERED,
        BAD_MAGIC,
        HEADER_ONLY_EVIDENCE,
        CHECKPOINT,
        ONE_PASS_LAYOUT_UNRESOLVED,
        NO_INPUT_HASH,
        STRUCTURAL_RECORDS,
        SEGMENT_ABORTED,
        INDEX_EXHAUSTED,
        INTEGRITY_DEGRADED,
        UNKNOWN_TOP_RECORD,
        SUBRECORD_OVER_BUDGET,
        RECORD_LENGTH_MISMATCH,
        TRUNCATED_INPUT,
    ];
}

/// HPROF 文件头魔数前缀（`JPA-03-007` §3.2）。
///
/// 完整形态是 `JAVA PROFILE 1.0.<minor>\0`：前缀 17 字节 + 版本尾字节 + NUL，
/// 共 19 字节。版本尾字节实测取值 `0`/`1`/`2`（`3` 在规范里被提到但 JDK 不产出），
/// 逐值判定而不是 `starts_with` 整串——否则 1.0.1 的 dump 会被静默判成「未知格式」。
const MAGIC_PREFIX: &[u8] = b"JAVA PROFILE 1.0.";

/// 已被规范或实测确认的版本尾字节。写成字节串而不是 `[b'0', b'1', …]` 是 clippy
/// `byte_char_slices` 的要求，语义不变（仍是「只认这四个 ASCII 数字」）。
const KNOWN_VERSION_TAIL: &[u8] = b"0123";

/// 读头所需的最小字节数（魔数前缀 + 版本尾 + NUL）。
const HEAD_LEN: usize = MAGIC_PREFIX.len() + 2;

/// 解析出的 HPROF 文件头版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HprofHeaderVersion {
    /// 原文标识，如 `JAVA PROFILE 1.0.2`（不含结尾 NUL）。
    pub raw: &'static str,
    /// 版本尾字节对应的次版本号。
    pub minor: u8,
}

impl HprofHeaderVersion {
    /// 只按文件头字节判定版本；不合法返回 `None`（**不看扩展名**）。
    ///
    /// `JPA-07-004` §6.1 的六级证据里扩展名排第 6 且只能作辅助线索，而 HPROF 的
    /// 魔数是第 1 级决定性证据，因此本函数只认字节。
    pub fn from_head(head: &[u8]) -> Option<Self> {
        if head.len() < HEAD_LEN || !head.starts_with(MAGIC_PREFIX) {
            return None;
        }
        let tail = head[MAGIC_PREFIX.len()];
        let nul = head[MAGIC_PREFIX.len() + 1];
        if nul != 0 || !KNOWN_VERSION_TAIL.contains(&tail) {
            return None;
        }
        let minor = tail - b'0';
        Some(Self {
            // 表是定长的：`KNOWN_VERSION_TAIL` 只含 ASCII 数字，此处不会越界。
            raw: Self::raw_label(minor),
            minor,
        })
    }

    fn raw_label(minor: u8) -> &'static str {
        match minor {
            0 => "JAVA PROFILE 1.0.0",
            1 => "JAVA PROFILE 1.0.1",
            2 => "JAVA PROFILE 1.0.2",
            _ => "JAVA PROFILE 1.0.3",
        }
    }

    /// 统一版本模型：major/minor 固定 1.0，`raw` 带完整文件头标识。
    pub fn as_format_version(self) -> FormatVersion {
        FormatVersion::numeric(1, 0).with_raw(self.raw.to_string())
    }

    /// 按已登记的版本标识串反查（`stream.rs` 只需文件名以外的头部事实时用）。
    ///
    /// 只认表内四档：`JAVA PROFILE 1.0.9` 这类「结构上像但未确认」的串返回
    /// `None` 而不是 `Some(minor = 9)`——`JPA-07-004` §6.2 规定未知档位不得默认放行。
    pub fn from_label(label: &str) -> Option<Self> {
        let minor = match label {
            "JAVA PROFILE 1.0.0" => 0,
            "JAVA PROFILE 1.0.1" => 1,
            "JAVA PROFILE 1.0.2" => 2,
            "JAVA PROFILE 1.0.3" => 3,
            _ => return None,
        };
        Some(Self {
            raw: Self::raw_label(minor),
            minor,
        })
    }

    /// 该档位的解析支持度（版本矩阵与检测结果的**单一事实源**）。
    ///
    /// 1.0.0~1.0.2 是 POC-04 双臂实测 + 规范明列的档位，给 `Full`；1.0.3 只在
    /// 规范里被提到、JDK 不产出（POC-04 §8 实测），因此给 `Experimental` 而不是
    /// 一并升到 `Full`——`JPA-07-004` §4.3 禁止能力声明超出证据。
    pub const fn support(self) -> VersionSupport {
        if self.minor >= 3 {
            VersionSupport::Experimental
        } else {
            VersionSupport::Full
        }
    }
}

/// HPROF 解析器（WP-P5-001~003 的承载体）。
#[derive(Debug, Default, Clone, Copy)]
pub struct HprofParser;

impl HprofParser {
    /// 新建解析器。
    pub const fn new() -> Self {
        Self
    }
}

impl Parser for HprofParser {
    fn descriptor(&self) -> jpa_parser_core::ParserDescriptor {
        // 能力逐项声明（`JPA-07-004` §4.3「能力声明必须属实」），为假的四项各自有理由：
        // · `streaming = true`——`stream.rs` 以固定窗口逐子记录推进，heap 段从不整段读入（§6.3）；
        // · `requires_index = true`——§6.4 两阶段，第一遍只建两级索引不落库；
        // · `partial_result = true`——段级失败恢复（§7.4 第 10 项）+ `confidence_limit` 表达降级；
        // · `incremental = false`——HPROF 是一次性快照，不存在「只处理新增部分」；
        // · `random_access = false`——格式无记录索引表，跳读一条对象必须顺序定位其 heap 段；
        // · `parallel = false`——两级索引是跨段共享的可变状态，分片并发会破坏 §7.2 的类表合并；
        // · `resumable = false`——已产出 §6.5 六项检查点，但检查点只用于诊断与进度上报，
        //   没有恢复入口（不落盘、不接 `ParserInput` 的续读位点），因此不得声称为真。
        jpa_parser_core::ParserDescriptor::new(
            HPROF_PARSER_ID,
            "HPROF",
            env!("CARGO_PKG_VERSION"),
            HPROF_FORMAT,
        )
        .with_capabilities(ParserCapabilities {
            streaming: true,
            requires_index: true,
            partial_result: true,
            ..ParserCapabilities::NONE
        })
        .with_version(
            FormatVersion::numeric(1, 0).with_raw("JAVA PROFILE 1.0.0".to_string()),
            VersionSupport::Full,
            "POC-04 合成件 E1/E2 臂覆盖的基线档（4 字节与 8 字节 identifier 双臂实测）",
        )
        .with_version(
            FormatVersion::numeric(1, 0).with_raw("JAVA PROFILE 1.0.1".to_string()),
            VersionSupport::Full,
            "JDK 1.8.0_202 x86_64 的 GC.heap_dump 实测产出该档（GD-P10 的 JDK 8 臂）",
        )
        .with_version(
            FormatVersion::numeric(1, 0).with_raw("JAVA PROFILE 1.0.2".to_string()),
            VersionSupport::Full,
            "JDK 21.0.13.1 aarch64 的 GC.heap_dump 实测产出该档（GD-P10 / GD-P11）",
        )
        .with_version(
            FormatVersion::numeric(1, 0).with_raw("JAVA PROFILE 1.0.3".to_string()),
            VersionSupport::Experimental,
            "仅见于规范文字（JPA-03-007 §3.2），POC-04 §8 确认 JDK 不产出该档，无活体样本因此不升 Full",
        )
    }

    fn detect(&self, input: &mut dyn jpa_parser_core::ReadSeek) -> ParserResult<DetectionResult> {
        // 取 `DETECT_HEAD_BYTES` 而不是刚好够的 `HEAD_LEN`：六级证据里的第 2 级
        // （首记录 tag/length 自洽）需要看到魔数之后的若干条记录头。
        let head = read_head(input, detector::DETECT_HEAD_BYTES)?;
        // 扩展名不参与判定：`descriptor.rs:62` 已登记 `["hprof"]`，但那里只是路由
        // 线索，识别结论一律由结构证据给出（JPA-07-004 §6.1）。
        detector::decide(&head, None)
    }

    fn validate(
        &self,
        input: &mut dyn jpa_parser_core::ReadSeek,
        options: &ParseOptions,
    ) -> ParserResult<ValidationResult> {
        let head = read_head(input, detector::DETECT_HEAD_BYTES)?;
        let probe = detector::Probe::run(&head);
        let mut issues = probe.issues();
        if let Some(reason) = probe.rejection() {
            // 文件头不合法：无法在不支持的输入上估资，因此不给任何数字而不是给 0。
            issues.push(ParseIssue::error(
                hprof_issue::BAD_MAGIC,
                reason.to_string(),
            ));
            return Ok(ValidationResult {
                ok: false,
                input_size: None,
                estimated_records: None,
                issues,
            });
        }
        // 只遍历顶层记录头（不读 payload）：一份 GB 级 dump 的顶层记录只有几十到
        // 几千条，这一步的成本与堆大小无关，符合 §6.3 的内存上界。
        input.rewind()?;
        let mut estimated = 0u64;
        let mut ok = true;
        let mut scanned = 0u64;
        match records::RecordStream::open(input) {
            Ok(mut stream) => {
                loop {
                    match stream.next(options.max_record_size) {
                        Ok(None) => break,
                        // heap 段与超预算记录都必须把声明的字节跳完，否则下一条
                        // 记录头会从 payload 中间读起（POC-04 §7.4 的错位同型问题）。
                        Ok(Some(
                            records::TopRecord::HeapSegment { length, .. }
                            | records::TopRecord::TooLarge { length, .. },
                        )) => {
                            estimated += 1;
                            if stream.skip_bytes(u64::from(length)).is_err() {
                                ok = false;
                                issues.push(ParseIssue::error(
                                    hprof_issue::TRUNCATED_INPUT,
                                    format!(
                                        "第 {estimated} 条记录声明的 {} 字节超出文件末尾",
                                        u64::from(length)
                                    ),
                                ));
                                break;
                            }
                        }
                        Ok(Some(_)) => estimated += 1,
                        Err(halt) => {
                            ok = false;
                            issues.push(ParseIssue::error(
                                hprof_issue::RECORD_LENGTH_MISMATCH,
                                format!("顶层记录遍历在偏移 {} 中止：{halt}", stream.offset()),
                            ));
                            break;
                        }
                    }
                }
                scanned = stream.offset();
            }
            Err(halt) => {
                ok = false;
                issues.push(ParseIssue::error(
                    hprof_issue::BAD_MAGIC,
                    format!("文件头无法按 §3.2/§3.3 读取：{halt}"),
                ));
            }
        }
        Ok(ValidationResult {
            ok,
            input_size: Some(scanned),
            estimated_records: Some(estimated),
            issues,
        })
    }

    fn parse(
        &self,
        mut input: ParserInput,
        options: ParseOptions,
        sink: &mut dyn ParseSink,
    ) -> ParserResult<ParseReport> {
        stream::parse(&mut input, &options, sink)
    }
}

// 单元用例模块自带 `#[cfg(test)] mod tests { … }` 外壳（内含 `use super::*`），
// 用 `include!` 拼回 crate 根——与其余四个解析器 crate 逐字同写法。
include!("tests.rs");
