//! 审计不可篡改性的端到端验证（JPA-05-008 §15、JPA-09-002 WP-P1-008 验收项）。
//!
//! 与 `src/` 内的单元测试不同，这里只走公开 API 与**真实文件**，覆盖计划要求的三件事：
//! - 篡改中间记录 → 校验失败；
//! - 断链定位（能指到第几条、哪条链、期望值 vs 实际值）；
//! - 追加写并发安全（链序与文件行序一致）。
//!
//! 同时把 §15.8 的能力边界写成断言：本机哈希链**发现不了整体截断/回滚**，
//! 这需要外部锚定，而外部锚定本轮未实现（见 `NOT_IMPLEMENTED`）。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use jpa_audit::integrity::{
    canonical_payload, seal_payload, verify_events, verify_window, ChainDimensions, ChainLedger,
    INTEGRITY_FIELD,
};
use jpa_audit::{
    AuditAction, AuditEvent, AuditHealth, AuditOutcome, AuditSink, BreakReason, FileAuditSink,
    IntegrityReport, MemoryAuditSink, SecuredAuditLog, GENESIS_HASH, HASH_ALGORITHM,
    NOT_IMPLEMENTED,
};
// 这两个名字只被下面那个 `#[cfg(unix)]` 的用例用到（要把文件改成不可写来造写入失败），
// 所以导入也得同臂门控——否则非 Unix 平台上它就是一条真实的未使用导入。
#[cfg(unix)]
use jpa_audit::{CriticalOperation, EmergencyBuffer};
use jpa_kernel::{ErrorKind, ExitCode, Timestamp};
use sha2::{Digest, Sha256};

fn event(target: &str) -> AuditEvent {
    AuditEvent::new(
        "secops",
        AuditAction::OnlineDiagnostic,
        target,
        AuditOutcome::Allowed,
    )
}

/// 写入 `n` 条记录后关闭 sink，返回文件里的原始行。
fn seed(path: &Path, n: usize) -> Vec<String> {
    let sink = FileAuditSink::new(path).unwrap();
    for index in 0..n {
        sink.append(&event(&format!("pid=1000+{index}"))).unwrap();
    }
    drop(sink);
    lines(path)
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn store(path: &Path, lines: &[String]) {
    std::fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
}

/// 改写第 `index` 行的某个顶层字段——模拟「有文件写权限但没有链状态」的攻击者。
fn tamper(path: &Path, index: usize, field: &str, value: &str) {
    let mut all = lines(path);
    let mut parsed: serde_json::Value = serde_json::from_str(&all[index]).unwrap();
    parsed[field] = serde_json::Value::String(value.to_string());
    all[index] = serde_json::to_string(&parsed).unwrap();
    store(path, &all);
}

fn meta(report: &IntegrityReport, index: usize) -> &jpa_audit::integrity::IntegrityMetadata {
    report.ordered[index]
        .integrity
        .as_ref()
        .expect("已封印记录必须有元数据")
}

/// §15.3：每条落库记录必须带五字段，且首尾相接。
#[test]
fn every_persisted_record_carries_the_five_integrity_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let raw = seed(&path, 5);
    assert_eq!(raw.len(), 5);

    let mut previous = GENESIS_HASH.to_string();
    for (index, line) in raw.iter().enumerate() {
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        let integrity = parsed
            .get(INTEGRITY_FIELD)
            .and_then(|v| v.as_object())
            .unwrap_or_else(|| panic!("第 {} 条缺 Integrity Metadata", index + 1));
        let keys: BTreeSet<&str> = integrity.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "event_hash",
                "previous_event_hash",
                "hash_algorithm",
                "chain_id",
                "sequence"
            ]),
            "§15.3 要求至少保存这五个字段"
        );
        assert_eq!(integrity["hash_algorithm"], HASH_ALGORITHM);
        assert_eq!(
            integrity["chain_id"].as_str().unwrap(),
            "tenant=UNKNOWN;organization=UNKNOWN;stream=local;domain=UNKNOWN"
        );
        assert_eq!(
            integrity["previous_event_hash"].as_str().unwrap(),
            previous,
            "第 {} 条的前序哈希必须指向上一条的 EventHash",
            index + 1
        );
        assert_eq!(integrity["sequence"].as_u64(), Some(index as u64 + 1));
        previous = integrity["event_hash"].as_str().unwrap().to_string();
    }
}

