//! 火焰图数据模型与调用栈树构建（WP-P4-007，JPA-04-003 §5/§6/§7/§12）。
//!
//! # 本层负责什么
//!
//! 把「一组栈 + 每栈权重」归并成 §5.1 的 `FlameGraphDataset`：节点身份、父子关系、
//! Self/Total 双口径、零权重与不完整栈的显式表态。§4.4「分析与渲染分离」要求
//! 这一层完全可单测——所以这里没有任何绘制概念，只有数据与不变量。
//!
//! # 三条结构性约束（不是约定，是类型）
//!
//! 1. **宽度只允许两个来源**（§7.1 + 计划 Stage 5.1）：[`WeightBasis::Aggregated`]
//!    （样本权重沿路径累加）或 [`WeightBasis::DeclaredEstimate`]（调用方显式声明
//!    的估计值并写明依据）。[`WeightBasis::CountOnly`] 表示「这棵树只有样本计数」，
//!    此时 [`layout`] 直接拒绝出宽度——用节点数冒充宽度是 §13.4 明令禁止的读法，
//!    而一旦布局层允许它，报告里就再也分不出「耗时占比」和「采样命中次数」。
//! 2. **合并键含身份分量**（§6.3）：节点槽位是 `(父节点, FrameIdentity::key())`，
//!    而 key 里带 ClassLoader、方法描述符、类版本、Inline 与帧类型。同名方法来自
//!    不同 ClassLoader 因此不会误合并（§5.3 末句）。
//! 3. **归一化不删帧**（§6.4 末句）：JVM 内部帧、Unknown 帧都建树，只在节点上打
//!    `incomplete` 标记并计入 [`FlameQuality`]。隐藏它们会让调用路径看起来完整。
//!
//! # Self/Total 口径与 `analysis-cpu` 对齐
//!
//! `frames` 的顺序是「根在前、叶子在后」（§18.4-1 由采集侧声明，本层按声明方向
//! 归一），叶子 = `frames.last()` 进 Self；路径上每个不同节点各进一次 Total，
//! 同一条栈内重复身份不重复计 Total。这与
//! `crates/analysis-cpu/src/aggregate.rs` 的 `absorb_path` 逐字同口径，
//! 目的很具体：golden 期望表（`tests/golden/profile/*.yaml`）只能有一套数字，
//! 火焰图和热点表若各算一遍，差异会被读成 bug 而不是口径。

use std::collections::{HashMap, HashSet};

use jpa_domain::ids::RecordingId;
use jpa_domain::profile::{
    AggregationContext, Frame, FrameType, ProfileType, SampleWeight, Stack, StackStatus,
    SymbolizationStatus, WeightSemantics, WeightUnit,
};

/// §5.3 列举的五类帧身份。
///
/// 刻意不用「展示名」当一个变体：§5.3 末句与 §18.1-5 都禁止仅凭方法名合并，
/// 名字只够当 label，不够当身份。身份不可判定时走 [`FrameIdentity::Unknown`]
/// 并把 `token` 设为可复现的稳定串，宁可匿名也不误合并。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrameIdentity {
    /// Java 方法帧：类名 + 方法名 + 描述符 + ClassLoader + 类版本
    Java {
        /// 类名（原始形态，点分或内部形式都按采集侧给的回显）
        class: String,
        /// 方法名
        method: String,
        /// 方法描述符（重载的唯一定位手段）
        descriptor: Option<String>,
        /// ClassLoader 身份（同名不同 loader 必须分成两个节点）
        class_loader: Option<String>,
        /// 类/字节码版本
        class_version: Option<String>,
    },
    /// Native 库函数帧
    Native {
        /// 模块/库
        module: Option<String>,
        /// 符号名
        symbol: Option<String>,
        /// 模块 Build ID（同一符号不同构建不得合并）
        build_id: Option<String>,
        /// domain 是否认可它可定位（[`Frame::identity_is_admissible`]）
        admissible: bool,
    },
    /// JVM 内部帧（§6.4：不得无依据删除）
    JvmInternal {
        /// 符号名，缺失时为地址或占位串
        symbol: String,
    },
    /// 内核帧
    Kernel {
        /// 符号名
        symbol: String,
        /// domain 是否认可它可定位（[`Frame::identity_is_admissible`]）
        admissible: bool,
    },
    /// 无法识别的帧（§7.3 UNKNOWN_FRAME）
    Unknown {
        /// 稳定串：符号 → 十六进制地址 → 显式占位，保证同输入同 key
        token: String,
    },
    /// 非帧容器：根节点与线程分支（§6.5）
    ///
    /// 单列一个变体而不是伪造成 `Unknown`：根与线程分支不是采集到的帧，把它们
    /// 计入「未解析帧」会让质量摘要虚报数据缺陷。
    Container {
        /// 容器角色（`profile-root` / `thread:<id>`）
        role: String,
    },
}

