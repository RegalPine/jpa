//! protobuf wire 层 reader（WP-P6-009 / P6 计划 §Stage 3.1）。
//!
//! 规范依据：`JPA-03-009 §18.2`（第 3 条「保留未知字段的兼容策略」、第 4 条
//! 「统一处理错误和部分成功」）、`JPA-07-004 §17.3`（资源耗尽防御）、
//! 裁定 **O3**（不引 `prost` / `opentelemetry-proto` / `protoc`，与 JFR、HPROF
//! 同为自研解码）。
//!
//! ## 只实现四类能承载数据的线型
//!
//! protobuf 的 wire type 有 8 个取值，其中 **0 / 1 / 2 / 5** 承载数据
//! （varint、64-bit、length-delimited、32-bit），**3 / 4** 是历史上的 group
//! （proto3 已弃用且无法在无 schema 时安全跳过）、**6 / 7** 保留未用。
//! 本 reader 对后四类不猜：`next_field` 产出 [`WireVal::Invalid`]，让上层
//! **计上数并保留标签**，而不是整份判废（§18.2 第 3 条）——静默丢弃会让
//! 「读不懂」伪装成「没有未知字段」。
//!
//! ## 三条不 panic 的护栏（POC-12 实测口径）
//!
//! | 护栏 | 取值 | 依据 |
//! |---|---|---|
//! | 单段长度上界 [`MAX_LEN`] | 16 MiB | 与 `tests/fixtures/scripts/otlp-census.py` 同值（`MAX_LEN = 16 * 1024 * 1024`），golden 的畸形输入错误串里写死的是 `16777216` |
//! | 嵌套深度上界 [`MAX_DEPTH`] | 64 | 同上（census `MAX_DEPTH = 64`），且 `poc/reports/POC-12-实验报告.md §4` 的资源护栏表登记的也是 64 |
//! | 越界读 | 一律 [`DecodeError::UnexpectedEof`] | 长度字段可信度为零时不得据此分配内存 |
//!
//! ⚠ **`MAX_DEPTH` 与 POC 代码里的常量不同值**：`poc/poc-12-trace/src/otlp.rs:17`
//! 写的是 32，而该 POC 的 selftest 用 `otlp::MAX_DEPTH + 8` 这种相对层数构造，
//! 报告文字与清单器用的是 64——差异因此从未被暴露。本轮取 **64**（报告 + 独立
//! 清单器两处的口径），夹具实际最大嵌套深度 ≤ 9，两个取值都不会改变任何已归档
//! 数字。该 POC 侧的常量/文字不一致已登记为 Stage 6 清单的纪律偏差候选。
//!
//! ## 错误文案是契约，不是措辞
//!
//! [`DecodeError`] 的 `Display` 输出逐字进了 golden
//! （`tests/golden/trace/GD-P27-negative-and-GD-P20-synthetic.yaml` 的
//! `malformed_input_behaviors` 四项），并由 `tests/fuzz_regressions.rs` 断言。
//! 改文案 = 改 golden = 需要重采夹具，因此这里不允许顺手润色。

use std::error::Error;
use std::fmt;

/// 单段 length-delimited 的最大长度（防恶意 length 造成 OOM，§17.3）。
///
/// 刻意写成 `16 * 1024 * 1024` 而不是 `1 << 24`：前者与 `otlp-census.py`
/// 的表达式逐字对应，跨语言对账时不需要再心算一次。
pub const MAX_LEN: usize = 16 * 1024 * 1024;

/// 消息嵌套深度上限（防递归爆栈）。取值依据见模块头的护栏表。
pub const MAX_DEPTH: usize = 64;

