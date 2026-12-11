//! 死锁候选与 JVM 自述的 11/11 对账（Stage 4 验收，WP-P3-010 / WP-P3-011）。
//!
//! **期望值一律来自 golden 表，本文件不写自造数字**（计划 §Test Plan「线程锁」行）：
//!
//! | 表 | 覆盖 |
//! |---|---|
//! | `tests/golden/thread/POC-11-deadlock-modes-11-dumps.yaml` | POC-11 的 11 份原始快照 / 7 个 mode |
//! | `tests/golden/thread/GD-S07-deadlock-wait-graph.yaml` | 入库夹具（含 `jstack -l` 行号 −1 的变体） |
//!
//! 两张表的权威来源都是 `tests/fixtures/scripts/waitgraph-census.py`——一份按
//! JPA-02-006 §14 字面语义**独立**实现的清单器。用它而不是用被测 Rust 代码回读
//! 期望值，是为了躲开风险表 R-23 的同源自证：`Found one Java-level deadlock` 只作
//! 外部对照通道，「自研检测器」不能退化成「解析 JVM 的结论」。
//!
//! # 三件必须同时成立的事
//!
//! 1. **逐数字**：`thread_count` / 非悬挂边数 / monitor 等待数 / AQS 等待数 / 环数 /
//!    环上线程数 / 自述段数 / 自述对数，八列逐个比；
//! 2. **反例件不误判**：`false_positive_dumps` 四件（同序取锁、重入自环、只有
//!    BLOCKED 竞争、IO 等待）必须 0 环——golden 原话「只在有环件上对账（3/3）**不算**
//!    通过，反例件才是接住「把长等待误判成死锁」的那一层」；
//! 3. **逐跳按内容锚定**：`cycles_detail` 的 `waiter / lock / owner / wait_line /
//!    owner_hold_line` 五元组逐条命中。行号出现在**定位串**里而不是查找键里，
//!    因为 `deadlock-l.txt` 证明两侧行号不是平移关系（75/84 → 104/116）。
//!
//! # 单次快照的语义护栏（本文件同样在测这条）
//!
//! 每份 dump 都按 `snapshot_count = 1` 送进 [`detect`]，因此任何环的最高档位只能是
//! [`DeadlockGrade::Candidate`]（JPA-04-007 §11.3 硬禁令第 2 条）。JVM 自述在这里是
//! **对照**而不是**升级依据**——`deadlock.txt` 里 JVM 明写了死锁，本实现仍只出候选。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_analysis_thread::deadlock::{detect, DeadlockInput, MAX_CYCLE_BUDGET};
use jpa_analysis_thread::wait_graph::{build, GraphInput, DEFAULT_MAX_DEPTH};
use jpa_domain::lock::{CollectionCompleteness, DeadlockGrade, LockEventKind};
use jpa_kernel::Timestamp;

mod common;

use common::Dump;

// 预算必须为正：`0` 会让「没有环」与「预算为 0 所以一条不采」两件事无法区分。
const _: () = assert!(MAX_CYCLE_BUDGET > 0);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace 根")
}

fn poc_dir() -> PathBuf {
    root().join("poc/poc-11-analysis/fixtures/threaddump")
}

fn gd_s07_dir() -> PathBuf {
    root().join("tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw")
}

// --------------------------------------------------------------------------------------
// golden 读取（只认对账需要的键，未知键忽略）
// --------------------------------------------------------------------------------------

type Row = BTreeMap<String, String>;

