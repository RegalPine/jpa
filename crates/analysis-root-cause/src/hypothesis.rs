//! 根因假设模型与规则驱动生成（JPA-04-012 §6 假设模型、§10 跨域根因分析）。
//!
//! ## 为什么生成是「规则表」而不是「推理」
//!
//! `JPA-04-012 §27 V1.0` 的字面清单写的是**规则驱动假设生成**；§11.5 的贝叶斯评估、
//! §6.5 第 4 项的历史案例匹配都排在 V1.1+（入口文档 **C8/O6**）。因此本模块的产出必须
//! 完全可由 [`RULES`] 表重放：给定症状分类 + 上下文可见性，输出的假设集合是确定的，
//! 不引入任何概率、不读任何模型。这也是 POC-17 评测能对「假设漏没漏」建真值的前提 ——
//! 一个非确定的生成器无法给出漏报基线（R-76）。
//!
//! ## §10 的「必须区分」是生成器的硬约束
//!
//! §10.2 末句「必须区分分配过量与对象保留问题」、§10.3 末句「GC 是主因还是上游分配
//! 压力的结果」、§10.5「锁等待增长不自动表示死锁」、§10.8「Safepoint 增长不应自动
//! 归因于 GC」——这四句在代码里就是**同一症状必须同时产出成对的竞争假设**，只产出一侧
//! 即为规范违规。用例 [`tests::the_discrimination_pairs_of_section_10_are_always_generated_together`]
//! 把四对都钉住（R-78 的可控面：混合故障归因不确定的根因之一就是只看到一个解释）。
//!
//! ## 假设状态机是本层补的（入口文档 **D-269**）
//!
//! §6.3 给了八个状态的字面清单，但**没有**给转移表；§15.4 只描述了验证结果的五种影响。
//! [`allowed_next`] 因此是 P8 的实现必需补充，其唯一出处在本函数，
//! 且每条边都能回指 §15.4 的一句原文（见函数内注释）。

use serde::{Deserialize, Serialize};

use jpa_domain::relation::EntityRef;
use jpa_domain::root_cause::{
    HypothesisFamily, HypothesisOrigin, HypothesisStatus, RootCauseHypothesis,
};

use crate::context::{DiagnosticContext, SymptomClass};
use crate::error::{DiagnosticError, DiagnosticResult};
use crate::verification::VerificationMethod;

/// 一条生成规则（§6.4 的叶 + §6.6 五条必备约束的模板）。
///
/// `Rule ID` 是稳定标识，进 `root_cause_hypothesis.rule_id`（Stage 3 加列）用于跨轮次
/// 对账：同一症状在同一数据集上应当命中同一批规则，否则 POC-17 的两臂差分无法归因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HypothesisRule {
    /// 规则标识（`P8-R<nn>`）。
    pub id: &'static str,
    /// 触发症状。
    pub symptom: SymptomClass,
    /// 产出假设的族。
    pub family: HypothesisFamily,
    /// 产出假设的叶（必须属于该族，见 [`RootCauseHypothesis::leaf_belongs_to_family`]）。
    pub leaf: &'static str,
    /// 机制陈述模板（§6.6 第 1 条）。
    pub mechanism: &'static str,
    /// 预期观测（§6.6 第 2 条）。
    pub expected_observations: &'static [&'static str],
    /// 反驳条件（§6.6 第 4 条）。
    pub refutation_conditions: &'static [&'static str],
    /// 验证方式（§6.6 第 5 条，取 §14.2 十项之一）。
    pub validation: VerificationMethod,
    /// 与另一条规则构成 §10 的「必须区分」对（`None` 表示无配对约束）。
    pub discriminator: Option<&'static str>,
}

