//! collapsed 文本语法层（JPA-07-004 §8.3 第 3/4/5 项、§6.2 未知字段保留）。
//!
//! 本模块**只管语法**：一行是不是 `f1;f2;…;fn <weight>`、权重能不能解出来、
//! 分号深度是多少。帧的语义（Java / native / inline）在 [`crate::frames`]，
//! 采样语义（CPU / wall / alloc）在 [`crate::normalizer`]——三层分开是刻意的，
//! §8.4 明令「采样语义不得按字段名判定」，因此语法层绝不产出语义标签。
//!
//! 权重列的取法只有一条规则：**最后一个空白分隔 token**。理由不是省事，而是
//! async-profiler 的帧名本身可以含空格（`-t` 模式下前导线程名同样含空格），
//! 用第一个空格切会把帧链切成两半；而权重永远是行尾那一列。这条规则的可伪
//! 造性由 [`collapse_line`] 的返回值暴露给调用方：权重原文单独保留，解不出来
//! 就整行按未识别处理，绝不"就近取一个数字"当权重。

use jpa_parser_core::{DataFormat, FormatVersion, VersionSupport};

/// 一行的语法切分结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextLine<'a> {
    /// 行内容（已去行尾 `\r`）
    pub text: &'a str,
    /// 行首偏移
    pub byte_start: u64,
    /// 行末偏移（含行尾换行符）
    pub byte_end: u64,
    /// 行号（从 0 起）
    pub lineno: u64,
}

/// 按 `\n` 切行并给出偏移（与其余解析器同口径：换行符归入本行 `byte_end`）。
pub fn split_lines(text: &str) -> Vec<TextLine<'_>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for (lineno, raw) in text.split('\n').enumerate() {
        let body = raw.strip_suffix('\r').unwrap_or(raw);
        out.push(TextLine {
            text: body,
            byte_start: offset as u64,
            byte_end: (offset + raw.len() + 1).min(text.len()) as u64,
            lineno: lineno as u64,
        });
        offset += raw.len() + 1;
    }
    out
}

/// 权重列的语法形态。
///
/// 只有 `Integer` 与 `Decimal` 两档能进样本记录；`Missing` / `NotNumeric` 一律
/// 按未识别行处理。分档而不是直接 `f64`：collapsed 的权重在 CPU 事件里通常是
/// 纳秒整数，读成浮点后 `1e20` 这类值会静默变成 `inf`，把「权重不可信」这个
/// 事实抹掉。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WeightToken {
    /// 十进制整数（含负号——负值仍是"解出来了"，合法性由语义层判）
    Integer(i64),
    /// 十进制小数
    Decimal(f64),
    /// 有 token 但不是数字（只在帧链已含 `;` 时出现：结构成立、权重坏了）
    NotNumeric,
}

/// collapsed 行的切分结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Collapse<'a> {
    /// 帧链原文片段（自根向下，顺序即栈深顺序）
    pub chain: Vec<&'a str>,
    /// 权重列原文（未裁剪）
    pub weight_raw: &'a str,
    /// 权重语法形态
    pub weight: WeightToken,
    /// 行内是否以 `;` 结尾（`a;b; 3` 这种尾随空帧是坏行，必须可见）
    pub trailing_empty_frame: bool,
    /// 帧链里是否出现空片段（`a;;b 3`）
    pub has_empty_frame: bool,
}

impl<'a> Collapse<'a> {
    /// 栈深度（帧片段数，含空片段）。
    pub fn depth(&self) -> usize {
        self.chain.len()
    }

    /// 权重是否为可直接入账的非负整数。
    pub fn integer_weight(&self) -> Option<u64> {
        match self.weight {
            WeightToken::Integer(value) if value >= 0 => Some(value as u64),
            _ => None,
        }
    }
}

