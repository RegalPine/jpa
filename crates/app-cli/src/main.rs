//! CLI 产品入口（JPA-06-002、JPA-09-003 §4.9、WP-P1-009）。
//!
//! 职责边界：只做参数解析、输出格式与退出码，业务全部下沉到 `jpa-application`。
//! 一级命令子集取 JPA-09-005 §4.2 WP-P1-009：`version / doctor / config / task / report`。
//!
//! 输出约定（JPA-06-002 §23）：
//! - 结果数据只写 stdout，诊断与日志只写 stderr，两者不得混杂；
//! - `--json` 时 stdout 必须是可被 `jq` 解析的单一 JSON 文档；
//! - 进程退出码一律来自 `JpaError::exit_code()` 的映射表，本文件不自造码值。

use std::collections::BTreeMap;
// `is_terminal()` 是 trait 方法（R6 的控制台码页闸门要看 stdout 到底是不是 tty）：
// `std::io::Stdout` 上没有同名 inherent 方法，少了这行就是 E0599。
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode as ProcessExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use jpa_agent_core::runtime::SkillRuntime;
use jpa_agent_skill::invocation::{
    InvocationContext, InvocationOutcome, SkillRequest, StageFailure,
};
use jpa_application::{
    admitted_policy_labels, build_manifest, checksum_index, load_config_for_data_dir,
    parse_policy_label, parse_profile_type, parse_symptom_class, parse_weight_unit,
    plan_missing_steps, AnalysisReport, AnalyzeOptions, AnomalyExplanation, AppConfig, AppVersion,
    ApplicationService, BaselineBoard, ComparableState, CompositeService, CpuAnalyzeOptions,
    CpuService, DatasetReport, DetectOptions, DetectReport, DiagnoseOptions, DiagnoseReport,
    DiagnosisService, DiagnosticOperation, DiagnosticService, DiffMode, DoctorReport, EntityRef,
    EntityType, GcAnalyzeOptions, GcService, GenerateOptions, HypothesisLine, ImportRequest,
    InspectReport, LockAnalysisReport, LockAnalyzeOptions, LockService, MemoryAnalyzeOptions,
    MemoryService, MonitorSampleReport, MonitorSeriesReport, MonitorService, MonitorSource,
    MonitorWatchReport, PackageError, PackageReadiness, PackageRole, ParityCounters, PlanLine,
    ScenarioSummary, ServiceOptions, SignalBinding, SignalSlot, SnapshotDto, TaskDto,
    ThreadAnalysisReport, ThreadAnalyzeOptions, ThreadService, TimelineOptions, TimelineService,
    TraceAnalysisReport, TraceAnalyzeOptions, TraceService, UpgradePackage, CHECKSUM_INDEX_NAME,
    EIGHT_PACKAGE_ITEMS, MANIFEST_FILE_NAME,
};
// P9 Stage 8 / C10（入口文档 **D-338**）：11 份渲染器已从 application 拆到 jpa-report，
// 本入口直接从渲染层取文本出口——「CLI 与 Desktop 共用同一份渲染函数」这条保证
// 只剩一个真出处可讲，走 application 的兼容 re-export 会让拆分失去可验证性。
use jpa_contracts::tool::ResultStatus;
use jpa_contracts::version::ProductVersionInfo;
use jpa_contracts::{ProgressSink, TaskOutcome, TaskProgress};
use jpa_kernel::{AuditCorrelationId, DatasetId, ExitCode, JpaError, Severity, TaskId, Timestamp};
use jpa_report::diagnosis::{next_collection_checklist, CHECKLIST_PROVENANCE};
use jpa_report::{
    AnomalyReport, CpuReport, DiagnosticReport, GcReport, LockReport, MemoryReport, MonitorReport,
    ReportFormat, RootCauseReport, ThreadReport, TimelineReportRenderer, TraceReport,
};

/// 安装带字节计数的全局分配器（WP-P1-007）。
///
/// `jpa doctor` 的内存双源对照需要第二个独立来源：`getrusage` 给内核视角，
/// 计数器给我们自己的分配视角，两者偏差 > 2× 时报可疑而不是静默。
/// 只有二进制入口有权替换分配器，库内安装会劫持宿主进程。
#[global_allocator]
static ALLOCATOR: jpa_kernel::CountingGlobalAllocator = jpa_kernel::CountingGlobalAllocator::new();

/// 顶层命令。全局参数放在结构体上，任何子命令都可携带。
#[derive(Debug, Parser)]
#[command(
    name = "jpa",
    version,
    about = "JPA —— JVM 性能分析工具的命令行入口",
    long_about = None,
    propagate_version = true
)]
struct Cli {
    /// 以 JSON 输出结果（机器可读，stdout 只含一个 JSON 文档）
    #[arg(long, global = true)]
    json: bool,
    /// 数据目录，覆盖配置文件与默认 ~/.jpa（测试与便携模式用）
    #[arg(long, value_name = "DIR", global = true)]
    data_dir: Option<PathBuf>,
    /// 内存模式：不落 SQLite、不写审计文件，进程退出即丢弃
    #[arg(long, global = true)]
    ephemeral: bool,
    /// 抑制 stderr 上的日志输出
    #[arg(short = 'q', long, global = true)]
    quiet: bool,
    /// 提升日志级别到 debug
    #[arg(short = 'v', long, global = true)]
    verbose: bool,
    /// 已获授权执行高危操作（等价于审批通过）
    #[arg(long, global = true)]
    approve: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 输出版本、schema 与模块清单
    Version,
    /// 运行环境自检（配置、目录、存储、线程池、策略）
    Doctor {
        /// 全量输出 19 档退出码速查表（缺省只给本次用到的与最常见三档）
        #[arg(long)]
        verbose: bool,
    },
    /// 配置查看与修改
    #[command(subcommand)]
    Config(ConfigCommand),
    /// 任务提交与生命周期管理
    #[command(subcommand)]
    Task(TaskCommand),
    /// 结果导出
    #[command(subcommand)]
    Report(ReportCommand),
    /// 离线样本的识别、体检与导入（WP-P3-001）
    #[command(subcommand)]
    Data(DataCommand),
    /// CPU Profile 的热点分析与质量检测（WP-P4-004~008，计划 §6.1）
    #[command(subcommand)]
    Cpu(CpuCommand),
    /// 内存分析：HPROF 快照的直方图 / 支配树 / 泄漏候选（WP-P5-005~009）
    #[command(subcommand)]
    Memory(MemoryCommand),
    /// GC 分析：分臂指标 / 效率 / 口径披露（WP-P5-010~011）
    #[command(subcommand)]
    Gc(GcCommand),
    /// 线程分析：生命周期 / 虚拟线程 / 线程池 / 死锁候选（P6 计划 §Stage 6.1）
    #[command(subcommand)]
    Thread(ThreadCommand),
    /// 锁分析：竞争分口径 / 锁图投影（P6 计划 §Stage 6.1）
    #[command(subcommand)]
    Lock(LockCommand),
    /// 调用链分析：调用树 / 关键路径 / 跨域关联（P6 计划 §Stage 6.1）
    #[command(subcommand)]
    Trace(TraceCommand),
    /// JVM 实例枚举与能力探测（P7 计划 §Stage 9.1，走 `MonitorService`）
    #[command(subcommand)]
    Jvm(JvmCommand),
    /// JVM 实时指标采样（P7 计划 §Stage 9.1，走 `MonitorService` + collector-jmx）
    #[command(subcommand)]
    Monitor(MonitorCommand),
    /// 在线诊断六命令（P7 计划 §Stage 9.1c，走 `DiagnosticService` + 八要素安全闸门）
    #[command(subcommand)]
    Diagnose(DiagnoseCommand),
    /// 性能异常检测三命令（P8 计划 §Stage 8，走 `DiagnosisService` 的 `detect` /
    /// `baseline_board` / `explain_anomaly`）
    #[command(subcommand)]
    Anomaly(AnomalyCommand),
    /// 根因分析四命令（P8 计划 §Stage 8；验证计划**只准入不执行**，**O5**）
    #[command(subcommand)]
    RootCause(RootCauseCommand),
    /// Skill 与能力注册表的受控入口（JPA-06-002 §28、WP-P9-010）
    #[command(subcommand)]
    Skill(SkillCommand),
    /// JSONL 计划文件的批量任务流（WP-P9-010，附带 NDJSON 事件流）
    #[command(subcommand)]
    Batch(BatchCommand),
    /// 离线升级包的前置校验（WP-P9-012，07-010 §12.3/§12.4）：**只验不装**
    #[command(subcommand)]
    Release(ReleaseCommand),
}

/// `jpa skill` 命令组（JPA-06-002 §28.1「Skill 必须定义受控能力契约」）。
///
/// 两个子命令都走 `SkillRuntime` 那六步（validate → route → plan → gate → execute
/// → audit），本层不自己“模拟”一次调用：§28.3 的七项校验（能力 ID / 参数 Schema /
/// 目标身份 / 操作风险 / 权限 / 资源预算 / 用户授权）全部在运行时里做。
#[derive(Debug, Subcommand)]
enum SkillCommand {
    /// 列出已注册 Skill（可连同能力健康度）
    List {
        /// 附带能力注册表的描述符与健康度（§28.2）
        #[arg(long)]
        capabilities: bool,
    },
    /// 调用一个 Skill
    Run {
        /// Skill ID（`jpa skill list` 的第一列）
        skill: String,
        /// 结构化参数 `k=v`，可给多次（§28.6：参数结构化传递，不经 shell 拼接）
        #[arg(long = "arg", value_name = "K=V")]
        args: Vec<String>,
        /// 会话 ID（续用同一次调查的上下文）
        #[arg(long)]
        session: Option<String>,
    },
}

/// `jpa batch` 命令组（WP-P9-010）。
#[derive(Debug, Subcommand)]
enum BatchCommand {
    /// 按 JSONL 计划逐条执行（一行一个 JSON 对象）
    Run {
        /// 计划文件路径
        #[arg(long, value_name = "FILE")]
        plan: PathBuf,
        /// 以 NDJSON 事件流输出（§21.5）：后台进度一到就一行刷到 stdout
        #[arg(long)]
        events: bool,
        /// 某条失败后继续跑其余条目（默认首错即停）
        #[arg(long)]
        continue_on_error: bool,
    },
}

/// `jpa release` 命令组（WP-P9-012 / 入口文档 **C9**）。
///
/// 07-010 §12.1 把更新面的职责划在「检查版本 / 取发布信息 / 验清单 / 给说明」，§12.3
/// 又明写「不得仅凭下载成功就执行安装」——所以这里没有 `install` 子命令，不是没做，
/// 而是规范要求出口停在校验。安装动作本身由 `scripts/release/*.sh` 承接（人执行）。
#[derive(Debug, Subcommand)]
enum ReleaseCommand {
    /// 扫描目录生成 §12.4 清单与 `SHA256SUMS`（打包侧；不改任何被包文件）
    Pack {
        /// 包根目录
        #[arg(value_name = "DIR")]
        path: PathBuf,
        /// 可升的最低产品版本：这是一次**发布决策**（本轮 C5：单跳 0.5.0 → 2.0.0），
        /// 代码里没有这个数的事实源，因此不给默认值、必须显式交
        #[arg(long, value_name = "VERSION")]
        from_version: String,
        /// 更新来源标识（§12.3 第六项）
        #[arg(long, default_value = "offline-medium", value_name = "SOURCE")]
        source: String,
    },
    /// 逐文件算摘要并与清单比对（§12.4 第四项的真正兜底）
    Verify {
        /// 包根目录（内含 `manifest.json`）
        #[arg(value_name = "DIR")]
        path: PathBuf,
    },
    /// 打 §12.4 八项的逐项覆盖表（发布文档核对与门禁步 34 用）
    Checklist {
        /// 包根目录（内含 `manifest.json`）
        #[arg(value_name = "DIR")]
        path: PathBuf,
    },
}

/// `jpa diagnose` 命令组（P7 计划 §Stage 9.1）。
///
/// 六条命令逐条对应计划的 `thread-dump|heap-dump|jfr-start|jfr-stop|method-trace|cancel`。
/// 判定全在 `jpa-application::diagnostic_service`：本层把操作映射成 §17.3 能力 + 一份带
/// `risk_assessment` 的诊断计划，过 Stage 7 的 `SafetyGate::admit()`（八要素一次跑齐）。
/// **未授权 / 超预算一律非零退出码 + 审计引用 ID 打印**（默认拒绝 `DenyAllAuthorization`，
/// CI 无 JDK 也稳定判红）；真机采集臂（attach 起 jcmd / agent 装载）归 PoC-13/14 二进制。
#[derive(Debug, Subcommand)]
enum DiagnoseCommand {
    /// Thread Dump（§4.8 中影响；须授权 + 权限）
    ThreadDump(DiagnoseArgs),
    /// Heap Dump（§4.8 重影响；先授权后执行）
    HeapDump(DiagnoseArgs),
    /// 起 JFR 录制（§4.8 中影响）
    JfrStart(DiagnoseArgs),
    /// 停 JFR 录制（收敛动作，低影响）
    JfrStop(DiagnoseArgs),
    /// 动态方法追踪（§4.8 高影响；探针注入）
    MethodTrace(DiagnoseArgs),
    /// 取消已建立的诊断会话（撤会话，negligible）
    Cancel(DiagnoseArgs),
}

/// 六条诊断命令共用的入参（PID + 预算旋钮）。
#[derive(Debug, Args)]
struct DiagnoseArgs {
    /// 目标 PID
    pid: u32,
    /// 计划时长（秒）
    #[arg(long, default_value_t = 60, value_name = "SECS")]
    duration: u64,
    /// 事件速率上界（条/秒）；给一个超过全局上限的值即触发资源预算要素判红
    #[arg(long, value_name = "N")]
    max_event_rate: Option<u64>,
    /// 按生产环境档收紧（JPA-05-007 §3.1：预算六项必须齐）
    #[arg(long)]
    production: bool,
}

impl DiagnoseCommand {
    /// 子命令 → 六值操作枚举（与 `DiagnosticOperation::ALL` 同一顺序、同一标签）。
    const fn operation(&self) -> DiagnosticOperation {
        match self {
            DiagnoseCommand::ThreadDump(_) => DiagnosticOperation::ThreadDump,
            DiagnoseCommand::HeapDump(_) => DiagnosticOperation::HeapDump,
            DiagnoseCommand::JfrStart(_) => DiagnosticOperation::JfrStart,
            DiagnoseCommand::JfrStop(_) => DiagnosticOperation::JfrStop,
            DiagnoseCommand::MethodTrace(_) => DiagnosticOperation::MethodTrace,
            DiagnoseCommand::Cancel(_) => DiagnosticOperation::Cancel,
        }
    }

    const fn args(&self) -> &DiagnoseArgs {
        match self {
            DiagnoseCommand::ThreadDump(a)
            | DiagnoseCommand::HeapDump(a)
            | DiagnoseCommand::JfrStart(a)
            | DiagnoseCommand::JfrStop(a)
            | DiagnoseCommand::MethodTrace(a)
            | DiagnoseCommand::Cancel(a) => a,
        }
    }
}

/// `jpa jvm` 命令组（P7 计划 §Stage 9.1）。
///
/// 三条命令全部走 collector-attach 的发现 / 能力探测，**不依赖真 JVM**：本机无 JVM
/// 时候选集合法为空，能力项在未提供 `jcmd` 时记「未探测」而不是「不支持」。
/// 判定全在 `jpa-application::monitor_service`，本层只换参数与渲染。
#[derive(Debug, Subcommand)]
enum JvmCommand {
    /// 枚举本机 JVM 候选（ps + 可选 jcmd -l + /proc），多路分歧不静默择一
    List {
        /// `jcmd` 可执行路径；缺省不开 Attach-API 枚举臂
        #[arg(long, value_name = "PATH")]
        jcmd: Option<PathBuf>,
    },
    /// 对指定 PID 生成能力档案（16 项逐个探测）
    Capabilities {
        /// 目标 PID
        pid: u32,
        /// `jcmd` 可执行路径；缺省 ⇒ 依赖 Attach 的能力记未探测
        #[arg(long, value_name = "PATH")]
        jcmd: Option<PathBuf>,
    },
    /// 描述单个 PID（本轮枚举未命中⇒退出码 4 TargetNotFound）
    Describe {
        /// 目标 PID
        pid: u32,
    },
}

