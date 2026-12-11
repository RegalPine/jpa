//! 列式文件读取（JPA-07-005 §12.3 块级跳过与列裁剪、§8.3 块目录、§17.1 块校验）。
//!
//! ## 为什么不是 mmap
//!
//! §12.3 的意图是「读取不得把整个数据集载入内存」，而不是字面的零拷贝：
//! ADR-004 N6 已记录「内存映射读未验证……本 ADR **不为 mmap 背书**」（PoC 里因
//! 口径可比性问题换成了 `fs::read`），而 `memmap2::Mmap::map` 在 0.9 是 `unsafe`
//! 函数，本 crate 顶部是 `#![forbid(unsafe_code)]`，JPA-07-004 §1620 又禁止
//! 「为了便利引入不必要的 unsafe」。因此这里用**按块 `seek + read_exact`**：
//! 内存上界是单块大小，被跳过的块连读都不读——这正是 §12.3 要的可观测收益。
//!
//! ## 每块最多三次读
//!
//! 1. 块尾 20 字节（整块 CRC + 头区 CRC + 头区长度 + 自述长度 + 魔数）——判定块边界是否可信；
//! 2. 块头 + 统计区（`head_len` 由块尾给出，不猜）并**校头区 CRC**——跳过判定只花这点钱；
//! 3. 仅当本块**可能命中**才整块读入并校验负载 CRC。
//!
//! 第 2 步的头区校验是关键：跳过决策完全建立在统计区上，若只校整块 CRC（而跳过的
//! 块根本不读负载），统计区就是**无校验字节**，被改写后的故障是「悄悄地少几行」。
//!
//! 第 3 步的缺席就是 [`ScanOutcome::blocks_decoded`] 小于
//! [`ScanOutcome::blocks_total`] 的原因，两个计数在单测里被固定住。
//!
//! ## 跳过判定的方向
//!
//! [`BlockColumnStat::may_match`] 只能回答「可能命中」，跳过取它的**否定**。
//! 反过来写就变成了「统计里没有 ⇒ 数据里也没有」，会静默丢行——本层最危险的
//! 错误类型。因此缺统计、类型不可比、文本统计被截断三种情况一律解码后逐行判定。
//!
//! ## NULL 与「键缺席」同义
//!
//! [`EntityRow`] 是列名到值的映射，某列缺席在 SQL 层就是 NULL。因此 [`decode_rows`]
//! 不把 `FieldValue::Null` 写回 map（否则写读不无损：原本没有的键读回来多了），
//! 而 [`row_matches`] 对缺席列只满足 `IsNull`——按 SQL 三值逻辑，其余算子对 NULL
//! 是未知，不命中。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use byteorder::{LittleEndian, ReadBytesExt};

use crate::columnar::schema::{ColumnKind, ColumnSchema, ColumnSpec};
use crate::columnar::writer::{decompress, read_field_value, read_stat, BlockColumnStat};
use crate::columnar::{
    BLOCK_MAGIC, BLOCK_TAIL_BYTES, DIR_ENTRY_BYTES, FOOTER_MAGIC, FOOTER_TAIL_BYTES,
    FORMAT_VERSION, HEADER_MAGIC,
};
use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::hash::crc32_of;
use crate::layout::WorkspaceLayout;
use crate::metadata::{EntityRow, FieldValue};
use crate::traits::{BlockSummary, ColumnFilter, FilterOp};

/// 头区（块头 + 统计区）字节上限。
///
/// 统计区大小由「列数 × 每列固定开销 + 截断后的 min/max」决定，`STATS_TEXT_LIMIT`
/// 已经把文本统计钉在 128 字节，因此几十列的文件也只用掉几 KiB。块尾自述的
/// `head_len` 是外部输入，必须封顶后再 `read_exact`，否则一个翻转的 u32 就能吞掉内存。
const MAX_HEAD_BYTES: usize = 1 << 20;

/// 文件头字节上限（列声明是短串，1 MiB 已经荒谬地宽）。
const MAX_HEADER_BYTES: u64 = 1 << 20;

/// 标识符长度上限：列名 / schema 标识都是短串，超出即格式错误。
const MAX_IDENT_BYTES: usize = 4096;

/// 一次扫描的产出与开销计数。
#[derive(Debug, Clone)]
pub struct ScanOutcome {
    /// 命中行（已按 `projection` 裁剪列）
    pub rows: Vec<EntityRow>,
    /// 文件自身声明的记录数（与清单对账用，**不是**过滤后的行数）
    pub record_count: u64,
    /// 文件总块数
    pub blocks_total: u32,
    /// 实际读入负载的块数（`< blocks_total` 说明块级跳过生效）
    pub blocks_decoded: u32,
    /// 文件内记录的 schema
    pub schema: ColumnSchema,
}

/// 目录项（§8.3 块索引）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirEntry {
    /// 块相对文件开头的字节偏移
    offset: u64,
    /// 块总字节（含块尾 [`BLOCK_TAIL_BYTES`]）
    length: u32,
    /// 块行数
    rows: u32,
    /// 块体 CRC32
    crc32: u32,
}

/// 已打开并完成结构校验的列式文件。
///
/// 构造即完成「尾部 CRC + 块边界连续 + 记录数合计 + 每块头区 CRC 与自述长度」
/// 四项结构校验（每块都会 [`probe_block`]），因此后续按目录取块不需要再防御越界。
#[derive(Debug)]
pub struct OpenedFile {
    /// 绝对路径（扫描时重新打开，不把句柄塞进结构体）
    path: PathBuf,
    /// 文件头声明的 schema
    pub schema: ColumnSchema,
    /// 尾部声明的记录数
    pub record_count: u64,
    /// 目录项
    entries: Vec<DirEntry>,
    /// 块摘要（含统计，供 `inspect` 与跳过判定）
    pub blocks: Vec<BlockSummary>,
}

/// 块内一列的元信息。
#[derive(Debug, Clone)]
struct ColumnMeta {
    /// 统计
    stat: BlockColumnStat,
    /// 未压缩字节
    raw_len: u64,
    /// 盘上字节
    stored_len: u64,
    /// **盘上**负载的 CRC32（压缩后的字节，不是解压后）
    crc: u32,
    /// 压缩标签
    tag: u8,
}

