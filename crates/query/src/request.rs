//! §12.2 十一类查询 + §12.3 六类谓词下推的请求模型（WP-P2-011）。
//!
//! ## 本层要解决的问题
//!
//! 「十一类查询」如果只是给每个类型写一个方法，就会各写各的表名与各写各的列名，
//! 于是同一件事（按 JVM 过滤）在十一处有十一种实现，其中必然有几处漏了工作区隔离。
//! 本层把它收成一份**目标表目录**：`QueryKind → 表 + 六个下推维度的列名`。
//! 列名为 `None` 表示该表**没有**这一维度，请求里带上了就必须报错。
//!
//! ## 为什么「不支持」必须是错误而不是忽略
//!
//! 忽略一个下推条件等于返回一个看起来正常、实际范围大得多的结果集。用户请求
//! 「只要这个 JVM 的线程」却拿到全部 JVM 的线程，比查询失败更糟——失败至少不会
//! 被拿去当结论。所以 [`QueryRequest::validate`] 对每个谓词都做支持性检查。
//!
//! ## 游标推进键为什么固定是 `rowid`
//!
//! 见 `jpa-storage` 的 `ROWID_COLUMN`：业务时间列在同一毫秒可以有多条记录，
//! 拿它做 `>= last + 1` 会把同值的其余记录整批跳过。`rowid` 是唯一且单调的，
//! 因此 KEYSET / STREAMING 一律按它排序；调用方想自定义排序就只能用 OFFSET。

use jpa_kernel::WorkspaceId;
use jpa_storage::{ColumnFilter, EntityQuery, FilterOp, SortSpec};

use crate::limits::QueryLimits;
use jpa_data_access::PageMode;

/// §12.2 列出的十一类查询。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueryKind {
    /// Dataset 查询
    Dataset,
    /// 时间范围查询
    TimeRange,
    /// JVM Instance 查询
    Jvm,
    /// Thread 查询
    Thread,
    /// Method 查询
    Method,
    /// Stack 查询
    Stack,
    /// Trace 查询
    Trace,
    /// Object 查询
    Object,
    /// Reference 查询
    Reference,
    /// Finding 查询
    Finding,
    /// Evidence 查询
    Evidence,
}

impl QueryKind {
    /// §12.2 的十一类，顺序与规范原文一致（基数由 `tests/limits.rs` 锁定）。
    pub const ALL: [QueryKind; 11] = [
        QueryKind::Dataset,
        QueryKind::TimeRange,
        QueryKind::Jvm,
        QueryKind::Thread,
        QueryKind::Method,
        QueryKind::Stack,
        QueryKind::Trace,
        QueryKind::Object,
        QueryKind::Reference,
        QueryKind::Finding,
        QueryKind::Evidence,
    ];

    /// §12.2 原文条数。
    pub const SPEC_LEN: usize = 11;

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            QueryKind::Dataset => "DATASET",
            QueryKind::TimeRange => "TIME_RANGE",
            QueryKind::Jvm => "JVM_INSTANCE",
            QueryKind::Thread => "THREAD",
            QueryKind::Method => "METHOD",
            QueryKind::Stack => "STACK",
            QueryKind::Trace => "TRACE",
            QueryKind::Object => "OBJECT",
            QueryKind::Reference => "REFERENCE",
            QueryKind::Finding => "FINDING",
            QueryKind::Evidence => "EVIDENCE",
        }
    }

    /// 该查询类型的落地表。
    pub const fn table(self) -> &'static str {
        match self {
            QueryKind::Dataset => "dataset",
            QueryKind::TimeRange => "event_record",
            QueryKind::Jvm => "jvm_instance",
            QueryKind::Thread => "thread",
            QueryKind::Method => "method_definition",
            QueryKind::Stack => "stack_trace",
            QueryKind::Trace => "trace",
            // Object 与 Reference 都落 `observation`（JPA-02-012 §24.3 的通用观测索引），
            // 区别在结构条件：Object 按 entity_type 取对象，Reference 只取有父引用的行。
            QueryKind::Object | QueryKind::Reference => "observation",
            QueryKind::Finding => "finding",
            QueryKind::Evidence => "evidence",
        }
    }

    /// 六个下推维度里，本类型**实际支持**的几个（用于报告「下推覆盖率」）。
    pub fn supported_predicates(self) -> Vec<PredicateKind> {
        let schema = TargetSchema::of(self);
        let mut supported = Vec::new();
        if schema.time.is_some() {
            supported.push(PredicateKind::Time);
        }
        if schema.jvm.is_some() {
            supported.push(PredicateKind::Jvm);
        }
        if schema.thread.is_some() {
            supported.push(PredicateKind::Thread);
        }
        if schema.method.is_some() {
            supported.push(PredicateKind::Method);
        }
        if schema.event_type.is_some() {
            supported.push(PredicateKind::EventType);
        }
        if schema.trace.is_some() {
            supported.push(PredicateKind::Trace);
        }
        supported
    }
}