/// 用独立实现的 SHA-256 复核链公式，避免「实现自证自话」。
#[test]
fn event_hash_matches_the_spec_formula_recomputed_independently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    seed(&path, 3);
    let sink = FileAuditSink::new(&path).unwrap();
    let events = sink.events().unwrap();
    assert_eq!(events.len(), 3);

    for event in &events {
        let integrity = event.integrity.as_ref().unwrap();
        let payload = canonical_payload(event).unwrap();
        assert!(
            !payload.contains(INTEGRITY_FIELD),
            "EventHash 不得把自身字段算进去，否则自指"
        );
        let mut hasher = Sha256::new();
        hasher.update(payload.as_bytes());
        hasher.update(integrity.previous_event_hash.as_bytes());
        let independent: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(independent.len(), 64, "SHA-256 摘要必须 64 位十六进制");
        assert_eq!(independent, integrity.event_hash);
        assert_eq!(
            integrity.event_hash,
            seal_payload(&payload, &integrity.previous_event_hash)
        );
    }
}

/// 计划验收项 1：篡改中间记录 → 校验失败 + 断链定位。
#[test]
fn tampering_with_a_middle_record_fails_verification_and_locates_the_break() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    seed(&path, 6);
    tamper(&path, 3, "target", "pid=HACKED");

    // 打开即校验（§15.2-7 定期验证的落点）：不需要等谁来手动跑
    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.recovery_report().expect("打开时必须产出报告");
    assert!(!report.is_intact(), "内容被改写却仍判定完好即为失效");
    let break_point = report.first_tamper().expect("必须检出篡改");
    assert_eq!(break_point.reason, BreakReason::Rewritten);
    assert_eq!(break_point.index, 3, "断点必须定位到被改的那一行");
    assert_eq!(break_point.sequence, Some(4), "同时给出链上序号");
    assert_eq!(
        break_point.chain_id.as_deref(),
        Some(sink.chain_id().as_str())
    );
    assert_eq!(
        break_point.event_id,
        Some(sink.events().unwrap()[3].event_id),
        "必须能指到具体记录身份"
    );
    assert_eq!(
        break_point.expected.as_deref(),
        Some(meta(&report, 3).event_hash.as_str()),
        "期望值是文件里记录的哈希"
    );
    assert_ne!(
        break_point.found.as_deref(),
        break_point.expected.as_deref()
    );
    // 载荷哈希指向自身，不影响后续链接：应当只报这一处，便于人工定位范围
    assert_eq!(report.breaks.len(), 1);
    assert_eq!(report.verified, 5, "其余 5 条仍可校验通过");
    assert_eq!(
        sink.health(),
        AuditHealth::Degraded,
        "发现断链后不得继续声称审计正常（§16.7）"
    );
}

/// 删除中间记录：链接与序列号两个维度都要能发现。
#[test]
fn deleting_a_record_breaks_the_link_and_leaves_a_sequence_gap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let mut all = seed(&path, 5);
    all.remove(1);
    store(&path, &all);

    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.verify().unwrap();
    assert!(!report.is_intact());
    let reasons: BTreeSet<BreakReason> = report.breaks.iter().map(|b| b.reason).collect();
    assert!(
        reasons.contains(&BreakReason::ChainMismatch),
        "后继记录的前序哈希指向被删记录：{report:?}"
    );
    assert!(
        reasons.contains(&BreakReason::SequenceGap),
        "序列号跳号必须被检出：{report:?}"
    );
    let first = report.first_tamper().unwrap();
    assert_eq!(first.index, 1, "断链位置应指向被删记录的下一条");
    assert_eq!(
        first.expected.as_deref(),
        Some(meta(&report, 0).event_hash.as_str())
    );
}

