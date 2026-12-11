//! CPU Profile IR 记录 → 领域对象的规范化映射（WP-P4-001 / WP-P4-002，计划 §Stage 2）。
//!
//! # 为什么映射住在这里而不是解析器
//!
//! `JPA-07-004` §5.1 明令「解析层不得依赖 `domain`」，`parser-profile` 只交 IR 批次；
//! 而 `JPA-02-003` §18 的采样语义约束是领域侧契约。两侧的唯一交集就是本层——
//! 它与 [`super::jfr`]、[`super::gc_log`] 并列，是「IR → 领域」的第三个来源映射。
//!
//! # 多来源、一契约（WP-P4-001 的收敛点）
//!
//! [`super::jfr`] 的 `:335-347` 早已在做 `jdk.ExecutionSample → Sample`。如果本模块
//! 再写一遍 `Sample::new(..)` + 逐字段赋值，就会出现**两套 `Sample` 构造规则**：
//! 一侧改了归属判定、另一侧忘改，是这类分叉最典型的后果。因此 [`sample_from_parts`]
//! 是两条来源唯一的 `Sample` 构造入口，它把 §18.5-4「无法归属必须
//! thread_reference=None」做成了**返回 `None` 的硬门**——用签名堵，不用注释堵。
//! [`super::jfr`] 的 `sample()` 现在也走这个入口。
//!
//! 栈身份同样收敛：[`stack_uuid_of`] 是 `(recording, 采集侧栈标识) → StackId` 的唯一
//! 派生式，样本的 `stack_reference` 与栈对象的 `stack_id` 由同一行代码算出，
//! 「样本引用了不存在的栈」在这种构造下不可能发生。
//!
//! # 三条不臆造纪律（逐条对应 JPA-02-003）
//!
//! 1. **不臆造时间**（§8.3 第 6/7 项，与 `td_issue::MISSING_DUMP_TIME` 同口径）：
//!    collapsed 导出物不含采集起止时间与采样间隔，`start_time` 落
//!    [`jfr::unknown_timestamp`] 而不是文件 mtime——把一个不存在的时刻解释成 UTC
//!    或本机墙钟，比「没有时间」更糟。
//! 2. **不臆造线程身份**（§8.1 末段、§18.5-4）：`-t` 前缀给的是**线程名**，而
//!    `ThreadReference::is_attributable()` 要求 JVM/OS 线程身份，名字不配。因此
//!    collapsed 样本一律 `attribution = UNATTRIBUTED` + `thread_reference = None`；
//!    即使 IR 写着 `thread_attribution = DIRECT`，只要载荷里没有身份字段，本层
//!    也不把名字包装成身份（无证据的声明按不满足处理）。线程名原文无损留在 IR
//!    的 `thread_hint` 字段里，展示层按 `record_id` 回指。
//! 3. **不臆造语义**（§8.4、§18.3-5）：权重语义由「声明的单位 × 声明的 Profile 类型」
//!    查表得出，**不看字段名**；两者任一未声明即落 `WeightSemantics::Unknown`，
//!    于是 `SampleWeight::is_valid()` 为假、`Sample::is_well_formed()` 为假——
//!    样本保留不丢，但下游聚合会拒绝与任何权重相加，正是 §13.4 第 2 条要的行为。
//!
//! # 落库形态
//!
//! - `ProfileSession` → `profile_session`（`EntityMapping` 已存在于 `entity_store.rs:760`）；
//!   但只在调用方**给了** JVM 实例时才落——`ProfileSession.target_runtime_id` 是必填项，
//!   文件形态的 collapsed 里没有 JVM 身份，拿派生 UUID 充数等于臆造一个运行时身份
//! - `Sample` → `profile_sample_index`（同上 `:801`，WP-P4 补了 `recording_id` 列）
//! - `Stack` → `stack_trace`（[`super::EntityMapping for Stack`]，WP-P4-001 收口时接上）：
//!   `jpa cpu analyze --dataset` 要拿栈才能建火焰图与 inclusive 树，不落库就只能在
//!   内存里重建——那条路等于把 P4 的真实数据验收变成只有合成数据
//! - `Frame` → **不落单实体行**：随 `stack_trace` 行的 `metadata_json` 整体落库（帧数量级
//!   比栈大一个量级，逐帧建行不给任何查询能力）；`stack_frame` 表的列式接入属 P5
//! - `Recording` → 43 张表内**没有** `profile_recording`（见 `storage/sqlite/migration.rs`
//!   的表清单），故本层构造完整 §5.3 九项对象并保证 serde 往返无损，落库通道缺失
//!   登记为已知限制；不为此新增 `EntityMapping`——[`super`] 的映射表数与
//!   `WP-P2 README` 证据清单是锁死的对账基线（`architecture_guard` 逐条数过）
//! - 未识别行（`LOG_LINE`）→ `data_quality`，复用 [`UnsupportedRecord`] 落库形态，
//!   code 与 JFR/GC 各自独立，统计「未归类」时三个来源可分

use jpa_data_format::{
    classify_frame, profile_record_type as record_type, ChainOrder, DeclaredProfileType,
    FrameBasis, FrameKind, ParsedPayload, ParsedRecord, ProfileSamplePayload,
};
use jpa_domain::ids::{ProfileSessionId, RecordingId, SampleId, StackId};
use jpa_domain::profile::{
    DataStatus, Frame, FrameOrigin, FrameProvenance, FrameType, JavaFrameIdentity,
    NativeFrameIdentity, ProfileSession, ProfileType, Recording, Sample, SampleInterval,
    SampleType, SampleWeight, Stack, StackStatus, SymbolizationStatus, ThreadAttribution,
    ThreadReference, WeightSemantics, WeightUnit,
};
use jpa_kernel::{DataSourceId, JvmInstanceId, QualityState, Timestamp, WorkspaceId};

use super::jfr;
use super::UnsupportedRecord;

/// 内容派生的命名空间盐：会话 / 录制 / 栈不得撞出同一个 UUID。
const SALT_SESSION: &str = "jpa:profile:session";
const SALT_RECORDING: &str = "jpa:profile:recording";
const SALT_STACK: &str = "jpa:profile:stack";
/// 与 [`jfr`] **共用**同一把盐：两条来源的样本身份由同一条派生式产出，
/// 「同一行原始记录」在两侧必须是同一个 `SampleId`（作用域前缀见 [`sample`]）。
const SALT_SAMPLE: &str = "jpa:jfr:sample";

/// 映射自身的版本（写进落库行的 `transformation_version`）。
pub const MAPPING_VERSION: &str = "profile-normalize/1";

/// 审计身份（`data_quality.detection_method` 前缀），必须带 WP 号。
pub const DETECTOR: &str = "WP-P4-001 entity_store::profile 映射表";

/// 未归类行的 code（与 `JFR_EVENT_NOT_NORMALIZED`、GC 侧互不侵占）。
pub const CODE_UNMAPPED: &str = "PROFILE_RECORD_NOT_MAPPED";
/// 权重不可相加的 code。
pub const CODE_WEIGHT_NOT_SUMMABLE: &str = "PROFILE_WEIGHT_NOT_SUMMABLE";
/// 构造守门拒绝的 code。
pub const CODE_CONSTRUCTION_REFUSED: &str = "PROFILE_SAMPLE_CONSTRUCTION_REFUSED";

/// collapsed 里表示「栈被截断」的常见占位帧原文（§7.6 要求截断可表达）。
const TRUNCATION_MARKERS: [&str; 3] = ["...", "[truncated]", "<truncated>"];

/// 一次映射所需的上下文（同一份资产复用一份）。
///
/// `session_id` / `recording_id` 由**资产号内容派生**（同一文件重导入落回同一身份），
/// `target_runtime_id` 由调用方（数据集层）给出——本层不从文件内容猜 JVM 身份，
/// 与 [`jfr`] 的「不臆造身份」裁定同一条理由。
#[derive(Debug, Clone)]
pub struct ProfileContext {
    /// 工作区
    pub workspace_id: WorkspaceId,
    /// 数据源身份
    pub source_id: DataSourceId,
    /// 原始载体的定位 URI
    pub asset_uri: String,
    /// 归属 Session
    pub session_id: ProfileSessionId,
    /// 归属 Recording
    pub recording_id: RecordingId,
    /// 目标 JVM 实例（`ProfileSession` 必填，故由调用方给定）。
    ///
    /// `None` = 调用方没确认运行时身份，此时本层**不产出** `ProfileSession`：
    /// 拿内容派生的 UUID 冒充 JVM 实例，会让「这个会话属于哪个 JVM」变成一个看
    /// 起来成立、实际无据的断言（与 [`jfr`] 的「不臆造身份」同一条裁定）。
    pub target_runtime_id: Option<JvmInstanceId>,
    /// 调用方声明的 Profile 类型（`Unknown` = 未声明，**不**默认 CPU）
    pub profile_type: ProfileType,
    /// 采集器及版本（缺省用解析器写进 SESSION 的原文）
    pub collector: Option<String>,
}

