//! `jpa report cpu` 的端到端验收（计划 §6.2，P4 交付物「报告」）。
//!
//! ## 本文件钉的是哪一类缺陷
//!
//! `crates/application/src/report/cpu.rs` 的单测用的是手搓的最小报告，它只能证「排版规则
//! 本身对」；它证不了**真实分析产物里那些字段是否真的被排进文档**——字段名改了一个字、
//! `Option` 少了一层展开、`flame` 换成 `Some` 后没进模板，单测都照样绿。本文件跑的是
//! 「导入 → 落库 → 分析 → 渲染 → 落盘」全链路，计划 §6.2 要求的四件内容（§9.4 口径原文、
//! 来源追溯、Partial Result 声明、质量摘要）逐项在此对着磁盘上的文件验。
//!
//! ## 最重要的一条：报告与终端结论逐字段相同
//!
//! [`the_json_report_and_the_analyze_output_agree_field_by_field`] 把 `cpu analyze --json`
//! 的 `data` 与 `report cpu --json` 的正文做**键集合与取值的全量比对**。这是 §6.2 的全部
//! 风险所在：报告若走了第二条取数路径，就会出现「归档里没有的轴，终端里有」，而归档物才是
//! 交付给对方看的证据。
//!
//! ## 退出码
//!
//! | 码 | 触发 | 用例 |
//! | --- | --- | --- |
//! | 0 | 口径齐全 | [`a_markdown_report_delivers_the_four_required_blocks`] |
//! | 2 | `--format` 取值不支持、`--json` 与非 JSON 格式冲突 | [`format_and_conflict_errors_are_actionable`] |
//! | 4 | 数据集未登记 | [`format_and_conflict_errors_are_actionable`] |
//! | 12 | 登记了但没有可入账样本（报告仍然落盘） | [`the_report_exit_code_follows_the_analysis_not_the_write`] |
//! | 17 | 键预算降级，报告仍交付并写明缺口 | [`the_report_exit_code_follows_the_analysis_not_the_write`] |

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// GD-P12：CPU collapsed（17 条栈）。期望数字全部来自 `tests/golden/profile/GD-P12.yaml`。
const CPU_PROFILE: &str = "profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed";
/// GD-P13：wall-clock collapsed。跨类型差分用得上第二个数据集。
const WALL_PROFILE: &str = "profile/GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed";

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

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn envelope(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout 必须是单一 JSON 文档: {error}\n{}", self.stdout))
    }

    fn data(&self) -> Value {
        self.envelope()["data"].clone()
    }

    fn message(&self) -> String {
        self.envelope()["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("退出码非 0 时必须带错误信封: {}", self.stdout))
            .to_string()
    }

    /// 退出码的语义标签：只断言数字会让「码对但理由错」蒙过去。
    fn error_label(&self) -> String {
        self.envelope()["error"]["code_label"]
            .as_str()
            .unwrap_or_else(|| panic!("错误信封必须带 code_label: {}", self.stdout))
            .to_string()
    }

    /// 文档形态：`report cpu --json` 直接输出报告本体，不套 `ok/data` 信封。
    fn document(&self) -> Value {
        self.envelope()
    }
}

