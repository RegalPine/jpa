//! identifier 宽度与基本类型表（JPA-03-007 §3.3、§3.5、§7.5）。
//!
//! 本模块存在的唯一理由是把两条**实测踩过就必错**的事实固化成类型：
//!
//! 1. **objId 宽度只能来自文件头**（§3.3 原文「不得将所有 HPROF 对象 ID 固定为
//!    32 位或 64 位」）。[`IdentifierSize`] 没有 `Default`，构造不出「未指定宽度」
//!    的游标——写代码时漏读 header 会编译失败，而不是静默产出垃圾对象表。
//! 2. **基本类型码到字节宽度的映射只有八档 + object**。POC-04 的教训是类型码写错
//!    不会立刻报错，症状是「第一条子记录之后整段错位」，因此这里连
//!    [`type_name`] / [`prim_sig`] 一起给出，让 JVM 签名写法（`[I` 而不是 `[int`）
//!    与活体臂 `jcmd GC.class_histogram` 能逐行对上。

use std::fmt;

/// 解析中止原因。
///
/// **任何越界都走这里，绝不 panic**：本 crate 的输出要喂 fuzz 目标（P5 计划
/// Stage 7.3 的第 5 目标），任意字节序列都必须得到「可解释的中止」而不是崩溃。
/// `at` 是绝对字节偏移——JPA-07-004 §18.2 第 3 条要求错误必须能回指位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    /// 想要 `want` 字节，只剩 `got`
    Truncated {
        /// 中止处的绝对字节偏移
        at: u64,
        /// 需要的字节数
        want: usize,
        /// 实际只剩的字节数
        got: usize,
    },
    /// 子记录越出所在 heap 段的边界（§3.4 第 3 条「限制读取范围」）
    SubrecordOverflow {
        /// 越界处的绝对字节偏移
        at: u64,
    },
    /// 结构非法（类型码未知、identifier size 不合法等）
    Invalid {
        /// 出错处的绝对字节偏移
        at: u64,
        /// 稳定原因码（写进 issue 文本，测试逐字对账）
        what: &'static str,
    },
    /// 超出资源预算（§11.5 七项预算里的内存/单记录长度两项）
    Budget {
        /// 判定处的绝对字节偏移
        at: u64,
        /// 按声明需要的字节数
        needed: u64,
        /// 当时可用的字节数
        budget: u64,
    },
}

impl Halt {
    /// 中止位置（供 issue 与错误定位复用）。
    pub const fn at(&self) -> u64 {
        match self {
            Halt::Truncated { at, .. }
            | Halt::SubrecordOverflow { at }
            | Halt::Invalid { at, .. } => *at,
            Halt::Budget { at, .. } => *at,
        }
    }

    /// 是「输入不够」还是「输入坏了」：前者在 `resume_offset` 之后可继续，
    /// 后者必须降级（§3.4 第 6 条）。
    pub const fn is_truncation(&self) -> bool {
        matches!(self, Halt::Truncated { .. })
    }
}

impl fmt::Display for Halt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Halt::Truncated { at, want, got } => {
                write!(f, "truncated@{at}: want {want} got {got}")
            }
            Halt::SubrecordOverflow { at } => write!(f, "subrecord-overflow@{at}"),
            Halt::Invalid { at, what } => write!(f, "invalid({what})@{at}"),
            Halt::Budget { at, needed, budget } => {
                write!(f, "budget@{at}: need {needed} > {budget}")
            }
        }
    }
}

/// 本 crate 内部的 Result 别名。
pub type HResult<T> = Result<T, Halt>;

/// identifier（objId / stringId / classId）的字节宽度。
///
/// 只有两档合法值：规范提到过 2 字节实现，但 JDK 与 HotSpot 从不产出，且
/// POC-04 实测两臂（JDK 8 x86_64 / JDK 21 aarch64）**同为 8 字节**——压缩 oop
/// 不影响 HPROF 的标识宽度（P5 入口文档 **D-82**）。因此这里不给
/// 「未知宽度」留档位：宽度未知时根本不应构造游标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentifierSize {
    /// 32 位标识（合成件的 id4 臂覆盖，GD-P10 的 `identifier_size=4` 构造件）
    Bits32,
    /// 64 位标识（真实 dump 的唯一实测取值）
    Bits64,
}