/// 解析后的块头。
#[derive(Debug)]
struct ParsedBlock {
    /// 行数
    rows: u32,
    /// 各列元信息
    columns: Vec<ColumnMeta>,
    /// 负载区起点（相对块开头）
    payload_start: usize,
    /// 未压缩总字节
    raw_bytes: u64,
}

/// 块尾自述的字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockTail {
    /// 头区 CRC32（= 整块 CRC 覆盖范围的前 `head_len` 字节）
    head_crc: u32,
    /// 头区字节数
    head_len: usize,
    /// 块体字节数（不含块尾）
    body_len: usize,
}

/// 完整性类错误的统一出口。
fn corrupt(target: IntegrityTarget, message: String) -> crate::error::StorageError {
    StorageFailure::Integrity(target, message).into_storage("columnar.read")
}

/// `io::Error` → 存储错误。
///
/// 这里的按值传参是故意的：它要当 `map_err(io_err)` 的函数指针用，
/// 改成引用就得到处写 `|e| io_err(&e)`，反而把 30 处调用点弄脏。
#[allow(clippy::needless_pass_by_value)]
fn io_err(e: std::io::Error) -> crate::error::StorageError {
    StorageFailure::Io(format!("{e}")).into_storage("columnar.read")
}

/// 读 `offset..offset+len`。
///
/// 每次调用都会 `seek`，因此调用方不得假设句柄位置；这也让「只读块尾 20 字节」
/// 这种小范围读取成为可能，而不必先读前面所有内容。
fn read_range(file: &mut File, offset: u64, len: usize, label: &str) -> StorageResult<Vec<u8>> {
    let mut buffer = vec![0_u8; len];
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| StorageFailure::Io(format!("{label} 定位到 {offset} 失败: {e}")))?;
    file.read_exact(&mut buffer)
        .map_err(|e| StorageFailure::Io(format!("{label} 读取 {len} 字节失败: {e}")))?;
    Ok(buffer)
}

/// 打开工作区内的列式文件。
pub fn open_path(layout: &WorkspaceLayout, relative_path: &str) -> StorageResult<OpenedFile> {
    let path = layout.root().join(relative_path);
    open_at(&path, relative_path)
}

/// 打开列式文件做结构校验与摘要提取（§12.2 的 doctor 路径，不读负载）。
pub fn inspect_path(layout: &WorkspaceLayout, relative_path: &str) -> StorageResult<OpenedFile> {
    open_path(layout, relative_path)
}

/// 打开任意路径的列式文件（发布前的回读校验走这里，此时文件还在 `temp/`）。
pub fn open_at(path: &Path, label: &str) -> StorageResult<OpenedFile> {
    let mut file = open_handle(path, label)?;
    let size = file
        .metadata()
        .map_err(|e| StorageFailure::Io(format!("列式文件 {label} stat 失败: {e}")))?
        .len();
    if size < FOOTER_TAIL_BYTES as u64 {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 只有 {size} 字节，不足一个文件尾"),
        ));
    }
    let tail_start = (size as usize) - FOOTER_TAIL_BYTES;
    let tail = read_range(&mut file, tail_start as u64, FOOTER_TAIL_BYTES, label)?;
    if tail[20..24] != FOOTER_MAGIC {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 尾部魔数不符，文件被截断或改写"),
        ));
    }
    let mut cursor = std::io::Cursor::new(&tail);
    let record_count = cursor.read_u64::<LittleEndian>().map_err(io_err)?;
    let block_count = cursor.read_u32::<LittleEndian>().map_err(io_err)?;
    let dir_len = cursor.read_u32::<LittleEndian>().map_err(io_err)? as usize;
    let footer_crc = cursor.read_u32::<LittleEndian>().map_err(io_err)?;

    let dir_start = tail_start.checked_sub(dir_len).ok_or_else(|| {
        corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 目录长度 {dir_len} 超出文件体"),
        )
    })?;
    let directory = read_range(&mut file, dir_start as u64, dir_len, label)?;
    let mut crc_input = directory.clone();
    crc_input.extend_from_slice(&tail[0..16]);
    if crc32_of(&crc_input) != footer_crc {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 尾部目录校验失败"),
        ));
    }
    if dir_len % DIR_ENTRY_BYTES != 0 {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!("{label} 目录长度 {dir_len} 不是块索引项的整数倍"),
        ));
    }
    if dir_len / DIR_ENTRY_BYTES != block_count as usize {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!(
                "{label} 尾部记 {} 块，目录有 {} 项",
                block_count,
                dir_len / DIR_ENTRY_BYTES
            ),
        ));
    }
    let entries = read_entries(&directory, block_count as usize, label)?;
    validate_bounds(&entries, dir_start, record_count, label)?;
    let schema = read_header(&mut file, entries[0].offset, label)?;
    let blocks = probe_blocks(&mut file, &entries, &schema, label)?;
    Ok(OpenedFile {
        path: path.to_path_buf(),
        schema,
        record_count,
        entries,
        blocks,
    })
}

/// 发布前回读校验（ADR-004 D3 第 2 步）：写入端算出的块必须与盘上一致。
///
/// 与 [`open_at`] 的差别是这里**整块读入并校验负载 CRC**——发布点上的校验必须
/// 覆盖每一个字节，否则「写进去的坏块」就永久留在不可覆盖资产里。
pub fn verify_file(path: &Path, record_count: u64, blocks: &[BlockSummary]) -> StorageResult<()> {
    let label = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    let opened = open_at(path, &label)?;
    if opened.record_count != record_count {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!(
                "{label} 写入端记 {record_count} 行，文件尾记 {} 行",
                opened.record_count
            ),
        ));
    }
    if opened.entries.len() != blocks.len() {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!(
                "{label} 写入端记 {} 块，文件有 {} 块",
                blocks.len(),
                opened.entries.len()
            ),
        ));
    }
    for (written, entry) in blocks.iter().zip(opened.entries.iter()) {
        if written.record_count != u64::from(entry.rows) || written.crc32 != entry.crc32 {
            return Err(corrupt(
                IntegrityTarget::FileHash,
                format!(
                    "{label} 第 {} 块不符：写入 {} 行 crc={:08x}，盘上 {} 行 crc={:08x}",
                    written.index, written.record_count, written.crc32, entry.rows, entry.crc32
                ),
            ));
        }
    }
    let mut file = open_handle(&opened.path, &label)?;
    for (position, entry) in opened.entries.iter().enumerate() {
        let where_ = format!("{label} 第 {position} 块");
        let length = usize::try_from(entry.length)
            .map_err(|_| corrupt(IntegrityTarget::FileHash, format!("{where_} 长度越界")))?;
        let body = read_range(&mut file, entry.offset, length, &where_)?;
        check_trailer(&body, entry, &where_)?;
    }
    Ok(())
}