/// §12.3 的六类可下推谓词。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PredicateKind {
    /// 时间过滤
    Time,
    /// JVM ID 过滤
    Jvm,
    /// Thread ID 过滤
    Thread,
    /// Method ID 过滤
    Method,
    /// Event Type 过滤
    EventType,
    /// Trace ID 过滤
    Trace,
}

impl PredicateKind {
    /// §12.3 的六类，顺序与原文一致。
    pub const ALL: [PredicateKind; 6] = [
        PredicateKind::Time,
        PredicateKind::Jvm,
        PredicateKind::Thread,
        PredicateKind::Method,
        PredicateKind::EventType,
        PredicateKind::Trace,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            PredicateKind::Time => "TIME",
            PredicateKind::Jvm => "JVM_ID",
            PredicateKind::Thread => "THREAD_ID",
            PredicateKind::Method => "METHOD_ID",
            PredicateKind::EventType => "EVENT_TYPE",
            PredicateKind::Trace => "TRACE_ID",
        }
    }
}

/// 时间列的语义——**不能省**。
///
/// 「按时间范围查 Evidence」查的是这条证据何时入库，「按时间范围查 Event」查的
/// 是事情何时发生。两者都写成 `time_start` 的话，报告里一句「时间窗内的证据」
/// 就会被读成「故障时间窗内发生的证据」，而这两个集合并不相等。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSemantics {
    /// 事件发生时间（业务时间）
    Event,
    /// 资源被发现/启动的时间
    Discovery,
    /// 入库时间（通用列 `created_at`，不是业务时间）
    Ingestion,
}

impl TimeSemantics {
    /// 标签。
    pub const fn label(self) -> &'static str {
        match self {
            TimeSemantics::Event => "EVENT_TIME",
            TimeSemantics::Discovery => "DISCOVERY_TIME",
            TimeSemantics::Ingestion => "INGESTION_TIME",
        }
    }

    /// 是否为业务时间。
    pub const fn is_business_time(self) -> bool {
        !matches!(self, TimeSemantics::Ingestion)
    }
}

/// 一张目标表的下推能力目录。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetSchema {
    /// 查询类型
    pub kind: QueryKind,
    /// 落地表
    pub table: &'static str,
    /// 时间列对（起点, 终点）与其语义；`None` 表示该表不支持时间下推
    pub time: Option<(&'static str, &'static str, TimeSemantics)>,
    /// JVM 身份列
    pub jvm: Option<&'static str>,
    /// 线程身份列
    pub thread: Option<&'static str>,
    /// 方法身份列
    pub method: Option<&'static str>,
    /// 事件类型列
    pub event_type: Option<&'static str>,
    /// Trace 身份列
    pub trace: Option<&'static str>,
    /// 强制结构条件（Object / Reference 靠它区分，恒与用户谓词 AND 在一起）
    pub structural: Option<(&'static str, &'static str)>,
}

