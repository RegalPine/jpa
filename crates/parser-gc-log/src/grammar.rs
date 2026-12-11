//! §9.3 阶段 4 Grammar Parsing：Unified/Legacy 行文法与堆用量取值。

use crate::timeconv::parse_duration_with_unit;
use crate::*;

/// 尺寸单位档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeUnit {
    /// 字节
    Bytes,
    /// KiB（1024）
    Kibibytes,
    /// MiB
    Mebibytes,
    /// GiB
    Gibibytes,
    /// 区域计数（`Eden regions: 10->0(10)`，不是字节）
    Regions,
    /// 原文未给单位
    Unknown,
}

/// 尺寸值：数值原文 + 单位档位（§9.2 的 Heap Before/After 必须带单位落地）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeValue {
    /// 数值原文（保留小数位，不猜精度）
    pub value: String,
    /// 单位
    pub unit: SizeUnit,
}

impl SizeValue {
    /// 单位标签（指标记录的 `unit` 字段直接用这个口径）。
    pub const fn unit_label(unit: SizeUnit) -> &'static str {
        match unit {
            SizeUnit::Bytes => "bytes",
            SizeUnit::Kibibytes => "KiB",
            SizeUnit::Mebibytes => "MiB",
            SizeUnit::Gibibytes => "GiB",
            SizeUnit::Regions => "regions",
            SizeUnit::Unknown => "UNKNOWN",
        }
    }

    /// 无损换算为字节；单位未知时返回 `None`（不得把「不知道」写成 0）。
    pub fn as_bytes(&self) -> Option<u64> {
        let factor: u64 = match self.unit {
            SizeUnit::Bytes => 1,
            SizeUnit::Kibibytes => 1024,
            SizeUnit::Mebibytes => 1024 * 1024,
            SizeUnit::Gibibytes => 1024 * 1024 * 1024,
            SizeUnit::Regions | SizeUnit::Unknown => return None,
        };
        let number: f64 = self.value.parse().ok()?;
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        Some((number * factor as f64).round() as u64)
    }

    /// 是否为「原文未给单位」的兜底档位。
    pub const fn is_unknown(&self) -> bool {
        matches!(self.unit, SizeUnit::Unknown)
    }
}

/// `10M->2M(192M)` 这类三段式使用量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageTriple {
    /// 事件前
    pub before: SizeValue,
    /// 事件后
    pub after: SizeValue,
    /// 容量（事件后括号内，可能缺失）
    pub capacity: Option<SizeValue>,
}

/// 取文本尾部连续的「数值[单位字母]」片段。
///
/// 单位字母只允许出现在末尾且最多一个：`5.0M` 取到 `5.0M`、`10` 取到 `10`，
/// 而 `MarkSweep` 取到空串（不含数字即判失败，调用方据此放弃该表达式）。
fn tail_size_token(text: &str) -> &str {
    let trimmed = text.trim_end();
    let bytes = trimmed.as_bytes();
    let end = bytes.len();
    let mut start = end;
    if start > 0
        && matches!(
            bytes[start - 1],
            b'B' | b'b' | b'K' | b'k' | b'M' | b'm' | b'G' | b'g'
        )
    {
        start -= 1;
    }
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
        start -= 1;
    }
    let token = &trimmed[start..end];
    if token.chars().any(|char| char.is_ascii_digit()) {
        token
    } else {
        ""
    }
}

/// 解析一个带单位数值（`5.0M` / `1024.0K` / `0`）。
///
/// 无单位后缀时得到 [`SizeUnit::Unknown`] 而**不是默认字节**：同一份日志里
/// `Eden regions: 10->0(10)` 与 `Heap: 10M->2M(192M)` 的量纲完全不同。
fn parse_size(token: &str) -> SizeValue {
    let token = token.trim();
    let cut = token
        .find(|char: char| !(char.is_ascii_digit() || char == '.'))
        .unwrap_or(token.len());
    let (number, suffix) = token.split_at(cut);
    let unit = match suffix.trim().to_ascii_uppercase().as_str() {
        "B" => SizeUnit::Bytes,
        "K" => SizeUnit::Kibibytes,
        "M" => SizeUnit::Mebibytes,
        "G" => SizeUnit::Gibibytes,
        _ => SizeUnit::Unknown,
    };
    SizeValue {
        value: number.to_string(),
        unit,
    }
}

