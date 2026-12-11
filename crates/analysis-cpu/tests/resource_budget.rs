//! 资源上界与降级诚实性验收（计划 Stage 3.5 / §13.3 / 风险表「键基数建模 + max_keys 溢写降级」）。
//!
//! # 为什么正确性测试不够，还要这一份
//!
//! `golden_aggregation.rs` 证明「数字对」，`semantics.rs` 证明「乱加被拦」，两者都
//! 与**规模**无关。而 P4 的真实失败模式是「十万级样本把内存吃穿」——那不是算错，
//! 是根本跑不完。所以这里断言的是**成本函数**：内存随什么增长、随什么不增长。
//!
//! # 断言的形态：成本函数而不是绝对字节数
//!
//! 绝对字节门槛会在换机器、换 allocator 版本、换测试顺序时变成随机红灯。真正要
//! 锁住的是**比例关系**：
//!
//! - 样本数 ×100 而键基数不变 ⇒ 增量几乎不变（聚合是 O(键数)，不是 O(样本数)）；
//! - 键基数 ×10 而样本数不变 ⇒ 增量随之上一个量级；
//! - 开了键预算 ⇒ 同样 20 000 键的输入，增量被压回预算量级，且结果自称不完整。
//!
//! # 为什么用 `live_bytes()` 做比例断言、`peak_bytes()` 做上界断言
//!
//! `PEAK_BYTES` 是**进程级单调高水位**，且同一二进制的其他测试也往里抬。用它做
//! 跨轮次的比例比较会得到取决于执行顺序的数字。因此：
//! - 比例断言用 `live_bytes()` 的前后增量（可归因于本轮）；
//! - `peak_bytes()` 用来断言「分配器真的生效」与「峰值 ≥ 本轮增量」这类上界/存在性，
//!   并验证它随键基数上抬——计划点名的就是这个量，所以两个都用，各说各的话。
//!
//! 重测量的两个用例标 `#[ignore]`：它们要独占机器、且要 release 档才有意义，
//! 由 `scripts/baseline.sh` 显式调用（同 `app-cli/tests/perf_baseline.rs` 的纪律）。
//! 不标 ignore 的用例只做小额分配，验证的是降级的**语义**而不是字节数，
//! 因此可以进常规测试轮。
//!
//! # 为什么这个文件还兼任 release 档的奇偶校验
//!
//! `baseline.sh` 是以 `--release` 跑整个文件的（含不标 ignore 的用例）。这不是为了
//! 测速度，而是为了**在 release 代码上跑一遍语义断言**：首轮实测就抓到了
//! 「有副作用的调用被写在 `debug_assert!` 参数位上」——四个轴的吸收在 release
//! 下全变空操作，格子数 0、权重 0，而 debug 档测试全绿。只跑 debug 的门禁
//! 永远抓不到这一类缺陷，所以 `a_residual_key_is_absent_...`、
//! `degradation_flows_out_...` 这两条带硬数字的用例必须在 release 下也跑一遍。
//!
//! # 首轮实测基线（Apple silicon / release / 2026-12，供后面跳变对比）
//!
//! | 量 | 实测值 |
//! |---|---|
//! | 2 000 键一轮 `live_bytes` 增量 | ≈ 1.36 MB |
//! | 同键样本 ×100 的增量 | 1.36 MB（逐字节相同 ⇒ 与样本数无关）|
//! | 20 000 键一轮增量 | ≈ 13.5 MB |
//! | 每键成本 | ≈ 410–680 B |
//! | 20 000 键不设限 vs 预算 1 000 | 8.21 MB → 0.68 MB（格子 20 000 → 1 000）|
//!
//! 门槛不拿这些数做绝对判定（换机器就变），只用它们的**比例**与**同带**关系。
//!
//! 运行：
//! ```text
//! cargo test --offline --release -p jpa-analysis-cpu --test resource_budget -- --ignored --nocapture
//! ```

use std::sync::{Mutex, MutexGuard};

use jpa_analysis_cpu::aggregate::{Aggregation, Aggregator, FrameKey};
use jpa_analysis_cpu::metric::{Denominator, FrameTree};
use jpa_domain::ids::{RecordingId, SampleId, StackId};
use jpa_domain::profile::{
    Frame, FrameType, ProfileType, Sample, SampleWeight, Stack, StackStatus, ThreadAttribution,
    WeightSemantics, WeightUnit,
};
use jpa_kernel::{CountingGlobalAllocator, Timestamp};

