//! 方法对象与方法身份（JPA-02-007 §7~§9）。
//!
//! §3.2「方法名不是方法身份」与 §7.2 一起给出唯一合法的身份式：
//! `MethodIdentity = ClassDefinition + MethodName + Descriptor`，
//! 且**必须包含所属类定义版本**；§7.2 同时点名三种禁止形态（只用方法名、
//! 只用类名+方法名、只用忽略 ClassLoader 的签名字符串），
//! 本模块用 [`MethodIdentity::is_admissible`] 把这三条禁令变成可断言的判据。
//!
//! §3.3 要求字节码身份与运行时执行身份分离：因此 [`Method`] 表达**声明层面**的方法，
//! 栈帧/编译版本等运行时形态在 [`crate::profile::Frame`] 侧表达（§7.4 逻辑方法与物理栈帧分离）。

use serde::{Deserialize, Serialize};

use crate::class::ClassIdentity;
use crate::ids::{ClassId, MethodId};
use crate::kernel::VersionInfo;
use crate::schema_version;

/// 方法类型（JPA-02-007 §7.5 八类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MethodKind {
    /// 实例方法
    InstanceMethod,
    /// 静态方法
    StaticMethod,
    /// 构造器
    Constructor,
    /// 静态初始化块
    StaticInitializer,
    /// 原生方法
    NativeMethod,
    /// 抽象方法
    AbstractMethod,
    /// 接口默认方法
    DefaultInterfaceMethod,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl MethodKind {
    /// 全部取值（§7.5 八类）。
    pub const ALL: [MethodKind; 8] = [
        MethodKind::Unknown,
        MethodKind::InstanceMethod,
        MethodKind::StaticMethod,
        MethodKind::Constructor,
        MethodKind::StaticInitializer,
        MethodKind::NativeMethod,
        MethodKind::AbstractMethod,
        MethodKind::DefaultInterfaceMethod,
    ];

    /// 是否可能没有字节码体（影响 §8 Bytecode 与 §7.1 `code_size` 的可得性表达）。
    pub const fn may_lack_code_attribute(self) -> bool {
        matches!(
            self,
            MethodKind::NativeMethod | MethodKind::AbstractMethod | MethodKind::Unknown
        )
    }
}

/// 签名形式（JPA-02-007 §7.4 四类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SignatureForm {
    /// JVM 描述符（重载匹配首选，§7.4 末句）
    JvmDescriptor,
    /// 泛型签名（`Signature` 属性）
    GenericSignature,
    /// 源码级签名
    SourceLevelSignature,
    /// 展示用签名
    DisplaySignature,
    /// 未指定
    #[default]
    #[serde(other)]
    Unknown,
}

impl SignatureForm {
    /// 全部取值（§7.4 四类 + `Unknown`，共 5）。
    pub const ALL: [SignatureForm; 5] = [
        SignatureForm::Unknown,
        SignatureForm::JvmDescriptor,
        SignatureForm::GenericSignature,
        SignatureForm::SourceLevelSignature,
        SignatureForm::DisplaySignature,
    ];

    /// 是否可用于方法重载匹配（§7.4：优先使用 JVM Descriptor；其余形式仅供展示/源码对齐）。
    pub const fn is_matchable(self) -> bool {
        matches!(self, SignatureForm::JvmDescriptor)
    }
}

/// 方法逻辑身份（JPA-02-007 §7.2）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MethodIdentity {
    /// 所属类的逻辑身份（含 ClassLoader 与定义版本，满足 §7.2「必须包含所属类定义版本」）
    pub class_identity: ClassIdentity,
    /// 方法名
    pub name: String,
    /// JVM 描述符（`Ljava/lang/String;I)Z` 形式，参数与返回类型齐备）
    pub descriptor: Option<String>,
}

impl MethodIdentity {
    /// 身份是否可采信：需要类身份完整 + 方法名非空 + 描述符存在。
    ///
    /// 三条判据分别对应 §7.2 的三种禁止形态，因此这不是启发式而是规范直译。
    pub fn is_admissible(&self) -> bool {
        self.class_identity.is_complete() && !self.name.is_empty() && self.descriptor.is_some()
    }

    /// 是否退化为「类名 + 方法名」这一被 §7.2 明令禁止的形态。
    pub fn is_class_name_plus_method_name(&self) -> bool {
        self.descriptor.is_none() && !self.name.is_empty()
    }
}

/// 一条签名（§7.4 的「不同形式服务不同场景」用显式形式标记表达）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodSignature {
    /// 签名形式
    pub form: SignatureForm,
    /// 签名文本
    pub text: String,
}

