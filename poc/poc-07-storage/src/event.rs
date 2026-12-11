//! 合成事件模型与确定性生成器（POC-07 负载，计划 §6）。
//!
//! 字段集取自 `JPA-02-012` §6/§24 的统一事件形态与 `JPA-07-005` §8.2 的分区键，
//! 只取实验需要的列，不引入 jpa-* Crate（JPA-09-005 §4.1）。
//!
//! 规模按 `JPA-08-004` §3.2/§6.2：S0 = 100 万事件为主基准，300 万为压力点。
//! 生成器使用自锁 LCG，**同种子同序列**，使三臂读到逐字节相同的输入，
//! 也让崩溃恢复用例能把「已写入行数」与「校验和」对得上。

/// 事件类型（`JPA-02-012` §24.1 EntityType 的实验子集）。
pub const EVENT_TYPES: [&str; 6] = [
    "CPU_SAMPLE",
    "GC_PAUSE",
    "THREAD_STATE",
    "METHOD_TRACE",
    "ALLOC_EVENT",
    "SPAN",
];

/// 一条待写入观测。
#[derive(Debug, Clone)]
pub struct Event {
    /// 序号（数据集内单调）
    pub seq: u64,
    /// 事件时间（纳秒，epoch）
    pub timestamp_ns: i64,
    /// 类型下标（见 [`EVENT_TYPES`]）
    pub type_idx: u8,
    /// JVM 实例
    pub jvm_id: u64,
    /// 线程 ID
    pub thread_id: u64,
    /// 方法名（来自固定池，模拟真实基数）
    pub method: &'static str,
    /// Trace ID，0 表示无链路上下文
    pub trace_id: u64,
    /// Span ID
    pub span_id: u64,
    /// 观测值（采样权重/暂停时长/分配字节）
    pub value: f64,
    /// 权重
    pub weight: u32,
}

/// 方法名池。列式臂依赖它的低基数做字典编码与谓词下推。
pub const METHOD_POOL: &[&str] = &[
    "com/acme/order/OrderService.submit",
    "com/acme/order/PriceCalculator.eval",
    "com/acme/cart/CartRepository.load",
    "com/acme/inventory/StockLock.acquire",
    "com/acme/pay/GatewayClient.charge",
    "java/util/HashMap.put",
    "java/lang/String.concat",
    "io/netty/channel/AbstractChannel.write",
    "com/acme/metrics/Reporter.flush",
    "com/acme/cache/LocalCache.get",
    "com/acme/serialize/JsonCodec.encode",
    "com/acme/security/TokenValidator.verify",
];

/// 固定起始时间，避免用 `SystemTime::now()` 造成三臂之间不可比。
pub const BASE_TS_NS: i64 = 1_700_000_000_000_000_000;

/// 确定性生成器。
pub struct Generator {
    state: u64,
    seq: u64,
}

impl Generator {
    /// 以固定种子构造（xorshift64*，足够快且分布可用）。
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed | 1,
            seq: 0,
        }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// 生成下一条事件。时间近似每 50µs 前进一条并带抖动，
    /// 使「时间范围查询」场景能命中真实的分块统计边界。
    ///
    /// 不叫 `next`：那会被误认为 `Iterator::next`（clippy 判定）。
    pub fn next_event(&mut self) -> Event {
        let seq = self.seq;
        self.seq += 1;
        let r = self.next_u64();
        let jitter = (r >> 40) % 120_000;
        Event {
            seq,
            timestamp_ns: BASE_TS_NS + (seq as i64) * 50_000 + jitter as i64,
            type_idx: (r % EVENT_TYPES.len() as u64) as u8,
            jvm_id: 1 + (r >> 8) % 4,
            thread_id: 1 + (r >> 17) % 240,
            method: METHOD_POOL[((r >> 33) % METHOD_POOL.len() as u64) as usize],
            trace_id: if r & 0b111 == 0 {
                0
            } else {
                1_000_000 + (r >> 21) % 200_000
            },
            span_id: (r >> 3) & 0xFFFF_FFFF,
            value: ((r % 100_000) as f64) / 100.0,
            weight: 1 + ((r >> 45) % 16) as u32,
        }
    }

    /// 生成 `n` 条。
    pub fn take(&mut self, n: usize) -> Vec<Event> {
        (0..n).map(|_| self.next_event()).collect()
    }
}

