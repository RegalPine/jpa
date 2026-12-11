//! PDF 导出（P9 计划 §Stage 8 / C10，入口文档 **D-338 / D-339**）。
//!
//! # 形状
//!
//! JPA-06-005 §11.3 要求「PDF 应由**结构化文档模型**生成」，所以本模块不吃 Markdown
//! 字符串、也不吃界面截图：它只吃 [`Document`]（与 HTML 同一个块模型），因此
//! 「HTML / PDF 对同一 report 语义一致」有唯一可证的口径 —— 两侧提取出的文本
//! 必须等于 [`Document::plain_lines`]（见 `tests/export_parity.rs`）。
//!
//! # 为什么只有文本、没有图形（限制登记 **R-88**，计划原文写 R-86）
//!
//! 计划 §Stage 8 的原话是「pdf-writer 0.15.0：文本/表格/结论证据清单；图表以
//! **文本摘要**呈现」。本层因此把 [`Chart`] 折成「标题 + 逐条 `标签 = 显示值`」的
//! 文本块，而不是画柱子：O7 的零新增依赖名额已用尽，pdf-writer 也不带任何图表
//! 原语；在 PDF 里自绘 SVG 路径等于给同一批数字开第二个出处。限制句同时写进
//! PDF 正文末尾，让只拿 PDF 的读者也知道「PDF 无图形、数值仍以正文表格为准」。
//!
//! # 中文字体（无字体资产下的唯一诚实做法）
//!
//! pdf-writer 0.15.0 没有 `embed` 特性（无字体文件读取，且嵌入字体涉及授权），
//! 故按 PDF 规范的非嵌入 CJK 路线走双字体分 run：
//! - `F1` / `F3` = Type1 `Helvetica` / `Helvetica-Bold`（14 基础字体，阅读器自带）
//!   只跑 ASCII 段；
//! - `F2` = Type0 + `/Encoding /UniGB-UCS2-H` + 非嵌入 `CIDFontType0`
//!   （`STSong-Light`，`CIDSystemInfo = Adobe-GB1-2`，`DW = 1000`）跑非 ASCII 段，
//!   串体写 UTF-16BE 字节。
//!
//! 读者端没有该 CJK 字体时的替代由阅读器负责；这属于 R-88 的同一披露面。
//!
//! 排版宽度只是**折行估算**（CJK 1 em / ASCII 0.55 em）：真实推进由 PDF 的
//! `Tj` 依字体度量自动完成，本层不手算字符位置，所以估算偏差只会影响换行点，
//! 不会让文本丢失或错位。

use pdf_writer::types::{CidFontType, FontFlags, SystemInfo};
use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

use super::{Block, Chart, Document, ExportError};
use crate::export::html::verify_charts;

/// 版面（页幅）。宽表会逼着整份文档转横向：同一份 PDF 里混用两种朝向会让读者
/// 以为换了报告，而堆叠形会重复表头（一个被重复的数字就是多余的一个出处），
/// 所以顺序是「竖版 → 横向 → 横向仍放不下才堆叠」。
#[derive(Debug, Clone, Copy)]
struct Layout {
    w: f32,
    h: f32,
}

impl Layout {
    fn usable(self) -> f32 {
        self.w - MARGIN_L - MARGIN_R
    }

    fn top(self) -> f32 {
        self.h - 68.0
    }
}

const PORTRAIT: Layout = Layout {
    w: PAGE_W,
    h: PAGE_H,
};
const LANDSCAPE: Layout = Layout {
    w: PAGE_H,
    h: PAGE_W,
};

/// A4（pt，竖版基准）。
const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const MARGIN_L: f32 = 56.0;
const MARGIN_R: f32 = 56.0;
/// 页底界限。
const BOTTOM_Y: f32 = 68.0;

/// 折行估算用的 em 系数（见模块注释最后一段）。
const ASCII_EM: f32 = 0.55;
const CJK_EM: f32 = 1.0;

/// 表格列宽的硬上限与列间距。
const COL_MAX: f32 = 160.0;
const COL_GAP: f32 = 10.0;

/// 表格字号的下限：再小就不是「给人读」的了，宁可改排形（见 [`stacked_items`]）。
const ROW_SIZE_MIN: f32 = 6.0;

/// 单元格左右内边距。
const COL_PAD: f32 = 8.0;

const FONT_ASCII: Ref = Ref::new(3);
const FONT_CJK: Ref = Ref::new(4);
const FONT_BOLD: Ref = Ref::new(5);
const CID_FONT: Ref = Ref::new(6);
const FONT_DESC: Ref = Ref::new(7);
const CATALOG: Ref = Ref::new(1);
const PAGE_TREE: Ref = Ref::new(2);
const INFO: Ref = Ref::new(8);
/// 页对象与内容流的起始号（每页占两号）。
const PAGE_REF_BASE: i32 = 20;

const NAME_ASCII: Name<'static> = Name(b"F1");
const NAME_CJK: Name<'static> = Name(b"F2");
const NAME_BOLD: Name<'static> = Name(b"F3");

/// 行样式。语义直接从块模型来，不额外发明层级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// `#` 一级标题。
    Title,
    /// `##`~`######` 标题。
    Heading,
    /// 无序列表项（caveats / 限制清单 / 键值行）。
    Item,
    /// 表格单元格行。
    Row,
    /// 段落。
    Text,
    /// 图表的文本摘要（见模块注释）。
    ChartSummary,
}

impl Style {
    fn size(self) -> f32 {
        match self {
            Self::Title => 16.0,
            Self::Heading => 12.5,
            Self::Item | Self::Text => 10.5,
            Self::Row => 9.0,
            Self::ChartSummary => 10.0,
        }
    }

