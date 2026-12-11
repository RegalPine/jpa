//! `jpa cpu` 命令组的端到端验收（计划 §6.1，WP-P4-004~008 的产品出口）。
//!
//! ## 为什么库层有了 golden 还要在二进制上再跑一遍
//!
//! `crates/analysis-cpu/tests/golden_aggregation.rs` 证的是聚合语义本身正确；本文件证的是
//! **那些数字能不能穿过「导入 → 落库 → 读回 → CLI」这条真实链路原样到达用户**。中间任何一环
//! 丢字段（`dataset_id` 提升列没写、权重单位没落、口径声明没生效）都不会让库测试变红，但会让
//! 用户看到 0。这条链路正是 WP-P4-001 落库时写下提升列的唯一理由。
//!
//! ## 期望数字来自 golden，不写在本文件里
//!
//! 计划 §3.5「正确性唯一来源 = Stage 0 golden，不另写期望值」。因此本文件自带一个 `*.yaml`
//! 读取器，把 `total_weight` / `stack_count` / `depth_max` / 逐帧 `self`+`total` /
//! `deep_chain` 规则 / `differential_verdicts` 解析成断言依据。把 385 抄进 `assert_eq!` 只
//! 会在 golden 更新时留下一条假绿。
//!
//! ## 退出码是本文件的主角
//!
//! | 退出码 | 触发条件 | 钉住它的用例 |
//! | --- | --- | --- |
//! | 0 | 口径声明齐全、可加性成立 | `the_declared_cpu_analysis_matches_the_golden_frame_table` |
//! | 2 | 取值不支持、参数矛盾 | `unsupported_option_values_exit_two_and_list_the_admissible_set`、`requesting_a_diff_without_a_baseline_is_a_contradiction` |
//! | 4 | id 未登记 | `an_unregistered_dataset_id_exits_four_rather_than_twelve` |
//! | 12 | 登记了但库里没有可分析的 Profile 样本 | `a_non_profile_dataset_exits_twelve_and_says_which_type_it_is`、`without_a_declared_unit_no_sample_is_absorbed` |
//! | 17 | 数字出来了但有拒绝/缺口 | `a_key_budget_overflow_degrades_instead_of_growing_unbounded` |
//!
//! ## 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_cpu_command_group_is_advertised_with_its_options` | 计划 §6.1 的命令面与全部开关可发现 |
//! | `the_declared_cpu_analysis_matches_the_golden_frame_table` | §13.5 已知构造数据 Self/Total 全命中期望表；§9.4 caveat 原文随数字一起交付 |
//! | `analysis_output_is_reproducible_across_processes` | 排序规则（权重降序 + 键升序）使两次运行逐字节相同 |
//! | `without_a_declared_unit_no_sample_is_absorbed` | §8.4 无口径不入合计；Partial Result 而非 `Ok` 掩盖 |
//! | `a_declared_wall_clock_profile_is_not_read_as_cpu_time` | §13.4 CPU 与 wall-clock 分开；单位不从类型倒推 |
//! | `a_cross_type_diff_refuses_to_emit_numbers` | §12.3 NOT_COMPARABLE 只出结论（golden `differential_verdicts` 第 1 条） |
//! | `a_self_diff_is_comparable_and_yields_zero_deltas` | golden `differential_verdicts` 第 2 条：Δ 恒 0 |
//! | `window_and_version_diffs_report_the_missing_input` | §12.3 只出结论、说清缺什么 |
//! | `requesting_a_diff_without_a_baseline_is_a_contradiction` | 码 2：矛盾参数不得静默无操作 |
//! | `an_unregistered_dataset_id_exits_four_rather_than_twelve` | 与 `data` 命令组同一口径（4 vs 12 可区分） |
//! | `a_non_profile_dataset_exits_twelve_and_says_which_type_it_is` | 给错数据集时说清它是什么类型 |
//! | `flame_graph_exports_land_on_disk_without_losing_nodes` | §14 无 GUI 也能出火焰图；导出布局不丢节点 |
//! | `quality_reports_four_dimensions_and_never_scores` | WP-P4-003「只记录观测值，不打分」 |
//! | `a_key_budget_overflow_degrades_instead_of_growing_unbounded` | 风险表「大规模内存失控」：超预算降级 + 完整性标记 |
//! | `the_text_rendering_carries_the_caveat_and_provenance_lines` | §9.4 注意事项、来源追溯在人读形态同样交付 |
//! | `unsupported_option_values_exit_two_and_list_the_admissible_set` | JPA-06-002 §23 参数错误必须可行动 |

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// GD-P12：CPU collapsed（17 条栈，含深栈/递归/native/inline/截断）。
const CPU_PROFILE: &str = "profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed";
/// GD-P13：wall-clock collapsed（7 条栈）。除 `main` 外帧名空间与 GD-P12 不相交，见该 golden 的 notes。
const WALL_PROFILE: &str = "profile/GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed";
/// 非 Profile 数据集：用来证「登记了但不能分析」与「根本没登记」是两条码。
const GC_LOG: &str = "gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log";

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

fn golden(id: &str) -> Golden {
    let path = repo_root()
        .join("tests/golden/profile")
        .join(format!("{id}.yaml"));
    Golden::load(&path)
}

/// 一次 CLI 调用的完整结果（三样都要断言，缺一就放过了一类回归）。
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// `--json` 信封解包；stdout 不是单一 JSON 文档时直接失败。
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

    /// 退出码的语义标签：光断言数字会让「码对但理由错」蒙过去。
    fn error_label(&self) -> String {
        self.envelope()["error"]["code_label"]
            .as_str()
            .unwrap_or_else(|| panic!("错误信封必须带 code_label: {}", self.stdout))
            .to_string()
    }
}