/// `jpa monitor` 命令组（P7 计划 §Stage 9.1）。
///
/// 三条命令都走 `MonitorService` + collector-jmx 的 `JmxAdapter`。无 `--replay` 时
/// 走真进程桥（需 `JPA_JAVA_HOME` + `JPA_BRIDGE_CLASSES`）；`--replay <夹具>` 走录制回放，
/// 供 CI 无 JDK 时把 start→poll→stop 全链路跑绿。
#[derive(Debug, Subcommand)]
enum MonitorCommand {
    /// 采一次快照（一轮，携带采到的全部点）
    Sample {
        /// 目标 PID
        pid: u32,
        /// 录制夹具回放（JSON）；缺省走真进程桥
        #[arg(long, value_name = "PATH")]
        replay: Option<PathBuf>,
    },
    /// 连续采样 N 轮（只给计数与丢弃汇总）
    Watch {
        /// 目标 PID
        pid: u32,
        /// 轮次数
        #[arg(long, default_value_t = 3, value_name = "N")]
        rounds: usize,
        /// 轮间隔（毫秒；>0 时把六个定时组间隔压到该值以跑满轮次）
        #[arg(long, default_value_t = 0, value_name = "MS")]
        interval_ms: u64,
        /// 录制夹具回放（JSON）
        #[arg(long, value_name = "PATH")]
        replay: Option<PathBuf>,
    },
    /// 连续采样后按指标聚成时间序列
    Series {
        /// 目标 PID
        pid: u32,
        /// 轮次数
        #[arg(long, default_value_t = 3, value_name = "N")]
        rounds: usize,
        /// 轮间隔（毫秒）
        #[arg(long, default_value_t = 0, value_name = "MS")]
        interval_ms: u64,
        /// 录制夹具回放（JSON）
        #[arg(long, value_name = "PATH")]
        replay: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// 打印生效配置与各层装载记录
    Show {
        /// 额外打印每个可写键的生效层与来源文件（JPA-07-001 §16.2）
        #[arg(long)]
        sources: bool,
    },
    /// 打印单个配置项
    Get { key: String },
    /// 修改并持久化配置项
    Set { key: String, value: String },
    /// 只校验不写入
    Validate,
    /// 打印配置文件写入位置
    Path,
}

#[derive(Debug, Subcommand)]
enum TaskCommand {
    /// 提交任务。P1 仅实装 `--type demo` 的 CPU 演示作业
    Submit {
        /// 任务类型，P1 支持 demo
        #[arg(long = "type", default_value = "demo")]
        task_type: String,
        /// 演示作业占用 CPU 的毫秒数
        #[arg(long, default_value_t = 200)]
        cpu_busy: u64,
        /// 提交后多少毫秒取消该任务；缺省表示跑到完成
        #[arg(long)]
        cancel_after: Option<u64>,
        /// 任务名称
        #[arg(long, default_value = "cli-demo")]
        name: String,
        /// 等待终态的超时（秒）
        #[arg(long, default_value_t = 30)]
        wait: u64,
    },
    /// 列出任务
    List {
        /// 只列活跃任务
        #[arg(long)]
        active: bool,
        /// 限制条数
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// 查询单个任务
    Status {
        /// 任务 ID（UUIDv7）
        task_id: String,
    },
    /// 取消任务
    Cancel {
        /// 任务 ID
        task_id: String,
        /// 取消原因，写入转换记录与审计
        #[arg(long, default_value = "用户从 CLI 取消")]
        reason: String,
    },
    /// 重启后的中断任务恢复（续跑 / 重跑 / 放弃 / 阻塞四分类）
    Recover,
}

#[derive(Debug, Subcommand)]
// P8 新开的 `Anomaly` / `Diagnosis` 两臂各带一份扁平 `Args`，变体尺寸差到了阈值以上。
// 不装箱也不拆结构体：`clap::Args` 不由 `Box<T>` 实现，而 `#[command(flatten)]` 仍把字段
// 内联进同一个变体，两者都既改不了布局、又会让「选项集合」从一份定义变成两份（那才是
// P4 起禁止的报告/终端分叉）。命令枚举只在解析期存在一次，这里是一次性成本而不是热路径。
#[allow(clippy::large_enum_variant)]
enum ReportCommand {
    /// 导出单个任务的执行报告（DTO + 转换轨迹）
    Task {
        /// 任务 ID
        task_id: String,
        /// 写入文件；缺省写 stdout
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 导出 CPU 分析报告（JSON / Markdown，计划 §6.2）
    Cpu {
        /// 分析旋钮与 `jpa cpu analyze` 同一套，两侧不可能给出不同的数字
        #[command(flatten)]
        args: CpuAnalyzeArgs,
        /// 报告格式 json|md|markdown；缺省时 `--json` 取 json、否则取 markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出内存分析报告（JSON / Markdown，P5 计划 §Stage 7.2）
    Memory {
        /// 分析旋钮与 `jpa memory analyze` 同一套
        #[command(flatten)]
        args: MemoryAnalyzeArgs,
        /// 报告格式 json|md|markdown；缺省时 `--json` 取 json、否则取 markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出 GC 分析报告（JSON / Markdown）
    Gc {
        /// 分析旋钮与 `jpa gc metrics` 同一套
        #[command(flatten)]
        args: GcMetricsArgs,
        /// 报告格式 json|md|markdown；缺省时 `--json` 取 json、否则取 markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出线程分析报告（JSON / Markdown，P6 计划 §Stage 6.2）
    Thread {
        /// 分析旋钮与 `jpa thread *` 同一套
        #[command(flatten)]
        args: ThreadAnalyzeArgs,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出锁分析报告（JSON / Markdown，P6 计划 §Stage 6.2）
    Lock {
        /// 分析旋钮与 `jpa lock *` 同一套
        #[command(flatten)]
        args: LockAnalyzeArgs,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出调用链报告（JSON / Markdown，P6 计划 §Stage 6.2）
    Trace {
        /// 分析旋钮与 `jpa trace *` 同一套
        #[command(flatten)]
        args: TraceAnalyzeArgs,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出在线监控报告（JSON / Markdown，P7 计划 §Stage 9.2）
    Monitoring {
        /// 视图：sample|watch|series（决定用哪一份 service 报告）
        #[arg(long, value_name = "VIEW", default_value = "sample")]
        view: String,
        /// 目标 PID
        pid: u32,
        /// 轮次数（watch/series 用）
        #[arg(long, default_value_t = 3, value_name = "N")]
        rounds: usize,
        /// 轮间隔（毫秒）
        #[arg(long, default_value_t = 0, value_name = "MS")]
        interval_ms: u64,
        /// 录制夹具回放（JSON）；缺省走真进程桥
        #[arg(long, value_name = "PATH")]
        replay: Option<PathBuf>,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出调度器与资源快照
    Snapshot,
    /// 导出在线诊断报告（JSON / Markdown，P7 计划 §Stage 9.2）
    Diagnostics {
        /// 诊断命令：thread-dump|heap-dump|jfr-start|jfr-stop|method-trace|cancel
        #[arg(long, value_name = "OP")]
        operation: String,
        /// 目标 PID
        pid: u32,
        /// 计划时长（秒）
        #[arg(long, default_value_t = 60, value_name = "SECS")]
        duration: u64,
        /// 事件速率上界（条/秒）
        #[arg(long, value_name = "N")]
        max_event_rate: Option<u64>,
        /// 按生产环境档收紧
        #[arg(long)]
        production: bool,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出性能异常报告（JSON / Markdown，P8 计划 §Stage 8，WP-P8-003~007 的交付面）
    Anomaly {
        /// 视图：detect|baseline|explain（决定用哪一份 service 产物）
        #[arg(long, value_name = "VIEW", default_value = "detect")]
        view: String,
        /// 分析旋钮与 `jpa anomaly detect` 同一套，两侧不可能给出不同的计数
        #[command(flatten)]
        args: AnomalyArgs,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出综合诊断报告（JSON / Markdown，P8 计划 §Stage 8，WP-P8-012）
    Diagnosis {
        /// 分析旋钮与 `jpa root-cause analyze` 同一套
        #[command(flatten)]
        args: RootCauseAnalyzeArgs,
        /// 报告格式 json|md|markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 跨快照时间轴聚合（**M3**）：读多份**已分析 JSON**，不重跑分析
    Timeline {
        /// 内存分析报告 JSON（`jpa report memory --format json --out x.json` 的产物），可重复给
        #[arg(long, value_name = "PATH", num_args = 1..)]
        memory: Vec<PathBuf>,
        /// 线程分析报告 JSON，可重复给
        #[arg(long, value_name = "PATH", num_args = 1..)]
        thread: Vec<PathBuf>,
        /// 锁分析报告 JSON（`jpa report lock --format json --out x.json` 的产物），可重复给。
        /// 它与线程一样不含采集时刻，一旦混入就整表退回按路径标签排轴
        #[arg(long, value_name = "PATH", num_args = 1..)]
        lock: Vec<PathBuf>,
        /// 报告格式 json|md|markdown；缺省时 `--json` 取 json、否则取 markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 一键装订综合诊断报告（**M5**，痛点 20）：只读**已落盘产物**，不重跑分析
    Generate {
        /// 内存域产物（`jpa report memory` 的 `.json` 与/或 `.md`），可重复给
        #[arg(long, value_name = "PATH", num_args = 1..)]
        hprof: Vec<PathBuf>,
        /// 线程域产物（`jpa report thread` 的 `.json` 与/或 `.md`），可重复给
        #[arg(long, value_name = "PATH", num_args = 1..)]
        thread_dump: Vec<PathBuf>,
        /// 锁域产物（`jpa report lock` 的 `.json` 与/或 `.md`），可重复给。
        /// `.json` 进时间轴的锁块与症状嗅探，`.md` 装订进「线程与锁」段
        #[arg(long, value_name = "PATH", num_args = 1..)]
        lock: Vec<PathBuf>,
        /// 根因域产物（`jpa report diagnosis --format markdown` 的正文），可重复给。
        /// 不给时「根因」段照旧渲染但只有一行缺席说明——**不静默少一段**
        #[arg(long, value_name = "PATH", num_args = 1..)]
        root_cause: Vec<PathBuf>,
        /// 症状申报（取值同 `diagnose --symptom` 十档）；省略则走 M2 嗅探
        #[arg(long, value_name = "CLASS")]
        symptom: Option<String>,
        /// 报告格式 json|md|markdown；缺省时 `--json` 取 json、否则取 markdown
        #[arg(long, value_name = "FMT")]
        format: Option<String>,
        /// 写入文件；缺省写 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
    /// 导出 11 项业务计数（DoD1 双入口对齐用）
    Counters,
}

/// `jpa anomaly` 命令组（P8 计划 §Stage 8，WP-P8-003~007 的产品入口）。
///
/// 三条命令共用一条纪律：**判定全在 `jpa-application::diagnosis_service`**，本层只把
/// 文本换成枚举（取值反查走 `parse_domain` 等唯一入口，不在此建第二张词量表）、
/// 组装输出、定退出码。`detect` 被 `NOT_COMPARABLE` 硬门拦下时仍返 `Ok`（一个可审计的
/// 判定而不是一个错误），但退出码不是 0，且 `blocked` 会进报告——「没报异常」与
/// 「压根没查」必须能被读成两件事（§21.4）。
#[derive(Debug, Subcommand)]
// 同一份 `AnomalyArgs` 被 `jpa report anomaly` 复用（两侧不可能给出不同的计数），
// 因此不能为了变体尺寸把它装箱或拆薄——理由同 [`ReportCommand`] 上的同一处 allow。
#[allow(clippy::large_enum_variant)]
enum AnomalyCommand {
    /// 跑一轮检测：取数 → 组信号 → 流水线 → 落 `detection_run` / `performance_anomaly` /
    /// `anomaly_evidence` 三张表
    Detect(AnomalyArgs),
    /// 基线看板：读回目标的全部基线并披露可用性（空看板不等于「一切正常」）
    Baseline {
        /// 目标实体 ID（`performance_baseline.target_id`）
        #[arg(long, value_name = "ID")]
        target_id: String,
    },
    /// 单条异常的解释链（现象 / 预期 / 证据 / 已排除 / 局限）
    Explain {
        /// 异常 ID（`performance_anomaly.id`）
        #[arg(long, value_name = "ID")]
        anomaly_id: String,
    },
}

/// `jpa anomaly detect` 与 `jpa report anomaly --view …` 共享的旋钮。
///
/// 为什么是一份结构体而不是两个命令各列一遍：报告必须与终端结论逐数字一致，
/// 选项一旦分叉（比如报告侧漏了 `--bind`）、「报告说查了八个域而终端只查了两个」
/// 就成了没人看得见的静默差异（P4 起同纪律）。
///
/// 几个 `Option` 字段是**视图差异**而不是「可猜」：`baseline` / `explain` 两视图只读库，
/// 不需要数据集；`detect` 缺任何一项都由 [`AnomalyArgs::to_detect`] 明确报用法错（退 2），
/// 不静默补一个目标、一个窗口或一个可比性档。
#[derive(Debug, Args)]
struct AnomalyArgs {
    /// 数据集 ID（detect 视图必需）
    #[arg(long, value_name = "DATASET_ID")]
    dataset: Option<String>,
    /// 目标实体类型（**§4.3**：异常必须挂在实体上，不能挂在裸指标上）
    #[arg(long, value_name = "TYPE")]
    target_type: Option<String>,
    /// 目标实体 ID（detect / baseline 视图用）
    #[arg(long, value_name = "ID")]
    target_id: Option<String>,
    /// 受检域（逗号分隔）；缺省八个域全跑
    #[arg(long, value_name = "DOMAINS", value_delimiter = ',')]
    domains: Vec<String>,
    /// 信号绑定，可重复：`SLOT=METRIC_ID:UNIT:AGGREGATION`。
    ///
    /// 单位与聚合口径**必须显式给**（§5.2 禁「按多数序列猜单位」）：累积计数配
    /// `SUM` 会得到天文数字，不显式给就无法从报告里看出这是猜的。
    #[arg(long = "bind", value_name = "SLOT=METRIC:UNIT:AGG")]
    bind: Vec<String>,
    /// 检测窗口起点（epoch 毫秒）
    #[arg(long, value_name = "MS")]
    from: Option<i64>,
    /// 检测窗口终点（epoch 毫秒）
    #[arg(long, value_name = "MS")]
    to: Option<i64>,
    /// 可比性档（硬门输入）：direct|mapped。与 `--incomparable-because` 二选一，必须给一个
    #[arg(long, value_name = "STATE")]
    comparability: Option<String>,
    /// 不可判定的原因（硬门会拦下回归类候选，原因会进报告）
    #[arg(long, value_name = "REASON")]
    incomparable_because: Option<String>,
    /// 影响面份额（0~1，用于 §17 分级）
    #[arg(long, value_name = "SHARE", default_value_t = 0.0)]
    impact_share: f64,
    /// 新鲜度预算（毫秒）；非正表示「新鲜度未知」而不是「无限旧」
    #[arg(long, value_name = "MS", default_value_t = 0)]
    freshness_budget_ms: i64,
    /// 只跑判定不落库（跑完整管道，但不写任何行）
    #[arg(long)]
    dry_run: bool,
    /// explain 视图的异常 ID（与 `jpa anomaly explain --anomaly-id` 同一个值）
    #[arg(long, value_name = "ID")]
    anomaly_id: Option<String>,
}

impl AnomalyArgs {
    /// 参数文本 → 服务层选项（`jpa anomaly detect` 与 `jpa report anomaly --view detect` 共用）。
    ///
    /// 取值合法集全走 `jpa-application` 的 `parse_*` 入口：本层不建第二张词量表，
    /// 否则「命令行接受的值」与「库里能读回的值」会各自漂移，而漂移不会报错，
    /// 只会让一轮检测少查一个域。
    fn to_detect(&self) -> Result<DetectOptions, JpaError> {
        const OP: &str = "anomaly.detect";
        let dataset_id = dataset_id_of(&need(OP, "--dataset", &self.dataset)?, OP)?;
        let target = entity_ref_of(OP, &self.target_type, &self.target_id)?;
        let mut domains = Vec::with_capacity(self.domains.len());
        for text in &self.domains {
            domains.push(jpa_application::parse_domain("--domains", text)?);
        }
        let mut bindings = Vec::with_capacity(self.bind.len());
        for spec in &self.bind {
            bindings.push(signal_binding_of("--bind", spec)?);
        }
        let from = need(OP, "--from", &self.from)?;
        let to = need(OP, "--to", &self.to)?;
        // 可比性是硬门输入（**R-80**）：要么声明可比，要么声明不可判定的原因，
        // 不允许「什么都不说而由本层替选一个原因」——那会把一个伪造的归因写进报告。
        let comparability = match (&self.comparability, &self.incomparable_because) {
            (Some(state), None) => jpa_application::parse_comparability(OP, state)?,
            (Some(_), Some(_)) => {
                return Err(usage(
                    OP,
                    "--comparability 与 --incomparable-because 只能给一个：已声明可比就不能再声明不可比的原因",
                ))
            }
            (None, Some(reason)) => ComparableState::Indeterminate(
                jpa_application::parse_indeterminate_reason("--incomparable-because", reason)?,
            ),
            (None, None) => {
                return Err(usage(
                    OP,
                    "必须交代可比性：--comparability direct|mapped，或 --incomparable-because <原因>。\
                     缺判定即按硬门拦下回归类候选，但原因得是真的，不由本层替选",
                ))
            }
        };
        Ok(DetectOptions {
            dataset_id,
            target,
            domains,
            bindings,
            window: (from, to),
            comparability,
            impact_share: self.impact_share,
            freshness_budget_ms: self.freshness_budget_ms,
            persist: !self.dry_run,
        })
    }
}

/// `jpa root-cause` 命令组（P8 计划 §Stage 8，WP-P8-008~012 的产品入口）。
///
/// 四条命令里**没有一条会执行验证计划**：`verify-plan` 只回答「这份计划能不能下发」，
/// 要采集得回 `jpa diagnose` 的八要素闸门（**O5**）。默认拒绝下被拦下仍返 `Ok`（一个
/// 可审计的判定不是错误），但**退出码非零** —— 与 P7 `jpa diagnose` 同一口径：
/// 「被拦下」与「压根没判」也必须能被脚本区分开（§21.4）。
#[derive(Debug, Subcommand)]
enum RootCauseCommand {
    /// 跑一次根因分析：建会话 → 生成假设 → 装证据 → 评估 → 排序 → 出计划 → 出结论
    Analyze(RootCauseAnalyzeArgs),
    /// 只出排序表（同一份 `analyze`，强制不落库、只渲染排序段）
    Rank(RootCauseAnalyzeArgs),
    /// 单独准入一份验证计划（与 `analyze` 里的批量准入共用同一个闸门实现）
    VerifyPlan(RootCauseVerifyPlanArgs),
    /// 登记一条证据↔假设的关系边（§16.2 强态能真正达到的**唯一正当路径**）
    Relate(RootCauseRelateArgs),
}

/// `jpa root-cause analyze` 与 `jpa report diagnosis` 共享的旋钮。
#[derive(Debug, Args)]
struct RootCauseAnalyzeArgs {
    /// 会话身份（幂等键；同一 id 重复提交不会造出第二个会话）
    #[arg(long, value_name = "ID")]
    session: String,
    /// 诊断目标的实体类型
    #[arg(long, value_name = "TYPE")]
    target_type: String,
    /// 诊断目标的实体 ID
    #[arg(long, value_name = "ID")]
    target_id: String,
    /// 目标半径（§5.3 六档）：必填，退化档（如把整个应用当 JVM 实例）带告警
    #[arg(long, value_name = "SCOPE")]
    scope: String,
    /// 问题陈述（§4.1 必填）。不给 `--symptom`/`--sniff-symptom` 时它是症状反查的唯一入口
    #[arg(long, value_name = "TEXT")]
    problem: String,
    /// 症状分类；缺省由问题陈述反查，认不出即报错（本层不猜症状）。与 `--sniff-symptom` 互斥
    #[arg(long, value_name = "CLASS")]
    symptom: Option<String>,
    /// 从已分析产物嗅探症状（**M2**，痛点 12）：只读 `jpa report <域> --format json` 的产物，
    /// 不重跑分析。命中的症状是工具推断而非用户申报，结论态上限因此压到 POSSIBLE
    #[arg(long, conflicts_with = "symptom")]
    sniff_symptom: bool,
    /// 嗅探输入（可重复）：`jpa report memory|thread|lock --format json` 落盘的 JSON。
    /// 同域给多份时按**最后一份**判定（观测面与报告是 1:1，跨份聚合走 `jpa report timeline`）
    #[arg(long, value_name = "PATH", requires = "sniff_symptom")]
    sniff_input: Vec<std::path::PathBuf>,
    /// 问题窗口起点（epoch 毫秒）
    #[arg(long, value_name = "MS")]
    from: i64,
    /// 问题窗口终点（epoch 毫秒）
    #[arg(long, value_name = "MS")]
    to: i64,
    /// 基线窗口起点（与 `--baseline-to` 成对给；只给一个是用法错）
    #[arg(long, value_name = "MS")]
    baseline_from: Option<i64>,
    /// 基线窗口终点
    #[arg(long, value_name = "MS")]
    baseline_to: Option<i64>,
    /// 参与本次诊断的异常 ID（可重复；其带的证据按 §7.7 记 CORRELATED_WITH，不抬档）
    #[arg(long, value_name = "ID")]
    anomaly: Vec<String>,
    /// 只取这批证据的关系边（可重复；缺省 = 不限制）
    #[arg(long, value_name = "ID")]
    evidence: Vec<String>,
    /// 时钟源标识（§4.3 第 7 项）：缺省即「时间关系兼容」不成立，结论上限压到 POSSIBLE
    #[arg(long, value_name = "ID")]
    clock_source: Option<String>,
    /// 应用版本
    #[arg(long, value_name = "VER")]
    app_version: Option<String>,
    /// 输入数据质量档（由弱到强七档）：必填，不默认成 OBSERVED——把未交代的数据当已观测
    /// 就是给结论抬质量，风险 **R-75** 的入口面
    #[arg(long, value_name = "STATE")]
    quality: String,
    /// 目标 PID（仅供 **O5** 闸门定位句柄，不是身份）
    #[arg(long, value_name = "PID", default_value_t = 0)]
    pid: u32,
    /// 按生产环境档收紧闸门
    #[arg(long)]
    production: bool,
    /// 只跑判定不落库
    #[arg(long)]
    dry_run: bool,
    /// 环境指纹的宿主实体 ID（WP-P8-001 的投影入参；不给则该维落 UNKNOWN 并写明原因）
    #[arg(long, value_name = "ID")]
    host: Option<String>,
    /// 环境指纹的部署实体 ID
    #[arg(long, value_name = "ID")]
    deployment: Option<String>,
    /// 环境指纹的应用实体 ID
    #[arg(long, value_name = "ID")]
    application: Option<String>,
    /// 工作负载指纹的 JVM 版本（WP-P8-002 的七个隔离维之一）
    #[arg(long, value_name = "V")]
    jvm_version: Option<String>,
    /// 容器 CPU 限额
    #[arg(long, value_name = "QUOTA")]
    container_cpu_quota: Option<String>,
    /// 实例规格
    #[arg(long, value_name = "SPEC")]
    instance_spec: Option<String>,
    /// 请求类型
    #[arg(long, value_name = "TYPE")]
    request_type: Option<String>,
    /// 业务时段
    #[arg(long, value_name = "PERIOD")]
    business_period: Option<String>,
    /// 负载阶段
    #[arg(long, value_name = "PHASE")]
    workload_phase: Option<String>,
}

impl RootCauseAnalyzeArgs {
    /// 参数文本 → 服务层选项（`jpa root-cause analyze` 与 `jpa report diagnosis` 共用）。
    ///
    /// 指纹不是「可选装饰」而是会话上下文的一部分（**C3**）：它们由 service 侧的
    /// 投影函数现算，本层不自己拼字段（拼一份就是第二套环境模型）。
    fn to_analyze(
        &self,
        diagnosis: &DiagnosisService,
        operation: &str,
    ) -> Result<AnalyzeOptions, JpaError> {
        let target = entity_ref_of(
            operation,
            &Some(self.target_type.clone()),
            &Some(self.target_id.clone()),
        )?;
        let baseline = match (self.baseline_from, self.baseline_to) {
            (Some(from), Some(to)) => Some((from, to)),
            (None, None) => None,
            _ => {
                return Err(usage(
                    operation,
                    "--baseline-from 与 --baseline-to 必须成对给：只给一端无法构成基线窗口，\
                 而半截窗口会被读成「基线就是那个时刻」",
                ))
            }
        };
        Ok(AnalyzeOptions {
            session_id: self.session.clone(),
            target,
            scope: jpa_application::parse_target_scope(operation, &self.scope)?,
            problem_statement: self.problem.clone(),
            symptom: self
                .symptom
                .as_deref()
                .map(|text| jpa_application::parse_symptom_class(operation, text))
                .transpose()?,
            sniff_symptom: self.sniff_symptom,
            sniff_inputs: self.sniff_input.clone(),
            window: (self.from, self.to),
            baseline,
            anomaly_refs: self.anomaly.clone(),
            evidence_refs: self.evidence.clone(),
            clock_source: self.clock_source.clone(),
            environment: Some(diagnosis.environment_fingerprint(
                self.host.as_deref(),
                self.deployment.as_deref(),
                self.application.as_deref(),
            )?),
            workload: Some(diagnosis.workload_fingerprint(
                self.jvm_version.as_deref(),
                self.app_version.as_deref(),
                self.container_cpu_quota.as_deref(),
                self.instance_spec.as_deref(),
                self.request_type.as_deref(),
                self.business_period.as_deref(),
                self.workload_phase.as_deref(),
            )),
            application_version: self.app_version.clone(),
            data_quality: jpa_application::parse_quality_state(operation, &self.quality)?,
            constraints: None,
            pid: self.pid,
            production: self.production,
            persist: !self.dry_run,
        })
    }
}

/// 这一项必须要：缺了就用法错（退 2），不静默补默认值。
///
/// 猜出来的数据集、窗口或目标身份会让一次检测在错误对象上得出结论，而它看起来
/// 与一次正常检测完全一样——那比一个干脆的用法错危险得多。
fn need<T: Clone>(option: &str, name: &str, value: &Option<T>) -> Result<T, JpaError> {
    value.clone().ok_or_else(|| {
        usage(
            option,
            &format!("缺少 {name}：本层不代填，缺了就报用法错而不是猜一个"),
        )
    })
}

/// 用法错（退出码 2，JPA-06-002 §23.1）。
fn usage(option: &str, message: &str) -> JpaError {
    JpaError::invalid_input(message.to_string())
        .with_operation(option.to_string())
        .with_exit_code(ExitCode::UsageError)
}

/// `--target-type` + `--target-id` → 实体引用（§4.3：异常与假设都必须挂在实体上）。
fn entity_ref_of(
    option: &str,
    kind: &Option<String>,
    id: &Option<String>,
) -> Result<EntityRef, JpaError> {
    let kind = jpa_application::parse_entity_type(option, &need(option, "--target-type", kind)?)?;
    let id = need(option, "--target-id", id)?;
    EntityRef::new(kind, id).ok_or_else(|| usage(option, "目标 ID 为空：引用无目标即断链（§3.4）"))
}

/// `SLOT=METRIC_ID:UNIT:AGGREGATION` → 一份信号绑定。
///
/// 三段缺一即用法错：单位与口径都必须显式给（§5.2 / §5.4），所以下标解构失败
/// 不「补一个 RATIO」——累积计数配 SUM 会得到天文数字，猜出来的绑定点上看不出来。
fn signal_binding_of(option: &str, spec: &str) -> Result<SignalBinding, JpaError> {
    let (slot, rest) = spec.split_once('=').ok_or_else(|| {
        usage(
            option,
            &format!("--bind 必须写成 SLOT=METRIC_ID:UNIT:AGGREGATION，收到: {spec}"),
        )
    })?;
    let slot = SignalSlot::parse(slot.trim()).ok_or_else(|| {
        usage(
            option,
            &format!(
                "--bind 的槽位名不支持: {slot}（可用 {}）",
                SignalSlot::ALL
                    .iter()
                    .map(|item| item.label())
                    .collect::<Vec<_>>()
                    .join("|")
            ),
        )
    })?;
    let [metric_id, unit, aggregation]: [&str; 3] =
        <[&str; 3]>::try_from(rest.split(':').collect::<Vec<_>>()).map_err(|_| {
            usage(
                option,
                &format!("--bind 的后半必须是 METRIC_ID:UNIT:AGGREGATION 三段，收到: {rest}"),
            )
        })?;
    Ok(SignalBinding {
        slot,
        metric_id: metric_id.trim().to_string(),
        unit: jpa_application::parse_metric_unit(option, unit)?,
        aggregation: jpa_application::parse_aggregation(option, aggregation)?,
    })
}

/// `jpa root-cause verify-plan` 的入参。
#[derive(Debug, Args)]
struct RootCauseVerifyPlanArgs {
    /// 已落库的假设 ID（`hypothesis.id`，`analyze` 的输出里有）
    #[arg(long, value_name = "ID")]
    hypothesis: String,
    /// 验证方式（§14 十档）
    #[arg(long, value_name = "METHOD")]
    method: String,
    /// 计划目标（人读一句话）
    #[arg(long, value_name = "TEXT")]
    objective: String,
    /// 时长上界（秒）
    #[arg(long, default_value_t = 60, value_name = "SECS")]
    duration: u64,
    /// 目标 PID
    #[arg(long, value_name = "PID", default_value_t = 0)]
    pid: u32,
    /// 按生产环境档收紧
    #[arg(long)]
    production: bool,
}

/// `jpa root-cause relate` 的入参（写侧，**D-276**）。
#[derive(Debug, Args)]
struct RootCauseRelateArgs {
    /// 假设 ID（必须已在库，否则是孤儿边）
    #[arg(long, value_name = "ID")]
    hypothesis: String,
    /// 证据 ID（极性关系下原件必须在库，§7.4）
    #[arg(long, value_name = "ID")]
    evidence: String,
    /// 关系类型（§7.7 七类：SUPPORTS|CONTRADICTS|QUALIFIES|INDEPENDENT_OF|CORRELATED_WITH|DUPLICATES|DERIVED_FROM）
    #[arg(long, value_name = "KIND")]
    kind: String,
    /// 这条关系的质量档：不得高于证据自身的档（质量注水会当场判红，**R-75**）
    #[arg(long, value_name = "STATE")]
    quality: String,
    /// 为什么这条证据支持/反驳这个假设（进 `evidence_relation.explanation`）
    #[arg(long, value_name = "TEXT", default_value = "")]
    note: String,
}

/// `jpa data` 命令组（计划 §7）。
///
/// 只实装 `import / inspect`：`jvm inspect` 排在 WP-P3-003 之后；线程侧的入口
/// 在 P6 开成了独立的 `jpa thread` / `jpa lock` 命令组（计划 §Stage 6.1），
/// 不挤在本组里，因为 `data` 的语义是“样本入库与体检”而不是“出分析结论”。
#[derive(Debug, Subcommand)]
enum DataCommand {
    /// 导入一份样本：识别 → 完整性校验 → 登记 → Dataset 版本
    Import {
        /// 输入文件路径
        path: PathBuf,
        /// 数据集类型（METRIC/EVENT/PROFILE/TRACE/THREAD/HEAP/GC/ANALYSIS/MIXED），
        /// 缺省由识别结论推断
        #[arg(long = "type", value_name = "TYPE")]
        kind: Option<String>,
        /// 追加导入到既有数据集并推进版本；缺省新建数据集
        #[arg(long, value_name = "DATASET_ID")]
        dataset: Option<String>,
        /// 解析内存预算上限（字节），小于输入大小即在写入前拒绝
        #[arg(long, value_name = "BYTES")]
        memory_limit: Option<u64>,
    },
    /// 体检：格式识别、能力声明、质量摘要、可追溯定位（不产生写入）
    Inspect {
        /// 文件路径，或已登记数据集的 ID（UUID）
        target: String,
        /// 按哪个内存预算体检（字节）。缺省用内置默认预算；给了 `--memory-limit`
        /// 体检才会按你将要导入的那一档预告索引是否装得下（D-389：不传这个旋钮时
        /// 体检永远按默认预算说话，于是它对 GB 级堆说的 `ready` 与执行结果相反）
        #[arg(long, value_name = "BYTES")]
        memory_limit: Option<u64>,
    },
}

/// `jpa cpu` 命令组（计划 §6.1）。
///
/// 与 `jpa data inspect` 同一条纪律：本层只把参数字符串换成 `CpuAnalyzeOptions`，
/// 数字、口径声明、Partial Result 判定全在 `jpa-application::cpu_service`。把
/// `--profile-type` 的合法取值列在这里但不自己建映射表——`parse_profile_type` 是唯一
/// 入口，Desktop 以后开同一个口子时不可能漂出第二套同义词。
#[derive(Debug, Subcommand)]
enum CpuCommand {
    /// 对一个已导入的 Profile 数据集出 Self/Total 热点与火焰图
    Analyze {
        #[command(flatten)]
        args: CpuAnalyzeArgs,
    },
    /// 四维质量检测（丢样 / 时间异常 / 栈缺失 / 权重异常）
    Quality {
        /// 数据集 ID
        #[arg(long, value_name = "DATASET_ID")]
        dataset: String,
    },
}

/// `jpa cpu analyze` 与 `jpa report cpu` 共享的分析旋钮（计划 §6.2）。
///
/// 为什么是一个扁平结构而不是两个命令各列一遍：报告必须与终端结论逐数字一致。
/// 选项集合一旦分叉（比如报告侧漏了 `--key-limit`），「报告说完整、终端说降级」会
/// 变成没人看得见的静默差异。取值合法集仍只写在 `jpa-application` 的解析入口里，
/// 本层只把文本转成枚举并把错话术给用户。
#[derive(Debug, Args)]
struct CpuAnalyzeArgs {
    /// 数据集 ID（UUID，`jpa data import` 的回执里给）
    #[arg(long, value_name = "DATASET_ID")]
    dataset: String,
    /// 统计口径 cpu|wall|alloc|lock；缺省由落库的 sample_type 推断并披露是否推断
    #[arg(long, value_name = "TYPE")]
    profile_type: Option<String>,
    /// 权重单位声明 samples|nanos|millis|micros|bytes：collapsed 导出不含单位，不声明则样本不入合计
    #[arg(long, value_name = "UNIT")]
    weight_unit: Option<String>,
    /// 每轴 Top-N（同时决定 Self/Total 明细行数，不低于 20）
    #[arg(long, default_value_t = jpa_application::DEFAULT_TOP, value_name = "N")]
    top: usize,
    /// 差分模式 baseline|window|version
    #[arg(long, value_name = "MODE")]
    diff: Option<String>,
    /// 基线数据集 ID（`--diff baseline` 必需）
    #[arg(long, value_name = "DATASET_ID")]
    baseline: Option<String>,
    /// 火焰图 JSON 导出路径
    #[arg(long, value_name = "PATH")]
    flame_json: Option<PathBuf>,
    /// 火焰图 SVG 导出路径
    #[arg(long, value_name = "PATH")]
    flame_svg: Option<PathBuf>,
    /// 导出画布宽度（像素）
    #[arg(long, default_value_t = jpa_application::DEFAULT_CANVAS_WIDTH_PX, value_name = "PX")]
    width: f32,
    /// 聚合键预算：超出的键并入残量而不是无界增长
    #[arg(long, value_name = "N")]
    key_limit: Option<usize>,
}

impl CpuAnalyzeArgs {
    /// 参数文本 → 服务层选项。`operation` 只用于错误归属与日志字段，映射表不在这里。
    fn to_options(&self, operation: &str) -> Result<CpuAnalyzeOptions, JpaError> {
        let mut options = CpuAnalyzeOptions {
            top: self.top,
            flame_json: self.flame_json.clone(),
            flame_svg: self.flame_svg.clone(),
            canvas_width_px: self.width,
            key_limit: self.key_limit,
            ..CpuAnalyzeOptions::default()
        };
        if let Some(text) = &self.profile_type {
            options.profile_type = Some(parse_profile_type(text).ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "--profile-type 取值不支持: {text}（可用 cpu|wall|alloc|lock）"
                ))
                .with_operation(operation.to_string())
            })?);
        }
        if let Some(text) = &self.weight_unit {
            options.weight_unit = Some(parse_weight_unit(text).ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "--weight-unit 取值不支持: {text}（可用 samples|nanos|millis|micros|bytes）"
                ))
                .with_operation(operation.to_string())
            })?);
        }
        if let Some(text) = &self.diff {
            options.diff = Some(DiffMode::parse(text).ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "--diff 取值不支持: {text}（可用 baseline|window|version）"
                ))
                .with_operation(operation.to_string())
            })?);
        }
        if let Some(text) = &self.baseline {
            options.baseline = Some(dataset_id_of(text, operation)?);
        }
        Ok(options)
    }
}

// `jpa memory`：HPROF 快照的直方图 / 支配树 / 泄漏候选（WP-P5-005~009）。
//
// 与 `jpa cpu` 同范式：判定全在 `MemoryService`，本层只把文本转成选项并给错话术；
// 入口是文件路径（D-87：B 臂列式未实装，数据集回读通道在下一轮）。
#[derive(Debug, Subcommand)]
enum MemoryCommand {
    /// 对一个 HPROF 堆快照出直方图 / 支配树 / 泄漏候选
    Analyze {
        #[command(flatten)]
        args: MemoryAnalyzeArgs,
    },
}

/// `jpa memory analyze` 与 `jpa report memory` 共享的分析旋钮（同 `CpuAnalyzeArgs` 范式）。
#[derive(Debug, Args)]
struct MemoryAnalyzeArgs {
    /// HPROF 文件路径（`JAVA PROFILE 1.0.x` 魔数不匹配时入口层即报错）
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
    /// 可达性策略 strong_only|strong_soft|strong_weak|all_refs（缺省 strong_only）
    #[arg(long, value_name = "POLICY")]
    policy: Option<String>,
    /// 类直方图与大对象 Top-N
    #[arg(long, default_value_t = 20, value_name = "N")]
    top: usize,
    /// 大对象阈值（字节）
    #[arg(long, default_value_t = 1_048_576, value_name = "BYTES")]
    big_threshold: u32,
    /// 内存预算（字节）。缺省用内置保守预算；调小会更早触发索引预算耗尽（**D-383**：
    /// 过去这个旋钮根本不存在，报告打印的预算与实际生效的预算是两个数）
    #[arg(long, value_name = "BYTES")]
    memory_limit: Option<u64>,
    /// 基线快照（**M3**）：给出后报告多出 `cross_dump` 段与候选走势。
    ///
    /// 它不是免费旋钮：成本 = **两次完整分析**（两份都要重解析 + 重建图 +
    /// 重建支配树），本轮没有持久化边表。`--policy` / `--top` / `--memory-limit`
    /// 同时作用于两侧，不接受分开调；与 `--file` 指同一份文件时退 2。
    #[arg(long, value_name = "PATH")]
    baseline: Option<PathBuf>,
    /// 补充的单例类观察规则（可重复）：`CLASS=MAX`；`!CLASS=MAX` 才允许覆盖内置上限。
    ///
    /// 内置表先匹配，未命中才轮到本项；与内置同名且未加 `!` 的条目会被丢弃并在
    /// 报告 caveats 里点名（静默采纳等于静默改写内置口径）。配置文件层的
    /// `analysis.singleton_rules` 同样生效，同名时本 flag 优先。
    #[arg(long = "extra-singleton-rule", value_name = "CLASS=MAX")]
    extra_singleton_rule: Vec<String>,
}

impl MemoryAnalyzeArgs {
    /// 参数文本 → 服务层选项。`operation` 只用于错误归属。
    ///
    /// `config_rules` 必须是配置层里的那份（两个调用点共用，否则
    /// `jpa memory analyze` 与 `jpa report memory` 的规则口径会分叉）。
    fn to_options(
        &self,
        operation: &str,
        config_rules: &[String],
    ) -> Result<MemoryAnalyzeOptions, JpaError> {
        let mut options = MemoryAnalyzeOptions {
            file: self.file.clone(),
            top: self.top,
            big_threshold_bytes: self.big_threshold,
            baseline_file: self.baseline.clone(),
            extra_singleton_rules: jpa_application::parse_singleton_rules(
                config_rules,
                &self.extra_singleton_rule,
                operation,
            )?,
            ..MemoryAnalyzeOptions::default()
        };
        if let Some(text) = &self.policy {
            options.policy = Some(parse_policy_label(text).ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "--policy 取值不支持: {text}（可用 {}）",
                    admitted_policy_labels()
                ))
                .with_operation(operation.to_string())
            })?);
        }
        if let Some(bytes) = self.memory_limit {
            if bytes == 0 {
                return Err(JpaError::invalid_input(
                    "--memory-limit 必须大于 0（0 不是「不限」，而是让第一条记录就撞预算）",
                )
                .with_operation(operation.to_string()));
            }
            options.memory_limit_bytes = bytes;
        }
        Ok(options)
    }
}