/// 把一行按 collapsed 语法切分。
///
/// 返回 `None` 表示**这行不是 collapsed**（无权重列、权重不是数字、切完帧链为
/// 空）。调用方据此计入「未识别行」，而不是硬凑一条记录。
pub fn collapse_line(text: &str) -> Option<Collapse<'_>> {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let (chain_raw, weight_raw) = trimmed.rsplit_once(char::is_whitespace)?;
    let weight_raw = weight_raw.trim();
    if weight_raw.is_empty() || chain_raw.trim().is_empty() {
        return None;
    }
    let weight = match weight_raw.parse::<i64>() {
        Ok(value) => WeightToken::Integer(value),
        // 科学计数法与 `inf`/`NaN` 一律走 Decimal 分支再由语义层拒：
        // `"inf".parse::<f64>()` 会成功，所以不能因为"能解析"就当成好数据。
        Err(_) => match weight_raw.parse::<f64>() {
            Ok(value) => WeightToken::Decimal(value),
            // 权重列根本不是数字时，分两种情况：帧链含 `;` 是 collapsed 的决定性
            // 结构证据（§6.1 第 1 级），该行确实是一条权重坏了的样本，必须留成
            // `NotNumeric` 交语义层报 `WEIGHT_NOT_SUMMABLE`；而不含 `;` 的两词行
            // （`hello world`）不能排除任何其它格式，按非 collapsed 处理。
            Err(_) if !chain_raw.contains(';') => return None,
            Err(_) => WeightToken::NotNumeric,
        },
    };
    let trailing_empty_frame = chain_raw.ends_with(';');
    let chain: Vec<&str> = chain_raw.split(';').collect();
    let has_empty_frame = chain.iter().any(|frame| frame.is_empty());
    Some(Collapse {
        chain,
        weight_raw,
        weight,
        trailing_empty_frame,
        has_empty_frame,
    })
}

/// 语法层的行分类（`#` 注释与空行不进样本，但注释要留原文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// 空行或只有空白：无语义，跳过
    Blank,
    /// `#` 开头：采集器可能在此写参数，按原文保留
    Comment,
    /// 命中 collapsed 语法
    Collapse,
    /// 未命中任何已知语法
    Foreign,
}

/// 行的语法分类。
pub fn classify_line(text: &str) -> LineKind {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return LineKind::Blank;
    }
    if trimmed.starts_with('#') {
        return LineKind::Comment;
    }
    if collapse_line(trimmed).is_some() {
        return LineKind::Collapse;
    }
    LineKind::Foreign
}

/// 多行 `stack` 形态与 `html` 形态的入口挡板。
///
/// `DataFormat::CpuProfile::extensions()` 登记了 `collapsed` / `stack` / `html`
/// 三个扩展名（`parser-core/src/descriptor.rs:65`），但本轮解析器**只实装
/// collapsed**。这里给出显式的档位说明，让 `ParserDescriptor` 能把「未支持」
/// 写成数据而不是写成沉默——§4.3 能力属实与 JPA-09-005 §4.5 的验收口径都要求
/// 拒绝时有依据可引用（偏差已登记 D-P4-04）。
pub fn variant_support(extension_or_magic: &str) -> (&'static str, VersionSupport) {
    match extension_or_magic {
        "collapsed" => ("collapsed", VersionSupport::Full),
        "stack" => (
            "stack",
            VersionSupport::Unsupported,
            // 多行块状栈的分行规则在不同采集器间不统一，无实测样本前不猜
        ),
        "html" => (
            "html",
            VersionSupport::Unsupported,
            // async-profiler 的 html 自带内嵌 JS 数据，本轮未实装解码
        ),
        // 未知变体一律不认领：返回 `"unknown"` 而不是把入参原样带出，避免签名
        // 上出现生命周期却没有任何调用方需要它。
        _ => ("unknown", VersionSupport::Experimental),
    }
}

