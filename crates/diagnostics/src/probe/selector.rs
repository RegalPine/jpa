//! `probe::selector` —— 方法选择器（`JPA-05-002 §19.1` 的 `probe/selector.rs`）。
//!
//! §19.3 的第一个 trait 在此**逐字**落地：
//!
//! ```ignore
//! pub trait MethodSelector {
//!     fn resolve(&self, target: &JvmTarget) -> Result<Vec<MethodIdentity>, TraceError>;
//! }
//! ```
//!
//! # `-g` 判定发生在选择阶段，且必须留下计数
//!
//! 计划原文：「**只追 `javac -g` 编译的目标类**，无 LineNumberTable 者显式 `UNSUPPORTED`」。
//! 于是选择器有两种输出：
//!
//! - [`MethodSelector::resolve`] 只返回**能追**的身份清单（保持 §19.3 签名不变）；
//! - [`ClassNamePatternSelector::resolve_report`] 额外给出四类计数（装载数 / 不支持数 /
//!   缺描述符数 / 身份不可采数）。
//!
//! 两者必须同源：若 `resolve` 悄悄丢掉不支持的方法而不留计数，报告就会出现
//! 「用户要 5 个方法、系统装了 2 个、没人说为什么」的形状——这是 PD-25 族
//! 「只有正例的门禁等于没门禁」在数据面的同族问题。

use std::sync::Arc;

use jpa_domain::class::ClassIdentity;
use jpa_domain::ids::ClassLoaderId;
use jpa_domain::method::MethodIdentity;
use jpa_kernel::{ExitCode, JpaError};

use crate::target::JvmTarget;
use crate::TraceError;

/// 已加载类里的一个方法（选择器的输入面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownMethod {
    /// 方法名
    pub name: String,
    /// JVM 描述符；`None` = 该类的字节码没给出可采信描述符（§7.2 的禁止形态来源）
    pub descriptor: Option<String>,
    /// 是否有 LineNumberTable（`javac -g` 的直接后果）
    pub has_line_numbers: bool,
}

impl KnownMethod {
    /// `-g` 编译且描述符齐备的方法。
    #[must_use]
    pub fn traceable(name: impl Into<String>, descriptor: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            descriptor: Some(descriptor.into()),
            has_line_numbers: true,
        }
    }

    /// 有方法名但没有行号表（编译器未带 `-g`）。
    #[must_use]
    pub fn without_debug_info(name: impl Into<String>, descriptor: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            descriptor: Some(descriptor.into()),
            has_line_numbers: false,
        }
    }

    /// 连描述符都没有（重载无法区分）。
    #[must_use]
    pub fn without_descriptor(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            descriptor: None,
            has_line_numbers: true,
        }
    }
}

/// 目标 JVM 里已加载的一个类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownClass {
    /// JVM 内部名（`com/foo/Bar`）
    pub internal_name: String,
    /// 类加载器身份（§7.2：同名不同 loader 是两个类）
    pub class_loader_id: Option<ClassLoaderId>,
    /// 类定义版本（retransform 后会变）
    pub definition_version: Option<u64>,
    /// 该类的编译期调试信息总开关（`Agent` 侧由 `JVMTIClassSignature`/`debug` 属性报回）
    pub compiled_with_debug: bool,
    /// 方法清单
    pub methods: Vec<KnownMethod>,
}

impl KnownClass {
    /// 该类整体是否可追（类级 `-g` 判定）。
    #[must_use]
    pub fn supports_method_tracing(&self) -> bool {
        self.compiled_with_debug
    }
}

/// 类清单来源（真机上由 agent / `jcmd` 报回；测试里是假台账）。
///
/// 本 crate 不得依赖 `jpa-collector-attach`，因此这是注入点而不是实现。
pub trait ClassInventory: Send + Sync {
    /// 列出目标 JVM 当前已加载的类。
    fn classes(&self, target: &JvmTarget) -> Result<Vec<KnownClass>, TraceError>;
}

/// §19.3 逐字：**方法选择器**。
pub trait MethodSelector {
    /// 把选择意图解析成可追的方法身份清单。
    fn resolve(&self, target: &JvmTarget) -> Result<Vec<MethodIdentity>, TraceError>;
}

/// 一次选择的完整披露（四类计数 + 命中的类）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectionReport {
    /// 可追、已产出的身份
    pub admitted: Vec<MethodIdentity>,
    /// 命中的类数
    pub classes_matched: usize,
    /// 因无 `-g` / 无 LineNumberTable 被排除的方法数
    pub unsupported: usize,
    /// 因缺描述符（§7.2 禁止形态）被排除的方法数
    pub dropped_for_missing_descriptor: usize,
    /// 因身份不可采（如目标无实例身份）被排除的方法数
    pub dropped_for_inadmissible_identity: usize,
    /// 人读说明
    pub notes: Option<String>,
}