impl ProfileContext {
    /// 以一次导入的资产身份构造上下文（未声明 Profile 类型）。
    #[must_use]
    pub fn for_asset(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        asset_uri: impl Into<String>,
        asset_id: &str,
        target_runtime_id: JvmInstanceId,
    ) -> Self {
        Self {
            workspace_id,
            source_id,
            asset_uri: asset_uri.into(),
            session_id: ProfileSessionId::from_uuid(jfr::derived_uuid(SALT_SESSION, asset_id)),
            recording_id: RecordingId::from_uuid(jfr::derived_uuid(SALT_RECORDING, asset_id)),
            target_runtime_id: Some(target_runtime_id),
            profile_type: ProfileType::Unknown,
            collector: None,
        }
    }

    /// 以一次导入的资产身份构造上下文，**不声明** JVM 实例归属（文件形态的入口）。
    ///
    /// 与 [`ProfileContext::for_asset`] 的区别只在 `target_runtime_id`：导入一个
    /// `.collapsed` 时没有任何证据能确定它属于哪个 JVM 实例，而会话表必填这一项，
    /// 所以本入口会少一条 `ProfileSession` 投影（样本与栈不受影响）。
    #[must_use]
    pub fn for_unattributed_asset(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        asset_uri: impl Into<String>,
        asset_id: &str,
    ) -> Self {
        Self {
            workspace_id,
            source_id,
            asset_uri: asset_uri.into(),
            session_id: ProfileSessionId::from_uuid(jfr::derived_uuid(SALT_SESSION, asset_id)),
            recording_id: RecordingId::from_uuid(jfr::derived_uuid(SALT_RECORDING, asset_id)),
            target_runtime_id: None,
            profile_type: ProfileType::Unknown,
            collector: None,
        }
    }

    /// 补上调用方声明的 Profile 类型（`--profile-type cpu|wall` 一类入口）。
    #[must_use]
    pub fn with_profile_type(mut self, profile_type: ProfileType) -> Self {
        self.profile_type = profile_type;
        self
    }

    /// 补上采集器标识。
    #[must_use]
    pub fn with_collector(mut self, collector: impl Into<String>) -> Self {
        self.collector = Some(collector.into());
        self
    }
}

/// 一条 Profile IR 记录的映射结果。
///
/// 尺寸说明（与同层 [`super::gc_log::NormalizedGc`] 同口径）：`Sample` / `Recording` 两个
/// 变体都不装箱——装箱只会把一次额外分配塞进每一条记录的主路径，而调用方拿到产出
/// 后马上落库并丢弃，无收益。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum NormalizedProfile {
    /// 落 `profile_session`
    Session(ProfileSession),
    /// §5.3 九项完整的 Recording（落库通道缺失，见模块头）
    Recording(Recording),
    /// §7.1 九属性完整的 Stack（走批量通道，见模块头）
    Stack(Stack),
    /// 落 `profile_sample_index`
    Sample(Sample),
    /// 落 `data_quality` 的显式表态（未归类行、权重不合格、构造被守门拒绝）
    Quality(UnsupportedRecord),
}

/// 映射一条 Profile IR 记录。
///
/// 返回 `Vec` 而不是 `Option`：一条语义不合格但事实存在的记录**既要入账**（样本本身
/// 是真数据）**又要落一行质量**（为什么它不能参与求和）。只回一个值就会逼调用方
/// 在「丢数据」和「丢原因」之间二选一，两个都不接受。非 Profile 载体返回空表。
#[must_use]
pub fn normalize(record: &ParsedRecord, ctx: &ProfileContext) -> Vec<NormalizedProfile> {
    match record.record_type.as_str() {
        record_type::PROFILE_SESSION => session(record, ctx)
            .map(NormalizedProfile::Session)
            .into_iter()
            .collect(),
        record_type::PROFILE_RECORDING => {
            vec![NormalizedProfile::Recording(recording(record, ctx))]
        }
        record_type::PROFILE_STACK_TRACE => stack(record, ctx).into_iter().collect(),
        record_type::PROFILE_SAMPLE => sample(record, ctx),
        record_type::LOG_LINE => vec![NormalizedProfile::Quality(unsupported(
            record,
            "unparsed-line",
            CODE_UNMAPPED,
            format!(
                "该行不符合 collapsed 结构，已按原文保留：{}",
                record
                    .payload
                    .field("text")
                    .or_else(|| record.payload.field("raw"))
                    .unwrap_or("<无原文>")
                    .trim()
            ),
        ))],
        _ => Vec::new(),
    }
}

/// 计划 §8.3 十二个解析项在本层的落位（供验收逐条覆盖）。
#[must_use]
pub const fn planned_projections() -> [(&'static str, &'static str); 12] {
    [
        ("Session", "profile_session"),
        ("Recording", "Recording 对象（表缺失，登记限制）"),
        ("Sample", "profile_sample_index"),
        ("Sample Weight", "Sample.weight + weight_of 查表"),
        ("Sample Type", "Sample.sample_type（未声明→UNKNOWN）"),
        (
            "Sampling Interval",
            "不构造：collapsed 不含间隔（§8.3 第 6 项）",
        ),
        (
            "Thread",
            "attribution=UNATTRIBUTED（IR 无身份字段，名字不作身份，§8.1）",
        ),
        ("Stack", "Stack 对象 + stack_reference 收敛"),
        ("Frame", "Frame.frame_index 顺序保真"),
        ("Native Frame", "FrameType::NATIVE_FRAME + native_identity"),
        ("Java Frame", "FrameType::METHOD_FRAME + java_identity"),
        ("Inline Frame", "FrameProvenance::RECOVERED_INLINE_FRAME"),
    ]
}

// --------------------------------------------------------------------------------------
// Session / Recording
// --------------------------------------------------------------------------------------

fn session(record: &ParsedRecord, ctx: &ProfileContext) -> Option<ProfileSession> {
    let declared = record
        .payload
        .field("profile_type")
        .and_then(DeclaredProfileType::parse)
        .map(profile_type_of)
        .unwrap_or(ctx.profile_type);
    let mut built = ProfileSession::new(
        ctx.session_id,
        ctx.target_runtime_id?,
        declared,
        jfr::unknown_timestamp(),
    );
    // 生命周期状态**不猜**：collapsed 是导出物，Created/Running/Completed 都不可观测，
    // 写 Completed 等于替采集器宣布「这次采集正常结束了」，而 `ProfileSession::new`
    // 的缺省值 `Created` 同样是一条没依据的断言，因此一并改回 `Unknown`。
    // 完整性由 `Recording.data_status` 一侧表达（那里有 IR 质量记录可依据）。
    built.session_status = jpa_domain::profile::SessionStatus::Unknown;
    Some(built)
}

fn recording(record: &ParsedRecord, ctx: &ProfileContext) -> Recording {
    let collector = ctx
        .collector
        .clone()
        .or_else(|| record.payload.field("collector").map(str::to_string))
        .unwrap_or_else(|| "async-profiler (collapsed export)".to_string());
    let mut built = Recording::new(ctx.recording_id, ctx.session_id, collector);
    built.format = jpa_kernel::SourceKind::PerfSample;
    built.profile_type = record
        .payload
        .field("profile_type")
        .and_then(DeclaredProfileType::parse)
        .map(profile_type_of)
        .unwrap_or(ctx.profile_type);
    // 「采集参数」在 collapsed 里唯一可复述的事实就是这几项声明，原文成对落库；
    // 不写 `interval=10ms` 这种文件里根本没有的参数（§8.3 第 7 项只能来自外部声明）
    built.parameters = [
        "profile_type",
        "weight_unit",
        "chain_order",
        "thread_prefix_declared",
        "sampling_interval_declared",
    ]
    .iter()
    .filter_map(|key| {
        record
            .payload
            .field(key)
            .map(|value| format!("{key}={value}"))
    })
    .collect();
    // 原始频率需要采样周期才能换算，collapsed 两者都不带 → 不填而不是猜一个
    built.original_frequency_hz = None;
    built.time_range = None;
    built.data_status = if record.quality.has_blocking_issue() {
        DataStatus::Unusable
    } else if record.is_partial() {
        DataStatus::Partial
    } else {
        DataStatus::Complete
    };
    built.parse_status = jfr::quality_of(record);
    built
}

/// 声明标签 → 领域 Profile 类型（唯一一张表，JFR 与 collapsed 共用口径）。
#[must_use]
pub const fn profile_type_of(declared: DeclaredProfileType) -> ProfileType {
    match declared {
        DeclaredProfileType::Cpu => ProfileType::CpuSampling,
        DeclaredProfileType::Wall => ProfileType::WallClockSampling,
        DeclaredProfileType::Allocation => ProfileType::AllocationSampling,
        DeclaredProfileType::Lock => ProfileType::LockContentionSampling,
        DeclaredProfileType::Undeclared => ProfileType::Unknown,
    }
}

