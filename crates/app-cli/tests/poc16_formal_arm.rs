//! POC-16 **正式臂**（JPA-09-004 §19.5 / 计划 §Stage 7 DoD）：同一冻结用例经
//! CLI 与 Skill 两个产品出口出数，逐字段等于 POC-16 冻结的 `expected.json`。
//!
//! # 这一文件与原型臂的分工
//!
//! `poc/poc-16-cli-skill/src/consistency.rs` 是 Stage 0 的**原型臂**：它自带一份
//! 手写的 `compute_gc`，把冻结 `input.json` 算成 `expected.json`，再把同一份结果
//! 渲染成三种形态证明「投影不丢字段」。它证明的是**判据可写、可对账**。
//!
//! 本文件是**正式臂**：不再有任何一份测试内的第二实现——数字必须由真二进制
//! 从真 GC 日志算出来。判据（七个字段、`round4` 舍入、逐字段严格相等、多余字段
//! 判 `undeclared_field`）一律沿用冻结集，不在此处重定义。
//!
//! # 输入
//!
//! `tests/fixtures/gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log` 是冻结
//! `case-gc/input.json` 的 GC 日志字节形态（四条 Young 停顿 12.5/9.0/18.5/7.5 ms、
//! 堆 200→120/260→130/300→140/280→150 MB、时间轴 1/31/61/91 s）。**冻结集本身未回改**
//! （O5 / D-320）：改的只是「把同一份业务输入喂给产品需要什么形态」。
//!
//! # 两臂与第三臂的闭合方式
//!
//! | 入口 | 取数路径 | 住哪 |
//! | --- | --- | --- |
//! | CLI | `jpa gc metrics --file <夹具> --json` → `data` | 本文件 `the_cli_arm…` |
//! | Skill | `jpa data import` + `jpa skill run jpa.gc-analysis --arg dataset_id=…` → `data.findings` 里的产物 | 本文件 `the_skill_arm…` |
//! | Desktop | `app.load_gc()` 的区块渲染 + `app.run_agent_skill()` 的产物 | `crates/app-desktop/tests/poc16_formal_arm.rs` |
//!
//! 三臂都各自与同一份 `expected.json` 严格相等，故两两必然相等；Skill 臂在两处
//! 都被断言（CLI 侧黑盒、Desktop 侧库内），它是把两半拼成三角形的公共节点。
//! 为什么不在一个文件里跑完三臂：`app-cli → app-desktop` 是禁边（JPA-09-003 §4.7
//! 「CLI 不得带 GUI 依赖」），跨入口的合并断言只能靠公共锚（冻结期望 + Skill 臂）传递。
//!
//! # 用例表
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_cli_arm_projects_the_frozen_seven_fields` | §19.5 CLI 臂：真二进制出数 == 冻结手工核算值 |
//! | `the_skill_arm_projects_the_frozen_seven_fields` | §19.5 Skill 臂：六步链的产物 == 同一份冻结值 |
//! | `the_two_arms_agree_field_by_field` | 两臂逐字段全等（含字段集合本身，不给「多一个字段」开门） |
//! | `the_projection_rules_are_internally_consistent` | 口径自洽：`frequency_per_sec × 60` 与 `count / window_minutes` 同值，`stw_events == gc_cycles`（本夹具每次 GC 恰一次停顿） |
//! | `a_tampered_field_breaks_the_parity` | 反证：改一个字段必须判红（防「恒真对账」） |

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// 冻结用例名（`poc/poc-16-cli-skill/fixtures/cases/` 的目录名）。
const CASE: &str = "case-gc";

/// 仓库根：`CARGO_MANIFEST_DIR` 是 `crates/app-cli`。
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

/// POC-16 夹具：GD-P30 = 冻结 `case-gc/input.json` 的 GC 日志形态。
const GC_LOG: &str = "gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log";

/// 冻结期望值（**只读**：任何写这份文件的代码都违反 O5）。
fn frozen_expected() -> BTreeMap<String, f64> {
    let path = repo_root()
        .join("poc/poc-16-cli-skill/fixtures/cases")
        .join(CASE)
        .join("expected.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读 {} 失败: {e}", path.display()));
    let value: Value = serde_json::from_str(&text).expect("expected.json 必须是合法 JSON");
    let fields = value["fields"].as_object().expect("fields 必须是对象");
    fields
        .iter()
        .map(|(key, v)| {
            (
                key.clone(),
                v.as_f64()
                    .unwrap_or_else(|| panic!("冻结字段 {key} 必须是数字: {v}")),
            )
        })
        .collect()
}

/// 冻结对账字段清单（与期望键集合同源，用于「不多不少」的双向断言）。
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

/// 一次投影出的冻结字段集。
type Fields = BTreeMap<String, f64>;

/// 舍入口径沿用原型臂：4 位十进制（`2.666666… → 2.6667`），不在此重定义。
fn round4(v: f64) -> f64 {
    format!("{v:.4}").parse::<f64>().expect("f64 解析")
}

fn num(object: &Value, key: &str) -> f64 {
    object[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} 必须是数字，实际 {}", object[key]))
}

/// 把序列化的 [`jpa_application::GcAnalysisReport`] 投影成七个冻结字段。
///
/// 字段来源是**口径单一出处**的两处：`gc_cycles` / `stw_total_ms` /
/// `avg_pause_ms` / `max_pause_ms` / `reclaimed_total_bytes` 住在效率臂
/// （`jpa_analysis_gc::efficiency::CollectorArm` 的产品映射），
/// `observed_start_ms` / `observed_end_ms` 是实测跨度（不是 `window_*` 过滤条件）。
fn project_gc(report: &Value) -> Fields {
    let arms = report["arms"]
        .as_array()
        .unwrap_or_else(|| panic!("报告必须带分臂: {report}"));
    assert_eq!(
        arms.len(),
        1,
        "冻结用例只有一个收集器臂（G1），多臂意味着分臂口径变了: {report}"
    );
    let arm = &arms[0];
    assert_eq!(
        arm["family"].as_str(),
        Some("G1"),
        "冻结用例的收集器是 G1，落进别的臂就是归类口径变了"
    );
    let count = num(arm, "gc_cycles");
    let start = num(report, "observed_start_ms");
    let end = num(report, "observed_end_ms");
    let window_minutes = (end - start) / 60_000.0;
    assert!(
        window_minutes > 0.0,
        "窗口非正是 `nonpositive_window` 拒绝分支，不该出现在正式臂里"
    );
    let mut fields = Fields::new();
    fields.insert("count".into(), count);
    fields.insert("total_pause_ms".into(), num(arm, "stw_total_ms"));
    fields.insert("max_pause_ms".into(), num(arm, "max_pause_ms"));
    fields.insert("avg_pause_ms".into(), num(arm, "avg_pause_ms"));
    fields.insert(
        "reclaimed_total_mb".into(),
        num(arm, "reclaimed_total_bytes") / 1_048_576.0,
    );
    fields.insert("window_minutes".into(), window_minutes);
    fields.insert("freq_per_min".into(), round4(count / window_minutes));
    fields
}

/// 逐字段严格相等 + 字段集合双向闭合的判据（返回 `Err(理由)` 而不是直接 panic：
/// 反证用例要能拿到失败理由，而不必先按下 panic hook）。
fn compare(label: &str, actual: &Fields, expected: &Fields) -> Result<(), String> {
    for key in frozen_field_names() {
        match (actual.get(&key), expected.get(&key)) {
            (Some(got), Some(want)) if got == want => {}
            (Some(got), Some(want)) => {
                return Err(format!(
                    "{label} 的 {key} 与冻结期望不等：{got} != {want}（冻结口径是严格相等，\
                     出现差值就是口径差，不用容差掩盖）"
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

/// `compare` 的断言壳。
fn verify(label: &str, actual: &Fields, expected: &Fields) {
    if let Err(reason) = compare(label, actual, expected) {
        panic!("{reason}");
    }
}

// ---------------------------------------------------------------------------
// 两臂的取数
// ---------------------------------------------------------------------------

/// 跑一条 `jpa` 命令（`--json` + 绝对路径 `--data-dir`，与 skill_batch.rs 同法）。
fn jpa(dir: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .arg("--json")
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("CLI 必须可执行");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let code = output.status.code().unwrap_or(-1);
    let envelope: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("退出码 {code} 时 stdout 必须是 JSON 信封: {e}\n{stdout}"));
    (code, envelope)
}

/// CLI 臂：`jpa gc metrics --file …` 的 `data`（D-88 的现读现算通道）。
fn cli_report(dir: &Path) -> Value {
    let (code, envelope) = jpa(
        dir,
        &[
            "gc",
            "metrics",
            "--file",
            &fixture(GC_LOG).to_string_lossy(),
        ],
    );
    assert!(
        code == 0 || code == 17,
        "GC 分析未给显式窗口时按 §23.1 落 17，实际 {code}：{envelope}"
    );
    envelope["data"].clone()
}

/// Skill 臂：导入 + `jpa skill run jpa.gc-analysis` 的产物。
fn skill_report(dir: &Path) -> Value {
    let (_code, imported) = jpa(dir, &["data", "import", &fixture(GC_LOG).to_string_lossy()]);
    let dataset = imported["data"]["dataset_id"]
        .as_str()
        .unwrap_or_else(|| panic!("导入回执必须带 dataset_id: {imported}"))
        .to_string();
    let (code, envelope) = jpa(
        dir,
        &[
            "skill",
            "run",
            "jpa.gc-analysis",
            "--arg",
            &format!("dataset_id={dataset}"),
        ],
    );
    assert!(
        code == 0 || code == 17,
        "六步链该走完（真实夹具带缺口披露 → 17 是预期），实际 {code}：{envelope}"
    );
    let data = &envelope["data"];
    assert_eq!(data["skill_id"], "jpa.gc-analysis");
    assert_eq!(
        data["stage"], "audit",
        "轨迹要记到最深处，否则等于没走六步链: {data}"
    );
    assert_eq!(data["result_reference"], "gc_analysis");
    // 产物在 `findings` 里（`Emission::with_product` 的落点），不在别处找第二份。
    let product = data["findings"]
        .as_array()
        .expect("findings 必须是数组")
        .iter()
        .find(|item| item.get("arms").is_some())
        .unwrap_or_else(|| panic!("findings 里必须有一条是 GcAnalysisReport: {data}"));
    // 同一份产物也必须能在 `outputs` 的逐能力侧里读到（§28.4 的产物交付面）。
    let mirrored = &product["arms"][0]["stw_total_ms"];
    let in_outputs = data["outputs"]["gc_analysis"]["capabilities"]["analysis.gc"]["findings"]
        .as_array()
        .expect("outputs 的逐能力侧必须带 findings")
        .iter()
        .find(|item| item.get("arms").is_some())
        .unwrap_or_else(|| panic!("outputs 侧必须能读到同一份产物: {}", data["outputs"]))["arms"]
        [0]["stw_total_ms"]
        .clone();
    assert_eq!(
        mirrored, &in_outputs,
        "findings 与 outputs 两处必须是同一份产物，不能各算一遍"
    );
    product.clone()
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[test]
fn the_cli_arm_projects_the_frozen_seven_fields() {
    let dir = TempDir::new().expect("临时数据目录");
    let fields = project_gc(&cli_report(dir.path()));
    verify("cli_json", &fields, &frozen_expected());
}

#[test]
fn the_skill_arm_projects_the_frozen_seven_fields() {
    let dir = TempDir::new().expect("临时数据目录");
    let fields = project_gc(&skill_report(dir.path()));
    verify("skill_output", &fields, &frozen_expected());
}

#[test]
fn the_two_arms_agree_field_by_field() {
    let dir = TempDir::new().expect("临时数据目录");
    let cli = project_gc(&cli_report(dir.path()));
    let skill = project_gc(&skill_report(dir.path()));
    assert_eq!(
        cli.keys().collect::<Vec<_>>(),
        skill.keys().collect::<Vec<_>>(),
        "两臂投影出的字段集合必须同为冻结清单，一多一少都说明出口口径不同"
    );
    for (key, want) in &cli {
        assert_eq!(
            skill[key], *want,
            "CLI 与 Skill 在 {key} 上不等：{} != {want}",
            skill[key]
        );
    }
}

#[test]
fn the_projection_rules_are_internally_consistent() {
    let dir = TempDir::new().expect("临时数据目录");
    let report = cli_report(dir.path());
    let arm = &report["arms"][0];
    // `freq /s` 与「次数 / 窗口分钟」是同一件事的两种写法：不同就说明分母来源漂移
    // （报告里有两个窗口字段，`window_*` 是过滤条件、`observed_*` 才是分母）。
    let per_minute = num(arm, "frequency_per_sec") * 60.0;
    let derived = num(arm, "gc_cycles")
        / ((num(&report, "observed_end_ms") - num(&report, "observed_start_ms")) / 60_000.0);
    assert_eq!(
        round4(per_minute),
        round4(derived),
        "频率的两个来源必须同值：{} vs {derived}",
        per_minute
    );
    // 本夹具每次 GC 恰好一条停顿记录，故 STW 事件数 == 周期数。并发收集器不成立
    // （ZGC 一个周期三条阶段停顿），那条口径由
    // `crates/application/tests/gc_stw_caliber.rs` 钉住。
    assert_eq!(
        num(arm, "stw_events"),
        num(arm, "gc_cycles"),
        "冻结形态（每周期一条周期级停顿）下两者必须相等"
    );
    assert_eq!(
        num(arm, "avg_pause_ms") * num(arm, "stw_events"),
        num(arm, "stw_total_ms"),
        "平均停顿 × 停顿数必须回到总量，否则平均值的分母被换过"
    );
}

#[test]
fn a_tampered_field_breaks_the_parity() {
    let dir = TempDir::new().expect("临时数据目录");
    let mut fields = project_gc(&cli_report(dir.path()));
    let expected = frozen_expected();
    // 反证：动一个字段必须判红。恒真的对账等于没有对账（PD-94 的同一纪律）。
    fields.insert("total_pause_ms".into(), fields["total_pause_ms"] + 0.5);
    let reason = compare("cli_json", &fields, &expected).expect_err("篡改后必须判红");
    assert!(
        reason.contains("total_pause_ms"),
        "失败理由要指到被改的字段：{reason}"
    );
    // 反证二：多一个未声明字段同样判红（§19.5 的对账是「不多不少」）。
    let mut extra = project_gc(&cli_report(dir.path()));
    extra.insert("extra".into(), 1.0);
    let reason = compare("cli_json", &extra, &expected).expect_err("多余字段必须被拒");
    assert!(reason.contains("undeclared_field"), "{reason}");
}