impl SelectionReport {
    /// 是否一个都没选中（空结果不是错误，但必须可见）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.admitted.is_empty()
    }

    /// 排除总数。
    #[must_use]
    pub fn excluded(&self) -> usize {
        self.unsupported
            + self.dropped_for_missing_descriptor
            + self.dropped_for_inadmissible_identity
    }

    /// 支持度结论：**不得**在只有排除项时给 `Supported`。
    #[must_use]
    pub fn grade(&self) -> jpa_domain::capability::SupportGrade {
        use jpa_domain::capability::SupportGrade;
        match (self.admitted.is_empty(), self.excluded()) {
            (true, 0) => SupportGrade::NotDetected,
            (true, _) => SupportGrade::Unsupported,
            (false, 0) => SupportGrade::Supported,
            (false, _) => SupportGrade::PartiallySupported,
        }
    }
}

/// 按「类名 [+ 方法名] [+ 描述符]」选择的方法选择器。
///
/// 类名支持**末尾 `*`**（`com.example.service.*`）；除此之外不做正则——正则会把
/// 「用户写了个非法表达式」变成「扫了全堆」，而后者在生产目标上是开销事故。
// 不 derive Debug：`inventory` 是 `Arc<dyn ClassInventory>`，§19.3 没给该 trait 要求
// Debug，硬加就是给实现者加约束（与「trait 形状照 §19.3」同一条纪律）。
#[derive(Clone)]
pub struct ClassNamePatternSelector {
    /// 类清单来源
    inventory: Arc<dyn ClassInventory>,
    /// 全限定类名（点号形式），可带末尾 `*`
    pub class_name: String,
    /// 方法名；`None` = 该类全部方法
    pub method_name: Option<String>,
    /// 描述符；`None` = 全部重载（逐个方法按自己的描述符出身份）
    pub descriptor: Option<String>,
}

impl ClassNamePatternSelector {
    /// 构造一个选择器。
    #[must_use]
    pub fn new(
        inventory: Arc<dyn ClassInventory>,
        class_name: impl Into<String>,
        method_name: Option<String>,
        descriptor: Option<String>,
    ) -> Self {
        Self {
            inventory,
            class_name: class_name.into(),
            method_name,
            descriptor,
        }
    }

    /// 点号类名 → JVM 内部名。
    fn internal_wanted(&self) -> String {
        self.class_name.replace('.', "/")
    }

    /// 类名是否命中（末尾 `*` 是唯一的通配形态）。
    fn class_matches(&self, internal_name: &str) -> bool {
        let wanted = self.internal_wanted();
        match wanted.strip_suffix('*') {
            Some(prefix) => internal_name.starts_with(prefix),
            None => internal_name == wanted,
        }
    }

    /// 带四类计数的选择（审计、报告与 `UNSUPPORTED` 判定的数据源）。
    pub fn resolve_report(&self, target: &JvmTarget) -> Result<SelectionReport, TraceError> {
        if self.class_name.is_empty() {
            return Err(JpaError::invalid_input(
                "类名为空：不得用空选择器扫描目标 JVM 的全部已加载类",
            )
            .with_operation("diagnostics.probe.select")
            .with_exit_code(ExitCode::UsageError));
        }
        // §7.2 的根子在这里：类身份的第一个分量就是 JVM 实例。没有实例身份，
        // 产出的每一条 MethodIdentity 都不可采信，与其造出假身份不如直接拒。
        let Some(instance) = target.instance_id else {
            return Err(JpaError::invalid_input(format!(
                "目标 {} 尚无 JVM 实例身份，无法构造可采信的类身份（JPA-02-007 §7.2）",
                target.audit_key()
            ))
            .with_operation("diagnostics.probe.select")
            .with_exit_code(ExitCode::TargetNotFound));
        };
        let classes = self.inventory.classes(target)?;
        let mut report = SelectionReport::default();
        for class in classes
            .iter()
            .filter(|class| self.class_matches(&class.internal_name))
        {
            report.classes_matched += 1;
            let class_traceable = class.supports_method_tracing();
            for method in &class.methods {
                if self
                    .method_name
                    .as_ref()
                    .is_some_and(|want| want != &method.name)
                {
                    continue;
                }
                if self
                    .descriptor
                    .as_ref()
                    .is_some_and(|want| Some(want) != method.descriptor.as_ref())
                {
                    continue;
                }
                // 类级或方法级缺调试信息 → UNSUPPORTED，不进入装载清单也不伪造事件。
                if !class_traceable || !method.has_line_numbers {
                    report.unsupported += 1;
                    continue;
                }
                let Some(descriptor) = method.descriptor.clone() else {
                    report.dropped_for_missing_descriptor += 1;
                    continue;
                };
                let identity = MethodIdentity {
                    class_identity: ClassIdentity {
                        jvm_instance_id: instance,
                        class_loader_id: class.class_loader_id,
                        internal_name: class.internal_name.clone(),
                        definition_version: class.definition_version,
                    },
                    name: method.name.clone(),
                    descriptor: Some(descriptor),
                };
                // 双保险：§7.2 的三条判据由 domain 自己判，本层不复制判据。
                if !identity.is_admissible() {
                    report.dropped_for_inadmissible_identity += 1;
                    continue;
                }
                report.admitted.push(identity);
            }
        }
        Ok(report)
    }
}

