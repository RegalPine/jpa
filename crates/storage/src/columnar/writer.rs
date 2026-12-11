//! 列式文件写入（JPA-07-005 §8.3 块、§8.4 压缩、§11.5 原子发布、ADR-004 D3）。
//!
//! ## 字节布局（`FORMAT_VERSION = 1`）
//!
//! ```text
//! HEADER  "JCOL" | version u16 | schema_id | table | column_count u16
//!                 per column: name | kind u8 | nullable u8
//! BLOCK×n "JBLK" | version u16 | flags u8 | reserved u8
//!                 block_index u32 | rows u32 | column_count u16
//!                 per column: has_stats u8 | truncated u8 | null_count u32
//!                             min | max | raw_len u64 | stored_len u64
//!                             crc32 u32 | compressed u8
//!                 payloads（按列序连续存放）
//!                 block_crc u32 | head_crc u32 | head_len u32 | block_len u32 | "JBLK"
//! DIR     per block: offset u64 | length u32 | rows u32 | crc32 u32
//! TAIL    record_count u64 | block_count u32 | directory_len u32
//!         footer_crc u32 | "JCFT"
//! ```
//!
//! 读取端从尾部定位目录，因此**不需要扫描全文件**就能拿到块边界；目录带 CRC，
//! 被截断时判为格式错误而不是「没有数据」。列名写在头部而不是靠序号，是为了
//! §7.4 末句「Schema 演进不得依赖隐式字段顺序」。`head_crc` 单独存在，是为了让
//! 跳块路径也能校验统计区（见 [`crate::columnar::BLOCK_TAIL_BYTES`]）。
//!
//! ## 为什么先写 `temp/` 再 rename
//!
//! §11.5 要求「列式已写、SQLite 未提交」这个中间态可判定。part 直接写
//! `datasets/` 时，崩溃会留下既不在清单里也不可识别的半成品；先落 `temp/`
//! 再原子 rename，发布点就收敛到一次 rename，恢复只需看清单里有没有这条路径。
//! 发布前还会**回读逐块校验 CRC**（ADR-004 D3 的第 2 步），坏块直接丢弃临时文件。

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use jpa_kernel::Timestamp;

use crate::columnar::schema::{
    ColumnKind, ColumnSchema, DEFAULT_BLOCK_ROWS, MIN_BLOCK_ROWS, STATS_TEXT_LIMIT,
};
use crate::columnar::{
    BLOCK_MAGIC, BLOCK_TAIL_BYTES, COMP_DEFLATE, COMP_NONE, DIR_ENTRY_BYTES, FOOTER_MAGIC,
    FORMAT_VERSION, HEADER_MAGIC,
};
use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::hash::crc32_of;
use crate::layout::WorkspaceLayout;
use crate::manifest::DatasetFileEntry;
use crate::metadata::{EntityRow, FieldValue};
use crate::traits::{BlockSummary, FilterOp};

/// 写入产物。
#[derive(Debug, Clone)]
pub struct PartOutcome {
    /// 清单条目（含 checksum、块数、时间范围）
    pub entry: DatasetFileEntry,
    /// 块摘要（§8.3 + §17.1 块校验）
    pub blocks: Vec<BlockSummary>,
    /// 总行数
    pub record_count: u64,
}

/// 块内一列的统计：跳块判定的全部输入。
#[derive(Debug, Clone, PartialEq)]
pub struct BlockColumnStat {
    /// 列类型
    pub kind: ColumnKind,
    /// 下界（全空列为 `None`）
    pub min: Option<FieldValue>,
    /// 上界
    pub max: Option<FieldValue>,
    /// 空值个数
    pub null_count: u32,
    /// 块行数
    pub rows: u32,
    /// 文本统计被截断（截断后判定必须保守：宁可多读不可漏读）
    pub truncated: bool,
}

impl BlockColumnStat {
    /// 全空列的统计。
    fn empty(kind: ColumnKind, rows: u32) -> Self {
        Self {
            kind,
            min: None,
            max: None,
            null_count: rows,
            rows,
            truncated: false,
        }
    }