/// §10 跨域根因规则表。
///
/// 表长 22 条：§10.1~§10.8 每个子节至少两条，且四个「必须区分」各成一对。
/// 用例 [`tests::the_rule_table_covers_every_section_10_subdiscipline`] 钉住覆盖率，
/// 新增域而不加规则即判红。
pub const RULES: &[HypothesisRule] = &[
    // §10.1 CPU：应用代码 / JVM 内部 / native / 容器限额 / 调度竞争 五类区分。
    HypothesisRule {
        id: "P8-R01",
        symptom: SymptomClass::ResourcePressure,
        family: HypothesisFamily::Application,
        leaf: "Hot Method",
        mechanism: "应用代码的热点方法消耗 CPU 时间",
        expected_observations: &[
            "CPU Profile 顶部方法自身时间占比显著",
            "Process CPU Time 随请求量同步",
        ],
        refutation_conditions: &["热点集中在 JVM 内部线程而非应用线程"],
        validation: VerificationMethod::TargetedProfiling,
        discriminator: Some("P8-R02"),
    },
    HypothesisRule {
        id: "P8-R02",
        symptom: SymptomClass::ResourcePressure,
        family: HypothesisFamily::Jvm,
        leaf: "JIT Behavior",
        mechanism: "JVM 内部线程（编译/GC）消耗 CPU，而非应用代码",
        expected_observations: &[
            "JVM 内部线程 CPU Time 占比上升",
            "Compilation 事件数或 Code Cache 使用变化",
        ],
        refutation_conditions: &["CPU 时间全部落在应用线程的栈上"],
        validation: VerificationMethod::JfrRecording,
        discriminator: Some("P8-R01"),
    },
    HypothesisRule {
        id: "P8-R03",
        symptom: SymptomClass::ResourcePressure,
        family: HypothesisFamily::Environment,
        leaf: "CPU Quota Change",
        mechanism: "容器 CPU 配额下降导致同等负载下利用率打满",
        expected_observations: &["CPU Quota 相对基线变化", "Throttling 计数出现"],
        refutation_conditions: &["配额与基线一致且无 throttling"],
        validation: VerificationMethod::ConfigurationComparison,
        discriminator: None,
    },
    // §10.2 内存：分配过量 vs 对象保留（末句「必须区分」）。
    HypothesisRule {
        id: "P8-R04",
        symptom: SymptomClass::MemoryRetention,
        family: HypothesisFamily::Application,
        leaf: "Excessive Allocation",
        mechanism: "对象分配速率过高导致年轻代快速填满",
        expected_observations: &["Allocation Rate 上升", "GC 后 Heap 回落到基线水平"],
        refutation_conditions: &["Post-GC Heap 持续上升（那是保留而非分配问题）"],
        validation: VerificationMethod::JfrRecording,
        discriminator: Some("P8-R05"),
    },
    HypothesisRule {
        id: "P8-R05",
        symptom: SymptomClass::MemoryRetention,
        family: HypothesisFamily::Resource,
        leaf: "Memory Pressure",
        mechanism: "对象被长生命周期引用保留，GC 后堆谷底持续上升",
        expected_observations: &["Post-GC Heap 单调上升", "Dominator Tree 存在支配性大对象"],
        refutation_conditions: &["GC 后 Heap 回落到基线水平"],
        validation: VerificationMethod::HeapAnalysis,
        discriminator: Some("P8-R04"),
    },
    HypothesisRule {
        id: "P8-R06",
        symptom: SymptomClass::MemoryRetention,
        family: HypothesisFamily::Application,
        leaf: "Algorithm Regression",
        mechanism: "集合类无界增长（缓存/列表未设上限）",
        expected_observations: &["对象数量随请求数线性增长", "GC Root 引用链指向集合字段"],
        refutation_conditions: &["对象数量在稳定负载下保持平稳"],
        validation: VerificationMethod::HeapAnalysis,
        discriminator: None,
    },
    // §10.3 GC：主因 vs 上游分配压力（末句）。
    HypothesisRule {
        id: "P8-R07",
        symptom: SymptomClass::GcPressure,
        family: HypothesisFamily::Jvm,
        leaf: "GC Pressure",
        mechanism: "GC 自身行为变化（收集器/并发阶段）导致停顿增长",
        expected_observations: &["GC Pause 增长而 Allocation Rate 未变", "Full GC 次数上升"],
        refutation_conditions: &["Allocation Rate 同比例上升（则 GC 是结果不是原因）"],
        validation: VerificationMethod::JfrRecording,
        discriminator: Some("P8-R08"),
    },
    HypothesisRule {
        id: "P8-R08",
        symptom: SymptomClass::GcPressure,
        family: HypothesisFamily::Application,
        leaf: "Excessive Allocation",
        mechanism: "上游分配压力增大，GC 频率上升是其结果",
        expected_observations: &[
            "Allocation Rate 与 GC Frequency 同步上升",
            "Promotion Rate 上升",
        ],
        refutation_conditions: &["Allocation Rate 持平而 GC Pause 增长"],
        validation: VerificationMethod::JfrRecording,
        discriminator: Some("P8-R07"),
    },
    // §10.4 线程。
    HypothesisRule {
        id: "P8-R09",
        symptom: SymptomClass::Queueing,
        family: HypothesisFamily::Concurrency,
        leaf: "Thread Pool Exhaustion",
        mechanism: "工作线程耗尽导致任务在队列中等待",
        expected_observations: &["Worker Utilization 接近 100%", "Thread Pool Queue 深度增长"],
        refutation_conditions: &["存在空闲工作线程而队列仍积压（那是调度而非容量问题）"],
        validation: VerificationMethod::ThreadAnalysis,
        discriminator: None,
    },
    HypothesisRule {
        id: "P8-R10",
        symptom: SymptomClass::Queueing,
        family: HypothesisFamily::Concurrency,
        leaf: "Thread Starvation",
        mechanism: "线程可运行但拿不到 CPU（配额或调度竞争）",
        expected_observations: &[
            "Runnable 线程数高而 CPU 利用率打满",
            "Task Duration 中排队占比上升",
        ],
        refutation_conditions: &["线程处于 BLOCKED/WAITING 而非 RUNNABLE"],
        validation: VerificationMethod::ThreadAnalysis,
        discriminator: Some("P8-R11"),
    },
    // §10.5 锁：等待增长 ≠ 死锁（末句）。
    HypothesisRule {
        id: "P8-R11",
        symptom: SymptomClass::Contention,
        family: HypothesisFamily::Concurrency,
        leaf: "Lock Contention",
        mechanism: "锁持有时间过长导致竞争线程堆积",
        expected_observations: &[
            "BLOCKED 线程占比上升",
            "存在稳定的 Lock Owner 与 Waiter Count",
        ],
        refutation_conditions: &["出现死锁环（那是另一假设，不是本假设）"],
        validation: VerificationMethod::LockAnalysis,
        discriminator: Some("P8-R10"),
    },
    HypothesisRule {
        id: "P8-R12",
        symptom: SymptomClass::Contention,
        family: HypothesisFamily::Dependency,
        leaf: "Retry Amplification",
        mechanism: "重试风暴放大了对同一资源的并发访问",
        expected_observations: &["Retry 计数上升", "Waiter Count 随重试同步"],
        refutation_conditions: &["无重试且并发度未变"],
        validation: VerificationMethod::PassiveObservation,
        discriminator: None,
    },
    // §10.6 方法。
    HypothesisRule {
        id: "P8-R13",
        symptom: SymptomClass::ExecutionSlowdown,
        family: HypothesisFamily::Application,
        leaf: "Hot Method",
        mechanism: "某方法自身执行变慢（自身 CPU 时间增长）",
        expected_observations: &["Self CPU Time 增长而调用次数不变"],
        refutation_conditions: &["增长集中在 Total 而非 Self（那是下游变慢）"],
        validation: VerificationMethod::TargetedProfiling,
        discriminator: Some("P8-R14"),
    },
    HypothesisRule {
        id: "P8-R14",
        symptom: SymptomClass::ExecutionSlowdown,
        family: HypothesisFamily::Application,
        leaf: "Algorithm Regression",
        mechanism: "代码变更引入更高复杂度（调用量不变而耗时上升）",
        expected_observations: &["方法自身墙钟时间上升", "与部署/版本变更时刻吻合"],
        refutation_conditions: &["Invocation Count 同比例上升（那是负载变化）"],
        validation: VerificationMethod::HistoricalComparison,
        discriminator: Some("P8-R13"),
    },
    // §10.7 Trace。
    HypothesisRule {
        id: "P8-R15",
        symptom: SymptomClass::DependencyLatency,
        family: HypothesisFamily::Dependency,
        leaf: "Downstream Latency",
        mechanism: "下游服务响应变慢，延迟体现在子 Span",
        expected_observations: &["子 Span 时长占比上升", "Server 侧耗时大于 Client 侧计算"],
        refutation_conditions: &["关键路径上无下游 Span 增长"],
        validation: VerificationMethod::PassiveObservation,
        discriminator: Some("P8-R16"),
    },
    HypothesisRule {
        id: "P8-R16",
        symptom: SymptomClass::DependencyLatency,
        family: HypothesisFamily::Dependency,
        leaf: "Network Delay",
        mechanism: "网络往返变慢（应用自身计算未变）",
        expected_observations: &[
            "Client 与 Server 侧差值增大",
            "Error Propagation 无显著上升",
        ],
        refutation_conditions: &["Server 侧自身耗时同步上升"],
        validation: VerificationMethod::PassiveObservation,
        discriminator: Some("P8-R15"),
    },
    HypothesisRule {
        id: "P8-R17",
        symptom: SymptomClass::ErrorPropagation,
        family: HypothesisFamily::Dependency,
        leaf: "Retry Amplification",
        mechanism: "超时触发重试，重试放大错误并进一步压垮依赖",
        expected_observations: &["Timeout 与 Retry 计数同步上升"],
        refutation_conditions: &["错误率上升但无超时/重试"],
        validation: VerificationMethod::PassiveObservation,
        discriminator: None,
    },
    // §10.8 JVM 内部：safepoint 不自动归因于 GC（末句）。
    HypothesisRule {
        id: "P8-R18",
        symptom: SymptomClass::JvmInternalDelay,
        family: HypothesisFamily::Jvm,
        leaf: "Safepoint Delay",
        mechanism: "非 GC 的 VM Operation 使线程到达 safepoint 变慢",
        expected_observations: &["Time To Safepoint 上升", "Safepoint 原因不是 GC"],
        refutation_conditions: &["停顿原因逐字记录为 GC"],
        validation: VerificationMethod::JfrRecording,
        discriminator: Some("P8-R07"),
    },
    HypothesisRule {
        id: "P8-R19",
        symptom: SymptomClass::JvmInternalDelay,
        family: HypothesisFamily::Jvm,
        leaf: "JIT Behavior",
        mechanism: "反优化或代码缓存溢出导致回退到解释执行",
        expected_observations: &["Deoptimization 事件集中出现", "Code Cache 使用接近上限"],
        refutation_conditions: &["编译/反编译事件与症状时刻无重叠"],
        validation: VerificationMethod::JfrRecording,
        discriminator: None,
    },
    // 吞吐与资源上限补充。
    HypothesisRule {
        id: "P8-R20",
        symptom: SymptomClass::ThroughputDegradation,
        family: HypothesisFamily::Resource,
        leaf: "Resource Limit",
        mechanism: "已达资源上限（连接数/句柄/内存上限）使并发被外部钳制",
        expected_observations: &["资源使用曲线在上限处平坦", "出现容量相关错误或等待"],
        refutation_conditions: &["使用量远低于已知上限"],
        validation: VerificationMethod::ConfigurationComparison,
        discriminator: None,
    },
    HypothesisRule {
        id: "P8-R21",
        symptom: SymptomClass::ExecutionSlowdown,
        family: HypothesisFamily::Environment,
        leaf: "Deployment Change",
        mechanism: "部署/配置变更引入性能退化",
        expected_observations: &["症状起点与部署事件时刻一致", "基线窗口内为旧版本"],
        refutation_conditions: &["变更时刻早于/晚于症状起点且无重叠不确定区间"],
        validation: VerificationMethod::HistoricalComparison,
        discriminator: None,
    },
    HypothesisRule {
        id: "P8-R22",
        symptom: SymptomClass::ResourcePressure,
        family: HypothesisFamily::Resource,
        leaf: "Resource Limit",
        mechanism: "内存上限过低使堆可用空间不足",
        expected_observations: &["Heap 配置相对实际占用偏小", "GC 后 Heap 仍接近上限"],
        refutation_conditions: &["Heap 上限远大于峰值占用"],
        validation: VerificationMethod::ConfigurationComparison,
        discriminator: None,
    },
];

