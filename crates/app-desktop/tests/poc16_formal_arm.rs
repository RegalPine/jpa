//! POC-16 **正式臂**的 Desktop 半边（JPA-09-004 §19.5 / 计划 §Stage 7 DoD）：
//! 同一份冻结用例经 **Desktop 数据模型 + 界面区块 + Skill 调用** 三条路径出数，
//! 逐字段等于 POC-16 冻结的 `expected.json`。
//!
//! # 为什么这一半住在 app-desktop
//!
//! 三入口是**平级**的：`app-cli → app-desktop` 是禁边（JPA-09-003 §4.7 CLI 不带
//! GUI 依赖），所以没有任何一个测试 crate 能同时 import 另外两个入口。三角形的
//! 闭合方式是两半各钉两条边、共享 Skill 臂作公共节点：
//!
//! | 文件 | 钉住的边 |
//! | --- | --- |
//! | `crates/app-cli/tests/poc16_formal_arm.rs` | CLI == 冻结期望、Skill == 冻结期望、CLI == Skill |
//! | 本文件 | Desktop 模型 == 冻结期望、Desktop 渲染文本 == 冻结期望、Desktop Skill == Desktop 模型 |
//!
//! 于是 CLI == Skill（CLI 侧证）+ Skill == Desktop（本侧证）⇒ 三入口全等。
//!
//! # 投影器为什么在两个文件里各写一份
//!
//! 抽成共享 test-support crate 要给 workspace 加第 40 个成员（计划 §4 的成员数
//! 断言是 39），且共享投影器会变成「第四个实现」——它一旦与某个出口的真实形态不符，
//! 两边的对账会同时错位而不报警。两份投影各自只依赖自己出口的产物结构，漂移时
//! 只会红一边，反而更容易定位。冻结判据（七字段、`round4`、严格相等）逐字同源。
//!
//! # 显示精度是本文件登记的唯一让步
//!
//! `GcReport::markdown()` 的分臂表固定三位小数（`fmt_opt_f64`）。本用例的七个冻结
//! 值（4 / 47.5 / 18.5 / 11.875 / 500 / 1.5 / 2.6667）都能被 3 位小数精确表示，
//! 故**文本臂也走严格相等**；唯一例外是 `freq /s` 这一格（0.044444… 显示成 0.044），
//! 因此按显示精度核对（±0.0005），`freq_per_min` 由同一行里精确出数的 `gc` 列与
//! `observed_span_ms` 行按冻结公式 `round4(count / window_minutes)` 反推。
//! 精度更高的字段（>3 位小数）一旦进冻结集，这条让步就必须改成结构化输出通道
//! （⇒ 入口文档登记的偏差行）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_app_desktop::{anchor, DesktopApp};
use serde_json::Value;

type Fields = BTreeMap<String, f64>;

const CASE: &str = "case-gc";
/// POC-16 冻结用例的 GC 日志形态（与 app-cli 侧同一份，见其模块头）。
const GC_LOG: &str = "gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

/// 舍入口径沿用冻结集（原型臂 `round4`），不在此重定义。
fn round4(v: f64) -> f64 {
    format!("{v:.4}").parse::<f64>().expect("f64 解析")
}

fn frozen_field_names() -> Vec<String> {
    let path = repo_root().join("poc/poc-16-cli-skill/fixtures/consistency-fields.json");
    let text = std::fs::read_to_string(&path).expect("consistency-fields.json 必须可读");
    let value: Value = serde_json::from_str(&text).expect("对账清单必须是合法 JSON");
    value[CASE]
        .as_array()
        .expect("case-gc 的清单必须是数组")
        .iter()
        .map(|v| v.as_str().expect("清单项必须是字符串").to_string())
        .collect()
}

fn frozen_expected() -> Fields {
    let path = repo_root()
        .join("poc/poc-16-cli-skill/fixtures/cases")
        .join(CASE)
        .join("expected.json");
    let text = std::fs::read_to_string(&path).expect("expected.json 必须可读");
    let value: Value = serde_json::from_str(&text).expect("expected.json 必须是合法 JSON");
    value["fields"]
        .as_object()
        .expect("fields 必须是对象")
        .iter()
        .map(|(key, v)| {
            (
                key.clone(),
                v.as_f64()
                    .unwrap_or_else(|| panic!("冻结字段 {key} 必须是数字")),
            )
        })
        .collect()
}