    /// 本块是否**可能**满足条件。
    ///
    /// 只有「区间确定不相交」才返回 false。任何不确定（统计缺失、类型不匹配、
    /// 截断）都返回 true——反过来写就变成「统计里没有 ⇒ 数据里也没有」，那会
    /// 静默丢行，是本层最危险的错误类型。
    pub fn may_match(&self, op: &FilterOp) -> bool {
        match op {
            FilterOp::IsNull => self.null_count > 0,
            FilterOp::IsNotNull => self.null_count < self.rows,
            FilterOp::Ne(value) => !self.all_values_equal(value),
            FilterOp::Eq(value) => self.covers(value),
            FilterOp::In(values) => values.iter().any(|value| self.covers(value)),
            FilterOp::Gte(value) => self
                .max
                .as_ref()
                .and_then(|max| value_at_least(max, value))
                .unwrap_or(true),
            FilterOp::Lte(value) => self
                .min
                .as_ref()
                .and_then(|min| value_at_most(min, value))
                .unwrap_or(true),
            FilterOp::Between(low, high) => {
                let may_reach_low = self
                    .max
                    .as_ref()
                    .and_then(|max| value_at_least(max, low))
                    .unwrap_or(true);
                let may_reach_high = self
                    .min
                    .as_ref()
                    .and_then(|min| value_at_most(min, high))
                    .unwrap_or(true);
                may_reach_low && may_reach_high
            }
        }
    }

    /// 区间是否覆盖某个值。
    fn covers(&self, value: &FieldValue) -> bool {
        if self.truncated {
            return true;
        }
        match (&self.min, &self.max) {
            (Some(min), Some(max)) => value_at_most(min, value)
                .and_then(|below| value_at_least(max, value).map(|above| below && above))
                .unwrap_or(true),
            _ => true,
        }
    }

    /// 块内所有非 NULL 值是否都恰好等于 `value`（此时 `Ne` 无命中，可安全跳过）。
    ///
    /// `Ne` 的跳过方向与 `Eq` **相反**：把 `covers` 直接套用过来会把「值不在区间内」
    /// 当成可跳过，而区间不含该值恰恰说明整块都满足 `Ne`——结果是静默丢行。
    /// 因此这里只在「块内只有一个值且就是 `value`」时返回 true，全 NULL 也算
    /// （三值谓词下 NULL 行不满足 `Ne`，与 [`crate::columnar::reader`] 的 `row_matches` 对齐）。
    fn all_values_equal(&self, value: &FieldValue) -> bool {
        if self.truncated {
            return false;
        }
        if self.null_count == self.rows {
            return true;
        }
        matches!((&self.min, &self.max), (Some(min), Some(max)) if min == value && max == value)
    }

    /// 是否有任何值可能命中（供 `inspect` 报告统计可用性）。
    pub fn has_stats(&self) -> bool {
        self.min.is_some() && self.max.is_some()
    }
}

/// `min <= value`；类型不可比返回 `None`。
fn value_at_most(min: &FieldValue, value: &FieldValue) -> Option<bool> {
    match (min, value) {
        (FieldValue::Integer(a), FieldValue::Integer(b)) => Some(a <= b),
        (FieldValue::Real(a), FieldValue::Real(b)) if !a.is_nan() => a
            .partial_cmp(b)
            .map(|order| order != std::cmp::Ordering::Greater),
        (FieldValue::Text(a), FieldValue::Text(b)) => Some(a.as_str() <= b.as_str()),
        _ => None,
    }
}

/// `max >= value`；类型不可比返回 `None`。
fn value_at_least(max: &FieldValue, value: &FieldValue) -> Option<bool> {
    match (max, value) {
        (FieldValue::Integer(a), FieldValue::Integer(b)) => Some(a >= b),
        (FieldValue::Real(a), FieldValue::Real(b)) if !a.is_nan() => a
            .partial_cmp(b)
            .map(|order| order != std::cmp::Ordering::Less),
        (FieldValue::Text(a), FieldValue::Text(b)) => Some(a.as_str() >= b.as_str()),
        _ => None,
    }
}

/// 一列在一个块内的缓冲。
#[derive(Debug, Default)]
struct ColumnBuffer {
    /// 与行数等长的空值标记（下标 = 行号）
    nulls: Vec<bool>,
    /// 非空值按行序拼接（类型由列 kind 决定，只会有一个数组非空）
    values: Vec<FieldValue>,
}

impl ColumnBuffer {
    fn push(&mut self, value: &FieldValue) {
        if value.is_null() {
            self.nulls.push(true);
        } else {
            self.nulls.push(false);
            self.values.push(value.clone());
        }
    }

    /// 负载字节：空值位图 + 顺序值。
    fn encode(&self, rows: usize) -> StorageResult<Vec<u8>> {
        let mut out = vec![0_u8; rows.div_ceil(8)];
        for (index, is_null) in self.nulls.iter().enumerate() {
            if *is_null {
                out[index / 8] |= 1 << (index % 8);
            }
        }
        for value in &self.values {
            write_field_value(&mut out, value)?;
        }
        Ok(out)
    }

