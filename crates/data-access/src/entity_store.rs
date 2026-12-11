//! 领域对象 ↔ 元数据表行的双向映射（JPA-07-005 §10.1；JPA-09-003 §4.3.2 第 1 项职责）。
//!
//! ## 为什么这一层必须存在
//!
//! 本 crate 的门面文档写着「负责 `domain` 对象 ↔ `EntityRow` 的双向映射」，而
//! `jpa-storage` 只知道「表 + 行」，`crates/domain` 只知道「对象 + 契约」。如果
//! 这个映射只存在于每个人的脑子里，就会发生三件确定会出事的事：
//!
//! 1. **JSON 黑洞**——把整个领域对象塞进 `metadata_json` 就完事，列全是空的。
//!    表结构（43 张领域表的专有列）与对象字段随时间漂移，索引与谓词下推
//!    （JPA-02-012 §12.3）悄悄失效，直到 P3 做查询优化时才发现「有列没值」。
//! 2. **两处映射各写一半**——写路径改列名、读路径仍按旧列名取值。单元测试各测
//!    各的，集成时才炸。本层用 [`EntityMapping::promoted`] 把列清单收敛成**唯一
//!    一份**，写与读回校验共用同一个函数，从结构上消灭这一类错位。
//! 3. **契约版本没人管**——领域对象的 `schema_version`（对象契约版本）与表的
//!    `schema_version` 列（表结构版本）是两件事，混用会导致「表已迁移 v2、
//!    旧对象仍标 v1」这种无法回溯的组合。本层显式区分并各自落位（见 [`EntityStore::put`]）。
//!
//! ## 落库形态
//!
//! - 主键 `id` 取领域对象自身的稳定 ID（不是数据库自增 rowid）；
//! - **提升列**由 [`EntityMapping::promoted`] 声明，只放规范 §25.2 为该表列出的、
//!   且对象侧确实有对应字段的列——语义是「可索引、可下推、可对账」；
//! - 完整对象序列化进 `metadata_json`，读回时以它为准重建对象（无损），
//!   随后逐列与 `promoted()` 的现算结果比对，不一致即 [`EntityStore`] 报漂移。
//!
//! 也就是说：**JSON 负责无损，列负责可查，比对负责二者不脱节**。三者缺一都会
//! 在 P3 变成不可诊断的错误。
//!
//! ## 未覆盖对象（登记为已知限制）
//!
//! `ClassLoader`（§25.2 无独立表，其身份以 `class_definition.loader_id` 体现）、
//! `RuntimeEnvironment`（规范列指向 GC/堆参数，而这些在对象侧位于 `JavaEnvironment`
//! 子结构内，P3 的采集规范化再补提升列）、`EnvironmentSnapshot`、`Frame`
//! （`stack_frame` 属高频批量数据，随 `stack_trace` 行的 `metadata_json` 整体落库，
//! 不为每帧建单实体行）。`Stack` 自 WP-P4-001 起**已覆盖**（[`EntityMapping for Stack`]）：
//! 火焰图与分析层要按 Recording/数据集取回栈，没有列就没法在不解 JSON 的前提下取数。