impl IdentifierSize {
    /// 全部合法宽度（用于跨宽度回归用例：两臂必须跑同一份断言）。
    pub const ALL: [IdentifierSize; 2] = [IdentifierSize::Bits32, IdentifierSize::Bits64];

    /// 按文件头的 u4 取值判定；**其它值一律拒绝**而不是回退到 8 字节。
    ///
    /// 回退会让一份损坏的 dump 产出「看起来完整」的对象表，比报错危险得多。
    pub const fn from_u64(value: u64) -> Option<Self> {
        match value {
            4 => Some(IdentifierSize::Bits32),
            8 => Some(IdentifierSize::Bits64),
            _ => None,
        }
    }

    /// 字节宽度。
    pub const fn bytes(self) -> usize {
        match self {
            IdentifierSize::Bits32 => 4,
            IdentifierSize::Bits64 => 8,
        }
    }

    /// 数值写法（写入 IR 与快照摘要时使用，避免下游再猜）。
    pub const fn value(self) -> u64 {
        match self {
            IdentifierSize::Bits32 => 4,
            IdentifierSize::Bits64 => 8,
        }
    }

    /// 稳定标签（入库字段；改名即破坏性变更）。
    pub const fn label(self) -> &'static str {
        match self {
            IdentifierSize::Bits32 => "ID32",
            IdentifierSize::Bits64 => "ID64",
        }
    }
}

/// 基本类型码 → 字节宽度。
///
/// 返回 `None` 表示类型码未知——调用方必须中止而不是按「假定 4 字节」硬读。
/// 类型码 `2`（object）在此返回 `Some(0)` 之外的特殊值不方便，故由
/// [`is_object_type`] 单独判定，本函数对 `2` 返回 `None`。
pub const fn basic_width(type_code: u8) -> Option<usize> {
    match type_code {
        4 | 8 => Some(1),
        5 | 9 => Some(2),
        6 | 10 => Some(4),
        7 | 11 => Some(8),
        _ => None,
    }
}

/// 类型码是否为对象引用（宽度 = identifier size，由调用方按 header 处理）。
pub const fn is_object_type(type_code: u8) -> bool {
    type_code == 2
}

/// 基本类型码的规范名（小写，与 HPROF 文档一致）。
pub const fn type_name(type_code: u8) -> &'static str {
    match type_code {
        2 => "object",
        4 => "boolean",
        5 => "char",
        6 => "float",
        7 => "double",
        8 => "byte",
        9 => "short",
        10 => "int",
        11 => "long",
        _ => "unknown",
    }
}

/// 基本类型码的 JVM 签名写法（数组类名的元素部分）。
///
/// 写成 `[int` 会让活体对照（`jcmd GC.class_histogram`）一行都对不上——
/// 类名比对必须走 JVM 原生签名（P5 入口文档 裁定 §2 第 ③ 臂）。
pub const fn prim_sig(type_code: u8) -> &'static str {
    match type_code {
        4 => "Z",
        5 => "C",
        6 => "F",
        7 => "D",
        8 => "B",
        9 => "S",
        10 => "I",
        11 => "J",
        _ => "?",
    }
}

/// 本 crate 的字节游标（一段已读入内存的连续字节 + 绝对偏移基址）。
///
/// 所有读法都先判剩余量，越界返回 [`Halt::Truncated`]；因此本类型可以安全地
/// 作用在**任意**字节切片上（fuzz 输入、截断夹具都算）。
#[derive(Debug, Clone)]
pub struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
    base: u64,
    idsize: IdentifierSize,
}

impl<'a> Cursor<'a> {
    /// 以 `base` 为绝对起点包一段字节。
    pub const fn new(buf: &'a [u8], base: u64, idsize: IdentifierSize) -> Self {
        Self {
            buf,
            pos: 0,
            base,
            idsize,
        }
    }

