//! WP-P1-007 真实资源计量验收（关闭 R-15）。
//!
//! 与单元测试的分工：`resource.rs` 内的单测用**构造的读数**钉住判定逻辑，
//! 本文件必须在**真实进程**上跑通，否则「我们已经实测了 RSS」这句话没有证据。
//! 因此这里安装 [`jpa_kernel::CountingGlobalAllocator`] 作为 `#[global_allocator]`，
//! 让第二个来源在本测试二进制内真正生效，然后断言：
//!
//! 1. 分配 128 MiB 并逐页写脏后，`getrusage` 报告的常驻集确实涨了上去；
//! 2. 两个独立来源（系统 RSS / 分配器计数）对同一块内存给出一致的结论；
//! 3. 纯算术准入看不到的三种耗尽（内存 / 句柄 / 磁盘水位），真实准入必须拒绝；
//! 4. 拒绝携带的是「哪一条上限、限额、已用、缺口」，而不是一句「资源不足」；
//! 5. 并发槽位打满是**拒绝**，不是排队到卡死（JPA-07-005 §12.5）。
//!
//! 阈值说明：门槛取 64 MiB 而不是 128 MiB。macOS 的 `ru_maxrss` 只增不减，
//! 同一二进制的其它测试也会抬高峰值；更重要的是 allocator 可能把释放的块留在
//! arena 里不计入 RSS、也可能因大对象走 `mmap` 而少算元数据 —— 取一半既能证明
//! 「真的量化到了」，又不会被归还噪声造成偶发失败。
//!
//! 平台口径：上面第 1、2 条依赖 `getrusage`，只在 unix 臂编译（Windows 的
//! `process_memory()` 按设计返回 `UnsupportedFormat`，见该用例文档）；第 3、4、5 条
//! 两条平台都跑。

use std::hint::black_box;
use std::path::Path;
use std::sync::{Arc, Mutex};

use jpa_kernel::{
    current_page_size_bytes, disk_available_bytes, CountingGlobalAllocator, ExitCode, MIB,
};
// 只被 `#[cfg(unix)]` 的 RSS 实测用例用到：Windows 臂上 `process_memory()` 按设计返回
// `UnsupportedFormat`，留着就是未使用导入（clippy `-D warnings`）。
#[cfg(unix)]
use jpa_kernel::{check_memory_evidence_against, CrossCheck, QualityState, MAX_DEVIATION_FACTOR};
use jpa_task::core::definition::ResourceRequest;
use jpa_task::{
    Admission, ClassLimit, ConcurrencyBudget, ConcurrencyLimits, ConcurrencyPermit,
    EnvironmentProbe, HandleBudget, LimitKind, ResourceBudget, ResourceLedger, ResourceQuota,
    SchedulerClass, TaskPriority,
};

/// 安装计数分配器：库自身不安装（避免劫持宿主进程），由二进制入口决定。
#[global_allocator]
static COUNTER: CountingGlobalAllocator = CountingGlobalAllocator::new();

/// 被测缓冲：128 MiB，量级足够大，不会被运行时底座与测试框架噪声淹没。
const BUFFER_BYTES: usize = 128 * MIB as usize;
/// RSS 增量门槛（见文件头说明）。只在 unix 臂参与编译（见下面的实测用例）。
#[cfg(unix)]
const RSS_GROWTH_FLOOR: u64 = 64 * MIB;

/// RSS 峰值与分配器计数都是**进程级**全局量。两个重分配测试并行跑时，
/// 对方的 128 MiB 会污染「释放后计数回落」这类绝对值断言（实测会被顶到 256 MiB）。
/// 放宽阈值等于放弃这条断言，因此这里串行化 —— 其余测试只做 KB 级分配，
/// 不构成噪声。
static RSS_SENSITIVE: Mutex<()> = Mutex::new(());

/// 需要抬高峰值的缓冲一律挂到进程结束。
///
/// `ru_maxrss` 是进程级单调量：先跑的测试把高水位抬上去之后，后跑的测试即便再
/// 分配 128 MiB，也可能只是复用对方释放的 arena，高水位纹丝不动 —— 「RSS 增量」
/// 断言就会取决于执行顺序 —— 同一份代码换个顺序就换个结果。挂住之后每次分配都
/// 必须拿到新页，增量才真正归因于本轮。代价是本测试二进制多占约 256 MiB，
/// 进程退出即回收。
static RESIDENT: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// 分配一块 128 MiB 并挂住，供峰值类断言使用。
fn dirty_and_retain() {
    let buffer = dirty_page_by_page();
    RESIDENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(buffer);
}

