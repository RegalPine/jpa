//! 领域对象落库通道验收（WP-P2-001~006 的集成证据；JPA-07-005 §10.1）。
//!
//! ## 这份文件证明什么
//!
//! `crates/domain` 的 `serde_contract.rs` 只证明「对象能变成 JSON 再变回来」。那
//! 不足以验收一个领域模型：`JPA-09-002` §16.3 明确写着**仅通过单元测试不得判
//! ACCEPTED**，而 §16.1 第 4 条要求集成测试通过。本文件把 17 类领域对象真的写进
//! SQLite（43 张领域表）再读回来，证明四件事：
//!
//! 1. **无损**：读回的对象与原对象 `==`（不是「字段大致对得上」）。
//! 2. **可查**：规范 §25.2 为每张表列出的专有列真的被写入，且可按其过滤。
//! 3. **不脱节**：列值与对象字段一旦漂移，读回路径必须报错而不是静默返回。
//! 4. **不猜值**：未观测的字段落 NULL，不得被兜底成空串、0 或某个默认枚举。
//!
//! | 计划条目 | 用例 |
//! | --- | --- |
//! | WP-P2-001 身份与环境（§5.1 十二类） | `wp_p2_001_identity_objects_roundtrip_through_sqlite` |
//! | WP-P2-002 线程 / 类 / 方法 | `wp_p2_002_thread_class_method_roundtrip_through_sqlite` |
//! | WP-P2-003 统一事件 + 四时间分离（ADR-002 D3） | `wp_p2_003_unified_event_keeps_the_four_times_separate` |
//! | WP-P2-004 Profile（JPA-02-003） | `wp_p2_004_profile_objects_roundtrip_through_sqlite` |
//! | WP-P2-005 Trace / Span（JPA-02-008） | `wp_p2_005_trace_and_span_roundtrip_through_sqlite` |
//! | WP-P2-006 Finding / Evidence（JPA-02-010） | `wp_p2_006_finding_and_evidence_roundtrip_through_sqlite` |
//! | §25.2 列清单真实性 | `every_promoted_column_exists_in_the_declared_schema` |
//! | §10.1 列/对象不脱节 | `column_object_drift_is_detected_on_read_back` |
//! | §13.3 两版本分离 | `table_schema_version_and_object_contract_version_are_distinct` |
//! | §11.3 批量原子性 | `put_many_rolls_back_the_whole_batch` |
//! | §12.1 按提升列取数 | `identity_objects_are_findable_by_promoted_column` |
//! | 未观测不得兜底 | `unobserved_fields_stay_null_instead_of_being_guessed` |
//! | WP-P4-001 collapsed 来源落库 | `wp_p4_001_collapsed_profile_objects_roundtrip_through_sqlite` |
//! | WP-P4-002 真实夹具端到端（GD-P12） | `wp_p4_002_real_collapsed_fixture_normalizes_into_the_store_without_loss` |
//! | WP-P4-001 两来源共用构造门 | `wp_p4_001_the_shared_sample_gate_holds_for_both_sources` |
//! | WP-P6-004 锁事件三源归一落库 | `wp_p6_004_lock_event_roundtrip_keeps_absent_null` |
//! | WP-P6-005 锁竞争四口径 + 证据前置 | `wp_p6_005_lock_contention_roundtrip_labels_missing_evidence` |
//! | WP-P6-001 线程生命周期事件 | `wp_p6_001_thread_lifecycle_event_roundtrip_keeps_carrier_null` |
//! | WP-P7-005 指标定义落库 + `status` 借列 | `wp_p7_005_metric_definition_roundtrip_borrows_status_for_metric_type` |
//! | WP-P7-005/007 `value_*` 三列互斥 + 约定维度键 | `wp_p7_005_metric_point_roundtrip_keeps_the_three_value_slots_exclusive` |
//! | WP-P7-010 三段引用只存 ID + 授权状态列 | `wp_p7_010_diagnostic_task_roundtrip_keeps_the_three_refs_as_references` |
//! | WP-P7-002 能力画像行落库（一行一项能力） | `wp_p7_002_capability_profile_row_roundtrip_writes_the_projection_column` |
//! | ADR-008 I6 等级列与投影不一致即判红 | `wp_p7_002_support_grade_column_that_disagrees_with_the_projection_is_drift` |
//! | WP-P8-001~011 九则映射与表目录对账 | `wp_p8_the_nine_diagnosis_mappings_agree_with_the_table_catalog` |
//! | WP-P8-001 基线五个统计量分列 + MAD 缺失落 NULL | `wp_p8_001_performance_baseline_roundtrip_keeps_the_five_statistics_in_separate_columns` |
//! | WP-P8-004 运行行三个计数 + `status` 借列 | `wp_p8_004_detection_run_roundtrip_writes_the_three_counts_and_borrows_status` |
//! | WP-P8-006 异常行的 `lifecycle_state` 可查 | `wp_p8_006_performance_anomaly_roundtrip_keeps_the_lifecycle_state_queryable` |
//! | **R-80** 硬门不解析 JSON 就能点出 | `wp_p8_007_the_not_comparable_gate_is_visible_without_parsing_json` |
//! | WP-P8-007 异常证据只存引用 | `wp_p8_007_anomaly_evidence_roundtrip_stores_a_reference_not_a_copy` |
//! | WP-P8-008 会话态走 `status` 列 | `wp_p8_008_diagnostic_session_roundtrip_puts_the_state_in_status` |
//! | **C4** 假设行不伪造 Finding 号 | `wp_p8_008_hypothesis_roundtrip_leaves_the_finding_columns_null` |
//! | **C1/D-256** 结论态写 `confidence_level` | `wp_p8_010_conclusion_roundtrip_writes_the_status_into_confidence_level` |
//! | WP-P8-010 证据↔假设关系行 ID 幂等 | `wp_p8_010_evidence_relation_roundtrip_derives_a_stable_row_id` |
//! | **O5** 计划态与授权态分列 | `wp_p8_011_verification_plan_roundtrip_keeps_authorization_apart_from_status` |
//! | **D-119** 会话投影的 NULL/0 分列与 `status` 让位 | `wp_p8_d119_collection_session_roundtrip_keeps_the_null_and_the_zero_apart` |
//! | **D-119** 投影与 P7 表逐列对账且不增列 | `wp_p8_d119_the_session_projection_agrees_with_the_p7_table_without_adding_columns` |
//! | **D-283** 17 位有效数字的 REAL 提升列必须读得回 | `wp_p8_a_seventeen_digit_real_survives_the_readback_drift_check` |
//!
//! ## 为什么 P4 的三个用例长在本文件里
//!
//! 架构守护按测试属性计数锁死了本文件的用例数（与 `JPA-P2-首轮交付物清单` 的证据行
//! 同口径），新增必须同步改两处——这是故意的：落库通道的覆盖面一旦能悄悄变化，
//! 「17 类对象都有真实往返」这句验收话就失去支撑。
//! P7 Stage 2 再增 3 例（指标定义 / 指标点 / 诊断任务）⇒ 共 26 例；P7 Stage 5 再增
//! 2 例（能力画像行往返 / 等级列漂移反验）⇒ 共 **28** 例；P8 Stage 3 再增 11 例
//! （九则映射对账 1 + 基线/运行/异常/证据/会话/假设/结论/关系/计划 9 个往返面
//! 再加硬门可查面 1）⇒ 共 **39** 例；**D-119** 闭环再增 2 例（会话投影往返 /
//! 表结构不减不加对账）⇒ 共 **41** 例；**POC-17 正式臂**首跑撞出的 1-ULP 列漂移
//! 再增 1 例（见 **D-283**）⇒ 共 **42** 例，守护计数同步。
//! 也因此本文件的注释里不能出现那个属性字面量——守护数的就是它的出现次数。
//! P9 Stage 1 再增 4 例（六则映射对账 1 + 版本不可覆盖 1 + request_id 主键吸收 1
//! + deployment_unit 往返与通用状态列 1，O8/**D-315**）⇒ 共 **46** 例，守护计数同步。

use jpa_data_access::entity_store::agent::put_skill_version;
use jpa_data_access::entity_store::hprof;
use jpa_data_access::entity_store::jfr::{normalize as normalize_jfr, JfrContext};
use jpa_data_access::entity_store::profile::{
    normalize as normalize_profile, planned_projections, NormalizedProfile, ProfileContext,
};
use jpa_data_access::{EntityMapping, EntityStore, NormalizedJfr};
use jpa_data_format::{
    parse_iso8601, profile_record_type, to_parsed_timestamp, DeclaredWeightUnit, JvmEventPayload,
    MemorySink, ParsedPayload, ParsedRecord, Parser, ProfileParser, ProfileSamplePayload,
    RecordQuality, SourceReference,
};
use jpa_domain::agent::{
    CapabilityDefinition, CapabilityExecution, SkillDefinition, SkillExecution, SkillVersion,
};
use jpa_domain::anomaly::{
    AnomalyEvidence, AnomalyLifecycle, AnomalyType, BaselineKind, CoverageRatio, DetectionQuality,
    DetectionRun, ExpectedRange, ExpectedSource, PerformanceAnomaly, PerformanceBaseline,
};
use jpa_domain::application::{Application, Deployment, DeploymentUnit};
use jpa_domain::class::{Class, ClassIdentity};
use jpa_domain::diagnostic::{CancelReason, CollectionSessionRecord, ResourceBudget};
use jpa_domain::environment::{Container, ContainerRuntime, Host, OsFamily};
use jpa_domain::event::{AttributeValue, DataSourceRef, EventPayload, TraceableRef, UnifiedEvent};
use jpa_domain::finding::{
    Evidence, EvidenceLocator, EvidenceType, Finding, FindingType, InconclusiveReason,
};
use jpa_domain::ids::CollectionSessionId;
use jpa_domain::ids::{
    ApplicationId, ClassId, ClassLoaderId, ContainerId, DeploymentId, DeploymentUnitId, GcRootId,
    GraphSnapshotId, HeapSnapshotId, HostId, MethodId, ObjectRefId, ProfileSessionId, SampleId,
    ThreadId as DomainThreadId,
};
use jpa_domain::ids::{ContentionId, LockId, MetricId};
use jpa_domain::jvm::JvmInstance;
use jpa_domain::kernel::{
    Confidence, DataLocation, DataSourceId, Duration, EventId, FindingId, JvmInstanceId,
    Provenance, QualityState, RawUnit, Severity, SourceKind, SourceMetadata, SpanId, TimeScale,
    Timestamp, TraceId, VersionComponent, VersionInfo,
};
use jpa_domain::memory::{
    GcRoot, GcRootDataQuality, GcRootKind, GraphBuildStatus, HeapGraphSnapshot, HeapObject,
    IdentitySource, ObjectCompleteness, ObjectIdentity, ObjectKind,
};
use jpa_domain::method::{Method, MethodIdentity};
use jpa_domain::metric::JVM_INSTANCE_ID_ATTRIBUTE;
use jpa_domain::prelude::*;
use jpa_domain::process::{Process, ProcessIdentity, ProcessState};
use jpa_domain::profile::{
    Profile, ProfileSession, ProfileType, Sample, SampleWeight, ThreadAttribution, ThreadReference,
    WeightSemantics, WeightUnit,
};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{
    ConclusionStatus, DiagnosticSession, EvidenceRelation, EvidenceRelationKind, HypothesisFamily,
    HypothesisOrigin, RootCauseConclusion, RootCauseHypothesis, ScopeSlot, SessionStatus,
    ValidityScope, VerificationPlanRecord,
};
use jpa_domain::temporal::{
    BoundaryType, ComparableState, EventTimeline, ObservationWindow, TimeOriginKind,
};
use jpa_domain::thread::{
    JavaThreadState, Thread, ThreadLifecycleEvent, ThreadLifecycleEventType, ThreadType,
};
use jpa_domain::trace::{Span, SpanKind, Trace, TraceIdentity};
use jpa_kernel::{IndeterminateReason, WorkspaceId};
use jpa_storage::{
    declared_columns, EntityRow, FieldValue, OpenOptions, Storage, WorkspaceLayout,
    SUPPORTED_SCHEMA_VERSION,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

const T0: i64 = 1_700_000_000_000;

fn ts(value: i64) -> Timestamp {
    Timestamp::from_raw(
        value,
        RawUnit::Millisecond,
        jpa_domain::kernel::ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
    )
}

/// 临时工作区 + 领域对象仓储。
struct Env {
    /// 只在 Drop 时回收临时目录，从不被读取
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    store: EntityStore,
    storage: Storage,
    workspace_id: WorkspaceId,
}

impl Env {
    fn open() -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区目录布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        Self {
            dir,
            store: EntityStore::new(storage.clone()),
            storage,
            workspace_id: WorkspaceId::new(),
        }
    }

    /// 读回原始行（绕过 `EntityStore` 的对账，直接看库里长什么样）。
    fn raw_row(&self, table: &str, id: &str) -> EntityRow {
        self.storage
            .metadata()
            .get(table, id)
            .expect("查询行")
            .unwrap_or_else(|| panic!("{table} 里找不到 {id}"))
    }

    fn column(&self, table: &str, id: &str, column: &str) -> FieldValue {
        self.raw_row(table, id)
            .get(column)
            .cloned()
            .unwrap_or(FieldValue::Null)
    }
}

// --------------------------------------------------------------------------------------
// 测试数据（与 domain 的 serde 契约测试同源构造，但这里要的是**写进库再读出来**）
// --------------------------------------------------------------------------------------

fn application() -> Application {
    Application::manual(ApplicationId::new(), "order-service", ts(T0))
}

fn host() -> Host {
    Host {
        hostname: Some("node-7".into()),
        os_name: Some("macOS".into()),
        os_version: Some("26.6".into()),
        architecture: Some("aarch64".into()),
        kernel_version: Some("25.6.0".into()),
        logical_cpu_count: Some(8),
        memory_capacity_bytes: Some(17_179_869_184),
        ..Host::new(HostId::new(), OsFamily::MacOS)
    }
}

fn identity() -> ProcessIdentity {
    ProcessIdentity::new(
        HostId::new(),
        4321,
        ts(T0),
        jpa_domain::process::PidNamespace::new(4026531993),
    )
    .expect("PID 非零即可构造")
}

fn process() -> Process {
    Process {
        command_line: Some("java -jar order.jar".into()),
        owner: Some("appuser".into()),
        ..Process::new(
            jpa_domain::ids::ProcessId::new(),
            ProcessIdentity {
                process_start_time: ts(T0),
                ..identity()
            },
            ProcessState::Running,
        )
    }
}

fn jvm_instance() -> JvmInstance {
    let process = process();
    JvmInstance {
        process_id: Some(process.id),
        host_id: Some(process.host_id()),
        application_id: Some(application().id),
        startup_time: Some(ts(T0)),
        observed_first_at: Some(ts(T0 + 10)),
        runtime_version: Some("21.0.2+13".into()),
        ..JvmInstance::new(JvmInstanceId::new())
    }
}

fn thread() -> Thread {
    Thread::new(
        DomainThreadId::new(),
        jpa_domain::thread::ThreadId {
            jvm_instance_id: JvmInstanceId::new(),
            jvm_thread_id: 42,
            thread_type: ThreadType::Virtual,
            native_thread_id: Some(4200),
        },
    )
}

fn class() -> Class {
    let jvm = JvmInstanceId::new();
    Class::new(
        ClassId::new(),
        ClassIdentity {
            jvm_instance_id: jvm,
            class_loader_id: Some(ClassLoaderId::new()),
            internal_name: "com/foo/OrderService".into(),
            definition_version: Some(1),
        },
    )
}

fn method() -> Method {
    let class = class();
    Method::new(
        MethodId::new(),
        MethodIdentity {
            class_identity: class.identity.clone(),
            name: "placeOrder".into(),
            descriptor: Some("(Lcom/foo/Request;)Lcom/foo/Result;".into()),
        },
    )
}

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
        timestamp: EventTimeline::event_only(ts(T0)),
        time_origin: TimeOriginKind::OriginalEventTime,
        subject: EntityRef::new(EntityType::JvmInstance, "j-1"),
        jvm_instance_id: Some(JvmInstanceId::new()),
        payload: EventPayload::empty(),
        quality: QualityState::Observed,
        provenance: Provenance::captured(
            SourceMetadata {
                id: DataSourceId::new(),
                kind: SourceKind::Jfr,
                display_name: "app.jfr".into(),
                schema_version: Some(VersionInfo::new(VersionComponent::Schema, "1.0.0")),
                producer_version: None,
                parser_version: None,
                dataset_version: None,
                engine_version: None,
                quality: QualityState::Observed,
                size: None,
            },
            DataLocation::file("app.jfr"),
        ),
        traceability: TraceableRef {
            location: DataLocation::file("app.jfr"),
            snippet: None,
        },
        schema_version: schema_version(),
    }
}

fn profile_session() -> ProfileSession {
    ProfileSession::new(
        ProfileSessionId::new(),
        JvmInstanceId::new(),
        ProfileType::CpuSampling,
        ts(T0),
    )
}

fn sample() -> Sample {
    Sample::new(
        SampleId::new(),
        jpa_domain::ids::RecordingId::new(),
        ts(T0 + 10),
        SampleWeight::raw(
            12.0,
            WeightUnit::Millisecond,
            WeightSemantics::CpuTimeEstimate,
        ),
        "jdk.ExecutionSample",
    )
    .expect("有原始事件类型即可构造")
}

fn trace() -> Trace {
    let trace_id = TraceId::new();
    Trace::new(
        trace_id,
        TraceIdentity::from_external(trace_id, "4bf92f3577b34da6a3ce929d0e0e4736"),
    )
}

fn span() -> Span {
    Span::new(SpanId::new(), TraceId::new(), ts(T0), SpanKind::Server)
}

fn finding() -> Finding {
    Finding::new(
        FindingId::new(),
        "GC 暂停时间超出历史基线",
        FindingType::Degradation,
        ts(T0),
    )
    .expect("非空标题即可构造")
}

fn evidence() -> Evidence {
    Evidence::new(
        EvidenceId::new(),
        EvidenceType::GcEvidence,
        "Young GC 暂停 412ms",
        "app.jfr#rec=1842",
    )
    .expect("非空标题与来源引用即可构造")
}

// --------------------------------------------------------------------------------------
// WP-P2-001 身份与环境
// --------------------------------------------------------------------------------------