/// 取形如 `- { k: v, … }` 的行（`marker` 用来区分同一表里的不同清单）。
///
/// GD-S07 的 hop 是**跨两行写的** flow map，因此这里要把直到 `}` 的续行拼回一行；
/// 只按单行切会静少读期望值（同一个 bug 在 golden 两侧形式不同时很容易踩）。
fn flow_rows(text: &str, marker: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut pending: Option<String> = None;
    for line in text.lines() {
        if let Some(buffer) = pending.as_mut() {
            buffer.push(' ');
            buffer.push_str(line.trim());
        } else if line.trim_start().starts_with("- {") {
            if let Some(at) = line.find('}') {
                if line.contains(marker) {
                    rows.push(parse_flow(&line[..at + 1]));
                }
                continue;
            }
            pending = Some(line.trim().to_string());
            continue;
        } else {
            continue;
        }
        if pending.as_ref().is_some_and(|buffer| buffer.contains('}')) {
            let joined = pending.take().expect("上面刚写过");
            if joined.contains(marker) {
                rows.push(parse_flow(&joined));
            }
        }
    }
    assert!(pending.is_none(), "golden 里有未闭合的 flow map");
    rows
}

fn parse_flow(line: &str) -> Row {
    let open = line.find('{').expect("flow map 起始");
    let close = line.rfind('}').expect("flow map 结束");
    let mut row = Row::new();
    for cell in line[open + 1..close].split(',') {
        let Some((key, value)) = cell.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches('"').to_string();
        if !value.is_empty() {
            row.insert(key.trim().to_string(), value);
        }
    }
    row
}

/// 取 `key: [a, b, c]` 形式的清单（`false_positive_dumps` / `wait_lines`）。
fn list_value(text: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key}: [");
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("golden 里找不到 {key}"));
    let open = line.find('[').expect("列表起始");
    let close = line.find(']').expect("列表结束");
    line[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// 取 `section:` 下形如 `  key: value` 的平铺计数（GD-S07 的 `counts:`）。
fn section_counts(text: &str, section: &str) -> Row {
    let mut out = Row::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed == format!("{section}:") {
            inside = true;
            continue;
        }
        if inside {
            // 缩进回到 0 或出现新的顶层键 → 段落结束。
            if !trimmed.starts_with(' ') || trimmed.contains("# ---") {
                break;
            }
            if let Some((key, value)) = trimmed.trim().split_once(':') {
                let value = value.split('#').next().unwrap_or("").trim();
                if !value.is_empty() {
                    out.insert(key.trim().to_string(), value.to_string());
                }
            }
        }
    }
    out
}

/// 取 `key: "N/M"` 形式的验收比值，返回 `(已满足数, 总数)`。
///
/// 先剥行内注释再切片：golden 的该行带 `# 有环的 3 份…` 尾注，不剥就会把
/// 注释当成值的一部分（而分子分母各自 `parse` 只能报出个 InvalidDigit）。
fn ratio(text: &str, key: &str) -> (u64, u64) {
    let prefix = format!("{key}: ");
    let line = text
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("golden 里找不到 {key}"));
    let value = line[prefix.len()..]
        .split('#')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    let (left, right) = value
        .split_once('/')
        .unwrap_or_else(|| panic!("{key} 不是 N/M 形式：{value}"));
    (
        left.trim().parse().expect("比值的分子"),
        right.trim().parse().expect("比值的分母"),
    )
}

/// 读 `cycles_detail:` 段，按「文件名 → 该件的跳清单」返回。
///
/// 不能只把全段的 flow map 平铺出来再「往回找小标题」：`deadlock.txt` 与
/// `deadlock-l.txt` 的 waiter 名字集完全相同（都是 dl-1/dl-2），往回找只会
/// 永远命中第一件。按小标题分档才能把两份不同进程的锚点分开。
fn cycles_detail(text: &str) -> Vec<(String, Vec<Row>)> {
    let start = text
        .find("cycles_detail:")
        .expect("golden 的 cycles_detail 段");
    let mut out: Vec<(String, Vec<Row>)> = Vec::new();
    for line in text[start..].lines() {
        let trimmed = line.trim();
        if trimmed.ends_with(".txt:") && !trimmed.contains(' ') && !trimmed.contains("- {") {
            out.push((trimmed.trim_end_matches(':').to_string(), Vec::new()));
            continue;
        }
        if trimmed.starts_with("- {") {
            if let Some((_, rows)) = out.last_mut() {
                rows.push(parse_flow(trimmed));
            }
        }
    }
    out
}

