//! HPROF 二进制格式原语（JPA-03-007 §3.2–§3.6）。
//!
//! 本模块是 POC-04 的**自含实现**：不引 jpa-* crate（JPA-09-005 §4.1），也不用现成
//! HPROF crate（`--offline` + 零新增外部依赖，裁定 §7）。结论固化后按计划 Stage 3.1
//! 迁移到 `crates/parser-hprof`。
//!
//! 三条决定实现的格式硬事实（全部实测取证，见 POC-04 报告 §10）：
//! 1. 顶层记录 = `u1 tag | u4 delta | u4 length | payload` —— **delta 在 length 之前**。
//!    写反会得到完全随机的记录流，而且未必立刻报错。
//! 2. identifier 宽度**只来自 header**，不得把所有 objId 固定 32/64 位（§3.3）；
//!    GC Root 子记录里还藏着 identifier（JNI global 的 handle），宽度同样取 header。
//! 3. 段内子记录必须**限制读取范围**（§3.4 第 2/3 条）：越出段边界只能判畸形，
//!    不能顺着读到下一条顶层记录。

use std::fmt;
use std::io;

// 顶层记录 tag（JVM TI HPROF 规范值，与 tests/fixtures/scripts/hprof-census.py 同步）。
// HEAP_DUMP_END 是 **0x2C**：写成 0x2B/0x2D 不会报错，只会让每条真实 dump 的收尾记录
// 掉进「未知记录」桶并连带把 degraded 置 1 —— POC-04 的 Python 臂就先踩过这个坑。
pub const TAG_STRING: u8 = 0x01;
pub const TAG_LOAD_CLASS: u8 = 0x02;
pub const TAG_UNLOAD_CLASS: u8 = 0x03;
pub const TAG_STACK_FRAME: u8 = 0x04;
pub const TAG_STACK_TRACE: u8 = 0x05;
pub const TAG_ALLOC_CONTEXT: u8 = 0x06;
pub const TAG_START_THREAD: u8 = 0x07;
pub const TAG_END_THREAD: u8 = 0x08;
/// HPROF_GC_ROOT_THREAD_OBJECT（0x0A）已废弃，HotSpot 不再写，仍需识别而不当未知。
pub const TAG_GC_ROOT_THREAD_OBJ_DEPRECATED: u8 = 0x0A;
pub const TAG_HEAP_DUMP: u8 = 0x0C;
pub const TAG_CPU_SAMPLE: u8 = 0x0D;
pub const TAG_CONTROL_SETTINGS: u8 = 0x0E;
pub const TAG_OPEN_FILE: u8 = 0x0F;
pub const TAG_CLOSE_FILE: u8 = 0x10;
/// HotSpot 扩展（METHOD_TYPE / THREAD_GC_ROOT_TIME）：保留原始位置并计数，不伪装成标准记录。
pub const TAG_METHOD_TYPE: u8 = 0x12;
pub const TAG_THREAD_GC_ROOT_TIME: u8 = 0x13;
pub const TAG_HEAP_DUMP_SEGMENT: u8 = 0x1C;
pub const TAG_HEAP_DUMP_END: u8 = 0x2C;

/// §3.5 的 20 类 heap 子记录 + §3.6 的 HotSpot 扩展（0x89..0x8E / 0xFD / 0xFE）。
pub mod heap_tag {
    pub const ROOT_UNKNOWN: u8 = 0xFF;
    pub const ROOT_JNI_GLOBAL: u8 = 0x01;
    pub const ROOT_JNI_LOCAL: u8 = 0x02;
    pub const ROOT_JAVA_FRAME: u8 = 0x03;
    pub const ROOT_NATIVE_STACK: u8 = 0x04;
    pub const ROOT_STICKY_CLASS: u8 = 0x05;
    pub const ROOT_THREAD_BLOCK: u8 = 0x06;
    pub const ROOT_MONITOR_USED: u8 = 0x07;
    pub const ROOT_THREAD_OBJ: u8 = 0x08;
    pub const CLASS_DUMP: u8 = 0x20;
    pub const INSTANCE_DUMP: u8 = 0x21;
    pub const OBJECT_ARRAY_DUMP: u8 = 0x22;
    pub const PRIMITIVE_ARRAY_DUMP: u8 = 0x23;
    pub const ROOT_INTERNED_STR: u8 = 0x89;
    pub const ROOT_FINALIZING: u8 = 0x8A;
    pub const ROOT_DEBUGGER: u8 = 0x8B;
    pub const ROOT_REF_CLEANUP: u8 = 0x8C;
    pub const ROOT_VM_INTERNAL: u8 = 0x8D;
    pub const ROOT_JNI_MONITOR: u8 = 0x8E;
    pub const CLASS_DUMP_INFO: u8 = 0xFE;
    pub const GC_ROOT_INFO: u8 = 0xFD;
}

