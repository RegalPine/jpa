//! 类与类加载器对象（JPA-02-007 §4~§6）。
//!
//! 核心约束是 §3.1「**类名不是类身份**」：同名类可被多个 ClassLoader 加载，
//! 因此 [`ClassIdentity`] 必须是 §5.3 的四元组
//! `Runtime + ClassLoader + InternalName + DefinitionVersion`，
//! 任何只含类名的引用都只能用于展示。§5.5 另外要求**保留历史定义版本**，
//! 所以定义版本是独立实体 [`ClassDefinitionVersion`] 而不是 Class 上的一个字段值。

use serde::{Deserialize, Serialize};

use crate::ids::{ClassId, ClassLoaderId, MethodId};
use crate::kernel::{JvmInstanceId, QualityState, Timestamp, VersionInfo};
use crate::schema_version;

/// 类加载器类型（JPA-02-007 §4.2 六类）。
///
/// §4.2 末段警告：不同 JDK 版本的加载器层级存在差异，**不得假设所有 JVM 结构相同**——
/// 因此 `Bootstrap`/`Platform` 只是「观测到该名称」的记录，不代表平台已确认层级成立。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClassLoaderType {
    /// 引导类加载器
    Bootstrap,
    /// 平台类加载器（JDK 9+）
    Platform,
    /// 应用类加载器
    Application,
    /// 自定义加载器
    Custom,
    /// 运行期生成的加载器（反射、lambda、动态代理）
    Generated,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl ClassLoaderType {
    /// 全部取值（§4.2 六类）。
    pub const ALL: [ClassLoaderType; 6] = [
        ClassLoaderType::Unknown,
        ClassLoaderType::Bootstrap,
        ClassLoaderType::Platform,
        ClassLoaderType::Application,
        ClassLoaderType::Custom,
        ClassLoaderType::Generated,
    ];
}

