//! 层级配置（JPA-09-002 WP-P1-004）。
//!
//! ## 五层优先级
//!
//! `JPA-07-001` §16.2 给出四级（内部默认 / 用户级配置 / 项目级配置 / 当前命令或任务参数），
//! `JPA-07-008` §18.1 给出六级（系统安全约束 / 系统资源上限 / Workspace 预算 / 用户配置 /
//! 任务级 / 操作级）。本实现取五层可装载序列，并把 §18.1 的前两级实现为**不可被任何用户可见
//! 层放宽的 NonOverridable 约束**（见 [`STRICTNESS_RULES`]），从而同时满足两份规范：
//!
//! ```text
//! 内置默认(含系统安全约束与资源上限) < 用户级文件 < 项目级文件 < 环境变量 < CLI flag
//! ```
//!
//! ## 十类配置范围（`JPA-07-001` §16.1）落点
//!
//! | 规范类别 | 本实现落点 |
//! |---|---|
//! | 系统配置 | 顶层 `data_dir` + [`SystemConfig`] |
//! | 数据存储配置 | 顶层 `task_db_path`/`audit_path` + [`StorageConfig`] |
//! | 采集配置 | [`CollectionConfig`] |
//! | 分析配置 | [`AnalysisConfig`] |
//! | 并发配置 | [`RuntimeConfig`] + [`QueueConfig`] |
//! | 资源预算配置 | [`BudgetConfig`]（键名语义对齐 `JPA-07-008` §18.2） |
//! | JVM 连接配置 | [`JvmConnectionConfig`] |
//! | 安全配置 | [`SecurityConfig`]（多数键为 NonOverridable） |
//! | 日志配置 | 顶层 `log_level`/`log_dir` + [`LogConfig`] |
//! | Agent 配置 | [`AgentConfig`] |
//!
//! 差异登记：`log_level`/`log_dir`/`data_dir`/`task_db_path`/`audit_path` 五个键在 P1 首轮
//! 已作为顶层扁平键交付并被 CLI/Desktop/service 大量引用，本轮**不搬移**（搬移会造成入口层
//! 破坏性改动），而把同类的新增项放入分段结构；因此「日志配置」分布在两处，`describe_key`
//! 与键清单测试保证两者不冲突。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_kernel::{ErrorKind, ExitCode, JpaError};
use serde::{Deserialize, Serialize};

/// 当前配置 schema 版本。字段增删必须提升此值并补 [`migrate`] 分支。
///
/// v3：新增 `analysis.singleton_rules`（**M4 跨项目化**）。无旧键要搬，
/// `#[serde(default)]` 直接补空数组，故 [`migrate`] 只需通用补齐 note。
pub const SCHEMA_VERSION: u32 = 3;

/// 可装载的最低版本。`0` 表示 P1 首轮那种**没有 `schema_version` 字段**的配置形态。
pub const MIN_SUPPORTED_VERSION: u32 = 0;

/// 配置层，`rank` 越大优先级越高（`JPA-07-001` §16.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigLayer {
    /// 内置默认（含系统安全约束与资源上限）
    Builtin,
    /// 用户级配置文件
    UserFile,
    /// 项目级配置文件
    ProjectFile,
    /// 环境变量
    Env,
    /// 命令行参数
    Cli,
}

impl ConfigLayer {
    /// 层名，用于装载记录与 `jpa config show --sources`。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::UserFile => "user",
            Self::ProjectFile => "project",
            Self::Env => "env",
            Self::Cli => "cli",
        }
    }

    /// 优先级序号。
    pub const fn rank(self) -> u8 {
        match self {
            Self::Builtin => 0,
            Self::UserFile => 1,
            Self::ProjectFile => 2,
            Self::Env => 3,
            Self::Cli => 4,
        }
    }

    /// 是否属于「当前命令或任务参数」（`JPA-07-001` §16.2 末句所指的低信任层）。
    ///
    /// 注：本实现把 NonOverridable 检查扩展到**除内置默认外的全部层**，
    /// 依据是 `JPA-07-008` §18.1「下层配置不得突破上层安全约束和硬性资源限制」。
    pub const fn is_task_param(self) -> bool {
        matches!(self, Self::Env | Self::Cli)
    }
}

/// 运行期线程与队列参数（JPA-07-006 §9/§10）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    /// CPU 工作线程数
    pub cpu_workers: usize,
    /// CPU 队列上限（背压）
    pub cpu_queue: usize,
    /// 阻塞作业并发许可
    pub blocking_permits: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            cpu_workers: default_cpu_workers(),
            cpu_queue: 256,
            blocking_permits: 4,
        }
    }
}

/// 磁盘预算（`JPA-07-008` §18.2 `[resource.disk]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiskBudget {
    /// 写操作前必须保留的最小可用空间（MiB）
    pub min_free_space_mb: u64,
    /// 临时目录上限（MiB）
    pub max_temp_space_mb: u64,
}

impl Default for DiskBudget {
    fn default() -> Self {
        Self {
            min_free_space_mb: 2048,
            max_temp_space_mb: 10_240,
        }
    }
}

/// 管道批量参数（`JPA-07-008` §18.2 `[resource.pipeline]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PipelineBudget {
    /// 通道容量
    pub channel_capacity: usize,
    /// 单批最大记录数
    pub max_batch_size: usize,
    /// 单批最大字节数
    pub max_batch_bytes: usize,
}

impl Default for PipelineBudget {
    fn default() -> Self {
        Self {
            channel_capacity: 256,
            max_batch_size: 10_000,
            max_batch_bytes: 16_777_216,
        }
    }
}

/// 诊断影响控制（`JPA-07-008` §18.2 `[resource.diagnostics]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiagnosticsBudget {
    /// 默认影响级别（D0..D4，JPA-05-007 §4）
    pub default_impact_level: String,
    /// 单次 Profile 最长秒数
    pub max_profile_duration_seconds: u64,
    /// 事件追踪速率上限（条/秒）
    pub max_trace_event_rate: u64,
}

impl Default for DiagnosticsBudget {
    fn default() -> Self {
        Self {
            default_impact_level: "D1".to_string(),
            max_profile_duration_seconds: 300,
            max_trace_event_rate: 10_000,
        }
    }
}

/// 降级策略（`JPA-07-008` §18.2 `[resource.degradation]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DegradationPolicy {
    /// 是否允许自动降级
    pub enabled: bool,
    /// 出现 CRITICAL 时是否暂停后台任务
    pub pause_background_on_critical: bool,
}

impl Default for DegradationPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            pause_background_on_critical: true,
        }
    }
}

/// 内存预算（`JPA-07-008` §18.2 `[resource.memory]`，键名逐字对齐规范示例）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryBudget {
    /// 进程内存上限（MiB）
    pub max_process_memory_mb: u64,
    /// 其中留给缓存的部分（MiB）
    pub max_cache_memory_mb: u64,
    /// 操作系统保留内存（MiB，不计入任务预算）
    pub reserved_memory_mb: u64,
}

impl Default for MemoryBudget {
    fn default() -> Self {
        Self {
            max_process_memory_mb: 2048,
            max_cache_memory_mb: 512,
            reserved_memory_mb: 512,
        }
    }
}

/// 资源预算（JPA-07-006 §8.3、JPA-07-008 §18.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetConfig {
    /// 可分配的 CPU 单元总量（`JPA-07-006` §8.3 Total Capacity）
    pub cpu_units: u32,
    /// 为交互任务保留的 CPU 单元（§8.3 Reserved Capacity）
    pub reserved_cpu_units: u32,
    /// CPU 工作线程硬上限（§18.2 `[resource] max_cpu_workers`，NonOverridable）
    pub max_cpu_workers: usize,
    /// 同时运行的任务上限（§18.2 `[resource] max_concurrent_tasks`）
    pub max_concurrent_tasks: usize,
    /// 内存预算（§18.2 `[resource.memory]`）
    pub memory: MemoryBudget,
    /// 磁盘预算
    pub disk: DiskBudget,
    /// 管道批量
    pub pipeline: PipelineBudget,
    /// 诊断影响控制
    pub diagnostics: DiagnosticsBudget,
    /// 降级策略
    pub degradation: DegradationPolicy,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        let workers = default_cpu_workers();
        Self {
            cpu_units: workers.max(2) as u32,
            reserved_cpu_units: 1,
            max_cpu_workers: workers.max(4),
            max_concurrent_tasks: 4,
            memory: MemoryBudget::default(),
            disk: DiskBudget::default(),
            pipeline: PipelineBudget::default(),
            diagnostics: DiagnosticsBudget::default(),
            degradation: DegradationPolicy::default(),
        }
    }
}

/// 排队与公平性参数（JPA-07-006 §7.4、§13.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QueueConfig {
    /// 排队超时（秒）
    pub timeout_secs: u64,
    /// 每等待多少毫秒提升一级
    pub boost_window_ms: u64,
    /// 最多提升几级
    pub max_boost_levels: u8,
    /// 是否钉住 P5 不允许插队
    pub pin_maintenance: bool,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            timeout_secs: 300,
            boost_window_ms: 5_000,
            max_boost_levels: 2,
            pin_maintenance: true,
        }
    }
}

/// 目录类系统配置（`JPA-07-001` §16.1 系统配置、`JPA-07-007` §18.2 环境变量）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SystemConfig {
    /// 配置目录（`JPA_CONFIG_DIR`）
    pub config_dir: PathBuf,
    /// 缓存目录（`JPA_CACHE_DIR`）
    pub cache_dir: PathBuf,
    /// 临时目录（`JPA_TEMP_DIR`）
    pub temp_dir: PathBuf,
}

impl Default for SystemConfig {
    fn default() -> Self {
        let home = default_home();
        Self {
            config_dir: home.join(".jpa"),
            cache_dir: home.join(".cache").join("jpa"),
            temp_dir: std::env::temp_dir().join("jpa"),
        }
    }
}

/// 数据存储配置（`JPA-07-005` §4.2 分层目录）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// 原始文件目录（raw layer，只进不改）
    pub raw_dir: PathBuf,
    /// 数据集目录
    pub datasets_dir: PathBuf,
    /// 索引目录
    pub index_dir: PathBuf,
    /// 原始文件不可覆盖（JPA-07-005 §4.2/§13.3；NonOverridable）
    pub immutable_raw: bool,
    /// 单数据集大小上限（MiB）
    pub max_dataset_mb: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        let home = default_home();
        Self {
            raw_dir: home.join(".jpa").join("raw"),
            datasets_dir: home.join(".jpa").join("datasets"),
            index_dir: home.join(".jpa").join("index"),
            immutable_raw: true,
            max_dataset_mb: 20_480,
        }
    }
}

/// 日志的非路径类配置（`JPA-07-001` §13.2、轮转见 WP-P1-005）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    /// 按组件覆盖级别：组件名 → trace/debug/info/warn/error
    pub components: BTreeMap<String, String>,
    /// 是否按大小轮转（tracing-appender 只提供按天）
    pub rotate_by_size: bool,
    /// 单文件上限（字节）
    pub max_bytes: u64,
    /// 保留的历史文件数
    pub keep_files: usize,
    /// 额外脱敏的字段名（在内置黑名单之上）
    pub redact_extra_keys: Vec<String>,
    /// 额外脱敏的正则（字符串形式；非法正则在校验阶段报错）
    pub redact_patterns: Vec<String>,
    /// 是否屏蔽文件系统路径形态（默认开启）
    pub redact_paths: bool,
    /// 是否屏蔽疑似 JVM 业务参数与敏感 Trace 属性（JPA-07-001 §13.2 末句）
    pub redact_payload: bool,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            components: BTreeMap::new(),
            rotate_by_size: true,
            max_bytes: 16 * 1024 * 1024,
            keep_files: 5,
            redact_extra_keys: Vec::new(),
            redact_patterns: Vec::new(),
            redact_paths: true,
            redact_payload: true,
        }
    }
}

/// 采集配置（`JPA-07-003` 总体默认值）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CollectionConfig {
    /// 默认采集时长（秒）
    pub default_duration_secs: u64,
    /// 单次可并行采集的 JVM 目标数
    pub max_targets: usize,
    /// 采样间隔（毫秒）
    pub sample_interval_ms: u64,
}

impl Default for CollectionConfig {
    fn default() -> Self {
        Self {
            default_duration_secs: 60,
            max_targets: 4,
            sample_interval_ms: 10,
        }
    }
}

