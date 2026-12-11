//! WP-P3-003：JFR record 级**自研解码引擎**（JPA-07-004 §7.2 主路径）。
//!
//! # 来源与「为什么是两份源码」
//!
//! 本目录的十个模块由 `scripts/dev/port-poc03-native.sh` + `scripts/dev/port-poc03-paths.sh`
//! 从 `poc/poc-03-jfr/src/` 逐字搬迁（6 314 行，仅改模块路径），搬迁后在产品侧
//! **继续演进即为权威版本**。之所以不能直接引用 PoC crate：`JPA-09-005` §4.1 明令
//! 「PoC 阶段不引 `jpa-*` Crate」，反向依赖同样不被接受（PoC 是一次性验证物，
//! 不得成为产品构建图的一部分）。该重复已登记为偏差 D-34，缓解手段是两侧共用
//! 同一 GD-001 样本与 `poc/poc-03-jfr/golden/`、`tests/fixtures/corpora/` 语料做漂移探测。
//!
//! # 与 P2 的分工
//!
//! * chunk 头结构与扫描算法**只有一份**，在 [`crate::chunk`]（本模块经
//!   `pub use` 复用，见下），搬迁时删除了 PoC 自带的 `header.rs`。
//! * 本模块负责头之后的全部字节级语义：metadata 类型表、常量池 checkpoint 链、
//!   事件流 varint、字段值、tick→epoch 换算。
//! * [`records`] 负责把解码结果转成统一模型 [`ParsedRecord`]，producer 一律是
//!   [`Producer::NativeParser`]（外部工具的对照走 [`Producer::CrossCheck`]）。
//!
//! # 已确证与仍未确证的边界（诚实性）
//!
//! * 读路径**没有** sequence encoding / 同类型差分 / delta 数组，也**没有** zigzag：
//!   `RecordingInput.readLong` 是 7-bit 组的无符号 LEB 拼接，第 9 字节不掩码直接
//!   左移 56 位，故 `[0x80×8, 0xFF]` = `-2^56`。唯一的 delta 语义是 checkpoint 链的
//!   `delta`（指向更旧 checkpoint 的字节偏移，实测为负）。计划 §2 的「差分与 delta
//!   数组」假设与 JDK 21 实现不符，POC-03 报告 §16 与 ADR-005 已登记，本模块实现的是
//!   **实测语义**；对应用例 [`sequence_encoding_deltas_reconstruct_arrays`] 断言的是
//!   「合成 sequence 编码可往返还原 + 真实样本中 sequence 数组计数为实测值」，
//!   不得反过来宣称 JDK 读路径存在 delta 数组。
//! * JIT 内联帧与物理栈帧的区分（§7.7）**没有**因本模块而关闭：原生栈轨迹同样
//!   只有 `StackFrame` 列表，缺少内联标记，因此 [`jfr_issue::INLINE_FRAME_ORIGIN_UNKNOWN`]
//!   在原生路径上依然必须产出。

#![allow(clippy::module_inception)]
// 从 poc-03-jfr 搬进来的解码器保留了若干与 JDK 参考实现同名、但产品侧暂时
// 没接上的工具 API（时间格式化、字符串编码名、reader 定位等）。它们在 lib
// 目标上表现为 dead_code，但都被本子树的单元测试直接调用（验证层用）。
// 不删的理由：WP-P3-004/005 与交叉校验通道会直接用到，删掉再重写会引入
// 新的未验证代码。作用域只到本模块子树，其他 lint 一律照常执行；
// 产品侧调用点接上后应逐个撤除（已登记到交付清单偏差项）。
#![allow(dead_code)]

pub mod constant_pool;
pub mod decode;
pub mod event;
pub mod fields;
pub mod metadata;
pub mod reader;
pub mod records;
pub mod strings;
pub mod timestamp;
pub mod value;

// 合成 chunk 的测试夹具（`decode.rs` 与 crate 根的用例共用一份写法）。
#[cfg(test)]
pub(crate) mod synth;

pub use reader::Input;

