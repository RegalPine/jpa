//! WP-P4-010 集成测试：重载 / 多 ClassLoader 身份矩阵（JPA-04-008 §4、JPA-02-007 §7.2/§9）。
//!
//! 这一层要证的不是「能不能造出对象」，而是**证据不足时绝不给身份**：
//! §7.2 的「不得只由类名 + 方法名确定身份」与 §4.4 的「不同版本不得在缺乏映射
//! 证据时直接合并」都必须在这些用例里以负例形态被钉住。

mod common;

use common::{context_for, cpu_weight, java_frame, loader_only_context, native_frame, stack_of};
use jpa_analysis_method::callgraph::{CallAnalyzer, NodeKey};
use jpa_analysis_method::identity::{resolve, IdentityLedger, IdentityVerdict, UnresolvedReason};
use jpa_domain::profile::{FrameType, SymbolizationStatus};

/// 矩阵一：同名方法的**重载**。描述符不同 ⇒ 身份不同；描述符缺失 ⇒ 一律未决。
#[test]
fn overloaded_methods_keep_separate_identities_and_a_missing_descriptor_stays_unresolved() {
    let context = context_for(&[("app", "com/foo/Service", 1)]);
    let no_arg = java_frame(0, "com/foo/Service", "handle", Some("()V"), "app");
    let with_int = java_frame(1, "com/foo/Service", "handle", Some("(I)V"), "app");
    let blind = java_frame(2, "com/foo/Service", "handle", None, "app");

    let left = resolve(&no_arg, &context)
        .admissible()
        .expect("()V 证据齐备");
    let right = resolve(&with_int, &context)
        .admissible()
        .expect("(I)V 证据齐备");
    assert_ne!(
        left, right,
        "重载必须有不同身份，否则两个方法的热度被并成一个数"
    );
    assert_eq!(left.name, right.name);
    assert_eq!(left.class_identity, right.class_identity);

    let verdict = resolve(&blind, &context);
    assert_eq!(
        verdict.reason(),
        Some(UnresolvedReason::ClassNamePlusMethodNameOnly),
        "§7.2 禁止的形态必须报成「退化为类名+方法名」，不是「缺了个字段」"
    );
    assert!(verdict.clone().admissible().is_none());
}

/// 矩阵二：**多 ClassLoader** 装载同名同签名类 ⇒ 两个身份，绝不合并。
#[test]
fn the_same_class_name_in_two_loaders_is_two_identities() {
    let context = context_for(&[
        ("system", "com/foo/Widget", 1),
        ("plugin", "com/foo/Widget", 1),
    ]);
    let from_system = java_frame(0, "com/foo/Widget", "render", Some("()V"), "system");
    let from_plugin = java_frame(1, "com/foo/Widget", "render", Some("()V"), "plugin");

    let system = resolve(&from_system, &context)
        .admissible()
        .expect("system 侧已绑定");
    let plugin = resolve(&from_plugin, &context)
        .admissible()
        .expect("plugin 侧已绑定");
    assert_eq!(system.name, plugin.name);
    assert_eq!(
        system.class_identity.internal_name,
        plugin.class_identity.internal_name
    );
    assert_ne!(
        system.class_identity.class_loader_id, plugin.class_identity.class_loader_id,
        "§4.2 ClassLoader 参与身份：两个加载域就是两个类"
    );

    // 同一条栈上出现两次 ⇒ 图上是两个节点，不能被「同名」并成一个
    let stack = stack_of(vec![from_system, from_plugin]);
    let mut analyzer = CallAnalyzer::new(context);
    analyzer.absorb_stack(&stack, Some(&cpu_weight(2.0)));
    let keys: Vec<&NodeKey> = analyzer.graph().keys();
    assert_eq!(
        keys.iter().filter(|key| key.is_method_key()).count(),
        2,
        "多 ClassLoader 的两侧必须各自占一个图节点：{:?}",
        keys.iter().map(|key| key.label()).collect::<Vec<_>>()
    );
}

/// 矩阵三：同一 ClassLoader 下的**类定义版本**不同（热替换）⇒ 也是两个身份。
#[test]
fn a_hot_swapped_class_definition_produces_a_distinct_identity() {
    let context = context_for(&[("app", "com/foo/Service", 1), ("app", "com/foo/Service", 2)]);
    // `bind_class` 对同一 `(loader, 内部名)` 是覆盖写入，因此这里要直接比较两次绑定
    // 产出的版本号，而不是指望一个上下文同时记住两份定义。
    let frame = java_frame(0, "com/foo/Service", "handle", Some("()V"), "app");
    let identity = resolve(&frame, &context).admissible().expect("已绑定");
    assert!(
        identity.class_identity.definition_version.is_some(),
        "§7.2 要求身份含类定义版本"
    );
    let mut before = context_for(&[("app", "com/foo/Service", 1)]);
    let early = resolve(&frame, &before)
        .admissible()
        .expect("版本 1 已绑定");
    before = context_for(&[("app", "com/foo/Service", 2)]);
    let later = resolve(&frame, &before)
        .admissible()
        .expect("版本 2 已绑定");
    assert_ne!(
        early.class_identity.definition_version, later.class_identity.definition_version,
        "版本不同 ⇒ 身份不同（§4.4 不得在缺乏映射证据时直接合并）"
    );
}