/// 跑一条 `jpa` 命令；`json` 决定 `--json` 是否出现（人读形态同样要验收）。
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

/// 导入一份夹具并回其 dataset id（导入回执的 `dataset_id` 是分析入口的唯一合法句柄）。
fn import(dir: &Path, file: &Path) -> String {
    let run = jpa(dir, true, &["data", "import", &file.to_string_lossy()]);
    // 导入自体会报 PARTIAL（17），但不影响后续分析；只有硬失败才让测试无法进行。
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

/// 两份 golden 都导入一次的公共现场（差分用例需要两个 id 同时在场）。
struct Imported {
    dir: tempfile::TempDir,
    cpu: String,
    wall: String,
}

fn imported() -> Imported {
    let dir = tempfile::tempdir().expect("临时工作区必须可建");
    let cpu = import(dir.path(), &fixture(CPU_PROFILE));
    let wall = import(dir.path(), &fixture(WALL_PROFILE));
    Imported { dir, cpu, wall }
}

// --------------------------------------------------------------------------------------
// golden 读取器（与 `analysis-cpu/tests/golden_aggregation.rs` 同一份口径，不另立真相）
// --------------------------------------------------------------------------------------

/// 一条 `name: { self: N, total: M }`。
#[derive(Debug, Clone, Copy)]
struct ExpectedFrame {
    self_weight: f64,
    total_weight: f64,
}

/// golden 表里对账需要的部分；未知键忽略。
#[derive(Debug)]
struct Golden {
    profile_type: String,
    unit: String,
    total_weight: f64,
    stack_count: u64,
    depth_max: u64,
    frames: BTreeMap<String, ExpectedFrame>,
    deep_total_each: Option<f64>,
    deep_depth: Option<u64>,
    /// `differential_verdicts` 条目：(baseline, target, verdict, delta_total)
    verdicts: Vec<(String, String, String, Option<f64>)>,
}

impl Golden {
    fn load(path: &Path) -> Self {
        let raw = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("读不到 golden {}: {error}", path.display()));
        let mut out = Golden {
            profile_type: String::new(),
            unit: String::new(),
            total_weight: f64::NAN,
            stack_count: 0,
            depth_max: 0,
            frames: BTreeMap::new(),
            deep_total_each: None,
            deep_depth: None,
            verdicts: Vec::new(),
        };
        let mut section = Section::Top;
        let mut pending: BTreeMap<String, String> = BTreeMap::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // 顶格（非缩进）出现的新键意味着上一个块结束。
            if !line.starts_with(' ') && !line.starts_with('\t') {
                let (key, value) = split_key_value(trimmed);
                section = match key {
                    "frames" => Section::Frames,
                    "deep_chain" => Section::DeepChain,
                    "differential_verdicts" => Section::Verdicts,
                    _ => Section::Top,
                };
                if section == Section::Top {
                    out.set(key, value);
                }
                continue;
            }
            match section {
                Section::Frames => {
                    if let Some((name, frame)) = parse_frame_row(trimmed) {
                        out.frames.insert(name, frame);
                    }
                }
                Section::DeepChain => {
                    let (key, value) = split_key_value(trimmed);
                    match key {
                        "total_each" => out.deep_total_each = value.parse().ok(),
                        "depth" => out.deep_depth = value.parse().ok(),
                        _ => {}
                    }
                }
                // `- baseline: X` / `  target: Y` / `  verdict: Z` 攒成一条再落。
                Section::Verdicts => {
                    let body = trimmed.strip_prefix("- ").unwrap_or(trimmed);
                    let (key, value) = split_key_value(body);
                    let value = strip_comment(value).to_string();
                    match key {
                        "baseline" => {
                            // 新条目以 `baseline` 开头：先把上一条补齐（缺 target 的丢弃）。
                            out.flush_pending(&mut pending);
                            pending.insert("baseline".to_string(), value);
                        }
                        "target" | "verdict" | "delta_total" => {
                            pending.insert(key.to_string(), value);
                        }
                        // `reasons: [...]` 之类的轴由 `a_cross_type_diff_*` 整体断言，不逐条读。
                        _ => {}
                    }
                }
                Section::Top => {}
            }
        }
        out.flush_pending(&mut pending);
        out
    }

    fn flush_pending(&mut self, pending: &mut BTreeMap<String, String>) {
        let take = |key: &str, map: &mut BTreeMap<String, String>| map.remove(key);
        if let (Some(baseline), Some(target), Some(verdict)) = (
            take("baseline", pending),
            take("target", pending),
            take("verdict", pending),
        ) {
            let delta = take("delta_total", pending).and_then(|v| v.parse().ok());
            self.verdicts.push((baseline, target, verdict, delta));
        }
        pending.clear();
    }

    fn set(&mut self, key: &str, value: &str) {
        let value = strip_comment(value);
        match key {
            "profile_type" => self.profile_type = value.to_string(),
            "unit" => self.unit = value.to_string(),
            "total_weight" => self.total_weight = value.parse().expect("total_weight 是数字"),
            "stack_count" => self.stack_count = value.parse().expect("stack_count 是数字"),
            "depth_max" => self.depth_max = value.parse().expect("depth_max 是数字"),
            _ => {}
        }
    }

    /// 期望的逐帧总行数：单值帧 + `deep.d0..d(depth-2)` 那串同值中间帧。
    fn expected_frame_rows(&self) -> usize {
        let intermediates = self
            .deep_depth
            .map(|depth| usize::try_from(depth - 1).unwrap_or(usize::MAX))
            .unwrap_or(0);
        self.frames.len() + intermediates
    }

    /// 把某帧的期望摊平出来：显式行优先，其次 `deep_chain` 规则。
    fn expected_for(&self, name: &str) -> Option<ExpectedFrame> {
        if let Some(frame) = self.frames.get(name) {
            return Some(*frame);
        }
        let total_each = self.deep_total_each?;
        let depth = self.deep_depth?;
        let index = name
            .strip_prefix("deep.d")
            .and_then(|tail| tail.parse::<u64>().ok())?;
        // 叶子在 `frames:` 里显式给了，这里只覆盖 d0..d(depth-2)。
        if index >= depth - 1 {
            return None;
        }
        Some(ExpectedFrame {
            self_weight: 0.0,
            total_weight: total_each,
        })
    }

    /// golden 用的是 domain 枚举的规范名（`WALL_CLOCK`），`--profile-type` 收的是采集器
    /// 口径的短名（`wall-clock`）。这里只做下划线→连字符，不另建第二张映射表。
    fn profile_type_flag(&self) -> String {
        self.profile_type.to_lowercase().replace('_', "-")
    }
}

