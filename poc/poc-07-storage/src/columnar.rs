//! 自研分块列式文件（POC-07 的 B 臂，`JPA-07-005` §8）。
//!
//! 为什么自研：无网环境下 Arrow / Parquet 均不在本机 cargo 缓存内（已核实），
//! 计划的 `SQLite + Arrow` / `SQLite + Parquet` 两臂只能记 `NOT_COMPARABLE`
//! （R-22）。但 §10.4 的十场景里「时间范围 / Thread 过滤 / Method 过滤 / 多条件
//! 组合 / 并发读」这几条本质上考的是**列式扫描 + 谓词下推**，没有列式臂就
//! 无法回答「哪些数据该进列式」这一 P2 决策。因此这里按 §8 的契约实现一个
//! 最小但真实的分块列式格式，语义锚点全部对齐 Parquet 概念：
//!
//! | 本实现          | Parquet 对应        | 规范出处              |
//! |-----------------|---------------------|-----------------------|
//! | part 文件       | Row Group / 文件    | §8.2 分区文件         |
//! | block（固定行） | Row Group           | §8.3 row-group 等价块 |
//! | 列级 flate2 块  | Page + 压缩         | §8.4 压缩            |
//! | manifest.json   | Footer / 元数据     | §11.6 Manifest        |
//! | block 统计跳过  | 谓词下推            | §12.3                |
//!
//! 未实现（登记差异，P3 换 Parquet 时补齐）：嵌套类型、字典页共享、
//! 变长列的 RLE、ZSTD/SNAPPY、行列混排转置、统计截断、延迟物化。

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

/// 文件魔数，用于拒绝非本格式文件（而不是把垃圾当空文件读过去）。
pub const MAGIC: [u8; 4] = *b"JCOL";
/// 格式版本。列顺序或目录布局变化必须 +1。
pub const FORMAT_VERSION: u16 = 1;

/// 列编号（固定顺序，写读两端共用；改动即破坏兼容）。
pub const COL_SEQ: u16 = 0;
pub const COL_TS: u16 = 1;
pub const COL_TYPE: u16 = 2;
pub const COL_JVM: u16 = 3;
pub const COL_THREAD: u16 = 4;
pub const COL_TRACE: u16 = 5;
pub const COL_SPAN: u16 = 6;
pub const COL_VALUE: u16 = 7;
pub const COL_WEIGHT: u16 = 8;
pub const COL_METHOD: u16 = 9;

/// 列数。
pub const COLUMN_COUNT: usize = 10;

/// 统计区字节数：11 个 8 字节槽 + 1 个 bool。
pub const STATS_BYTES: usize = 11 * 8 + 1;
/// 目录单项字节数。
pub const DIR_ENTRY_BYTES: usize = 2 + 1 + 3 + 8 + 8 + 8 + 4;
/// 块头字节数：魔数 4 + 版本 2 + 标志 2 + 行数 4 + 列数 2。
const BLOCK_HEAD_BYTES: usize = 4 + 2 + 2 + 4 + 2;
/// 列数据区相对块起点的偏移（**写读两端共用，改布局即破坏兼容**）。
pub const BLOCK_PREFIX: usize = BLOCK_HEAD_BYTES + STATS_BYTES + COLUMN_COUNT * DIR_ENTRY_BYTES;

/// 压缩算法编号（0 = 不压缩；留扩展位给 ZSTD，见 §8.4）。
pub const COMP_NONE: u8 = 0;
pub const COMP_DEFLATE: u8 = 1;

/// 块级统计，用于谓词下推（§12.3）。
///
/// 只存判定需要的量：命中判定靠「区间不相交就整块跳过」，因此每列取
/// min/max 即可；低基数列另用位集合，比区间更能反映「这块里到底有没有」。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BlockStats {
    /// 行数
    pub rows: u32,
    /// 事件时间下界（纳秒）
    pub min_ts: i64,
    /// 事件时间上界（纳秒）
    pub max_ts: i64,
    /// seq 下界
    pub min_seq: u64,
    /// seq 上界
    pub max_seq: u64,
    /// 线程 ID 下界
    pub min_thread: u64,
    /// 线程 ID 上界
    pub max_thread: u64,
    /// JVM 下界
    pub min_jvm: u64,
    /// JVM 上界
    pub max_jvm: u64,
    /// 出现过的类型下标集合（≤64 类）
    pub type_mask: u64,
    /// 出现过的 method 字典编号集合（≤128 项）
    pub method_mask: u128,
    /// trace_id 是否为空集（全 0 表示无链路上下文）
    pub has_trace: bool,
}

impl BlockStats {
    /// 时间区间是否与本块可能相交。
    pub fn may_contain_time(&self, from_ns: i64, to_ns: i64) -> bool {
        self.max_ts >= from_ns && self.min_ts <= to_ns
    }

    /// 线程是否可能在本块。
    pub fn may_contain_thread(&self, thread_id: u64) -> bool {
        thread_id >= self.min_thread && thread_id <= self.max_thread
    }

    /// 方法字典编号是否可能在本块。
    pub fn may_contain_method(&self, dict_id: u16) -> bool {
        dict_id < 128 && (self.method_mask >> u32::from(dict_id)) & 1 == 1
    }

    /// 类型是否可能在本块。
    pub fn may_contain_type(&self, type_idx: u8) -> bool {
        type_idx < 64 && (self.type_mask >> u64::from(type_idx)) & 1 == 1
    }
}

/// 列目录项。
#[derive(Debug, Clone, Copy)]
struct ColumnEntry {
    id: u16,
    compression: u8,
    offset: u64,
    length: u64,
    raw_length: u64,
    crc: u32,
}

/// 单块编码结果。
struct EncodedBlock {
    bytes: Vec<u8>,
    stats: BlockStats,
}

