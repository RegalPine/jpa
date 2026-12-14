//! `jpa report timeline` 的端到端验收（**M3**，计划「测试计划」新建件第 6 行的入口侧）。
//!
//! # 为什么库层绿了还要在二进制上再跑
//!
//! `timeline_service` 的 7 个单测跑的是「给它几份手写 JSON，它排出什么」；本文件跑的
//! 是**现场那条真实链路**：`report memory --format json --out` 落一份产物 → 改数造第二
//! 份 → `report timeline` 读回来。中间任何一环断掉都不会让库测试变红：
//! `MemoryDoc` 投影面读不到新字段、`--format` 没接到、退出码被入口硬编码 0、
//! `ordering_basis` 在 CLI 侧退化成常数——全是这一层才会暴露的。
//!
//! # 为什么不重跑分析
//!
//! 计划 M3 的成本纪律写死「读多份**已分析 JSON**，不重跑分析」。所以本文件的输入
//! 一律是先落盘的 JSON；把原始 `.hprof` 递进去必须是**明确的失败回执**而不是静默
//! 空表（见 `a_raw_hprof_is_data_incomplete…`），否则用户会以为「时间轴上没变化」。
//!
//! # 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `two_analyzed_reports_join_on_the_header_timestamp` | L1 透出的 `header_timestamp_ms` 真能排轴 + 走势方向与造数一致 |
//! | `a_missing_reading_falls_the_axis_back_to_file_names` | 缺采集时刻 ⇒ 整表退 `FILE_NAME`，不假装有时间 |
//! | `a_raw_hprof_is_data_incomplete_not_an_empty_timeline` | rc=12 且回执点名文件与本命令的输入口径 |
//! | `one_broken_input_is_named_and_the_run_is_partial` | rc=17，坏输入不吞好输入的读数 |
//! | `no_input_at_all_is_a_usage_error` | rc=2，不是空报告 |
//! | `the_markdown_names_the_axis_and_says_no_conclusion` | 免责声明在数字前 + FORBIDDEN 8 禁词逐条不出现 |
//! | `a_lock_product_is_its_own_block_and_the_axis_loses_the_clock` | `jpa-lock-report` 进轴且只带计数，混入后整表退 `FILE_NAME` |
//! | `the_subcommand_publishes_its_knobs` | `--memory/--thread/--lock/--format/--out` 全在 help 上 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{json, Value};

/// Stage 0.1 双臂合成件之一（identifier_size=8），169 节点 / 48 不可达（引用强度接线后）。
const HPROF_ID8: &str = "hprof/synthetic/synthetic-h0-id8.hprof";
/// 真 thread dump 夹具：`report lock` 的输入（一份文件内可含多份快照）。
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";

/// `report memory` 吃这份合成件的既有出口码（**D-397**：支配树 `Degraded` ⇒ 17）。
/// 本文件不判定它，只允许它落在 `{0, 17}` 内——落盘 JSON 才是被测对象。
const MEMORY_CODES: [i32; 2] = [0, 17];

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

struct Run {
    code: i32,
    stdout: String,
    #[allow(dead_code)]
    stderr: String,
}

impl Run {
    /// 时间轴文档是**顶层展开**的（`#[serde(flatten)]`），不走 `{ok,data}` 信封。
    fn document(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout 必须是单一 JSON 文档: {error}\n{}", self.stdout))
    }
}