fn number(row: &Row, key: &str) -> u64 {
    row.get(key)
        .unwrap_or_else(|| panic!("golden 行缺键 {key}"))
        .parse()
        .unwrap_or_else(|_| panic!("golden 的 {key} 不是数字：{:?}", row.get(key)))
}

// --------------------------------------------------------------------------------------
// 被测链路
// --------------------------------------------------------------------------------------

/// 一次完整跑图的结果（把 golden 的八列凑齐，供逐数字比较）。
struct Run<'a> {
    dump: &'a Dump,
    edges: u64,
    dangling: u64,
    cycles: u64,
    cycle_threads: u64,
    completeness: CollectionCompleteness,
    grades: Vec<DeadlockGrade>,
    agrees: bool,
    hop_index: Vec<(String, String, String, Option<String>, Option<String>)>,
}

fn run(dump: &Dump, snapshot_count: u64) -> Run<'_> {
    let built = build(&GraphInput {
        threads: &dump.entities,
        locks: &dump.locks,
        events: &dump.events,
        observed_at: Timestamp::from_unix_millis(0),
        max_depth: DEFAULT_MAX_DEPTH,
    });
    let report = detect(&DeadlockInput {
        built: &built,
        snapshot_count,
        jvm_self_report_sections: Some(dump.self_report_sections),
        threads: &dump.entities,
        locks: &dump.locks,
    });

    let edges = built
        .graph
        .edges
        .iter()
        .filter(|edge| !edge.is_dangling())
        .count() as u64;
    // (waiter, lock, owner, 等待跳定位, 持有跳定位)——`deadlock.rs` 每两条 hop
    // 描述一条边（先 thread→lock 再 lock→owner），这里按边序压平成一元组。
    let mut hop_index = Vec::new();
    for candidate in &report.candidates {
        for pair in candidate.hops.chunks(2) {
            if pair.len() != 2 {
                continue;
            }
            let waiter = pair[0].thread_key.clone();
            let lock = pair[0].lock_key.clone();
            let owner = pair[0]
                .owner
                .value()
                .cloned()
                .unwrap_or_else(|| "OWNER_UNKNOWN".to_string());
            hop_index.push((
                waiter,
                lock,
                owner,
                Some(pair[0].locator.clone()),
                Some(pair[1].locator.clone()),
            ));
        }
    }

    Run {
        dump,
        edges,
        dangling: built.dangling_edge_count,
        cycles: report.cycle_count as u64,
        cycle_threads: report.cycle_thread_count as u64,
        completeness: report.graph_completeness,
        grades: report
            .candidates
            .iter()
            .map(|candidate| candidate.grade)
            .collect(),
        agrees: report.agrees_with_jvm_self_report(),
        hop_index,
    }
}

// --------------------------------------------------------------------------------------
// POC-11 的 11 份快照
// --------------------------------------------------------------------------------------

fn poc_golden() -> String {
    let path = root().join("tests/golden/thread/POC-11-deadlock-modes-11-dumps.yaml");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("读不到 golden: {error}"))
}

#[test]
fn poc11_dump_table_covers_eleven_files() {
    let golden = poc_golden();
    let rows = flow_rows(&golden, "file:");
    assert_eq!(
        rows.len(),
        11,
        "POC-11 表应有 11 份快照，实得 {}",
        rows.len()
    );
    let declared = golden
        .lines()
        .find(|line| line.starts_with("dump_count:"))
        .and_then(|line| line.split_once(':'))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .expect("dump_count");
    assert_eq!(declared, rows.len(), "dump_count 与逐行清单不一致");
}