/// 分析配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnalysisConfig {
    /// 是否启用分析结果缓存
    pub cache_enabled: bool,
    /// 单次分析最多返回的行数
    pub max_result_rows: usize,
    /// 补充的单例类观察规则（**M4 跨项目化**），形态 `CLASS=MAX` / `!CLASS=MAX`。
    ///
    /// 语法本体与 CLI `--extra-singleton-rule` 完全共用（同一个 parser，见
    /// [`crate::memory_service::parse_singleton_rules`]）；非法条目在**装载期**
    /// 就被 [`AppConfig::check_ranges`] 拒掉，不拖到分析期。
    ///
    /// 语义要记住一条：`json_merge` 对数组是**整层替换**，不是追加。项目级文件
    /// （`./jpa.config.toml` / `./jpa.config.json`）写了这个键，用户级同名键就整段
    /// 失效；需要「用户级 + 项目级叠加」请在项目文件里写全量。
    pub singleton_rules: Vec<String>,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            cache_enabled: true,
            max_result_rows: 100_000,
            singleton_rules: Vec::new(),
        }
    }
}

/// JVM 连接配置（`JPA-03-004`/`JPA-03-002`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JvmConnectionConfig {
    /// 是否允许 Attach（`JPA-05-007` §5.4 默认禁止未注册执行器）
    pub allow_attach: bool,
    /// 是否允许 JMX 连接
    pub jmx_enabled: bool,
    /// 连接超时（秒）
    pub connect_timeout_secs: u64,
}

impl Default for JvmConnectionConfig {
    fn default() -> Self {
        Self {
            allow_attach: true,
            jmx_enabled: true,
            connect_timeout_secs: 10,
        }
    }
}

/// 安全配置（`JPA-05-007` §5.4 默认策略）。
///
/// 除 `production_guard` 外均为 NonOverridable：任何用户可见层只能收紧、不能放宽，
/// 放宽请求会被降级为更严格取值并记录（见 [`DowngradeRecord`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityConfig {
    /// 生产环境收紧开关
    pub production_guard: bool,
    /// 在线 Heap Dump 需要审批（§5.4「默认限制在线 Heap Dump」）
    pub heap_dump_requires_approval: bool,
    /// 方法追踪需要审批（§5.4「默认禁止无限制方法追踪」）
    pub method_trace_requires_approval: bool,
    /// 禁止未注册执行器（§5.4）
    pub forbid_unregistered_executor: bool,
    /// 禁止任意字节码修改（§5.4）
    pub forbid_arbitrary_bytecode_modification: bool,
    /// 禁止无限制事件采集（§5.4）
    pub forbid_unbounded_collection: bool,
    /// 禁止无预算任务（§5.4）
    pub forbid_unbounded_task: bool,
    /// 在线诊断并发上限（LowerIsStrict）
    pub max_online_concurrent: usize,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            production_guard: false,
            heap_dump_requires_approval: true,
            method_trace_requires_approval: true,
            forbid_unregistered_executor: true,
            forbid_arbitrary_bytecode_modification: true,
            forbid_unbounded_collection: true,
            forbid_unbounded_task: true,
            max_online_concurrent: 1,
        }
    }
}

/// Agent 配置（`JPA-06-003`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// 是否启用 Agent 通道
    pub enabled: bool,
    /// 允许的工具名白名单（空 = 全部禁止，§5.4「默认禁止任意 Agent 加载」）
    pub allowed_tools: Vec<String>,
    /// 并发调用上限
    pub max_concurrent_calls: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            allowed_tools: Vec::new(),
            max_concurrent_calls: 1,
        }
    }
}

/// 完整应用配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    /// 配置结构版本
    pub schema_version: u32,
    /// 日志级别（trace/debug/info/warn/error）
    pub log_level: String,
    /// 日志目录
    pub log_dir: PathBuf,
    /// 数据目录（数据库、导出物）
    pub data_dir: PathBuf,
    /// 任务库路径
    pub task_db_path: PathBuf,
    /// 审计文件路径
    pub audit_path: PathBuf,
    /// 运行期参数
    pub runtime: RuntimeConfig,
    /// 资源预算
    pub budget: BudgetConfig,
    /// 队列与公平性
    pub queue: QueueConfig,
    /// 系统目录
    pub system: SystemConfig,
    /// 数据存储
    pub storage: StorageConfig,
    /// 日志子配置
    pub log: LogConfig,
    /// 采集
    pub collection: CollectionConfig,
    /// 分析
    pub analysis: AnalysisConfig,
    /// JVM 连接
    pub jvm_connection: JvmConnectionConfig,
    /// 安全
    pub security: SecurityConfig,
    /// Agent
    pub agent: AgentConfig,
    /// 是否按生产环境收紧安全策略（JPA-05-007）。等价于 `security.production_guard`，
    /// 保留顶层键是为了不破坏 P1 首轮已交付的 CLI/Desktop 读取路径。
    pub production: bool,
}

fn default_cpu_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 8)
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Default for AppConfig {
    fn default() -> Self {
        let data_dir = default_home().join(".jpa");
        Self {
            schema_version: SCHEMA_VERSION,
            log_level: "info".to_string(),
            log_dir: data_dir.join("logs"),
            data_dir: data_dir.clone(),
            task_db_path: data_dir.join("tasks.sqlite3"),
            audit_path: data_dir.join("audit.jsonl"),
            runtime: RuntimeConfig::default(),
            budget: BudgetConfig::default(),
            queue: QueueConfig::default(),
            system: SystemConfig::default(),
            storage: StorageConfig::default(),
            log: LogConfig::default(),
            collection: CollectionConfig::default(),
            analysis: AnalysisConfig::default(),
            jvm_connection: JvmConnectionConfig::default(),
            security: SecurityConfig::default(),
            agent: AgentConfig::default(),
            production: false,
        }
    }
}

