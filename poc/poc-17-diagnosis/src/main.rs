//! POC-17 主流程：读采集件 → 观测抽取 → 静态阈值 + 规则式关联 → 与冻结真值表对账 → 打三张判定表。
//!
//! 退出码沿用门禁语义（`metrics::Verdict::exit_code`）：
//! `0` = PASS / PASS(CONDITIONAL)、`2` = NOT_ENOUGH_SAMPLES（算通过但必须登记缺项）、
//! `1` = FAIL。
//!
//! **`NOT_ENOUGH_SAMPLES` 不得读成 PASS**（P8 入口文档 O3）：采集件缺席时本命令
//! 走退出码 2，门禁步骤 `31-poc-17` 以 `run_step_c` 的 rc=2 语义登记为 CONDITIONAL，
//! 而不是把「没采到」折成「没有异常」。
//!
//! 两个臂（`JPA-09-005 §4.1` 的「PoC 不引 jpa-\*」纪律下，产品侧对应物在
//! `crates/analysis-anomaly` / `crates/analysis-root-cause`）：
//!
//! - 默认 / `--prototype`：原型臂，读 `--fixtures`（缺省 `fixtures/`）；
//! - `--engine-report <engine-report.json>`：**正式臂评测**——吃产品侧采集臂
//!   （`crates/application/examples/poc17_engine_eval.rs`）产出的事实文件，按同一
//!   套五式与九项出 §20.4 判定（`engine_report`）；同一轮里现跑原型臂作差分基线，
//!   不拄上一轮的数字（`JPA-08-005 §18` 要求两臂可比）；
//! - `selftest`：构造面反证臂，**完全不读盘**（门禁 `31b-poc-17-selftest`）。

use poc_17_diagnosis::detector::Thresholds;
use poc_17_diagnosis::groundtruth::Split;
use poc_17_diagnosis::metrics::Verdict;
use poc_17_diagnosis::{prototype, report, selftest};
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // 采集计划导出：`java/collect.sh` 从这里读场景名 / JVM 参数 / 需要哪几件，
    // 而不是在 shell 里再拄一份——两处各写一份就必然漂移（R-81 可复现性的前提）。
    if args.iter().any(|a| a == "--dump-plan") {
        print!("{}", dump_plan());
        return;
    }

    // 真值表导出（正式臂 `poc17_engine_eval` 的唯一真值入参）。派生物，不是第二份事实：
    // 内容每次从 `groundtruth::rows()` 现取，连同 checksum 一起写出去。
    if let Some(path) = arg_path(&args, "--dump-truth") {
        if let Err(e) = write_text(&path, &poc_17_diagnosis::groundtruth::dump_json()) {
            eprintln!("POC-17 真值导出失败：{e}");
            std::process::exit(1);
        }
        println!("POC-17 真值表已导出：{}", path.display());
        return;
    }

    if args.iter().any(|a| a == "selftest") {
        let code = match run_selftest(arg_path(&args, "--console")) {
            Ok(()) => 0,
            Err(reason) => {
                eprintln!("POC-17 构造面反证判红：{reason}");
                1
            }
        };
        std::process::exit(code);
    }

    // 正式臂评测：口径在本 crate，事实在产品侧（§4.1 的「PoC 不引 jpa-*」是单向纪律）。
    if let Some(path) = arg_path(&args, "--engine-report") {
        let code = match run_engine(&path, &args) {
            Ok(code) => code,
            Err(reason) => {
                eprintln!("POC-17 正式臂评测不可信：{reason}");
                1
            }
        };
        std::process::exit(code);
    }

    let dir = arg_path(&args, "--fixtures").unwrap_or_else(poc_17_diagnosis::fixtures_dir);
    let split = arg_split(&args);
    let fixtures: Option<&Path> = if dir.exists() { Some(&dir) } else { None };

    match run(
        fixtures,
        split,
        arg_path(&args, "--report"),
        emit(&args),
        // 观测缓存的落地根。缺省写回夹具目录，但那会**弄脏冻结数据集**
        // （`§11.5` 的回改禁条）；正式臂必须用 `--observations-root` 指到会话目录。
        arg_path(&args, "--observations-root"),
    ) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("POC-17 运行失败：{e}");
            std::process::exit(1);
        }
    }
}

/// `selftest` 臂：不读夹具，跑十条构造面反证并把表落盘。
fn run_selftest(console: Option<PathBuf>) -> Result<(), String> {
    let checks = selftest::run()?;
    let text = selftest::render(&checks);
    println!("{text}");
    if let Some(path) = &console {
        write_text(path, &text)?;
    }
    // 反证臂自身的反证：没有注入器源文件时判定式必须为真（否则 31b 是空跑）。
    if !selftest::probe_without_injector_source() {
        return Err("probe_without_injector_source 未判红：注入器计数臂可能是空跑".to_string());
    }
    let failed = checks.iter().filter(|c| !c.passed).count();
    if failed > 0 {
        return Err(format!("构造面反证 {failed} 条未过"));
    }
    Ok(())
}