// `jpa gc`：GC Log 的分臂指标与效率（WP-P5-010~011，D-88：CLI 从 --file 现读现算）。
#[derive(Debug, Subcommand)]
enum GcCommand {
    /// 从 GC Log 文件出按 CollectorFamily 分臂的指标与效率
    Metrics {
        #[command(flatten)]
        args: GcMetricsArgs,
    },
}

/// `jpa gc metrics` 与 `jpa report gc` 共享的分析旋钮。
#[derive(Debug, Args)]
struct GcMetricsArgs {
    /// GC Log 文件路径
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
    /// 事件窗口起点（epoch 毫秒；缺省不限）
    #[arg(long, value_name = "MS")]
    window_start: Option<i64>,
    /// 事件窗口终点（epoch 毫秒；缺省不限）
    #[arg(long, value_name = "MS")]
    window_end: Option<i64>,
}

impl GcMetricsArgs {
    /// 参数文本 → 服务层选项。
    fn to_options(&self) -> GcAnalyzeOptions {
        GcAnalyzeOptions {
            window_start_ms: self.window_start,
            window_end_ms: self.window_end,
            collector_filter: None,
        }
    }
}

// ---------------------------------------------------------------------------
// `jpa thread` / `jpa lock` / `jpa trace`（P6 计划 §Stage 6.1，WP-P6-001~012）。
//
// 与 `jpa memory` / `jpa gc` 完全同范式：本层只把旋钮转成 options，判定、
// 口径、Partial Result 全在 service。三个子命令组共享一份 args 结构体，因为
// 四个 `thread` 子命令不是四次不同的分析——它们是同一次分析的四个剖面。
//
// 因此两个硬约束：
// 1. `jpa thread lifecycle` 与 `jpa thread deadlock` 的 `--json` 输出逐字节相同（同一
//    份 `ThreadAnalysisReport`），子命令只选人读摘要的侧重面。拆开跑会开第二个真相。
// 2. 非 `--json` 摘要必须把三条免责段排在任何数字之前。入口层自己拼字符串最容易
//    破的就是这条，所以黑盒测试逐命令验证（`tests/thread_lock_trace.rs`）。
//
// 入口一律是 `--file` 直读（D-87 / D-88 先例）：数据集回读通道未实装，本轮不承诺。
// ---------------------------------------------------------------------------

/// `jpa thread`：Thread Dump 文本的线程侧分析（WP-P6-001~003）。
#[derive(Debug, Subcommand)]
enum ThreadCommand {
    /// 线程状态分布与跨快照迁移（单次快照只出分布，不出迁移）
    Lifecycle {
        #[command(flatten)]
        args: ThreadAnalyzeArgs,
    },
    /// 虚拟线程、载体与 pinning 事实
    Virtual {
        #[command(flatten)]
        args: ThreadAnalyzeArgs,
    },
    /// 线程池分组与饱和口径
    Pool {
        #[command(flatten)]
        args: ThreadAnalyzeArgs,
    },
    /// 死锁候选环与 JVM 自述对账（只出候选，不出确认）
    Deadlock {
        #[command(flatten)]
        args: ThreadAnalyzeArgs,
    },
}

/// `jpa thread *` 与 `jpa report thread` 共享的分析旋钮。
#[derive(Debug, Args)]
struct ThreadAnalyzeArgs {
    /// Thread Dump 文本路径（一份文件内可含多份快照，按 `Full thread dump` 切分）
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
    /// 第二份快照路径；缺省时生命周期段不产出迁移
    #[arg(long, value_name = "PATH")]
    second_file: Option<PathBuf>,
    /// 补充的池命名模式（可重复）：`*` 任意一段、`#` 一段数字，**不是正则**。
    ///
    /// 内置表先匹配，未命中才轮到本项；两条都没命中才退回通用切分。
    #[arg(long = "extra-pool-prefix", value_name = "PATTERN")]
    extra_pool_prefix: Vec<String>,
}

impl ThreadAnalyzeArgs {
    fn to_options(&self) -> ThreadAnalyzeOptions {
        ThreadAnalyzeOptions {
            file: self.file.clone(),
            second_file: self.second_file.clone(),
            extra_pool_prefix: self.extra_pool_prefix.clone(),
        }
    }
}

/// `jpa lock`：锁竞争与锁图投影（WP-P6-004~006）。
#[derive(Debug, Subcommand)]
enum LockCommand {
    /// 分口径的竞争记录与热点榜（四口径永不合并）
    Contention {
        #[command(flatten)]
        args: LockAnalyzeArgs,
    },
    /// 等待图的逐锁视图投影
    Graph {
        #[command(flatten)]
        args: LockAnalyzeArgs,
    },
}

/// `jpa lock *` 与 `jpa report lock` 共享的分析旋钮。
#[derive(Debug, Args)]
struct LockAnalyzeArgs {
    /// Thread Dump 文本路径（与 `jpa thread` 同一份输入，同一张等待图）
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
    /// 第二份快照路径；缺省时竞争段一律判「只有单次快照」
    #[arg(long, value_name = "PATH")]
    second_file: Option<PathBuf>,
    /// 热点榜 Top-N
    #[arg(long, default_value_t = 10, value_name = "N")]
    top: usize,
}

impl LockAnalyzeArgs {
    fn to_options(&self) -> LockAnalyzeOptions {
        LockAnalyzeOptions {
            file: self.file.clone(),
            second_file: self.second_file.clone(),
            top: self.top,
        }
    }
}

/// `jpa trace`：OTLP 调用链分析（WP-P6-007~009、WP-P6-012）。
#[derive(Debug, Subcommand)]
enum TraceCommand {
    /// 调用树与父链缺口（悬空父不补、不当根、不合成虚拟根）
    Tree {
        #[command(flatten)]
        args: TraceAnalyzeArgs,
    },
    /// 关键路径与并行分支（时间重叠永不变成边）
    CriticalPath {
        #[command(flatten)]
        args: TraceAnalyzeArgs,
    },
    /// 与线程 / 锁 / Profile / GC 的五维证据关联
    Link {
        #[command(flatten)]
        args: TraceAnalyzeArgs,
    },
}

/// `jpa trace *` 与 `jpa report trace` 共享的分析旋钮。
#[derive(Debug, Args)]
struct TraceAnalyzeArgs {
    /// OTLP 导出件路径（protobuf 或 proto3 JSON，由内容证据判定）
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
    /// 可选 Thread Dump 文本，供线程与锁两维关联；缺省时该两臂声明为未供
    #[arg(long, value_name = "PATH")]
    thread_dump: Option<PathBuf>,
    /// 关键路径的焦点 Span（原始标识子串）；缺省时不枚举重叠
    #[arg(long, value_name = "SPAN")]
    focus: Option<String>,
    /// 上溯父链的最大跳数
    #[arg(long, value_name = "N")]
    max_hops: Option<usize>,
}

impl TraceAnalyzeArgs {
    fn to_options(&self) -> TraceAnalyzeOptions {
        TraceAnalyzeOptions {
            file: self.file.clone(),
            thread_dump: self.thread_dump.clone(),
            focus: self.focus.clone(),
            max_hops: self.max_hops,
        }
    }
}

/// --json 的统一信封。
#[derive(serde::Serialize)]
struct Envelope<T> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ErrorBody>,
}

#[derive(serde::Serialize)]
struct ErrorBody {
    /// 退出码标签，与 `code` 一一对应
    code_label: String,
    /// 进程退出码数值
    code: i32,
    /// 错误类别标签
    kind: String,
    message: String,
}

impl ErrorBody {
    fn of(err: &JpaError) -> Self {
        Self {
            code_label: err.exit_code().label().to_string(),
            code: err.exit_code().as_i32(),
            kind: err.kind().label().to_string(),
            message: err.summary().to_string(),
        }
    }
}

fn main() -> ProcessExitCode {
    // **R6**：在解析参数之前先把控制台输出码页条件性地切成 UTF-8（痛点 18）。
    // 闸门三条都在 `jpa_kernel::console` 里：非 Windows / 已是 65001 / stdout 不是
    // tty 且未显式强制 ⇒ 一个字节都不动，所以 `parity.rs` 的字节断言与
    // 「stderr 为空」不会被本行影响。切不动也只是静默降级，不阻断命令。
    let _ = console_switch();
    // clap 的解析错误按 JPA-06-002 §23.1 归入 2（用法错误），
    // 且必须写 stderr，不能污染 `--json` 的 stdout。
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let raw = err.to_string();
            if err.use_stderr() {
                eprintln!("{raw}");
                return ProcessExitCode::from(ExitCode::UsageError.as_i32() as u8);
            }
            // --help / --version 走 stdout 且视为成功
            println!("{raw}");
            return ProcessExitCode::from(ExitCode::Success.as_i32() as u8);
        }
    };

    match run(&cli) {
        Ok(outcome) => {
            let code = outcome.exit_code;
            let text = outcome.text;
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            // `--events` 下 stdout 已经被 NDJSON 逐行写满（JPA-06-002 §21.5：同一通道
            // 不得混两种形态），这里再补一个空行就会让 `jq -c` 读到一条空记录。
            if !text.is_empty() {
                let _ = lock.write_all(text.as_bytes());
                let _ = lock.write_all(b"\n");
            }
            let _ = lock.flush();
            ProcessExitCode::from(code.as_i32() as u8)
        }
        Err(err) => {
            emit_error(&cli, &err);
            ProcessExitCode::from(err.exit_code().as_i32() as u8)
        }
    }
}

struct Outcome {
    exit_code: ExitCode,
    text: String,
}

impl Outcome {
    fn new<T: serde::Serialize>(cli: &Cli, code: ExitCode, data: &T) -> Self {
        Self {
            exit_code: code,
            text: if cli.json {
                let envelope = Envelope {
                    ok: code == ExitCode::Success,
                    data: Some(data),
                    error: None,
                };
                serde_json::to_string_pretty(&envelope).unwrap_or_else(|_| "{}".to_string())
            } else {
                human(&data)
            },
        }
    }

    fn json_only<T: serde::Serialize>(cli: &Cli, code: ExitCode, data: &T) -> Self {
        // 机器可读输出不受 --json 影响：报告类命令本身就只有 JSON 形态
        let _ = cli;
        Self {
            exit_code: code,
            text: serde_json::to_string_pretty(data).unwrap_or_else(|_| "{}".to_string()),
        }
    }

    /// 结果已经由 NDJSON 事件流逐行写到 stdout 的命令用这条：文本体留空，
    /// 由 `main()` 跳过写入（§21.5 的 NDJSON Stream 与「结果数据」不共享一份文档）。
    fn streamed(code: ExitCode) -> Self {
        Self {
            exit_code: code,
            text: String::new(),
        }
    }
}

/// `jpa version` 的输出面（WP-P9-012 / 入口文档 **C5**）。
///
/// 三块拼在一起，是因为规范对同一个命令提了两件不同的事：
///
/// - 07-010 §4.3/§4.4：九类版本对象 + 制品识别面（build_id / git / 时间 / triple）；
/// - JPA-07-006 §20.1：任务子系统模块清单（`AppVersion.modules`）。
///
/// 只给前者会删掉已交付的后者，只给后者则 §4.3 未满足，故 `#[serde(flatten)]` 把
/// §4.4 的字段铺平（机器读方按名字取，不必多一层嵌套），另加 `nine_versions` 有序数组
/// 把 §4.3 的九类按顺序保留（对象字段无序，而「九类」这件事需要一个可数的列）。
#[derive(serde::Serialize)]
struct VersionSurface {
    /// §4.4 统一版本信息（十字段 + 三类可选）
    #[serde(flatten)]
    product: ProductVersionInfo,
    /// 既有机器读面的 `version` 键（JPA-07-006 §20.1 的 `AppVersion.version`）。
    ///
    /// 它从 P1 起就在 `jpa version --json` 的 `data` 里，`tests/parity.rs` 按这个名字取。
    /// §4.3 把字段改名为 `product_version` 是一次重命名而不是删除：不留这个别名，
    /// 就是在本轮顺手把已发布面改坏（计划只授权**加**九类，没授权删旧键）。
    version: String,
    /// §4.3 九类视图，与 `NINE_VERSION_LABELS` 同序
    nine_versions: Vec<NineVersion>,
    /// 产品名
    name: String,
    /// Rust 工具链通道
    rustc: String,
    /// 任务子系统模块清单（JPA-07-006 §20.1）
    modules: Vec<String>,
}

/// 一类版本。标签用 `&'static str` 而不是 `String`：它只能是
/// `NINE_VERSION_LABELS` 里那九个，拼写错误不该有一个合法出口。
#[derive(serde::Serialize)]
struct NineVersion {
    /// 类别标签
    label: &'static str,
    /// 取值；未能由本进程证明的类给 `UNSET`
    value: String,
}

impl VersionSurface {
    fn of(service: &ApplicationService) -> Self {
        let mut product = service.product_version();
        // CLI 自己报自己的版本（取**本 crate** 的 `CARGO_PKG_VERSION`）。本仓所有 jpa-*
        // 同版发布（§4.1 统一版本），所以它与 product_version 同值不是巧合；分开取才有
        // 07-010 §10.4「CLI 可独立升级」那一天的正确形状。
        product.cli_version = Some(env!("CARGO_PKG_VERSION").to_string());
        product.skill_version = shipped_skill_version();
        product.native_component_version = shipped_agent_version();
        let legacy: AppVersion = service.version();
        let nine_versions = product
            .nine_versions()
            .into_iter()
            .map(|(label, value)| NineVersion { label, value })
            .collect();
        Self {
            version: product.product_version.clone(),
            nine_versions,
            name: legacy.name,
            rustc: legacy.rustc,
            modules: legacy.modules,
            product,
        }
    }

    /// 人读面：先九类（§4.3 的叙述顺序），后制品面与模块清单。
    fn text(&self) -> String {
        let mut out = self.product.text();
        out.push_str(&format!("{:<22}{}\n", "name", self.name));
        out.push_str(&format!("{:<22}{}\n", "rustc", self.rustc));
        out.push_str(&format!("{:<22}{}\n", "modules", self.modules.join(",")));
        out
    }
}

/// Agent Skill Version（§4.3 第七类）：从**随包 shipped 的十份 manifest** 聚合。
///
/// 不另写一个 `SKILL_VERSION` 常量：manifest 的 `skill.version` 就是 Skill 包自己的版本
/// （exporter 拿它算 sha256），再引一个常量就是给漂移开第二个口子。十份同版时给那一个
/// 版本；不同版时给「N 个版本并存 + 清单」而不是只取第一份——只取第一份会把「十臂
/// 不同步」这个事实遮起来。
fn shipped_skill_version() -> Option<String> {
    let manifests = jpa_agent_skill::shipped::manifests().ok()?;
    let mut versions: Vec<&str> = manifests.iter().map(|m| m.skill.version.as_str()).collect();
    versions.sort_unstable();
    versions.dedup();
    match versions.as_slice() {
        [] => None,
        [only] => Some((*only).to_string()),
        many => Some(format!("{} 臂并存:{}", many.len(), many.join("/"))),
    }
}

/// Native Component Version（§4.3 第八类）：从**制品自身**读回 agent dylib 的构建标识。
///
/// 为什么只能读文件：`agent-jvmti` 是 `crate-type = ["cdylib"]` 且 `[lib] test = false`，
/// 并由架构守护 `agent_jvmti_is_not_linked_into_any_rlib` 钉住「不被任何 rlib 依赖」，
/// 所以 Rust 侧**没有合法的引用点**能拿到 `env!("JPA_AGENT_JVMTI_BUILD")`。而 build.rs
/// 已把该串以 `-DJPA_AGENT_BUILD` 编进 `.rodata`，`strings` 能取回——制品里那个串才是
/// 「随本安装包交付的那份 agent 是多少」的答案（未随包时为 `None` ⇒ 文本面打 `UNSET`）。
fn shipped_agent_version() -> Option<String> {
    agent_dylib_candidates()
        .into_iter()
        .filter_map(|path| std::fs::read(path).ok())
        .find_map(|bytes| read_agent_build_tag(&bytes))
}

/// 候选路径：环境变量显式指定 > 与可执行文件同目录 > macOS `.app` 的两处资源目录。
///
/// `.app` 里 `Contents/MacOS/jpa` 与 `Contents/Resources/` 不是同一目录，而开发树下
/// `target/debug/jpa` 与 `target/debug/libjpa_agent_jvmti.dylib` 同目录——两种布局都
/// 得看见，否则 `jpa version` 在开发树里报 UNSET、在包里又报另一个，等于没一个对。
fn agent_dylib_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(explicit) = std::env::var_os("JPA_AGENT_DYLIB").map(PathBuf::from) {
        out.push(explicit);
    }
    let file = if cfg!(target_os = "macos") {
        "libjpa_agent_jvmti.dylib"
    } else if cfg!(target_os = "windows") {
        "jpa_agent_jvmti.dll"
    } else {
        "libjpa_agent_jvmti.so"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(file));
            out.push(dir.join("..").join("Resources").join(file));
            out.push(dir.join("..").join("Frameworks").join(file));
        }
    }
    out
}

/// 制品里的构建标识前缀（build.rs 下发：`jpa-agent/{版本}+{jdk}#{hash}+vt=…`）。
const AGENT_TAG_PREFIX: &[u8] = b"jpa-agent/";
/// 取值上限：防把整个 `.rodata` 当前缀后面的版本串吃进来。
const AGENT_TAG_MAX: usize = 128;

fn read_agent_build_tag(bytes: &[u8]) -> Option<String> {
    let at = bytes
        .windows(AGENT_TAG_PREFIX.len())
        .position(|window| window == AGENT_TAG_PREFIX)?;
    let tail = &bytes[at..(at + AGENT_TAG_MAX).min(bytes.len())];
    let end = tail
        .iter()
        .position(|byte| !byte.is_ascii_graphic())
        .unwrap_or(tail.len());
    if end <= AGENT_TAG_PREFIX.len() {
        return None;
    }
    String::from_utf8(tail[..end].to_vec()).ok()
}

/// 非 `--json` 形态下的兜底渲染：DTO 自带 Display 的用 Display，否则退回紧凑 JSON。
///
/// `jpa version` 不走这条路：它的九类面需要**固定行序与标签对齐**，由
/// [`VersionSurface::text`] 自己给出。
fn human<T: serde::Serialize>(data: &T) -> String {
    serde_json::to_string_pretty(data).unwrap_or_else(|_| "{}".to_string())
}

fn emit_error(cli: &Cli, err: &JpaError) {
    if cli.json {
        let envelope: Envelope<Option<serde_json::Value>> = Envelope {
            ok: false,
            data: None,
            error: Some(ErrorBody::of(err)),
        };
        let text = serde_json::to_string_pretty(&envelope).unwrap_or_else(|_| "{}".to_string());
        // 错误信封同样走 stdout，便于管道统一解析；人读诊断走 stderr。
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        let _ = writeln!(lock, "{text}");
        let _ = lock.flush();
        eprintln!("jpa: {}", err.summary());
    } else {
        eprintln!("jpa: {}", err.summary());
        eprintln!(
            "     退出码 {} ({})",
            err.exit_code().as_i32(),
            err.exit_code().label()
        );
        eprintln!("     建议：{}", err.exit_code().guidance());
    }
}

fn run(cli: &Cli) -> Result<Outcome, JpaError> {
    let service = build(cli)?;
    match &cli.command {
        Command::Version => {
            // WP-P9-012（计划 §Stage 8 / C5）：`jpa version` 必须输出**九版本对象**
            // （07-010 §4.3），而不是只有一个产品版本。老的 `AppVersion` 面（模块清单 /
            // rustc 通道）不删——它是 JPA-07-006 §20.1 的结构差异登记，两者合并成
            // [`VersionSurface`] 一次给出。
            let surface = VersionSurface::of(&service);
            if cli.json {
                Ok(Outcome::new(cli, ExitCode::Success, &surface))
            } else {
                Ok(Outcome {
                    exit_code: ExitCode::Success,
                    text: surface.text(),
                })
            }
        }
        Command::Doctor { verbose } => {
            let report = service.doctor();
            let code = report.exit_code();
            if cli.json {
                Ok(Outcome::new(cli, code, &report))
            } else {
                Ok(Outcome {
                    exit_code: code,
                    text: render_doctor(&report, *verbose),
                })
            }
        }
        Command::Config(sub) => run_config(cli, &service, sub),
        Command::Task(sub) => run_task(cli, &service, sub),
        Command::Report(sub) => run_report(cli, &service, sub),
        Command::Data(sub) => run_data(cli, &service, sub),
        Command::Cpu(sub) => run_cpu(cli, &service, sub),
        Command::Memory(sub) => run_memory(cli, &service, sub),
        Command::Gc(sub) => run_gc(cli, &service, sub),
        Command::Thread(sub) => run_thread(cli, &service, sub),
        Command::Lock(sub) => run_lock(cli, &service, sub),
        Command::Trace(sub) => run_trace(cli, &service, sub),
        Command::Jvm(sub) => run_jvm(cli, &service, sub),
        Command::Monitor(sub) => run_monitor(cli, &service, sub),
        Command::Diagnose(sub) => run_diagnose(cli, &service, sub),
        Command::Anomaly(sub) => run_anomaly(cli, &service, sub),
        Command::RootCause(sub) => run_root_cause(cli, &service, sub),
        Command::Skill(sub) => run_skill(cli, &service, sub),
        Command::Batch(sub) => run_batch(cli, &service, sub),
        Command::Release(sub) => run_release(cli, &service, sub),
    }
}

/// 装配应用服务。
///
/// 返回 `Arc` 不是为了共享可变性，而是因为 `SkillRuntime::local` 的构造签名就要
/// `&Arc<ApplicationService>`（能力侧要跨任务持有服务句柄）；`jpa skill` / `jpa batch`
/// 与其余命令共用同一次装配，不另建一条“Skill 专用”服务链。
fn build(cli: &Cli) -> Result<Arc<ApplicationService>, JpaError> {
    let mut overrides: Vec<(&str, String)> = Vec::new();
    if let Some(dir) = &cli.data_dir {
        overrides.push(("data_dir", dir.display().to_string()));
    }
    if cli.verbose {
        overrides.push(("log_level", "debug".to_string()));
    }
    let borrowed: Vec<(&str, &str)> = overrides.iter().map(|(k, v)| (*k, v.as_str())).collect();
    // 读侧必须把 `--data-dir` 当候选（入口文档 **D-344**）：`set_config` 在装载未命中
    // 文件时把配置写到 `<data_dir>/config.json`，而原 `load_config` 只看 `~/.jpa` 与
    // 项目目录——于是便携实例里 `jpa config set` 报成功、文件确实在盘上，下一个
    // 进程却从不读它（07-010 §13.5 第六项「配置可恢复」不成立）。
    let mut loaded = load_config_for_data_dir(&borrowed, cli.data_dir.as_deref())?;
    if let Some(dir) = &cli.data_dir {
        // 只换目录，不重造配置。原先这里是 `AppConfig::with_data_dir(..)`，它带
        // `..Self::default()`，会把用户文件层与环境变量层已生效的预算 / 安全约束 /
        // 日志级别全部抹回内置默认——同一个 `--data-dir` 参数顺便改写了用户的配置。
        loaded.config.rebase_data_dir(dir.clone());
    }
    let mut options = ServiceOptions::new(principal(), "cli");
    if cli.ephemeral {
        options = options.ephemeral();
    }
    if cli.approve {
        options = options.approved();
    }
    if !cli.quiet {
        // 初始化失败不阻断命令本身：日志属于可降级能力，但降级要显式告知。
        if let Err(err) = jpa_application::init_telemetry(&loaded.config, !cli.quiet) {
            eprintln!("jpa: 日志初始化降级为 stderr（{}）", err.summary());
        }
    }
    Ok(Arc::new(ApplicationService::bootstrap(&loaded, options)?))
}

fn principal() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

fn run_config(
    cli: &Cli,
    service: &ApplicationService,
    sub: &ConfigCommand,
) -> Result<Outcome, JpaError> {
    match sub {
        ConfigCommand::Show { sources } => {
            #[derive(serde::Serialize)]
            struct Show {
                config: AppConfig,
                layers: Vec<String>,
                file: PathBuf,
                /// `--sources` 时给出「键 → 生效层」；省略时不输出
                #[serde(skip_serializing_if = "Option::is_none")]
                origins: Option<BTreeMap<String, &'static str>>,
            }
            let show = Show {
                config: service.config(),
                layers: service.config_layers().to_vec(),
                file: service.config_file_path(),
                origins: sources.then(|| service.config_key_origins().clone()),
            };
            Ok(Outcome::new(cli, ExitCode::Success, &show))
        }
        ConfigCommand::Get { key } => {
            let value = lookup(&service.config(), key)?;
            #[derive(serde::Serialize)]
            struct One {
                key: String,
                value: String,
            }
            Ok(Outcome::new(
                cli,
                ExitCode::Success,
                &One {
                    key: key.clone(),
                    value,
                },
            ))
        }
        ConfigCommand::Set { key, value } => {
            let next = service.set_config(key, value)?;
            #[derive(serde::Serialize)]
            struct Set {
                key: String,
                applied: String,
                config: AppConfig,
            }
            Ok(Outcome::new(
                cli,
                ExitCode::Success,
                &Set {
                    key: key.clone(),
                    applied: value.clone(),
                    config: next,
                },
            ))
        }
        ConfigCommand::Validate => {
            let config = service.config();
            config.validate()?;
            #[derive(serde::Serialize)]
            struct Valid {
                ok: bool,
                schema_version: u32,
                checked_keys: usize,
            }
            Ok(Outcome::new(
                cli,
                ExitCode::Success,
                &Valid {
                    ok: true,
                    schema_version: config.schema_version,
                    checked_keys: AppConfig::WRITABLE_KEYS.len(),
                },
            ))
        }
        ConfigCommand::Path => {
            #[derive(serde::Serialize)]
            struct P {
                path: String,
                exists: bool,
            }
            let path = service.config_file_path();
            let exists = path.is_file();
            Ok(Outcome::new(
                cli,
                ExitCode::Success,
                &P {
                    path: path.display().to_string(),
                    exists,
                },
            ))
        }
    }
}

fn lookup(config: &AppConfig, key: &str) -> Result<String, JpaError> {
    if !AppConfig::WRITABLE_KEYS.contains(&key) && !key.starts_with("log.components.") {
        return Err(JpaError::with_kind(
            jpa_kernel::ErrorKind::InvalidInput,
            format!("未知配置项 {key}"),
        )
        .with_operation("config.get")
        .with_exit_code(ExitCode::ConfigError)
        .with_diagnostic("known_keys", AppConfig::WRITABLE_KEYS.join(",")));
    }
    // 单一事实源：键的解析与渲染全部委交 application 层，CLI 不再维护自己的 match 表
    // （JPA-07-001 §16.1/§16.3；避免 CLI / Desktop / 结构体三处键清单漂移）。
    config.get_key(key).ok_or_else(|| {
        JpaError::with_kind(
            jpa_kernel::ErrorKind::InternalFailure,
            format!("配置项 {key} 缺少读取分支"),
        )
        .with_operation("config.get")
    })
}

fn parse_task_id(raw: &str) -> Result<jpa_kernel::TaskId, JpaError> {
    jpa_kernel::TaskId::parse(raw).map_err(|err| {
        JpaError::with_kind(
            jpa_kernel::ErrorKind::InvalidInput,
            format!("任务 ID 非法: {err}"),
        )
        .with_operation("task.parse_id")
        .with_exit_code(ExitCode::UsageError)
        .with_target(raw.to_string())
    })
}