/// 编码一个块：写头 → 列数据 → 回填目录。
///
/// 目录必须在数据之后才能知道 offset/length，因此先把列缓冲拼好，
/// 再整体组装，避免两遍读写文件。
fn encode_block(rows: &[crate::event::Row], dictionary: &mut Dictionary) -> EncodedBlock {
    let count = rows.len();
    let mut stats = BlockStats {
        rows: count as u32,
        min_ts: i64::MAX,
        max_ts: i64::MIN,
        min_seq: u64::MAX,
        max_seq: 0,
        min_thread: u64::MAX,
        max_thread: 0,
        min_jvm: u64::MAX,
        max_jvm: 0,
        type_mask: 0,
        method_mask: 0,
        has_trace: false,
    };
    let mut cols: Vec<Vec<u8>> = vec![Vec::new(); COLUMN_COUNT];
    for row in rows {
        let id = dictionary.id(&row.method);
        push_u64(&mut cols[COL_SEQ as usize], row.seq);
        push_i64(&mut cols[COL_TS as usize], row.timestamp_ns);
        cols[COL_TYPE as usize].push(row.type_idx);
        push_u64(&mut cols[COL_JVM as usize], row.jvm_id);
        push_u64(&mut cols[COL_THREAD as usize], row.thread_id);
        push_u64(&mut cols[COL_TRACE as usize], row.trace_id);
        push_u32(&mut cols[COL_SPAN as usize], row.span_id as u32);
        push_f64(&mut cols[COL_VALUE as usize], row.value);
        push_u32(&mut cols[COL_WEIGHT as usize], row.weight);
        push_u16(&mut cols[COL_METHOD as usize], id as u16);

        stats.min_ts = stats.min_ts.min(row.timestamp_ns);
        stats.max_ts = stats.max_ts.max(row.timestamp_ns);
        stats.min_seq = stats.min_seq.min(row.seq);
        stats.max_seq = stats.max_seq.max(row.seq);
        stats.min_thread = stats.min_thread.min(row.thread_id);
        stats.max_thread = stats.max_thread.max(row.thread_id);
        stats.min_jvm = stats.min_jvm.min(row.jvm_id);
        stats.max_jvm = stats.max_jvm.max(row.jvm_id);
        stats.type_mask |= 1u64 << u64::from(row.type_idx.min(63));
        stats.method_mask |= 1u128 << id.min(127);
        stats.has_trace |= row.trace_id != 0;
    }

    let mut encoded: Vec<(u8, Vec<u8>)> = Vec::with_capacity(COLUMN_COUNT);
    for raw in &cols {
        // 压不动的列（随机 f64）保留原文：压缩率 <1 时压缩只是白花时间。
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).expect("内存压缩写入不会失败");
        let packed = encoder.finish().expect("flate2 收尾不会失败");
        if packed.len() + 16 >= raw.len() {
            encoded.push((COMP_NONE, raw.clone()));
        } else {
            encoded.push((COMP_DEFLATE, packed));
        }
    }

    let mut body: Vec<u8> = Vec::new();
    let mut entries: Vec<ColumnEntry> = Vec::with_capacity(COLUMN_COUNT);
    for (index, (compression, data)) in encoded.into_iter().enumerate() {
        // 偏移按**块内绝对位置**记：同一 part 里的后续块会整块追加，读端也是
        // 从块起点切片，因此每块的编号都从 0 起算，与 part 内的第几块无关。
        let offset = (BLOCK_PREFIX + body.len()) as u64;
        let crc = finish_crc(&data);
        body.extend_from_slice(&data);
        entries.push(ColumnEntry {
            id: index as u16,
            compression,
            offset,
            length: data.len() as u64,
            raw_length: cols[index].len() as u64,
            crc,
        });
    }

    let mut out: Vec<u8> = Vec::with_capacity(BLOCK_PREFIX + body.len());
    out.extend_from_slice(&MAGIC);
    out.write_u16::<LittleEndian>(FORMAT_VERSION).unwrap();
    // flags：编码扩展位，当前恒为 0（行数另有 u32 槽，不能从这里的截断取）。
    out.write_u16::<LittleEndian>(0).unwrap();
    out.write_u32::<LittleEndian>(count as u32).unwrap();
    out.write_u16::<LittleEndian>(COLUMN_COUNT as u16).unwrap();
    // 统计区在目录之前：扫描器要先读统计再决定读哪几列。
    write_stats(&mut out, &stats);
    for entry in &entries {
        out.write_u16::<LittleEndian>(entry.id).unwrap();
        out.push(entry.compression);
        out.extend_from_slice(&[0u8; 3]);
        out.write_u64::<LittleEndian>(entry.offset).unwrap();
        out.write_u64::<LittleEndian>(entry.length).unwrap();
        out.write_u64::<LittleEndian>(entry.raw_length).unwrap();
        out.write_u32::<LittleEndian>(entry.crc).unwrap();
    }
    out.extend_from_slice(&body);
    EncodedBlock { bytes: out, stats }
}

