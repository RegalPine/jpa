//! 视图状态（§18.5 第 4 条：数据查询与视图状态分离）。
//!
//! 本模块**只有状态，没有数据**：不持有行、不持有事件、不知道总共有多少条。
//! 页面渲染 = 读 `Store` 的一个窗口 + 读写 `ViewState`。这条边界带来的可验证后果：
//!
//! - 同一份 `ViewState` 可以套在**不同规模**的数据上（换数据集不用重建状态）；
//! - 状态可整体序列化（面板尺寸、滚动位置、选择身份），而数据不进会话文件；
//! - 选择身份用 `id` 而不是行号，所以过滤/排序/滚动之后选择不会漂移。

use serde::{Deserialize, Serialize};

/// 页面标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Page {
    Overview,
    Timeline,
    Threads,
    Gc,
}

impl Page {
    pub const ALL: [Page; 4] = [Page::Overview, Page::Timeline, Page::Threads, Page::Gc];
    pub fn label(self) -> &'static str {
        match self {
            Page::Overview => "JVM Overview",
            Page::Timeline => "Timeline",
            Page::Threads => "Thread List",
            Page::Gc => "GC",
        }
    }
}

/// 加载状态（§18.5 第 5 条：部分结果与失败都要能呈现）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoadState {
    Loading,
    /// 已有部分结果：`已有行 / 预计行`
    Partial {
        got: usize,
        expected: usize,
    },
    Ready {
        rows: usize,
    },
    /// 失败也带已到手的数据量，UI 不能因此白屏
    Failed {
        got: usize,
        reason: String,
    },
}

impl LoadState {
    pub fn banner(&self) -> String {
        match self {
            LoadState::Loading => "加载中…（尚未收到数据，视图保持空态而不是假数据）".to_string(),
            LoadState::Partial { got, expected } => format!(
                "部分结果：已加载 {got} / {expected} 行（{}%），以下数字是**局部**统计",
                if *expected == 0 {
                    0
                } else {
                    got * 100 / expected
                }
            ),
            LoadState::Ready { rows } => format!("完整：{rows} 行"),
            LoadState::Failed { got, reason } => {
                format!("加载失败（保留 {got} 行可用数据）：{reason}")
            }
        }
    }
}

/// 选择模型：按稳定 `id` 记，不按行号。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub primary: Option<u64>,
    pub anchor: Option<u64>,
    pub multi: Vec<u64>,
}

impl Selection {
    /// 单击选择：锚点与主选都落到该 id。
    pub fn select(&mut self, id: u64) {
        self.primary = Some(id);
        self.anchor = Some(id);
        self.multi.clear();
    }
    /// 扩选：从锚点到该 id 之间（按给定顺序）全部选中。
    pub fn extend_to(&mut self, id: u64, ordered_ids: &[u64]) {
        let Some(anchor) = self.anchor else {
            self.select(id);
            return;
        };
        let Some(ai) = ordered_ids.iter().position(|x| *x == anchor) else {
            self.select(id);
            return;
        };
        let Some(bi) = ordered_ids.iter().position(|x| *x == id) else {
            self.select(id);
            return;
        };
        let (lo, hi) = if ai <= bi { (ai, bi) } else { (bi, ai) };
        self.multi = ordered_ids[lo..=hi].to_vec();
        self.primary = Some(id);
    }
    pub fn len(&self) -> usize {
        if self.multi.is_empty() {
            usize::from(self.primary.is_some())
        } else {
            self.multi.len()
        }
    }
    pub fn is_empty(&self) -> bool {
        self.primary.is_none() && self.multi.is_empty()
    }
}

/// 完整视图状态。**没有任何数据字段**。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    pub page: Page,
    /// 列表滚动偏移（像素）
    pub scroll_y: f32,
    /// Timeline 可视时间窗
    pub view_t0: u64,
    pub view_t1: u64,
    /// 类别过滤（位掩码，kind 0..5）
    pub kind_mask: u8,
    pub thread_filter: Option<String>,
    pub selection: Selection,
    pub load: LoadState,
    pub panel_width: f32,
    pub show_legend: bool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            page: Page::Overview,
            scroll_y: 0.0,
            view_t0: 0,
            view_t1: u64::MAX,
            kind_mask: 0b0001_1111,
            thread_filter: None,
            selection: Selection::default(),
            load: LoadState::Ready { rows: 0 },
            panel_width: 320.0,
            show_legend: true,
        }
    }
}

impl ViewState {
    pub fn active_kinds(&self) -> Vec<u8> {
        (0..5u8)
            .filter(|k| self.kind_mask & (1 << k) != 0)
            .collect()
    }

