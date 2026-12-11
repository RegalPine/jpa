//! 序列化契约测试（计划 §7 守护测试第 1 项）。
//!
//! 覆盖 JPA-02 全部**带 `schema_version` 的领域对象**（P2 的 28 类 + P5 内存/GC 本体的
//! 26 类 + P6 线程锁与关联契约的 16 类 + P7 指标与诊断本体的 6 类，对应 WP-P2-001~006、
//! WP-P5-001~006、WP-P6-004~012 与 WP-P7-005/007/010 的每一个工作包），逐条断言三件事：
//!
//! 1. **往返无损**：`from_json(to_json(v)) == v`。这是 `storage` 列式落库与
//!    `report` 渲染的共同前提——一旦某个字段被 `#[serde(skip)]` 或改名，
//!    历史数据集就会静默失真。
//! 2. **必带 `schema_version`**：序列化结果里必须出现该字段（JPA-02-012 §24.1
//!    「所有持久化对象必须携带 schema_version」）。缺字段的对象无法走 v0→v1 迁移。
//! 3. **未知字段不得致命**：往 JSON 里注入一个未来字段后仍必须可解析
//!    （前向兼容，JPA-02-012 §24.10 第 7 条）。任何 `deny_unknown_fields`
//!    的加入都会在这里失败，而不是在用户的旧数据集上报错。
//!
//! 另外对本层最容易写漏的两类枚举做标签级契约：SCREAMING_SNAKE_CASE 标签
//! 逐个可反序列化，且不被 `Unknown` 吞掉。

use jpa_domain::application::{Application, Deployment, DeploymentUnit};
use jpa_domain::class::{Class, ClassIdentity, ClassLoader};
use jpa_domain::environment::{
    Container, ContainerRuntime, EnvironmentSnapshot, Host, JdkDistribution, JvmImplementation,
    JvmImplementationKind, OsFamily, RuntimeConfiguration, RuntimeEnvironment, SnapshotType,
};
use jpa_domain::event::{
    AttributeValue, DataSourceRef, EventCategory, EventPayload, TraceableRef, UnifiedEvent,
};
use jpa_domain::finding::{Evidence, EvidenceType, Finding, FindingType, ProvenanceExt};
use jpa_domain::ids::{
    ApplicationId, ClassId, ClassLoaderId, ComparisonId, ContainerId, DeploymentId,
    DeploymentUnitId, EnvironmentSnapshotId, HostId, JdkDistributionId, JvmImplementationId,
    MethodId, MetricAggregateId, MetricId, ProcessId, ProfileId, ProfileSessionId,
    QualityAssessmentId, RecordingId, RelationId, RuntimeConfigurationId, RuntimeEnvironmentId,
    SampleId, StackId, ThreadId as DomainThreadId,
};
use jpa_domain::ids::{ContentionId, DeadlockId};
use jpa_domain::ids::{
    DominatorTreeId, GcCollectorId, GcCycleId, GcPauseId, GcPhaseId, GcReclamationId, GcRootId,
    GraphSnapshotId, HeapId, HeapSnapshotId, MemorySpaceId, ObjectRefId, ObjectReferenceId,
    RetainedSetId,
};
use jpa_domain::ids::{LockId, ThreadPoolId};
use jpa_domain::jvm::JvmInstance;
use jpa_domain::kernel::{
    Confidence, ConfidenceLevel, DataLocation, DataSourceId, Duration, EventId, EvidenceId,
    FindingId, JvmInstanceId, Provenance, QualityState, RawUnit, Severity, SourceKind,
    SourceMetadata, SpanId, TimeScale, Timestamp, TraceId, VersionComponent, VersionInfo,
};
use jpa_domain::memory::{
    ArrayInfo, ClassMetadata, EdgeOrigin, HeapOrganization, MemoryRegionKind,
    MemoryRegionObservation, MemorySpaceType, ObjectField, PathHop, PrimitiveElementType,
    ReferencePath, VirtualSuperRoot,
};
use jpa_domain::method::{Method, MethodIdentity};
use jpa_domain::metric::JVM_INSTANCE_ID_ATTRIBUTE;
use jpa_domain::prelude::*;
use jpa_domain::process::{Process, ProcessIdentity, ProcessState};
use jpa_domain::profile::{
    ComparabilityAssessment, ComparisonDimension, DifferenceValue, Frame, FrameType, IntervalKind,
    Normalization, NormalizationStrategy, Profile, ProfileBaseline, ProfileComparison,
    ProfileMetric, ProfileSession, ProfileType, Recording, Sample, SampleWeight, SamplingInterval,
    Stack, StackStatus, WeightSemantics, WeightUnit,
};
use jpa_domain::quality::{QualityAssessment, QualityReport};
use jpa_domain::relation::{
    CorrelationMetadata, CorrelationMethod, CorrelationType, EntityRef, EntityType,
};
use jpa_domain::temporal::{BoundaryType, EventTimeline, ObservationWindow, TimeOriginKind};
use jpa_domain::thread::{
    CauseVerdict, JavaThreadState, PoolExhaustionEvidence, PoolReuseConstraint, QueueBound,
    StarvationAssessment, StarvationCause, StarvationCauseAssessment, ThreadLifecycleEvent,
    ThreadLifecycleEventType, ThreadPool, ThreadPoolSnapshot, ThreadStateCensus,
};
use jpa_domain::thread::{Thread, ThreadType};
use jpa_domain::trace::{
    AsyncCarrierKind, AsyncContextLink, CorrelationEvidence, CorrelationStrategy, LogicalCallKind,
    LogicalCallRelation, SpanIdentity, SpanTaskRelation, ThreadExecutionContext,
};
use jpa_domain::trace::{Span, SpanKind, Trace, TraceIdentity};
use jpa_domain::{schema_version, SCHEMA_VERSION};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// 取一个绝对时间戳（毫秒精度，Unix 尺度）。
fn ts(value: i64) -> Timestamp {
    Timestamp::from_raw(
        value,
        RawUnit::Millisecond,
        jpa_domain::kernel::ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
    )
}

/// 取一个带完整五类版本的 `VersionInfo` 生成器替身。
fn version() -> VersionInfo {
    VersionInfo::new(VersionComponent::Schema, "1.0.0")
}

/// 本 crate 里所有「持久化对象」共同的契约：能拿到 `schema_version`。
///
/// 在测试侧定义而不是在 domain 里开一个 trait：domain 的 `schema_version`
/// 是**数据字段**而非行为，为它建 trait 会诱导实现者去写「版本比较逻辑」，
/// 而版本比较属 WP-P2-007 的 `storage` 迁移职责。
trait CarriesSchemaVersion {
    fn carried_schema_version(&self) -> &VersionInfo;
}

/// 契约 1 + 契约 3：往返无损 + 前向兼容。所有对象（含子对象）都必须满足。
fn assert_roundtrip<T>(value: &T, tag: &str) -> String
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_string(value).unwrap_or_else(|e| panic!("{tag} 序列化失败: {e}"));
    let back: T =
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("{tag} 反序列化失败: {e} -> {json}"));
    assert_eq!(value, &back, "{tag} serde 往返有损");

    // 前向兼容：注入一个未来字段后仍须可解析（不得 deny_unknown_fields）
    let injected = json.replacen('{', r#"{"future_field_from_v2":42,"#, 1);
    let evolved: T = serde_json::from_str(&injected)
        .unwrap_or_else(|e| panic!("{tag} 无法容忍未知字段（前向兼容断裂）: {e}"));
    assert_eq!(value, &evolved, "{tag} 未知字段改变了语义");
    json
}

/// 三项契约的统一起手式，用于**顶层持久化对象**（额外要求 `schema_version`）。
///
/// 子对象（`ObservationWindow`、`Stack`、`TraceIdentity`、`CorrelationMetadata` 等）
/// 不单独携带版本：它们总是作为顶层对象的一部分被写入，版本随父对象落地即可
/// ——给每条记录都塞一份版本串只会放大存储（JPA-02-012 §24.1 的主语是「持久化对象」）。
fn assert_contract<T>(value: &T, tag: &str)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = assert_roundtrip(value, tag);
    assert!(
        json.contains("\"schema_version\""),
        "{tag} 的序列化结果缺少 schema_version 字段: {json}"
    );
}

/// 只跑往返契约，用于子对象。
fn assert_child_roundtrip<T>(value: &T, tag: &str) -> String
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_roundtrip(value, tag)
}

/// 契约 2 的补充：携带的版本必须与本模型可读版本一致。
fn assert_version_readable<T: CarriesSchemaVersion + ?Sized>(value: &T, tag: &str) {
    let carried = value.carried_schema_version().raw();
    assert_eq!(
        carried, SCHEMA_VERSION,
        "{tag} 携带的 schema_version 非当前版本"
    );
    assert!(
        jpa_domain::is_readable(value.carried_schema_version()),
        "{tag} 自身版本号都不可读"
    );
}

// --------------------------------------------------------------------------------------
// WP-P2-001 身份对象（JPA-02-002 §5）
// --------------------------------------------------------------------------------------

