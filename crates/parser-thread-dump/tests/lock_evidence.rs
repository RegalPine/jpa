//! WP-P3-009 锁证据与死锁证据验收（计划 §9 第 72 行）。
//!
//! 覆盖计划列出的六个补全项，并把 GD-S06（锁竞争）与 GD-S07（死锁）两份通道的
//! `expected.yaml` 的 `analysis_must` / `analysis_must_not` 逐条落成可执行断言：
//!
//! | 计划项 | 用例 |
//! |---|---|
//! | `locked <0x…>` | [`locked_monitor_lines_become_lock_ownership`] |
//! | `waiting to lock <0x…> held by thread N` | [`waiting_to_lock_lines_yield_all_four_monitor_contenders`]、[`inline_held_by_thread_number_is_transcribed`] |
//! | `- waiting on` | [`waiting_on_and_parking_keep_distinct_monitor_kinds`] |
//! | `parking to wait for` | [`aqs_contention_is_not_reported_as_monitor_blocked`] |
//! | JNI / native 帧 | [`frame_kinds_separate_native_from_java_frames`] |
//! | `JVM_INFO` 段解析 | [`jvm_info_section_is_parsed_into_vm_metadata`] |
//!
//! 「单次 dump 只输出候选、不得断言长期阻塞」按计划在**用例**里钉住
//! （[`single_dump_deadlock_evidence_is_candidate_only`]、
//! [`lock_records_never_invent_holder_or_wait_duration`]），不靠注释声明。
//!
//! 所有期望值都是 2026-12-01 采集的真实夹具实测值（Temurin 21.0.13.1 / macOS
//! arm64），不是合成出来的整数：数字对不上就是解析器退化，而不是夹具要迁就实现。

use std::collections::BTreeMap;

use jpa_parser_core::{MemorySink, ParseReport, ParsedPayload, ParsedRecord};
use jpa_parser_thread_dump::{
    record_type, td_issue, ParseOptions, Parser, ParserInput, ThreadDumpParser,
};

const S06_JCMD: &str = include_str!(
    "../../../tests/fixtures/threaddump/GD-S06-jdk21-darwin-arm64-lock-contention/raw/thread-dump.txt"
);
const S06_JSTACK: &str = include_str!(
    "../../../tests/fixtures/threaddump/GD-S06-jdk21-darwin-arm64-lock-contention/raw/thread-dump-l.txt"
);
const S07_JCMD: &str = include_str!(
    "../../../tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt"
);
const S07_JSTACK: &str = include_str!(
    "../../../tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump-l.txt"
);

/// GD-S06 的监视器锁地址（`workload-monitor-holder` 持有，4 个竞争者 BLOCKED）。
const S06_MONITOR_LOCK: &str = "0x00000005a9f22670";
/// GD-S06 的 AQS 锁地址（`workload-sync-holder` 经 ownable 段持有，4 个竞争者 park）。
const S06_SYNC_LOCK: &str = "0x00000005a9f228d8";

/// 一次解析的完整现场：报告 + 记录 + 「块起始字节 → 线程名」索引。
///
/// 索引不是便利品而是**分层的证据**：`THREAD_STACK` / `THREAD_STATE` 按 §10.6 不带
/// 线程名（身份在 `THREAD_SNAPSHOT`），断言里要按线程名找栈就必须经块字节区间回连。
/// 如果哪天解析器把这些记录的引用区间弄错，这里会直接断不上而不是悄悄错配。
struct Parsed {
    report: ParseReport,
    sink: MemorySink,
    names: BTreeMap<u64, String>,
}

impl Parsed {
    fn new(text: &str) -> Self {
        let mut sink = MemorySink::new();
        let report = ThreadDumpParser::new()
            .parse(
                ParserInput::memory(text.to_string()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("真实夹具必须解析成功");
        let mut names = BTreeMap::new();
        for record in sink.records() {
            if record.record_type != record_type::THREAD_SNAPSHOT {
                continue;
            }
            if let (Some(start), ParsedPayload::ThreadSnapshot(payload)) =
                (record.source.byte_offset, &record.payload)
            {
                names.insert(start, payload.thread_name.clone());
            }
        }
        Self {
            report,
            sink,
            names,
        }
    }

    /// 记录类型分布（只在断言失败的消息里用，方便定位到“哪一步没产出”）。
    fn type_summary(&self) -> BTreeMap<&str, usize> {
        let mut out = BTreeMap::new();
        for record in self.sink.records() {
            *out.entry(record.record_type.as_str()).or_insert(0) += 1;
        }
        out
    }

    /// 兜底行原文。
    fn log_messages(&self) -> Vec<String> {
        self.of(record_type::LOG_LINE)
            .into_iter()
            .map(|record| match &record.payload {
                ParsedPayload::Log(payload) => payload.message.clone(),
                _ => panic!("LOG_LINE 必须是 Log 载荷"),
            })
            .collect()
    }

    /// 某类型的全部记录（保持产出顺序）。
    fn of(&self, record_type: &str) -> Vec<&ParsedRecord> {
        self.sink.records_of_type(record_type)
    }

    /// 记录所属线程块的名字（经块起始字节回连 `THREAD_SNAPSHOT`）。
    fn owner_name(&self, record: &ParsedRecord) -> String {
        record
            .source
            .byte_offset
            .and_then(|start| self.names.get(&start))
            .cloned()
            .unwrap_or_else(|| "<未关联>".to_string())
    }

    /// 取字段值，缺失即失败——不允许用 `unwrap_or_default()` 把「没落库」读成「空值」。
    fn field<'a>(record: &'a ParsedRecord, key: &str) -> &'a str {
        record
            .payload
            .field(key)
            .unwrap_or_else(|| panic!("字段 `{key}` 缺失（记录 {}）", record.record_type))
    }

