//! Attach 通道真 JVM 冒烟（计划 §Stage 5 的实证面；POC-13 的 Attach 臂）。
//!
//! # 为什么需要它
//!
//! crate 内的用例跑的是**假桥录制**——它们能钉住编排语义（拒绝分类、状态机、台账），
//! 但钉不住一件事：`AttachBridge.java` 在真目标上到底能不能走完
//! `get_info → list_jvms → attach → get_agent_properties → startLocal → detach` 这条链。
//! 反射调用 `com.sun.tools.attach` 的三个坑（JDK 8 在 `lib/tools.jar`、JDK 9+ 在
//! `jdk.attach` 模块、`startLocalManagementAgent` 在 JDK 8 上根本不存在）只有真跑才暴露，
//! 而假桥永远回一份漂亮的应答。
//!
//! # 用法
//!
//! ```text
//! crates/collector-attach/java/smoke.sh
//! ```
//!
//! 或手工（先编译桥，再起一台目标 JVM）：
//!
//! ```text
//! cargo run --offline -p jpa-collector-attach --example attach_live_smoke -- \
//!     --java-home "$JAVA_HOME" --classes target/attach-bridge/jdk21/classes --pid 12345
//! ```
//!
//! # 本件判的六条（任一条没回来就是 FAIL）
//!
//! | 操作 | 断言 |
//! |---|---|
//! | `get_info` | 桥宿主 `attach_available=true`（§5.3 第 2 条的前置） |
//! | `list_jvms` | `VirtualMachine.list()` 列出了目标（§5.3 第 1 条） |
//! | `attach` | 回执 `target_pid` 等于请求 PID（§4.4 第 2 条的交叉核对） |
//! | `get_agent_properties` | 拿到非空属性表（§5.3 第 6 条） |
//! | `start_local_management_agent` | 拿到连接器地址与**降级方法名**（计划 §Stage 5 原文） |
//! | `detach` | 会话落 `Completed` 且 `DetachRecord::Detached`（§4.4 第 3/6 条） |
//!
//! # 两件本件**不**做的事
//!
//! 1. **不做六条目标确认**：那是 `identity.rs` + POC-13 Discovery 臂的面。本件为把 attach
//!    链跑通而直接给 `Confirmed`，故它的结论只覆盖「协议往返」，不得被引用成「身份校验
//!    已通过」——这句口径同时写进 JSON 出口，防止数据档被断章取义。
//! 2. **不解析 Thread Dump**：见 `thread_dump.rs`，产出交给 `jpa-parser-thread-dump`。

use std::path::PathBuf;

use jpa_collector_core::bridge::{
    probe_version, select_installation, BridgeSpec, JavaInstallation, MIN_BRIDGE_JDK_MAJOR,
};
use jpa_collector_core::contract::{
    AdapterId, BridgeId, CollectionMetadata, CollectionResult, CollectionSession,
};
use jpa_collector_core::json;
use jpa_domain::ids::CollectionSessionId;
use jpa_kernel::{JpaError, SourceKind, Timestamp};

use jpa_collector_attach::attach::{
    operation, AttachBridge, AttachTimeouts, DetachRecord, MAIN_CLASS,
};
use jpa_collector_attach::identity::{ConfirmationVerdict, TargetConfirmation};
use jpa_collector_attach::transport::ProcessTransport;

/// 一次冒烟的参数。
struct Options {
    /// 桥宿主候选（可重复 `--java-home`；顺序即优先级，`select_installation` 不排序）
    java_homes: Vec<PathBuf>,
    /// 已编译的桥 class 目录
    classes: PathBuf,
    /// attach 目标 pid
    pid: u32,
    /// 机器可读汇总的落盘路径（POC-13 数据档）
    json_out: Option<PathBuf>,
}