/// 插入一条「无视既有链头」的记录：新链头之后的所有链接都会错。
#[test]
fn inserting_a_record_that_ignores_the_existing_chain_head_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let mut all = seed(&path, 4);
    // 攻击者知道链公式，但本机账本是全新的：前序哈希退回 GENESIS
    let dims = ChainDimensions::for_stream("local");
    let mut rogue_ledger = ChainLedger::new();
    let intruder = event("pid=INTRUDER")
        .sealed(&mut rogue_ledger, &dims)
        .unwrap();
    all.splice(2..2, [intruder.to_json_line().unwrap()]);
    store(&path, &all);

    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.verify().unwrap();
    assert!(!report.is_intact());
    let mismatch = report
        .breaks
        .iter()
        .find(|b| b.reason == BreakReason::ChainMismatch)
        .expect("插入记录必须被检出");
    assert_eq!(mismatch.index, 2, "插入点即断点");
    assert_eq!(
        mismatch.expected.as_deref(),
        Some(meta(&report, 1).event_hash.as_str()),
        "报错要给出「本该接哪条」"
    );
    assert_eq!(
        mismatch.found.as_deref(),
        Some(GENESIS_HASH),
        "外来记录的前序退回链头，正说明它没接在本机链上"
    );
    // 插入使原链断成两段，因此断点不止一处
    assert!(report.breaks.len() >= 2, "{:?}", report.breaks);
}

/// 重排两条记录：内容哈希都没变，仅顺序变了也必须被发现。
#[test]
fn reordering_two_records_breaks_the_chain_even_without_content_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let mut all = seed(&path, 5);
    all.swap(1, 2);
    store(&path, &all);

    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.verify().unwrap();
    assert!(!report.is_intact(), "行序即链序，重排必须被发现");
    assert!(report
        .breaks
        .iter()
        .any(|b| b.reason == BreakReason::ChainMismatch));
    // 每条记录自身载荷完好，所以不该出现「内容被改写」的误导结论
    assert!(!report
        .breaks
        .iter()
        .any(|b| b.reason == BreakReason::Rewritten));
}

/// §16.5：同一 Event ID 出现两次是重放，不是两次独立操作。
#[test]
fn replayed_record_is_flagged_and_the_writer_refuses_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let mut all = seed(&path, 3);
    let duplicated = all[1].clone();
    all.insert(2, duplicated);
    store(&path, &all);

    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.verify().unwrap();
    let duplicate = report
        .breaks
        .iter()
        .find(|b| b.reason == BreakReason::Duplicate)
        .expect("重放记录必须被检出");
    assert_eq!(duplicate.index, 2);
    assert!(!report.is_intact());

    // 写入侧同样拒绝：重开后的账本记得已写过的 Event ID
    let pristine = dir.path().join("clean.jsonl");
    let writer = FileAuditSink::new(&pristine).unwrap();
    let written = writer.append(&event("pid=7")).unwrap();
    let original = writer.events().unwrap().into_iter().next().unwrap();
    assert_eq!(written.sequence, 1);
    let err = writer.append(&original).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    assert_eq!(err.exit_code(), ExitCode::AuditFailure);
    assert_eq!(writer.count(), 1, "被拒的重放不得推进链");
    assert!(writer.verify().unwrap().is_intact());
}

/// 剥掉 Integrity Metadata 的记录：算「无法证明」，不算「已篡改」（§15.8）。
#[test]
fn stripped_metadata_is_reported_as_unprovable_not_as_tampering() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let mut all = seed(&path, 3);
    let mut parsed: serde_json::Value = serde_json::from_str(&all[2]).unwrap();
    parsed.as_object_mut().unwrap().remove(INTEGRITY_FIELD);
    all[2] = serde_json::to_string(&parsed).unwrap();
    store(&path, &all);

    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.verify().unwrap();
    assert_eq!(report.unsigned, 1);
    assert_eq!(report.verified, 2);
    assert!(report
        .breaks
        .iter()
        .any(|b| b.reason == BreakReason::Unsigned && b.index == 2));
    assert_eq!(
        report.first_tamper(),
        None,
        "被剥掉元数据是「无法证明」，不是可实证的篡改（§15.8）"
    );
    assert!(report.is_intact());
    assert!(report.has_findings(), "但仍必须作为发现项暴露");
    assert_eq!(sink.health(), AuditHealth::Degraded);
}

