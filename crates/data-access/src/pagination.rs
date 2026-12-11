//! 分页三形态（JPA-07-005 §12.4；JPA-09-003 §4.3.2「分页」；WP-P2-010/011 共用）。
//!
//! ## 为什么 `OFFSET` 不能是唯一形态
//!
//! §12.4 给了三种分页并明确「大数据集优先后两者」。原因不是性能玄学，而是两条
//! 可验证的事实：
//!
//! 1. `OFFSET n` 要求 SQLite 先扫过并丢弃 n 行，翻到第 500 页的成本是第 1 页的
//!    500 倍；`crates/storage` 的 `MAX_PAGE_SIZE = 5000` 只约束单页大小，不约束页号。
//! 2. 更致命的是**一致性**：导入仍在进行时，`OFFSET` 分页会在两次取页之间看到
//!    集合变化，同一行可能重复出现或永远取不到。`KEYSET` 以「上一页最后一行的
//!    排序键」为界，只要键单调就不会重复。
//!
//! ## `KEYSET` 的前置条件（本层强制，而不是文档里提醒）
//!
//! 存储层的 [`ColumnFilter`] 只有 AND 合取，没有 OR。因此复合游标
//! `(sort_col > v) OR (sort_col = v AND id > last_id)` **无法表达**。本层的
//! keyset 因此要求排序列是**整数且唯一推进**（时间戳毫秒、序号、字节偏移都满足），
//! 用 `col >= last + 1` 推进；不满足时返回错误而不是静默退化成 offset——
//! 退化的后果是「UI 以为在翻页、实际在重复读」，属于虚假精确。
//!
//! `STREAMING` 不返回页，而是返回批迭代器：解析与导出这类「过一遍就走、不该把
//! 全量留在内存」的路径用它。

use jpa_kernel::{JpaError, PageRequest, MAX_PAGE_SIZE};
use jpa_storage::{ColumnFilter, EntityQuery, EntityRow, FieldValue, SortSpec, Storage};

use crate::dataset_repository::storage_error;

/// 单批默认行数（与 kernel 默认页大小同源，避免两层各写一个「200」）。
pub const DEFAULT_BATCH_ROWS: u32 = jpa_kernel::DEFAULT_PAGE_SIZE;

/// 三种分页形态（§12.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageMode {
    /// 页号分页：适合「跳到第 N 页」的交互，不适合深翻
    Offset {
        /// 页号，从 1 起
        page: u32,
        /// 页大小
        page_size: u32,
    },
    /// 游标分页：适合无限下拉与导出，要求整数排序键
    Keyset {
        /// 游标；`None` 表示第一屏
        cursor: Option<KeysetCursor>,
        /// 每批行数
        page_size: u32,
    },
    /// 流式分批：适合解析与报告生成等一次性全量遍历
    Streaming {
        /// 每批行数
        batch_size: u32,
    },
}

impl PageMode {
    /// 默认形态：首页 offset 分页。
    #[must_use]
    pub fn first_page() -> Self {
        PageMode::Offset {
            page: 1,
            page_size: DEFAULT_BATCH_ROWS,
        }
    }

    /// 该形态要求查询带哪个整数排序列（`KEYSET` 必须带，其余不强制）。
    #[must_use]
    pub fn required_keyset_column(&self) -> Option<&str> {
        match self {
            PageMode::Keyset { cursor, .. } => cursor.as_ref().map(|c| c.column.as_str()),
            _ => None,
        }
    }

    /// 换算成底层 `PageRequest`（三种形态在存储层都表现为「第几页 × 页大小」）。
    pub fn to_request(&self) -> Result<PageRequest, JpaError> {
        let (page, page_size) = match self {
            PageMode::Offset { page, page_size } => (*page, *page_size),
            PageMode::Keyset { cursor, page_size } => {
                if cursor.is_some() {
                    return Err(JpaError::invalid_input(
                        "KEYSET 分页不应换算成偏移请求，请改用 apply_keyset()",
                    )
                    .with_operation("data-access.pagination.to_request")
                    .with_module("jpa-data-access"));
                }
                (1, *page_size)
            }
            PageMode::Streaming { batch_size } => (1, *batch_size),
        };
        PageRequest::new(page, page_size).map_err(|error| {
            JpaError::invalid_input(format!("分页参数非法: {error}"))
                .with_operation("data-access.pagination.to_request")
                .with_module("jpa-data-access")
        })
    }

    /// 形态标签（可观测性与错误信息用）。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            PageMode::Offset { .. } => "OFFSET",
            PageMode::Keyset { .. } => "KEYSET",
            PageMode::Streaming { .. } => "STREAMING",
        }
    }
}