    /// 取**条件性**字段（如 `wait_form:MONITOR` 只在该段真有这种等待时存在）。
    fn opt_field<'a>(record: &'a ParsedRecord, key: &str) -> Option<&'a str> {
        record.payload.field(key)
    }

    /// 某线程的 Java 状态档位。
    fn state_of(&self, name: &str) -> String {
        self.of(record_type::THREAD_STATE)
            .into_iter()
            .find(|record| self.owner_name(record) == name)
            .map(|record| Self::field(record, "state"))
            .unwrap_or_else(|| panic!("线程 `{name}` 没有 THREAD_STATE 记录"))
            .to_string()
    }

    /// 某线程的栈记录。
    fn stack_of(&self, name: &str) -> &ParsedRecord {
        self.of(record_type::THREAD_STACK)
            .into_iter()
            .find(|record| self.owner_name(record) == name)
            .unwrap_or_else(|| panic!("线程 `{name}` 没有 THREAD_STACK 记录"))
    }

    /// 某线程的帧原文（自上而下）。
    fn frames_of(&self, name: &str) -> Vec<String> {
        for record in self.sink.records() {
            if record.record_type != record_type::THREAD_SNAPSHOT {
                continue;
            }
            if let ParsedPayload::ThreadSnapshot(payload) = &record.payload {
                if payload.thread_name == name {
                    return payload.frames.clone();
                }
            }
        }
        panic!("线程 `{name}` 没有 THREAD_SNAPSHOT 记录");
    }

    /// 唯一一份快照级聚合记录。
    fn snapshot(&self) -> &ParsedRecord {
        let mut records = self.of(record_type::THREAD_DUMP_SNAPSHOT);
        assert_eq!(
            records.len(),
            1,
            "一份 dump 只能有一份 THREAD_DUMP_SNAPSHOT"
        );
        records.remove(0)
    }

    /// 锁记录上的 `thread` 字段里抽线程名（`name=X #29 tid=… nid=… snapshot=0`）。
    fn lock_thread(record: &ParsedRecord) -> String {
        let describe = Self::field(record, "thread");
        describe
            .strip_prefix("name=")
            .map(|tail| tail.split(' ').next().unwrap_or(tail).to_string())
            .unwrap_or_else(|| describe.to_string())
    }

    /// 某地址上的锁记录，按 `monitor_kind` 分组（重建等待图用的原料）。
    fn locks_by_address(&self) -> BTreeMap<String, BTreeMap<String, Vec<String>>> {
        let mut out: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
        for record in self
            .of(record_type::LOCK_OWNERSHIP)
            .into_iter()
            .chain(self.of(record_type::LOCK_WAIT))
        {
            let address = Self::field(record, "lock_address").to_string();
            let kind = Self::field(record, "monitor_kind").to_string();
            out.entry(address)
                .or_default()
                .entry(kind)
                .or_default()
                .push(Self::lock_thread(record));
        }
        out
    }

    /// 报告级问题码计数。
    fn issue_codes(&self) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for issue in &self.report.issues {
            *out.entry(issue.code.clone()).or_insert(0) += 1;
        }
        out
    }

    /// 记录级问题码计数（`LOCK_OWNER_UNKNOWN` 这类只落在具体记录上）。
    fn record_issue_codes(&self) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for record in self.sink.records() {
            for issue in &record.quality.issues {
                *out.entry(issue.code.clone()).or_insert(0) += 1;
            }
        }
        out
    }
}

/// 文本侧的锁行计数口径，与 `verify.sh` 的 `lock_line_count` 一致。
fn text_lock_lines(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            [
                "- locked ",
                "- waiting to lock ",
                "- waiting on ",
                "- parking to wait for",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        })
        .count()
}

/// 文本侧 ownable 段里真正持有的条目（`- <0x…>`，不含 `- None`）。
fn text_ownable_entries(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with("- <0x"))
        .count()
}

/// 文本侧 `at ` 帧行数。
fn text_frames(text: &str) -> usize {
    text.lines()
        .filter(|line| line.trim().starts_with("at "))
        .count()
}

/// 锁行必须整条落库：`- locked` / `- waiting to lock` / `- waiting on` /
/// `- parking to wait for` 四类合计等于文本侧锁行数，ownable 段单独计数。
///
/// 这条是 §13.3「不得静默丢弃」的锁侧口径——地址/类型/持有者三个字段全都要有，
/// 否则计数对得上但内容不可用（本轮之前的 ownable 段就是这样：有条目没地址）。
#[test]
fn locked_monitor_lines_become_lock_ownership() {
    for (label, text) in [("S06-jcmd", S06_JCMD), ("S06-jstack", S06_JSTACK)] {
        let parsed = Parsed::new(text);
        let held = parsed.of(record_type::LOCK_OWNERSHIP);
        let monitor_held: Vec<&ParsedRecord> = held
            .iter()
            .copied()
            .filter(|record| Parsed::field(record, "monitor_kind") == "HELD")
            .collect();
        let ownable_held: Vec<&ParsedRecord> = held
            .iter()
            .copied()
            .filter(|record| Parsed::field(record, "monitor_kind") == "OWNABLE_HELD")
            .collect();
        assert_eq!(
            monitor_held.len() + parsed.of(record_type::LOCK_WAIT).len(),
            text_lock_lines(text),
            "{label}: 锁行没有整条落库"
        );
        assert_eq!(ownable_held.len(), 1, "{label}: ownable 持锁条目数变化");
        assert_eq!(
            ownable_held.len(),
            text_ownable_entries(text),
            "{label}: ownable 条目与文本不一致"
        );

        // 持有者必须是线程本身（`- locked` 的语义），且地址/类型齐全。
        let holder = monitor_held
            .iter()
            .copied()
            .find(|record| Parsed::field(record, "lock_address") == S06_MONITOR_LOCK)
            .unwrap_or_else(|| panic!("{label}: 没解析到 workload 监视器锁的持有记录"));
        assert_eq!(Parsed::lock_thread(holder), "workload-monitor-holder");
        assert_eq!(Parsed::field(holder, "holder_source"), "SELF");
        assert_eq!(Parsed::field(holder, "lock_class"), "java.lang.Object");

        // ownable 持锁与监视器持锁必须可区分：键名一致，档位不同。
        let sync_holder = ownable_held[0];
        assert_eq!(Parsed::field(sync_holder, "lock_address"), S06_SYNC_LOCK);
        assert_eq!(Parsed::lock_thread(sync_holder), "workload-sync-holder");
        assert_eq!(
            Parsed::field(sync_holder, "lock_class"),
            "java.util.concurrent.locks.ReentrantLock$FairSync"
        );
        assert_eq!(Parsed::field(sync_holder, "holder_source"), "SELF");

        // 任何一条锁记录都不允许空地址：空地址无法与持锁清单联表。
        for record in held.iter().chain(parsed.of(record_type::LOCK_WAIT).iter()) {
            assert!(
                !Parsed::field(record, "lock_address").is_empty(),
                "{} 记录 {} 丢了地址",
                label,
                record.record_type
            );
        }
    }
}

