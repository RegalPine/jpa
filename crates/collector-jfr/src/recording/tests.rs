//! `recording.rs` 的用例：断言字面量一律取自 POC-14 C 臂真机原文
//! （`poc/reports/data/POC-14-C-arm-{jdk21,jdk8}.txt`），不使用「应该长这样」的构造文本。
//!
//! 送进 `dump` 的落点要过 `Path::is_absolute()`，一律经 [`crate::test_paths::abs`]
//! 构造（该判据在 Windows 上要求盘符前缀）；回显正文里的 `/srv/jpa/…` 是取证对照，
//! 不动。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use jpa_kernel::{ErrorKind, JpaError};

use crate::command::JcmdReply;
use crate::policy_templates::{OverheadGrade, PlatformTemplate, SettingsSource, StackTraceSetting};
use crate::recording::*;
use crate::test_paths::{abs, abs_text};

use super::{chunk_header_from_hex_for_test, fake_plan_for_test};
use super::{
    parse_check_body, parse_check_line, parse_declared_bytes, parse_dump_reply, parse_started_id,
    resolve_identity, ArtifactCompleteness, ArtifactPermissions, AutoEndReason, ChainStop,
    ChunkTable, CommercialGate, DumpReceipt, IdentityResolution, ImpactConstraint, JfrArmProfile,
    JfrFormat, JfrFormatVerdict, OperationEffect, OperationSource, RecordingController,
    RecordingMachine, RecordingOperation, RecordingState, RecordingTransport, TypeIdKey,
    VOLUME_TOLERANCE_BYTES,
};

// ───────────────────────────── 假通道与实测原文 ─────────────────────────────

/// 一条预置回复（按调用顺序出队）。
struct Canned {
    stdout: &'static str,
    exit: Option<i64>,
}

fn ok(stdout: &'static str) -> Canned {
    Canned {
        stdout,
        exit: Some(0),
    }
}

fn fail(stdout: &'static str) -> Canned {
    Canned {
        stdout,
        exit: Some(1),
    }
}

/// 假 `jcmd`：把每条语句记进 `calls`（反证「未授权时不得发命令」靠这个字段）。
struct FakeTransport {
    replies: RefCell<VecDeque<Canned>>,
    calls: RefCell<Vec<String>>,
}

