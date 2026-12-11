//! 通用分页与范围类型（JPA-09-003 §4.1.1「通用分页与范围类型」）。

use std::fmt;
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 单页允许的最大条目数。超出即拒绝，避免一次请求拖垮 Desktop 渲染（JPA-06-001 §9）。
pub const MAX_PAGE_SIZE: u32 = 5000;

/// 默认页大小。
pub const DEFAULT_PAGE_SIZE: u32 = 200;

/// 分页参数与范围校验错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PagingError {
    /// 页大小非法（0 或超过 [`MAX_PAGE_SIZE`]）。
    #[error("页大小非法: {0}，允许范围 1..={MAX_PAGE_SIZE}")]
    InvalidPageSize(u32),
    /// 页号非法（必须从 1 开始）。
    #[error("页号非法: {0}，分页从 1 开始")]
    InvalidPageNumber(u32),
    /// 偏移量计算溢出。
    #[error("分页偏移溢出: page={page}, size={size}")]
    OffsetOverflow {
        /// 页号
        page: u32,
        /// 页大小
        size: u32,
    },
    /// 范围非法（start > end）。
    #[error("范围非法: {start}..>{end}")]
    InvalidRange {
        /// 起点
        start: u64,
        /// 终点
        end: u64,
    },
}

/// 分页请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageRequest {
    /// 页号，从 1 开始。
    pub page: u32,
    /// 页大小，1..=`MAX_PAGE_SIZE`。
    pub page_size: u32,
}

impl PageRequest {
    /// 构造并校验。
    pub fn new(page: u32, page_size: u32) -> Result<Self, PagingError> {
        if page == 0 {
            return Err(PagingError::InvalidPageNumber(page));
        }
        if page_size == 0 || page_size > MAX_PAGE_SIZE {
            return Err(PagingError::InvalidPageSize(page_size));
        }
        Ok(Self { page, page_size })
    }

    /// 默认首页请求。
    pub fn first() -> Self {
        Self {
            page: 1,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }

    /// 计算偏移量（0 基）。
    pub fn offset(&self) -> Result<u64, PagingError> {
        let index = u64::from(self.page - 1);
        index
            .checked_mul(u64::from(self.page_size))
            .ok_or(PagingError::OffsetOverflow {
                page: self.page,
                size: self.page_size,
            })
    }

    /// 把页号收紧到 `[1, total_pages]`，用于越界查询时返回末页而不是空页。
    pub fn clamped_to_total(self, total: u64) -> Self {
        let total_pages = (total / u64::from(self.page_size))
            + u64::from(total % u64::from(self.page_size) != 0)
            + u64::from(total == 0);
        let last = u32::try_from(total_pages).unwrap_or(u32::MAX).max(1);
        Self {
            page: self.page.min(last),
            page_size: self.page_size,
        }
    }
}

impl Default for PageRequest {
    fn default() -> Self {
        Self::first()
    }
}

/// 一页结果。`total` 为 `None` 表示后端无法低成本给出总数（JPA-07-005 §6）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    /// 当前页条目
    pub items: Vec<T>,
    /// 页号
    pub page: u32,
    /// 页大小
    pub page_size: u32,
    /// 总条目数，未知时为 `None`
    pub total: Option<u64>,
    /// 是否还有后续页
    pub has_more: bool,
}

impl<T> Page<T> {
    /// 构造一页。
    pub fn new(items: Vec<T>, page: PageRequest, total: Option<u64>, has_more: bool) -> Self {
        Self {
            items,
            page: page.page,
            page_size: page.page_size,
            total,
            has_more,
        }
    }

    /// 空页。
    pub fn empty(page: PageRequest) -> Self {
        Self {
            items: Vec::new(),
            page: page.page,
            page_size: page.page_size,
            total: Some(0),
            has_more: false,
        }
    }

    /// 当前页条目数。
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 当前页是否为空。
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 映射条目类型，保留分页元数据。
    pub fn map<U, F: FnMut(T) -> U>(self, f: F) -> Page<U> {
        Page {
            items: self.items.into_iter().map(f).collect(),
            page: self.page,
            page_size: self.page_size,
            total: self.total,
            has_more: self.has_more,
        }
    }
}

/// 闭区间范围 `[start, end]`，用于字节范围、时间范围与记录索引范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct U64Range {
    /// 起点（含）
    pub start: u64,
    /// 终点（含）
    pub end: u64,
}

impl U64Range {
    /// 构造并校验 `start <= end`。
    pub fn new(start: u64, end: u64) -> Result<Self, PagingError> {
        if start > end {
            return Err(PagingError::InvalidRange { start, end });
        }
        Ok(Self { start, end })
    }