/// GC Root 分类（JPA-04-004 §6.1）。名字与 census 的 `hprof_root_<name>_count` 逐字对齐，
/// 否则第 ③ 臂对照与 B 类断言会因词表不匹配全线误判（P3 D-36 教训）。
///
/// 第三列是 objId **之后**的尾部字段：`I` = 一个 identifier（宽度取 header，绝不硬编码
/// 4）；`4` = 一个 u4；空串 = 无尾部。写错宽度会让整段 heap 记录从第二条起全部错位，
/// 症状是「对象数莫名其妙变小」而不是报错 —— POC-04 里最贵的一类静默缺陷。
pub const ROOT_TABLE: &[(u8, &str, &str)] = &[
    (heap_tag::ROOT_UNKNOWN, "unknown", ""),
    (heap_tag::ROOT_JNI_GLOBAL, "jni_global", "I"),
    (heap_tag::ROOT_JNI_LOCAL, "jni_local", "44"),
    (heap_tag::ROOT_JAVA_FRAME, "java_frame", "44"),
    (heap_tag::ROOT_NATIVE_STACK, "native_stack", "4"),
    (heap_tag::ROOT_STICKY_CLASS, "sticky_class", ""),
    (heap_tag::ROOT_THREAD_BLOCK, "thread_block", "4"),
    (heap_tag::ROOT_MONITOR_USED, "monitor_used", ""),
    (heap_tag::ROOT_THREAD_OBJ, "thread_object", "44"),
    (heap_tag::ROOT_INTERNED_STR, "interned_string", ""),
    (heap_tag::ROOT_FINALIZING, "finalizing", ""),
    (heap_tag::ROOT_DEBUGGER, "debugger", ""),
    (heap_tag::ROOT_REF_CLEANUP, "reference_cleanup", ""),
    (heap_tag::ROOT_VM_INTERNAL, "vm_internal", ""),
    (heap_tag::ROOT_JNI_MONITOR, "jni_monitor", "44"),
];

pub fn root_tail(tag: u8) -> Option<&'static str> {
    ROOT_TABLE
        .iter()
        .find(|(t, _, _)| *t == tag)
        .map(|(_, _, tail)| *tail)
}

pub fn root_name(tag: u8) -> &'static str {
    ROOT_TABLE
        .iter()
        .find(|(t, _, _)| *t == tag)
        .map(|(_, n, _)| *n)
        .unwrap_or("unmodeled")
}

/// HPROF 基本类型码 → 字节宽度（2 = object，宽度是 identifier，由调用方处理）。
pub fn basic_size(t: u8) -> Option<usize> {
    match t {
        4 | 8 => Some(1),
        5 | 9 => Some(2),
        6 | 10 => Some(4),
        7 | 11 => Some(8),
        2 => Some(0),
        _ => None,
    }
}

/// JVM 签名写法（`[I` / `[B`…）。写成 `[int` 会让活体臂（`jcmd GC.class_histogram`）
/// 一行都对不上。
pub fn prim_sig(t: u8) -> &'static str {
    match t {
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

/// 解析中止原因。**任何越界都走这里，绝不 panic**（fuzz 目标要吃任意输入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    Truncated { at: u64, want: usize, got: usize },
    SubrecordOverflow { at: u64 },
    Invalid { at: u64, what: &'static str },
    Injected { at: u64 },
    Budget { at: u64, needed: u64, budget: u64 },
}

impl fmt::Display for Halt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Halt::Truncated { at, want, got } => write!(f, "truncated@{at}: want {want} got {got}"),
            Halt::SubrecordOverflow { at } => write!(f, "subrecord-overflow@{at}"),
            Halt::Invalid { at, what } => write!(f, "invalid({what})@{at}"),
            Halt::Injected { at } => write!(f, "injected-abort@{at}"),
            Halt::Budget { at, needed, budget } => {
                write!(f, "budget@{at}: need {needed} > {budget}")
            }
        }
    }
}