impl FakeTransport {
    fn new(replies: Vec<Canned>) -> Self {
        Self {
            replies: RefCell::new(replies.into()),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl RecordingTransport for FakeTransport {
    fn run(&mut self, pid: u32, statement: &str) -> Result<JcmdReply, JpaError> {
        self.calls.borrow_mut().push(statement.to_string());
        let Some(next) = self.replies.borrow_mut().pop_front() else {
            return Err(JpaError::internal_failure(format!(
                "假通道没有更多回复（第 {} 条语句：{statement}）",
                self.calls.borrow().len()
            )));
        };
        // 真机**每一条**回复都带 `<pid>:` 横幅，所以这里也带上：漏掉横幅就等于
        // 用例没有覆盖 `strip_banner`。
        Ok(JcmdReply {
            statement: statement.to_string(),
            exit_code: next.exit,
            stdout: format!("{pid}:\n{}\n", next.stdout),
            stderr_tail: String::new(),
            elapsed_ms: 120,
        })
    }
}

fn controller(replies: Vec<Canned>) -> RecordingController<FakeTransport> {
    RecordingController::new(FakeTransport::new(replies), 1852, "jpa-c")
}

/// JDK 21 臂：空闲 `JFR.check` 原文（rc=0）。
const JDK21_IDLE: &str =
    "No available recordings.\n\nUse jcmd 1852 JFR.start to start a recording.";
/// JDK 21 臂：录制中 `JFR.check` 原文（rc=0，id 在冒号前、name 不带引号）。
const JDK21_RUNNING: &str = "Recording 1: name=jpa-c maxsize=250.0MB (running)";
/// JDK 8 臂：门控未开原文（rc=0）。
const JDK8_GATED: &str =
    "Java Flight Recorder not enabled.\n\nUse VM.unlock_commercial_features to enable.";
/// JDK 8 臂：录制中 `JFR.check` 原文（rc=0，`recording=` + 带引号 name）。
const JDK8_RUNNING: &str = "Recording: recording=1 name=\"jpa-c\" (running)";
/// JDK 8 臂：`JFR.dump` 原文（rc=0）。落点写成中性绝对路径：证据文件里该路径
/// 已被脱敏成 `$HOME/…`，而登记段**拒相对路径**（见
/// `a_relative_dump_path_is_not_accepted_as_a_receipt`），故不能照抄脱敏形态。
const JDK8_DUMPED: &str =
    "Dumped recording \"jpa-c\", 386.6 kB written to:\n\n/srv/jpa/poc-13-jfr-arm/jdk8/run/dump-jdk8.jfr";
/// JDK 21 臂：`JFR.dump` 原文（rc=0，路径同上一条的处理理由）。
const JDK21_DUMPED: &str =
    "Dumped recording \"jpa-c\", 351.6 kB written to:\n\n/srv/jpa/poc-13-jfr-arm/jdk21/run/dump-jdk21.jfr";
/// JDK 21 臂：start 回显（JDK 补了 250MB 默认上限）。
const JDK21_STARTED_SUBSTITUTED: &str =
    "Started recording 1. No limit specified, using maxsize=250MB as default.";
/// JDK 8 臂：start 回显（真的无界）。
const JDK8_STARTED_UNBOUNDED: &str = "Started recording 4. No limit (duration/maxsize/maxage) in use.\n\nUse JFR.dump name=jpa-c filename=FILEPATH to copy recording data to file.";
/// JDK 8 臂：`JFR.configure` 原文（rc=1，命令级缺席）。
const JDK8_NO_CONFIGURE: &str = "java.lang.IllegalArgumentException: Unknown diagnostic command";
/// JDK 21 臂：`JFR.configure filename=` 原文（rc=1，参数级拒绝）。
const JDK21_BAD_CONFIGURE: &str = "Unknown argument 'filename' in diagnostic command.";
/// 两臂共同：同名多开后两次 stop 的回显（实测都回成功）。
const STOPPED_AGAIN: &str = "Stopped recording \"jpa-c\".";
/// JDK 8 臂：dump 时录制已不在（rc=0 的失败）。
const COULD_NOT_FIND: &str = "Could not find recording \"jpa-c\".\n\nUse JFR.check without options to see list of all available recordings.";
/// 8u202 产物头 16 字节（run3 实测：dump-jdk8.jfr 实长 395864 字节而头声明 171866）。
const JDK8_CHUNK_HEAD_HEX: &str = "464c5200000000090000000000029f5a";

// ───────────────────────────── §4.1 七态 ─────────────────────────────

#[test]
fn the_seven_states_are_the_spec_table_verbatim() {
    let labels: Vec<&str> = RecordingState::ALL
        .iter()
        .map(|state| state.label())
        .collect();
    assert_eq!(
        labels,
        vec![
            "CREATED",
            "CONFIGURED",
            "RUNNING",
            "STOPPED",
            "DUMPED",
            "FAILED",
            "CLOSED"
        ]
    );
    // 说明列也逐字核对（§4.1 状态表）
    assert_eq!(RecordingState::Dumped.description(), "已导出文件");
    assert_eq!(RecordingState::Failed.description(), "录制失败");
}

#[test]
fn every_edge_of_the_spec_state_graph_is_accepted() {
    // §4.1 mermaid 的十二条边（自环除外）
    let edges = [
        (RecordingState::Created, RecordingState::Configured),
        (RecordingState::Configured, RecordingState::Running),
        (RecordingState::Running, RecordingState::Stopped),
        (RecordingState::Running, RecordingState::Closed),
        (RecordingState::Stopped, RecordingState::Dumped),
        (RecordingState::Stopped, RecordingState::Closed),
        (RecordingState::Dumped, RecordingState::Closed),
        (RecordingState::Created, RecordingState::Failed),
        (RecordingState::Configured, RecordingState::Failed),
        (RecordingState::Running, RecordingState::Failed),
        (RecordingState::Failed, RecordingState::Closed),
    ];
    for (from, to) in edges {
        assert!(
            RecordingState::can_transition(from, to),
            "{:?} → {:?} 是状态图上的边",
            from,
            to
        );
    }
}

#[test]
fn transitions_absent_from_the_state_graph_are_refused() {
    // 反证：CREATED 直接 RUNNING（跳过配置）与 DUMPED 回 STOPPED 都不在状态图上
    assert!(!RecordingState::can_transition(
        RecordingState::Created,
        RecordingState::Running
    ));
    assert!(!RecordingState::can_transition(
        RecordingState::Dumped,
        RecordingState::Stopped
    ));
    assert!(!RecordingState::can_transition(
        RecordingState::Closed,
        RecordingState::Created
    ));
    assert!(!RecordingState::can_transition(
        RecordingState::Stopped,
        RecordingState::Failed
    ));
}

#[test]
fn failed_is_not_terminal_because_it_still_needs_closing() {
    assert!(RecordingState::Closed.is_terminal());
    assert!(
        !RecordingState::Failed.is_terminal(),
        "§4.1 有 FAILED → CLOSED 的边：把 FAILED 当终态就会留下永远关不掉的录制"
    );
    assert!(RecordingState::Running.occupies_target());
    assert!(!RecordingState::Dumped.occupies_target());
}

#[test]
fn only_dumped_may_self_loop_because_repeated_dump_is_real() {
    assert!(RecordingState::can_transition(
        RecordingState::Dumped,
        RecordingState::Dumped
    ));
    assert!(!RecordingState::can_transition(
        RecordingState::Running,
        RecordingState::Running
    ));
}

#[test]
fn an_illegal_transition_names_the_legal_exit_edges() {
    let mut machine = RecordingMachine::new(RecordingIdentity::by_name("jpa-c"));
    let error = machine
        .transition(
            RecordingState::Dumped,
            OperationSource::User,
            "没有录制就 dump",
        )
        .expect_err("CREATED → DUMPED 不在状态图上");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("current")
            .map(String::as_str),
        Some("CREATED")
    );
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("requested")
            .map(String::as_str),
        Some("DUMPED")
    );
    assert!(error.summary().contains("CONFIGURED"));
}

#[test]
fn every_recorded_change_carries_time_and_attributable_source() {
    let mut machine = RecordingMachine::new(RecordingIdentity::by_name("jpa-c"));
    machine
        .transition(
            RecordingState::Configured,
            OperationSource::Task,
            "JFR.configure",
        )
        .expect("合法迁移");
    machine
        .transition(RecordingState::Running, OperationSource::Task, "JFR.start")
        .expect("合法迁移");
    assert_eq!(machine.history().len(), 3);
    assert_eq!(machine.first_unattributed_change(), None);
    assert!(machine.running_since().is_some());
    assert!(machine.last_change_at().is_some());
}

#[test]
fn a_change_without_a_source_is_caught_by_the_audit_check() {
    // 反证：PD-25 族纪律——只有正例的门禁等于没门禁
    let mut machine = RecordingMachine::new(RecordingIdentity::by_name("jpa-c"));
    machine.changes[0].source = OperationSource::Unknown;
    let found = machine
        .first_unattributed_change()
        .expect("来源为 UNKNOWN 的变更必须被查出来");
    assert_eq!(found.to, RecordingState::Created);
    assert!(!OperationSource::Unknown.is_attributable());
}

#[test]
fn the_auto_end_reasons_are_the_six_spec_items() {
    let labels: Vec<&str> = AutoEndReason::ALL
        .iter()
        .map(|reason| reason.label())
        .collect();
    assert_eq!(
        labels,
        vec![
            "按持续时间结束",
            "按文件大小结束",
            "按事件数量结束",
            "按资源预算结束",
            "用户主动结束",
            "JVM 退出时结束"
        ]
    );
    // jcmd 从不播报「因 X 结束」，所以除用户主动外都是推断
    assert!(AutoEndReason::TargetExit.is_inferred_from_absence());
    assert!(!AutoEndReason::UserRequested.is_inferred_from_absence());
}

#[test]
fn an_auto_end_without_evidence_is_not_a_recorded_reason() {
    let record = AutoEndRecord {
        reason: AutoEndReason::FileSize,
        evidence: "  ".to_string(),
        at: jpa_kernel::Timestamp::now(),
    };
    assert!(
        !record.reason_is_recorded(),
        "§4.4 末句要求「明确记录触发原因」：空证据不能算记录"
    );
}

// ───────────────────────────── 两臂文本解析 ─────────────────────────────

#[test]
fn the_jdk21_check_line_carries_id_before_the_colon_and_a_plain_name() {
    let snapshot = parse_check_body(JDK21_RUNNING);
    assert_eq!(snapshot.entries.len(), 1, "正文：{JDK21_RUNNING}");
    let entry = &snapshot.entries[0];
    assert_eq!(entry.leading_id, Some(1));
    assert_eq!(entry.recording_attr, None);
    assert_eq!(entry.name.as_deref(), Some("jpa-c"));
    assert!(!entry.name_quoted, "21 臂的 name 不带引号");
    assert_eq!(entry.state_word.as_deref(), Some("running"));
    assert!(entry.is_running());
    assert_eq!(
        entry.limits.get("maxsize").map(String::as_str),
        Some("250.0MB")
    );
    assert_eq!(entry.id(), Some(1));
}

#[test]
fn the_jdk8_check_line_carries_recording_attr_and_a_quoted_name() {
    let snapshot = parse_check_body(JDK8_RUNNING);
    assert_eq!(snapshot.entries.len(), 1, "正文：{JDK8_RUNNING}");
    let entry = &snapshot.entries[0];
    assert_eq!(entry.recording_attr, Some(1));
    assert_eq!(entry.leading_id, None);
    assert_eq!(entry.name.as_deref(), Some("jpa-c"));
    assert!(entry.name_quoted, "8 臂的 name 带引号，形状指纹不同");
    assert_eq!(entry.id(), Some(1));
    // 8 臂不给限额字段：必须是「无」而不是 0
    assert_eq!(entry.limit_text(), "无");
    assert!(entry.limits.is_empty());
}

#[test]
fn a_multibyte_quoted_name_does_not_break_the_token_reader() {
    // 值里带空格与多字节：按空白切词会截断，按字符数推进会跳到非边界 panic
    let line = "Recording: recording=7 name=\"堆 分析\" (running)";
    let entry = parse_check_line(line).expect("条目行");
    assert_eq!(entry.name.as_deref(), Some("堆 分析"));
    assert_eq!(entry.recording_attr, Some(7));
    assert_eq!(entry.state_word.as_deref(), Some("running"));
}

#[test]
fn the_idle_check_is_an_empty_notice_rather_than_an_unparsable_body() {
    let snapshot = parse_check_body(JDK21_IDLE);
    assert!(snapshot.empty_notice);
    assert_eq!(snapshot.entries.len(), 0);
    assert!(
        !snapshot.unparsed,
        "空态提示是 §4.1 的正常初态，不是解析失败"
    );
    assert_eq!(snapshot.running_count(), 0);
}

#[test]
fn an_unparsable_body_is_unknown_and_not_zero_recordings() {
    // 反证：把「看不懂」读成「没有录制」会让上层误判目标已停
    let snapshot = parse_check_body("Something else entirely.");
    assert!(snapshot.unparsed);
    assert!(!snapshot.empty_notice);
    assert!(snapshot.entries.is_empty());
}

#[test]
fn a_parenthetical_hint_line_is_not_a_recording_entry() {
    // 实测 `Could not find recording …` 后跟提示语，两行都不是条目
    let snapshot = parse_check_body(COULD_NOT_FIND);
    assert!(snapshot.entries.is_empty());
    assert!(snapshot.unparsed);
}

#[test]
fn the_started_id_is_read_from_both_arms_wording() {
    assert_eq!(parse_started_id(JDK21_STARTED_SUBSTITUTED), Some(1));
    assert_eq!(parse_started_id(JDK8_STARTED_UNBOUNDED), Some(4));
    // 实测 8 臂第二次 start 的编号跳到 3（编号不复用）
    assert_eq!(
        parse_started_id("Started recording 3. No limit (duration/maxsize/maxage) in use."),
        Some(3)
    );
    assert_eq!(parse_started_id("Dumped recording \"jpa-c\""), None);
}

#[test]
fn the_dump_path_is_the_first_non_empty_line_after_written_to() {
    let reply = parse_dump_reply(JDK8_DUMPED).expect("实测回显必须可解");
    assert_eq!(reply.recording_name.as_deref(), Some("jpa-c"));
    assert_eq!(reply.declared_size_text.as_deref(), Some("386.6 kB"));
    assert_eq!(
        reply.path,
        PathBuf::from("/srv/jpa/poc-13-jfr-arm/jdk8/run/dump-jdk8.jfr")
    );
    let other = parse_dump_reply(JDK21_DUMPED).expect("21 臂同形");
    assert_eq!(other.declared_size_text.as_deref(), Some("351.6 kB"));
}

#[test]
fn a_relative_dump_path_is_not_accepted_as_a_receipt() {
    assert!(parse_dump_reply("Dumped recording \"x\", 1 kB written to:\n\nrel/out.jfr").is_none());
}

#[test]
fn the_declared_size_is_kibibyte_based_and_matches_the_measured_file() {
    // 实测：8 臂回显 386.6 kB，文件 stat 得 395864 字节
    let declared = parse_declared_bytes("386.6 kB").expect("可解析");
    assert_eq!(declared, 395_878);
    assert_eq!(declared.abs_diff(395_864), 14);
    assert!(declared.abs_diff(395_864) <= VOLUME_TOLERANCE_BYTES);
    // 单位换算另两档
    assert_eq!(parse_declared_bytes("351.6 kB"), Some(360_038));
    assert_eq!(parse_declared_bytes("1.0 MB"), Some(1_048_576));
    assert_eq!(parse_declared_bytes("2 GB"), Some(2_147_483_648));
    assert_eq!(parse_declared_bytes("10 TiB"), None, "未知单位不得瞎猜");
    assert_eq!(parse_declared_bytes("kB"), None);
}

#[test]
fn a_volume_gap_beyond_the_rounding_tolerance_is_a_size_mismatch() {
    // 反证：体积不符必须报出来，不能因为「有 sha256」就算完整
    let verdict =
        DumpReceipt::judge_completeness(Some(395_878), Some(500_000), Some("ab".repeat(32)));
    assert_eq!(
        verdict,
        ArtifactCompleteness::SizeMismatch {
            declared: 395_878,
            actual: 500_000,
            delta: 104_122
        }
    );
    assert!(!verdict.is_complete());
    assert!(verdict.disclosure().is_some());
}

#[test]
fn a_receipt_without_a_digest_is_never_reported_verified() {
    let verdict = DumpReceipt::judge_completeness(Some(395_878), Some(395_864), None);
    assert_eq!(verdict, ArtifactCompleteness::IntegrityMissing);
    assert!(!verdict.is_complete());
    // 回显没给体积时（8 臂 heap dump 即如此）有摘要即可，但不能凭空造
    assert_eq!(
        DumpReceipt::judge_completeness(None, Some(1), Some("x".to_string())),
        ArtifactCompleteness::Verified
    );
    assert_eq!(
        DumpReceipt::judge_completeness(Some(1), None, Some("x".to_string())),
        ArtifactCompleteness::Missing
    );
}

#[test]
fn a_world_readable_jfr_artifact_is_disclosed_but_a_private_heap_dump_is_not() {
    // 实测：JFR dump 是 0644，heap dump 是 0600——敏感面不同，必须分别披露
    let jfr = ArtifactPermissions::from_mode(0o100_644);
    assert_eq!(jfr.octal(), "0644");
    assert!(jfr.world_readable());
    assert!(!jfr.world_writable());
    let note = jfr.disclosure().expect("0644 必须披露");
    assert!(note.contains("0644"), "{note}");
    let heap = ArtifactPermissions::from_mode(0o100_600);
    assert_eq!(heap.octal(), "0600");
    assert!(heap.disclosure().is_none());
}

#[test]
fn identity_is_ambiguous_when_the_same_name_is_opened_twice() {
    // 实测：21 臂第二次 `JFR.start name=jpa-c` 得 `Started recording 2.`，
    // 于是 check 里会有两条同名条目
    let body = "Recording 1: name=jpa-c maxsize=250.0MB (running)\nRecording 2: name=jpa-c maxsize=250.0MB (running)";
    let snapshot = parse_check_body(body);
    assert_eq!(snapshot.entries.len(), 2);
    let resolution = resolve_identity("jpa-c", &snapshot);
    assert_eq!(
        resolution,
        IdentityResolution::Ambiguous {
            name: "jpa-c".to_string(),
            ids: vec![1, 2]
        }
    );
    assert!(!resolution.is_unique());
    let note = resolution.disclosure().expect("歧义必须披露");
    assert!(note.contains("2 条"), "{note}");
}

#[test]
fn an_absent_recording_is_not_the_same_as_a_stopped_one() {
    let snapshot = parse_check_body(JDK21_IDLE);
    let resolution = resolve_identity("jpa-c", &snapshot);
    assert_eq!(
        resolution,
        IdentityResolution::Absent {
            name: "jpa-c".to_string()
        }
    );
    let note = resolution.disclosure().expect("缺席必须披露");
    assert!(note.contains("pid 复用"), "{note}");
}

#[test]
fn an_incomplete_identity_names_which_component_is_missing() {
    let by_name = RecordingIdentity::by_name("jpa-c");
    assert!(!by_name.is_resolved());
    assert_eq!(by_name.display(), "jpa-c#<id 未知>");
    let note = by_name.gap_note().expect("缺编号就不是唯一定位");
    assert!(note.contains("start 回显里给编号"), "{note}");
    assert!(RecordingIdentity::resolved(None, Some(3))
        .gap_note()
        .is_some());
    assert!(RecordingIdentity::resolved(Some("x".into()), Some(3))
        .gap_note()
        .is_none());
}

// ───────────────────────────── chunk 交接（铁律 D3/D4）─────────────────────────

/// 造一块 chunk（头部 + 指定长度正文）。
fn build_chunk(major: u16, minor: u16, chunk_size: u64, filler: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"FLR\0");
    bytes.extend_from_slice(&major.to_be_bytes());
    bytes.extend_from_slice(&minor.to_be_bytes());
    bytes.extend_from_slice(&chunk_size.to_be_bytes());
    let body = chunk_size as usize - CHUNK_HEADER_BYTES;
    bytes.resize(bytes.len() + body, filler);
    bytes
}

