//! JVM 实例对象（JPA-02-002 §7、§16、§17）。
//!
//! JVMInstance 是平台的核心运行主体：§7.1 定义为「一次独立的 JVM 启动和运行生命周期」。
//! 两条硬约束直接决定本模块的形态：
//!
//! - **§7.5 身份唯一性**：禁止用 PID 作 `jvmInstanceId`，必须 UUIDv7 且每次生命周期独立分配；
//! - **§7.6 重启约束**：正常退出后重启、崩溃后重启、容器重启、进程身份变化四种情况
//!   **必须**创建新实例——[`JvmInstance::must_register_new_instance`] 把这条规定变成可断言的判据。
//!
//! §7.3 另外规定 `UNREACHABLE` 不代表终止：连接失败与进程退出必须分开表达，
//! 因此 [`JvmStatus`] 里两者是不同取值，且 [`JvmStatus::is_terminated`] 只对 `Terminated` 为真。

use serde::{Deserialize, Serialize};

use crate::capability::CapabilityProfile;
use crate::environment::IdentityConflict;
use crate::ids::{ApplicationId, DeploymentId, DeploymentUnitId, HostId, ProcessId};
use crate::kernel::{JvmInstanceId, QualityState, Timestamp, VersionInfo};
use crate::process::ProcessIdentity;
use crate::schema_version;

/// JVM 实例状态（JPA-02-002 §7.3 七类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JvmStatus {
    /// 已发现，尚未取得运行细节
    Discovered,
    /// 启动中
    Starting,
    /// 运行中
    Running,
    /// 正在停止
    Stopping,
    /// 已终止
    Terminated,
    /// 不可达：连接失败但**不能**据此认定进程已退出（§7.3、§17.4）
    Unreachable,
    /// 未知（未探测，区别于 `UNREACHABLE`＝探了但连不上）
    #[default]
    #[serde(other)]
    Unknown,
}

impl JvmStatus {
    /// 全部取值（§7.3 七类）。
    pub const ALL: [JvmStatus; 7] = [
        JvmStatus::Unknown,
        JvmStatus::Discovered,
        JvmStatus::Starting,
        JvmStatus::Running,
        JvmStatus::Stopping,
        JvmStatus::Terminated,
        JvmStatus::Unreachable,
    ];

    /// 是否已确定终止（只有 `TERMINATED` 为真——§7.3 明令 UNREACHABLE 不得当成终止）。
    pub const fn is_terminated(self) -> bool {
        matches!(self, JvmStatus::Terminated)
    }

    /// 是否仍可能产生新数据（用于采集层决定是否继续轮询）。
    pub const fn may_produce_data(self) -> bool {
        matches!(
            self,
            JvmStatus::Starting | JvmStatus::Running | JvmStatus::Stopping
        )
    }

    /// 是否处于「需要人工介入」的中间态：失联既非运行也非退出。
    pub const fn needs_attention(self) -> bool {
        matches!(self, JvmStatus::Unreachable)
    }
}

/// JVM 生命周期事件类型（JPA-02-002 §17.2 八类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LifecycleEventType {
    /// 实例被发现
    Discovered,
    /// JVM 启动
    Started,
    /// 应用就绪（可对外服务）
    Ready,
    /// 失联
    Unreachable,
    /// 从失联恢复
    Recovered,
    /// 正常关闭
    Shutdown,
    /// 崩溃退出
    Crashed,
    /// 重启（产生新实例）
    Restarted,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl LifecycleEventType {
    /// 全部取值（§17.2 八类 + `Unknown`，共 9）。
    pub const ALL: [LifecycleEventType; 9] = [
        LifecycleEventType::Unknown,
        LifecycleEventType::Discovered,
        LifecycleEventType::Started,
        LifecycleEventType::Ready,
        LifecycleEventType::Unreachable,
        LifecycleEventType::Recovered,
        LifecycleEventType::Shutdown,
        LifecycleEventType::Crashed,
        LifecycleEventType::Restarted,
    ];

    /// 该事件是否意味着「一个生命周期结束」（结束事件必然对应新实例的诞生）。
    pub const fn ends_lifecycle(self) -> bool {
        matches!(
            self,
            LifecycleEventType::Shutdown
                | LifecycleEventType::Crashed
                | LifecycleEventType::Restarted
        )
    }
}

/// 一条生命周期记录（JPA-02-002 §17.3）。
///
/// §17.4：不能把失联直接认定为崩溃——只有存在退出状态、进程消失或系统事件等
/// 充分证据时才能给出退出原因，因此 [`LifecycleEvent::reason`] 与
/// [`LifecycleEvent::evidence_quality`] 成对出现：证据等级为 `Inferred` 以下时，
/// 上层不得把原因当成事实陈述。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LifecycleEvent {
    /// 生命周期记录标识（§17.3 `lifecycleId`；沿用关系层 ID 语义，此处用字符串便于跨库引用）
    pub id: String,
    /// 目标 JVM
    pub jvm_instance_id: JvmInstanceId,
    /// 事件类型
    pub event_type: LifecycleEventType,
    /// 事件发生时间（来源侧）
    pub occurred_at: Timestamp,
    /// 平台观测时间（§12.6 四时间分离的最小体现）
    pub observed_at: Option<Timestamp>,
    /// 事件来源等级
    pub source: QualityState,
    /// 原因说明；失联时不得填「崩溃」
    pub reason: Option<String>,
    /// 原因的证据等级
    pub evidence_quality: QualityState,
}

