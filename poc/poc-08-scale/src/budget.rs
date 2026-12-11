//! 内存预算（§11.3 第 3 项）。
//!
//! 预算的意义不在「够用」，在**超了会怎样**。§11.4 第 2 条要求「超预算任务
//! 能够降级或拒绝」，所以本模块产出的是三态判定，而不是一个「没崩」的沉默结论：
//!
//! - [`Disposition::Passed`]　预估落在预算内，全内存跑；
//! - [`Disposition::Degraded`]　预估超预算 ⇒ 自动压低聚合键上限、走 [`crate::spill`]，
//!   结果仍完整但多花磁盘 I/O；
//! - [`Disposition::Rejected`]　连**不可压缩的固定底座**（读窗口 + 稀疏索引）都放不下
//!   ⇒ 直接拒绝，不假装能跑。
//!
//! 实测内存一律用**驻留集差值**（`poc-07-storage::metrics`），高水位只列不参与判定。

use std::path::Path;

use poc_07_storage::metrics::{timed, Delta};

/// 三态判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposition {
    Passed,
    Degraded(String),
    Rejected(String),
}

impl Disposition {
    pub fn label(&self) -> &'static str {
        match self {
            Disposition::Passed => "PASS",
            Disposition::Degraded(_) => "DEGRADED",
            Disposition::Rejected(_) => "REJECTED",
        }
    }
}

/// 预算计划（纯算术预估，跑之前就能给出结论）。
#[derive(Debug, Clone)]
pub struct Plan {
    pub budget_bytes: u64,
    /// 读窗口占用。
    pub block_bytes: usize,
    /// 稀疏索引预估字节。
    pub sparse_bytes: u64,
    /// 聚合表预估字节（按 `per_key_bytes` 估 HashMap 摊入成本）。
    pub agg_bytes: u64,
    /// 允许的聚合键上限（降级手段就是压这个数）。
    pub max_keys: usize,
    /// 不可压缩底座：读窗口 + 索引 + 固定开销。
    pub floor_bytes: u64,
    pub degraded: bool,
}

/// 每个聚合键的摊入成本。
///
/// `HashMap<u64,u64>` 的槽位本身 16 B，加上 hashbrown 的组结构与装载因子，
/// 取 40 B/键是**保守偏高**的估计：宁可提前降级，也不要预估不足导致实测爆内存。
pub const PER_KEY_BYTES: u64 = 40;

/// 按规模与基数做预算规划。
///
/// `threads` / `methods` 是基数画像（不是记录数）——聚合表大小由基数决定。
pub fn plan(
    records: u64,
    threads: u32,
    methods: u32,
    stride: u64,
    block_bytes: usize,
    budget_bytes: u64,
) -> Plan {
    let sparse_bytes = records / stride.max(1) * std::mem::size_of::<crate::index::Anchor>() as u64;
    // 两个维度都要留：thread×kind 与 method。
    let keys_needed = (threads as u64 * crate::data::Kind::ALL.len() as u64) + methods as u64;
    let agg_bytes = keys_needed * PER_KEY_BYTES;
    let floor_bytes = block_bytes as u64 + sparse_bytes + 16 * 1024 * 1024;
    if budget_bytes < floor_bytes {
        return Plan {
            budget_bytes,
            block_bytes,
            sparse_bytes,
            agg_bytes,
            max_keys: 0,
            floor_bytes,
            degraded: false,
        };
    }
    let room = budget_bytes.saturating_sub(floor_bytes);
    let degraded = agg_bytes > room;
    let max_keys = if degraded {
        // 降级：把键上限压进剩余空间，超出的部分溢写。
        (room / PER_KEY_BYTES).max(1_024) as usize
    } else {
        keys_needed.max(1_024) as usize
    };
    Plan {
        budget_bytes,
        block_bytes,
        sparse_bytes,
        agg_bytes,
        max_keys,
        floor_bytes,
        degraded,
    }
}

