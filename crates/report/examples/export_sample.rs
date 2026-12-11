//! 导出层的仓内真消费者：把 GD-P30 的 GC 报告同时落成 Markdown / HTML / PDF 三件制品。
//!
//! # 为什么是这个文件而不是 CLI 子命令
//!
//! 入口文档 **D-340** 的裁定：`ReportFormat` 的词表面是**契约面**（CLI 报错文本、
//! Skill 产物字段、POC-16 冻结集的 `format` 取值都在用它），本轮 O5 不许动冻结集，
//! 所以 HTML/PDF 不扩成 `--format` 的用户可见取值。但「库出口」如果不被任何东西消费，
//! 就与死代码同形——本 example 就是那个消费点，并且它服务的正是计划 §Stage 9 的
//! `34-release-smoke` 步：该步要求「产真制品 + 复核 sha256」，制品由这里落盘，
//! 摘要由 shell 侧 `shasum -a 256` 复核（不在本 crate 引入第二个哈希实现）。
//!
//! # 用法
//!
//! ```text
//! cargo run -p jpa-report --offline --example export_sample -- <输出目录>
//! ```
//!
//! 退出码非 0 的两种情况：读不到夹具、或导出层拒了（空正文 / 图表不同源）。
//! 这里刻意**不吞错**——烟雾步要看见的是「导出层拒了」而不是「产出一个空文件」。

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jpa_application::gc_service::{GcAnalyzeOptions, GcService};
use jpa_report::export::{to_html, to_pdf, Document};
use jpa_report::GcReport;

fn main() -> ExitCode {
    let out_dir = std::env::args().nth(1).map_or_else(
        || PathBuf::from("target/report-export-sample"),
        PathBuf::from,
    );
    match emit(&out_dir) {
        Ok(files) => {
            for (name, bytes) in files {
                println!("{name}: {bytes} 字节");
            }
            println!("落盘目录：{}", out_dir.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("导出失败：{error}");
            ExitCode::FAILURE
        }
    }
}

/// 三份制品一起落盘，返回 `(文件名, 字节数)`。
///
/// Markdown 也落一份不是为了「多一个格式」，而是烟雾步要能对账「HTML/PDF 与正文同源」——
/// 没有正文就没法比。
fn emit(out_dir: &Path) -> Result<Vec<(String, usize)>, String> {
    let fixture =
        fixture_path().ok_or_else(|| "GD-P30 夹具不在仓内（检查 tests/fixtures）".to_string())?;
    let report = GcService::default()
        .analyze_gc_log_file(&fixture, &GcAnalyzeOptions::default())
        .map_err(|error| format!("真出口失败：{error}"))?;
    let markdown = GcReport::new(&report).markdown();
    let document = Document::from_markdown(&markdown);
    // 图表传空切片：本 example 只校「正文能穿过导出层」，图形面由
    // `tests/export_parity.rs` 的同源/伪造两条用例覆盖。
    let html = to_html(&document, &[]).map_err(|error| error.to_string())?;
    let pdf = to_pdf(&document, &[]).map_err(|error| error.to_string())?;

    std::fs::create_dir_all(out_dir).map_err(|error| format!("建目录失败：{error}"))?;
    let artifacts = [
        ("report.md", markdown.into_bytes()),
        ("report.html", html.into_bytes()),
        ("report.pdf", pdf),
    ];
    let mut out = Vec::new();
    for (name, bytes) in artifacts {
        let path = out_dir.join(name);
        std::fs::write(&path, &bytes)
            .map_err(|error| format!("写 {} 失败：{error}", path.display()))?;
        out.push((name.to_string(), bytes.len()));
    }
    Ok(out)
}

/// 仓库根的夹具定位（与 `tests/export_parity.rs` 同一口径：从本文件往上两级）。
fn fixture_path() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)?;
    let candidate = root.join("tests/fixtures/gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log");
    candidate.exists().then_some(candidate)
}