impl TargetSchema {
    /// 取某类查询的目录。列名逐张表核对自 `crates/storage/src/sqlite/migration.rs`。
    pub const fn of(kind: QueryKind) -> Self {
        use QueryKind as K;
        Self {
            kind,
            table: kind.table(),
            time: match kind {
                K::Dataset => Some(("time_start", "time_end", TimeSemantics::Event)),
                K::TimeRange => Some(("event_time", "end_time", TimeSemantics::Event)),
                K::Jvm => Some(("discovered_at", "discovered_at", TimeSemantics::Discovery)),
                K::Thread => Some((
                    "thread_start_time",
                    "thread_end_time",
                    TimeSemantics::Discovery,
                )),
                K::Stack => Some(("sample_time", "sample_time", TimeSemantics::Event)),
                // `span` 有 start_time/end_time，但 Trace 查询的对象是 trace 聚合行，
                // 其表内没有业务时间列，只有入库时间。
                K::Trace => Some(("created_at", "created_at", TimeSemantics::Ingestion)),
                K::Object | K::Reference => Some(("event_time", "end_time", TimeSemantics::Event)),
                K::Method => Some(("created_at", "created_at", TimeSemantics::Ingestion)),
                K::Finding | K::Evidence => {
                    Some(("created_at", "created_at", TimeSemantics::Ingestion))
                }
            },
            jvm: match kind {
                K::Dataset => Some("jvm_instance_id"),
                K::TimeRange => Some("jvm_instance_id"),
                // JVM 查询的对象就是 JVM 本身，身份列是主键。
                K::Jvm => Some("id"),
                K::Thread => Some("jvm_instance_id"),
                K::Stack => None,
                K::Trace => Some("jvm_instance_id"),
                K::Object | K::Reference => None,
                K::Method | K::Finding | K::Evidence => None,
            },
            thread: match kind {
                K::TimeRange => Some("thread_id"),
                K::Thread => Some("id"),
                K::Stack => Some("thread_id"),
                _ => None,
            },
            method: match kind {
                K::TimeRange => Some("method_id"),
                K::Method => Some("id"),
                _ => None,
            },
            event_type: match kind {
                K::TimeRange => Some("event_type"),
                K::Object => Some("observation_type"),
                _ => None,
            },
            trace: match kind {
                K::TimeRange => Some("trace_id"),
                K::Trace => Some("trace_id_external"),
                _ => None,
            },
            structural: match kind {
                K::Reference => Some(("parent_refs_json", "IS NOT NULL")),
                _ => None,
            },
        }
    }

    /// 该维度对应的列名；`None` 表示本表不支持。
    ///
    /// 刻意不是 `const fn`：`self.time` 是三元组，const 上下文里 `Option::map`
    /// 与闭式都不稳定（edition 2021 / 1.85），而本方法只在编译请求时调用。
    pub fn column_for(&self, kind: PredicateKind) -> Option<&'static str> {
        match kind {
            PredicateKind::Time => self.time.map(|(start, _, _)| start),
            PredicateKind::Jvm => self.jvm,
            PredicateKind::Thread => self.thread,
            PredicateKind::Method => self.method,
            PredicateKind::EventType => self.event_type,
            PredicateKind::Trace => self.trace,
        }
    }

    /// 游标推进键：SQLite 的隐式 `rowid`（唯一且单调）。
    pub const fn key_column(&self) -> &'static str {
        crate::reader::ROWID
    }
}

/// 把算子写成一句人读描述（进 §12.3 的下推清单）。
#[must_use]
pub fn op_text(op: &FilterOp) -> String {
    match op {
        FilterOp::Eq(_) => "= ?".to_string(),
        FilterOp::Ne(_) => "<> ?".to_string(),
        FilterOp::In(list) => format!("IN ({} 值)", list.len()),
        FilterOp::Gte(_) => ">= ?".to_string(),
        FilterOp::Lte(_) => "<= ?".to_string(),
        FilterOp::Between(_, _) => "BETWEEN ? AND ?".to_string(),
        FilterOp::IsNull => "IS NULL".to_string(),
        FilterOp::IsNotNull => "IS NOT NULL".to_string(),
    }
}

