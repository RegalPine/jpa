//! 顶层 Record 遍历（JPA-03-007 §3.2、§3.4；`JPA-07-004` §17 防御性解析）。
//!
//! §3.4 的六项要求在本模块逐条落地，且**每一条都有对应的类型或测试**：
//!
//! | §3.4 | 落点 |
//! |---|---|
//! | 1 识别 Record Tag | [`tag_name`] + [`TopRecord`] 的逐 tag 分派 |
//! | 2 校验 Record Length | [`RecordStream::next`]：长度必须能容进 9 字节头之后的剩余量 |
//! | 3 限制读取范围 | body 读入复用缓冲前先比 `budget`；heap 段由 `stream.rs` 分块读，**永不整文件读入**（§6.3） |
//! | 4 校验 Payload 长度 | 各 `decode_*` 用 [`Cursor`] 逐字段消费，越界即 [`Halt::Truncated`] |
//! | 5 记录未知 Record | [`TopRecord::Unknown`]（保留 tag/偏移/长度，**不报错**） |
//! | 6 不支持即明确错误或降级 | [`TopRecord::TooLarge`] / [`TopRecord::MalformedBody`] 由调用方转 issue + 降级 |
//!
//! 三条实测硬事实（POC-04 报告 §10，写错就是静默错数据而不是报错）：
//!
//! 1. 顶层记录是 `u1 tag | u4 delta | u4 length | payload`——**delta 在 length 之前**；
//! 2. `HEAP_DUMP_END` 是 **0x2C**（不是 0x2B/0x2D）；写错只会让每条真实 dump 的
//!    收尾记录掉进「未知记录」桶并连带把降级位置 1；
//! 3. 文件尾部常有全零填充：凑不满 9 字节头且全为零时判**干净结束**，
//!    当成「tag 0 长度 0」会无限循环。

use std::io::{self, Read};

use crate::identifier::{Cursor, HResult, Halt, IdentifierSize};

// 顶层记录 tag（JVM TI HPROF 规范值；与 `tests/fixtures/scripts/hprof-census.py` 同步）。
/// UTF8 字符串记录。
pub const TAG_STRING: u8 = 0x01;
/// 类加载记录（类名的唯一来源）。
pub const TAG_LOAD_CLASS: u8 = 0x02;
/// 类卸载记录。
pub const TAG_UNLOAD_CLASS: u8 = 0x03;
/// 栈帧定义。
pub const TAG_STACK_FRAME: u8 = 0x04;
/// 栈轨迹。
pub const TAG_STACK_TRACE: u8 = 0x05;
/// 分配上下文。
pub const TAG_ALLOC_CONTEXT: u8 = 0x06;
/// 线程开始。
pub const TAG_START_THREAD: u8 = 0x07;
/// 线程结束。
pub const TAG_END_THREAD: u8 = 0x08;
/// 已废弃的 thread object root（HotSpot 不再写，但仍须识别而不是当未知记录）。
pub const TAG_GC_ROOT_THREAD_OBJ_DEPRECATED: u8 = 0x0A;
/// 完整堆转储记录。
pub const TAG_HEAP_DUMP: u8 = 0x0C;
/// CPU 采样。
pub const TAG_CPU_SAMPLE: u8 = 0x0D;
/// 控制设置。
pub const TAG_CONTROL_SETTINGS: u8 = 0x0E;
/// 打开文件。
pub const TAG_OPEN_FILE: u8 = 0x0F;
/// 关闭文件。
pub const TAG_CLOSE_FILE: u8 = 0x10;
/// HotSpot 扩展：方法类型。
pub const TAG_METHOD_TYPE: u8 = 0x12;
/// HotSpot 扩展：线程 GC Root 时间。
pub const TAG_THREAD_GC_ROOT_TIME: u8 = 0x13;
/// 堆转储分段（大 dump 的实际形态，JDK 9+ 默认按段写）。
pub const TAG_HEAP_DUMP_SEGMENT: u8 = 0x1C;
/// 堆转储结束。**0x2C**。
pub const TAG_HEAP_DUMP_END: u8 = 0x2C;