/// 单行摘要的公共骨架。参数是定长字段数组 + 方法名，
/// 数组顺序即参与摘要的字段顺序（改动等于改摘要定义）。
fn hash_row_fields(fields: [u64; 9], method: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |value: u64| {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for value in fields {
        mix(value);
    }
    for byte in method.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn row_hash(e: &Event) -> u64 {
    hash_row_fields(
        [
            e.seq,
            e.timestamp_ns as u64,
            u64::from(e.type_idx),
            e.jvm_id,
            e.thread_id,
            e.trace_id,
            e.span_id,
            u64::from(e.weight),
            e.value.to_bits(),
        ],
        e.method,
    )
}

fn row_hash_of(r: &Row) -> u64 {
    hash_row_fields(
        [
            r.seq,
            r.timestamp_ns as u64,
            u64::from(r.type_idx),
            r.jvm_id,
            r.thread_id,
            r.trace_id,
            r.span_id,
            u64::from(r.weight),
            r.value.to_bits(),
        ],
        &r.method,
    )
}

/// 对事件集合求**与顺序无关**的摘要，用于「数据完整性」指标（`JPA-07-005` §17.2）。
///
/// 三臂的读回顺序本就不同（A 按 seq、B 按插入块序、C 按时间索引序），
/// 完整性要考的是「同一批数据」而不是「同一个顺序」，因此逐行累加。
/// 用 `wrapping_add` 而不是 XOR：XOR 会让「同一行重复两次」互相抵消。
pub fn checksum(events: &[Event]) -> u64 {
    events
        .iter()
        .map(row_hash)
        .fold(0xcbf2_9ce4_8422_2325, u64::wrapping_add)
}

/// 读回一行时的等价摘要输入（列式/SQLite 读回的是重组后的同构元组）。
///
/// 直接在 `Row` 上算，不先转 `Event`：`Event.method` 是 `&'static str`，
/// 从回读的 `String` 提升需要泄漏字符串，100 万行会白泄漏几十 MB，
/// 把「内存峰值」指标污染成摘要过程自己的开销。
pub fn checksum_rows(rows: &[Row]) -> u64 {
    checksum_rows_ref(rows.iter())
}

/// 借用式摘要：崩溃恢复对账只需要对「生成器里存在的那段前缀」求和，
/// 走迭代器可以避开 100 万行 `clone()`。
/// 摘要本身是顺序无关的逐行累加，切片版与迭代器版必须等价。
pub fn checksum_rows_ref<'a>(rows: impl Iterator<Item = &'a Row>) -> u64 {
    rows.map(row_hash_of)
        .fold(0xcbf2_9ce4_8422_2325, u64::wrapping_add)
}

/// 后端读回的最小元组（不含 method 字符串以外可变长部分，便于统一校验）。
#[derive(Debug, Clone)]
pub struct Row {
    /// 序号
    pub seq: u64,
    /// 事件时间
    pub timestamp_ns: i64,
    /// 类型下标
    pub type_idx: u8,
    /// JVM 实例
    pub jvm_id: u64,
    /// 线程 ID
    pub thread_id: u64,
    /// 方法名
    pub method: String,
    /// Trace ID
    pub trace_id: u64,
    /// Span ID
    pub span_id: u64,
    /// 观测值
    pub value: f64,
    /// 权重
    pub weight: u32,
}

impl From<&Event> for Row {
    fn from(e: &Event) -> Self {
        Self {
            seq: e.seq,
            timestamp_ns: e.timestamp_ns,
            type_idx: e.type_idx,
            jvm_id: e.jvm_id,
            thread_id: e.thread_id,
            method: e.method.to_string(),
            trace_id: e.trace_id,
            span_id: e.span_id,
            value: e.value,
            weight: e.weight,
        }
    }
}

impl From<&Row> for Event {
    fn from(r: &Row) -> Self {
        Self {
            seq: r.seq,
            timestamp_ns: r.timestamp_ns,
            type_idx: r.type_idx,
            jvm_id: r.jvm_id,
            thread_id: r.thread_id,
            // 池内字符串是 &'static str 的副本，回读后按前缀匹配回原常量不可行，
            // 因此摘要只取字符串字节：见 method_label()。
            method: leak_label(&r.method),
            trace_id: r.trace_id,
            span_id: r.span_id,
            value: r.value,
            weight: r.weight,
        }
    }
}

/// 把回读的方法名提升为 `&'static str`。仅用于 PoC 的一次性进程，允许泄漏。
fn leak_label(text: &str) -> &'static str {
    Box::leak(text.to_string().into_boxed_str())
}

