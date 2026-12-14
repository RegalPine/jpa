//! Skill 面的 19 能力注册表（JPA-06-003 §12.5、JPA-09-005 WP-P9-007，Stage 6）。
//!
//! # 为什么是 19 个，且为什么这 19 个
//!
//! 能力 → §9.2 权限的映射冻结在 POC-16 的 [`CAPABILITY_REQUIRED_PERMISSIONS`]
//! （`poc/poc-16-cli-skill/src/security.rs:29`，10 份冻结 manifest 引用的全部能力），
//! 并由 `const _: () = assert!(len() == 19)` 钉住条数。本模块的
//! [`SKILL_CAPABILITIES`] 是它在产品侧的对应物：**逐条同 ID、同权限**。两份表如果
//! 漂开，冻结集就失去意义，所以 [`table_matches_the_frozen_poc_16_mapping`] 直接读
//! POC-16 源码里的字面量做对账，而不是各写一份断言常量。
//!
//! # 真出口（零 mock）
//!
//! 每个能力的 `execute` 都转发到 `jpa-application` 既有 service 的公开方法
//! （`GcService`/`CpuService`/`MemoryService`/`ThreadService`/`LockService`/
//! `TraceService`/`MonitorService`/`DiagnosisService` + `report::*` 十域渲染器）。
//! 本模块不做任何数据加工，也**不新建第二套判定**：判定住在哪一层就调哪一层
//! （C4/**D-308**）。四个「读原始文件」的域（memory/thread/lock/trace）需要
//! `dataset_id → 来源路径` 这座桥，桥本身是应用侧出口
//! [`jpa_application::ImportService::dataset_source_uris`]——`data_source.source_uri`
//! 是唯一真相，本层不另存路径表。
//!
//! # 证据由平台签发（§6.5 末句）
//!
//! 能力产出的 `evidence_refs` 一律为空：Evidence ID 只能由平台在签发时给出，
//! 能力侧自报 ID 等于让被检者发体检报告。签发住在 [`crate::runtime`]——它按本次
//! 调用的数据集/来源/JVM 锚点先记账，再把 `attested_ids()` 交给路由器做校验。
//!
//! [`CAPABILITY_REQUIRED_PERMISSIONS`]: ../../../../poc/poc-16-cli-skill/src/security.rs

use std::collections::BTreeMap;
use std::sync::Arc;

use jpa_contracts::tool::{
    AuditPolicy, CapabilityInput, CapabilityOutput, ExecutionDirective, ResultStatus,
    TimeoutPolicy, ToolDescriptor, ToolError, ToolErrorCode,
};
use jpa_domain::agent::ResourceBudget;

use crate::tools::{Capability, CapabilityRegistry, ExecutionContext, RegistrationError};

/// 能力契约版本（19 条同版本；`data.inspect` 沿用 `tools.rs` 的同一常量）。
pub const CAPABILITY_CONTRACT_VERSION: &str = "1.0.0";

/// 注册用的最低产品版本。
///
/// 刻意不是产品版本：Skill 契约的 `compatibility.product.min_version` 说的是
/// 「这份 Skill 要多大的产品才完整」，而能力注册表的启用线是「这条能力从哪个
/// 产品版本起存在」。把两者合成一个数，会让注册表整表绑在当前发布号上（本轮
/// bump 0.5.0 → 2.0.0 就正好会踩到），端到端用例就只能靠改常量变绿——那是把
/// 测试写在实现里。
pub const MIN_PRODUCT_VERSION: &str = "1.0.0";

/// 一条能力的注册规格。
#[derive(Debug, Clone, Copy)]
pub struct CapabilitySpec {
    /// Capability ID（与 POC-16 冻结表逐字相同）
    pub id: &'static str,
    /// §9.2 所需权限（单点词表在 `jpa_agent_skill::validator`，**D-319**）
    pub permission: &'static str,
    /// 风险标签（L0~L4，词表单点在 `jpa_agent_skill::manifest::RISK_LABELS`）
    pub risk: &'static str,
    /// 是否需要在线采集（闸门判据第 7 条）
    pub online: bool,
    /// 契约描述
    pub description: &'static str,
    /// 前置条件（§6.1 第 5 项）
    pub preconditions: &'static [&'static str],
    /// 声明的入参名（= `input_schema.properties` 键集，未声明即拒）
    pub parameters: &'static [&'static str],
    /// 默认超时秒数
    pub timeout_seconds: u64,
}

/// Skill 面 19 能力表（顺序 = POC-16 冻结表顺序，便于逐行对账）。
pub const SKILL_CAPABILITIES: [CapabilitySpec; 19] = [
    CapabilitySpec {
        id: "environment.inspect",
        permission: "jvm.read",
        risk: "L0",
        online: false,
        description: "按主机/部署/应用三维生成环境指纹（根因可比性的前置）",
        preconditions: &["环境实体已登记（可缺维，缺维如实投影为 None）"],
        parameters: &["host", "deployment", "application"],
        timeout_seconds: 10,
    },
    CapabilitySpec {
        id: "jvm.inspect",
        permission: "jvm.read",
        risk: "L1",
        online: true,
        description: "枚举本机 JVM 候选并定位指定 PID（多路发现口径分歧如实列出）",
        preconditions: &["运行在有进程可见性的本机环境"],
        parameters: &["pid"],
        timeout_seconds: 30,
    },
    CapabilitySpec {
        id: "jvm.compatibility",
        permission: "jvm.read",
        risk: "L1",
        online: true,
        description: "对指定 PID 生成 JVM 能力档案（jcmd/Attach/JFR 可用性）",
        preconditions: &["目标 PID 为正整数"],
        parameters: &["pid"],
        timeout_seconds: 30,
    },
    CapabilitySpec {
        id: "profile.inspect",
        permission: "dataset.read",
        risk: "L0",
        online: false,
        description: "体检 Profile 数据集的可读性、规模与采样质量档位",
        preconditions: &["数据集已登记"],
        parameters: &[],
        timeout_seconds: 10,
    },
    CapabilitySpec {
        id: "profile.cpu",
        permission: "profile.analyze",
        risk: "L1",
        online: false,
        description: "CPU Profile 热点归因（自根/总时间双口径 + 火焰图数据）",
        preconditions: &["数据集含采样事件"],
        parameters: &["top", "profile_type"],
        timeout_seconds: 120,
    },
    CapabilitySpec {
        id: "profile.compare",
        permission: "profile.analyze",
        risk: "L1",
        online: false,
        description: "同 Profile 的时间窗差分（回归/改善候选按权重差列出）",
        preconditions: &["数据集含采样事件"],
        parameters: &["top"],
        timeout_seconds: 120,
    },
    CapabilitySpec {
        id: "analysis.memory",
        permission: "dump.read",
        risk: "L1",
        online: false,
        description: "Heap Dump 支配树与大对象分析（可达性策略按Dump内记的档位）",
        preconditions: &["数据集登记了 HPROF 原始文件"],
        parameters: &["top"],
        timeout_seconds: 300,
    },
    CapabilitySpec {
        id: "analysis.gc",
        permission: "metrics.read",
        risk: "L1",
        online: false,
        description: "GC 频率/暂停/吞吐/堆趋势（分收集器臂，口径 caveat 随产物透传）",
        preconditions: &["数据集登记了 GC Log 原始文件"],
        parameters: &["collector"],
        timeout_seconds: 120,
    },
    CapabilitySpec {
        id: "diagnostic.thread",
        permission: "metrics.read",
        risk: "L1",
        online: false,
        description: "线程 dump 的四段产品视图（状态统计含非 Java 线程单列）",
        preconditions: &["数据集登记了 thread dump 原始文件"],
        parameters: &[],
        timeout_seconds: 120,
    },
    CapabilitySpec {
        id: "diagnostic.lock",
        permission: "metrics.read",
        risk: "L1",
        online: false,
        description: "锁竞争与锁图（持有者未知与环形等待只按 admissible 边判定）",
        preconditions: &["数据集登记了 thread dump 原始文件"],
        parameters: &["top"],
        timeout_seconds: 120,
    },
    CapabilitySpec {
        id: "analysis.trace",
        permission: "dataset.read",
        risk: "L1",
        online: false,
        description: "OTLP 调用链五件视图（自采属性与 ID 口径分歧如实列出）",
        preconditions: &["数据集登记了 OTLP 原始文件"],
        parameters: &["focus"],
        timeout_seconds: 180,
    },
    CapabilitySpec {
        id: "report.generate",
        permission: "report.create",
        risk: "L0",
        online: false,
        description: "按数据集类型渲染既有分析产物的报告（JSON/Markdown 双格式）",
        preconditions: &["该数据集的类型有对应报告渲染器"],
        parameters: &["format"],
        timeout_seconds: 60,
    },
    CapabilitySpec {
        id: "report.export",
        permission: "report.export",
        risk: "L1",
        online: false,
        description: "把渲染后的报告落到工作区导出目录并给出 sha256 指纹",
        preconditions: &["报告可生成"],
        parameters: &["format"],
        timeout_seconds: 60,
    },
    CapabilitySpec {
        id: "analysis.exception",
        permission: "dataset.read",
        risk: "L1",
        online: false,
        description: "跑一次异常检测（八域，未接线的信号槽如实计入 unwired）",
        preconditions: &["数据集可读数且窗口被其跨度覆盖"],
        parameters: &[
            "window_start_ms",
            "window_end_ms",
            "target_type",
            "target_id",
            "comparability",
            "incomparable_because",
            "impact_share",
            "freshness_budget_ms",
            "dataset_id_b",
        ],
        timeout_seconds: 180,
    },
    CapabilitySpec {
        id: "analysis.root_cause",
        permission: "metrics.read",
        risk: "L1",
        online: false,
        description: "对目标首个异常给出解释（症状 ⇒ 支持/矛盾证据 ⇒ 强度上限）",
        preconditions: &["目标实体已有检测产出的异常"],
        parameters: &["target_type", "target_id"],
        timeout_seconds: 120,
    },
    CapabilitySpec {
        id: "investigation.create",
        permission: "dataset.read",
        risk: "L1",
        online: false,
        description: "建一次根因调查会话并落库（假设、证据装载、结论档）",
        preconditions: &["问题陈述可分类为症状族"],
        parameters: &[
            "problem_statement",
            "symptom",
            "scope",
            "target_type",
            "target_id",
            "window_start_ms",
            "window_end_ms",
            "data_quality",
        ],
        timeout_seconds: 300,
    },
    CapabilitySpec {
        id: "investigation.extend",
        permission: "dataset.read",
        risk: "L1",
        online: false,
        description: "读回既有调查会话的假设清单（用于继续取证而不重跑分析）",
        preconditions: &["同一调用内已建会话，或传入了既有 session_id"],
        parameters: &["session_id"],
        timeout_seconds: 60,
    },
    CapabilitySpec {
        id: "test.inspect",
        permission: "dataset.read",
        risk: "L0",
        online: false,
        description: "列出目标的性能基线行（含每行的样本数与指纹完整性）",
        preconditions: &["目标实体已登记"],
        parameters: &["target_id"],
        timeout_seconds: 30,
    },
    CapabilitySpec {
        id: "test.compare",
        permission: "metrics.read",
        risk: "L1",
        online: false,
        description: "基线看板：逐行回答能不能拿来对照（不是自行解释可比性）",
        preconditions: &["目标实体已登记"],
        parameters: &["target_id"],
        timeout_seconds: 60,
    },
];

