//! Heap 段内子记录建模（JPA-03-007 §3.5 二十类、§3.6 扩展、§7.1~§7.5）。
//!
//! ## 为什么先「测长」再「解析」
//!
//! §3.4 第 3 条要求限制读取范围，§7.4 第 4 项与 POC-04 的 E4 实验给出了同一件事的
//! 反面教材：**声明的元素数不能直接拿去分配内存**。一个 `elems = 2^31-1` 的畸形
//! `OBJECT_ARRAY_DUMP` 会先让实现分配同样量级的 `Vec`，症状不是报错而是 OOM。
//! 因此本模块的每个子记录都走两步：
//!
//! 1. [`measure`] 只读「长度所需的字段」就得出该子记录的总字节数，并把它与
//!    **段内剩余量**对账；对不上就 [`Halt::Budget`]，一个字节都不多读；
//! 2. 对账通过后 [`parse_subrecord`] 才逐字段消费。
//!
//! 基本类型数组的元素数据**永不读入内存**（§7.5 末段「避免大型数组造成内存峰值」）：
//! [`Measured::Skippable`] 把数据区间作为「偏移 + 长度」交回调用方跳过。
//!
//! ## 未建模的子记录
//!
//! HPROF 的子记录**没有长度字段**，遇到未知 tag 时无法确定下一条记录的起点，
//! 因此只能中止本段（POC-04 实测同样结论）。这一事实落成 [`Halt::Invalid`] 的
//! `unmodeled-subrecord`，调用方必须把它转成 issue + 段级 PARTIAL，
//! 而不是「跳过 1 字节继续」——那会把后续全部记录读成随机数据（§3.6 第 4 条）。

use jpa_parser_core::{
    HprofClassDump, HprofConstantPoolEntry, HprofExtensionRecord, HprofFieldDescriptor,
    HprofFieldValue, HprofGcRoot, HprofInstanceDump, HprofObjectArray, HprofPrimitiveArray,
};

use crate::identifier::{
    basic_width, is_object_type, type_name, Cursor, HResult, Halt, IdentifierSize,
};

/// §3.5 点名的 20 类子记录 + §3.6 的 HotSpot 扩展 tag。
///
/// 定为 crate 内部可见：tag 数值属于格式细节，不应成为对外 API 的一部分
/// （对外只给 [`HeapSubRecord::record_type`] 的稳定标签，改名即破坏性变更）。
pub(crate) mod heap_tag {
    pub const ROOT_UNKNOWN: u8 = 0xFF;
    pub const ROOT_JNI_GLOBAL: u8 = 0x01;
    pub const ROOT_JNI_LOCAL: u8 = 0x02;
    pub const ROOT_JAVA_FRAME: u8 = 0x03;
    pub const ROOT_NATIVE_STACK: u8 = 0x04;
    pub const ROOT_STICKY_CLASS: u8 = 0x05;
    pub const ROOT_THREAD_BLOCK: u8 = 0x06;
    pub const ROOT_MONITOR_USED: u8 = 0x07;
    pub const ROOT_THREAD_OBJECT: u8 = 0x08;
    pub const CLASS_DUMP: u8 = 0x20;
    pub const INSTANCE_DUMP: u8 = 0x21;
    pub const OBJECT_ARRAY_DUMP: u8 = 0x22;
    pub const PRIMITIVE_ARRAY_DUMP: u8 = 0x23;
    pub const ROOT_INTERNED_STRING: u8 = 0x89;
    pub const ROOT_FINALIZING: u8 = 0x8A;
    pub const ROOT_DEBUGGER: u8 = 0x8B;
    pub const ROOT_REFERENCE_CLEANUP: u8 = 0x8C;
    pub const ROOT_VM_INTERNAL: u8 = 0x8D;
    pub const ROOT_JNI_MONITOR: u8 = 0x8E;
    /// 已废弃：声明了元素数但**没有**数据字节（不得按元素数记账）
    pub const PRIMITIVE_ARRAY_NODATA: u8 = 0xC3;
    /// §3.6 扩展：`u4 class serial + id class object + id name string`
    pub const CLASS_DUMP_INFO: u8 = 0xFE;
    /// §3.6 扩展：`id object + u4 index + u4 root type + 按 root type 的尾部`
    pub const GC_ROOT_INFO: u8 = 0xFD;
    /// 已废弃的 unreachable 记录：instance dump + u4
    pub const GC_UNREACHABLE: u8 = 0x8F;
    /// HotSpot 私有区间（无公开长度规则）
    pub const HOTSPOT_PRIVATE_FIRST: u8 = 0x41;
    /// 区间上界
    pub const HOTSPOT_PRIVATE_LAST: u8 = 0x43;
}