/// 一个已解析的下推条件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Predicate {
    /// 时间过滤（Unix 毫秒，闭区间）
    Time {
        /// 起点
        start: i64,
        /// 终点
        end: i64,
    },
    /// JVM ID 过滤
    Jvm(String),
    /// Thread ID 过滤
    Thread(String),
    /// Method ID 过滤
    Method(String),
    /// Event Type 过滤
    EventType(String),
    /// Trace ID 过滤
    Trace(String),
}

impl Predicate {
    /// 维度标签。
    pub const fn kind(&self) -> PredicateKind {
        match self {
            Predicate::Time { .. } => PredicateKind::Time,
            Predicate::Jvm(_) => PredicateKind::Jvm,
            Predicate::Thread(_) => PredicateKind::Thread,
            Predicate::Method(_) => PredicateKind::Method,
            Predicate::EventType(_) => PredicateKind::EventType,
            Predicate::Trace(_) => PredicateKind::Trace,
        }
    }

    /// 翻译成落地表的列条件；列名为 `None` 时返回 `None`（由调用方决定报错）。
    pub fn to_filter(&self, schema: &TargetSchema) -> Option<Vec<ColumnFilter>> {
        schema.column_for(self.kind())?;
        let filters = match self {
            Predicate::Time { start, end } => {
                let (start_column, end_column, _) = schema.time?;
                // 区间谓词必须横跨「起点」与「终点」：只卡起点会漏掉那些
                // 在窗口之前就已经开始、窗口之内才结束的长事件。
                vec![
                    ColumnFilter {
                        column: end_column.to_string(),
                        op: FilterOp::Gte(jpa_storage::FieldValue::Integer(*start)),
                    },
                    ColumnFilter {
                        column: start_column.to_string(),
                        op: FilterOp::Lte(jpa_storage::FieldValue::Integer(*end)),
                    },
                ]
            }
            Predicate::Jvm(id)
            | Predicate::Thread(id)
            | Predicate::Method(id)
            | Predicate::Trace(id) => {
                vec![ColumnFilter::text(
                    schema.column_for(self.kind())?,
                    id.clone(),
                )]
            }
            Predicate::EventType(value) => {
                vec![ColumnFilter::text(
                    schema.column_for(self.kind())?,
                    value.clone(),
                )]
            }
        };
        Some(filters)
    }
}

/// 一次查询请求。
#[derive(Debug, Clone)]
pub struct QueryRequest {
    /// 查询类型
    pub kind: QueryKind,
    /// 工作区隔离（§6.1：所有查询都必须带工作区）
    pub workspace_id: WorkspaceId,
    /// 下推谓词
    pub predicates: Vec<Predicate>,
    /// 额外的列条件（如 `severity = HIGH`）
    pub extra_filters: Vec<ColumnFilter>,
    /// 投影列；空表示默认列集
    pub projection: Vec<String>,
    /// 分页形态
    pub page: PageMode,
    /// 资源预算
    pub limits: QueryLimits,
    /// 自定义排序（仅 OFFSET 允许）
    pub order: Vec<SortSpec>,
}

impl QueryRequest {
    /// 新建请求：默认 OFFSET 首页 + 默认预算。
    #[must_use]
    pub fn new(kind: QueryKind, workspace_id: WorkspaceId) -> Self {
        Self {
            kind,
            workspace_id,
            predicates: Vec::new(),
            extra_filters: Vec::new(),
            projection: Vec::new(),
            page: PageMode::first_page(),
            limits: QueryLimits::default(),
            order: Vec::new(),
        }
    }

    /// §12.2 十一类查询的具名入口。
    ///
    /// 为什么给全套而不只给 `new`：`new(QueryKind::TimeRange, ws).with_time(a, b)`
    /// 这种写法允许「类型与条件不匹配」的中间态存在，而具名构造把
    /// 「哪类查询必带哪些条件」钉死在签名里，写错在编译期就暴露。
    #[must_use]
    pub fn datasets(workspace_id: WorkspaceId) -> Self {
        Self::new(QueryKind::Dataset, workspace_id)
    }

    /// 时间范围查询：必带窗口。
    #[must_use]
    pub fn time_range(workspace_id: WorkspaceId, start: i64, end: i64) -> Self {
        Self::new(QueryKind::TimeRange, workspace_id).with_time(start, end)
    }