use jpa_domain::application::{Application, Deployment};
use jpa_domain::class::Class;
use jpa_domain::environment::{Container, Host};
use jpa_domain::event::UnifiedEvent;
use jpa_domain::finding::{Evidence, Finding};
use jpa_domain::jvm::JvmInstance;
use jpa_domain::method::Method;
use jpa_domain::process::Process;
use jpa_domain::profile::{Profile, ProfileSession, Sample, Stack};
use jpa_domain::quality::QualityIssue;
use jpa_domain::thread::Thread;
use jpa_domain::trace::{Span, Trace};
use jpa_kernel::{DataLocation, DatasetId, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{EntityRow, FieldValue, Storage, SUPPORTED_SCHEMA_VERSION};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::dataset_repository::not_found;

/// JFR IR 记录 → 领域对象的规范化映射（WP-P3-004）。
///
/// 它与本模块的「领域对象 ↔ 表行」是同一条写入链上的相邻两段，放在同一层才能
/// 保证八类事件的口径只有一份（计划 §8）。
pub mod jfr;

/// GC Log IR 记录 → 领域事件的规范化映射（WP-P3-007，计划 §9）。
///
/// 与 [`jfr`] 并列而不是并入：两个来源的字段形态完全不同（JFR 是常量池引用 +
/// 结构化 record，GC Log 是装饰器 + 使用量三段式），合并会让分类表变成一堆
/// `if source == …`。共用的是**落库形态**（[`UnsupportedRecord`]）与
/// 「未命中必须显式表态」这条纪律，而不是映射规则本身。
pub mod gc_log;

/// CPU Profile IR 记录 → 领域对象的规范化映射（WP-P4-001 / WP-P4-002，计划 §Stage 2）。
///
/// 与前两者并列。它存在的核心理由不是「又一个来源」，而是 **`Sample` 的构造规则只能
/// 有一份**：[`jfr`] 从 P3 起就在做 `jdk.ExecutionSample → Sample`，collapsed 这一路
/// 若各写各的，§18.5-4「无法归属必须 thread_reference=None」就退化成两处需要人工同步
/// 的注释。因此 [`profile::sample_from_parts`] 是两个来源唯一的 `Sample` 入口，
/// [`jfr::sample`] 也已改为调用它（收敛而非新增）。
pub mod profile;

/// HPROF IR 记录 → `domain::memory::*` 的规范化映射（WP-P5-004，计划 §Stage 3.2）。
///
/// 与上三者并列：HPROF 与前三类不同，它是**快照**而不就是时间序列。
pub mod hprof;

/// 线程锁本体 → 元数据表行的映射（WP-P6-004~006 / WP-P6-001，JPA-04-007 §17）。
///
/// 与 [`hprof`] 同一形态：`JPA-04-007 §17` 只开三张领域表（`lock_event` /
/// `lock_contention` / `thread_lifecycle_event`），因此本文件恰好三则
/// `impl EntityMapping`。`Lock` / `WaitForGraph` / `DeadlockCandidate` /
/// `ThreadPool*` **不落独立行**，依据逐条写在该文件头部（§17 未开表 +
/// 约束 3「死锁结论作为 Finding 承载」），不是遗漏。
pub mod lock;

/// 指标本体 → 元数据表行的映射（WP-P7-005 / WP-P7-007，JPA-02-012 §8.4/§20）。
///
/// P7 Stage 2 的两则：`metric_definition` / `metric_point`——**两张都是 P2 期
/// 就建好的既有表**（计划 §Stage 1「`metric_point` 已存在不动」原文），
/// 本轮只补映射。`value_*` 三列的槽位由领域层 `scalar_column_slot()` 定一份，
/// `Histogram` / `Distribution` 三列全 NULL 的理由写在该文件头部。
pub mod metric;

/// 诊断任务本体 → `diagnostic_task` 行的映射（WP-P7-010 / WP-P7-012，JPA-05-001 §7.1）。
///
/// 只有**一则**：`DiagnosticPlan` 不落独立行（§7.1 把它定为任务的组成字段，
/// `migration.rs` 的 P7 四表也没有 `diagnostic_plan`）。三段引用只存 ID 不拆列，
/// 依据写在该文件头部。
pub mod diagnostic;

/// 能力画像行 → `capability_profile` 行的映射（WP-P7-002，JPA-09-004 §16.4）。
///
/// 只有**一则**，且行粒度是「一项能力」而不是「一份档案」（表里已有
/// `capability_kind` 列），依据写在该文件头部。它正是 **D-119** 挂在 Stage 5
/// 的那一笔（写侧是 `collector-attach::capabilities` 的逐通道探针）。
pub mod capability;

/// P8 异常与根因本体 → 元数据表行的映射（WP-P8-001~012，JPA-04-011 §24、JPA-04-012 §21）。
///
/// 共**九则**（计划 §Summary 写的是 28 → 35，实测 28 → **37**，已登记 **D-270**）：
/// 六张 v2 新建表 + 三张按 **C4** 「复用既有表加列」的表
/// （`hypothesis` / `conclusion` / `verification_plan`）。它不并入 [`diagnostic`]：
/// 后者只有一则 `diagnostic_task`（P7 的在线诊断任务），与本层的「离线诊断会话」
/// 是两种生命周期不同的对象，合写会让 §13.5 的授权闸门误拓到离线侧。
pub mod diagnosis;

/// 采集会话投影 → `collection_session` 行的映射（**D-119** 本轮闭环）。
///
/// 只有**一则**，且映射的是 `domain::diagnostic::CollectionSessionRecord`（落库
/// 投影）而不是 `collector-core::CollectionSession`：后者住在 `data-access`
/// 看不见的层（P7 因此把它挂到 P8）。写侧是
/// `collector_core::contract::CollectionSession::to_record()`，与 P7
/// [`capability`] 的 `CapabilityProfileRow` 完全同法。**不加不减列**，
/// `requested_at` 无领域来源故留 NULL（三条裁定写在该文件头部）。
pub mod session;

/// P9 Stage 1（06-003 §13.2，O8/**D-315**）：Agent/Skill 六表映射，共六则
/// `impl EntityMapping`——五张 v3 新表 + 既有 `application::DeploymentUnit`
/// 落 `deployment_unit`（**D-259** 顺延件闭环）。执行状态走通用 `status` 列
/// （ResultStatus 八态），不建第二套状态词表。
pub mod agent;

/// 「解出来了但没归类」的显式表态（JFR 与 GC Log 共用一套 `data_quality` 落库形态）。
///
/// 提为共用类型而不是每个来源各写一份，是因为写侧只有一条
/// [`crate::StorageSink::write_unsupported`] 通道：两条通道迟早会在严重度、
/// `dimension`、`detail_json` 键名上漂移，而验收要按 `code` 统计「规范化覆盖率」，
/// 漂移会让两个来源的数字不可比。三个来源相关字段（`detector` / `code` /
/// `mapping_version`）由产生它的映射层填入，保证审计能回指到具体 WP。
#[derive(Debug, Clone, PartialEq)]
pub struct UnsupportedRecord {
    /// 产生它的 IR 记录 id（回指原始行，不做第二份真相）
    pub record_id: String,
    /// 原始记录/事件类型名（JPA-02-012 §8 要求原文保留）
    pub event_name: String,
    /// 分类标签：本层分类表之一，或 `unmapped` / `structural` / `non-event`
    pub category: String,
    /// 为什么没规范化（不写「其它」这种没法追的话）
    pub reason: String,
    /// 该类的条数（解析器已聚合时带上，否则 1）
    pub count: u64,
    /// 可追溯位置
    pub location: DataLocation,
    /// 归入的质量问题类
    pub issue: QualityIssue,
    /// 产出它的 WP + 分类表名（`data_quality.detection_method` 前缀）
    pub detector: &'static str,
    /// `data_quality.detail_json.code`：不同来源不得共用一个 code，否则
    /// 「JFR 没归类」与「GC 没归类」会被统计成同一件事
    pub code: &'static str,
    /// 本层映射版本（`data_quality.algorithm_version`）
    pub mapping_version: &'static str,
}

impl UnsupportedRecord {
    /// 质量问题的检测说明（`data_quality.detection_method`）。
    #[must_use]
    pub fn detect_method(&self) -> String {
        format!("{}（{}）", self.detector, self.category)
    }

    /// 质量行主键（内容派生，不拿随机值）。
    ///
    /// 用 `{会话}:{分类}:{记录}` 而不是行序号：重导同一份数据时同一件事只应该
    /// 落一行，否则「未规范化的类型」会被重复计数成不同的问题。
    #[must_use]
    pub fn quality_key(&self, session_id: &str) -> String {
        format!("{session_id}:{}:{}", self.category, self.record_id)
    }
}

/// 把 `Option<Timestamp>` 落成 §25.3 要求的「明确整数单位」（Unix 毫秒）。
///
/// 不可映射为整数时落 NULL 而不是落 0：0 会被时间范围索引当成「1970 年的事件」，
/// 而 NULL 在 §21.2 的完整性维度里是可检出的缺口。
pub(crate) fn millis(value: Option<&Timestamp>) -> FieldValue {
    value
        .and_then(Timestamp::unix_millis)
        .map_or(FieldValue::Null, FieldValue::Integer)
}

/// 把枚举的 serde 标签落成 TEXT 列。
///
/// 直接用 serde 输出而不是手写 `label()`：领域枚举的落库文本与线上 JSON 契约
/// 必须是同一个字符串，否则「同一份数据、两个标签」会在跨源关联里变成假阴性。
pub(crate) fn tag<T: Serialize>(value: &T) -> FieldValue {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => FieldValue::Text(text),
        Ok(serde_json::Value::Null) => FieldValue::Null,
        Ok(other) => FieldValue::Text(other.to_string()),
        // 序列化不出去的类型不该出现在这里：静默 NULL 会让列永远为空。
        Err(error) => FieldValue::Text(format!("<serialize-error:{error}>")),
    }
}