impl MethodSelector for ClassNamePatternSelector {
    fn resolve(&self, target: &JvmTarget) -> Result<Vec<MethodIdentity>, TraceError> {
        Ok(self.resolve_report(target)?.admitted)
    }
}

impl std::fmt::Debug for ClassNamePatternSelector {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClassNamePatternSelector")
            .field("class_name", &self.class_name)
            .field("method_name", &self.method_name)
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_security::EnvironmentLevel;

    #[derive(Debug)]
    struct FixedClasses(Vec<KnownClass>);

    impl ClassInventory for FixedClasses {
        fn classes(&self, _target: &JvmTarget) -> Result<Vec<KnownClass>, TraceError> {
            Ok(self.0.clone())
        }
    }

    fn target(with_instance: bool) -> JvmTarget {
        let mut target = JvmTarget::identified(
            1234,
            if with_instance {
                jpa_kernel::JvmInstanceId::new()
            } else {
                jpa_kernel::JvmInstanceId::nil()
            },
            1_700_000_000_000,
            501,
            "com.example.App",
            EnvironmentLevel::Production,
        );
        if !with_instance {
            target.instance_id = None;
        }
        target
    }

    fn loader() -> ClassLoaderId {
        ClassLoaderId::new()
    }

    fn selector(classes: Vec<KnownClass>) -> ClassNamePatternSelector {
        ClassNamePatternSelector::new(
            Arc::new(FixedClasses(classes)),
            "com.example.OrderService",
            Some("createOrder".to_string()),
            None,
        )
    }

