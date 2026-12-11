//! 批量聚合（§11.3 第 2 项）+ 高基数保护。
//!
//! 「批量」有两个必须分开验的东西：**批的大小**（一次喂多少条）与
//! **键的基数**（聚合表会长多大）。记录数放大 150 倍不一定让内存放大 150 倍，
//! 但线程 / 方法基数放大一定会——所以本模块的溢写触发条件是**键数**而不是记录数。
//!
//! 键编码（`u64`）：
//! - [`Scope::ThreadKind`]：`kind << 32 | thread`
//! - [`Scope::Method`]：`method`（高位置 1 表示方法维，避免与 thread 空间混叠由 scope 隔离）

use std::collections::HashMap;

use crate::data::{Kind, Record};
use crate::spill::{RunHandle, TempArea};

/// 聚合维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// 按 (线程, 记录类别) 聚合。
    ThreadKind = 1,
    /// 按方法聚合。
    Method = 2,
}

/// 一个已完成的聚合结果。
#[derive(Debug, Clone)]
pub struct AggResult {
    pub scope: Scope,
    /// 最终键数（基数）。
    pub keys: usize,
    /// 观测到的记录总数（必须等于输入记录数，否则聚合丢数据）。
    pub observed: u64,
    /// 溢写次数与落盘字节。
    pub spills: usize,
    pub spilled_bytes: u64,
    /// 归并读回的字节。
    pub merged_bytes: u64,
    /// 参与最终归并的游程数（0 = 全程内存）。
    pub runs_merged: usize,
    /// 内存表的历史峰值（溢写触发有效性的直接证据）。
    pub peak_map_len: usize,
    /// 计数明细（归并后）。
    pub counts: Vec<(u64, u64)>,
}

impl AggResult {
    /// 计数最大的前 `n` 项，附带可读键名。
    pub fn top(&self, n: usize) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = self
            .counts
            .iter()
            .map(|(k, c)| (decode_key(self.scope, *k), *c))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v.truncate(n);
        v
    }

    /// 校验和：所有键的计数之和。丢数据会在这里暴露。
    pub fn total(&self) -> u64 {
        self.counts.iter().map(|(_, c)| c).sum()
    }
}

pub fn decode_key(scope: Scope, k: u64) -> String {
    match scope {
        Scope::ThreadKind => {
            let kind = Kind::from_u8(((k >> 32) & 0xff) as u8)
                .map(|k| k.name())
                .unwrap_or("unknown");
            format!("thread-{}×{}", k & 0xffff_ffff, kind)
        }
        Scope::Method => format!("method-{}", k & 0x7fff_ffff_ffff_ffff),
    }
}

/// 批量聚合器。
pub struct Aggregator<'a> {
    scope: Scope,
    map: HashMap<u64, u64>,
    max_keys: usize,
    area: &'a mut TempArea,
    runs: Vec<RunHandle>,
    spills: usize,
    poisoned: bool,
    observed: u64,
    batches: u64,
    peak_map_len: usize,
}

impl<'a> Aggregator<'a> {
    pub fn new(scope: Scope, max_keys: usize, area: &'a mut TempArea) -> Self {
        Self {
            scope,
            map: HashMap::new(),
            max_keys: max_keys.max(16),
            area,
            runs: Vec::new(),
            spills: 0,
            poisoned: false,
            observed: 0,
            batches: 0,
            peak_map_len: 0,
        }
    }

    fn key(&self, r: &Record) -> u64 {
        match self.scope {
            Scope::ThreadKind => ((r.kind as u64) << 32) | (r.thread as u64),
            Scope::Method => r.method as u64,
        }
    }

    /// 喂一批记录。批大小由调用方决定（流式侧给窗口，本层不复制数据）。
    pub fn feed_batch(&mut self, batch: &[Record]) {
        self.batches += 1;
        for r in batch {
            *self.map.entry(self.key(r)).or_insert(0) += 1;
            self.observed += 1;
        }
        self.peak_map_len = self.peak_map_len.max(self.map.len());
        self.maybe_spill();
    }

    pub fn observe(&mut self, r: &Record) {
        self.batches += 1;
        *self.map.entry(self.key(r)).or_insert(0) += 1;
        self.observed += 1;
        self.peak_map_len = self.peak_map_len.max(self.map.len());
        self.maybe_spill();
    }

    /// 键数超上限 ⇒ 落一个有序游程并清空内存表。
    fn maybe_spill(&mut self) {
        if self.map.len() <= self.max_keys || self.poisoned {
            return;
        }
        let drained: Vec<(u64, u64)> = self.map.drain().collect();
        match self.area.spill(drained) {
            Ok(h) => {
                self.runs.push(h);
                self.spills += 1;
            }
            // 溢写失败不能静默退回内存继续跑（那会让「超预算必须降级」的结论失真）：
            // 条目全部回填以保证不丢数，同时置位 poison，由 finish 统一报错。
            Err((_, drained)) => {
                for (k, c) in drained {
                    *self.map.entry(k).or_insert(0) += c;
                }
                self.poisoned = true;
            }
        }
    }

    pub fn spills(&self) -> usize {
        self.spills
    }