/// 四个 monitor 竞争者必须全部出现，且都是 `BLOCKED` + `waiting to lock`。
#[test]
fn waiting_to_lock_lines_yield_all_four_monitor_contenders() {
    for (label, text) in [("S06-jcmd", S06_JCMD), ("S06-jstack", S06_JSTACK)] {
        let parsed = Parsed::new(text);
        let waiters: Vec<String> = parsed
            .of(record_type::LOCK_WAIT)
            .into_iter()
            .filter(|record| {
                Parsed::field(record, "lock_address") == S06_MONITOR_LOCK
                    && Parsed::field(record, "monitor_kind") == "WAITING_TO_LOCK"
            })
            .map(Parsed::lock_thread)
            .collect();
        let mut expected: Vec<String> = (0..4)
            .map(|index| format!("workload-monitor-contender-{index}"))
            .collect();
        expected.sort();
        let mut actual = waiters.clone();
        actual.sort();
        assert_eq!(actual, expected, "{label}: monitor 竞争者不完整");
        // GD-S06 `analysis_must`：monitor 竞争必须是 BLOCKED
        for name in &waiters {
            assert_eq!(parsed.state_of(name), "BLOCKED", "{label}: {name} 状态错判");
        }
        assert_eq!(
            Parsed::field(parsed.snapshot(), "blocked_count"),
            "4",
            "{label}: 快照级 BLOCKED 聚合与逐线程记录不一致"
        );
    }
}

/// AQS 竞争与 monitor 竞争必须分档：park 在 ownable 锁上的线程**不得**是 BLOCKED
/// （GD-S06 `analysis_must_not` 第一条：状态机不同，误报会改变结论）。
#[test]
fn aqs_contention_is_not_reported_as_monitor_blocked() {
    for (label, text) in [("S06-jcmd", S06_JCMD), ("S06-jstack", S06_JSTACK)] {
        let parsed = Parsed::new(text);
        let parked: Vec<String> = parsed
            .of(record_type::LOCK_WAIT)
            .into_iter()
            .filter(|record| {
                Parsed::field(record, "lock_address") == S06_SYNC_LOCK
                    && Parsed::field(record, "monitor_kind") == "PARKING"
            })
            .map(Parsed::lock_thread)
            .collect();
        assert_eq!(parked.len(), 4, "{label}: parking 竞争者数量变化");
        for name in &parked {
            assert_eq!(
                parsed.state_of(name),
                "WAITING",
                "{label}: AQS 等待者 {name} 被报成 {}",
                parsed.state_of(name)
            );
            // 且它等的是 AQS 对象，不是监视器：绝不能同时出现 waiting to lock
            let monitor_wait = parsed.of(record_type::LOCK_WAIT).into_iter().any(|record| {
                Parsed::lock_thread(record) == *name
                    && Parsed::field(record, "monitor_kind") == "WAITING_TO_LOCK"
            });
            assert!(!monitor_wait, "{label}: {name} 被误挂上 monitor 等待");
        }
        // 竞争者数量可由原料算出：同一地址上的 PARKING 记录数 = 4
        let by_address = parsed.locks_by_address();
        let entry = &by_address[S06_SYNC_LOCK];
        assert_eq!(entry["PARKING"].len(), 4);
        assert_eq!(
            entry["OWNABLE_HELD"],
            vec!["workload-sync-holder".to_string()]
        );
    }
}

/// `- waiting on`（`Object.wait`，等在自己已持有的监视器上）与 `- parking to wait for`
/// 必须是不同档位，且都不等于 `waiting to lock`。
#[test]
fn waiting_on_and_parking_keep_distinct_monitor_kinds() {
    let parsed = Parsed::new(S06_JCMD);
    let waits = parsed.of(record_type::LOCK_WAIT);
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for record in &waits {
        *counts
            .entry(Parsed::field(record, "monitor_kind"))
            .or_insert(0) += 1;
    }
    assert_eq!(
        counts,
        BTreeMap::from([("WAITING_TO_LOCK", 4), ("WAITING_ON", 3), ("PARKING", 5),]),
        "四类锁行的档位分布变化"
    );
    // `waiting on` 的语义是「持着等」：同一地址必须同时存在本线程的 HELD 记录
    for record in waits
        .iter()
        .filter(|record| Parsed::field(record, "monitor_kind") == "WAITING_ON")
    {
        let address = Parsed::field(record, "lock_address");
        let thread = Parsed::lock_thread(record);
        let also_held = parsed
            .of(record_type::LOCK_OWNERSHIP)
            .into_iter()
            .any(|owner| {
                Parsed::field(owner, "lock_address") == address
                    && Parsed::field(owner, "monitor_kind") == "HELD"
                    && Parsed::lock_thread(owner) == thread
            });
        assert!(
            also_held,
            "{thread} 在 `<{address}>` 上 waiting on，却没有该锁的持有记录"
        );
    }
}

