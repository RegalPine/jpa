//! `heap_dump.rs` 的用例：断言字面量一律取自 POC-14 G 臂真机原文
//! （`poc/reports/data/POC-14-G-arm-{jdk21,jdk8}.txt`）。落点路径写成中性形态
//! （`/srv/jpa/…`）：证据文件里该路径已被脱敏成 `$HOME/…`，而登记段**拒相对路径**，
//! 故不能照抄脱敏后的样子。
//!
//! 两类路径要分开看：**回显正文**里的 `/srv/jpa/…` 是取证对照，原样保留；
//! **送进 [`assess`] 的请求落点**要过 `Path::is_absolute()`，必须经
//! [`crate::test_paths::abs`] 变成本机绝对形态（该判据在 Windows 上要求盘符前缀）。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use jpa_collector_core::budget::OnlineBudget;
use jpa_domain::diagnostic::{AuthorizationRef, ImpactSeverity, TargetImpact};
use jpa_kernel::{ErrorKind, JpaError};

use crate::command::JcmdReply;
use crate::heap_dump::*;
use crate::recording::RecordingTransport;
use crate::test_paths::{abs, abs_text};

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

/// 假 `jcmd`：`calls` 是「未过评估就不得发包」这条反证的唯一抓手。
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
        Ok(JcmdReply {
            statement: statement.to_string(),
            exit_code: next.exit,
            stdout: format!("{pid}:\n{}\n", next.stdout),
            stderr_tail: String::new(),
            elapsed_ms: 113,
        })
    }
}

// 以下四条正文逐字取自 POC-14 G 臂（pid 与路径除外的文本未改动）。

/// 21 臂默认 dump 成功（两行：路径 + 体积）。
const JDK21_CREATED: &str = "Dumping heap to /srv/jpa/run/heap-jdk21.hprof ...\n\
                            Heap dump file created [4205500 bytes in 0.009 secs]";
/// 21 臂 `-overwrite` 成功（实测 stat 与回显都是 4206297）。
const JDK21_OVERWRITTEN: &str = "Dumping heap to /srv/jpa/run/heap-jdk21.hprof ...\n\
                                 Heap dump file created [4206297 bytes in 0.007 secs]";
/// 21 臂 `-all` 成功。
const JDK21_ALL: &str = "Dumping heap to /srv/jpa/run/heap-jdk21-all.hprof ...\n\
                         Heap dump file created [5081685 bytes in 0.006 secs]";
/// 21 臂 `-gz=1` 成功（产物实际是 gzip，见登记段）。
const JDK21_GZIP: &str = "Dumping heap to /srv/jpa/run/heap-jdk21.gz.hprof ...\n\
                          Heap dump file created [1374641 bytes in 0.038 secs]";
/// 21 臂：目标已存在（**rc=0**）。
const JDK21_FILE_EXISTS: &str = "Dumping heap to /srv/jpa/run/heap-jdk21.hprof ...\n\
                                 Unable to create /srv/jpa/run/heap-jdk21.hprof: File exists";
/// 21 臂：父目录不存在（**rc=0**，拒绝原因在第二行）。
const JDK21_NO_DIRECTORY: &str = "Dumping heap to /srv/jpa/run/nodir/heap.hprof ...\n\
                                  Unable to create /srv/jpa/run/nodir/heap.hprof: No such file or directory";
/// 21 臂：缺 filename（rc=1）。
const JDK21_MISSING_ARGUMENT: &str =
    "java.lang.IllegalArgumentException: The argument 'filename' is mandatory.";
/// 8 臂默认 dump 成功：**只有一行，既无路径也无字节数**。
const JDK8_CREATED: &str = "Heap dump file created";
/// 8 臂：目标已存在（rc=0，裸文本）。
const JDK8_FILE_EXISTS: &str = "File exists";
/// 8 臂：父目录不存在（rc=0，裸文本）。
const JDK8_NO_DIRECTORY: &str = "No such file or directory";
/// 8 臂：`-overwrite` / `-gz=1` 都走这条（rc=1，把整个路径当成未知参数名回显）。
const JDK8_UNKNOWN_ARGUMENT: &str =
    "java.lang.IllegalArgumentException: Unknown argument '/srv/jpa' in diagnostic command.";

/// 8u202 产物头 32 字节（`JAVA PROFILE 1.0.1`）。
const JDK8_HPROF_HEAD: &str = "4a4156412050524f46494c4520312e302e310000000008000001a2417c6b7c01";
/// JDK 21 产物头 32 字节（`JAVA PROFILE 1.0.2`）。
const JDK21_HPROF_HEAD: &str = "4a4156412050524f46494c4520312e302e320000000008000001a2417af17001";
/// `-gz=1` 产物头 16 字节（gzip 魔数，扩展名仍是 `.hprof`）。
const JDK21_GZIP_HEAD: &str = "1f8b08100000000004004850524f4620";

fn hex_bytes(text: &str) -> Vec<u8> {
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert_eq!(compact.len() % 2, 0, "hex 串长度必须为偶数");
    compact
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("hex 串"), 16).expect("hex 字节")
        })
        .collect()
}

const MIB: u64 = 1024 * 1024;

/// 会话额度可控的预算（`/tmp` 恒存在，磁盘项才不会被 statvfs 失败掩盖）。
fn budget(session_disk_mib: u64) -> OnlineBudget {
    OnlineBudget::online_default(session_disk_mib * MIB)
}

fn granted_ref() -> AuthorizationRef {
    AuthorizationRef {
        token_ref: Some("tok-7712".to_string()),
        approval_ref: Some("apr-7712".to_string()),
        policy_version: Some("policy-3".to_string()),
    }
}

/// 已过段 1 的授权（双人、两名不同审批人、测试环境）。
fn authorized() -> HeapDumpAuthorization {
    HeapDumpAuthorization {
        approvers: vec!["alice".to_string(), "bob".to_string()],
        environment: TargetEnvironmentTier::Test,
        risk_tier: Some("R3".to_string()),
        evidence: "双人审批：alice 提单、bob 复核".to_string(),
        ..HeapDumpAuthorization::new(granted_ref())
    }
}

fn request(path: &str, flags: HeapDumpFlags) -> HeapDumpRequest {
    HeapDumpRequest {
        // 落点一律过 `abs`：段 2 的硬规则 1 用 `Path::is_absolute()` 拦相对路径，
        // 而 POSIX 形态的 `/tmp/x` 在 Windows 上恰恰不算绝对（缺盘符）。
        path: abs(path),
        allowed_root: None,
        flags,
        thread_count: Some(24),
    }
}

