//! POC-13 的自证臂：**不起任何 JVM** 也必须能跑。
//!
//! 门禁的 `08-poc-test` 步跑 `--workspace`，而 CI 三平台上一台 JDK 都没有（入口文档 §4）。
//! 因此本文件的用例全部打在纯函数上：§16.2/§16.4 的词表对账、两路枚举的分歧披露、
//! 四组合的判定表、以及 `jdk::run` 的超时纪律。真跑 JVM 的那一部分在 `src/main.rs`，
//! 它缺席时按 §5.5 落 SKIPPED + 退出码 2，不在这里充数。
//!
//! # 为什么第一个用例是「抄规范」
//!
//! 本 crate 的八项能力名与七态标签是**手抄**自 `JPA-09-004 §16.2/§16.4` 的。手抄就会漂移，
//! 而漂移的后果是「我们验了八项，但不是规范要求的那八项」——这种错在任何运行时测试里都
//! 不会显形，因为它自洽。故直接把规范原文解析出来逐字对账（PD-31 族的正解）。

use std::path::Path;
use std::time::Duration;

use poc_13_jvm_online::attach::{looks_like, parse_pid_line};
use poc_13_jvm_online::capability::{ARMS_16_2, LABELS_16_4};
use poc_13_jvm_online::discovery::{parse_jps, parse_ps, reconcile, Candidate};
use poc_13_jvm_online::jdk::{run, Jdk};
use poc_13_jvm_online::thread_dump::{count, judge, Channel, Probe};

fn spec_text() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/JPA-09-004《技术验证与 PoC 计划》.md");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("读不到 {}：{error}", path.display()))
}

/// 取 `### <节标题>` 到下一个 `###` 之间的 `- 项。` 列表，去掉行尾句点。
fn bullets(section: &str) -> Vec<String> {
    let text = spec_text();
    let mut rows = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with("### ") {
            inside = line.starts_with(&format!("### {section}"));
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(item) = line.strip_prefix("- ") {
            // 剥句点时两种都要剔：本仓规范正文用**中文句号**收尾（本轮首跑就是被
            // `SUPPORTED。` 判红的），只剔 ASCII `.` 会得到一个“看不出来却不相等”的串。
            rows.push(
                item.trim()
                    .trim_end_matches(['.', '\u{3002}'])
                    .trim()
                    .to_string(),
            );
        }
    }
    assert!(!rows.is_empty(), "规范里没解析到 §{section} 的列表");
    rows
}

#[test]
fn the_arm_list_matches_the_spec() {
    let spec = bullets("16.2 实验内容");
    assert_eq!(
        spec.len(),
        ARMS_16_2.len(),
        "§16.2 列了 {} 项，本 crate 当 {} 项在验",
        spec.len(),
        ARMS_16_2.len()
    );
    for (index, name) in spec.iter().enumerate() {
        assert_eq!(
            ARMS_16_2[index],
            name,
            "第 {} 项与本 crate 的常量不一致（规范：{name:?}）",
            index + 1
        );
    }
}

#[test]
fn the_label_list_matches_the_spec() {
    let spec = bullets("16.4 测试结果");
    let spec: Vec<&str> = spec.iter().map(String::as_str).collect();
    assert_eq!(spec, LABELS_16_4.to_vec(), "§16.4 的七态必须逐字一致");
}

fn row(pid: u32, descriptor: &str) -> Candidate {
    Candidate {
        pid,
        descriptor: descriptor.to_string(),
    }
}

#[test]
fn agreement_on_the_same_pids_is_supported() {
    let ps = vec![row(100, "/Library/Java/java"), row(200, "/usr/bin/java")];
    let jps = vec![row(100, "com.example.A"), row(200, "com.example.B")];
    let report = reconcile(ps, jps, true, true, true);
    assert_eq!(report.grade, "SUPPORTED");
    assert_eq!(report.agreed, vec![100, 200]);
    assert!(report.unexplained.is_empty());
}

