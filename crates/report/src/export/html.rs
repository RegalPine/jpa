//! HTML 导出（P9 计划 §Stage 8 / C10）：零依赖模板 + HTML escape + SVG 内嵌。
//!
//! 三条硬约束写在这里而不是别处：
//! 1. **零依赖**（计划 **O7** 只给了两个新依赖名额，都已用完）——模板、转义、
//!    SVG 全部自研，不引 `maud`/`askama`/`pulldown-cmark`。
//! 2. **数字只有一个出处**：图表 [`Chart`] 的每条显示值必须能在正文里原样找到
//!    （[`Document::corpus`]），找不到就拒产出。HTML 里出现一个 Markdown 里没有的
//!    数字，等价于交付物自己造数。
//! 3. **单文件自包含**：CSS 内联、SVG 内联，报告要能当邮件附件与离线包里的
//!    一个 `.html` 直接打开（JPA-09-003 §4.2 的离线交付前提）。

use super::{Document, ExportError};

/// 图表宽度（SVG 用户单位；正文表格不受它影响）。
const CHART_WIDTH: f64 = 460.0;
/// 每根条的高度与间距。
const BAR_HEIGHT: f64 = 18.0;
const BAR_GAP: f64 = 10.0;
/// 左侧标签列宽度。
const LABEL_WIDTH: f64 = 150.0;

/// 一根条。
#[derive(Debug, Clone, PartialEq)]
pub struct Bar<'a> {
    /// 条目标签（必须与正文同一措辞，本层不改写它）。
    pub label: &'a str,
    /// 参与比例计算的数值。
    pub value: f64,
    /// **出现在正文里的那个显示值**（例如 `47.500`）；对账对的是它，不是 `value`，
    /// 因为显示精度是渲染层的口径（见入口文档 D-336 的三位小数让步）。
    pub displayed: &'a str,
}

/// 一张条形图。渲染层只支持这一种图形：报告里能被误读成「图说假话」的只有
/// 「柱子长短 vs 表里数字」，折线/饼图在 11 域报告里没有对应物，不预留。
#[derive(Debug, Clone, PartialEq)]
pub struct Chart<'a> {
    /// 图标题，同时是 `<figcaption>` 与对账锚点。
    pub title: &'a str,
    /// 单位后缀（只用于 `<title>` 提示文本，不参与任何数字）。
    pub unit: &'a str,
    /// 条目，按正文出现顺序给（本层不排序——排序会让「图上第 2 条」与
    /// 「表里第 2 行」不是同一条）。
    pub bars: Vec<Bar<'a>>,
}