/// `Option<枚举>` 的标签列。
pub(crate) fn opt_tag<T: Serialize>(value: &Option<T>) -> FieldValue {
    value.as_ref().map_or(FieldValue::Null, tag)
}

/// 可空文本列。`None` 落 NULL（§24.10 第 6 条：不得默认成空串或 0）。
pub(crate) fn opt_text(value: &Option<String>) -> FieldValue {
    value
        .as_ref()
        .map_or(FieldValue::Null, |v| FieldValue::Text(v.clone()))
}

/// 必选文本列。
pub(crate) fn text(value: impl Into<String>) -> FieldValue {
    FieldValue::Text(value.into())
}

/// 把子结构序列化成 `*_json` 列。
pub(crate) fn json_column<T: Serialize>(value: &T) -> FieldValue {
    match serde_json::to_string(value) {
        Ok(raw) => FieldValue::Text(raw),
        Err(error) => FieldValue::Text(format!("{{\"serialize_error\":\"{error}\"}}")),
    }
}

/// 一个可落元数据表的领域对象契约。
///
/// 实现者只需回答四个问题：落到哪张表、主键是什么、哪些列被提升、状态标签是什么。
/// **列清单必须与 `migration.rs` 的 `TableSpec` 严格同名**——写错的列名不会静默通过，
/// SQLite 会以 `no such column` 失败，`tests/entity_store.rs` 逐对象覆盖。
pub trait EntityMapping: Sized + Serialize + DeserializeOwned {
    /// 目标表名（§25.2）。
    const TABLE: &'static str;

    /// 领域对象自身的稳定 ID。
    fn entity_id(&self) -> String;

    /// 提升列：列名 → 值。写路径与读回对账共用，禁止另写一份。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)>;

    /// `status` 通用列的标签（默认不写，保持 NULL）。
    fn status_label(&self) -> Option<FieldValue> {
        None
    }
}

/// 领域对象仓储：把 `domain` 写进真实 SQLite 并原样取回。
///
/// 廉价 `clone`（内部 [`Storage`] 句柄是 `Arc`），与 `DatasetRepository` 共用同一
/// 工作区数据库，因此「先建数据集、再登记实例、再写事件」在同一库内可对账。
#[derive(Debug, Clone)]
pub struct EntityStore {
    storage: Storage,
}

