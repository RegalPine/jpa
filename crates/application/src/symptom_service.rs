//! 症状嗅探的取数层（**M2**，痛点 12；`jpa root-cause analyze --sniff-symptom` 的前置）。
//!
//! # 分工：判定在引擎，取数在这里
//!
//! 计划 M2 字面写的是 `sniff(memory: Option<&MemoryReport>, …)`。那三个类型住
//! `jpa-report`，而 `jpa-report` 在 `analysis-*` **之上** —— `analysis-root-cause` 的
//! 依赖面只有 kernel + domain + serde，架构守护
//! `analysis_crates_do_not_reach_each_other_or_the_parser_layer` 连 dev-dependency
//! 一起拦。因此本层承担「把三份已分析报告折成中性观测面」这一件事，规则表与阈值
//! 全部留在 [`jpa_analysis_root_cause::symptom_sniffer`]：
//!
//! - **判定住 analysis 层**：哪些读数算命中、命中到什么症状、压不压档 —— 可逐行审计；
//! - **取数住 application**：读 JSON、认 `kind`、把 `Vec<(String, usize)>` 递过去 —— 无判断。
//!
//! 把折计数下放到本层会得到一个「application 算好比例、analysis 只比大小」的形状，
//! 那样分子/分母的定义散在两个 crate 里，改哪一边都不报错 —— 与
//! [`crate::timeline_service`] 立下的同一分工相冲。
//!
//! # 吃的是已分析 JSON，不是原始 dump
//!
//! 与 M3 同一条理由：现场那份 1086 MiB 的 HPROF 单份流水线是 836 s 量级，嗅探一个
//! 症状不该重跑一遍分析。本层只 `fs::read_to_string` + 投影面反序列化，**不**建图、
//! **不**调 `MemoryService::analyze`。用户递 `.hprof` / `.txt` 时得到的是一句
//! 「这不是已分析 JSON」的 rc=2，而不是一次静默的完整分析。
//!
//! # 同域给多份时用最后一份
//!
//! 观测面与报告是 1:1 的，不存在「把三份内存报告的读数平均一下」这种读数 —— 那会
//! 造出一个任何一份产物里都不存在的数字。因此同域多份时按**命令行最后一份**判定，
//! 并在回执里把前面几份标成 `used = false` 写明原因。跨份的走势聚合是
//! [`crate::timeline_service`] 的活，它的产物再被这里读。

use std::fs;
use std::path::{Path, PathBuf};

use jpa_analysis_root_cause::symptom_sniffer::{
    self, LockObservations, MemoryObservations, SniffedSymptom, ThreadCpuRow, ThreadObservations,
};
use jpa_kernel::JpaError;
use serde::Deserialize;

/// 内存侧报告 JSON 的信封标签（与 `jpa report memory` 写出的 `kind` 同串）。
const MEMORY_KIND: &str = "jpa-memory-report";
/// 线程侧报告 JSON 的信封标签。
const THREAD_KIND: &str = "jpa-thread-report";
/// 锁侧报告 JSON 的信封标签。
const LOCK_KIND: &str = "jpa-lock-report";

/// 一份输入的处置回执。
#[derive(Debug, Clone)]
pub struct SniffInput {
    /// 命令行里给的形态（原样回显，不 canonicalize）。
    pub path: String,
    /// 认出来的域（`MEMORY` / `THREAD` / `LOCK` / `UNKNOWN`）。
    pub domain: &'static str,
    /// 读得出来且字段齐备。
    pub ok: bool,
    /// 折好的面是否真的参与了判定。
    pub used: bool,
    /// 人读说明（`已纳入` / `缺该字段` / `这不是…JSON`）。
    pub detail: String,
}

/// 一次嗅探的完整结果：读了什么、折出什么、命中什么。
#[derive(Debug, Clone)]
pub struct SniffOutcome {
    /// 逐份回执（按命令行顺序）。
    pub inputs: Vec<SniffInput>,
    /// 参与判定的内存面。
    pub memory: Option<MemoryObservations>,
    /// 参与判定的线程面。
    pub thread: Option<ThreadObservations>,
    /// 参与判定的锁面。
    pub lock: Option<LockObservations>,
    /// 命中候选（[`symptom_sniffer::sniff`] 的原样输出，已排序）。
    pub candidates: Vec<SniffedSymptom>,
}