/// 按谓词与投影扫描一个 part。
pub fn scan_path(
    layout: &WorkspaceLayout,
    relative_path: &str,
    filters: &[ColumnFilter],
    projection: &[String],
) -> StorageResult<ScanOutcome> {
    let opened = open_path(layout, relative_path)?;
    let wanted = resolve_projection(&opened.schema, projection, relative_path)?;
    validate_filter_columns(&opened.schema, filters, relative_path)?;
    let mut file = open_handle(&opened.path, relative_path)?;

    let mut rows = Vec::new();
    let mut blocks_decoded = 0_u32;
    for (position, entry) in opened.entries.iter().enumerate() {
        let where_ = format!("{relative_path} 第 {position} 块");
        let parsed = probe_block(&mut file, entry, &opened.schema, position, &where_)?;
        if !block_may_match(&parsed, &opened.schema, filters) {
            // 整块不读负载：这就是 §12.3 的块级跳过
            continue;
        }
        blocks_decoded += 1;
        let length = usize::try_from(entry.length)
            .map_err(|_| corrupt(IntegrityTarget::FileHash, format!("{where_} 长度越界")))?;
        let body = read_range(&mut file, entry.offset, length, relative_path)?;
        check_trailer(&body, entry, &where_)?;
        for row in decode_rows(&opened.schema, &parsed, &body, &where_)? {
            if row_matches(&row, filters) {
                rows.push(project_row(&opened.schema, &row, &wanted));
            }
        }
    }
    Ok(ScanOutcome {
        rows,
        record_count: opened.record_count,
        blocks_total: opened.entries.len() as u32,
        blocks_decoded,
        schema: opened.schema.clone(),
    })
}

/// 打开句柄；文件不存在时给出可定位的错误而不是 IO 噪音。
fn open_handle(path: &Path, label: &str) -> StorageResult<File> {
    if !path.exists() {
        return Err(StorageFailure::NotFound(format!("列式文件 {label} 不存在"))
            .into_storage("columnar.read"));
    }
    File::open(path)
        .map_err(|e| StorageFailure::Io(format!("打开列式文件 {label} 失败: {e}")))
        .map_err(|e| e.into_storage("columnar.read"))
}

// --------------------------------------------------------------------------------------
// 结构解析
// --------------------------------------------------------------------------------------

/// 读目录项。
fn read_entries(directory: &[u8], count: usize, label: &str) -> StorageResult<Vec<DirEntry>> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = std::io::Cursor::new(directory);
    for index in 0..count {
        let offset = cursor.read_u64::<LittleEndian>().map_err(io_err)?;
        let length = cursor.read_u32::<LittleEndian>().map_err(io_err)?;
        let rows = cursor.read_u32::<LittleEndian>().map_err(io_err)?;
        let crc32 = cursor.read_u32::<LittleEndian>().map_err(io_err)?;
        // 块至少要能装下块尾；0 行的块说明目录被改写或写入端有 bug
        if length < BLOCK_TAIL_BYTES as u32 || rows == 0 {
            return Err(corrupt(
                IntegrityTarget::Schema,
                format!("{label} 第 {index} 块目录项非法（长度 {length}、行数 {rows}）"),
            ));
        }
        out.push(DirEntry {
            offset,
            length,
            rows,
            crc32,
        });
    }
    Ok(out)
}

/// 校验块边界连续、落在文件内，且行合计等于尾部记录数。
fn validate_bounds(
    entries: &[DirEntry],
    dir_start: usize,
    record_count: u64,
    label: &str,
) -> StorageResult<()> {
    if entries.is_empty() {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!("{label} 没有任何块，写入端不会产出空 part"),
        ));
    }
    let first = usize::try_from(entries[0].offset).map_err(|_| {
        corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 首块偏移 {} 非法", entries[0].offset),
        )
    })?;
    if first > dir_start {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 首块偏移 {first} 越过目录起点 {dir_start}"),
        ));
    }
    let mut expected = first;
    let mut total = 0_u64;
    for (index, entry) in entries.iter().enumerate() {
        let offset = usize::try_from(entry.offset).map_err(|_| {
            corrupt(
                IntegrityTarget::FileHash,
                format!("{label} 第 {index} 块偏移越界"),
            )
        })?;
        if offset != expected {
            return Err(corrupt(
                IntegrityTarget::FileHash,
                format!("{label} 第 {index} 块偏移 {offset} 与前一块末尾 {expected} 不连续",),
            ));
        }
        let length = usize::try_from(entry.length).map_err(|_| {
            corrupt(
                IntegrityTarget::FileHash,
                format!("{label} 第 {index} 块长度越界"),
            )
        })?;
        if offset + length > dir_start {
            return Err(corrupt(
                IntegrityTarget::FileHash,
                format!(
                    "{label} 第 {index} 块延伸到目录区（{} > {dir_start}）",
                    offset + length
                ),
            ));
        }
        expected = offset + length;
        total += u64::from(entry.rows);
    }
    if total != record_count {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!("{label} 目录合计 {total} 行，尾部记 {record_count} 行"),
        ));
    }
    Ok(())
}

