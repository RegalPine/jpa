//! 基数与标签契约测试（计划 §7 守护测试第 2 项）。
//!
//! ## 这个文件防的是什么
//!
//! `crates/domain` 的枚举取值表是**对外契约**：`storage` 的 40 张表用这些标签做
//! 外键取值域与列式 `ENUM` 校验，`report` 与 `query` 按标签检索，导入的旧数据集
//! 更是直接把这些字符串写在了磁盘上。因此两类静默改动必须在本轮就被拦住：
//!
//! 1. **增删变体**——规范说 18 类实体，代码变成 17 或 19，没人会发现；
//! 2. **重命名变体**——`rename_all = "SCREAMING_SNAKE_CASE"` 下改个字段名就等于
//!    改了一个持久化标签，旧数据反序列化后全部落进 `#[serde(other)] Unknown`。
//!
//! 所以这里的数字**全部写死为本轮核对规范得到的字面值**，而不是从代码反推：
//! 写死才有拦截力。真要改动，必须同时改这里，并在 ADR 里说明（JPA-02-012 §24.10）。
//!
//! ## 覆盖的规范条款
//!
//! - JPA-02-012 §24.1：`EntityType` 18 类实体
//! - JPA-02-012 §21.2 / §21.3：质量 9 维度 / 11 类问题（∪ JPA-09-002 WP-P2-012 七项）
//! - JPA-02-011 §15.2 / §15.3：关联 6 类型 / 11 项元数据
//! - JPA-02-012 §8.8：统一事件 10 类
//! - JPA-02-003 §16.1：Profile 质量 8 维；§6.3：权重 6 语义
//! - JPA-02-003 §12.3 / §12.4：差分 11 类差异轴（P5 加性扩至 12）/ 可比性四态 / 归一化五策略
//! - JPA-02-004 / JPA-04-004 / JPA-04-005：内存本体 26 个枚举（P5 WP-P5-001~005）
//! - JPA-02-005 / JPA-04-006：GC 本体 19 个枚举（P5 WP-P5-006）
//! - JPA-04-007 §4/§9/§10/§19 + JPA-02-006 §11/§15：P6 锁本体与线程池 10 个枚举
//!   （WP-P6-004~006 与 WP-P3-010/011）
//! - JPA-04-009 §8/§9 + JPA-04-007 §14.1：P6 异步关联 4 个枚举（WP-P6-007~012）
//! - JPA-02-012 §8.3/§8.6/§20.1~§20.4/§24.5/§27.1 + JPA-05-001 §7.2/§7.4/§7.6：
//!   P7 指标与诊断本体 14 个枚举（WP-P7-005/007/010/011）
//! - JPA-09-004 §16.4 + `JPA-ADR-008` §5：在线能力支持度投影的两枚标签枚举与
//!   49 格不变量（I2/I3/I4，计划 §0.2 冲突 3 的落码面）
//! - JPA-01-013 §8/§9.1/§9.3/§16.1/§22.1：P9 Agent 本体 5 个枚举（WP-P9-001/002，
//!   意图八类 / 上下文六投影 / 可信度五分法 / 自主等级五档 / 任务状态十二态）
//! - 其余各 WP 的枚举全集（数量锁定 + 去重 + 标签往返）

use jpa_domain::agent::{AutonomyLevel, ContextSlot, ContextTrust, IntentCategory, PlanStatus};
use jpa_domain::application::{ApplicationType, DeploymentType, LifecycleStatus};
use jpa_domain::capability::{
    CapabilityEntry, CapabilityKind, CapabilityProbeSource, CapabilityProfile,
    CapabilityReportLabel, CapabilityState, ProbeValue, SupportGrade, UnavailableReason,
};
use jpa_domain::class::{ClassKind, ClassLoaderType, ClassRelationKind};
use jpa_domain::diagnostic::{CancelReason, DiagnosticPhase, DiagnosticType, ImpactSeverity};
use jpa_domain::environment::{
    ConfigurationCategory, IdentitySourceKind, JvmImplementationKind, OsFamily, SnapshotType,
};
use jpa_domain::event::EventCategory;
use jpa_domain::finding::{
    EvidenceLocator, EvidencePolarity, EvidenceType, FindingDomain, FindingStatus, FindingType,
    InconclusiveReason,
};
use jpa_domain::gc::{
    CollectionTarget, CollectorFamily, CycleLinkBasis, DuplicateOrigin, GcAffectedScope,
    GcApplicationConcurrency, GcCause, GcCycleStatus, GcCycleType, GcEventType, GcExecutionMode,
    GcParallelism, GcPauseType, GcPhaseType, GcRequester, GcStandardizedField, GcTrigger,
    GenerationKind, ReclaimedBytesBasis,
};
use jpa_domain::jvm::{JvmStatus, LifecycleEventType};
use jpa_domain::kernel::{
    ConfidenceLevel, ErrorKind, ExitCode, ProvenanceOrigin, QualityState, RawUnit, Severity,
    SourceKind, TimeScale, VersionComponent, VersionInfo,
};
use jpa_domain::lock::{
    CollectionCompleteness, ContentionType, DeadlockGrade, DeadlockType, LockEventKind,
    LockEventSource, LockType, SelfReportConsistency, WaitGraphNodeKind, WaitTimeCaliber,
};
use jpa_domain::memory::{
    AccountingChoice, ArrayShape, ClassEntityKind, EdgeInclusion, EdgeOrigin, FieldKind,
    GcRootDataQuality, GcRootKind, GraphBuildStatus, GraphObjectKind, GraphReferenceType,
    HeapDumpFormat, HeapOrganization, IdentitySource, MemoryRegionKind, MemorySpaceType,
    ObjectCompleteness, ObjectKind, PrimitiveElementType, Reachability, ReachabilityPolicy,
    ReferenceKind, ReferenceStrength, SizeMetric, SnapshotMatch, SnapshotSemantics,
};
use jpa_domain::method::{MethodKind, SignatureForm};
use jpa_domain::metric::{
    AggregationType, AggregationWindowKind, MetricScope, MetricSemanticType, MetricType,
    MetricUnit, MetricUnitDimension, MetricValueType, RetentionClass, SamplingMethod,
    ScalarColumnSlot,
};
use jpa_domain::process::ProcessState;
use jpa_domain::profile::{
    CollectionMode, ComparabilityVerdict, ComparisonDimension, DataStatus, DifferenceDirection,
    FrameOrigin, FrameProvenance, FrameType, IntervalKind, NormalizationStrategy, ProfileMetric,
    ProfileType, SampleType, SessionStatus, StackStatus, SymbolizationStatus, ThreadAttribution,
    WeightSemantics, WeightUnit,
};
use jpa_domain::quality::{
    AbsentReason, Presence, ProfileQualityDimension, QualityDimension, QualityIssue,
};
use jpa_domain::relation::{
    unmapped_range_relations, CorrelationClass, CorrelationMethod, CorrelationType, EntityType,
    IDENTITY_RELATIONS, UNMAPPED_RANGE_RELATIONS_EXPECTED,
};
use jpa_domain::temporal::{
    ClockDomainType, ClockType, TemporalRelationType, TimeOriginKind, UncertaintySource,
};
use jpa_domain::thread::{
    CauseVerdict, DiagnosticAxis, JavaThreadState, PerformancePhenomenon, PinningReason,
    PoolExhaustionEvidence, PoolReuseConstraint, QueueBound, SaturationShape, StackCompleteness,
    StackSourceKind, StarvationCause, ThreadLifecycleEventType, ThreadLifecycleStage, ThreadType,
};
use jpa_domain::trace::{
    AsyncCarrierKind, Baggage, ContextKind, CorrelationStrategy, LogicalCallKind, ParentState,
    PropagationCarrier, RelationshipType, RootWitness, SamplingDecision, SamplingStrategy,
    SpanKind, SpanLifecycle, SpanStatus, TraceCompleteness, TraceLifecycle, WaitCategory,
};
use serde::de::DeserializeOwned;

// --------------------------------------------------------------------------------------
// 通用检查器
// --------------------------------------------------------------------------------------

/// 取值表不得出现重复项。重复会让「基数对了」变成假象（两个相同变体凑数）。
fn assert_unique<T: PartialEq + std::fmt::Debug>(items: &[T], label: &str) {
    for (index, left) in items.iter().enumerate() {
        for right in &items[index + 1..] {
            assert_ne!(left, right, "{label} 的取值表存在重复项 {left:?}");
        }
    }
}

/// 锁定「只有数量」的枚举：基数 + 去重。
fn check_count<E: PartialEq + std::fmt::Debug>(
    label: &str,
    all: &[E],
    expected_len: usize,
    source: &str,
) {
    assert_eq!(
        all.len(),
        expected_len,
        "{label} 基数应为 {expected_len}（依据 {source}），实际 {} —— 增删变体是破坏性变更，需走 ADR",
        all.len()
    );
    assert_unique(all, label);
}