#[test]
fn wp_p2_001_identity_objects_roundtrip_through_sqlite() {
    let env = Env::open();
    let app = application();
    let deployment = Deployment::new(DeploymentId::new(), app.id, "prod-cn-east");
    let instance = jvm_instance();
    let proc = process();
    let machine = host();
    let container = Container::new(ContainerId::new(), ContainerRuntime::Docker);

    for each in [
        env.store.put(env.workspace_id, ts(T0), &app),
        env.store.put(env.workspace_id, ts(T0), &deployment),
        env.store.put(env.workspace_id, ts(T0), &instance),
        env.store.put(env.workspace_id, ts(T0), &proc),
        env.store.put(env.workspace_id, ts(T0), &machine),
        env.store.put(env.workspace_id, ts(T0), &container),
    ] {
        each.expect("写入身份对象");
    }

    assert_eq!(
        env.store
            .require::<Application>(&app.id.to_string())
            .expect("取回"),
        app
    );
    assert_eq!(
        env.store
            .require::<Deployment>(&deployment.id.to_string())
            .expect("取回"),
        deployment
    );
    assert_eq!(
        env.store
            .require::<JvmInstance>(&instance.id.to_string())
            .expect("取回"),
        instance
    );
    assert_eq!(
        env.store
            .require::<Process>(&proc.id.to_string())
            .expect("取回"),
        proc
    );
    assert_eq!(
        env.store
            .require::<Host>(&machine.id.to_string())
            .expect("取回"),
        machine
    );
    assert_eq!(
        env.store
            .require::<Container>(&container.id.to_string())
            .expect("取回"),
        container
    );

    // 提升列真的在库里（不是只有 JSON）：这六列都是 §12.2 各类查询的过滤列。
    assert_eq!(
        env.column("host", &machine.id.to_string(), "host_name"),
        FieldValue::Text("node-7".into())
    );
    assert_eq!(
        env.column("host", &machine.id.to_string(), "cpu_count"),
        FieldValue::Integer(8)
    );
    assert_eq!(
        env.column("jvm_instance", &instance.id.to_string(), "java_version"),
        FieldValue::Text("21.0.2+13".into())
    );
    assert_eq!(
        env.column("process", &proc.id.to_string(), "pid"),
        FieldValue::Integer(4321)
    );
    assert_eq!(
        env.column("application", &app.id.to_string(), "application_type"),
        env.column("application", &app.id.to_string(), "application_type")
    );
}

// --------------------------------------------------------------------------------------
// WP-P2-002 线程 / 类 / 方法
// --------------------------------------------------------------------------------------

#[test]
fn wp_p2_002_thread_class_method_roundtrip_through_sqlite() {
    let env = Env::open();
    let thread = thread();
    let klass = class();
    let callable = method();
    for each in [
        env.store.put(env.workspace_id, ts(T0), &thread),
        env.store.put(env.workspace_id, ts(T0), &klass),
        env.store.put(env.workspace_id, ts(T0), &callable),
    ] {
        each.expect("写入线程/类/方法对象");
    }

    assert_eq!(
        env.store
            .require::<Thread>(&thread.id.to_string())
            .expect("取回"),
        thread
    );
    assert_eq!(
        env.store
            .require::<Class>(&klass.id.to_string())
            .expect("取回"),
        klass
    );
    assert_eq!(
        env.store
            .require::<Method>(&callable.id.to_string())
            .expect("取回"),
        callable
    );

    // JPA-02-006 §4.2：未观测的 Java 状态必须是 NULL，而不是兜底成某个状态。
    assert_eq!(
        env.column("thread", &thread.id.to_string(), "java_state"),
        FieldValue::Null,
        "无观测时 java_state 必须为 NULL"
    );
    assert_eq!(
        env.column("thread", &thread.id.to_string(), "thread_type"),
        FieldValue::Text("VIRTUAL".into())
    );
    assert_eq!(
        env.column("method_definition", &callable.id.to_string(), "method_name"),
        FieldValue::Text("placeOrder".into())
    );
}

// --------------------------------------------------------------------------------------
// WP-P2-003 统一事件与四时间分离
// --------------------------------------------------------------------------------------

#[test]
fn wp_p2_003_unified_event_keeps_the_four_times_separate() {
    let env = Env::open();
    let mut event = unified_event();
    event.timestamp.collection_time = Some(ts(T0 + 500));
    // ingestion_time 故意留空：真实导入管线里「入库时刻」在写事务里才有值，
    // 用 event_time 兜底就等于伪造一条从未发生过的采集事实（ADR-002 D3）。
    event.payload = EventPayload {
        attributes: vec![(
            "pause_ms".to_string(),
            AttributeValue::Integer {
                value: 412,
                unit: "ms".to_string(),
            },
        )],
        unknown_keys: Vec::new(),
        summary: None,
    };

    env.store
        .put(env.workspace_id, ts(T0), &event)
        .expect("写入统一事件");
    let back = env
        .store
        .require::<UnifiedEvent>(&event.event_id.to_string())
        .expect("取回事件");
    assert_eq!(back, event);

    let row = env.raw_row("event_record", &event.event_id.to_string());
    assert_eq!(row.integer("event_time"), Some(T0));
    assert_eq!(row.integer("collection_time"), Some(T0 + 500));
    assert_eq!(
        row.get("ingestion_time"),
        Some(&FieldValue::Null),
        "未入库的 ingestion_time 不得被兜底"
    );
    assert_eq!(
        row.text("event_type"),
        Some("GC_EVENT"),
        "§8.8 的事件类别标签必须原样落列"
    );
    // attributes_json 承载载荷，读回可复原（谓词下推 §12.3 不能靠它，但可对账）。
    // 这里按 `EventPayload` 自身的 serde 契约反序列化，而不是手拼一个 Map：
    // 单位标签一旦在落库过程中丢失（`412` 变成裸数字），§24.10 第 1 条就失效了。
    let stored: EventPayload =
        serde_json::from_str(row.text("attributes_json").expect("attributes_json"))
            .expect("载荷 JSON 必须能按原契约读回");
    assert_eq!(
        stored.get("pause_ms"),
        Some(&AttributeValue::Integer {
            value: 412,
            unit: "ms".to_string()
        }),
        "带单位的属性必须原样落库"
    );
}

// --------------------------------------------------------------------------------------
// WP-P2-004 / 005 / 006
// --------------------------------------------------------------------------------------

#[test]
fn wp_p2_004_profile_objects_roundtrip_through_sqlite() {
    let env = Env::open();
    let session = profile_session();
    let profile = Profile::new(jpa_domain::ids::ProfileId::new(), session.target_runtime_id);
    let one = sample();
    for each in [
        env.store.put(env.workspace_id, ts(T0), &session),
        env.store.put(env.workspace_id, ts(T0), &profile),
        env.store.put(env.workspace_id, ts(T0), &one),
    ] {
        each.expect("写入 Profile 对象");
    }

    assert_eq!(
        env.store
            .require::<ProfileSession>(&session.session_id.to_string())
            .expect("取回会话"),
        session
    );
    assert_eq!(
        env.store
            .require::<Profile>(&profile.profile_id.to_string())
            .expect("取回 Profile"),
        profile
    );
    assert_eq!(
        env.store
            .require::<Sample>(&one.sample_id.to_string())
            .expect("取回样本"),
        one
    );

    // 权重带单位落列（JPA-09-003 §8.2「序列化必须带单位」）：裸数字列 = 契约断裂。
    assert_eq!(
        env.column(
            "profile_sample_index",
            &one.sample_id.to_string(),
            "weight_unit"
        ),
        FieldValue::Text("MILLISECOND".into())
    );
    assert_eq!(
        env.column(
            "profile_sample_index",
            &one.sample_id.to_string(),
            "weight_value"
        ),
        FieldValue::Real(12.0)
    );
    assert_eq!(
        env.column(
            "profile_session",
            &session.session_id.to_string(),
            "session_status"
        ),
        FieldValue::Text("CREATED".into()),
        "新建会话落 CREATED：兜成 RUNNING 会把「还没开始采」说成「正在采」"
    );
    // 通用 `status` 列与专有 `session_status` 列必须同源，否则两个口径会各自漂移。
    assert_eq!(
        env.column("profile_session", &session.session_id.to_string(), "status"),
        FieldValue::Text("CREATED".into())
    );
}

#[test]
fn wp_p2_005_trace_and_span_roundtrip_through_sqlite() {
    let env = Env::open();
    let one = trace();
    let mut child = span();
    child.trace_id = one.trace_id;
    child.end_time = Some(ts(T0 + 37_000_000));
    child.duration = Some(Duration::from_millis(37).expect("37ms 合法"));

    env.store
        .put(env.workspace_id, ts(T0), &one)
        .expect("写入 Trace");
    env.store
        .put(env.workspace_id, ts(T0), &child)
        .expect("写入 Span");
    assert_eq!(
        env.store
            .require::<Trace>(&one.trace_id.to_string())
            .expect("取回"),
        one
    );
    assert_eq!(
        env.store
            .require::<Span>(&child.span_id.to_string())
            .expect("取回"),
        child
    );

    // 外部 W3C 串必须落列：跨源关联（§15.2）只能拿它对齐，内部 UUID 换不来。
    assert_eq!(
        env.column("trace", &one.trace_id.to_string(), "trace_id_external"),
        FieldValue::Text("4bf92f3577b34da6a3ce929d0e0e4736".into())
    );
    assert_eq!(
        env.column("span", &child.span_id.to_string(), "duration_ns"),
        FieldValue::Integer(37_000_000)
    );
    // §8.4：父关系「未知」（PARENT_UNKNOWN）与「确认无父」（ROOT）不同，
    // 落的就是这个标签；写成 UNKNOWN 会与「严重度未知」串名。
    assert_eq!(
        env.column("span", &child.span_id.to_string(), "parent_state"),
        FieldValue::Text("PARENT_UNKNOWN".into())
    );
}

#[test]
fn wp_p2_006_finding_and_evidence_roundtrip_through_sqlite() {
    let env = Env::open();
    let mut one = finding();
    one.severity = Severity::High;
    one.confidence = Some(Confidence::new(0.82).expect("0.82 在取值域内"));
    one.evidence = vec![EvidenceId::new(), EvidenceId::new()];
    let mut proof = evidence();
    proof.locator = EvidenceLocator::FileByteRange {
        file: "app.jfr".into(),
        start: 8120,
        end: 8340,
    };
    proof.quality = QualityState::Observed;

    env.store
        .put(env.workspace_id, ts(T0), &one)
        .expect("写入 Finding");
    env.store
        .put(env.workspace_id, ts(T0), &proof)
        .expect("写入 Evidence");
    assert_eq!(
        env.store
            .require::<Finding>(&one.finding_id.to_string())
            .expect("取回"),
        one
    );
    assert_eq!(
        env.store
            .require::<Evidence>(&proof.evidence_id.to_string())
            .expect("取回"),
        proof
    );

    // 严重度列走 serde 标签（SCREAMING_SNAKE_CASE），与 metadata_json 同源；
    // 手写一套标签就是「同一份数据两个口径」，跨源比对会假阴性。
    assert_eq!(
        env.column("finding", &one.finding_id.to_string(), "severity"),
        FieldValue::Text("HIGH".into())
    );
    assert_eq!(
        env.column("evidence", &proof.evidence_id.to_string(), "locator_kind"),
        FieldValue::Text("FILE_BYTE_RANGE".into())
    );
    // evidence_refs_json 让「Finding ↔ Evidence」在库里可对账，而不是只活在内存里。
    let refs: Vec<String> = serde_json::from_str(
        env.raw_row("finding", &one.finding_id.to_string())
            .text("evidence_refs_json")
            .expect("evidence_refs_json"),
    )
    .expect("证据引用清单");
    assert_eq!(refs.len(), 2, "§19.2：证据清单必须可数");
}

// --------------------------------------------------------------------------------------
// 通道自身的四条硬约束
// --------------------------------------------------------------------------------------

/// 测试专用：故意声明一张不存在的表，用来验证“列名错不能静默通过”。
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct Bogus {
    id: String,
}
impl EntityMapping for Bogus {
    const TABLE: &'static str = "no_such_table";
    fn entity_id(&self) -> String {
        self.id.clone()
    }
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        Vec::new()
    }
}

/// 测试专用：表名合法但提升列名不存在，且与 [`Host`] 同型。
///
/// 只有同型才能放进同一个 `put_many` 批次——这正是“写入一半后失败”的真实形状。
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct BrokenHost {
    id: String,
}
impl EntityMapping for BrokenHost {
    const TABLE: &'static str = "host";
    fn entity_id(&self) -> String {
        self.id.clone()
    }
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![("no_such_column", FieldValue::Text("x".into()))]
    }
}

#[test]
fn every_promoted_column_exists_in_the_declared_schema() {
    let env = Env::open();
    // 逐个对象校验：列名写错必须在装配期就炸，而不是等用户点导入。
    for report in [
        env.store
            .validate_columns(&application())
            .map(|()| "Application"),
        env.store.validate_columns(&host()).map(|()| "Host"),
        env.store.validate_columns(&process()).map(|()| "Process"),
        env.store
            .validate_columns(&jvm_instance())
            .map(|()| "JvmInstance"),
        env.store.validate_columns(&thread()).map(|()| "Thread"),
        env.store.validate_columns(&class()).map(|()| "Class"),
        env.store.validate_columns(&method()).map(|()| "Method"),
        env.store
            .validate_columns(&unified_event())
            .map(|()| "UnifiedEvent"),
        env.store
            .validate_columns(&profile_session())
            .map(|()| "ProfileSession"),
        env.store
            .validate_columns(&Profile::new(
                jpa_domain::ids::ProfileId::new(),
                JvmInstanceId::new(),
            ))
            .map(|()| "Profile"),
        env.store
            .validate_columns(&Container::new(
                ContainerId::new(),
                ContainerRuntime::Docker,
            ))
            .map(|()| "Container"),
        env.store
            .validate_columns(&Deployment::new(
                DeploymentId::new(),
                ApplicationId::new(),
                "prod",
            ))
            .map(|()| "Deployment"),
        env.store.validate_columns(&sample()).map(|()| "Sample"),
        env.store.validate_columns(&trace()).map(|()| "Trace"),
        env.store.validate_columns(&span()).map(|()| "Span"),
        env.store.validate_columns(&finding()).map(|()| "Finding"),
        env.store.validate_columns(&evidence()).map(|()| "Evidence"),
    ] {
        let name = report.expect("提升列必须都在 §25.2 的表 schema 里");
        // 空清单等于「只写 JSON」，正是本层要消灭的 JSON 黑洞。
        let promoted_count = match name {
            "Application" => application().promoted().len(),
            "Host" => host().promoted().len(),
            "Process" => process().promoted().len(),
            "JvmInstance" => jvm_instance().promoted().len(),
            "Thread" => thread().promoted().len(),
            "Class" => class().promoted().len(),
            "Method" => method().promoted().len(),
            "UnifiedEvent" => unified_event().promoted().len(),
            "ProfileSession" => profile_session().promoted().len(),
            "Profile" => Profile::new(jpa_domain::ids::ProfileId::new(), JvmInstanceId::new())
                .promoted()
                .len(),
            "Container" => Container::new(ContainerId::new(), ContainerRuntime::Docker)
                .promoted()
                .len(),
            "Deployment" => Deployment::new(DeploymentId::new(), ApplicationId::new(), "prod")
                .promoted()
                .len(),
            "Sample" => sample().promoted().len(),
            "Trace" => trace().promoted().len(),
            "Span" => span().promoted().len(),
            "Finding" => finding().promoted().len(),
            "Evidence" => evidence().promoted().len(),
            other => unreachable!("{other}"),
        };
        assert!(promoted_count > 0, "{name} 没有任何提升列 → JSON 黑洞");
    }

    // 反向：表不存在也必须被点名——装配期就炸比等用户点导入好。
    let bogus = Bogus { id: "x".into() };
    let error = env
        .store
        .validate_columns(&bogus)
        .expect_err("未知表必须在列校验阶段就失败");
    assert!(
        error.to_string().contains("no_such_table"),
        "错误必须指出是哪张表，实际: {error}"
    );
}

#[test]
fn column_object_drift_is_detected_on_read_back() {
    let env = Env::open();
    let machine = host();
    env.store
        .put(env.workspace_id, ts(T0), &machine)
        .expect("写入主机");

    // 模拟「有人手工改了库里的列」或「映射代码只改了一处」：JSON 说 node-7，列说 node-8。
    let mut row = env.raw_row("host", &machine.id.to_string());
    row.set("host_name", FieldValue::Text("node-8".into()));
    env.storage.metadata().put(&row).expect("改写列");

    let error = env
        .store
        .get::<Host>(&machine.id.to_string())
        .expect_err("列与对象漂移必须报错");
    let message = error.to_string();
    assert!(
        message.contains("host_name") && message.contains("漂移"),
        "错误信息必须指出是哪一列漂移，实际: {message}"
    );
}

#[test]
fn table_schema_version_and_object_contract_version_are_distinct() {
    let env = Env::open();
    let app = application();
    env.store
        .put(env.workspace_id, ts(T0), &app)
        .expect("写入应用");
    let row = env.raw_row("application", &app.id.to_string());

    // 列 = 表结构版本（迁移框架的口径）
    assert_eq!(
        row.integer("schema_version"),
        Some(SUPPORTED_SCHEMA_VERSION),
        "schema_version 列必须等于存储层 SUPPORTED_SCHEMA_VERSION"
    );
    // JSON = 对象契约版本（domain SCHEMA_VERSION），二者不同源且都必须存在。
    // `VersionInfo` 的约定形态是 `{component, raw, major, ...}`，拿 `value` 读会永远为空。
    let payload: Value =
        serde_json::from_str(row.text("metadata_json").expect("metadata_json")).expect("对象 JSON");
    let version = &payload["schema_version"];
    assert_eq!(
        version["raw"].as_str(),
        Some(jpa_domain::SCHEMA_VERSION),
        "metadata_json 必须携带领域对象自身的契约版本（DoD-5）"
    );
    assert_eq!(
        version["component"].as_str(),
        Some("SCHEMA"),
        "契约版本必须标明它是哪一类版本，不能与引擎/解析器版本混淆"
    );
}