    /// JVM 实例查询。
    #[must_use]
    pub fn jvm_instances(workspace_id: WorkspaceId) -> Self {
        Self::new(QueryKind::Jvm, workspace_id)
    }

    /// 某个 JVM 的线程查询。
    #[must_use]
    pub fn threads_of_jvm(workspace_id: WorkspaceId, jvm_id: impl Into<String>) -> Self {
        Self::new(QueryKind::Thread, workspace_id).with_jvm(jvm_id)
    }

    /// 方法查询；给定类时按类收敛。
    #[must_use]
    pub fn methods(workspace_id: WorkspaceId, class_id: Option<String>) -> Self {
        let request = Self::new(QueryKind::Method, workspace_id);
        match class_id {
            Some(class) => request.with_filter(ColumnFilter::text("class_id", class)),
            None => request,
        }
    }

    /// 调用栈查询（可按栈所属线程收敛）。
    #[must_use]
    pub fn stacks(workspace_id: WorkspaceId, thread_id: Option<String>) -> Self {
        let request = Self::new(QueryKind::Stack, workspace_id);
        match thread_id {
            Some(thread) => request.with_thread(thread),
            None => request,
        }
    }

    /// Trace 查询。
    #[must_use]
    pub fn traces(workspace_id: WorkspaceId, trace_id: Option<String>) -> Self {
        let request = Self::new(QueryKind::Trace, workspace_id);
        match trace_id {
            Some(trace) => request.with_trace(trace),
            None => request,
        }
    }

    /// 对象查询（堆/快照里的对象观测行）。
    #[must_use]
    pub fn objects(workspace_id: WorkspaceId, entity_type: impl Into<String>) -> Self {
        Self::new(QueryKind::Object, workspace_id)
            .with_filter(ColumnFilter::text("entity_type", entity_type))
    }

    /// 引用查询：结构条件（有父引用）由 [`QueryRequest::compile`] 自动带上。
    #[must_use]
    pub fn references(workspace_id: WorkspaceId) -> Self {
        Self::new(QueryKind::Reference, workspace_id)
    }

    /// Finding 查询（可按所属分析任务收敛）。
    #[must_use]
    pub fn findings(workspace_id: WorkspaceId, analysis_task_id: Option<String>) -> Self {
        let request = Self::new(QueryKind::Finding, workspace_id);
        match analysis_task_id {
            Some(task) => request.with_filter(ColumnFilter::text("analysis_task_id", task)),
            None => request,
        }
    }

    /// Evidence 查询（可按所属 Finding 收敛）。
    #[must_use]
    pub fn evidence(workspace_id: WorkspaceId, finding_id: Option<String>) -> Self {
        let request = Self::new(QueryKind::Evidence, workspace_id);
        match finding_id {
            Some(finding) => request.with_filter(ColumnFilter::text("finding_id", finding)),
            None => request,
        }
    }

    /// 加时间窗。
    #[must_use]
    pub fn with_time(mut self, start: i64, end: i64) -> Self {
        self.predicates.push(Predicate::Time { start, end });
        self
    }

    /// 加 JVM 条件。
    #[must_use]
    pub fn with_jvm(mut self, id: impl Into<String>) -> Self {
        self.predicates.push(Predicate::Jvm(id.into()));
        self
    }

    /// 加线程条件。
    #[must_use]
    pub fn with_thread(mut self, id: impl Into<String>) -> Self {
        self.predicates.push(Predicate::Thread(id.into()));
        self
    }

    /// 加方法条件。
    #[must_use]
    pub fn with_method(mut self, id: impl Into<String>) -> Self {
        self.predicates.push(Predicate::Method(id.into()));
        self
    }

    /// 加事件类型条件。
    #[must_use]
    pub fn with_event_type(mut self, value: impl Into<String>) -> Self {
        self.predicates.push(Predicate::EventType(value.into()));
        self
    }

    /// 加 Trace 条件。
    #[must_use]
    pub fn with_trace(mut self, id: impl Into<String>) -> Self {
        self.predicates.push(Predicate::Trace(id.into()));
        self
    }