#[derive(Debug, PartialEq)]
enum Section {
    Top,
    Frames,
    DeepChain,
    Verdicts,
}

fn split_key_value(line: &str) -> (&str, &str) {
    let (key, rest) = line.split_once(':').expect("YAML 键值行");
    (key.trim(), rest.trim())
}

fn strip_comment(value: &str) -> &str {
    value.split('#').next().unwrap_or(value).trim()
}

/// 解析 `main: { self: 1, total: 37 }`（行尾可能带 `# 注释`，必须先剖掉）。
fn parse_frame_row(line: &str) -> Option<(String, ExpectedFrame)> {
    let brace = line.find('{')?;
    let close = line.find('}')?;
    let (name, _) = line.split_at(brace);
    let inner = line.get(brace + 1..close)?;
    let name = name.trim().trim_end_matches(':').trim().to_string();
    if name.is_empty() {
        return None;
    }
    let mut self_weight = f64::NAN;
    let mut total_weight = f64::NAN;
    for cell in inner.split(',') {
        let (key, value) = cell.split_once(':')?;
        let value: f64 = value.trim().parse().ok()?;
        match key.trim() {
            "self" => self_weight = value,
            "total" => total_weight = value,
            _ => return None,
        }
    }
    // 两个数字缺一个就不是合法的期望行——宁可漏读也不能拿 NaN 去对账。
    if !self_weight.is_finite() || !total_weight.is_finite() {
        return None;
    }
    Some((
        name,
        ExpectedFrame {
            self_weight,
            total_weight,
        },
    ))
}

/// 报告里的 `weight_unit` 标签 = golden 单位写法在 domain 侧的规范名（一一对应，非自造）。
fn expected_unit_tag(golden_unit: &str) -> &'static str {
    match golden_unit {
        "samples" => "COUNT",
        "ms" => "MILLISECONDS",
        other => panic!("golden 里出现了本文件没登记的单位: {other}"),
    }
}

/// 在明细里按帧名取一行。
fn frame_row(report: &Value, name: &str) -> Value {
    report["frames"]
        .as_array()
        .expect("frames 必须是数组")
        .iter()
        .find(|row| row["frame"] == name)
        .unwrap_or_else(|| panic!("明细里缺帧 {name}"))
        .clone()
}

// --------------------------------------------------------------------------------------
// 命令面
// --------------------------------------------------------------------------------------

#[test]
fn the_cpu_command_group_is_advertised_with_its_options() {
    // --help 不需要真工作区，但全局 `--data-dir` 是必填语义的一部分：给个临时目录，
    // 而不是拿 `/nonexistent` 去赌入口层不碰磁盘。
    let dir = tempfile::tempdir().expect("临时工作区必须可建");
    let top = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .arg("--help")
        .output()
        .expect("CLI 必须可执行");
    let text = String::from_utf8_lossy(&top.stdout).to_string();
    assert!(top.status.success(), "--help 必须以 0 结束");
    assert!(
        text.contains("\n  cpu "),
        "`jpa --help` 必须登记一级命令 cpu：{text}"
    );

    let group = jpa(dir.path(), false, &["cpu", "--help"]);
    let group_text = group.stdout;
    for verb in ["analyze", "quality"] {
        assert!(
            group_text.contains(verb),
            "`jpa cpu --help` 必须列出 {verb}：{group_text}"
        );
    }

    let help = jpa(dir.path(), false, &["cpu", "analyze", "--help"]);
    // 计划 §6.1 逐项列出的开关，一个都不能缺：少一个就是能力面缩水而文档不知道。
    for flag in [
        "--dataset",
        "--profile-type",
        "--top",
        "--diff",
        "--flame-json",
        "--flame-svg",
        // 单位声明是 collapsed 路径的必需项（collapsed 不含单位），不在 §6.1 的字面清单里，
        // 但没有它整个 wall 口径就无法表达。
        "--weight-unit",
        "--baseline",
        "--width",
        "--key-limit",
    ] {
        assert!(
            help.stdout.contains(flag),
            "`jpa cpu analyze --help` 必须登记 {flag}：{}",
            help.stdout
        );
    }
}

// --------------------------------------------------------------------------------------
// golden 逐数字对账
// --------------------------------------------------------------------------------------