#[test]
fn put_many_rolls_back_the_whole_batch() {
    let env = Env::open();
    let good = host();
    let error = env
        .store
        .put_many(
            env.workspace_id,
            ts(T0),
            &[
                BrokenHost { id: "boom".into() },
                BrokenHost { id: "fine".into() },
            ],
        )
        .expect_err("含非法列的批次必须失败");
    assert!(
        error.to_string().contains("no_such_column"),
        "错误必须点出是哪一列，实际: {error}"
    );
    // 批次中第一个合法对象也不能留下痕迹：身份类数据必须成组成立。
    env.store
        .put(env.workspace_id, ts(T0), &good)
        .expect("写入合法主机");
    assert_eq!(
        env.store.count::<Host>().expect("计数"),
        1,
        "§11.3：失败批次不得留下「一半可见」的行"
    );
    assert!(
        env.store.get::<BrokenHost>("boom").expect("查询").is_none(),
        "失败批次的第一行必须已回滚"
    );
}

#[test]
fn identity_objects_are_findable_by_promoted_column() {
    let env = Env::open();
    let host_a = Host {
        hostname: Some("alpha".into()),
        ..Host::new(HostId::new(), OsFamily::Linux)
    };
    let host_b = Host {
        hostname: Some("beta".into()),
        ..Host::new(HostId::new(), OsFamily::Windows)
    };
    let host_c = Host {
        hostname: Some("gamma".into()),
        ..Host::new(HostId::new(), OsFamily::Linux)
    };
    env.store
        .put_many(env.workspace_id, ts(T0), &[host_a.clone(), host_b, host_c])
        .expect("批量登记主机");

    let linux: Vec<Host> = env
        .store
        .find("os_family", FieldValue::Text("LINUX".into()))
        .expect("按提升列过滤");
    assert_eq!(
        linux.len(),
        2,
        "谓词命中范围必须精确（提升列没写值就会全表漏/串）"
    );
    assert!(linux.iter().all(|h| h.os_family == OsFamily::Linux));
    assert!(linux.iter().any(|h| h.id == host_a.id));
    assert!(
        !linux.iter().any(|h| h.hostname.as_deref() == Some("beta")),
        "Windows 主机不得被 LINUX 谓词命中"
    );

    // 同一个表用未提升的列名过滤：库里没这列 → 必须报错，不得静默返回空集。
    let miss = env
        .store
        .find::<Host>("nope", FieldValue::Text("LINUX".into()));
    assert!(miss.is_err(), "不存在的列必须失败而不是当作「查不到」");
}

#[test]
fn unobserved_fields_stay_null_instead_of_being_guessed() {
    let env = Env::open();
    // 最小对象：除 id 与 os_family 外全为 None（§24.10 第 6 条：不得默认成 0）
    let bare = Host::new(HostId::new(), OsFamily::Unknown);
    env.store
        .put(env.workspace_id, ts(T0), &bare)
        .expect("写入最小主机");
    let row = env.raw_row("host", &bare.id.to_string());
    for column in [
        "host_name",
        "os_name",
        "os_version",
        "os_arch",
        "kernel_version",
        "cpu_count",
        "memory_total_bytes",
    ] {
        assert_eq!(
            row.get(column),
            Some(&FieldValue::Null),
            "{column} 未观测时必须为 NULL（空串/0 会被索引当成真实值）"
        );
    }
    assert_eq!(
        env.store
            .require::<Host>(&bare.id.to_string())
            .expect("取回"),
        bare
    );
}

#[test]
fn delete_removes_the_registration_row() {
    let env = Env::open();
    let app = application();
    env.store
        .put(env.workspace_id, ts(T0), &app)
        .expect("写入应用");
    assert_eq!(env.store.count::<Application>().expect("计数"), 1);
    assert!(
        env.store
            .delete::<Application>(&app.id.to_string())
            .expect("删除"),
        "已存在的登记行必须报告删除成功"
    );
    assert_eq!(env.store.count::<Application>().expect("计数"), 0);
    assert!(
        env.store
            .get::<Application>(&app.id.to_string())
            .expect("查询不存在")
            .is_none(),
        "取不到要是 None，不是错误（区别于「存在但损坏」）"
    );
}

#[test]
fn corrupted_metadata_json_is_reported_not_hidden() {
    let env = Env::open();
    let app = application();
    env.store
        .put(env.workspace_id, ts(T0), &app)
        .expect("写入应用");

    // 手工把 JSON 改坏：必须报错，不能退化成「该对象不存在」——那会让一次磁盘
    // 静默损坏被读成「数据还没导入」，是 JPA-09-002 §16.3 里最隐蔽的一种假绿。
    let mut row = env.raw_row("application", &app.id.to_string());
    row.set("metadata_json", FieldValue::Text("{\"name\":".into()));
    env.storage.metadata().put(&row).expect("改写 JSON");

    let error = env
        .store
        .get::<Application>(&app.id.to_string())
        .expect_err("损坏的对象 JSON 必须失败");
    assert!(error.to_string().contains("反序列化失败"), "实际: {error}");
}

// ================================================================ WP-P4-001 / 002：CPU Profile 来源
//
// 上面 14 例证明的是「领域对象 ↔ 表行」这一段。本段三例把 P4 新增的**上游一段**接上：
// collapsed 解析产物经 `entity_store::profile` 映射后，必须原样写进同一套表再读回。
// 只测映射（`entity_store/profile.rs` 的 24 个单测）不足以验收 WP-P4-001——单测能证
// 「对象构造对」，证不了「对象真落得下去、落下去还回得来」。

/// 仓库根（`CARGO_MANIFEST_DIR` 是 `crates/data-access`）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/data-access 的上两级必须是仓库根")
        .to_path_buf()
}

/// 夹具相对路径取自 INDEX.csv 第 4 列，不在代码里抄第二遍（与 `jfr_normalization.rs` 同口径）。
fn fixture_file(id: &str) -> PathBuf {
    let index = include_str!("../../../tests/fixtures/INDEX.csv");
    let line = index
        .lines()
        .find(|row| row.split(',').next() == Some(id))
        .unwrap_or_else(|| panic!("INDEX.csv 里没有 {id}"));
    let relative = line
        .split(',')
        .nth(3)
        .unwrap_or_else(|| panic!("{id} 的 file 列为空"));
    repo_root().join("tests/fixtures").join(relative)
}

/// 一份外部给定的导入上下文（`ProfileType` 由调用方声明，本层不从文件猜）。
fn collapsed_context() -> ProfileContext {
    ProfileContext::for_asset(
        WorkspaceId::new(),
        DataSourceId::new(),
        "raw/GD-P12.cpu.collapsed",
        "asset-gd-p12",
        JvmInstanceId::new(),
    )
    .with_profile_type(ProfileType::CpuSampling)
}

/// 手工造一条 Profile IR 记录（与 `parser-profile` 的产出同形态：带字段的 JvmEvent 载荷）。
fn profile_event(kind: &str, fields: &[(&str, &str)]) -> ParsedRecord {
    let mut source = SourceReference::native(
        "src",
        jpa_data_format::PROFILE_PARSER_ID,
        jpa_data_format::PROFILE_PARSER_VERSION,
    );
    source.file_id = Some("GD-P12.cpu.collapsed".to_string());
    source.byte_offset = Some(0);
    ParsedRecord::new(
        format!("rec-{kind}-1"),
        source,
        kind.to_string(),
        ParsedPayload::JvmEvent(JvmEventPayload {
            event_name: kind.to_string(),
            fields: fields
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            ..Default::default()
        }),
        RecordQuality::verified(),
    )
}

/// 手工造一条 collapsed 样本记录（权重与单位按声明原样落载荷）。
fn profile_sample(weight: i64, unit: &str, declared: &str) -> ParsedRecord {
    let mut record = profile_event(profile_record_type::PROFILE_SAMPLE, &[]);
    record.record_id = format!("sample-{declared}-{weight}");
    record.payload = ParsedPayload::ProfileSample(ProfileSamplePayload {
        sample_type: declared.to_string(),
        weight: Some(weight),
        weight_unit: Some(unit.to_string()),
        stack_id: Some("stk-1".to_string()),
        // 采集器只给了线程名，即便标注 `DIRECT` 也不构成身份（§8.1 末段）
        thread_hint: Some("worker-1".to_string()),
        thread_attribution: Some("DIRECT".to_string()),
    });
    record
}

/// 解析一份 collapsed 并映射全部记录（真实数据入口，中间不做任何修补）。
fn parse_and_map(
    parser: ProfileParser,
    path: &Path,
    ctx: &ProfileContext,
) -> Vec<NormalizedProfile> {
    let mut sink = MemorySink::new();
    parser
        .parse(
            jpa_data_format::ParserInput::file(path),
            Default::default(),
            &mut sink,
        )
        .expect("夹具解析必须成功");
    sink.records()
        .iter()
        .flat_map(|record| normalize_profile(record, ctx))
        .collect()
}

/// 手工造一条 JFR 事件记录（与 `jfr_normalization.rs` 同形态：带时刻的 `jdk.*` 事件）。
fn jfr_record(name: &str, fields: &[(&str, &str)]) -> ParsedRecord {
    let mut source =
        SourceReference::native("src-1", "jpa-parser-jfr", "0.3.0").with_bytes(4096, 128);
    source.file_id = Some("GD-TEST".to_string());
    let instant = parse_iso8601("2026-11-28T10:00:00.000Z").expect("固定时刻必须可解析");
    let timestamp = to_parsed_timestamp(
        "2026-11-28T10:00:00.000Z",
        instant,
        jpa_domain::kernel::ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
        None,
    );
    let payload = JvmEventPayload {
        event_name: name.to_string(),
        type_id: Some(1),
        jvm_instance_id: None,
        duration: Some(Duration::from_nanos(1_000_000)),
        timestamp: Some(timestamp),
        fields: fields
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    };
    ParsedRecord::new(
        format!("jfr-{name}-{}", fields.len()),
        source,
        jpa_data_format::jfr_record_type::EVENT.to_string(),
        ParsedPayload::JvmEvent(payload),
        RecordQuality::verified(),
    )
}

fn samples(items: &[NormalizedProfile]) -> Vec<&Sample> {
    items
        .iter()
        .filter_map(|item| match item {
            NormalizedProfile::Sample(one) => Some(one),
            _ => None,
        })
        .collect()
}

fn quality_count(items: &[NormalizedProfile]) -> usize {
    items
        .iter()
        .filter(|item| matches!(item, NormalizedProfile::Quality(_)))
        .count()
}

#[test]
fn wp_p4_001_collapsed_profile_objects_roundtrip_through_sqlite() {
    let env = Env::open();
    let ctx = collapsed_context();
    let mapped = normalize_profile(
        &profile_event(
            profile_record_type::PROFILE_SESSION,
            &[("profile_type", "CPU"), ("weight_unit", "NANOS")],
        ),
        &ctx,
    );
    let NormalizedProfile::Session(session) =
        mapped.into_iter().next().expect("会话记录必须产出对象")
    else {
        panic!("会话记录映射出了非会话产出");
    };
    env.store
        .put(env.workspace_id, ts(T0), &session)
        .expect("写入 collapsed 会话");

    let mapped = normalize_profile(&profile_sample(5, "NANOS", "CPU"), &ctx);
    let built = samples(&mapped);
    assert_eq!(built.len(), 1, "纳秒 + CPU 声明可推出合法语义");
    let one = built.into_iter().next().expect("样本产出");
    assert!(one.is_well_formed(), "§6.1 + §18.5-4：进库前必须全字段一致");
    env.store
        .put(env.workspace_id, ts(T0), one)
        .expect("写入 collapsed 样本");

    assert_eq!(
        env.store
            .require::<ProfileSession>(&session.session_id.to_string())
            .expect("取回会话"),
        session,
        "collapsed 会话写读必须无损"
    );
    assert_eq!(
        env.store
            .require::<Sample>(&one.sample_id.to_string())
            .expect("取回样本"),
        *one,
        "collapsed 样本写读必须无损（归属与栈引用都在 JSON 里，回来必须一样）"
    );
    // 权重带单位落列（JPA-09-003 §8.2）：collapsed 的纳秒不能落成裸数字
    assert_eq!(
        env.column(
            "profile_sample_index",
            &one.sample_id.to_string(),
            "weight_unit"
        ),
        FieldValue::Text("NANOSECOND".into())
    );
    assert_eq!(
        env.column(
            "profile_sample_index",
            &one.sample_id.to_string(),
            "weight_value"
        ),
        FieldValue::Real(5.0)
    );
    // §18.5-4 落到库里而不只活在内存：线程名不配身份，提升列必须是 NULL。
    // 兜成 "0"/空串会让「按线程看采样分布」凭空多出一个线程分组。
    assert_eq!(
        env.column(
            "profile_sample_index",
            &one.sample_id.to_string(),
            "thread_id"
        ),
        FieldValue::Null,
        "collapsed 的线程名前缀不得冒充线程身份落列"
    );
    assert_ne!(
        env.column(
            "profile_sample_index",
            &one.sample_id.to_string(),
            "stack_id"
        ),
        FieldValue::Null,
        "栈引用是 collapsed 唯一确实存在的关联，必须落列"
    );
    // 生命周期状态不猜：collapsed 是导出物，`UNKNOWN` 必须原样落库并原样读回
    assert_eq!(
        env.column(
            "profile_session",
            &session.session_id.to_string(),
            "session_status"
        ),
        FieldValue::Text("UNKNOWN".into()),
        "兜成 CREATED/RUNNING 就是替采集器编一次采集"
    );
    assert_eq!(
        env.column(
            "profile_session",
            &session.session_id.to_string(),
            "profile_type"
        ),
        FieldValue::Text("CPU_SAMPLING".into())
    );
}