/// 剥掉左侧自带的容量括号：`Eden: 5.0M(5.0M)->0.0B(48.0M)` 的左值是 `5.0M`。
///
/// 只有括号内容以数字开头才剥，避免把 `(G1 Evacuation Pause)`、`(Normal)`
/// 这类语法位误当成容量。
fn strip_left_capacity(text: &str) -> &str {
    let trimmed = text.trim_end();
    let Some(inner) = trimmed.strip_suffix(')') else {
        return trimmed;
    };
    let Some(open) = inner.rfind('(') else {
        return trimmed;
    };
    let content = &inner[open + 1..];
    if content
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_digit())
    {
        inner[..open].trim_end()
    } else {
        trimmed
    }
}

/// 使用量表达式的定位结果：三段式 + 表达式起点 + 消耗长度（均相对入参文本）。
#[derive(Debug, Clone)]
struct UsageSpan {
    triple: UsageTriple,
    expr_start: usize,
    consumed: usize,
}

/// 从 `text` 中切出第一个 `A->B(C)` 表达式。
fn take_usage(text: &str, default_unit: SizeUnit) -> Option<UsageSpan> {
    let arrow = text.find("->")?;
    let left = strip_left_capacity(&text[..arrow]);
    let before_token = tail_size_token(left);
    if before_token.is_empty() {
        return None;
    }
    let expr_start = left.len() - before_token.len();
    let tail = &text[arrow + 2..];
    let after_head = tail.split('(').next().unwrap_or_default();
    let after_token = tail_size_token(after_head).to_string();
    if after_token.is_empty() {
        return None;
    }
    let capacity = tail.find('(').and_then(|open| {
        let inner = &tail[open + 1..];
        let close = inner.find(')')?;
        let mut capacity = parse_size(&inner[..close]);
        // 容量括号内常常省单位（`Eden regions: 10->0(10)`），沿用本表达式的
        // 量纲而不是默认字节，否则区域计数会被当成字节参与换算。
        if capacity.unit == SizeUnit::Unknown {
            capacity.unit = default_unit;
        }
        Some(capacity)
    });
    let mut before = parse_size(before_token);
    let mut after = parse_size(&after_token);
    if before.unit == SizeUnit::Unknown {
        before.unit = default_unit;
    }
    if after.unit == SizeUnit::Unknown {
        after.unit = default_unit;
    }
    // 消耗长度：有容量括号则吃到右括号，否则只吃到 after 数值末尾
    //
    // `after_token` 是 `after_head` 的**后缀**（[`tail_size_token`] 从尾部反向扫描），
    // 所以它的字节长不等于它在 tail 里的结束偏移。原先写成 `after_token.len()`
    // 等价于假定“箭头右边紧跟数值”，而 `1M-> 中间杂项2M` 这种行会把消耗量算短，
    // 调用方的 cursor 因此落回已读过的字节里，多字节输入下直接落在字符中间。
    // 真实结束位置是 `after_head` 去掉尾部空白后的长度（token 就是它的后缀）。
    let token_end = after_head.trim_end().len();
    let tail_len = match tail
        .find('(')
        .and_then(|open| tail[open..].find(')').map(|close| open + close + 1))
    {
        Some(end) => end,
        None => token_end,
    };
    Some(UsageSpan {
        triple: UsageTriple {
            before,
            after,
            capacity,
        },
        expr_start,
        consumed: arrow + 2 + tail_len,
    })
}

/// 推断使用量表达式的归属名（`eden` / `survivors` / `heap` / `metaspace`…）。
///
/// 只在**本表达式之前、且未被上一个表达式吃掉**的片段里找最近的 `名称:`，
/// 并把搜索域截断到最近的括号/逗号之后——否则一行的第二个表达式会继承
/// 第一个表达式的标签。
fn usage_label(prefix: &str, fallback: &str) -> String {
    let cut = prefix
        .char_indices()
        .filter(|(_, char)| matches!(char, ',' | '[' | ']' | '(' | ')'))
        .map(|(index, _)| index + 1)
        .max()
        .unwrap_or(0);
    let scope = &prefix[cut..];
    if let Some(at) = scope.rfind(':') {
        let word = scope[..at].trim();
        if !word.is_empty() && word.chars().count() <= 32 {
            return word.to_ascii_lowercase().replace([' ', '-'], "_");
        }
    }
    fallback.to_string()
}