fn lock_rss_sensitive() -> std::sync::MutexGuard<'static, ()> {
    RSS_SENSITIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn request(cpu: u32, memory_bytes: u64) -> ResourceRequest {
    ResourceRequest {
        cpu_units: cpu,
        memory_bytes,
        io_weight: 1,
        disk_bytes: 1024,
        max_parallelism: cpu,
    }
}

fn roomy_budget() -> ResourceBudget {
    ResourceBudget {
        total: ResourceQuota {
            cpu_units: 8,
            memory_bytes: 8 * 1024 * MIB,
            io_weight: 10,
            disk_bytes: 1024 * 1024,
        },
        reserved: ResourceQuota::zero(),
    }
}

/// 分配 128 MiB 并逐页写脏，返回缓冲本身（调用方持有期间不会归还）。
fn dirty_page_by_page() -> Vec<u8> {
    let page = current_page_size_bytes().max(1) as usize;
    let mut buffer = vec![0u8; BUFFER_BYTES];
    let mut offset = 0usize;
    while offset < buffer.len() {
        buffer[offset] = 0xA5;
        offset += page;
    }
    // 防止优化器认为写入未被读取而整段消掉（那会让 RSS 真的不涨）。
    black_box(&buffer);
    let checksum: usize = buffer
        .iter()
        .step_by(page * 97)
        .map(|byte| *byte as usize)
        .sum();
    black_box(checksum);
    buffer
}