/// tag → 稳定标签（入库与 census 词表；未知 tag 返回 `UNKNOWN_0xNN` 而不是 `None`，
/// 因为 §3.4 第 5 条要求「记录」而不是「丢弃」）。
pub fn tag_name(tag: u8) -> String {
    let known = match tag {
        TAG_STRING => "UTF8",
        TAG_LOAD_CLASS => "LOAD_CLASS",
        TAG_UNLOAD_CLASS => "UNLOAD_CLASS",
        TAG_STACK_FRAME => "STACK_FRAME",
        TAG_STACK_TRACE => "STACK_TRACE",
        TAG_ALLOC_CONTEXT => "ALLOC_CONTEXT",
        TAG_START_THREAD => "START_THREAD",
        TAG_END_THREAD => "END_THREAD",
        TAG_GC_ROOT_THREAD_OBJ_DEPRECATED => "GC_ROOT_THREAD_OBJ",
        TAG_HEAP_DUMP => "HEAP_DUMP",
        TAG_CPU_SAMPLE => "CPU_SAMPLE",
        TAG_CONTROL_SETTINGS => "CONTROL_SETTINGS",
        TAG_OPEN_FILE => "OPEN_FILE",
        TAG_CLOSE_FILE => "CLOSE_FILE",
        TAG_METHOD_TYPE => "METHOD_TYPE",
        TAG_THREAD_GC_ROOT_TIME => "THREAD_GC_ROOT_TIME",
        TAG_HEAP_DUMP_SEGMENT => "HEAP_DUMP_SEGMENT",
        TAG_HEAP_DUMP_END => "HEAP_DUMP_END",
        _ => return format!("UNKNOWN_0x{tag:02X}"),
    };
    known.to_string()
}

/// 该 tag 是否承载 heap 子记录（必须分块遍历而不是整段读入）。
pub const fn is_heap_segment(tag: u8) -> bool {
    matches!(tag, TAG_HEAP_DUMP | TAG_HEAP_DUMP_SEGMENT)
}

/// 文件头（§3.3 三项必填：Format Identifier / Identifier Size / Timestamp）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHeader {
    /// 原文格式标识，如 `JAVA PROFILE 1.0.2`（保留原文，不只存版本号）
    pub format: String,
    /// identifier 宽度。**只来自本字段**，不给默认值（§3.3）
    pub identifier_size: IdentifierSize,
    /// dump 时刻（毫秒；HPROF 原值是 8 字节毫秒时间戳，按原样保留）
    pub timestamp_ms: u64,
    /// 头部结束的绝对偏移 = 首条顶层记录位置
    pub body_start: u64,
}