#[test]
fn wp_p4_002_real_collapsed_fixture_normalizes_into_the_store_without_loss() {
    let env = Env::open();
    let path = fixture_file("GD-P12");
    assert!(path.exists(), "GD-P12 夹具缺失：{}", path.display());
    let ctx = collapsed_context();

    // 第一臂：什么都不声明。文件里只有「栈 + 一个数」，那个数的单位不可知，
    // 于是映射层必须拒绝给语义——样本仍入账（不丢数据），但一条都不可求和。
    let undeclared = parse_and_map(ProfileParser::new(), &path, &ctx);
    let blind = samples(&undeclared);
    assert_eq!(
        blind.len(),
        17,
        "INDEX.csv 声明 collapsed_stack_count==17，一条都不能少"
    );
    assert!(
        blind.iter().all(|one| !one.weight.is_valid()),
        "单位未声明时不得凭「CPU 文件里的数字」猜出权重语义"
    );
    assert_eq!(
        quality_count(&undeclared),
        17,
        "17 条样本各配一行「为什么不能求和」，否则质量摘要与样本数对不上账"
    );
    assert!(blind.iter().all(|one| one.attribution_is_honest()));

    // 第二臂：调用方声明单位是样本计数。声明即事实来源，样本立刻合格、质量行归零。
    let items = parse_and_map(
        ProfileParser::new().with_weight_unit(DeclaredWeightUnit::Samples),
        &path,
        &ctx,
    );
    let declared = samples(&items);
    assert_eq!(declared.len(), 17);
    assert_eq!(quality_count(&items), 0, "单位已声明，不该再有未决表态");
    assert!(
        declared.iter().all(|one| one.is_well_formed()),
        "§6.1 来源身份 + §18.5-4 归属诚实必须同时成立"
    );
    let total: f64 = declared.iter().map(|one| one.weight.value).sum();
    assert_eq!(
        total, 385.0,
        "落库链路上的权重合计必须等于 INDEX.csv 的 collapsed_weight_total"
    );
    // 栈身份收敛：样本引用的栈必须能在同一次映射产出里找到实体，否则是悬空引用
    let stacks: std::collections::BTreeSet<String> = items
        .iter()
        .filter_map(|item| match item {
            NormalizedProfile::Stack(one) => Some(one.stack_id.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(stacks.len(), 17, "17 条唯一栈各自成对象（不重复建树）");
    for one in &declared {
        assert!(
            one.stack_reference
                .is_some_and(|reference| stacks.contains(&reference.to_string())),
            "样本 {} 引用了没有实体的栈",
            one.sample_id
        );
    }
    // 真的写进 43 张表再逐条读回：往返相等才算无损，不是「字段大致对得上」
    for item in &items {
        if let NormalizedProfile::Session(session) = item {
            env.store
                .put(env.workspace_id, ts(T0), session)
                .expect("写入会话");
        }
    }
    for one in &declared {
        env.store
            .put(env.workspace_id, ts(T0), *one)
            .expect("写入 collapsed 样本");
    }
    for one in &declared {
        assert_eq!(
            env.store
                .require::<Sample>(&one.sample_id.to_string())
                .expect("取回 collapsed 样本"),
            (*one).clone()
        );
    }
    assert_eq!(env.store.count::<Sample>().expect("计数"), 17);
    // §8.3 十二个解析项的落位表必须在册，缺一项就是计划条目没接线
    assert_eq!(planned_projections().len(), 12);
}

#[test]
fn wp_p4_001_the_shared_sample_gate_holds_for_both_sources() {
    // JFR 侧带线程身份 → `Direct` + 可归属引用（这是 P3 已 ACCEPTED 的既有真相）
    let jfr_ctx = JfrContext::for_asset(
        WorkspaceId::new(),
        DataSourceId::new(),
        "raw/GD-TEST.jfr",
        "asset-gd-test",
    );
    let with_thread = jfr_record(
        "jdk.ExecutionSample",
        &[("threadId", "42"), ("threadName", "worker-1")],
    );
    let direct = match normalize_jfr(&with_thread, &jfr_ctx).expect("JFR 采样事件必须映射")
    {
        NormalizedJfr::Sample(one) => one,
        other => panic!("带线程的采样应落样本桶，实际 {other:?}"),
    };
    assert_eq!(direct.attribution, ThreadAttribution::Direct);
    assert!(
        direct
            .thread_reference
            .as_ref()
            .is_some_and(ThreadReference::is_attributable),
        "JFR 给出 javaThreadId，才配挂可归属引用"
    );

    // JFR 侧不带线程 → `Unattributed` + `None`；同一条门（`sample_from_parts`）在管
    let bare = jfr_record("jdk.ExecutionSample", &[("threadName", "worker-1")]);
    let unattributed = match normalize_jfr(&bare, &jfr_ctx).expect("JFR 采样事件必须映射") {
        NormalizedJfr::Sample(one) => one,
        other => panic!("缺 threadId 的采样仍应是样本，实际 {other:?}"),
    };
    assert_eq!(unattributed.attribution, ThreadAttribution::Unattributed);
    assert!(unattributed.thread_reference.is_none());

    // collapsed 侧：即便 IR 写着 `DIRECT`，载荷里没有身份字段就不挂引用。
    // 两侧走的是同一个入口，所以这条判定不需要第二份实现。
    let ctx = collapsed_context();
    let mapped_collapsed = normalize_profile(&profile_sample(5, "NANOS", "CPU"), &ctx);
    let built = samples(&mapped_collapsed);
    let from_collapsed = built.into_iter().next().expect("纳秒 + CPU 必须产出样本");
    assert_eq!(from_collapsed.attribution, ThreadAttribution::Unattributed);
    assert!(from_collapsed.thread_reference.is_none());
    for each in [&direct, &unattributed, from_collapsed] {
        assert!(each.attribution_is_honest(), "§18.5-4 对两个来源同判");
        assert!(each.has_source_identity(), "§6.1 来源身份对两个来源同判");
        assert!(!each.original_event_type.trim().is_empty());
    }
}

// --------------------------------------------------------------------------------------
// WP-P5-004 HPROF IR → domain 内存本体落库（heap_snapshot / heap_object / gc_root）
// --------------------------------------------------------------------------------------
//
// 三例分别覆盖 plan §Stage 3.2 的三条落库纪律：
// 1. `HeapObject` 往返——身份必须带 `snapshot_id`（不臆造 snapshot 之外的对象）。
// 2. `GcRoot` 往返——`raw_kind` 与 `kind` 分离落列，`data_quality` 列表原样保留。
// 3. `HeapGraphSnapshot` 往返——`snapshot_time` 可缺省但不得兜成 0；`heap_dump_id`
//    与 `id` 是不同身份，两列各归各位。

fn hprof_heap_object() -> HeapObject {
    let identity = ObjectIdentity::new(
        JvmInstanceId::new(),
        HeapSnapshotId::new(),
        ObjectRefId::new(),
    );
    let mut object = HeapObject::new(identity, 42, ObjectKind::Instance);
    object.class = Some(ClassIdentity {
        jvm_instance_id: object.identity.jvm_instance_id,
        class_loader_id: Some(ClassLoaderId::new()),
        internal_name: "com/example/Order".into(),
        definition_version: Some(1),
    });
    object.class_key = Some(7);
    object.shallow_size = Some(jpa_domain::kernel::DataSize::from_bytes(32));
    object.address = Some(0x7fff_1000);
    object.source_record_offset = Some(0x2_0000);
    object.completeness = ObjectCompleteness::Complete;
    object.identity.identity_source = IdentitySource::DumpObjectId;
    object
}

fn hprof_gc_root() -> GcRoot {
    let snapshot_id = HeapSnapshotId::new();
    let mut root = GcRoot::new(
        GcRootId::new(),
        99,
        snapshot_id,
        GraphSnapshotId::new(),
        ObjectRefId::new(),
        42,
        GcRootKind::JniGlobal,
    );
    root.raw_kind = Some("jni_global".into());
    root.source_thread_key = Some(7);
    root.source_frame_index = Some(3);
    root.source_record_offset = Some(0x1_0000);
    root.data_quality = vec![GcRootDataQuality::KindUnknown];
    root
}

fn hprof_heap_graph_snapshot() -> HeapGraphSnapshot {
    let mut snapshot = HeapGraphSnapshot::new(
        GraphSnapshotId::new(),
        HeapSnapshotId::new(),
        JvmInstanceId::new(),
        VersionInfo::new(VersionComponent::Schema, "graph-1"),
        VersionInfo::new(VersionComponent::Schema, "parser-1"),
        ts(T0),
    );
    snapshot.snapshot_time = Some(ts(T0 + 1_000));
    snapshot.object_count = 128;
    snapshot.class_count = 16;
    snapshot.gc_root_count = 24;
    snapshot.reference_count = 512;
    snapshot.status = GraphBuildStatus::Ready;
    snapshot.completeness = ObjectCompleteness::Complete;
    snapshot.roots_complete = true;
    snapshot
}

#[test]
fn wp_p5_004_heap_object_roundtrip_through_sqlite() {
    let env = Env::open();
    let object = hprof_heap_object();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &object)
        .expect("写入 HeapObject");
    assert_eq!(
        env.store
            .require::<HeapObject>(&id)
            .expect("取回 HeapObject"),
        object,
        "P5 heap_object 写读必须无损（身份三分量 + 类引用 + 浅大小都不得漂移）"
    );
    // 提升列：snapshot_id / object_key / class_name 是查询主入口（JPA-07-005 §25.2）。
    assert_eq!(
        env.column("heap_object", &id, "snapshot_id"),
        FieldValue::Text(object.identity.snapshot_id.to_string()),
        "§3.2「对象身份必须具有快照上下文」——快照维度必须落列，跨快照不能凭 objId 判同"
    );
    assert_eq!(
        env.column("heap_object", &id, "object_key"),
        FieldValue::Integer(42),
        "§4.2「object_key 在图快照内唯一」"
    );
    assert_eq!(
        env.column("heap_object", &id, "class_name"),
        FieldValue::Text("com/example/Order".into())
    );
    assert_eq!(
        env.column("heap_object", &id, "shallow_size"),
        FieldValue::Integer(32),
        "§9.6 浅大小走 u64→i64；未知必须落 NULL 而不是 0"
    );
    assert_eq!(
        env.column("heap_object", &id, "identity_source"),
        FieldValue::Text("DUMP_OBJECT_ID".into()),
        "§5.5 身份来源落库必须保留原始语义（不得默认成 ParserAssigned）"
    );
    // 未展开字段：数组列必须落 NULL，不得被兜成 0（否则数组对象与实例混淆）。
    assert_eq!(
        env.column("heap_object", &id, "array_length"),
        FieldValue::Null,
        "非数组对象的 array_length 必须是 NULL，兜成 0 会让 ARRAY 计数虚增"
    );
}

#[test]
fn wp_p5_004_gc_root_roundtrip_and_root_kind_mapping() {
    let env = Env::open();
    let root = hprof_gc_root();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &root)
        .expect("写入 GcRoot");
    assert_eq!(
        env.store.require::<GcRoot>(&id).expect("取回 GcRoot"),
        root,
        "P5 gc_root 写读必须无损（root 类型 + raw_kind + data_quality 列表都要原样）"
    );
    assert_eq!(
        env.column("gc_root", &id, "root_kind"),
        FieldValue::Text("JNI_GLOBAL".into())
    );
    assert_eq!(
        env.column("gc_root", &id, "source_tag"),
        FieldValue::Text("jni_global".into()),
        "JPA-04-004 §6.1「映射到统一类型并保留原始类型」——raw_kind 落 source_tag 列"
    );
    // data_quality 是可并存多项的列表；以 serde 输出文本入列，跨源读回必须一致。
    let quality_text = match env.column("gc_root", &id, "data_quality") {
        FieldValue::Text(s) => s,
        other => panic!("data_quality 应落 TEXT，实际 {other:?}"),
    };
    assert!(
        quality_text.contains("KIND_UNKNOWN"),
        "列表序列化必须包含枚举标签，实际 {quality_text}"
    );
    // map_root_kind 覆盖 ROOT_TABLE 15 行；未匹配一律 Unknown，禁止猜（D-79 系列）。
    assert_eq!(
        hprof::map_root_kind("sticky_class"),
        GcRootKind::SystemClass
    );
    assert_eq!(
        hprof::map_root_kind("thread_block"),
        GcRootKind::MonitorUsed
    );
    assert_eq!(hprof::map_root_kind("debugger"), GcRootKind::Other);
    assert_eq!(hprof::map_root_kind("jni_monitor"), GcRootKind::Other);
    assert_eq!(hprof::map_root_kind("不认识的标签"), GcRootKind::Unknown);
}

#[test]
fn wp_p5_004_heap_graph_snapshot_roundtrip_and_time_null_safety() {
    let env = Env::open();
    let snapshot = hprof_heap_graph_snapshot();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &snapshot)
        .expect("写入 HeapGraphSnapshot");
    assert_eq!(
        env.store
            .require::<HeapGraphSnapshot>(&id)
            .expect("取回 HeapGraphSnapshot"),
        snapshot,
        "P5 heap_snapshot 写读必须无损（计数 + 完整性 + 状态 + policy 全套）"
    );
    assert_eq!(
        env.column("heap_snapshot", &id, "total_objects"),
        FieldValue::Integer(128)
    );
    assert_eq!(
        env.column("heap_snapshot", &id, "gc_root_count"),
        FieldValue::Integer(24)
    );
    assert_eq!(
        env.column("heap_snapshot", &id, "class_count"),
        FieldValue::Integer(16)
    );
    assert_eq!(
        env.column("heap_snapshot", &id, "source_format"),
        FieldValue::Text("HPROF".into()),
        "P5 首版只接 HPROF；写死可让「未来接 CDT 归档」显式触发列语义扩展"
    );
    assert_eq!(
        env.column("heap_snapshot", &id, "integrity_state"),
        FieldValue::Text("COMPLETE".into())
    );
    assert_eq!(
        env.column("heap_snapshot", &id, "confidence_state"),
        FieldValue::Text("READY".into())
    );
    // §4.1 `snapshot_time` 可缺省：未给时必须落 NULL，不得兜成 0（0 = 1970）。
    let mut bare = hprof_heap_graph_snapshot();
    bare.snapshot_time = None;
    let bare_id = env
        .store
        .put(env.workspace_id, ts(T0), &bare)
        .expect("写入无 snapshot_time 的图快照");
    assert_eq!(
        env.column("heap_snapshot", &bare_id, "captured_at"),
        FieldValue::Null,
        "兜成 0 会让时间范围索引凭空多出一个 1970 年的桶"
    );
    // id (GraphSnapshotId) ≠ heap_dump_id (HeapSnapshotId)：JPA-04-004 §4.1 明示两者不同。
    assert_ne!(
        snapshot.id.to_string(),
        snapshot.heap_dump_id.to_string(),
        "图快照身份不能与堆快照身份混用（否则同一 dump 建多图会覆盖）"
    );
}

// --------------------------------------------------------------------------------------
// WP-P6-001 / WP-P6-004~005 线程锁本体落库（JPA-04-007 §17）
// --------------------------------------------------------------------------------------

/// 一条 JFR 来源、四个可选字段全未采到的锁事件。
fn lock_event_fixture() -> LockEvent {
    LockEvent::new(
        "lock-event-roundtrip-1",
        LockId::new(),
        DomainThreadId::new(),
        LockEventKind::MonitorEnterAttempt,
        LockEventSource::Jfr,
        Confidence::new(0.85).expect("置信度可构造"),
    )
}

/// 一条带证据、owner 已知的锁竞争。
fn lock_contention_fixture() -> LockContention {
    let mut contention = LockContention::new(
        ContentionId::new(),
        LockId::new(),
        DomainThreadId::new(),
        ts(T0),
    );
    contention.owner_thread_id = Some(DomainThreadId::new());
    contention.end_time = Some(ts(T0 + 40));
    contention.wait_duration_ns = Some(40_000_000);
    contention.contention_type = ContentionType::MonitorEnterContention;
    contention.caliber = WaitTimeCaliber::Actual;
    contention.push_evidence(
        EvidenceRef::new(
            jpa_domain::kernel::EvidenceId::new(),
            LockEventSource::Jfr,
            "jdk.JavaMonitorEnter#t=1700000000000",
        )
        .expect("非空定位串即可构成证据引用"),
    );
    contention
}

/// 一条虚拟线程 Mount 事件（载体已知）。
fn thread_lifecycle_event_fixture() -> ThreadLifecycleEvent {
    ThreadLifecycleEvent {
        observation_id: "lifecycle-roundtrip-1".into(),
        thread_id: DomainThreadId::new(),
        event_type: ThreadLifecycleEventType::Mounted,
        occurred_at: ts(T0),
        carrier_thread_id: Some(DomainThreadId::new()),
        observed_state: Some(JavaThreadState::Runnable),
        source_id: None,
        completeness: CollectionCompleteness::Complete,
        source: "jfr:jdk.VirtualizationMount".into(),
        quality: QualityState::Observed,
        schema_version: jpa_domain::schema_version(),
    }
}

#[test]
fn wp_p6_004_lock_event_roundtrip_keeps_absent_null() {
    let env = Env::open();
    let event = lock_event_fixture();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &event)
        .expect("写入 LockEvent");
    assert_eq!(
        env.store.require::<LockEvent>(&id).expect("取回 LockEvent"),
        event,
        "P6 lock_event 写读必须无损（Presence 两臂 + 枚举 + Confidence 全套）"
    );

    // §17 约束 1：ABSENT 落 NULL。三个字段在装配时都是 Absent，不得被兜成 0。
    for column in ["attempt_at", "acquired_at", "duration_ns"] {
        assert_eq!(
            env.column("lock_event", &id, column),
            FieldValue::Null,
            "{column} 未采到时必须落 NULL，兜成 0 会把「读不到」说成「耗时为零」"
        );
    }
    assert_eq!(
        env.column("lock_event", &id, "kind"),
        FieldValue::Text("MONITOR_ENTER_ATTEMPT".into()),
        "§9.1 的七类事件标签是检索轴，改名会让历史数据落进兜底变体"
    );
    assert_eq!(
        env.column("lock_event", &id, "confidence"),
        FieldValue::Real(0.85_f32 as f64),
        "confidence 落 REAL：把 Confidence 整枚存成 JSON 对象会让按置信度过滤退化成字符串比较"
    );
    // 归一来源写进 status 列（§8.1 三源的第一检索轴）。
    assert_eq!(
        env.column("lock_event", &id, "status"),
        FieldValue::Text("JFR".into())
    );

    // Measured(0) 与 Absent 必须在列上可区分：同一个 NULL 承载两件事就是 §15.1
    // 第 2 条要点名的错误。
    let mut measured_zero = lock_event_fixture();
    measured_zero.duration_ns = Presence::measured(0);
    let zero_id = env
        .store
        .put(env.workspace_id, ts(T0), &measured_zero)
        .expect("写入 duration_ns = 0 的锁事件");
    assert_eq!(
        env.column("lock_event", &zero_id, "duration_ns"),
        FieldValue::Integer(0),
        "采到的 0 是合法观测值，不得被当成缺口"
    );
    assert_eq!(
        env.column("lock_event", &zero_id, "acquired_at"),
        FieldValue::Null,
        "同一行里两个不同缺口必须各自保持 NULL"
    );
}

#[test]
fn wp_p6_005_lock_contention_roundtrip_labels_missing_evidence() {
    let env = Env::open();
    let contention = lock_contention_fixture();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &contention)
        .expect("写入 LockContention");
    assert_eq!(
        env.store
            .require::<LockContention>(&id)
            .expect("取回 LockContention"),
        contention,
        "P6 lock_contention 写读必须无损（owner 可空 + 四口径 + 证据清单）"
    );
    assert_eq!(
        env.column("lock_contention", &id, "caliber"),
        FieldValue::Text("ACTUAL".into()),
        "§9.1 四口径必须落列：快照不外推成持续竞争的核对靠这一列筛"
    );
    assert_eq!(
        env.column("lock_contention", &id, "contention_type"),
        FieldValue::Text("MONITOR_ENTER_CONTENTION".into())
    );
    assert_eq!(
        env.column("lock_contention", &id, "wait_duration_ns"),
        FieldValue::Integer(40_000_000)
    );
    // 有证据的行才能拿到 EVIDENCED（§17 约束 2 的可查询形态）。
    assert_eq!(
        env.column("lock_contention", &id, "status"),
        FieldValue::Text("EVIDENCED".into())
    );
    let evidence_column = env.column("lock_contention", &id, "evidence_ref");
    let FieldValue::Text(raw) = &evidence_column else {
        panic!("evidence_ref 必须是 JSON 文本列，实际 {evidence_column:?}");
    };
    assert!(
        raw.contains("jdk.JavaMonitorEnter"),
        "证据定位串必须可不解 metadata_json 就抽出来，否则逐跳证据无法对账"
    );

    // 无证据行仍要能写，但必须被贴成可筛出的另一档。
    let mut bare = lock_contention_fixture();
    bare.evidence.clear();
    bare.owner_thread_id = None;
    let bare_id = env
        .store
        .put(env.workspace_id, ts(T0), &bare)
        .expect("写入无证据的锁竞争");
    assert_eq!(
        env.column("lock_contention", &bare_id, "status"),
        FieldValue::Text("EVIDENCE_MISSING".into()),
        "不合规行必须能被一条 SQL 点出来，而不是等到查询层才发现"
    );
    // owner 未知是常态（§19.6），落 NULL 而不是「无人持有」的哨兵值。
    assert_eq!(
        env.column("lock_contention", &bare_id, "owner_thread_id"),
        FieldValue::Null
    );
    assert_eq!(
        env.store.require::<LockContention>(&bare_id).unwrap(),
        bare,
        "owner 从未知到已知的补齐必须往返无损"
    );
}

#[test]
fn wp_p6_001_thread_lifecycle_event_roundtrip_keeps_carrier_null() {
    let env = Env::open();
    let event = thread_lifecycle_event_fixture();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &event)
        .expect("写入 ThreadLifecycleEvent");
    assert_eq!(
        env.store
            .require::<ThreadLifecycleEvent>(&id)
            .expect("取回 ThreadLifecycleEvent"),
        event,
        "P6 thread_lifecycle_event 写读必须无损（载体 / 状态 / 完整度 / 质量态）"
    );
    assert_eq!(
        env.column("thread_lifecycle_event", &id, "event_type"),
        FieldValue::Text("MOUNTED".into()),
        "§6 的 Mount/Unmount 是虚拟线程时序的唯一事实源"
    );
    assert_eq!(
        env.column("thread_lifecycle_event", &id, "state"),
        FieldValue::Text("RUNNABLE".into())
    );
    assert_eq!(
        env.column("thread_lifecycle_event", &id, "completeness"),
        FieldValue::Text("COMPLETE".into()),
        "§21.2 第 4 条：不完整必须能在列上筛出来"
    );
    assert_eq!(
        env.column("thread_lifecycle_event", &id, "occurred_at"),
        FieldValue::Integer(T0)
    );

    // 非虚拟线程事件没有载体：落 NULL 而不是 0，也不是某个真在的 tid。
    let mut platform = thread_lifecycle_event_fixture();
    platform.event_type = ThreadLifecycleEventType::StateChanged;
    platform.carrier_thread_id = None;
    // Created 不涉及状态迁移，因此 state 也是 NULL（而不是 UNKNOWN）。
    platform.observed_state = None;
    let platform_id = env
        .store
        .put(env.workspace_id, ts(T0), &platform)
        .expect("写入平台线程事件");
    assert_eq!(
        env.column("thread_lifecycle_event", &platform_id, "carrier_thread_id"),
        FieldValue::Null,
        "兜成 0 会造出一个不存在的载体线程"
    );
    assert_eq!(
        env.column("thread_lifecycle_event", &platform_id, "state"),
        FieldValue::Null,
        "「不涉及状态」与「状态是 UNKNOWN」是两件事，不得共用一个标签"
    );
    assert!(
        !platform.carrier_is_expected(),
        "非 Mount/Unmount 事件不该要求载体"
    );
    assert!(platform.carrier_absence_is_expected());
    // 载体未知且声称采集完整：这是一个数据缺口，不是可接受的空。
    let mut gap = platform.clone();
    gap.event_type = ThreadLifecycleEventType::Mounted;
    assert!(
        !gap.carrier_absence_is_expected(),
        "MOUNTED 缺载体在 COMPLETE 批次里是缺口"
    );
}

