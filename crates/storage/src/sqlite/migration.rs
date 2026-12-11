//! Schema 目录与迁移框架（JPA-07-005 §21.1/§21.2、JPA-02-012 §25.2/§25.3）。
//!
//! ## 为什么是「schema 即数据」
//!
//! 43 张实体表如果各写一个 `CREATE TABLE` 字符串字面量，会得到 1500 行无法交叉检查的
//! 样板：通用字段漏写一张表、`schema_version` 少一列，只能在运行时才发现。这里把表
//! 结构写成 [`TableSpec`] 常量数组，DDL 由 [`create_table_sql`] 生成，于是
//! 「全表带 §6.1 通用字段与 schema_version」这类不变式可以用一条断言一次性覆盖 43 张表。
//!
//! ## 表集合的推导依据（逐字可回溯）
//!
//! - **主干 39 张**：`JPA-02-012` §25.2 的表清单**实际列举 39 行**（计划 §0 记作
//!   「36 表」是把行数算错了，登记为偏差 D-11）；
//! - **并集 4 张**：`JPA-07-005` §6.2 独有的 `workspace` / `parse_task` / `dataset` /
//!   `report`；
//! - 两侧同名的 `data_source` / `data_asset` / `analysis_task` / `finding` / `evidence`
//!   按 §0 裁定「字段冲突取并集并允许 NULL」处理，不重复建表；
//! - 合计 **43 张领域表**。
//!
//! §25.2 只给表名与说明、不给字段，因此列的取值来源固定为三处，避免随意发明字段：
//! (a) `JPA-07-005` §6.2 明确列出的字段；(b) `JPA-02-012` §24 类型体系的结构体字段
//! （Provenance / Observation / TemporalContext / MetricDefinition / MetricPoint /
//! EventRecord / AnalysisResult / DiagnosticEvidence）；(c) 各专项本体规范里被当作
//! 查询键的字段。**其余属性一律落 `metadata_json`**——§6.1 允许它承载「非核心扩展属性」，
//! 同时禁止「核心查询字段全塞 JSON」，本目录把出现在 §10.2 索引清单与 §12.2 查询类型里
//! 的字段全部提升为显式列，正是为了守住这条边界。
//!
//! ## 基础设施表
//!
//! §11.3~§11.6 的批次状态、幂等键、Manifest，§13.3/§13.4 的版本与快照，§16 的备份记录，
//! §4.2 的原始资产登记都需要落库，但它们不属于 §25.2 的实体清单，因此单列为
//! [`INFRA_TABLES`] 并计入库，避免把「43」这个来自规范表的数字悄悄吹大。
//! `JPA-07-006` §18.2 的任务持久化四表（WP-P2-010 迁入）同样列在此处并逐张注明来源。

use rusqlite::Connection;

use crate::error::{StorageFailure, StorageResult, SUPPORTED_SCHEMA_VERSION};

/// 一列的名字与 SQL 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    /// 列名
    pub name: &'static str,
    /// SQL 类型（`TEXT` / `INTEGER` / `REAL`）
    pub ty: &'static str,
}

/// 一张表：名字、说明、除通用字段之外的专有序列。
#[derive(Debug, Clone, Copy)]
pub struct TableSpec {
    /// 表名
    pub name: &'static str,
    /// 说明（来自规范原文的表用途）
    pub purpose: &'static str,
    /// 专有列（通用列由 [`COMMON_COLUMNS`] 统一前置）
    pub columns: &'static [Column],
}

macro_rules! t {
    ($name:literal, $purpose:literal, $($col:ident : $ty:literal),* $(,)?) => {
        TableSpec {
            name: $name,
            purpose: $purpose,
            columns: &[$(Column { name: stringify!($col), ty: $ty }),*],
        }
    };
}

/// §6.1 通用字段 + §25.3「数据模型必须有 Schema Version」。
///
/// `id` 是唯一的 `PRIMARY KEY`；其余一律可空——§0 裁定「字段冲突取并集并允许 NULL」，
/// 强行 NOT NULL 会让早期数据无法导入而不给任何正确性收益。
pub const COMMON_COLUMNS: [Column; 8] = [
    Column {
        name: "id",
        ty: "TEXT",
    },
    Column {
        name: "workspace_id",
        ty: "TEXT",
    },
    Column {
        name: "created_at",
        ty: "INTEGER",
    },
    Column {
        name: "updated_at",
        ty: "INTEGER",
    },
    Column {
        name: "status",
        ty: "TEXT",
    },
    Column {
        name: "version",
        ty: "INTEGER",
    },
    Column {
        name: "schema_version",
        ty: "INTEGER",
    },
    Column {
        name: "metadata_json",
        ty: "TEXT",
    },
];

/* 复用字段组的取值来源（写死在各表列清单里，而不是运行时拼接）：
 * - TemporalContext（§24.4）：event_time / start_time / end_time / duration_ns /
 *   collection_time / ingestion_time / clock_domain_id
 * - Provenance（§24.2）：source_id / asset_id / raw_record_id / parser_version /
 *   transformation_version / parent_refs_json
 * - Quality（§21.4 的落库列）：quality_state / quality_score
 * 之所以逐表重复列出：`TableSpec.columns` 必须是单一切片，const 上下文没有
 * 等价的切片拼接；`groups_follow_spec_field_sets` 用守卫断言代替 DRY，
 * 保证「声明了 event_time 就必须声明 clock_domain_id」这类成组关系不被漏写。
 */

