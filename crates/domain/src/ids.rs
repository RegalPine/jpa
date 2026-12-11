//! 领域层类型化标识符（JPA-02-012 §24.10 第 1/2 条）。
//!
//! `kernel` 已提供跨层通用 ID（[`kernel::JvmInstanceId`]、[`kernel::TaskId`]、
//! [`kernel::EventId`]、[`kernel::TraceId`]、[`kernel::SpanId`]、[`kernel::FindingId`]、
//! [`kernel::EvidenceId`]、[`kernel::DatasetId`]、[`kernel::DataSourceId`] 等），
//! 本模块只补充 **P2 领域模型新增、且 kernel 未定义** 的对象标识，避免同一语义出现两套类型。
//!
//! 全部沿用 UUIDv7（时间有序，利于 SQLite 主键局部性与列式文件按时间聚簇），
//! 语义与约束与 kernel 一致：**PID、线程号、类名都不是身份**，只能作为观测属性。

use jpa_kernel::define_id;

define_id! {
    /// 应用身份（JPA-02-001 §5.1 Application）。同一应用可跨多次部署、多主机存在。
    ApplicationId, "application_id"
}

define_id! {
    /// 部署身份（JPA-02-001 §5.1 Deployment）：一次发布/启动配置的逻辑记录。
    DeploymentId, "deployment_id"
}

define_id! {
    /// 部署单元身份（JPA-02-001 §5.1 DeploymentUnit）：部署内可独立运行的单元。
    DeploymentUnitId, "deployment_unit_id"
}

define_id! {
    /// 主机身份（JPA-02-002 §5.1 Host）。machine-id 可 reset，故身份与观测值分离。
    HostId, "host_id"
}

define_id! {
    /// 容器身份（JPA-02-002 §5.1 Container）。容器 ID 会重建，本 ID 由 JPA 侧稳定分配。
    ContainerId, "container_id"
}

define_id! {
    /// 操作系统进程身份（JPA-02-002 §7.5：禁止以 PID 作身份）。
    ProcessId, "process_id"
}

define_id! {
    /// 运行时环境身份（JPA-02-002 §5.1 RuntimeEnvironment）：JDK + 参数 + 主机的组合快照身份。
    RuntimeEnvironmentId, "runtime_environment_id"
}

define_id! {
    /// JVM 运行配置身份（JPA-02-002 §5.1 RuntimeConfiguration）：一组 flag/属性的规范化标识。
    RuntimeConfigurationId, "runtime_configuration_id"
}

define_id! {
    /// 环境快照身份（JPA-02-002 §5.1 EnvironmentSnapshot）：某一刻环境采集结果的集合标识。
    EnvironmentSnapshotId, "environment_snapshot_id"
}

define_id! {
    /// JDK 发行版身份（JPA-02-002 §5.1 JDKDistribution）：厂商 + 构建的稳定标识。
    JdkDistributionId, "jdk_distribution_id"
}

define_id! {
    /// JVM 实现身份（JPA-02-002 §5.1 JVMImplementation）：HotSpot/OpenJ9/Graal 等实现标识。
    JvmImplementationId, "jvm_implementation_id"
}

define_id! {
    /// 线程身份（JPA-02-006 §5）。OS TID 与 JVM tid 都会复用，故身份独立分配。
    ThreadId, "thread_id"
}

define_id! {
    /// 类身份（JPA-02-007 §5）。同名类可被多个 ClassLoader 加载，身份必须含加载域。
    ClassId, "class_id"
}

define_id! {
    /// 类加载器身份（JPA-02-007 §5）。
    ClassLoaderId, "class_loader_id"
}

define_id! {
    /// 方法身份（JPA-02-007 §6）：由 owner class + 名称 + 描述符确定的稳定标识。
    MethodId, "method_id"
}

