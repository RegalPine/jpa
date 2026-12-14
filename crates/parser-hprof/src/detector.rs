//! 六级格式识别（`JPA-07-004` §6.1、§6.2；`JPA-03-007` §3.2、§3.3）。
//!
//! ## 证据分级与「只按结构认领」
//!
//! `JPA-07-004` §6.1 把识别证据分六级：魔数 → 结构 → 头字段 → 版本字段 → 内容特征
//! → 扩展名。HPROF 的运气很好，前三级都是**决定性**的：
//!
//! | 级 | 证据 | 本模块的判据 |
//! |---|---|---|
//! | 1 | 文件头魔数 | `JAVA PROFILE 1.0.` + 版本尾 + NUL |
//! | 2 | 结构特征 | 首条顶层记录是 `u1 tag + u4 delta + u4 length`，声明长度落在合理区间内 |
//! | 3 | 头字段 | `identifier_size ∈ {4, 8}` |
//! | 4 | 版本字段 | 版本尾 ∈ {0,1,2,3}；其中 3 只出现在规范文本，JDK 不产出 |
//! | 5 | 内容特征 | 首条记录的 tag 是已登记的顶层 tag |
//! | 6 | 扩展名 | **只作辅助线索**：`descriptor.rs` 登记了 `.hprof`，但扩展名不能单独撑起一次认领 |
//!
//! 因此本模块**不会**因为文件名是 `java.hprof` 就认领一份 JFR；反过来，一份改了名
//! 的真实 dump 仍会被认领（并在扩展名不符时留一条 `EXTENSION_MISMATCH` 提示）。
//! 与 P4 的 `DataFormat::CpuProfile`（入口文档 **D-P4-04**）同一条纪律。
//!
//! ## 三条决定性证据齐全才升档，不齐只降档不拒绝
//!
//! [`Probe::decisive`] 要求魔数 + `identifier_size` + 首记录结构 + 已确认版本尾**四项**
//! 同时成立。任一不成立时结论是「按 [`VersionSupport::Experimental`] 处理」而不是
//! 「拒绝认领」：`JPA-07-004` §6.2 原文规定未登记的版本按实验性处理，直接拒绝会让
//! 一份 `1.0.9` 的真实 dump 在导入链上表现为「未知格式」，把可诊断的问题变成
//! 找不到解析器。降档信息以 `UNSUPPORTED_VERSION` / `HEADER_ONLY_EVIDENCE` 两条
//! issue 显式带出，绝不静默。
//!
//! ## 为什么拒绝时返回 `InvalidFormat` 而不是报错
//!
//! 注册表把每个解析器都问一遍，`InvalidFormat` 表示「这一票我不投」，detector 丢弃
//! 而不计失败；写成 `Io`/`UnsupportedVersion` 会让每一次非 HPROF 导入都带上一条
//! 假失败记录（`JPA-07-004` §6.3）。但 `identifier_size` 非法是例外——那一票**已经**
//! 认下这是 HPROF，只是解析不了，因此走 `UnsupportedVersion`（失败票，符合事实）。

use std::io::Cursor;

use jpa_parser_core::detector::detect_issue;
use jpa_parser_core::{
    issue_codes, DetectEvidence, DetectionResult, FormatVersion, ParseIssue, VersionSupport,
};

use crate::records::{read_header, tag_name, FileHeader};
use crate::{hprof_issue, HprofHeaderVersion, ParserError, HPROF_FORMAT};

/// 识别一次需要读入的头部字节数。
///
/// 24 字节刚好覆盖「最长魔数 19 + NUL + u4 宽度 + u8 时间戳」，但要给出第 2 级
/// 证据还必须读到**首条记录的 9 字节头**，因此取 64 字节——仍然是常数级读取，
/// 不构成 `JPA-03-007` §6.3 禁止的「整文件读入」。
pub const DETECT_HEAD_BYTES: usize = 64;

/// 单条顶层记录声明长度的可信上界（1 GiB）。
///
/// `HEAP_DUMP` 段可以很大（JDK 9+ 按段写，段长常见 MB 级），因此不能用「头部窗口
/// 剩余量」来判不合理——那会把真实的大堆 dump 误判成非 HPROF。只有超出 1 GiB 或
/// 逼近 `u32::MAX` 的量级才只可能是「把文本字节误当成 9 字节头」（POC-04 的畸形件
/// 声明 `0xFFFFFFFF`，正是靠这条判负的）。
pub const MAX_PLAUSIBLE_RECORD_LEN: u32 = 1 << 30;