/// Root 分类表：`(tag, 规范名, objId 之后的尾部写法)`。
///
/// 尾部写法只可能有四种：`""`（无尾部）、`"4"`（一个 u4）、`"44"`（两个 u4）、
/// `"I"`（一个 identifier，**宽度取 header**）。`ROOT_JNI_GLOBAL` 的 handle 与
/// `ROOT_MONITOR_USED` 的尾部曾在 PoC 里各写错一次，症状都是「整段从第二条起错位」
/// 而不是报错——所以这张表必须有测试逐行锁住（[`root_tail_is_the_observed_layout`]
/// 的等价断言住在 `tests.rs`）。
pub const ROOT_TABLE: &[(u8, &str, &str)] = &[
    (heap_tag::ROOT_UNKNOWN, "unknown", ""),
    (heap_tag::ROOT_JNI_GLOBAL, "jni_global", "I"),
    (heap_tag::ROOT_JNI_LOCAL, "jni_local", "44"),
    (heap_tag::ROOT_JAVA_FRAME, "java_frame", "44"),
    (heap_tag::ROOT_NATIVE_STACK, "native_stack", "4"),
    (heap_tag::ROOT_STICKY_CLASS, "sticky_class", ""),
    (heap_tag::ROOT_THREAD_BLOCK, "thread_block", "4"),
    (heap_tag::ROOT_MONITOR_USED, "monitor_used", ""),
    (heap_tag::ROOT_THREAD_OBJECT, "thread_object", "44"),
    (heap_tag::ROOT_INTERNED_STRING, "interned_string", ""),
    (heap_tag::ROOT_FINALIZING, "finalizing", ""),
    (heap_tag::ROOT_DEBUGGER, "debugger", ""),
    (heap_tag::ROOT_REFERENCE_CLEANUP, "reference_cleanup", ""),
    (heap_tag::ROOT_VM_INTERNAL, "vm_internal", ""),
    (heap_tag::ROOT_JNI_MONITOR, "jni_monitor", "44"),
];

/// 查 Root 尾部写法。
pub fn root_tail(tag: u8) -> Option<&'static str> {
    ROOT_TABLE
        .iter()
        .find(|(code, _, _)| *code == tag)
        .map(|(_, _, tail)| *tail)
}

/// Root 规范名（与 `tests/fixtures/scripts/hprof-census.py` 的词表逐字对齐，
/// P3 **D-36** 教训：词表不一致会让活体对照全线误判）。
pub fn root_name(tag: u8) -> Option<&'static str> {
    ROOT_TABLE
        .iter()
        .find(|(code, _, _)| *code == tag)
        .map(|(_, name, _)| *name)
}

/// `GC_ROOT_INFO` 的尾部宽度按内部 root type 分派（与 [`ROOT_TABLE`] 同一套事实）。
pub fn gc_root_info_tail(root_type: u32, idsize: IdentifierSize) -> usize {
    match root_type {
        0x02 => idsize.bytes(),
        0x03 | 0x04 | 0x08 | 0x8E => 8,
        0x05 => 4,
        _ => 0,
    }
}

/// 一条 heap 子记录的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeapSubRecord {
    /// `CLASS_DUMP`
    Class(HprofClassDump),
    /// `INSTANCE_DUMP`
    Instance(HprofInstanceDump),
    /// `OBJECT_ARRAY_DUMP`
    ObjectArray(HprofObjectArray),
    /// `PRIMITIVE_ARRAY_DUMP`（元素数据不在内存里，只有定位）
    Primitive(HprofPrimitiveArray),
    /// `PRIMITIVE_ARRAY_NODATA_DUMP`：头部完整但**没有**元素数据
    PrimitiveNoData {
        /// 对象 ID（仍是一个真实存在的对象，可被 root / 字段引用）
        object_key: u64,
        /// 声明的元素个数（**没有**对应数据字节）
        element_count: u64,
        /// 元素类型码
        element_type: u8,
    },
    /// 十五类 GC Root 记录
    Root(HprofGcRoot),
    /// §3.6 扩展记录（CLASS_DUMP_INFO / GC_ROOT_INFO / GC_UNREACHABLE）
    Extension(HprofExtensionRecord),
    /// 已按 root 语义消费、同时承载一个对象引用的 `GC_ROOT_INFO`（保留原记录位置）
    RootFromExtension(HprofGcRoot),
}