fn walk(bytes: &[u8]) -> ChunkTable {
    ChunkTable::walk(bytes.len() as u64, |offset, len| {
        bytes
            .get(
                usize::try_from(offset).unwrap_or(usize::MAX)
                    ..usize::try_from(offset + len as u64).unwrap_or(usize::MAX),
            )
            .map(<[u8]>::to_vec)
    })
}

#[test]
fn the_recorded_eight_arm_header_declares_version_0_9_and_a_short_chunk() {
    // 直接把证据文件里的 16 字节头喂进来：断言与 POC-14 同源，不是手抄的假设
    let head = chunk_header_from_hex_for_test(JDK8_CHUNK_HEAD_HEX);
    assert_eq!(head.major, 0);
    assert_eq!(head.minor, 9);
    assert_eq!(head.chunk_size, 171_866);
    assert_eq!(head.format_text(), "0.9");
    assert_eq!(JfrFormat::classify(head.major, head.minor), JfrFormat::V0);
    let note = JfrFormat::V0
        .disclosure()
        .expect("0.x 必须给出可录不可读的原因串");
    assert!(note.contains("Only versions 1.x and 2.x"), "{note}");
    assert!(!JfrFormat::V0.is_decodable());
}

#[test]
fn the_recorded_21_arm_header_is_version_2_1_and_spans_the_whole_file() {
    let head = chunk_header_from_hex_for_test("464c5200000200010000000000057e5e");
    assert_eq!((head.major, head.minor), (2, 1));
    assert_eq!(head.chunk_size, 360_030);
    // 关键差异：21 臂 chunkSize == 文件长度，8 臂**不是**。只按 21 臂写用例就会把
    // 「相等」误当成规则本身。
    assert_eq!(head.absolute_end(), 360_030);
    assert!(JfrFormat::classify(head.major, head.minor).is_decodable());
}