fn jpa(dir: &Path, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_jpa"))
        .args(["--data-dir"])
        .arg(dir)
        .args(args)
        .output()
        .expect("jpa 二进制可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// 真跑一次 `report memory --format json --out`，把落盘 JSON 读回来。
///
/// 不用 `memory analyze --json`：那一份是 `{ok,data}` 信封，而 `report memory` 落盘的
/// 才是**用户手上会留着的那份产物**，M3 的输入口径以它为准。
fn analyzed_memory(dir: &Path, name: &str) -> Value {
    let path = dir.join(name);
    let run = jpa(
        dir,
        &[
            "report",
            "memory",
            "--file",
            &fixture(HPROF_ID8).display().to_string(),
            "--top",
            "20",
            "--format",
            "json",
            "--out",
            &path.display().to_string(),
        ],
    );
    assert!(
        MEMORY_CODES.contains(&run.code),
        "report memory 在合成件上应退 {:?}，实际 {}：\n{}",
        MEMORY_CODES,
        run.code,
        run.stderr
    );
    let text = std::fs::read_to_string(&path).expect("报告必须落到 --out 指定处");
    serde_json::from_str(&text).expect("落盘的必须是 JSON")
}

/// 用已分析 JSON 造「晚 60 秒、首档实例数×3、不可达减半」的第二份产物。
///
/// 只在 JSON 上改数，**不碰解析链**：本文件测的是聚合层，重新解析一份 hprof 会把
/// 用例变成 `memory_gc.rs` 的重复覆盖，而且改不动「同一类名在两档里数值不同」这件事。
fn write_later_copy(dir: &Path, name: &str, source: &Value) -> PathBuf {
    let mut later = source.clone();
    let stamp = later["header_timestamp_ms"]
        .as_u64()
        .expect("L1 已透出该字段");
    later["header_timestamp_ms"] = json!(stamp + 60_000);
    later["file"] = json!(format!("{}.2", source["file"].as_str().unwrap_or_default()));
    let count = later["top_classes"][0]["instance_count"]
        .as_u64()
        .expect("有类档");
    later["top_classes"][0]["instance_count"] = json!(count * 3);
    let unreachable = later["dominator"]["unreachable_nodes"]
        .as_u64()
        .expect("有可达性账本");
    later["dominator"]["unreachable_nodes"] = json!(unreachable / 2);
    let path = dir.join(name);
    std::fs::write(
        &path,
        serde_json::to_string(&later).expect("序列化不落盘失败"),
    )
    .expect("第二份产物可写");
    path
}

fn timeline(dir: &Path, memory: &[&str], thread: &[&str], lock: &[&str], format: &str) -> Run {
    let mut args: Vec<&str> = vec!["report", "timeline", "--format", format];
    if !memory.is_empty() {
        args.push("--memory");
        args.extend(memory);
    }
    if !thread.is_empty() {
        args.push("--thread");
        args.extend(thread);
    }
    if !lock.is_empty() {
        args.push("--lock");
        args.extend(lock);
    }
    jpa(dir, &args)
}

/// 上游命令：真跑一次 `report lock --format <fmt> --out`，返回落盘产物路径。
///
/// 锁报告在单次快照夹具上的出口码不固定（竞争段的「只有单次快照」判定会影响它），
/// 本文件不重判它，只要求它把文件落下来。
fn lock_product(dir: &Path, name: &str, format: &str) -> PathBuf {
    let path = dir.join(name);
    let run = jpa(
        dir,
        &[
            "report",
            "lock",
            "--file",
            &arg(&fixture(THREAD_DUMP)),
            "--format",
            format,
            "--out",
            &arg(&path),
        ],
    );
    assert!(
        matches!(run.code, 0 | 17),
        "report lock 在该夹具上应退 0/17，实得 {}：\n{}",
        run.code,
        run.stderr
    );
    assert!(
        path.exists(),
        "锁报告必须落到 --out 指定处：{:?}",
        run.stderr
    );
    path
}

fn arg(path: &Path) -> String {
    path.display().to_string()
}

#[test]
fn two_analyzed_reports_join_on_the_header_timestamp() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let first = analyzed_memory(dir.path(), "first.json");
    assert!(
        first["header_timestamp_ms"].as_u64().is_some(),
        "L1 的透出必须先成立，M3 的排轴才有依据：\n{first}"
    );
    let second = write_later_copy(dir.path(), "second.json", &first);

    let run = timeline(
        dir.path(),
        &[&arg(&dir.path().join("first.json")), &arg(&second)],
        &[],
        &[],
        "json",
    );
    assert_eq!(run.code, 0, "两份都读通时应退成功：\n{}", run.stdout);
    let doc = run.document();
    assert_eq!(doc["kind"], "jpa-timeline-report");
    assert_eq!(doc["schema_version"], 2);
    assert_eq!(
        doc["ordering_basis"], "HEADER_TIMESTAMP",
        "两份都带采集时刻，不该退回文件名轴"
    );
    assert_eq!(doc["points"].as_array().map(Vec::len), Some(2));
    assert_eq!(doc["inputs"].as_array().map(Vec::len), Some(2));
    for input in doc["inputs"].as_array().expect("inputs 是数组") {
        assert_eq!(
            input["ok"],
            Value::Bool(true),
            "回执不该有失败项：\n{input}"
        );
    }
    // 排轴方向：入参把较晚的一份放在后面，但读数序必须按采集时刻（这里两者一致）。
    let points = doc["points"].as_array().expect("points 是数组");
    let stamps: Vec<u64> = points
        .iter()
        .map(|point| point["captured_at_ms"].as_u64().expect("内存点必带时刻"))
        .collect();
    assert!(
        stamps.windows(2).all(|pair| pair[0] <= pair[1]),
        "轴必须单调：{stamps:?}"
    );

    // 造数的那一档必须被认成单调上升，且 Δ 带方向。
    let joined = first["top_classes"][0]["class_name"]
        .as_str()
        .expect("首档有类名")
        .replace('.', "/");
    let row = doc["class_trends"]
        .as_array()
        .expect("class_trends 是数组")
        .iter()
        .find(|item| item["key"].as_str().is_some_and(|key| key == joined))
        .unwrap_or_else(|| panic!("造数的 {joined} 没进走势表：\n{}", doc["class_trends"]));
    assert_eq!(row["trend"], "MONOTONIC_INCREASING");
    assert_eq!(
        row["delta_signed"].as_i64(),
        Some(count_delta(&joined, &first)),
        "Δ 必须是末点 − 首点"
    );
    assert_eq!(
        row["truncated_input"],
        Value::Bool(false),
        "两份都有读数，不该报空档"
    );

    // 不可达减半 → 单调下降；这一条是现场 86%→87%→40%→45% 那类观测的产品化落点。
    let reachability = &doc["reachability"];
    assert_eq!(reachability["unreachable_trend"], "MONOTONIC_DECREASING");
    assert_eq!(reachability["points"].as_array().map(Vec::len), Some(2));
}

/// 造的那一档在两处的实例数差（×3）。
fn count_delta(class_name: &str, source: &Value) -> i64 {
    let row = source["top_classes"]
        .as_array()
        .expect("有类档")
        .iter()
        .find(|item| {
            item["class_name"]
                .as_str()
                .is_some_and(|name| name.replace('.', "/") == class_name)
        })
        .expect("造数的就是这一档");
    let base = row["instance_count"].as_i64().expect("实例数是整数");
    base * 2
}

#[test]
fn a_missing_reading_falls_the_axis_back_to_file_names() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let original = analyzed_memory(dir.path(), "first.json");
    let second = write_later_copy(dir.path(), "second.json", &original);
    // 把其中一份的采集时刻抹掉（旧版报告的形状：L1 之前落盘的 JSON 没这个字段）。
    let mut stale = original.clone();
    stale["header_timestamp_ms"] = Value::Null;
    let stale_path = dir.path().join("first-no-stamp.json");
    std::fs::write(
        &stale_path,
        serde_json::to_string(&stale).expect("序列化不落盘失败"),
    )
    .expect("输入可写");

    let run = timeline(
        dir.path(),
        &[&arg(&stale_path), &arg(&second)],
        &[],
        &[],
        "json",
    );
    let doc = run.document();
    assert_eq!(
        doc["ordering_basis"], "FILE_NAME",
        "有一份缺采集时刻就不能声称按采集时刻排轴：\n{doc}"
    );
    assert_eq!(doc["points"].as_array().map(Vec::len), Some(2));
    let notes = doc["notes"].as_array().expect("notes 是数组");
    assert!(
        notes.iter().any(|note| {
            let text = note.as_str().unwrap_or_default();
            text.contains("排轴依据 = FILE_NAME") && text.contains("不是时序证据")
        }),
        "退回文件名的依据必须同时说出「这不是时序证据」：\n{notes:?}"
    );
}