fn run_task(
    cli: &Cli,
    service: &ApplicationService,
    sub: &TaskCommand,
) -> Result<Outcome, JpaError> {
    match sub {
        TaskCommand::Submit {
            task_type,
            cpu_busy,
            cancel_after,
            name,
            wait,
        } => {
            if task_type != "demo" {
                return Err(JpaError::with_kind(
                    jpa_kernel::ErrorKind::UnsupportedVersion,
                    format!("P1 未实装 --type {task_type}，当前仅支持 demo"),
                )
                .with_operation("task.submit")
                .with_exit_code(ExitCode::CapabilityUnsupported)
                .with_target(task_type.clone()));
            }
            // 与 Desktop 走同一个 UseCase：run_demo_scenario_named 是 DoD1 的对齐锚点。
            let summary: ScenarioSummary =
                service.run_demo_scenario_named(name, *cpu_busy, *cancel_after, *wait)?;
            if cancel_after.is_none() && summary.task.state != "COMPLETED" {
                eprintln!("jpa: 演示任务未以完成收尾（state={}）", summary.task.state);
            }
            let code = exit_code_of(&summary.task.state);
            Ok(Outcome::new(cli, code, &summary))
        }
        TaskCommand::List { active, limit } => {
            let mut tasks = service.list_tasks(*active)?;
            tasks.truncate(*limit);
            #[derive(serde::Serialize)]
            struct List {
                count: usize,
                tasks: Vec<TaskDto>,
            }
            Ok(Outcome::new(
                cli,
                ExitCode::Success,
                &List {
                    count: tasks.len(),
                    tasks,
                },
            ))
        }
        TaskCommand::Status { task_id } => {
            let id = parse_task_id(task_id)?;
            let dto = service.task_status(id)?;
            Ok(Outcome::new(cli, ExitCode::Success, &dto))
        }
        TaskCommand::Cancel { task_id, reason } => {
            let id = parse_task_id(task_id)?;
            let effect = service.cancel_task(id, reason)?;
            let dto = service.task_status(id)?;
            #[derive(serde::Serialize)]
            struct Cancel {
                effect: &'static str,
                task: TaskDto,
            }
            Ok(Outcome::new(
                cli,
                ExitCode::Cancelled,
                &Cancel {
                    effect: effect.label(),
                    task: dto,
                },
            ))
        }
        // 中断任务的重启恢复演示（计划 §Stage 7：`jpa task recover`）。
        //
        // `bootstrap` 不会自动跑恢复，因此这条命令是真实的一次现场扫描：上一进程被 kill
        // 掉时留在库里的未终结任务会在这里被分成续跑 / 重跑 / 放弃 / 阻塞四分类。
        TaskCommand::Recover => {
            let report = service.recover()?;
            // 有阻塞项就不能报 0：§23.1 的 19（未知状态）专门留给「需人工介入」，
            // 把它当成成功会让编排脚本误认为中断任务已全部处置完毕。
            let code = if report.is_clean() {
                ExitCode::Success
            } else {
                ExitCode::UnknownState
            };
            if !cli.json {
                eprintln!("jpa: {}", report.summary());
            }
            Ok(Outcome::new(cli, code, &report))
        }
    }
}

fn exit_code_of(state: &str) -> ExitCode {
    match state {
        "COMPLETED" => ExitCode::Success,
        "CANCELLED" => ExitCode::Cancelled,
        "FAILED" => ExitCode::GeneralFailure,
        _ => ExitCode::Success,
    }
}

/// 一次 Skill 调用的 §28.4 结构化结果投影。
///
/// 七个契约项（Status / Task ID / Result Reference / Findings / Evidence References /
/// Warnings / Errors）全部取自 `SkillRuntime` 那一次运行，本层不补判：在入口重算状态
/// 就是 §18.4 禁止的第二套判定，也正是 §19.5 三入口对账必然漂移的地方。
#[derive(Debug, serde::Serialize)]
struct SkillRunView {
    /// 幂等键（§5.5：同一 `request_id` 重放会在闸门处被拒）。
    request_id: String,
    skill_id: String,
    skill_version: String,
    session_id: Option<String>,
    /// 六步里最深到达的一步。
    stage: &'static str,
    /// §6.4 八态之一。
    status: String,
    task_id: Option<String>,
    /// `manifest.outputs` 的唯一键名：取产物体的句柄。
    result_reference: Option<String>,
    findings: Vec<serde_json::Value>,
    evidence_references: Vec<serde_json::Value>,
    /// 限制与降级说明（**O6**：诊断类 Skill 的口径限制原样透传，不因包装而消失）。
    warnings: Vec<String>,
    errors: Vec<String>,
    /// 待授权凭证数（**O9**：本命令只报告，不代为批准）。
    pending_grants: usize,
    /// §23.1 退出码与其语义标签随结果一起交付，脚本按码分支而不必解析文案。
    exit_code: i32,
    exit_code_label: &'static str,
    /// 产物全文。只随 `--json` 交付：人读形态把它打出来就是 §21.6 禁止的
    /// 「无条件向 stdout 灌大型对象」。
    #[serde(skip_serializing_if = "Option::is_none")]
    outputs: Option<BTreeMap<String, serde_json::Value>>,
}

/// 把调用结果投影成 [`SkillRunView`]。
///
/// 产物体的内部形状（`capabilities` 逐能力一段、`evidence` 一组引用）是
/// `agent-core::runtime` 的装配结果，这里只做取值，不重新命名、不重新判定。
fn skill_run_view(
    outcome: &InvocationOutcome,
    pending_grants: usize,
    code: ExitCode,
    with_outputs: bool,
) -> SkillRunView {
    let trace = &outcome.trace;
    let result = outcome.result.as_ref();
    let mut result_reference = None;
    let mut findings = Vec::new();
    let mut evidence_references = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    if let Some(payload) = result.and_then(|result| result.outputs.values().next()) {
        result_reference = outcome
            .result
            .as_ref()
            .and_then(|result| result.outputs.keys().next())
            .cloned();
        if let Some(sides) = payload
            .get("capabilities")
            .and_then(serde_json::Value::as_object)
        {
            for (capability_id, side) in sides {
                if let Some(items) = side.get("findings").and_then(serde_json::Value::as_array) {
                    findings.extend(items.iter().cloned());
                }
                // 逐能力失败不折叠成一个总状态：§28.4 的 Errors 要能指到是哪条能力、
                // 什么码（runtime 侧已脱敏，这里不再加工）。
                if let Some(message) = side.get("message").and_then(serde_json::Value::as_str) {
                    let label = side
                        .get("error_code")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("ERROR");
                    errors.push(format!("{capability_id}: {label} {message}"));
                }
            }
        }
        if let Some(items) = payload
            .get("evidence")
            .and_then(serde_json::Value::as_array)
        {
            evidence_references.extend(items.iter().cloned());
        }
    }
    if let Some(failure) = &outcome.failure {
        errors.push(failure.disclose());
    }
    SkillRunView {
        request_id: trace.request_id.clone(),
        skill_id: trace.skill_id.clone(),
        skill_version: trace.skill_version.clone(),
        session_id: trace.session_id.clone(),
        stage: trace.stage,
        status: trace.status.clone(),
        task_id: result.and_then(|result| result.task_id.clone()),
        result_reference,
        findings,
        evidence_references,
        // 限制聚合在轨迹上（runtime 把每条 capability 的 limitations 也推了进来）。
        warnings: trace.disclosure.clone(),
        errors,
        pending_grants,
        exit_code: code.as_i32(),
        exit_code_label: code.label(),
        outputs: with_outputs
            .then(|| result.map(|result| result.outputs.clone()))
            .flatten(),
    }
}

/// §23.1 退出码：一次 Skill 调用只能落在一枚码上，且拒绝类不得返回成功（§23.2）。
///
/// 失败分支的码走 [`ToolErrorCode::exit_code`]（contracts 层的唯一映射表）；两个例外
/// 在这里处理：审计写入失败在 §14.1 并入 `InternalError`，而 §23.1 有专门的 16；
/// 成功走完但状态是 PARTIAL / INCONCLUSIVE 时给 17，与「数字出来了但有缺口」同义。
#[must_use]
fn exit_code_of_invocation(outcome: &InvocationOutcome) -> ExitCode {
    if let Some(failure) = &outcome.failure {
        if matches!(failure, StageFailure::Audit { .. }) {
            return ExitCode::AuditFailure;
        }
        return failure.code().exit_code();
    }
    match outcome.result.as_ref().map(|result| result.status) {
        Some(ResultStatus::Completed) => ExitCode::Success,
        Some(ResultStatus::Partial) | Some(ResultStatus::Inconclusive) => ExitCode::PartialSuccess,
        Some(ResultStatus::NeedsApproval) => ExitCode::ApprovalRequired,
        Some(ResultStatus::Rejected) => ExitCode::PermissionDenied,
        Some(ResultStatus::TimedOut) => ExitCode::Timeout,
        Some(ResultStatus::Cancelled) => ExitCode::Cancelled,
        // 走完了六步却没有结果体，或根本没走到 normalize：按 §23.1 的 1 兜底，
        // 绝不落回 0——「任务已提交」不等于「执行成功」（§23.2）。
        Some(ResultStatus::Failed) | None => ExitCode::GeneralFailure,
    }
}

/// `SkillRuntime::local` 的装载失败归 3（配置错误）：装配不出运行时说明服务侧前置
/// 条件没满足。能力侧的拒绝不走这条路——它会落在六步中的某一步并给出对应码。
fn skill_runtime(
    service: &Arc<ApplicationService>,
    operation: &'static str,
) -> Result<SkillRuntime, JpaError> {
    SkillRuntime::local(service).map_err(|error| {
        JpaError::analysis_failure(format!("Skill 运行时装载失败: {error:?}"))
            .with_operation(operation)
            .with_module("jpa-app-cli")
            .with_exit_code(ExitCode::ConfigError)
    })
}

/// `jpa skill` 命令组（JPA-06-002 §28、WP-P9-010）。
///
/// 命令层只做三件事：拼 [`SkillRequest`]、走一次 [`SkillRuntime::run`]、按 §23.1 选码。
/// §28.3 的七项校验（能力 ID / 参数 Schema / 目标身份 / 操作风险 / 权限 / 资源预算 /
/// 用户授权）全部在运行时的六个步骤里完成，本层不复算任何一项。
fn run_skill(
    cli: &Cli,
    service: &Arc<ApplicationService>,
    sub: &SkillCommand,
) -> Result<Outcome, JpaError> {
    let runtime = skill_runtime(service, "skill")?;
    match sub {
        SkillCommand::List { capabilities } => run_skill_list(cli, &runtime, *capabilities),
        SkillCommand::Run {
            skill,
            args,
            session,
        } => {
            let arguments = parse_skill_args(args)?;
            skill_run(cli, service, &runtime, skill, arguments, session.clone())
        }
    }
}

/// `--arg k=v` 的结构化解析（§28.6：参数结构化传递，不经 Shell 拼接）。
fn parse_skill_args(pairs: &[String]) -> Result<BTreeMap<String, String>, JpaError> {
    let mut map = BTreeMap::new();
    for pair in pairs {
        let (key, value) = pair.split_once('=').ok_or_else(|| {
            JpaError::invalid_input("--arg 需要 k=v 形态")
                .with_input(pair)
                .with_operation("skill.run")
                .with_diagnostic("hint", "例：--arg dataset=<DATASET_ID>")
                .with_exit_code(ExitCode::UsageError)
        })?;
        let key = key.trim();
        if key.is_empty() {
            return Err(JpaError::invalid_input("--arg 的键为空")
                .with_input(pair)
                .with_operation("skill.run")
                .with_exit_code(ExitCode::UsageError));
        }
        map.insert(key.to_string(), value.to_string());
    }
    Ok(map)
}

/// `jpa skill list`：Skill 清单，`--capabilities` 时附能力清单与健康度（§28.2）。
fn run_skill_list(
    cli: &Cli,
    runtime: &SkillRuntime,
    with_capabilities: bool,
) -> Result<Outcome, JpaError> {
    #[derive(serde::Serialize)]
    struct SkillEntry {
        id: String,
        name: String,
        version: String,
        category: String,
        risk_level: String,
        capabilities: Vec<String>,
        permissions: Vec<String>,
        inputs: Vec<String>,
        manifest_hash: String,
    }
    #[derive(serde::Serialize)]
    struct CapabilityEntry {
        capability_id: String,
        version: String,
        /// `HealthStatus::label()`：与 Desktop Agent 页同一词表（§19.5）。
        health: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        health_detail: Option<String>,
    }
    #[derive(serde::Serialize)]
    struct SkillList {
        count: usize,
        skills: Vec<SkillEntry>,
        #[serde(skip_serializing_if = "Option::is_none")]
        capability_count: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        capabilities: Option<Vec<CapabilityEntry>>,
    }
    let skills: Vec<SkillEntry> = runtime
        .skills()
        .discover()
        .into_iter()
        .map(|registered| {
            let body = &registered.manifest.skill;
            SkillEntry {
                id: body.id.clone(),
                name: body.name.clone(),
                version: body.version.clone(),
                category: body.category.clone(),
                risk_level: body.risk_level.clone(),
                capabilities: body.capabilities.clone(),
                permissions: body.permissions.clone(),
                inputs: body.inputs.iter().map(|input| input.name.clone()).collect(),
                manifest_hash: registered.manifest_hash.clone(),
            }
        })
        .collect();
    let health = runtime.capabilities().health_report();
    let list = SkillList {
        count: skills.len(),
        skills,
        capability_count: with_capabilities.then(|| runtime.capabilities().descriptors().len()),
        capabilities: with_capabilities.then(|| {
            health
                .iter()
                .map(|(capability_id, version, status)| CapabilityEntry {
                    capability_id: capability_id.clone(),
                    version: version.clone(),
                    health: status.label(),
                    health_detail: status.detail().map(str::to_string),
                })
                .collect()
        }),
    };
    if cli.json {
        return Ok(Outcome::new(cli, ExitCode::Success, &list));
    }
    let mut lines = vec![format!(
        "已注册 Skill {} 个（六步唯一构造口：agent-core local 档，不做自然语言入口，**O3**）",
        list.count
    )];
    for entry in &list.skills {
        lines.push(format!(
            "  {} {} v{} [{}] risk={} capabilities={}",
            entry.id,
            entry.name,
            entry.version,
            entry.category,
            entry.risk_level,
            entry.capabilities.len()
        ));
    }
    if with_capabilities {
        lines.push(format!(
            "能力注册表：{} 项能力描述",
            runtime.capabilities().descriptors().len()
        ));
        for (capability_id, version, status) in &health {
            // 逐字沿用 Desktop Agent 页的行形态（同一 `disclose()`）：§19.5 比的是
            // 语义，但能逐字一致就不给漂移留空间。
            lines.push(format!("  {capability_id} {version} {}", status.disclose()));
        }
    }
    Ok(Outcome {
        exit_code: ExitCode::Success,
        text: lines.join("\n"),
    })
}

/// 跑一次完整调用链（`jpa skill run` 与 `jpa batch run` 的 skill 步骤共用同一条路径）。
fn skill_run(
    cli: &Cli,
    service: &ApplicationService,
    runtime: &SkillRuntime,
    skill_id: &str,
    arguments: BTreeMap<String, String>,
    session: Option<String>,
) -> Result<Outcome, JpaError> {
    // 幂等键：一次调用一个 UUIDv7，与 Desktop 的 `desktop-<uuid>` 同一构造口径（§19.5）。
    let request_id = format!("cli-{}", AuditCorrelationId::new());
    let mut request = SkillRequest::new(request_id.clone(), skill_id.to_string());
    request.entry = "cli".to_string();
    request.session_id = session.clone();
    request.arguments = arguments;
    let context = InvocationContext {
        principal: service.principal().to_string(),
        entry: "cli".to_string(),
        // CLI 直调是「人在场」：不填 agent 身份，闸门因此不按自主 Agent 收紧等级（§17.2）。
        agent_id: None,
        session_id: session,
        request_id: request_id.clone(),
    };
    let outcome = runtime.run(&context, &request);
    let code = exit_code_of_invocation(&outcome);
    let view = skill_run_view(
        &outcome,
        runtime.pending_grants(&request_id),
        code,
        cli.json,
    );
    if cli.json {
        Ok(Outcome::new(cli, code, &view))
    } else {
        Ok(Outcome {
            exit_code: code,
            text: render_skill_run(&view),
        })
    }
}

/// 人读形态：§28.4 七项逐行给出，产物全文不进 stdout（§21.6）。
fn render_skill_run(view: &SkillRunView) -> String {
    // 被 validate 拒掉的调用还没有版本号（轨迹里是空串），不要把 `v` 单独打出去。
    let version = if view.skill_version.is_empty() {
        String::new()
    } else {
        format!(" v{}", view.skill_version)
    };
    let mut lines = vec![
        format!(
            "Skill {}{version}（请求 {}）",
            view.skill_id, view.request_id
        ),
        format!(
            "状态 {}｜到达步骤 {}｜退出码 {} ({})",
            view.status, view.stage, view.exit_code, view.exit_code_label
        ),
    ];
    if let Some(reference) = &view.result_reference {
        lines.push(format!("结果引用 {reference}"));
    }
    if let Some(task_id) = &view.task_id {
        lines.push(format!("异步任务 {task_id}（用 `jpa task status` 跟进）"));
    }
    lines.push(format!(
        "发现 {} 条 / 证据引用 {} 条",
        view.findings.len(),
        view.evidence_references.len()
    ));
    for warning in &view.warnings {
        lines.push(format!("  限制：{warning}"));
    }
    for error in &view.errors {
        lines.push(format!("  错误：{error}"));
    }
    if view.pending_grants > 0 {
        lines.push(format!(
            "  待授权凭证 {} 项（本命令只报告，不代为批准，**O9**）",
            view.pending_grants
        ));
    }
    lines.join("\n")
}

/// JSONL 计划文件里的一步（§28.6：固定命令白名单 + 参数结构化传递）。
///
/// 刻意不接受「任意 shell 命令」：`kind` 的取值域就是下面三个变体，
/// `deny_unknown_fields` 让拼错的键直接判红而不是被静默忽略。计划条目在解析期
/// 就落成既有的命令枚举，于是 `jpa batch run` 与逐条手敲 `jpa ...` 走的是同一段
/// 代码、同一张退出码表（§18.4 不允许入口层出现第二套判定）。
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum BatchStep {
    /// 一次 Skill 调用（等价 `jpa skill run`）。
    Skill {
        skill: String,
        #[serde(default)]
        args: BTreeMap<String, String>,
        #[serde(default)]
        session: Option<String>,
    },
    /// 一次任务提交（等价 `jpa task submit --type demo`）。
    Task {
        #[serde(default = "default_batch_name")]
        name: String,
        #[serde(default = "default_batch_cpu_busy")]
        cpu_busy: u64,
        #[serde(default)]
        cancel_after: Option<u64>,
        #[serde(default = "default_batch_wait")]
        wait: u64,
    },
    /// 一次任务报告导出（等价 `jpa report task`）。
    Report {
        task_id: String,
        #[serde(default)]
        out: Option<PathBuf>,
    },
}

impl BatchStep {
    /// 记到逐条结果里的步骤类型标签（与 `kind` 同词表，不另外发明名字）。
    fn kind(&self) -> &'static str {
        match self {
            BatchStep::Skill { .. } => "skill",
            BatchStep::Task { .. } => "task",
            BatchStep::Report { .. } => "report",
        }
    }
}

fn default_batch_name() -> String {
    "batch-task".to_string()
}

fn default_batch_cpu_busy() -> u64 {
    50
}

fn default_batch_wait() -> u64 {
    30
}

/// 一步的落档记录。
#[derive(Debug, serde::Serialize)]
struct BatchStepRecord {
    /// 计划文件里的行序号（从 0 起，与报错时的「第 N 行」差一已在错误文本里说明）。
    index: usize,
    kind: &'static str,
    ok: bool,
    exit_code: i32,
    exit_code_label: &'static str,
    /// 该步的结果文档：既有命令的输出原样入档，不在批处理里重建 DTO。
    data: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// 一次批处理的完整落档（`--json` 形态下随退出码一起交付）。
#[derive(Debug, serde::Serialize)]
struct BatchSummary {
    plan: PathBuf,
    count: usize,
    succeeded: usize,
    failed: usize,
    stopped_early: bool,
    exit_code: i32,
    exit_code_label: &'static str,
    steps: Vec<BatchStepRecord>,
}

/// `jpa batch run --plan`：按 JSONL 逐条执行（WP-P9-010）。
fn run_batch(
    cli: &Cli,
    service: &Arc<ApplicationService>,
    sub: &BatchCommand,
) -> Result<Outcome, JpaError> {
    let BatchCommand::Run {
        plan,
        events,
        continue_on_error,
    } = sub;
    let raw = std::fs::read_to_string(plan).map_err(|error| {
        JpaError::invalid_input("计划文件读不出来")
            .with_target(plan.display().to_string())
            .with_operation("batch.run")
            .with_exit_code(if error.kind() == std::io::ErrorKind::NotFound {
                ExitCode::TargetNotFound
            } else {
                ExitCode::StorageFailure
            })
            .with_cause(error)
    })?;
    if *events {
        // 订阅必须早于任何一步：任务提交后进度回调立即到达，晚挂会漏首批事件。
        service.subscribe(Arc::new(NdjsonSink));
    }
    // 运行时只在真的遇到 skill 步骤时装，声明处不预装。
    let mut runtime: Option<SkillRuntime> = None;
    let mut records: Vec<BatchStepRecord> = Vec::new();
    let mut first_failure: Option<ExitCode> = None;
    let mut safety: Option<ExitCode> = None;
    let mut stopped_early = false;
    for (index, line) in raw.lines().enumerate() {
        let line = line.trim();
        // 允许空行分隔，但不允许真注释：JSONL 没有注释语法，发明一种就是第二套解析器。
        if line.is_empty() {
            continue;
        }
        let step: BatchStep = serde_json::from_str(line).map_err(|error| {
            let detail = format!("计划文件第 {} 行不是合法的 JSONL 条目：{error}", index + 1);
            // 计划本身的契约问题不走「步骤失败」：`--continue-on-error` 管的是执行失败，
            // 不是一边读不知道是什么的一边继续。但事件流必须先收口，否则下游读不到
            // 末尾记录，会把一个被截断的流当成完整流。
            if *events {
                emit_ndjson(serde_json::json!({
                    "type": "abort",
                    "index": index,
                    "error": detail,
                    "exit_code": ExitCode::UsageError.as_i32(),
                    "exit_code_label": ExitCode::UsageError.label(),
                }));
            }
            JpaError::invalid_input(detail)
                .with_input(line)
                .with_operation("batch.run")
                .with_exit_code(ExitCode::UsageError)
        })?;
        let kind = step.kind();
        // 运行时只在真的遇到 skill 步骤时装（纯任务流不为注册表付钱）。
        if matches!(step, BatchStep::Skill { .. }) && runtime.is_none() {
            runtime = Some(skill_runtime(service, "batch.run")?);
        }
        let outcome = dispatch_step(cli, service, runtime.as_ref(), &step);
        let (code, data, note) = match outcome {
            Ok(outcome) => (outcome.exit_code, parse_step_text(&outcome.text), None),
            Err(err) => {
                let code = err.exit_code();
                (
                    code,
                    serde_json::json!({"message": err.summary(), "code_label": code.label()}),
                    Some(err.summary().to_string()),
                )
            }
        };
        if code != ExitCode::Success {
            if first_failure.is_none() {
                first_failure = Some(code);
            }
            // 安全类失败必须可见（§23.2），不能被后面的成功洗成 PARTIAL。
            if matches!(
                code,
                ExitCode::PermissionDenied | ExitCode::ApprovalRequired | ExitCode::AuditFailure
            ) && safety.is_none()
            {
                safety = Some(code);
            }
        }
        let record = BatchStepRecord {
            index,
            kind,
            ok: code == ExitCode::Success,
            exit_code: code.as_i32(),
            exit_code_label: code.label(),
            data,
            error: note,
        };
        if *events {
            emit_ndjson(serde_json::json!({
                "type": "step",
                "index": record.index,
                "kind": record.kind,
                "ok": record.ok,
                "exit_code": record.exit_code,
                "exit_code_label": record.exit_code_label,
                "data": record.data,
            }));
        }
        let ok = record.ok;
        records.push(record);
        if !ok && !*continue_on_error {
            stopped_early = true;
            break;
        }
    }
    let code = batch_exit_code(&records, stopped_early, first_failure, safety);
    let failed = records.iter().filter(|record| !record.ok).count();
    if *events {
        emit_ndjson(serde_json::json!({
            "type": "summary",
            "count": records.len(),
            "failed": failed,
            "stopped_early": stopped_early,
            "exit_code": code.as_i32(),
            "exit_code_label": code.label(),
        }));
        return Ok(Outcome::streamed(code));
    }
    let summary = BatchSummary {
        plan: plan.clone(),
        count: records.len(),
        succeeded: records.len() - failed,
        failed,
        stopped_early,
        exit_code: code.as_i32(),
        exit_code_label: code.label(),
        steps: records,
    };
    if cli.json {
        Ok(Outcome::new(cli, code, &summary))
    } else {
        Ok(Outcome {
            exit_code: code,
            text: render_batch(&summary),
        })
    }
}

/// 批处理的进程级退出码（§23.1 / §23.2）。
///
/// 三条规则，按优先级：
/// 1. 首错即停且确实停了 → 沿用那枚失败码（批处理没跑完，PARTIAL 会掩盖可行动的码）；
/// 2. 跑完但有成有败 → 17 PARTIAL；其中的权限 / 审批 / 审计类失败例外，那枚码原样
///    返回（§23.2「权限拒绝不能返回成功」，且这类需要人工动作不能被 PARTIAL 混掉）；
/// 3. 全成功 0，全失败取首个失败码。
#[must_use]
fn batch_exit_code(
    records: &[BatchStepRecord],
    stopped_early: bool,
    first_failure: Option<ExitCode>,
    safety: Option<ExitCode>,
) -> ExitCode {
    let Some(failure) = first_failure else {
        return ExitCode::Success;
    };
    if stopped_early {
        return failure;
    }
    if let Some(safety) = safety {
        return safety;
    }
    let failed = records.iter().filter(|record| !record.ok).count();
    if failed == 0 {
        ExitCode::Success
    } else if records.len() > failed {
        ExitCode::PartialSuccess
    } else {
        failure
    }
}

/// §12.4 八项里一项的覆盖情况。
#[derive(serde::Serialize)]
struct ItemCoverage {
    /// 项名（恒来自 [`EIGHT_PACKAGE_ITEMS`]，不是自由字符串）
    item: &'static str,
    /// 是否覆盖
    covered: bool,
    /// 承担这一项的包内文件（可能多于一个，如两个主程序）
    files: Vec<String>,
}

/// `jpa release` 的输出面。
///
/// 八项覆盖表与结论一起给，是为了让发布验收能只看一个 JSON 对象就把§12.4 逐项
/// 打钩；只给一个 `ok` 布尔会把「哪一项没交」这个排障信息丢空。
#[derive(serde::Serialize)]
struct ReleaseSurface {
    /// 本次是否刚完成了打包（写清单 + 索引）
    packed: bool,
    /// 包标识
    package_id: String,
    /// 目标 triple
    target: String,
    /// 包内产品版本
    product_version: String,
    /// 可升的最低版本
    min_product_version: String,
    /// 签名面（本轮恒为 UNSUPPORTED，入口文档 **C9**）
    signing: String,
    /// 补偿控制：无签名时拿什么替代
    compensating_control: String,
    /// 迁移轴 from → to
    migration_from: u32,
    /// 迁移轴目标
    migration_to: u32,
    /// 包内文件数
    file_count: usize,
    /// §12.4 八项逐项
    items: Vec<ItemCoverage>,
    /// 校验结论（含问题清单）
    #[serde(flatten)]
    readiness: PackageReadiness,
}

impl ReleaseSurface {
    fn of(package: &UpgradePackage, packed: bool) -> Self {
        let manifest = &package.manifest;
        let missing = manifest.missing_items();
        let items = EIGHT_PACKAGE_ITEMS
            .iter()
            .map(|item| ItemCoverage {
                item,
                covered: !missing.contains(item),
                files: match *item {
                    "main-program" => paths_of(manifest, PackageRole::MainProgram),
                    "native-component" => paths_of(manifest, PackageRole::NativeComponent),
                    "migration" => paths_of(manifest, PackageRole::Migration),
                    "upgrade-guide" => paths_of(manifest, PackageRole::UpgradeGuide),
                    "rollback-guide" => paths_of(manifest, PackageRole::RollbackGuide),
                    _ => Vec::new(),
                },
            })
            .collect();
        Self {
            packed,
            package_id: manifest.package_id.clone(),
            target: manifest.target.clone(),
            product_version: manifest.product_version.clone(),
            min_product_version: manifest.min_product_version.clone(),
            signing: manifest.signature.label.clone(),
            compensating_control: manifest.signature.compensating_control.clone(),
            migration_from: manifest.migration.from_schema_version,
            migration_to: manifest.migration.to_schema_version,
            file_count: manifest.files.len(),
            items,
            readiness: package.readiness(),
        }
    }

    fn text(&self, checklist: bool) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "离线升级包 {}（目标 {}，包内版本 {}，可升来源 ≥ {}）\n",
            self.package_id, self.target, self.product_version, self.min_product_version
        ));
        out.push_str(&format!(
            "签名  {}（补偿控制：{}）\n",
            self.signing, self.compensating_control
        ));
        out.push_str(&format!(
            "迁移  {} → {}（单向，升级前必须备份；反向降级见回滚说明）\n",
            self.migration_from, self.migration_to
        ));
        out.push_str(&format!(
            "§12.4 八项  {}/{} 覆盖，包内 {} 个文件\n",
            self.readiness.covered_items,
            EIGHT_PACKAGE_ITEMS.len(),
            self.file_count
        ));
        if checklist {
            for item in &self.items {
                let mark = if item.covered { "覆盖" } else { "缺项" };
                out.push_str(&format!("  [{mark}] {:<18}", item.item));
                if item.files.is_empty() {
                    out.push_str("（属性项，无单独文件）");
                } else {
                    out.push_str(&item.files.join(", "));
                }
                out.push('\n');
            }
        }
        if self.readiness.problems.is_empty() {
            out.push_str("问题  0 条：这个包可以进入安装前确认步骤\n");
        } else {
            out.push_str(&format!("问题  {} 条\n", self.readiness.problems.len()));
            for problem in &self.readiness.problems {
                out.push_str(&format!("  - {problem}\n"));
            }
        }
        out
    }
}