impl HeapSubRecord {
    /// 记录类型标签（写入 `ParsedRecord::record_type`，入库值）。
    pub fn record_type(&self) -> &'static str {
        match self {
            HeapSubRecord::Class(_) => "HPROF_CLASS_DUMP",
            HeapSubRecord::Instance(_) => "HPROF_INSTANCE_DUMP",
            HeapSubRecord::ObjectArray(_) => "HPROF_OBJECT_ARRAY_DUMP",
            HeapSubRecord::Primitive(_) => "HPROF_PRIMITIVE_ARRAY_DUMP",
            HeapSubRecord::PrimitiveNoData { .. } => "HPROF_PRIMITIVE_ARRAY_NODATA",
            HeapSubRecord::Root(_) | HeapSubRecord::RootFromExtension(_) => "HPROF_GC_ROOT",
            HeapSubRecord::Extension(_) => "HPROF_EXTENSION",
        }
    }

    /// 本记录声明的对象 ID（0 = 不适用）。
    pub fn object_key(&self) -> u64 {
        match self {
            HeapSubRecord::Class(c) => c.class_key,
            HeapSubRecord::Instance(i) => i.object_key,
            HeapSubRecord::ObjectArray(a) => a.object_key,
            HeapSubRecord::Primitive(a) => a.object_key,
            HeapSubRecord::Root(r) | HeapSubRecord::RootFromExtension(r) => r.object_key,
            HeapSubRecord::PrimitiveNoData { object_key, .. } => *object_key,
            HeapSubRecord::Extension(_) => 0,
        }
    }

    /// 该记录是否为对象节点（class/instance/array 三类进对象索引；
    /// root 只是「某个对象是根」的事实，不新建节点）。
    pub fn declares_object(&self) -> bool {
        matches!(
            self,
            HeapSubRecord::Class(_)
                | HeapSubRecord::Instance(_)
                | HeapSubRecord::ObjectArray(_)
                | HeapSubRecord::Primitive(_)
        )
    }
}

/// 测长结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measured {
    /// 子记录总字节数（含 tag 自身），需要完整缓冲后才能解析
    Whole {
        /// 含 tag 在内的总字节数
        total: u64,
    },
    /// 头部 `header` 字节 + 可跳过的原始数据 `data_len` 字节（基本类型数组专属）
    Skippable {
        /// 需要进窗口的头部字节数（含 tag）
        header: u64,
        /// 可以整段跳过、**永不读入内存**的数据字节数
        data_len: u64,
    },
    /// 当前缓冲不足以测出长度，至少还需要 `need` 字节
    NeedMore {
        /// 至少还需要读入的字节数
        need: usize,
    },
}