/// 假设来源的可见性前提（决定某条规则本轮能否生成）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RuleVisibility {
    /// 仅需症状即可生成。
    SymptomOnly,
    /// 需要环境上下文（§4.4）在场。
    NeedsEnvironment,
    /// 需要基线时间范围（§4.3 第 3 项）在场。
    NeedsBaseline,
    /// 需要 Trace 证据引用（§10.7 的判据）。
    NeedsTrace,
}

impl HypothesisRule {
    /// 该规则的可见性前提（据 §10 各子节的分析维度是否需跨窗口/跨源）。
    pub fn visibility(&self) -> RuleVisibility {
        match self.validation {
            VerificationMethod::HistoricalComparison => RuleVisibility::NeedsBaseline,
            VerificationMethod::ConfigurationComparison => RuleVisibility::NeedsEnvironment,
            VerificationMethod::PassiveObservation => RuleVisibility::NeedsTrace,
            _ => RuleVisibility::SymptomOnly,
        }
    }

    /// 查规则（按稳定 id）。
    pub fn find(id: &str) -> Option<&'static HypothesisRule> {
        RULES.iter().find(|rule| rule.id == id)
    }

    /// 本规则配对的**同症状**规则（跳症状的判别配对不参与同批校验）。
    pub fn symptom_partner(&self) -> Option<&'static str> {
        let partner = self.discriminator?;
        HypothesisRule::find(partner)
            .filter(|other| other.symptom == self.symptom)
            .map(|other| other.id)
    }
}