/// 解析器不猜持有者、也不给等待时长：单份快照的每条等待记录只能是
/// 「JVM 声明了持有者」或「明确写 UNKNOWN + 记问题」两种状态之一。
#[test]
fn lock_records_never_invent_holder_or_wait_duration() {
    for (label, text) in [
        ("S06-jcmd", S06_JCMD),
        ("S06-jstack", S06_JSTACK),
        ("S07-jcmd", S07_JCMD),
        ("S07-jstack", S07_JSTACK),
    ] {
        let parsed = Parsed::new(text);
        let waits = parsed.of(record_type::LOCK_WAIT);
        let not_declared = waits
            .iter()
            .filter(|record| Parsed::field(record, "holder_source") == "NOT_DECLARED")
            .inspect(|record| {
                assert_eq!(
                    Parsed::field(record, "owner_of_waited_lock"),
                    "UNKNOWN",
                    "{label}: holder_source=NOT_DECLARED 却给出了持有者，等于推断"
                );
            })
            .count();
        // 每个「不知道」都必须可见：GD-S06/S07 里 JVM 都没写行内持有者
        assert_eq!(
            not_declared,
            waits.len(),
            "{label}: 出现了 JVM 未声明的持有者"
        );
        assert_eq!(
            parsed
                .record_issue_codes()
                .get(td_issue::LOCK_OWNER_UNKNOWN)
                .copied()
                .unwrap_or(0),
            not_declared as u64,
            "{label}: 未知持有者没有逐条登记问题"
        );
        // 时长类字段一律不得出现：等待多久要跨快照对齐（JPA-07-004 §10.6）
        for record in waits
            .iter()
            .copied()
            .chain(parsed.of(record_type::LOCK_OWNERSHIP))
        {
            let ParsedPayload::JvmEvent(payload) = &record.payload else {
                panic!("锁记录必须是 JvmEvent 载荷");
            };
            for (key, _) in &payload.fields {
                let lower = key.to_ascii_lowercase();
                assert!(
                    !(lower.contains("duration")
                        || lower.contains("elapsed")
                        || lower.ends_with("_ms")
                        || lower.contains("since")),
                    "{label}: {} 记录了时长字段 `{key}`，单份快照无权给出",
                    record.record_type
                );
            }
        }
    }
}

/// JNI/native 帧必须与 Java 帧分档（计划项「JNI/native 帧」）。
///
/// 分档只认 HotSpot 的完整措辞（`Native Method` / `JVM Native Method` /
/// `Unknown Source` / `Compiled Code` / `Interpreted Frame`），并且**不留未归类帧**：
/// `unclassified_frame_count` 合计为 0 才算这条能力真的成立。
#[test]
fn frame_kinds_separate_native_from_java_frames() {
    for (label, text) in [("S06-jcmd", S06_JCMD), ("S06-jstack", S06_JSTACK)] {
        let parsed = Parsed::new(text);
        let stacks = parsed.of(record_type::THREAD_STACK);
        let sum = |key: &str| -> usize {
            stacks
                .iter()
                .map(|record| {
                    Parsed::field(record, key)
                        .parse::<usize>()
                        .unwrap_or_else(|_| panic!("{label}: 字段 `{key}` 不是计数"))
                })
                .sum()
        };
        let native = sum("native_frame_count");
        let java = sum("java_frame_count");
        let unknown_source = sum("unknown_source_frame_count");
        assert_eq!(native, 12, "{label}: native 帧数变化");
        assert_eq!(java, 85, "{label}: Java 帧数变化");
        assert_eq!(unknown_source, 1, "{label}: Unknown Source 帧数变化");
        assert_eq!(
            sum("jvm_native_frame_count"),
            0,
            "{label}: 凭空多出 JVM 内部帧"
        );
        assert_eq!(sum("unclassified_frame_count"), 0, "{label}: 有帧没归类");
        assert_eq!(
            native + java + unknown_source,
            text_frames(text),
            "{label}: 帧总数与文本不符（有帧被丢弃）"
        );

        // 持锁者睡在 `Thread.sleep` 里：栈顶必须是 native 帧并给出该事实
        for name in ["workload-monitor-holder", "workload-sync-holder"] {
            let stack = parsed.stack_of(name);
            assert_eq!(
                Parsed::field(stack, "top_frame_kind"),
                "NATIVE",
                "{label}: {name} 栈顶形态错判"
            );
            assert_eq!(Parsed::field(stack, "top_frame_class"), "java.lang.Thread");
            assert_eq!(Parsed::field(stack, "has_native_frame"), "true");
            // 有 native 帧 ≠ 虚拟线程被 pin（§6.5 要求明确证据），这里不得出现该结论
            let fields: Vec<&str> = match &stack.payload {
                ParsedPayload::JvmEvent(payload) => {
                    payload.fields.iter().map(|(k, _)| k.as_str()).collect()
                }
                _ => panic!("THREAD_STACK 必须是 JvmEvent 载荷"),
            };
            assert!(
                !fields.iter().any(|key| key.contains("pinning")),
                "{label}: 仅凭 native 帧就下了 Pinning 结论"
            );
        }
        // AQS 竞争者的栈顶是 `Unsafe.park` 的 native 帧，但业务帧仍在栈里
        let contender = parsed.stack_of("workload-sync-contender-0");
        assert_eq!(Parsed::field(contender, "top_frame_kind"), "NATIVE");
        assert_eq!(
            Parsed::field(contender, "top_frame_class"),
            "jdk.internal.misc.Unsafe"
        );
        assert!(parsed
            .frames_of("workload-sync-contender-0")
            .iter()
            .any(|frame| frame.contains("MvpWorkload")));
    }
}

