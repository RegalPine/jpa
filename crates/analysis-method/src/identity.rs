//! 方法身份裁决（WP-P4-010，JPA-04-008 §4、JPA-02-007 §7.2/§9）。
//!
//! # 本模块解决的是什么
//!
//! 采样帧里带的是**字符串**（`JavaFrameIdentity` 的类名 / 方法名 / 描述符 / 类版本），
//! 而调用树与差分的合并键需要 `domain::method::MethodIdentity`（含 ClassLoader 与
//! 类定义版本）。这中间缺的不是「转换代码」而是一次**裁决**：证据不够时不能凑。
//!
//! JPA-04-008 §4.4 与 JPA-02-007 §7.2 各有半句禁令，合起来才是完整约束：
//!
//! | 原文 | 本层的落地方式 |
//! |---|---|
//! | §7.2「不得只由类名 + 方法名确定身份」 | [`UnresolvedReason::ClassNamePlusMethodNameOnly`]，且 [`IdentityLedger::impersonation_refusals`] 单独记账 |
//! | §7.2「必须包含所属类定义版本」 | 拿不到 [`ClassBinding`] 就 `Unresolved`，不填 `None` 蒙过去 |
//! | §4.4「不同版本的方法不能在缺乏映射证据时直接合并」 | 合并键含 `definition_version`；绑定证据只有 [`BindingEvidence::ArtifactDigest`] 与显式声明两档，后者必须在报告里标明不是内容寻址 |
//! | §4.2 ClassLoader 参与身份 | 绑定表以 `(ClassLoader 文本, 内部名)` 为键，文本不同即不同绑定 |
//! | §18.1-5（JPA-02-003）Frame 身份不能只由方法名确定 | 见第一行 |
//!
//! # 唯一裁决入口
//!
//! **`MethodIdentity::is_admissible()` 是身份能否被采信的判据，本模块不调用它以外的
//! 判据**（`crate::discipline::IDENTITY_GATE` 供测试逐字引用）。因此：
//!
//! - [`IdentityVerdict::Resolved`] 变体本身是公开的（外部能手搭一个），但**手搭出来的
//!   东西出不去**：`MethodIdentity` 只有两个出口——[`IdentityVerdict::admissible`] 与
//!   [`IdentityLedger::record`]，两处都在出口上再调一次 `is_admissible()`。因此约束点在
//!   泄漏面而不是构造面（`record_refuses_to_bank_an_inadmissible_identity` 就是专门
//!   手搭一个假 `Resolved` 来证这两道闸真的会拦）；[`resolve`] 是唯一「正常」的产生路径，
//!   且产生前同样过门；
//! - 裁决失败必须落成 [`UnresolvedReason`] 并被 [`IdentityLedger`] 计数，
//!   **不允许**「降级成一个粗糙身份继续跑」；
//! - 非 Java 帧（native / kernel / JVM 内部）走 [`IdentityVerdict::Anonymous`]，
//!   保留在图里但不冒充方法身份（JPA-04-008 §8.5「指标不可用时应明确标记，
//!   不得用零代替未知值」的同一条纪律用在身份维度上）。

use std::collections::HashMap;

use jpa_domain::class::ClassIdentity;
use jpa_domain::ids::ClassLoaderId;
use jpa_domain::kernel::JvmInstanceId;
use jpa_domain::method::{CodeArtifact, Method, MethodIdentity};
use jpa_domain::profile::{Frame, FrameOrigin, FrameType, JavaFrameIdentity, SymbolizationStatus};
use jpa_domain::quality::{ProfileQualityDimension, QualityIssue};

/// 类定义的绑定证据：把帧里的字符串身份换成 `(ClassLoaderId, definition_version)`。
///
/// 分两档而不是合一档，因为 §4.4 关心的是「有没有映射证据」：`CodeArtifact.digest`
/// 是内容寻址（同一份字节不管从哪个路径装载都是同一个类），而采集器声明的
/// `class_version` 只是自述——写报告时必须知道差在哪。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingEvidence {
    /// 内容指纹（`CodeArtifact.digest`）：digest 相同即同一份定义
    ArtifactDigest {
        /// 指纹值
        digest: String,
    },
    /// 采集器显式声明的类版本（次级证据，非内容寻址）
    DeclaredClassVersion {
        /// 声明值（如 `52.0`、`redefinition#3`）
        class_version: String,
    },
}

impl BindingEvidence {
    /// 是否为内容寻址证据（报告里要说明结论建立在哪种证据上）。
    #[must_use]
    pub const fn is_content_addressed(&self) -> bool {
        matches!(self, BindingEvidence::ArtifactDigest { .. })
    }

    /// 证据摘要（供报告逐字引用）。
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            BindingEvidence::ArtifactDigest { digest } => format!("内容指纹 {digest}"),
            BindingEvidence::DeclaredClassVersion { class_version } => {
                format!("声明类版本 {class_version}（非内容寻址）")
            }
        }
    }
}

/// 一个类定义在某个 ClassLoader 里的绑定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassBinding {
    /// 所属 ClassLoader
    pub class_loader_id: ClassLoaderId,
    /// 类定义版本（§7.2 必填分量）
    pub definition_version: u64,
    /// 绑定依据
    pub evidence: BindingEvidence,
}