/// 计划验收项 2：并发追加必须产出「链序 == 行序」的单条连续链。
#[test]
fn concurrent_appends_produce_one_contiguous_chain_in_file_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let sink = Arc::new(FileAuditSink::new(&path).unwrap());
    let threads = 8;
    let per_thread = 25;

    let handles: Vec<_> = (0..threads)
        .map(|thread| {
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || {
                for tick in 0..per_thread {
                    let target = format!("pid={} tick={thread}-{tick}", 2000 + tick);
                    let confirmation = sink.append(&event(&target)).expect("并发追加不得失败");
                    assert!(confirmation.durable, "文件 sink 必须承诺落盘");
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }

    let total = threads * per_thread;
    let report = sink.verify().unwrap();
    assert_eq!(report.len(), total);
    assert_eq!(report.verified, total, "{}", report.summary());
    assert!(report.is_intact(), "{}", report.summary());
    assert!(report.breaks.is_empty(), "{:?}", report.breaks);
    assert_eq!(report.chains, 1, "同一审计流只能有一条链");

    let sequences: BTreeSet<u64> = (0..total).map(|i| meta(&report, i).sequence).collect();
    assert_eq!(sequences.len(), total, "序列号不得重复");
    assert_eq!(sequences.first(), Some(&1));
    assert_eq!(sequences.last(), Some(&(total as u64)));

    // 最关键的一条：文件行序与哈希链顺序一致（锁内封印 + 锁外写盘会破坏它）
    for pair in report.ordered.windows(2) {
        let left = pair[0].integrity.as_ref().unwrap();
        let right = pair[1].integrity.as_ref().unwrap();
        assert_eq!(
            right.previous_event_hash, left.event_hash,
            "行序与链序不一致：并发写把链写断了"
        );
        assert_eq!(right.sequence, left.sequence + 1);
    }
    assert_eq!(sink.count(), total);
    assert_eq!(sink.write_failures(), 0);
}

/// `SecuredAuditLog` 在多线程下同样不得产出断链。
#[test]
fn secured_log_serialises_concurrent_writers_through_a_shared_sink() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secured.jsonl");
    let log = Arc::new(SecuredAuditLog::new(Arc::new(
        FileAuditSink::new(&path).unwrap(),
    )));

    let handles: Vec<_> = (0..4)
        .map(|thread| {
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                for tick in 0..20 {
                    log.append(&event(&format!("pid=3000 t{thread}-{tick}")))
                        .expect("共享审计日志写入必须成功");
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }

    let report = log.verify().unwrap();
    assert_eq!(report.verified, 80);
    assert!(report.is_intact(), "{}", report.summary());
    assert_eq!(log.health(), AuditHealth::Normal);
    assert_eq!(log.failures(), 0);
}

/// 计划验收项 3：写入失败必须让受保护操作失败，且不留下半成品记录。
#[cfg(unix)]
#[test]
fn a_write_failure_blocks_the_protected_operation_and_keeps_the_chain_clean() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("failclosed.jsonl");
    let sink = Arc::new(FileAuditSink::new(&path).unwrap());
    sink.append(&event("pid=1")).unwrap();
    let log = SecuredAuditLog::new(Arc::clone(&sink) as Arc<dyn AuditSink>);

    // 把文件改成只读：下一次追加必然失败
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    let err = log.append(&event("pid=2")).expect_err("写失败必须上抛");
    assert_eq!(err.exit_code(), ExitCode::AuditFailure);
    assert_eq!(err.exit_code().as_i32(), 16, "JPA-06-002 §23.1 退出码");
    assert_eq!(log.health(), AuditHealth::CriticalFailure);
    assert_eq!(lines(&path).len(), 1, "失败不得留下半行或空行");
    assert_eq!(sink.write_failures(), 1);
    let on_disk: Vec<AuditEvent> = lines(&path)
        .iter()
        .map(|line| AuditEvent::from_json_line(line).unwrap())
        .collect();
    assert!(
        verify_events(&on_disk).is_intact(),
        "回滚后既有链必须仍然自洽"
    );
    assert_eq!(
        on_disk[0].integrity.as_ref().unwrap().sequence,
        1,
        "失败的写入不得占用链上序号（否则重启后自造 SequenceGap）"
    );

    // 闸门：审计不可靠时禁止启动新的高风险操作（§16.4 第 1 条）
    for operation in CriticalOperation::ALL {
        let outcome = log.ensure_can_start(operation);
        if operation.must_not_be_blocked() {
            assert!(outcome.is_ok(), "{operation:?} 不得被审计故障阻断");
        } else {
            assert!(outcome.is_err(), "{operation:?} 必须被阻断");
        }
    }

    // 紧急停止：即使审计写不进去也必须留下记录——落不进链就进本地缓冲（§16.4 第 2/3 条）
    let buffer_path = dir.path().join("emergency.jsonl");
    let log = log.with_emergency_buffer(EmergencyBuffer::with_file(&buffer_path));
    let stop = AuditEvent::new(
        "secops",
        AuditAction::EmergencyStop,
        "pid=2",
        AuditOutcome::Allowed,
    );
    let outcome = log.record_emergency_stop(&stop);
    assert!(outcome.delayed(), "文件只读时应转入本地缓冲");
    assert!(outcome.preserved());
    assert!(buffer_path.exists(), "缓冲必须落盘，否则进程退出即丢失");
    assert_eq!(log.pending(), 1);

    // 恢复可写后补传：补传记录本身也要接上链
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let flushed = log.flush_emergency_buffer().unwrap();
    assert_eq!(flushed, 1);
    assert_eq!(log.pending(), 0);
    let report = log.verify().unwrap();
    assert_eq!(report.verified, 2, "首条 + 补传的一条");
    assert!(report.is_intact(), "{}", report.summary());
    assert_eq!(report.len(), 2);
}

/// 内存 sink 必须诚实标注「未落盘」，避免被当成持久化证据。
#[test]
fn memory_sink_reports_itself_as_non_durable() {
    let sink = MemoryAuditSink::new();
    let confirmation = sink.append(&event("pid=9")).unwrap();
    assert!(!confirmation.durable);
    assert_eq!(confirmation.sequence, 1);
    let log = SecuredAuditLog::new(Arc::new(sink));
    let degradation = log.degradation_report();
    // §16.7 四问必须以可读答复呈现，而不是只给一个布尔
    assert_eq!(degradation.health, AuditHealth::Normal);
    assert!(
        degradation.still_reliable.contains("全部事件"),
        "{degradation:?}"
    );
    assert!(degradation.blocked.is_empty());
    assert_eq!(degradation.pending_replay, 0);
}

/// §15.7 时间窗口校验：窗口起点的邻居在窗口外，只能记「无法判定」。
#[test]
fn window_verification_marks_the_head_instead_of_claiming_a_break() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("window.jsonl");
    let dims = ChainDimensions::for_stream("local");
    let mut ledger = ChainLedger::new();
    let base = 1_760_000_000_000_i64;
    let mut sealed_events = Vec::new();
    for index in 0..6 {
        let at = Timestamp::from_unix_millis(base + index * 1_000);
        let event = event(&format!("pid={index}"))
            .with_occurred_at(at)
            .sealed(&mut ledger, &dims)
            .unwrap();
        sealed_events.push(event.to_json_line().unwrap());
    }
    store(&path, &sealed_events);

    let sink = FileAuditSink::new(&path).unwrap();
    assert!(sink.verify().unwrap().is_intact(), "整链校验必须通过");

    let report = verify_window(&sink.events().unwrap(), base + 3_000, base + 5_500);
    assert_eq!(report.len(), 3, "窗口内三条");
    assert_eq!(report.verified, 3);
    assert_eq!(report.boundary_unverified, 1, "窗口首条的前序在窗口外");
    assert!(
        report.breaks.iter().all(|b| !b.reason.is_tamper()),
        "边界不可判定不得被当成断链：{:?}",
        report.breaks
    );

    // 单事件校验只能发现内容改写，不能证明链连续性
    let events = sink.events().unwrap();
    assert!(jpa_audit::integrity::verify_event(&events[0]).is_ok());
    let mut broken = events[0].clone();
    broken.target = "pid=FORGED".to_string();
    assert_eq!(
        jpa_audit::integrity::verify_event(&broken)
            .unwrap_err()
            .reason,
        BreakReason::Rewritten
    );
    let orphan = verify_window(&events[4..], base + 4_000, base + 6_000);
    assert_eq!(orphan.boundary_unverified, 1);
    assert_eq!(verify_events(&[]).len(), 0);
}

/// §15.4：多条审计流写进同一文件也应各自成链、互不误判。
#[test]
fn independent_streams_chain_separately_inside_one_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("multi.jsonl");
    let cli = FileAuditSink::with_dimensions(&path, ChainDimensions::for_stream("cli")).unwrap();
    let desktop =
        FileAuditSink::with_dimensions(&path, ChainDimensions::for_stream("desktop")).unwrap();
    for tick in 0..4 {
        cli.append(&event(&format!("cli-{tick}"))).unwrap();
        desktop.append(&event(&format!("desktop-{tick}"))).unwrap();
    }
    let report = cli.verify().unwrap();
    assert_eq!(report.chains, 2, "两条流各自成链");
    assert!(report.is_intact(), "{}", report.summary());
    assert_eq!(report.verified, 8);
    let cli_sequences: Vec<u64> = report
        .ordered
        .iter()
        .filter(|e| e.integrity.as_ref().unwrap().chain_id == cli.chain_id())
        .map(|e| e.integrity.as_ref().unwrap().sequence)
        .collect();
    assert_eq!(cli_sequences, vec![1, 2, 3, 4]);
    // 新进程重开：两条链都要从各自链头恢复，`recovery_report` 是打开即算的快照
    let reopened =
        FileAuditSink::with_dimensions(&path, ChainDimensions::for_stream("agent")).unwrap();
    let recovered = reopened.recovery_report().expect("打开即校验");
    assert_eq!(recovered.verified, 8, "既有 8 条全部可校验");
    assert_eq!(recovered.chains, 2);
    assert!(recovered.is_intact(), "{}", recovered.summary());
    reopened.append(&event("agent-1")).unwrap();
    let after = reopened.verify().unwrap();
    assert!(after.is_intact(), "{}", after.summary());
    assert_eq!(
        after
            .ordered
            .iter()
            .filter(|e| e.integrity.as_ref().unwrap().chain_id == reopened.chain_id())
            .map(|e| e.integrity.as_ref().unwrap().sequence)
            .collect::<Vec<u64>>(),
        vec![1],
        "新流另起链头，不得续到别人的序列上"
    );
}