/// 只读「定长所需的字段」，得出子记录占用的字节数并与段内剩余对账。
///
/// 三个入参各自管一件事，缺一个就会出静默错数据：
///
/// - `buf`：从子记录的 tag 字节开始的**当前窗口**；
/// - `available`：从本条子记录起点到段末尾**还能读到的字节数**（窗口 + 未读部分）；
/// - `base`：tag 字节的绝对偏移。
///
/// 返回值与错误的分工是刻意设计给 `stream.rs` 的窗口用的：
///
/// | 结论 | 含义 | 调用方动作 |
/// |---|---|---|
/// | [`Measured::NeedMore`] | `available` 够用，窗口还没读够 | 继续读，再来一遍 |
/// | [`Halt::Truncated`] | 连 `available` 都不够 ⇒ 段被截断 | issue `FILE_TRUNCATED` + 段级 PARTIAL（§7.4 第 10 项） |
/// | [`Halt::Budget`] | 声明长度 > `available` ⇒ 畸形长度 | issue `INVALID_RECORD_LENGTH` + 中止本段，**绝不按声明量分配**（§7.4 第 4 项、POC-04 E4） |
/// | [`Halt::Invalid`] | tag 未建模 / 类型码非法 | 中止本段（子记录没有长度字段，无法跳过） |
/// | [`Measured::Whole`] / [`Measured::Skippable`] | 长度成立 | 解析或按头解析后跳过数据 |
pub fn measure(buf: &[u8], available: u64, base: u64, idsize: IdentifierSize) -> HResult<Measured> {
    let id = idsize.bytes();
    let have = buf.len();
    let Some(&tag) = buf.first() else {
        return Err(Halt::Truncated {
            at: base,
            want: 1,
            got: available as usize,
        });
    };
    // 1) 定长家族：十五类 GC Root + 两个扩展信息记录 + 无数据的基本类型数组
    let fixed = if let Some(tail) = root_tail(tag) {
        // 表里出现第五种尾部写法属于「表被改坏」，交回 Halt 而不是 panic：
        // 本函数的输入可以来自 fuzz，任何 `unreachable!` 都会把守护测试变成崩溃现场。
        let width = tail_width(tail, id).ok_or(Halt::Invalid {
            at: base,
            what: "root-tail-spec-unknown",
        })?;
        Some(1 + id + width)
    } else {
        match tag {
            heap_tag::CLASS_DUMP_INFO => Some(1 + 4 + id + id),
            // 声明了元素数却**没有**数据字节：头部与 PRIMITIVE_ARRAY_DUMP 同形（
            // `id + u4 stack + u4 count + u1 type`），只是跟在后面的元素字节为零。
            // 把长度误算成 `1 + id` 会让整段从下一条子记录起错位。
            heap_tag::PRIMITIVE_ARRAY_NODATA => Some(array_header_len(id)),
            _ => None,
        }
    };
    if let Some(total) = fixed {
        return gate(total, have, available, base);
    }
    if tag == heap_tag::GC_ROOT_INFO {
        // 尾部宽度取决于内部 root type，必须读到才能定长
        let head = 1 + id + 4 + 4;
        if have < head {
            return more_or_truncated(have, available, base, head);
        }
        let mut probe = Cursor::new(&buf[..head], base, idsize);
        probe.skip(1 + id + 4)?;
        let _index = probe.u4()?;
        let root_type = probe.u4()?;
        let total = head + gc_root_info_tail(root_type, idsize);
        return gate(total, have, available, base);
    }
    // 2) 变长家族：先把长度字段读出来
    match tag {
        heap_tag::INSTANCE_DUMP | heap_tag::GC_UNREACHABLE => {
            let prefix = instance_header_len(id);
            let tail = usize::from(tag == heap_tag::GC_UNREACHABLE) * 4;
            if have < prefix {
                return more_or_truncated(have, available, base, prefix);
            }
            let mut probe = Cursor::new(&buf[..prefix], base, idsize);
            probe.skip(1 + id + 4 + id)?;
            let nbytes = probe.u4()? as usize;
            let total = prefix
                .checked_add(nbytes)
                .and_then(|value| value.checked_add(tail))
                .ok_or(Halt::Invalid {
                    at: base,
                    what: "instance-length-overflow",
                })?;
            gate(total, have, available, base)
        }
        heap_tag::OBJECT_ARRAY_DUMP => {
            let prefix = 1 + id + 4 + 4 + id;
            if have < prefix {
                return more_or_truncated(have, available, base, prefix);
            }
            let mut probe = Cursor::new(&buf[..prefix], base, idsize);
            probe.skip(1 + id + 4)?;
            let count = probe.u4()? as u64;
            let span = count.checked_mul(id as u64).ok_or(Halt::Invalid {
                at: base,
                what: "element-count-overflow",
            })?;
            let total = prefix as u64 + span;
            gate_usize(total, have, available, base)
        }
        heap_tag::PRIMITIVE_ARRAY_DUMP => {
            let prefix = array_header_len(id);
            if have < prefix {
                return more_or_truncated(have, available, base, prefix);
            }
            let mut probe = Cursor::new(&buf[..prefix], base, idsize);
            probe.skip(1 + id + 4)?;
            let count = probe.u4()? as u64;
            let type_code = probe.u1()?;
            let width = match basic_width(type_code) {
                Some(n) if n > 0 => n as u64,
                _ => {
                    return Err(Halt::Invalid {
                        at: base + (prefix - 1) as u64,
                        what: "bad-primitive-element-type",
                    });
                }
            };
            let data_len = count.checked_mul(width).ok_or(Halt::Invalid {
                at: base,
                what: "element-count-overflow",
            })?;
            // 关键：**只保证头部进窗口**，元素数据交调用方跳过（§7.5 按需解析）
            if prefix as u64 + data_len > available {
                return Err(Halt::Budget {
                    at: base + prefix as u64,
                    needed: data_len,
                    budget: available - prefix as u64,
                });
            }
            Ok(Measured::Skippable {
                header: prefix as u64,
                data_len,
            })
        }
        heap_tag::CLASS_DUMP => {
            // CLASS_DUMP 的长度要靠三张交错表算出来，只能边走边测
            measure_class_dump(buf, available, base, idsize)
        }
        // §3.6 末段：HotSpot 私有区间没有公开的长度规则，只能显式声明未支持并中止本段
        heap_tag::HOTSPOT_PRIVATE_FIRST..=heap_tag::HOTSPOT_PRIVATE_LAST => Err(Halt::Invalid {
            at: base,
            what: "hotspot-private-subrecord",
        }),
        _ => Err(Halt::Invalid {
            at: base,
            what: "unmodeled-subrecord",
        }),
    }
}

/// `INSTANCE_DUMP` / `GC_UNREACHABLE` 的定长头部（含 tag）：其后紧跟
/// `instance_data_length` 字段的字段区。
///
/// 单独抽出是为了让「测长」「解析」「回填字段值」三处共用同一个布局事实——
/// 字段区起点算错一位，整批实例的引用边会集体错位而**不会报错**。
pub const fn instance_header_len(id: usize) -> usize {
    1 + id + 4 + id + 4
}

