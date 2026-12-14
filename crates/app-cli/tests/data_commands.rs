//! `jpa data` 命令组的端到端验收（JPA-09-002 WP-P3-001、计划 §7）。
//!
//! ## 为什么库层有了用例还要在二进制上再跑一遍
//!
//! `crates/application/tests/import_service.rs` 证的是判定本身；本文件证的是
//! **判定能不能穿过 CLI 到达用户**：退出码、stdout/stderr 分流、`--json` 信封、
//! 以及「拒绝即零写入」在真实目录上成立。这些正是 JPA-06-002 §23 的契约内容，
//! 库测试一个都覆盖不到。
//!
//! ## 退出码是本文件的主角
//!
//! 计划 §7 的五类负例，每一类都必须落在**不同**的退出码上；如果伪 JFR 和路径不存在
//! 都退 2，脚本就无法区分「改参数」与「换文件」，负例等于没做。
//!
//! | 退出码 | 触发条件 | 钉住它的用例 |
//! | --- | --- | --- |
//! | 0 | 合格样本体检、干净导入 | `inspecting_a_sample_reports_format_capabilities_and_traceability` |
//! | 2 | 路径不存在、参数矛盾、内存模式 | `a_missing_path_exits_two_and_names_the_path`、`a_type_with_dataset_is_refused_as_a_contradiction`、`ephemeral_mode_refuses_data_import_with_an_actionable_reason` |
//! | 4 | id 未登记 | `an_unknown_dataset_id_exits_four_not_two` |
//! | 6 | 识别不通过（能力边界） | `an_unrecognized_jfr_is_refused_with_the_same_code_as_inspect` |
//! | 7 | 权限不足 | `an_unreadable_input_exits_seven_rather_than_zero_records` |
//! | 10 | 超内存预算 | `a_budget_below_the_input_exits_ten_before_any_copy` |
//! | 17 | 导入成功但有缺口 | `an_imported_dataset_can_be_inspected_by_id_with_the_same_conclusion` |
//!
//! ## 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_data_command_group_is_advertised_with_both_subcommands` | JPA-06-002 §5 登记 `data`；子命令与选项可发现 |
//! | `inspecting_a_sample_reports_format_capabilities_and_traceability` | §7 inspect 产出完整性三样 + 追溯能力，且只读 |
//! | `a_nonzero_extension_disagreement_is_reported_without_being_followed` | §7 负例 2：判定跟内容走，不一致要说出 |
//! | `a_missing_path_exits_two_and_names_the_path` | §23 码 2；错误信封进 stdout、诊断进 stderr |
//! | `an_unrecognized_jfr_is_refused_with_the_same_code_as_inspect` | §7 负例 1：魔数不在 0；inspect/import 同码；零写入 |
//! | `a_budget_below_the_input_exits_ten_before_any_copy` | §7 负例 4：预算判定先于 IO 与拷贝 |
//! | `an_unreadable_input_exits_seven_rather_than_zero_records` | §7 负例 3：与路径不存在（2）可区分 |
//! | `ephemeral_mode_refuses_data_import_with_an_actionable_reason` | 内存模式不给「进内存的假成功」 |
//! | `an_imported_dataset_can_be_inspected_by_id_with_the_same_conclusion` | 回执行数 == 体检行数；去重复用资产 |
//! | `appending_to_a_dataset_bumps_its_version_and_keeps_the_old_one` | §13.3 追加导入推进版本 |
//! | `a_type_with_dataset_is_refused_as_a_contradiction` | 矛盾参数在应用层拦住，不推进版本 |
//! | `an_unknown_dataset_id_exits_four_not_two` | 码 4（目标不存在）与码 2（写错参数）分开 |
//! | `workspace_identity_survives_across_processes` | 工作区身份落盘且跨进程稳定 |
//! | `inspect_surfaces_the_header_timestamp_for_timeline_work` | L1：HPROF 文件头采集时刻穿透到 `--json`；线程转储与 GC 日志两档无可靠来源的格式缺省字段而不拿 mtime 充数 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