/// 类加载器（JPA-02-007 §4.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassLoader {
    /// 加载器身份
    pub id: ClassLoaderId,
    /// 所属 JVM（§4.1 `runtime_id`：加载器作用域限于一次 JVM 生命周期）
    pub jvm_instance_id: JvmInstanceId,
    /// 加载器类型
    pub loader_type: ClassLoaderType,
    /// 加载器名称（展示用）
    pub loader_name: Option<String>,
    /// 父加载器（§4.4 层级关系；根加载器为 `None`，与「未知」由 [`ClassLoader::parent_is_resolved`] 区分）
    pub parent_loader_id: Option<ClassLoaderId>,
    /// 是否已确认「没有父加载器」（true＝已确认为根；false＋parent 为空＝未知）
    pub root_confirmed: bool,
    /// `IdentityHashCode`（JMX 给出的对象哈希，用于跨来源对齐）
    pub identity_hash: Option<String>,
    /// 创建时间
    pub creation_time: Option<Timestamp>,
    /// 已加载类数量（观测值；未枚举时为 `None`，不得记 0）
    pub loaded_class_count: Option<u64>,
    /// 数据来源等级
    pub source: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ClassLoader {
    /// 以 JVM 作用域新建加载器记录。
    pub fn new(id: ClassLoaderId, jvm_instance_id: JvmInstanceId) -> Self {
        Self {
            id,
            jvm_instance_id,
            loader_type: ClassLoaderType::Unknown,
            loader_name: None,
            parent_loader_id: None,
            root_confirmed: false,
            identity_hash: None,
            creation_time: None,
            loaded_class_count: None,
            source: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 父加载器关系是否已经解析（§4.4）。
    pub fn parent_is_resolved(&self) -> bool {
        self.parent_loader_id.is_some() || self.root_confirmed
    }
}

/// 类种类（JPA-02-007 §5.2 九类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClassKind {
    /// 普通类
    Class,
    /// 接口
    Interface,
    /// 枚举
    Enum,
    /// 注解
    Annotation,
    /// 记录类（record）
    Record,
    /// 数组类
    Array,
    /// 基本类型
    Primitive,
    /// 隐藏类（§5.6）
    Hidden,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl ClassKind {
    /// 全部取值（§5.2 九类）。
    pub const ALL: [ClassKind; 9] = [
        ClassKind::Unknown,
        ClassKind::Class,
        ClassKind::Interface,
        ClassKind::Enum,
        ClassKind::Annotation,
        ClassKind::Record,
        ClassKind::Array,
        ClassKind::Primitive,
        ClassKind::Hidden,
    ];

    /// 是否可能没有对应的 class 文件制品（§9.3 制品映射的边界）。
    pub const fn may_lack_artifact(self) -> bool {
        matches!(
            self,
            ClassKind::Hidden | ClassKind::Array | ClassKind::Primitive
        )
    }
}

/// 类的逻辑身份（JPA-02-007 §5.3）。
///
/// 这是 §3.1「类名不是类身份」的正向表达：四个分量缺一即不构成身份。
/// [`ClassIdentity::is_complete`] 用于阻止上层拿不完整身份去做跨来源合并
/// （合并策略本身属分析侧，不在本层实现）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClassIdentity {
    /// JVM 实例
    pub jvm_instance_id: JvmInstanceId,
    /// 类加载器身份
    pub class_loader_id: Option<ClassLoaderId>,
    /// JVM 内部名（`com/foo/Bar`）
    pub internal_name: String,
    /// 类定义版本
    pub definition_version: Option<u64>,
}

impl ClassIdentity {
    /// 四分量是否齐备（不齐备时不得作为合并键使用）。
    pub fn is_complete(&self) -> bool {
        self.class_loader_id.is_some()
            && self.definition_version.is_some()
            && !self.internal_name.is_empty()
    }

    /// 是否只靠类名区分（§3.1 禁止的形态，供上层做负例断言与告警）。
    pub fn is_name_only(&self) -> bool {
        self.class_loader_id.is_none() && self.definition_version.is_none()
    }
}

/// 类定义版本（JPA-02-007 §5.5 七字段）。
///
/// 存在理由：运行时字节码增强（JVMTI/探针）会改变定义而不改类名，
/// 若无版本实体，就会把增强后的字节码误认为原始制品（§5.5 末句）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassDefinitionVersion {
    /// 版本记录标识
    pub definition_version_id: String,
    /// 所属类
    pub class_id: ClassId,
    /// 字节码摘要（SHA-256 十六进制；摘要算法在采集侧实现）
    pub bytecode_hash: Option<String>,
    /// 定义/重定义时间
    pub definition_timestamp: Option<Timestamp>,
    /// 变换序号（同一类第 N 次 redefine）
    pub transformation_sequence: u32,
    /// 触发变换的 agent（`None` 表示原始定义）
    pub source_agent: Option<String>,
    /// 上一版本记录标识（形成版本链；首版为 `None`）
    pub previous_version_id: Option<String>,
}

impl ClassDefinitionVersion {
    /// 是否为原始定义（无 agent、序号为 0、无前身）。
    pub fn is_original(&self) -> bool {
        self.source_agent.is_none()
            && self.transformation_sequence == 0
            && self.previous_version_id.is_none()
    }
}

/// 隐藏类（JPA-02-007 §5.6）。
///
/// §5.6 末句：不能假设隐藏类能被普通类加载器枚举接口发现——
/// 因此 [`HiddenClass::discoverable_via_loader`] 默认 `false`，且它是**能力陈述**而非线索。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenClass {
    /// 类身份
    pub class_id: ClassId,
    /// 定义它的加载器
    pub defining_loader_id: Option<ClassLoaderId>,
    /// 隐藏类名称（含 JVM 生成的后缀）
    pub hidden_name: Option<String>,
    /// 关联的 Lookup 上下文（可获取时）
    pub lookup_context: Option<String>,
    /// 是否可通过普通加载器枚举发现
    pub discoverable_via_loader: bool,
}