    /// 剩余可读字节数。
    pub const fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// 当前绝对偏移。
    pub const fn offset(&self) -> u64 {
        self.base + self.pos as u64
    }

    /// 是否已消费完本段。
    pub const fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn need(&self, n: usize) -> HResult<()> {
        if self.remaining() < n {
            Err(Halt::Truncated {
                at: self.offset(),
                want: n,
                got: self.remaining(),
            })
        } else {
            Ok(())
        }
    }

    /// u1。
    pub fn u1(&mut self) -> HResult<u8> {
        self.need(1)?;
        let value = self.buf[self.pos];
        self.pos += 1;
        Ok(value)
    }

    /// u2（HPROF 全程大端）。
    pub fn u2(&mut self) -> HResult<u16> {
        self.need(2)?;
        let value = u16::from_be_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(value)
    }

    /// u4。
    pub fn u4(&mut self) -> HResult<u32> {
        self.need(4)?;
        let value = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(value)
    }

    /// u8。
    pub fn u8(&mut self) -> HResult<u64> {
        self.need(8)?;
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_be_bytes(bytes))
    }

    /// identifier：宽度**只**取自 header。32 位臂高位补零成 `u64` 存放，
    /// 因此跨宽度回归可以直接比 `u64` 值。
    pub fn id(&mut self) -> HResult<u64> {
        match self.idsize {
            IdentifierSize::Bits32 => self.u4().map(u64::from),
            IdentifierSize::Bits64 => self.u8(),
        }
    }

    /// 取一段字节。
    pub fn take(&mut self, n: usize) -> HResult<&'a [u8]> {
        self.need(n)?;
        let slice = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    /// 跳过 `n` 字节（不复制，用于原始数组元素数据）。
    pub fn skip(&mut self, n: usize) -> HResult<()> {
        self.need(n)?;
        self.pos += n;
        Ok(())
    }

    /// 读一个字段值：object 返回被引用 ID，其余返回原始数值。
    ///
    /// 基本类型**不按小端/符号解释**：HPROF 存的是大端原始字节，值语义属分析层，
    /// 这里只保证「消费正确的字节数」，避免整段错位。
    pub fn value(&mut self, type_code: u8) -> HResult<u64> {
        if is_object_type(type_code) {
            return self.id();
        }
        match basic_width(type_code) {
            Some(1) => self.u1().map(u64::from),
            Some(2) => self.u2().map(u64::from),
            Some(4) => self.u4().map(u64::from),
            Some(8) => self.u8(),
            _ => Err(Halt::Invalid {
                at: self.offset(),
                what: "bad-basic-type",
            }),
        }
    }

    /// 只跳过一个字段值（不需要值本身时使用，语义与 [`Cursor::value`] 一致）。
    pub fn skip_value(&mut self, type_code: u8) -> HResult<()> {
        if is_object_type(type_code) {
            return self.skip(self.idsize.bytes());
        }
        match basic_width(type_code) {
            Some(n) => self.skip(n),
            None => Err(Halt::Invalid {
                at: self.offset(),
                what: "bad-basic-type",
            }),
        }
    }

    /// 声明的宽度（数组元素数 × 单元素宽度这类对账需要它）。
    pub const fn identifier_size(&self) -> IdentifierSize {
        self.idsize
    }
}

/// 计算一段字节里 `count` 个 `type_code` 值的总宽度；类型码未知即报错。
///
/// 不用 `const fn`：`Option::ok_or` 在当前工具链上还不是 const，强行 const
/// 只会把调用点逼成 `match`，可读性反而下降。
pub fn value_span(type_code: u8, count: u64, idsize: IdentifierSize) -> HResult<u64> {
    let width = if is_object_type(type_code) {
        idsize.bytes() as u64
    } else {
        match basic_width(type_code) {
            Some(n) => n as u64,
            None => {
                return Err(Halt::Invalid {
                    at: 0,
                    what: "bad-basic-type",
                })
            }
        }
    };
    count.checked_mul(width).ok_or(Halt::Invalid {
        at: 0,
        what: "element-count-overflow",
    })
}