fn assemble(count: f64, total: f64, max: f64, avg: f64, reclaim_mb: f64, window: f64) -> Fields {
    let mut fields = Fields::new();
    fields.insert("count".into(), count);
    fields.insert("total_pause_ms".into(), total);
    fields.insert("max_pause_ms".into(), max);
    fields.insert("avg_pause_ms".into(), avg);
    fields.insert("reclaimed_total_mb".into(), reclaim_mb);
    fields.insert("window_minutes".into(), window);
    fields.insert("freq_per_min".into(), round4(count / window));
    fields
}

fn num(object: &Value, key: &str) -> f64 {
    object[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} 必须是数字，实际 {}", object[key]))
}

/// 臂一：Desktop 数据模型（`app.page.artifacts.gc` = 真出口的 `GcAnalysisReport`）。
fn project_model(report: &Value) -> Fields {
    let arm = &report["arms"][0];
    assemble(
        num(arm, "gc_cycles"),
        num(arm, "stw_total_ms"),
        num(arm, "max_pause_ms"),
        num(arm, "avg_pause_ms"),
        num(arm, "reclaimed_total_bytes") / 1_048_576.0,
        (num(report, "observed_end_ms") - num(report, "observed_start_ms")) / 60_000.0,
    )
}

/// 单元格解析（`N/A` 直接判红：冻结用例的每一个数都必须能出数）。
fn cell(row: &[&str], index: usize, column: &str) -> f64 {
    row[index]
        .parse::<f64>()
        .unwrap_or_else(|error| panic!("{column} 列不是数字（{:?}）: {error}", row[index]))
}

/// 臂二：从**排版出来的 Markdown 文本**投影（用户看得见的那一份）。
fn project_rendered(lines: &[String]) -> Fields {
    let span_line = lines
        .iter()
        .find(|line| line.starts_with("- observed_span_ms = "))
        .unwrap_or_else(|| panic!("统计窗口段必须有 observed_span_ms: {lines:?}"));
    let span_ms: f64 = span_line
        .trim_start_matches("- observed_span_ms = ")
        .parse()
        .expect("observed_span_ms 必须是整数毫秒");
    let row = lines
        .iter()
        .find(|line| line.starts_with("| G1 |"))
        .unwrap_or_else(|| panic!("分臂表必须有 G1 行: {lines:?}"));
    let cells: Vec<&str> = row
        .split('|')
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect();
    // 表头顺序（`report/gc.rs`）：family events gc pauses alloc promote occ-avg
    // occ-p95 occ-max STW avg-pause max-pause overhead freq reclaim-MB reclaim-ratio
    assert_eq!(
        cells.len(),
        16,
        "分臂表列数变了，投影下标要跟着改: {cells:?}"
    );
    let fields = assemble(
        cell(&cells, 2, "gc"),
        cell(&cells, 9, "STW ms"),
        cell(&cells, 11, "max pause ms"),
        cell(&cells, 10, "avg pause ms"),
        cell(&cells, 14, "reclaim MB"),
        span_ms / 60_000.0,
    );
    // `freq /s` 这格按显示精度核对（模块头「显示精度」段）；`freq_per_min` 本身
    // 由同一行里精确出数的 `gc` 列与 `observed_span_ms` 行反推（`assemble` 里）。
    let displayed = cell(&cells, 13, "freq /s");
    let exact = fields["count"] / (span_ms / 60_000.0) / 60.0;
    assert!(
        (displayed - exact).abs() <= 0.0005,
        "表格的 freq /s 与模型值差得太远（显示舍入解释不了）: {displayed} vs {exact}"
    );
    fields
}

/// 臂三：Desktop 的 Skill 调用产物（`app.page.outcome`）。
fn project_skill_outcome(app: &DesktopApp) -> Value {
    let outcome = app
        .page
        .outcome
        .as_ref()
        .expect("run_agent_skill() 必须留下结果");
    let outputs = &outcome
        .result
        .as_ref()
        .unwrap_or_else(|| panic!("Skill 调用必须带结果体: {:?}", outcome.failure))
        .outputs;
    for value in outputs.values() {
        let findings = value["capabilities"]["analysis.gc"]["findings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(product) = findings.iter().find(|item| item.get("arms").is_some()) {
            return product.clone();
        }
    }
    panic!("outputs 里必须能读到 GcAnalysisReport 产物: {outputs:?}");
}

