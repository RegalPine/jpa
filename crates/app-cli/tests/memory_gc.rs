//! `jpa memory` / `jpa gc` 命令组的端到端验收（P5 计划 §Stage 7.1，WP-P5-005~011 出口）。
//!
//! ## 为什么库层有 81 个 lib 测试还要在二进制上再跑
//!
//! `jpa-application` 的单测证的是服务判定本身；本文件证的是**判定能穿过
//! 「参数解析 → 服务调用 → 输出格式 → 退出码」这条真实链路到达用户**。中间任何一环
//! 丢字段（`--policy` 没接到、退出码被入口层硬编码 0）都不会让库测试变红。
//!
//! ## 红线断言是本文件的主角
//!
//! P5 计划裁定 §5 / §7 / Stage 5.3：**只出 LeakCandidate，不出「泄漏」结论**。
//! 这条纪律在文案层必须逐出口验证——parser、service、report 三层都过了线，
//! 但 CLI 的人读摘要自己拼字符串也可能把禁词写进去。
//!
//! ## 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `memory_analyze_parses_the_synthetic_dump_and_carries_the_summary` | §Stage 7.1 D-87 文件入口可用；解析计数与 golden 构造值一致 |
//! | `leak_candidates_carry_reason_and_disproof_and_never_say_leak` | Stage 5.3 候选双件套 + 文案红线逐出口验证 |
//! | `the_policy_knob_is_wired_through_and_rejects_unknown_labels` | --policy 接通 + 未知取值退 2 并列出合法集 |
//! | `memory_report_markdown_has_disclaimer_before_numbers` | Stage 7.2 报告免责声明在数字之前 |
//! | `memory_json_conflict_with_markdown_format_is_a_usage_error` | JPA-06-002 §23 --json 信封单一文档 |
//! | `gc_metrics_splits_arms_by_family_and_discloses_unknown` | §6.1 分臂出数 + Unknown 臂显式披露 + DISCLAIMER 进 caveats |
//! | `gc_metrics_empty_window_is_data_incomplete_not_zero` | 空集是合法答复，DataIncomplete 而非伪装 0 |
//! | `gc_report_markdown_never_merges_families` | 报告层同样分臂呈现 |
//! | `a_wrong_extension_is_flagged_on_stderr_without_touching_the_result` | L5 后缀提醒只走 stderr |
//! | `the_singleton_section_is_absent_from_json_when_no_rule_breaches` | M4 空观察集不入契约；候选数组仍在 |
//! | `the_markdown_pins_the_singleton_section_apart_from_the_leak_candidates` | M4 两段分离 + 「未列出≠正常」披露进人读出口 |
//! | `extra_singleton_rules_reach_the_json_and_the_caveats` | M4 旋钮：--extra-singleton-rule → 观察行 source + 回显 + caveat |
//! | `an_invalid_rule_fails_before_any_report_is_emitted` | 非法规则退 2，不出报告（不静默丢弃） |
//! | `an_ignored_conflict_and_a_dead_rule_are_both_disclosed` | 同名未加 `!` 被丢、永不命中的规则都点名 |
//! | `the_section_shape_is_unchanged_when_no_rule_is_supplied` | 未开旋钮的 JSON 形状不变；开了死规则除 caveat 外一字不动 |
//! | `a_config_file_rule_reaches_the_analysis_without_a_flag` | 配置层 `analysis.singleton_rules` 真的被读（L3） |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// Stage 0.1 双臂合成件之一（identifier_size=8）。
const HPROF_ID8: &str = "hprof/synthetic/synthetic-h0-id8.hprof";
/// 合成 GC Log（带 G1 臂与大量事件）。
const GC_LOG: &str = "events/GD-P21-synthetic-gclog-columnar/raw/gc.log";