define_id! {
    /// Profile 身份（JPA-02-003 §5.1 `profile_id`）：一个剖析**数据资产**的标识。
    ///
    /// 与 [`ProfileSessionId`] 必须分开：§5.1 原文「Profile 是分析数据资产，不等同于一次采集操作」。
    ProfileId, "profile_id"
}

define_id! {
    /// Profile 会话身份（JPA-02-003 §5.2 Profile Session）。
    ProfileSessionId, "profile_session_id"
}

define_id! {
    /// 录制身份（JPA-02-003 §5.2 Recording）：一次持续采集（如 JFR 录制文件）的标识。
    RecordingId, "recording_id"
}

define_id! {
    /// 采样身份（JPA-02-003 §6 Sample）：单条样本的稳定标识（用于跨轮去重与关联）。
    SampleId, "sample_id"
}

define_id! {
    /// 栈身份（JPA-02-003 §7 Stack）：同一栈轨迹内容在会话内的去重标识。
    StackId, "stack_id"
}

define_id! {
    /// 堆对象引用身份（JPA-02-004 §5，Heap Dump 内对象的规范标识）。
    ///
    /// P5 Stage 2 把它当作 **§5.1 `object_id` / §5.5 `ObjectLocalId` 的载体**使用
    /// （见 [`crate::memory::ObjectIdentity`]）：一个 `ObjectRefId` 只在所属快照内
    /// 唯一，不得单独作为跨快照身份。不再另立 `ObjectInstanceId`——同一语义
    /// 出现两套类型正是本模块文档禁止的那件事。
    ObjectRefId, "object_ref_id"
}

define_id! {
    /// 堆快照身份（JPA-02-004 §10.1 `snapshot_id`）：一次 Heap Dump 解析结果的标识。
    ///
    /// 它是对象身份的必需上下文（§3.2「对象身份必须具有快照上下文」），
    /// 也是引用路径/支配树结果的作用域（JPA-04-004 §4.1 `heap_dump_id` 与
    /// `graph_snapshot_id` 的区别见 [`crate::memory::HeapGraphSnapshot`]）。
    HeapSnapshotId, "heap_snapshot_id"
}

define_id! {
    /// 堆身份（JPA-02-004 §4.2 `heap_id`）：一个 JVM 实例的堆区域记录。
    HeapId, "heap_id"
}

define_id! {
    /// 内存空间身份（JPA-02-004 §4.1 `memory_space_id`）。
    MemorySpaceId, "memory_space_id"
}

define_id! {
    /// 对象引用边身份（JPA-02-004 §7.1 `reference_id`）。
    ///
    /// 与 [`ObjectRefId`] 不是一回事：后者是「被引用的对象」，本 ID 是「一条边」。
    /// 命名相似是遗留问题，P5 已在此写明（不得靠改名掩盖，旧名已入库）。
    ObjectReferenceId, "object_reference_id"
}

define_id! {
    /// GC Root 身份（JPA-02-004 §8.2 `root_id`、JPA-04-004 §4.6 `root_key`）。
    GcRootId, "gc_root_id"
}

define_id! {
    /// 内存对象图快照身份（JPA-04-004 §4.1 `graph_snapshot_id`）。
    ///
    /// 与 [`crate::ids::HeapSnapshotId`] **不是一个东西**：一个 Heap Dump（本体快照）
    /// 可以按不同的可达性策略/引用边过滤规则构建出多张对象图，混用一个 ID 会让
    /// 「哪个图算出的 retained size」无法回溯（§4.1 同时列出 `heap_dump_id` 与
    /// `graph_snapshot_id` 正是这个意思）。
    GraphSnapshotId, "graph_snapshot_id"
}

define_id! {
    /// GC 周期身份（JPA-02-005 §4.3 `cycle_id`、JPA-04-006 §4.2 `cycle_id`）。
    ///
    /// 与 [`jpa_kernel::EventId`] 不同：一个周期可以由多个事件组成（§4.3），
    /// 共用一个 ID 会让「事件」与「周期」无法分别回谈。
    GcCycleId, "gc_cycle_id"
}

