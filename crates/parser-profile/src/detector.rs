//! 六级识别（JPA-07-004 §6.1）的 Profile 实现。
//!
//! collapsed 是**纯文本、无 magic、无 header** 的格式，因此第 1~3 级（文件头
//! 魔数、显式声明、结构声明）里只有「结构证据」这一条具备决定性。本模块把
//! 决定性判据写死成三个可复核的计数，而不是一句「看起来像」：
//!
//! 1. 采样窗口内**至少 3 行**命中 [`collapse_line`]；
//! 2. 命中行占**非空非注释行**的 **90% 以上**（残留行按未识别处理并留原文）；
//! 3. 命中行的帧深度**都在 1..=MAX_DEPTH** 且**没有空片段**——分号结构一致。
//!
//! 三条同时满足给 [`DetectEvidence::Structure`]（决定性）；只满足 1、2 里的一部分
//! 给 [`DetectEvidence::Content`] 并附 `ONLY_SECONDARY_EVIDENCE` 警告（§6.1 末句：
//! 非决定性证据必须可见）。第 4 级扩展名只做**佐证**：`.collapsed` 能把实验档位
//! 抬到兼容，但永远不能把 0 命中抬成识别成功——那会让 CSV 被当成 CPU Profile。

use crate::grammar::{classify_line, collapse_line, split_lines, LineKind};
use jpa_parser_core::detector::detect_issue;
use jpa_parser_core::{
    issue_codes, DataFormat, DetectEvidence, DetectionResult, FormatVersion, ParseIssue,
    VersionSupport,
};

/// 单条链允许的最大帧深度。
///
/// 取 4096 而不是 `u32::MAX`：深栈是真实存在的（GD-P12 有 50 层，递归场景可以
/// 上千层），但超过几千层的行只可能是**整份文件被当成一帧**（缺少分号或权重列
/// 的误切），继续收会让一条坏行吃光内存上界（§17.3）。
pub const MAX_DEPTH: usize = 4096;

/// 判定为决定性所需的最少命中行数。
pub const MIN_DECISIVE_LINES: u64 = 3;

/// 判定为决定性所需的最小命中比例（千分比，避免浮点）。
pub const MIN_HIT_PERMILLE: u32 = 900;

/// 结构探测的原始计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Probe {
    /// 采样窗口内的非空非注释行数
    pub considered: u64,
    /// 命中 collapsed 语法的行数
    pub matched: u64,
    /// 命中行里的最大帧深度
    pub depth_max: usize,
    /// 命中行里的最小帧深度
    pub depth_min: usize,
    /// 命中行的权重合计（仅整数权重参与）
    pub weight_total: u64,
    /// 含空帧片段（`a;;b`）或尾随分号的命中行数
    pub malformed_structure: u64,
    /// 命中但权重解不出为合法非负整数的行数
    pub bad_weight: u64,
    /// 采样窗口内出现的注释行数
    pub comments: u64,
}

impl Probe {
    /// 命中比例（千分比，四舍五入）。
    pub fn permille(&self) -> u32 {
        if self.considered == 0 {
            return 0;
        }
        let scaled = self.matched.saturating_mul(1000);
        ((scaled + self.considered / 2) / self.considered)
            .try_into()
            .unwrap_or(1000u32)
    }

    /// 分号结构是否一致：命中行里没有任何空帧片段。
    ///
    /// 这是 §6.1「决定性证据」里「分号深度一致」那一半的可执行形式。另一半
    /// （深度落在合法区间）由 [`Probe::depths_plausible`] 给出。
    pub const fn structure_consistent(&self) -> bool {
        self.malformed_structure == 0
    }

    /// 帧深度是否全部落在 `1..=MAX_DEPTH`。
    pub const fn depths_plausible(&self) -> bool {
        self.matched == 0 || (self.depth_min >= 1 && self.depth_max <= MAX_DEPTH)
    }

    /// 是否构成决定性证据（三条件全中）。
    pub fn is_decisive(&self) -> bool {
        self.matched >= MIN_DECISIVE_LINES
            && self.permille() >= MIN_HIT_PERMILLE
            && self.structure_consistent()
            && self.depths_plausible()
    }

    /// 是否值得继续（哪怕只有次要证据）。
    pub fn has_secondary_evidence(&self) -> bool {
        self.matched >= 1 && self.permille() >= 500 && self.depths_plausible()
    }

    /// 拒绝理由（`None` 表示可以认领）。
    ///
    /// 把理由做成数据而不是日志文本，是为了让 `ParserError::InvalidFormat` 与
    /// §6.2 的「结构不兼容必须拒绝」能引用同一句话，避免报错口径和判定口径分叉。
    pub fn rejection(&self) -> Option<String> {
        if self.considered == 0 {
            return Some("采样窗口内没有非空非注释行，无从判定".to_string());
        }
        if self.matched == 0 {
            return Some(format!(
                "{} 行里没有一行符合 `f1;f2;…;fn <weight>` 结构（§6.1 证据不足）",
                self.considered
            ));
        }
        if !self.depths_plausible() {
            return Some(format!(
                "命中行帧深度 {}..{} 超出合法区间 1..={MAX_DEPTH}，疑似把整行当成了单个帧",
                self.depth_min, self.depth_max
            ));
        }
        if self.permille() < 500 {
            return Some(format!(
                "仅 {}/{} 行符合结构（命中率 {}‰），多数行不是 collapsed",
                self.matched,
                self.considered,
                self.permille()
            ));
        }
        None
    }
}