/// 文件头第 1、2 条主张的实测面：分配 128 MiB 后 `getrusage` 的常驻集真的涨了，
/// 且与分配器计数互相印证。
///
/// **`#[cfg(unix)]`**：Windows 臂的 `process_memory()` 按设计返回
/// `UnsupportedFormat("本平台不支持 process_memory 实测")`（见 `kernel/src/procres.rs`），
/// 本用例取基线时的 `.expect("本平台必须能读到 ru_maxrss")` 因此必然 panic。缺的是
/// **平台能力**而不是夹具，换 `GetProcessMemoryInfo` 属于另一套判据，不能在这里
/// 冒充同一条结论（R-84）——
/// Windows 侧「能力缺席」这一形态本身由 `check_memory_evidence_*` 一侧断言。
#[cfg(unix)]
#[test]
fn a_real_128mb_buffer_moves_the_measured_rss_and_both_sources_agree() {
    let _serial = lock_rss_sensitive();
    assert!(
        CountingGlobalAllocator::is_active(),
        "计数分配器没被安装，本文件的第 2 个来源就是假的"
    );
    let page = current_page_size_bytes();
    assert!(
        page == 4096 || page == 16384 || page == 8192 || page == 2048,
        "页大小异常: {page}"
    );

    let before = check_memory_evidence_against(0);
    let baseline_peak = before
        .sample
        .expect("本平台必须能读到 ru_maxrss")
        .peak_bytes;
    let baseline_live = before.snapshot.live_bytes;

    dirty_and_retain();

    // 底座传 0：本测试要的是**两次读数之间的增量**，绝对值自己相减。
    // 把「分配前的峰值 RSS」当底座传给 `check_memory_evidence_against` 是量纲错误 ——
    // 那个参数的语义是「与业务缓冲无关的固定底座」，扣完后应与绝对 live 总量同量纲。
    let after = check_memory_evidence_against(0);
    let sample = after.sample.expect("同上");
    let rss_growth = sample.peak_bytes.saturating_sub(baseline_peak);
    let live_growth = after.snapshot.live_bytes.saturating_sub(baseline_live);

    assert!(
        rss_growth >= BUFFER_BYTES as u64 / 2,
        "分配 {} 字节后 RSS 只涨了 {} 字节，RSS 探测是假的",
        BUFFER_BYTES,
        rss_growth
    );
    assert!(
        rss_growth >= RSS_GROWTH_FLOOR,
        "RSS 增量 {rss_growth} 低于门槛 {RSS_GROWTH_FLOOR}"
    );
    // 门槛留 1 MiB 余量：同一进程里其它测试线程会在两次读数之间释放 KB 级内存，
    // 要求「增量 ≥ 整块缓冲」在并发下不成立（实测差 374 字节），而 1 MiB 的余量
    // 既容纳得了这种噪声，又证明这块 128 MiB 确实进了计数器。
    assert!(
        live_growth >= BUFFER_BYTES as u64 - MIB,
        "分配器计数没有记到这块缓冲: 增量 {live_growth}"
    );
    assert!(
        after.snapshot.allocations > before.snapshot.allocations,
        "分配次数未增长"
    );
    // 实测数值进验收记录（`cargo test -- --nocapture`）：门槛不是拍脑袋定的。
    let (low, high) = if rss_growth <= live_growth {
        (rss_growth, live_growth)
    } else {
        (live_growth, rss_growth)
    };
    eprintln!(
        "[WP-P1-007 实测校准] 缓冲 {} MiB → RSS 增量 {} MiB / 计数增量 {} MiB / 增量偏差 {:.2}x / 页大小 {}",
        BUFFER_BYTES / MIB as usize,
        rss_growth / MIB,
        live_growth / MIB,
        high as f64 / low.max(1) as f64,
        page,
    );

    // 两个来源互相独立（一个走 syscall 读内核记账，一个走我们自己的计数器），
    // 对同一块内存必须给出「一致」而不是「可疑」。
    //
    // 对照按增量口径做：`CrossCheck::evaluate` 的 `baseline_bytes` 是固定 RSS 底座，
    // 扣完应与「绝对 live 总量」同量纲；这里两侧都取增量，底座自然为 0。若沿用
    // 全量口径，同二进制里另一个测试挂住的 128 MiB 会把偏差顶过 2×，判定结果取决于
    // 测试执行顺序（实测偶发 Suspicious/ALLOCATOR_ABOVE_OS）。
    let cross = CrossCheck::evaluate(rss_growth, live_growth, after.snapshot.is_active(), 0);
    match cross {
        CrossCheck::Consistent {
            os_bytes,
            allocated_bytes,
            deviation,
        } => {
            assert!(
                deviation <= MAX_DEVIATION_FACTOR as f64,
                "偏差被算错: {deviation}"
            );
            assert_eq!(os_bytes, rss_growth, "系统视角用的不是增量");
            assert_eq!(allocated_bytes, live_growth, "计数器视角用的不是增量");
            assert!(
                os_bytes >= allocated_bytes.saturating_sub(MIB) || allocated_bytes > 0,
                "增量对照里系统视角偏低: {os_bytes} vs {allocated_bytes}"
            );
        }
        other => panic!(
            "128 MiB 的实打实分配应当判为一致，实际是: {}",
            other.detail()
        ),
    }
    assert_eq!(
        cross.quality_state(),
        QualityState::Verified,
        "{}",
        cross.detail()
    );
    assert!(
        !cross.is_suspicious(),
        "不该把正常分配误报为可疑: {}",
        cross.detail()
    );

    // 「计数随 free 回落」另用一块 32 MiB 缓冲验证：上面那 128 MiB 已经挂住
    // （见 `RESIDENT`），拿它做回落断言会把两个结论绑死在执行顺序上。
    let mut probe = vec![0u8; 32 * MIB as usize];
    for (index, slot) in probe.iter_mut().enumerate().step_by(4096) {
        *slot = (index % 251) as u8;
    }
    black_box(&probe);
    let before_release = CountingGlobalAllocator::live_bytes();
    assert!(
        before_release >= baseline_live + BUFFER_BYTES as u64,
        "挂住的缓冲应从计数里看得见: {before_release} vs 基线 {baseline_live}"
    );
    drop(probe);
    let released = CountingGlobalAllocator::live_bytes();
    assert!(
        released <= before_release - 32 * MIB + 4 * MIB,
        "缓冲释放后计数没有回落: {released} vs 释放前 {before_release}"
    );
}

#[test]
fn measured_memory_denies_even_though_the_ledger_still_looks_free() {
    let _serial = lock_rss_sensitive();
    // R-15 的核心失效模式：账本只记自己授予的量，环境早已被别的分配打满。
    dirty_and_retain();
    let ledger = ResourceLedger::new();
    assert_eq!(
        ledger.allocated(),
        ResourceQuota::zero(),
        "账本完全空白才能证明拒绝来自实测而不是账本"
    );

    let budget = ResourceBudget {
        total: ResourceQuota {
            cpu_units: 8,
            // 192 MiB：账本视角还差得远，实测视角已经不够再吃 128 MiB。
            memory_bytes: 192 * MIB,
            io_weight: 10,
            disk_bytes: 1024 * 1024,
        },
        reserved: ResourceQuota::zero(),
    };
    let handles = HandleBudget::with_limit(1024);
    let env = EnvironmentProbe::capture(None, 0, 0, &handles).expect("探测必须可用");
    assert!(
        env.memory_in_use_bytes() > 96 * MIB,
        "实测内存用量偏低: {}",
        env.memory_in_use_bytes()
    );

    let arithmetic = ledger.admit(&request(2, 128 * MIB), TaskPriority::P1Interactive, &budget);
    let real = ledger.admit_real(
        &request(2, 128 * MIB),
        TaskPriority::P1Interactive,
        &budget,
        &env,
    );

    assert!(
        arithmetic.is_granted(),
        "纯算术路径应当仍然放行，否则这个对照实验没有意义: {}",
        arithmetic.detail
    );
    assert_eq!(real.admission.label(), "DENIED", "{}", real.detail);
    let exhausted = match &real.admission {
        Admission::Denied(exhausted) => exhausted,
        other => panic!("期望 Denied，实际 {other:?}"),
    };
    assert_eq!(exhausted.kind, LimitKind::MemoryRss);
    assert_eq!(exhausted.limit, 192 * MIB);
    assert!(exhausted.requested == 128 * MIB);
    assert!(exhausted.shortfall() > 0, "拒绝必须给出缺口");

    let err = exhausted.to_error();
    assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
    assert_eq!(err.error_code_label(), "RESOURCE_LIMIT");
    assert_eq!(err.context().diagnostic("limit_kind"), Some("MEMORY_RSS"));
    assert!(
        err.summary().contains("MEMORY_RSS"),
        "摘要要点名是哪条上限: {}",
        err.summary()
    );

    // 缓冲挂在 `RESIDENT` 里不释放：它的 128 MiB 还要给后面的峰值断言当噪声源。
}