/// 一次预算受控运行的实测结论。
#[derive(Debug, Clone)]
pub struct Outcome {
    pub plan: Plan,
    pub disposition: Disposition,
    pub records: u64,
    pub keys: usize,
    pub spills: usize,
    pub spilled_bytes: u64,
    pub secs: f64,
    pub cpu_secs: f64,
    pub rss_delta_bytes: i64,
    pub high_water_bytes: u64,
    /// 结果完整性：聚合总计数必须等于记录数，否则降级把数据弄丢了。
    pub totals_match: bool,
}

/// 跑一次预算受控的聚合。
///
/// 预算的**预估**在计时块外完成，计时只量被测工作（POC-07 §12 第 2 条的纪律）。
pub fn run(raw: &Path, p: &Plan) -> Result<Outcome, String> {
    let disposition = if p.budget_bytes < p.floor_bytes {
        Disposition::Rejected(format!(
            "预算 {} MiB < 不可压缩底座 {} MiB（读窗口 {} B + 稀疏索引 {} B + 固定 16 MiB）",
            p.budget_bytes / 1_048_576,
            p.floor_bytes / 1_048_576,
            p.block_bytes,
            p.sparse_bytes
        ))
    } else if p.degraded {
        Disposition::Degraded(format!(
            "预估聚合表 {} MiB 超剩余预算 {} MiB ⇒ 键上限压到 {}，超出部分溢写",
            p.agg_bytes / 1_048_576,
            p.budget_bytes.saturating_sub(p.floor_bytes) / 1_048_576,
            p.max_keys
        ))
    } else {
        Disposition::Passed
    };

    if let Disposition::Rejected(_) = disposition {
        return Ok(Outcome {
            plan: p.clone(),
            disposition,
            records: 0,
            keys: 0,
            spills: 0,
            spilled_bytes: 0,
            secs: 0.0,
            cpu_secs: 0.0,
            rss_delta_bytes: 0,
            high_water_bytes: 0,
            totals_match: true,
        });
    }

    let tmp = raw.parent().unwrap_or(Path::new(".")).join("budget-tmp");
    let (result, secs, delta) = timed(|| aggregate(raw, &tmp, p));
    let (records, keys, spills, spilled_bytes, total, observed) = result?;
    Ok(Outcome {
        plan: p.clone(),
        disposition,
        records,
        keys,
        spills,
        spilled_bytes,
        secs,
        cpu_secs: delta.cpu_user_secs + delta.cpu_sys_secs,
        rss_delta_bytes: delta.rss_delta_bytes,
        high_water_bytes: delta.high_water_bytes,
        totals_match: total == observed && observed == records,
    })
}