    fn present(&self) -> usize {
        self.values.len()
    }
}

/// 写一个带标签的值（统计区与负载区共用同一编码，避免两套漂移）。
pub(crate) fn write_field_value(out: &mut Vec<u8>, value: &FieldValue) -> StorageResult<()> {
    let mut buffer: Vec<u8> = Vec::new();
    match value {
        FieldValue::Null => buffer.write_u8(0),
        FieldValue::Integer(v) => buffer
            .write_u8(1)
            .and_then(|_| buffer.write_i64::<LittleEndian>(*v)),
        FieldValue::Real(v) => buffer
            .write_u8(2)
            .and_then(|_| buffer.write_u64::<LittleEndian>(v.to_bits())),
        FieldValue::Text(v) => {
            buffer.write_u8(3)?;
            write_length_prefixed(&mut buffer, v.as_bytes())
        }
        FieldValue::Blob(v) => {
            buffer.write_u8(4)?;
            write_length_prefixed(&mut buffer, v)
        }
    }
    .map_err(|e| StorageFailure::Io(format!("值编码失败: {e}")))?;
    out.extend_from_slice(&buffer);
    Ok(())
}

/// 从游标读一个带标签的值（与 [`write_field_value`] 成对）。
pub(crate) fn read_field_value<R: Read>(reader: &mut R) -> std::io::Result<FieldValue> {
    let tag = reader.read_u8()?;
    Ok(match tag {
        0 => FieldValue::Null,
        1 => FieldValue::Integer(reader.read_i64::<LittleEndian>()?),
        2 => FieldValue::Real(f64::from_bits(reader.read_u64::<LittleEndian>()?)),
        3 => FieldValue::Text(
            String::from_utf8(read_length_prefixed(reader)?)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
        ),
        4 => FieldValue::Blob(read_length_prefixed(reader)?),
        other => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("未知值标签 {other}"),
            ))
        }
    })
}

/// `u32` 长度前缀 + 原文。
fn write_length_prefixed(out: &mut Vec<u8>, bytes: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("单值 {} 字节超过 u32 上限", bytes.len()),
        )
    })?;
    out.write_u32::<LittleEndian>(len)?;
    out.extend_from_slice(bytes);
    Ok(())
}

/// 单个变长值的字节上限。
///
/// 磁盘上的长度前缀不可信：没有上限的话，一个被改写过的 `u32 = 4 GB` 就能让
/// 读取端在分配阶段 OOM。列式层存放的是解析后的分析行而非原始 dump，64 MiB
/// 远超实际单值规模（§18 内存预算）。
const MAX_VALUE_BYTES: usize = 1 << 26;

/// 读长度前缀原文。
pub(crate) fn read_length_prefixed<R: Read>(reader: &mut R) -> std::io::Result<Vec<u8>> {
    let len = reader.read_u32::<LittleEndian>()?;
    let size = usize::try_from(len).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("长度前缀 {len} 超出本机 usize"),
        )
    })?;
    if size > MAX_VALUE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("单值声明 {size} 字节，超过上限 {MAX_VALUE_BYTES}"),
        ));
    }
    let mut buffer = vec![0_u8; size];
    reader.read_exact(&mut buffer)?;
    Ok(buffer)
}

/// deflate 压缩；压不动就存原文（§8.4 随机读取与 CPU 开销的权衡）。
fn compress(raw: &[u8]) -> (Vec<u8>, u8) {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    let packed = match encoder.write_all(raw) {
        Ok(()) => encoder.finish(),
        Err(_) => return (raw.to_vec(), COMP_NONE),
    };
    match packed {
        Ok(bytes) if bytes.len() < raw.len() => (bytes, COMP_DEFLATE),
        _ => (raw.to_vec(), COMP_NONE),
    }
}