impl AppConfig {
    /// 关联常量别名，保留 P1 首轮 `AppConfig::WRITABLE_KEYS` 的调用写法（实体清单为
    /// 模块级 [`WRITABLE_KEYS`]）。CLI 与 Desktop 均据此遍历可写键，避免两处各挂一份。
    #[allow(non_upper_case_globals)]
    pub const WRITABLE_KEYS: &'static [&'static str] = WRITABLE_KEYS;

    /// 以给定数据目录派生其余路径，供测试与便携模式使用。
    pub fn with_data_dir(dir: impl Into<PathBuf>) -> Self {
        let data_dir = dir.into();
        Self {
            log_dir: data_dir.join("logs"),
            task_db_path: data_dir.join("tasks.sqlite3"),
            audit_path: data_dir.join("audit.jsonl"),
            data_dir: data_dir.clone(),
            ..Self::default()
        }
    }

    /// 派生目录类路径的默认落点（`with_data_dir` 之后需要一并收敛 system/storage）。
    pub fn with_all_dirs(dir: impl Into<PathBuf>) -> Self {
        let data_dir = dir.into();
        let mut config = Self::with_data_dir(data_dir.clone());
        config.system.config_dir = data_dir.clone();
        config.system.cache_dir = data_dir.join("cache");
        config.system.temp_dir = data_dir.join("tmp");
        config.storage.raw_dir = data_dir.join("raw");
        config.storage.datasets_dir = data_dir.join("datasets");
        config.storage.index_dir = data_dir.join("index");
        config
    }

    /// 把已装载的配置**就地**改挂到另一个数据目录，不重置其它任何字段。
    ///
    /// 为什么需要这个方法而不是 `with_data_dir`：入口层的 `--data-dir` 需要「只换目录」，
    /// 而 `with_data_dir(..)` 带 `..Self::default()`——用它在装载**之后**覆盖
    /// `loaded.config`，等于把用户文件层与环境变量层已生效的预算、安全约束、
    /// 日志级别全部丢回去（入口文档 **D-344**：便携模式下 `jpa config set` 的值
    /// 重启即丢的两条根因之一）。派生目录跟着走，其余一律不动。
    pub fn rebase_data_dir(&mut self, dir: impl Into<PathBuf>) {
        let data_dir = dir.into();
        self.data_dir = data_dir.clone();
        self.log_dir = data_dir.join("logs");
        self.task_db_path = data_dir.join("tasks.sqlite3");
        self.audit_path = data_dir.join("audit.jsonl");
        // 与 `layer_candidates_for` 的读侧候选对齐：便携实例的配置就存在自己的目录里，
        // 写侧与读侧必须指同一个位置，否则「改了但重启不认」会重新出现。
        self.system.config_dir = data_dir.clone();
        self.system.cache_dir = data_dir.join("cache");
        self.system.temp_dir = data_dir.join("tmp");
        self.storage.raw_dir = data_dir.join("raw");
        self.storage.datasets_dir = data_dir.join("datasets");
        self.storage.index_dir = data_dir.join("index");
    }

    /// 转成 JSON 值，供键路径读写复用（单一事实源，避免 CLI/Desktop 各写一份 match）。
    fn as_value(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("AppConfig 必然可序列化")
    }

    /// 从 JSON 值还原，字段类型不匹配归入 [`ValidationKind::Type`]。
    fn from_value(value: serde_json::Value) -> Result<Self, JpaError> {
        serde_json::from_value(value).map_err(config_error("config.type", "配置字段类型不合法"))
    }

    /// 校验取值，返回**全部**问题（`JPA-07-001` §16.3 六类检查聚合，不首错即返）。
    pub fn validate_report(&self) -> Vec<ConfigProblem> {
        let mut out = Vec::new();
        self.check_version(&mut out);
        self.check_ranges(&mut out);
        self.check_paths(&mut out);
        self.check_budget(&mut out);
        self.check_platform(&mut out);
        out
    }

    /// 六类检查中的「配置版本兼容」（`JPA-07-001` §16.3）。
    fn check_version(&self, out: &mut Vec<ConfigProblem>) {
        // 单个集合同时管住过高与过低，避免 `MIN = 0` 时「低于下限」分支永不成立。
        if !Self::supported_versions().contains(&self.schema_version) {
            out.push(ConfigProblem::new(
                ValidationKind::VersionCompat,
                "schema_version",
                format!(
                    "配置版本 {} 不在受支持集 {:?}（当前程序 {SCHEMA_VERSION}）内",
                    self.schema_version,
                    Self::supported_versions()
                ),
            ));
        }
    }

    /// 受支持的 `schema_version` 集合，即 `MIN_SUPPORTED_VERSION..=SCHEMA_VERSION`。
    /// 由常量派生而非手写列表，保证两者不会漂移。
    pub fn supported_versions() -> Vec<u32> {
        (MIN_SUPPORTED_VERSION..=SCHEMA_VERSION).collect()
    }

    /// 六类检查中的「范围检查」。类型检查由 serde 反序列化与 [`Self::set_key`] 承担。
    fn check_ranges(&self, out: &mut Vec<ConfigProblem>) {
        let mut range = |key: &str, ok: bool, message: &str| {
            if !ok {
                out.push(ConfigProblem::new(ValidationKind::Range, key, message));
            }
        };
        range(
            "runtime.cpu_workers",
            self.runtime.cpu_workers > 0,
            "必须大于 0",
        );
        range(
            "runtime.cpu_queue",
            self.runtime.cpu_queue > 0,
            "必须大于 0",
        );
        range(
            "runtime.blocking_permits",
            self.runtime.blocking_permits > 0,
            "必须大于 0",
        );
        range("budget.cpu_units", self.budget.cpu_units > 0, "必须大于 0");
        range(
            "budget.reserved_cpu_units",
            self.budget.reserved_cpu_units <= self.budget.cpu_units,
            "不得超过 cpu_units",
        );
        range(
            "budget.max_cpu_workers",
            self.budget.max_cpu_workers > 0,
            "必须大于 0",
        );
        range(
            "budget.max_concurrent_tasks",
            self.budget.max_concurrent_tasks > 0,
            "必须大于 0",
        );
        range(
            "budget.diagnostics.max_profile_duration_seconds",
            self.budget.diagnostics.max_profile_duration_seconds > 0,
            "必须大于 0",
        );
        range(
            "budget.diagnostics.max_trace_event_rate",
            self.budget.diagnostics.max_trace_event_rate > 0,
            "必须大于 0",
        );
        range(
            "budget.pipeline.channel_capacity",
            self.budget.pipeline.channel_capacity > 0,
            "必须大于 0",
        );
        range(
            "budget.pipeline.max_batch_size",
            self.budget.pipeline.max_batch_size > 0,
            "必须大于 0",
        );
        range(
            "budget.pipeline.max_batch_bytes",
            self.budget.pipeline.max_batch_bytes > 0,
            "必须大于 0",
        );
        range(
            "queue.timeout_secs",
            self.queue.timeout_secs > 0,
            "必须大于 0",
        );
        range(
            "collection.default_duration_secs",
            self.collection.default_duration_secs > 0,
            "必须大于 0",
        );
        range(
            "collection.sample_interval_ms",
            self.collection.sample_interval_ms > 0,
            "必须大于 0",
        );
        range(
            "jvm_connection.connect_timeout_secs",
            self.jvm_connection.connect_timeout_secs > 0,
            "必须大于 0",
        );
        range(
            "analysis.max_result_rows",
            self.analysis.max_result_rows > 0,
            "必须大于 0",
        );
        range(
            "security.max_online_concurrent",
            self.security.max_online_concurrent > 0,
            "必须大于 0",
        );
        range(
            "agent.max_concurrent_calls",
            self.agent.max_concurrent_calls > 0,
            "必须大于 0",
        );
        range(
            "log.max_bytes",
            self.log.max_bytes > 0 && self.log.keep_files > 0,
            "max_bytes 与 keep_files 必须大于 0",
        );
        if !matches!(
            self.log_level.as_str(),
            "trace" | "debug" | "info" | "warn" | "error"
        ) {
            out.push(ConfigProblem::new(
                ValidationKind::Type,
                "log_level",
                "必须是 trace/debug/info/warn/error",
            ));
        }
        for (component, level) in &self.log.components {
            if !matches!(
                level.as_str(),
                "trace" | "debug" | "info" | "warn" | "error"
            ) {
                out.push(ConfigProblem::new(
                    ValidationKind::Type,
                    format!("log.components.{component}"),
                    "组件级别必须是 trace/debug/info/warn/error",
                ));
            }
        }
        // 非法正则必须在校验阶段报错（`LogConfig.redact_patterns` 的字段承诺），
        // 否则用户会以为脱敏规则已生效，而实际上一整条被丢掉。
        for pattern in &self.log.redact_patterns {
            if regex::Regex::new(pattern).is_err() {
                out.push(ConfigProblem::new(
                    ValidationKind::Type,
                    "log.redact_patterns",
                    format!("{pattern} 不是合法正则，该脱敏规则不会生效"),
                ));
            }
        }
        if !is_impact_level(&self.budget.diagnostics.default_impact_level) {
            out.push(ConfigProblem::new(
                ValidationKind::Type,
                "budget.diagnostics.default_impact_level",
                format!(
                    "{:?} 不是 D0..D4 之一（JPA-05-007 §4）",
                    self.budget.diagnostics.default_impact_level
                ),
            ));
        }
        // 单例规则与上面的正则同纪律：非法条目必须在校验阶段报错（**M4 跨项目化**）。
        // 拖到分析期才拒，用户要跑完整份 hprof 才知道某一条写错了；静默丢弃更糟——
        // 他会以为规则已生效。（位置在 `range` 闭包之后：两者都要写 `out`。）
        for rule in &self.analysis.singleton_rules {
            if let Err(why) = jpa_analysis_memory::singleton::parse_rule(rule) {
                out.push(ConfigProblem::new(
                    ValidationKind::Type,
                    "analysis.singleton_rules",
                    format!("{rule} 不被接受：{why}"),
                ));
            }
        }
    }

    /// 六类检查中的「路径检查」。
    fn check_paths(&self, out: &mut Vec<ConfigProblem>) {
        let mut check = |key: &str, path: &Path, must_be_dir: bool| {
            let text = path.to_string_lossy();
            if text.is_empty() || text == "." {
                out.push(ConfigProblem::new(
                    ValidationKind::Path,
                    key,
                    "路径不得为空或裸相对路径",
                ));
                return;
            }
            if !path.is_absolute() {
                out.push(ConfigProblem::new(
                    ValidationKind::Path,
                    key,
                    "路径必须是绝对路径（跨平台解析，JPA-07-007 §18.3）",
                ));
            }
            if unexpanded_home(path) {
                // 判据只看**首段**是不是 `~`，不做全串搜索。Windows 的 8.3 短名会把
                // `%TEMP%` 交给 `std::env::temp_dir()` 成
                // `C:\Users\WANGQI~1\AppData\Local\Temp`——那是已经展开、可直接使用的
                // 绝对路径，按 `contains('~')` 判会让内置默认层装载即失败
                // （`load_config(&[])` 报 `system.temp_dir: 路径含未展开的 ~`），
                // 与下方 **D-344** 记录的 `Path::extension()` 误拒属同族过宽判据。
                out.push(ConfigProblem::new(
                    ValidationKind::Path,
                    key,
                    "路径含未展开的 `~`",
                ));
            }
            if must_be_dir && path.exists() && !path.is_dir() {
                // 判定看**文件系统事实**，不看名字里有没有点。原先写的是
                // `path.extension().is_some()`：`Path::extension()` 对任何末段含点的
                // 目录都返回 `Some`，于是 `mktemp -d` 的产物（`tmp.AB12cd`）、macOS 上
                // 标准形态的 `com.jpa.app`、以及 `~/jpa.data` 这类合法目录全被误拒——
                // 发布脚本的 bundle/dmg headless 验收正是被这条卡住的（入口文档
                // **D-344**）。误把文件填进目录项的真信号是「它在盘上且不是目录」，
                // 那不需要靠后缀名猜，也就不必在这里复制一份扩展名词表。
                out.push(ConfigProblem::new(
                    ValidationKind::Path,
                    key,
                    "该项应为目录，但路径指向一个已存在的非目录文件",
                ));
            }
            if !must_be_dir && path.file_name().is_none() {
                out.push(ConfigProblem::new(
                    ValidationKind::Path,
                    key,
                    "文件路径缺少文件名",
                ));
            }
        };
        check("log_dir", &self.log_dir, true);
        check("data_dir", &self.data_dir, true);
        check("task_db_path", &self.task_db_path, false);
        check("audit_path", &self.audit_path, false);
        check("system.config_dir", &self.system.config_dir, true);
        check("system.cache_dir", &self.system.cache_dir, true);
        check("system.temp_dir", &self.system.temp_dir, true);
        check("storage.raw_dir", &self.storage.raw_dir, true);
        check("storage.datasets_dir", &self.storage.datasets_dir, true);
        check("storage.index_dir", &self.storage.index_dir, true);
    }

    /// 六类检查中的「资源预算检查」（`JPA-07-008` §5/§18）。
    fn check_budget(&self, out: &mut Vec<ConfigProblem>) {
        let memory = &self.budget.memory;
        let memory_split = memory
            .max_cache_memory_mb
            .saturating_add(memory.reserved_memory_mb);
        if memory_split > memory.max_process_memory_mb {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "budget.memory.max_process_memory_mb",
                format!(
                    "max_cache_memory_mb({}) + reserved_memory_mb({}) 不得超过总预算 {} MiB",
                    memory.max_cache_memory_mb,
                    memory.reserved_memory_mb,
                    memory.max_process_memory_mb
                ),
            ));
        }
        if memory.max_process_memory_mb == 0 {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "budget.memory.max_process_memory_mb",
                "进程内存上限不得为 0",
            ));
        }
        if self.runtime.cpu_workers > self.budget.max_cpu_workers {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "runtime.cpu_workers",
                format!(
                    "cpu_workers({}) 突破预算硬上限 max_cpu_workers({})",
                    self.runtime.cpu_workers, self.budget.max_cpu_workers
                ),
            ));
        }
        if self.budget.max_concurrent_tasks
            > self.runtime.cpu_workers + self.runtime.blocking_permits
        {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "budget.max_concurrent_tasks",
                format!(
                    "并发任务上限 {} 超过可执行体总数 {}（cpu_workers {} + blocking_permits {}）",
                    self.budget.max_concurrent_tasks,
                    self.runtime.cpu_workers + self.runtime.blocking_permits,
                    self.runtime.cpu_workers,
                    self.runtime.blocking_permits
                ),
            ));
        }
        if self.budget.disk.max_temp_space_mb < self.budget.disk.min_free_space_mb {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "budget.disk.max_temp_space_mb",
                "临时空间上限低于最小可用空间水位，任何写入都会被拒",
            ));
        }
        if self.budget.pipeline.max_batch_bytes < self.budget.pipeline.max_batch_size {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "budget.pipeline.max_batch_bytes",
                "单批字节上限小于单批记录数，等价于每条记录不足 1 字节",
            ));
        }
        if !self.budget.degradation.enabled && self.budget.degradation.pause_background_on_critical
        {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "budget.degradation.pause_background_on_critical",
                "降级总开关关闭时该子项无效，应一并关闭以免误解",
            ));
        }
        if self.storage.max_dataset_mb == 0 {
            out.push(ConfigProblem::new(
                ValidationKind::ResourceBudget,
                "storage.max_dataset_mb",
                "数据集上限不得为 0",
            ));
        }
    }

    /// 六类检查中的「平台能力检查」。
    fn check_platform(&self, out: &mut Vec<ConfigProblem>) {
        let parallelism = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let hard_cap = parallelism.saturating_mul(4).max(4);
        if self.runtime.cpu_workers > hard_cap {
            out.push(ConfigProblem::new(
                ValidationKind::PlatformCapability,
                "runtime.cpu_workers",
                format!(
                    "本机并行度 {parallelism}，cpu_workers={} 超出可信上限 {hard_cap}",
                    self.runtime.cpu_workers
                ),
            ));
        }
        if usize::try_from(self.budget.cpu_units).unwrap_or(usize::MAX) > hard_cap {
            out.push(ConfigProblem::new(
                ValidationKind::PlatformCapability,
                "budget.cpu_units",
                format!(
                    "本机并行度 {parallelism}，cpu_units={} 超出可信上限 {hard_cap}",
                    self.budget.cpu_units
                ),
            ));
        }
        if self.budget.memory.max_process_memory_mb > usize::MAX as u64 / 1024 / 1024 {
            out.push(ConfigProblem::new(
                ValidationKind::PlatformCapability,
                "budget.memory.max_process_memory_mb",
                "内存预算在本机指针宽度下无法换算为字节",
            ));
        }
    }

    /// 兼容 P1 首轮签名：校验失败时返回聚合错误。
    pub fn validate(&self) -> Result<(), JpaError> {
        let problems = self.validate_report();
        if problems.is_empty() {
            return Ok(());
        }
        let mut err = JpaError::with_kind(
            ErrorKind::InvalidInput,
            format!("配置非法: {}", join_problems(&problems)),
        )
        .with_operation("config.validate")
        .with_module("jpa-application")
        .with_exit_code(ExitCode::ConfigError);
        for problem in &problems {
            err = err.with_diagnostic(problem.key.clone(), problem.summary());
        }
        Err(err)
    }
}

fn join_problems(problems: &[ConfigProblem]) -> String {
    problems
        .iter()
        .map(ConfigProblem::summary)
        .collect::<Vec<_>>()
        .join("; ")
}

fn is_impact_level(value: &str) -> bool {
    matches!(value, "D0" | "D1" | "D2" | "D3" | "D4")
}

/// 路径是否仍以**未展开的家目录标记**开头：首段等于 `~` 或以 `~` 起始（`~user` 形态
/// 一并拒绝——配置层没有实现按用户名展开，放过它只会把失败推迟到真正写文件那一刻）。
///
/// 判定只落在**首段**而不是全串搜索：Windows 的 8.3 短名会把合法绝对路径写成
/// `C:\Users\WANGQI~1\AppData\Local\Temp`，全串搜索等于把「已经展开」当成「未展开」。
fn unexpanded_home(path: &Path) -> bool {
    path.components()
        .next()
        .is_some_and(|head| head.as_os_str().to_string_lossy().starts_with('~'))
}

fn config_error<'a>(
    operation: &'a str,
    message: &'a str,
) -> impl Fn(serde_json::Error) -> JpaError + 'a {
    move |err| {
        JpaError::with_kind(ErrorKind::InvalidInput, format!("{message}: {err}"))
            .with_operation(operation)
            .with_exit_code(ExitCode::ConfigError)
    }
}

/// 校验问题类别（`JPA-07-001` §16.3 六项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationKind {
    /// 类型检查
    Type,
    /// 范围检查
    Range,
    /// 路径检查
    Path,
    /// 资源预算检查
    ResourceBudget,
    /// 平台能力检查
    PlatformCapability,
    /// 配置版本兼容检查
    VersionCompat,
}

impl ValidationKind {
    /// 类别名，用于 CLI `--json` 输出与测试断言。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Range => "range",
            Self::Path => "path",
            Self::ResourceBudget => "resource-budget",
            Self::PlatformCapability => "platform-capability",
            Self::VersionCompat => "version-compat",
        }
    }

    /// 全部类别，供测试断言六类均可达。
    pub const ALL: [Self; 6] = [
        Self::Type,
        Self::Range,
        Self::Path,
        Self::ResourceBudget,
        Self::PlatformCapability,
        Self::VersionCompat,
    ];
}

/// 一条校验问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    /// 类别
    pub kind: ValidationKind,
    /// 键路径
    pub key: String,
    /// 说明
    pub message: String,
}

impl ConfigProblem {
    fn new(kind: ValidationKind, key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind,
            key: key.into(),
            message: message.into(),
        }
    }

    /// 单行摘要。
    pub fn summary(&self) -> String {
        format!("[{}] {}: {}", self.kind.name(), self.key, self.message)
    }
}