// --------------------------------------------------------------------------------------
// Stack / Frame
// --------------------------------------------------------------------------------------

/// `(recording, 采集侧栈标识) → StackId` 的唯一派生式（栈行与样本共用）。
#[must_use]
pub fn stack_uuid_of(recording_id: RecordingId, stack_key: &str) -> StackId {
    StackId::from_uuid(jfr::derived_uuid(
        SALT_STACK,
        &format!("{recording_id}:{stack_key}"),
    ))
}

fn stack(record: &ParsedRecord, ctx: &ProfileContext) -> Option<NormalizedProfile> {
    let key = record.payload.field("stack_id")?.to_string();
    let declared_depth = record
        .payload
        .field("depth")
        .and_then(|text| text.parse::<u32>().ok());
    // collapsed 恒为 ROOT_FIRST；出现 LEAF_FIRST 说明上游换了形状，倒序后才符合
    // `Stack` 的 frame_index 语义（§18.4-1 顺序必须明确）
    let leaf_first = record
        .payload
        .field("chain_order")
        .is_some_and(|text| text == ChainOrder::LeafFirst.label());
    let mut frames: Vec<String> = Vec::new();
    for index in 0.. {
        match record.payload.field(&format!("frame[{index}]")) {
            Some(text) => frames.push(text.to_string()),
            None => break,
        }
    }
    if frames.is_empty() {
        return None;
    }
    if leaf_first {
        frames.reverse();
    }
    let stack_id = stack_uuid_of(ctx.recording_id, &key);
    let id_text = stack_id.to_string();
    let mut built = Stack::new(stack_id, ctx.recording_id, 0);
    for (position, text) in frames.iter().enumerate() {
        built.push_frame(frame_from_text(&id_text, text, position as u32));
    }
    // 截断时保留原始深度：与 `frames.len()` 相同就留 `None`（§7.1 第 6 项不是冗余列）
    built.stack_depth = declared_depth.filter(|depth| *depth as usize != built.frames.len());
    let unknown = record
        .payload
        .field("frame_unknown")
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or(0);
    let truncated = frames
        .iter()
        .any(|text| TRUNCATION_MARKERS.contains(&text.trim()));
    let (status, reason) = if truncated {
        (
            StackStatus::Truncated,
            Some("栈内出现截断占位帧，原始深度见 stack_depth（§7.6）".to_string()),
        )
    } else if unknown as usize == built.frames.len() {
        (
            StackStatus::UnwindFailed,
            Some("栈内所有帧形态不可判定（裸词帧），展开结果不可信".to_string()),
        )
    } else if unknown > 0 {
        (
            StackStatus::Partial,
            Some(format!(
                "栈内 {unknown} 帧形态不可判定，其余帧按采集器原文保留"
            )),
        )
    } else {
        (StackStatus::Complete, None)
    };
    built.stack_status = status;
    built.truncation_reason = reason;
    built.symbolization_status = if unknown > 0 {
        SymbolizationStatus::Partial
    } else {
        SymbolizationStatus::Resolved
    };
    Some(NormalizedProfile::Stack(built))
}

/// 一帧原文 → 领域 [`Frame`]（形态证据的唯一落点）。
///
/// 判定完全复用 [`jpa_data_format::classify_frame`]（`parser-profile/src/frames.rs`），
/// 本函数**不重做分类**，只把分类结果映射到 §7.2/§7.3/§7.5 的三组枚举上。
#[must_use]
pub fn frame_from_text(stack_id: &str, text: &str, index: u32) -> Frame {
    let evidence = classify_frame(text);
    let frame_type = match evidence.kind {
        FrameKind::Java | FrameKind::Inline => FrameType::MethodFrame,
        FrameKind::Native => FrameType::NativeFrame,
        FrameKind::Kernel => FrameType::KernelFrame,
        FrameKind::Unknown => FrameType::UnknownFrame,
    };
    let mut frame = Frame::new(format!("{stack_id}#{index}"), index, frame_type);
    frame.symbol_name = Some(text.to_string());
    frame.inline_status = match evidence.kind {
        // `inline.` 前缀是采集器明确标注的 JIT 内联帧（§7.5 第二类，仍算观测）
        FrameKind::Inline => FrameProvenance::RecoveredInlineFrame,
        // 形态靠命名约定推断时：帧的存在是观测，**类型**是推断，按保守档记
        _ if evidence.basis() == FrameBasis::NamingConvention => FrameProvenance::InferredCall,
        _ => FrameProvenance::ObservedMachineFrame,
    };
    frame.frame_origin = match evidence.kind {
        FrameKind::Java | FrameKind::Inline => FrameOrigin::Jvm,
        FrameKind::Native => FrameOrigin::Native,
        FrameKind::Kernel => FrameOrigin::Kernel,
        FrameKind::Unknown => FrameOrigin::Unknown,
    };
    match evidence.kind {
        FrameKind::Java | FrameKind::Inline => {
            frame.symbolization_status = SymbolizationStatus::NotApplicable;
            let (class_name, method_name) = split_java_symbol(text);
            // collapsed 只有符号文本：descriptor / ClassLoader / class version /
            // Code Location 一律不填。于是 `JavaFrameIdentity::is_name_only()` 为真、
            // `Frame::identity_is_admissible()` 为假——这正是 §7.4 要的结论，
            // WP-P4-010 据此把该帧计入 Unresolved，而不是冒充可用身份。
            frame.java_identity = Some(JavaFrameIdentity {
                class_identity: None,
                class_loader_identity: None,
                class_name,
                method_name,
                method_descriptor: None,
                class_version: None,
                code_location: None,
                symbolization: SymbolizationStatus::NotApplicable,
            });
            frame.method_reference = Some(format!("method:{}", text.trim()));
        }
        FrameKind::Native | FrameKind::Kernel => {
            frame.symbolization_status = SymbolizationStatus::Partial;
            frame.native_identity = Some(NativeFrameIdentity {
                module: native_module(text, evidence.kind),
                symbol_name: Some(strip_marker(text).to_string()),
                build_id: None,
                instruction_offset: None,
                symbol_file: None,
                symbolization: SymbolizationStatus::Partial,
            });
        }
        FrameKind::Unknown => {
            // 裸词帧：既没证据说它是 Java，也没证据说它是 native → 不猜，标失败
            frame.symbolization_status = SymbolizationStatus::Failed;
        }
    }
    frame
}

/// `java.util.HashMap.get` / `java/lang/Thread.run` → (类名, 方法名)。
fn split_java_symbol(text: &str) -> (Option<String>, Option<String>) {
    let body = strip_marker(text).trim();
    let separator = body.rfind('.').or_else(|| body.rfind('/'));
    match separator {
        Some(at) if at + 1 < body.len() => (
            Some(body[..at].to_string()),
            Some(body[at + 1..].to_string()),
        ),
        _ => (Some(body.to_string()), None),
    }
}

/// 去掉采集器形态前缀/包裹符，得到可展示的符号原文。
fn strip_marker(text: &str) -> &str {
    let trimmed = text.trim();
    for marker in ["inline.", "native.", "kernel."] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return rest;
        }
    }
    trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed)
}

/// native/kernel 帧的模块名（`libfoo.so!bar`、`kernel.x` 这类才给，否则 `None`）。
fn native_module(text: &str, kind: FrameKind) -> Option<String> {
    let body = strip_marker(text);
    if let Some((module, _)) = body.split_once('!') {
        return Some(module.to_string());
    }
    if matches!(kind, FrameKind::Kernel) {
        return Some("kernel".to_string());
    }
    body.split_once('(')
        .map(|(module, _)| format!("{module}.so"))
        .filter(|module| module != ".so")
}

// --------------------------------------------------------------------------------------
// Sample
// --------------------------------------------------------------------------------------