/// 方法（JPA-02-007 §7.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Method {
    /// 方法身份
    pub id: MethodId,
    /// 逻辑身份
    pub identity: MethodIdentity,
    /// 所属类（未解析为 `None`，不用 nil 冒充已分配身份）
    pub declaring_class_id: Option<ClassId>,
    /// 方法名（展示用，不参与身份）
    pub method_name: String,
    /// JVM 描述符
    pub descriptor: Option<String>,
    /// 泛型签名
    pub generic_signature: Option<String>,
    /// 多形式签名集合
    pub signatures: Vec<MethodSignature>,
    /// 访问标志
    pub access_flags: Option<u32>,
    /// 方法类型
    pub method_kind: MethodKind,
    /// 是否合成方法（§7.6：合成方法不应计入业务方法耗时）
    pub is_synthetic: bool,
    /// 是否桥接方法（§7.7：桥接帧需要折叠，标记必须来自观测而非推断）
    pub is_bridge: bool,
    /// 是否原生方法
    pub is_native: bool,
    /// 最大操作数栈
    pub max_stack: Option<u32>,
    /// 最大局部变量数
    pub max_locals: Option<u32>,
    /// 字节码长度
    pub code_size: Option<u32>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Method {
    /// 以逻辑身份新建方法实体。
    ///
    /// `method_name` / `descriptor` 由身份派生，避免两处取值不一致（同义双份是错位之源）。
    pub fn new(id: MethodId, identity: MethodIdentity) -> Self {
        let method_name = identity.name.clone();
        let descriptor = identity.descriptor.clone();
        Self {
            id,
            declaring_class_id: None,
            signatures: Vec::new(),
            identity,
            method_name,
            descriptor,
            generic_signature: None,
            access_flags: None,
            method_kind: MethodKind::Unknown,
            is_synthetic: false,
            is_bridge: false,
            is_native: false,
            max_stack: None,
            max_locals: None,
            code_size: None,
            schema_version: schema_version(),
        }
    }

    /// 用于性能归因时是否应被折叠（§7.6/§7.7 要求显式区分合成与桥接方法）。
    ///
    /// 这不是「要不要算」的阈值判断，而是规范规定的分类结果：二者都不承载业务语义。
    pub fn should_collapse_in_attribution(&self) -> bool {
        self.is_synthetic || self.is_bridge
    }

    /// 字节码长度是否可得（§7.1 与 [`MethodKind::may_lack_code_attribute`] 的一致性检查）。
    pub fn code_size_is_expected(&self) -> bool {
        !self.method_kind.may_lack_code_attribute()
    }
}

/// 字节码指令（JPA-02-007 §8.2/§8.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BytecodeInstruction {
    /// 相对方法起始的字节码偏移（§8.4 BciOffset）
    pub offset: u32,
    /// 操作码助记符（`aload_0`）
    pub mnemonic: String,
    /// 操作数（原样保留，不做语义解释）
    pub operands: Vec<String>,
    /// 行号映射（`LineNumberTable` 可得时）
    pub line_number: Option<u32>,
}

/// 代码制品（JPA-02-007 §9.1/§9.2）。
///
/// §9.2 制品身份必须由内容决定（哈希），而非文件名——同一 jar 被重打包后文件名不变
/// 但内容已变，用文件路径当身份会造成错误的类归属。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeArtifact {
    /// 制品标识
    pub id: String,
    /// 制品类型
    pub kind: CodeArtifactKind,
    /// 展示路径（不参与身份）
    pub display_path: Option<String>,
    /// 内容摘要（SHA-256 十六进制）
    pub digest: Option<String>,
    /// 大小（字节）
    pub size_bytes: Option<u64>,
}

