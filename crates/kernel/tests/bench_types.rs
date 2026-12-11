//! kernel 类型微基准（Stage A §5，`JPA-08-006` §9 的「阈值须由产品质量策略决定」）。
//!
//! **为什么手写而不是 criterion**：`criterion` 不在本机 cargo 缓存内（无网约束，
//! 已核实 `~/.cargo/registry`），拉不进来。因此这里是 `black_box` 计时循环 +
//! CSV 落盘，**不具备统计回归判定能力**（无多次采样分布、无置信区间、无
//! 反优化校验），差距置信区间要求未满足 —— 该限制已登记在
//! `docs/reports/baseline/README.md` 与风险登记表。
//!
//! **因此门槛怎么定**：每条操作只挂一个**量级哨兵**（`sentinel_ns`，取首轮实测
//! 释放值上取整并放宽至 debug 也可通过）。它能拦住「每次调用重新编译正则 /
//! 意外引入 O(n) 扫描」这类性能灾难，**不能**拦住 20% 级别的统计漂移 ——
//! 后者需要统计框架，属 P3 交付（见限制条目）。
//!
//! 运行方式（必须显式选择 profile，否则数字与基线不可比）：
//! ```text
//! cargo test --offline --release -p jpa-kernel --test bench_types -- --ignored --nocapture
//! ```
//! 输出：`docs/reports/baseline/kernel-types.csv`（列 `profile,operation,iters,ns_per_op,sentinel_ns,note`）。
//! 可用 `JPA_KERNEL_BENCH_CSV` 覆盖落盘路径；设 `JPA_KERNEL_BENCH_CSV=/dev/null` 即只打印不落盘。

use std::hint::black_box;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use jpa_kernel::{
    sanitize_diagnostic_value, ClockDomainId, DataSize, DataUnit, Duration, DurationUnit, JpaError,
    PageRequest, Severity, TaskId, Timestamp, VersionComponent, VersionInfo,
};

/// 一条操作的测量结果。
#[derive(Clone)]
struct Row {
    /// 操作名（进 CSV 主键，改名等于换基线，不得随意改）
    operation: &'static str,
    /// 计时迭代次数
    iters: u64,
    /// 实测单次纳秒
    ns_per_op: f64,
    /// 量级哨兵（纳秒）。超过即认定出现性能灾难，测试失败。
    sentinel_ns: u64,
    /// 该操作为什么值得测
    note: &'static str,
}

/// debug 档的哨兵放大系数。
///
/// 哨兵数值是按 **release** 实测定的（基线口径也是 release），而 `cargo test`
/// 默认跑 debug：同一段代码两个档位差 2×~40×（实测 `id.parse_valid` 15 vs 438
/// ns，`error.construct_with_context` 747 vs 2 000 ns）。不放大就会得到一个
/// 「debug 下必红」的测试 —— 那种红没有信息量，只教会后人忽略它。
const SENTRY_DEBUG_FACTOR: u64 = 40;

/// 采集当前构建档位。debug 与 release 相差一个数量级，混进同一张表会误导。
const fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// 计时一段循环。
///
/// 先跑一轮预热：懒绑定符号、页表建立、分支预测器冷启动都是一次性开销，
/// 直接计入首轮会把 `ns_per_op` 抬高到不可复现。
fn bench<T>(
    operation: &'static str,
    iters: u64,
    sentinel_ns: u64,
    note: &'static str,
    mut f: impl FnMut(u64) -> T,
) -> Row {
    let warmup = iters.min(4096);
    for i in 0..warmup {
        black_box(f(i));
    }
    let start = Instant::now();
    for i in 0..iters {
        black_box(f(i));
    }
    let elapsed = start.elapsed();
    let ns_per_op = elapsed.as_nanos() as f64 / iters as f64;
    let budget = if cfg!(debug_assertions) {
        sentinel_ns.saturating_mul(SENTRY_DEBUG_FACTOR)
    } else {
        sentinel_ns
    };
    eprintln!(
        "[bench:{}] {operation}: {} iters → {:.1} ns/op（哨兵 {} ns）",
        profile(),
        iters,
        ns_per_op,
        budget
    );
    Row {
        operation,
        iters,
        ns_per_op,
        sentinel_ns: budget,
        note,
    }
}