#[test]
fn the_probe_own_jps_process_is_explained_not_counted_as_divergence() {
    // `jps` 是原生启动器（comm 末段不是 java），它会出现在 ps 的枚举范围内；
    // 而真机实测它同时也会出现在 `jps -l` 自己的输出里（见下一条）——两侧都得排除。
    let ps = vec![
        row(100, "/Library/Java/java"),
        row(900, "/Library/Java/jps"),
    ];
    let jps = vec![row(100, "com.example.A")];
    let report = reconcile(ps, jps, true, true, true);
    assert_eq!(report.self_tool_rows, 1, "自拉工具应被单独计数");
    assert!(report.unexplained.is_empty(), "自身工具不算无法解释的分歧");
    assert_eq!(report.grade, "SUPPORTED");
    assert!(report
        .notes
        .iter()
        .any(|note| note.contains("本工具自己拉起的诊断子进程")));
}

#[test]
fn jps_lists_itself_and_that_is_not_a_divergence() {
    // 本机实测（temurin-21.0.13.1 与 8u202）：`jps -l` 会把执行枚举的自己列为
    // `jdk.jcmd/sun.tools.jps.Jps`（JDK 9+）或 `sun.tools.jps.Jps`（JDK 8），
    // 而 ps 侧看不到它（comm 不是 java）。不排除 ⇒ 臂 1 永远 PARTIALLY_SUPPORTED。
    for (pid, descriptor) in [
        (901u32, "jdk.jcmd/sun.tools.jps.Jps"),
        (902, "sun.tools.jps.Jps"),
    ] {
        let report = reconcile(
            vec![row(100, "/Library/Java/java")],
            vec![row(100, "com.example.A"), row(pid, descriptor)],
            true,
            true,
            true,
        );
        assert_eq!(report.self_jps_rows, 1, "{descriptor} 是枚举自身");
        assert!(
            report.jps_only.iter().any(|row| row.pid == pid),
            "原始行仍要留在证据里，只是不计入分歧"
        );
        assert_eq!(report.grade, "SUPPORTED", "{descriptor} 不得造出假分歧");
        assert!(report
            .notes
            .iter()
            .any(|note| note.contains("jps 把枚举自身列为 JVM")));
    }
}

#[test]
fn text_only_attribution_gets_the_measured_cells_wrong() {
    // 四串本机实测原文⇒ D-163。期望值就是「哪些格文本读不对」的结论本身。
    assert_eq!(
        looks_like("com.sun.tools.attach.AttachNotSupportedException: The VM does not support the attach mechanism"),
        "disabled",
        "两代 JDK 对 DisableAttachMechanism 同形"
    );
    assert_eq!(
        looks_like("com.sun.tools.attach.AttachNotSupportedException: pid: 55352, state is not ready to participate in attach handshake!"),
        "ambiguous",
        "JDK 21 把「不存在 / 非 JVM / 已退出」合成同一句"
    );
    assert_eq!(
        looks_like("com.sun.tools.attach.AttachNotSupportedException: Unable to open socket file: target process not responding or HotSpot VM not loaded"),
        "disabled",
        "这句在 Linux 上是禁用，而本机 JDK 8 拿它描一台非 JVM⇒ 误判的现场"
    );
    assert_eq!(
        looks_like("java.io.IOException: No such process"),
        "gone",
        "JDK 8 对未分配 PID"
    );
    // 反例：无「not responding」也不含已知针的文本不得被猜成任何一种归因。
    assert_eq!(looks_like("jcmd: command not found"), "other");
}

#[test]
fn unexplained_divergence_downgrades_instead_of_guessing() {
    // 计划 §Stage 5 的硬约束：「多路不一致时降级为 UNKNOWN 并披露分歧，不得猜」。
    let ps = vec![row(100, "/Library/Java/java")];
    let jps = vec![row(100, "a"), row(777, "b")];
    let report = reconcile(ps, jps, true, true, true);
    assert_eq!(report.grade, "PARTIALLY_SUPPORTED");
    assert_eq!(report.jps_only, vec![row(777, "b")]);
    assert!(report.notes.iter().any(|note| note.contains("不猜")));
}

#[test]
fn one_path_being_unavailable_is_not_read_as_no_jvm() {
    // 精简版 JDK 没有 jps：一路没跑成 ≠ 本机没有 JVM，也不能当成两路一致。
    let report = reconcile(vec![], vec![], true, false, false);
    assert_eq!(report.grade, "PARTIALLY_SUPPORTED");
    let both = reconcile(vec![], vec![], false, false, false);
    assert_eq!(both.grade, "UNAVAILABLE");
}