#[test]
fn poc11_covers_every_deadlock_mode() {
    // 计划 §Stage 4 的验收口径是「11 份 dump + 6 种 Deadlock mode」。golden 的
    // `mode_count_discrepancy` 记录了报告写 6、代码分支实际 7 的差异（本表以分支为准），
    // 因此下限取计划的 6，并逐 mode 要求至少一份快照真的跑过。
    let golden = poc_golden();
    let rows = flow_rows(&golden, "file:");
    let mut modes: BTreeMap<String, usize> = BTreeMap::new();
    for row in &rows {
        *modes
            .entry(row.get("mode").expect("mode").clone())
            .or_default() += 1;
    }
    assert!(
        modes.len() >= 6,
        "mode 数不得少于计划的 6，实得 {:?}",
        modes.keys().collect::<Vec<_>>()
    );
    assert_eq!(modes.len(), 7, "golden 以代码分支为准记 7 个 mode");
    for mode in [
        "deadlock",
        "threeway",
        "monitor",
        "io",
        "selflock",
        "notdeadlock",
        "lifecycle",
    ] {
        assert!(modes.contains_key(mode), "缺 {mode} mode 的快照");
    }
    for (mode, count) in &modes {
        assert!(*count > 0, "{mode} 一份快照都没有");
    }
}

#[test]
fn poc11_matches_golden_numbers_and_jvm_self_report() {
    let golden = poc_golden();
    let rows = flow_rows(&golden, "file:");
    let mut agreed = 0usize;

    for row in &rows {
        let file = row.get("file").expect("file").clone();
        let dump = Dump::load(&poc_dir().join(&file));
        let out = run(&dump, 1);

        assert_eq!(
            dump.thread_count(),
            number(row, "threads"),
            "{file}: thread_count"
        );
        assert_eq!(
            dump.monitor_wait_count(),
            number(row, "monitor_waits"),
            "{file}: monitor_waits"
        );
        assert_eq!(
            dump.aqs_wait_count(),
            number(row, "aqs_waits"),
            "{file}: aqs_waits"
        );
        assert_eq!(out.edges, number(row, "edges"), "{file}: 非悬挂等待边数");
        assert_eq!(out.cycles, number(row, "cycles"), "{file}: 死锁候选环数");
        assert_eq!(
            out.cycle_threads,
            number(row, "cycle_threads"),
            "{file}: 环上线程数"
        );
        assert_eq!(
            dump.self_report_sections,
            number(row, "jvm_declared_sections"),
            "{file}: JVM 自述段数"
        );
        assert_eq!(
            out.dump.self_report_pairs.len() as u64,
            number(row, "jvm_declared_pairs"),
            "{file}: JVM 自述 held-by 对数"
        );

        let expect_agree = row.get("agree").map(String::as_str) == Some("true");
        assert_eq!(out.agrees, expect_agree, "{file}: 与 JVM 自述同真同假");
        if out.agrees {
            agreed += 1;
        }
    }

    let (need_agreed, need_total) = ratio(&golden, "agreement_with_jvm_self_report");
    assert_eq!(
        (agreed, rows.len()),
        (need_agreed as usize, need_total as usize),
        "golden 的验收口径是 {need_agreed}/{need_total} 一致，实得 {agreed}/{}",
        rows.len()
    );
}

#[test]
fn poc11_false_positive_dumps_yield_no_cycle() {
    let golden = poc_golden();
    let rows = flow_rows(&golden, "file:");
    let false_positives = list_value(&golden, "false_positive_dumps");
    assert_eq!(
        false_positives.len(),
        4,
        "反例件应当是 4 份（同序取锁 / 重入自环 / 只有 BLOCKED / IO 等待）"
    );

    for file in &false_positives {
        let row = rows
            .iter()
            .find(|row| row.get("file").map(String::as_str) == Some(file.as_str()))
            .unwrap_or_else(|| panic!("{file} 不在 golden 的 dumps 清单里"));
        let dump = Dump::load(&poc_dir().join(file));
        let out = run(&dump, 1);
        assert_eq!(out.cycles, 0, "{file}: 反例件被判出了死锁环");
        assert!(out.grades.is_empty(), "{file}: 反例件不应产出候选");
        assert_eq!(number(row, "cycles"), 0, "{file}: golden 自身就不是 0 环");
        assert_eq!(out.dump.self_report_sections, 0, "{file}: JVM 竟自述了死锁");
    }
}