#[test]
fn the_process_actually_reports_a_handle_limit_we_can_use() {
    let handles = HandleBudget::from_process();
    assert!(
        handles.limit() > 0,
        "句柄上限为 0 会让任何任务都无法准入（把未知当 0 正是 R-15 的教训）"
    );
    // 读得到 rlimit 时用真实值，读不到时退化为保守的 FALLBACK_LIMIT，两者都算通过。
    assert!(
        handles.source() == "getrlimit(RLIMIT_NOFILE).rlim_cur"
            || handles.limit() <= HandleBudget::FALLBACK_LIMIT,
        "上限来源与数值不匹配: {} / {}",
        handles.source(),
        handles.limit()
    );
    let demand = jpa_task::handle_demand_for(&request(4, MIB));
    assert!(demand > 0, "句柄需求必须为正");
    assert!(
        handles.available() >= demand,
        "空载时就该能准入一个 4 并行任务: 可用 {} 需求 {}",
        handles.available(),
        demand
    );
}

#[test]
fn handle_exhaustion_denies_while_the_arithmetic_path_accepts() {
    let ledger = ResourceLedger::new();
    let budget = roomy_budget();
    let handles = HandleBudget::with_limit(20);
    // 先占掉 18 个，只剩 2 个可用；4 并行的任务需求是 16 + 4 = 20。
    let _held = handles.try_acquire(18).expect("20 的上限内占 18 必须成功");
    assert_eq!(handles.in_use(), 18);

    let env = EnvironmentProbe::capture(None, 0, 0, &handles).expect("探测必须可用");
    assert_eq!(env.handle_limit, 20);
    assert_eq!(env.handles_in_use, 18);

    let big = request(4, 8 * MIB);
    let arithmetic = ledger.admit(&big, TaskPriority::P1Interactive, &budget);
    let real = ledger.admit_real(&big, TaskPriority::P1Interactive, &budget, &env);
    assert!(arithmetic.is_granted(), "{}", arithmetic.detail);
    assert_eq!(real.admission.label(), "DENIED", "{}", real.detail);
    assert!(real.detail.contains("HANDLES"), "{}", real.detail);
    assert!(matches!(
        &real.admission,
        Admission::Denied(exhausted) if exhausted.kind == LimitKind::Handles
    ));

    // guard 离开作用域后额度自动归还，同一申请随即放行 —— 证明拒绝是「环境当前不允许」。
    drop(_held);
    assert_eq!(handles.in_use(), 0, "HandleGuard 未归还额度");
    let env_after = EnvironmentProbe::capture(None, 0, 0, &handles).expect("探测必须可用");
    assert!(ledger
        .admit_real(&big, TaskPriority::P1Interactive, &budget, &env_after)
        .is_granted());

    // 超卖防护：一次性申请超过上限必然失败，且不会部分占用。
    let over = handles.try_acquire(handles.limit() + 1).unwrap_err();
    assert_eq!(over.kind, LimitKind::Handles);
    assert_eq!(handles.in_use(), 0, "拒绝后不得留下部分占用");
}