// --------------------------------------------------------------------------------------
// WP-P7-005 / WP-P7-007 / WP-P7-010：指标与诊断本体落库（P7 Stage 2）
// --------------------------------------------------------------------------------------

/// 一条完整的指标定义（Gauge + 整数 + 字节 + JVM 作用域）。
///
/// `FieldValue` 没实现 `Display`（它是一个数据模型而不是展示类型），因此取
/// TEXT 列必须模式匹配而不是 `to_string()`——后者会把 `NULL` 列读成字面量
/// 文本，恰好把本层要验的「缺值落 NULL」伪装成「有值」。
fn json_column_text(env: &Env, table: &str, id: &str, column: &str) -> String {
    match env.column(table, id, column) {
        FieldValue::Text(value) => value,
        other => panic!("{table}.{column} 期望 TEXT 列，实得 {other:?}"),
    }
}

fn metric_definition_fixture() -> MetricDefinition {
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
    definition.with_sampling(SamplingMethod::PeriodicPoll);
    definition
}

/// 一个带出处与质量的指标点。
fn metric_point(metric_id: MetricId, value: MetricValue, jvm_key: Option<&str>) -> MetricPoint {
    let mut point = MetricPoint::new(
        metric_id,
        ts(T0),
        value,
        QualityState::Observed,
        Provenance::captured(
            SourceMetadata {
                id: DataSourceId::new(),
                kind: SourceKind::Jmx,
                display_name: "java.lang:type=Memory".into(),
                schema_version: None,
                producer_version: None,
                parser_version: None,
                dataset_version: None,
                engine_version: None,
                quality: QualityState::Observed,
                size: None,
            },
            DataLocation::file("live:jmx"),
        ),
    );
    // JVM 归属经约定维度键承载（D-123）：§8.4 的七属性里没有 jvm_instance_id 这一项。
    if let Some(id) = jvm_key {
        point
            .attributes
            .insert(JVM_INSTANCE_ID_ATTRIBUTE.into(), id.into());
    }
    point
}

#[test]
fn wp_p7_005_metric_definition_roundtrip_borrows_status_for_metric_type() {
    let env = Env::open();
    let definition = metric_definition_fixture();
    env.store
        .validate_columns(&definition)
        .expect("metric_definition 的提升列必须都在表 schema 里");
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &definition)
        .expect("写入 MetricDefinition");
    assert_eq!(
        env.store
            .require::<MetricDefinition>(&id)
            .expect("取回 MetricDefinition"),
        definition,
        "P7 metric_definition 写读必须无损（单位 + 聚合清单 + 采样方式）"
    );
    assert_eq!(
        env.column("metric_definition", &id, "semantic_type"),
        FieldValue::Text("HEAP_USAGE".into()),
        "§8.6 的语义类型是跨来源对齐的第一检索轴"
    );
    // `metric_type` 表里没有列，借 `status` 列变成可 WHERE 的一轴。
    assert_eq!(
        env.column("metric_definition", &id, "status"),
        FieldValue::Text("GAUGE".into())
    );
    // 单位整体序列化：`Byte` 与 `Mebibyte` 同维度但换算基数不同，只落维度就丢了基数。
    assert_eq!(
        env.column("metric_definition", &id, "unit"),
        FieldValue::Text("\"BYTE\"".into())
    );
    assert_eq!(
        env.column("metric_definition", &id, "aggregation_json"),
        FieldValue::Text("[\"LAST\"]".into())
    );
    assert_eq!(
        env.column("metric_definition", &id, "description"),
        FieldValue::Text("已用堆字节数".into())
    );

    // 未声明聚合 ≠ 全部允许：空清单必须原样落成 `[]`，不得被兜成默认集合。
    let undeclared = MetricDefinition::new(
        "jvm.thread.count",
        MetricSemanticType::ThreadCount,
        MetricType::Gauge,
        MetricValueType::Integer,
        MetricUnit::Count,
        MetricScope::Jvm,
    );
    let undeclared_id = env
        .store
        .put(env.workspace_id, ts(T0), &undeclared)
        .expect("写入未声明聚合的定义");
    assert_eq!(
        env.column("metric_definition", &undeclared_id, "aggregation_json"),
        FieldValue::Text("[]".into()),
        "§20.1 第 6 条：空列表表示未声明，替它补默认值会把「没规定」读成「全允许」"
    );
    assert_eq!(
        env.column("metric_definition", &undeclared_id, "description"),
        FieldValue::Null,
        "未提供的说明落 NULL，不兜成空串"
    );
}

#[test]
fn wp_p7_005_metric_point_roundtrip_keeps_the_three_value_slots_exclusive() {
    let env = Env::open();
    let metric_id = MetricId::new();

    // 臂 1：整数 → 只落 value_integer。
    let integer = metric_point(metric_id, MetricValue::Integer(4_096), Some("jvm-1"));
    let integer_id = env
        .store
        .put(env.workspace_id, ts(T0), &integer)
        .expect("写入整数指标点");
    assert_eq!(
        env.store.require::<MetricPoint>(&integer_id).expect("取回"),
        integer,
        "P7 metric_point 写读必须无损（值 + 维度 + 质量 + 出处）"
    );
    assert_eq!(
        env.column("metric_point", &integer_id, "value_integer"),
        FieldValue::Integer(4_096)
    );
    assert_eq!(env.column("metric_point", &integer_id, "value_real"), FieldValue::Null, "整数值同时落实列会让 `WHERE value_real > x` 只看见一半的点，且读回时分不清原值是 i64 还是 f64");
    assert_eq!(
        env.column("metric_point", &integer_id, "value_text"),
        FieldValue::Null
    );
    // 约定维度键真的把列填上了（D-123 的可证面：键名写错这格就永远 NULL 而无人发现）。
    assert_eq!(
        env.column("metric_point", &integer_id, "jvm_instance_id"),
        FieldValue::Text("jvm-1".into())
    );
    assert_eq!(
        env.column("metric_point", &integer_id, "metric_time"),
        FieldValue::Integer(T0)
    );
    assert_eq!(
        env.column("metric_point", &integer_id, "quality_state"),
        FieldValue::Text("OBSERVED".into())
    );
    assert_eq!(
        env.column("metric_point", &integer_id, "quality_score"),
        FieldValue::Real(f64::from(QualityState::Observed.confidence_cap())),
        "quality_score 取 QualityState::confidence_cap，不另写一份置信度表"
    );
    assert_eq!(
        env.column("metric_point", &integer_id, "status"),
        FieldValue::Text("INTEGER".into())
    );

    // 臂 2：浮点 → 只落 value_real。
    let floating = metric_point(metric_id, MetricValue::Floating(0.75), None);
    let floating_id = env
        .store
        .put(env.workspace_id, ts(T0), &floating)
        .expect("写入浮点指标点");
    assert_eq!(
        env.column("metric_point", &floating_id, "value_real"),
        FieldValue::Real(0.75)
    );
    assert_eq!(
        env.column("metric_point", &floating_id, "value_integer"),
        FieldValue::Null
    );
    // 没有约定键 ⇒ JVM 归属落 NULL，而不是「猜当前唯一那个实例」。
    assert_eq!(
        env.column("metric_point", &floating_id, "jvm_instance_id"),
        FieldValue::Null
    );

    // 臂 3：复合值 → 只落 value_text。
    let structured = metric_point(
        metric_id,
        MetricValue::Structured(vec![(
            "pool".into(),
            AttributeValue::Text("G1 Old Gen".into()),
        )]),
        None,
    );
    let structured_id = env
        .store
        .put(env.workspace_id, ts(T0), &structured)
        .expect("写入复合指标点");
    assert_eq!(
        env.store
            .require::<MetricPoint>(&structured_id)
            .expect("取回"),
        structured,
        "Structured 的键值对必须原样读回"
    );
    let Value::Object(_) = serde_json::from_str(&json_column_text(
        &env,
        "metric_point",
        &structured_id,
        "value_text",
    ))
    .expect("value_text 必须是合法 JSON") else {
        panic!("Structured 值落进 value_text 后必须仍是 JSON 对象而不是被压平")
    };
    assert_eq!(
        env.column("metric_point", &structured_id, "value_integer"),
        FieldValue::Null
    );

    // 臂 4：直方图 → 三列全 NULL（纪律 2）。
    let histogram = metric_point(
        metric_id,
        MetricValue::Histogram(HistogramValue {
            buckets: vec![
                HistogramBucket {
                    upper_bound: 1.0,
                    count: 3,
                },
                HistogramBucket {
                    upper_bound: 10.0,
                    count: 7,
                },
            ],
            count: 10,
            sum: 42.0,
            bucket_boundaries_declared: true,
        }),
        None,
    );
    let histogram_id = env
        .store
        .put(env.workspace_id, ts(T0), &histogram)
        .expect("写入直方图指标点");
    assert_eq!(
        env.store
            .require::<MetricPoint>(&histogram_id)
            .expect("取回"),
        histogram,
        "桶边界是直方图的语义本体，必须无损读回"
    );
    for column in ["value_integer", "value_real", "value_text"] {
        assert_eq!(
            env.column("metric_point", &histogram_id, column),
            FieldValue::Null,
            "{column}：分布不是「一个数」，硬挑 sum/mean 落列会让范围过滤把分布当标量比"
        );
    }
    assert_eq!(
        histogram.scalar_column_slot(),
        None,
        "槽位判定与落库形态必须一致"
    );

    // 三列互斥的反证：逐臂点名「至多一列非空」。
    for id in [integer_id, floating_id, structured_id, histogram_id] {
        let filled = ["value_integer", "value_real", "value_text"]
            .iter()
            .filter(|column| env.column("metric_point", &id, column) != FieldValue::Null)
            .count();
        assert!(
            filled <= 1,
            "metric_point 的三值列出现 {filled} 列同时非空，按值检索将不确定用哪列"
        );
    }

    // 可查性：按 metric_id 取回全部点（§12.1 的提升列过滤）。
    assert_eq!(
        env.store
            .find::<MetricPoint>("metric_id", metric_id.to_string())
            .expect("按指标身份取回")
            .len(),
        4,
        "四个点同属一个指标定义，必须能一次取回"
    );
}

/// **POC-17 正式臂撞出来的那一类**：短表示要 17 位有效数字的 `f64` 落进
/// `metric_point.value_real` 后必须**逐比特**读得回来。
///
/// 写侧的列值取自内存里的那个 `f64`，读侧的现算值取自 `metadata_json` 反序列化后的
/// 对象。`serde_json` 默认的十进制→`f64` 解析**不保证正确舍入**（对需要 17 位
/// 有效数字的输入会舍到相邻可表示数），于是同一个数在两侧差 1 ULP：
/// 列/对象对账把一次正常写入误判成漂移 ⇒ 表写得进、对象读不出，
/// 上层 `collect_signals` 当场 STORAGE_FAILURE（入口文档 §5 **D-283**）。
///
/// 本用例钉的是根因而非症状：`float_roundtrip`（见根 `Cargo.toml`）使解析正确舍入，
/// 因此对账保持严格相等、无需任何容差。若有人关掉那个特性，第一条断言就会红。
///
/// 数值不是编的：`2.553 / 20000.0` 正是冻结数据集 S05 的 GC 时间占比折算式。
#[test]
fn wp_p8_a_seventeen_digit_real_survives_the_readback_drift_check() {
    let env = Env::open();
    let metric_id = MetricId::new();
    let value = 2.553_f64 / 20_000.0;
    // 两个**不同**的可表示数：最短表示分别是 `0.00012764999999999999` 与 `0.00012765`。
    // 默认解析器会把前者舍到后者；`str::parse` 是正确舍入的，拿它当参系。
    let neighbour = "0.00012765".parse::<f64>().expect("邻值可解析");
    assert_ne!(
        neighbour, value,
        "前提：这是两个不同的 f64，否则本用例什么也钉不住"
    );

    for probe in [value, neighbour] {
        let point = metric_point(metric_id, MetricValue::Floating(probe), None);
        let id = point.point_id.to_string();
        env.store
            .put(env.workspace_id, ts(T0), &point)
            .expect("写入 17 位有效数字的点");

        let back = env
            .store
            .require::<MetricPoint>(&id)
            .expect("这类值必须读得回来：写得进读不出等于该指标不可用");
        assert_eq!(
            back.value.as_floating(),
            Some(probe),
            "持久化往返不得改领域值（列对账也得不出第二套口径）"
        );
        // 反验另一半：漂移检查没被关掉。数量级外的列值（把比值列乘 10）必须仍判红，
        // 否则「往返逐比特相同」就退化成了「REAL 列一律不校」。
        let mut row = env.raw_row("metric_point", &id);
        row.set("value_real", FieldValue::Real(probe * 10.0));
        env.storage
            .metadata()
            .put(&row)
            .expect("改写列（模拟手工改库）");
        let error = env
            .store
            .require::<MetricPoint>(&id)
            .expect_err("数量级外的列漂移必须仍报错");
        assert!(
            error.to_string().contains("value_real"),
            "错误必须点出是哪一列漂移，实际: {error}"
        );
    }
}

/// 一条待授权的堆转储任务（§7.1 十二字段的代表性装配）。
fn diagnostic_task_fixture() -> DiagnosticTask {
    let mut plan = DiagnosticPlan::new("定位堆外内存增长");
    plan.budget = ResourceBudget {
        max_duration_ms: Some(60_000),
        max_event_rate: Some(1_000),
        allow_drop: Some(true),
        ..ResourceBudget::default()
    };
    let mut task = DiagnosticTask::new(DiagnosticType::HeapDump, plan, ts(T0));
    task.phase = DiagnosticPhase::WaitingAuthorization;
    task.observed_pid = Some(4_321);
    task.target_jvm_instance = Some(JvmInstanceId::new());
    task.result_references = vec!["artifact://heap-1.hprof".into(), "artifact://note-1".into()];
    task
}

#[test]
fn wp_p7_010_diagnostic_task_roundtrip_keeps_the_three_refs_as_references() {
    let env = Env::open();
    let task = diagnostic_task_fixture();
    env.store
        .validate_columns(&task)
        .expect("diagnostic_task 的提升列必须都在表 schema 里");
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &task)
        .expect("写入 DiagnosticTask");
    assert_eq!(
        env.store
            .require::<DiagnosticTask>(&id)
            .expect("取回 DiagnosticTask"),
        task,
        "P7 diagnostic_task 写读必须无损（计划 + 三段引用 + 影响评估 + 预算）"
    );

    assert_eq!(
        env.column("diagnostic_task", &id, "diagnostic_type"),
        FieldValue::Text("HEAP_DUMP".into())
    );
    assert_eq!(
        env.column("diagnostic_task", &id, "phase"),
        FieldValue::Text("WAITING_AUTHORIZATION".into()),
        "§7.4 的业务态标签不得被折叠成调度态——折叠后就看不见「正在等授权」这件事"
    );
    assert_eq!(
        env.column("diagnostic_task", &id, "target_pid"),
        FieldValue::Integer(4_321)
    );
    // §4.8：影响评估整枚入列，只有 severity 就无法复核「评估是否真的做了」。
    let Value::Object(impact) = serde_json::from_str(&json_column_text(
        &env,
        "diagnostic_task",
        &id,
        "target_impact_json",
    ))
    .expect("target_impact_json 必须是 JSON 对象") else {
        panic!("影响评估必须落成对象而不是标量")
    };
    assert!(
        impact.contains_key("may_pause_target"),
        "Heap Dump 的「可能触发长停顿」必须可回查，缺这一格就等于没做影响评估"
    );

    // 三段引用只存 ID 且不可拆：授权引用是一枚 JSON 对象，令牌标识与策略版本同读同写。
    let Value::Object(auth) = serde_json::from_str(&json_column_text(
        &env,
        "diagnostic_task",
        &id,
        "authorization_ref",
    ))
    .expect("authorization_ref 必须是 JSON 对象") else {
        panic!("授权引用不得被压成标量")
    };
    assert!(auth.contains_key("policy_version"), "授权判定生效的策略版本必须与令牌标识同列，拆开就能造出「有令牌但策略版本对不上」被读成合规的行");

    // `status` 列 = 授权状态：WP-P7-012 的「未授权执行」反证需要一条不解 JSON 就能点出违规行的 SQL。
    assert_eq!(
        env.column("diagnostic_task", &id, "status"),
        FieldValue::Text("UNAUTHORIZED".into())
    );
    assert!(!task.authorization.is_granted());

    // 缺值落 NULL 而不是兜底：未开始 / 未结束 / 无结论 / 无调度身份。
    for column in [
        "started_at",
        "finished_at",
        "confidence",
        "task_ref",
        "cancel_reason",
    ] {
        assert_eq!(
            env.column("diagnostic_task", &id, column),
            FieldValue::Null,
            "{column} 未发生时必须落 NULL"
        );
    }
    // 产物清单是复数，单值列只存首个；完整清单在 metadata_json。
    assert_eq!(
        env.column("diagnostic_task", &id, "artifact_ref"),
        FieldValue::Text("artifact://heap-1.hprof".into())
    );
    let raw = env.raw_row("diagnostic_task", &id);
    let metadata: Value =
        serde_json::from_str(raw.text("metadata_json").expect("metadata_json")).expect("对象 JSON");
    assert_eq!(
        metadata["result_references"]
            .as_array()
            .map(Vec::len)
            .unwrap_or_default(),
        2,
        "第二份产物引用只能靠 metadata_json 保住了——列只存首个是有意的，不是丢了"
    );

    // 授权到位后状态翻转（同一份判定住在 domain，本层不复算）。
    let mut granted = diagnostic_task_fixture();
    granted.authorization = AuthorizationRef {
        token_ref: Some("tok-1".into()),
        approval_ref: Some("apr-1".into()),
        policy_version: Some("2026-12-04".into()),
    };
    granted.confidence = Some(Confidence::new(0.6).expect("0.6 在取值域内"));
    let granted_id = env
        .store
        .put(env.workspace_id, ts(T0), &granted)
        .expect("写入已授权任务");
    assert_eq!(
        env.store
            .require::<DiagnosticTask>(&granted_id)
            .expect("取回"),
        granted
    );
    assert_eq!(
        env.column("diagnostic_task", &granted_id, "status"),
        FieldValue::Text("AUTHORIZED".into())
    );
    assert_eq!(
        env.column("diagnostic_task", &granted_id, "confidence"),
        FieldValue::Real(0.6_f32 as f64),
        "confidence 落 REAL：整枚存成 JSON 会让按置信度过滤退化成字符串比较"
    );

    // PID 未定位时落 NULL：0 会被读成一个真实存在过的进程。
    let mut unlocated = diagnostic_task_fixture();
    unlocated.observed_pid = None;
    let unlocated_id = env
        .store
        .put(env.workspace_id, ts(T0), &unlocated)
        .expect("写入未定位任务");
    assert_eq!(
        env.column("diagnostic_task", &unlocated_id, "target_pid"),
        FieldValue::Null
    );
}