#[test]
fn poc11_cycle_hops_are_located_by_content_not_line_number() {
    let golden = poc_golden();
    let detail = cycles_detail(&golden);
    let total: usize = detail.iter().map(|(_, rows)| rows.len()).sum();
    assert_eq!(total, 7, "三件有环快照共 2 + 3 + 2 = 7 跳");
    assert_eq!(detail.len(), 3, "cycles_detail 应覆盖三份有环快照");

    for (file, rows) in &detail {
        let dump = Dump::load(&poc_dir().join(file));
        let out = run(&dump, 1);
        assert_eq!(
            out.hop_index.len(),
            rows.len(),
            "{file}: 检出的跳数与 golden 小标题下的清单不等"
        );

        for row in rows {
            let waiter = row.get("waiter").expect("waiter").clone();
            let lock = row.get("lock").expect("lock").clone();
            let owner = row.get("owner").expect("owner").clone();
            let wait_line = format!("line:{}", row.get("wait_line").expect("wait_line"));
            let hold_line = format!(
                "line:{}",
                row.get("owner_hold_line").expect("owner_hold_line")
            );

            // 查找键 = 内容三元组；行号只在命中后被核对，不参与定位。
            let hit = out
                .hop_index
                .iter()
                .find(|(w, l, o, _, _)| *w == waiter && *l == lock && *o == owner)
                .unwrap_or_else(|| {
                    panic!(
                        "{file}: 按内容找不到跳 {waiter} → {lock} → {owner}；实际检出 {:?}",
                        out.hop_index
                    )
                });
            assert_eq!(
                hit.3.as_deref(),
                Some(wait_line.as_str()),
                "{file}: {waiter} 的等待跳行号"
            );
            assert_eq!(
                hit.4.as_deref(),
                Some(hold_line.as_str()),
                "{file}: {lock} 的持有跳行号"
            );
        }
    }
}

#[test]
fn single_snapshot_never_confirms_a_deadlock() {
    // 计划 §Stage 4 语义约束：单次 Thread Dump 只出「死锁候选」。JVM 自述在这里
    // 是**对照**而不是**升级依据**——三份有环快照的自述段数都是 1，档位仍是候选。
    let golden = poc_golden();
    let mut cyclic = 0usize;
    for row in flow_rows(&golden, "file:") {
        if number(&row, "cycles") == 0 {
            continue;
        }
        cyclic += 1;
        let file = row.get("file").expect("file").clone();
        let dump = Dump::load(&poc_dir().join(&file));
        let out = run(&dump, 1);
        let grades = &out.grades;
        assert!(
            grades
                .iter()
                .all(|grade| *grade == DeadlockGrade::Candidate),
            "{file}: 单次快照出现了 {grades:?}"
        );
        // 同一批数据如实声明两份快照时，等级仍受图完备度封顶（这里存在悬挂边 ⇒ PARTIAL）。
        let doubled = run(&dump, 2);
        assert_eq!(
            doubled.completeness,
            CollectionCompleteness::Partial,
            "{file}: 有悬挂边却报成 COMPLETE"
        );
        assert!(
            doubled
                .grades
                .iter()
                .all(|grade| *grade != DeadlockGrade::Confirmed),
            "{file}: PARTIAL 图不得升到 CONFIRMED（§11.3 表格第三行）"
        );
        assert!(
            doubled.cycles >= out.cycles,
            "{file}: 快照份数不影响检出环数"
        );
    }
    assert_eq!(cyclic, 3, "POC-11 只有 3 份快照有环");
}