/// 解压一段负载。
pub(crate) fn decompress(payload: &[u8], tag: u8, raw_len: usize) -> StorageResult<Vec<u8>> {
    if tag == COMP_NONE {
        if payload.len() != raw_len {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::FileHash,
                format!("未压缩负载 {}/{} 字节不符", payload.len(), raw_len),
            )
            .into_storage("columnar.decompress"));
        }
        return Ok(payload.to_vec());
    }
    if tag != COMP_DEFLATE {
        return Err(
            StorageFailure::Unsupported(format!("未知压缩算法标签 {tag}"))
                .into_storage("columnar.decompress"),
        );
    }
    let mut out = Vec::with_capacity(raw_len);
    ZlibDecoder::new(payload)
        .read_to_end(&mut out)
        .map_err(|e| {
            StorageFailure::Integrity(IntegrityTarget::FileHash, format!("块解压失败: {e}"))
                .into_storage("columnar.decompress")
        })?;
    if out.len() != raw_len {
        return Err(StorageFailure::Integrity(
            IntegrityTarget::FileHash,
            format!("解压后 {}/{} 字节不符", out.len(), raw_len),
        )
        .into_storage("columnar.decompress"));
    }
    Ok(out)
}

/// 计算一列的 min/max。
fn stats_of(kind: ColumnKind, buffer: &ColumnBuffer, rows: u32) -> BlockColumnStat {
    let null_count = rows - u32::try_from(buffer.present()).unwrap_or(u32::MAX);
    if buffer.present() == 0 {
        return BlockColumnStat::empty(kind, rows);
    }
    let mut stat = BlockColumnStat {
        kind,
        min: None,
        max: None,
        null_count,
        rows,
        truncated: false,
    };
    let integers: Vec<i64> = buffer
        .values
        .iter()
        .filter_map(|value| match value {
            FieldValue::Integer(v) => Some(*v),
            _ => None,
        })
        .collect();
    let reals: Vec<f64> = buffer
        .values
        .iter()
        .filter_map(|value| match value {
            FieldValue::Real(v) => Some(*v),
            _ => None,
        })
        .collect();
    let texts: Vec<&String> = buffer
        .values
        .iter()
        .filter_map(|value| match value {
            FieldValue::Text(v) => Some(v),
            _ => None,
        })
        .collect();
    match kind {
        ColumnKind::Integer => {
            if let (Some(min), Some(max)) = (integers.iter().min(), integers.iter().max()) {
                stat.min = Some(FieldValue::Integer(*min));
                stat.max = Some(FieldValue::Integer(*max));
            }
        }
        ColumnKind::Real => {
            // NaN 不参与区间：含 NaN 的块退化为「可能命中」
            let mut min = f64::INFINITY;
            let mut max = f64::NEG_INFINITY;
            let mut saw = false;
            for value in &reals {
                if value.is_nan() {
                    continue;
                }
                saw = true;
                min = min.min(*value);
                max = max.max(*value);
            }
            if saw {
                stat.min = Some(FieldValue::Real(min));
                stat.max = Some(FieldValue::Real(max));
            }
        }
        ColumnKind::Text => {
            if let (Some(min), Some(max)) = (texts.iter().min(), texts.iter().max()) {
                stat.truncated = min.len() > STATS_TEXT_LIMIT || max.len() > STATS_TEXT_LIMIT;
                stat.min = Some(FieldValue::Text(truncate(min)));
                stat.max = Some(FieldValue::Text(truncate(max)));
            }
        }
        // 二进制列不写区间：实测过滤维度是 ID 与时间，Blob 统计只放大目录
        ColumnKind::Blob => {}
    }
    stat
}

