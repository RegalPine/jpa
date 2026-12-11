//! §12 查询编排（WP-P2-011 的收口）。
//!
//! ## 编排顺序是有讲究的
//!
//! ```text
//! 并发名额 → 请求校验/编译 → 分页取数（每轮扣预算）→ 下推证据归集 → 回溯定位
//! ```
//!
//! 并发名额必须**最先**拿：如果先做完昂贵的扫描再发现没有名额，等于一边宣称
//! 「有并发限制」一边把资源花光。请求校验在拿名额之后，是因为非法请求不该占用
//! 名额——但它仍然在取数之前，越界的预算不会进 SQL。
//!
//! ## 部分结果与完整结果必须可区分
//!
//! [`QueryOutcome::status`] 是 `Complete` 还是 `Limited`，决定了这份结果能不能
//! 拿去支撑一个结论。所以本层还额外产出 [`LimitAudit`]：六项限制里**哪几项真的
//! 被执行了**。元数据表路径拿不到「扫描字节数」，硬要记账只能靠行数 × 猜测行宽，
//! 那会给一个没有依据的通过结论——如实登记为 `unenforced` 才是正确的做法。

use std::sync::Arc;

use jpa_data_access::{KeysetCursor, PageMode, Paginator, RecordLocation, SessionRepository};
use jpa_kernel::{DatasetId, JpaError};
use jpa_storage::{ColumnFilter, EntityRow, FilterOp, Storage};

use crate::limits::{
    Budget, BudgetUsage, CancelToken, ConcurrencyBudget, LimitAudit, LimitKind, MemoryCheck,
    QueryLimits, QueryStatus,
};
use crate::reader::{DataReader, DatasetReadMetadata, LookupRequest, ScanRequest, StorageReader};
use crate::request::{CompiledQuery, QueryKind, QueryRequest, TimeSemantics};

/// 一次扫描的下推证据（§12.3 的唯一可断言形式）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushdownEvidence {
    /// 生效的下推清单
    pub applied: Vec<String>,
    /// 参与扫描的文件数
    pub files_scanned: usize,
    /// 总块数
    pub blocks_total: u32,
    /// 实际解码块数
    pub blocks_decoded: u32,
    /// 被跳过的块数
    pub blocks_skipped: u32,
    /// 存储侧声明的记录数（未过滤，与命中数对比可看出过滤强度）
    pub records_in_store: u64,
}

impl PushdownEvidence {
    /// 跳过比例（千分比）。
    #[must_use]
    pub fn skip_permille(&self) -> u32 {
        if self.blocks_total == 0 {
            return 0;
        }
        let permille = self.blocks_skipped as u64 * 1_000 / self.blocks_total as u64;
        u32::try_from(permille).unwrap_or(u32::MAX)
    }

    /// 下推是否确实发生（有块可跳且真的跳了）。
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.blocks_total > 0 && self.blocks_skipped > 0
    }
}

/// 一条结果的回溯定位（DoD-2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultLocator {
    /// 结果行的主键
    pub row_id: String,
    /// 定位串：`file/asset + byte range + event index`
    pub locator: String,
}

/// 一次查询的完整产出。
#[derive(Debug, Clone)]
pub struct QueryOutcome {
    /// 查询类型
    pub kind: QueryKind,
    /// 命中行
    pub rows: Vec<EntityRow>,
    /// 终态：完整或被截断
    pub status: QueryStatus,
    /// 用量快照
    pub usage: BudgetUsage,
    /// 内存限制的结论（三态）
    pub memory: MemoryCheck,
    /// 六项限制的执行情况审计
    pub audit: LimitAudit,
    /// 分页形态标签
    pub mode: &'static str,
    /// 是否还有下一批
    pub has_more: bool,
    /// 推进后的游标（KEYSET）
    pub cursor: Option<KeysetCursor>,
    /// 存储侧总数（OFFSET 路径给出）
    pub total: Option<u64>,
    /// 下推证据
    pub pushdown: PushdownEvidence,
    /// 每条结果的回溯定位
    pub locators: Vec<ResultLocator>,
    /// 无法回溯到文件定位的行数（必须显式暴露，不能假装全都可回溯）
    pub unresolved_locators: usize,
    /// 本次查询涉及的时间列语义（带时间窗时给出）
    pub time_semantics: Option<TimeSemantics>,
    /// 实际往返存储的次数
    pub round_trips: u32,
}