#[test]
fn dangling_wait_edges_are_counted_and_downgrade_the_graph() {
    // §11.5 第 4 条：死锁结论必须披露被排除的边。`io.txt` 只有 1 条 park、没有
    // 任何持有者依据，必须落进悬挂边并把图压到 PARTIAL，而不是给出「无死锁」的
    // 干净结论（`negative_is_assertable` 的判据在 golden_thread 侧测）。
    let dump = Dump::load(&poc_dir().join("io.txt"));
    assert_eq!(dump.monitor_wait_count(), 0, "io.txt 不该有 monitor 等待");
    assert_eq!(dump.aqs_wait_count(), 1, "io.txt 应有 1 条 park");
    let out = run(&dump, 1);
    assert_eq!(out.edges, 0, "io.txt 没有任何有依据的等待边");
    assert_eq!(out.dangling, 1, "io.txt 的 park 必须落成 1 条悬挂边");
    assert_eq!(out.completeness, CollectionCompleteness::Partial);

    // 无锁事件的极端件：既不能报环，也不能报「图完整」。
    let empty = Dump::from_text("");
    let built = build(&GraphInput {
        threads: &empty.entities,
        locks: &empty.locks,
        events: &empty.events,
        observed_at: Timestamp::from_unix_millis(0),
        max_depth: DEFAULT_MAX_DEPTH,
    });
    assert_eq!(built.graph.completeness, CollectionCompleteness::Unusable);
    assert!(
        !built.negative_conclusion_is_supportable(),
        "空事件集不得被读成「可以断言没有死锁」"
    );
}

#[test]
fn reentrant_self_wait_never_becomes_an_edge() {
    // POC-11 的 `selflock` 件专门用来接住「把 owner == waiter 当环」的实现。
    let dump = Dump::load(&poc_dir().join("selflock.txt"));
    let built = build(&GraphInput {
        threads: &dump.entities,
        locks: &dump.locks,
        events: &dump.events,
        observed_at: Timestamp::from_unix_millis(0),
        max_depth: DEFAULT_MAX_DEPTH,
    });
    for edge in &built.graph.edges {
        if let Some(blocker) = edge.blocking_thread.value() {
            assert_ne!(
                edge.waiting_thread, *blocker,
                "同线程既等又持同一地址竟建出了边"
            );
        }
        for reference in &edge.evidence_source {
            assert!(
                !reference.locator.trim().is_empty(),
                "证据定位为空会让这条边不可参与环检测（§11.5 第 2 条）"
            );
        }
    }
    let out = run(&dump, 1);
    assert_eq!(out.cycles, 0, "重入自环被误判成死锁");
}

#[test]
fn cycle_budget_is_declared_not_silently_truncated() {
    // §10.4 / §18 约束 4：预算非法（`max_depth == 0`）时拒绝遍历而不是无界运行。
    let dump = Dump::load(&poc_dir().join("threeway.txt"));
    let built = build(&GraphInput {
        threads: &dump.entities,
        locks: &dump.locks,
        events: &dump.events,
        observed_at: Timestamp::from_unix_millis(0),
        max_depth: 0,
    });
    assert!(!built.graph.traversal_budget_is_valid());
    let report = detect(&DeadlockInput {
        built: &built,
        snapshot_count: 1,
        jvm_self_report_sections: Some(dump.self_report_sections),
        threads: &dump.entities,
        locks: &dump.locks,
    });
    assert!(!report.budget_valid);
    assert_eq!(report.candidates.len(), 0, "预算非法时不得给出任何死锁候选");
    assert!(
        !report.negative_is_assertable(),
        "预算非法时否定结论也不可得"
    );
}

#[test]
fn monitor_only_contention_is_not_reported_as_deadlock() {
    // `monitor.txt` 是「只有 BLOCKED 竞争」的件：1 条 monitor 等待确实有持有者，
    // 因此建得出边，但不成环。这条与 `state_distribution_proves_contention()`
    // 恒 false 是同一条纪律的两个侧面。
    let dump = Dump::load(&poc_dir().join("monitor.txt"));
    let out = run(&dump, 1);
    assert_eq!(out.edges, 1, "monitor.txt 应有 1 条有依据的等待边");
    assert_eq!(out.cycles, 0, "BLOCKED 竞争被误判成死锁");
    assert_eq!(out.dump.monitor_wait_count(), 1);
    assert_eq!(out.dump.aqs_wait_count(), 2);
    // AQS 等待存在但 ownable 段缺失（jcmd 臂）→ 只能读成悬挂，不能读成 0 持有者。
    assert!(
        !dump.has_ownable_section() || dump.ownable_held_threads() >= 1,
        "ownable 段与持有计数互相矛盾（缺段必须读 ABSENT）"
    );
}