    #[test]
    fn a_g_compiled_method_resolves_to_an_admissible_identity() {
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(3),
            compiled_with_debug: true,
            methods: vec![KnownMethod::traceable(
                "createOrder",
                "(Lcom/example/Order;)V",
            )],
        };
        let report = selector(vec![class])
            .resolve_report(&target(true))
            .expect("选择应成功");
        assert_eq!(report.admitted.len(), 1);
        assert_eq!(report.excluded(), 0);
        assert!(report.admitted[0].is_admissible());
        assert_eq!(
            report.grade(),
            jpa_domain::capability::SupportGrade::Supported
        );
    }

    #[test]
    fn a_class_without_debug_info_yields_unsupported_not_an_empty_success() {
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: false,
            methods: vec![KnownMethod::traceable("createOrder", "()V")],
        };
        let report = selector(vec![class])
            .resolve_report(&target(true))
            .expect("不支持不是错误");
        assert!(report.is_empty(), "无 -g 不得产出可装载身份");
        assert_eq!(report.unsupported, 1, "但必须留下计数");
        assert_eq!(
            report.grade(),
            jpa_domain::capability::SupportGrade::Unsupported,
            "结论是 UNSUPPORTED 而不是「没找到」"
        );
    }

    #[test]
    fn a_method_without_line_numbers_is_never_promoted_to_supported() {
        // 类带 -g 属性但这个方法的 LineNumberTable 缺失（部分编译/混淆后剥离）。
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: true,
            methods: vec![
                KnownMethod::without_debug_info("createOrder", "()V"),
                KnownMethod::traceable("createOrder", "(I)V"),
            ],
        };
        let report = selector(vec![class])
            .resolve_report(&target(true))
            .expect("ok");
        assert_eq!(report.unsupported, 1);
        assert_eq!(report.admitted.len(), 1);
        assert_eq!(report.admitted[0].descriptor.as_deref(), Some("(I)V"));
        assert_eq!(
            report.grade(),
            jpa_domain::capability::SupportGrade::PartiallySupported,
            "部分成功必须投影为 PARTIALLY_SUPPORTED"
        );
    }

    #[test]
    fn a_target_without_instance_identity_is_refused_rather_than_fabricated() {
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: true,
            methods: vec![KnownMethod::traceable("createOrder", "()V")],
        };
        let err = selector(vec![class])
            .resolve_report(&target(false))
            .expect_err("无实例身份必须拒");
        assert_eq!(err.exit_code(), ExitCode::TargetNotFound);
        assert!(err.summary().contains("JVM 实例身份"), "{err}");
    }

    #[test]
    fn overloads_without_a_descriptor_are_dropped_not_emitted() {
        // §7.2 明禁「类名 + 方法名」形态：宁可丢也不产出不可采信的身份。
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: true,
            methods: vec![KnownMethod::without_descriptor("createOrder")],
        };
        let report = selector(vec![class])
            .resolve_report(&target(true))
            .expect("ok");
        assert!(report.admitted.is_empty());
        assert_eq!(report.dropped_for_missing_descriptor, 1);
        assert_eq!(
            report
                .admitted
                .iter()
                .filter(|m| m.is_class_name_plus_method_name())
                .count(),
            0,
            "反证：产出集里一条「类名+方法名」都不许有"
        );
    }

    #[test]
    fn an_explicit_descriptor_narrows_to_that_overload() {
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: true,
            methods: vec![
                KnownMethod::traceable("createOrder", "()V"),
                KnownMethod::traceable("createOrder", "(I)V"),
            ],
        };
        let sel = ClassNamePatternSelector::new(
            Arc::new(FixedClasses(vec![class])),
            "com.example.OrderService",
            Some("createOrder".to_string()),
            Some("(I)V".to_string()),
        );
        let report = sel.resolve_report(&target(true)).expect("ok");
        assert_eq!(report.admitted.len(), 1);
        assert_eq!(report.admitted[0].descriptor.as_deref(), Some("(I)V"));
    }

    #[test]
    fn a_trailing_wildcard_matches_several_classes_and_keeps_the_counts() {
        let make = |name: &str| KnownClass {
            internal_name: name.to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: true,
            methods: vec![KnownMethod::traceable("createOrder", "()V")],
        };
        let sel = ClassNamePatternSelector::new(
            Arc::new(FixedClasses(vec![
                make("com/example/svc/A"),
                make("com/example/svc/B"),
                make("com/example/other/C"),
            ])),
            "com.example.svc.*",
            Some("createOrder".to_string()),
            None,
        );
        let report = sel.resolve_report(&target(true)).expect("ok");
        assert_eq!(report.classes_matched, 2);
        assert_eq!(report.admitted.len(), 2);
        assert_eq!(report.excluded(), 0);
    }

    #[test]
    fn no_match_is_an_empty_report_rather_than_an_error() {
        // 「没找到方法」不能是错误：错误意味着失败，而这里的事实是零命中 + 命中类数为 0。
        let sel = ClassNamePatternSelector::new(
            Arc::new(FixedClasses(Vec::new())),
            "com.example.Absent",
            None,
            None,
        );
        let report = sel.resolve_report(&target(true)).expect("ok");
        assert!(report.is_empty());
        assert_eq!(report.classes_matched, 0);
        assert_eq!(
            report.grade(),
            jpa_domain::capability::SupportGrade::NotDetected,
            "零命中不等于不支持"
        );
    }

    #[test]
    fn an_empty_class_name_is_refused_instead_of_scanning_the_whole_heap() {
        let sel = ClassNamePatternSelector::new(Arc::new(FixedClasses(Vec::new())), "", None, None);
        let err = sel.resolve_report(&target(true)).expect_err("空类名必须拒");
        assert_eq!(err.exit_code(), ExitCode::UsageError);
    }

    #[test]
    fn the_trait_signature_stays_the_spec_one() {
        // §19.3 逐字：通过 trait 对象调用一次，签名漂移会在这里编译不过。
        let class = KnownClass {
            internal_name: "com/example/OrderService".to_string(),
            class_loader_id: Some(loader()),
            definition_version: Some(1),
            compiled_with_debug: true,
            methods: vec![KnownMethod::traceable("createOrder", "()V")],
        };
        let dyn_selector: Arc<dyn MethodSelector> = Arc::new(selector(vec![class]));
        let resolved: Vec<MethodIdentity> = dyn_selector.resolve(&target(true)).expect("ok");
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved[0].class_identity.internal_name,
            "com/example/OrderService"
        );
    }
}
