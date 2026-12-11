//! 查询索引（§11.3 第 7 项）。
//!
//! 两种索引、两种失败模式，都要量化：
//! 1. **时间稀疏索引**（每 `stride` 条一个 `(ts, offset, seq)` 锚点）：大小随
//!    记录数**线性但带系数 1/stride**，是可控的那一类。
//! 2. **线程倒排**：大小随基数 × 每线程记录数增长，是**不可控**的那一类——
//!    所以它有硬上限，超限只上报 `postings_truncated`，不允许悄悄无界增长。
//!
//! 点查延迟与范围扫描延迟都要和「无索引全扫」对比，否则「索引有用」是空话。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::Path;

use crate::data::{Record, REC_BYTES};

/// 一个稀疏锚点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub ts_ns: u64,
    pub seq: u64,
    pub offset: u64,
}

/// 已建好的索引。
#[derive(Debug, Clone)]
pub struct Index {
    pub sparse: Vec<Anchor>,
    pub stride: u64,
    pub records: u64,
    /// 线程 → 该线程的 seq 列表（截断后）。
    pub postings: BTreeMap<u32, Vec<u64>>,
    pub per_thread_cap: usize,
    pub postings_truncated: usize,
    pub postings_entries: u64,
    /// 倒排索引的内存估算（字节），与 `sparse_bytes` 一起构成索引成本。
    pub postings_bytes: u64,
    pub sparse_bytes: u64,
}

impl Index {
    /// 流式建索引：一遍扫描，常数内存（倒排有上限）。
    pub fn build(raw: &Path, stride: u64, per_thread_cap: usize) -> Result<Self, String> {
        let stride = stride.max(1);
        let mut f = File::open(raw).map_err(|e| e.to_string())?;
        let mut sparse = Vec::new();
        let mut postings: BTreeMap<u32, Vec<u64>> = BTreeMap::new();
        let mut truncated = 0usize;
        let mut records = 0u64;
        let mut buf = [0u8; REC_BYTES];
        let mut offset = 0u64;
        loop {
            if !crate::read_exact_or_eof(&mut f, &mut buf).map_err(|e| format!("读失败：{e}"))?
            {
                // 尾部零头：索引只覆盖到最后一个完整记录。
                break;
            }
            let r = match Record::decode(&buf) {
                Some(r) => r,
                None => break,
            };
            if records % stride == 0 {
                sparse.push(Anchor {
                    ts_ns: r.ts_ns,
                    seq: r.seq,
                    offset,
                });
            }
            let list = postings.entry(r.thread).or_default();
            if list.len() < per_thread_cap {
                list.push(r.seq);
            } else {
                truncated += 1;
            }
            records += 1;
            offset += REC_BYTES as u64;
        }
        let postings_entries: u64 = postings.values().map(|v| v.len() as u64).sum();
        let sparse_bytes = sparse.len() as u64 * std::mem::size_of::<Anchor>() as u64;
        // Vec 头 24 B + 每元素 8 B；这是估算不是 malloc 实测，报告里要写清。
        let postings_bytes =
            postings.len() as u64 * (24 + 8) + postings_entries * 8 + postings.len() as u64 * 8;
        Ok(Self {
            sparse,
            stride,
            records,
            postings,
            per_thread_cap,
            postings_truncated: truncated,
            postings_entries,
            postings_bytes,
            sparse_bytes,
        })
    }

    /// 点查：seq → 字节偏移（纯算术，无 I/O）。
    pub fn lookup_seq(&self, seq: u64) -> Option<u64> {
        if seq < self.records {
            Some(seq * REC_BYTES as u64)
        } else {
            None
        }
    }

    /// 二分找到「最后一个 `ts <= target` 的锚点」（起点在它之前，不漏记）。
    fn lower_anchor(&self, target: u64) -> usize {
        // 锚点按扫描顺序即 ts 升序（生成器保证单调），可直接二分。
        match self.sparse.binary_search_by(|a| a.ts_ns.cmp(&target)) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }

    /// 范围查询：从锚点定位后向前扫到窗口右界。
    ///
    /// `scanned` 是实际解码的记录数——它与 `matched` 的比值就是索引的有效度。
    pub fn range(&self, raw: &Path, lo: u64, hi: u64) -> Result<RangeHit, String> {
        if self.sparse.is_empty() {
            return Ok(RangeHit::default());
        }
        let start = self.lower_anchor(lo);
        let from = self.sparse[start].offset;
        let mut f = File::open(raw).map_err(|e| e.to_string())?;
        f.seek(SeekFrom::Start(from)).map_err(|e| e.to_string())?;
        let mut hit = RangeHit {
            anchor_index: start as u64,
            start_offset: from,
            ..Default::default()
        };
        let mut buf = [0u8; REC_BYTES];
        let mut pos = from;
        loop {
            if !crate::read_exact_or_eof(&mut f, &mut buf).map_err(|e| format!("读失败：{e}"))?
            {
                break;
            }
            let r = match Record::decode(&buf) {
                Some(r) => r,
                None => break,
            };
            hit.scanned += 1;
            hit.bytes_read += REC_BYTES as u64;
            if r.ts_ns > hi {
                break;
            }
            if r.ts_ns >= lo {
                hit.matched += 1;
            }
            pos += REC_BYTES as u64;
        }
        let _ = pos;
        Ok(hit)
    }