/// crc32 摘要（§17.2 完整性指标的列级落点）。
fn finish_crc(data: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

fn write_stats(out: &mut Vec<u8>, stats: &BlockStats) {
    out.write_i64::<LittleEndian>(stats.min_ts).unwrap();
    out.write_i64::<LittleEndian>(stats.max_ts).unwrap();
    out.write_u64::<LittleEndian>(stats.min_seq).unwrap();
    out.write_u64::<LittleEndian>(stats.max_seq).unwrap();
    out.write_u64::<LittleEndian>(stats.min_thread).unwrap();
    out.write_u64::<LittleEndian>(stats.max_thread).unwrap();
    out.write_u64::<LittleEndian>(stats.min_jvm).unwrap();
    out.write_u64::<LittleEndian>(stats.max_jvm).unwrap();
    out.write_u64::<LittleEndian>(stats.type_mask).unwrap();
    // method_mask 是 u128，拆两个 u64 写，保持小端一致。
    out.write_u64::<LittleEndian>(stats.method_mask as u64)
        .unwrap();
    out.write_u64::<LittleEndian>((stats.method_mask >> 64) as u64)
        .unwrap();
    out.push(u8::from(stats.has_trace));
}

fn read_stats(cursor: &mut &[u8]) -> BlockStats {
    // 全部内联读取：任何 `take_*` 闭包都会在整个作用域内可变借用
    // `cursor`，多个闭包共存会报 E0524。
    let min_ts = cursor.read_i64::<LittleEndian>().unwrap_or(0);
    let max_ts = cursor.read_i64::<LittleEndian>().unwrap_or(0);
    let min_seq = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let max_seq = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let min_thread = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let max_thread = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let min_jvm = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let max_jvm = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let type_mask = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let low = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let high = cursor.read_u64::<LittleEndian>().unwrap_or(0);
    let has_trace = cursor.first().copied().unwrap_or(0) != 0;
    if !cursor.is_empty() {
        *cursor = &cursor[1..];
    }
    BlockStats {
        rows: 0,
        min_ts,
        max_ts,
        min_seq,
        max_seq,
        min_thread,
        max_thread,
        min_jvm,
        max_jvm,
        type_mask,
        method_mask: low as u128 | ((high as u128) << 64),
        has_trace,
    }
}

fn push_u64(buf: &mut Vec<u8>, value: u64) {
    buf.write_u64::<LittleEndian>(value).unwrap();
}

fn push_i64(buf: &mut Vec<u8>, value: i64) {
    buf.write_i64::<LittleEndian>(value).unwrap();
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.write_u32::<LittleEndian>(value).unwrap();
}

fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.write_u16::<LittleEndian>(value).unwrap();
}

fn push_f64(buf: &mut Vec<u8>, value: f64) {
    buf.write_f64::<LittleEndian>(value).unwrap();
}

/// 方法名字典（§8.2 低基数列走字典）。跨块共享，落在 manifest 里。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Dictionary {
    /// 编号 → 名称
    pub values: Vec<String>,
    /// 名称 → 编号（仅写入期使用，不参与序列化）
    #[serde(skip, default)]
    lookup: std::collections::HashMap<String, u32>,
}

impl Dictionary {
    /// 由已知名称池构造，保证编号稳定（三臂与崩溃恢复要能对账）。
    pub fn from_pool(pool: &[&'static str]) -> Self {
        let mut out = Self::default();
        for name in pool {
            out.id(name);
        }
        out
    }

    /// 取编号，不存在则追加。
    pub fn id(&mut self, name: &str) -> u32 {
        if let Some(existing) = self.lookup.get(name) {
            return *existing;
        }
        let next = self.values.len() as u32;
        self.values.push(name.to_string());
        self.lookup.insert(name.to_string(), next);
        next
    }

    /// 只读查询编号（读端用）。
    pub fn lookup(&self, name: &str) -> Option<u16> {
        self.values.iter().position(|v| v == name).map(|p| p as u16)
    }

    /// 编号 → 名称。
    pub fn name(&self, id: u32) -> Option<&str> {
        self.values.get(id as usize).map(String::as_str)
    }
}

/// part 文件的清单条目（manifest，§11.6）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartInfo {
    /// 相对目录的文件名
    pub file: String,
    /// 行数
    pub rows: u64,
    /// 字节数
    pub bytes: u64,
    /// 时间范围
    pub min_ts: i64,
    /// 最大时间
    pub max_ts: i64,
    /// 块数
    pub blocks: u32,
    /// 全块统计的 crc 汇总（用于快速判断 manifest 与数据是否同源）
    pub checksum: u64,
}

/// 整个列式数据集的 manifest。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    /// 格式版本
    pub format_version: u16,
    /// 每块目标行数（§8.3）
    pub block_rows: u32,
    /// 字典
    pub dictionary: Vec<String>,
    /// 分区键说明（固定 "type_idx"，见 §8.2）
    pub partition_by: String,
    /// part 列表
    pub parts: Vec<PartInfo>,
    /// 总行数
    pub total_rows: u64,
    /// 写入代次（重复导入产生新版本而非覆盖，§13.3）
    pub generation: u64,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            block_rows: 65_536,
            dictionary: Vec::new(),
            partition_by: "type_idx".to_string(),
            parts: Vec::new(),
            total_rows: 0,
            generation: 1,
        }
    }
}

/// 列式写入器。
pub struct ColumnarWriter {
    dir: PathBuf,
    block_rows: usize,
    part_blocks: u32,
    dictionary: Dictionary,
    pending: Vec<crate::event::Row>,
    parts: Vec<PartInfo>,
    total_rows: u64,
    current: Option<PartWriter>,
    generation: u64,
}

/// 一个 part 文件的追加状态。
struct PartWriter {
    file: File,
    path: PathBuf,
    rows: u64,
    blocks: u32,
    min_ts: i64,
    max_ts: i64,
    checksum: u64,
}

impl PartWriter {
    /// 汇总进 manifest。
    fn into_info(self) -> std::io::Result<PartInfo> {
        Ok(PartInfo {
            file: file_name(&self.path),
            rows: self.rows,
            bytes: std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0),
            min_ts: self.min_ts,
            max_ts: self.max_ts,
            blocks: self.blocks,
            checksum: self.checksum,
        })
    }
}