#[test]
fn the_chain_advances_by_chunk_size_and_not_by_file_length() {
    // 复刻 8 臂实测形状：文件 395864，首块声明 171866
    let mut data = build_chunk(0, 9, 171_866, 0x20);
    data.extend_from_slice(&vec![0x20u8; 395_864 - 171_866]);
    let table = walk(&data);
    assert_eq!(table.chunk_count(), 1);
    assert_eq!(table.chunks[0].absolute_end(), 171_866);
    assert_eq!(
        table.stop,
        ChainStop::MagicAbsent { at: 171_866 },
        "第二块位置没有魔数时必须停下，**不得**跳到文件里其它 FLR\\0"
    );
    assert_eq!(table.trailing_bytes(), 395_864 - 171_866);
    assert!(
        !table.stop.is_clean(),
        "文件还没读完，链就断了——这不是 complete"
    );
    let notes = table.handoff_notes();
    assert!(
        notes.iter().any(|note| note.contains("停止前进")),
        "{notes:?}"
    );
}

#[test]
fn a_concatenated_chain_is_walked_to_the_end_when_every_header_is_present() {
    let mut data = build_chunk(0, 9, 171_866, 0x01);
    data.extend(build_chunk(0, 9, 223_998, 0x02));
    assert_eq!(data.len(), 395_864);
    let table = walk(&data);
    assert_eq!(table.chunk_count(), 2);
    assert_eq!(table.stop, ChainStop::Complete);
    assert_eq!(table.trailing_bytes(), 0);
    assert_eq!(table.chunks[1].offset, 171_866);
    assert_eq!(table.chunks[1].absolute_end(), 395_864);
    assert_eq!(table.formats(), [String::from("0.9")].into_iter().collect());
}

#[test]
fn a_magic_byte_inside_a_chunk_body_never_moves_the_chain() {
    // 反证 D4：把 FLR\0 塞进第一块正文中间，块数必须仍是 1
    let mut data = build_chunk(2, 1, 64, 0x00);
    let hole = 24;
    data[hole..hole + 4].copy_from_slice(b"FLR\0");
    let table = walk(&data).with_magic_occurrences(2);
    assert_eq!(table.chunk_count(), 1);
    assert_eq!(table.stop, ChainStop::Complete);
    assert_eq!(table.magic_occurrences, Some(2));
    let notes = table.handoff_notes();
    assert!(
        notes
            .iter()
            .any(|note| note.contains("只用于诊断") && note.contains("前进量始终是 chunkSize")),
        "{notes:?}"
    );
}

#[test]
fn a_zero_length_header_stops_the_chain_instead_of_spinning() {
    // 三块正好各 16 字节（头即整块），铺满 48 字节
    let mut data = build_chunk(1, 0, CHUNK_HEADER_BYTES as u64, 0x00);
    data.extend_from_slice(&build_chunk(1, 0, CHUNK_HEADER_BYTES as u64, 0x00));
    data.extend_from_slice(&build_chunk(1, 0, CHUNK_HEADER_BYTES as u64, 0x00));
    // 先验正数块长能走通
    let table = walk(&data);
    assert_eq!(table.chunk_count(), 3, "每块 16 字节正好铺满 48 字节");
    let zero = {
        let mut bytes = b"FLR\0".to_vec();
        bytes.extend_from_slice(&1u16.to_be_bytes());
        bytes.extend_from_slice(&0u16.to_be_bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        walk(&bytes)
    };
    assert_eq!(zero.stop, ChainStop::NonPositiveSize { at: 0 });
    assert_eq!(zero.chunk_count(), 1);
}

#[test]
fn a_header_promising_more_bytes_than_the_file_holds_is_truncated() {
    let data = build_chunk(2, 1, 4096, 0x00);
    // build_chunk 按 chunk_size 生成完整长度，故这里手动截断
    let short = &data[..1024];
    let table = walk(short);
    assert_eq!(
        table.stop,
        ChainStop::ExtendsPastEof {
            at: 0,
            declared_end: 4096
        }
    );
    assert_eq!(table.chunk_count(), 1);
    assert!(table
        .handoff_notes()
        .iter()
        .any(|note| note.contains("截断")));
}

#[test]
fn a_tiny_file_is_not_mistaken_for_one_chunk() {
    let table = walk(b"FLR");
    assert_eq!(table.chunk_count(), 0);
    assert_eq!(
        table.stop,
        ChainStop::Truncated { remaining: 3 },
        "不足 {CHUNK_HEADER_BYTES} 字节的头部不能猜 major/minor"
    );
}

#[test]
fn a_pathological_chain_hits_the_guard_instead_of_running_forever() {
    // 每块 16 字节的自续链：没有上限就会一直走（受文件长度限制，但块数仍可上千）
    let blocks = MAX_CHUNK_GUARD + 10;
    let data = build_chunk(1, 0, CHUNK_HEADER_BYTES as u64, 0x00).repeat(blocks);
    let table = walk(&data);
    assert_eq!(table.chunk_count(), MAX_CHUNK_GUARD);
    assert_eq!(table.stop, ChainStop::GuardExceeded);
}

#[test]
fn mixed_generations_in_one_file_are_reported_as_mixed() {
    let mut data = build_chunk(2, 1, 64, 0x00);
    data.extend(build_chunk(0, 9, 64, 0x00));
    let table = walk(&data);
    assert_eq!(table.chunk_count(), 2);
    assert_eq!(
        table.format_verdict(),
        JfrFormatVerdict::Mixed {
            first: JfrFormat::V2,
            second: JfrFormat::V0
        }
    );
    assert!(
        !table.format_verdict().is_decodable(),
        "混代文件不得用第一块代表全档放行"
    );
    assert!(table
        .handoff_notes()
        .iter()
        .any(|note| note.contains("分块判")));
}

#[test]
fn type_ids_are_keyed_by_chunk_and_id() {
    // 铁律 D3：同一 type id 在两个块里是**两个**类型
    let mut data = build_chunk(1, 0, 64, 0x00);
    data.extend(build_chunk(1, 0, 64, 0x00));
    let table = walk(&data);
    assert_eq!(table.chunk_count(), 2);
    let first = table.type_key(0, 114).expect("块 0 在表内");
    let second = table.type_key(1, 114).expect("块 1 在表内");
    assert_ne!(first, second);
    assert_eq!(first.label(), "chunk0/type 114");
    assert_eq!(second.label(), "chunk1/type 114");
    let set: BTreeSet<TypeIdKey> = [first, second].into_iter().collect();
    assert_eq!(set.len(), 2, "(chunk, id) 复合键必须留住两条");
    // 只按 id 去重就会塌成一条——这正是 D3 要防的事
    let ids: BTreeSet<u64> = [first, second].iter().map(|key| key.type_id).collect();
    assert_eq!(ids.len(), 1);
}

#[test]
fn a_type_key_outside_the_chunk_table_is_refused() {
    let table = walk(&build_chunk(1, 0, 64, 0x00));
    let error = table.type_key(1, 114).expect_err("只有一块时下标 1 越界");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.summary().contains("越界"), "{}", error.summary());
}

// ───────────────────────────── 门控与臂差 ─────────────────────────────

