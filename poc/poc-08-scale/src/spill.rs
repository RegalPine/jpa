//! 临时文件与磁盘溢写（§11.3 第 4/5 项）。
//!
//! 溢写不是「内存不够时的兜底」这种口头承诺，必须能量：写了几个游程、
//! 落了多少字节、归并又读回多少、临时目录最后是否**清干净**。
//! `Drop` 里删目录，是为了让「异常路径也要回收临时文件」成为可断言的行为。

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// 游程文件的记录布局：`u64 key | u64 count`，大端，按键升序。
const ENTRY_BYTES: usize = 16;

/// 一块临时工作区。
pub struct TempArea {
    dir: PathBuf,
    pub runs: Vec<RunHandle>,
    pub run_bytes_total: u64,
    seq_no: usize,
}

impl TempArea {
    pub fn new(parent: &Path, tag: &str) -> Result<Self, String> {
        let dir = parent.join(format!("tmp-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("建临时目录失败：{e}"))?;
        Ok(Self {
            dir,
            runs: Vec::new(),
            run_bytes_total: 0,
            seq_no: 0,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 落一个有序游程。`entries` 由调用方交出所有权；**失败时连同条目一起返回**，
    /// 否则溢写报错会直接把已经攒到的聚合结果弄丢。
    pub fn spill(
        &mut self,
        mut entries: Vec<(u64, u64)>,
    ) -> Result<RunHandle, (String, Vec<(u64, u64)>)> {
        entries.sort_unstable_by_key(|(k, _)| *k);
        let path = self.dir.join(format!("run-{:04}.bin", self.seq_no));
        let w = match OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(f) => f,
            Err(e) => return Err((format!("创建游程文件失败：{e}"), entries)),
        };
        let mut w = BufWriter::new(w);
        let mut buf = [0u8; ENTRY_BYTES];
        let mut bytes = 0u64;
        for (k, c) in &entries {
            buf[..8].copy_from_slice(&k.to_be_bytes());
            buf[8..].copy_from_slice(&c.to_be_bytes());
            if let Err(e) = w.write_all(&buf) {
                drop(w);
                let _ = std::fs::remove_file(&path);
                return Err((format!("写游程失败：{e}"), entries));
            }
            bytes += ENTRY_BYTES as u64;
        }
        if let Err(e) = w.flush() {
            drop(w);
            let _ = std::fs::remove_file(&path);
            return Err((format!("flush 游程失败：{e}"), entries));
        }
        drop(w);
        self.seq_no += 1;
        self.run_bytes_total += bytes;
        let h = RunHandle {
            path,
            entries: entries.len(),
            bytes,
        };
        self.runs.push(h.clone());
        Ok(h)
    }

    /// 目录当前实际字节数（实测，不是累加值——两者不一致说明有文件被外部改动）。
    pub fn on_disk_bytes(&self) -> u64 {
        crate::file_bytes(&self.dir)
    }
}

impl Drop for TempArea {
    fn drop(&mut self) {
        // 异常路径也必须回收：临时文件残留是 §11.4「不发生不可控磁盘增长」的一部分。
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 一个已落盘游程的句柄。
#[derive(Debug, Clone)]
pub struct RunHandle {
    pub path: PathBuf,
    pub entries: usize,
    pub bytes: u64,
}

/// 单个游程的顺序读取游标（一次只在内存里保留一个条目）。
struct RunCursor {
    r: BufReader<File>,
    /// 当前游标之后还剩多少条目未读（不含 `key`/`count`）。
    left: usize,
    key: u64,
    count: u64,
    /// 是否还持有有效条目。
    live: bool,
}

impl RunCursor {
    fn open(h: &RunHandle) -> Result<Self, String> {
        let mut c = Self {
            r: BufReader::new(File::open(&h.path).map_err(|e| e.to_string())?),
            left: h.entries.saturating_sub(1),
            key: 0,
            count: 0,
            live: h.entries > 0,
        };
        if c.live {
            c.read_slot()?;
        }
        Ok(c)
    }

    fn read_slot(&mut self) -> Result<(), String> {
        let mut b = [0u8; ENTRY_BYTES];
        self.r
            .read_exact(&mut b)
            .map_err(|e| format!("游程读尽：{e}"))?;
        self.key = u64::from_be_bytes(b[..8].try_into().unwrap());
        self.count = u64::from_be_bytes(b[8..].try_into().unwrap());
        Ok(())
    }

    /// 消费当前条目并推进；耗尽后置 `live = false`。
    fn step(&mut self) -> Result<Option<(u64, u64)>, String> {
        if !self.live {
            return Ok(None);
        }
        let got = (self.key, self.count);
        if self.left == 0 {
            self.live = false;
        } else {
            self.left -= 1;
            self.read_slot()?;
        }
        Ok(Some(got))
    }
}

/// k 路归并多个有序游程，按键合并计数。
///
/// 归并结果必须是**可容纳**的：本函数把结果放进 `BTreeMap`，调用方
/// （[`crate::budget`]）负责先确认基数落在预算内，否则应继续分层归并而不是
/// 假装安全。这里返回读回的字节数供统计。
pub fn merge(runs: &[RunHandle]) -> Result<(BTreeMap<u64, u64>, u64), String> {
    let mut cursors: Vec<RunCursor> = Vec::new();
    for h in runs {
        cursors.push(RunCursor::open(h)?);
    }
    let mut out: BTreeMap<u64, u64> = BTreeMap::new();
    let mut read_bytes = 0u64;
    loop {
        // 取各游程当前最小键；空游程不参与。
        let mut min = None::<u64>;
        for c in cursors.iter().filter(|c| c.live) {
            min = Some(min.map_or(c.key, |m: u64| m.min(c.key)));
        }
        let Some(key) = min else { break };
        let mut total = 0u64;
        for c in cursors.iter_mut() {
            while c.live && c.key == key {
                let (_, n) = c.step()?.expect("live 游标必有当前条目");
                total += n;
                read_bytes += ENTRY_BYTES as u64;
            }
        }
        *out.entry(key).or_insert(0) += total;
    }
    Ok((out, read_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("poc08-spill-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn spill_then_merge_reproduces_exact_counts() {
        let root = tmp("merge");
        let mut area = TempArea::new(&root, "a").unwrap();
        // 两个游程故意在 key=5 上重叠，验证归并是相加而不是覆盖
        let r1 = area.spill(vec![(1, 10), (3, 30), (5, 50)]).unwrap();
        let r2 = area.spill(vec![(2, 20), (5, 5), (7, 70)]).unwrap();
        assert_eq!(area.runs.len(), 2);
        assert_eq!(area.run_bytes_total, 6 * ENTRY_BYTES as u64);
        let (merged, read) = merge(&[r1, r2]).unwrap();
        assert_eq!(merged.get(&1), Some(&10));
        assert_eq!(merged.get(&5), Some(&55), "同键必须相加");
        assert_eq!(merged.get(&7), Some(&70));
        assert_eq!(merged.len(), 5);
        assert_eq!(read, 6 * ENTRY_BYTES as u64, "六个条目全部读回");
        let area_dir = area.dir().to_path_buf();
        drop(area);
        // Drop 必须清干净临时区本身（磁盘增长可控的断言基础）；
        // 注意只能断言 area.dir()，root 是测试自己的沙箱父目录。
        assert!(!area_dir.exists(), "临时区未回收：{}", area_dir.display());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn spill_sorts_unsorted_input() {
        let root = tmp("sort");
        let mut area = TempArea::new(&root, "b").unwrap();
        let h = area.spill(vec![(9, 1), (2, 1), (7, 1)]).unwrap();
        assert_eq!(h.entries, 3);
        let (m, _) = merge(&[h]).unwrap();
        let keys: Vec<u64> = m.keys().copied().collect();
        assert_eq!(keys, vec![2, 7, 9]);
        assert_eq!(area.on_disk_bytes(), 3 * ENTRY_BYTES as u64);
    }

    #[test]
    fn many_runs_still_merge() {
        let root = tmp("many");
        let mut area = TempArea::new(&root, "c").unwrap();
        let mut handles = Vec::new();
        for i in 0..12u64 {
            let entries = vec![(i * 1_000, i + 1), (i * 1_000 + 5, 100)];
            handles.push(area.spill(entries).unwrap());
        }
        let (m, read) = merge(&handles).unwrap();
        assert_eq!(m.len(), 24, "12 个游程 × 2 键，其中 12 个互不相同");
        assert_eq!(m.get(&5), Some(&100));
        assert_eq!(m.get(&11_005), Some(&100));
        assert_eq!(read, 24 * ENTRY_BYTES as u64);
    }
}