/// 合成件 `synthetic-h0-id8.hprof` 的期望退出码：**PARTIAL_SUCCESS(17)**，不是 0。
///
/// 该件 169 个节点里 48 个不可达（`StrongOnly` 口径；44 个内置垃圾 + 3 个只被
/// `referent` 边挂住的 `ref-target-*`），支配树判 `Degraded`。
/// **D-397**「exit_code 纳入支配树降级」之后，`decide_exit_code` 对任何非 `Accepted`
/// 的支配树一律退 `PartialSuccess`——三档策略都退 17，但**不可达数不再相同**：
/// 引用强度接线（41 号现场 g1）后 `strong_only` 是 48，`strong_soft` / `all_refs`
/// 把软引用算进可达堆因而回到 45。旧的「三档实测都是 45」是三档压根没区别时的
/// 观察，那条旋钮当时是空的。旧断言写死「合法输入退出码 0」是 D-397 之前
/// 的口径；0 只在支配树 `Accepted` 时才出现。改这里的期望值前，先确认用例读到的
/// `data["dominator"]["verdict"]` 仍是 `Degraded`（否则是 fixture 变了，另当别论）。
const EXIT_PARTIAL_SUCCESS: i32 = 17;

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
}

impl Run {
    fn envelope(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout 必须是单一 JSON 文档: {error}\n{}", self.stdout))
    }

    fn data(&self) -> Value {
        self.envelope()["data"].clone()
    }
}

fn jpa() -> Command {
    Command::cargo_bin("jpa").expect("jpa 二进制可构建")
}

/// 一次调用的独立数据目录。
///
/// 不带 `--data-dir` 时 `jpa` 落回 `default_home().join(".jpa")`——机器上**真实的用户库**。
/// 本文件曾是 `app-cli/tests/` 里唯一不隔离的测试件（其余各件都带 `--data-dir`）：并发跑时
/// 多个 `jpa` 进程争同一个 `tasks.sqlite3`，Windows 的强制文件锁让迁移第一步就
/// `user_version 写入失败: database is locked`（退出码 15 STORAGE_FAILURE），而 Linux 的
/// POSIX 建议锁不会报——同一处隔离缺失在两个平台上的可见度不同（R-84「可编译≠可运行」）。
/// 顺带不再把临时件写进开发者 HOME。目录在本函数返回时删除：断言只读 stdout，
/// 子进程此时已退出，库连接也随之关闭。
fn isolated_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("临时数据目录可建")
}

fn run_memory_json(args: &[&str]) -> Run {
    let dir = isolated_dir();
    let assert = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("memory")
        .arg("analyze")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .args(args)
        .current_dir(repo_root())
        .assert()
        .success_or_display();
    let code = assert.get_output().status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    Run { code, stdout }
}

fn run_gc_json(args: &[&str]) -> Run {
    let dir = isolated_dir();
    let assert = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("gc")
        .arg("metrics")
        .arg("--file")
        .arg(fixture(GC_LOG))
        .args(args)
        .current_dir(repo_root())
        .assert()
        .success_or_display();
    let code = assert.get_output().status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    Run { code, stdout }
}

trait AssertExt {
    fn success_or_display(self) -> assert_cmd::assert::Assert;
}

impl AssertExt for assert_cmd::assert::Assert {
    fn success_or_display(self) -> assert_cmd::assert::Assert {
        self
    }
}

// ---------------------------------------------------------------------------
// jpa memory analyze
// ---------------------------------------------------------------------------

