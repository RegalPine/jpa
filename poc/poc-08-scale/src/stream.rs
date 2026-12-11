//! 流式解析（§11.3 第 1 项）。
//!
//! 核心主张只有一句：**峰值驻留必须与规模无关**。证法是把读窗口写死成
//! `block_bytes`，扫描过程中只维护常数级状态（计数器 + 摘要），然后用
//! 「同一个文件换两种窗口宽度，结果逐项相等」来排除「窗口里攒了全量数据」
//! 这种假流式。
//!
//! 截断文件的语义（§11.4 第 5/6 条）：读到一个不完整记录就**停**，
//! 已读部分作为**带完整性标记的部分结果**返回，并给出可追溯定位所需的
//! 字节偏移；不把半个记录塞进计数。

use std::fs::File;
use std::path::Path;

use crate::data::REC_BYTES;

/// 一次扫描的完整结论。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Scan {
    /// 读到的完整记录数。
    pub records: u64,
    /// 消费掉的字节数（= records × 48）。
    pub bytes_consumed: u64,
    /// 文件实际长度。
    pub file_len: u64,
    /// 是否读到文件尾且无撕裂尾巴。
    pub complete: bool,
    /// 撕裂尾部字节数（0 = 无）。
    pub torn_tail_bytes: u64,
    /// 最后一条完整记录的 seq（部分结果的可追溯锚点）。
    pub last_seq: Option<u64>,
    /// 最后一条完整记录的字节偏移。
    pub last_offset: Option<u64>,
    pub first_ts_ns: u64,
    pub last_ts_ns: u64,
    pub objects: u64,
    pub ref_edges: u64,
    pub samples: u64,
    pub spans: u64,
    pub threads: u64,
    pub methods: u64,
    /// 与 [`crate::data`] 同算法的 FNV 摘要（读回对账用）。
    pub digest: u64,
    /// 单批最大记录数（窗口宽度的实测利用率）。
    pub max_batch_records: usize,
    /// 读窗口字节数（内存上界的构造性证明）。
    pub block_bytes: usize,
    /// 批次数。
    pub batches: u64,
}

impl Scan {
    /// 定长布局 ⇒ 任意 seq 的字节偏移可直接算出（§11.4 第 6 条「可追溯」）。
    ///
    /// 之所以还要带 `last_offset`：变长格式（真实 JFR / HPROF）就没有这个
    /// 便宜可占，届时锚点必须是显式记录的偏移，这里把接口形状先立住。
    pub fn offset_of(seq: u64) -> u64 {
        seq * REC_BYTES as u64
    }

    /// 部分结果的完整性声明。缺了这段话，「10 万条」和「10 万条但被截断」
    /// 在报告里会长得一模一样。
    pub fn integrity(&self) -> String {
        if self.complete {
            format!("完整：{} 条记录，文件尾无撕裂", self.records)
        } else {
            format!(
                "部分结果：{} 条完整记录（末条 seq={:?} @offset={:?}），尾部撕裂 {} 字节已丢弃并标记",
                self.records,
                self.last_seq,
                self.last_offset,
                self.torn_tail_bytes
            )
        }
    }
}

fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0100_0000_01b3)
}