impl SniffOutcome {
    /// 排在首位的候选（超阈幅度与规则数共同决定，见 `sniff` 的排序纪律）。
    #[must_use]
    pub fn primary(&self) -> Option<&SniffedSymptom> {
        self.candidates.first()
    }

    /// 参与判定的产物文件名（去重升序，进 `limitations` 的「从哪些文件推断」）。
    #[must_use]
    pub fn used_sources(&self) -> Vec<String> {
        let mut names: Vec<String> = [
            self.memory.as_ref().map(|face| face.source.clone()),
            self.thread.as_ref().map(|face| face.source.clone()),
            self.lock.as_ref().map(|face| face.source.clone()),
        ]
        .into_iter()
        .flatten()
        .filter(|name| !name.is_empty())
        .collect();
        names.sort();
        names.dedup();
        names
    }

    /// 每一条候选的 Limitations 语句（计划 M2 逐字要求：说明「非用户申报」）。
    #[must_use]
    pub fn limitations(&self) -> Vec<String> {
        self.candidates
            .iter()
            .map(SniffedSymptom::limitation)
            .collect()
    }
}

/// 嗅探取数的组合根。无状态：不接数据库、不接采集器、不跑分析。
#[derive(Debug, Default)]
pub struct SymptomService;

impl SymptomService {
    /// 构造（与 [`crate::timeline_service::TimelineService`] 同形）。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// 读若干份已分析 JSON，折成三面观测并跑一次嗅探。
    ///
    /// 单份读不出**不是**错误：它进回执并被跳过，剩下的面照常判定（只喂线程报告
    /// 就只能嗅出线程形态的症状类，这是事实而不是缺陷）。全部读不出才是 `rc=2`。
    ///
    /// 命中为空也**不是**错误 —— 返回的 [`SniffOutcome::candidates`] 是空 `Vec`，
    /// 由调用方（[`crate::diagnosis_service`]）决定退 `rc=2` 并给出「请用
    /// `--symptom` 或先跑 memory/thread analyze」的话术。本层不放宽阈值来凑一条。
    ///
    /// # Errors
    ///
    /// 路径列表为空、或一份都没读出来时返回 `InvalidInput`（rc=2）。
    pub fn sniff_from_products(&self, paths: &[PathBuf]) -> Result<SniffOutcome, JpaError> {
        if paths.is_empty() {
            return Err(JpaError::invalid_input(concat!(
                "`--sniff-symptom` 需要至少一个 `--sniff-input <已分析 JSON>`：",
                "本选项不吃原始 .hprof / .txt，分析是 `jpa memory analyze` 与 ",
                "`jpa thread analyze` 的活。",
            ))
            .with_operation("symptom.sniff")
            .with_module("jpa-application"));
        }

        let mut memory: Option<MemoryObservations> = None;
        let mut thread: Option<ThreadObservations> = None;
        let mut lock: Option<LockObservations> = None;
        let mut inputs: Vec<SniffInput> = Vec::with_capacity(paths.len());

        for path in paths {
            let text = match fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    inputs.push(SniffInput {
                        path: path.display().to_string(),
                        domain: "UNKNOWN",
                        ok: false,
                        used: false,
                        detail: format!(
                            "读不到该文件：{error}（本选项只吃已分析 JSON，不吃原始 .hprof / .txt）"
                        ),
                    });
                    continue;
                }
            };
            // 先只认信封头：直接去解投影面时 `missing field …` 会把真正的原因
            // （用户递错了域，`kind = jpa-gc-report`）顶掉。
            let head: Envelope = match serde_json::from_str(&text) {
                Ok(head) => head,
                Err(error) => {
                    inputs.push(SniffInput {
                        path: path.display().to_string(),
                        domain: "UNKNOWN",
                        ok: false,
                        used: false,
                        detail: format!("不是 JSON 文档：{error}"),
                    });
                    continue;
                }
            };
            let (domain, slot_ok) = match head.kind.as_deref() {
                Some(MEMORY_KIND) | None => ("MEMORY", fold_memory(path, &text, &mut memory)),
                Some(THREAD_KIND) => ("THREAD", fold_thread(path, &text, &mut thread)),
                Some(LOCK_KIND) => ("LOCK", fold_lock(path, &text, &mut lock)),
                Some(other) => (
                    "UNKNOWN",
                    Err(format!(
                        "这不是可嗅探的报告（kind = {other}）：可用的是 `jpa report \
                         memory|thread|lock --format json` 的产物"
                    )),
                ),
            };
            match slot_ok {
                Ok(detail) => inputs.push(SniffInput {
                    path: path.display().to_string(),
                    domain,
                    ok: true,
                    // 占位：同域后面还有一份时本份会被顶掉，最后统一回填
                    used: true,
                    detail,
                }),
                Err(detail) => inputs.push(SniffInput {
                    path: path.display().to_string(),
                    domain,
                    ok: false,
                    used: false,
                    detail,
                }),
            }
        }

        // 同域多份：判定只用最后一份，前面的回执必须显式说明它没参与，
        // 否则「三份内存报告只嗅出一个症状」看起来像三份都算过。
        mark_shadowed(&mut inputs);
        if inputs.iter().all(|row| !row.used) {
            let listed = inputs
                .iter()
                .map(|row| format!("{}：{}", row.path, row.detail))
                .collect::<Vec<_>>()
                .join("\n  ");
            return Err(JpaError::invalid_input(format!(
                "`--sniff-symptom` 一份可用产物都没读出来：\n  {listed}"
            ))
            .with_operation("symptom.sniff")
            .with_module("jpa-application"));
        }

        let candidates = symptom_sniffer::sniff(memory.as_ref(), thread.as_ref(), lock.as_ref());
        Ok(SniffOutcome {
            inputs,
            memory,
            thread,
            lock,
            candidates,
        })
    }
}