/// 安装计数分配器：库自身不安装（避免劫持宿主进程），由二进制入口决定。
#[global_allocator]
static COUNTER: CountingGlobalAllocator = CountingGlobalAllocator::new();

/// 被测键基数（方法轴与栈轴同为这个数）。取 20 000 是为了让增量远高于
/// 测试框架与运行时底座的噪声（实测每键成本在数百字节量级）。
const SMALL_KEYS: usize = 2_000;
const LARGE_KEYS: usize = 20_000;
/// 大基数场景下「小预算」的取值。
const TIGHT_BUDGET: usize = 1_000;

/// 峰值与存活量都是进程级全局量：并行跑的测试会互相污染绝对值。
/// 因此重测量用例串行化——其余用例只做 KB 级分配，不构成噪声。
static MEASURE_SENSITIVE: Mutex<()> = Mutex::new(());

/// 需要抬高峰值的产物一律挂到进程结束。
///
/// 与 `task/tests/resource_budget.rs` 同一个理由：`PEAK_BYTES` 单调不减，且
/// 先跑的测试释放回 arena 后，后跑的测试可能只是复用同一块而纹丝不动——
/// 「峰值随键基数上抬」就成了顺序依赖。挂住之后每次都必须拿到新页。
/// 代价是本测试二进制多占若干 MB，进程退出即回收。
static RESIDENT: Mutex<Vec<Aggregation>> = Mutex::new(Vec::new());

fn lock_measurement() -> MutexGuard<'static, ()> {
    MEASURE_SENSITIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn retain(result: &Aggregation) {
    RESIDENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(result.clone());
}

// ---------------------------------------------------------------------------
// 造负载
// ---------------------------------------------------------------------------

/// 造 `keys` 条**单帧栈**，帧名互不相同 ⇒ 方法轴与栈轴的键基数都等于 `keys`。
///
/// 单帧栈是刻意的：深度大于 1 会让「一条样本贡献多少键」变成隐变量，
/// 成本函数就说不清了。深度维度由 [`deep_workload`] 单独覆盖。
fn flat_workload(keys: usize) -> Vec<(Stack, Sample)> {
    let recording = RecordingId::nil();
    (0..keys)
        .map(|index| {
            let name = format!("f{index:06}");
            let mut stack = Stack::new(StackId::new(), recording, 1);
            stack.stack_status = StackStatus::Complete;
            let mut frame = Frame::new(name.clone(), 0, FrameType::MethodFrame);
            frame.symbol_name = Some(name);
            stack.push_frame(frame);
            let mut sample = Sample::new(
                SampleId::new(),
                recording,
                Timestamp::from_unix_millis(1_700_000_000_000),
                // 权重取整数：求和逐位可复现，比较结果时才不需要容差
                SampleWeight::raw(3.0, WeightUnit::Count, WeightSemantics::SampleCount),
                "collapsed",
            )
            .expect("original_event_type 非空");
            sample.stack_reference = Some(stack.stack_id);
            sample.attribution = ThreadAttribution::Direct;
            (stack, sample)
        })
        .collect()
}

/// 造 `keys` 条深度 `depth` 的栈（帧名全局唯一 ⇒ 方法轴键数 = keys × depth）。
fn deep_workload(keys: usize, depth: usize) -> Vec<(Stack, Sample)> {
    let recording = RecordingId::nil();
    (0..keys)
        .map(|stack_index| {
            let mut stack = Stack::new(StackId::new(), recording, depth as u32);
            stack.stack_status = StackStatus::Complete;
            for (depth_index, name) in (0..depth)
                .map(|frame_index| format!("s{stack_index:04}f{frame_index:03}"))
                .enumerate()
            {
                let mut frame =
                    Frame::new(name.clone(), depth_index as u32, FrameType::MethodFrame);
                frame.symbol_name = Some(name);
                stack.push_frame(frame);
            }
            let mut sample = Sample::new(
                SampleId::new(),
                recording,
                Timestamp::from_unix_millis(1_700_000_000_000),
                SampleWeight::raw(2.0, WeightUnit::Count, WeightSemantics::SampleCount),
                "collapsed",
            )
            .expect("original_event_type 非空");
            sample.stack_reference = Some(stack.stack_id);
            sample.attribution = ThreadAttribution::Direct;
            (stack, sample)
        })
        .collect()
}