impl QueryOutcome {
    /// 行数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// 是否空结果。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 是否为部分结果（预算截断即部分）。
    #[must_use]
    pub fn is_partial(&self) -> bool {
        self.status.is_limited()
    }

    /// 每行是否都拿到了定位。
    #[must_use]
    pub fn all_rows_traceable(&self) -> bool {
        self.unresolved_locators == 0 && self.locators.len() == self.rows.len()
    }

    /// 一行摘要，供报告与 CLI。
    pub fn summary(&self) -> String {
        format!(
            "{} 查询: {} 行, {}, 往返 {} 次, 定位 {}/{}",
            self.kind.label(),
            self.rows.len(),
            self.status.describe(),
            self.round_trips,
            self.locators.len(),
            self.rows.len()
        )
    }
}

/// 列式扫描的产出。
#[derive(Debug, Clone)]
pub struct ScanOutcome {
    /// 命中行
    pub rows: Vec<EntityRow>,
    /// 终态
    pub status: QueryStatus,
    /// 用量
    pub usage: BudgetUsage,
    /// 内存结论
    pub memory: MemoryCheck,
    /// 六项限制执行情况
    pub audit: LimitAudit,
    /// 下推证据
    pub pushdown: PushdownEvidence,
    /// 读过的文件清单（可回溯到磁盘实体）
    pub files: Vec<String>,
}

/// 统一查询服务。
#[derive(Debug)]
pub struct QueryService {
    reader: Arc<dyn DataReader>,
    storage: Storage,
    paginator: Paginator,
    sessions: SessionRepository,
    limits: QueryLimits,
    concurrency: Arc<ConcurrencyBudget>,
}

impl QueryService {
    /// 用已打开的工作区装配服务。
    #[must_use]
    pub fn new(storage: Storage, limits: QueryLimits) -> Self {
        let concurrency = Arc::new(ConcurrencyBudget::from_limits(&limits));
        Self {
            reader: Arc::new(StorageReader::new(storage.clone())),
            storage: storage.clone(),
            paginator: Paginator::new(storage.clone()),
            sessions: SessionRepository::new(storage),
            limits,
            concurrency,
        }
    }

    /// 默认预算。
    #[must_use]
    pub const fn limits(&self) -> &QueryLimits {
        &self.limits
    }

    /// 并发额度观测（测试用 `peak()`/`rejected()` 证明限制真的起作用）。
    #[must_use]
    pub fn concurrency(&self) -> &ConcurrencyBudget {
        &self.concurrency
    }

    /// 共享同一份并发额度的克隆体（多入口共用一个预算）。
    #[must_use]
    pub fn try_clone(&self) -> Self {
        Self {
            reader: Arc::clone(&self.reader),
            storage: self.storage.clone(),
            paginator: self.paginator.clone(),
            sessions: self.sessions.clone(),
            limits: self.limits.clone(),
            concurrency: Arc::clone(&self.concurrency),
        }
    }

    /// 数据集元信息（§12.1）。
    pub fn dataset_metadata(&self, dataset_id: DatasetId) -> Result<DatasetReadMetadata, JpaError> {
        self.reader.metadata(dataset_id)
    }

    /// 单条取回（§12.1）。
    pub fn lookup(
        &self,
        request: &LookupRequest,
    ) -> Result<Option<crate::reader::FoundRecord>, JpaError> {
        self.reader.lookup(request)
    }