/// 没有映射证据就没有身份：登记了 ClassLoader 但没绑过类。
#[test]
fn an_unbound_class_never_gets_a_guessed_identity() {
    let context = loader_only_context("app");
    let frame = java_frame(0, "com/foo/Service", "handle", Some("()V"), "app");
    let verdict = resolve(&frame, &context);
    assert_eq!(
        verdict.reason(),
        Some(UnresolvedReason::NoClassBinding),
        "有类名有方法名有描述符，但没有 ClassLoader/版本绑定，仍然不能当身份用"
    );
    assert!(verdict.admissible().is_none());
}

/// 非 Java 帧保留在图里，但**不冒充**方法身份（§8.5 用在身份维度）。
#[test]
fn native_and_unrecognized_frames_stay_visible_without_impersonating_a_method() {
    let context = context_for(&[("app", "com/foo/Service", 1)]);
    let java = java_frame(0, "com/foo/Service", "run", Some("()V"), "app");
    let native = native_frame(1, "libjvm.so!CallNode::inspect");
    let mystery = {
        let mut frame = native.clone();
        frame.frame_type = FrameType::UnknownFrame;
        frame
    };
    assert!(matches!(
        resolve(&java, &context),
        IdentityVerdict::Resolved(_)
    ));
    let anonymous = match resolve(&native, &context) {
        IdentityVerdict::Anonymous(anonymous) => anonymous,
        other => panic!("native 帧应当是匿名，实际 {other:?}"),
    };
    assert!(
        anonymous.locatable,
        "有指令地址就该报出可复核定位，否则报告说不清这帧从哪来"
    );
    assert!(!matches!(
        resolve(&mystery, &context),
        IdentityVerdict::Resolved(_)
    ));
}

/// 每一条未决原因都要能落到质量摘要，否则「未决」只是日志里的一句话。
#[test]
fn every_unresolved_reason_reaches_the_quality_summary() {
    let mut ledger = IdentityLedger::new();
    for reason in UnresolvedReason::ALL {
        let frame_id = format!("frame-{}", reason.label());
        ledger.record(IdentityVerdict::Unresolved { frame_id, reason }, None);
    }
    assert_eq!(
        ledger.unresolved_count(),
        UnresolvedReason::ALL.len() as u64
    );
    assert!(!ledger.is_complete(), "有未决就不算身份完整");
    let rows = ledger.quality_rows();
    assert_eq!(
        rows.len(),
        ledger.unresolved_count() as usize,
        "每一条未决都必须产出一行质量摘要"
    );
    for row in &rows {
        assert!(!row.detail.trim().is_empty(), "质量摘要不能说空话");
    }
    // 未决原因按 (计数降序, 标签升序) 排，保证跨轮逐字节可复现
    let refusals = ledger.refusals();
    for pair in refusals.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        assert!(
            left.1 > right.1 || (left.1 == right.1 && left.0.label() <= right.0.label()),
            "未决分布必须是确定序：{:?} 排在 {:?} 前面",
            left.0,
            right.0
        );
    }
    assert_eq!(
        refusals,
        ledger.refusals(),
        "同一份账本两次取值不得改变顺序"
    );
}

/// 账本把「冒充身份」的企图单独记账——这是 §7.2 唯一的可观测痕迹。
#[test]
fn the_ledger_separates_impersonation_from_plain_field_loss() {
    let context = context_for(&[("app", "com/foo/Service", 1)]);
    let mut ledger = IdentityLedger::new();
    // 三个帧：中间那个描述符齐备，两侧只剩「类名 + 方法名」
    let descriptors: [Option<&str>; 3] = [None, Some("(I)V"), None];
    for (index, descriptor) in descriptors.iter().enumerate() {
        let frame = java_frame(
            index as u32,
            "com/foo/Service",
            "handle",
            *descriptor,
            "app",
        );
        let verdict = resolve(&frame, &context);
        let evidence =
            (*descriptor).map(
                |_| jpa_analysis_method::identity::BindingEvidence::ArtifactDigest {
                    digest: "sha256:abc".to_string(),
                },
            );
        ledger.record(verdict, evidence.as_ref());
    }
    assert_eq!(ledger.frames(), 3);
    assert_eq!(
        ledger.impersonation_refusals(),
        2,
        "两次没有描述符就是两次「类名+方法名」冒充企图"
    );
    assert_eq!(ledger.content_addressed(), 1, "只有一帧带内容指纹");
    assert!(
        ledger.coverage() < 1.0,
        "三分之二未决时身份覆盖率必须低于 1：{}",
        ledger.coverage()
    );
}

/// 帧上的 Java 身份即使字段齐备，只要 `MethodIdentity::is_admissible()` 不认，
/// 本层也不给身份——唯一判据不能被绕过。
#[test]
fn the_admission_gate_is_the_only_way_out() {
    let context = context_for(&[("app", "com/foo/Service", 1)]);
    let mut frame = java_frame(0, "com/foo/Service", "handle", Some("()V"), "app");
    // 把符号状态改成失败：域层的 `is_admissible()` 之外没有第二道判据会拦它
    frame.symbolization_status = SymbolizationStatus::Failed;
    if let Some(identity) = frame.java_identity.as_mut() {
        identity.symbolization = SymbolizationStatus::Failed;
    }
    let verdict = resolve(&frame, &context);
    assert!(
        verdict.clone().admissible().is_none(),
        "符号解析失败的帧不得直接产出可采信身份"
    );
    assert_eq!(
        verdict.reason(),
        Some(UnresolvedReason::SymbolizationUnresolved)
    );
}