    fn indent(self) -> f32 {
        match self {
            Self::Item => 12.0,
            Self::ChartSummary => 8.0,
            _ => 0.0,
        }
    }

    fn leading(self) -> f32 {
        self.size() * 1.5
    }

    fn bold(self) -> bool {
        matches!(self, Self::Title | Self::Heading)
    }
}

/// 一行待排版的文本：`cells` 长度为 1 时是普通行，>1 时是表格的**同一子行**
/// （跨列折行后的一层）。
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// 语义样式。
    pub style: Style,
    /// 单元格文本，顺序与块模型一致。
    pub cells: Vec<String>,
}

/// 块模型 → 逻辑行序列。**这是语义一致的权威口径**：`lines()` 展平后的
/// 全部 `cells` 必须逐字等于 [`Document::plain_lines`]（`tests/export_parity.rs` 钉）。
#[must_use]
pub fn lines(document: &Document) -> Vec<Line> {
    let mut out = Vec::new();
    for block in &document.blocks {
        match block {
            Block::Heading { level, text } => out.push(Line {
                style: if *level == 1 {
                    Style::Title
                } else {
                    Style::Heading
                },
                cells: vec![text.clone()],
            }),
            Block::Items(items) => out.extend(items.iter().map(|item| Line {
                style: Style::Item,
                cells: vec![item.clone()],
            })),
            Block::Table { header, rows } => {
                out.push(Line {
                    style: Style::Row,
                    cells: header.clone(),
                });
                out.extend(rows.iter().cloned().map(|cells| Line {
                    style: Style::Row,
                    cells,
                }));
            }
            Block::Paragraph(text) => out.push(Line {
                style: Style::Text,
                cells: vec![text.clone()],
            }),
        }
    }
    out
}

/// 排版中间形态：一页由若干条目组成。
#[derive(Debug, Clone, PartialEq)]
enum Item {
    /// 一行已折行的文本。
    Text { style: Style, text: String },
    /// 表格的一子行组：同一**源行**的各列单元格，各列已按列宽折行。
    /// `leading` 是这张表的行距（字号可能被缩过，不能从 `Style::Row` 反推）。
    Row {
        cells: Vec<Cell>,
        depth: usize,
        leading: f32,
    },
    /// 表头下的分隔线。
    Rule,
}

/// 一个表格单元格。`depth` 是它所属源行的折行层数，`rank` 是自己在该列里的层号
/// （0 = 首层）——基线由这两个数还原，所以发流顺序可以与视觉顺序不同。
#[derive(Debug, Clone, PartialEq)]
struct Cell {
    x: f32,
    style: Style,
    text: String,
    /// 本单元格的实际字号（跟着所在表的缩放走）。
    size: f32,
    rank: usize,
}