/// 锁定「规范列举 + 唯一兜底」形态的枚举：基数、去重、标签集合逐字、双向往返。
///
/// 前置约定：`catch_all` 是 `#[serde(other)]` 的兜底变体，且**不在**规范列举内
/// （因此 `all` 比 `spec` 恰多一个）。若某枚举的 `Unknown` 本身就是规范取值
/// （如 `FrameType::UNKNOWN_FRAME`），不得使用本函数，退化为 [`check_count`]。
fn check_locked<E>(
    label: &str,
    all: &[E],
    spec: &[&'static str],
    catch_all: E,
    expected_all: usize,
    expected_spec: usize,
    source: &str,
) where
    E: Copy + PartialEq + std::fmt::Debug + serde::Serialize + DeserializeOwned,
{
    assert_eq!(
        all.len(),
        expected_all,
        "{label} 全集基数应为 {expected_all}（依据 {source}），实际 {}",
        all.len()
    );
    assert_eq!(
        spec.len(),
        expected_spec,
        "{label} 规范列举应为 {expected_spec}（依据 {source}），实际 {}",
        spec.len()
    );
    assert_eq!(
        all.len(),
        spec.len() + 1,
        "{label} 应恰有一个不在规范列举内的兜底变体"
    );
    assert_unique(all, label);
    assert_unique(spec, label);

    // 1) 每个非兜底变体的序列化标签必须在规范列举内 —— 拦住「改了变体名但没改 SPEC_TAGS」，
    //    因为改名会立刻让序列化标签脱离规范集合。
    for value in all {
        if *value == catch_all {
            continue;
        }
        let serialized = serde_json::to_string(value)
            .unwrap_or_else(|e| panic!("{label} 的 {value:?} 无法序列化: {e}"));
        let tag = serialized.trim_matches('"');
        assert!(
            spec.contains(&tag),
            "{label} 的 {value:?} 序列化标签 {tag} 不在 {source} 列举内（改名即破坏历史数据）"
        );
    }

    // 2) 每个规范标签必须反序列化回对应变体本身，且不得被兜底吞掉 ——
    //    拦住「改了变体名但同步改了 SPEC_TAGS」这种自洽的破坏性改动。
    for tag in spec {
        let parsed: E = serde_json::from_str(&format!("\"{tag}\""))
            .unwrap_or_else(|e| panic!("{label} 的规范标签 {tag} 无法反序列化: {e}"));
        assert!(
            all.contains(&parsed),
            "{label} 的规范标签 {tag} 反序列化结果不在 ALL 内"
        );
        assert_ne!(parsed, catch_all, "{label} 的规范标签 {tag} 被兜底变体吞掉");
    }

    // 3) 兜底变体必须真的兜底：未知标签落回它而不是报错（否则新来源会让旧版本读盘失败）。
    let fallback: E = serde_json::from_str("\"TAG_ADDED_AFTER_THIS_RELEASE\"")
        .unwrap_or_else(|e| panic!("{label} 缺 #[serde(other)] 兜底，未知标签直接报错: {e}"));
    assert_eq!(fallback, catch_all, "{label} 的未知标签未落到兜底变体");
}

/// 锁定「规范列举已含兜底取值」的枚举：基数、去重、标签逐字、未知标签落入兜底变体。
///
/// 与 [`check_locked`] 的差别只在数量关系：JPA-02-004 §5.2/§7.2/§8.1/§8.3/§10.2/§17.2、
/// JPA-04-004 §4.2/§5.1、JPA-04-006 §6.2/§7.1 这些表的 `UNKNOWN` **本身就是列举的一项**，
/// 所以 `all` 与 `spec` 等长，不能按「规范列举 + 唯一兜底」去卡。
fn check_listed<E>(
    label: &str,
    all: &[E],
    spec: &[&'static str],
    catch_all: E,
    expected_len: usize,
    source: &str,
) where
    E: Copy + PartialEq + std::fmt::Debug + serde::Serialize + DeserializeOwned,
{
    assert_eq!(
        all.len(),
        expected_len,
        "{label} 全集基数应为 {expected_len}（依据 {source}），实际 {}",
        all.len()
    );
    assert_eq!(
        spec.len(),
        expected_len,
        "{label} 的写死清单与基数不等长（依据 {source}）—— 两边必须同步改动"
    );
    assert_unique(all, label);
    assert_unique(spec, label);
    for value in all {
        let serialized = serde_json::to_string(value)
            .unwrap_or_else(|e| panic!("{label} 的 {value:?} 无法序列化: {e}"));
        let tag = serialized.trim_matches('"');
        assert!(
            spec.contains(&tag),
            "{label} 的 {value:?} 序列化标签 {tag} 不在 {source} 列举内（改名即破坏历史数据）"
        );
    }
    for tag in spec {
        let parsed: E = serde_json::from_str(&format!("\"{tag}\""))
            .unwrap_or_else(|e| panic!("{label} 的规范标签 {tag} 无法反序列化: {e}"));
        assert!(
            all.contains(&parsed),
            "{label} 的规范标签 {tag} 反序列化结果不在 ALL 内"
        );
    }
    let fallback: E = serde_json::from_str("\"TAG_ADDED_AFTER_THIS_RELEASE\"")
        .unwrap_or_else(|e| panic!("{label} 缺 #[serde(other)] 兜底，未知标签直接报错: {e}"));
    assert_eq!(fallback, catch_all, "{label} 的未知标签未落到兜底变体");
}

/// 锁定「本层判定结果 / 策略选择」形态的枚举：基数、去重、标签逐字，且**未知标签必须报错**。
///
/// 这类取值由本层产生而不是来自外部来源，静默降级等于凭空造出一个从未出现过的档位
/// （JPA-02-012 §24.10「不允许未知值默认转成零」的反向形式），因此它们既没有
/// `#[serde(other)]` 也不该有 —— 与 §12 差分契约四个枚举同一口径。
fn check_strict<E>(label: &str, all: &[E], spec: &[&'static str], expected_len: usize, source: &str)
where
    E: Copy + PartialEq + std::fmt::Debug + serde::Serialize + DeserializeOwned,
{
    assert_eq!(
        all.len(),
        expected_len,
        "{label} 基数应为 {expected_len}（依据 {source}），实际 {}",
        all.len()
    );
    assert_eq!(
        spec.len(),
        expected_len,
        "{label} 的写死清单与基数不等长（依据 {source}）"
    );
    assert_unique(all, label);
    assert_unique(spec, label);
    for value in all {
        let serialized = serde_json::to_string(value)
            .unwrap_or_else(|e| panic!("{label} 的 {value:?} 无法序列化: {e}"));
        let tag = serialized.trim_matches('"');
        assert!(
            spec.contains(&tag),
            "{label} 的 {value:?} 序列化标签 {tag} 不在 {source} 列举内"
        );
        let parsed: E = serde_json::from_str(&format!("\"{tag}\""))
            .unwrap_or_else(|e| panic!("{label} 的标签 {tag} 无法反序列化: {e}"));
        assert_eq!(parsed, *value, "{label} 的标签 {tag} 往返后改变了变体");
    }
    let bogus: Result<E, serde_json::Error> =
        serde_json::from_str("\"TAG_ADDED_AFTER_THIS_RELEASE\"");
    assert!(
        bogus.is_err(),
        "{label} 是本层判定结果而非外部来源取值（{source}），不得带 #[serde(other)] 静默吞掉未知标签"
    );
}

macro_rules! locked {
    ($label:literal, $ty:ident::$catch:ident, $all:expr, $spec:expr,
     [ $($tag:literal),+ $(,)? ], $src:literal) => {{
        let all: &[_] = $all;
        let spec: &[&'static str] = $spec;
        // 写死的清单就是基数基准：SPEC_TAGS 必须与它逐字一致（排序后等值 ⇒ 长度也等值），
        // ALL 必须比它恰好多一个兜底变体 —— 两个断言合起来把 all/spec 的基数同时钉死。
        let mut want: Vec<&str> = vec![$($tag),+];
        want.sort_unstable();
        let mut given: Vec<&str> = spec.to_vec();
        given.sort_unstable();
        assert_eq!(given, want, "{} 的规范标签集合被改动（{}）", $label, $src);
        check_locked($label, all, spec, $ty::$catch, want.len() + 1, want.len(), $src);
    }};
}

macro_rules! counted {
    ($label:literal, $all:expr, $expected:expr, $src:literal) => {{
        let all: &[_] = $all;
        check_count($label, all, $expected, $src);
    }};
}

// --------------------------------------------------------------------------------------
// JPA-02-012 §24.1 —— 实体类型 18 类
// --------------------------------------------------------------------------------------

#[test]
fn entity_type_matches_jpa_02_012_s24_1() {
    locked!(
        "EntityType",
        EntityType::Unknown,
        &EntityType::ALL,
        &EntityType::SPEC_TAGS,
        [
            "APPLICATION",
            "DEPLOYMENT",
            "JVM_INSTANCE",
            "PROCESS",
            "HOST",
            "CONTAINER",
            "THREAD",
            "CLASS",
            "METHOD",
            "PROFILE",
            "TRACE",
            "SPAN",
            "EVENT",
            "METRIC",
            "SNAPSHOT",
            "ANALYSIS_RESULT",
            "FINDING",
            "EVIDENCE"
        ],
        "JPA-02-012 §24.1"
    );
    // §24.1 的 18 类里没有 GcEvent / Sample：GC 事件落在 EVENT，样本落在 PROFILE。
    // 这两个名字最容易被误当成独立实体补进来，故显式钉住。
    for forbidden in ["GC_EVENT", "SAMPLE", "FRAME", "STACK"] {
        assert!(
            !EntityType::SPEC_TAGS.contains(&forbidden),
            "EntityType 混入了非 §24.1 标签 {forbidden}"
        );
    }
}

// --------------------------------------------------------------------------------------
// JPA-02-012 §21.2 / §21.3 —— 质量维度与问题
// --------------------------------------------------------------------------------------

#[test]
fn quality_dimension_matches_jpa_02_012_s21_2() {
    locked!(
        "QualityDimension",
        QualityDimension::Unknown,
        &QualityDimension::ALL,
        &QualityDimension::SPEC_TAGS,
        [
            "COMPLETENESS",
            "ACCURACY",
            "PRECISION",
            "CONSISTENCY",
            "TIMELINESS",
            "PROVENANCE",
            "COVERAGE",
            "PARSEABILITY",
            "SAMPLING_QUALITY"
        ],
        "JPA-02-012 §21.2"
    );
}

#[test]
fn quality_issue_matches_jpa_02_012_s21_3() {
    // §21.3 十一类：逐字锁定
    let mut want: Vec<&str> = QualityIssue::SPEC_TAGS.to_vec();
    want.sort_unstable();
    assert_eq!(
        want,
        vec![
            "DROPPED_SAMPLE",
            "IDENTITY_AMBIGUITY",
            "INVALID_TIMESTAMP",
            "MISSING_DATA",
            "PARSE_ERROR",
            "PARTIAL_CAPTURE",
            "SOURCE_INCOMPATIBILITY",
            "TRUNCATED_STACK",
            "UNKNOWN_CLOCK_DOMAIN",
            "UNRESOLVED_SYMBOL",
            "UNSUPPORTED_EVENT"
        ],
        "§21.3 的质量问题标签集合被改动"
    );
    assert_eq!(QualityIssue::SPEC_TAGS.len(), 11, "§21.3 是十一类");
    assert_eq!(QualityIssue::SPEC_LEN, 11, "SPEC_LEN 常量与 SPEC_TAGS 漂移");
    assert_eq!(
        QualityIssue::ALL.len(),
        16,
        "全集 = 11 规范 + 4 扩展 + 兜底"
    );
    assert_unique(&QualityIssue::ALL, "QualityIssue");

    // 扩展项恰好 4 个，且必须显式标注为扩展（§21.3 之外的补充不得冒充规范项）
    let extensions: Vec<QualityIssue> = QualityIssue::ALL
        .iter()
        .copied()
        .filter(|issue| issue.is_extension())
        .collect();
    assert_eq!(
        extensions.len(),
        4,
        "JPA-09-002 带来的扩展项应为 4（Duplicate/Invalid Unit/Incomplete/Corrupted）"
    );
    assert_eq!(
        QualityIssue::ALL.len() - QualityIssue::SPEC_TAGS.len() - 1,
        extensions.len(),
        "存在既不在 §21.3 列举内、又未标记为扩展的质量问题"
    );

    // JPA-09-002 WP-P2-012 七项必须全映射，一项不落（否则 WP-P2-012 的覆盖率断言是假的）
    assert_eq!(
        QualityIssue::JPA09_002_ITEMS.len(),
        7,
        "JPA-09-002 列了七项"
    );
    for item in QualityIssue::JPA09_002_ITEMS {
        let mapped = QualityIssue::from_jpa09_002(item)
            .unwrap_or_else(|| panic!("JPA-09-002 的「{item}」没有映射到 QualityIssue"));
        assert_ne!(
            mapped,
            QualityIssue::Unknown,
            "「{item}」被兜底变体吞掉，等于该检测项没有落点"
        );
    }
}

#[test]
fn profile_quality_dimension_matches_jpa_02_003_s16_1() {
    locked!(
        "ProfileQualityDimension",
        ProfileQualityDimension::Unknown,
        &ProfileQualityDimension::ALL,
        &ProfileQualityDimension::SPEC_TAGS,
        [
            "COMPLETENESS",
            "SAMPLING_LOSS",
            "STACK_COMPLETENESS",
            "SYMBOLIZATION_QUALITY",
            "TIMESTAMP_QUALITY",
            "THREAD_ATTRIBUTION",
            "WEIGHT_RELIABILITY",
            "ENVIRONMENT_COMPLETENESS"
        ],
        "JPA-02-003 §16.1"
    );
    // §21.2 是九维、§16.1 是八维：两套口径不同源，不得被合并成一组常量。
    assert_ne!(
        ProfileQualityDimension::SPEC_TAGS.len(),
        QualityDimension::SPEC_TAGS.len(),
        "JPA-02-003 §16.1 与 JPA-02-012 §21.2 若基数相同需复核是否被误合并"
    );
}

// --------------------------------------------------------------------------------------
// JPA-02-011 §15.2 / §15.3 —— 关联类型与关系表
// --------------------------------------------------------------------------------------

#[test]
fn correlation_type_matches_jpa_02_011_s15_2() {
    locked!(
        "CorrelationType",
        CorrelationType::Unknown,
        &CorrelationType::ALL,
        &CorrelationType::SPEC_TAGS,
        [
            "TEMPORAL_OVERLAP",
            "TEMPORAL_PRECEDENCE",
            "TEMPORAL_COINCIDENCE",
            "TIME_SERIES_CORRELATION",
            "SEQUENCE_ASSOCIATION",
            "WINDOW_ASSOCIATION"
        ],
        "JPA-02-011 §15.2"
    );
    // §15.2 的六类全部是 Temporal Correlation 的子类，一律适用 §15.4 四禁。
    // 这里同时钉住两件事：裸 `TEMPORAL` 不存在（避免新增一个看起来像因果的类型），
    // 以及六类全部落入 `is_temporal_correlation()` —— 漏一类就是给因果升级开一条缝。
    assert!(
        !CorrelationType::SPEC_TAGS.contains(&"TEMPORAL"),
        "§15.2 没有裸 TEMPORAL 类型，只有 TEMPORAL_OVERLAP 等六类"
    );
    for value in CorrelationType::ALL {
        if value == CorrelationType::Unknown {
            assert!(
                !value.is_temporal_correlation(),
                "兜底变体不应属于任何关联类型"
            );
            continue;
        }
        assert!(
            value.is_temporal_correlation(),
            "{value:?} 属 §15.2 列举但未过 is_temporal_correlation()，会绕过 §15.4/§15.5 闸门"
        );
    }
}

#[test]
fn correlation_infrastructure_cardinality() {
    // 判定方法 8 类 + 兜底（§15.3 `correlation_method`；无规范标签表，锁数量）
    counted!(
        "CorrelationMethod",
        &CorrelationMethod::ALL,
        9,
        "JPA-02-011 §15.3"
    );
    counted!(
        "CorrelationClass",
        &CorrelationClass::ALL,
        5,
        "JPA-02-011 §15"
    );
}

#[test]
fn identity_relation_table_matches_jpa_02_002_s18_1() {
    // §18.1 逐行对齐：十三条关系
    assert_eq!(
        IDENTITY_RELATIONS.len(),
        13,
        "JPA-02-002 §18.1 列举十三条关系，增删必须同步规范文档"
    );

    // 两端能同时映射进 §24.1 的关系（可直接参与可达性推导）
    let typed = IDENTITY_RELATIONS.iter().filter(|r| r.is_typed()).count();
    // 值域落在 §24.1 之外的关系（只能按规范原文名检索）
    let range_unmapped = unmapped_range_relations();
    // 定义域落在 §24.1 之外的关系：DeploymentUnit×1 + RuntimeEnvironment×2
    let domain_unmapped = IDENTITY_RELATIONS
        .iter()
        .filter(|r| r.domain.is_none())
        .count();
    // 两端都不在 §24.1 内：RuntimeEnvironment → JDKDistribution / JVMImplementation
    let both_unmapped = IDENTITY_RELATIONS
        .iter()
        .filter(|r| r.domain.is_none() && r.range.is_none())
        .count();

    assert_eq!(typed, 5, "§18.1 中两端都可类型化的关系为 5 条");
    assert_eq!(
        range_unmapped, UNMAPPED_RANGE_RELATIONS_EXPECTED,
        "§18.1 中值域落在 §24.1 之外的关系条数变了（登记偏差需同步更新）"
    );
    assert_eq!(
        domain_unmapped, 3,
        "§18.1 中定义域落在 §24.1 之外的关系为 3 条"
    );
    assert_eq!(both_unmapped, 2, "两端都不在 §24.1 内的关系为 2 条");
    // 容斥原理：完整覆盖每一行，不允许出现「既没被计入 typed 也没被计入偏差」的漏网行
    assert_eq!(
        typed + range_unmapped + domain_unmapped - both_unmapped,
        IDENTITY_RELATIONS.len(),
        "关系表的偏差计数不闭合，存在未被登记的映射缺失"
    );
    // 偏差行的存在本身已登记（模块头），但每一行必须保留原文名以便检索
    for relation in &IDENTITY_RELATIONS {
        assert!(
            !relation.domain_name.is_empty() && !relation.range_name.is_empty(),
            "关系 {} 缺少 §18.1 原文名，映射不到就彻底无法检索",
            relation.name
        );
    }
    // 关系名不得重复：重复会让同一对实体出现两种检索入口
    let mut names: Vec<&str> = IDENTITY_RELATIONS.iter().map(|r| r.name).collect();
    let before = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), before, "§18.1 关系名出现重复");
}

// --------------------------------------------------------------------------------------
// JPA-02-012 §8.8 —— 统一事件类别
// --------------------------------------------------------------------------------------

#[test]
fn event_category_matches_jpa_02_012_s8_8() {
    locked!(
        "EventCategory",
        EventCategory::Unknown,
        &EventCategory::ALL,
        &EventCategory::SPEC_TAGS,
        [
            "JVM_EVENT",
            "GC_EVENT",
            "CLASS_LOADING_EVENT",
            "JIT_EVENT",
            "SAFEPOINT_EVENT",
            "THREAD_EVENT",
            "LOCK_EVENT",
            "APPLICATION_EVENT",
            "TRACE_EVENT",
            "CUSTOM_EVENT"
        ],
        "JPA-02-012 §8.8"
    );
}

// --------------------------------------------------------------------------------------
// JPA-02-003 —— Profile / 采样 / 权重语义
// --------------------------------------------------------------------------------------

#[test]
fn profile_type_matches_jpa_02_003_s5() {
    locked!(
        "ProfileType",
        ProfileType::Unknown,
        &ProfileType::ALL,
        &ProfileType::SPEC_TAGS,
        [
            "CPU_SAMPLING",
            "WALL_CLOCK_SAMPLING",
            "ALLOCATION_SAMPLING",
            "LOCK_CONTENTION_SAMPLING",
            "OFF_CPU_PROFILING",
            "NATIVE_PROFILING",
            "MIXED_PROFILING"
        ],
        "JPA-02-003 §5.4"
    );
    // 权重语义（§6.3 六项）：明确不含「调用次数」——那是 instrument 计数，不是采样权重。
    locked!(
        "WeightSemantics",
        WeightSemantics::Unknown,
        &WeightSemantics::ALL,
        &WeightSemantics::SPEC_TAGS,
        [
            "SAMPLE_COUNT",
            "CPU_TIME_ESTIMATE",
            "WALL_TIME_ESTIMATE",
            "ALLOCATION_BYTES_ESTIMATE",
            "CONTENTION_TIME_ESTIMATE",
            "EVENT_COUNT"
        ],
        "JPA-02-003 §6.3"
    );
    assert!(
        !WeightSemantics::SPEC_TAGS.contains(&"INVOCATION_COUNT"),
        "§6.3 六语义不含调用次数；加入它会把 instrument 计数伪装成采样权重"
    );
    // 样本类型（§5.5 六类）
    locked!(
        "SampleType",
        SampleType::Unknown,
        &SampleType::ALL,
        &SampleType::SPEC_TAGS,
        [
            "CPU_SAMPLE",
            "WALL_CLOCK_SAMPLE",
            "ALLOCATION_SAMPLE",
            "LOCK_CONTENTION_SAMPLE",
            "OFF_CPU_SAMPLE",
            "CUSTOM_SAMPLE"
        ],
        "JPA-02-003 §5.5"
    );
    // 会话状态（§12 九项）
    locked!(
        "SessionStatus",
        SessionStatus::Unknown,
        &SessionStatus::ALL,
        &SessionStatus::SPEC_TAGS,
        [
            "CREATED",
            "AUTHORIZED",
            "RUNNING",
            "STOPPING",
            "COMPLETED",
            "PARTIAL",
            "FAILED",
            "CANCELLED",
            "TIMEOUT"
        ],
        "JPA-02-003 §12"
    );
}

#[test]
fn profile_supporting_enumerations_are_frozen() {
    counted!("CollectionMode", &CollectionMode::ALL, 7, "JPA-02-003 §7");
    counted!(
        "DataStatus",
        &DataStatus::ALL,
        4,
        "本层自定义（规范未列举，见模块头偏差登记）"
    );
    counted!("WeightUnit", &WeightUnit::ALL, 6, "JPA-02-003 §6.2");
    counted!("IntervalKind", &IntervalKind::ALL, 6, "JPA-02-003 §10");
    counted!(
        "ThreadAttribution",
        &ThreadAttribution::ALL,
        4,
        "JPA-02-003 §8"
    );
    counted!(
        "FrameOrigin",
        &FrameOrigin::ALL,
        4,
        "JPA-02-003 §5.4 注意 6"
    );
    counted!("FrameProvenance", &FrameProvenance::ALL, 4, "JPA-02-003 §9");
    counted!(
        "SymbolizationStatus",
        &SymbolizationStatus::ALL,
        5,
        "JPA-02-003 §9.2"
    );
    counted!("ProfileMetric", &ProfileMetric::ALL, 10, "JPA-02-003 §14");
    // 这两个的 Unknown 是规范取值本身，不能用 locked!
    check_count("FrameType", &FrameType::ALL, 6, "JPA-02-003 §9.1");
    check_count("StackStatus", &StackStatus::ALL, 6, "JPA-02-003 §9.3");
    // §12 差分契约的四个枚举都没有 #[serde(other)] 兜底：它们是判定结果而不是
    // 外部来源的取值，出现未知标签必须报错而不是静默降级成某一档。
    // JPA-02-003 §12.3 原文列举 11 轴，P5 按加性原则扩到 12（新增 HeapDumpFormat，
    // 供堆快照差分复用同一 verdict 口径），SPEC_LEN 仍为 11。
    counted!(
        "ComparisonDimension",
        &ComparisonDimension::ALL,
        12,
        "JPA-02-003 §12.3 十一轴 + P5 加性一轴"
    );
    counted!(
        "ComparabilityVerdict",
        &ComparabilityVerdict::ALL,
        4,
        "JPA-02-003 §12.3"
    );
    counted!(
        "NormalizationStrategy",
        &NormalizationStrategy::ALL,
        5,
        "JPA-02-003 §12.4"
    );
    counted!(
        "DifferenceDirection",
        &DifferenceDirection::ALL,
        4,
        "JPA-02-003 §12.2 difference_value 的方向分解"
    );
    // 四态的大写常量名是报告要逐字引用的（§12.3 给的就是大写形态），
    // 改名会让 P4 火焰图差分与 P5 内存差分的口径同时失真。
    for verdict in ComparabilityVerdict::ALL {
        let tag = format!("\"{}\"", verdict.tag());
        let parsed: ComparabilityVerdict = serde_json::from_str(&tag)
            .unwrap_or_else(|e| panic!("§12.3 四态常量 {} 不可反序列化: {e}", verdict.tag()));
        assert_eq!(parsed, verdict, "{tag} 往返后改变了判定档位");
    }
    for axis in ComparisonDimension::ALL {
        let json = serde_json::to_string(&axis).expect("差异轴可序列化");
        let back: ComparisonDimension = serde_json::from_str(&json).expect("差异轴可读回");
        assert_eq!(back, axis, "{axis:?} 的持久化标签往返失败");
    }
}

// --------------------------------------------------------------------------------------
// JPA-02-010 —— 发现 / 证据
// --------------------------------------------------------------------------------------

#[test]
fn finding_enumerations_match_jpa_02_010() {
    locked!(
        "FindingType",
        FindingType::Unknown,
        &FindingType::ALL,
        &FindingType::SPEC_TAGS,
        [
            "ANOMALY",
            "DEGRADATION",
            "BOTTLENECK",
            "RESOURCE_PRESSURE",
            "CONTENTION",
            "REGRESSION",
            "CONFIGURATION_RISK",
            "OPERATIONAL_RISK",
            "INFORMATIONAL"
        ],
        "JPA-02-010 §5.2"
    );
    locked!(
        "EvidenceType",
        EvidenceType::Unknown,
        &EvidenceType::ALL,
        &EvidenceType::SPEC_TAGS,
        [
            "METRIC_EVIDENCE",
            "EVENT_EVIDENCE",
            "PROFILE_EVIDENCE",
            "TRACE_EVIDENCE",
            "THREAD_EVIDENCE",
            "LOCK_EVIDENCE",
            "HEAP_EVIDENCE",
            "GC_EVIDENCE",
            "JVM_INTERNAL_EVIDENCE",
            "CONFIGURATION_EVIDENCE",
            "LOG_EVIDENCE",
            "EXPERIMENTAL_EVIDENCE",
            "EXTERNAL_CONTEXT_EVIDENCE"
        ],
        "JPA-02-010 §8.2"
    );
    counted!("FindingStatus", &FindingStatus::ALL, 7, "JPA-02-010 §18.3");
    counted!(
        "EvidencePolarity",
        &EvidencePolarity::ALL,
        5,
        "JPA-02-010 §8.4"
    );
    counted!(
        "InconclusiveReason",
        &InconclusiveReason::ALL,
        6,
        "JPA-02-010 §19.6"
    );
    // §5.1 的 data_status / category 规范未列举取值 → 本层自定义 11 域，此处锁定以免漂移
    counted!(
        "FindingDomain",
        &FindingDomain::ALL,
        11,
        "本层自定义（规范未列举，见模块头偏差登记）"
    );
    assert_eq!(EvidenceLocator::KINDS.len(), 8, "§8.5 列举八种证据定位");
    assert_unique(&EvidenceLocator::KINDS, "EvidenceLocator::KINDS");
}

// --------------------------------------------------------------------------------------
// JPA-02-008 —— Trace / Span
// --------------------------------------------------------------------------------------

#[test]
fn trace_enumerations_are_frozen() {
    locked!(
        "SamplingStrategy",
        SamplingStrategy::Unknown,
        &SamplingStrategy::ALL,
        &SamplingStrategy::SPEC_TAGS,
        [
            "ALWAYS_ON",
            "ALWAYS_OFF",
            "TRACE_ID_RATIO",
            "PARENT_BASED",
            "RATE_LIMITING",
            "TAIL_BASED",
            "CUSTOM"
        ],
        "JPA-02-008 §11"
    );
    counted!(
        "TraceCompleteness",
        &TraceCompleteness::ALL,
        6,
        "JPA-02-008 §6"
    );
    counted!("TraceLifecycle", &TraceLifecycle::ALL, 5, "JPA-02-008 §6.3");
    counted!(
        "SamplingDecision",
        &SamplingDecision::ALL,
        4,
        "JPA-02-008 §11.2"
    );
    counted!(
        "SpanKind",
        &SpanKind::ALL,
        6,
        "JPA-02-008 §5（OTel 五类 + 未记录）"
    );
    counted!(
        "SpanStatus",
        &SpanStatus::ALL,
        3,
        "JPA-02-008 §7（OTel 恰好三类，无兜底）"
    );
    counted!("SpanLifecycle", &SpanLifecycle::ALL, 5, "JPA-02-008 §7.2");
    counted!("ParentState", &ParentState::ALL, 4, "JPA-02-008 §8");
    counted!("RootWitness", &RootWitness::ALL, 3, "JPA-02-008 §8.3");
    counted!(
        "RelationshipType",
        &RelationshipType::ALL,
        5,
        "JPA-02-008 §9"
    );
    counted!("ContextKind", &ContextKind::ALL, 5, "JPA-02-008 §10");
    counted!(
        "PropagationCarrier",
        &PropagationCarrier::ALL,
        7,
        "JPA-02-008 §10.2"
    );
}

#[test]
fn baggage_sensitive_key_list_is_locked() {
    // JPA-02-008 §7.6 的敏感键与 JPA-07-004 的 JVM 诊断禁键是两个不相交集合，
    // 因此本层自带一份；这里逐字锁定，防止「顺手删一个」导致脱敏漏口。
    assert_eq!(Baggage::SENSITIVE_KEYS.len(), 10, "§7.6 敏感键清单基数变化");
    assert_unique(&Baggage::SENSITIVE_KEYS, "Baggage::SENSITIVE_KEYS");
    for key in [
        "password",
        "passwd",
        "secret",
        "token",
        "credential",
        "authorization",
        "cookie",
        "apikey",
        "accesstoken",
        "pii",
    ] {
        assert!(
            Baggage::SENSITIVE_KEYS.contains(&key),
            "敏感键 {key} 被移出清单"
        );
        assert!(
            Baggage::key_is_sensitive(key),
            "敏感键 {key} 在清单内但判定函数不放行（归一化口径漂移）"
        );
    }
    // 归一化必须覆盖大小写与分隔符变体，否则 `X-Api-Key` 会绕过脱敏
    for variant in ["Password", "API_KEY", "Access-Token", "Cookie"] {
        assert!(
            Baggage::key_is_sensitive(variant),
            "{variant} 未被归一化识别为敏感键"
        );
    }
}

// --------------------------------------------------------------------------------------
// JPA-02-002 / 02-006 / 02-007 / 02-011 —— 身份、线程、类型、时间
// --------------------------------------------------------------------------------------

#[test]
fn identity_and_environment_enumerations_are_frozen() {
    counted!(
        "ApplicationType",
        &ApplicationType::ALL,
        10,
        "JPA-02-002 §6"
    );
    counted!("LifecycleStatus", &LifecycleStatus::ALL, 6, "JPA-02-002 §7");
    counted!("DeploymentType", &DeploymentType::ALL, 7, "JPA-02-002 §8");
    counted!("JvmStatus", &JvmStatus::ALL, 7, "JPA-02-002 §10");
    counted!(
        "LifecycleEventType",
        &LifecycleEventType::ALL,
        9,
        "JPA-02-002 §11"
    );
    counted!("ProcessState", &ProcessState::ALL, 7, "JPA-02-002 §14");
    counted!("OsFamily", &OsFamily::ALL, 6, "JPA-02-002 §16");
    counted!(
        "JvmImplementationKind",
        &JvmImplementationKind::ALL,
        6,
        "JPA-02-002 §17"
    );
    counted!(
        "ConfigurationCategory",
        &ConfigurationCategory::ALL,
        11,
        "JPA-02-002 §19"
    );
    counted!("SnapshotType", &SnapshotType::ALL, 7, "JPA-02-002 §21");
    counted!(
        "IdentitySourceKind",
        &IdentitySourceKind::ALL,
        8,
        "JPA-02-002 §22"
    );
}

#[test]
fn thread_class_method_enumerations_are_frozen() {
    counted!("ThreadType", &ThreadType::ALL, 5, "JPA-02-006 §5");
    counted!(
        "JavaThreadState",
        &JavaThreadState::ALL,
        7,
        "JPA-02-006 §6（JVM 七态）"
    );
    counted!(
        "ThreadLifecycleStage",
        &ThreadLifecycleStage::ALL,
        8,
        "JPA-02-006 §7"
    );
    counted!(
        "ThreadLifecycleEventType",
        &ThreadLifecycleEventType::ALL,
        7,
        "JPA-02-006 §7.2"
    );
    counted!("PinningReason", &PinningReason::ALL, 4, "JPA-02-006 §9");
    counted!(
        "StackCompleteness",
        &StackCompleteness::ALL,
        5,
        "JPA-02-006 §10"
    );
    counted!(
        "StackSourceKind",
        &StackSourceKind::ALL,
        5,
        "JPA-02-006 §10.2"
    );
    counted!("ClassLoaderType", &ClassLoaderType::ALL, 6, "JPA-02-007 §6");
    counted!("ClassKind", &ClassKind::ALL, 9, "JPA-02-007 §7");
    counted!(
        "ClassRelationKind",
        &ClassRelationKind::ALL,
        6,
        "JPA-02-007 §9"
    );
    counted!("MethodKind", &MethodKind::ALL, 8, "JPA-02-007 §12");
    counted!("SignatureForm", &SignatureForm::ALL, 5, "JPA-02-007 §13");
}

#[test]
fn temporal_enumerations_are_frozen() {
    counted!("ClockType", &ClockType::ALL, 8, "JPA-02-011 §5.2");
    counted!("ClockDomainType", &ClockDomainType::ALL, 8, "JPA-02-011 §6");
    counted!(
        "UncertaintySource",
        &UncertaintySource::ALL,
        7,
        "JPA-02-011 §7.3"
    );
    counted!("TimeOriginKind", &TimeOriginKind::ALL, 6, "JPA-02-011 §9");
    counted!(
        "TemporalRelationType",
        &TemporalRelationType::ALL,
        10,
        "JPA-02-011 §12（Allen 十三关系归并）"
    );
}

// --------------------------------------------------------------------------------------
// 跨层共享：kernel 基数 + Capability（ADR-003）
// --------------------------------------------------------------------------------------

#[test]
fn kernel_shared_cardinality_is_visible_from_domain() {
    // 这几个常量被 domain 直接复用（类型别名），domain 侧无法再加值，
    // 但基数一旦在 kernel 变动，domain 的所有「§x 六/七/八类」注释同时失真，故在此钉住。
    counted!("TimeScale", &TimeScale::ALL, 8, "JPA-02-011 §6.2");
    counted!("RawUnit", &RawUnit::ALL, 7, "JPA-02-011 §5.1");
    counted!("Severity", &Severity::ALL, 6, "JPA-02-010 §19.1 六级严重度");
    counted!(
        "QualityState",
        &QualityState::ALL,
        7,
        "ADR-003 七态（同时是 CapabilityState）"
    );
    counted!(
        "ProvenanceOrigin",
        &ProvenanceOrigin::ALL,
        7,
        "JPA-02-010 §8.6"
    );
    counted!("SourceKind", &SourceKind::ALL, 12, "JPA-07-004 §5");
    counted!("ErrorKind", &ErrorKind::ALL, 11, "JPA-07-001 §12");
    counted!("ExitCode", &ExitCode::ALL, 19, "JPA-06-002 §9");

    // ConfidenceLevel 无 ALL 常量，按 JPA-02-010 §19.2 五档逐项列出
    let levels = [
        ConfidenceLevel::VeryLow,
        ConfidenceLevel::Low,
        ConfidenceLevel::Medium,
        ConfidenceLevel::High,
        ConfidenceLevel::VeryHigh,
    ];
    check_count("ConfidenceLevel", &levels, 5, "JPA-02-010 §19.2");
    assert_eq!(
        ConfidenceLevel::VeryHigh.lower_bound(),
        0.90,
        "§19.2 极高阈值 0.90 是 §21.5「Confidence ≠ Quality」的锚点"
    );

    // 七态排序即「可信度由弱到强」，domain 的质量落点判定依赖这个顺序
    assert!(QualityState::Unknown < QualityState::Observed);
    assert!(QualityState::Observed < QualityState::Verified);
}

#[test]
fn capability_inventory_matches_adr_003_and_poc_02() {
    counted!("CapabilityKind", &CapabilityKind::ALL, 16, "ADR-003 D4");
    check_count(
        "UnavailableReason",
        &UnavailableReason::REASONS,
        6,
        "ADR-003 D4",
    );
    // POC-02 实测探过的能力必须仍是 9 项：少于 9 说明 PoC 结论覆盖面被悄悄缩小
    assert_eq!(
        CapabilityKind::POC02_PROBED.len(),
        9,
        "POC-02 探测覆盖的九项能力基数变化，需同步更新 PoC 结论"
    );
    for probed in CapabilityKind::POC02_PROBED {
        assert!(
            CapabilityKind::ALL.contains(&probed),
            "POC-02 探测项 {probed:?} 不在 CapabilityKind 全集内"
        );
    }
    assert!(
        CapabilityKind::POC02_PROBED.len() < CapabilityKind::ALL.len(),
        "POC-02 若已覆盖全部能力，则 §7 的「未验证能力」表述失真"
    );
}

#[test]
fn capability_probe_source_is_a_closed_vocabulary_with_one_non_channel() {
    // WP-P7-002 的 `probe_source` 列词表（ADR-008 同族纪律：基数、默认值、serde 臂）。
    counted!(
        "CapabilityProbeSource",
        &CapabilityProbeSource::ALL,
        5,
        "JPA-09-004 §16.4 逐臂探测"
    );
    let labels: Vec<&str> = CapabilityProbeSource::ALL
        .iter()
        .map(|source| source.label())
        .collect();
    let mut unique = labels.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        labels.len(),
        unique.len(),
        "通道标签重复会让 §16.4 的列头互相覆盖"
    );
    assert_eq!(
        CapabilityProbeSource::ALL
            .iter()
            .filter(|s| !s.is_probe())
            .count(),
        1,
        "「没走任何一路」只能有一个值，多一个就有两种同形的缺省"
    );
    assert_eq!(
        CapabilityProbeSource::default(),
        CapabilityProbeSource::NotProbed,
        "漏标的默认值必须是「未探测」，否则新增探针会静默写成已探测结论"
    );
    // `serde(other)` 臂：未知标签落默认值而不是报错（历史工作区的档案行必须仍可读）。
    let back: CapabilityProbeSource =
        serde_json::from_str("\"SOME_FUTURE_CHANNEL\"").expect("未知通道必须可读而不是失败");
    assert_eq!(back, CapabilityProbeSource::NotProbed);
    assert_eq!(
        serde_json::to_string(&CapabilityProbeSource::ExternalCommand).expect("序列化"),
        "\"EXTERNAL_COMMAND\"",
        "落库文本是 SCREAMING_SNAKE，与 `capability_profile.probe_source` 列同形"
    );
}

// --------------------------------------------------------------------------------------
// 基数之间的一致性（防止「各自对但互相矛盾」）
// --------------------------------------------------------------------------------------

#[test]
fn cross_enum_consistency_invariants() {
    // 1) 所有「带兜底」的枚举必须把 Unknown 放在第一位之外的位置无关，但必须唯一
    let unknowns_in_entity = EntityType::ALL
        .iter()
        .filter(|value| **value == EntityType::Unknown)
        .count();
    assert_eq!(unknowns_in_entity, 1, "EntityType 必须恰有一个兜底变体");
    let unknowns_in_event = EventCategory::ALL
        .iter()
        .filter(|value| **value == EventCategory::Unknown)
        .count();
    assert_eq!(unknowns_in_event, 1, "EventCategory 必须恰有一个兜底变体");

    // 2) §24.1 的实体类型必须覆盖 §8.8 事件类别里出现的可引用对象：
    //    关系的两端取自 §24.1，事件的主题也一样，缺一个就出现「事件指向不存在的实体类型」。
    for required in [
        EntityType::JvmInstance,
        EntityType::Thread,
        EntityType::Class,
        EntityType::Method,
        EntityType::Profile,
        EntityType::Trace,
        EntityType::Span,
        EntityType::Event,
        EntityType::Metric,
    ] {
        assert!(
            EntityType::ALL.contains(&required),
            "{required:?} 被事件与关系共同引用，不得从 §24.1 移除"
        );
    }

    // 3) 质量维度与问题是一对多：维度数必须小于问题数，否则维度形同虚设
    assert!(
        QualityDimension::SPEC_TAGS.len() < QualityIssue::SPEC_TAGS.len(),
        "§21.2 九维与 §21.3 十一类必须保持可区分的两级结构"
    );

    // 4) 关联方法数必须 ≥ 关联类型数：一个类型可有多种判定依据（§15.3 correlation_method）
    let methods_excluding_fallback = CorrelationMethod::ALL.len() - 1;
    assert!(
        methods_excluding_fallback >= CorrelationType::SPEC_TAGS.len(),
        "每种关联类型至少要有一种判定方法可落"
    );
}

// --------------------------------------------------------------------------------------
// JPA-02-004 / JPA-04-004 / JPA-04-005 —— 内存本体（P5 WP-P5-001~005）
// --------------------------------------------------------------------------------------

/// 内存本体的枚举取值表。这些标签会被 `storage` 写进列式 `ENUM` 校验与
/// 取值域，也会被报告逐字引用，因此这里按**规范正文/表格给出的字面标签**
/// 逐个钉住；凡规范把 `UNKNOWN` 列为取值之一的用 [`check_listed`]，
/// 凡本层自行补兜底的用 [`check_locked`]，无兜底的策略/判定枚举用 [`check_strict`]。
#[test]
fn memory_ontology_enum_labels_are_locked() {
    // JPA-02-004 §17.2 直接给出了九个变体名（含 Unknown），逐字对齐。
    check_listed(
        "MemorySpaceType",
        &MemorySpaceType::ALL,
        &[
            "HEAP",
            "METASPACE",
            "COMPRESSED_CLASS_SPACE",
            "CODE_CACHE",
            "THREAD_STACK",
            "DIRECT_MEMORY",
            "NATIVE_MEMORY",
            "OTHER",
            "UNKNOWN",
        ],
        MemorySpaceType::Unknown,
        9,
        "JPA-02-004 §17.2",
    );
    // §5.2 正文九类（含 UNKNOWN）；§17 的枚举草案漏了 STRING，按正文为准。
    check_listed(
        "ObjectKind",
        &ObjectKind::ALL,
        &[
            "INSTANCE",
            "ARRAY",
            "CLASS_OBJECT",
            "CLASS_LOADER_OBJECT",
            "STRING",
            "REFERENCE_OBJECT",
            "LAMBDA_OBJECT",
            "PROXY_OBJECT",
            "UNKNOWN",
        ],
        ObjectKind::Unknown,
        9,
        "JPA-02-004 §5.2",
    );
    // JPA-04-004 §4.2 七类（含 UNKNOWN）。
    check_listed(
        "GraphObjectKind",
        &GraphObjectKind::ALL,
        &[
            "INSTANCE",
            "OBJECT_ARRAY",
            "PRIMITIVE_ARRAY",
            "STRING",
            "CLASS_OBJECT",
            "CLASS_LOADER_OBJECT",
            "UNKNOWN",
        ],
        GraphObjectKind::Unknown,
        7,
        "JPA-04-004 §4.2",
    );
    // JPA-04-004 §4.4 三值（含 UNKNOWN）。
    check_listed(
        "FieldKind",
        &FieldKind::ALL,
        &["PRIMITIVE", "OBJECT_REFERENCE", "UNKNOWN"],
        FieldKind::Unknown,
        3,
        "JPA-04-004 §4.4",
    );
    // §7.2 表格第七行写的是 UNKNOWN_REFERENCE，不是 UNKNOWN —— 标签逐字沿用，
    // 兜底变体名因此也叫 UnknownReference（与 JPA-04-004 §5.1 同形）。
    check_listed(
        "ReferenceKind",
        &ReferenceKind::ALL,
        &[
            "INSTANCE_FIELD",
            "STATIC_FIELD",
            "ARRAY_ELEMENT",
            "CLASS_LOADER_REFERENCE",
            "JVM_INTERNAL_REFERENCE",
            "SYNTHETIC_REFERENCE",
            "UNKNOWN_REFERENCE",
        ],
        ReferenceKind::UnknownReference,
        7,
        "JPA-02-004 §7.2",
    );
    // §7.3 六值（INTERNAL）⊕ JPA-04-004 §5.2 六值（CONDITIONAL）= 七值：
    // 两个概念语义不同，不得择一覆盖（见 memory.rs 的冲突表）。
    check_listed(
        "ReferenceStrength",
        &ReferenceStrength::ALL,
        &[
            "STRONG",
            "SOFT",
            "WEAK",
            "PHANTOM",
            "INTERNAL",
            "CONDITIONAL",
            "UNKNOWN",
        ],
        ReferenceStrength::Unknown,
        7,
        "JPA-02-004 §7.3 ∪ JPA-04-004 §5.2",
    );
    // JPA-04-004 §5.1 十三类（含 UNKNOWN_REFERENCE），强度写进类型名的图口径词汇表。
    check_listed(
        "GraphReferenceType",
        &GraphReferenceType::ALL,
        &[
            "INSTANCE_FIELD",
            "STATIC_FIELD",
            "OBJECT_ARRAY_ELEMENT",
            "CLASS_REFERENCE",
            "CLASS_LOADER_REFERENCE",
            "JNI_GLOBAL",
            "JNI_LOCAL",
            "THREAD_REFERENCE",
            "WEAK_REFERENCE",
            "SOFT_REFERENCE",
            "PHANTOM_REFERENCE",
            "FINALIZER_REFERENCE",
            "UNKNOWN_REFERENCE",
        ],
        GraphReferenceType::UnknownReference,
        13,
        "JPA-04-004 §5.1",
    );
    // JPA-02-004 §8.1 九类（*_ROOT）⊕ JPA-04-004 §6.1 十二类 = 十五值，
    // 重合概念取 04-004 的短标签，不重合的两侧都留（并集算式见 memory.rs 注释）。
    check_listed(
        "GcRootKind",
        &GcRootKind::ALL,
        &[
            "JNI_GLOBAL",
            "JNI_LOCAL",
            "JAVA_FRAME",
            "NATIVE_STACK",
            "THREAD_OBJECT",
            "THREAD_STACK_ROOT",
            "STATIC_FIELD",
            "SYSTEM_CLASS",
            "MONITOR_USED",
            "INTERNED_STRING",
            "FINALIZING",
            "REFERENCE_CLEANUP",
            "VM_INTERNAL",
            "OTHER",
            "UNKNOWN",
        ],
        GcRootKind::Unknown,
        15,
        "JPA-02-004 §8.1 ∪ JPA-04-004 §6.1",
    );
    // §8.3 四态（UNKNOWN 是规范取值）。
    check_listed(
        "Reachability",
        &Reachability::ALL,
        &["REACHABLE", "UNREACHABLE", "PARTIALLY_OBSERVED", "UNKNOWN"],
        Reachability::Unknown,
        4,
        "JPA-02-004 §8.3",
    );
    // §10.2 三态（UNKNOWN 是规范取值）。
    check_listed(
        "SnapshotSemantics",
        &SnapshotSemantics::ALL,
        &["POINT_IN_TIME", "CAPTURE_WINDOW", "UNKNOWN"],
        SnapshotSemantics::Unknown,
        3,
        "JPA-02-004 §10.2",
    );
    // §10.4 四档含 UNKNOWN；NOT_SAME 是本层补确实否定（并进 UNKNOWN 会让
    // 「快照内唯一」失去表达力），所以这里用等长清单而不是「规范+兜底」关系。
    check_listed(
        "SnapshotMatch",
        &SnapshotMatch::ALL,
        &[
            "EXACT",
            "HIGH_CONFIDENCE",
            "PROBABLE",
            "NOT_SAME",
            "UNKNOWN",
        ],
        SnapshotMatch::Unknown,
        5,
        "JPA-02-004 §10.4 + 本层 NOT_SAME",
    );
    // 以下枚举的兜底不在规范列举内：规范只给正向取值。
    check_locked(
        "ClassEntityKind",
        &ClassEntityKind::ALL,
        &[
            "CLASS_OBJECT",
            "CLASS_DEFINITION",
            "CLASS_METADATA",
            "CLASS_LOADER",
        ],
        ClassEntityKind::Unknown,
        5,
        4,
        "JPA-02-004 §5.4",
    );
    check_locked(
        "MemoryRegionKind",
        &MemoryRegionKind::ALL,
        &["EDEN", "SURVIVOR", "OLD", "TENURED", "REGION", "OTHER"],
        MemoryRegionKind::Unknown,
        7,
        6,
        "JPA-02-004 §4.2",
    );
    check_locked(
        "HeapOrganization",
        &HeapOrganization::ALL,
        &["GENERATIONAL", "REGION_BASED", "FLAT"],
        HeapOrganization::Unknown,
        4,
        3,
        "JPA-02-004 §4.2",
    );
    check_locked(
        "ArrayShape",
        &ArrayShape::ALL,
        &["OBJECT", "PRIMITIVE"],
        ArrayShape::Unknown,
        3,
        2,
        "JPA-02-004 §5.3",
    );
    // 八个基本类型是语言级事实（JVMS），Unknown 只在元素类型不可读时落。
    check_locked(
        "PrimitiveElementType",
        &PrimitiveElementType::ALL,
        &[
            "BOOLEAN", "CHAR", "FLOAT", "DOUBLE", "BYTE", "SHORT", "INT", "LONG",
        ],
        PrimitiveElementType::Unknown,
        9,
        8,
        "JPA-02-004 §5.3",
    );
    check_locked(
        "IdentitySource",
        &IdentitySource::ALL,
        &[
            "PARSER_ASSIGNED",
            "DUMP_OBJECT_ID",
            "INJECTED_TAG",
            "ALLOCATION_TRACKING",
        ],
        IdentitySource::Unknown,
        5,
        4,
        "JPA-02-004 §5.1/§5.5",
    );
    check_locked(
        "ObjectCompleteness",
        &ObjectCompleteness::ALL,
        &["COMPLETE", "PARTIAL", "TRUNCATED"],
        ObjectCompleteness::Unknown,
        4,
        3,
        "JPA-02-004 §5.1/§19.2",
    );
    check_locked(
        "EdgeOrigin",
        &EdgeOrigin::ALL,
        &["OBSERVED", "DERIVED", "SYNTHETIC"],
        EdgeOrigin::Unknown,
        4,
        3,
        "JPA-02-004 §7.6",
    );
    check_locked(
        "SizeMetric",
        &SizeMetric::ALL,
        &[
            "SHALLOW_SIZE",
            "RETAINED_SIZE",
            "OBJECT_GRAPH_SIZE",
            "HEAP_USED",
            "ALLOCATION_BYTES",
            "RETAINED_SET_COUNT",
        ],
        SizeMetric::Unknown,
        7,
        6,
        "JPA-02-004 §9.8",
    );
    check_locked(
        "AccountingChoice",
        &AccountingChoice::ALL,
        &["YES", "NO"],
        AccountingChoice::Unknown,
        3,
        2,
        "JPA-02-004 §9.5",
    );
    check_locked(
        "HeapDumpFormat",
        &HeapDumpFormat::ALL,
        &["HPROF", "OTHER"],
        HeapDumpFormat::Unknown,
        3,
        2,
        "JPA-02-004 §10.1 + JPA-03-007 §3",
    );
    // 无 `#[serde(other)]`：策略选择与判定结果必须报错而不是静默降级。
    check_strict(
        "ReachabilityPolicy",
        &ReachabilityPolicy::ALL,
        &[
            "STRONG_ONLY",
            "STRONG_SOFT",
            "STRONG_WEAK",
            "ALL_REFERENCES",
            "CUSTOM",
        ],
        5,
        "JPA-04-004 §5.3",
    );
    check_strict(
        "EdgeInclusion",
        &EdgeInclusion::ALL,
        &["INCLUDED", "EXCLUDED", "REQUIRES_EXPLICIT_RULE"],
        3,
        "JPA-04-004 §5.3/§5.4",
    );
    check_strict(
        "GraphBuildStatus",
        &GraphBuildStatus::ALL,
        &[
            "CREATED",
            "PARSING",
            "BUILDING",
            "INDEXING",
            "VALIDATING",
            "READY",
            "PARTIAL",
            "FAILED",
            "CANCELLED",
        ],
        9,
        "JPA-04-004 §4.1",
    );
    // 七项质量问题逐字对应 04-004 §6.3；NONE 是「无已知问题」、UNKNOWN 是「未能
    // 归类」——两者不能合写，否则未知标签会把缺陷洗成「没问题」。
    check_listed(
        "GcRootDataQuality",
        &GcRootDataQuality::ALL,
        &[
            "RECORD_MISSING",
            "TARGET_OBJECT_MISSING",
            "KIND_UNKNOWN",
            "THREAD_UNRESOLVABLE",
            "FRAME_INCOMPLETE",
            "ROOT_DUPLICATED",
            "DUMP_TRUNCATED",
            "NONE",
            "UNKNOWN",
        ],
        GcRootDataQuality::Unknown,
        9,
        "JPA-04-004 §6.3 七项 + NONE + UNKNOWN",
    );
}

// --------------------------------------------------------------------------------------
// JPA-02-005 / JPA-04-006 —— GC 本体（P5 WP-P5-006）
// --------------------------------------------------------------------------------------

/// GC 本体的枚举取值表。两套规范对同一概念常给出不同字面标签（如周期类型
/// 02-005 §5.1 用 `CONCURRENT_GC`、04-006 §6.2 用 `CONCURRENT_CYCLE`），本层以
/// **分析引擎侧的表格**为准并在 memory.rs/gc.rs 注释里登记冲突，不得两边各写一套。
#[test]
fn gc_ontology_enum_labels_are_locked() {
    // 04 §6.2 七值：五个带 `_GC` 后缀、并发周期叫 CONCURRENT_CYCLE、兜底叫 UNKNOWN。
    check_listed(
        "GcCycleType",
        &GcCycleType::ALL,
        &[
            "YOUNG_GC",
            "OLD_GC",
            "MIXED_GC",
            "FULL_GC",
            "CONCURRENT_CYCLE",
            "METADATA_GC",
            "UNKNOWN",
        ],
        GcCycleType::Unknown,
        7,
        "JPA-04-006 §6.2（同概念 02-005 §5.1 叫 CONCURRENT_GC）",
    );
    // 04 §7.1 阶段分类十三值（UNKNOWN 已列）。
    check_listed(
        "GcPhaseType",
        &GcPhaseType::ALL,
        &[
            "INITIAL_MARK",
            "ROOT_SCAN",
            "CONCURRENT_MARK",
            "REMARK",
            "CLEANUP",
            "EVACUATION",
            "UPDATE_REFERENCES",
            "SWEEP",
            "COMPACTION",
            "REFERENCE_PROCESSING",
            "CLASS_UNLOADING",
            "FINALIZATION",
            "UNKNOWN",
        ],
        GcPhaseType::Unknown,
        13,
        "JPA-04-006 §7.1",
    );
    // 02 §6.3 七值（含 UNKNOWN_PAUSE）；04 §8.2 用的是另一套暂停名，以本体层为准。
    check_listed(
        "GcPauseType",
        &GcPauseType::ALL,
        &[
            "INITIAL_MARK_PAUSE",
            "REMARK_PAUSE",
            "EVACUATION_PAUSE",
            "FULL_GC_PAUSE",
            "FINAL_MARK_PAUSE",
            "OTHER_GC_PAUSE",
            "UNKNOWN_PAUSE",
        ],
        GcPauseType::UnknownPause,
        7,
        "JPA-02-005 §6.3",
    );
    // 02 §8.1 十一值，兜底字面标签是 UNKNOWN_CAUSE 而不是 UNKNOWN。
    check_listed(
        "GcCause",
        &GcCause::ALL,
        &[
            "ALLOCATION_FAILURE",
            "ALLOCATION_PRESSURE",
            "HEAP_OCCUPANCY_THRESHOLD",
            "METADATA_THRESHOLD",
            "SYSTEM_REQUEST",
            "EXPLICIT_GC_REQUEST",
            "PERIODIC_GC",
            "CONCURRENT_CYCLE_TRIGGER",
            "HUMONGOUS_ALLOCATION",
            "INTERNAL_POLICY",
            "UNKNOWN_CAUSE",
        ],
        GcCause::UnknownCause,
        11,
        "JPA-02-005 §8.1",
    );
    // 02 §7.1 执行模式五值（含 UNKNOWN），与 04 §7.2 的两轴分解同源。
    check_listed(
        "GcExecutionMode",
        &GcExecutionMode::ALL,
        &[
            "STOP_THE_WORLD",
            "CONCURRENT",
            "SERIAL_BACKGROUND",
            "PARALLEL_BACKGROUND",
            "UNKNOWN",
        ],
        GcExecutionMode::Unknown,
        5,
        "JPA-02-005 §7.1",
    );
    check_listed(
        "GcParallelism",
        &GcParallelism::ALL,
        &["SERIAL", "PARALLEL", "UNKNOWN"],
        GcParallelism::Unknown,
        3,
        "JPA-04-006 §7.2 并行轴",
    );
    check_listed(
        "GcApplicationConcurrency",
        &GcApplicationConcurrency::ALL,
        &["STOP_THE_WORLD", "CONCURRENT", "UNKNOWN"],
        GcApplicationConcurrency::Unknown,
        3,
        "JPA-04-006 §7.2 应用并发轴",
    );
    // 以下枚举的兜底不在规范列举内（规范只给正向取值），按「列举 + 唯一兜底」关系卡。
    check_locked(
        "CollectorFamily",
        &CollectorFamily::ALL,
        &[
            "SERIAL",
            "PARALLEL",
            "CMS",
            "G1",
            "ZGC",
            "SHENANDOAH",
            "EPSILON",
            "OTHER",
        ],
        CollectorFamily::Unknown,
        9,
        8,
        "JPA-02-005 §4.1（常见收集器列表，标签为本层归一）",
    );
    check_locked(
        "GenerationKind",
        &GenerationKind::ALL,
        &[
            "YOUNG_GENERATION",
            "OLD_GENERATION",
            "PERMANENT_GENERATION",
            "OTHER_GENERATION",
        ],
        GenerationKind::Unknown,
        5,
        4,
        "JPA-02-005 §9.2",
    );
    check_locked(
        "CollectionTarget",
        &CollectionTarget::ALL,
        &[
            "HEAP",
            "GENERATION",
            "HEAP_REGION",
            "OBJECT_SET",
            "REFERENCE_SET",
            "CLASS_METADATA",
            "NATIVE_RESOURCE",
        ],
        CollectionTarget::Unknown,
        8,
        7,
        "JPA-02-005 §9.1",
    );
    check_locked(
        "DuplicateOrigin",
        &DuplicateOrigin::ALL,
        &[
            "SAME_SOURCE_REPEAT",
            "CROSS_SOURCE_SAME_ACTIVITY",
            "SAME_CYCLE_DIFFERENT_PHASE",
            "DIFFERENT_JVM_SIMILAR_EVENT",
        ],
        DuplicateOrigin::Unknown,
        5,
        4,
        "JPA-04-006 §5.4 四类",
    );
    check_locked(
        "GcTrigger",
        &GcTrigger::ALL,
        &[
            "ALLOCATION",
            "OCCUPANCY_THRESHOLD",
            "EXTERNAL_REQUEST",
            "SCHEDULED",
            "COLLECTOR_POLICY",
        ],
        GcTrigger::Unknown,
        6,
        5,
        "JPA-02-005 §8.2 Trigger/Cause/Requester/Operation 四分离（标签为本层归一）",
    );
    check_locked(
        "GcAffectedScope",
        &GcAffectedScope::ALL,
        &[
            "ALL_APPLICATION_THREADS",
            "PARTIAL_THREAD_SCOPE",
            "GC_THREADS_ONLY",
        ],
        GcAffectedScope::Unknown,
        4,
        3,
        "JPA-02-005 §6.1/§6.2（affected_thread_scope，标签为本层归一）",
    );
    check_locked(
        "GcEventType",
        &GcEventType::ALL,
        &[
            "LIFECYCLE",
            "CYCLE",
            "PAUSE",
            "PHASE",
            "CONCURRENT_PHASE",
            "HEAP_STATE",
            "ALLOCATION",
            "PROMOTION",
            "REFERENCE_PROCESSING",
            "CLASS_UNLOADING",
            "SAFEPOINT",
            "CONFIGURATION",
            "WARNING",
        ],
        GcEventType::Unknown,
        14,
        13,
        "JPA-04-006 §5.1 十三类（标签为本层归一）",
    );
    // 无 `#[serde(other)]`：标准化字段清单、四分离中的 Requester、周期状态与
    // 关联依据都是本层判定结果，出现未知标签必须报错。
    check_strict(
        "GcStandardizedField",
        &GcStandardizedField::ALL,
        &[
            "EVENT_IDENTITY",
            "JVM_IDENTITY",
            "SOURCE_IDENTITY",
            "EVENT_TIMESTAMP",
            "EVENT_DURATION",
            "EVENT_TYPE",
            "COLLECTOR_TYPE",
            "GC_CYCLE_IDENTITY",
            "GC_PHASE_IDENTITY",
            "GC_CAUSE",
            "HEAP_STATE",
            "PAUSE_INFORMATION",
            "CONCURRENCY_INFORMATION",
            "QUALITY_METADATA",
        ],
        14,
        "JPA-04-006 §5.2",
    );
    // NONE 是「无请求者」（自动回收）、UNKNOWN 是「未能归类」，两者合写
    // 会把新来源的未知标签洗成「没有请求方」。
    check_listed(
        "GcRequester",
        &GcRequester::ALL,
        &[
            "APPLICATION",
            "MANAGEMENT_TOOL",
            "VM",
            "OTHER",
            "NONE",
            "UNKNOWN",
        ],
        GcRequester::Unknown,
        6,
        "JPA-02-005 §8.2 四分离的 Requester 维度",
    );
    check_strict(
        "GcCycleStatus",
        &GcCycleStatus::ALL,
        &["DETECTED", "RUNNING", "COMPLETED", "PARTIAL", "FAILED"],
        5,
        "JPA-04-006 §6.3 状态机",
    );
    check_strict(
        "CycleLinkBasis",
        &CycleLinkBasis::ALL,
        &[
            "NATIVE_GC_ID",
            "JFR_EVENT_IDENTITY",
            "START_END_PAIR",
            "COLLECTOR_SPECIFIC_RULE",
            "TIME_ORDER_INFERENCE",
        ],
        5,
        "JPA-04-006 §6.4 五级优先级",
    );
    check_strict(
        "ReclaimedBytesBasis",
        &ReclaimedBytesBasis::ALL,
        &[
            "OBSERVED_HEAP_USAGE_DELTA",
            "ESTIMATED_RECLAIMED_BYTES",
            "COLLECTOR_REPORTED_RECLAIMED_BYTES",
        ],
        3,
        "JPA-02-005 §10.4 必须区分三项",
    );
}

// --------------------------------------------------------------------------------------
// P5 内存/GC 本体之间的一致性（防止「各自对但互相矛盾」）
// --------------------------------------------------------------------------------------

#[test]
fn p5_ontology_cross_checks() {
    // 1) 差分契约复用：堆快照差分走 §12.3 差异轴 + 同一个 verdict 口径（JPA-09-005 §5.2
    //    「勿两阶段各写一套」），所以内存本体的格式枚举与差异轴必须同时存在。
    assert!(
        ComparisonDimension::ALL.contains(&ComparisonDimension::HeapDumpFormat),
        "堆转储格式差异必须复用 §12.3 差异轴，不得新建第二个 verdict 类型"
    );
    let format_tag = serde_json::to_string(&HeapDumpFormat::Hprof).expect("格式可序列化");
    assert_eq!(
        format_tag, "\"HPROF\"",
        "本轮只认领 HPROF（JPA-03-007 §3），标签写入磁盘后不可再改"
    );

    // 2) P5 只建堆内实体，但取值域必须是全集：缺一个非堆类型，存储层的
    //    ENUM 校验就会在后续轮变成破坏性变更。
    for space in [
        MemorySpaceType::Metaspace,
        MemorySpaceType::CompressedClassSpace,
        MemorySpaceType::CodeCache,
        MemorySpaceType::ThreadStack,
        MemorySpaceType::DirectMemory,
        MemorySpaceType::NativeMemory,
    ] {
        assert!(
            MemorySpaceType::ALL.contains(&space),
            "{space:?} 属后续轮交付，但枚举必须本轮就位（JPA-02-004 §17.2）"
        );
    }

    // 3) Root 分类是两套规范的并集：两侧独有的概念都得留得住，否则并集只是口号。
    assert!(
        GcRootKind::ALL.contains(&GcRootKind::ThreadStackRoot),
        "THREAD_STACK_ROOT 只出现在 JPA-02-004 §8.1，不得被 04-004 的短标签集合覆盖掉"
    );
    for only_in_analysis_spec in [
        GcRootKind::JavaFrame,
        GcRootKind::InternedString,
        GcRootKind::Finalizing,
        GcRootKind::ReferenceCleanup,
    ] {
        assert!(
            GcRootKind::ALL.contains(&only_in_analysis_spec),
            "{only_in_analysis_spec:?} 只出现在 JPA-04-004 §6.1，不得从并集里消失"
        );
    }

    // 4) 引用强度的两个概念（02-004 的 INTERNAL 与 04-004 的 CONDITIONAL）语义不同，
    //    择一覆盖会让「JVM 内部引用」与「需额外 JVM 语义判定」混为一谈。
    assert!(ReferenceStrength::ALL.contains(&ReferenceStrength::Internal));
    assert!(ReferenceStrength::ALL.contains(&ReferenceStrength::Conditional));

    // 5) 必需字段是十四项的子集且恰为六项（04-006 §5.2 + 本层裁定），
    //    全部转必需等于没有分级，全部转可选则最小事件可以什么都缺。
    let mandatory = GcStandardizedField::ALL
        .iter()
        .filter(|field| field.is_mandatory())
        .count();
    assert_eq!(
        mandatory, 6,
        "必需项基数被改动会连带影响所有 GC 事件的完整性判定"
    );

    // 6) 周期指标只由 COMPLETED 承载（04-006 §6.3），状态机里只能有一个这样的状态。
    let metric_ready = GcCycleStatus::ALL
        .iter()
        .filter(|status| status.supports_cycle_metrics())
        .count();
    assert_eq!(metric_ready, 1, "只有完整周期可出周期指标");

    // 7) 对象图构建的终态四个（READY/PARTIAL/FAILED/CANCELLED），其余为进行中。
    let terminal = GraphBuildStatus::ALL
        .iter()
        .filter(|status| status.is_terminal())
        .count();
    assert_eq!(
        terminal, 4,
        "04-004 §4.1 的终态集合被改动会让任务侧判定失真"
    );

    // 8) 暂停不是阶段的属性：两套词汇表的标签不得重合（02-005 §6.3 vs §7.1）。
    let phase_tags: Vec<String> = GcPhaseType::ALL
        .iter()
        .map(|value| serde_json::to_string(value).expect("阶段类型可序列化"))
        .collect();
    for pause in GcPauseType::ALL {
        let tag = serde_json::to_string(&pause).expect("暂停类型可序列化");
        assert!(
            !phase_tags.contains(&tag),
            "暂停类型 {tag} 与阶段类型重合，会把两个不同对象族写成同一个词"
        );
    }

    // 9) 事件类别同时区分 PAUSE 与 PHASE（04-006 §5.1 分成两行），合并就丢了口径。
    assert!(GcEventType::ALL.contains(&GcEventType::Pause));
    assert!(GcEventType::ALL.contains(&GcEventType::Phase));
}

// --------------------------------------------------------------------------------------
// JPA-04-007 §4/§9/§10/§19 + JPA-02-006 §11/§15 —— P6 锁本体与线程池
// --------------------------------------------------------------------------------------

#[test]
fn p6_lock_ontology_enum_labels_are_locked() {
    // LockType 的九值里 OTHER 与 UNKNOWN **都是规范自己列出的**（JPA-02-006 §19.5，
    // JPA-04-007 §4.1 逐字复述那九个：识别不出类别的锁归 OTHER，来源不足归 UNKNOWN），
    // 因此不能用 locked!——那个宏的前提是「ALL 比规范恰多一个兜底」，用错就等于基数没拦。
    check_listed(
        "LockType",
        &LockType::ALL,
        &LockType::SPEC_TAGS,
        LockType::Unknown,
        9,
        "JPA-02-006 §19.5 + JPA-04-007 §4.1",
    );
    // ContentionType / DeadlockType 同理：UNKNOWN_CONTENTION / UNKNOWN_DEADLOCK
    // 是 JPA-02-006 §13.5 / §14.4 自己列出的取值，不是 serde 兜底位。
    check_listed(
        "ContentionType",
        &ContentionType::ALL,
        &ContentionType::SPEC_TAGS,
        ContentionType::UnknownContention,
        6,
        "JPA-02-006 §13.5",
    );
    check_listed(
        "DeadlockType",
        &DeadlockType::ALL,
        &DeadlockType::SPEC_TAGS,
        DeadlockType::UnknownDeadlock,
        5,
        "JPA-02-006 §14.4 + JPA-04-007 §11.4",
    );
    // 三源归一的来源表（§8.1）：JFR / Thread Dump 文本 / ownable synchronizers，
    // 外加 §11.1 第 2 条的 JVM 自述死锁段用于交叉核对。少一项就等于某一源没有归宿。
    locked!(
        "LockEventSource",
        LockEventSource::Unknown,
        &LockEventSource::ALL,
        &LockEventSource::SPEC_TAGS,
        [
            "JFR",
            "THREAD_DUMP_TEXT",
            "OWNABLE_SYNCHRONIZERS",
            "VM_SELF_REPORT"
        ],
        "JPA-04-007 §8.1 + §11.1 第 2 条"
    );
    // 锁事件七类（§8.1 归一表逐行 + §8.3「Condition 与 Monitor 不得折叠」）。
    locked!(
        "LockEventKind",
        LockEventKind::Unknown,
        &LockEventKind::ALL,
        &LockEventKind::SPEC_TAGS,
        [
            "MONITOR_ENTER_ATTEMPT",
            "MONITOR_WAIT",
            "THREAD_PARK",
            "MONITOR_AWAIT",
            "MONITOR_HOLD",
            "AQS_CONDITION_WAIT",
            "OWNABLE_SYNCHRONIZER_HOLD"
        ],
        "JPA-04-007 §8.1 + §8.3"
    );
    // 采集完整度三档（§10.3 决定死锁档位上限）。
    locked!(
        "CollectionCompleteness",
        CollectionCompleteness::Unknown,
        &CollectionCompleteness::ALL,
        &CollectionCompleteness::SPEC_TAGS,
        ["COMPLETE", "PARTIAL", "UNUSABLE"],
        "JPA-04-007 §10.3"
    );
    // 等待时长口径四项（§9.1 表格逐行）：标签落盘后不可改，汇总侧必须按口径分组。
    locked!(
        "WaitTimeCaliber",
        WaitTimeCaliber::Unknown,
        &WaitTimeCaliber::ALL,
        &WaitTimeCaliber::SPEC_TAGS,
        [
            "ACTUAL",
            "SAMPLED_ESTIMATE",
            "SNAPSHOT_INTERVAL_INFERRED",
            "JVM_REPORTED"
        ],
        "JPA-04-007 §9.1 + JPA-02-006 §13.6"
    );
    locked!(
        "WaitGraphNodeKind",
        WaitGraphNodeKind::Unknown,
        &WaitGraphNodeKind::ALL,
        &WaitGraphNodeKind::SPEC_TAGS,
        ["THREAD", "LOCK"],
        "JPA-04-007 §10.1 + JPA-02-006 §14.2"
    );
    // 这两个没有外部来源 counterpart：GRADE 与一致性都是本层结论，不得静默降级。
    check_strict(
        "DeadlockGrade",
        &DeadlockGrade::ALL,
        &DeadlockGrade::SPEC_TAGS,
        4,
        "JPA-04-007 §11.3",
    );
    check_strict(
        "SelfReportConsistency",
        &SelfReportConsistency::ALL,
        &SelfReportConsistency::SPEC_TAGS,
        3,
        "JPA-04-007 §11.5 第 6 条",
    );
}

#[test]
fn p6_thread_pool_enum_labels_are_locked() {
    // 队列边界：BOUNDED / UNBOUNDED 两项，UNKNOWN 是本层补的兜底（§11.1 只给属性名，
    // 没给取值域，因此 **不能**凭空补第三项规范取值）。
    locked!(
        "QueueBound",
        QueueBound::Unknown,
        &QueueBound::ALL,
        &QueueBound::SPEC_TAGS,
        ["BOUNDED", "UNBOUNDED"],
        "JPA-02-006 §11.1 + JPA-04-007 §7.3"
    );
    // 以下六项全部是本层判定结果或诊断轴，无兜底（§12/§15 的结论档位）。
    check_strict(
        "SaturationShape",
        &SaturationShape::ALL,
        &SaturationShape::SPEC_TAGS,
        3,
        "JPA-04-007 §7.3 禁令 2",
    );
    check_strict(
        "PerformancePhenomenon",
        &PerformancePhenomenon::ALL,
        &PerformancePhenomenon::SPEC_TAGS,
        3,
        "JPA-04-007 §12.1",
    );
    check_strict(
        "DiagnosticAxis",
        &DiagnosticAxis::ALL,
        &DiagnosticAxis::SPEC_TAGS,
        6,
        "JPA-02-006 §15.4 + JPA-04-007 §12.2",
    );
    check_strict(
        "StarvationCause",
        &StarvationCause::ALL,
        &StarvationCause::SPEC_TAGS,
        5,
        "JPA-02-006 §15.1 + JPA-04-007 §12.2",
    );
    check_strict(
        "CauseVerdict",
        &CauseVerdict::ALL,
        &CauseVerdict::SPEC_TAGS,
        3,
        "JPA-04-007 §12.2",
    );
    // ABSENT 必带原因（§8.2 第 2 条 / §15.1 第 2 条）：四个规范原因 + 未记录兜底。
    // 少了这一层，「没采到」与「采到且为 0」在类型上就无法区分。
    locked!(
        "AbsentReason",
        AbsentReason::Unrecorded,
        &AbsentReason::ALL,
        &AbsentReason::SPEC_TAGS,
        [
            "CAPABILITY_MISSING",
            "NOT_REQUESTED",
            "UNSUPPORTED_VERSION",
            "KNOWN_EMPTY"
        ],
        "JPA-04-007 §8.2 / §15.1"
    );
}

#[test]
fn p6_async_trace_enum_labels_are_locked() {
    // plan Stage 2 点名的四类异步载体（Executor / Future / CompletableFuture /
    // ForkJoinPool），UNKNOWN 是本层补的兜底。
    locked!(
        "AsyncCarrierKind",
        AsyncCarrierKind::Unknown,
        &AsyncCarrierKind::ALL,
        &AsyncCarrierKind::SPEC_TAGS,
        ["EXECUTOR", "FUTURE", "COMPLETABLE_FUTURE", "FORK_JOIN_POOL"],
        "JPA-04-009 §8.4 + plan Stage 2"
    );
    // §9.3「必须区分」的四类等待：UNKNOWN 兜底存在，但四项本身不得被合并。
    locked!(
        "WaitCategory",
        WaitCategory::Unknown,
        &WaitCategory::ALL,
        &WaitCategory::SPEC_TAGS,
        [
            "TASK_QUEUE_WAIT",
            "THREAD_SCHEDULING_WAIT",
            "LOCK_WAIT",
            "METHOD_EXECUTION_TIME"
        ],
        "JPA-04-009 §9.3"
    );
    // 四类逻辑调用关系：规范只给四个，没有第五类也没有兜底——
    // 识别不出类别的关系不得进模型（否则「调用关系」会被时间重叠灌满）。
    check_strict(
        "LogicalCallKind",
        &LogicalCallKind::ALL,
        &LogicalCallKind::SPEC_TAGS,
        4,
        "JPA-04-009 §9.2 + plan Stage 2",
    );
    // §14.1 策略表的七个字面标签：这张表是「置信度上限」的机器可检载体，
    // 改任何一个标签都会让报告里的策略名与规范对不上。
    check_strict(
        "CorrelationStrategy",
        &CorrelationStrategy::ALL,
        &CorrelationStrategy::SPEC_TAGS,
        7,
        "JPA-04-007 §14.1",
    );
}

#[test]
fn p6_lock_thread_trace_cross_checks() {
    // 1) 三源归一不含 HPROF：堆转储不出锁事件（JPA-04-007 §4.2 只列三源），
    //    误加一个 HPROF 源会让 WP-P6-004 的归一表凭空多一条无来源的通道。
    for source in LockEventSource::ALL {
        let tag = serde_json::to_string(&source).expect("来源可序列化");
        assert!(
            !tag.contains("HPROF"),
            "锁事件来源出现 {tag}，超出 §4.2 的三源范围"
        );
    }
    assert!(LockEventSource::OwnableSynchronizers.requires_jstack_l());
    assert_eq!(
        LockEventSource::ALL
            .iter()
            .filter(|source| source.requires_jstack_l())
            .count(),
        1,
        "只有 ownable synchronizers 依赖 jstack -l（已核实事实），多一个就会把缺段误读成空段"
    );

    // 2) Monitor 走 `locked <0x…>` 行，其余五类只在 `jstack -l` 的 ownable
    //    synchronizers 段出现（§8.2 采集约束）。注意 **CONDITION 不在其列**：
    //    条件对象本身不进 synchronizer 列表，它的等待在线程状态侧体现——
    //    把它归入会把 `-l` 缺段误读成「无等待」。总数锁定为 5。
    assert_eq!(
        LockType::ALL
            .iter()
            .filter(|ty| ty.needs_ownable_synchronizers())
            .count(),
        5,
        "§8.2 只给了五类依赖 ownable synchronizers 的锁形态"
    );
    for ty in [
        LockType::ExplicitLock,
        LockType::ReadWriteLock,
        LockType::StampedLock,
        LockType::AqsSynchronizer,
        LockType::Semaphore,
    ] {
        assert!(
            ty.needs_ownable_synchronizers(),
            "{ty:?} 属 `-l` 段可见的五类"
        );
    }
    assert!(!LockType::Monitor.needs_ownable_synchronizers());
    assert!(!LockType::Condition.needs_ownable_synchronizers());

    // 3) 下界口径只两项（§9.1 可信度列只在 `ACTUAL` 与 `SNAPSHOT_INTERVAL_INFERRED`
    //    两处写了「下界」）；`SAMPLED_ESTIMATE` 是估算，`VM_REPORTED` 只说「依实现
    //    与版本」——两者都不能替规范补一个方向性结论。
    assert!(WaitTimeCaliber::Actual.is_a_lower_bound());
    assert!(WaitTimeCaliber::SnapshotIntervalInferred.is_a_lower_bound());
    assert!(
        !WaitTimeCaliber::VmReported.is_a_lower_bound(),
        "JVM 自述口径在 §9.1 只被标为「依实现与版本」，归入下界等于替规范主张方向"
    );
    assert!(
        !WaitTimeCaliber::SampledEstimate.is_a_lower_bound(),
        "采样估算不是下界，把它归入下界会把估计当成可引用边界写进报告"
    );
    assert!(WaitTimeCaliber::VmReported.semantics_depend_on_the_implementation());
    assert_eq!(
        WaitTimeCaliber::ALL
            .iter()
            .filter(|caliber| caliber.semantics_depend_on_the_implementation())
            .count(),
        1,
        "「依实现与版本」只属于 JVM_REPORTED 一档"
    );
    assert_eq!(
        WaitTimeCaliber::ALL
            .iter()
            .filter(|caliber| caliber.is_a_lower_bound())
            .count(),
        2,
        "§9.1 的下界归属恰两项，多一档就是拿实现注释当规范"
    );
    // 快照型口径只有一档：多一档就会让 §9.4「不得外推成持续锁竞争」失去唯一判定点。
    assert_eq!(
        WaitTimeCaliber::ALL
            .iter()
            .filter(|caliber| caliber.comes_from_snapshot())
            .count(),
        1,
        "只有快照区间推断这一档来自快照外推"
    );

    // 4) 完整度决定死锁档位上限（§10.3）：UNUSABLE 绝不可能出 CONFIRMED。
    assert_eq!(
        CollectionCompleteness::Complete.deadlock_grade_ceiling(),
        DeadlockGrade::Confirmed
    );
    assert_ne!(
        CollectionCompleteness::Unusable.deadlock_grade_ceiling(),
        DeadlockGrade::Confirmed,
        "图不可用时出 CONFIRMED 等于把缺数据当成结论"
    );

    // 5) 三种性能现象互不蕴含（§12.1 / §15.3：不能由一个推出另一个）。
    for left in PerformancePhenomenon::ALL {
        for right in PerformancePhenomenon::ALL {
            assert!(
                !left.implies(right),
                "{left:?} 被写成了蕴含 {right:?}，违反 §12.1 三现象互不推导"
            );
        }
        assert!(
            left.min_diagnostic_axes() >= 1,
            "{left:?} 无诊断轴即可出结论"
        );
    }

    // 6) 诊断轴门槛与 §12.2 对齐：至少三轴，且容量本身推不出耗尽结论。
    assert_eq!(
        PoolExhaustionEvidence::MIN_AXES_FOR_DIAGNOSIS,
        3,
        "§12.2 的「至少三个诊断轴」是死数字，改动会让轻率结论过关"
    );
    assert!(!empty_pool_evidence().is_derivable_from_capacity_only());

    // 7) 饥饿原因的跨域证据要求（§16.1）：锁原因要锁证据、池原因要池证据。
    assert!(StarvationCause::ProlongedLockContention.requires_contention_evidence());
    assert!(!StarvationCause::ProlongedLockContention.requires_pool_evidence());
    assert!(StarvationCause::PoolWorkersFullyOccupied.requires_pool_evidence());
    assert!(!StarvationCause::PoolWorkersFullyOccupied.requires_contention_evidence());
    // 「证据不足」不得被当成结论输出（§12.2）。
    assert!(!CauseVerdict::EvidenceInsufficient.may_be_asserted());
    assert!(
        CauseVerdict::ALL
            .iter()
            .filter(|verdict| verdict.may_be_asserted())
            .count()
            < CauseVerdict::ALL.len()
    );

    // 8) 线程分布不能顶替锁竞争、RUNNABLE 不蕴含在消耗 CPU（§8.2 护栏常驻）。
    assert!(!WaitCategory::LockWait.may_be_evidenced_by_state_distribution());
    assert!(WaitCategory::TaskQueueWait.may_be_evidenced_by_state_distribution());
    assert!(!WaitCategory::MethodExecutionTime.is_waiting());
    assert_eq!(
        WaitCategory::ALL
            .iter()
            .filter(|category| category.is_waiting())
            .count(),
        3,
        "§9.3 要区分四项，其中只有三项是真等待"
    );

    // 9) §14.1 的策略上限表逐行锁定，且「池推断」这一行必须与 §7.4 的常量同源：
    //    两处数字若各自漂移，就是 R-61 说的「第二套判定」在成形。
    assert_eq!(
        CorrelationStrategy::ThreadPoolInferred.ceiling(),
        Some(PoolReuseConstraint::CEILING),
        "线程池推断的上限在 §7.4 与 §14.1 出现两个数，说明已建了第二套置信度口径"
    );
    assert_eq!(PoolReuseConstraint::CEILING, ConfidenceLevel::Medium);
    assert!(!PoolReuseConstraint::allows_exceeding_ceiling());
    assert!(PoolReuseConstraint::prefer_explicit_context_over_thread_inference());
    assert!(CorrelationStrategy::ThreadPoolInferred.requires_counter_evidence());
    assert!(!CorrelationStrategy::ExplicitContext.requires_counter_evidence());
    assert!(CorrelationStrategy::Degraded.must_label_missing_inputs());
    for strategy in [
        CorrelationStrategy::TimeWindow,
        CorrelationStrategy::Degraded,
    ] {
        assert_eq!(
            strategy.ceiling(),
            Some(ConfidenceLevel::Low),
            "{strategy:?} 的上限被抬高（§14.1 是 LOW）"
        );
        assert!(
            !strategy.may_assert_causality_alone(),
            "时间重叠/降级被写成了可以单独断因果"
        );
    }
    assert_eq!(
        CorrelationStrategy::MultiEvidence.ceiling(),
        None,
        "多证据的档位取决于最强独立证据，写死任一档都是误标"
    );
    assert!(
        CorrelationStrategy::ALL
            .iter()
            .filter(|strategy| strategy.ceiling().is_some())
            .count()
            == 6
    );

    // 10) 同步调用不跨线程、异步执行/回调跨线程（§9.2 四类的分界）。
    assert!(!LogicalCallKind::SynchronousCall.crosses_threads());
    assert!(LogicalCallKind::AsyncExecution.crosses_threads());
    for kind in LogicalCallKind::ALL {
        assert!(
            !kind.may_rest_on_time_overlap_alone(),
            "{kind:?} 被允许仅凭时间重叠成立，违反 POC-12 通过条件 2"
        );
        assert!(
            !kind.can_be_backfilled(),
            "{kind:?} 允许补齐缺失 Span，违反 §9.4 不伪造"
        );
    }

    // 11) Presence 的 ABSENT 永远带原因，且「已知为空」是可恢复而不是缺陷。
    let known_empty: Presence<u64> = Presence::absent(AbsentReason::KnownEmpty);
    assert!(known_empty.is_absent());
    assert_eq!(known_empty.reason(), Some(AbsentReason::KnownEmpty));
    // 「确实没有」是肯定性观测事实而不是信息缺口；
    // 「未记录」恰好相反。两者混用会把「该段为空」写成「本工具不会采」。
    assert!(AbsentReason::KnownEmpty.is_a_finding());
    assert!(!AbsentReason::Unrecorded.is_a_finding());
    assert!(!AbsentReason::KnownEmpty.is_recoverable());
    assert!(!AbsentReason::Unrecorded.is_recoverable());
    assert!(AbsentReason::NotRequested.is_recoverable());
    // 「可补采」只有一档（§8.2 第 2 条的「未开启选项」）：多一档就会把
    // 永久限制说成下一轮能消除，或反之。
    assert_eq!(
        AbsentReason::ALL
            .iter()
            .filter(|reason| reason.is_recoverable())
            .count(),
        1,
        "只有未采集选项这类缺口可补采"
    );
}

/// 四个计数全缺、无窗口、无诊断轴的最小耗尽证据（专用于类型层面不变式）。
///
/// 故意不从 `ThreadPoolSnapshot` 推导：这里要测的是类型层面的禁令，
/// 不应依赖快照构造路径的实现细节。
fn empty_pool_evidence() -> PoolExhaustionEvidence {
    PoolExhaustionEvidence {
        pool_id: jpa_domain::ids::ThreadPoolId::new(),
        active_worker_count: Presence::absent(AbsentReason::Unrecorded),
        maximum_worker_count: Presence::absent(AbsentReason::Unrecorded),
        queue_size: Presence::absent(AbsentReason::Unrecorded),
        rejection_count: Presence::absent(AbsentReason::Unrecorded),
        observation_window: None,
        axes: Vec::new(),
        evidence: Vec::new(),
        schema_version: VersionInfo::new(VersionComponent::Schema, jpa_domain::SCHEMA_VERSION),
    }
}

// --------------------------------------------------------------------------------------
// P7 §Stage 2 —— 指标本体（JPA-02-012 §8.3 / §8.6 / §20.1~§20.4 / §24.5 / §27.1）
// --------------------------------------------------------------------------------------

/// 计划 §Stage 2 第 6 条「登记新枚举 `ALL` + `SPEC_TAGS`」的指标侧落点。
///
/// `MetricUnit` 一项值得单独说明：它的 `label()` 返回的是**展示符号**（`ns` / `GiB`，
/// §20.3 原文写法），而落盘标签是 serde 的 `NANOSECOND` / `GIBIBYTE`。本用例校验的是
/// 后者——前者被报告与导出引用，两者混用会让「改了显示」看起来像「改了契约」。
#[test]
fn p7_metric_ontology_enum_labels_are_locked() {
    // §8.6 十三项语义类型：原文逐字列举，`Unknown` 只是读侧兜底（§24.10 第 3 条）。
    locked!(
        "MetricSemanticType",
        MetricSemanticType::Unknown,
        &MetricSemanticType::ALL,
        &MetricSemanticType::SPEC_TAGS,
        [
            "CPU_UTILIZATION",
            "CPU_TIME",
            "MEMORY_USAGE",
            "HEAP_USAGE",
            "METASPACE_USAGE",
            "GC_COUNT",
            "GC_DURATION",
            "THREAD_COUNT",
            "LOCK_WAIT",
            "REQUEST_RATE",
            "RESPONSE_TIME",
            "ERROR_RATE",
            "CUSTOM"
        ],
        "JPA-02-012 §8.6"
    );
    // §8.3 六类指标类型（决定 §20.4 允许的聚合集合，不能省成 semantic_type）。
    locked!(
        "MetricType",
        MetricType::Unknown,
        &MetricType::ALL,
        &MetricType::SPEC_TAGS,
        [
            "GAUGE",
            "COUNTER",
            "HISTOGRAM",
            "SUMMARY",
            "RATE",
            "DERIVED"
        ],
        "JPA-02-012 §8.3"
    );
    // §20.4 十三种聚合语义。`P50`/`P90`/`P95`/`P99` 的 serde 标签就是原样大写，
    // 这里若写成分位数（`PERCENTILE_50`）会在第一轮就判红——那是有意的一次拦截。
    locked!(
        "AggregationType",
        AggregationType::Unknown,
        &AggregationType::ALL,
        &AggregationType::SPEC_TAGS,
        [
            "SUM",
            "AVG",
            "MIN",
            "MAX",
            "COUNT",
            "RATE",
            "P50",
            "P90",
            "P95",
            "P99",
            "HISTOGRAM",
            "LAST",
            "DELTA"
        ],
        "JPA-02-012 §20.4"
    );
    // §20.2 七种值类型（`MetricValue` 的标签面，落 `metric_point.value_*` 三列）。
    locked!(
        "MetricValueType",
        MetricValueType::Unknown,
        &MetricValueType::ALL,
        &MetricValueType::SPEC_TAGS,
        [
            "INTEGER",
            "UNSIGNED_INTEGER",
            "FLOATING_POINT",
            "DECIMAL",
            "HISTOGRAM",
            "DISTRIBUTION",
            "STRUCTURED_VALUE"
        ],
        "JPA-02-012 §20.2"
    );
    // §20.3 单位系统。原文按量纲分组列举且 `ns`/`ms` 在「时间」与「CPU」两组重复，
    // 因此本表是**去重后的变体标签**（13 个），量纲归属另由 MetricUnitDimension 承载。
    locked!(
        "MetricUnit",
        MetricUnit::Unknown,
        &MetricUnit::ALL,
        &MetricUnit::SPEC_TAGS,
        [
            "NANOSECOND",
            "MICROSECOND",
            "MILLISECOND",
            "SECOND",
            "BYTE",
            "KIBIBYTE",
            "MEBIBYTE",
            "GIBIBYTE",
            "CPU_CORE",
            "PERCENTAGE",
            "COUNT",
            "PER_SECOND",
            "RATIO"
        ],
        "JPA-02-012 §20.3"
    );
    locked!(
        "MetricUnitDimension",
        MetricUnitDimension::Unknown,
        &MetricUnitDimension::ALL,
        &MetricUnitDimension::SPEC_TAGS,
        ["TIME", "BYTES", "CPU", "COUNT", "RATE", "RATIO"],
        "JPA-02-012 §20.3 的六个分组"
    );
    // MetricScope / SamplingMethod：规范只给了**字段名与必录项**（§24.5 `scope`、
    // §20.1 Sampling Method），没有列举取值。所以这两枚的标签是本层定名后落盘的契约，
    // 用 locked! 而不是引规范条款，是为了拦住「改名让旧数据集读不出来」。
    locked!(
        "MetricScope",
        MetricScope::Unknown,
        &MetricScope::ALL,
        &MetricScope::SPEC_TAGS,
        [
            "PROCESS",
            "JVM",
            "THREAD",
            "MEMORY_POOL",
            "CODE",
            "HOST",
            "CONTAINER",
            "CLUSTER"
        ],
        "JPA-02-012 §24.5 字段 + 本层建模"
    );
    locked!(
        "SamplingMethod",
        SamplingMethod::Unknown,
        &SamplingMethod::ALL,
        &SamplingMethod::SPEC_TAGS,
        [
            "PERIODIC_POLL",
            "EVENT_DRIVEN",
            "SAMPLER",
            "PUSH",
            "ON_DEMAND",
            "DERIVED"
        ],
        "JPA-02-012 §20.1 必录项 + 本层建模"
    );
    // 聚合窗口种类 = `metric_aggregate.window_kind` 的取值域（WP-P7-007 降采样层）。
    locked!(
        "AggregationWindowKind",
        AggregationWindowKind::Unknown,
        &AggregationWindowKind::ALL,
        &AggregationWindowKind::SPEC_TAGS,
        ["FIXED", "SLIDING", "ALIGNED", "ON_DEMAND"],
        "WP-P7-007 + JPA-02-012 §16.5 时间窗口"
    );
    // §27.1 数据分类八类：`metric_aggregate.retention_class` 直接复用该表，
    // 不另造 RAW/ONE_MINUTE/HOURLY 之类的档位名（D-118 的同一条理由）。
    locked!(
        "RetentionClass",
        RetentionClass::Unknown,
        &RetentionClass::ALL,
        &RetentionClass::SPEC_TAGS,
        [
            "RAW",
            "STANDARDIZED",
            "DERIVED",
            "ANALYSIS_RESULT",
            "DIAGNOSTIC_EVIDENCE",
            "DIAGNOSTIC_CONCLUSION",
            "TEMPORARY",
            "CACHE"
        ],
        "JPA-02-012 §27.1"
    );
    // 三值列槽位**没有** serde 兜底：它是「值本身决定的落列位置」而不是外部来源取值，
    // 未知标签必须报错。用 check_strict 而不是 locked! 正是在钉这件事——
    // 一旦有人给 ScalarColumnSlot 加了 #[serde(other)]，本断言立刻判红。
    check_strict(
        "ScalarColumnSlot",
        &ScalarColumnSlot::ALL,
        &ScalarColumnSlot::SPEC_TAGS,
        3,
        "JPA-02-012 §8.4 的 value 三列互斥（本层派生，不得静默降档）",
    );

    // 交叉一致性 1：单调性谓词只覆盖 §8.6 里确实累计的四项。
    // 多一项就是把「瞬时值」标成了 counter，聚合语义当场失控。
    assert_eq!(
        MetricSemanticType::ALL
            .iter()
            .filter(|semantic| semantic.may_be_monotonic())
            .count(),
        4,
        "may_be_monotonic 的覆盖面变化，需同步 §20.4 的 Counter 聚合禁令"
    );

    // 交叉一致性 2：只有 Unknown 单位没有量纲。若某单位漏归组，`same_dimension`
    // 会把两个不可比的量当成可比，进而在报告里做非法换算。
    assert_eq!(
        MetricUnit::ALL
            .iter()
            .filter(|unit| unit.dimension() == MetricUnitDimension::Unknown)
            .count(),
        1,
        "§20.3 的每个单位都必须归入六个量纲之一"
    );

    // 交叉一致性 3：Gauge 类聚合恰五项（均值与四个分位）。Min/Max/Last 对 Counter
    // 是有意义的（区间起止），故不在禁令内——这一条就是 D-118 引用的「§20.4 末句」
    // 「Counter 不能直接采用 Gauge 的聚合语义」的可执行形态。
    assert_eq!(
        AggregationType::ALL
            .iter()
            .filter(|aggregation| aggregation.is_gauge_style())
            .count(),
        5,
        "is_gauge_style 的集合被扩大或缩小，都会让 Counter 的聚合禁令失真"
    );
}

/// D-118 的反证面：`domain::metric::RetentionPolicy` 只是**保留意图的语义声明**，
/// 不得长出任何删除能力——到期判定与清理的唯一执行体是
/// `storage::lifecycle::retention`（计划 §Stage 4「不建第二套清理」）。
///
/// 为什么用 `include_str!` 做文本断言而不是只写文档：本模块与 storage 侧同名
/// （`RetentionPolicy`），日后有人在 domain 侧加一个 `purge()` 是完全自然的动作，
/// 而架构守护只钉得住 `jpa-domain → jpa-storage` 这条**依赖边**，钉不住
/// 「domain 自己开文件删除」。文本断言是这一类越权唯一可机械检出的面。
#[test]
fn metric_retention_declares_no_deletion_capability() {
    let source = include_str!("../src/metric.rs");
    for forbidden in [
        "fn delete",
        "fn purge",
        "fn remove",
        "DELETE FROM",
        "std::fs",
        "File::open",
    ] {
        assert!(
            !source.contains(forbidden),
            "domain::metric 出现了删除能力 `{forbidden}`：保留策略必须把判定输入交给 \
             storage::lifecycle::retention，否则就是计划 §Stage 4 禁止的第二套清理（D-118）"
        );
    }
    // 反向确认本模块确实交付了保留语义，而不是靠「删掉了东西」通过上面的检查。
    assert!(
        source.contains("pub struct RetentionPolicy")
            && source.contains("pub struct AggregationWindow"),
        "保留层与降采样粒度是 WP-P7-007 的契约面，不得整体缺席"
    );
    // `is_disposable_by_default` 只是分类陈述：可清理类恰三项（临时/缓存/标准化）。
    assert_eq!(
        RetentionClass::ALL
            .iter()
            .filter(|class| class.is_disposable_by_default())
            .count(),
        3,
        "§27.1「可清理/可重建」是三类，多一类就会把原始数据说成可清理"
    );
    assert_eq!(
        RetentionClass::ALL
            .iter()
            .filter(|class| class.is_priority_retained())
            .count(),
        2,
        "§27.1「重点保留」是诊断证据与诊断结论两类"
    );
    // `Unknown` 既不可清理也不重点保留：兜底值不得携带任何管理意图。
    assert!(!RetentionClass::Unknown.is_disposable_by_default());
    assert!(!RetentionClass::Unknown.is_priority_retained());
}

// --------------------------------------------------------------------------------------
// P7 §Stage 2 —— 诊断本体（JPA-05-001 §7.2 / §7.4 / §7.6 + §4.8）
// --------------------------------------------------------------------------------------

#[test]
fn p7_diagnostic_ontology_enum_labels_are_locked() {
    // §7.2 十种任务类型逐字，`CPU_PROFILING` 与 `WALL_CLOCK_PROFILING` 不合并
    // （计划 O6：两者数据源与开销画像完全不同，合成一项等于把两份画像压成一个数字）。
    locked!(
        "DiagnosticType",
        DiagnosticType::Unknown,
        &DiagnosticType::ALL,
        &DiagnosticType::SPEC_TAGS,
        [
            "METRICS_OBSERVATION",
            "THREAD_SNAPSHOT",
            "CPU_PROFILING",
            "WALL_CLOCK_PROFILING",
            "JFR_RECORDING",
            "LOCK_DIAGNOSIS",
            "ALLOCATION_PROFILING",
            "METHOD_TRACING",
            "HEAP_DUMP",
            "COMPOSITE_DIAGNOSIS"
        ],
        "JPA-05-001 §7.2"
    );
    // §7.4 状态定义十三行。SPEC（13）与 ALL（14）分两个常量，是为了让「规范定义了
    // 哪 13 态」这条可追溯陈述不被读侧兜底位污染——基数写成 14 就失去对照意义。
    locked!(
        "DiagnosticPhase",
        DiagnosticPhase::Unknown,
        &DiagnosticPhase::ALL,
        &DiagnosticPhase::SPEC_TAGS,
        [
            "CREATED",
            "VALIDATING",
            "WAITING_AUTHORIZATION",
            "READY",
            "RUNNING",
            "COLLECTING",
            "STOPPING",
            "FINALIZING",
            "SUCCEEDED",
            "PARTIAL",
            "FAILED",
            "REJECTED",
            "CANCELLED"
        ],
        "JPA-05-001 §7.4"
    );
    locked!(
        "CancelReason",
        CancelReason::Unknown,
        &CancelReason::ALL,
        &CancelReason::SPEC_TAGS,
        [
            "USER_REQUESTED",
            "TIMED_OUT",
            "BUDGET_EXCEEDED",
            "IDENTITY_CHANGED",
            "SECURITY_POLICY",
            "COLLECTOR_FAULT"
        ],
        "JPA-05-001 §7.6 六条（原文中文，标签由本层定名）"
    );
    locked!(
        "ImpactSeverity",
        ImpactSeverity::Unknown,
        &ImpactSeverity::ALL,
        &ImpactSeverity::SPEC_TAGS,
        ["NEGLIGIBLE", "LOW", "MODERATE", "HIGH", "SEVERE"],
        "JPA-05-001 §4.8 + JPA-03-004 §5.5"
    );

    // SPEC 与 ALL 的关系：Unknown 只在 ALL 里，SPEC_TAGS 逐字等于 §7.4 表格顺序。
    assert_eq!(DiagnosticPhase::SPEC.len(), 13, "§7.4 是十三行");
    assert_eq!(DiagnosticPhase::ALL.len(), 14, "含一个读侧兜底");
    assert!(
        !DiagnosticPhase::SPEC.contains(&DiagnosticPhase::Unknown),
        "读侧兜底位混进规范列举，会让「状态名写错的历史数据」被当成一个合法状态"
    );
    let spec_labels: Vec<&str> = DiagnosticPhase::SPEC.iter().map(|p| p.label()).collect();
    assert_eq!(
        spec_labels,
        DiagnosticPhase::SPEC_TAGS.to_vec(),
        "SPEC 变体表与 SPEC_TAGS 必须同源同序，否则两把尺子会各自漂移"
    );

    // 终态五个（§7.3 里带 `--> [*]` 的那五行）。Unknown 不是终态：它是「读不出来」，
    // 把它算成终态会让状态机以为历史数据已经收敛。
    assert_eq!(
        DiagnosticPhase::ALL
            .iter()
            .filter(|phase| phase.is_terminal())
            .count(),
        5,
        "§7.3 的终态是 SUCCEEDED/PARTIAL/FAILED/REJECTED/CANCELLED"
    );
    // PARTIAL 唯一，且必须能与既有 Partial Result 口径对齐（P6 `confidence_limit`）。
    assert_eq!(
        DiagnosticPhase::ALL
            .iter()
            .filter(|phase| phase.is_partial())
            .count(),
        1,
        "「部分成功」只有一档，多一档就是第二套部分成功语义"
    );
    // 非人为取消五条（§7.6 里除用户取消之外的四条 + 兜底不算）。
    assert_eq!(
        CancelReason::ALL
            .iter()
            .filter(|reason| reason.is_unilateral())
            .count(),
        5,
        "§7.6 六条里除 USER_REQUESTED 外都是单方面取消，Unknown 也须排除"
    );
    // 高影响两档必须先授权（§4.8）；Heap Dump 与 JFR 是唯一产生落盘文件的两类。
    assert_eq!(
        ImpactSeverity::ALL
            .iter()
            .filter(|severity| severity.requires_prior_authorization())
            .count(),
        2,
        "HIGH 与 SEVERE 是 §4.8 的「先授权后执行」集合"
    );
    assert_eq!(
        DiagnosticType::ALL
            .iter()
            .filter(|kind| kind.produces_file_artifact())
            .count(),
        2,
        "只有 JFR 录制与 Heap Dump 需要产物落盘（§7.2 + WP-P7-010）"
    );
}

// --------------------------------------------------------------------------------------
// P7 §Stage 2 —— ADR-008 投影不变量 I2 / I3 / I4（计划 §0.2 冲突 3 的落码面）
// --------------------------------------------------------------------------------------

/// ADR-008 **I2**（七态标签像集恰为 §16.4 七值）+ **I3**（49 组合逐格有定义）。
///
/// 本用例里的 `EXPECTED_GRADES` 是**从 ADR-008 §5.2 表 1 独立誊写**的第二份陈述，
/// 而不是 `SupportGrade::GRADE_TABLE` 的别名——两者的分工与 `SPEC_TAGS` 与 `label()`
/// 完全相同：代码侧是定义，测试侧是契约，改一侧必然让另一侧判红。誊写依据逐行注明，
/// 其中 24 格属于 D-120 的外推（ADR 表 1 字面只覆盖 25 格）。
#[test]
fn support_grade_all_is_five_and_report_labels_reach_exactly_seven() {
    counted!("SupportGrade", &SupportGrade::ALL, 5, "ADR-008 §5.1");
    check_listed(
        "SupportGrade",
        &SupportGrade::ALL,
        &SupportGrade::SPEC_TAGS,
        SupportGrade::Unknown,
        5,
        "JPA-09-004 §16.4 五档支持度",
    );
    check_listed(
        "CapabilityReportLabel",
        &CapabilityReportLabel::ALL,
        &CapabilityReportLabel::SPEC_TAGS,
        CapabilityReportLabel::Unknown,
        7,
        "JPA-09-004 §16.4 七态",
    );
    // 定义域基数：两张索引表都必须满填，否则「49 格」这个说法本身就不成立。
    counted!("CapabilityState", &CapabilityState::ALL, 7, "ADR-003 D3");
    counted!(
        "UnavailableReason",
        &UnavailableReason::ALL,
        7,
        "ADR-008 §5.2 列序"
    );
    assert_eq!(
        UnavailableReason::REASONS.len() + 1,
        UnavailableReason::ALL.len(),
        "ALL 与 REASONS 的差必须是 NotApplicable 一项（ADR-003 D6 的六类真实原因）"
    );

    /// 行序 = `CapabilityState::ALL`（Unknown, Unavailable, Conflicted, UserProvided,
    /// Inferred, Observed, Verified）；列序 = `UnavailableReason::ALL`
    /// （NotSupported, PermissionDenied, DisabledByTarget, ServiceNotRunning,
    /// ProbeFailed, OutOfScope, NotApplicable）。
    use SupportGrade::{NotDetected, PartiallySupported, Supported, Unknown, Unsupported};
    const U: SupportGrade = Unknown;
    const EXPECTED_GRADES: [[SupportGrade; 7]; 7] = [
        // UNKNOWN：§5.2「任意 reason → UNKNOWN」
        [U, U, U, U, U, U, U],
        // UNAVAILABLE：§5.2 逐条点名六格（ProbeFailed 落 UNKNOWN 是第 6 行的结论）
        [
            Unsupported,
            NotDetected,
            NotDetected,
            NotDetected,
            NotDetected,
            U,
            U,
        ],
        // CONFLICTED：§5.2「任意 reason → UNKNOWN」
        [U, U, U, U, U, U, U],
        // USER_PROVIDED：§5.2 只定义 None → PARTIALLY_SUPPORTED，其余属 D-120 外推
        [U, U, U, U, U, U, PartiallySupported],
        // INFERRED：同上
        [U, U, U, U, U, U, PartiallySupported],
        // OBSERVED：§5.2 None → SUPPORTED，其余 D-120 外推
        [U, U, U, U, U, U, Supported],
        // VERIFIED：同上
        [U, U, U, U, U, U, Supported],
    ];

    // I3：49 格逐格点名。禁止 unreachable!() / `_ => {}`——`project` 是查表而不是分支，
    // 因此这里的等值比对同时验了「定义完整」与「取值正确」两件事。
    let mut cells = 0usize;
    let mut label_image: Vec<CapabilityReportLabel> = Vec::new();
    for (row, state) in CapabilityState::ALL.iter().enumerate() {
        for (column, reason) in UnavailableReason::ALL.iter().enumerate() {
            cells += 1;
            assert_eq!(
                SupportGrade::project(*state, Some(*reason)),
                EXPECTED_GRADES[row][column],
                "ADR-008 §5.2 表 1 的 ({state:?}, {reason:?}) 格被改动：\
                 改投影表必须同时改 ADR 与本用例，否则 PoC 报告的七态表会静默换义"
            );
            let label = CapabilityReportLabel::resolve(*state, Some(*reason));
            if !label_image.contains(&label) {
                label_image.push(label);
            }
        }
    }
    assert_eq!(cells, 49, "定义域必须是 7 × 7 = 49 格");
    assert_eq!(
        CapabilityState::ALL.len() * UnavailableReason::ALL.len(),
        SupportGrade::GRADE_TABLE.len() * 7,
        "GRADE_TABLE 的形状与定义域不符"
    );

    // I2：像集恰为 §16.4 七值，不多不少。
    assert_eq!(
        label_image.len(),
        7,
        "标签像集基数变化：{label_image:?}（§16.4 只有七态，第八个标签无处安放）"
    );
    for label in CapabilityReportLabel::ALL {
        assert!(
            label_image.contains(&label),
            "§16.4 的标签 {label:?} 在 49 格里不可达，POC-13 报告将无法输出该态"
        );
    }
    // 标签集合与 serde 标签同源：报告生成侧直接取 `label()`，不得另拼字符串。
    for label in CapabilityReportLabel::ALL {
        assert!(
            CapabilityReportLabel::SPEC_TAGS.contains(&label.label()),
            "{label:?} 的规范标签不在 §16.4 词表内"
        );
    }
    // SUPPORTED 必然无原因（I5 的类型面前提）：表 1 里 grade=SUPPORTED 的行，
    // 其 reason 列只能是 NotApplicable（即 None 归一后的形态）。
    for (row, state) in CapabilityState::ALL.iter().enumerate() {
        for (column, reason) in UnavailableReason::ALL.iter().enumerate() {
            if EXPECTED_GRADES[row][column] == Supported {
                assert_eq!(
                    reason,
                    &UnavailableReason::NotApplicable,
                    "{state:?} + {reason:?} 被投影成 SUPPORTED，违反 ADR-008 I5"
                );
            }
        }
    }
    // `is_collectable` 只认 SUPPORTED：把 PARTIALLY_SUPPORTED 并进「可以采」会让推断类
    // 结论获得与直接证据同等的待遇（ADR-008 §5.1 对该档的可读结论是「强度不足」）。
    assert_eq!(
        SupportGrade::ALL
            .iter()
            .filter(|grade| grade.is_collectable())
            .count(),
        1,
        "只有 SUPPORTED 可以采"
    );
}

/// ADR-008 **I4**：「未探测」与「探测后不可得」不得被投影抹平。
///
/// 这条为什么值得单独立一个用例而不是塞进上面那条：它是 `JPA-05-001 §4.8`
/// 「不得把没做的事说成做不了」在能力档案里的机械面。两个构造函数的
/// `(state, reason)` 组合必须先在测试里钉死，再断言标签不同——只断标签不同
/// 的话，有人把 `unprobed()` 的原因改成 `ProbeFailed` 也能通过。
#[test]
fn unprobed_and_probe_failed_are_distinct_labels() {
    // 1) 构造函数 → (state, reason) 的对应关系。
    let never_probed: ProbeValue<u64> = ProbeValue::unprobed("poc-13/attach");
    assert_eq!(never_probed.state, CapabilityState::Unknown);
    assert_eq!(never_probed.reason, Some(UnavailableReason::OutOfScope));
    let probe_failed: ProbeValue<u64> = ProbeValue::absent(
        CapabilityState::Unavailable,
        UnavailableReason::ProbeFailed,
        "poc-13/attach",
        "探针执行但无返回",
    );
    assert_eq!(probe_failed.state, CapabilityState::Unavailable);
    assert_eq!(probe_failed.reason, Some(UnavailableReason::ProbeFailed));

    // 2) 两格在表 1 里落到**不同**的支持度（NotDetected vs Unknown）。
    assert_ne!(
        SupportGrade::project(never_probed.state, never_probed.reason),
        SupportGrade::project(probe_failed.state, probe_failed.reason),
        "未探测与探测失败被投影成同一支持度，§4.8 的披露义务就失去了承载"
    );

    // 3) 再落到**不同**的 §16.4 标签。
    let unprobed_entry = CapabilityEntry::blocked(
        CapabilityKind::Attach,
        CapabilityState::Unknown,
        UnavailableReason::OutOfScope,
        "本轮未跑探针",
        "无证据",
    );
    let failed_entry = CapabilityEntry::blocked(
        CapabilityKind::Attach,
        CapabilityState::Unavailable,
        UnavailableReason::ProbeFailed,
        "探针执行但失败",
        "超时",
    );
    assert_eq!(
        unprobed_entry.report_label(),
        CapabilityReportLabel::NotDetected,
        "未探测必须落 NOT_DETECTED（§16.4 的「本轮未探测到，换环境可能拿到」）"
    );
    assert_eq!(
        failed_entry.report_label(),
        CapabilityReportLabel::Unknown,
        "探测失败不得被写成 UNAVAILABLE——那是「目标主动禁用/服务未运行」的专用标签"
    );
    assert_ne!(
        unprobed_entry.report_label(),
        failed_entry.report_label(),
        "ADR-008 I4 被破坏：两种缺口在 POC-13 报告里会印成同一行"
    );
    // `availability()` 是三态而不是布尔：未探测给 None（尚无结论），探测失败给
    // Some(false)（有「拿不到」的结论）。两者已经可区分，但 §16.4 要的七态无法
    // 由三态承载——PERMISSION_DENIED / UNAVAILABLE / NOT_DETECTED 在三态里全同一格，
    // 这正是 D-106 选「投影」而不是「复用」的理由。
    assert_eq!(never_probed.availability(), None);
    assert_eq!(probe_failed.availability(), Some(false));

    // 4) 档案侧：缺项与「探了说不覆盖」也必须可区分（`support_grade` 返回 None  vs Some）。
    let profile = CapabilityProfile {
        entries: vec![unprobed_entry],
        ..CapabilityProfile::for_instance(jpa_domain::kernel::JvmInstanceId::new(), None)
    };
    assert_eq!(
        profile.support_grade(CapabilityKind::Attach),
        Some(SupportGrade::Unknown),
        "有记录时不得返回 None"
    );
    assert_eq!(
        profile.support_grade(CapabilityKind::HeapDump),
        None,
        "档案缺项返回 None：把缺项读成 UNKNOWN 就是「忘了探」被说成「探了说不知道」"
    );
}

// --------------------------------------------------------------------------------------
// P7 §Stage 2 —— 能力档案的探测臂清单（计划 O2 第 3 条 + Stage 5 的逐臂核对）
// --------------------------------------------------------------------------------------

#[test]
fn poc_13_probe_inventory_is_derived_and_bounded() {
    counted!("CapabilityKind", &CapabilityKind::ALL, 16, "ADR-003 D4");
    assert_eq!(
        CapabilityKind::POC13_PROBED.len(),
        13,
        "POC-13 逐臂核对的覆盖面是 16 项里需要存活目标的 13 项"
    );
    // 名单由谓词筛出，不是手写：新增能力项时只需回答 requires_live_target()。
    let derived = CapabilityKind::ALL
        .iter()
        .filter(|kind| kind.requires_live_target())
        .count();
    assert_eq!(
        derived,
        CapabilityKind::POC13_PROBED.len(),
        "POC13_PROBED 与 requires_live_target() 的筛选结果不再一致（D-106 的机械判据失效）"
    );
    for kind in CapabilityKind::POC13_PROBED {
        assert!(
            CapabilityKind::ALL.contains(&kind),
            "POC-13 探测项 {kind:?} 不在 CapabilityKind 全集内"
        );
        assert!(
            kind.requires_live_target(),
            "POC-13 收录了不需要存活目标的能力 {kind:?}，报告会出现无实验对象的臂"
        );
    }
    // 三项不依赖目标存活的能力（JFR 流解析 / 宿主 CPU 容量 / GC 日志）不得被
    // POC-13 的在线臂冒充：它们属于 P3 解析面与离线来源，写进在线报告会越权。
    for excluded in [
        CapabilityKind::JfrStream,
        CapabilityKind::HostCpuCapacity,
        CapabilityKind::GcLog,
    ] {
        assert!(
            !CapabilityKind::POC13_PROBED.contains(&excluded),
            "{excluded:?} 的结论不依赖目标 JVM 存活，不属于 POC-13 的在线臂"
        );
    }
    // POC-02 已实测的九项与 POC-13 的 13 项**不是包含关系**，而是「需要存活目标」
    // 的那几项必须仍在名单里：POC-02 的 `HostCpuCapacity` 是离线测量宿主能力，
    // 不依赖目标 JVM，因而不在 POC-13 的在线臂里——这是**正确的缺席**而不是漏项。
    // 把关系写成「POC02 ⊆ POC13」会当场判红，因此这里逐臂按谓词分支断言。
    let mut carried = 0usize;
    for kind in CapabilityKind::POC02_PROBED {
        if kind.requires_live_target() {
            assert!(
                CapabilityKind::POC13_PROBED.contains(&kind),
                "POC-02 已实测且需存活目标的 {kind:?} 从 POC-13 名单里消失了，\
                 历史证据的覆盖面被缩小"
            );
            carried += 1;
        } else {
            assert!(
                !CapabilityKind::POC13_PROBED.contains(&kind),
                "{kind:?} 不需要存活目标，不得被当作 POC-13 的在线臂"
            );
        }
    }
    assert_eq!(
        carried, 8,
        "POC-02 的九项里有八项需存活目标，它们同时是 POC-13 的回归锚点"
    );
}

// ---------------------------------------------------------------------------
// P8（WP-P8-001~010）：异常检测与根因分析本体 12 枚枚举
// JPA-04-011 §6/§7.3/§8/§21 + JPA-04-012 §6.3/§6.4/§6.5/§16.2/§21.2
// ---------------------------------------------------------------------------

/// 标签往返 + 唯一性的公共骨架（P8 族）。
fn assert_label_contract<T>(variants: &[T], labels: &[&'static str], serde_names: &[String])
where
    T: Copy + PartialEq + std::fmt::Debug + serde::de::DeserializeOwned,
{
    assert_eq!(
        variants.len(),
        labels.len(),
        "取值表与标签表长度不一致（新增/删除变体未同步契约）"
    );
    let unique: std::collections::BTreeSet<&str> = labels.iter().copied().collect();
    assert_eq!(
        unique.len(),
        labels.len(),
        "持久化标签重复：{:?}，storage 的 ENUM 取值域会失去唯一映射",
        labels
    );
    for (variant, label) in variants.iter().copied().zip(labels) {
        let name = serde_names.iter().find(|name| name == label);
        let Some(name) = name else {
            panic!("{variant:?} 的字面值 {label} 不在 serde 投影里，磁盘标签与 label() 已分叉");
        };
        let back: T = serde_json::from_str(&format!("\"{name}\"")).unwrap();
        assert_eq!(back, variant, "{label} 反序列化没有回到原变体");
    }
}

/// JPA-04-011 §6 异常类型十字。
#[test]
fn wp_p8_004_anomaly_type_has_ten_labels() {
    use jpa_domain::anomaly::AnomalyType;
    let all = AnomalyType::ALL;
    let labels: Vec<&str> = all.iter().map(|kind| kind.label()).collect();
    let serde_names: Vec<String> = all
        .iter()
        .map(|kind| {
            serde_json::to_string(kind)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&all, &labels, &serde_names);
    assert_eq!(labels.len(), 10, "JPA-04-011 §6 的异常类型是十字，不多不少");
    // 语义锚点：REGRESSION 是「两态比较」专用类型，NOT_COMPARABLE 硬门靠它触发。
    assert_eq!(AnomalyType::Regression.label(), "REGRESSION_ANOMALY");
    assert_eq!(AnomalyType::Latency.label(), "LATENCY_ANOMALY");
}

/// JPA-04-011 §6.5 生命周期六态 + `#[serde(other)]` 兜底位不入名单。
#[test]
fn wp_p8_004_anomaly_state_has_six_recorded_and_one_fallback() {
    use jpa_domain::anomaly::AnomalyState;
    let all = AnomalyState::ALL;
    let labels: Vec<&str> = all.iter().map(|state| state.label()).collect();
    let serde_names: Vec<String> = all
        .iter()
        .map(|state| {
            serde_json::to_string(state)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&all, &labels, &serde_names);
    assert_eq!(labels.len(), 6);
    assert_eq!(AnomalyState::Unknown.label(), "UNKNOWN");
    // 未记录态不得拥有可写出的字面值：`UNKNOWN` 只能由未知字符串反序列化得到。
    let recovered: AnomalyState = serde_json::from_str("\"SOMETHING_FUTURE\"").unwrap();
    assert_eq!(recovered, AnomalyState::Unknown);
    assert!(
        !all.contains(&AnomalyState::Unknown),
        "兜底态出现在名单里，等于给磁盘开了一个合法的 UNKNOWN 写入面"
    );
}

/// JPA-04-011 §7.3/§8/§9.4/§16 期望区间来源六种。
#[test]
fn wp_p8_003_expected_source_has_six_and_two_are_sample_free() {
    use jpa_domain::anomaly::ExpectedSource;
    let all = ExpectedSource::ALL;
    let labels: Vec<&str> = all.iter().map(|source| source.label()).collect();
    let serde_names: Vec<String> = all
        .iter()
        .map(|source| {
            serde_json::to_string(source)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&all, &labels, &serde_names);
    assert_eq!(labels.len(), 6);
    // 只有静态规则与黄金基线不需要样本；其余四种缺样本必须判 NOT_ENOUGH_SAMPLES。
    let sample_free: Vec<ExpectedSource> = all
        .iter()
        .copied()
        .filter(|source| !source.requires_observations())
        .collect();
    assert_eq!(
        sample_free,
        vec![ExpectedSource::StaticRule, ExpectedSource::GoldenBaseline],
        "免样本来源被扩了，基线不足时就会假装有一条期望带（R-77 的入口）"
    );
}

/// JPA-04-012 §6.3 假设态八态 + 兜底位。
#[test]
fn wp_p8_010_hypothesis_status_has_eight_and_rejected_is_a_hypothesis_state() {
    use jpa_domain::root_cause::HypothesisStatus;
    let all = HypothesisStatus::ALL;
    let labels: Vec<&str> = all.iter().map(|status| status.label()).collect();
    let serde_names: Vec<String> = all
        .iter()
        .map(|status| {
            serde_json::to_string(status)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&all, &labels, &serde_names);
    assert_eq!(labels.len(), 8);
    // **C1/D-256**：REJECTED 只存在于假设态，结论态里没有第二份（见下一条用例）。
    assert!(
        labels.contains(&"REJECTED"),
        "REJECTED 是假设态（§6.3），从名单里消失就等于把否决路径删了"
    );
}

/// **C1/D-256 的核心拦截**：结论词表唯一，六态取 `JPA-04-012 §16.2` 逐字面值。
#[test]
fn wp_p8_010_conclusion_lexicon_has_exactly_one_source() {
    use jpa_domain::root_cause::ConclusionStatus;
    let all = ConclusionStatus::ALL;
    let labels: Vec<&str> = all.iter().map(|status| status.label()).collect();
    let serde_names: Vec<String> = all
        .iter()
        .map(|status| {
            serde_json::to_string(status)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&all, &labels, &serde_names);
    assert_eq!(
        labels,
        vec![
            "CONFIRMED",
            "STRONGLY_SUPPORTED",
            "PROBABLE",
            "POSSIBLE",
            "INCONCLUSIVE",
            "UNDETERMINED",
        ],
        "JPA-04-012 §16.2 是结论态的唯一词表出处；JPA-09-005 §4.9 的 \
         UNKNOWN 由 UNDETERMINED + InconclusiveReason::UnknownState 承载、\
         REJECTED 属假设态，两者都不得在结论态里复制一份（D-256）"
    );
}

/// **C1/D-256 的另一半**：未记录兜底位与 `JPA-09-005 §4.9` 的 `UNKNOWN` 撞同一个字面值。
///
/// 引擎写侧只产 §16.2 六态，因此库里出现 `UNKNOWN` 只可能是外来写入。该用例把
/// 这条推理链钉成断言（口径全文见 `JPA-ADR-009` §5.1 / §7），避免收口轮把
/// 「读到 UNKNOWN」误读成「本引擎承认自己不知道」。
#[test]
fn wp_p8_010_the_unrecorded_fallback_reads_the_section_49_unknown_word() {
    use jpa_domain::root_cause::ConclusionStatus;
    // 兜底位的字面值正是 §4.9 独有的那个词。
    assert_eq!(ConclusionStatus::Unknown.label(), "UNKNOWN");
    // 而本引擎表达「无法识别可靠根因」用的是 §16.2 的 UNDETERMINED，两者不等。
    assert_ne!(ConclusionStatus::Undetermined.label(), "UNKNOWN");
    // 外来 `UNKNOWN` 串必须被读成兜底位而不是报错（旧库 / 他工具写的行要打得开）。
    let foreign: ConclusionStatus = serde_json::from_str("\"UNKNOWN\"").unwrap();
    assert_eq!(foreign, ConclusionStatus::Unknown);
    // 但它绝不能进 `ALL`：否则「六态」变七态，C1 禁止的第二套事实就此成立。
    assert!(!ConclusionStatus::ALL.contains(&ConclusionStatus::Unknown));
    // 兜底位既不「给出结论」也不可行动 —— 与 INCONCLUSIVE / UNDETERMINED 同侧。
    assert!(!foreign.is_conclusive());
    assert!(!foreign.is_actionable());
}

/// JPA-04-012 §6.4 六族十八叶；§6.5 六来源里 HistoricalCase 显式不支持（**C8**）。
#[test]
fn wp_p8_008_hypothesis_family_has_six_and_eighteen_leaves() {
    use jpa_domain::root_cause::{HypothesisFamily, HypothesisOrigin, RootCauseHypothesis};
    assert_eq!(HypothesisFamily::ALL.len(), 6);
    let leaf_total: usize = HypothesisFamily::ALL
        .iter()
        .map(|family| family.leaves().len())
        .sum();
    assert_eq!(leaf_total, 18, "§6.4 的假设树是六族 × 三叶 = 十八叶");
    for family in HypothesisFamily::ALL {
        assert_eq!(family.leaves().len(), 3, "{family:?} 不是三叶");
        for leaf in family.leaves() {
            assert!(
                RootCauseHypothesis::leaf_belongs_to_family(family, leaf),
                "{leaf} 声称属于 {family:?} 却没通过自身校验"
            );
        }
    }
    // 跨族标签不得重复（否则 ranking 的 tie-break 键会撞）。
    let all_leaves: Vec<&str> = HypothesisFamily::ALL
        .iter()
        .flat_map(|family| family.leaves().iter().copied())
        .collect();
    let unique: std::collections::BTreeSet<&str> = all_leaves.iter().copied().collect();
    assert_eq!(unique.len(), 18, "十八叶里有重名，叶名不能当身份键");

    assert_eq!(HypothesisOrigin::ALL.len(), 6);
    let unsupported: Vec<HypothesisOrigin> = HypothesisOrigin::ALL
        .iter()
        .copied()
        .filter(|origin| !origin.is_supported())
        .collect();
    assert_eq!(
        unsupported,
        vec![HypothesisOrigin::HistoricalCase],
        "**C8** 只裁掉「历史案例检索」一种生成方式；扩面必须先改 ADR-009"
    );
}

/// JPA-04-012 §7.2 证据关系七类 + §4.6 上下文四态与十三维。
#[test]
fn wp_p8_008_evidence_relation_and_context_cardinality() {
    use jpa_domain::root_cause::{ContextCompleteness, EvidenceRelationKind};
    let kinds = EvidenceRelationKind::ALL;
    let labels: Vec<&str> = kinds.iter().map(|kind| kind.label()).collect();
    let serde_names: Vec<String> = kinds
        .iter()
        .map(|kind| {
            serde_json::to_string(kind)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&kinds, &labels, &serde_names);
    assert_eq!(
        labels.len(),
        7,
        "§7.2 的 evidence_relation 是七类（N:N 的新表按此建 CHECK）"
    );
    assert_eq!(ContextCompleteness::ALL.len(), 4);
    assert_eq!(
        ContextCompleteness::CONTEXT_DIMENSIONS,
        13,
        "§4.1 的诊断上下文字段数是唯一计数出处，改它必须同步 §4.6 的定级算法"
    );
    // INSUFFICIENT 封顶 PROBABLE 是结论构造期不变量，这里钉住档位序（越大越弱）。
    assert!(ContextCompleteness::Complete < ContextCompleteness::Insufficient);
}

/// JPA-04-012 §21.6 会话五态 + §17 范围槽位二态 + 指纹两态分量。
#[test]
fn wp_p8_011_session_and_scope_slots_are_locked() {
    use jpa_domain::fingerprint::FingerprintSlot;
    use jpa_domain::root_cause::{ScopeSlot, SessionStatus};
    let all = SessionStatus::ALL;
    let labels: Vec<&str> = all.iter().map(|status| status.label()).collect();
    let serde_names: Vec<String> = all
        .iter()
        .map(|status| {
            serde_json::to_string(status)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&all, &labels, &serde_names);
    assert_eq!(
        labels.len(),
        5,
        "§21.6 会话态是五态，Unknown 是兜底不入名单"
    );
    // 范围槽位只有「已声明 / 未声明」二态，且未声明必须显示 UNKNOWN（R-82）。
    assert_eq!(ScopeSlot::Unstated.display(), "UNKNOWN");
    assert!(ScopeSlot::Stated("ALL".into()).claims_universal_applicability());
    assert!(!ScopeSlot::Stated("prod-cn-1".into()).claims_universal_applicability());
    // FingerprintSlot 是带值二态：Known / Unknown，缺失也进 canonical 串（C3 第 3 条）。
    assert_eq!(
        FingerprintSlot::Unknown(" no docker ".into()).canonical(),
        "UNKNOWN:no docker"
    );
    assert_ne!(
        FingerprintSlot::Known("17.0.9".into()),
        FingerprintSlot::Unknown("17.0.9".into()),
        "「没采到」与「采到」必须可区分，否则指纹哈希会把缺失当成值"
    );
}

/// **C3** 指纹是投影不是第二套环境模型：参与字段清单与 recipe 字面值钉死。
#[test]
fn wp_p8_001_002_fingerprint_recipes_are_participating_field_lists_not_new_entities() {
    use jpa_domain::fingerprint::{EnvironmentFingerprint, WorkloadClass, WorkloadFingerprint};
    assert_eq!(
        EnvironmentFingerprint::PARTICIPATING_FIELDS.len(),
        12,
        "环境指纹的参与字段清单进 ADR-009，改动即改契约"
    );
    assert_eq!(
        EnvironmentFingerprint::RECIPE,
        "env-fingerprint/v1+fnv1a64+12fields",
        "recipe 串自带字段数，与清单长度不一致时必须同时改两处"
    );
    assert_eq!(WorkloadFingerprint::ISOLATION_DIMENSIONS.len(), 7);
    assert_eq!(
        WorkloadFingerprint::RECIPE,
        "workload-fingerprint/v1+fnv1a64+7dimensions"
    );
    let env: std::collections::BTreeSet<&str> = EnvironmentFingerprint::PARTICIPATING_FIELDS
        .iter()
        .copied()
        .collect();
    assert_eq!(
        env.len(),
        12,
        "环境指纹参与字段有重复，canonical 串会出现同名两写"
    );
    let workload: std::collections::BTreeSet<&str> = WorkloadFingerprint::ISOLATION_DIMENSIONS
        .iter()
        .copied()
        .collect();
    assert_eq!(workload.len(), 7, "工作负载隔离维度有重复");
    // 指纹**不得**是独立领域实体：它没有 id 字段，也不出现在 ENTITY 标签表里（C3）。
    assert!(
        !env.iter()
            .any(|field| *field == "id" || *field == "entity_id"),
        "参与字段清单里出现了身份列，指纹正在被建成第二套实体（C3 禁令）"
    );
    let classes = WorkloadClass::ALL;
    let labels: Vec<&str> = classes.iter().map(|class| class.label()).collect();
    let serde_names: Vec<String> = classes
        .iter()
        .map(|class| {
            serde_json::to_string(class)
                .unwrap()
                .trim_matches('"')
                .to_string()
        })
        .collect();
    assert_label_contract(&classes, &labels, &serde_names);
    assert_eq!(labels.len(), 6);
    assert!(!WorkloadClass::Unknown.is_actionable());
}

/// JPA-04-012 §6.2 假设字段清单（含本仓为可追溯性补的三项 = 18）。
#[test]
fn wp_p8_008_hypothesis_field_names_are_eighteen() {
    use jpa_domain::root_cause::RootCauseHypothesis;
    assert_eq!(
        RootCauseHypothesis::FIELD_NAMES.len(),
        18,
        "§6.2 十三项 + origin / validation_method / session_id 三补项 = 18，\
         storage 加列须逐一对账（session_id 的理由见 **D-272**）"
    );
    let unique: std::collections::BTreeSet<&str> =
        RootCauseHypothesis::FIELD_NAMES.iter().copied().collect();
    assert_eq!(unique.len(), 18);
    // `session_id` 必须在清单里：它是「假设属于哪次诊断」的唯一库层路径，
    // 少了它 C4 的复用裁定就不成立（新表被禁用，关系却无处存）。
    assert!(RootCauseHypothesis::FIELD_NAMES.contains(&"session_id"));
}

/// §21.4 的验证计划投影：十列提升 + 十二字段，且主键派生幂等。
///
/// 这条用例是 `data-access` 侧列名对账的 domain 半边：`COLUMN_NAMES` 写错一个
/// 名字，集成测试会在 `declared_columns` 上判红；而字段数与列数各自钉住，
/// 是为了防止「新增一个字段而忘记落列」退化成静默的 `metadata_json` 堆置。
#[test]
fn wp_p8_011_verification_plan_projection_is_ten_columns_and_twelve_fields() {
    use jpa_domain::root_cause::VerificationPlanRecord;
    assert_eq!(VerificationPlanRecord::COLUMN_NAMES.len(), 10);
    assert_eq!(VerificationPlanRecord::FIELD_NAMES.len(), 12);
    let unique: std::collections::BTreeSet<&str> = VerificationPlanRecord::FIELD_NAMES
        .iter()
        .copied()
        .collect();
    assert_eq!(unique.len(), 12, "字段名重复 = 同一事实两个名字");
    // 除主键与计划态外，每个字段都要有提升列（`steps`/`expected_observations`
    // 以 `_json` 后缀落列，是本仓既有约定）。
    for field in VerificationPlanRecord::FIELD_NAMES {
        if matches!(field, "id" | "plan_status") {
            continue;
        }
        let column = match field {
            "steps" => "steps_json",
            "expected_observations" => "expected_observations_json",
            other => other,
        };
        assert!(
            VerificationPlanRecord::COLUMN_NAMES.contains(&column),
            "字段 {field} 没有对应的提升列 {column}：它会只能活在 JSON 里"
        );
    }
    // 主键派生必须幂等：重跑诊断不得为同一假设造出第二行计划。
    assert_eq!(
        VerificationPlanRecord::derived_id("hyp-1"),
        VerificationPlanRecord::derived_id("hyp-1")
    );
    assert_eq!(VerificationPlanRecord::derived_id("hyp-1"), "plan:hyp-1");
}

// --------------------------------------------------------------------------------------
// JPA-01-013 §8/§9/§16/§22 —— P9 Agent 本体五枚枚举（WP-P9-001/002）
// --------------------------------------------------------------------------------------

/// P9 Stage 2 的五枚 Agent 枚举全部是**判定/词表登记**形态，一律走
/// [`check_strict`]：它们没有「外部来源先写了这个标签」的场景——意图由结构化
/// 请求携带（**O3** 不做自然语言解析）、自主等级由平台闸门授予（**O9**）、
/// 任务状态由本层推进（§22.2），所以兜底变体会把「一个从未出现过的档位」送进
/// 审批与审计链路。
#[test]
fn wp_p9_agent_five_enums_are_locked() {
    check_strict(
        "ContextTrust",
        &ContextTrust::ALL,
        &ContextTrust::SPEC_TAGS,
        5,
        "JPA-01-013 §9.3 五分法",
    );
    check_strict(
        "ContextSlot",
        &ContextSlot::ALL,
        &ContextSlot::SPEC_TAGS,
        6,
        "JPA-01-013 §9.1 六类投影",
    );
    check_strict(
        "IntentCategory",
        &IntentCategory::ALL,
        &IntentCategory::SPEC_TAGS,
        8,
        "JPA-01-013 §8 八类意图",
    );
    check_strict(
        "AutonomyLevel",
        &AutonomyLevel::ALL,
        &AutonomyLevel::SPEC_TAGS,
        5,
        "JPA-01-013 §16.1 A0~A4",
    );
    check_strict(
        "PlanStatus",
        &PlanStatus::ALL,
        &PlanStatus::SPEC_TAGS,
        12,
        "JPA-01-013 §22.1 十二态",
    );
}

/// §22.2 的状态图是一个**契约**而不是示意图：十二条状态的出边总数、四个终态、
/// 以及三条「看着合理但规范没给」的禁边，都在基数测试之外再钉一次。
///
/// 基数测试只管标签集，管不了边集；而 P9 真正会被绕过的是边——`RUNNING →
/// APPROVAL_PENDING` 一旦被补上，Agent 就能在执行中回头改审批口径（§10.4 末句
/// 「不得利用动态规划绕过原有审批边界」）。
#[test]
fn wp_p9_plan_status_edge_set_is_the_s22_2_diagram() {
    let total: usize = PlanStatus::ALL
        .iter()
        .map(|status| status.allowed_next().len())
        .sum();
    assert_eq!(total, 15, "§22.2 有 15 条状态间转移边");
    let terminal: Vec<PlanStatus> = PlanStatus::ALL
        .iter()
        .copied()
        .filter(|status| status.is_terminal())
        .collect();
    assert_eq!(
        terminal,
        vec![
            PlanStatus::Completed,
            PlanStatus::Failed,
            PlanStatus::Cancelled,
            PlanStatus::Timeout
        ]
    );
    assert!(!PlanStatus::Running.can_transition_to(PlanStatus::ApprovalPending));
    assert!(!PlanStatus::Created.can_transition_to(PlanStatus::Ready));
    assert!(!PlanStatus::Ready.can_transition_to(PlanStatus::ApprovalPending));
}