/// 把「同域被后面一份顶掉」的回执改成 `used = false` 并写明原因。
fn mark_shadowed(inputs: &mut [SniffInput]) {
    for domain in ["MEMORY", "THREAD", "LOCK"] {
        let used_indexes: Vec<usize> = inputs
            .iter()
            .enumerate()
            .filter(|(_, row)| row.ok && row.domain == domain)
            .map(|(index, _)| index)
            .collect();
        if used_indexes.len() <= 1 {
            continue;
        }
        let last = *used_indexes.last().unwrap_or(&usize::MAX);
        let winner = inputs[last].path.clone();
        for index in used_indexes.iter().take(used_indexes.len() - 1) {
            let row = &mut inputs[*index];
            row.used = false;
            row.detail = format!(
                "未参与判定：同域后面还有一份（{winner}），观测面与报告是 1:1 的，\
                 跨份聚合请先跑 `jpa report timeline`"
            );
        }
    }
}

/// 信封头。
#[derive(Debug, Deserialize)]
struct Envelope {
    #[serde(default)]
    kind: Option<String>,
}

/// 内存报告里嗅探要用的读数（投影面，字段名与 JSON 契约逐字对应）。
///
/// 刻意不 import `jpa-report` 的 DTO 反序列化：本层要吃的正是「已落盘的旧版 JSON」，
/// 旧版没有 `cross_dump_trend`，按 DTO 硬解会把现场那批产物全判成读不出。
#[derive(Debug, Deserialize)]
struct MemoryDoc {
    file: String,
    graph: MemoryGraph,
    dominator: MemoryDominator,
    #[serde(default)]
    top_classes: Vec<MemoryClassRow>,
    #[serde(default)]
    leak_candidates: Vec<MemoryCandidateRow>,
}

#[derive(Debug, Deserialize)]
struct MemoryGraph {
    node_count: u64,
}

#[derive(Debug, Deserialize)]
struct MemoryDominator {
    unreachable_nodes: u64,
    super_root_retained: u64,
}

#[derive(Debug, Deserialize)]
struct MemoryClassRow {
    #[serde(default)]
    class_name: Option<String>,
    #[serde(default)]
    retained_by_idom: u64,
}

#[derive(Debug, Deserialize)]
struct MemoryCandidateRow {
    #[serde(default)]
    cross_dump_trend: Option<String>,
}

/// 线程报告里嗅探要用的读数。
#[derive(Debug, Deserialize)]
struct ThreadDoc {
    source: ThreadSource,
    lifecycle: ThreadLifecycle,
    #[serde(default)]
    stack_observation: Option<ThreadStack>,
}

#[derive(Debug, Deserialize)]
struct ThreadSource {
    file: String,
}

