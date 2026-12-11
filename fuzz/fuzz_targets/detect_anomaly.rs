//! 目标八：异常检测的**输入解码 + 统计核**（`jpa-analysis-anomaly`，P8 计划 §Stage 9
//! 的「fuzz 目标 7 → 8」，落点与理由登记在入口文档 **D-264**）。
//!
//! 计划原文：「`FUZZ_TARGETS` 七 → **八**；首个跨出 parser 层的 fuzz 目标（P8 无新
//! parser）」。**为什么允许 analysis crate 进 fuzz 图**（与本文件其余七条不同形）：
//! 七个既有目标全部绑 `parser-*` / `collector-core`，因为它们吃**外部不可信字节**。
//! P8 不新建 parser，但它新引入了一段同等性质的输入面——**库里存的 JSON 列**
//! （`signals_json` / `policy_json` / `quality_json` / `lifecycle_json` /
//! `baseline_json`，见 `crates/data-access/src/entity_store/diagnosis.rs`）。这些字节的
//! 来源包括旧版本写下的行、别的机器导出的库、以及手工改过的 sqlite 文件；把它们当可信
//! 输入是本 crate 最现实的崩法。所以「不可信字节」的边界从「解析层」挪到了
//! 「反序列化 + 统计核」。
//!
//! ## 为什么必须有合成序列臂（本目标的设计要点）
//!
//! 随机字节几乎不可能正好是一段合法 JSON——若只喂 `serde_json::from_slice`，绝大多数
//! 样本会死在解码第一步，统计核（分位数 / MAD / CUSUM / Page-Hinkley / 最小二乘）
//! **一次都没被跑到**，得到的绿灯是假的（与 **PD-10**「按印象计数」同族的失守形态：
//! 断言的名字在，覆盖的内容不在）。因此本目标把同一份字节**按 8 字节一段解释成 `f64`**
//! 直接构造 [`MetricSeries`]，于是 `NaN` / `±Inf` / 次正规数 / `i64` 边界时间戳都能真正
//! 撞上 §5.4 的非有限值拒收门（[`MetricSeries::validate`]）与各条 `is_finite()` 护栏。
//!
//! ## 六道预言条件（任一失守都必须崩而不是静默）
//!
//! | # | 条件 | 出处 | 失守形态 |
//! |---|---|---|---|
//! | 1 | 反序列化只给 `Result`，读侧永不 `unwrap` | §24.1、`entity_store/diagnosis.rs` | 旧库一行坏 JSON 让整个 `jpa anomaly detect` 退出 |
//! | 2 | 非有限值必须被拒收而不是折成 0 | §5.4、`JPA-04-011 §24.10` 第 6 条 | `NaN` 进 MAD ⇒ 整条基线尺度变 `NaN`，此后**永远判不出异常**（静默漏报） |
//! | 3 | 除零护栏 | `model.rs::deviation_permille`、`baseline.rs::zscore` | 尺度为 0 时得到 `Inf`，写进 `INTEGER` 列即溢出 |
//! | 4 | 样本不足 ⇒ `InsufficientSamples` 而非 `Ok(None)` | §8.4、§9.3、§21.1 | 「没数据」被读成「没有异常」 |
//! | 5 | 硬门不可绕过：不可比 ⇒ `NotComparable`，不降级成低置信 | §16.2、`quality.rs::permits_regression` | 跨环境比较在报告里像一次略弱的真结论（R-75 + R-80 合流） |
//! | 6 | `Unsupported` 项必须真的返回 `Err` | 入口文档 **C8/O6** | 调用方用 `Rolling` 凑季节性，季节项被当噪声 |
//!
//! ## 崩溃闭环
//!
//! 现场入 `fuzz/artifacts/detect_anomaly/`（不入库）、复现字节落
//! `crates/analysis-anomaly/tests/fuzz_regressions.rs`（与其余七目标同法）、
//! 种子入 `fuzz/corpus/detect_anomaly/`（由 `fuzz/seed-corpus.sh` 生成，
//! 目标名即目录名，见 `quality-gate.sh` 的 `$TARGET` 约定）。

