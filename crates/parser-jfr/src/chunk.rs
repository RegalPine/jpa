//! JPA-07-004 §7.2/§7.3：chunk 头解码与多 chunk 链式遍历（含 magic 扫描的假边界辨析）。
//!
//! # 本文件是 chunk 头布局的**唯一权威**
//!
//! WP-P3-003 把 POC-03 已验证的 record 级解码器实装进本 crate（`native/` 目录），
//! 搬迁时删掉了 PoC 自带的 `header.rs`，头结构与扫描算法一律落到这里，
//! 否则「同一份字节、两套字段定义」正是 POC-03 报告里点名要防的错（ADR-005 D2）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.ChunkHeader`（JDK 21 `src.zip`）+ GD-001
//! 逐字节实测。字段布局：
//!
//! ```text
//! 偏移  长度  字段                 读取方式
//!  0     4   "FLR\0"              verifyMagic
//!  4     2   major                readRawShort（大端）   必须 ∈ {1,2}
//!  6     2   minor                readRawShort
//!  8     8   chunkSize            readRawLong   ← JVM 更新，非可信但用于定位
//! 16     8   constantPoolPosition readRawLong   ← 相对 chunk 起点
//! 24     8   metadataPosition     readRawLong   ← 相对 chunk 起点
//! 32     8   startNanos           readRawLong   （epoch 纳秒）
//! 40     8   durationNanos        readRawLong
//! 48     8   startTicks           readRawLong   （计时器 tick）
//! 56     8   ticksPerSecond       readRawLong
//! 64     4   ← skipBytes(Int.BYTES)；其中 byte 64 = fileState、byte 67 = flagByte
//! ```
//!
//! **P2 的三处「语义未确证」已由 POC-03 确证并改名**（偏差登记见交付物清单 D-33）：
//! 旧 `content_size`（@16）实为 `constant_pool_offset`；旧 `opaque_u64_at_24` 实为
//! `metadata_offset`；旧 `opaque_u64_at_48/56` 实为 `start_ticks` / `ticks_per_second`。
//! 这不是「换个名字」：record 解码必须靠 @16/@24 定位常量池与类型表，靠 @48/@56
//! 才能把 tick 换算成 epoch（见 [`crate::native::timestamp::TimeConverter`]）。
//!
//! **两个极易读错的位**（GD-001 实测：64..67 = `00 00 00 01`）：
//! * `file_state` 是 **byte 64 单字节**，不是 int32。`ChunkHeader.refresh()` 用
//!   `readPhysicalByte()` 取两次比对，`finished = fileState == 0`；若按 int32 读，
//!   GD-001 得到 1 会被误判为「未写完」。
//! * `flag_byte` 是 **byte 67**，`final_chunk = (flagByte & MASK_FINAL_CHUNK) != 0`；
//!   GD-001 的 flagByte = 1，bit1 未置 ⇒ **单 chunk 终态文件也不带 FINAL_CHUNK**，
//!   因此该位只能作为证据上报，不得当作多 chunk 遍历的终止条件。
//!
//! # §7.3 最重要的一条实测结论（已由 POC-03 补全成因）
//!
//! 「不能假设整个 JFR 文件只有一个 Chunk」。真实 GD-001 里 `FLR\0` 出现 **31 次**，
//! 而 `jfr summary` 报 **`Chunks: 1`**。P2 把这 30 处判为「数据区里的同字节序列」；
//! POC-003 实测给出了更强也更准确的结论：**30 处全部是 JVM 每次 flush 追加的
//! chunk 头快照**（紧跟一条 `size = 27 + 68` 的 in-stream checkpoint 记录，快照自带
//! 的 `chunkSize` 字段写的是「快照自身的结束位置」）。因此：
//!
//! * [`ChunkScan::spurious_magic_count`] 保留原数值口径（magic 命中数 − chunk 数），
//!   它是「不得按 magic 切块」的可断言证据；
//! * [`ChunkScan::snapshot_count`] 新增，说明这些命中**为什么**不是随机数据巧合；
//! * 边界一律以 @8 声明大小链式推进（[`scan_chunks`]），与 JDK 的
//!   `ChunkHeader.nextHeader()` 一致。
//!
//! # 两种遍历策略，一份头定义
//!
//! * [`scan_chunks`]：**严格视图**（§7.3 的验收面）。size 不可用或越过 EOF 时
//!   停止并报错，绝不猜测边界——这是 P2 已验收的行为，一字不改地保留。
//! * [`scan_chunks_recovering`]：**恢复视图**（POC-03 实装，供 record 解码使用）。
//!   在 size 说谎时按魔数重建边界，但先用 [`snapshot_form`] 把「flush 头快照」与
//!   「真损坏」分开，避免把 30 份快照当成 30 个 chunk。
//!
//! 两者共用同一份 [`ChunkHeader`] 与同一组魔数/快照判据，差别只在**损坏文件上的
//! 处置策略**，不在格式理解；调用方（`parser.rs`）必须比较两个视图的 chunk 数并把
//! 分歧上报，不允许各说各话。

use crate::error::{issue_codes, ParseIssue};
use crate::native::Error;
use crate::*;
use byteorder::{ByteOrder, BE};
use jpa_kernel::{ClockDomainId, Duration, RawUnit, TimeScale, Timestamp, U64Range};

/// 解析器标识（注册表与溯源都用它）。
pub const JFR_PARSER_ID: &str = "jfr";

/// 解析器版本。
pub const JFR_PARSER_VERSION: &str = "0.1.0";

/// chunk magic：`FLR` + NUL（实测 GD-001 @0）。
pub const JFR_MAGIC: [u8; 4] = *b"FLR\0";

/// 同上，按 JDK 源码命名（`ChunkHeader.FILE_MAGIC`），供 `native/` 内部使用。
pub const FILE_MAGIC: [u8; 4] = JFR_MAGIC;

/// chunk 头固定长度（JDK `ChunkHeader.HEADER_SIZE = 68`）。
///
/// 取 68 的依据是实测自洽：末 chunk 的 FLR 位于 651,565，`651,565 + 68 = 651,633`
/// 恰为文件长度，且 @8 的声明大小同为 651,633。
pub const CHUNK_HEADER_BYTES: usize = 68;

/// 已确证的最高 JDK JFR 格式主版本（GD-001 为 2.1）。
const KNOWN_MAJOR: u16 = 2;