/// 六条判定的结果。`None` = 该条没跑成（与「跑成但值为假」严格分开）。
#[derive(Default)]
struct Report {
    host: String,
    /// 桥的实际 classpath（JDK 8 臂必须含 `lib/tools.jar`，否则 `com.sun.tools.attach`
    /// 到运行期才看不到，报出来的是 ATTACH_UNSUPPORTED 而不是「参数错了」）。
    bridge_classpath: String,
    bridge_pid: u32,
    attach_available: Option<bool>,
    listed_jvms: Option<usize>,
    target_listed: Option<bool>,
    target_pid_matches: Option<bool>,
    agent_property_count: Option<usize>,
    system_property_count: Option<usize>,
    local_connector: Option<String>,
    start_method: Option<String>,
    detached: Option<bool>,
    ledger_entries: usize,
    unfinished: usize,
    /// 会话最终状态标签（`Completed` 是唯一的 PASS 值）
    final_state: String,
    failures: Vec<String>,
}

fn main() {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(message) => {
            eprintln!("参数错误：{message}");
            eprintln!(
                "用法：attach_live_smoke --java-home <dir> --classes <dir> --pid <pid> [--json <path>]"
            );
            std::process::exit(2);
        }
    };
    let mut report = Report::default();
    if let Err(error) = run(&opts, &mut report) {
        // 连桥都没起来：六条全部记为「未回」而不是「否」——两者在 POC-13 的数据档里
        // 是完全不同的结论（本机不支持 vs 环境跑不起来）。
        report
            .failures
            .push(format!("链路中断：{}", error.summary()));
    }
    print(&report);
    // JSON 出口必须看见 failures，否则读数据档的人只能从 final_state 反推失败原因。
    emit_json(&opts, &report);
    if report.failures.is_empty() {
        println!("\n结论：PASS（六条全部往返）");
        return;
    }
    println!("\n结论：FAIL（未达条目 {:?}）", report.failures);
    std::process::exit(1);
}