fn jpa(dir: &Path, json: bool, args: &[&str]) -> Run {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    if json {
        cmd.arg("--json");
    }
    let output = cmd
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("CLI 必须可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

fn import(dir: &Path, file: &Path) -> String {
    let run = jpa(dir, true, &["data", "import", &file.to_string_lossy()]);
    assert!(
        run.code == 0 || run.code == 17,
        "导入必须落库，实际 {}，stderr: {}",
        run.code,
        run.stderr
    );
    run.data()["dataset_id"]
        .as_str()
        .expect("导入回执必须带 dataset_id")
        .to_string()
}

/// CPU 数据集 + 报告命令的公共现场。
struct Scene {
    dir: tempfile::TempDir,
    cpu: String,
    wall: String,
}

fn scene() -> Scene {
    let dir = tempfile::tempdir().expect("临时工作区必须可建");
    let cpu = import(dir.path(), &fixture(CPU_PROFILE));
    let wall = import(dir.path(), &fixture(WALL_PROFILE));
    Scene { dir, cpu, wall }
}

/// 声明了口径的 CPU 分析参数（与 `cpu_analyze.rs` 同一套，两侧对账才可比）。
fn declared(id: &str) -> Vec<String> {
    [
        "--dataset",
        id,
        "--profile-type",
        "cpu",
        "--weight-unit",
        "samples",
        "--top",
        "200",
    ]
    .iter()
    .map(|text| (*text).to_string())
    .collect()
}

// --------------------------------------------------------------------------------------
// golden 读取（期望数字的唯一出处，计划 §3.5）
// --------------------------------------------------------------------------------------

/// 只取报告对账需要的字段；未知键忽略。
struct Golden {
    total_weight: f64,
    frames: BTreeMap<String, (f64, f64)>,
}

impl Golden {
    fn load() -> Self {
        let path = repo_root().join("tests/golden/profile/GD-P12.yaml");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("读不到 golden {}: {error}", path.display()));
        let mut out = Golden {
            total_weight: f64::NAN,
            frames: BTreeMap::new(),
        };
        let mut inside_frames = false;
        for line in raw.lines() {
            // 行内注释先剔掉：`fib: { self: 0, total: 33 }   # 递归…` 的 `}` 就在注释前面。
            let body = line.split('#').next().unwrap_or("").trim_end();
            if body.is_empty() {
                continue;
            }
            if !body.starts_with(' ') {
                inside_frames = body == "frames:";
                if let Some(value) = body.strip_prefix("total_weight:") {
                    out.total_weight = out.number(value);
                }
                continue;
            }
            if !inside_frames {
                continue;
            }
            // 列对齐靠多个空格（`main:      { self: 1, ...`），因此只能按 `{` 切。
            let Some((head, rest)) = body.trim_start().split_once('{') else {
                continue;
            };
            assert!(
                rest.contains("self:") && rest.contains("total:"),
                "golden 帧行必须带 self 与 total: {body}"
            );
            let name = head.trim_end().trim_end_matches(':').trim_end();
            // 取数值而不是拆键值对：帧名里带 `.` 与 `_`，而 self/total 之间空格数不定。
            let numbers: Vec<String> = rest
                .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                .filter(|token| !token.is_empty())
                .map(ToString::to_string)
                .collect();
            assert!(numbers.len() >= 2, "golden 帧行必须带两个数字: {body}");
            out.frames.insert(
                name.to_string(),
                (out.number(&numbers[0]), out.number(&numbers[1])),
            );
        }
        assert!(
            out.total_weight.is_finite() && out.frames.len() >= 20,
            "golden 必须给出 total_weight 与至少 20 条显式帧（实际 {}）",
            out.frames.len()
        );
        out
    }

    fn number(&self, text: &str) -> f64 {
        text.trim()
            .trim_end_matches(',')
            .parse::<f64>()
            .unwrap_or_else(|error| panic!("golden 里的「{text}」不是数字: {error}"))
    }
}

/// 报告里的整数不带小数点，断言口径必须与之相同。
fn shown(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

// --------------------------------------------------------------------------------------
// 用例
// --------------------------------------------------------------------------------------

/// 命令面可发现性 + 「报告与分析共用同一套旋钮」。
#[test]
fn the_report_cpu_command_shares_the_analysis_knobs() {
    let dir = tempfile::tempdir().expect("临时工作区");
    let help = jpa(dir.path(), false, &["report", "--help"]);
    assert_eq!(help.code, 0, "report --help 必须成功: {}", help.stderr);
    assert!(
        help.stdout.contains("cpu"),
        "`jpa report` 必须列出 cpu 子命令: {}",
        help.stdout
    );

    let report = jpa(dir.path(), false, &["report", "cpu", "--help"]);
    assert_eq!(
        report.code, 0,
        "report cpu --help 必须成功: {}",
        report.stderr
    );
    let analyze = jpa(dir.path(), false, &["cpu", "analyze", "--help"]);
    assert_eq!(
        analyze.code, 0,
        "cpu analyze --help 必须成功: {}",
        analyze.stderr
    );
    // 报告侧必须能表达分析侧的每一个旋钮，否则「报告与终端不一致」可以靠漏传参数制造。
    for flag in [
        "--dataset",
        "--profile-type",
        "--weight-unit",
        "--top",
        "--diff",
        "--baseline",
        "--flame-json",
        "--flame-svg",
        "--width",
        "--key-limit",
    ] {
        assert!(
            report.stdout.contains(flag),
            "report cpu 缺 {flag}（analyze 有，两个出口会给出不同数字）：{}",
            report.stdout
        );
        assert!(
            analyze.stdout.contains(flag),
            "cpu analyze 缺 {flag}：帮助文本与报告侧不再同源"
        );
    }
    for flag in ["--format", "--out"] {
        assert!(
            report.stdout.contains(flag),
            "report cpu 缺 {flag}: {}",
            report.stdout
        );
    }
}

/// 计划 §6.2 的四件必交付内容，逐项对着磁盘上的文件验。
#[test]
fn a_markdown_report_delivers_the_four_required_blocks() {
    let site = scene();
    let path = site.dir.path().join("cpu-report.md");
    let golden = Golden::load();
    let mut args = vec!["report".to_string(), "cpu".to_string(), "--out".to_string()];
    args.push(path.to_string_lossy().to_string());
    args.extend(declared(&site.cpu));
    let run = jpa(
        site.dir.path(),
        false,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(
        run.code, 0,
        "口径齐全的报告必须退 0，stderr: {}",
        run.stderr
    );
    assert!(run.stderr.is_empty(), "结果只写 stdout: {}", run.stderr);
    // 落盘时 stdout 只带回执，不把整份文档再刷一遍。
    assert!(
        run.stdout.contains("报告已写入") && run.stdout.matches('\n').count() <= 1,
        "stdout 应当只是回执行: {}",
        run.stdout
    );
    let text = std::fs::read_to_string(&path).expect("报告文件必须真的写出来了");

    // 1) 数字来自 golden，而不是硬编码在断言里。
    assert!(
        text.contains(&format!("合计权重：{}", shown(golden.total_weight))),
        "报告未携带 golden 的合计权重 {}: {text}",
        shown(golden.total_weight)
    );
    // 2) §9.4 口径注意事项原文转引。
    for caveat in ["不等于方法调用次数", "必须保留权重单位", "需要明确聚合方式"]
    {
        assert!(text.contains(caveat), "缺 §9.4 原文「{caveat}」: {text}");
    }
    assert!(
        text.contains("## 口径注意事项（JPA-02-003 §9.4 原文转引）"),
        "口径段必须标明是转引: {text}"
    );
    // 3) 来源追溯。
    assert!(text.contains("## 来源追溯"), "缺来源追溯段");
    assert!(
        text.contains("profile_sample_index") && text.contains("stack_trace"),
        "来源追溯必须指到具体表: {text}"
    );
    assert!(
        text.contains(&format!("数据集 `{}`", site.cpu)),
        "来源追溯必须带数据集 id"
    );
    // 4) 质量摘要。
    assert!(text.contains("## 质量摘要"), "缺质量摘要段");
    assert!(text.contains("p4-wp-p4-003-r1"), "质量段必须带检测器版本");
    assert!(
        text.contains("采集器未报告"),
        "采集器没报过的受影响数不得写成 0: {text}"
    );
    // 5) 逐帧明细与 golden 对账（至少覆盖显式列出的帧）。
    for (name, (self_weight, total_weight)) in &golden.frames {
        let row = format!(
            "| {name} | {} | {} |",
            shown(*self_weight),
            shown(*total_weight)
        );
        assert!(text.contains(&row), "Self/Total 明细缺 golden 行 {row}");
    }
    assert!(
        text.contains(&format!(
            "## Self / Total 明细（{} 行",
            golden.frames.len() + 49
        )),
        "明细行数应与 golden 的显式帧 + 深栈中间帧一致: {text}"
    );
    // 6) 结论段：退出码与版本随报告一起归档，读者不需要再跑一次命令。
    assert!(text.contains("SUCCESS"), "结论段应带退出码标签");
    assert!(
        text.contains(&format!("jpa-application {}", env!("CARGO_PKG_VERSION"))),
        "报告必须署名产出者版本"
    );
}

/// 报告与终端结论逐字段一致——本文件最硬的一条。
#[test]
fn the_json_report_and_the_analyze_output_agree_field_by_field() {
    let site = scene();
    let mut report_args = vec!["report".to_string(), "cpu".to_string()];
    report_args.extend(declared(&site.cpu));
    let report = jpa(
        site.dir.path(),
        true,
        &report_args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(report.code, 0, "stderr: {}", report.stderr);
    let mut analyze_args = vec!["cpu".to_string(), "analyze".to_string()];
    analyze_args.extend(declared(&site.cpu));
    let analyze = jpa(
        site.dir.path(),
        true,
        &analyze_args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(analyze.code, 0, "stderr: {}", analyze.stderr);

    let doc = report.document();
    let data = analyze.data();
    // 信封只加不改：除这几个键之外，正文必须与分析产物完全同名同值。
    let envelope_only = [
        "kind",
        "schema_version",
        "analysis_version",
        "generated_at_unix_ms",
        "conclusion",
    ];
    let extra: Vec<String> = doc
        .as_object()
        .expect("报告是 JSON 对象")
        .keys()
        .filter(|key| !data.get(key.as_str()).is_some())
        .cloned()
        .collect();
    let mut expected: Vec<String> = envelope_only.iter().map(ToString::to_string).collect();
    expected.sort();
    assert_eq!(
        extra, expected,
        "报告信封多出了未登记的键，或分析字段被改名"
    );
    let mut diverged: Vec<&str> = data
        .as_object()
        .expect("分析产物是 JSON 对象")
        .iter()
        .filter(|(key, value)| doc.get(*key) != Some(value))
        .map(|(key, _)| key.as_str())
        .collect();
    diverged.sort_unstable();
    assert!(
        diverged.is_empty(),
        "同一份数据在两个出口给出了不同字段: {diverged:?}"
    );
    // 时间戳是唯一由报告注入的字段；它不参与数字，因此不破坏可复现性断言。
    assert!(doc["generated_at_unix_ms"].is_i64());
    assert_eq!(doc["kind"], "jpa-cpu-report");
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["conclusion"]["code"], 0);
    assert_eq!(doc["conclusion"]["label"], "SUCCESS");
    assert_eq!(doc["conclusion"]["partial"], false);
}

/// 退出码来自分析结论，不是「文件写成功」。
#[test]
fn the_report_exit_code_follows_the_analysis_not_the_write() {
    let site = scene();
    let golden = Golden::load();

    // (a) 没有口径声明 ⇒ 样本不入合计 ⇒ 12，但报告照样落盘并说明为什么没有数字。
    let path = site.dir.path().join("undeclared.md");
    let run = jpa(
        site.dir.path(),
        false,
        &[
            "report",
            "cpu",
            "--dataset",
            &site.cpu,
            "--format",
            "md",
            "--out",
            &path.to_string_lossy(),
        ],
    );
    assert_eq!(run.code, 12, "未声明口径应退 12: {}", run.stdout);
    let text = std::fs::read_to_string(&path).expect("部分结果也要有归档物");
    assert!(
        text.contains("WEIGHT_NOT_DECLARED") || text.contains("未声明"),
        "报告要解释为什么没有数字: {text}"
    );
    assert!(
        !text.contains(&format!("合计权重：{}", shown(golden.total_weight))),
        "没入账时不得把 golden 的合计写进报告"
    );

    // (b) 键预算溢出 ⇒ 17，且完整性缺口写进正文而不是只在终端提示。
    let path = site.dir.path().join("degraded.md");
    let mut args = declared(&site.cpu);
    args.push("--key-limit".to_string());
    args.push("3".to_string());
    let mut full = vec!["report".to_string(), "cpu".to_string(), "--out".to_string()];
    full.push(path.to_string_lossy().to_string());
    full.extend(args);
    let run = jpa(
        site.dir.path(),
        false,
        &full.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(run.code, 17, "降级应退 17: {}", run.stdout);
    let text = std::fs::read_to_string(&path).expect("降级报告必须写出");
    assert!(text.contains("键预算"), "降级说明必须进正文: {text}");
    assert!(
        text.contains("完整性缺口") || text.contains("置信度上限"),
        "Partial Result 必须显式声明: {text}"
    );
    assert!(text.contains("PARTIAL"), "结论段应写 PARTIAL: {text}");
}

/// 参数错误必须可行动：说清可用值，而不是回一坨帮助文本。
#[test]
fn format_and_conflict_errors_are_actionable() {
    let site = scene();
    let bad = jpa(
        site.dir.path(),
        false,
        &["report", "cpu", "--dataset", &site.cpu, "--format", "html"],
    );
    assert_eq!(bad.code, 2, "不支持的格式应退 2: {}", bad.stdout);
    assert!(
        bad.stderr.contains("json|md|markdown") || bad.stdout.contains("json|md|markdown"),
        "错误必须列出可用取值: {} / {}",
        bad.stderr,
        bad.stdout
    );

    // `--json` 时 stdout 必须是单一 JSON 文档（JPA-06-002 §23），因此 Markdown 格式是矛盾参数。
    let conflict = jpa(
        site.dir.path(),
        true,
        &[
            "report",
            "cpu",
            "--dataset",
            &site.cpu,
            "--format",
            "markdown",
        ],
    );
    assert_eq!(
        conflict.code, 2,
        "--json 与 md 冲突应退 2: {}",
        conflict.stdout
    );
    assert!(
        conflict.message().contains("--format"),
        "要指明冲突项: {}",
        conflict.stdout
    );

    // 未登记的 id ⇒ 4（与 `data`/`cpu` 命令组同一口径）。
    let ghost = jpa(
        site.dir.path(),
        true,
        &[
            "report",
            "cpu",
            "--dataset",
            "01000000-0000-7000-8000-000000000000",
        ],
    );
    assert_eq!(ghost.code, 4, "未登记数据集应退 4: {}", ghost.stdout);
    assert_eq!(
        ghost.error_label(),
        "TARGET_NOT_FOUND",
        "报告入口不得把 4 折成 12"
    );

    // 落盘失败要报存储码，而不是静默写一半。
    let unwritable = site.dir.path().join("nope").join("r.md");
    let mut full = declared(&site.cpu);
    full.insert(0, "--out".to_string());
    full.insert(1, unwritable.to_string_lossy().to_string());
    let mut args = vec!["report".to_string(), "cpu".to_string()];
    args.extend(full);
    let failed = jpa(
        site.dir.path(),
        false,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_ne!(
        failed.code, 0,
        "目录不存在时不能假装成功: {} / {}",
        failed.stdout, failed.stderr
    );
    assert_eq!(
        failed.code, 15,
        "写入失败必须是 STORAGE_FAILURE（15），不得归为参数错: {}",
        failed.stderr
    );
}

/// 差分被拒时报告只出结论不出数字（§12.3 在交付物上的体现）。
#[test]
fn a_refused_diff_is_recorded_as_a_conclusion_without_numbers() {
    let site = scene();
    let path = site.dir.path().join("diff.md");
    let mut args = declared(&site.cpu);
    args.extend([
        "--diff".to_string(),
        "baseline".to_string(),
        "--baseline".to_string(),
        site.wall.clone(),
    ]);
    let mut full = vec!["report".to_string(), "cpu".to_string(), "--out".to_string()];
    full.push(path.to_string_lossy().to_string());
    full.extend(args);
    let run = jpa(
        site.dir.path(),
        false,
        &full.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(run.code, 17, "差分被拒应退 17: {}", run.stdout);
    let text = std::fs::read_to_string(&path).expect("被拒也要归档");
    assert!(text.contains("## 差分"), "差分段必须存在");
    assert!(text.contains("NOT_COMPARABLE"), "必须写明不可比: {text}");
    assert!(text.contains("Profile Type"), "差异轴要列出来: {text}");
    assert!(
        text.contains("差分节点 0 个"),
        "被拒时不得给出节点数字: {text}"
    );
}