/// collapsed 结构的格式版本标识（进溯源，供 §19.2 复核）。
pub fn format_version() -> FormatVersion {
    FormatVersion::opaque("async-profiler/collapsed").with_raw("collapsed-1")
}

/// 本解析器认领的数据格式。
pub const FORMAT: DataFormat = DataFormat::CpuProfile;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weight_is_taken_from_the_last_whitespace_token() {
        // 帧名含空格（`-t` 线程名 / 签名带空格）时，第一个空格切法会切错
        let line = "\"main\" #1;java.lang.Thread.run 42";
        let parsed = collapse_line(line).expect("应能切分");
        assert_eq!(parsed.chain, vec!["\"main\" #1", "java.lang.Thread.run"]);
        assert_eq!(parsed.weight_raw, "42");
        assert_eq!(parsed.integer_weight(), Some(42));
    }

    #[test]
    fn missing_or_non_numeric_weight_is_not_a_collapse() {
        assert!(collapse_line("main;a;b").is_none());
        assert!(collapse_line("   ").is_none());
        assert!(collapse_line("main;a;  ").is_none());
        // 不带 `;` 的两词行不能排除其它格式：整行按非 collapsed 处理
        assert!(collapse_line("hello world").is_none());
        // 带 `;` 的帧链是结构证据，权重坏了也得留成一条样本
        let broken = collapse_line("main;b nope").expect("帧链成立，权重列入 NotNumeric");
        assert_eq!(broken.weight, WeightToken::NotNumeric);
        assert_eq!(broken.integer_weight(), None);
    }

    #[test]
    fn structural_defects_stay_visible_instead_of_being_repaired() {
        let trailing = collapse_line("main;a; 3").unwrap();
        assert!(trailing.trailing_empty_frame);
        assert!(trailing.has_empty_frame);
        let hole = collapse_line("main;;b 3").unwrap();
        assert!(hole.has_empty_frame && !hole.trailing_empty_frame);
    }

    #[test]
    fn fractional_and_infinite_weights_reach_the_semantic_layer_as_decimal() {
        assert!(matches!(
            collapse_line("a;b 1.5").unwrap().weight,
            WeightToken::Decimal(value) if (value - 1.5).abs() < f64::EPSILON
        ));
        // `inf` 能被 f64 解析出来，因此**不能**在这里判为合法；语义层负责拒
        assert!(matches!(
            collapse_line("a;b inf").unwrap().weight,
            WeightToken::Decimal(value) if value.is_infinite()
        ));
        assert_eq!(
            collapse_line("a;b -5").unwrap().weight,
            WeightToken::Integer(-5)
        );
    }

    #[test]
    fn line_classification_separates_blank_comment_and_foreign() {
        assert_eq!(classify_line(""), LineKind::Blank);
        assert_eq!(classify_line("# Event type: cpu"), LineKind::Comment);
        assert_eq!(classify_line("main;a 1"), LineKind::Collapse);
        assert_eq!(
            classify_line("java.lang.Thread.State: RUNNABLE"),
            LineKind::Foreign
        );
    }

    #[test]
    fn unimplemented_variants_are_declared_not_silently_accepted() {
        assert_eq!(variant_support("collapsed").1, VersionSupport::Full);
        assert_eq!(variant_support("html").1, VersionSupport::Unsupported);
        assert_eq!(variant_support("stack").1, VersionSupport::Unsupported);
    }

    #[test]
    fn split_lines_keeps_offsets_contiguous() {
        let text = "a 1\nb 2\nc 3";
        let lines = split_lines(text);
        assert_eq!(lines.len(), 3);
        assert_eq!((lines[0].byte_start, lines[0].byte_end), (0, 4));
        assert_eq!((lines[1].byte_start, lines[1].byte_end), (4, 8));
        assert_eq!(lines[2].byte_start, 8);
        for pair in lines.windows(2) {
            assert_eq!(pair[0].byte_end, pair[1].byte_start, "行区间必须首尾相接");
        }
    }
}