/// 数组子记录的定长头部（含 tag）：`id object + u4 stack + u4 count + u1 type`。
///
/// `PRIMITIVE_ARRAY_DUMP` 与 `PRIMITIVE_ARRAY_NODATA_DUMP` 共用同一个头部，区别只在
/// 后面有没有 `count × width` 的数据字节——这也是 NODATA 得单独一个 tag 的原因。
pub const fn array_header_len(id: usize) -> usize {
    1 + id + 4 + 4 + 1
}

/// 一次至少推进这么多字节的读取量，避免「每次只补 1 字节」的 O(n²) 退化。
pub const GROW_STEP: usize = 8 * 1024;

/// `total` 相对窗口与段剩余的三态判定（定长与变长家族共用）。
fn gate(total: usize, have: usize, available: u64, base: u64) -> HResult<Measured> {
    gate_usize(total as u64, have, available, base)
}

fn gate_usize(total: u64, have: usize, available: u64, base: u64) -> HResult<Measured> {
    if total > available {
        // 段里没有那么多字节：畸形声明，绝不按它分配
        Err(Halt::Budget {
            at: base,
            needed: total,
            budget: available,
        })
    } else if (have as u64) < total {
        Ok(Measured::NeedMore {
            need: total as usize - have,
        })
    } else {
        Ok(Measured::Whole { total })
    }
}

/// 长度字段本身读不到时的结论：段里还有字节 ⇒ 继续读；段真的到头 ⇒ 截断。
fn more_or_truncated(have: usize, available: u64, base: u64, need: usize) -> HResult<Measured> {
    if available >= need as u64 {
        Ok(Measured::NeedMore { need: need - have })
    } else {
        Err(Halt::Truncated {
            at: base,
            want: need,
            got: available as usize,
        })
    }
}

fn tail_width(tail: &str, id: usize) -> Option<usize> {
    match tail {
        "" => Some(0),
        "4" => Some(4),
        "44" => Some(8),
        "I" => Some(id),
        // 表内只可能出现上述四种写法；出现第五种说明表被改坏了。
        // `tests.rs` 有一条逐行锁表的用例，正常输入永远走不到这里。
        _ => None,
    }
}

/// 走一遍三张表得出 CLASS_DUMP 的总长度。
///
/// 窗口不够时 [`walk_class_dump`] 会报 [`Halt::Truncated`]——在**段里还有字节**的前提下
/// 这不是错误而是「再多读点」，因此在此翻译成 [`Measured::NeedMore`]。
fn measure_class_dump(
    buf: &[u8],
    available: u64,
    base: u64,
    idsize: IdentifierSize,
) -> HResult<Measured> {
    let mut cursor = Cursor::new(buf, base, idsize);
    match walk_class_dump(&mut cursor, base) {
        Ok(total) => gate_usize(total, buf.len(), available, base),
        Err(error) if error.is_truncation() && available > buf.len() as u64 => {
            let gap = (available - buf.len() as u64) as usize;
            Ok(Measured::NeedMore {
                need: gap.clamp(1, GROW_STEP),
            })
        }
        Err(error) => Err(error),
    }
}

/// CLASS_DUMP 的字段序（实测取证，与 JVM TI 文档一致）：
/// 八个 id/size 之后是 `u2 cp 数 + cp 条目`、`u2 静态字段数 + 静态字段`、
/// `u2 实例字段数 + 字段表`——计数与数组**交错**排布，不是三个计数连着放。
/// 错一次交错顺序的症状是「第一条子记录之后整段错位」。
fn walk_class_dump(cursor: &mut Cursor<'_>, base: u64) -> HResult<u64> {
    cursor.skip(1)?; // tag
    cursor.id()?; // class object id
    cursor.u4()?; // stack serial
    cursor.skip(6 * cursor.identifier_size().bytes())?; // super/loader/signers/protdom/reserved×2
    cursor.u4()?; // instance size
    walk_tables(cursor)?;
    // 游标偏移是绝对值，减去子记录起点即得本条长度（不另存「起始偏移」字段：
    // 那会让游标多一个可以被写错的状态）。
    Ok(cursor.offset() - base)
}

fn walk_tables(cursor: &mut Cursor<'_>) -> HResult<()> {
    let cp = cursor.u2()?;
    for _ in 0..cp {
        cursor.u2()?;
        let ty = cursor.u1()?;
        cursor.skip_value(ty)?;
    }
    let statics = cursor.u2()?;
    for _ in 0..statics {
        cursor.id()?;
        let ty = cursor.u1()?;
        cursor.value(ty)?;
    }
    let fields = cursor.u2()?;
    for _ in 0..fields {
        cursor.id()?;
        cursor.u1()?;
    }
    Ok(())
}