/// 身份裁决失败的原因。
///
/// 每一条都对应规范里的一句「不得」，所以它同时是质量摘要的分类轴。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UnresolvedReason {
    /// 帧没有 `JavaFrameIdentity`（只有 `symbol_name` 或什么都没有）
    NoJavaIdentity,
    /// 类名缺失
    MissingClassName,
    /// 方法名缺失
    MissingMethodName,
    /// JVM 描述符缺失 ⇒ 重载无法区分，正是 §7.2 禁止的「类名 + 方法名」形态
    MissingDescriptor,
    /// 类身份字段为空（`class_identity` 缺失且无类名可推）
    EmptyClassIdentity,
    /// ClassLoader 与类版本都没能绑定到已知定义
    NoClassBinding,
    /// 符号解析未成功（`Partial` / `Failed` / `Unknown`）
    SymbolizationUnresolved,
    /// 只有「类名 + 方法名」，被拒绝冒充身份
    ClassNamePlusMethodNameOnly,
}

impl UnresolvedReason {
    /// 全部取值。
    pub const ALL: [UnresolvedReason; 8] = [
        UnresolvedReason::NoJavaIdentity,
        UnresolvedReason::MissingClassName,
        UnresolvedReason::MissingMethodName,
        UnresolvedReason::MissingDescriptor,
        UnresolvedReason::EmptyClassIdentity,
        UnresolvedReason::NoClassBinding,
        UnresolvedReason::SymbolizationUnresolved,
        UnresolvedReason::ClassNamePlusMethodNameOnly,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            UnresolvedReason::NoJavaIdentity => "帧无 Java 身份",
            UnresolvedReason::MissingClassName => "缺类名",
            UnresolvedReason::MissingMethodName => "缺方法名",
            UnresolvedReason::MissingDescriptor => "缺 JVM 描述符",
            UnresolvedReason::EmptyClassIdentity => "类身份为空",
            UnresolvedReason::NoClassBinding => "无 ClassLoader/类定义版本绑定",
            UnresolvedReason::SymbolizationUnresolved => "符号未解析",
            UnresolvedReason::ClassNamePlusMethodNameOnly => "退化为类名+方法名",
        }
    }

    /// 对应 JPA-02-012 §21.3 的问题类型（身份不明与符号未解析是两件事）。
    #[must_use]
    pub const fn quality_issue(self) -> QualityIssue {
        match self {
            UnresolvedReason::SymbolizationUnresolved | UnresolvedReason::NoJavaIdentity => {
                QualityIssue::UnresolvedSymbol
            }
            _ => QualityIssue::IdentityAmbiguity,
        }
    }

    /// 归属的质量维度（JPA-02-003 §16.1 的领域投影）。
    #[must_use]
    pub const fn quality_dimension(self) -> ProfileQualityDimension {
        match self {
            UnresolvedReason::SymbolizationUnresolved | UnresolvedReason::NoJavaIdentity => {
                ProfileQualityDimension::SymbolizationQuality
            }
            UnresolvedReason::NoClassBinding => ProfileQualityDimension::EnvironmentCompleteness,
            _ => ProfileQualityDimension::Completeness,
        }
    }
}

/// 非 Java 帧的匿名身份：保留在调用图里，但不声称是某个方法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnonymousFrame {
    /// 栈帧标识
    pub frame_id: String,
    /// 展示名（`模块!符号` 或原始符号，解析失败时是指令地址）
    pub label: String,
    /// 执行环境
    pub origin: FrameOrigin,
    /// 是否具备可复核定位（`Build ID` 或 `符号文件 + 偏移`）
    pub locatable: bool,
}

/// 一帧的身份裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityVerdict {
    /// 可采信的方法身份（唯一的合并键形态）
    Resolved(MethodIdentity),
    /// 非 Java 方法帧：匿名参与，不冒充方法
    Anonymous(AnonymousFrame),
    /// 证据不足：显式未决
    Unresolved {
        /// 栈帧标识（便于回谈原帧）
        frame_id: String,
        /// 未决原因
        reason: UnresolvedReason,
    },
}

impl IdentityVerdict {
    /// 裁决结论是否等价于「拿到了方法身份」。
    #[must_use]
    pub fn is_resolved(&self) -> bool {
        matches!(self, IdentityVerdict::Resolved(_))
    }