impl EntityStore {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 底层存储句柄。
    #[must_use]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// 写入（存在则整行替换），返回领域对象 ID。
    ///
    /// 三个版本落位一次说清：
    /// - `schema_version` 列 = [`SUPPORTED_SCHEMA_VERSION`]，描述**表结构**；
    /// - `metadata_json` 内的 `schema_version` = 对象自身契约版本（domain
    ///   `SCHEMA_VERSION`），描述**数据**；
    /// - `version` 列 = 行 revision，本层不做原地更新，重写同 ID 记为 1 并在
    ///   文档里写明「重导入走 Dataset 新版本而非覆盖」（JPA-07-005 §13.3）。
    pub fn put<T: EntityMapping>(
        &self,
        workspace_id: WorkspaceId,
        at: Timestamp,
        entity: &T,
    ) -> Result<String, JpaError> {
        let payload = serde_json::to_string(entity).map_err(|error| {
            JpaError::storage_failure(format!("领域对象序列化失败: {error}"))
                .with_operation("data-access.entity_store.put")
                .with_module("jpa-data-access")
        })?;
        let mut row = EntityRow::new(T::TABLE, entity.entity_id());
        row.set("workspace_id", text(workspace_id.to_string()));
        row.set("created_at", millis(Some(&at)));
        row.set("updated_at", millis(Some(&at)));
        row.set("version", FieldValue::Integer(1));
        row.set(
            "schema_version",
            FieldValue::Integer(SUPPORTED_SCHEMA_VERSION),
        );
        row.set("metadata_json", FieldValue::Text(payload));
        if let Some(status) = entity.status_label() {
            row.set("status", status);
        }
        for (column, value) in entity.promoted() {
            row.set(column, value);
        }
        self.storage
            .metadata()
            .put(&row)
            .map_err(|error| crate::dataset_repository::storage_error("put", &error))?;
        Ok(entity.entity_id())
    }

    /// 批量写入：单事务，全成功或全回滚（§11.3）。
    ///
    /// 逐行 `put` 会给出「一半对象可见、一半不可见」的中间态，而身份类数据
    /// （实例 + 进程 + 主机）必须成组成立，否则按主机过滤会漏掉刚写入的实例。
    pub fn put_many<T: EntityMapping>(
        &self,
        workspace_id: WorkspaceId,
        at: Timestamp,
        entities: &[T],
    ) -> Result<u64, JpaError> {
        let rows: Result<Vec<EntityRow>, JpaError> = entities
            .iter()
            .map(|entity| self.build_row(workspace_id, at.clone(), entity))
            .collect();
        let rows = rows?;
        let written = self
            .storage
            .metadata()
            .put_many(&rows)
            .map_err(|error| crate::dataset_repository::storage_error("put_many", &error))?;
        if written as usize != rows.len() {
            return Err(JpaError::storage_failure(format!(
                "批量写入行数与提交行数不符: 期望 {}, 实际 {written}",
                rows.len()
            ))
            .with_operation("data-access.entity_store.put_many")
            .with_module("jpa-data-access"));
        }
        Ok(written)
    }

    /// 带**数据集归属**的批量写入（WP-P4-001，`jpa cpu analyze --dataset` 的取数前提）。
    ///
    /// `dataset_id` 故意不进任何 [`EntityMapping::promoted`]：归属是「这一条是谁导进来的」——
    /// 存储侧事实，不是领域对象字段（`Sample` 里没有 `dataset_id`，硬塞会让 `domain`
    /// 反向知道存储分层，而 `domain::profile` 模块头 :15-17 明言本层不知道落库）。
    /// 因此它只作为**写路径参数**存在，读侧用 `find::<Sample>("dataset_id", …)` 取回。
    ///
    /// 单事务、全成功或全回滚，与 [`EntityStore::put_many`] 同一语义。
    pub fn put_many_for_dataset<T: EntityMapping>(
        &self,
        workspace_id: WorkspaceId,
        at: Timestamp,
        dataset_id: DatasetId,
        entities: &[T],
    ) -> Result<u64, JpaError> {
        let rows: Result<Vec<EntityRow>, JpaError> = entities
            .iter()
            .map(|entity| {
                let mut row = self.build_row(workspace_id, at.clone(), entity)?;
                row.set("dataset_id", text(dataset_id.to_string()));
                Ok(row)
            })
            .collect();
        let rows = rows?;
        let written = self
            .storage
            .metadata()
            .put_many(&rows)
            .map_err(|error| crate::dataset_repository::storage_error("put_many", &error))?;
        if written as usize != rows.len() {
            return Err(JpaError::storage_failure(format!(
                "批量写入行数与提交行数不符: 期望 {}, 实际 {written}",
                rows.len()
            ))
            .with_operation("data-access.entity_store.put_many_for_dataset")
            .with_module("jpa-data-access"));
        }
        Ok(written)
    }