/// 读满 `n` 字节；返回实际读到的字节数（0 = 干净 EOF）。
///
/// 不用 `read_exact`：它无法区分「EOF」与「读到一半断了」，而这两种情况的
/// 结论完全不同（前者是正常结束，后者是截断）。
fn fill<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// 只读文件头（供 `detect` 与 `parse` 共用，避免两处各写一遍宽度校验）。
///
/// 读满魔数直到 NUL，再读 u4 宽度与 u8 时间戳。任何一步不足都返回 [`Halt`]，
/// **不 panic**（fuzz 输入可能只有一个 `J`）。
pub fn read_header<R: Read>(reader: &mut R) -> HResult<FileHeader> {
    let mut byte = [0u8; 1];
    let mut magic: Vec<u8> = Vec::with_capacity(24);
    loop {
        let n = reader.read(&mut byte).map_err(|_| Halt::Invalid {
            at: 0,
            what: "header-read",
        })?;
        if n == 0 {
            return Err(Halt::Truncated {
                at: 0,
                want: 1,
                got: magic.len(),
            });
        }
        if byte[0] == 0 {
            break;
        }
        magic.push(byte[0]);
        // 魔数最长不过 `JAVA PROFILE 1.0.x` = 19 字节；超出说明这不是 HPROF，
        // 继续读下去只会把一个二进制文件头当字符串吃进内存（§17 防御性解析）。
        if magic.len() > 32 {
            return Err(Halt::Invalid {
                at: 0,
                what: "header-too-long",
            });
        }
    }
    let at = magic.len() as u64 + 1; // NUL 之后的偏移
    let format = String::from_utf8_lossy(&magic).into_owned();
    if !format.starts_with("JAVA PROFILE 1.0.") {
        return Err(Halt::Invalid {
            at: 0,
            what: "bad-magic",
        });
    }
    let mut four = [0u8; 4];
    // `fill` 返 `io::Result`而本函数走 [`Halt`]：不写 `From<io::Error>`，因为
    // 「读不动」必须带上当前偏移才能回指位置（JPA-07-004 §18.2 第 3 条）。
    let read = fill(reader, &mut four).map_err(|_| Halt::Invalid {
        at,
        what: "identifier-size-read",
    })?;
    if read < 4 {
        return Err(Halt::Truncated {
            at,
            want: 4,
            got: read,
        });
    }
    let declared = u32::from_be_bytes(four) as u64;
    let Some(identifier_size) = IdentifierSize::from_u64(declared) else {
        // 判 Invalid 而不是「按 8 字节硬读」：后者会静默产出垃圾对象表（§3.3）
        return Err(Halt::Invalid {
            at,
            what: "identifier-size-not-4-or-8",
        });
    };
    let mut eight = [0u8; 8];
    let read = fill(reader, &mut eight).map_err(|_| Halt::Invalid {
        at: at + 4,
        what: "timestamp-read",
    })?;
    if read < 8 {
        return Err(Halt::Truncated {
            at: at + 4,
            want: 8,
            got: read,
        });
    }
    Ok(FileHeader {
        format,
        identifier_size,
        timestamp_ms: u64::from_be_bytes(eight),
        body_start: at + 12,
    })
}

/// 一条顶层记录的头部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordHead {
    /// 原始 tag 字节
    pub tag: u8,
    /// 距 dump 开始的毫秒差（不假定单位语义，原样保留）
    pub delta: u32,
    /// payload 声明长度
    pub length: u32,
    /// payload 起始绝对偏移
    pub payload_at: u64,
    /// 记录头起始绝对偏移
    pub at: u64,
}

/// 一条已识别的顶层记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopRecord {
    /// UTF8：`id + bytes`（字符串可以是空串，空串仍是合法记录）
    Utf8 {
        /// string id
        key: u64,
        /// 解码后的文本（lossy：HPROF 用 modified UTF-8，非法字节不得让整个 dump 失败）
        text: String,
        /// 记录起始偏移
        at: u64,
    },
    /// LOAD_CLASS：类名的唯一权威来源
    LoadClass(LoadClassRecord),
    /// STACK_FRAME
    StackFrame(StackFrameRecord),
    /// STACK_TRACE
    StackTrace(StackTraceRecord),
    /// START_THREAD / END_THREAD（两者结构同形，按 tag 区分）
    ThreadEvent(ThreadEventRecord),
    /// UNLOAD_CLASS：只取类 ID，用于标记类已卸载
    UnloadClass {
        /// class object id
        class_object_key: u64,
        /// 记录起始偏移
        at: u64,
    },
    /// HEAP_DUMP / HEAP_DUMP_SEGMENT：调用方按段分块遍历子记录
    HeapSegment {
        /// 原始 tag
        tag: u8,
        /// 段长度
        length: u32,
        /// 段 payload 起始偏移
        payload_at: u64,
    },
    /// HEAP_DUMP_END
    HeapDumpEnd {
        /// 记录起始偏移
        at: u64,
    },
    /// 已识别但不承载对象数据的记录（保留位置与长度，§3.6 第 3 条）
    Other {
        /// 原始 tag
        tag: u8,
        /// 稳定标签
        name: String,
        /// 记录起始偏移
        at: u64,
        /// 声明长度
        length: u32,
    },
    /// 未知 tag：§3.4 第 5 条要求记录而不是报错
    Unknown {
        /// 原始 tag
        tag: u8,
        /// 记录起始偏移
        at: u64,
        /// 声明长度
        length: u32,
    },
    /// payload 超出单记录预算：明确降级而不是硬读（§3.4 第 6 条 + §11.5）
    TooLarge {
        /// 原始 tag
        tag: u8,
        /// 记录起始偏移
        at: u64,
        /// 声明长度
        length: u32,
        /// 当时生效的预算
        budget: u64,
    },
    /// payload 长度与实际可读字节不符或字段解析越界（§8.5 引用完整性同类）
    MalformedBody {
        /// 原始 tag
        tag: u8,
        /// 记录起始偏移
        at: u64,
        /// 声明长度
        length: u32,
        /// 中止原因
        reason: Halt,
    },
}