/// 实测夹具：`-Xmx128m`，已用 44 MiB（POC-14 G 臂的产物 4 206 297 B 与之同量级）。
fn heap() -> HeapObservation {
    HeapObservation {
        used_bytes: 44 * MIB,
        max_bytes: 128 * MIB,
    }
}

/// 请求落点的**POSIX 源形态**（POC-14 取证时用的就是这一族路径）。送进 `request`
/// 时才由 `abs` 换成本机绝对形态，故本常量本身不得直接喂给 `Path::new`。
const DUMP_PATH: &str = "/tmp/jpa-heap-dump-test.hprof";

/// 一条**已成功执行**的记录（供登记段直接构造，不重复走段 3）。
fn created_run(body: &str, path: &str, exit: Option<i64>) -> HeapDumpRun {
    let echo = parse_heap_dump_body(body);
    HeapDumpRun {
        statement: format!("GC.heap_dump {path}"),
        reply: JcmdReply {
            statement: format!("GC.heap_dump {path}"),
            exit_code: exit,
            stdout: format!("21190:\n{body}\n"),
            stderr_tail: String::new(),
            elapsed_ms: 113,
        },
        echo,
        path: PathBuf::from(path),
        dropped_flags: Vec::new(),
        disclosures: Vec::new(),
    }
}

/// 把语句换成本臂**实际送出**的那一条（登记段按语句 token 判 `-all`）。
fn run_with_statement(body: &str, statement: &str, path: &str, exit: Option<i64>) -> HeapDumpRun {
    HeapDumpRun {
        statement: statement.to_string(),
        ..created_run(body, path, exit)
    }
}

fn environment() -> SourceEnvironment {
    SourceEnvironment {
        pid: 21190,
        jvm_version: Some("openjdk version \"21.0.13.1\" 2026-11-17 LTS".to_string()),
        java_home_label: Some("jdk-21.0.13.1".to_string()),
        os_label: Some("macos".to_string()),
        arch_label: Some("aarch64".to_string()),
    }
}

fn impact() -> TargetImpact {
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估应通过");
    impact_of_dump(&req, &assessment, &authorized(), Some(113))
}

// ───────────────────────────── 段 1：授权 ─────────────────────────────

#[test]
fn a_high_risk_dump_starts_from_the_stricter_two_person_default() {
    // 构造子必须是最严侧：调用方漏填时不得静默落到「单人放行」。
    let auth = HeapDumpAuthorization::new(granted_ref());
    assert!(auth.two_person_required);
    assert_eq!(auth.environment, TargetEnvironmentTier::Unknown);
    assert!(auth.approvers.is_empty());
    let error = auth.check().expect_err("零审批人不足以支撑双人要求");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("approvers")
            .map(String::as_str),
        Some("0")
    );
    assert!(error.summary().contains("双人"), "{}", error.summary());
}

#[test]
fn two_signatures_from_the_same_person_are_not_two_persons() {
    // 反证：只数 `approvers.len()` 就会放过「同一个人签两次」。
    let auth = HeapDumpAuthorization {
        approvers: vec![
            "alice".to_string(),
            " alice ".to_string(),
            "bob".to_string(),
        ],
        ..authorized()
    };
    assert_eq!(auth.distinct_approvers(), 2);
    assert_eq!(auth.approvers.len(), 3);
    auth.check().expect("两名不同审批人（含空白重复）应通过");
    let single = HeapDumpAuthorization {
        approvers: vec!["alice".to_string(), "alice".to_string(), "  ".to_string()],
        ..authorized()
    };
    assert_eq!(single.distinct_approvers(), 1, "空白签名不得计入人数");
    assert!(single.check().is_err());
}

#[test]
fn an_empty_authorization_reference_is_refused_even_with_two_approvers() {
    let auth = HeapDumpAuthorization {
        grant: AuthorizationRef::pending(),
        approvers: vec!["alice".to_string(), "bob".to_string()],
        ..authorized()
    };
    assert!(!auth.grant.is_granted());
    let error = auth.check().expect_err("无令牌无审批记录不得算已授权");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert!(error.summary().contains("未获授权"));
    // 反证顺序：段 1 的三条判定互不遮蔽——一致性缺口优先于「未获授权」。
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("capability")
            .map(String::as_str),
        Some(HeapDumpAuthorization::CAPABILITY_LABEL)
    );
}

#[test]
fn a_critical_environment_marked_single_person_is_a_contradiction() {
    // `security` 的规则是「核心生产或 R4 ⇒ 双人」。本地只加严不放松：
    // 调用方自相矛盾时必须拒，而不是按它给的宽松侧执行。
    let auth = HeapDumpAuthorization {
        environment: TargetEnvironmentTier::CriticalProduction,
        two_person_required: false,
        ..authorized()
    };
    let gap = auth.consistency_gap().expect("核心生产 + 单人必须被抓出来");
    assert!(gap.contains("CRITICAL_PRODUCTION"), "{gap}");
    let error = auth.check().expect_err("自相矛盾的授权不得通过");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    let r4 = HeapDumpAuthorization {
        environment: TargetEnvironmentTier::Test,
        risk_tier: Some("R4".to_string()),
        two_person_required: false,
        ..authorized()
    };
    assert!(r4.consistency_gap().is_some(), "R4 同样必须双人");
    assert!(authorized().consistency_gap().is_none());
}

#[test]
fn an_unknown_environment_is_treated_as_production_like() {
    // 环境不明 = 最严，而不是最宽（这条判反过一次的代价是生产上做一次 dump）。
    assert_eq!(TargetEnvironmentTier::ALL.len(), 6);
    assert!(TargetEnvironmentTier::Unknown.is_production_like());
    assert!(TargetEnvironmentTier::CriticalProduction.is_production_like());
    assert!(!TargetEnvironmentTier::Development.is_production_like());
    for tier in TargetEnvironmentTier::ALL {
        assert_eq!(TargetEnvironmentTier::parse(tier.label()), Some(tier));
    }
    assert_eq!(TargetEnvironmentTier::parse("PROD"), None);
}

#[test]
fn a_single_person_downgrade_must_carry_its_reason() {
    let auth =
        HeapDumpAuthorization::new(granted_ref()).single_person("开发环境单人授权：仅本地夹具");
    assert!(!auth.two_person_required);
    auth.check().expect("单人降级后不再要求两名审批人");
    let notes = auth.disclosures();
    assert!(
        notes.iter().any(|note| note.contains("单人")),
        "通过路径也要留下「这是单人授权」的痕迹：{notes:?}"
    );
    assert!(auth.evidence.contains("开发环境"));
}