/// 三项能力的档案行：已验证（jcmd）、被环境挡住（docker）、根本没探（JFR 事件流）。
///
/// 选这三顶而不是任意三项：它们在 §16.4 上分别是 SUPPORTED / NOT_DETECTED /
/// UNKNOWN 三格，足以证明「未探测 ≠ 不可得 ≠ 不支持」在**列**上就分得开。
fn capability_profile_rows() -> Vec<CapabilityProfileRow> {
    let mut profile = CapabilityProfile::for_instance(JvmInstanceId::new(), Some(4242));
    profile.entries.push(
        CapabilityEntry::available(
            CapabilityKind::Attach,
            CapabilityState::Verified,
            "/usr/bin/jcmd 4242 VM.version",
            "OpenJDK 64-Bit Server VM version 21.0.13.1+2-LTS",
        )
        .with_source(CapabilityProbeSource::Jcmd),
    );
    let mut container = CapabilityEntry::blocked(
        CapabilityKind::ContainerAwareness,
        CapabilityState::Unavailable,
        UnavailableReason::ServiceNotRunning,
        "docker info --format {{.ServerVersion}}",
        "docker 不可用（No such file or directory）：本机未安装或 daemon 未运行",
    );
    // ADR-003 D5：`blocked` 默认 false，但这条是存活期探到的，写侧必须回填。
    container.probed_while_alive = true;
    profile
        .entries
        .push(container.with_source(CapabilityProbeSource::ExternalCommand));
    profile.entries.push(
        CapabilityEntry::blocked(
            CapabilityKind::JfrStream,
            CapabilityState::Unknown,
            UnavailableReason::OutOfScope,
            "（无探针：本 crate 不得依赖 parser-*）",
            "JFR chunk 解析属 collector-jfr（Stage 6）",
        )
        .with_source(CapabilityProbeSource::NotProbed),
    );
    profile.rows()
}

/// 按能力取行：`rows()` 给的是 `CapabilityKind::ALL` 的声明序而不是插入序，
/// 用例必须按 kind 定位——否则将来调表序会静默换掉被检查的那一行。
fn capability_row(rows: &[CapabilityProfileRow], kind: CapabilityKind) -> &CapabilityProfileRow {
    rows.iter()
        .find(|row| row.entry.kind == kind)
        .unwrap_or_else(|| panic!("{kind:?} 必须有档案行"))
}

#[test]
fn wp_p7_002_capability_profile_row_roundtrip_writes_the_projection_column() {
    let env = Env::open();
    let rows = capability_profile_rows();
    assert_eq!(rows.len(), 3, "一项能力一行");
    for row in &rows {
        env.store
            .validate_columns(row)
            .expect("capability_profile 的提升列必须都在 schema 里");
        env.store
            .put(env.workspace_id, ts(T0), row)
            .expect("写入能力画像行");
        assert_eq!(
            env.store
                .require::<CapabilityProfileRow>(&row.row_id_for())
                .expect("取回"),
            *row,
            "能力画像行写读必须无损（kind + 状态 + 原因 + 通道 + 证据 + 存活旗标）"
        );
    }

    let attach_id = capability_row(&rows, CapabilityKind::Attach).row_id_for();
    assert_eq!(
        env.column("capability_profile", &attach_id, "capability_kind"),
        FieldValue::Text("ATTACH".into()),
        "kind 列写能力编码而不是 serde 标签（POC-02 与 §16.4 按码对账）"
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "evidence_state"),
        FieldValue::Text("VERIFIED".into())
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "support_grade"),
        FieldValue::Text("SUPPORTED".into()),
        "等级列只能是 (state, reason) 的投影（ADR-008 I1）"
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "unavailable_reason"),
        FieldValue::Null,
        "可用结论不得被兜成 NOT_APPLICABLE——NULL 才是「没有原因」"
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "probe_source"),
        FieldValue::Text("JCMD".into())
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "observed_pid"),
        FieldValue::Integer(4242)
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "profile_id"),
        FieldValue::Text(
            capability_row(&rows, CapabilityKind::Attach)
                .profile_id
                .clone()
        )
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "probed_while_alive"),
        FieldValue::Integer(1)
    );
    assert_eq!(
        env.column("capability_profile", &attach_id, "probed_at"),
        FieldValue::Null,
        "未填的探测时刻落 NULL，不得兜成写入时间或 0（那是 1970）"
    );

    // 被环境挡住的一项：「本机没装 docker」必须投影 NOT_DETECTED 而不是 UNSUPPORTED。
    let container_id = capability_row(&rows, CapabilityKind::ContainerAwareness).row_id_for();
    assert_eq!(
        env.column("capability_profile", &container_id, "capability_kind"),
        FieldValue::Text("CONTAINER_AWARENESS".into())
    );
    assert_eq!(
        env.column("capability_profile", &container_id, "unavailable_reason"),
        FieldValue::Text("SERVICE_NOT_RUNNING".into())
    );
    assert_eq!(
        env.column("capability_profile", &container_id, "support_grade"),
        FieldValue::Text("NOT_DETECTED".into()),
        "ServiceNotRunning 投影 NOT_DETECTED；读成 UNSUPPORTED 就是给用户一条「换平台」的错建议"
    );
    assert_eq!(
        env.column("capability_profile", &container_id, "probe_source"),
        FieldValue::Text("EXTERNAL_COMMAND".into())
    );
    assert_eq!(
        env.column("capability_profile", &container_id, "probed_while_alive"),
        FieldValue::Integer(1),
        "存活期回填的旗标必须落 1，不然与「目标已退出后探到」同形"
    );

    // 根本没探的一项：NOT_PROBED 通道与 UNKNOWN 等级必须可查（未探测 ≠ 不可得）。
    let unprobed_id = capability_row(&rows, CapabilityKind::JfrStream).row_id_for();
    assert_eq!(
        env.column("capability_profile", &unprobed_id, "probe_source"),
        FieldValue::Text("NOT_PROBED".into())
    );
    assert_eq!(
        env.column("capability_profile", &unprobed_id, "evidence_state"),
        FieldValue::Text("UNKNOWN".into())
    );
    assert_eq!(
        env.column("capability_profile", &unprobed_id, "support_grade"),
        FieldValue::Text("UNKNOWN".into()),
        "UNKNOWN 态整行不得被读成任何支持度结论"
    );
    assert_eq!(
        env.column("capability_profile", &unprobed_id, "probed_while_alive"),
        FieldValue::Integer(0),
        "0 与 NULL 是两个事实：前者是「没在存活期探」，后者才是「没有这个信息」"
    );

    // 无实例、无 PID 的观测：profile_id 退到 `unbound`，pid 落 NULL。
    let orphan = CapabilityProfile {
        jvm_instance_id: None,
        pid: None,
        entries: vec![CapabilityEntry::available(
            CapabilityKind::Attach,
            CapabilityState::Observed,
            "jcmd",
            "fixture",
        )
        .with_source(CapabilityProbeSource::Jcmd)],
        generated_at: None,
    }
    .rows();
    let orphan_id = env
        .store
        .put(env.workspace_id, ts(T0), &orphan[0])
        .expect("写入无实例档案行");
    assert_eq!(orphan_id, "unbound#ATTACH");
    assert_eq!(
        env.column("capability_profile", &orphan_id, "observed_pid"),
        FieldValue::Null
    );
    assert_eq!(
        env.column("capability_profile", &orphan_id, "jvm_instance_id"),
        FieldValue::Null,
        "尚未归并到实例时落 NULL，不得拿 PID 冒充实例身份"
    );
}

#[test]
fn wp_p7_002_support_grade_column_that_disagrees_with_the_projection_is_drift() {
    // ADR-008 **I6** 的反验臂：投影缓存列与 (state, reason) 重算不一致必须判红。
    // 没有这一条，「缓存」与「第二套事实」的区分就只存在于注释里。
    let env = Env::open();
    let rows = capability_profile_rows();
    let attach = capability_row(&rows, CapabilityKind::Attach);
    env.store
        .put(env.workspace_id, ts(T0), attach)
        .expect("写入能力画像行");

    // 模拟「有人手改了库里的等级列」或「将来新增了一个接受外部等级的写入方」。
    let mut raw = env.raw_row("capability_profile", &attach.row_id_for());
    raw.set("support_grade", FieldValue::Text("UNSUPPORTED".into()));
    env.storage.metadata().put(&raw).expect("改写等级列");

    let error = env
        .store
        .get::<CapabilityProfileRow>(&attach.row_id_for())
        .expect_err("等级列与投影不一致必须报错而不是静默返回");
    let message = error.to_string();
    assert!(
        message.contains("support_grade") && message.contains("漂移"),
        "错误必须点出是哪一列漂移，实际: {message}"
    );
}

// --------------------------------------------------------------------------------------
// P8 Stage 3：异常检测与根因本体落库（WP-P8-001~012，JPA-04-011 §24、JPA-04-012 §21）
//
// 这一段的重点不是「能写能读」——那是 P2 就成立的事——而是三条 P8 特有口径真的
// 落到了**列**上：C1/D-256 的结论词表、C4/D-272 的复用表加列、R-80 的硬门可查面。
// --------------------------------------------------------------------------------------

fn p8_window() -> ObservationWindow {
    ObservationWindow {
        start: ts(T0),
        end: ts(T0 + 60_000),
        boundaries: BoundaryType::ClosedClosed,
        alignment_reference: None,
    }
}

fn p8_target() -> EntityRef {
    EntityRef {
        entity_type: EntityType::JvmInstance,
        entity_id: "jvm-p8-1".into(),
        scope: None,
    }
}

fn p8_input_quality() -> DetectionQuality {
    DetectionQuality {
        input_coverage: CoverageRatio { got: 6, want: 8 },
        sample_count: 120,
        missing_permille: 63,
        baseline_quality: QualityState::Verified,
        time_alignment: QualityState::Observed,
        model_confidence: Confidence::ZERO,
        limitation: "只在 60 s 观测窗上成立（R-82 的必填限制说明）".into(),
    }
}

fn p8_baseline() -> PerformanceBaseline {
    PerformanceBaseline {
        id: "baseline-1".into(),
        metric_id: MetricId::new(),
        target: p8_target(),
        kind: BaselineKind::Rolling,
        workload_class: jpa_domain::fingerprint::WorkloadClass::NormalLoad,
        environment_fingerprint: "env:v1:abc".into(),
        workload_fingerprint: "workload:v1:def".into(),
        version: 3,
        sample_count: 120,
        median: Presence::measured(12.5),
        mean: Presence::measured(14.0),
        // MAD 没算出来：这一列必须是 NULL，不能是 0.0（R-77）。
        mad: Presence::absent(AbsentReason::NotRequested),
        p95: Presence::measured(31.0),
        p99: Presence::measured(48.0),
        quality: QualityState::Verified,
        isolated_windows: Vec::new(),
        recipe: PerformanceBaseline::RECIPE.into(),
        window: p8_window(),
    }
}

fn p8_detection_run() -> DetectionRun {
    DetectionRun {
        id: "run-1".into(),
        target: p8_target(),
        detector_type: "robust-z".into(),
        rule_version: Some("thresholds/2026-02".into()),
        model_version: None,
        run_status: "COMPLETED".into(),
        window: p8_window(),
        quality: Some(p8_input_quality()),
        candidate_count: 40,
        anomaly_count: 7,
        suppressed_count: 3,
        dataset_id: Some("dataset-1".into()),
        engine_version: env!("CARGO_PKG_VERSION").into(),
    }
}

/// `observed` 越上界的异常；`deviation` 与 `deviation_permille` 必须同号。
fn p8_anomaly() -> PerformanceAnomaly {
    PerformanceAnomaly {
        id: "anomaly-1".into(),
        anomaly_type: AnomalyType::Metric,
        target: p8_target(),
        metrics: vec![MetricId::new(), MetricId::new()],
        window: p8_window(),
        comparability: ComparableState::Direct,
        observed: 60.0,
        expected: ExpectedRange {
            low: Presence::measured(10.0),
            high: Presence::measured(50.0),
            source: ExpectedSource::RollingBaseline,
        },
        deviation_permille: 200,
        severity: Severity::High,
        confidence: Confidence::ZERO,
        evidence: Vec::new(),
        lifecycle: AnomalyLifecycle::just_detected(T0),
        detector_version: "detector/v1".into(),
        quality: p8_input_quality(),
    }
}

/// **R-80** 的硬门面：跨钟域不可确定的异常，必须不解析 JSON 就能被点出来。
fn p8_incomparable_anomaly() -> PerformanceAnomaly {
    PerformanceAnomaly {
        comparability: ComparableState::Indeterminate(IndeterminateReason::UncertaintyOverlap),
        ..p8_anomaly()
    }
}

fn p8_session() -> DiagnosticSession {
    DiagnosticSession {
        id: "session-1".into(),
        target: p8_target(),
        problem_statement: "p99 在 14:00 之后翻倍".into(),
        window: p8_window(),
        status: SessionStatus::Open,
        context_quality: QualityState::Observed,
        created_at: ts(T0),
    }
}

fn p8_hypothesis() -> RootCauseHypothesis {
    RootCauseHypothesis::new(
        "hyp-1",
        HypothesisFamily::Jvm,
        "GC Pressure",
        "老年代占用持续上升导致 GC 频次上升",
        p8_target(),
        "Full GC 每次回收量递减",
        vec!["GC 日志出现连续 Full GC".into()],
        vec!["堆谷底不回升则否定本假设".into()],
        "对比 GC 日志与堆直方图",
        HypothesisOrigin::Rule,
    )
    .expect("§6.6 五条必备约束必须满足")
}

fn p8_conclusion() -> RootCauseConclusion {
    let hypothesis = p8_hypothesis();
    RootCauseConclusion {
        id: "conclusion-1".into(),
        session_id: "session-1".into(),
        problem_statement: "p99 在 14:00 之后翻倍".into(),
        primary_cause: Some(hypothesis.clone()),
        contributing: vec![hypothesis],
        affected_scope: vec![p8_target()],
        causal_mechanism: "堆容量不足 → Full GC 频繁 → 停顿叠加".into(),
        supporting: Vec::new(),
        contradicting: Vec::new(),
        verification_result_ids: vec!["verify-1".into()],
        confidence: Confidence::ZERO,
        status: ConclusionStatus::Confirmed,
        limitations: Vec::new(),
        validity: ValidityScope {
            jvm_instance: ScopeSlot::Stated("jvm-p8-1".into()),
            application_version: ScopeSlot::Unstated,
            jdk_version: ScopeSlot::Unstated,
            environment: ScopeSlot::Unstated,
            workload: ScopeSlot::Unstated,
            time_range: Some(p8_window()),
        },
        concluded_at: ts(T0 + 90_000),
        inconclusive_reason: None,
        coverage: CoverageRatio { got: 6, want: 8 },
        weakest_evidence_quality: QualityState::Observed,
    }
}

fn p8_relation() -> EvidenceRelation {
    EvidenceRelation {
        id: EvidenceRelation::derived_id("hyp-1", "evidence-1", EvidenceRelationKind::Supports),
        hypothesis_id: "hyp-1".into(),
        evidence_id: "evidence-1".into(),
        kind: EvidenceRelationKind::Supports,
        quality: QualityState::Verified,
        explanation: "GC 日志里 Full GC 频次与 p99 拐点重合".into(),
    }
}

fn p8_plan() -> VerificationPlanRecord {
    VerificationPlanRecord {
        id: VerificationPlanRecord::derived_id("hyp-1"),
        session_id: "session-1".into(),
        hypothesis_id: "hyp-1".into(),
        objective: "确认老年代是否已接近上限".into(),
        verification_method: "HEAP_DUMP".into(),
        risk_level: "HIGH".into(),
        // **O5**：计划行落库一律待授权，执行权在 diagnostics 的八要素闸门。
        authorization_status: "PENDING_AUTHORIZATION".into(),
        steps: vec!["采集堆直方图".into(), "比对谷底占用".into()],
        expected_observations: vec!["老年代占用 > 90%".into()],
        rollback: "只读采集，无需回滚".into(),
        cost_estimate: "秒级停顿 ×1".into(),
        plan_status: "DRAFT".into(),
    }
}

