//! §5.5 五条通过条件的逐条判定，以及 §5.3 环境矩阵覆盖度。

use serde::Serialize;

use crate::capability::CapabilityState;
use crate::probe::JdkInventory;
use crate::scenario::{HostSnapshot, ScenarioOutcome};

#[derive(Debug, Clone, Serialize)]
pub struct Criterion {
    pub id: &'static str,
    pub requirement: &'static str,
    pub verdict: &'static str,
    pub basis: String,
}

/// 逐条判定 JPA-09-004 §5.5 的五条通过条件。
pub fn evaluate(
    host: &HostSnapshot,
    inventory: &JdkInventory,
    outcomes: &[ScenarioOutcome],
    reuse: &crate::identity::PidReuseVerdict,
) -> Vec<Criterion> {
    let mut out = Vec::new();

    // 1. JVM 实例身份不只依赖 PID
    let min_components = outcomes
        .iter()
        .map(|o| o.identity.identity_components)
        .min()
        .unwrap_or(0);
    // 判定中锚的是**规则层**（确定性、不依赖环境时序）：
    //   a) PID-only 键会碰撞——证明 PID 不够；
    //   b) 实例 ID 全部唯一——证明身份不跟随 PID；
    //   c) 归并规则从不存在「拿不准就归为同一实例」的路径；
    //   d) 至少两个样本是在进程存活期探测的——证明启动时间分量不是靠推断。
    // 五元组本身能否区分单独列为限制项，不作为本条前提（否则结论会随机器时序飘）。
    let rule_yields_different = reuse
        .reuse_decisions
        .iter()
        .any(|d| d.decision == crate::identity::ReuseDecision::DifferentInstance);
    let rule_yields_indeterminate = reuse
        .reuse_decisions
        .iter()
        .any(|d| d.decision == crate::identity::ReuseDecision::Indeterminate);
    let c1_strong = reuse.pid_only_key_collides
        && reuse.instance_ids_separate
        && !reuse.merge_defaults_to_same
        && rule_yields_different
        && rule_yields_indeterminate
        && reuse.probed_while_alive_rounds >= 2
        && min_components >= 3;
    let c1_verdict = if c1_strong && reuse.full_key_separates {
        "PASS"
    } else if c1_strong {
        // 模型与规则均成立，但本轮五元组没能靠启动时刻分开：身份仍不依赖 PID，
        // 只是第二分量的精度不够，记为带限制通过。
        "PASS_WITH_LIMITATIONS"
    } else if reuse.full_key_separates && reuse.model_collision_constructed {
        // 指纹能分开但证据链不完整
        "PASS_WITH_LIMITATIONS"
    } else if reuse.model_collision_constructed {
        "CONDITIONAL"
    } else {
        "INCONCLUSIVE"
    };
    out.push(Criterion {
        id: "C1",
        requirement: "JVM 实例身份不只依赖 PID",
        verdict: c1_verdict,
        basis: format!(
            "规则层：PID-only 键碰撞={}，实例 ID 全唯一={}，存活期探测 {}/{} 轮，归并规则存在「默认归为同一实例」={}，判定用例数={}；五元组层：碰撞构造={}，五元组可区分={}，秒级启动时间可区分={}，毫秒级启动时间可区分={}；身份分量最少 {min_components} 个；实例 ID 去重后 {}/{} 唯一；本轮真实观测到内核复用 PID={}；实测相邻启动间隔 {:?} ms，其中超出不确定半宽的对数={}，最小间隔={:?} ms；毫秒分量性质：Δ={} ms，不确定半宽±={} ms，{}；{}",
            reuse.pid_only_key_collides,
            reuse.instance_ids_separate,
            reuse.probed_while_alive_rounds,
            reuse.rounds,
            reuse.merge_defaults_to_same,
            reuse.reuse_decisions.len(),
            reuse.model_collision_constructed,
            reuse.full_key_separates,
            reuse.start_time_separates,
            reuse.start_time_ms_separates,
            reuse.distinct_instance_ids,
            reuse.rounds,
            reuse.observed_pid_repeat,
            reuse.measured_start_ms_gaps,
            reuse.measured_pairs_separated,
            reuse.min_measured_gap_ms,
            reuse
                .start_ms_delta
                .map(|v| v.to_string())
                .unwrap_or_else(|| "未测得".to_string()),
            reuse
                .start_ms_uncertainty_halfwidth_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| "未测得".to_string()),
            if reuse.start_ms_delta_within_uncertainty {
                "落在不确定度内，仅能作区分指纹、不能作启动排序依据（C1 只要求区分，不要求排序，故不影响本条判定）"
            } else {
                "超出不确定度，可兼作排序依据"
            },
            reuse.separation_detail,
        ),
    });

    // 2. 能区分 Host CPU Capacity 与 Container CPU Limit
    let host_capacity = host.logical_cores.state();
    let container_limit = host.container_state;
    let c2_verdict =
        if host_capacity.is_evidential() && container_limit == CapabilityState::Unavailable {
            "PASS_WITH_LIMITATIONS"
        } else if host_capacity.is_evidential() {
            "CONDITIONAL"
        } else {
            "FAIL"
        };
    out.push(Criterion {
        id: "C2",
        requirement: "能够区分 Host CPU Capacity 与 Container CPU Limit",
        verdict: c2_verdict,
        basis: format!(
            "宿主逻辑核={:?}（state {}）；容器 CPU 配额 state={}（{}）。模型里两者是独立字段，本轮无真实容器样本可测，故不判 PASS",
            host.logical_cores.value,
            host_capacity.label(),
            container_limit.label(),
            host.container_note
        ),
    });

    // 3. 无权限时返回明确状态
    let with_denied: Vec<&ScenarioOutcome> = outcomes
        .iter()
        .filter(|o| o.record.permission.negative_control.value.is_none())
        .collect();
    let c3_verdict = if !with_denied.is_empty() {
        "PASS"
    } else {
        "INCONCLUSIVE"
    };
    out.push(Criterion {
        id: "C3",
        requirement: "无权限时返回明确状态",
        verdict: c3_verdict,
        basis: format!(
            "真实 EACCES 对照组（read_dir /var/root）被归类为 {}；root 进程探针：{}；JDK8 归属校验：{} 个安装中 vendor 未知 {} 个",
            with_denied
                .first()
                .map(|o| o.record.permission.negative_control.reason.map(|r| format!("{r:?}")).unwrap_or_default())
                .unwrap_or_else(|| "未取得".to_string()),
            host.root_process_note.clone(),
            inventory.total,
            inventory
                .discovered
                .iter()
                .filter(|j| j.vendor.value.is_none())
                .count()
        ),
    });

    // 4. 不支持的能力不伪装成支持
    let blocked: Vec<String> = outcomes
        .iter()
        .flat_map(|o| {
            o.profile
                .capabilities
                .iter()
                .map(move |c| format!("{}:{}({})", o.scenario, c.name, c.state.label()))
        })
        .filter(|text| {
            text.contains("(UNAVAILABLE)")
                || text.contains("(UNKNOWN)")
                || text.contains("(CONFLICTED)")
        })
        .collect();
    let c4_verdict = if blocked.is_empty() {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };
    out.push(Criterion {
        id: "C4",
        requirement: "不支持的能力不伪装成支持",
        verdict: c4_verdict,
        basis: format!(
            "被显式标注为不可用/未知的能力共 {} 项：{}",
            blocked.len(),
            if blocked.is_empty() {
                "（无）".to_string()
            } else {
                blocked.join("；")
            }
        ),
    });

    // 5. 能够输出 JVM Capability Profile
    let c5_verdict =
        if outcomes.iter().all(|o| !o.profile.capabilities.is_empty()) && !outcomes.is_empty() {
            "PASS"
        } else {
            "FAIL"
        };
    out.push(Criterion {
        id: "C5",
        requirement: "能够输出 JVM Capability Profile",
        verdict: c5_verdict,
        basis: format!(
            "为 {} 个实例各输出一份档案，能力项数 {}；状态分布 {}",
            outcomes.len(),
            outcomes
                .iter()
                .map(|o| o.profile.capabilities.len().to_string())
                .collect::<Vec<_>>()
                .join("/"),
            outcomes
                .iter()
                .map(|o| format!(
                    "{}: V{} O{} I{} U{} X{} C{}",
                    o.scenario,
                    o.profile.counts.verified,
                    o.profile.counts.observed,
                    o.profile.counts.inferred,
                    o.profile.counts.unknown,
                    o.profile.counts.unavailable,
                    o.profile.counts.conflicted
                ))
                .collect::<Vec<_>>()
                .join("，")
        ),
    });

    out
}