/// 本解码器接受的格式主版本（JDK 21 消费端只接受 1.x / 2.x）。
pub const SUPPORTED_MAJOR: [u16; 2] = [1, 2];

/// 末个 chunk 标志位（`ChunkHeader.MASK_FINAL_CHUNK`，位于 byte 67）。
pub const MASK_FINAL_CHUNK: u8 = 1 << 1;

/// JVM 正在改写 chunk 头的哨兵值（`ChunkHeader.UPDATING_CHUNK_HEADER`）。
pub const UPDATING_CHUNK_HEADER: u8 = 255;

/// flag 字节位置（`ChunkHeader.FLAG_BYTE_POSITION`）。
pub const FLAG_BYTE_POSITION: usize = 67;

/// 以下偏移表取自 `ChunkHeader` 的常量与读取顺序（大端 raw 区）。
/// `OFF_FILE_STATE` 处是一个 4 字节字（顺序解析时被 `skipBytes(4)` 跳过），
/// 其中只有 byte 64 = fileState、byte 67 = flagByte 对消费端有意义。
pub const OFF_MAJOR: usize = 4;
/// 次版本偏移。
pub const OFF_MINOR: usize = 6;
/// 声明 chunk 长度偏移。
pub const OFF_CHUNK_SIZE: usize = 8;
/// 常量池起点偏移（相对 chunk）。
pub const OFF_CONSTANT_POOL_POS: usize = 16;
/// metadata 事件起点偏移（相对 chunk）。
pub const OFF_METADATA_POS: usize = 24;
/// chunk 起始 epoch 纳秒偏移。
pub const OFF_START_NANOS: usize = 32;
/// chunk 时长纳秒偏移。
pub const OFF_DURATION_NANOS: usize = 40;
/// 计时器基准 tick 偏移。
pub const OFF_START_TICKS: usize = 48;
/// 计时器频率偏移。
pub const OFF_TICKS_PER_SECOND: usize = 56;
/// 文件状态字节偏移（单字节语义，见模块文档）。
pub const OFF_FILE_STATE: usize = 64;

/// chunk 头（JPA-07-004 §7.1 第 1 项；字段语义见模块文档的偏移表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkHeader {
    /// 文件内第几个 chunk，从 0 起（严格视图与恢复视图共用）。
    pub index: usize,
    /// chunk 在文件中的绝对起点。
    pub absolute_start: usize,
    /// 格式主版本（实测 GD-001 = 2）
    pub major: u16,
    /// 格式次版本（实测 GD-001 = 1）
    pub minor: u16,
    /// chunk 声明总大小（@8，含头）
    pub chunk_size: u64,
    /// 常量池起点（@16，相对 chunk；POC-03 确证，旧名 `content_size` 有误）
    pub constant_pool_offset: u64,
    /// metadata 事件起点（@24，相对 chunk；旧名 `opaque_u64_at_24`）
    pub metadata_offset: u64,
    /// chunk 起始时间（@32，epoch 纳秒；与 `jfr summary` 的 Start 吻合）
    pub start_nanos: u64,
    /// chunk 时长（@40，纳秒；与 `jfr summary` 的 Duration 吻合）
    pub duration_nanos: u64,
    /// 计时器基准 tick（@48；旧名 `opaque_u64_at_48`）
    pub start_ticks: u64,
    /// 计时器频率（@56，GD-001 = 1e9）
    pub ticks_per_second: u64,
    /// byte 64：JVM 维护的文件状态；0 = 该 chunk 已写完（`finished`），
    /// 255 = [`UPDATING_CHUNK_HEADER`]（在线录制中正在改头，离线文件不应出现）。
    pub file_state: u8,
    /// byte 67：标志位，bit1 = [`MASK_FINAL_CHUNK`]。
    pub flag_byte: u8,
    /// 声明的 chunk 尾超出文件实际长度（或小于头长）⇒ 截断/说谎。
    pub truncated: bool,
}

impl ChunkHeader {
    /// 在 `absolute_start` 处解析一个 chunk 头（**解码入口**，带主版本门禁）。
    ///
    /// 错误区分三件事，调用方据此判定「不是 chunk」与「chunk 被截断」：
    /// [`Error::NoChunkData`]（文件连一个头都放不下）、[`Error::Truncated`]（头不完整）、
    /// [`Error::BadMagic`] / [`Error::UnsupportedVersion`]（位置不是 chunk 起点 / 版本不接受）。
    ///
    /// 主版本不在 [`SUPPORTED_MAJOR`] 就直接失败是**解码器**的立场（不认识的布局
    /// 不能猜）；`scan_chunks` 与 `detect` 需要的是「结构命中但标为实验性」（§6.2），
    /// 因此它们走 [`ChunkHeader::probe`]。
    pub fn parse(bytes: &[u8], absolute_start: usize, index: usize) -> Result<Self, Error> {
        let header = Self::probe(bytes, absolute_start, index)?;
        if !SUPPORTED_MAJOR.contains(&header.major) {
            return Err(Error::UnsupportedVersion {
                major: header.major,
                minor: header.minor,
            });
        }
        Ok(header)
    }

    /// 只校验 magic 与长度，不管主版本是否认识（严格视图 / detect 用）。
    ///
    /// 与 [`ChunkHeader::parse`] 共用同一份字段读取代码，因此两个视图对同一个头的
    /// 字段理解不可能分叉；唯一差别就是主版本门禁。
    pub fn probe(bytes: &[u8], absolute_start: usize, index: usize) -> Result<Self, Error> {
        if bytes.len() < CHUNK_HEADER_BYTES {
            return Err(Error::NoChunkData);
        }
        if absolute_start + CHUNK_HEADER_BYTES > bytes.len() {
            return Err(Error::Truncated {
                need: CHUNK_HEADER_BYTES,
                have: bytes.len() - absolute_start,
            });
        }
        let h = &bytes[absolute_start..absolute_start + CHUNK_HEADER_BYTES];
        let mut magic = [0u8; 4];
        magic.copy_from_slice(&h[0..4]);
        if magic != FILE_MAGIC {
            return Err(Error::BadMagic {
                at: absolute_start,
                got: magic,
            });
        }
        let major = BE::read_u16(&h[OFF_MAJOR..OFF_MAJOR + 2]);
        let minor = BE::read_u16(&h[OFF_MINOR..OFF_MINOR + 2]);
        let rd = |off: usize| -> u64 { BE::read_u64(&h[off..off + 8]) };
        let chunk_size = rd(OFF_CHUNK_SIZE);
        let declared_end = absolute_start as u128 + u128::from(chunk_size);
        let truncated =
            chunk_size < CHUNK_HEADER_BYTES as u64 || declared_end > bytes.len() as u128;
        Ok(Self {
            index,
            absolute_start,
            major,
            minor,
            chunk_size,
            constant_pool_offset: rd(OFF_CONSTANT_POOL_POS),
            metadata_offset: rd(OFF_METADATA_POS),
            start_nanos: rd(OFF_START_NANOS),
            duration_nanos: rd(OFF_DURATION_NANOS),
            start_ticks: rd(OFF_START_TICKS),
            ticks_per_second: rd(OFF_TICKS_PER_SECOND),
            file_state: h[OFF_FILE_STATE],
            flag_byte: h[FLAG_BYTE_POSITION],
            truncated,
        })
    }