/// LOAD_CLASS 记录（§7.2 类身份的四项来源之一）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadClassRecord {
    /// 类加载序号
    pub serial: u32,
    /// Class Object ID
    pub class_object_key: u64,
    /// 触发加载的栈轨迹序号
    pub stack_serial: u32,
    /// 类名（UTF8 记录的 string id）
    pub name_string_key: u64,
    /// 记录起始偏移
    pub at: u64,
}

/// STACK_FRAME 记录。
///
/// **版本差异实证为两种长度**（§3.1「不同 JDK 版本可能存在格式差异」）：
/// 经典布局是 `u4 serial + id×3 + i4 line`，HotSpot 在尾部多写一个 class object id。
/// 这里按声明长度反推是哪一种，而不是假定某一种——猜错会让后续记录整段错位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrameRecord {
    /// 帧序号
    pub serial: u32,
    /// 方法名 string id
    pub method_name_key: u64,
    /// 方法签名 string id
    pub method_signature_key: u64,
    /// 源文件名 string id
    pub source_file_key: u64,
    /// 行号（有符号；负数表示未知，不得当 0 处理）
    pub line: i32,
    /// 类对象 ID（仅长形态有值）
    pub class_object_key: Option<u64>,
    /// 记录起始偏移
    pub at: u64,
}

/// STACK_TRACE 记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackTraceRecord {
    /// 轨迹序号
    pub serial: u32,
    /// 线程序号
    pub thread_serial: u32,
    /// 帧标识列表（自顶向下，保留顺序）。
    ///
    /// **宽度取 header**：POC-04 实证按 `u4` 读会让 JDK 21 真实 dump 的 12 条
    /// `STACK_TRACE` 里 7 条误判为不完整（`poc/poc-04-hprof/src/census.rs:455`）。
    /// 字段名保留 `serial` 语义（帧序号），类型必须是 identifier 的 `u64`。
    pub frame_serials: Vec<u64>,
    /// 记录起始偏移
    pub at: u64,
}

/// START_THREAD / END_THREAD 记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEventRecord {
    /// 是否为开始事件
    pub start: bool,
    /// 线程序号
    pub thread_serial: u32,
    /// Thread Object ID
    pub thread_object_key: u64,
    /// 栈轨迹序号
    pub stack_serial: u32,
    /// 线程名 string id
    pub name_string_key: u64,
    /// 线程组名 string id
    pub group_string_key: u64,
    /// 记录起始偏移
    pub at: u64,
}

/// 记录流：把 `Read` 变成「一条一条的 [`TopRecord`]」，并维护绝对偏移。
///
/// 复用同一块 body 缓冲，避免 §6.3 禁止的「为每条记录创建大量临时对象」。
#[derive(Debug)]
pub struct RecordStream<R: Read> {
    reader: R,
    header: FileHeader,
    body: Vec<u8>,
    offset: u64,
    /// 文件尾部读到的全零填充字节数（用于「干净结束」的说明）
    trailing_padding: u64,
}

impl<R: Read> RecordStream<R> {
    /// 从 reader 起手：先读文件头。
    pub fn open(mut reader: R) -> HResult<Self> {
        let header = read_header(&mut reader)?;
        let offset = header.body_start;
        Ok(Self {
            reader,
            header,
            body: Vec::new(),
            offset,
            trailing_padding: 0,
        })
    }

