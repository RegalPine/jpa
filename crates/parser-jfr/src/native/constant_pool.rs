//! 常量池与 checkpoint 链（§6.2 第 4 项）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.ChunkParser.fillConstantPools()` +
//! `ConstantLookup` + `ConstantMap`。二进制布局（自 `constantPoolPosition` 起，
//! 沿 **负 delta** 回溯到本 chunk 起点）：
//!
//! ```text
//! checkpoint: size(varint) typeId(varint=1) timestamp(varint) duration(varint)
//!             delta(varint) flush(boolean) poolCount(int)
//!   poolCount 个池: typeId(varint) count(int>0)
//!     count 个条目: key(varint) value(按 typeId 的 metadata 定义解读)
//! 断言: 每块读完必须满足 position == blockStart + size
//! ```
//!
//! 三条**只看格式说明容易漏掉、必须照实现**的规则：
//! 1. `delta` 指向**下一个更旧**的 checkpoint（实测为负），最旧一块 `delta == 0`
//!    终止链路；这是全格式里唯一的 delta 语义（计划 §2 猜的「事件字段差分」不存在）。
//! 2. 跨 chunk 键复用：Java 的 `getPreviousResolved(key)` 命中时会
//!    `parser.skip(input)` 并沿用**上一 chunk 的值**。本实现照做并计数，
//!    一旦字节里的新值与沿用值不同就记 `carried_conflicts`（可观测的分歧点）。
//! 3. 同 chunk 内重复键：Java 边回溯边 `put`，因此**更旧块的胜出**。本实现取
//!    语义更正确的「新值胜出」，同时把受影响键数与值不一致数如实上报，交由
//!    与 `jfr print` 的对照验证判定是否需要复刻参考实现的顺序。

use std::collections::HashMap;

use super::fields::{self, FieldStats};
use super::metadata::Metadata;
use super::value::Value;
use super::ChunkHeader;
use super::{Error, Input, Result, CHECKPOINT_TYPE_ID};

/// checkpoint 链长度上限（损坏文件兜底；GD-001 实测 135 块）。
pub const MAX_CHAIN_BLOCKS: usize = 100_000;
/// 引用消解的最大轮数（正常一轮即可）。
pub const RESOLVE_ROUNDS: usize = 3;

/// 池中一个键的值与来源信息。
#[derive(Debug, Clone)]
pub struct Entry {
    pub value: Value,
    /// 该值来自第几个 chunk（0 起），用于区分「跨 chunk 复用」与「同 chunk 覆盖」。
    pub epoch: u32,
    /// 所在 checkpoint 的绝对偏移（§6.5 可追溯定位）。
    pub block_position: usize,
    /// 该键在同一 chunk 内被再次写入的次数。
    pub duplicates_in_chunk: u32,
    /// 重复写入时字节里的值与已存值不同。
    pub conflict: bool,
}

/// 一块 checkpoint 的结构摘要（golden 层与报告用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockInfo {
    pub position: usize,
    pub size: u64,
    pub timestamp_ticks: i64,
    pub duration_ticks: i64,
    pub delta: i64,
    pub flush: bool,
    /// (池类型 id, 类型名, 条目数)
    pub pools: Vec<(u64, String, u64)>,
}

/// 池填充累计统计。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PoolStats {
    pub blocks: u64,
    pub pools: u64,
    pub entries: u64,
    pub duplicate_keys_in_chunk: u64,
    pub duplicate_conflicts_in_chunk: u64,
    pub cross_chunk_reuse: u64,
    pub carried_conflicts: u64,
    pub flush_checkpoints: u64,
    pub pending_before: u64,
    pub pending_fixed: u64,
    pub pending_left: u64,
}

/// 跨 chunk 累积的常量池集合。
#[derive(Debug, Default, Clone)]
pub struct Pools {
    tables: HashMap<u64, HashMap<u64, Entry>>,
    pub stats: PoolStats,
    pub field_stats: FieldStats,
    epoch: u32,
}