/// 被计量的实际工作：流式读 + 预算受控聚合。
#[allow(clippy::type_complexity)]
fn aggregate(
    raw: &Path,
    tmp: &Path,
    p: &Plan,
) -> Result<(u64, usize, usize, u64, u64, u64), String> {
    use crate::agg::{Aggregator, Scope};
    use crate::data::{Record, REC_BYTES};
    use crate::spill::TempArea;
    use std::fs::File;

    let mut area = TempArea::new(tmp, "budget")?;
    let mut agg = Aggregator::new(Scope::Method, p.max_keys, &mut area);
    let f = File::open(raw).map_err(|e| e.to_string())?;
    let mut rd = crate::RecordReader::new(std::io::BufReader::new(f), p.block_bytes);
    let cap = (p.block_bytes / REC_BYTES).max(1);
    let mut batch: Vec<Record> = Vec::with_capacity(cap);
    let mut records = 0u64;
    while let Some((r, _off)) = rd.next_record().map_err(|e| format!("读失败：{e}"))? {
        batch.push(r);
        records += 1;
        if batch.len() >= cap {
            agg.feed_batch(&batch);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        agg.feed_batch(&batch);
    }
    let r = agg.finish()?;
    let out = (
        records,
        r.keys,
        r.spills,
        r.spilled_bytes,
        r.total(),
        r.observed,
    );
    drop(area);
    Ok(out)
}

/// 把 [`Delta`] 拆出来给报告用（避免上层依赖 poc-07 的类型）。
pub fn delta_cpu(d: &Delta) -> f64 {
    d.cpu_user_secs + d.cpu_sys_secs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::generate;

    /// 每个用例一个目录（共用会互相删掉对方的 manifest）。
    fn fixture(tag: &str, records: u64) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("poc08-budget-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ds = generate(&root, "S0", records, 32, 5_000, 1_000, |_| {}).unwrap();
        (root, ds.raw)
    }

    #[test]
    fn plan_is_monotonic_in_budget_and_cardinality() {
        // 两个预算都故意落在「装不下全表」区间，才能比 max_keys 的单调性；
        // 若预算宽到不需要降级，两者的键上限会相等（那不是 bug，是设计）。
        let tight = plan(1_000_000, 256, 5_000_000, 512, 4 << 20, 64 << 20);
        let loose = plan(1_000_000, 256, 5_000_000, 512, 4 << 20, 200 << 20);
        assert!(tight.degraded && loose.degraded, "本用例必须跑在降级区");
        assert_eq!(tight.sparse_bytes, loose.sparse_bytes);
        assert_eq!(tight.agg_bytes, loose.agg_bytes);
        assert!(
            tight.max_keys < loose.max_keys,
            "预算越大允许的键上限必须越高"
        );
        // 基数翻倍 ⇒ 预估必须跟着翻（聚合成本由基数驱动，不是记录数）
        let more = plan(1_000_000, 256, 10_000_000, 512, 4 << 20, 200 << 20);
        assert!(
            more.agg_bytes > loose.agg_bytes * 3 / 2,
            "{} vs {}",
            more.agg_bytes,
            loose.agg_bytes
        );
    }

    #[test]
    fn tiny_budget_is_rejected_not_silently_run() {
        // 关键反例：预算只有 1 MiB，连读窗口 + 固定底座都放不下 ⇒ 必须 REJECTED。
        // 如果实现「先跑了再说」，这条会返回 Passed，§11.4 第 2 条就是假结论。
        let (root, raw) = fixture("reject", 2_000);
        let p = plan(2_000, 32, 5_000, 512, 1 << 20, 1 << 20);
        let o = run(&raw, &p).unwrap();
        assert!(
            matches!(o.disposition, Disposition::Rejected(_)),
            "小预算必须被拒绝，实测 {:?}",
            o.disposition
        );
        assert_eq!(o.records, 0, "拒绝就不该产生任何工作");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn tight_budget_degrades_and_still_returns_complete_result() {
        let (root, raw) = fixture("degrade", 60_000);
        // 给一个「够底座但放不下全表」的预算：5_000 方法 × 40 B = 200 KB，
        // 把预算压到底座 + 极小余量 ⇒ 必然降级溢写。
        let floor = plan(60_000, 32, 5_000, 512, 64 << 10, 1 << 20);
        let budget = floor.floor_bytes + 8 * 1024;
        let p = plan(60_000, 32, 5_000, 512, 64 << 10, budget);
        assert!(p.degraded, "该预算必须触发降级");
        let o = run(&raw, &p).unwrap();
        assert!(matches!(o.disposition, Disposition::Degraded(_)));
        assert_eq!(o.records, 60_000);
        assert!(o.spills >= 1, "降级必须真的落盘，实测 {}", o.spills);
        assert!(o.totals_match, "降级不得丢计数");
        assert!(o.keys > 0);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn generous_budget_passes_without_spilling() {
        let (root, raw) = fixture("pass", 30_000);
        let p = plan(30_000, 32, 5_000, 512, 1 << 20, 256 << 20);
        let o = run(&raw, &p).unwrap();
        assert_eq!(o.disposition, Disposition::Passed);
        assert_eq!(o.spills, 0, "预算充足还溢写说明降级判定过松");
        assert_eq!(o.records, 30_000);
        assert!(o.totals_match);
        std::fs::remove_dir_all(root).ok();
    }
}