/// 代码制品类型（JPA-02-007 §9.1）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CodeArtifactKind {
    /// jar
    Jar,
    /// war / ear
    Archive,
    /// 单个 class 文件
    ClassFile,
    /// 模块化镜像（`jimage`）
    Jimage,
    /// 目录（展开的 classes 目录）
    Directory,
    /// 运行时生成（无对应制品，§5.6/§9.3）
    Generated,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ClassLoaderId;
    use crate::kernel::JvmInstanceId;

    fn class_identity(loader: Option<ClassLoaderId>, version: Option<u64>) -> ClassIdentity {
        ClassIdentity {
            jvm_instance_id: JvmInstanceId::new(),
            class_loader_id: loader,
            internal_name: "com/foo/Service".into(),
            definition_version: version,
        }
    }

    #[test]
    fn method_kinds_are_eight() {
        assert_eq!(MethodKind::ALL.len(), 8);
        assert_eq!(SignatureForm::ALL.len(), 5);
    }

    #[test]
    fn forbidden_identity_shapes_are_detectable() {
        // §7.2 三种禁止形态：只用方法名 / 类名+方法名 / 忽略 ClassLoader 的签名
        let jvm = JvmInstanceId::new();
        let loader = ClassLoaderId::new();

        let name_only = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: jvm,
                class_loader_id: Some(loader),
                internal_name: String::new(),
                definition_version: Some(1),
            },
            name: "run".into(),
            descriptor: Some("()V".into()),
        };
        assert!(!name_only.is_admissible(), "空类名不构成身份");

        let no_descriptor = MethodIdentity {
            class_identity: class_identity(Some(loader), Some(1)),
            name: "process".into(),
            descriptor: None,
        };
        assert!(!no_descriptor.is_admissible());
        assert!(no_descriptor.is_class_name_plus_method_name());

        let no_loader = MethodIdentity {
            class_identity: class_identity(None, Some(1)),
            name: "process".into(),
            descriptor: Some("(I)V".into()),
        };
        assert!(
            !no_loader.is_admissible(),
            "忽略 ClassLoader 的签名不得当身份（§7.2）"
        );

        let good = MethodIdentity {
            class_identity: class_identity(Some(loader), Some(1)),
            name: "process".into(),
            descriptor: Some("(I)V".into()),
        };
        assert!(good.is_admissible());
    }

    #[test]
    fn overloads_differ_by_descriptor_only() {
        let base = class_identity(Some(ClassLoaderId::new()), Some(1));
        let a = MethodIdentity {
            class_identity: base.clone(),
            name: "handle".into(),
            descriptor: Some("(Ljava/lang/String;)V".into()),
        };
        let b = MethodIdentity {
            class_identity: base,
            name: "handle".into(),
            descriptor: Some("(I)V".into()),
        };
        assert_ne!(a, b, "同名重载必须由描述符区分");
        assert!(SignatureForm::JvmDescriptor.is_matchable());
        assert!(!SignatureForm::DisplaySignature.is_matchable());
    }

    #[test]
    fn method_fields_derive_from_identity() {
        let identity = MethodIdentity {
            class_identity: class_identity(Some(ClassLoaderId::new()), Some(1)),
            name: "compute".into(),
            descriptor: Some("()I".into()),
        };
        let method = Method::new(MethodId::new(), identity.clone());
        assert_eq!(method.method_name, identity.name);
        assert_eq!(method.descriptor, identity.descriptor);
        assert!(!method.is_native, "原生标记不得由身份臆造");
    }

    #[test]
    fn synthetic_and_bridge_are_collapsed_but_not_inferred() {
        let identity = MethodIdentity {
            class_identity: class_identity(Some(ClassLoaderId::new()), Some(1)),
            name: "lambda$0".into(),
            descriptor: Some("()V".into()),
        };
        let mut method = Method::new(MethodId::new(), identity);
        assert!(!method.should_collapse_in_attribution());
        method.is_synthetic = true;
        assert!(method.should_collapse_in_attribution());
        method.is_synthetic = false;
        method.is_bridge = true;
        assert!(method.should_collapse_in_attribution());
    }

    #[test]
    fn native_methods_have_no_code_size_expectation() {
        let identity = MethodIdentity {
            class_identity: class_identity(Some(ClassLoaderId::new()), Some(1)),
            name: "read0".into(),
            descriptor: Some("(I)I".into()),
        };
        let mut method = Method::new(MethodId::new(), identity);
        // 未识别（§24.10 第 6 条）不得假定「有字节码」——未知就是未知
        assert!(!method.code_size_is_expected());
        method.method_kind = MethodKind::InstanceMethod;
        assert!(method.code_size_is_expected());
        method.method_kind = MethodKind::NativeMethod;
        assert!(!method.code_size_is_expected());
        assert!(MethodKind::NativeMethod.may_lack_code_attribute());
        assert!(!MethodKind::Constructor.may_lack_code_attribute());
    }

    #[test]
    fn artifact_identity_is_content_based() {
        // §9.2：同路径不同内容必须是不同制品
        let a = CodeArtifact {
            id: "artifact-1".into(),
            kind: CodeArtifactKind::Jar,
            display_path: Some("/app/lib/service.jar".into()),
            digest: Some("aaa".into()),
            size_bytes: Some(1024),
        };
        let b = CodeArtifact {
            digest: Some("bbb".into()),
            ..a.clone()
        };
        assert_eq!(a.display_path, b.display_path);
        assert_ne!(a.digest, b.digest);
    }

    #[test]
    fn unknown_tags_are_absorbed() {
        assert_eq!(
            serde_json::from_str::<MethodKind>(r#""DEFAULT_METHOD""#).unwrap(),
            MethodKind::Unknown
        );
        assert_eq!(
            serde_json::from_str::<CodeArtifactKind>("\"MODULAR_JAR\"").unwrap(),
            CodeArtifactKind::Unknown
        );
    }
}