impl CarriesSchemaVersion for Application {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Deployment {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for DeploymentUnit {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for JvmInstance {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Process {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Host {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Container {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for JdkDistribution {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for JvmImplementation {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for RuntimeEnvironment {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for RuntimeConfiguration {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for EnvironmentSnapshot {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}

#[test]
fn wp_p2_001_identity_objects_roundtrip() {
    let application = Application::manual(ApplicationId::new(), "order-service", ts(100));
    let deployment = Deployment::new(DeploymentId::new(), application.id, "prod-cn-east");
    let unit = DeploymentUnit::new(DeploymentUnitId::new(), deployment.id);

    assert_contract(&application, "Application");
    assert_contract(&deployment, "Deployment");
    assert_contract(&unit, "DeploymentUnit");
    for (tag, value) in [
        ("Application", &application as &dyn CarriesSchemaVersion),
        ("Deployment", &deployment),
        ("DeploymentUnit", &unit),
    ] {
        assert_version_readable(value, tag);
    }
}

#[test]
fn wp_p2_001_jvm_and_process_roundtrip() {
    let jvm = JvmInstance::new(JvmInstanceId::new());
    let identity = ProcessIdentity::new(HostId::new(), 4321, ts(1_700_000_000_000), None)
        .expect("PID 非零即可构造");
    let process = Process::new(ProcessId::new(), identity, ProcessState::Running);

    assert_contract(&jvm, "JvmInstance");
    assert_contract(&process, "Process");
    assert_version_readable(&jvm, "JvmInstance");
    assert_version_readable(&process, "Process");
}

#[test]
fn wp_p2_001_environment_objects_roundtrip() {
    let host = Host::new(HostId::new(), OsFamily::Linux);
    let container = Container::new(ContainerId::new(), ContainerRuntime::Docker);
    let jdk = JdkDistribution::new(JdkDistributionId::new());
    let jvm_impl =
        JvmImplementation::new(JvmImplementationId::new(), JvmImplementationKind::HotSpot);
    let configuration = RuntimeConfiguration::new(RuntimeConfigurationId::new());
    let environment = RuntimeEnvironment::new(RuntimeEnvironmentId::new());
    let snapshot = EnvironmentSnapshot::new(
        EnvironmentSnapshotId::new(),
        JvmInstanceId::new(),
        ts(200),
        SnapshotType::Startup,
    );

    assert_contract(&host, "Host");
    assert_contract(&container, "Container");
    assert_contract(&jdk, "JdkDistribution");
    assert_contract(&jvm_impl, "JvmImplementation");
    assert_contract(&configuration, "RuntimeConfiguration");
    assert_contract(&environment, "RuntimeEnvironment");
    assert_contract(&snapshot, "EnvironmentSnapshot");
    for (tag, value) in [
        ("Host", &host as &dyn CarriesSchemaVersion),
        ("Container", &container),
        ("JdkDistribution", &jdk),
        ("JvmImplementation", &jvm_impl),
        ("RuntimeConfiguration", &configuration),
        ("RuntimeEnvironment", &environment),
        ("EnvironmentSnapshot", &snapshot),
    ] {
        assert_version_readable(value, tag);
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-002 线程 / 类 / 方法（JPA-02-006、JPA-02-007）
// --------------------------------------------------------------------------------------

impl CarriesSchemaVersion for Thread {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Class {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for ClassLoader {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Method {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}

/// 一个加载器齐备的类身份（§3.1：类名本身不是身份）。
fn class_identity(jvm: JvmInstanceId) -> ClassIdentity {
    ClassIdentity {
        jvm_instance_id: jvm,
        class_loader_id: Some(ClassLoaderId::new()),
        internal_name: "com/foo/OrderService".into(),
        definition_version: Some(1),
    }
}

#[test]
fn wp_p2_002_thread_class_method_roundtrip() {
    let jvm = JvmInstanceId::new();
    let thread = Thread::new(
        DomainThreadId::new(),
        jpa_domain::thread::ThreadId {
            jvm_instance_id: jvm,
            jvm_thread_id: 42,
            thread_type: ThreadType::Platform,
            native_thread_id: Some(4200),
        },
    );
    let identity = class_identity(jvm);
    let loaded = ClassLoader::new(ClassLoaderId::new(), jvm);
    let class = Class::new(ClassId::new(), identity.clone());
    let method = Method::new(
        MethodId::new(),
        MethodIdentity {
            class_identity: identity,
            name: "placeOrder".into(),
            descriptor: Some("(Lcom/foo/Request;)Lcom/foo/Result;".into()),
        },
    );

    assert_contract(&thread, "Thread");
    assert_contract(&loaded, "ClassLoader");
    assert_contract(&class, "Class");
    assert_contract(&method, "Method");
    for (tag, value) in [
        ("Thread", &thread as &dyn CarriesSchemaVersion),
        ("ClassLoader", &loaded),
        ("Class", &class),
        ("Method", &method),
    ] {
        assert_version_readable(value, tag);
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-003 统一事件（JPA-02-012 §8、JPA-02-011）
// --------------------------------------------------------------------------------------

impl CarriesSchemaVersion for UnifiedEvent {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}

/// 带 JPA-09-003 §8.4 五类版本的来源元信息。
fn source_metadata() -> SourceMetadata {
    SourceMetadata {
        id: DataSourceId::new(),
        kind: SourceKind::Jfr,
        display_name: "app.jfr".into(),
        schema_version: Some(version()),
        producer_version: Some(version()),
        parser_version: Some(version()),
        dataset_version: Some(version()),
        engine_version: Some(version()),
        quality: QualityState::Observed,
        size: None,
    }
}

/// 一条最小合规的统一事件（四时间分离由 [`EventTimeline`] 承担）。
fn unified_event() -> UnifiedEvent {
    UnifiedEvent {
        event_id: EventId::new(),
        event_type: EventCategory::GcEvent,
        event_name: Some("jdk.GarbageCollection".into()),
        source: DataSourceRef {
            source_id: DataSourceId::new(),
            kind: SourceKind::Jfr,
            fixture: None,
            collection_session: None,
        },
        timestamp: EventTimeline::event_only(ts(1_700_000_000_000)),
        time_origin: TimeOriginKind::OriginalEventTime,
        subject: EntityRef::new(EntityType::JvmInstance, "j-1"),
        jvm_instance_id: Some(JvmInstanceId::new()),
        payload: EventPayload::empty(),
        quality: QualityState::Observed,
        provenance: Provenance::captured(source_metadata(), DataLocation::file("app.jfr")),
        traceability: TraceableRef {
            location: DataLocation::file("app.jfr"),
            snippet: None,
        },
        schema_version: schema_version(),
    }
}

#[test]
fn wp_p2_003_unified_event_roundtrip() {
    let event = unified_event();
    assert_contract(&event, "UnifiedEvent");
    assert_version_readable(&event, "UnifiedEvent");
    assert!(event.timestamp_is_semantic(), "事件时间必须带尺度标签");
    assert!(event.schema_is_compatible());
}

#[test]
fn wp_p2_003_timeline_and_window_roundtrip() {
    let window = ObservationWindow::new(ts(10), ts(20), BoundaryType::ClosedClosed);
    let timeline = EventTimeline::event_only(ts(15));
    assert_child_roundtrip(&window, "ObservationWindow");
    assert_child_roundtrip(&timeline, "EventTimeline");
}

// --------------------------------------------------------------------------------------
// WP-P2-004 Profile（JPA-02-003）
// --------------------------------------------------------------------------------------

impl CarriesSchemaVersion for ProfileSession {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Recording {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Sample {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Profile {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for ProfileBaseline {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for ProfileComparison {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}

/// §12.1 十项里最容易写错的四项全部填上（跨 `Option` / 嵌套枚举 / 版本串）。
fn profile_baseline() -> ProfileBaseline {
    let mut baseline = ProfileBaseline::new(ProfileId::new(), ProfileType::CpuSampling);
    baseline.jdk_version = Some(version());
    baseline.cpu_architecture = Some("aarch64".to_string());
    baseline.cpu_capacity = Some(8);
    baseline.sampling_policy = Some(SamplingInterval::new(
        IntervalKind::Period,
        Duration::from_millis(10).expect("10ms 是合法间隔"),
    ));
    baseline
}

/// §12.2 对比结果：差异轴、已声明的归一化、差异值、可信度全部就位。
///
/// 它的序列化结果就是火焰图差分与方法差分的交换格式，字段名一动即为破坏性变更。
fn profile_comparison() -> ProfileComparison {
    ProfileComparison::new(
        ComparisonId::new(),
        ProfileId::new(),
        ProfileId::new(),
        ProfileMetric::TotalWeight,
        ComparabilityAssessment::from_differences(&[ComparisonDimension::SamplingFrequency]),
    )
    .with_normalization(Normalization::declared(
        NormalizationStrategy::SamplingDuration,
        60.0,
        "采样窗口 60s",
    ))
    .with_difference(DifferenceValue::new(2.0, 3.0), Some(Confidence::CERTAIN))
    .expect("已声明分母的 NORMALIZATION_REQUIRED 可以出数字")
}

#[test]
fn wp_p2_004_profile_objects_roundtrip() {
    let session = ProfileSession::new(
        ProfileSessionId::new(),
        JvmInstanceId::new(),
        ProfileType::CpuSampling,
        ts(1_000),
    );
    let recording = Recording::new(RecordingId::new(), session.session_id, "async-profiler");
    let profile = Profile::new(ProfileId::new(), session.target_runtime_id);
    let weight = SampleWeight::raw(
        12.0,
        WeightUnit::Millisecond,
        WeightSemantics::CpuTimeEstimate,
    );
    let sample = Sample::new(
        SampleId::new(),
        recording.recording_id,
        ts(1_010),
        weight.clone(),
        "jdk.ExecutionSample",
    )
    .expect("有原始事件类型即可构造");
    let mut stack = Stack::new(StackId::new(), recording.recording_id, 1);
    stack.stack_status = StackStatus::Complete;
    stack.push_frame(Frame::new("f-1", 0, FrameType::MethodFrame));
    assert_contract(&session, "ProfileSession");
    assert_contract(&recording, "Recording");
    assert_contract(&profile, "Profile");
    assert_contract(&sample, "Sample");
    assert_child_roundtrip(&stack, "Stack");
    assert_child_roundtrip(&weight, "SampleWeight");
    for (tag, value) in [
        ("ProfileSession", &session as &dyn CarriesSchemaVersion),
        ("Recording", &recording),
        ("Profile", &profile),
        ("Sample", &sample),
    ] {
        assert_version_readable(value, tag);
    }

    // §12 差分契约的两个顶层对象（P4 新增）。`ComparabilityAssessment` / `Normalization`
    // / `DifferenceValue` 作为子对象随对比落盘，所以它们走往返而不单独要求版本号。
    let baseline = profile_baseline();
    let comparison = profile_comparison();
    assert_contract(&baseline, "ProfileBaseline");
    assert_contract(&comparison, "ProfileComparison");
    assert_child_roundtrip(&comparison.assessment, "ComparabilityAssessment");
    assert_child_roundtrip(
        comparison.normalization.as_ref().expect("本例已声明归一化"),
        "Normalization",
    );
    assert_child_roundtrip(
        &comparison.difference_value.expect("本例已写入差异值"),
        "DifferenceValue",
    );
    assert_version_readable(&baseline, "ProfileBaseline");
    assert_version_readable(&comparison, "ProfileComparison");
    assert!(
        comparison.may_report_numbers(),
        "往返对象必须是「已出数」形态而不是空壳"
    );
    assert_eq!(
        baseline.missing_retained(),
        4,
        "本例只填 runtime / 应用版本 / 负载 / 采集器四项，不得被当作已保留"
    );
}

// --------------------------------------------------------------------------------------
// WP-P2-005 Trace（JPA-02-008）
// --------------------------------------------------------------------------------------

impl CarriesSchemaVersion for Span {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Trace {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}

#[test]
fn wp_p2_005_trace_and_span_roundtrip() {
    let trace_id = TraceId::new();
    let identity = TraceIdentity::from_external(trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    let trace = Trace::new(trace_id, identity.clone());
    let span = Span::new(SpanId::new(), trace_id, ts(1_000), SpanKind::Server);

    assert_child_roundtrip(&identity, "TraceIdentity");
    assert_contract(&trace, "Trace");
    assert_contract(&span, "Span");
    assert_version_readable(&trace, "Trace");
    assert_version_readable(&span, "Span");
    assert!(
        !Span::duration_is_cpu_time(),
        "§5.6：Duration 是墙钟时间，不是 CPU 时间"
    );
}

// --------------------------------------------------------------------------------------
// WP-P2-006 诊断发现 / 证据 / 质量 / 关联（JPA-02-010、§21、§15.2）
// --------------------------------------------------------------------------------------

impl CarriesSchemaVersion for Finding {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for Evidence {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}
impl CarriesSchemaVersion for QualityAssessment {
    fn carried_schema_version(&self) -> &VersionInfo {
        &self.schema_version
    }
}

#[test]
fn wp_p2_006_finding_evidence_quality_correlation_roundtrip() {
    let finding = Finding::new(
        FindingId::new(),
        "GC 暂停时间超出历史基线",
        FindingType::Degradation,
        ts(1_000),
    )
    .expect("非空标题即可构造");
    let evidence = Evidence::new(
        EvidenceId::new(),
        EvidenceType::GcEvidence,
        "Young GC 暂停 412ms",
        "app.jfr#rec=1842",
    )
    .expect("非空标题与来源引用即可构造");
    let assessment = QualityAssessment::new(
        QualityAssessmentId::new(),
        EntityRef::new(EntityType::Profile, "s-1").expect("非空 ID 即可引用"),
        QualityDimension::Completeness,
        QualityIssue::MissingData,
        Severity::Medium,
        "presence-check",
        ts(1_000),
        version(),
    )
    .expect("七必填字段齐备即可构造");
    let correlation = CorrelationMetadata::new(
        RelationId::new(),
        EntityRef::new(EntityType::Event, "g-1").expect("非空 ID 即可引用"),
        EntityRef::new(EntityType::Profile, "s-1").expect("非空 ID 即可引用"),
        CorrelationType::TemporalOverlap,
        CorrelationMethod::IntervalOverlap,
        Confidence::new(0.8).unwrap(),
    );

    assert_contract(&finding, "Finding");
    assert_contract(&evidence, "Evidence");
    assert_contract(&assessment, "QualityAssessment");
    let correlation_json = assert_child_roundtrip(&correlation, "CorrelationMetadata");
    for (tag, value) in [
        ("Finding", &finding as &dyn CarriesSchemaVersion),
        ("Evidence", &evidence),
        ("QualityAssessment", &assessment),
    ] {
        assert_version_readable(value, tag);
    }

    // §15.3 关联元数据十一项必须逐项可见（缺项即无法复核关联）
    let json = correlation_json;
    for field in [
        "correlation_id",
        "source_entity",
        "target_entity",
        "relation_type",
        "time_window",
        "alignment_reference",
        "correlation_method",
        "confidence",
        "uncertainty",
        "provenance",
        "causal",
    ] {
        assert!(json.contains(field), "§15.3 缺 {field}: {json}");
    }
    assert_eq!(json.matches('"').count() % 2, 0, "关联元数据 JSON 结构异常");
}

#[test]
fn quality_report_roundtrip_and_has_no_aggregate_score() {
    // §21.5：质量报告里不得出现把多维度压成单一数字的 `score`
    let report = QualityReport::default();
    let json = serde_json::to_string(&report).expect("QualityReport 必须可序列化");
    assert!(
        !json.contains("\"score\""),
        "质量报告出现了聚合评分字段，违 §21.4/§21.5: {json}"
    );
    let back: QualityReport = serde_json::from_str(&json).expect("QualityReport 必须可反序列化");
    assert_eq!(report, back);
}

// --------------------------------------------------------------------------------------
// 枚举标签级契约（跨 crate 边界的对外 JSON 形状）
// --------------------------------------------------------------------------------------

#[test]
fn event_category_tags_survive_roundtrip_without_being_swallowed() {
    // §8.8 十类逐个：序列化标签 == 规范标签，反序列化不得落回 Unknown
    for category in EventCategory::ALL {
        if category == EventCategory::Unknown {
            continue;
        }
        let json = serde_json::to_string(&category).unwrap();
        let raw = json.trim_matches('"');
        assert!(
            EventCategory::SPEC_TAGS.contains(&raw),
            "{category:?} 的标签 {raw} 不在 §8.8 表内"
        );
        let back: EventCategory = serde_json::from_str(&json).unwrap();
        assert_eq!(category, back, "{raw} 往返后改变了语义");
    }
}

#[test]
fn entity_type_tags_are_stable_under_rename() {
    // §24.1 十八类是 storage 关系表的外键取值，标签变化即为破坏性变更
    for entity_type in EntityType::ALL {
        if entity_type == EntityType::Unknown {
            continue;
        }
        let json = serde_json::to_string(&entity_type).unwrap();
        let back: EntityType = serde_json::from_str(&json).unwrap();
        assert_eq!(entity_type, back, "EntityType 标签 {json} 往返失败");
        assert_ne!(back, EntityType::Unknown, "{json} 被 Unknown 吞掉");
    }
}

#[test]
fn wp_p2_006_provenance_ext_carries_section_24_2_fields() {
    // 计划 §0 裁定：domain 的 Provenance 以 kernel 版为基并补 JPA-02-012 §24.2 五字段。
    // 本用例守的是**字段名**：改名会让落库与导出静默丢字段，编译器不会报错。
    let mut ext = ProvenanceExt::new(Provenance::captured(
        source_metadata(),
        DataLocation::file("gc.log"),
    ));
    ext.asset_id = Some("asset-77".into());
    ext.raw_record_id = Some("event#1287".into());
    ext.parser_version = Some("jfr-chunk/0.3.0".into());
    ext.transformation_version = Some("normalize/1".into());
    assert!(ext.push_parent(EntityRef::new(EntityType::JvmInstance, "jvm-1").unwrap()));
    assert!(ext.push_parent(EntityRef::new(EntityType::Thread, "t-9").unwrap()));

    let json = serde_json::to_string(&ext).expect("可序列化");
    for key in [
        "asset_id",
        "raw_record_id",
        "parser_version",
        "transformation_version",
        "parent_references",
    ] {
        assert!(json.contains(key), "§24.2 字段 {key} 未出现在序列化结果里");
    }
    let back: ProvenanceExt = serde_json::from_str(&json).expect("可反序列化");
    assert_eq!(back, ext, "§24.2 字段往返不等价");
    assert_eq!(
        back.parent_references.len(),
        2,
        "上游引用集合不得在往返中合并或丢失"
    );
    assert!(back.record_traceability_is_complete());

    // 只含 `base` 的历史 JSON 仍须可读回（新字段全带 #[serde(default)]）。
    let base_json = serde_json::to_string(&Provenance::captured(
        source_metadata(),
        DataLocation::file("gc.log"),
    ))
    .unwrap();
    let legacy = format!(r#"{{"base":{base_json}}}"#);
    let back: ProvenanceExt = serde_json::from_str(&legacy)
        .expect("缺 §24.2 字段的旧 JSON 应仍可读，不得因加字段而打破已有数据");
    assert!(back.asset_id.is_none());
    assert!(back.parent_references.is_empty());
    assert!(
        !back.record_traceability_is_complete(),
        "旧数据不得被判为已溯源"
    );
}

// --------------------------------------------------------------------------------------
// WP-P5-001~005 内存本体对象（JPA-02-004 §17、JPA-04-004/04-005）
// --------------------------------------------------------------------------------------

/// `CarriesSchemaVersion` 的样板宏。**只用于 P5 新增的 26 类**：P2 的 28 类是逐个
/// 手写的，回填成宏会把「哪一类在哪个工作包引入」的历史一并抹掉；而 P5 的 26 类
/// 同属一轮新增，宏反而让「新增持久化对象却漏登记版本」在 review 时一眼可见。
macro_rules! carries {
    ($($ty:ty),* $(,)?) => {
        $(
            impl CarriesSchemaVersion for $ty {
                fn carried_schema_version(&self) -> &VersionInfo {
                    &self.schema_version
                }
            }
        )*
    };
}

carries! {
    MemorySpace,
    Heap,
    HeapObject,
    ClassMetadata,
    ObjectField,
    ObjectReference,
    ReferencePath,
    GcRoot,
    VirtualSuperRoot,
    SizeAccounting,
    DominanceRelation,
    RetainedSet,
    HeapSnapshot,
    HeapGraphSnapshot,
}

carries! {
    GarbageCollector,
    GcRawPreservation,
    GcCauseInfo,
    GcDedupDecision,
    GcEvent,
    GcConcurrencyInfo,
    GcCycle,
    GcPhase,
    PauseDuration,
    GcPause,
    HeapState,
    GcReclamationResult,
}

/// 把若干对象统一收敛到「版本可读」断言，避免每个类型重复三行。
fn assert_all_readable(items: &[(&str, &dyn CarriesSchemaVersion)]) {
    for &(tag, value) in items {
        assert_version_readable(value, tag);
    }
}

#[test]
fn wp_p5_memory_objects_carry_schema_version_and_roundtrip() {
    let jvm = JvmInstanceId::new();
    let snapshot = HeapSnapshotId::new();
    let graph = GraphSnapshotId::new();
    let source = ObjectRefId::new();
    let target = ObjectRefId::new();

    let space = MemorySpace::new(MemorySpaceId::new(), jvm, MemorySpaceType::Heap);
    let mut heap = Heap::new(HeapId::new(), jvm);
    heap.organization = HeapOrganization::Generational;
    heap.regions.push(MemoryRegionObservation {
        kind: MemoryRegionKind::Eden,
        raw_name: Some("Eden Space".into()),
        used: None,
    });
    let identity = ObjectIdentity::new(jvm, snapshot, source);
    let mut object = HeapObject::new(identity, 7, ObjectKind::Array);
    object.array = Some(ArrayInfo::primitive(PrimitiveElementType::Int, 12));
    let class = ClassMetadata::new(21, graph, "com/foo/OrderService");
    let field = ObjectField::new(33, 21, "items");
    let edge = ObjectReference::observed(
        ObjectReferenceId::new(),
        41,
        snapshot,
        graph,
        source,
        target,
        ReferenceKind::ArrayElement,
        GraphReferenceType::ObjectArrayElement,
        Provenance::user_provided("测试用观测记录"),
    );
    let path = ReferencePath::new(
        graph,
        vec![PathHop {
            reference: ObjectReferenceId::new(),
            origin: EdgeOrigin::Observed,
        }],
    );
    let root = GcRoot::new(
        GcRootId::new(),
        55,
        snapshot,
        graph,
        target,
        9,
        GcRootKind::ThreadObject,
    );
    let super_root = VirtualSuperRoot::new(graph, 3);
    let accounting = SizeAccounting::undeclared(SizeMetric::ShallowSize);
    let tree = DominatorTreeId::new();
    let dominance = DominanceRelation::new(tree, graph, target, Some(source));
    let retained = RetainedSet::new(
        RetainedSetId::new(),
        tree,
        graph,
        target,
        accounting.clone(),
    );
    let heap_snapshot = HeapSnapshot::new(snapshot, jvm);
    let graph_snapshot = HeapGraphSnapshot::new(
        graph,
        snapshot,
        jvm,
        version(),
        version(),
        ts(1_700_000_000_000),
    );

    assert_contract(&space, "MemorySpace");
    assert_contract(&heap, "Heap");
    assert_contract(&object, "HeapObject");
    assert_contract(&class, "ClassMetadata");
    assert_contract(&field, "ObjectField");
    assert_contract(&edge, "ObjectReference");
    assert_contract(&path, "ReferencePath");
    assert_contract(&root, "GcRoot");
    assert_contract(&super_root, "VirtualSuperRoot");
    assert_contract(&accounting, "SizeAccounting");
    assert_contract(&dominance, "DominanceRelation");
    assert_contract(&retained, "RetainedSet");
    assert_contract(&heap_snapshot, "HeapSnapshot");
    assert_contract(&graph_snapshot, "HeapGraphSnapshot");
    assert_child_roundtrip(&identity, "ObjectIdentity");

    assert_all_readable(&[
        ("MemorySpace", &space),
        ("Heap", &heap),
        ("HeapObject", &object),
        ("ClassMetadata", &class),
        ("ObjectField", &field),
        ("ObjectReference", &edge),
        ("ReferencePath", &path),
        ("GcRoot", &root),
        ("VirtualSuperRoot", &super_root),
        ("SizeAccounting", &accounting),
        ("DominanceRelation", &dominance),
        ("RetainedSet", &retained),
        ("HeapSnapshot", &heap_snapshot),
        ("HeapGraphSnapshot", &graph_snapshot),
    ]);

    // §5.2/§5.3 的结构一致性必须熬过往返：数组类型携带 ArrayInfo 才能成边，
    // 往返后若 ArrayInfo 被 skip，支配树与直方图的计数就会默默对不上。
    assert!(object.kind_and_array_consistent());
    assert!(edge.origin_matches_provenance());
    assert!(retained.count_is_consistent());
}

// --------------------------------------------------------------------------------------
// WP-P5-006 GC 本体对象（JPA-02-005 §19、JPA-04-006 §5~§8）
// --------------------------------------------------------------------------------------

#[test]
fn wp_p5_gc_objects_carry_schema_version_and_roundtrip() {
    let jvm = JvmInstanceId::new();

    let collector = GarbageCollector::new(GcCollectorId::new(), jvm);
    let raw = GcRawPreservation::empty();
    let cause = GcCauseInfo::new(GcCause::SystemRequest);
    let dedup = GcDedupDecision {
        sources: vec![DataSourceId::new()],
        ..GcDedupDecision::new(
            EventId::new(),
            EventId::new(),
            DuplicateOrigin::SameSourceRepeat,
            "同一来源重复上报",
        )
    };
    let event = GcEvent::new(
        EventId::new(),
        jvm,
        DataSourceId::new(),
        GcEventType::Cycle,
        ts(1_700_000_000_000),
    );
    let concurrency = GcConcurrencyInfo::new(true);
    let cycle = GcCycle::new(GcCycleId::new(), jvm);
    let phase = GcPhase::new(
        GcPhaseId::new(),
        GcPhaseType::RootScan,
        GcExecutionMode::StopTheWorld,
        GcParallelism::Parallel,
        GcApplicationConcurrency::StopTheWorld,
    );
    let pause_duration = PauseDuration::new(Duration::from_millis(12).unwrap(), SourceKind::GcLog);
    let pause = GcPause::new(
        GcPauseId::new(),
        GcPauseType::EvacuationPause,
        GcAffectedScope::AllApplicationThreads,
    );
    let heap_state = HeapState::empty();
    let reclamation = GcReclamationResult::new(
        GcReclamationId::new(),
        ReclaimedBytesBasis::ObservedHeapUsageDelta,
    );

    assert_contract(&collector, "GarbageCollector");
    assert_contract(&raw, "GcRawPreservation");
    assert_contract(&cause, "GcCauseInfo");
    assert_contract(&dedup, "GcDedupDecision");
    assert_contract(&event, "GcEvent");
    assert_contract(&concurrency, "GcConcurrencyInfo");
    assert_contract(&cycle, "GcCycle");
    assert_contract(&phase, "GcPhase");
    assert_contract(&pause_duration, "PauseDuration");
    assert_contract(&pause, "GcPause");
    assert_contract(&heap_state, "HeapState");
    assert_contract(&reclamation, "GcReclamationResult");

    assert_all_readable(&[
        ("GarbageCollector", &collector),
        ("GcRawPreservation", &raw),
        ("GcCauseInfo", &cause),
        ("GcDedupDecision", &dedup),
        ("GcEvent", &event),
        ("GcConcurrencyInfo", &concurrency),
        ("GcCycle", &cycle),
        ("GcPhase", &phase),
        ("PauseDuration", &pause_duration),
        ("GcPause", &pause),
        ("HeapState", &heap_state),
        ("GcReclamationResult", &reclamation),
    ]);

    // JPA-02-005 §8.2 四分离：事件时间戳与质量声明各自可存，往返后不得相互推定。
    assert!(event.timestamp_is_usable());
    assert!(!event.quality_declared());
    assert!(dedup.is_sound());
    // §5.4 末段：判定为重复却丢失原始来源的记录本身不合法——否则等于默删事件。
    let mut lost_sources = dedup.clone();
    lost_sources.sources.clear();
    assert!(!lost_sources.is_sound(), "去重记录可以没有原始来源");
    assert!(reclamation.basis_matches_data());
}

// --------------------------------------------------------------------------------------
// WP-P6-004~012 线程锁本体与关联契约（JPA-04-007 / JPA-02-006 §11 / JPA-04-009 §8~§9）
// --------------------------------------------------------------------------------------

carries! {
    Lock,
    LockEvent,
    LockContention,
    WaitForGraph,
    DeadlockCandidate,
}

carries! {
    ThreadPool,
    ThreadPoolSnapshot,
    PoolExhaustionEvidence,
    ThreadStateCensus,
    StarvationAssessment,
    ThreadLifecycleEvent,
}

carries! {
    AsyncContextLink,
    SpanTaskRelation,
    ThreadExecutionContext,
    CorrelationEvidence,
    LogicalCallRelation,
}

/// P6 新对象共用的关联三元组实例。
///
/// 故意不调任何 P6 专有的构造变体：这五类对象必须共用同一个
/// [`CorrelationMetadata`]（§13 / R-61），测试里也只应出现这一份定义。
fn p6_correlation() -> CorrelationMetadata {
    CorrelationMetadata::new(
        RelationId::new(),
        EntityRef::new(EntityType::Event, "p6-source").expect("非空 ID 即可引用"),
        EntityRef::new(EntityType::Thread, "p6-target").expect("非空 ID 即可引用"),
        CorrelationType::TemporalOverlap,
        CorrelationMethod::IntervalOverlap,
        Confidence::new(0.7).expect("置信度可构造"),
    )
}

/// 平台线程的逻辑身份（§3.1：名称不参与身份）。
fn p6_logical_thread(jvm: JvmInstanceId, raw: u64) -> jpa_domain::thread::ThreadId {
    jpa_domain::thread::ThreadId {
        jvm_instance_id: jvm,
        jvm_thread_id: raw,
        thread_type: ThreadType::Platform,
        native_thread_id: None,
    }
}

#[test]
fn wp_p6_lock_objects_carry_schema_version_and_roundtrip() {
    let lock_id = LockId::new();
    let thread = jpa_domain::ids::ThreadId::new();

    let mut lock = Lock::new(lock_id, "0x7f3a", LockType::AqsSynchronizer);
    lock.implementation_name = Some("java.util.concurrent.locks.ReentrantLock".into());
    lock.object_reference = Some("0x7f3a".into());
    // 身份退化是观测事实，必须落盘：否则历史数据集无法区分「同一把锁」与
    // 「同一个 identity_hash」。
    lock.identity_is_downgraded = true;
    // §4.3：一旦退化成 `(class, identity_hash, 批次)` 三元组，即使 object_reference
    // 还在也不得跨批次判同——这条必须错不了，否则会把不同锁拼成同一把。
    assert!(
        !lock.identity_is_portable(),
        "降级身份不得被当成可跨批次复用"
    );
    let mut portable = lock.clone();
    portable.identity_is_downgraded = false;
    assert!(
        portable.identity_is_portable(),
        "带对象引用且未降级才可复用"
    );
    let mut referenceless = lock.clone();
    referenceless.object_reference = None;
    assert!(
        !referenceless.identity_is_portable(),
        "无对象引用时 runtime_id 不足以跨批次判同"
    );

    let mut event = LockEvent::new(
        "lock-event-1",
        lock_id,
        thread,
        LockEventKind::MonitorEnterAttempt,
        LockEventSource::Jfr,
        Confidence::new(0.9).expect("置信度可构造"),
    );
    event.attempt_at = Some(ts(100));
    event.acquired_at = Presence::measured(ts(140));
    event.duration_ns = Presence::measured(40_000);
    event.locator = Some("jdk.JavaMonitorEnter#t=100".into());
    assert!(event.is_traceable(), "带定位器的锁事件必须可回溯到来源");

    // owner 允许未知（§19.6）：未知拥有者不是构造障碍，而是必须能表达的观测。
    let contention = LockContention::new(ContentionId::new(), lock_id, thread, ts(200));
    assert!(
        contention.owner_thread_id.is_none(),
        "owner 必须可空，否则无法表达「只知道谁在等」的常态"
    );
    assert!(
        !contention.evidence_is_present(),
        "无证据不得被判为已存证据"
    );
    assert!(!contention.supports_sustained_contention_claim());

    let mut graph = WaitForGraph::new(ts(300), CollectionCompleteness::Partial);
    graph.nodes.push(WaitGraphNode::thread(thread));
    graph.nodes.push(WaitGraphNode::lock(lock_id));
    graph.edges.push(WaitEdge::new(
        RelationId::new(),
        thread,
        Presence::absent(AbsentReason::Unrecorded),
        lock_id,
        Confidence::new(0.6).expect("置信度可构造"),
    ));
    graph.pruned_edge_count = 3;
    assert_eq!(
        graph.dangling_edge_count(),
        1,
        "阻塞方未知的边必须被数成悬边"
    );

    let mut candidate = DeadlockCandidate::new(
        DeadlockId::new(),
        DeadlockGrade::Candidate,
        DeadlockType::MonitorDeadlock,
        "单次快照不能断言长期阻塞",
    );
    candidate.cycle = graph.nodes.clone();
    candidate.edges = vec![RelationId::new()];
    candidate.observed_at = vec![ts(300)];
    candidate.graph_completeness = CollectionCompleteness::Partial;
    candidate.excluded_edge_count = 3;

    assert_contract(&lock, "Lock");
    assert_contract(&event, "LockEvent");
    assert_contract(&contention, "LockContention");
    assert_contract(&graph, "WaitForGraph");
    assert_contract(&candidate, "DeadlockCandidate");
    assert_child_roundtrip(&graph.nodes[0], "WaitGraphNode");
    assert_all_readable(&[
        ("Lock", &lock),
        ("LockEvent", &event),
        ("LockContention", &contention),
        ("WaitForGraph", &graph),
        ("DeadlockCandidate", &candidate),
    ]);

    // §10.2 第 3 条：死锁候选必须引用 wait-for 环证据，空环不得成立。
    let mut empty_cycle = candidate.clone();
    empty_cycle.cycle.clear();
    assert!(
        !empty_cycle.evidence_is_complete(),
        "无环证据不得作为死锁候选落库"
    );
}

#[test]
fn wp_p6_thread_pool_objects_carry_schema_version_and_roundtrip() {
    let mut pool = ThreadPool::new(ThreadPoolId::new());
    pool.pool_name = Some("order-pool".into());
    pool.pool_type = Some("ThreadPoolExecutor".into());
    pool.core_size = Presence::measured(4);
    pool.maximum_size = Presence::measured(8);
    pool.active_count = Presence::measured(8);
    pool.queue_size = Presence::measured(120);
    // 未采到的三个字段（current_size / completed_task_count / rejected_task_count）
    // 必须是 ABSENT 带原因，而不是 0（§7.1）。7 个数值字段只测了 4 个。
    assert_eq!(pool.absent_field_count(), 3);
    assert_eq!(ThreadPool::NUMERIC_FIELDS, 7);
    assert!(!pool.queue_is_known_empty());

    let snapshot = ThreadPoolSnapshot {
        observation_id: "pool-obs-1".into(),
        pool: pool.clone(),
        observed_at: ts(1_000),
        queue_bound: QueueBound::Bounded,
        source_id: None,
        completeness: CollectionCompleteness::Partial,
        schema_version: schema_version(),
    };
    assert_eq!(snapshot.utilization(), Some(1.0));
    assert!(snapshot.is_at_maximum_capacity());
    // §15.4 末条：达上限本身推不出耗尽结论（恒 false，不是“尚未诊断”的临时值）。
    assert!(!snapshot.size_at_maximum_alone_proves_exhaustion());
    assert!(!snapshot.backlog_alone_proves_blocking());

    // 分母未采到时利用率不得产出为 0（§7.3）。
    let mut blind = pool.clone();
    blind.maximum_size = Presence::absent(AbsentReason::CapabilityMissing);
    let blind_snapshot = ThreadPoolSnapshot {
        observation_id: "pool-obs-2".into(),
        pool: blind,
        observed_at: ts(1_000),
        queue_bound: QueueBound::Unknown,
        source_id: None,
        completeness: CollectionCompleteness::Unusable,
        schema_version: schema_version(),
    };
    assert_eq!(
        blind_snapshot.utilization(),
        None,
        "读不到时不产出指标，而不是产出 0"
    );

    let exhaustion = PoolExhaustionEvidence {
        pool_id: pool.id,
        active_worker_count: Presence::measured(8),
        maximum_worker_count: Presence::measured(8),
        queue_size: Presence::measured(120),
        rejection_count: Presence::absent(AbsentReason::CapabilityMissing),
        observation_window: None,
        axes: Vec::new(),
        evidence: Vec::new(),
        schema_version: schema_version(),
    };
    assert!(
        exhaustion.only_observation_is_producible(),
        "§12.2：轴与窗口不足只能输出观察"
    );

    let census = ThreadStateCensus {
        observed_at: ts(1_000),
        entries: vec![
            (JavaThreadState::Blocked, 5),
            (JavaThreadState::Runnable, 12),
        ],
        total_threads: Presence::absent(AbsentReason::Unrecorded),
        source_id: None,
        completeness: CollectionCompleteness::Complete,
        schema_version: schema_version(),
    };
    // 没登记的状态返回 None 而不是 0：「没采到 WAITING」≠「WAITING 为 0」。
    assert_eq!(census.count_of(JavaThreadState::Waiting), None);
    assert!(census.entries_are_unique());
    assert!(!census.runnable_implies_cpu_running());
    assert!(!census.state_distribution_proves_contention());

    let starvation = StarvationAssessment {
        thread_id: None,
        pool_id: Some(ThreadPoolId::new()),
        causes: vec![StarvationCauseAssessment {
            cause: StarvationCause::PoolWorkersFullyOccupied,
            verdict: CauseVerdict::EvidenceInsufficient,
            basis: "仅有快照瞬时值，无观测窗口".into(),
        }],
        state_census: Some(census.clone()),
        contention_refs: Vec::new(),
        schema_version: schema_version(),
    };
    assert!(!starvation.names_an_established_cause());
    assert_eq!(starvation.insufficient_cause_count(), 1);
    assert!(
        !starvation.covers_every_cause(),
        "五项原因只逐了一项，不得称已逐项判定"
    );

    let lifecycle = ThreadLifecycleEvent {
        observation_id: "lifecycle-1".into(),
        thread_id: jpa_domain::ids::ThreadId::new(),
        event_type: ThreadLifecycleEventType::Mounted,
        occurred_at: ts(1_000),
        carrier_thread_id: Some(jpa_domain::ids::ThreadId::new()),
        observed_state: Some(JavaThreadState::Runnable),
        source_id: None,
        completeness: CollectionCompleteness::Complete,
        source: "jfr:jdk.VirtualizationMount".into(),
        quality: QualityState::Observed,
        schema_version: schema_version(),
    };
    assert!(lifecycle.carrier_is_expected());
    assert!(lifecycle.carrier_absence_is_expected());

    assert_contract(&pool, "ThreadPool");
    assert_contract(&snapshot, "ThreadPoolSnapshot");
    assert_contract(&blind_snapshot, "ThreadPoolSnapshot(ABSENT 臂)");
    assert_contract(&exhaustion, "PoolExhaustionEvidence");
    assert_contract(&census, "ThreadStateCensus");
    assert_contract(&starvation, "StarvationAssessment");
    assert_contract(&lifecycle, "ThreadLifecycleEvent");
    assert_all_readable(&[
        ("ThreadPool", &pool),
        ("ThreadPoolSnapshot", &snapshot),
        ("PoolExhaustionEvidence", &exhaustion),
        ("ThreadStateCensus", &census),
        ("StarvationAssessment", &starvation),
        ("ThreadLifecycleEvent", &lifecycle),
    ]);
}

#[test]
fn wp_p6_async_trace_objects_carry_schema_version_and_roundtrip() {
    let jvm = JvmInstanceId::new();
    let span = SpanIdentity::new(
        "4bf92f3577b34da6a3ce929d0e0e4736",
        "00f067aa0ba902b7",
        SpanId::new(),
    )
    .expect("两侧非空即可构成 Span 身份");

    let link = AsyncContextLink {
        link_id: RelationId::new(),
        carrier: AsyncCarrierKind::Executor,
        carrier_identity: Some("order-pool".into()),
        submitting_span: Some(span.clone()),
        submitting_thread: Some(jpa_domain::ids::ThreadId::new()),
        executing_thread: Some(jpa_domain::ids::ThreadId::new()),
        task_identity: Some("com/foo/OrderTask".into()),
        submitted_at: Some(ts(10)),
        execution_started_at: Some(ts(40)),
        correlation: p6_correlation(),
        schema_version: schema_version(),
    };
    assert!(link.queue_wait_is_computable());
    assert_eq!(
        link.queue_wait(),
        Some(Duration::from_millis(30).expect("30ms")),
        "§9.3：队列等待 = 提交→开始执行，与执行时长分开"
    );
    // 池载体必须自带跨请求误归属的反证位（§7.4）。
    assert!(link.requires_reuse_counter_evidence());

    let task = SpanTaskRelation {
        span: Some(span.clone()),
        task_id: "task-1".into(),
        parent_task_id: None,
        executor_identity: Some("java.util.concurrent.ThreadPoolExecutor@1a2b".into()),
        submission_time: Some(ts(10)),
        execution_start: Some(ts(40)),
        execution_end: Some(ts(90)),
        completion_time: Some(ts(95)),
        correlation: p6_correlation(),
        schema_version: schema_version(),
    };
    assert!(task.is_minimal_relation());
    assert_eq!(
        task.execution_duration(),
        Some(Duration::from_millis(50).expect("50ms")),
        "§9.2：执行时长 = execution_start→execution_end，不含完成时刻"
    );
    assert!(!task.may_merge_queue_and_execution_wait());

    let context = ThreadExecutionContext {
        jvm_instance_id: jvm,
        thread: p6_logical_thread(jvm, 42),
        thread_name: Some("pool-1-thread-3".into()),
        thread_type: ThreadType::Virtual,
        task_identity: Some("task-1".into()),
        interval: ObservationWindow::new(ts(10), ts(90), BoundaryType::ClosedOpen),
        mount_history: Vec::new(),
        source: SourceKind::Jfr,
        correlation: p6_correlation(),
        schema_version: schema_version(),
    };
    assert!(context.is_virtual());
    // §6.6 第 5 条：载体 CPU 时间不得归给单个虚拟线程。
    assert!(!context.carrier_cpu_belongs_to_this_thread());

    // 关联证据只包装既有三元组：分区用 QualityState，上限用 ConfidenceLevel，
    // 本层不得出现第二套 verdict/confidence 类型（R-61）。
    let mut evidence = CorrelationEvidence::new(
        p6_correlation(),
        CorrelationStrategy::ThreadPoolInferred,
        QualityState::Inferred,
        None,
    );
    assert_eq!(evidence.ceiling, ConfidenceLevel::Medium);
    assert!(evidence.within_ceiling());
    assert!(evidence.partition_is_declared());
    assert!(!evidence.is_observed());
    assert!(!evidence.counter_evidence_is_stated(), "反证位未填不得过关");
    assert!(!evidence.supports_causal_claim());
    evidence.counter_evidence = Some(PoolReuseConstraint::counter_evidence_wording().into());
    assert!(evidence.is_well_formed());

    let relation = LogicalCallRelation {
        relation_id: RelationId::new(),
        kind: LogicalCallKind::AsyncExecution,
        caller: Some(span.clone()),
        callee: Some(span),
        thread_changed: true,
        evidence: evidence.clone(),
        schema_version: schema_version(),
    };
    assert!(relation.has_an_endpoint());
    assert!(relation.needs_reuse_counter_evidence());
    assert!(relation.is_well_formed());

    assert_contract(&link, "AsyncContextLink");
    assert_contract(&task, "SpanTaskRelation");
    assert_contract(&context, "ThreadExecutionContext");
    assert_contract(&evidence, "CorrelationEvidence");
    assert_contract(&relation, "LogicalCallRelation");
    assert_all_readable(&[
        ("AsyncContextLink", &link),
        ("SpanTaskRelation", &task),
        ("ThreadExecutionContext", &context),
        ("CorrelationEvidence", &evidence),
        ("LogicalCallRelation", &relation),
    ]);

    // 两端全空的关系不得落库（§9.4 不伪造）。
    let mut dangling = relation.clone();
    dangling.caller = None;
    dangling.callee = None;
    assert!(!dangling.has_an_endpoint(), "无端点的调用关系必须被拒");
}

#[test]
fn schema_version_constant_matches_helper() {
    assert_eq!(schema_version().raw(), SCHEMA_VERSION);
    assert!(jpa_domain::is_readable(&schema_version()));
    assert_eq!(Duration::from_millis(1).unwrap().as_nanos(), 1_000_000);
}

// --------------------------------------------------------------------------------------
// WP-P7-005/007/010 指标与诊断对象（JPA-02-012 §8.4~§8.6/§20.x/§24.5~24.6 + JPA-05-001 §7/§8.1）
// --------------------------------------------------------------------------------------

carries! {
    MetricDefinition,
    MetricPoint,
    MetricSeries,
    MetricAggregation,
}

carries! { DiagnosticPlan, DiagnosticTask }

/// 一份带聚合清单与采样方式的堆用量定义（§20.1 九项必录的代表性装配）。
fn p7_metric_definition() -> MetricDefinition {
    let mut definition = MetricDefinition::new(
        "jvm.heap.used",
        MetricSemanticType::HeapUsage,
        MetricType::Gauge,
        MetricValueType::Integer,
        MetricUnit::Byte,
        MetricScope::Jvm,
    );
    definition.description = Some("已用堆字节数".into());
    definition.with_aggregation(AggregationType::Last);
    definition.with_aggregation(AggregationType::Max);
    definition.with_sampling(SamplingMethod::PeriodicPoll);
    definition
        .source_compatibility
        .push("HotSpot 8u202 x86_64".into());
    definition
        .attributes
        .insert("mbean".into(), "java.lang:type=Memory".into());
    definition
}

/// 一个指标点（D-123 的 serde 面：目标实例走约定维度键而不是第 8 个字段）。
fn p7_metric_point(metric_id: MetricId, timestamp: Timestamp, value: MetricValue) -> MetricPoint {
    let source = SourceMetadata {
        kind: SourceKind::Jmx,
        display_name: "java.lang:type=Memory".into(),
        ..source_metadata()
    };
    let mut point = MetricPoint::new(
        metric_id,
        timestamp,
        value,
        QualityState::Observed,
        Provenance::captured(source, DataLocation::file("live:jmx")),
    );
    point
        .attributes
        .insert(JVM_INSTANCE_ID_ATTRIBUTE.into(), "jvm-1".into());
    point
}

#[test]
fn wp_p7_metric_objects_carry_schema_version_and_roundtrip() {
    let metric_id = MetricId::new();

    let definition = p7_metric_definition();
    assert_contract(&definition, "MetricDefinition");
    let definition_json = serde_json::to_string(&definition).expect("可序列化");
    // §20.1 九项必录里最容易漏的两项：采样方式与来源兼容性。采样方式缺席会让
    // POC-14 的两份开销画像无法判可比性，因此它必须在 JSON 里可见。
    assert!(
        definition_json.contains("\"sampling_method\""),
        "§20.1 的 Sampling Method 必须落盘，不得只在文档里承诺"
    );
    assert!(
        definition_json.contains("\"PERIODIC_POLL\""),
        "采样方式标签是 POC-14 的分组键，序列化结果里必须见到它本身"
    );
    assert!(
        definition_json.contains("source_compatibility"),
        "§20.1 第 9 项缺席 ⇒ JDK 8 臂的 UNSUPPORTED 无法被写成证据"
    );
    // 重复声明同一聚合方式不得产生两份（`with_aggregation` 是幂等而不是追加）。
    let mut dedup = definition.clone();
    dedup.with_aggregation(AggregationType::Last);
    assert_eq!(
        dedup.aggregation.len(),
        definition.aggregation.len(),
        "聚合清单允许重复会让「该定义支持哪些聚合」变成按次数加权的问题"
    );
    // §20.4 的禁止项点名：Gauge 允许 Max，Counter 不允许被声明成 Gauge 聚合。
    assert!(
        definition.invalid_aggregations().is_empty(),
        "Gauge + [LAST, MAX] 是 §20.4 允许的组合，不得被误判为违规"
    );
    let counter = MetricDefinition {
        metric_type: MetricType::Counter,
        aggregation: vec![AggregationType::Avg, AggregationType::Max],
        ..definition.clone()
    };
    assert_eq!(
        counter.invalid_aggregations(),
        vec![AggregationType::Avg],
        "违规清单必须点名哪一项不合规，只报「定义不合法」等于把定位推给读者"
    );
    // 类型标签由值反推，写侧不得二次声明。
    assert!(
        definition.accepts(&MetricValue::Integer(1)),
        "§20.1 第 5 项声明 INTEGER，整数值必须被接受"
    );
    assert!(
        !definition.accepts(&MetricValue::Floating(1.0)),
        "声明 INTEGER 却塞 Floating 必须在写侧就被拒，读侧无法察觉这种错配"
    );

    let integer = p7_metric_point(
        metric_id,
        ts(1_700_000_000_000),
        MetricValue::Integer(4_096),
    );
    let structured = p7_metric_point(
        metric_id,
        ts(1_700_000_000_000),
        MetricValue::Structured(vec![(
            "collector".into(),
            AttributeValue::Text("G1 Young".into()),
        )]),
    );
    let histogram = p7_metric_point(
        metric_id,
        ts(1_700_000_000_000),
        MetricValue::Histogram(HistogramValue {
            buckets: vec![
                HistogramBucket {
                    upper_bound: 10.0,
                    count: 3,
                },
                HistogramBucket {
                    upper_bound: 100.0,
                    count: 7,
                },
            ],
            count: 10,
            sum: 412.0,
            bucket_boundaries_declared: true,
        }),
    );
    assert_contract(&integer, "MetricPoint");
    assert_contract(&structured, "MetricPoint(structured)");
    assert_contract(&histogram, "MetricPoint(histogram)");

    // D-123：目标 JVM 归属是**维度**，不是结构字段——七属性一个不多。
    let point_json = serde_json::to_string(&integer).expect("可序列化");
    assert!(
        point_json.contains(&format!("\"{JVM_INSTANCE_ID_ATTRIBUTE}\":\"jvm-1\"")),
        "jvm_instance_id 走约定维度键，`metric_point.jvm_instance_id` 列的取值来源"
    );
    assert!(
        !point_json.contains("\"jvm_instance_id\":{"),
        "归属必须是标量，落成对象会让列无法提升"
    );

    // 三值列的槽位判定是领域层的唯一一份（纪律：写侧不得二次判定），
    // 因此这里断言的「值 → 槽位」映射就是 `metric_point` 表结构的定义来源。
    assert_eq!(
        (
            integer.scalar_column_slot(),
            structured.scalar_column_slot(),
            histogram.scalar_column_slot()
        ),
        (
            Some(ScalarColumnSlot::Integer),
            Some(ScalarColumnSlot::Text),
            None
        ),
        "整数落 value_integer、复合值落 value_text、分布不占标量列"
    );
    // 溢出不得裁剪：u64 超 i64::MAX 时宁可落 NULL 也不写一个假数字。
    assert_eq!(
        MetricValue::Unsigned(u64::MAX).as_integer(),
        None,
        "u64::MAX 被裁剪成负数会让 GC 次数计数器看起来倒转"
    );
    assert_eq!(MetricValue::Unsigned(42).as_integer(), Some(42));

    // 分布值的「桶边界未声明」与「一个样本都没有」必须可区分（§20.2）。
    let empty_declared = HistogramValue {
        buckets: Vec::new(),
        count: 0,
        sum: 0.0,
        bucket_boundaries_declared: true,
    };
    let empty_undeclared = HistogramValue {
        bucket_boundaries_declared: false,
        ..empty_declared.clone()
    };
    assert_child_roundtrip(&empty_declared, "HistogramValue");
    assert_ne!(
        serde_json::to_string(&empty_declared).expect("可序列化"),
        serde_json::to_string(&empty_undeclared).expect("可序列化"),
        "空桶列表的两种含义必须在序列化上可区分：前者可报 0，后者只能报缺口"
    );

    let mut series = MetricSeries::new(metric_id, Default::default());
    series.points = vec![
        integer.clone(),
        p7_metric_point(
            metric_id,
            ts(1_700_000_001_000),
            MetricValue::Integer(8_192),
        ),
    ];
    assert_contract(&series, "MetricSeries");
    assert_eq!(
        series.foreign_point_count(),
        0,
        "同一定义的点不得被判为外来"
    );
    assert_eq!(
        series.is_time_ordered(),
        Some(true),
        "两个点的时刻都可表示为整数且升序，降采样窗口才允许直接切分"
    );
    // 不可归一化的时刻必须报 `None` 而不是 `Some(true)`：把读不出来的时刻当成
    // 「已排序」放行，窗口切分会拿一个错误的边界。
    let mut unrepresentable = series.clone();
    unrepresentable.points[0].timestamp = Timestamp::from_raw(
        i64::MAX,
        RawUnit::Second,
        jpa_domain::kernel::ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
    );
    assert_eq!(
        unrepresentable.is_time_ordered(),
        None,
        "纳秒归一化溢出的时刻不得参与排序判定"
    );
    // 逆序要给出明确的 `Some(false)`，不能与「不可判定」混成一格。
    let mut reversed = series.clone();
    reversed.points.reverse();
    assert_eq!(reversed.is_time_ordered(), Some(false));

    let aggregation = MetricAggregation {
        aggregate_id: MetricAggregateId::new(),
        input_range: Some((ts(1_700_000_000_000), ts(1_700_000_060_000))),
        window: AggregationWindow {
            kind: AggregationWindowKind::Fixed,
            duration_ms: Some(60_000),
            overlap_ms: None,
            min_samples: Some(30),
        },
        algorithm: AggregationType::Max,
        dimensions: Default::default(),
        unit: MetricUnit::Byte,
        missing: Some((12, 60)),
        schema_version: schema_version(),
    };
    assert_contract(&aggregation, "MetricAggregation");
    // §16.5 六项必录逐项在场（缺一项就是一条无法复核的数字）。
    let aggregation_json = serde_json::to_string(&aggregation).expect("可序列化");
    for key in [
        "input_range",
        "window",
        "algorithm",
        "dimensions",
        "unit",
        "missing",
    ] {
        assert!(
            aggregation_json.contains(key),
            "§16.5 必录项 {key} 未出现在序列化结果里"
        );
    }
    // §16.5 第 6 项：缺失占比 `None`（未披露）≠ `Some(0)`（确实无缺失）。
    assert_eq!(aggregation.missing_ratio(), Some(0.2));
    let undisclosed = MetricAggregation {
        missing: None,
        ..aggregation.clone()
    };
    assert_eq!(
        undisclosed.missing_ratio(),
        None,
        "未披露缺失情况不得被读成零缺失率，否则残缺聚合可以对外引用"
    );
    let empty_window = MetricAggregation {
        missing: Some((0, 0)),
        ..aggregation.clone()
    };
    assert_eq!(
        empty_window.missing_ratio(),
        None,
        "总点数为零时占比无定义，不得除出 NaN 落库"
    );

    assert_all_readable(&[
        ("MetricDefinition", &definition),
        ("MetricPoint", &integer),
        ("MetricSeries", &series),
        ("MetricAggregation", &aggregation),
    ]);

    // 子对象只随父对象落版本，自身不带版本串（§24.1 的主语是「持久化对象」）。
    let window_json = assert_child_roundtrip(&aggregation.window, "AggregationWindow");
    assert!(
        !window_json.contains("\"schema_version\""),
        "窗口是子对象，给每条记录再塞一份版本串只会放大存储"
    );
    let retention = RetentionPolicy {
        class: RetentionClass::DiagnosticEvidence,
        ttl_ms: None,
        max_points: Some(100_000),
    };
    assert_child_roundtrip(&retention, "RetentionPolicy");
    // `ttl_ms = None`（未声明）与 `Some(0)`（立即到期）是两件事（D-118 的边界）。
    assert_ne!(
        serde_json::to_string(&retention).expect("可序列化"),
        serde_json::to_string(&RetentionPolicy {
            ttl_ms: Some(0),
            ..retention
        })
        .expect("可序列化"),
        "未声明生存期与零生存期不得序列化成同一份 JSON"
    );
    // 到期谓词是三态而不是布尔：未声明上界时永远判「未到期」。
    assert!(!RetentionPolicy::undeclared(RetentionClass::Cache).is_expired_at(0, 10_000));
    assert!(retention_expired());

    // 前向兼容的另一半：**未知枚举标签**必须落兜底而不是让整行读不出来。
    // 这是 §24.10 第 3 条在结构内部的生效面——新版本 collector 写出的新语义类型，
    // 旧版本读盘要变成 UNKNOWN，而不是整行失败。
    let evolved = definition_json.replace("\"HEAP_USAGE\"", "\"QUANTUM_USAGE\"");
    let back: MetricDefinition =
        serde_json::from_str(&evolved).expect("未知语义类型标签不得让整行读失败");
    assert_eq!(back.semantic_type, MetricSemanticType::Unknown);
    assert_eq!(
        back.name, definition.name,
        "兜底只该吞掉那一个枚举值，不得牵连其它字段"
    );
    assert_eq!(
        back.aggregation, definition.aggregation,
        "聚合清单必须在兜底后保持原样"
    );
}

/// `ttl_ms = Some(0)` 在写入时刻等于当前时刻时必须判到期（清理侧的判定输入）。
fn retention_expired() -> bool {
    RetentionPolicy {
        class: RetentionClass::Temporary,
        ttl_ms: Some(0),
        max_points: None,
    }
    .is_expired_at(1_700_000_000_000, 1_700_000_000_000)
}

/// 一条已评估影响、待授权的堆转储任务（§7.1 十二字段的代表性装配）。
fn p7_diagnostic_task() -> DiagnosticTask {
    let impact = TargetImpact {
        severity: ImpactSeverity::Severe,
        may_pause_target: Some(true),
        affected_threads: Some(48),
        estimated_bytes: Some(1_800_000_000),
        estimated_duration_ms: Some(15_000),
        authorized_risk_tier: Some("R4".into()),
        notes: Some("Heap Dump 会触发长停顿，不得被读成普通低成本操作".into()),
    };
    let mut plan = DiagnosticPlan::new("定位堆外内存增长");
    plan.target = Some(JvmInstanceId::new());
    plan.steps = vec![
        DiagnosticStep {
            ordinal: 1,
            action: "GC.heap_dump -all".into(),
            precondition: Some("磁盘剩余 ≥ 预估堆用量".into()),
            required: true,
        },
        DiagnosticStep {
            ordinal: 2,
            action: "登记 artifact 哈希".into(),
            precondition: None,
            required: false,
        },
    ];
    plan.required_capabilities = vec![CapabilityKind::HeapDump];
    plan.data_sources = vec!["jcmd".into()];
    plan.authorization_requirements = vec!["two_person_required".into()];
    plan.budget = ResourceBudget {
        max_duration_ms: Some(60_000),
        max_artifact_bytes: Some(2_000_000_000),
        max_event_rate: Some(1_000),
        allow_drop: Some(true),
        ..ResourceBudget::default()
    };
    plan.risk_assessment = Some(impact.clone());
    plan.stop_conditions = StopConditions {
        duration_reached: true,
        budget_exceeded: true,
        identity_changed: true,
        circuit_broken: true,
        custom_condition: Some("heap-growth-plateau".into()),
    };

    let mut task = DiagnosticTask::new(DiagnosticType::HeapDump, plan, ts(1_700_000_000_000));
    task.phase = DiagnosticPhase::WaitingAuthorization;
    task.observed_pid = Some(4_321);
    task.impact = impact;
    task.security_context = SecurityContextRef {
        principal: Some("uid:501".into()),
        policy_ref: Some("policy-7".into()),
        session_ref: None,
    };
    task.authorization = AuthorizationRef {
        token_ref: Some("tok-1".into()),
        approval_ref: Some("apr-1".into()),
        policy_version: Some("policy-7".into()),
    };
    task.audit = AuditRef {
        event_ref: Some("audit-1".into()),
        decision_ref: Some("dec-1".into()),
    };
    task.result_references = vec!["artifact://heap-1.hprof".into(), "artifact://note-1".into()];
    task
}

#[test]
fn wp_p7_diagnostic_objects_carry_schema_version_and_roundtrip() {
    let task = p7_diagnostic_task();
    let plan = task.plan.clone();
    assert_contract(&plan, "DiagnosticPlan");
    assert_eq!(plan.required_step_count(), 1, "§8.1 的必需步骤只有一条");

    assert_contract(&task, "DiagnosticTask");
    let task_json = serde_json::to_string(&task).expect("可序列化");

    // §7.1 的三段引用在序列化上必须是「引用」而不是副本：本层不复制 security/audit
    // 的类型，否则审计哈希链的可验证性会被断开（D-107 族纪律）。
    for key in [
        "authorization",
        "audit",
        "security_context",
        "impact",
        "result_references",
    ] {
        assert!(
            task_json.contains(key),
            "§7.1 字段 {key} 未出现在序列化结果里，改名等于静默丢字段"
        );
    }
    assert!(
        !task_json.contains("\"principal\":{"),
        "SecurityContextRef 只能持标识字符串，不得内嵌 security 侧的对象结构"
    );
    assert!(
        !task_json.contains("\"event_ref\":[{"),
        "AuditRef 持的是链上标识，不是审计事件本体"
    );
    assert_eq!(
        task.primary_result_reference(),
        Some("artifact://heap-1.hprof"),
        "`diagnostic_task.artifact_ref` 列取首个引用（D-119：不为清单临时加列）"
    );
    assert_eq!(
        task.result_references.len(),
        2,
        "完整清单必须留在 metadata_json 侧"
    );

    // 初值刻意保守：新建任务不等于已授权、已评估、已审计（§4.8 八要素的构造面）。
    let fresh = DiagnosticTask::new(DiagnosticType::HeapDump, DiagnosticPlan::new("x"), ts(1));
    assert!(!fresh.authorization.is_granted());
    assert!(!fresh.audit.is_recorded());
    assert!(
        !fresh.impact.is_evaluated(),
        "新建任务的影响评估必须是未评估，否则高风险操作会在构造那一步被放行"
    );
    assert_eq!(fresh.phase, DiagnosticPhase::Created);
    assert!(
        !fresh.prerequisites_met(),
        "未授权 + 未评估的任务不该具备前置"
    );
    assert_contract(&fresh, "DiagnosticTask(fresh)");
    assert!(
        task.prerequisites_met(),
        "已授权 + 已评估影响的任务必须能被判定为具备前置，否则 Stage 7 只能另写一套"
    );

    // `None` 与 `Some(0)` 的可区分性必须活到序列化之后（预算与影响两侧同一条纪律）。
    let zero_budget = DiagnosticTask {
        plan: DiagnosticPlan {
            budget: ResourceBudget {
                max_artifact_bytes: Some(0),
                ..ResourceBudget::default()
            },
            ..plan.clone()
        },
        ..task.clone()
    };
    assert_child_roundtrip(&zero_budget.plan.budget, "ResourceBudget(zero)");
    assert_ne!(
        serde_json::to_string(&zero_budget.plan.budget).expect("可序列化"),
        serde_json::to_string(&plan.budget).expect("可序列化"),
        "「设限为零」与「不设限」不得写成同一份 JSON，否则不给磁盘额度会放行 Heap Dump"
    );

    assert_all_readable(&[("DiagnosticPlan", &plan), ("DiagnosticTask", &task)]);

    // 子对象逐个往返：这些是 `diagnostic_task` 表里以 JSON 列整体存放的部分。
    assert_child_roundtrip(&task.impact, "TargetImpact");
    assert_child_roundtrip(&task.authorization, "AuthorizationRef");
    assert_child_roundtrip(&task.audit, "AuditRef");
    assert_child_roundtrip(&task.security_context, "SecurityContextRef");
    assert_child_roundtrip(&task.plan.steps[0], "DiagnosticStep");
    assert_child_roundtrip(&task.plan.stop_conditions, "StopConditions");
    assert!(task.impact.is_evaluated());
    // 影响评估的两项判定输入缺一不可：只落严重度不算已评估。
    let half_evaluated = TargetImpact {
        may_pause_target: None,
        ..task.impact.clone()
    };
    assert!(
        !half_evaluated.is_evaluated(),
        "「会不会停顿」未回答时不得被读成影响已评估"
    );

    // 未知诊断态标签落 UNKNOWN，而不是让整行任务读不出来。
    let evolved = task_json.replace("\"WAITING_AUTHORIZATION\"", "\"HEXING\"");
    let back: DiagnosticTask =
        serde_json::from_str(&evolved).expect("未知 phase 标签不得让任务行读失败");
    assert_eq!(back.phase, DiagnosticPhase::Unknown);
    assert!(
        !DiagnosticPhase::SPEC.contains(&DiagnosticPhase::Unknown),
        "读侧兜底位不得进入 §7.4 的规范列举"
    );
    assert_eq!(
        back.task_id, task.task_id,
        "兜底只该吞掉状态那一格，任务身份必须保持"
    );

    // PARTIAL 与既有 Partial Result 口径对齐：置信度必须低于推断类上限（§7.4 第 10 行）。
    let partial = DiagnosticTask {
        phase: DiagnosticPhase::Partial,
        confidence: Some(Confidence::new(0.6).expect("0.6 在取值域内")),
        ..task.clone()
    };
    assert_contract(&partial, "DiagnosticTask(PARTIAL)");
    assert!(
        partial.partial_needs_low_confidence(),
        "PARTIAL 配 0.6（≤ Inferred 上限）是自洽组合，谓词不得反过来"
    );
    let overconfident = DiagnosticTask {
        confidence: Some(Confidence::new(0.99).expect("0.99 在取值域内")),
        ..partial.clone()
    };
    assert!(
        !overconfident.partial_needs_low_confidence(),
        "PARTIAL 配 0.99 必须被判为不自洽，否则部分成功会伪装成完整结论"
    );
    let silent = DiagnosticTask {
        confidence: None,
        ..partial.clone()
    };
    assert!(
        !silent.partial_needs_low_confidence(),
        "自称 PARTIAL 却不给置信度，等于把「有缺口」在数字上抹平"
    );
    let succeeded = DiagnosticTask {
        phase: DiagnosticPhase::Succeeded,
        confidence: None,
        ..partial.clone()
    };
    assert!(
        succeeded.partial_needs_low_confidence(),
        "本判据只约束 PARTIAL，不得越界要求 SUCCEEDED 也带置信度"
    );
}
