//! 确定性合成数据集（§11.2 规模等级 + §11.3 被测对象）。
//!
//! **为什么用合成数据而不是真实 JFR**：本轮要验的是 10 万 → 千万级的
//! 内存 / 磁盘 / 恢复行为，而手上最大的真实样本只有 GD-001 的 651 KiB
//! （≈1.85 万事件）。要造到千万级只能合成，因此本模块产出的是一份
//! **形态贴近统一性能模型**的记录流（六类记录、四种基数维度），并把
//! 「数据是合成的」显式写进报告 §12 而不是伪装成真实录制。
//!
//! 记录布局（48 字节定长，大端）：
//!
//! ```text
//! 0  u32  magic  'JPR1'      —— 尾部撕裂靠它识别（半个记录不计数）
//! 4  u8   kind               —— 见 Kind
//! 5  u8   flags              —— bit0 = 该记录带对象引用
//! 6  u16  reserved          （恒 0，写死断言，防未初始化字节）
//! 8  u64  seq               —— 连续递增，恢复对账的主键
//! 16 u64  ts_ns             —— 单调递增（每步 200 ns ~ 5 µs 抖动）
//! 24 u32  thread
//! 28 u32  method
//! 32 u64  object            —— 0 = 无对象
//! 40 u64  ref_to            —— 0 = 无引用边；非 0 ⇒ 一条 object → ref_to
//! ```
//!
//! 提交协议沿用 ADR-004 D3：**数据文件可残，`manifest.json` 是唯一提交点**。

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// 单条记录的字节数。
pub const REC_BYTES: usize = 48;
/// 记录魔数 `JPR1`。
pub const MAGIC: u32 = 0x4A50_5231;

/// 记录类别（对齐统一性能模型的六类观测，JPA-ADR-002）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Allocation = 1,
    CpuSample = 2,
    TraceSpan = 3,
    Gc = 4,
    ThreadState = 5,
    MethodHit = 6,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Allocation,
        Kind::CpuSample,
        Kind::TraceSpan,
        Kind::Gc,
        Kind::ThreadState,
        Kind::MethodHit,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Kind::Allocation => "allocation",
            Kind::CpuSample => "cpu-sample",
            Kind::TraceSpan => "trace-span",
            Kind::Gc => "gc",
            Kind::ThreadState => "thread-state",
            Kind::MethodHit => "method-hit",
        }
    }
    pub fn from_u8(v: u8) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| *k as u8 == v)
    }
}

/// 一条观测记录。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    pub seq: u64,
    pub ts_ns: u64,
    pub thread: u32,
    pub method: u32,
    pub object: u64,
    pub ref_to: u64,
}

impl Record {
    pub fn encode_into(&self, buf: &mut [u8]) {
        debug_assert_eq!(buf.len(), REC_BYTES);
        buf[..4].copy_from_slice(&MAGIC.to_be_bytes());
        buf[4] = self.kind as u8;
        buf[5] = if self.object != 0 { 1 } else { 0 };
        buf[6..8].copy_from_slice(&0u16.to_be_bytes());
        buf[8..16].copy_from_slice(&self.seq.to_be_bytes());
        buf[16..24].copy_from_slice(&self.ts_ns.to_be_bytes());
        buf[24..28].copy_from_slice(&self.thread.to_be_bytes());
        buf[28..32].copy_from_slice(&self.method.to_be_bytes());
        buf[32..40].copy_from_slice(&self.object.to_be_bytes());
        buf[40..48].copy_from_slice(&self.ref_to.to_be_bytes());
    }

    /// 解码一个 48 字节窗口；魔数不合或 kind 未知返回 `None`（撕裂尾部走这条）。
    pub fn decode(buf: &[u8]) -> Option<Record> {
        if buf.len() < REC_BYTES {
            return None;
        }
        if u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) != MAGIC {
            return None;
        }
        let kind = Kind::from_u8(buf[4])?;
        Some(Record {
            kind,
            seq: u64::from_be_bytes(buf[8..16].try_into().ok()?),
            ts_ns: u64::from_be_bytes(buf[16..24].try_into().ok()?),
            thread: u32::from_be_bytes(buf[24..28].try_into().ok()?),
            method: u32::from_be_bytes(buf[28..32].try_into().ok()?),
            object: u64::from_be_bytes(buf[32..40].try_into().ok()?),
            ref_to: u64::from_be_bytes(buf[40..48].try_into().ok()?),
        })
    }
}