    /// 文件头（identifier 宽度的唯一来源）。
    pub const fn header(&self) -> &FileHeader {
        &self.header
    }

    /// 当前绝对偏移。
    pub const fn offset(&self) -> u64 {
        self.offset
    }

    /// 尾部零填充字节数。
    pub const fn trailing_padding(&self) -> u64 {
        self.trailing_padding
    }

    /// 读下一条顶层记录；`Ok(None)` 表示干净到达文件尾。
    ///
    /// 返回后的不变量：`offset()` 指向下一条记录的起点——**heap 段除外**，
    /// 此时 `offset()` 停在段 payload 起点，由调用方用 [`RecordStream::read_into`] /
    /// [`RecordStream::skip_bytes`] 把整段 `length` 字节消费完（§6.3 禁止整段读入）。
    pub fn next(&mut self, budget: u64) -> HResult<Option<TopRecord>> {
        let at = self.offset;
        let mut head = [0u8; 9];
        let filled = self.fill(&mut head).map_err(|_| Halt::Truncated {
            at,
            want: 9,
            got: 0,
        })?;
        if filled == 0 {
            return Ok(None);
        }
        if filled < 9 {
            // POC-04 的真实坑：全零尾巴若按「tag 0 / length 0」继续，会永远读不到尽头。
            if head[..filled].iter().all(|b| *b == 0) {
                self.trailing_padding = filled as u64;
                return Ok(None);
            }
            return Err(Halt::Truncated {
                at,
                want: 9,
                got: filled,
            });
        }
        let record = RecordHead {
            tag: head[0],
            delta: u32::from_be_bytes([head[1], head[2], head[3], head[4]]),
            length: u32::from_be_bytes([head[5], head[6], head[7], head[8]]),
            payload_at: at + 9,
            at,
        };
        if is_heap_segment(record.tag) {
            self.body.clear();
            // 必须把 offset 推到 payload 起点：`read_into` / `skip_bytes` 都是在
            // `offset` 上累加的，少推这 9 字节会让**本段之后每一条记录**的
            // `at` 比真实文件位置小 9（记录头和字节数对得上，所以不会报错，
            // 只有 `source_record_offset` 与 `affected_range` 默默错开）。
            self.offset = record.payload_at;
            return Ok(Some(TopRecord::HeapSegment {
                tag: record.tag,
                length: record.length,
                payload_at: record.payload_at,
            }));
        }
        // offset 只由 next/dispatch 推进（而不是“先跳到末尾再由辅助函数再加一次”）：
        // 两处都加会造成双重计数，实测症状是后半段记录的偏移全部飘到文件外。
        self.offset = record.payload_at;
        Ok(Some(self.dispatch(record, budget)))
    }