    /// 取一页（交互式翻页用一次一个形态）。
    pub fn fetch_page(
        &self,
        request: &QueryRequest,
        cancel: &CancelToken,
    ) -> Result<QueryOutcome, JpaError> {
        let (compiled, _permit) = self.admit(request, cancel)?;
        let mut budget = Budget::new(request.limits.clone(), cancel.clone());
        let outcome = self
            .paginator
            .fetch(compiled.query.clone(), &request.page)?;
        let page_size = outcome.rows.len() as u64;
        let (rows, status) = match budget.admit_records(page_size) {
            Ok(allowed) => {
                let taken = allowed as usize;
                let mut rows = outcome.rows;
                // 超预算的那几行必须留在原地：它们属于下一页，被丢掉的行是漏读。
                if taken < rows.len() {
                    rows.truncate(taken);
                }
                (rows, QueryStatus::Complete)
            }
            Err(hit) => (Vec::new(), QueryStatus::Limited(hit)),
        };
        let memory = budget.check_memory();
        let audit = self.audit_for(false, &budget);
        Ok(QueryOutcome {
            locators: Vec::new(),
            unresolved_locators: 0,
            round_trips: 1,
            total: outcome.total,
            has_more: if status.is_limited() {
                true
            } else {
                outcome.has_more
            },
            cursor: outcome.cursor,
            kind: request.kind,
            rows,
            status,
            memory,
            usage: budget.usage(),
            audit,
            mode: request.page.label(),
            pushdown: PushdownEvidence {
                applied: compiled
                    .applied
                    .iter()
                    .map(|entry| format!("{}.{}", entry.column, entry.op))
                    .collect(),
                ..PushdownEvidence::default()
            },
            time_semantics: request
                .predicates
                .iter()
                .find(|p| matches!(p, crate::request::Predicate::Time { .. }))
                .and(compiled.schema.time)
                .map(|(_, _, semantics)| semantics),
        })
    }

    /// 取尽一个查询：按形态推进直到没有下一批或撞上预算。
    ///
    /// 这是 §12.5 的主战场——`max_records` 与 `max_duration` 只有在多轮取数时才有
    /// 意义，而「不卡死」要求每一条退出路径都是**被某个具名限制拦下**的。
    pub fn drain(
        &self,
        request: &QueryRequest,
        cancel: &CancelToken,
    ) -> Result<QueryOutcome, JpaError> {
        let (compiled, _permit) = self.admit(request, cancel)?;
        let mut budget = Budget::new(request.limits.clone(), cancel.clone());
        let mut rows: Vec<EntityRow> = Vec::new();
        let mut status = QueryStatus::Complete;
        let mut round_trips = 0_u32;
        // 「还有下一批」按保守值起步：只要还没真正问过存储，就不能宣布数据已取尽
        // （首轮即撞时间预算时返回 `false` 会把截断伪装成「查完了」，调用方据此停止
        // 就是漏读）。后面的每一轮会用实际页的 `has_more` 覆写它。
        let mut has_more = true;
        let mut cursor: Option<KeysetCursor> = None;
        let mut total = None;
        let mut mode = request.page.clone();

        loop {
            // 每一轮开头先做三项外部检查：它们不需要再打一次存储。
            if let Some(hit) = budget.check_deadline() {
                status = QueryStatus::Limited(hit);
                break;
            }
            let page = self.paginator.fetch(compiled.query.clone(), &mode)?;
            round_trips += 1;
            total = total.or(page.total);
            has_more = page.has_more;
            let want = page.rows.len() as u64;
            match budget.admit_records(want) {
                Ok(allowed) => {
                    let taken = allowed as usize;
                    if taken < page.rows.len() {
                        // 被预算截断：剩下的行不属于本次结果，但游标也不能推进过它们，
                        // 否则下一页会漏读。因此状态直接定为 Limited 并停止推进。
                        rows.extend(page.rows.into_iter().take(taken));
                        status = QueryStatus::Limited(crate::limits::LimitHit::new(
                            LimitKind::Records,
                            budget.usage().records,
                            request.limits.max_records,
                        ));
                        break;
                    }
                    cursor = page.cursor.clone();
                    rows.extend(page.rows);
                }
                Err(hit) => {
                    // `admit_records` 先查时间/取消再算配额，因此这里可能是
                    // 「页已经取回、记账时才发现预算到期」。整页丢弃等于把已完成的
                    // 往返白做，而且这些行再也不会被任何一页交付（游标不推进）。
                    // 只有 Records 命中才必须留空——那几行属于下一次配额，
                    // 交付它们会突破 `max_records`。
                    let taken = match hit.kind {
                        LimitKind::Records => 0,
                        _ => want.min(
                            request
                                .limits
                                .max_records
                                .saturating_sub(budget.usage().records),
                        ) as usize,
                    };
                    if taken > 0 {
                        let whole_page = taken == page.rows.len();
                        let page_cursor = page.cursor.clone();
                        rows.extend(page.rows.into_iter().take(taken));
                        budget.account_records(taken as u64);
                        // 与 Ok 分支同一规则：游标不得推进过未交付的行，
                        // 宁可下一页重复，也不能漏读。
                        if whole_page {
                            cursor = page_cursor;
                        }
                    }
                    status = QueryStatus::Limited(hit);
                    break;
                }
            }
            if !has_more {
                break;
            }
            match &mode {
                PageMode::Offset { page, page_size } => {
                    mode = PageMode::Offset {
                        page: page + 1,
                        page_size: *page_size,
                    };
                }
                PageMode::Keyset { page_size, .. } => {
                    let Some(next) = cursor.clone() else {
                        break;
                    };
                    mode = PageMode::Keyset {
                        cursor: Some(next),
                        page_size: *page_size,
                    };
                }
                PageMode::Streaming { batch_size } => {
                    // 流式形态的推进由 KEYSET 游标承担：`RowStream` 内部就是它，
                    // 在这里复现一份偏移等于给同一个语义两个真相。
                    let Some(next) = cursor.clone() else {
                        break;
                    };
                    mode = PageMode::Keyset {
                        cursor: Some(next),
                        page_size: *batch_size,
                    };
                }
            }
        }
        let (locators, unresolved_locators) = self.attach_locators(&rows)?;
        let memory = budget.check_memory();
        let audit = self.audit_for(false, &budget);
        Ok(QueryOutcome {
            kind: request.kind,
            rows,
            status,
            usage: budget.usage(),
            memory,
            audit,
            mode: request.page.label(),
            has_more,
            cursor,
            total,
            pushdown: PushdownEvidence {
                applied: compiled
                    .applied
                    .iter()
                    .map(|entry| format!("{}.{}", entry.column, entry.op))
                    .collect(),
                ..PushdownEvidence::default()
            },
            locators,
            unresolved_locators,
            time_semantics: request
                .predicates
                .iter()
                .find(|predicate| matches!(predicate, crate::request::Predicate::Time { .. }))
                .and(compiled.schema.time)
                .map(|(_, _, semantics)| semantics),
            round_trips,
        })
    }