    /// 单点范围。
    pub const fn point(value: u64) -> Self {
        Self {
            start: value,
            end: value,
        }
    }

    /// 是否包含某值。
    pub const fn contains(&self, value: u64) -> bool {
        value >= self.start && value <= self.end
    }

    /// 元素个数（`start..=end`）。满量程返回 `u64::MAX` 以避免溢出。
    pub fn len(&self) -> u64 {
        self.end
            .checked_sub(self.start)
            .and_then(|d| d.checked_add(1))
            .unwrap_or(u64::MAX)
    }

    /// 是否为空范围（协议上不允许，保留语义位）。
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// 与另一范围是否相交。
    pub fn intersects(&self, other: &U64Range) -> bool {
        self.start <= other.end && other.start <= self.end
    }

    /// 转为标准库闭区间。
    pub fn to_inclusive(self) -> RangeInclusive<u64> {
        self.start..=self.end
    }
}

impl fmt::Display for U64Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..={}", self.start, self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_request_validates_bounds() {
        assert!(PageRequest::new(0, 100).is_err(), "页号必须从 1 开始");
        assert!(PageRequest::new(1, 0).is_err(), "页大小不得为 0");
        assert!(
            PageRequest::new(1, MAX_PAGE_SIZE + 1).is_err(),
            "页大小必须封顶"
        );
        assert!(PageRequest::new(1, MAX_PAGE_SIZE).is_ok());
        let err = PageRequest::new(1, 0).unwrap_err();
        assert!(matches!(err, PagingError::InvalidPageSize(0)));
    }

    #[test]
    fn offset_computation_and_overflow() {
        assert_eq!(PageRequest::new(1, 200).unwrap().offset().unwrap(), 0);
        assert_eq!(PageRequest::new(3, 200).unwrap().offset().unwrap(), 400);
        // u32 页号 × u32 页大小 恒落入 u64 域，最大合法偏移可精确表达
        let huge = PageRequest::new(u32::MAX, MAX_PAGE_SIZE).unwrap();
        assert_eq!(
            huge.offset().unwrap(),
            (u64::from(u32::MAX) - 1) * u64::from(MAX_PAGE_SIZE)
        );
        // OffsetOverflow 作为防御性分支保留，其文案需能直接面向用户诊断
        let defensive = PagingError::OffsetOverflow {
            page: u32::MAX,
            size: MAX_PAGE_SIZE,
        };
        assert!(!defensive.to_string().is_empty(), "错误文案不得为空");
    }

    #[test]
    fn clamp_keeps_page_within_total() {
        let req = PageRequest::new(99, 10).unwrap();
        assert_eq!(req.clamped_to_total(35).page, 4, "35 条 / 10 每页 = 4 页");
        assert_eq!(req.clamped_to_total(0).page, 1, "空结果回到第 1 页");
        assert_eq!(
            PageRequest::new(2, 10).unwrap().clamped_to_total(20).page,
            2
        );
    }

    #[test]
    fn page_metadata_survives_mapping() {
        let req = PageRequest::new(2, 3).unwrap();
        let page = Page::new(vec![1u32, 2, 3], req, Some(9), true);
        assert_eq!(page.len(), 3);
        let mapped = page.map(|v| v.to_string());
        assert_eq!(mapped.items, vec!["1", "2", "3"]);
        assert_eq!(mapped.total, Some(9));
        assert!(mapped.has_more);
        assert!(Page::<u32>::empty(req).is_empty());
    }

    #[test]
    fn range_validation_and_geometry() {
        assert!(U64Range::new(10, 9).is_err());
        let a = U64Range::new(10, 19).unwrap();
        assert_eq!(a.len(), 10);
        assert!(a.contains(10) && a.contains(19) && !a.contains(20));
        assert!(a.intersects(&U64Range::new(15, 100).unwrap()));
        assert!(!a.intersects(&U64Range::new(20, 30).unwrap()));
        assert_eq!(U64Range::point(7).len(), 1);
        assert_eq!(a.to_string(), "10..=19");
        assert_eq!(U64Range::new(0, u64::MAX).unwrap().len(), u64::MAX);
    }

    #[test]
    fn serde_roundtrip_rejects_unknown_fields() {
        let req = PageRequest::new(2, 50).unwrap();
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"page":2,"page_size":50}"#);
        assert_eq!(serde_json::from_str::<PageRequest>(&json).unwrap(), req);
        assert!(serde_json::from_str::<PageRequest>(r#"{"page":2,"size":50}"#).is_err());
    }
}