/// 类实体（JPA-02-007 §5.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Class {
    /// 类实体身份
    pub id: ClassId,
    /// 逻辑身份四元组
    pub identity: ClassIdentity,
    /// 规范类名（展示用，`com.foo.Bar`）
    pub class_name: Option<String>,
    /// 二进制名（`com.foo.Bar$Nested`）
    pub binary_name: Option<String>,
    /// JVM 内部名（`com/foo/Bar$Nested`）
    pub internal_name: String,
    /// 类种类
    pub class_kind: ClassKind,
    /// 访问标志（原样保存 JVM flag 位）
    pub access_flags: Option<u32>,
    /// 父类引用
    pub superclass_id: Option<ClassId>,
    /// 接口引用
    pub interface_ids: Vec<ClassId>,
    /// 当前定义版本
    pub definition_version: Option<u64>,
    /// 定义版本链（§5.5：必须保留历史版本）
    pub versions: Vec<ClassDefinitionVersion>,
    /// 加载时间
    pub loaded_at: Option<Timestamp>,
    /// 卸载时间
    pub unloaded_at: Option<Timestamp>,
    /// 是否为隐藏类（§5.6 单独建模，此处为快速过滤的冗余标记）
    pub is_hidden: bool,
    /// 声明方法集合（仅身份引用，方法细节见 [`crate::method`]）
    pub method_ids: Vec<MethodId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Class {
    /// 以身份新建类实体（内部名必填——它是身份分量，缺失即为输入错误）。
    pub fn new(id: ClassId, identity: ClassIdentity) -> Self {
        let internal_name = identity.internal_name.clone();
        Self {
            id,
            method_ids: Vec::new(),
            class_name: None,
            binary_name: None,
            internal_name,
            identity,
            class_kind: ClassKind::Unknown,
            access_flags: None,
            superclass_id: None,
            interface_ids: Vec::new(),
            definition_version: None,
            versions: Vec::new(),
            loaded_at: None,
            unloaded_at: None,
            is_hidden: false,
            schema_version: schema_version(),
        }
    }

    /// 是否已卸载（卸载后不得再关联新观测）。
    pub fn is_unloaded(&self) -> bool {
        self.unloaded_at.is_some()
    }

    /// 追加一个定义版本并维护版本链（§5.5 的构造约束，非分析逻辑）。
    ///
    /// 若传入版本的 `previous_version_id` 与当前链尾不一致，返回 `false` 且**不写入**——
    /// 断链的版本历史比缺失版本历史更危险，因为它会支撑错误的「原始字节码」结论。
    pub fn push_definition_version(&mut self, version: ClassDefinitionVersion) -> bool {
        let expected = self
            .versions
            .last()
            .map(|v| v.definition_version_id.clone());
        if version.previous_version_id != expected {
            return false;
        }
        self.definition_version = Some(self.versions.len() as u64 + 1);
        self.versions.push(version);
        true
    }
}

/// 类成员（JPA-02-007 §6.1/§6.2）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClassMemberKind {
    /// 字段
    Field,
    /// 方法
    Method,
    /// 构造器
    Constructor,
    /// 嵌套类
    NestedClass,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

/// 字段（JPA-02-007 §6.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    /// 所属类
    pub class_id: ClassId,
    /// 字段名
    pub name: String,
    /// 字段描述符（`Ljava/lang/String;`、`I`）
    pub descriptor: String,
    /// 泛型签名
    pub generic_signature: Option<String>,
    /// 访问标志
    pub access_flags: Option<u32>,
    /// 是否静态
    pub is_static: bool,
    /// 是否 `final`（影响支配树语义，故显式建模而非留待分析推断）
    pub is_final: bool,
}