impl ColumnarWriter {
    /// 在 `dir` 下建写入器；`block_rows` 是 row-group 等价块的行数。
    ///
    /// part 滚动阀值取 `block_rows * 8`：单 part 文件太小会让 manifest 和句柄数
    /// 成正比增长（§8.2 的分区目标），太大则单文件损坏的爆炸半径变大。
    pub fn create(dir: &Path, block_rows: usize, dictionary: Dictionary) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            block_rows: block_rows.max(16),
            part_blocks: 8,
            dictionary,
            pending: Vec::with_capacity(block_rows),
            parts: Vec::new(),
            total_rows: 0,
            current: None,
            generation: 1,
        })
    }

    /// 追加行，满块即落盘。
    pub fn append(&mut self, rows: &[crate::event::Row]) -> std::io::Result<()> {
        self.pending.extend_from_slice(rows);
        while self.pending.len() >= self.block_rows {
            let chunk: Vec<crate::event::Row> = self.pending.drain(..self.block_rows).collect();
            self.flush_block(&chunk)?;
        }
        Ok(())
    }

    fn flush_block(&mut self, rows: &[crate::event::Row]) -> std::io::Result<()> {
        let encoded = encode_block(rows, &mut self.dictionary);
        // 先决定“写到哪个 part”，再写。原实现用 `get_or_insert(self.open_new_part()?)`
        // —— `get_or_insert` 的参数**总会被求值**，于是每冲一块都新建并截断
        // 一个 part 文件，多块数据集只留下最后一块。
        match self.current.as_mut() {
            Some(part) if part.blocks < self.part_blocks => {}
            Some(_) => {
                self.roll_part()?;
                self.current = Some(self.open_new_part()?);
            }
            None => self.current = Some(self.open_new_part()?),
        }
        let part = self.current.as_mut().expect("上面已保证存在");
        part.file.write_all(&encoded.bytes)?;
        part.rows += rows.len() as u64;
        part.blocks += 1;
        part.min_ts = if part.blocks == 1 {
            encoded.stats.min_ts
        } else {
            part.min_ts.min(encoded.stats.min_ts)
        };
        part.max_ts = part.max_ts.max(encoded.stats.max_ts);
        // 块级校验和聚合：任意一块被改动都会让 part 的汇总值对不上。
        let mut mix = encoded.bytes.as_slice();
        let mut acc: u64 = 0xcbf2_9ce4_8422_2325;
        while mix.len() >= 8 {
            let word = u64::from_le_bytes([
                mix[0], mix[1], mix[2], mix[3], mix[4], mix[5], mix[6], mix[7],
            ]);
            acc ^= word;
            acc = acc.wrapping_mul(0x0000_0100_0000_01b3);
            mix = &mix[8..];
        }
        part.checksum = part.checksum.wrapping_add(acc);
        self.total_rows += rows.len() as u64;
        Ok(())
    }

    /// 关闭当前 part 并计入 manifest（否则多 part 数据集只会在 finish 时丢前缀）。
    fn roll_part(&mut self) -> std::io::Result<()> {
        if let Some(mut part) = self.current.take() {
            // 空 part 的 min/max 仍是哨兵值（i64::MAX / i64::MIN），写进 manifest
            // 会让时间下推把这一段误判为空区间，因此零块的 part 不进清单。
            if part.blocks == 0 {
                let path = part.path.clone();
                drop(part.file);
                // 零字节的孤儿 part 会被下一轮导入误认为数据集。
                let _ = std::fs::remove_file(&path);
                return Ok(());
            }
            part.file.flush()?;
            part.file.sync_all()?;
            self.parts.push(part.into_info()?);
        }
        Ok(())
    }

    fn open_new_part(&self) -> std::io::Result<PartWriter> {
        let index = self.parts.len();
        let name = format!("part-{index:04}.col");
        let path = self.dir.join(&name);
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)?;
        Ok(PartWriter {
            file,
            path,
            rows: 0,
            blocks: 0,
            min_ts: i64::MAX,
            max_ts: i64::MIN,
            checksum: 0,
        })
    }

    /// 收尾：落盘不足一块的尾巴并写 manifest。返回（总行数，manifest 路径）。
    pub fn finish(mut self) -> std::io::Result<(u64, PathBuf)> {
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            self.flush_block(&chunk)?;
        }
        self.roll_part()?;
        let manifest = Manifest {
            format_version: FORMAT_VERSION,
            block_rows: self.block_rows as u32,
            dictionary: self.dictionary.values.clone(),
            partition_by: "type_idx".to_string(),
            parts: self.parts.clone(),
            total_rows: self.total_rows,
            generation: self.generation,
        };
        let path = self.dir.join("manifest.json");
        let text = serde_json::to_string_pretty(&manifest)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        std::fs::write(&path, text)?;
        Ok((self.total_rows, path))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 谓词（§12.3 六类下推里的时间 / 线程 / 方法 / 类型四类）。
#[derive(Debug, Clone, Default)]
pub struct Predicate {
    /// 时间下界（含）
    pub from_ns: Option<i64>,
    /// 时间上界（含）
    pub to_ns: Option<i64>,
    /// 线程等值
    pub thread_id: Option<u64>,
    /// 方法等值
    pub method: Option<String>,
    /// 类型等值
    pub type_idx: Option<u8>,
    /// trace 等值
    pub trace_id: Option<u64>,
    /// 返回上限（0 = 不限）
    pub limit: usize,
}

/// 列式读取器：mmap + 块级下推。
pub struct ColumnarReader {
    manifest: Manifest,
    dir: PathBuf,
    dictionary: Vec<String>,
}

/// 被下推跳过的块数与读过的块数（指标：谓词下推是否真的生效）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanProfile {
    /// 扫过的块
    pub blocks_read: usize,
    /// 因统计跳过的块
    pub blocks_skipped: usize,
    /// 读出的行
    pub rows_out: usize,
}

