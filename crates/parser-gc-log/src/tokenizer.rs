//! §9.3 阶段 3 Tokenization：装饰器前缀、标签、行切片，只切字段不判语义。

use crate::timeconv::parse_relative_seconds_ns;
use std::borrow::Cow;

/// 一行原始日志：字节区间 + 行号 + 文本（Tokenization 阶段的唯一产物）。
#[derive(Debug, Clone)]
pub struct Line<'a> {
    /// 行号（从 0 起，与 §13.2 的 `record_index` 同口径）
    pub lineno: usize,
    /// 起始字节偏移
    pub byte_start: u64,
    /// 结束字节偏移（含换行符）
    pub byte_end: u64,
    /// 行文本（非 UTF-8 时 lossy 转换，但字节偏移仍指向原始数据）
    pub text: Cow<'a, str>,
}

/// 装饰器切分结果（阶段 3 的行内产物）。
#[derive(Debug, Clone, Default)]
pub(crate) struct Decorators<'a> {
    pub(crate) wall: Option<&'a str>,
    pub(crate) uptime_ns: Option<i64>,
    pub(crate) level: Option<&'a str>,
    pub(crate) tags: Option<&'a str>,
    pub(crate) message: &'a str,
    /// 无法归类的装饰器字段（§6.2：未知字段不得静默丢弃）
    pub(crate) extra: Vec<&'a str>,
}

/// 切 `[墙钟][单调][级别][标签] 正文`。
///
/// 装饰器**顺序可变、宽度会被填充**（`[info ]`、`[gc          ]`），因此按内容
/// 分类而不是按位置取值；无法归类的字段保留进 `extra`。
pub(crate) fn split_decorators(line: &str) -> Option<Decorators<'_>> {
    let mut rest = line;
    let mut fields: Vec<&str> = Vec::with_capacity(4);
    while let Some(stripped) = rest.strip_prefix('[') {
        let at = stripped.find(']')?;
        fields.push(&stripped[..at]);
        rest = &stripped[at + 1..];
    }
    if fields.is_empty() {
        return None;
    }
    let mut out = Decorators {
        message: rest.trim(),
        ..Default::default()
    };
    for field in fields {
        let value = field.trim();
        if value.is_empty() {
            continue;
        }
        if out.wall.is_none() && value.contains('-') && value.contains(':') {
            out.wall = Some(value);
            continue;
        }
        if out.uptime_ns.is_none() && parse_relative_seconds_ns(value).is_some() {
            out.uptime_ns = parse_relative_seconds_ns(value);
            continue;
        }
        if out.level.is_none() && is_level(value) {
            out.level = Some(value);
            continue;
        }
        if out.tags.is_none() {
            out.tags = Some(value);
            continue;
        }
        out.extra.push(value);
    }
    if out.wall.is_none() && out.uptime_ns.is_none() && out.tags.is_none() {
        return None;
    }
    Some(out)
}

/// JDK 统一日志的六个级别词。
fn is_level(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "trace" | "debug" | "info" | "warning" | "error" | "off"
    )
}

/// 标签归类（§9.2 解析目标的分派依据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagKind {
    /// `[gc]` 主标签（周期收尾行）
    Gc,
    /// `[gc,start]` 周期开始
    GcStart,
    /// `[gc,init]` 初始化元数据
    GcInit,
    /// `[safepoint]`
    Safepoint,
    /// 其它 `gc,*` 明细标签
    GcDetail,
    /// 与 GC 无关
    Other,
}

impl TagKind {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            TagKind::Gc => "GC",
            TagKind::GcStart => "GC_START",
            TagKind::GcInit => "GC_INIT",
            TagKind::Safepoint => "SAFEPOINT",
            TagKind::GcDetail => "GC_DETAIL",
            TagKind::Other => "OTHER",
        }
    }

    /// 按标签原文归类。子标签（`gc,start`、`gc,heap`…）优先于裸 `gc`。
    pub fn classify(tags: Option<&str>) -> TagKind {
        let Some(tags) = tags else {
            return TagKind::Other;
        };
        // Unified Logging 的标签栏是逗号分隔的**原子标签集**：`gc,start` 拆成
        // `gc` + `start`。直接把整串当枚举值匹配会把 `gc,start` 误归为 `gc,heap`，
        // 整个周期合并机制就会失效。
        let parts: Vec<&str> = tags
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.contains(&"safepoint") {
            return TagKind::Safepoint;
        }
        if !parts.contains(&"gc") {
            return TagKind::Other;
        }
        if parts.contains(&"start") {
            return TagKind::GcStart;
        }
        if parts.contains(&"init") {
            return TagKind::GcInit;
        }
        if parts.len() == 1 {
            TagKind::Gc
        } else {
            // `gc,heap` / `gc,task` / `gc,phases` / `gc,metaspace` …
            TagKind::GcDetail
        }
    }
}

/// 非 UTF-8 行按 lossy 转换，字节偏移仍指向原始数据（可复核）。
pub(crate) fn to_cow(raw: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(raw) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(String::from_utf8_lossy(raw).into_owned()),
    }
}