/// 某角色在清单里的全部路径。
fn paths_of(manifest: &jpa_application::UpgradeManifest, role: PackageRole) -> Vec<String> {
    manifest
        .files
        .iter()
        .filter(|file| file.role == role)
        .map(|file| file.path.clone())
        .collect()
}

/// `jpa release *`：读包→结构校验→逐文件算摘要→给结论。
///
/// 退出码对账：**没通过就是 12 `DataIncomplete`**——无论是缺文件、被截断还是摘要
/// 对不上，语义都是「这个包不是它所声明的那个包」。清单本身读不到才是 4/11。
/// 本命令**不写任何安装副作用**（§12.3）。
fn run_release(
    cli: &Cli,
    service: &Arc<ApplicationService>,
    sub: &ReleaseCommand,
) -> Result<Outcome, JpaError> {
    let (path, view) = match sub {
        ReleaseCommand::Pack {
            path,
            from_version,
            source,
        } => {
            // 九类版本仍走入口自己的出口：本层不另拼一份版本数字（C5）。
            let manifest = build_manifest(path, service.product_version(), from_version, source)
                .map_err(|error| {
                    let code = match &error {
                        PackageError::UnclassifiedFiles(_) | PackageError::MissingRole(_) => {
                            ExitCode::DataIncomplete
                        }
                        PackageError::ManifestMissing(_) => ExitCode::TargetNotFound,
                        PackageError::ManifestUnparsable(_) | PackageError::PackIo(_) => {
                            ExitCode::StorageFailure
                        }
                    };
                    JpaError::invalid_input("离线包无法成清单")
                        .with_target(path.display().to_string())
                        .with_operation("release.pack")
                        .with_exit_code(code)
                        .with_cause(error)
                })?;
            std::fs::write(
                path.join(MANIFEST_FILE_NAME),
                serde_json::to_vec_pretty(&manifest).map_err(|error| {
                    JpaError::internal_failure(format!("清单序列化失败: {error}"))
                })?,
            )
            .map_err(|error| {
                JpaError::storage_failure("清单写不下去")
                    .with_target(path.display().to_string())
                    .with_operation("release.pack")
                    .with_cause(error)
            })?;
            std::fs::write(path.join(CHECKSUM_INDEX_NAME), checksum_index(&manifest)).map_err(
                |error| {
                    JpaError::storage_failure("摘要索引写不下去")
                        .with_target(path.display().to_string())
                        .with_operation("release.pack")
                        .with_cause(error)
                },
            )?;
            // 写完立即按同样规则读回自检：打包面不能只声称自己产了一个包。
            (path, (false, true))
        }
        ReleaseCommand::Verify { path } => (path, (false, false)),
        ReleaseCommand::Checklist { path } => (path, (true, false)),
    };
    let (checklist, packed) = view;
    let operation = if packed {
        "release.pack"
    } else if checklist {
        "release.checklist"
    } else {
        "release.verify"
    };
    let package = UpgradePackage::load(path).map_err(|error| {
        // 逐 variant 枚举而不写 `_ =>`：`_` 会把「以后新增一个错误形态」变成静默的
        // 退出码漏网。下面后三个分支 `load` 目前走不到（那是 pack 侧的错误），它们
        // 在那里的意义就是让本表保持完整。
        let (message, code) = match &error {
            PackageError::ManifestMissing(_) => ("离线包读不到清单文件", ExitCode::TargetNotFound),
            PackageError::ManifestUnparsable(_) => {
                ("离线包清单不是合法 JSON", ExitCode::ParseFailure)
            }
            PackageError::UnclassifiedFiles(_) | PackageError::MissingRole(_) => {
                ("离线包构件集不符合 §12.4", ExitCode::DataIncomplete)
            }
            PackageError::PackIo(_) => ("离线包扫描失败", ExitCode::StorageFailure),
        };
        JpaError::invalid_input(message)
            .with_target(path.display().to_string())
            .with_operation(operation)
            .with_exit_code(code)
            .with_cause(error)
    })?;
    let surface = ReleaseSurface::of(&package, packed);
    let code = if surface.readiness.ok {
        ExitCode::Success
    } else {
        ExitCode::DataIncomplete
    };
    if cli.json {
        Ok(Outcome::new(cli, code, &surface))
    } else {
        Ok(Outcome {
            exit_code: code,
            text: surface.text(checklist),
        })
    }
}

/// 把一步落成**既有**命令枚举：批处理与逐条手敲因此共用同一段实现。
fn dispatch_step(
    cli: &Cli,
    service: &Arc<ApplicationService>,
    runtime: Option<&SkillRuntime>,
    step: &BatchStep,
) -> Result<Outcome, JpaError> {
    match step {
        BatchStep::Skill {
            skill,
            args,
            session,
        } => {
            let runtime = runtime.expect("调用方在遇到 skill 步骤时已装好运行时");
            skill_run(cli, service, runtime, skill, args.clone(), session.clone())
        }
        BatchStep::Task {
            name,
            cpu_busy,
            cancel_after,
            wait,
        } => run_task(
            cli,
            service,
            &TaskCommand::Submit {
                // 白名单只开 demo 臂：与 `jpa task submit --type` 的现有取值域一致，
                // 不在批处理里新开一条任务类型。
                task_type: "demo".to_string(),
                cpu_busy: *cpu_busy,
                cancel_after: *cancel_after,
                name: name.clone(),
                wait: *wait,
            },
        ),
        BatchStep::Report { task_id, out } => run_report(
            cli,
            service,
            &ReportCommand::Task {
                task_id: task_id.clone(),
                out: out.clone(),
            },
        ),
    }
}

/// 既有命令的输出文本本来就是 JSON（`--json` 是信封、人读形态是 DTO），
/// 批处理直接把它嵌进逐条记录；真不是 JSON 时退回字符串，不丢内容。
fn parse_step_text(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!(text))
}

/// 人读形态的批处理汇总：只给每步一行，不把各步产物全文灌进 stdout（§21.6）。
fn render_batch(summary: &BatchSummary) -> String {
    let mut lines = vec![format!(
        "计划 {}：{} 条，成功 {}，失败 {}{}",
        summary.plan.display(),
        summary.count,
        summary.succeeded,
        summary.failed,
        if summary.stopped_early {
            "（首错即停）"
        } else {
            ""
        }
    )];
    for step in &summary.steps {
        lines.push(format!(
            "  [{}] {} {} → 码 {} ({})",
            step.index,
            step.kind,
            if step.ok { "ok" } else { "fail" },
            step.exit_code,
            step.exit_code_label
        ));
        if let Some(error) = &step.error {
            lines.push(format!("      错误：{error}"));
        }
    }
    lines.push(format!(
        "进程退出码 {} ({})；逐条详情走 `--json` 或 `--events`",
        summary.exit_code, summary.exit_code_label
    ));
    lines.join("\n")
}

/// NDJSON 事件流的一行输出（§21.5：实时事件，一行一个 JSON 对象）。
///
/// 每行立即 flush，不缓冲：事件流的价值在于「一到就能被读到」，攒到最后一次性
/// 写就退化成结果文档的第二份副本。写失败（下游关管道）只在 stderr 提示一次。
fn emit_ndjson(record: serde_json::Value) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    if writeln!(lock, "{record}")
        .and_then(|()| lock.flush())
        .is_err()
    {
        eprintln!("jpa: 事件流写入中断（下游关闭了管道）");
    }
}

/// 任务进度回调 → NDJSON 事件（§21.5 的 Stream 通道）。
struct NdjsonSink;

impl ProgressSink for NdjsonSink {
    fn on_progress(&self, task_id: TaskId, progress: &TaskProgress) {
        emit_ndjson(serde_json::json!({
            "type": "progress",
            "task_id": task_id.to_string(),
            "done": progress.done,
            "total": progress.total,
            // 总量未知时百分比必须是 null，不能伪造成 0/100（JPA-07-006 §6.4）。
            "percentage": progress.percentage,
            "stage": progress.stage,
        }));
    }

    fn on_message(&self, task_id: TaskId, level: Severity, message: &str) {
        emit_ndjson(serde_json::json!({
            "type": "message",
            "task_id": task_id.to_string(),
            "level": level,
            "message": message,
        }));
    }

    fn on_finish(&self, task_id: TaskId, outcome: TaskOutcome) {
        let label = match &outcome {
            TaskOutcome::Succeeded => "SUCCEEDED",
            TaskOutcome::PartiallySucceeded(_) => "PARTIALLY_SUCCEEDED",
            TaskOutcome::Failed(_) => "FAILED",
            TaskOutcome::Cancelled => "CANCELLED",
        };
        emit_ndjson(serde_json::json!({
            "type": "finish",
            "task_id": task_id.to_string(),
            "outcome": label,
            "detail": match outcome {
                TaskOutcome::PartiallySucceeded(detail) | TaskOutcome::Failed(detail) => {
                    Some(detail)
                }
                _ => None,
            },
        }));
    }
}

fn run_report(
    cli: &Cli,
    service: &ApplicationService,
    sub: &ReportCommand,
) -> Result<Outcome, JpaError> {
    match sub {
        ReportCommand::Task { task_id, out } => {
            let id = parse_task_id(task_id)?;
            let dto = service.task_status(id)?;
            #[derive(serde::Serialize)]
            struct TaskReport {
                generated_by: String,
                counters: ParityCounters,
                task: TaskDto,
            }
            let report = TaskReport {
                generated_by: "cli".to_string(),
                counters: service.snapshot_counters(Some(id)),
                task: dto,
            };
            let text = serde_json::to_string_pretty(&report).map_err(|err| {
                JpaError::with_kind(jpa_kernel::ErrorKind::InternalFailure, "报告序列化失败")
                    .with_cause(err)
            })?;
            if let Some(path) = out {
                std::fs::write(path, format!("{text}\n")).map_err(|err| {
                    JpaError::with_kind(jpa_kernel::ErrorKind::StorageFailure, "报告写入失败")
                        .with_operation("report.task")
                        .with_target(path.display().to_string())
                        .with_exit_code(ExitCode::StorageFailure)
                        .with_cause(err)
                })?;
                eprintln!("jpa: 报告已写入 {}", path.display());
            }
            Ok(Outcome {
                exit_code: ExitCode::Success,
                text,
            })
        }
        ReportCommand::Snapshot => {
            let snapshot: SnapshotDto = service.snapshot_dto();
            Ok(Outcome::json_only(cli, ExitCode::Success, &snapshot))
        }
        ReportCommand::Counters => {
            let counters = service.snapshot_counters(None);
            Ok(Outcome::json_only(cli, ExitCode::Success, &counters))
        }
        ReportCommand::Timeline {
            memory,
            thread,
            lock,
            format,
            out,
        } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.timeline")?;
            // 本命令不调任何 `*Service::analyze`：它只读已落盘的分析产物（M3 的
            // 成本纪律）。取数与排轴全在 `TimelineService`，本层只做输入输出适配。
            let report = TimelineService::new().aggregate(&TimelineOptions {
                memory: memory.clone(),
                thread: thread.clone(),
                lock: lock.clone(),
            })?;
            let code = report.exit_code;
            let document = TimelineReportRenderer::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.timeline",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Generate {
            hprof,
            thread_dump,
            lock,
            root_cause,
            symptom,
            format,
            out,
        } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.generate")?;
            // 申报的症状类必须是十档之一：拼错的标签一旦被装订成「已申报」，
            // 读者就会把它当成一条真症状结论。本层不猜症状（同 `diagnose --symptom`），
            // 省略时由 `CompositeService` 走 M2 嗅探并标 `SNIFFED`。
            let symptom = symptom
                .as_deref()
                .map(|text| parse_symptom_class("report.generate --symptom", text))
                .transpose()?
                .map(|class| class.label().to_string());
            // 本命令不调任何 `*Service::analyze` 也不解 .hprof / .txt：计划 M5 的
            // C 方案——它只把已落盘产物装订成一份文档，成本是一次文件读取。
            let outcome = CompositeService::new().generate(&GenerateOptions {
                hprof: hprof.clone(),
                thread_dump: thread_dump.clone(),
                lock: lock.clone(),
                root_cause: root_cause.clone(),
                symptom,
            })?;
            let code = outcome.exit_code;
            let document = outcome
                .report
                .render(format, Timestamp::now().unix_millis());
            // `--out` 路径走 `fs::write`：UTF-8 无 BOM 直落磁盘，不经过控制台码页
            let text = write_or_return(
                "report.generate",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Cpu { args, format, out } => {
            // 格式缺省值由 `--json` 派生：脚本要 JSON、人要 Markdown。
            // 但 `--json` 下不接受非 JSON 格式——JPA-06-002 §23 要求那时 stdout 必须是
            // 可被 `jq` 解析的单一文档，把一份 Markdown 递过去是入口层自己破契约。
            let format = resolve_report_format(format.as_deref(), cli.json, "report.cpu")?;
            let dataset_id = dataset_id_of(&args.dataset, "report.cpu")?;
            let options = args.to_options("report.cpu")?;
            let report = CpuService::from_service(service)?.analyze(dataset_id, &options)?;
            // 退出码同样取 `report.exit_code()`：报告写成功不等于分析结论是完整。
            // 这里若硬编码 Success，`jpa report cpu` 永远退 0，部分结果伪装成完整结果（§4.3）。
            let code = report.exit_code();
            let document = CpuReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.cpu",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Memory { args, format, out } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.memory")?;
            // 配置层的补充规则必须一起送：否则 `jpa report memory` 与
            // `jpa memory analyze` 对同一份快照会给出不同的咨询段。
            let config_rules = service.config().analysis.singleton_rules;
            let options = args.to_options("report.memory", &config_rules)?;
            let report = MemoryService::from_service(service)?.analyze(&options)?;
            let code = report.exit_code;
            let document = MemoryReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.memory",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Gc { args, format, out } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.gc")?;
            let options = args.to_options();
            let report =
                GcService::from_service(service)?.analyze_gc_log_file(&args.file, &options)?;
            let code = report.exit_code;
            let document = GcReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.gc",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Thread { args, format, out } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.thread")?;
            let report = ThreadService::from_service(service)?.analyze(&args.to_options())?;
            let code = report.exit_code;
            let document = ThreadReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.thread",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Lock { args, format, out } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.lock")?;
            let report = LockService::from_service(service)?.analyze(&args.to_options())?;
            let code = report.exit_code;
            let document = LockReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.lock",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Trace { args, format, out } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.trace")?;
            let report = TraceService::from_service(service)?.analyze(&args.to_options())?;
            let code = report.exit_code;
            let document = TraceReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.trace",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Monitoring {
            view,
            pid,
            rounds,
            interval_ms,
            replay,
            format,
            out,
        } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.monitoring")?;
            let monitor = MonitorService::from_service(service)?;
            let source = monitor_source(replay.clone());
            // 渲染前先看视图；未知 view 是用法错，不静默回退 sample。
            let (document, code) = match view.as_str() {
                "sample" => {
                    let report = monitor.monitor_sample(&source, *pid)?;
                    let code = report.exit_code;
                    let document = MonitorReport::sample(&report)
                        .generated_at(Timestamp::now().unix_millis())
                        .render(format);
                    (document, code)
                }
                "watch" => {
                    let report =
                        monitor.monitor_watch(&source, *pid, *rounds, *interval_ms, None)?;
                    let code = report.exit_code;
                    let document = MonitorReport::watch(&report)
                        .generated_at(Timestamp::now().unix_millis())
                        .render(format);
                    (document, code)
                }
                "series" => {
                    let report =
                        monitor.monitor_series(&source, *pid, *rounds, *interval_ms, None)?;
                    let code = report.exit_code;
                    let document = MonitorReport::series(&report)
                        .generated_at(Timestamp::now().unix_millis())
                        .render(format);
                    (document, code)
                }
                other => {
                    return Err(JpaError::invalid_input(format!(
                        "--view 取值不支持: {other}（可用 sample|watch|series）"
                    ))
                    .with_operation("report.monitoring")
                    .with_exit_code(ExitCode::UsageError));
                }
            };
            let text = write_or_return(
                "report.monitoring",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Diagnostics {
            operation,
            pid,
            duration,
            max_event_rate,
            production,
            format,
            out,
        } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.diagnostics")?;
            // 未知 operation 是用法错（退 2），不静默兜成某个真命令。
            let op = DiagnosticOperation::parse(operation).ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "--operation 取值不支持: {operation}（可用 thread-dump|heap-dump|jfr-start|jfr-stop|method-trace|cancel）"
                ))
                .with_operation("report.diagnostics")
                .with_exit_code(ExitCode::UsageError)
            })?;
            let options = DiagnoseOptions {
                duration_secs: *duration,
                max_event_rate: *max_event_rate,
                production: *production,
            };
            let diagnostic = DiagnosticService::from_service(service)?;
            let report = diagnostic.diagnose(op, *pid, &options)?;
            let code = report.exit_code;
            let document = DiagnosticReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.diagnostics",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Anomaly {
            view,
            args,
            format,
            out,
        } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.anomaly")?;
            let diagnosis = DiagnosisService::from_service(service)?;
            // 渲染前先看视图；未知 view 是用法错（退 2），不静默回退 detect。
            let (document, code) = match view.as_str() {
                "detect" => {
                    let report = diagnosis.detect(&args.to_detect()?)?;
                    let code = report.exit_code;
                    (
                        AnomalyReport::for_detect(&report)
                            .generated_at(Timestamp::now().unix_millis())
                            .render(format),
                        code,
                    )
                }
                "baseline" => {
                    let board = diagnosis.baseline_board(&need(
                        "report.anomaly",
                        "--target-id",
                        &args.target_id,
                    )?)?;
                    let code = board.exit_code;
                    (
                        AnomalyReport::for_baselines(&board)
                            .generated_at(Timestamp::now().unix_millis())
                            .render(format),
                        code,
                    )
                }
                "explain" => {
                    let anomaly_id = need("report.anomaly", "--anomaly-id", &args.anomaly_id)?;
                    // 「查无此异常」是一个可审计的结论而不是一个存储错误：这里才把它翻成退出码 4。
                    let explanation = diagnosis.explain_anomaly(&anomaly_id)?.ok_or_else(|| {
                        JpaError::invalid_input(format!(
                            "查无异常 {anomaly_id}：解释链只能回查已落库的异常行，本层不代造一条"
                        ))
                        .with_operation("report.anomaly")
                        .with_exit_code(ExitCode::TargetNotFound)
                    })?;
                    let renderer = AnomalyReport::for_explanation(&explanation);
                    let code = renderer.exit_code();
                    (
                        renderer
                            .generated_at(Timestamp::now().unix_millis())
                            .render(format),
                        code,
                    )
                }
                other => {
                    return Err(usage(
                        "report.anomaly",
                        &format!("--view 取值不支持: {other}（可用 detect|baseline|explain）"),
                    ));
                }
            };
            let text = write_or_return(
                "report.anomaly",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
        ReportCommand::Diagnosis { args, format, out } => {
            let format = resolve_report_format(format.as_deref(), cli.json, "report.diagnosis")?;
            let diagnosis = DiagnosisService::from_service(service)?;
            let options = args.to_analyze(&diagnosis, "report.diagnosis")?;
            let report = diagnosis.analyze(&options)?;
            let code = report.exit_code;
            let document = RootCauseReport::new(&report)
                .generated_at(Timestamp::now().unix_millis())
                .render(format);
            let text = write_or_return(
                "report.diagnosis",
                &document,
                out.as_deref(),
                format,
                code.as_i32(),
            )?;
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
    }
}

/// 报告格式解析（`--format` 与 `--json` 的组合规则；CPU / Memory / Gc / Anomaly / Diagnosis 共用一份）。
fn resolve_report_format(
    format: Option<&str>,
    cli_json: bool,
    operation: &str,
) -> Result<ReportFormat, JpaError> {
    match (format, cli_json) {
        (Some(text), _) => {
            let parsed = ReportFormat::parse(text).ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "--format 取值不支持: {text}（可用 {}）",
                    ReportFormat::admitted_labels()
                ))
                .with_operation(operation.to_string())
            })?;
            if cli_json && parsed != ReportFormat::Json {
                return Err(JpaError::invalid_input(format!(
                    "--json 与 --format {} 冲突：请用 --format json，或去掉 --json 拿 Markdown",
                    parsed.extension()
                ))
                .with_operation(operation.to_string()));
            }
            Ok(parsed)
        }
        (None, true) => Ok(ReportFormat::Json),
        (None, false) => Ok(ReportFormat::Markdown),
    }
}

/// **R6**：控制台码页切换的结局（进 `main` 起始处算一次，后续只读）。
///
/// 做成 `OnceLock` 而不是局部变量：入口有十几条返回路径，而话术需要知道
/// 「本进程到底动没动终端码页」；重算会重复调 FFI，也会给「两次结果不同」留口子。
fn console_switch() -> jpa_kernel::ConsoleSwitch {
    static SWITCH: std::sync::OnceLock<jpa_kernel::ConsoleSwitch> = std::sync::OnceLock::new();
    *SWITCH
        .get_or_init(|| jpa_kernel::switch_console_output_to_utf8(std::io::stdout().is_terminal()))
}

/// 报告落盘或回 stdout：落盘时 stdout 只带回执（整份报告再打一遍会让管道行数翻倍）。
fn write_or_return(
    operation: &str,
    document: &str,
    out: Option<&Path>,
    format: ReportFormat,
    code: i32,
) -> Result<String, JpaError> {
    match out {
        Some(path) => {
            std::fs::write(path, document).map_err(|err| {
                JpaError::with_kind(jpa_kernel::ErrorKind::StorageFailure, "报告写入失败")
                    .with_operation(operation.to_string())
                    .with_target(path.display().to_string())
                    .with_exit_code(ExitCode::StorageFailure)
                    .with_cause(err)
            })?;
            Ok(format!(
                "报告已写入 {}（{}，{} 字节，退出码 {}）",
                path.display(),
                format.extension(),
                document.len(),
                code
            ))
        }
        None => {
            // **R6** 的另一半：给人读的报告补一句编码去向。这一行只写 stderr，
            // 且只在 stdout 真是终端时写——测试里 stdout 是管道，写 stderr 会破
            // `parity.rs` 的「stderr 为空」与「stdout 单一文档」两条断言。
            if matches!(format, ReportFormat::Markdown) && std::io::stdout().is_terminal() {
                let note = match console_switch() {
                    jpa_kernel::ConsoleSwitch::Switched { previous } => {
                        format!("已将控制台输出码页从 {previous} 切到 65001（UTF-8）")
                    }
                    jpa_kernel::ConsoleSwitch::AlreadyUtf8 => {
                        "控制台已是 UTF-8（65001）".to_string()
                    }
                    jpa_kernel::ConsoleSwitch::Failed => {
                        "控制台拒绝切换码页（已静默降级，不影响报告内容）".to_string()
                    }
                    other => format!("本进程未改动控制台码页（{}）", other.label()),
                };
                eprintln!(
                    "提示：{note}。要把报告固定存成 UTF-8（无 BOM）而不受终端码页影响，\
                     请加 `--out FILE`。"
                );
            }
            Ok(document.to_string())
        }
    }
}

/// 人读的自检表。JSON 模式不使用该渲染。
// `jpa data`：识别 / 体检 / 导入（WP-P3-001、计划 §7）。
///
/// 本函数只取服务、组装输出、定退出码；判定全部在 `ImportService` 里。
/// JPA-06-002 §2 把 CLI 限定为「参数解析 + 输出格式 + 退出码」，写在这里的任何
/// 业务规则都不会被 Desktop 入口继承——那是两份真相的经典起点。
fn run_data(
    cli: &Cli,
    service: &ApplicationService,
    sub: &DataCommand,
) -> Result<Outcome, JpaError> {
    let imports = service.import_service()?;
    match sub {
        // §7 写的是 `inspect <path|id>`：先试 UUID，能解析的当数据集看，否则当路径。
        // 不做「存在同名文件」的反向启发：一个名为 UUID 的文件不是常见场景，
        // 而误把 id 当路径会得到一个进不进去的ENOENT，更难排障。
        DataCommand::Inspect {
            target,
            memory_limit,
        } => {
            if let Ok(dataset_id) = DatasetId::parse(target) {
                if memory_limit.is_some() {
                    // 已登记数据集没有「再解析一遍」这回事，静默忽略一个不生效的
                    // 参数等于让用户以为看到的读数带着他自己的预算。
                    return Err(JpaError::invalid_input(
                        "--memory-limit 只对文件路径的体检生效；已登记数据集请走 data import --memory-limit",
                    )
                    .with_operation("data.inspect"));
                }
                let report = imports.inspect_dataset(dataset_id)?;
                let code = report.exit_code();
                return Ok(if cli.json {
                    Outcome::new(cli, code, &dataset_dto(&report))
                } else {
                    Outcome {
                        exit_code: code,
                        text: render_dataset(&report),
                    }
                });
            }
            // **D-389**：体检按用户将要使用的预算出预告。换算规则在应用层
            // （`ImportService::inspect_at_budget`），与 `run_import` 同源——
            // 入口层自己拼 `ParseOptions` 早晚与服务层那份不一致。
            let report = imports.inspect_at_budget(std::path::Path::new(target), *memory_limit)?;
            // 码由报告自己说（与 gate 同源），入口不再自己比较字段。
            let code = report.exit_code();
            Ok(if cli.json {
                Outcome::new(cli, code, &inspect_dto(&report))
            } else {
                Outcome {
                    exit_code: code,
                    text: render_inspect(&report),
                }
            })
        }
        DataCommand::Import {
            path,
            kind,
            dataset,
            memory_limit,
        } => {
            let request = ImportRequest {
                path: path.clone(),
                dataset_type: kind.clone(),
                into_dataset: dataset.clone(),
                memory_limit_bytes: *memory_limit,
            };
            let receipt =
                imports.run_import(&request, service.workspace_id()?, Timestamp::now())?;
            // 有已登记缺口时不得退 0：`jpa data import ... && jpa report generate` 这种
            // 脚本链会把半成品当成完整样本用下去。
            let code = if receipt.is_partial() {
                ExitCode::PartialSuccess
            } else {
                ExitCode::Success
            };
            if cli.json {
                return Ok(Outcome::new(cli, code, &receipt_dto(&receipt)));
            }
            let text = render_receipt(&receipt);
            if receipt.is_partial() {
                // 缺口写 stderr：stdout 仍然只包含结果本身（JPA-06-002 §23）。
                eprintln!("jpa: 导入有缺口——{}", receipt.gap_summary());
            }
            Ok(Outcome {
                exit_code: code,
                text,
            })
        }
    }
}

/// `jpa cpu`：热点分析与质量检测（计划 §6.1，WP-P4-004~008 的产品出口）。
///
/// 与 `run_data` 同一条纪律：只取服务、组装输出、定退出码。区别在于退出码不是
/// 这里比较字段得出的，而是 `report.exit_code()`——`cpu_service` 里那套「有拒绝账面 /
/// 完整性缺口 / 身份违反 / 差分被拒 ⇒ PARTIAL」的判定必须被 Desktop 免代价继承，写在
/// 入口层的版本永远不会出现在 Desktop 里。
fn run_cpu(cli: &Cli, service: &ApplicationService, sub: &CpuCommand) -> Result<Outcome, JpaError> {
    let cpu = CpuService::from_service(service)?;
    match sub {
        CpuCommand::Analyze { args } => {
            let dataset_id = dataset_id_of(&args.dataset, "cpu.analyze")?;
            let options = args.to_options("cpu.analyze")?;
            let report = cpu.analyze(dataset_id, &options)?;
            let code = report.exit_code();
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: report.lines().join("\n"),
                }
            })
        }
        CpuCommand::Quality { dataset } => {
            let dataset_id = dataset_id_of(dataset, "cpu.quality")?;
            let report = cpu.quality(dataset_id)?;
            let code = report.exit_code();
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: report.lines().join("\n"),
                }
            })
        }
    }
}