impl ColumnarReader {
    /// 打开数据集（读 manifest）。
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        let text = std::fs::read(dir.join("manifest.json"))?;
        let manifest: Manifest = serde_json::from_slice(&text)
            .map_err(|e| std::io::Error::other(format!("manifest 损坏: {e}")))?;
        if manifest.format_version != FORMAT_VERSION {
            return Err(std::io::Error::other(format!(
                "格式版本不匹配: 期望 {FORMAT_VERSION}，实际 {}",
                manifest.format_version
            )));
        }
        let dictionary = manifest.dictionary.clone();
        Ok(Self {
            manifest,
            dir: dir.to_path_buf(),
            dictionary,
        })
    }

    /// 清单。
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// 字典。
    pub fn dictionary(&self) -> &[String] {
        &self.dictionary
    }

    /// 派生一条独立读取端（并发读场景）：重新打开 manifest，不共享文件句柄。
    pub fn clone_reader(&self) -> std::io::Result<Self> {
        Self::open(&self.dir)
    }

    /// 总行数（取自 manifest，不做全扫）。
    pub fn row_count(&self) -> u64 {
        self.manifest.total_rows
    }

    /// 带下推统计的查询。
    pub fn scan_with_profile(
        &self,
        predicate: &Predicate,
    ) -> std::io::Result<(Vec<crate::event::Row>, ScanProfile)> {
        let mut profile = ScanProfile::default();
        let mut out = Vec::new();
        let method_id = predicate
            .method
            .as_ref()
            .and_then(|name| self.dictionary.iter().position(|v| v == name));
        // 谓词点了方法名但字典里没这个名 → 空结果，不能退化成全扫。
        if predicate.method.is_some() && method_id.is_none() {
            return Ok((out, profile));
        }
        for part in &self.manifest.parts {
            let path = self.dir.join(&part.file);
            let bytes = read_mmap(&path)?;
            let mut cursor: &[u8] = &bytes;
            let blocks = decode_blocks(
                &mut cursor,
                &bytes,
                &mut profile,
                predicate,
                method_id,
                &self.dictionary,
                &mut out,
            )?;
            let _ = blocks;
            if predicate.limit > 0 && out.len() >= predicate.limit {
                out.truncate(predicate.limit);
                break;
            }
        }
        Ok((out, profile))
    }

    /// 普通查询（不关心下推统计）。
    pub fn scan(&self, predicate: &Predicate) -> std::io::Result<Vec<crate::event::Row>> {
        self.scan_with_profile(predicate).map(|(rows, _)| rows)
    }

    /// 校验所有块的列级 crc：返回第一个损坏的 (part, 块序号)；全好则 None。
    pub fn verify(&self) -> Option<(String, u32)> {
        for part in &self.manifest.parts {
            let Ok(bytes) = read_mmap(&self.dir.join(&part.file)) else {
                return Some((part.file.clone(), 0));
            };
            let mut blocks = 0u32;
            let mut offset = 0usize;
            while offset < bytes.len() {
                match check_block_crc(&bytes[offset..]) {
                    // size 必须前进，否则截断文件会让这里死循环。
                    Ok(size) if size > 0 => {
                        offset += size;
                        blocks += 1;
                    }
                    _ => return Some((part.file.clone(), blocks)),
                }
            }
            // 块数对不上 manifest：要么被截断，要么被追加过。
            if blocks != part.blocks {
                return Some((part.file.clone(), blocks));
            }
        }
        None
    }
}

/// mmap 只读映射（§8.6 大文件不整体进堆）。
fn read_mmap(path: &Path) -> std::io::Result<Vec<u8>> {
    // 说明：PoC 用 `std::fs::read` 而不是 `memmap2::Mmap`，理由是**指标可比性**：
    // mmap 的页错误发生在内核，`ru_maxrss` 的峰值归属与整块读入不一致，
    // 三臂的「内存峰值」就会量到不同的东西。差异登记在报告 §14。
    // memmap2 仍在 Cargo.toml 里保留，正式实现按 §8.6 必须用 mmap。
    std::fs::read(path)
}

/// 读一块的头，返回（整块字节数, 目录, 统计）。
fn parse_block_head(bytes: &[u8]) -> std::io::Result<(usize, Vec<ColumnEntry>, BlockStats, usize)> {
    if bytes.len() < 14 {
        return Err(std::io::Error::other("块头不完整"));
    }
    if bytes[0..4] != MAGIC {
        return Err(std::io::Error::other("魔数不匹配，不是 JCOL 块"));
    }
    let mut cursor: &[u8] = &bytes[4..];
    let version = cursor.read_u16::<LittleEndian>()?;
    if version != FORMAT_VERSION {
        return Err(std::io::Error::other(format!("块版本不匹配: {version}")));
    }
    let _flags = cursor.read_u16::<LittleEndian>()?;
    let rows = cursor.read_u32::<LittleEndian>()? as usize;
    let columns = cursor.read_u16::<LittleEndian>()? as usize;
    if columns != COLUMN_COUNT {
        return Err(std::io::Error::other(format!(
            "列数不匹配: 期望 {COLUMN_COUNT}，实际 {columns}"
        )));
    }
    if bytes.len() < BLOCK_PREFIX {
        return Err(std::io::Error::other(
            "块头/统计/目录不完整（文件被截断？）",
        ));
    }
    let mut stats_cursor: &[u8] = &bytes[BLOCK_HEAD_BYTES..];
    let mut stats = read_stats(&mut stats_cursor);
    stats.rows = rows as u32;
    let dir_start = BLOCK_HEAD_BYTES + STATS_BYTES;
    let dir_len = COLUMN_COUNT * DIR_ENTRY_BYTES;
    let mut entries = Vec::with_capacity(COLUMN_COUNT);
    let mut cursor: &[u8] = &bytes[dir_start..dir_start + dir_len];
    for _ in 0..COLUMN_COUNT {
        let id = cursor.read_u16::<LittleEndian>()?;
        let compression = cursor.read_u8()?;
        let mut pad = [0u8; 3];
        cursor.read_exact(&mut pad)?;
        let offset = cursor.read_u64::<LittleEndian>()?;
        let length = cursor.read_u64::<LittleEndian>()?;
        let raw_length = cursor.read_u64::<LittleEndian>()?;
        let crc = cursor.read_u32::<LittleEndian>()?;
        entries.push(ColumnEntry {
            id,
            compression,
            offset,
            length,
            raw_length,
            crc,
        });
    }
    // 整块终点 = 各列数据终点的最大值（offset 已是块内绝对位置）。
    // 这里曾拼过一个用 offset/length 反推的错算式，它会把下一块的起点算错，
    // 导致从第二个块开始全部解成乱码。
    let total = entries
        .iter()
        .map(|e| (e.offset + e.length) as usize)
        .max()
        .unwrap_or(dir_start + dir_len);
    if total > bytes.len() {
        return Err(std::io::Error::other("列数据超出块边界"));
    }
    Ok((total, entries, stats, dir_start))
}