/// 扫描一行内所有使用量表达式（§9.2 Heap/Metaspace/Young/Old/Humongous 的统一入口）。
pub(crate) fn collect_usages(text: &str, default_unit: SizeUnit) -> Vec<(String, UsageTriple)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < text.len() {
        // 字符边界不变式：`take_usage` 返回的偏移全是字节数，遇到非 ASCII 输入
        // 可能停在字符中间（P3 fuzz 在本行报 `start byte index 29 is not a char
        // boundary`）。上面的消耗口径已修正，这里仍然显式钳制：一个表达式定位不准
        // 不该让整份 GC 日志的解析 panic，往右推到下一个边界等价于“这些残缺
        // 字节不属于任何表达式”。
        while cursor < text.len() && !text.is_char_boundary(cursor) {
            cursor += 1;
        }
        if cursor >= text.len() {
            break;
        }
        let Some(span) = take_usage(&text[cursor..], default_unit) else {
            break;
        };
        // `expr_start` 是在 `strip_left_capacity` 修剪过的 `left` 里量出来的，相对
        // 于 `text` 可能差几个字节，同样钳到边界（往左退）：标签只找最近的
        // `名称:`，少看几个字节不会改变归属，但越界会 panic。
        let mut label_end = (cursor + span.expr_start).min(text.len());
        while label_end > cursor && !text.is_char_boundary(label_end) {
            label_end -= 1;
        }
        let label = usage_label(&text[cursor..label_end], "heap");
        out.push((label, span.triple));
        cursor += span.consumed.max(1);
    }
    out
}

/// 已知的 JVM 停顿档位词（§9.4 Phase 判定依据；明确枚举而非宽正则）。
const PAUSE_LEVELS: [&str; 8] = [
    "Normal",
    "Concurrent Start",
    "Prepare Mixed",
    "Mixed",
    "Simple",
    "Full",
    "Remark",
    "Cleanup",
];

/// 统一日志行的语法解析结果（阶段 4）。
#[derive(Debug, Clone, Default)]
pub struct UnifiedLine<'a> {
    /// GC ID（`GC(12)`）；缺失时为 `None`（§9.6 第五类）
    pub gc_id: Option<u64>,
    /// 动作名原文（`Pause Young`、`Concurrent Mark Cycle`…）
    pub action: Option<&'a str>,
    /// 已知停顿档位原文（`Normal`、`Concurrent Start`…）
    pub pause_level: Option<String>,
    /// GC 原因（§9.2 GC Cause）
    pub cause: Option<String>,
    /// 无法归入档位/原因的多余括号组（§6.2 未知字段保留）
    pub extra_qualifiers: Vec<String>,
    /// 使用量表达式（归属名 → 三段式）
    pub usages: Vec<(String, UsageTriple)>,
    /// 原始日志自报时长（§9.2 Pause Duration）；**只有原文给出才有值**
    pub duration_ns: Option<i64>,
    /// 行末是一个裸数字但没有单位后缀（`2.5` 而非 `2.5ms`）。
    ///
    /// 与 `duration_ns == None` 分开记是有意的：「原文没给耗时」与「给了但单位不明」
    /// 是两种事实，后者必须按 §15.4 宽容模式的「明确标记缺失和不确定性」报出来，
    /// 而绝不能因为它解不出时长就归到前者。
    pub duration_unit_missing: bool,
}