fn sample(record: &ParsedRecord, ctx: &ProfileContext) -> Vec<NormalizedProfile> {
    let ParsedPayload::ProfileSample(payload) = &record.payload else {
        return vec![NormalizedProfile::Quality(unsupported(
            record,
            "payload-shape",
            CODE_UNMAPPED,
            format!(
                "{} 的载荷不是 ProfileSample，本层无法构造样本",
                record.record_type
            ),
        ))];
    };
    let declared_type = sample_profile_type(payload, ctx);
    let (weight, reason) = weight_of(
        payload.weight,
        payload.weight_unit.as_deref(),
        declared_type,
    );
    let sample_type = match declared_type {
        Some(ProfileType::CpuSampling) => SampleType::CpuSample,
        Some(ProfileType::WallClockSampling) => SampleType::WallClockSample,
        Some(ProfileType::AllocationSampling) => SampleType::AllocationSample,
        Some(ProfileType::LockContentionSampling) => SampleType::LockContentionSample,
        _ => SampleType::Unknown,
    };
    let stack_reference = payload
        .stack_id
        .as_deref()
        .map(|key| stack_uuid_of(ctx.recording_id, key));
    // §8.1 末段 + §18.5-4：collapsed 的载荷只有线程**名**（`thread_hint`），而
    // `ThreadAttribution::Direct` 要求 `thread_reference` 具备可归属身份。名字不配，
    // 因此恒为 `Unattributed` + `None`——包括 IR 写着 `DIRECT` 但没有身份字段的情形
    // （无证据的声明按不满足处理，不把名字包装成身份）。
    // [`sample_from_parts`] 的硬门仍在：将来载荷添了真身份字段，归属与引用不一致会被
    // 直接拒绝，不会静默放行。
    // 身份 = 盐 + Recording 作用域 + 行内种子。三段缺一都会出事：
    // - 不带 Recording：collapsed 解析器不写 `file_id`，`identity_seed` 会退化到
    //   `record_id`（「第 1 行」），两份不同文件的同行会撞出同一个 `SampleId`，
    //   `EntityStore::put` 是整行替换——后一个数据集的导入会惔掉前一个的样本行，
    //   `--dataset` 取回的条数比导入声称的少而计数照旧（现网靠
    //   `dataset_attribution_keeps_two_collapsed_imports_apart` 钉住）；
    // - 不带内容派生而用随机 UUID：同一文件重导入落回不同身份，幂等重导入（§13.3）失效。
    // [`jfr::derived_uuid`] 本身仍与 [`jfr`] 共用同一把盐：派生式只有一条。
    let built = sample_from_parts(
        SampleId::from_uuid(jfr::derived_uuid(
            SALT_SAMPLE,
            &format!("{}\u{1}{}", ctx.recording_id, jfr::identity_seed(record)),
        )),
        ctx.recording_id,
        // collapsed 每行是「一条唯一栈 + 一个权重」，不带逐样本时刻
        jfr::unknown_timestamp(),
        weight,
        format!("collapsed:{}", payload.sample_type),
        sample_type,
        ThreadAttribution::Unattributed,
        None,
        stack_reference,
        None,
        record.record_id.clone(),
        jfr::quality_of(record),
    );
    let mut out = Vec::new();
    match built {
        // 权重列本身缺失/非法：没有任何可信数值可入账，落质量行而不是造一个 0 值样本
        _ if payload.weight.is_none() => out.push(NormalizedProfile::Quality(unsupported(
            record,
            "weight-semantics",
            CODE_WEIGHT_NOT_SUMMABLE,
            reason.unwrap_or_else(|| "权重列不可解析".to_string()),
        ))),
        Some(sample) => {
            out.push(NormalizedProfile::Sample(sample));
            // 数值真实但语义不合格：样本入账（不丢数据）+ 质量行（说明它为何
            // 不能被求和），两行共用同一个 record_id 便于对账
            if let Some(reason) = reason {
                out.push(NormalizedProfile::Quality(unsupported(
                    record,
                    "weight-semantics",
                    CODE_WEIGHT_NOT_SUMMABLE,
                    reason,
                )));
            }
        }
        None => out.push(NormalizedProfile::Quality(unsupported(
            record,
            "construction",
            CODE_CONSTRUCTION_REFUSED,
            "Sample 构造守门拒绝（归属与线程引用不一致，或原事件类型为空）".to_string(),
        ))),
    }
    out
}

/// 样本的 Profile 类型：记录自身的声明优先，未声明时回退到调用方声明的上下文。
///
/// 与 [`session`] 同一口径——否则会出现「会话说是 CPU 采样、样本说没说过」两套事实，
/// 于是 `AggregationContext::may_sum_with` 把同一次导入的样本判成不可相加。
///
/// 但不能对**读不懂的**声明文本也回退：那等于把一个不认识的字串当成 CPU 采样，
/// 正是 §8.4 禁止的「默认成 CPU」。识别不了的留 `None`，由 [`weight_of`] 落一行未决表态。
fn sample_profile_type(
    payload: &ProfileSamplePayload,
    ctx: &ProfileContext,
) -> Option<ProfileType> {
    let text = payload.sample_type.trim();
    if let Some(declared) = DeclaredProfileType::parse(text) {
        return Some(profile_type_of(declared));
    }
    if text.is_empty() || text.eq_ignore_ascii_case(DeclaredProfileType::Undeclared.label()) {
        return match ctx.profile_type {
            ProfileType::Unknown => None,
            other => Some(other),
        };
    }
    None
}

/// `(权重单位, 声明的 Profile 类型) → 权重语义` 的唯一查表（§18.3-1/2）。
///
/// 公开它只为了一个用途：让**读侧**在调用方补声明 Profile 类型时复用同一张表，而不是
/// 到 application 里再写一份。表只有一条，两份表必然漂移（§18.3-5 的兼容矩阵就是这样
/// 被 `SampleWeight::is_valid` 单点把住的）。
pub const fn weight_semantics_for(
    unit: WeightUnit,
    profile_type: Option<ProfileType>,
) -> WeightSemantics {
    // 时间类单位一律按 `is_time()` 判定，不锁死在 `Nanosecond`：`WeightSemantics::
    // unit_is_compatible`（profile.rs:440）对三种时间语义接受 ns/us/ms 三者。若这里只认
    // ns，`ms` 声明会掉到末行的 `EventCount`——而 `EventCount` 要求单位是 `Count`，于是
    // 造出一条 `is_valid() == false` 的自相矛盾权重，wall 数据集永远求不了和。
    match (unit, profile_type) {
        (_, None) => WeightSemantics::Unknown,
        (WeightUnit::Unknown, _) => WeightSemantics::Unknown,
        // 时间单位 + 分配类型：组合本身非法，宁可语义未知也不换算（§18.3-5）
        (time, Some(ProfileType::AllocationSampling)) if time.is_time() => WeightSemantics::Unknown,
        (time, Some(ProfileType::CpuSampling)) if time.is_time() => {
            WeightSemantics::CpuTimeEstimate
        }
        (time, Some(ProfileType::WallClockSampling)) if time.is_time() => {
            WeightSemantics::WallTimeEstimate
        }
        (time, Some(ProfileType::LockContentionSampling)) if time.is_time() => {
            WeightSemantics::ContentionTimeEstimate
        }
        (WeightUnit::Byte, Some(ProfileType::AllocationSampling)) => {
            WeightSemantics::AllocationBytesEstimate
        }
        // 计数单位一律是样本计数；语义名不区分类型，跨类型的隔离由
        // `AggregationContext::may_sum_with` 按 profile_type 拦（§13.4 第 1 条）
        (WeightUnit::Count, Some(_)) => WeightSemantics::SampleCount,
        // 剩下的组合（如字节单位配 CPU 类型）：保守取「事件计数」而不是借一个时间语义
        // 过来——它会被 `is_valid` 拦下并落一行质量表态，比借语义后静默求和诚实。
        (_, Some(_)) => WeightSemantics::EventCount,
    }
}

/// 权重单位声明文本 → [`WeightUnit`] 的唯一映射（§18.3-1）。
///
/// 读不懂的声明文本返回 `None` 而不是 `Unknown`：`Unknown` 在这里的意思是「没声明」，
/// 把一条错字翻译成「没声明」会让调用方以为自己的声明生效了。
///
/// 认时间（ns/us/ms）、计数、字节三族——单位是采集器声明的事实，缺一个就有一类真实
/// 导出物无法声明（GD-P13 的 wall 权重按 ms 计）。读不懂的仍返回 `None`。
pub fn weight_unit_for_label(input: &str) -> Option<WeightUnit> {
    let lower = input.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "ns" | "nanos" | "nanosecond" | "nanoseconds" => WeightUnit::Nanosecond,
        "us" | "µs" | "micros" | "microsecond" | "microseconds" => WeightUnit::Microsecond,
        "ms" | "millis" | "millisecond" | "milliseconds" => WeightUnit::Millisecond,
        "bytes" | "b" => WeightUnit::Byte,
        "samples" | "count" | "hits" | "samples_per_event" => WeightUnit::Count,
        _ => return None,
    })
}