impl FrameIdentity {
    /// 由 domain 帧推导身份。
    ///
    /// 走 [`Frame::identity_is_admissible()`] 而不是直接读字段——那是 §18.1-5
    /// 「身份不能只由方法名确定」的唯一裁决入口，本层不复写判据。身份退化到
    /// 只剩名字的帧落到符号名/地址档，节点上会留 `incomplete` 标记。
    #[must_use]
    pub fn of(frame: &Frame) -> Self {
        if frame.frame_type == FrameType::MethodFrame && frame.identity_is_admissible() {
            if let Some(identity) = frame.java_identity.as_ref() {
                return Self::Java {
                    class: identity
                        .class_name
                        .clone()
                        .or_else(|| identity.class_identity.clone())
                        .unwrap_or_else(|| "<unknown-class>".to_string()),
                    method: identity
                        .method_name
                        .clone()
                        .unwrap_or_else(|| "<unknown-method>".to_string()),
                    descriptor: identity
                        .method_descriptor
                        .clone()
                        .filter(|text| !text.is_empty()),
                    class_loader: identity
                        .class_loader_identity
                        .clone()
                        .filter(|text| !text.is_empty()),
                    class_version: identity
                        .class_version
                        .clone()
                        .filter(|text| !text.is_empty()),
                };
            }
        }
        // 帧形态（Kernel/Native）是采集侧直接声明的必填字段（§18.4-2），不随身份
        // 可判定性一起丢失：并成同一个 Unknown token 会把内核开销记到普通匿名帧头上。
        // 「身份够不够格」由 `admissible` 承载，最终体现在 `is_resolved()` 与 `incomplete`。
        if matches!(
            frame.frame_type,
            FrameType::NativeFrame | FrameType::KernelFrame
        ) {
            if let Some(identity) = frame.native_identity.as_ref() {
                let admissible = frame.identity_is_admissible();
                return if frame.frame_type == FrameType::KernelFrame {
                    Self::Kernel {
                        symbol: native_symbol(
                            identity.module.as_deref(),
                            identity.symbol_name.as_deref(),
                        ),
                        admissible,
                    }
                } else {
                    Self::Native {
                        module: identity.module.clone(),
                        symbol: identity.symbol_name.clone(),
                        build_id: identity.build_id.clone(),
                        admissible,
                    }
                };
            }
        }
        if frame.frame_type == FrameType::JvmInternalFrame {
            return Self::JvmInternal {
                symbol: frame
                    .symbol_name
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| frame.instruction_pointer.map(|ip| format!("0x{ip:016x}")))
                    .unwrap_or_else(|| "<jvm-internal>".to_string()),
            };
        }
        // 只剩符号名就不算身份（§18.1-5），但也不能每帧各成一个节点导致树无法归并：
        // 用符号/地址做稳定 token，同时让 `is_resolved()` 为假、计入质量摘要。
        Self::Unknown {
            token: frame
                .symbol_name
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
                .or_else(|| frame.instruction_pointer.map(|ip| format!("0x{ip:016x}")))
                .unwrap_or_else(|| format!("<anonymous:{}>", frame.frame_id))
                .to_string(),
        }
    }

    /// 合并键（§6.3「调用路径相同且 Frame Identity 相同」里的后半句）。
    ///
    /// 帧类型也进键：同一个符号在不同类型下（Java 方法 vs JVM 内部）是两个节点，
    /// 把它们并成一个就会把 JVM 开销记到业务方法头上。
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Java {
                class,
                method,
                descriptor,
                class_loader,
                class_version,
            } => {
                let mut key = format!("J|{class}#{method}");
                // 描述符本身带括号（`()V`），不再外加，否则 key 与 label 不同形
                if let Some(descriptor) = descriptor {
                    key.push_str(descriptor);
                }
                if let Some(loader) = class_loader {
                    key.push_str("@CL:");
                    key.push_str(loader);
                }
                if let Some(version) = class_version {
                    key.push_str("@V:");
                    key.push_str(version);
                }
                key
            }
            Self::Native {
                module,
                symbol,
                build_id,
                admissible,
            } => {
                let mut key = format!(
                    "N|{}|{}|{}",
                    u8::from(*admissible),
                    module.clone().unwrap_or_default(),
                    symbol.clone().unwrap_or_default()
                );
                if let Some(build_id) = build_id {
                    key.push_str("@B:");
                    key.push_str(build_id);
                }
                key
            }
            Self::JvmInternal { symbol } => format!("I|{symbol}"),
            Self::Kernel { symbol, admissible } => {
                format!("K|{}|{symbol}", u8::from(*admissible))
            }
            Self::Unknown { token } => format!("U|{token}"),
            Self::Container { role } => format!("C|{role}"),
        }
    }

    /// 展示名（只用于绘制与导出，永不参与合并）。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Java {
                class,
                method,
                descriptor: Some(descriptor),
                ..
            } => format!("{class}#{method}{descriptor}"),
            Self::Java {
                class,
                method,
                descriptor: None,
                ..
            } => format!("{class}#{method}"),
            Self::Native {
                module: Some(module),
                symbol: Some(symbol),
                ..
            } => format!("{module}!{symbol}"),
            Self::Native {
                module: Some(module),
                symbol: None,
                ..
            } => format!("{module}!?"),
            Self::Native {
                module: None,
                symbol: Some(symbol),
                ..
            } => symbol.clone(),
            Self::Native {
                module: None,
                symbol: None,
                ..
            } => "<native>".to_string(),
            Self::JvmInternal { symbol } => format!("[jvm]{symbol}"),
            Self::Kernel { symbol, .. } => format!("[kernel]{symbol}"),
            Self::Unknown { token } => token.clone(),
            Self::Container { role } => role.clone(),
        }
    }

    /// 该身份是否足以声称「知道这是哪个帧」。
    ///
    /// Java 帧在 `of()` 里已经过 `identity_is_admissible()`，不可判定即落 `Unknown`；
    /// Native/Kernel 帧的形态不能丢（§18.4-2），因此单列 `admissible` 记录「知道是
    /// 哪个库的哪个符号」这件事成不成立——它在这里为假时，节点会带 `incomplete`。
    #[must_use]
    pub const fn is_resolved(&self) -> bool {
        match self {
            Self::Unknown { .. } => false,
            Self::Native { admissible, .. } | Self::Kernel { admissible, .. } => *admissible,
            _ => true,
        }
    }

    /// 报告用的档位标签（§16.1 的 Unknown/Inline/Native 分类断言以此为准）。
    #[must_use]
    pub const fn kind_tag(&self) -> &'static str {
        match self {
            Self::Java { .. } => "JAVA",
            Self::Native { .. } => "NATIVE",
            Self::JvmInternal { .. } => "JVM_INTERNAL",
            Self::Kernel { .. } => "KERNEL",
            Self::Unknown { .. } => "UNKNOWN",
            Self::Container { .. } => "CONTAINER",
        }
    }
}

/// 单位的报告标签（§7.3「必须显示单位」）。
///
/// 本层只做展示映射，不定义权重语义模型——后者唯一住在 `domain::profile`。
#[must_use]
pub fn unit_tag(unit: WeightUnit) -> &'static str {
    match unit {
        WeightUnit::Nanosecond => "NANOSECONDS",
        WeightUnit::Microsecond => "MICROSECONDS",
        WeightUnit::Millisecond => "MILLISECONDS",
        WeightUnit::Byte => "BYTES",
        WeightUnit::Count => "COUNT",
        WeightUnit::Unknown => "UNKNOWN",
    }
}

/// 语义的报告标签。
#[must_use]
pub fn semantics_tag(semantics: WeightSemantics) -> &'static str {
    match semantics {
        WeightSemantics::SampleCount => "SAMPLE_COUNT",
        WeightSemantics::CpuTimeEstimate => "ESTIMATED_CPU_TIME",
        WeightSemantics::WallTimeEstimate => "ESTIMATED_WALL_CLOCK_TIME",
        WeightSemantics::AllocationBytesEstimate => "ALLOCATION_BYTES",
        WeightSemantics::ContentionTimeEstimate => "LOCK_WAIT_WEIGHT",
        WeightSemantics::EventCount => "EVENT_COUNT",
        WeightSemantics::Unknown => "UNKNOWN",
    }
}

/// 帧形态的报告标签（与 `domain::profile::FrameType::SPEC_TAGS` 同词表）。
///
/// 本层写展示映射而不是复用 `{:?}`：调试格式不是对外契约，改一个变体名就会
/// 静默改变导出文件的内容。
#[must_use]
pub const fn frame_type_tag(frame_type: FrameType) -> &'static str {
    match frame_type {
        FrameType::MethodFrame => "METHOD_FRAME",
        FrameType::NativeFrame => "NATIVE_FRAME",
        FrameType::JvmInternalFrame => "JVM_INTERNAL_FRAME",
        FrameType::KernelFrame => "KERNEL_FRAME",
        FrameType::RuntimeFrame => "RUNTIME_FRAME",
        FrameType::UnknownFrame => "UNKNOWN_FRAME",
    }
}

/// Profile 类型的报告标签（§12.4 第一行）。
#[must_use]
pub fn profile_type_tag(profile_type: ProfileType) -> &'static str {
    match profile_type {
        ProfileType::CpuSampling => "CPU",
        ProfileType::WallClockSampling => "WALL_CLOCK",
        ProfileType::AllocationSampling => "ALLOCATION",
        ProfileType::LockContentionSampling => "LOCK_CONTENTION",
        ProfileType::OffCpuProfiling => "OFF_CPU",
        ProfileType::NativeProfiling => "NATIVE",
        ProfileType::MixedProfiling => "MIXED",
        ProfileType::Unknown => "UNKNOWN",
    }
}

/// 未归属线程的占位串（§12.1「线程身份不完整」的判据）。
pub const UNATTRIBUTED_THREAD: &str = "<unattributed>";

/// Native 身份的可读符号（kernel 帧只留一个串）。
fn native_symbol(module: Option<&str>, symbol: Option<&str>) -> String {
    match (module, symbol) {
        (Some(module), Some(symbol)) => format!("{module}!{symbol}"),
        (Some(module), None) => format!("{module}!?"),
        (None, Some(symbol)) => symbol.to_string(),
        (None, None) => "<native>".to_string(),
    }
}

/// 宽度的口径来源（§7.2 + 计划 Stage 5.1「宽度=聚合权重或声明估计值」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeightBasis {
    /// 聚合权重：样本权重沿栈路径累加，单位由 [`WeightBasis::unit`] 声明
    Aggregated {
        /// 权重单位
        unit: WeightUnit,
        /// 权重语义
        semantics: WeightSemantics,
    },
    /// 显式声明的估计值：调用方给出宽度并写明依据（`basis` 文本必须非空）
    DeclaredEstimate {
        /// 估计依据（如「按采样周期 10ms 折算的近似 CPU 时间」）
        basis: String,
        /// 折算后的单位
        unit: WeightUnit,
    },
    /// 只有样本计数：**不得**用作布局宽度（§7.1）
    CountOnly,
}

impl WeightBasis {
    /// 单位（`CountOnly` 没有宽度单位，返回 `None` 而不是「Count」）。
    #[must_use]
    pub const fn unit(&self) -> Option<WeightUnit> {
        match self {
            Self::Aggregated { unit, .. } | Self::DeclaredEstimate { unit, .. } => Some(*unit),
            Self::CountOnly => None,
        }
    }