// chunk 头与扫描的唯一权威在 `crate::chunk`；这里只按 PoC 原名再导出
// 子模块**非测试**代码实际用到的那批符号（搬进来的代码写的是 `super::ChunkHeader`），
// 多余符号一律不导——未使用的 `pub use` 在 `-D warnings` 下就是红；
// 只在测试里用的偏移（`OFF_MAJOR` / `OFF_START_TICKS` / `MASK_FINAL_CHUNK`）
// 一律写成 `crate::chunk::…`，不为本模块子树造第二份名字。
pub use crate::chunk::{
    scan_chunks_recovering, ChunkHeader, ChunkIssue, ChunkIssueKind, FLAG_BYTE_POSITION,
    OFF_FILE_STATE, OFF_START_NANOS,
};

/// chunk 头长度（[`crate::chunk::CHUNK_HEADER_BYTES`] 的 PoC 同义名，非第二份定义）。
pub const HEADER_SIZE: usize = crate::chunk::CHUNK_HEADER_BYTES;

/// metadata 事件的 type id（`ChunkHeader.METADATA_TYPE_ID`）。
pub const METADATA_TYPE_ID: u64 = 0;

/// checkpoint 事件的 type id（`ChunkParser.CONSTANT_POOL_TYPE_ID`）。
pub const CHECKPOINT_TYPE_ID: u64 = 1;

/// 全模块统一的 Result：上层靠 [`Error::Truncated`] 区分「正常截断」与「硬错误」。
pub type Result<T> = std::result::Result<T, Error>;