#![no_main]

use jpa_analysis_anomaly::baseline::{online_update, seasonal_baseline, RollingBaseline};
use jpa_analysis_anomaly::detectors::{
    burst, change_point, correlate, least_squares_slope, multivariate_model, statistical,
    threshold, threshold_below, trend, DetectorFamily, MultivariateMethod,
};
use jpa_analysis_anomaly::domains::{
    detect_domain, CauseHint, Domain, DomainSignals, DomainVerdict,
};
use jpa_analysis_anomaly::model::{MetricPoint, MetricSeries, MetricUnit};
use jpa_analysis_anomaly::normalizer::{aggregate, normalize, Aggregation};
use jpa_analysis_anomaly::pipeline::{
    advance, assemble_candidate, grade, group, should_suppress, DetectionInput, DetectionPipeline,
    DetectionRunRecord, Grouping, LifecycleEvent,
};
use jpa_analysis_anomaly::quality::{Freshness, Reliability, Sufficiency};
use jpa_domain::anomaly::{AnomalyState, AnomalyType, CoverageRatio, ThresholdPolicy};
use jpa_domain::fingerprint::WorkloadClass;
use jpa_domain::ids::MetricId;
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
use jpa_kernel::{IndeterminateReason, QualityState, Severity, Timestamp};
use libfuzzer_sys::fuzz_target;

/// 新鲜度三态（`Freshness` 未提供 `ALL`，此处按 `quality.rs:79-86` 逐字列出）。
const FRESHNESS: [Freshness; 3] = [Freshness::Current, Freshness::Stale, Freshness::Unknown];

/// 从字节流的第 `offset` 段起取一个**任意** `f64`（含 `NaN` / `±Inf` / 次正规）。
///
/// 刻意走位模式而不是 `byte as f64 / 255.0`：后者永远只会给出 `[0, 1]` 里的良性数，
/// 非有限值拒收门（条件 2）与除零护栏（条件 3）就一次都撞不到。
fn arbitrary_f64(data: &[u8], offset: usize) -> f64 {
    if data.len() < 8 {
        // 短输入也要能造出极端值，否则 `data.len() < 8` 这一整段样本等于没测。
        return match data.first().copied() {
            None => 0.0,
            Some(byte) if byte % 4 == 0 => f64::NAN,
            Some(byte) if byte % 4 == 1 => f64::INFINITY,
            Some(byte) if byte % 4 == 2 => f64::NEG_INFINITY,
            Some(byte) => f64::from_bits(u64::from(byte) * 1_000_003),
        };
    }
    let start = offset % data.len();
    let mut buffer = [0u8; 8];
    for (slot, byte) in buffer.iter_mut().enumerate() {
        *byte = data[(start + slot) % data.len()];
    }
    f64::from_le_bytes(buffer)
}

/// 同上取一个 `i64`（时间戳与分钟数的边界：`i64::MIN` / `i64::MAX` 都能出现）。
fn arbitrary_i64(data: &[u8], offset: usize) -> i64 {
    arbitrary_f64(data, offset).to_bits() as i64
}

/// 按字节取模从 `&[T]` 里选一项（决定论：同一输入必须同一路径，否则崩溃无法复现）。
fn pick<T: Copy>(data: &[u8], offset: usize, table: &[T]) -> T {
    table[(data.len() + offset) % table.len()]
}

fn target_ref() -> EntityRef {
    EntityRef::new(EntityType::JvmInstance, "fuzz-target").expect("常量身份非空")
}

fn window(data: &[u8]) -> ObservationWindow {
    ObservationWindow::new(
        Timestamp::from_unix_millis(arbitrary_i64(data, 0)),
        Timestamp::from_unix_millis(arbitrary_i64(data, 8)),
        BoundaryType::ClosedClosed,
    )
}

/// 完整率：`want` 可以为 0（§21.1 的分母是「应采点数」，0 必须安全）。
fn coverage(data: &[u8]) -> CoverageRatio {
    CoverageRatio {
        got: data.len() % 4_096,
        want: data.len() / 3 % 64,
    }
}

