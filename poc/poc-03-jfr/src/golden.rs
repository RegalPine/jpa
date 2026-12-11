//! 交叉验证第 (4) 层：字节级 golden 期望（计划 §2 明写的 `*.expected.yaml`）。
//!
//! 这一层是**唯一不依赖 JDK 消费端实现**的证据：期望值由人工按字节算出
//! （或用 20 行独立脚本 `/tmp` 式手算后誊写），与自研解码器、`jfr` 命令行、
//! `jdk.jfr.consumer` 都没有代码或结论上的继承关系。若格式理解错了，
//! 这里会先红，而层 (2)(3) 因为同源只会一起错、不会报。
//!
//! ## 为什么自己写 YAML 子集读取器
//!
//! 仓库现在零 YAML 依赖（已核：`grep -rn serde_yaml --include=Cargo.toml` 无命中），
//! 而候选实现 `serde_yaml` 已 deprecated（官方停止维护）。为一个 PoC 的测试夹具
//! 把已停维护的 crate 引入依赖树不值得，后续 `parser-jfr` 的 golden 也要复用同一
//! 读取器，因此这里手写**受限子集**：块式映射、块式序列、流式 `[a, b]`、
//! 标量（int / 0x 十六进制 / bool / 字符串）、`#` 行注释、`key: |` 不支持。
//! 子集外语法一律报错，不静默忽略。

use std::path::Path;

use crate::header::ChunkHeader;
use crate::strings::{self, EncodingStats};
use crate::timestamp::{TimeConverter, TimestampQuality};
use crate::Input;

/// 受限 YAML 子集的值。
#[derive(Debug, Clone, PartialEq)]
pub enum Yaml {
    Map(Vec<(String, Yaml)>),
    Seq(Vec<Yaml>),
    Str(String),
    Num(i64),
    Bool(bool),
    Null,
}

impl Yaml {
    pub fn get(&self, key: &str) -> Option<&Yaml> {
        match self {
            Yaml::Map(v) => v.iter().find(|(k, _)| k == key).map(|(_, y)| y),
            _ => None,
        }
    }

    pub fn need(&self, key: &str) -> Result<&Yaml, String> {
        self.get(key).ok_or_else(|| format!("缺少字段 {key}"))
    }

    pub fn as_seq(&self) -> Result<&[Yaml], String> {
        match self {
            Yaml::Seq(v) => Ok(v),
            _ => Err("期望序列".into()),
        }
    }

    pub fn as_i64(&self) -> Result<i64, String> {
        match self {
            Yaml::Num(n) => Ok(*n),
            Yaml::Str(s) => parse_int(s).ok_or_else(|| format!("不是整数：{s:?}")),
            _ => Err("期望整数".into()),
        }
    }

    pub fn as_bool(&self) -> Result<bool, String> {
        match self {
            Yaml::Bool(b) => Ok(*b),
            Yaml::Str(s) => match s.as_str() {
                "true" | "yes" => Ok(true),
                "false" | "no" => Ok(false),
                _ => Err(format!("不是布尔：{s:?}")),
            },
            _ => Err("期望布尔".into()),
        }
    }

    pub fn as_str(&self) -> std::result::Result<&str, String> {
        match self {
            Yaml::Str(s) => Ok(s),
            other => Err(format!("期望字符串：{other:?}")),
        }
    }

    /// 把字段渲染成可读文本（报告输出用）。
    pub fn display(&self) -> String {
        match self {
            Yaml::Str(s) => s.clone(),
            Yaml::Num(n) => n.to_string(),
            Yaml::Bool(b) => b.to_string(),
            Yaml::Null => "null".into(),
            Yaml::Seq(_) => "<序列>".into(),
            Yaml::Map(_) => "<映射>".into(),
        }
    }

    /// 字节数组：优先 `hex: "46 4c"`，否则 `bytes: [0x80, 1]`。
    pub fn bytes_at(doc: &Yaml, key: &str) -> std::result::Result<Vec<u8>, String> {
        if let Some(v) = doc.get("hex") {
            let s = v.as_str()?;
            let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
            if clean.len() % 2 != 0 {
                return Err(format!("hex 长度不是偶数：{}", clean.len()));
            }
            let mut out = Vec::with_capacity(clean.len() / 2);
            for i in (0..clean.len()).step_by(2) {
                out.push(
                    u8::from_str_radix(&clean[i..i + 2], 16)
                        .map_err(|e| format!("hex 解析失败：{e}"))?,
                );
            }
            return Ok(out);
        }
        let v = doc.need(key)?;
        v.as_seq()?
            .iter()
            .map(|b| {
                let n = b.as_i64()?;
                u8::try_from(n).map_err(|_| format!("字节值越界：{n}"))
            })
            .collect()
    }
}