/// 读文件头，还原带列名的 schema。
fn read_header(file: &mut File, header_len: u64, label: &str) -> StorageResult<ColumnSchema> {
    if header_len > MAX_HEADER_BYTES {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!("{label} 文件头声称占 {header_len} 字节，超过上限 {MAX_HEADER_BYTES}"),
        ));
    }
    let len = usize::try_from(header_len)
        .map_err(|_| corrupt(IntegrityTarget::Schema, format!("{label} 头部长度越界")))?;
    let head = read_range(file, 0, len, label)?;
    if head.len() < 6 || head[0..4] != HEADER_MAGIC {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{label} 文件头魔数不符"),
        ));
    }
    let mut reader = std::io::Cursor::new(&head);
    reader.set_position(4);
    let version = reader.read_u16::<LittleEndian>().map_err(io_err)?;
    if version != FORMAT_VERSION {
        return Err(
            StorageFailure::SchemaVersion(i64::from(version), i64::from(FORMAT_VERSION))
                .into_storage("columnar.read"),
        );
    }
    let schema_id = read_str(&mut reader, label)?;
    let table = read_str(&mut reader, label)?;
    let column_count = reader.read_u16::<LittleEndian>().map_err(io_err)?;
    let mut columns = Vec::with_capacity(usize::from(column_count));
    for _ in 0..column_count {
        let name = read_str(&mut reader, label)?;
        let tag = reader.read_u8().map_err(io_err)?;
        let kind = ColumnKind::from_tag(tag).ok_or_else(|| {
            corrupt(
                IntegrityTarget::Schema,
                format!("{label} 列 {name} 的类型标签 {tag} 未知"),
            )
        })?;
        let nullable = reader.read_u8().map_err(io_err)? != 0;
        columns.push(ColumnSpec::new(name, kind, nullable));
    }
    if columns.is_empty() {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!("{label} 文件头没有声明任何列"),
        ));
    }
    // 头部必须被列声明正好填满：填不满说明写入端与读取端对布局的理解已经分叉
    let consumed = usize::try_from(reader.position()).map_err(|_| {
        corrupt(
            IntegrityTarget::Schema,
            format!("{label} 头部长度超出本机 usize"),
        )
    })?;
    if consumed != head.len() {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!("{label} 文件头读了 {consumed} 字节，实际占 {}", head.len()),
        ));
    }
    Ok(ColumnSchema::new(schema_id, table, columns))
}

/// 读 `u32` 长度前缀字符串。
fn read_str<R: std::io::Read>(reader: &mut R, label: &str) -> StorageResult<String> {
    let len = reader.read_u32::<LittleEndian>().map_err(io_err)?;
    let size = usize::try_from(len).map_err(|_| {
        corrupt(
            IntegrityTarget::Schema,
            format!("{label} 标识符长度 {len} 超出本机 usize"),
        )
    })?;
    if size > MAX_IDENT_BYTES {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!("{label} 标识符长度 {size} 超过上限 {MAX_IDENT_BYTES}"),
        ));
    }
    let mut buffer = vec![0_u8; size];
    reader.read_exact(&mut buffer).map_err(io_err)?;
    String::from_utf8(buffer).map_err(|e| {
        corrupt(
            IntegrityTarget::Schema,
            format!("{label} 标识符不是 UTF-8: {e}"),
        )
    })
}

/// 解析并校验块尾 [`BLOCK_TAIL_BYTES`] 字节。
///
/// 块尾里的自述长度、头区长度与目录里的长度必须互相印证：只有三者都成立，
/// 后面的 `body[..body_len]`、`head[..head_len]` 切片才是安全的。这里**不算 CRC**
/// （调用方手上未必有完整块体），只保证后续读取不会越界。
fn parse_tail(tail: &[u8], entry: &DirEntry, where_: &str) -> StorageResult<BlockTail> {
    if tail.len() != BLOCK_TAIL_BYTES {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 尾部只有 {} 字节，装不下块尾", tail.len()),
        ));
    }
    if tail[BLOCK_TAIL_BYTES - 4..] != BLOCK_MAGIC {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 尾部魔数不符"),
        ));
    }
    let mut cursor = std::io::Cursor::new(tail);
    let block_crc = cursor.read_u32::<LittleEndian>().map_err(io_err)?;
    let head_crc = cursor.read_u32::<LittleEndian>().map_err(io_err)?;
    let head_len = cursor.read_u32::<LittleEndian>().map_err(io_err)? as usize;
    let body_len = cursor.read_u32::<LittleEndian>().map_err(io_err)? as usize;
    if body_len + BLOCK_TAIL_BYTES != usize::try_from(entry.length).unwrap_or(usize::MAX) {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!(
                "{where_} 自述长度 {body_len} 与目录记 {} 不符",
                entry.length.saturating_sub(BLOCK_TAIL_BYTES as u32)
            ),
        ));
    }
    if block_crc != entry.crc32 {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!(
                "{where_} 校验不符：目录记 {:08x}，块尾记 {block_crc:08x}",
                entry.crc32
            ),
        ));
    }
    // 头区必须装得下块体，且必须封顶：两个条件都是为了让下一步的 `read_exact` 安全
    if head_len == 0 || head_len > body_len || head_len > MAX_HEAD_BYTES {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!(
                "{where_} 头区长度 {head_len} 不在 (0, {}] 内",
                body_len.min(MAX_HEAD_BYTES)
            ),
        ));
    }
    Ok(BlockTail {
        head_crc,
        head_len,
        body_len,
    })
}

/// 整块已读入时的块尾校验（扫描命中块、发布前回读两者走这里）。
///
/// 相比 [`probe_block`]，这里能拿到完整块体，因此额外校一次整块 CRC：既保负载，
/// 也保统计区（后者在两个路径上都校，口径一致）。
fn check_trailer(body: &[u8], entry: &DirEntry, where_: &str) -> StorageResult<usize> {
    let length = body.len();
    let tail = parse_tail(
        &body[length.saturating_sub(BLOCK_TAIL_BYTES)..],
        entry,
        where_,
    )?;
    if tail.body_len + BLOCK_TAIL_BYTES != length {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 自述长度 {} 与实际 {length} 不符", tail.body_len),
        ));
    }
    if crc32_of(&body[..tail.body_len]) != entry.crc32 {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 整块 CRC32 与目录不符（半写入或位翻转）"),
        ));
    }
    if crc32_of(&body[..tail.head_len]) != tail.head_crc {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 统计区 CRC32 与块尾不符"),
        ));
    }
    Ok(tail.body_len)
}