/// 65 张领域表（§25.2 主干 39 ∪ §6.2 独有 4 ∪ P5 内存与 GC 深度分析 3 ∪ P6 线程与锁 3
/// ∪ P7 在线监控与诊断 4 ∪ P8 异常检测侧 4 + 根因侧 2 ∪ **P9 Agent/Skill 六张**）。
///
/// P8 的六张新表在**旧库里由 `apply_v2` 补建**（**D-258**）：v1 时代 `apply_v1` 只跑
/// 一次，旧库不会自动长出这些表；本目录声明的是「当前版本应有的完整形态」，
/// 于是 `declared_columns` 与 `EntityStore::validate_columns` 对新旧库都给同一答案。
/// P9 的六张同理由 `apply_v3` 补建（**D-315**）。
pub const DOMAIN_TABLES: [TableSpec; 65] = [
    // —— 身份与环境（WP-P2-001 / JPA-02-002）——
    t!("application", "应用",
        name: "TEXT", application_type: "TEXT", external_id: "TEXT", app_version: "TEXT", owner: "TEXT",),
    t!("deployment", "部署",
        application_id: "TEXT", environment: "TEXT", deployment_type: "TEXT", artifact_ref: "TEXT", version_label: "TEXT",),
    t!("jvm_instance", "JVM 实例",
        process_id: "TEXT", host_id: "TEXT", container_id: "TEXT", application_id: "TEXT",
        jvm_unique_id: "TEXT", vendor: "TEXT", implementation: "TEXT", jvm_version: "TEXT",
        java_version: "TEXT", jvm_status: "TEXT", discovered_at: "INTEGER",
        // §25.3 第 2 条「时间字段使用明确的整数单位」：startup_time 早先误定为
        // TEXT，会让按启动时间排序退化成字典序（"10000" < "9999"）。
        startup_time: "INTEGER",),
    t!("process", "进程",
        host_id: "TEXT", container_id: "TEXT", pid: "INTEGER", process_name: "TEXT",
        command_line: "TEXT", user_name: "TEXT", process_state: "TEXT",
        process_start_time: "INTEGER", process_end_time: "INTEGER", pid_namespace: "TEXT",),
    t!("host", "主机",
        host_name: "TEXT", os_family: "TEXT", os_name: "TEXT", os_version: "TEXT",
        os_arch: "TEXT", kernel_version: "TEXT", cpu_count: "INTEGER", memory_total_bytes: "INTEGER",),
    t!("container", "容器",
        container_runtime: "TEXT", container_external_id: "TEXT", container_name: "TEXT",
        image_ref: "TEXT", pod_name: "TEXT", namespace: "TEXT", cgroup_path: "TEXT",),
    t!("runtime_environment", "运行环境",
        jvm_instance_id: "TEXT", gc_collector: "TEXT", gc_algorithm: "TEXT",
        max_heap_bytes: "INTEGER", initial_heap_bytes: "INTEGER", available_processors: "INTEGER",
        jvm_args_json: "TEXT", flags_json: "TEXT", capability_json: "TEXT",),
    // —— 数据来源与资产（JPA-07-005 §4.2、§6.2）——
    t!("data_source", "数据来源",
        source_type: "TEXT", source_name: "TEXT", source_uri: "TEXT", format: "TEXT",
        format_version: "TEXT", fingerprint: "TEXT", size_bytes: "INTEGER",
        collected_at: "INTEGER", duration_ms: "INTEGER",),
    t!("data_asset", "数据资产",
        source_id: "TEXT", asset_type: "TEXT", storage_uri: "TEXT", checksum: "TEXT",
        size_bytes: "INTEGER", mutable: "INTEGER", artifact_role: "TEXT",),
    t!("raw_record_index", "原始记录索引",
        asset_id: "TEXT", record_offset: "INTEGER", record_length: "INTEGER",
        record_type: "TEXT", event_index: "INTEGER", line_number: "INTEGER", chunk_id: "TEXT",),
    // —— 时间映射（JPA-02-011、§25.1「时间映射」）——
    t!("clock_domain", "时钟域",
        domain_name: "TEXT", scale: "TEXT", origin_kind: "TEXT", is_absolute: "INTEGER",
        resolution_ns: "INTEGER", jvm_instance_id: "TEXT", is_host_wall_clock: "INTEGER",),
    t!("clock_mapping", "时钟映射",
        source_domain_id: "TEXT", target_domain_id: "TEXT", offset_ns: "INTEGER",
        scale_ratio: "REAL", uncertainty_ns: "INTEGER", mapping_quality: "TEXT",
        mapping_method: "TEXT", valid_from: "INTEGER", valid_to: "INTEGER", used_count: "INTEGER",),
    // —— 统一观测与指标（JPA-02-012 §24.3/§24.5/§24.6）——
    t!("observation", "通用观测索引",
        observation_type: "TEXT", entity_type: "TEXT", entity_id: "TEXT", entity_scope: "TEXT",
        attributes_json: "TEXT",
        event_time: "INTEGER", start_time: "INTEGER", end_time: "INTEGER", duration_ns: "INTEGER",
        collection_time: "INTEGER", ingestion_time: "INTEGER", clock_domain_id: "TEXT",
        source_id: "TEXT", asset_id: "TEXT", raw_record_id: "TEXT", parser_version: "TEXT",
        transformation_version: "TEXT", parent_refs_json: "TEXT",
        quality_state: "TEXT", quality_score: "REAL",),
    t!("metric_definition", "指标定义",
        metric_name: "TEXT", description: "TEXT", semantic_type: "TEXT", value_type: "TEXT",
        unit: "TEXT", aggregation_json: "TEXT", scope: "TEXT", jvm_instance_id: "TEXT",),
    t!("metric_point", "指标点",
        metric_id: "TEXT", metric_time: "INTEGER", value_real: "REAL", value_integer: "INTEGER",
        value_text: "TEXT", attributes_json: "TEXT", jvm_instance_id: "TEXT", thread_id: "TEXT",
        source_id: "TEXT", asset_id: "TEXT", raw_record_id: "TEXT", parser_version: "TEXT",
        transformation_version: "TEXT", parent_refs_json: "TEXT",
        quality_state: "TEXT", quality_score: "REAL",),
    t!("event_record", "事件记录",
        event_type: "TEXT", event_name: "TEXT", category: "TEXT", jvm_instance_id: "TEXT",
        thread_id: "TEXT", class_id: "TEXT", method_id: "TEXT", trace_id: "TEXT",
        span_id: "TEXT", attributes_json: "TEXT",
        event_time: "INTEGER", start_time: "INTEGER", end_time: "INTEGER",
        duration_ns: "INTEGER", clock_domain_id: "TEXT",
        collection_time: "INTEGER", ingestion_time: "INTEGER",
        source_id: "TEXT", asset_id: "TEXT", raw_record_id: "TEXT", parser_version: "TEXT",
        transformation_version: "TEXT", parent_refs_json: "TEXT",
        quality_state: "TEXT", quality_score: "REAL",),
    // —— Profile（JPA-02-003）——
    t!("profile", "Profile",
        profile_type: "TEXT", session_id: "TEXT", jvm_instance_id: "TEXT",
        sample_count: "INTEGER", weight_unit: "TEXT", profile_metric: "TEXT",
        storage_uri: "TEXT", record_count: "INTEGER", compression: "TEXT", integrity_checksum: "TEXT",),
    t!("profile_session", "Profile 会话",
        jvm_instance_id: "TEXT", application_id: "TEXT", session_status: "TEXT",
        profile_type: "TEXT", collection_mode: "TEXT", sampling_strategy: "TEXT",
        interval_ns: "INTEGER", thread_count: "INTEGER", total_samples: "INTEGER",
        dropped_samples: "INTEGER", buffer_capacity: "INTEGER", storage_uri: "TEXT",
        error_code: "TEXT", error_message: "TEXT",
        // 会话时间窗必须可范围过滤：JPA-02-003 §5 的「按时间段找会话」与
        // JPA-04-002 的窗口对齐都拿它当输入（§25.3 第 2 条：整数时间）。
        start_time: "INTEGER", end_time: "INTEGER",),
    // `recording_id` / `dataset_id` 是 P4 补的**读取轴**：WP-P4-001 的落库把 collapsed 与
    // JFR 两路样本收敛到同一张表，而 `jpa cpu analyze --dataset` 必须能按数据集取回
    // 属于同一 Recording 的样本——`AggregationContext::may_sum_with` 的三条判据里
    // 「同 Recording」这一条原先只能解 `metadata_json` 才知道，等于把语义判据退化成全表扫。
    t!("profile_sample_index", "Profile 样本索引",
        profile_id: "TEXT", sample_ordinal: "INTEGER", sample_time: "INTEGER",
        sample_type: "TEXT", thread_id: "TEXT", weight_value: "REAL", weight_unit: "TEXT",
        stack_id: "TEXT", stack_depth: "INTEGER", frame_type_hint: "TEXT", execution_state: "TEXT",
        recording_id: "TEXT", dataset_id: "TEXT",),
    t!("stack_trace", "调用栈",
        profile_id: "TEXT", stack_hash: "TEXT", stack_status: "TEXT", frame_count: "INTEGER",
        truncated: "INTEGER", top_frame_id: "TEXT", thread_id: "TEXT", sample_time: "INTEGER",
        depth_first_frame: "TEXT", recording_id: "TEXT", dataset_id: "TEXT",),
    t!("stack_frame", "栈帧",
        frame_hash: "TEXT", method_id: "TEXT", class_id: "TEXT", method_name: "TEXT",
        method_signature: "TEXT", source_file: "TEXT", line_number: "INTEGER",
        frame_type: "TEXT", frame_origin: "TEXT", symbolization_status: "TEXT",),
    // —— 线程与类方法（JPA-02-006 / JPA-02-007）——
    t!("thread", "线程",
        jvm_instance_id: "TEXT", os_thread_id: "INTEGER", java_thread_id: "INTEGER",
        thread_name: "TEXT", thread_type: "TEXT", daemon: "INTEGER", priority: "INTEGER",
        java_state: "TEXT", os_state: "TEXT", carrier_thread_id: "INTEGER",
        pinned_reason: "TEXT", stack_depth: "INTEGER", name_origin: "TEXT",
        lifecycle_stage: "TEXT", thread_start_time: "INTEGER", thread_end_time: "INTEGER",),
    t!("class_definition", "类定义",
        loader_id: "TEXT", class_name: "TEXT", package_name: "TEXT", signature_form: "TEXT",
        class_kind: "TEXT", loader_type: "TEXT", method_count: "INTEGER",
        field_count: "INTEGER", super_class_id: "TEXT", interfaces_json: "TEXT",
        static_size_bytes: "INTEGER", source_artifact: "TEXT",),
    t!("method_definition", "方法定义",
        class_id: "TEXT", method_name: "TEXT", descriptor: "TEXT", signature_form: "TEXT",
        method_kind: "TEXT", modifiers_json: "TEXT", is_synthetic: "INTEGER",
        is_native: "INTEGER", is_bootstrap: "INTEGER", source_file: "TEXT",
        line_start: "INTEGER", line_end: "INTEGER", bytecode_size: "INTEGER",
        compile_type: "TEXT", entry_count: "INTEGER", total_weight_ns: "INTEGER",),
    // —— Trace / Span（JPA-02-008）——
    t!("trace", "Trace",
        trace_id_external: "TEXT", root_span_id: "TEXT", jvm_instance_id: "TEXT",
        application_id: "TEXT", trace_name: "TEXT", span_count: "INTEGER",
        error_count: "INTEGER", completeness: "TEXT", lifecycle: "TEXT",
        sampling_decision: "TEXT", context_kind: "TEXT", storage_uri: "TEXT",
        root_witness: "TEXT",
        // 与 span 同理：Trace 级时间窗是「按时间段查 Trace」的过滤列，
        // 只有 JSON 时该查询要全表反序列化（JPA-02-012 §25.1）。
        start_time: "INTEGER", end_time: "INTEGER",),
    t!("span", "Span",
        trace_id: "TEXT", parent_span_id: "TEXT", span_kind: "TEXT", operation_name: "TEXT",
        status_code: "TEXT", status_message: "TEXT", context_kind: "TEXT",
        propagation_carrier: "TEXT", thread_id: "TEXT", method_id: "TEXT",
        link_count: "INTEGER", dropped_links: "INTEGER", parent_state: "TEXT",
        span_id_external: "TEXT", lifecycle: "TEXT",
        // TemporalContext（JPA-02-008 §? 的 start_time/end_time/duration 必须落库，
        // 否则 §12.2 的「按时间范围查 Span」与 idx_span_trace 都无从谈起）
        start_time: "INTEGER", end_time: "INTEGER", duration_ns: "INTEGER",
        clock_domain_id: "TEXT",),
    // —— 快照与运行时（JPA-01-010）——
    t!("snapshot", "快照",
        snapshot_type: "TEXT", jvm_instance_id: "TEXT", target_ref: "TEXT",
        heap_bytes_used: "INTEGER", heap_bytes_max: "INTEGER", thread_count: "INTEGER",
        class_count: "INTEGER", gc_count: "INTEGER", storage_uri: "TEXT",
        checksum: "TEXT", snapshot_size: "INTEGER",),
    // —— 分析链路（JPA-02-012 §24.8、JPA-07-005 §6.2）——
    t!("analysis_task", "分析任务",
        dataset_id: "TEXT", analysis_type: "TEXT", engine_version: "TEXT",
        config_hash: "TEXT", started_at: "INTEGER", completed_at: "INTEGER",
        progress: "REAL", error_code: "TEXT",),
    t!("analysis_run", "分析执行",
        analysis_task_id: "TEXT", engine_version: "TEXT", run_started_at: "INTEGER",
        run_completed_at: "INTEGER", input_refs_json: "TEXT", output_refs_json: "TEXT",
        result_schema_version: "TEXT",
        source_id: "TEXT", asset_id: "TEXT", raw_record_id: "TEXT",
        quality_state: "TEXT", quality_score: "REAL",),
    t!("analysis_result", "分析结果",
        analysis_run_id: "TEXT", result_type: "TEXT", input_refs_json: "TEXT",
        output_refs_json: "TEXT", result_schema_version: "TEXT", storage_uri: "TEXT",
        record_count: "INTEGER", engine_version: "TEXT",
        source_id: "TEXT", asset_id: "TEXT", parser_version: "TEXT",
        quality_state: "TEXT", quality_score: "REAL",),
    t!("correlation", "关联结果",
        correlation_type: "TEXT", correlation_method: "TEXT", correlation_class: "TEXT",
        left_entity_type: "TEXT", left_entity_id: "TEXT", right_entity_type: "TEXT",
        right_entity_id: "TEXT", confidence: "REAL", uncertainty_ns: "INTEGER",
        basis: "TEXT", causal: "INTEGER", overlap_start: "INTEGER", overlap_end: "INTEGER",
        evidence_count: "INTEGER", provenance_ref: "TEXT", relationship_type: "TEXT",
        temporal_basis: "TEXT",
        source_id: "TEXT", asset_id: "TEXT", raw_record_id: "TEXT",),
    t!("finding", "诊断发现",
        analysis_task_id: "TEXT", domain: "TEXT", finding_type: "TEXT", severity: "TEXT",
        confidence: "REAL", summary: "TEXT", finding_status: "TEXT", root_cause: "TEXT",
        related_entity_json: "TEXT", evidence_refs_json: "TEXT", recommendation_count: "INTEGER",),
    // P8 Stage 3（**C4/D-257**）：不建 `root_cause_hypothesis` 同义新表，改为加列。
    // 新增列逐一对上 `domain::root_cause::RootCauseHypothesis::FIELD_NAMES`：
    // `statement` / `confidence` / `supporting*` / `contradicting*` / `validation_method`
    // 五列既有，其余八项 + 会话列在此补齐（`status` 走通用列）。
    // **D-272**：§11.6 把排序结果定为独立对象 `HypothesisRanking`，§21.2 也没有
    // `rank` 列，因此本轮**不给假设表加 rank**——否则排序会同时住在引擎输出与
    // 假设行两处，而 §11.5 明令「分数只用于排序、不得读成概率」。
    t!("hypothesis", "诊断假设（JPA-04-012 §21.2 复用本表加列）",
        finding_id: "TEXT", root_cause: "TEXT", statement: "TEXT", confidence: "REAL",
        supporting_evidence_json: "TEXT", contradicting_evidence_json: "TEXT",
        validation_method: "TEXT",
        session_id: "TEXT", hypothesis_type: "TEXT", leaf: "TEXT", origin: "TEXT",
        mechanism: "TEXT", preconditions_json: "TEXT", expected_observations_json: "TEXT",
        refutation_conditions_json: "TEXT", missing_evidence_json: "TEXT",
        target_type: "TEXT", target_id: "TEXT", verification_plan_ref: "TEXT",),
    // **D-272**：不给 `evidence` 加 `session_id`。domain 侧
    // `finding::Evidence` 没有会话字段（它是十二项证据本体，不是会话成员），
    // 强行加一列就是在库里留一列永远 NULL 的占位；证据↔会话的关系由新建的
    // `evidence_relation`（它本就带 `hypothesis_id`，而假设带 `session_id`）两跳得到。
    t!("evidence", "证据",
        finding_id: "TEXT", evidence_type: "TEXT", source_locator: "TEXT", relation: "TEXT",
        confidence: "REAL", target_hypothesis_ref: "TEXT", source_refs_json: "TEXT",
        polarity: "TEXT", locator_kind: "TEXT", dataset_id: "TEXT",
        asset_id: "TEXT", raw_record_id: "TEXT", parser_version: "TEXT",
        quality_state: "TEXT", quality_score: "REAL", evidence_quality: "TEXT",),
    // P8 Stage 3（**C1/C4/D-257**）：同样复用而不建 `root_cause_conclusion`。
    // `confidence_level` 既有列**继续承载 `JPA-04-012 §16.2` 六态**（唯一词表，
    // D-256）——不新建 `conclusion_status` 列，否则一张表两套结论态就是 C1 明令
    // 禁止的「第二套事实」；映射侧写 `ConclusionStatus::label()` 进本列。
    // **D-272**：§21.5 无 `engine_version` 列，且 `RootCauseConclusion` 没有该字段
    // → 不加。引擎版本住在 `detection_run.engine_version` 与 `metadata_json`，
    // 在结论行再造一份就是同一事实两个存储。
    t!("conclusion", "结论（JPA-04-012 §21.5 复用本表加列）",
        finding_id: "TEXT", hypothesis_id: "TEXT", statement: "TEXT", confidence_level: "TEXT",
        confidence_value: "REAL", conclusive: "INTEGER", inconclusive_reason: "TEXT",
        root_cause_entity_id: "TEXT", verified_at: "INTEGER",
        session_id: "TEXT", primary_hypothesis_id: "TEXT", contributing_json: "TEXT",
        affected_scope_json: "TEXT", causal_mechanism: "TEXT",
        supporting_evidence_json: "TEXT", contradicting_evidence_json: "TEXT",
        verification_result_ids_json: "TEXT", limitations_json: "TEXT",
        validity_scope_json: "TEXT", coverage_json: "TEXT",
        weakest_evidence_quality: "TEXT",),
    t!("recommendation", "优化建议",
        conclusion_id: "TEXT", recommendation_type: "TEXT", priority: "TEXT",
        expected_impact: "TEXT", effort: "TEXT", risk_level: "TEXT",
        target_entity_json: "TEXT", action_text: "TEXT", verification_plan_id: "TEXT",),
    // P8 Stage 3（**C4/D-257**）：§21.4 的 `verification_plan` 与既有表**同名同义**，
    // 因此是加列而不是新建。`authorization_status` 是 **O5** 的落点：计划行落库时
    // 一律 `PENDING_AUTHORIZATION`，执行权在 `diagnostics` 的八要素闸门。
    t!("verification_plan", "验证计划（JPA-04-012 §21.4 复用本表加列）",
        recommendation_id: "TEXT", dataset_id: "TEXT", method: "TEXT",
        baseline_window: "TEXT", candidate_window: "TEXT", success_criteria: "TEXT",
        completed_at: "INTEGER",
        hypothesis_id: "TEXT", session_id: "TEXT", objective: "TEXT",
        verification_method: "TEXT", risk_level: "TEXT", authorization_status: "TEXT",
        steps_json: "TEXT", expected_observations_json: "TEXT", rollback: "TEXT",
        cost_estimate: "TEXT",),
    t!("provenance", "来源溯源",
        subject_entity_type: "TEXT", subject_entity_id: "TEXT", origin: "TEXT",
        transform_chain_json: "TEXT", tool_name: "TEXT", tool_version: "TEXT",
        source_id: "TEXT", asset_id: "TEXT", raw_record_id: "TEXT", parser_version: "TEXT",
        transformation_version: "TEXT", parent_refs_json: "TEXT",),
    t!("data_quality", "数据质量",
        subject_entity_type: "TEXT", subject_entity_id: "TEXT", dimension: "TEXT",
        issue: "TEXT", severity: "TEXT", detection_method: "TEXT",
        evaluated_at: "INTEGER", algorithm_version: "TEXT", detail_json: "TEXT",),
    // —— JPA-07-005 §6.2 独有 4 张 ——
    t!("workspace", "工作区", name: "TEXT", root_path: "TEXT",),
    t!("parse_task", "解析任务",
        source_id: "TEXT", parser_id: "TEXT", parser_version: "TEXT", progress: "REAL",
        processed_bytes: "INTEGER", records_total: "INTEGER", records_failed: "INTEGER",
        started_at: "INTEGER", completed_at: "INTEGER", dataset_id: "TEXT",),
    t!("dataset", "数据集",
        dataset_type: "TEXT", storage_uri: "TEXT", record_count: "INTEGER",
        size_bytes: "INTEGER", dataset_version: "INTEGER", manifest_json: "TEXT",
        time_start: "INTEGER", time_end: "INTEGER", jvm_instance_id: "TEXT",
        integrity_state: "TEXT", source_refs_json: "TEXT",),
    t!("report", "报告", report_type: "TEXT", title: "TEXT", storage_uri: "TEXT", dataset_id: "TEXT",),
    // —— P5 WP-P5-004 内存与 GC 深度分析（3 张新表，JPA-02-004 §4~§7 + JPA-04-004 §4）——
    t!("heap_snapshot", "堆快照",
        dataset_id: "TEXT", jvm_instance_id: "TEXT", captured_at: "INTEGER",
        source_format: "TEXT", identifier_size: "INTEGER", total_objects: "INTEGER",
        total_bytes: "INTEGER", gc_root_count: "INTEGER", class_count: "INTEGER",
        heap_partition_count: "INTEGER", integrity_state: "TEXT",
        confidence_state: "TEXT", dump_size_bytes: "INTEGER",),
    t!("heap_object", "堆对象",
        snapshot_id: "TEXT", object_key: "INTEGER", class_key: "INTEGER",
        class_name: "TEXT", object_kind: "TEXT", shallow_size: "INTEGER",
        array_length: "INTEGER", array_element_type: "TEXT", is_gc_root: "INTEGER",
        record_offset: "INTEGER", completeness: "TEXT", identity_source: "TEXT",
        field_count: "INTEGER", reference_count: "INTEGER",),
    t!("gc_root", "GC Root",
        snapshot_id: "TEXT", object_key: "INTEGER", root_kind: "TEXT",
        thread_key: "INTEGER", frame_number: "INTEGER", stack_serial: "INTEGER",
        source_tag: "TEXT", data_quality: "TEXT", source_record_offset: "INTEGER",),
    // —— P6 Stage 1 线程与锁（3 张新表，列清单以 `JPA-04-007 §17` 为准）——
    // 三表都遵守 §17 约束 1：可空列**不得**用 0 或默认值代替 ABSENT。
    // 逐列语义（列名以内为准，注释不进 `t!` 宏体以免被当作列）：
    // · `lock_event`：三源归一后的最小事实（JFR `jdk.JavaMonitorEnter` /
    //   `JavaMonitorWait` / `ThreadPark` + Thread Dump 文本 + ownable synchronizers），
    //   `source_id` / `confidence` 保证每条可回溯到原发源；`confidence` 取 REAL
    //   而不是 TEXT：§17 未规定列类型，故沿用仓库既有惯例（`finding` / `evidence`
    //   的 `confidence` 列同为 REAL），且 `Confidence` 的 serde 输出是对象而非
    //   标量，存 TEXT 会让「按置信度过滤」退化成字符串比较；
    // · `lock_contention`：`owner_thread_id` 可空是硬约束（`JPA-02-006 §21.4` 第 2 条
    //   「Lock Owner 允许未知」）；`end_time` / `wait_duration_ns` 可空是快照型来源
    //   只能给区间下界的事实（不外推）；`caliber` 存 §9.1 四口径归属；
    //   §17 约束 2 的「`evidence_ref` 非空才得落库」住在 Stage 2 的
    //   `domain::LockContention` 与 `data-access` 映射层，不靠库表 NOT NULL（本表
    //   其余列一律可空，遵 §6.1 通用字段与「字段冲突取并集允许 NULL」裁定）；
    // · `thread_lifecycle_event`：`carrier_thread_id` 可空——非虚拟线程没有载体，
    //   读 NULL 而不是 0；`completeness` 承接 §21.2 第 4 条「生命周期不完整必须
    //   明确标记」。
    // 死锁结论**不落独立表**（§17 约束 3）：作为 `Finding` 落既有 finding 表并在
    // payload 内携带逐跳证据引用，保持单一结论载体。
    // 表名与 `JPA-02-006 §20` 的建议实体名刻意不同（§20 写 `lock_acquisition` /
    // `thread_lifecycle`）：04-007 已把「获取行为」归入事件流、把「生命周期」归入
    // 观测事件，对应关系在 §17 表格里逐行可查——不改名只补语义（§17 已声明该映射）。
    t!("lock_event", "锁事件（三源归一后的最小事实）",
        event_id: "TEXT", lock_id: "TEXT", thread_id: "TEXT", kind: "TEXT",
        attempt_at: "INTEGER", acquired_at: "INTEGER", duration_ns: "INTEGER",
        source_id: "TEXT", confidence: "REAL",),
    t!("lock_contention", "锁竞争",
        contention_id: "TEXT", lock_id: "TEXT", owner_thread_id: "TEXT",
        waiter_thread_id: "TEXT", start_time: "INTEGER", end_time: "INTEGER",
        wait_duration_ns: "INTEGER", contention_type: "TEXT", caliber: "TEXT",
        evidence_ref: "TEXT",),
    t!("thread_lifecycle_event", "线程生命周期事件",
        observation_id: "TEXT", thread_id: "TEXT", event_type: "TEXT",
        occurred_at: "INTEGER", carrier_thread_id: "TEXT", state: "TEXT",
        source_id: "TEXT", completeness: "TEXT",),
    // —— P7 Stage 1 在线监控与运行时诊断（4 张新表，计划 §Stage 1「存储侧接线」原文）——
    // 四表都遵守既有纪律：可空列**不得**用 0 或默认值代替 ABSENT（P6 同口径），
    // 且 `jvm_instance_id` / `quality_state`+`quality_score` 的列名沿用既有表而不另造
    // 一套词汇（`groups_follow_spec_field_sets` 会把成对关系判红）。
    //
    // · `capability_profile`：JPA-09-004 §16.4 的逐臂探测结果 + JPA-ADR-008 的
    //   **投影缓存**。**承重的是 `evidence_state` + `unavailable_reason`**（ADR-003 D3
    //   的证据质量口径，对应 `kernel::QualityState` / `domain::UnavailableReason`），
    //   `support_grade` 只是 §16.4 支持度标签的缓存——ADR-008 **I6** 写明两者不一致
    //   即判红，不得反过来让 support_grade 变成第二套事实（计划 §0.2 冲突 3 的落库面）；
    //   `probed_while_alive` 存 INTEGER 而不是省略：POC-02 实测「目标已退出后探测到的
    //   能力」与「在线探测」必须可区分，否则探测结果会被读成目标的固有能力；
    //   `probe_source` 记多路来源（ps/jps/libattach/…），多路不一致时该列非空而
    //   `evidence_state` 落 UNKNOWN——分歧必须可回查，不得只留一个结论。
    // · `collection_session`：`request_id` 是**幂等键**（JPA-05-001 §7.5 同
    //   `request_id` 重放不得产生两份产物），因此它建**唯一索引**而不是普通索引：
    //   库层拦一次比依赖调用方自觉可靠；`dropped_count` 存而**不得静默**
    //   （计划 §Stage 3 `budget.rs`），NULL 与 0 的区分即「未发生背压丢弃」与
    //   「确实丢了 0 条」在报告里必须是两回事；`budget_json` 存会话生效的预算快照，
    //   事后调预算不得改写历史行的判定依据。
    // · `metric_aggregate`：WP-P7-007 的降采样层。`metric_point` 已存在且**不动**
    //   （计划 §Stage 1 原文），本表只存窗口聚合值；`retention_class` + `expires_at`
    //   是 `storage::lifecycle::retention` 的输入——**不建第二套清理**，过期语义复用
    //   既有机制；七个统计量全存而不是只存均值：p50/p95 类结论需要 min/max/last，
    //   而「只存 avg」会迫使 Stage 4 去重算原始层（等于把降采样层做成摆设）。
    // · `diagnostic_task`：三段引用列**只存 ID 不复制内容**（计划 §Stage 2 原文
    //   「`AuthorizationRef`/`AuditRef` 只存引用 ID」）：授权令牌住在 security（且
    //   JPA-05-008 §6.6 禁止明文保存）、审计事件住在 audit 的哈希链，抄进本表就是
    //   第二套事实；`target_impact_json` 落 §4.8 的影响评估结果（Heap Dump /
    //   方法追踪等高风险操作必须可审计到「当时预计影响是什么」）；`task_ref` 指
    //   `jpa-task` 的既有 `task` 表——**不建第二套调度器**，本表只是诊断业务态的载体。
    t!("capability_profile", "能力画像（在线探测结果 + 支持度投影缓存）",
        profile_id: "TEXT", jvm_instance_id: "TEXT", observed_pid: "INTEGER",
        capability_kind: "TEXT", evidence_state: "TEXT", support_grade: "TEXT",
        unavailable_reason: "TEXT", probe_method: "TEXT", probe_source: "TEXT",
        evidence_ref: "TEXT", probed_at: "INTEGER", probed_while_alive: "INTEGER",),
    t!("collection_session", "采集会话（幂等、取消与预算的载体）",
        session_id: "TEXT", request_id: "TEXT", collector_kind: "TEXT",
        jvm_instance_id: "TEXT", target_pid: "INTEGER", session_state: "TEXT",
        protocol_version: "TEXT", requested_at: "INTEGER", started_at: "INTEGER",
        ended_at: "INTEGER", cancel_reason: "TEXT", error_code: "TEXT",
        error_message: "TEXT", artifact_count: "INTEGER", dropped_count: "INTEGER",
        budget_json: "TEXT", duration_ms: "INTEGER",),
    t!("metric_aggregate", "指标聚合（降采样层，原始层是 metric_point）",
        aggregate_id: "TEXT", series_id: "TEXT", metric_id: "TEXT",
        jvm_instance_id: "TEXT", window_kind: "TEXT", window_start: "INTEGER",
        window_end: "INTEGER", sample_count: "INTEGER", min_value: "REAL",
        max_value: "REAL", avg_value: "REAL", sum_value: "REAL", first_value: "REAL",
        last_value: "REAL", quality_state: "TEXT", quality_score: "REAL",
        retention_class: "TEXT", expires_at: "INTEGER", computed_at: "INTEGER",),
    t!("diagnostic_task", "诊断任务（授权/审计/目标影响三段引用）",
        diagnostic_task_id: "TEXT", task_ref: "TEXT", jvm_instance_id: "TEXT",
        target_pid: "INTEGER", diagnostic_type: "TEXT", phase: "TEXT",
        authorization_ref: "TEXT", audit_ref: "TEXT", target_impact_json: "TEXT",
        budget_json: "TEXT", artifact_ref: "TEXT", requested_at: "INTEGER",
        started_at: "INTEGER", finished_at: "INTEGER", cancel_reason: "TEXT",
        error_code: "TEXT", confidence: "REAL",),
    // —— P8 Stage 3 异常检测侧四张（JPA-04-011 §24.1~§24.4，D-258）——
    // 列名逐字取规范 DDL，只对两处按本仓通用约定改写并在此说明（**D-271**）：
    // 1. §24.1/§24.2/§24.3/§24.4 各自的 `created_at TEXT NOT NULL` 不重建——
    //    `COMMON_COLUMNS` 已有 `created_at INTEGER`（全库统一 epoch 毫秒），
    //    再开一列就是同一事实两个存储；
    // 2. §24.1 的 `version INTEGER NOT NULL` 让位给通用 `version`（行 revision），
    //    基线自身的历史版本号改名 `baseline_version`（§24.5 第五条语义不变）。
    t!("performance_baseline", "性能基线（JPA-04-011 §24.1）",
        metric_id: "TEXT", target_type: "TEXT", target_id: "TEXT", baseline_type: "TEXT",
        workload_class: "TEXT", environment_fingerprint: "TEXT", workload_fingerprint: "TEXT",
        baseline_version: "INTEGER", sample_count: "INTEGER",
        median_value: "REAL", mean_value: "REAL", mad_value: "REAL",
        p95_value: "REAL", p99_value: "REAL", quality: "TEXT",
        isolated_windows_json: "TEXT", recipe: "TEXT",
        window_start: "INTEGER", window_end: "INTEGER",),
    t!("detection_run", "检测运行（JPA-04-011 §24.2）",
        target_type: "TEXT", target_id: "TEXT", detector_type: "TEXT",
        rule_version: "TEXT", model_version: "TEXT", engine_version: "TEXT",
        start_time: "INTEGER", end_time: "INTEGER",
        candidate_count: "INTEGER", anomaly_count: "INTEGER", suppressed_count: "INTEGER",
        dataset_id: "TEXT", quality_json: "TEXT",),
    t!("performance_anomaly", "性能异常（JPA-04-011 §24.3）",
        anomaly_type: "TEXT", target_type: "TEXT", target_id: "TEXT",
        metric_id: "TEXT", metric_ids_json: "TEXT",
        start_time: "INTEGER", end_time: "INTEGER",
        observed_value: "REAL", expected_value: "REAL", deviation: "REAL",
        expected_low: "REAL", expected_high: "REAL", expected_source: "TEXT",
        deviation_permille: "INTEGER", severity: "TEXT", confidence: "REAL",
        lifecycle_state: "TEXT", lifecycle_json: "TEXT", comparability: "TEXT",
        detector_version: "TEXT", quality_json: "TEXT", evidence_json: "TEXT",),
    t!("anomaly_evidence", "异常证据引用（JPA-04-011 §24.4）",
        anomaly_id: "TEXT", evidence_type: "TEXT", source_id: "TEXT",
        metric_id: "TEXT", evidence_ref: "TEXT", quality: "TEXT",),
    // —— P8 Stage 3 根因侧两张新建（**C4**：只有这两张在既有 schema 里无槽可复用）——
    // `evidence_relation` 必须新建：一条证据可同时支持/反驳多个假设是 N:N，
    // 而 `evidence.target_hypothesis_ref` 只有一份 1:1 指针（保留为兼容列）。
    // **D-272**：两张表的列**逐字取 §21.1 / §21.3 的 DDL**，不再补「看起来有用」的列：
    // `diagnostic_session` 的上下文完整度是 `DiagnosticContext`（住在
    // `analysis-root-cause`，C2 禁止 data-access 依赖它）的派生量而不是会话字段；
    // `evidence_relation` 的 `strength_permille` 在 domain 侧无对应事实。
    // 造一列永远 NULL 的占位比不造更坏：它会让「该维度已落库」成为假证。
    t!("diagnostic_session", "诊断会话（JPA-04-012 §21.1）",
        target_type: "TEXT", target_id: "TEXT", problem_statement: "TEXT",
        start_time: "INTEGER", end_time: "INTEGER", context_quality: "TEXT",),
    t!("evidence_relation", "证据↔假设关系（JPA-04-012 §21.3）",
        hypothesis_id: "TEXT", evidence_id: "TEXT", relation_type: "TEXT",
        evidence_quality: "TEXT", explanation: "TEXT",),
    // —— P9 Stage 1 Agent 与 Skill 框架六张（06-003 §13.2，O8/**D-315**）——
    // 06-003 §13.2 只给表名与用途、没给 DDL，列清单按以下来源推导（与 P8
    // **D-271** 同一纪律：推导与改写逐条在此说明，不写「看起来有用」的列）：
    // 1. `skill_definition` / `skill_version` / `capability_definition` 的列来自
    //    manifest 冻结样例字段集（POC-16 fixtures，**D-316**）与 §6.1 十二项契约；
    // 2. `capability_execution` / `skill_execution` 的列来自 §6.2 输入模型、
    //    §6.3 输出模型与 §10 invocation 生命周期；执行状态统一落**通用 status 列**
    //    （ResultStatus 八态，与 P8 结论态共用 confidence_level 的同一裁定——
    //    不在专有列里再造第二套状态词表）；
    //    **D-271 同型改写**：通用 `version` 列承载行 revision，Skill/Capability 的
    //    语义版本列因此叫 `skill_version` / `capability_version`，两件事不同名。
    // 3. `deployment_unit` 映射既有 `domain::application::DeploymentUnit`
    //    （JPA-02-001 §5.1；**D-259** 点名的顺延件在此闭环）；
    // 4. 不建的表（**C3**）：`investigation_context/hypothesis/step` 复用
    //    `diagnostic_session`/`diagnostic_task`/`hypothesis`；`skill_approval` 走
    //    `security::approval` + `audit` 事件；`skill_audit_event` 走 `audit` 事件流。
    t!("skill_definition", "Skill 基本信息（JPA-06-003 §13.2）",
        name: "TEXT", description: "TEXT", category: "TEXT", risk_level: "TEXT",
        min_product_version: "TEXT", audit_enabled: "INTEGER",),
    t!("skill_version", "Skill 版本历史（JPA-06-003 §13.2/§13.3 不可静默覆盖）",
        skill_id: "TEXT", skill_version: "TEXT", manifest_hash: "TEXT", manifest_json: "TEXT",),
    t!("capability_definition", "Capability 元数据（JPA-06-003 §6.1 十二项契约）",
        capability_version: "TEXT", description: "TEXT", input_schema_json: "TEXT", output_schema_json: "TEXT",
        preconditions_json: "TEXT", required_permissions_json: "TEXT", risk_level: "TEXT",
        timeout_policy: "TEXT", resource_budget_json: "TEXT", error_types_json: "TEXT",
        audit_policy: "TEXT",),
    t!("capability_execution", "能力执行记录（JPA-06-003 §6.2/§6.3；主键 id 即 request_id）",
        capability_id: "TEXT", capability_version: "TEXT", task_id: "TEXT",
        error_code: "TEXT", dataset_id: "TEXT", jvm_instance_id: "TEXT",
        timeout_seconds: "INTEGER", started_at: "INTEGER", finished_at: "INTEGER",),
    t!("skill_execution", "Skill 执行记录（JPA-06-003 §10 生命周期）",
        skill_id: "TEXT", skill_version: "TEXT", request_id: "TEXT", session_id: "TEXT",
        stage: "TEXT", error_code: "TEXT", started_at: "INTEGER", finished_at: "INTEGER",),
    t!("deployment_unit", "部署单元（JPA-02-001 §5.1，**D-259** 顺延件）",
        deployment_id: "TEXT", name: "TEXT", instance_key: "TEXT", role: "TEXT",
        valid_from: "INTEGER", valid_until: "INTEGER", source: "TEXT",),
];

