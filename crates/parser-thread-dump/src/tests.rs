// 搬迁自 P2 的同名单元用例模块（断言与夹具未改）。
// 本文件被 lib.rs 以 `include!` 拼到 crate 根，因此不得写 `//!` 内部文档。

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_parser_core::detector::detect_issue;
    use crate::ir::ParsedRecord;
    use crate::sink::MemorySink;

    /// **真实样本**编译期内联：路径写错或样本被删都会直接编译失败，
    /// 比运行时 `if path.exists() else return` 的静默跳过强得多。
    const GD003: &str = include_str!(
        "../../../tests/fixtures/threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt"
    );

    fn parse_text(text: &str) -> (ParseReport, MemorySink) {
        let options = ParseOptions {
            batch_size: 4,
            ..options_default()
        };
        let mut sink = MemorySink::new();
        let report = ThreadDumpParser::new()
            // `Bytes: From<&str>` 只对 `'static` 成立，这里必须给 owned 副本
            .parse(ParserInput::memory(text.to_string()), options, &mut sink)
            .expect("解析应成功");
        (report, sink)
    }

    fn typed<'a>(sink: &'a MemorySink, kind: &str) -> Vec<&'a ParsedRecord> {
        sink.records()
            .into_iter()
            .filter(|record| record.record_type == kind)
            .collect()
    }

    fn field<'a>(record: &'a ParsedRecord, key: &str) -> Option<&'a str> {
        record.payload.field(key)
    }

    fn options_default() -> ParseOptions {
        ParseOptions::default()
    }

    /// 单份最小 dump（含标题、时刻、两个线程）。
    fn single_dump() -> String {
        "78006:
2026-11-28 22:29:04
Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"main\" #1 [10243] prio=5 os_prio=31 cpu=259.57ms elapsed=10.21s tid=0x00000001029baab0 nid=10243 waiting on condition  [0x000000016d752000]
   java.lang.Thread.State: TIMED_WAITING (sleeping)
        at java.lang.Thread.sleep0(java.base@21.0.2/Native Method)
        at Demo.main(Demo.java:12)

   Locked ownable synchronizers:
        - None

\"VM Thread\" os_prio=31 cpu=9.60ms elapsed=10.20s tid=0x00000001029c99b0 nid=17667 runnable

JNI global refs: 48, weak refs: 4
"
        .to_string()
    }

    /// 两份拼接的 dump，用于 §10.4 四层与状态转移候选。
    fn two_snapshots() -> String {
        format!(
            "{}\n{}",
            single_dump(),
            "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"main\" #1 [10243] prio=5 os_prio=31 cpu=559.57ms elapsed=12.21s tid=0x00000001029baab0 nid=10243 waiting for monitor entry  [0x000000016d752000]
   java.lang.Thread.State: BLOCKED (on object monitor)
        at Demo.run(Demo.java:20)
        - waiting to lock <0x000000034da1d738> (a java.lang.Object)

   Locked ownable synchronizers:
        - None
"
        )
    }

    #[test]
    fn header_parses_hotspot_fields_and_keeps_unknown_attributes() {
        let line = "\"workload-lock-contender-0\" #36 [41731] daemon prio=5 os_prio=31 cpu=0.86ms elapsed=9.89s tid=0x0000000787293800 nid=41731 waiting for monitor entry  [0x0000000171bf6000]";
        let header = ThreadHeader::parse(line).expect("线程头应可解析");
        assert_eq!(header.name, "workload-lock-contender-0");
        assert_eq!(header.java_thread_id, Some(36));
        assert_eq!(header.bracket_id, Some(41731));
        assert_eq!(header.daemon, Some(true));
        assert_eq!(header.priority, Some(5));
        assert_eq!(header.os_priority, Some(31));
        assert_eq!(header.cpu_ns, Some(860_000));
        assert_eq!(header.elapsed_ns, Some(9_890_000_000));
        assert_eq!(header.thread_address.as_deref(), Some("0x0000000787293800"));
        assert_eq!(header.native_thread_id.as_deref(), Some("41731"));
        assert_eq!(
            header.description.as_deref(),
            Some("waiting for monitor entry"),
            "描述位是 OS 语义，必须与 Java 状态分开"
        );
        assert_eq!(
            header.stack_address.as_deref(),
            Some("0x0000000171bf6000"),
            "行尾 `[0x..]` 是栈地址，不是线程 ID"
        );
        assert!(header.unknown_attributes.is_empty());

        // §6.2 未知字段：未来 JDK 新增属性必须保留并报告，不得吞掉
        let future = "\"t\" #7 prio=5 newfancy=42 tid=0x1 nid=2 runnable";
        let header = ThreadHeader::parse(future).unwrap();
        assert_eq!(
            header.unknown_attributes,
            vec![("newfancy".into(), "42".into())]
        );
    }

    #[test]
    fn native_thread_id_keeps_decimal_spelling() {
        // macOS/JDK 21 的 `nid=10243` 是十进制。若按十六进制解会变成 66627，
        // 与 OS 线程号完全对不上——因此该字段存原文而不是数值。
        let header = ThreadHeader::parse("\"main\" #1 nid=10243 tid=0x1 prio=5").unwrap();
        assert_eq!(header.native_thread_id.as_deref(), Some("10243"));
        let header = ThreadHeader::parse("\"main\" #1 nid=0x2e03 tid=0x1 prio=5").unwrap();
        assert_eq!(header.native_thread_id.as_deref(), Some("0x2e03"));
    }

    #[test]
    fn seven_states_parse_and_unknown_is_a_real_slot() {
        assert_eq!(ThreadState::ALL.len(), 7, "§10.3 恰好七档");
        for state in ThreadState::ALL {
            assert_eq!(
                ThreadState::parse(state.label()),
                Some(state),
                "档位标签必须能回解为自身"
            );
        }
        // 大小写不敏感（部分 JVM 输出小写描述）
        assert_eq!(
            ThreadState::parse("timed_waiting"),
            Some(ThreadState::TimedWaiting)
        );
        // `ZOMBIE`/`SLEEPING` 不是 §10.3 档位：返回 None 而不是硬塞进 UNKNOWN
        assert_eq!(ThreadState::parse("SLEEPING"), None);
        assert_eq!(ThreadState::parse(""), None);

        let (state, note) =
            ThreadState::from_state_line("   java.lang.Thread.State: TIMED_WAITING (sleeping)")
                .unwrap();
        assert_eq!(state, ThreadState::TimedWaiting);
        assert_eq!(note.as_deref(), Some("sleeping"), "等待原因必须单独保留");
        let (state, note) =
            ThreadState::from_state_line("java.lang.Thread.State: RUNNABLE").unwrap();
        assert_eq!(state, ThreadState::Runnable);
        assert_eq!(note, None);
        assert!(ThreadState::from_state_line("java.lang.Thread.State: (broken)").is_none());
    }

    /// §10.3 第二、三句的守护：任何档位都不得被读成「正在占用 CPU」。
    #[test]
    fn runnable_never_implies_cpu_running() {
        for state in ThreadState::ALL {
            assert!(
                !state.implies_cpu_running(),
                "{state:?} 不得推断为 CPU_RUNNING（RUNNABLE 是 JVM 层状态）"
            );
        }
        // 并且该结论必须落到 THREAD_STATE 记录的字段里，让下游无法绕过
        let (_, sink) = parse_text(&single_dump());
        for record in typed(&sink, record_type::THREAD_STATE) {
            assert_eq!(
                field(record, "implies_cpu_running"),
                Some("false"),
                "§10.3 禁令必须随记录一起交付"
            );
        }
    }

    #[test]
    fn vm_thread_runnable_suffix_is_not_a_java_state() {
        let (report, sink) = parse_text(&single_dump());
        let blocks: Vec<&ParsedRecord> = typed(&sink, record_type::THREAD_SNAPSHOT);
        let vm = blocks
            .iter()
            .find(|record| {
                matches!(&record.payload, ParsedPayload::ThreadSnapshot(snapshot)
                    if snapshot.thread_name == "VM Thread")
            })
            .expect("应解析到 VM Thread");
        let ParsedPayload::ThreadSnapshot(snapshot) = &vm.payload else {
            unreachable!()
        };
        assert_eq!(
            snapshot.java_state.as_deref(),
            Some("UNKNOWN"),
            "无 State 行只能落 §10.3 UNKNOWN，不得用行尾 runnable 充当"
        );
        assert!(
            vm.quality
                .issues
                .iter()
                .any(|issue| issue.code == td_issue::NO_JAVA_STATE),
            "缺少 Java 状态必须可见"
        );
        assert_eq!(snapshot.frames.len(), 0);
        assert_eq!(snapshot.daemon, None, "未写 daemon 不等于 daemon=false");
        assert!(!report.counts.is_clean());
    }

    #[test]
    fn virtual_thread_name_does_not_make_it_virtual() {
        // 真样本反例：`"VirtualThread-unparker"` 是 JDK 自己建的**平台**线程
        let header = ThreadHeader::parse(
            "\"VirtualThread-unparker\" #53 daemon prio=5 os_prio=31 cpu=12.05ms elapsed=9.88s tid=0x00000007872a3800 nid=38659 waiting on condition",
        )
        .unwrap();
        assert_eq!(
            header.classify(false),
            ThreadKind::Platform,
            "§10.5 判据是命名格式与挂载证据，不是名字里有没有 Virtual"
        );
        // 真虚拟线程：`virtual#N` 命名
        let virtual_header =
            ThreadHeader::parse("\"virtual#0\"  prio=5 tid=0x0 nid=0 waiting on condition")
                .unwrap();
        assert_eq!(virtual_header.classify(false), ThreadKind::Virtual);
        // 载体线程：名为 CarrierThread，或块内有挂载证据
        let carrier = ThreadHeader::parse("\"CarrierThread\" tid=0x1 nid=2 runnable").unwrap();
        assert_eq!(carrier.classify(false), ThreadKind::Carrier);
        assert_eq!(carrier.classify(true), ThreadKind::Carrier);
        let platform =
            ThreadHeader::parse("\"workload-worker-0\" #29 tid=0x3 nid=4 prio=5").unwrap();
        assert_eq!(
            platform.classify(true),
            ThreadKind::Carrier,
            "挂载证据优先于 tid"
        );
        // 三者都不是 Unmarked；无任何可识别证据时才 Unmarked
        let bare = ThreadHeader::parse("\"mystery-thread\" prio=5").unwrap();
        assert_eq!(bare.classify(false), ThreadKind::Unmarked);
    }

    #[test]
    fn carrier_state_does_not_leak_to_virtual_threads() {
        // 载体线程块内 `parking to wait for <0x..> (a java.lang.VirtualThread)` 是
        // §10.5 的挂载证据；解析器必须标记 Carrier 并显式声明「不可外推」
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"ForkJoinPool-1-worker-1\" #41 daemon prio=5 os_prio=31 cpu=8.00ms elapsed=9.88s tid=0x00000007872a1500 nid=41219 waiting on condition  [0x0000000172426000]
   java.lang.Thread.State: WAITING (parking)
        at jdk.internal.misc.Unsafe.park(java.base@21.0.2/Native Method)
        - parking to wait for  <0x000000034da13c98> (a java.lang.VirtualThread)
";
        let (report, sink) = parse_text(text);
        let states = typed(&sink, record_type::THREAD_ENTITY);
        assert!(states
            .iter()
            .any(|record| { field(record, "thread_kind") == Some("CARRIER") }));
        let snapshot = typed(&sink, record_type::THREAD_SNAPSHOT)
            .into_iter()
            .next()
            .unwrap();
        assert!(
            snapshot
                .quality
                .issues
                .iter()
                .any(|issue| issue.code == td_issue::VIRTUAL_MOUNT_UNKNOWN),
            "载体线程必须带「不得外推」问题码"
        );
        assert!(snapshot
            .quality
            .uncertainty
            .iter()
            .any(|text| text.contains("§10.5")));
        assert_eq!(
            field(
                typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)
                    .into_iter()
                    .next()
                    .unwrap(),
                "carrier_thread_count"
            ),
            Some("1")
        );
        assert_eq!(report.support.label(), "FULL");
    }

    #[test]
    fn locked_monitor_between_frames_is_not_lost() {
        // 真样本形态：`- locked` 夹在 `at` 帧中间，按「锁行自成一段」的假设会漏掉
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"workload-lock-holder\" #35 [35075] daemon prio=5 os_prio=31 cpu=0.62ms elapsed=9.89s tid=0x0000000787293100 nid=35075 waiting on condition  [0x00000001719ea000]
   java.lang.Thread.State: TIMED_WAITING (sleeping)
        at java.lang.Thread.sleep0(java.base@21.0.2/Native Method)
        at FixedWorkload.holdLock(FixedWorkload.java:202)
        - locked <0x000000034da1d738> (a java.lang.Object)
        at FixedWorkload.run(FixedWorkload.java:81)

   Locked ownable synchronizers:
        - <0x00000007401c80b8> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)