    /// 未决原因（若适用）。
    #[must_use]
    pub fn reason(&self) -> Option<UnresolvedReason> {
        match self {
            IdentityVerdict::Unresolved { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    /// 取出方法身份，取之前**再过一次**唯一判据。
    ///
    /// 这是本模块唯一的身份出口：即便有人手工搭了一个 `Resolved`，
    /// 没过 `is_admissible()` 也拿不到东西。
    #[must_use]
    pub fn admissible(self) -> Option<MethodIdentity> {
        match self {
            IdentityVerdict::Resolved(identity) if identity.is_admissible() => Some(identity),
            _ => None,
        }
    }
}

/// 把帧里的字符串身份解析成 `MethodIdentity` 所需的上下文。
///
/// 只有两类写入路径：[`SymbolContext::register_loader`]（ClassLoader 文本 → ID）与
/// [`SymbolContext::bind_class`] / [`SymbolContext::bind_artifact`]（类定义绑定）。
/// 后者强制要求一个非空证据串，正是为了满足 §4.4「不得在缺乏映射证据时合并」——
/// 没有证据就没有绑定，没有绑定就没有身份。
#[derive(Debug, Clone)]
pub struct SymbolContext {
    jvm_instance_id: JvmInstanceId,
    /// ClassLoader 文本身份 → 已登记的 ClassLoaderId
    loaders: HashMap<String, ClassLoaderId>,
    /// (ClassLoader 文本, JVM 内部名) → 类定义绑定
    bindings: HashMap<(String, String), ClassBinding>,
}

impl SymbolContext {
    /// 以目标运行时建立上下文。
    #[must_use]
    pub fn new(jvm_instance_id: JvmInstanceId) -> Self {
        Self {
            jvm_instance_id,
            loaders: HashMap::new(),
            bindings: HashMap::new(),
        }
    }

    /// 本上下文服务的 JVM 实例。
    #[must_use]
    pub const fn jvm_instance_id(&self) -> JvmInstanceId {
        self.jvm_instance_id
    }

    /// 登记一个 ClassLoader 文本身份（重复登记视为同一绑定）。
    pub fn register_loader(&mut self, loader_identity: &str, class_loader_id: ClassLoaderId) {
        let key = loader_identity.trim();
        if key.is_empty() {
            return;
        }
        self.loaders
            .entry(key.to_string())
            .or_insert(class_loader_id);
    }

    /// 已登记的 ClassLoader 数（报告用来交代覆盖范围）。
    #[must_use]
    pub fn loader_count(&self) -> usize {
        self.loaders.len()
    }

    /// 为一个类定义建立绑定，依据是采集器声明的类版本。
    pub fn bind_class(
        &mut self,
        loader_identity: &str,
        internal_name: &str,
        class_loader_id: ClassLoaderId,
        definition_version: u64,
        declared_class_version: impl Into<String>,
    ) {
        self.insert_binding(
            loader_identity,
            internal_name,
            ClassBinding {
                class_loader_id,
                definition_version,
                evidence: BindingEvidence::DeclaredClassVersion {
                    class_version: declared_class_version.into(),
                },
            },
        );
    }

    /// 为一个 `CodeArtifact` 建立绑定：**内容即身份**（JPA-02-007 §9）。
    ///
    /// `artifact.digest` 缺失时返回 `false` 且不写入——一个只有路径的 jar 条目
    /// 不能证明它是哪一份类定义（同路径可被覆盖重写）。
    pub fn bind_artifact(
        &mut self,
        loader_identity: &str,
        internal_name: &str,
        class_loader_id: ClassLoaderId,
        definition_version: u64,
        artifact: &CodeArtifact,
    ) -> bool {
        let Some(digest) = artifact
            .digest
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return false;
        };
        self.register_loader(loader_identity, class_loader_id);
        self.insert_binding(
            loader_identity,
            internal_name,
            ClassBinding {
                class_loader_id,
                definition_version,
                evidence: BindingEvidence::ArtifactDigest {
                    digest: digest.to_string(),
                },
            },
        );
        true
    }

    fn insert_binding(
        &mut self,
        loader_identity: &str,
        internal_name: &str,
        binding: ClassBinding,
    ) {
        let loader = loader_identity.trim();
        let name = internal_name.trim();
        if loader.is_empty() || name.is_empty() {
            return;
        }
        self.bindings
            .insert((loader.to_string(), name.to_string()), binding);
    }

    /// 已绑定的类定义数。
    #[must_use]
    pub fn binding_count(&self) -> usize {
        self.bindings.len()
    }

    /// 查一个帧的绑定：先按 `class_loader_identity` 文本精确命中，
    /// 再退到「只有一个 ClassLoader 时按类名命中」（避免把不同 ClassLoader
    /// 的同名类合并成一份定义）。
    #[must_use]
    pub fn binding_for(
        &self,
        frame: &JavaFrameIdentity,
        internal_name: &str,
    ) -> Option<&ClassBinding> {
        let loader = frame.class_loader_identity.as_deref().unwrap_or("").trim();
        if !loader.is_empty() {
            return self
                .bindings
                .get(&(loader.to_string(), internal_name.to_string()));
        }
        // ClassLoader 文本缺失时不得靠「唯一候选」猜身份：那是把「我只登记了一个
        // ClassLoader」当成「我知道这一帧属于它」，属误合并。
        None
    }
}

/// 裁决一帧的方法身份。
///
/// 判定顺序就是证据强度顺序：先确认它是 Java 帧，再看身份字段齐不齐，
/// 最后要求类定义绑定。**任何一步失败都返回 [`IdentityVerdict::Unresolved`]**，
/// 不在失败后返回一个「够用就行」的身份。
#[must_use]
pub fn resolve(frame: &Frame, context: &SymbolContext) -> IdentityVerdict {
    match frame.frame_type {
        FrameType::NativeFrame | FrameType::KernelFrame => {
            IdentityVerdict::Anonymous(anonymous_of(frame))
        }
        FrameType::JvmInternalFrame | FrameType::RuntimeFrame => {
            IdentityVerdict::Anonymous(AnonymousFrame {
                frame_id: frame.frame_id.clone(),
                label: frame
                    .symbol_name
                    .clone()
                    .unwrap_or_else(|| format!("<{}>", frame_type_tag(frame.frame_type))),
                origin: frame.frame_origin,
                locatable: frame.instruction_pointer.is_some(),
            })
        }
        // 类型都识别不了时不声称身份：宁可匿名也不误合并（与 Frame::identity_is_admissible 同调）
        FrameType::UnknownFrame => IdentityVerdict::Anonymous(anonymous_of(frame)),
        FrameType::MethodFrame => resolve_java(frame, context),
    }
}

fn resolve_java(frame: &Frame, context: &SymbolContext) -> IdentityVerdict {
    let unresolved = |reason: UnresolvedReason| IdentityVerdict::Unresolved {
        frame_id: frame.frame_id.clone(),
        reason,
    };
    let Some(identity) = frame.java_identity.as_ref() else {
        // 只有 symbol_name 的 Java 帧：可能是 collapsed 里没有 ClassLoader 段的行。
        return if frame.symbol_name.is_some() {
            unresolved(UnresolvedReason::NoJavaIdentity)
        } else {
            unresolved(UnresolvedReason::EmptyClassIdentity)
        };
    };
    let class_name = identity.class_name.as_deref().map(str::trim).unwrap_or("");
    let method_name = identity.method_name.as_deref().map(str::trim).unwrap_or("");
    if class_name.is_empty() {
        return unresolved(UnresolvedReason::EmptyClassIdentity);
    }
    if method_name.is_empty() {
        return unresolved(UnresolvedReason::MissingMethodName);
    }
    let Some(descriptor) = identity
        .method_descriptor
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        // §7.2 明令禁止的形态：有类名有方法名、没有描述符。
        // 这里必须记 `ClassNamePlusMethodNameOnly` 而不是 `MissingDescriptor`，
        // 因为报告要说的是「有人想拿它冒充身份」，不是「少了一个字段」。
        return unresolved(UnresolvedReason::ClassNamePlusMethodNameOnly);
    };
    if !matches!(
        identity.symbolization,
        SymbolizationStatus::Resolved | SymbolizationStatus::NotApplicable
    ) && !matches!(
        frame.symbolization_status,
        SymbolizationStatus::Resolved | SymbolizationStatus::NotApplicable
    ) {
        return unresolved(UnresolvedReason::SymbolizationUnresolved);
    }
    let internal_name = internal_form(class_name);
    let Some(binding) = context.binding_for(identity, &internal_name) else {
        return unresolved(UnresolvedReason::NoClassBinding);
    };
    let candidate = MethodIdentity {
        class_identity: ClassIdentity {
            jvm_instance_id: context.jvm_instance_id(),
            class_loader_id: Some(binding.class_loader_id),
            internal_name: internal_name.clone(),
            definition_version: Some(binding.definition_version),
        },
        name: method_name.to_string(),
        descriptor: Some(descriptor.to_string()),
    };
    // 唯一判据：过不了就不算裁决成功。此处不是装饰——上面的分支已保证三条分量
    // 齐备，但 `is_complete()` 的语义将来若收紧，这里会立刻拦住而不是静默放行。
    if candidate.is_admissible() {
        IdentityVerdict::Resolved(candidate)
    } else if candidate.is_class_name_plus_method_name() {
        unresolved(UnresolvedReason::ClassNamePlusMethodNameOnly)
    } else {
        unresolved(UnresolvedReason::MissingClassName)
    }
}

/// 帧类型的展示标签：逐字取 JPA-02-003 §7.3 的六个大写标签。
///
/// domain 侧的 `FrameType` 只暴露 `SPEC_TAGS` 数组（无下标对应关系可依赖），
/// 所以这里逐个变体写死，与本 crate 的 `identity_enumerations_are_frozen` 用例一起锁定。
const fn frame_type_tag(frame_type: FrameType) -> &'static str {
    match frame_type {
        FrameType::MethodFrame => "METHOD_FRAME",
        FrameType::NativeFrame => "NATIVE_FRAME",
        FrameType::JvmInternalFrame => "JVM_INTERNAL_FRAME",
        FrameType::KernelFrame => "KERNEL_FRAME",
        FrameType::RuntimeFrame => "RUNTIME_FRAME",
        FrameType::UnknownFrame => "UNKNOWN_FRAME",
    }
}

