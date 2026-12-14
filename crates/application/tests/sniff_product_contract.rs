//! 嗅探取数与 `jpa-report` 真产物之间的契约（M2 本次漏网的那一层）。
//!
//! 现场那 4 份线程报告喂进 `--sniff-symptom` 后 SN-06 / SN-07 / SN-08 一条都没命中，
//! 而产物里 `stacks.wait_buckets` 明明印着 139 个 `BLOCKING_QUEUE_TAKE`——因为取数层
//! 读的键名写成了 `stack_observation`，而契约从 M1 起就叫 `stacks`。
//! `#[serde(default)] Option` 让这种漂移**不报错**，只把段静默解成 `None`；手写的
//! `THREAD_JSON` 夹具又是与消费码同一只手写的、一起写错就一起绿。
//!
//! 因此本文件只走一条链路：**真夹具 → 真分析 → 真渲染器 → 真嗅探**。
//! 任何一侧改段名（报告模型改名、或取数层再漂回去）都会让它变红。

use std::path::{Path, PathBuf};

use jpa_application::symptom_service::SymptomService;
use jpa_application::{ThreadAnalysisReport, ThreadAnalyzeOptions, ThreadService};
use jpa_report::thread::ThreadReport;

/// 仓库根（同 `crates/app-cli/tests/diagnosis.rs` 的 `repo_root()` 范式）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/application 之上是仓库根")
        .to_path_buf()
}

/// 带死锁段与栈帧的真实样本（`jstack -l` 通道）。
const DUMP: &str =
    "tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt";

/// 产物里的等待桶数组摊成 `Vec<(String, usize)>`，与嗅探面的字段同形以便逐项比对。
fn buckets_of(value: &serde_json::Value) -> Vec<(String, usize)> {
    value
        .as_array()
        .expect("wait_buckets 是数组")
        .iter()
        .map(|row| {
            let pair = row.as_array().expect("每项是 [标签, 计数]");
            (
                pair[0].as_str().expect("标签是字符串").to_string(),
                usize::try_from(pair[1].as_u64().expect("计数是整数")).expect("计数落在 usize 内"),
            )
        })
        .collect()
}

#[test]
fn the_thread_product_carries_the_stacks_section_under_its_contract_key() {
    let report: ThreadAnalysisReport = ThreadService::default()
        .analyze(&ThreadAnalyzeOptions {
            file: repo_root().join(DUMP),
            ..ThreadAnalyzeOptions::default()
        })
        .expect("真实样本可分析");
    let json = ThreadReport::new(&report).render(jpa_report::cpu::ReportFormat::Json);
    let value: serde_json::Value = serde_json::from_str(&json).expect("产物是合法 JSON");

    // 键名钉子：段名一改即红。`stack_observation` 从未进过序列化契约，出现即说明两侧又分叉了。
    let stacks = value
        .get("stacks")
        .expect("真产物必须有顶层 `stacks` 段（M1 起）");
    assert!(
        value.get("stack_observation").is_none(),
        "契约里从来没有 `stack_observation` 这个段名"
    );
    let product_buckets = buckets_of(&stacks["wait_buckets"]);
    assert!(
        !product_buckets.is_empty(),
        "该样本有栈帧，等待桶不该为空：{stacks}"
    );

    // 同一份字节喂给嗅探：面上的读数必须与产物逐字相同，且不是自己重算出来的。
    let dir = tempfile::tempdir().expect("临时目录可建");
    let path = dir.path().join("thread.json");
    std::fs::write(&path, &json).expect("产物可落盘");
    let outcome = SymptomService::new()
        .sniff_from_products(&[path])
        .expect("一份线程报告足够嗅探");
    let face = outcome.thread.as_ref().expect("线程面在");
    assert_eq!(
        face.wait_bucket_counts, product_buckets,
        "面上的等待桶必须等于产物印出的那一份"
    );

    // 等待桶的人群是「最后一份快照的每一条线程」，因此分母也必须是那一人群：
    // `lifecycle.after_threads`。取数层一旦退回「状态分布之和」（只有解出
    // `Thread.State:` 行的线程才在里面，本样本 31 : 21），下面两条会同时变红。
    let snapshot_threads = usize::try_from(
        value["lifecycle"]["after_threads"]
            .as_u64()
            .expect("真产物必须印出 `lifecycle.after_threads`"),
    )
    .expect("线程数落在 usize 内");
    assert_eq!(
        face.thread_count, snapshot_threads,
        "分母不是快照线程条数：面里 {}，产物里 {snapshot_threads}",
        face.thread_count
    );
    let total: usize = face.wait_bucket_counts.iter().map(|(_, count)| count).sum();
    assert!(
        total <= face.thread_count,
        "等待桶总数 {total} 超过了快照线程数 {}：有线程被重复分桶",
        face.thread_count
    );
    let state_threads: usize = face.state_counts.iter().map(|(_, count)| count).sum();
    assert!(
        state_threads < face.thread_count,
        "该样本本就该有 JVM 内部线程（无状态行），两人群相等说明取数把分母铺平了：{state_threads}"
    );

    // 回执与判定同源：读者从回执看到的档数就是判定用的档数。
    let receipt = outcome
        .inputs
        .iter()
        .find(|row| row.domain == "THREAD")
        .expect("有线程域回执");
    assert!(
        receipt.ok && receipt.used,
        "真产物必须参与判定：{receipt:?}"
    );
    assert!(
        receipt
            .detail
            .contains(&format!("等待桶 {} 项", face.wait_bucket_counts.len())),
        "回执档数与面不一致：{}",
        receipt.detail
    );
}