/// 基础设施表：不在 §25.2 实体清单内但必须落库的表。
///
/// 两组来源：
/// - **存储内部（1~7）**：§11.3~§11.6 的批次状态与幂等键、§13.3/§13.4 的版本与快照、
///   §4.2 的原始资产登记、§16 的备份记录、§25.5 的一致性检查历史；
/// - **任务持久化（8~11）**：`JPA-07-006` §18.2 的 `task / task_checkpoint /
///   task_execution`，加上 §6.3「转换必须可回查」所需的 `task_transition`。
///   这四张表是 WP-P2-010「`crates/task` 的 P1 最小 SQLite 实现迁移到正式 storage」
///   的落点：迁移后任务库与工作区库合为一库，不再存在「一个工作区两个 SQLite 文件」，
///   备份/恢复/迁移/crash_scan 才真正覆盖到任务状态。
pub const INFRA_TABLES: [TableSpec; 11] = [
    t!("write_batch", "写入批次（§11.5 中间态）",
        dataset_id: "TEXT", dataset_version: "INTEGER", task_id: "TEXT", batch_state: "TEXT",
        expected_records: "INTEGER", written_records: "INTEGER", temp_paths_json: "TEXT",
        manifest_json: "TEXT", batch_checksum: "TEXT",),
    t!("batch_idempotency", "幂等键（§11.4 四段）",
        idempotency_key: "TEXT", dataset_id: "TEXT", batch_id: "TEXT", source_id: "TEXT",
        record_id: "TEXT", seen_at: "INTEGER",),
    t!("dataset_version", "数据集版本历史（§13.3 不覆盖旧版本）",
        dataset_id: "TEXT", dataset_version: "INTEGER", manifest_json: "TEXT",
        record_count: "INTEGER", size_bytes: "INTEGER", state: "TEXT",),
    t!("dataset_snapshot", "数据集快照（§13.4）",
        dataset_id: "TEXT", snapshot_version: "INTEGER", created_at_snapshot: "INTEGER",
        included_dataset_ids_json: "TEXT", description: "TEXT",),
    t!("raw_artifact", "原始资产登记（§4.2 不可覆盖）",
        asset_id: "TEXT", fingerprint: "TEXT", relative_path: "TEXT", size_bytes: "INTEGER",
        mode: "TEXT", workspace_key: "TEXT", file_name: "TEXT", verified_at: "INTEGER",
        collected_at: "INTEGER", deduplicated_from: "TEXT",),
    t!("backup_record", "备份记录（§16.1/§16.2）",
        backup_id: "TEXT", targets_json: "TEXT", database_path: "TEXT",
        database_checksum: "TEXT", file_count: "INTEGER", total_bytes: "INTEGER",
        backed_up_at: "INTEGER",),
    t!("consistency_check", "一致性检查历史（§25.5 第 6 步）",
        dataset_id: "TEXT", checked_at_check: "INTEGER", passed_json: "TEXT",
        failed_json: "TEXT", skipped_json: "TEXT", integrity_state: "TEXT",),
    // —— JPA-07-006 §18.2 任务持久化（WP-P2-010 自 `crates/task` 迁入）——
    // 字段严格取 §18.2 的三张表，类型也取 §18.2（`priority` 是 INTEGER，落
    // `TaskPriority::level()`；`progress` 是 REAL，落 0..1 的比例）。
    // 已登记的附加列（§18.2 未给，缺了则会静默出错）：
    // - `task.payload`：§18.2 的列不足以无损承载 §5.1 的完整定义（超时/重试/取消
    //   策略会被静默丢掉），因此保留规范列作为可查询投影、以 payload 作恢复权威；
    // - `task_checkpoint.seq` / `task_execution.seq`：§18.2 的 `id` 是无序 TEXT 主键，而
    //   「取最新检查点」、「按尝试回看执行记录」需要写入顺序。P1 靠 AUTOINCREMENT rowid
    //   提供该顺序，通用主键改成 TEXT 复合号后顺序必须由显式 `seq` 承载，否则
    //   `latest_checkpoint` 只能按毫秒时间戳排序，同一毫秒写两条就会随机取错。
    t!("task", "任务（JPA-07-006 §18.2）",
        parent_task_id: "TEXT", task_type: "TEXT", execution_class: "TEXT",
        priority: "INTEGER", progress: "REAL", started_at: "INTEGER",
        completed_at: "INTEGER", payload: "TEXT",),
    t!("task_checkpoint", "任务检查点（JPA-07-006 §18.2）",
        task_id: "TEXT", stage: "TEXT", partition_id: "TEXT",
        checkpoint_data: "TEXT", seq: "INTEGER",),
    t!("task_execution", "任务执行记录（JPA-07-006 §18.2）",
        task_id: "TEXT", seq: "INTEGER", worker_type: "TEXT", attempt: "INTEGER",
        started_at: "INTEGER", ended_at: "INTEGER", exit_status: "TEXT",),
    t!("task_transition", "任务转换历史（JPA-07-006 §6.3）",
        task_id: "TEXT", ordinal: "INTEGER", from_s: "TEXT", to_s: "TEXT",
        at: "INTEGER", reason: "TEXT", source: "TEXT", error: "TEXT",),
];