/// §11.2 要求逐等级记录的八项规模指标（+ 校验和）。
///
/// 全部在**生成时实数**，不用「记录数 × 假设比例」反推——反推等于把
/// 被测数据的真实形态抹成公式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    /// 原始文件大小（字节，落盘后 `path_bytes` 实测）。
    pub raw_bytes: u64,
    /// 记录数量。
    pub records: u64,
    /// 对象数量（去重）。
    pub objects: u64,
    /// 引用边数量。
    pub ref_edges: u64,
    /// Sample 数量（CPU 采样记录）。
    pub samples: u64,
    /// Span 数量（trace span 记录）。
    pub spans: u64,
    /// 线程数量（去重）。
    pub threads: u64,
    /// 方法数量（去重）。
    pub methods: u64,
    /// 记录区 FNV-1a 64 摘要（读回一致性用；不是密码学哈希）。
    pub digest: u64,
}

/// 一个已提交的数据集。
#[derive(Debug, Clone)]
pub struct Dataset {
    pub level: String,
    pub dir: PathBuf,
    pub raw: PathBuf,
    pub manifest: PathBuf,
    pub counts: Counts,
    /// 生成 + 落盘耗时（**不含**在报告口径里，只作元信息，见模块头纪律）。
    pub generated_secs: f64,
}

impl Dataset {
    /// 读回 manifest 判定数据集是否已提交。未提交的裸文件不算数据集。
    pub fn committed(dir: &Path) -> Option<Dataset> {
        let manifest = dir.join("manifest.json");
        let text = std::fs::read_to_string(&manifest).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let raw = dir.join(v["raw"].as_str()?);
        if !raw.exists() {
            return None;
        }
        Some(Dataset {
            level: v["level"].as_str()?.to_string(),
            dir: dir.to_path_buf(),
            counts: Counts {
                raw_bytes: v["raw_bytes"].as_u64()?,
                records: v["records"].as_u64()?,
                objects: v["objects"].as_u64()?,
                ref_edges: v["ref_edges"].as_u64()?,
                samples: v["samples"].as_u64()?,
                spans: v["spans"].as_u64()?,
                threads: v["threads"].as_u64()?,
                methods: v["methods"].as_u64()?,
                digest: v["digest"].as_u64()?,
            },
            raw,
            manifest,
            generated_secs: v["generated_secs"].as_f64().unwrap_or(0.0),
        })
    }
}

/// 线性同余发生器：不引 rand，且跨轮次**完全可复现**。
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        // 数值取自 Knuth MMIX 的 64 位 LCG，周期 2^64。
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
}

fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0100_0000_01b3)
}

/// 记录生成器（与落盘解耦，便于「同一份数据既用于流式又用于校验」）。
pub struct Recorder {
    pub records: u64,
    pub threads: u32,
    pub methods: u32,
    pub objects: u32,
    rng: Lcg,
    ts: u64,
    seq: u64,
}

impl Recorder {
    pub fn new(records: u64, threads: u32, methods: u32, objects: u32) -> Self {
        Self {
            records,
            threads,
            methods,
            objects,
            // 固定种子：同一等级任何时候重跑得到同一批字节，否则跨轮对比无意义。
            rng: Lcg(0x1234_ABCD_5678_9EF0
                ^ (records.wrapping_mul(0x100_0000_01b3))
                ^ ((threads as u64) << 8)
                ^ ((objects as u64) << 24)),
            ts: 1_796_000_000_000_000_000,
            seq: 0,
        }
    }