#[test]
fn the_declared_cpu_analysis_matches_the_golden_frame_table() {
    let scene = imported();
    let table = golden("GD-P12");
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
            // 明细必须能覆盖整张期望表：`--top` 不传导时这里会先红。
            "--top",
            "200",
        ],
    );
    assert_eq!(run.code, 0, "干净分析应退 0，stderr: {}", run.stderr);
    let report = run.data();

    // ---- 总量与计数 ----
    assert_eq!(
        report["total_weight"].as_f64(),
        Some(table.total_weight),
        "合计权重与 golden 不符"
    );
    assert_eq!(report["absorbed"].as_u64(), Some(table.stack_count));
    assert_eq!(report["observed"].as_u64(), Some(table.stack_count));
    assert_eq!(report["samples"].as_u64(), Some(table.stack_count));
    assert_eq!(report["stacks"].as_u64(), Some(table.stack_count));
    assert_eq!(
        report["denominator_value"].as_f64(),
        Some(table.total_weight),
        "占比分母必须显式等于合计权重（§8.4）"
    );
    assert_eq!(report["weight_is_conserved"], Value::Bool(true));
    assert_eq!(report["profile_type"], table.profile_type.as_str());
    assert_eq!(report["weight_unit"], expected_unit_tag(&table.unit));
    assert_eq!(report["profile_type_declared"], Value::Bool(true));
    // 声明生效的直接证据：17 条样本的口径全部来自调用方而不是猜出来的。
    assert_eq!(
        report["semantics_from_caller"].as_u64(),
        Some(table.stack_count)
    );
    assert_eq!(
        report["refusals"]
            .as_array()
            .expect("refusals 是数组")
            .len(),
        0,
        "口径齐全时不该有任何拒绝"
    );

    // ---- 树形恒等式：Self + Σ子Self == Total（每个非叶子成立）----
    let identity = &report["identity_check"];
    assert!(identity["checked"].as_u64().expect("核对数 > 0") > 0);
    assert_eq!(identity["violated"].as_u64(), Some(0));
    assert_eq!(identity["subtree_violated"].as_u64(), Some(0));
    assert_eq!(identity["held"], identity["checked"], "有节点未通过恒等式");

    // ---- 逐帧 Self/Total 与 golden 全表对账 ----
    assert_eq!(
        report["frame_rows_total"].as_u64(),
        Some(u64::try_from(table.expected_frame_rows()).expect("行数非负")),
        "明细总行数 ≠ golden 的单值帧 + deep 链中间帧"
    );
    let rows = report["frames"].as_array().expect("frames 是数组");
    assert_eq!(rows.len(), table.expected_frame_rows());
    // ΣSelf == total_weight：golden notes 里的「聚合不吞/不造权重」最强断言。
    let sum_self: f64 = rows
        .iter()
        .map(|row| row["self_weight"].as_f64().unwrap())
        .sum();
    assert_eq!(sum_self, table.total_weight, "ΣSelf ≠ total_weight");

    for row in rows {
        let name = row["frame"].as_str().expect("帧名是字符串");
        let expected = table
            .expected_for(name)
            .unwrap_or_else(|| panic!("报告里的帧 {name} 不在 golden 表里（凭空多出的数字）"));
        assert_eq!(
            row["self_weight"].as_f64(),
            Some(expected.self_weight),
            "帧 {name} 的 Self 与 golden 不符"
        );
        assert_eq!(
            row["total_weight"].as_f64(),
            Some(expected.total_weight),
            "帧 {name} 的 Total 与 golden 不符"
        );
    }
    // 反向再走一遍：golden 的每一行都必须在报告里出现，否则上面的循环是自证。
    for name in table.frames.keys() {
        let row = frame_row(&report, name);
        assert_eq!(row["frame"], name.as_str());
    }

    // ---- 深度链：49 个中间帧按规则整体核对 ----
    let depth = usize::try_from(table.deep_depth.expect("GD-P12 有 deep_chain")).unwrap();
    assert_eq!(depth, usize::try_from(table.depth_max).expect("深度非负"));
    let intermediate_total = table.deep_total_each.expect("deep_chain 给了中间帧 Total");
    for index in 0..depth - 1 {
        let row = frame_row(&report, &format!("deep.d{index}"));
        assert_eq!(
            row["total_weight"].as_f64(),
            Some(intermediate_total),
            "deep.d{index} 的 Total 应按 deep_chain 规则成立"
        );
        assert_eq!(row["self_weight"].as_f64(), Some(0.0), "deep.d{index} Self");
    }
    assert_eq!(
        report["flame"]["max_depth"].as_u64(),
        Some(table.depth_max),
        "建树深度要与 golden depth_max 一致"
    );

    // ---- §9.4 注意事项原文随数字交付 ----
    let caveats = report["caveats"].as_array().expect("caveats 是数组");
    let pairs: Vec<(&str, &str)> = caveats
        .iter()
        .map(|pair| {
            let cell = pair.as_array().expect("每条 caveat 是 [指标, 文案]");
            (
                cell[0].as_str().expect("指标名是字符串"),
                cell[1].as_str().expect("文案是字符串"),
            )
        })
        .collect();
    for metric in [
        "SAMPLE_COUNT",
        "SELF_SAMPLE_COUNT",
        "TOTAL_SAMPLE_COUNT",
        "SELF_WEIGHT",
        "TOTAL_WEIGHT",
    ] {
        assert!(
            pairs.iter().any(|(name, _)| *name == metric),
            "§9.4 口径 {metric} 的注意事项缺失：{pairs:?}"
        );
    }
    assert!(
        pairs
            .iter()
            .any(|(name, text)| *name == "SAMPLE_COUNT" && text.contains("不等于方法调用次数")),
        "Sample Count ≠ 调用次数这条必须原文出现：{pairs:?}"
    );

    // ---- 来源追溯 ----
    let provenance = report["provenance"].as_array().expect("provenance 是数组");
    assert!(!provenance.is_empty(), "报告必须说明数字从哪读来");
    let joined = provenance
        .iter()
        .map(|line| line.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("profile_sample_index"),
        "追溯要指到落库通道：{joined}"
    );
    assert!(joined.contains(&scene.cpu), "追溯要带上数据集 id：{joined}");
}