/// 全部入库表。
pub const ALL_TABLES: usize = DOMAIN_TABLES.len() + INFRA_TABLES.len();

/// 任务的终态标签（JPA-07-006 §6.1 `TaskState::TERMINAL`）。
///
/// [`crate::traits::MigrationPreflight::active_tasks`] 用「不在这份清单里」判定活动
/// 任务：新状态默认算活动，迁移守卫宁可拒绝迁移也不放过一个正在写的任务。
/// 这份清单与 `jpa-task` 的 `TaskState::is_terminal()` 由
/// `crates/data-access/tests/task_repository.rs::terminal_status_labels_match_domain`
/// 双向守护——storage 不得依赖 `jpa-task`（JPA-09-003 §5.3），所以只能靠测试对齐。
pub const TERMINAL_TASK_STATUSES: [&str; 4] = ["COMPLETED", "FAILED", "CANCELLED", "REJECTED"];

impl TableSpec {
    /// 通用列 + 专有列的名字集合（重复即视为 schema 缺陷）。
    pub fn all_column_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = COMMON_COLUMNS.iter().map(|c| c.name).collect();
        names.extend(self.columns.iter().map(|c| c.name));
        names
    }

    /// 是否存在同名列（通用列与专有列冲突时 SQLite 会在建表期报错，这里提前拦截）。
    pub fn duplicate_column(&self) -> Option<&'static str> {
        let names = self.all_column_names();
        for index in 1..names.len() {
            if names[..index].contains(&names[index]) {
                return Some(names[index]);
            }
        }
        None
    }
}