fn anonymous_of(frame: &Frame) -> AnonymousFrame {
    let module = frame
        .native_identity
        .as_ref()
        .and_then(|native| native.module.as_deref())
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let prefix = module.map(|m| format!("{m}!")).unwrap_or_default();
    let label = match frame.symbol_name.as_deref() {
        Some(symbol) => format!("{prefix}{symbol}"),
        None => match frame.instruction_pointer {
            // §18.4-4：符号解析失败不得删除原始地址，展示层就靠它定位
            Some(pointer) => format!("{prefix}0x{pointer:x}"),
            None => format!("<{}>", frame_type_tag(frame.frame_type)),
        },
    };
    AnonymousFrame {
        frame_id: frame.frame_id.clone(),
        label,
        origin: frame.frame_origin,
        locatable: frame
            .native_identity
            .as_ref()
            .is_some_and(jpa_domain::profile::NativeFrameIdentity::is_locatable)
            || frame.instruction_pointer.is_some(),
    }
}

/// 把 `com.foo.Bar` / `com/foo/Bar` 统一成 JVM 内部名 `com/foo/Bar`。
///
/// 只做分隔符归一，不做大小写与包名猜测：猜出来的内部名会把两个不同的类合并。
#[must_use]
pub fn internal_form(class_name: &str) -> String {
    class_name.trim().replace('.', "/")
}