/// 首条顶层记录给出的第 2/5 级证据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRecordEvidence {
    /// tag 已登记，且声明长度在合理区间内
    Consistent {
        /// 原始 tag
        tag: u8,
        /// 声明长度
        length: u32,
    },
    /// tag 未登记：仍证明「这里是一条 9 字节头 + 声明长度的记录」（§3.4 第 5 条）
    UnknownTag {
        /// 原始 tag
        tag: u8,
        /// 声明长度
        length: u32,
    },
    /// 头部字节不够读完记录头（极小输入，例如只有魔数）
    Absent,
    /// 声明长度大到离谱：结构证据不成立
    Implausible {
        /// 原始 tag
        tag: u8,
        /// 声明长度
        length: u32,
    },
}

impl FirstRecordEvidence {
    /// 结构证据是否成立。
    pub const fn is_structural(&self) -> bool {
        matches!(
            self,
            FirstRecordEvidence::Consistent { .. } | FirstRecordEvidence::UnknownTag { .. }
        )
    }
}

/// 一次识别探针的完整结论（四段证据 + 拒绝理由）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// 第 1/3 级：文件头（魔数 + identifier size + 时间戳）
    pub header: Option<FileHeader>,
    /// 第 4 级：已确认的文件头版本；`None` = 版本尾不在 1.0.0~1.0.3 内
    pub header_version: Option<HprofHeaderVersion>,
    /// 第 1 级失败的具体原因（`None` = 魔数成立）
    pub magic_error: Option<&'static str>,
    /// 第 2/5 级：首条记录
    pub first_record: FirstRecordEvidence,
}

impl Probe {
    /// 在一段头部字节上跑四级证据。输入可以短到 0 字节——**任何长度都不 panic**。
    pub fn run(head: &[u8]) -> Self {
        let mut reader = Cursor::new(head);
        match read_header(&mut reader) {
            Ok(header) => {
                let body_start = header.body_start;
                let header_version = HprofHeaderVersion::from_head(head);
                Self {
                    first_record: probe_first_record(head, body_start),
                    header: Some(header),
                    header_version,
                    magic_error: None,
                }
            }
            Err(halt) => Self {
                header: None,
                header_version: None,
                first_record: FirstRecordEvidence::Absent,
                magic_error: Some(match halt {
                    crate::identifier::Halt::Invalid { what, .. } => what,
                    // 只读到一半（含「连魔数都没读满」）统一按截断处理
                    _ => "truncated-header",
                }),
            },
        }
    }

    /// 拒绝理由；`None` = 可以认领。
    ///
    /// 只有「第 1 级不成立」才拒绝：identifier size 非法属于「已识别但无法解析」，
    /// 走 `UnsupportedVersion` 而不是「这不是 HPROF」（§6.2 的两条结论不同）。
    pub fn rejection(&self) -> Option<&'static str> {
        self.magic_error
    }

    /// 决定性证据是否齐全（魔数 + 已确认版本尾 + 头字段 + 结构）。
    ///
    /// `identifier_size ∈ {4,8}` 已由 [`read_header`] 把关——它在宽度非法时直接返回
    /// [`crate::identifier::Halt::Invalid`]，所以 `header.is_some()` 即蕴含该条成立。
    pub fn decisive(&self) -> bool {
        self.header_version.is_some() && self.first_record.is_structural()
    }

    /// 证据等级：能拿到第 1 级就用第 1 级（§6.1 的优先级）。
    pub fn evidence(&self) -> DetectEvidence {
        if self.header.is_some() {
            DetectEvidence::Magic
        } else {
            DetectEvidence::Content
        }
    }

    /// 版本档位。
    ///
    /// `1.0.0` ~ `1.0.2` 有 POC-04 的真实双臂与合成件覆盖 ⇒ `Full`；
    /// `1.0.3` 只在规范文本里出现、无实测样本 ⇒ `Experimental`；
    /// 决定性证据不全 ⇒ `Experimental`（§6.2 末段）。
    pub fn support(&self) -> VersionSupport {
        match (self.decisive(), self.header_version) {
            (false, _) => VersionSupport::Experimental,
            (true, Some(version)) if version.minor >= 3 => VersionSupport::Experimental,
            (true, Some(_)) => VersionSupport::Full,
            (true, None) => VersionSupport::Unsupported,
        }
    }

    /// 已确认版本尾对应的次版本号。
    pub fn minor(&self) -> Option<u8> {
        self.header_version.map(|version| version.minor)
    }

    /// 统一版本模型：已确认档位带数值，未确认档位只留原文（不许伪造版本号）。
    pub fn format_version(&self) -> Option<FormatVersion> {
        match (self.header_version, self.header.as_ref()) {
            (Some(version), _) => Some(version.as_format_version()),
            (None, Some(header)) => Some(FormatVersion::opaque(header.format.clone())),
            (None, None) => None,
        }
    }

    /// 识别阶段的问题清单。
    pub fn issues(&self) -> Vec<ParseIssue> {
        let mut issues = Vec::new();
        if self.header.is_none() {
            return issues;
        }
        if !self.first_record.is_structural() {
            issues.push(ParseIssue::warning(
                detect_issue::ONLY_SECONDARY_EVIDENCE,
                format!(
                    "魔数成立但首条记录的结构证据不成立（{:?}）：结果可能被标 PARTIAL",
                    self.first_record
                ),
            ));
        }
        if self.header_version.is_none() {
            issues.push(ParseIssue::warning(
                issue_codes::UNSUPPORTED_VERSION,
                format!(
                    "文件头版本串 `{}` 不在已确认集合 1.0.0~1.0.3 内，按实验性档位处理",
                    self.header
                        .as_ref()
                        .map(|header| header.format.as_str())
                        .unwrap_or_default()
                ),
            ));
        }
        issues
    }

    /// 落成统一识别结果。
    ///
    /// 文件头时间戳随结论一起透出（`JPA-07-004` §8 Header）：多份 dump 的采集
    /// 时序还原只能靠这个字段，文件名里的时刻是写入侧命名、不保证可靠。
    pub fn detection(&self) -> DetectionResult {
        DetectionResult {
            format: HPROF_FORMAT,
            evidence: self.evidence(),
            version: self.format_version(),
            support: self.support(),
            issues: self.issues(),
            source_timestamp_ms: self.header.as_ref().map(|header| header.timestamp_ms),
        }
    }
}