/// 跑完整条链。返回 `Err` 只在「连桥都起不来」时发生——那时六条都无从判定。
fn run(opts: &Options, report: &mut Report) -> Result<(), JpaError> {
    // 先占位：中途 `?` 抛出时，数据档读到的是「未达」而不是空串。
    report.final_state = "未达（链路中断）".to_string();
    let mut candidates = Vec::new();
    for home in &opts.java_homes {
        let java = home.join("bin").join("java");
        match probe_version(&java) {
            Ok(facts) => {
                report.host = format!("{} (major {})", home.display(), facts.major);
                candidates.push(JavaInstallation::probe(home.clone(), java, facts));
            }
            Err(error) => {
                // 一台候选不可用不是失败，但**必须说出跳过理由**：否则「JAVA_HOME 写错了」
                // 会被读成「本机不支持 attach」。
                eprintln!("跳过候选 {}：{}", home.display(), error.summary());
            }
        }
    }
    // attach 通道要求 `com.sun.tools.attach` 可用：JDK 8 是 tools.jar、9+ 是 jdk.attach 模块，
    // `require_attach = true` 让 `select_installation` 去实探文件系统而不是凭猜。
    let installation = select_installation(&candidates, MIN_BRIDGE_JDK_MAJOR, true)?;

    let spec = BridgeSpec::pipes_only(installation.clone(), MAIN_CLASS);
    // 桥宿主选了就得按它选出的那一臂拼 classpath：`classpath_for_bridge` 在 JDK 8 上
    // 追加 `lib/tools.jar`，9+ 上只给类目录。少了这一步，同一份桥会在 JDK 8 臂
    // 整臂跑挂（本机实测），而错会归给「attach 不可用」而不是「我们的启动错了」。
    let classpath = installation.classpath_for_bridge(&opts.classes);
    // 拼串走 core 的 `classpath_flag`（它用 `CLASSPATH_SEPARATOR`），不在这里硬编 `:`——
    // 本文件跑在 Windows 上时 `:` 会给出一个骗人的 classpath 记录。
    report.bridge_classpath = installation.classpath_flag(&classpath).unwrap_or_default();
    spec.validate()?;
    // 程序参数只给三个上限开关：桥**不接受** `--pid`（目标由请求行给出并经二次校验）。
    let program_args = vec![
        format!("--idle-ms={}", AttachTimeouts::millis(spec.idle_timeout)),
        format!(
            "--max-runtime-ms={}",
            AttachTimeouts::millis(spec.max_runtime)
        ),
        format!("--max-output-chars={}", spec.max_output_bytes),
    ];
    let transport =
        ProcessTransport::spawn(&spec, &classpath, &program_args, AttachTimeouts::defaults())?;
    report.bridge_pid = transport.pid();

    let mut bridge = AttachBridge::new(transport).with_timeouts(AttachTimeouts::defaults());
    bridge.validate_timeouts()?;
    let session = CollectionSession::new(
        CollectionSessionId::new(),
        opts.pid,
        BridgeId {
            pid: report.bridge_pid,
            started_at_millis: 0,
        },
        operation::ATTACH,
    );
    bridge.begin(session)?;
    // 口径声明见文件头「本件不做的事」第 1 条：这里给的是**未经六条确认**的 Confirmed。
    bridge.validate_target(&confirmed(), Timestamp::now())?;

    // 1. get_info：桥宿主的 attach 能力。
    match bridge.info("smoke-info", Timestamp::now()) {
        Ok(info) => report.attach_available = info.attach_available,
        Err(error) => report
            .failures
            .push(format!("get_info：{}", error.summary())),
    }
    if report.attach_available != Some(true) {
        // `None`（桥没答）与 `false`（这台 JDK 真没 attach）都必须红，但它们不是同一条
        // 失败：后者是环境结论，前者是协议缺陷。
        report.failures.push(format!(
            "get_info.attach_available={:?}：{}",
            report.attach_available,
            if report.attach_available.is_none() {
                "桥未答这一项（协议缺项）"
            } else {
                "桥宿主看不到 com.sun.tools.attach"
            }
        ));
    }

    // 2. list_jvms：`VirtualMachine.list()` 臂（与 ps / jcmd -l / /proc 互为交叉核对）。
    match bridge.list_jvms("smoke-list", Timestamp::now()) {
        Ok(descriptors) => {
            let want = opts.pid.to_string();
            report.listed_jvms = Some(descriptors.len());
            report.target_listed = Some(descriptors.iter().any(|row| row.pid == want));
            if report.target_listed != Some(true) {
                report.failures.push(format!(
                    "list_jvms 没列出目标 {want}（列出 {:?}）：这台 JDK 的 attach 命名空间看不到它",
                    descriptors
                        .iter()
                        .map(|row| row.pid.clone())
                        .collect::<Vec<_>>()
                ));
            }
        }
        Err(error) => report
            .failures
            .push(format!("list_jvms：{}", error.summary())),
    }

    // 3. attach：这一步把会话推到 ATTACHED，后面的调用才合法。
    //    不用 `?`：attach 失败时后面的判定要记为「未回」而不是直接抛出一走了之
    //    ——`ProcessTransport::Drop` 会 kill 桥，但只有走到下面才会执行。
    let mut attached = false;
    match bridge.attach("smoke-attach", Timestamp::now()) {
        Ok(info) => {
            attached = true;
            report.target_pid_matches = Some(info.target_pid == opts.pid);
            if report.target_pid_matches != Some(true) {
                report.failures.push(format!(
                    "attach 回执 pid {} ≠ 请求 pid {}",
                    info.target_pid, opts.pid
                ));
            }
        }
        Err(error) => report.failures.push(format!("attach：{}", error.summary())),
    }

    // 4~6 只在已 attach 时跑：`require_attached` 会把未 attach 的会话判成拒绝，
    // 报出来的是无关的编排错，而不是真实的环境限制。
    if attached {
        // 4. get_agent_properties（§5.3 第 6 条）。
        match bridge.agent_properties("smoke-props", Timestamp::now()) {
            Ok(properties) => {
                report.agent_property_count = Some(properties.entries.len());
                if properties.entries.is_empty() {
                    report.failures.push(
                        "get_agent_properties 回了空表（真 JVM 不可能一个 agent 属性都没有）"
                            .to_string(),
                    );
                }
            }
            Err(error) => report
                .failures
                .push(format!("get_agent_properties：{}", error.summary())),
        }

        // 5. 系统属性（§5.3 第 5 条）：identity 的 JVM 特征最便宜的一条直接证据。
        match bridge.system_properties("smoke-sysprops", Timestamp::now()) {
            Ok(system) => report.system_property_count = Some(system.entries.len()),
            Err(error) => report
                .failures
                .push(format!("get_system_properties：{}", error.summary())),
        }

        // 6. start_local_management_agent（有副作用，方法名必须落档）。
        match bridge.start_local_management_agent("smoke-start", Timestamp::now()) {
            Ok(started) => {
                report.local_connector = started.local_connector_address.clone();
                report.start_method = started.method.clone();
                if started.local_connector_address.is_none() {
                    report.failures.push(
                        "startLocal 成功却没读到本地连接器地址（下一跳 JMX 通道必然连不上）"
                            .to_string(),
                    );
                }
            }
            Err(error) => report
                .failures
                .push(format!("start_local_management_agent：{}", error.summary())),
        }
    } else {
        report
            .failures
            .push("attach 未成功，第 4~6 条无从判定（均记为未回）".to_string());
    }

    // 7. detach（§4.4 第 3 条：attach 之后要尽快 detach）。detach 失败不把会话推到
    //    Completed——转移表里 DetachFailed 是终态，没有出边。
    if attached {
        match bridge.detach("smoke-detach", Timestamp::now()) {
            Ok(()) => {
                report.detached = Some(matches!(
                    bridge.detach_record(),
                    Some(DetachRecord::Detached { .. })
                ));
                if report.detached != Some(true) {
                    report.failures.push(
                        "detach 返回成功但 DetachRecord 不是 Detached（结论与行为不一致）"
                            .to_string(),
                    );
                }
            }
            Err(error) => {
                report.detached = Some(false);
                report.failures.push(format!("detach：{}", error.summary()));
            }
        }
    }

    // 只有 detach 落定才能 complete：跳过 detach 宣布成功在转移表上就不合法。
    if attached && report.detached == Some(true) {
        if let Err(error) = bridge.complete(empty_result(), Timestamp::now()) {
            report
                .failures
                .push(format!("complete：{}", error.summary()));
        }
    } else if !attached {
        // 未 attach 的会话停在 Validating，只能按失败收敛；complete 会多报一条无关错。
        report
            .failures
            .push("会话未进入 Attached，不做 complete".to_string());
    }
    report.final_state = bridge
        .state()
        .map_or_else(|| "无会话".to_string(), |state| state.label().to_string());

    // 台账自洽性（§4.4 第 4 条）。
    report.ledger_entries = bridge.ledger().len();
    report.unfinished = bridge.unfinished_operations().len();
    if report.unfinished > 0 {
        report
            .failures
            .push("台账里有未收尾的操作（§4.4 第 4 条）".to_string());
    }

    // 让桥自己退出；失败不判红，本端紧接着就 kill + wait。
    bridge.shutdown("smoke-shutdown", Timestamp::now());
    Ok(())
}