/// Keyset 游标：上一页最后一行的整数排序键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysetCursor {
    /// 排序列名（必须是整数列）
    pub column: String,
    /// 上一页最后一行的键值
    pub last_value: i64,
}

impl KeysetCursor {
    /// 由一批行推进游标；空批返回 `None`（表示已到末尾）。
    ///
    /// 取的是**最后一行**而不是最大值：调用方必须按同一列升序排序，否则游标会
    /// 把未读区间跳过去。这里不重排数据，因为重排等于替调用方掩盖排序 bug。
    pub fn advance(column: &str, rows: &[EntityRow]) -> Option<Self> {
        rows.last()
            .and_then(|row| row.integer(column))
            .map(|last_value| Self {
                column: column.to_string(),
                last_value,
            })
    }

    /// 下一页的过滤条件：`column >= last + 1`。
    ///
    /// `i64::MAX` 时不再推进（再加会溢出成负数，把全表重新扫一遍），返回 `None`
    /// 让调用方按「已到末尾」处理。
    #[must_use]
    pub fn next_filter(&self) -> Option<ColumnFilter> {
        let next = self.last_value.checked_add(1)?;
        Some(ColumnFilter {
            column: self.column.clone(),
            op: jpa_storage::FilterOp::Gte(FieldValue::Integer(next)),
        })
    }
}

/// 一次分页取数的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct PageOutcome {
    /// 取回的行
    pub rows: Vec<EntityRow>,
    /// 使用的形态
    pub mode: &'static str,
    /// 是否还有下一批
    pub has_more: bool,
    /// 推进后的游标（仅 KEYSET）
    pub cursor: Option<KeysetCursor>,
    /// 总行数（仅 OFFSET 且存储层给出时可用）
    pub total: Option<u64>,
    /// 是否因超过 `MAX_PAGE_SIZE` 被截断
    pub truncated: bool,
}

impl PageOutcome {
    /// 行数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// 是否为空批。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// 分页取数器。
#[derive(Debug, Clone)]
pub struct Paginator {
    storage: Storage,
}

impl Paginator {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 按形态取一批行。
    ///
    /// `query` 是调用方拼好的基础查询（表 + 条件 + 排序）；本函数只负责加分页
    /// 条件与换算游标，不替调用方决定过滤什么。
    pub fn fetch(&self, mut query: EntityQuery, mode: &PageMode) -> Result<PageOutcome, JpaError> {
        let mut cursor_filter = None;
        // 推进列在这里定死，后面产出游标时复用同一个值：两处各算一次是
        // 「游标列与排序列不一致却仍照常推进」这类静默错读的根源。
        let mut keyset_column: Option<String> = None;
        let request = match mode {
            PageMode::Keyset { cursor, page_size } => {
                // 推进列只能来自查询的排序列。首屏没有游标时同样要它，
                // 否则第一页产出的游标无从确定按哪列推进。
                let order_column = query
                    .order
                    .first()
                    .map(|sort| sort.column.clone())
                    .ok_or_else(|| {
                        JpaError::invalid_input(format!(
                            "表 {} 的 KEYSET 分页需要排序键：查询未带 order",
                            query.table
                        ))
                        .with_operation("data-access.pagination.fetch")
                        .with_module("jpa-data-access")
                    })?;
                if let Some(last) = cursor {
                    // 游标自带列名 ≠ 排序列时，下一页的 WHERE 作用在 A 列、
                    // 结果却按 B 列排序——表现为既不重读也不漏读的「看起来是对的」错数据。
                    if last.column != order_column {
                        return Err(JpaError::invalid_input(format!(
                            "游标按 {} 推进，本次查询却按 {order_column} 排序——两者不一致会漏读或重读",
                            last.column
                        ))
                        .with_operation("data-access.pagination.fetch")
                        .with_module("jpa-data-access"));
                    }
                    cursor_filter = last.next_filter();
                }
                keyset_column = Some(order_column);
                PageRequest::new(1, *page_size).map_err(|error| {
                    JpaError::invalid_input(format!("分页参数非法: {error}"))
                        .with_operation("data-access.pagination.fetch")
                        .with_module("jpa-data-access")
                })?
            }
            other => other.to_request()?,
        };
        if let Some(filter) = cursor_filter {
            query.filters.push(filter);
        }
        query.page = request;
        let page = self
            .storage
            .metadata()
            .query(&query)
            .map_err(|error| storage_error("pagination.fetch", &error))?;
        let cursor = match mode {
            PageMode::Keyset { .. } => keyset_column
                .as_deref()
                .and_then(|column| KeysetCursor::advance(column, &page.items)),
            _ => None,
        };
        Ok(PageOutcome {
            truncated: page.items.len() as u32 >= request.page_size && page.has_more,
            rows: page.items,
            mode: mode.label(),
            has_more: page.has_more,
            cursor,
            total: page.total,
        })
    }