// --------------------------------------------------------------------------------------
// GD-S07 入库夹具侧（含 `jstack -l` 行号 −1 的对照）
// --------------------------------------------------------------------------------------

fn gd_golden() -> String {
    let path = root().join("tests/golden/thread/GD-S07-deadlock-wait-graph.yaml");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("读不到 GD-S07 golden: {error}"))
}

#[test]
fn gd_s07_primary_fixture_matches_golden_counts() {
    let golden = gd_golden();
    let counts = section_counts(&golden, "counts");
    let dump = Dump::load(&gd_s07_dir().join("thread-dump.txt"));
    let out = run(&dump, 1);

    assert_eq!(dump.thread_count(), number(&counts, "thread_count"));
    assert_eq!(out.edges, number(&counts, "wait_for_edge_count"));
    assert_eq!(
        dump.monitor_wait_count(),
        number(&counts, "monitor_wait_count")
    );
    assert_eq!(dump.aqs_wait_count(), number(&counts, "aqs_wait_count"));
    assert_eq!(
        dump.monitor_held_threads(),
        number(&counts, "monitor_held_threads")
    );
    assert_eq!(
        dump.ownable_held_threads(),
        number(&counts, "ownable_held_threads")
    );
    assert_eq!(out.cycles, number(&counts, "deadlock_candidate_cycles"));
    assert_eq!(out.cycle_threads, number(&counts, "deadlock_cycle_threads"));
    assert_eq!(
        dump.self_report_sections,
        number(&counts, "deadlock_sections")
    );
    assert_eq!(
        dump.self_report_pairs.len() as u64,
        number(&counts, "jvm_declared_pairs")
    );
    assert!(out.agrees, "GD-S07 与 JVM 自述不同真同假");
}

#[test]
fn gd_s07_cycle_hops_and_kind_match_golden() {
    let golden = gd_golden();
    let hops = flow_rows(&golden, "waiter:");
    assert_eq!(hops.len(), 4, "GD-S07 的两个环共 4 跳");

    let dump = Dump::load(&gd_s07_dir().join("thread-dump.txt"));
    let out = run(&dump, 1);

    // 环的锁形态必须可分：GD-S07 恰好一个监视器环 + 一个 AQS 环（§11.4 混合环判定）。
    let monitor_hops = hops
        .iter()
        .filter(|row| row.get("edge").map(String::as_str) == Some("monitor"))
        .count();
    assert_eq!(monitor_hops, 2, "golden 的环类型分布");
    let aqs_edges = out
        .dump
        .events
        .iter()
        .filter(|event| event.kind == LockEventKind::AqsConditionWait)
        .count();
    assert_eq!(aqs_edges, 3, "GD-S07 有 3 条 AQS 等待（其中 1 条无持有者）");

    for row in &hops {
        let waiter = row.get("waiter").expect("waiter").clone();
        let lock = row.get("lock").expect("lock").clone();
        let owner = row.get("owner").expect("owner").clone();
        let wait_line = format!("line:{}", row.get("wait_line").expect("wait_line"));
        let hold_line = format!(
            "line:{}",
            row.get("owner_hold_line").expect("owner_hold_line")
        );
        let hit = out
            .hop_index
            .iter()
            .find(|(w, l, o, _, _)| *w == waiter && *l == lock && *o == owner)
            .unwrap_or_else(|| panic!("GD-S07: 按内容找不到跳 {waiter} → {lock} → {owner}"));
        assert_eq!(
            hit.3.as_deref(),
            Some(wait_line.as_str()),
            "{waiter} 等待跳"
        );
        assert_eq!(hit.4.as_deref(), Some(hold_line.as_str()), "{lock} 持有跳");
    }
}