/// `JVM_INFO` 段（`JDK version:` / `JNI global refs:` / SMR 自报长度 / PID）必须进
/// `VM_METADATA`，而不是掉进 `LOG_LINE` 兜底。
#[test]
fn jvm_info_section_is_parsed_into_vm_metadata() {
    let parsed = Parsed::new(S07_JCMD);
    let mut names: Vec<String> = parsed
        .of(record_type::VM_METADATA)
        .into_iter()
        .map(|record| Parsed::field(record, "name").to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "JDK version".to_string(),
            "JNI global refs".to_string(),
            "pid".to_string(),
            "threads_class_smr_info".to_string(),
        ],
        "JVM 自报信息段没有全部入库"
    );
    let jdk = parsed
        .of(record_type::VM_METADATA)
        .into_iter()
        .find(|record| Parsed::field(record, "name") == "JDK version")
        .expect("JDK version 必须成为 VM_METADATA");
    assert!(
        Parsed::field(jdk, "value").contains("Temurin-21.0.13.1+2"),
        "JDK version 值被截断或改写"
    );
    // 同一份信息还要能从快照级聚合读到（下游不必再扫 VM_METADATA）
    assert_eq!(
        Parsed::field(parsed.snapshot(), "vm_jdk_version"),
        Parsed::field(jdk, "value")
    );
    assert_eq!(Parsed::field(parsed.snapshot(), "pid"), "94387");
    assert_eq!(Parsed::field(parsed.snapshot(), "jdk_major"), "21");

    // jstack -l 没有 PID 行，但仍必须有 JDK version（两份通道差异如实体现）
    let jstack = Parsed::new(S07_JSTACK);
    let jstack_names: Vec<String> = jstack
        .of(record_type::VM_METADATA)
        .into_iter()
        .map(|record| Parsed::field(record, "name").to_string())
        .collect();
    assert!(jstack_names.contains(&"JDK version".to_string()));
    assert!(
        !jstack_names.contains(&"pid".to_string()),
        "jstack 输出没有 PID，不得凭空造"
    );
}

/// 归不了类的行必须原样留在 `LOG_LINE`（§13.3），且只剩这三行。
#[test]
fn unclassified_lines_are_kept_as_log_lines_without_silent_drop() {
    for (label, text) in [("S06-jcmd", S06_JCMD), ("S07-jcmd", S07_JCMD)] {
        let parsed = Parsed::new(text);
        let logs = parsed.of(record_type::LOG_LINE);
        let messages: Vec<String> = logs
            .iter()
            .map(|record| match &record.payload {
                ParsedPayload::Log(payload) => payload.message.trim().to_string(),
                _ => panic!("LOG_LINE 必须是 Log 载荷"),
            })
            .collect();
        assert_eq!(messages.len(), 3, "{label}: 兜底行数变化：{messages:?}");
        assert_eq!(
            messages
                .iter()
                .filter(|message| *message == "No compile task")
                .count(),
            2,
            "{label}: HotSpot 编译线程的 `No compile task` 尾行应原样保留"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.starts_with("os_prio=") && message.ends_with("runnable")),
            "{label}: 无名线程头行必须仍可原文兜底，不能被误判成线程头：{messages:?}"
        );
        // 已经归类的行不得再出现在兜底里
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("JDK version")),
            "{label}: JVM_INFO 行仍掉在兜底里"
        );
        // 兜底行不得是已经建模的结构行：否则就是归类失败
        for message in &messages {
            assert!(
                !message.starts_with('"')
                    && !message.starts_with("java.lang.Thread.State:")
                    && !message.starts_with("at ")
                    && !message.starts_with("Full thread dump"),
                "{label}: 结构行掉进兜底：{message}"
            );
        }
    }
}

/// GD-S07 一份 dump 里有两个死锁环，两段证据都必须产出，且与 JVM 自报总数一致。
#[test]
fn both_deadlock_sections_survive_and_match_the_jvm_declared_total() {
    for (label, text) in [("S07-jcmd", S07_JCMD), ("S07-jstack", S07_JSTACK)] {
        let parsed = Parsed::new(text);
        let sections = parsed.of(record_type::DEADLOCK_EVIDENCE);
        assert_eq!(sections.len(), 2, "{label}: 第二段死锁被覆盖丢失");
        assert_eq!(
            Parsed::field(parsed.snapshot(), "deadlock_section_count"),
            "2"
        );
        assert_eq!(
            Parsed::field(parsed.snapshot(), "deadlock_declared_total"),
            "2"
        );
        // `Found 2 deadlocks.` 的重建数与段数必须一致；不一致时两个来源都要在字段里
        // 看得见（GD-S07 `analysis_must`：报「来源冲突」而不是取其一）
        assert_eq!(
            Parsed::field(parsed.snapshot(), "deadlock_counts_match"),
            "true"
        );
        for record in &sections {
            assert_eq!(
                Parsed::field(record, "reported_by_jvm"),
                "true",
                "{label}: 解析器自造了死锁"
            );
            assert_eq!(
                Parsed::field(record, "participant_count"),
                "2",
                "{label}: 参与线程数不对"
            );
            assert_eq!(
                Parsed::field(record, "wait_edge_count"),
                "2",
                "{label}: 等待边数不对"
            );
            assert_eq!(
                Parsed::field(record, "holder_declared_edges"),
                "2",
                "{label}: JVM 声明的持有者没全部转述"
            );
            assert_eq!(Parsed::field(record, "holder_unknown_edges"), "0");
            assert_eq!(text.matches("Found one Java-level deadlock").count(), 2);
        }
        let monitor_forms: BTreeMap<String, Option<&str>> = sections
            .iter()
            .map(|record| {
                (
                    Parsed::field(record, "participants").to_string(),
                    Parsed::opt_field(record, "wait_form:MONITOR"),
                )
            })
            .collect();
        let ownable_forms: BTreeMap<String, Option<&str>> = sections
            .iter()
            .map(|record| {
                (
                    Parsed::field(record, "participants").to_string(),
                    Parsed::opt_field(record, "wait_form:OWNABLE"),
                )
            })
            .collect();
        // 两个环的等待形态必须互斥：监视器环只出 MONITOR，AQS 环只出 OWNABLE
        assert_eq!(
            monitor_forms["workload-deadlock-m-1,workload-deadlock-m-2"],
            Some("2"),
            "{label}: monitor 环的等待边没有全部标成 MONITOR"
        );
        assert_eq!(
            monitor_forms["workload-deadlock-s-1,workload-deadlock-s-2"], None,
            "{label}: AQS 环被当成监视器竞争"
        );
        assert_eq!(
            ownable_forms["workload-deadlock-s-1,workload-deadlock-s-2"],
            Some("2"),
            "{label}: AQS 环的等待边没有全部标成 OWNABLE"
        );
        assert_eq!(
            ownable_forms["workload-deadlock-m-1,workload-deadlock-m-2"], None,
            "{label}: 监视器环被当成 AQS 竞争"
        );
    }
}

