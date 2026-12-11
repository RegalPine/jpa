//! HTML / PDF 与 Markdown 的语义一致（P9 计划 §Stage 8 的 **DoD**：「HTML/PDF 对同一
//! report 语义一致测试」，入口文档 **D-338 / D-339**）。
//!
//! # 为什么这个文件必须存在，而不是只留 `src/export/*.rs` 里的单测
//!
//! 导出层的存在理由只有一个：**交付物不得比正文多说话**。单测用的是手搓 Markdown，
//! 它证明了解析器会干活，但证明不了「11 份渲染器的真实产物能穿过这条管道」。
//! 所以这里走真出口：`GcService::analyze_gc_log_file` 读入库夹具 GD-P30 →
//! `GcReport::markdown()` → `Document::from_markdown` → 两个序列化器
//! （PD-107 的同一纪律：口径漂移只在真链路上才现形）。
//!
//! # 四条对账口径
//!
//! 1. **文本集合**：Markdown 的每一行可见文本都必须同时出现在 HTML 与 PDF 里。
//! 2. **数字多重集**：三种格式里的数字（含小数）逐个计数必须完全相等——这一条
//!    拦的是「导出层顺手算了一个新数」，也是 O6「限制原样透传」的机器面。
//! 3. **同源图表**：能给图表的数值必须能在正文找到；不同源时 HTML 与 PDF
//!    必须以**同一个** `ChartOutOfSource` 拒绝，而不是一个拒一个放行。
//! 4. **版面裁定**：宽表不得为了塞进竖版而把数字切开或把表头重复——它只能整份
//!    转横向（入口文档 **D-342**）。这一条只有真夹具才能验，手搓表格验不到。

use jpa_application::gc_service::{GcAnalyzeOptions, GcService};
use jpa_report::export::{
    html_text, pdf_lines, pdf_text, to_html, to_pdf, Bar, Block, Chart, Document, ExportError,
};
use jpa_report::GcReport;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 入库夹具 GD-P30（POC-16 冻结用例 case-gc 的字节形态，见入口文档 D-336）。
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/report 的上两级是仓库根")
        .join("tests/fixtures/gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log")
}

/// 真出口产出的 GC 报告 Markdown。
fn gc_markdown() -> String {
    let path = fixture();
    assert!(path.exists(), "GD-P30 夹具必须在位：{}", path.display());
    let report = GcService::default()
        .analyze_gc_log_file(&path, &GcAnalyzeOptions::default())
        .expect("GD-P30 应能过真出口");
    GcReport::new(&report).markdown()
}

/// 把 `**粗体**` / 反引号之类 Markdown 标记也抹掉的纯文本口径（与块模型一致）。
fn squeezed(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '*' && *ch != '`')
        .collect()
}

/// 数字多重集：`47.500`、`4`、`2026` 都算一个 token，出现次数逐一对账。
fn numbers(text: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    let mut current = String::new();
    for ch in text.chars().chain(std::iter::once('\0')) {
        if ch.is_ascii_digit() || ch == '.' {
            current.push(ch);
            continue;
        }
        let token = current.trim_matches('.').to_string();
        if token.contains(|ch: char| ch.is_ascii_digit()) {
            *out.entry(token).or_insert(0) += 1;
        }
        current.clear();
    }
    out
}

#[test]
fn the_same_gc_report_carries_the_same_text_in_all_three_formats() {
    let markdown = gc_markdown();
    let document = Document::from_markdown(&markdown);
    let html = to_html(&document, &[]).expect("HTML 应能产出");
    let pdf = to_pdf(&document, &[]).expect("PDF 应能产出");
    let html_text = squeezed(&html_text(&html));
    let pdf_text = squeezed(&pdf_text(&pdf));

    assert!(
        !document.blocks.is_empty(),
        "GD-P30 的 Markdown 解析不出任何块：{markdown}"
    );
    for line in document.plain_lines() {
        let needle = squeezed(&line);
        if needle.is_empty() {
            continue;
        }
        assert!(html_text.contains(&needle), "HTML 丢了正文行 {line:?}");
        assert!(pdf_text.contains(&needle), "PDF 丢了正文行 {line:?}");
    }
    // PDF 的行模型与块模型逐字同序（这是「一致」的构造面，不是结果面）。
    let cells: Vec<String> = pdf_lines(&document)
        .into_iter()
        .flat_map(|line| line.cells)
        .collect();
    assert_eq!(cells, document.plain_lines());
}