/// 块模型 → PDF 字节。
pub fn to_pdf(document: &Document, charts: &[Chart<'_>]) -> Result<Vec<u8>, ExportError> {
    if document.blocks.is_empty() {
        return Err(ExportError::EmptyDocument);
    }
    // 与 HTML 同一个对账函数：两侧「图里的数字必须能在正文找到」这条纪律不留两份实现。
    verify_charts(document, charts)?;

    let doc_lines = lines(document);
    let mut layout = PORTRAIT;
    // 第一遍走竖版；只要有一张表被堆叠过就改走横向（横向严格比竖版宽，而堆叠
    // 是最后兜底不是首选）。
    let (mut items, stacked) = flow(&doc_lines, layout);
    if stacked {
        items = flow(&doc_lines, LANDSCAPE).0;
        layout = LANDSCAPE;
    }
    items.extend(chart_summaries(charts));
    let pages = paginate(&items, layout);

    let mut pdf = Pdf::new();
    pdf.catalog(CATALOG).pages(PAGE_TREE).lang(TextStr("zh-CN"));
    let kids: Vec<Ref> = (0..pages.len())
        .map(|index| Ref::new(PAGE_REF_BASE + 2 * index as i32))
        .collect();
    pdf.pages(PAGE_TREE)
        .kids(kids.iter().copied())
        .count(pages.len() as i32);
    for (index, page) in pages.iter().enumerate() {
        let page_id = Ref::new(PAGE_REF_BASE + 2 * index as i32);
        let content_id = Ref::new(PAGE_REF_BASE + 2 * index as i32 + 1);
        let mut writer = pdf.page(page_id);
        writer.media_box(Rect::new(0.0, 0.0, layout.w, layout.h));
        writer.parent(PAGE_TREE);
        writer.contents(content_id);
        writer
            .resources()
            .fonts()
            .pair(NAME_ASCII, FONT_ASCII)
            .pair(NAME_CJK, FONT_CJK)
            .pair(NAME_BOLD, FONT_BOLD);
        writer.finish();
        pdf.stream(content_id, &paint(page, layout));
    }
    write_fonts(&mut pdf);
    let title = document
        .blocks
        .iter()
        .find_map(|block| match block {
            Block::Heading { level: 1, text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "JPA 分析报告".to_string());
    pdf.document_info(INFO)
        .title(TextStr(title.as_str()))
        .producer(TextStr("jpa-report"))
        .creator(TextStr("JPA 报告渲染层（jpa-report）"));
    Ok(pdf.finish())
}

/// 字体对象：两枚基础 14 字体 + 一枚非嵌入 CJK 组合字体。
fn write_fonts(pdf: &mut Pdf) {
    pdf.type1_font(FONT_ASCII).base_font(Name(b"Helvetica"));
    pdf.type1_font(FONT_BOLD).base_font(Name(b"Helvetica-Bold"));
    pdf.type0_font(FONT_CJK)
        .base_font(Name(b"STSong-Light"))
        .encoding_predefined(Name(b"UniGB-UCS2-H"))
        .descendant_font(CID_FONT);
    pdf.cid_font(CID_FONT)
        .subtype(CidFontType::Type0)
        .base_font(Name(b"STSong-Light"))
        .system_info(SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"GB1"),
            supplement: 2,
        })
        .font_descriptor(FONT_DESC)
        // Adobe-GB1 的拉丁形是半宽；CJK 全宽按 1000 计（DW 就是「未列出宽度的字」）。
        .default_width(1000.0);
    pdf.font_descriptor(FONT_DESC)
        .name(Name(b"STSong-Light"))
        .flags(FontFlags::SERIF)
        .bbox(Rect::new(-25.0, -254.0, 1000.0, 880.0))
        .ascent(880.0)
        .descent(-120.0)
        .cap_height(731.0)
        .x_height(0.0)
        .stem_v(92.0)
        .stem_h(74.0)
        .italic_angle(0.0);
}

/// 逻辑行 → 排版条目：表格算列宽并折行，其余按可用宽度折行。第二个返回值
/// 是「有表被压到堆叠形」，由 [`to_pdf`] 决定要不要换横向版面。
fn flow(lines: &[Line], layout: Layout) -> (Vec<Item>, bool) {
    let mut out = Vec::new();
    let mut stacked = false;
    let mut index = 0;
    while index < lines.len() {
        if lines[index].style == Style::Row {
            let end = lines
                .iter()
                .enumerate()
                .skip(index + 1)
                .find(|(_, line)| line.style != Style::Row)
                .map_or(lines.len(), |(at, _)| at);
            let group = &lines[index..end];
            let (items, over) = table_items(group, layout);
            out.extend(items);
            stacked |= over;
            index = end;
            continue;
        }
        let line = &lines[index];
        let style = line.style;
        let text = line
            .cells
            .first()
            .cloned()
            .unwrap_or_else(|| line.cells.join(" "));
        for wrapped in wrap(&text, style.size(), layout.usable() - style.indent()) {
            out.push(Item::Text {
                style,
                text: wrapped,
            });
        }
        index += 1;
    }
    (out, stacked)
}

/// 一张表：先试「真表格」排形——列宽取「各列最宽单元格」但不超 [`COL_MAX`]，且
/// **永不窄于该列最长的一个 token**（数字不准从中间切开）；总宽超出页面就逐档
/// 缩字号（token 宽与列宽同比例，缩放不改变「放不放得下」的答案）；缩到
/// [`ROW_SIZE_MIN`] 仍放不下就转「按列成组」堆叠形（[`stacked_items`]），并把
/// 「放不下」回报给 [`to_pdf`]——它先换横向版面重试，横向仍放不下才接受堆叠。
fn table_items(group: &[Line], layout: Layout) -> (Vec<Item>, bool) {
    let columns = group
        .iter()
        .map(|line| line.cells.len())
        .fold(0usize, usize::max);
    if columns == 0 {
        return (Vec::new(), false);
    }
    let available = layout.usable();
    let gap = COL_GAP * (columns - 1) as f32;
    let mut size = Style::Row.size();
    let mut widths = column_widths(group, columns, size);
    while total_width(&widths, gap) > available && size > ROW_SIZE_MIN {
        size = (size * 0.9).max(ROW_SIZE_MIN);
        widths = column_widths(group, columns, size);
    }
    if total_width(&widths, gap) > available {
        // GD-P30 的分臂表就是这一支：16 列，列间距本身吃掉 150pt（页宽可用 483）。
        // 任何合法字号都守不住 token 边界，继续压列宽只会把 `5242880.000` 切成两段
        // ——一个被切开的数字就是一个不存在的指标，所以这里改排形而不是改字号下限。
        return (stacked_items(group, layout), true);
    }
    let leading = size * 1.5;
    let mut xs = Vec::with_capacity(columns);
    let mut x = MARGIN_L;
    for width in &widths {
        xs.push(x);
        x += width + COL_GAP;
    }

    let mut out = Vec::new();
    for (number, line) in group.iter().enumerate() {
        let mut columns_text: Vec<Vec<String>> = Vec::with_capacity(line.cells.len());
        for (column, cell) in line.cells.iter().enumerate() {
            let width = widths.get(column).copied().unwrap_or(60.0);
            columns_text.push(wrap(cell, size, width.max(24.0)));
        }
        // 一列能折几层就占几层：`depth` 必须在发流前算好，不然基线还原不了。
        let depth = columns_text.iter().map(Vec::len).fold(1usize, usize::max);
        // **按列主序发流**：一个源行的所有列折完后，先写完第 0 列的各层，再写第 1 列。
        // 视觉位置完全由 `x`/`rank` 决定，与发流顺序无关，但内容流的字节顺序就是
        // `extract_text` 读回的顺序——若按子行交错，被折成两层的单元格会被邻列文本
        // 打断（`alloc B/s` 读成 `alloc…B/s`），「每个单元格在 PDF 里可寻址」这条
        // 语义一致口径就塌了。数字多重集口径同理受威胁。
        let mut cells = Vec::new();
        for (column, wrapped) in columns_text.iter().enumerate() {
            for (rank, text) in wrapped.iter().enumerate() {
                if text.is_empty() {
                    continue;
                }
                cells.push(Cell {
                    x: xs.get(column).copied().unwrap_or(MARGIN_L),
                    style: Style::Row,
                    text: text.clone(),
                    size,
                    rank,
                });
            }
        }
        if !cells.is_empty() {
            out.push(Item::Row {
                cells,
                depth,
                leading,
            });
        }
        if number == 0 {
            // 表头与数据之间一条细线：替代 Markdown 的 `|---|` 分隔行语义。
            out.push(Item::Rule);
        }
    }
    (out, false)
}

/// 各列宽度：「最宽单元格 + 内边距」与「最长 token + 内边距」两者取大，前者再按
/// [`COL_MAX`] 封顶。下限这一条是数字不被切开的保证（见 [`table_items`] 注释），
/// 所以它**不受 [`COL_MAX`] 约束**——长过上限的 token 宁可触发堆叠形也不切开。
fn column_widths(group: &[Line], columns: usize, size: f32) -> Vec<f32> {
    let mut widths = vec![COL_PAD; columns];
    for line in group {
        for (column, cell) in line.cells.iter().enumerate() {
            let natural = text_width(cell, size) + COL_PAD;
            let longest = longest_token_width(cell, size) + COL_PAD;
            // 下限不封顶：一个长过 [`COL_MAX`] 的 token 宁可触发堆叠形，也不切它。
            widths[column] = widths[column].max(natural.min(COL_MAX)).max(longest);
        }
    }
    widths
}

fn total_width(widths: &[f32], gap: f32) -> f32 {
    widths.iter().sum::<f32>() + gap
}

fn longest_token_width(text: &str, size: f32) -> f32 {
    tokens(text)
        .into_iter()
        .map(|token| text_width(token, size))
        .fold(0.0f32, f32::max)
}

/// 放不下的宽表改用「按列成组」的堆叠形：每列先出表头，再按源行顺序出该列各值，
/// 列与列之间一条分隔线（分隔线不携带文字）。
///
/// 为什么不按行写 `表头 = 值`：那会把表头文字重复「数据行数」次，而表头自己可能含
/// 数字（GD-P30 分臂表的列名 `occ p95`），「数字多重集相等」这条对账口径立刻破。
/// 也不给行补序号：序号就是导出层凭空多出来的数字。按列出形保证**块模型里每个
/// 字符串恰好出现一次**，值与表头的归属由相邻顺序表达（同一列内自上而下即源行顺序）。
fn stacked_items(group: &[Line], layout: Layout) -> Vec<Item> {
    let mut out = Vec::new();
    let size = Style::Row.size();
    let width = layout.usable() - Style::Row.indent();
    let Some((header, body)) = group.split_first() else {
        return out;
    };
    let columns = group
        .iter()
        .map(|line| line.cells.len())
        .fold(1usize, usize::max);
    for column in 0..columns {
        if column > 0 {
            out.push(Item::Rule);
        }
        if let Some(cell) = header.cells.get(column) {
            push_stacked(&mut out, size, width, cell);
        }
        for line in body {
            if let Some(cell) = line.cells.get(column) {
                push_stacked(&mut out, size, width, cell);
            }
        }
    }
    out
}

fn push_stacked(out: &mut Vec<Item>, size: f32, width: f32, text: &str) {
    if text.is_empty() {
        return;
    }
    for wrapped in wrap(text, size, width) {
        out.push(Item::Text {
            style: Style::Row,
            text: wrapped,
        });
    }
}

/// 图表 → 文本摘要条目（限制 **R-88** 的落点）。
fn chart_summaries(charts: &[Chart<'_>]) -> Vec<Item> {
    let mut out = Vec::new();
    if charts.is_empty() {
        return out;
    }
    out.push(Item::Text {
        style: Style::Heading,
        text: "图表（文本摘要）".to_string(),
    });
    for chart in charts {
        out.push(Item::Text {
            style: Style::ChartSummary,
            text: format!(
                "{}（单位：{}）",
                chart.title,
                if chart.unit.is_empty() {
                    "—"
                } else {
                    chart.unit
                }
            ),
        });
        for bar in &chart.bars {
            out.push(Item::Text {
                style: Style::ChartSummary,
                text: format!("{} = {}", bar.label, bar.displayed),
            });
        }
    }
    out.push(Item::Text {
        style: Style::Text,
        text: "限制：PDF 交付物以文本与表格呈现，不含图形；上述摘要与正文表格同源，\
               未二次计算（风险登记表 R-88）。"
            .to_string(),
    });
    out
}

/// 按页切分条目。版面决定起排基线（横向页更矮，一页放得更少）。
fn paginate(items: &[Item], layout: Layout) -> Vec<Vec<Item>> {
    let mut pages: Vec<Vec<Item>> = Vec::new();
    let mut current: Vec<Item> = Vec::new();
    let mut y = layout.top();
    for item in items {
        let height = item_height(item);
        if y - height < BOTTOM_Y && !current.is_empty() {
            pages.push(std::mem::take(&mut current));
            y = layout.top();
        }
        current.push(item.clone());
        y -= height;
    }
    if !current.is_empty() {
        pages.push(current);
    }
    pages
}

fn item_height(item: &Item) -> f32 {
    match item {
        Item::Text { style, .. } => style.leading(),
        // 一个源行占 `depth` 层：同列各层纵向排开，跨列同层共用一个基线。
        Item::Row { depth, leading, .. } => *leading * (*depth as f32),
        Item::Rule => 6.0,
    }
}

/// 一页的内容流。
fn paint(page: &[Item], layout: Layout) -> Vec<u8> {
    let mut content = Content::new();
    let mut y = layout.top();
    for item in page {
        y -= item_height(item);
        match item {
            Item::Text { style, text } => show_line(
                &mut content,
                *style,
                style.size(),
                MARGIN_L + style.indent(),
                y,
                text,
            ),
            Item::Row {
                cells,
                depth,
                leading,
            } => {
                // `y` 落在该源行的最末层基线上，层号越小越靠上。
                for cell in cells {
                    let baseline = y + (depth - 1 - cell.rank) as f32 * leading;
                    show_line(
                        &mut content,
                        cell.style,
                        cell.size,
                        cell.x,
                        baseline,
                        &cell.text,
                    );
                }
            }
            Item::Rule => {
                content.set_line_width(0.6);
                content.set_stroke_rgb(0.72, 0.75, 0.80);
                content.move_to(MARGIN_L, y + 2.0);
                content.line_to(layout.w - MARGIN_R, y + 2.0);
                content.stroke();
            }
        }
    }
    content.finish().to_vec()
}

/// 把一行文本写进内容流。`size` 单独传而不是从 `style` 反推：表格可能被整表
/// 缩过字号（见 [`table_items`]），而标题/正文一律用样式自带的字号。
fn show_line(content: &mut Content, style: Style, size: f32, x: f32, y: f32, text: &str) {
    content.begin_text();
    content.next_line(x, y);
    let ascii_font = if style.bold() { NAME_BOLD } else { NAME_ASCII };
    let mut started = false;
    for run in runs(text) {
        if run.cjk {
            content.set_font(NAME_CJK, size);
            let bytes = utf16be(&run.text);
            content.show(Str(&bytes));
        } else {
            content.set_font(ascii_font, size);
            content.show(Str(run.text.as_bytes()));
        }
        started = true;
    }
    if !started {
        // 空行也要占位：内容流里没有 show，但基线已经推进过，保持版面节奏。
        content.set_font(ascii_font, size);
    }
    content.end_text();
}

/// 按 ASCII / 非 ASCII 切 run（见模块注释的字体方案）。
fn runs(text: &str) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for ch in text.chars() {
        let cjk = !ch.is_ascii();
        match out.last_mut() {
            Some(run) if run.cjk == cjk => run.text.push(ch),
            _ => out.push(Run {
                text: ch.to_string(),
                cjk,
            }),
        }
    }
    out
}

struct Run {
    text: String,
    cjk: bool,
}

fn utf16be(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        bytes.push((unit >> 8) as u8);
        bytes.push((unit & 0x00ff) as u8);
    }
    bytes
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars()
        .map(|ch| size * if ch.is_ascii() { ASCII_EM } else { CJK_EM })
        .fold(0.0f32, |acc, width| acc + width)
}