/// 把调用方补声明的口径施加到一条**读回**的样本上。
///
/// 存在的理由：collapsed 导出物既不含采样事件类型也不声明权重单位，导入时两者都只能
/// 落 `Unknown`（§8.4 禁止「默认成 CPU」）。等到分析入口由人声明时，语义能不能成立仍
/// 只能查 [`weight_semantics_for`] 那一张表——本函数就是查表 + 就地补齐，不做别的。
///
/// 两条红线：
/// 1. **已声明的语义一律不改写**。把带 `CpuTimeEstimate` 的样本重贴成墙上时间是 §13.4
///    第 1 条明令禁止的事，而 `--profile-type wall` 一个参数就能做到——口径不能可变；
/// 2. **单位只能由声明提供**。单位是采集器声明的事实，不是从 Profile 类型倒推得出来的
///    解释（CPU 采样可以是 count 也可以是 ns，倒推等于替采集器编数据）。
///
/// 返回是否发生了补齐（调用方据此在报告里披露「N 条口径由调用方声明补齐」）。
pub fn declare_weight_semantics(
    sample: &mut Sample,
    profile_type: ProfileType,
    declared_unit: Option<WeightUnit>,
) -> bool {
    if sample.weight.semantics != WeightSemantics::Unknown {
        return false;
    }
    let unit = match sample.weight.unit {
        WeightUnit::Unknown => match declared_unit {
            // 没声明单位：补不出语义，保持 Unknown
            None => return false,
            Some(unit) => unit,
        },
        other => other,
    };
    let semantics = weight_semantics_for(unit, Some(profile_type));
    if semantics == WeightSemantics::Unknown {
        return false;
    }
    sample.weight.unit = unit;
    sample.weight.semantics = semantics;
    if sample.sample_type == SampleType::Unknown {
        sample.sample_type = match profile_type {
            ProfileType::CpuSampling => SampleType::CpuSample,
            ProfileType::WallClockSampling => SampleType::WallClockSample,
            ProfileType::AllocationSampling => SampleType::AllocationSample,
            ProfileType::LockContentionSampling => SampleType::LockContentionSample,
            _ => SampleType::Unknown,
        };
    }
    true
}

/// `(权重, 单位声明, 声明的 Profile 类型) → SampleWeight` 的唯一查表入口。
///
/// 第二项非 `None` 时说明「该权重不可与任何其它权重相加」，原因写给质量行，
/// **不改数值**——修数是替采集器编数据。
fn weight_of(
    value: Option<i64>,
    unit_label: Option<&str>,
    profile_type: Option<ProfileType>,
) -> (SampleWeight, Option<String>) {
    let unit = unit_label
        .and_then(weight_unit_for_label)
        .unwrap_or(WeightUnit::Unknown);
    let semantics = weight_semantics_for(unit, profile_type);
    let mut weight = SampleWeight::raw(value.unwrap_or(0) as f64, unit, semantics);
    if value.is_none() {
        return (
            weight,
            Some("权重列缺失或不是可相加的非负整数，本样本不入合计（§8.4）".to_string()),
        );
    }
    if !weight.is_valid() {
        return (
            weight,
            Some(format!(
                "单位 {unit:?} 与 Profile 类型 {profile_type:?} 推不出合法权重语义，跨源求和将被拒绝（§18.3-5）"
            )),
        );
    }
    if value == Some(0) {
        // 零权重合法但不贡献宽度：这是事实不是缺陷，因此**不**产出质量行
        weight.uncertainty =
            Some("采集器给出零权重，火焰图宽度为 0（展示层须显式处理）".to_string());
    }
    (weight, None)
}

/// collapsed 与 JFR **共用的**唯一 `Sample` 构造入口（WP-P4-001 收敛点）。
///
/// 拦三件事，任何一条不满足就返回 `None` 而不是造一个半成品：
///
/// 1. `original_event_type` 为空 → [`Sample::new`] 自身拒绝（§5.5）；
/// 2. 归属与线程引用不一致 → [`Sample::attribution_is_honest`]（§18.5-4）；
/// 3. 来源身份为空 → [`Sample::has_source_identity`]（§6.1）。
///
/// 这三条原先只写在 JFR 的代码顺序里（先建后赋字段，靠人不写错）；提成本函数后，
/// 两个来源都不可能绕过校验。
#[allow(clippy::too_many_arguments)]
pub(crate) fn sample_from_parts(
    sample_id: SampleId,
    recording_id: RecordingId,
    sample_timestamp: Timestamp,
    weight: SampleWeight,
    original_event_type: impl Into<String>,
    sample_type: SampleType,
    attribution: ThreadAttribution,
    thread_reference: Option<ThreadReference>,
    stack_reference: Option<StackId>,
    sample_interval: Option<SampleInterval>,
    source_sample_id: impl Into<String>,
    sample_quality: QualityState,
) -> Option<Sample> {
    let source_sample_id = source_sample_id.into();
    if source_sample_id.trim().is_empty() {
        return None;
    }
    let mut built = Sample::new(
        sample_id,
        recording_id,
        sample_timestamp,
        weight,
        original_event_type,
    )?;
    built.sample_type = sample_type;
    built.sample_interval = sample_interval;
    built.stack_reference = stack_reference;
    built.source_sample_id = Some(source_sample_id);
    built.sample_quality = sample_quality;
    built.thread_reference = thread_reference;
    built.attribution = attribution;
    built.attribution_is_honest().then_some(built)
}

// --------------------------------------------------------------------------------------
// 质量行
// --------------------------------------------------------------------------------------