#[test]
fn the_gate_is_read_from_the_measured_text_and_not_from_the_version() {
    let reply = JcmdReply {
        statement: "JFR.check".to_string(),
        exit_code: Some(0),
        stdout: format!("4191:\n{JDK8_GATED}\n"),
        stderr_tail: String::new(),
        elapsed_ms: 466,
    };
    let outcome = reply.outcome();
    let gate = CommercialGate::from_check_reply(&outcome, &reply);
    assert_eq!(
        gate,
        CommercialGate::Gated {
            unlock_hint: "VM.unlock_commercial_features"
        }
    );
    assert!(gate.blocks_recording());
    assert!(gate.must_probe_first());
    // 同一条 rc=0 的正文在 classify 里是**拒绝**，不是成功
    assert!(matches!(outcome, JcmdOutcome::Rejected { .. }));
}

#[test]
fn a_missing_jfr_command_family_is_not_present_rather_than_gated() {
    let reply = JcmdReply {
        statement: "JFR.check".to_string(),
        exit_code: Some(1),
        stdout: format!("9999:\n{JDK8_NO_CONFIGURE}\n"),
        stderr_tail: String::new(),
        elapsed_ms: 300,
    };
    let outcome = reply.outcome();
    assert_eq!(outcome, JcmdOutcome::CommandUnknown);
    assert_eq!(
        CommercialGate::from_check_reply(&outcome, &reply),
        CommercialGate::NotPresent
    );
    assert!(!CommercialGate::NotPresent.must_probe_first());
}

#[test]
fn a_reply_explained_by_the_gate_is_not_reported_as_unparsable() {
    let mut item = controller(vec![ok(JDK8_GATED)]);
    let snapshot = item
        .status(OperationSource::User)
        .expect("rc=0 的 check 不是错误");
    assert_eq!(snapshot.entries.len(), 0);
    assert!(
        !snapshot.unparsed,
        "门控提示是可解释的正文：{}",
        snapshot.body
    );
    assert_eq!(
        item.gate(),
        CommercialGate::Gated {
            unlock_hint: "VM.unlock_commercial_features"
        }
    );
    assert!(item
        .disclosures()
        .iter()
        .any(|note| note.contains("商业门控")));
}

#[test]
fn option_support_is_three_valued_because_unprobed_is_not_unsupported() {
    let mut arm = JfrArmProfile::new(CommercialGate::NotPresent);
    assert_eq!(arm.option_supported("filename"), None, "未探测 ≠ 不支持");
    assert!(arm.unprobed_note().is_some());
    arm.note_rejected("filename", JDK21_BAD_CONFIGURE);
    assert_eq!(arm.option_supported("filename"), Some(false));
    assert!(arm.unprobed_note().is_none());
    arm.note_accepted("settings", JDK21_STARTED_SUBSTITUTED);
    assert_eq!(arm.option_supported("settings"), Some(true));
}

// ───────────────────────────── §4.2 八操作与 §4.3 六约束 ─────────────────────────────

#[test]
fn the_eight_spec_operations_map_to_jcmd_or_declare_absence() {
    assert_eq!(RecordingOperation::ALL.len(), 8);
    let mapped: Vec<&str> = RecordingOperation::ALL
        .iter()
        .map(|operation| operation.jcmd_command().unwrap_or("<无等价命令>"))
        .collect();
    assert_eq!(
        mapped,
        vec![
            "<无等价命令>",
            "JFR.configure",
            "JFR.start",
            "JFR.stop",
            "JFR.dump",
            "<无等价命令>",
            "JFR.check",
            "<无等价命令>"
        ]
    );
    // 三个缺席必须各有一句可进报告的说明，且不得为空
    for operation in [
        RecordingOperation::Create,
        RecordingOperation::Close,
        RecordingOperation::GetMetadata,
    ] {
        let note = operation
            .absence_note()
            .unwrap_or_else(|| panic!("{operation:?} 的缺席没有说明"));
        assert!(note.contains("JPA-03-003 §4.2"), "{note}");
    }
    for operation in RecordingOperation::ALL {
        assert!(
            !operation.implemented_by().is_empty(),
            "{operation:?} 没有接线的实现函数"
        );
    }
    assert_eq!(RecordingOperation::Start.label(), "Start Recording");
    assert_eq!(
        RecordingOperation::GetMetadata.label(),
        "Get Recording Metadata"
    );
}

#[test]
fn the_six_impact_constraints_are_the_spec_list_with_named_predicates() {
    assert_eq!(ImpactConstraint::ALL.len(), 6);
    assert_eq!(
        ImpactConstraint::HighFrequencyLockContention.label(),
        "开启高频锁竞争事件"
    );
    let mut plan = fake_plan_for_test(PlatformTemplate::MemoryAnalysis);
    assert!(!ImpactConstraint::HighFrequencyLockContention.hits(&plan));
    plan.enabled_events.push("jdk.JavaMonitorEnter".to_string());
    assert!(ImpactConstraint::HighFrequencyLockContention.hits(&plan));
    plan.enabled_events
        .push("jdk.ObjectAllocationSample".to_string());
    assert!(ImpactConstraint::HighFrequencyAllocation.hits(&plan));
    plan.stack_trace = StackTraceSetting::All;
    assert!(ImpactConstraint::HighFrequencyStackTrace.hits(&plan));
    plan.max_size = None;
    plan.duration = None;
    assert!(!ImpactConstraint::ExtendedDuration.hits(&plan));
    assert!(!ImpactConstraint::ContinuousLargeOutput.hits(&plan));
}

#[test]
fn the_plan_impact_names_which_constraints_hit_and_never_claim_zero_pause() {
    let plan = fake_plan_for_test(PlatformTemplate::FullDiagnostic);
    let impact = impact_of_plan(&plan);
    assert!(impact.is_evaluated());
    // §4.3 末句要求受 JPA-05 约束 ⇒ 不得替目标担保「不会停」
    assert_eq!(impact.may_pause_target, Some(true));
    let notes = impact.notes.expect("影响说明不得留空");
    assert!(notes.contains("命中 §4.3 约束"), "{notes}");
    assert!(notes.contains("启动高事件量 Recording"), "{notes}");
    let light = impact_of_plan(&fake_plan_for_test(PlatformTemplate::LowOverhead));
    assert_eq!(light.severity, jpa_domain::diagnostic::ImpactSeverity::Low);
    assert!(light
        .notes
        .as_deref()
        .expect("未命中也要写依据")
        .contains("均未命中"));
}

// ───────────────────────────── 控制器流程 ─────────────────────────────

#[test]
fn a_gated_target_is_not_sent_a_start_command() {
    // 反证：门控挡住时必须**零命令**地失败（白跑一次 attach 还会把「我们没授权」混进
    // 「目标没开」）
    let mut item = controller(vec![ok(JDK8_GATED)]);
    item.status(OperationSource::User).expect("探测门控");
    let before = item.transport.calls().len();
    let error = item
        .start(
            &fake_plan_for_test(PlatformTemplate::Default),
            &[],
            OperationSource::User,
        )
        .expect_err("门控未开不得启动");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("unlock_hint")
            .map(String::as_str),
        Some("VM.unlock_commercial_features")
    );
    assert_eq!(
        item.transport.calls().len(),
        before,
        "门控挡住后不得再发 JFR.start"
    );
    assert_eq!(item.state(), RecordingState::Created);
}