    /// 加列条件。
    #[must_use]
    pub fn with_filter(mut self, filter: ColumnFilter) -> Self {
        self.extra_filters.push(filter);
        self
    }

    /// 加投影列。
    #[must_use]
    pub fn with_projection(mut self, columns: &[&str]) -> Self {
        self.projection
            .extend(columns.iter().map(|c| (*c).to_string()));
        self
    }

    /// 指定分页形态。
    #[must_use]
    pub fn with_page(mut self, page: PageMode) -> Self {
        self.page = page;
        self
    }

    /// 指定排序（只有 OFFSET 会用得上）。
    #[must_use]
    pub fn with_order(mut self, sort: SortSpec) -> Self {
        self.order.push(sort);
        self
    }

    /// 指定预算。
    #[must_use]
    pub fn with_limits(mut self, limits: QueryLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 目标表目录。
    #[must_use]
    pub fn schema(&self) -> TargetSchema {
        TargetSchema::of(self.kind)
    }

    /// 校验：谓词支持性 + 时间窗自洽 + 分页形态与排序的兼容性 + 预算合法性。
    ///
    /// 返回的每条错误都点名是哪一个谓词、哪张表，因为「查询被拒但不知道拒在哪」
    /// 会让人去改本来正确的条件。
    pub fn validate(&self) -> Result<(), QueryError> {
        let schema = self.schema();
        // 同一维度出现两次不是一个「更严的条 件」，而是两个可能互相矛盾的条件：
        // 保留哪个、AND 还是 OR，任何一种解释都不会好于直接报错。
        let mut seen: Vec<PredicateKind> = Vec::new();
        for predicate in &self.predicates {
            let kind = predicate.kind();
            if seen.contains(&kind) {
                return Err(QueryError::DuplicatePredicate(kind));
            }
            seen.push(kind);
            if schema.column_for(kind).is_none() {
                return Err(QueryError::UnsupportedPredicate {
                    kind: self.kind,
                    table: schema.table,
                    predicate: kind,
                });
            }
            if let Predicate::Time { start, end } = predicate {
                if start > end {
                    return Err(QueryError::InvertedWindow {
                        start: *start,
                        end: *end,
                    });
                }
            }
        }
        // KEYSET / STREAMING 的推进键固定为 rowid，此时自定义排序会让
        // 「游标按 A 推进、结果按 B 排序」，必须拒绝而不是悄悄丢掉排序。
        if !matches!(self.page, PageMode::Offset { .. }) && !self.order.is_empty() {
            return Err(QueryError::OrderOnCursorPage {
                mode: self.page.label(),
                column: self.order[0].column.clone(),
            });
        }
        self.limits
            .validate()
            .map_err(|error| QueryError::InvalidLimits(error.to_string()))?;
        Ok(())
    }

    /// 编译成存储层查询：工作区隔离 + 下推谓词 + 结构条件 + 排序。
    ///
    /// 分页字段留空由 [`crate::service::QueryService`] 交给 `Paginator` 填，
    /// 本层不自己算 `OFFSET`，否则两处口径迟早会分叉。
    pub fn compile(&self) -> Result<CompiledQuery, QueryError> {
        self.validate()?;
        let schema = self.schema();
        let mut applied: Vec<PushdownEntry> = Vec::new();
        let mut query = EntityQuery::new(schema.table).with_filter(ColumnFilter::text(
            "workspace_id",
            self.workspace_id.to_string(),
        ));
        for predicate in &self.predicates {
            let filters = predicate
                .to_filter(&schema)
                .ok_or(QueryError::UnsupportedPredicate {
                    kind: self.kind,
                    table: schema.table,
                    predicate: predicate.kind(),
                })?;
            for filter in filters {
                applied.push(PushdownEntry {
                    predicate: predicate.kind(),
                    column: filter.column.clone(),
                    op: op_text(&filter.op),
                });
                query = query.with_filter(filter);
            }
        }
        if let Some((column, _)) = schema.structural {
            query = query.with_filter(ColumnFilter {
                column: column.to_string(),
                op: FilterOp::IsNotNull,
            });
            applied.push(PushdownEntry {
                predicate: PredicateKind::Time,
                column: column.to_string(),
                op: op_text(&FilterOp::IsNotNull).to_string(),
            });
        }
        for filter in &self.extra_filters {
            query = query.with_filter(filter.clone());
        }
        if !self.projection.is_empty() {
            query.projection = self.projection.clone();
        }
        match &self.page {
            PageMode::Offset { .. } => {
                for sort in &self.order {
                    query = query.with_sort(sort.clone());
                }
            }
            _ => {
                query = query.with_sort(SortSpec::asc(schema.key_column()));
            }
        }
        Ok(CompiledQuery {
            query,
            applied,
            schema,
        })
    }
}

/// 一条已生效的下推。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushdownEntry {
    /// 谓词维度
    pub predicate: PredicateKind,
    /// 落到的列
    pub column: String,
    /// 算子描述
    pub op: String,
}