    /// 取回并做**列/对象一致性对账**。
    ///
    /// 返回 `Ok(None)` 表示该 ID 不存在（区别于「存在但损坏」——后者必须报错，
    /// 否则一个被手工改过的 `metadata_json` 会被当成「没有数据」而静默通过）。
    pub fn get<T: EntityMapping>(&self, id: &str) -> Result<Option<T>, JpaError> {
        let row = self
            .storage
            .metadata()
            .get(T::TABLE, id)
            .map_err(|error| crate::dataset_repository::storage_error("get", &error))?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(self.read_back(&row)?))
    }

    /// 取回，不存在即报错（走 `ExitCode::TargetNotFound`，CLI/Desktop 同源）。
    pub fn require<T: EntityMapping>(&self, id: &str) -> Result<T, JpaError> {
        self.get(id)?
            .ok_or_else(|| not_found(T::TABLE, id, "require"))
    }

    /// 表内行数（用于「登记前后计数守恒」这类断言）。
    pub fn count<T: EntityMapping>(&self) -> Result<u64, JpaError> {
        self.storage
            .metadata()
            .count(T::TABLE)
            .map_err(|error| crate::dataset_repository::storage_error("count", &error))
    }

    /// 按提升列过滤取回全部匹配对象（身份类表数据量小，不做游标分页）。
    ///
    /// 只支持等值过滤：本层的定位是「身份与环境登记」，范围/时间扫描属
    /// `jpa-query` 的职责（JPA-09-003 §4.3.2），在这里再造一套查询引擎会让
    /// `query → data-access` 的单向依赖名存实亡。
    pub fn find<T: EntityMapping>(
        &self,
        column: &str,
        value: impl Into<FieldValue>,
    ) -> Result<Vec<T>, JpaError> {
        let query = jpa_storage::EntityQuery::new(T::TABLE)
            .with_filter(jpa_storage::ColumnFilter::eq(column, value));
        let page = self
            .storage
            .metadata()
            .query(&query)
            .map_err(|error| crate::dataset_repository::storage_error("find", &error))?;
        page.items.iter().map(|row| self.read_back(row)).collect()
    }

    /// 按主键删除登记行（身份登记是可撤销的，与 Dataset 软删除不冲突）。
    pub fn delete<T: EntityMapping>(&self, id: &str) -> Result<bool, JpaError> {
        self.storage
            .metadata()
            .delete(T::TABLE, id)
            .map_err(|error| crate::dataset_repository::storage_error("delete", &error))
    }

    /// 校验某对象的提升列名确实存在于目标表的 schema 里（供测试与迁移前自检）。
    ///
    /// 这不是防御性冗余：列名写错在 SQLite 层是运行期错误，而本层被 `application`
    /// 的登记路径调用，等到用户点「导入」才炸是不可接受的。列清单取自
    /// [`jpa_storage::declared_columns`]（静态 schema 目录），因此无需先建库。
    pub fn validate_columns<T: EntityMapping>(&self, entity: &T) -> Result<(), JpaError> {
        let known = jpa_storage::declared_columns(T::TABLE).ok_or_else(|| {
            JpaError::storage_failure(format!("schema 目录里没有表 {}", T::TABLE))
                .with_operation("data-access.entity_store.validate_columns")
                .with_module("jpa-data-access")
        })?;
        for (column, _) in entity.promoted() {
            if !known.contains(&column) {
                return Err(JpaError::storage_failure(format!(
                    "{}.{} 不在表 schema 中（可用列: {}）",
                    T::TABLE,
                    column,
                    known.join(", ")
                ))
                .with_operation("data-access.entity_store.validate_columns")
                .with_module("jpa-data-access"));
            }
        }
        Ok(())
    }

    fn build_row<T: EntityMapping>(
        &self,
        workspace_id: WorkspaceId,
        at: Timestamp,
        entity: &T,
    ) -> Result<EntityRow, JpaError> {
        let payload = serde_json::to_string(entity).map_err(|error| {
            JpaError::storage_failure(format!("领域对象序列化失败: {error}"))
                .with_operation("data-access.entity_store.put_many")
                .with_module("jpa-data-access")
        })?;
        let mut row = EntityRow::new(T::TABLE, entity.entity_id());
        row.set("workspace_id", text(workspace_id.to_string()));
        row.set("created_at", millis(Some(&at)));
        row.set("updated_at", millis(Some(&at)));
        row.set("version", FieldValue::Integer(1));
        row.set(
            "schema_version",
            FieldValue::Integer(SUPPORTED_SCHEMA_VERSION),
        );
        row.set("metadata_json", FieldValue::Text(payload));
        if let Some(status) = entity.status_label() {
            row.set("status", status);
        }
        for (column, value) in entity.promoted() {
            row.set(column, value);
        }
        Ok(row)
    }

    fn read_back<T: EntityMapping>(&self, row: &EntityRow) -> Result<T, JpaError> {
        let raw = row.text("metadata_json").ok_or_else(|| {
            JpaError::storage_failure(format!("{} 行缺少 metadata_json", T::TABLE))
                .with_operation("data-access.entity_store.get")
                .with_module("jpa-data-access")
        })?;
        let entity: T = serde_json::from_str(raw).map_err(|error| {
            JpaError::storage_failure(format!("{} 的领域对象反序列化失败: {error}", T::TABLE))
                .with_operation("data-access.entity_store.get")
                .with_module("jpa-data-access")
        })?;
        for (column, expected) in entity.promoted() {
            let stored = row.get(column).cloned().unwrap_or(FieldValue::Null);
            // 严格相等，不设容差：列值取自写入时内存里的那个对象，现算值取自
            // `metadata_json` 反序列化后的对象，两者本应逐比特相同。曾出现过
            // 「同一个 `f64` 差 1 ULP」导致的误判（**D-283**），当时的冲动是给
            // `Real` 放宽到 1 ULP——那会把「持久化往返改值」这个真缺陷永久藏进
            // 对账容差里。正解在 `Cargo.toml`：`serde_json` 的 `float_roundtrip`。
            // 回归钉住：`wp_p8_a_seventeen_digit_real_survives_the_readback_drift_check`。
            if stored != expected {
                return Err(JpaError::storage_failure(format!(
                    "{}.{} 列与领域对象字段漂移: 库中 {stored:?}, 现算 {expected:?}",
                    T::TABLE,
                    column
                ))
                .with_operation("data-access.entity_store.get")
                .with_module("jpa-data-access"));
            }
        }
        Ok(entity)
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-001 身份与环境（JPA-02-002、JPA-02-012 §24.1）
// --------------------------------------------------------------------------------------

impl EntityMapping for Application {
    const TABLE: &'static str = "application";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("name", text(self.name.clone())),
            ("application_type", tag(&self.application_type)),
            ("owner", opt_text(&self.owner)),
        ]
    }
}