    /// 列式数据集扫描：按文件推进，逐文件归集下推证据与扫描量。
    pub fn scan(
        &self,
        request: &ScanRequest,
        limits: &QueryLimits,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, JpaError> {
        let mut budget = Budget::new(limits.clone(), cancel.clone());
        let mut stream = self.reader.scan(request)?;
        let mut rows: Vec<EntityRow> = Vec::new();
        let mut evidence = PushdownEvidence::default();
        let mut files: Vec<String> = Vec::new();
        let mut status = QueryStatus::Complete;
        let mut scanned_bytes = 0_u64;

        while let Some(batch) = stream.next_batch() {
            if let Some(hit) = budget.check_deadline() {
                status = QueryStatus::Limited(hit);
                break;
            }
            let batch = batch?;
            // 证据归集必须在预算判定**之前**：这一批数据已经真的从盘上读出来了，
            // 扫描量也已经计入 `usage`。先判预算就会得到「扫了 5000 字节后超限，
            // 但一个文件都没扫」这种自相矛盾的现场——而 §12.5 要的就是「跑到哪一步
            // 被停」这份证据本身。行数据仍在预算之后才交付，超限那批的行不会被返回。
            scanned_bytes = scanned_bytes.saturating_add(batch.scanned_bytes);
            evidence.files_scanned += 1;
            evidence.blocks_total += batch.blocks_total;
            evidence.blocks_decoded += batch.blocks_decoded;
            evidence.blocks_skipped += batch.blocks_skipped;
            evidence.records_in_store = evidence.records_in_store.max(batch.records_in_file);
            files.push(batch.file.clone());
            if let Err(hit) = budget.admit_scan(batch.scanned_bytes) {
                status = QueryStatus::Limited(hit);
                break;
            }
            let want = batch.rows.len() as u64;
            match budget.admit_records(want) {
                Ok(allowed) => {
                    let taken = allowed as usize;
                    if taken < batch.rows.len() {
                        rows.extend(batch.rows.into_iter().take(taken));
                        status = QueryStatus::Limited(crate::limits::LimitHit::new(
                            LimitKind::Records,
                            budget.usage().records,
                            limits.max_records,
                        ));
                        break;
                    }
                    rows.extend(batch.rows);
                }
                Err(hit) => {
                    status = QueryStatus::Limited(hit);
                    break;
                }
            }
        }
        let memory = budget.check_memory();
        let audit = audit_with(scanned_bytes, true);
        Ok(ScanOutcome {
            rows,
            status,
            usage: budget.usage(),
            memory,
            audit,
            pushdown: evidence,
            files,
        })
    }

    /// 跨数据源时间窗查询（DoD-2 的入口）：在同一窗口内取多个数据集的事件，
    /// 并把每条结果回溯到 `file + byte range / event index`。
    ///
    /// 「按数据集分开」是这条接口的语义本体，不是优化：`event_record` 没有
    /// `dataset_id` 列，一个工作区里 GD-001/002/003 的行混在同一张表上，只按
    /// 工作区 + 时间窗取数会得到三份一模一样的结果，而报告把它们当成三个数据集
    /// 各自的事件计数与分布。因此本函数按数据集登记的 `source_references` 下推
    /// `source_id IN (...)`；没登记来源的数据集直接报错而不是退化成全工作区扫描。
    pub fn cross_source_window(
        &self,
        datasets: &[DatasetId],
        start: i64,
        end: i64,
        workspace_id: jpa_kernel::WorkspaceId,
        limits: &QueryLimits,
        cancel: &CancelToken,
    ) -> Result<Vec<(DatasetId, QueryOutcome)>, JpaError> {
        if start > end {
            return Err(JpaError::invalid_input(format!(
                "跨源时间窗非法: 起点 {start} 晚于终点 {end}"
            ))
            .with_operation("query.cross_source")
            .with_module("jpa-query"));
        }
        let mut out = Vec::with_capacity(datasets.len());
        for dataset_id in datasets {
            // 先用元信息判定「这个数据集的覆盖范围与窗口是否相交」：完全不相交时
            // 根本不该发起扫描，那既省资源也让结果里能区分「没数据」与「没命中」。
            let meta = self.reader.metadata(*dataset_id)?;
            if !meta.queryable {
                return Err(JpaError::invalid_input(format!(
                    "数据集 {dataset_id} 处于 {} 态，不对外读数：{}",
                    meta.state,
                    meta.blocked_reason
                        .unwrap_or_else(|| "未给出原因".to_string())
                ))
                .with_operation("query.cross_source")
                .with_module("jpa-query"));
            }
            if !meta.covers(start, end) {
                return Err(JpaError::invalid_input(format!(
                    "数据集 {dataset_id} 的时间跨度 {:?} 与窗口 [{start}, {end}] 不相交",
                    meta.time_span
                ))
                .with_operation("query.cross_source")
                .with_module("jpa-query"));
            }
            if meta.source_references.is_empty() {
                return Err(JpaError::invalid_input(format!(
                    "数据集 {dataset_id} 没有登记来源引用，无法界定它的事件范围：\
                     不带来源条件取数会把同工作区其它数据集的行算到它头上"
                ))
                .with_operation("query.cross_source")
                .with_module("jpa-query"));
            }
            let request = QueryRequest::time_range(workspace_id, start, end)
                .with_limits(limits.clone())
                .with_filter(ColumnFilter {
                    column: "source_id".to_string(),
                    op: FilterOp::In(
                        meta.source_references
                            .iter()
                            .map(|id| jpa_storage::FieldValue::Text(id.clone()))
                            .collect(),
                    ),
                });
            out.push((*dataset_id, self.drain(&request, cancel)?));
        }
        Ok(out)
    }

    /// 拿并发名额 + 校验编译请求。
    ///
    /// 返回的 [`Permit`] 必须随查询一起持有到取数结束——只在入队校验阶段拿一下
    /// 就归还等于没限并发（`max_concurrency` 会变成报告里的装饰）。
    /// 校验失败时 `permit` 作为局部变量随 `?` 提前返回自动 Drop，不会漏光额度。
    fn admit(
        &self,
        request: &QueryRequest,
        cancel: &CancelToken,
    ) -> Result<(CompiledQuery, crate::limits::Permit<'_>), JpaError> {
        let permit = self
            .concurrency
            .try_acquire()
            .map_err(|hit| hit.into_error("admit"))?;
        let compiled = request
            .compile()
            .map_err(|error| error.into_error("execute"))?;
        cancel.check().map_err(|hit| hit.into_error("execute"))?;
        Ok((compiled, permit))
    }

    /// 元数据路径的限制审计。
    fn audit_for(&self, columnar: bool, budget: &Budget) -> LimitAudit {
        audit_with(budget.usage().scanned_bytes, columnar)
    }

    /// 为每行结果补回溯定位（DoD-2）。
    ///
    /// 只有带 `raw_record_id` 的行才能回到文件字节；解析产物里必然存在派生行
    /// （聚合、推断），因此这里返回「未解析条数」而不是让调用方以为全都能回溯。
    fn attach_locators(&self, rows: &[EntityRow]) -> Result<(Vec<ResultLocator>, usize), JpaError> {
        let mut locators = Vec::new();
        let mut unresolved = 0_usize;
        for row in rows {
            let raw_id = row.text("raw_record_id").filter(|text| !text.is_empty());
            let Some(raw_id) = raw_id else {
                unresolved += 1;
                continue;
            };
            let located = self
                .storage
                .metadata()
                .get("raw_record_index", raw_id)
                .map_err(|error| JpaError::storage_failure(error.to_string()))?;
            match located.as_ref().and_then(location_from_row) {
                Some(location) => locators.push(ResultLocator {
                    row_id: row.id().unwrap_or(raw_id).to_string(),
                    locator: location.locator(),
                }),
                None => unresolved += 1,
            }
        }
        Ok((locators, unresolved))
    }

    /// 按事件序号回溯（DoD-2 的反向入口：给资产 + 序号 → 文件字节区间）。
    pub fn locate_event(
        &self,
        asset_id: &str,
        event_index: u64,
    ) -> Result<Option<RecordLocation>, JpaError> {
        self.sessions.locate(asset_id, event_index)
    }
}

/// 六项限制的执行审计。
///
/// `unenforced` 不是「实现没做完」的遮羞布，而是**给报告的硬事实**：元数据路径
/// 没有可实测的扫描字节数，把它记成「已执行且通过」等于伪造证据。
fn audit_with(scanned_bytes: u64, columnar: bool) -> LimitAudit {
    let mut enforced = vec![
        LimitKind::Records,
        LimitKind::Elapsed,
        LimitKind::Memory,
        LimitKind::Concurrency,
        LimitKind::Cancelled,
    ];
    let mut unenforced = Vec::new();
    if columnar || scanned_bytes > 0 {
        enforced.push(LimitKind::ScannedBytes);
    } else {
        unenforced.push(crate::limits::UnenforcedLimit {
            kind: LimitKind::ScannedBytes,
            reason: "元数据表路径没有可实测的扫描字节数，只有列式路径能给".to_string(),
        });
    }
    enforced.sort_by_key(|kind| *kind as u8);
    LimitAudit {
        enforced,
        unenforced,
    }
}

/// `raw_record_index` 行 → 回溯定位。
///
/// `data-access::RecordLocation::from_row` 是仓储内部方法（私有），本层不要求它
/// 开放该入口：列名已按 JPA-07-005 §25.2 固定，在此重复一次映射的成本远低于打破
/// `data-access` 的封装边界。任一必需列缺失或为负就返回 `None`，由调用方计入
/// 「未解析条数」而不是编造一个偏移量。
fn location_from_row(row: &jpa_storage::EntityRow) -> Option<RecordLocation> {
    let unsigned = |column: &str| {
        row.integer(column)
            .filter(|value| *value >= 0)
            .map(|value| value as u64)
    };
    Some(RecordLocation {
        asset_id: row.text("asset_id")?.to_string(),
        record_offset: unsigned("record_offset")?,
        record_length: unsigned("record_length")?,
        record_type: row.text("record_type")?.to_string(),
        event_index: unsigned("event_index"),
        line_number: unsigned("line_number"),
        chunk_id: row.text("chunk_id").map(str::to_string),
    })
}