/// §6.3 假设状态的合法后继（P8 补，见模块头 D-269）。
///
/// 每条边都对应 §15.4 的一句话；不在表内的转移一律拒绝。
pub fn allowed_next(from: HypothesisStatus) -> &'static [HypothesisStatus] {
    use HypothesisStatus as S;
    match from {
        // 生成后进入评估。
        S::Generated => &[S::UnderEvaluation, S::Rejected],
        // §15.4「增强假设 / 降低假设置信度 / 排除假设」。
        S::UnderEvaluation => &[
            S::Supported,
            S::WeaklySupported,
            S::Contradicted,
            S::Inconclusive,
            S::Rejected,
        ],
        // 增强后可进入验证（§14）；证据被削弱则退回。
        S::Supported => &[
            S::Verified,
            S::WeaklySupported,
            S::Contradicted,
            S::Rejected,
        ],
        // §12.4 保留态可以因新证据升档或经反证排除。
        S::WeaklySupported => &[S::Supported, S::Contradicted, S::Inconclusive, S::Rejected],
        // 反证后仍可翻案（新证据），但不直接跳 `VERIFIED`。
        S::Contradicted => &[S::Rejected, S::UnderEvaluation],
        // 证据不足态与保留态同构。
        S::Inconclusive => &[S::UnderEvaluation, S::Rejected],
        // 已验证是终态（再被反证需要新一轮会话，不在本轮内静默回退）。
        S::Verified => &[],
        // 被排除是终态。
        S::Rejected => &[],
        // 未记录态（`#[serde(other)]`）：它不是 §6.3 的七态之一，而是「反序列化
        // 撞见了不认识的标签」。给它任何后继都等于替规范补一条转移边，
        // 因此终态 —— 调用方必须先回到完整状态机（重新评估）才能推进。
        S::Unknown => &[],
    }
}