/// 解析一条完整的子记录（`buf` 必须恰好覆盖该子记录，越界即 [`Halt`]）。
pub fn parse_subrecord(buf: &[u8], base: u64, idsize: IdentifierSize) -> HResult<HeapSubRecord> {
    let mut cursor = Cursor::new(buf, base, idsize);
    let tag = cursor.u1()?;
    let at = base;
    if let Some(tail) = root_tail(tag) {
        let object_key = cursor.id()?;
        let mut root = HprofGcRoot {
            tag,
            kind: root_name(tag).unwrap_or("unmodeled").to_string(),
            object_key,
            thread_serial: None,
            stack_serial: None,
            jni_global_ref_key: None,
            source_record_offset: at,
        };
        match tail {
            "I" => root.jni_global_ref_key = Some(cursor.id()?),
            "4" => root.thread_serial = Some(cursor.u4()?),
            "44" => {
                root.thread_serial = Some(cursor.u4()?);
                root.stack_serial = Some(cursor.u4()?);
            }
            "" => {}
            _ => {
                return Err(Halt::Invalid {
                    at: cursor.offset(),
                    what: "root-tail-spec-unknown",
                })
            }
        }
        return Ok(HeapSubRecord::Root(root));
    }
    match tag {
        heap_tag::CLASS_DUMP => {
            let dump = parse_class_dump(&mut cursor)?;
            Ok(HeapSubRecord::Class(HprofClassDump {
                source_record_offset: at,
                ..dump
            }))
        }
        heap_tag::INSTANCE_DUMP | heap_tag::GC_UNREACHABLE => {
            let object_key = cursor.id()?;
            let stack_serial = cursor.u4()?;
            let class_key = cursor.id()?;
            let length = cursor.u4()?;
            let field_span = usize::try_from(length).unwrap_or(usize::MAX);
            // 字段值**不在这里解析**：布局属类元数据，须由两阶段索引在拿到父类链后
            // 交回 `stream.rs` 展开（§7.3 末段）。这里只保留原始长度与可判事实。
            let _ = stack_serial;
            let mut dump = HprofInstanceDump {
                object_key,
                class_key,
                instance_data_length: length,
                field_values: Vec::new(),
                layout_partial: true,
                unattributed_bytes: length,
                source_record_offset: at,
            };
            cursor.skip(field_span)?;
            if tag == heap_tag::GC_UNREACHABLE {
                // 已废弃的 unreachable 记录在 instance dump 之后还带一个 u4。
                // 不消费它不会影响本条结论，但 `dump` 里必须留下「尾部已丢弃」的痕。
                dump.unattributed_bytes = dump.unattributed_bytes.saturating_add(cursor.u4()?);
            }
            Ok(HeapSubRecord::Instance(dump))
        }
        heap_tag::OBJECT_ARRAY_DUMP => {
            let object_key = cursor.id()?;
            let stack_serial = cursor.u4()?;
            let _ = stack_serial;
            let count = cursor.u4()?;
            let array_class_key = cursor.id()?;
            let need = count as usize * idsize.bytes();
            if cursor.remaining() < need {
                return Err(Halt::Budget {
                    at: cursor.offset(),
                    needed: need as u64,
                    budget: cursor.remaining() as u64,
                });
            }
            let mut element_keys = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
            for _ in 0..count {
                // 保留 null 元素（0）：数组长度必须能还原，`jcmd` 对照才不会差一位
                element_keys.push(cursor.id()?);
            }
            Ok(HeapSubRecord::ObjectArray(HprofObjectArray {
                object_key,
                array_class_key,
                element_count: u64::from(count),
                element_keys,
                source_record_offset: at,
            }))
        }
        heap_tag::PRIMITIVE_ARRAY_DUMP => {
            let object_key = cursor.id()?;
            let stack_serial = cursor.u4()?;
            let _ = stack_serial;
            let count = cursor.u4()?;
            let type_code = cursor.u1()?;
            let width = basic_width(type_code)
                .filter(|n| *n > 0)
                .ok_or(Halt::Invalid {
                    at: cursor.offset(),
                    what: "bad-primitive-element-type",
                })?;
            let data_len = u64::from(count) * width as u64;
            if cursor.remaining() as u64 != data_len {
                return Err(Halt::Budget {
                    at: cursor.offset(),
                    needed: data_len,
                    budget: cursor.remaining() as u64,
                });
            }
            Ok(HeapSubRecord::Primitive(HprofPrimitiveArray {
                object_key,
                element_type: type_code,
                element_type_name: type_name(type_code).to_string(),
                element_count: u64::from(count),
                element_size: width as u64,
                // 数据起点 = 本记录起点 + 已消费头部；长度按声明计（已由段内剩余对账过）
                data_byte_offset: cursor.offset(),
                data_byte_length: data_len,
                source_record_offset: at,
            }))
        }
        heap_tag::PRIMITIVE_ARRAY_NODATA => {
            let object_key = cursor.id()?;
            let _stack_serial = cursor.u4()?;
            let count = cursor.u4()?;
            let type_code = cursor.u1()?;
            // 无数据字节：**不得**按 `count × width` 计 shallow（那是 POC 里踩过的坑），
            // 但对象本身存在且可被 root 指向，因此仍需入索引。
            Ok(HeapSubRecord::PrimitiveNoData {
                object_key,
                element_count: u64::from(count),
                element_type: type_code,
            })
        }
        heap_tag::CLASS_DUMP_INFO => {
            let serial = cursor.u4()?;
            let class_key = cursor.id()?;
            let name_key = cursor.id()?;
            let _ = serial;
            Ok(HeapSubRecord::Extension(HprofExtensionRecord {
                tag,
                name: "CLASS_DUMP_INFO".to_string(),
                source_record_offset: at,
                byte_length: (1 + 4 + idsize.bytes() * 2) as u64,
                primary_key: Some(class_key),
                // 类名文本要查字符串表，本模块不持索引；只把 string id 原样带上，
                // 由 `stream.rs` 回填（把数字 id 写成名字是一种编数，§14.1）。
                primary_text: None,
                name_string_key: name_key,
            }))
        }
        heap_tag::GC_ROOT_INFO => {
            let object_key = cursor.id()?;
            let _index = cursor.u4()?;
            let root_type = cursor.u4()?;
            let tail = gc_root_info_tail(root_type, idsize);
            if cursor.remaining() < tail {
                return Err(Halt::Truncated {
                    at: cursor.offset(),
                    want: tail,
                    got: cursor.remaining(),
                });
            }
            let jni_global_ref_key = if tail == idsize.bytes() {
                Some(cursor.id()?)
            } else {
                cursor.skip(tail)?;
                None
            };
            let kind = root_name(root_type as u8)
                .map(str::to_string)
                .unwrap_or_else(|| format!("gc_root_info_0x{root_type:02X}"));
            Ok(HeapSubRecord::RootFromExtension(HprofGcRoot {
                tag,
                kind,
                object_key,
                thread_serial: None,
                stack_serial: None,
                jni_global_ref_key,
                source_record_offset: at,
            }))
        }
        _ => Err(Halt::Invalid {
            at,
            what: "unmodeled-subrecord",
        }),
    }
}