/// 十进制或 `0x` 十六进制整数。
fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<i64>().ok()
    }
}

fn strip_comment(line: &str) -> &str {
    // 只在引号外切注释；golden 文件里不存在带 # 的引号串，简单处理即可
    match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    }
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

struct Line {
    indent: usize,
    text: String,
}

fn tokenize(text: &str) -> Result<Vec<Line>, String> {
    let mut out = Vec::new();
    for (no, raw) in text.lines().enumerate() {
        if raw.contains('\t') {
            return Err(format!("第 {} 行含 Tab：YAML 子集只接受空格缩进", no + 1));
        }
        let body = strip_comment(raw).trim_end();
        if body.trim().is_empty() {
            continue;
        }
        let indent = indent_of(body);
        if indent != out.last().map_or(0, |l: &Line| l.indent) && indent % 2 != 0 {
            return Err(format!("第 {} 行缩进不是 2 的倍数", no + 1));
        }
        out.push(Line {
            indent,
            text: body.trim_start().to_string(),
        });
    }
    Ok(out)
}

/// 解析受限 YAML 子集（顶层必须是映射）。
pub fn parse_yaml(text: &str) -> Result<Yaml, String> {
    let lines = tokenize(text)?;
    if lines.is_empty() {
        return Err("空文档".into());
    }
    let mut i = 0;
    let v = parse_block(&lines, &mut i, lines[0].indent)?;
    if i != lines.len() {
        return Err(format!("第 {} 行之后无法归约", i + 1));
    }
    Ok(v)
}

fn parse_block(lines: &[Line], i: &mut usize, indent: usize) -> Result<Yaml, String> {
    if *i >= lines.len() {
        return Ok(Yaml::Null);
    }
    if lines[*i].text.starts_with("- ") || lines[*i].text == "-" {
        parse_seq(lines, i, indent)
    } else {
        parse_map(lines, i, indent)
    }
}

fn parse_seq(lines: &[Line], i: &mut usize, indent: usize) -> Result<Yaml, String> {
    let mut out = Vec::new();
    while *i < lines.len() && lines[*i].indent == indent {
        let t = &lines[*i].text;
        if !(t.starts_with("- ") || t == "-") {
            break;
        }
        let rest = t[1..].trim_start().to_string();
        let item_indent = indent + 2;
        *i += 1;
        if rest.is_empty() {
            // 子块序列/映射在下一行
            let next_indent = lines.get(*i).map(|l| l.indent).unwrap_or(0);
            if next_indent <= indent {
                return Err(format!("序列项 {} 缺少内容", out.len() + 1));
            }
            out.push(parse_block(lines, i, next_indent)?);
            continue;
        }
        if let Some((k, v)) = split_key_value(&rest) {
            // `- key: value` ⇒ 该元素是映射，首项在同一行
            let mut items: Vec<(String, Yaml)> = Vec::new();
            push_pair(&mut items, k, v, lines, i, item_indent)?;
            while *i < lines.len() && lines[*i].indent == item_indent {
                if lines[*i].text.starts_with("- ") {
                    break;
                }
                let t2 = lines[*i].text.clone();
                let (k2, v2) =
                    split_key_value(&t2).ok_or_else(|| format!("映射项语法错误：{t2:?}"))?;
                *i += 1;
                push_pair(&mut items, k2, v2, lines, i, item_indent)?;
            }
            out.push(Yaml::Map(items));
        } else {
            out.push(scalar_or_flow(&rest)?);
        }
    }
    Ok(Yaml::Seq(out))
}