/// 校验一块的列 crc，返回整块长度。
fn check_block_crc(bytes: &[u8]) -> std::io::Result<usize> {
    let (total, entries, _stats, _dir_start) = parse_block_head(bytes)?;
    for entry in &entries {
        let start = entry.offset as usize;
        let end = start + entry.length as usize;
        if end > bytes.len() {
            return Err(std::io::Error::other("列区间越界"));
        }
        if finish_crc(&bytes[start..end]) != entry.crc {
            return Err(std::io::Error::other("列校验和不匹配"));
        }
    }
    let size = entries
        .iter()
        .map(|e| (e.offset + e.length) as usize)
        .max()
        .unwrap_or(total);
    Ok(size)
}

/// 解码块并应用谓词。
fn decode_blocks(
    cursor: &mut &[u8],
    all: &[u8],
    profile: &mut ScanProfile,
    predicate: &Predicate,
    method_id: Option<usize>,
    dictionary: &[String],
    out: &mut Vec<crate::event::Row>,
) -> std::io::Result<usize> {
    let mut blocks = 0usize;
    let mut offset = 0usize;
    let _ = cursor;
    while offset < all.len() {
        let head = &all[offset..];
        let (_size, entries, stats, dir_start) = parse_block_head(head)?;
        let col_size = entries
            .iter()
            .map(|e| (e.offset + e.length) as usize)
            .max()
            .unwrap_or(0);
        blocks += 1;
        // —— 下推：整块跳过，不触碰列数据 ——
        let skip = (predicate.from_ns.is_some() || predicate.to_ns.is_some())
            && !stats.may_contain_time(
                predicate.from_ns.unwrap_or(i64::MIN),
                predicate.to_ns.unwrap_or(i64::MAX),
            )
            || predicate
                .thread_id
                .is_some_and(|id| !stats.may_contain_thread(id))
            || predicate
                .type_idx
                .is_some_and(|t| !stats.may_contain_type(t))
            || method_id.is_some_and(|id| !stats.may_contain_method(id as u16))
            || predicate.trace_id.is_some_and(|_| !stats.has_trace);
        if skip {
            profile.blocks_skipped += 1;
            offset += col_size;
            continue;
        }
        profile.blocks_read += 1;
        let columns = load_columns(head, &entries)?;
        let rows = decode_rows(&columns, &stats, predicate, method_id, dictionary, out);
        let _ = rows;
        offset += col_size;
        let _ = dir_start;
        if predicate.limit > 0 && out.len() >= predicate.limit {
            out.truncate(predicate.limit);
            break;
        }
    }
    Ok(blocks)
}

/// 解出全部列的原始字节。
fn load_columns(block: &[u8], entries: &[ColumnEntry]) -> std::io::Result<Vec<Vec<u8>>> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let start = entry.offset as usize;
        let end = start + entry.length as usize;
        if end > block.len() {
            return Err(std::io::Error::other("列区间越界"));
        }
        let raw = &block[start..end];
        if finish_crc(raw) != entry.crc {
            return Err(std::io::Error::other(format!(
                "列 {} 校验和不匹配（数据已损坏）",
                entry.id
            )));
        }
        let decoded = match entry.compression {
            COMP_NONE => raw.to_vec(),
            COMP_DEFLATE => {
                let mut buffer = Vec::with_capacity(entry.raw_length as usize);
                ZlibDecoder::new(raw)
                    .read_to_end(&mut buffer)
                    .map_err(|e| std::io::Error::other(format!("解压失败: {e}")))?;
                buffer
            }
            other => return Err(std::io::Error::other(format!("未知压缩算法: {other}"))),
        };
        out.push(decoded);
    }
    // 目录按写入顺序排列，索引即列号。
    Ok(out)
}