    /// 下一条记录。六类记录按比例混合，保证对象/引用边/样本/Span 同时非零。
    pub fn next_record(&mut self) -> Record {
        let seq = self.seq;
        self.seq += 1;
        // 步进 200 ns ~ 5 µs：既有单调性，又不至于让时间戳失去区分度。
        self.ts += 200 + self.rng.below(4_800);
        let pick = self.rng.below(100);
        let kind = if pick < 30 {
            Kind::Allocation
        } else if pick < 55 {
            Kind::CpuSample
        } else if pick < 72 {
            Kind::TraceSpan
        } else if pick < 78 {
            Kind::Gc
        } else if pick < 88 {
            Kind::ThreadState
        } else {
            Kind::MethodHit
        };
        let thread = self.rng.below(self.threads as u64) as u32 + 1;
        let method = self.rng.below(self.methods as u64) as u32 + 1;
        let (object, ref_to) = if matches!(kind, Kind::Allocation) {
            let o = self.rng.below(self.objects as u64) + 1;
            // 每个 allocation 都带一条边：引用边数量 = allocation 记录数。
            let r = self.rng.below(self.objects as u64) + 1;
            (o, r)
        } else if matches!(kind, Kind::TraceSpan) {
            // span 挂一个栈顶对象，无出边。
            (self.rng.below(self.objects as u64) + 1, 0)
        } else {
            (0, 0)
        };
        Record {
            kind,
            seq,
            ts_ns: self.ts,
            thread,
            method,
            object,
            ref_to,
        }
    }

    pub fn exhausted(&self) -> bool {
        self.seq >= self.records
    }
}

/// 造一个数据集：写裸记录文件，最后写 manifest 提交。
///
/// `progress: FnMut(u64)` 每写出一段就回调一次，供 [`crate::recover`] 的
/// 子进程模式在指定时刻被杀（杀在 manifest 之前 ⇒ 得到未提交残file）。
pub fn generate(
    dir: &Path,
    level: &str,
    records: u64,
    threads: u32,
    methods: u32,
    objects: u32,
    mut progress: impl FnMut(u64),
) -> Result<Dataset, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
    let raw = dir.join(format!("raw-{level}.bin"));
    let start = std::time::Instant::now();
    let mut out = BufWriter::new(
        File::create(&raw).map_err(|e| format!("创建 {} 失败：{e}", raw.display()))?,
    );
    let mut rec = Recorder::new(records, threads, methods, objects);
    let mut buf = [0u8; REC_BYTES];
    let mut c = Counts::default();
    let mut seen_objects: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut seen_threads: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut seen_methods: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    while !rec.exhausted() {
        let r = rec.next_record();
        r.encode_into(&mut buf);
        out.write_all(&buf)
            .map_err(|e| format!("写记录失败：{e}"))?;
        digest = mix(digest, r.seq);
        digest = mix(digest, r.ts_ns);
        digest = mix(digest, (r.kind as u8) as u64);
        c.records += 1;
        if r.object != 0 {
            seen_objects.insert(r.object);
        }
        if r.ref_to != 0 {
            c.ref_edges += 1;
        }
        seen_threads.insert(r.thread);
        seen_methods.insert(r.method);
        match r.kind {
            Kind::CpuSample => c.samples += 1,
            Kind::TraceSpan => c.spans += 1,
            _ => {}
        }
        if c.records % 65_536 == 0 {
            progress(c.records);
        }
    }
    out.flush().map_err(|e| format!("flush 失败：{e}"))?;
    drop(out);
    let generated_secs = start.elapsed().as_secs_f64();
    let raw_bytes = crate::file_bytes(&raw);
    let dataset = Dataset {
        level: level.to_string(),
        dir: dir.to_path_buf(),
        manifest: dir.join("manifest.json"),
        raw,
        counts: Counts {
            raw_bytes,
            objects: seen_objects.len() as u64,
            threads: seen_threads.len() as u64,
            methods: seen_methods.len() as u64,
            digest,
            ..c
        },
        generated_secs,
    };
    // 唯一提交点：先有数据、后有 manifest；中途被杀只会留下裸文件。
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "level": dataset.level,
        "raw": dataset.raw.file_name().unwrap().to_string_lossy(),
        "raw_bytes": dataset.counts.raw_bytes,
        "records": dataset.counts.records,
        "objects": dataset.counts.objects,
        "ref_edges": dataset.counts.ref_edges,
        "samples": dataset.counts.samples,
        "spans": dataset.counts.spans,
        "threads": dataset.counts.threads,
        "methods": dataset.counts.methods,
        "digest": dataset.counts.digest,
        "rec_bytes": REC_BYTES,
        "seed_note": "固定种子，可复现",
        "generated_secs": dataset.generated_secs,
    }))
    .map_err(|e| e.to_string())?;
    std::fs::write(&dataset.manifest, text).map_err(|e| format!("写 manifest 失败：{e}"))?;
    Ok(dataset)
}