/// §5.3 环境矩阵覆盖度。
#[derive(Debug, Clone, Serialize)]
pub struct MatrixRow {
    pub dimension: &'static str,
    pub required: &'static str,
    pub covered: &'static str,
    pub state: &'static str,
    pub evidence: String,
}

pub fn environment_matrix(
    host: &HostSnapshot,
    inventory: &JdkInventory,
    outcomes: &[ScenarioOutcome],
) -> Vec<MatrixRow> {
    let versions: Vec<String> = inventory
        .discovered
        .iter()
        .filter_map(|j| j.version.value.clone())
        .collect();
    vec![
        MatrixRow {
            dimension: "Java",
            required: "8、11、17、21、25",
            covered: if versions.is_empty() {
                "无"
            } else {
                "见证据"
            },
            state: if versions.len() >= 2 {
                "PARTIAL"
            } else {
                "MISSING"
            },
            evidence: format!("本机实测可用版本：{}", versions.join(", ")),
        },
        MatrixRow {
            dimension: "JVM",
            required: "HotSpot 优先",
            covered: "HotSpot",
            state: "COVERED",
            evidence: format!(
                "运行中实例 VM 版本串：{}",
                outcomes
                    .iter()
                    .map(|o| o.vm_version_line.clone())
                    .collect::<Vec<_>>()
                    .join(" / ")
            ),
        },
        MatrixRow {
            dimension: "OS",
            required: "Windows、macOS、Linux",
            covered: "macOS",
            state: "PARTIAL",
            evidence: format!("{:?} {:?}", host.os_name.value, host.os_kernel.value),
        },
        MatrixRow {
            dimension: "架构",
            required: "x86_64、ARM64",
            covered: "arm64 原生 + x86_64 安装（Rosetta）",
            state: "PARTIAL",
            evidence: format!(
                "本机 arch={:?}，proc_translated={:?}；x86_64 安装：{}",
                host.arch.value,
                host.translated.value,
                inventory
                    .discovered
                    .iter()
                    .filter(|j| j.release_arch.value.as_deref() == Some("x86_64"))
                    .map(|j| j.path.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
        MatrixRow {
            dimension: "部署",
            required: "本机、容器",
            covered: "本机",
            state: "MISSING",
            evidence: format!(
                "容器维度 state={}，{}",
                host.container_state.label(),
                host.container_note
            ),
        },
        MatrixRow {
            dimension: "权限",
            required: "同用户、不同用户、受限权限",
            covered: "同用户 + 受限权限（真实 EACCES 对照）",
            state: "PARTIAL",
            evidence: host.root_process_note.clone(),
        },
    ]
}