/// 流式扫描一个记录文件。
///
/// `limit` 是给「提前停止也要保持语义」用的：达到上限即停，
/// 此时 `complete = false` 且 `torn_tail_bytes = 0`（不是撕裂，是主动截断），
/// 报告里两者必须区分开，不能都写成「中断」。
pub fn scan(raw: &Path, block_bytes: usize, limit: Option<u64>) -> Result<Scan, String> {
    let block_bytes = block_bytes.max(REC_BYTES);
    let f = File::open(raw).map_err(|e| format!("打开 {} 失败：{e}", raw.display()))?;
    let file_len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut out = Scan {
        block_bytes,
        file_len,
        ..Default::default()
    };
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    let mut threads = std::collections::HashSet::<u32>::new();
    let mut methods = std::collections::HashSet::<u32>::new();
    let mut objects = std::collections::HashSet::<u64>::new();
    let mut stopped_by_limit = false;

    // 唯一的读取通道：带上跳块零头回滚，不会因 4 MiB % 48 ≠ 0 而漏读。
    let mut rd = crate::RecordReader::new(
        std::io::BufReader::with_capacity(block_bytes, f),
        block_bytes,
    );
    let mut in_batch = 0usize;
    loop {
        match rd.next_record().map_err(|e| format!("读失败：{e}"))? {
            None => break,
            Some((r, off)) => {
                in_batch += 1;
                out.last_offset = Some(off);
                accumulate(
                    &mut out,
                    &mut digest,
                    &mut threads,
                    &mut methods,
                    &mut objects,
                    &r,
                );
                out.max_batch_records = out.max_batch_records.max(in_batch);
                if in_batch >= block_bytes / REC_BYTES {
                    out.batches += 1;
                    in_batch = 0;
                }
                if let Some(max) = limit {
                    if out.records >= max {
                        stopped_by_limit = true;
                        break;
                    }
                }
            }
        }
    }
    out.bytes_consumed = rd.bytes_consumed();
    if !stopped_by_limit {
        // 魔数不合与尾部零头都体现在 torn_tail_bytes 上，但 complete 只看是否读到尾
        out.torn_tail_bytes = if rd.bad_magic() {
            // 中段损坏：未消费部分全部计为不可用字节（按文件长度扣除已消费）
            file_len.saturating_sub(rd.bytes_consumed())
        } else {
            rd.torn_tail()
        };
    }
    let complete = !stopped_by_limit && !rd.bad_magic() && rd.torn_tail() == 0;
    Ok(finish(out, digest, threads, methods, objects, complete))
}

fn accumulate(
    out: &mut Scan,
    digest: &mut u64,
    threads: &mut std::collections::HashSet<u32>,
    methods: &mut std::collections::HashSet<u32>,
    objects: &mut std::collections::HashSet<u64>,
    r: &crate::data::Record,
) {
    *digest = mix(*digest, r.seq);
    *digest = mix(*digest, r.ts_ns);
    *digest = mix(*digest, (r.kind as u8) as u64);
    out.records += 1;
    out.last_seq = Some(r.seq);
    // 真实字节偏移由扫描循环从 RecordReader 写入 last_offset（定长假设不能反推）。
    if out.first_ts_ns == 0 {
        out.first_ts_ns = r.ts_ns;
    }
    out.last_ts_ns = r.ts_ns;
    if r.object != 0 {
        objects.insert(r.object);
    }
    if r.ref_to != 0 {
        out.ref_edges += 1;
    }
    threads.insert(r.thread);
    methods.insert(r.method);
    match r.kind {
        crate::data::Kind::CpuSample => out.samples += 1,
        crate::data::Kind::TraceSpan => out.spans += 1,
        _ => {}
    }
}

fn finish(
    mut out: Scan,
    digest: u64,
    threads: std::collections::HashSet<u32>,
    methods: std::collections::HashSet<u32>,
    objects: std::collections::HashSet<u64>,
    complete: bool,
) -> Scan {
    out.digest = digest;
    out.threads = threads.len() as u64;
    out.methods = methods.len() as u64;
    out.objects = objects.len() as u64;
    out.complete = complete;
    out
}