define_id! {
    /// GC 阶段身份（JPA-02-005 §4.5 `phase_id`、JPA-04-006 §4.3 `phase_id`）。
    GcPhaseId, "gc_phase_id"
}

define_id! {
    /// GC 暂停身份（JPA-02-005 §6.1 `pause_id`、JPA-04-006 §4.4 `pause_id`）。
    ///
    /// 暂停必须独立标识而不能附属于阶段：JPA-04-006 §4.4 明文
    /// 「GC Pause 与 GC Phase 不应直接合并」。
    GcPauseId, "gc_pause_id"
}

define_id! {
    /// 垃圾收集器身份（JPA-02-005 §4.1 `collector_id`）。
    ///
    /// 收集器**名称不是身份**（§4.1「收集器名称和行为必须结合 JDK 版本解释」），
    /// 故名称只是观测属性，本 ID 由平台分配。
    GcCollectorId, "gc_collector_id"
}

define_id! {
    /// GC 回收结果身份（JPA-02-005 §10.1 `result_id`）。
    GcReclamationId, "gc_reclamation_id"
}

define_id! {
    /// 支配树身份（JPA-02-004 §17.1 `DominatorTreeId`）：一次支配关系计算结果的标识，
    /// 用于把「哪棵树的数字」可回溯地写进结论。
    DominatorTreeId, "dominator_tree_id"
}

define_id! {
    /// 保留集身份（JPA-02-004 §9.4 `Retained Set`）：单个对象的 retained set 记录。
    RetainedSetId, "retained_set_id"
}

define_id! {
    /// 关联关系身份（JPA-02-011 §15.3 `correlation_id`）。
    RelationId, "relation_id"
}

define_id! {
    /// 质量评价身份（JPA-02-012 §21.4）：一次评估结果的标识，便于追溯算法版本。
    QualityAssessmentId, "quality_assessment_id"
}

define_id! {
    /// 分析结果身份（JPA-02-012 §24.1 `AnalysisResult`）。
    AnalysisResultId, "analysis_result_id"
}

define_id! {
    /// 指标身份（JPA-02-012 §24.1 `Metric`）。
    MetricId, "metric_id"
}

define_id! {
    /// Profile 对比身份（JPA-02-003 §12.2 `comparison_id`）。
    ///
    /// 单独立标识而不是复用 `AnalysisResultId`：一次对比的可比性判定与差异值
    /// 需要独立回谈（「这两份 Profile 到底可不可比」本身就是结论），
    /// 混进分析结果会让判定无法单独版本化。
    ComparisonId, "comparison_id"
}

// ── P6 WP-P6-004~006 / WP-P6-003 启用的四个标识（JPA-02-006 §19.1 已定义，此前无消费者）──

define_id! {
    /// 锁对象身份（JPA-02-006 §19.1 `LockId`、JPA-04-007 §4.1）。
    ///
    /// **对象引用与 `identity_hash` 都不是身份**：`JPA-04-007 §4.3` 第 3 条要求锁身份
    /// 优先用 `object_reference` + 快照上下文，退化时使用
    /// `(class, identity_hash, 快照批次)` 三元组并**标注推断**——那三元组落在
    /// [`crate::lock::Lock`] 的观测字段上，本 ID 由平台分配。
    LockId, "lock_id"
}

define_id! {
    /// 锁竞争记录身份（JPA-02-006 §13.2 `contention_id`、§19.1）。
    ///
    /// 与 `LockId` 分离是刻意的：一把锁可以有多条竞争记录（§4.2 `Lock HAS_CONTENTION`
    /// 基数 1:N），合并成一个 ID 就把「谁在等」压回了「哪把锁」。
    ContentionId, "contention_id"
}