#[test]
fn a_raw_hprof_is_data_incomplete_not_an_empty_timeline() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let dump = fixture(HPROF_ID8);
    let run = timeline(dir.path(), &[&arg(&dump)], &[], &[], "json");
    assert_eq!(
        run.code, 12,
        "一份都读不出来时是 DATA_INCOMPLETE，不是成功出空表：\n{}",
        run.stdout
    );
    let doc = run.document();
    assert_eq!(doc["conclusion"]["code"], 12, "进程码与文档里的结论码同源");
    assert!(doc["points"].as_array().is_some_and(Vec::is_empty));
    let receipt = &doc["inputs"][0];
    assert_eq!(receipt["ok"], Value::Bool(false));
    let detail = receipt["detail"].as_str().expect("回执带说明");
    assert!(
        detail.contains("已分析 JSON"),
        "必须告诉用户本命令吃什么，而不是只说读不到：{detail}"
    );
    // 点名到具体输入，用户才知道是哪一份递错了。
    assert!(
        detail.contains("synthetic-h0-id8")
            || receipt["path"]
                .as_str()
                .is_some_and(|p| p.contains("synthetic-h0-id8")),
        "回执要点名递错的那一份：\n{receipt}"
    );
}

#[test]
fn one_broken_input_is_named_and_the_run_is_partial() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let first = analyzed_memory(dir.path(), "first.json");
    let good = write_later_copy(dir.path(), "good.json", &first);
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "{\"kind\":\"jpa-gc-report\"}").expect("坏输入可写");

    let run = timeline(dir.path(), &[&arg(&good), &arg(&broken)], &[], &[], "json");
    assert_eq!(run.code, 17, "有输入没读通 ⇒ 部分成功：\n{}", run.stdout);
    let doc = run.document();
    assert_eq!(doc["conclusion"]["code"], 17);
    assert_eq!(
        doc["inputs"].as_array().map(Vec::len),
        Some(2),
        "坏输入也要在回执里占一行"
    );
    let failure = doc["inputs"]
        .as_array()
        .expect("inputs 是数组")
        .iter()
        .find(|input| input["ok"] == Value::Bool(false))
        .expect("必须有一项被标为读不出");
    assert!(
        failure["detail"]
            .as_str()
            .is_some_and(|text| text.contains("jpa-memory-report") || text.contains("内存分析报告")),
        "把别域的产物递进来时，回执要点名期望的 kind：\n{failure}"
    );
    // 好那一份的读数不能被坏那一份顶掉。
    assert_eq!(doc["points"].as_array().map(Vec::len), Some(1));
}