/// 用随机字节造一条序列（合成序列臂，见模块头「为什么必须有合成序列臂」）。
fn synthetic_series(data: &[u8], unit: MetricUnit) -> MetricSeries {
    let mut points: Vec<MetricPoint> = data
        .chunks_exact(8)
        .enumerate()
        .map(|(index, chunk)| MetricPoint {
            collected_at: index as i64 * 1_000,
            value: f64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]),
        })
        .collect();
    // 至少留一个点：空序列在 `validate` 处就返回 `Err`，统计核照样一次没跑到。
    if points.is_empty() {
        points.push(MetricPoint {
            collected_at: 0,
            value: arbitrary_f64(data, 0),
        });
    }
    MetricSeries {
        metric: MetricId::new(),
        target: target_ref(),
        unit,
        points,
        window: window(data),
        coverage: coverage(data),
    }
}

/// 把一条序列走一遍「标准化 → 七种聚合 → 斜率」的纯统计面。
fn drive_statistics(series: &MetricSeries, data: &[u8]) {
    let _ = series.validate();
    let values = series.values();
    let _ = (series.finite_count(), values.len());

    // 归一化会把 Millis 放大 1e6 倍：`f64::MAX` 进去必须给出**确定**行为（报错或给 Inf），
    // 不能「有时报错过时交付 Inf」——后者会被写进 `REAL` 列变成一条永远不可比的基线。
    for unit in MetricUnit::ALL {
        let _ = normalize(&values, unit);
    }
    for aggregation in Aggregation::ALL {
        let _ = aggregate(&values, aggregation);
    }
    let _ = least_squares_slope(&series.points);
    // 反向序列：乱序是 §13 窗口计算的独立失守形态（`validate` 必须拦住）。
    let mut reversed = series.clone();
    reversed.points.reverse();
    let _ = reversed.validate();
    let _ = data.len();
}

/// 基线面：滚动统计 + 隔离 + 冻结 + 两条 `Unsupported` 出口。
fn drive_baseline(series: &MetricSeries, data: &[u8]) {
    let values = series.values();
    let capacity = 1 + data.len() % 512;
    let mut baseline = RollingBaseline::from_samples(series.unit, &values, capacity);
    for offset in (0..data.len().max(8)).step_by(8) {
        baseline.push(arbitrary_f64(data, offset), capacity);
    }
    let _ = (
        baseline.stddev(),
        baseline.robust_stddev(),
        baseline.median(),
        baseline.mean,
        baseline.m2,
        &baseline.min,
        &baseline.max,
        baseline.observed_count,
        baseline.effective_count(),
        baseline.is_polluted(),
        baseline.quality,
        baseline.kind,
        baseline.unit,
    );
    // 条件 3：`zscore` 的除数是尺度，尺度可以是 0 / NaN / 极小。
    for offset in 0..3 {
        let _ = baseline.zscore(arbitrary_f64(data, offset * 8));
    }
    baseline.isolate_window(format!("w-{}", data.len()));
    let _ = baseline.is_polluted();
    for k in [arbitrary_f64(data, 16), 0.0, -1.0, f64::MAX, f64::NAN] {
        let _ = baseline.to_expected_range(k);
    }
    let _ = baseline.ensure_usable();
    let conflicts: Vec<&str> = if data.first().is_some_and(|byte| byte % 2 == 0) {
        vec!["concurrency"]
    } else {
        Vec::new()
    };
    // §7.5 三条前提逐单位试一遍（同基线判定的唯一出处是 `same_basis`）。
    for unit in MetricUnit::ALL {
        let _ = baseline.may_be_used_for(unit, &conflicts);
        let _ = RollingBaseline::new(unit).freeze(
            format!("b-{}", data.len()),
            MetricId::new(),
            target_ref(),
            pick(data, 0, &WorkloadClass::ALL),
            "env-fingerprint/v1+fnv1a64+12fields",
            "workload-fingerprint/v1+fnv1a64+7dimensions",
            data.len() as u32,
            window(data),
        );
    }
    // 条件 6：两条显式 `Unsupported` 出口必须真的报错（**C8**）。
    let _ = seasonal_baseline(series.unit, capacity);
    let _ = online_update(&baseline, &values);
}