/// 编译产物。
#[derive(Debug, Clone)]
pub struct CompiledQuery {
    /// 可直接交给存储层的查询
    pub query: EntityQuery,
    /// 生效的下推清单（§12.3 的可观测证据）
    pub applied: Vec<PushdownEntry>,
    /// 目标表目录
    pub schema: TargetSchema,
}

/// 请求层面的错误（与 [`crate::service::QueryError`] 同一枚举，避免两套错误码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    /// 该查询类型不支持这个谓词
    UnsupportedPredicate {
        /// 查询类型
        kind: QueryKind,
        /// 落地表
        table: &'static str,
        /// 不支持的谓词
        predicate: PredicateKind,
    },
    /// 时间窗起晚于止
    InvertedWindow {
        /// 起点
        start: i64,
        /// 终点
        end: i64,
    },
    /// 同一维度重复给出谓词
    DuplicatePredicate(PredicateKind),
    /// 游标分页上给了自定义排序
    OrderOnCursorPage {
        /// 分页形态
        mode: &'static str,
        /// 冲突列
        column: String,
    },
    /// 预算配置非法
    InvalidLimits(String),
}

impl QueryError {
    /// 转成 kernel 错误（统一走 CLI/Desktop 的退出码路径）。
    pub fn into_error(self, operation: &str) -> jpa_kernel::JpaError {
        let summary = self.to_string();
        jpa_kernel::JpaError::invalid_input(summary)
            .with_operation(format!("query.{operation}"))
            .with_module("jpa-query")
    }
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::UnsupportedPredicate {
                kind,
                table,
                predicate,
            } => write!(
                f,
                "{} 查询落在表 {table}，该表没有 {} 下推列——条件无法生效，拒绝执行而不是忽略",
                kind.label(),
                predicate.label()
            ),
            QueryError::InvertedWindow { start, end } => {
                write!(f, "时间窗非法：起点 {start} 晚于终点 {end}")
            }
            QueryError::DuplicatePredicate(predicate) => write!(
                f,
                "{} 条件重复给出：同一维度写两个值时，保留哪个都是猜",
                predicate.label()
            ),
            QueryError::OrderOnCursorPage { mode, column } => write!(
                f,
                "{mode} 分页固定按 rowid 推进，不能同时按 {column} 排序：请改用 OFFSET 分页"
            ),
            QueryError::InvalidLimits(text) => write!(f, "查询预算非法: {text}"),
        }
    }
}

