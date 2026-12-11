//! §8.4 关键语义判定 + §8.5-3 的 Sample Count / Invocation Count 区分。
//!
//! 本模块只有一条主张：**语义结论必须携带证据，且证据的优先级高于名字**。
//!
//! - 事件名、字段名、文件名（`cpu.collapsed`、`jdk.ExecutionSample`、`weight`）
//!   都只算「名字」；
//! - `state` 分布、采集配置原文、权重单位声明、栈来源标记才算「证据」；
//! - [`resolve`] 在有名字冲突时**一律站证据**，并把被推翻的名字记成差异留痕。
//!
//! 这条纪律的可执行版本就是 `name_claim_conflicts_with_evidence_yields_evidence`
//! 那个测试：喂一个名字叫 cpu、证据全是 wall 的输入，断言结论是 wall。

use crate::collapsed::CollapsedOutcome;
use crate::jfr::JfrArm;
use crate::model::{ProfileType, Sample, SemanticBasis};

/// 一次语义判定的完整输出。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SemanticCall {
    pub profile_type: ProfileType,
    pub basis: SemanticBasis,
    /// 证据原文列表（进报告，便于人工复核）。
    pub evidence: Vec<String>,
    /// 与哪个名字/字段冲突（被证据推翻时填这里，§8.4 要求「不能只看名字」的留痕）。
    pub overridden_name: Option<String>,
}

/// collapsed 臂的语义判定。
///
/// 文本给不出任何语义证据，所以结论只能是**调用方声明的**（`declared_by` 说明是谁
/// 声明的，例如 `meta.yaml` 或 `--profile-type`），basis 记 `Inferred`——除非调用方
/// 连声明都没有，那就落 `Undetermined` + `Unknown`。
pub fn from_collapsed(outcome: &CollapsedOutcome, declared_by: Option<&str>) -> SemanticCall {
    let mut evidence = vec![outcome.absent_facet_reason().to_string()];
    match declared_by {
        Some(src) => {
            evidence.push(format!("profile_type 取自外部声明：{src}"));
            evidence.push(format!(
                "文本内证据：marker 帧 {} 个、推断帧 {} 个（都不构成采样语义证据）",
                outcome.marker_frame_count(),
                outcome
                    .provenance_tally
                    .get("InferredFrame")
                    .copied()
                    .unwrap_or(0)
            ));
            SemanticCall {
                profile_type: outcome.options.profile_type,
                basis: SemanticBasis::Inferred,
                evidence,
                overridden_name: None,
            }
        }
        None => {
            evidence.push("无外部声明：collapsed 单文件无法自证采样语义".to_string());
            SemanticCall {
                profile_type: ProfileType::Unknown,
                basis: SemanticBasis::Undetermined,
                evidence,
                overridden_name: None,
            }
        }
    }
}

/// JFR 臂的语义判定（证据 = `state` 分布 + 配置原文）。
pub fn from_jfr(arm: &JfrArm) -> SemanticCall {
    let (t, mut evidence) = crate::jfr::classify_profile_type(arm);
    // 配置原文是比 state 分布更强的声明级证据，两者都给且一致才配 Declared
    let has_declared_period = arm.interval.kind == crate::model::IntervalKind::Configured;
    for (n, v, owner) in arm.settings.iter().take(6) {
        // 能归属的写全名，不能归属的显式标「归属不明」——不让它伪装成声明
        match owner {
            Some(o) => evidence.push(format!("{o}#{n} = {v}")),
            None => evidence.push(format!("{n} = {v}（归属事件类不明）")),
        }
    }
    for i in arm.issues.iter().take(4) {
        evidence.push(format!("取证：{i}"));
    }
    let basis = if t == ProfileType::Unknown {
        SemanticBasis::Undetermined
    } else if has_declared_period {
        SemanticBasis::Declared
    } else {
        // state 直方图是观测证据而非采集器声明，判 Inferred 更诚实
        SemanticBasis::Inferred
    };
    evidence.push(format!(
        "jdk.ExecutionSample 共 {} 条；事件名本身不参与判定（§8.4）",
        arm.execution_samples
    ));
    SemanticCall {
        profile_type: t,
        basis,
        evidence,
        overridden_name: None,
    }
}