/// NonOverridable 严格方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strictness {
    /// `true` 更严格
    TrueIsStrict,
    /// 数值更小更严格
    LowerIsStrict,
}

/// 高风险键（`JPA-05-007` §5.4、`JPA-07-008` §18.1 上层约束）。
///
/// 任何非内置层试图放宽这些键时，装载过程取更严格值并记录一条 [`DowngradeRecord`]。
/// 真正的放宽出口是 `JPA-05-007` §7 的准入/审批流（WP-P1-008），不是配置层。
pub const STRICTNESS_RULES: &[(&str, Strictness)] = &[
    ("production", Strictness::TrueIsStrict),
    ("security.production_guard", Strictness::TrueIsStrict),
    (
        "security.heap_dump_requires_approval",
        Strictness::TrueIsStrict,
    ),
    (
        "security.method_trace_requires_approval",
        Strictness::TrueIsStrict,
    ),
    (
        "security.forbid_unregistered_executor",
        Strictness::TrueIsStrict,
    ),
    (
        "security.forbid_arbitrary_bytecode_modification",
        Strictness::TrueIsStrict,
    ),
    (
        "security.forbid_unbounded_collection",
        Strictness::TrueIsStrict,
    ),
    ("security.forbid_unbounded_task", Strictness::TrueIsStrict),
    ("security.max_online_concurrent", Strictness::LowerIsStrict),
    (
        "budget.diagnostics.max_profile_duration_seconds",
        Strictness::LowerIsStrict,
    ),
    (
        "budget.diagnostics.max_trace_event_rate",
        Strictness::LowerIsStrict,
    ),
    ("budget.max_cpu_workers", Strictness::LowerIsStrict),
    ("storage.immutable_raw", Strictness::TrueIsStrict),
];

/// 一次被降级的覆盖尝试。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DowngradeRecord {
    /// 键
    pub key: String,
    /// 尝试写入的值
    pub attempted: String,
    /// 实际生效的值
    pub effective: String,
    /// 来源层
    pub layer: &'static str,
}

impl DowngradeRecord {
    /// 单行展示。
    pub fn summary(&self) -> String {
        format!(
            "{}: {} 层试图放宽为 {}，实际保持 {}",
            self.key, self.layer, self.attempted, self.effective
        )
    }
}

/// 可读写键清单（单一事实源；与 [`AppConfig`] 的派生键集合由
/// `tests` 中的 `writable_keys_match_struct_fields` 断言保持一致）。
pub const WRITABLE_KEYS: &[&str] = &[
    "log_level",
    "log_dir",
    "data_dir",
    "task_db_path",
    "audit_path",
    "runtime.cpu_workers",
    "runtime.cpu_queue",
    "runtime.blocking_permits",
    "budget.cpu_units",
    "budget.reserved_cpu_units",
    "budget.max_cpu_workers",
    "budget.max_concurrent_tasks",
    "budget.memory.max_process_memory_mb",
    "budget.memory.max_cache_memory_mb",
    "budget.memory.reserved_memory_mb",
    "budget.disk.min_free_space_mb",
    "budget.disk.max_temp_space_mb",
    "budget.pipeline.channel_capacity",
    "budget.pipeline.max_batch_size",
    "budget.pipeline.max_batch_bytes",
    "budget.diagnostics.default_impact_level",
    "budget.diagnostics.max_profile_duration_seconds",
    "budget.diagnostics.max_trace_event_rate",
    "budget.degradation.enabled",
    "budget.degradation.pause_background_on_critical",
    "queue.timeout_secs",
    "queue.boost_window_ms",
    "queue.max_boost_levels",
    "queue.pin_maintenance",
    "system.config_dir",
    "system.cache_dir",
    "system.temp_dir",
    "storage.raw_dir",
    "storage.datasets_dir",
    "storage.index_dir",
    "storage.immutable_raw",
    "storage.max_dataset_mb",
    "log.rotate_by_size",
    "log.max_bytes",
    "log.keep_files",
    "log.redact_extra_keys",
    "log.redact_patterns",
    "log.redact_paths",
    "log.redact_payload",
    "collection.default_duration_secs",
    "collection.max_targets",
    "collection.sample_interval_ms",
    "analysis.cache_enabled",
    "analysis.max_result_rows",
    "analysis.singleton_rules",
    "jvm_connection.allow_attach",
    "jvm_connection.jmx_enabled",
    "jvm_connection.connect_timeout_secs",
    "security.production_guard",
    "security.heap_dump_requires_approval",
    "security.method_trace_requires_approval",
    "security.forbid_unregistered_executor",
    "security.forbid_arbitrary_bytecode_modification",
    "security.forbid_unbounded_collection",
    "security.forbid_unbounded_task",
    "security.max_online_concurrent",
    "agent.enabled",
    "agent.allowed_tools",
    "agent.max_concurrent_calls",
    "production",
];

/// 一次键写入的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetOutcome {
    /// 实际生效的值（已按 NonOverridable 降级）
    pub effective: String,
    /// 若发生降级，记录详情
    pub downgraded: Option<DowngradeRecord>,
}

impl AppConfig {
    /// 读取键的原始值（CLI `config get` 使用，路径类键给绝对路径）。
    pub fn get_key(&self, key: &str) -> Option<String> {
        let value = self.lookup_json(key)?;
        Some(render_scalar(&value))
    }

    /// 读取键的脱敏展示值（Desktop 设置页使用，路径类键不回显绝对路径）。
    pub fn describe_key(&self, key: &str) -> Option<String> {
        let value = self.lookup_json(key)?;
        if is_path_key(key) {
            return Some("<path>".to_string());
        }
        Some(render_scalar(&value))
    }

    /// 按 `WRITABLE_KEYS` 取键的 JSON 原值（内部复用，供严格性比较）。
    fn lookup_json(&self, key: &str) -> Option<serde_json::Value> {
        if key == "schema_version" {
            return None;
        }
        let root = self.as_value();
        if let Some(component) = key.strip_prefix("log.components.") {
            return root
                .pointer(&format!("/log/components/{}", escape_pointer(component)))
                .cloned();
        }
        json_pointer(key).and_then(|pointer| root.pointer(&pointer).cloned())
    }

    /// 写入键（视为用户配置层，仍受 NonOverridable 约束）。
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), JpaError> {
        self.set_from(ConfigLayer::UserFile, key, value).map(|_| ())
    }

    /// 按层写入键。NonOverridable 键（[`STRICTNESS_RULES`]）在任何非内置层只能收紧。
    pub fn set_from(
        &mut self,
        layer: ConfigLayer,
        key: &str,
        raw: &str,
    ) -> Result<SetOutcome, JpaError> {
        if !WRITABLE_KEYS.contains(&key) && !key.starts_with("log.components.") {
            return Err(JpaError::with_kind(
                ErrorKind::InvalidInput,
                format!("不支持的配置键: {key}"),
            )
            .with_operation("config.set")
            .with_exit_code(ExitCode::ConfigError)
            .with_diagnostic("known_keys", WRITABLE_KEYS.join(",")));
        }
        let strictness = STRICTNESS_RULES
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, rule)| *rule);
        let current = self.lookup_json(key);
        let mut attempted = raw.to_string();
        let mut downgraded = None;
        if layer != ConfigLayer::Builtin {
            if let (Some(rule), Some(current_value)) = (strictness, current.as_ref()) {
                if is_looser(rule, current_value, raw) {
                    // 降级为当前（更严格）取值，并记录一条可审计的覆盖尝试
                    attempted = render_scalar(current_value);
                    downgraded = Some(DowngradeRecord {
                        key: key.to_string(),
                        attempted: raw.to_string(),
                        effective: attempted.clone(),
                        layer: layer.name(),
                    });
                }
            }
        }
        let effective = match &downgraded {
            Some(record) => record.effective.clone(),
            None => attempted.clone(),
        };
        let rollback = self.clone();
        self.write_key(key, &effective)?;
        self.sync_aliases();
        if let Err(err) = self.validate() {
            // 校验失败必须回滚：一次被拒的写入不得留下脏状态。
            *self = rollback;
            return Err(err);
        }
        Ok(SetOutcome {
            effective: attempted,
            downgraded,
        })
    }

    /// 真正落到字段：按当前值类型解析输入，再整体反序列化回结构体。
    fn write_key(&mut self, key: &str, raw: &str) -> Result<(), JpaError> {
        let mut root = self.as_value();
        if key.starts_with("log.components.") {
            let component = key.trim_start_matches("log.components.");
            let level = parse_level(raw)?;
            let map = root
                .pointer_mut("/log/components")
                .and_then(|v| v.as_object_mut())
                .ok_or_else(|| unknown_key_error(key))?;
            map.insert(component.to_string(), serde_json::json!(level));
            *self = Self::from_value(root)?;
            return Ok(());
        }
        let pointer = json_pointer(key).ok_or_else(|| unknown_key_error(key))?;
        let current = root
            .pointer(&pointer)
            .cloned()
            .ok_or_else(|| unknown_key_error(key))?;
        let next = coerce(&current, key, raw)?;
        let container = root
            .pointer_mut(&pointer)
            .ok_or_else(|| unknown_key_error(key))?;
        *container = next;
        *self = Self::from_value(root)?;
        Ok(())
    }

    /// 保持 `production` 与 `security.production_guard` 同步（任一为真即视为生产模式）。
    fn sync_aliases(&mut self) {
        if self.production || self.security.production_guard {
            self.production = true;
            self.security.production_guard = true;
        }
    }

    /// 由结构体派生的全部叶子键（不含 `schema_version` 与 `log.components` 动态子键），
    /// 供测试断言 [`WRITABLE_KEYS`] 没有漏项。
    pub fn derived_keys() -> Vec<String> {
        let root = Self::default().as_value();
        let mut out = Vec::new();
        walk_leaves(&root, "", &mut out);
        out.sort();
        out
    }

    /// 落盘为 JSON（带 schema_version）。
    pub fn save(&self, path: &Path) -> Result<(), JpaError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                JpaError::with_kind(ErrorKind::StorageFailure, "无法创建配置目录")
                    .with_operation("config.save")
                    .with_target(parent.display().to_string())
                    .with_exit_code(ExitCode::ConfigError)
                    .with_cause(err)
            })?;
        }
        let text = match path.extension().and_then(|ext| ext.to_str()) {
            Some("toml") => toml::to_string_pretty(self).map_err(|err| {
                JpaError::with_kind(ErrorKind::InternalFailure, "配置序列化失败(TOML)")
                    .with_operation("config.save")
                    .with_exit_code(ExitCode::ConfigError)
                    .with_cause(err)
            })?,
            _ => serde_json::to_string_pretty(self).map_err(|err| {
                JpaError::with_kind(ErrorKind::InternalFailure, "配置序列化失败")
                    .with_operation("config.save")
                    .with_exit_code(ExitCode::ConfigError)
                    .with_cause(err)
            })?,
        };
        std::fs::write(path, text).map_err(|err| {
            JpaError::with_kind(ErrorKind::StorageFailure, "无法写入配置文件")
                .with_operation("config.save")
                .with_target(path.display().to_string())
                .with_exit_code(ExitCode::ConfigError)
                .with_cause(err)
        })
    }
}

/// 一条装载记录：某层是否生效、来源是什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerRecord {
    /// 层名
    pub layer: &'static str,
    /// 来源描述（路径或变量名，不含取值）
    pub origin: String,
    /// 该层是否实际参与了合并
    pub applied: bool,
    /// 说明（跳过原因、迁移结果等）
    pub note: Option<String>,
}

impl LayerRecord {
    /// 单行展示，包含【来源】以满足 `JPA-07-001` §16.2 的「逐层来源可观测」。
    pub fn summary(&self) -> String {
        let state = if self.applied { "生效" } else { "跳过" };
        match &self.note {
            Some(note) => format!("{} [{}] {} — {}", self.layer, state, self.origin, note),
            None => format!("{} [{}] {}", self.layer, state, self.origin),
        }
    }
}

/// 文件层来源指定，便于测试注入且不依赖进程环境变量。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigSources {
    /// 用户级配置文件
    pub user_file: Option<PathBuf>,
    /// 项目级配置文件
    pub project_file: Option<PathBuf>,
}

/// 装载结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    /// 合并后的配置
    pub config: AppConfig,
    /// 逐层装载记录
    pub layers: Vec<LayerRecord>,
    /// 实际使用的最后一个配置文件（保留 P1 首轮字段）
    pub file: Option<PathBuf>,
    /// 实际使用的全部配置文件（按优先级升序）
    pub files: Vec<PathBuf>,
    /// 被 NonOverridable 拦下的覆盖尝试
    pub downgrades: Vec<DowngradeRecord>,
    /// 每个可写键最终由哪一层决定（`jpa config show --sources`）
    pub origins: BTreeMap<String, &'static str>,
}