/// 值树内的定位步骤。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Field(usize),
    Index(usize),
}

impl Pools {
    /// 开始一个新 chunk：后续写入的 epoch 递增。
    pub fn begin_chunk(&mut self, epoch: u32) {
        self.epoch = epoch;
    }

    pub fn entry(&self, type_id: u64, key: u64) -> Option<&Entry> {
        self.tables.get(&type_id).and_then(|m| m.get(&key))
    }

    pub fn value(&self, type_id: u64, key: u64) -> Option<&Value> {
        self.entry(type_id, key).map(|e| &e.value)
    }

    /// 字符串池查询：只有 `Str` 才算解析成功（结构体/未解析一律 `None`）。
    pub fn string(&self, type_id: u64, key: u64) -> Option<String> {
        match self.value(type_id, key) {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        }
    }

    pub fn pool_size(&self, type_id: u64) -> usize {
        self.tables.get(&type_id).map_or(0, HashMap::len)
    }

    /// 某池已写入的键（升序）。报告里的池抽样与枚举池定性要用。
    pub fn keys(&self, type_id: u64) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .tables
            .get(&type_id)
            .map(|m| m.keys().copied().collect())
            .unwrap_or_default();
        v.sort_unstable();
        v
    }

    /// 已建池的类型 id（升序，报告输出稳定）。
    pub fn pool_ids(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.tables.keys().copied().collect();
        v.sort_unstable();
        v
    }

    pub fn total_entries(&self) -> usize {
        self.tables.values().map(|m| m.len()).sum()
    }

    /// 直接插入（单测与合成数据用）。
    pub fn insert(&mut self, type_id: u64, key: u64, epoch: u32, value: Value) {
        self.tables.entry(type_id).or_default().insert(
            key,
            Entry {
                value,
                epoch,
                block_position: 0,
                duplicates_in_chunk: 0,
                conflict: false,
            },
        );
    }

    /// 池填充期间的写入，落实上文规则 2/3。
    fn put_during_fill(&mut self, type_id: u64, key: u64, block_position: usize, value: Value) {
        let table = self.tables.entry(type_id).or_default();
        match table.get_mut(&key) {
            Some(existing) => {
                let differs = existing.value != value;
                if existing.epoch <= self.epoch {
                    if existing.epoch == self.epoch {
                        // 同 chunk 内重复（更早/更晚的块也写了这个键）
                        existing.duplicates_in_chunk += 1;
                        self.stats.duplicate_keys_in_chunk += 1;
                        if differs {
                            existing.conflict = true;
                            self.stats.duplicate_conflicts_in_chunk += 1;
                        }
                    } else {
                        // 跨 chunk 复用：参考实现会 skip 字节并沿用旧值
                        self.stats.cross_chunk_reuse += 1;
                        if differs {
                            self.stats.carried_conflicts += 1;
                        }
                        return;
                    }
                }
                if existing.epoch == self.epoch {
                    // 语义取新值
                    existing.value = value;
                    existing.block_position = block_position;
                }
            }
            None => {
                table.insert(
                    key,
                    Entry {
                        value,
                        epoch: self.epoch,
                        block_position,
                        duplicates_in_chunk: 0,
                        conflict: false,
                    },
                );
            }
        }
    }

    /// 沿 checkpoint 链填充本 chunk 的常量池。
    pub fn fill(
        &mut self,
        buf: &[u8],
        header: &ChunkHeader,
        md: &Metadata,
    ) -> Result<Vec<BlockInfo>> {
        // 字段统计必须在 `fill` 内外都可见，但 `read_value` 同时需要 `&Pools`（查池）：
        // 同一条语句里 `&*self` 与 `&mut self.field_stats` 会撞 E0502，所以先把
        // 统计取到局部，结束时放回（出错早退也放回，保证计数不丢）。
        let mut fstats = std::mem::take(&mut self.field_stats);
        let result = self.fill_inner(buf, header, md, &mut fstats);
        self.field_stats = fstats;
        result
    }

    fn fill_inner(
        &mut self,
        buf: &[u8],
        header: &ChunkHeader,
        md: &Metadata,
        fstats: &mut FieldStats,
    ) -> Result<Vec<BlockInfo>> {
        let file_len = buf.len();
        let abort = header.absolute_start;
        let mut this_cp = header.absolute_cp(file_len).ok_or(Error::BadChunkSize {
            declared: header.constant_pool_offset,
            file_size: file_len,
        })?;
        let mut blocks = Vec::new();
        loop {
            if blocks.len() >= MAX_CHAIN_BLOCKS {
                return Err(Error::BadCheckpointChain {
                    at: this_cp,
                    delta: blocks.len() as i64,
                });
            }
            if this_cp <= abort || this_cp >= file_len {
                break; // 回溯到事件区或越界：链路结束
            }
            let block_start = this_cp;
            let mut i = Input::window(buf, block_start, file_len);
            let size = i.read_long()?;
            if size <= 0 {
                return Err(Error::ZeroEventSize);
            }
            let type_id = i.read_long()? as u64;
            if type_id != CHECKPOINT_TYPE_ID {
                return Err(Error::ExpectedCheckpoint {
                    at: block_start,
                    found: type_id,
                });
            }
            let timestamp_ticks = i.read_long()?;
            let duration_ticks = i.read_long()?;
            let delta = i.read_long()?;
            let flush = i.read_bool()?;
            let pool_count = i.read_int()?;
            if pool_count < 0 || pool_count as usize > i.remaining() {
                return Err(Error::Truncated {
                    need: pool_count.max(0) as usize,
                    have: i.remaining(),
                });
            }
            let mut pools = Vec::with_capacity(pool_count as usize);
            for _ in 0..pool_count {
                let pid = i.read_long()? as u64;
                let count = i.read_int()?;
                if count <= 0 {
                    return Err(Error::EmptyPool { type_id: pid });
                }
                if md.type_of(pid).is_none() {
                    return Err(Error::UnknownPoolType { type_id: pid });
                }
                let name = md.type_name(pid);
                // 池条目按池类型本身解读：顶层不带 constantPool 标志
                for _ in 0..count {
                    let key = i.read_long()? as u64;
                    let value =
                        fields::read_value(&mut i, md, &*self, pid, 0, false, fstats, 0, &name)?;
                    self.put_during_fill(pid, key, block_start, value);
                }
                self.stats.entries += count as u64;
                self.stats.pools += 1;
                pools.push((pid, name, count as u64));
            }
            let consumed = i.position() - block_start;
            if consumed != size as usize {
                return Err(Error::CheckpointSizeMismatch {
                    at: block_start,
                    declared: size as u64,
                    consumed,
                });
            }
            self.stats.blocks += 1;
            if flush {
                self.stats.flush_checkpoints += 1;
            }
            blocks.push(BlockInfo {
                position: block_start,
                size: size as u64,
                timestamp_ticks,
                duration_ticks,
                delta,
                flush,
                pools,
            });
            if delta == 0 {
                break; // 最旧一块
            }
            let next = this_cp as i64 + delta;
            if delta > 0 || next < abort as i64 {
                return Err(Error::BadCheckpointChain {
                    at: block_start,
                    delta,
                });
            }
            this_cp = next as usize;
        }
        Ok(blocks)
    }

    /// 收集所有值树里的未解析引用路径 `(池类型, 键, 路径)`。
    fn all_pending(&self) -> Vec<(u64, u64, Vec<Step>)> {
        let mut out = Vec::new();
        for (ty, table) in &self.tables {
            for (key, e) in table {
                let mut paths = Vec::new();
                collect_pending(&e.value, &mut Vec::new(), &mut paths);
                out.extend(paths.into_iter().map(|p| (*ty, *key, p)));
            }
        }
        out
    }

    fn snapshot(&self) -> HashMap<u64, HashMap<u64, Value>> {
        self.tables
            .iter()
            .map(|(ty, m)| (*ty, m.iter().map(|(k, e)| (*k, e.value.clone())).collect()))
            .collect()
    }

    /// 把池值里残留的 `UnresolvedRef` 就地消解（对应 Java 的
    /// `ConstantMap.resolve()` 惰性引用）。返回被消解的总数。
    pub fn resolve_pending(&mut self) -> u64 {
        let mut total = 0u64;
        for _round in 0..RESOLVE_ROUNDS {
            let pending = self.all_pending();
            self.stats.pending_before = self.stats.pending_before.max(pending.len() as u64);
            if pending.is_empty() {
                break;
            }
            let snap = self.snapshot();
            let mut fixed = 0u64;
            for (ty, key, path) in &pending {
                let Some(owner) = snap.get(ty).and_then(|m| m.get(key)) else {
                    continue;
                };
                let Some(Value::UnresolvedRef { type_id, key: rk }) = walk(owner, path) else {
                    continue;
                };
                let Some(found) = snap.get(type_id).and_then(|m| m.get(rk)).cloned() else {
                    continue;
                };
                if let Some(e) = self.tables.get_mut(ty).and_then(|m| m.get_mut(key)) {
                    if replace_steps(&mut e.value, path, found) {
                        fixed += 1;
                    }
                }
            }
            self.stats.pending_fixed += fixed;
            total += fixed;
            if fixed == 0 {
                break;
            }
        }
        self.stats.pending_left = self.all_pending().len() as u64;
        total
    }
}

