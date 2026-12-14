//! `jpa thread` / `jpa lock` / `jpa trace` 三个命令组的端到端验收（P6 计划 §Stage 6.1）。
//!
//! ## 为什么库层有 93 个 lib 测试还要在二进制上再跑
//!
//! `jpa-application` 的单测证的是服务判定本身；本文件证的是**判定能穿过
//! 「参数解析 → 服务调用 → 输出格式 → 退出码」这条真实链路到达用户**。中间任何一环
//! 丢字段（`--second-file` 没接到、`--focus` 被吞、退出码被入口层硬编码 0）都不会让
//! 库测试变红。
//!
//! ## 本文件钉住的三件事
//!
//! 1. **逐数对账**：GD-S07 与 GD-P25 的 golden 数字必须从 CLI 原样出来。
//!    golden 的权威来源是独立实现（`waitgraph-census.py` / `otlp-census.py`），
//!    不是被测实现回读（R-23）。
//! 2. **免责段前置**：三条免责段必须排在任何计数之前。入口层自己拼字符串最容易
//!    破的就是这条，所以逐命令验证而不是只验报告模块。
//! 3. **文案红线**：任何出口都不得出现结论级禁词（死锁确认、卡死、因果、根因）。
//!
//! ## 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_eight_commands_reach_the_service_and_exit_from_the_report` | §Stage 6.1 八条命令全部可用；退出码取 `report.exit_code` 而非入口硬编码 |
//! | `thread_profiles_share_one_json_document` | 四个剖面是同一次分析，`--json` 逐字节相同 |
//! | `thread_runtime_counters_are_one_table_shared_by_all_four_profiles` | L3：头行 cpu/elapsed 进产品输出，毫秒口径 + 同一张表在四个剖面逐字节相同 |
//! | `stack_observation_is_one_section_shared_by_all_four_profiles` | M1：栈顶分桶/组件指纹/同栈共现/池命名模式四组事实进产品输出，且只有一份 |
//! | `gd_s07_thread_deadlock_reconciles_the_golden` | GD-S07 golden 31/2/4/2 逐数 + 单次快照天花板 |
//! | `gd_s07_lock_projection_keeps_the_edge_caliber` | `edge_count` 含悬挂边、`resolved_edge_count` 对 golden 4 |
//! | `a_single_snapshot_asserts_no_sustained_contention` | JPA-04-007 §9.4：单次快照不进统计、可发布总时长为 N/A |
//! | `a_second_snapshot_is_the_only_way_to_repeat_an_observation` | `--second-file` 接通；两次采样才能给出重复观测间隔 |
//! | `gd_p25_trace_tree_reconciles_the_golden` | GD-P25 golden 180/90/6/0/0 + base64=180 + C4 114/108/6 |
//! | `gd_p25_critical_path_never_turns_overlap_into_an_edge` | C2 242/242/**0**；无 focus 时重叠为 0 但护栏仍是 0 |
//! | `the_link_arm_declares_which_evidence_was_supplied` | 未供的一臂不得读成否定结论（`arms_that_were_supplied`） |
//! | `every_brief_puts_the_three_disclaimers_before_any_number` | §Stage 6.2 免责段前置逐命令 |
//! | `no_exit_point_uses_a_conclusion_level_word` | 文案红线逐出口 |
//! | `a_missing_input_file_is_a_usage_error_not_a_panic` | JPA-06-002 §23.1 退出码 2 + JSON 错误信封 |
//! | `report_commands_write_the_document_and_name_the_format` | `jpa report thread|lock|trace --out` 落盘 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

const DUMP: &str =
    "tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt";
const SECOND_DUMP: &str =
    "tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump-2.txt";
const OTLP: &str = "tests/fixtures/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json";

/// 三条免责段的固定顺序（与 `thread_service::disclaimers()` 同源，三个 service 共用）。
const DISCLAIMERS: [&str; 3] = [
    "单次 Thread Dump 只给瞬时等待环",
    "跨域同窗（线程 / 锁 / Profile / GC / Span）只披露共现次数与依据",
    "本报告的关联与迁移结论分「已观测」与「推断」两桶输出",
];