/// 死锁段后面「Java stack information for the threads listed above」重列的是同一批
/// 线程的栈，不是新声明——把它再计一次就会把 2 线程环报成 4 参环。
#[test]
fn deadlock_section_stack_repetition_does_not_duplicate_participants() {
    let parsed = Parsed::new(S07_JCMD);
    assert!(
        S07_JCMD.contains("Java stack information for the threads listed above"),
        "夹具里没有栈重列段，本用例的防护对象消失"
    );
    let mut stacks_in_excerpt = 0;
    for record in parsed.of(record_type::DEADLOCK_EVIDENCE) {
        let participants: Vec<&str> = Parsed::field(record, "participants").split(',').collect();
        assert_eq!(
            participants.len(),
            2,
            "参与线程被重列段重复：{participants:?}"
        );
        let unique: BTreeMap<&str, ()> = participants
            .iter()
            .copied()
            .map(|name| (name, ()))
            .collect();
        assert_eq!(unique.len(), 2, "参与线程重复：{participants:?}");
        // 重列段本身只进 excerpt（供人工溯源），不得参与 participants/waits 计数
        if Parsed::field(record, "excerpt").contains("Java stack information") {
            stacks_in_excerpt += 1;
        }
    }
    // HotSpot 在每个死锁块后面各自重列一次栈（实测本夹具共 2 处），所以
    // 两段的 excerpt 都带着它；无论带不带，都不能把 participants/waits 计数撑大
    assert_eq!(
        stacks_in_excerpt, 2,
        "死锁段的栈重列没有全部保留在 excerpt 里"
    );
}

/// 两个环都必须能**只靠逐线程锁记录**重建（不依赖 JVM 的死锁段）。
///
/// 这是 GD-S07 `analysis_must` 第一条：monitor 环由 `- waiting to lock` + `- locked`
/// 推得，AQS 环由 `parking to wait for` + 每线程 ownable 持有清单推得。JVM 段落只是
/// 旁证——`JPA-02-006` §19.2 要求两者互为校验，所以原料必须齐。
#[test]
fn deadlock_rings_are_rebuildable_from_per_thread_lock_records() {
    for (label, text) in [("S07-jcmd", S07_JCMD), ("S07-jstack", S07_JSTACK)] {
        let parsed = Parsed::new(text);
        let by_address = parsed.locks_by_address();
        let holder_of = |address: &str, kind: &str| -> Option<String> {
            by_address
                .get(address)
                .and_then(|entry| entry.get(kind))
                .map(|threads| {
                    assert_eq!(threads.len(), 1, "{label}: {address} 出现多个持有者");
                    threads[0].clone()
                })
        };
        let waits_of = |thread: &str, kind: &str| -> Vec<String> {
            by_address
                .iter()
                .filter(|(_, entry)| {
                    entry
                        .get(kind)
                        .is_some_and(|threads| threads.iter().any(|name| name == thread))
                })
                .map(|(address, _)| address.clone())
                .collect()
        };
        let mut rings = 0;
        // monitor 环：m-1 持 f23f10 并等 f23f20，m-2 反之（只有两个环，不拿单元素循环凑数）
        {
            let (m1, m2, first, second) = (
                "workload-deadlock-m-1",
                "workload-deadlock-m-2",
                "0x00000005a9f23f10",
                "0x00000005a9f23f20",
            );
            assert_eq!(
                holder_of(first, "HELD").as_deref(),
                Some(m1),
                "{label}: {first} 持有者错"
            );
            assert_eq!(
                holder_of(second, "HELD").as_deref(),
                Some(m2),
                "{label}: {second} 持有者错"
            );
            assert_eq!(
                waits_of(m1, "WAITING_TO_LOCK"),
                vec![second.to_string()],
                "{label}: {m1} 的 monitor 等待地址错"
            );
            assert_eq!(
                waits_of(m2, "WAITING_TO_LOCK"),
                vec![first.to_string()],
                "{label}: {m2} 的 monitor 等待地址错"
            );
            rings += 1;
        }
        // AQS 环：s-1 持 f23f40 并 park 在 f23f70（由 s-2 持有）
        assert_eq!(
            holder_of("0x00000005a9f23f40", "OWNABLE_HELD").as_deref(),
            Some("workload-deadlock-s-1")
        );
        assert_eq!(
            holder_of("0x00000005a9f23f70", "OWNABLE_HELD").as_deref(),
            Some("workload-deadlock-s-2")
        );
        assert_eq!(
            waits_of("workload-deadlock-s-1", "PARKING"),
            vec!["0x00000005a9f23f70".to_string()]
        );
        assert_eq!(
            waits_of("workload-deadlock-s-2", "PARKING"),
            vec!["0x00000005a9f23f40".to_string()]
        );
        rings += 1;
        assert_eq!(
            rings, 2,
            "{label}: 可重建的死锁环数量与 deadlock_pairs 不符"
        );

        // GD-S07 `analysis_must` 第三条：环上线程必须看得见业务帧，不能只报 JDK 帧
        for name in [
            "workload-deadlock-m-1",
            "workload-deadlock-m-2",
            "workload-deadlock-s-1",
            "workload-deadlock-s-2",
        ] {
            assert!(
                parsed
                    .frames_of(name)
                    .iter()
                    .any(|frame| frame.contains("MvpWorkload")),
                "{label}: {name} 的栈里没有业务帧，无法定位成环代码"
            );
        }
        // monitor 环栈顶直接落在业务帧；AQS 环栈顶是 `Unsafe.park`，两者都要能区分
        assert_eq!(
            Parsed::field(parsed.stack_of("workload-deadlock-m-1"), "top_frame_class"),
            "MvpWorkload$10"
        );
    }
}