/// 递归收集值树中所有未解析引用的路径。
fn collect_pending(v: &Value, path: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
    match v {
        Value::UnresolvedRef { .. } => out.push(path.clone()),
        Value::Array(a) => {
            for (i, item) in a.iter().enumerate() {
                path.push(Step::Index(i));
                collect_pending(item, path, out);
                path.pop();
            }
        }
        Value::Struct(s) => {
            for (i, (_, item)) in s.fields.iter().enumerate() {
                path.push(Step::Field(i));
                collect_pending(item, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

/// 按路径取值。
fn walk<'a>(root: &'a Value, path: &[Step]) -> Option<&'a Value> {
    let mut cur = root;
    for s in path {
        cur = match (s, cur) {
            (Step::Field(i), Value::Struct(st)) => st.fields.get(*i).map(|(_, v)| v)?,
            (Step::Index(i), Value::Array(a)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// 按路径替换值树中的一个节点。
fn replace_steps(target: &mut Value, path: &[Step], new: Value) -> bool {
    let Some((head, rest)) = path.split_first() else {
        *target = new;
        return true;
    };
    match head {
        Step::Field(i) => match target {
            Value::Struct(s) => s
                .fields
                .get_mut(*i)
                .map(|(_, v)| replace_steps(v, rest, new))
                .unwrap_or(false),
            _ => false,
        },
        Step::Index(i) => match target {
            Value::Array(a) => a
                .get_mut(*i)
                .map(|v| replace_steps(v, rest, new))
                .unwrap_or(false),
            _ => false,
        },
    }
}

/// varint 编码助手（测试与 golden 层共用）。
///
/// 实体在 [`super::reader::encode_varlong`]，与解码器保持单一来源；
/// 曾经这里写的是规范 LEB128，对负数会多写一字节并把后续字段全部错位。
pub fn vi(v: i64) -> Vec<u8> {
    super::reader::encode_varlong(v)
}

/// 造一个合法 chunk 头（68 字节），`cp`/`md` 为相对 chunk 的偏移。
pub fn synthetic_header(chunk_size: u64, cp: u64, md: u64) -> Vec<u8> {
    let mut h = vec![b'F', b'L', b'R', 0];
    h.extend_from_slice(&2u16.to_be_bytes());
    h.extend_from_slice(&0u16.to_be_bytes());
    h.extend_from_slice(&chunk_size.to_be_bytes());
    h.extend_from_slice(&cp.to_be_bytes());
    h.extend_from_slice(&md.to_be_bytes());
    h.extend_from_slice(&1_700_000_000_000_000_000u64.to_be_bytes());
    h.extend_from_slice(&1_000_000_000u64.to_be_bytes());
    h.extend_from_slice(&277_916_667u64.to_be_bytes());
    h.extend_from_slice(&1_000_000_000u64.to_be_bytes());
    // 64..68：byte 64 = fileState(0 = finished)，byte 67 = flagByte(0)
    h.extend_from_slice(&[0u8, 0, 0, 0]);
    debug_assert_eq!(h.len(), super::HEADER_SIZE);
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::metadata::{Element, TypeDef};
    use crate::native::value::StructValue;

    fn md_long() -> Metadata {
        let t = TypeDef {
            id: 1,
            name: "long".into(),
            super_type: None,
            simple_type: false,
            fields: vec![],
            annotations: vec![],
            has_duration: false,
        };
        let mut types = HashMap::new();
        types.insert(1, t);
        Metadata {
            pool: vec![],
            root: Element {
                name: "root".into(),
                attributes: vec![],
                children: vec![],
            },
            event_ids: vec![],
            types,
            type_order: vec![1],
            gmt_offset: 0,
            dst: 0,
            locale: String::new(),
            metadata_id: 0,
            start_ticks: 0,
            duration_ticks: 0,
            null_pool_entries: 0,
            string_stats: crate::native::strings::EncodingStats::default(),
        }
    }

    /// 单块 checkpoint：size, typeId=1, ts, dur, delta=0, flush, poolCount, [pid, count, (key,value)*]
    pub fn checkpoint(entries: &[(u64, i64)], pool_count: i64, delta: i64, flush: bool) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&vi(1)); // typeId
        body.extend_from_slice(&vi(1_000)); // timestamp
        body.extend_from_slice(&vi(0)); // duration
        body.extend_from_slice(&vi(delta)); // delta
        body.push(if flush { 1 } else { 0 });
        body.extend_from_slice(&vi(pool_count));
        body.extend_from_slice(&vi(1)); // pool typeId = 1（long）
        body.extend_from_slice(&vi(entries.len() as i64));
        for (key, v) in entries {
            body.extend_from_slice(&vi(*key as i64));
            body.extend_from_slice(&vi(*v));
        }
        let mut out = vi(body.len() as i64 + vi(body.len() as i64).len() as i64);
        out.extend_from_slice(&body);
        out
    }

    fn file_with(pool_bytes: &[u8]) -> Vec<u8> {
        file_with_cp(pool_bytes, crate::native::HEADER_SIZE)
    }

    /// `cp` 必须指向**最新**一块 checkpoint（Java 语义：从那里沿负 delta 回溯到更旧块）。
    fn file_with_cp(pool_bytes: &[u8], cp: usize) -> Vec<u8> {
        let mut f = synthetic_header(
            (crate::native::HEADER_SIZE + pool_bytes.len()) as u64,
            cp as u64,
            crate::native::HEADER_SIZE as u64,
        );
        f.extend_from_slice(pool_bytes);
        f
    }

    #[test]
    fn insert_and_lookup_roundtrip() {
        let mut p = Pools::default();
        p.begin_chunk(0);
        p.insert(176, 3, 0, Value::Str("main".into()));
        assert_eq!(p.string(176, 3).as_deref(), Some("main"));
        assert_eq!(p.value(176, 4), None);
        assert_eq!(p.pool_size(176), 1);
        assert_eq!(p.total_entries(), 1);
        assert_eq!(p.pool_ids(), vec![176]);
    }

    #[test]
    fn same_chunk_duplicate_counts_and_prefers_newer_value() {
        let mut p = Pools::default();
        p.begin_chunk(0);
        p.put_during_fill(1, 5, 100, Value::Long(1));
        p.put_during_fill(1, 5, 90, Value::Long(2));
        assert_eq!(p.stats.duplicate_keys_in_chunk, 1);
        assert_eq!(p.stats.duplicate_conflicts_in_chunk, 1);
        assert_eq!(p.value(1, 5), Some(&Value::Long(2)), "取语义正确的新值");
        assert_eq!(p.entry(1, 5).unwrap().duplicates_in_chunk, 1);
        assert!(p.entry(1, 5).unwrap().conflict);
    }

    #[test]
    fn cross_chunk_reuse_keeps_previous_value_but_counts_it() {
        let mut p = Pools::default();
        p.begin_chunk(0);
        p.put_during_fill(1, 5, 100, Value::Long(1));
        p.begin_chunk(1);
        p.put_during_fill(1, 5, 200, Value::Long(1));
        assert_eq!(p.stats.cross_chunk_reuse, 1);
        assert_eq!(p.stats.carried_conflicts, 0);
        assert_eq!(p.value(1, 5), Some(&Value::Long(1)));
        p.put_during_fill(1, 5, 300, Value::Long(99));
        assert_eq!(p.stats.carried_conflicts, 1);
        assert_eq!(
            p.value(1, 5),
            Some(&Value::Long(1)),
            "沿用旧值，与参考实现一致"
        );
    }

    #[test]
    fn fill_walks_single_block_chain_and_validates_size() {
        let bytes = file_with(&checkpoint(&[(7, 700), (9, 900)], 1, 0, false));
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        let blocks = p.fill(&bytes, &h, &md_long()).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].pools, vec![(1, "long".into(), 2)]);
        assert_eq!(p.value(1, 7), Some(&Value::Long(700)));
        assert_eq!(p.value(1, 9), Some(&Value::Long(900)));
        assert_eq!(p.stats.blocks, 1);
        assert_eq!(p.stats.entries, 2);
    }

    #[test]
    fn fill_follows_negative_delta_to_older_block() {
        let old = checkpoint(&[(1, 11)], 1, 0, false);
        let new = checkpoint(&[(2, 22)], 1, -(old.len() as i64), true);
        let mut pool = Vec::new();
        pool.extend_from_slice(&old);
        pool.extend_from_slice(&new);
        // cp 指向最后一块（新块），沿 delta 回溯到第一块（delta=0）
        let bytes = file_with_cp(&pool, crate::native::HEADER_SIZE + old.len());
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        let blocks = p.fill(&bytes, &h, &md_long()).unwrap();
        assert_eq!(blocks.len(), 2, "两块都要被走到");
        assert_eq!(
            blocks[0].position,
            crate::native::HEADER_SIZE + old.len(),
            "起点是最新块"
        );
        assert!(blocks[0].flush);
        assert_eq!(blocks[1].delta, 0, "最旧块 delta=0 终止链路");
        assert_eq!(p.value(1, 1), Some(&Value::Long(11)));
        assert_eq!(p.value(1, 2), Some(&Value::Long(22)));
        assert_eq!(p.stats.flush_checkpoints, 1);
    }

    #[test]
    fn empty_pool_count_is_rejected() {
        let bytes = file_with(&checkpoint(&[], 1, 0, false));
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        assert_eq!(
            p.fill(&bytes, &h, &md_long()).unwrap_err(),
            Error::EmptyPool { type_id: 1 }
        );
    }

    #[test]
    fn wrong_type_id_at_chain_position_is_rejected() {
        // 字节布局：[0]=size [1]=typeId [2..]=ts,dur,delta,flush,poolCount,…
        let mut cp = checkpoint(&[(7, 700)], 1, 0, false);
        cp[1] = 5; // typeId 改成 5
        let bytes = file_with(&cp);
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        assert_eq!(
            p.fill(&bytes, &h, &md_long()).unwrap_err(),
            Error::ExpectedCheckpoint {
                at: crate::native::HEADER_SIZE,
                found: 5
            }
        );
    }

    #[test]
    fn lying_size_field_is_detected() {
        let mut cp = checkpoint(&[(7, 700), (8, 800)], 1, 0, false);
        cp[0] = 3; // size 说谎
        let bytes = file_with(&cp);
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        let e = p.fill(&bytes, &h, &md_long()).unwrap_err();
        assert!(
            matches!(e, Error::CheckpointSizeMismatch { .. }),
            "声明 size 与实际字节不符必须报错: {e:?}"
        );
    }

    #[test]
    fn positive_delta_is_chain_error_not_infinite_loop() {
        let bytes = file_with(&checkpoint(&[(7, 700)], 1, 40, false));
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        assert!(matches!(
            p.fill(&bytes, &h, &md_long()).unwrap_err(),
            Error::BadCheckpointChain { .. }
        ));
    }

    #[test]
    fn unknown_pool_type_is_reported() {
        // 布局：size typeId ts(2) dur delta flush poolCount poolTypeId ⇒ 下标 8
        let mut cp = checkpoint(&[(7, 700)], 1, 0, false);
        assert_eq!(cp[7], 1, "poolCount 应为 1");
        assert_eq!(cp[8], 1, "poolTypeId 应为 1");
        cp[8] = 42;
        let bytes = file_with(&cp);
        let h = ChunkHeader::parse(&bytes, 0, 0).unwrap();
        let mut p = Pools::default();
        p.begin_chunk(0);
        assert_eq!(
            p.fill(&bytes, &h, &md_long()).unwrap_err(),
            Error::UnknownPoolType { type_id: 42 }
        );
    }

    #[test]
    fn resolve_pending_fixes_ref_inside_struct_and_array() {
        let mut p = Pools::default();
        p.begin_chunk(0);
        // Frame 里先留一个未解析引用，之后才写入目标键（模拟链路新旧块顺序）
        p.insert(
            200,
            1,
            0,
            Value::Struct(StructValue {
                type_id: 209,
                type_name: "jdk.types.Frame".into(),
                fields: vec![(
                    "method".into(),
                    Value::UnresolvedRef {
                        type_id: 200,
                        key: 2,
                    },
                )],
            }),
        );
        p.insert(200, 2, 0, Value::Str("resolved".into()));
        assert_eq!(p.stats.pending_before, 0);
        let fixed = p.resolve_pending();
        assert_eq!(fixed, 1, "第二轮应把引用补上");
        assert_eq!(p.stats.pending_left, 0);
        let v = p.value(200, 1).unwrap();
        assert_eq!(
            v.as_struct().unwrap().get("method").unwrap(),
            &Value::Str("resolved".into())
        );
    }

    #[test]
    fn resolve_pending_leaves_truly_missing_refs_visible() {
        let mut p = Pools::default();
        p.insert(
            200,
            1,
            0,
            Value::Array(vec![Value::UnresolvedRef {
                type_id: 999,
                key: 3,
            }]),
        );
        assert_eq!(p.resolve_pending(), 0);
        assert_eq!(p.stats.pending_left, 1, "消解不掉时必须保留可见证据");
        assert!(p.value(200, 1).unwrap().has_unresolved());
    }

    #[test]
    fn resolve_pending_is_noop_when_nothing_pending() {
        let mut p = Pools::default();
        p.insert(1, 1, 0, Value::Long(7));
        assert_eq!(p.resolve_pending(), 0);
        assert_eq!(p.stats.pending_left, 0);
    }

    #[test]
    fn walk_and_replace_paths_are_strict() {
        let v = Value::Struct(StructValue {
            type_id: 1,
            type_name: "A".into(),
            fields: vec![("x".into(), Value::Array(vec![Value::Int(1)]))],
        });
        let p = [Step::Field(0), Step::Index(0)];
        assert_eq!(walk(&v, &p), Some(&Value::Int(1)));
        assert_eq!(walk(&v, &[Step::Field(3)]), None);
        let mut v2 = v.clone();
        assert!(replace_steps(
            &mut v2,
            &[Step::Field(0), Step::Index(0)],
            Value::Int(9)
        ));
        assert_eq!(walk(&v2, &p), Some(&Value::Int(9)));
        assert!(!replace_steps(&mut v2, &[Step::Index(0)], Value::Null));
    }
}
