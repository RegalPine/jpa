//! 运行环境与身份对象（JPA-02-002 §9~§16）。
//!
//! 覆盖 WP-P2-001 十二类 Identity Objects 中的环境族：
//! [`Host`]、[`Container`]、[`RuntimeEnvironment`]、[`JdkDistribution`]、
//! [`JvmImplementation`]、[`RuntimeConfiguration`]、[`EnvironmentSnapshot`]，
//! 以及 §16 的 [`RuntimeIdentity`]（外部身份映射）与 [`IdentityConflict`]。
//!
//! 本模块只建模，不做探测：探测结论由采集层（P3）写入 [`crate::capability`] 的
//! `ProbeValue`，环境指纹（§11.4）在此只保存**已算出的摘要**而不实现摘要算法——
//! 指纹算法属于分析侧，放在领域层会违反 JPA-09-002 §4.3 的硬约束。

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::capability::CapabilityProfile;
use crate::ids::{
    ContainerId, EnvironmentSnapshotId, HostId, JdkDistributionId, JvmImplementationId,
    RuntimeConfigurationId, RuntimeEnvironmentId,
};
use crate::kernel::{Confidence, QualityState, Timestamp, VersionInfo};
use crate::schema_version;

/// 操作系统类型（JPA-02-002 §9.2 osFamily）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OsFamily {
    /// Linux
    Linux,
    /// macOS / Darwin
    MacOS,
    /// Windows
    Windows,
    /// 其他类 Unix（*BSD、Solaris/illumos、AIX）
    UnixOther,
    /// Android（JVM 宿主有特殊权限模型）
    Android,
    /// 未识别（区别于「识别为其他系统」）
    #[default]
    #[serde(other)]
    Unknown,
}

impl OsFamily {
    /// 全部取值（含 `Unknown`，共 6）。
    pub const ALL: [OsFamily; 6] = [
        OsFamily::Unknown,
        OsFamily::Linux,
        OsFamily::MacOS,
        OsFamily::Windows,
        OsFamily::UnixOther,
        OsFamily::Android,
    ];

    /// 是否具备 `/proc` 语义（JPA-02-002 §8.3 提到 Linux 用 `/proc` 辅助识别）。
    ///
    /// 这是本征属性而非启发式：`/proc` 只在 Linux 内核存在，macOS 的 `/proc` 不存在。
    pub const fn has_proc_fs(self) -> bool {
        matches!(self, OsFamily::Linux | OsFamily::Android)
    }
}