fn compare(label: &str, actual: &Fields, expected: &Fields) -> Result<(), String> {
    for key in frozen_field_names() {
        match (actual.get(&key), expected.get(&key)) {
            (Some(got), Some(want)) if got == want => {}
            (Some(got), Some(want)) => {
                return Err(format!(
                    "{label} 的 {key} 与冻结期望不等：{got} != {want}（严格相等是冻结判据）"
                ))
            }
            (None, Some(_)) => return Err(format!("{label}: field_missing → {key}")),
            _ => {}
        }
    }
    for key in actual.keys() {
        if !expected.contains_key(key) {
            return Err(format!("{label}: undeclared_field → {key}"));
        }
    }
    Ok(())
}

fn verify(label: &str, actual: &Fields, expected: &Fields) {
    if let Err(reason) = compare(label, actual, expected) {
        panic!("{reason}");
    }
}

/// 装载 GC 页并把报告序列化成 JSON（`GcAnalysisReport` 派生 `Serialize`）。
fn loaded_gc() -> (tempfile::TempDir, DesktopApp, Value) {
    let dir = tempfile::tempdir().expect("临时数据目录");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf()))
        .with_service_options(jpa_application::ServiceOptions::new("parity", "desktop"));
    app.page.file_path = fixture(GC_LOG).display().to_string();
    app.load_gc();
    let report = app
        .page
        .artifacts
        .gc
        .as_ref()
        .expect("GC 真出口必须入页（失败说明 load_gc 走了错误分支）")
        .clone();
    (
        dir,
        app,
        serde_json::to_value(&report).expect("报告字段都可序列化"),
    )
}

#[test]
fn the_desktop_model_arm_projects_the_frozen_seven_fields() {
    let (_dir, app, report) = loaded_gc();
    let fields = project_model(&report);
    verify("desktop_model", &fields, &frozen_expected());
    // 报告不能只躺在产物里：GC 区块必须真的进页（O4 的「每页接真出口」）。
    assert!(
        app.page
            .sections(jpa_app_desktop::nav::View::Profiling)
            .iter()
            .any(|section| section.title == anchor::GC),
        "Profiling 页必须有 GC 区块"
    );
}

#[test]
fn the_rendered_section_carries_the_same_numbers_as_the_model() {
    let (_dir, app, report) = loaded_gc();
    let section = app
        .page
        .sections(jpa_app_desktop::nav::View::Profiling)
        .iter()
        .find(|section| section.title == anchor::GC)
        .expect("GC 区块必须存在");
    let rendered = project_rendered(&section.lines);
    // 渲染文本与数据模型逐字段全等：排版不许是第二套真相（`Section::from_render` 的前提）。
    verify("desktop_render", &rendered, &frozen_expected());
    verify("desktop_render", &rendered, &project_model(&report));
}

#[test]
fn the_desktop_skill_arm_agrees_with_the_desktop_model_arm() {
    let (_dir, mut app, report) = loaded_gc();
    let model = project_model(&report);
    let workspace = app
        .service()
        .expect("非内存模式必须有服务")
        .workspace_id()
        .expect("非内存模式必有工作区身份");
    let dataset = app
        .service()
        .expect("服务必须可建")
        .import_service()
        .expect("非内存模式必须有导入服务")
        .import(
            &fixture(GC_LOG),
            workspace,
            jpa_kernel::Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .expect("夹具必须导入成功")
        .outcome
        .dataset_id
        .to_string();
    app.page.skill_id = "jpa.gc-analysis".to_string();
    app.page.skill_args = format!("dataset_id={dataset}");
    app.run_agent_skill();
    let skill = project_skill_outcome(&app);
    let fields = project_model(&skill);
    verify("desktop_skill", &fields, &frozen_expected());
    verify("desktop_skill", &fields, &model);
}

#[test]
fn a_missing_field_breaks_the_desktop_arm() {
    let (_dir, _app, report) = loaded_gc();
    let expected = frozen_expected();
    let mut fields = project_model(&report);
    fields.remove("max_pause_ms");
    let reason = compare("desktop_model", &fields, &expected).expect_err("缺字段必须判红");
    assert!(reason.contains("field_missing"), "{reason}");
}