/// 名字派 vs 证据派冲突时的裁决（§8.4 的唯一入口）。
///
/// `name_claims` 是要**丢弃**的信息源（文件名/字段名/事件名里读出来的类型），
/// `calls` 是证据派结论。证据互相矛盾 → `Unknown`；证据齐且与名字不同 → 以证据为准
/// 并把名字记入 `overridden_name`。
pub fn resolve(name_claims: &[(&str, ProfileType)], calls: &[SemanticCall]) -> SemanticCall {
    let mut distinct: Vec<ProfileType> = calls
        .iter()
        .filter(|c| c.profile_type != ProfileType::Unknown)
        .map(|c| c.profile_type)
        .collect();
    distinct.sort_unstable();
    distinct.dedup();
    let decided = match distinct.len() {
        1 => distinct[0],
        // 多个证据派结论不一致：这是可比性问题，不是「挑一个顺眼的」
        0 => ProfileType::Unknown,
        _ => ProfileType::Unknown,
    };
    let conflicting = name_claims
        .iter()
        .filter(|(_, t)| decided != ProfileType::Unknown && *t != decided)
        .map(|(n, t)| format!("{n}→{t:?}"))
        .collect::<Vec<_>>();
    let mut evidence: Vec<String> = calls.iter().flat_map(|c| c.evidence.clone()).collect();
    if decided == ProfileType::Unknown {
        let arms: Vec<String> = calls
            .iter()
            .map(|c| format!("{:?}", c.profile_type))
            .collect();
        evidence.push(format!("证据派结论不一致或全缺（{arms:?}），拒绝判定"));
    }
    if !conflicting.is_empty() {
        evidence.push(format!(
            "以下名字线索被证据推翻：{}",
            conflicting.join(" / ")
        ));
    }
    SemanticCall {
        profile_type: decided,
        basis: if decided == ProfileType::Unknown {
            SemanticBasis::Undetermined
        } else {
            calls
                .iter()
                .filter(|c| c.profile_type == decided)
                .map(|c| c.basis)
                .max_by_key(|b| basis_rank(*b))
                .unwrap_or(SemanticBasis::Undetermined)
        },
        evidence,
        overridden_name: if conflicting.is_empty() {
            None
        } else {
            Some(conflicting.join(", "))
        },
    }
}

fn basis_rank(b: SemanticBasis) -> u8 {
    match b {
        SemanticBasis::Undetermined => 0,
        SemanticBasis::Inferred => 1,
        SemanticBasis::Declared => 2,
    }
}

/// §8.5-3：样本计数族。
///
/// 三个数**必须分开报**，因为它们在火焰图上的用途完全不同：
/// - `sample_count` = 样本条数（JFR 一条事件一个样本）；
/// - `weight_total`  = 聚合权重（collapsed 尾列之和）；
/// - `invocation_count` = **恒为 None**——Profile 数据里没有调用次数，任何
///   「方法被调用了 N 次」的说法都必须走 `WeightEstimation` 派生并留六项依据，
///   直接报数就是把样本数当调用次数（§4.5 语义硬约束第 2 条）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CountKinds {
    pub sample_count: u64,
    pub weight_total: f64,
    /// 唯一栈链数（不同调用路径的条数，不等于样本数）。
    pub distinct_stack_count: u64,
    pub invocation_count: Option<u64>,
    pub invocation_absent_reason: &'static str,
}

/// Profile 数据永远给不出调用次数，这句话是产品文案，不是注释。
pub const INVOCATION_ABSENT_REASON: &str =
    "Profile 采样数据不含调用次数信息；样本数不等于调用次数，任何 invocation count 必须由权重估算派生并记录估算依据";

impl CountKinds {
    pub fn from_samples(samples: &[Sample]) -> Self {
        let mut chains: Vec<String> = samples
            .iter()
            .map(|s| {
                s.stack
                    .frames
                    .iter()
                    .map(|f| f.symbol_name.clone().unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(";")
            })
            .collect();
        chains.sort_unstable();
        chains.dedup();
        Self {
            sample_count: samples.len() as u64,
            // 不用 `.sum()`：std 为 f64 的 `Sum` 以 `-0.0` 起步，空样本集会打印成
            // 「权重合计 -0」——报告里的负零会被读成「有负权重」，故显式从 0.0 累加。
            weight_total: samples.iter().fold(0.0f64, |acc, s| acc + s.weight.value),
            distinct_stack_count: chains.len() as u64,
            invocation_count: None,
            invocation_absent_reason: INVOCATION_ABSENT_REASON,
        }
    }

    /// 报告用文案（把「样本数不是调用次数」写进输出而不是写进代码注释）。
    pub fn claim(&self) -> String {
        match self.invocation_count {
            Some(n) => format!(
                "样本 {} 条 / 权重合计 {} / 唯一栈链 {} 条；invocation count={n}（**派生值，非观测**）",
                self.sample_count, self.weight_total, self.distinct_stack_count
            ),
            None => format!(
                "样本 {} 条 / 权重合计 {} / 唯一栈链 {} 条；invocation count=无（{}）",
                self.sample_count, self.weight_total, self.distinct_stack_count, self.invocation_absent_reason
            ),
        }
    }
}

use serde::Serialize;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collapsed::{parse, CollapsedOptions};
    use crate::model::{WeightSemantics, WeightUnit};