/// 按 UTF-8 边界截断统计文本。
fn truncate(text: &str) -> String {
    if text.len() <= STATS_TEXT_LIMIT {
        return text.to_string();
    }
    let mut end = STATS_TEXT_LIMIT;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// 写块头的列统计区。
fn write_stat(out: &mut Vec<u8>, stat: &BlockColumnStat) -> StorageResult<()> {
    let present = u8::from(stat.has_stats());
    out.write_u8(present)
        .and_then(|_| out.write_u8(u8::from(stat.truncated)))
        .and_then(|_| out.write_u32::<LittleEndian>(stat.null_count))
        .map_err(|e| StorageFailure::Io(format!("统计头写入失败: {e}")))?;
    if present == 1 {
        write_field_value(out, stat.min.as_ref().unwrap_or(&FieldValue::Null))?;
        write_field_value(out, stat.max.as_ref().unwrap_or(&FieldValue::Null))?;
    }
    Ok(())
}

/// 读块头的列统计区。
pub(crate) fn read_stat<R: Read>(
    reader: &mut R,
    kind: ColumnKind,
    rows: u32,
) -> std::io::Result<BlockColumnStat> {
    let present = reader.read_u8()?;
    let truncated = reader.read_u8()? == 1;
    let null_count = reader.read_u32::<LittleEndian>()?;
    if present == 0 {
        return Ok(BlockColumnStat {
            kind,
            min: None,
            max: None,
            null_count,
            rows,
            truncated,
        });
    }
    let min = read_field_value(reader)?;
    let max = read_field_value(reader)?;
    Ok(BlockColumnStat {
        kind,
        min: Some(min),
        max: Some(max),
        null_count,
        rows,
        truncated,
    })
}

/// 时间列优先级（§8.2 时间窗口分区、§13.1 数据集时间范围）。
///
/// 只认整数列：把文本当时间戳会让时间范围校验（§17.1 第 6 项）得到一个假区间。
pub fn detect_time_column(schema: &ColumnSchema) -> Option<String> {
    for candidate in [
        "event_time",
        "start_time",
        "ts",
        "sample_time",
        "collection_time",
        "created_at",
    ] {
        if schema
            .column(candidate)
            .is_some_and(|column| column.kind == ColumnKind::Integer)
        {
            return Some(candidate.to_string());
        }
    }
    None
}

/// 写一个块，返回 `(块字节, 摘要)`。
fn build_block(
    schema: &ColumnSchema,
    rows: &[&EntityRow],
    block_index: u32,
) -> StorageResult<(Vec<u8>, BlockSummary)> {
    let mut buffers: Vec<ColumnBuffer> = (0..schema.columns.len())
        .map(|_| ColumnBuffer::default())
        .collect();
    for row in rows {
        for (index, column) in schema.columns.iter().enumerate() {
            let value = row
                .fields
                .get(&column.name)
                .cloned()
                .unwrap_or(FieldValue::Null);
            buffers[index].push(&value);
        }
    }
    let row_count = u32::try_from(rows.len())
        .map_err(|_| StorageFailure::Io(format!("单块 {} 行超过 u32", rows.len())))?;
    let stats: Vec<BlockColumnStat> = schema
        .columns
        .iter()
        .zip(buffers.iter())
        .map(|(column, buffer)| stats_of(column.kind, buffer, row_count))
        .collect();

    let mut head: Vec<u8> = Vec::with_capacity(64);
    head.extend_from_slice(&BLOCK_MAGIC);
    let column_count = u16::try_from(schema.len())
        .map_err(|_| StorageFailure::Io(format!("列数 {} 超过 u16 上限", schema.len())))?;
    head.write_u16::<LittleEndian>(FORMAT_VERSION)
        .and_then(|_| head.write_u8(0))
        .and_then(|_| head.write_u8(0))
        .and_then(|_| head.write_u32::<LittleEndian>(block_index))
        .and_then(|_| head.write_u32::<LittleEndian>(row_count))
        .and_then(|_| head.write_u16::<LittleEndian>(column_count))
        .map_err(|e| StorageFailure::Io(format!("块头写入失败: {e}")))?;

    let mut meta: Vec<u8> = Vec::new();
    let mut payloads: Vec<u8> = Vec::new();
    let mut raw_bytes = 0_u64;
    for (column, buffer) in schema.columns.iter().zip(buffers.iter()) {
        let raw = buffer.encode(rows.len())?;
        let (payload, tag) = compress(&raw);
        let crc = crc32_of(&payload);
        let index = schema.index_of(&column.name).unwrap_or(0);
        write_stat(&mut meta, &stats[index])?;
        meta.write_u64::<LittleEndian>(raw.len() as u64)
            .and_then(|_| meta.write_u64::<LittleEndian>(payload.len() as u64))
            .and_then(|_| meta.write_u32::<LittleEndian>(crc))
            .and_then(|_| meta.write_u8(tag))
            .map_err(|e| StorageFailure::Io(format!("列元信息写入失败: {e}")))?;
        raw_bytes += raw.len() as u64;
        payloads.extend_from_slice(&payload);
    }

    let mut block = head;
    block.extend_from_slice(&meta);
    // 头区（块头 + 统计区）长度：写入端自己最清楚，无需读取端反推
    let head_len = block.len() as u32;
    let head_crc = crc32_of(&block);
    block.extend_from_slice(&payloads);
    // 块体长度必须在追加块尾之前拿：写 crc 后 `block.len()` 已经多了字节，
    // 直接把自述长度写成「含 crc」会让读取端的边界推算整体偏移
    let body_len = block.len() as u32;
    let block_crc = crc32_of(&block);
    block
        .write_u32::<LittleEndian>(block_crc)
        .and_then(|_| block.write_u32::<LittleEndian>(head_crc))
        .and_then(|_| block.write_u32::<LittleEndian>(head_len))
        .and_then(|_| block.write_u32::<LittleEndian>(body_len))
        .map_err(|e| StorageFailure::Io(format!("块尾写入失败: {e}")))?;
    block.extend_from_slice(&BLOCK_MAGIC);
    // 块尾字节数必须与读取端用的常量一致：两边各自写死一个数字就是双份真相，
    // 一旦调了其中一侧，全部已有 part 都会变成「读不出来的旧格式」
    debug_assert_eq!(block.len(), body_len as usize + BLOCK_TAIL_BYTES);

    let summary = BlockSummary {
        index: block_index,
        record_count: u64::from(row_count),
        compressed_bytes: block.len() as u64,
        raw_bytes,
        crc32: block_crc,
        stats: schema
            .columns
            .iter()
            .zip(stats.iter())
            .map(|(column, stat)| {
                (
                    column.name.clone(),
                    stat.min.clone().unwrap_or(FieldValue::Null),
                    stat.max.clone().unwrap_or(FieldValue::Null),
                )
            })
            .collect(),
    };
    Ok((block, summary))
}

/// 求一个块内时间列的 `[min, max]`。
fn block_time_range(rows: &[&EntityRow], column: &str) -> Option<(i64, i64)> {
    let mut values = rows.iter().filter_map(|row| row.integer(column));
    let first = values.next()?;
    Some(values.fold((first, first), |(low, high), value| {
        (low.min(value), high.max(value))
    }))
}

/// 写文件头，返回写入的字节数（调用方用它初始化块偏移游标）。
///
/// 不能拿 `BufWriter::get_ref().stream_position()` 代替：未 flush 的缓冲不计入
/// 底层句柄位置，目录里的块偏移会整体错位，读回来的就是「魔数不匹配」。
fn write_header(writer: &mut impl Write, schema: &ColumnSchema) -> StorageResult<u64> {
    let mut head: Vec<u8> = Vec::with_capacity(64);
    head.extend_from_slice(&HEADER_MAGIC);
    head.write_u16::<LittleEndian>(FORMAT_VERSION)
        .map_err(|e| StorageFailure::Io(format!("版本写入失败: {e}")))?;
    write_str(&mut head, &schema.schema_id)?;
    write_str(&mut head, &schema.table)?;
    let column_count = u16::try_from(schema.len())
        .map_err(|_| StorageFailure::Io(format!("列数 {} 超过 u16 上限", schema.len())))?;
    head.write_u16::<LittleEndian>(column_count)
        .map_err(|e| StorageFailure::Io(format!("列数写入失败: {e}")))?;
    for column in &schema.columns {
        write_str(&mut head, &column.name)?;
        head.write_u8(column.kind.tag())
            .and_then(|_| head.write_u8(u8::from(column.nullable)))
            .map_err(|e| StorageFailure::Io(format!("列声明写入失败: {e}")))?;
    }
    writer
        .write_all(&head)
        .map_err(|e| StorageFailure::Io(format!("文件头写入失败: {e}")))?;
    Ok(u64::try_from(head.len()).unwrap_or(u64::MAX))
}

/// `u32` 长度前缀 + UTF-8 原文。
fn write_str(out: &mut Vec<u8>, value: &str) -> StorageResult<()> {
    let bytes = value.as_bytes();
    let len = u32::try_from(bytes.len())
        .map_err(|_| StorageFailure::Io(format!("标识符 {} 字节超过 u32 上限", bytes.len())))?;
    out.write_u32::<LittleEndian>(len)
        .map_err(|e| StorageFailure::Io(format!("标识符长度写入失败: {e}")))?;
    out.extend_from_slice(bytes);
    Ok(())
}

/// 生效的块行数。
///
/// 三条规则都是行为而不是守卫：
/// - `0` 表示「调用方不关心」→ 取 ADR-004 实测的 [`DEFAULT_BLOCK_ROWS`]，而不是
///   往下传变成一个行一块的病态文件；
/// - 低于 [`MIN_BLOCK_ROWS`] 抬到下限（§8.2「分区粒度应避免过细」）；
/// - 上限留给 `u32` 本身（单块行数还要写进 `u32` 字段）。
pub fn effective_block_rows(target: u32) -> u32 {
    if target == 0 {
        DEFAULT_BLOCK_ROWS
    } else {
        target
    }
    .max(MIN_BLOCK_ROWS)
}

/// 写一个分块列式 part 文件并发布。
///
/// `relative_path` 相对工作区根目录（§11.6 清单口径）。目标已存在时拒绝而不是
/// 覆盖：part 是不可覆盖资产，重写会让已提交清单指向被换过的内容。
///
/// `target_block_rows` 低于 [`MIN_BLOCK_ROWS`] 时抬到下限：块固定开销（块头 +
/// 每列统计）在几行一块时比数据本身还大，§8.2「分区粒度应避免过细」的下限表达
/// 式就是这个抬升，而不是拒绝写入。
pub fn write_part(
    layout: &WorkspaceLayout,
    relative_path: &str,
    schema: &ColumnSchema,
    rows: &[EntityRow],
    target_block_rows: u32,
    _at: Timestamp,
) -> StorageResult<PartOutcome> {
    if rows.is_empty() {
        return Err(StorageFailure::Integrity(
            IntegrityTarget::RecordCount,
            format!("列式文件 {relative_path} 的输入为空，拒绝产出 0 行 part"),
        )
        .into_storage("columnar.write"));
    }
    schema.validate_rows(rows)?;
    let target = effective_block_rows(target_block_rows);
    let final_path = layout.root().join(relative_path);
    if final_path.exists() {
        return Err(StorageFailure::ImmutableReject(format!(
            "列式 part 已存在，拒绝覆盖：{relative_path}"
        ))
        .into_storage("columnar.write"));
    }
    let staged = staged_path(layout, relative_path)?;
    let time_column = detect_time_column(schema);
    let mut directory: Vec<u8> = Vec::new();
    let mut blocks: Vec<BlockSummary> = Vec::new();
    let mut record_count = 0_u64;
    let mut time_range: Option<(i64, i64)> = None;

    {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staged)
            .map_err(|e| StorageFailure::Io(format!("创建列式临时文件失败: {e}")))?;
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        // 自维护游标：目录里的 offset 必须是「相对文件开头」的真实字节位置
        let mut cursor: u64 = write_header(&mut writer, schema)?;
        for (index, chunk) in rows.chunks(target as usize).enumerate() {
            // 块内按引用访问行，避免为了 `&[&EntityRow]` 再复制一份行
            let refs: Vec<&EntityRow> = chunk.iter().collect();
            let block_index = u32::try_from(index)
                .map_err(|_| StorageFailure::Io(format!("块数 {index} 超过 u32")))?;
            let (bytes, summary) = build_block(schema, &refs, block_index)?;
            if let Some(column) = &time_column {
                if let Some(span) = block_time_range(&refs, column) {
                    time_range = Some(match time_range {
                        Some((low, high)) => (low.min(span.0), high.max(span.1)),
                        None => span,
                    });
                }
            }
            write_dir_entry(&mut directory, cursor, &bytes, &summary)?;
            writer.write_all(&bytes).map_err(|e| {
                StorageFailure::Io(format!("块写入失败: {e}")).into_storage("columnar.write")
            })?;
            cursor += bytes.len() as u64;
            record_count += summary.record_count;
            blocks.push(summary);
        }
        let dir_len = u32::try_from(directory.len())
            .map_err(|_| StorageFailure::Io("目录字节数超过 u32".to_string()))?;
        let block_count = u32::try_from(blocks.len())
            .map_err(|_| StorageFailure::Io("块数超过 u32".to_string()))?;
        // 先把不含 crc 的尾前缀算出来，再连同目录一起取 crc：
        // 只罩目录的话，record_count / block_count 被翻转就检测不出来
        let mut tail_head: Vec<u8> = Vec::with_capacity(16);
        tail_head
            .write_u64::<LittleEndian>(record_count)
            .and_then(|_| tail_head.write_u32::<LittleEndian>(block_count))
            .and_then(|_| tail_head.write_u32::<LittleEndian>(dir_len))
            .map_err(|e| StorageFailure::Io(format!("尾部写入失败: {e}")))?;
        let mut crc_input = directory.clone();
        crc_input.extend_from_slice(&tail_head);
        let footer_crc = crc32_of(&crc_input);
        writer.write_all(&directory).map_err(io_failure)?;
        writer.write_all(&tail_head).map_err(io_failure)?;
        let mut tail: Vec<u8> = Vec::with_capacity(8);
        tail.write_u32::<LittleEndian>(footer_crc)
            .map_err(|e| StorageFailure::Io(format!("尾部校验写入失败: {e}")))?;
        tail.extend_from_slice(&FOOTER_MAGIC);
        writer.write_all(&tail).map_err(io_failure)?;
        writer.flush().map_err(io_failure)?;
        let file = writer
            .into_inner()
            .map_err(|e| StorageFailure::Io(format!("列式文件句柄归还失败: {e}")))?;
        file.sync_all()
            .map_err(|e| StorageFailure::Io(format!("列式文件 fsync 失败: {e}")))?;
    }

    // 发布前回读逐块校验（ADR-004 D3 第 2 步）：坏块丢弃临时文件，不发布出去
    if let Err(error) = crate::columnar::reader::verify_file(&staged, record_count, &blocks) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }

    if let Some(parent) = final_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| StorageFailure::Io(format!("创建列式目录失败: {e}")))?;
    }
    std::fs::rename(&staged, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        StorageFailure::Io(format!("列式文件原子发布失败: {e}")).into_storage("columnar.write")
    })?;

    let checksum = hash_file(&final_path)?;
    let size_bytes = std::fs::metadata(&final_path)
        .map_err(|e| StorageFailure::Io(format!("列式文件 stat 失败: {e}")))?
        .len();
    let mut entry = DatasetFileEntry::columnar(relative_path, record_count, size_bytes, checksum);
    entry.block_count = blocks.len() as u32;
    entry.time_range = time_range;
    Ok(PartOutcome {
        entry,
        blocks,
        record_count,
    })
}