fn parse_map(lines: &[Line], i: &mut usize, indent: usize) -> Result<Yaml, String> {
    let mut out: Vec<(String, Yaml)> = Vec::new();
    while *i < lines.len() && lines[*i].indent == indent {
        if lines[*i].text.starts_with("- ") {
            break;
        }
        let t = lines[*i].text.clone();
        let (k, v) = split_key_value(&t).ok_or_else(|| format!("映射语法错误：{t:?}"))?;
        *i += 1;
        push_pair(&mut out, k, v, lines, i, indent)?;
    }
    Ok(Yaml::Map(out))
}

fn push_pair(
    out: &mut Vec<(String, Yaml)>,
    key: &str,
    value: &str,
    lines: &[Line],
    i: &mut usize,
    indent: usize,
) -> Result<(), String> {
    let key = key.trim().to_string();
    let value = value.trim();
    if !value.is_empty() {
        out.push((key, scalar_or_flow(value)?));
        return Ok(());
    }
    // 空值：看下一行是否更深缩进
    match lines.get(*i) {
        Some(l) if l.indent > indent => {
            let child_indent = l.indent;
            let v = parse_block(lines, i, child_indent)?;
            out.push((key, v));
        }
        _ => out.push((key, Yaml::Null)),
    }
    Ok(())
}

fn split_key_value(text: &str) -> Option<(&str, &str)> {
    let idx = text.find(':')?;
    let rest = &text[idx + 1..];
    // YAML 要求冒号后跟空格或行尾；`a:b` 形式的键不在子集支持范围内，
    // 宁可报错也不要静默当成标量（避免 `http://x` 之类的值被误切）。
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    Some((&text[..idx], rest.trim_start()))
}

/// 标量或流式集合：`[1, [2, 3], "x"]` / `{a: 1}` 暂不支持花括号。
fn scalar_or_flow(text: &str) -> Result<Yaml, String> {
    let t = text.trim();
    if t.starts_with('[') {
        if !t.ends_with(']') {
            return Err(format!("流式序列未闭合：{t:?}"));
        }
        let inner = &t[1..t.len() - 1];
        let mut out = Vec::new();
        for part in split_flow(inner)? {
            out.push(scalar_or_flow(&part)?);
        }
        return Ok(Yaml::Seq(out));
    }
    if t == "~" || t.eq_ignore_ascii_case("null") {
        return Ok(Yaml::Null);
    }
    if t == "true" || t == "false" {
        return Ok(Yaml::Bool(t == "true"));
    }
    let unquoted = if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].to_string()
    } else {
        if let Some(n) = parse_int(t) {
            return Ok(Yaml::Num(n));
        }
        t.to_string()
    };
    Ok(Yaml::Str(unquoted))
}

