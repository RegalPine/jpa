//! 数据分区（§11.3 第 6 项）。
//!
//! 分区不是「把文件切几段」就完事，价值全在**裁剪证据**上：一次时间范围查询
//! 到底读了几个分区、跳了几个、少读多少字节。没有这组数，分区就是纯开销。

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::data::{Record, REC_BYTES};

/// 一个已写好的分区集合。
#[derive(Debug, Clone)]
pub struct PartitionSet {
    pub dir: PathBuf,
    /// 每个分区文件的记录数。
    pub rows: Vec<u64>,
    /// 每个分区的时间跨度 `[min_ts, max_ts]`（空分区为 `None`）。
    pub bounds: Vec<Option<(u64, u64)>>,
    /// 每个分区的字节数。
    pub bytes: Vec<u64>,
    pub parts: usize,
    pub records: u64,
}

impl PartitionSet {
    pub fn total_bytes(&self) -> u64 {
        self.bytes.iter().sum()
    }

    /// 命中 `[lo, hi]` 的分区下标。
    pub fn prune(&self, lo: u64, hi: u64) -> Vec<usize> {
        (0..self.parts)
            .filter(|&i| match self.bounds[i] {
                Some((min, max)) => max >= lo && min <= hi,
                None => false,
            })
            .collect()
    }

    /// 在指定分区集合上做一次范围查询，返回**裁剪证据**。
    pub fn query(&self, lo: u64, hi: u64) -> Result<PruneStats, String> {
        let hit = self.prune(lo, hi);
        let mut st = PruneStats {
            parts: self.parts,
            read: hit.len(),
            skipped: self.parts - hit.len(),
            ..Default::default()
        };
        for &i in &hit {
            let path = &self.dir.join(format!("part-{i:03}.bin"));
            let mut f = File::open(path).map_err(|e| format!("打开分区 {i} 失败：{e}"))?;
            st.bytes_read += crate::file_bytes(path);
            let mut buf = [0u8; REC_BYTES];
            while crate::read_exact_or_eof(&mut f, &mut buf)
                .map_err(|e| format!("读分区失败：{e}"))?
            {
                if let Some(r) = Record::decode(&buf) {
                    st.records_scanned += 1;
                    if r.ts_ns >= lo && r.ts_ns <= hi {
                        st.matched += 1;
                    }
                }
            }
        }
        st.bytes_skipped = self.total_bytes().saturating_sub(st.bytes_read);
        Ok(st)
    }
}

/// 分区裁剪的量化结论。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PruneStats {
    pub parts: usize,
    pub read: usize,
    pub skipped: usize,
    pub bytes_read: u64,
    pub bytes_skipped: u64,
    pub records_scanned: u64,
    pub matched: u64,
}

/// 按时间等分写分区（两遍流式：先摸时间边界，再落盘）。
///
/// 第二遍必须重新打开源文件从头扫——这是刻意的：如果为了省一遍而把记录全存
/// 内存，那「分区」就退化成「内存排序」，规模实验失去意义。
pub fn write_partitions(
    raw: &Path,
    out_dir: &Path,
    parts: usize,
    block_bytes: usize,
) -> Result<PartitionSet, String> {
    let parts = parts.max(1);
    std::fs::create_dir_all(out_dir).map_err(|e| format!("建分区目录失败：{e}"))?;
    let (min_ts, max_ts, records) = time_bounds(raw, block_bytes)?;
    if records == 0 {
        return Err("源文件没有可用记录".into());
    }
    let span = (max_ts - min_ts).max(1);
    let mut writers: Vec<BufWriter<File>> = Vec::new();
    for i in 0..parts {
        let f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(out_dir.join(format!("part-{i:03}.bin")))
            .map_err(|e| format!("建分区文件失败：{e}"))?;
        writers.push(BufWriter::new(f));
    }
    let mut rows = vec![0u64; parts];
    let mut bounds: Vec<Option<(u64, u64)>> = vec![None; parts];
    // 用 RecordReader：块宽度不整除记录宽度时零头会被吐掉，导致整个分区错位。
    let mut rd = crate::RecordReader::new(
        std::io::BufReader::new(File::open(raw).map_err(|e| e.to_string())?),
        block_bytes.max(REC_BYTES),
    );
    let mut rec_buf = [0u8; REC_BYTES];
    while let Some((r, _off)) = rd.next_record().map_err(|e| format!("读失败：{e}"))? {
        // 除法分桶：等宽时间桶。真实产品里会换成对数桶或按 chunk 边界，
        // 但裁剪证据的形状是一样的。
        let idx = (((r.ts_ns - min_ts) * parts as u64) / span).min(parts as u64 - 1) as usize;
        r.encode_into(&mut rec_buf);
        chunk_len(&mut writers[idx], &rec_buf)?;
        rows[idx] += 1;
        bounds[idx] = Some(match bounds[idx] {
            Some((lo, hi)) => (lo.min(r.ts_ns), hi.max(r.ts_ns)),
            None => (r.ts_ns, r.ts_ns),
        });
    }
    for w in writers.iter_mut() {
        w.flush().map_err(|e| e.to_string())?;
    }
    drop(writers);
    let bytes = (0..parts)
        .map(|i| crate::file_bytes(&out_dir.join(format!("part-{i:03}.bin"))))
        .collect();
    Ok(PartitionSet {
        dir: out_dir.to_path_buf(),
        rows,
        bounds,
        bytes,
        parts,
        records,
    })
}