    /// 事件区起点：头之后（`absoluteEventStart = absoluteChunkStart + HEADER_SIZE`）。
    pub fn event_start(&self) -> usize {
        self.absolute_start + CHUNK_HEADER_BYTES
    }

    /// `absolute_start + offset` 的**饱和**版本。三个偏移字段都是从文件里读的 u64，
    /// 最大 1.8e19，而 `as usize` 会截断、截断后再加会在 usize 上溢出：
    /// debug/overflow-check 下直接 panic（P3 fuzz 目标 parse_jfr 实测崩在
    /// [`Self::absolute_md`] 那一行），release 下则回绕成一个落在文件内的小地址——
    /// 把越界读伪装成合法偏移，比崩难发现得多。饱和后一定 > `file_size`，
    /// 于是调用方的越界判定自然成立：「声明位置超出可寻址范围」就是损坏。
    pub fn saturating_abs(&self, offset: u64) -> usize {
        self.absolute_start
            .saturating_add(usize::try_from(offset).unwrap_or(usize::MAX))
    }

    /// chunk 绝对末尾，按文件长度钳制（截断时即为文件尾）。
    pub fn absolute_end(&self, file_size: usize) -> usize {
        self.saturating_abs(self.chunk_size).min(file_size)
    }

    /// 常量池绝对偏移；声明值非法时返回 `None`（损坏）。
    pub fn absolute_cp(&self, file_size: usize) -> Option<usize> {
        let at = self.saturating_abs(self.constant_pool_offset);
        (self.constant_pool_offset > 0 && at < file_size).then_some(at)
    }

    /// metadata 事件绝对偏移；`metadataPosition == 0` 在 Java 侧等价于「该 chunk 无内容」。
    pub fn absolute_md(&self, file_size: usize) -> Option<usize> {
        let at = self.saturating_abs(self.metadata_offset);
        (self.metadata_offset >= CHUNK_HEADER_BYTES as u64 && at < file_size).then_some(at)
    }

    /// `flagByte` bit1（不得当作遍历终止条件，见模块文档）。
    pub fn is_final_chunk(&self) -> bool {
        self.flag_byte & MASK_FINAL_CHUNK != 0
    }

    /// `fileState == 0`（`ChunkHeader.refresh()` 里的 `finished` 判据）。
    pub fn is_finished(&self) -> bool {
        self.file_state == 0
    }

    /// byte 64 == 255：JVM 正在并发更新 chunk 头，size/cp/md 不可信。
    /// 离线解析只应处理终态文件，出现该值必须记入诊断而不是静默使用。
    pub fn is_updating(&self) -> bool {
        self.file_state == UPDATING_CHUNK_HEADER
    }

    /// 格式版本（供 §6.2 的支持矩阵判定）。
    pub fn format_version(&self) -> FormatVersion {
        FormatVersion::numeric(u32::from(self.major), u32::from(self.minor))
    }

    /// 声明大小是否可用作链式推进：非零、且能容纳头本身。
    pub const fn size_is_usable(&self) -> bool {
        self.chunk_size >= CHUNK_HEADER_BYTES as u64
    }

    /// epoch 纳秒是否落在可信区间（1970-01-01 ~ 2500-01-01）。
    ///
    /// 判据刻意宽松：这里只拦「明显是别的语义被当成时间」的情况，
    /// 不做时区或合理性推断。
    pub const fn start_time_is_plausible(&self) -> bool {
        // 2500-01-01T00:00:00Z ≈ 9.953e18 ns
        self.start_nanos >= 1_000_000_000_000_000_000
            && self.start_nanos < 9_953_000_000_000_000_000
    }

    /// chunk 结束时间（epoch 纳秒，饱和加）。
    pub const fn end_time_ns(&self) -> u64 {
        self.start_nanos.saturating_add(self.duration_nanos)
    }

    /// 把 §7.6 的「Chunk Start Time」构造为带原始值与换算依据的时间戳。
    pub fn start_timestamp(&self) -> ParsedTimestamp {
        ParsedTimestamp {
            raw: Some(self.start_nanos.to_string()),
            raw_unit: RawUnit::Nanosecond,
            normalized: Some(Box::new(Timestamp::from_raw(
                self.start_nanos as i64,
                RawUnit::Nanosecond,
                ClockDomainId::host_wall_clock(),
                TimeScale::UnixTime,
            ))),
            precision: Some(Duration::from_nanos(1)),
            clock_domain: Some(ClockDomainId::host_wall_clock()),
            monotonic_nanos: None,
            conversion_note: Some(
                "JFR chunk header @32 u64 (big-endian) = epoch nanoseconds; layout verified \
                 against JDK 21 `jdk.jfr.internal.consumer.ChunkHeader` and cross-calibrated \
                 with `jfr summary` on GD-001"
                    .to_string(),
            ),
        }
    }
}

/// 扫描阶段的非致命发现：必须写进报告，不得当作「文件只有一个 chunk」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkIssue {
    /// 问题所在的文件绝对偏移。
    pub at: usize,
    /// 问题类别。
    pub kind: ChunkIssueKind,
    /// 人读结论（含实测数值，便于报告直接引用）。
    pub detail: String,
}