define_id! {
    /// 死锁（候选）环身份（JPA-02-006 §19.1 `DeadlockId`）。
    ///
    /// 不复用 `FindingId`：`JPA-04-007 §17` 约束 3 规定死锁结论以 `Finding` 承载，
    /// 但**环本身**要能被多条结论引用并与 JVM 自述数量对账（§11.3 硬禁令第 3 条），
    /// 因此环身份与结论身份分离。
    DeadlockId, "deadlock_id"
}

define_id! {
    /// 线程池身份（JPA-02-006 §11.1 `pool_id`、§19.1）。
    ///
    /// 池名不是身份（`pool_name` 只是观测属性）：同名的两个 `ThreadPoolExecutor`
    /// 必须可共存并可区分，与线程模型 §3.1「名称不参与身份」同构。
    ThreadPoolId, "thread_pool_id"
}

// ── P7 Stage 2 在线监控与运行时诊断（计划 §Stage 2 原文 + JPA-02-012 §8.4/§8.5、JPA-05-001 §7.1）──

define_id! {
    /// 指标点身份（JPA-02-012 §8.4 `point_id`、§24.6 `id`）。
    ///
    /// 与 [`MetricId`] 分离是因为基数是 1:N：一个指标定义对应整条时间序列上的
    /// 成千上万个点。合并成一个 ID 会让「重放同一个点」与「同一指标的第二个点」
    /// 在库里无法区分，而 §7.5 的幂等恰恰要求前者可判。
    MetricPointId, "metric_point_id"
}

define_id! {
    /// 指标序列身份（JPA-02-012 §8.5：相同语义 + 相同维度的一组点）。
    ///
    /// 它**不是** `(metric_id, attributes)` 的派生哈希而是独立身份，理由是 §8.5 的
    /// 「相同维度」在跨来源合并时本身可能是推断（JMX 的 pool 名与 JFR 的 pool 名
    /// 不一定字面相同）：身份由平台分配并携带其判定依据，才能把「我们认为是同一条
    /// 序列」这件事本身变成可回溯的结论，而不是哈希里不可见的隐含假设。
    MetricSeriesId, "metric_series_id"
}

define_id! {
    /// 采集会话身份（计划 §Stage 1 `collection_session.session_id`、JPA-03-004 §5.5）。
    ///
    /// 与 `kernel::TaskId` 分离：一次调度任务可以重放多个会话（取消后重试），
    /// 而会话才是幂等判定与预算扣减的载体。
    CollectionSessionId, "collection_session_id"
}

define_id! {
    /// 聚合行身份（`metric_aggregate.aggregate_id`、JPA-02-012 §16.5）。
    ///
    /// 不沿用 [`MetricSeriesId`]：一条序列会被降采样成多个窗口行（1:N），
    /// 共用身份会让「同一个序列的不同窗口」在主键上碰撞。
    MetricAggregateId, "aggregate_id"
}

define_id! {
    /// 诊断任务身份（JPA-05-001 §7.1 `Task ID`）。
    ///
    /// 不复用 `kernel::TaskId`：`Task ID` 是 §7.1 十二字段里诊断对象**自身**的身份，
    /// 而调度侧身份在本模型里是 `DiagnosticTask::task_ref`（指向 `jpa-task` 的既有
    /// `task` 表）。计划 §Stage 2 明写「`jpa-task` 继续做唯一调度器」，两个字段各自
    /// 可空可非空，合并就会让「已创建但未提交调度」的诊断任务无法表达。
    DiagnosticTaskId, "diagnostic_task_id"
}

define_id! {
    /// 诊断计划身份（JPA-05-001 §8.1 `Plan ID`）。
    ///
    /// 与任务身份分离是 §8.2 的直接要求：同一份计划可由用户手动、预定义模板、
    /// 规则引擎三种途径产出并被多个任务复用，绑定到任务就把复用变成了复制。
    DiagnosticPlanId, "diagnostic_plan_id"
}