/// 解析块头与统计区（`payload` 不含块尾）。
fn parse_head(
    payload: &[u8],
    schema: &ColumnSchema,
    entry: &DirEntry,
    position: usize,
    where_: &str,
) -> StorageResult<ParsedBlock> {
    let mut reader = std::io::Cursor::new(payload);
    let mut magic = [0_u8; 4];
    std::io::Read::read_exact(&mut reader, &mut magic).map_err(io_err)?;
    if magic != BLOCK_MAGIC {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 头部魔数不符"),
        ));
    }
    let version = reader.read_u16::<LittleEndian>().map_err(io_err)?;
    if version != FORMAT_VERSION {
        return Err(
            StorageFailure::SchemaVersion(i64::from(version), i64::from(FORMAT_VERSION))
                .into_storage("columnar.read"),
        );
    }
    let _flags = reader.read_u8().map_err(io_err)?;
    let _reserved = reader.read_u8().map_err(io_err)?;
    let index = reader.read_u32::<LittleEndian>().map_err(io_err)?;
    if index != position as u32 {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!("{where_} 自述序号 {index} 与目录位置 {position} 不符"),
        ));
    }
    let rows = reader.read_u32::<LittleEndian>().map_err(io_err)?;
    if rows != entry.rows {
        return Err(corrupt(
            IntegrityTarget::RecordCount,
            format!("{where_} 自述 {rows} 行，目录记 {} 行", entry.rows),
        ));
    }
    let column_count = reader.read_u16::<LittleEndian>().map_err(io_err)? as usize;
    if column_count != schema.columns.len() {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!(
                "{where_} 有 {column_count} 列，文件头声明 {} 列",
                schema.columns.len()
            ),
        ));
    }
    let mut columns = Vec::with_capacity(column_count);
    let mut raw_bytes = 0_u64;
    let mut stored_bytes = 0_u64;
    for column in &schema.columns {
        let stat = read_stat(&mut reader, column.kind, rows)
            .map_err(|e| corrupt(IntegrityTarget::Schema, format!("{where_} 统计区损坏: {e}")))?;
        let raw_len = reader.read_u64::<LittleEndian>().map_err(io_err)?;
        let stored_len = reader.read_u64::<LittleEndian>().map_err(io_err)?;
        let crc = reader.read_u32::<LittleEndian>().map_err(io_err)?;
        let tag = reader.read_u8().map_err(io_err)?;
        raw_bytes += raw_len;
        stored_bytes += stored_len;
        columns.push(ColumnMeta {
            stat,
            raw_len,
            stored_len,
            crc,
            tag,
        });
    }
    let payload_start = usize::try_from(reader.position())
        .map_err(|_| corrupt(IntegrityTarget::FileHash, format!("{where_} 头区长度异常")))?;
    // 负载总长必须与块体剩余空间吻合，否则后面每次按 stored_len 切片都是猜测
    let available = usize::try_from(entry.length)
        .unwrap_or(usize::MAX)
        .saturating_sub(BLOCK_TAIL_BYTES)
        .saturating_sub(payload_start);
    if stored_bytes as usize > available {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 列负载合计 {stored_bytes} 字节，块内只剩 {available} 字节"),
        ));
    }
    Ok(ParsedBlock {
        rows,
        columns,
        payload_start,
        raw_bytes,
    })
}

/// 预读一个块的头部（块尾 [`BLOCK_TAIL_BYTES`] 字节 + 头区）。
///
/// 这是「跳过的块也要被校验」的实现点：先校头区 CRC，再解析语义——顺序反过来的话
/// 被改写的统计字节会先进入跳过判定，报错就变成了一件依赖巧合的事。
fn probe_block(
    file: &mut File,
    entry: &DirEntry,
    schema: &ColumnSchema,
    position: usize,
    where_: &str,
) -> StorageResult<ParsedBlock> {
    let length = usize::try_from(entry.length)
        .map_err(|_| corrupt(IntegrityTarget::FileHash, format!("{where_} 长度越界")))?;
    if length < BLOCK_TAIL_BYTES {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 只有 {length} 字节，装不下块尾"),
        ));
    }
    let trailer = read_range(
        file,
        entry.offset + (length as u64) - BLOCK_TAIL_BYTES as u64,
        BLOCK_TAIL_BYTES,
        where_,
    )?;
    let tail = parse_tail(&trailer, entry, where_)?;
    let head = read_range(file, entry.offset, tail.head_len, where_)?;
    if crc32_of(&head) != tail.head_crc {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 统计区 CRC32 与块尾不符（跳过判定不可信）"),
        ));
    }
    let parsed = parse_head(&head, schema, entry, position, where_)?;
    // 块尾自述的头区长度与解析得出的负载起点必须吻合：不吻合说明两处有一处
    // 被改写，而后面按 `payload_start` 切负载就是猜测
    if parsed.payload_start != tail.head_len {
        return Err(corrupt(
            IntegrityTarget::Schema,
            format!(
                "{where_} 统计区解析到 {} 字节，块尾记 {} 字节",
                parsed.payload_start, tail.head_len
            ),
        ));
    }
    Ok(parsed)
}

/// 逐块预读摘要（`inspect` 用，不读负载）。
fn probe_blocks(
    file: &mut File,
    entries: &[DirEntry],
    schema: &ColumnSchema,
    label: &str,
) -> StorageResult<Vec<BlockSummary>> {
    let mut out = Vec::with_capacity(entries.len());
    for (position, entry) in entries.iter().enumerate() {
        let where_ = format!("{label} 第 {position} 块");
        let parsed = probe_block(file, entry, schema, position, &where_)?;
        out.push(summarize(position as u32, entry, &parsed, schema));
    }
    Ok(out)
}

/// 由解析结果构造块摘要。
fn summarize(
    index: u32,
    entry: &DirEntry,
    parsed: &ParsedBlock,
    schema: &ColumnSchema,
) -> BlockSummary {
    BlockSummary {
        index,
        record_count: u64::from(parsed.rows),
        compressed_bytes: u64::from(entry.length),
        raw_bytes: parsed.raw_bytes,
        crc32: entry.crc32,
        stats: schema
            .columns
            .iter()
            .zip(parsed.columns.iter())
            .map(|(column, meta)| {
                (
                    column.name.clone(),
                    meta.stat.min.clone().unwrap_or(FieldValue::Null),
                    meta.stat.max.clone().unwrap_or(FieldValue::Null),
                )
            })
            .collect(),
    }
}

// --------------------------------------------------------------------------------------
// 跳过判定与解码
// --------------------------------------------------------------------------------------