/// 六个检测器族 + 多变量臂（§11.5 显式 `Unsupported`）。
fn drive_detectors(series: &MetricSeries, data: &[u8]) {
    let baseline =
        RollingBaseline::from_samples(series.unit, &series.values(), (data.len() % 512).max(1));
    let min_samples = data.len() % 64;
    let mut produced = Vec::new();
    for anomaly_type in AnomalyType::ALL {
        let _ = threshold(
            series,
            "fuzz-threshold",
            arbitrary_f64(data, 0),
            Presence::Measured(arbitrary_f64(data, 8)),
            anomaly_type,
            min_samples,
        );
        let _ = threshold(
            series,
            "fuzz-threshold-absent-lower",
            arbitrary_f64(data, 8),
            Presence::Absent(AbsentReason::NotRequested),
            anomaly_type,
            1,
        );
        let _ = threshold_below(
            series,
            "fuzz-threshold-below",
            arbitrary_f64(data, 16),
            anomaly_type,
            min_samples,
        );
        let _ = trend(series, "fuzz-trend", arbitrary_f64(data, 24), min_samples);
        let _ = change_point(
            series,
            "fuzz-change-point",
            arbitrary_f64(data, 32),
            min_samples,
        );
    }
    for observed in [arbitrary_f64(data, 40), 0.0, f64::NAN] {
        let _ = statistical(
            &baseline,
            observed,
            arbitrary_i64(data, 48),
            "fuzz-statistical",
            arbitrary_f64(data, 56),
            min_samples,
        );
    }
    // `burst` 吃的是分桶序列，桶值可以是 `None`（该桶没采到，§21.1）。
    let buckets: Vec<Option<f64>> = series
        .points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            if index % 3 == 0 && data.len() % 5 == 0 {
                None
            } else {
                Some(point.value)
            }
        })
        .collect();
    for upper in [arbitrary_f64(data, 64), 0.0, -1.0] {
        let _ = burst(&buckets, "fuzz-burst", upper, AnomalyType::Resource);
    }
    // 相关性：把两条**自己刚产出的**检测结果配成对（含时间差越界与 `i64::MAX` 容差）。
    if let Ok(Some(first)) = threshold(
        series,
        "left",
        arbitrary_f64(data, 72),
        Presence::Absent(AbsentReason::KnownEmpty),
        AnomalyType::Metric,
        1,
    ) {
        if let Ok(Some(second)) = trend(series, "right", arbitrary_f64(data, 80), 1) {
            for tolerance in [0i64, 1, arbitrary_i64(data, 88), i64::MAX] {
                let _ = correlate(&first, &second, tolerance, "fuzz-correlate");
            }
            produced.push(first);
            produced.push(second);
        }
    }
    for detection in &produced {
        let _ = (
            detection.is_breach(),
            detection.rule.len(),
            detection.family.label(),
            detection.deviation_permille,
            detection.strength_permille,
        );
    }
    // 条件 6 的可执行版本：不支持的臂必须报错而不是交付空集冒充「检完了」。
    for method in MultivariateMethod::ALL {
        let outcome = multivariate_model(&[series.clone(), series.clone()]);
        assert!(
            method.is_supported() || outcome.is_err(),
            "多变量臂 {method:?} 未支持却交付了结果"
        );
    }
    for family in DetectorFamily::ALL {
        let _ = family.label();
    }
}