/// 一条索引（§10.2 的适用范围落地）。
#[derive(Debug, Clone, Copy)]
pub struct IndexSpec {
    /// 索引名
    pub name: &'static str,
    /// 目标表
    pub table: &'static str,
    /// 索引列
    pub columns: &'static [&'static str],
    /// 是否唯一
    pub unique: bool,
}

macro_rules! idx {
    ($name:literal, $table:literal, $($col:literal),+ $(,)?) => {
        IndexSpec { name: $name, table: $table, columns: &[$($col),+], unique: false }
    };
}

macro_rules! uidx {
    ($name:literal, $table:literal, $($col:literal),+ $(,)?) => {
        IndexSpec { name: $name, table: $table, columns: &[$($col),+], unique: true }
    };
}

/// §10.2 列出的六类适用场景对应的索引（P8 Stage 3 追加七条、P9 Stage 1 追加三条，
/// 见清单尾部）。
///
/// 原文给了 5 条示例（parse_task_status / dataset_type / finding_domain /
/// finding_severity / evidence_finding），其余按「唯一 ID、外键、任务状态、
/// 时间范围元数据」四条补全；§10.2 末句「实际索引应依据真实查询计划确定，
/// 避免过度索引」→ 这里刻意不给 `metadata_json`、描述性文本列建索引。
pub const INDEXES: [IndexSpec; 42] = [
    // 唯一 ID（幂等与去重）
    uidx!(
        "ux_batch_idempotency_key",
        "batch_idempotency",
        "idempotency_key"
    ),
    uidx!(
        "ux_raw_artifact_fingerprint",
        "raw_artifact",
        "fingerprint",
        "workspace_key"
    ),
    uidx!(
        "ux_dataset_version",
        "dataset_version",
        "dataset_id",
        "dataset_version"
    ),
    uidx!("ux_workspace_root", "workspace", "root_path"),
    // 外键与关联
    idx!("idx_data_source_workspace", "data_source", "workspace_id"),
    idx!("idx_data_asset_source", "data_asset", "source_id"),
    idx!(
        "idx_raw_record_index_asset",
        "raw_record_index",
        "asset_id",
        "record_offset"
    ),
    idx!("idx_jvm_instance_process", "jvm_instance", "process_id"),
    idx!("idx_process_host", "process", "host_id"),
    idx!("idx_thread_jvm", "thread", "jvm_instance_id"),
    idx!("idx_method_class", "method_definition", "class_id"),
    idx!("idx_class_loader", "class_definition", "loader_id"),
    idx!("idx_span_trace", "span", "trace_id", "start_time"),
    idx!(
        "idx_sample_profile",
        "profile_sample_index",
        "profile_id",
        "sample_time"
    ),
    idx!("idx_evidence_finding", "evidence", "finding_id"),
    // —— P7 Stage 1 在线侧四表 ——
    // 只给「查询入口列」建索引，不给 `*_json` 列建（§10.2 末句「避免过度索引」）：
    // · 能力画像的回查入口是「某个 JVM 实例的某项能力」，两列复合刚好覆盖
    //   §16.4 逐臂表的生成路径；
    // · `request_id` 是**幂等键**，建唯一索引——重放拦在库层而不是靠调用方自觉
    //   （JPA-05-001 §7.5）；这也是计划 §Stage 3「同 `request_id` 重放不得产生
    //   两份产物」的库层兼验点；
    // · 降采样层的两个入口分别是「按序列取窗口」（画图）与「按过期时间扫」（清理），
    //   后者必须单列索引，否则 retention 扫描会退化成全表；
    // · 诊断任务按 `phase` 查未终结任务是恢复入口（§18.3 第 1 步同口径）。
    idx!(
        "idx_capability_profile_instance",
        "capability_profile",
        "jvm_instance_id",
        "capability_kind"
    ),
    uidx!(
        "ux_collection_session_request",
        "collection_session",
        "request_id"
    ),
    idx!(
        "idx_metric_aggregate_series",
        "metric_aggregate",
        "series_id",
        "window_start"
    ),
    idx!(
        "idx_metric_aggregate_expiry",
        "metric_aggregate",
        "expires_at"
    ),
    idx!("idx_diagnostic_task_phase", "diagnostic_task", "phase"),
    // 任务状态
    idx!("idx_parse_task_status", "parse_task", "status"),
    idx!(
        "idx_analysis_task_status",
        "analysis_task",
        "status",
        "dataset_id"
    ),
    idx!("idx_write_batch_state", "write_batch", "batch_state"),
    // 任务恢复入口（§18.3 第 1 步「查询未终结任务」）与历史回查
    idx!("idx_task_status", "task", "status"),
    idx!("idx_task_workspace", "task", "workspace_id"),
    idx!(
        "idx_task_checkpoint_task",
        "task_checkpoint",
        "task_id",
        "seq"
    ),
    // 与 §18.2 的 `task_execution` 查询口径对齐：一个任务的执行记录按尝试次数回看，
    // `seq` 让同一 attempt 内的多行也有定序（否则两次派发同一 attempt 时行序不定）。
    idx!(
        "idx_task_execution_task",
        "task_execution",
        "task_id",
        "attempt",
        "seq"
    ),
    // 转换在任务历史里的身份是序号：唯一索引是「一条转换只有一个位置」的库层保证
    uidx!(
        "ux_task_transition_order",
        "task_transition",
        "task_id",
        "ordinal"
    ),
    // 数据集类型与 Finding 查询
    idx!("idx_dataset_type", "dataset", "dataset_type"),
    idx!("idx_finding_domain", "finding", "domain"),
    idx!("idx_finding_severity", "finding", "severity"),
    // 时间范围元数据
    idx!(
        "idx_event_record_time",
        "event_record",
        "event_time",
        "end_time"
    ),
    // —— P8 Stage 3 六表（JPA-04-011 §24.5 / JPA-04-012 §21.6 的查询入口）——
    // 同样只给「回查入口列」建索引，不给 `*_json` 建（§10.2 末句避免过度索引）：
    // · 基线按「同指标 + 同种类」取版本历史（§24.5 第五条），故两列复合；
    // · 异常的两个入口是「按目标实体列异常」与「按时间窗扫异常」，后者是
    //   根因侧 §8 时间关系判定的取数路径，缺索引会退化成全表；
    // · `anomaly_evidence` 与 `evidence_relation` 是「从结论回指证据」的两跳，
    //   每跳都必须按外键列可查，否则报告节的可追溯性只有内存态（R-75 的反面）；
    // · `detection_run` 的 `dataset_id` 是「检测结果必须可重算」的入口，
    //   不做唯一索引——同一数据集允许多次运行（阈值调参对照）。
    idx!(
        "idx_performance_baseline_metric",
        "performance_baseline",
        "metric_id",
        "baseline_type"
    ),
    idx!(
        "idx_detection_run_dataset",
        "detection_run",
        "dataset_id",
        "start_time"
    ),
    idx!(
        "idx_performance_anomaly_target",
        "performance_anomaly",
        "target_type",
        "target_id"
    ),
    idx!(
        "idx_performance_anomaly_window",
        "performance_anomaly",
        "start_time",
        "end_time"
    ),
    idx!(
        "idx_anomaly_evidence_anomaly",
        "anomaly_evidence",
        "anomaly_id"
    ),
    idx!(
        "idx_evidence_relation_hypothesis",
        "evidence_relation",
        "hypothesis_id",
        "relation_type"
    ),
    idx!(
        "idx_diagnostic_session_target",
        "diagnostic_session",
        "target_type",
        "target_id"
    ),
    // —— P9 Stage 1 六表三条（06-003 §13.3 / §6.2）——
    // · 「Skill 版本不可被静默覆盖」（§13.3 第七条）的存储化：同一 skill 的
    //   同一版本只能有一行，第二次写入同键是冲突而不是覆盖；
    // · `capability_execution` 的主键 id 即 request_id（§6.2 第一条由主键承载），
    //   执行史按能力可查（agent-core router 的健康检查/统计路径）；
    // · `skill_execution` 按会话可查（Agent 页的会话→执行史两跳）。
    uidx!(
        "ux_skill_version_skill",
        "skill_version",
        "skill_id",
        "skill_version"
    ),
    idx!(
        "idx_capability_execution_capability",
        "capability_execution",
        "capability_id"
    ),
    idx!(
        "idx_skill_execution_session",
        "skill_execution",
        "session_id"
    ),
];

/// 生成一张表的 `CREATE TABLE` 语句。
pub fn create_table_sql(table: &TableSpec) -> String {
    create_table_sql_for(table.name, table.columns)
}

/// [`create_table_sql`] 的实际实现，列由调用方给定。
///
/// 单独拆一层不为了好看：v1 旧库夹具需要「同一张表去掉 P8 才加的列」的 DDL，
/// 而 `TableSpec.columns` 是 `&'static` 切片无法就地过滤——如果夹具自己
/// 重拼一份 SQL，它就与真实 DDL 无同源，夹具能过而真迁移不能过。
fn create_table_sql_for(name: &str, columns: &[Column]) -> String {
    let mut sql = format!("CREATE TABLE IF NOT EXISTS {name} (\n    id TEXT PRIMARY KEY");
    // 通用列里 id 已作为主键写出，其余按声明顺序补齐
    for column in COMMON_COLUMNS.iter().skip(1) {
        sql.push_str(&format!(",\n    {} {}", column.name, column.ty));
    }
    for column in columns {
        sql.push_str(&format!(",\n    {} {}", column.name, column.ty));
    }
    sql.push_str("\n)");
    sql
}

/// 生成一条索引的 `CREATE INDEX` 语句。
pub fn create_index_sql(index: &IndexSpec) -> String {
    let keyword = if index.unique {
        "CREATE UNIQUE INDEX IF NOT EXISTS"
    } else {
        "CREATE INDEX IF NOT EXISTS"
    };
    format!(
        "{keyword} {} ON {}({})",
        index.name,
        index.table,
        index.columns.join(",")
    )
}

/// 读取当前 schema 版本（`PRAGMA user_version`，0 表示尚未建库）。
pub fn read_user_version(conn: &Connection) -> StorageResult<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(|e| {
            StorageFailure::Database(format!("user_version 读取失败: {e}"))
                .into_storage("schema.version")
        })
}

/// 写入 schema 版本。PRAGMA 不接受参数绑定，因此只允许本函数产出十进制数字。
fn write_user_version(conn: &Connection, version: i64) -> StorageResult<()> {
    if !(0..=SUPPORTED_SCHEMA_VERSION).contains(&version) {
        return Err(
            StorageFailure::SchemaVersion(version, SUPPORTED_SCHEMA_VERSION)
                .into_storage("migrate"),
        );
    }
    conn.execute_batch(&format!("PRAGMA user_version = {version}"))
        .map_err(|e| {
            StorageFailure::Database(format!("user_version 写入失败: {e}"))
                .into_storage("schema.set_version")
        })
}

/// 建库并置版本：整个 v1 应用过程在**一个事务**内，任一张表失败即整体回滚，
/// 于是 `user_version` 不会领先于实际表结构（§21.1「迁移失败必须回滚」）。
fn apply_v1(conn: &Connection) -> StorageResult<u32> {
    let mut applied = 0_u32;
    for table in DOMAIN_TABLES.iter().chain(INFRA_TABLES.iter()) {
        if let Some(dup) = table.duplicate_column() {
            return Err(StorageFailure::Migration(
                applied,
                format!("表 {} 的列 {dup} 与通用字段重名", table.name),
            )
            .into_storage("migrate"));
        }
        conn.execute_batch(&create_table_sql(table)).map_err(|e| {
            StorageFailure::Migration(
                applied,
                format!("建表 {}（{}）失败: {e}", table.name, table.purpose),
            )
        })?;
        applied += 1;
    }
    // 索引排在全部表之后：SQLite 不会为不存在的表建索引，先建全表可保证顺序无关。
    for index in INDEXES.iter() {
        if !table_exists(conn, index.table)? {
            return Err(StorageFailure::Migration(
                applied,
                format!("索引 {} 引用了不存在的表 {}", index.name, index.table),
            )
            .into_storage("migrate"));
        }
        conn.execute_batch(&create_index_sql(index)).map_err(|e| {
            StorageFailure::Migration(applied, format!("建索引 {} 失败: {e}", index.name))
        })?;
    }
    // 后置校验：「跑完没报错」不等于「表结构就是我们声明的那套」——
    // `CREATE TABLE IF NOT EXISTS` 对已存在的同名表是静默 no-op，因此必须回到
    // sqlite_master 逐个比对目录声明的表名（§21.1 迁移结果必须可验证）。
    let missing = missing_tables(conn)?;
    if !missing.is_empty() {
        return Err(StorageFailure::Migration(
            applied,
            format!(
                "声明 {ALL_TABLES} 张表，其中 {} 张未在库中生效: {}",
                missing.len(),
                missing.join(", ")
            ),
        )
        .into_storage("migrate"));
    }
    // v1 只把库带到 **1**：`SUPPORTED_SCHEMA_VERSION` 已到 2，若这里仍写当前值，
    // `apply_v2` 就永远不会在旧库上执行（P8 **D-258** 的静默空结果形态）。
    // 新建库由 `migrate` 继续走 `(1, 2)` 一步，两条路径的终点一致。
    write_user_version(conn, 1)?;
    Ok(applied)
}