#[test]
fn analysis_output_is_reproducible_across_processes() {
    let scene = imported();
    let table = golden("GD-P12");
    let once = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
            "--top",
            "200",
        ],
    );
    let twice = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
            "--top",
            "200",
        ],
    );
    assert_eq!(once.code, twice.code);
    // 同一个工作区、同一批数据 ⇒ 整个 data 必须逐字段相等（身份字段本来也一样）。
    // 只比行数会比不出「逐帧顺序乱了」，而那正是排序规则承诺的东西。
    assert_eq!(
        serde_json::to_string(&once.data()).expect("报告可序列化"),
        serde_json::to_string(&twice.data()).expect("报告可序列化"),
        "同一数据集两次独立分析的逐帧顺序/数字出现漂移"
    );
}

// --------------------------------------------------------------------------------------
// 语义硬禁令（§8.4 / §13.4）
// --------------------------------------------------------------------------------------

#[test]
fn without_a_declared_unit_no_sample_is_absorbed() {
    let scene = imported();
    let table = golden("GD-P12");
    let run = jpa(
        scene.dir.path(),
        true,
        &["cpu", "analyze", "--dataset", &scene.cpu],
    );
    // 「一条可加性口径都没建立」是数据不足，不是参数写错，也不是成功。
    assert_eq!(run.code, 12, "stderr: {}", run.stderr);
    let report = run.data();
    assert_eq!(report["absorbed"].as_u64(), Some(0));
    assert_eq!(report["total_weight"].as_f64(), Some(0.0));
    assert_eq!(report["observed"].as_u64(), Some(table.stack_count));
    assert_eq!(report["weight_is_conserved"], Value::Bool(false));
    assert_eq!(report["profile_type"], "UNKNOWN", "没有声明也没有推断依据");
    assert_eq!(report["frames"].as_array().map(Vec::len), Some(0));
    assert_eq!(report["hotspots"].as_array().map(Vec::len), Some(0));
    let refusals = report["refusals"].as_array().expect("refusals 是数组");
    assert_eq!(refusals.len(), 1, "拒绝必须记账而不是静默");
    assert_eq!(refusals[0][0], "WEIGHT_NOT_DECLARED");
    assert_eq!(refusals[0][2].as_u64(), Some(table.stack_count));
    let limit = report["confidence_limit"]
        .as_str()
        .expect("必须有 confidence_limit");
    assert!(
        limit.starts_with("PARTIAL"),
        "Partial Result 必须显式声明：{limit}"
    );
    // 观察量与核对量也一起归零：没入账就不许留数字。
    let identity = &report["identity_check"];
    assert_eq!(identity["checked"].as_u64(), Some(0));
    assert_eq!(report["semantics_from_caller"].as_u64(), Some(0));
}

#[test]
fn a_declared_wall_clock_profile_is_not_read_as_cpu_time() {
    let scene = imported();
    let table = golden("GD-P13");
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.wall,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let report = run.data();
    // 单位声明为 ms ⇒ 语义必须是墙上时间估计，而不是退化成事件计数。
    assert_eq!(report["profile_type"], table.profile_type.as_str());
    assert_eq!(report["weight_unit"], expected_unit_tag(&table.unit));
    assert_eq!(report["weight_semantics"], "ESTIMATED_WALL_CLOCK_TIME");
    assert_eq!(
        report["total_weight"].as_f64(),
        Some(table.total_weight),
        "wall 数据集必须能求和（历史上这条被单位查表卡死）"
    );
    assert_eq!(report["absorbed"].as_u64(), Some(table.stack_count));
    assert_eq!(
        report["frame_rows_total"].as_u64(),
        Some(table.frames.len() as u64)
    );
    for name in table.frames.keys() {
        let row = frame_row(&report, name);
        let expected = table.frames[name];
        assert_eq!(
            row["self_weight"].as_f64(),
            Some(expected.self_weight),
            "{name} Self"
        );
        assert_eq!(
            row["total_weight"].as_f64(),
            Some(expected.total_weight),
            "{name} Total"
        );
    }
    // 帧名隔离：CPU 独有的帧不得出现在 wall 报告里（两份 golden 只有 `main` 同名）。
    let cpu = golden("GD-P12");
    let shared: Vec<String> = cpu
        .frames
        .keys()
        .filter(|name| table.frames.contains_key(name.as_str()))
        .cloned()
        .collect();
    assert_eq!(
        shared,
        vec!["main".to_string()],
        "两份 golden 的同名帧集与文档不符，隔离断言失去意义"
    );
    for name in cpu
        .frames
        .keys()
        .filter(|name| !table.frames.contains_key(name.as_str()))
    {
        assert!(
            report["frames"]
                .as_array()
                .expect("frames 是数组")
                .iter()
                .all(|row| row["frame"] != name.as_str()),
            "CPU 侧的帧 {name} 串到了 wall 报告里"
        );
    }
    // 同名的 `main` 必须带 wall 侧的权重而不是 CPU 侧的：两边都不为 0 且不相等。
    let wall_main = frame_row(&report, "main")["total_weight"].as_f64();
    let cpu_main = cpu.frames["main"].total_weight;
    assert_eq!(wall_main, Some(table.frames["main"].total_weight));
    assert_ne!(wall_main, Some(cpu_main), "同名帧跨类型混算了");
}