/// 正式臂评测主流程。返回门禁退出码。
///
/// 两臂必须在**同一次调用**里算：原型臂的数字不是抄来的，而是拿同一份
/// 冻结采集件现跑一遍——否则两臂差分会混进「数据集变了」而不是「引擎变了」。
fn run_engine(report_path: &Path, args: &[String]) -> Result<i32, String> {
    use poc_17_diagnosis::engine_report;

    let text = std::fs::read_to_string(report_path)
        .map_err(|e| format!("读不到正式臂报告 {}: {e}", report_path.display()))?;
    let report: engine_report::EngineReport = serde_json::from_str(&text).map_err(|e| {
        format!("解析正式臂报告失败: {e}\n（格式变了就必须同时改臂与评测器，不得放宽字段）")
    })?;
    // 臂报里的 `observation_path` 是相对仓库根的路径，不指根就解不开——
    // 而解不开会把「证据完备度」算成 0，看起来像引擎证据差而不是读不到。
    let obs_root = arg_path(args, "--observations-root");
    let evaluated = engine_report::evaluate(&report, obs_root.as_deref())?;

    let dir = arg_path(args, "--fixtures").unwrap_or_else(poc_17_diagnosis::fixtures_dir);
    let fixtures: Option<&Path> = if dir.exists() { Some(&dir) } else { None };
    // 差分基线只取评测分片：正式臂跑的就是 `--split EVALUATION` 的七场。
    // （全片 11 场的原型臂头条数字另见 `--prototype`，两者不得混为一谈。）
    let (proto_outcomes, _) =
        prototype::run(fixtures, &Thresholds::default(), Some(Split::Evaluation));
    let proto_eval = prototype::evaluate(&proto_outcomes);

    let rendered = engine_report::render(&evaluated, &report, &proto_eval);
    println!("{rendered}");
    if let Some(path) = arg_path(args, "--report") {
        write_text(&path, &rendered)?;
    }

    let reasons = evaluated.reasons.join("、");
    match evaluated.verdict {
        Verdict::Pass => eprintln!("POC-17 正式臂 PASS"),
        Verdict::Conditional => eprintln!("POC-17 正式臂 PASS(CONDITIONAL)：{reasons}"),
        Verdict::NotEnoughSamples => {
            eprintln!("POC-17 正式臂 NOT_ENOUGH_SAMPLES：{reasons}——不得读成通过")
        }
        Verdict::Fail => eprintln!("POC-17 正式臂 FAIL：{reasons}"),
    }
    Ok(evaluated.verdict.exit_code())
}

/// 原型臂主流程。返回门禁退出码。
fn run(
    fixtures: Option<&Path>,
    split: Option<Split>,
    report_path: Option<PathBuf>,
    emit_observations: bool,
    observations_root: Option<PathBuf>,
) -> Result<i32, String> {
    let thresholds = Thresholds::default();
    let (outcomes, notes) = prototype::run(fixtures, &thresholds, split);
    let evaluation = prototype::evaluate(&outcomes);
    let overall = evaluation.overall();

    if emit_observations {
        // 写侧根：给了 `--observations-root` 就用它，否则才回落到夹具目录。
        if let Some(root) = observations_root.as_deref().or(fixtures) {
            for outcome in outcomes.iter().filter(|o| o.ran) {
                let dir = poc_17_diagnosis::scenario_dir(root, outcome.scenario_id);
                let path = dir.join(poc_17_diagnosis::artifact::OBSERVATION);
                let json = serde_json::to_string_pretty(&outcome.observation)
                    .map_err(|e| format!("序列化观测失败 {}: {e}", path.display()))?;
                write_text(&path, &json)?;
            }
        }
    }

    let text = report::render(&outcomes, &evaluation, overall.clone(), &notes);
    println!("{text}");
    if let Some(path) = &report_path {
        write_text(path, &text)?;
    }

    let (verdict, missing) = overall;
    match verdict {
        Verdict::Pass => eprintln!("POC-17 PASS（原型臂）"),
        Verdict::Conditional => eprintln!(
            "POC-17 PASS(CONDITIONAL)：缺项 {}——误报/漏报基线已登记，正式引擎臂待 Stage 9 复跑",
            missing.join("、")
        ),
        Verdict::NotEnoughSamples => eprintln!(
            "POC-17 NOT_ENOUGH_SAMPLES：缺项 {}——不得读成通过",
            missing.join("、")
        ),
        Verdict::Fail => eprintln!("POC-17 FAIL：{}", missing.join("、")),
    }
    Ok(verdict.exit_code())
}

/// 逐场景一行：`id \t source_line \t jdk8 \t 采集件列表 \t JVM 参数`。
fn dump_plan() -> String {
    let mut out = String::new();
    for scenario in poc_17_diagnosis::scenarios::ALL.iter() {
        let artifacts: Vec<&str> = scenario.artifacts.iter().map(|a| a.label()).collect();
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            scenario.id,
            scenario.source_line,
            if scenario.jdk8_runnable {
                "jdk8"
            } else {
                "no-jdk8"
            },
            artifacts.join(","),
            scenario.jvm_args.join(" "),
        ));
    }
    out
}

fn arg_path(args: &[String], flag: &str) -> Option<PathBuf> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
}

/// `--split calibration|evaluation`（先定后测的执行面，R-77）。
fn arg_split(args: &[String]) -> Option<Split> {
    let value = args
        .iter()
        .position(|a| a == "--split")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    match value.as_str() {
        "calibration" => Some(Split::Calibration),
        "evaluation" => Some(Split::Evaluation),
        _ => None,
    }
}

/// `--emit-observations` 开关（把抽出的观测向量缓存回采集件目录，便于复核）。
fn emit(args: &[String]) -> bool {
    args.iter().any(|a| a == "--emit-observations")
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("建目录失败 {}: {e}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("写失败 {}: {e}", path.display()))
}