#[test]
fn start_adopts_the_started_id_and_advances_to_running() {
    let mut item = controller(vec![ok(JDK21_IDLE), ok(JDK21_STARTED_SUBSTITUTED)]);
    item.status(OperationSource::User).expect("空闲态 check");
    let outcome = item
        .start(
            &fake_plan_for_test(PlatformTemplate::CpuAnalysis),
            &["settings", "duration", "maxsize"],
            OperationSource::Task,
        )
        .expect("start 成功");
    assert_eq!(outcome.result.effect, OperationEffect::Applied);
    assert_eq!(item.state(), RecordingState::Running);
    assert_eq!(outcome.identity.recording_id, Some(1));
    assert_eq!(outcome.identity.name.as_deref(), Some("jpa-c"));
    assert_eq!(
        item.transport.calls()[1],
        "JFR.start name=jpa-c settings=profile duration=60s maxsize=64m"
    );
    // JDK 补默认上限必须被当成违规披露（不是「已配置」）
    assert!(matches!(
        outcome.notice,
        super::StartNotice::JdkSubstituted { .. }
    ));
    assert!(item
        .disclosures()
        .iter()
        .any(|note| note.contains("§7.4.6") || note.contains("替用户补")));
    // 折叠披露：Create/Configure 没有独立命令
    assert!(item.disclosures().iter().any(|note| note.contains("折叠")));
    let history: Vec<RecordingState> = item
        .machine()
        .history()
        .iter()
        .map(|change| change.to)
        .collect();
    assert_eq!(
        history,
        vec![
            RecordingState::Created,
            RecordingState::Configured,
            RecordingState::Running
        ],
        "jcmd 把 Create/Configure/Start 折叠成一条命令，而 §4.1 没有 CREATED → RUNNING 的边 ⇒ 必须补记 CONFIGURED"
    );
    assert!(
        item.machine()
            .history()
            .iter()
            .any(|change| change.to == RecordingState::Configured
                && change.evidence.contains("折叠")),
        "补记的那次迁移必须写明来源是折叠，否则审计上读成「真的配过」"
    );
}

#[test]
fn unsupported_options_are_dropped_with_a_disclosure_and_not_silently() {
    let mut item = controller(vec![ok(JDK8_STARTED_UNBOUNDED)]);
    let outcome = item
        .start(
            &fake_plan_for_test(PlatformTemplate::MemoryAnalysis),
            &["settings", "name"],
            OperationSource::User,
        )
        .expect("start 本身成功");
    assert!(outcome
        .result
        .disclosures
        .iter()
        .any(|note| note.contains("已丢弃并披露")
            && note.contains("duration")
            && note.contains("maxsize")));
    assert!(
        !outcome
            .result
            .statement
            .as_deref()
            .unwrap()
            .contains("duration"),
        "被丢弃的项不得出现在语句里"
    );
    // 8 臂的无界回显也必须披露
    assert!(item
        .disclosures()
        .iter()
        .any(|note| note.contains("No limit (duration/maxsize/maxage) in use.")));
}

#[test]
fn a_jvm_without_the_jfr_command_family_yields_unsupported_with_the_real_reason() {
    // 计划 Test Plan「JDK 8 臂出 UNSUPPORTED + 原因串」的实证形态：8u202 有 JFR，
    // 真正的 UNSUPPORTED 臂是**命令族不存在**那一类（见 D-169 的改判）
    let mut item = controller(vec![fail(JDK8_NO_CONFIGURE)]);
    let error = item
        .status(OperationSource::User)
        .expect_err("命令族不存在必须报错");
    assert_eq!(error.kind(), ErrorKind::UnsupportedVersion);
    assert!(
        error.summary().contains("Unknown diagnostic command"),
        "{}",
        error.summary()
    );
    assert_eq!(item.gate(), CommercialGate::NotPresent);
    assert_eq!(item.state(), RecordingState::Created);
}

#[test]
fn configure_on_the_eight_arm_is_a_channel_gap_not_a_rejected_argument() {
    let mut item = controller(vec![fail(JDK8_NO_CONFIGURE)]);
    let result = item
        .configure(&[("filename", "/tmp/x.jfr")], OperationSource::User)
        .expect("configure 缺席不是错误，是披露")
        .expect("有结果");
    assert_eq!(
        result.effect,
        OperationEffect::Skipped {
            reason: "CHANNEL_GAP"
        }
    );
    assert!(result
        .disclosures
        .iter()
        .any(|note| note.contains("CONFIGURED 态不可达")));
    assert_eq!(item.arm().configure_available, Some(false));
    assert_eq!(item.state(), RecordingState::Created);
}

#[test]
fn configure_on_the_21_arm_records_an_arm_gap_for_the_rejected_option() {
    let mut item = controller(vec![fail(JDK21_BAD_CONFIGURE)]);
    let result = item
        .configure(&[("filename", "/tmp/x.jfr")], OperationSource::User)
        .expect("参数被拒不是错误")
        .expect("有结果");
    assert_eq!(result.effect, OperationEffect::Rejected);
    assert!(result
        .disclosures
        .iter()
        .any(|note| note.contains("ARM_GAP") && note.contains("不等于命令不存在")));
    assert_eq!(item.arm().option_supported("filename"), Some(false));
    assert_eq!(item.state(), RecordingState::Created, "配置没做成不改状态");
}

#[test]
fn dump_requires_an_absolute_path_inside_the_allowed_root() {
    let mut item = controller(Vec::new());
    let error = item
        .dump(
            Path::new("out.jfr"),
            None,
            None,
            None,
            None,
            OperationSource::User,
        )
        .expect_err("相对路径会在目标 CWD 里解析");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.summary().contains("绝对路径"), "{}", error.summary());

    let error = item
        .dump(
            &abs("/tmp/elsewhere/x.jfr"),
            Some(&abs("/tmp/session")),
            None,
            None,
            None,
            OperationSource::User,
        )
        .expect_err("越出会话目录即拒");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("allowed_root")
            .map(String::as_str),
        // 被测代码写进诊断的是 `root.display()`，期望值必须同源构造。
        Some(abs_text("/tmp/session").as_str())
    );
    assert!(item.transport.calls().is_empty(), "校验失败不得发命令");
}

#[test]
fn dump_needs_a_known_name_before_it_can_select_the_recording() {
    let mut item = controller(Vec::new());
    // 手工造一个只有编号的身份
    item.machine.identity.name = None;
    item.machine.identity.recording_id = Some(9);
    let error = item
        .dump(
            &abs("/tmp/session/x.jfr"),
            None,
            None,
            None,
            None,
            OperationSource::User,
        )
        .expect_err("jcmd 的 JFR.dump 按 name 选择");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(item.transport.calls().is_empty());
}

#[test]
fn a_measured_dump_reply_becomes_a_receipt_with_size_and_time_range() {
    let mut item = controller(vec![
        ok(JDK21_STARTED_SUBSTITUTED),
        ok(JDK21_DUMPED),
        ok(JDK21_DUMPED),
    ]);
    let plan = fake_plan_for_test(PlatformTemplate::CpuAnalysis);
    item.start(
        &plan,
        &["settings", "duration", "maxsize"],
        OperationSource::Task,
    )
    .expect("启动");
    let receipt = item
        .dump(
            &abs("/tmp/session/dump-jdk21.jfr"),
            Some(&abs("/tmp/session")),
            Some(360_030),
            Some("e3".repeat(32)),
            Some(ArtifactPermissions::from_mode(0o100_644)),
            OperationSource::Task,
        )
        .expect("dump 成功");
    assert_eq!(receipt.declared_size_text.as_deref(), Some("351.6 kB"));
    assert_eq!(receipt.declared_bytes, Some(360_038));
    // 实测：回显 351.6 kB 对应文件 360_030 B，差 8 字节（< 1 KiB，JDK 的 kB 是 1024 进制）
    // ⇒ 落在 VOLUME_TOLERANCE_BYTES 内，必须判 Verified 而不是虚报不一致。
    assert_eq!(receipt.completeness, ArtifactCompleteness::Verified);
    assert!(receipt.completeness.is_complete());
    // 反证：把实测换成差 2038 字节就必须掉出容差，且披露里带上两侧数字（不能只说“不符”）
    let mut probe = controller(vec![ok(JDK21_STARTED_SUBSTITUTED), ok(JDK21_DUMPED)]);
    probe
        .start(
            &fake_plan_for_test(PlatformTemplate::CpuAnalysis),
            &["settings", "duration", "maxsize"],
            OperationSource::Task,
        )
        .expect("启动");
    let over = probe
        .dump(
            &abs("/tmp/session/dump-jdk21.jfr"),
            Some(&abs("/tmp/session")),
            Some(358_000),
            Some("e3".repeat(32)),
            None,
            OperationSource::Task,
        )
        .expect("dump");
    assert_eq!(
        over.completeness,
        ArtifactCompleteness::SizeMismatch {
            declared: 360_038,
            actual: 358_000,
            delta: 2_038
        }
    );
    assert!(!over.completeness.is_complete());
    assert!(
        over.disclosures()
            .iter()
            .any(|note| note.contains("差 2038")),
        "超容差时必须把差值写到披露里：{:?}",
        over.disclosures()
    );
    assert!(receipt.has_time_range(), "§8.5 的时间范围必须被记录");
    let notes = receipt.disclosures();
    assert!(notes.iter().any(|note| note.contains("0644")), "{notes:?}");
    let artifact = receipt.to_artifact();
    assert_eq!(
        artifact.kind,
        jpa_collector_core::contract::ArtifactKind::JfrRecording
    );
    assert_eq!(artifact.size.map(|size| size.as_bytes()), Some(360_030));
    assert_eq!(item.state(), RecordingState::Dumped);
}