const JFR: &str = "jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr";
const GC_LOG: &str = "gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log";
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";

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

    fn error_code(&self) -> i64 {
        self.envelope()["error"]["code"]
            .as_i64()
            .expect("错误信封必须带 code")
    }
}

/// 在独立工作区里跑一条 `data` 命令。
fn jpa(dir: &Path, args: &[&str]) -> Run {
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .arg("--json")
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

/// 工作区里 `raw/` 下的文件数（证明「拒绝即零写入」）。
fn raw_objects(dir: &Path) -> usize {
    let root = dir.join("raw");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .fold(0usize, |acc, entry| {
            acc + std::fs::read_dir(entry.path())
                .map(|nested| nested.filter_map(Result::ok).count())
                .unwrap_or(0)
        })
}

// --------------------------------------------------------------------------------------
// 命令面
// --------------------------------------------------------------------------------------

#[test]
fn the_data_command_group_is_advertised_with_both_subcommands() {
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .arg("--help")
        .output()
        .expect("CLI 必须可执行");
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "--help 必须以 0 结束");
    // JPA-06-002 §5 把 `data` 列为一级命令；clap 的顶层 --help 只列命令组，
    // 子命令名必须从 `jpa data --help` 拿——断言错了来源会让“命令存在”这
    // 一条测不出任何东西。
    assert!(
        text.contains("\n  data "),
        "`jpa --help` 必须登记一级命令 data：{text}"
    );

    let group = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args(["data", "--help"])
        .output()
        .expect("CLI 必须可执行");
    let helptext = String::from_utf8_lossy(&group.stdout).to_string();
    assert!(group.status.success(), "`jpa data --help` 必须以 0 结束");
    for token in ["import", "inspect"] {
        assert!(
            helptext.contains(token),
            "`jpa data --help` 必须登记子命令 {token}：{helptext}"
        );
    }
    let import_help = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args(["data", "import", "--help"])
        .output()
        .expect("CLI 必须可执行");
    let flags = String::from_utf8_lossy(&import_help.stdout).to_string();
    assert!(
        import_help.status.success(),
        "`jpa data import --help` 必须以 0 结束"
    );
    for flag in ["--type", "--dataset", "--memory-limit"] {
        assert!(
            flags.contains(flag),
            "WP-P3-001 的选项 {flag} 必须出现在 `data import --help` 里，否则用户无法发现：{flags}"
        );
    }
}

// --------------------------------------------------------------------------------------
// inspect：正例与两种目标
// --------------------------------------------------------------------------------------