";
        let (report, sink) = parse_text(text);
        assert_eq!(
            typed(&sink, record_type::LOCK_OWNERSHIP).len(),
            2,
            "监视器 + ownable 各一条"
        );
        // 关键回归：`0x` 前缀解析失败会让 `- locked` 退化成未归类行（锁分析直接空掉）
        assert!(
            typed(&sink, record_type::LOG_LINE).is_empty(),
            "本例每一行都有语义归属，不应产生兜底行"
        );
        assert!(
            !report.issues.iter().any(|issue| {
                issue.code == issue_codes::UNKNOWN_SEMANTIC_FIELD
                    && issue.message.contains("- locked")
            }),
            "`- locked` 必须进 §10.6 Lock Ownership 而不是未归类行"
        );
        let ownership = typed(&sink, record_type::LOCK_OWNERSHIP);
        assert!(ownership.iter().any(|record| {
            field(record, "lock_address") == Some("0x000000034da1d738")
                && field(record, "lock_class") == Some("java.lang.Object")
                && field(record, "monitor_kind") == Some("HELD")
        }));
        assert!(ownership.iter().any(|record| {
            field(record, "synchronizer").is_some_and(|value| value.contains("ReentrantLock"))
        }));
        // 帧序保留（调用序即分析依据）
        let stack = typed(&sink, record_type::THREAD_STACK);
        assert_eq!(field(stack[0], "frame_count"), Some("3"));
        assert_eq!(
            field(stack[0], "top_frame"),
            Some("at java.lang.Thread.sleep0(java.base@21.0.2/Native Method)")
        );
        assert_eq!(stack[0].record_type, record_type::THREAD_STACK);
    }

    #[test]
    fn waiting_to_lock_becomes_lock_wait_with_explicit_unknown_owner() {
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"workload-lock-contender-0\" #36 [41731] daemon prio=5 tid=0x0000000787293800 nid=41731 waiting for monitor entry  [0x0000000171bf6000]
   java.lang.Thread.State: BLOCKED (on object monitor)
        at FixedWorkload.contendLock(FixedWorkload.java:211)
        - waiting to lock <0x000000034da1d738> (a java.lang.Object)
";
        let (_, sink) = parse_text(text);
        let waits = typed(&sink, record_type::LOCK_WAIT);
        assert_eq!(waits.len(), 1);
        assert_eq!(field(waits[0], "monitor_kind"), Some("WAITING_TO_LOCK"));
        assert_eq!(
            field(waits[0], "owner_of_waited_lock"),
            Some("UNKNOWN"),
            "单份快照不得凭空给出持有者（§10.6）"
        );
        assert!(waits[0]
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == td_issue::LOCK_OWNER_UNKNOWN));
        assert_eq!(
            waits[0].payload.field("lock_class"),
            Some("java.lang.Object")
        );
        let states = typed(&sink, record_type::THREAD_STATE);
        assert_eq!(field(states[0], "state"), Some("BLOCKED"));
        assert_eq!(field(states[0], "state_note"), Some("on object monitor"));
    }

    #[test]
    fn identity_refuses_name_only_merge() {
        // §10.4 末句：线程名不能单独作唯一身份
        let header = ThreadHeader::parse("\"mystery-thread\" prio=5").unwrap();
        let identity = ThreadIdentity::from_block(&header, 0, None);
        assert!(identity.name_only());
        assert_eq!(identity.key(), None, "只有名称时不得给出跨快照可复用的键");
        // 有 pid 但只有名称，同样不给键（pid 不是线程标识）
        let identity = ThreadIdentity::from_block(&header, 0, Some("pid-78006"));
        assert_eq!(identity.key(), None);

        let header = ThreadHeader::parse("\"worker\" #29 tid=0x7 nid=41 prio=5").unwrap();
        let identity = ThreadIdentity::from_block(&header, 1, Some("pid-78006"));
        assert_eq!(identity.key().as_deref(), Some("pid-78006/jid-29"));
        assert!(!identity.name_only());
        // 改名但 ID 不变 → 同一身份（把名字拼进键就会误判成两个实体）
        let renamed = ThreadHeader::parse("\"worker-2\" #29 tid=0x7 nid=41 prio=5").unwrap();
        let other = ThreadIdentity::from_block(&renamed, 2, Some("pid-78006"));
        assert_eq!(identity.key(), other.key());

        let (report, sink) = parse_text(
            "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"nameless\" prio=5 os_prio=31 tid= nid= runnable
",
        );
        let _ = report;
        let _ = sink;
    }

    #[test]
    fn single_snapshot_emits_no_transition_candidate() {
        let (report, sink) = parse_text(&single_dump());
        assert_eq!(typed(&sink, record_type::THREAD_SESSION).len(), 1);
        assert_eq!(typed(&sink, record_type::THREAD_DUMP_SNAPSHOT).len(), 1);
        assert_eq!(
            typed(&sink, record_type::THREAD_STATE_TRANSITION).len(),
            0,
            "只有一份快照时不存在可观测的状态变化，不得凭空产出候选"
        );
        let session = typed(&sink, record_type::THREAD_SESSION)[0];
        assert_eq!(field(session, "snapshot_count"), Some("1"));
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::MISSING_REQUIRED_FIELD
                && issue.message.contains("长期死锁")));
    }

    #[test]
    fn multi_snapshot_produces_transition_candidates_as_inferred() {
        let (report, sink) = parse_text(&two_snapshots());
        let sessions = typed(&sink, record_type::THREAD_SESSION);
        assert_eq!(sessions.len(), 1, "会话只有一个");
        assert_eq!(field(sessions[0], "snapshot_count"), Some("2"));
        let snapshots = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT);
        assert_eq!(snapshots.len(), 2);
        assert_eq!(field(snapshots[0], "thread_count"), Some("2"));
        // 第二份快照只有 1 个线程
        assert_eq!(field(snapshots[1], "thread_count"), Some("1"));

        let transitions = typed(&sink, record_type::THREAD_STATE_TRANSITION);
        assert_eq!(transitions.len(), 1, "main 由 TIMED_WAITING 变 BLOCKED");
        assert_eq!(field(transitions[0], "from_state"), Some("TIMED_WAITING"));
        assert_eq!(field(transitions[0], "to_state"), Some("BLOCKED"));
        assert_eq!(field(transitions[0], "is_candidate"), Some("true"));
        assert_eq!(
            transitions[0].quality.state,
            jpa_kernel::QualityState::Inferred,
            "§10.4 是 Transition **Candidate**，标 Inferred 而非 VERIFIED"
        );
        assert_eq!(transitions[0].quality.completeness_percent, Some(50));
        assert_eq!(
            report.counts.success + report.counts.unknown,
            sink.record_count() as u64
        );
        // 本例只有「信息不足」类问题：两份拼接都在格式内，不应出现阻断级错误
        assert_eq!(report.counts.failed, 0, "格式内数据不得计入 failed");
        assert!(
            matches!(
                report.issues.iter().map(|issue| issue.severity).max(),
                Some(crate::error::IssueSeverity::Info)
                    | Some(crate::error::IssueSeverity::Warning)
            ),
            "出现 Error/Fatal 说明解析器把可用输入读坏了"
        );
    }

    #[test]
    fn no_deadlock_evidence_without_jvm_claim() {
        // 真样本里两个 BLOCKED 线程等同一把锁，但 JVM 未声明死锁
        let (report, sink) = parse_text(GD003);
        assert_eq!(
            typed(&sink, record_type::DEADLOCK_EVIDENCE).len(),
            0,
            "§10.6：不能仅凭单份快照自动断言死锁"
        );
        assert_eq!(
            field(
                typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0],
                "deadlock_section_count"
            ),
            Some("0")
        );
        assert!(!report
            .issues
            .iter()
            .any(|issue| issue.code == td_issue::UNPAIRED_DEADLOCK_SECTION));
    }

    #[test]
    fn jvm_reported_deadlock_becomes_evidence_only() {
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"deadlock-a\" #61 prio=5 tid=0x000000078740c000 nid=61001 waiting for monitor entry  [0x000000016d752000]
   java.lang.Thread.State: BLOCKED (on object monitor)
        at Demo.holdA(Demo.java:30)
        - waiting to lock <0x000000034da1d999> (a java.lang.Object)
        - locked <0x000000034da1d888> (a java.lang.Object)

Found one Java-level deadlock:
=============================
\"deadlock-a\":
  waiting to lock monitor 0x0000600001234000 (object 0x000000034da1d999, a java.lang.Object),
  which is held by \"deadlock-b\"
\"deadlock-b\":
  waiting to lock monitor 0x0000600005678000 (object 0x000000034da1d888, a java.lang.Object),
  which is held by \"deadlock-a\"

Found 1 deadlock.
";
        let (report, sink) = parse_text(text);
        let evidence = typed(&sink, record_type::DEADLOCK_EVIDENCE);
        assert_eq!(evidence.len(), 1);
        assert_eq!(field(evidence[0], "reported_by_jvm"), Some("true"));
        assert_eq!(field(evidence[0], "declared_deadlock_count"), Some("1"));
        assert_eq!(field(evidence[0], "wait_edge_count"), Some("2"));
        assert!(
            field(evidence[0], "assertion_scope").is_some_and(|value| value.contains("§10.6")),
            "证据记录必须自带结论边界说明"
        );
        assert!(
            field(evidence[0], "participants").is_some_and(|value| value.contains("deadlock-a"))
        );
        assert!(evidence[0]
            .quality
            .issues
            .iter()
            .all(|issue| issue.code != td_issue::UNPAIRED_DEADLOCK_SECTION));
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.message.contains("不足以断言系统存在长期死锁")));
    }

    #[test]
    fn truncated_deadlock_section_is_flagged_partial() {
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

Found one Java-level deadlock:
=============================
";
        let (_, sink) = parse_text(text);
        let evidence = typed(&sink, record_type::DEADLOCK_EVIDENCE);
        assert_eq!(evidence.len(), 1, "JVM 声明本身也是证据，不得整段丢弃");
        assert!(evidence[0]
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == td_issue::UNPAIRED_DEADLOCK_SECTION));
        assert!(evidence[0].is_partial());
        assert_eq!(evidence[0].quality.label(), "PARTIAL");
    }

    #[test]
    fn smr_length_cross_check_exposes_truncated_dump() {
        // JVM 自报 length 与实际状态行数不一致 → 必须报告而不是静默通过
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

Threads class SMR info:
_java_thread_list=0x00000007872b9800, length=34, elements={
0x00000001029baab0
}

\"main\" #1 prio=5 tid=0x00000001029baab0 nid=10243 runnable
   java.lang.Thread.State: RUNNABLE
        at Demo.main(Demo.java:1)
";
        let (report, sink) = parse_text(text);
        let snapshot = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0];
        assert_eq!(field(snapshot, "smr_java_thread_list_length"), Some("34"));
        assert_eq!(field(snapshot, "state_line_count"), Some("1"));
        assert_eq!(field(snapshot, "smr_matches_state_lines"), Some("false"));
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::INVALID_REFERENCE));
        assert!(snapshot
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::INVALID_REFERENCE));
        assert!(report
            .confidence_limit
            .as_deref()
            .is_some_and(|value| value.contains("截断")));
    }

    #[test]
    fn missing_dump_time_never_borrows_file_mtime() {
        let text = "Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing):

\"main\" #1 prio=5 tid=0x1 nid=2 runnable
   java.lang.Thread.State: RUNNABLE
        at Demo.main(Demo.java:1)
";
        let (report, sink) = parse_text(text);
        let snapshot = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0];
        assert!(snapshot
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == td_issue::MISSING_DUMP_TIME));
        assert!(snapshot.is_partial(), "无 dump 时刻的记录不得算完整成功");
        assert!(snapshot.timestamp.is_none());
        for record in sink.records() {
            if record.record_type == record_type::THREAD_SESSION {
                continue;
            }
            assert!(
                record.timestamp.is_none(),
                "不得用解析开始时间或文件时间冒充事件时间（§14.1）"
            );
        }
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == td_issue::MISSING_DUMP_TIME));
    }

    #[test]
    fn naive_dump_time_without_zone_yields_no_absolute_time() {
        // 真样本的 `2026-11-28 22:29:04` 无时区：不指定偏移就只保留原文
        let options = ParseOptions {
            batch_size: 8,
            ..ParseOptions::default()
        };
        let mut sink = MemorySink::new();
        let report = ThreadDumpParser::new()
            .parse(ParserInput::memory(single_dump()), options, &mut sink)
            .expect("应成功");
        let snapshot = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0].clone();
        let timestamp = snapshot.timestamp.clone().expect("原文已保留");
        assert_eq!(timestamp.raw.as_deref(), Some("2026-11-28 22:29:04"));
        assert!(
            timestamp.normalized.is_none(),
            "无时区且未指定偏移时不得造绝对时刻"
        );
        assert!(timestamp
            .conversion_note
            .as_deref()
            .is_some_and(|value| value.contains("不猜")));

        // 显式指定偏移后可以换算，且换算依据写进 note
        let mut sink = MemorySink::new();
        let options = ParseOptions {
            batch_size: 8,
            ..ParseOptions::default()
        };
        let report_with = ThreadDumpParser::new()
            .with_naive_offset(8 * 3600)
            .parse(ParserInput::memory(single_dump()), options, &mut sink)
            .expect("应成功");
        let snapshot = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0].clone();
        assert!(snapshot.timestamp.as_ref().unwrap().normalized.is_some());
        assert!(snapshot
            .timestamp
            .as_ref()
            .unwrap()
            .conversion_note
            .as_deref()
            .unwrap()
            .contains("+28800"));
        assert_eq!(report.support, report_with.support);
    }

    #[test]
    fn real_gd003_matches_index_expectations() {
        let (report, sink) = parse_text(GD003);
        let snapshot = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0];
        // INDEX.csv: thread_count>=10;state_line_count>=10;blocked_count>=1;timed_waiting_count>=1
        for (key, lower_bound) in [
            ("thread_count", 10u64),
            ("state_line_count", 10),
            ("blocked_count", 1),
            ("timed_waiting_count", 1),
        ] {
            let value: u64 = field(snapshot, key)
                .unwrap_or_else(|| panic!("{key} 应在快照字段中"))
                .parse()
                .expect("计数应为数字");
            assert!(
                value >= lower_bound,
                "GD-003 的 {key}={value} 应 >= {lower_bound}"
            );
        }
        // 44 个线程头 = INDEX.csv 的 record_count
        assert_eq!(field(snapshot, "thread_count"), Some("44"));
        assert_eq!(
            field(snapshot, "state_line_count"),
            Some("34"),
            "有 Java 状态的线程恰为 34 个"
        );
        assert_eq!(
            field(snapshot, "smr_java_thread_list_length"),
            Some("34"),
            "`Threads class SMR info` 自报 length"
        );
        assert_eq!(
            field(snapshot, "smr_matches_state_lines"),
            Some("true"),
            "JVM 自报线程数与实际状态行数必须一致——这是本样本解析正确的最强证据"
        );
        // `elements={…}` 里平铺的 34 个 JavaThread 地址也必须被读到
        assert_eq!(field(snapshot, "smr_listed_element_count"), Some("34"));
        assert_eq!(field(snapshot, "smr_elements_match_length"), Some("true"));
        assert_eq!(field(snapshot, "blocked_count"), Some("2"));
        assert_eq!(field(snapshot, "timed_waiting_count"), Some("13"));
        assert_eq!(field(snapshot, "waiting_count"), Some("10"));
        assert_eq!(field(snapshot, "runnable_count"), Some("9"));
        assert_eq!(field(snapshot, "jdk_major"), Some("21"));
        assert_eq!(field(snapshot, "pid"), Some("78006"));
        assert_eq!(field(snapshot, "vm_jni_global_refs").map(str::to_string), {
            // 元数据键按 `vm_<snake_case>` 落字段
            Some("48, weak refs: 4".to_string())
        });
        assert_eq!(report.support, VersionSupport::Full);
        assert_eq!(
            report.metadata.format_version.as_deref(),
            Some("hotspot-jdk-21")
        );
        // 虚拟线程：真样本里只有 `VirtualThread-unparker` 这类平台线程
        assert_eq!(field(snapshot, "virtual_thread_count"), Some("0"));
        assert_eq!(field(snapshot, "platform_thread_count"), Some("44"));
        assert_eq!(field(snapshot, "unmarked_thread_count"), Some("0"));
        // §10.2 要求解析但格式未输出：必须显式登记不确定性
        let any_block = typed(&sink, record_type::THREAD_SNAPSHOT)
            .into_iter()
            .next()
            .unwrap();
        assert!(any_block
            .quality
            .uncertainty
            .iter()
            .any(|text| text.contains("Thread Group")));
    }

    #[test]
    fn every_record_carries_position_and_parser_identity() {
        let (report, sink) = parse_text(&two_snapshots());
        assert_eq!(sink.record_count() as u64, report.counts.total());
        for record in sink.records() {
            assert!(
                record.source.is_positioned(),
                "{} 缺定位，违反 §13.2",
                record.record_id
            );
            assert_eq!(record.source.parser_id, THREAD_DUMP_PARSER_ID);
            assert_eq!(record.source.parser_version, THREAD_DUMP_PARSER_VERSION);
            assert_eq!(
                record.source.format_version.as_deref(),
                Some("hotspot-jdk-21")
            );
            assert!(record.source.options_fingerprint.is_some());
            assert_eq!(record.source.producer.label(), "native-parser");
            assert_eq!(
                record.source.location_kind(),
                jpa_kernel::LocationKind::ByteRange,
                "文本源必须给字节区间，可逐字节复核"
            );
        }
    }

    #[test]
    fn detect_and_validate_follow_evidence_tiers() {
        let mut input = std::io::Cursor::new(single_dump().into_bytes());
        let detection = ThreadDumpParser::new()
            .detect(&mut input)
            .expect("标题行是决定性证据");
        assert_eq!(detection.format, DataFormat::ThreadDump);
        assert_eq!(detection.evidence, DetectEvidence::Header);
        assert_eq!(detection.support, VersionSupport::Full);
        assert_eq!(detection.version.unwrap().raw, "hotspot/jdk-21");

        // 无标题、只有状态行 → 第 5 级证据，不具决定性
        let mut weak = std::io::Cursor::new(
            "\"main\" #1 prio=5 tid=0x1 nid=2 runnable\n   java.lang.Thread.State: RUNNABLE\n"
                .as_bytes()
                .to_vec(),
        );
        let detection = ThreadDumpParser::new().detect(&mut weak).unwrap();
        assert_eq!(detection.evidence, DetectEvidence::Content);
        assert_eq!(detection.support, VersionSupport::Experimental);
        assert!(detection
            .issues
            .iter()
            .any(|issue| issue.code == detect_issue::ONLY_SECONDARY_EVIDENCE));

        // 完全无关输入必须拒绝，而不是硬解
        let mut foreign =
            std::io::Cursor::new(b"2026-11-28T22:28:54 INFO nothing to see\n".to_vec());
        assert!(matches!(
            ThreadDumpParser::new().detect(&mut foreign),
            Err(ParserError::InvalidFormat(_))
        ));

        let mut input = std::io::Cursor::new(single_dump().into_bytes());
        let validation = ThreadDumpParser::new()
            .validate(&mut input, &options_default())
            .unwrap();
        assert!(validation.ok);
        assert!(
            validation.estimated_records.is_none(),
            "只读头部不得编估计值"
        );

        // 有标题但一个线程都没有 → 明确报不可用
        let mut empty = std::io::Cursor::new(
            format!("{DUMP_TITLE} OpenJDK (21.0.2 mixed mode)\n").into_bytes(),
        );
        let validation = ThreadDumpParser::new()
            .validate(&mut empty, &options_default())
            .unwrap();
        assert!(!validation.ok);
        assert!(validation
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::MISSING_REQUIRED_FIELD));
    }

    #[test]
    fn undecorated_lines_are_kept_not_dropped() {
        let text = format!(
            "{}\nsome vendor banner line\nanother unknown line\n",
            single_dump()
        );
        let (report, sink) = parse_text(&text);
        let logs = typed(&sink, record_type::LOG_LINE);
        assert_eq!(logs.len(), 2, "§13.3：未识别行必须原文保留");
        for record in &logs {
            assert!(matches!(&record.payload, ParsedPayload::Log(payload)
                if payload.message.contains("line")));
            assert_eq!(record.quality.label(), "OBSERVED");
            assert!(record
                .quality
                .issues
                .iter()
                .any(|issue| issue.code == issue_codes::UNKNOWN_RECORD_TYPE));
        }
        assert!(report.counts.unknown >= 2);
    }

    #[test]
    fn empty_input_and_cancel_behave() {
        // 空输入：既无线程也无标题 → 结构不兼容，拒绝而不是产出空报告糊弄
        let mut sink = MemorySink::new();
        let error = ThreadDumpParser::new()
            .parse(ParserInput::memory(""), options_default(), &mut sink)
            .expect_err("空输入必须拒绝");
        assert!(matches!(error, ParserError::InvalidFormat(_)));

        // 取消：立刻返回 Cancelled，并 flush 已产出的批次
        let options = ParseOptions {
            batch_size: 1,
            ..ParseOptions::default()
        };
        options
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mut sink = MemorySink::new();
        let error = ThreadDumpParser::new()
            .parse(ParserInput::memory(two_snapshots()), options, &mut sink)
            .expect_err("取消应中断");
        assert!(matches!(error, ParserError::Cancelled));
    }

    #[test]
    fn batch_size_controls_flush_count() {
        let text = single_dump();
        let mut sink = MemorySink::new();
        let report = ThreadDumpParser::new()
            .parse(
                ParserInput::memory(text.clone()),
                ParseOptions {
                    batch_size: 4,
                    ..ParseOptions::default()
                },
                &mut sink,
            )
            .unwrap();
        assert_eq!(report.metadata.records_total, report.counts.total());
        assert!(
            report.batches_written >= report.counts.total() / 4,
            "batch_size=4 时必须分批交付而不是一次性倒完"
        );
        assert!(report.batches_written > 1, "记录多于一个批次时必须分批交付");
    }

    #[test]
    fn td_issue_never_collides_with_spec_codes() {
        for code in td_issue::ALL {
            assert!(
                !issue_codes::ALL.contains(&code),
                "专用码 {code} 侵占了 §15.3 通用码位"
            );
        }
        assert_eq!(td_issue::ALL.len(), 8);
        assert_eq!(record_type::ALL.len(), 12);
        // §10.6 七类输出必须全部有对应记录类型
        for required in [
            "Thread Snapshot",
            "Thread Entity",
            "Thread Stack",
            "Lock Ownership",
            "Lock Wait",
            "Thread State",
            "Deadlock Evidence",
        ] {
            let needle = required.to_uppercase().replace(' ', "_");
            assert!(
                record_type::ALL.iter().any(|kind| *kind == needle),
                "§10.6 要求的 {required} 没有对应记录类型"
            );
        }
    }

    /// 标题行括号内印的是 `java.vm.version`，JDK ≤ 8 那里是 **HotSpot build 号**而不是
    /// JDK 主版本：`(25.432-b11)` = 8u432。旧实现只取第一段数字，于是现场四份 dump
    /// 被报成 `jdk_major = 25`（两种编号空间共用 20/23/24/25，只有 build 分隔符能分开）。
    #[test]
    fn the_title_version_distinguishes_the_two_numbering_spaces() {
        // 第二列是 VM 名：Oracle JDK ≤ 8 的 `Java HotSpot(TM) …` 自带括号，
        // 拿第一个 `(` 取版本会在 `TM` 上落空（仓内 19 份 fixtures-jdk8 实录都是这一形）。
        let cases: [(&str, &str, u32, &str); 12] = [
            (
                "OpenJDK 64-Bit Server VM",
                "25.432-b11 mixed mode",
                8,
                "41 号案例现场四份 dump（8u432）",
            ),
            (
                "Java HotSpot(TM) 64-Bit Server VM",
                "25.202-b08 mixed mode",
                8,
                "本机 JDK 8u202 实录夹具 fixtures-jdk8（同名 19 份）",
            ),
            (
                "Java HotSpot(TM) 64-Bit Server VM",
                "20.4-b52 mixed mode",
                6,
                "build 20 叠加 (TM) 形状，括号选取与映射表得各自成立",
            ),
            (
                "Java HotSpot(TM) 64-Bit Server VM",
                "build 25.202-b08, mixed mode",
                8,
                "带修饰词的写法（同 `java -version` 形），取组内第一个数字开头的段",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "23.0-b21 mixed mode",
                7,
                "HotSpot build 23 = JDK 7 GA",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "24.80-b11 mixed mode",
                7,
                "HotSpot build 24 = JDK 7u80",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "1.8.0_202-b08 mixed mode",
                8,
                "老式 `1.x` 命名，主版本在第二段",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "21.0.2+13 mixed mode, sharing",
                21,
                "JEP 223 形态（`+` 分隔 build）",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "9+181 mixed mode, sharing",
                9,
                "JEP 223 首个版本",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "25.0.1+8-LTS-117 mixed mode, sharing",
                25,
                "真 JDK 25 用 `+`，不得被 build 25 吃掉",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "21.0.2 mixed mode, sharing",
                21,
                "只写版本头的实录（GD-003 夹具）",
            ),
            (
                "OpenJDK 64-Bit Server VM",
                "Zulu 8.50.0.21-SA, mixed mode",
                8,
                "发行版前缀不挡住版本段（Zulu 8 = JDK 8）",
            ),
        ];
        for (vm, inside, want, why) in cases {
            let line = format!("{DUMP_TITLE} {vm} ({inside})");
            assert_eq!(parse_title(&line).1, Some(want), "{vm} ({inside})：{why}");
        }
        // 三种判不出的形态一律 `None`：§10.7 明文「不拿 0 也不猜一个常见主版本」。
        // 表外 build 主号、括号内空、括号内根本无数字段（Android Dalvik 形）。
        for (vm, inside) in [
            ("OpenJDK 64-Bit Server VM", "19.1-b02 mixed mode"),
            ("Some VM", ""),
            ("Dalvik VM", "dg f7187ca1"),
        ] {
            let line = format!("{DUMP_TITLE} {vm} ({inside})");
            assert_eq!(parse_title(&line).1, None, "{inside} 不该给出主版本");
        }
    }

    /// 主版本判错会连带把档位判错：§10.1 声明支持 JDK 8 传统语法（Full），
    /// 而误读成 25 就掉到 Experimental；现场因此一份本可全量解析的 dump 被降档。
    #[test]
    fn a_hotspot_build_number_dump_is_not_read_as_jdk_25() {
        // 标题行与线程头行照现场形原样写（帧不带 `java.base@…` 模块限定，这是 pre-9 的旁证）
        let text = concat!(
            "Full thread dump OpenJDK 64-Bit Server VM (25.432-b11 mixed mode):\n",
            "\"main\" #1 prio=5 os_prio=0 tid=0x00000000034b3000 nid=0x1234 runnable [0x0000000003600000]\n",
            "   java.lang.Thread.State: RUNNABLE\n",
            "        at java.net.SocketInputStream.socketRead0(Native Method)\n",
        );
        let (report, sink) = parse_text(text);
        let snapshot = typed(&sink, record_type::THREAD_DUMP_SNAPSHOT)[0];
        assert_eq!(
            field(snapshot, "jdk_major"),
            Some("8"),
            "`25.432-b11` 是 HotSpot build 号，不是 JDK 25"
        );
        assert_eq!(report.support, VersionSupport::Full);
        assert_eq!(
            report.metadata.format_version.as_deref(),
            Some("hotspot-jdk-8")
        );
        let session = typed(&sink, record_type::THREAD_SESSION)[0];
        assert_eq!(
            field(session, "jdk_major"),
            Some("8"),
            "会话行与快照行不得两套口径"
        );
        // 帧行照 JDK 8 形（无模块限定）仍要读出来，不能因为改了版本判定而丢帧
        assert_eq!(
            field(typed(&sink, record_type::THREAD_STACK)[0], "frame_count"),
            Some("1")
        );

        let mut input = std::io::Cursor::new(text.as_bytes().to_vec());
        let detection = ThreadDumpParser::new().detect(&mut input).unwrap();
        assert_eq!(detection.version.unwrap().raw, "hotspot/jdk-8");
        assert_eq!(detection.support, VersionSupport::Full);
    }
}