    /// 该口径能否参与主布局。
    #[must_use]
    pub const fn has_width(&self) -> bool {
        !matches!(self, Self::CountOnly)
    }

    /// §7.3「必须显示单位」的产物。
    #[must_use]
    pub fn unit_label(&self) -> String {
        match self.unit() {
            Some(unit) => unit_tag(unit).to_string(),
            None => "COUNT".to_string(),
        }
    }
}

/// 根节点形态（§6.5 四种）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RootMode {
    /// Profile 级根：全部栈并到一个虚拟根
    #[default]
    ProfileRoot,
    /// 线程根：按线程分成多个顶层分支（§11.1）
    ThreadRoot,
    /// 指定调用上下文
    Context(String),
    /// 过滤后的逻辑根
    Filtered(String),
}

impl RootMode {
    /// 全部取值（供枚举基数守护）。
    pub const ALL: [RootMode; 4] = [
        RootMode::ProfileRoot,
        RootMode::ThreadRoot,
        RootMode::Context(String::new()),
        RootMode::Filtered(String::new()),
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::ProfileRoot => "PROFILE_ROOT",
            Self::ThreadRoot => "THREAD_ROOT",
            Self::Context(_) => "CONTEXT",
            Self::Filtered(_) => "FILTERED",
        }
    }
}

/// 调用栈方向（§6.4「调用栈方向统一」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StackDirection {
    /// 采集侧已按「根在前、叶子在后」给出（domain §18.4-1 的默认读法）
    #[default]
    RootFirst,
    /// 采集侧给的是「栈顶在前」，建树前翻转
    LeafFirst,
}

impl StackDirection {
    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::RootFirst => "ROOT_FIRST",
            Self::LeafFirst => "LEAF_FIRST",
        }
    }
}

/// 同级节点排序（§8.5 五种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    /// 保留采集器/原始栈顺序（§8.5 末句）
    SourceOrder,
    /// 权重降序（默认，以突出主要调用路径）
    #[default]
    WeightDescending,
    /// 展示名字母序
    Alphabetical,
    /// 自身权重降序（Self 视图用）
    SelfDescending,
}

impl SortOrder {
    /// §8.5 原文列举的五种里本层能真做的四种（`Method Name` / `Package Grouping`
    /// 需要包前缀切分，属 UI 侧聚合视图，不在此声明）。
    pub const ALL: [SortOrder; 4] = [
        SortOrder::SourceOrder,
        SortOrder::WeightDescending,
        SortOrder::Alphabetical,
        SortOrder::SelfDescending,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::SourceOrder => "SOURCE_ORDER",
            Self::WeightDescending => "WEIGHT_DESCENDING",
            Self::Alphabetical => "ALPHABETICAL",
            Self::SelfDescending => "SELF_DESCENDING",
        }
    }
}

/// 火焰图节点（§5.2）。
///
/// 注意 §5.6：**Method Identity 表示方法本身，Node Identity 表示该方法在这棵树里
/// 的节点实例**。所以这里同时有 `node_id`（树内唯一）与 `identity`（可跨节点重复），
/// 二者不可互换——同一方法出现在两条调用路径上就是两个节点，各自的 Total 才可比。
#[derive(Debug, Clone, PartialEq)]
pub struct FlameNode {
    /// 节点标识（树内下标，§5.6 Node Identity）
    pub node_id: usize,
    /// 父节点（根为 `None`）
    pub parent: Option<usize>,
    /// 深度（根为 0，§8.3）
    pub depth: u32,
    /// 帧身份（§5.3）
    pub identity: FrameIdentity,
    /// 展示名（§5.2 DisplayName，永不参与合并）
    pub display_name: String,
    /// 帧类型（§5.2 FrameType）
    pub frame_type: FrameType,
    /// 是否内联帧（§6.3 Inline Frame 影响身份）
    pub inline: bool,
    /// 自身权重（§7.5 Self）
    pub self_weight: f64,
    /// 累计权重（§7.5 Total）
    pub total_weight: f64,
    /// 自身命中样本数
    pub self_samples: u64,
    /// 路径经过样本数
    pub total_samples: u64,
    /// 子节点（保持插入顺序，§8.5 的 Source Order 以此为准）
    pub children: Vec<usize>,
    /// 该节点是否来自不完整证据（截断栈 / 未解析身份）
    pub incomplete: bool,
}

impl FlameNode {
    /// 主布局可用宽度：零权重与「只有计数」的口径都返回 `None`。
    ///
    /// §7.7 要求零权重节点默认不参与主布局但保留元数据，所以这里返回 `None`
    /// 而不是把节点从树里删掉——删了就等于改了统计值。
    #[must_use]
    pub fn layout_weight(&self, basis: &WeightBasis) -> Option<f64> {
        if basis.has_width() && self.total_weight > 0.0 {
            Some(self.total_weight)
        } else {
            None
        }
    }

    /// 是否零权重节点（§7.7）。
    #[must_use]
    pub fn is_zero_weight(&self) -> bool {
        self.total_weight == 0.0 && self.self_weight == 0.0
    }

    /// 占根节点总量的百分比（§7.4 原文公式）。
    #[must_use]
    pub fn percentage_of(&self, root_total: f64) -> Option<f64> {
        (root_total > 0.0).then(|| self.total_weight / root_total * 100.0)
    }

    /// 子节点权重之和（§7.6 父子校验的左半边）。
    #[must_use]
    pub fn children_total(&self, nodes: &[FlameNode]) -> f64 {
        self.children.iter().map(|id| nodes[*id].total_weight).sum()
    }

    /// 父子权重差（§7.6：差值通常对应父节点自身权重）。
    ///
    /// 返回负数意味着数据有问题（子 > 父），本层只报告不修正——§7.6 末句
    /// 明令「不应静默修正原始统计值」。
    #[must_use]
    pub fn parent_child_gap(&self, nodes: &[FlameNode]) -> f64 {
        self.total_weight - self.children_total(nodes)
    }
}

/// 建树过程的观测计数（§12.1 的可解释性证据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TreeStats {
    /// 成功吸收的栈数
    pub stacks_absorbed: u64,
    /// 见过的帧数
    pub frames_seen: u64,
    /// 归并掉的帧数（`frames_seen - 新增节点数`）
    pub frames_merged: u64,
    /// 零权重节点数（§7.7）
    pub zero_weight_nodes: u64,
    /// 不完整节点数（§12.3）
    ///
    /// 与 [`TreeStats::truncated_stacks`] 是两个概念：前者数节点（一条截断栈会
    /// 让路径上每个节点都不完整），后者数栈。混用会让「有 3 条截断栈」与
    /// 「有 47 个不完整节点」在报告里变成同一件事。
    pub incomplete_nodes: u64,
    /// 证据不完整的栈数（截断 / 部分 / 回溯失败，§6.4）
    pub truncated_stacks: u64,
    /// 被拒绝的栈数（口径不符）
    pub refused_stacks: u64,
    /// 无效权重数（非有限 / `SampleWeight::is_valid()` 为假）
    pub invalid_weights: u64,
    /// 最大栈深度
    pub max_depth: u32,
}

/// 拒绝吸收一条栈的理由（§18 五语义在本层的落点）。
///
/// 不 derive `Eq`：[`AbsorbRefusal::NotFinite`] 携带 f64，浮点只有 `PartialEq`。
#[derive(Debug, Clone, PartialEq)]
pub enum AbsorbRefusal {
    /// 权重口径与本数据集声明的可加性上下文不符（含跨 Recording）
    NotSummable {
        /// 已声明的上下文
        declared: AggregationContext,
        /// 本次样本的上下文
        observed: AggregationContext,
    },
    /// 权重非有限（NaN / ±inf）
    NotFinite(f64),
    /// 权重记录本身不合格
    InvalidWeight,
    /// 权重语义与 Profile 类型不相容（§18.3-5）
    InconsistentProfileType {
        /// 数据集声明的 Profile 类型
        profile_type: ProfileType,
        /// 样本携带的权重语义
        semantics: WeightSemantics,
    },
}