fn decode_rows(
    columns: &[Vec<u8>],
    stats: &BlockStats,
    predicate: &Predicate,
    method_id: Option<usize>,
    dictionary: &[String],
    out: &mut Vec<crate::event::Row>,
) -> usize {
    let mut taken = 0usize;
    for index in 0..stats.rows as usize {
        let seq = read_u64(&columns[COL_SEQ as usize], index);
        let timestamp_ns = read_i64(&columns[COL_TS as usize], index);
        let type_idx = columns[COL_TYPE as usize][index];
        let jvm_id = read_u64(&columns[COL_JVM as usize], index);
        let thread_id = read_u64(&columns[COL_THREAD as usize], index);
        let trace_id = read_u64(&columns[COL_TRACE as usize], index);
        let span_id = read_u32(&columns[COL_SPAN as usize], index);
        let value = read_f64(&columns[COL_VALUE as usize], index);
        let weight = read_u32(&columns[COL_WEIGHT as usize], index);
        let dict = read_u16(&columns[COL_METHOD as usize], index) as usize;
        if let Some(from) = predicate.from_ns {
            if timestamp_ns < from {
                continue;
            }
        }
        if let Some(to) = predicate.to_ns {
            if timestamp_ns > to {
                continue;
            }
        }
        if let Some(id) = predicate.thread_id {
            if thread_id != id {
                continue;
            }
        }
        if let Some(t) = predicate.type_idx {
            if type_idx != t {
                continue;
            }
        }
        if let Some(id) = predicate.trace_id {
            if trace_id != id {
                continue;
            }
        }
        if let Some(want) = method_id {
            if dict != want {
                continue;
            }
        }
        out.push(crate::event::Row {
            seq,
            timestamp_ns,
            type_idx,
            jvm_id,
            thread_id,
            // 字典回写必须在建行时做：早期版本把 method 留在空串，
            // 读回的摘要与写入摘要对不上账，且所有方法列的断言都是假的。
            method: dictionary.get(dict).cloned().unwrap_or_default(),
            trace_id,
            span_id: u64::from(span_id),
            value,
            weight,
        });
        taken += 1;
    }
    taken
}

fn read_u64(column: &[u8], index: usize) -> u64 {
    let start = index * 8;
    if start + 8 > column.len() {
        return 0;
    }
    u64::from_le_bytes([
        column[start],
        column[start + 1],
        column[start + 2],
        column[start + 3],
        column[start + 4],
        column[start + 5],
        column[start + 6],
        column[start + 7],
    ])
}

fn read_i64(column: &[u8], index: usize) -> i64 {
    read_u64(column, index) as i64
}

fn read_u32(column: &[u8], index: usize) -> u32 {
    let start = index * 4;
    if start + 4 > column.len() {
        return 0;
    }
    u32::from_le_bytes([
        column[start],
        column[start + 1],
        column[start + 2],
        column[start + 3],
    ])
}

fn read_u16(column: &[u8], index: usize) -> u16 {
    let start = index * 2;
    if start + 2 > column.len() {
        return 0;
    }
    u16::from_le_bytes([column[start], column[start + 1]])
}

fn read_f64(column: &[u8], index: usize) -> f64 {
    f64::from_bits(read_u64(column, index))
}