impl<'a> UnifiedLine<'a> {
    /// 解析统一日志正文。
    ///
    /// 语法位置明确：`GC(N) <Action> (<档位>) (<原因>) <使用量> <时长>`。
    /// 三个关键约束（都是§9.3「优先明确语法」的直接推论）：
    ///
    /// 1. **括号只在头部区域内读**：使用量表达式自带的 `(192M)`、`(10)`
    ///    是容量而不是原因，否则一个普通 `gc,heap` 行会被误报「GC 原因」；
    /// 2. **只有 `Pause` 开头的行才有档位/原因语义**：`Concurrent Mark Cycle`、
    ///    `Eden regions` 的括号组不能当成 GC Cause；
    /// 3. 第一个括号组只有命中 [`PAUSE_LEVELS`] 才当档位，否则视为原因；已确定是
    ///    档位时第二个括号组才是原因。第三个及非数值未知组进 `extra_qualifiers`
    ///    并触发 `UNKNOWN_SEMANTIC_FIELD`——宁可多留一条问题，也不把没见过的语法位
    ///    硬塞进已知语义，更不允许静默丢弃。
    pub fn parse(message: &'a str) -> Self {
        let mut out = Self::default();
        let after_id = if let Some(at) = message.find("GC(") {
            let digits: String = message[at + 3..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            out.gc_id = digits.parse().ok();
            message[at + 3..]
                .find(')')
                .map(|end| &message[at + 3 + end + 1..])
        } else {
            Some(message)
        };
        let rest = after_id.unwrap_or(message);
        // 头部区域 = 第一个使用量箭头之前（使用量及其括号属于量维度，不属于语法位）
        let header_zone: &'a str = rest.find("->").map_or(rest, |arrow| &rest[..arrow]);
        let head = header_zone
            .find('(')
            .map_or(header_zone, |open| &header_zone[..open])
            .trim()
            .trim_end_matches([':', ' ']);
        // 尾部自报时长不得吃进动作名：`Concurrent Mark From Roots 12.345ms`
        // 的动作为 `Concurrent Mark From Roots`，时长已经落在 `duration_ns`。
        let head = match head.rfind(' ') {
            Some(space)
                if parse_duration_with_unit(&head[space + 1..]).is_some()
                    && collect_usages(&head[space + 1..], SizeUnit::Unknown).is_empty() =>
            {
                head[..space].trim_end()
            }
            _ => head,
        };
        if !head.is_empty() {
            out.action = Some(head);
        }
        // 只有停顿行才赋予括号组「档位/原因」语义（§9.4 Phase 判定依据）。
        let is_pause_header = head.starts_with("Pause");
        for (index, group) in paren_groups(header_zone).into_iter().enumerate() {
            let numeric = group
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_digit());
            if !is_pause_header {
                if !numeric {
                    out.extra_qualifiers.push(group);
                }
                continue;
            }
            match index {
                0 => {
                    if PAUSE_LEVELS.contains(&group.as_str()) {
                        out.pause_level = Some(group);
                    } else {
                        out.cause = Some(group);
                    }
                }
                1 if out.cause.is_none() => out.cause = Some(group),
                _ => out.extra_qualifiers.push(group),
            }
        }
        let default_unit = if message.contains("regions") {
            SizeUnit::Regions
        } else {
            SizeUnit::Unknown
        };
        out.usages = collect_usages(message, default_unit);
        out.duration_ns = message
            .split_whitespace()
            .last()
            .and_then(parse_duration_with_unit);
        // 没解出时长时再看一眼：行末如果是可解析的裸数字，说明原文给了耗时但没单位
        // ——这不是「未报告」，而是「单位未知」，猜任何单位都是伪造（§14.3）。
        if out.duration_ns.is_none() {
            out.duration_unit_missing = message
                .split_whitespace()
                .last()
                .is_some_and(|tail| tail.parse::<f64>().is_ok());
        }
        out
    }

    /// 是否属于并发阶段（§9.2 Concurrent Phase）。
    pub fn is_concurrent(&self) -> bool {
        self.action
            .is_some_and(|action| action.contains("Concurrent"))
    }

    /// 该行的记录类型（§9.5 分派）：并发阶段独立成类，其余一律按阶段处理。
    ///
    /// 不取 `TagKind` 作参数是有意的——`gc,start` 与 `gc,heap` 的行都归 `GC_PHASE`，
    /// 真正的周期归属由 §9.4 的 GC ID 合并决定，标签档位只在合并层参与判定。
    pub fn record_type(&self) -> &'static str {
        if self.is_concurrent() {
            record_type::CONCURRENT_PHASE
        } else {
            record_type::GC_PHASE
        }
    }
}

/// 列出文本中所有括号组内容（顺序保留，忽略不成对的括号）。
fn paren_groups(text: &str) -> Vec<String> {
    let mut groups = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, char) in text.char_indices() {
        match char {
            '(' => {
                if depth == 0 {
                    start = index + 1;
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    groups.push(text[start..index].trim().to_string());
                }
            }
            _ => {}
        }
    }
    groups
}