/// 身份账本：裁决结果的聚合，也是质量摘要的输入。
///
/// 计划要求「不可判定即出显式 `Unresolved` 计数并入质量摘要」。计数放在这里，
/// 因此它不是日志而是**可断言的账面值**。
#[derive(Debug, Default, Clone)]
pub struct IdentityLedger {
    frames: u64,
    resolved: u64,
    anonymous: u64,
    refusals: HashMap<UnresolvedReason, u64>,
    impersonation_refusals: u64,
    content_addressed: u64,
    declared_only: u64,
}

impl IdentityLedger {
    /// 空账本。
    #[must_use]
    pub fn new() -> Self {
        Self {
            frames: 0,
            resolved: 0,
            anonymous: 0,
            refusals: HashMap::new(),
            impersonation_refusals: 0,
            content_addressed: 0,
            declared_only: 0,
        }
    }

    /// 记一笔裁决并返回可用身份（若有）。
    pub fn record(
        &mut self,
        verdict: IdentityVerdict,
        evidence: Option<&BindingEvidence>,
    ) -> Option<MethodIdentity> {
        self.frames += 1;
        match verdict {
            IdentityVerdict::Resolved(identity) => {
                // 出口即判据：不满足就不入账，也不返回。
                if !identity.is_admissible() {
                    self.frames -= 1;
                    return None;
                }
                self.resolved += 1;
                match evidence {
                    Some(BindingEvidence::ArtifactDigest { .. }) => self.content_addressed += 1,
                    Some(BindingEvidence::DeclaredClassVersion { .. }) => self.declared_only += 1,
                    None => {}
                }
                Some(identity)
            }
            IdentityVerdict::Anonymous(_) => {
                self.anonymous += 1;
                None
            }
            IdentityVerdict::Unresolved { reason, .. } => {
                *self.refusals.entry(reason).or_insert(0) += 1;
                if reason == UnresolvedReason::ClassNamePlusMethodNameOnly {
                    self.impersonation_refusals += 1;
                }
                None
            }
        }
    }

    /// 参与裁决的帧数。
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// 拿到可采信身份数。
    #[must_use]
    pub fn resolved(&self) -> u64 {
        self.resolved
    }

    /// 匿名帧数（native / JVM 内部 / 类型未识别）。
    #[must_use]
    pub fn anonymous(&self) -> u64 {
        self.anonymous
    }

    /// 显式未决总数。
    #[must_use]
    pub fn unresolved_count(&self) -> u64 {
        self.refusals.values().sum()
    }

    /// 「类名 + 方法名」冒充被拦下的次数（负例断言的账面值）。
    #[must_use]
    pub fn impersonation_refusals(&self) -> u64 {
        self.impersonation_refusals
    }

    /// 依内容指纹绑定的身份数。
    #[must_use]
    pub fn content_addressed(&self) -> u64 {
        self.content_addressed
    }

    /// 仅依声明版本绑定的身份数。
    #[must_use]
    pub fn declared_only(&self) -> u64 {
        self.declared_only
    }

    /// 未决原因清单，按 `(计数降序, 原因标签升序)` 排——与 CPU 分析层的排序
    /// 口径一致，保证同一批输入跨轮逐字节可复现。
    #[must_use]
    pub fn refusals(&self) -> Vec<(UnresolvedReason, u64)> {
        let mut rows: Vec<(UnresolvedReason, u64)> =
            self.refusals.iter().map(|(k, v)| (*k, *v)).collect();
        rows.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.label().cmp(right.0.label()))
        });
        rows
    }

    /// 身份覆盖率（0.0 表示一帧都没裁决成功，与「没有帧」是两件事）。
    #[must_use]
    pub fn coverage(&self) -> f64 {
        if self.frames == 0 {
            return 0.0;
        }
        self.resolved as f64 / self.frames as f64
    }

    /// 是否全部帧都拿到了身份。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.frames > 0 && self.unresolved_count() == 0 && self.anonymous == 0
    }

    /// 转成质量摘要行（计划要求 Unresolved 计数「入质量摘要」）。
    ///
    /// 只记录观测值，不做打分与阈值判定——那是 WP-P2-012 的规则。
    #[must_use]
    pub fn quality_rows(&self) -> Vec<QualityRow> {
        let mut rows: Vec<QualityRow> = self
            .refusals
            .iter()
            .map(|(reason, count)| QualityRow {
                dimension: reason.quality_dimension(),
                issue: reason.quality_issue(),
                detail: reason.label().to_string(),
                observed: *count,
            })
            .collect();
        rows.sort_by(|left, right| {
            right
                .observed
                .cmp(&left.observed)
                .then_with(|| left.detail.cmp(&right.detail))
        });
        rows
    }
}