/// 只解析 `PRIMITIVE_ARRAY_DUMP` 的**头部**（元素数据永不进内存，§6.3 + §7.5）。
///
/// [`parse_subrecord`] 的同类分支要求缓冲里带着全部元素数据，那是「整条子记录已在
/// 窗口里」时的路径；流式扫描走 [`Measured::Skippable`]，窗口只到头部为止，因此需要
/// 一个不校验数据字节数的入口。两者产出的结构体字段语义一致，区别只在
/// `data_byte_length` 是「按声明计（已与段内剩余对账过）」而不是「按实读计」。
pub fn parse_primitive_array_header(
    buf: &[u8],
    base: u64,
    idsize: IdentifierSize,
) -> HResult<HprofPrimitiveArray> {
    let mut cursor = Cursor::new(buf, base, idsize);
    let tag = cursor.u1()?;
    if tag != heap_tag::PRIMITIVE_ARRAY_DUMP {
        return Err(Halt::Invalid {
            at: base,
            what: "not-primitive-array-dump",
        });
    }
    let object_key = cursor.id()?;
    let _stack_serial = cursor.u4()?;
    let count = cursor.u4()?;
    let type_code = cursor.u1()?;
    let width = basic_width(type_code)
        .filter(|n| *n > 0)
        .ok_or(Halt::Invalid {
            at: cursor.offset(),
            what: "bad-primitive-element-type",
        })?;
    Ok(HprofPrimitiveArray {
        object_key,
        element_type: type_code,
        element_type_name: type_name(type_code).to_string(),
        element_count: u64::from(count),
        element_size: width as u64,
        // 数据起点 = tag 起点 + 已消费头部；长度按声明计（§7.5：按需解析，不落内存）
        data_byte_offset: cursor.offset(),
        data_byte_length: u64::from(count) * width as u64,
        source_record_offset: base,
    })
}

/// 按字段布局展开实例字段值（§7.3 第二阶段 + §8.1 引用判据）。
///
/// 返回 `(values, consumed)`：`consumed < data.len()` 表示尾部有归属不明的字节，
/// 调用方按 [`HprofInstanceDump::unattributed_bytes`] 记账并置 `layout_partial`。
/// **不得为了「凑齐长度」而猜字段类型**（§14.1 不造数）：猜错一个宽度会让该对象
/// 之后的所有字段整体错位，产出一批看似合法实则无意义的引用边。
pub fn expand_instance_fields(
    data: &[u8],
    layout: &[u8],
    name_keys: &[u64],
    idsize: IdentifierSize,
) -> (Vec<HprofFieldValue>, usize) {
    let mut cursor = Cursor::new(data, 0, idsize);
    let mut values = Vec::with_capacity(layout.len().min(1 << 12));
    for (position, &type_code) in layout.iter().enumerate() {
        let width = if is_object_type(type_code) {
            idsize.bytes()
        } else {
            match basic_width(type_code) {
                Some(n) if n > 0 => n,
                // 类型码非法：停在这里，剩下的字节全部归入 unattributed
                _ => break,
            }
        };
        if cursor.remaining() < width {
            break;
        }
        let Ok(value) = cursor.value(type_code) else {
            break;
        };
        values.push(HprofFieldValue {
            name_string_key: name_keys.get(position).copied().unwrap_or(0),
            type_code,
            name: None,
            value,
        });
    }
    (values, cursor.offset() as usize)
}