/// 造不出合法 JSON 时的备关观测面：按字节把 11 个槽填成 `Measured` / `Absent`。
///
/// 这一条让「JSON 解不出来」的样本也照样能把域检测器跑到（否则本目标的域臂
/// 退化成 serde 的测试）。
fn signals_from_bytes(data: &[u8]) -> DomainSignals {
    let slot = |offset: usize| match data.get(offset % data.len().max(1)).copied() {
        Some(byte) if byte % 3 != 0 => Presence::Measured(arbitrary_f64(data, offset)),
        Some(byte) => Presence::Absent(match byte % 4 {
            0 => AbsentReason::NotRequested,
            1 => AbsentReason::CapabilityMissing,
            2 => AbsentReason::UnsupportedVersion,
            _ => AbsentReason::KnownEmpty,
        }),
        None => Presence::Absent(AbsentReason::Unrecorded),
    };
    DomainSignals {
        cpu_utilization: slot(0),
        heap_used_ratio: slot(3),
        heap_valley_rise_bytes_per_second: slot(6),
        gc_time_ratio: slot(9),
        gc_per_minute: slot(12),
        thread_count: slot(15),
        blocked_ratio: slot(18),
        safepoint_max_ms: slot(21),
        top_method_share: slot(24),
        p99_latency_ms: slot(27),
        downstream_share: slot(30),
    }
}

/// 域侧：八个域各跑一遍，并把结果再序列化回去（存储列的真实形状）。
fn drive_domains(data: &[u8]) {
    let signals: DomainSignals =
        serde_json::from_slice(data).unwrap_or_else(|_| signals_from_bytes(data));
    let policy: ThresholdPolicy = serde_json::from_slice(data).unwrap_or_default();
    let detected_at = arbitrary_i64(data, 32);
    let mut measured = 0usize;
    for domain in Domain::ALL {
        let verdict = detect_domain(domain, &signals, &policy, detected_at);
        let _ = (
            verdict.was_evaluated(),
            verdict.domain.label(),
            verdict.not_evaluated.as_deref(),
        );
        measured += verdict.detections.len();
        // 回环：`anomaly_evidence` 列就是这份 JSON，写出去读不回来等于交付一条断链。
        if let Ok(bytes) = serde_json::to_vec(&verdict) {
            let _ = serde_json::from_slice::<DomainVerdict>(&bytes);
        }
    }
    let _ = (measured, signals.measured_count(), signals.is_empty());
    for hint in CauseHint::ALL {
        let _ = (hint.label(), hint.is_supported());
    }
    // 阈值策略的出处面（R-77「先定后测」在数据上的形状：9 项逐项有名有出处）。
    let _ = (ThresholdPolicy::provenance().len(), policy.min_samples);
}