/// 主机对象（JPA-02-002 §9）。
///
/// §9.3：hostname 会变、machine-id 可因镜像克隆重复，因此主机身份 [`HostId`] 由平台分配，
/// 两个观测值只作为属性并各自带来源状态（[`Host::identity_quality`]）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Host {
    /// 平台主机标识
    pub id: HostId,
    /// 主机名（观测值，可空：反向 DNS 失败时不得伪造）
    pub hostname: Option<String>,
    /// `/etc/machine-id` 等机器标识（观测值）
    pub machine_id: Option<String>,
    /// 操作系统类型
    pub os_family: OsFamily,
    /// 操作系统名称
    pub os_name: Option<String>,
    /// 操作系统版本
    pub os_version: Option<String>,
    /// 内核版本（Linux `uname -r` / macOS `sw_vers`）
    pub kernel_version: Option<String>,
    /// CPU 架构（`aarch64`、`x86_64`）
    pub architecture: Option<String>,
    /// CPU 型号
    pub cpu_model: Option<String>,
    /// 逻辑 CPU 数量（未观测为 `None`，§24.10 第 6 条：不得默认成 0）
    pub logical_cpu_count: Option<u32>,
    /// 物理内存容量（字节）
    pub memory_capacity_bytes: Option<u64>,
    /// IANA 时区名（`Asia/Shanghai`）；与时区偏移分离
    pub timezone: Option<String>,
    /// 系统启动时间（用于判定主机是否重启过，影响单调时钟基准）
    pub boot_time: Option<Timestamp>,
    /// 主机身份结论的来源等级
    pub identity_quality: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Host {
    /// 以最小身份信息新建主机。
    pub fn new(id: HostId, os_family: OsFamily) -> Self {
        Self {
            id,
            hostname: None,
            machine_id: None,
            os_family,
            os_name: None,
            os_version: None,
            kernel_version: None,
            architecture: None,
            cpu_model: None,
            logical_cpu_count: None,
            memory_capacity_bytes: None,
            timezone: None,
            boot_time: None,
            identity_quality: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 主机是否已重启：观测到的启动时刻**可判定地**晚于记录值。
    ///
    /// 用 kernel 三态比较，不可判定时返回 `false`（既不谎报重启，也不断言「未重启」——
    /// 该保守方向的选择理由见 JPA-02-002 §9.3 与 ADR-003 D2）。
    pub fn rebooted_after(&self, observed_boot_time: &Timestamp) -> bool {
        match &self.boot_time {
            Some(recorded) => matches!(
                observed_boot_time.compare(recorded, None).ordering(),
                Some(Ordering::Greater)
            ),
            None => false,
        }
    }
}

/// 容器运行时类型（JPA-02-002 §10.4）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContainerRuntime {
    /// containerd / nerdctl
    Containerd,
    /// CRI-O
    CriO,
    /// Docker Engine
    Docker,
    /// Podman
    Podman,
    /// Kubernetes（仅表示编排来源，具体运行时另记）
    Kubernetes,
    /// 其他
    Other,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

/// cgroup 版本（决定 CPU/内存限制语义，JPA-02-002 §10.5）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CgroupVersion {
    /// cgroup v1：`cpu.shares` 为相对权重
    V1,
    /// cgroup v2：`cpu.weight` 为相对权重，语义与 v1 不同
    V2,
    /// 非 Linux（不存在 cgroup 概念，区别于「Linux 但读不到」）
    NotApplicable,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

/// 容器对象（JPA-02-002 §10）。
///
/// §10.3：容器重建后必须建立**新的**容器身份，即使镜像、名称、配置完全相同——
/// 因此 `image`/`container_name` 均不参与 [`ContainerId`] 的推导。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Container {
    /// 平台容器标识
    pub id: ContainerId,
    /// 运行时给出的容器 ID（64 位十六进制等）
    pub runtime_container_id: Option<String>,
    /// 容器名称（可重复，不作身份）
    pub container_name: Option<String>,
    /// 镜像名称
    pub image: Option<String>,
    /// 镜像摘要（`sha256:` 前缀原样保留）
    pub image_digest: Option<String>,
    /// 运行时类型
    pub runtime: ContainerRuntime,
    /// Pod 标识（Kubernetes）
    pub pod_id: Option<String>,
    /// Pod 名称（与 pod_id 分离：名称可复用）
    pub pod_name: Option<String>,
    /// Kubernetes 命名空间
    pub namespace: Option<String>,
    /// 所属节点名
    pub node_name: Option<String>,
    /// CPU 配额（核数 × 1000；`None` 表示无限制或未观测，二者由 `cpu_quota_state` 区分）
    pub cpu_quota_millicores: Option<u64>,
    /// CPU 权重（v1 shares / v2 weight，量纲由 `cgroup_version` 决定）
    pub cpu_shares: Option<u64>,
    /// 内存限制（字节）
    pub memory_limit_bytes: Option<u64>,
    /// cgroup 版本
    pub cgroup_version: CgroupVersion,
    /// 所属主机
    pub host_id: Option<HostId>,
    /// 启动/结束时间
    pub started_at: Option<Timestamp>,
    /// 结束时间
    pub stopped_at: Option<Timestamp>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Container {
    /// 以平台身份新建容器记录。
    pub fn new(id: ContainerId, runtime: ContainerRuntime) -> Self {
        Self {
            id,
            runtime_container_id: None,
            container_name: None,
            image: None,
            image_digest: None,
            runtime,
            pod_id: None,
            pod_name: None,
            namespace: None,
            node_name: None,
            cpu_quota_millicores: None,
            cpu_shares: None,
            memory_limit_bytes: None,
            cgroup_version: CgroupVersion::Unknown,
            host_id: None,
            started_at: None,
            stopped_at: None,
            schema_version: schema_version(),
        }
    }

    /// 是否有资源上限（只看「是否记录了值」，不做大小比较）。
    pub fn has_resource_limit(&self) -> bool {
        self.cpu_quota_millicores.is_some() || self.memory_limit_bytes.is_some()
    }
}

/// Java 环境组成（JPA-02-002 §11.2 JavaEnvironment）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JavaEnvironment {
    /// JDK 发行版
    pub distribution: Option<JdkDistributionId>,
    /// JDK 版本（语义化多字段，见 [`JdkVersion`]）
    pub jdk_version: Option<JdkVersion>,
    /// JVM 实现
    pub implementation: Option<JvmImplementationId>,
    /// JVM 版本
    pub jvm_version: Option<String>,
}

impl JavaEnvironment {
    /// 空的 Java 环境（所有分量未知）。
    pub const fn empty() -> Self {
        Self {
            distribution: None,
            jdk_version: None,
            implementation: None,
            jvm_version: None,
        }
    }
}

/// JDK 版本的多分量表达（JPA-02-002 §12.3：不能只用 `1.8`/`17`/`21`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JdkVersion {
    /// Java 规范版本（`1.8`、`17`、`21`）
    pub specification: Option<String>,
    /// Feature 版本（`java.version` 的第一段）
    pub feature: Option<u32>,
    /// Update 版本
    pub update: Option<u32>,
    /// 构建号
    pub build: Option<u32>,
    /// 厂商自定义版本串（`release` 文件的 `JAVA_VERSION`）
    pub vendor: Option<String>,
    /// 原始字符串，保留来源写法以便复核
    pub raw: Option<String>,
}