/// 一条质量摘要行：维度 + 问题类型 + 观测值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityRow {
    /// §16.1 质量维度
    pub dimension: ProfileQualityDimension,
    /// §21.3 问题类型
    pub issue: QualityIssue,
    /// 细分类（未决原因标签）
    pub detail: String,
    /// 观测到的帧数
    pub observed: u64,
}

/// 从 `Method` 表反查身份：只有 `identity.is_admissible()` 的方法才可作键。
///
/// 本函数存在的理由是防止调用图拿 `Method::method_name`（那个字段允许只有名字）
/// 去合并节点——§18.1-5 的另一种犯法形态。
#[must_use]
pub fn admissible_identity(method: &Method) -> Option<MethodIdentity> {
    method
        .identity
        .is_admissible()
        .then(|| method.identity.clone())
}

/// 判断一帧是否为「执行环境已标注」的 native 帧（Mixed Profile 用）。
#[must_use]
pub fn native_frame_is_locatable(frame: &Frame) -> bool {
    matches!(
        frame.frame_type,
        FrameType::NativeFrame | FrameType::KernelFrame
    ) && frame
        .native_identity
        .as_ref()
        .is_some_and(jpa_domain::profile::NativeFrameIdentity::is_locatable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::MethodId;
    use jpa_domain::method::CodeArtifactKind;
    use jpa_domain::profile::{FrameType, JavaFrameIdentity, NativeFrameIdentity};

    fn jvm() -> JvmInstanceId {
        JvmInstanceId::new()
    }

    fn loader() -> ClassLoaderId {
        ClassLoaderId::new()
    }

    fn java_frame(name: &str, descriptor: Option<&str>, loader_text: Option<&str>) -> Frame {
        let mut frame = Frame::new(name, 0, FrameType::MethodFrame);
        frame.symbol_name = Some(name.to_string());
        frame.symbolization_status = SymbolizationStatus::Resolved;
        frame.java_identity = Some(JavaFrameIdentity {
            class_identity: Some("0x1".to_string()),
            class_loader_identity: loader_text.map(str::to_string),
            class_name: Some("com.foo.Bar".to_string()),
            method_name: Some("run".to_string()),
            method_descriptor: descriptor.map(str::to_string),
            class_version: Some("65.0".to_string()),
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        frame
    }

    fn bound_context() -> SymbolContext {
        let mut context = SymbolContext::new(jvm());
        context.register_loader("app", loader());
        context.bind_class("app", "com/foo/Bar", loader(), 1, "65.0");
        context
    }

    #[test]
    fn a_full_identity_resolves_through_the_single_gate() {
        let context = bound_context();
        let verdict = resolve(&java_frame("f", Some("()V"), Some("app")), &context);
        let identity = verdict.admissible().expect("齐备证据必须给出身份");
        assert_eq!(identity.name, "run");
        assert_eq!(identity.descriptor.as_deref(), Some("()V"));
        assert_eq!(identity.class_identity.internal_name, "com/foo/Bar");
        assert_eq!(
            identity.class_identity.definition_version,
            Some(1),
            "§7.2 要求身份含类定义版本"
        );
        assert!(identity.is_admissible());
    }

    #[test]
    fn class_name_plus_method_name_is_refused_not_downgraded() {
        let context = bound_context();
        let verdict = resolve(&java_frame("f", None, Some("app")), &context);
        assert_eq!(
            verdict.reason(),
            Some(UnresolvedReason::ClassNamePlusMethodNameOnly)
        );
        assert!(verdict.clone().admissible().is_none());

        // 冒充形态确实存在且可被识别：这证明上一条断言不是空转。
        let fake = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: jvm(),
                class_loader_id: Some(loader()),
                internal_name: "com/foo/Bar".to_string(),
                definition_version: Some(1),
            },
            name: "run".to_string(),
            descriptor: None,
        };
        assert!(fake.is_class_name_plus_method_name());
        assert!(!fake.is_admissible());
        // 唯一的身份出口同样拦住它：证明上一行的 `is_admissible` 不是只写在文档里的提醒。
        assert!(IdentityVerdict::Resolved(fake).admissible().is_none());

        let mut ledger = IdentityLedger::new();
        ledger.record(verdict.clone(), None);
        assert_eq!(ledger.impersonation_refusals(), 1, "拦截必须留下账面证据");
        assert_eq!(ledger.resolved(), 0);
        assert_eq!(ledger.quality_rows().len(), 1, "未决必须能进质量摘要");
        assert_eq!(
            ledger.quality_rows()[0].issue,
            QualityIssue::IdentityAmbiguity,
            "§21.3 的「身份不明确」就是这类帧的正确归因"
        );
    }

    #[test]
    fn a_missing_class_binding_yields_no_identity() {
        let context = SymbolContext::new(jvm());
        let verdict = resolve(&java_frame("f", Some("()V"), Some("app")), &context);
        assert_eq!(verdict.reason(), Some(UnresolvedReason::NoClassBinding));
        assert!(verdict.admissible().is_none());
    }

    #[test]
    fn different_loaders_are_not_merged_into_one_definition() {
        let mut context = SymbolContext::new(jvm());
        context.register_loader("app", loader());
        context.register_loader("pool", loader());
        context.bind_class("app", "com/foo/Bar", loader(), 1, "65.0");
        // 同一内部名在另一个 ClassLoader 下没绑定 ⇒ 不得借用 app 的绑定。
        let verdict = resolve(&java_frame("f", Some("()V"), Some("pool")), &context);
        assert_eq!(verdict.reason(), Some(UnresolvedReason::NoClassBinding));
    }

    #[test]
    fn an_unloader_identity_text_cannot_borrow_the_only_binding() {
        // ClassLoader 文本缺失时不得靠「上下文里只有一个 ClassLoader」去猜。
        let mut context = SymbolContext::new(jvm());
        context.bind_class("app", "com/foo/Bar", loader(), 7, "65.0");
        let verdict = resolve(&java_frame("f", Some("()V"), None), &context);
        assert_eq!(verdict.reason(), Some(UnresolvedReason::NoClassBinding));
    }

    #[test]
    fn content_digest_is_the_stronger_binding_evidence() {
        let mut context = SymbolContext::new(jvm());
        let mut artifact = CodeArtifact {
            id: "artifact-1".to_string(),
            kind: CodeArtifactKind::Jar,
            display_path: Some("lib/app.jar".to_string()),
            digest: Some("sha256:aa".to_string()),
            size_bytes: Some(10),
        };
        // 无 digest 时拒绝绑定（同路径可被覆盖重写，路径不是身份）。
        let without_digest = CodeArtifact {
            digest: None,
            ..artifact.clone()
        };
        assert!(
            !context.bind_artifact("app", "com/foo/Bar", loader(), 1, &without_digest),
            "缺 digest 的制品不足以确立类定义"
        );
        assert!(context.bind_artifact("app", "com/foo/Bar", loader(), 1, &artifact));
        let verdict = resolve(&java_frame("f", Some("()V"), Some("app")), &context);
        let identity = verdict.admissible().expect("digest 绑定应给出身份");
        assert_eq!(identity.class_identity.definition_version, Some(1));
        // 换 digest 换版本：同名同描述符但内容不同 ⇒ 两个身份不得合并
        // （ClassLoader 故意复用，否则差异就来自加载器而不是版本）。
        artifact.digest = Some("sha256:bb".to_string());
        let reused = context
            .binding_for(
                &java_frame("f", Some("()V"), Some("app"))
                    .java_identity
                    .clone()
                    .unwrap(),
                "com/foo/Bar",
            )
            .map(|binding| binding.class_loader_id);
        let hot_swap = reused.expect("上面已绑定");
        assert!(context.bind_artifact("app", "com/foo/Bar", hot_swap, 2, &artifact));
        let second = resolve(&java_frame("f", Some("()V"), Some("app")), &context)
            .admissible()
            .expect("重新绑定后仍可裁决");
        assert_eq!(second.class_identity.definition_version, Some(2));
        assert_ne!(
            identity, second,
            "§4.4：热替换后的同签名方法是另一个身份，不得与旧版本合并"
        );
        assert!(context
            .binding_for(
                &java_frame("f", Some("()V"), Some("app"))
                    .java_identity
                    .unwrap(),
                "com/foo/Bar"
            )
            .unwrap()
            .evidence
            .is_content_addressed());
    }

    #[test]
    fn native_and_unrecognized_frames_stay_visible_without_impersonating_a_method() {
        let mut native = Frame::new("n-1", 0, FrameType::NativeFrame);
        native.frame_origin = FrameOrigin::Native;
        native.symbol_name = Some("Java_java_lang_System_arraycopy".to_string());
        native.native_identity = Some(NativeFrameIdentity {
            module: Some("libjvm.so".to_string()),
            symbol_name: Some("Java_java_lang_System_arraycopy".to_string()),
            build_id: Some("build-7".to_string()),
            instruction_offset: Some(0x1f0),
            symbol_file: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        let mut kernel = Frame::new("k-1", 1, FrameType::KernelFrame);
        kernel.frame_origin = FrameOrigin::Kernel;
        let mut unknown = Frame::new("u-1", 2, FrameType::UnknownFrame);
        unknown.instruction_pointer = Some(0x7fff_1234);

        let context = bound_context();
        let verdicts = [
            resolve(&native, &context),
            resolve(&kernel, &context),
            resolve(&unknown, &context),
        ];
        for verdict in &verdicts {
            assert!(
                !verdict.is_resolved(),
                "非 Java 方法帧不得声称方法身份：{verdict:?}"
            );
        }
        let labels: Vec<String> = verdicts
            .iter()
            .map(|verdict| match verdict {
                IdentityVerdict::Anonymous(frame) => frame.label.clone(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(labels[0], "libjvm.so!Java_java_lang_System_arraycopy");
        assert!(
            labels[1].starts_with('<'),
            "无符号的 native 帧也要有可展示标签：{}",
            labels[1]
        );
        assert_eq!(labels[2], "0x7fff1234", "解析失败要退回原始地址而不是消失");
        assert!(native_frame_is_locatable(&native));
        assert!(!native_frame_is_locatable(&kernel));
        assert_eq!(
            labels[1],
            format!("<{}>", frame_type_tag(FrameType::KernelFrame)),
            "无符号无地址的帧也得说得出它是什么类型"
        );
    }

    #[test]
    fn frame_type_tags_match_the_s7_3_six_labels() {
        let mut tags: Vec<&str> = [
            FrameType::MethodFrame,
            FrameType::NativeFrame,
            FrameType::JvmInternalFrame,
            FrameType::KernelFrame,
            FrameType::RuntimeFrame,
            FrameType::UnknownFrame,
        ]
        .into_iter()
        .map(frame_type_tag)
        .collect();
        tags.sort_unstable();
        let mut expected = FrameType::SPEC_TAGS.to_vec();
        expected.sort_unstable();
        assert_eq!(tags, expected, "§7.3 的六个标签必须逐字对上");
    }

    #[test]
    fn the_ledger_counts_every_outcome_and_feeds_the_quality_summary() {
        let context = bound_context();
        let mut ledger = IdentityLedger::new();
        for case in [
            java_frame("ok-1", Some("()V"), Some("app")),
            java_frame("ok-2", Some("(I)V"), Some("app")),
            java_frame("no-descriptor", None, Some("app")),
            java_frame("no-loader", Some("()V"), None),
        ] {
            let verdict = resolve(&case, &context);
            let evidence = case
                .java_identity
                .as_ref()
                .and_then(|identity| context.binding_for(identity, &internal_form("com.foo.Bar")))
                .map(|binding| &binding.evidence);
            ledger.record(verdict, evidence);
        }
        assert_eq!(ledger.frames(), 4);
        assert_eq!(ledger.resolved(), 2);
        assert_eq!(ledger.unresolved_count(), 2);
        assert_eq!(ledger.impersonation_refusals(), 1);
        assert_eq!(ledger.declared_only(), 2, "本例走的是声明版本绑定");
        assert_eq!(ledger.content_addressed(), 0);
        assert!(!ledger.is_complete());
        let refusals = ledger.refusals();
        assert_eq!(refusals.len(), 2, "两种原因各计一次");
        let rows = ledger.quality_rows();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.observed == 1));
        assert!(rows
            .iter()
            .any(|row| row.issue == QualityIssue::IdentityAmbiguity));
        assert!((ledger.coverage() - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn internal_name_normalization_does_not_guess() {
        assert_eq!(internal_form("com.foo.Bar"), "com/foo/Bar");
        assert_eq!(internal_form(" com/foo/Bar "), "com/foo/Bar");
        assert_eq!(
            internal_form("com$foo$Bar"),
            "com$foo$Bar",
            "内部名的 $ 不是包分隔符"
        );
        assert_eq!(internal_form("BarInner"), "BarInner");
    }

    #[test]
    fn admissible_identity_rejects_a_name_only_method_row() {
        let name_only = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: jvm(),
                class_loader_id: None,
                internal_name: String::new(),
                definition_version: None,
            },
            name: "run".to_string(),
            descriptor: None,
        };
        let method = Method::new(MethodId::new(), name_only);
        assert!(!method.is_synthetic);
        assert!(
            admissible_identity(&method).is_none(),
            "身份不全的方法不得作为合并键"
        );
    }

    #[test]
    fn reason_partition_is_frozen_for_the_report() {
        assert_eq!(UnresolvedReason::ALL.len(), 8);
        let mut labels: Vec<&str> = UnresolvedReason::ALL.iter().map(|r| r.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(
            labels.len(),
            UnresolvedReason::ALL.len(),
            "报告标签撞车就无法归因"
        );
        // 每条原因都必须能落到一个真实的质量维度，否则计数会在摘要里消失
        for reason in UnresolvedReason::ALL {
            assert_ne!(
                reason.quality_dimension(),
                ProfileQualityDimension::Unknown,
                "{reason:?} 的质量维度未映射"
            );
            assert_ne!(
                reason.quality_issue(),
                QualityIssue::Unknown,
                "{reason:?} 的问题类型未映射"
            );
        }
    }

    #[test]
    fn record_refuses_to_bank_an_inadmissible_identity() {
        // 手搭一个 Resolved（绕过 resolve）：出口判据必须仍然拦住。
        let bypass = IdentityVerdict::Resolved(MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: jvm(),
                class_loader_id: Some(loader()),
                internal_name: "com/foo/Bar".to_string(),
                definition_version: None,
            },
            name: "run".to_string(),
            descriptor: Some("()V".to_string()),
        });
        assert!(
            bypass.clone().admissible().is_none(),
            "缺定义版本就不是可采信身份"
        );
        let mut ledger = IdentityLedger::new();
        let got = ledger.record(bypass, None);
        assert!(got.is_none());
        assert_eq!(
            ledger.resolved(),
            0,
            "绕过 resolve 也不该把不合格身份计入账面"
        );
    }
}