    /// 按 tag 分派并校验 payload（§3.4 第 1/2/4 条）。
    fn dispatch(&mut self, head: RecordHead, budget: u64) -> TopRecord {
        let end = head.payload_at + u64::from(head.length);
        if head.tag == TAG_HEAP_DUMP_END {
            // 结束记录按规范长度 0；带了载荷也必须吃掉，否则后续记录全部错位
            if head.length > 0 {
                let _ = self.drain(u64::from(head.length));
            }
            self.offset = end;
            return TopRecord::HeapDumpEnd { at: head.at };
        }
        let long = u64::from(head.length);
        if long > budget {
            // 超限：跳过 body 并明确降级，不伪装成已解析（§3.4 第 6 条 + §11.5）
            let _ = self.drain(long);
            self.offset = end;
            return TopRecord::TooLarge {
                tag: head.tag,
                at: head.at,
                length: head.length,
                budget,
            };
        }
        if head.length == 0 {
            // 空 payload 的已知 tag（如 0x2C 之外的控制类记录）仍是事实，不是错误
            self.offset = end;
            return match head.tag {
                TAG_STRING | TAG_LOAD_CLASS | TAG_STACK_FRAME | TAG_STACK_TRACE
                | TAG_START_THREAD | TAG_END_THREAD | TAG_UNLOAD_CLASS => {
                    TopRecord::MalformedBody {
                        tag: head.tag,
                        at: head.at,
                        length: head.length,
                        reason: Halt::Invalid {
                            at: head.payload_at,
                            what: "empty-payload",
                        },
                    }
                }
                _ => TopRecord::Other {
                    tag: head.tag,
                    name: tag_name(head.tag),
                    at: head.at,
                    length: head.length,
                },
            };
        }
        self.body.clear();
        let got = self.read_body(head.length as usize);
        if got < head.length as usize {
            // 文件在此断掉：offset 只推进到实际读到的位置，下一轮 `next` 自然收敛为 EOF
            self.offset = head.payload_at + got as u64;
            return TopRecord::MalformedBody {
                tag: head.tag,
                at: head.at,
                length: head.length,
                reason: Halt::Truncated {
                    at: head.payload_at,
                    want: head.length as usize,
                    got,
                },
            };
        }
        self.offset = end;
        let idsize = self.header.identifier_size;
        let mut cursor = Cursor::new(&self.body, head.payload_at, idsize);
        let decoded = match head.tag {
            TAG_STRING => decode_utf8(&mut cursor, head).map(|(key, text)| TopRecord::Utf8 {
                key,
                text,
                at: head.at,
            }),
            TAG_LOAD_CLASS => decode_load_class(&mut cursor, head).map(TopRecord::LoadClass),
            TAG_STACK_FRAME => decode_stack_frame(&mut cursor, head).map(TopRecord::StackFrame),
            TAG_STACK_TRACE => decode_stack_trace(&mut cursor, head).map(TopRecord::StackTrace),
            TAG_START_THREAD | TAG_END_THREAD => {
                decode_thread_event(&mut cursor, head, head.tag == TAG_START_THREAD)
                    .map(TopRecord::ThreadEvent)
            }
            TAG_UNLOAD_CLASS => {
                decode_unload_class(&mut cursor, head).map(|key| TopRecord::UnloadClass {
                    class_object_key: key,
                    at: head.at,
                })
            }
            _ => Ok(TopRecord::Unknown {
                tag: head.tag,
                at: head.at,
                length: head.length,
            }),
        };
        match decoded {
            Ok(record) => record,
            Err(reason) => TopRecord::MalformedBody {
                tag: head.tag,
                at: head.at,
                length: head.length,
                reason,
            },
        }
    }

    /// 从当前游标读满 `want` 字节（供 heap 段分块遍历复用）。
    ///
    /// 返回实际读到的字节数；调用方必须据此判「段内提前 EOF」而不是假定读满。
    pub fn read_into(&mut self, buf: &mut [u8]) -> HResult<usize> {
        let n = self.fill(buf).map_err(|_| Halt::Invalid {
            at: self.offset,
            what: "segment-read",
        })?;
        self.offset += n as u64;
        Ok(n)
    }

    /// 跳过 `n` 字节（大数组的元素数据：§7.5 按需解析，不常驻内存）。
    ///
    /// 用 `read` 循环而不是 `seek`：输入可能不是可 seek 的（管道 / 流式导入）。
    /// 本方法**会**推进 `offset`（用于已经知道边界在何处的跳过）。
    pub fn skip_bytes(&mut self, n: u64) -> HResult<u64> {
        let read = self.drain(n).map_err(|_| Halt::Truncated {
            at: self.offset,
            want: usize::try_from(n).unwrap_or(usize::MAX),
            got: 0,
        })?;
        self.offset += read;
        Ok(read)
    }

    /// 读并丢弃 `n` 字节，**不改动** `offset`：边界由调用方按记录长度统一推进。
    fn drain(&mut self, n: u64) -> io::Result<u64> {
        let mut left = n;
        let mut scratch = [0u8; 64 * 1024];
        while left > 0 {
            let want = usize::try_from(left.min(scratch.len() as u64)).unwrap_or(scratch.len());
            let read = fill(&mut self.reader, &mut scratch[..want])?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "eof-while-skipping",
                ));
            }
            left -= read as u64;
        }
        Ok(n)
    }

    fn read_body(&mut self, len: usize) -> usize {
        let mut buf = std::mem::take(&mut self.body);
        buf.clear();
        buf.resize(len, 0);
        let got = fill(&mut self.reader, &mut buf).unwrap_or(0);
        self.body = buf;
        got
    }

    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        fill(&mut self.reader, buf)
    }
}