#[test]
fn a_missing_policy_version_is_disclosed_not_silently_accepted() {
    // JPA-05-008 口径：事后改策略要能复现当时的判定依据。
    let auth = HeapDumpAuthorization {
        grant: AuthorizationRef {
            policy_version: None,
            ..granted_ref()
        },
        ..authorized()
    };
    auth.check().expect("缺策略版本不是拒绝项");
    assert!(
        auth.disclosures()
            .iter()
            .any(|note| note.contains("策略版本")),
        "缺项必须被说出来：{:?}",
        auth.disclosures()
    );
}

// ───────────────────────────── 段 2：资源评估 ─────────────────────────────

#[test]
fn a_relative_path_is_refused_before_anything_is_sent() {
    // 落点解析发生在**目标 JVM 的 CWD**，本端 cwd 无关：相对路径会把产物写到会话目录外。
    let req = request("heap.hprof", HeapDumpFlags::NONE);
    let error = assess(&req, &budget(512), Some(&heap())).expect_err("相对路径必须拒");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.summary().contains("目标 JVM"), "{}", error.summary());
}

#[test]
fn a_path_outside_the_session_root_is_refused_with_the_root_named() {
    let req = HeapDumpRequest {
        allowed_root: Some(abs("/srv/jpa/session")),
        ..request("/tmp/elsewhere.hprof", HeapDumpFlags::NONE)
    };
    let error = assess(&req, &budget(512), Some(&heap())).expect_err("越界落点必须拒");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        error
            .context()
            .diagnostics
            .get("allowed_root")
            .map(String::as_str),
        // 被测代码写进诊断的是 `root.display()`，所以期望值也走同一个构造。
        Some(abs_text("/srv/jpa/session").as_str())
    );
}

#[test]
fn conflicting_heap_numbers_are_refused_instead_of_choosing_one() {
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let bad = HeapObservation {
        used_bytes: 200 * MIB,
        max_bytes: 128 * MIB,
    };
    assert!(bad.is_conflicted());
    let error = assess(&req, &budget(512), Some(&bad)).expect_err("已用 > 上限不可用于判定");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        error.context().diagnostics.get("used").map(String::as_str),
        Some((200 * MIB).to_string().as_str())
    );
}

#[test]
fn an_unverified_compression_level_is_refused_rather_than_guessed() {
    let req = request(
        DUMP_PATH,
        HeapDumpFlags {
            compression: Some(MAX_COMPRESSION_LEVEL + 1),
            ..HeapDumpFlags::NONE
        },
    );
    assert_eq!(
        req.flags.invalid_compression(),
        Some(MAX_COMPRESSION_LEVEL + 1)
    );
    let error = assess(&req, &budget(512), Some(&heap())).expect_err("越界档位必须自拒");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.summary().contains("未实测"), "{}", error.summary());
}

#[test]
fn all_switches_the_estimate_basis_to_the_heap_max() {
    // 实测倍率 4.9×（8 臂）/ 1.2×（21 臂）：按堆已用估必然低估。
    let plain = assess(
        &request(DUMP_PATH, HeapDumpFlags::NONE),
        &budget(512),
        Some(&heap()),
    )
    .expect("默认评估");
    assert_eq!(plain.basis, SizeEstimateBasis::HeapUsed);
    assert_eq!(plain.estimated_bytes, 44 * MIB);
    let with_all = assess(
        &request(
            DUMP_PATH,
            HeapDumpFlags {
                include_garbage: true,
                ..HeapDumpFlags::NONE
            },
        ),
        &budget(512),
        Some(&heap()),
    )
    .expect("-all 评估");
    assert_eq!(with_all.basis, SizeEstimateBasis::HeapMax);
    assert_eq!(with_all.estimated_bytes, 128 * MIB);
    assert!(
        with_all.basis.label().contains("-all"),
        "{}",
        with_all.basis.label()
    );
}

#[test]
fn a_missing_heap_reading_falls_back_to_the_ceiling_and_says_so() {
    let assessment = assess(&request(DUMP_PATH, HeapDumpFlags::NONE), &budget(512), None)
        .expect("无读数不得报错，但要降级结论");
    assert_eq!(assessment.basis, SizeEstimateBasis::BudgetCeiling);
    assert_eq!(assessment.estimated_bytes, 512 * MIB);
    assert!(assessment
        .disclosures()
        .iter()
        .any(|note| note.contains("堆读数缺失")));
}

#[test]
fn an_estimate_above_the_session_quota_is_refused_with_all_four_numbers() {
    // 计划 §4.8「不足即拒并给数字」的字面落地：四个数都要出现在拒绝里。
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(8), Some(&heap())).expect("额度小的预算仍可评估");
    assert!(!assessment.admitted());
    let error = assessment_refusal(&assessment).expect("未放行必须给出错误");
    assert_eq!(error.kind(), ErrorKind::ResourceExhausted);
    for number in [44 * MIB, 128 * MIB, 8 * MIB] {
        assert!(
            error.summary().contains(&number.to_string()),
            "拒绝消息缺数字 {number}：{}",
            error.summary()
        );
    }
    assert!(
        assessment_refusal(&assess(&req, &budget(512), Some(&heap())).expect("放行评估")).is_none()
    );
}

#[test]
fn compression_is_disclosed_as_not_credited_against_the_quota() {
    // 实测只有「产物 1 374 641 B」这一个点，无写盘峰值依据 ⇒ 按不压缩估是保守侧。
    let flags = HeapDumpFlags {
        compression: Some(1),
        ..HeapDumpFlags::NONE
    };
    let assessment = assess(&request(DUMP_PATH, flags), &budget(512), Some(&heap())).expect("评估");
    assert!(!assessment.compression_credited);
    let note = assessment
        .compression_note(&flags)
        .expect("带 -gz 时必须说出来");
    assert!(note.contains("未折减申请量"), "{note}");
    assert!(assessment
        .disclosures()
        .iter()
        .any(|item| item.contains("压缩未折减")));
    assert!(assessment.compression_note(&HeapDumpFlags::NONE).is_none());
}