impl LoadedConfig {
    /// 被采纳的层数量。
    pub fn applied_layers(&self) -> usize {
        self.layers.iter().filter(|l| l.applied).count()
    }

    /// `jpa config show --sources` 的行集合。
    pub fn source_lines(&self) -> Vec<String> {
        self.layers.iter().map(LayerRecord::summary).collect()
    }
}

/// 环境变量 → 配置键绑定（键名取 `JPA-07-007` §18.2）。仅登记变量名，取值不进入诊断输出。
pub const ENVIRONMENT_BINDINGS: &[(&str, &str)] = &[
    ("log_level", "JPA_LOG_LEVEL"),
    ("log_dir", "JPA_LOG_DIR"),
    ("data_dir", "JPA_DATA_DIR"),
    ("task_db_path", "JPA_TASK_DB"),
    ("audit_path", "JPA_AUDIT_PATH"),
    ("runtime.cpu_workers", "JPA_CPU_WORKERS"),
    ("budget.cpu_units", "JPA_BUDGET_CPU"),
    ("production", "JPA_PRODUCTION"),
    ("system.cache_dir", "JPA_CACHE_DIR"),
    ("system.temp_dir", "JPA_TEMP_DIR"),
];

/// 配置文件候选路径，按「用户级在前、项目级在后」排列（兼容 P1 首轮签名）。
pub fn config_file_candidates() -> Vec<PathBuf> {
    let sources = layer_candidates_from_env();
    let mut out = Vec::new();
    if let Some(path) = sources.user_file {
        out.push(path);
    }
    if let Some(path) = sources.project_file {
        out.push(path);
    }
    out
}

/// 由环境变量与默认目录推导文件层来源。
pub fn layer_candidates_from_env() -> ConfigSources {
    layer_candidates_for(None)
}

/// 同上，但额外接受一个**显式数据目录**（入口层的 `--data-dir`）。
///
/// 它必须参与读侧候选，否则写读不对称：`set_config` 在装载未命中文件时把配置
/// 落到 `<data_dir>/config.json`（`service.rs` 里的 `config_file` fallback），而
/// 原 `layer_candidates_from_env()` 只看 `~/.jpa` 与项目目录——便携实例里
/// `jpa config set` 报成功、文件确实在盘上，下一个进程却从不读它。
/// 优先级：`JPA_CONFIG` 显式文件 > 显式数据目录 > `~/.jpa` > 项目目录（后者不挪）。
/// `JPA_CONFIG` 仍然最高——它是用户逐次指名单文件的出口，不能被覆盖。
pub fn layer_candidates_for(explicit_data_dir: Option<&Path>) -> ConfigSources {
    let explicit = std::env::var_os("JPA_CONFIG").map(PathBuf::from);
    let config_dir = std::env::var_os("JPA_CONFIG_DIR")
        .or_else(|| std::env::var_os("JPA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| default_home().join(".jpa"));
    let user_file = explicit.or_else(|| {
        let homes: Vec<PathBuf> = match explicit_data_dir {
            Some(dir) => vec![dir.to_path_buf(), config_dir],
            None => vec![config_dir],
        };
        homes
            .iter()
            .flat_map(|home| {
                ["config.toml", "config.json"]
                    .iter()
                    .map(move |name| home.join(name))
            })
            .find(|path| path.is_file())
    });
    let project_file = ["jpa.config.toml", "jpa.config.json"]
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file());
    ConfigSources {
        user_file,
        project_file,
    }
}

/// 按五层顺序装载配置（环境变量参与）。
pub fn load(cli_overrides: &[(&str, &str)]) -> Result<LoadedConfig, JpaError> {
    load_from(&layer_candidates_from_env(), cli_overrides)
}

/// 带显式数据目录的装载入口：入口层的 `--data-dir` 必须走这条，
/// 才能让「写进去的配置」与「下一个进程读到的配置」是同一个文件。
pub fn load_for_data_dir(
    cli_overrides: &[(&str, &str)],
    explicit_data_dir: Option<&Path>,
) -> Result<LoadedConfig, JpaError> {
    load_from(&layer_candidates_for(explicit_data_dir), cli_overrides)
}

/// 显式指定文件层的装载入口，测试与嵌入式场景使用（环境变量仍取进程真实值）。
pub fn load_from(
    sources: &ConfigSources,
    cli_overrides: &[(&str, &str)],
) -> Result<LoadedConfig, JpaError> {
    load_with_env(sources, cli_overrides, |var| std::env::var(var).ok())
}

/// 把环境变量读取也抽成参数，使优先级测试不依赖进程全局状态（可并行、可重复）。
pub fn load_with_env(
    sources: &ConfigSources,
    cli_overrides: &[(&str, &str)],
    env: impl Fn(&str) -> Option<String>,
) -> Result<LoadedConfig, JpaError> {
    let mut config = AppConfig::default();
    let mut layers = vec![LayerRecord {
        layer: ConfigLayer::Builtin.name(),
        origin: "内置默认（含系统安全约束与资源上限）".to_string(),
        applied: true,
        note: Some(format!(
            "schema_version={SCHEMA_VERSION}, strict_keys={}",
            STRICTNESS_RULES.len()
        )),
    }];
    let mut files = Vec::new();
    let mut downgrades = Vec::new();
    let mut origins: BTreeMap<String, &'static str> = WRITABLE_KEYS
        .iter()
        .map(|key| ((*key).to_string(), ConfigLayer::Builtin.name()))
        .collect();

    for (layer, path) in [
        (ConfigLayer::UserFile, sources.user_file.as_ref()),
        (ConfigLayer::ProjectFile, sources.project_file.as_ref()),
    ] {
        let name = layer.name();
        match path {
            None => layers.push(LayerRecord {
                layer: name,
                origin: format!("{} 层未提供文件", name),
                applied: false,
                note: None,
            }),
            Some(path) => {
                let before = config.as_value();
                match read_layer_file(layer, path, &mut config, &mut downgrades) {
                    Ok(notes) => {
                        record_key_origins(&before, &config, layer.name(), &mut origins);
                        let note = if notes.is_empty() {
                            "已叠加".to_string()
                        } else {
                            notes.join("; ")
                        };
                        layers.push(LayerRecord {
                            layer: name,
                            origin: path.display().to_string(),
                            applied: true,
                            note: Some(note),
                        });
                        files.push(path.clone());
                    }
                    Err(err) => layers.push(LayerRecord {
                        layer: name,
                        origin: path.display().to_string(),
                        applied: false,
                        note: Some(err.to_string()),
                    }),
                }
            }
        }
    }

    // 环境变量层
    let before = config.as_value();
    let mut env_applied = Vec::new();
    for (key, var) in ENVIRONMENT_BINDINGS {
        if let Some(value) = env(var) {
            let outcome = config
                .set_from(ConfigLayer::Env, key, &value)
                .map_err(|err| {
                    err.with_operation("config.env")
                        .with_diagnostic("variable", (*var).to_string())
                })?;
            if let Some(record) = outcome.downgraded {
                downgrades.push(record);
            }
            // 只记录变量名，不记录取值（JPA-02-002 §21.2）
            env_applied.push((*var).to_string());
        }
    }
    layers.push(LayerRecord {
        layer: ConfigLayer::Env.name(),
        origin: "JPA_* 环境变量".to_string(),
        applied: !env_applied.is_empty(),
        note: if env_applied.is_empty() {
            None
        } else {
            Some(env_applied.join(","))
        },
    });
    record_key_origins(&before, &config, ConfigLayer::Env.name(), &mut origins);

    // CLI 层
    let before = config.as_value();
    for (key, value) in cli_overrides {
        let outcome = config
            .set_from(ConfigLayer::Cli, key, value)
            .map_err(|err| {
                err.with_operation("config.cli")
                    .with_diagnostic("key", (*key).to_string())
            })?;
        if let Some(record) = outcome.downgraded {
            downgrades.push(record);
        }
    }
    layers.push(LayerRecord {
        layer: ConfigLayer::Cli.name(),
        origin: format!("{} 个 flag", cli_overrides.len()),
        applied: !cli_overrides.is_empty(),
        note: None,
    });
    record_key_origins(&before, &config, ConfigLayer::Cli.name(), &mut origins);

    config.validate()?;
    Ok(LoadedConfig {
        config,
        layers,
        file: files.last().cloned(),
        files,
        downgrades,
        origins,
    })
}

/// 比较某层应用前后的 JSON，把发生变化的键归到该层。被 NonOverridable 降级回
/// 原值的键不会计入，因此「来源」始终等于「实际生效的那一层」。
fn record_key_origins(
    before: &serde_json::Value,
    after: &AppConfig,
    layer: &'static str,
    origins: &mut BTreeMap<String, &'static str>,
) {
    let after = after.as_value();
    for key in WRITABLE_KEYS {
        let pointer = match json_pointer(key) {
            Some(pointer) => pointer,
            None => continue,
        };
        if before.pointer(&pointer) != after.pointer(&pointer) {
            origins.insert((*key).to_string(), layer);
        }
    }
}

/// 读取单层文件并叠加到 `config`。返回迁移说明。
fn read_layer_file(
    layer: ConfigLayer,
    path: &Path,
    config: &mut AppConfig,
    downgrades: &mut Vec<DowngradeRecord>,
) -> Result<Vec<String>, JpaError> {
    let text = std::fs::read_to_string(path).map_err(|err| {
        JpaError::with_kind(ErrorKind::StorageFailure, "无法读取配置文件")
            .with_operation("config.load")
            .with_target(path.display().to_string())
            .with_exit_code(ExitCode::ConfigError)
            .with_cause(err)
    })?;
    let mut value = parse_config_text(&text, path)?;
    let notes = migrate(&mut value)?;
    // 未知键在这一行被拒（deny_unknown_fields），不会静默丢弃
    serde_json::from_value::<AppConfig>(value.clone()).map_err(|err| {
        // 必须把 serde 报出的字段名带进摘要，否则用户不知道是哪个键触发了 deny_unknown_fields。
        JpaError::with_kind(
            ErrorKind::InvalidInput,
            format!("配置文件字段不受支持: {err}"),
        )
        .with_operation("config.load")
        .with_target(path.display().to_string())
        .with_exit_code(ExitCode::ConfigError)
        .with_cause(err)
    })?;
    let mut merged = config.as_value();
    json_merge(&mut merged, &value);
    let mut next = AppConfig::from_value(merged)?;
    // 文件层同样受 NonOverridable 约束（JPA-07-008 §18.1）
    let original = config.clone();
    for (key, rule) in STRICTNESS_RULES {
        if let (Some(before), Some(after)) = (original.lookup_json(key), next.lookup_json(key)) {
            if rule == &Strictness::TrueIsStrict
                && before == serde_json::json!(true)
                && after == serde_json::json!(false)
            {
                next.set(key, "true")?;
                downgrades.push(DowngradeRecord {
                    key: (*key).to_string(),
                    attempted: "false".to_string(),
                    effective: "true".to_string(),
                    layer: layer.name(),
                });
            } else if rule == &Strictness::LowerIsStrict {
                // 数值越小越严格：文件层抬高上限才需降级，主动调低属于收紧。
                let before_v = before.as_u64().unwrap_or(u64::MAX);
                let after_v = after.as_u64().unwrap_or(u64::MAX);
                if after_v > before_v {
                    next.set_number(key, before_v)?;
                    downgrades.push(DowngradeRecord {
                        key: (*key).to_string(),
                        attempted: after_v.to_string(),
                        effective: before_v.to_string(),
                        layer: layer.name(),
                    });
                }
            }
        }
    }
    *config = next;
    Ok(notes)
}

/// NonOverridable 键的数值降级（避免为一条规则拼字符串）。
impl AppConfig {
    fn set_number(&mut self, key: &str, value: u64) -> Result<(), JpaError> {
        self.write_key(key, &value.to_string())?;
        self.sync_aliases();
        self.validate()
    }
}

/// 按扩展名解析配置文本（`JPA-07-007` §18.1 允许 TOML 或 JSON）。
fn parse_config_text(text: &str, path: &Path) -> Result<serde_json::Value, JpaError> {
    if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
        let doc: toml::Value = toml::from_str(text).map_err(|err| {
            JpaError::with_kind(ErrorKind::InvalidInput, "配置文件不是合法 TOML")
                .with_operation("config.load")
                .with_target(path.display().to_string())
                .with_exit_code(ExitCode::ConfigError)
                .with_cause(err)
        })?;
        serde_json::to_value(doc).map_err(|err| {
            JpaError::with_kind(ErrorKind::InternalFailure, "TOML 转 JSON 失败")
                .with_operation("config.load")
                .with_exit_code(ExitCode::ConfigError)
                .with_cause(err)
        })
    } else {
        serde_json::from_str(text).map_err(|err| {
            JpaError::with_kind(ErrorKind::InvalidInput, "配置文件不是合法 JSON")
                .with_operation("config.load")
                .with_target(path.display().to_string())
                .with_exit_code(ExitCode::ConfigError)
                .with_cause(err)
        })
    }
}

