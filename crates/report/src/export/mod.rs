//! 交付物导出（P9 计划 §Stage 8 / C10，入口文档 **D-338**）。
//!
//! # 为什么先转成「结构化文档模型」
//!
//! JPA-06-005 §11.3 写死了两句：「PDF 应由结构化文档模型生成，不应直接将桌面 UI
//! 截图作为主要报告内容」，以及 §3 的多格式清单「Markdown、HTML、PDF、JSON」。
//! 本层因此不做「把界面存成图片」那一类捷径，也不给每种格式各写一套取数：
//! **唯一输入是 11 份渲染器已经产出的 Markdown**，`Document::from_markdown` 把它
//! 解析成块模型，HTML 与 PDF 只是块模型的另外两个序列化器。这样
//! 「HTML/PDF 与 Markdown 语义一致」才是可证的（见 `tests/export_parity.rs`），
//! 而「同一个数字在三种格式里各自算一遍」这种漂移根本没有发生的余地。
//!
//! # 本层不做的事（与渲染层同一条纪律）
//!
//! - **不出数、不判定**：一个数字都不自己算。图表（[`Chart`]）的每个数值都必须
//!   能在正文里原样找到，找不到就 [`ExportError::ChartOutOfSource`] 拒绝出图——
//!   否则「图里 3.2、表里 2.6667」这类交付物事故没有任何东西能拦住。
//! - **不改口径**：限制句、caveats、`N/A` 一律照抄。O6 的「诊断类限制原样透传」
//!   在三种格式里都必须成立，所以这里连「省略空段」都不做。

pub mod html;
pub mod pdf;

pub use html::{to_html, Bar, Chart};
pub use pdf::to_pdf;

/// 两侧的文本提取器与 PDF 的逻辑行模型。语义一致测试（`tests/export_parity.rs`）
/// 比的就是这三个出口与 [`Document::plain_lines`]：命名故意不带前缀的 `to_*`
/// 对称，因为「谁从谁取」在测试里必须一眼可读。
pub use html::extract_text as html_text;
pub use pdf::{extract_text as pdf_text, lines as pdf_lines, Line as PdfLine, Style as PdfStyle};

/// 导出面的失败。三枚都是「调用方给的东西不自洽」，不是渲染 bug。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// 正文一个字都没有：多半是调用方把空 `String` 传进来了。空交付物比报错更坏
    /// （读者会以为「报告说没问题」），所以拒绝而不是产一个空文件。
    EmptyDocument,
    /// 图表与正文不同源（见模块注释第二条）。
    ChartOutOfSource {
        /// 图表标题。
        chart: String,
        /// 正文里找不到的**那个串**：标题自身缺失时就是标题，否则是那条显示值。
        /// 两形共用一个字段，是因为调用方需要知道的只是「哪个字符串没出处」。
        displayed: String,
    },
    /// PDF 字节流写入失败（`pdf-writer` 侧的极限值/借用问题才会走到这里）。
    PdfFailed(String),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyDocument => f.write_str("报告正文为空，拒绝产出空交付物"),
            Self::ChartOutOfSource { chart, displayed } => write!(
                f,
                "图表「{chart}」的数值 {displayed} 在正文里找不到：交付物的数字只允许有一个出处"
            ),
            Self::PdfFailed(reason) => write!(f, "PDF 生成失败：{reason}"),
        }
    }
}

impl std::error::Error for ExportError {}

/// 块模型：Markdown 渲染结果的结构化形态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// `#`/`##`/`###` 标题。
    Heading {
        /// 层级，1 起。
        level: usize,
        /// 去掉 `#` 与首尾空白的标题文本。
        text: String,
    },
    /// 连续的 `- ` 列表（渲染器用它承载 caveats、限制清单与「键：值」行）。
    Items(Vec<String>),
    /// 表格：`header` 来自表头行，`rows` 是数据行。渲染器的表格一律带 `|---|`
    /// 分隔行；没有分隔行的连续 `|` 行也按表格处理（第一行当表头），因为
    /// 那只会出现在「表头 + 数据」形态里。
    Table {
        /// 表头单元格。
        header: Vec<String>,
        /// 数据行。
        rows: Vec<Vec<String>>,
    },
    /// 既不是标题也不是列表/表格的整行文本。
    Paragraph(String),
}

/// 一份可导出的文档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// 渲染器产出的 Markdown 解析后的块序列。
    pub blocks: Vec<Block>,
}