/// 解码错误。
///
/// 每条都带**位置**（字节下标），因为 §19.1 的溯源要求「哪一条记录、哪个偏移」
/// 能被回答；无位置的错误在 fuzz 崩溃闭环里无法复现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// 声明的长度超出剩余字节
    UnexpectedEof {
        /// 该字段的起始偏移
        at: usize,
    },
    /// 长度字段本身溢出（`pos + n` 无法表示）
    LengthOverflow {
        /// 起始偏移
        at: usize,
    },
    /// 声明长度超过 [`MAX_LEN`]
    LengthExceedsLimit {
        /// 长度 varint 之后的偏移
        at: usize,
        /// 声明的长度
        len: usize,
        /// 上界
        limit: usize,
    },
    /// 嵌套深度超过 [`MAX_DEPTH`]
    DepthExceedsLimit {
        /// 触发的深度
        depth: usize,
    },
    /// varint 非法（超过 10 字节、字段号为 0 等）
    MalformedVarint {
        /// 出错偏移
        at: usize,
    },
    /// 必需字段缺失（与「长度非法」刻意区分，见 [`DecodeError::BadIdLength`]）
    RequiredFieldMissing(&'static str),
    /// 标识长度不符合规范（traceId 必须 16 字节、spanId 必须 8 字节）
    BadIdLength {
        /// 字段名
        field: &'static str,
        /// 实际长度
        got: usize,
    },
    /// 值本身无法落到规范类型（`AnyValue` 未识别分支、base64 非法、JSON 形状不符）
    UnsupportedValue(&'static str),
}

impl fmt::Display for DecodeError {
    /// 文案与 golden 逐字对应，改动即回归。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::UnexpectedEof { at } => write!(f, "unexpected eof at {at}"),
            DecodeError::LengthOverflow { at } => write!(f, "length-delimited overflow at {at}"),
            DecodeError::LengthExceedsLimit { at, len, limit } => {
                write!(f, "length {len} exceeds limit {limit} at {at}")
            }
            DecodeError::DepthExceedsLimit { depth } => {
                write!(f, "nesting depth {depth} exceeds limit")
            }
            DecodeError::MalformedVarint { at } => write!(f, "malformed varint at {at}"),
            DecodeError::RequiredFieldMissing(n) => write!(f, "required field missing: {n}"),
            DecodeError::BadIdLength { field, got } => {
                write!(f, "{field} has invalid length {got}")
            }
            DecodeError::UnsupportedValue(s) => write!(f, "unsupported value: {s}"),
        }
    }
}

impl Error for DecodeError {}

/// 一个字段值。
///
/// 命名与 protobuf 的 wire type 一一对应，`Invalid` 是唯一不带数据的变体——
/// 它的存在就是「本 reader 读不懂这条线型」的机器可见证据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireVal {
    /// wire type 0
    Varint(u64),
    /// wire type 1（固定 8 字节，保留原始小端字节而不换算：
    /// `startTimeUnixNano` 与 `fixed64` 的语义差别要能复原）
    Fixed64([u8; 8]),
    /// wire type 2
    Len(Vec<u8>),
    /// wire type 5（固定 4 字节）
    Fixed32([u8; 4]),
    /// 无法识别的 wire type（3/4/6/7）：保留原始 wire 号而不是丢弃，供质量上报。
    Invalid {
        /// 原始 wire type
        wire: u8,
    },
}

/// 一条已读出的字段（字段号 + 线型 + 值）。
#[derive(Debug, Clone)]
pub struct Field {
    /// 字段号
    pub num: u32,
    /// 线型编号
    pub wire: u8,
    /// 值
    pub val: WireVal,
}

/// 极简 protobuf reader。只实现 OTLP 需要的四类线型。
///
/// 与 POC 件（`poc/poc-12-trace/src/otlp.rs`）逐字同形：那份实现已被 GD-P25~P29
/// 五件夹具与 `otlp-census.py` 的独立计数共同验证过，产品侧没有理由重写一套
/// 不同的边界行为（重写会让「POC 结论是否仍成立」变成无法对账的问题）。
#[derive(Debug)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    /// 当前嵌套深度（经 [`Reader::sub`] 递增，对外用 [`Reader::depth`] 读）
    depth: usize,
}