impl EntityMapping for Deployment {
    const TABLE: &'static str = "deployment";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("application_id", text(self.application_id.to_string())),
            ("environment", text(self.environment_name.clone())),
            ("deployment_type", tag(&self.deployment_type)),
            ("version_label", opt_text(&self.application_version)),
        ]
    }
}

impl EntityMapping for JvmInstance {
    const TABLE: &'static str = "jvm_instance";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            // jvm_unique_id 落平台实例 ID：ADR-003 D1 规定身份是四元组而非 PID，
            // 但跨库检索需要一个稳定的行主键别名，这里与 entity_id 同值。
            ("jvm_unique_id", text(self.id.to_string())),
            (
                "process_id",
                opt_text(&self.process_id.map(|v| v.to_string())),
            ),
            ("host_id", opt_text(&self.host_id.map(|v| v.to_string()))),
            (
                "application_id",
                opt_text(&self.application_id.map(|v| v.to_string())),
            ),
            ("java_version", opt_text(&self.runtime_version)),
            ("jvm_status", tag(&self.status)),
            ("startup_time", millis(self.startup_time.as_ref())),
            ("discovered_at", millis(self.observed_first_at.as_ref())),
        ]
    }
}

impl EntityMapping for Process {
    const TABLE: &'static str = "process";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.state))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("host_id", text(self.host_id().to_string())),
            ("pid", FieldValue::Integer(i64::from(self.pid()))),
            (
                "container_id",
                opt_text(&self.container.map(|v| v.to_string())),
            ),
            ("command_line", opt_text(&self.command_line)),
            ("user_name", opt_text(&self.owner)),
            ("process_state", tag(&self.state)),
            (
                "process_start_time",
                millis(Some(&self.identity.process_start_time)),
            ),
            (
                "pid_namespace",
                opt_text(&self.identity.pid_namespace.map(|v| v.inode().to_string())),
            ),
        ]
    }
}

impl EntityMapping for Host {
    const TABLE: &'static str = "host";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.identity_quality))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("host_name", opt_text(&self.hostname)),
            ("os_family", tag(&self.os_family)),
            ("os_name", opt_text(&self.os_name)),
            ("os_version", opt_text(&self.os_version)),
            ("os_arch", opt_text(&self.architecture)),
            ("kernel_version", opt_text(&self.kernel_version)),
            (
                "cpu_count",
                self.logical_cpu_count
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(i64::from(v))),
            ),
            (
                "memory_total_bytes",
                self.memory_capacity_bytes
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(v as i64)),
            ),
        ]
    }
}

impl EntityMapping for Container {
    const TABLE: &'static str = "container";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("container_runtime", tag(&self.runtime)),
            (
                "container_external_id",
                opt_text(&self.runtime_container_id),
            ),
            ("container_name", opt_text(&self.container_name)),
            ("image_ref", opt_text(&self.image)),
            ("pod_name", opt_text(&self.pod_name)),
            ("namespace", opt_text(&self.namespace)),
        ]
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-002 线程 / 类 / 方法（JPA-02-006、JPA-02-007）
// --------------------------------------------------------------------------------------

impl EntityMapping for Thread {
    const TABLE: &'static str = "thread";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.lifecycle_state))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            (
                "jvm_instance_id",
                text(self.identity.jvm_instance_id.to_string()),
            ),
            (
                "java_thread_id",
                FieldValue::Integer(self.identity.jvm_thread_id as i64),
            ),
            (
                "os_thread_id",
                self.identity
                    .native_thread_id
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(v as i64)),
            ),
            ("thread_name", opt_text(&self.thread_name)),
            ("thread_type", tag(&self.identity.thread_type)),
            // java_state 取自最近一次观测：没观测过就是 NULL，不得猜成 RUNNABLE
            //（JPA-02-006 §4.3「未观测 ≠ 某状态」）。
            (
                "java_state",
                opt_tag(&self.last_observation.as_ref().map(|o| o.observed_state)),
            ),
            (
                "daemon",
                self.daemon.map_or(FieldValue::Null, FieldValue::boolean),
            ),
            (
                "priority",
                self.priority
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(i64::from(v))),
            ),
            ("lifecycle_stage", tag(&self.lifecycle_state)),
            ("thread_start_time", millis(self.creation_time.as_ref())),
            ("thread_end_time", millis(self.termination_time.as_ref())),
        ]
    }
}