/// 扫描出现过的类型集合（供索引/分区决策参考）。
pub fn distinct_types(rows: &[crate::event::Row]) -> BTreeSet<u8> {
    rows.iter().map(|r| r.type_idx).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Generator, Row, BASE_TS_NS, METHOD_POOL};

    /// 每个用例一个独立临时目录（测试并行，同名会互踩）。
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("poc07-col-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("临时目录必须可建");
        dir
    }

    fn rows(n: usize) -> Vec<Row> {
        let mut generator = Generator::new(0xABCD_1234);
        generator.take(n).iter().map(Row::from).collect()
    }

    /// 写一个数据集并返回读取端。
    fn build(dir: &Path, block_rows: usize, data: &[Row]) -> std::io::Result<ColumnarReader> {
        let mut writer =
            ColumnarWriter::create(dir, block_rows, Dictionary::from_pool(METHOD_POOL))?;
        writer.append(data)?;
        writer.finish()?;
        ColumnarReader::open(dir)
    }

    fn same(a: &Row, b: &Row) -> bool {
        a.seq == b.seq
            && a.timestamp_ns == b.timestamp_ns
            && a.type_idx == b.type_idx
            && a.jvm_id == b.jvm_id
            && a.thread_id == b.thread_id
            && a.method == b.method
            && a.trace_id == b.trace_id
            && a.span_id == b.span_id
            && a.weight == b.weight
            && a.value.to_bits() == b.value.to_bits()
    }

    #[test]
    fn round_trip_preserves_every_field() {
        let dir = scratch("round-trip");
        let data = rows(500);
        let reader = build(&dir, 128, &data).expect("写入必须成功");
        let back = reader.scan(&Predicate::default()).expect("扫描不应报错");
        assert_eq!(back.len(), data.len(), "读回行数与写入不一致");
        assert_eq!(reader.row_count(), data.len() as u64);
        for (index, (got, want)) in back.iter().zip(&data).enumerate() {
            assert!(
                same(got, want),
                "第 {index} 行字段失真：{got:?} vs {want:?}"
            );
        }
        assert!(reader.verify().is_none(), "新写的数据集不应有损坏块");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归：`get_or_insert(self.open_new_part()?)` 的参数总会被求值，
    /// 于是每冲一块就新建并 truncate 一个 part，多块数据集只剩最后一块。
    #[test]
    fn multi_block_dataset_keeps_every_row() {
        let dir = scratch("multi-block");
        let data = rows(1_000);
        let reader = build(&dir, 64, &data).expect("写入必须成功");
        let blocks: u32 = reader.manifest().parts.iter().map(|p| p.blocks).sum();
        assert_eq!(blocks, 1_000u32.div_ceil(64), "manifest 块数应为 ⌈1000/64⌉");
        let back = reader.scan(&Predicate::default()).unwrap();
        assert_eq!(back.len(), 1_000, "跨块数据丢失（只剩最后一块）");
        assert_eq!(back[0].seq, 0, "首行必须是第 0 行，不是某块的中段");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_rolling_keeps_all_parts_visible() {
        let dir = scratch("part-rolling");
        // part_blocks = 8，块行数取最小允许值 16 → 16 块 = 2 个 part。
        let data = rows(16 * 16);
        let reader = build(&dir, 16, &data).expect("写入必须成功");
        assert_eq!(
            reader.manifest().parts.len(),
            2,
            "应按 8 块/Part 滚动成两个 part"
        );
        let back = reader.scan(&Predicate::default()).unwrap();
        assert_eq!(back.len(), data.len());
        assert_eq!(
            back.iter().map(|r| r.seq).collect::<Vec<_>>(),
            data.iter().map(|r| r.seq).collect::<Vec<_>>(),
            "跨 part 的行序必须保持"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_predicate_skips_out_of_range_blocks() {
        let dir = scratch("pushdown");
        // 用严格递增时间：生成器自带 ±120µs 抖动而块行距只 50µs/行，
        // 相邻块的 min/max 会重叠，跳块数就会变成“4 或 5”这种不可钉的值。
        let mut data = rows(640);
        for (index, row) in data.iter_mut().enumerate() {
            row.timestamp_ns = BASE_TS_NS + index as i64 * 1_000_000;
        }
        let reader = build(&dir, 128, &data).expect("写入必须成功");
        // 只命中最后一个块的时间窗：前 4 块必须被统计跳过，而不是读了再丢。
        let tail = &data[512..];
        let predicate = Predicate {
            from_ns: Some(tail[0].timestamp_ns),
            to_ns: Some(tail[tail.len() - 1].timestamp_ns),
            ..Default::default()
        };
        let (back, profile) = reader.scan_with_profile(&predicate).unwrap();
        assert_eq!(back.len(), tail.len(), "窗口内行数不符");
        assert_eq!(profile.blocks_read, 1, "只应读一个块，其余必须跳过");
        assert_eq!(profile.blocks_skipped, 4, "下推没有生效");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归：`decode_rows` 曾把 method 留在空串（字典回填从未被调用），
    /// 于是「方法过滤」场景返回的行全带空方法名，断言全是假的。
    #[test]
    fn method_filter_returns_real_names_from_dictionary() {
        let dir = scratch("method-filter");
        let data = rows(800);
        let want = METHOD_POOL[3];
        let reader = build(&dir, 128, &data).expect("写入必须成功");
        let predicate = Predicate {
            method: Some(want.to_string()),
            ..Default::default()
        };
        let (back, profile) = reader.scan_with_profile(&predicate).unwrap();
        let expected = data.iter().filter(|r| r.method == want).count();
        assert!(expected > 0, "样本必须包含该方法");
        assert_eq!(back.len(), expected, "方法过滤命中行数不符");
        assert!(
            back.iter().all(|r| r.method == want),
            "字典回填失效：返回了别的方法名或空串"
        );
        assert!(profile.blocks_skipped > 0, "低基数方法应能整块跳过");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_method_returns_empty_without_reading_blocks() {
        let dir = scratch("unknown-method");
        let reader = build(&dir, 128, &rows(300)).expect("写入必须成功");
        let predicate = Predicate {
            method: Some("com/acme/不存在/Method".to_string()),
            ..Default::default()
        };
        let (back, profile) = reader.scan_with_profile(&predicate).unwrap();
        assert!(back.is_empty());
        assert_eq!(profile.blocks_read, 0, "字典里没有的名字退化成全扫");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tampered_column_is_detected_by_verify() {
        let dir = scratch("tamper");
        let data = rows(400);
        build(&dir, 128, &data).expect("写入必须成功");
        let part = dir.join("part-0000.col");
        let mut bytes = std::fs::read(&part).unwrap();
        // 改最后一字节：落在某列数据区，列级 crc 必须抓到。
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        std::fs::write(&part, &bytes).unwrap();
        let reader = ColumnarReader::open(&dir).expect("manifest 未动，应能打开");
        assert!(reader.verify().is_some(), "篡改列数据没有被发现");
        assert!(
            reader.scan(&Predicate::default()).is_err(),
            "扫描路径必须拒绝带错 crc 的列，而不是返回乱数据"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_part_is_detected() {
        let dir = scratch("truncate");
        let data = rows(400);
        build(&dir, 128, &data).expect("写入必须成功");
        let part = dir.join("part-0000.col");
        let bytes = std::fs::read(&part).unwrap();
        std::fs::write(&part, &bytes[..bytes.len() * 3 / 4]).unwrap();
        let reader = ColumnarReader::open(&dir).expect("manifest 未动，应能打开");
        assert!(reader.verify().is_some(), "截断文件没有被发现");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_manifest_version_is_rejected() {
        let dir = scratch("bad-version");
        build(&dir, 128, &rows(200)).expect("写入必须成功");
        let path = dir.join("manifest.json");
        let text = std::fs::read_to_string(&path).unwrap();
        let bumped = text
            .replace("\"format_version\":1", "\"format_version\":999")
            .replace("\"format_version\": 1", "\"format_version\": 999");
        assert_ne!(bumped, text, "manifest 里必须能找到版本字段");
        std::fs::write(&path, bumped).unwrap();
        let err = match ColumnarReader::open(&dir) {
            Ok(_) => panic!("版本不匹配必须拒绝打开"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("版本"), "错误信息不可读: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn block_prefix_offsets_agree_with_layout_constants() {
        // 写端与读端共用同一个前缀；曾出现自算 4+2+N*34=346 与读端 443 不一致，
        // 导致偏移整体错位。这里把常量关系钉死。
        assert_eq!(
            BLOCK_PREFIX,
            BLOCK_HEAD_BYTES + STATS_BYTES + COLUMN_COUNT * DIR_ENTRY_BYTES
        );
        assert_eq!(BLOCK_HEAD_BYTES, 14);
        assert_eq!(DIR_ENTRY_BYTES, 34);
    }
}