#[test]
fn the_dump_impact_always_says_the_target_will_pause() {
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let auth = authorized();
    let impact = impact_of_dump(&req, &assessment, &auth, None);
    assert_eq!(impact.may_pause_target, Some(true));
    assert_eq!(impact.severity, ImpactSeverity::High);
    assert_eq!(impact.affected_threads, Some(24));
    assert_eq!(impact.estimated_bytes, Some(44 * MIB));
    assert_eq!(impact.authorized_risk_tier.as_deref(), Some("R3"));
    // 耗时未实测就留空，不猜一个数（计划 §4.8 的「长暂停」记录口径）。
    assert_eq!(impact.estimated_duration_ms, None);
    let notes = impact.notes.clone().expect("影响必须有可读依据");
    assert!(notes.contains("安全点"), "{notes}");
    assert!(notes.contains("耗时未实测"), "{notes}");

    let all = request(
        DUMP_PATH,
        HeapDumpFlags {
            include_garbage: true,
            ..HeapDumpFlags::NONE
        },
    );
    let all_assessment = assess(&all, &budget(512), Some(&heap())).expect("评估");
    assert_eq!(
        impact_of_dump(&all, &all_assessment, &auth, Some(113)).severity,
        ImpactSeverity::Severe,
        "-all 含不可达对象，风险档位必须更高"
    );
}

// ───────────────────────────── 段 3：执行 ─────────────────────────────

#[test]
fn the_jdk21_echo_supplies_path_bytes_and_elapsed() {
    let echo = parse_heap_dump_body(JDK21_CREATED);
    assert_eq!(echo.shape, Some(EchoShape::TwoLineWithPathAndBytes));
    assert!(echo.shape.is_some_and(|shape| shape.carries_size()));
    assert_eq!(
        echo.echoed_path.as_deref(),
        Some("/srv/jpa/run/heap-jdk21.hprof")
    );
    assert_eq!(echo.declared_bytes, Some(4_205_500));
    // 秒数原样保留：0.009 s 换算成毫秒会把有效位抹掉。
    assert_eq!(echo.elapsed_text.as_deref(), Some("0.009"));
    assert_eq!(echo.refusal, None);
}

#[test]
fn the_jdk8_echo_carries_neither_path_nor_size() {
    let echo = parse_heap_dump_body(JDK8_CREATED);
    assert_eq!(echo.shape, Some(EchoShape::BareCreatedOnly));
    assert!(!echo.shape.is_some_and(|shape| shape.carries_size()));
    assert_eq!(echo.echoed_path, None);
    assert_eq!(echo.declared_bytes, None);
    assert_eq!(echo.elapsed_text, None);
    // 反证：把「没有字节数」写成「字节数为 0」会让登记段登记一个空产物。
    assert_eq!(parse_created_bytes(JDK8_CREATED), None);
}

#[test]
fn a_body_without_either_marker_gets_no_shape() {
    let echo = parse_heap_dump_body("nothing recognizable");
    assert_eq!(echo.shape, None);
    assert_eq!(EchoShape::of("nothing recognizable"), None);
    assert_eq!(
        EchoShape::label(EchoShape::BareCreatedOnly),
        "BARE_CREATED_ONLY"
    );
}

#[test]
fn both_file_errors_are_zero_exit_failures() {
    // 实测：两类文件失败**都 rc=0**（21 臂 106 ms、8 臂 253/267 ms）。
    for body in [JDK21_FILE_EXISTS, JDK8_FILE_EXISTS] {
        let mut probe = HeapDumpExecutor::new(
            FakeTransport::new(vec![ok(body)]),
            21_190,
            HeapDumpArm::unprobed(),
        );
        let req = request(DUMP_PATH, HeapDumpFlags::NONE);
        let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
        let run = probe.execute(&req, &assessment).expect("通道成功返回");
        assert_eq!(run.reply.exit_code, Some(0), "退出码会把失败读成成功");
        assert!(!run.succeeded());
        assert_eq!(run.echo.refusal, Some(RefusalKind::FileExists));
    }
}

#[test]
fn a_missing_directory_is_not_reported_as_an_existing_file() {
    // 21 臂的拒绝原因在**第二行**（首行是 `Dumping heap to …`）：按首行归类就会把
    // 「目录不存在」读成「文件已存在」，而这两条的处置建议完全相反。
    let two_line = parse_heap_dump_body(JDK21_NO_DIRECTORY);
    assert_eq!(
        RefusalKind::from_needle("Unable to create", JDK21_NO_DIRECTORY),
        RefusalKind::MissingDirectory,
        "按首行判定会误成 FileExists：{:?}",
        two_line
    );
    assert_eq!(
        RefusalKind::from_needle("No such file or directory", JDK8_NO_DIRECTORY),
        RefusalKind::MissingDirectory
    );
    assert_eq!(
        RefusalKind::from_needle("Unable to create", JDK21_FILE_EXISTS),
        RefusalKind::FileExists
    );
    assert!(RefusalKind::MissingDirectory
        .disclosure()
        .contains("不会代建目录"));
}

#[test]
fn the_missing_filename_is_a_nonzero_exit_refusal() {
    let mut probe = HeapDumpExecutor::new(
        FakeTransport::new(vec![fail(JDK21_MISSING_ARGUMENT)]),
        21_190,
        HeapDumpArm::unprobed(),
    );
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let run = probe.execute(&req, &assessment).expect("通道成功返回");
    assert_eq!(run.reply.exit_code, Some(1));
    assert_eq!(run.echo.refusal, Some(RefusalKind::MissingArgument));
    assert!(!run.succeeded());
}

#[test]
fn an_unsupported_flag_is_charged_to_the_arm_and_not_to_the_request() {
    // 臂被标成支持 → 标志真的送出 → JVM 回 Unknown argument（8 臂实测 rc=1）：
    // 此时要改的是臂表，并且回显含路径、必须点名脱敏。
    let arm = HeapDumpArm {
        supports_overwrite: Some(true),
        ..HeapDumpArm::unprobed()
    };
    let mut probe = HeapDumpExecutor::new(
        FakeTransport::new(vec![fail(JDK8_UNKNOWN_ARGUMENT)]),
        21_618,
        arm,
    );
    let req = request(
        DUMP_PATH,
        HeapDumpFlags {
            overwrite: true,
            ..HeapDumpFlags::NONE
        },
    );
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let run = probe.execute(&req, &assessment).expect("通道成功返回");
    assert!(run.statement.contains("-overwrite"), "{}", run.statement);
    assert!(matches!(
        run.echo.refusal,
        Some(RefusalKind::UnknownArgument { .. })
    ));
    assert_eq!(
        probe.arm().supports_overwrite,
        Some(false),
        "臂表必须被纠正"
    );
    assert!(
        probe.arm().supports_gzip.is_none(),
        "未送出的标志不得被连带改写"
    );
}