#[test]
fn an_expected_target_invisible_to_both_paths_is_not_detected() {
    // 两路都成功但都空，而我们**确实**拉起了一台目标 ⇒ 枚举整体失效，不能念成「本机无 JVM」。
    let report = reconcile(vec![], vec![], true, true, true);
    assert_eq!(report.grade, "NOT_DETECTED");
    let none = reconcile(vec![], vec![], true, true, false);
    assert_eq!(none.grade, "SUPPORTED");
}

#[test]
fn parsers_ignore_noise_lines() {
    let ps = "PID COMM\nnot-a-number /bin/sh\n  42 /bin/cat\n  43 /Library/Java/JavaVirtualMachines/x/Contents/Home/bin/java\n  44 /bin/javac\n";
    let rows = parse_ps(ps);
    assert_eq!(
        rows.iter().map(|r| r.pid).collect::<Vec<u32>>(),
        vec![43],
        "只认真正的 JVM 启动器：表头、非数字、`javac` 都不算"
    );
    let jps = parse_jps("1234 com.example.Main\n\n5678\n");
    assert_eq!(jps.len(), 2, "jps 的两行（含无主类行）都是候选");
    assert_eq!(jps[1].descriptor, "");
}

#[test]
fn count_separates_section_header_from_held_rows() {
    let text = "\"main\" #1 prio=5 os_prio=31 tid=0x1 nid=0x2 waiting on condition\n\
        Locked ownable synchronizers:\n\
        \t- <0x0000007f00000000> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)\n\
        \t- None\n";
    let (header, held, blocks, virtuals) = count(text);
    assert_eq!((header, held, blocks, virtuals), (1, 1, 1, 0));
}

#[test]
fn virtual_count_needs_the_standalone_token_on_a_block_header() {
    // JPA-04-007 §1 第 3 条：判据是块首行上的独立 `virtual` token。整串 grep 只会命中
    // 载体辅助线程 `"VirtualThread-unparker"`，那与「有几台虚拟线程」毫无关系。
    let with_virtual = "\"busy-vt-0\" #24 virtual\n\
        Locked ownable synchronizers:\n\t- None\n\
        \"VirtualThread-unparker\" #30 daemon prio=5\n";
    let (header, _held, blocks, virtuals) = count(with_virtual);
    assert_eq!(
        (header, blocks, virtuals),
        (1, 2, 1),
        "unparker 不得计入虚拟线程"
    );
}

fn probe(channel: Channel, long: bool, header_rows: usize) -> Probe {
    Probe {
        channel,
        long,
        ok: true,
        timed_out: false,
        millis: 10,
        bytes: 1000,
        header_rows,
        held_rows: header_rows,
        thread_blocks: 3,
        virtual_marker_rows: 0,
        carrier_helper_rows: 0,
        error: None,
    }
}

#[test]
fn the_flag_shape_is_reported_as_flag_minus_l_not_as_tool() {
    // 本机实测形状：jcmd / jcmd -l / jstack / jstack -l = 无/有/无/有 ⇒ 决定变量是 `-l`。
    let probes = vec![
        probe(Channel::Jcmd, false, 0),
        probe(Channel::Jcmd, true, 4),
        probe(Channel::Jstack, false, 0),
        probe(Channel::Jstack, true, 4),
    ];
    let matrix = judge(&probes, true);
    assert_eq!(matrix.determinant, "flag -l");
    assert!(
        !matrix.spec_claim_holds,
        "「只有 jstack -l 输出」这句规范原文在本机不成立"
    );
    assert_eq!(matrix.grade, "SUPPORTED");
}

#[test]
fn the_tool_shape_is_the_only_one_where_the_spec_claim_holds() {
    // 规范原文字面的形状：jcmd 带不带 -l 都不输出，jstack 只在 -l 下输出。
    // 这时两个变量都在起作用，所以 determinant 不是单纯的 `tool`，而是 `tool + flag`。
    let probes = vec![
        probe(Channel::Jcmd, false, 0),
        probe(Channel::Jcmd, true, 0),
        probe(Channel::Jstack, false, 0),
        probe(Channel::Jstack, true, 4),
    ];
    let matrix = judge(&probes, true);
    assert!(matrix.spec_claim_holds, "此形状才是规范原文描述的情形");
    assert_eq!(matrix.determinant, "tool + flag");
    assert_eq!(matrix.grade, "SUPPORTED");
}