impl AbsorbRefusal {
    /// 可直接写进报告的说明。
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            Self::NotSummable { .. } => {
                "权重口径与数据集声明不一致，未参与求和（§9.5 可加性判据）".to_string()
            }
            Self::NotFinite(value) => format!("权重非有限（{value}），不得进入累加"),
            Self::InvalidWeight => "权重记录缺单位或语义，按不合格处理".to_string(),
            Self::InconsistentProfileType { .. } => {
                "权重语义与 Profile 类型不相容，未参与求和（§18.3-5）".to_string()
            }
        }
    }
}

/// 火焰树（§5.1 RootNode + NodeCount + MaxDepth）。
#[derive(Debug, Clone, PartialEq)]
pub struct FlameTree {
    /// 节点池（下标即 `node_id`）
    pub nodes: Vec<FlameNode>,
    /// 根节点下标
    pub root: usize,
    /// 最大深度
    pub max_depth: u32,
    /// 建树计数
    pub stats: TreeStats,
}

impl FlameTree {
    /// 节点数（§5.1 NodeCount）。
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 根节点总量（§7.4 的分母）。
    #[must_use]
    pub fn root_total(&self) -> f64 {
        self.nodes[self.root].total_weight
    }

    /// 深度受限的节点遍历（§8.7「深度限制」）：返回深度 ≤ `max_depth` 的节点下标。
    #[must_use]
    pub fn nodes_within_depth(&self, max_depth: u32) -> Vec<usize> {
        self.nodes
            .iter()
            .filter(|node| node.depth <= max_depth)
            .map(|node| node.node_id)
            .collect()
    }

    /// 子节点排序（§8.5）。默认 Weight Descending，次键为身份键升序——
    /// 与 `analysis-cpu` 的 `ORDER_RULE` 同口径，保证并列权重不随哈希迭代变化。
    #[must_use]
    pub fn sorted_children(&self, node: usize, order: SortOrder) -> Vec<usize> {
        let source = self.nodes[node].children.clone();
        if order == SortOrder::SourceOrder {
            return source;
        }
        let mut keyed: Vec<(f64, String, usize)> = source
            .iter()
            .map(|id| {
                let child = &self.nodes[*id];
                let weight = match order {
                    SortOrder::WeightDescending => child.total_weight,
                    SortOrder::SelfDescending => child.self_weight,
                    SortOrder::Alphabetical | SortOrder::SourceOrder => 0.0,
                };
                let secondary = match order {
                    SortOrder::Alphabetical => child.display_name.clone(),
                    _ => child.identity.key(),
                };
                (weight, secondary, *id)
            })
            .collect();
        // 权重降序用 partial_cmp：NaN 已被 `absorb_stack` 拦住，这里遇到
        // 不可比的情况退到次键而不是 panic。
        keyed.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        keyed.into_iter().map(|(_, _, id)| id).collect()
    }

    /// §6.6 Folded Stack 中间表示：`a;b;c 权重` 一行一栈。
    ///
    /// 转义规则见 [`escape_frame`]。产出的行序是节点池顺序（叶子在前），
    /// 调用方若需稳定文本顺序应自行排序——本函数不猜「你想要什么顺序」。
    #[must_use]
    pub fn folded_stacks(&self) -> Vec<String> {
        let mut rows = Vec::new();
        for node in &self.nodes {
            if node.node_id == self.root || node.self_weight <= 0.0 {
                continue;
            }
            let mut path: Vec<&FlameNode> = Vec::new();
            let mut cursor = Some(node);
            while let Some(current) = cursor {
                path.push(current);
                cursor = current.parent.map(|id| &self.nodes[id]);
                if cursor.is_some_and(|parent| parent.node_id == self.root) {
                    break;
                }
            }
            let joined = path
                .iter()
                .rev()
                .map(|entry| escape_frame(&entry.display_name))
                .collect::<Vec<_>>()
                .join(&FRAME_SEPARATOR.to_string());
            rows.push(format!("{joined} {}", format_weight(node.self_weight)));
        }
        rows
    }
}

/// 帧分隔符（§6.6 示例用的就是分号）。
pub const FRAME_SEPARATOR: char = ';';

/// 转义帧文本里的分隔符、空格与反斜杠。
#[must_use]
pub fn escape_frame(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            FRAME_SEPARATOR => out.push_str("\\;"),
            ' ' => out.push_str("\\ "),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

/// [`escape_frame`] 的逆运算。
#[must_use]
pub fn unescape_frame(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some(';') => out.push(FRAME_SEPARATOR),
            Some(' ') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// 稳定的权重文本（导出与 folded 共用，避免两次运行末位不同）。
#[must_use]
pub fn format_weight(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value:.6}")
    }
}

/// 按分隔符切分帧链（识别 `\;` 转义）。
#[must_use]
pub fn split_frames(line: &str) -> Vec<String> {
    let mut frames = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                current.push('\\');
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            FRAME_SEPARATOR => {
                frames.push(unescape_frame(&current));
                current.clear();
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        frames.push(unescape_frame(&current));
    }
    frames
}

/// 建树器（§6.1~§6.5）。
///
/// # 为什么可加性判据在这里而不是调用方
///
/// 火焰图最容易出的错是「把 CPU 采样和 wall-clock 采样画进同一棵树」——出来的图
/// 一模一样，数字却毫无意义。本类型在构造时就固化 [`AggregationContext`]，
/// `absorb_*` 一律用 domain 的 [`AggregationContext::may_sum_with`] 与
/// [`SampleWeight::summable_with`] 判定，没有任何一条路径能绕过它求和。
#[derive(Debug, Clone)]
pub struct FlameTreeBuilder {
    declared: AggregationContext,
    basis: WeightBasis,
    root_mode: RootMode,
    direction: StackDirection,
    tree: FlameTree,
    /// (父节点, 身份键) → 节点下标（§6.3 合并槽位）
    slots: HashMap<(Option<usize>, String), usize>,
}

impl FlameTreeBuilder {
    /// 声明口径并建出根节点。
    ///
    /// `profile_type` 与 `recording_id` 由调用方给出而不是从样本猜：`Stack` 有
    /// recording 但没有 Profile 类型（它在 `Recording`/`ProfileSession` 上），
    /// 反查会让「调用方没说」变成「可视化层替它说」。
    #[must_use]
    pub fn new(
        recording_id: RecordingId,
        profile_type: ProfileType,
        basis: WeightBasis,
        unit: WeightUnit,
        semantics: WeightSemantics,
    ) -> Self {
        let declared = AggregationContext {
            recording_id,
            profile_type,
            unit,
            semantics,
            // 火焰图吃的是样本权重，不是累计计数器；计数器口径必须由调用方
            // 先差分再喂进来，这里不接受「直接累加计数器」。
            is_cumulative_counter: false,
        };
        let mut tree = FlameTree {
            nodes: Vec::new(),
            root: 0,
            max_depth: 0,
            stats: TreeStats::default(),
        };
        let root_label = match &basis {
            // §6.5：线程根模式下根只是容器，真实线程分支由 thread 分量决定
            WeightBasis::CountOnly => "all samples".to_string(),
            _ => "all".to_string(),
        };
        let root = FlameNode {
            node_id: 0,
            parent: None,
            depth: 0,
            identity: FrameIdentity::Container {
                // 构树时先占默认形态，`build()` 里按最终声明的 root_mode 回填
                role: format!("profile-root:{}", RootMode::default().tag()),
            },
            display_name: root_label,
            frame_type: FrameType::UnknownFrame,
            inline: false,
            self_weight: 0.0,
            total_weight: 0.0,
            self_samples: 0,
            total_samples: 0,
            children: Vec::new(),
            incomplete: false,
        };
        tree.nodes.push(root);
        Self {
            declared,
            basis,
            root_mode: RootMode::default(),
            direction: StackDirection::default(),
            tree,
            slots: HashMap::new(),
        }
    }

    /// 声明的根节点形态。
    #[must_use]
    pub fn root_mode(mut self, mode: RootMode) -> Self {
        self.root_mode = mode;
        self
    }