#[test]
fn unprobed_flags_are_dropped_and_said_to_be_unprobed() {
    let probe = HeapDumpExecutor::new(
        FakeTransport::new(Vec::new()),
        21_190,
        HeapDumpArm::unprobed(),
    );
    let mut disclosed = Vec::new();
    let statement = probe
        .build_statement(
            &request(
                DUMP_PATH,
                HeapDumpFlags {
                    overwrite: true,
                    compression: Some(1),
                    ..HeapDumpFlags::NONE
                },
            ),
            &mut disclosed,
        )
        .expect("组装");
    assert_eq!(
        statement,
        format!("GC.heap_dump {}", abs_text(DUMP_PATH)),
        "实测形态：文件名是位置参数"
    );
    assert_eq!(disclosed.len(), 2, "{disclosed:?}");
    assert!(disclosed.iter().all(|note| note.contains("未探测")));
    assert!(disclosed.iter().any(|note| note.contains("不会覆盖旧产物")));
    assert!(probe
        .arm()
        .unprobed_note()
        .expect("两项未探测")
        .contains("未探测 ≠ 支持"));
}

#[test]
fn a_supported_flag_set_survives_into_the_statement_in_the_measured_order() {
    let probe = HeapDumpExecutor::new(
        FakeTransport::new(Vec::new()),
        21_190,
        HeapDumpArm {
            supports_overwrite: Some(true),
            supports_gzip: Some(true),
            evidence: "POC-14 G 臂 jdk21".to_string(),
            ..HeapDumpArm::unprobed()
        },
    );
    let mut disclosed = Vec::new();
    let statement = probe
        .build_statement(
            &request(
                "/tmp/jpa-heap-dump-all.hprof",
                HeapDumpFlags {
                    include_garbage: true,
                    overwrite: true,
                    compression: Some(1),
                },
            ),
            &mut disclosed,
        )
        .expect("组装");
    assert_eq!(
        statement,
        format!(
            "GC.heap_dump -all -overwrite -gz=1 {}",
            abs_text("/tmp/jpa-heap-dump-all.hprof")
        )
    );
    assert!(disclosed.is_empty(), "{disclosed:?}");
    assert_eq!(
        HeapDumpFlags {
            include_garbage: true,
            overwrite: true,
            compression: Some(1),
        }
        .to_tokens(),
        vec![
            "-all".to_string(),
            "-overwrite".to_string(),
            "-gz=1".to_string()
        ]
    );
}

#[test]
fn an_arm_lacking_all_is_refused_rather_than_silently_downgraded() {
    // `-all` 改变的是产物**内容**：丢弃它等于给用户一个不同的文件，宁可拒。
    let probe = HeapDumpExecutor::new(
        FakeTransport::new(Vec::new()),
        21_190,
        HeapDumpArm {
            supports_all: Some(false),
            ..HeapDumpArm::unprobed()
        },
    );
    let mut disclosed = Vec::new();
    let error = probe
        .build_statement(
            &request(
                DUMP_PATH,
                HeapDumpFlags {
                    include_garbage: true,
                    ..HeapDumpFlags::NONE
                },
            ),
            &mut disclosed,
        )
        .expect_err("-all 不可丢弃");
    assert_eq!(error.kind(), ErrorKind::UnsupportedVersion);
    assert!(error.summary().contains("内容不同"), "{}", error.summary());
    assert!(disclosed.is_empty(), "拒绝不是丢弃，不该留下丢弃披露");
}

#[test]
fn a_success_without_the_flag_sent_does_not_mark_the_arm_supporting_it() {
    // 反证「按 request.flags 回填臂表」：未探测时标志已被丢弃，成功回显只证明
    // **不带标志**能成，据此记「该臂接受」会让臂表永久误判。
    let mut probe = HeapDumpExecutor::new(
        FakeTransport::new(vec![ok(JDK21_CREATED)]),
        21_190,
        HeapDumpArm::unprobed(),
    );
    let req = request(
        DUMP_PATH,
        HeapDumpFlags {
            overwrite: true,
            compression: Some(1),
            ..HeapDumpFlags::NONE
        },
    );
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let run = probe.execute(&req, &assessment).expect("执行");
    assert!(run.succeeded());
    assert_eq!(run.dropped_flags.len(), 2, "{:?}", run.dropped_flags);
    assert_eq!(probe.arm().supports_overwrite, None);
    assert_eq!(probe.arm().supports_gzip, None);
    assert_eq!(
        probe.arm().echo_shape,
        Some(EchoShape::TwoLineWithPathAndBytes),
        "成功回显的形状是可以回填的（它不依赖标志）"
    );
}

#[test]
fn a_path_with_whitespace_never_reaches_the_jvm() {
    // 位置参数没有 `=` 可以吸收空格：一个空格就是两条参数，第二条被当成新标志。
    let probe = HeapDumpExecutor::new(
        FakeTransport::new(Vec::new()),
        21_190,
        HeapDumpArm::unprobed(),
    );
    let mut disclosed = Vec::new();
    let error = probe
        .build_statement(
            &request("/tmp/jpa heap.d hprof", HeapDumpFlags::NONE),
            &mut disclosed,
        )
        .expect_err("含空格路径必须拒");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.summary().contains("空白"), "{}", error.summary());
}

#[test]
fn execute_refuses_an_unadmitted_assessment_and_sends_nothing() {
    // 「四段缺一不可」在本 crate 里必须有一处能被用例钉住。
    let transport = FakeTransport::new(vec![ok(JDK21_CREATED)]);
    let pid = 21_190;
    let mut probe = HeapDumpExecutor::new(transport, pid, HeapDumpArm::unprobed());
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(8), Some(&heap())).expect("额度不足的评估仍可算");
    assert!(!assessment.admitted());
    let error = probe
        .execute(&req, &assessment)
        .expect_err("未过评估不得执行");
    assert_eq!(error.kind(), ErrorKind::ResourceExhausted);
    assert!(
        error.summary().contains("四段缺一不可"),
        "{}",
        error.summary()
    );
    // 仅返错不够：必须证明**一个字节都没往目标送**——绕过段 2 的最坏形态
    // 是先把 dump 打出去再补一个拒绝。
    assert!(
        probe.transport().calls().is_empty(),
        "未过评估就发包等于绕过段 2：{:?}",
        probe.transport().calls()
    );
}