    fn cpu_evidence_call() -> SemanticCall {
        SemanticCall {
            profile_type: ProfileType::CpuSampling,
            basis: SemanticBasis::Inferred,
            evidence: vec!["state 全为 JVM_RUNNING".into()],
            overridden_name: None,
        }
    }

    #[test]
    fn name_claim_conflicts_with_evidence_yields_evidence() {
        // 文件名写 cpu、字段名叫 weight，但证据说这是墙钟采样——必须站证据
        let wall = SemanticCall {
            profile_type: ProfileType::WallClockSampling,
            basis: SemanticBasis::Declared,
            evidence: vec!["BLOCKED 占 40%".into()],
            overridden_name: None,
        };
        let r = resolve(&[("cpu.collapsed", ProfileType::CpuSampling)], &[wall]);
        assert_eq!(r.profile_type, ProfileType::WallClockSampling);
        assert_eq!(
            r.overridden_name.as_deref(),
            Some("cpu.collapsed→CpuSampling")
        );
        assert_eq!(r.basis, SemanticBasis::Declared);
    }

    #[test]
    fn conflicting_evidence_arms_refuse_to_decide() {
        let r = resolve(
            &[],
            &[cpu_evidence_call(), {
                let mut w = cpu_evidence_call();
                w.profile_type = ProfileType::LockContentionSampling;
                w
            }],
        );
        // 两个证据派结论不同 → Unknown，而不是随便挑一个
        assert_eq!(r.profile_type, ProfileType::Unknown);
        assert_eq!(r.basis, SemanticBasis::Undetermined);
        assert!(r.evidence.iter().any(|e| e.contains("不一致")));
    }

    #[test]
    fn collapsed_alone_cannot_self_certify_semantics() {
        let o = parse(
            "main;a;b 3\n",
            "cpu.collapsed",
            &CollapsedOptions::default(),
        );
        let bare = from_collapsed(&o, None);
        assert_eq!(bare.profile_type, ProfileType::Unknown);
        assert_eq!(bare.basis, SemanticBasis::Undetermined);
        // 有外部声明才给结论，且 basis 只能是 Inferred（不是 Declared）
        let with = from_collapsed(&o, Some("GD-P12 meta.yaml"));
        assert_eq!(with.profile_type, ProfileType::CpuSampling);
        assert_eq!(with.basis, SemanticBasis::Inferred);
    }

    #[test]
    fn jfr_arm_reports_declared_basis_only_with_period_setting() {
        let mut arm = JfrArm::default();
        arm.state_histogram.insert("JVM_RUNNING".into(), 50);
        arm.execution_samples = 50;
        let c = from_jfr(&arm);
        assert_eq!(c.profile_type, ProfileType::CpuSampling);
        // 只有实测周期时不算 Declared
        assert_eq!(c.basis, SemanticBasis::Inferred);
        arm.interval = crate::model::SamplingInterval {
            kind: crate::model::IntervalKind::Configured,
            period_ns: Some(10_000_000),
            evidence: Some("jdk.ActiveSetting".into()),
            observed_median_ns: None,
            observed_pairs: 0,
        };
        assert_eq!(from_jfr(&arm).basis, SemanticBasis::Declared);
    }

    #[test]
    fn invocation_count_is_always_absent_and_says_why() {
        let opts = CollapsedOptions {
            unit: WeightUnit::Count,
            semantics: WeightSemantics::SampleCount,
            ..Default::default()
        };
        let o = parse("main;a 3\nmain;a 3\nmain;b 4\n", "f", &opts);
        let c = CountKinds::from_samples(&o.samples);
        assert_eq!(c.sample_count, 3);
        // 两条 `main;a` 是两次采样、一条栈链——两个数必须不同，混用即语义错误
        assert_eq!(c.distinct_stack_count, 2);
        assert_eq!(c.weight_total, 10.0);
        assert_eq!(c.invocation_count, None);
        assert!(c.claim().contains("不等于调用次数"), "{}", c.claim());
    }
}