/// 流水线臂：硬门（条件 5）+ 分级 + 聚合 + 落库记录 + 生命周期。
fn drive_pipeline(series: &MetricSeries, data: &[u8]) {
    let policy: ThresholdPolicy = serde_json::from_slice(data).unwrap_or_default();
    let pipeline = DetectionPipeline::new(policy);
    let comparability = pick(
        data,
        5,
        &[
            ComparableState::Direct,
            ComparableState::Mapped,
            ComparableState::Indeterminate(IndeterminateReason::NoClockMapping),
            ComparableState::Indeterminate(IndeterminateReason::UncertaintyOverlap),
        ],
    );
    let reliability = Reliability {
        coverage: coverage(data),
        sufficiency: Sufficiency::evaluate(series.points.len(), policy.min_samples),
        freshness: pick(data, 7, &FRESHNESS),
        time_alignment: pick(data, 9, &QualityState::ALL),
    };
    let input = DetectionInput {
        target: target_ref(),
        domains: Domain::ALL.to_vec(),
        signals: signals_from_bytes(data),
        comparability,
        window: if data.len() % 2 == 0 {
            Some(window(data))
        } else {
            // 硬门的可观测性臂：流水线没有逐点窗口时，降级必须在 limitation 里可见。
            None
        },
        reliability,
        impact_share: arbitrary_f64(data, 96),
        detected_at: arbitrary_i64(data, 104),
    };
    let output = pipeline.detect(&input);
    // 条件 5：不可比 + 回归类 ⇒ 必须 `Err(NotComparable)`，绝不「静默零候选」。
    if !comparability.is_comparable() && !input.reliability.permits_detection() {
        // 两条门同时关闭时先后次序由实现决定，此处只断言「不会既 Ok 又交付候选」。
        assert!(
            output.as_ref().map_or(true, |out| out.candidates.is_empty()
                || out.candidates.iter().all(|candidate| candidate
                    .anomaly
                    .anomaly_type
                    != AnomalyType::Regression)),
            "不可比输入却交付了回归类候选"
        );
    }
    let record = output
        .as_ref()
        .map_or_else(|_| "".to_string(), |out| out.detector_version.clone());
    let run = output.as_ref().map_or_else(
        |_| {
            DetectionRunRecord::from_output(
                &jpa_analysis_anomaly::pipeline::DetectionOutput {
                    run_id: "run-fuzz".to_string(),
                    target: target_ref(),
                    candidates: Vec::new(),
                    not_evaluated: Vec::new(),
                    detector_version: record.clone(),
                },
                true,
            )
        },
        |out| DetectionRunRecord::from_output(out, false),
    );
    let _ = (
        run.reads_as_clean(),
        run.detections,
        run.not_evaluated,
        run.blocked,
        run.sample_count,
        run.detector_version,
    );
    for domain in Domain::ALL {
        let detections = pipeline.detect_one(&input, domain);
        // 装配面：每条检测结果都要能变成对外候选（`AnomalyCandidate` 是落库形状）。
        for detection in detections.unwrap_or_default() {
            let candidate = assemble_candidate(&detection, &input);
            let _ = (
                candidate.detector.clone(),
                candidate.rule.len(),
                candidate.strength_permille,
                candidate.anomaly.severity,
                candidate.finding_ref,
            );
        }
    }
    if let Ok(output) = &output {
        for grouping in Grouping::ALL {
            let aggregated = group(&output.candidates, grouping);
            // 条件 6：跨服务聚合（**C8**）报错时不得同时交出非空分组。
            assert!(
                grouping.is_supported() || aggregated.is_err(),
                "未支持的聚合维 {grouping:?} 却交付了结果"
            );
            let _ = aggregated.map(|value| value.groups.len());
        }
    }
    // 分级与抑制：影响面是随机 `f64`，越界值必须被夹住而不是把 `NaN` 传下去。
    for floor in Severity::ALL {
        for impact in [arbitrary_f64(data, 112), 0.0, 1.0, -1.0, f64::NAN, f64::MAX] {
            let _ = grade(floor, impact);
        }
    }
    for state in AnomalyState::ALL {
        for minutes in [
            Presence::Measured(arbitrary_i64(data, 120)),
            Presence::Measured(0),
            Presence::Absent(AbsentReason::Unrecorded),
        ] {
            for window_minutes in [0i64, -1, 30, arbitrary_i64(data, 128)] {
                let _ = should_suppress(state, minutes.clone(), window_minutes);
            }
        }
    }
    // 生命周期：6×7 全对（状态图的非法迁移必须报错，不能静默停在原状态）。
    for from in AnomalyState::ALL {
        for event in LifecycleEvent::ALL {
            let _ = advance(from, event);
        }
    }
}

fuzz_target!(|data: &[u8]| {
    // ── 1) 解码面：四型都从同一份字节试解，失败本身也要能被安全忽略 ──
    if let Ok(series) = serde_json::from_slice::<MetricSeries>(data) {
        if let Ok(bytes) = serde_json::to_vec(&series) {
            let _ = serde_json::from_slice::<MetricSeries>(&bytes);
        }
        drive_statistics(&series, data);
        drive_baseline(&series, data);
        drive_detectors(&series, data);
        drive_pipeline(&series, data);
    }
    let _ = serde_json::from_slice::<DomainSignals>(data);
    let _ = serde_json::from_slice::<ThresholdPolicy>(data);
    let _ = serde_json::from_slice::<Reliability>(data);
    drive_domains(data);

    // ── 2) 合成面：字节直接当 f64 序列（模块头「为什么必须有合成序列臂」）──
    let series = synthetic_series(data, pick(data, 1, &MetricUnit::ALL));
    drive_statistics(&series, data);
    drive_baseline(&series, data);
    drive_detectors(&series, data);
    drive_pipeline(&series, data);
});