/// 条数钉住：目录扩充必须显式改这里（与 POC-16 的 `const _` 同一纪律）。
const _: () = assert!(SKILL_CAPABILITIES.len() == 19);

/// 按 ID 取注册规格。
#[must_use]
pub fn spec_of(capability_id: &str) -> Option<&'static CapabilitySpec> {
    /// 常量提升：让表体拥有 `'static` 生命周期，返回值因此是引用而非副本。
    const SPECS: &[CapabilitySpec; 19] = &SKILL_CAPABILITIES;
    SPECS.iter().find(|spec| spec.id == capability_id)
}

/// 该能力的 §9.2 权限（POC-16 冻结映射的产品侧同表）。
#[must_use]
pub fn required_permission(capability_id: &str) -> Option<&'static str> {
    spec_of(capability_id).map(|spec| spec.permission)
}

/// 数据集锚点（平台签发的 Evidence ID 之一，`runtime` 与用例共用同一公式）。
#[must_use]
pub fn dataset_anchor(dataset_id: impl std::fmt::Display) -> String {
    format!("ev-dataset-{dataset_id}")
}

/// 来源清单指纹锚点（清单变了即换 ID，结果可复现性的锚）。
#[must_use]
pub fn manifest_anchor(fingerprint: &str) -> String {
    format!("ev-manifest-{fingerprint}")
}

/// JVM 目标锚点。
#[must_use]
pub fn jvm_anchor(instance: &str) -> String {
    format!("ev-jvm-{instance}")
}

/// 调查会话标识（同一次 Skill 调用内 create 与 extend 共用，跨调用不共用）。
///
/// 用 `context.request_id()`（= Skill 调用的幂等键）而不是各能力自己的
/// `input.request_id`：后者带能力名后缀，create 建的会话 extend 就找不回来了。
#[must_use]
pub fn session_id_of(invocation_request_id: &str) -> String {
    format!("skill-{invocation_request_id}")
}

/// 能力出口闭包（把 `type_complexity` 收在这一处，签名只写一遍）。
type OutletFn = Box<
    dyn Fn(&ExecutionContext, &CapabilityInput) -> Result<CapabilityOutput, ToolError>
        + Send
        + Sync,
>;

/// 一个转发到 `jpa-application` 真出口的能力（C4/**D-308** 的落点）。
///
/// 与 `tools.rs::DatasetInspectCapability` 同范式，但不必为 19 条各写一个 struct：
/// 差异全在描述符（由 [`CapabilitySpec`] 生成）与出口闭包（由各 `*_capability`
/// 函数给出），把它们收进一个类型才谈得上「同一张表逐条对账」。
pub struct ServiceCapability {
    descriptor: ToolDescriptor,
    outlet: OutletFn,
}

impl ServiceCapability {
    /// 以规格 + 出口闭包构造。
    #[must_use]
    pub fn new(
        spec: &'static CapabilitySpec,
        outlet: impl Fn(&ExecutionContext, &CapabilityInput) -> Result<CapabilityOutput, ToolError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            descriptor: descriptor_of(spec),
            outlet: Box::new(outlet),
        }
    }

    /// 该能力是否要求在线采集（闸门的第 7 条判据）。
    #[must_use]
    pub fn requires_online_collection(&self) -> bool {
        self.spec().online
    }

    /// 注册规格。
    ///
    /// 反查而不另存：描述符里的 ID 是唯一键，再存一份就会与表漂开。
    #[must_use]
    pub fn spec(&self) -> &'static CapabilitySpec {
        spec_of(&self.descriptor.capability_id)
            .unwrap_or_else(|| unreachable!("能力 ID 一定出自 SKILL_CAPABILITIES"))
    }
}

impl Capability for ServiceCapability {
    fn descriptor(&self) -> &ToolDescriptor {
        &self.descriptor
    }

    fn execute(
        &self,
        context: &ExecutionContext,
        input: &CapabilityInput,
    ) -> Result<CapabilityOutput, ToolError> {
        (self.outlet)(context, input)
    }
}

/// 由规格生成 §6.1 十二项描述符。
#[must_use]
pub fn descriptor_of(spec: &CapabilitySpec) -> ToolDescriptor {
    let mut properties = serde_json::Map::new();
    for name in spec.parameters {
        properties.insert((*name).to_string(), serde_json::json!({ "type": "string" }));
    }
    // 目标定位两件事始终存在：它们是 `context` 段而非 `parameters` 段，
    // 但为了让「未声明参数一律拒」有可对照的完整键集，这里不重复声明它们。
    ToolDescriptor {
        capability_id: spec.id.to_string(),
        version: CAPABILITY_CONTRACT_VERSION.to_string(),
        description: spec.description.to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": properties,
            "context": ["dataset_id", "jvm_instance_id"],
        }),
        output_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "summary": { "type": "string" },
                "findings": { "type": "array" },
            },
        }),
        preconditions: spec
            .preconditions
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        required_permissions: vec![spec.permission.to_string()],
        risk_level: spec.risk.to_string(),
        timeout_policy: TimeoutPolicy {
            default_seconds: spec.timeout_seconds,
            max_seconds: spec.timeout_seconds.saturating_mul(2),
            cancellable: true,
        },
        resource_budget: ResourceBudget {
            timeout_seconds: spec.timeout_seconds.saturating_mul(2),
            max_memory_bytes: None,
            max_output_bytes: Some(4_194_304),
        },
        error_types: vec![
            ToolErrorCode::InvalidInput,
            ToolErrorCode::DatasetNotFound,
            ToolErrorCode::TargetUnavailable,
            ToolErrorCode::DataInvalid,
            ToolErrorCode::InternalError,
        ],
        audit_policy: AuditPolicy {
            required: true,
            record_input: true,
            record_output_summary: true,
        },
    }
}

/// 一次能力产物的中间形态（各出口只组这一份，转契约输出的样板在
/// [`Emission::into_output`] 单点）。
pub(crate) struct Emission {
    /// §6.4 状态
    pub status: ResultStatus,
    /// 结果类型标签（如 `gc_analysis`）
    pub result_type: &'static str,
    /// 人读摘要
    pub summary: String,
    /// 结构化发现
    pub findings: Vec<serde_json::Value>,
    /// 限制披露（O6：透传，不得被包装吞掉）
    pub limitations: Vec<String>,
}

impl Emission {
    /// 一条完整成功的产物。
    #[must_use]
    pub fn completed(result_type: &'static str, summary: String) -> Self {
        Self {
            status: ResultStatus::Completed,
            result_type,
            summary,
            findings: Vec::new(),
            limitations: Vec::new(),
        }
    }

    /// 证据不足、没有可靠结论的产物（§6.4 `INCONCLUSIVE` 允许只有说明没有结果体）。
    #[must_use]
    pub fn inconclusive(result_type: &'static str, summary: String, limitation: String) -> Self {
        Self {
            status: ResultStatus::Inconclusive,
            result_type,
            summary,
            findings: Vec::new(),
            limitations: vec![limitation],
        }
    }

    /// 追加一条限制披露。
    pub fn disclose(&mut self, limitation: impl Into<String>) -> &mut Self {
        self.limitations.push(limitation.into());
        self
    }

    /// 把一个可序列化的分析产物并进 `findings`（序列化失败如实成为一条发现而不是 panic：
    /// 产物里出现不可序列化的值本身就是要报出来的事实）。
    pub fn with_product<T: serde::Serialize>(&mut self, product: &T) -> &mut Self {
        self.findings
            .push(serde_json::to_value(product).unwrap_or_else(
                |error| serde_json::json!({ "serialization_error": error.to_string() }),
            ));
        self
    }

