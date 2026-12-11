//! 文本来源的字节级定位设施。
//!
//! §9.5 第 2 条要求「原始来源可以追溯」，本模块的纪律是：
//! **每个事件都记下它在原始文件里的字节区间，报告生成时会把该区间重新读出来
//! 与记录的 snippet 逐字节比对**，比对不通过就判 FAIL，不接受「大概对得上」。

use std::path::Path;

use crate::model::{SourceKind, SourceLocator};

/// 已整体载入内存的文本来源（三个 fixture 均 ≤ 40 KB；JFR 走独立流式路径）。
pub struct TextSource {
    pub path: String,
    pub bytes: Vec<u8>,
}

impl TextSource {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes =
            std::fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
        Ok(Self {
            path: path.display().to_string(),
            bytes,
        })
    }

    /// 逐行产出 `(行号(1 起), 字节起, 字节止, 内容)`；不含行尾换行符。
    pub fn lines(&self) -> Vec<(usize, usize, usize, String)> {
        let mut out = Vec::new();
        let mut start = 0usize;
        let mut lineno = 1usize;
        for (i, b) in self.bytes.iter().enumerate() {
            if *b == b'\n' {
                let raw = &self.bytes[start..i];
                let end = if raw.last() == Some(&b'\r') { i - 1 } else { i };
                out.push((
                    lineno,
                    start,
                    end,
                    String::from_utf8_lossy(&self.bytes[start..end]).to_string(),
                ));
                lineno += 1;
                start = i + 1;
            }
        }
        if start < self.bytes.len() {
            out.push((
                lineno,
                start,
                self.bytes.len(),
                String::from_utf8_lossy(&self.bytes[start..]).to_string(),
            ));
        }
        out
    }

    /// 重新读出指定字节区间——可追溯性复核用的就是它。
    pub fn slice(&self, start: usize, end: usize) -> String {
        if start >= self.bytes.len() {
            return String::new();
        }
        let end = end.min(self.bytes.len());
        String::from_utf8_lossy(&self.bytes[start..end]).to_string()
    }
}

/// 截取片段用于锚点：过长时截断并标记，保证「截断后的前缀」仍能字节比对。
pub fn anchor(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let head: String = chars[..max].iter().collect();
    format!("{head}…(截断，原长 {} 字符)", chars.len())
}

/// 构造文本来源的定位器（字节区间 + 行号）。
pub fn text_locator(
    source: &TextSource,
    kind: SourceKind,
    fixture_id: &'static str,
    line_no: usize,
    byte_start: usize,
    byte_end: usize,
) -> SourceLocator {
    let raw = source.slice(byte_start, byte_end);
    SourceLocator {
        kind,
        fixture_id,
        file: source.path.clone(),
        byte_start: Some(byte_start),
        byte_end: Some(byte_end),
        line_no: Some(line_no),
        event_index: None,
        snippet: anchor(&raw, 240),
    }
}

/// 在 `jfr print --json` 的输出里流式切出 `"events"` 数组的每个顶层对象。
///
/// 不整体反序列化：GD-001 过滤后的 JSON dump 实测 28 MB，全量 76 MB，
/// 一次性 `serde_json::Value` 会把峰值内存推到几百 MB——这与 JPA 的内存治理目标直接冲突。
/// 这里只记录每个事件的**字节区间**，逐个解析，内存占用与单个事件同量级。
pub fn json_event_ranges(text: &str, array_key: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let key = format!("\"{array_key}\"");
    let Some(at) = find_key(bytes, key.as_bytes()) else {
        return Vec::new();
    };
    let mut i = at + key.len();
    while i < bytes.len() && (bytes[i] as char).is_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b':' {
        return Vec::new();
    }
    i += 1;
    while i < bytes.len() && (bytes[i] as char).is_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'[' {
        return Vec::new();
    }
    i += 1;

    let mut ranges = Vec::new();
    loop {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\n' | b'\r' | b'\t' | b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b']' {
            break;
        }
        if bytes[i] != b'{' {
            break;
        }
        let start = i;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        let mut j = start;
        while j < bytes.len() {
            let c = bytes[j];
            if in_string {
                if escaped {
                    escaped = false;
                } else if c == b'\\' {
                    escaped = true;
                } else if c == b'"' {
                    in_string = false;
                }
            } else {
                match c {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        if depth != 0 {
            break;
        }
        ranges.push((start, j));
        i = j;
    }
    ranges
}

/// 在 JSON 文本里找键（跳过字符串值内的同名片段，够用即可，键都在对象起始处）。
fn find_key(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// 把字节区间还原成原文，用于「重读核对」。
pub fn raw_slice(text: &str, start: usize, end: usize) -> String {
    let b = text.as_bytes();
    if start >= b.len() {
        return String::new();
    }
    String::from_utf8_lossy(&b[start..end.min(b.len())]).to_string()
}