// --------------------------------------------------------------------------------------
// 差分（§12.3 可比性前置）
// --------------------------------------------------------------------------------------

#[test]
fn a_cross_type_diff_refuses_to_emit_numbers() {
    let scene = imported();
    // 候选 = CPU，基线 = wall：golden `differential_verdicts` 里 (GD-P13, GD-P12) 那条。
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            "cpu",
            "--weight-unit",
            "samples",
            "--diff",
            "baseline",
            "--baseline",
            &scene.wall,
        ],
    );
    assert_eq!(run.code, 17, "被拒的差分必须让脚本察觉：{}", run.stderr);
    let diff = run.data()["diff"].clone();
    assert_eq!(diff["verdict"], "NOT_COMPARABLE");
    assert_eq!(diff["nodes"].as_u64(), Some(0), "不可比不得产出任何 Δ 数字");
    assert_eq!(diff["bands"].as_array().map(Vec::len), Some(0));
    assert_eq!(diff["top"].as_array().map(Vec::len), Some(0));
    assert_ne!(diff["rejected"], Value::Null, "必须说明为什么没有数字");
    // 差异轴清单要能指到 Profile Type——这正是 §13.4 第 1 条禁止混起来算的那一轴。
    let differing = diff["differing"].as_array().expect("differing 是数组");
    assert!(
        differing.iter().any(|axis| axis == "Profile Type"),
        "差异轴清单缺 Profile Type：{differing:?}"
    );
}

#[test]
fn a_self_diff_is_comparable_and_yields_zero_deltas() {
    let scene = imported();
    let table = golden("GD-P13");
    let declared_type = table.profile_type_flag();
    let mut args = vec!["cpu", "analyze", "--dataset", &scene.wall];
    args.extend([
        "--profile-type",
        declared_type.as_str(),
        "--weight-unit",
        table.unit.as_str(),
    ]);
    args.extend(["--diff", "baseline", "--baseline", &scene.wall]);
    let run = jpa(scene.dir.path(), true, &args);
    assert_eq!(run.code, 0, "自差分没有理由被拒：{}", run.stderr);
    let report = run.data();
    let diff = &report["diff"];

    // golden 的两条 verdict 逐条按 (baseline, target) 取用，不硬编码。
    let self_row = table
        .verdicts
        .iter()
        .find(|(_, target, _, _)| target == "GD-P13")
        .expect("golden 必须登记自身对自身的 verdict");
    assert_eq!(self_row.2, "COMPARABLE");
    assert_eq!(diff["verdict"], self_row.2);
    assert_eq!(diff["differing"].as_array().map(Vec::len), Some(0));
    assert_eq!(diff["rejected"], Value::Null);
    assert_eq!(diff["requires_normalization"], Value::Bool(false));
    assert_eq!(diff["nodes"].as_u64(), Some(table.frames.len() as u64));
    let delta = self_row.3.expect("golden 给自差分登记了 delta_total");
    assert_eq!(delta, 0.0);
    let top = diff["top"].as_array().expect("top 是数组");
    assert_eq!(top.len(), table.frames.len(), "每个帧都要出现在 Δ 表里");
    for line in top {
        let text = line.as_str().expect("Δ 行是字符串");
        assert!(
            text.ends_with(&format!("Δ {}", delta as i64)),
            "自差分必须恒为 Δ 0：{text}"
        );
    }
    let bands = diff["bands"].as_array().expect("bands 是数组");
    assert_eq!(bands.len(), 1, "只有不变一档：{bands:?}");
    assert_eq!(bands[0][0], "BAND_UNCHANGED");
    assert_eq!(bands[0][1].as_u64(), Some(table.frames.len() as u64));
    assert_eq!(diff["confidence"], "GROUNDED");
}

#[test]
fn window_and_version_diffs_report_the_missing_input() {
    let scene = imported();
    let table = golden("GD-P13");
    for (mode, expected) in [("window", "时间窗"), ("version", "版本")] {
        let run = jpa(
            scene.dir.path(),
            true,
            &[
                "cpu",
                "analyze",
                "--dataset",
                &scene.wall,
                "--profile-type",
                &table.profile_type_flag(),
                "--weight-unit",
                &table.unit,
                "--diff",
                mode,
            ],
        );
        assert_eq!(run.code, 17, "{mode} 差分缺输入必须可见：{}", run.stderr);
        let diff = run.data()["diff"].clone();
        assert_eq!(diff["mode"], mode.to_uppercase());
        assert_eq!(diff["nodes"].as_u64(), Some(0), "{mode} 模式不得伪造数字");
        let rejected = diff["rejected"]
            .as_str()
            .unwrap_or_else(|| panic!("{mode} 要说清缺什么"));
        assert!(
            rejected.contains(expected),
            "{mode} 的拒绝理由要指到缺的输入：{rejected}"
        );
    }
}

#[test]
fn requesting_a_diff_without_a_baseline_is_a_contradiction() {
    let scene = imported();
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            "cpu",
            "--weight-unit",
            "samples",
            "--diff",
            "baseline",
        ],
    );
    // 不能因为「先走了别的分支」就把这句话吞掉——用户会以为差分跑了。
    assert_eq!(run.code, 2, "stderr: {}", run.stderr);
    assert_eq!(run.error_label(), "USAGE_ERROR");
    assert!(
        run.message().contains("--baseline"),
        "要指回缺哪个开关：{}",
        run.message()
    );
}

// --------------------------------------------------------------------------------------
// 目标定位（与 `data` 命令组同一口径）
// --------------------------------------------------------------------------------------

