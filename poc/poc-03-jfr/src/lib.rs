//! POC-03：JFR record 级自研解码（JPA-09-004 §6）。
//!
//! 本 crate 只做一件事：**不依赖任何外部 JFR 库**，把 `.jfr` 二进制文件解到
//! record 级字段值，并用四层证据判定解码是否正确（§6.4 / 计划 §2）。
//!
//! 格式的权威依据是 JDK 21 自带 `src.zip` 中的消费端实现
//! （`jdk.jfr.internal.consumer.*`、`jdk.jfr.internal.{MetadataReader,Type}`），
//! 逐文件核对得到的字节级语义写进了各模块注释，并在 GD-001 上实测验证。
//! 与 `JPA-09-004` §6 无关的推测一律不写入解码器。
//!
//! ## 与计划 §2 假设的偏差（必须如实记录）
//!
//! 计划 §2 写了「事件 payload（varint / zigzag / **sequence encoding 同类型差分与
//! delta 数组**）」。对 JDK 21 消费端全量核对后的事实是：
//!
//! - 读路径**没有** sequence / 同类型差分 / delta 数组。`EventParser.parse` 只读
//!   `startTicks`（+ 声明了 `duration` 字段时再读一个 `durationTicks`），随后按
//!   `ParserFactory` 生成的字段解析器逐个解析；`ArrayParser` 是 `int size` + size 个
//!   元素，元素值本身不做差分还原。
//! - 唯一的 delta 语义是 **checkpoint 链的 `delta` 字段**（指向下一个更旧的
//!   checkpoint 的字节偏移，实测为负），见 `ChunkParser.fillConstantPools`。
//! - 也没有 zigzag：`RecordingInput.readLong` 是 7-bit 组的无符号 LEB 拼接，
//!   前 8 组各贡献 7 bit（`b & 0x7F`），**第 9 字节不掩码、直接左移 56 位**；
//!   所以 `[0x80×8, 0xFF]` 的值是 `-2^56`（= 0xFF00000000000000）而不是
//!   `i64::MIN`——负数靠“第 9 字节包含符号位”自然表示。
//!
//! 因此本 crate 实现的是**实测语义**，该偏差在 `poc/reports/POC-03-实验报告.md`
//! 与 `docs/adr/JPA-ADR-005-JFR解析策略.md` 中登记，不做静默处理。

pub mod crosscheck;
pub mod decode;
pub mod event;
pub mod fields;
pub mod golden;
pub mod header;
pub mod metadata;
pub mod pools;
pub mod reader;
pub mod report;
pub mod strings;
pub mod timestamp;
pub mod value;

pub use reader::Input;

/// 全 crate 统一的Result：上层靠 [`Error::Truncated`] 区分“正常截断”与“硬错误”。
pub type Result<T> = std::result::Result<T, Error>;

/// chunk 头固定长度（`ChunkHeader.HEADER_SIZE = 68`）。
pub const HEADER_SIZE: usize = 68;
/// 文件/chunk 魔数（`ChunkHeader.FILE_MAGIC`）。
pub const FILE_MAGIC: [u8; 4] = *b"FLR\0";
/// metadata 事件的 type id（`ChunkHeader.METADATA_TYPE_ID`）。
pub const METADATA_TYPE_ID: u64 = 0;
/// checkpoint 事件的 type id（`ChunkParser.CONSTANT_POOL_TYPE_ID`）。
pub const CHECKPOINT_TYPE_ID: u64 = 1;
/// 末个 chunk 标志位（`ChunkHeader.MASK_FINAL_CHUNK`，位于字节 67）。
pub const MASK_FINAL_CHUNK: u8 = 1 << 1;
/// JVM 正在改写 chunk 头的哨兵值（`ChunkHeader.UPDATING_CHUNK_HEADER`）。
pub const UPDATING_CHUNK_HEADER: u8 = 255;
/// flag 字节位置（`ChunkHeader.FLAG_BYTE_POSITION`）。
pub const FLAG_BYTE_POSITION: usize = 67;
/// 本解码器支持的版本上界：JDK 21 消费端只接受 1.x / 2.x。
pub const SUPPORTED_MAJOR: [u16; 2] = [1, 2];

/// chunk 头各字段的绝对偏移（大端 raw，取自 `ChunkHeader` 常量与读取顺序）。
/// 注意 `OFF_FILE_STATE` 处是一个 4 字节字（顺序解析时被 `skipBytes(4)` 跳过），
/// 其中只有 **byte 64 = fileState**、**byte 67 = flagByte** 对消费端有意义。
pub const OFF_MAJOR: usize = 4;
pub const OFF_MINOR: usize = 6;
pub const OFF_CHUNK_SIZE: usize = 8;
pub const OFF_CONSTANT_POOL_POS: usize = 16;
pub const OFF_METADATA_POS: usize = 24;
pub const OFF_START_NANOS: usize = 32;
pub const OFF_DURATION_NANOS: usize = 40;
pub const OFF_START_TICKS: usize = 48;
pub const OFF_TICKS_PER_SECOND: usize = 56;
pub const OFF_FILE_STATE: usize = 64;

/// 解码错误。分「格式性」与「数据性」两类：前者必须让解析器停止或降级该
/// chunk/事件，后者按 §6.5「不支持的事件能够明确标记」转成记录而非失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 文件不足以放下一个完整 chunk 头。
    NoChunkData,
    /// 魔数不是 `FLR\0`。
    BadMagic { at: usize, got: [u8; 4] },
    /// 版本不受支持。
    UnsupportedVersion { major: u16, minor: u16 },
    /// 读取越界（截断文件的正常表现，调用方据此降级）。
    Truncated { need: usize, have: usize },
    /// 事件 size 为 0（`ChunkParser.readEvent` 显式报错）。
    ZeroEventSize,
    /// checkpoint 位置上的 type id 不是 1。
    ExpectedCheckpoint { at: usize, found: u64 },
    /// checkpoint 声明的 size 与实际消费字节不符（§6.2 结构自洽断言）。
    CheckpointSizeMismatch {
        at: usize,
        declared: u64,
        consumed: usize,
    },
    /// 常量池 count = 0（Java 侧为 InternalError：池至少要有一个元素）。
    EmptyPool { type_id: u64 },
    /// 常量池引用的类型在 metadata 中不存在。
    UnknownPoolType { type_id: u64 },
    /// metadata 中未定义的类型。
    UnknownType { id: u64, field: String },
    /// 未知字符串编码字节。
    UnknownStringEncoding(u8),
    /// 字符串池索引越界。
    StringIndexOutOfRange { index: u64, size: usize },
    /// metadata 元素树缺少必需的根元素。
    MissingElement(String),
    /// checkpoint 链成环或 delta 越界（损坏文件）。
    BadCheckpointChain { at: usize, delta: i64 },
    /// 递归深度超限（损坏文件造成的自引用类型）。
    DepthLimitExceeded { limit: u32 },
    /// chunk 大小声明与实际字节流冲突。
    BadChunkSize { declared: u64, file_size: usize },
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
        assert_eq!(OFF_MAJOR, 4);
        assert_eq!(OFF_START_NANOS, 32);
        assert_eq!(OFF_FILE_STATE + 4, HEADER_SIZE);
        assert_eq!(FLAG_BYTE_POSITION, HEADER_SIZE - 1);
        assert_eq!(HEADER_SIZE, 68);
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