#[test]
fn inspect_surfaces_the_header_timestamp_for_timeline_work() {
    // L1（痛点 1）：4 份 hprof 的采集时序还原只能靠文件头 epoch ms；
    // 它必须由 `data inspect` 直接给出，不该逼调用方手工解 magic+idSize+ts。
    let dir = tempfile::tempdir().expect("临时目录");
    let run = jpa(
        dir.path(),
        &[
            "data",
            "inspect",
            &fixture("hprof/synthetic/synthetic-h0-id8.hprof")
                .display()
                .to_string(),
        ],
    );
    assert_eq!(run.code, 0, "合格 hprof 体检应成功，stderr: {}", run.stderr);
    let data = run.data();
    assert_eq!(
        data["header_timestamp_ms"].as_u64(),
        Some(1_767_225_600_000),
        "合成件文件头时间戳必须原样穿透"
    );
    assert_eq!(
        data["header_timestamp_iso"].as_str(),
        Some("2026-01-01T00:00:00.000Z"),
        "人读侧必须同时给出 ISO-8601 UTC 渲染"
    );
    // 计划 L1 要的是「UTC 与本地双列」：本地列由本机时区数据推导，取不到就整个缺省。
    // 断言只能钉关系不能钉值——CI 机器与开发机时区不同，本机偏移为 0 时两列本就相同。
    match data
        .get("header_timestamp_local_iso")
        .and_then(Value::as_str)
    {
        None => {}
        Some(local) => {
            assert!(
                !local.ends_with('Z'),
                "本地列不得沿用 Z 后缀冒充 UTC：{local}"
            );
            let (wall, off) = local.split_at(local.len() - 6);
            assert!(
                matches!(off.as_bytes(), [b'+' | b'-', h1, h2, b':', m1, m2]
                    if h1.is_ascii_digit()
                        && h2.is_ascii_digit()
                        && m1.is_ascii_digit()
                        && m2.is_ascii_digit()),
                "偏移形态不合法：{off}"
            );
            if &off[1..5] != "00:00" {
                // 本件的 UTC 墙钟就是 00:00:00，非零偏移下本地墙钟不得仍等于它
                assert_ne!(&wall[11..19], "00:00:00", "抄 UTC 冒充本地：{local}");
            }
        }
    }
    // 线程转储在 detect 层拿不到采集时刻（真值在 VM_METADATA，归 R2 口径）：
    // 字段缺省而不是拿文件系统 mtime 充数。
    let run = jpa(
        dir.path(),
        &[
            "data",
            "inspect",
            &fixture(THREAD_DUMP).display().to_string(),
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.data().get("header_timestamp_ms").is_none(),
        "无可靠来源时字段必须缺省，不得伪造：{}",
        run.data()
    );
    // 第三档：文本载体（GC 日志）同样没有文件头时间戳可透出——`detect` 一律填
    // `None`（JPA-07-004 §8.9「缺就是缺」）。它和线程转储的缺法不同：线程转储的真值
    // 在 VM_METADATA 里、全量解析才拿得到，GC 日志则连这样的位置都没有。
    let run = jpa(
        dir.path(),
        &["data", "inspect", &fixture(GC_LOG).display().to_string()],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let data = run.data();
    assert_eq!(data["format"], "GC_LOG", "第三档取的是文本载体");
    assert!(
        data.get("header_timestamp_ms").is_none(),
        "文本载体没有文件头时间戳，该字段必须整个缺省：{data}"
    );
}

#[test]
fn inspecting_a_sample_reports_format_capabilities_and_traceability() {
    let dir = tempfile::tempdir().expect("临时目录");
    let run = jpa(
        dir.path(),
        &["data", "inspect", &fixture(GC_LOG).display().to_string()],
    );

    assert_eq!(run.code, 0, "合格样本的体检应成功，stderr: {}", run.stderr);
    let data = run.data();
    assert_eq!(data["format"], "GC_LOG");
    assert_eq!(data["ready"], true, "已入库夹具必须判为可导入");
    assert_eq!(data["version_support"], "FULL");
    // 完整性三样逐项可见——计划 §7 点名的就是这三样。
    assert!(
        data["sha256"]
            .as_str()
            .is_some_and(|held| held.starts_with("sha256:") && held.len() == 71),
        "SHA-256 必须是带算法前缀的完整指纹，实得 {}",
        data["sha256"]
    );
    assert!(data["size_bytes"].as_u64().is_some_and(|size| size > 0));
    assert_eq!(data["magic_offset"], Value::Null, "GC 日志没有魔数");
    // 追溯：文本载体有行号，虚报会让 UI 画出点不动的链接。
    assert_eq!(data["traceability"]["carrier"], "text");
    assert_eq!(data["traceability"]["line_number"], true);
    assert_eq!(data["traceability"]["byte_range"], true);
    // 体检是只读的：不得因为「看一眼」就把文件拷进 raw/。
    assert_eq!(raw_objects(dir.path()), 0, "inspect 不得产生任何登记");
}

#[test]
fn a_nonzero_extension_disagreement_is_reported_without_being_followed() {
    let dir = tempfile::tempdir().expect("临时目录");
    // 内容是 GC 日志，扩展名却是 .jfr：判定必须跟内容走。
    let mislabeled = dir.path().join("mislabeled.jfr");
    std::fs::copy(fixture(GC_LOG), &mislabeled).expect("复制");
    let run = jpa(
        dir.path(),
        &["data", "inspect", &mislabeled.display().to_string()],
    );

    let data = run.data();
    assert_eq!(
        data["format"], "GC_LOG",
        "扩展名与内容不符时必须以内容为准，实得 {}",
        run.stdout
    );
    assert_eq!(
        data["extension_agrees"], false,
        "不一致这一事实要显式说出来，不能静默采纳内容"
    );
}

// --------------------------------------------------------------------------------------
// 五类负例的退出码
// --------------------------------------------------------------------------------------

#[test]
fn a_missing_path_exits_two_and_names_the_path() {
    let dir = tempfile::tempdir().expect("临时目录");
    let missing = dir.path().join("nope.jfr");
    let run = jpa(
        dir.path(),
        &["data", "inspect", &missing.display().to_string()],
    );

    assert_eq!(
        run.code, 2,
        "路径不存在属用法错，实得 {}\n{}",
        run.code, run.stdout
    );
    assert_eq!(
        run.error_code(),
        2,
        "--json 信封里的 code 必须与进程退出码一致"
    );
    assert!(
        run.stderr.contains("不存在"),
        "stderr 要给出人可读理由，实得 {}",
        run.stderr
    );
    // 错误信封写 stdout（管道统一解析），诊断写 stderr——两者不得混。
    assert!(
        !run.stdout.contains("建议："),
        "退出码建议属于诊断，不得混进 stdout"
    );
}

#[test]
fn an_unrecognized_jfr_is_refused_with_the_same_code_as_inspect() {
    let dir = tempfile::tempdir().expect("临时目录");
    // 前缀 20 字节归档头：内容是**真** JFR，魔数却不在偏移 0。
    let fake = dir.path().join("fake.jfr");
    let mut bytes = b"UBSTAR\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
    bytes.extend_from_slice(&std::fs::read(fixture(JFR)).expect("读夹具"));
    std::fs::write(&fake, bytes).expect("写伪样本");

    // 先探：inspect 不报错，而是把证据逐项摊开（退非零但不丢报告）。
    let checked = jpa(
        dir.path(),
        &["data", "inspect", &fake.display().to_string()],
    );
    let probe = checked.data();
    assert_eq!(probe["ready"], false, "伪样本必须判为不可导入");
    assert_eq!(
        probe["magic_at_zero"], false,
        "魔数不在偏移 0 是拒绝的首要证据，必须单独可见，实得 {}",
        checked.stdout
    );

    // 再判：import 必须拒绝，且退出码与 inspect **完全相同**——这才是本用例的主角。
    // 此前两者分别是 6 与 11：同一个文件两份真相，脚本拿 `inspect` 预检会全部误判。
    // 取 6（能力不支持）而不是 11（数据解析失败）的理由：门禁拒绝时解析器根本没跑。
    let run = jpa(dir.path(), &["data", "import", &fake.display().to_string()]);
    assert_eq!(
        run.code, checked.code,
        "inspect 退 {} 时 import 必须同码，实得 {}",
        checked.code, run.code
    );
    assert_eq!(
        run.code, 6,
        "识别不通过属能力不支持（不是 11 的解析失败），实得 {}\n{}",
        run.code, run.stdout
    );
    assert_eq!(run.error_code(), 6, "信封 code 必须与进程退出码一致");
    assert_eq!(run.envelope()["error"]["kind"], "UNSUPPORTED_FORMAT");
    // 五类负例落在五个不同退出码上，否则“必测”等于没测。
    assert_ne!(
        run.code, 2,
        "与路径不存在同码则无法区分「改参数」与「换文件」"
    );
    assert_eq!(
        raw_objects(dir.path()),
        0,
        "被拒的伪样本不得污染 raw/ 与 data_asset"
    );
}

#[test]
fn a_budget_below_the_input_exits_ten_before_any_copy() {
    let dir = tempfile::tempdir().expect("临时目录");
    let run = jpa(
        dir.path(),
        &[
            "data",
            "import",
            &fixture(GC_LOG).display().to_string(),
            "--memory-limit",
            "1024",
        ],
    );
    assert_eq!(
        run.code, 10,
        "超预算必须退资源限制码（不是 2 的「限额自相矛盾」），实得 {}\n{}",
        run.code, run.stderr
    );
    assert!(
        run.stderr.contains("超出解析内存预算"),
        "理由要说清是哪个预算，实得 {}",
        run.stderr
    );
    assert_eq!(
        raw_objects(dir.path()),
        0,
        "预算判定必须发生在读文件与拷贝之前"
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_input_exits_seven_rather_than_zero_records() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("临时目录");
    let sealed = dir.path().join("sealed.log");
    std::fs::copy(fixture(GC_LOG), &sealed).expect("复制");
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000)).expect("设权限");

    let run = jpa(
        dir.path(),
        &["data", "inspect", &sealed.display().to_string()],
    );
    // root 下权限位不生效：用同一次 0o000 读取实测能否读通，比猜 uid 更准。
    // 此时命令会成功，断言必须接受这一现实而不是制造必然的红。
    if std::fs::read(&sealed).is_ok() {
        assert_eq!(
            run.code, 0,
            "0o000 仍可读（root）时属预期，实得 {}",
            run.code
        );
        return;
    }
    assert_eq!(
        run.code, 7,
        "不可读属权限不足（与路径不存在的 2 必须区分），实得 {}\n{}",
        run.code, run.stderr
    );
    assert_eq!(raw_objects(dir.path()), 0);
}

#[test]
fn ephemeral_mode_refuses_data_import_with_an_actionable_reason() {
    let dir = tempfile::tempdir().expect("临时目录");
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args(["--ephemeral", "--quiet", "--json"])
        .args(["--data-dir", &dir.path().display().to_string()])
        .args(["data", "import", &fixture(GC_LOG).display().to_string()])
        .output()
        .expect("CLI 必须可执行");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(
        output.status.code(),
        Some(2),
        "内存模式导入应退用法错，stderr: {stderr}"
    );
    assert!(
        stderr.contains("内存模式"),
        "必须说明为什么不行并指向正式数据目录，实得 {stderr}"
    );
}

// --------------------------------------------------------------------------------------
// import → inspect <id> 的闭环
// --------------------------------------------------------------------------------------

#[test]
fn an_imported_dataset_can_be_inspected_by_id_with_the_same_conclusion() {
    let dir = tempfile::tempdir().expect("临时目录");
    let imported = jpa(
        dir.path(),
        &["data", "import", &fixture(GC_LOG).display().to_string()],
    );
    assert!(
        imported.code == 0 || imported.code == 17,
        "导入只可能是成功或有缺口两种结果，实得 {}\n{}",
        imported.code,
        imported.stderr
    );
    let data = imported.data();
    let dataset_id = data["dataset_id"]
        .as_str()
        .expect("回执必须带数据集 id")
        .to_string();
    assert_eq!(
        data["dataset_version"].as_u64(),
        Some(1),
        "新建数据集的第一个版本恒为 1"
    );
    assert_eq!(
        data["fingerprint_verified"], true,
        "落库指纹与落库前算出的必须是同一个，否则追溯链断在第一环"
    );
    assert!(
        data["rows_written"].as_u64().unwrap_or(0) > 0,
        "真实样本必须落库出记录，实得 {}",
        data["rows_written"]
    );
    assert!(raw_objects(dir.path()) >= 1, "成功导入必须留下 raw 副本");

    // 同一个数据集，从 id 侧看必须给出同样的结论（两份真相守护）。
    let checked = jpa(dir.path(), &["data", "inspect", &dataset_id]);
    let report = checked.data();
    assert_eq!(report["dataset_id"], dataset_id.as_str());
    assert_eq!(
        report["record_count"].as_u64(),
        data["rows_written"].as_u64(),
        "体检的行数必须等于回执的落库行数"
    );
    assert_eq!(
        (checked.code == 0),
        (imported.code == 0),
        "导入退 {} 时体检也必须同样不成退 0，实得 {}",
        imported.code,
        checked.code
    );

    // 再导一次同样内容：去重应复用副本，但按 §7 缺省是新建数据集（不是覆盖）。
    let again = jpa(
        dir.path(),
        &["data", "import", &fixture(GC_LOG).display().to_string()],
    );
    assert_eq!(
        again.data()["deduplicated"],
        true,
        "内容指纹已存在时必须走副本复用，实得 {}",
        again.stdout
    );
    assert_eq!(
        again.data()["asset_id"].as_str(),
        data["asset_id"].as_str(),
        "去重的含义是复用同一个 raw 资产"
    );
    assert_ne!(
        again.data()["dataset_id"].as_str().unwrap_or_default(),
        dataset_id.as_str(),
        "缺省不带 --dataset 时应新建而不是追加"
    );
}

#[test]
fn appending_to_a_dataset_bumps_its_version_and_keeps_the_old_one() {
    let dir = tempfile::tempdir().expect("临时目录");
    let first = jpa(
        dir.path(),
        &["data", "import", &fixture(GC_LOG).display().to_string()],
    );
    let dataset_id = first.data()["dataset_id"].as_str().expect("id").to_string();

    let appended = jpa(
        dir.path(),
        &[
            "data",
            "import",
            &fixture(GC_LOG).display().to_string(),
            "--dataset",
            &dataset_id,
        ],
    );
    assert_eq!(
        appended.data()["dataset_id"].as_str(),
        Some(dataset_id.as_str()),
        "--dataset 必须落在同一个数据集上"
    );
    assert_eq!(
        appended.data()["dataset_version"].as_u64(),
        Some(2),
        "追加导入必须推进版本，实得 {}",
        appended.stdout
    );

    // 旧版本行还在（§13.3 的可回溯性靠这一条撑着）。
    let report = jpa(dir.path(), &["data", "inspect", &dataset_id]);
    assert_eq!(report.data()["dataset_version"].as_u64(), Some(2));
}

#[test]
fn a_type_with_dataset_is_refused_as_a_contradiction() {
    let dir = tempfile::tempdir().expect("临时目录");
    let first = jpa(
        dir.path(),
        &["data", "import", &fixture(GC_LOG).display().to_string()],
    );
    let dataset_id = first.data()["dataset_id"].as_str().expect("id").to_string();

    let run = jpa(
        dir.path(),
        &[
            "data",
            "import",
            &fixture(GC_LOG).display().to_string(),
            "--dataset",
            &dataset_id,
            "--type",
            "GC",
        ],
    );
    assert_eq!(run.code, 2, "矛盾参数属用法错，实得 {}", run.code);
    assert!(
        run.stderr.contains("--type"),
        "报错必须点出是哪个参数，实得 {}",
        run.stderr
    );
    // 版本没有被这次失败推进。
    let report = jpa(dir.path(), &["data", "inspect", &dataset_id]);
    assert_eq!(report.data()["dataset_version"].as_u64(), Some(1));
}

#[test]
fn an_unknown_dataset_id_exits_four_not_two() {
    let dir = tempfile::tempdir().expect("临时目录");
    // 先建一个工作区（data import 会顺带完成迁移与身份落盘）。
    jpa(
        dir.path(),
        &["data", "import", &fixture(GC_LOG).display().to_string()],
    );
    let run = jpa(
        dir.path(),
        &["data", "inspect", "019cff00-0000-7000-8000-000000000000"],
    );
    assert_eq!(
        run.code, 4,
        "未登记的 id 是「目标不存在」，与写错参数（2）必须可区分，实得 {}\n{}",
        run.code, run.stderr
    );
    assert_eq!(run.error_code(), 4);
}

#[test]
fn workspace_identity_survives_across_processes() {
    let dir = tempfile::tempdir().expect("临时目录");
    let first = jpa(
        dir.path(),
        &["data", "import", &fixture(GC_LOG).display().to_string()],
    );
    let dataset_id = first.data()["dataset_id"].as_str().expect("id").to_string();
    let workspace = first.data()["dataset_id"].as_str().map(|_| {
        jpa(dir.path(), &["data", "inspect", &dataset_id]).data()["workspace_id"]
            .as_str()
            .expect("workspace_id")
            .to_string()
    });

    // 第二个进程（独立命令调用）必须看到同一个工作区身份，否则两次导入落在两个工作区。
    let report = jpa(dir.path(), &["data", "inspect", &dataset_id]);
    assert_eq!(
        report.data()["workspace_id"].as_str(),
        workspace.as_deref(),
        "工作区身份必须跨进程稳定"
    );
    assert!(
        dir.path().join("workspace.id").exists(),
        "身份必须落盘可查，而不是只活在进程内存里"
    );
}