    /// 转成契约输出（`evidence_refs` 恒空，见模块头「证据由平台签发」）。
    pub fn into_output(
        mut self,
        input: &CapabilityInput,
        context: &ExecutionContext,
    ) -> CapabilityOutput {
        // 状态与载荷自洽由 `Router::normalize` 兜底；这里只保证不留下空的
        // `Completed` 摘要——它会被判成「说有能力产出却没产出」。
        if self.summary.trim().is_empty() {
            self.summary = format!("{} 已完成", self.result_type);
        }
        CapabilityOutput {
            request_id: input.request_id.clone(),
            task_id: context.task_id().to_string(),
            status: self.status,
            result: Some(crate::tools::capability_result(
                format!("{}-{}", self.result_type, input.request_id),
                self.status,
                self.result_type,
                self.summary,
                self.findings,
                self.limitations,
            )),
            execution: crate::tools::empty_summary(),
            error: None,
        }
    }
}

/// 拒绝一个输入（错误带请求与任务标识，审计才追得回）。
#[must_use]
pub(crate) fn reject(
    code: ToolErrorCode,
    message: String,
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> ToolError {
    ToolError::new(code, message, input.request_id.clone()).with_task(context.task_id().to_string())
}

/// 从输入解析数据集标识（`context.dataset_id` 是唯一入口，参数里再给一份会造出
/// 两个真相）。
pub(crate) fn dataset_of(
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> Result<jpa_kernel::DatasetId, ToolError> {
    let text = input.context.dataset_id.clone().ok_or_else(|| {
        reject(
            ToolErrorCode::InvalidInput,
            format!("能力 {} 需要 dataset_id", context.task_id()),
            input,
            context,
        )
    })?;
    jpa_kernel::DatasetId::parse(&text).map_err(|error| {
        reject(
            ToolErrorCode::DatasetNotFound,
            error.summary().to_string(),
            input,
            context,
        )
    })
}

/// 取一个字符串参数（缺失或非字符串都给 `None`，由调用方决定是拒是退）。
#[must_use]
pub(crate) fn argument<'a>(input: &'a CapabilityInput, key: &str) -> Option<&'a str> {
    input
        .parameters
        .get(key)
        .and_then(serde_json::Value::as_str)
}

/// 取一个**数据集标识**参数（与 [`dataset_of`] 的区别：后者是本次调用的目标，
/// 前者是对照侧。对照侧没给是正常情形，给错则是输入错误——不能静默忽略）。
pub(crate) fn dataset_arg(
    input: &CapabilityInput,
    context: &ExecutionContext,
    key: &str,
) -> Result<Option<jpa_kernel::DatasetId>, ToolError> {
    let Some(text) = argument(input, key) else {
        return Ok(None);
    };
    jpa_kernel::DatasetId::parse(text)
        .map(Some)
        .map_err(|error| {
            reject(
                ToolErrorCode::DatasetNotFound,
                format!(
                    "参数 {key} = {text:?} 不是合法数据集标识：{}",
                    error.summary()
                ),
                input,
                context,
            )
        })
}

/// 取一个可解析为 `T` 的参数（给了但解析不出 ⇒ 报 `InvalidInput`，不静默取默认值：
/// 「我以为设了 top=100」不能被读成「按默认 20 跑了还说成功」）。
pub(crate) fn parsed_argument<T: std::str::FromStr>(
    input: &CapabilityInput,
    context: &ExecutionContext,
    key: &str,
) -> Result<Option<T>, ToolError> {
    let Some(raw) = argument(input, key) else {
        return Ok(None);
    };
    raw.trim().parse::<T>().map(Some).map_err(|_| {
        reject(
            ToolErrorCode::InvalidInput,
            format!("参数 {key} = {raw:?} 不是合法取值"),
            input,
            context,
        )
    })
}

/// 数据集登记的原始来源路径（真出口桥，见模块头）。
pub(crate) fn source_files(
    service: &jpa_application::ApplicationService,
    dataset_id: jpa_kernel::DatasetId,
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> Result<Vec<std::path::PathBuf>, ToolError> {
    let imports = service.import_service().map_err(|error| {
        reject(
            ToolErrorCode::InternalError,
            error.summary().to_string(),
            input,
            context,
        )
    })?;
    let paths = imports.dataset_source_paths(dataset_id).map_err(|error| {
        reject(
            ToolErrorCode::DatasetNotFound,
            error.summary().to_string(),
            input,
            context,
        )
    })?;
    Ok(paths)
}

/// 从来源清单里按文件名特征挑一份（挑不出来返回 `None`，调用方给
/// `INCONCLUSIVE` + 披露，绝不拿别的域的文件凑数）。
#[must_use]
pub(crate) fn pick_file(
    files: &[std::path::PathBuf],
    matches: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    files.iter().find(|path| matches(path)).cloned()
}

/// 19 能力 + `data.inspect` 的完整注册表（§12.5 三档启用条件的落点）。
///
/// `product_version` 由调用方给出（入口层用 `ApplicationService::version()`，
/// 用例与 Desktop 在 2.0.0 之前显式给 `"2.0.0"`）：注册表不猜版本，
/// 因为「按产品版本启用」的判据一旦被猜错，能力会静默不可见。
pub fn build_capability_registry(
    service: &Arc<jpa_application::ApplicationService>,
    product_version: &str,
) -> Result<CapabilityRegistry, RegistrationError> {
    let mut registry = CapabilityRegistry::new(product_version)?;
    for capability in skill_capabilities(service) {
        registry.register(
            Arc::new(capability) as Arc<dyn Capability>,
            MIN_PRODUCT_VERSION,
            Vec::new(),
        )?;
    }
    // 数据面能力（Stage 3 已有实现）在这里一并挂上：Skill 的 `analysis.*` 全部
    // 以「数据集可读」为前置，注册它才让 `enabled_for` 的清单与三入口一致。
    registry.register(
        Arc::new(crate::tools::DatasetInspectCapability::from_service(
            Arc::clone(service),
        )) as Arc<dyn Capability>,
        MIN_PRODUCT_VERSION,
        Vec::new(),
    )?;
    Ok(registry)
}

/// 19 个真出口能力（构造失败不会 panic：service 的 `from_service` 错误在
/// [`build_capability_registry`] 里逐条上抛）。
pub fn skill_capabilities(
    service: &Arc<jpa_application::ApplicationService>,
) -> Vec<ServiceCapability> {
    vec![
        environment_inspect_capability(Arc::clone(service)),
        jvm_inspect_capability(Arc::clone(service)),
        jvm_compatibility_capability(Arc::clone(service)),
        profile_inspect_capability(Arc::clone(service)),
        profile_cpu_capability(Arc::clone(service)),
        profile_compare_capability(Arc::clone(service)),
        analysis_memory_capability(Arc::clone(service)),
        analysis_gc_capability(Arc::clone(service)),
        diagnostic_thread_capability(Arc::clone(service)),
        diagnostic_lock_capability(Arc::clone(service)),
        analysis_trace_capability(Arc::clone(service)),
        report_generate_capability(Arc::clone(service)),
        report_export_capability(Arc::clone(service)),
        analysis_exception_capability(Arc::clone(service)),
        analysis_root_cause_capability(Arc::clone(service)),
        investigation_create_capability(Arc::clone(service)),
        investigation_extend_capability(Arc::clone(service)),
        test_inspect_capability(Arc::clone(service)),
        test_compare_capability(Arc::clone(service)),
    ]
}

/// 参数表 → 契约输入（Skill 执行段与用例共用，保证「同一份参数构造同一个输入」）。
///
/// `dataset_keys` 里出现的键会被填进 `context.dataset_id`（只取第一个命中的），
/// 其余键按能力声明的参数名过滤后留在 `parameters`——能力看见未声明的参数正是
/// §18.4 第 1 条禁令的形态，宁可在这里丢掉并在披露里写明，也不能让它进 `precheck`
/// 变成整单拒绝（那会让「Skill 声明了五个入参、能力用其中两个」永远跑不通）。
#[must_use]
pub fn capability_input(
    request_id: impl Into<String>,
    capability_id: &str,
    dataset_ref: Option<String>,
    jvm_ref: Option<String>,
    arguments: &BTreeMap<String, String>,
    timeout_seconds: u64,
) -> CapabilityInput {
    let spec = spec_of(capability_id);
    let declared: &[&str] = spec.map(|spec| spec.parameters).unwrap_or(&[]);
    let mut parameters = serde_json::Map::new();
    for name in declared {
        if let Some(value) = arguments.get(*name) {
            parameters.insert(
                (*name).to_string(),
                serde_json::Value::String(value.clone()),
            );
        }
    }
    CapabilityInput {
        request_id: request_id.into(),
        capability: capability_id.to_string(),
        capability_version: CAPABILITY_CONTRACT_VERSION.to_string(),
        context: jpa_contracts::tool::CapabilityContext {
            dataset_id: dataset_ref,
            jvm_instance_id: jvm_ref,
        },
        parameters,
        execution: ExecutionDirective {
            timeout_seconds,
            priority: jpa_contracts::tool::Priority::Normal,
        },
    }
}

/// 被过滤掉的参数名（执行段据此写披露，不让「参数没生效」静默发生）。
#[must_use]
pub fn dropped_arguments(capability_id: &str, arguments: &BTreeMap<String, String>) -> Vec<String> {
    let Some(spec) = spec_of(capability_id) else {
        return arguments.keys().cloned().collect();
    };
    arguments
        .keys()
        .filter(|key| {
            !spec.parameters.contains(&key.as_str())
                && *key != "dataset_id"
                && *key != "jvm_instance_id"
        })
        .cloned()
        .collect()
}

// --------------------------------------------------------------------------------
// 真出口（19 条，逐条转发到 `jpa-application` 既有 service 的公开方法）
// --------------------------------------------------------------------------------

/// 按 ID 取本表规格（表是 `pub const`、ID 全部出自本文件 ⇒ 取不到即编程错误）。
fn spec(id: &str) -> &'static CapabilitySpec {
    spec_of(id).unwrap_or_else(|| unreachable!("能力 {id} 一定出自 SKILL_CAPABILITIES 表"))
}