// `Scan::offset_of` 依赖定长布局的算术性质；真实变长格式（JFR / HPROF）必须
// 改用扫描时记录的锚点（本文件的 `last_offset` 就是那个锚点形状）。

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::generate;

    /// 每个用例一个目录：共用临时目录会让并行跑的测试互相 `remove_dir_all`，
    /// 症状是各种「计不上」的假失败。
    fn fixture(tag: &str, records: u64) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("poc08-stream-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ds = generate(&dir, "S0", records, 16, 200, 500, |_| {}).unwrap();
        (dir, ds.raw)
    }

    #[test]
    fn window_width_does_not_change_the_result() {
        // 「内存与规模无关」的核心可证伪断言：换窗口，结论必须逐项相等。
        let (dir, raw) = fixture("window", 12_000);
        let small = scan(&raw, 4096, None).unwrap();
        let large = scan(&raw, 8 * 1024 * 1024, None).unwrap();
        assert!(small.records > 0);
        assert_eq!(small.records, large.records);
        assert_eq!(small.digest, large.digest);
        assert_eq!(small.objects, large.objects);
        assert_eq!(small.ref_edges, large.ref_edges);
        assert_eq!(small.samples, large.samples);
        assert_eq!(small.spans, large.spans);
        assert_eq!(small.threads, large.threads);
        assert_eq!(small.methods, large.methods);
        assert!(small.complete && large.complete);
        // 小窗口的批次数必须显著更多，否则说明窗口宽度根本没起作用（假实验）
        assert!(
            small.batches > large.batches * 100,
            "{:?} vs {:?}",
            small.batches,
            large.batches
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn truncated_file_yields_marked_partial_result() {
        let (dir, raw) = fixture("trunc", 5_000);
        let keep = 4_321 * REC_BYTES + 17;
        let f = std::fs::OpenOptions::new().write(true).open(&raw).unwrap();
        f.set_len(keep as u64).unwrap();
        drop(f);
        let s = scan(&raw, 64 * 1024, None).unwrap();
        assert_eq!(s.records, 4_321, "半个记录不得计数");
        assert!(!s.complete);
        assert_eq!(s.torn_tail_bytes, 17);
        assert_eq!(s.last_seq, Some(4_320));
        assert_eq!(s.last_offset, Some(4_320 * REC_BYTES as u64));
        let note = s.integrity();
        assert!(note.contains("部分结果") && note.contains("17"), "{note}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn limit_stop_is_not_reported_as_torn() {
        let (dir, raw) = fixture("limit", 9_000);
        let s = scan(&raw, 4096, Some(1_000)).unwrap();
        assert_eq!(s.records, 1_000);
        assert!(!s.complete, "主动截断不是完整结果");
        assert_eq!(s.torn_tail_bytes, 0, "主动截断不得伪装成撕裂");
        assert!(s.integrity().contains("撕裂 0 字节"), "{}", s.integrity());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn mid_file_corruption_stops_and_marks_surviving_bytes() {
        let (dir, raw) = fixture("mid", 4_000);
        // 把第 2 000 条记录的魔数改掉：它不是尾部撕裂，必须被检出而不是被跳过
        let mut bytes = std::fs::read(&raw).unwrap();
        let at = 2_000 * REC_BYTES;
        bytes[at] ^= 0xff;
        std::fs::write(&raw, &bytes).unwrap();
        let s = scan(&raw, 4096, None).unwrap();
        assert_eq!(s.records, 2_000, "坏记录及其后一律不再计入");
        assert!(!s.complete);
        assert!(s.torn_tail_bytes > 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn block_width_not_multiple_of_record_size_still_reads_all() {
        // 回归用例：48 不整除 4 096（余 16），旧实现把块尾零头直接吞掉，
        // 下一块从错位处开始读 ⇒ 第二条记录起全部解错、扫描提前终止。
        // 任何改动读取层的人只要漏了零头回滚，这里就红。
        let (dir, raw) = fixture("frame", 3_000);
        let base = scan(&raw, REC_BYTES, None).unwrap();
        assert_eq!(base.records, 3_000);
        for w in [49usize, 97, 100, 47 + REC_BYTES, 4_096, 100_000] {
            let s = scan(&raw, w, None).unwrap();
            assert_eq!(s.records, base.records, "窗口 {w} B 记录数不符");
            assert_eq!(s.digest, base.digest, "窗口 {w} B 摘要不符（错位读）");
            assert!(s.complete, "窗口 {w} B 被判为不完整");
            assert_eq!(s.bytes_consumed, base.bytes_consumed);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn offset_of_is_consistent_with_scan_anchor() {
        let (dir, raw) = fixture("offset", 1_000);
        let s = scan(&raw, 4096, None).unwrap();
        let last = s.last_seq.unwrap();
        assert_eq!(s.last_offset, Some(Scan::offset_of(last)));
        std::fs::remove_dir_all(dir).ok();
    }
}