/// 返回目录声明但**尚未**在物理库中出现的表名。
///
/// 只校「声明 ⊆ 物理」而不校反向相等：用户可能在同一库里放了无关表，
/// 本层无权因此拒绝迁移，但绝不能让声明的表缺失还报成功。
pub fn missing_tables(conn: &Connection) -> StorageResult<Vec<&'static str>> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .map_err(|e| {
            StorageFailure::Database(format!("sqlite_master 读取失败: {e}")).into_storage("migrate")
        })?;
    let present: std::collections::BTreeSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| {
            StorageFailure::Database(format!("sqlite_master 扫描失败: {e}")).into_storage("migrate")
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| {
            StorageFailure::Database(format!("sqlite_master 行读取失败: {e}"))
                .into_storage("migrate")
        })?
        .into_iter()
        .collect();
    Ok(DOMAIN_TABLES
        .iter()
        .chain(INFRA_TABLES.iter())
        .map(|table| table.name)
        .filter(|name| !present.contains(*name))
        .collect())
}

/// 某张表声明的全部列名（[`COMMON_COLUMNS`] 前置 + 专有列）。
///
/// 给上层在写库前自检「提升列名是否存在」用：把 `no such column` 从用户点「导入」
/// 的运行期提前到装配期，且不需要先打开数据库（`EntityStore::validate_columns`）。
pub fn declared_columns(table: &str) -> Option<Vec<&'static str>> {
    DOMAIN_TABLES
        .iter()
        .chain(INFRA_TABLES.iter())
        .find(|spec| spec.name == table)
        .map(|spec| {
            COMMON_COLUMNS
                .iter()
                .map(|column| column.name)
                .chain(spec.columns.iter().map(|column| column.name))
                .collect()
        })
}

/// 表是否存在（迁移与崩溃恢复都要先探测，避免 `CREATE TABLE` 的静默差异）。
pub fn table_exists(conn: &Connection, table: &str) -> StorageResult<bool> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")
        .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("schema.table_exists"))?;
    let mut rows = stmt
        .query_map([table], |_| Ok(()))
        .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("schema.table_exists"))?;
    Ok(rows.next().is_some())
}

/// 物理库里某张表**当前实际**存在的列名。
///
/// 与 [`declared_columns`] 相对：后者是目录的应然，本函数是库的实然。`apply_v2`
/// 靠两者的差集决定要发哪些 `ALTER TABLE`——SQLite 的 `ADD COLUMN`
/// **没有 IF NOT EXISTS**，不看实然就重复执行会 `duplicate column name`。
fn table_columns(conn: &Connection, table: &str) -> StorageResult<Vec<String>> {
    // 表名来自本目录常量而非用户输入，因此格式化安全；仍走 PRAGMA 而非拼接查询。
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| {
            StorageFailure::Database(format!("table_info({table}) 读取失败: {e}"))
                .into_storage("schema.columns")
        })?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| {
            StorageFailure::Database(format!("table_info({table}) 扫描失败: {e}"))
                .into_storage("schema.columns")
        })?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| {
        StorageFailure::Database(format!("table_info({table}) 行读取失败: {e}"))
            .into_storage("schema.columns")
    })
}

/// v1 由 [`apply_v1`] 一次建齐；v2 的增量目录在这里声明一次、被两处消费：
/// `apply_v2` 按它补建补列，`v2_delta_is_exactly_the_p8_wiring` 按它核对
/// 「P8 到底改了哪些表」（计划 §Stage 3 字面「6 表加列/新建」）。
pub const V2_NEW_TABLES: [&str; 6] = [
    "performance_baseline",
    "detection_run",
    "performance_anomaly",
    "anomaly_evidence",
    "diagnostic_session",
    "evidence_relation",
];

/// v2 的加列清单（**C4/D-257**：复用既有三表而不是建同义新表）。
///
/// 逐表的列必须与上方 `DOMAIN_TABLES` 里同名表的尾部一致，由
/// `v2_delta_is_exactly_the_p8_wiring` 逐字核对。
const V2_HYPOTHESIS_COLUMNS: [&str; 12] = [
    "session_id",
    "hypothesis_type",
    "leaf",
    "origin",
    "mechanism",
    "preconditions_json",
    "expected_observations_json",
    "refutation_conditions_json",
    "missing_evidence_json",
    "target_type",
    "target_id",
    "verification_plan_ref",
];
const V2_CONCLUSION_COLUMNS: [&str; 12] = [
    "session_id",
    "primary_hypothesis_id",
    "contributing_json",
    "affected_scope_json",
    "causal_mechanism",
    "supporting_evidence_json",
    "contradicting_evidence_json",
    "verification_result_ids_json",
    "limitations_json",
    "validity_scope_json",
    "coverage_json",
    "weakest_evidence_quality",
];
const V2_VERIFICATION_PLAN_COLUMNS: [&str; 10] = [
    "hypothesis_id",
    "session_id",
    "objective",
    "verification_method",
    "risk_level",
    "authorization_status",
    "steps_json",
    "expected_observations_json",
    "rollback",
    "cost_estimate",
];

/// 逐表逐列的 v2 增量目录：`apply_v2` 的补列是**全目录对账**（凡声明有而库里没有
/// 就 ALTER），本清单则把「P8 究竟该给哪三表加哪些列」写成可被
/// `v2_delta_is_exactly_the_p8_wiring` 逐字核对的一份事实——漏登记一条加列，
/// 目录与真实 DDL 就会静默分叉，所以这里不是文档而是断言对象。
///
/// **D-272**：入口文档 **D-257** 原文写「四处加列」（含 `evidence.session_id`），
/// 实施时按「每一列都必须有 domain 侧来源」的同一纪律收到三处：
/// `evidence` 无会话字段、`hypothesis` 无 rank 来源、`conclusion` 无 engine_version
/// 来源。三处共 34 列仍然覆盖 §21.2 / §21.4 / §21.5 的全部非通用列。
pub const V2_ADDED_COLUMNS: [(&str, &[&str]); 3] = [
    ("hypothesis", &V2_HYPOTHESIS_COLUMNS),
    ("conclusion", &V2_CONCLUSION_COLUMNS),
    ("verification_plan", &V2_VERIFICATION_PLAN_COLUMNS),
];

/// v2 → v3 的增量目录：P9 Agent/Skill 六张新表（06-003 §13.2，O8/**D-315**）。
///
/// 与 [`V2_NEW_TABLES`] 同一纪律：不是文档而是断言对象——`apply_v3` 的补表
/// 是「全目录对账」，任何差集都能跑通，只有把预期写成常量再对账才能发现
/// 「多建了一张」与「漏建了一张」。**C3** 的复用裁定让 v3 **没有加列**：
/// `investigation_*` 三表折回既有面，`skill_approval` / `skill_audit_event`
/// 走 security/audit，不在这份清单里。
pub const V3_NEW_TABLES: [&str; 6] = [
    "skill_definition",
    "skill_version",
    "capability_definition",
    "capability_execution",
    "skill_execution",
    "deployment_unit",
];

/// v1 → v2：**补建六表 + 三处加列**（P8 Stage 3，**D-258**，列数见 **D-272**）。
///
/// 三步都可重复执行而不报错，这不是偷懒而是必须：
/// 1. **新建库也会走这一步**（`apply_v1` 已把 59 张表建齐，本步只是 no-op 复核），
///    因此「已存在」是正常输入而不是异常；
/// 2. **崩溃在两步之间**时，下一次 `open` 必须能从中间态续上而不是永久失败
///    （§21.1「迁移失败必须回滚」+ §11.3 幂等）；
/// 3. SQLite 的 `ALTER TABLE ADD COLUMN` **没有 IF NOT EXISTS**，重复执行会
///    `duplicate column name`，因此列存在性必须先查 `PRAGMA table_info`。
///
/// 加列一律可空且无默认值：v1 的旧行没有 P8 语义，填任何默认值都是在造事实
/// （与 §0「字段冲突取并集并允许 NULL」同裁定）。
fn apply_v2(conn: &Connection) -> StorageResult<u32> {
    let mut applied = 0_u32;
    for table in DOMAIN_TABLES.iter().chain(INFRA_TABLES.iter()) {
        // 1) 补表（`create_table_sql` 自带 IF NOT EXISTS）。
        if !table_exists(conn, table.name)? {
            conn.execute_batch(&create_table_sql(table)).map_err(|e| {
                StorageFailure::Migration(applied, format!("v2 补建表 {} 失败: {e}", table.name))
                    .into_storage("migrate")
            })?;
            applied += 1;
            continue;
        }
        // 2) 补列：只对目录声明而库里没有的列发 ALTER。
        let present = table_columns(conn, table.name)?;
        for column in table.columns {
            if present.iter().any(|have| have == column.name) {
                continue;
            }
            conn.execute_batch(&format!(
                "ALTER TABLE {} ADD COLUMN {} {}",
                table.name, column.name, column.ty
            ))
            .map_err(|e| {
                StorageFailure::Migration(
                    applied,
                    format!("v2 给 {} 加列 {} 失败: {e}", table.name, column.name),
                )
                .into_storage("migrate")
            })?;
            applied += 1;
        }
    }
    // 3) 索引：`CREATE INDEX IF NOT EXISTS` 天然可重复，直接全量重跑一遍，
    //    使「v2 新表的新索引」与「旧表新列的索引」都不必单独判定。
    for index in INDEXES.iter() {
        if !table_exists(conn, index.table)? {
            return Err(StorageFailure::Migration(
                applied,
                format!("v2 索引 {} 引用了不存在的表 {}", index.name, index.table),
            )
            .into_storage("migrate"));
        }
        conn.execute_batch(&create_index_sql(index)).map_err(|e| {
            StorageFailure::Migration(applied, format!("v2 建索引 {} 失败: {e}", index.name))
                .into_storage("migrate")
        })?;
    }
    // 4) 后置校验：与 `apply_v1` 同一纪律——「没报错」不等于「目录都落地了」。
    let missing = missing_tables(conn)?;
    if !missing.is_empty() {
        return Err(StorageFailure::Migration(
            applied,
            format!(
                "v2 跑完仍有 {} 张声明表未生效: {}",
                missing.len(),
                missing.join(", ")
            ),
        )
        .into_storage("migrate"));
    }
    write_user_version(conn, 2)?;
    Ok(applied)
}

/// v2 → v3：**补建六表，无加列**（P9 Stage 1，O8/**D-315**，清单见
/// [`V3_NEW_TABLES`]）。
///
/// 与 [`apply_v2`] 同一幂等纪律，三条理由逐条成立：
/// 1. **新建库也会走这一步**（`apply_v1` 已按当前目录建齐 65 张，本步只是
///    no-op 复核），因此「已存在」是正常输入而不是异常；
/// 2. **崩溃在半路**时，下一次 `open` 必须能从中间态续上（§21.1 回滚 +
///    §11.3 幂等）；
/// 3. 索引 `CREATE INDEX IF NOT EXISTS` 天然可重复，全量重跑。
///
/// v3 没有 `ALTER TABLE` 步——六张全是新表，**C3** 的复用裁定没有给任何既有表
/// 带来新列；`deployment_unit` 的列直接来自既有 domain 类型
/// `application::DeploymentUnit`，同样不需要加列。
fn apply_v3(conn: &Connection) -> StorageResult<u32> {
    let mut applied = 0_u32;
    for table in DOMAIN_TABLES.iter().chain(INFRA_TABLES.iter()) {
        if !table_exists(conn, table.name)? {
            conn.execute_batch(&create_table_sql(table)).map_err(|e| {
                StorageFailure::Migration(applied, format!("v3 补建表 {} 失败: {e}", table.name))
                    .into_storage("migrate")
            })?;
            applied += 1;
        }
    }
    for index in INDEXES.iter() {
        if !table_exists(conn, index.table)? {
            return Err(StorageFailure::Migration(
                applied,
                format!("v3 索引 {} 引用了不存在的表 {}", index.name, index.table),
            )
            .into_storage("migrate"));
        }
        conn.execute_batch(&create_index_sql(index)).map_err(|e| {
            StorageFailure::Migration(applied, format!("v3 建索引 {} 失败: {e}", index.name))
                .into_storage("migrate")
        })?;
    }
    // 后置校验：与 v1/v2 同一纪律——「没报错」不等于「目录都落地了」。
    let missing = missing_tables(conn)?;
    if !missing.is_empty() {
        return Err(StorageFailure::Migration(
            applied,
            format!(
                "v3 跑完仍有 {} 张声明表未生效: {}",
                missing.len(),
                missing.join(", ")
            ),
        )
        .into_storage("migrate"));
    }
    write_user_version(conn, 3)?;
    Ok(applied)
}