/// 服务侧错误的契约化（19 个出口共用一份映射）。
///
/// 映射只写一处，因为「同一个 `JpaError` 在两个能力里翻成两个契约码」会让 CLI 面与
/// Skill 面对同一事实给出两个结论——§14.1 的码表要的是可对照，不是各挑各的顺眼值。
fn service_error(
    error: jpa_kernel::JpaError,
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> ToolError {
    use jpa_kernel::ExitCode as Code;
    let code = match error.exit_code() {
        Code::TargetNotFound | Code::TargetUnreachable => ToolErrorCode::TargetUnavailable,
        Code::UsageError | Code::ConfigError => ToolErrorCode::InvalidInput,
        Code::ParseFailure | Code::DataIncomplete | Code::UnknownState => {
            ToolErrorCode::DataInvalid
        }
        Code::PermissionDenied | Code::PolicyDenied => ToolErrorCode::PermissionDenied,
        Code::ApprovalRequired => ToolErrorCode::ApprovalRequired,
        Code::ResourceLimit => ToolErrorCode::ResourceLimitExceeded,
        Code::Timeout => ToolErrorCode::ExecutionTimeout,
        Code::Cancelled => ToolErrorCode::ExecutionCancelled,
        Code::CapabilityUnsupported => ToolErrorCode::CapabilityDisabled,
        _ => ToolErrorCode::InternalError,
    };
    reject(code, error.summary().to_string(), input, context)
}

/// 把报告自带的免责段/caveat 原样并入披露（**O6**：Skill 包装不得吞掉限制说明）。
fn pass_through(emission: &mut Emission, notes: impl IntoIterator<Item = impl Into<String>>) {
    for note in notes {
        emission.disclose(note);
    }
}

/// 窗口声明（`window_start_ms` / `window_end_ms`）。
///
/// 缺省值是「全集」而不是「猜一个」：`(0, i64::MAX)` 语义上等于不按时间收窄，
/// 调用方拿到的是全量结果；把它写成某个具体时刻才是造假。缺省时必须披露。
fn window_of(
    input: &CapabilityInput,
    context: &ExecutionContext,
    emission: &mut Emission,
) -> Result<(i64, i64), ToolError> {
    let start = parsed_argument::<i64>(input, context, "window_start_ms")?;
    let end = parsed_argument::<i64>(input, context, "window_end_ms")?;
    Ok(match (start, end) {
        (Some(start), Some(end)) if end <= start => {
            return Err(reject(
                ToolErrorCode::InvalidInput,
                format!("窗口终点 {end} 必须晚于起点 {start}"),
                input,
                context,
            ))
        }
        (Some(start), Some(end)) => (start, end),
        _ => {
            emission.disclose(
                "未声明检测窗口，按数据集全集判定（时间收窄需要调用方显式给出）".to_string(),
            );
            (0, i64::MAX)
        }
    })
}

/// 异常归属的实体引用（`target_type` / `target_id`，缺省落到本数据集的观测实体）。
fn target_of(
    input: &CapabilityInput,
    context: &ExecutionContext,
    dataset_id: Option<jpa_kernel::DatasetId>,
) -> Result<jpa_application::EntityRef, ToolError> {
    let fallback = dataset_id.map(|id| id.to_string());
    let entity_id = argument(input, "target_id")
        .map(str::to_string)
        .or(fallback.clone())
        .ok_or_else(|| {
            reject(
                ToolErrorCode::InvalidInput,
                "既没给 target_id 也没有 dataset_id 可作归属，异常无法挂到实体".to_string(),
                input,
                context,
            )
        })?;
    let text = argument(input, "target_type").unwrap_or("metric");
    let entity_type = jpa_application::parse_entity_type("target_type", text)
        .map_err(|error| service_error(error, input, context))?;
    let mut target = jpa_application::EntityRef::new(entity_type, entity_id).ok_or_else(|| {
        reject(
            ToolErrorCode::InvalidInput,
            "target_id 为空串，无法建立实体引用".to_string(),
            input,
            context,
        )
    })?;
    // `scope` 是 §24.1 用来防「把 PID 当 thread_id」的那一维，缺数据集归属就如实不填。
    target.scope = dataset_id.map(|id| format!("dataset:{id}"));
    Ok(target)
}

/// `environment.inspect` → `DiagnosisService::environment_fingerprint`（**C3** 的
/// 唯一投影面：本层不建第二套环境实体）。
fn environment_inspect_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("environment.inspect"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        let dimensions = [
            ("host", argument(input, "host")),
            ("deployment", argument(input, "deployment")),
            ("application", argument(input, "application")),
        ];
        let fingerprint = diagnosis
            .environment_fingerprint(dimensions[0].1, dimensions[1].1, dimensions[2].1)
            .map_err(fail)?;
        let mut emission = Emission::completed(
            "environment_report",
            format!(
                "环境指纹已投影（host={} / deployment={} / application={}）",
                if dimensions[0].1.is_some() {
                    "给定"
                } else {
                    "缺维"
                },
                if dimensions[1].1.is_some() {
                    "给定"
                } else {
                    "缺维"
                },
                if dimensions[2].1.is_some() {
                    "给定"
                } else {
                    "缺维"
                },
            ),
        );
        emission.with_product(&fingerprint);
        for (name, given) in dimensions {
            if given.is_none() {
                emission.disclose(format!(
                    "{name} 维未提供实体标识 ⇒ 该维字段投影为 UNKNOWN（结构性缺失，不等于「与基线无差异」）"
                ));
            }
        }
        Ok(emission.into_output(input, context))
    })
}

/// `jvm.inspect` → `MonitorService::jvm_list`（+ 给定 PID 时 `jvm_describe`）。
fn jvm_inspect_capability(service: Arc<jpa_application::ApplicationService>) -> ServiceCapability {
    ServiceCapability::new(spec("jvm.inspect"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let monitor = jpa_application::MonitorService::from_service(&service).map_err(fail)?;
        let inventory = monitor.jvm_list(None).map_err(fail)?;
        let mut emission = Emission::completed(
            "jvm_inventory",
            format!(
                "本机 JVM 枚举：确认 {} 个、未确认 {} 个、来源分歧 {} 条",
                inventory.targets.len(),
                inventory.undetermined.len(),
                inventory.divergences.len()
            ),
        );
        emission.with_product(&inventory);
        pass_through(&mut emission, &inventory.disclaimers);
        if inventory.targets.is_empty() {
            emission.disclose(
                "本轮未确认任何 JVM 实例：这是「无候选」，不是「本机没有 JVM」".to_string(),
            );
        }
        if let Some(pid) = parsed_argument::<u32>(input, context, "pid")? {
            let described = monitor.jvm_describe(pid).map_err(fail)?;
            emission.with_product(&described);
            pass_through(&mut emission, &described.disclaimers);
            if !described.found {
                emission.disclose(format!(
                    "PID {pid} 未在本轮枚举中命中（未命中≠该进程不是 JVM，多路口径分歧见 findings）"
                ));
            }
        }
        Ok(emission.into_output(input, context))
    })
}

/// `jvm.compatibility` → `MonitorService::jvm_capabilities`（不要求真实 JVM 存在）。
fn jvm_compatibility_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("jvm.compatibility"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let monitor = jpa_application::MonitorService::from_service(&service).map_err(fail)?;
        // PID 的两个来源：显式 `pid` 参数，或形如 PID 的 `jvm_instance_id`。两者都没给
        // 就不猜一个进程——猜中的 PID 上跑探测属于对陌生进程动手（§18.3 第 4 条）。
        let pid = parsed_argument::<u32>(input, context, "pid")?
            .or_else(|| {
                input
                    .context
                    .jvm_instance_id
                    .as_deref()
                    .and_then(|text| text.trim().parse::<u32>().ok())
            })
            .filter(|pid| *pid != 0)
            .ok_or_else(|| {
                reject(
                    ToolErrorCode::InvalidInput,
                    "jvm.compatibility 需要一个正整数 PID（参数 pid，或形如 PID 的 jvm_instance_id）"
                        .to_string(),
                    input,
                    context,
                )
            })?;
        let profile = monitor.jvm_capabilities(pid, None).map_err(fail)?;
        let mut emission = Emission::completed(
            "jvm_compatibility",
            format!(
                "PID {pid} 的 JVM 能力档案已生成（缺记录项 {} 个）",
                profile.missing.len()
            ),
        );
        emission.with_product(&profile);
        pass_through(&mut emission, &profile.disclaimers);
        if !profile.jcmd_provided {
            emission.disclose(
                "未提供 jcmd ⇒ 依赖 Attach 的探测项记为「未探测」，不是「不支持」".to_string(),
            );
        }
        Ok(emission.into_output(input, context))
    })
}