/// 目录里追加一项：`offset u64 | length u32 | rows u32 | crc32 u32`。
fn write_dir_entry(
    directory: &mut Vec<u8>,
    offset: u64,
    bytes: &[u8],
    summary: &BlockSummary,
) -> StorageResult<()> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| StorageFailure::Io(format!("单块 {} 字节超过 u32", bytes.len())))?;
    let rows = u32::try_from(summary.record_count)
        .map_err(|_| StorageFailure::Io(format!("单块 {} 行超过 u32", summary.record_count)))?;
    directory
        .write_u64::<LittleEndian>(offset)
        .and_then(|_| directory.write_u32::<LittleEndian>(length))
        .and_then(|_| directory.write_u32::<LittleEndian>(rows))
        .and_then(|_| directory.write_u32::<LittleEndian>(summary.crc32))
        .map_err(|e| StorageFailure::Io(format!("目录项写入失败: {e}")))?;
    Ok(())
}

/// `io::Error` → 存储错误（与 `reader::io_err` 同理：当 `map_err` 的函数指针用）。
#[allow(clippy::needless_pass_by_value)]
fn io_failure(e: std::io::Error) -> StorageErrorAlias {
    StorageFailure::Io(format!("{e}")).into_storage("columnar.write")
}

/// 与 [`crate::error::StorageError`] 同义，便于上面 map_err 简洁书写。
pub(crate) type StorageErrorAlias = crate::error::StorageError;