/// 本块是否可能含有命中行。
///
/// 过滤条件是**合取**语义（与 SQL 的 `WHERE a AND b` 一致），因此任一条件确定
/// 不相交即可跳过。
fn block_may_match(parsed: &ParsedBlock, schema: &ColumnSchema, filters: &[ColumnFilter]) -> bool {
    for filter in filters {
        let Some(index) = schema.index_of(&filter.column) else {
            // 列不存在已在 `validate_filter_columns` 拦下；这里保守返回 true 而不是 panic
            return true;
        };
        if !parsed.columns[index].stat.may_match(&filter.op) {
            return false;
        }
    }
    true
}

/// 投影列解析：空投影 = 全部列。
fn resolve_projection(
    schema: &ColumnSchema,
    projection: &[String],
    label: &str,
) -> StorageResult<Vec<usize>> {
    if projection.is_empty() {
        return Ok((0..schema.columns.len()).collect());
    }
    projection
        .iter()
        .map(|name| {
            schema.index_of(name).ok_or_else(|| {
                corrupt(
                    IntegrityTarget::Schema,
                    format!("{label} 投影列 {name} 不在文件 schema 内"),
                )
            })
        })
        .collect()
}

/// 过滤列必须存在：写错列名若被静默忽略，返回的就是「条件没生效」的全量数据。
fn validate_filter_columns(
    schema: &ColumnSchema,
    filters: &[ColumnFilter],
    label: &str,
) -> StorageResult<()> {
    for filter in filters {
        if schema.column(&filter.column).is_none() {
            return Err(corrupt(
                IntegrityTarget::Schema,
                format!("{label} 过滤列 {} 不在文件 schema 内", filter.column),
            ));
        }
    }
    Ok(())
}