#[test]
fn memory_analyze_parses_the_synthetic_dump_and_carries_the_summary() {
    let run = run_memory_json(&["--top", "5"]);
    // 退出码不是 0：合成件 45/169 不可达 → 支配树 Degraded → D-397 退 PARTIAL_SUCCESS。
    // 这条与下面的 dominator.verdict 互锁——verdict 若变 Accepted，本断言会先红，提示 fixture 变了。
    assert_eq!(
        run.code, EXIT_PARTIAL_SUCCESS,
        "支配树降级应退 PARTIAL_SUCCESS(17)，实得 {}: {}",
        run.code, run.stdout
    );
    let data = run.data();
    // golden synthetic-h0-id8.expected.yaml：instances=106 / obj_arrays=18 /
    // primitive_arrays=15 / class_dumps=29 / root 记录=27 / 根对象=24。
    // 这些数字来自构造（gen-synthetic-hprof.py），不是印象值。
    assert_eq!(data["parse"]["instance_dumps"], 106);
    assert_eq!(data["parse"]["object_arrays"], 18);
    assert_eq!(data["parse"]["primitive_arrays"], 15);
    assert_eq!(data["parse"]["class_dumps"], 29);
    assert_eq!(data["parse"]["gc_roots"], 27);
    // 图阶段：168 个真实对象 + 1 个支配树虚拟根 = 169。
    assert_eq!(data["graph"]["node_count"], 169);
    assert_eq!(data["graph"]["root_count"], 24);
    assert_eq!(data["graph"]["policy"], "StrongOnly");
    assert_eq!(data["graph"]["verdict"], "Accepted");
    // 支配树：golden 记的 124/44 是 census 臂「弱软虚一律当强」口径（裁定 §5 的那一臂），
    // 不是产品口径。g1 接线后 `java/lang/ref/{Soft,Weak,Phantom}Reference.referent`
    // 在 `StrongOnly` 下不再计入可达集，合成件里 3 个 `ref-target-*` 恰好只有这三条
    // 入边（gen-synthetic-hprof.py 的 `ref-target-{0,1,2}` 各被 weak/soft/phantom 指一次），
    // 于是必然整体掉进不可达档：124−3 / 45+3。
    assert_eq!(data["dominator"]["reachable_nodes"], 121);
    assert_eq!(data["dominator"]["unreachable_nodes"], 48);
    // 与上一行互锁：少掉的 3 个可达点只能来自这 9 条降级边。缺了这组断言，
    // 「121」就可能被下一个人当成随手调绿的数字。
    let strength = &data["strength_counts"];
    assert_eq!(
        (
            strength["SOFT"].as_u64(),
            strength["WEAK"].as_u64(),
            strength["PHANTOM"].as_u64(),
            strength["UNKNOWN"].as_u64(),
        ),
        (Some(3), Some(3), Some(3), Some(0)),
        "三档弱语义各 3 条、判不了的必须为 0: {strength}"
    );
    // 与上面的退出码互锁：正是这个 Degraded 让 decide_exit_code 退 PARTIAL_SUCCESS(17)。
    assert!(
        data["dominator"]["verdict"]
            .as_str()
            .is_some_and(|v| v.starts_with("Degraded")),
        "支配树必须判 Degraded（退出码 17 的前提）: {}",
        data["dominator"]["verdict"]
    );
    // Top-N：--top 生效（不超过 N），但真实行数由 dump 里的 class 分组数决定
    //（合成件只有 2 个可分组 class：索引 0 与未映射类）。
    let top = data["top_classes"]
        .as_array()
        .map(Vec::len)
        .expect("top_classes 数组存在");
    assert!((1..=5).contains(&top), "--top 5 必须生效（实际 {top}）");
    // L2（痛点 10）：ClassLoader 行的类名必须由应用层对照表注入，
    // 不再整列问号；解析不出的行才允许缺省字段。
    let loaders = data["classloader_retained"]
        .as_array()
        .expect("classloader_retained 数组存在");
    assert!(!loaders.is_empty(), "合成件自带 java/lang/ClassLoader 实例");
    assert!(
        loaders
            .iter()
            .all(|row| row["loader_class"].as_str() == Some("java/lang/ClassLoader")),
        "每一行都要解出 loader 类名: {loaders:?}"
    );
    // dataset_id 在文件入口（D-87）下必须是 null，而不是编一个假 ID。
    assert!(data["dataset_id"].is_null());
}

#[test]
fn leak_candidates_carry_reason_and_disproof_and_never_say_leak() {
    let run = run_memory_json(&[]);
    let data = run.data();
    let candidates = data["leak_candidates"].as_array().expect("候选数组存在");
    // 文案红线：任何字段都不允许出现结论级禁词（Stage 5.3）。
    for c in candidates {
        for key in ["heuristic", "confidence", "reason", "disproof"] {
            let text = c[key].as_str().unwrap_or_default().to_ascii_lowercase();
            for forbidden in [
                "内存泄漏",
                "确认为泄漏",
                "is a leak",
                "memory leak",
                "确认泄漏",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "候选 {key} 越过红线（出现 {forbidden}）: {text}"
                );
            }
        }
        // 候选双件套：依据 + 反证逐条必备（允许空，但字段必须在）。
        assert!(c["reason"].is_string(), "reason 字段必须在: {c}");
        assert!(c["disproof"].is_string(), "disproof 字段必须在: {c}");
    }
    // 引用强度分布必须披露（JPA-02-004 §7.3 的强度词表 + §8.5「不能把所有引用边
    // 一律视为强引用」）。
    assert!(
        data["strength_counts"].is_object(),
        "strength_counts 必须进 JSON"
    );
}