/// 结论级禁词：这些词一旦出现，就说明某个出口把候选/共现写成了断言。
const FORBIDDEN: [&str; 8] = [
    "确认死锁",
    "已死锁",
    "卡死",
    "导致了",
    "因为",
    "必然是",
    "可以断定",
    "根因是",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

/// 夹具的**仓库根相对路径**（CLI 的 `current_dir` 就是仓库根，直接传相对路径即可，
/// 这样 stdout 里出现的来源路径在 CI 与本机上一致）。
fn fixture(relative: &str) -> String {
    assert!(repo_root().join(relative).exists(), "夹具缺失: {relative}");
    relative.to_string()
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

/// 统一的进程调用。`--data-dir` 指到临时目录：本组命令不写存储，但
/// `ApplicationService::bootstrap` 会建目录，不留临时件就污染开发者 HOME。
fn jpa(args: &[&str]) -> Run {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制可构建")
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir.path())
        .args(args)
        .current_dir(repo_root())
        .output()
        .expect("jpa 可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
    }
}

fn json(args: &[&str]) -> Run {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    jpa(&full)
}

/// 八条命令的人读摘要出口（测试表用）。每一项就是一条完整 argv。
fn brief_cases() -> Vec<(Vec<String>, i32)> {
    let dump = fixture(DUMP);
    let otlp = fixture(OTLP);
    vec![
        (
            vec![
                "thread".into(),
                "lifecycle".into(),
                "--file".into(),
                dump.clone(),
            ],
            17,
        ),
        (
            vec![
                "thread".into(),
                "virtual".into(),
                "--file".into(),
                dump.clone(),
            ],
            17,
        ),
        (
            vec![
                "thread".into(),
                "pool".into(),
                "--file".into(),
                dump.clone(),
            ],
            17,
        ),
        (
            vec![
                "thread".into(),
                "deadlock".into(),
                "--file".into(),
                dump.clone(),
            ],
            17,
        ),
        (
            vec![
                "lock".into(),
                "contention".into(),
                "--file".into(),
                dump.clone(),
            ],
            17,
        ),
        (
            vec!["lock".into(), "graph".into(), "--file".into(), dump.clone()],
            17,
        ),
        (
            vec!["trace".into(), "tree".into(), "--file".into(), otlp.clone()],
            17,
        ),
        (
            vec![
                "trace".into(),
                "critical-path".into(),
                "--file".into(),
                otlp.clone(),
                "--focus".into(),
                "housekeeping".into(),
            ],
            17,
        ),
        (
            vec![
                "trace".into(),
                "link".into(),
                "--file".into(),
                otlp,
                "--thread-dump".into(),
                dump,
            ],
            0,
        ),
    ]
}

// ---------------------------------------------------------------------------
// 八条命令的可用性与退出码来源
// ---------------------------------------------------------------------------

/// 退出码必须来自 `report.exit_code`：入口层若硬编码 0，部分结果就伪装成完整结果
/// （JPA-06-002 §4.3）。这里刻意混用 17（PARTIAL_SUCCESS）与 0（SUCCESS）——
/// `trace link` 带 `--thread-dump` 时线程与锁两臂都真供上了，才是 0。
#[test]
fn the_eight_commands_reach_the_service_and_exit_from_the_report() {
    for (argv, expected) in brief_cases() {
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let name = argv.join(" ");
        let run = jpa(&args);
        assert_eq!(
            run.code, expected,
            "`jpa {name}` 退出码应来自 report.exit_code；stdout:\n{}",
            run.stdout
        );
        assert!(
            run.stdout.starts_with("# JPA "),
            "`jpa {name}` 的人读摘要必须以标题开头: {}",
            &run.stdout[..run.stdout.len().min(120)]
        );
        assert!(
            run.stdout.contains("Partial Result："),
            "`jpa {name}` 必须显式披露 Partial Result"
        );
    }
}

/// 四个 `thread` 剖面是同一次分析的四个切面，不是四次分析。
/// 因此 `--json` 必须逐字节相同；一旦哪天有人给某个剖面单开一条通道，这里就会红。
#[test]
fn thread_profiles_share_one_json_document() {
    let dump = fixture(DUMP);
    let base = json(&["thread", "lifecycle", "--file", &dump]).stdout;
    for profile in ["virtual", "pool", "deadlock"] {
        let other = json(&["thread", profile, "--file", &dump]).stdout;
        assert_eq!(
            base, other,
            "`thread {profile}` 的 JSON 与 lifecycle 不是同一份产物"
        );
    }
    let contention = json(&["lock", "contention", "--file", &dump]).stdout;
    let graph = json(&["lock", "graph", "--file", &dump]).stdout;
    assert_eq!(contention, graph, "lock 的两个剖面必须同源");
}

/// L3：本次现场的决定性证据（`cpu=… elapsed=…`）此前只能从原文手工抠。两个
/// 契约必须同时钉住：一是值单（毫秒而不是微秒），二是这张表只有一份——拆到各
/// 剖面各自渲染就会破上一用例的逐字节相同。
#[test]
fn thread_runtime_counters_are_one_table_shared_by_all_four_profiles() {
    let dump = fixture(DUMP);
    let mut documents: Vec<String> = Vec::new();
    for profile in ["lifecycle", "virtual", "pool", "deadlock"] {
        let run = json(&["thread", profile, "--file", &dump]);
        assert_eq!(run.code, 17, "`thread {profile}` 退出码不得因新字段漂移");
        documents.push(run.stdout.clone());
        let data = run.data();
        let threads = data["lifecycle"]["threads"]
            .as_array()
            .unwrap_or_else(|| panic!("`thread {profile}` 没出计时表"));
        assert!(!threads.is_empty(), "`thread {profile}` 计时表为空");
        // GD-S07 的 `main` 头行写的是 `cpu=207.53ms elapsed=18.20s`。
        let main = threads
            .iter()
            .find(|row| row["name"] == "main")
            .unwrap_or_else(|| panic!("计时表里没有 main: {threads:?}"));
        assert_eq!(main["cpu_time_ms"], 207, "毫秒口径被写成了微秒");
        assert_eq!(main["elapsed_ms"], 18_200, "elapsed 同样不得差三个量级");
        assert_eq!(main["state"], "TIMED_WAITING");
        assert_eq!(main["source"], "OBSERVED", "dump 头行原文就是观测档");
        for pair in threads.windows(2) {
            assert!(
                pair[0]["cpu_time_ms"].as_u64().unwrap_or_default()
                    >= pair[1]["cpu_time_ms"].as_u64().unwrap_or_default(),
                "计时表应按 cpu 降序，否则 Top-N 截的就是错的：{:?}",
                threads.len()
            );
        }
        let total = data["lifecycle"]["threads_with_counters"].as_u64();
        assert_eq!(
            total.map(|value| value as usize),
            Some(threads.len()),
            "披露的总数必须对得上行款"
        );
        assert_eq!(
            data["lifecycle"]["threads_are_top_n"], false,
            "未越上限却报了截断"
        );
        // 人读出口同样要带这张表，否则只有 `--json` 用得上。
        let text = jpa(&["thread", profile, "--file", &dump]).stdout;
        assert!(
            text.contains("## 线程计时"),
            "`thread {profile}` 摘要没有计时段"
        );
    }
    for other in &documents[1..] {
        assert_eq!(&documents[0], other, "计时表让四个剖面不再同源");
    }
}

// ---------------------------------------------------------------------------
// M1 栈观测（内联合成 dump）
// ---------------------------------------------------------------------------

/// 一段可控的 jstack 文本，每个线程只为了钉住一类事实而存在：
///
/// | 线程名 | 钉住什么 |
/// |---|---|
/// | `http-nio2-0.0.0.0-8388-exec-1` | 表命中 `http-nio2-*-exec-`；socket 读帧与事务边界帧同栈 ⇒ `co_occurrence` |
/// | `http-nio2-0.0.0.0-8388-exec-2` | 同池归一组；只命中远程读写帧 |
/// | `lettuce-nioEventLoop-4-1` | 表命中 `lettuce-*`，只剥一段尾序号 |
/// | `HikariPool-1 connection adder` | 表命中 `HikariPool-*`，尾段不是序号时名字原样保留 |
/// | `pool-9-thread-1` | `pool-#-thread-` 的 `#` 只吃一段数字 |
/// | `biz-pool-3-thread-7` | 表外名字 ⇒ 退回通用切分（`pattern` 为 `null`）；只命中事务边界帧 |
/// | `okhttp-dispatch-1` | 默认不命中表 ⇒ 进 `--extra-pool-prefix` 的验证位 |
const SYNTHETIC_DUMP: &str = r#"2026-12-04 11:32:03
Full thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)