/// 对文本前若干行做结构探测。
///
/// `limit` 是采样窗口行数；传 `usize::MAX` 表示全量。识别阶段只应该传窗口值
/// （默认 256 行），全量扫描会让 `detect` 的代价随文件大小线性增长——§7 要求
/// 识别是便宜的预检。
pub fn probe(text: &str, limit: usize) -> Probe {
    let mut out = Probe::default();
    for line in split_lines(text) {
        if (line.lineno as usize) >= limit {
            break;
        }
        match classify_line(line.text) {
            LineKind::Blank => continue,
            LineKind::Comment => {
                out.comments += 1;
                continue;
            }
            LineKind::Foreign => {
                out.considered += 1;
                continue;
            }
            LineKind::Collapse => {}
        }
        out.considered += 1;
        let Some(collapse) = collapse_line(line.text.trim()) else {
            continue;
        };
        out.matched += 1;
        let depth = collapse.chain.len();
        out.depth_max = out.depth_max.max(depth);
        out.depth_min = if out.depth_min == 0 {
            depth
        } else {
            out.depth_min.min(depth)
        };
        if collapse.has_empty_frame || collapse.trailing_empty_frame {
            out.malformed_structure += 1;
        }
        match collapse.integer_weight() {
            Some(weight) => out.weight_total = out.weight_total.saturating_add(weight),
            None => out.bad_weight += 1,
        }
    }
    out
}

/// 命中扩展名时给出的档位（第 4 级证据：只能佐证，不能翻案）。
pub fn extension_hint(label: &str) -> Option<&'static str> {
    let lower = label.to_ascii_lowercase();
    for ext in ["collapsed", "stack", "html"] {
        if lower.ends_with(&format!(".{ext}")) {
            return Some(match ext {
                "collapsed" => "collapsed",
                _ => "declared-other",
            });
        }
    }
    None
}