/// 解码块内每一行的全部列值。
fn decode_rows(
    schema: &ColumnSchema,
    parsed: &ParsedBlock,
    body: &[u8],
    where_: &str,
) -> StorageResult<Vec<EntityRow>> {
    let mut payloads: Vec<Vec<FieldValue>> = Vec::with_capacity(parsed.columns.len());
    let mut offset = parsed.payload_start;
    for (column, meta) in schema.columns.iter().zip(parsed.columns.iter()) {
        let end = offset
            + usize::try_from(meta.stored_len).map_err(|_| {
                corrupt(
                    IntegrityTarget::FileHash,
                    format!("{where_} 列 {} 负载长度越界", column.name),
                )
            })?;
        if end > body.len() {
            return Err(corrupt(
                IntegrityTarget::FileHash,
                format!("{where_} 列 {} 负载超出块边界", column.name),
            ));
        }
        let raw_len = usize::try_from(meta.raw_len).map_err(|_| {
            corrupt(
                IntegrityTarget::FileHash,
                format!("{where_} 列 {} 原始长度越界", column.name),
            )
        })?;
        // 先校盘上字节再解压：CRC 覆盖的是实际落地的负载，翻转位能在解压前就拦住
        if crc32_of(&body[offset..end]) != meta.crc {
            return Err(corrupt(
                IntegrityTarget::FileHash,
                format!("{where_} 列 {} 负载校验不符", column.name),
            ));
        }
        let raw = decompress(&body[offset..end], meta.tag, raw_len)?;
        payloads.push(decode_column(column.kind, parsed.rows, &raw, where_)?);
        offset = end;
    }
    let mut rows = Vec::with_capacity(parsed.rows as usize);
    for row_index in 0..parsed.rows as usize {
        let mut row = EntityRow::empty(&schema.table);
        for (column, values) in schema.columns.iter().zip(payloads.iter()) {
            let value = &values[row_index];
            if !value.is_null() {
                row.set(&column.name, value.clone());
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

/// 解一列：空值位图 + 顺序值。
fn decode_column(
    kind: ColumnKind,
    rows: u32,
    raw: &[u8],
    where_: &str,
) -> StorageResult<Vec<FieldValue>> {
    let bitmap_len = usize::try_from(rows.div_ceil(8)).map_err(|_| {
        corrupt(
            IntegrityTarget::Schema,
            format!("{where_} 行数 {rows} 超出本机 usize"),
        )
    })?;
    if raw.len() < bitmap_len {
        return Err(corrupt(
            IntegrityTarget::FileHash,
            format!("{where_} 空值位图不完整（{} < {bitmap_len}）", raw.len()),
        ));
    }
    let mut reader = std::io::Cursor::new(&raw[bitmap_len..]);
    let mut out = Vec::with_capacity(rows as usize);
    for index in 0..rows as usize {
        let is_null = raw[index / 8] & (1 << (index % 8)) != 0;
        if is_null {
            out.push(FieldValue::Null);
            continue;
        }
        let value = read_field_value(&mut reader).map_err(|e| {
            corrupt(
                IntegrityTarget::FileHash,
                format!("{where_} 第 {index} 行值解码失败: {e}"),
            )
        })?;
        // 类型必须与头部声明一致：位图错位时读出的标签能撞上另一种类型，
        // 不检查就会把偏移错误伪装成一份「能读但全错」的数据
        if !kind.accepts(&value) {
            return Err(corrupt(
                IntegrityTarget::Schema,
                format!(
                    "{where_} 第 {index} 行是 {}，该列声明为 {}",
                    ColumnKind::of_value(&value)
                        .map(ColumnKind::label)
                        .unwrap_or("NULL"),
                    kind.label()
                ),
            ));
        }
        out.push(value);
    }
    Ok(out)
}

/// 逐行精确判定。
fn row_matches(row: &EntityRow, filters: &[ColumnFilter]) -> bool {
    filters.iter().all(|filter| match row.get(&filter.column) {
        Some(value) => value_matches(value, &filter.op),
        None => matches!(filter.op, FilterOp::IsNull),
    })
}

/// 单值判定。位图已保证类型与列声明一致，这里只需处理 `Null` 语义。
fn value_matches(value: &FieldValue, op: &FilterOp) -> bool {
    match op {
        FilterOp::IsNull => value.is_null(),
        FilterOp::IsNotNull => !value.is_null(),
        FilterOp::Eq(target) => value == target,
        FilterOp::Ne(target) => !value.is_null() && value != target,
        FilterOp::In(targets) => targets.iter().any(|target| value == target),
        FilterOp::Gte(target) => compare(value, target).is_some_and(|order| order.is_ge()),
        FilterOp::Lte(target) => compare(value, target).is_some_and(|order| order.is_le()),
        FilterOp::Between(low, high) => {
            compare(value, low).is_some_and(|order| order.is_ge())
                && compare(value, high).is_some_and(|order| order.is_le())
        }
    }
}

/// 同类可比才给序：`Integer` 与 `Real` 不跨类型比较，避免把 ID 当数值排序。
fn compare(left: &FieldValue, right: &FieldValue) -> Option<std::cmp::Ordering> {
    match (left, right) {
        (FieldValue::Integer(a), FieldValue::Integer(b)) => Some(a.cmp(b)),
        (FieldValue::Real(a), FieldValue::Real(b)) => a.partial_cmp(b),
        (FieldValue::Text(a), FieldValue::Text(b)) => Some(a.cmp(b)),
        (FieldValue::Blob(a), FieldValue::Blob(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// 按投影裁剪列：投影是什么就返回什么（空投影 = 全部列）。
///
/// 不强制补 `id`：§12.3 的列裁剪是为了控制扫描带宽，调用方只要了时间轴时，
/// 多返一列就是多一倍输出；定位行是调用方自己的责任。
fn project_row(schema: &ColumnSchema, row: &EntityRow, wanted: &[usize]) -> EntityRow {
    let mut out = EntityRow::empty(&schema.table);
    for index in wanted {
        if let Some(column) = schema.columns.get(*index) {
            if let Some(value) = row.get(&column.name) {
                out.set(&column.name, value.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columnar::schema::MIN_BLOCK_ROWS;
    use crate::columnar::writer;
    use jpa_kernel::Timestamp;

    /// 夹具规模：4 个块 × 64 行。行数必须 ≥ `MIN_BLOCK_ROWS`，否则写入端会把
    /// 目标块大小抬到下限，测出来的「跳过」就只是「只有一个块」。
    const ROWS: u32 = 256;
    const BLOCKS: u32 = 4;

    fn layout(tag: &str) -> WorkspaceLayout {
        let dir = std::env::temp_dir().join(format!("jpa-read-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        layout
    }

    /// 写一个 `event_time` 单调递增的 part；奇数行整体缺 `tag`（列缺席 ≡ NULL）。
    fn timed(layout: &WorkspaceLayout, path: &str) -> Vec<EntityRow> {
        let rows: Vec<EntityRow> = (0..ROWS)
            .map(|index| {
                let mut row = EntityRow::new("ev", format!("e{index}"));
                row.set("event_time", FieldValue::Integer(i64::from(index) * 1_000));
                if index % 2 == 0 {
                    row.set("tag", FieldValue::Text(format!("t{index}")));
                }
                row
            })
            .collect();
        let schema = ColumnSchema::infer("ev", &rows).unwrap();
        writer::write_part(
            layout,
            path,
            &schema,
            &rows,
            MIN_BLOCK_ROWS,
            Timestamp::from_unix_millis(1),
        )
        .unwrap();
        rows
    }

    /// 行的数字下标（id 形如 `e137`）。
    fn ordinals(rows: &[EntityRow]) -> Vec<u32> {
        rows.iter()
            .map(|row| {
                row.id()
                    .unwrap_or("<none>")
                    .trim_start_matches('e')
                    .parse()
                    .expect("夹具 id 必须是 e<数字>")
            })
            .collect()
    }

    fn eq_time(value: i64) -> ColumnFilter {
        ColumnFilter::eq("event_time", FieldValue::Integer(value))
    }

    #[test]
    fn skip_counters_show_block_pruning_is_real() {
        let layout = layout("skip");
        timed(&layout, "datasets/s.col");
        let all = scan_path(&layout, "datasets/s.col", &[], &[]).unwrap();
        assert_eq!(all.blocks_total, BLOCKS);
        assert_eq!(all.blocks_decoded, BLOCKS, "无谓词时每块都要读");
        assert_eq!(all.rows.len(), ROWS as usize);
        assert_eq!(all.record_count, u64::from(ROWS));

        // 3000 只落在第 0 块（行 0..63），其余三块必须靠统计跳过
        let narrow = scan_path(&layout, "datasets/s.col", &[eq_time(3_000)], &[]).unwrap();
        assert_eq!(narrow.blocks_total, BLOCKS);
        assert_eq!(
            narrow.blocks_decoded, 1,
            "块级跳过没生效：窄谓词仍然读了全部块"
        );
        assert_eq!(ordinals(&narrow.rows), vec![3]);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn range_predicate_keeps_only_overlapping_blocks() {
        let layout = layout("range");
        timed(&layout, "datasets/r.col");
        let hit = scan_path(
            &layout,
            "datasets/r.col",
            &[ColumnFilter {
                column: "event_time".to_string(),
                op: FilterOp::Between(FieldValue::Integer(130_000), FieldValue::Integer(190_000)),
            }],
            &[],
        )
        .unwrap();
        // 块区间是 [0,63000] [64000,127000] [128000,191000] [192000,255000]
        assert_eq!(hit.blocks_decoded, 1, "[130000,190000] 只与第 2 块相交");
        assert_eq!(ordinals(&hit.rows).first(), Some(&130));
        assert_eq!(ordinals(&hit.rows).last(), Some(&190));
        assert_eq!(hit.rows.len(), 61);

        let miss = scan_path(
            &layout,
            "datasets/r.col",
            &[ColumnFilter {
                column: "event_time".to_string(),
                op: FilterOp::Gte(FieldValue::Integer(1_000_000)),
            }],
            &[],
        )
        .unwrap();
        assert_eq!(miss.blocks_decoded, 0, "区间完全不相交时应一块都不读");
        assert!(miss.rows.is_empty());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn absent_column_matches_is_null_only() {
        let layout = layout("null");
        timed(&layout, "datasets/n.col");
        let is_null = scan_path(
            &layout,
            "datasets/n.col",
            &[ColumnFilter {
                column: "tag".to_string(),
                op: FilterOp::IsNull,
            }],
            &[],
        )
        .unwrap();
        let odd: Vec<u32> = (0..ROWS).filter(|i| i % 2 == 1).collect();
        assert_eq!(
            ordinals(&is_null.rows),
            odd,
            "缺席列必须被当作 NULL 命中 IS NULL"
        );

        let not_null = scan_path(
            &layout,
            "datasets/n.col",
            &[ColumnFilter {
                column: "tag".to_string(),
                op: FilterOp::IsNotNull,
            }],
            &[],
        )
        .unwrap();
        assert_eq!(not_null.rows.len(), (ROWS / 2) as usize);

        let eq = scan_path(
            &layout,
            "datasets/n.col",
            &[ColumnFilter::eq("tag", FieldValue::Text("t0".into()))],
            &[],
        )
        .unwrap();
        assert_eq!(ordinals(&eq.rows), vec![0]);

        // 三值逻辑：NULL 既不满足 Eq 也不满足 Ne，Ne 只返回「有值且不等」的行
        let ne = scan_path(
            &layout,
            "datasets/n.col",
            &[ColumnFilter {
                column: "tag".to_string(),
                op: FilterOp::Ne(FieldValue::Text("t0".into())),
            }],
            &[],
        )
        .unwrap();
        assert_eq!(
            ne.rows.len(),
            (ROWS / 2 - 1) as usize,
            "Ne 不得把缺席行算进来"
        );
        assert!(!ordinals(&ne.rows).contains(&0));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn payload_bit_flip_is_caught_by_block_crc() {
        let layout = layout("flip");
        timed(&layout, "datasets/f.col");
        let opened = open_path(&layout, "datasets/f.col").unwrap();
        // 往前 28 字节一定落在负载区（块尾占 20 字节）
        let target = opened.entries[0].offset + u64::from(opened.entries[0].length) - 28;
        let path = layout.root().join("datasets/f.col");
        flip_byte(&path, target);
        let error = scan_path(&layout, "datasets/f.col", &[], &[]).expect_err("位翻转必须报错");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(IntegrityTarget::FileHash, _)
            ),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn header_bit_flip_is_caught_even_for_skipped_blocks() {
        // 被跳过的块也要过 CRC：统计区被改写会让「跳过」变成「按假统计漏行」
        // （头区 CRC 在语义解析之前，所以这里固定是 FileHash）
        let layout = layout("fliphead");
        timed(&layout, "datasets/h.col");
        let opened = open_path(&layout, "datasets/h.col").unwrap();
        let path = layout.root().join("datasets/h.col");
        // 第 3 块块头起始处 +1：不命中任何谓词，但整块 CRC 必须炸
        flip_byte(&path, opened.entries[2].offset + 8);
        let error = scan_path(&layout, "datasets/h.col", &[eq_time(1)], &[])
            .expect_err("块头被改写不得静默通过");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(IntegrityTarget::FileHash, _)
            ),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn truncated_tail_is_not_read_as_a_valid_file() {
        let layout = layout("trunc");
        timed(&layout, "datasets/t.col");
        let path = layout.root().join("datasets/t.col");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 6]).unwrap();
        assert!(
            open_path(&layout, "datasets/t.col").is_err(),
            "缺尾部魔数不得当成空文件返回"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn unknown_filter_and_projection_columns_are_rejected() {
        let layout = layout("badcol");
        timed(&layout, "datasets/c.col");
        let error = scan_path(
            &layout,
            "datasets/c.col",
            &[ColumnFilter::eq("nope", FieldValue::Integer(1))],
            &[],
        )
        .expect_err("写错列名不能静默返回全量");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(IntegrityTarget::Schema, _)
            ),
            "{error}"
        );
        assert!(scan_path(&layout, "datasets/c.col", &[], &["nope".to_string()]).is_err());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn inspect_reports_block_stats_without_reading_payloads() {
        let layout = layout("inspect");
        timed(&layout, "datasets/i.col");
        let opened = inspect_path(&layout, "datasets/i.col").unwrap();
        assert_eq!(opened.blocks.len(), BLOCKS as usize);
        assert_eq!(opened.record_count, u64::from(ROWS));
        assert_eq!(opened.blocks[0].record_count, u64::from(MIN_BLOCK_ROWS));
        let column = opened.schema.index_of("event_time").unwrap();
        let first = &opened.blocks[0].stats[column];
        let last = &opened.blocks[3].stats[column];
        assert_eq!(
            first.0, "event_time",
            "统计项必须带列名而不是隐式序号（§7.4）"
        );
        assert_eq!(first.1, FieldValue::Integer(0), "首块 min");
        assert_eq!(first.2, FieldValue::Integer(63_000), "首块 max");
        assert_eq!(last.1, FieldValue::Integer(192_000), "末块 min");
        assert_eq!(last.2, FieldValue::Integer(255_000), "末块 max");
        assert!(opened.blocks.iter().all(|b| b.raw_bytes > 0));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn projection_returns_exactly_the_requested_columns() {
        let layout = layout("proj");
        timed(&layout, "datasets/p.col");
        let read = scan_path(&layout, "datasets/p.col", &[], &["event_time".to_string()]).unwrap();
        assert_eq!(read.rows.len(), ROWS as usize);
        assert!(
            read.rows
                .iter()
                .all(|row| row.fields.keys().cloned().collect::<Vec<_>>()
                    == vec!["event_time".to_string()]),
            "投影列之外的字段不得出现"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 把盘上某个字节 +1，模拟静默位翻转。
    fn flip_byte(path: &Path, offset: u64) {
        let mut bytes = std::fs::read(path).unwrap();
        let index = usize::try_from(offset).unwrap();
        bytes[index] = bytes[index].wrapping_add(1);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn verify_file_rejects_summaries_that_do_not_match_the_part() {
        let layout = layout("verify");
        timed(&layout, "datasets/v.col");
        let opened = open_path(&layout, "datasets/v.col").unwrap();
        let path = layout.root().join("datasets/v.col");
        assert!(verify_file(&path, opened.record_count, &opened.blocks).is_ok());
        // 行数报假：发布前回读必须拦住，否则清单里的记录数就是凭空写的
        let mut lying = opened.blocks.clone();
        lying[0].record_count = u64::from(MIN_BLOCK_ROWS) + 1;
        assert!(verify_file(&path, opened.record_count, &lying).is_err());
        // 少报一块
        assert!(verify_file(&path, opened.record_count, &opened.blocks[..2]).is_err());
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