pub type HResult<T> = Result<T, Halt>;

const fn bad_id(n: u64) -> &'static str {
    // const fn 里不能 format!，给可枚举的固定串即可（数值由 Halt::Invalid 的 at 定位）。
    match n {
        0 => "identifier-size-0",
        1 => "identifier-size-1",
        2 => "identifier-size-2",
        3 => "identifier-size-3",
        5..=7 => "identifier-size-5..7",
        _ => "identifier-size-9plus",
    }
}

/// 字节游标。
pub struct Cur<'a> {
    buf: &'a [u8],
    pub pos: usize,
    pub base: u64,
    pub idsize: usize,
}

impl<'a> Cur<'a> {
    pub fn new(buf: &'a [u8], base: u64, idsize: usize) -> Self {
        Self {
            buf,
            pos: 0,
            base,
            idsize,
        }
    }
    pub fn rest(&self) -> usize {
        self.buf.len() - self.pos
    }
    /// 当前缓冲区的末尾（= heap 段的 end）：段内不可继续时把游标臵到这里的唯一合法途径。
    pub fn buf_len(&self) -> usize {
        self.buf.len()
    }
    pub fn off(&self) -> u64 {
        self.base + self.pos as u64
    }
    fn need(&self, n: usize) -> HResult<()> {
        if self.rest() < n {
            Err(Halt::Truncated {
                at: self.off(),
                want: n,
                got: self.rest(),
            })
        } else {
            Ok(())
        }
    }
    pub fn u1(&mut self) -> HResult<u8> {
        self.need(1)?;
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }
    pub fn u2(&mut self) -> HResult<u32> {
        self.need(2)?;
        let v = u16::from_be_bytes([self.buf[self.pos], self.buf[self.pos + 1]]) as u32;
        self.pos += 2;
        Ok(v)
    }
    pub fn u4(&mut self) -> HResult<u32> {
        self.need(4)?;
        let v = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }
    pub fn u8(&mut self) -> HResult<u64> {
        self.need(8)?;
        let mut b = [0u8; 8];
        b.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_be_bytes(b))
    }
    /// identifier：宽度取自 header。4 位时高位补零（跨宽度回归用例靠它）。
    pub fn id(&mut self) -> HResult<u64> {
        match self.idsize {
            4 => Ok(self.u4()? as u64),
            8 => self.u8(),
            n => Err(Halt::Invalid {
                at: self.off(),
                what: bad_id(n as u64),
            }),
        }
    }
    pub fn take(&mut self, n: usize) -> HResult<&'a [u8]> {
        self.need(n)?;
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn skip(&mut self, n: usize) -> HResult<()> {
        self.need(n)?;
        self.pos += n;
        Ok(())
    }
    /// 跳过一个非对象字段值；类型码非法即中止（不猜宽度）。
    pub fn skip_value(&mut self, t: u8) -> HResult<()> {
        if t == 2 {
            return self.skip(self.idsize);
        }
        match basic_size(t) {
            Some(0) | None => Err(Halt::Invalid {
                at: self.off(),
                what: "bad-basic-type",
            }),
            Some(n) => self.skip(n),
        }
    }
    /// 读一个字段值：object 返回其 id，其余返回原始数值（本 PoC 不做小端解释）。
    pub fn read_value(&mut self, t: u8) -> HResult<u64> {
        if t == 2 {
            return self.id();
        }
        match basic_size(t) {
            Some(0) | None => Err(Halt::Invalid {
                at: self.off(),
                what: "bad-basic-type",
            }),
            Some(1) => Ok(self.u1()? as u64),
            Some(2) => Ok(self.u2()? as u64),
            Some(4) => Ok(self.u4()? as u64),
            Some(8) => Ok(self.u8()?),
            _ => unreachable!("basic_size 只可能返回 1/2/4/8"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub format: String,
    pub identifier_size: u64,
    pub timestamp_ms: u64,
    /// header 结束的字节偏移（= 首条顶层记录位置）。
    pub body_start: u64,
}

/// §3.2：`JAVA PROFILE 1.0.[0-3]` + NUL + u4 identifier_size + u8 timestamp。
/// identifier_size 必须 ∈ {4,8}：写死 8 会让 32 位臂读成垃圾而不是报错。
pub fn read_header<R: io::Read>(r: &mut R) -> HResult<Header> {
    let mut magic = [0u8; 20];
    let mut got = 0usize;
    let mut nul_at = None;
    while got < magic.len() {
        let n = r
            .read(&mut magic[got..got + 1])
            .map_err(|_| Halt::Invalid {
                at: 0,
                what: "header-read",
            })?;
        if n == 0 {
            return Err(Halt::Truncated {
                at: 0,
                want: 1 + 4 + 8,
                got,
            });
        }
        if magic[got] == 0 {
            nul_at = Some(got);
            break;
        }
        got += 1;
    }
    let nul = nul_at.ok_or(Halt::Invalid {
        at: 0,
        what: "header-no-nul",
    })?;
    let format = String::from_utf8_lossy(&magic[..nul]).into_owned();
    if !format.starts_with("JAVA PROFILE 1.0.") {
        return Err(Halt::Invalid {
            at: 0,
            what: "bad-magic",
        });
    }
    let mut b4 = [0u8; 4];
    r.read_exact(&mut b4).map_err(|_| Halt::Truncated {
        at: nul as u64 + 1,
        want: 4,
        got: 0,
    })?;
    let identifier_size = u32::from_be_bytes(b4) as u64;
    if identifier_size != 4 && identifier_size != 8 {
        return Err(Halt::Invalid {
            at: nul as u64 + 1,
            what: bad_id(identifier_size),
        });
    }
    let mut b8 = [0u8; 8];
    r.read_exact(&mut b8).map_err(|_| Halt::Truncated {
        at: nul as u64 + 5,
        want: 8,
        got: 0,
    })?;
    let timestamp_ms = u64::from_be_bytes(b8) / 1000;
    Ok(Header {
        format,
        identifier_size,
        timestamp_ms,
        body_start: nul as u64 + 13,
    })
}

/// 一条顶层记录的头部。
#[derive(Debug, Clone, Copy)]
pub struct RecordHead {
    pub tag: u8,
    pub delta: u32,
    pub length: u32,
    /// payload 起始偏移。
    pub offset: u64,
}

/// §3.4 前两项（识别 tag / 校验 length）在此落地；未知 tag 由调用方计入
/// `unknown_records` 而不是报错（§3.4 第 5 条）。
pub fn read_record_head<R: io::Read>(r: &mut R, at: u64) -> HResult<RecordHead> {
    let mut h = [0u8; 9];
    let mut filled = 0usize;
    while filled < 9 {
        let n = r
            .read(&mut h[filled..filled + 1])
            .map_err(|_| Halt::Truncated {
                at,
                want: 9,
                got: filled,
            })?;
        if n == 0 {
            break;
        }
        filled += 1;
    }
    if filled < 9 {
        // 全零尾巴（8 个 0）曾在这被当成「tag 0 长度 0」无限循环 —— 必须在
        // 凑不满头 9 字节时直接判截断。
        return Err(Halt::Truncated {
            at,
            want: 9,
            got: filled,
        });
    }
    Ok(RecordHead {
        tag: h[0],
        delta: u32::from_be_bytes([h[1], h[2], h[3], h[4]]),
        length: u32::from_be_bytes([h[5], h[6], h[7], h[8]]),
        offset: at + 9,
    })
}

/// CLASS_DUMP（§3.5）。实例字段的引用解析必须靠它 + 父类链。
#[derive(Debug, Clone, Default)]
pub struct ClassDump {
    pub obj_id: u64,
    pub stack_serial: u32,
    pub super_id: u64,
    pub loader_id: u64,
    pub signers_id: u64,
    pub protdom_id: u64,
    pub reserved1: u64,
    pub reserved2: u64,
    pub instance_size: u64,
    /// 类名**不在 CLASS_DUMP 里**（这是本 PoC 付过学费的一条）：它只来自顶层
    /// LOAD_CLASS 的 name string id。此处保留字段供 CLASS_DUMP_INFO(0xFE) 回填。
    pub name_id: u64,
    pub constant_pool: Vec<(u16, u8)>,
    pub statics: Vec<(u64, u8, u64)>,
    pub fields: Vec<(u64, u8)>,
    /// CLASS_DUMP_INFO / GC_ROOT_INFO 等 §3.6 扩展记录的原始位置数（保留不丢）。
    pub extra_records: u32,
}

/// 读 CLASS_DUMP 主体（调用方已消费 0x20 子记录 tag）。
///
/// 字段序（JVM TI HPROF_CLASS_DUMP，实测取证）：八个 id/size 之后是
/// `u2 cp 大小 + cp 条目`、`u2 静态字段数 + 静态字段`、`u2 实例字段数 + 字段表`
/// —— 计数与数组**交错**排布，不是三个计数连着放。类名不在 CLASS_DUMP 里。
/// 这两点都在本 PoC 上踩过：错一个 id 或错一次交错顺序，症状都是「第一条子记录
/// 之后整段错位」⇒ class_dump 数与 GC Root 数直接归零，而不是抛错。
pub fn parse_class_dump(r: &mut Cur<'_>) -> HResult<ClassDump> {
    // 结构体字面量：求值顺序 = 书写顺序（Rust 保证），所以「按字节序边读边填」
    // 与拆成 default + 逐字段赋值等价，但后者会撞 clippy::field_reassign_with_default。
    // 三个变长表（constant_pool / statics / fields）仍在下面按交错顺序 push。
    let mut d = ClassDump {
        obj_id: r.id()?,
        stack_serial: r.u4()?,
        super_id: r.id()?,
        loader_id: r.id()?,
        signers_id: r.id()?,
        protdom_id: r.id()?,
        reserved1: r.id()?,
        reserved2: r.id()?,
        instance_size: r.u4()? as u64,
        ..ClassDump::default()
    };
    let cp = r.u2()? as usize;
    for _ in 0..cp {
        let idx = r.u2()? as u16;
        let ty = r.u1()?;
        r.skip_value(ty)?;
        d.constant_pool.push((idx, ty));
    }
    let ns = r.u2()? as usize;
    for _ in 0..ns {
        let nid = r.id()?;
        let ty = r.u1()?;
        let v = r.read_value(ty)?;
        d.statics.push((nid, ty, v));
    }
    let nf = r.u2()? as usize;
    for _ in 0..nf {
        let fid = r.id()?;
        let ty = r.u1()?;
        d.fields.push((fid, ty));
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr(bytes: &[u8]) -> Vec<u8> {
        let mut v = b"JAVA PROFILE 1.0.2\0".to_vec();
        v.extend_from_slice(bytes);
        v
    }

    #[test]
    fn header_accepts_4_and_8_only() {
        let mut a = hdr(&[0, 0, 0, 8]);
        a.extend_from_slice(&[0; 8]);
        let h = read_header(&mut a.as_slice()).expect("8 字节 id 必须可解");
        assert_eq!(h.identifier_size, 8);
        assert_eq!(h.body_start, 31); // 18 B 魔数 + NUL + u4 + u8
        let mut b = hdr(&[0, 0, 0, 4]);
        b.extend_from_slice(&[0; 8]);
        assert_eq!(read_header(&mut b.as_slice()).unwrap().identifier_size, 4);
        let mut c = hdr(&[0, 0, 0, 2]);
        c.extend_from_slice(&[0; 8]);
        // 判 Invalid 而不是「按 2 字节硬读」：后者会静默产出垃圾对象表。
        assert!(matches!(
            read_header(&mut c.as_slice()),
            Err(Halt::Invalid {
                what: "identifier-size-2",
                ..
            })
        ));
    }

    #[test]
    fn header_truncation_is_not_panic() {
        let short = b"JAVA PROFILE 1.0.1";
        assert!(read_header(&mut short.as_slice()).is_err());
    }

    #[test]
    fn root_tail_widths_match_format() {
        // 这两条曾是真实缺陷：jni_global 的 handle 被写成固定 4 字节（应随 header），
        // monitor_used 被写成 4 字节尾部（实际没有）。
        assert_eq!(root_tail(heap_tag::ROOT_JNI_GLOBAL), Some("I"));
        assert_eq!(root_tail(heap_tag::ROOT_MONITOR_USED), Some(""));
        assert_eq!(root_tail(heap_tag::ROOT_STICKY_CLASS), Some(""));
        assert_eq!(root_tail(0x7F), None);
    }

    #[test]
    fn prim_signature_matches_jcmd_spelling() {
        assert_eq!(prim_sig(10), "I");
        assert_eq!(prim_sig(8), "B");
        assert_eq!(basic_size(2), Some(0));
        assert_eq!(basic_size(99), None);
    }
}