/// 贪心折行：token 保留原始空白，换行点丢开的空格**不补回**——所以本层的输出
/// 只在「非空白字符序列」口径上与块模型一致（对账测试也按这个口径比）。
///
/// 单个 token 比可用宽度还宽时**硬切**而不是让它冲出去：真渲染器（macOS
/// ImageIO）对首页的实测显示有墨列带能跑到 x=594（页宽 595、版面右界 539），
/// 即一个长标识符/URL 会把表格拉到页面外。硬切不丢字符，且因为一个源行是
/// **按列主序**发的，被切成几段的单元格在字节流里仍然相邻，不破坏可寻址口径。
fn wrap(text: &str, size: f32, max: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut width = 0.0f32;
    for token in tokens(text) {
        let is_space = token.starts_with(' ');
        let token_width = text_width(token, size);
        if !is_space && token_width > max {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
                width = 0.0;
            }
            out.extend(split_token(token, size, max));
            continue;
        }
        if width + token_width > max && !current.is_empty() {
            if is_space {
                out.push(std::mem::take(&mut current));
                width = 0.0;
                continue;
            }
            out.push(std::mem::take(&mut current));
            width = 0.0;
        }
        if is_space && current.is_empty() {
            continue;
        }
        current.push_str(token);
        width += token_width;
    }
    if !current.is_empty() {
        out.push(current);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// 把一个宽于可用位的 token 按字符硬切成能放得下的几段（至少一段一字）。
fn split_token(token: &str, size: f32, max: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut width = 0.0f32;
    for ch in token.chars() {
        let char_width = size * if ch.is_ascii() { ASCII_EM } else { CJK_EM };
        if !current.is_empty() && width + char_width > max {
            out.push(std::mem::take(&mut current));
            width = 0.0;
        }
        current.push(ch);
        width += char_width;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// 切 token：CJK 单字成 token（无空格也能换行），连续 ASCII 非空白成 token，
/// 连续空白单独成 token（换行点只落在 token 边界，字符永不截断）。
///
/// 先算字节区间再切片：避开「在循环里借用 `&text[start..at]` 又改 `start`」
/// 这类借用检查写不出来的形式。
fn tokens(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut mode = 0u8;
    let mut index = 0usize;
    while index < bytes.len() {
        let ch = text[index..].chars().next().expect("索引落在字符边界");
        let kind = if ch == ' ' || ch == '\t' {
            1
        } else if ch.is_ascii() {
            2
        } else {
            3
        };
        if kind == 3 {
            // 非 ASCII 单字成 token：先结掉当前段，再单独切这个字。
            if index > start {
                ranges.push((start, index));
            }
            ranges.push((index, index + ch.len_utf8()));
            index += ch.len_utf8();
            start = index;
            mode = 0;
            continue;
        }
        if kind != mode {
            if index > start {
                ranges.push((start, index));
            }
            start = index;
            mode = kind;
        }
        index += 1;
    }
    if bytes.len() > start {
        ranges.push((start, bytes.len()));
    }
    ranges
        .into_iter()
        .map(|(from, to)| &text[from..to])
        .collect()
}

/// 从 PDF 字节里按内容流顺序取回全部可见文本。
///
/// 三个要点：
/// - 只在 `stream … endstream` 区间里扫（本层不启用任何流压缩器，内容流在字节流
///   里就是原文），且只认「两侧被空白包围」的记号——否则 trailer 里的
///   `/ID [<…>]` 会假扮成文本。
/// - **必须跟住 `Tf`**：同一串字节在 F1/F3（ASCII）下是文本，在 F2（Type0
///   /UniGB-UCS2-H）下是 UTF-16BE 码元。而 `pdf-writer::Str` 只在「字节全部
///   ≥ 0x80」时才写 hex——CJK 里大量码位（如。 U+3002、第 U+7B2C）的两字节都落在
///   ASCII 区，会被写成 literal。不跟字体就会把这些字错当成 ASCII 读出。
/// - 不保证处理任意 PDF：本层的产出面就是这些，它是验收工具，不是解析器。
#[must_use]
pub fn extract_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut cursor = 0usize;
    while let Some(start) = find(bytes, cursor, b"stream\n") {
        let body = start + b"stream\n".len();
        let end = find(bytes, body, b"endstream").unwrap_or(bytes.len());
        cursor = end + b"endstream".len();
        extract_stream(&bytes[body..end], &mut out);
    }
    out
}

fn extract_stream(stream: &[u8], out: &mut String) {
    let mut cjk = false;
    let mut at = 0usize;
    loop {
        let tf = find(stream, at, b"Tf");
        let tj = find(stream, at, b"Tj");
        let (offset, is_font) = match (tf, tj) {
            (Some(font), Some(show)) => (font.min(show), font <= show),
            (Some(font), None) => (font, true),
            (None, Some(show)) => (show, false),
            (None, None) => return,
        };
        if !delimited(stream, offset) {
            at = offset + 2;
            continue;
        }
        if is_font {
            cjk = font_before(stream, offset).is_some_and(|name| name == b"F2");
        } else if let Some(operand) = operand_before(stream, offset) {
            out.push_str(&if cjk {
                decode_utf16be(&operand)
            } else {
                decode_ascii(&operand)
            });
            // 每个 `Tj` 后补一个分隔符：一次 `show` 就是一个 run，不补的话
            // 「G1」与「47.500」会黏成「G147.500」，数字对账直接失真。文本包含
            // 关系不看空白（对账两侧都拆空白），所以补这个换行不会弄坏其它断言。
            out.push('\n');
        }
        at = offset + 2;
    }
}

/// 记号两侧必须是空白（或处于流首/流尾），否则只是字节巧合。
fn delimited(stream: &[u8], offset: usize) -> bool {
    let before = offset == 0 || (stream[offset - 1] as char).is_ascii_whitespace();
    let after = stream
        .get(offset + 2)
        .is_none_or(|&byte| (byte as char).is_ascii_whitespace());
    before && after
}

/// 从 `Tf` 往回跳过字号，取字体名（不带 `/`）。
fn font_before(stream: &[u8], at: usize) -> Option<&[u8]> {
    let mut index = skip_space_back(stream, at);
    index = skip_token_back(stream, index)?; // 字号
    index = skip_space_back(stream, index);
    let end = index;
    index = skip_token_back(stream, index)?; // 名字
    let name = &stream[index..end];
    (name.first() == Some(&b'/')).then(|| &name[1..])
}

/// 取 `Tj` 前的操作数并解成字节（literal 与 hex 两形）。
fn operand_before(stream: &[u8], at: usize) -> Option<Vec<u8>> {
    let end = skip_space_back(stream, at);
    if end == 0 {
        return None;
    }
    match stream[end - 1] {
        b')' => Some(literal_bytes(stream, end - 1)),
        b'>' => Some(hex_bytes(stream, end - 1)),
        _ => None,
    }
}

fn skip_space_back(stream: &[u8], at: usize) -> usize {
    let mut index = at;
    while index > 0 && (stream[index - 1] as char).is_ascii_whitespace() {
        index -= 1;
    }
    index
}

fn skip_token_back(stream: &[u8], at: usize) -> Option<usize> {
    let mut index = at;
    while index > 0 && !(stream[index - 1] as char).is_ascii_whitespace() {
        index -= 1;
    }
    (index < at).then_some(index)
}

fn decode_ascii(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| *byte as char).collect()
}

fn decode_utf16be(bytes: &[u8]) -> String {
    // 奇数字节的串不可能是合法 UTF-16BE：宁可丢这串，也不伪造一个字符。
    let usable = bytes.len() / 2 * 2;
    String::from_utf16_lossy(
        &bytes[..usable]
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect::<Vec<u16>>(),
    )
    .replace('\u{feff}', "")
}

fn find(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from + needle.len() > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| from + position)
}