#[test]
fn no_input_at_all_is_a_usage_error() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let run = timeline(dir.path(), &[], &[], &[], "json");
    assert_eq!(
        run.code, 2,
        "一个输入都没有是用法错，不是空报告：\n{}",
        run.stdout
    );
    assert!(
        run.stderr.contains("已分析 JSON") || run.stdout.contains("已分析 JSON"),
        "错误话术要说出本命令的输入口径：\nstderr={}\nstdout={}",
        run.stderr,
        run.stdout
    );
}

#[test]
fn the_markdown_names_the_axis_and_says_no_conclusion() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let first = analyzed_memory(dir.path(), "first.json");
    let second = write_later_copy(dir.path(), "second.json", &first);
    let run = timeline(
        dir.path(),
        &[&arg(&dir.path().join("first.json")), &arg(&second)],
        &[],
        &[],
        "md",
    );
    assert_eq!(run.code, 0, "markdown 出口同样要跑通：\n{}", run.stderr);
    let text = &run.stdout;
    assert!(
        text.contains("# JPA 跨快照时间轴报告"),
        "标题缺失：\n{text}"
    );
    assert!(text.contains("排轴依据"), "必须说明按什么排轴：\n{text}");
    let disclaimer = text
        .find("## 免责声明")
        .expect("免责声明必须存在（JPA-06-002 §23）");
    let first_table = text.find("| # | 域 |").expect("输入回执表必须在报告里");
    assert!(
        disclaimer < first_table,
        "免责段要排在数字之前，读者先看到边界再看到表格"
    );
    assert!(
        text.contains("—") || text.contains("不显示 0"),
        "空档显示纪律要写进报告：\n{text}"
    );
    // FORBIDDEN 8 条禁词（`thread_lock_trace.rs:58-67` 同一张表）逐条不出现。
    for forbidden in [
        "确认死锁",
        "已死锁",
        "卡死",
        "导致了",
        "因为",
        "必然是",
        "可以断定",
        "根因是",
    ] {
        assert!(
            !text.contains(forbidden),
            "时间轴报告出现了结论性措辞「{forbidden}」：\n{text}"
        );
    }
    // 结论级措辞不得出现（`memory_gc.rs:211-226` 同一张表）。免责声明里可以引用
    // 「不等于正在泄漏」这种否定句式，但不能出现肯定句式。
    for forbidden in [
        "内存泄漏",
        "确认为泄漏",
        "确认泄漏",
        "is a leak",
        "memory leak",
    ] {
        assert!(
            !text.contains(forbidden),
            "时间轴报告越过 memory_gc.rs:11 红线（出现 {forbidden}）：\n{text}"
        );
    }
}

