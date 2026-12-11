//! 应用与部署对象（JPA-02-002 §4~§6）。
//!
//! WP-P2-001 十二类 Identity Objects 中的业务组织族。
//! 关键约束：
//! - §4.4 **应用身份不能由进程名或 JAR 文件名自动决定**；自动发现只能创建「待确认」实体，
//!   且必须同时记录身份来源与匹配置信度（见 [`Application::identity`]）。
//! - §5.4 应用版本、部署版本、JDK 版本、JVM 版本必须分别保存——因此 [`Application`] 与
//!   [`Deployment`] 各自只持与自己语义相关的版本字段，不提供统一的 `version`。

use serde::{Deserialize, Serialize};

use crate::ids::{ApplicationId, DeploymentId, DeploymentUnitId};
use crate::kernel::{Confidence, QualityState, Timestamp, VersionInfo};
use crate::schema_version;

/// 应用类型（JPA-02-002 §4.3 九类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ApplicationType {
    /// Web 应用
    WebApplication,
    /// 微服务
    Microservice,
    /// 批处理应用
    BatchApplication,
    /// 定时任务
    ScheduledJob,
    /// 桌面应用
    DesktopApplication,
    /// 命令行应用
    CommandLineApplication,
    /// 应用服务器（Tomcat/WebLogic 等宿主）
    ApplicationServer,
    /// 库宿主（被其他进程以库形式加载的 JVM）
    LibraryHost,
    /// 其他
    Other,
    /// 未识别（自动发现时的默认态，不得伪装成 `Other`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl ApplicationType {
    /// 全部取值（§4.3 九类 + `Unknown`，共 10）。
    pub const ALL: [ApplicationType; 10] = [
        ApplicationType::Unknown,
        ApplicationType::WebApplication,
        ApplicationType::Microservice,
        ApplicationType::BatchApplication,
        ApplicationType::ScheduledJob,
        ApplicationType::DesktopApplication,
        ApplicationType::CommandLineApplication,
        ApplicationType::ApplicationServer,
        ApplicationType::LibraryHost,
        ApplicationType::Other,
    ];
}

/// 生命周期状态。
///
/// **登记偏差**：JPA-02-002 §4.2/§5.2/§6.2 只声明 `status` 为 Enum 而未列举取值，
/// 本类型给出五值最小集合（含 `Unknown`/`PendingConfirmation`），
/// 其中 `PendingConfirmation` 是 §4.4「自动发现时允许创建待确认应用实体」的直接建模。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LifecycleStatus {
    /// 待确认：自动发现产生，未经人工或权威来源确认
    PendingConfirmation,
    /// 在用
    Active,
    /// 停用（仍存在，但不再运行）
    Inactive,
    /// 已归档（只读保留）
    Archived,
    /// 已废弃
    Deprecated,
    /// 状态未知
    #[default]
    #[serde(other)]
    Unknown,
}

impl LifecycleStatus {
    /// 全部取值（共 6）。
    pub const ALL: [LifecycleStatus; 6] = [
        LifecycleStatus::Unknown,
        LifecycleStatus::PendingConfirmation,
        LifecycleStatus::Active,
        LifecycleStatus::Inactive,
        LifecycleStatus::Archived,
        LifecycleStatus::Deprecated,
    ];

    /// 是否为自动发现的未确认态（§4.4 要求显式标记）。
    pub const fn needs_confirmation(self) -> bool {
        matches!(
            self,
            LifecycleStatus::PendingConfirmation | LifecycleStatus::Unknown
        )
    }
}

/// 应用身份来源（§4.4「必须标记身份来源和匹配置信度」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IdentityOrigin {
    /// 人工创建/确认
    Manual,
    /// 自动发现（按主类名/JAR 名推断，故必带置信度）
    AutoDiscovered,
    /// 由导入的数据文件建立
    Imported,
    /// 外部系统同步（CMDB / 监控平台）
    Synced,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