/// `jpa memory`：判定全在 `MemoryService`，本层只取服务、组装输出、定退出码。
/// 非 `--json` 形态给一段人读摘要；`--json` 形态给完整 `MemoryAnalysisReport`。
fn run_memory(
    cli: &Cli,
    service: &ApplicationService,
    sub: &MemoryCommand,
) -> Result<Outcome, JpaError> {
    let memory = MemoryService::from_service(service)?;
    match sub {
        MemoryCommand::Analyze { args } => {
            // L5（痛点 17）：现场见过 `xxx.hpro`（少一个 f）。识别以内容为准是对的，
            // 但「识别 OK 且无提醒」会让用户以为工具默认了命名。提醒只走 **stderr**：
            // 不改 exit_code、不改 JSON data（JPA-06-002 §23 stdout 纯净纪律）。
            warn_on_hprof_extension(&args.file);
            let config_rules = service.config().analysis.singleton_rules;
            let options = args.to_options("memory.analyze", &config_rules)?;
            let report = memory.analyze(&options)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: memory_brief(&report),
                }
            })
        }
    }
}

/// L5（痛点 17）：扩展名与内容不符时的 stderr 提醒。
///
/// 两个方向都说：内容确是 HPROF 但后缀不是 `.hprof`（现场常见的手滑截断），
/// 和后缀是 `.hprof` 但文件头没有魔数。两者都**只提醒不拦**：判定仍由内容给出，
/// 改名不会改变任何结论（JPA-07-004 §6.1 第 6 级线索）。
fn warn_on_hprof_extension(path: &Path) {
    if !path.is_file() {
        // 路径根本不在：服务侧会说「文件不存在」，这里不叠加提醒。
        return;
    }
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |value| value.to_string_lossy().to_string(),
    );
    let extension_is_hprof = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("hprof"));
    let content_is_hprof = jpa_application::looks_like_hprof(path);
    if content_is_hprof && !extension_is_hprof {
        eprintln!(
            "jpa: 提醒：`{name}` 的扩展名不是 `.hprof`，但文件头确是 HPROF——分析照常进行\n\
             jpa: （判定以内容为准，改名不会改变结果）；若还要交给按扩展名路由的外部工具，\n\
             jpa:   建议归档时重命名为 `{stem}.hprof`。",
            stem = path
                .file_stem()
                .map_or_else(|| name.clone(), |value| value.to_string_lossy().to_string()),
        );
    } else if !content_is_hprof && extension_is_hprof {
        eprintln!(
            "jpa: 提醒：`{name}` 的扩展名是 `.hprof`，但文件头没有 `JAVA PROFILE 1.0.` 魔数——\n\
             jpa:   下面的结果/失败口径均以内容为准，重命名不会让它变成 heap dump。",
        );
    }
}

/// `jpa gc`：判定全在 `GcService`，本层只把 `--file` 交上去。
fn run_gc(cli: &Cli, service: &ApplicationService, sub: &GcCommand) -> Result<Outcome, JpaError> {
    let gc = GcService::from_service(service)?;
    match sub {
        GcCommand::Metrics { args } => {
            let options = args.to_options();
            let report = gc.analyze_gc_log_file(&args.file, &options)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: gc_brief(&report),
                }
            })
        }
    }
}

/// `jpa thread`：判定全在 [`ThreadService`]，本层只选剖面、组装人读摘要。
///
/// 四个子命令跑的是同一次分析：`--json` 输出与剖面无关（同一份
/// `ThreadAnalysisReport`），只有人读摘要随剖面变侧重。把四份剖面拆成四次分析
/// 会给同一数据开四个真相。
fn run_thread(
    cli: &Cli,
    service: &ApplicationService,
    sub: &ThreadCommand,
) -> Result<Outcome, JpaError> {
    let (focus, args) = match sub {
        ThreadCommand::Lifecycle { args } => ("lifecycle", args),
        ThreadCommand::Virtual { args } => ("virtual", args),
        ThreadCommand::Pool { args } => ("pool", args),
        ThreadCommand::Deadlock { args } => ("deadlock", args),
    };
    let report = ThreadService::from_service(service)?.analyze(&args.to_options())?;
    let code = report.exit_code;
    Ok(if cli.json {
        Outcome::new(cli, code, &report)
    } else {
        Outcome {
            exit_code: code,
            text: thread_brief(focus, &report),
        }
    })
}

/// `jpa lock`：与 `jpa thread` 共用同一份输入与同一张等待图。
fn run_lock(
    cli: &Cli,
    service: &ApplicationService,
    sub: &LockCommand,
) -> Result<Outcome, JpaError> {
    let (focus, args) = match sub {
        LockCommand::Contention { args } => ("contention", args),
        LockCommand::Graph { args } => ("graph", args),
    };
    let report = LockService::from_service(service)?.analyze(&args.to_options())?;
    let code = report.exit_code;
    Ok(if cli.json {
        Outcome::new(cli, code, &report)
    } else {
        Outcome {
            exit_code: code,
            text: lock_brief(focus, &report),
        }
    })
}

/// `jpa trace`：OTLP 入口，五件分析一次跑完。
fn run_trace(
    cli: &Cli,
    service: &ApplicationService,
    sub: &TraceCommand,
) -> Result<Outcome, JpaError> {
    let (focus, args) = match sub {
        TraceCommand::Tree { args } => ("tree", args),
        TraceCommand::CriticalPath { args } => ("critical-path", args),
        TraceCommand::Link { args } => ("link", args),
    };
    let report = TraceService::from_service(service)?.analyze(&args.to_options())?;
    let code = report.exit_code;
    Ok(if cli.json {
        Outcome::new(cli, code, &report)
    } else {
        Outcome {
            exit_code: code,
            text: trace_brief(focus, &report),
        }
    })
}

/// `jpa jvm`：JVM 枚举与能力探测。与 `jpa thread|lock|trace` 同范式——本层只把
/// 参数交给 [`MonitorService`]，退出码取 `report.exit_code` 而不是入口硬编码；三条
/// 命令都不得要真 JVM（无 JVM ⇒ 空候选 / 未探测，仍出完整信封）。
fn run_jvm(cli: &Cli, service: &ApplicationService, sub: &JvmCommand) -> Result<Outcome, JpaError> {
    let monitor = MonitorService::from_service(service)?;
    match sub {
        JvmCommand::List { jcmd } => {
            let report = monitor.jvm_list(jcmd.clone())?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: jvm_list_brief(&report),
                }
            })
        }
        JvmCommand::Capabilities { pid, jcmd } => {
            let report = monitor.jvm_capabilities(*pid, jcmd.clone())?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: jvm_capabilities_brief(&report),
                }
            })
        }
        JvmCommand::Describe { pid } => {
            let report = monitor.jvm_describe(*pid)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: jvm_describe_brief(&report),
                }
            })
        }
    }
}

/// `jpa monitor` 三条命令的入口（P7 计划 §Stage 9.1）。
///
/// 三条都走 `MonitorService`；未授权 / 超预算 / 无桥的拒绝由 service 抛 `Err`，
/// 顶层统一映射退出码，绝不在此硬编码 0。
fn run_monitor(
    cli: &Cli,
    service: &ApplicationService,
    sub: &MonitorCommand,
) -> Result<Outcome, JpaError> {
    let monitor = MonitorService::from_service(service)?;
    match sub {
        MonitorCommand::Sample { pid, replay } => {
            let report = monitor.monitor_sample(&monitor_source(replay.clone()), *pid)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: monitor_sample_brief(&report),
                }
            })
        }
        MonitorCommand::Watch {
            pid,
            rounds,
            interval_ms,
            replay,
        } => {
            let report = monitor.monitor_watch(
                &monitor_source(replay.clone()),
                *pid,
                *rounds,
                *interval_ms,
                None,
            )?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: monitor_watch_brief(&report),
                }
            })
        }
        MonitorCommand::Series {
            pid,
            rounds,
            interval_ms,
            replay,
        } => {
            let report = monitor.monitor_series(
                &monitor_source(replay.clone()),
                *pid,
                *rounds,
                *interval_ms,
                None,
            )?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: monitor_series_brief(&report),
                }
            })
        }
    }
}

/// `--replay` 有值即走录制回放，否则走真进程桥（把「假 bridge」的选择收在一处）。
fn monitor_source(replay: Option<PathBuf>) -> MonitorSource {
    match replay {
        Some(path) => MonitorSource::Replay(path),
        None => MonitorSource::Live,
    }
}

/// `jpa diagnose` 六命令的执行入口（P7 计划 §Stage 9.1c）。
///
/// 六条命令共用一个 `run_diagnose`：把子命令映射成 [`DiagnosticOperation`] + [`DiagnoseOptions`]，
/// 走 `DiagnosticService`（组合根，默认拒绝的 `DenyAllAuthorization`）。退出码取
/// `report.exit_code`（即判红要素自己的映射）而不入口硬编码；未授权 / 超预算时人读摘要
/// 里一定带 `审计引用 ID` 一行（计划硬要求，非错误路径而是带审计的非零结论）。
fn run_diagnose(
    cli: &Cli,
    service: &ApplicationService,
    sub: &DiagnoseCommand,
) -> Result<Outcome, JpaError> {
    let args = sub.args();
    let options = DiagnoseOptions {
        duration_secs: args.duration,
        max_event_rate: args.max_event_rate,
        production: args.production,
    };
    let diagnostic = DiagnosticService::from_service(service)?;
    let report = diagnostic.diagnose(sub.operation(), args.pid, &options)?;
    let code = report.exit_code;
    Ok(if cli.json {
        Outcome::new(cli, code, &report)
    } else {
        Outcome {
            exit_code: code,
            text: diagnose_brief(&report),
        }
    })
}

/// 一次诊断准入的人读摘要（与 `--json` 同一份 `DiagnoseReport`，不另起一套数字）。
fn diagnose_brief(report: &DiagnoseReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# JPA 在线诊断（{} · pid {}）\n\n",
        report.operation, report.pid
    ));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!("- 能力：{}\n", report.capability));
    out.push_str(&format!("- 影响档：{}\n", report.impact_severity));
    out.push_str(&format!(
        "- 准入：{}\n",
        if report.admitted {
            "八要素全过（真机采集臂归 PoC 二进制）"
        } else {
            "被安全闸门拦下，未下发任何诊断动作"
        },
    ));
    out.push_str(&format!(
        "- 判红要素：{}\n",
        if report.refusals.is_empty() {
            "（无）".to_string()
        } else {
            report.refusals.join(" / ")
        },
    ));
    out.push_str(&format!(
        "- 审计引用 ID：{}\n",
        report
            .audit_ref
            .clone()
            .unwrap_or_else(|| "（无）".to_string()),
    ));
    out
}

/// `jpa anomaly` 三命令的执行入口（P8 计划 §Stage 8，WP-P8-003~007 的终端面）。
///
/// 与 `jpa report anomaly --view` 共用同一份 [`AnomalyArgs`] 与同一批 service 方法，
/// 因此「终端说检出 3 条」与「报告说检出 3 条」不可能分叉（DoD1 双入口）。退出码一律
/// 取服务层报告里的 `exit_code`：被 `NOT_COMPARABLE` 硬门拦下时 `detect` 仍返 `Ok`
/// （一个可审计的判定不是错误），但码不是 0，本层不比较字段自己定码。
fn run_anomaly(
    cli: &Cli,
    service: &ApplicationService,
    sub: &AnomalyCommand,
) -> Result<Outcome, JpaError> {
    let diagnosis = DiagnosisService::from_service(service)?;
    match sub {
        AnomalyCommand::Detect(args) => {
            let report = diagnosis.detect(&args.to_detect()?)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: detect_brief(&report),
                }
            })
        }
        AnomalyCommand::Baseline { target_id } => {
            let board = diagnosis.baseline_board(target_id)?;
            let code = board.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &board)
            } else {
                Outcome {
                    exit_code: code,
                    text: baseline_brief(&board),
                }
            })
        }
        AnomalyCommand::Explain { anomaly_id } => {
            // 「查无此异常」是一个可审计的结论而不是一个存储错误：这里才把它翻成退出码 4。
            let explanation = diagnosis.explain_anomaly(anomaly_id)?.ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "查无异常 {anomaly_id}：解释链只能回查已落库的异常行，本层不代造一条"
                ))
                .with_operation("anomaly.explain")
                .with_exit_code(ExitCode::TargetNotFound)
            })?;
            // 退出码的唯一出处仍是渲染器：人读与 `--json` 必须同码。
            let code = AnomalyReport::for_explanation(&explanation).exit_code();
            Ok(if cli.json {
                Outcome::new(cli, code, &explanation)
            } else {
                Outcome {
                    exit_code: code,
                    text: explain_brief(&explanation),
                }
            })
        }
    }
}

/// `jpa root-cause` 四命令的执行入口（P8 计划 §Stage 8，WP-P8-008~012）。
///
/// **没有一条命令会执行一份验证计划**：`verify-plan` 只回答「这份计划能不能下发」，
/// 要采集得回 `jpa diagnose` 的八要素闸门（**O5**）。默认拒绝下被拦下是非零退出但
/// **不是**错误（与 P7 `jpa diagnose` 同口径：一个可审计的判定必须能被脚本区分于崩溃）。
fn run_root_cause(
    cli: &Cli,
    service: &ApplicationService,
    sub: &RootCauseCommand,
) -> Result<Outcome, JpaError> {
    let diagnosis = DiagnosisService::from_service(service)?;
    match sub {
        RootCauseCommand::Analyze(args) => {
            let options = args.to_analyze(&diagnosis, "rootcause.analyze")?;
            let report = diagnosis.analyze(&options)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: analyze_brief(&report),
                }
            })
        }
        // 只出排名：同一份 `analyze`，但强制不落库。「看一眼排序」不该在
        // `diagnostic_session` 里留下一行诊断记录，所以这里的 `persist = false`
        // 是本命令的语义而不是调用方的旋钮（`--dry-run` 才是那个旋钮）。
        RootCauseCommand::Rank(args) => {
            let mut options = args.to_analyze(&diagnosis, "rootcause.rank")?;
            options.persist = false;
            let report = diagnosis.analyze(&options)?;
            let code = report.exit_code;
            Ok(if cli.json {
                Outcome::new(cli, code, &report)
            } else {
                Outcome {
                    exit_code: code,
                    text: rank_brief(&report),
                }
            })
        }
        RootCauseCommand::VerifyPlan(args) => {
            const OP: &str = "rootcause.verify-plan";
            let method = jpa_application::parse_verification_method(OP, &args.method)?;
            let plan = diagnosis.plan_for_hypothesis(
                &args.hypothesis,
                method,
                &args.objective,
                args.duration,
            )?;
            let line = diagnosis.admit_verification_plan(&plan, args.pid, args.production)?;
            // 十步缺口由服务层的纯函数给：本层不重列 §14.3 的步骤名，否则
            // 「引擎认为缺哪几步」会有两份清单。
            let missing = plan_missing_steps(&plan);
            let code = line.exit_code;
            Ok(if cli.json {
                Outcome::new(
                    cli,
                    code,
                    &PlanOutcome {
                        plan: &line,
                        missing_steps: &missing,
                    },
                )
            } else {
                Outcome {
                    exit_code: code,
                    text: plan_brief(&line, &missing),
                }
            })
        }
        RootCauseCommand::Relate(args) => {
            const OP: &str = "rootcause.relate";
            let kind = jpa_application::parse_relation_kind(OP, &args.kind)?;
            let quality = jpa_application::parse_quality_state(OP, &args.quality)?;
            let id = diagnosis.relate_evidence(
                &args.hypothesis,
                &args.evidence,
                kind,
                quality,
                args.note.clone(),
                &Timestamp::now(),
            )?;
            Ok(if cli.json {
                Outcome::new(cli, ExitCode::Success, &id)
            } else {
                Outcome {
                    exit_code: ExitCode::Success,
                    text: relate_brief(&id, args, kind.label(), quality.label()),
                }
            })
        }
    }
}

/// `jpa root-cause verify-plan --json` 的载荷。
///
/// 闸门结论与十步缺口必须**同时**机器可读：只交前者，脚本就会把一份 §14.3 的骨架
/// 当成一份可执行的工单。
#[derive(serde::Serialize)]
struct PlanOutcome<'a> {
    plan: &'a PlanLine,
    missing_steps: &'a [&'a str],
}

/// 一次检测的人读摘要（与 `--json` 同一份 [`DetectReport`]，不另起一套数字）。
fn detect_brief(report: &DetectReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# JPA 性能异常检测（run {} · dataset {}）\n\n",
        report.run_id, report.dataset_id
    ));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!("- 可比性：{}\n", report.comparability));
    out.push_str(&format!(
        "- 硬门：{}\n",
        if report.blocked {
            "NOT_COMPARABLE 拦下，回归类候选全部丢弃（§16）"
        } else {
            "通过"
        },
    ));
    out.push_str(&format!(
        "- 检出：{} 条异常，本次写入 {} 行\n",
        report.detections, report.rows_written
    ));
    out.push_str(&format!(
        "- 样本：{} 点参与判定；未接线槽位 {}\n",
        report.sample_count,
        list_or_none(&report.unwired_slots)
    ));
    out.push_str(&format!(
        "- 未评估的域：{}\n",
        if report.not_evaluated.is_empty() {
            "（无）".to_string()
        } else {
            report
                .not_evaluated
                .iter()
                .map(|(domain, reason)| format!("{domain}（{reason}）"))
                .collect::<Vec<_>>()
                .join(" / ")
        },
    ));
    // §21.4：这一行是本命令最容易被读错的地方，所以它单独成行而不是并进计数。
    out.push_str(&format!(
        "- 能否读成「无异常」：{}（{}）\n",
        yes_no(report.reads_as_clean),
        if report.reads_as_clean {
            "域齐、样本非空、未被硬门拦下"
        } else {
            "缺口见上面两行；「没报异常」不等于「一切正常」"
        }
    ));
    out
}

/// 基线看板的人读摘要（空看板不等于「一切正常」，WP-P8-003）。
fn baseline_brief(board: &BaselineBoard) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA 基线看板（target {}）\n\n", board.target_id));
    push_brief_head(
        &mut out,
        &board.disclaimers,
        Some(&board.confidence_limit),
        board.partial,
        board.exit_code,
    );
    let usable = board.rows.iter().filter(|row| row.can_bound).count();
    let unsupported = board.rows.iter().filter(|row| !row.supported).count();
    let isolated: usize = board.rows.iter().map(|row| row.isolated_windows).sum();
    out.push_str(&format!(
        "- 基线 {} 条：可定界 {}，不可定界 {}，V1.0 不支持的种类 {}（**C8**：不默默当可用）\n",
        board.rows.len(),
        usable,
        board.rows.len() - usable,
        unsupported
    ));
    out.push_str(&format!("- 污染隔离窗口合计：{isolated}\n\n"));
    out.push_str("## 逐条\n\n");
    if board.rows.is_empty() {
        out.push_str("- （本目标下一条基线也没有：这是「无法定界」而不是「正常」）\n");
    }
    for row in &board.rows {
        out.push_str(&format!(
            "- [{}] {} · {} · 负载 {} · 样本 {}/{} · 期望 {} · 质量 {} · 可定界 {} · 隔离 {}\n",
            row.id,
            row.metric_id,
            row.kind,
            row.workload_class,
            row.sample_count,
            row.min_samples,
            row.median,
            row.quality,
            yes_no(row.can_bound),
            row.isolated_windows
        ));
        out.push_str(&format!(
            "  指纹：env {} / workload {}\n",
            row.environment_fingerprint, row.workload_fingerprint
        ));
        out.push_str(&format!(
            "  窗口 {:?} · 口径 {}\n  上限：{}\n",
            row.window, row.recipe, row.limit
        ));
    }
    out.push_str("\n## 静态阈值出处（§8，与基线共同构成定界口径）\n\n");
    for (name, source) in &board.provenance {
        out.push_str(&format!("- {name}：{source}\n"));
    }
    out
}

/// 一条异常解释链的人读摘要（§21.4「结论 → 证据 → 原始记录」逐跳可回查）。
///
/// 本段不调 [`push_brief_head`]：[`AnomalyExplanation`] 里没有 `disclaimers` 字段，
/// 免责段的出处在 `report/anomaly.rs` 的渲染器里。在这里现造一份就是第二套话术，
/// 而两条路径的免责段迟早会不一样长。
fn explain_brief(explanation: &AnomalyExplanation) -> String {
    let anomaly = &explanation.anomaly;
    let mut out = String::new();
    out.push_str(&format!("# JPA 异常解释链（{}）\n\n", anomaly.id));
    out.push_str(&format!("- 类型：{}\n", anomaly.anomaly_type.label()));
    out.push_str(&format!(
        "- 目标：{} {}\n",
        entity_tag(&anomaly.target.entity_type),
        anomaly.target.entity_id
    ));
    out.push_str(&format!(
        "- 窗口：{} → {} · 关联 {} 个指标身份\n",
        anomaly.window.start.unix_millis().unwrap_or(0),
        anomaly.window.end.unix_millis().unwrap_or(0),
        anomaly.metrics.len()
    ));
    out.push_str(&format!(
        "- 可比性：{} · 观测 {} · 期望带 [{}, {}] · 偏离 {}‰\n",
        anomaly.comparability.label(),
        anomaly.observed,
        presence_text(anomaly.expected.low.value().copied()),
        presence_text(anomaly.expected.high.value().copied()),
        anomaly.deviation_permille
    ));
    out.push_str(&format!(
        "- 分级：{} · 置信 {:.2} · 生命周期 {} · 检测器版本 {}\n",
        anomaly.severity,
        anomaly.confidence.value(),
        anomaly.lifecycle.state.label(),
        anomaly.detector_version
    ));
    let quality = &anomaly.quality;
    out.push_str(&format!(
        "- 输入质量：覆盖 {}/{} 观测面 · 样本 {} · 缺失 {}‰ · 基线 {} · 对齐 {}\n",
        quality.input_coverage.got,
        quality.input_coverage.want,
        quality.sample_count,
        quality.missing_permille,
        quality.baseline_quality.label(),
        quality.time_alignment.label()
    ));
    out.push_str(&format!("- 适用面限制：{}\n", quality.limitation));
    out.push_str(&format!(
        "\n## 证据（{} 条关系行）\n\n",
        explanation.evidence.len()
    ));
    if explanation.evidence.is_empty() {
        out.push_str("- （异常行里没有证据：§20 要求至少一条，缺即本异常不该进报告）\n");
    }
    for item in &explanation.evidence {
        out.push_str(&format!(
            "- [{}] {} · source {} · 指标 {} · 质量 {}\n  原始记录：{}\n",
            item.id,
            item.evidence_type,
            item.source_id,
            item.metric_id
                .as_ref()
                .map_or_else(|| "—".to_string(), |id| id.to_string()),
            item.quality.label(),
            item.evidence_ref
        ));
    }
    out.push_str("\n## 检测运行\n\n");
    match &explanation.run {
        Some(run) => out.push_str(&format!(
            "- 运行行 {} · 检测器 {} · 状态 {} · 候选 {} → 异常 {} · 抑制 {}\n",
            run.id,
            run.detector_type,
            run.run_status,
            run.candidate_count,
            run.anomaly_count,
            run.suppressed_count
        )),
        // `None` 必须能被读出来：它意味着「库里有一条异常但没有对应的运行行」，
        // 于是 §24.5「检测结果可重算」当场不成立——不能用默认值补一个运行出来。
        None => out.push_str(
            "- 运行行缺失（run = None）：§24.5「检测结果可重算」当场不成立，本层不补造一行\n",
        ),
    }
    out
}

/// 一次根因分析的人读摘要（与 `--json` 同一份 [`AnalysisReport`]）。
///
/// 段序是定的：免责 → 上下文 → 证据台账 → §16.5 判据 → 排序 → 结论 → 计划 → 缺口。
/// 把「结论」排在证据台账与判据**之后**是刻意的：先读到 `CONFIRMED` 再读到
/// 「三条支持证据里有两条原件不在」是两种完全不同的阅读体验（**R-75** / **R-82**）。
fn analyze_brief(report: &AnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA 根因分析（会话 {}）\n\n", report.session_id));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str("## 上下文\n\n");
    out.push_str(&format!(
        "- 完整度 {}：十三项里 {} 项有值\n\n",
        report.context_completeness, report.context_stated_fields
    ));
    out.push_str("## 证据装载台账（**D-276**）\n\n");
    let load = &report.evidence;
    out.push_str(&format!(
        "- 关系行 {} 条：原件回查到 {}，原件不在 {}，极性与质量打架 {}，非极性 {}\n",
        load.relations, load.resolved, load.unavailable, load.incoherent, load.contextual
    ));
    out.push_str(&format!(
        "- 真装进支持/反证 {} 条，两侧都不计 {}，去重跳过 {}；参与异常 {} 条\n",
        load.attached, load.uncommitted, load.duplicate, load.anomalies
    ));
    out.push_str(&format!(
        "- §4.4 目标身份可验：{}（{}）\n\n",
        yes_no(load.target_identity_matches),
        load.identity_note
    ));
    out.push_str("## §16.5 三条跨模块判据\n\n");
    let gate = &report.gate;
    out.push_str(&format!(
        "- 时间关系兼容 {} · 目标身份一致 {} · 竞争性假设已评估 {}\n",
        yes_no(gate.temporal_is_compatible),
        yes_no(gate.target_identity_matches),
        yes_no(gate.competitors_are_assessed)
    ));
    out.push_str(&format!(
        "- 未通过：{}（结论上限据此压档，不由本层重算）\n\n",
        join_or_none_owned(&gate.unmet)
    ));
    out.push_str(&format!("## 假设排序（{} 条）\n\n", report.hypotheses));
    push_ranking(&mut out, &report.ranking);
    out.push_str("\n## 结论\n\n");
    out.push_str(&format!(
        "- 结论态 {} · 置信 {:.2} · 可行动 {}\n",
        report.status,
        report.conclusion_confidence,
        yes_no(report.actionable)
    ));
    // **M2**：「结论态 POSSIBLE」有两种读法——证据只到这，或被嗅探压到这。压档理由
    // 只留在下面的「限制」行里容易被跳过，故在结论态同处点名来源。判据与
    // `report/src/diagnosis.rs` 的 `## 症状来源` 段读同一份 `symptom_sniffing`，
    // 两面不可能给出两种说法。
    if let Some(sniffing) = &report.symptom_sniffing {
        let used = sniffing.inputs.iter().filter(|row| row.used).count();
        out.push_str(&format!(
            "- 症状来源：{}（{} 份输入中 {used} 份参与判定，选中 {}）\n  {}\n",
            sniffing.source,
            sniffing.inputs.len(),
            sniffing.selected,
            sniffing.cap_note
        ));
    }
    out.push_str(&format!(
        "- 主因：{}\n",
        report
            .primary_cause
            .clone()
            .unwrap_or_else(|| "（未确立主因——这是 §4.9 允许的出口，不是失败）".to_string())
    ));
    out.push_str(&format!(
        "- 贡献因素：{}\n",
        join_or_none(&report.contributing)
    ));
    if let Some(reason) = &report.inconclusive_reason {
        out.push_str(&format!("- 不确定原因：{reason}\n"));
    }
    out.push_str(&format!("- 限制：{}\n", join_or_none(&report.limitations)));
    out.push_str(&format!("- 本次写入行数：{}\n\n", report.rows_written));
    out.push_str(&format!(
        "## 验证计划（{} 份，全部待授权；本层不执行任何一份）\n\n",
        report.plans.len()
    ));
    if report.plans.is_empty() {
        out.push_str("- （本轮没有需要补采的验证动作）\n");
    }
    for plan in &report.plans {
        push_plan_line(&mut out, plan);
    }
    out.push_str(&format!("\n## 证据缺口（{} 条）\n\n", report.gaps.len()));
    for gap in &report.gaps {
        out.push_str(&format!("- {gap}\n"));
    }
    // L4（痛点 14）：终端摘要与报告 markdown 共用同一派生函数，两面措辞不漂移。
    let checklist = next_collection_checklist(report);
    if !checklist.is_empty() {
        out.push_str("\n## 下次采集清单\n\n");
        for item in &checklist {
            out.push_str(&format!("- {item}\n"));
        }
        out.push_str(&format!("\n{}\n", CHECKLIST_PROVENANCE));
    }
    out
}

/// `jpa root-cause rank` 的人读输出：只交排序表 + 为什么它不落库。
fn rank_brief(report: &AnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# JPA 根因排序（会话 {}，本轮不落库）\n\n",
        report.session_id
    ));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!("## 假设排序（{} 条）\n\n", report.hypotheses));
    push_ranking(&mut out, &report.ranking);
    out.push_str(
        "\n本节是 `root-cause analyze` 的一个投影：它强制 `persist = false`，因此不会在\n\
         `diagnostic_session` 里留下一行——「看一眼排名」不该污染会话历史。\n",
    );
    out
}