#[test]
fn the_policy_knob_is_wired_through_and_rejects_unknown_labels() {
    // 合法标签：strong_soft 接通后 policy 字段必须反映出来。
    let run = run_memory_json(&["--policy", "strong_soft"]);
    let soft = run.data();
    // 退出码仍是 PARTIAL_SUCCESS：合成件内置的 44 个垃圾仍在，三档都降级。
    assert_eq!(
        run.code, EXIT_PARTIAL_SUCCESS,
        "strong_soft 下支配树仍降级 → PARTIAL_SUCCESS(17)"
    );
    assert_eq!(soft["graph"]["policy"], "StrongSoft");
    // **g1 的正面证据**：这条旋钮从前是空的——接线前三档给的是同一组 124/45。
    // 现在软引用入图就把那 3 个 `ref-target-*` 捞回可达堆：比 `StrongOnly` 多 3 个
    // 可达点、多 3×24 B retained。旋钮能改数字，才说明它真的是旋钮。
    assert_eq!(soft["dominator"]["reachable_nodes"], 124, "{soft}");
    assert_eq!(soft["dominator"]["unreachable_nodes"], 45, "{soft}");
    assert_eq!(
        soft["dominator"]["super_root_retained"], 4532,
        "软引用档的可达堆要比 StrongOnly 档多出那 3 个目标对象的浅堆"
    );
    // 连字符写法同收（CLI 层归一化，不逼用户背下划线）。
    let run = run_memory_json(&["--policy", "all-refs"]);
    assert_eq!(run.data()["graph"]["policy"], "AllReferences");
    // 未知标签：退 2 + 列出合法集（JPA-06-002 §23 参数错误必须可行动）。
    let dir = isolated_dir();
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("memory")
        .arg("analyze")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .arg("--policy")
        .arg("custom")
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(out.status.code(), Some(2), "custom 不是内建策略");
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("错误信封是 JSON");
    let message = envelope["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("strong_only"),
        "错误必须列出合法集: {message}"
    );
    assert!(
        message.contains("all_refs"),
        "错误必须列出合法集: {message}"
    );
}

#[test]
fn memory_report_markdown_has_disclaimer_before_numbers() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("memory")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    // report 出口同样透传分析层的 PARTIAL_SUCCESS（支配树 Degraded），不是 0。
    assert_eq!(
        out.status.code(),
        Some(EXIT_PARTIAL_SUCCESS),
        "报告出口应透传 PARTIAL_SUCCESS(17)"
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let disclaimer = text.find("## 免责声明").expect("免责声明段存在");
    let summary = text.find("## 摘要").expect("摘要段存在");
    assert!(disclaimer < summary, "免责声明必须在数字之前");
    assert!(text.contains("堆快照的静态视图"));
    assert!(text.contains("LeakCandidate"));
    // Markdown 也必须守住红线。
    assert!(!text.contains("已确认内存泄漏"));
}