#[test]
fn a_killed_channel_says_the_target_may_still_be_writing() {
    // 本端超时杀掉 jcmd **不取消**目标侧的写文件：这条事实必须进披露。
    let mut probe = HeapDumpExecutor::new(
        FakeTransport::new(vec![Canned {
            stdout: JDK8_CREATED,
            exit: None,
        }]),
        21_618,
        HeapDumpArm::unprobed(),
    );
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let run = probe.execute(&req, &assessment).expect("执行");
    assert_eq!(run.reply.exit_code, None);
    assert!(run
        .disclosures
        .iter()
        .any(|note| note.contains("不会") && note.contains("取消 JVM 的 dump")));
    assert_eq!(run.wall_ms(), 113);
    assert_eq!(DEFAULT_DUMP_TIMEOUT_SECS, 120);
}

#[test]
fn a_bare_success_echo_discloses_that_stat_is_the_only_size_source() {
    let mut probe = HeapDumpExecutor::new(
        FakeTransport::new(vec![ok(JDK8_CREATED)]),
        21_618,
        HeapDumpArm::unprobed(),
    );
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let run = probe.execute(&req, &assessment).expect("执行");
    assert!(run.succeeded());
    assert!(run
        .disclosures
        .iter()
        .any(|note| note.contains("体积以 stat 为唯一来源")));
    assert_eq!(probe.arm().echo_shape, Some(EchoShape::BareCreatedOnly));
}

// ───────────────────────────── 段 4：登记 ─────────────────────────────

fn observation(
    size: Option<u64>,
    mode: Option<u32>,
    head: &str,
    sha256: Option<&str>,
) -> HeapDumpObservation {
    HeapDumpObservation {
        size_bytes: size,
        mode,
        head: hex_bytes(head),
        sha256: sha256.map(str::to_string),
    }
}

const SHA256: &str = "a669965886bf2731677831af82ecebfada33b804f86ba21be42521574731ea55";