/// CLASS_DUMP 主体的逐字段解析（长度已由 [`measure`] 对账过）。
fn parse_class_dump(cursor: &mut Cursor<'_>) -> HResult<HprofClassDump> {
    let class_key = cursor.id()?;
    let stack_serial = cursor.u4()?;
    let super_class_key = cursor.id()?;
    let class_loader_key = cursor.id()?;
    let signers_key = cursor.id()?;
    let protection_domain_key = cursor.id()?;
    let reserved_a = cursor.id()?;
    let reserved_b = cursor.id()?;
    let instance_size = cursor.u4()?;
    let mut dump = HprofClassDump {
        class_key,
        stack_serial,
        super_class_key,
        class_loader_key,
        signers_key,
        protection_domain_key,
        reserved_a,
        reserved_b,
        instance_size,
        // 类名不在 CLASS_DUMP 里：由 `stream.rs` 从索引回填（查不到就留 None）
        class_name: None,
        name_string_key: 0,
        constant_pool: Vec::new(),
        static_fields: Vec::new(),
        instance_fields: Vec::new(),
        source_record_offset: 0,
    };
    let cp = cursor.u2()?;
    dump.constant_pool.reserve(usize::from(cp).min(1 << 12));
    for _ in 0..cp {
        let index = cursor.u2()?;
        let type_code = cursor.u1()?;
        let value = cursor.value(type_code)?;
        dump.constant_pool.push(HprofConstantPoolEntry {
            index,
            type_code,
            value,
        });
    }
    let statics = cursor.u2()?;
    dump.static_fields
        .reserve(usize::from(statics).min(1 << 12));
    for _ in 0..statics {
        let name_string_key = cursor.id()?;
        let type_code = cursor.u1()?;
        let value = cursor.value(type_code)?;
        dump.static_fields.push(HprofFieldValue {
            name_string_key,
            type_code,
            // 静态字段名同样要查字符串表，在 `stream.rs` 里回填
            name: None,
            value,
        });
    }
    let fields = cursor.u2()?;
    dump.instance_fields
        .reserve(usize::from(fields).min(1 << 12));
    for _ in 0..fields {
        let name_string_key = cursor.id()?;
        let type_code = cursor.u1()?;
        dump.instance_fields.push(HprofFieldDescriptor {
            name_string_key,
            type_code,
            // 字段名与静态字段同理：CLASS_DUMP 只给 string id，名字由 `stream.rs`
            // 从字符串表回填（回填不上就保持 None，不得编一个）。
            name: None,
        });
    }
    Ok(dump)
}

/// 实例字段布局：本类字段 + 父类字段（§7.3 末段「必须结合类定义及父类字段布局」）。
///
/// 返回 `None` 表示父类链上有 CLASS_DUMP 缺失——此时调用方**不得猜**字段边界，
/// 只能把该实例标 PARTIAL（`layout_partial`）。
pub fn field_layout(
    class_key: u64,
    classes: &std::collections::HashMap<u64, crate::index::ClassEntry>,
) -> Option<Vec<u8>> {
    let mut layout = Vec::new();
    let mut current = Some(class_key);
    let mut hops = 0u32;
    while let Some(key) = current {
        if hops > MAX_CLASS_DEPTH {
            return None;
        }
        let entry = classes.get(&key)?;
        for type_code in &entry.field_types {
            layout.push(*type_code);
        }
        current = (entry.super_key != 0).then_some(entry.super_key);
        hops += 1;
    }
    Some(layout)
}

/// 父类链深度上限（`ParseOptions::max_nesting_depth` 之外的格式硬上界）。
///
/// 一个真实的 Java 继承链不会超过几十层；给到 256 已经远超 HotSpot 的实际深度，
/// 再大就只可能是环形父类引用（畸形件），必须停下而不是继续递归。
pub const MAX_CLASS_DEPTH: u32 = 256;

/// 该类型码是否产生对象引用边（§8.1 引用类型判据）。
pub const fn forms_reference(type_code: u8) -> bool {
    is_object_type(type_code)
}