/// 版本迁移钩子：v0（P1 首轮那种无版本号文件）→ v1 → v2 → v3。
pub fn migrate(value: &mut serde_json::Value) -> Result<Vec<String>, JpaError> {
    let mut notes = Vec::new();
    if !value.is_object() {
        return Err(unknown_key_error("<root>"));
    }
    let found = value
        .get("schema_version")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if found > u64::from(SCHEMA_VERSION) {
        return Err(JpaError::with_kind(
            ErrorKind::UnsupportedVersion,
            format!("配置 schema_version {found} 高于程序支持版本 {SCHEMA_VERSION}"),
        )
        .with_operation("config.migrate")
        .with_exit_code(ExitCode::ConfigError));
    }
    if found < 1 {
        // v0：P1 之前流传的四个废弃键 + 无版本号。逐个搬移而不是静默丢弃。
        let mut remapped = 0;
        let mut conflicts = Vec::new();
        for (old, new) in DEPRECATED_KEYS {
            let Some(raw) = value
                .as_object_mut()
                .ok_or_else(|| unknown_key_error("<root>"))?
                .remove(old)
            else {
                continue;
            };
            if value
                .pointer(&format!("/{}", new.replace('.', "/")))
                .is_some()
            {
                // 新旧键同时出现时以显式的新键为准，废弃键丢弃但必须记录，不得沉默。
                conflicts.push(format!("{old}→{new}"));
                continue;
            }
            let mapped = if old == "verbose" {
                serde_json::json!(match raw.as_bool() {
                    Some(true) => "debug".to_string(),
                    Some(false) => "info".to_string(),
                    None => raw.as_str().unwrap_or("info").to_string(),
                })
            } else {
                raw
            };
            set_pointer(value, new, mapped)?;
            remapped += 1;
        }
        if remapped > 0 {
            // 没东西可搬时不要记一条「重映射 0 个」的噪声，否则 `config show` 每一层都脏。
            notes.push(format!("v0→v1: 重映射 {remapped} 个废弃键"));
        }
        if !conflicts.is_empty() {
            notes.push(format!(
                "v0→v1: 丢弃与新键冲突的废弃键 {}",
                conflicts.join(",")
            ));
        }
    }
    if found < u64::from(SCHEMA_VERSION) {
        notes.push(format!(
            "v{found}→v{SCHEMA_VERSION}: 补齐内置默认段（system/storage/log/budget 等）"
        ));
    }
    value
        .as_object_mut()
        .ok_or_else(|| unknown_key_error("<root>"))?
        .insert(
            "schema_version".to_string(),
            serde_json::json!(SCHEMA_VERSION),
        );
    Ok(notes)
}

/// v0 → v1 的废弃键映射（键名来自 P1 首轮之前的历史配置形态）。
const DEPRECATED_KEYS: [(&str, &str); 4] = [
    ("thread_pool_size", "runtime.cpu_workers"),
    ("verbose", "log_level"),
    ("db_path", "task_db_path"),
    ("max_memory_mb", "budget.memory.max_process_memory_mb"),
];

/// 按点分键写入 JSON，必要时自动补齐中间对象（供 [`migrate`] 的 v0 重映射使用）。
fn set_pointer(
    value: &mut serde_json::Value,
    key: &str,
    mapped: serde_json::Value,
) -> Result<(), JpaError> {
    let segments: Vec<&str> = key.split('.').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err(unknown_key_error(key));
    }
    let mut node = value;
    for segment in &segments[..segments.len() - 1] {
        let Some(map) = node.as_object_mut() else {
            return Err(unknown_key_error(key));
        };
        node = map
            .entry(*segment)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    }
    let leaf = segments[segments.len() - 1];
    node.as_object_mut()
        .ok_or_else(|| unknown_key_error(key))?
        .insert(leaf.to_string(), mapped);
    Ok(())
}

/// 深度合并：`extra` 覆盖 `base` 的同名叶子，对象递归、数组与标量整体替换。
fn json_merge(base: &mut serde_json::Value, extra: &serde_json::Value) {
    let (Some(base_obj), Some(extra_obj)) = (base.as_object_mut(), extra.as_object()) else {
        return;
    };
    for (key, value) in extra_obj {
        match base_obj.get_mut(key) {
            Some(slot) if slot.is_object() && value.is_object() => json_merge(slot, value),
            _ => {
                base_obj.insert(key.clone(), value.clone());
            }
        }
    }
}

/// 点分键 → JSON Pointer。任一段为空即视为非法键。
fn json_pointer(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(key.len() + 4);
    for segment in key.split('.') {
        if segment.is_empty() {
            return None;
        }
        out.push('/');
        out.push_str(&escape_pointer(segment));
    }
    Some(out)
}

fn escape_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn is_path_key(key: &str) -> bool {
    key.ends_with("_dir") || key.ends_with("_path") || key == "log_dir"
}

fn unknown_key_error(key: &str) -> JpaError {
    JpaError::with_kind(ErrorKind::InvalidInput, format!("不支持的配置键: {key}"))
        .with_operation("config.set")
        .with_exit_code(ExitCode::ConfigError)
        .with_diagnostic("known_keys", WRITABLE_KEYS.join(","))
}

fn parse_level(raw: &str) -> Result<String, JpaError> {
    let level = raw.trim().to_ascii_lowercase();
    if matches!(
        level.as_str(),
        "trace" | "debug" | "info" | "warn" | "error"
    ) {
        Ok(level)
    } else {
        Err(
            JpaError::with_kind(ErrorKind::InvalidInput, format!("日志级别非法: {level}"))
                .with_operation("config.set")
                .with_exit_code(ExitCode::ConfigError),
        )
    }
}

/// 按当前值的 JSON 类型解析输入。类型不符归入 [`ValidationKind::Type`]。
fn coerce(
    current: &serde_json::Value,
    key: &str,
    raw: &str,
) -> Result<serde_json::Value, JpaError> {
    let bad = |message: String| -> JpaError {
        JpaError::with_kind(
            ErrorKind::InvalidInput,
            format!("{key} 取值非法: {message}"),
        )
        .with_operation("config.set")
        .with_exit_code(ExitCode::ConfigError)
    };
    let text = raw.trim();
    match current {
        serde_json::Value::Bool(_) => match text.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(serde_json::json!(true)),
            "0" | "false" | "no" | "off" => Ok(serde_json::json!(false)),
            other => Err(bad(format!("需要布尔值，收到 {other}"))),
        },
        serde_json::Value::Number(number) => {
            if number.is_u64() || number.is_i64() {
                let trimmed = text.strip_suffix(['K', 'M', 'G']).unwrap_or(text);
                let value: i128 = trimmed
                    .parse()
                    .map_err(|err: std::num::ParseIntError| bad(err.to_string()))?;
                let floor = if number.is_u64() { 0 } else { i64::MIN as i128 };
                if value < floor {
                    return Err(bad(format!("取值 {value} 低于下限 {floor}")));
                }
                Ok(serde_json::json!(value))
            } else {
                let value: f64 = text
                    .parse()
                    .map_err(|err: std::num::ParseFloatError| bad(err.to_string()))?;
                Ok(serde_json::json!(value))
            }
        }
        serde_json::Value::String(_) => Ok(serde_json::json!(text)),
        serde_json::Value::Array(items) => {
            let parsed: Vec<String> = text
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(|item| item.to_string())
                .collect();
            if let Some(first) = items.first() {
                if !first.is_string() {
                    return Err(bad("只支持字符串数组型配置".to_string()));
                }
            }
            Ok(serde_json::json!(parsed))
        }
        other => Err(bad(format!("该键不是标量，不支持直接写入（{other}）"))),
    }
}

/// 判断输入是否比当前值更宽松。
fn is_looser(rule: Strictness, current: &serde_json::Value, raw: &str) -> bool {
    let text = raw.trim().to_ascii_lowercase();
    match rule {
        Strictness::TrueIsStrict => {
            let relaxed = matches!(text.as_str(), "false" | "0" | "no" | "off");
            relaxed && current.as_bool().unwrap_or(true)
        }
        Strictness::LowerIsStrict => {
            // 「数值更小更严格」：任何层试图**抬高**上限才是放宽，必须降级。
            let Some(current_value) = current.as_u64() else {
                return false;
            };
            let Ok(incoming) = text
                .strip_suffix(['K', 'M', 'G'])
                .unwrap_or(text.as_str())
                .parse::<u64>()
            else {
                return false;
            };
            incoming > current_value
        }
    }
}

fn render_scalar(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Bool(flag) => flag.to_string(),
        serde_json::Value::Number(number) => number.to_string(),
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(render_scalar)
            .collect::<Vec<_>>()
            .join(","),
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(key, value)| format!("{key}={}", render_scalar(value)))
            .collect::<Vec<_>>()
            .join(" "),
        serde_json::Value::Null => String::new(),
    }
}