/// **M4**：合成件里没有任何规则表内的类，所以观察集为空——空集不得进契约。
///
/// 本用例同时钉住两件事：`leak_candidates` 仍必须存在（新字段不得顶掉旧字段），
/// 以及信封版本因 `top_classes_by_shallow` 升到 v7（与 `report/src/memory.rs` 的声明同源）。
/// 两个断言分别走两个出口，因为这两条命令的 JSON 形状**本来就不同**（实测，非设计偏好）：
/// `memory analyze --json` 的 `data` 是裸 `MemoryAnalysisReport`，没有 `kind`/`schema_version`；
/// `report memory --json` 直接输出 Envelope，版本标签在**顶层**、没有 `data` 包裹。
/// 把版本断言挂在 analyze 上只会得到 `Null`——那不是缺陷，是断言放错了出口。
#[test]
fn the_singleton_section_is_absent_from_json_when_no_rule_breaches() {
    let run = run_memory_json(&[]);
    let data = run.data();
    assert!(
        data["leak_candidates"].is_array(),
        "候选数组必须照旧在: {:?}",
        data.get("leak_candidates")
    );
    assert!(
        data.get("singleton_observations").is_none(),
        "空观察集不得被序列化成 `[]` 占位: {:?}",
        data.get("singleton_observations")
    );

    // 信封版本号只能在 report 出口验（Envelope 是那一层的顶层字段）。
    let dir = isolated_dir();
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("memory")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("报告信封是 JSON");
    assert_eq!(envelope["kind"], "jpa-memory-report");
    assert_eq!(
        envelope["schema_version"], 7,
        "v7 新增 `top_classes_by_shallow`（浅堆口径第二榜），字段集合扩了一轮号必须升，实得 {}",
        envelope["schema_version"]
    );
    // 升号的来源就地互锁：断不了字段，下一个人只能猜到是不是该回滚版本号。
    assert!(
        envelope["top_classes_by_shallow"].is_array(),
        "浅堆榜没进契约，那 v7 升的是什么: {:?}",
        envelope.get("top_classes_by_shallow")
    );
    // `strength_counts` 在 v6 就已在契约里，g1 之前始终是全 Strong 的空壳；
    // 这里只验它仍在，具体数字住在 `memory_analyze_…` 那条用例里。
    assert!(
        envelope["strength_counts"].is_object(),
        "引用强度分布必须逐出口披露（JPA-02-004 §7.3）"
    );
    // report 出口同样遵守「空集不入契约」：未开旋钮时两个新字段都不出现。
    assert!(
        envelope.get("singleton_observations").is_none(),
        "report 出口也不得给空观察集占位: {:?}",
        envelope.get("singleton_observations")
    );
    assert!(
        envelope.get("singleton_rules_extra").is_none(),
        "没给规则却回显了一个空数组: {:?}",
        envelope.get("singleton_rules_extra")
    );
}

/// **M4** 的出口隔离：单例观察段与泄漏候选段各说各话，而且人读侧必须把
/// 「本项只对照那张表」说出来——否则「未列出」会被读成「实例数正常」。
#[test]
fn the_markdown_pins_the_singleton_section_apart_from_the_leak_candidates() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("memory")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    let text = String::from_utf8_lossy(&out.stdout);
    let section = text
        .find("## 单例类实例数观察")
        .expect("咨询段必须在人读出口里");
    let leak = text.find("## 泄漏候选").expect("候选段存在");
    assert!(section < leak, "咨询段排在候选段之前");
    let body = &text[section..leak];
    // 合成件里有 `java.lang.String`（万级实例），它属 NOT_SINGLETON_CLASSES：
    // 不得被当作「单例超线」列出，也不得拿它编一个上限。
    assert!(
        !body.contains("java.lang.String"),
        "表外类不得出现在咨询段: {body}"
    );
    assert!(
        body.contains("未列出不等于实例数正常"),
        "空集必须自披露口径: {body}"
    );
    for forbidden in ["内存泄漏", "确认泄漏", "缺陷", "错误", "必然是"] {
        assert!(
            !body.contains(forbidden),
            "咨询段出现判定词 {forbidden}: {body}"
        );
    }
}

// ---------------------------------------------------------------------------
// M4 跨项目旋钮：--extra-singleton-rule / analysis.singleton_rules
// ---------------------------------------------------------------------------

/// 旋钮必须一路通到四个出口：JSON 观察行、观察行的 `source`、报告回显、caveats。
///
/// 为何用 `java.lang.Class`：合成件里没有任何内置表内的类（那是上一轮用例的前提），
/// 而能稳定超线的靶子要取实数——该件 `java.lang.Class` 刚好 29 个实例（见
/// `top_classes`），上限写 4 必超。内置表把 `java.lang.String` 列入
/// `NOT_SINGLETON_CLASSES` 约束的是**我们的表**，不是调用方的选择——他指名要盯
/// 哪个类、给多少上限，本旋钮不管。
#[test]
fn extra_singleton_rules_reach_the_json_and_the_caveats() {
    let run = run_memory_json(&["--extra-singleton-rule", "java.lang.Class=4"]);
    let data = run.data();
    let rows = data["singleton_observations"]
        .as_array()
        .unwrap_or_else(|| {
            panic!(
                "补充规则必须产出观察行: {:?}",
                data.get("singleton_observations")
            )
        });
    assert_eq!(rows.len(), 1, "只给一条规则就多一行: {rows:?}");
    assert_eq!(rows[0]["class_name"], "java.lang.Class");
    assert_eq!(rows[0]["expected_max"], 4);
    assert_eq!(
        rows[0]["source"], "USER",
        "来源列必须把调用方规则与内置区分开: {}",
        rows[0]
    );
    assert!(
        rows[0].get("overridden_builtin_max").is_none(),
        "未覆盖内置却给了基线占位: {}",
        rows[0]
    );
    assert_eq!(
        data["singleton_rules_extra"],
        serde_json::json!(["java.lang.Class=4"])
    );
    // 用户项的依据文本由模块固定，不接受调用方注入（措辞纪律的编译期那一半）。
    assert!(rows[0]["rationale"]
        .as_str()
        .is_some_and(|text| text.contains("调用方补充")));
    let caveats = data["caveats"].as_array().expect("caveats 数组存在");
    let joined = caveats
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        joined.contains("+ 调用方补充 1 条"),
        "覆盖面披露没跟着旋钮走: {joined}"
    );
    assert!(
        joined.contains("内置 5 条"),
        "内置表条数必须写出来，否则读者不知道对照了多少: {joined}"
    );
}