#[test]
#[ignore = "微基准需要独占 CPU 且必须显式选 profile，不进常规测试轮；由 scripts/baseline.sh 的 13-baseline 调用"]
fn kernel_type_operations_are_measured_and_written_to_csv() {
    let sample_id = TaskId::new();
    let sample_text = sample_id.to_string();
    let sample_ts = Timestamp::now();
    let earlier = Timestamp::from_unix_millis(1_700_000_000_000);
    let later = Timestamp::from_unix_millis(1_700_000_001_000);
    let clock = ClockDomainId::host_wall_clock();
    let json_id = serde_json::to_string(&sample_id).expect("ID 必须可序列化");

    let mut rows = Vec::new();

    // —— 标识符 ——
    // UUIDv7 生成要读时钟 + 读随机源，是「每个事件一条 ID」路径上的固定成本。
    rows.push(bench(
        "id.uuid_v7_new",
        200_000,
        5_000,
        "每事件一次的 ID 生成成本",
        |_| TaskId::new(),
    ));
    rows.push(bench(
        "id.parse_valid",
        500_000,
        200,
        "外部输入解析主干路径",
        |_| TaskId::parse(&sample_text).expect("合法 UUID 必须解析成功"),
    ));
    // 失败路径要构造带上下文的 JpaError，比成功路径贵得多；混合负载下
    // 错误率一高就会显形，所以单独测。
    rows.push(bench(
        "id.parse_invalid",
        200_000,
        4_000,
        "错误路径含 JpaError 构造",
        |_| {
            let err = TaskId::parse("not-a-uuid").expect_err("非法输入必须失败");
            err.exit_code()
        },
    ));
    rows.push(bench(
        "id.display_string",
        500_000,
        300,
        "日志与 CLI 渲染路径",
        |_| format!("{}", black_box(&sample_id)),
    ));
    rows.push(bench(
        "id.serde_to_string",
        200_000,
        300,
        "`--json` 出口",
        |_| serde_json::to_string(&sample_id).expect("序列化必须成功"),
    ));
    rows.push(bench(
        "id.serde_from_str",
        200_000,
        300,
        "`--json` 入口",
        |_| serde_json::from_str::<TaskId>(&json_id).expect("反序列化必须成功"),
    ));

    // —— 时间 ——
    // 采集与关联都靠它，且它是唯一走 syscall（clock_gettime）的类型操作。
    rows.push(bench(
        "timestamp.now",
        200_000,
        500,
        "每个事件都要取时刻",
        |_| Timestamp::now(),
    ));
    rows.push(bench(
        "timestamp.unix_millis",
        1_000_000,
        50,
        "入库前的规整换算",
        |_| black_box(&sample_ts).unix_millis(),
    ));
    rows.push(bench(
        "timestamp.with_uncertainty",
        500_000,
        300,
        "不确定性区间挂载",
        |_| {
            black_box(sample_ts.clone())
                .with_uncertainty(Duration::from_nanos(1_500))
                .normalized_nanos()
        },
    ));
    // 三态比较（ADR-002）：跨时钟域比较必须能给出「不确定」而不是假序。
    rows.push(bench(
        "timestamp.compare",
        1_000_000,
        100,
        "关联分析的排序内核",
        |_| black_box(&earlier).compare(&later, None),
    ));
    rows.push(bench(
        "timestamp.clock_domain_probe",
        1_000_000,
        50,
        "时钟域判定，热路径上不得分配",
        |_| {
            let domain = black_box(&clock);
            (domain.is_unknown(), domain.as_str())
        },
    ));

    // —— 单位与数值 ——
    rows.push(bench(
        "duration.from_unit_and_as_millis",
        1_000_000,
        50,
        "带单位换算的往返",
        |_| {
            let d = Duration::from_unit(1_500, DurationUnit::Microsecond)
                .expect("合法数值必须构造成功");
            d.as_millis()
        },
    ));
    rows.push(bench(
        "duration.human",
        200_000,
        500,
        "人类可读串（会分配）",
        |_| Duration::from_nanos(black_box(i_of(1_234_567_890))).human(),
    ));
    rows.push(bench(
        "datasize.as_unit",
        1_000_000,
        50,
        "资源预算里的容量换算",
        |_| {
            let size = DataSize::from_unit(black_box(2048), DataUnit::Mebibyte)
                .expect("合法数值必须构造成功");
            size.as_unit(DataUnit::Gibibyte)
        },
    ));

    // —— 枚举标签 ——
    rows.push(bench(
        "severity.label_and_parse",
        1_000_000,
        200,
        "标签往返，不得分配",
        |_| {
            let label = black_box(Severity::Critical).label();
            Severity::parse(label)
        },
    ));

    // —— 错误 ——
    // 错误对象的构造成本决定「失败率高时」的吞吐下限，也决定诊断信息能不能
    // 在采集热路径上照常带上。
    rows.push(bench(
        "error.construct_with_context",
        200_000,
        4_000,
        "带 input/diagnostic/cause 的完整错误",
        |_| {
            let err = JpaError::invalid_input("配置键不存在")
                .with_input("no.such.key")
                .with_diagnostic("layer", "cli");
            err.summary().len()
        },
    ));
    rows.push(bench(
        "error.exit_code_mapping",
        1_000_000,
        200,
        "纯映射，不该有分配",
        |_| black_box(JpaError::invalid_input("x")).exit_code(),
    ));

    // —— 脱敏线性度 ——
    // 这条不是速度基准，而是**复杂度哨兵**：脱敏曾在每个字节位置上整段小写
    // 剩余串（O(n²)）。用「输入长度 ×4 时单次耗时不得超过 ×6」来钉住线性度，
    // 比值是同一档位内两次测量的商，debug/release 相互抵消，因此与构建档位无关。
    let text_256 = "a".repeat(256);
    let text_1k = "b".repeat(1024);
    let text_4k = "c".repeat(4096);
    let r256 = bench(
        "sanitize.len_256",
        20_000,
        4_000,
        "每条诊断值都会过一遍",
        |_| sanitize_diagnostic_value(black_box(&text_256)).len(),
    );
    let r1k = bench("sanitize.len_1024", 10_000, 15_000, "1 KiB 输入", |_| {
        sanitize_diagnostic_value(black_box(&text_1k)).len()
    });
    let r4k = bench(
        "sanitize.len_4096",
        5_000,
        60_000,
        "4 KiB 输入（长堆栈/长命令行）",
        |_| sanitize_diagnostic_value(black_box(&text_4k)).len(),
    );
    rows.extend_from_slice(&[r256.clone(), r1k.clone(), r4k.clone()]);
    let growth = r4k.ns_per_op / r1k.ns_per_op.max(f64::EPSILON);
    assert!(
        growth <= 6.0,
        "脱敏耗时随输入长度超线性增长：1 KiB → 4 KiB（长度 ×4）单次耗时放大 {:.1}×，疑似回到 O(n²)（1 KiB = {:.0} ns，4 KiB = {:.0} ns）",
        growth,
        r1k.ns_per_op,
        r4k.ns_per_op
    );
    let small_growth = r1k.ns_per_op / r256.ns_per_op.max(f64::EPSILON);
    assert!(
        small_growth <= 6.0,
        "脱敏在 256 B → 1 KiB 区间放大 {:.1}×，同样属超线性",
        small_growth
    );

    // —— 分页与范围 ——
    rows.push(bench(
        "paging.new_and_offset",
        1_000_000,
        50,
        "每次列表查询的入口校验",
        |_| {
            let req = PageRequest::new(black_box(3), black_box(100)).expect("合法分页必须通过");
            req.offset()
        },
    ));

    // —— 版本 ——
    rows.push(bench(
        "version.parse",
        200_000,
        800,
        "JVM 版本字符串解析（含分配）",
        |_| {
            let info = VersionInfo::new(VersionComponent::Producer, "21.0.2+13");
            (info.major(), info.minor(), info.build().is_some())
        },
    ));

    // —— 哨兵判定 ——
    let breached: Vec<String> = rows
        .iter()
        .filter(|row| row.ns_per_op > row.sentinel_ns as f64)
        .map(|row| {
            format!(
                "{} = {:.0} ns/op，超过哨兵 {} ns",
                row.operation, row.ns_per_op, row.sentinel_ns
            )
        })
        .collect();
    assert!(
        breached.is_empty(),
        "以下操作越过量级哨兵（{} 档实测）：\n{}",
        profile(),
        breached.join("\n")
    );

    // —— 落盘 ——
    let path = match std::env::var("JPA_KERNEL_BENCH_CSV") {
        Ok(raw) => PathBuf::from(raw),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace 根必须可定位")
            .join("docs/reports/baseline/kernel-types.csv"),
    };
    if path.file_name().map(|n| n == "null").unwrap_or(false) {
        return;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("基线目录必须可建");
    }
    let fresh = !path.exists();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("基线 CSV 必须可写");
    if fresh {
        writeln!(
            file,
            "captured_at_unix_ms,profile,operation,iters,ns_per_op,sentinel_ns,note"
        )
        .expect("写入必须成功");
    }
    let captured = Timestamp::now()
        .unix_millis()
        .expect("墙钟时刻必须可规整")
        .max(0);
    for row in &rows {
        writeln!(
            file,
            "{},{},{},{},{:.1},{},{}",
            captured,
            profile(),
            row.operation,
            row.iters,
            row.ns_per_op,
            row.sentinel_ns,
            row.note
        )
        .expect("写入必须成功");
    }
    file.flush().expect("落盘必须完成");
    eprintln!("已写出 {} 行测量到 {}", rows.len(), path.display());
}

/// 把常量变成「运行时才知道」的值，防止编译期把被测操作整体折叠掉。
///
/// 折叠一旦发生，测到的就是 0 ns/op —— 那比测得慢更糟，因为基线表看起来
/// 一切正常，实际上量的是空循环。
fn i_of(value: i64) -> i64 {
    black_box(value)
}