#[test]
fn gd_s07_jstack_l_variant_shifts_lines_by_one_but_keeps_the_cycles() {
    // 这条测的是「按内容定位」这件事本身：同一场景的 `jstack -l` 件行号整体 −1，
    // 环的数量、成员、锁地址都不变。若实现按行号常量找证据，这里必红。
    let dump_primary = Dump::load(&gd_s07_dir().join("thread-dump.txt"));
    let dump_l = Dump::load(&gd_s07_dir().join("thread-dump-l.txt"));
    let out_primary = run(&dump_primary, 1);
    let out_l = run(&dump_l, 1);

    assert_eq!(out_primary.cycles, out_l.cycles, "两份快照的环数不同");
    assert_eq!(out_primary.edges, out_l.edges);
    let keys = |run: &Run<'_>| {
        run.hop_index
            .iter()
            .map(|(w, l, o, _, _)| format!("{w}|{l}|{o}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&out_primary), keys(&out_l), "逐跳内容锚点发生漂移");

    // 行号平移只在 `wait_line` 上发生，且是「整体 −1」（`jstack -l` 多一行头部）。
    // 这里把它当作**事实**钉住，而不是当作定位手段：上一行的内容锚点才是查找键。
    let wait_lines = |run: &Run<'_>| -> Vec<u64> {
        let mut lines: Vec<u64> = run
            .hop_index
            .iter()
            .filter_map(|(_, _, _, wait, _)| wait.as_deref()?.strip_prefix("line:")?.parse().ok())
            .collect();
        lines.sort_unstable();
        lines
    };
    let primary_lines = wait_lines(&out_primary);
    let shifted = wait_lines(&out_l);
    assert_eq!(
        shifted,
        primary_lines
            .iter()
            .map(|line| line - 1)
            .collect::<Vec<_>>(),
        "GD-S07 的 `jstack -l` 件应当是主件行号整体 −1（golden `variants` 原话）"
    );

    // 同场景的第二次采样（同一进程）逐数相同 —— 这是「行号差 1 是真实的、
    // 不是笔误」的反面：同一采样臂的两次采样行号不变。
    let dump_2 = Dump::load(&gd_s07_dir().join("thread-dump-2.txt"));
    let out_2 = run(&dump_2, 1);
    assert_eq!(wait_lines(&out_2), primary_lines);
    assert_eq!(keys(&out_2), keys(&out_primary));
}

#[test]
fn ownable_section_absence_is_not_read_as_zero_holders() {
    // 计划 §Stage 4 护栏第 4 条 / P6 入口文档 R-31：`jcmd Thread.print` 不输出
    // ownable 段。GD-S07 的 `thread-dump.txt` 有该段（2 个持有者），把它整段删掉后
    // AQS 环必须消失并留下悬挂边，而不是「环还在、只是少了几条证据」。
    let path = gd_s07_dir().join("thread-dump.txt");
    let raw = std::fs::read_to_string(&path).expect("读不到 GD-S07 主件");
    let stripped = strip_ownable(&raw);
    let dump = Dump::from_text(&stripped);
    let out = run(&dump, 1);

    assert_eq!(
        dump.ownable_held_threads(),
        0,
        "删段后仍读到 ownable 持有者"
    );
    assert!(
        !dump.has_ownable_section(),
        "删段后仍认为 ownable 段存在 ⇒ ABSENT 与 0 无法区分"
    );
    assert!(
        out.cycles < 2,
        "ownable 段缺失后 AQS 环仍成立 ⇒ 持有者是从别处猜来的"
    );
    assert!(
        out.dangling >= 2,
        "缺失的持有者必须体现为悬挂边，实得 {}",
        out.dangling
    );
}

/// 删掉整个 `Locked ownable synchronizers:` 段（段头 + 条目），模拟 `jcmd` 臂。
fn strip_ownable(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_ownable = false;
    for line in raw.lines() {
        if line
            .trim_start()
            .starts_with("Locked ownable synchronizers:")
        {
            in_ownable = true;
            continue;
        }
        if in_ownable {
            let trimmed = line.trim_start();
            if trimmed.starts_with("- <0x") || trimmed.starts_with("- None") {
                continue;
            }
            in_ownable = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}