/// 恢复视图扫描发现的问题类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkIssueKind {
    /// 声明 size 与下一个魔数位置不一致（长度字段被改写或存在垃圾尾巴）。
    SizeMismatch,
    /// 尾部字节里又出现魔数 ⇒ 上一个 chunk 的 size 说谎。
    UnexpectedMagic,
    /// chunk 内部出现的**头快照**：JVM 每次 flush 会在事件平铺流里追加一条
    /// `size = 27 + 68` 的 in-stream checkpoint 记录（typeId=1），其后 68 字节是
    /// 当时的 chunk 头副本。它是**正常形态**，不是损坏：size 前缀保证按 size
    /// 前进的解析器天然跳过（GD-001 实测 30 条，见 POC-03 报告 §10）。
    HeaderSnapshot,
    /// 头解析失败，扫描停止。
    HeaderUnreadable,
    /// `metadataPosition == 0`：该 chunk 无 metadata，无法解事件。
    NoMetadata,
}

impl ChunkIssueKind {
    /// 信息性上报：参考实现（JDK）读同一字节会得到同样结论，不构成解析缺陷或损坏。
    pub fn is_informational(&self) -> bool {
        matches!(self, ChunkIssueKind::HeaderSnapshot)
    }
}

/// 收集 `[from, to)` 内的全部**像 chunk 头**的魔数位置（magic + 可信 major）。
fn collect_magics(bytes: &[u8], from: usize, to: usize) -> Vec<usize> {
    let limit = to.min(bytes.len());
    let mut out = Vec::new();
    let mut i = from;
    while i + 6 <= limit {
        if bytes[i..i + 4] == FILE_MAGIC
            && SUPPORTED_MAJOR.contains(&u16::from_be_bytes([bytes[i + 4], bytes[i + 5]]))
        {
            out.push(i);
        }
        i += 1;
    }
    out
}

/// 判定 `at` 处的魔数是否是 JVM 写的头快照：快照的 `chunkSize` 字段写的是
/// 「本快照自身的结束位置」（GD-001 实测 30/30 成立：`field == pos + 68`），
/// 而非「本 chunk 的相对长度」。两种读法都接受，因为跨 chunk 时快照究竟是
/// 以绝对还是相对位置记账尚无实测样本，返回命中的形态供报告引用。
pub fn snapshot_form(bytes: &[u8], at: usize, chunk_start: usize) -> Option<&'static str> {
    if at + OFF_CHUNK_SIZE + 8 > bytes.len() || at < chunk_start {
        return None;
    }
    let field = BE::read_u64(&bytes[at + OFF_CHUNK_SIZE..at + OFF_CHUNK_SIZE + 8]);
    if field == at as u64 + CHUNK_HEADER_BYTES as u64 {
        Some("绝对位置")
    } else if field == (at - chunk_start) as u64 + CHUNK_HEADER_BYTES as u64 {
        Some("chunk 内相对位置")
    } else {
        None
    }
}