#[test]
fn an_always_present_section_does_not_validate_the_spec_claim() {
    // 段恒在（1111）与规范原文相反：不能因为“采得到”就当断言成立。
    let probes = vec![
        probe(Channel::Jcmd, false, 4),
        probe(Channel::Jcmd, true, 4),
        probe(Channel::Jstack, false, 4),
        probe(Channel::Jstack, true, 4),
    ];
    let matrix = judge(&probes, true);
    assert!(!matrix.spec_claim_holds);
    assert_eq!(matrix.determinant, "always");
}

#[test]
fn a_target_that_holds_nothing_yields_no_verdict() {
    // 四组合全 0 且目标自报没持锁 ⇒ 「段缺失」与「没锁可显」不可区分，本臂必须无结论。
    let probes = vec![
        probe(Channel::Jcmd, false, 0),
        probe(Channel::Jcmd, true, 0),
        probe(Channel::Jstack, false, 0),
        probe(Channel::Jstack, true, 0),
    ];
    let matrix = judge(&probes, false);
    assert_eq!(matrix.determinant, "undetermined");
    assert!(!matrix.spec_claim_holds);
    assert_eq!(matrix.grade, "UNAVAILABLE");
}

#[test]
fn a_failing_channel_downgrades_without_inventing_a_shape() {
    let mut failing = probe(Channel::Jstack, true, 0);
    failing.ok = false;
    failing.error = Some("jstack: command not found".to_string());
    let probes = vec![
        probe(Channel::Jcmd, false, 0),
        probe(Channel::Jcmd, true, 4),
        probe(Channel::Jstack, false, 4),
        failing,
    ];
    let matrix = judge(&probes, true);
    assert_eq!(matrix.grade, "PARTIALLY_SUPPORTED");
    // jcmd 侧 0/4、jstack 侧 4/0 —— 与「旗标决定」相反，落 mixed 而不是硬套某个模式。
    assert_eq!(matrix.determinant, "mixed");
}

#[test]
fn run_enforces_its_deadline_instead_of_hanging() {
    // macOS 没有 `timeout` 命令（入口文档 §4），超时只能自己实现。这条用例不打 JDK，
    // 只验 `/bin/sleep` 会不会被我们的 deadline 拦住 —— F 臂的开销数据就建在这上面。
    let started = std::time::Instant::now();
    let result = run(Path::new("/bin/sleep"), &["30"], Duration::from_millis(300));
    assert!(result.timed_out, "30 s 的 sleep 必须在 300 ms 处被判超时");
    assert!(!result.ok);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "deadline 失效：实际等了 {:?}",
        started.elapsed()
    );
    let missing = run(
        Path::new("/definitely/not/here"),
        &[],
        Duration::from_secs(1),
    );
    assert!(
        missing.spawn_error.is_some(),
        "命令不存在要回 spawn_error，不能 panic"
    );
}

#[test]
fn major_of_survives_both_real_version_strings() {
    // 本机两臂的真机原文。
    assert_eq!(
        Jdk::major_of(r#"openjdk version "1.8.0_202" 2022-01-18"#),
        Some(8),
        "JDK 8 串的第一段是 1，必须看第二段"
    );
    assert_eq!(
        Jdk::major_of(r#"openjdk version "21.0.5" 2024-10-15 LTS"#),
        Some(21)
    );
    assert_eq!(Jdk::major_of(r#"java version "25" 2025-09-16"#), Some(25));
    assert_eq!(Jdk::major_of("no digits here"), None);
}

#[test]
fn pid_line_parsing_covers_both_mxbean_shapes() {
    assert_eq!(
        parse_pid_line("LOCK_TARGET holders=2 waiters=3 virtuals=4 pid=48123"),
        Some(48123)
    );
    // JDK 8 的 RuntimeMXBean#getName() 是 `pid@host`，若整串塞给 parse 会得到 None。
    assert_eq!(parse_pid_line("SELF pid=48123@macbook"), Some(48123));
    assert_eq!(parse_pid_line("no pid here"), None);
}