impl JdkVersion {
    /// 是否至少识别出一个分量（全空表示「未识别」，不得当作版本 0）。
    pub fn is_known(&self) -> bool {
        self.specification.is_some()
            || self.feature.is_some()
            || self.update.is_some()
            || self.build.is_some()
            || self.vendor.is_some()
            || self.raw.is_some()
    }
}

/// JDK 发行版（JPA-02-002 §12）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JdkDistribution {
    /// 发行版标识
    pub id: JdkDistributionId,
    /// 供应商（Temurin / Corretto / Zulu …）
    pub vendor: Option<String>,
    /// 发行版名称
    pub distribution_name: Option<String>,
    /// 多分量版本
    pub version: JdkVersion,
    /// 目标架构
    pub architecture: Option<String>,
    /// `JAVA_HOME` 路径
    pub java_home: Option<String>,
    /// 信息来源等级（ADR-003 D4：多级退路允许 `UNKNOWN`）
    pub source: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl JdkDistribution {
    /// 以标识新建发行版记录。
    pub fn new(id: JdkDistributionId) -> Self {
        Self {
            id,
            vendor: None,
            distribution_name: None,
            version: JdkVersion::default(),
            architecture: None,
            java_home: None,
            source: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }
}

/// JVM 实现名称（JPA-02-002 §13.1）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JvmImplementationKind {
    /// HotSpot
    HotSpot,
    /// Eclipse OpenJ9
    OpenJ9,
    /// GraalVM Community / Enterprise
    GraalVM,
    /// Android ART（对 Java 字节码的运行时实现）
    Art,
    /// 其他实现
    Other,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl JvmImplementationKind {
    /// 全部取值（共 6）。
    pub const ALL: [JvmImplementationKind; 6] = [
        JvmImplementationKind::Unknown,
        JvmImplementationKind::HotSpot,
        JvmImplementationKind::OpenJ9,
        JvmImplementationKind::GraalVM,
        JvmImplementationKind::Art,
        JvmImplementationKind::Other,
    ];
}

/// JVM 实现（JPA-02-002 §13）。
///
/// §13.4：能力支持情况必须基于实际版本和运行配置判断——因此这里挂 [`CapabilityProfile`]
/// 而不是布尔字段，`supported_features` 只是文字说明，判定证据在能力档案里。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JvmImplementation {
    /// 实现标识
    pub id: JvmImplementationId,
    /// 实现类型
    pub kind: JvmImplementationKind,
    /// 实现名称（原文）
    pub implementation_name: Option<String>,
    /// 供应商
    pub vendor: Option<String>,
    /// JVM 版本
    pub version: Option<String>,
    /// 构建信息
    pub build: Option<String>,
    /// 运行架构
    pub architecture: Option<String>,
    /// 支持特性的文字清单（非判定依据）
    pub supported_features: Vec<String>,
    /// 能力档案（判定依据，ADR-003 D3）
    pub capabilities: CapabilityProfile,
    /// 信息来源等级
    pub source: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl JvmImplementation {
    /// 以实现类型新建。
    pub fn new(id: JvmImplementationId, kind: JvmImplementationKind) -> Self {
        Self {
            id,
            kind,
            implementation_name: None,
            vendor: None,
            version: None,
            build: None,
            architecture: None,
            supported_features: Vec::new(),
            capabilities: CapabilityProfile::default(),
            source: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }
}

/// 运行配置分类（JPA-02-002 §14.2 十类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConfigurationCategory {
    /// 堆配置（-Xms/-Xmx）
    Heap,
    /// GC 配置
    Gc,
    /// JIT 配置
    Jit,
    /// 线程配置
    Thread,
    /// 类加载配置
    ClassLoading,
    /// JFR 配置
    Jfr,
    /// 诊断配置
    Diagnostic,
    /// 系统属性（-D）
    SystemProperty,
    /// 环境变量
    EnvironmentVariable,
    /// Native 内存相关
    Native,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl ConfigurationCategory {
    /// 全部取值（§14.2 十类 + `Unknown`，共 11）。
    pub const ALL: [ConfigurationCategory; 11] = [
        ConfigurationCategory::Unknown,
        ConfigurationCategory::Heap,
        ConfigurationCategory::Gc,
        ConfigurationCategory::Jit,
        ConfigurationCategory::Thread,
        ConfigurationCategory::ClassLoading,
        ConfigurationCategory::Jfr,
        ConfigurationCategory::Diagnostic,
        ConfigurationCategory::SystemProperty,
        ConfigurationCategory::EnvironmentVariable,
        ConfigurationCategory::Native,
    ];
}

/// 单条配置项。
///
/// §14.4：可能含敏感信息的配置必须脱敏——脱敏在此建模为**显式标记**而非静默改写，
/// 使得「值被抹掉」与「值为空」可区分，也便于审计追溯哪个键触发了脱敏。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationItem {
    /// 分类
    pub category: ConfigurationCategory,
    /// 键（如 `-Xmx`、`java.io.tmpdir`、`JAVA_OPTS`）
    pub key: String,
    /// 值；被脱敏时为 `None`
    pub value: Option<String>,
    /// 该值是否因 §14.4 被脱敏
    pub redacted: bool,
    /// 值的来源等级（启动命令行 / `VM.flags` / 环境变量推断）
    pub source: QualityState,
}

impl ConfigurationItem {
    /// 构造一条已脱敏的配置项（保留键、丢弃值）。
    pub fn redacted(category: ConfigurationCategory, key: impl Into<String>) -> Self {
        Self {
            category,
            key: key.into(),
            value: None,
            redacted: true,
            source: QualityState::Observed,
        }
    }
}

/// 运行配置完整性（JPA-02-002 §14.3 `completeness`）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConfigurationCompleteness {
    /// 完整：能枚举全部 flag（如 `VM.flags -all`）
    Complete,
    /// 部分：仅拿到启动命令行，隐藏 flag 缺失
    Partial,
    /// 仅子集：只拿到关注类别
    Subset,
    /// 不可得
    Unavailable,
    /// 未知
    #[default]
    #[serde(other)]
    Unknown,
}