#[test]
fn the_number_multiset_is_identical_across_markdown_html_and_pdf() {
    let markdown = gc_markdown();
    let document = Document::from_markdown(&markdown);
    let html = to_html(&document, &[]).expect("HTML");
    let pdf = to_pdf(&document, &[]).expect("PDF");
    let from_markdown = numbers(&document.plain_text());
    assert!(
        !from_markdown.is_empty(),
        "GD-P30 报告里一个数字都没有，这条对账就没意义了"
    );
    assert_eq!(
        from_markdown,
        numbers(&html_text(&html)),
        "HTML 的数字与正文不同源"
    );
    assert_eq!(
        from_markdown,
        numbers(&pdf_text(&pdf)),
        "PDF 的数字与正文不同源"
    );
}

#[test]
fn caveats_disclaimers_and_na_pass_through_unchanged() {
    // O6 的机器面：限制句与 `N/A` 在三种格式里必须原样在场，导出层一个都不省略。
    let markdown = gc_markdown();
    let document = Document::from_markdown(&markdown);
    let html = squeezed(&html_text(&to_html(&document, &[]).expect("HTML")));
    let pdf = squeezed(&pdf_text(&to_pdf(&document, &[]).expect("PDF")));
    let mut checked = 0usize;
    for line in document.plain_lines() {
        let is_limit = line.contains("N/A")
            || line.contains("未")
            || line.contains("限制")
            || line.contains("口径");
        if !is_limit {
            continue;
        }
        let needle = squeezed(&line);
        assert!(html.contains(&needle), "HTML 省略了限制行 {line:?}");
        assert!(pdf.contains(&needle), "PDF 省略了限制行 {line:?}");
        checked += 1;
    }
    assert!(
        checked >= 3,
        "GD-P30 报告里至少要三条限制句，实测 {checked} 条：{markdown}"
    );
}

#[test]
fn both_exporters_refuse_a_chart_value_that_the_body_does_not_have() {
    let markdown = gc_markdown();
    let document = Document::from_markdown(&markdown);
    // 图标题取正文里真在的一个二级标题：这条用例校的是「数值不自己出数」，
    // 标题自身缺失是下面另一条纪律。
    let title = document
        .blocks
        .iter()
        .find_map(|block| match block {
            Block::Heading { level: 2, text } => Some(text.clone()),
            _ => None,
        })
        .expect("GC 报告应有二级标题");
    let forged = Chart {
        title: &title,
        unit: "ms",
        bars: vec![Bar {
            label: "G1",
            value: 9_999.0,
            displayed: "9999.000",
        }],
    };
    let expected = ExportError::ChartOutOfSource {
        chart: title.clone(),
        displayed: "9999.000".to_string(),
    };
    assert_eq!(
        to_html(&document, std::slice::from_ref(&forged)).expect_err("HTML 必须拒"),
        expected
    );
    assert_eq!(
        to_pdf(&document, std::slice::from_ref(&forged)).expect_err("PDF 必须拒"),
        expected,
        "两个序列化器的对账纪律必须一模一样，不能一个松一个紧"
    );

    // 标题在正文里找不到也要拒：挂在文档上的图必须能在正文找到落点。
    let orphan = Chart {
        title: "正文里根本没有的图标题",
        unit: "ms",
        bars: Vec::new(),
    };
    let expected = ExportError::ChartOutOfSource {
        chart: "正文里根本没有的图标题".to_string(),
        displayed: "正文里根本没有的图标题".to_string(),
    };
    assert_eq!(
        to_html(&document, std::slice::from_ref(&orphan)).expect_err("HTML 必须拒 orphan"),
        expected
    );
    assert_eq!(
        to_pdf(&document, std::slice::from_ref(&orphan)).expect_err("PDF 必须拒 orphan"),
        expected
    );
}