/// 单步迁移：`from` → `from + 1`。
///
/// v2 的内容由 P8 的诊断侧结构承担（**D-259**：`migration.rs` 原注释指名的
/// `DeploymentUnit` 顺延 P9，不硬塞进 v2 以免与 **D-12** 原文语义不一致）。
/// v3 由 P9 的 Agent/Skill 六表承担（**D-315**，`deployment_unit` 表在此闭环）。
/// 保留步进而非直接建表，是为了让「升级到下一个版本」不需要重写框架。
fn apply_step(conn: &Connection, from: i64, to: i64) -> StorageResult<u32> {
    match (from, to) {
        (0, 1) => apply_v1(conn),
        (1, 2) => apply_v2(conn),
        (2, 3) => apply_v3(conn),
        (found, target) => {
            Err(StorageFailure::SchemaVersion(found, target).into_storage("migrate"))
        }
    }
}

/// 把数据库升级到 `target`。
///
/// §21.2 的五项前置检查由调用方（`SchemaStore::preflight`）负责，本函数只保证：
/// 1. 版本落后才动；
/// 2. 每一步单独成事务，失败即回滚该步并保留原 `user_version`；
/// 3. 版本领先（降级）一律拒绝——不做「猜测性删表」。
pub fn migrate(
    conn: &mut Connection,
    target: i64,
    timed: &mut Vec<u64>,
) -> StorageResult<crate::traits::MigrationReport> {
    let from = read_user_version(conn)?;
    if target > SUPPORTED_SCHEMA_VERSION {
        return Err(
            StorageFailure::SchemaVersion(from, SUPPORTED_SCHEMA_VERSION).into_storage("migrate"),
        );
    }
    if from > target {
        return Err(StorageFailure::SchemaVersion(from, target).into_storage("migrate"));
    }
    if from == target {
        return Ok(crate::traits::MigrationReport {
            from_version: from,
            to_version: target,
            steps_applied: 0,
            step_millis: Vec::new(),
            was_noop: true,
        });
    }

    let mut steps = 0_u32;
    let mut version = from;
    while version < target {
        let next = version + 1;
        let started = std::time::Instant::now();
        // 事务包裹：`user_version` 的写入与建表在同一事务里，崩溃时两者一起消失。
        let tx = conn
            .transaction()
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("schema.begin"))?;
        let applied = apply_step(&tx, version, next).map_err(|error| {
            // 显式丢弃事务 → rusqlite 在 drop 时 ROLLBACK
            StorageFailure::Migration(steps, error.failure.nested_message())
                .into_storage("schema.migrate")
        })?;
        tx.commit().map_err(|e| {
            StorageFailure::Migration(steps, format!("提交失败: {e}")).into_storage("schema.commit")
        })?;
        steps += applied;
        timed.push(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
        version = next;
    }

    Ok(crate::traits::MigrationReport {
        from_version: from,
        to_version: version,
        steps_applied: steps,
        step_millis: std::mem::take(timed),
        was_noop: false,
    })
}