/// `profile.inspect` → `ImportService::inspect_dataset` + `CpuService::quality`。
fn profile_inspect_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("profile.inspect"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let dataset_id = dataset_of(input, context)?;
        let imports = service.import_service().map_err(fail)?;
        let report = imports.inspect_dataset(dataset_id).map_err(fail)?;
        let mut emission = Emission::completed(
            "profile_quality",
            format!(
                "数据集 {dataset_id}：类型 {}，状态 {}，{} 条 / {} 字节，质量 {}",
                report.dataset_type.label(),
                report.state_label,
                report.record_count,
                report.size_bytes,
                report.quality_label
            ),
        );
        emission.with_product(&serde_json::json!({
            "dataset_id": report.dataset_id.to_string(),
            "dataset_type": report.dataset_type.label(),
            "state": report.state_label,
            "is_ready": report.is_ready,
            "is_corrupted": report.is_corrupted,
            "dataset_version": report.dataset_version,
            "record_count": report.record_count,
            "size_bytes": report.size_bytes,
            "quality": report.quality_label,
            "schema_version": report.schema_version,
            "source_count": report.source_count,
            "has_manifest": report.has_manifest,
            "has_gap": report.has_gap,
            "failed_records": report.failed_records,
            "conclusions": report.conclusions,
        }));
        if !report.is_ready {
            emission.disclose(format!("数据集未 READY（{}）", report.state_label));
        }
        if report.has_gap {
            emission.disclose("存在已登记的缺口（§16.3），按部分结果读".to_string());
        }
        // 采样质量读不出来不是「数据集坏了」：把原因交回调用方，其余字段照给。
        // 因此这里的失败不 `?` 上抛，而是降级成 `PARTIAL` + 一条披露。
        let quality = jpa_application::CpuService::from_service(&service)
            .and_then(|cpu| cpu.quality(dataset_id));
        match quality {
            Ok(quality) => {
                emission.with_product(&quality);
                pass_through(&mut emission, quality.conclusions.iter().cloned());
            }
            Err(error) => {
                emission.disclose(format!("采样质量档不可得：{}", error.summary()));
                emission.status = ResultStatus::Partial;
            }
        }
        Ok(emission.into_output(input, context))
    })
}

/// 采样分析的公共入参（`top` + `profile_type`），两个 profile 能力共用一份解析。
fn cpu_options_of(
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> Result<jpa_application::CpuAnalyzeOptions, ToolError> {
    let mut options = jpa_application::CpuAnalyzeOptions::default();
    if let Some(top) = parsed_argument::<usize>(input, context, "top")? {
        options.top = top;
    }
    if let Some(text) = argument(input, "profile_type") {
        options.profile_type =
            Some(jpa_application::parse_profile_type(text).ok_or_else(|| {
                reject(
                    ToolErrorCode::InvalidInput,
                    format!("profile_type = {text:?} 不可解析（可用值见 parse_profile_type）"),
                    input,
                    context,
                )
            })?);
    }
    Ok(options)
}

/// `profile.cpu` → `CpuService::analyze`。
fn profile_cpu_capability(service: Arc<jpa_application::ApplicationService>) -> ServiceCapability {
    ServiceCapability::new(spec("profile.cpu"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let dataset_id = dataset_of(input, context)?;
        let cpu = jpa_application::CpuService::from_service(&service).map_err(fail)?;
        let options = cpu_options_of(input, context)?;
        let report = cpu.analyze(dataset_id, &options).map_err(fail)?;
        let mut emission = Emission::completed(
            "cpu_analysis",
            format!(
                "CPU 热点归因：样本 {} 条 / 栈 {} 条，合计权重 {}，四轴表 {} 张",
                report.samples,
                report.stacks,
                report.total_weight,
                report.hotspots.len()
            ),
        );
        emission.with_product(&report);
        pass_through(
            &mut emission,
            report
                .caveats
                .iter()
                .map(|(source, text)| format!("{source}：{text}")),
        );
        if let Some(limit) = &report.confidence_limit {
            emission.disclose(format!("结论置信度上限被压到：{limit}"));
        }
        if !report.profile_type_declared {
            emission.disclose(
                "Profile 类型口径未确立（既无调用方声明也无落库事件类型）⇒ 按 UNKNOWN 统计"
                    .to_string(),
            );
        }
        Ok(emission.into_output(input, context))
    })
}

/// `profile.compare` → `CpuService::analyze` + `DiffMode::Window`。
fn profile_compare_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("profile.compare"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let dataset_id = dataset_of(input, context)?;
        let cpu = jpa_application::CpuService::from_service(&service).map_err(fail)?;
        let mut options = cpu_options_of(input, context)?;
        // 差分口径固定取「同数据集内时间窗」：`Baseline` 需要另一个数据集，而本能力的
        // 声明入参里没有它（跨数据集的比较属 `performance-regression`，不是这里）。
        options.diff = Some(jpa_application::DiffMode::Window);
        let report = cpu.analyze(dataset_id, &options).map_err(fail)?;
        let has_diff = report.diff.is_some();
        let mut emission = if has_diff {
            Emission::completed(
                "cpu_diff",
                format!(
                    "时间窗差分已出数（口径 {}）",
                    jpa_application::DiffMode::Window.tag()
                ),
            )
        } else {
            Emission::inconclusive(
                "cpu_diff",
                "差分未出数".to_string(),
                "分析产物里没有差分结论：窗口内两侧都无可比样本，按「未检出」而不是「无回归」读"
                    .to_string(),
            )
        };
        if let Some(diff) = &report.diff {
            emission.with_product(diff);
        }
        emission.with_product(&report);
        pass_through(
            &mut emission,
            report
                .caveats
                .iter()
                .map(|(source, text)| format!("{source}：{text}")),
        );
        Ok(emission.into_output(input, context))
    })
}

/// `analysis.memory` → `MemoryService::analyze`（dataset→HPROF 路径走应用侧桥）。
fn analysis_memory_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("analysis.memory"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let files = source_files(&service, dataset_id, input, context)?;
        let Some(file) = pick_file(&files, jpa_application::looks_like_hprof) else {
            return Ok(Emission::inconclusive(
                "memory_analysis",
                "本数据集登记的来源里没有可用的 HPROF 文件".to_string(),
                format!(
                    "堆分析需要 HPROF 载体（按魔数识别），登记的 {} 个来源里没有一个匹配；\
                     不拿别的域的文件凑数",
                    files.len()
                ),
            )
            .into_output(input, context));
        };
        let fail = |error| service_error(error, input, context);
        let memory = jpa_application::MemoryService::from_service(&service).map_err(fail)?;
        let mut options = jpa_application::MemoryAnalyzeOptions {
            file: file.clone(),
            // Skill 层不开放单例规则旋钮（与 `extra_pool_prefix: Vec::new()` 同一纪律）：
            // 补充规则只走 CLI `--extra-singleton-rule` 与配置文件
            // `analysis.singleton_rules`，本层靠 `..Default::default()` 保持空，
            // 不替调用方发明口径。
            ..Default::default()
        };
        if let Some(top) = parsed_argument::<usize>(input, context, "top")? {
            options.top = top;
        }
        let report = memory.analyze(&options).map_err(fail)?;
        let mut emission = Emission::completed(
            "memory_analysis",
            format!(
                "堆分析完成：{} 个类进直方图、泄漏候选 {} 条（只出候选，不指认）",
                report.top_classes.len(),
                report.leak_candidates.len()
            ),
        );
        emission.with_product(&report);
        pass_through(&mut emission, &report.caveats);
        emission.disclose(format!(
            "分析载体为 {}（数据集来源清单里第一份 HPROF）",
            file.display()
        ));
        Ok(emission.into_output(input, context))
    })
}

/// `analysis.gc` → `GcService::analyze_gc_log_file`。
fn analysis_gc_capability(service: Arc<jpa_application::ApplicationService>) -> ServiceCapability {
    ServiceCapability::new(spec("analysis.gc"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let files = source_files(&service, dataset_id, input, context)?;
        let Some(file) = pick_file(&files, |path| {
            let name = path.file_name().map_or_else(String::new, |raw| {
                raw.to_string_lossy().to_ascii_lowercase()
            });
            name.ends_with(".log") || name.ends_with(".gclog") || name.contains("gc")
        }) else {
            return Ok(Emission::inconclusive(
                "gc_analysis",
                "本数据集登记的来源里没有 GC Log 文件".to_string(),
                format!(
                    "GC 分析按原始日志现读现算（D-88 的 CLI 通道），登记的 {} 个来源里\
                     没有可扩展名匹配的日志文件",
                    files.len()
                ),
            )
            .into_output(input, context));
        };
        let fail = |error| service_error(error, input, context);
        let gc = jpa_application::GcService::from_service(&service).map_err(fail)?;
        let options = jpa_application::GcAnalyzeOptions {
            collector_filter: argument(input, "collector").map(str::to_string),
            ..Default::default()
        };
        let report = gc.analyze_gc_log_file(&file, &options).map_err(fail)?;
        let mut emission = Emission::completed(
            "gc_analysis",
            format!(
                "GC 分析完成：{} 个收集器臂（输入 {} 事件 / 分析 {} 事件）",
                report.arms.len(),
                report.input_events,
                report.analyzed_events
            ),
        );
        emission.with_product(&report);
        // 口径 caveat 含效率层 `DISCLAIMER` 原文，逐条透传（**O6**）。
        pass_through(&mut emission, &report.caveats);
        if matches!(report.exit_code, jpa_kernel::ExitCode::DataIncomplete) {
            emission.status = ResultStatus::Inconclusive;
            emission.disclose("解析后无可用 GC 事件：空集是合法答复，按「未检出」读".to_string());
        } else if matches!(report.exit_code, jpa_kernel::ExitCode::PartialSuccess) {
            emission.status = ResultStatus::Partial;
        }
        Ok(emission.into_output(input, context))
    })
}