impl std::error::Error for QueryError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(kind: QueryKind) -> QueryRequest {
        QueryRequest::new(kind, WorkspaceId::new())
    }

    #[test]
    fn eleven_query_kinds_are_all_distinct_and_mapped() {
        assert_eq!(QueryKind::ALL.len(), QueryKind::SPEC_LEN);
        let tables: Vec<&str> = QueryKind::ALL.iter().map(|k| k.table()).collect();
        // Object 与 Reference 刻意同表（observation），其余必须各不相同
        assert_eq!(tables.len(), 11);
        let unique: std::collections::BTreeSet<&str> = tables.iter().copied().collect();
        assert_eq!(
            unique.len(),
            10,
            "除 observation 外不应再有同表: {tables:?}"
        );
        for kind in QueryKind::ALL {
            assert_eq!(TargetSchema::of(kind).kind, kind);
            assert_eq!(TargetSchema::of(kind).table, kind.table());
        }
    }

    #[test]
    fn six_pushdown_dimensions_are_named_per_spec() {
        assert_eq!(PredicateKind::ALL.len(), 6);
        assert_eq!(
            PredicateKind::ALL.map(PredicateKind::label),
            [
                "TIME",
                "JVM_ID",
                "THREAD_ID",
                "METHOD_ID",
                "EVENT_TYPE",
                "TRACE_ID"
            ]
        );
        // §12.3 的六类在事件表上必须全部可用，否则「减少无效扫描」就是一句空话
        let events = TargetSchema::of(QueryKind::TimeRange);
        for kind in PredicateKind::ALL {
            assert!(
                events.column_for(kind).is_some(),
                "event_record 缺 {} 下推列",
                kind.label()
            );
        }
    }

    #[test]
    fn unsupported_predicate_is_rejected_not_ignored() {
        let error = request(QueryKind::Finding)
            .with_thread("t-1")
            .validate()
            .expect_err("finding 表没有线程列");
        assert!(
            matches!(
                error,
                QueryError::UnsupportedPredicate {
                    predicate: PredicateKind::Thread,
                    ..
                }
            ),
            "{error}"
        );
        assert!(error.to_string().contains("拒绝执行"), "{error}");
    }

    #[test]
    fn time_window_must_be_self_consistent() {
        assert!(matches!(
            request(QueryKind::TimeRange).with_time(200, 100).validate(),
            Err(QueryError::InvertedWindow { .. })
        ));
        assert!(request(QueryKind::TimeRange)
            .with_time(100, 200)
            .validate()
            .is_ok());
    }

    #[test]
    fn cursor_pages_refuse_custom_order() {
        let error = request(QueryKind::TimeRange)
            .with_page(PageMode::Keyset {
                cursor: None,
                page_size: 100,
            })
            .with_order(SortSpec::desc("duration_ns"))
            .validate()
            .expect_err("游标分页不能同时自定义排序");
        assert!(
            matches!(error, QueryError::OrderOnCursorPage { .. }),
            "{error}"
        );
    }

    #[test]
    fn compile_always_isolates_by_workspace_and_orders_by_rowid() {
        let compiled = request(QueryKind::Thread)
            .with_page(PageMode::Streaming { batch_size: 500 })
            .compile()
            .expect("编译");
        let workspace_filter = compiled
            .query
            .filters
            .iter()
            .find(|f| f.column == "workspace_id")
            .expect("必须带工作区隔离");
        assert_eq!(op_text(&workspace_filter.op), "= ?");
        assert_eq!(compiled.query.order.len(), 1);
        assert_eq!(compiled.query.order[0].column, "rowid");
    }

    #[test]
    fn time_window_expands_to_both_bounds() {
        let compiled = request(QueryKind::TimeRange)
            .with_time(1_000, 2_000)
            .compile()
            .expect("编译");
        let columns: Vec<&str> = compiled
            .applied
            .iter()
            .filter(|entry| entry.predicate == PredicateKind::Time)
            .map(|entry| entry.column.as_str())
            .collect();
        assert_eq!(
            columns,
            vec!["end_time", "event_time"],
            "区间谓词要横跨两端"
        );
    }

    #[test]
    fn reference_query_carries_its_structural_condition() {
        let compiled = request(QueryKind::Reference).compile().expect("编译");
        assert_eq!(compiled.schema.table, "observation");
        assert!(
            compiled
                .query
                .filters
                .iter()
                .any(|filter| filter.column == "parent_refs_json"),
            "Reference 必须只取有父引用的观测行"
        );
        // Object 与 Reference 同表但不同条件
        let objects = request(QueryKind::Object).compile().expect("编译");
        assert!(!objects
            .query
            .filters
            .iter()
            .any(|filter| filter.column == "parent_refs_json"));
    }
}