impl EntityMapping for Class {
    const TABLE: &'static str = "class_definition";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            (
                "loader_id",
                opt_text(&self.identity.class_loader_id.map(|v| v.to_string())),
            ),
            ("class_name", opt_text(&self.class_name)),
            ("signature_form", text(self.internal_name.clone())),
            ("class_kind", tag(&self.class_kind)),
            (
                "super_class_id",
                opt_text(&self.superclass_id.map(|v| v.to_string())),
            ),
            ("interfaces_json", json_column(&self.interface_ids)),
        ]
    }
}

impl EntityMapping for Method {
    const TABLE: &'static str = "method_definition";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            (
                "class_id",
                opt_text(&self.declaring_class_id.map(|v| v.to_string())),
            ),
            ("method_name", text(self.method_name.clone())),
            ("descriptor", opt_text(&self.descriptor)),
            ("signature_form", opt_text(&self.generic_signature)),
            ("method_kind", tag(&self.method_kind)),
            ("is_synthetic", FieldValue::boolean(self.is_synthetic)),
            ("is_native", FieldValue::boolean(self.is_native)),
            (
                "bytecode_size",
                self.code_size
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(i64::from(v))),
            ),
        ]
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-003 统一事件（JPA-02-012 §8、JPA-02-011 四时间）
// --------------------------------------------------------------------------------------

impl EntityMapping for UnifiedEvent {
    const TABLE: &'static str = "event_record";

    fn entity_id(&self) -> String {
        self.event_id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.quality))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("event_type", tag(&self.event_type)),
            ("category", tag(&self.event_type)),
            ("event_name", opt_text(&self.event_name)),
            (
                "jvm_instance_id",
                opt_text(&self.jvm_instance_id.map(|v| v.to_string())),
            ),
            // 四时间分离：event/collection/ingestion 三列各自独立，缺哪个 NULL 哪个，
            // 绝不用 collection_time 兜底 event_time（ADR-002 D3 的核心纪律）。
            ("event_time", millis(Some(&self.timestamp.event_time))),
            (
                "collection_time",
                millis(self.timestamp.collection_time.as_ref()),
            ),
            (
                "ingestion_time",
                millis(self.timestamp.ingestion_time.as_ref()),
            ),
            (
                "clock_domain_id",
                text(self.timestamp.event_time.clock_domain.to_string()),
            ),
            ("source_id", text(self.source.source_id.to_string())),
            ("quality_state", tag(&self.quality)),
            ("attributes_json", json_column(&self.payload)),
        ]
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-004 Profile（JPA-02-003）
// --------------------------------------------------------------------------------------

impl EntityMapping for ProfileSession {
    const TABLE: &'static str = "profile_session";

    fn entity_id(&self) -> String {
        self.session_id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.session_status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("jvm_instance_id", text(self.target_runtime_id.to_string())),
            ("profile_type", tag(&self.profile_type)),
            ("session_status", tag(&self.session_status)),
            ("sampling_strategy", opt_text(&self.sampling_policy)),
            ("start_time", millis(Some(&self.start_time))),
            ("end_time", millis(self.end_time.as_ref())),
        ]
    }
}

impl EntityMapping for Profile {
    const TABLE: &'static str = "profile";

    fn entity_id(&self) -> String {
        self.profile_id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("profile_type", tag(&self.profile_type)),
            ("jvm_instance_id", text(self.target_runtime.to_string())),
            // 不写 `session_id`：`Profile` 侧没有会话身份字段（JPA-02-003 §5 的
            // 会话归属由 `ProfileSession` 一侧维护），拿 profile_name 充数
            // 会让「按会话查 Profile」返回错数据。登记为已知限制。
        ]
    }
}

impl EntityMapping for Sample {
    const TABLE: &'static str = "profile_sample_index";

    fn entity_id(&self) -> String {
        self.sample_id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            // §6.1「样本必须具备所属 Recording」是领域必填项，这里把它同时做成**可查列**：
            // 跨 Recording 相加是 §18 的硬禁令，而取数侧若只能解 `metadata_json` 才知道
            // 归属，就等于把一条语义判据退化成全表扫（`jpa cpu analyze --dataset` 的入口）。
            ("recording_id", text(self.recording_id.to_string())),
            ("sample_time", millis(Some(&self.sample_timestamp))),
            ("sample_type", tag(&self.sample_type)),
            ("weight_value", FieldValue::Real(self.weight.value)),
            ("weight_unit", tag(&self.weight.unit)),
            (
                "stack_id",
                opt_text(&self.stack_reference.map(|v| v.to_string())),
            ),
            // 采集器给出的线程号（JFR 的 javaThreadId / async-profiler 的 tid），
            // 不是 `thread` 表主键：跨来源要连到线程实体得靠 `metadata_json` 里的
            // `thread_reference` 作用域。不提这一列，「按线程看采样分布」就只能扫全表
            // 解 JSON，而 WP-P3-004 落进这张表的样本绝大多数带线程归属。
            (
                "thread_id",
                opt_text(
                    &self
                        .thread_reference
                        .as_ref()
                        .and_then(|reference| reference.thread_id)
                        .map(|id| id.to_string()),
                ),
            ),
        ]
    }
}