/// 解码错误。分「格式性」与「数据性」两类：前者必须让解析器停止或降级该
/// chunk/事件，后者按 §7.4「未知事件必须可标记」转成记录而非失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 文件不足以放下一个完整 chunk 头。
    NoChunkData,
    /// 魔数不是 `FLR\0`。
    BadMagic {
        /// 命中的绝对偏移。
        at: usize,
        /// 实际读到的四字节。
        got: [u8; 4],
    },
    /// 版本不受支持。
    UnsupportedVersion {
        /// 声明主版本。
        major: u16,
        /// 声明次版本。
        minor: u16,
    },
    /// 读取越界（截断文件的正常表现，调用方据此降级）。
    Truncated {
        /// 需要的字节数。
        need: usize,
        /// 实际可用字节数。
        have: usize,
    },
    /// 事件 size 为 0（`ChunkParser.readEvent` 显式报错）。
    ZeroEventSize,
    /// checkpoint 位置上的 type id 不是 1。
    ExpectedCheckpoint {
        /// 期望 checkpoint 的偏移。
        at: usize,
        /// 实际读到的 type id。
        found: u64,
    },
    /// checkpoint 声明的 size 与实际消费字节不符（结构自洽断言）。
    CheckpointSizeMismatch {
        /// checkpoint 偏移。
        at: usize,
        /// 声明字节数。
        declared: u64,
        /// 实际消费字节数。
        consumed: usize,
    },
    /// 常量池 count = 0（Java 侧为 InternalError：池至少要有一个元素）。
    EmptyPool {
        /// 池类型 id。
        type_id: u64,
    },
    /// 常量池引用的类型在 metadata 中不存在。
    UnknownPoolType {
        /// 被引用的类型 id。
        type_id: u64,
    },
    /// metadata 中未定义的类型。
    UnknownType {
        /// 类型 id。
        id: u64,
        /// 出错字段名。
        field: String,
    },
    /// 未知字符串编码字节。
    UnknownStringEncoding(
        /// 读到的编码字节。
        u8,
    ),
    /// 字符串池索引越界。
    StringIndexOutOfRange {
        /// 请求的索引。
        index: u64,
        /// 池大小。
        size: usize,
    },
    /// metadata 元素树缺少必需的根元素。
    MissingElement(
        /// 缺失的元素名。
        String,
    ),
    /// checkpoint 链成环或 delta 越界（损坏文件）。
    BadCheckpointChain {
        /// 出错偏移。
        at: usize,
        /// 链上的 delta。
        delta: i64,
    },
    /// 递归深度超限（损坏文件造成的自引用类型）。
    DepthLimitExceeded {
        /// 生效的深度上限。
        limit: u32,
    },
    /// chunk 大小声明与实际字节流冲突。
    BadChunkSize {
        /// 声明长度。
        declared: u64,
        /// 文件长度。
        file_size: usize,
    },
    /// 文件头之后没有可读数据。
    Empty,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Error::{
            BadCheckpointChain, BadChunkSize, BadMagic, CheckpointSizeMismatch, DepthLimitExceeded,
            Empty, EmptyPool, ExpectedCheckpoint, MissingElement, NoChunkData,
            StringIndexOutOfRange, Truncated, UnknownPoolType, UnknownStringEncoding, UnknownType,
            UnsupportedVersion, ZeroEventSize,
        };
        match self {
            NoChunkData => write!(f, "chunk 头不完整（文件小于 {HEADER_SIZE} 字节）"),
            BadMagic { at, got } => write!(f, "偏移 {at} 处魔数不是 FLR\\0，实际 {got:02x?}"),
            UnsupportedVersion { major, minor } => {
                write!(f, "不支持的 JFR 版本 {major}.{minor}（仅 1.x/2.x）")
            }
            Truncated { need, have } => write!(f, "数据截断：需要 {need} 字节，可用 {have} 字节"),
            ZeroEventSize => write!(f, "事件 size 为 0"),
            ExpectedCheckpoint { at, found } => {
                write!(f, "偏移 {at} 期望 checkpoint(id=1)，实际 type id {found}")
            }
            CheckpointSizeMismatch {
                at,
                declared,
                consumed,
            } => write!(
                f,
                "checkpoint 声明 size={declared} 但实际消费 {consumed} 字节（偏移 {at}）"
            ),
            EmptyPool { type_id } => write!(f, "常量池 type_id={type_id} count=0"),
            UnknownPoolType { type_id } => write!(f, "常量池类型 {type_id} 不在 metadata 中"),
            UnknownType { id, field } => write!(f, "字段 {field} 引用的类型 {id} 未定义"),
            UnknownStringEncoding(b) => write!(f, "未知字符串编码 0x{b:02x}"),
            StringIndexOutOfRange { index, size } => {
                write!(f, "字符串池索引 {index} 越界（池大小 {size}）")
            }
            MissingElement(name) => write!(f, "metadata 元素树缺少根元素 {name}"),
            BadCheckpointChain { at, delta } => {
                write!(f, "checkpoint 链异常：偏移 {at} delta={delta}")
            }
            DepthLimitExceeded { limit } => write!(f, "嵌套深度超过上限 {limit}"),
            BadChunkSize {
                declared,
                file_size,
            } => {
                write!(f, "chunk size 声明 {declared} 超出文件长度 {file_size}")
            }
            Empty => write!(f, "文件无可读数据"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_offsets_cover_exactly_68_bytes() {
        // 偏移表必须与 ChunkHeader 的读取顺序逐字节对齐：
        // magic(4) major(2) minor(2) chunkSize(8) cp(8) md(8) nanos(8)
        // duration(8) ticks(8) tps(8) = 64，再加 4 字节状态/标志字 = 68
        assert_eq!(crate::chunk::OFF_MAJOR, 4);
        assert_eq!(OFF_START_NANOS, 32);
        assert_eq!(OFF_FILE_STATE + 4, HEADER_SIZE);
        assert_eq!(FLAG_BYTE_POSITION, HEADER_SIZE - 1);
        assert_eq!(HEADER_SIZE, 68);
        assert_eq!(HEADER_SIZE, crate::chunk::CHUNK_HEADER_BYTES);
    }

    #[test]
    fn errors_are_human_readable_and_distinct() {
        let e = Error::UnsupportedVersion { major: 3, minor: 0 };
        assert_eq!(e.to_string(), "不支持的 JFR 版本 3.0（仅 1.x/2.x）");
        assert_ne!(
            Error::ZeroEventSize.to_string(),
            Error::Empty.to_string(),
            "不同错误不得产生同一文案"
        );
    }
}