/// 按顶层逗号切分（忽略嵌套方括号内的逗号）。
fn split_flow(inner: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut in_str: Option<char> = None;
    for c in inner.chars() {
        match in_str {
            Some(q) => {
                cur.push(c);
                if c == q {
                    in_str = None;
                }
                continue;
            }
            None => {
                if c == '"' || c == '\'' {
                    in_str = Some(c);
                }
            }
        }
        match c {
            '[' => {
                depth += 1;
                cur.push(c);
            }
            ']' => {
                depth -= 1;
                if depth < 0 {
                    return Err("流式序列括号不匹配".into());
                }
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    if depth != 0 {
        return Err("流式序列括号不匹配".into());
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// 一条 golden 断言的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoldenCase {
    pub group: String,
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// 一个 golden 文件的核验结果。
#[derive(Debug, Clone, Default)]
pub struct GoldenReport {
    pub file: String,
    pub cases: Vec<GoldenCase>,
}

impl GoldenReport {
    pub fn total(&self) -> usize {
        self.cases.len()
    }

    pub fn passed(&self) -> usize {
        self.cases.iter().filter(|c| c.ok).count()
    }

    pub fn failures(&self) -> Vec<&GoldenCase> {
        self.cases.iter().filter(|c| !c.ok).collect()
    }

    pub fn all_passed(&self) -> bool {
        self.total() > 0 && self.failures().is_empty()
    }

    pub fn push(&mut self, group: &str, name: &str, r: std::result::Result<String, String>) {
        match r {
            Ok(detail) => self.cases.push(GoldenCase {
                group: group.into(),
                name: name.into(),
                ok: true,
                detail,
            }),
            Err(detail) => self.cases.push(GoldenCase {
                group: group.into(),
                name: name.into(),
                ok: false,
                detail,
            }),
        }
    }
}

/// 把 `quality` 文本映射到 [`TimestampQuality`]。
fn quality_of(text: &str) -> Option<TimestampQuality> {
    Some(match text {
        "ok" => TimestampQuality::Ok,
        "beforeChunkStart" => TimestampQuality::BeforeChunkStart,
        "zeroDivisor" => TimestampQuality::ZeroDivisor,
        "overflow" => TimestampQuality::Overflow,
        _ => return None,
    })
}

/// 核验一份 golden 文档。`read_fixture` 用于 `walk` 组按名字取真实样本字节。
pub fn verify_doc(
    file_name: &str,
    doc: &Yaml,
    read_fixture: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> GoldenReport {
    let mut rep = GoldenReport {
        file: file_name.to_string(),
        cases: Vec::new(),
    };

    if let Some(Yaml::Seq(cases)) = doc.get("varint") {
        for c in cases {
            let name = c.get("name").and_then(|v| match v {
                Yaml::Str(s) => Some(s.clone()),
                _ => None,
            });
            let name = name.unwrap_or_else(|| "<未命名>".into());
            let r = (|| -> Result<String, String> {
                let bytes = Yaml::bytes_at(c, "bytes").map_err(|e| e.to_string())?;
                let want = c.need("value")?.as_i64()?;
                let want_consumed = c.get("consumed").map(|v| v.as_i64()).transpose()?;
                let mut input = Input::new(&bytes);
                let got = input.read_long().map_err(|e| format!("解码失败：{e}"))?;
                if got != want {
                    return Err(format!("值不符：得到 {got}，期望 {want}"));
                }
                if let Some(n) = want_consumed {
                    if input.position() != n as usize {
                        return Err(format!("消费字节不符：得到 {}，期望 {n}", input.position()));
                    }
                }
                Ok(format!("{got} / {} 字节", input.position()))
            })();
            rep.push("varint", &name, r);
        }
    }

    if let Some(Yaml::Seq(cases)) = doc.get("header") {
        for c in cases {
            let name = match c.get("name") {
                Some(Yaml::Str(s)) => s.clone(),
                _ => "<未命名>".into(),
            };
            let r = (|| -> Result<String, String> {
                let bytes = Yaml::bytes_at(c, "bytes")?;
                if bytes.len() != crate::HEADER_SIZE {
                    return Err(format!("头长度 {} ≠ 68", bytes.len()));
                }
                let h = ChunkHeader::parse(&bytes, 0, 0).map_err(|e| e.to_string())?;
                let fields = c.need("fields")?;
                let mut bad = Vec::new();
                for (k, want) in match fields {
                    Yaml::Map(v) => v.clone(),
                    _ => return Err("fields 必须是映射".into()),
                } {
                    let w = want.as_i64()?;
                    let g: i64 = match k.as_str() {
                        "major" => h.major as i64,
                        "minor" => h.minor as i64,
                        "chunkSize" => h.chunk_size as i64,
                        "constantPoolOffset" => h.constant_pool_offset as i64,
                        "metadataOffset" => h.metadata_offset as i64,
                        "startNanos" => h.start_nanos as i64,
                        "durationNanos" => h.duration_nanos as i64,
                        "startTicks" => h.start_ticks as i64,
                        "ticksPerSecond" => h.ticks_per_second as i64,
                        "fileState" => h.file_state as i64,
                        "flagByte" => h.flag_byte as i64,
                        "finished" => h.is_finished() as i64,
                        "finalChunk" => h.is_final_chunk() as i64,
                        other => return Err(format!("未知头字段 {other}")),
                    };
                    if g != w {
                        bad.push(format!("{k}: 得到 {g} 期望 {w}"));
                    }
                }
                if !bad.is_empty() {
                    return Err(bad.join("；"));
                }
                Ok(format!(
                    "v{}.{} size={} cp={} md={}",
                    h.major, h.minor, h.chunk_size, h.constant_pool_offset, h.metadata_offset
                ))
            })();
            rep.push("header", &name, r);
        }
    }

    if let Some(Yaml::Seq(cases)) = doc.get("strings") {
        for c in cases {
            let name = match c.get("name") {
                Some(Yaml::Str(s)) => s.clone(),
                _ => "<未命名>".into(),
            };
            let r = (|| -> Result<String, String> {
                let bytes = Yaml::bytes_at(c, "bytes")?;
                let mut stats = EncodingStats::default();
                let mut input = Input::new(&bytes);
                let got = strings::read_string(&mut input, &mut |_| Ok(None), Some(&mut stats))
                    .map_err(|e| format!("解码失败：{e}"))?;
                let want = match c.need("value")? {
                    Yaml::Null => None,
                    Yaml::Str(s) => Some(s.clone()),
                    other => return Err(format!("value 类型不符：{other:?}")),
                };
                if got != want {
                    return Err(format!("得到 {got:?}，期望 {want:?}"));
                }
                if let Some(Yaml::Str(enc)) = c.get("encoding") {
                    let hits = match enc.as_str() {
                        "null" => stats.null,
                        "empty" => stats.empty,
                        "constantPool" => stats.constant_pool,
                        "utf8" => stats.utf8,
                        "charArray" => stats.char_array,
                        "latin1" => stats.latin1,
                        other => return Err(format!("未知编码名 {other}")),
                    };
                    if hits != 1 {
                        return Err(format!("编码分布不符：{enc} 计数 {hits}"));
                    }
                }
                Ok(format!("{got:?}"))
            })();
            rep.push("strings", &name, r);
        }
    }

    if let Some(Yaml::Seq(cases)) = doc.get("timestamp") {
        for c in cases {
            let name = match c.get("name") {
                Some(Yaml::Str(s)) => s.clone(),
                _ => "<未命名>".into(),
            };
            let r = (|| -> Result<String, String> {
                let header = crate::header::ChunkHeader {
                    index: 0,
                    absolute_start: 0,
                    major: 2,
                    minor: 1,
                    chunk_size: 1_000,
                    constant_pool_offset: 900,
                    metadata_offset: 800,
                    start_nanos: c.need("startNanos")?.as_i64()? as u64,
                    duration_nanos: 0,
                    start_ticks: c.need("startTicks")?.as_i64()? as u64,
                    ticks_per_second: c.need("ticksPerSecond")?.as_i64()? as u64,
                    file_state: 0,
                    flag_byte: 0,
                    truncated: false,
                };
                let md = crate::metadata::Metadata::for_types(vec![]);
                let conv = TimeConverter::new(&header, &md);
                let tick = c.need("tick")?.as_i64()?;
                let (got, q) = conv.convert_timestamp(tick);
                let want = c.need("expectNanos")?.as_i64()?;
                if got != want {
                    return Err(format!("纳秒不符：得到 {got}，期望 {want}"));
                }
                if let Some(Yaml::Str(wq)) = c.get("quality") {
                    let want_q = quality_of(wq).ok_or_else(|| format!("未知 quality：{wq}"))?;
                    if q != want_q {
                        return Err(format!("时间质量不符：得到 {q:?}，期望 {want_q:?}"));
                    }
                }
                Ok(format!("{got} ({q:?})"))
            })();
            rep.push("timestamp", &name, r);
        }
    }

    // 常量池：手写 hex 的完整 checkpoint 记录（含 size/typeId 前缀）+ 手算的索引解引用期望。
    // 面版布局（delta/flush/poolCount/poolTypeId/count/key/value）是格式知识，写在 fixture 注释里；
    // 自研侧只能靠这些固定字节验证自己读对了偏移。
    if let Some(Yaml::Seq(cases)) = doc.get("pool") {
        for c in cases {
            let name = match c.get("name") {
                Some(Yaml::Str(s)) => s.clone(),
                _ => "<未命名>".into(),
            };
            let r = (|| -> Result<String, String> {
                let record = Yaml::bytes_at(c, "bytes")?;
                let mut buf = crate::pools::synthetic_header(
                    (crate::HEADER_SIZE + record.len()) as u64,
                    crate::HEADER_SIZE as u64,
                    crate::HEADER_SIZE as u64,
                );
                buf.extend_from_slice(&record);
                let h = ChunkHeader::parse(&buf, 0, 0).map_err(|e| e.to_string())?;
                let md = crate::metadata::Metadata::for_types(vec![crate::metadata::TypeDef {
                    id: 1,
                    name: "long".into(),
                    super_type: None,
                    simple_type: false,
                    fields: vec![],
                    annotations: vec![],
                    has_duration: false,
                }]);
                let mut pools = crate::pools::Pools::default();
                pools.begin_chunk(0);
                let blocks = pools
                    .fill(&buf, &h, &md)
                    .map_err(|e| format!("填池失败：{e}"))?;
                let mut bad = Vec::new();
                if let Some(w) = c.get("blocks") {
                    let n = w.as_i64()? as usize;
                    if blocks.len() != n {
                        bad.push(format!("池块数: {} ≠ {n}", blocks.len()));
                    }
                }
                if let Some(Yaml::Seq(exps)) = c.get("expect") {
                    for e in exps {
                        let s = e
                            .as_seq()
                            .map_err(|_| "expect 项必须是 [poolTypeId, key, value]")?;
                        if s.len() != 3 {
                            return Err("expect 项必须是三元组".into());
                        }
                        let pid = s[0].as_i64()? as u64;
                        let key = s[1].as_i64()? as u64;
                        let want = s[2].as_i64()?;
                        let got = pools
                            .value(pid, key)
                            .cloned()
                            .unwrap_or(crate::value::Value::Null);
                        if got != crate::value::Value::Long(want) {
                            bad.push(format!("池 [{pid}][{key}]: 得到 {got:?}，期望 long {want}"));
                        }
                    }
                }
                // 解引用口径：事件/池里的 `@cp` 字段拿键去查表时得到什么。
                // 本轮真 bug 就在这一层（键 0 被短路成 null），因此必须字节级钉住。
                let mut stats = crate::fields::FieldStats::default();
                let mut deref = |keys: &Yaml, want: &str| -> Result<(), String> {
                    let items = keys.as_seq().map_err(|_| "deref 项必须是序列")?;
                    for it in items {
                        let (key, exp) = if want == "long" {
                            let s = it.as_seq().map_err(|_| "deref 项必须是 [key, value]")?;
                            if s.len() != 2 {
                                return Err("deref 项必须是二元组".into());
                            }
                            (s[0].as_i64()? as u64, Some(s[1].as_i64()?))
                        } else {
                            (it.as_i64()? as u64, None)
                        };
                        let bytes = crate::pools::vi(key as i64);
                        let mut inp = Input::window(&bytes, 0, bytes.len());
                        let got = crate::fields::read_value(
                            &mut inp, &md, &pools, 1, 0, true, &mut stats, 0, "golden",
                        )
                        .map_err(|e| format!("解引用键 {key} 失败：{e}"))?;
                        match want {
                            "long" => {
                                let w = exp.unwrap();
                                if got != crate::value::Value::Long(w) {
                                    bad.push(format!(
                                        "解引用 [{key}]: 得到 {got:?}，期望 long {w}"
                                    ));
                                }
                            }
                            "null" => {
                                if got != crate::value::Value::Null {
                                    bad.push(format!(
                                        "解引用 [{key}]: 得到 {got:?}，期望显式 null"
                                    ));
                                }
                            }
                            _ => {
                                let want_ref =
                                    crate::value::Value::UnresolvedRef { type_id: 1, key };
                                if got != want_ref {
                                    bad.push(format!(
                                        "解引用 [{key}]: 得到 {got:?}，期望 {want_ref:?}"
                                    ));
                                }
                            }
                        }
                    }
                    Ok(())
                };
                if let Some(k) = c.get("deref") {
                    deref(k, "long")?;
                }
                if let Some(k) = c.get("derefNull") {
                    deref(k, "null")?;
                }
                if let Some(k) = c.get("derefUnresolved") {
                    deref(k, "unresolved")?;
                }
                if !bad.is_empty() {
                    return Err(bad.join("；"));
                }
                Ok(format!(
                    "{} 块 / {} 项",
                    blocks.len(),
                    pools.total_entries()
                ))
            })();
            rep.push("pool", &name, r);
        }
    }

    if let Some(walk) = doc.get("walk") {
        let name = match walk.get("name") {
            Some(Yaml::Str(s)) => s.clone(),
            _ => "<未命名>".into(),
        };
        let r = (|| -> Result<String, String> {
            let which = match walk.need("file")? {
                Yaml::Str(s) => s.clone(),
                _ => return Err("file 必须是字符串".into()),
            };
            let bytes = read_fixture(&which)
                .ok_or_else(|| format!("找不到样本 {which}（fixture 未入库？）"))?;
            let d = crate::decode::decode_file(
                &bytes,
                &crate::decode::DecodeOptions {
                    event_limit: None,
                    keep_events: false,
                },
            )
            .map_err(|e| format!("解码失败：{e}"))?;
            let mut bad = Vec::new();
            if let Some(w) = walk.get("chunks") {
                let n = w.as_i64()? as usize;
                if d.chunk_count() != n {
                    bad.push(format!("chunks: {} ≠ {n}", d.chunk_count()));
                }
            }
            if let Some(w) = walk.get("records") {
                let n = w.as_i64()? as u64;
                let got = d.stats.total + d.stats.skipped_metadata + d.stats.skipped_checkpoint;
                if got != n {
                    bad.push(format!("records: {got} ≠ {n}"));
                }
            }
            if let Some(w) = walk.get("events") {
                let n = w.as_i64()? as u64;
                if d.stats.total != n {
                    bad.push(format!("events: {} ≠ {n}", d.stats.total));
                }
            }
            if let Some(w) = walk.get("metadata") {
                let n = w.as_i64()? as u64;
                if d.stats.skipped_metadata != n {
                    bad.push(format!("metadata: {} ≠ {n}", d.stats.skipped_metadata));
                }
            }
            if let Some(w) = walk.get("checkpoints") {
                let n = w.as_i64()? as u64;
                if d.stats.skipped_checkpoint != n {
                    bad.push(format!("checkpoints: {} ≠ {n}", d.stats.skipped_checkpoint));
                }
            }
            if let Some(w) = walk.get("distinctEventTypes") {
                let n = w.as_i64()? as usize;
                if d.stats.distinct_type_ids() != n {
                    bad.push(format!("distinct: {} ≠ {n}", d.stats.distinct_type_ids()));
                }
            }
            if matches!(walk.get("endsExactlyAtFileSize"), Some(Yaml::Bool(true)))
                && !d.walk_completed()
            {
                bad.push(format!(
                    "事件区未平铺到 chunk 尾：overrun={} zero={} header={}",
                    d.stats.overrun, d.stats.zero_size_events, d.stats.header_errors
                ));
            }
            if let Some(Yaml::Seq(pairs)) = walk.get("topTypes") {
                for p in pairs {
                    let s = p.as_seq().map_err(|e| e.to_string())?;
                    if s.len() != 2 {
                        return Err("topTypes 项必须是 [typeId, count]".into());
                    }
                    let id = s[0].as_i64()? as u64;
                    let want = s[1].as_i64()? as u64;
                    let got = d.stats.sum_events_of_type_id(id);
                    if got != want {
                        bad.push(format!("type {id}: {got} ≠ {want}"));
                    }
                }
            }
            if let Some(w) = walk.get("sizeSelfConsistency") {
                let want = w.as_i64()?;
                // 1.0 用 1000 表示，避免浮点写进 YAML
                let got = (d.size_self_consistency() * 1000.0).round() as i64;
                if got != want {
                    bad.push(format!("自洽率 {got}‰ ≠ {want}‰"));
                }
            }
            if !bad.is_empty() {
                return Err(bad.join("；"));
            }
            Ok(format!(
                "{} 事件 / {} 记录 / {} 类型",
                d.stats.total,
                d.stats.total + d.stats.skipped_metadata + d.stats.skipped_checkpoint,
                d.stats.distinct_type_ids()
            ))
        })();
        rep.push("walk", &name, r);
    }

    rep
}

/// 读取目录下所有 `*.expected.yaml` 并核验。
pub fn load_dir(dir: &Path, read_fixture: &dyn Fn(&str) -> Option<Vec<u8>>) -> Vec<GoldenReport> {
    let mut reports = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return reports;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".expected.yaml"))
        .collect();
    names.sort();
    for n in names {
        let path = dir.join(&n);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let rep = match parse_yaml(&text) {
            Ok(doc) => verify_doc(&n, &doc, read_fixture),
            Err(e) => {
                let mut r = GoldenReport {
                    file: n.clone(),
                    cases: Vec::new(),
                };
                r.push("parse", &n, Err(e));
                r
            }
        };
        reports.push(rep);
    }
    reports
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r##"
# golden 子集自测文档
version: 1
varint:
  - name: 单字节
    bytes: [0x05]
    value: 5
    consumed: 1
  - name: 九字节封顶
    hex: "80808080 80808080ff"
    value: -72057594037927936
    consumed: 9
strings:
  - name: utf8
    bytes: [3, 4, 0x61, 0x62, 0x63, 0x64]
    value: "abcd"
    encoding: utf8
  - name: null
    bytes: [0]
    value: null
    encoding: null
timestamp:
  - name: identity
    startNanos: 1000
    startTicks: 5
    ticksPerSecond: 1000000000
    tick: 8
    expectNanos: 1003
    quality: ok
"##;

    #[test]
    fn yaml_subset_parses_maps_seqs_and_flow() {
        let d = parse_yaml(DOC).unwrap();
        assert_eq!(d.get("version").unwrap().as_i64().unwrap(), 1);
        let vs = d.get("varint").unwrap().as_seq().unwrap();
        assert_eq!(vs.len(), 2);
        assert_eq!(vs[1].get("name").unwrap().as_str().unwrap(), "九字节封顶");
        assert_eq!(vs[0].get("value").unwrap().as_i64().unwrap(), 5);
        assert_eq!(d.get("strings").unwrap().as_seq().unwrap().len(), 2);
        assert_eq!(d.get("timestamp").unwrap().as_seq().unwrap().len(), 1);
    }

    #[test]
    fn yaml_rejects_tabs_and_odd_indent() {
        assert!(parse_yaml("a:\n\tb: 1\n").is_err());
        assert!(parse_yaml("a:\n   b: 1\n").is_err());
        assert!(parse_yaml("").is_err());
        assert!(parse_yaml("key\n").is_err());
    }

    #[test]
    fn bytes_accept_both_hex_string_and_list() {
        let d = parse_yaml("a:\n  hex: \"46 4c\"\n  bytes: [1, 0x02]\n").unwrap();
        // bytes_at 作用于单条用例的映射，不是顶层文档
        let item = d.get("a").unwrap();
        // hex 优先（同一份文档里两种写法都可用）
        assert_eq!(Yaml::bytes_at(item, "bytes").unwrap(), vec![0x46, 0x4c]);
        let e = parse_yaml("a:\n  bytes: [1, 0x02]\n").unwrap();
        assert_eq!(
            Yaml::bytes_at(e.get("a").unwrap(), "bytes").unwrap(),
            vec![1, 2]
        );
        assert!(Yaml::bytes_at(e.get("a").unwrap(), "missing").is_err());
        let bad = parse_yaml("a:\n  hex: \"464\"\n").unwrap();
        assert!(Yaml::bytes_at(bad.get("a").unwrap(), "bytes").is_err());
    }

    #[test]
    fn golden_cases_pass_on_subset_doc() {
        let d = parse_yaml(DOC).unwrap();
        let rep = verify_doc("inline", &d, &|_| None);
        assert_eq!(rep.total(), 5, "{:?}", rep.cases);
        let fails: Vec<_> = rep.failures();
        assert!(fails.is_empty(), "{fails:?}");
        let groups: Vec<&str> = rep.cases.iter().map(|c| c.group.as_str()).collect();
        assert_eq!(
            groups,
            vec!["varint", "varint", "strings", "strings", "timestamp"]
        );
    }

    #[test]
    fn failing_expectation_is_reported_not_panicked() {
        let d = parse_yaml("varint:\n  - name: 错的\n    bytes: [0x01]\n    value: 99\n").unwrap();
        let rep = verify_doc("x", &d, &|_| None);
        assert_eq!(rep.passed(), 0);
        assert_eq!(rep.failures().len(), 1);
        assert!(rep.failures()[0].detail.contains("值不符"));
    }

    #[test]
    fn missing_fixture_for_walk_group_is_a_failure_not_panic() {
        let d = parse_yaml("walk:\n  name: 样本\n  file: nope\n  events: 1\n").unwrap();
        let rep = verify_doc("x", &d, &|_| None);
        assert_eq!(rep.failures().len(), 1);
        assert!(rep.failures()[0].detail.contains("找不到样本"));
    }
}