/// 非法规则退 2 且不出报告：静默丢弃比报错更糟（用户会以为规则已生效）。
#[test]
fn an_invalid_rule_fails_before_any_report_is_emitted() {
    for bad in [
        "java.lang.String",       // 缺 `=`
        "java.lang.String=0",     // 0 是「不设上限」哨兵
        "[Ljava.lang.String;=8",  // 数组档
        "!com.acme.NotBuiltin=4", // `!` 指向内置表外
    ] {
        let run = run_memory_json(&["--extra-singleton-rule", bad]);
        assert_eq!(
            run.code, 2,
            "非法规则 `{bad}` 必须按用法错误退 2，实得 {}: {}",
            run.code, run.stdout
        );
        let envelope = run.envelope();
        assert!(
            envelope["data"].is_null(),
            "报错时不得同时交出一份报告: {envelope}"
        );
        let message = envelope["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("--extra-singleton-rule"),
            "错误必须点名是哪个入口写错了: {message}"
        );
    }
}

/// 两条容易被当成同一件事的失败：同名未加 `!`（被内置盖住）与根本不存在（死规则）。
/// 不点名的话，它们与「本轮没命中」同形——而换项目时用户只看得到“没生效”。
#[test]
fn an_ignored_conflict_and_a_dead_rule_are_both_disclosed() {
    let run = run_memory_json(&[
        "--extra-singleton-rule",
        "com.zaxxer.hikari.HikariDataSource=2",
        "--extra-singleton-rule",
        "com.acme.NotLoaded=2",
    ]);
    let data = run.data();
    assert!(
        data.get("singleton_observations").is_none(),
        "两条规则都不该产出观察: {:?}",
        data.get("singleton_observations")
    );
    let caveats = data["caveats"].as_array().expect("caveats 数组存在");
    let joined = caveats
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        joined.contains("被忽略的补充规则")
            && joined.contains("com.zaxxer.hikari.HikariDataSource=2"),
        "同名冲突未点名: {joined}"
    );
    assert!(
        joined.contains("本轮未命中的补充规则") && joined.contains("com.acme.NotLoaded=2"),
        "死规则未点名: {joined}"
    );
    // 回显的是“送进扫描的那组规则”（含被丢弃的一条），具体谁生效由上面两条 caveat 说。
    assert_eq!(
        data["singleton_rules_extra"].as_array().map(Vec::len),
        Some(2)
    );
}

/// 旋钮不得反过来影响判定：两段平行。除口径披露外，报告一字不动。
#[test]
fn the_section_shape_is_unchanged_when_no_rule_is_supplied() {
    let plain = run_memory_json(&[]);
    let plain_data = plain.data();
    assert!(
        plain_data.get("singleton_rules_extra").is_none(),
        "未开旋钮时回显字段不得入契约"
    );
    // 一条永不命中的规则：除了口径披露（caveats 与规则回显），其余字段逐项相等。
    let dead = run_memory_json(&["--extra-singleton-rule", "com.acme.NotLoaded=2"]);
    let mut a = plain_data.as_object().expect("data 是对象").clone();
    let mut b = dead.data().as_object().expect("data 是对象").clone();
    // 这两个键本来就是旋钮的回显，不一样才对；剩下的才是“结论”。
    for key in ["caveats", "singleton_rules_extra"] {
        a.remove(key);
        b.remove(key);
    }
    assert_eq!(a, b, "除口径披露外，报告字段必须逐项相等");
    assert_eq!(
        plain_data["leak_candidates"],
        dead.data()["leak_candidates"],
        "咨询段与候选段不得互相注入"
    );
}