/// 两个负例（有序取锁、同锁重入）不得进入死锁候选。
///
/// 它们在同一份 dump 里**确实持有着锁**（`workload-ordered-1` 持两把、
/// `workload-reentrant` 在同一对象上出现两条 `- locked`），所以只要解析器或
/// 分析层多做一步「持锁 + 等待 = 死锁」就会误报。这里把原料边界钉住。
#[test]
fn negative_control_threads_never_enter_deadlock_candidates() {
    let parsed = Parsed::new(S07_JCMD);
    let participants: Vec<&str> = parsed
        .of(record_type::DEADLOCK_EVIDENCE)
        .into_iter()
        .flat_map(|record| Parsed::field(record, "participants").split(','))
        .collect();
    assert_eq!(participants.len(), 4, "死锁候选线程数应为 2 环 × 2 线程");
    for name in [
        "workload-ordered-1",
        "workload-ordered-2",
        "workload-reentrant",
    ] {
        assert!(
            !participants.contains(&name),
            "{name} 被当成死锁候选（GD-S07 analysis_must_not）"
        );
        // 负例线程都不是 BLOCKED：有序取锁在睡眠，重入者持锁后也在睡眠
        assert_eq!(parsed.state_of(name), "TIMED_WAITING", "{name} 状态错判");
    }
    // 反例用的锁地址上没有等待边：`waiters=0` 是「不成环」的直接原料
    let by_address = parsed.locks_by_address();
    for address in [
        "0x00000005a9f23f90",
        "0x00000005a9f23fa0",
        "0x00000005a9f23fb0",
    ] {
        let entry = by_address
            .get(address)
            .unwrap_or_else(|| panic!("{address} 的持锁记录丢失"));
        assert!(
            !entry.contains_key("WAITING_TO_LOCK") && !entry.contains_key("PARKING"),
            "反例锁 {address} 上出现了等待边：{entry:?}"
        );
    }
    // 同锁重入的观测必须保持原样（两条 HELD 同一地址同一线程），不得被去重成一条
    let reentrant_holds: Vec<&ParsedRecord> = parsed
        .of(record_type::LOCK_OWNERSHIP)
        .into_iter()
        .filter(|record| Parsed::field(record, "lock_address") == "0x00000005a9f23fb0")
        .collect();
    assert_eq!(
        reentrant_holds.len(),
        2,
        "重入监视器的两条 `- locked` 被合并，跨快照对齐时会丢一次观测"
    );
}

/// 死锁证据只能出**候选**：不得声明时长、不得声明长期阻塞（计划 §9 明确要求写进用例）。
#[test]
fn single_dump_deadlock_evidence_is_candidate_only() {
    for (label, text) in [("S07-jcmd", S07_JCMD), ("S07-jstack", S07_JSTACK)] {
        let parsed = Parsed::new(text);
        let sections = parsed.of(record_type::DEADLOCK_EVIDENCE);
        assert_eq!(sections.len(), 2);
        for record in &sections {
            assert_eq!(
                Parsed::field(record, "candidate_only"),
                "true",
                "{label}: 死锁证据被标成结论"
            );
            assert_eq!(
                Parsed::field(record, "duration_claimed"),
                "false",
                "{label}: 单份快照声明了时长"
            );
            assert_eq!(
                Parsed::field(record, "long_blocking_claim"),
                "false",
                "{label}: 单份快照断言了长期阻塞"
            );
            let scope = Parsed::field(record, "assertion_scope");
            assert!(
                scope.contains("单次快照") && scope.contains("不代表长期死锁"),
                "{label}: 断言范围说明缺失：{scope}"
            );
            // 「不得宣称已定位根因而不给出证据」：成环的两把锁与两个线程名必须在字段里
            let waits: Vec<(&String, &String)> = match &record.payload {
                ParsedPayload::JvmEvent(payload) => payload
                    .fields
                    .iter()
                    .filter(|(key, _)| key.starts_with("waits:"))
                    .map(|(key, value)| (key, value))
                    .collect(),
                _ => panic!("DEADLOCK_EVIDENCE 必须是 JvmEvent 载荷"),
            };
            assert_eq!(waits.len(), 2, "{label}: 等待边证据不足两条");
            for (key, value) in &waits {
                assert!(value.contains("<0x"), "{label}: {key} 没有锁地址：{value}");
                assert!(
                    value.contains("holder=name="),
                    "{label}: {key} 没有持有者线程名：{value}"
                );
                assert!(value.contains("(a "), "{label}: {key} 没有锁类型：{value}");
            }
        }
        assert_eq!(
            parsed
                .issue_codes()
                .get(td_issue::DEADLOCK_SCOPE_LIMITED)
                .copied(),
            Some(1),
            "{label}: 单次快照的范围限制没有进报告级问题"
        );
    }
}