    /// 可见行区间（虚拟化窗口）。`total` 由调用方从数据源问出来，
    /// 状态自己**不知道**总量——这正是「查询与状态分离」的体现。
    pub fn visible_rows(
        &self,
        total: usize,
        row_height: f32,
        viewport_h: f32,
    ) -> std::ops::Range<usize> {
        if total == 0 || row_height <= 0.0 {
            return 0..0;
        }
        let first = (self.scroll_y / row_height).floor().max(0.0) as usize;
        let count = (viewport_h / row_height).ceil() as usize + 1;
        let first = first.min(total.saturating_sub(1));
        first..(first + count).min(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_state_round_trips_without_any_data() {
        let mut s = ViewState {
            page: Page::Threads,
            load: LoadState::Partial {
                got: 1000,
                expected: 500_000,
            },
            ..Default::default()
        };
        s.selection.select(4242);
        // 会话状态必须能整体存盘再读回来：字段一律用 owned 类型。
        // 先前用 `Option<&'static str>` 时，serde 派生的 Deserialize 不 general
        // （反序列化回来会把生命周期绑到临时串上），这里换成 String 后可往返。
        let text = serde_json::to_string(&s).unwrap();
        let back: ViewState = serde_json::from_str(&text).unwrap();
        assert_eq!(s, back);
        // 状态里只应有身份 id，不该出现数据行
        assert_eq!(back.selection.primary, Some(4242));
        assert!(
            !text.contains("RUNNABLE") && !text.contains("ts_ns"),
            "{text}"
        );
    }

    #[test]
    fn same_state_works_on_different_data_sizes() {
        // §18.5 第 4 条：换数据集不需要重建视图状态
        let s = ViewState {
            scroll_y: 100.0,
            ..Default::default()
        };
        let small = s.visible_rows(20, 20.0, 600.0);
        let big = s.visible_rows(1_000_000, 20.0, 600.0);
        assert_eq!(big.start, 5, "scroll 100px / 行高 20px ⇒ 首行是第 5 行");
        // 窗口长度只取决于视口，不取决于总量：这是虚拟化唯一的可证伪形状
        assert!(
            big.len() <= 31,
            "窗口大小随总量变化了：{}/{:?}",
            big.len(),
            small.len()
        );
        // 小数据集必须**夹紧到 total**，不能返回越界区间
        assert_eq!(small.end, 20, "末位没有夹紧到 total：{small:?}");
        assert_eq!(big.len(), 31);
    }

    #[test]
    fn window_never_exceeds_viewport_capacity() {
        let s = ViewState {
            scroll_y: 12_345.0,
            ..Default::default()
        };
        for total in [1usize, 10, 1_000, 1_000_000] {
            let r = s.visible_rows(total, 20.0, 600.0);
            assert!(r.len() <= 31, "total={total} 读了 {}", r.len());
            assert!(r.end <= total);
        }
    }

    #[test]
    fn selection_survives_filter_and_reorder_by_id() {
        let mut sel = Selection::default();
        sel.select(77);
        // 过滤后行号变了（77 从第 77 行变成第 3 行），但选择仍指向同一实体
        let ordered_after_filter: Vec<u64> = vec![11, 22, 33, 77, 88];
        assert!(ordered_after_filter.contains(&77));
        assert_eq!(sel.primary, Some(77));
        sel.extend_to(88, &ordered_after_filter);
        assert_eq!(sel.multi, vec![77, 88]);
        // 再排一次序（降序）：扩选区间应按新的顺序重算，且不会选到不存在的行号
        let desc: Vec<u64> = ordered_after_filter.iter().rev().copied().collect();
        let mut sel2 = Selection::default();
        sel2.select(88);
        sel2.extend_to(77, &desc);
        assert_eq!(sel2.multi, vec![88, 77]);
    }

    #[test]
    fn load_banners_mark_partial_and_failure_without_losing_rows() {
        assert!(LoadState::Partial {
            got: 250_000,
            expected: 1_000_000
        }
        .banner()
        .contains("部分结果"));
        assert!(LoadState::Partial {
            got: 250_000,
            expected: 1_000_000
        }
        .banner()
        .contains("25%"));
        let f = LoadState::Failed {
            got: 40,
            reason: "解析器在 offset 8123 失败".into(),
        };
        let t = f.banner();
        assert!(t.contains("加载失败") && t.contains("40 行可用数据"), "{t}");
        assert!(LoadState::Loading.banner().contains("尚未收到数据"));
    }

    #[test]
    fn active_kinds_follows_mask() {
        let mut s = ViewState::default();
        assert_eq!(s.active_kinds().len(), 5);
        s.kind_mask = 0b0000_0011;
        assert_eq!(s.active_kinds(), vec![0, 1]);
        s.kind_mask = 0;
        assert!(s.active_kinds().is_empty());
    }
}