    /// 收尾：有游程就归并，否则直接返回内存表。
    pub fn finish(mut self) -> Result<AggResult, String> {
        if self.poisoned {
            return Err("溢写过失败，聚合结果不可信（拒绝返回部分结果）".into());
        }
        self.peak_map_len = self.peak_map_len.max(self.map.len());
        if self.runs.is_empty() {
            let mut counts: Vec<(u64, u64)> = self.map.into_iter().collect();
            counts.sort_unstable();
            return Ok(AggResult {
                scope: self.scope,
                keys: counts.len(),
                observed: self.observed,
                spills: 0,
                spilled_bytes: 0,
                merged_bytes: 0,
                runs_merged: 0,
                peak_map_len: self.peak_map_len,
                counts,
            });
        }
        // 内存里的残余也要落一盘，保证归并输入全部有序同构。
        if !self.map.is_empty() {
            let drained: Vec<(u64, u64)> = self.map.drain().collect();
            let h = self.area.spill(drained).map_err(|(e, _)| e)?;
            self.runs.push(h);
            self.spills += 1;
        }
        let (merged, merged_bytes) = crate::spill::merge(&self.runs)?;
        let counts: Vec<(u64, u64)> = merged.into_iter().collect();
        let keys = counts.len();
        Ok(AggResult {
            scope: self.scope,
            keys,
            observed: self.observed,
            spills: self.spills,
            spilled_bytes: self.area.run_bytes_total,
            merged_bytes,
            runs_merged: self.runs.len(),
            peak_map_len: self.peak_map_len,
            counts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Recorder;

    fn rec(seq: u64, thread: u32, method: u32, kind: Kind) -> Record {
        Record {
            kind,
            seq,
            ts_ns: 1_000 + seq,
            thread,
            method,
            object: 0,
            ref_to: 0,
        }
    }

    fn dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("poc08-agg-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn in_memory_path_matches_spilled_path_record_for_record() {
        // 同一条记录流，只在「键上限」上区别：结果必须逐项相等。
        // 这一条断言是整个溢写实现的正确性底座——它不等就说明归并丢了键。
        let mut live: Vec<Record> = Vec::new();
        let mut recs = Recorder::new(50_000, 64, 500, 1_000);
        for i in 0..50_000u64 {
            let mut r = recs.next_record();
            r.seq = i;
            live.push(r);
        }

        let root = dir("eq");
        let mut area = TempArea::new(&root, "inmem").unwrap();
        let mut loose = Aggregator::new(Scope::ThreadKind, u64::MAX as usize / 4, &mut area);
        for r in &live {
            loose.observe(r);
        }
        let loose = loose.finish().unwrap();
        assert_eq!(loose.spills, 0, "上限足够大时不该溢写");

        let mut area2 = TempArea::new(&root, "spill").unwrap();
        let mut tight = Aggregator::new(Scope::ThreadKind, 64, &mut area2);
        for chunk in live.chunks(512) {
            tight.feed_batch(chunk);
        }
        let tight = tight.finish().unwrap();
        assert!(
            tight.spills >= 1,
            "上限 64 键必然触发溢写，实测 {:?}",
            tight.spills
        );
        assert_eq!(tight.keys, loose.keys, "溢写路径不得改变基数");
        assert_eq!(tight.total(), loose.total(), "溢写路径不得丢计数");
        assert_eq!(tight.counts, loose.counts, "逐项相等");
        assert_eq!(tight.observed, 50_000);
        // 峰值语义：max_keys 是**触发线**不是硬顶——一批里的新键会先全部落表
        // 再判溢写，因此合法上界是 max_keys + 单批记录数。
        assert!(
            tight.peak_map_len <= 64 + 512,
            "峰值超出「上限 + 单批」边界，说明溢写没及时触发：{}",
            tight.peak_map_len
        );
        assert!(
            tight.peak_map_len > 64,
            "峰值从未超上限 ⇒ 溢写根本没被触发过"
        );
        assert!(tight.runs_merged >= 2);
        assert!(tight.spilled_bytes > 0);
        drop(area2);
        drop(area);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn observed_never_loses_records() {
        let root = dir("lost");
        let mut area = TempArea::new(&root, "a").unwrap();
        let mut agg = Aggregator::new(Scope::Method, 100, &mut area);
        for i in 0..10_000u64 {
            agg.observe(&rec(i, 1, (i % 700) as u32 + 1, Kind::MethodHit));
        }
        let r = agg.finish().unwrap();
        assert_eq!(r.observed, 10_000);
        assert_eq!(r.total(), 10_000, "方法维每键都非零 ⇒ 总和必须等于观测数");
        assert_eq!(r.keys, 700);
        let top = r.top(3);
        assert_eq!(top.len(), 3);
        assert!(top[0].0.starts_with("method-"), "{:?}", top);
    }

    #[test]
    fn spilled_temp_files_are_cleaned_up() {
        let root = dir("clean");
        let area_dir;
        {
            let mut area = TempArea::new(&root, "x").unwrap();
            area_dir = area.dir().to_path_buf();
            let mut agg = Aggregator::new(Scope::Method, 50, &mut area);
            for i in 0..5_000u64 {
                agg.observe(&rec(i, 1, i as u32 + 1, Kind::TraceSpan));
            }
            let r = agg.finish().unwrap();
            assert!(r.spilled_bytes > 0);
        } // area dropped here
        assert!(!area_dir.exists(), "临时区未回收");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn thread_kind_key_encodes_both_dimensions() {
        let root = dir("key");
        let mut area = TempArea::new(&root, "k").unwrap();
        let mut agg = Aggregator::new(Scope::ThreadKind, u64::MAX as usize / 4, &mut area);
        agg.observe(&rec(0, 7, 1, Kind::Gc));
        agg.observe(&rec(1, 7, 1, Kind::Gc));
        agg.observe(&rec(2, 7, 1, Kind::CpuSample));
        let r = agg.finish().unwrap();
        assert_eq!(r.keys, 2, "同线程不同类别必须分开");
        assert_eq!(r.total(), 3);
        let names = r.top(2);
        assert_eq!(
            names[0],
            (format!("thread-7×{}", Kind::Gc.name()), 2),
            "{names:?}"
        );
    }
}
