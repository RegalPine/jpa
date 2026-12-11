//! 能力状态与带出处的探测值（JPA-02-002 §9 能力判定、JPA-02-010 §19 质量口径）。
//!
//! 核心约束：**任何一条结论都必须能被追溯到它是如何得来的**。
//! 因此本模块不允许出现「裸值」——每个字段都携带 `state`（可信度层级）、
//! `method`（探针手段）与 `evidence`（原始输出摘要），
//! 这正是 §5.5 第 4 条「不支持的能力不伪装成支持」的实现前提。

use serde::Serialize;

/// 能力/结论状态。7 值取 `JPA-02-002` §9 与 `JPA-02-010` §19.2 的并集口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CapabilityState {
    /// 已验证：由权威接口直接取得，可复算
    Verified,
    /// 已观测：由外部命令/文件实际输出取得，未二次校验
    Observed,
    /// 推断：由间接线索推出，存在出错可能
    Inferred,
    /// 用户提供：来自配置或命令行，未经验证
    UserProvided,
    /// 未知：探针已执行但未能得出结论
    Unknown,
    /// 不可用：该能力在当前环境/权限/机制下不可能取得
    Unavailable,
    /// 冲突：多来源给出互相矛盾的结果，必须保留双方证据
    Conflicted,
}

impl CapabilityState {
    pub fn label(self) -> &'static str {
        match self {
            CapabilityState::Verified => "VERIFIED",
            CapabilityState::Observed => "OBSERVED",
            CapabilityState::Inferred => "INFERRED",
            CapabilityState::UserProvided => "USER_PROVIDED",
            CapabilityState::Unknown => "UNKNOWN",
            CapabilityState::Unavailable => "UNAVAILABLE",
            CapabilityState::Conflicted => "CONFLICTED",
        }
    }

    /// 是否构成「已识别」的证据强度（§9：仅 VERIFIED/OBSERVED 可直接支撑结论）。
    pub fn is_evidential(self) -> bool {
        matches!(self, CapabilityState::Verified | CapabilityState::Observed)
    }
}

/// 不可用/未知的原因分类。区分「没有这个概念」与「有但拿不到」是 §5.5 第 3 条的关键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UnavailableReason {
    /// 当前平台不存在该数据源（如 macOS 无 /proc）
    NotSupportedOnPlatform,
    /// 权限不足（EACCES / 目标进程属主不同）
    PermissionDenied,
    /// 目标主动禁用（-XX:+DisableAttachMechanism）
    DisabledByTarget,
    /// 依赖的外部服务未运行（docker daemon）
    ServiceNotRunning,
    /// 探针执行失败或超时
    ProbeFailed,
    /// 该维度未在本轮实验中覆盖
    OutOfScope,
}

/// 一个带出处的值。
#[derive(Debug, Clone, Serialize)]
pub struct ProbeValue<T> {
    pub value: Option<T>,
    pub state: CapabilityState,
    /// 探针手段（命令行/系统调用/文件路径）
    pub method: String,
    /// 原始证据摘要（截断保留），供报告回溯
    pub evidence: String,
    /// state 为 Unavailable/Unknown 时的原因
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnavailableReason>,
}

impl<T> ProbeValue<T> {
    pub fn new(
        value: T,
        state: CapabilityState,
        method: &str,
        evidence: impl Into<String>,
    ) -> Self {
        Self {
            value: Some(value),
            state,
            method: method.to_string(),
            evidence: evidence.into(),
            reason: None,
        }
    }

    /// 无法取得值：必须显式给出状态与原因，禁止留空假装成功。
    pub fn absent(
        state: CapabilityState,
        reason: UnavailableReason,
        method: &str,
        evidence: impl Into<String>,
    ) -> Self {
        Self {
            value: None,
            state,
            method: method.to_string(),
            evidence: evidence.into(),
            reason: Some(reason),
        }
    }

    pub fn state(&self) -> CapabilityState {
        self.state
    }
}

/// 单项诊断能力。
#[derive(Debug, Clone, Serialize)]
pub struct Capability {
    /// 能力名（ATTACH / JFR / JMX_LOCAL_CONNECTOR / GC_MBEAN ...）
    pub name: &'static str,
    pub state: CapabilityState,
    /// 判定所依据的探针
    pub method: String,
    /// 原始输出摘要
    pub evidence: String,
    /// 不可用原因（可空）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnavailableReason>,
    /// 该能力不可用时受影响的分析域（JPA-02-002 §9.3 影响说明）
    pub impact: &'static str,
}

impl Capability {
    pub fn available(
        name: &'static str,
        state: CapabilityState,
        method: &str,
        evidence: impl Into<String>,
        impact: &'static str,
    ) -> Self {
        Self {
            name,
            state,
            method: method.to_string(),
            evidence: evidence.into(),
            reason: None,
            impact,
        }
    }

    pub fn blocked(
        name: &'static str,
        state: CapabilityState,
        reason: UnavailableReason,
        method: &str,
        evidence: impl Into<String>,
        impact: &'static str,
    ) -> Self {
        Self {
            name,
            state,
            method: method.to_string(),
            evidence: evidence.into(),
            reason: Some(reason),
            impact,
        }
    }
}

/// JVM 能力档案（JPA-02-002 §9.2 `JvmCapabilityProfile`）。
#[derive(Debug, Clone, Serialize)]
pub struct JvmCapabilityProfile {
    pub jvm_instance_id: String,
    pub pid: u32,
    pub scenario: &'static str,
    pub capabilities: Vec<Capability>,
    /// 逐能力统计，便于报告直接引用
    pub counts: CapabilityCounts,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CapabilityCounts {
    pub total: usize,
    pub verified: usize,
    pub observed: usize,
    pub inferred: usize,
    pub unknown: usize,
    pub unavailable: usize,
    pub conflicted: usize,
}

impl JvmCapabilityProfile {
    pub fn new(
        jvm_instance_id: String,
        pid: u32,
        scenario: &'static str,
        capabilities: Vec<Capability>,
    ) -> Self {
        let mut counts = CapabilityCounts {
            total: capabilities.len(),
            ..Default::default()
        };
        for cap in &capabilities {
            match cap.state {
                CapabilityState::Verified => counts.verified += 1,
                CapabilityState::Observed => counts.observed += 1,
                CapabilityState::Inferred | CapabilityState::UserProvided => counts.inferred += 1,
                CapabilityState::Unknown => counts.unknown += 1,
                CapabilityState::Unavailable => counts.unavailable += 1,
                CapabilityState::Conflicted => counts.conflicted += 1,
            }
        }
        Self {
            jvm_instance_id,
            pid,
            scenario,
            capabilities,
            counts,
        }
    }
}

/// 把外部命令的输出压成一行证据摘要，避免把整段 stdout 灌进 JSON。
pub fn excerpt(text: &str, max: usize) -> String {
    let flat = text.replace('\n', " ⏎ ");
    let flat = flat.trim();
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let head: String = flat.chars().take(max).collect();
    format!("{head}…(截断，原长 {} 字符)", flat.chars().count())
}