#[test]
fn an_unregistered_dataset_id_exits_four_rather_than_twelve() {
    let scene = imported();
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            "00000000-0000-0000-0000-000000000000",
        ],
    );
    // 4 = 目标不存在，2 = 参数写错：脚本要能区分「换个 id」与「改个选项」。
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert_eq!(run.error_label(), "TARGET_NOT_FOUND");
    let quality = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "quality",
            "--dataset",
            "00000000-0000-0000-0000-000000000000",
        ],
    );
    assert_eq!(quality.code, 4, "analyze 与 quality 必须同口径");
}

#[test]
fn a_non_profile_dataset_exits_twelve_and_says_which_type_it_is() {
    let dir = tempfile::tempdir().expect("临时工作区必须可建");
    let gc = import(dir.path(), &fixture(GC_LOG));
    let run = jpa(dir.path(), true, &["cpu", "analyze", "--dataset", &gc]);
    // 登记了但不是 Profile：目标存在（不是 4），数据不合用（12）。
    assert_eq!(run.code, 12, "stderr: {}", run.stderr);
    let message = run.message();
    assert!(
        message.contains("GC"),
        "必须说出该数据集实际的类型，否则用户不知道该换哪个 id：{message}"
    );
}

// --------------------------------------------------------------------------------------
// 导出（§14）
// --------------------------------------------------------------------------------------

#[test]
fn flame_graph_exports_land_on_disk_without_losing_nodes() {
    let scene = imported();
    let out = scene.dir.path().join("flame");
    std::fs::create_dir_all(&out).expect("导出目录必须可建");
    let json = out.join("flame.json");
    let svg = out.join("flame.svg");
    let table = golden("GD-P12");
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
            "--flame-json",
            &json.to_string_lossy(),
            "--flame-svg",
            &svg.to_string_lossy(),
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let report = run.data();
    let summary = &report["flame"];
    assert_eq!(summary["basis_kind"], "WIDTH_FROM_AGGREGATED_WEIGHT");
    assert_eq!(summary["weight_conserved"], Value::Bool(true));
    assert_eq!(
        summary["geometry_violations"].as_array().map(Vec::len),
        Some(0),
        "布局不得违反父子宽度关系"
    );
    assert_eq!(
        summary["stacks_absorbed"].as_u64(),
        Some(table.stack_count),
        "一条栈都不该被丢"
    );
    assert_eq!(summary["refused_stacks"].as_u64(), Some(0));
    assert_eq!(summary["invalid_weights"].as_u64(), Some(0));

    // 导出布局用不聚合的那一份：一个节点都不丢。
    assert_eq!(
        summary["exported_nodes"].as_u64(),
        summary["node_count"].as_u64(),
        "导出节点数必须等于树节点数（渲染聚合只属于 UI）"
    );
    let written = summary["exported"].as_array().expect("exported 是数组");
    assert_eq!(written.len(), 2, "两个导出路径都要回填：{written:?}");

    let payload = std::fs::read_to_string(&json).expect("flame.json 必须落盘");
    let tree: Value = serde_json::from_str(&payload).expect("flame.json 必须是合法 JSON");
    assert_eq!(
        tree["export_schema"], "jpa-flame-json/1",
        "导出物要带格式版本，否则下游无法判兼容性"
    );
    assert_eq!(
        tree["totals"]["node_count"].as_u64(),
        summary["node_count"].as_u64()
    );
    assert_eq!(
        tree["totals"]["root_total"].as_f64(),
        Some(table.total_weight)
    );
    assert_eq!(
        tree["legend"]["WEIGHT_UNIT"],
        expected_unit_tag(&table.unit)
    );
    // 根节点不进 `nodes` 数组（它由 totals 表达），除此之外一个子节点都不能少。
    let exported_rows = tree["nodes"].as_array().map(Vec::len);
    let tree_nodes = summary["node_count"]
        .as_u64()
        .and_then(|count| usize::try_from(count).ok());
    assert_eq!(
        exported_rows,
        tree_nodes.map(|count| count - 1),
        "导出必须覆盖除根节点外的全部树节点（节点 {tree_nodes:?}，实际导出 {exported_rows:?}）"
    );

    let drawing = std::fs::read_to_string(&svg).expect("flame.svg 必须落盘");
    assert!(
        drawing.starts_with("<svg"),
        "SVG 要以标签开头：{}",
        &drawing[..40.min(drawing.len())]
    );
    assert!(drawing.contains("</svg>"), "SVG 必须闭合");
    assert!(drawing.contains(&scene.cpu), "SVG 标题要能追溯到数据集");
}

// --------------------------------------------------------------------------------------
// 质量检测（WP-P4-003）
// --------------------------------------------------------------------------------------