/// 在头部窗口里读首条顶层记录的头，给出第 2/5 级证据。
fn probe_first_record(head: &[u8], body_start: u64) -> FirstRecordEvidence {
    let Some(start) = usize::try_from(body_start).ok() else {
        // 偏移超出 usize（32 位平台上的畸形值）：结构证据不成立，不 panic
        return FirstRecordEvidence::Absent;
    };
    if head.len() < start + 9 {
        return FirstRecordEvidence::Absent;
    }
    let tag = head[start];
    let length = u32::from_be_bytes([
        head[start + 5],
        head[start + 6],
        head[start + 7],
        head[start + 8],
    ]);
    // delta 在 length 之前（§3.2），偏移 1..5 不参与判定：它是「距 dump 开始的毫秒数」，
    // 任何 u32 取值都合法，拿它做合理性检查会误杀长耗时 dump。
    if length > MAX_PLAUSIBLE_RECORD_LEN {
        return FirstRecordEvidence::Implausible { tag, length };
    }
    if tag_name(tag).starts_with("UNKNOWN_") {
        FirstRecordEvidence::UnknownTag { tag, length }
    } else {
        FirstRecordEvidence::Consistent { tag, length }
    }
}

/// 便捷入口：头部字节 + 可选扩展名提示 → 统一识别结果。
///
/// 扩展名提示只在**已经**由结构证据认领后才用来记 `EXTENSION_MISMATCH`；
/// 没有结构证据时不参与判定（§6.1 第 6 级「只能作辅助线索」）。
pub fn decide(head: &[u8], extension_hint: Option<&str>) -> Result<DetectionResult, ParserError> {
    let probe = Probe::run(head);
    if let Some(reason) = probe.rejection() {
        return Err(match reason {
            "identifier-size-not-4-or-8" => ParserError::UnsupportedVersion(
                "识别为 HPROF，但 identifier size 既不是 4 也不是 8：宽度未知则无法遍历记录（§3.3）"
                    .to_string(),
            ),
            other => ParserError::InvalidFormat(format!("文件头不是合法的 HPROF 头（{other}）")),
        });
    }
    let mut detection = probe.detection();
    if let Some(extension) = extension_hint {
        if !extension.eq_ignore_ascii_case("hprof") {
            detection.issues.push(ParseIssue::info(
                detect_issue::EXTENSION_MISMATCH,
                format!(
                    "扩展名 `.{extension}` 与文件头证据不符，本结论以文件头为准（§6.1 第 6 级）"
                ),
            ));
        }
    }
    if !probe.decisive() {
        detection.issues.push(ParseIssue::info(
            hprof_issue::HEADER_ONLY_EVIDENCE,
            "只有文件头魔数可用，首条记录的结构证据缺失：按实验性档位解析",
        ));
    }
    Ok(detection)
}