/// 传统格式行的语法解析结果（阶段 4 的 Legacy 分支）。
#[derive(Debug, Clone, Default)]
pub struct LegacyLine {
    /// 停顿类型原文（`GC` / `Full GC`）
    pub pause: String,
    /// GC 原因
    pub cause: Option<String>,
    /// 行内出现的使用量（归属名 → 三段式）
    pub usages: Vec<(String, UsageTriple)>,
    /// 行尾 `, 0.0026296 secs]` 自报时长
    pub duration_ns: Option<i64>,
    /// `[Times: … real=0.00 secs]` 的墙钟耗时
    pub real_ns: Option<i64>,
}

impl LegacyLine {
    /// 解析 `[GC (Allocation Failure) [PSYoungGen: 65536K->6416K(76288K)] 73728K->6416K(78336K), 0.0026 secs]`。
    ///
    /// 传统格式一行就是一轮 GC，这是**语法边界**而非推断；但格式内确实没有
    /// GC ID，因此调用方必须为每个周期带上 `MISSING_REQUIRED_FIELD` 说明归属依据。
    pub fn parse(line: &str) -> Option<Self> {
        let full = line.contains("[Full GC");
        let at = if full {
            line.find("[Full GC")
        } else {
            line.find("[GC ").or_else(|| line.find("[GC:"))
        }?;
        let mut out = Self {
            pause: if full {
                "Full GC".to_string()
            } else {
                "GC".to_string()
            },
            ..Default::default()
        };
        let body = &line[at + if full { 8 } else { 4 }..];
        out.cause = paren_groups(body).first().cloned();
        // 自报时长在 `[Times: user=… sys=…, real=… secs]` **之前**；不先切掉
        // Times 组，`rsplit_once(']')` 会落在 Times 的右括号上，尾巴就成了
        // `real=0.00 secs`——解不出来，整行就成了「无时长」（jdk8 日志几乎
        // 都带 Times，STW 因此恒报 0）。
        let before_times = body.split_once("[Times:").map_or(body, |(head, _)| head);
        out.duration_ns = before_times
            .rsplit_once(']')
            .and_then(|(head, _)| head.rsplit_once(','))
            .and_then(|(_, tail)| parse_duration_with_unit(&tail.replace("secs", "s")));
        if let Some(at) = line.find("real=") {
            out.real_ns = parse_duration_with_unit(&line[at + 5..].replace("secs", "s"));
        }
        out.usages = collect_usages(body, SizeUnit::Unknown);
        Some(out)
    }

    /// 是否为 Full GC。
    pub fn is_full(&self) -> bool {
        self.pause == "Full GC"
    }
}

/// 传统格式行首的 JVM 秒表（`2.236: [GC …`）。
///
/// 单位由语法边界确定（行首到第一个 `: [` 就是秒表），**不得要求 `s` 后缀**：
/// `-XX:+PrintGCTimeStamps` 写的就是 `0.105:`，要求后缀会让整份 jdk8 日志没有
/// 任何时间（分臂指标全空）。开了 `PrintGCDateStamps` 时行首先走一段墙钟，
/// 秒表在最后一个冒号段。
pub(crate) fn legacy_uptime(line: &str) -> Option<i64> {
    let at = line.find(": [")?;
    let head = line[..at].rsplit(':').next()?.trim();
    let bare = head.strip_suffix('s').unwrap_or(head);
    parse_duration_with_unit(&format!("{bare}s"))
}

/// 传统格式行首的墙钟（`-XX:+PrintGCDateStamps` 的 `2026-…T06:26:34.386-0800:`）。
///
/// 只认形如 `年-月-日T时:分:秒` 的行首（数字与 `-`/`T` 构成），不含日期的一律
/// `None`（不能把 GC 原因里的文本当时间戳）。
pub(crate) fn legacy_date_stamp(line: &str) -> Option<&str> {
    let (head, _) = line.split_once(": [")?;
    let wall = head.split_once(": ").map_or(head, |(wall, _)| wall).trim();
    let bytes = wall.as_bytes();
    // `2026-12-01T06:26:34.386-0800`：逐位校 ASCII（避开非 ASCII 位上的切片 panic），
    // 不合规一律 `None`。
    if bytes.len() < 20
        || !bytes[..4].iter().all(|b| b.is_ascii_digit())
        || bytes[4] != b'-'
        || !bytes[5..7].iter().all(|b| b.is_ascii_digit())
        || bytes[7] != b'-'
        || !bytes[8..10].iter().all(|b| b.is_ascii_digit())
        || bytes[10] != b'T'
    {
        return None;
    }
    Some(wall)
}