fn chunk_len(w: &mut BufWriter<File>, chunk: &[u8]) -> Result<(), String> {
    w.write_all(chunk).map_err(|e| format!("写分区失败：{e}"))
}

/// 一遍流式扫描求时间边界与记录数。
pub fn time_bounds(raw: &Path, block_bytes: usize) -> Result<(u64, u64, u64), String> {
    let mut rd = crate::RecordReader::new(
        std::io::BufReader::new(File::open(raw).map_err(|e| e.to_string())?),
        block_bytes.max(REC_BYTES),
    );
    let mut min = u64::MAX;
    let mut max = 0u64;
    while let Some((r, _off)) = rd.next_record().map_err(|e| format!("读失败：{e}"))? {
        min = min.min(r.ts_ns);
        max = max.max(r.ts_ns);
    }
    let n = rd.records();
    if n == 0 {
        return Err("空文件没有记录".into());
    }
    Ok((min, max, n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::generate;

    /// 每个用例一个目录，避免并行测试互删临时文件。
    fn fixture(tag: &str, records: u64) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("poc08-part-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pdir = root.join("parts");
        let ds = generate(&root, "S0", records, 8, 200, 500, |_| {}).unwrap();
        (root, ds.raw, pdir)
    }

    #[test]
    fn partitions_cover_all_records_and_sum_to_source_size() {
        let (root, raw, pdir) = fixture("cover", 20_000);
        let ps = write_partitions(&raw, &pdir, 8, 4096).unwrap();
        assert_eq!(ps.rows.iter().sum::<u64>(), 20_000, "分区必须不丢不重");
        assert_eq!(ps.records, 20_000);
        // 定长记录 ⇒ 分区字节总和应等于源文件大小（无额外包装开销）
        assert_eq!(ps.total_bytes(), crate::file_bytes(&raw));
        assert_eq!(ps.parts, 8);
        // 时间桶必须单调：分区 i 的最大 ts ≤ 分区 i+1 的最小 ts
        for w in ps.bounds.windows(2) {
            if let (Some((_, hi)), Some((lo2, _))) = (w[0], w[1]) {
                assert!(hi <= lo2 + 5_000, "桶边界重叠过多：{hi} vs {lo2}");
            }
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn narrow_query_skips_most_partitions() {
        let (root, raw, pdir) = fixture("narrow", 20_000);
        let ps = write_partitions(&raw, &pdir, 16, 4096).unwrap();
        let (lo, hi, _) = time_bounds(&raw, 4096).unwrap();
        let q_lo = lo + (hi - lo) / 2;
        let q_hi = q_lo + (hi - lo) / 20;
        let st = ps.query(q_lo, q_hi).unwrap();
        assert_eq!(st.parts, 16);
        assert!(st.read <= 3, "只该碰中间一小段，实际读了 {}", st.read);
        assert!(st.skipped >= st.read);
        assert!(
            st.bytes_skipped > st.bytes_read,
            "跳过的字节必须多于读的字节才算真裁剪"
        );
        assert!(st.matched > 0, "窗口内有数据");
        assert!(st.records_scanned <= 20_000);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn full_range_query_reads_every_partition() {
        let (root, raw, pdir) = fixture("full", 9_000);
        let ps = write_partitions(&raw, &pdir, 6, 4096).unwrap();
        let (lo, hi, _) = time_bounds(&raw, 4096).unwrap();
        let st = ps.query(lo, hi).unwrap();
        assert_eq!(st.read, 6);
        assert_eq!(st.skipped, 0);
        assert_eq!(st.matched, 9_000, "全域查询应命中所有记录");
        assert_eq!(st.bytes_skipped, 0);
        std::fs::remove_dir_all(root).ok();
    }
}