/// 应用（JPA-02-002 §4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Application {
    /// 平台应用标识
    pub id: ApplicationId,
    /// 应用名称
    pub name: String,
    /// 应用编码（稳定短标识，可与外部系统对齐；不参与身份推导）
    pub code: Option<String>,
    /// 描述
    pub description: Option<String>,
    /// 应用类型
    pub application_type: ApplicationType,
    /// 责任主体（不落个人联系方式，仅逻辑标识）
    pub owner: Option<String>,
    /// 创建时间
    pub created_at: Timestamp,
    /// 状态
    pub status: LifecycleStatus,
    /// 身份来源（§4.4）
    pub identity: IdentityOrigin,
    /// 身份匹配置信度；人工创建时为已验证的满值
    pub identity_confidence: Confidence,
    /// 标签
    pub tags: Vec<String>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Application {
    /// 人工创建的应用：身份来源与置信度绑定，二者不得互相矛盾。
    pub fn manual(id: ApplicationId, name: impl Into<String>, created_at: Timestamp) -> Self {
        Self {
            id,
            name: name.into(),
            code: None,
            description: None,
            application_type: ApplicationType::Unknown,
            owner: None,
            created_at,
            // §4.4：人工创建即为已确认
            status: LifecycleStatus::Active,
            identity: IdentityOrigin::Manual,
            identity_confidence: Confidence::CERTAIN,
            tags: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 自动发现的候选应用：状态为待确认，置信度由调用方给出且不得高于推断上限。
    ///
    /// 这里不做「低于多少算不可信」的阈值判断（属分析侧），只做**来源与状态的一致性约束**：
    /// 自动发现不可能产生 `Verified` 身份。
    pub fn auto_discovered(
        id: ApplicationId,
        name: impl Into<String>,
        created_at: Timestamp,
        confidence: Confidence,
    ) -> Self {
        Self {
            status: LifecycleStatus::PendingConfirmation,
            identity: IdentityOrigin::AutoDiscovered,
            identity_confidence: confidence,
            ..Self::manual(id, name, created_at)
        }
    }

    /// 身份来源是否可能给出确定性结论（自动发现永远需要人工或权威来源确认）。
    pub fn identity_is_declared(&self) -> bool {
        self.identity != IdentityOrigin::Unknown
    }
}

/// 部署类型（JPA-02-002 §5.3 七类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeploymentType {
    /// 虚拟机
    VirtualMachine,
    /// 容器
    Container,
    /// 容器编排（Kubernetes 等）
    ContainerOrchestrated,
    /// Serverless
    Serverless,
    /// 混合
    Hybrid,
    /// 未知
    Unknown,
    /// 独立进程部署
    #[default]
    #[serde(other)]
    Standalone,
}

impl DeploymentType {
    /// 全部取值（§5.3 七类）。
    pub const ALL: [DeploymentType; 7] = [
        DeploymentType::Standalone,
        DeploymentType::VirtualMachine,
        DeploymentType::Container,
        DeploymentType::ContainerOrchestrated,
        DeploymentType::Serverless,
        DeploymentType::Hybrid,
        DeploymentType::Unknown,
    ];

    /// 是否需要区分 Pod 与 Container（§10.4：编排环境下二者不是一回事）。
    pub const fn distinguishes_pod(self) -> bool {
        matches!(self, DeploymentType::ContainerOrchestrated)
    }
}

/// 部署（JPA-02-002 §5）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Deployment {
    /// 部署标识
    pub id: DeploymentId,
    /// 所属应用
    pub application_id: ApplicationId,
    /// 环境名称（开发/测试/预发/生产/灾备）
    pub environment_name: String,
    /// 部署名称
    pub deployment_name: Option<String>,
    /// **应用版本**（§5.4：与 JDK/JVM 版本分离，各自独立字段）
    pub application_version: Option<String>,
    /// 部署类型
    pub deployment_type: DeploymentType,
    /// 部署开始时间
    pub started_at: Option<Timestamp>,
    /// 部署结束时间
    pub ended_at: Option<Timestamp>,
    /// 状态
    pub status: LifecycleStatus,
    /// 元数据（键值扩展，不承载核心领域语义）
    pub metadata: Vec<(String, String)>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Deployment {
    /// 新建部署记录。
    pub fn new(
        id: DeploymentId,
        application_id: ApplicationId,
        environment_name: impl Into<String>,
    ) -> Self {
        Self {
            id,
            application_id,
            environment_name: environment_name.into(),
            deployment_name: None,
            application_version: None,
            deployment_type: DeploymentType::Unknown,
            started_at: None,
            ended_at: None,
            status: LifecycleStatus::Unknown,
            metadata: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 部署是否已结束（只看是否记录了结束时刻，不做时长推断）。
    pub fn is_finished(&self) -> bool {
        self.ended_at.is_some()
    }
}

/// 部署单元（JPA-02-002 §6）。
///
/// §6.1：DeploymentUnit 与 JVMInstance **不必一一对应**——一个单元可跑多个 JVM，
/// 因此这里不持有任何 JVM 引用，关系由 `storage` 侧的关系表承载。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentUnit {
    /// 单元标识
    pub id: DeploymentUnitId,
    /// 所属部署
    pub deployment_id: DeploymentId,
    /// 单元名称
    pub name: Option<String>,
    /// 外部实例标识（Pod 名、实例 ID）
    pub instance_key: Option<String>,
    /// 运行角色（`leader`/`worker` 等）
    pub role: Option<String>,
    /// 运行状态
    pub status: LifecycleStatus,
    /// 有效开始时间
    pub valid_from: Option<Timestamp>,
    /// 有效结束时间
    pub valid_until: Option<Timestamp>,
    /// 来源信息等级（§6.2 `source`）
    pub source: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl DeploymentUnit {
    /// 提升列清单（P9 Stage 1 `deployment_unit` 表，**D-259** 顺延件）：
    /// `status` 走通用列（`status_label`），`schema_version` 由 EntityStore 统一写。
    ///
    /// 列名与 `crates/storage` 目录里 `deployment_unit` 的专有列同源，
    /// 由 `data-access` 的 `tests/entity_store.rs` 双向对账。
    pub const COLUMN_NAMES: [&'static str; 7] = [
        "deployment_id",
        "name",
        "instance_key",
        "role",
        "valid_from",
        "valid_until",
        "source",
    ];

    /// 新建部署单元。
    pub fn new(id: DeploymentUnitId, deployment_id: DeploymentId) -> Self {
        Self {
            id,
            deployment_id,
            name: None,
            instance_key: None,
            role: None,
            status: LifecycleStatus::Unknown,
            valid_from: None,
            valid_until: None,
            source: QualityState::Unknown,
            schema_version: schema_version(),
        }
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

    #[test]
    fn application_types_are_ten() {
        assert_eq!(ApplicationType::ALL.len(), 10);
        // §4.3 列出的九类必须全部存在（回归锚点，防止改名破坏落库值）
        for code in [
            "WEB_APPLICATION",
            "MICROSERVICE",
            "BATCH_APPLICATION",
            "SCHEDULED_JOB",
            "DESKTOP_APPLICATION",
            "COMMAND_LINE_APPLICATION",
            "APPLICATION_SERVER",
            "LIBRARY_HOST",
            "OTHER",
        ] {
            let parsed: ApplicationType =
                serde_json::from_str(&format!("\"{code}\"")).expect("§4.3 取值必须可反序列化");
            assert_ne!(parsed, ApplicationType::Unknown, "{code} 被 Unknown 吞掉");
        }
    }

    #[test]
    fn unknown_application_type_absorbs_future_values() {
        let parsed: ApplicationType = serde_json::from_str("\"SERVICE_MESH_SIDECAR\"").unwrap();
        assert_eq!(parsed, ApplicationType::Unknown);
    }

    #[test]
    fn auto_discovery_never_claims_verified_identity() {
        // §4.4：自动发现必须带待确认标记与置信度
        let app = Application::auto_discovered(
            ApplicationId::new(),
            "order-service",
            ts(1),
            Confidence::new(0.4).unwrap(),
        );
        assert_eq!(app.identity, IdentityOrigin::AutoDiscovered);
        assert!(app.status.needs_confirmation());
        assert!(!app.identity_confidence.supports_conclusion());
    }

    #[test]
    fn manual_application_is_confirmed() {
        let app = Application::manual(ApplicationId::new(), "batch-etl", ts(1));
        assert_eq!(app.identity, IdentityOrigin::Manual);
        assert!(!app.status.needs_confirmation());
        assert_eq!(app.identity_confidence.value(), 1.0);
    }

    #[test]
    fn deployment_version_is_application_only() {
        // §5.4：部署对象只承载应用版本，不承载 JDK/JVM 版本
        let mut deployment =
            Deployment::new(DeploymentId::new(), ApplicationId::new(), "production");
        deployment.application_version = Some("3.14.2".into());
        let json = serde_json::to_string(&deployment).unwrap();
        assert!(json.contains("\"application_version\":\"3.14.2\""));
        assert!(
            !json.contains("\"jdk_version\""),
            "JDK 版本不得混入部署对象"
        );
    }

    #[test]
    fn deployment_types_are_seven() {
        assert_eq!(DeploymentType::ALL.len(), 7);
        assert!(DeploymentType::ContainerOrchestrated.distinguishes_pod());
        assert!(!DeploymentType::Container.distinguishes_pod());
    }

    #[test]
    fn finished_deployment_requires_explicit_end() {
        let mut deployment = Deployment::new(DeploymentId::new(), ApplicationId::new(), "prod");
        assert!(!deployment.is_finished());
        deployment.ended_at = Some(ts(2));
        assert!(deployment.is_finished());
    }

    #[test]
    fn lifecycle_status_cardinality_is_six() {
        assert_eq!(LifecycleStatus::ALL.len(), 6);
        assert!(LifecycleStatus::PendingConfirmation.needs_confirmation());
        assert!(!LifecycleStatus::Archived.needs_confirmation());
    }
}