/// 收集结构体中的全部叶子键；对象递归，数组与标量视为叶子。
fn walk_leaves(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                // 动态 map（组件级日志开关）没有固定键名，不参与清单比对
                if path.starts_with("log.components")
                    && child.is_object()
                    && !child.as_object().is_some_and(|m| !m.is_empty())
                {
                    continue;
                }
                if path == "schema_version" {
                    continue;
                }
                walk_leaves(child, &path, out);
            }
        }
        _ => out.push(prefix.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量是进程级全局，改动它的用例必须串行。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn scoped(dir: &std::path::Path) -> AppConfig {
        let config = AppConfig::with_all_dirs(dir);
        config.validate().expect("默认目录组合必须自洽");
        config
    }

    #[test]
    fn defaults_are_self_consistent() {
        let config = AppConfig::default();
        assert!(
            config.validate_report().is_empty(),
            "默认值不应触发任何检查: {}",
            join_problems(&config.validate_report())
        );
        assert_eq!(config.schema_version, SCHEMA_VERSION);
    }

    /// 版本兼容：受支持集内（含 v0/v1/v2 遗留形态）必须放行，集外必须报错。
    /// 注：`MIN_SUPPORTED_VERSION = 0` 使「过低」方向在本区间内不可触发（v0 会被
    /// [`migrate`] 自动升级），真正的守护是受支持集不得静默漂移。
    #[test]
    fn version_compat_rejects_unsupported_versions() {
        assert_eq!(
            AppConfig::supported_versions(),
            vec![MIN_SUPPORTED_VERSION, 1, 2, SCHEMA_VERSION],
            "schema_version 集合变了必须同步补 migrate 分支"
        );
        let dir = tempfile::tempdir().unwrap();
        for version in [MIN_SUPPORTED_VERSION, 1, 2, SCHEMA_VERSION] {
            let mut config = scoped(dir.path());
            config.schema_version = version;
            assert!(
                !config
                    .validate_report()
                    .iter()
                    .any(|p| p.kind == ValidationKind::VersionCompat),
                "版本 {version} 在受支持集内，不应报错"
            );
        }
        for version in [SCHEMA_VERSION + 1, 99] {
            let mut config = scoped(dir.path());
            config.schema_version = version;
            let problems = config.validate_report();
            assert!(
                problems
                    .iter()
                    .any(|p| p.kind == ValidationKind::VersionCompat),
                "版本 {version} 必须触发版本兼容检查"
            );
        }
    }

    /// **M4 跨项目化**：换项目 = 换 `./jpa.config.json`，不重编译。
    /// 本用例钉的是「项目级文件确实能把规则送进 `analysis.singleton_rules`」，
    /// 以及 `config show --sources` 能把它归到 project 层（否则用户无法知道
    /// 自己改的文件到底有没有被读）。
    #[test]
    fn a_project_layer_file_supplies_singleton_rules() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("jpa.config.json");
        std::fs::write(
            &project_path,
            serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "analysis": {
                    "singleton_rules": [
                        "org.redisson.Redisson=4",
                        "!com.zaxxer.hikari.HikariDataSource=16"
                    ]
                }
            })
            .to_string(),
        )
        .unwrap();
        let loaded = load_with_env(
            &ConfigSources {
                user_file: None,
                project_file: Some(project_path),
            },
            &[],
            |_| None,
        )
        .expect("合法规则文件必须装载成功");
        assert_eq!(
            loaded.config.analysis.singleton_rules,
            vec![
                "org.redisson.Redisson=4",
                "!com.zaxxer.hikari.HikariDataSource=16"
            ]
        );
        assert_eq!(
            loaded
                .origins
                .get("analysis.singleton_rules")
                .copied()
                .unwrap_or("builtin"),
            "project",
            "来源层必须可观测，否则用户改的文件是否生效无从得知"
        );
    }

    /// 数组不是追加而是整层替换（`json_merge` 的既有语义）。不钉这一条，
    /// 用户会以为项目级写一条就能在用户级后面“再加一条”，而实际上整段换了。
    #[test]
    fn a_project_layer_array_replaces_the_user_layer() {
        let dir = tempfile::tempdir().unwrap();
        let user_path = dir.path().join("user.json");
        let project_path = dir.path().join("project.json");
        std::fs::write(
            &user_path,
            serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "analysis": {"singleton_rules": ["com.user.OnlyOne=2"]}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            &project_path,
            serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "analysis": {"singleton_rules": ["org.project.OnlyOne=6"]}
            })
            .to_string(),
        )
        .unwrap();
        let loaded = load_with_env(
            &ConfigSources {
                user_file: Some(user_path),
                project_file: Some(project_path),
            },
            &[],
            |_| None,
        )
        .expect("两层规则文件必须装载成功");
        assert_eq!(
            loaded.config.analysis.singleton_rules,
            vec!["org.project.OnlyOne=6"],
            "数组必须整层替换：既不得追加到用户层后面，也不得退回内置默认"
        );
    }

    /// 坏规则必须在装载期就被拒：拖到分析期报错，用户要跑完整份 hprof 才知道
    /// 某一条写错了；静默丢弃更糟——他会以为规则已生效。
    #[test]
    fn a_malformed_rule_in_a_config_file_is_a_validation_problem() {
        let dir = tempfile::tempdir().unwrap();
        // 接口名堆里没有档：语法合法，但它是 `dead_rules` 要管的事，不是装载期。
        // 这里只拒绝「语法本身不成立」的三条。
        for bad in ["org.foo.Bar", "org.foo.Bar=0", "[Lorg.foo.Bar;=4"] {
            let mut config = scoped(dir.path());
            config.analysis.singleton_rules = vec![bad.to_string()];
            let problems = config.validate_report();
            assert!(
                problems.iter().any(|p| {
                    p.kind == ValidationKind::Type && p.key == "analysis.singleton_rules"
                }),
                "规则 `{bad}` 必须产生装载期校验问题，实得 {}",
                join_problems(&problems)
            );
            assert!(
                config.validate().is_err(),
                "规则 `{bad}` 不得被 `validate()` 放行"
            );
        }
        // 写入路径同样拒：`set` 失败必须回滚，不能留下脏状态。
        let mut config = scoped(dir.path());
        let before = config.analysis.singleton_rules.clone();
        assert!(config
            .set("analysis.singleton_rules", "org.foo.Bar")
            .is_err());
        assert_eq!(
            config.analysis.singleton_rules, before,
            "被拒的写入不得改变配置"
        );
        // 而 `--set` 的逗号切分使多规则可一次写入（数组入口免费可得）。
        let mut config = scoped(dir.path());
        config
            .set(
                "analysis.singleton_rules",
                "org.redisson.Redisson=4,io.netty.util.HashedWheelTimer=2",
            )
            .expect("两条合法规则必须写得进");
        assert_eq!(config.analysis.singleton_rules.len(), 2);
        assert!(
            config
                .get_key("analysis.singleton_rules")
                .unwrap_or_default()
                .contains("org.redisson.Redisson=4"),
            "回显里必须看得见已生效的规则"
        );
    }

    #[test]
    fn writable_keys_match_struct_fields() {
        let mut derived = AppConfig::derived_keys();
        derived.sort();
        derived.dedup();
        let mut declared = WRITABLE_KEYS
            .iter()
            .map(|k| (*k).to_string())
            .collect::<Vec<_>>();
        declared.sort();
        let missing: Vec<&str> = derived
            .iter()
            .filter(|key| !declared.iter().any(|declared| declared == *key))
            .map(String::as_str)
            .collect();
        let extra: Vec<&str> = declared
            .iter()
            .filter(|key| !derived.iter().any(|derived| derived == *key))
            .map(String::as_str)
            .collect();
        assert!(
            missing.is_empty(),
            "WRITABLE_KEYS 漏掉结构体字段: {missing:?}"
        );
        assert!(
            extra.is_empty(),
            "WRITABLE_KEYS 含结构体不存在的键: {extra:?}"
        );
    }

    #[test]
    fn every_writable_key_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        for key in WRITABLE_KEYS {
            let current = config
                .get_key(key)
                .unwrap_or_else(|| panic!("{key} 缺少读取分支"));
            config
                .set(key, &current)
                .unwrap_or_else(|err| panic!("{key} 回写自身失败: {err}"));
        }
    }

    #[test]
    fn project_file_wins_over_user_file() {
        let dir = tempfile::tempdir().unwrap();
        // 真实分层配置只写局部覆盖，这里故意用部分文档验证深合并：
        // 项目级未出现的键必须保留用户级取值，而不是退回内置默认。
        let user_path = dir.path().join("user.json");
        let project_path = dir.path().join("project.json");
        std::fs::write(
            &user_path,
            serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "log_level": "warn",
                "budget": {"cpu_units": 3}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            &project_path,
            serde_json::json!({"schema_version": SCHEMA_VERSION, "log_level": "debug"}).to_string(),
        )
        .unwrap();
        let sources = ConfigSources {
            user_file: Some(user_path),
            project_file: Some(project_path),
        };
        let loaded = load_with_env(&sources, &[], |_| None).unwrap();
        assert_eq!(loaded.config.log_level, "debug", "项目级必须压过用户级");
        assert_eq!(loaded.config.budget.cpu_units, 3, "用户级独有值必须保留");
        assert_eq!(loaded.files.len(), 2);
        assert!(loaded.layers.iter().filter(|l| l.applied).count() >= 3);
    }

    #[test]
    fn env_wins_over_files_and_cli_wins_over_env() {
        let dir = tempfile::tempdir().unwrap();
        let mut user = scoped(dir.path());
        user.log_level = "warn".to_string();
        user.runtime.cpu_workers = 2;
        let user_path = dir.path().join("user.json");
        user.save(&user_path).unwrap();
        // 环境变量以注入方式提供，不碰进程全局状态，因此本测试可与其他测试并行。
        let env = |var: &str| match var {
            "JPA_LOG_LEVEL" => Some("error".to_string()),
            "JPA_CPU_WORKERS" => Some("3".to_string()),
            _ => None,
        };
        let loaded = load_with_env(
            &ConfigSources {
                user_file: Some(user_path),
                project_file: None,
            },
            &[("log_level", "debug")],
            env,
        )
        .unwrap();
        assert_eq!(loaded.config.log_level, "debug", "CLI 必须压过环境变量");
        assert_eq!(loaded.config.runtime.cpu_workers, 3, "环境变量必须压过文件");
        let record = loaded
            .layers
            .iter()
            .find(|l| l.layer == "env")
            .expect("必须有 env 层记录");
        assert!(record.applied);
        assert_eq!(
            record.note.as_deref(),
            Some("JPA_LOG_LEVEL,JPA_CPU_WORKERS")
        );
        // 逐层来源可观测：键必须归到实际让它生效的那一层（JPA-07-001 §16.2）
        assert_eq!(
            loaded.origins.get("runtime.cpu_workers").copied(),
            Some("env")
        );
        assert_eq!(loaded.origins.get("log_level").copied(), Some("cli"));
        assert_eq!(
            loaded.origins.get("queue.timeout_secs").copied(),
            Some("builtin")
        );
    }

    #[test]
    fn unknown_key_in_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user.json");
        std::fs::write(
            &path,
            serde_json::json!({"schema_version": 2, "log_level": "info", "secret_keys": ["x"]})
                .to_string(),
        )
        .unwrap();
        let mut config = scoped(dir.path());
        let mut downgrades = Vec::new();
        let err = read_layer_file(ConfigLayer::UserFile, &path, &mut config, &mut downgrades)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert_eq!(err.exit_code(), ExitCode::ConfigError);
        assert!(
            err.to_string().contains("secret_keys"),
            "错误必须点出未知键: {err}"
        );
    }

    #[test]
    fn deprecated_v0_keys_are_remapped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "thread_pool_size": 5,
                "verbose": true,
                "db_path": "/tmp/jpa-legacy.sqlite3",
                "max_memory_mb": 1024
            })
            .to_string(),
        )
        .unwrap();
        let mut config = scoped(dir.path());
        let mut downgrades = Vec::new();
        let notes =
            read_layer_file(ConfigLayer::UserFile, &path, &mut config, &mut downgrades).unwrap();
        assert!(notes
            .iter()
            .any(|n| n.starts_with("v0→v1: 重映射 4 个废弃键")));
        assert_eq!(config.runtime.cpu_workers, 5);
        assert_eq!(config.log_level, "debug", "verbose=true 必须映射成 debug");
        assert_eq!(config.budget.memory.max_process_memory_mb, 1024);
        assert_eq!(config.schema_version, SCHEMA_VERSION);
    }

    /// 计划 §1：迁移钩子必须覆盖仓库里真实的旧版本文件，而不只是内联 JSON。
    #[test]
    fn v0_fixture_from_disk_migrates_to_current_schema() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/config/v0.toml");
        let mut config = AppConfig::default();
        let mut downgrades = Vec::new();
        let notes = read_layer_file(ConfigLayer::UserFile, &path, &mut config, &mut downgrades)
            .expect("v0 fixture 必须可装载");
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("v0→v1: 重映射 2 个废弃键")),
            "实际迁移说明: {notes:?}"
        );
        assert!(notes
            .iter()
            .any(|n| n.contains("verbose→log_level") && n.contains("db_path→task_db_path")));
        assert_eq!(config.runtime.cpu_workers, 3, "thread_pool_size 必须搬迁");
        assert_eq!(
            config.budget.memory.max_process_memory_mb, 1536,
            "max_memory_mb 必须搬到 budget.memory（JPA-07-008 §18.2 [resource.memory]）"
        );
        assert_eq!(
            config.log_level, "warn",
            "显式 log_level 必须优先于 verbose"
        );
        assert_eq!(
            config.task_db_path,
            PathBuf::from("/tmp/jpa-fixture/tasks.sqlite3"),
            "显式 task_db_path 必须优先于 db_path"
        );
        assert_eq!(config.schema_version, SCHEMA_VERSION);
        // fixture 是 POSIX 形态的历史件（`/tmp/jpa-fixture/...`），不为了本机改它。
        // 而 §18.3 的绝对性判据在 Windows 上要盘符前缀——`/tmp/x` 在那里确实是
        // 「相对当前盘根」，被拒是**正确行为**，所以修的是用例口径而不是判据：
        // 键搬迁与冲突优先级的断言全部在上面已完成，本步只校验「绝对路径」这一语义。
        #[cfg(windows)]
        re_root(&mut config);
        config.validate().expect("迁移结果必须自洽");
    }

    /// 把配置里的四个路径项锚定到当前盘根（`C:` + `/tmp/x` → `C:/tmp/x`）。
    /// 仅在 Windows 上编译，理由见调用点。
    #[cfg(windows)]
    fn re_root(config: &mut AppConfig) {
        // 盘符从 `current_dir()` 的首段取（`std::env::current_drive` 仍未稳定），
        // 形如 `C:\` → 去掉尾分隔符得到 `C:`。
        let drive = std::env::current_dir()
            .ok()
            .and_then(|cwd| {
                cwd.components().next().map(|head| {
                    head.as_os_str()
                        .to_string_lossy()
                        .trim_end_matches(['\\', '/'])
                        .to_string()
                })
            })
            .unwrap_or_else(|| "C:".to_string());
        for path in [
            &mut config.log_dir,
            &mut config.data_dir,
            &mut config.task_db_path,
            &mut config.audit_path,
        ] {
            *path = PathBuf::from(format!("{drive}{}", path.to_string_lossy()));
        }
    }

    #[test]
    fn deprecated_path_key_lands_in_task_db_path() {
        let mut value: serde_json::Value = serde_json::json!(
            {"db_path": "/srv/jpa/tasks.sqlite3", "schema_version": 0}
        );
        migrate(&mut value).unwrap();
        assert_eq!(
            value["task_db_path"],
            serde_json::json!("/srv/jpa/tasks.sqlite3")
        );
    }

    #[test]
    fn future_schema_version_is_rejected() {
        let mut value: serde_json::Value = serde_json::json!({"schema_version": 99});
        let err = migrate(&mut value).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnsupportedVersion);
        assert_eq!(err.exit_code(), ExitCode::ConfigError);
    }

    #[test]
    fn all_six_validation_kinds_are_reachable() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config.schema_version = SCHEMA_VERSION + 1;
        config.log_level = "verbose".to_string();
        config.runtime.cpu_workers = 0;
        config.log_dir = PathBuf::from("relative/logs");
        config.budget.memory.max_cache_memory_mb = 4096;
        config.budget.memory.reserved_memory_mb = 4096;
        // 取一个只触发 Range、不触发 PlatformCapability 的低越界项。
        config.analysis.max_result_rows = 0;
        config.runtime.cpu_workers = 4096;
        config.budget.cpu_units = 4096;
        let kinds: Vec<&'static str> = config
            .validate_report()
            .iter()
            .map(|p| p.kind.name())
            .collect();
        for kind in ValidationKind::ALL {
            assert!(
                kinds.contains(&kind.name()),
                "{kind:?} 类问题不可达: {kinds:?}"
            );
        }
        let err = config.validate().unwrap_err();
        assert_eq!(err.exit_code(), ExitCode::ConfigError);
        for kind in ValidationKind::ALL {
            assert!(kinds.contains(&kind.name()));
        }
    }

    #[test]
    fn path_check_rejects_relative_and_unexpanded_home() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config.data_dir = PathBuf::from("data");
        config.audit_path = PathBuf::from("~/audit.jsonl");
        let problems = config.validate_report();
        assert!(problems
            .iter()
            .any(|p| p.kind == ValidationKind::Path && p.key == "data_dir"));
        assert!(problems.iter().any(|p| p.message.contains("未展开的 `~`")));
    }

    /// 正向锚点：**绝对路径**永远不该收到「未展开的 `~`」判词。旧判据是
    /// `text.contains('~')`，在本机（`%TEMP%` = `C:\Users\WANGQI~1\AppData\Local\Temp`，
    /// Windows 的 8.3 短名）把内置默认层直接拦死——`load_config(&[])` 报
    /// `system.temp_dir: 路径含未展开的 ~`，于是 `jpa-agent-core` 里那个
    /// 「内置默认层必须可装载」的断言恐慌。这与 **D-344** 的 `Path::extension()`
    /// 误拒同族：判据宽到把合法值一起吃掉，而合法值恰恰是默认配置自己给出的。
    #[test]
    fn an_absolute_path_is_never_reported_as_an_unexpanded_home() {
        let dir = tempfile::tempdir().unwrap();
        for path in [
            // 本机 `std::env::temp_dir()` 的真实形态（末段用户名带 `~1`）。
            PathBuf::from("C:\\Users\\WANGQI~1\\AppData\\Local\\Temp\\jpa"),
            // 同一缺陷的 POSIX 形态：中间段带 `~`。
            dir.path().join("u-WANG~1").join("jpa"),
            // 默认层的实际取值——它必须永远装得上。
            std::env::temp_dir().join("jpa"),
        ] {
            if !path.is_absolute() {
                // 相对路径归「必须是绝对路径」那条判词管，不在本用例口径内。
                continue;
            }
            let mut config = scoped(dir.path());
            config.system.temp_dir = path.clone();
            let problems = config.validate_report();
            assert!(
                !problems.iter().any(|p| p.kind == ValidationKind::Path
                    && p.key == "system.temp_dir"
                    && p.message.contains("未展开的 `~`")),
                "绝对路径 {path:?} 被误判为含未展开的 `~`: {problems:?}"
            );
        }
    }

    /// 负向锚点：判据收窄到首段之后，真正未展开的家目录标记必须照旧判红。首段是
    /// `~` 或 `~user` 都算——本层不实现按用户名展开，放过去只会把失败推迟到写文件
    /// 那一刻，而那时已经没有「哪个键写错了」这层信息了。
    #[test]
    fn a_leading_tilde_segment_is_still_rejected() {
        let dir = tempfile::tempdir().unwrap();
        for raw in ["~/audit.jsonl", "~jpa/audit.jsonl", "~"] {
            let mut config = scoped(dir.path());
            config.audit_path = PathBuf::from(raw);
            let problems = config.validate_report();
            assert!(
                problems.iter().any(|p| p.kind == ValidationKind::Path
                    && p.key == "audit_path"
                    && p.message.contains("未展开的 `~`")),
                "首段 `~` 形态 {raw:?} 未被判红: {problems:?}"
            );
        }
    }

    /// 正向锚点：末段带点的**合法目录**不得被拒。这条用例是回归守卫——旧实现用
    /// `Path::extension().is_some()` 判定，会把 `mktemp -d` 的产物和 macOS 上标准的
    /// `com.jpa.app` 形态目录一并误拒，直接把发布验收（bundle 内 headless 启动）堵死。
    #[test]
    fn a_directory_whose_name_contains_a_dot_is_not_rejected() {
        let parent = tempfile::tempdir().unwrap();
        for name in ["tmp.AB12cd", "com.jpa.app", "jpa.data", "jpa-v2.1"] {
            let dir = parent.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let mut config = scoped(parent.path());
            config.data_dir = dir.clone();
            let problems = config.validate_report();
            assert!(
                !problems
                    .iter()
                    .any(|p| p.kind == ValidationKind::Path && p.key == "data_dir"),
                "名为 {name} 的目录被误拒：{:?}",
                problems
            );
        }
    }

    /// 负向锚点：把已存在的**文件**填进目录项必须报错——这是上一条用例收窄判定后
    /// 仍需守住的原动机（`--data-dir /path/heap.hprof` 形态的误用）。
    #[test]
    fn an_existing_file_in_a_directory_key_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("heap.hprof");
        std::fs::write(&file, b"dummy").unwrap();
        let mut config = scoped(dir.path());
        config.data_dir = file;
        let problems = config.validate_report();
        assert!(
            problems.iter().any(|p| p.kind == ValidationKind::Path
                && p.key == "data_dir"
                && p.message.contains("非目录文件")),
            "文件路径被填进目录项却没报出来：{:?}",
            problems
        );
    }

    #[test]
    fn budget_split_cannot_exceed_memory() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config.budget.memory.max_process_memory_mb = 1024;
        config.budget.memory.max_cache_memory_mb = 700;
        config.budget.memory.reserved_memory_mb = 600;
        let problems = config.validate_report();
        assert!(problems
            .iter()
            .any(|p| p.kind == ValidationKind::ResourceBudget
                && p.key == "budget.memory.max_process_memory_mb"));
    }

    #[test]
    fn platform_capability_rejects_absurd_worker_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config.runtime.cpu_workers = 4096;
        let problems = config.validate_report();
        assert!(problems.iter().any(
            |p| p.kind == ValidationKind::PlatformCapability && p.key == "runtime.cpu_workers"
        ));
    }

    #[test]
    fn security_guard_cannot_be_relaxed_from_cli() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        let outcome = config
            .set_from(
                ConfigLayer::Cli,
                "security.heap_dump_requires_approval",
                "false",
            )
            .unwrap();
        assert_eq!(outcome.effective, "true", "放宽必须被降级");
        let record = outcome.downgraded.expect("必须留下降级记录");
        assert_eq!(record.layer, "cli");
        assert_eq!(record.attempted, "false");
        assert!(config.security.heap_dump_requires_approval);
        assert!(record.summary().contains("heap_dump_requires_approval"));
    }

    #[test]
    fn numeric_security_key_cannot_be_raised_loose() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        let before = config.security.max_online_concurrent;
        let outcome = config
            .set_from(ConfigLayer::Cli, "security.max_online_concurrent", "64")
            .unwrap();
        assert!(outcome.downgraded.is_some(), "抬高在线并发上限属于放宽");
        assert_eq!(
            config.security.max_online_concurrent, before,
            "取值必须保持更严格的原值"
        );
        // 收紧则必须放行
        let tightened = config
            .set_from(ConfigLayer::Cli, "security.max_online_concurrent", "1")
            .unwrap();
        assert!(tightened.downgraded.is_none());
    }

    #[test]
    fn file_layer_is_also_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user.json");
        let mut base = scoped(dir.path());
        base.security.forbid_unregistered_executor = true;
        base.security.forbid_unregistered_executor = false;
        // 直接改字段绕过 set_from，写盘后由 read_layer_file 兜住
        let mut value = base.as_value();
        value["security"]["forbid_unregistered_executor"] = serde_json::json!(false);
        let mutated: AppConfig = serde_json::from_value(value).unwrap();
        mutated.save(&path).unwrap();
        let mut config = scoped(dir.path());
        let mut downgrades = Vec::new();
        read_layer_file(ConfigLayer::UserFile, &path, &mut config, &mut downgrades).unwrap();
        assert!(
            config.security.forbid_unregistered_executor,
            "用户级文件同样不得突破上层安全约束（JPA-07-008 §18.1）"
        );
        assert_eq!(downgrades.len(), 1);
        assert_eq!(downgrades[0].layer, "user");
    }

    #[test]
    fn production_alias_stays_in_sync() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config.set("production", "true").unwrap();
        assert!(config.security.production_guard);
        let mut other = scoped(dir.path());
        other.set("security.production_guard", "true").unwrap();
        assert!(other.production);
    }

    #[test]
    fn toml_layer_file_is_supported_and_equivalent_to_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut base = scoped(dir.path());
        base.log_level = "debug".to_string();
        base.budget.disk.min_free_space_mb = 4096;
        base.log
            .components
            .insert("jpa-task".to_string(), "trace".to_string());
        let toml_path = dir.path().join("user.toml");
        base.save(&toml_path).unwrap();
        let json_path = dir.path().join("user.json");
        base.save(&json_path).unwrap();
        let from_toml = load_from(
            &ConfigSources {
                user_file: Some(toml_path),
                project_file: None,
            },
            &[],
        )
        .unwrap();
        let from_json = load_from(
            &ConfigSources {
                user_file: Some(json_path),
                project_file: None,
            },
            &[],
        )
        .unwrap();
        assert_eq!(from_toml.config, from_json.config);
        assert_eq!(from_toml.config.budget.disk.min_free_space_mb, 4096);
        assert_eq!(
            from_toml
                .config
                .get_key("log.components.jpa-task")
                .as_deref(),
            Some("trace")
        );
    }

    #[test]
    fn component_level_roundtrip_and_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config
            .set("log.components.jpa-application", "trace")
            .unwrap();
        assert_eq!(
            config.get_key("log.components.jpa-application").as_deref(),
            Some("trace")
        );
        assert!(config
            .set("log.components.jpa-application", "loud")
            .is_err());
    }

    #[test]
    fn invalid_redact_pattern_is_a_validation_error() {
        // 计划 §2：脱敏规则可扩展；配合 §16.3 类型校验，非法正则不得静默失效。
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config.log.redact_patterns = vec![r"AKIA[0-9A-Z]{16}".to_string()];
        config.validate().expect("合法正则必须通过");
        config.log.redact_patterns = vec!["[".to_string()];
        assert!(config.validate().is_err(), "非法正则必须让配置整体校验失败");
        let problems = config.validate_report();
        assert!(
            problems
                .iter()
                .any(|p| p.kind == ValidationKind::Type && p.key == "log.redact_patterns"),
            "{problems:?}"
        );
    }

    #[test]
    fn typed_set_rejects_mismatch_and_range_violation() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        let err = config.set("budget.cpu_units", "many").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert_eq!(err.exit_code(), ExitCode::ConfigError);
        assert!(
            config.set("log_level", "verbose").is_err(),
            "非法级别必须被拒绝"
        );
        assert!(config.set("storage.immutable_raw", "nope").is_err());
        assert!(config.set("queue.max_boost_levels", "300").is_err());
        config.set("budget.cpu_units", "6").unwrap();
        assert_eq!(config.budget.cpu_units, 6);
    }

    #[test]
    fn describe_key_masks_paths() {
        let dir = tempfile::tempdir().unwrap();
        let config = scoped(dir.path());
        assert_eq!(config.describe_key("data_dir").as_deref(), Some("<path>"));
        assert_eq!(
            config.describe_key("budget.cpu_units"),
            Some(config.budget.cpu_units.to_string())
        );
        assert_eq!(config.describe_key("no.such.key"), None);
        assert!(!config.get_key("data_dir").unwrap().is_empty());
    }

    #[test]
    fn impact_level_must_be_d0_to_d4() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = scoped(dir.path());
        config
            .set("budget.diagnostics.default_impact_level", "D4")
            .unwrap();
        let err = config
            .set("budget.diagnostics.default_impact_level", "D9")
            .unwrap_err();
        assert_eq!(err.exit_code(), ExitCode::ConfigError);
    }

    #[test]
    fn layer_candidates_prefer_toml_then_json() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let toml_path = dir.path().join("config.toml");
        std::fs::write(&toml_path, "log_level = \"warn\"\n").unwrap();
        std::env::set_var("JPA_CONFIG_DIR", dir.path());
        std::env::remove_var("JPA_CONFIG");
        let sources = layer_candidates_from_env();
        std::env::remove_var("JPA_CONFIG_DIR");
        assert_eq!(sources.user_file.as_deref(), Some(toml_path.as_path()));
    }
}