impl Document {
    /// 解析渲染器产出的 Markdown。语法面刻意只覆盖 11 份渲染器真正用到的构造
    /// （标题 / 无序列表 / 竖线表格 / 粗体 / 行内代码）；解析器多支持一种语法，
    /// 就等于给「渲染器改了格式而导出没跟」留一条缝，所以宁可不扩展。
    pub fn from_markdown(markdown: &str) -> Self {
        let mut blocks = Vec::new();
        let mut items: Vec<String> = Vec::new();
        let mut table: Option<(Vec<String>, Vec<Vec<String>>)> = None;
        for raw in markdown.lines() {
            let line = raw.trim_end();
            if line.trim().is_empty() {
                flush_items(&mut items, &mut blocks);
                flush_table(&mut table, &mut blocks);
                continue;
            }
            if let Some(level) = heading_level(line) {
                flush_items(&mut items, &mut blocks);
                flush_table(&mut table, &mut blocks);
                blocks.push(Block::Heading {
                    level,
                    text: plain(&line[level + 1..]),
                });
                continue;
            }
            if let Some(item) = line.strip_prefix("- ") {
                flush_table(&mut table, &mut blocks);
                items.push(plain(item));
                continue;
            }
            if is_table_line(line) {
                flush_items(&mut items, &mut blocks);
                let cells = split_row(line);
                if is_separator_row(&cells) {
                    continue;
                }
                match &mut table {
                    None => table = Some((cells, Vec::new())),
                    Some((_, rows)) => rows.push(cells),
                }
                continue;
            }
            flush_items(&mut items, &mut blocks);
            flush_table(&mut table, &mut blocks);
            blocks.push(Block::Paragraph(plain(line)));
        }
        flush_items(&mut items, &mut blocks);
        flush_table(&mut table, &mut blocks);
        Self { blocks }
    }

    /// 全部可见文本行（标题、列表项、表格单元格、段落）。语义一致测试比的就是这个
    /// 集合与 HTML / PDF 侧提取出的集合。
    #[must_use]
    pub fn plain_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Heading { text, .. } | Block::Paragraph(text) => out.push(text.clone()),
                Block::Items(items) => out.extend(items.iter().cloned()),
                Block::Table { header, rows } => {
                    out.extend(header.iter().cloned());
                    for row in rows {
                        out.extend(row.iter().cloned());
                    }
                }
            }
        }
        out
    }

    /// 正文的纯文本形态（块序保持，表格按 ` | ` 拼行）——给「只吃文本」的消费者
    /// 与 PDF 的无字体回退路径用。
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            match block {
                Block::Heading { level, text } => {
                    out.push_str(&format!("{}{text}\n", "#".repeat(*level)));
                }
                Block::Items(items) => {
                    for item in items {
                        out.push_str(&format!("- {item}\n"));
                    }
                }
                Block::Table { header, rows } => {
                    out.push_str(&format!("| {} |\n", header.join(" | ")));
                    for row in rows {
                        out.push_str(&format!("| {} |\n", row.join(" | ")));
                    }
                }
                Block::Paragraph(text) => out.push_str(&format!("{text}\n")),
            }
        }
        out
    }

    /// 把所有可见文本拼成一个可查找的字符串（图表对账用）。
    #[must_use]
    fn corpus(&self) -> String {
        self.plain_lines().join("\n")
    }
}

/// 攒下的列表项成块落账（空列表不落，避免导出层出现空元素）。
fn flush_items(items: &mut Vec<String>, blocks: &mut Vec<Block>) {
    if !items.is_empty() {
        blocks.push(Block::Items(std::mem::take(items)));
    }
}

/// 攒下的表格行成块落账（`header` 取第一行，与 Markdown 语义一致）。
fn flush_table(table: &mut Option<(Vec<String>, Vec<Vec<String>>)>, blocks: &mut Vec<Block>) {
    if let Some((header, rows)) = table.take() {
        blocks.push(Block::Table { header, rows });
    }
}

/// 去掉粗体与行内代码标记，得到「读者看到的文本」。竖线转义 `\|` 在这里还原成
/// `|`——块模型存的是显示值，不是 Markdown 源文。
fn plain(text: &str) -> String {
    text.replace("\\|", "|")
        .replace("**", "")
        .replace('`', "")
        .trim()
        .to_string()
}

fn heading_level(line: &str) -> Option<usize> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && line.get(hashes..).is_some_and(|rest| rest.starts_with(' ')) {
        Some(hashes)
    } else {
        None
    }
}

fn is_table_line(line: &str) -> bool {
    line.starts_with('|') && line.ends_with('|') && line.matches('|').count() >= 2
}

/// 按**未转义**的竖线切列：渲染器把单元格里出现的竖线写成 `\|`，那些不是分隔符。
fn split_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_matches('|');
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            // 上一个字符是反斜杠：本字符属于转义序列，原样留着（`plain` 负责把
            // `\|` 还原成 `|`），不当分隔符。
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                current.push('\\');
                escaped = true;
            }
            '|' => {
                cells.push(plain(&current));
                current = String::new();
            }
            other => current.push(other),
        }
    }
    cells.push(plain(&current));
    cells
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells
            .iter()
            .all(|cell| !cell.is_empty() && cell.chars().all(|c| matches!(c, '-' | ':' | ' ')))
}