/// Markdown 报告 → 单文件 HTML。
pub fn to_html(document: &Document, charts: &[Chart<'_>]) -> Result<String, ExportError> {
    if document.blocks.is_empty() {
        return Err(ExportError::EmptyDocument);
    }
    verify_charts(document, charts)?;
    let title = document
        .blocks
        .iter()
        .find_map(|block| match block {
            super::Block::Heading { level: 1, text } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "JPA 分析报告".to_string());

    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n");
    out.push_str("<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"generator\" content=\"jpa-report\">\n");
    out.push_str(&format!("<title>{}</title>\n", escape(&title)));
    out.push_str(STYLE);
    out.push_str("</head>\n<body>\n<main class=\"report\">\n");
    for block in &document.blocks {
        match block {
            super::Block::Heading { level, text } => {
                let tag = format!("h{}", level.clamp(&1, &6));
                out.push_str(&format!("<{tag}>{}</{tag}>\n", inline(text)));
            }
            super::Block::Items(items) => {
                out.push_str("<ul>\n");
                for item in items {
                    out.push_str(&format!("<li>{}</li>\n", inline(item)));
                }
                out.push_str("</ul>\n");
            }
            super::Block::Table { header, rows } => {
                out.push_str("<table>\n<thead><tr>");
                for cell in header {
                    out.push_str(&format!("<th>{}</th>", inline(cell)));
                }
                out.push_str("</tr></thead>\n<tbody>\n");
                for row in rows {
                    out.push_str("<tr>");
                    for cell in row {
                        out.push_str(&format!("<td>{}</td>", inline(cell)));
                    }
                    out.push_str("</tr>\n");
                }
                out.push_str("</tbody>\n</table>\n");
            }
            super::Block::Paragraph(text) => {
                out.push_str(&format!("<p>{}</p>\n", inline(text)));
            }
        }
    }
    for chart in charts {
        out.push_str(&figure(chart));
    }
    out.push_str(FOOTER);
    out.push_str("</main>\n</body>\n</html>\n");
    Ok(out)
}

/// 图表对账：标题与每条显示值都必须能在正文里找到。**HTML 与 PDF 共用这一个实现**
/// （`pdf.rs` 直接 `use` 它）：两种格式各写一遍就会有一条松一条紧的日子。
pub(crate) fn verify_charts(document: &Document, charts: &[Chart<'_>]) -> Result<(), ExportError> {
    let corpus = document.corpus();
    for chart in charts {
        if !corpus.contains(chart.title) {
            return Err(ExportError::ChartOutOfSource {
                chart: chart.title.to_string(),
                displayed: chart.title.to_string(),
            });
        }
        for bar in &chart.bars {
            if !corpus.contains(bar.displayed) {
                return Err(ExportError::ChartOutOfSource {
                    chart: chart.title.to_string(),
                    displayed: bar.displayed.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// 一张图：`<figure>` + 内联 `<svg>` + `<figcaption>`（标题原样重复一次，
/// 让「只看文本」的验收也能把图与正文对上）。
fn figure(chart: &Chart<'_>) -> String {
    let height = (chart.bars.len() as f64 * (BAR_HEIGHT + BAR_GAP) + BAR_GAP).max(1.0);
    let max = chart
        .bars
        .iter()
        .map(|bar| bar.value)
        .fold(f64::NEG_INFINITY, f64::max);
    let scale = if max > 0.0 {
        (CHART_WIDTH - LABEL_WIDTH - 60.0) / max
    } else {
        0.0
    };
    let mut out = String::new();
    out.push_str(&format!(
        "<figure class=\"chart\">\n<svg role=\"img\" width=\"{CHART_WIDTH}\" height=\"{height:.0}\" \
         viewBox=\"0 0 {CHART_WIDTH} {height:.0}\" xmlns=\"http://www.w3.org/2000/svg\">\n\
         <title>{}</title>\n",
        escape(&format!(
            "{}（单位：{}）",
            chart.title,
            if chart.unit.is_empty() {
                "—"
            } else {
                chart.unit
            }
        ))
    ));
    for (index, bar) in chart.bars.iter().enumerate() {
        let y = BAR_GAP + index as f64 * (BAR_HEIGHT + BAR_GAP);
        let width = (bar.value.max(0.0) * scale).min(CHART_WIDTH - LABEL_WIDTH - 60.0);
        out.push_str(&format!(
            "<text x=\"0\" y=\"{:.1}\" class=\"bar-label\">{}</text>\n",
            y + BAR_HEIGHT * 0.75,
            inline(bar.label)
        ));
        out.push_str(&format!(
            "<rect x=\"{LABEL_WIDTH}\" y=\"{y:.1}\" width=\"{width:.1}\" height=\"{BAR_HEIGHT}\" \
             class=\"bar\"/>\n",
        ));
        out.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" class=\"bar-value\">{}</text>\n",
            LABEL_WIDTH + width + 6.0,
            y + BAR_HEIGHT * 0.75,
            inline(bar.displayed)
        ));
    }
    out.push_str("</svg>\n");
    out.push_str(&format!(
        "<figcaption>{}（数值与上表同源，未二次计算）</figcaption>\n</figure>\n",
        inline(chart.title)
    ));
    out
}

/// HTML 文本转义。顺序必须是先 `&`，否则会把后面产生的实体再转一遍。
///
/// 只转四枚（`&` `<` `>` `"`）而不转 `'`：本层**从不把文本送进单引号属性**（属
/// 性值只有常量类名与数字，见 [`figure`]），多转一枚只会让 `extract_text` 多一个
/// 反解分支而不得到任何防护。若后续引入带文本的属性面，这一行必须连带改掉。
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

/// 先转义、再把 `**粗体**` 与 `` `代码` `` 换成标签。转义不会引入 `*` 或反引号，
/// 所以这个顺序是安全的（反过来就会把 `<code>` 转成实体）。
#[must_use]
pub fn inline(text: &str) -> String {
    let escaped = escape(text);
    let mut out = String::with_capacity(escaped.len());
    let mut chars = escaped.chars().peekable();
    let mut bold = false;
    let mut code = false;
    while let Some(ch) = chars.next() {
        if ch == '*' && chars.peek() == Some(&'*') {
            chars.next();
            out.push_str(if bold { "</strong>" } else { "<strong>" });
            bold = !bold;
            continue;
        }
        if ch == '`' {
            out.push_str(if code { "</code>" } else { "<code>" });
            code = !code;
            continue;
        }
        out.push(ch);
    }
    out
}

/// 从 HTML 里取回可见文本（验收对账与「文本检索命中」用例用；不是给终端用户的功能）。
/// `<style>` / `<script>` 整块跳过，其余标签替成换行，最后反解实体。
#[must_use]
pub fn extract_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(index) = rest.find('<') {
        out.push_str(&rest[..index]);
        out.push('\n');
        let tail = &rest[index..];
        let skipped = ["style", "script"]
            .into_iter()
            .find(|tag| tail[1..].starts_with(*tag));
        rest = if let Some(tag) = skipped {
            let close = format!("</{tag}>");
            match tail.find(&close) {
                Some(at) => &tail[at + close.len()..],
                None => "",
            }
        } else {
            match tail.find('>') {
                Some(at) => &tail[at + 1..],
                None => "",
            }
        };
    }
    out.push_str(rest);
    // 实体反解（只需本层自己会产出的那几个，顺序与 `escape` 相反）。
    out.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

const STYLE: &str = concat!(
    "<style>\n",
    ":root{color-scheme:light}\n",
    "body{margin:0;padding:24px;background:#f5f6f8;",
    "font:14px/1.6 -apple-system,\"PingFang SC\",\"Microsoft YaHei\",sans-serif;color:#1c1f24}\n",
    "main.report{max-width:900px;margin:0 auto;background:#fff;padding:32px 40px;",
    "border:1px solid #dfe1e6;border-radius:6px}\n",
    "h1{font-size:22px;margin:0 0 20px}\n",
    "h2{font-size:18px;margin:28px 0 10px;border-bottom:1px solid #eceef1;padding-bottom:6px}\n",
    "h3{font-size:15px;margin:20px 0 8px}\n",
    "table{border-collapse:collapse;margin:12px 0;width:100%;font-variant-numeric:tabular-nums}\n",
    "th,td{border:1px solid #dfe1e6;padding:6px 8px;text-align:left;vertical-align:top}\n",
    "th{background:#f0f2f5;font-weight:600}\n",
    "ul{margin:8px 0 8px 20px;padding:0}\n",
    "li{margin:2px 0}\n",
    "code{background:#f0f2f5;padding:1px 4px;border-radius:3px}",
    "font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12px\n",
    "figure.chart{margin:20px 0}\n",
    "figcaption{color:#5b6470;font-size:12px;margin-top:6px}\n",
    "rect.bar{fill:#3b7ddd}\n",
    "text.bar-label,text.bar-value{font-size:12px;fill:#1c1f24}\n",
    "footer{margin-top:28px;color:#5b6470;font-size:12px;border-top:1px solid #eceef1;",
    "padding-top:10px}\n",
    "</style>\n",
);

const FOOTER: &str = concat!(
    "<footer>本 HTML 由报告渲染器产出的同一份 Markdown 转换而来：所有数字、限制句与",
    "<code>N/A</code> 均原样透传，导出层不做二次计算与二次判定。</footer>\n",
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::Block;

    fn document() -> Document {
        Document::from_markdown(
            "# GC 报告\n\n## 分臂汇总\n\n| GC | STW |\n| --- | --- |\n| G1 | 47.500 |\n\
             - 限制：**采样窗口**未声明\n",
        )
    }

    #[test]
    fn escaping_covers_the_four_shapes_text_can_reach() {
        assert_eq!(
            escape("<a href=\"x\">&b</a>"),
            "&lt;a href=&quot;x&quot;&gt;&amp;b&lt;/a&gt;"
        );
        // 先转义再上标记：行内代码里的 `<tag>` 仍被转义（不会变成真标签），而标记
        // 自己换成标签——两个方向都不能漏。
        assert_eq!(
            inline("**峰值** `18.500 ms` 与 `<tag>`"),
            "<strong>峰值</strong> <code>18.500 ms</code> 与 <code>&lt;tag&gt;</code>"
        );
    }

    #[test]
    fn the_block_model_carries_headings_tables_and_items() {
        let doc = document();
        assert!(matches!(
            doc.blocks.first(),
            Some(Block::Heading { level: 1, text }) if text == "GC 报告"
        ));
        let table = doc
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::Table { header, rows } => Some((header.clone(), rows.clone())),
                _ => None,
            })
            .expect("表格必须解析出来");
        assert_eq!(table.0, vec!["GC", "STW"]);
        assert_eq!(table.1, vec![vec!["G1", "47.500"]]);
        // 块模型存的是**显示值**：粗体标记在 `plain()` 里已被剥掉（PDF 侧无粗体
        // CJK 字体可用，两种格式因此共享同一个不带标记的文本口径）。
        assert!(doc
            .plain_lines()
            .contains(&"限制：采样窗口未声明".to_string()));
        assert!(!doc.plain_lines().iter().any(|line| line.contains("**")));
    }

    #[test]
    fn a_chart_value_absent_from_the_body_is_refused() {
        let chart = Chart {
            title: "分臂汇总",
            unit: "ms",
            bars: vec![Bar {
                label: "G1",
                value: 95.0,
                displayed: "95.000",
            }],
        };
        // 正文里 STW 是 47.500，图却画 95.000 ⇒ 等于图表自己出数，必须拒。
        let err =
            to_html(&document(), std::slice::from_ref(&chart)).expect_err("不同源的图表不得产出");
        assert_eq!(
            err,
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
            to_html(&doc, &[]).expect_err("空正文要拒绝"),
            ExportError::EmptyDocument
        );
    }

    #[test]
    fn the_round_trip_keeps_every_visible_token() {
        let doc = document();
        let html = to_html(&doc, &[]).expect("无图表也应能产出");
        let text = extract_text(&html);
        for line in doc.plain_lines() {
            let stripped = line.replace('*', "");
            assert!(
                text.contains(&stripped),
                "HTML 里丢了正文内容 {stripped:?}：{text}"
            );
        }
    }
}