#[test]
fn quality_reports_four_dimensions_and_never_scores() {
    let scene = imported();
    let run = jpa(
        scene.dir.path(),
        true,
        &["cpu", "quality", "--dataset", &scene.cpu],
    );
    // 有 HIGH 档发现 ⇒ 数字不可信 ⇒ DataIncomplete。
    assert_eq!(run.code, 12, "stderr: {}", run.stderr);
    let report = run.data();
    let payload = &report["quality"];
    let findings = payload["findings"].as_array().expect("findings 是数组");
    assert!(!findings.is_empty());
    let dimensions: Vec<&str> = findings
        .iter()
        .map(|finding| finding["dimension"].as_str().expect("维度是字符串"))
        .collect();
    // WP-P4-003 的四维必须全部有表态（缺维等于没测）。
    for dimension in [
        "SAMPLING_LOSS",
        "TIMESTAMP_QUALITY",
        "STACK_COMPLETENESS",
        "WEIGHT_RELIABILITY",
    ] {
        assert!(
            dimensions.contains(&dimension),
            "四维质量检测缺 {dimension}：{dimensions:?}"
        );
    }
    assert_eq!(payload["max_severity"], "HIGH");
    // 「只记录观测值，不打分」是 profile.rs:1554 注释的硬约束，必须可断言。
    let rendered = serde_json::to_string(payload).expect("质量摘要可序列化");
    assert!(
        !rendered.contains("\"score\""),
        "质量报告不得出现打分字段：{rendered}"
    );
    // 原始观测量逐条列出（[名称, 计数] 的平铺形式，上层不需要自己猜）。
    let observations = payload["observations"]
        .as_array()
        .expect("observations 是数组");
    let names: Vec<&str> = observations
        .iter()
        .filter_map(|pair| pair.get(0).and_then(Value::as_str))
        .collect();
    assert!(!observations.is_empty(), "质量报告必须带原始观测量");
    for raw in ["SAMPLES", "STACKS", "INVALID_WEIGHTS"] {
        assert!(names.contains(&raw), "观测量缺 {raw}：{names:?}");
    }
    assert_eq!(payload["detector_version"], "p4-wp-p4-003-r1");
    // 无法映射到 §21.2 统一质量模型的发现要如实计数，不得静默吞掉。
    assert_eq!(payload["unmappable"].as_u64(), Some(3));
    let conclusions = report["conclusions"]
        .as_array()
        .expect("conclusions 是数组");
    assert!(
        conclusions.iter().any(
            |line| line.as_str().unwrap_or_default().contains("unmappable")
                || line.as_str().unwrap_or_default().contains("无法映射")
        ),
        "结论里要复述映射限制：{conclusions:?}"
    );
}

// --------------------------------------------------------------------------------------
// 资源预算（风险表「大规模内存失控」）
// --------------------------------------------------------------------------------------

#[test]
fn a_key_budget_overflow_degrades_instead_of_growing_unbounded() {
    let scene = imported();
    let table = golden("GD-P12");
    let run = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
            "--key-limit",
            "3",
        ],
    );
    // 降级不是失败：数字照出、缺口照报 ⇒ 17。
    assert_eq!(run.code, 17, "stderr: {}", run.stderr);
    let report = run.data();
    assert_eq!(report["absorbed"].as_u64(), Some(table.stack_count));
    assert_eq!(report["total_weight"].as_f64(), Some(table.total_weight));
    assert_eq!(report["weight_is_conserved"], Value::Bool(true));
    // 键预算生效的直接证据：逐帧明细被压到 3 行，而 total_weight 仍是全量。
    assert_eq!(report["frame_rows_total"].as_u64(), Some(3));
    let note = report["completeness_note"].as_str().expect("必须披露缺口");
    assert!(note.starts_with("PARTIAL"), "缺口要显式声明：{note}");
    assert!(note.contains("键预算"), "要指到是哪个旋钮造成的：{note}");
    // 无预算时明细铺满全表，证明上面那 3 行确实是预算砍的而不是本来就只有 3 行。
    let plain = jpa(
        scene.dir.path(),
        true,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
            "--top",
            "200",
        ],
    );
    assert!(plain.data()["frame_rows_total"].as_u64() > Some(3));
}

// --------------------------------------------------------------------------------------
// 人读形态与参数取值面
// --------------------------------------------------------------------------------------

#[test]
fn the_text_rendering_carries_the_caveat_and_provenance_lines() {
    let scene = imported();
    let table = golden("GD-P12");
    let run = jpa(
        scene.dir.path(),
        false,
        &[
            "cpu",
            "analyze",
            "--dataset",
            &scene.cpu,
            "--profile-type",
            &table.profile_type_flag(),
            "--weight-unit",
            &table.unit,
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let text = &run.stdout;
    // 四轴各一张表，每轴表头只出现一次（重复渲染会让「有几个轴」变成不可数）。
    for axis in ["热点线程", "热点方法", "热点类", "热点调用栈"] {
        assert_eq!(
            text.matches(axis).count(),
            1,
            "轴 {axis} 的表头应恰好出现一次：{text}"
        );
    }
    assert!(text.contains("§9.4"), "注意事项要标明出处：{text}");
    for line in [
        "不等于方法调用次数",
        "取决于栈聚合规则",
        "不代表精确调用数",
        "必须保留权重单位",
        "需要明确聚合方式",
    ] {
        assert!(text.contains(line), "缺 §9.4 原文「{line}」：{text}");
    }
    assert!(text.contains("追溯："), "人读形态也要给追溯：{text}");
    assert!(
        text.contains(&format!("{}", table.total_weight as i64)),
        "合计数字要出现在正文里：{text}"
    );
    assert!(
        run.stderr.is_empty(),
        "正常结果不得往 stderr 漏：{}",
        run.stderr
    );
}

#[test]
fn unsupported_option_values_exit_two_and_list_the_admissible_set() {
    let scene = imported();
    let cases = [
        ("--profile-type", "bogus", "cpu|wall|alloc|lock"),
        (
            "--weight-unit",
            "per-second",
            "samples|nanos|millis|micros|bytes",
        ),
        ("--diff", "nope", "baseline|window|version"),
    ];
    for (flag, value, admissible) in cases {
        let run = jpa(
            scene.dir.path(),
            true,
            &["cpu", "analyze", "--dataset", &scene.cpu, flag, value],
        );
        assert_eq!(run.code, 2, "{flag} {value} 必须当参数错误：{}", run.stderr);
        let message = run.message();
        assert!(
            message.contains(admissible),
            "{flag} 的错误要说清可用取值，否则用户只能试：{message}"
        );
    }
}
