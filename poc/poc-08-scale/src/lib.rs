//! POC-08：大规模数据处理验证（`JPA-09-004` §11）。
//!
//! 要回答的问题：**数据集从 10 万涨到千万级时，内存、CPU、磁盘和恢复能力还成立吗**。
//! §11.4 的六条通过条件没有一条能靠读代码回答，必须真造数据、真跑、真杀进程。
//!
//! 模块划分：
//! - [`data`]　确定性合成数据集：48 字节定长记录 + 唯一提交点（manifest）+ §11.2 八项规模计数
//! - [`stream`]　流式解析：定长块读取，内存与规模无关；截断文件产生**带完整性标记的部分结果**
//! - [`agg`]　批量聚合 + 高基数保护（超预算即溢写）
//! - [`spill`]　临时文件与有序游程落盘、k 路归并
//! - [`partition`]　按时间桶分区 + 分区裁剪证据（读了几个、跳了几个）
//! - [`index`]　时间稀疏索引 + 线程倒排；点查与范围扫描延迟
//! - [`budget`]　内存预算的三态判定（放行 / 降级 / 拒绝）
//! - [`parallel`]　并行分析加速比 + 与导入并发时的资源竞争
//! - [`recover`]　子进程 `SIGKILL` 中断后的恢复对账（committed 前缀 + seq 连续性）
//! - [`report`]　§11.2 / §11.3 / §11.4 的 JSON 与 console 同源输出（含 `/Users/` 脱敏）
//!
//! 资源采样口径全部复用 `poc-07-storage::metrics`：**驻留集差值**参与比较，
//! `ru_maxrss` 高水位只作上界不参与排序（POC-07 报告 §12 第 1 条的教训）。
//! 同理：**期望数据一律在计时块外生成后传入**，夹具开销不得混入被测指标
//! （POC-07 §12 第 2 条）。

pub mod agg;
pub mod budget;
pub mod data;
pub mod index;
pub mod parallel;
pub mod partition;
pub mod recover;
pub mod report;
pub mod spill;
pub mod stream;

pub use data::{Counts, Dataset, Record, REC_BYTES};

/// §11.2 规模等级：计划里只写了「小/常规/大型/超大/压力」，具体事件数由 P3 计划写死。
///
/// S4 不固定：先按 [`S4_DESIRED_RECORDS`] 申请，再按**当时磁盘余量**收窄，
/// 收不住就记 `NOT_REACHED` 并给出原因（不猜、不改口径）。
pub const LEVELS: [(&str, u64); 4] = [
    ("S0", 100_000),
    ("S1", 1_000_000),
    ("S2", 5_000_000),
    ("S3", 15_000_000),
];
/// S4 的期望规模（40 M 记录 × 48 B ≈ 1.92 GiB 原始文件）。
pub const S4_DESIRED_RECORDS: u64 = 40_000_000;

/// 每个等级的基数画像（线程 / 方法 / 对象上限）。
///
/// 为什么要分开定义：§11.3 的「查询索引」与「内存预算」结论高度依赖**列基数**——
/// 高基数下倒排表才是真吃内存的东西。只按记录数放大等于没做规模实验。
pub fn cardinality(level: &str) -> (u32, u32, u32) {
    match level {
        "S0" => (64, 2_000, 20_000),
        "S1" => (256, 20_000, 200_000),
        "S2" => (512, 80_000, 1_000_000),
        "S3" => (1_024, 150_000, 3_000_000),
        _ => (2_048, 250_000, 6_000_000),
    }
}

/// 流式读取的块字节数（§11.3「流式解析」的窗口粒度）。
///
/// 4 MiB：够摊薄系统调用，又远小于任何一档内存预算，且**不随规模放大**——
/// 「内存与规模无关」这件事只能靠固定窗口来证明。
pub const STREAM_BLOCK_BYTES: usize = 4 * 1024 * 1024;

/// 聚合器的键数上限（超过即触发 [`spill`] 落盘）。
pub const AGG_MAX_KEYS: usize = 200_000;

/// 分区数（按时间等分）。
pub const PARTITIONS: usize = 16;

/// 稀疏索引的采样间隔（每 N 条记录存一个 `(ts, offset)`）。
pub const INDEX_STRIDE: u64 = 512;

/// 默认内存预算（MiB）。§11.3「内存预算」是被**验证超限行为**的对象，
/// 不是「够用就行」的配置项，所以默认值刻意偏紧。
pub const DEFAULT_BUDGET_MB: u64 = 512;

