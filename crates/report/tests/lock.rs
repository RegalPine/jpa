//! lock 域渲染器用例（C10 / D-338 自 `src/lock.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/lock.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`lock.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::lock_service::{LockAnalyzeOptions, LockService};
use jpa_application::thread_service::ThreadAnalyzeOptions;
use jpa_report::model::lock::*;
use jpa_report::*;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crate 的上两级就是仓库根")
        .to_path_buf()
}

fn fixture(name: &str) -> std::path::PathBuf {
    repo_root().join(name)
}

const DEADLOCK: &str =
    "tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt";

fn analyze(path: std::path::PathBuf, second: Option<std::path::PathBuf>) -> LockAnalysisReport {
    LockService::default()
        .analyze(&LockAnalyzeOptions {
            file: path,
            second_file: second,
            top: 10,
        })
        .expect("GD-S07 是合法输入")
}

#[test]
fn a_single_snapshot_publishes_no_aggregatable_contention() {
    let report = analyze(fixture(DEADLOCK), None);
    assert!(report.contention.snapshot_only);
    assert_eq!(
        report.contention.aggregatable, 0,
        "§9.4：单次快照一条都进不了统计"
    );
    assert!(report.contention.publishable_total_ns.is_none());
    let text = LockReport::new(&report).markdown();
    assert!(text.contains("## 免责声明"));
    assert!(text.contains("四口径不合并"));
    assert!(
        text.find("## 免责声明").expect("有免责段") < text.find("## 竞争").expect("有竞争段"),
        "免责段必须排在数字之前"
    );
}

#[test]
fn the_projection_keeps_the_same_edge_count_as_the_thread_side() {
    let lock = analyze(fixture(DEADLOCK), None);
    let thread = jpa_application::thread_service::ThreadService::default()
        .analyze(&ThreadAnalyzeOptions {
            file: fixture(DEADLOCK),
            second_file: None,
            extra_pool_prefix: Vec::new(),
        })
        .expect("同上");
    // 两个 service 共用同一份 DumpBundle，同一张图上的事实必须逐数相等。
    // `WaitForGraph.edges` 含悬挂边（`wait_graph` 用 `is_dangling()` 单独计数），
    // golden 的 `wait_for_edge_count: 4` 对应的是**持有者已知**的那一半。
    assert_eq!(lock.graph.edge_count, 8, "GD-S07：4 条实边 + 4 条悬挂边");
    assert_eq!(lock.graph.dangling_edge_count, 4);
    assert_eq!(
        lock.graph.resolved_edge_count, 4,
        "GD-S07 golden wait_for_edge_count"
    );
    assert!(lock.graph.covers_every_edge);
    assert_eq!(lock.event_count, thread.source.normalized_events);
    assert_eq!(lock.source_file, thread.source.file);
}

#[test]
fn json_envelope_uses_lock_report_kind() {
    let report = analyze(fixture(DEADLOCK), None);
    let value: serde_json::Value = serde_json::from_str(&LockReport::new(&report).json()).unwrap();
    assert_eq!(value["kind"], "jpa-lock-report");
    assert_eq!(value["graph"]["graph_completeness"], "PARTIAL");
    assert_eq!(value["conclusion"]["label"], "PARTIAL_SUCCESS");
    assert_eq!(value["conclusion"]["code"], 17);
}

/// 热点榜的「就地标注」：每一行都得说自己数的是哪种等待。
///
/// 榜的排序键是观测到的竞争条数，而条数不区分获取阻塞与条件等待；GD-S07 是单次
/// 快照，榜上全是 `waiting to lock`，不给形态列就是把「线程都挂在一把锁上」
/// 印成「这把锁竞争激烈」。
#[test]
fn the_hotspot_board_labels_which_kind_of_wait_it_counted() {
    let report = analyze(fixture(DEADLOCK), None);
    assert!(
        !report.contention.hotspots.is_empty(),
        "GD-S07 的死锁段必须进热点榜，否则本用例什么钩子都没钉住"
    );
    for row in &report.contention.hotspots {
        let forms: usize = row.wait_forms.iter().map(|(_, count)| count).sum();
        assert_eq!(
            forms, row.contention_count,
            "形态列与竞争条数必须同源（锁 {}）",
            row.lock
        );
        for (tag, _) in &row.wait_forms {
            assert!(
                jpa_domain::lock::ContentionType::SPEC_TAGS.contains(&tag.as_str()),
                "形态标签必须是 §13.5 词表里的那个词，收到的是 {tag}"
            );
        }
    }
    // 本榜真正要拆开的东西：GD-S07 的 8 行热点里只有死锁段那 2 行是 `waiting to lock`，
    // 其余 6 行是 `waiting on condition` / `- parking`——线程在等被唤醒，不是被锁挡住。
    // 旧榜把八行印成同一个形状，就是 41 号现场误读的源头。
    let blocking = report
        .contention
        .hotspots
        .iter()
        .filter(|row| row.acquisition_blocking_is_observed)
        .count();
    assert_eq!(
        (report.contention.hotspots.len(), blocking),
        (8, 2),
        "8 行热点里应当恰好 2 行含获取阻塞（形态列必须拆得出这两档）"
    );

    let text = LockReport::new(&report).markdown();
    assert!(
        text.contains("| 锁 | 竞争条数 | 等待形态 | 含获取阻塞 |"),
        "形态列必须紧挨竞争条数，隔两列就失去就地作用"
    );
    assert!(
        text.contains("「含获取阻塞」为否的行"),
        "表尾要就地解释那一列"
    );

    let value: serde_json::Value = serde_json::from_str(&LockReport::new(&report).json()).unwrap();
    assert_eq!(value["schema_version"], 2, "字段集合扩了两列，信封号必须升");
    assert!(value["contention"]["hotspots"][0]["wait_forms"].is_array());
    assert!(value["contention"]["hotspots"][0]["acquisition_blocking_is_observed"].is_boolean());
}