/// 推进假设状态（§6.3 + §15.4）。非法转移返回 `HypothesisConflict`。
pub fn advance_status(
    hypothesis: &mut RootCauseHypothesis,
    to: HypothesisStatus,
) -> DiagnosticResult<()> {
    if allowed_next(hypothesis.status).contains(&to) {
        hypothesis.status = to;
        Ok(())
    } else {
        // §12.2 的错误类型用于「同一假设被推向互斥状态」：`VERIFIED → GENERATED`
        // 这类回退意味着两轮结论打架，不能静默接受。
        Err(DiagnosticError::HypothesisConflict)
    }
}

/// 规则驱动的假设生成器（§22.2 `HypothesisGenerator` 的实现，见 [`crate::api`]）。
#[derive(Debug, Clone, Copy, Default)]
pub struct RuleGenerator;

impl RuleGenerator {
    /// 按症状生成假设（§10 全覆盖，配对规则同批产出）。
    ///
    /// 上下文不完整时**缩减**而不是硬编：例如没有基线窗口就不会生成需要历史比较的
    /// 规则，但会留下一条说明，避免调用方把「没生成」读成「已排除」（§21.4 降级可见）。
    pub fn generate(
        hypothesis_id_prefix: &str,
        context: &DiagnosticContext,
        symptom: SymptomClass,
    ) -> DiagnosticResult<GenerationOutcome> {
        context.validate()?;
        let mut hypotheses = Vec::new();
        let mut skipped = Vec::new();
        // 第一遍：先算出因上下文缺失而不可用的规则（§21.4 降级可见）。
        let mut blocked: Vec<(&'static str, &'static str)> = RULES
            .iter()
            .filter(|rule| rule.symptom == symptom)
            .filter_map(|rule| Self::blocked_reason(rule, context).map(|reason| (rule.id, reason)))
            .collect();
        // 第二遍：配对规则必须同批缩减 —— 只剩一侧时「判别」无从谈起（§10），
        // 因此把对侧一并撤下并沿用同一原因，而不是留下一侧假装判别完成。
        for (id, reason) in blocked.clone() {
            let Some(partner) = HypothesisRule::find(id).and_then(HypothesisRule::symptom_partner)
            else {
                continue;
            };
            if !blocked.iter().any(|(other, _)| *other == partner) {
                blocked.push((partner, reason));
            }
        }
        for rule in RULES.iter().filter(|rule| rule.symptom == symptom) {
            if let Some((_, reason)) = blocked.iter().find(|(id, _)| *id == rule.id) {
                skipped.push((rule.id, *reason));
                continue;
            }
            match Self::instantiate(hypothesis_id_prefix, rule, &context.target) {
                Some(hypothesis) => hypotheses.push(hypothesis),
                // 模板自身不满足 §6.6 五条 ⇒ 是表的缺陷，静默跳过会掩盖它。
                None => skipped.push((rule.id, "RULE_VIOLATES_SECTION_6_6")),
            }
        }
        Ok(GenerationOutcome {
            hypotheses,
            skipped,
        })
    }