/// 中断恢复的默认杀进程时刻（ms）。
pub const DEFAULT_KILL_MS: u64 = 400;

/// 单个文件字节数（转发到 `poc-07-storage` 的同一口径，避免两套实现）。
pub fn file_bytes(path: &std::path::Path) -> u64 {
    poc_07_storage::metrics::path_bytes(path)
}

/// 定宽记录流的读取器（带跳块余留）。
///
/// **为何需要一个专门的类型**：直接把文件读成 N 字节的块再 `chunks_exact`
/// 是个经典错——`block_bytes % REC_BYTES != 48` 整除时零头会被丢掉，
/// 下一块从错位处开始读，整个文件从第二条记录起就解错了。
/// 4 MiB 窗口 ÷ 48 B 正好不整除（余 16），所以这个 bug 一定会撞。
/// 本类型把不足一条的零头回滚到缓冲区头部再补读，保证不重不漏。
pub struct RecordReader<R: std::io::Read> {
    r: R,
    buf: Vec<u8>,
    /// 缓冲区里有效数据的终点。
    len: usize,
    /// 下一个待解记录的起点。
    pos: usize,
    /// 已返回的记录数。
    records: u64,
    /// 是否因魔数不合而停（区别于自然 EOF）。
    bad_magic: bool,
    /// 流结束时未能凑成一条记录的零头字节。
    torn: u64,
    done: bool,
}

impl<R: std::io::Read> RecordReader<R> {
    pub fn new(r: R, block_bytes: usize) -> Self {
        Self {
            r,
            buf: vec![0u8; block_bytes.max(data::REC_BYTES)],
            len: 0,
            pos: 0,
            records: 0,
            bad_magic: false,
            torn: 0,
            done: false,
        }
    }

    /// 已返回的记录数（等于消费字节 ÷ 48）。
    pub fn records(&self) -> u64 {
        self.records
    }

    /// 已消费的字节数（不含撕裂零头）。
    pub fn bytes_consumed(&self) -> u64 {
        self.records * data::REC_BYTES as u64
    }

    /// 因魔数不合而提前停下（文件中段损坏），而不是读到 EOF。
    pub fn bad_magic(&self) -> bool {
        self.bad_magic
    }

    /// 流结束后的尾部零头字节数。
    pub fn torn_tail(&self) -> u64 {
        self.torn
    }

    /// 补读至缓冲区满或 EOF；返回是否还能凑出一条。
    fn refill(&mut self) -> std::io::Result<bool> {
        // 把没消费完的零头滚到开头
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.len, 0);
            self.len -= self.pos;
            self.pos = 0;
        }
        while self.len < self.buf.len() {
            match std::io::Read::read(&mut self.r, &mut self.buf[self.len..]) {
                Ok(0) => break,
                Ok(n) => self.len += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(self.len - self.pos >= data::REC_BYTES)
    }

    /// 取下一条记录，附带它在文件里的字节偏移。
    /// `Ok(None)` 表示流结束（自然 EOF 或魔数不合），用 [`torn_tail`] /
    /// [`bad_magic`] 区分两种语义。
    pub fn next_record(&mut self) -> std::io::Result<Option<(data::Record, u64)>> {
        if self.done {
            return Ok(None);
        }
        loop {
            if self.len - self.pos >= data::REC_BYTES {
                let off = self.bytes_consumed();
                let chunk = &self.buf[self.pos..self.pos + data::REC_BYTES];
                match data::Record::decode(chunk) {
                    Some(r) => {
                        self.pos += data::REC_BYTES;
                        self.records += 1;
                        return Ok(Some((r, off)));
                    }
                    None => {
                        // 中段坏记录：停在这里，剩下的字节全算「不可用」
                        self.bad_magic = true;
                        self.torn = (self.len - self.pos) as u64;
                        self.done = true;
                        return Ok(None);
                    }
                }
            }
            if !self.refill()? {
                self.torn = (self.len - self.pos) as u64;
                self.done = true;
                return Ok(None);
            }
        }
    }
}

/// 读满一个固定宽度缓冲；返回 `false` 表示已到文件尾（含零头）。
///
/// **为何不能直接 `read()` 一次就完事**：`Read::read` 允许返回少于请求的字节数
/// （大文件、管道、 Interrupted 都可能），把它当 EOF 会让扫描在文件中途静默停下。
/// 本函数把短读循环满，只在真读不动时返回 false。
pub fn read_exact_or_eof(f: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled == buf.len())
}