/// 从 `from` 起搜索下一个 `FLR\0`（chunk 起点在实测中总是 8 对齐，但这里不强求）。
pub fn find_next_magic(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4] == FILE_MAGIC {
            // 二次确认：紧随其后的 major 必须是 1 或 2
            if i + 6 <= bytes.len()
                && SUPPORTED_MAJOR.contains(&u16::from_be_bytes([bytes[i + 4], bytes[i + 5]]))
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// **恢复视图**的多 chunk 扫描（POC-03 实装，供 `native::decode` 使用）。
///
/// 策略：按声明 size 前进；同时**独立地**搜索后续魔数，用两条路径交叉核对，
/// 从而能如实报告损坏文件的真实结构（外部工具不会给这个结论）。
///
/// 参考实现对照：`ChunkHeader.nextHeader()` 只按 `absoluteChunkEnd = start +
/// chunkSize` 跳到下一个 chunk，**从不扫描 chunk 内部的魔数**；因此内部出现魔
/// 数本身不构成异常，必须先用 [`snapshot_form`] 区分「flush 头快照」与「真损坏」。
///
/// 与 [`scan_chunks`]（严格视图）的分工见模块文档：本函数会在 size 说谎时按魔数
/// 重建边界并记 [`ChunkIssueKind::SizeMismatch`]，严格视图则停止并报错。
pub fn scan_chunks_recovering(bytes: &[u8]) -> Result<(Vec<ChunkHeader>, Vec<ChunkIssue>), Error> {
    let mut headers = Vec::new();
    let mut issues = Vec::new();
    if bytes.is_empty() {
        return Err(Error::Empty);
    }
    let mut pos = 0usize;
    let mut index = 0usize;
    while pos < bytes.len() {
        let h = match ChunkHeader::parse(bytes, pos, index) {
            Ok(h) => h,
            Err(e) => {
                if headers.is_empty() {
                    return Err(e);
                }
                issues.push(ChunkIssue {
                    at: pos,
                    kind: ChunkIssueKind::HeaderUnreadable,
                    detail: e.to_string(),
                });
                break;
            }
        };
        let declared = h.saturating_abs(h.chunk_size);
        if h.chunk_size < CHUNK_HEADER_BYTES as u64 {
            // size 说谎（或被清零）：退化为「按下一个魔数找边界」
            let next = find_next_magic(bytes, h.absolute_start + CHUNK_HEADER_BYTES);
            let at_magic = next.map_or_else(|| "EOF".to_string(), |n| n.to_string());
            issues.push(ChunkIssue {
                at: h.absolute_start,
                kind: ChunkIssueKind::SizeMismatch,
                detail: format!(
                    "声明 chunkSize={} 小于头长度，按魔数重建边界 → {at_magic}",
                    h.chunk_size
                ),
            });
            let end = next.unwrap_or(bytes.len());
            headers.push(ChunkHeader {
                chunk_size: (end - h.absolute_start) as u64,
                ..h
            });
            if next.is_none() {
                break;
            }
            pos = end;
            index += 1;
            continue;
        }
        // 声明 size 是否自洽：不得越过文件尾
        let size_ok = declared <= bytes.len();
        let mut end = declared;
        if size_ok {
            // size 自洽时以声明为准（JDK 对 finished chunk 即如此）。
            // 区间内出现魔数分两类：JVM flush 写的头快照（正常，只计数说明），
            // 以及既不是快照、又没落在声明边界上的魔数（真异常，必须报）。
            let inside = collect_magics(bytes, h.absolute_start + CHUNK_HEADER_BYTES, declared);
            let mut snapshots = 0usize;
            let mut first_snapshot: Option<usize> = None;
            let mut last_snapshot = 0usize;
            let mut form = "";
            let mut identical_tail = false;
            let mut real_magic = None;
            for m in &inside {
                match snapshot_form(bytes, *m, h.absolute_start) {
                    Some(f) => {
                        snapshots += 1;
                        if first_snapshot.is_none() {
                            first_snapshot = Some(*m);
                        }
                        last_snapshot = *m;
                        form = f;
                        identical_tail |= bytes[*m..*m + CHUNK_HEADER_BYTES]
                            == bytes[h.absolute_start..h.absolute_start + CHUNK_HEADER_BYTES];
                    }
                    None => {
                        if real_magic.is_none() {
                            real_magic = Some(*m);
                        }
                    }
                }
            }
            if snapshots > 0 {
                issues.push(ChunkIssue {
                    at: first_snapshot.unwrap_or(h.absolute_start),
                    kind: ChunkIssueKind::HeaderSnapshot,
                    detail: format!(
                        "区间 [{:#x},{:#x}) 内 {snapshots} 份 chunk 头快照（首份 {first_snapshot:#?}、\
                         末份 {last_snapshot}，{form}形态，随 flush 追加在 in-stream checkpoint 记录里）；\
                         有与 chunk 头逐字节相同的快照={identical_tail}（GD-001 实测同一形态，非损坏）",
                        h.absolute_start + CHUNK_HEADER_BYTES,
                        declared
                    ),
                });
            }
            if let Some(next) = real_magic {
                if next != declared {
                    issues.push(ChunkIssue {
                        at: h.absolute_start,
                        kind: ChunkIssueKind::UnexpectedMagic,
                        detail: format!(
                            "声明 chunk 尾 {declared}，但非快照形态的魔数出现在 {next}"
                        ),
                    });
                }
            }
            // 边界上的真实下一 chunk 头（合法多 chunk）单独说明，便于 §6.3 结论核对。
            if declared < bytes.len()
                && declared + 4 <= bytes.len()
                && bytes[declared..declared + 4] != FILE_MAGIC
            {
                issues.push(ChunkIssue {
                    at: h.absolute_start,
                    kind: ChunkIssueKind::UnexpectedMagic,
                    detail: format!(
                        "声明 chunk 尾 {declared} 处没有魔数，后续 {:?} 字节无法归位",
                        bytes.len() - declared
                    ),
                });
            }
        } else {
            // 越过文件尾：要么是真截断（无后续魔数），要么 size 被改大。
            match find_next_magic(bytes, h.absolute_start + CHUNK_HEADER_BYTES) {
                Some(next) if next > h.absolute_start => {
                    issues.push(ChunkIssue {
                        at: h.absolute_start,
                        kind: ChunkIssueKind::SizeMismatch,
                        detail: format!(
                            "声明 chunk 尾 {declared} 越过文件尾 {}，按魔数重建边界 → {next}",
                            bytes.len()
                        ),
                    });
                    end = next;
                }
                _ => {
                    issues.push(ChunkIssue {
                        at: h.absolute_start,
                        kind: ChunkIssueKind::SizeMismatch,
                        detail: format!(
                            "chunk 声明 size={} 越过文件尾 {}，按 EOF 截断处理",
                            h.chunk_size,
                            bytes.len()
                        ),
                    });
                    end = bytes.len();
                }
            }
        }
        if h.absolute_md(bytes.len()).is_none() {
            issues.push(ChunkIssue {
                at: h.absolute_start,
                kind: ChunkIssueKind::NoMetadata,
                detail: format!("metadataPosition={}", h.metadata_offset),
            });
        }
        headers.push(if end == declared {
            h
        } else {
            ChunkHeader {
                chunk_size: (end - h.absolute_start) as u64,
                ..h
            }
        });
        if end <= pos {
            break; // 防止 size=0 造成死循环
        }
        pos = end;
        index += 1;
    }
    Ok((headers, issues))
}

/// 一个已定位的 chunk（严格视图）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// 在文件中的字节偏移
    pub offset: u64,
    /// 序号（0 起，§7.3「支持逐 Chunk 处理」）
    pub index: u64,
    /// 头字段
    pub header: ChunkHeader,
    /// 声明的结束偏移（`offset + chunk_size`）
    pub declared_end: u64,
    /// 是否被文件实际长度截断
    pub truncated: bool,
}

impl Chunk {
    /// 该 chunk 覆盖的字节区间（用于 §7.3 的截断定位）。
    pub fn byte_range(&self) -> Option<U64Range> {
        U64Range::new(
            self.offset,
            self.offset.saturating_add(self.header.chunk_size),
        )
        .ok()
    }
}

/// 朴素扫 magic 的结果，仅用于证明「扫 magic 不可靠」。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MagicScan {
    /// `FLR\0` 出现次数
    pub magic_hits: usize,
    /// 其中带 `00 02 00 01` 版本尾缀的「像 chunk 头」的位置数
    pub plausible_hits: usize,
}

/// 扫描全部 magic 出现位置（**不用于切 chunk**，只为 §7.3 的假阳性提供可断言证据）。
pub fn scan_magic(bytes: &[u8]) -> MagicScan {
    let mut out = MagicScan::default();
    if bytes.len() < 4 {
        return out;
    }
    for index in 0..=bytes.len() - 4 {
        if bytes[index..index + 4] != JFR_MAGIC {
            continue;
        }
        out.magic_hits += 1;
        if index + 8 <= bytes.len() && bytes[index + 4..index + 8] == [0x00, 0x02, 0x00, 0x01] {
            out.plausible_hits += 1;
        }
    }
    out
}

/// chunk 扫描结果（§7.3 八条 MUST 里「识别边界 / 校验长度 / 检查截断损坏」的落点）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChunkScan {
    /// 按文件顺序链式推进得到的 chunk
    pub chunks: Vec<Chunk>,
    /// 扫描过程中发现的问题
    pub issues: Vec<ParseIssue>,
    /// 朴素扫 magic 得到的多余个数（`magic_hits - chunks.len()`，下界 0）
    pub spurious_magic_count: usize,
    /// 朴素扫 magic 的原始命中数
    pub magic_hits: usize,
    /// 多余命中里被确认为 **JVM flush 头快照** 的个数（POC-03 结论，GD-001 = 30）
    pub snapshot_count: usize,
    /// 是否走查到文件末尾（`false` = 有尾部数据未被任何 chunk 覆盖）
    pub reached_end: bool,
}