/// **g4**：`jpa-lock-report` 第一次成为时间轴的一类点。钉三件事：
///
/// 1. 锁份自成一块且只带**四个计数**（时长有四口径红线，不住在本层）；
/// 2. 锁报告不含采集时刻 ⇒ 与内存混排时整表必须退 `FILE_NAME`，不能假装有时钟；
/// 3. 内存行的锁列是空档而不是 0。
#[test]
fn a_lock_product_is_its_own_block_and_the_axis_loses_the_clock() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory = analyzed_memory(dir.path(), "first.json");
    assert!(
        memory["header_timestamp_ms"].as_u64().is_some(),
        "内存那份带时刻，“退轴”才能归因到锁份：\n{memory}"
    );
    let lock_path = lock_product(dir.path(), "lock.json", "json");
    let lock: Value =
        serde_json::from_str(&std::fs::read_to_string(&lock_path).expect("锁产物可读"))
            .expect("锁产物是 JSON");
    assert_eq!(lock["kind"], "jpa-lock-report");

    let run = timeline(
        dir.path(),
        &[&arg(&dir.path().join("first.json"))],
        &[],
        &[&arg(&lock_path)],
        "json",
    );
    let doc = run.document();
    assert_eq!(run.code, 0, "两份都读通时应退成功：\n{}", run.stdout);
    // 内存那份有采集时刻，锁那份没有 ⇒ 跨域不同源，只能退文件名轴
    assert_eq!(
        doc["ordering_basis"], "FILE_NAME",
        "锁报告不带采集时刻，混入后不得声称按时刻排轴：\n{doc}"
    );
    let points = doc["points"].as_array().expect("points 是数组");
    let domains: Vec<&str> = points
        .iter()
        .map(|point| point["domain"].as_str().unwrap_or_default())
        .collect();
    assert!(
        domains.contains(&"MEMORY") && domains.contains(&"LOCK"),
        "两域必须各自成块：{domains:?}"
    );
    let lock_point = points
        .iter()
        .find(|point| point["domain"] == "LOCK")
        .expect("锁份必须占一个 LOCK 点");
    // 时间轴的锁读数是同名搬运，不是重算
    assert_eq!(
        lock_point["lock_count"], lock["graph"]["lock_count"],
        "锁把数与锁报告不同名等值：\n{lock_point}"
    );
    assert_eq!(
        lock_point["contention_records"], lock["contention"]["records"],
        "竞争条数与锁报告不同名等值：\n{lock_point}"
    );
    let hotspots = lock["contention"]["hotspots"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        lock_point["hotspot_locks"].as_u64(),
        Some(hotspots.len() as u64),
        "热点锁数就是榜上行数：\n{lock_point}"
    );
    match hotspots
        .iter()
        .filter_map(|row| row["distinct_waiters"].as_u64())
        .max()
    {
        Some(max) => assert_eq!(lock_point["max_distinct_waiters"].as_u64(), Some(max)),
        // 空档≠ 0：「一把锁都没进榜」与「榜上有锁但没人等」是两件事
        None => assert!(
            lock_point.get("max_distinct_waiters").is_none(),
            "热点榜为空时最后一列必须是空档：\n{lock_point}"
        ),
    }
    // 内存行的锁列同样是空档，不拿 0 冒充「没有锁竞争」
    let memory_point = points
        .iter()
        .find(|point| point["domain"] == "MEMORY")
        .expect("内存点");
    for field in [
        "lock_count",
        "contention_records",
        "hotspot_locks",
        "max_distinct_waiters",
    ] {
        assert!(
            memory_point.get(field).is_none(),
            "内存行的 {field} 应是空档而不是 0：\n{memory_point}"
        );
    }
    // 两域各自一行回执，锁那份被标为已纳入
    let receipts = doc["inputs"].as_array().expect("inputs 是数组");
    assert_eq!(receipts.len(), 2, "两份输入两行回执：\n{receipts:?}");
    assert!(receipts.iter().all(|item| item["ok"] == Value::Bool(true)));
    assert!(
        receipts.iter().any(|item| item["domain"] == "LOCK"),
        "{receipts:?}"
    );
    // 「只取计数」这条口径纪律必须随报告说话，不能只住在代码注释里
    let notes = doc["notes"].as_array().expect("notes 是数组");
    assert!(
        notes.iter().any(|note| {
            let text = note.as_str().unwrap_or_default();
            text.contains("不区分获取阻塞") || text.contains("计数")
        }),
        "锁侧读数全是计数、不是时长——这一句必须进 notes：\n{notes:?}"
    );

    // 双入口对齐：markdown 出口的「纳入份数」也要数到锁
    let md = timeline(
        dir.path(),
        &[&arg(&dir.path().join("first.json"))],
        &[],
        &[&arg(&lock_path)],
        "md",
    );
    assert_eq!(md.code, run.code, "两个出口同一输入应同结论码");
    assert!(
        md.stdout
            .contains("纳入份数：内存 1 份 / 线程 0 份 / 锁 1 份"),
        "{}",
        md.stdout
    );
    assert!(
        md.stdout.contains("「竞争条数」不区分获取阻塞与条件等待"),
        "锁侧脚注没随表出场：\n{}",
        md.stdout
    );
}

#[test]
fn the_subcommand_publishes_its_knobs() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let group = jpa(dir.path(), &["report", "--help"]);
    assert_eq!(group.code, 0, "report --help 必须成功：\n{}", group.stderr);
    assert!(
        group.stdout.contains("timeline"),
        "`jpa report` 必须列出 timeline 子命令：\n{}",
        group.stdout
    );
    let help = jpa(dir.path(), &["report", "timeline", "--help"]);
    assert_eq!(
        help.code, 0,
        "report timeline --help 必须成功：\n{}",
        help.stderr
    );
    for flag in ["--memory", "--thread", "--lock", "--format", "--out"] {
        assert!(
            help.stdout.contains(flag),
            "report timeline 缺 {flag}：\n{}",
            help.stdout
        );
    }
    assert!(
        help.stdout.contains("已分析"),
        "help 文本要说出「只吃已分析 JSON」这条成本纪律：\n{}",
        help.stdout
    );
}