/// L3：换项目 = 换配置文件，不重编译。`jpa config set` 落盘的那条规则必须被
/// 下一个进程的内存分析读到（五层配置里“项目/用户文件层 → 分析旋钮”这一环）。
#[test]
fn a_config_file_rule_reaches_the_analysis_without_a_flag() {
    let dir = isolated_dir();
    let set = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("config")
        .arg("set")
        .arg("analysis.singleton_rules")
        .arg("java.lang.Class=4")
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(
        set.status.code(),
        Some(0),
        "写入合法规则应成功: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("memory")
        .arg("analyze")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("信封是 JSON");
    let data = &envelope["data"];
    assert_eq!(
        data["singleton_rules_extra"],
        serde_json::json!(["java.lang.Class=4"]),
        "配置层的规则没被读到: {:?}",
        data.get("singleton_rules_extra")
    );
    assert_eq!(data["singleton_observations"][0]["source"], "USER");
}

#[test]
fn memory_json_conflict_with_markdown_format_is_a_usage_error() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("memory")
        .arg("--file")
        .arg(fixture(HPROF_ID8))
        .arg("--format")
        .arg("markdown")
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(
        out.status.code(),
        Some(2),
        "--json 与 --format markdown 冲突是用法错误"
    );
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("错误信封是 JSON");
    assert!(envelope["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("--format json"),);
}

// ---------------------------------------------------------------------------
// jpa gc metrics
// ---------------------------------------------------------------------------

#[test]
fn gc_metrics_splits_arms_by_family_and_discloses_unknown() {
    let run = run_gc_json(&[]);
    let data = run.data();
    // 合成 GC Log 的 collector 字段可归族（G1）+ 有识别不了的记录。
    let arms = data["arms"].as_array().expect("arms 数组存在");
    assert!(!arms.is_empty(), "合成日志必须出至少一个臂");
    let families: Vec<&str> = arms.iter().filter_map(|a| a["family"].as_str()).collect();
    assert!(
        families.contains(&"G1"),
        "合成日志的 G1 臂必须出现: {families:?}"
    );
    assert!(
        families.contains(&"Unknown"),
        "识别不了的记录必须落 Unknown 臂，绝不默认 Serial: {families:?}"
    );
    // 每个臂至少有 event_count；G1 臂的 cause 分布必须是字符串标签。
    for arm in arms {
        assert!(arm["event_count"].as_u64().unwrap_or(0) > 0);
        if let Some(causes) = arm["cause_counts"].as_array() {
            for pair in causes {
                assert!(pair[0].is_string(), "cause 标签必须是字符串: {pair}");
            }
        }
    }
    // DISCLAIMER 原文必须进 caveats（Stage 6.2 硬纪律）。
    let caveats = data["caveats"].as_array().expect("caveats 数组存在");
    assert!(
        caveats.iter().any(|c| {
            c.as_str()
                .is_some_and(|text| text.contains("不构成因果判定"))
        }),
        "DISCLAIMER 原文必须进 caveats"
    );
    // 窗口未声明是 Partial，不是 Success。
    assert_eq!(data["exit_code"], "PARTIAL_SUCCESS");
}

#[test]
fn gc_metrics_empty_window_is_data_incomplete_not_zero() {
    // 窗口设成远古时段：全部事件落在窗外，仍必须给结构化答复。
    let run = run_gc_json(&["--window-start", "1000", "--window-end", "2000"]);
    assert_eq!(run.code, 12, "空集是 DataIncomplete，不是解析失败");
    let data = run.data();
    assert_eq!(data["analyzed_events"], 0);
    assert_eq!(data["exit_code"], "DATA_INCOMPLETE");
    let caveats = data["caveats"].as_array().expect("caveats 数组存在");
    assert!(
        caveats
            .iter()
            .any(|c| c.as_str().is_some_and(|t| t.contains("事件样本 = 0"))),
        "空集必须在 caveats 里说明"
    );
}

#[test]
fn gc_report_markdown_never_merges_families() {
    let dir = isolated_dir();
    let out = jpa()
        .arg("--data-dir")
        .arg(dir.path())
        .arg("report")
        .arg("gc")
        .arg("--file")
        .arg(fixture(GC_LOG))
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    assert_eq!(out.status.code(), Some(17), "窗口未声明 = Partial");
    let text = String::from_utf8_lossy(&out.stdout);
    // 分臂表格：每行一个 family，不合并（JPA-08-002）。
    assert!(text.contains("| G1 |"), "G1 臂必须独立成行");
    assert!(text.contains("| Unknown |"), "Unknown 臂必须独立成行");
    // 免责声明 + 统计窗口段齐备。
    assert!(text.contains("## 免责声明"));
    assert!(text.contains("## 统计窗口"));
    assert!(text.contains("window_start_ms = N/A"));
}

// ---------------------------------------------------------------------------
// L5（痛点 17）：后缀与内容不符时的提醒
// ---------------------------------------------------------------------------

/// 把合成 HPROF 复制到指定文件名下（现场那个 `xxx.hpro` 少一个 f）。
fn misnamed_dump(dir: &Path, file_name: &str) -> PathBuf {
    let target = dir.join(file_name);
    std::fs::copy(fixture(HPROF_ID8), &target).expect("夹具可复制");
    target
}

/// 跑一次 `memory analyze --json`，原样交回两个流与退出码。
fn run_analyze(file: &Path) -> (i32, String, String) {
    let workspace = isolated_dir();
    let out = jpa()
        .arg("--json")
        .arg("--data-dir")
        .arg(workspace.path())
        .arg("memory")
        .arg("analyze")
        .arg("--file")
        .arg(file)
        .current_dir(repo_root())
        .output()
        .expect("进程可启动");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// 提醒只能出现在 stderr，且不得改变任何结果口径。
///
/// 三条红线分别对应计划列的三个回归面：stdout 仍是单一 JSON 文档
/// （`parity.rs` 口径）、退出码仍是 `EXIT_PARTIAL_SUCCESS`（提醒不是失败）、
/// `data` 段照常产出（提醒不是拦截）。同时补上反向提醒：扩展名是 `.hprof`
/// 而内容不是（垃圾命名也会诚实地说「以内容为准」）。
#[test]
fn a_wrong_extension_is_flagged_on_stderr_without_touching_the_result() {
    let dir = isolated_dir();
    let misnamed = misnamed_dump(dir.path(), "app_2026-12-04113140.hpro");
    let (code, stdout, stderr) = run_analyze(&misnamed);

    let envelope: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|error| panic!("带提醒的调用仍须交回单一 JSON 文档: {error}\n{stdout}"));
    assert!(
        envelope["data"].is_object(),
        "提醒不得吃掉结果体:\n{stdout}"
    );
    assert_eq!(
        code, EXIT_PARTIAL_SUCCESS,
        "后缀提醒不得改变退出码（实际退 {code}）"
    );
    assert!(
        stderr.contains("扩展名不是 `.hprof`"),
        "stderr 缺后缀提醒:\n{stderr}"
    );
    assert!(
        stderr.contains("app_2026-12-04113140.hprof"),
        "提醒要给出可直接执行的重命名目标:\n{stderr}"
    );
    assert!(!stdout.contains("扩展名"), "提醒泄露进了 stdout:\n{stdout}");

    // 命名正确时不应唠叨：提醒是「不符」的函数，不是启动横幅。
    let named = misnamed_dump(dir.path(), "app_2026-12-04113140.hprof");
    let (named_code, named_stdout, named_stderr) = run_analyze(&named);
    assert_eq!(named_code, code, "改名前后退出码必须相同");
    assert!(
        !named_stderr.contains("扩展名"),
        "命名正确时不应出现提醒:\n{named_stderr}"
    );
    let named_envelope: Value =
        serde_json::from_str(&named_stdout).expect("命名正确时 stdout 仍是单一 JSON");
    assert_eq!(
        named_envelope["data"].as_object().map(|v| v.len()),
        envelope["data"].as_object().map(|v| v.len()),
        "改名不应让结果体多出一个或少一个字段"
    );
}