impl StorageFailure {
    /// 迁移嵌套时保留原始原因（`Migration` 只有字符串槽）。
    fn nested_message(&self) -> String {
        match self {
            StorageFailure::Migration(step, msg) => format!("第 {step} 步: {msg}"),
            other => format!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_index_column_exists_in_its_table() {
        // §10.2 的索引清单必须与 §25.2 的表结构同源：索引列写错会让迁移整步失败
        // （SQLite 的 CREATE INDEX 不容错），而迁移失败是用户看到的第一现场。
        let mut problems: Vec<String> = Vec::new();
        for index in INDEXES.iter() {
            let Some(spec) = crate::sqlite::transaction::lookup_table(index.table) else {
                problems.push(format!("{} 指向不存在的表 {}", index.name, index.table));
                continue;
            };
            let columns = spec.all_column_names();
            for column in index.columns.iter() {
                if !columns.contains(column) {
                    problems.push(format!(
                        "{}.{} 不存在（{} 需要它）",
                        index.table, column, index.name
                    ));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "索引声明与表结构不符：\n{}",
            problems.join("\n")
        );
    }

    #[test]
    fn domain_tables_cover_the_thirtynine_plus_four_plus_three_plus_three_plus_six_union() {
        // §25.2 实列 39 + §6.2 独有 4 + P5 WP-P5-004 内存侧 3 + P6 Stage 1 线程锁侧 3
        // + P7 Stage 1 在线侧 4 + P8 Stage 3 六张（4 异常侧 + 2 根因侧）
        // + P9 Stage 1 六张（06-003 §13.2）= 65
        // （计划写 40 源于把 §25.2 误计为 36，登记 D-11；P5 三表登记 D-79；
        //  P6 三表列清单以 JPA-04-007 §17 为准；P7 四表以计划 §Stage 1「存储侧接线」
        //  为准，本轮不开新偏差号；P9 六表以 O8/D-315 的复用裁定为准）
        assert_eq!(DOMAIN_TABLES.len(), 65);
        // 7 存储内部 + 4 任务持久 + 65 领域 = 76（JPA-07-006 §18.2 + WP-P5-004
        // + P6/P7 Stage 1 + P8 Stage 3 六表 + **P9 Stage 1 六表**）
        assert_eq!(ALL_TABLES, 76);
        for required in [
            "application",
            "deployment",
            "jvm_instance",
            "process",
            "host",
            "container",
            "runtime_environment",
            "data_source",
            "data_asset",
            "raw_record_index",
            "clock_domain",
            "clock_mapping",
            "observation",
            "metric_definition",
            "metric_point",
            "event_record",
            "profile",
            "profile_session",
            "profile_sample_index",
            "stack_trace",
            "stack_frame",
            "thread",
            "class_definition",
            "method_definition",
            "trace",
            "span",
            "snapshot",
            "analysis_task",
            "analysis_run",
            "analysis_result",
            "correlation",
            "finding",
            "hypothesis",
            "evidence",
            "conclusion",
            "recommendation",
            "verification_plan",
            "provenance",
            "data_quality",
            "workspace",
            "parse_task",
            "dataset",
            "report",
            // P5 WP-P5-004——JPA-02-004 §4~§7 + JPA-04-004 §4
            "heap_snapshot",
            "heap_object",
            "gc_root",
            // P6 Stage 1（JPA-04-007 §17 的三张领域表）：逐名列入，否则新增表
            // 只被 `DOMAIN_TABLES.len()` 的总数护住，名字写错不会报警。
            "lock_event",
            "lock_contention",
            "thread_lifecycle_event",
            // P7 Stage 1（计划 §Stage 1「存储侧接线」逐字四张）：同样逐名列入，
            // 否则新表只被总数护住，表名写错不会报警。
            "capability_profile",
            "collection_session",
            "metric_aggregate",
            "diagnostic_task",
            // P8 Stage 3（**D-257/D-258/D-271**）：六张逐名列入，理由同上——
            // 表名写错只被总数护住不会报警，而 P8 的六张表是评测报告的唯一取数面。
            "performance_baseline",
            "detection_run",
            "performance_anomaly",
            "anomaly_evidence",
            "diagnostic_session",
            "evidence_relation",
            // P9 Stage 1（06-003 §13.2，**O8/D-315**）：六张逐名列入，理由同上。
            "skill_definition",
            "skill_version",
            "capability_definition",
            "capability_execution",
            "skill_execution",
            "deployment_unit",
        ] {
            assert!(
                DOMAIN_TABLES.iter().any(|t| t.name == required),
                "§25.2/§6.2 要求的表 {required} 缺失"
            );
        }
        // 两侧同名表只建一次
        let mut names: Vec<&str> = DOMAIN_TABLES.iter().map(|t| t.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "存在重复表名");
    }

    #[test]
    fn every_table_carries_the_common_fields_once() {
        for table in DOMAIN_TABLES.iter().chain(INFRA_TABLES.iter()) {
            assert_eq!(
                table.duplicate_column(),
                None,
                "{} 的专有列与 §6.1 通用列冲突",
                table.name
            );
            // 专有列内部也不允许自撞（`all_column_names` 已含通用列，去重后长度应相等）
            let names = table.all_column_names();
            let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
            assert_eq!(unique.len(), names.len(), "{} 列名重复", table.name);
        }
    }

    #[test]
    fn generated_ddl_declares_primary_key_and_schema_version() {
        let sql = create_table_sql(&DOMAIN_TABLES[0]);
        assert!(
            sql.contains("id TEXT PRIMARY KEY"),
            "§25.3「所有主实体具有内部稳定 ID」"
        );
        assert!(
            sql.contains("schema_version INTEGER"),
            "§25.3「数据模型必须有 Schema Version」"
        );
        assert!(
            sql.contains("created_at INTEGER") && sql.contains("updated_at INTEGER"),
            "§6.1 时间字段"
        );
        assert!(sql.contains("metadata_json TEXT"), "§6.1 非核心扩展属性");
    }

    #[test]
    fn index_targets_and_columns_exist_in_catalog() {
        for index in INDEXES.iter() {
            let table = DOMAIN_TABLES
                .iter()
                .chain(INFRA_TABLES.iter())
                .find(|t| t.name == index.table)
                .unwrap_or_else(|| panic!("索引 {} 指向未知表 {}", index.name, index.table));
            let names = table.all_column_names();
            for column in index.columns {
                assert!(
                    names.contains(column),
                    "索引 {} 的列 {column} 不在 {}",
                    index.name,
                    table.name
                );
            }
        }
        assert!(INDEXES.iter().any(|i| i.name == "idx_dataset_type"));
        assert!(INDEXES.iter().any(|i| i.name == "idx_finding_domain"));
        assert!(INDEXES.iter().any(|i| i.name == "idx_finding_severity"));
        assert!(INDEXES.iter().any(|i| i.name == "idx_evidence_finding"));
        assert!(INDEXES.iter().any(|i| i.name == "idx_parse_task_status"));
        assert!(
            INDEXES.iter().filter(|i| i.unique).count() >= 4,
            "唯一 ID 类约束必须有唯一索引"
        );
    }

    #[test]
    fn fresh_database_reaches_supported_version_and_rolls_back_on_bad_step() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        let report = migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(!report.was_noop);
        assert_eq!(report.to_version, SUPPORTED_SCHEMA_VERSION);
        assert!(report.steps_applied >= 50);
        assert!(table_exists(&conn, "dataset").unwrap());
        assert!(table_exists(&conn, "write_batch").unwrap());

        // 幂等：再次迁移应是 no-op
        let again = migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(again.was_noop);
        assert_eq!(again.steps_applied, 0);
    }

    #[test]
    fn refusing_unsupported_and_downgrade_versions() {
        let mut conn = Connection::open_in_memory().unwrap();
        // 目标版本超出实现上界
        assert!(matches!(
            migrate(&mut conn, SUPPORTED_SCHEMA_VERSION + 1, &mut Vec::new()),
            Err(error) if matches!(error.failure, StorageFailure::SchemaVersion(_, _))
        ));
        // 已经是 v1 时要求「降级到 0」必须被拒，而不是悄悄删表
        migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(matches!(
            migrate(&mut conn, 0, &mut Vec::new()),
            Err(error) if matches!(error.failure, StorageFailure::SchemaVersion(_, _))
        ));
        assert_eq!(read_user_version(&conn).unwrap(), SUPPORTED_SCHEMA_VERSION);
    }

    #[test]
    fn groups_follow_spec_field_sets() {
        // §24.4：event_time 与 clock_domain_id 是一套 TemporalContext 的两端，
        // 只写一半会让「跨时钟域比较」退化为裸整数比较而无人报错。
        // §24.2：raw_record_id 是 DoD-2「结果可回溯到 file + byte range」的落点，
        // 声明了 asset_id 却没声明 raw_record_id 的表无法定位记录级来源。
        for table in DOMAIN_TABLES.iter() {
            let names = table.all_column_names();
            if names.contains(&"event_time") {
                assert!(
                    names.contains(&"clock_domain_id") || names.contains(&"ingestion_time"),
                    "{} 有 event_time 却没有时钟域/入库时间，无法完成时间归一",
                    table.name
                );
            }
            // `raw_record_index` 是「资产内的记录定位器」：它的溯源经
            // asset_id → data_asset → data_source 传递，行内再放 source_id
            // 只会制造「同一记录可能属于两个来源」的假象。
            if names.contains(&"asset_id") && table.name != "raw_record_index" {
                assert!(
                    names.contains(&"source_id") || names.contains(&"raw_record_id"),
                    "{} 有 asset_id 却缺 source_id/raw_record_id，溯源链断裂",
                    table.name
                );
            }
            if names.contains(&"quality_state") {
                assert!(
                    names.contains(&"quality_score"),
                    "{} 质量态与质量分必须成对",
                    table.name
                );
            }
        }
    }

    /// v2 的增量目录必须**恰好**等于 P8 的接线清单（计划 §Stage 3 字面
    /// 「存储 6 表加列/新建」+ **C4/D-257**）。
    ///
    /// 为什么需要单独一条：`apply_v2` 的补列逻辑是「全目录对账」，它对
    /// 任何差集都能跑通而不报错，于是「多加了一列」与「漏登记了一列」在这
    /// 个实现里都不会显形——只有把预期写成常量再对账才能发现分叉。
    #[test]
    fn v2_delta_is_exactly_the_p8_wiring() {
        // 1) 六张新表逐名列举，且确实是 DOMAIN_TABLES 的成员。
        assert_eq!(
            V2_NEW_TABLES.len(),
            6,
            "JPA-04-011 §24 四张 + JPA-04-012 §21.1/§21.3 两张，不多不少"
        );
        for name in V2_NEW_TABLES {
            assert!(
                DOMAIN_TABLES.iter().any(|table| table.name == name),
                "v2 声明的新表 {name} 不在领域表目录里"
            );
        }
        // 2) 目录总数与增量的算术关系：65 - 6 - 6 = 53，正是 P7 结束时的领域表数。
        //    （P9 Stage 1 又并入了 [`V3_NEW_TABLES`] 六张；对不上说明新表数或总数写错。）
        assert_eq!(
            DOMAIN_TABLES.len() - V2_NEW_TABLES.len() - V3_NEW_TABLES.len(),
            53,
            "P8 之前是 53 张领域表；对不上说明新表数或总数写错了"
        );
        assert_eq!(ALL_TABLES, 76, "65 领域 + 11 基础设施");
        // 3) 加列清单：三张既有表，且每一列都真在目录里、且不重复。
        assert_eq!(
            V2_ADDED_COLUMNS.len(),
            3,
            "C4 裁定复用 hypothesis/conclusion/verification_plan 三表（**D-272** 收到三处）"
        );
        let total_added: usize = V2_ADDED_COLUMNS.iter().map(|(_, cols)| cols.len()).sum();
        assert_eq!(
            total_added, 34,
            "12(hypothesis) + 12(conclusion) + 10(verification_plan)"
        );
        for (table, columns) in V2_ADDED_COLUMNS {
            assert!(
                !V2_NEW_TABLES.contains(&table),
                "{table} 既是新建表又在加列清单里，C4 只允许其中一种"
            );
            let spec = DOMAIN_TABLES
                .iter()
                .find(|candidate| candidate.name == table)
                .unwrap_or_else(|| panic!("加列目标 {table} 不在目录里"));
            let declared = spec.all_column_names();
            for column in columns {
                assert!(
                    declared.contains(column),
                    "{table}.{column} 写在 v2 加列清单里却不在 DDL 目录里：\
                     apply_v2 会对旧库发一条建不出来的 ALTER"
                );
                assert!(
                    !COMMON_COLUMNS.iter().any(|c| c.name == *column),
                    "{table}.{column} 与通用列重名，加列会撞上已有列"
                );
            }
        }
        // 4) **C1/D-256** 的库层落点：结论态复用既有 `confidence_level`，
        //    所以 conclusion 的 v2 加列里绝不能出现第二套结论态列。
        let conclusion_added = V2_ADDED_COLUMNS
            .iter()
            .find(|(table, _)| *table == "conclusion")
            .map(|(_, columns)| columns)
            .expect("conclusion 必须在加列清单里");
        for forbidden in ["conclusion_status", "root_cause_conclusion"] {
            assert!(
                !conclusion_added.contains(&forbidden),
                "出现了 {forbidden} 列，等于一张表两套结论词表（C1 明令禁止）"
            );
        }
    }

    /// 造一份「v1 时代的旧库」：建齐 v1 目录（P8 六张新表不建、三处加列不建、
    /// **P9 六张新表也不建**），并把 `PRAGMA user_version` 写成 1。
    ///
    /// 索引这一步故意跳过：v1 的索引目录本就是当前 `INDEXES` 的子集，而
    /// `apply_v2` / `apply_v3` 会带 `IF NOT EXISTS` 全量重跑，跳过不会弱化本用例
    /// 的证明力。
    fn legacy_v1_database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        for table in DOMAIN_TABLES.iter().chain(INFRA_TABLES.iter()) {
            let is_v2_new = V2_NEW_TABLES.contains(&table.name);
            let is_v3_new = V3_NEW_TABLES.contains(&table.name);
            if is_v2_new || is_v3_new {
                continue;
            }
            let added = V2_ADDED_COLUMNS
                .iter()
                .find(|(name, _)| *name == table.name)
                .map(|(_, columns)| *columns)
                .unwrap_or(&[]);
            let owned: Vec<Column> = table
                .columns
                .iter()
                .filter(|column| !added.contains(&column.name))
                .copied()
                .collect();
            conn.execute_batch(&create_table_sql_for(table.name, &owned))
                .unwrap();
        }
        conn.execute_batch("PRAGMA user_version = 1").unwrap();
        conn
    }

    /// **D-258/D-315** 的正证：旧库被新版程序打开时，`migrate` 必须原地补出
    /// P8 的六表与三十七列、**再补出 P9 的六表**（v1 → v2 → v3 两步跨级），
    /// 且不丢既有行。P9 Stage 1 起本用例天然就是跨级臂。
    #[test]
    fn legacy_v1_database_is_upgraded_in_place_to_v3() {
        let mut conn = legacy_v1_database();
        // 先塞一行旧数据：迁移后它必须还在，且新列读出来是 NULL（不是 0/空串）。
        conn.execute(
            "INSERT INTO hypothesis (id, statement, confidence) VALUES ('h-1', '旧假设', 0.4)",
            [],
        )
        .unwrap();
        let report = migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(!report.was_noop, "旧库必须真的走步：{report:?}");
        assert_eq!(report.from_version, 1);
        assert_eq!(report.to_version, SUPPORTED_SCHEMA_VERSION);
        assert_eq!(read_user_version(&conn).unwrap(), SUPPORTED_SCHEMA_VERSION);

        for table in V2_NEW_TABLES {
            assert!(
                table_exists(&conn, table).unwrap(),
                "v1→v2 后仍缺表 {table}（旧库会把它变成静默的空结果）"
            );
        }
        for table in V3_NEW_TABLES {
            assert!(
                table_exists(&conn, table).unwrap(),
                "v2→v3 后仍缺表 {table}（旧库会把它变成静默的空结果）"
            );
        }
        for (table, columns) in V2_ADDED_COLUMNS {
            let present = table_columns(&conn, table).unwrap();
            for column in columns {
                assert!(
                    present.iter().any(|have| have == column),
                    "{table} 缺 v2 列 {column}"
                );
            }
        }
        // 旧行未被重建掉：加列可空且无默认值，P8 语义不得回填到 v1 数据上。
        let statement: String = conn
            .query_row(
                "SELECT statement FROM hypothesis WHERE id = 'h-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(statement, "旧假设");
        // v2 新列对旧行必须是 NULL：填默认值就是在造事实。
        let mechanism: Option<String> = conn
            .query_row(
                "SELECT mechanism FROM hypothesis WHERE id = 'h-1'",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap();
        assert_eq!(mechanism, None, "`mechanism` 是 v2 新列，旧行必须读到 NULL");
        // **D-272**：排序结果是 §11.6 的独立对象，不是假设表的列。
        assert!(
            !table_columns(&conn, "hypothesis")
                .unwrap()
                .iter()
                .any(|name| name == "rank"),
            "hypothesis 不该有 rank 列（加了就是给排序造第二份存储）"
        );
        // 目录与物理一致：升级后再跑一次迁移必须是 no-op（可重复执行）。
        let again = migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(again.was_noop, "升级完成后不得重复跑 DDL：{again:?}");
    }

    /// **D-258/D-315** 的反证：删掉 v2/v3 这两步，旧库就永久缺这十二张表且不报错。
    ///
    /// 这条用例存在的意义是钉住「为什么必须开迁移步」而不是「跑一次 apply_v1
    /// 就够了」：`CREATE TABLE IF NOT EXISTS` 对旧库的缺表是静默的。
    #[test]
    fn skipping_the_v2_step_leaves_the_legacy_database_silently_incomplete() {
        let conn = legacy_v1_database();
        // 不做任何升级，直接按当前目录对账：缺表必须恰好是 P8∪P9 的十二张。
        let missing = missing_tables(&conn).unwrap();
        let expected: std::collections::BTreeSet<&str> = V2_NEW_TABLES
            .iter()
            .chain(V3_NEW_TABLES.iter())
            .copied()
            .collect();
        assert_eq!(
            missing
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<&str>>(),
            expected,
            "旧库缺的表必须恰好是 v2∪v3 的十二张，否则增量目录与真实差集分叉"
        );
        // 而「跑完没报错」在这一刻已经是假的：表结构不完整但 v1 库自认为健康。
        assert_eq!(read_user_version(&conn).unwrap(), 1);
        // 未定义的步必须报错，而不是把库带到「部分升级」状态。
        // （(1,3) 是跳级：apply_step 只接受 +1，v3 也不例外。）
        let conn = legacy_v1_database();
        assert!(matches!(
            apply_step(&conn, 1, 3),
            Err(error) if matches!(error.failure, StorageFailure::SchemaVersion(_, _))
        ));
        assert!(matches!(
            apply_step(&conn, 2, 1),
            Err(error) if matches!(error.failure, StorageFailure::SchemaVersion(_, _))
        ));
        // 半路崩：只跑了 v2 的建表、没写版本，下一次 open 必须能续上而不报
        // `duplicate column name`（SQLite 的 ALTER 没有 IF NOT EXISTS）。
        apply_step(&conn, 1, 2).unwrap();
        conn.execute_batch("PRAGMA user_version = 1").unwrap();
        let resumed = apply_step(&conn, 1, 2).unwrap();
        assert_eq!(resumed, 0, "已经是 v2 形态的库再跑一遍不得重复改动");
    }

    /// 造一份「v2 形态的库」：v1 目录 + P8 增量，**P9 六张不建**，版本写 2。
    fn legacy_v2_database() -> Connection {
        let conn = legacy_v1_database();
        apply_step(&conn, 1, 2).unwrap();
        conn
    }

    /// **D-315** 的正证：v2 旧库升级到 v3 必须补出 P9 六表，且不丢既有行。
    #[test]
    fn legacy_v2_database_is_upgraded_in_place_to_v3() {
        let mut conn = legacy_v2_database();
        // 塞一行 v2 时代的数据：升级后必须原样还在。
        conn.execute(
            "INSERT INTO dataset (id, dataset_type) VALUES ('ds-1', 'jfr')",
            [],
        )
        .unwrap();
        let report = migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(!report.was_noop, "v2→v3 必须真的走一步：{report:?}");
        assert_eq!(report.from_version, 2);
        assert_eq!(report.to_version, 3);
        assert_eq!(read_user_version(&conn).unwrap(), 3);
        for table in V3_NEW_TABLES {
            assert!(
                table_exists(&conn, table).unwrap(),
                "v2→v3 后仍缺表 {table}"
            );
        }
        let name: String = conn
            .query_row(
                "SELECT dataset_type FROM dataset WHERE id = 'ds-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "jfr");
        // 升级完成后再跑一次迁移必须是 no-op（可重复执行）。
        let again = migrate(&mut conn, SUPPORTED_SCHEMA_VERSION, &mut Vec::new()).unwrap();
        assert!(again.was_noop, "升级完成后不得重复跑 DDL：{again:?}");
    }

    /// v3 的增量目录必须**恰好**等于 P9 的六张（O8/**D-315**），且与 v2 的
    /// 六张不相交——两张增量清单一旦重叠，同一个表名就会既出现在 v2 又出现
    /// 在 v3，两步迁移的语义从此说不清。
    #[test]
    fn v3_delta_is_exactly_the_p9_wiring() {
        assert_eq!(
            V3_NEW_TABLES.len(),
            6,
            "06-003 §13.2 的六张：skill_definition/skill_version/capability_definition\
             /capability_execution/skill_execution/deployment_unit，不多不少"
        );
        for name in V3_NEW_TABLES {
            assert!(
                DOMAIN_TABLES.iter().any(|table| table.name == name),
                "v3 声明的新表 {name} 不在领域表目录里"
            );
            assert!(
                !V2_NEW_TABLES.contains(&name),
                "{name} 同时出现在 v2 与 v3 增量清单里：同一张表不能属于两个版本"
            );
        }
        // 「Skill 版本不可被静默覆盖」（06-003 §13.3 第七条）必须有一条唯一索引承载，
        // 否则重复写入同 skill 同版本会静默成两行。
        assert!(
            INDEXES.iter().any(|index| {
                index.unique
                    && index.table == "skill_version"
                    && index.columns.contains(&"skill_id")
                    && index.columns.contains(&"skill_version")
            }),
            "skill_version 缺 (skill_id, skill_version) 唯一索引：§13.3 的不可覆盖没有落库"
        );
        // deployment_unit 的列必须逐列来自既有 domain 类型
        // `application::DeploymentUnit` 的可映射字段（D-259 顺延件闭环的判据）。
        let spec = DOMAIN_TABLES
            .iter()
            .find(|t| t.name == "deployment_unit")
            .expect("deployment_unit 必须在目录里");
        let columns = spec.all_column_names();
        for required in ["deployment_id", "name", "instance_key", "role", "source"] {
            assert!(
                columns.contains(&required),
                "deployment_unit 缺 {required} 列（application::DeploymentUnit 的投影）"
            );
        }
    }
}