/// 运行配置（JPA-02-002 §14）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeConfiguration {
    /// 配置标识
    pub id: RuntimeConfigurationId,
    /// 关联 JVM（JVM 实例身份沿用 kernel `JvmInstanceId`）
    pub jvm_instance_id: Option<crate::kernel::JvmInstanceId>,
    /// 配置版本（同一 JVM 生命周期内 flag 可变，故递增）
    pub configuration_version: u32,
    /// 获取时间
    pub captured_at: Option<Timestamp>,
    /// 配置项集合
    pub items: Vec<ConfigurationItem>,
    /// 完整性
    pub completeness: ConfigurationCompleteness,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl RuntimeConfiguration {
    /// 新建一份空配置。
    pub fn new(id: RuntimeConfigurationId) -> Self {
        Self {
            id,
            jvm_instance_id: None,
            configuration_version: 1,
            captured_at: None,
            items: Vec::new(),
            completeness: ConfigurationCompleteness::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 是否存在被脱敏的条目（报告层据此提示「参数不全系脱敏所致」）。
    pub fn has_redacted_items(&self) -> bool {
        self.items.iter().any(|item| item.redacted)
    }
}

/// 运行环境（JPA-02-002 §11）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeEnvironment {
    /// 环境标识
    pub id: RuntimeEnvironmentId,
    /// 所属主机
    pub host_id: Option<HostId>,
    /// 所属容器（非容器化时为 `None`）
    pub container_id: Option<ContainerId>,
    /// CPU 架构
    pub architecture: Option<String>,
    /// 时区
    pub timezone: Option<String>,
    /// 区域设置
    pub locale: Option<String>,
    /// Java 环境组成
    pub java: JavaEnvironment,
    /// 环境指纹（由采集层计算并写入；本层不实现算法，§11.4）
    pub fingerprint: Option<String>,
    /// 指纹的计算口径标识（§11.4「必须明确参与计算的属性和版本」）
    pub fingerprint_recipe: Option<String>,
    /// 指纹**不是**绝对身份（§11.4），此处显式记录其可信度
    pub fingerprint_quality: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl RuntimeEnvironment {
    /// 新建环境记录。
    pub fn new(id: RuntimeEnvironmentId) -> Self {
        Self {
            id,
            host_id: None,
            container_id: None,
            architecture: None,
            timezone: None,
            locale: None,
            java: JavaEnvironment::empty(),
            fingerprint: None,
            fingerprint_recipe: None,
            fingerprint_quality: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }
}

/// 环境快照类型（JPA-02-002 §15.4 六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SnapshotType {
    /// 启动快照
    Startup,
    /// 周期快照
    Periodic,
    /// 诊断快照
    Diagnostic,
    /// 分析前快照
    PreAnalysis,
    /// 分析后快照
    PostAnalysis,
    /// 用户导入快照
    UserImported,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl SnapshotType {
    /// 全部取值（§15.4 六类 + `Unknown`，共 7）。
    pub const ALL: [SnapshotType; 7] = [
        SnapshotType::Unknown,
        SnapshotType::Startup,
        SnapshotType::Periodic,
        SnapshotType::Diagnostic,
        SnapshotType::PreAnalysis,
        SnapshotType::PostAnalysis,
        SnapshotType::UserImported,
    ];
}

/// 环境快照（JPA-02-002 §15）。
///
/// §15.5 快照不可变性：一旦生成就不得覆盖，环境变化必须产生**新快照**。
/// 因此本类型不提供任何 `&mut self` 修改方法，字段全部由 [`EnvironmentSnapshot::new`]
/// 与构造表达式一次性给定；不可覆盖的存储侧强制在 WP-P2-008（`storage::raw`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentSnapshot {
    /// 快照标识
    pub id: EnvironmentSnapshotId,
    /// 目标 JVM
    pub jvm_instance_id: crate::kernel::JvmInstanceId,
    /// 快照时间
    pub captured_at: Timestamp,
    /// 适用时间范围起点（可选，周期快照覆盖一段窗口）
    pub range_start: Option<Timestamp>,
    /// 适用时间范围终点
    pub range_end: Option<Timestamp>,
    /// 快照类型
    pub snapshot_type: SnapshotType,
    /// 完整性
    pub completeness: ConfigurationCompleteness,
    /// 原始数据资产引用（`storage` 侧资产 ID 的字符串形式）
    pub data_asset_id: Option<String>,
    /// 关联环境
    pub environment_id: Option<RuntimeEnvironmentId>,
    /// 关联配置
    pub configuration_id: Option<RuntimeConfigurationId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl EnvironmentSnapshot {
    /// 新建快照记录（无修改入口，§15.5）。
    pub fn new(
        id: EnvironmentSnapshotId,
        jvm_instance_id: crate::kernel::JvmInstanceId,
        captured_at: Timestamp,
        snapshot_type: SnapshotType,
    ) -> Self {
        Self {
            id,
            jvm_instance_id,
            captured_at,
            range_start: None,
            range_end: None,
            snapshot_type,
            completeness: ConfigurationCompleteness::Unknown,
            data_asset_id: None,
            environment_id: None,
            configuration_id: None,
            schema_version: schema_version(),
        }
    }

    /// 时间范围是否自洽（起晚于止即为非法输入，属于构造校验而非分析）。
    pub fn has_valid_time_range(&self) -> bool {
        match (&self.range_start, &self.range_end) {
            (Some(start), Some(end)) => !matches!(
                start.compare(end, None).ordering(),
                Some(core::cmp::Ordering::Greater)
            ),
            _ => true,
        }
    }
}

/// 外部身份来源类型（JPA-02-002 §16.2）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IdentitySourceKind {
    /// 平台自身分配
    Platform,
    /// 操作系统（PID / 启动时刻）
    OperatingSystem,
    /// JVM 自报（`RuntimeMXBean` 名称）
    Jvm,
    /// 容器运行时 ID
    ContainerRuntime,
    /// Kubernetes Pod UID
    Kubernetes,
    /// 外部监控系统实例 ID
    MonitoringSystem,
    /// OpenTelemetry `service.instance.id`
    OpenTelemetry,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl IdentitySourceKind {
    /// 全部取值（§16.2 七类 + `Unknown`，共 8）。
    pub const ALL: [IdentitySourceKind; 8] = [
        IdentitySourceKind::Unknown,
        IdentitySourceKind::Platform,
        IdentitySourceKind::OperatingSystem,
        IdentitySourceKind::Jvm,
        IdentitySourceKind::ContainerRuntime,
        IdentitySourceKind::Kubernetes,
        IdentitySourceKind::MonitoringSystem,
        IdentitySourceKind::OpenTelemetry,
    ];
}

/// 外部身份映射（JPA-02-002 §16.3：必须带 namespace/来源/有效期/置信度/验证状态）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeIdentity {
    /// 来源类型
    pub source_kind: IdentitySourceKind,
    /// 命名空间（同一 `source_id` 在不同 namespace 下可复用）
    pub namespace: Option<String>,
    /// 外部标识原文
    pub source_id: String,
    /// 有效起（含）
    pub valid_from: Option<Timestamp>,
    /// 有效止（含）；`None` 表示当前仍有效
    pub valid_until: Option<Timestamp>,
    /// 映射可信度
    pub confidence: Confidence,
    /// 验证状态
    pub verification: QualityState,
}

impl RuntimeIdentity {
    /// 新建一条外部身份映射。
    pub fn new(
        source_kind: IdentitySourceKind,
        source_id: impl Into<String>,
        confidence: Confidence,
    ) -> Self {
        Self {
            source_kind,
            namespace: None,
            source_id: source_id.into(),
            valid_from: None,
            valid_until: None,
            confidence,
            verification: QualityState::Unknown,
        }
    }

    /// 在给定时刻该映射是否处于有效期内（纯区间包含，非启发式）。
    pub fn is_valid_at(&self, at: &Timestamp) -> bool {
        // §5.4 的三态在这里必须走「保守」一侧：不可判定 ≠ 有效。
        // 否则不确定性半径内的越界时刻会被当成落在有效期内（虚假精确，违 §3.6）。
        let after_start = match &self.valid_from {
            Some(start) => matches!(
                at.compare(start, None).ordering(),
                Some(Ordering::Greater) | Some(Ordering::Equal)
            ),
            None => false,
        };
        let before_end = match &self.valid_until {
            Some(end) => matches!(
                at.compare(end, None).ordering(),
                Some(Ordering::Less) | Some(Ordering::Equal)
            ),
            None => true,
        };
        after_start && before_end
    }
}

/// 身份冲突记录（JPA-02-002 §16.4：冲突未解决前不得自动合并数据）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdentityConflict {
    /// 冲突涉及的目标 JVM
    pub jvm_instance_id: crate::kernel::JvmInstanceId,
    /// 互相矛盾的身份映射（至少两条）
    pub candidates: Vec<RuntimeIdentity>,
    /// 冲突发现时间
    pub detected_at: Timestamp,
    /// 是否已裁决；未裁决时上层必须停止合并
    pub resolved: bool,
}

impl IdentityConflict {
    /// 该冲突是否允许继续合并数据（§16.4 的硬约束表达）。
    pub fn may_merge(&self) -> bool {
        self.resolved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, Confidence, RawUnit, TimeScale};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    #[test]
    fn os_family_cardinality_and_proc_fs() {
        assert_eq!(OsFamily::ALL.len(), 6);
        assert!(OsFamily::Linux.has_proc_fs());
        assert!(!OsFamily::MacOS.has_proc_fs());
        assert!(!OsFamily::Unknown.has_proc_fs());
    }

    #[test]
    fn missing_host_metrics_stay_none_not_zero() {
        // §24.10 第 6 条：未知不得转成 0
        let host = Host::new(HostId::new(), OsFamily::Unknown);
        assert_eq!(host.logical_cpu_count, None);
        assert_eq!(host.memory_capacity_bytes, None);
        assert_eq!(host.boot_time, None);
    }

    #[test]
    fn container_rebuild_never_reuses_platform_id() {
        // §10.3：镜像/名称/配置全同也必须新身份
        let a = Container {
            host_id: None,
            started_at: Some(ts(1)),
            ..Container::new(ContainerId::new(), ContainerRuntime::Containerd)
        };
        // 重建 = 新的平台容器身份（§10.3），其余属性全同
        let b = Container {
            id: ContainerId::new(),
            started_at: Some(ts(2)),
            ..a.clone()
        };
        assert_eq!(a.image, b.image);
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn jdk_version_all_empty_is_unknown() {
        assert!(!JdkVersion::default().is_known());
        let v = JdkVersion {
            feature: Some(21),
            ..JdkVersion::default()
        };
        assert!(v.is_known());
    }

    #[test]
    fn configuration_categories_are_eleven() {
        assert_eq!(ConfigurationCategory::ALL.len(), 11);
        assert_eq!(SnapshotType::ALL.len(), 7);
        assert_eq!(IdentitySourceKind::ALL.len(), 8);
        assert_eq!(JvmImplementationKind::ALL.len(), 6);
    }

    #[test]
    fn redacted_item_keeps_key_but_drops_value() {
        let item =
            ConfigurationItem::redacted(ConfigurationCategory::SystemProperty, "db.password");
        assert_eq!(item.key, "db.password");
        assert_eq!(item.value, None);
        assert!(item.redacted);
        let mut config = RuntimeConfiguration::new(RuntimeConfigurationId::new());
        config.items.push(item);
        assert!(config.has_redacted_items());
    }

    #[test]
    fn snapshot_rejects_inverted_time_range() {
        let mut snapshot = EnvironmentSnapshot::new(
            EnvironmentSnapshotId::new(),
            crate::kernel::JvmInstanceId::new(),
            ts(10),
            SnapshotType::Periodic,
        );
        snapshot.range_start = Some(ts(20));
        snapshot.range_end = Some(ts(10));
        assert!(!snapshot.has_valid_time_range());
        snapshot.range_start = Some(ts(10));
        assert!(snapshot.has_valid_time_range());
    }

    #[test]
    fn identity_validity_window_is_inclusive_and_needs_start() {
        let mut mapping = RuntimeIdentity::new(
            IdentitySourceKind::Jvm,
            "1234@host",
            Confidence::new(0.9).unwrap(),
        );
        // 没有 valid_from 时不假定一直有效
        assert!(!mapping.is_valid_at(&ts(5)));
        mapping.valid_from = Some(ts(5));
        mapping.valid_until = Some(ts(15));
        assert!(mapping.is_valid_at(&ts(5)));
        assert!(mapping.is_valid_at(&ts(15)));
        assert!(!mapping.is_valid_at(&ts(16)));
    }

    #[test]
    fn unresolved_identity_conflict_blocks_merge() {
        let conflict = IdentityConflict {
            jvm_instance_id: crate::kernel::JvmInstanceId::new(),
            candidates: vec![
                RuntimeIdentity::new(
                    IdentitySourceKind::OperatingSystem,
                    "pid=100",
                    Confidence::new(0.5).unwrap(),
                ),
                RuntimeIdentity::new(
                    IdentitySourceKind::ContainerRuntime,
                    "cid=abc",
                    Confidence::new(0.5).unwrap(),
                ),
            ],
            detected_at: ts(1),
            resolved: false,
        };
        assert!(!conflict.may_merge());
    }

    #[test]
    fn unknown_enum_tags_are_accepted() {
        assert_eq!(
            serde_json::from_str::<OsFamily>("\"HAIKU\"").unwrap(),
            OsFamily::Unknown
        );
        assert_eq!(
            serde_json::from_str::<CgroupVersion>("\"V3\"").unwrap(),
            CgroupVersion::Unknown
        );
        assert_eq!(
            serde_json::from_str::<ContainerRuntime>("\"CRI_DOCKERD\"").unwrap(),
            ContainerRuntime::Unknown
        );
    }
}