impl ChunkScan {
    /// 是否存在截断。
    pub fn has_truncation(&self) -> bool {
        self.chunks.iter().any(|chunk| chunk.truncated) || !self.reached_end
    }

    /// 多余命中是否**全部**是头快照（快照率 = 1.0 说明「伪 magic」这一称呼本身不准确）。
    pub fn all_spurious_are_snapshots(&self) -> bool {
        self.spurious_magic_count > 0 && self.snapshot_count == self.spurious_magic_count
    }

    /// 格式版本（取第一个 chunk；多 chunk 混合版本时由 [`ChunkScan::version_mixed`] 报告）。
    pub fn format_version(&self) -> Option<FormatVersion> {
        self.chunks
            .first()
            .map(|chunk| chunk.header.format_version())
    }

    /// 是否存在 chunk 间版本不一致（§7.3「处理 Chunk 间引用」的前置检查）。
    pub fn version_mixed(&self) -> bool {
        let mut versions: Vec<String> = self
            .chunks
            .iter()
            .map(|chunk| chunk.header.format_version().raw)
            .collect();
        versions.sort();
        versions.dedup();
        versions.len() > 1
    }
}

/// §7.3 的 chunk 边界识别（**严格视图**）：靠 @8 声明大小链式推进，不扫 magic。
///
/// 每一步的判据与降级：
///
/// 1. 当前位置无 magic → 若已到文件末尾则正常结束，否则报
///    [`jfr_issue::CHUNK_HEADER_INVALID`] 并停止（继续推进只会产生垃圾 chunk）。
/// 2. 头长度不足（文件在头中间结束）→ [`issue_codes::FILE_TRUNCATED`]，`reached_end = false`。
/// 3. 声明大小为 0 或小于头长 → [`jfr_issue::CHUNK_SIZE_OUT_OF_RANGE`] 并停止；
///    严格视图绝不退化成「按 magic 猜下一个」（恢复视图 [`scan_chunks_recovering`] 会，
///    并显式记录它重建了边界）。
/// 4. 声明大小越过文件末尾 → 记为 `truncated` chunk（仍保留，因为头里的时间范围有效），
///    并报 [`jfr_issue::CHUNK_TRUNCATED`]。
/// 5. 时间字段不可信 → [`jfr_issue::CHUNK_TIME_IMPLAUSIBLE`]，chunk 仍保留但降级。
/// 6. 头之外的数据区出现 magic → 先用 [`snapshot_form`] 分类：确认为 JVM flush 头快照的
///    计入 [`ChunkScan::snapshot_count`] 并出 [`jfr_issue::CHUNK_HEADER_SNAPSHOT`]，
///    其余只计入 [`ChunkScan::spurious_magic_count`]。两类都不得当作 chunk 边界。
pub fn scan_chunks(bytes: &[u8]) -> ChunkScan {
    let mut out = ChunkScan {
        chunks: Vec::new(),
        issues: Vec::new(),
        spurious_magic_count: 0,
        magic_hits: 0,
        snapshot_count: 0,
        reached_end: false,
    };
    let file_len = bytes.len();
    let naive = scan_magic(bytes);
    out.magic_hits = naive.magic_hits;
    if file_len == 0 {
        out.reached_end = true;
        return out;
    }
    let mut offset = 0usize;
    let mut index = 0u64;
    loop {
        if offset == file_len {
            out.reached_end = true;
            break;
        }
        if offset > file_len {
            out.reached_end = false;
            break;
        }
        if bytes[offset..std::cmp::min(offset + 4, file_len)] != JFR_MAGIC {
            out.issues.push(ParseIssue::error(
                jfr_issue::CHUNK_HEADER_INVALID,
                format!(
                    "偏移 {offset} 处不是 chunk 起点（缺少 FLR magic），已停止链式推进；\
                     继续按 magic 搜索会产生假阳性 chunk"
                ),
            ));
            out.reached_end = false;
            break;
        }
        // 严格视图不能因主版本不认识就丢 chunk：§6.2 要求「可解析但标风险」，
        // 版本判定归 `format_version()` / 描述符矩阵，不归头读取。
        let Ok(header) = ChunkHeader::probe(bytes, offset, index as usize) else {
            out.issues.push(ParseIssue::error(
                issue_codes::FILE_TRUNCATED,
                format!(
                    "偏移 {offset} 处的 chunk 头不完整：需要 {CHUNK_HEADER_BYTES} 字节，剩余 {}",
                    file_len - offset
                ),
            ));
            out.reached_end = false;
            break;
        };
        if !header.size_is_usable() {
            out.issues.push(ParseIssue::error(
                jfr_issue::CHUNK_SIZE_OUT_OF_RANGE,
                format!(
                    "偏移 {offset} 处的 chunk 声明大小 {} 不可用（至少需 {CHUNK_HEADER_BYTES} 字节），\
                     无法确定下一个 chunk 边界",
                    header.chunk_size
                ),
            ));
            out.reached_end = false;
            break;
        }
        // 饱和加：`chunk_size` 是从文件里读的 u64，极大值（fuzz 造出的 `u64::MAX`）
        // 在这里直接 `+` 会在 u64 上溢出 panic；饱和后仍然 > `file_len`，
        // 下一行的 `truncated` 判定与 [`ChunkHeader::saturating_abs`] 同口径。
        let declared_end = (offset as u64).saturating_add(header.chunk_size);
        let truncated = declared_end > file_len as u64;
        if !header.start_time_is_plausible() {
            out.issues.push(ParseIssue::warning(
                jfr_issue::CHUNK_TIME_IMPLAUSIBLE,
                format!(
                    "chunk #{index} 的起始时间 {} 不在可信区间，时间范围降级为不可信",
                    header.start_nanos
                ),
            ));
        }
        // 本 chunk 区间内的 magic 命中分类（快照 / 其它），用于解释 spurious 的成因
        let inside_end = (declared_end as usize).min(file_len);
        let inside = collect_magics(bytes, offset + CHUNK_HEADER_BYTES, inside_end);
        let snaps = inside
            .iter()
            .filter(|m| snapshot_form(bytes, **m, offset).is_some())
            .count();
        out.snapshot_count += snaps;
        out.chunks.push(Chunk {
            offset: offset as u64,
            index,
            header,
            declared_end,
            truncated,
        });
        if truncated {
            out.issues.push(ParseIssue::error(
                jfr_issue::CHUNK_TRUNCATED,
                format!(
                    "chunk #{index} 声明至 {declared_end} 字节，但文件仅 {file_len} 字节，\
                     缺失 {} 字节",
                    declared_end - file_len as u64
                ),
            ));
            out.reached_end = false;
            break;
        }
        if header.major > KNOWN_MAJOR {
            out.issues.push(ParseIssue::warning(
                jfr_issue::CHUNK_HEADER_INVALID,
                format!(
                    "chunk #{index} 的主版本 {} 超出已实测校准的 {KNOWN_MAJOR}.x，\
                     头布局按实测样本推定，后续字段可信度下降",
                    header.major
                ),
            ));
        }
        offset = declared_end as usize;
        index += 1;
    }
    let chained = out.chunks.len();
    out.spurious_magic_count = naive.magic_hits.saturating_sub(chained);
    if out.snapshot_count > 0 {
        out.issues.push(ParseIssue::info(
            jfr_issue::CHUNK_HEADER_SNAPSHOT,
            format!(
                "数据区里有 {} 处 FLR 命中被确认为 **JVM flush 写的 chunk 头快照**\
                 （快照自带 chunkSize == 自身结束位置，紧跟 in-stream checkpoint 记录）；\
                 它们是正常形态而非损坏，但也**不得**当作 chunk 边界（POC-03 实测结论）",
                out.snapshot_count
            ),
        ));
    }
    if out.spurious_magic_count > 0 {
        out.issues.push(ParseIssue::info(
            jfr_issue::SPURIOUS_CHUNK_MAGIC,
            format!(
                "朴素扫 magic 命中 {} 处，链式推进仅确认 {chained} 个 chunk；\
                 其余 {} 处不是 chunk 边界（其中 {} 处已确认为 flush 头快照，其余为数据巧合），\
                 按 §7.3 一律不得用于切块",
                naive.magic_hits, out.spurious_magic_count, out.snapshot_count
            ),
        ));
    }
    out
}