/// 把同一批 (栈, 样本) 重复吸收 `repeats` 次。
///
/// 重复引用同一条栈**正是真实 Profile 的形态**（同一路径被采到多次），因此
/// 样本数可以远高于栈数，而工作集本身不需要按样本数膨胀——这让「成本随键数
/// 而非样本数」这条断言可以只用几 MB 的输入就跑出 100× 的样本数差。
fn drive(workload: &[(Stack, Sample)], repeats: usize, key_limit: Option<usize>) -> Aggregation {
    let mut aggregator = Aggregator::with_key_budget(ProfileType::CpuSampling, 0, key_limit);
    for _ in 0..repeats {
        for (stack, sample) in workload {
            aggregator
                .absorb(stack, sample)
                .expect("同口径样本必须全部吸收");
        }
    }
    aggregator.finish().expect("有数据")
}

/// 一轮测量：返回 (`live_bytes` 增量, 本轮后的峰值, 产物)。
///
/// 只做测量、不做门槛判定；断言写在用例正文里，这样同一份测量数据可以
/// 同时支撑「比例」与「上界」两种说法。
fn measure(
    workload: &[(Stack, Sample)],
    repeats: usize,
    key_limit: Option<usize>,
) -> (u64, u64, Aggregation) {
    let before = CountingGlobalAllocator::live_bytes();
    let result = drive(workload, repeats, key_limit);
    let after = CountingGlobalAllocator::live_bytes();
    let peak = CountingGlobalAllocator::peak_bytes();
    retain(&result);
    (after.saturating_sub(before), peak, result)
}

/// 与 [`drive`] 同批数据建一棵树。
///
/// 热点出口（[`hotspots`]）需要树才能出调用栈轴，因此这里必须建**同一批**样本的树：
/// `hotspots` 的分母取自聚合结果、形状取自树，两者不同源就让断言失去意义。
fn tree_of(workload: &[(Stack, Sample)]) -> FrameTree {
    let mut tree = FrameTree::new(ProfileType::CpuSampling);
    for (stack, sample) in workload {
        tree.absorb(stack, sample).expect("同口径样本必须成树");
    }
    tree
}