#[test]
fn the_jdk21_registration_cross_checks_echo_against_stat() {
    let run = created_run(JDK21_OVERWRITTEN, "/srv/jpa/run/heap-jdk21.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(4_206_297), Some(0o600), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert_eq!(artifact.size_source, SizeSource::EchoAndStat);
    assert_eq!(artifact.size_bytes, Some(4_206_297));
    assert_eq!(artifact.declared_bytes, Some(4_206_297));
    assert_eq!(artifact.version, Some(HprofVersion::V1_0_2));
    assert_eq!(artifact.encoding, Some(ArtifactEncoding::PlainHprof));
    assert_eq!(artifact.sha256.as_deref(), Some(SHA256));
    assert_eq!(artifact.head_len, HPROF_HEAD_BYTES);
    // 实测两臂成功产物都是 0600 ⇒ 不该出现「权限过宽」的噪声披露。
    assert!(!artifact
        .disclosures()
        .iter()
        .any(|note| note.contains("宽于 0600")));
}

#[test]
fn the_all_artifact_is_registered_from_the_statement_actually_sent() {
    // G 臂实测：同一目标（OnlineTarget -Xmx128m）默认 dump 4206297 字节，
    // `-all` 5081685 字节——两者体积差 875388 字节，口径不同，必须可区分地交接。
    let run = run_with_statement(
        JDK21_ALL,
        "GC.heap_dump -all /srv/jpa/run/heap-jdk21-all.hprof",
        "/srv/jpa/run/heap-jdk21-all.hprof",
        Some(0),
    );
    let artifact = register(
        &run,
        &observation(Some(5_081_685), Some(0o600), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert!(artifact.included_garbage);
    assert_eq!(artifact.declared_bytes, Some(5_081_685));
    assert_eq!(artifact.size_source, SizeSource::EchoAndStat);
    let notes = artifact.handoff_notes();
    let note = notes
        .iter()
        .find(|note| note.contains("-all"))
        .expect("含不可达对象的产物必须向 parser-hprof 交代口径");
    assert!(note.contains("不可达对象"), "{note}");

    // 反证：请求里写了 `-all` 但臂表不支持、执行段已丢弃 ⇒ 送出的语句没有 `-all`，
    // 登记不得照抄请求标志（否则下游会把一份不含垃圾的 dump 读成含垃圾）。
    let dropped = run_with_statement(
        JDK21_CREATED,
        "GC.heap_dump /srv/jpa/run/heap-jdk21.hprof",
        "/srv/jpa/run/heap-jdk21.hprof",
        Some(0),
    );
    let artifact = register(
        &dropped,
        &observation(Some(4_205_500), Some(0o600), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert!(!artifact.included_garbage, "登记以实际送出的语句为准");
    assert!(!artifact
        .handoff_notes()
        .iter()
        .any(|note| note.contains("-all")));
}

#[test]
fn the_jdk8_registration_uses_stat_as_the_only_size_source() {
    // 实测 8 臂回显没有字节数：登记值只能来自 stat，且要说出来。
    let run = created_run(JDK8_CREATED, "/srv/jpa/run/heap-jdk8.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(1_611_943), Some(0o600), JDK8_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert_eq!(artifact.size_source, SizeSource::StatOnly);
    assert_eq!(artifact.declared_bytes, None);
    assert_eq!(artifact.version, Some(HprofVersion::V1_0_1));
    assert!(artifact
        .disclosures()
        .iter()
        .any(|note| note.contains("回显不含字节数")));
}

#[test]
fn a_mismatch_is_registered_with_the_stat_value_and_the_delta() {
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap-jdk21.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(4_206_297), Some(0o600), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert_eq!(artifact.size_source, SizeSource::Conflicted);
    assert_eq!(
        artifact.size_bytes,
        Some(4_206_297),
        "登记值取 stat，不取回显"
    );
    let notes = artifact.disclosures();
    let note = notes
        .iter()
        .find(|note| note.contains("登记值取实测"))
        .expect("差值必须进披露");
    assert!(note.contains("4205500") && note.contains("797"), "{note}");
}

#[test]
fn a_successful_echo_without_a_file_is_refused() {
    // 登记一个不存在的产物 = 让 parser-hprof 报一个查不到根因的错。
    let run = created_run(JDK8_CREATED, "/srv/jpa/run/heap-jdk8.gz.hprof", Some(1));
    let error = register(
        &run,
        &observation(None, None, JDK8_HPROF_HEAD, None),
        environment(),
        impact(),
    )
    .expect_err("空产物不得登记");
    assert_eq!(error.kind(), ErrorKind::StorageFailure);
    assert!(error.summary().contains("不存在"), "{}", error.summary());
}

#[test]
fn sixteen_head_bytes_cannot_tell_the_two_generations_apart() {
    // G 臂实测两臂 `head16` 同为 `JAVA PROFILE 1.0`：末位数字在第 19~20 字节。
    let truncated = hex_bytes("4a4156412050524f46494c4520312e30");
    assert_eq!(truncated.len(), 16);
    assert!(truncated.len() < HPROF_HEAD_BYTES);
    assert_eq!(HprofVersion::from_head(&truncated), None);
    assert_eq!(ArtifactEncoding::from_head(&truncated), None);
    let run = created_run(JDK8_CREATED, "/srv/jpa/run/heap-jdk8.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(
            Some(1_611_943),
            Some(0o600),
            "4a4156412050524f46494c4520312e30",
            Some(SHA256),
        ),
        environment(),
        impact(),
    )
    .expect("登记");
    let notes = artifact.disclosures();
    let note = notes
        .iter()
        .find(|note| note.contains("字节头部"))
        .expect("必须说清是「读得不够长」而不是「内容不符」");
    assert!(note.contains("16"), "{note}");
    assert!(!note.contains("扩展名与内容不符"), "{note}");
}

#[test]
fn the_hprof_labels_match_the_measured_file_heads() {
    assert_eq!(HprofVersion::ALL.len(), 2);
    // 先钉住 hex 常量本身与证据等长：手抄错一位就会把整个登记段带偏。
    assert_eq!(hex_bytes(JDK8_HPROF_HEAD).len(), HPROF_HEAD_BYTES);
    assert_eq!(hex_bytes(JDK21_HPROF_HEAD).len(), HPROF_HEAD_BYTES);
    assert_eq!(hex_bytes(JDK21_GZIP_HEAD).len(), 16);
    assert_eq!(
        HprofVersion::from_head(&hex_bytes(JDK8_HPROF_HEAD)),
        Some(HprofVersion::V1_0_1)
    );
    assert_eq!(
        HprofVersion::from_head(&hex_bytes(JDK21_HPROF_HEAD)),
        Some(HprofVersion::V1_0_2)
    );
    assert_eq!(HprofVersion::V1_0_1.label(), "JAVA PROFILE 1.0.1");
    assert!(HprofVersion::V1_0_2.disclosure().contains("parser-hprof"));
    // 反证：标题串之后的二进制**不是** UTF-8（0xa2 是非法起始字节）——不按 NUL 截断
    // 就会把两臂的 HPROF 都读成「版本未识别」。
    assert!(std::str::from_utf8(&hex_bytes(JDK8_HPROF_HEAD)).is_err());
    assert_eq!(
        HprofVersion::from_head(b"JAVA PROFILE 1.0.2"),
        Some(HprofVersion::V1_0_2),
        "无 NUL 结尾时也不能 panic"
    );
    assert_eq!(HprofVersion::from_head(&[]), None);
}

#[test]
fn a_gzip_artifact_is_flagged_even_though_the_name_says_hprof() {
    // 实测 `-gz=1` 产物头 `1f8b0810 …`，扩展名仍是 `.hprof` ⇒ 按扩展名判必然出错。
    let head = hex_bytes(JDK21_GZIP_HEAD);
    assert_eq!(&head[..2], &ArtifactEncoding::GZIP_MAGIC);
    assert_eq!(
        ArtifactEncoding::from_head(&head),
        Some(ArtifactEncoding::Gzip)
    );
    assert!(!ArtifactEncoding::Gzip.is_directly_readable());
    let run = created_run(JDK21_GZIP, "/srv/jpa/run/heap-jdk21.gz.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(1_374_641), Some(0o600), JDK21_GZIP_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert!(artifact
        .disclosures()
        .iter()
        .any(|note| note.contains("parser-hprof 不能直接读")));
    assert!(artifact
        .handoff_notes()
        .iter()
        .any(|note| note.contains("需先解压")));
    assert_eq!(artifact.raw_artifact_fields().encoding_label, "GZIP");
    assert_eq!(encoding_label(ArtifactEncoding::Gzip), "GZIP");
}

#[test]
fn an_unrecognized_head_is_neither_hprof_nor_gzip() {
    let head = vec![0u8; HPROF_HEAD_BYTES];
    assert_eq!(ArtifactEncoding::from_head(&head), None);
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(
            Some(4_206_297),
            Some(0o600),
            "0000000000000000000000000000000000000000000000000000000000000000",
            Some(SHA256),
        ),
        environment(),
        impact(),
    )
    .expect("登记");
    assert!(artifact
        .disclosures()
        .iter()
        .any(|note| note.contains("扩展名与内容不符")));
    assert_eq!(
        artifact.raw_artifact_fields().hprof_version_label,
        "UNKNOWN"
    );
}

#[test]
fn a_world_readable_dump_is_disclosed_as_too_loose() {
    // 与同 crate 的 JFR 产物（0644 正常）相反：堆转储含明文口令与业务数据。
    assert!(DumpModePolicy::from_mode(0o600).is_acceptable());
    assert!(!DumpModePolicy::from_mode(0o644).is_acceptable());
    assert!(
        !DumpModePolicy::from_mode(0o640).is_acceptable(),
        "组内可读也要点名"
    );
    assert_eq!(
        DumpModePolicy::from_mode(0o604),
        DumpModePolicy::WorldReadable,
        "其他位必须优先于组位被识别"
    );
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap.hprof", Some(0));
    let loose = register(
        &run,
        &observation(Some(4_205_500), Some(0o644), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    let notes = loose.disclosures();
    let note = notes
        .iter()
        .find(|note| note.contains("宽于 0600"))
        .expect("0644 必须被点名");
    assert!(note.contains("0644"), "{note}");
    let unread = register(
        &run,
        &observation(Some(4_205_500), None, JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    assert!(unread.permissions.is_none());
    assert!(unread
        .disclosures()
        .iter()
        .any(|note| note.contains("不能默认它是 0600")));
}

#[test]
fn a_missing_sha256_is_disclosed_not_invented() {
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(4_205_500), Some(0o600), JDK21_HPROF_HEAD, None),
        environment(),
        impact(),
    )
    .expect("登记");
    assert!(artifact.sha256.is_none());
    assert!(artifact
        .disclosures()
        .iter()
        .any(|note| note.contains("完整性未验证")));
    let artifact_ref = artifact.to_artifact();
    assert_eq!(artifact_ref.sha256, None);
    assert_eq!(artifact_ref.path, PathBuf::from("/srv/jpa/run/heap.hprof"));
    assert_eq!(
        artifact_ref.size.map(|size| size.as_bytes()),
        Some(4_205_500)
    );
    assert!(format!("{:?}", artifact_ref.kind).contains("HeapDump"));
}

#[test]
fn the_source_environment_discloses_what_was_not_collected() {
    let thin = SourceEnvironment {
        pid: 21_618,
        jvm_version: None,
        java_home_label: None,
        os_label: Some("macos".to_string()),
        arch_label: Some("x86_64".to_string()),
    };
    let notes = thin.disclosures();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes.iter().any(|note| note.contains("basename")),
        "JAVA_HOME 全路径含用户名，只存 basename"
    );
    assert!(environment().disclosures().is_empty());
}

#[test]
fn raw_artifact_fields_carry_the_kind_and_the_version_labels() {
    let run = created_run(JDK8_CREATED, "/srv/jpa/run/heap-jdk8.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(7_970_229), Some(0o600), JDK8_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记");
    let fields = artifact.raw_artifact_fields();
    assert_eq!(fields.kind_label, "hprof");
    assert_eq!(fields.hprof_version_label, "JAVA PROFILE 1.0.1");
    assert_eq!(fields.encoding_label, "HPROF");
    assert_eq!(fields.size_bytes, Some(7_970_229));
    assert_eq!(fields.sha256.as_deref(), Some(SHA256));
    assert!(
        !fields.notes.is_empty(),
        "notes 是事后回查判定依据的唯一入口"
    );
    assert_eq!(fields.path, PathBuf::from("/srv/jpa/run/heap-jdk8.hprof"));
}

#[test]
fn an_unevaluated_impact_is_named_in_the_handoff() {
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap.hprof", Some(0));
    let artifact = register(
        &run,
        &observation(Some(4_205_500), Some(0o600), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        TargetImpact::unevaluated(),
    )
    .expect("登记");
    assert!(!artifact.impact.is_evaluated());
    assert!(artifact
        .handoff_notes()
        .iter()
        .any(|note| note.contains("不得把本次 dump 读成低成本操作")));
}

// ───────────────────────────── 四段顺序与端到端 ─────────────────────────────

#[test]
fn missing_segments_names_every_absent_segment_in_order() {
    assert_eq!(
        missing_segments(None, None, None, None),
        vec!["授权", "资源评估", "执行", "登记"]
    );
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap.hprof", Some(0));
    assert_eq!(
        missing_segments(Some(&authorized()), None, Some(&run), None),
        vec!["资源评估", "登记"]
    );
    assert!(missing_segments(
        Some(&authorized()),
        Some(&impact_assessment()),
        Some(&run),
        Some(&artifact())
    )
    .is_empty());
}

fn impact_assessment() -> ResourceAssessment {
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    assess(&req, &budget(512), Some(&heap())).expect("评估")
}

fn artifact() -> HeapDumpArtifact {
    let run = created_run(JDK21_CREATED, "/srv/jpa/run/heap.hprof", Some(0));
    register(
        &run,
        &observation(Some(4_205_500), Some(0o600), JDK21_HPROF_HEAD, Some(SHA256)),
        environment(),
        impact(),
    )
    .expect("登记")
}

#[test]
fn the_happy_path_walks_all_four_segments_on_both_arms() {
    // 两臂各跑一遍：授权 → 评估 → 执行 → 登记，且**臂差只体现在回显形状与体积来源**。
    for (body, head, size, source, version) in [
        (
            JDK21_OVERWRITTEN,
            JDK21_HPROF_HEAD,
            4_206_297u64,
            SizeSource::EchoAndStat,
            HprofVersion::V1_0_2,
        ),
        (
            JDK8_CREATED,
            JDK8_HPROF_HEAD,
            1_611_943u64,
            SizeSource::StatOnly,
            HprofVersion::V1_0_1,
        ),
    ] {
        let auth = authorized();
        auth.check().expect("段 1");
        let mut probe = HeapDumpExecutor::new(
            FakeTransport::new(vec![ok(body)]),
            21_190,
            HeapDumpArm::unprobed(),
        );
        let req = request(DUMP_PATH, HeapDumpFlags::NONE);
        let assessment = assess(&req, &budget(512), Some(&heap())).expect("段 2");
        assert!(assessment.admitted());
        let run = probe.execute(&req, &assessment).expect("段 3");
        assert!(run.succeeded());
        let recorded = register(
            &run,
            &observation(Some(size), Some(0o600), head, Some(SHA256)),
            environment(),
            impact_of_dump(&req, &assessment, &auth, Some(run.wall_ms())),
        )
        .expect("段 4");
        assert_eq!(recorded.size_source, source);
        assert_eq!(recorded.version, Some(version));
        assert!(recorded.impact.is_evaluated());
        assert_eq!(recorded.impact.may_pause_target, Some(true));
        assert_eq!(recorded.impact.estimated_duration_ms, Some(113));
    }
}

#[test]
fn statement_flags_are_always_keyed_before_the_positional_path() {
    // 与实测语句逐字对照：`jcmd <pid> GC.heap_dump -all <path>`（标志在路径之前）。
    assert!(statement_has_flag("GC.heap_dump -all /tmp/x.hprof", "-all"));
    assert!(statement_has_flag(
        "GC.heap_dump -gz=1 /tmp/x.hprof",
        "-gz="
    ));
    assert!(!statement_has_flag(
        "GC.heap_dump /tmp/x.hprof",
        "-overwrite"
    ));
    // 路径里含 `-all` 也不得被当成标志（按 token 而不是按子串判）。
    assert!(!statement_has_flag("GC.heap_dump /tmp/-all.hprof", "-all"));
}

#[test]
fn the_executor_reports_a_dead_channel_without_a_reply() {
    let mut probe = HeapDumpExecutor::new(
        FakeTransport::new(Vec::new()),
        21_190,
        HeapDumpArm::unprobed(),
    );
    let req = request(DUMP_PATH, HeapDumpFlags::NONE);
    let assessment = assess(&req, &budget(512), Some(&heap())).expect("评估");
    let error = probe
        .execute(&req, &assessment)
        .expect_err("空队列 = 通道故障");
    assert_eq!(error.kind(), ErrorKind::InternalFailure);
}

#[test]
fn a_path_is_accepted_only_under_the_session_root_when_one_is_given() {
    // 与 recording.rs 的 dump 段同口径：给了 root 就必须落在其内。
    let req = HeapDumpRequest {
        allowed_root: Some(abs("/tmp")),
        ..request("/tmp/jpa-heap-dump-root.hprof", HeapDumpFlags::NONE)
    };
    assert!(assess(&req, &budget(512), Some(&heap())).is_ok());
    // 钉子防的是「把落点构造换回裸 `Path::new(DUMP_PATH)`」：必须成立的是**送进校验的
    // 那条路径**，而不是未改写的 POSIX 源形态（后者在 Windows 上恰恰不绝对）。
    assert!(abs(DUMP_PATH).is_absolute());
}