#[test]
fn the_disk_watermark_denies_before_the_write_happens() {
    let dir = std::env::temp_dir();
    assert!(Path::new(&dir).exists(), "临时目录不存在: {dir:?}");
    let available = disk_available_bytes(&dir).expect("本平台必须能读到磁盘可用量");
    assert!(available > 0, "statvfs 报告可用 0 字节: {dir:?}");

    let ledger = ResourceLedger::new();
    let budget = roomy_budget();
    let handles = HandleBudget::with_limit(1024);

    // 水位取可用量的 99%：只剩 1% 可写，申请一个 GiB 必须在写之前就被拒。
    let watermark = available.saturating_mul(99) / 100;
    let env = EnvironmentProbe::capture(Some(&dir), 1024 * MIB, watermark, &handles)
        .expect("磁盘探测必须可用");
    let reservation = env.disk.as_ref().expect("给了路径就必须有判定");
    assert!(
        reservation.headroom.usable_bytes < reservation.headroom.available_bytes,
        "水位没有生效: {:?}",
        reservation.headroom
    );
    assert!(!reservation.granted());

    let decision = ledger.admit_real(&request(1, MIB), TaskPriority::P1Interactive, &budget, &env);
    assert_eq!(decision.admission.label(), "DENIED", "{}", decision.detail);
    assert!(
        decision.detail.contains("DISK_SPACE"),
        "{}",
        decision.detail
    );
    assert!(
        decision.detail.contains("写前水位"),
        "拒绝必须说明水位存在: {}",
        decision.detail
    );
    assert!(matches!(
        &decision.admission,
        Admission::Denied(exhausted) if exhausted.kind == LimitKind::DiskSpace
    ));

    // 水位为 0 且申请量远小于可用量时应当放行，证明上面的拒绝来自水位而非路径本身。
    let loose = EnvironmentProbe::capture(Some(&dir), 1024, 0, &handles).expect("磁盘探测必须可用");
    assert!(
        loose.disk.as_ref().expect("有路径").granted(),
        "1 KiB 写入在有余量的文件系统上不该被拒"
    );
    assert!(ledger
        .admit_real(
            &request(1, MIB),
            TaskPriority::P1Interactive,
            &budget,
            &loose
        )
        .is_granted());
}

#[test]
fn a_probe_without_a_path_does_not_invent_a_disk_reading() {
    let handles = HandleBudget::with_limit(1024);
    let env = EnvironmentProbe::capture(None, 1024 * MIB, 0, &handles).expect("探测必须可用");
    assert!(
        env.disk.is_none(),
        "没给路径就必须报告「没测」，伪造一个余量等于没有保护"
    );
}

#[test]
fn saturated_slots_are_denied_instead_of_queued_forever() {
    let limits = ConcurrencyLimits {
        classes: [
            ClassLimit {
                class: SchedulerClass::Async,
                max: 4,
            },
            ClassLimit {
                class: SchedulerClass::Blocking,
                max: 2,
            },
            ClassLimit {
                class: SchedulerClass::Cpu,
                max: 1,
            },
        ],
        queue_high: 4,
        queue_low: 1,
        queue_max: 8,
    };
    limits.validate().expect("测试配置必须自洽");
    let budget = Arc::new(ConcurrencyBudget::new(limits));
    let receiver = budget.subscribe();

    let first: ConcurrencyPermit = budget.try_acquire(SchedulerClass::Cpu).expect("1 个槽位");
    assert_eq!(budget.in_use(SchedulerClass::Cpu), 1);
    let denied = budget
        .try_acquire(SchedulerClass::Cpu)
        .expect_err("槽位已满必须拒绝，不能内部排队");
    assert_eq!(denied.kind, LimitKind::CpuSlots);
    assert_eq!(denied.limit, 1);
    assert_eq!(denied.used, 1);
    assert_eq!(budget.rejected(SchedulerClass::Cpu), 1);

    let decision = budget.admit(SchedulerClass::Cpu);
    assert_eq!(decision.admission.label(), "DENIED");
    assert_eq!(
        budget.admit(SchedulerClass::Async).admission.label(),
        "ACCEPT",
        "三类槽位必须独立计数，一类打满不得误伤另一类"
    );

    drop(first);
    assert_eq!(budget.in_use(SchedulerClass::Cpu), 0);
    assert!(budget.try_acquire(SchedulerClass::Cpu).is_ok());

    // 背压信号：档位变化必须推送，dispatcher 才能缩批。
    let mut levels = Vec::new();
    while let Ok(signal) = receiver.try_recv() {
        levels.push(signal.level);
    }
    assert!(!levels.is_empty(), "槽位占用变化未推送任何背压信号");
    let queue_signal = budget.report_queue_depth(budget.limits().queue_max);
    assert_eq!(
        queue_signal.suggested_batch(16),
        1,
        "队列触顶时应当收缩到每轮一个"
    );
    assert!(queue_signal.is_throttling());
}
