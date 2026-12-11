//! 操作系统进程对象（JPA-02-002 §5.1 Process、§7.5/§7.6）。
//!
//! JPA-02-002 §7.5 明令**禁止以 PID 作身份**：PID 可被内核复用、跨 PID namespace 不唯一、
//! 进程退出后语义丢失。因此本模块把「身份」与「观测属性」拆开：
//!
//! - [`ProcessIdentity`] 是 ADR-003 固定的四元组 `(host_id, pid, process_start_time, pid_namespace)`，
//!   用于判定「两次观测是不是同一个进程」。
//! - [`Process`] 携带 PID 等易变观测值，其主键 [`ProcessId`] 由 JPA 侧分配且稳定。
//!
//! §7.6 要求验证「PID 复用不导致身份复用」——本模块以 [`ProcessIdentity::is_same_process_as`]
//! 给出可测试的判据：四元组任一分量不同即判为不同进程；启动时刻按 ADR-003 的
//! 三态比较结论（`Indeterminate` 时**不得**判定为同一进程，也不得判定为不同进程，
//! 由调用方记为身份不确定）。

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::ids::{ContainerId, HostId, ProcessId};
use crate::kernel::{QualityState, Timestamp, VersionInfo};
use crate::schema_version;

/// PID namespace 标识（`/proc/self/ns/pid` 的 inode 号）。
///
/// inode 0 不是合法值，故构造拒绝 0——避免「读不到」被伪装成「namespace 0」
/// （JPA-02-012 §24.10 第 6 条：不允许将未知值默认转换成零）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PidNamespace(u64);

impl PidNamespace {
    /// 由 inode 号构造；`0` 视为非法输入返回 `None`。
    pub const fn new(inode: u64) -> Option<Self> {
        if inode == 0 {
            None
        } else {
            Some(Self(inode))
        }
    }

    /// 原始 inode 号，用于落库与诊断输出。
    pub const fn inode(self) -> u64 {
        self.0
    }

    /// 宿主 namespace 的约定 inode（Linux 下恒为第一级 namespace 的 inode，值本身是观测结果）。
    pub const fn is_host_like(self) -> bool {
        // 领域层不猜测「哪一个 inode 是宿主」——POC-02 已确认该值需实测取得。
        // 此方法保留为占位判假的唯一入口，避免上层用 `== 1` 之类的硬编码。
        false
    }
}

/// 进程身份四元组（ADR-003 D1）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessIdentity {
    /// 主机身份
    pub host_id: HostId,
    /// 观测到的 PID（**只是身份分量之一**，不可单独作身份）
    pub pid: u32,
    /// 进程启动时刻（ADR-003 要求高精度来源：`/proc/<pid>` 创建时间或 `kinfo_proc`）
    pub process_start_time: Timestamp,
    /// PID namespace；读不到时为 `None`（表示**不确定**，不是「无 namespace」）
    pub pid_namespace: Option<PidNamespace>,
}