/// 类间关系（JPA-02-007 §6.3）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClassRelationKind {
    /// 继承
    Extends,
    /// 实现
    Implements,
    /// 嵌套归属
    NestMember,
    /// 宿主类
    NestHost,
    ///  permitted 子类集合
    PermittedSubclass,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl ClassRelationKind {
    /// 全部取值（§6.3 五类 + `Unknown`，共 6）。
    pub const ALL: [ClassRelationKind; 6] = [
        ClassRelationKind::Unknown,
        ClassRelationKind::Extends,
        ClassRelationKind::Implements,
        ClassRelationKind::NestMember,
        ClassRelationKind::NestHost,
        ClassRelationKind::PermittedSubclass,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(loader: Option<ClassLoaderId>, version: Option<u64>, name: &str) -> ClassIdentity {
        ClassIdentity {
            jvm_instance_id: JvmInstanceId::new(),
            class_loader_id: loader,
            internal_name: name.into(),
            definition_version: version,
        }
    }

    #[test]
    fn class_loader_types_are_six() {
        assert_eq!(ClassLoaderType::ALL.len(), 6);
        assert_eq!(ClassKind::ALL.len(), 9);
        assert_eq!(ClassRelationKind::ALL.len(), 6);
    }

    #[test]
    fn class_name_alone_is_not_identity() {
        // §3.1：只有类名的身份必须被识别为「名字即身份」的反模式
        let weak = identity(None, None, "com/foo/Bar");
        assert!(!weak.is_complete());
        assert!(weak.is_name_only());

        let strong = identity(Some(ClassLoaderId::new()), Some(1), "com/foo/Bar");
        assert!(strong.is_complete());
        assert!(!strong.is_name_only());
    }

    #[test]
    fn same_name_different_loader_are_different_classes() {
        let a = Class::new(
            ClassId::new(),
            identity(Some(ClassLoaderId::new()), Some(1), "com/foo/Bar"),
        );
        let b = Class::new(
            ClassId::new(),
            identity(Some(ClassLoaderId::new()), Some(1), "com/foo/Bar"),
        );
        assert_eq!(a.internal_name, b.internal_name);
        assert_ne!(
            a.identity.class_loader_id, b.identity.class_loader_id,
            "同名不同加载器必须落到不同身份"
        );
    }

    #[test]
    fn definition_version_chain_rejects_breaks() {
        let class_id = ClassId::new();
        let mut class = Class::new(
            class_id,
            identity(Some(ClassLoaderId::new()), Some(1), "com/foo/A"),
        );
        let first = ClassDefinitionVersion {
            definition_version_id: "v0".into(),
            class_id,
            bytecode_hash: Some("aa".into()),
            definition_timestamp: None,
            transformation_sequence: 0,
            source_agent: None,
            previous_version_id: None,
        };
        assert!(first.is_original());
        assert!(class.push_definition_version(first));

        // 跳过 v0 直接挂 v2 → 断链，必须拒绝
        let broken = ClassDefinitionVersion {
            definition_version_id: "v2".into(),
            class_id,
            bytecode_hash: Some("cc".into()),
            definition_timestamp: None,
            transformation_sequence: 2,
            source_agent: Some("jpa-probe".into()),
            previous_version_id: Some("v1".into()),
        };
        assert!(!class.push_definition_version(broken.clone()));
        assert_eq!(class.versions.len(), 1);

        let second = ClassDefinitionVersion {
            previous_version_id: Some("v0".into()),
            ..broken
        };
        assert!(class.push_definition_version(second));
        assert_eq!(class.definition_version, Some(2));
    }

    #[test]
    fn hidden_class_is_not_assumed_enumerable() {
        // §5.6：不能假设隐藏类能被普通加载器枚举发现
        let hidden = HiddenClass {
            class_id: ClassId::new(),
            defining_loader_id: None,
            hidden_name: None,
            lookup_context: None,
            discoverable_via_loader: false,
        };
        assert!(!hidden.discoverable_via_loader);
        assert!(ClassKind::Hidden.may_lack_artifact());
        assert!(!ClassKind::Class.may_lack_artifact());
    }

    #[test]
    fn unresolved_parent_is_not_root() {
        let jvm = JvmInstanceId::new();
        let mut loader = ClassLoader::new(ClassLoaderId::new(), jvm);
        assert!(!loader.parent_is_resolved());
        loader.root_confirmed = true;
        assert!(loader.parent_is_resolved());

        let child = ClassLoader {
            parent_loader_id: Some(loader.id),
            ..ClassLoader::new(ClassLoaderId::new(), jvm)
        };
        assert!(child.parent_is_resolved());
        // 未枚举类数量时必须为 None，不得记 0（§24.10 第 6 条）
        assert_eq!(loader.loaded_class_count, None);
    }

    #[test]
    fn unknown_class_kind_tag_is_absorbed() {
        assert_eq!(
            serde_json::from_str::<ClassKind>("\"SEALED\"").unwrap(),
            ClassKind::Unknown
        );
        assert_eq!(
            serde_json::from_str::<ClassLoaderType>("\"MODULE\"").unwrap(),
            ClassLoaderType::Unknown
        );
    }
}