/// 临时文件路径：与最终路径同盘（都在工作区内），因此 rename 原子。
fn staged_path(layout: &WorkspaceLayout, relative_path: &str) -> StorageResult<PathBuf> {
    let name = Path::new(relative_path)
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| StorageFailure::Io(format!("列式路径没有文件名: {relative_path}")))?
        .to_string_lossy()
        .to_string();
    let staged = layout.temp().join(format!("{name}.staged"));
    if staged.exists() {
        // 上一轮崩溃留下的暂存文件不属于任何已提交清单，可安全替换
        std::fs::remove_file(&staged)
            .map_err(|e| StorageFailure::Io(format!("清理残留暂存文件失败: {e}")))?;
    }
    Ok(staged)
}

/// 流式计算文件 SHA-256（不把整个 part 载入内存，§18 内存预算）。
pub(crate) fn hash_file(path: &Path) -> StorageResult<String> {
    let mut file =
        File::open(path).map_err(|e| StorageFailure::Io(format!("打开列式文件失败: {e}")))?;
    let size = file
        .metadata()
        .map_err(|e| StorageFailure::Io(format!("列式文件 stat 失败: {e}")))?
        .len();
    let want = usize::try_from(size)
        .map_err(|_| StorageFailure::Io(format!("列式文件 {} 字节超出本机可寻址范围", size)))?;
    crate::hash::sha256_reader(want, |buffer| file.read(buffer)).map_err(|e| {
        StorageFailure::Io(format!("列式文件摘要计算失败: {e}")).into_storage("columnar.hash")
    })
}

/// 目录项字节数守卫（编译期就把布局钉住，改布局必须升 `FORMAT_VERSION`）。
const _: () = assert!(DIR_ENTRY_BYTES == 20);