#[derive(Debug, Deserialize)]
struct ThreadLifecycle {
    #[serde(default)]
    state_counts: Vec<(String, usize)>,
    #[serde(default)]
    threads: Option<Vec<ThreadTimingRow>>,
    #[serde(default)]
    threads_are_top_n: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ThreadTimingRow {
    name: String,
    #[serde(default)]
    cpu_time_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct ThreadStack {
    #[serde(default)]
    wait_buckets: Vec<(String, usize)>,
    #[serde(default)]
    components: Vec<(String, usize)>,
}

/// 锁报告里嗅探要用的读数。
#[derive(Debug, Deserialize)]
struct LockDoc {
    source_file: String,
    contention: LockContention,
    graph: LockGraph,
}

#[derive(Debug, Deserialize)]
struct LockContention {
    #[serde(default)]
    hotspots: Vec<LockHotspot>,
}

#[derive(Debug, Deserialize)]
struct LockHotspot {
    #[serde(default)]
    distinct_waiters: usize,
}

#[derive(Debug, Deserialize)]
struct LockGraph {
    #[serde(default)]
    lock_count: usize,
}

/// `MONOTONIC_INCREASING` 的字面串（与 `CrossDumpTrend::label()` 同串）。
///
/// 写常量而不引类型：`JPA-09-003 §5.3` 的禁令在 application 层不存在（本层可以
/// 同时看见两个 crate），但 `jpa-analysis-memory::timeline::CrossDumpTrend` 的
/// `label()` 是 `pub fn` 而非 `const fn`，拿不进 `const`；这里做一次大小写不敏感
/// 比对即可，真正钉住标签的是 `app-cli` 的端到端用例。
const TREND_INCREASING: &str = "MONOTONIC_INCREASING";

fn fold_memory(
    path: &Path,
    text: &str,
    slot: &mut Option<MemoryObservations>,
) -> Result<String, String> {
    let doc: MemoryDoc = body(text)?;
    let top = doc.top_classes.first();
    let candidates_increasing = doc
        .leak_candidates
        .iter()
        .filter(|row| {
            row.cross_dump_trend
                .as_deref()
                .is_some_and(|trend| trend.eq_ignore_ascii_case(TREND_INCREASING))
        })
        .count();
    let detail = format!(
        "已纳入：来源 {}；直方图 {} 档 / 候选 {} 条（其中走势上升 {} 条）",
        doc.file,
        doc.top_classes.len(),
        doc.leak_candidates.len(),
        candidates_increasing
    );
    *slot = Some(MemoryObservations {
        source: path.display().to_string(),
        graph_nodes: doc.graph.node_count,
        unreachable_nodes: doc.dominator.unreachable_nodes,
        reachable_retained_bytes: doc.dominator.super_root_retained,
        // 类名原样带出，不做 `.` → `/` 改写：basis 里要能在原 JSON 里 grep 到同一串
        top_class: top.and_then(|row| row.class_name.clone()),
        top_class_retained_bytes: top.map_or(0, |row| row.retained_by_idom),
        candidate_count: doc.leak_candidates.len(),
        candidates_increasing,
    });
    Ok(detail)
}

fn fold_thread(
    path: &Path,
    text: &str,
    slot: &mut Option<ThreadObservations>,
) -> Result<String, String> {
    let doc: ThreadDoc = body(text)?;
    let thread_count: usize = doc
        .lifecycle
        .state_counts
        .iter()
        .map(|(_, count)| count)
        .sum();
    let timing_rows = doc.lifecycle.threads.unwrap_or_default();
    let cpu_rows: Vec<ThreadCpuRow> = timing_rows
        .iter()
        .filter_map(|row| {
            row.cpu_time_ms.map(|cpu_ms| ThreadCpuRow {
                name: row.name.clone(),
                cpu_ms,
            })
        })
        .collect();
    // `threads_are_top_n = Some(true)` ⇒ 逐线程表被 50 行上限截过，
    // 拿它的和当分母就是「用部分集合算全量占比」，两个 cpu 指标整体不给值。
    let complete = doc.lifecycle.threads_are_top_n != Some(true);
    let stack = doc.stack_observation.unwrap_or_default();
    let detail = format!(
        "已纳入：来源 {}；状态分布 {} 档 / 共 {thread_count} 条线程；\
         等待桶 {} 项 / 组件 {} 项；cpu 行 {} 条（{}）",
        doc.source.file,
        doc.lifecycle.state_counts.len(),
        stack.wait_buckets.len(),
        stack.components.len(),
        cpu_rows.len(),
        if complete {
            "未截断"
        } else {
            "Top-N 截断，cpu 类指标跳过"
        },
    );
    *slot = Some(ThreadObservations {
        source: path.display().to_string(),
        thread_count,
        state_counts: doc.lifecycle.state_counts,
        wait_bucket_counts: stack.wait_buckets,
        component_counts: stack.components,
        cpu_rows,
        cpu_rows_are_complete: complete,
    });
    Ok(detail)
}

fn fold_lock(
    path: &Path,
    text: &str,
    slot: &mut Option<LockObservations>,
) -> Result<String, String> {
    let doc: LockDoc = body(text)?;
    let contended_locks = doc
        .contention
        .hotspots
        .iter()
        .filter(|row| row.distinct_waiters >= 2)
        .count();
    let detail = format!(
        "已纳入：来源 {}；锁 {} 把，其中热点里等待者 ≥2 的 {} 把",
        doc.source_file, doc.graph.lock_count, contended_locks
    );
    *slot = Some(LockObservations {
        source: path.display().to_string(),
        lock_count: doc.graph.lock_count,
        contended_locks,
    });
    Ok(detail)
}

/// 解嗅探需要的字段（旧版 JSON 缺 `stack_observation` / `cross_dump_trend` 仍可嗅探）。
fn body<T>(text: &str) -> Result<T, String>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_str(text).map_err(|err| format!("缺少嗅探要用的报告字段：{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).expect("临时目录可写");
        path
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("jpa-symptom-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("临时目录可建");
        dir
    }

    const MEMORY_JSON: &str = r#"{
      "kind": "jpa-memory-report", "schema_version": 4, "file": "a.hprof",
      "graph": {"node_count": 1000000},
      "dominator": {"unreachable_nodes": 200000, "super_root_retained": 1000000000},
      "top_classes": [{"class_name": "com.synth.Session", "instance_count": 9616,
                       "retained_by_idom": 400000000}],
      "leak_candidates": [{"heuristic": "H1", "retained_bytes": 1, "cross_dump_trend": "MONOTONIC_INCREASING"},
                          {"heuristic": "H3", "retained_bytes": 1, "cross_dump_trend": "SINGLE_DUMP"}]
    }"#;

    const THREAD_JSON: &str = r#"{
      "kind": "jpa-thread-report", "schema_version": 2,
      "source": {"file": "d.txt", "thread_blocks": 500, "distinct_threads": 500, "snapshot_count": 1},
      "lifecycle": {
        "state_counts": [["BLOCKED", 100], ["RUNNABLE", 200], ["WAITING", 200]],
        "threads": [{"name": "GC Thread#0", "state": "RUNNABLE", "cpu_time_ms": 600,
                     "elapsed_ms": 900, "source": "OBSERVED"},
                    {"name": "exec-1", "state": "RUNNABLE", "cpu_time_ms": 5000,
                     "elapsed_ms": 900, "source": "OBSERVED"}],
        "threads_are_top_n": false, "threads_with_counters": 500
      },
      "stack_observation": {
        "scanned_threads": 500, "scanned_frames": 12000,
        "wait_buckets": [["SOCKET_READ", 120], ["BLOCKING_QUEUE_TAKE", 80], ["PARK", 150]],
        "components": [["Lettuce", 50], ["OkHttp", 40], ["Jackson", 90]],
        "co_occurrence_threads": 40, "observations": [], "truncated": false,
        "pool_pattern_hits": 300, "extra_pool_prefixes": [], "note": "n"
      }
    }"#;

    #[test]
    fn a_memory_product_yields_a_retention_candidate_with_its_readout() {
        let dir = temp_dir("mem");
        let path = write(&dir, "mem.json", MEMORY_JSON);
        let outcome = SymptomService::new()
            .sniff_from_products(&[path])
            .expect("一份内存报告足够嗅探");
        let hit = outcome.primary().expect("可达 80% + 首类 40% 必须命中保留");
        assert_eq!(hit.characteristic.symptom.label(), "MEMORY_RETENTION");
        assert_eq!(outcome.memory.as_ref().expect("面在").candidate_count, 2);
        assert_eq!(
            outcome.memory.as_ref().expect("面在").candidates_increasing,
            1,
            "只有 MONOTONIC_INCREASING 计入上升数"
        );
        assert!(outcome.inputs.iter().all(|row| row.ok && row.used));
        assert!(outcome.limitations()[0].contains("非用户申报"));
    }

    #[test]
    fn a_top_n_truncated_timing_table_skips_the_cpu_metrics() {
        let dir = temp_dir("topn");
        let truncated = THREAD_JSON.replace(
            "\"threads_are_top_n\": false",
            "\"threads_are_top_n\": true",
        );
        let path = write(&dir, "thr.json", &truncated);
        let outcome = SymptomService::new()
            .sniff_from_products(&[path])
            .expect("线程报告可读");
        assert!(!outcome.thread.as_ref().expect("面在").cpu_rows_are_complete);
        let metrics: Vec<&'static str> = outcome
            .candidates
            .iter()
            .map(|hit| hit.metric.label())
            .collect();
        assert!(
            !metrics.contains(&"INTERNAL_CPU_SHARE") && !metrics.contains(&"BUSIEST_CPU_SHARE"),
            "逐线程表被截过时 cpu 类指标不得参与判定：{metrics:?}"
        );
        // 非 cpu 的线程指标照常：状态分布与等待桶是全量口径。
        assert!(metrics.contains(&"BLOCKED_SHARE"));
    }

    #[test]
    fn a_wrong_domain_is_named_as_such_instead_of_a_missing_field() {
        let dir = temp_dir("kind");
        let path = write(
            &dir,
            "gc.json",
            r#"{"kind": "jpa-gc-report", "schema_version": 1, "file": "a.jfr"}"#,
        );
        let err = SymptomService::new()
            .sniff_from_products(&[path])
            .expect_err("一个都没读出来必须报错");
        let text = format!("{err:?}");
        assert!(
            text.contains("kind = jpa-gc-report"),
            "真正的原因（递错了域）不能被 `missing field` 顶掉：{text}"
        );
    }

    #[test]
    fn only_the_last_report_of_a_domain_participates_and_the_receipt_says_so() {
        let dir = temp_dir("same-domain");
        let first = write(&dir, "mem-1.json", MEMORY_JSON);
        let mut quiet = MEMORY_JSON.to_string();
        quiet = quiet.replace(
            "\"unreachable_nodes\": 200000",
            "\"unreachable_nodes\": 999000",
        );
        let second = write(&dir, "mem-2.json", &quiet);
        let outcome = SymptomService::new()
            .sniff_from_products(&[first, second])
            .expect("两份内存报告可读");
        assert_eq!(
            outcome.memory.as_ref().expect("面在").unreachable_nodes,
            999_000,
            "同域必须按最后一份判定"
        );
        assert!(!outcome.inputs[0].used);
        assert!(outcome.inputs[0].detail.contains("同域后面还有一份"));
        assert!(outcome.inputs[1].used);
        // 第一份的可达占比是 80%（过 SN-02 的 60% 阈值），第二份只有 0.1%；
        // 首类占比与上升候选数在两份里相同。因此「SN-02 不在命中里」能唯一地证明
        // 判定吃的是最后一份的读数，而不是任何一份都能过的弱断言。
        let rules: Vec<&str> = outcome
            .candidates
            .iter()
            .flat_map(|hit| hit.rules.iter().copied())
            .collect();
        assert!(
            rules.contains(&"SN-01") && rules.contains(&"SN-03"),
            "两份都过线的规则必须仍命中：{rules:?}"
        );
        assert!(
            !rules.contains(&"SN-02"),
            "SN-02 只有第一份会命中，它出现在结果里 = 用了被顶掉的那份：{rules:?}"
        );
        assert!(outcome
            .candidates
            .iter()
            .all(|hit| hit.sources == vec![outcome.inputs[1].path.clone()]));
    }

    #[test]
    fn an_empty_input_list_is_a_usage_error_not_a_silent_no_op() {
        let err = SymptomService::new()
            .sniff_from_products(&[])
            .expect_err("空输入必须报错");
        assert!(format!("{err:?}").contains("--sniff-input"));
    }
}