/// 从闭括号往回找开括号（跳过转义、配平嵌套），再解出字面串的**字节**。
fn literal_bytes(bytes: &[u8], close: usize) -> Vec<u8> {
    let mut depth = 0i32;
    let mut index = close;
    let mut start = None;
    while index > 0 {
        let escaped = preceding_backslashes(bytes, index) % 2 == 1;
        if !escaped {
            match bytes[index] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        start = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        index -= 1;
    }
    let Some(open) = start else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = open + 1;
    while cursor < close {
        if bytes[cursor] == b'\\' {
            if let Some((byte, next)) = decode_escape(bytes, cursor, close) {
                out.push(byte);
                cursor = next;
                continue;
            }
        }
        out.push(bytes[cursor]);
        cursor += 1;
    }
    out
}

fn preceding_backslashes(bytes: &[u8], at: usize) -> usize {
    let mut count = 0usize;
    let mut index = at;
    while index > 0 && bytes[index - 1] == b'\\' {
        count += 1;
        index -= 1;
    }
    count
}

fn is_octdigit(byte: u8) -> bool {
    matches!(byte, b'0'..=b'7')
}

fn decode_escape(bytes: &[u8], at: usize, limit: usize) -> Option<(u8, usize)> {
    let next = at + 1;
    if next >= limit {
        return None;
    }
    let simple = match bytes[next] {
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b't' => Some(b'\t'),
        b'b' => Some(0x08),
        b'f' => Some(0x0c),
        b'(' => Some(b'('),
        b')' => Some(b')'),
        b'\\' => Some(b'\\'),
        _ => None,
    };
    if let Some(byte) = simple {
        return Some((byte, next + 1));
    }
    if is_octdigit(bytes[next]) {
        let mut value = 0u32;
        let mut cursor = next;
        while cursor < limit && cursor - next < 3 && is_octdigit(bytes[cursor]) {
            value = value * 8 + (bytes[cursor] - b'0') as u32;
            cursor += 1;
        }
        return Some((u8::try_from(value).ok()?, cursor));
    }
    None
}

/// 从 `>` 往回找到 `<`，取回 hex 串的**字节**（两个 hex 位 = 一个字节）。
fn hex_bytes(bytes: &[u8], close: usize) -> Vec<u8> {
    let mut index = close;
    while index > 0 && !matches!(bytes[index], b'<' | b'/' | b'[' | b'(') {
        index -= 1;
    }
    if bytes.get(index) != Some(&b'<') {
        return Vec::new();
    }
    let digits = &bytes[index + 1..close];
    if digits.iter().any(|byte| !byte.is_ascii_hexdigit()) || digits.len() % 2 != 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    let mut cursor = 0usize;
    while cursor + 1 < digits.len() {
        let (Some(high), Some(low)) = (
            char::from(digits[cursor]).to_digit(16),
            char::from(digits[cursor + 1]).to_digit(16),
        ) else {
            return Vec::new();
        };
        out.push(((high << 4) | low) as u8);
        cursor += 2;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::html::Bar;

    fn document() -> Document {
        Document::from_markdown(
            "# GC 报告\n\n## 分臂汇总\n\n| GC | STW |\n| --- | --- |\n| G1 | 47.500 |\n\
             - 限制：**采样窗口**未声明\n\n结论：STW 合计 47.500 ms，峰值 18.500 ms。\n",
        )
    }

    fn squeezed(text: &str) -> String {
        text.chars().filter(|ch| !ch.is_whitespace()).collect()
    }

    #[test]
    fn the_logical_lines_reproduce_the_block_model_exactly() {
        let doc = document();
        let cells: Vec<String> = lines(&doc)
            .into_iter()
            .flat_map(|line| line.cells)
            .collect();
        assert_eq!(cells, doc.plain_lines(), "PDF 的行模型必须与块模型逐字同序");
    }

    #[test]
    fn wrapping_never_drops_a_non_space_character() {
        let long = "这是一段很长的中文文本，用来验证折行不会吃字；ASCII word 也一起验。";
        let joined: String = wrap(long, 10.5, 120.0).join("");
        assert_eq!(
            squeezed(&joined),
            squeezed(long),
            "折行只改换行点，不改字符"
        );
        assert!(wrap("", 10.5, 120.0).len() == 1, "空文本也要占一行");
    }

    #[test]
    fn an_oversized_token_is_split_rather_than_run_off_the_page() {
        // 真渲染器探到的缺陷（见 [`wrap`] 注释）：一个比整页还宽的 token 不得
        // 直接排版，否则它冲出页面右界；但硬切又不准吃字。
        let monster = "supercalifragilisticexpialidociousandthen some more words";
        let max = 60.0;
        let lines = wrap(monster, 9.0, max);
        assert!(
            lines.len() > 2,
            "宽位不够时必须切开，实测 {} 段",
            lines.len()
        );
        for line in &lines {
            assert!(
                text_width(line, 9.0) <= max + f32::EPSILON,
                "折出来的一段仍然超宽：{line:?}",
            );
        }
        assert_eq!(
            squeezed(&lines.join("")),
            squeezed(monster),
            "硬切只加换行点，一个字符都不准丢",
        );
    }

    /// 从字节流里取第一个 `/MediaBox` 后面的数组文本（页幅读回，不看内部写法）。
    fn media_box(bytes: &[u8]) -> String {
        let at = bytes
            .windows(b"MediaBox".len())
            .position(|window| window == b"MediaBox")
            .expect("页对象字典里应有 MediaBox");
        let end = (at + b"MediaBox".len() + 48).min(bytes.len());
        String::from_utf8_lossy(&bytes[at..end]).into_owned()
    }

    #[test]
    fn a_wide_table_forces_the_whole_document_to_landscape() {
        // 三重互斥的落点：竖版 483pt 里「不把数字切开」「不重复表头文字」「保住真表格
        // 形」不能同时成立，所以宽表的正解是整份转横向——堆叠形会把列名重复成每列一组
        // 的前缀（GD-P30 分臂表的 `occ p95` 就是数字），横向才既留得住表格又留得住口径。
        let header: Vec<String> = (1..=14).map(|n| format!("h{n:02}")).collect();
        let body: Vec<String> = (1..=14).map(|_| "1234.5".to_string()).collect();
        let markdown = format!(
            "# 宽表报告\n\n| {} |\n| {} |\n| {} |\n",
            header.join(" | "),
            header.iter().map(|_| "---").collect::<Vec<_>>().join(" | "),
            body.join(" | "),
        );
        let doc = Document::from_markdown(&markdown);
        let model = lines(&doc);
        assert!(
            flow(&model, PORTRAIT).1,
            "14 列在竖版可用宽内守不住 token 边界，必须回报放不下"
        );
        let (items, stacked) = flow(&model, LANDSCAPE);
        assert!(!stacked, "横向可用宽应容得下这张表，不必退到堆叠形");
        assert!(
            items.iter().any(|item| matches!(item, Item::Row { .. })),
            "横向必须保住真表格形（按列主序发流的源行条目）"
        );

        let bytes = to_pdf(&doc, &[]).expect("宽表也要能产出");
        let box_wide = media_box(&bytes);
        assert!(
            box_wide.find("842") < box_wide.find("595"),
            "页面应转横向（842 为长边），实测 MediaBox：{box_wide}"
        );

        // 反向纪律：窄表不得无故转横向——横向是「放不下」的补救，不是默认版面。
        let narrow = media_box(&to_pdf(&document(), &[]).expect("窄表产出"));
        assert!(
            narrow.find("595") < narrow.find("842"),
            "两列表格留在竖版即可，实测 MediaBox：{narrow}"
        );
    }

    #[test]
    fn a_generated_pdf_carries_every_body_token() {
        let doc = document();
        let bytes = to_pdf(&doc, &[]).expect("无图表也应能产出");
        assert!(bytes.starts_with(b"%PDF-"), "产出必须是 PDF 字节流");
        let text = extract_text(&bytes);
        for line in doc.plain_lines() {
            assert!(
                squeezed(&text).contains(&squeezed(&line)),
                "PDF 里丢了正文内容 {line:?}：{text}"
            );
        }
    }

    #[test]
    fn the_cjk_run_goes_through_the_type0_font_as_utf16be() {
        let doc = document();
        let bytes = to_pdf(&doc, &[]).expect("产出");
        // 字体声明在场：非 ASCII 段只能走 STSong-Light / UniGB-UCS2-H 这一支。
        let raw = String::from_utf8_lossy(&bytes);
        assert!(raw.contains("STSong-Light") && raw.contains("UniGB-UCS2-H"));
        // 具体校一个中文词的 UTF-16BE hex：「限制：」= 9650 5236 FF1A。
        assert!(
            raw.contains("96505236FF1A"),
            "中文段没按 UTF-16BE 写入：{raw}"
        );
    }

    #[test]
    fn charts_are_rendered_as_text_and_still_reject_out_of_source_numbers() {
        let doc = document();
        let chart = Chart {
            title: "分臂汇总",
            unit: "ms",
            bars: vec![Bar {
                label: "G1",
                value: 47.5,
                displayed: "47.500",
            }],
        };
        let bytes = to_pdf(&doc, std::slice::from_ref(&chart)).expect("同源图表应能产出");
        let text = extract_text(&bytes);
        assert!(
            squeezed(&text).contains("G1=47.500"),
            "图表摘要要落进 PDF：{text}"
        );
        assert!(
            squeezed(&text).contains("R-88"),
            "限制句必须随图表一起写进 PDF"
        );

        let forged = Chart {
            title: "分臂汇总",
            unit: "ms",
            bars: vec![Bar {
                label: "G1",
                value: 95.0,
                displayed: "95.000",
            }],
        };
        assert_eq!(
            to_pdf(&doc, std::slice::from_ref(&forged)).expect_err("不同源必须拒"),
            ExportError::ChartOutOfSource {
                chart: "分臂汇总".to_string(),
                displayed: "95.000".to_string(),
            }
        );
    }

    #[test]
    fn an_empty_document_produces_no_file() {
        let doc = Document::from_markdown("\n\n");
        assert_eq!(
            to_pdf(&doc, &[]).expect_err("空正文不产出"),
            ExportError::EmptyDocument
        );
    }

    #[test]
    fn a_long_report_splits_into_pages_without_losing_order() {
        let mut markdown = String::from("# 长报告\n\n");
        for index in 0..400 {
            markdown.push_str(&format!("- 第 {index} 行正文，用来撑到多页。\n"));
        }
        let doc = Document::from_markdown(&markdown);
        let bytes = to_pdf(&doc, &[]).expect("产出");
        // 页对象计数：页树写的是 `/Type /Pages`，不能混进来。
        let mut pages = 0usize;
        let mut at = 0usize;
        while let Some(offset) = find(&bytes, at, b"/Type /Page") {
            let next = bytes
                .get(offset + b"/Type /Page".len())
                .copied()
                .unwrap_or(b'\n');
            if next != b's' {
                pages += 1;
            }
            at = offset + 1;
        }
        assert!(pages >= 2, "400 行至少该分页，实测页对象数 {pages}");
        let text = extract_text(&bytes);
        let squeezed_text = squeezed(&text);
        // 跨页不能丢行、也不能乱序：首尾与中间行都按原序命中。
        for index in [0usize, 137, 399] {
            assert!(
                squeezed_text.contains(&format!("第{index}行正文")),
                "第 {index} 行在分页后丢了或乱了"
            );
        }
        assert!(
            squeezed_text.find("第0行正文") < squeezed_text.find("第399行正文"),
            "页间顺序必须保持"
        );
    }
}