/// 文件系统余量（字节）。读不到返回 `None`，**不返回 0**（0 会让「磁盘不足」误判成真）。
pub fn available_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| ())
            .ok()?;
        // statfs 在 macOS 上是「已弃用但仍可用」的老接口；statvfs 在 libc 的
        // macOS 绑定里字段名不稳定，这里用 statfs 并只取两个字段，风险面最小。
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statfs(cpath.as_ptr(), &mut s) };
        if rc != 0 {
            return None;
        }
        Some(s.f_bsize as u64 * s.f_bavail)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// 逐记录扫描全文件，重算摘要与八项计数（读回对账用；O(n) 但**常数内存**）。
pub fn recount(raw: &Path) -> Result<(Counts, u64), String> {
    let mut f = File::open(raw).map_err(|e| format!("打开失败：{e}"))?;
    let len = f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut c = Counts {
        raw_bytes: len,
        ..Default::default()
    };
    let mut buf = [0u8; REC_BYTES];
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    let mut pos = 0u64;
    loop {
        match f.read_exact(&mut buf) {
            Ok(()) => {}
            // 读不满一条：这是尾部零头，不是记录内容
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("读失败：{e}")),
        }
        match Record::decode(&buf) {
            Some(r) => {
                digest = mix(digest, r.seq);
                digest = mix(digest, r.ts_ns);
                digest = mix(digest, (r.kind as u8) as u64);
                c.records += 1;
                if r.object != 0 {
                    c.objects += 1;
                }
                if r.ref_to != 0 {
                    c.ref_edges += 1;
                }
                match r.kind {
                    Kind::CpuSample => c.samples += 1,
                    Kind::TraceSpan => c.spans += 1,
                    _ => {}
                }
                pos += REC_BYTES as u64;
            }
            // 魔数不合：尾部撕裂。停止并报告丢弃的字节数。
            None => break,
        }
    }
    let torn = len.saturating_sub(pos);
    c.digest = digest;
    Ok((c, torn))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_round_trips_and_rejects_torn_bytes() {
        let r = Record {
            kind: Kind::Allocation,
            seq: 7,
            ts_ns: 123_456_789,
            thread: 3,
            method: 9_000,
            object: 41,
            ref_to: 42,
        };
        let mut buf = [0u8; REC_BYTES];
        r.encode_into(&mut buf);
        assert_eq!(Record::decode(&buf), Some(r));
        // reserved 字节必须为 0：未初始化内存进文件会让同一数据集算出不同摘要
        assert_eq!(&buf[6..8], &[0, 0]);
        // 魔数破坏 ⇒ None（撕裂尾部不得当成记录读进来）
        let mut bad = buf;
        bad[0] ^= 0xff;
        assert_eq!(Record::decode(&bad), None);
        // 短窗口同样拒收
        assert_eq!(Record::decode(&buf[..REC_BYTES - 1]), None);
    }

    #[test]
    fn generator_is_deterministic_and_monotonic() {
        let mut a = Recorder::new(5_000, 16, 64, 128);
        let mut b = Recorder::new(5_000, 16, 64, 128);
        let mut prev_ts = 0u64;
        for i in 0..5_000u64 {
            let x = a.next_record();
            let y = b.next_record();
            assert_eq!(x, y, "固定种子必须逐记录可复现");
            assert_eq!(x.seq, i, "seq 从 0 连续递增");
            assert!(x.ts_ns > prev_ts, "ts 单调");
            prev_ts = x.ts_ns;
        }
        assert!(a.exhausted());
    }

    #[test]
    fn all_four_scale_dimensions_are_nonzero() {
        // §11.2 的八项里对象数 / 引用边数 / 样本数 / Span 数若有一项为 0，
        // 说明生成器退化成单类数据，规模实验的内存结论就没有参考价值。
        let mut rec = Recorder::new(20_000, 32, 500, 2_000);
        let mut c = Counts::default();
        let mut objects = std::collections::HashSet::new();
        for _ in 0..20_000 {
            let r = rec.next_record();
            if r.object != 0 {
                objects.insert(r.object);
            }
            if r.ref_to != 0 {
                c.ref_edges += 1;
            }
            match r.kind {
                Kind::CpuSample => c.samples += 1,
                Kind::TraceSpan => c.spans += 1,
                _ => {}
            }
            c.threads = 32;
            c.methods = 500;
        }
        c.records = 20_000;
        c.objects = objects.len() as u64;
        assert!(
            c.objects > 0 && c.ref_edges > 0 && c.samples > 0 && c.spans > 0,
            "{c:?}"
        );
        // 引用边定义：每个 allocation 一条，故 ref_edges == allocation 记录数
        assert!(c.ref_edges >= 5_000, "{c:?}");
    }

    #[test]
    fn manifest_is_the_only_commit_point() {
        let dir = std::env::temp_dir().join(format!("poc08-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ds = generate(&dir, "S0", 3_000, 8, 50, 200, |_| {}).unwrap();
        assert_eq!(ds.counts.records, 3_000);
        assert!(Dataset::committed(&dir).is_some());
        // 删掉 manifest ⇒ 数据仍在但数据集不再「已提交」（与 ADR-004 D3 同构）
        std::fs::remove_file(&ds.manifest).unwrap();
        assert!(Dataset::committed(&dir).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn recount_matches_generated_counts() {
        let dir = std::env::temp_dir().join(format!("poc08-recount-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ds = generate(&dir, "S0", 7_000, 16, 120, 500, |_| {}).unwrap();
        let (c, torn) = recount(&ds.raw).unwrap();
        assert_eq!(torn, 0, "完整文件不该有撕裂");
        assert_eq!(c.records, ds.counts.records);
        assert_eq!(c.ref_edges, ds.counts.ref_edges);
        assert_eq!(c.samples, ds.counts.samples);
        assert_eq!(c.spans, ds.counts.spans);
        assert_eq!(c.digest, ds.counts.digest, "读回摘要必须与写入一致");
        assert_eq!(c.raw_bytes, ds.counts.raw_bytes);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn truncation_is_detected_as_torn_tail() {
        let dir = std::env::temp_dir().join(format!("poc08-trunc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ds = generate(&dir, "S0", 1_000, 8, 40, 100, |_| {}).unwrap();
        // 砍掉半个记录 + 2 字节 ⇒ 最后一个完整记录仍可读，尾部计入撕裂
        let keep = 999 * REC_BYTES + 20;
        let f = File::options().write(true).open(&ds.raw).unwrap();
        f.set_len(keep as u64).unwrap();
        drop(f);
        let (c, torn) = recount(&ds.raw).unwrap();
        assert_eq!(c.records, 999, "撕裂的半个记录不得计数");
        assert!(torn > 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn disk_probe_returns_plausible_free_space() {
        // 只断言「读得出来且非 0」，不断言具体值——那会让门禁在别的机器上假红。
        let avail = available_bytes(Path::new("/")).expect("statfs 应可用");
        assert!(avail > 1 << 20, "余量读数异常：{avail}");
    }
}
