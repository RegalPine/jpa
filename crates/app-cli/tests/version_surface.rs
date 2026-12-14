//! 版本面一致性（WP-P9-012 / 入口文档 **C5**）。
//!
//! # 这里钉的是什么
//!
//! C5 的原文承诺是「九版本对象以 `ProductVersionInfo` 落 contracts，其中
//! `database_schema_version` **由迁移代码权威输出，不手填**」。「不手填」是可被悄悄违背
//! 的那一半：把一个 `3` 抄进 `service.rs` 也能让 `jpa version` 打印出正确的数字，而
//! schema 升到 4 时没人回头改它——于是产品对外报出一个**从未存在过的兼容界**。这类
//! 「声明与实现分叉」与 `crates/collector-core/src/bridge.rs` 里 `MIN_BRIDGE_JDK_MAJOR`
//! 那条注释是同一个风险面，所以本文件把三件事一起钉住：
//!
//! 1. **九类一类不缺、顺序即 §4.3 的列举顺序**（DoD「`jpa version` 输出九版本对象」）；
//! 2. **报出的数字等于权威常量本身**，且权威常量在源码里是**唯一出处**（不是手抄）；
//! 3. **未能由本进程证明的类必须可读地缺席**（`UNSET`），而不是被填成一个看着对的数。
//!
//! # 为什么是黑盒跑真二进制
//!
//! `app-cli` 只有 `src/main.rs`（bin crate，无 lib 面），`VersionSurface` 是私有类型，
//! 测试拿不到。而这里要证的恰好是「用户能看见的那份输出」，所以走 `assert_cmd` 起真
//! 二进制：`jpa --ephemeral --json version` 与人读面 `jpa --ephemeral version`。
//! `--ephemeral` 是必须的——`version` 命令不该建库，若它哪天开始需要数据目录，那本身
//! 就是回归（内存模式落盘是 JPA-07-007 §18.3 的红线）。
//!
//! # 用例表
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_nine_version_labels_are_present_in_spec_order` | §4.3 九类齐备且同序（C5 DoD） |
//! | `the_reported_database_schema_version_is_the_migration_constant` | DB schema 数 = `SUPPORTED_SCHEMA_VERSION`，源码侧无手抄 |
//! | `the_declared_tool_floor_matches_the_runtime_gate` | 对外声明的 JDK 界 = `MIN_BRIDGE_JDK_MAJOR` |
//! | `unproven_version_classes_read_as_unset` | 本进程证明不了的类不许编数字 |
//! | `the_human_surface_prints_one_line_per_class` | 人读面行序与第五类不得叠字 |
//! | `the_build_id_is_the_non_temporal_triple` | §4.4 末句：时间戳不进制品键 |
//! | `the_doctor_surface_discloses_the_exit_code_table` | L6：退出码口径当次可见，且只列常用档 |
//! | `the_verbose_doctor_lists_every_exit_code_from_the_kernel` | 全量档 = `ExitCode::ALL`，逐条相等 |

use assert_cmd::Command;
use jpa_contracts::version::{build_id_of, NINE_VERSION_LABELS};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct Envelope {
    ok: bool,
    data: Option<Value>,
    #[allow(dead_code)]
    error: Option<Value>,
}

/// 起真二进制跑 `jpa version`，返回 `--json` 信封里的 `data`。
fn run_json(extra_args: &[&str]) -> Value {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    cmd.arg("--json").arg("--ephemeral").arg("--quiet");
    cmd.args(extra_args).arg("version");
    let assertion = cmd.assert().success();
    let stdout = assertion.get_output().stdout.clone();
    let envelope: Envelope = serde_json::from_slice(&stdout).unwrap_or_else(|err| {
        panic!(
            "version 的 stdout 必须是单一 JSON 文档: {err}\n{}",
            String::from_utf8_lossy(&stdout)
        )
    });
    assert!(envelope.ok, "version 必须成功退出");
    envelope.data.expect("ok=true 时 data 必须在场")
}

/// 人读面（不带 `--json`）的原始输出。
fn run_text() -> String {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    let assertion = cmd
        .arg("--ephemeral")
        .arg("--quiet")
        .arg("version")
        .assert()
        .success();
    String::from_utf8(assertion.get_output().stdout.clone()).expect("版本面必须是 UTF-8")
}

/// §4.3 的九类必须一类不缺，且 `nine_versions` 数组的顺序就是规范的列举顺序。
///
/// 顺序不是审美问题：`jpa version` 的人读面按这个顺序排，POC-16 的三入口一致性用例
/// 也按位置取字段；插入一类而不同时改规范引用，会让「第几类」这种说法失效。
#[test]
fn the_nine_version_labels_are_present_in_spec_order() {
    let data = run_json(&[]);
    let nine = data
        .get("nine_versions")
        .and_then(Value::as_array)
        .expect("JSON 面必须带 nine_versions 有序数组");
    assert_eq!(
        nine.len(),
        NINE_VERSION_LABELS.len(),
        "§4.3 要求九类，实测 {} 类",
        nine.len()
    );
    for (index, label) in NINE_VERSION_LABELS.iter().enumerate() {
        let entry = &nine[index];
        assert_eq!(
            entry.get("label").and_then(Value::as_str),
            Some(*label),
            "第 {} 类标签错位",
            index + 1
        );
        let value = entry
            .get("value")
            .and_then(Value::as_str)
            .expect("每类都必须有取值字段");
        assert!(!value.is_empty(), "{label} 的空串会让对齐塌陷");
    }
    // 对象字段面与数组面必须说同一件事：flatten 后的 §4.4 字段与 nine_versions
    // 若各报一个数，机器读方与人都拿到了不同的版本。
    assert_eq!(
        data.get("product_version").and_then(Value::as_str),
        nine[0].get("value").and_then(Value::as_str),
        "product 的两种形态必须同值"
    );
    // 旧键 `version`（JPA-07-006 §20.1 面，`tests/parity.rs` 按此名取）必须与新键同值：
    // 九类是**加**上去的，不是把已有面改名后删掉原出口。
    assert_eq!(
        data.get("version").and_then(Value::as_str),
        data.get("product_version").and_then(Value::as_str),
        "version 别名与 product_version 分叉会让老读方拿到另一个数"
    );
}

/// **C5「不手填」的可验证形式**：报出的 DB schema 版本等于迁移代码的权威常量，
/// 而且这个常量在源码里是**唯一出处**——把数字抄进 `service.rs` 会当场判红。
#[test]
fn the_reported_database_schema_version_is_the_migration_constant() {
    let authoritative = u32::try_from(jpa_storage::SUPPORTED_SCHEMA_VERSION)
        .expect("SUPPORTED_SCHEMA_VERSION 必须落在 u32 内");
    let data = run_json(&[]);
    assert_eq!(
        data.get("database_schema_version").and_then(Value::as_u64),
        Some(authoritative as u64),
        "jpa version 报的 schema 与迁移常量分叉"
    );
    assert_eq!(
        authoritative, 3,
        "C5 冻结的是 database_schema_version = 3（O8 的六张新表把 v2 推到 v3）"
    );

    // 源码侧：`product_version()` 必须把迁移常量当参数交出，不许出现手抄的字面量。
    let source = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../application/src/service.rs"
    ))
    .expect("application/src/service.rs 必须可读");
    let at = source
        .find("pub fn product_version")
        .expect("application 必须暴露 product_version()");
    let body = &source[at..at + source[at..].find("\n    }").unwrap_or(source.len() - at)];
    assert!(
        body.contains("SUPPORTED_SCHEMA_VERSION"),
        "database_schema_version 必须由 jpa_storage::SUPPORTED_SCHEMA_VERSION 供给"
    );
    assert!(
        !body.contains("base(3)") && !body.contains("database_schema_version: 3"),
        "product_version() 里出现了手抄的 schema 字面量，C5 的「不手填」被绕过"
    );
}

/// 对外的**第三方工具兼容声明**必须等于运行期真拦的那条界。
///
/// 这是 `bridge.rs` 那条注释承诺的落地：07-007 §2.1 把「版本声明」交给发布配置，
/// `MIN_BRIDGE_JDK_MAJOR` 是代码里的运行期下限。两者分叉的后果是——文档说支持 JDK 8、
/// 代码却拦到 JDK 11（或反过来），而 `jpa version` 是用户判断「我这台机器行不行」的唯一
/// 机器可读出口，它必须报**代码真拦的那条**。
#[test]
fn the_declared_tool_floor_matches_the_runtime_gate() {
    let data = run_json(&[]);
    let declared = data
        .get("external_tool_compat")
        .and_then(Value::as_str)
        .expect("external_tool_compat 必须由 application 填出，不许是 null");
    assert_eq!(
        declared,
        format!("JDK {}+", jpa_collector_core::bridge::MIN_BRIDGE_JDK_MAJOR),
        "对外声明的 JDK 界与 attach 路径的运行期拦截界分叉"
    );
    let nine = data.get("nine_versions").and_then(Value::as_array).unwrap();
    assert_eq!(
        nine[NINE_VERSION_LABELS.len() - 1]
            .get("value")
            .and_then(Value::as_str),
        Some(declared),
        "第九类的数组形态与对象形态必须同值"
    );
}

/// 本进程证明不了的版本类必须打 `UNSET`。
///
/// CLI 进程不是 Desktop，所以 `desktop_version` 在 CLI 出口必须是**可读的缺席**；填一个
/// workspace 版本冒充 Desktop 版本，会让升级排障时把「桌面端没跟上」这个事实藏掉
/// （07-010 §10.4 明确 Desktop / CLI 可独立升级，它们不是同一个数）。
#[test]
fn unproven_version_classes_read_as_unset() {
    let data = run_json(&[]);
    assert_eq!(
        data.get("desktop_version"),
        Some(&Value::Null),
        "CLI 进程不得替 Desktop 报版本"
    );
    let nine = data.get("nine_versions").and_then(Value::as_array).unwrap();
    let desktop = nine.iter().find(|e| e["label"] == "desktop").unwrap();
    assert_eq!(
        desktop["value"].as_str(),
        Some("UNSET"),
        "缺席必须可读，不能从数组里悄悄删掉一类"
    );
    // CLI 自己必须报得出自己（否则 §10.4 的独立升级无从判断）。
    assert_eq!(
        data.get("cli_version").and_then(Value::as_str),
        Some(env!("CARGO_PKG_VERSION")),
        "cli_version 必须来自本 crate 的 CARGO_PKG_VERSION"
    );
    // Skill 类由 10 份 shipped manifest 聚合而来：装载失败时允许 UNSET，但在位时
    // 必须是 domain 之外的另一个轴（不是产品版本 0.5.0/2.0.0 那一族）。
    if let Some(skill) = data.get("skill_version").and_then(Value::as_str) {
        assert_ne!(skill, "UNSET", "十份 manifest 随包交付，Skill 版本必须可证");
        assert!(
            !skill.contains('-'),
            "manifest 聚合值应是纯版本串，多臂并存应是「N 臂并存」形态：{skill}"
        );
    }
    // Native 类只能从制品读回；未随包构建时是 UNSET，在场时必须是 build.rs 的那个形状。
    if let Some(native) = data.get("native_component_version").and_then(Value::as_str) {
        assert!(
            native == "UNSET" || native.starts_with("jpa-agent/"),
            "agent 构建标识应由 agent-jvmti/build.rs 下发：{native}"
        );
    }
}

/// 人读面：每类一行 + 制品四行 + 入口三行；第五类不得出现叠字。
///
/// 叠字是真实发生过的缺陷：`data-schema` 一度印成 `1.1.0.0`——`ProductVersionInfo` 的
/// u32 轴（主版本）被拼在了完整串前面，而当时的守护用例用 `contains` 判存在，对叠字
/// **恒真**（假绿）。这里改成按行取值后与 domain 常量精确相等。
#[test]
fn the_human_surface_prints_one_line_per_class() {
    let text = run_text();
    // 行尾多余的换行是 stdout 写入惯例（`writeln!` 叠上体自带的 `\n`），不计入；
    // 但**中间**的空行是真缺陷（会把表格切成两段），由下面那条计数相等单独钉住。
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        text.trim().lines().count(),
        lines.len(),
        "文本面中间出现了空行：\n{text}"
    );
    let expected = NINE_VERSION_LABELS.len() + 4 + 3;
    assert_eq!(
        lines.len(),
        expected,
        "文本面应是九类 + 制品四行 + name/rustc/modules，实测:\n{text}"
    );
    let value_of = |wanted: &str| -> String {
        lines
            .iter()
            .find(|line| line.starts_with(wanted))
            .map(|line| line[wanted.len()..].trim().to_string())
            .unwrap_or_default()
    };
    for label in NINE_VERSION_LABELS {
        assert!(
            lines.iter().any(|line| line.starts_with(label)),
            "文本面缺 {label} 这一行：\n{text}"
        );
    }
    assert_eq!(
        value_of("data-schema"),
        jpa_domain::SCHEMA_VERSION,
        "第五类必须就是完整串本身，把 u32 主版本拼在前面会印成 1.1.0.0"
    );
    assert_eq!(
        value_of("database-schema"),
        jpa_storage::SUPPORTED_SCHEMA_VERSION.to_string(),
        "文本面与 JSON 面必须报同一个 schema 数"
    );
}

/// §4.4 末句：构建时间用于识别制品，**不应作为可重复构建的唯一标识**。
#[test]
fn the_build_id_is_the_non_temporal_triple() {
    let data = run_json(&[]);
    let product = data["product_version"].as_str().unwrap();
    let target = data["target"].as_str().unwrap();
    let commit = data["git_commit"].as_str().unwrap();
    let build_id = data["build_id"].as_str().unwrap();
    assert_eq!(
        build_id,
        build_id_of(product, target, commit),
        "build_id 必须只由「版本 + triple + 提交」这三个非时间输入构成"
    );
    let timestamp = data["build_timestamp"].as_str().unwrap();
    if timestamp != "unknown" {
        assert!(
            !build_id.contains(timestamp),
            "时间戳进了制品键，同源码重编译会得到不同 build_id：{build_id}"
        );
    }
}

// ---------------------------------------------------------------------------
// 退出码披露面（L6 / 痛点 19）
// ---------------------------------------------------------------------------
//
// 本文件的主题是「对外声明的一致性」。`jpa doctor` 末尾那张退出码速查表与九版本
// 对象是同一类东西：把只写在规范里的口径搬到用户当次就能看见的地方。它们共享
// 同一条风险——**报出一个与权威常量分叉的数字**（九版本是 schema 数，这里是
// `ExitCode::ALL` 的码值 / 标签 / 指引），所以守护也放同一件。

/// 人读面 `jpa doctor` 的原始 stdout（`--ephemeral`，不建库）。
fn run_doctor_text(verbose: bool) -> String {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    cmd.arg("--ephemeral").arg("--quiet").arg("doctor");
    if verbose {
        cmd.arg("--verbose");
    }
    let assertion = cmd.assert();
    String::from_utf8_lossy(&assertion.get_output().stdout).to_string()
}

/// 速查表必须在场，且每一行都是 kernel `ExitCode` 既有字段的照抄——
/// 表里出现一个规范没有的码值解释，比没有表更糟。
#[test]
fn the_doctor_surface_discloses_the_exit_code_table() {
    use jpa_kernel::ExitCode;
    let text = run_doctor_text(false);
    let header = text
        .lines()
        .find(|line| line.starts_with("退出码速查表"))
        .expect("doctor 末尾必须给出退出码速查表：\n{text}");
    assert!(
        header.contains("JPA-06-002"),
        "速查表要指回口径出处：{header}"
    );
    let rows: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("退出码速查表"))
        .skip(1)
        .map(str::trim_start)
        .filter(|line| {
            line.chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_digit() || ch == '-')
        })
        .collect();
    // 缺省档：0 / 2 / 17 + 本次实际码值（去重后 3..=4 行），不是 19 行刷屏。
    assert!(
        (3..=4).contains(&rows.len()),
        "缺省档应只列常用码值，实测 {} 行：\n{text}",
        rows.len()
    );
    for wanted in [
        ExitCode::Success,
        ExitCode::UsageError,
        ExitCode::PartialSuccess,
    ] {
        let row = format!("{} {}", wanted.as_i32(), wanted.label());
        assert!(
            rows.iter().any(|line| line.contains(&row)),
            "缺失常用码值 {row}：\n{text}"
        );
        let guided = rows
            .iter()
            .find(|line| line.contains(&row))
            .is_some_and(|line| line.contains(wanted.guidance()));
        assert!(guided, "码值 {row} 那一行没带上 guidance：\n{text}");
    }
    // 非全量档必须给出「其余码值去哪看」的出路，否则用户以为工具只有这四个码。
    assert!(text.contains("--verbose"), "缺省档要指明全量出口：\n{text}");
}

/// `--verbose` 必须是全量 19 档，且与 `ExitCode::ALL` 逐条相等（不多不少不漂移）。
#[test]
fn the_verbose_doctor_lists_every_exit_code_from_the_kernel() {
    use jpa_kernel::ExitCode;
    let text = run_doctor_text(true);
    let rows: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("退出码速查表"))
        .skip(1)
        .map(str::trim_start)
        .filter(|line| {
            line.chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_digit() || ch == '-')
        })
        .collect();
    assert_eq!(
        rows.len(),
        ExitCode::ALL.len(),
        "全量档行数应等于 ExitCode::ALL 档数"
    );
    let mut codes: Vec<i32> = rows
        .iter()
        .map(|line| {
            line.split_whitespace()
                .next()
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or_else(|| panic!("码值列不是数字: {line}"))
        })
        .collect();
    codes.sort_unstable();
    let mut expected: Vec<i32> = ExitCode::ALL.iter().map(|code| code.as_i32()).collect();
    expected.sort_unstable();
    assert_eq!(codes, expected, "全量档的码值集合与 kernel 不一致");
    assert!(
        !text.contains("其余码值见"),
        "已经全量了还在指路，说明分段条件写反"
    );
}