/// 从数据集来源清单里挑 thread dump（thread/lock 两个能力共用同一判据）。
fn thread_dump_file(
    service: &Arc<jpa_application::ApplicationService>,
    dataset_id: jpa_kernel::DatasetId,
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> Result<Option<std::path::PathBuf>, ToolError> {
    let files = source_files(service, dataset_id, input, context)?;
    Ok(pick_file(&files, is_thread_dump))
}

/// `diagnostic.thread` → `ThreadService::analyze`。
fn diagnostic_thread_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("diagnostic.thread"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let Some(file) = thread_dump_file(&service, dataset_id, input, context)? else {
            return Ok(Emission::inconclusive(
                "thread_analysis",
                "本数据集登记的来源里没有 thread dump 文件".to_string(),
                "线程视图需要 dump 文本载体；不拿别的域的文件凑数".to_string(),
            )
            .into_output(input, context));
        };
        let fail = |error| service_error(error, input, context);
        let thread = jpa_application::ThreadService::from_service(&service).map_err(fail)?;
        let options = jpa_application::ThreadAnalyzeOptions {
            file,
            second_file: None,
            // Skill 层不接受池命名模式参数（数据集已登记，分组表用内置口径）
            extra_pool_prefix: Vec::new(),
        };
        let report = thread.analyze(&options).map_err(fail)?;
        let mut emission = Emission::completed(
            "thread_analysis",
            format!(
                "线程四段视图已出（死锁 {} 条，{}）",
                report.deadlock.cycles.len(),
                if report.partial {
                    "部分结果"
                } else {
                    "全量"
                }
            ),
        );
        emission.with_product(&report);
        // 三条免责段是 `ThreadService::disclaimers()` 的原文，报告与摘要都必须前置。
        pass_through(&mut emission, &report.disclaimers);
        emission.disclose(format!("关联置信度上限：{}", report.confidence_limit));
        if matches!(report.exit_code, jpa_kernel::ExitCode::DataIncomplete) {
            emission.status = ResultStatus::Inconclusive;
        } else if matches!(report.exit_code, jpa_kernel::ExitCode::PartialSuccess) {
            emission.status = ResultStatus::Partial;
        }
        Ok(emission.into_output(input, context))
    })
}

/// `diagnostic.lock` → `LockService::analyze`。
fn diagnostic_lock_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("diagnostic.lock"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let Some(file) = thread_dump_file(&service, dataset_id, input, context)? else {
            return Ok(Emission::inconclusive(
                "lock_analysis",
                "本数据集登记的来源里没有可用于锁分析的 dump 文件".to_string(),
                "锁竞争与锁图的判定输入是 thread dump；缺载体即无判定，不造空表".to_string(),
            )
            .into_output(input, context));
        };
        let fail = |error| service_error(error, input, context);
        let lock = jpa_application::LockService::from_service(&service).map_err(fail)?;
        let mut options = jpa_application::LockAnalyzeOptions {
            file,
            ..Default::default()
        };
        if let Some(top) = parsed_argument::<usize>(input, context, "top")? {
            options.top = top;
        }
        let report = lock.analyze(&options).map_err(fail)?;
        let mut emission = Emission::completed(
            "lock_analysis",
            format!(
                "锁分析完成：{} 个事件、{} 份快照，热点榜 {} 行",
                report.event_count,
                report.snapshot_count,
                report.contention.hotspots.len()
            ),
        );
        emission.with_product(&report);
        pass_through(&mut emission, &report.disclaimers);
        pass_through(&mut emission, &report.notes);
        if matches!(report.exit_code, jpa_kernel::ExitCode::PartialSuccess) {
            emission.status = ResultStatus::Partial;
        }
        Ok(emission.into_output(input, context))
    })
}

/// `analysis.trace` → `TraceService::analyze`。
fn analysis_trace_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("analysis.trace"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let files = source_files(&service, dataset_id, input, context)?;
        let Some(file) = pick_file(&files, is_otlp) else {
            return Ok(Emission::inconclusive(
                "trace_analysis",
                "本数据集登记的来源里没有 OTLP 载体".to_string(),
                "调用链五件视图需要 OTLP 文件（JSON 或 protobuf，由解析器选臂）；缺载体即无视图"
                    .to_string(),
            )
            .into_output(input, context));
        };
        let fail = |error| service_error(error, input, context);
        let trace = jpa_application::TraceService::from_service(&service).map_err(fail)?;
        let options = jpa_application::TraceAnalyzeOptions {
            file,
            thread_dump: None,
            focus: argument(input, "focus").map(str::to_string),
            max_hops: None,
        };
        let report = trace.analyze(&options).map_err(fail)?;
        let mut emission = Emission::completed(
            "trace_analysis",
            format!(
                "调用链视图已出（关键路径 {} 条，{}）",
                report.critical_path.path_count,
                if report.partial {
                    "部分结果"
                } else {
                    "全量"
                }
            ),
        );
        emission.with_product(&report);
        pass_through(&mut emission, &report.disclaimers);
        pass_through(&mut emission, &report.notes);
        emission.disclose(format!("关联置信度上限：{}", report.confidence_limit));
        emission.disclose(
            "未提供同批 thread dump ⇒ `link` 维度没有线程实体可对账（不是「无跨类关联」）"
                .to_string(),
        );
        if matches!(report.exit_code, jpa_kernel::ExitCode::PartialSuccess) {
            emission.status = ResultStatus::Partial;
        }
        Ok(emission.into_output(input, context))
    })
}

/// 来源文件名特征：GC 日志。
fn is_gc_log(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".log") || name.ends_with(".gclog") || name.contains("gc")
}

/// 来源文件名特征：thread dump 文本。
fn is_thread_dump(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".txt") || name.contains("thread") || name.contains("dump")
}

/// 来源文件名特征：OTLP 载体。
fn is_otlp(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".json")
        || name.ends_with(".otlp")
        || name.ends_with(".prob")
        || name.contains("otlp")
        || name.contains("trace")
}

/// 按数据集类型渲染既有报告产物（`report::*` 十域渲染器的真出口）。
///
/// 返回 `(类型标签, 渲染文本)`。类型没有对应渲染器时给 `None`，由调用方转成
/// `INCONCLUSIVE` + 披露——拿别的域的报告顶上是造结论，不是交付。
///
/// 渲染需要分析产物，而产物住在各 service 的 `analyze` 之后（报告层不缓存产物），
/// 因此本函数会重跑一次对应域的分析。这是既有架构的事实，本层不为此加第二套缓存。
fn render_document(
    service: &Arc<jpa_application::ApplicationService>,
    dataset_id: jpa_kernel::DatasetId,
    format: jpa_report::ReportFormat,
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> Result<Option<(&'static str, String)>, ToolError> {
    let fail = |error| service_error(error, input, context);
    let files = source_files(service, dataset_id, input, context)?;
    let imports = service.import_service().map_err(fail)?;
    let kind = imports
        .inspect_dataset(dataset_id)
        .map_err(fail)?
        .dataset_type
        .label();
    let rendered = match kind {
        "GC" => {
            let Some(path) = pick_file(&files, is_gc_log) else {
                return Ok(None);
            };
            let gc = jpa_application::GcService::from_service(service).map_err(fail)?;
            let report = gc
                .analyze_gc_log_file(&path, &jpa_application::GcAnalyzeOptions::default())
                .map_err(fail)?;
            Some(("GC", jpa_report::GcReport::new(&report).render(format)))
        }
        "PROFILE" => {
            let cpu = jpa_application::CpuService::from_service(service).map_err(fail)?;
            let options = jpa_application::CpuAnalyzeOptions::default();
            let report = cpu.analyze(dataset_id, &options).map_err(fail)?;
            Some((
                "PROFILE",
                jpa_report::CpuReport::new(&report).render(format),
            ))
        }
        "THREAD" => {
            let Some(path) = pick_file(&files, is_thread_dump) else {
                return Ok(None);
            };
            let thread = jpa_application::ThreadService::from_service(service).map_err(fail)?;
            let options = jpa_application::ThreadAnalyzeOptions {
                file: path,
                second_file: None,
                extra_pool_prefix: Vec::new(),
            };
            let report = thread.analyze(&options).map_err(fail)?;
            Some((
                "THREAD",
                jpa_report::ThreadReport::new(&report).render(format),
            ))
        }
        "HEAP" => {
            let Some(path) = pick_file(&files, jpa_application::looks_like_hprof) else {
                return Ok(None);
            };
            let memory = jpa_application::MemoryService::from_service(service).map_err(fail)?;
            let options = jpa_application::MemoryAnalyzeOptions {
                file: path,
                // 同上：Skill 层不开放单例规则旋钮，靠 `..Default::default()` 为空。
                ..Default::default()
            };
            let report = memory.analyze(&options).map_err(fail)?;
            Some((
                "HEAP",
                jpa_report::MemoryReport::new(&report).render(format),
            ))
        }
        "TRACE" => {
            let Some(path) = pick_file(&files, is_otlp) else {
                return Ok(None);
            };
            let trace = jpa_application::TraceService::from_service(service).map_err(fail)?;
            let options = jpa_application::TraceAnalyzeOptions {
                file: path,
                thread_dump: None,
                focus: None,
                max_hops: None,
            };
            let report = trace.analyze(&options).map_err(fail)?;
            Some((
                "TRACE",
                jpa_report::TraceReport::new(&report).render(format),
            ))
        }
        _ => None,
    };
    Ok(rendered)
}

/// 报告格式入参（缺省 Markdown：人读档是默认交付，JSON 是显式选择）。
fn format_of(
    input: &CapabilityInput,
    context: &ExecutionContext,
) -> Result<jpa_report::ReportFormat, ToolError> {
    match argument(input, "format") {
        Some(text) => jpa_report::ReportFormat::parse(text).ok_or_else(|| {
            reject(
                ToolErrorCode::InvalidInput,
                format!("报告格式 {text:?} 不可解析（可用值见 ReportFormat::parse）"),
                input,
                context,
            )
        }),
        None => Ok(jpa_report::ReportFormat::Markdown),
    }
}

/// `report.generate` → `report::*` 渲染器（按数据集类型选域）。
fn report_generate_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("report.generate"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let format = format_of(input, context)?;
        let mut emission = match render_document(&service, dataset_id, format, input, context)? {
            Some((kind, document)) => {
                let mut emission = Emission::completed(
                    "report_document",
                    format!(
                        "{} 域报告已渲染（格式 {:?}，{} 字节）",
                        kind,
                        format,
                        document.len()
                    ),
                );
                emission.with_product(&serde_json::json!({
                    "dataset_id": dataset_id.to_string(),
                    "domain": kind,
                    "format": format_tag(format),
                    "document": document,
                }));
                emission
            }
            None => Emission::inconclusive(
                "report_document",
                "本数据集类型没有对应的报告渲染器".to_string(),
                "既有渲染器覆盖 GC / PROFILE / THREAD / HEAP / TRACE 五类产物；\
                 其余类型不拿别的域的报告顶替（那是在造结论）"
                    .to_string(),
            ),
        };
        emission.disclose(
            "渲染前重跑了一次对应域的分析：报告层不缓存分析产物，本层也不另建一份缓存".to_string(),
        );
        Ok(emission.into_output(input, context))
    })
}