"http-nio2-0.0.0.0-8388-exec-1" #21 [9001] prio=5 os_prio=31 cpu=900.00ms elapsed=100.00s tid=0x000000091a2cad40 nid=9001 runnable [0x000000016fab6000]
   java.lang.Thread.State: RUNNABLE
	at java.net.SocketInputStream.socketRead0(java.base@21.0.13.1/Native Method)
	at cn.com.highgo.jdbc.core.QueryProtocol.receive(QueryProtocol.java:120)
	at org.apache.ibatis.executor.statement.PreparedStatementHandler.query(PreparedStatementHandler.java:64)
	at com.zaxxer.hikari.pool.ProxyPreparedStatement.execute(ProxyPreparedStatement.java:44)
	at org.springframework.transaction.interceptor.TransactionInterceptor.invoke(TransactionInterceptor.java:103)
	at com.tongweb.web.util.net.ApplicationHandle.process(ApplicationHandle.java:63)

   Locked ownable synchronizers:
	- None

"http-nio2-0.0.0.0-8388-exec-2" #22 [9002] prio=5 os_prio=31 cpu=800.00ms elapsed=100.00s tid=0x000000091a2cad41 nid=9002 runnable [0x000000016fab6001]
   java.lang.Thread.State: RUNNABLE
	at java.net.SocketInputStream.socketRead0(java.base@21.0.13.1/Native Method)
	at com.zaxxer.hikari.pool.ProxyConnection.execute(ProxyConnection.java:88)

   Locked ownable synchronizers:
	- None

"lettuce-nioEventLoop-4-1" #23 [9003] prio=5 os_prio=31 cpu=700.00ms elapsed=100.00s tid=0x000000091a2cad42 nid=9003 runnable [0x000000016fab6002]
   java.lang.Thread.State: RUNNABLE
	at sun.nio.ch.EPoll.poll(java.base@21.0.13.1/Native Method)
	at io.lettuce.core.resource.DefaultClientResources.lambda$0(DefaultClientResources.java:201)

   Locked ownable synchronizers:
	- None

"HikariPool-1 connection adder" #24 [9004] prio=5 os_prio=31 cpu=600.00ms elapsed=100.00s tid=0x000000091a2cad43 nid=9004 waiting on condition [0x000000016fab6003]
   java.lang.Thread.State: TIMED_WAITING (sleeping)
	at java.lang.Thread.sleep(java.base@21.0.13.1/Native Method)
	at com.zaxxer.hikari.util.ConcurrentBag.awaitAvailableSpace(ConcurrentBag.java:195)

   Locked ownable synchronizers:
	- None

"pool-9-thread-1" #25 [9005] prio=5 os_prio=31 cpu=500.00ms elapsed=100.00s tid=0x000000091a2cad44 nid=9005 waiting on condition [0x000000016fab6004]
   java.lang.Thread.State: WAITING (parking)
	at jdk.internal.misc.Unsafe.park(java.base@21.0.13.1/Native Method)
	at java.util.concurrent.LinkedBlockingQueue.take(java.base@21.0.13.1/LinkedBlockingQueue.java:435)

   Locked ownable synchronizers:
	- None

"biz-pool-3-thread-7" #26 [9006] prio=5 os_prio=31 cpu=400.00ms elapsed=100.00s tid=0x000000091a2cad45 nid=9006 runnable [0x000000016fab6005]
   java.lang.Thread.State: RUNNABLE
	at org.springframework.transaction.interceptor.TransactionAspectSupport.invokeWithinTransaction(TransactionAspectSupport.java:388)
	at com.example.orderservice.OrderService.create(OrderService.java:52)

   Locked ownable synchronizers:
	- None

"okhttp-dispatch-1" #27 [9007] prio=5 os_prio=31 cpu=300.00ms elapsed=100.00s tid=0x000000091a2cad46 nid=9007 runnable [0x000000016fab6006]
   java.lang.Thread.State: RUNNABLE
	at sun.nio.ch.SocketDispatcher.read(java.base@21.0.13.1/Native Method)
	at okhttp3.internal.http1.Http1ExchangeCodec.readResponseHeaders(Http1ExchangeCodec.kt:166)

   Locked ownable synchronizers:
	- None
"#;

/// 把合成 dump 落到一个临时文件，返回路径。`NamedTempFile` 必须由调用方持有
/// 到用例结束，否则文件在子进程读它之前就被删了。
fn synthetic_dump() -> tempfile::NamedTempFile {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new().expect("合成 dump 可落盘");
    file.write_all(SYNTHETIC_DUMP.as_bytes())
        .expect("合成 dump 可写入");
    file.flush().expect("合成 dump 可落定");
    file
}