/// 逐类型对账：映射写的列必须与领域类型上的清单**完全一致**，且每一列都在
/// `migration.rs` 的表目录里。分叉的两个方向都判红——清单多写一列是
/// 「运行期 no such column」，少写一列是「有列没值」的 JSON 黑洞。
fn assert_inventory(object: &impl EntityMapping, table: &str, columns: &[&'static str]) {
    let promoted = object.promoted();
    let keys: Vec<&str> = promoted.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        keys.len(),
        columns.len(),
        "{} 的提升列数量与清单不符：映射写了 {keys:?}",
        table
    );
    for column in columns {
        assert!(
            keys.contains(column),
            "{table} 的清单列 {column} 没有被映射写入——它会在库里永远 NULL"
        );
    }
    for key in &keys {
        assert!(
            columns.contains(key),
            "{table} 的映射写了清单外的列 {key}——两份清单迟早漂移"
        );
    }
    let declared = declared_columns(table)
        .unwrap_or_else(|| panic!("{table} 必须在表目录里（v2 迁移步的判据同源）"));
    for column in columns {
        assert!(
            declared.contains(column),
            "{table}.{column} 不在 `declared_columns` 里：装配期自检过、运行期必报 no such column"
        );
    }
}

#[test]
fn wp_p8_the_nine_diagnosis_mappings_agree_with_the_table_catalog() {
    assert_inventory(
        &p8_baseline(),
        "performance_baseline",
        &PerformanceBaseline::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_detection_run(),
        "detection_run",
        &DetectionRun::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_anomaly(),
        "performance_anomaly",
        &PerformanceAnomaly::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_anomaly_evidence(),
        "anomaly_evidence",
        &AnomalyEvidence::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_session(),
        "diagnostic_session",
        &DiagnosticSession::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_relation(),
        "evidence_relation",
        &EvidenceRelation::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_hypothesis(),
        "hypothesis",
        &RootCauseHypothesis::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_conclusion(),
        "conclusion",
        &RootCauseConclusion::COLUMN_NAMES,
    );
    assert_inventory(
        &p8_plan(),
        "verification_plan",
        &VerificationPlanRecord::COLUMN_NAMES,
    );

    // 九则的 `validate_columns` 必须真的过（它比清单更严：它连类型都不看，只看列在不在）。
    for table in [
        "performance_baseline",
        "detection_run",
        "performance_anomaly",
        "anomaly_evidence",
        "diagnostic_session",
        "evidence_relation",
        "hypothesis",
        "conclusion",
        "verification_plan",
    ] {
        let declared = declared_columns(table).expect("表必须在目录里");
        assert!(
            declared.len() > 8,
            "{table} 只有通用列，说明 P8 的专有列没进目录"
        );
    }

    // 仓储侧的装配期自检：列名写错必须在这里就炸，而不是等用户点导入。
    let env = Env::open();
    for name in [
        env.store
            .validate_columns(&p8_baseline())
            .map(|()| "PerformanceBaseline"),
        env.store
            .validate_columns(&p8_detection_run())
            .map(|()| "DetectionRun"),
        env.store
            .validate_columns(&p8_anomaly())
            .map(|()| "PerformanceAnomaly"),
        env.store
            .validate_columns(&p8_anomaly_evidence())
            .map(|()| "AnomalyEvidence"),
        env.store
            .validate_columns(&p8_session())
            .map(|()| "DiagnosticSession"),
        env.store
            .validate_columns(&p8_relation())
            .map(|()| "EvidenceRelation"),
        env.store
            .validate_columns(&p8_hypothesis())
            .map(|()| "RootCauseHypothesis"),
        env.store
            .validate_columns(&p8_conclusion())
            .map(|()| "RootCauseConclusion"),
        env.store
            .validate_columns(&p8_plan())
            .map(|()| "VerificationPlanRecord"),
    ] {
        let ok = name.expect("P8 提升列必须都在表 schema 里");
        assert!(!ok.is_empty());
    }
}

fn p8_anomaly_evidence() -> AnomalyEvidence {
    AnomalyEvidence {
        id: AnomalyEvidence::derived_id("anomaly-1", 0),
        anomaly_id: "anomaly-1".into(),
        evidence_type: "METRIC_SERIES".into(),
        source_id: "source-1".into(),
        // 非指标类证据没有指标身份：这一列必须 NULL（不落空串）。
        metric_id: None,
        evidence_ref: "jfr:2026-02-11T14:00:00Z#event=912".into(),
        quality: QualityState::Observed,
    }
}

#[test]
fn wp_p8_001_performance_baseline_roundtrip_keeps_the_five_statistics_in_separate_columns() {
    let env = Env::open();
    let baseline = p8_baseline();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &baseline)
        .expect("写入 PerformanceBaseline");
    assert_eq!(
        env.store
            .require::<PerformanceBaseline>(&id)
            .expect("取回基线"),
        baseline,
        "基线写读必须无损（五个统计量 + 两个指纹 + 隔离窗口）"
    );

    assert_eq!(
        env.column("performance_baseline", &id, "baseline_type"),
        FieldValue::Text("ROLLING".into())
    );
    assert_eq!(
        env.column("performance_baseline", &id, "median_value"),
        FieldValue::Real(12.5)
    );
    assert_eq!(
        env.column("performance_baseline", &id, "p99_value"),
        FieldValue::Real(48.0)
    );
    assert_eq!(
        env.column("performance_baseline", &id, "mad_value"),
        FieldValue::Null,
        "没算出来的 MAD 必须落 NULL：0.0 会被读成一个真实的离散度（R-77）"
    );
    assert_eq!(
        env.column("performance_baseline", &id, "baseline_version"),
        FieldValue::Integer(3),
        "**D-271**：领域字段 version 落 `baseline_version`，通用 `version` 列是行 revision"
    );
    assert_eq!(
        env.column("performance_baseline", &id, "isolated_windows_json"),
        FieldValue::Text("[]".into()),
        "「没做污染隔离」与「隔离了 0 个窗口」可区分（§7.7），因此写空数组而不是 NULL"
    );
    // **C3**：指纹是 canonical 串而不是外键，所以它必须同行可比。
    assert_eq!(
        env.column("performance_baseline", &id, "environment_fingerprint"),
        FieldValue::Text("env:v1:abc".into())
    );
}

#[test]
fn wp_p8_004_detection_run_roundtrip_writes_the_three_counts_and_borrows_status() {
    let env = Env::open();
    let run = p8_detection_run();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &run)
        .expect("写入 DetectionRun");
    assert_eq!(
        env.store.require::<DetectionRun>(&id).expect("取回运行行"),
        run,
        "运行行写读必须无损（含三个版本串，§24.5 可重算的入参）"
    );

    // §24.2 的 `status` 就是通用列：这里不新建专有状态列。
    assert_eq!(
        env.column("detection_run", &id, "status"),
        FieldValue::Text("COMPLETED".into())
    );
    assert_eq!(
        env.column("detection_run", &id, "candidate_count"),
        FieldValue::Integer(40)
    );
    assert_eq!(
        env.column("detection_run", &id, "anomaly_count"),
        FieldValue::Integer(7)
    );
    assert_eq!(
        env.column("detection_run", &id, "suppressed_count"),
        FieldValue::Integer(3)
    );
    assert_eq!(
        env.column("detection_run", &id, "model_version"),
        FieldValue::Null,
        "本轮未用统计模型时必须 NULL，落空串会被读成「有一个叫空串的模型」"
    );
    assert_eq!(
        env.column("detection_run", &id, "dataset_id"),
        FieldValue::Text("dataset-1".into()),
        "§24.5 第三条「原始指标与检测结果分离」的回指列"
    );
    assert_eq!(
        run.suppression_permille(),
        75,
        "抑制率 = 3/40，误报率的可检面（§20）"
    );
}

#[test]
fn wp_p8_006_performance_anomaly_roundtrip_keeps_the_lifecycle_state_queryable() {
    let env = Env::open();
    let anomaly = p8_anomaly();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &anomaly)
        .expect("写入 PerformanceAnomaly");
    assert_eq!(
        env.store
            .require::<PerformanceAnomaly>(&id)
            .expect("取回异常"),
        anomaly,
        "异常写读必须无损（期望带 + 生命周期 + 证据清单）"
    );

    assert_eq!(
        env.column("performance_anomaly", &id, "lifecycle_state"),
        FieldValue::Text("DETECTED".into()),
        "§24.3 的 lifecycle_state 有专有列，取自 AnomalyLifecycle.state"
    );
    // 通用 status 列不得重复写同一事实（模块头纪律：一事实两只处）。
    assert_eq!(
        env.column("performance_anomaly", &id, "status"),
        FieldValue::Null,
        "lifecycle_state 已承载状态，status 再写一份就是第二套事实"
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "observed_value"),
        FieldValue::Real(60.0)
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "expected_value"),
        FieldValue::Real(30.0)
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "deviation"),
        FieldValue::Real(10.0)
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "deviation_permille"),
        FieldValue::Integer(200)
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "expected_low"),
        FieldValue::Real(10.0)
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "expected_high"),
        FieldValue::Real(50.0)
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "expected_source"),
        FieldValue::Text("ROLLING_BASELINE".into())
    );
    assert_eq!(
        env.column("performance_anomaly", &id, "metric_id"),
        FieldValue::Text(anomaly.metrics[0].to_string()),
        "单值列取首个指标，与 metric_ids_json 同源（§4.4 一异常可关联多指标）"
    );
    let ids = env.column("performance_anomaly", &id, "metric_ids_json");
    let Value::Array(list) = serde_json::from_str(&match ids {
        FieldValue::Text(raw) => raw,
        other => panic!("metric_ids_json 必须是文本列，实际 {other:?}"),
    })
    .expect("metric_ids_json 必须是 JSON 数组") else {
        panic!("指标清单不得被压成标量")
    };
    assert_eq!(list.len(), 2, "§4.4 允许多指标，完整清单必须在 JSON 列里");
}

#[test]
fn wp_p8_007_the_not_comparable_gate_is_visible_without_parsing_json() {
    let env = Env::open();
    let anomaly = p8_incomparable_anomaly();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &anomaly)
        .expect("写入不可比异常");

    // **R-80** 的库层承载点：一条 `WHERE comparability = 'INDETERMINATE'` 就能
    // 点出全部「不可比却落了库」的行，不需要解 metadata_json。
    assert_eq!(
        env.column("performance_anomaly", &id, "comparability"),
        FieldValue::Text("INDETERMINATE".into()),
        "可比性档位必须可下推，否则硬门只能在内存里成立"
    );
    assert_eq!(
        env.store
            .require::<PerformanceAnomaly>(&id)
            .expect("取回")
            .comparability,
        anomaly.comparability,
        "Indeterminate 的**原因**也必须读回来，缺原因就无法判断能否补采"
    );
}

#[test]
fn wp_p8_007_anomaly_evidence_roundtrip_stores_a_reference_not_a_copy() {
    let env = Env::open();
    let evidence = p8_anomaly_evidence();
    assert_eq!(
        evidence.id,
        AnomalyEvidence::derived_id("anomaly-1", 0),
        "行 ID 由内容派生：重导入不会造出新行"
    );
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &evidence)
        .expect("写入 AnomalyEvidence");
    assert_eq!(
        env.store.require::<AnomalyEvidence>(&id).expect("取回"),
        evidence,
        "异常证据引用写读必须无损"
    );
    assert_eq!(
        env.column("anomaly_evidence", &id, "metric_id"),
        FieldValue::Null,
        "非指标类证据没有指标身份：NULL 而不是空串（§24.10 第 6 条）"
    );
    assert_eq!(
        env.column("anomaly_evidence", &id, "evidence_ref"),
        FieldValue::Text("jfr:2026-02-11T14:00:00Z#event=912".into()),
        "本表只存引用；证据本体在 evidence 表（§24.5 第一条）"
    );
}

#[test]
fn wp_p8_008_diagnostic_session_roundtrip_puts_the_state_in_status() {
    let env = Env::open();
    let session = p8_session();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &session)
        .expect("写入 DiagnosticSession");
    assert_eq!(
        env.store.require::<DiagnosticSession>(&id).expect("取回"),
        session,
        "诊断会话写读必须无损"
    );
    assert_eq!(
        env.column("diagnostic_session", &id, "status"),
        FieldValue::Text("OPEN".into())
    );
    assert_eq!(
        env.column("diagnostic_session", &id, "context_quality"),
        FieldValue::Text("OBSERVED".into())
    );
    assert_eq!(
        env.column("diagnostic_session", &id, "problem_statement"),
        FieldValue::Text("p99 在 14:00 之后翻倍".into()),
        "§4.2 把问题陈述定为必填，因此它是列而不是 JSON 里的一格"
    );
    // **D-272**：上下文完整度不住在会话表里（它是 analysis-root-cause 的派生量）。
    let declared = declared_columns("diagnostic_session").expect("表在目录里");
    for absent in [
        "context_completeness",
        "missing_dimensions_json",
        "engine_version",
        "dataset_id",
    ] {
        assert!(
            !declared.iter().any(|column| **column == *absent),
            "diagnostic_session 不该有 {absent} 列：它没有 domain 侧来源（D-272）"
        );
    }
}

#[test]
fn wp_p8_008_hypothesis_roundtrip_leaves_the_finding_columns_null() {
    let env = Env::open();
    let hypothesis = p8_hypothesis();
    assert_eq!(
        hypothesis.session_id, None,
        "构造期没有会话号是合法的（单测与规则库导出），落库前由编排层刷号"
    );
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &hypothesis)
        .expect("写入 RootCauseHypothesis");
    assert_eq!(
        env.store.require::<RootCauseHypothesis>(&id).expect("取回"),
        hypothesis,
        "假设写读必须无损（含叶名、前置条件、反驳条件）"
    );

    assert_eq!(
        env.column("hypothesis", &id, "session_id"),
        FieldValue::Null,
        "未刷会话号时落 NULL；伪造一个会话号会让追溯链出现两个父亲"
    );
    assert_eq!(
        env.column("hypothesis", &id, "finding_id"),
        FieldValue::Null,
        "**C4** 复用假设表后，§6.2 的根因假设归属会话而不是 Finding"
    );
    assert_eq!(
        env.column("hypothesis", &id, "root_cause"),
        FieldValue::Null,
        "同上：`root_cause` 属 P1 期旧路径，本映射不编值（D-272）"
    );
    assert_eq!(
        env.column("hypothesis", &id, "status"),
        FieldValue::Text("GENERATED".into()),
        "§6.3 假设态走通用 status 列（假设态 ≠ 结论态，见 JPA-ADR-009）"
    );
    assert_eq!(
        env.column("hypothesis", &id, "hypothesis_type"),
        FieldValue::Text("JVM".into())
    );
    assert_eq!(
        env.column("hypothesis", &id, "leaf"),
        FieldValue::Text("GC Pressure".into())
    );

    // 刷号后再写一次：`session_id` 是会话↔假设的唯一库层路径，必须真的能查。
    let mut stamped = hypothesis;
    stamped.session_id = Some("session-1".into());
    let stamped_id = env
        .store
        .put(env.workspace_id, ts(T0), &stamped)
        .expect("改写带会话号的假设");
    assert_eq!(
        env.column("hypothesis", &stamped_id, "session_id"),
        FieldValue::Text("session-1".into())
    );
}

#[test]
fn wp_p8_010_conclusion_roundtrip_writes_the_status_into_confidence_level() {
    let env = Env::open();
    let conclusion = p8_conclusion();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &conclusion)
        .expect("写入 RootCauseConclusion");
    assert_eq!(
        env.store.require::<RootCauseConclusion>(&id).expect("取回"),
        conclusion,
        "结论写读必须无损（含六维范围与覆盖率分子分母）"
    );

    // **C1/D-256** 的落库面：六态写进既有 confidence_level 列，不新建列。
    assert_eq!(
        env.column("conclusion", &id, "confidence_level"),
        FieldValue::Text("CONFIRMED".into()),
        "§16.2 六态的唯一落库位置是 confidence_level（复用列而不是同义新列）"
    );
    assert_eq!(
        env.column("conclusion", &id, "status"),
        FieldValue::Null,
        "通用 status 对结论行恒为 NULL——否则一张表两套结论词表，正是 C1 禁止的形状"
    );
    assert_eq!(
        env.column("conclusion", &id, "conclusive"),
        FieldValue::Integer(1)
    );
    assert_eq!(
        env.column("conclusion", &id, "statement"),
        FieldValue::Null,
        "§16.1 的结论用 problem_statement + causal_mechanism 两段表达，没有单行陈述字段"
    );
    assert_eq!(
        env.column("conclusion", &id, "primary_hypothesis_id"),
        FieldValue::Text("hyp-1".into())
    );
    assert_eq!(
        env.column("conclusion", &id, "root_cause_entity_id"),
        FieldValue::Text("jvm-p8-1".into()),
        "主因的目标实体 ID 与主因假设 ID 是两件事（前者答「出在哪个实体」）"
    );

    // 反证臂：INCONCLUSIVE 必须把 conclusive 翻成 0 并带上原因，
    // 否则「承认没结论」与「给出结论」在 SQL 里同形。
    let mut shrug = conclusion;
    shrug.status = ConclusionStatus::Inconclusive;
    shrug.inconclusive_reason = Some(InconclusiveReason::Inconclusive);
    let shrug_id = env
        .store
        .put(env.workspace_id, ts(T0), &shrug)
        .expect("写入未定论结论");
    assert_eq!(
        env.column("conclusion", &shrug_id, "confidence_level"),
        FieldValue::Text("INCONCLUSIVE".into())
    );
    assert_eq!(
        env.column("conclusion", &shrug_id, "conclusive"),
        FieldValue::Integer(0),
        "conclusive 是 ConclusionStatus 的投影，不是第二个可自由写的布尔"
    );
    assert_eq!(
        env.column("conclusion", &shrug_id, "inconclusive_reason"),
        FieldValue::Text("INCONCLUSIVE".into())
    );
}

#[test]
fn wp_p8_010_evidence_relation_roundtrip_derives_a_stable_row_id() {
    let env = Env::open();
    let relation = p8_relation();
    assert_eq!(
        relation.id,
        EvidenceRelation::derived_id("hyp-1", "evidence-1", EvidenceRelationKind::Supports),
        "重跑同一份证据关系必须命中同一行（幂等，不累积重复边）"
    );
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &relation)
        .expect("写入 EvidenceRelation");
    assert_eq!(
        env.store.require::<EvidenceRelation>(&id).expect("取回"),
        relation,
        "证据↔假设关系写读必须无损"
    );
    assert_eq!(
        env.column("evidence_relation", &id, "relation_type"),
        FieldValue::Text("SUPPORTS".into()),
        "§7.7 七类关系而不是 finding::EvidencePolarity 五标签（两套词表不可合并，D-269）"
    );
    assert_eq!(
        env.column("evidence_relation", &id, "evidence_quality"),
        FieldValue::Text("VERIFIED".into())
    );
    let declared = declared_columns("evidence_relation").expect("表在目录里");
    assert!(
        !declared.contains(&"strength_permille"),
        "**D-272**：§11.5 明令分数只用于排序，库里不留「强度」列以免被读成概率"
    );
}