    /// 无索引基线：全文件解码计数（用于对比「索引省了多少」）。
    pub fn scan_all(raw: &Path) -> Result<u64, String> {
        let mut f = File::open(raw).map_err(|e| e.to_string())?;
        let mut n = 0u64;
        let mut buf = [0u8; REC_BYTES];
        while crate::read_exact_or_eof(&mut f, &mut buf).map_err(|e| format!("读失败：{e}"))? {
            if Record::decode(&buf).is_some() {
                n += 1;
            } else {
                break;
            }
        }
        Ok(n)
    }
}

/// 一次范围查询的结果。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RangeHit {
    pub anchor_index: u64,
    pub start_offset: u64,
    pub scanned: u64,
    pub matched: u64,
    pub bytes_read: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::generate;
    use std::io::Read;
    use std::path::PathBuf;

    /// 每个用例一个目录，避免并行测试互删临时文件。
    fn fixture(tag: &str, records: u64) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("poc08-idx-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ds = generate(&root, "S0", records, 8, 100, 300, |_| {}).unwrap();
        (root, ds.raw)
    }

    #[test]
    fn sparse_size_follows_stride_not_file_size() {
        // 同一 stride 下，锚点数只与 records/stride 相关——这是「索引可控」的定义。
        let (root, raw) = fixture("sparse", 40_000);
        let idx = Index::build(&raw, 512, 4_096).unwrap();
        assert_eq!(idx.records, 40_000);
        // 锚点从 seq=0 起每 stride 一个 ⇒ 个数 = ceil(records / stride)
        assert_eq!(idx.sparse.len(), 40_000_usize.div_ceil(512));
        let (r2, raw2) = fixture("sparse-small", 2_000); // 另一个目录，同 stride 重跑
        let small = Index::build(&raw2, 512, 4_096).unwrap();
        assert_eq!(small.sparse.len(), 2_000_usize.div_ceil(512));
        assert!(idx.sparse_bytes > small.sparse_bytes);
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(r2).ok();
    }

    #[test]
    fn point_lookup_hits_the_record_written_at_that_seq() {
        let (root, raw) = fixture("point", 5_000);
        let idx = Index::build(&raw, 64, 4_096).unwrap();
        let off = idx.lookup_seq(3_777).unwrap();
        assert_eq!(off, 3_777 * REC_BYTES as u64);
        let mut f = File::open(&raw).unwrap();
        f.seek(SeekFrom::Start(off)).unwrap();
        let mut b = [0u8; REC_BYTES];
        f.read_exact(&mut b).unwrap();
        let r = Record::decode(&b).unwrap();
        assert_eq!(r.seq, 3_777, "偏移必须精确回到该 seq");
        assert_eq!(
            idx.lookup_seq(5_000),
            None,
            "越界必须返回 None 而不是读到脏数据"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn range_query_reads_far_less_than_full_scan() {
        let (root, raw) = fixture("range", 60_000);
        let idx = Index::build(&raw, 512, 4_096).unwrap();
        let (lo, hi, total) = crate::partition::time_bounds(&raw, 4096).unwrap();
        assert_eq!(total, 60_000);
        let w_lo = lo + (hi - lo) / 3;
        let w_hi = w_lo + (hi - lo) / 600; // 千分之一点六的时间窗
        let hit = idx.range(&raw, w_lo, w_hi).unwrap();
        let all = Index::scan_all(&raw).unwrap();
        assert!(hit.matched > 0, "窗口内应有记录");
        assert!(
            hit.scanned * 20 < all,
            "索引没起作用：scanned={} all={}",
            hit.scanned,
            all
        );
        // 锚点必须落在窗口之前（二分找的是 ts <= target 的最后一个锚点）
        assert!(idx.sparse[hit.anchor_index as usize].ts_ns <= w_lo);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn postings_are_capped_and_truncation_is_reported() {
        let (root, raw) = fixture("postings", 20_000);
        let idx = Index::build(&raw, 128, 500).unwrap();
        assert_eq!(idx.per_thread_cap, 500);
        // 8 线程 × 20 000 条 ⇒ 平均 2 500 条/线程，上限 500 ⇒ 必然截断
        assert!(idx.postings_truncated > 0, "该样本必须触发截断");
        for v in idx.postings.values() {
            assert!(v.len() <= 500, "截断没生效");
        }
        assert_eq!(idx.postings_entries as usize, idx.postings.len() * 500);
        // 索引成本必须与「基数 × 上限」同阶，而不是与记录数同阶：
        // 后者就是「不可控内存增长」的定义。
        assert!(idx.postings_bytes >= idx.postings_entries * 8);
        assert!(
            idx.postings_bytes < 20_000 * 8,
            "倒排成本跟到了记录数：{}",
            idx.postings_bytes
        );
        std::fs::remove_dir_all(root).ok();
    }
}