/// 行内 `held by thread N` 形态（真实夹具不含，需合成样本）：只转述 JVM 写出的
/// 线程号，不把它扩展成「已经等了多久」。
#[test]
fn inline_held_by_thread_number_is_transcribed() {
    // 必须用 `concat!` 而不是 `\` 续行：Rust 的 `\`+换行会**吃掉下一行的前导空白**，
    // 状态行的 3 个空格一丢，`build_snapshot` 就按「顶格行结束线程块」提前收敛，
    // 锁行/帧行整体沦为 LOG_LINE——夹具里真实缩进是空格，合成样本必须还原这一点。
    let text = concat!(
        "2401:\n",
        "2026-12-01 10:00:00\n",
        "Full thread dump OpenJDK 64-Bit Server VM (25.202-b08 mixed mode)\n",
        "\"worker-1\" #21 daemon prio=5 os_prio=31 tid=0x0000000102038800 ",
        "nid=0x5a7b waiting for monitor entry [0x000000016b8f2000]\n",
        "   java.lang.Thread.State: BLOCKED (on object monitor)\n",
        "\tat demo.Holder.run(Holder.java:24)\n",
        "\t- waiting to lock <0x00000007cab12345> (a java.lang.Object) held by thread 37\n",
        "\t- locked <0x00000007cab12340> (a java.lang.Object)\n",
        "\n",
        "\"worker-2\" #22 daemon prio=5 os_prio=31 tid=0x0000000102038f00 ",
        "nid=0x5a7c waiting on condition [0x000000016b9f2000]\n",
        "   java.lang.Thread.State: TIMED_WAITING (sleeping)\n",
        "\tat java.lang.Thread.sleep(Native Method)\n",
        "\t- locked <0x00000007cab12345> (a java.lang.Object)\n",
        "\n",
    );
    let parsed = Parsed::new(text);
    let waits = parsed.of(record_type::LOCK_WAIT);
    assert_eq!(
        waits.len(),
        1,
        "记录分布：{:?} / 兜底行：{:?}",
        parsed.type_summary(),
        parsed.log_messages()
    );
    let record = waits[0];
    assert_eq!(Parsed::field(record, "monitor_kind"), "WAITING_TO_LOCK");
    assert_eq!(Parsed::field(record, "lock_address"), "0x00000007cab12345");
    assert_eq!(Parsed::field(record, "holder_source"), "DECLARED");
    assert_eq!(Parsed::field(record, "owner_of_waited_lock"), "thread=37");
    assert_eq!(Parsed::field(record, "holder_thread_id"), "37");
    // 行内已声明持有者 → 不该再报「持有者未知」
    assert_eq!(
        parsed
            .record_issue_codes()
            .get(td_issue::LOCK_OWNER_UNKNOWN)
            .copied()
            .unwrap_or(0),
        0
    );
    // 同一行的 `- locked` 也各自成记录，且不与等待记录混淆
    let held = parsed.of(record_type::LOCK_OWNERSHIP);
    assert_eq!(held.len(), 2);
    assert_eq!(Parsed::lock_thread(held[0]), "worker-1");
    assert_eq!(Parsed::lock_thread(held[1]), "worker-2");
    // 合成样本里没有 JVM 死锁声明，就一条死锁证据都不许出
    assert_eq!(parsed.of(record_type::DEADLOCK_EVIDENCE).len(), 0);
    assert_eq!(
        Parsed::field(parsed.snapshot(), "deadlock_section_count"),
        "0"
    );
    assert_eq!(Parsed::field(parsed.snapshot(), "blocked_count"), "1");
}

/// JVM 明说 `held by <unknown>` 时不得把 `<unknown>` 当线程身份落库。
///
/// 这是 HotSpot 拿不到 owner 时的**真实输出**；一旦当成身份，下游会拿一个字面量
/// 去建等待图，凭空多出一个「未知线程持锁」的节点。
#[test]
fn unknown_holder_placeholder_is_not_promoted_to_identity() {
    let text = concat!(
        "Full thread dump OpenJDK 64-Bit Server VM (25.202-b08 mixed mode)\n",
        "\"a\" #31 prio=5 tid=0x0000000102039800 nid=0x5a7d ",
        "waiting for monitor entry [0x000000016baf2000]\n",
        "   java.lang.Thread.State: BLOCKED (on object monitor)\n",
        "\tat demo.Ring.run(Ring.java:30)\n",
        "\t- waiting to lock <0x00000007cab12345> (a java.lang.Object)\n",
        "\n",
        "Found one Java-level deadlock:\n",
        "=============================\n",
        "\"a\":\n",
        "  waiting to lock monitor 0x0000000102039900 ",
        "(object 0x00000007cab12345, a java.lang.Object),\n",
        "  which is held by <unknown>\n",
        "\n",
        "Found 1 deadlock.\n",
    );
    let parsed = Parsed::new(text);
    let sections = parsed.of(record_type::DEADLOCK_EVIDENCE);
    assert_eq!(sections.len(), 1, "死锁段没被识别");
    let record = sections[0];
    assert_eq!(
        Parsed::field(record, "wait_edge_count"),
        "1",
        "等待边本身要保留，只是持有者未知"
    );
    assert_eq!(Parsed::field(record, "holder_declared_edges"), "0");
    assert_eq!(Parsed::field(record, "holder_unknown_edges"), "1");
    let wait = Parsed::field(record, "waits:a");
    assert!(
        wait.contains("holder=UNKNOWN"),
        "持有者没有落到 UNKNOWN：{wait}"
    );
    assert!(
        !wait.contains("<unknown>"),
        "`<unknown>` 被当成线程身份：{wait}"
    );
    assert!(wait.contains("0x00000007cab12345"), "锁地址丢失：{wait}");
    // JVM 自报 `Found 1 deadlock.` 与重建段数一致
    assert_eq!(
        Parsed::field(parsed.snapshot(), "deadlock_declared_total"),
        "1"
    );
    assert_eq!(
        Parsed::field(parsed.snapshot(), "deadlock_counts_match"),
        "true"
    );
    // 线程块里那条没写 `held by` 的等待同样只能落到 UNKNOWN 并记账，
    // 不得拿死锁段声明的 `<unknown>` 反推成身份（那是占位符不是线程）。
    let waits = parsed.of(record_type::LOCK_WAIT);
    assert_eq!(
        waits.len(),
        1,
        "行内等待记录没进锁等待：{:?}",
        parsed.type_summary()
    );
    assert_eq!(Parsed::field(waits[0], "holder_source"), "NOT_DECLARED");
    assert_eq!(Parsed::field(waits[0], "owner_of_waited_lock"), "UNKNOWN");
    assert_eq!(
        parsed
            .record_issue_codes()
            .get(td_issue::LOCK_OWNER_UNKNOWN)
            .copied(),
        Some(1)
    );
}