#[test]
fn a_dump_from_a_running_recording_passes_through_stopped_because_the_graph_says_so() {
    // 实测两臂都能在 RUNNING 时 dump，而 §4.1 只给了 STOPPED → DUMPED 一条入边：
    // 私自加边等于改规范状态图，所以这里必须出现两条历史记录
    let mut item = controller(vec![
        ok(JDK8_STARTED_UNBOUNDED),
        ok(JDK8_DUMPED),
        ok(JDK8_DUMPED),
    ]);
    item.start(
        &fake_plan_for_test(PlatformTemplate::GcAnalysis),
        &["settings"],
        OperationSource::User,
    )
    .expect("启动");
    item.dump(
        &abs("/tmp/dump-jdk8.jfr"),
        None,
        Some(395_864),
        Some("ab".repeat(32)),
        Some(ArtifactPermissions::from_mode(0o100_644)),
        OperationSource::User,
    )
    .expect("dump");
    let states: Vec<RecordingState> = item
        .machine()
        .history()
        .iter()
        .map(|change| change.to)
        .collect();
    assert_eq!(
        states,
        vec![
            RecordingState::Created,
            RecordingState::Configured,
            RecordingState::Running,
            RecordingState::Stopped,
            RecordingState::Dumped,
        ]
    );
}

#[test]
fn a_dump_refused_by_the_target_is_an_error_and_not_a_receipt() {
    let mut item = controller(vec![
        ok(JDK8_STARTED_UNBOUNDED),
        ok(COULD_NOT_FIND),
        ok(COULD_NOT_FIND),
    ]);
    item.start(
        &fake_plan_for_test(PlatformTemplate::GcAnalysis),
        &["settings"],
        OperationSource::User,
    )
    .expect("启动");
    let error = item
        .dump(
            &abs("/tmp/late.jfr"),
            None,
            None,
            None,
            None,
            OperationSource::User,
        )
        .expect_err("rc=0 的 Could not find recording 仍是失败");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(
        error.summary().contains("Could not find recording"),
        "{}",
        error.summary()
    );
    assert_eq!(
        item.state(),
        RecordingState::Running,
        "失败的 dump 不改状态"
    );
}

#[test]
fn stop_rechecks_and_reports_the_remaining_same_name_recordings() {
    // 实测：两条同名录制，两次 stop 都回成功 → 只看回显会以为停干净了
    let two = "Recording 1: name=jpa-c maxsize=250.0MB (running)\nRecording 2: name=jpa-c maxsize=250.0MB (running)";
    let mut item = controller(vec![
        ok(two),
        ok(STOPPED_AGAIN),
        ok(two),
        ok(two),
        ok(STOPPED_AGAIN),
    ]);
    item.status(OperationSource::User).expect("两条同名");
    item.machine
        .transition(RecordingState::Running, OperationSource::User, "start 过")
        .or_else(|_| {
            item.machine
                .transition(RecordingState::Configured, OperationSource::User, "")
                .and_then(|()| {
                    item.machine.transition(
                        RecordingState::Running,
                        OperationSource::User,
                        "start 过",
                    )
                })
        })
        .expect("推进到 RUNNING");
    let result = item.stop(OperationSource::User).expect("stop");
    assert_eq!(result.effect, OperationEffect::Applied);
    assert_eq!(item.state(), RecordingState::Stopped);
    assert!(
        result
            .disclosures
            .iter()
            .any(|note| note.contains("仍有 2 条") && note.contains("[1, 2]")),
        "{:?}",
        result.disclosures
    );
    assert_eq!(
        item.transport.calls(),
        vec![
            "JFR.check".to_string(),
            "JFR.stop name=jpa-c".to_string(),
            "JFR.check".to_string()
        ],
        "stop 之后必须复查"
    );
}

#[test]
fn close_is_never_reported_as_applied() {
    let mut item = controller(Vec::new());
    let result = item.close();
    assert!(matches!(result.effect, OperationEffect::Skipped { .. }));
    assert!(!result.effect.touched_target());
    assert!(result.statement.is_none(), "没有等价命令就不该有语句");
    assert!(result
        .disclosures
        .iter()
        .any(|note| note.contains("CLOSED") || note.contains("无独立命令")));
}

#[test]
fn metadata_marks_unavailable_fields_absent_rather_than_zero() {
    let mut item = controller(vec![ok(JDK21_RUNNING)]);
    item.status(OperationSource::User).expect("check");
    let metadata = item.metadata();
    assert!(metadata.name.is_present());
    assert_eq!(metadata.recording_id.value(), Some(&1));
    assert_eq!(
        metadata
            .limits
            .value()
            .and_then(|limits| limits.get("maxsize"))
            .map(String::as_str),
        Some("250.0MB")
    );
    // 事件族清单在 jcmd 上拿不到：必须是 ABSENT(NotDelivered) 而不是空表
    assert!(!metadata.event_families.is_present());
    assert!(matches!(
        metadata.event_families,
        FieldValue::Absent(Absence::NotDelivered, _)
    ));
    assert!(metadata
        .notes
        .iter()
        .any(|note| note.contains("Get Recording Metadata")));
}

#[test]
fn metadata_from_an_empty_check_reports_every_field_absent() {
    let mut item = controller(vec![ok(JDK21_IDLE)]);
    item.status(OperationSource::User).expect("空态 check");
    let metadata = item.metadata();
    assert!(metadata.limits.value().is_none());
    assert!(metadata
        .notes
        .iter()
        .any(|note| note.contains("空态 check")));
}

#[test]
fn a_running_recording_that_vanished_from_check_is_noted_as_target_exit() {
    let mut item = controller(vec![
        ok(JDK21_STARTED_SUBSTITUTED),
        ok(JDK21_IDLE),
        ok(JDK21_IDLE),
    ]);
    item.start(
        &fake_plan_for_test(PlatformTemplate::GcAnalysis),
        &["settings", "duration", "maxsize"],
        OperationSource::User,
    )
    .expect("启动");
    assert_eq!(item.state(), RecordingState::Running);
    item.status(OperationSource::PolicyAutomation)
        .expect("再查");
    assert_eq!(item.state(), RecordingState::Stopped);
    let auto = item
        .machine()
        .auto_end()
        .expect("§4.4 末句：自动结束必须记触发原因");
    assert_eq!(auto.reason, AutoEndReason::TargetExit);
    assert!(auto.reason_is_recorded());
    assert!(item
        .disclosures()
        .iter()
        .any(|note| note.contains("推断而非观测") || note.contains("JVM 退出")));
}

#[test]
fn unlock_is_only_requested_when_a_gate_is_actually_blocking() {
    // 21 臂上没有该命令：发一次就是白跑一趟 attach 并留下一条假失败
    let mut item = controller(vec![ok(JDK21_IDLE)]);
    item.status(OperationSource::User).expect("探测");
    let result = item
        .request_commercial_unlock(OperationSource::User)
        .expect("未阻塞时返回 Skipped 而不是错误");
    assert!(matches!(result.effect, OperationEffect::Skipped { .. }));
    assert!(result.statement.is_none());
    assert_eq!(item.transport.calls(), vec!["JFR.check".to_string()]);
}