/// 排序表（`analyze` 与 `rank` 共用一份渲染，两处不可能给出两张不同的表）。
fn push_ranking(out: &mut String, ranking: &[HypothesisLine]) {
    if ranking.is_empty() {
        out.push_str(
            "- （本轮没有生成任何假设：这是上下文或证据不足的结果，而不是「没有原因」）\n",
        );
        return;
    }
    for line in ranking {
        out.push_str(&format!(
            "- #{} {} · {} · 分 {:.3} / 置信 {:.2} · 支持 {} 反证 {} · 验证成本档 {}\n",
            line.rank,
            line.id,
            line.family,
            line.score,
            line.confidence,
            line.supporting,
            line.contradicting,
            line.verification_cost
        ));
        out.push_str(&format!("  {}\n", line.statement));
        out.push_str(&format!(
            "  缺失证据：{}\n",
            join_or_none_owned(&line.missing)
        ));
    }
    out.push_str("\n分数只用于排序（§11.5），不得被读成置信度；两者分列在此是有意的。\n");
}

/// 一份验证计划的闸门结论（`analyze` 的计划段与 `verify-plan` 共用一份渲染）。
fn push_plan_line(out: &mut String, plan: &PlanLine) {
    out.push_str(&format!(
        "- [{}] {} · 假设 {} · 需特别授权 {} · 会改变目标行为 {} · 授权态 {}\n",
        plan.id,
        plan.method,
        plan.hypothesis_id,
        yes_no(plan.requires_special_authorization),
        yes_no(plan.mutates_target),
        plan.authorization
    ));
    // 三态而不是两态：「闸门没跑」既不等于放行也不等于判红（§21.4 同一纪律）。
    let verdict = match &plan.gate_note {
        Some(note) => format!("未运行（{note}）"),
        None if plan.admitted => "八要素全过".to_string(),
        None => format!("判红：{}", join_or_none_owned(&plan.refusals)),
    };
    out.push_str(&format!(
        "  闸门：{verdict}（退出码 {} {}）\n",
        plan.exit_code.as_i32(),
        plan.exit_code.label()
    ));
    out.push_str(&format!(
        "  审计引用：{}\n",
        plan.audit_ref
            .clone()
            .unwrap_or_else(|| "（无——闸门未运行就没有审计行）".to_string())
    ));
}

/// `jpa root-cause verify-plan` 的人读输出。
fn plan_brief(line: &PlanLine, missing: &[&'static str]) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA 验证计划准入（{}）\n\n", line.id));
    out.push_str(&format!(
        "- Partial Result：{}（退出码 {} {}）\n\n",
        yes_no(line.exit_code != ExitCode::Success),
        line.exit_code.as_i32(),
        line.exit_code.label()
    ));
    push_plan_line(&mut out, line);
    out.push_str(&format!("\n## 十步缺口（{} 步未填）\n\n", missing.len()));
    out.push_str(
        "「闸门放行」不等于「计划已完备」：下面这些步骤没人做过之前，这份计划只是\n\
         §14.3 的骨架，不是一份能交给别人的工单。\n\n",
    );
    if missing.is_empty() {
        out.push_str("- （十步齐备）\n");
    }
    for step in missing {
        out.push_str(&format!("- {step}\n"));
    }
    out
}

/// `jpa root-cause relate` 的人读输出（只回关系行的身份，不复述假设本体）。
fn relate_brief(
    id: &str,
    args: &RootCauseRelateArgs,
    kind: &'static str,
    quality: &'static str,
) -> String {
    let mut out = String::new();
    out.push_str("# JPA 证据↔假设关系登记\n\n");
    out.push_str(&format!("- 关系行 ID：{id}\n"));
    out.push_str(&format!("- 假设：{}\n", args.hypothesis));
    out.push_str(&format!("- 证据：{}\n", args.evidence));
    out.push_str(&format!("- 类型：{kind} · 质量：{quality}\n"));
    out.push_str(&format!(
        "- 说明：{}\n",
        if args.note.is_empty() {
            "（未填写）"
        } else {
            args.note.as_str()
        }
    ));
    out.push_str(
        "\n这条边是 §16.2 强态（CONFIRMED / STRONGLY_SUPPORTED）能真正达到的**唯一正当路径**：\n\
         支持不是从症状推出来的。同一 (假设, 证据, 类型) 重跑是整行替换，不会越写越多。\n",
    );
    out
}

/// 空列表要说成「（无）」而不是打一个空串：空串在终端上看起来像渲染坏了。
fn join_or_none(items: &[String]) -> String {
    join_or_none_owned(items)
}

/// 同上，但对 `&[&'static str]` 与 `&[String]` 通用（[`EvidenceRelationKind`] 之类标签混用）。
fn join_or_none_owned<T: std::fmt::Display>(items: &[T]) -> String {
    if items.is_empty() {
        "（无）".to_string()
    } else {
        items
            .iter()
            .map(|item| item.to_string())
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

/// [`list_or_none`] 的 `&[&'static str]` 版（`DetectReport.unwired_slots`）。
fn list_or_none(items: &[&'static str]) -> String {
    if items.is_empty() {
        "（无）".to_string()
    } else {
        items.join(" / ")
    }
}

/// 期望带的端点形：缺就写一个破折号，绝不写 `0`。
///
/// `ABSENT ≠ 0` 是 P2 起的纪律：期望带缺上界时打 `0` 会被读成「期望就是 0」，
/// 而那正是 **R-77** 禁止的假基线。入参取 `Option<f64>` 而不是 `Presence`：
/// 本层不依赖 `jpa-domain`（依赖表里就没有），递一个已解构的值过去就够了。
fn presence_text(value: Option<f64>) -> String {
    value.map_or_else(|| "—".to_string(), |v| v.to_string())
}

/// 实体类型标签：取落库同一个 serde 字面值，本层不重抄一张 19 行的表。
fn entity_tag(kind: &EntityType) -> String {
    serde_json::to_value(kind).map_or_else(
        |_| "UNKNOWN".to_string(),
        |json| json.as_str().unwrap_or("UNKNOWN").to_string(),
    )
}

/// 丢弃三项的统一文本段（sample/watch/series 共用，不各写一份）。
fn dropped_line(points: u64, events: u64, frames: u64) -> String {
    format!("丢弃（点/事件/帧）：{points} / {events} / {frames}")
}

fn monitor_sample_brief(report: &MonitorSampleReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA JVM 实时采样（pid {}）\n\n", report.pid));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "- 完成轮次：{}；采到点：{}；{}\n\n",
        report.rounds_polled,
        report.point_count,
        dropped_line(
            report.dropped_points,
            report.dropped_events,
            report.dropped_frames
        ),
    ));
    out.push_str("## 采到的点\n\n");
    if report.points.is_empty() {
        out.push_str("（本轮未采到点；空是合法结果，不得读成「不支持」）\n");
    } else {
        for point in &report.points {
            let metric = serde_json::to_string(&point.metric_id).unwrap_or_default();
            let value = serde_json::to_string(&point.value).unwrap_or_default();
            out.push_str(&format!("  - {metric}｜{:?}｜{value}\n", point.quality));
        }
    }
    out
}

fn monitor_watch_brief(report: &MonitorWatchReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA JVM 连续监控（pid {}）\n\n", report.pid));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "- 请求轮次：{}；完成轮次：{}；采到点：{}；{}\n",
        report.rounds_requested,
        report.rounds_polled,
        report.point_count,
        dropped_line(
            report.dropped_points,
            report.dropped_events,
            report.dropped_frames
        ),
    ));
    if report.rounds_polled < report.rounds_requested {
        out.push_str("- 完成轮次少于请求：受 §8.1 默认采样间隔钓制，不是失败。\n");
    }
    out
}

fn monitor_series_brief(report: &MonitorSeriesReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA JVM 指标序列（pid {}）\n\n", report.pid));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "- 请求轮次：{}；完成轮次：{}；采到点：{}；曲线：{} 条；{}\n\n",
        report.rounds_requested,
        report.rounds_polled,
        report.point_count,
        report.series.len(),
        dropped_line(
            report.dropped_points,
            report.dropped_events,
            report.dropped_frames
        ),
    ));
    out.push_str("## 曲线\n\n");
    if report.series.is_empty() {
        out.push_str("（本轮未聚出任一条曲线；空是合法结果）\n");
    } else {
        for row in &report.series {
            let metric = serde_json::to_string(&row.metric).unwrap_or_default();
            out.push_str(&format!("  - {metric}（{} 个采样）\n", row.samples.len()));
        }
    }
    out
}

/// 枚举行的统一渲染（无命令行，只有 pid / 结论 / 权限 / 来源）。
fn jvm_row_line(row: &JvmTargetRowBrief) -> String {
    format!(
        "  - pid {}｜{}｜访问 {}｜来源 [{}]",
        row.pid,
        row.verdict,
        row.access,
        row.sources.join(",")
    )
}

fn jvm_list_brief(report: &jpa_application::JvmInventoryReport) -> String {
    let mut out = String::new();
    out.push_str("# JPA JVM 枚举\n\n");
    push_brief_head(
        &mut out,
        &report.disclaimers,
        report.confidence_limit.as_deref(),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "\n- 已确认 JVM：{}；未确定候选：{}；来源分歧：{}\n",
        report.targets.len(),
        report.undetermined.len(),
        report.divergences.len(),
    ));
    out.push_str("- 枚举臂命中：");
    if report.source_hits.is_empty() {
        out.push_str("（本轮无枚举臂产出）\n");
    } else {
        let parts: Vec<String> = report
            .source_hits
            .iter()
            .map(|h| match h.hits {
                Some(n) => format!("{}={}", h.source, n),
                None => format!("{}=不可得({})", h.source, h.state),
            })
            .collect();
        out.push_str(&format!("{}\n", parts.join("、")));
    }
    out.push_str("\n## 已确认目标\n\n");
    if report.targets.is_empty() {
        out.push_str("（本轮未发现已确认的 JVM；空是合法结果，不得读成「不支持」）\n");
    } else {
        for row in &report.targets {
            out.push_str(&jvm_row_line(&JvmTargetRowBrief::of(row)));
            out.push('\n');
        }
    }
    if !report.divergences.is_empty() {
        out.push_str("\n## 来源分歧（不静默择一）\n\n");
        for d in &report.divergences {
            out.push_str(&format!(
                "  - pid {}｜{}｜{}：{}\n",
                d.pid, d.kind, d.source, d.detail
            ));
        }
    }
    out
}

fn jvm_capabilities_brief(report: &jpa_application::JvmCapabilityReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA JVM 能力档案（pid {}）\n\n", report.pid));
    push_brief_head(&mut out, &report.disclaimers, None, false, report.exit_code);
    out.push_str(&format!(
        "\n- jcmd：{}；能力条目 {} 项；缺记录 {} 项\n",
        if report.jcmd_provided {
            "已提供"
        } else {
            "未提供（依赖 Attach 的项记未探测）"
        },
        report.profile.entries.len(),
        report.missing.len(),
    ));
    out.push_str("\n## 逐项结论\n\n");
    for entry in &report.profile.entries {
        out.push_str(&format!(
            "  - {:?}｜{:?}｜{}\n",
            entry.kind, entry.state, entry.method,
        ));
    }
    out
}

fn jvm_describe_brief(report: &jpa_application::JvmDescribeReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA JVM 描述（pid {}）\n\n", report.pid));
    push_brief_head(&mut out, &report.disclaimers, None, false, report.exit_code);
    if report.found {
        if let Some(row) = &report.target {
            out.push_str(&format!(
                "\n{}\n",
                jvm_row_line(&JvmTargetRowBrief::of(row))
            ));
            out.push_str(&format!("  结论证据：{}\n", row.evidence));
        }
    } else {
        out.push_str(&format!(
            "\n本轮枚举未命中 pid {}；退出码 {}（TargetNotFound），不是静默空档案。\n",
            report.pid,
            report.exit_code.as_i32()
        ));
    }
    out
}

/// 行渲染的局部视图（避免在 `main.rs` 里重复整段字段访问，也隔离 DTO 变动）。
struct JvmTargetRowBrief {
    pid: u32,
    verdict: String,
    access: String,
    sources: Vec<String>,
}

impl JvmTargetRowBrief {
    fn of(row: &jpa_application::JvmTargetRow) -> Self {
        Self {
            pid: row.pid,
            verdict: row.verdict.clone(),
            access: row.access.clone(),
            sources: row.sources.clone(),
        }
    }
}

/// 三条免责段 + 置信度上限 + Partial Result，排在任何数字之前。
///
/// 三个 brief 共用此段：入口层最容易犯的错是“只给计数、不给免责”。
fn push_brief_head(
    out: &mut String,
    disclaimers: &[String],
    confidence_limit: Option<&str>,
    partial: bool,
    code: ExitCode,
) {
    out.push_str("## 免责声明\n\n");
    for line in disclaimers {
        out.push_str(&format!("- {line}\n"));
    }
    if let Some(limit) = confidence_limit {
        out.push_str(&format!("- 关联置信度上限：{limit}\n"));
    }
    out.push_str(&format!(
        "- Partial Result：{}（退出码 {} {}）\n\n",
        if partial { "是" } else { "否" },
        code.as_i32(),
        code.label(),
    ));
}

/// 线程报告的人读摘要（数字与 `--json` 同一份 `ThreadAnalysisReport`）。
fn thread_brief(focus: &str, report: &ThreadAnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA 线程分析（剖面：{focus}）\n\n"));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "- 来源：{}（快照 {} 份，线程块 {}，去重线程 {}）\n",
        report.source.file,
        report.source.snapshot_count,
        report.source.thread_blocks,
        report.source.distinct_threads,
    ));
    out.push_str(&format!(
        "- 归一：事件 {} 条（等待 {} / 持有 {}）；句式不认识 {}；完备度 {}；死锁等级上限 {}\n\n",
        report.source.normalized_events,
        report.source.wait_event_count,
        report.source.hold_event_count,
        report.source.unsupported_line_count,
        report.source.normalization_completeness,
        report.source.normalization_grade_ceiling,
    ));
    match focus {
        "lifecycle" => {
            let l = &report.lifecycle;
            out.push_str("## 生命周期\n\n");
            out.push_str(&format!(
                "- 单快照：{}；前后线程数 {} → {}；窗口 {}\n",
                yes_no(l.single_snapshot),
                l.before_threads,
                l.after_threads,
                opt_text(l.window_ms.map(|v| v.to_string()).as_deref()),
            ));
            out.push_str(&format!(
                "- 状态变化 {} / 未变 {} / 新出现 {} / 消失 {}；「消失 ⇒ 终止」{}（非 0 即缺陷）\n",
                l.state_changed,
                l.unchanged,
                l.appeared,
                l.vanished,
                l.absence_derived_terminations
            ));
            out.push_str(&format!(
                "- 歧义名不配对 {}；创建未被观测 {}；起点即部分 {}\n\n",
                l.ambiguous_name, l.creation_unobserved, l.partial_at_start
            ));
            if !l.state_counts.is_empty() {
                out.push_str("| 状态 | 条数 |\n| :--- | ---: |\n");
                for (state, count) in &l.state_counts {
                    out.push_str(&format!("| {state} | {count} |\n"));
                }
            }
        }
        "virtual" => {
            let v = &report.virtual_threads;
            out.push_str("## 虚拟线程\n\n");
            out.push_str(&format!(
                "- 虚拟线程 {}，载体 {}，其中挂载中的载体 {}\n",
                v.virtual_threads, v.carrier_threads, v.mounted_carriers
            ));
            out.push_str(&format!(
                "- 挂载时长可推导：{}（{}）；pinning 仍钉住 {}；栈内命中 {}\n",
                yes_no(v.durations_are_derivable),
                v.bounds_total,
                v.pinning_still_pinned,
                v.pinning_frame_hits
            ));
            out.push_str(&format!(
                "- tid 重叠能否证明身份：{}（恒 false）；载体 CPU 可归因到虚拟线程：{}\n",
                yes_no(v.tid_overlap_proves_identity),
                yes_no(v.carrier_cpu_is_attributable)
            ));
            out.push_str(&format!("- 说明：{}\n", v.note));
            for item in &v.identity_violations {
                out.push_str(&format!("- 身份违规：{item}\n"));
            }
        }
        "pool" => {
            let p = &report.pools;
            out.push_str("## 线程池\n\n");
            out.push_str(&format!(
                "- 证据置信度上限 {}，可否越界：{}\n",
                p.evidence_ceiling,
                yes_no(p.may_exceed_ceiling)
            ));
            out.push_str(&format!(
                "- 六项池计数全缺：{}（缺 {}）——文本给不出它们，这是事实不是缺陷\n",
                yes_no(p.counters_all_absent),
                p.absent_field_count
            ));
            out.push_str(&format!(
                "- 饱和判定：{}；形态：{}；无界队列 ≠ 拒绝风险：{}\n\n",
                p.saturation_verdict,
                if p.saturation_shapes.is_empty() {
                    "N/A".to_string()
                } else {
                    p.saturation_shapes.join(", ")
                },
                yes_no(p.unbounded_backlog_is_not_rejection_risk)
            ));
            if !p.pools.is_empty() {
                out.push_str("| 池 | 类型 | 线程 | 状态分布 |\n| :--- | :--- | ---: | :--- |\n");
                for row in &p.pools {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} |\n",
                        row.key,
                        row.type_label,
                        row.thread_count,
                        join_pairs(&row.states),
                    ));
                }
            }
        }
        _ => {
            let d = &report.deadlock;
            out.push_str("## 死锁候选\n\n");
            out.push_str(&format!(
                "- 候选环 {} 个，涉及线程 {}；等级 {}；图完备度 {}\n",
                d.cycle_count, d.cycle_thread_count, d.grade, d.graph_completeness
            ));
            out.push_str(&format!(
                "- 与 JVM 自述一致：{}（自述段 {}）；负结论可断言：{}；单次快照天花板 {}\n",
                yes_no(d.agrees_with_jvm_self_report),
                d.jvm_self_report_sections,
                yes_no(d.negative_is_assertable),
                d.single_snapshot_ceiling
            ));
            out.push_str(&format!(
                "- 被排除的边 {}；悬挂边 {}；持有者冲突 {}；线程不可解析 {}；预算合法：{}；被截断：{}\n\n",
                d.excluded_edge_count,
                d.dangling_edge_count,
                d.holder_conflict_count,
                d.unresolvable_thread_count,
                yes_no(d.budget_valid),
                yes_no(d.truncated)
            ));
            if !d.cycles.is_empty() {
                out.push_str("| 等级 | 类型 | 节点 | 跳 | 边 | 自述 |\n| :--- | :--- | ---: | ---: | ---: | :--- |\n");
                for cycle in &d.cycles {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} |\n",
                        cycle.grade,
                        cycle.deadlock_type,
                        cycle.node_count,
                        cycle.hop_count,
                        cycle.edge_count,
                        cycle.self_report,
                    ));
                }
            }
        }
    }
    // L3：计时表故意放在 `match focus` 之外——四个剖面共用同一次折叠结果。拆到各
    // 分支里渲染的话，任一遗漏就直接破「四命令同源」这条硬约束。
    if let Some(rows) = report.lifecycle.threads.as_deref() {
        out.push_str("\n## 线程计时（cpu / elapsed，四剖面同源）\n\n");
        out.push_str(&format!(
            "- 至少有一项计数的线程 {}；本表 {} 行（{}）\n",
            report.lifecycle.threads_with_counters.unwrap_or(0),
            rows.len(),
            if report.lifecycle.threads_are_top_n == Some(true) {
                "按 cpu 降序取前 N，余下未列"
            } else {
                "全量"
            }
        ));
        out.push_str("- 两个值读自 dump 头行，是累计状态量：只用于排序定位，不参与时序对齐\n\n");
        out.push_str(
            "| 线程 | 状态 | cpu_ms | elapsed_ms | 依据 |\n| :--- | :--- | ---: | ---: | :--- |\n",
        );
        for row in rows {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                row.name,
                row.state,
                row.cpu_time_ms
                    .map_or_else(|| "N/A".to_string(), |value| value.to_string()),
                row.elapsed_ms
                    .map_or_else(|| "N/A".to_string(), |value| value.to_string()),
                row.source,
            ));
        }
    }
    // M1：栈观测同样放在 `match focus` 之外——四个剖面必须给出同一张表（理由同上）。
    if let Some(stacks) = report.stacks.as_ref() {
        out.push_str("\n## 栈观测（栈顶分桶 / 组件指纹 / 同栈共现，四剖面同源）\n\n");
        out.push_str(&format!(
            "- 读取范围：线程块 {}（栈帧 {}）；分桶与组件按最后一份快照统计\n",
            stacks.scanned_threads, stacks.scanned_frames
        ));
        out.push_str(&format!(
            "- 栈顶形态：{}\n",
            brief_count_list(&stacks.wait_buckets)
        ));
        out.push_str(&format!(
            "- 组件命中：{}\n",
            brief_count_list(&stacks.components)
        ));
        out.push_str(&format!(
            "- 事务边界帧与远程读写帧同栈的线程 {} 条；命中池命名模式的线程 {} 条\n",
            stacks.co_occurrence_threads, stacks.pool_pattern_hits
        ));
        if !stacks.extra_pool_prefixes.is_empty() {
            out.push_str(&format!(
                "- 补充模式：{}\n",
                stacks.extra_pool_prefixes.join("、")
            ));
        }
        out.push_str(&format!("- {}\n", stacks.note));
        if stacks.observations.is_empty() {
            out.push_str("- 本批栈里没有命中已知模式（未命中不等于不存在）\n");
        } else {
            out.push_str(&format!(
                "- 明细 {} 行（{}）\n\n",
                stacks.observations.len(),
                if stacks.truncated {
                    "按累计 cpu 降序取前 50，余下未列；计数不受截断影响"
                } else {
                    "全量"
                }
            ));
            out.push_str(
                "| 线程 | 栈顶 | 组件 | 事务帧 | 读写帧 | 共现 | 依据 |\n\
                 | :--- | :--- | :--- | ---: | ---: | :--- | :--- |\n",
            );
            for row in &stacks.observations {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} |\n",
                    row.thread,
                    row.wait_bucket,
                    if row.components.is_empty() {
                        "N/A".to_string()
                    } else {
                        row.components.join("/")
                    },
                    row.transactional_frame_idx
                        .map_or_else(|| "N/A".to_string(), |value| value.to_string()),
                    row.remote_io_frame_idx
                        .map_or_else(|| "N/A".to_string(), |value| value.to_string()),
                    if row.co_occurrence {
                        "同栈"
                    } else {
                        "未同栈"
                    },
                    row.basis,
                ));
            }
        }
    }
    push_notes(&mut out, &report.notes);
    out
}

/// 把 `(标签, 条数)` 清单折成一行文本；空清单给 `N/A` 而不是空字符串。
fn brief_count_list(items: &[(String, usize)]) -> String {
    if items.is_empty() {
        return "N/A".to_string();
    }
    items
        .iter()
        .map(|(label, count)| format!("{label} {count}"))
        .collect::<Vec<_>>()
        .join("；")
}

/// 锁报告的人读摘要。
fn lock_brief(focus: &str, report: &LockAnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA 锁分析（剖面：{focus}）\n\n"));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        None,
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "- 来源：{}（快照 {} 份，锁事件 {} 条）\n\n",
        report.source_file, report.snapshot_count, report.event_count,
    ));
    if focus == "contention" {
        let c = &report.contention;
        out.push_str("## 竞争（分口径，不合并）\n\n");
        out.push_str(&format!(
            "- 记录 {} 条；可进统计 {}；无口径 {}；无证据被拒 {}；等待未闭合 {}\n",
            c.records, c.aggregatable, c.uncalibrated, c.rejected_without_evidence, c.open_waits
        ));
        let basis = c
            .snapshot_only_basis
            .as_deref()
            .map_or_else(String::new, |code| {
                format!(
                    "（成因 {code}，快照 {} 份，跨快照间隔 {}，可对齐的等待关系 {} 条）",
                    report.snapshot_count,
                    c.cross_snapshot_interval_ms
                        .map_or_else(|| "取不到".to_string(), |ms| format!("{ms} ms")),
                    c.cross_snapshot_repeat_pairs,
                )
            });
        out.push_str(&format!(
            "- 单次快照口径（本段无任何时长）：{}{}；能否断言持续竞争：{}\n",
            yes_no(c.snapshot_only),
            basis,
            yes_no(c.sustained_is_assertable)
        ));
        out.push_str(&format!(
            "- 可对外发布总时长：{}（口径 {}）\n\n",
            c.publishable_total_ns
                .map_or_else(|| "N/A".to_string(), |ns| format!("{ns} ns")),
            c.publishable_caliber
                .clone()
                .unwrap_or_else(|| "N/A".to_string()),
        ));
        if !c.totals_by_caliber.is_empty() {
            out.push_str("| 口径 | 记录 | 合计 ns | 全为下界 |\n| :--- | ---: | ---: | :--- |\n");
            for row in &c.totals_by_caliber {
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    row.caliber,
                    row.records,
                    row.sum_ns
                        .map_or_else(|| "N/A".to_string(), |v| v.to_string()),
                    yes_no(row.all_are_lower_bounds),
                ));
            }
            out.push('\n');
        }
        if !c.hotspots.is_empty() {
            // 与 `jpa_report::lock` 的 Markdown 表同一列序（双入口对齐纪律）：
            // 形态列必须在竞争条数旁边，否则单快照下会把条件等待读成锁争用。
            out.push_str("| 锁 | 竞争条数 | 等待形态 | 含获取阻塞 | 不同等待者 | 持有者已知 | 参与口径 | 下界 ns |\n");
            out.push_str("| :--- | ---: | :--- | :--- | ---: | :--- | :--- | ---: |\n");
            for row in &c.hotspots {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    row.lock,
                    row.contention_count,
                    brief_count_list(&row.wait_forms),
                    yes_no(row.acquisition_blocking_is_observed),
                    row.distinct_waiters,
                    yes_no(row.owner_is_known),
                    if row.calibers.is_empty() {
                        "N/A".to_string()
                    } else {
                        row.calibers.join("+")
                    },
                    row.lower_bound_ns
                        .map_or_else(|| "N/A".to_string(), |v| v.to_string()),
                ));
            }
            out.push_str(
                "\n_「含获取阻塞」为否：本锁的条数全来自等被唤醒 / 等许可 /\
                 队列性质不明（`AQS_QUEUE_WAIT`），只说明线程挂在哪，不说明锁把谁挡住。_\n",
            );
        }
    } else {
        let g = &report.graph;
        out.push_str("## 锁图投影\n\n");
        out.push_str(&format!(
            "- 边 {} 条（其中持有者已知 {}）；投影覆盖 {}；每边落恰一个视图：{}\n",
            g.edge_count,
            g.resolved_edge_count,
            g.projected_edge_count,
            yes_no(g.covers_every_edge)
        ));
        out.push_str(&format!(
            "- 锁实体 {} 把；只被声明无等待关系的节点 {}；悬挂边 {}\n",
            g.lock_count, g.declared_without_edges, g.dangling_edge_count
        ));
        out.push_str(&format!(
            "- 完备度 {}；等级上限 {}；持有者冲突 {}；线程不可解析 {}\n\n",
            g.graph_completeness,
            g.grade_ceiling,
            g.holder_conflict_count,
            g.unresolvable_thread_count
        ));
        out.push_str(&format!(
            "- 有竞争但持有者未知 {}（只进「待补证据」桶）；持有者已知且被等 {}；持有者自己也在等 {}\n\n",
            g.contended_without_owner, g.contended_with_known_owner, g.holder_is_also_waiting
        ));
        if !g.views.is_empty() {
            out.push_str("| 锁 | 等待者 | 持有者 | 关系数 | 持有者未知 |\n");
            out.push_str("| :--- | :--- | :--- | ---: | :--- |\n");
            for view in &g.views {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    view.lock,
                    dash_if_empty(&view.waiters),
                    dash_if_empty(&view.holders),
                    view.relation_count,
                    yes_no(view.owner_is_unknown),
                ));
            }
        }
    }
    out.push_str("\n## 事件来源分布\n\n");
    for (source, count) in &report.event_sources {
        out.push_str(&format!("- {source} = {count}\n"));
    }
    push_notes(&mut out, &report.notes);
    out
}

