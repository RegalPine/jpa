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
    /// 入口体检按 heap 段声明字节预告「按当前预算索引装不下」（**D-389**）。
    ///
    /// 登记前的现场：同一份 483 MB 堆，`data inspect` 出 `issues: [] / ready: true`，
    /// `memory analyze` 立刻 PARTIAL——两个子命令对同一输入给出相反判断。
    pub const INDEX_BUDGET_FORECAST: &str = "INDEX_BUDGET_FORECAST";
    /// `estimated_records` 是**顶层记录**口径，与 heap 段内子记录/对象数差一个数量级（**D-389**）。
    ///
    /// 实测 551 868（顶层）vs 4 540 890（子记录）——低估 8.1 倍，而这个数字过去带着
    /// `confidence: HIGH` 原样输出，既不说明口径也不给区间。
    pub const ESTIMATED_RECORDS_TOP_LEVEL_ONLY: &str = "ESTIMATED_RECORDS_TOP_LEVEL_ONLY";

    /// 本模块补充的问题码全集（供守护测试核对没有游离码）。
    pub const ALL: [&str; 16] = [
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
        INDEX_BUDGET_FORECAST,
        ESTIMATED_RECORDS_TOP_LEVEL_ONLY,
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

/// 体检阶段推算对象数用的**典型 heap 子记录字节数**（**D-389** 预算预告用）。
///
/// 取值依据：真实生产样本（483 228 347 B 堆）上子记录 4 540 890 条、对象 4 489 481 个，
/// 平均 ≈ 106 字节/条。这里取 64 是**偏保守**的一侧——估出的对象数偏多、预告偏严。
/// 取向理由：入口体检漏报的代价是用户等 19 分钟拿到一份类维度全丢的 PARTIAL 报告，
/// 误报的代价只是一条 Info/Warning 文案，两者不对等。
///
/// 它**不参与**任何精确对账，只用于 `data inspect` 阶段的量级预告；真正决定索引
/// 何时停插的是 [`crate::index::Budget`] 的逐条记账。
const TYPICAL_SUBRECORD_BYTES: u64 = 64;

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
        // **D-389**：heap 段声明的总字节。顶层记录条数与它不成比例（一份 483 MB 的堆
        // 只有 551 868 条顶层记录却有 4 540 890 条子记录），预算预告只能看字节。
        let mut heap_bytes = 0u64;
        match records::RecordStream::open(input) {
            Ok(mut stream) => {
                loop {
                    match stream.next(options.max_record_size) {
                        Ok(None) => break,
                        // heap 段必须把声明的字节跳完，否则下一条记录头会从 payload
                        // 中间读起（POC-04 §7.4 的错位同型问题）。
                        Ok(Some(records::TopRecord::HeapSegment { length, .. })) => {
                            estimated += 1;
                            heap_bytes += u64::from(length);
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
                        // **不能**再 skip：`RecordStream::next` 生成 `TooLarge` 时已经
                        // `drain` 过整段并把 `offset` 推到下一条记录（`records.rs:489-499`）。
                        // 旧代码把 `TooLarge` 与 `HeapSegment` 合并在同一臂里重复跳过，
                        // 于是 `max_record_size` 调小后体检遍历会从文件中间读起——
                        // 新登记为 **D-392**（D-389 的同函数附带发现）。
                        Ok(Some(records::TopRecord::TooLarge { tag, length, .. })) => {
                            estimated += 1;
                            // 超预算的 heap 段同样是堆字节：漏算它会让预告随
                            // `max_record_size` 档位变化，而对象数与它无关。
                            if matches!(
                                tag,
                                records::TAG_HEAP_DUMP | records::TAG_HEAP_DUMP_SEGMENT
                            ) {
                                heap_bytes += u64::from(length);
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
        issues.extend(budget_forecast(&probe, options, heap_bytes, estimated));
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

/// 入口体检的**预算预告 + 估算口径**（**D-389**）。
///
/// 登记前的现场：同一份 483 228 347 B 的堆，`data inspect` 出 `confidence: HIGH /
/// issues: [] / ready: true`，紧接着 `memory analyze` 给 `PARTIAL_SUCCESS`（rc=17）——
/// 门禁说可用、执行说不可用，两句相反的话分在两个子命令里。
///
/// 缺口不是判定逻辑，是**体检从不把已在手的数字对起来**：`size_bytes` 与
/// `capabilities.requires_index` 同属一份报告，却没有任何一条判据把它们与
/// `memory_limit_bytes` 换算出的索引预算比一比。本函数补的就是这条判据，并顺手
/// 交代 `estimated_records` 的口径（顶层记录 ≠ 对象数，实测差 8.1 倍）。
///
/// 判定只**披露**不改 `ok`：同一份文件在 `--memory-limit 8g` 下全量通过
/// （`records_failed=0`），说明结构上确实可解析，把 `ready` 翻成 false 是另一种失真。
/// 正确的说法是「能解析，但按当前预算会降级，需要 ≥ N 字节」。
fn budget_forecast(
    probe: &detector::Probe,
    options: &ParseOptions,
    heap_bytes: u64,
    estimated: u64,
) -> Vec<ParseIssue> {
    let mut out = Vec::new();
    // 没有堆段就没有索引可言：`HEAD_LEN` 级别的极小输入与纯结构件走这条出口，
    // 不给 0/0 造成的假预告。
    if heap_bytes == 0 {
        return out;
    }
    // 一条 `INSTANCE_DUMP` 的最小长度 = tag 1 + 对象 id + 栈序列号 4 + 类对象 id + 字段区长度 4。
    // 这是对象数的**上界**分母（`idsize` 只来自文件头字段，取不到时按 64 位宽算）。
    let idsize = probe
        .header
        .as_ref()
        .map_or(8, |header| header.identifier_size.bytes() as u64);
    let min_sub = 9 + 2 * idsize;
    let budget = stream::index_budget(options);
    let entry = index::OBJECT_ENTRY_BYTES;
    let typical_objects = heap_bytes / TYPICAL_SUBRECORD_BYTES;
    let worst_objects = heap_bytes / min_sub;
    let need_typical = typical_objects.saturating_mul(entry);
    let need_worst = worst_objects.saturating_mul(entry);

    // 索引预算只吃 `memory_limit_bytes` 的一部分，反推预算时要除回去，
    // 否则给用户的建议值本身就不够（建议 192 MiB 却仍需 192 MiB 索引）。
    let permille = u64::from(u32::try_from(stream::INDEX_BUDGET_PERMILLE).unwrap_or(u32::MAX));
    let suggest = |need: u64| need.saturating_mul(1_000).div_ceil(permille);

    if need_typical > budget {
        out.push(ParseIssue::warning(
            hprof_issue::INDEX_BUDGET_FORECAST,
            format!(
                "堆段声明 {}（按典型子记录 {TYPICAL_SUBRECORD_BYTES} B/条推算约 {typical_objects} 个对象）\
                 需要索引约 {}，超过当前索引预算 {}（= memory_limit_bytes {} 的 {permille}‰）：\
                 二级索引约在 {} 个对象处停插，届时类名反查、按 objId 定位与引用边统计一并降级。\
                 把 memory_limit 提到 ≥ {} 可整份装入索引；按最坏布局（每条子记录都是最小实例，\
                 {worst_objects} 个对象）则需要 {}。",
                mib(heap_bytes),
                mib(need_typical),
                mib(budget),
                mib(options.memory_limit_bytes),
                budget / entry,
                mib(suggest(need_typical)),
                mib(suggest(need_worst)),
            ),
        ));
    } else if need_worst > budget {
        out.push(ParseIssue::info(
            hprof_issue::INDEX_BUDGET_FORECAST,
            format!(
                "堆段声明 {}：按典型子记录长推算索引约 {}，在当前索引预算 {} 之内；\
                 但若该堆以最小实例为主（上界 {worst_objects} 个对象、需 {}），索引仍会停插。\
                 留出的余量只有 {:.1} 倍，属边缘档位。",
                mib(heap_bytes),
                mib(need_typical),
                mib(budget),
                mib(need_worst),
                budget as f64 / need_typical.max(1) as f64,
            ),
        ));
    }

    // 估算口径：顶层记录数与对象数不是一个量级，`confidence: HIGH` 不等于估算精确。
    if typical_objects > estimated.saturating_mul(2) && estimated > 0 {
        out.push(ParseIssue::info(
            hprof_issue::ESTIMATED_RECORDS_TOP_LEVEL_ONLY,
            format!(
                "estimated_records = {estimated} 统计的是**顶层记录**（每个 heap 段算 1 条），\
                 不是对象数也不是子记录数。按堆段 {} 推算对象约 {typical_objects} 个\
                 （上界 {worst_objects}），比该估算高约 {:.1} 倍——容量规划请用对象数口径。",
                mib(heap_bytes),
                typical_objects as f64 / estimated as f64,
            ),
        ));
    }
    out
}

/// 字节数读数：同时给原值与 MiB，避免读者拿 8 位数字自己除错。
fn mib(bytes: u64) -> String {
    format!("{bytes} B（≈{:.1} MiB）", bytes as f64 / 1_048_576.0)
}

// 单元用例模块自带 `#[cfg(test)] mod tests { … }` 外壳（内含 `use super::*`），
// 用 `include!` 拼回 crate 根——与其余四个解析器 crate 逐字同写法。
include!("tests.rs");