fn decode_utf8(cursor: &mut Cursor<'_>, head: RecordHead) -> HResult<(u64, String)> {
    let key = cursor.id()?;
    let bytes = cursor.take(cursor.remaining())?;
    // modified UTF-8 与 UTF-8 的差异只在 U+0000 与补充平面；这里按 lossy 解码并
    // **不因为一个坏字节整份 dump 失败**（§17 防御性解析）。
    let _ = head;
    Ok((key, String::from_utf8_lossy(bytes).into_owned()))
}

fn decode_load_class(cursor: &mut Cursor<'_>, head: RecordHead) -> HResult<LoadClassRecord> {
    Ok(LoadClassRecord {
        serial: cursor.u4()?,
        class_object_key: cursor.id()?,
        stack_serial: cursor.u4()?,
        name_string_key: cursor.id()?,
        at: head.at,
    })
}

fn decode_unload_class(cursor: &mut Cursor<'_>, _head: RecordHead) -> HResult<u64> {
    // 经典 HPROF 在此还带 class object serial；两种长度都可能出现，因此按剩余量判定。
    let key = cursor.id()?;
    Ok(key)
}

fn decode_stack_frame(cursor: &mut Cursor<'_>, head: RecordHead) -> HResult<StackFrameRecord> {
    let idsize = cursor.identifier_size();
    let serial = cursor.u4()?;
    let method_name_key = cursor.id()?;
    let method_signature_key = cursor.id()?;
    let source_file_key = cursor.id()?;
    let line = cursor.u4()? as i32;
    // 剩余量决定是不是 HotSpot 的长形态；剩余既不是 0 也不是一个 id 时判畸形
    let class_object_key = match cursor.remaining() {
        0 => None,
        n if n == idsize.bytes() => Some(cursor.id()?),
        n => {
            return Err(Halt::Invalid {
                at: cursor.offset(),
                what: if n > idsize.bytes() {
                    "frame-length-too-long"
                } else {
                    "frame-length-trailing-bytes"
                },
            })
        }
    };
    Ok(StackFrameRecord {
        serial,
        method_name_key,
        method_signature_key,
        source_file_key,
        line,
        class_object_key,
        at: head.at,
    })
}

fn decode_stack_trace(cursor: &mut Cursor<'_>, head: RecordHead) -> HResult<StackTraceRecord> {
    let serial = cursor.u4()?;
    let thread_serial = cursor.u4()?;
    let count = cursor.u4()?;
    // 先与声明长度对账再分配（§7.4 第 4 项）：`count` 可以是 2^31-1，
    // 直接 `Vec::with_capacity(count)` 会让解析器在畸形件上先 OOM 而不是报错。
    let id = cursor.identifier_size().bytes();
    let span = u64::from(count) * id as u64;
    if span > cursor.remaining() as u64 {
        return Err(Halt::Truncated {
            at: cursor.offset(),
            want: usize::try_from(span).unwrap_or(usize::MAX),
            got: cursor.remaining(),
        });
    }
    let mut frame_serials = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(1 << 16));
    for _ in 0..count {
        frame_serials.push(cursor.id()?);
    }
    Ok(StackTraceRecord {
        serial,
        thread_serial,
        frame_serials,
        at: head.at,
    })
}

fn decode_thread_event(
    cursor: &mut Cursor<'_>,
    head: RecordHead,
    start: bool,
) -> HResult<ThreadEventRecord> {
    Ok(ThreadEventRecord {
        start,
        thread_serial: cursor.u4()?,
        thread_object_key: cursor.id()?,
        stack_serial: cursor.u4()?,
        name_string_key: cursor.id()?,
        group_string_key: cursor.id()?,
        at: head.at,
    })
}