/// §15.8 能力边界：整体截断在纯本机链上无法发现，必须把这条限制写进代码与文档。
#[test]
fn whole_tail_truncation_is_not_detectable_locally_and_the_limit_is_registered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("truncate.jsonl");
    let all = seed(&path, 6);
    store(&path, &all[..3]);

    let sink = FileAuditSink::new(&path).unwrap();
    let report = sink.verify().unwrap();
    assert!(report.is_intact(), "如实记录限制：截断尾部不会触发任何断点");
    assert_eq!(report.verified, 3);
    assert_eq!(report.unsigned, 0);
    // 因此「防篡改」的主张必须受限，未实现项要能被外部查到
    let registered = NOT_IMPLEMENTED
        .iter()
        .map(|(item, _)| *item)
        .collect::<Vec<_>>()
        .join(" / ");
    assert!(
        registered.contains("Merkle") || registered.contains("默克尔"),
        "Merkle Root 未实现必须登记：{registered}"
    );
    assert!(
        registered.contains("锚定") || registered.contains("签名"),
        "外部签名与锚定未实现必须登记：{registered}"
    );
    for (item, reason) in NOT_IMPLEMENTED {
        assert!(!item.is_empty());
        assert!(
            reason.contains("§") || reason.contains("未实现"),
            "登记项要说明依据：{item} -> {reason}"
        );
    }
    assert!(
        !NOT_IMPLEMENTED.is_empty(),
        "能力缺口必须显式登记，不得沉默"
    );
}