/// 由探测结果构造识别结论。
///
/// 调用方必须先确认 [`Probe::rejection`] 为 `None`；这里再判一次是为了让
/// 「跳过识别直接 parse」这条路不可能绕过 §6.1 的证据门。
pub fn decide(probe: Probe, hint: Option<&str>) -> DetectionResult {
    let decisive = probe.is_decisive();
    let mut issues = Vec::new();
    if !decisive {
        issues.push(ParseIssue::warning(
            detect_issue::ONLY_SECONDARY_EVIDENCE,
            format!(
                "结构证据不具决定性：命中 {}/{} 行（{}‰），深度 {}..{}，坏结构 {} 行",
                probe.matched,
                probe.considered,
                probe.permille(),
                probe.depth_min,
                probe.depth_max,
                probe.malformed_structure
            ),
        ));
    }
    if probe.bad_weight > 0 {
        issues.push(ParseIssue::warning(
            issue_codes::INVALID_RECORD_LENGTH,
            format!(
                "{} 行的权重列不是非负整数，已按残缺样本处理",
                probe.bad_weight
            ),
        ));
    }
    if probe.structure_consistent() && decisive {
        // 结构一致是 collapsed 认领的正面证据，写进 info 供审计复核
        issues.push(ParseIssue::info(
            issue_codes::MISSING_REQUIRED_FIELD,
            "collapsed 文本不携带采样事件类型与权重单位，二者必须来自外部声明（§8.4）".to_string(),
        ));
    }
    let support = match (decisive, hint) {
        (true, Some("collapsed")) => VersionSupport::Full,
        (true, _) => VersionSupport::Compatible,
        (false, _) => VersionSupport::Experimental,
    };
    DetectionResult {
        format: DataFormat::CpuProfile,
        evidence: if decisive {
            DetectEvidence::Structure
        } else {
            DetectEvidence::Content
        },
        version: Some(FormatVersion::opaque("async-profiler/collapsed")),
        support,
        issues,
        // collapsed 文本不携带采样时刻；事件时间只能来自外部声明（§8.4）
        source_timestamp_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CPU: &str = "main;a;b;c 10\nmain;a;b;d 5\nmain;a;e 3\nmain 1\n";

    #[test]
    fn well_formed_collapsed_is_decisive() {
        let probe = probe(CPU, 256);
        assert_eq!(probe.considered, 4);
        assert_eq!(probe.matched, 4);
        assert_eq!(probe.weight_total, 19);
        assert_eq!((probe.depth_min, probe.depth_max), (1, 4));
        assert!(probe.structure_consistent() && probe.depths_plausible());
        assert!(probe.is_decisive());
        assert_eq!(probe.rejection(), None);
        let verdict = decide(probe, Some("collapsed"));
        assert_eq!(verdict.evidence, DetectEvidence::Structure);
        assert_eq!(verdict.support, VersionSupport::Full);
    }

    #[test]
    fn foreign_text_is_rejected_with_a_citable_reason() {
        let thread_dump = "\"main\" #1 prio=5 os_prio=0 tid=0x1 nid=0x2 runnable\n\
                           java.lang.Thread.State: RUNNABLE\n\tat A.a(A.java:1)\n";
        let probe = probe(thread_dump, 256);
        assert_eq!(probe.matched, 0);
        let reason = probe.rejection().expect("必须给出拒绝理由");
        assert!(reason.contains("f1;f2"), "{reason}");
    }

    #[test]
    fn only_the_secondary_evidence_level_does_not_claim_decisive() {
        // 2 行命中（少于 MIN_DECISIVE_LINES）：形状对，但证据不具决定性
        let probe = probe("main;a 1\nmain;b 2\n", 256);
        assert_eq!(probe.matched, 2);
        assert!(!probe.is_decisive());
        assert!(probe.has_secondary_evidence());
        let verdict = decide(probe, None);
        assert_eq!(verdict.evidence, DetectEvidence::Content);
        assert_eq!(verdict.support, VersionSupport::Experimental);
        assert!(verdict.should_parse(), "次要证据仍可解析，但必须带警告");
        assert_ne!(
            verdict.evidence,
            DetectEvidence::Structure,
            "次要证据不得伪装结构定性"
        );
    }

    #[test]
    fn mostly_foreign_content_never_gets_claimed() {
        // CSV：权重列能解析成整数，但多数行不符合结构
        let csv = "a,b,c,d\n1,2,3,4\n5,6,7,8\n9,10,11,12\n13,14,15,16\n";
        let probe = probe(csv, 256);
        assert!(probe.rejection().is_some(), "CSV 不得被认领为 collapsed");
        assert!(!probe.has_secondary_evidence());
    }

    #[test]
    fn empty_frames_break_structure_consistency() {
        let probe = probe("main;;b 3\nmain;a; 4\nx;y;z 5\nw 6\n", 256);
        assert_eq!(probe.malformed_structure, 2);
        assert!(!probe.structure_consistent());
        assert!(!probe.is_decisive(), "分号结构不一致时不得判决定性");
    }

    #[test]
    fn absurd_depth_is_refused_instead_of_eating_the_memory_budget() {
        let monster = format!("{} 1", vec!["f".repeat(8); MAX_DEPTH + 2].join(";"));
        let probe = probe(&monster, 256);
        assert!(probe.depth_max > MAX_DEPTH);
        assert!(!probe.depths_plausible());
        assert!(probe.rejection().unwrap().contains("超出合法区间"));
    }

    #[test]
    fn comments_and_blanks_do_not_dilute_the_hit_ratio() {
        let text = "# Event type: cpu\n\nmain;a 1\n\n# interval: 10ms\nmain;b 2\nmain;c 3\n";
        let probe = probe(text, 256);
        assert_eq!(probe.comments, 2);
        assert_eq!(probe.considered, 3, "注释与空行不进分母");
        assert_eq!(probe.permille(), 1000);
        assert!(probe.is_decisive());
    }

    #[test]
    fn non_numeric_weight_is_counted_as_bad_weight_not_as_zero() {
        let probe = probe("main;a 1\nmain;b nan\nmain;c 3\nmain;d 4\n", 256);
        assert_eq!(probe.matched, 4);
        assert_eq!(probe.bad_weight, 1);
        assert_eq!(probe.weight_total, 8);
        let verdict = decide(probe, Some("collapsed"));
        assert!(verdict
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::INVALID_RECORD_LENGTH));
    }

    #[test]
    fn extension_hint_only_corroborates() {
        assert_eq!(extension_hint("out.collapsed"), Some("collapsed"));
        assert_eq!(extension_hint("OUT.HTML"), Some("declared-other"));
        assert_eq!(extension_hint("recording.jfr"), None);
        // 扩展名叫 collapsed 但内容不像：第 4 级证据不许翻案
        let probe = probe("hello world\nsecond line\nthird line\n", 256);
        assert!(probe.rejection().is_some());
    }

    #[test]
    fn sample_window_limit_bounds_the_scan() {
        let text = "main;a 1\nmain;b 2\nmain;c 3\nmain;d 4\nmain;e 5\n";
        let probe = probe(text, 3);
        assert_eq!(probe.considered, 3);
        assert_eq!(probe.matched, 3);
        assert!(probe.is_decisive());
    }

    #[test]
    fn empty_input_has_no_evidence_at_all() {
        let probe = probe("", 256);
        assert_eq!(probe, Probe::default());
        assert!(probe.rejection().unwrap().contains("没有非空非注释行"));
    }

    #[test]
    fn decided_format_is_the_registered_one() {
        let verdict = decide(probe(CPU, 256), Some("collapsed"));
        assert_eq!(verdict.format, DataFormat::CpuProfile);
    }
}