/// `ReportFormat` 的标签（契约面要文本，而 `{:?}` 会把 Rust 变体名泄进产物）。
fn format_tag(format: jpa_report::ReportFormat) -> &'static str {
    match format {
        jpa_report::ReportFormat::Json => "json",
        jpa_report::ReportFormat::Markdown => "markdown",
    }
}

/// `report.export` → 渲染 + 落工作区导出目录 + sha256 指纹。
fn report_export_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("report.export"), move |context, input| {
        let dataset_id = dataset_of(input, context)?;
        let format = format_of(input, context)?;
        let Some((kind, document)) = render_document(&service, dataset_id, format, input, context)?
        else {
            return Ok(Emission::inconclusive(
                "report_export",
                "本数据集类型没有对应的报告渲染器，导出无从落笔".to_string(),
                "导出的前提是能渲染；渲染不了就不写一个空文件充数".to_string(),
            )
            .into_output(input, context));
        };
        let extension = if matches!(format, jpa_report::ReportFormat::Json) {
            "json"
        } else {
            "md"
        };
        let dir = service.config().data_dir.join("skill-exports");
        // 文件名只取数据集标识（UUID 文本），不接受调用方给的字符串 ⇒ 无需再做
        // 路径穿越检查，`ask.path` 仍交给闸门按 §18.3 第 6 条复判。
        let file_name = format!("report-{dataset_id}-{kind}.{extension}");
        let path = dir.join(&file_name);
        std::fs::create_dir_all(&dir).map_err(|error| {
            reject(
                ToolErrorCode::ResourceLimitExceeded,
                format!("导出目录不可写：{error}"),
                input,
                context,
            )
        })?;
        std::fs::write(&path, document.as_bytes()).map_err(|error| {
            reject(
                ToolErrorCode::ResourceLimitExceeded,
                format!("报告写入失败：{error}"),
                input,
                context,
            )
        })?;
        let digest = jpa_agent_skill::manifest::sha256_hex(document.as_bytes());
        let mut emission = Emission::completed(
            "report_export",
            format!(
                "{} 域报告已导出到 {}（{} 字节）",
                kind,
                path.display(),
                document.len()
            ),
        );
        emission.with_product(&serde_json::json!({
            "dataset_id": dataset_id.to_string(),
            "domain": kind,
            "format": format_tag(format),
            "path": path.display().to_string(),
            "bytes": document.len(),
            "sha256": digest,
        }));
        emission.disclose(
            "导出文件写在工作区数据目录下，不受本调用回滚：删除由文件系统侧负责".to_string(),
        );
        Ok(emission.into_output(input, context))
    })
}

/// `analysis.exception` → `DiagnosisService::detect`（八域，未接线槽如实计入）。
fn analysis_exception_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("analysis.exception"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let dataset_id = dataset_of(input, context)?;
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        // 可比性是硬门输入（**R-80**）：要么声明可比、要么声明不可判定的原因，
        // 本层不替调用方选一个——替选就是把一个伪造的归因写进了报告。
        let comparability =
            match (
                argument(input, "comparability"),
                argument(input, "incomparable_because"),
            ) {
                (Some(_), Some(_)) => return Err(reject(
                    ToolErrorCode::InvalidInput,
                    "comparability 与 incomparable_because 只能给一个：已声明可比就不能再声明原因"
                        .to_string(),
                    input,
                    context,
                )),
                (Some(state), None) => Some(
                    jpa_application::parse_comparability("comparability", state).map_err(fail)?,
                ),
                (None, Some(reason)) => Some(jpa_application::ComparableState::Indeterminate(
                    jpa_application::parse_indeterminate_reason("incomparable_because", reason)
                        .map_err(fail)?,
                )),
                (None, None) => None,
            };
        let declared = comparability.ok_or_else(|| {
            reject(
                ToolErrorCode::InvalidInput,
                "缺可比性声明：给 comparability=direct|mapped，或给 incomparable_because=<原因>"
                    .to_string(),
                input,
                context,
            )
        })?;
        // 先建产物再接窗口：`window_of` 的「未声明窗口按全集」披露必须落在同一个
        // emission 上，另建一个就会把这条限制丢掉（限制丢了比没出数更糟）。
        let mut emission = Emission::completed("anomaly_detection", String::new());
        let window = window_of(input, context, &mut emission)?;
        let impact_share = parsed_argument::<f64>(input, context, "impact_share")?.unwrap_or(0.0);
        let freshness_budget_ms =
            parsed_argument::<i64>(input, context, "freshness_budget_ms")?.unwrap_or(0);
        // 对照侧（`jpa.performance-regression` 的 `dataset_id_b`）：两侧必须同口径各跑
        // 一次才有「回归」可谈。这里跑第二次而不是拿 A 的产物顶数——拿单侧结果说退化
        // 正是 §18.4 第 3 条禁的那类事。
        let dataset_b = dataset_arg(input, context, "dataset_id_b")?;
        let options_for =
            |side: jpa_kernel::DatasetId| -> Result<jpa_application::DetectOptions, ToolError> {
                Ok(jpa_application::DetectOptions {
                    dataset_id: side,
                    target: target_of(input, context, Some(side))?,
                    // 空域表 = 八域全跑；空绑定 = 信号槽全部按未接线计入 `unwired_slots`。
                    domains: Vec::new(),
                    bindings: Vec::new(),
                    window,
                    comparability: declared,
                    impact_share,
                    freshness_budget_ms,
                    persist: true,
                })
            };
        let report = diagnosis.detect(&options_for(dataset_id)?).map_err(fail)?;
        emission.summary = format!(
            "检测完成：{} 条异常（样本 {} 点，写入 {} 行）",
            report.detections, report.sample_count, report.rows_written
        );
        emission.with_product(&report);
        pass_through(&mut emission, &report.disclaimers);
        for (domain, reason) in &report.not_evaluated {
            emission.disclose(format!("域 {domain} 未评估：{reason}"));
        }
        for slot in report.unwired_slots {
            emission.disclose(format!(
                "信号槽 {slot} 未接线（缺口是一等输出，不是零检出）"
            ));
        }
        if let Some(side_b) = dataset_b {
            let compared = diagnosis.detect(&options_for(side_b)?).map_err(fail)?;
            emission.summary = format!("{}；对照侧 {} 条", emission.summary, compared.detections);
            emission.with_product(&compared);
            pass_through(&mut emission, &compared.disclaimers);
            if compared.partial || !compared.reads_as_clean {
                emission.status = ResultStatus::Partial;
            }
            emission.disclose(format!(
                "对照侧数据集 {side_b} 已按同一窗口与同一可比性声明各跑一次：两侧差值是回归候选的输入，\
                 本层不自行判定哪一侧是退化（判定住在 anomaly 管线与基线看板）"
            ));
        } else {
            emission.disclose(
                "未给 dataset_id_b：本轮只有单侧检测，不构成回归对照（对照需要两侧同口径各跑一次）"
                    .to_string(),
            );
        }
        if !report.reads_as_clean {
            emission.status = ResultStatus::Inconclusive;
            emission.disclose(format!(
                "本轮不可读成「无异常」（blocked={}，partial={}），结论上限 {}",
                report.blocked, report.partial, report.confidence_limit
            ));
        } else if report.partial {
            emission.status = ResultStatus::Partial;
        }
        emission.disclose(format!("结论置信度上限：{}", report.confidence_limit));
        Ok(emission.into_output(input, context))
    })
}