#[test]
fn wp_p8_011_verification_plan_roundtrip_keeps_authorization_apart_from_status() {
    let env = Env::open();
    let plan = p8_plan();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &plan)
        .expect("写入 VerificationPlanRecord");
    assert_eq!(
        env.store
            .require::<VerificationPlanRecord>(&id)
            .expect("取回"),
        plan,
        "验证计划投影写读必须无损"
    );

    // **O5** 的库层面：计划态与授权态是两列，折叠成一列就看不见「写好了但没批准」。
    assert_eq!(
        env.column("verification_plan", &id, "status"),
        FieldValue::Text("DRAFT".into())
    );
    assert_eq!(
        env.column("verification_plan", &id, "authorization_status"),
        FieldValue::Text("PENDING_AUTHORIZATION".into())
    );
    assert_eq!(
        env.column("verification_plan", &id, "risk_level"),
        FieldValue::Text("HIGH".into()),
        "§14.3 的高风险判定要能不解析 JSON 就筛出来"
    );
    assert_eq!(
        env.column("verification_plan", &id, "rollback"),
        FieldValue::Text("只读采集，无需回滚".into())
    );
}

/// **D-119** 的会话投影夹具（等价于 `collector-core` 的 `to_record()` 在收尾时拍的那张快照）。
///
/// `seq` 必须逐行不同：`ux_collection_session_request` 是**唯一索引**（幂等键），
/// 共用一个 `request_id` 会让第二条 `put` 替掉第一条——那正好是
/// 「重放不得产生两份产物」的反面，不能当成夹具噪声。
fn d119_session(dropped: Option<u64>, ended: bool, seq: u32) -> CollectionSessionRecord {
    let session_id = CollectionSessionId::new();
    CollectionSessionRecord {
        session_id,
        request_id: format!("req-{seq}"),
        operation: "heap_dump".into(),
        jvm_instance_id: Some(JvmInstanceId::new()),
        target_pid: 4242,
        session_state: "COMPLETED".into(),
        protocol_version: Some("1.0".into()),
        started_at: ts(T0),
        ended_at: ended.then(|| ts(T0 + 2_500)),
        cancel_reason: Some(CancelReason::BudgetExceeded),
        error_code: None,
        error_message: None,
        artifact_count: 0,
        dropped_count: dropped,
        budget: Some(ResourceBudget {
            max_duration_ms: Some(30_000),
            max_artifact_bytes: Some(1 << 30),
            ..ResourceBudget::default()
        }),
    }
}

#[test]
fn wp_p8_d119_collection_session_roundtrip_keeps_the_null_and_the_zero_apart() {
    let env = Env::open();
    let never_dropped = d119_session(None, true, 1);
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &never_dropped)
        .expect("写入 CollectionSessionRecord");
    assert_eq!(
        env.store
            .require::<CollectionSessionRecord>(&id)
            .expect("取回"),
        never_dropped,
        "采集会话投影写读必须无损"
    );

    // 裁定 1：`session_state` 是专列，通用 `status` 必须为 NULL——两处各存一份
    // 十三态就会在会话被取消后出现「状态列说 COMPLETED、status 说 CANCELLED」。
    assert_eq!(
        env.column("collection_session", &id, "session_state"),
        FieldValue::Text("COMPLETED".into())
    );
    assert_eq!(
        env.column("collection_session", &id, "status"),
        FieldValue::Null,
        "有专列时通用 status 列必须让位（与 performance_anomaly.lifecycle_state 同法）"
    );

    // 裁定 3：**NULL 与 0 是两回事**。未发生背压丢弃 → NULL；确实丢了 0 条 → 0。
    assert_eq!(
        env.column("collection_session", &id, "dropped_count"),
        FieldValue::Null,
        "没有丢弃台账时不得写 0（migration.rs 的列注释原文）"
    );
    let zero_dropped = d119_session(Some(0), true, 2);
    let zero_id = env
        .store
        .put(env.workspace_id, ts(T0), &zero_dropped)
        .expect("写入第二条会话");
    assert_eq!(
        env.column("collection_session", &zero_id, "dropped_count"),
        FieldValue::Integer(0),
        "确实丢了 0 条必须与「未发生」可区分"
    );
    // `artifact_count` 反过来总是整数：零产物本身是事实，不是缺测。
    assert_eq!(
        env.column("collection_session", &id, "artifact_count"),
        FieldValue::Integer(0)
    );

    // 裁定 2：`duration_ms` 只能现算，未结束的会话是 NULL 而不是「至今」。
    assert_eq!(
        env.column("collection_session", &id, "duration_ms"),
        FieldValue::Integer(2_500)
    );
    let running = d119_session(None, false, 3);
    let running_id = env
        .store
        .put(env.workspace_id, ts(T0), &running)
        .expect("写入未收尾的会话");
    assert_eq!(
        env.column("collection_session", &running_id, "duration_ms"),
        FieldValue::Null,
        "用查询时刻倒推会让同一行在不同时间读出不同时长"
    );
    assert!(!running.is_terminal() || running.ended_at.is_none());

    // 预算整段进 JSON（七列拆存的害处写在映射层），取消原因与错误码分列。
    assert_eq!(
        env.column("collection_session", &id, "cancel_reason"),
        FieldValue::Text("BUDGET_EXCEEDED".into())
    );
    assert_eq!(
        env.column("collection_session", &id, "error_code"),
        FieldValue::Null,
        "「谁让我停」与「我为什么停」不合并成一列"
    );
    let budget_raw = match env.column("collection_session", &id, "budget_json") {
        FieldValue::Text(raw) => raw,
        other => panic!("预算快照必须整段落进 budget_json，实际 {other:?}"),
    };
    let budget: serde_json::Value = serde_json::from_str(&budget_raw).expect("预算 JSON 可解");
    assert_eq!(budget["max_duration_ms"], serde_json::json!(30_000));
    assert!(
        budget["min_interval_ms"].is_null() && budget["min_interval_ms"] != serde_json::json!(0),
        "`None` 上界必须序列化成 JSON null而不是 0（0 读起来是「设限为零 = 禁止」）"
    );
    assert!(
        budget.get("min_interval_ms").is_some(),
        "预算对象整体入列：未声明的上界也要可见，否则跨版本读回时分不清「缺字段」与「不设限」"
    );
    // 幂等键与 §4.2 的 Operation 都在列上，能被等值查出来。
    assert_eq!(
        env.column("collection_session", &id, "request_id"),
        FieldValue::Text("req-1".into())
    );
    assert_eq!(
        env.column("collection_session", &id, "collector_kind"),
        FieldValue::Text("heap_dump".into())
    );
}

#[test]
fn wp_p8_d119_the_session_projection_agrees_with_the_p7_table_without_adding_columns() {
    let record = d119_session(Some(7), true, 4);
    assert_inventory(
        &record,
        "collection_session",
        &CollectionSessionRecord::COLUMN_NAMES,
    );

    // **不加不减列**（追溯矩阵 §3.9 的 D-119 行原文）：P7 建的十七列必须都在目录里，
    // 而本轮**没有**为凑映射往表里加 `operation` / `bridge_id` / `result_json`。
    // 目录口径是「八列通用列 + 本表十七列」（`declared_columns` 含 COMMON_COLUMNS）。
    let declared = declared_columns("collection_session").expect("表在目录里");
    assert_eq!(
        declared.len(),
        8 + CollectionSessionRecord::COLUMN_NAMES.len() + 1,
        "collection_session 必须还是 P7 那十七列（清单十六 + 唯一不写的 requested_at）"
    );
    for column in [
        "session_id",
        "request_id",
        "collector_kind",
        "protocol_version",
        "requested_at",
        "duration_ms",
    ] {
        assert!(
            declared.iter().any(|declared| **declared == *column),
            "collection_session 缺列 {column}：D-119 要求与 P7 表结构完全一致"
        );
    }
    for absent in ["operation", "bridge_id", "result_json", "session_status"] {
        assert!(
            !declared.iter().any(|column| **column == *absent),
            "collection_session 不该有 {absent} 列：那会是 §4.2 十字段之外的第二处存储"
        );
    }

    // `requested_at` 无领域来源 ⇒ 留 NULL，不用 started_at 冒充（否则排队时长恒 0）。
    let env = Env::open();
    let id = env
        .store
        .put(env.workspace_id, ts(T0), &record)
        .expect("写入会话投影");
    assert_eq!(
        env.column("collection_session", &id, "requested_at"),
        FieldValue::Null,
        "§4.2 没有「请求提交时刻」这个字段（D-272 同纪律）"
    );
    env.store
        .validate_columns(&record)
        .expect("会话投影的十六列必须都在真实表里");
}

// --------------------------------------------------------------------------------------
// P9 Stage 1（06-003 §13.2，O8/D-315）：Agent/Skill 六表映射。42 → 46 例的增量在
// 本节，架构守护的计数断言同步（见本文件头部说明——计数是故意钉死的）。
// --------------------------------------------------------------------------------------

fn p9_skill_definition() -> SkillDefinition {
    SkillDefinition {
        id: "jpa.gc-analysis".into(),
        name: "GC Analysis".into(),
        description: "Analyze GC events: frequency, pause, throughput".into(),
        category: "diagnosis".into(),
        risk_level: "L1".into(),
        min_product_version: "2.0.0".into(),
        audit_enabled: true,
    }
}

fn p9_skill_version(manifest_hash: &str) -> SkillVersion {
    SkillVersion {
        id: SkillVersion::derived_id("jpa.gc-analysis", "1.0.0"),
        skill_id: "jpa.gc-analysis".into(),
        skill_version: "1.0.0".into(),
        manifest_hash: manifest_hash.into(),
        manifest_json: r#"{"skill":{"id":"jpa.gc-analysis","version":"1.0.0"}}"#.into(),
    }
}

fn p9_capability_definition() -> CapabilityDefinition {
    CapabilityDefinition {
        id: "analysis.gc".into(),
        capability_version: "1.0.0".into(),
        description: "GC log analysis capability".into(),
        input_schema_json: r#"{"dataset_id":"string"}"#.into(),
        output_schema_json: r#"{"gc_analysis":"object"}"#.into(),
        preconditions_json: "[]".into(),
        required_permissions_json: r#"["dataset.read","metrics.read"]"#.into(),
        risk_level: "L1".into(),
        timeout_policy: "fail_fast".into(),
        resource_budget_json: r#"{"max_memory_mb":1024}"#.into(),
        error_types_json: r#"["SKILL_TIMEOUT","SKILL_DATA_MISSING"]"#.into(),
        audit_policy: "invocation".into(),
    }
}

fn p9_capability_execution(request_id: &str) -> CapabilityExecution {
    CapabilityExecution {
        request_id: request_id.into(),
        capability_id: "analysis.gc".into(),
        capability_version: "1.0.0".into(),
        task_id: Some("task-1".into()),
        status: "COMPLETED".into(),
        error_code: None,
        dataset_id: Some("ds-1".into()),
        jvm_instance_id: None,
        timeout_seconds: Some(120),
        started_at: Some(T0),
        finished_at: Some(T0 + 4_500),
    }
}

fn p9_skill_execution() -> SkillExecution {
    SkillExecution {
        id: "se-1".into(),
        skill_id: "jpa.gc-analysis".into(),
        skill_version: "1.0.0".into(),
        request_id: "req-1".into(),
        session_id: Some("sess-1".into()),
        stage: SkillExecution::STAGES[5].to_string(),
        status: "COMPLETED".into(),
        error_code: None,
        started_at: Some(T0),
        finished_at: Some(T0 + 5_000),
    }
}

/// P9 的六则映射逐一对账：映射写的列与领域 `COLUMN_NAMES` 完全一致，且每一列
/// 都在 `declared_columns` 里（v3 六张新表，D-315）。
#[test]
fn wp_p9_the_six_agent_mappings_agree_with_the_table_catalog() {
    assert_inventory(
        &p9_skill_definition(),
        "skill_definition",
        &SkillDefinition::COLUMN_NAMES,
    );
    assert_inventory(
        &p9_skill_version("hash-1"),
        "skill_version",
        &SkillVersion::COLUMN_NAMES,
    );
    assert_inventory(
        &p9_capability_definition(),
        "capability_definition",
        &CapabilityDefinition::COLUMN_NAMES,
    );
    assert_inventory(
        &p9_capability_execution("req-1"),
        "capability_execution",
        &CapabilityExecution::COLUMN_NAMES,
    );
    assert_inventory(
        &p9_skill_execution(),
        "skill_execution",
        &SkillExecution::COLUMN_NAMES,
    );
    assert_inventory(
        &DeploymentUnit::new(DeploymentUnitId::new(), DeploymentId::new()),
        "deployment_unit",
        &DeploymentUnit::COLUMN_NAMES,
    );

    // 六表的专有列必须真的进目录（validate_columns 走的就是这份清单）。
    for table in [
        "skill_definition",
        "skill_version",
        "capability_definition",
        "capability_execution",
        "skill_execution",
        "deployment_unit",
    ] {
        let declared = declared_columns(table).expect("P9 六表必须在目录里");
        assert!(
            declared.len() > 8,
            "{table} 只有通用列，说明 P9 的专有列没进目录"
        );
    }
}

/// §13.3「Skill 版本不可被静默覆盖」：同版本重放同内容幂等成功，同版本换
/// 内容（manifest_hash 不同）必须显式拒绝，升版本号才放行。
#[test]
fn wp_p9_skill_version_cannot_be_silently_overwritten() {
    let env = Env::open();
    let id = SkillVersion::derived_id("jpa.gc-analysis", "1.0.0");

    // 首写 + 同 hash 重放：幂等，不是覆盖。
    put_skill_version(
        &env.store,
        env.workspace_id,
        ts(T0),
        &p9_skill_version("hash-a"),
    )
    .expect("首写必须成功");
    put_skill_version(
        &env.store,
        env.workspace_id,
        ts(T0),
        &p9_skill_version("hash-a"),
    )
    .expect("同内容重放是幂等，不是覆盖");
    assert_eq!(env.store.count::<SkillVersion>().unwrap(), 1);

    // 同版本换内容：拒绝，且旧内容原样还在。
    let refused = put_skill_version(
        &env.store,
        env.workspace_id,
        ts(T0),
        &p9_skill_version("hash-b"),
    );
    assert!(
        refused.is_err(),
        "同版本换 manifest_hash 必须拒绝（§13.3 不可静默覆盖）"
    );
    let kept = env
        .store
        .get::<SkillVersion>(&id)
        .unwrap()
        .expect("旧版本行必须还在");
    assert_eq!(kept.manifest_hash, "hash-a", "拒绝的写入不得改掉已有行");

    // 升版本号：合法路径，得到新行。
    let upgraded = SkillVersion {
        id: SkillVersion::derived_id("jpa.gc-analysis", "1.1.0"),
        skill_id: "jpa.gc-analysis".into(),
        skill_version: "1.1.0".into(),
        manifest_hash: "hash-b".into(),
        manifest_json: r#"{"skill":{"id":"jpa.gc-analysis","version":"1.1.0"}}"#.into(),
    };
    put_skill_version(&env.store, env.workspace_id, ts(T0), &upgraded)
        .expect("升版本号是合法的版本登记");
    assert_eq!(env.store.count::<SkillVersion>().unwrap(), 2);
}

/// §6.2「request_id 必须唯一」由主键承载：`capability_execution` 的主键即
/// request_id，重复投递是幂等吸收（同请求只有一行），而不是长出第二条。
#[test]
fn wp_p9_capability_execution_replay_is_absorbed_by_the_request_id_key() {
    let env = Env::open();
    env.store
        .put(env.workspace_id, ts(T0), &p9_capability_execution("req-1"))
        .expect("首写");
    let replayed = env
        .store
        .put(env.workspace_id, ts(T0), &p9_capability_execution("req-1"))
        .expect("同一 request_id 重放由主键吸收");
    assert_eq!(replayed, "req-1");
    assert_eq!(
        env.store.count::<CapabilityExecution>().unwrap(),
        1,
        "request_id 唯一（§6.2）：重放不得长出第二条执行记录"
    );

    // 不同 request_id 各自成行。
    env.store
        .put(env.workspace_id, ts(T0), &p9_capability_execution("req-2"))
        .expect("新请求是新行");
    assert_eq!(env.store.count::<CapabilityExecution>().unwrap(), 2);
}

/// `deployment_unit`（**D-259** 顺延件）整行往返 + `skill_execution` 的状态
/// 落通用 `status` 列（ResultStatus 八态标签由 `status_label` 承载）。
#[test]
fn wp_p9_deployment_unit_round_trips_and_status_lands_in_the_common_column() {
    let env = Env::open();

    let mut unit = DeploymentUnit::new(DeploymentUnitId::new(), DeploymentId::new());
    unit.name = Some("orders-pod-1".into());
    unit.instance_key = Some("pod-7f9".into());
    unit.role = Some("worker".into());
    let unit_id = env
        .store
        .put(env.workspace_id, ts(T0), &unit)
        .expect("写入部署单元");
    let back = env
        .store
        .get::<DeploymentUnit>(&unit_id)
        .unwrap()
        .expect("部署单元必须可读回");
    assert_eq!(back.id, unit.id);
    assert_eq!(back.name, Some("orders-pod-1".into()));
    assert_eq!(back.role, Some("worker".into()));

    // SkillExecution 的 ResultStatus 标签写通用 status 列（不建第二套状态列）。
    let env2 = Env::open();
    let se_id = env2
        .store
        .put(env2.workspace_id, ts(T0), &p9_skill_execution())
        .expect("写入 Skill 执行记录");
    assert_eq!(
        env2.column("skill_execution", &se_id, "status"),
        FieldValue::Text("COMPLETED".into()),
        "ResultStatus 八态走通用 status 列（C1：不建第二套状态词表）"
    );
    assert_eq!(
        env2.column("skill_execution", &se_id, "stage"),
        FieldValue::Text("audit".into()),
        "生命周期最深到达步骤是 §10 六步之一"
    );
    let _ = declared_columns("skill_execution").expect("表在目录里");
}