fn confirmed() -> TargetConfirmation {
    TargetConfirmation {
        checks: Vec::new(),
        verdict: ConfirmationVerdict::Confirmed,
    }
}

fn empty_result() -> CollectionResult {
    CollectionResult::empty(CollectionMetadata::new(
        AdapterId::ATTACH,
        SourceKind::Attach,
        "attach",
    ))
}

/// 取一个开关的值并前移游标。
///
/// 不用闭包：闭包会借住 `index`，与循环体自己的 `index += 1` 打不起来。
fn take_value(argv: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    *index += 1;
    argv.get(*index).cloned().ok_or_else(|| {
        format!("{flag} 缺值（attach 桥本身不接受 --pid，这里的是本冒烟程序的目标选择参数）")
    })
}

fn parse_args() -> Result<Options, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut java_homes = Vec::new();
    let mut classes = None;
    let mut pid = None;
    let mut json_out = None;
    let mut index = 0;
    while index < argv.len() {
        let flag = argv[index].clone();
        match flag.as_str() {
            "--java-home" => java_homes.push(PathBuf::from(take_value(&argv, &mut index, &flag)?)),
            "--classes" => classes = Some(PathBuf::from(take_value(&argv, &mut index, &flag)?)),
            "--pid" => {
                let raw = take_value(&argv, &mut index, &flag)?;
                pid = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("pid 不是无符号整数：{raw}"))?,
                );
            }
            "--json" => json_out = Some(PathBuf::from(take_value(&argv, &mut index, &flag)?)),
            other => return Err(format!("未知参数 {other}")),
        }
        index += 1;
    }
    if java_homes.is_empty() {
        return Err("至少要一个 --java-home".to_string());
    }
    Ok(Options {
        java_homes,
        classes: classes.ok_or("--classes 必填（先跑 java/smoke.sh 编译桥）")?,
        pid: pid.ok_or("--pid 必填（attach 目标）")?,
        json_out,
    })
}