    /// 声明的栈方向。
    #[must_use]
    pub fn direction(mut self, direction: StackDirection) -> Self {
        self.direction = direction;
        self
    }

    /// 已声明的可加性上下文（供报告披露）。
    #[must_use]
    pub const fn context(&self) -> &AggregationContext {
        &self.declared
    }

    /// 吸收一条栈。
    ///
    /// `weight` 为 `None` 表示这条栈只有命中计数：节点仍然建树（否则树形会随
    /// 权重有无而变形），但宽度不进 Total，且 `CountOnly` 口径下整个数据集
    /// 都不允许出布局宽度。
    pub fn absorb_stack(
        &mut self,
        stack: &Stack,
        weight: Option<&SampleWeight>,
    ) -> Result<(), AbsorbRefusal> {
        if let Some(weight) = weight {
            if !weight.is_valid() {
                self.tree.stats.invalid_weights += 1;
                return Err(AbsorbRefusal::InvalidWeight);
            }
            if !weight.value.is_finite() {
                self.tree.stats.invalid_weights += 1;
                return Err(AbsorbRefusal::NotFinite(weight.value));
            }
            if !weight.is_consistent_with(self.declared.profile_type) {
                self.tree.stats.refused_stacks += 1;
                return Err(AbsorbRefusal::InconsistentProfileType {
                    profile_type: self.declared.profile_type,
                    semantics: weight.semantics,
                });
            }
            let observed = AggregationContext {
                recording_id: stack.recording_id,
                profile_type: self.declared.profile_type,
                unit: weight.unit,
                semantics: weight.semantics,
                is_cumulative_counter: false,
            };
            // 单位/语义/Recording 三项由 domain 裁决，本层只补一个更严的
            // `summable_with`：它是 §18.3 的「同一份权重才能相加」，跨语义直接拒。
            if !observed.may_sum_with(&self.declared) || !self.summable_against_declared(weight) {
                self.tree.stats.refused_stacks += 1;
                return Err(AbsorbRefusal::NotSummable {
                    declared: self.declared.clone(),
                    observed,
                });
            }
        }
        if stack.frames.is_empty() {
            self.tree.stats.refused_stacks += 1;
            return Err(AbsorbRefusal::InvalidWeight);
        }

        let truncated = matches!(
            stack.stack_status,
            StackStatus::Truncated | StackStatus::Partial | StackStatus::UnwindFailed
        );
        if truncated {
            self.tree.stats.truncated_stacks += 1;
        }

        // §6.5 线程根：线程分量参与第一层槽位，不同线程不得共用一个分支。
        let thread_token = match self.root_mode {
            RootMode::ThreadRoot => Some(
                stack
                    .thread_id
                    .as_ref()
                    .map(|id| format!("{}#{}", id.jvm_instance_id, id.jvm_thread_id))
                    .unwrap_or_else(|| UNATTRIBUTED_THREAD.to_string()),
            ),
            _ => None,
        };

        let value = weight.map(|weight| weight.value).unwrap_or(0.0);
        let counted = u64::from(!stack.frames.is_empty());
        let ordered: Vec<&Frame> = match self.direction {
            StackDirection::RootFirst => stack.frames.iter().collect(),
            StackDirection::LeafFirst => stack.frames.iter().rev().collect(),
        };

        self.tree.stats.stacks_absorbed += 1;
        self.tree.stats.frames_seen += ordered.len() as u64;
        self.tree.stats.max_depth = self.tree.stats.max_depth.max(ordered.len() as u32);

        let mut parent = self.tree.root;
        // 同一条栈内已进过 Total 的节点（递归只计一次，§13.3 禁止把深度当耗时）
        let mut counted_once: HashSet<usize> = HashSet::new();
        if let Some(token) = thread_token {
            let branch = self.thread_branch(&token, parent);
            // 线程分支同样在路径上：它的 Total 决定根宽度（§7.6 父子校验要自洽）
            self.add_total(branch, value, counted, &mut counted_once);
            parent = branch;
        }
        for frame in ordered {
            let identity = FrameIdentity::of(frame);
            let incomplete = !identity.is_resolved()
                || matches!(
                    frame.symbolization_status,
                    SymbolizationStatus::Failed | SymbolizationStatus::Partial
                )
                || truncated;
            let next = self.child_of(parent, &identity, frame, incomplete);
            self.add_total(next, value, counted, &mut counted_once);
            parent = next;
        }
        // Self 只落叶子（§2.4 / §7.5）：中间层的自身开销由它自己的叶子子节点承担，
        // 在这里给每个节点都加 Self 会让 ΣSelf 远大于根总量。
        if parent != self.tree.root {
            self.tree.nodes[parent].self_weight += value;
            self.tree.nodes[parent].self_samples += counted;
        }
        Ok(())
    }

    /// 路径节点进一次 Total（同栈重复只计一次）。
    fn add_total(
        &mut self,
        node: usize,
        value: f64,
        counted: u64,
        counted_once: &mut HashSet<usize>,
    ) {
        if counted_once.insert(node) {
            let node = &mut self.tree.nodes[node];
            node.total_weight += value;
            node.total_samples += counted;
        }
    }

    /// 权重是否与已声明语义可加（用 domain 的 [`SampleWeight::summable_with`]）。
    fn summable_against_declared(&self, weight: &SampleWeight) -> bool {
        let declared = SampleWeight::raw(1.0, self.declared.unit, self.declared.semantics);
        declared.summable_with(weight)
    }

    /// 取或建线程分支节点（§11.1）。
    fn thread_branch(&mut self, token: &str, root: usize) -> usize {
        let key = (Some(root), format!("T|{token}"));
        if let Some(existing) = self.slots.get(&key) {
            return *existing;
        }
        let id = self.push_node(
            root,
            FrameIdentity::Container {
                role: format!("thread:{token}"),
            },
            FrameType::UnknownFrame,
            false,
            token == UNATTRIBUTED_THREAD,
        );
        self.slots.insert(key, id);
        id
    }

    /// 取或建子节点（§6.2 栈归并 + §6.3 合并规则）。
    fn child_of(
        &mut self,
        parent: usize,
        identity: &FrameIdentity,
        frame: &Frame,
        incomplete: bool,
    ) -> usize {
        let key = (Some(parent), identity.key());
        if let Some(existing) = self.slots.get(&key) {
            // 已存在：合并，不新增节点。内联/不完整标记按「任一为真即为真」合并——
            // 证据只要出现过一次就必须一直看得见。
            let node = &mut self.tree.nodes[*existing];
            node.incomplete |= incomplete;
            node.inline |= matches!(
                frame.inline_status,
                jpa_domain::profile::FrameProvenance::RecoveredInlineFrame
            );
            self.tree.stats.frames_merged += 1;
            return *existing;
        }
        let inline = matches!(
            frame.inline_status,
            jpa_domain::profile::FrameProvenance::RecoveredInlineFrame
        );
        let id = self.push_node(
            parent,
            identity.clone(),
            frame.frame_type,
            inline,
            incomplete,
        );
        self.slots.insert(key, id);
        id
    }

    /// 追加一个节点并同步父子/深度/计数。
    fn push_node(
        &mut self,
        parent: usize,
        identity: FrameIdentity,
        frame_type: FrameType,
        inline: bool,
        incomplete: bool,
    ) -> usize {
        let depth = self.tree.nodes[parent].depth + 1;
        let display_name = identity.label();
        let id = self.tree.nodes.len();
        self.tree.nodes.push(FlameNode {
            node_id: id,
            parent: Some(parent),
            depth,
            identity,
            display_name,
            frame_type,
            inline,
            self_weight: 0.0,
            total_weight: 0.0,
            self_samples: 0,
            total_samples: 0,
            children: Vec::new(),
            incomplete,
        });
        self.tree.nodes[parent].children.push(id);
        self.tree.max_depth = self.tree.max_depth.max(depth);
        id
    }