// --------------------------------------------------------------------------------------
// WP-P4-001 Profile Stack（JPA-02-003 §7）
// --------------------------------------------------------------------------------------

impl EntityMapping for Stack {
    const TABLE: &'static str = "stack_trace";

    fn entity_id(&self) -> String {
        self.stack_id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("recording_id", text(self.recording_id.to_string())),
            (
                "frame_count",
                FieldValue::Integer(i64::from(self.frame_count)),
            ),
            ("stack_status", tag(&self.stack_status)),
            // `truncated` 列是 INTEGER：声明了深度却少于实际保留帧数才是截断，
            // 拿 `stack_status` 一个枚举冒充会丢掉「截断到多深」这个事实。
            (
                "truncated",
                FieldValue::Integer(i64::from(u8::from(
                    self.stack_depth
                        .is_some_and(|depth| depth > self.frame_count),
                ))),
            ),
            // 不提 `thread_id`：`Stack.thread_id` 是复合身份（JVM 实例 + JVM 线程号 +
            // 线程类型），拿其中一段写进单列会得到一个「看起来能查、实际会跨 JVM
            // 撞号」的假索引；完整归属随 `metadata_json` 无损保留。
        ]
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-005 Trace / Span（JPA-02-008）
// --------------------------------------------------------------------------------------

impl EntityMapping for Trace {
    const TABLE: &'static str = "trace";

    fn entity_id(&self) -> String {
        self.trace_id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.trace_state))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            // trace_id_external 落原始 W3C 串：跨系统对账只能靠它，内部 UUID 换不来。
            ("trace_id_external", text(self.identity.raw.clone())),
            (
                "root_span_id",
                opt_text(&self.root_span_id.map(|v| v.to_string())),
            ),
            ("completeness", tag(&self.completeness)),
            ("lifecycle", tag(&self.trace_state)),
            (
                "span_count",
                self.span_count
                    .map_or(FieldValue::Null, |v| FieldValue::Integer(i64::from(v))),
            ),
            ("start_time", millis(self.start_time.as_ref())),
            ("end_time", millis(self.end_time.as_ref())),
        ]
    }
}

impl EntityMapping for Span {
    const TABLE: &'static str = "span";

    fn entity_id(&self) -> String {
        self.span_id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("trace_id", text(self.trace_id.to_string())),
            ("span_kind", tag(&self.span_kind)),
            ("operation_name", opt_text(&self.span_name)),
            ("status_code", tag(&self.status)),
            ("parent_state", tag(&self.parent.state)),
            (
                "span_id_external",
                opt_text(&self.identity.as_ref().map(|v| v.span_id_raw.clone())),
            ),
            ("start_time", millis(Some(&self.start_time))),
            ("end_time", millis(self.end_time.as_ref())),
            (
                "duration_ns",
                self.duration
                    .as_ref()
                    .map_or(FieldValue::Null, |d| FieldValue::Integer(d.as_nanos())),
            ),
            ("lifecycle", tag(&self.lifecycle)),
        ]
    }
}

// --------------------------------------------------------------------------------------
// WP-P2-006 Finding / Evidence（JPA-02-010 §19.2 边界）
// --------------------------------------------------------------------------------------

impl EntityMapping for Finding {
    const TABLE: &'static str = "finding";

    fn entity_id(&self) -> String {
        self.finding_id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.status))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("domain", tag(&self.category)),
            ("finding_type", tag(&self.finding_type)),
            ("severity", tag(&self.severity)),
            ("summary", text(self.title.clone())),
            ("finding_status", tag(&self.status)),
            (
                "confidence",
                self.confidence
                    .map_or(FieldValue::Null, |c| FieldValue::Real(c.value() as f64)),
            ),
            ("related_entity_json", json_column(&self.affected_target)),
            ("evidence_refs_json", json_column(&self.evidence)),
            (
                "recommendation_count",
                FieldValue::Integer(self.evidence.len() as i64),
            ),
        ]
    }
}

impl EntityMapping for Evidence {
    const TABLE: &'static str = "evidence";

    fn entity_id(&self) -> String {
        self.evidence_id.to_string()
    }

    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.quality))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("evidence_type", tag(&self.evidence_type)),
            ("source_locator", text(self.source_reference.clone())),
            ("polarity", tag(&self.polarity)),
            ("locator_kind", tag(&self.locator.kind())),
            ("quality_state", tag(&self.quality)),
            (
                "confidence",
                self.reliability
                    .map_or(FieldValue::Null, |c| FieldValue::Real(c.value() as f64)),
            ),
            ("source_refs_json", json_column(&self.provenance)),
        ]
    }
}