impl LifecycleEvent {
    /// 新建一条生命周期事件。
    pub fn new(
        id: impl Into<String>,
        jvm_instance_id: JvmInstanceId,
        event_type: LifecycleEventType,
        occurred_at: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            jvm_instance_id,
            event_type,
            occurred_at,
            observed_at: None,
            source: QualityState::Unknown,
            reason: None,
            evidence_quality: QualityState::Unknown,
        }
    }

    /// 该事件的退出原因是否具备直接证据（§17.4 硬约束的判据）。
    pub fn cause_is_directly_evidenced(&self) -> bool {
        self.event_type.ends_lifecycle()
            && self.reason.is_some()
            && self.evidence_quality.is_direct_evidence()
    }
}

/// JVM 实例（JPA-02-002 §7.2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JvmInstance {
    /// 平台实例标识（UUIDv7，§7.5 禁止用 PID）
    pub id: JvmInstanceId,
    /// 所属应用（尚未确认时为 `None`，§18.2「不得伪造关联实体」）
    pub application_id: Option<ApplicationId>,
    /// 所属部署
    pub deployment_id: Option<DeploymentId>,
    /// 所属部署单元
    pub deployment_unit_id: Option<DeploymentUnitId>,
    /// 关联操作系统进程
    pub process_id: Option<ProcessId>,
    /// 运行时身份四元组（§7.2 `runtimeIdentityId` 的落地形态，ADR-003 D1）
    pub identity: Option<ProcessIdentity>,
    /// 所属主机（身份投影，便于按主机过滤）
    pub host_id: Option<HostId>,
    /// JVM 启动时间
    pub startup_time: Option<Timestamp>,
    /// JVM 退出时间
    pub shutdown_time: Option<Timestamp>,
    /// 首次观测时间
    pub observed_first_at: Option<Timestamp>,
    /// 最后观测时间
    pub observed_last_at: Option<Timestamp>,
    /// 状态
    pub status: JvmStatus,
    /// 运行时版本（`java.runtime.version` 原文）
    pub runtime_version: Option<String>,
    /// 实例名称（展示用，不作身份）
    pub instance_name: Option<String>,
    /// 身份来源等级（§7.2 `source`）
    pub source: QualityState,
    /// 能力档案（§13.4：能力必须基于实际版本与运行配置判断）
    pub capabilities: CapabilityProfile,
    /// 未解决的身份冲突（§16.4：存在时不得自动合并数据）
    pub identity_conflicts: Vec<IdentityConflict>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl JvmInstance {
    /// 以新分配的身份创建实例骨架（其余关联由发现/采集流程补齐）。
    pub fn new(id: JvmInstanceId) -> Self {
        Self {
            id,
            application_id: None,
            deployment_id: None,
            deployment_unit_id: None,
            process_id: None,
            identity: None,
            host_id: None,
            startup_time: None,
            shutdown_time: None,
            observed_first_at: None,
            observed_last_at: None,
            status: JvmStatus::Discovered,
            runtime_version: None,
            instance_name: None,
            source: QualityState::Unknown,
            capabilities: CapabilityProfile::default(),
            identity_conflicts: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// §7.6 重启约束：给定「上一次观测到的身份」，判断本次观测是否必须登记为新实例。
    ///
    /// 返回 `true` 的两种情形：身份可判定地不同（含 PID 复用），或身份可判定地相同但
    /// 上一次实例已进入终止态（重启）。返回 `false` 只表示「没有必须新建的证据」，
    /// 不等于「一定是同一个」——不可判定时由调用方记为 `INDETERMINATE`。
    pub fn must_register_new_instance(previous: Option<&Self>, observed: &ProcessIdentity) -> bool {
        let Some(previous) = previous else {
            return true;
        };
        match &previous.identity {
            None => true,
            Some(recorded) => match recorded.is_same_process_as(observed) {
                Some(false) => true,
                Some(true) => previous.status.is_terminated(),
                // 不可判定：不强制新建，交给上层按 §16.4 建冲突记录
                None => false,
            },
        }
    }

    /// 是否存在未裁决的身份冲突（§16.4）。
    pub fn has_unresolved_identity_conflict(&self) -> bool {
        self.identity_conflicts.iter().any(|c| !c.may_merge())
    }

    /// 观测窗口是否自洽（首次观测晚于最后观测属于输入错误）。
    pub fn observation_window_is_valid(&self) -> bool {
        match (&self.observed_first_at, &self.observed_last_at) {
            (Some(first), Some(last)) => !matches!(
                first.compare(last, None).ordering(),
                Some(core::cmp::Ordering::Greater)
            ),
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::HostId;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn identity(pid: u32, started: i64) -> ProcessIdentity {
        ProcessIdentity {
            host_id: HostId::new(),
            pid,
            process_start_time: ts(started),
            pid_namespace: None,
        }
    }

    #[test]
    fn jvm_status_has_seven_values() {
        assert_eq!(JvmStatus::ALL.len(), 7);
    }

    #[test]
    fn unreachable_is_not_terminated() {
        // §7.3：平台必须区分连接失败与进程退出
        assert!(JvmStatus::Unreachable.needs_attention());
        assert!(!JvmStatus::Unreachable.is_terminated());
        assert!(!JvmStatus::Unreachable.may_produce_data());
        assert!(JvmStatus::Running.may_produce_data());
    }

    #[test]
    fn lifecycle_events_are_nine() {
        assert_eq!(LifecycleEventType::ALL.len(), 9);
        assert!(LifecycleEventType::Crashed.ends_lifecycle());
        assert!(!LifecycleEventType::Unreachable.ends_lifecycle());
    }

    #[test]
    fn crash_without_evidence_is_not_a_facts_cause() {
        // §17.4：失联不得当成崩溃
        let mut event = LifecycleEvent::new(
            "lc-1",
            JvmInstanceId::new(),
            LifecycleEventType::Crashed,
            ts(1),
        );
        event.reason = Some("JVM 失联".into());
        event.evidence_quality = QualityState::Inferred;
        assert!(!event.cause_is_directly_evidenced());
        event.evidence_quality = QualityState::Observed;
        assert!(event.cause_is_directly_evidenced());
    }

    #[test]
    fn pid_reuse_forces_new_instance() {
        // §7.6 第 4 条：进程身份被确认发生变化 ⇒ 必须新建
        let host = HostId::new();
        let first = ProcessIdentity {
            host_id: host,
            pid: 900,
            process_start_time: ts(1_700_000_000_000),
            pid_namespace: None,
        };
        let second = ProcessIdentity {
            host_id: host,
            pid: 900,
            process_start_time: ts(1_700_000_600_000),
            pid_namespace: None,
        };
        let previous = JvmInstance {
            identity: Some(first),
            status: JvmStatus::Terminated,
            ..JvmInstance::new(JvmInstanceId::new())
        };
        assert!(JvmInstance::must_register_new_instance(
            Some(&previous),
            &second
        ));
    }

    #[test]
    fn same_alive_identity_does_not_force_new_instance() {
        let same = identity(901, 1_700_000_000_000);
        let previous = JvmInstance {
            identity: Some(ProcessIdentity {
                host_id: same.host_id,
                pid: same.pid,
                process_start_time: ts(1_700_000_000_000),
                pid_namespace: None,
            }),
            status: JvmStatus::Running,
            ..JvmInstance::new(JvmInstanceId::new())
        };
        assert!(!JvmInstance::must_register_new_instance(
            Some(&previous),
            &same
        ));
    }

    #[test]
    fn restart_of_same_pid_still_creates_new_instance() {
        // §7.6 第 1/2 条：同一进程身份但上一实例已终止（重启后 PID 未变）也要新建
        let reused = identity(902, 1_700_000_000_000);
        let previous = JvmInstance {
            identity: Some(ProcessIdentity {
                host_id: reused.host_id,
                pid: reused.pid,
                process_start_time: ts(1_700_000_000_000),
                pid_namespace: None,
            }),
            status: JvmStatus::Terminated,
            ..JvmInstance::new(JvmInstanceId::new())
        };
        assert!(JvmInstance::must_register_new_instance(
            Some(&previous),
            &reused
        ));
    }

    #[test]
    fn missing_previous_identity_forces_new_instance() {
        assert!(JvmInstance::must_register_new_instance(
            None,
            &identity(903, 1)
        ));
    }

    #[test]
    fn unresolved_conflict_blocks_merge() {
        let mut instance = JvmInstance::new(JvmInstanceId::new());
        assert!(!instance.has_unresolved_identity_conflict());
        instance.identity_conflicts.push(IdentityConflict {
            jvm_instance_id: instance.id,
            candidates: Vec::new(),
            detected_at: ts(1),
            resolved: false,
        });
        assert!(instance.has_unresolved_identity_conflict());
    }

    #[test]
    fn observation_window_must_be_ordered() {
        let mut instance = JvmInstance::new(JvmInstanceId::new());
        assert!(instance.observation_window_is_valid());
        instance.observed_first_at = Some(ts(20));
        instance.observed_last_at = Some(ts(10));
        assert!(!instance.observation_window_is_valid());
    }
}