#[cfg(test)]
mod header_tests {
    use super::*;

    /// 手工拼一个合法 chunk 头（golden 层的字节级期望基元）。
    fn header_bytes(major: u16, minor: u16, chunk_size: u64, cp: u64, md: u64) -> Vec<u8> {
        let mut v = vec![b'F', b'L', b'R', 0];
        v.extend_from_slice(&major.to_be_bytes());
        v.extend_from_slice(&minor.to_be_bytes());
        v.extend_from_slice(&chunk_size.to_be_bytes());
        v.extend_from_slice(&cp.to_be_bytes());
        v.extend_from_slice(&md.to_be_bytes());
        v.extend_from_slice(&1_700_000_000_000_000_000u64.to_be_bytes()); // startNanos
        v.extend_from_slice(&1_000_000_000u64.to_be_bytes()); // durationNanos
        v.extend_from_slice(&277_916_667u64.to_be_bytes()); // startTicks
        v.extend_from_slice(&1_000_000_000u64.to_be_bytes()); // ticksPerSecond
                                                              // 64..68：byte 64 = fileState（0 = 已写完），byte 67 = flagByte
        v.extend_from_slice(&[0u8, 0, 0, 0]);
        debug_assert_eq!(v.len(), CHUNK_HEADER_BYTES);
        v
    }

    #[test]
    fn parses_all_header_fields_big_endian() {
        let mut buf = header_bytes(2, 1, 68, 60, 40);
        buf.extend_from_slice(&[0u8; 128]);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert_eq!((h.major, h.minor), (2, 1));
        assert_eq!(h.chunk_size, 68);
        assert_eq!(h.constant_pool_offset, 60);
        assert_eq!(h.metadata_offset, 40);
        assert_eq!(h.start_nanos, 1_700_000_000_000_000_000);
        assert_eq!(h.duration_nanos, 1_000_000_000);
        assert_eq!(h.start_ticks, 277_916_667);
        assert_eq!(h.ticks_per_second, 1_000_000_000);
        assert_eq!(h.file_state, 0);
        assert!(h.is_finished());
        assert!(!h.is_final_chunk());
        assert!(!h.truncated);
    }

    #[test]
    fn rejects_bad_magic_and_unsupported_version() {
        let mut bad = header_bytes(2, 1, 68, 60, 40);
        bad[1] = b'X';
        assert_eq!(
            ChunkHeader::parse(&bad, 0, 0).unwrap_err(),
            Error::BadMagic {
                at: 0,
                got: [b'F', b'X', b'R', 0]
            }
        );
        let v3 = header_bytes(3, 0, 68, 60, 40);
        assert_eq!(
            ChunkHeader::parse(&v3, 0, 0).unwrap_err(),
            Error::UnsupportedVersion { major: 3, minor: 0 }
        );
        // JDK 21 消费端接受 1.x（旧格式）
        let v1 = header_bytes(1, 0, 68, 60, 40);
        assert_eq!(ChunkHeader::parse(&v1, 0, 0).unwrap().major, 1);
    }

    #[test]
    fn short_buffer_is_not_chunk_data() {
        let buf = [b'F', b'L', b'R', 0, 2, 1];
        assert_eq!(
            ChunkHeader::parse(&buf, 0, 0).unwrap_err(),
            Error::NoChunkData
        );
    }

    #[test]
    fn file_state_is_byte_64_not_the_whole_word() {
        // GD-001 实测 64..67 = 00 00 00 01：按 int32 读会得 1 并误判为未完成
        let mut buf = header_bytes(2, 0, 68, 60, 40);
        buf[FLAG_BYTE_POSITION] = 1;
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert_eq!(h.file_state, 0);
        assert!(h.is_finished(), "finished 只看 byte 64");
        assert!(!h.is_final_chunk(), "bit1 未置");
        // 255 = UPDATING_CHUNK_HEADER（在线更新中），不是 finished
        let mut live = header_bytes(2, 0, 68, 60, 40);
        live[OFF_FILE_STATE] = UPDATING_CHUNK_HEADER;
        let h = ChunkHeader::parse(&live, 0, 0).unwrap();
        assert!(!h.is_finished());
        assert!(h.is_updating());
    }