    /// 该规则本轮是否因上下文缺失不可用。
    fn blocked_reason(rule: &HypothesisRule, context: &DiagnosticContext) -> Option<&'static str> {
        match rule.visibility() {
            RuleVisibility::SymptomOnly => None,
            RuleVisibility::NeedsEnvironment if context.environment.is_none() => {
                Some("ENVIRONMENT_UNKNOWN")
            }
            RuleVisibility::NeedsBaseline if context.time.baseline.is_none() => {
                Some("BASELINE_WINDOW_MISSING")
            }
            RuleVisibility::NeedsTrace if context.evidence_refs.is_empty() => {
                Some("TRACE_EVIDENCE_MISSING")
            }
            _ => None,
        }
    }

    /// 由规则实例化假设（§6.2 十三项中的必填项由 [`RootCauseHypothesis::new`] 校验）。
    fn instantiate(
        prefix: &str,
        rule: &HypothesisRule,
        target: &EntityRef,
    ) -> Option<RootCauseHypothesis> {
        RootCauseHypothesis::new(
            format!("{prefix}-{}", rule.id),
            rule.family,
            rule.leaf,
            format!("{}（规则 {}）", rule.mechanism, rule.id),
            target.clone(),
            rule.mechanism,
            rule.expected_observations
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            rule.refutation_conditions
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            rule.validation.label(),
            HypothesisOrigin::Rule,
        )
    }

    /// §6.5 第 4 项「历史案例匹配」的显式失败出口（入口文档 **C8/O6**）。
    pub fn generate_from_historical_cases(&self) -> DiagnosticResult<Vec<RootCauseHypothesis>> {
        Err(DiagnosticError::InvalidContext)
    }
}

/// 一次生成的结果（含被缩减的规则与原因）。
#[derive(Debug, Clone, PartialEq)]
pub struct GenerationOutcome {
    /// 生成的假设。
    pub hypotheses: Vec<RootCauseHypothesis>,
    /// 未生成的规则及原因（`rule_id` → 稳定码）。
    pub skipped: Vec<(&'static str, &'static str)>,
}

impl GenerationOutcome {
    /// 从假设 id 反查规则 id（实例化时写为 `{prefix}-{RULE_ID}`，是唯一可重放关联）。
    fn rule_id_of(hypothesis: &RootCauseHypothesis) -> Option<&'static str> {
        RULES
            .iter()
            .find(|rule| hypothesis.id.ends_with(rule.id))
            .map(|rule| rule.id)
    }

    /// §10 配对完整性：出现配对规则之一时，另一条也必须在结果里（或**同时**被缩减）。
    ///
    /// 只校**同症状**内的配对：跳症状的 discriminator（如 P8-R18 ↔ P8-R07 表达
    /// §10.8「safepoint 不应自动归因于 GC」）属于两个独立生成调用，不能要求同批在场。
    pub fn unpaired_rules(&self) -> Vec<&'static str> {
        let present: Vec<&'static str> = self
            .hypotheses
            .iter()
            .filter_map(Self::rule_id_of)
            .chain(
                self.skipped
                    .iter()
                    .filter(|(_, reason)| *reason == "RULE_VIOLATES_SECTION_6_6")
                    .map(|(id, _)| *id),
            )
            .collect();
        let mut unpaired = Vec::new();
        for rule in RULES {
            // 只校**同症状**配对：跳症状的 discriminator（P8-R18 ↔ P8-R07 表达 §10.8
            // 「safepoint 不应自动归因于 GC」）分属两个独立生成调用，不得要求同批在场。
            let Some(partner) = rule.symptom_partner() else {
                continue;
            };
            let here = present.contains(&rule.id);
            let there = present.contains(&partner);
            if here != there {
                unpaired.push(rule.id);
            }
        }
        unpaired
    }

    /// 本次生成涉及的症状（缩减后可能为空）。
    pub fn symptom(&self) -> Option<SymptomClass> {
        self.hypotheses
            .first()
            .and_then(|hypothesis| Self::rule_id_of(hypothesis))
            .and_then(HypothesisRule::find)
            .map(|rule| rule.symptom)
    }
}

/// §12.4 假设保留：证据不足时只能落到两个保留态之一。
pub fn retention_status(
    hypothesis: &RootCauseHypothesis,
    has_contradiction: bool,
) -> HypothesisStatus {
    if has_contradiction {
        return HypothesisStatus::Contradicted;
    }
    if hypothesis.supporting.is_empty() {
        return HypothesisStatus::Inconclusive;
    }
    HypothesisStatus::WeaklySupported
}

/// §12.3 排除必须说明的五项（逐字对应规范列表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusionRecord {
    /// 1/5 排除原因。
    pub reason: String,
    /// 2/5 反驳证据引用。
    pub contradicting_evidence_ids: Vec<String>,
    /// 3/5 数据范围说明。
    pub data_range: String,
    /// 4/5 适用条件。
    pub applicable_conditions: Vec<String>,
    /// 5/5 仍存的不确定性。
    pub residual_uncertainty: String,
}

impl ExclusionRecord {
    /// §12.3 五项清单。
    pub const FIELD_NAMES: [&'static str; 5] = [
        "reason",
        "contradicting_evidence",
        "data_range",
        "applicable_conditions",
        "residual_uncertainty",
    ];