/// M1：栈观测段必须像 L3 计时表一样「只有一份」。这里同时钉住值单——分桶、
/// 组件计数、共现条数、池模式命中全部对得上人工核对结果，一旦某个出口自己
/// 重算就会红。
#[test]
fn stack_observation_is_one_section_shared_by_all_four_profiles() {
    let file = synthetic_dump();
    let dump = file.path().to_string_lossy().into_owned();
    let mut documents: Vec<String> = Vec::new();
    for profile in ["lifecycle", "virtual", "pool", "deadlock"] {
        let run = json(&["thread", profile, "--file", &dump]);
        assert_eq!(run.code, 17, "`thread {profile}` 退出码不得因新字段漂移");
        documents.push(run.stdout.clone());
        let data = run.data();
        let stacks = data["stacks"]
            .as_object()
            .unwrap_or_else(|| panic!("`thread {profile}` 没有栈观测段"));
        assert_eq!(stacks["scanned_threads"], 7, "线程块计数对不上");
        assert_eq!(stacks["scanned_frames"], 18, "栈帧计数对不上");
        // 栈顶是 park 时必须向下再找一层原因帧，否则队列等待全挤进 PARK。
        assert_eq!(
            stacks["wait_buckets"],
            serde_json::json!([
                ["BLOCKING_QUEUE_TAKE", 1],
                ["OTHER", 1],
                ["SELECTOR", 1],
                ["SOCKET_READ", 3],
                ["THREAD_SLEEP", 1]
            ]),
            "栈顶分桶不对：{:?}",
            stacks["wait_buckets"]
        );
        assert_eq!(
            stacks["components"],
            serde_json::json!([
                ["HighGo", 1],
                ["HikariCP", 3],
                ["Lettuce", 1],
                ["MyBatis", 1],
                ["OkHttp", 1],
                ["TongWeb", 1]
            ]),
            "组件指纹计数不对：{:?}",
            stacks["components"]
        );
        // 四行观测：1 条同栈 + 2 条只命中远程读写 + 1 条只命中事务边界。
        assert_eq!(stacks["co_occurrence_threads"], 1, "共现条数被当成了判定");
        assert_eq!(stacks["observations"].as_array().map(Vec::len), Some(4));
        assert_eq!(stacks["truncated"], false, "未越上限却报了截断");
        let co = stacks["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["co_occurrence"] == true)
            .expect("没有同栈共现行");
        assert_eq!(co["thread"], "http-nio2-0.0.0.0-8388-exec-1");
        assert_eq!(co["wait_bucket"], "SOCKET_READ");
        assert_eq!(co["transactional_frame_idx"], 4, "事务边界帧位置算错");
        assert_eq!(co["remote_io_frame_idx"], 0, "远程读写帧位置算错");
        // 行序按头行累计 cpu 降序，与 L3 同一个口径。
        let order: Vec<&str> = stacks["observations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["thread"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            order,
            [
                "http-nio2-0.0.0.0-8388-exec-1",
                "http-nio2-0.0.0.0-8388-exec-2",
                "biz-pool-3-thread-7",
                "okhttp-dispatch-1"
            ],
            "明细行没有按 cpu 降序"
        );
        // 人读出口同样得带上这一段，否则只有 `--json` 用得上。
        let text = jpa(&["thread", profile, "--file", &dump]).stdout;
        assert!(
            text.contains("## 栈观测"),
            "`thread {profile}` 摘要没有栈观测段"
        );
        for word in FORBIDDEN {
            assert!(
                !text.contains(word) && !run.stdout.contains(word),
                "栈观测里出现了禁词 {word:?}（`thread {profile}`）"
            );
        }
    }
    for other in &documents[1..] {
        assert_eq!(&documents[0], other, "栈观测段让四个剖面不再同源");
    }
}

/// M1 痛点 8：池分组得看得懂。表命中必须回显用的是哪条模式，没命中得区分
/// 「退回通用切分」与「真的认不出」，而 `type_label` 不得把含点号的池名折成碎片。
#[test]
fn pool_naming_patterns_are_disclosed_and_the_knob_extends_them() {
    let file = synthetic_dump();
    let dump = file.path().to_string_lossy().into_owned();
    let run = json(&["thread", "pool", "--file", &dump]);
    let data = run.data();
    let rows = data["pools"]["pools"].as_array().expect("池分组表必须存在");
    let by_key: Vec<(&str, &str, u64)> = rows
        .iter()
        .map(|row| {
            (
                row["key"].as_str().unwrap_or_default(),
                row["pattern"].as_str().unwrap_or("<通用切分>"),
                row["thread_count"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    for (key, pattern, count) in [
        ("http-nio2-0.0.0.0-8388-exec", "http-nio2-*-exec-", 2u64),
        ("lettuce-nioEventLoop-4", "lettuce-*", 1),
        ("HikariPool-1 connection adder", "HikariPool-*", 1),
        ("pool-9-thread", "pool-#-thread-", 1),
        // 表外名字：`biz-pool-3-thread-7` 退回通用切分，`okhttp-dispatch-1`
        // 连通用切分也拆不动（`dispatch` 既不是关键词也不是数字），只能进
        // 按组件二次分桶的 `(ungrouped:OkHttp)`。
        ("biz-pool-3", "<通用切分>", 1),
        ("(ungrouped:OkHttp)", "<通用切分>", 1),
    ] {
        assert!(
            by_key.contains(&(key, pattern, count)),
            "池分组缺行 {key} / {pattern} / {count}：{by_key:?}"
        );
    }
    // 表命中的键就是池标识，不能再套类名归一——现场那个
    // `http-nio2-0.0.0.0-8388-exec` 被折成 `0-8388-exec` 就是这么来的。
    let hit = rows
        .iter()
        .find(|row| row["key"] == "http-nio2-0.0.0.0-8388-exec")
        .expect("没有 http-nio2 组");
    assert_eq!(
        hit["type_label"], hit["key"],
        "表命中的键被归一化切碎了：{hit:?}"
    );
    assert_eq!(
        data["stacks"]["pool_pattern_hits"], 5,
        "四条模式共 5 个线程"
    );
    assert_eq!(
        data["stacks"]["extra_pool_prefixes"]
            .as_array()
            .map(Vec::len),
        Some(0),
        "没开旋钮却回显了补充模式"
    );

    // `*` 通配不是正则：给一条正则形式的模式，它必须按字面量匹配不上而不是报错。
    let regex_like = json(&[
        "thread",
        "pool",
        "--file",
        &dump,
        "--extra-pool-prefix",
        "okhttp-(dispatch|writer).*",
    ]);
    assert_eq!(regex_like.code, 17, "非法风格的模式不得变成错误");
    assert_eq!(
        regex_like.data()["stacks"]["pool_pattern_hits"],
        5,
        "正则写法被当成了通配命中"
    );

    // 真正的旋钮：`okhttp-*` 把那条线程拆成具名组，且原文回显。
    let with_knob = json(&[
        "thread",
        "pool",
        "--file",
        &dump,
        "--extra-pool-prefix",
        "okhttp-*",
    ]);
    assert_eq!(with_knob.code, 17);
    let knobbed = with_knob.data();
    assert_eq!(
        knobbed["stacks"]["pool_pattern_hits"], 6,
        "补充模式命中后计数没跟着走"
    );
    assert_eq!(
        knobbed["stacks"]["extra_pool_prefixes"],
        serde_json::json!(["okhttp-*"])
    );
    let hit = knobbed["pools"]["pools"]
        .as_array()
        .expect("池分组表必须存在")
        .iter()
        .find(|row| row["key"] == "okhttp-dispatch")
        .expect("补充模式没有产出 okhttp-dispatch 组");
    assert_eq!(hit["pattern"], "okhttp-*", "回显的不是用户写的原文");
}

/// `report thread` 的 markdown 出口同样得带着命名模式列与栈观测段。
#[test]
fn the_markdown_report_carries_the_pattern_column_and_stack_section() {
    let file = synthetic_dump();
    let dump = file.path().to_string_lossy().into_owned();
    let dir = tempfile::tempdir().expect("临时输出目录");
    let md = dir.path().join("m1-thread-report.md");
    let run = jpa(&[
        "report",
        "thread",
        "--file",
        &dump,
        "--format",
        "markdown",
        "--out",
        &md.display().to_string(),
    ]);
    assert_eq!(
        run.code, 17,
        "报告落盘仍取 report.exit_code: {}",
        run.stdout
    );
    let body = std::fs::read_to_string(&md).expect("markdown 报告应落盘");
    assert!(body.contains("| 命名模式 |"), "池表少了命名模式列");
    assert!(body.contains("通用切分"), "退回通用切分的行没披露切分方式");
    // 两种切分都没命中的行必须写「未分组」，不能伪装成切分结果。
    assert!(
        body.contains("(ungrouped:OkHttp) | (ungrouped:OkHttp) | 1 | 未分组 |"),
        "认不出组的行被写成了通用切分"
    );
    assert!(body.contains("## 栈观测"), "markdown 少了栈观测段");
    assert!(
        body.contains("### 模式命中的线程"),
        "markdown 少了模式命中明细表"
    );
    for word in FORBIDDEN {
        assert!(!body.contains(word), "markdown 里出现禁词 {word:?}");
    }
}

// ---------------------------------------------------------------------------
// GD-S07 逐数对账
// ---------------------------------------------------------------------------

#[test]
fn gd_s07_thread_deadlock_reconciles_the_golden() {
    let dump = fixture(DUMP);
    let run = json(&["thread", "deadlock", "--file", &dump]);
    assert_eq!(run.code, 17, "GD-S07 只有一份快照，必须判部分成功");
    let data = run.data();
    // tests/golden/thread/GD-S07-deadlock-wait-graph.yaml `counts`
    assert_eq!(
        data["source"]["distinct_threads"], 31,
        "golden thread_count"
    );
    assert_eq!(data["source"]["thread_blocks"], 31);
    assert_eq!(
        data["deadlock"]["cycle_count"], 2,
        "golden deadlock_candidate_cycles"
    );
    assert_eq!(
        data["deadlock"]["cycle_thread_count"], 4,
        "golden deadlock_cycle_threads"
    );
    assert_eq!(
        data["deadlock"]["jvm_self_report_sections"], 2,
        "golden deadlock_sections（外部对照通道）"
    );
    // 语义约束 `single_dump_semantics`：只出候选，等级天花板就是 CANDIDATE。
    assert_eq!(data["deadlock"]["grade"], "CANDIDATE");
    assert_eq!(data["deadlock"]["single_snapshot_ceiling"], "CANDIDATE");
    assert_eq!(
        data["deadlock"]["negative_is_assertable"], false,
        "单次快照不能断言「没有死锁」"
    );
    assert_eq!(
        data["deadlock"]["agrees_with_jvm_self_report"], true,
        "cross_check 同集"
    );
    assert_eq!(data["source"]["normalization_grade_ceiling"], "CANDIDATE");
    // 2 个环各 2 条实边；另外 4 条等待无声明持有者 ⇒ 悬挂。
    assert_eq!(data["deadlock"]["dangling_edge_count"], 4);
    assert_eq!(
        data["deadlock"]["excluded_edge_count"], 4,
        "悬挂边不得参与环检测"
    );
    assert_eq!(data["deadlock"]["budget_valid"], true);
    assert_eq!(data["deadlock"]["truncated"], false);
    // golden 侧的计数口径：monitor_wait 2 + aqs_wait 3 有名有姓，共 8 条等待事件
    // （剩下的是无声明持有者的行）；持有侧 11 条。
    assert_eq!(data["source"]["wait_event_count"], 8);
    assert_eq!(data["source"]["hold_event_count"], 11);
    assert_eq!(data["source"]["normalized_events"], 19);
    assert_eq!(data["source"]["unsupported_line_count"], 0);
    let cycles = data["deadlock"]["cycles"]
        .as_array()
        .expect("cycles 是数组");
    assert_eq!(cycles.len(), 2);
    let kinds: Vec<&str> = cycles
        .iter()
        .map(|c| c["deadlock_type"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"MonitorDeadlock") && kinds.contains(&"OwnableSynchronizerDeadlock"),
        "monitor 与 AQS 两侧必须各自成环: {kinds:?}"
    );
    for cycle in cycles {
        assert_eq!(cycle["node_count"], 4, "golden：每环涉及 4 个线程");
        assert_eq!(cycle["hop_count"], 4);
        assert_eq!(cycle["self_report"], "Consistent");
    }
}

#[test]
fn gd_s07_lock_projection_keeps_the_edge_caliber() {
    let dump = fixture(DUMP);
    let run = json(&["lock", "graph", "--file", &dump]);
    let data = run.data();
    // `WaitForGraph.edges` 含悬挂边，golden 的 `wait_for_edge_count: 4` 是**持有者已知**
    // 的那一半。产品侧两个口径都给出，渲染层不做减法。
    assert_eq!(data["graph"]["edge_count"], 8);
    assert_eq!(data["graph"]["dangling_edge_count"], 4);
    assert_eq!(
        data["graph"]["resolved_edge_count"], 4,
        "golden wait_for_edge_count"
    );
    assert_eq!(data["graph"]["covers_every_edge"], true);
    assert_eq!(data["graph"]["graph_completeness"], "PARTIAL");
    assert_eq!(data["graph"]["grade_ceiling"], "CANDIDATE");
    assert_eq!(data["graph"]["holder_conflict_count"], 0);
    assert_eq!(data["graph"]["unresolvable_thread_count"], 0);
    assert_eq!(
        data["graph"]["contended_without_owner"], 4,
        "悬挂边对应的锁进「待补证据」桶"
    );
    assert_eq!(
        data["event_count"], 19,
        "GD-S07 归一事件总数（wait 8 + hold 11）"
    );
    assert_eq!(data["contention"]["records"], 8);
    assert_eq!(
        data["contention"]["distinct_relations_in_stats"], 0,
        "单快照没有任何记录能进统计"
    );
}

#[test]
fn a_single_snapshot_asserts_no_sustained_contention() {
    let dump = fixture(DUMP);
    let data = json(&["lock", "contention", "--file", &dump]).data();
    // JPA-04-007 §9.4：单次快照一条都进不了统计。
    assert_eq!(data["contention"]["snapshot_only"], true);
    assert_eq!(data["contention"]["aggregatable"], 0);
    assert_eq!(data["contention"]["sustained_is_assertable"], false);
    assert_eq!(
        data["contention"]["publishable_total_ns"],
        Value::Null,
        "不可发布总时长必须是 N/A 而不是 0"
    );
    assert_eq!(data["contention"]["publishable_caliber"], Value::Null);
    assert_eq!(
        data["contention"]["totals_by_caliber"]
            .as_array()
            .expect("数组")
            .len(),
        0
    );
    // 热点榜仍出：它统计的是「观测到的竞争条数」，不是时长。
    let hotspots = data["contention"]["hotspots"].as_array().expect("数组");
    assert!(!hotspots.is_empty(), "GD-S07 有等待侧事件，热点榜不该空跑");
    for row in hotspots {
        assert!(
            row["lower_bound_ns"].is_null(),
            "单次快照给不出任何时长下界"
        );
    }
}

/// 只有第二次采样才能把「同一个 (线程, 锁) 仍在等」变成可对齐的重复观测。
/// 这一条同时钉住 `--second-file` 旋钮真的接到了服务层。
#[test]
fn a_second_snapshot_is_the_only_way_to_repeat_an_observation() {
    let dump = fixture(DUMP);
    let second = fixture(SECOND_DUMP);
    let single = json(&["lock", "contention", "--file", &dump]).data();
    let pair = json(&[
        "lock",
        "contention",
        "--file",
        &dump,
        "--second-file",
        &second,
    ])
    .data();
    assert_eq!(single["snapshot_count"], 1);
    assert_eq!(pair["snapshot_count"], 2, "--second-file 必须接到服务层");
    assert_eq!(single["contention"]["aggregatable"], 0, "单快照进不了统计");
    // thread-dump.txt 的 `2026-12-01 10:45:13` 与 thread-dump-2.txt 的 `10:45:26`
    // 相差 13 s。这是 dump 自带的**真实时间行**，不是序号差：
    // `timeline_naive_ns` 只在同一机器、同一钟域的两行之间做差，尺度定为
    // `SourceRelative`，因此这个间隔可给而不冒充绝对时刻。
    assert_eq!(pair["contention"]["snapshot_only"], false);
    assert_eq!(pair["event_count"], 38, "两份快照的事件相加");
    assert_eq!(pair["contention"]["records"], 16);
    assert_eq!(pair["contention"]["aggregatable"], 16);
    assert_eq!(pair["contention"]["uncalibrated"], 0);
    assert_eq!(
        pair["contention"]["distinct_relations_in_stats"], 8,
        "16 条事件背后只有 8 个不同等待关系"
    );
    let totals = pair["contention"]["totals_by_caliber"]
        .as_array()
        .expect("数组");
    assert_eq!(totals.len(), 1, "单一口径才能对外发布");
    assert_eq!(totals[0]["caliber"], "SnapshotIntervalInferred");
    assert_eq!(
        totals[0]["all_are_lower_bounds"], true,
        "§9.1 第三行整体为下界"
    );
    assert_eq!(
        pair["contention"]["publishable_total_ns"], 208_000_000_000i64,
        "16 × 13 s：逐条下界之和（已披露不等于去重总时长）"
    );
    assert_eq!(
        pair["contention"]["sustained_is_assertable"], false,
        "2 份快照只给 2 次观测，不够断言持续竞争"
    );
    let notes = pair["notes"].as_array().expect("数组");
    assert!(
        notes.iter().any(|note| note
            .as_str()
            .unwrap_or_default()
            .contains("逐条记录的下界之和")),
        "重复计数必须进 notes: {notes:?}"
    );
}

// ---------------------------------------------------------------------------
// GD-P25 逐数对账
// ---------------------------------------------------------------------------

#[test]
fn gd_p25_trace_tree_reconciles_the_golden() {
    let otlp = fixture(OTLP);
    let data = json(&["trace", "tree", "--file", &otlp]).data();
    // tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml
    assert_eq!(data["source"]["spans_emitted"], 180, "golden span_count");
    assert_eq!(data["source"]["domain_spans"], 180);
    assert_eq!(data["tree"]["span_total"], 180);
    assert_eq!(
        data["tree"]["root_count"], 90,
        "golden span_count − non_root_span_count"
    );
    assert_eq!(
        data["tree"]["dangling_parent_count"], 6,
        "golden orphan_parent_span_count"
    );
    // C5：悬空父不补、不当根、不合成虚拟根。
    assert_eq!(data["tree"]["filled_parent_count"], 0, "C5 filled_parents");
    assert_eq!(
        data["tree"]["synthesized_root_count"], 0,
        "C5 synthesized_roots"
    );
    assert_eq!(data["tree"]["completeness"], "Partial");
    assert_eq!(
        data["tree"]["orphans_are_itemised"], true,
        "缺口必须逐对列出"
    );
    assert_eq!(data["tree"]["fabrication_is_absent"], true);
    assert_eq!(data["tree"]["completeness_is_honest"], true);
    assert_eq!(
        data["tree"]["orphan_pairs"].as_array().expect("数组").len(),
        6
    );
    // proto3 JSON 的标识是 base64；hex / bytes 两臂必须为 0（不是缺项）。
    let styles = data["source"]["id_style_counts"].as_array().expect("数组");
    let by_name: Vec<(&str, i64)> = styles
        .iter()
        .map(|row| {
            (
                row[0].as_str().unwrap(),
                row[1].as_i64().expect("计数是整数"),
            )
        })
        .collect();
    assert_eq!(by_name, vec![("base64", 180)], "golden id_style");
    assert_eq!(
        data["source"]["spans_without_thread_name"], 6,
        "golden span_without_thread_name_count"
    );
    // C4：异步链 114 / 可上溯 108 / 父确实缺失 6。
    assert_eq!(
        data["async_context"]["async_span_count"], 114,
        "C4 async_spans"
    );
    assert_eq!(
        data["async_context"]["traceable_to_root"], 108,
        "C4 traceable_to_root"
    );
    assert_eq!(data["async_context"]["broken_chain"], 6, "C4 broken_chain");
    // C3：跨请求误归属 0。
    assert_eq!(
        data["async_context"]["misattributed"]
            .as_array()
            .expect("数组")
            .len(),
        0,
        "C3 cross_request_misattribution"
    );
    // 池复用是事实：12 个 worker 承载了多条 trace；上限护栏把归属压住。
    assert_eq!(data["async_context"]["reuse_worker_count"], 12);
    assert_eq!(
        data["logical_call"]["overlap_derived_relations"], 0,
        "重叠永不变成调用"
    );
    // 无 focus 时根本未枚举重叠（overlap_pairs == 0），所以「从未变成调用」这一
    // 非空断言不成立——它只能在枚举了重叠的那一路验证（见下一个用例）。
    assert_eq!(data["logical_call"]["overlap_pairs"], 0);
}

#[test]
fn gd_p25_critical_path_never_turns_overlap_into_an_edge() {
    let otlp = fixture(OTLP);
    let with_focus = json(&[
        "trace",
        "critical-path",
        "--file",
        &otlp,
        "--focus",
        "housekeeping",
    ])
    .data();
    let path = &with_focus["critical_path"];
    // C2 需要 focus：`CriticalPathInput.focus` 为 None 时根本不枚举重叠。
    assert_eq!(path["overlap_pairs"], 242, "C2 overlap_pairs");
    assert_eq!(path["cross_trace_overlap"], 242, "C2 cross_trace_overlap");
    assert_eq!(
        path["edges_from_overlap"], 0,
        "C2 edges_from_overlap：非 0 即缺陷"
    );
    assert_eq!(path["overlap_never_became_an_edge"], true);
    // 逻辑调用侧同理：枚举了 242 对重叠之后，「重叠从未变成调用」才是非空断言。
    assert_eq!(with_focus["logical_call"]["overlap_pairs"], 242);
    assert_eq!(
        with_focus["logical_call"]["overlap_never_became_a_call"], true,
        "重叠只进「共现」而不进关系表"
    );
    assert_eq!(path["budget_is_valid"], true);
    assert_eq!(path["is_truncated"], false);
    assert_eq!(path["branching_traces"], 6, "有并行分支的 trace 数");
    assert_eq!(
        with_focus["exit_code"], "PARTIAL_SUCCESS",
        "没有 --thread-dump 时关联臂未供，本段就是部分结果"
    );

    // 不给 focus 时重叠为 0——这是「未枚举」而不是「没有重叠」。
    // 断言护栏在两种取值下都必须成立，否则「0」会被读成否定结论。
    let without_focus = json(&["trace", "critical-path", "--file", &otlp]).data();
    assert_eq!(without_focus["critical_path"]["overlap_pairs"], 0);
    assert_eq!(
        without_focus["critical_path"]["edges_from_overlap"], 0,
        "无论是否枚举重叠，都不许变成边"
    );
    assert_eq!(
        without_focus["partial"], true,
        "焦点未给 ⇒ 本段是自认的部分结果"
    );
}

#[test]
fn the_link_arm_declares_which_evidence_was_supplied() {
    let otlp = fixture(OTLP);
    let dump = fixture(DUMP);
    let alone = json(&["trace", "link", "--file", &otlp]).data();
    let arms = alone["jvm_link"]["arms_that_were_supplied"]
        .as_array()
        .expect("数组");
    assert_eq!(arms.len(), 1, "只喂 OTLP 时只有一臂：{arms:?}");
    assert_eq!(arms[0], "otlp-spans");
    assert_eq!(
        alone["partial"], true,
        "缺关联臂必须判部分结果，不能给「没关联到」的假结论"
    );
    // 五维逐维出数：Profile / GC 两维本轮无读取器，0 是「未供」而不是「不存在」。
    let buckets = alone["jvm_link"]["buckets"].as_array().expect("数组");
    assert_eq!(buckets.len(), 5, "every_dimension_is_reported");
    let names: Vec<&str> = buckets.iter().map(|b| b[0].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Thread", "Method", "Profile", "Gc", "Lock"]);
    for guard in ["asserted_absent", "causal_claims"] {
        assert_eq!(alone["jvm_link"][guard], 0, "{guard} 非 0 即越线");
    }
    assert_eq!(alone["jvm_link"]["absence_is_not_nonexistence"], true);
    assert_eq!(alone["jvm_link"]["no_causal_claim"], true);
    assert_eq!(alone["jvm_link"]["unlinked_is_retained"], true);

    let with_dump = json(&["trace", "link", "--file", &otlp, "--thread-dump", &dump]).data();
    let supplied = with_dump["jvm_link"]["arms_that_were_supplied"]
        .as_array()
        .expect("数组");
    assert_eq!(
        supplied.len(),
        3,
        "补上线程文本后线程与锁两臂进入: {supplied:?}"
    );
    assert_eq!(with_dump["jvm_link"]["rows"], 349);
    // Thread 维度 150 条已观测（golden span_thread_observed），缺口 6 条保持 unlinked。
    let thread = &with_dump["jvm_link"]["buckets"][0];
    assert_eq!(thread[1], 150, "golden span_thread_observed（已观测）");
    assert_eq!(thread[3], 6, "缺口保持 unlinked，不补齐");
    assert_eq!(with_dump["exit_code"], "SUCCESS");
}

// ---------------------------------------------------------------------------
// 免责段前置与文案红线
// ---------------------------------------------------------------------------

#[test]
fn every_brief_puts_the_three_disclaimers_before_any_number() {
    for (argv, _) in brief_cases() {
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let name = args.join(" ");
        let text = jpa(&args).stdout;
        let mut previous = 0usize;
        for line in DISCLAIMERS {
            let at = text
                .find(line)
                .unwrap_or_else(|| panic!("`jpa {name}` 缺免责段: {line}"));
            assert!(at > previous, "`jpa {name}` 三条免责段顺序被改动");
            previous = at;
        }
        // 任何一条数字行都不得出现在免责段之前。
        for marker in ["- 来源：", "候选环 ", "边 ", "Span ", "记录 "] {
            if let Some(at) = text.find(marker) {
                assert!(
                    at > previous,
                    "`jpa {name}` 的「{marker}」排在了免责段之前:\n{text}"
                );
            }
        }
    }
}

/// 禁词扫描同时覆盖 CLI 摘要、`--json` 全量与 `jpa report *` 的 Markdown。
/// 「因为」这类词一旦出现就意味着某个字段把共现写成了因果。
#[test]
fn no_exit_point_uses_a_conclusion_level_word() {
    let mut corpus = String::new();
    for (argv, _) in brief_cases() {
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        corpus.push_str(&jpa(&args).stdout);
        corpus.push_str(&json(&args).stdout);
    }
    let dump = fixture(DUMP);
    let otlp = fixture(OTLP);
    for (group, path) in [
        (vec!["thread"], &dump),
        (vec!["lock"], &dump),
        (vec!["trace"], &otlp),
    ] {
        corpus.push_str(
            &jpa(&[
                "report",
                group[0],
                "--file",
                path.as_str(),
                "--format",
                "md",
            ])
            .stdout,
        );
        corpus.push_str(
            &jpa(&[
                "report",
                group[0],
                "--file",
                path.as_str(),
                "--format",
                "json",
            ])
            .stdout,
        );
    }
    for word in FORBIDDEN {
        assert!(
            !corpus.contains(word),
            "出口出现结论级禁词 {word}（出现 {} 次）",
            corpus.matches(word).count()
        );
    }
}

// ---------------------------------------------------------------------------
// 错误路径与落盘
// ---------------------------------------------------------------------------

#[test]
fn a_missing_input_file_is_a_usage_error_not_a_panic() {
    for group in [
        vec!["thread", "deadlock"],
        vec!["lock", "contention"],
        vec!["trace", "tree"],
    ] {
        let run = json(&[
            group[0],
            group[1],
            "--file",
            "tests/fixtures/does-not-exist",
        ]);
        assert_eq!(run.code, 2, "`jpa {}` 缺输入应退 2", group.join(" "));
        let envelope = run.envelope();
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], 2);
        assert_eq!(envelope["error"]["code_label"], "USAGE_ERROR");
        assert_eq!(envelope["error"]["kind"], "INVALID_INPUT");
        assert!(
            envelope["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("does-not-exist"),
            "错误必须点名是哪个路径: {envelope}"
        );
    }
}

#[test]
fn report_commands_write_the_document_and_name_the_format() {
    let dir = tempfile::tempdir().expect("临时输出目录");
    let dump = fixture(DUMP);
    let otlp = fixture(OTLP);
    let targets = [
        // thread 信封升到 v2：`stacks`（M1）与 `cross_dump`（M3）两个可选段；
        // lock 也升到 v2：热点榜行的 `wait_forms` / `acquisition_blocking_is_observed`；
        // trace 本轮没动字段集合，仍是 v1。
        ("thread", dump.clone(), "jpa-thread-report", 2),
        ("lock", dump, "jpa-lock-report", 2),
        ("trace", otlp, "jpa-trace-report", 1),
    ];
    for (name, path, kind, schema_version) in targets {
        let md = dir.path().join(format!("{name}.md"));
        let run = jpa(&[
            "report",
            name,
            "--file",
            &path,
            "--format",
            "md",
            "--out",
            &md.display().to_string(),
        ]);
        assert_eq!(
            run.code, 17,
            "`jpa report {name}` 的退出码取 report.exit_code"
        );
        assert!(
            run.stdout.contains(&format!("报告已写入 {}", md.display())),
            "落盘后 stdout 只报落盘事实: {}",
            run.stdout
        );
        let written = std::fs::read_to_string(&md).expect("Markdown 落盘可读");
        assert!(written.starts_with("# JPA "), "{name}.md 缺标题");
        assert!(
            written.find("## 免责声明").expect("免责段")
                < written.find("- 来源：").expect("来源行"),
            "{name}.md 的免责段必须排在来源与计数之前"
        );
        let js = dir.path().join(format!("{name}.json"));
        jpa(&[
            "report",
            name,
            "--file",
            &path,
            "--format",
            "json",
            "--out",
            &js.display().to_string(),
        ]);
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&js).expect("JSON 落盘可读"))
                .expect("`--format json` 出的是单一 JSON 文档");
        assert_eq!(value["kind"], kind);
        assert_eq!(value["schema_version"], schema_version);
        assert_eq!(value["conclusion"]["code"], 17);
        assert_eq!(value["conclusion"]["label"], "PARTIAL_SUCCESS");
        assert!(
            value["generated_at_unix_ms"].is_i64(),
            "CLI 落盘时注入生成时刻（与库层单测的不注入相对）"
        );
        assert!(
            value["disclaimers"].is_array(),
            "信封必须扁平展开整份报告字段"
        );
    }
}