#[test]
fn an_explicitly_authorized_unlock_flips_the_gate_on_the_measured_reply() {
    let mut item = controller(vec![
        ok(JDK8_GATED),
        ok("Commercial Features now unlocked."),
        ok(JDK8_RUNNING),
    ]);
    item.status(OperationSource::User).expect("门控挡住");
    let result = item
        .request_commercial_unlock(OperationSource::User)
        .expect("已授权");
    assert_eq!(result.effect, OperationEffect::Applied);
    assert_eq!(item.gate(), CommercialGate::Unlocked);
    assert_eq!(item.arm().gate, CommercialGate::Unlocked);
    let snapshot = item.status(OperationSource::User).expect("解锁后可读条目");
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(snapshot.entries[0].name.as_deref(), Some("jpa-c"));
}

#[test]
fn start_after_an_unmeasured_gate_still_uses_the_eight_arm_shape() {
    let mut item = controller(vec![
        ok(JDK8_STARTED_UNBOUNDED),
        ok(JDK8_DUMPED),
        ok(JDK8_DUMPED),
    ]);
    let outcome = item
        .start(
            &fake_plan_for_test(PlatformTemplate::LowOverhead),
            &["settings", "duration", "maxsize"],
            OperationSource::User,
        )
        .expect("8 臂 start 可用（实测）");
    assert_eq!(outcome.identity.recording_id, Some(4));
    assert!(outcome
        .result
        .statement
        .as_deref()
        .expect("有语句")
        .contains("settings=default"));
    let receipt = item
        .dump(
            &abs("/tmp/dump-jdk8.jfr"),
            None,
            Some(395_864),
            Some("87dfbd63c1e7".to_string()),
            None,
            OperationSource::User,
        )
        .expect("8 臂 dump 可用");
    // 8 臂的产物是 0.9 代际：登记段必须把它交给上层判 UNSUPPORTED
    assert!(JfrFormat::V0.disclosure().is_some());
    assert_eq!(
        receipt.completeness,
        ArtifactCompleteness::Verified,
        "回显 386.6 kB ↔ 实测 395864 在舍入容差内"
    );
    assert!(receipt
        .disclosures()
        .iter()
        .any(|note| note.contains("权限位")));
}

// ───────────────────────────── 能力探针 ─────────────────────────────

#[test]
fn the_control_probe_reports_disabled_by_target_only_for_a_real_gate() {
    let reply = JcmdReply {
        statement: "JFR.check".to_string(),
        exit_code: Some(0),
        stdout: format!("4191:\n{JDK8_GATED}\n"),
        stderr_tail: String::new(),
        elapsed_ms: 466,
    };
    let entry = probe_jfr_control(&reply.outcome(), &reply, "jcmd JFR.check");
    assert_eq!(
        entry.kind,
        jpa_domain::capability::CapabilityKind::JfrControl
    );
    assert_eq!(
        entry.state,
        jpa_domain::capability::CapabilityState::Unavailable
    );
    assert_eq!(
        entry.reason,
        Some(jpa_domain::capability::UnavailableReason::DisabledByTarget)
    );
    assert_eq!(
        entry.source,
        jpa_domain::capability::CapabilityProbeSource::Jcmd
    );
    assert!(!entry.support_grade().label().is_empty());
    // 门控挡住是「被禁用」而不是「结构性不支持」：投影不得落在 UNSUPPORTED
    assert_ne!(
        entry.support_grade(),
        jpa_domain::capability::SupportGrade::Unsupported
    );
}

#[test]
fn the_control_probe_reports_observed_for_an_empty_but_healthy_check() {
    let reply = JcmdReply {
        statement: "JFR.check".to_string(),
        exit_code: Some(0),
        stdout: format!("1852:\n{JDK21_IDLE}\n"),
        stderr_tail: String::new(),
        elapsed_ms: 300,
    };
    let entry = probe_jfr_control(&reply.outcome(), &reply, "jcmd JFR.check");
    assert_eq!(
        entry.state,
        jpa_domain::capability::CapabilityState::Observed
    );
    assert_eq!(entry.reason, None);
    assert!(entry.evidence.contains("No available recordings"));
}

#[test]
fn the_stream_probe_marks_a_0_9_artifact_unsupported_with_the_real_reason() {
    let mut data = build_chunk(0, 9, 171_866, 0x00);
    data.extend_from_slice(&vec![0u8; 395_864 - 171_866]);
    let table = walk(&data);
    let entry = probe_jfr_stream(&table, "chunk 头 16 字节 + jfr summary");
    assert_eq!(
        entry.kind,
        jpa_domain::capability::CapabilityKind::JfrStream
    );
    assert_eq!(
        entry.state,
        jpa_domain::capability::CapabilityState::Unavailable
    );
    assert_eq!(
        entry.reason,
        Some(jpa_domain::capability::UnavailableReason::NotSupportedOnPlatform)
    );
    assert!(entry.evidence.contains("0.x"), "{}", entry.evidence);
    assert_eq!(
        entry.report_label(),
        jpa_domain::capability::CapabilityReportLabel::Unsupported
    );
}

#[test]
fn the_stream_probe_observes_a_decodable_generation_without_overclaiming() {
    let table = walk(&build_chunk(2, 1, 360_030, 0x00));
    let entry = probe_jfr_stream(&table, "chunk 头 16 字节");
    assert_eq!(
        entry.state,
        jpa_domain::capability::CapabilityState::Observed
    );
    assert!(
        entry.evidence.contains("parser-jfr"),
        "可读性只是预判，最终由解码层判：{}",
        entry.evidence
    );
}

#[test]
fn an_empty_chunk_table_is_a_probe_failure_rather_than_unsupported() {
    let table = walk(b"not a jfr file at all");
    assert_eq!(table.format_verdict(), JfrFormatVerdict::Empty);
    let entry = probe_jfr_stream(&table, "chunk 头 16 字节");
    assert_eq!(
        entry.reason,
        Some(jpa_domain::capability::UnavailableReason::ProbeFailed),
        "读不到头部是探针失败，不能写成「该 JDK 不支持」"
    );
}

#[test]
fn the_chunk_table_handoff_always_states_the_boundary_rule() {
    let table = walk(&build_chunk(1, 0, 64, 0x00));
    let notes = table.handoff_notes();
    assert!(notes
        .iter()
        .any(|note| note.contains("file_size=64") && note.contains("trailing=0")));
    assert!(notes.iter().any(|note| note.contains("格式代际 1.x")));
}

#[test]
fn a_dump_receipt_without_a_permission_note_still_says_so() {
    let receipt = DumpReceipt {
        identity: RecordingIdentity::resolved(Some("jpa-c".to_string()), Some(1)),
        declared_size_text: None,
        declared_bytes: None,
        actual_bytes: Some(1),
        sha256: Some("x".to_string()),
        path: PathBuf::from("/tmp/x.jfr"),
        recorded_from: None,
        recorded_to: jpa_kernel::Timestamp::now(),
        permissions: None,
        completeness: ArtifactCompleteness::Verified,
        channel: super::DumpChannel::JcmdDump,
    };
    let notes = receipt.disclosures();
    assert!(
        notes.iter().any(|note| note.contains("权限位")),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|note| note.contains("时间范围")),
        "{notes:?}"
    );
    assert!(!receipt.has_time_range());
}

#[test]
fn the_settings_grades_and_templates_stay_wired_into_the_plan() {
    // recording.rs 的 impact_of_plan 依赖模板档位：这里做一次端到端的钉子，
    // 防止有人把 O0~O4 的顺序改了而 §4.3 判定还按旧序写
    assert!(OverheadGrade::O1 < OverheadGrade::O4);
    assert_eq!(PlatformTemplate::FullDiagnostic.grade(), OverheadGrade::O4);
    assert_eq!(
        PlatformTemplate::LowOverhead.settings_source(),
        SettingsSource::Default
    );
    let plan = fake_plan_for_test(PlatformTemplate::FullDiagnostic);
    assert!(plan.production, "生产环境默认开，让 §7.4.7 的门真正生效");
}