impl<'a> Reader<'a> {
    /// 以完整字节构造（深度从 0 起算）。
    pub fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            depth: 0,
        }
    }

    /// 是否已读完。
    pub fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// 当前偏移。
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// 当前嵌套深度（`Reader::new` 起于 0，每经 [`Reader::sub`] 递增）。
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// 缓冲区总长度（用于上报「已处理字节」）。
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    fn byte(&mut self) -> Result<u8, DecodeError> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or(DecodeError::UnexpectedEof { at: self.pos })?;
        self.pos += 1;
        Ok(b)
    }

    /// 读 varint。第 11 个续位字节即判非法（u64 最多 10 字节）。
    pub fn varint(&mut self) -> Result<u64, DecodeError> {
        let start = self.pos;
        let mut out: u64 = 0;
        let mut shift = 0u32;
        loop {
            let b = self.byte()?;
            if shift >= 64 {
                return Err(DecodeError::MalformedVarint { at: start });
            }
            out |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
        }
    }

    /// 读一个 tag，返回 (字段号, wire type)。
    ///
    /// 字段号 0 在 protobuf 里非法，因此按 [`DecodeError::MalformedVarint`] 处理，
    /// 偏移取 tag 的首字节——GD-P27 的 `zero_length_tag` 负样本断言的就是这条。
    pub fn tag(&mut self) -> Result<(u32, u8), DecodeError> {
        let v = self.varint()?;
        let field = (v >> 3) as u32;
        let wire = (v & 0x07) as u8;
        if field == 0 {
            return Err(DecodeError::MalformedVarint {
                at: self.pos.saturating_sub(1),
            });
        }
        Ok((field, wire))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(DecodeError::LengthOverflow { at: self.pos })?;
        if end > self.buf.len() {
            return Err(DecodeError::UnexpectedEof { at: self.pos });
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    /// 跳过一条已知线型的值（不计入未知数时使用；本轮上层一律自己计数）。
    pub fn skip(&mut self, wire: u8) -> Result<(), DecodeError> {
        match wire {
            0 => {
                self.varint()?;
                Ok(())
            }
            1 => {
                self.take(8)?;
                Ok(())
            }
            2 => {
                let len = self.varint()? as usize;
                if len > MAX_LEN {
                    return Err(DecodeError::LengthExceedsLimit {
                        at: self.pos,
                        len,
                        limit: MAX_LEN,
                    });
                }
                self.take(len)?;
                Ok(())
            }
            5 => {
                self.take(4)?;
                Ok(())
            }
            _w => Err(DecodeError::MalformedVarint { at: self.pos }),
        }
        .map_err(|_| DecodeError::UnexpectedEof { at: self.pos })
    }

    /// 读下一个字段；已到尾返回 `None`。
    ///
    /// 非法 wire type **不报错**而是产出 [`WireVal::Invalid`]：一条畸形字段不得
    /// 让整份文档判废（§18.2 第 4 条「统一处理错误和部分成功」），但也不能当它
    /// 不存在——上层必须把它计入 `unknown_field_count`。
    ///
    /// 对 group（线型 3/4）只**消费 tag**、不猜载荷：无 schema 时既无法定位配对的
    /// end-group，也无法安全跳过。因此指针停在 tag 之后继续扫描——后续字节可能被
    /// 解成一批垃圾字段号，但它们全部落进未知计数（宁可多计未知也不静默丢弃，
    /// 更不允许据此认为文档有效）。每读一个 tag 至少推进 1 字节，不存在死循环。
    pub fn next_field(&mut self) -> Result<Option<Field>, DecodeError> {
        if self.is_empty() {
            return Ok(None);
        }
        // `at` 在 tag 之前取样：`take` 失败时报的是「这个字段从哪开始读不通」，
        // 而不是「指针已经跑到哪」。GD-P27 的 `truncated_tail_bytes` 期望值
        // `unexpected eof at 0` 依赖这一点（整份文档就是一个大 length-delimited
        // 段，被截断后首个字段的起点即 0）。
        let at = self.pos;
        let (num, wire) = self.tag()?;
        let val = match wire {
            0 => WireVal::Varint(
                self.varint()
                    .map_err(|_| DecodeError::UnexpectedEof { at })?,
            ),
            1 => {
                let b = self
                    .take(8)
                    .map_err(|_| DecodeError::UnexpectedEof { at })?;
                let mut a = [0u8; 8];
                a.copy_from_slice(b);
                WireVal::Fixed64(a)
            }
            2 => {
                let len = self.varint()? as usize;
                if len > MAX_LEN {
                    return Err(DecodeError::LengthExceedsLimit {
                        at: self.pos,
                        len,
                        limit: MAX_LEN,
                    });
                }
                let b = self
                    .take(len)
                    .map_err(|_| DecodeError::UnexpectedEof { at })?
                    .to_vec();
                WireVal::Len(b)
            }
            5 => {
                let b = self
                    .take(4)
                    .map_err(|_| DecodeError::UnexpectedEof { at })?;
                let mut a = [0u8; 4];
                a.copy_from_slice(b);
                WireVal::Fixed32(a)
            }
            other => WireVal::Invalid { wire: other },
        };
        Ok(Some(Field { num, wire, val }))
    }

    /// 深度受控的子消息 reader：超限立即失败，不递归下去。
    pub fn sub<'b>(&'b self, buf: &'b [u8]) -> Result<Reader<'b>, DecodeError> {
        if self.depth + 1 > MAX_DEPTH {
            return Err(DecodeError::DepthExceedsLimit {
                depth: self.depth + 1,
            });
        }
        Ok(Reader {
            buf,
            pos: 0,
            depth: self.depth + 1,
        })
    }
}

/// 字节 → 小写十六进制（`JPA-03-009 §6.4`「标准 Trace ID/Span ID 必须保留原始
/// 二进制语义，展示时可采用标准十六进制形式」——本仓库的内部表示是 hex 字符串，
/// 因此原始字节与展示形式**都**留得住：原始字节在 `messages::Span` 的解码过程内
/// 完整保留，出解析层后按 §17.3 的 TEXT 列落 hex）。
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 四类承载数据的线型各读一次，字段号与值都对得上。
    #[test]
    fn four_wire_types_round_trip() {
        //  field1 varint 30 | field2 fixed64 8B | field3 len "ab" | field4 fixed32 4B
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0x08, 0x1e]);
        buf.extend_from_slice(&[0x11, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
        buf.extend_from_slice(&[0x1a, 0x02, b'a', b'b']);
        buf.extend_from_slice(&[0x25, 0xde, 0xad, 0xbe, 0xef]);
        let mut r = Reader::new(&buf);
        assert!(matches!(
            r.next_field().unwrap(),
            Some(Field {
                num: 1,
                val: WireVal::Varint(30),
                ..
            })
        ));
        assert!(matches!(
            r.next_field().unwrap(),
            Some(Field {
                num: 2,
                val: WireVal::Fixed64(_),
                ..
            })
        ));
        assert!(matches!(
            r.next_field().unwrap(),
            Some(Field {
                num: 3,
                val: WireVal::Len(ref b),
                ..
            }) if b == b"ab"
        ));
        assert!(matches!(
            r.next_field().unwrap(),
            Some(Field {
                num: 4,
                val: WireVal::Fixed32(_),
                ..
            })
        ));
        assert!(r.next_field().unwrap().is_none());
    }

    /// 保留线型（3/4/6/7）产出 `Invalid` 而不是报错，让上层能计上未知字段数。
    #[test]
    fn reserved_wire_types_surface_as_invalid_not_error() {
        for wire in [3u8, 4, 6, 7] {
            // tag = (字段号 1 << 3) | wire —— 字段号必须是 1，写成 `vec![wire, ..]`
            // 会得到字段号 0（非法），测的是另一条护栏。
            let buf = vec![(1u8 << 3) | wire, 0x01];
            let mut r = Reader::new(&buf);
            let first = r
                .next_field()
                .unwrap_or_else(|error| panic!("wire {wire} 不得报错: {error}"));
            assert!(matches!(first.unwrap().val, WireVal::Invalid { wire: w } if w == wire));
        }
    }

    /// 字段号 0 非法：报 `malformed varint`，偏移取 tag 首字节。
    #[test]
    fn zero_field_number_is_malformed_varint() {
        let mut r = Reader::new(&[0x00]);
        let error = r.next_field().expect_err("字段号 0 必须判非法");
        assert_eq!(error.to_string(), "malformed varint at 0");
    }

    /// 恶意长度：报上界而不是分配内存（golden 逐字断言的实际串）。
    #[test]
    fn oversized_length_reports_limit_with_position() {
        let mut r = Reader::new(&[0x0a, 0xff, 0xff, 0xff, 0x7f, 0x01]);
        let error = r.next_field().expect_err("长度越界必须失败");
        assert_eq!(
            error.to_string(),
            format!("length 268435455 exceeds limit {MAX_LEN} at 5")
        );
    }

    /// 截断输入只报 eof，不 panic、不越界读。
    #[test]
    fn truncated_input_is_error_not_panic() {
        let mut r = Reader::new(&[0x0a, 0x10, 0x01, 0x02]);
        let error = r.next_field().expect_err("声明 16 字节只有 2 字节");
        assert_eq!(error.to_string(), "unexpected eof at 0");
    }

    /// 深度护栏：超过 [`MAX_DEPTH`] 立即失败。
    ///
    /// 构造方式是**真嵌套字节**而不是手写 `sub` 链：`Reader::sub` 返回的 reader
    /// 借用父 reader，链式重新赋值过不了借用检查，而真实解码路径本来就是递归
    /// 进入子消息（`ExportTraceServiceRequest` → … → `Span` → `Event`），
    /// 因此这里用递归 walker 复现同一条护栏。
    #[test]
    fn nesting_beyond_limit_is_rejected() {
        /// 造 `levels` 层嵌套的 length-delimited 文档（每层一个字段号 1）。
        fn nest(levels: usize) -> Vec<u8> {
            if levels == 0 {
                return Vec::new();
            }
            let inner = nest(levels - 1);
            let mut out = vec![0x0a];
            // 内联 varint 长度（层数少，单字节不够时按续位写）
            let mut n = inner.len() as u64;
            loop {
                let byte = (n & 0x7F) as u8;
                n >>= 7;
                out.push(if n == 0 { byte } else { byte | 0x80 });
                if n == 0 {
                    break;
                }
            }
            out.extend_from_slice(&inner);
            out
        }
        /// 递归下钻，返回到达过的最大深度。
        fn walk(r: &mut Reader<'_>) -> Result<usize, DecodeError> {
            let mut deepest = r.depth();
            while let Some(f) = r.next_field()? {
                if let WireVal::Len(b) = f.val {
                    let mut sub = r.sub(&b)?;
                    deepest = deepest.max(walk(&mut sub)?);
                }
            }
            Ok(deepest)
        }

        // 恰好到上限：必须成功（上限本身是可用的，不是「差一格」）
        let ok = nest(MAX_DEPTH);
        assert_eq!(
            walk(&mut Reader::new(&ok)).expect("上限内不得失败"),
            MAX_DEPTH,
            "深度计数应从 1 递增到 {MAX_DEPTH}"
        );
        // 超过一层：立即失败，不继续递归
        let deep = nest(MAX_DEPTH + 1);
        let error = walk(&mut Reader::new(&deep)).expect_err("超过上限必须失败");
        assert_eq!(error.to_string(), "nesting depth 65 exceeds limit");
    }
}