#[test]
fn a_same_source_chart_is_rendered_as_bars_in_html_and_as_text_in_pdf() {
    // 计划 §Stage 8：PDF「图表以文本摘要呈现」——限制登记 R-88（计划原文写 R-86，
    // 该号已被 Desktop 渲染体量占用，见入口文档 D-339）。
    let markdown = gc_markdown();
    let document = Document::from_markdown(&markdown);
    let service = GcService::default();
    let report = service
        .analyze_gc_log_file(&fixture(), &GcAnalyzeOptions::default())
        .expect("真出口");
    let arm = report
        .arms
        .iter()
        .find(|arm| arm.stw_total_ms > 0.0)
        .expect("GD-P30 应有非零 STW 分臂");
    let displayed = format!("{:.3}", arm.stw_total_ms);
    // 图标题取正文里真在的一个二级标题：对账校的是「图不自己说话」，不是标题发明得对。
    let title = document
        .blocks
        .iter()
        .find_map(|block| match block {
            Block::Heading { level: 2, text } => Some(text.clone()),
            _ => None,
        })
        .expect("GC 报告应有二级标题");
    let chart = Chart {
        title: &title,
        unit: "ms",
        bars: vec![Bar {
            label: &arm.family,
            value: arm.stw_total_ms,
            displayed: &displayed,
        }],
    };
    let html = to_html(&document, std::slice::from_ref(&chart)).expect("同源图表应能出 HTML");
    assert!(
        html.contains("<svg") && html.contains("<rect"),
        "HTML 侧图表是真图形"
    );
    let bytes = to_pdf(&document, std::slice::from_ref(&chart)).expect("同源图表应能出 PDF");
    let raw = String::from_utf8_lossy(&bytes);
    assert!(
        !raw.contains("/XObject"),
        "PDF 不得内嵌图形对象（计划要求文本摘要）"
    );
    let pdf = squeezed(&pdf_text(&bytes));
    assert!(
        pdf.contains(&squeezed(&format!("{} = {}", arm.family, displayed))),
        "PDF 的图表文本摘要缺失"
    );
    assert!(pdf.contains("R-88"), "PDF 必须自己披露这条限制");
}

#[test]
fn the_wide_arm_table_is_kept_as_a_real_table_on_a_landscape_page() {
    // 真链路上的版面裁定（入口文档 D-342）：GD-P30 的分臂表有 16 列，竖版守不住，
    // 而堆叠形会把列名 `occ p95` 重复成数字出处——所以正解是整份转横向保住表格形。
    let markdown = gc_markdown();
    let document = Document::from_markdown(&markdown);
    let bytes = to_pdf(&document, &[]).expect("PDF");
    let at = bytes
        .windows(b"MediaBox".len())
        .position(|window| window == b"MediaBox")
        .expect("页对象应有 MediaBox");
    let head = String::from_utf8_lossy(&bytes[at..(at + 48).min(bytes.len())]).into_owned();
    assert!(
        head.contains("842") && head.find("842") < head.find("595"),
        "宽表报告应转横向版面，实测：{head}"
    );
    // 横向仍放不下才会退堆叠形；退了就等于承认表格形丢了，这条要当场响。
    let pdf = squeezed(&pdf_text(&bytes));
    let mut arms_seen = 0usize;
    for line in document.plain_lines() {
        if line.chars().all(|ch| ch.is_ascii_whitespace()) || line.is_empty() {
            continue;
        }
        if pdf.contains(&squeezed(&line)) {
            arms_seen += 1;
        }
    }
    assert!(arms_seen >= 30, "真表格形下可读回的单元格太少：{arms_seen}");
}

#[test]
fn neither_exporter_produces_an_artifact_for_an_empty_report() {
    // 空交付物比报错更坏：读者会以为「报告说没问题」。两个序列化器同一条纪律。
    let document = Document::from_markdown("\n\n");
    assert_eq!(
        to_html(&document, &[]).expect_err("HTML 必须拒空"),
        ExportError::EmptyDocument
    );
    assert_eq!(
        to_pdf(&document, &[]).expect_err("PDF 必须拒空"),
        ExportError::EmptyDocument
    );
}