    #[test]
    fn final_chunk_flag_is_read_from_byte_67() {
        let mut buf = header_bytes(2, 0, 68, 60, 40);
        buf[FLAG_BYTE_POSITION] = MASK_FINAL_CHUNK;
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert!(h.is_final_chunk());
        assert_eq!(h.flag_byte, 2);
    }

    #[test]
    fn oversized_chunk_is_marked_truncated() {
        let buf = header_bytes(2, 0, 10_000, 60, 40);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert!(h.truncated);
        assert_eq!(h.absolute_end(buf.len()), buf.len());
    }

    #[test]
    fn zero_metadata_position_yields_none() {
        let mut buf = header_bytes(2, 0, 200, 150, 0);
        buf.resize(200, 0);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert_eq!(h.absolute_md(buf.len()), None);
        assert_eq!(h.absolute_cp(buf.len()), Some(150));
    }

    #[test]
    fn recovering_walk_visits_both_chunks_of_a_legal_multi_chunk_file() {
        // 合法两 chunk：chunk0 声明 size=100（68 头 + 32 数据），下一个魔数恰在 100
        let mut buf = header_bytes(2, 0, 100, 90, 68);
        buf.resize(100, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 68, 60, 0)[..]);
        assert_eq!(buf.len(), 168);
        let (hs, issues) = scan_chunks_recovering(&buf).unwrap();
        assert_eq!(hs.len(), 2, "两个 chunk 都得被看见");
        assert_eq!(hs[1].index, 1);
        assert_eq!(hs[1].absolute_start, 100);
        assert_eq!(
            issues.iter().map(|i| i.at).collect::<Vec<_>>(),
            vec![100],
            "只有 chunk1 缺 metadata；chunk0 结构自洽不得误报"
        );
        assert_eq!(issues[0].kind, ChunkIssueKind::NoMetadata);
    }

    #[test]
    fn recovering_walk_reports_lie_about_size() {
        // 头声明 size=200 但文件只有 136 字节，第二个魔数在 68：size 说谎
        let mut buf = header_bytes(2, 0, 200, 150, 80);
        buf.extend_from_slice(&header_bytes(2, 0, 68, 60, 0)[..]);
        assert_eq!(buf.len(), 136);
        let (hs, issues) = scan_chunks_recovering(&buf).unwrap();
        assert_eq!(hs.len(), 2);
        assert_eq!(hs[0].chunk_size, 68, "应以魔数位置重建边界");
        assert!(hs[0].truncated, "说谎的原始声明必须保留为证据");
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::SizeMismatch && i.at == 0));
    }

    #[test]
    fn recovering_walk_clamps_truncated_tail_to_eof() {
        let mut buf = header_bytes(2, 0, 4096, 150, 80);
        buf.resize(300, 0); // 写入中断
        let (hs, issues) = scan_chunks_recovering(&buf).unwrap();
        assert_eq!(hs.len(), 1);
        assert_eq!(hs[0].chunk_size, 300, "边界应钳到 EOF");
        assert!(hs[0].truncated);
        assert!(issues.iter().any(|i| i.detail.contains("按 EOF 截断处理")));
    }

    #[test]
    fn recovering_walk_does_not_loop_forever_on_zero_size() {
        let buf = header_bytes(2, 0, 0, 0, 0);
        let (hs, issues) = scan_chunks_recovering(&buf).unwrap();
        assert_eq!(hs.len(), 1);
        assert_eq!(hs[0].chunk_size, CHUNK_HEADER_BYTES as u64);
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::SizeMismatch));
    }

    #[test]
    fn recovering_walk_rejects_empty_file() {
        assert_eq!(scan_chunks_recovering(&[]).unwrap_err(), Error::Empty);
    }

    #[test]
    fn magic_search_requires_plausible_version() {
        // 64 起是一个魔数，但 major=9 不合理 ⇒ 不算 chunk 起点
        let mut buf = vec![0u8; 64];
        buf.extend_from_slice(&[b'F', b'L', b'R', 0, 0, 9]);
        assert_eq!(find_next_magic(&buf, 0), None);
        buf[69] = 2; // major = 0x0002
        assert_eq!(find_next_magic(&buf, 64), Some(64));
    }

    #[test]
    fn flush_header_snapshot_is_informational_not_corruption() {
        // GD-001 / 新鲜录制实测形态：chunk 内部有 JVM flush 追加的头快照，
        // 快照自身的 chunkSize 字段写的是「自己的结束位置」（200 + 68 = 268）。
        // 必须归为信息，不得报「size 说谎」。
        let mut buf = header_bytes(2, 0, 300, 150, 80);
        buf.resize(200, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 268, 173, 80));
        buf.resize(300, 0);
        let (_, issues) = scan_chunks_recovering(&buf).unwrap();
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::HeaderSnapshot));
        assert!(!issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::UnexpectedMagic));
    }

    #[test]
    fn non_snapshot_magic_inside_chunk_still_flags_unexpected() {
        // 反证：区间内的魔数不是快照形态（字段不等于自身结束位置）⇒ 必须报警。
        let mut buf = header_bytes(2, 0, 300, 150, 80);
        buf.resize(200, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 4096, 3000, 80));
        buf.resize(300, 0);
        let (_, issues) = scan_chunks_recovering(&buf).unwrap();
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::UnexpectedMagic));
        assert!(!issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::HeaderSnapshot));
    }

    #[test]
    fn strict_walk_classifies_spurious_magics_as_snapshots() {
        // 严格视图：快照只解释成因，边界仍按声明 size，chunk 数不受影响
        let mut buf = header_bytes(2, 0, 300, 150, 80);
        buf.resize(200, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 268, 173, 80));
        buf.resize(300, 0);
        let scan = scan_chunks(&buf);
        assert_eq!(scan.chunks.len(), 1, "快照不是第二个 chunk");
        assert_eq!(scan.snapshot_count, 1);
        assert_eq!(scan.spurious_magic_count, 1);
        assert!(scan.all_spurious_are_snapshots());
        assert!(scan
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_HEADER_SNAPSHOT));
    }
}