/// 事件类型的稳定标签。
pub fn type_label(idx: u8) -> String {
    EVENT_TYPES
        .get(usize::from(idx))
        .copied()
        .unwrap_or("UNKNOWN")
        .to_string()
}

/// 由标签反查下标，供 SQL 文本回读时使用。
pub fn type_index(label: &str) -> Option<u8> {
    EVENT_TYPES
        .iter()
        .position(|name| *name == label)
        .map(|pos| pos as u8)
}

/// 人类可读的规模标签（`JPA-08-004` §3.2 规模矩阵）。
pub fn scale_label(rows: usize) -> &'static str {
    match rows {
        0..=999 => "S4-tiny",
        1_000..=99_999 => "S3-small",
        100_000..=1_999_999 => "S0-main",
        2_000_000..=4_999_999 => "S1-pressure",
        _ => "S2-beyond",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(n: usize) -> Vec<Row> {
        let mut generator = Generator::new(0x1234);
        generator.take(n).iter().map(Row::from).collect()
    }

    /// 完整性指标的前提：三臂返回顺序不同，但摘要必须相同。
    #[test]
    fn checksum_ignores_row_order() {
        let mut data = sample(200);
        let forward = checksum_rows(&data);
        data.reverse();
        assert_eq!(forward, checksum_rows(&data), "摘要仍依赖顺序，三臂不可比");
    }

    #[test]
    fn checksum_detects_lost_and_torn_rows() {
        let data = sample(200);
        let base = checksum_rows(&data);
        assert_ne!(base, checksum_rows(&data[..199]), "丢一行没被发现");
        let mut torn = data.clone();
        torn[7].value += 1.0;
        assert_ne!(base, checksum_rows(&torn), "改一个字段没被发现");
        let mut renamed = data.clone();
        renamed[8].method = "com/acme/篡改/METHOD".to_string();
        assert_ne!(base, checksum_rows(&renamed), "方法名篡改没被发现");
    }

    /// 两个摘要入口必须等价（写入端吃 Event，读回端吃 Row）。
    #[test]
    fn event_and_row_checksums_agree() {
        let mut generator = Generator::new(0x9ABC);
        let events = generator.take(120);
        let rows: Vec<Row> = events.iter().map(Row::from).collect();
        assert_eq!(checksum(&events), checksum_rows(&rows));
    }

    /// 崩溃恢复对账用迭代器版：它必须与切片版逐字等价，否则「计数对了但
    /// 内容错了」这类静默差异会逃过报告。
    #[test]
    fn slice_and_iterator_checksums_agree() {
        let data = sample(400);
        assert_eq!(
            checksum_rows(&data),
            checksum_rows_ref(data.iter()),
            "迭代器版与切片版不一致"
        );
        // 部分集合（前缀）也必须可对账，这是恢复场景的真实用法。
        assert_eq!(
            checksum_rows(&data[..250]),
            checksum_rows_ref(data.iter().take(250))
        );
        assert_ne!(
            checksum_rows_ref(data.iter()),
            checksum_rows_ref(data.iter().take(399)),
            "丢尾巴没被发现"
        );
    }

    #[test]
    fn generator_is_deterministic_per_seed() {
        assert_eq!(checksum_rows(&sample(300)), checksum_rows(&sample(300)));
        let mut other = Generator::new(0x5A5A);
        let differing: Vec<Row> = other.take(300).iter().map(Row::from).collect();
        assert_ne!(
            checksum_rows(&sample(300)),
            checksum_rows(&differing),
            "种子不同却给出同一批数据"
        );
    }

    #[test]
    fn scale_labels_cover_the_matrix() {
        assert_eq!(scale_label(500), "S4-tiny");
        assert_eq!(scale_label(50_000), "S3-small");
        assert_eq!(scale_label(MAIN_MARKER), "S0-main");
        assert_eq!(scale_label(3_000_000), "S1-pressure");
        assert_eq!(scale_label(9_000_000), "S2-beyond");
    }

    const MAIN_MARKER: usize = 1_000_000;
}