fn print(report: &Report) {
    println!("桥宿主：{}", report.host);
    println!("桥 classpath：{}", report.bridge_classpath);
    println!("桥进程：pid {}", report.bridge_pid);
    let yes_no = |value: Option<bool>| match value {
        Some(true) => "是",
        Some(false) => "否",
        None => "未回",
    };
    println!(
        "get_info.attach_available：{}",
        yes_no(report.attach_available)
    );
    println!(
        "list_jvms：{}，含目标：{}",
        report
            .listed_jvms
            .map_or_else(|| "未回".to_string(), |count| format!("{count} 台")),
        yes_no(report.target_listed)
    );
    println!(
        "attach 回执 PID 相符：{}",
        yes_no(report.target_pid_matches)
    );
    println!(
        "get_agent_properties：{}",
        report
            .agent_property_count
            .map_or_else(|| "未回".to_string(), |count| format!("{count} 项"))
    );
    println!(
        "get_system_properties：{}",
        report
            .system_property_count
            .map_or_else(|| "未回".to_string(), |count| format!("{count} 项"))
    );
    println!(
        "local connector：{}",
        report.local_connector.as_deref().unwrap_or("未回")
    );
    println!(
        "startLocal 走的方法：{}",
        report.start_method.as_deref().unwrap_or("未回")
    );
    println!("detach 已回收：{}", yes_no(report.detached));
    println!("会话终态：{}", report.final_state);
    println!(
        "台账：{} 条，未收尾 {} 条",
        report.ledger_entries, report.unfinished
    );
}

/// JSON 与打印共用同一份 [`Report`]（两份出口对不上时，门禁第一步就该红）。
fn emit_json(opts: &Options, report: &Report) {
    let Some(path) = &opts.json_out else { return };
    let value = json::json!({
        "host": report.host,
        "bridge_classpath": report.bridge_classpath,
        "bridge_pid": report.bridge_pid,
        "attach_available": report.attach_available,
        "listed_jvms": report.listed_jvms,
        "target_listed": report.target_listed,
        "target_pid_matches": report.target_pid_matches,
        "agent_property_count": report.agent_property_count,
        "system_property_count": report.system_property_count,
        "local_connector": report.local_connector,
        "start_method": report.start_method,
        "detached": report.detached,
        "final_state": report.final_state,
        "ledger_entries": report.ledger_entries,
        "unfinished": report.unfinished,
        "failures": report.failures,
        "note": "身份六条确认不在本件范围内，结论只覆盖 attach 协议往返",
    });
    match json::to_vec_pretty(&value) {
        Ok(body) => {
            if let Err(error) = std::fs::write(path, body) {
                eprintln!("汇总落盘失败（{}）：{error}", path.display());
            }
        }
        Err(error) => eprintln!("汇总序列化失败：{error}"),
    }
}