/// 把聚合结果渲染成稳定文本（分片等价性的比对载体）。
fn render(aggregation: &Aggregation) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "total={} absorbed={} observed={} stacks={} depth={}\n",
        aggregation.total_weight(),
        aggregation.absorbed(),
        aggregation.observed(),
        aggregation.stack_count(),
        aggregation.depth_max(),
    ));
    for (key, cell) in aggregation.methods().rows() {
        out.push_str(&format!(
            "{}|{}|{}|{}\n",
            key.display(),
            cell.total(),
            cell.own(),
            cell.total_count(),
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// 1. 成本函数：峰值随键基数而非样本数增长
// ---------------------------------------------------------------------------

#[test]
#[ignore = "资源峰值测量需要独占机器与 release 档，不进常规测试轮；由 scripts/baseline.sh 调用"]
fn the_peak_follows_key_cardinality_and_not_the_sample_count() {
    let _serial = lock_measurement();
    assert!(
        CountingGlobalAllocator::is_active(),
        "#[global_allocator] 未生效，后面的数字全是空气"
    );

    // 同一批键：样本数 1× vs 100×。
    let flat = flat_workload(SMALL_KEYS);
    let (one, peak_after_one, cheap) = measure(&flat, 1, None);
    let (hundred, peak_after_hundred, dear) = measure(&flat, 100, None);

    assert_eq!(cheap.absorbed() * 100, dear.absorbed());
    assert_eq!(cheap.stack_count(), dear.stack_count());
    // 门槛是「×1.1 + 64 KiB」，写成整数运算以免 `11 / 10` 被截成 1。
    assert!(
        hundred <= one.saturating_mul(11) / 10 + 64 * 1024,
        "样本数 ×100 却让聚合内存涨了 {one} → {hundred} 字节：\
         说明有东西在按样本数累积（§13.3 的流式前提被破坏）",
    );

    // 键基数 ×10：内存必须真的跟着上抬一个量级，否则上面那条断言是因为没测到东西。
    let wide = flat_workload(LARGE_KEYS);
    let (wide_growth, peak_after_wide, _) = measure(&wide, 1, None);
    // 先把测量值贴出来再判定：这类用例一旦飘了，只看断言文本无法分辨
    // 「真的长回 O(键数) 了」还是「这一轮根本没测到东西」。
    eprintln!(
        "键基数成本模型：{} 键 → {one} B；同键 ×100 样本 → {hundred} B；\
         {} 键 → {wide_growth} B；峰值 {peak_after_one}/{peak_after_hundred}/{peak_after_wide} B",
        SMALL_KEYS, LARGE_KEYS,
    );
    assert!(
        wide_growth >= one.saturating_mul(4),
        "键基数 ×10 而内存增量没跟上（{one} → {wide_growth}），成本模型不成立",
    );

    // `peak_bytes()` 的两条角色断言：它是进程高水位，因此必然 ≥ 任一单轮增量，
    // 并且随最大的那一轮上抬。
    let peak_growth_across_runs = peak_after_wide.saturating_sub(peak_after_one);
    assert!(
        peak_after_wide >= wide_growth,
        "峰值 {peak_after_wide} 小于本轮增量 {wide_growth}，计数器不自洽",
    );
    assert!(
        peak_after_hundred >= peak_after_one && peak_after_wide >= peak_after_hundred,
        "PEAK_BYTES 必须单调不减：{peak_after_one}/{peak_after_hundred}/{peak_after_wide}",
    );
    assert!(
        peak_growth_across_runs > 0,
        "十万级键没有抬动峰值，说明这一轮根本没分配出可观测的量",
    );

    // 单位成本落在可解释的区间：每键 = 一个 FrameKey（两个 String）+ 一个 Cell
    // （两个 Sum，各带一份 Scope 里的 UUID）+ BTreeMap 节点开销。
    let per_key =
        (wide_growth.saturating_sub(one) / (LARGE_KEYS as u64 - SMALL_KEYS as u64)).max(1);
    assert!(
        (64..4_096).contains(&per_key),
        "每键 {per_key} 字节（本轮增量 {one} → {wide_growth}），超出可解释区间：\
         要么键结构失控膨胀，要么测的不是键",
    );
}

#[test]
#[ignore = "资源峰值测量需要独占机器与 release 档，不进常规测试轮；由 scripts/baseline.sh 调用"]
fn a_key_budget_caps_the_peak_and_says_so() {
    let _serial = lock_measurement();

    // 同一批 20 000 键的输入：不设限 vs 预算 1 000。
    let deep = deep_workload(SMALL_KEYS, 10);
    let (free_growth, free_peak, free) = measure(&deep, 1, None);
    let (capped_growth, capped_peak, capped) = measure(&deep, 1, Some(TIGHT_BUDGET));
    eprintln!(
        "键预算：不设限 {free_growth} B / 峰值 {free_peak} B / {} 格；\
         预算 {TIGHT_BUDGET} → {capped_growth} B / 峰值 {capped_peak} B / {} 格",
        free.methods().len(),
        capped.methods().len(),
    );

    assert!(
        !free.is_degraded(),
        "不设限却报了降级：{:?}",
        free.completeness_note()
    );
    assert!(capped.is_degraded(), "20 000 键压 1 000 预算必须降级");

    // 内存确实被预算压住了——不是「少一点」，是回到预算量级。
    assert!(
        capped_growth.saturating_mul(4) <= free_growth,
        "开了预算却没省下内存：{} B vs {} B，预算形同虚设",
        capped_growth,
        free_growth,
    );
    // 不比两轮的水位大小：`PEAK_BYTES` 是只增不减的进程量，而预算轮跑在不设限轮
    // 之后，它的水位天然含前一轮的存量——拿它做跨轮比较就是把执行顺序当因果
    // （本文件头已经写了这一点，断言不得自相矛盾）。可归因于本轮的只有
    // `live_bytes()` 增量，上界就按它和格子数说。两轮的单位成本必须同带，
    // 否则就是「预算让每键变便宜」而不是「预算限住了键数」。
    let free_per_key = free_growth / free.methods().len().max(1) as u64;
    let capped_per_key = capped_growth / capped.methods().len().max(1) as u64;
    assert!(
        (64..4_096).contains(&free_per_key) && (64..4_096).contains(&capped_per_key),
        "每键成本 {free_per_key} B / {capped_per_key} B 不同带，预算在改单价而不是限量",
    );
    assert!(
        capped_peak >= free_peak,
        "PEAK_BYTES 必须单调不减：{free_peak} → {capped_peak}",
    );

    // 格子上界成立，且被降级的键确实查不到。
    assert!(
        capped.methods().len() <= TIGHT_BUDGET,
        "方法轴格子数 {} 超出预算 {TIGHT_BUDGET}",
        capped.methods().len()
    );

    // 降级不等于丢数据：合计一条不少，且 ΣSelf 仍然守恒。
    assert_eq!(free.total_weight(), capped.total_weight(), "降级不得改合计");
    assert_eq!(free.absorbed(), capped.absorbed());
    assert_eq!(free.observed(), capped.observed());
    assert!(capped.weight_is_conserved(), "残量必须参与 ΣSelf == 合计");
    assert_eq!(capped.depth_max(), free.depth_max());

    // 完整性标记必须随数字同现，且说的是事实而不是套话。
    let note = capped.completeness_note().expect("降级必须可声明");
    assert!(note.contains("PARTIAL"), "报告要能 grep 到：{note}");
    assert!(
        note.contains(&TIGHT_BUDGET.to_string()),
        "要说清预算是多少：{note}"
    );
    assert!(
        note.contains(&capped.degraded_samples().to_string()),
        "声明里的条数必须就是账面值：{note}"
    );
    assert!(
        note.contains("合计与逐帧明细不一致"),
        "要说清损失是什么，而不是只贴个 PARTIAL：{note}"
    );
    assert!(free.completeness_note().is_none());
    assert!(capped.residual_weight() > 0.0, "残量权重不得是 0");

    // 降级不等于丢数据：热点出口仍带完整分母，且继承完整性标记。
    let hotspots = jpa_analysis_cpu::hotspot::hotspots(
        &capped,
        &tree_of(&deep),
        10,
        &Denominator::GrandTotalWeight,
    );
    assert!(hotspots.is_degraded(), "热点出口必须继承降级标记");
    assert_eq!(hotspots.methods.denominator, capped.total_weight());
    eprintln!(
        "键预算：不设限 {free_growth} B / 峰值 {free_peak} B；预算 {TIGHT_BUDGET} → \
         {capped_growth} B / 峰值 {capped_peak} B；完整性声明：{note}"
    );
}

// ---------------------------------------------------------------------------
// 2. 分片不改结果（1/2/4/8 片不重不漏）
// ---------------------------------------------------------------------------

#[test]
fn shard_counts_one_two_four_eight_never_change_the_numbers() {
    // 计划 Test Plan 的「并行不改结果 1/2/4/8 worker 分片不重不漏」在库层的等价断言：
    // application 层用 `CpuPool` 把样本切片投出去，join 点就是
    // [`Aggregation::merge_checked`]，所以只要这里过了，并行化不会引入数字差异。
    let workload = deep_workload(60, 4);
    let single = drive(&workload, 1, None);

    for shard_count in [1usize, 2, 4, 8] {
        let chunk = workload.len().div_ceil(shard_count).max(1);
        let mut folded: Option<Aggregation> = None;
        let mut seen_chunks = 0usize;
        for part in workload.chunks(chunk) {
            seen_chunks += 1;
            let piece = drive(part, 1, None);
            folded = Some(match folded {
                None => piece,
                Some(existing) => existing.merge_checked(piece).expect("同口径分片必须可合"),
            });
        }
        let merged = folded.expect("至少有一片");
        assert!(
            seen_chunks <= shard_count,
            "{shard_count} 片切出了 {} 段，切片逻辑不重不漏的前提被破坏",
            seen_chunks
        );
        assert_eq!(
            render(&merged),
            render(&single),
            "{shard_count} 片 fold 与单趟结果不一致"
        );
        assert_eq!(merged.absorbed(), single.absorbed());
        assert_eq!(merged.observed(), single.observed());
        assert_eq!(merged.stack_count(), single.stack_count());
        assert!(merged.weight_is_conserved());
        assert!(!merged.is_degraded());
    }
}

#[test]
fn a_budget_applied_per_shard_matches_a_single_pass_with_the_same_budget() {
    // 分片各自带预算时，合并结果仍要等于「同样预算的单趟」在**数字**上的输出：
    // 预算是观察策略，不能因为切了片就悄悄改变哪些键拿到格子。
    // 这里比的是合计与守恒，不比逐键明细——分片先后确实会决定谁抢到格子。
    let workload = deep_workload(300, 5);
    let single = drive(&workload, 1, Some(120));
    let mut folded: Option<Aggregation> = None;
    for part in workload.chunks(75) {
        let piece = drive(part, 1, Some(120));
        folded = Some(match folded {
            None => piece,
            Some(existing) => existing.merge_checked(piece).expect("同预算可合"),
        });
    }
    let merged = folded.expect("有分片");

    assert!(single.is_degraded() && merged.is_degraded(), "两边都该降级");
    assert_eq!(single.total_weight(), merged.total_weight());
    assert_eq!(single.absorbed(), merged.absorbed());
    assert!(merged.weight_is_conserved(), "合并后的残量也必须参与守恒");
    assert_eq!(
        merged.key_limit(),
        Some(120),
        "同预算合并后仍应是该预算（取较严者）"
    );
    // 分片各自最多 120 格，合并后可以超过 120：预算只约束「新键能否进表」，
    // 不去删已经存在的格子。这个事实必须写在断言里而不是注释里，
    // 否则后人会以为预算是硬上界。
    assert!(
        merged.methods().len() >= single.methods().len(),
        "分片合并后的格子数不应少于单趟"
    );
    assert!(merged.completeness_note().is_some());
}

#[test]
fn degradation_flows_out_to_the_hotspot_exit_and_names_the_axis() {
    // 「完整性标记」只有走到用户看得见的出口才算数。这里用小负载验证通路，
    // 因此不需要 ignore。
    let workload = deep_workload(40, 6);
    let tight = drive(&workload, 1, Some(20));
    assert!(tight.is_degraded());

    // 预算是逐轴生效的，因此「哪些轴降级」必须可归因：本负载下方法轴 240 键、
    // 栈轴 40 键都撞预算；线程轴（只有一条无引用的 `IdentityMissing`）与时间轴
    // （未分窗）都是单键，不得被误标。
    assert!(tight.methods().is_degraded() && tight.stacks().is_degraded());
    assert!(
        !tight.threads().is_degraded() && !tight.windows().is_degraded(),
        "单键轴不该被算成降级轴，否则完整性标记无法归因"
    );
    assert_eq!(tight.methods().len(), 20, "方法轴格子数就等于预算");
    assert_eq!(tight.stacks().len(), 20, "栈轴同样拿满预算");

    let tree = tree_of(&workload);
    let hotspots =
        jpa_analysis_cpu::hotspot::hotspots(&tight, &tree, 5, &Denominator::GrandTotalWeight);
    assert!(hotspots.is_degraded());
    assert!(hotspots.is_truncated(), "Top-5 压在 40×6 个键上必然截断");
    assert!(
        !hotspots.is_partial(),
        "键预算不是拒绝，不该把结果标成 Partial：{:?}",
        hotspots.methods.refusals
    );
    assert!(hotspots
        .completeness
        .as_deref()
        .is_some_and(|note| note.starts_with("PARTIAL")));
    // 降级不吞权重：热点表的分母仍是含残量的完整合计。
    assert_eq!(
        hotspots.methods.denominator,
        tight.total_weight(),
        "分母得是含残量的合计"
    );
    assert!(tight.weight_is_conserved(), "降级后 ΣSelf 仍要等于合计");
    // 「部分样本进了残量」而不是「全部」：预算内的那几条必须正常建格。
    assert!(
        tight.degraded_samples() > 0 && tight.degraded_samples() < tight.observed(),
        "降级面 {:?} 条 / 观测 {:?} 条，要么没触发要么全触发了",
        tight.degraded_samples(),
        tight.observed()
    );
}

/// 被降级的键没有格子可查，但仍计入合计——`FrameKey` 侧的直接观察。
#[test]
fn a_residual_key_is_absent_from_the_table_yet_present_in_the_total() {
    let workload = flat_workload(50);
    let result = drive(&workload, 1, Some(10));
    assert_eq!(result.methods().len(), 10, "只有前 10 个键拿到格子");
    assert_eq!(result.total_weight(), 150.0, "50 条 × 3 一分不丢");
    assert!(result.weight_is_conserved());
    assert_eq!(result.degraded_samples(), 40, "后 40 条各带来一个新键");

    let inside = FrameKey::of(&workload[0].0.frames[0]);
    let outside = FrameKey::of(&workload[49].0.frames[0]);
    assert!(result.methods().cell(&inside).is_some());
    assert!(result.methods().cell(&outside).is_none());
    assert!(
        result.methods().would_overflow(&outside),
        "已知不在表里的键仍会被降级"
    );
    assert!(
        !result.methods().would_overflow(&inside),
        "已有格子可以继续累加"
    );
}