    /// 完成建树：回填根的总量、零权重节点计数。
    ///
    /// 根的 Total 取「子节点之和」而不是「样本权重之和」：样本权重之和要经过
    /// `CountOnly` 分支，而根在这里只是容器（§6.5），它的宽度必须与
    /// §7.6 的父子校验自洽。
    #[must_use]
    pub fn build(mut self) -> FlameTree {
        let root = self.tree.root;
        let root_total = self.tree.nodes[root].children_total(&self.tree.nodes);
        let root_samples = self
            .tree
            .nodes
            .iter()
            .filter(|node| node.parent == Some(root))
            .map(|node| node.total_samples)
            .sum();
        self.tree.nodes[root].total_weight = root_total;
        self.tree.nodes[root].total_samples = root_samples;
        // 根的身份带 root_mode：`Context`/`Filtered` 模式下它不是「全部栈」，
        // 身份键必须能区分两种根，否则两套图的 folded/collapsed 会误合并。
        self.tree.nodes[root].identity = FrameIdentity::Container {
            role: format!("profile-root:{}", self.root_mode.tag()),
        };
        self.tree.stats.zero_weight_nodes = self
            .tree
            .nodes
            .iter()
            // 根是容器而不是数据（§6.5）：它自身永无 Self，子节点全为 0 权重时
            // 它的 Total 也是 0，把它计入零权重节点会虚报一个并不存在的数据缺陷。
            .filter(|node| node.node_id != root && node.is_zero_weight())
            .count() as u64;
        // 不完整节点按建树后的标记重新数：`child_of` 会把后来的不完整证据合并到
        // 已存在的节点上（`incomplete |= …`），在 `push_node` 里计数会漏掉这一类。
        self.tree.stats.incomplete_nodes = self
            .tree
            .nodes
            .iter()
            .filter(|node| node.node_id != root && node.incomplete)
            .count() as u64;
        self.tree
    }
}

/// §12.1 列举的七类质量提示 + 元数据完整性。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlameQuality {
    /// 样本丢失
    pub missing_samples: u64,
    /// 栈截断
    pub truncated_stacks: u64,
    /// 未解析方法
    pub unresolved_frames: u64,
    /// Unknown 帧
    pub unknown_frames: u64,
    /// 线程身份不完整
    pub threads_incomplete: u64,
    /// 时间范围不完整
    pub time_range_incomplete: bool,
    /// 采样权重不确定（估计值口径）
    pub weight_uncertain: bool,
    /// 额外披露
    pub notes: Vec<String>,
}

impl FlameQuality {
    /// 是否有任何提示需要展示（§12.1 的「必须能够展示」在 UI 侧的触发条件）。
    #[must_use]
    pub fn has_disclosure(&self) -> bool {
        self.missing_samples > 0
            || self.truncated_stacks > 0
            || self.unresolved_frames > 0
            || self.unknown_frames > 0
            || self.threads_incomplete > 0
            || self.time_range_incomplete
            || self.weight_uncertain
            || !self.notes.is_empty()
    }

    /// 提示条数（供 §16.7 FG-016 断言「有东西可展示」）。
    #[must_use]
    pub fn hint_count(&self) -> usize {
        [
            self.missing_samples > 0,
            self.truncated_stacks > 0,
            self.unresolved_frames > 0,
            self.unknown_frames > 0,
            self.threads_incomplete > 0,
            self.time_range_incomplete,
            self.weight_uncertain,
        ]
        .into_iter()
        .filter(|flag| *flag)
        .count()
    }
}

/// §12.2 的四个渲染侧质量等级。
///
/// 这是**可解释性分级**而不是评分：只由已披露的观测计数映射而来，
/// 不回写、不修正任何统计值（与 `domain::profile::QualitySummary:1554` 的
/// 「只记录观测值，不打分」同纪律）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QualityGrade {
    /// 无提示
    High,
    /// 少量提示
    Acceptable,
    /// 明显缺失
    Degraded,
    /// 不足以出图
    Insufficient,
}

impl QualityGrade {
    /// 全部取值（§12.2 四档）。
    pub const ALL: [QualityGrade; 4] = [
        QualityGrade::High,
        QualityGrade::Acceptable,
        QualityGrade::Degraded,
        QualityGrade::Insufficient,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::High => "HIGH",
            Self::Acceptable => "ACCEPTABLE",
            Self::Degraded => "DEGRADED",
            Self::Insufficient => "INSUFFICIENT",
        }
    }

    /// 由观测计数映射等级。
    ///
    /// 阈值写在这里而不是散在 UI：同一份数据在 CLI 和桌面端必须给出同一个等级，
    /// 否则 parity 测试会变成「两边各自解释」。
    #[must_use]
    pub fn from_disclosure(quality: &FlameQuality, stacks: u64) -> Self {
        if stacks == 0 {
            return Self::Insufficient;
        }
        let hints = quality.hint_count();
        let affected = quality
            .missing_samples
            .saturating_add(quality.unresolved_frames)
            .saturating_add(quality.unknown_frames);
        // 比例用整数比较，避免任何一侧转 f64 后在极小样本上抖动。
        if hints >= 5 || affected >= stacks {
            Self::Insufficient
        } else if affected.saturating_mul(4) >= stacks
            || (quality.truncated_stacks > 0 && affected.saturating_mul(10) >= stacks)
        {
            Self::Degraded
        } else if quality.has_disclosure() {
            Self::Acceptable
        } else {
            Self::High
        }
    }
}

/// 火焰图数据集（§5.1 全字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct FlameGraphDataset {
    /// 数据集标识（§5.1 DatasetId）
    pub dataset_id: String,
    /// 所属 Recording
    pub recording_id: RecordingId,
    /// Profile 类型
    pub profile_type: ProfileType,
    /// 权重口径
    pub basis: WeightBasis,
    /// 时间范围（unix 毫秒闭区间）
    pub time_range: Option<(i64, i64)>,
    /// 线程范围说明（§5.1 ThreadScope）
    pub thread_scope: String,
    /// 过滤范围说明（§5.1 FilterScope）
    pub filter_scope: String,
    /// 根节点与节点池
    pub tree: FlameTree,
    /// 质量摘要
    pub quality: FlameQuality,
    /// 分析版本（§5.1 AnalysisVersion）
    pub analysis_version: String,
    /// 来源追溯（§5.1 Provenance）
    pub provenance: Vec<String>,
    /// 建树方向（§6.4）
    pub direction: StackDirection,
    /// 根节点形态（§6.5）
    pub root_mode: RootMode,
}

impl FlameGraphDataset {
    /// 由建树器一次性产出。
    #[must_use]
    pub fn from_builder(builder: FlameTreeBuilder, dataset_id: impl Into<String>) -> Self {
        let direction = builder.direction;
        let root_mode = builder.root_mode.clone();
        let basis = builder.basis.clone();
        let declared = builder.declared.clone();
        let tree = builder.build();
        let stats = tree.stats;
        let unknown_frames = tree
            .nodes
            .iter()
            .filter(|node| matches!(node.identity, FrameIdentity::Unknown { .. }))
            .count() as u64;
        let threads_incomplete = tree
            .nodes
            .iter()
            .filter(|node| {
                matches!(
                    &node.identity,
                    FrameIdentity::Container { role } if role.contains(UNATTRIBUTED_THREAD)
                )
            })
            .count() as u64;
        let quality = FlameQuality {
            missing_samples: 0,
            truncated_stacks: stats.truncated_stacks,
            unresolved_frames: stats.invalid_weights,
            unknown_frames,
            threads_incomplete,
            time_range_incomplete: true,
            weight_uncertain: matches!(basis, WeightBasis::DeclaredEstimate { .. })
                || matches!(declared.semantics, WeightSemantics::Unknown),
            notes: Vec::new(),
        };
        Self {
            dataset_id: dataset_id.into(),
            recording_id: declared.recording_id,
            profile_type: declared.profile_type,
            basis,
            time_range: None,
            thread_scope: "ALL_THREADS".to_string(),
            filter_scope: "NONE".to_string(),
            tree,
            quality,
            analysis_version: crate::ANALYSIS_VERSION.to_string(),
            provenance: Vec::new(),
            direction,
            root_mode,
        }
    }