    /// 建一条按整数列升序的基础查询（KEYSET 的常用起点）。
    pub fn query(table: &str, order_column: &str) -> EntityQuery {
        EntityQuery::new(table).with_sort(SortSpec::asc(order_column))
    }

    /// 流式遍历：返回按批拉取的迭代器，`move` 后即可 `for batch in stream { … }`。
    pub fn stream(&self, query: EntityQuery, batch_size: u32) -> Result<RowStream, JpaError> {
        let order_column = query
            .order
            .first()
            .map(|s| s.column.clone())
            .ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "表 {} 的流式遍历必须带排序键，否则批次之间无一致性保证",
                    query.table
                ))
                .with_operation("data-access.pagination.stream")
                .with_module("jpa-data-access")
            })?;
        if batch_size == 0 || batch_size > MAX_PAGE_SIZE {
            return Err(JpaError::invalid_input(format!(
                "批量大小必须在 1..={MAX_PAGE_SIZE}，收到 {batch_size}"
            ))
            .with_operation("data-access.pagination.stream")
            .with_module("jpa-data-access"));
        }
        Ok(RowStream {
            paginator: self.clone(),
            query,
            batch_size,
            order_column,
            cursor: None,
            done: false,
        })
    }
}

/// KEYSET 驱动的批迭代器（§12.4 的 STREAMING 形态实现）。
///
/// 迭代结束有两种情况，都表现为 `None`：取到空批，或某批不足一页。刻意**不**区分
/// 「没有更多」与「查询出错」——出错时迭代器直接不产出而把错误上抛，见 `next`。
#[derive(Debug)]
pub struct RowStream {
    paginator: Paginator,
    query: EntityQuery,
    batch_size: u32,
    order_column: String,
    cursor: Option<KeysetCursor>,
    done: bool,
}

impl RowStream {
    /// 已推进到的游标（诊断用）。
    #[must_use]
    pub fn cursor(&self) -> Option<KeysetCursor> {
        self.cursor.clone()
    }

    /// 取下一批；`None` 表示结束。
    pub fn next_batch(&mut self) -> Result<Option<Vec<EntityRow>>, JpaError> {
        if self.done {
            return Ok(None);
        }
        let mode = PageMode::Keyset {
            cursor: self.cursor.clone(),
            page_size: self.batch_size,
        };
        let outcome = self.paginator.fetch(self.query.clone(), &mode)?;
        if outcome.rows.is_empty() {
            self.done = true;
            return Ok(None);
        }
        self.cursor = Some(KeysetCursor {
            column: self.order_column.clone(),
            last_value: outcome.cursor.map(|c| c.last_value).ok_or_else(|| {
                JpaError::corrupted_data(format!(
                    "排序列 {} 不是整数列，无法用 KEYSET 推进游标",
                    self.order_column
                ))
                .with_operation("data-access.pagination.stream")
                .with_module("jpa-data-access")
            })?,
        });
        if outcome.rows.len() < self.batch_size as usize {
            self.done = true;
        }
        Ok(Some(outcome.rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_report_their_shape_and_page_size() {
        assert_eq!(PageMode::first_page().label(), "OFFSET");
        let keyset = PageMode::Keyset {
            cursor: Some(KeysetCursor {
                column: "created_at".to_string(),
                last_value: 9,
            }),
            page_size: 10,
        };
        assert_eq!(keyset.required_keyset_column(), Some("created_at"));
        // KEYSET 首屏可以换算，非首屏不行
        assert!(PageMode::Keyset {
            cursor: None,
            page_size: 10
        }
        .to_request()
        .is_ok());
        assert!(keyset.to_request().is_err());
    }

    #[test]
    fn cursor_advances_from_last_row_and_survives_boundary() {
        let row = |value: i64| {
            let mut row = EntityRow::new("event_record", format!("r{value}"));
            row.set("created_at", FieldValue::Integer(value));
            row
        };
        let rows = vec![row(5), row(7), row(6)];
        // 取最后一行而不是最大值：排序由调用方负责
        let cursor = KeysetCursor::advance("created_at", &rows).expect("非空批应产出游标");
        assert_eq!(cursor.last_value, 6);
        assert_eq!(
            cursor.next_filter().map(|f| f.column),
            Some("created_at".to_string())
        );
        assert!(KeysetCursor::advance("missing", &rows).is_none());
        assert!(KeysetCursor::advance("created_at", &[]).is_none());
        // i64::MAX 不再 +1，避免溢出后重扫全表
        let top = KeysetCursor {
            column: "created_at".to_string(),
            last_value: i64::MAX,
        };
        assert!(top.next_filter().is_none());
    }
}