fn unsupported(
    record: &ParsedRecord,
    category: &str,
    code: &'static str,
    reason: String,
) -> UnsupportedRecord {
    UnsupportedRecord {
        record_id: record.record_id.clone(),
        event_name: record.record_type.clone(),
        category: category.to_string(),
        reason,
        count: 1,
        location: jfr::location_of(record),
        issue: match code {
            CODE_WEIGHT_NOT_SUMMABLE => jpa_domain::quality::QualityIssue::InvalidUnit,
            CODE_CONSTRUCTION_REFUSED => jpa_domain::quality::QualityIssue::IdentityAmbiguity,
            _ => jpa_domain::quality::QualityIssue::UnsupportedEvent,
        },
        detector: DETECTOR,
        code,
        mapping_version: MAPPING_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_data_format::{JvmEventPayload, ProfileSamplePayload, RecordQuality, SourceReference};
    use jpa_kernel::{ClockDomainId, RawUnit, TimeScale, Uuid};

    fn ctx() -> ProfileContext {
        ProfileContext::for_asset(
            WorkspaceId::from_uuid(Uuid::nil()),
            DataSourceId::from_uuid(Uuid::nil()),
            "raw/cpu.collapsed",
            "asset-gd-p12",
            JvmInstanceId::from_uuid(Uuid::nil()),
        )
    }

    fn event(kind: &str, fields: Vec<(&str, &str)>) -> ParsedRecord {
        let mut source = SourceReference::native(
            "src",
            jpa_data_format::PROFILE_PARSER_ID,
            jpa_data_format::PROFILE_PARSER_VERSION,
        );
        source.file_id = Some("file-1".to_string());
        source.byte_offset = Some(0);
        source.format_version = Some("collapsed-1".to_string());
        ParsedRecord::new(
            format!("rec-{kind}-1"),
            source,
            kind,
            ParsedPayload::JvmEvent(JvmEventPayload {
                event_name: kind.to_string(),
                fields: fields
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect(),
                ..Default::default()
            }),
            RecordQuality::verified(),
        )
    }

    fn sample_record(
        weight: Option<i64>,
        unit: Option<&str>,
        kind: &str,
        attribution: &str,
        hint: Option<&str>,
    ) -> ParsedRecord {
        let mut record = event(record_type::PROFILE_SAMPLE, Vec::new());
        record.record_id = format!("sample-{kind}-{}", weight.unwrap_or(-1));
        record.payload = ParsedPayload::ProfileSample(ProfileSamplePayload {
            sample_type: kind.to_string(),
            weight,
            weight_unit: unit.map(str::to_string),
            stack_id: Some("stk-9".to_string()),
            thread_hint: hint.map(str::to_string),
            thread_attribution: Some(attribution.to_string()),
        });
        record
    }

    fn only(items: Vec<NormalizedProfile>) -> NormalizedProfile {
        assert_eq!(items.len(), 1, "期望恰好一条产出");
        items.into_iter().next().unwrap()
    }

    #[test]
    fn session_undeclared_profile_type_stays_unknown() {
        let record = event(
            record_type::PROFILE_SESSION,
            vec![("profile_type", "UNDECLARED"), ("weight_unit", "NANOS")],
        );
        let NormalizedProfile::Session(built) = only(normalize(&record, &ctx())) else {
            panic!("会话记录必须映射成 Session");
        };
        assert_eq!(
            built.profile_type,
            ProfileType::Unknown,
            "未声明不得默认成 CPU（§8.4）"
        );
        assert_eq!(built.start_time.raw_unit, RawUnit::Unknown);
        assert_eq!(built.start_time.time_scale, TimeScale::Unknown);
        assert_eq!(built.start_time.clock_domain, ClockDomainId::new(""));
        assert_eq!(
            built.session_status,
            jpa_domain::profile::SessionStatus::Unknown,
            "导出物不含生命周期事实，不替采集器宣布完成"
        );
    }

    #[test]
    fn recording_keeps_declared_facts_and_refuses_invented_frequency() {
        let record = event(
            record_type::PROFILE_RECORDING,
            vec![
                ("profile_type", "CPU"),
                ("weight_unit", "NANOS"),
                ("chain_order", "ROOT_FIRST"),
                ("sampling_interval_declared", "false"),
                ("sample_count", "17"),
            ],
        );
        let NormalizedProfile::Recording(built) = only(normalize(&record, &ctx())) else {
            panic!("录制记录必须映射成 Recording");
        };
        assert_eq!(built.profile_type, ProfileType::CpuSampling);
        assert_eq!(built.original_frequency_hz, None, "无采样周期就不给频率");
        assert_eq!(built.time_range, None);
        assert!(built
            .parameters
            .iter()
            .any(|param| param == "weight_unit=NANOS"));
        assert_eq!(built.data_status, DataStatus::Complete);
        // §5.3 九项里 collapsed 结构性拿不到 3 项，必须数得出来而不是被掩盖
        assert_eq!(built.missing_count(), 3, "缺失项必须可统计");
    }

    #[test]
    fn stack_frames_keep_order_and_count_consistency() {
        let record = event(
            record_type::PROFILE_STACK_TRACE,
            vec![
                ("stack_id", "stk-1"),
                ("depth", "3"),
                ("chain_order", "ROOT_FIRST"),
                ("frame_java", "1"),
                ("frame_unknown", "2"),
                ("frame[0]", "java.util.HashMap.get"),
                ("frame[1]", "main"),
                ("frame[2]", "hotpath"),
            ],
        );
        let NormalizedProfile::Stack(built) = only(normalize(&record, &ctx())) else {
            panic!("栈记录必须映射成 Stack");
        };
        assert!(built.counts_are_consistent(), "§18.4-1 计数与内容不得漂移");
        assert_eq!(built.frames.len(), 3);
        assert_eq!(
            built.frames[0].symbol_name.as_deref(),
            Some("java.util.HashMap.get")
        );
        assert_eq!(built.frames[0].frame_type, FrameType::MethodFrame);
        assert_eq!(built.frames[1].frame_type, FrameType::UnknownFrame);
        assert_eq!(built.stack_status, StackStatus::Partial);
        assert!(built.reason_is_recorded(), "§18.4-3 需要原因就必须带原因");
        assert_eq!(built.stack_depth, None, "保留帧数等于声明深度时不重复记");
    }

    #[test]
    fn leaf_first_chain_is_reversed_so_index_stays_root_to_leaf() {
        let record = event(
            record_type::PROFILE_STACK_TRACE,
            vec![
                ("stack_id", "stk-least"),
                ("depth", "2"),
                ("chain_order", "LEAF_FIRST"),
                ("frame_java", "2"),
                ("frame_unknown", "0"),
                ("frame[0]", "java.util.HashMap.get"),
                ("frame[1]", "java.lang.Thread.run"),
            ],
        );
        let NormalizedProfile::Stack(built) = only(normalize(&record, &ctx())) else {
            panic!()
        };
        assert_eq!(
            built.frames[0].symbol_name.as_deref(),
            Some("java.lang.Thread.run"),
            "叶子在前的来源必须翻转成索引 0 = 根"
        );
    }

    #[test]
    fn all_bare_word_stack_is_unwind_failed_not_complete() {
        let record = event(
            record_type::PROFILE_STACK_TRACE,
            vec![
                ("stack_id", "stk-2"),
                ("depth", "2"),
                ("chain_order", "ROOT_FIRST"),
                ("frame_java", "0"),
                ("frame_unknown", "2"),
                ("frame[0]", "main"),
                ("frame[1]", "a"),
            ],
        );
        let NormalizedProfile::Stack(built) = only(normalize(&record, &ctx())) else {
            panic!()
        };
        assert_eq!(built.stack_status, StackStatus::UnwindFailed);
        assert!(built.truncation_reason.is_some());
    }

    #[test]
    fn truncated_marker_frame_becomes_truncated_with_depth() {
        let record = event(
            record_type::PROFILE_STACK_TRACE,
            vec![
                ("stack_id", "stk-3"),
                ("depth", "50"),
                ("chain_order", "ROOT_FIRST"),
                ("frame_java", "1"),
                ("frame_unknown", "1"),
                ("frame[0]", "java/lang/Thread.run"),
                ("frame[1]", "..."),
            ],
        );
        let NormalizedProfile::Stack(built) = only(normalize(&record, &ctx())) else {
            panic!()
        };
        assert_eq!(built.stack_status, StackStatus::Truncated);
        assert_eq!(built.stack_depth, Some(50), "原始深度必须与保留帧数并存");
    }

    #[test]
    fn stack_without_frames_yields_nothing() {
        let record = event(
            record_type::PROFILE_STACK_TRACE,
            vec![("stack_id", "stk-empty"), ("depth", "0")],
        );
        assert!(
            normalize(&record, &ctx()).is_empty(),
            "无帧的栈不产出半成品"
        );
    }

    #[test]
    fn java_frame_identity_is_not_admissible_by_design() {
        // collapsed 只有符号文本：身份不可采纳是**正确结论**，不是漏映射
        let frame = frame_from_text("stk-1", "java.util.HashMap.get", 0);
        assert!(
            !frame.identity_is_admissible(),
            "§7.4 不得以类名+方法名冒充身份"
        );
        assert!(frame
            .java_identity
            .as_ref()
            .is_some_and(JavaFrameIdentity::is_name_only));
        assert!(
            !frame.is_direct_observation(),
            "命名约定推断的形态不得算直接观测（§18.4-6）"
        );
    }

    #[test]
    fn inline_marker_is_a_recovered_frame_still_an_observation() {
        let frame = frame_from_text("stk-1", "inline.java.util.Map.get", 0);
        assert_eq!(frame.inline_status, FrameProvenance::RecoveredInlineFrame);
        // §7.5 的原文是「恢复的内联帧仍是观测」，而 §18.4-6 的 `is_direct_observation`
        // 只认真机观测帧——两者由 `is_dependable_as_observation` 区分。用它而不是
        // 把内联帧当成直接观测，否则推断与观测的界线在下游彻底消失。
        assert!(
            frame.inline_status.is_dependable_as_observation(),
            "§7.5：恢复的内联帧仍可作为观测事实参与结论"
        );
        assert!(
            !frame.is_direct_observation(),
            "内联帧是恢复出来的，不是直接观测"
        );
        assert_eq!(frame.frame_type, FrameType::MethodFrame);
        assert_eq!(frame.frame_origin, FrameOrigin::Jvm);
    }

    #[test]
    fn collector_marked_native_frame_is_directly_observed() {
        let frame = frame_from_text("stk-1", "native.libc.so!memcpy", 0);
        assert_eq!(frame.frame_type, FrameType::NativeFrame);
        assert!(frame.is_direct_observation());
        assert_eq!(
            frame
                .native_identity
                .as_ref()
                .and_then(|identity| identity.module.clone())
                .as_deref(),
            Some("libc.so"),
            "模块名必须来自原文，不是猜的默认值"
        );
        assert!(
            !frame.identity_is_admissible(),
            "无 Build ID 且无符号文件+偏移 → 不可定位（§7.4）"
        );
    }

    #[test]
    fn kernel_frames_get_their_execution_environment_marked() {
        let kernel = frame_from_text("stk-1", "kernel.finish_task", 0);
        assert_eq!(kernel.frame_type, FrameType::KernelFrame);
        assert_eq!(kernel.frame_origin, FrameOrigin::Kernel);
        assert_eq!(
            kernel
                .native_identity
                .as_ref()
                .and_then(|identity| identity.module.clone())
                .as_deref(),
            Some("kernel")
        );
    }

    #[test]
    fn bare_word_frame_is_neither_java_nor_native() {
        let frame = frame_from_text("stk-1", "hotpath", 0);
        assert_eq!(frame.frame_type, FrameType::UnknownFrame);
        assert_eq!(frame.symbolization_status, SymbolizationStatus::Failed);
        assert!(frame.java_identity.is_none() && frame.native_identity.is_none());
    }

    #[test]
    fn stack_id_derivation_is_shared_and_recording_scoped() {
        let here = ctx();
        let a = stack_uuid_of(here.recording_id, "stk-1");
        let b = stack_uuid_of(here.recording_id, "stk-1");
        assert_eq!(a, b, "同一 recording 同一栈标识必须落回同一 StackId");
        assert_ne!(a, stack_uuid_of(here.recording_id, "stk-2"));
        let other = ProfileContext::for_asset(
            here.workspace_id,
            here.source_id,
            "raw/other.collapsed",
            "asset-gd-p13",
            here.target_runtime_id
                .expect("for_asset 入口必然声明了 JVM 实例"),
        );
        assert_ne!(
            a,
            stack_uuid_of(other.recording_id, "stk-1"),
            "不同 recording 的同名栈不得合并成一个对象"
        );
    }

    #[test]
    fn weight_semantics_comes_from_declaration_not_from_field_names() {
        let (cpu, why) = weight_of(Some(10), Some("NANOS"), Some(ProfileType::CpuSampling));
        assert_eq!(cpu.unit, WeightUnit::Nanosecond);
        assert_eq!(cpu.semantics, WeightSemantics::CpuTimeEstimate);
        assert!(why.is_none() && cpu.is_valid());
        let (wall, _) = weight_of(
            Some(10),
            Some("NANOS"),
            Some(ProfileType::WallClockSampling),
        );
        assert_eq!(wall.semantics, WeightSemantics::WallTimeEstimate);
        // 两个方向合起来才是「CPU 与 wall-clock 分开」（§5.4 注意 2 / §13.4 第 5 条）：
        // §9.5 的可加性判据拦同单位不同语义的求和（两者都是 10 ns，数值可加而语义不可）；
        // §18.3-5 的一致性判据拦反方向——wall 观测携带 CPU 时间语义。
        assert!(
            !cpu.summable_with(&wall),
            "同为纳秒也不得跨权重语义求和（§9.5 唯一可加性判据）"
        );
        assert!(
            !cpu.is_consistent_with(ProfileType::WallClockSampling),
            "wall 观测不得携带 CPU 时间语义（§18.3-5）"
        );
        assert!(wall.is_consistent_with(ProfileType::WallClockSampling));
        let (count, _) = weight_of(
            Some(3),
            Some("SAMPLES"),
            Some(ProfileType::WallClockSampling),
        );
        assert_eq!(count.semantics, WeightSemantics::SampleCount);
        assert_eq!(count.as_duration(), None, "§9.3 计数不得换算成时间");
        let (bytes, _) = weight_of(
            Some(4096),
            Some("BYTES"),
            Some(ProfileType::AllocationSampling),
        );
        assert_eq!(bytes.semantics, WeightSemantics::AllocationBytesEstimate);
    }

    #[test]
    fn undeclared_profile_type_yields_an_invalid_weight_not_a_cpu_guess() {
        let (weight, why) = weight_of(Some(10), Some("NANOS"), None);
        assert_eq!(weight.semantics, WeightSemantics::Unknown);
        assert!(!weight.is_valid(), "语义未声明即不合格（§18.3-2）");
        assert!(why.is_some(), "不合格原因必须可见");
        assert_eq!(weight.value, 10.0, "降级只影响语义标注，不得改数值");
    }

    #[test]
    fn allocation_with_time_unit_is_not_repaired_into_a_guess() {
        let (weight, why) = weight_of(
            Some(10),
            Some("NANOS"),
            Some(ProfileType::AllocationSampling),
        );
        assert_eq!(weight.semantics, WeightSemantics::Unknown);
        assert!(why.is_some(), "非法组合必须表态");
    }

    #[test]
    fn zero_weight_is_a_fact_and_not_a_quality_issue() {
        let (weight, why) = weight_of(Some(0), Some("NANOS"), Some(ProfileType::CpuSampling));
        assert!(why.is_none(), "零权重是合法观测，不该占一行质量");
        assert!(weight.is_valid());
        assert!(
            weight.uncertainty.is_some(),
            "宽度为 0 必须写明，展示层才知道要显式处理"
        );
    }

    #[test]
    fn illegal_weight_yields_only_a_quality_row_never_a_zero_sample() {
        let items = normalize(
            &sample_record(None, Some("NANOS"), "CPU", "UNDECIDED", None),
            &ctx().with_profile_type(ProfileType::CpuSampling),
        );
        let NormalizedProfile::Quality(issue) = only(items) else {
            panic!("非法权重必须落质量行，不能用一个 0 值样本冒充成功");
        };
        assert_eq!(issue.code, CODE_WEIGHT_NOT_SUMMABLE);
        assert!(issue.reason.contains("不入合计"), "{}", issue.reason);
    }

    #[test]
    fn undeclared_semantics_keeps_the_sample_and_adds_a_quality_row() {
        let items = normalize(
            &sample_record(Some(10), Some("NANOS"), "UNDECLARED", "UNDECIDED", None),
            &ctx(),
        );
        assert_eq!(items.len(), 2, "样本与原因都要落，二选一会丢数据或丢原因");
        let NormalizedProfile::Sample(sample) = &items[0] else {
            panic!("第一条必须是样本")
        };
        assert_eq!(sample.weight.value, 10.0);
        assert_eq!(sample.sample_type, SampleType::Unknown);
        assert!(!sample.is_well_formed(), "语义不合格的样本必须可被检出");
        let NormalizedProfile::Quality(issue) = &items[1] else {
            panic!("第二条必须是质量行")
        };
        assert_eq!(issue.code, CODE_WEIGHT_NOT_SUMMABLE);
    }

    #[test]
    fn thread_name_prefix_does_not_become_a_fake_identity() {
        let items = normalize(
            &sample_record(
                Some(20),
                Some("NANOS"),
                "CPU",
                "DECLARED_PREFIX",
                Some("worker-1"),
            ),
            &ctx().with_profile_type(ProfileType::CpuSampling),
        );
        let NormalizedProfile::Sample(built) = only(items) else {
            panic!()
        };
        assert!(
            built.thread_reference.is_none(),
            "§8.1 末段：线程名永不做身份"
        );
        assert_eq!(built.attribution, ThreadAttribution::Unattributed);
        assert!(built.attribution_is_honest(), "§18.5-4");
        assert!(built.has_source_identity(), "§6.1 来源身份必填");
        assert!(built.is_well_formed());
        assert_eq!(
            built.stack_reference,
            Some(stack_uuid_of(ctx().recording_id, "stk-9")),
            "样本引用必须与栈行的身份一致"
        );
        assert_eq!(built.weight.value, 20.0);
        assert_eq!(built.sample_type, SampleType::CpuSample);
    }

    /// 线程标签不构成身份：即使 IR 声称 `DIRECT`，载荷里没有身份字段就不挂引用。
    #[test]
    fn a_thread_label_is_not_an_identity_even_when_declared_direct() {
        let items = normalize(
            &sample_record(Some(5), Some("NANOS"), "CPU", "DIRECT", Some("worker-1")),
            &ctx().with_profile_type(ProfileType::CpuSampling),
        );
        let NormalizedProfile::Sample(built) = only(items) else {
            panic!()
        };
        // 名字包装成 `jvm_thread_identity` 是最危险的臆造：它让下游以为线程可归属，
        // 于是跨轮、跨 Recording 的线程聚合会把同名不同命的线程加起来。
        assert_eq!(built.attribution, ThreadAttribution::Unattributed);
        assert!(built.thread_reference.is_none());
        assert!(built.attribution_is_honest(), "§18.5-4");
    }

    /// 声明只写一次就该对全链路生效：文件里没写类型、调用方说了 CPU，
    /// 样本就不能再逐条报「类型未声明」（否则会话与样本两套事实）。
    #[test]
    fn caller_declared_profile_type_reaches_the_samples_too() {
        let items = normalize(
            &sample_record(Some(7), Some("SAMPLES"), "UNDECLARED", "UNDECIDED", None),
            &ctx().with_profile_type(ProfileType::CpuSampling),
        );
        let NormalizedProfile::Sample(built) = only(items) else {
            panic!("声明了单位的样本必须入账")
        };
        assert_eq!(built.sample_type, SampleType::CpuSample);
        assert_eq!(built.weight.semantics, WeightSemantics::SampleCount);
        assert!(built.weight.is_valid(), "调用方声明就是事实来源");
    }

    /// 读不懂的声明不得被回退成调用方声明的类型：那是拿一个不认识的字串猜 CPU。
    #[test]
    fn an_unreadable_declaration_is_not_repaired_with_the_context_type() {
        let items = normalize(
            &sample_record(
                Some(7),
                Some("SAMPLES"),
                "itimer-alloc-experimental",
                "UNDECIDED",
                None,
            ),
            &ctx().with_profile_type(ProfileType::CpuSampling),
        );
        // 两行：样本入账 + 一行说清「为什么它不能参与求和」
        assert_eq!(items.len(), 2, "实际 {items:?}");
        let NormalizedProfile::Sample(built) = &items[0] else {
            panic!("事实存在的样本不得因为语义未知而被丢弃")
        };
        assert_eq!(built.sample_type, SampleType::Unknown);
        assert!(!built.weight.is_valid());
        assert!(matches!(items[1], NormalizedProfile::Quality(_)));
    }

    #[test]
    fn construction_gate_refuses_a_direct_attribution_without_identity() {
        // 声称 Direct 却不给可归属引用 → 入口必须拒绝，而不是放行
        let refused = sample_from_parts(
            SampleId::from_uuid(Uuid::nil()),
            ctx().recording_id,
            jfr::unknown_timestamp(),
            SampleWeight::raw(1.0, WeightUnit::Count, WeightSemantics::SampleCount),
            "collapsed:CPU",
            SampleType::CpuSample,
            ThreadAttribution::Direct,
            None,
            None,
            None,
            "rec-1",
            QualityState::Observed,
        );
        assert!(refused.is_none());
    }

    #[test]
    fn empty_original_event_type_is_refused_by_the_shared_gate() {
        let refused = sample_from_parts(
            SampleId::from_uuid(Uuid::nil()),
            ctx().recording_id,
            jfr::unknown_timestamp(),
            SampleWeight::raw(1.0, WeightUnit::Count, WeightSemantics::SampleCount),
            "   ",
            SampleType::Unknown,
            ThreadAttribution::Unattributed,
            None,
            None,
            None,
            "rec-1",
            QualityState::Observed,
        );
        assert!(refused.is_none(), "§5.5：造一个类型未知的样本不如拒绝构造");
    }

    #[test]
    fn empty_source_identity_is_refused_by_the_shared_gate() {
        let refused = sample_from_parts(
            SampleId::from_uuid(Uuid::nil()),
            ctx().recording_id,
            jfr::unknown_timestamp(),
            SampleWeight::raw(1.0, WeightUnit::Count, WeightSemantics::SampleCount),
            "collapsed:CPU",
            SampleType::CpuSample,
            ThreadAttribution::Unattributed,
            None,
            None,
            None,
            "  ",
            QualityState::Observed,
        );
        assert!(refused.is_none(), "§6.1 无来源身份的样本不得入账");
    }

    #[test]
    fn unparsed_line_becomes_a_visible_quality_row() {
        let record = event(record_type::LOG_LINE, vec![("text", "# comment")]);
        let NormalizedProfile::Quality(issue) = only(normalize(&record, &ctx())) else {
            panic!()
        };
        assert_eq!(issue.code, CODE_UNMAPPED);
        assert_eq!(issue.detector, DETECTOR);
        assert_eq!(issue.mapping_version, MAPPING_VERSION);
        assert!(issue.reason.contains("# comment"), "原文必须可复核");
    }

    #[test]
    fn foreign_record_types_are_not_claimed() {
        let record = event("THREAD_SNAPSHOT", Vec::new());
        assert!(
            normalize(&record, &ctx()).is_empty(),
            "别的服务的记录不得认领"
        );
    }

    #[test]
    fn mapping_is_idempotent_and_survives_serde_round_trip() {
        let record = event(
            record_type::PROFILE_STACK_TRACE,
            vec![
                ("stack_id", "stk-1"),
                ("depth", "1"),
                ("chain_order", "ROOT_FIRST"),
                ("frame_java", "1"),
                ("frame_unknown", "0"),
                ("frame[0]", "java.util.HashMap.get"),
            ],
        );
        let first = normalize(&record, &ctx());
        let second = normalize(&record, &ctx());
        assert_eq!(first, second, "同一份数据重导必须得到逐字段相同的结果");
        let NormalizedProfile::Stack(built) = &first[0] else {
            panic!()
        };
        let json = serde_json::to_string(built).unwrap();
        let back: Stack = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, built, "对象契约必须无损往返");
    }

    #[test]
    fn every_planned_projection_has_a_destination() {
        // O2 纪律：十二个解析项逐条有落点，不留空槽
        let rows = planned_projections();
        assert_eq!(rows.len(), 12);
        for (item, destination) in rows {
            assert!(!destination.trim().is_empty(), "{item} 没有落点");
        }
    }

    /// collapsed 导出物既不写事件类型也不写单位，两样都是 `Unknown`——读侧补齐口就是
    /// 为这个存在的。但「补」只在调用方同时声明了类型与单位时发生。
    #[test]
    fn a_caller_declaration_backfills_only_a_fully_undeclared_sample() {
        let mut items = normalize(
            &sample_record(Some(7), None, "UNDECLARED", "UNDECIDED", None),
            &ctx(),
        );
        // 两行：样本入账 + 一行说清「为什么它当下不能参与求和」
        assert_eq!(items.len(), 2, "实际 {items:?}");
        let mut built = match items.remove(0) {
            NormalizedProfile::Sample(sample) => sample,
            other => panic!("首行必须是样本，实际 {other:?}"),
        };
        assert_eq!(built.weight.semantics, WeightSemantics::Unknown);
        assert!(
            declare_weight_semantics(
                &mut built,
                ProfileType::CpuSampling,
                Some(WeightUnit::Count)
            ),
            "类型 + 单位都声明了就必须补齐，否则分析入口一条样本也吸不进来"
        );
        assert_eq!(built.weight.semantics, WeightSemantics::SampleCount);
        assert!(built.weight.is_valid());
        assert_eq!(built.sample_type, SampleType::CpuSample);
        assert!(
            !declare_weight_semantics(
                &mut built,
                ProfileType::WallClockSampling,
                Some(WeightUnit::Count)
            ),
            "已建立的口径不得被第二个声明改写"
        );
        assert_eq!(built.weight.semantics, WeightSemantics::SampleCount);
    }

    /// 红线 2：单位是采集器声明的事实，不是从 Profile 类型倒推出来的解释。
    #[test]
    fn a_unit_is_never_invented_from_the_profile_type() {
        let mut items = normalize(
            &sample_record(Some(7), None, "UNDECLARED", "UNDECIDED", None),
            &ctx(),
        );
        assert_eq!(items.len(), 2, "实际 {items:?}");
        let mut built = match items.remove(0) {
            NormalizedProfile::Sample(sample) => sample,
            other => panic!("首行必须是样本，实际 {other:?}"),
        };
        assert!(
            !declare_weight_semantics(&mut built, ProfileType::CpuSampling, None),
            "只声明类型不声明单位时不能替样本编一个单位"
        );
        assert_eq!(built.weight.unit, WeightUnit::Unknown);
        assert_eq!(built.weight.semantics, WeightSemantics::Unknown);
        assert_eq!(built.sample_type, SampleType::Unknown);
    }

    /// 红线 1：已有语义的样本对声明免疫——否则一个 `--profile-type wall` 就能把
    /// CPU 时间重贴成墙上时间（§13.4 第 1 条明令禁止）。
    #[test]
    fn an_established_semantics_is_immune_to_a_caller_declaration() {
        let items = normalize(
            &sample_record(Some(20), Some("NANOS"), "CPU", "UNDECIDED", None),
            &ctx().with_profile_type(ProfileType::CpuSampling),
        );
        let NormalizedProfile::Sample(mut built) = only(items) else {
            panic!()
        };
        assert_eq!(built.weight.semantics, WeightSemantics::CpuTimeEstimate);
        assert!(!declare_weight_semantics(
            &mut built,
            ProfileType::WallClockSampling,
            Some(WeightUnit::Millisecond)
        ),);
        assert_eq!(
            built.weight.semantics,
            WeightSemantics::CpuTimeEstimate,
            "口径不能随命令面参数可变"
        );
        assert_eq!(built.weight.unit, WeightUnit::Nanosecond);
    }

    /// 查表必须与 `WeightSemantics::unit_is_compatible` 自洽：凡给出的时间语义，其单位
    /// 一定在时间族里。此前只认 `Nanosecond`，`ms` 声明会落 `EventCount`（要求 `Count`），
    /// 造出一条永远 `is_valid() == false` 的权重——wall 数据集因此完全不可分析。
    #[test]
    fn every_time_unit_yields_a_time_semantics_that_validates() {
        let cases = [
            (ProfileType::CpuSampling, WeightSemantics::CpuTimeEstimate),
            (
                ProfileType::WallClockSampling,
                WeightSemantics::WallTimeEstimate,
            ),
            (
                ProfileType::LockContentionSampling,
                WeightSemantics::ContentionTimeEstimate,
            ),
        ];
        for unit in [
            WeightUnit::Nanosecond,
            WeightUnit::Microsecond,
            WeightUnit::Millisecond,
        ] {
            for (profile_type, expected) in cases {
                let semantics = weight_semantics_for(unit, Some(profile_type));
                assert_eq!(
                    semantics, expected,
                    "{unit:?} + {profile_type:?} 应是时间语义"
                );
                assert!(
                    SampleWeight::raw(1.0, unit, semantics).is_valid(),
                    "语义与单位必须自洽（unit_is_compatible）: {unit:?} + {semantics:?}"
                );
            }
            // 时间单位配分配类型：组合非法，宁可未知也不换算（§18.3-5）
            assert_eq!(
                weight_semantics_for(unit, Some(ProfileType::AllocationSampling)),
                WeightSemantics::Unknown
            );
        }
        assert_eq!(
            weight_unit_for_label("ms"),
            Some(WeightUnit::Millisecond),
            "GD-P13 的 wall 权重按 ms 计，读不懂就没法声明"
        );
        assert_eq!(weight_unit_for_label("per-second"), None);
    }
}