    /// 节点总数（§5.1 NodeCount）。
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.tree.node_count()
    }

    /// 根总量（§7.4 分母）。
    #[must_use]
    pub fn root_total(&self) -> f64 {
        self.tree.root_total()
    }

    /// 质量等级（§12.2）。
    #[must_use]
    pub fn grade(&self) -> QualityGrade {
        QualityGrade::from_disclosure(&self.quality, self.tree.stats.stacks_absorbed)
    }

    /// §12.4 要求的六项统计解释（图形说明必须能读出这些）。
    #[must_use]
    pub fn legend(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            (
                "PROFILE_TYPE".to_string(),
                profile_type_tag(self.profile_type).to_string(),
            ),
            (
                "WEIGHT_TYPE".to_string(),
                match &self.basis {
                    WeightBasis::Aggregated { semantics, .. } => {
                        semantics_tag(*semantics).to_string()
                    }
                    WeightBasis::DeclaredEstimate { basis, .. } => basis.clone(),
                    WeightBasis::CountOnly => "SAMPLE_COUNT".to_string(),
                },
            ),
            ("WEIGHT_UNIT".to_string(), self.basis.unit_label()),
            (
                "TIME_RANGE".to_string(),
                match self.time_range {
                    Some((start, end)) => format!("{start}~{end}"),
                    None => "未记录".to_string(),
                },
            ),
            (
                "SAMPLE_COUNT".to_string(),
                self.tree.stats.stacks_absorbed.to_string(),
            ),
            ("QUALITY".to_string(), self.grade().tag().to_string()),
        ];
        rows.push(("NODE_COUNT".to_string(), self.node_count().to_string()));
        rows.push(("MAX_DEPTH".to_string(), self.tree.max_depth.to_string()));
        rows.push((
            "STACK_DIRECTION".to_string(),
            self.direction.tag().to_string(),
        ));
        rows.push(("ROOT_MODE".to_string(), self.root_mode.tag().to_string()));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::profile::{Frame, JavaFrameIdentity, NativeFrameIdentity, Stack};

    fn java(class: &str, method: &str, descriptor: &str) -> Frame {
        let mut frame = Frame::new(format!("{class}.{method}"), 0, FrameType::MethodFrame);
        frame.java_identity = Some(JavaFrameIdentity {
            class_identity: Some(class.to_string()),
            class_loader_identity: None,
            class_name: Some(class.to_string()),
            method_name: Some(method.to_string()),
            method_descriptor: Some(descriptor.to_string()),
            class_version: None,
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        frame.symbol_name = Some(format!("{class}.{method}"));
        frame
    }

    fn stack_of(frames: Vec<Frame>) -> Stack {
        let mut stack = Stack::new(
            jpa_domain::ids::StackId::new(),
            jpa_domain::ids::RecordingId::new(),
            frames.len() as u32,
        );
        for (index, mut frame) in frames.into_iter().enumerate() {
            frame.frame_index = index as u32;
            stack.push_frame(frame);
        }
        stack
    }

    fn builder(unit: WeightUnit, semantics: WeightSemantics) -> FlameTreeBuilder {
        FlameTreeBuilder::new(
            jpa_domain::ids::RecordingId::new(),
            ProfileType::CpuSampling,
            WeightBasis::Aggregated { unit, semantics },
            unit,
            semantics,
        )
    }

    #[test]
    fn identity_key_separates_class_loaders_with_the_same_display_name() {
        let mut left = java("com.Foo", "run", "()V");
        let right = java("com.Foo", "run", "()V");
        left.java_identity
            .as_mut()
            .expect("刚设置过")
            .class_loader_identity = Some("loader-1".to_string());
        assert_ne!(
            FrameIdentity::of(&left).key(),
            FrameIdentity::of(&right).key(),
            "§5.3 末句：仅凭展示名称合并会让不同 ClassLoader 混成一节点"
        );
        assert_eq!(
            FrameIdentity::of(&left).label(),
            FrameIdentity::of(&right).label(),
            "展示名相同正是这个问题的隐蔽之处"
        );
    }

    #[test]
    fn name_only_java_frame_falls_back_to_anonymous_and_is_flagged() {
        let mut frame = Frame::new("f1", 0, FrameType::MethodFrame);
        frame.symbol_name = Some("com.Foo.run".to_string());
        let identity = FrameIdentity::of(&frame);
        assert!(
            !identity.is_resolved(),
            "只有方法名不构成身份（§18.1-5），必须落到 Unknown 档"
        );
        assert_eq!(identity.kind_tag(), "UNKNOWN");
    }

    #[test]
    fn kernel_and_jvm_internal_frames_keep_their_own_kind() {
        let mut kernel = Frame::new("k1", 0, FrameType::KernelFrame);
        kernel.native_identity = Some(NativeFrameIdentity {
            module: None,
            symbol_name: Some("native_write".to_string()),
            build_id: None,
            instruction_offset: None,
            symbol_file: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        assert_eq!(FrameIdentity::of(&kernel).kind_tag(), "KERNEL");
        assert!(
            !FrameIdentity::of(&kernel).is_resolved(),
            "只有符号名的内核帧仍不可定位（§7.4 `is_locatable`），不得声称已知身份"
        );
        let mut located = kernel.clone();
        located.native_identity.as_mut().expect("刚设置过").build_id = Some("build-1".to_string());
        assert!(
            FrameIdentity::of(&located).is_resolved(),
            "补上 Build ID 就够了，否则真数据会被永久标为未知"
        );
        assert_ne!(
            FrameIdentity::of(&kernel).key(),
            FrameIdentity::of(&located).key(),
            "可定位程度进合并键：不能把「只知道名字」与「知道是哪个构建」并成一个节点"
        );
        let internal = Frame::new("i1", 0, FrameType::JvmInternalFrame);
        let identity = FrameIdentity::of(&internal);
        assert_eq!(identity.kind_tag(), "JVM_INTERNAL");
        assert!(
            identity.is_resolved(),
            "§6.4：JVM 内部帧不能被当成无身份帧而丢弃"
        );
    }

    #[test]
    fn stacks_sharing_a_prefix_merge_into_one_branch() {
        // §6.2 的原文例子
        let unit = WeightUnit::Count;
        let mut b = builder(unit, WeightSemantics::SampleCount);
        let recording = b.declared.recording_id;
        for names in [
            vec!["A", "B", "C"],
            vec!["A", "B", "D"],
            vec!["A", "E", "F"],
        ] {
            let mut stack = stack_of(names.iter().map(|name| java(name, "run", "()V")).collect());
            stack.recording_id = recording;
            let weight = SampleWeight::raw(1.0, unit, WeightSemantics::SampleCount);
            b.absorb_stack(&stack, Some(&weight))
                .expect("同口径不该被拒");
        }
        let tree = b.build();
        assert_eq!(tree.node_count(), 1 + 6, "根 + A/B/C/D/E/F");
        assert_eq!(tree.root_total(), 3.0, "根宽度=三条栈的合计");
        let a = tree.nodes[tree.nodes[tree.root].children[0]].clone();
        assert_eq!(a.children.len(), 2, "A 下应有 B 与 E 两个分支");
        assert_eq!(a.total_weight, 3.0);
        assert_eq!(a.self_weight, 0.0, "非叶子不该有 Self");
    }

    #[test]
    fn recursive_identity_counts_total_once_and_keeps_two_nodes() {
        // §8.3 递归保留层级 + §13.3 禁止把深度当耗时
        let unit = WeightUnit::Count;
        let mut b = builder(unit, WeightSemantics::SampleCount);
        let recording = b.declared.recording_id;
        let mut stack = stack_of(vec![
            java("rec", "run", "()V"),
            java("fib", "run", "()V"),
            java("fib", "run", "()V"),
            java("base", "run", "()V"),
        ]);
        stack.recording_id = recording;
        b.absorb_stack(
            &stack,
            Some(&SampleWeight::raw(1.0, unit, WeightSemantics::SampleCount)),
        )
        .expect("同口径不该被拒");
        let tree = b.build();
        let fibs: Vec<&FlameNode> = tree
            .nodes
            .iter()
            .filter(|node| node.display_name == "fib#run()V")
            .collect();
        assert_eq!(fibs.len(), 2, "两个 fib 帧父节点不同，必须是两个节点");
        let first = fibs[0];
        assert_eq!(first.total_weight, 1.0, "同一条栈只计一次 Total");
        assert_eq!(first.self_weight, 0.0, "递归的中间层没有 Self");
    }

    #[test]
    fn cross_recording_weight_is_refused_without_touching_the_tree() {
        let unit = WeightUnit::Nanosecond;
        let mut b = builder(unit, WeightSemantics::CpuTimeEstimate);
        let foreign = stack_of(vec![java("com.Foo", "run", "()V")]);
        // `stack_of` 新建了一个 Recording，与 builder 声明的不同
        assert_ne!(foreign.recording_id, b.declared.recording_id);
        let weight = SampleWeight::raw(5.0, unit, WeightSemantics::CpuTimeEstimate);
        let refused = b.absorb_stack(&foreign, Some(&weight));
        assert!(
            matches!(refused, Err(AbsorbRefusal::NotSummable { .. })),
            "跨 Recording 相加被 §9.5 拒绝，否则图上会出现两个 Recording 混合的占比"
        );
        assert_eq!(b.build().node_count(), 1, "被拒的栈不该留下任何节点");
    }

    #[test]
    fn non_finite_weight_is_refused() {
        let unit = WeightUnit::Nanosecond;
        let mut b = builder(unit, WeightSemantics::CpuTimeEstimate);
        let mut stack = stack_of(vec![java("com.Foo", "run", "()V")]);
        stack.recording_id = b.declared.recording_id;
        let weight = SampleWeight::raw(f64::NAN, unit, WeightSemantics::CpuTimeEstimate);
        assert!(matches!(
            b.absorb_stack(&stack, Some(&weight)),
            Err(AbsorbRefusal::NotFinite(_))
        ));
    }

    #[test]
    fn count_only_basis_has_no_layout_width() {
        let mut b = FlameTreeBuilder::new(
            jpa_domain::ids::RecordingId::new(),
            ProfileType::WallClockSampling,
            WeightBasis::CountOnly,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
        );
        let recording = b.declared.recording_id;
        let mut stack = stack_of(vec![java("com.Foo", "run", "()V")]);
        stack.recording_id = recording;
        b.absorb_stack(&stack, None).expect("无权重也要建树");
        let tree = b.build();
        let leaf = *tree.nodes[tree.root].children.last().expect("有叶子");
        assert_eq!(tree.nodes[leaf].total_samples, 1, "计数仍然记账");
        assert_eq!(
            tree.nodes[leaf].layout_weight(&WeightBasis::CountOnly),
            None,
            "§7.1：只有计数时不得用节点数冒充宽度"
        );
    }

    #[test]
    fn zero_weight_node_is_flagged_and_excluded_from_main_layout() {
        let unit = WeightUnit::Nanosecond;
        let mut b = builder(unit, WeightSemantics::CpuTimeEstimate);
        let recording = b.declared.recording_id;
        let mut stack = stack_of(vec![java("com.Foo", "run", "()V")]);
        stack.recording_id = recording;
        b.absorb_stack(
            &stack,
            Some(&SampleWeight::raw(
                0.0,
                unit,
                WeightSemantics::CpuTimeEstimate,
            )),
        )
        .expect("零权重是合法观测值");
        let tree = b.build();
        let leaf = *tree.nodes[tree.root].children.last().expect("有叶子");
        assert!(tree.nodes[leaf].is_zero_weight());
        assert_eq!(
            tree.nodes[leaf].layout_weight(&WeightBasis::CountOnly),
            None
        );
        assert_eq!(
            tree.stats.zero_weight_nodes, 1,
            "§7.7：零权重节点要能被数出来"
        );
        assert_eq!(tree.node_count(), 2, "但不得从树里删除");
    }

    #[test]
    fn folded_round_trip_preserves_frames_with_separators() {
        let escaped = escape_frame("a\\;b c");
        assert_eq!(escaped, "a\\\\\\;b\\ c");
        assert_eq!(unescape_frame(&escaped), "a\\;b c");
        let line = format!("main;{escaped} 12");
        let frames = split_frames(line.rsplit_once(' ').expect("有权重").0);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1], "a\\;b c");
    }

    #[test]
    fn thread_root_splits_branches_per_stack_thread() {
        let unit = WeightUnit::Count;
        let mut b = builder(unit, WeightSemantics::SampleCount).root_mode(RootMode::ThreadRoot);
        let recording = b.declared.recording_id;
        for thread in [1u64, 2] {
            let mut stack = stack_of(vec![java("com.Foo", "run", "()V")]);
            stack.recording_id = recording;
            stack.thread_id = Some(crate_test_thread_id(thread));
            b.absorb_stack(
                &stack,
                Some(&SampleWeight::raw(1.0, unit, WeightSemantics::SampleCount)),
            )
            .expect("同口径不该被拒");
        }
        let tree = b.build();
        assert_eq!(tree.nodes[tree.root].children.len(), 2, "两个线程两个分支");
        assert_eq!(tree.root_total(), 2.0);
    }

    fn crate_test_thread_id(raw: u64) -> jpa_domain::thread::ThreadId {
        jpa_domain::thread::ThreadId {
            jvm_instance_id: jpa_domain::kernel::JvmInstanceId::new(),
            jvm_thread_id: raw,
            thread_type: jpa_domain::thread::ThreadType::Platform,
            native_thread_id: None,
        }
    }

    #[test]
    fn leaf_first_direction_reverses_the_path() {
        let unit = WeightUnit::Count;
        let mut b =
            builder(unit, WeightSemantics::SampleCount).direction(StackDirection::LeafFirst);
        let recording = b.declared.recording_id;
        let mut stack = stack_of(vec![java("leaf", "run", "()V"), java("root", "run", "()V")]);
        stack.recording_id = recording;
        b.absorb_stack(
            &stack,
            Some(&SampleWeight::raw(3.0, unit, WeightSemantics::SampleCount)),
        )
        .expect("同口径不该被拒");
        let tree = b.build();
        let first = tree.nodes[tree.root].children[0];
        assert_eq!(
            tree.nodes[first].display_name, "root#run()V",
            "翻转后 root 在前"
        );
        assert_eq!(
            tree.nodes[first].self_weight, 0.0,
            "Self 归叶子而不是数组末尾"
        );
    }

    #[test]
    fn parent_child_gap_reports_self_weight_and_is_never_silently_fixed() {
        let unit = WeightUnit::Count;
        let mut b = builder(unit, WeightSemantics::SampleCount);
        let recording = b.declared.recording_id;
        let mut stack = stack_of(vec![java("a", "run", "()V"), java("b", "run", "()V")]);
        stack.recording_id = recording;
        b.absorb_stack(
            &stack,
            Some(&SampleWeight::raw(4.0, unit, WeightSemantics::SampleCount)),
        )
        .expect("同口径不该被拒");
        let tree = b.build();
        let a = tree.nodes[tree.root].children[0];
        let gap = tree.nodes[a].parent_child_gap(&tree.nodes);
        assert_eq!(
            gap, tree.nodes[a].self_weight,
            "§7.6：差值对应父节点自身权重"
        );
    }

    #[test]
    fn weight_formatting_is_stable_for_integers_and_fractions() {
        assert_eq!(format_weight(12.0), "12");
        assert_eq!(format_weight(1.5), "1.500000");
    }

    #[test]
    fn grade_needs_stacks_and_degrades_with_hints() {
        assert_eq!(
            QualityGrade::from_disclosure(&FlameQuality::default(), 0),
            QualityGrade::Insufficient
        );
        assert_eq!(
            QualityGrade::from_disclosure(&FlameQuality::default(), 100),
            QualityGrade::High
        );
        let noisy = FlameQuality {
            unknown_frames: 40,
            unresolved_frames: 40,
            truncated_stacks: 10,
            time_range_incomplete: true,
            weight_uncertain: true,
            ..FlameQuality::default()
        };
        assert_eq!(
            QualityGrade::from_disclosure(&noisy, 100),
            QualityGrade::Insufficient,
            "提示铺满五条以上就说明这张图不足以支撑解释"
        );
        assert_eq!(QualityGrade::ALL.len(), 4);
    }
}