/// `analysis.root_cause` → `anomalies_for_target` + `explain_anomaly`。
fn analysis_root_cause_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("analysis.root_cause"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let dataset_id = dataset_of(input, context)?;
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        let target = target_of(input, context, Some(dataset_id))?;
        let anomalies = diagnosis.anomalies_for_target(&target).map_err(fail)?;
        let Some(anomaly) = anomalies.first() else {
            return Ok(Emission::inconclusive(
                "root_cause_report",
                "目标实体没有可解释的异常行".to_string(),
                format!(
                    "按 {} 查不到检测产出的异常；先跑 analysis.exception 才有解释链对象。\
                     「查不到」不是「没有异常」",
                    target.entity_id
                ),
            )
            .into_output(input, context));
        };
        let explanation = diagnosis
            .explain_anomaly(&anomaly.id)
            .map_err(fail)?
            .ok_or_else(|| {
                reject(
                    ToolErrorCode::TargetUnavailable,
                    format!("异常 {} 的解释链读不回来", anomaly.id),
                    input,
                    context,
                )
            })?;
        let mut emission = Emission::completed(
            "root_cause_report",
            format!(
                "异常 {} 的解释链已给出（目标 {} 条候选中取首条）",
                anomaly.id,
                anomalies.len()
            ),
        );
        emission.with_product(&explanation);
        if anomalies.len() > 1 {
            emission.disclose(format!(
                "目标共有 {} 条异常，本能力只解释首条（按落库顺序）；其余需要逐条调用",
                anomalies.len()
            ));
        }
        emission.disclose(
            "根因结论是「假设 + 支持/矛盾证据 + 强度上限」三件套，不是单点因果断言（**O6**）"
                .to_string(),
        );
        Ok(emission.into_output(input, context))
    })
}

/// `investigation.create` → `DiagnosisService::analyze`（真落库，会话可被 extend 读回）。
fn investigation_create_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("investigation.create"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let dataset_id = dataset_of(input, context)?;
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        // 问题陈述是 §4.1 的必填项，且是症状分类的唯一入口：本层不替调用方编一句。
        let problem_statement = argument(input, "problem_statement")
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                reject(
                    ToolErrorCode::InvalidInput,
                    "investigation.create 需要 problem_statement（问题陈述由调用方交代）"
                        .to_string(),
                    input,
                    context,
                )
            })?;
        let scope_text = argument(input, "scope").ok_or_else(|| {
            reject(
                ToolErrorCode::InvalidInput,
                "investigation.create 需要 scope（§4.3 六档；退化档由服务侧带告警，本层不选档）"
                    .to_string(),
                input,
                context,
            )
        })?;
        let scope = jpa_application::parse_target_scope("scope", scope_text).map_err(fail)?;
        let symptom = match argument(input, "symptom") {
            Some(text) => {
                Some(jpa_application::parse_symptom_class("symptom", text).map_err(fail)?)
            }
            None => None,
        };
        let target = target_of(input, context, Some(dataset_id))?;
        let mut emission = Emission::completed("root_cause_analysis", String::new());
        let window = window_of(input, context, &mut emission)?;
        // 把目标已有的异常接进来当触发症状（§7.7 记为 `CORRELATED_WITH`，不是支持证据）。
        let anomaly_refs = diagnosis
            .anomalies_for_target(&target)
            .unwrap_or_default()
            .into_iter()
            .map(|anomaly| anomaly.id)
            .collect::<Vec<_>>();
        let data_quality = match argument(input, "data_quality") {
            Some(text) => {
                jpa_application::parse_quality_state("data_quality", text).map_err(fail)?
            }
            None => jpa_application::QualityState::default(),
        };
        let report = diagnosis
            .analyze(&jpa_application::AnalyzeOptions {
                // 会话身份取本次 Skill 调用的幂等键：同一次调用内 create 与 extend 共用，
                // 跨调用不共用（否则第二次调查会读回第一次的假设清单）。
                session_id: session_id_of(context.request_id()),
                target: target.clone(),
                scope,
                problem_statement,
                symptom,
                // Skill 不开放症状嗅探：Agent 递进来的「已分析产物路径」本身就是
                // 一个需要权限判定的文件读取面，而本 Skill 的输入只有实体与文本。
                sniff_symptom: false,
                sniff_inputs: Vec::new(),
                window,
                baseline: None,
                anomaly_refs,
                evidence_refs: Vec::new(),
                clock_source: None,
                environment: None,
                workload: None,
                application_version: None,
                data_quality,
                constraints: None,
                pid: 0,
                production: false,
                persist: true,
            })
            .map_err(fail)?;
        emission.summary = format!(
            "根因调查会话已建立并落库（假设 {} 条，结论档 {}，写入 {} 行）",
            report.hypotheses, report.status, report.rows_written
        );
        emission.with_product(&report);
        pass_through(&mut emission, &report.limitations);
        pass_through(&mut emission, &report.gaps);
        pass_through(&mut emission, &report.disclaimers);
        Ok(emission.into_output(input, context))
    })
}

/// `investigation.extend` → `hypotheses_for_session`（与 create 经真实库串联）。
fn investigation_extend_capability(
    service: Arc<jpa_application::ApplicationService>,
) -> ServiceCapability {
    ServiceCapability::new(spec("investigation.extend"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        // 没显式给 session_id 就用本次调用的幂等键——这正是 create 写入的那个值，
        // 于是「同一调用内先建后读」在数据库层面成立，不是内存里传个句柄。
        let session_id = argument(input, "session_id")
            .map(str::to_string)
            .unwrap_or_else(|| session_id_of(context.request_id()));
        let hypotheses = diagnosis
            .hypotheses_for_session(&session_id)
            .map_err(fail)?;
        let mut emission = if hypotheses.is_empty() {
            Emission::inconclusive(
                "hypothesis_list",
                format!("会话 {session_id} 没有已落库的假设"),
                "读回为空有两种事实：会话不存在，或存在但没生成假设。本层不猜是哪一种——\
                 要区分请先跑 investigation.create"
                    .to_string(),
            )
        } else {
            Emission::completed(
                "hypothesis_list",
                format!("会话 {session_id} 读回 {} 条假设", hypotheses.len()),
            )
        };
        emission.with_product(&hypotheses);
        Ok(emission.into_output(input, context))
    })
}

/// 基线类能力的目标标识（`target_id`，缺省回落到本数据集的归属实体）。
fn baseline_target(
    input: &CapabilityInput,
    context: &ExecutionContext,
    emission: &mut Emission,
) -> Result<String, ToolError> {
    if let Some(target_id) = argument(input, "target_id") {
        return Ok(target_id.to_string());
    }
    let dataset_id = input.context.dataset_id.clone().ok_or_else(|| {
        reject(
            ToolErrorCode::InvalidInput,
            "既没给 target_id 也没有 dataset_id，基线查询无法定位目标".to_string(),
            input,
            context,
        )
    })?;
    emission.disclose(format!(
        "未声明 target_id，按数据集归属实体 {dataset_id} 查询（本层不做无目标的全表扫）"
    ));
    Ok(dataset_id)
}

/// `test.inspect` → `DiagnosisService::list_baselines`。
fn test_inspect_capability(service: Arc<jpa_application::ApplicationService>) -> ServiceCapability {
    ServiceCapability::new(spec("test.inspect"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        let mut emission = Emission::completed("baseline_inventory", String::new());
        let target_id = baseline_target(input, context, &mut emission)?;
        let baselines = diagnosis.list_baselines(&target_id).map_err(fail)?;
        emission.summary = format!("目标 {target_id} 的基线行：{} 条", baselines.len());
        emission.with_product(&baselines);
        if baselines.is_empty() {
            emission.disclose(format!(
                "目标 {target_id} 尚无基线行：这是「未定界」，不是「性能没有退化」"
            ));
        }
        Ok(emission.into_output(input, context))
    })
}

/// `test.compare` → `DiagnosisService::baseline_board`。
fn test_compare_capability(service: Arc<jpa_application::ApplicationService>) -> ServiceCapability {
    ServiceCapability::new(spec("test.compare"), move |context, input| {
        let fail = |error| service_error(error, input, context);
        let diagnosis = jpa_application::DiagnosisService::from_service(&service).map_err(fail)?;
        let mut emission = Emission::completed("baseline_board", String::new());
        let target_id = baseline_target(input, context, &mut emission)?;
        let board = diagnosis.baseline_board(&target_id).map_err(fail)?;
        emission.summary = format!(
            "基线看板已出（{} 行，可定界 {} 行，结论上限 {}）",
            board.rows.len(),
            board.rows.iter().filter(|row| row.can_bound).count(),
            board.confidence_limit
        );
        emission.with_product(&board);
        pass_through(&mut emission, &board.disclaimers);
        if board.partial {
            emission.status = ResultStatus::Partial;
        }
        Ok(emission.into_output(input, context))
    })
}

/// 编译期钉住：`ServiceCapability` 必须能被路由器跨线程持有。
const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}
    let _ = assert_send_sync::<ServiceCapability>;
};