impl ProcessIdentity {
    /// 构造一个身份。PID 为 0 时不接受（PID 0 在 POSIX 上不是进程）。
    pub fn new(
        host_id: HostId,
        pid: u32,
        process_start_time: Timestamp,
        pid_namespace: Option<PidNamespace>,
    ) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        Some(Self {
            host_id,
            pid,
            process_start_time,
            pid_namespace,
        })
    }

    /// 两个身份的 PID 分量是否相同（用于识别「PID 复用」这一现象本身）。
    pub fn shares_pid(&self, other: &Self) -> bool {
        self.host_id == other.host_id && self.pid == other.pid
    }

    /// 启动时刻分量的可判定先后（`None` = 不确定性重叠或缺少语义，ADR-003 D2）。
    fn start_time_order(&self, other: &Self) -> Option<Ordering> {
        self.process_start_time
            .compare(&other.process_start_time, None)
            .ordering()
    }

    /// PID 复用检测：同主机同 PID 但启动时刻可判定地不同。
    ///
    /// 这不是启发式判断，而是 ADR-003 身份定义的直接推论——
    /// `(pid, start_time)` 中 pid 相同而 start_time 可判定地不同 ⇒ 两个进程。
    /// 启动时刻**不可判定**时返回 `false`：宁可漏报复用，也不把两个实例静默合并。
    pub fn is_pid_reuse(&self, other: &Self) -> bool {
        self.shares_pid(other)
            && !matches!(self.start_time_order(other), None | Some(Ordering::Equal))
    }

    /// 判定是否同一进程。返回 `None` 表示**不确定**（启动时刻不可比较或 namespace 未知）。
    pub fn is_same_process_as(&self, other: &Self) -> Option<bool> {
        // ADR-003：四元组逐项相等就是同一身份，无需也不应再走时间比较——
        // §5.4 的不确定性半径会把「完全相同的两个观测值」判成不可确定，
        // 那是「先后不可判」而非「身份不可判」，混用会把同一进程误报成不确定。
        if self == other {
            return Some(true);
        }
        if self.host_id != other.host_id {
            return Some(false);
        }
        if self.pid != other.pid {
            return Some(false);
        }
        // namespace 未知时不能凭 PID 断言同一：跨 namespace 的同值 PID 属不同进程。
        if self.pid_namespace != other.pid_namespace {
            if self.pid_namespace.is_none() || other.pid_namespace.is_none() {
                return None;
            }
            return Some(false);
        }
        match self.start_time_order(other) {
            Some(Ordering::Equal) => Some(true),
            Some(_) => Some(false),
            None => None,
        }
    }

    /// 三态判定结果的可读标签（用于 CLI 与身份冲突记录）。
    pub fn same_process_label(&self, other: &Self) -> &'static str {
        match self.is_same_process_as(other) {
            Some(true) => "SAME",
            Some(false) => "DIFFERENT",
            None => "INDETERMINATE",
        }
    }
}

/// 进程生命周期状态（观测值，非身份）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProcessState {
    /// 正在运行
    Running,
    /// 可中断睡眠
    Sleeping,
    /// 不可中断睡眠（常见于 I/O 等待，本身是诊断线索）
    DiskSleep,
    /// 停止（SIGSTOP / 调试挂起）
    Stopped,
    /// 僵尸（已退出但未被回收）
    Zombie,
    /// 已终止且回收
    Terminated,
    /// 状态未知（未探测或探测失败），区别于 `Terminated`
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProcessState {
    /// 全部取值。
    pub const ALL: [ProcessState; 7] = [
        ProcessState::Unknown,
        ProcessState::Running,
        ProcessState::Sleeping,
        ProcessState::DiskSleep,
        ProcessState::Stopped,
        ProcessState::Zombie,
        ProcessState::Terminated,
    ];

    /// 是否已不可能再产生新数据（用于采集层判定目标是否失效）。
    pub const fn is_gone(self) -> bool {
        matches!(self, ProcessState::Zombie | ProcessState::Terminated)
    }
}