    /// 五缺一即不构成合法排除（防止「为了得到单一答案而强制淘汰候选」，§12.4 末句）。
    pub fn is_valid(&self) -> bool {
        !self.reason.trim().is_empty()
            && !self.contradicting_evidence_ids.is_empty()
            && !self.data_range.trim().is_empty()
            && !self.applicable_conditions.is_empty()
            && !self.residual_uncertainty.trim().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::context_fixture;
    use jpa_domain::relation::EntityType;

    #[test]
    fn the_rule_table_is_well_formed_against_the_section_6_4_taxonomy() {
        // 每条规则的叶必须属于其族（§6.2 的 `leaf_belongs_to_family` 是唯一口径）。
        assert!(!RULES.is_empty());
        for rule in RULES {
            assert!(
                RootCauseHypothesis::leaf_belongs_to_family(rule.family, rule.leaf),
                "{} 的叶 {} 不属于 {:?}",
                rule.id,
                rule.leaf,
                rule.family
            );
            assert!(!rule.mechanism.trim().is_empty(), "{} 无机制", rule.id);
            assert!(
                !rule.expected_observations.is_empty(),
                "{} 无预期观测",
                rule.id
            );
            assert!(
                !rule.refutation_conditions.is_empty(),
                "{} 无反驳条件",
                rule.id
            );
            assert!(
                rule.validation.is_supported_v1(),
                "{} 的验证方式超出 V1.0",
                rule.id
            );
        }
        // 规则 id 唯一。
        for rule in RULES {
            assert_eq!(
                RULES.iter().filter(|other| other.id == rule.id).count(),
                1,
                "规则 id 重复：{}",
                rule.id
            );
        }
    }

    #[test]
    fn the_rule_table_covers_every_section_10_subdiscipline() {
        // §10.1~§10.8 八小节都要有规则；用症状分类反推覆盖面。
        let covered: Vec<SymptomClass> = RULES.iter().map(|rule| rule.symptom).collect();
        for symptom in SymptomClass::ALL {
            assert!(
                covered.contains(&symptom),
                "§10 的 {symptom:?} 没有任何生成规则，跨域根因会出现整域漏报"
            );
        }
    }

    #[test]
    fn the_discrimination_pairs_of_section_10_are_always_generated_together() {
        // 四对「必须区分」：分配 vs 保留、GC 主因 vs 分配结果、锁竞争 vs 饥饿、
        // 方法自身 vs 下游。配对断裂即违规。
        let pairs = [
            ("P8-R04", "P8-R05"),
            ("P8-R07", "P8-R08"),
            ("P8-R10", "P8-R11"),
            ("P8-R13", "P8-R14"),
        ];
        for (left, right) in pairs {
            let left_rule = HypothesisRule::find(left).expect("规则存在");
            let right_rule = HypothesisRule::find(right).expect("规则存在");
            assert_eq!(left_rule.discriminator, Some(right), "{left} 的配对被改动");
            assert_eq!(right_rule.discriminator, Some(left), "{right} 的配对被改动");
        }
        // 生成层面：同一批结果里不得只出现配对的一侧。
        let context = context_fixture();
        let outcome = RuleGenerator::generate("h", &context, SymptomClass::MemoryRetention)
            .expect("上下文完整");
        assert!(
            outcome.unpaired_rules().is_empty(),
            "配对断裂：{:?}",
            outcome.unpaired_rules()
        );
        assert_eq!(
            outcome.hypotheses.len(),
            3,
            "分配过量 + 对象保留 + 无界增长（P8-R04/05/06）必须同时在场"
        );
    }

    #[test]
    fn a_missing_baseline_narrows_the_ruleset_and_says_so() {
        // §21.4 降级可见：缩减掉的规则要留下稳定码，而不是让调用方以为「没有该假设」。
        let mut context = context_fixture();
        context.time.baseline = None;
        let outcome = RuleGenerator::generate("h", &context, SymptomClass::ExecutionSlowdown)
            .expect("上下文仍可用");
        assert!(outcome
            .skipped
            .iter()
            .any(|(id, reason)| *id == "P8-R14" && *reason == "BASELINE_WINDOW_MISSING"));
        assert!(
            outcome.unpaired_rules().is_empty(),
            "配对规则要同批缩减：{:?}",
            outcome.unpaired_rules()
        );
        // 但 P8-R15（依赖延迟）属于另一症状，不应出现在本症状结果里。
        assert!(!outcome
            .hypotheses
            .iter()
            .any(|hypothesis| hypothesis.leaf == "Downstream Latency"));
    }

    #[test]
    fn a_cross_symptom_discriminator_links_the_section_10_8_guard() {
        // §10.8 末句「Safepoint 时间增长不应自动归因于 GC」的形式：两条规则分属不同
        // 症状，但互为反证条件，因此生成 JvmInternalDelay 时不得要求 P8-R07 同批在场。
        let safepoint = HypothesisRule::find("P8-R18").expect("规则存在");
        assert_eq!(safepoint.discriminator, Some("P8-R07"));
        assert_eq!(
            safepoint.symptom_partner(),
            None,
            "跳症状配对不参与同批校验"
        );
        let context = context_fixture();
        let outcome = RuleGenerator::generate("h", &context, SymptomClass::JvmInternalDelay)
            .expect("上下文完整");
        assert!(outcome.unpaired_rules().is_empty());
        assert_eq!(outcome.hypotheses.len(), 2, "P8-R18 + P8-R19");
        assert_eq!(
            outcome.hypotheses[0].refutation_conditions[0], "停顿原因逐字记录为 GC",
            "反证条件必须指向 GC 假设，否则 §10.8 的区分不落盘"
        );
    }

    #[test]
    fn hypothesis_status_transitions_follow_the_section_15_4_effects() {
        use HypothesisStatus as S;
        assert!(allowed_next(S::Generated).contains(&S::UnderEvaluation));
        assert!(
            !allowed_next(S::Generated).contains(&S::Verified),
            "未评估不能直接验证"
        );
        assert!(
            allowed_next(S::Verified).is_empty(),
            "VERIFIED 是终态，静默回退会让两轮结论打架"
        );
        assert!(allowed_next(S::Rejected).is_empty());
        let target = EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空");
        let mut hypothesis = RootCauseHypothesis::new(
            "h-1",
            HypothesisFamily::Jvm,
            "GC Pressure",
            "GC 停顿增长",
            target,
            "并发标记阶段被截断",
            vec!["Pause 上升".into()],
            vec!["Allocation Rate 同步上升".into()],
            VerificationMethod::JfrRecording.label(),
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备");
        assert_eq!(
            advance_status(&mut hypothesis, S::Verified),
            Err(DiagnosticError::HypothesisConflict)
        );
        assert_eq!(hypothesis.status, S::Generated, "非法转移必须保持原状态");
        assert!(advance_status(&mut hypothesis, S::UnderEvaluation).is_ok());
        assert_eq!(hypothesis.status, S::UnderEvaluation);
    }

    #[test]
    fn historical_case_generation_is_refused_not_silently_empty() {
        // C8/O6：显式 Unsupported，且错误类型要落在「上下文/能力不足」而不是成功返回空表。
        let outcome = RuleGenerator.generate_from_historical_cases();
        assert_eq!(outcome, Err(DiagnosticError::InvalidContext));
        assert!(!HypothesisOrigin::HistoricalCase.is_supported());
        assert_eq!(HypothesisOrigin::ALL.len(), 6, "§6.5 六项");
        assert_eq!(
            HypothesisOrigin::ALL
                .iter()
                .filter(|o| !o.is_supported())
                .count(),
            1
        );
    }

    #[test]
    fn an_incomplete_exclusion_is_not_an_exclusion() {
        let record = ExclusionRecord {
            reason: "无 GC 事件".into(),
            contradicting_evidence_ids: vec![],
            data_range: "0~60s".into(),
            applicable_conditions: vec!["同实例".into()],
            residual_uncertainty: "JFR 未开启".into(),
        };
        assert!(
            !record.is_valid(),
            "缺反驳证据的排除就是 §12.4 禁止的强制淘汰"
        );
        assert_eq!(ExclusionRecord::FIELD_NAMES.len(), 5, "§12.3 五项");
    }

    #[test]
    fn retention_never_forces_a_single_answer() {
        let target = EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空");
        let mut hypothesis = RootCauseHypothesis::new(
            "h-2",
            HypothesisFamily::Dependency,
            "Downstream Latency",
            "下游变慢",
            target,
            "下游 p99 上升传导到本服务",
            vec!["子 Span 时长上升".into()],
            vec!["Client/Server 差值不变".into()],
            VerificationMethod::PassiveObservation.label(),
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备");
        assert_eq!(
            retention_status(&hypothesis, false),
            HypothesisStatus::Inconclusive,
            "零支持证据时不得升档到 WEAKLY_SUPPORTED"
        );
        hypothesis
            .supporting
            .push(crate::evidence::fixture_evidence("ev-1"));
        assert_eq!(
            retention_status(&hypothesis, false),
            HypothesisStatus::WeaklySupported
        );
        assert_eq!(
            retention_status(&hypothesis, true),
            HypothesisStatus::Contradicted
        );
    }
}