/// 调用链报告的人读摘要。
fn trace_brief(focus: &str, report: &TraceAnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# JPA 调用链分析（剖面：{focus}）\n\n"));
    push_brief_head(
        &mut out,
        &report.disclaimers,
        Some(&report.confidence_limit),
        report.partial,
        report.exit_code,
    );
    out.push_str(&format!(
        "- 来源：{}（{} 字节，归出 Span {}，进入领域模型 {}）\n",
        report.source.file,
        report.source.bytes,
        report.source.spans_emitted,
        report.source.domain_spans,
    ));
    out.push_str(&format!(
        "- 标识风格 {}；缺线程名 {}；缺线程号 {}；缺身份因而进不了图 {}\n\n",
        join_pairs(&report.source.id_style_counts),
        report.source.spans_without_thread_name,
        report.source.spans_without_thread_id,
        report.source.spans_without_identity,
    ));
    match focus {
        "tree" => {
            let t = &report.tree;
            out.push_str("## 调用树\n\n");
            out.push_str(&format!(
                "- Span {} 条；根 {}；已连边 {}；悬空父 {}\n",
                t.span_total, t.root_count, t.attached_edges, t.dangling_parent_count
            ));
            out.push_str(&format!(
                "- 补出来的假父 {}；合成虚拟根 {}（两者非 0 即缺陷）；上溯超限 {}；完整性 {}\n",
                t.filled_parent_count, t.synthesized_root_count, t.too_deep_count, t.completeness
            ));
            if !t.orphan_pairs.is_empty() {
                out.push_str("\n### 悬空父逐对\n\n");
                for (span, parent) in &t.orphan_pairs {
                    out.push_str(&format!("- `{span}` → `{parent}`\n"));
                }
            }
            let a = &report.async_context;
            out.push_str("\n## 异步上下文\n\n");
            out.push_str(&format!(
                "- 带异步标记 {}；可上溯到根 {}；父确实缺失 {}；复用 worker {}；异步链 {} 条\n",
                a.async_span_count,
                a.traceable_to_root,
                a.broken_chain,
                a.reuse_worker_count,
                a.link_count
            ));
            out.push_str(&format!(
                "- 跨请求错误归属 {} 条（期望为空）；归属上限 {}；队列等待可算 {}\n",
                a.misattributed.len(),
                a.attribution_ceiling,
                a.queue_wait_computable
            ));
            let l = &report.logical_call;
            out.push_str("\n## 逻辑调用关系\n\n");
            out.push_str(&format!(
                "- 关系 {} 条；由重叠生成 {}（恒 0）；透传重叠对 {}；跨 traceId 被拒 {}\n",
                l.relation_count,
                l.overlap_derived_relations,
                l.overlap_pairs,
                l.rejected_cross_trace
            ));
        }
        "critical-path" => {
            let p = &report.critical_path;
            out.push_str("## 关键路径\n\n");
            out.push_str(&format!(
                "- 路径 {} 条；有并行分支的 trace {}；异步交接边 {}\n",
                p.path_count, p.branching_traces, p.async_hops
            ));
            out.push_str(&format!(
                "- 重叠对 {}（跨 trace {} / 同 trace {}）；**由重叠生成的边 {}（恒 0）**\n",
                p.overlap_pairs, p.cross_trace_overlap, p.same_trace_overlap, p.edges_from_overlap
            ));
            out.push_str(&format!(
                "- 钟域不可比跳过 {}；缺结束时间跳过 {}；实际检视 {}；预算合法：{}；被截断：{}\n",
                p.incomparable_skipped,
                p.untimeable_skipped,
                p.examined_pairs,
                yes_no(p.budget_is_valid),
                yes_no(p.is_truncated)
            ));
            if !p.paths.is_empty() {
                out.push_str("\n### 路径\n\n");
                for line in &p.paths {
                    out.push_str(&format!("- {line}\n"));
                }
            }
        }
        _ => {
            let k = &report.jvm_link;
            out.push_str("## 五维证据关联\n\n");
            out.push_str("| 维度 | 已观测 | 推断 | 未关联 |\n| :--- | ---: | ---: | ---: |\n");
            for (dimension, observed, inferred, unlinked) in &k.buckets {
                out.push_str(&format!(
                    "| {dimension} | {observed} | {inferred} | {unlinked} |\n"
                ));
            }
            out.push_str(&format!(
                "\n- 关联行 {}；本次提供的证据臂：{}\n",
                k.rows,
                dash_if_empty(&k.arms_that_were_supplied),
            ));
            out.push_str(&format!(
                "- 把没关联上读成不存在：{}（恒 0）；主张因果：{}（恒 0）；unlinked 保持：{}\n",
                k.asserted_absent,
                k.causal_claims,
                yes_no(k.unlinked_is_retained)
            ));
            for line in &k.summary_lines {
                out.push_str(&format!("- {line}\n"));
            }
        }
    }
    push_notes(&mut out, &report.notes);
    out
}

fn push_notes(out: &mut String, notes: &[String]) {
    out.push_str("\n## 口径注意事项\n\n");
    if notes.is_empty() {
        out.push_str("_（无）_\n");
    }
    for note in notes {
        out.push_str(&format!("- {note}\n"));
    }
}

fn join_pairs(pairs: &[(String, usize)]) -> String {
    if pairs.is_empty() {
        return "—".to_string();
    }
    pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn dash_if_empty(items: &[String]) -> String {
    if items.is_empty() {
        "—".to_string()
    } else {
        items.join(", ")
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}

fn opt_text(value: Option<&str>) -> String {
    value.unwrap_or("N/A").to_string()
}

/// 内存报告的人读摘要（判定与数字与 `--json` 同一份 `MemoryAnalysisReport`）。
fn memory_brief(report: &jpa_application::MemoryAnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "输入：{}（节点 {} / 边 {} / 根 {}，策略 {}）\n",
        report.file,
        report.graph.node_count,
        report.graph.edge_count,
        report.graph.root_count,
        report.graph.policy,
    ));
    out.push_str(&format!(
        "支配树：可达 {} / 不可达 {} / 悬挂边 {}；retained（含数组） = {} 字节\n",
        report.dominator.reachable_nodes,
        report.dominator.unreachable_nodes,
        report.dominator.dangling_edges,
        report.dominator.super_root_retained,
    ));
    if report.top_classes.is_empty() {
        out.push_str("类直方图：（无数据）\n");
    } else {
        out.push_str(
            "类直方图 Top-N（retained 降序；by-idom = 按直接支配者归因、可对账那一列）：\n",
        );
        for (i, e) in report.top_classes.iter().take(10).enumerate() {
            out.push_str(&format!(
                "  {}. {} (class#{}) instances={} shallow={} retained={} by-idom={}\n",
                i + 1,
                // 类名解析不出来就明写，不让用户把 class#0 读成某个具体的类
                e.class_name.as_deref().unwrap_or("(类名未解析)"),
                e.class_idx,
                e.instance_count,
                e.shallow_sum,
                e.retained_sum,
                e.retained_by_idom,
            ));
        }
    }
    // 浅堆榜紧随其后：与 Markdown 同一顺序（本函数头部既有的双入口对齐纪律）。
    // 拿它跟 retained 榜对读才能看出「个数刺眼、单个很小」的小对象风暴。
    if report.top_classes_by_shallow.is_empty() {
        out.push_str("类浅堆 Top-N：（无数据）\n");
    } else {
        out.push_str(
            "类浅堆 Top-N（shallow 降序；同一批桶换排序键，小对象在 retained 榜上不出头）：\n",
        );
        for (i, e) in report.top_classes_by_shallow.iter().take(10).enumerate() {
            out.push_str(&format!(
                "  {}. {} (class#{}) instances={} shallow={} by-idom={}\n",
                i + 1,
                e.class_name.as_deref().unwrap_or("(类名未解析)"),
                e.class_idx,
                e.instance_count,
                e.shallow_sum,
                e.retained_by_idom,
            ));
        }
    }
    out.push_str(&format!(
        "大集合候选：{} 条（shallow 近似，不等于集合元素数）\n",
        report.big_collections.len()
    ));
    // 咨询段排在候选段之前，与 `jpa-report` 的 Markdown 同一顺序。
    // 条数拆成「内置 / 补充」两个口径：只给一个总数，读者分不清本轮到底有没有补表。
    let from_user = report
        .singleton_observations
        .iter()
        .filter(|o| o.source != jpa_application::RuleSource::Builtin)
        .count();
    out.push_str(&format!(
        "单例观察：{} 条（其中调用方规则命中 {} 条；补充规则 {} 条已参与对照，覆盖面与内置表清单见 caveats）\n",
        report.singleton_observations.len(),
        from_user,
        report.singleton_rules_extra.len(),
    ));
    if report.leak_candidates.is_empty() {
        out.push_str("泄漏候选：未触发任何启发式（只出候选，不下结论）\n");
    } else {
        out.push_str(&format!(
            "泄漏候选（{} 条，只出候选不下结论）：\n",
            report.leak_candidates.len()
        ));
        for (i, c) in report.leak_candidates.iter().enumerate() {
            out.push_str(&format!(
                "  {}. [{} / {}] obj={} retained={}\n     依据：{}\n     反证：{}\n",
                i + 1,
                c.heuristic,
                c.confidence,
                c.obj_id,
                c.retained_bytes,
                c.reason,
                c.disproof,
            ));
            if let Some(path) = &c.path {
                out.push_str(&format!("     引用路径：{}\n", memory_path_line(path)));
            }
        }
    }
    if report.exit_code != jpa_kernel::ExitCode::Success {
        out.push_str(&format!(
            "退出码：{}（{}）\n",
            report.exit_code.as_i32(),
            report.exit_code.label(),
        ));
    }
    out.push_str("注：堆快照是静态视图，不证明历史分配与泄漏时间序列；完整口径见 caveats（--json 或 jpa report memory）。\n");
    out
}

/// 引用路径单行渲染（与 `jpa-report` 的 Markdown 同源字段，人读摘要用紧凑形态）。
fn memory_path_line(path: &jpa_application::ReferencePathSummary) -> String {
    if path.unreachable || path.hops.is_empty() {
        return format!("不可达（obj_id = {}）", path.target_obj_id);
    }
    let mut chain = path.hops[0].from_label.clone();
    for hop in &path.hops {
        chain.push_str(" → ");
        chain.push_str(&hop.to_label);
    }
    if path.alternate_shortest > 0 {
        chain.push_str(&format!(
            "（{} 跳，最短不唯一: {} 备选）",
            path.length, path.alternate_shortest
        ));
    } else {
        chain.push_str(&format!("（{} 跳）", path.length));
    }
    chain
}

/// GC 报告的人读摘要。
fn gc_brief(report: &jpa_application::GcAnalysisReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "事件：{}（过滤前 {}）；窗口：[{}, {}]；实测跨度：{}ms\n",
        report.analyzed_events,
        report.input_events,
        report
            .window_start_ms
            .map_or("N/A".to_string(), |v| v.to_string()),
        report
            .window_end_ms
            .map_or("N/A".to_string(), |v| v.to_string()),
        report
            .observed_span_ms()
            .map_or("N/A".to_string(), |v| v.to_string()),
    ));
    if report.arms.is_empty() {
        out.push_str("分臂：（无 GC 事件 / 全部落在窗外）\n");
    } else {
        out.push_str("分臂指标（family 内自洽，跨 family 不合并）：\n");
        for a in &report.arms {
            out.push_str(&format!(
                "  {}：events={} gc={} pauses={} alloc={}/s overhead={} stw={:.3}ms avg={}ms max={}ms reclaim={}\n",
                a.family,
                a.event_count,
                a.gc_cycles,
                a.stw_events,
                fmt_bps(a.allocation_rate_bps),
                fmt_ratio(a.overhead),
                a.stw_total_ms,
                a.avg_pause_ms
                    .map_or("N/A".to_string(), |v| format!("{v:.3}")),
                a.max_pause_ms
                    .map_or("N/A".to_string(), |v| format!("{v:.3}")),
                fmt_ratio(a.avg_reclaim_ratio.map(|v| v * 100.0)),
            ));
        }
    }
    if report.exit_code != jpa_kernel::ExitCode::Success {
        out.push_str(&format!(
            "退出码：{}（{}）\n",
            report.exit_code.as_i32(),
            report.exit_code.label(),
        ));
    }
    out.push_str(
        "注：不做因果断言；完整口径与 DISCLAIMER 见 caveats（--json 或 jpa report gc）。\n",
    );
    out
}

fn fmt_bps(v: Option<f64>) -> String {
    v.map_or_else(|| "N/A".to_string(), |x| format!("{x:.0}B"))
}

fn fmt_ratio(v: Option<f64>) -> String {
    v.map_or_else(|| "N/A".to_string(), |x| format!("{x:.1}%"))
}

/// UUID 形态的数据集 ID 解析。不像 `data inspect` 那样接受路径：分析对象必须是已入库的
/// 数据集，而「先试 UUID 再当文件」会把一个 UUID 拼错变成一条更难读的 ENOENT。
fn dataset_id_of(text: &str, operation: &str) -> Result<DatasetId, JpaError> {
    DatasetId::parse(text).map_err(|err| err.with_operation(operation.to_string()))
}

/// 体检结果的可序列化投影（字段逐个列，不把 `InspectReport` 直接当输出契约：
/// 内部结构改了会默认改到 CLI 的输出格式，而 §23 要求这个格式对用户稳定）。
#[derive(serde::Serialize)]
struct InspectDto {
    path: String,
    exists: bool,
    readable: bool,
    size_bytes: u64,
    mode: String,
    sha256: Option<String>,
    head_hex: String,
    magic: Option<String>,
    magic_offset: Option<u64>,
    magic_at_zero: bool,
    extension_formats: Vec<String>,
    extension_agrees: Option<bool>,
    format: Option<String>,
    parser_id: Option<String>,
    parser_version: Option<String>,
    format_version: Option<String>,
    /// Full / Compatible / Experimental / Unsupported
    version_support: String,
    confidence: String,
    /// 文件头声明的采集时刻（epoch 毫秒）；格式内无可靠来源时缺省
    #[serde(skip_serializing_if = "Option::is_none")]
    header_timestamp_ms: Option<u64>,
    /// 同一时刻的 ISO-8601 UTC 渲染（与 ms 双列，方便人读也方便脚本）
    #[serde(skip_serializing_if = "Option::is_none")]
    header_timestamp_iso: Option<String>,
    /// 同一时刻的本机时区渲染（痛点 1 要的是「UTC 与本地双列」）；本机无时区数据时
    /// 整个缺省，绝不拿写死的 +08:00 充数
    #[serde(skip_serializing_if = "Option::is_none")]
    header_timestamp_local_iso: Option<String>,
    capabilities: BTreeMap<String, bool>,
    validation_ok: bool,
    estimated_records: Option<u64>,
    issues: Vec<IssueDto>,
    ready: bool,
    suggested_dataset_type: String,
    traceability: TraceabilityDto,
    notes: Vec<String>,
}

#[derive(serde::Serialize)]
struct IssueDto {
    severity: String,
    code: String,
    message: String,
}

#[derive(serde::Serialize)]
struct TraceabilityDto {
    carrier: String,
    byte_range: bool,
    line_number: bool,
    immutable_source: bool,
}

#[derive(serde::Serialize)]
struct ReceiptDto {
    dataset_id: String,
    dataset_version: u64,
    dataset_state: String,
    source_id: String,
    parse_session_id: String,
    asset_id: String,
    fingerprint: String,
    /// 落库指纹与落库前算出的是否同一个（不是则追溯链断在第一环）
    fingerprint_verified: bool,
    deduplicated: bool,
    size_bytes: u64,
    format: String,
    parser_id: String,
    parser_version: String,
    records_parsed: u64,
    rows_written: u64,
    rows_located: u64,
    rows_unlocated: u64,
    issues: u64,
    image_available: bool,
    partial: bool,
    gap: String,
}

#[derive(serde::Serialize)]
struct DatasetDto {
    dataset_id: String,
    workspace_id: String,
    dataset_type: String,
    state: String,
    dataset_version: u64,
    record_count: u64,
    size_bytes: u64,
    quality: String,
    schema_version: i64,
    source_count: usize,
    has_manifest: bool,
    has_gap: bool,
    failed_records: u64,
    sessions: Vec<SessionDto>,
    conclusions: Vec<String>,
}

#[derive(serde::Serialize)]
struct SessionDto {
    session_id: String,
    parser_id: String,
    parser_version: String,
    status: String,
    processed_bytes: u64,
    records_total: u64,
    records_failed: u64,
    confidence_limit: Option<String>,
}

fn inspect_dto(report: &InspectReport) -> InspectDto {
    InspectDto {
        path: report.probe.path.display().to_string(),
        exists: report.probe.exists,
        readable: report.probe.readable,
        size_bytes: report.probe.size_bytes,
        mode: report.probe.mode.clone(),
        sha256: report.probe.fingerprint.clone(),
        head_hex: report.probe.head_hex.clone(),
        magic: report.probe.magic_label.map(str::to_string),
        magic_offset: report.probe.magic_offset,
        magic_at_zero: report.probe.magic_at_zero(),
        extension_formats: report
            .probe
            .extension_formats
            .iter()
            .map(|format| format.label().to_string())
            .collect(),
        extension_agrees: report.probe.extension_agrees,
        format: report.format.map(|format| format.label().to_string()),
        parser_id: report.parser_id.clone(),
        parser_version: report.parser_version.clone(),
        format_version: report.format_version.clone(),
        version_support: report.version_support.label().to_string(),
        confidence: report.confidence.to_string(),
        header_timestamp_ms: report.header_timestamp_ms,
        header_timestamp_iso: report.header_timestamp_ms.map(|ms| {
            jpa_application::telemetry::iso8601_utc(Some(i64::try_from(ms).unwrap_or(i64::MAX)))
        }),
        header_timestamp_local_iso: report.header_timestamp_ms.and_then(|ms| {
            i64::try_from(ms)
                .ok()
                .and_then(jpa_application::telemetry::iso8601_local)
        }),
        capabilities: BTreeMap::from([
            ("streaming".to_string(), report.capabilities.streaming),
            ("incremental".to_string(), report.capabilities.incremental),
            (
                "random_access".to_string(),
                report.capabilities.random_access,
            ),
            ("parallel".to_string(), report.capabilities.parallel),
            ("resumable".to_string(), report.capabilities.resumable),
            (
                "partial_result".to_string(),
                report.capabilities.partial_result,
            ),
            (
                "requires_index".to_string(),
                report.capabilities.requires_index,
            ),
        ]),
        validation_ok: report.validation_ok,
        estimated_records: report.estimated_records,
        issues: report
            .issues
            .iter()
            .map(|issue| IssueDto {
                severity: format!("{:?}", issue.severity),
                code: issue.code.clone(),
                message: issue.message.clone(),
            })
            .collect(),
        ready: report.ready,
        suggested_dataset_type: report.suggested_dataset_type.label().to_string(),
        traceability: TraceabilityDto {
            carrier: report.traceability.carrier.to_string(),
            byte_range: report.traceability.byte_range,
            line_number: report.traceability.line_number,
            immutable_source: report.traceability.immutable_source,
        },
        notes: report.probe.notes.clone(),
    }
}

fn receipt_dto(receipt: &jpa_application::ImportReceipt) -> ReceiptDto {
    let outcome = &receipt.outcome;
    ReceiptDto {
        dataset_id: outcome.dataset_id.to_string(),
        dataset_version: receipt.dataset_version,
        dataset_state: outcome.state.label().to_string(),
        source_id: outcome.source_id.to_string(),
        parse_session_id: outcome.parse_session_id.clone(),
        asset_id: outcome.asset_id.clone(),
        fingerprint: outcome.fingerprint.clone(),
        fingerprint_verified: receipt.fingerprint_matches_probe(),
        deduplicated: outcome.deduplicated,
        size_bytes: outcome.size_bytes,
        format: outcome.format.label().to_string(),
        parser_id: outcome.parser_id.clone(),
        parser_version: outcome.parser_version.clone(),
        records_parsed: outcome.summary.records,
        rows_written: receipt.rows_written(),
        rows_located: outcome.summary.located,
        rows_unlocated: outcome.summary.unlocated,
        issues: outcome.summary.issues,
        image_available: outcome.image_available,
        partial: receipt.is_partial(),
        gap: receipt.gap_summary(),
    }
}

fn dataset_dto(report: &DatasetReport) -> DatasetDto {
    DatasetDto {
        dataset_id: report.dataset_id.to_string(),
        workspace_id: report.workspace_id.to_string(),
        dataset_type: report.dataset_type.label().to_string(),
        state: report.state_label.to_string(),
        dataset_version: report.dataset_version,
        record_count: report.record_count,
        size_bytes: report.size_bytes,
        quality: report.quality_label.to_string(),
        schema_version: report.schema_version,
        source_count: report.source_count,
        has_manifest: report.has_manifest,
        has_gap: report.has_gap,
        failed_records: report.failed_records,
        sessions: report
            .sessions
            .iter()
            .map(|session| SessionDto {
                session_id: session.session_id.clone(),
                parser_id: session.parser_id.clone(),
                parser_version: session.parser_version.clone(),
                status: session.status_label.to_string(),
                processed_bytes: session.processed_bytes,
                records_total: session.records_total,
                records_failed: session.records_failed,
                confidence_limit: session.confidence_limit.clone(),
            })
            .collect(),
        conclusions: report.conclusions.clone(),
    }
}

/// 体检的人读渲染：结论行排最后，保证 `| tail -1` 拿到的就是可用性与下一步。
fn render_inspect(report: &InspectReport) -> String {
    let dto = inspect_dto(report);
    let mut lines = vec![
        format!("文件：{}", dto.path),
        format!(
            "完整性：{} B，权限 {}，{}",
            dto.size_bytes,
            dto.mode,
            dto.sha256.as_deref().unwrap_or("SHA-256 未能计算")
        ),
        format!(
            "魔数：{}",
            match (dto.magic.as_deref(), dto.magic_offset) {
                (Some(label), Some(0)) => format!("{label}@0"),
                (Some(label), Some(offset)) => format!("{label}@{offset}（不在偏移 0）"),
                _ => "无已知魔数".to_string(),
            }
        ),
        format!(
            "识别：{}（置信度 {}，解析器 {} {}）",
            dto.format.as_deref().unwrap_or("未判定"),
            dto.confidence,
            dto.parser_id.as_deref().unwrap_or("-"),
            dto.parser_version.as_deref().unwrap_or("-")
        ),
        format!(
            "版本档位：{}，数据集类型：{}",
            dto.version_support, dto.suggested_dataset_type
        ),
        match (&dto.header_timestamp_iso, dto.header_timestamp_ms) {
            (Some(iso), Some(ms)) => match &dto.header_timestamp_local_iso {
                Some(local) => format!("采集时刻：{iso}｜本地 {local}（文件头 epoch ms {ms}）"),
                None => format!(
                    "采集时刻：{iso}（本机无时区数据，不出本地列；文件头 epoch ms {ms}）"
                ),
            },
            _ => "采集时刻：未在文件内声明（不以 mtime 顶替）".to_string(),
        },
        format!(
            "能力：{}",
            dto.capabilities
                .iter()
                .filter(|(_, held)| **held)
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join("/")
        ),
        format!(
            "追溯：载体 {}，byte range {}，行号 {}，入库只读 {}",
            dto.traceability.carrier,
            yn(dto.traceability.byte_range),
            yn(dto.traceability.line_number),
            yn(dto.traceability.immutable_source)
        ),
        // L5（痛点 17）：不一致那一行要把「以什么为准 + 要不要改名」说完，
        // 只写「不一致」半句等于让用户自己猜下一步。
        match dto.extension_agrees {
            Some(true) => format!(
                "扩展名：{}（与内容一致）",
                if dto.extension_formats.is_empty() {
                    "无".to_string()
                } else {
                    dto.extension_formats.join("/")
                }
            ),
            Some(false) => format!(
                "扩展名：{}（与内容不一致：识别以内容为准，本次判定与导入不受影响；若下游工具按扩展名路由（如归档为 `*.hprof`），建议改名后重新体检）",
                if dto.extension_formats.is_empty() {
                    "未登记（无解析器认领该后缀）".to_string()
                } else {
                    dto.extension_formats.join("/")
                }
            ),
            None => "扩展名：未参与判定（§6.1 第 6 级线索只在内容证据不足时补足）".to_string(),
        },
        format!(
            "校验：{}，预估记录数 {}",
            yn(dto.validation_ok),
            dto.estimated_records
                .map(|count| count.to_string())
                .unwrap_or_else(|| "未知".to_string())
        ),
    ];
    // L5（痛点 17）：识别/校验侧的结论性问题（含 EXTENSION_MISMATCH）逐条列出，
    // 排在「结论」之前：`| tail -1` 仍拿到可用性那一行（本函数的既有纪律）。
    for issue in &dto.issues {
        lines.push(format!("  [{}] {}", issue.severity, issue.message));
    }
    for note in &dto.notes {
        lines.push(format!("  备注：{note}"));
    }
    lines.push(format!(
        "结论：{}",
        if dto.ready {
            "可直接导入"
        } else {
            "不可导入"
        }
    ));
    lines.join("\n")
}

fn render_receipt(receipt: &jpa_application::ImportReceipt) -> String {
    let outcome = &receipt.outcome;
    let mut lines = vec![
        format!(
            "已导入 {}（{}）",
            outcome.format.label(),
            receipt.inspect.probe.path.display()
        ),
        format!(
            "数据集：{} 第 {} 版，状态 {}",
            outcome.dataset_id,
            receipt.dataset_version,
            outcome.state.label()
        ),
        format!("资产：{}，源：{}", outcome.asset_id, outcome.source_id),
        format!("指纹：{}", outcome.fingerprint),
        format!(
            "记录：解析 {} 条 → 落库 {} 行（可定位 {}，未定位 {}，issue {}）",
            outcome.summary.records,
            receipt.rows_written(),
            outcome.summary.located,
            outcome.summary.unlocated,
            outcome.summary.issues
        ),
    ];
    if outcome.deduplicated {
        lines.push("去重：内容指纹已存在，复用既有副本".to_string());
    }
    if receipt.is_partial() {
        lines.push(format!("缺口：{}", receipt.gap_summary()));
    }
    lines.join("\n")
}

fn render_dataset(report: &DatasetReport) -> String {
    let mut lines = vec![
        format!(
            "数据集：{}（{}，状态 {}，第 {} 版）",
            report.dataset_id,
            report.dataset_type.label(),
            report.state_label,
            report.dataset_version
        ),
        format!(
            "内容：{} 条记录，{} B，质量 {}，源 {} 个，清单 {}",
            report.record_count,
            report.size_bytes,
            report.quality_label,
            report.source_count,
            yn(report.has_manifest)
        ),
        format!(
            "工作区：{}，schema v{}",
            report.workspace_id, report.schema_version
        ),
    ];
    for session in &report.sessions {
        lines.push(format!(
            "  会话 {} [{}] {} {}：{} 条 / 失败 {} 条 / {} B",
            session.session_id,
            session.status_label,
            session.parser_id,
            session.parser_version,
            session.records_total,
            session.records_failed,
            session.processed_bytes
        ));
    }
    for conclusion in &report.conclusions {
        lines.push(format!("  结论：{conclusion}"));
    }
    lines.join("\n")
}

/// 布尔项的人读渲染（输出里出现 true/false 会让用户以为是原始数据而不是结论）。
fn yn(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}

fn render_doctor(report: &DoctorReport, verbose: bool) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "JPA {} (schema v{}, rustc {})",
        report.version.version, report.version.schema_version, report.version.rustc
    ));
    for check in &report.checks {
        lines.push(format!(
            "  [{:>12}] {:<16} {}",
            check.status.label(),
            check.name,
            check.detail
        ));
    }
    lines.push(format!("配置装载层：{}", report.layers.join(" | ")));
    lines.push(format!(
        "汇总：pass={} warn={} fail={} -> 退出码 {}",
        report.passed,
        report.warned,
        report.failed,
        report.exit_code().as_i32()
    ));
    // L6（痛点 19）：把退出码含义搬到用户看得见的地方。rc=17 不是失败这件事
    // 写在规范里没人翻，写在本轮输出末尾才会被读到。
    lines.push(exit_code_table(report, verbose));
    lines.join("\n")
}

/// 退出码速查表（零新数据源：遍历 [`ExitCode::ALL`] 的既有码值 / 标签 / guidance）。
///
/// 缺省只列本次调用实际用到的码值 + 最常见三档（0 / 2 / 17），`--verbose` 全量 19 档：
/// 自检输出本身已经很长，把 19 行压到 4 行才能让人读到重点。
fn exit_code_table(report: &DoctorReport, verbose: bool) -> String {
    let mut rows: Vec<ExitCode> = if verbose {
        ExitCode::ALL.to_vec()
    } else {
        [
            ExitCode::Success,
            ExitCode::UsageError,
            ExitCode::PartialSuccess,
            report.exit_code(),
        ]
        .to_vec()
    };
    rows.sort_by_key(|code| code.as_i32());
    rows.dedup();
    let mut lines = vec!["退出码速查表（JPA-06-002 §23.1）：".to_string()];
    for code in rows {
        lines.push(format!(
            "  {:>2} {:<22} {}",
            code.as_i32(),
            code.label(),
            code.guidance()
        ));
    }
    if !verbose {
        lines.push(
            "  （其余码值见 `jpa doctor --verbose` 或 docs/JPA-06-002 §23.1；口径问答见 \
             docs/reports/离线分析口径 FAQ.md）"
                .to_string(),
        );
    }
    lines.join("\n")
}