/// 操作系统进程对象（JPA-02-002 §5.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Process {
    /// JPA 侧稳定身份
    pub id: ProcessId,
    /// 身份四元组
    pub identity: ProcessIdentity,
    /// 当前状态
    pub state: ProcessState,
    /// 命令行（可能因权限不可读）
    pub command_line: Option<String>,
    /// 可执行文件路径
    pub executable: Option<String>,
    /// 工作目录
    pub working_directory: Option<String>,
    /// 属主用户标识；不落原始用户名以外的个人信息
    pub owner: Option<String>,
    /// 所属容器（JPA 侧容器身份）
    pub container: Option<ContainerId>,
    /// 父进程 PID（仅用于展示与进程树，不作身份）
    pub parent_pid: Option<u32>,
    /// 状态结论的可信度来源等级（ADR-003 D3 同源纪律）
    pub quality: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Process {
    /// 以身份与状态新建进程对象，其余属性由后续采集步骤填充。
    pub fn new(id: ProcessId, identity: ProcessIdentity, state: ProcessState) -> Self {
        Self {
            id,
            identity,
            state,
            command_line: None,
            executable: None,
            working_directory: None,
            owner: None,
            container: None,
            parent_pid: None,
            quality: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 所属主机（便捷投影，避免上层反复解构身份）。
    pub fn host_id(&self) -> HostId {
        self.identity.host_id
    }

    /// PID（便捷投影）。
    pub fn pid(&self) -> u32 {
        self.identity.pid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn identity(pid: u32, start: i64, ns: Option<u64>) -> ProcessIdentity {
        ProcessIdentity::new(
            HostId::new(),
            pid,
            ts(start),
            ns.and_then(PidNamespace::new),
        )
        .expect("PID 非零")
    }

    #[test]
    fn pid_zero_is_rejected_as_identity() {
        assert!(ProcessIdentity::new(HostId::new(), 0, ts(1), None).is_none());
    }

    #[test]
    fn pid_namespace_zero_is_not_a_valid_inode() {
        assert!(PidNamespace::new(0).is_none());
        assert_eq!(
            PidNamespace::new(4026531836).map(PidNamespace::inode),
            Some(4026531836)
        );
    }

    #[test]
    fn pid_reuse_without_identity_confusion() {
        // JPA-02-002 §7.6：同 PID 不同启动时刻必须是两个进程。
        let host = HostId::new();
        let a = ProcessIdentity {
            host_id: host,
            pid: 1234,
            process_start_time: ts(1_700_000_000_000),
            pid_namespace: None,
        };
        let b = ProcessIdentity {
            host_id: host,
            pid: 1234,
            process_start_time: ts(1_700_000_900_000),
            pid_namespace: None,
        };
        assert!(a.shares_pid(&b));
        assert!(a.is_pid_reuse(&b));
        assert_eq!(a.is_same_process_as(&b), Some(false));
    }

    #[test]
    fn identical_tuple_is_same_process() {
        let start = ts(1_700_000_000_000);
        let a = ProcessIdentity {
            host_id: HostId::new(),
            pid: 1,
            process_start_time: start.clone(),
            pid_namespace: PidNamespace::new(777),
        };
        let b = ProcessIdentity {
            host_id: a.host_id,
            pid: 1,
            process_start_time: start,
            pid_namespace: a.pid_namespace,
        };
        assert_eq!(a.is_same_process_as(&b), Some(true));
    }

    #[test]
    fn different_host_never_same_process() {
        let start = ts(1_700_000_000_000);
        let a = identity(42, 1_700_000_000_000, None);
        let b = ProcessIdentity {
            host_id: HostId::new(),
            pid: 42,
            process_start_time: start,
            pid_namespace: None,
        };
        assert_eq!(a.is_same_process_as(&b), Some(false));
    }

    #[test]
    fn process_state_cardinality_is_seven() {
        assert_eq!(ProcessState::ALL.len(), 7);
        assert!(ProcessState::Zombie.is_gone() && ProcessState::Terminated.is_gone());
        assert!(!ProcessState::DiskSleep.is_gone());
    }

    #[test]
    fn unknown_state_deserializes_from_unrecognized_tag() {
        // §24.10 第 7 条：枚举必须支持未知/扩展值。
        let future: ProcessState = serde_json::from_str("\"TRACED_STOPPED\"").unwrap();
        assert_eq!(future, ProcessState::Unknown);
    }

    #[test]
    fn indeterminate_start_time_never_claims_same_process() {
        // ADR-003 D2：不确定性重叠时必须返回「不确定」，两侧结论都不得断言。
        let host = HostId::new();
        let a = ProcessIdentity {
            host_id: host,
            pid: 4321,
            process_start_time: ts(1_700_000_000_000),
            pid_namespace: PidNamespace::new(99),
        };
        // 相差 1 ms < 合计 2 ms 不确定性半径 → 区间重叠，先后不可判定
        let b = ProcessIdentity {
            host_id: host,
            pid: 4321,
            process_start_time: ts(1_700_000_000_001)
                .with_uncertainty(crate::kernel::Duration::from_nanos(1_000_000)),
            pid_namespace: a.pid_namespace,
        };
        assert_eq!(a.is_same_process_as(&b), None);
        assert_eq!(a.same_process_label(&b), "INDETERMINATE");
        assert!(!a.is_pid_reuse(&b));
    }

    #[test]
    fn unknown_namespace_blocks_cross_namespace_claim() {
        let base = identity(7, 1_700_000_000_000, Some(100));
        let unknown = ProcessIdentity {
            host_id: base.host_id,
            pid: base.pid,
            process_start_time: base.process_start_time.clone(),
            pid_namespace: None,
        };
        assert_eq!(base.is_same_process_as(&unknown), None);
    }

    #[test]
    fn identity_roundtrips_through_json() {
        let value = identity(8, 1_700_000_000_000, Some(4_026_531_836));
        let json = serde_json::to_string(&value).unwrap();
        let back: ProcessIdentity = serde_json::from_str(&json).unwrap();
        assert_eq!(value, back);
    }
}
