//! 综合报告装订用例（**M5**，`jpa report generate` 的组合根）。
//!
//! # 这一层只装订，不分析
//!
//! 计划 M5 的关键决策是「读已落盘产物聚合，不重跑分析」（C 方案）。本服务的
//! 全部输入都是**已经落盘的报告产物**，做的事只有四件：
//!
//! 1. 分诊每个产物：它是某个域的 JSON（认 `kind`）还是已渲染的 Markdown 正文；
//! 2. 把 JSON 交给 [`crate::timeline_service::TimelineService`] 与
//!    [`crate::symptom_service::SymptomService`]——这两个 service 本身就是
//!    「读已分析 JSON、不跑分析」的（M3 / M2），复用它们而不是再写一套取数；
//! 3. 把 Markdown 正文按五段装订成 [`CompositeReport`]；
//! 4. 定退出码：段齐且无异常回执才 `SUCCESS`，缺段或有回执即 `PARTIAL_SUCCESS`。
//!
//! # 为什么吃 Markdown 而不是把 JSON 读回 DTO
//!
//! 产品 DTO 有 48 处 `&'static str` 字段（`jpa-report` 的 `model/*`），这类字段
//! **无法反序列化**回来（serde 只能把借用字符串活过输入生命周期，活不进
//! `'static`）。所以「读 JSON → 重建 DTO → 调域渲染器」这条路不成立，除非改契约。
//! 本层因此吃域渲染器**已经写出的正文**：`jpa report memory --format markdown
//! --out …` 跑一次，`report generate` 装订多次，判定与排版仍只有那 11 个渲染器做过。
//!
//! # 一个参数的两种形态
//!
//! `--hprof` / `--thread-dump` / `--lock` 沿用了计划里的参数名，吃的是**该域的报告产物**：
//! `.json` 走时间轴与症状嗅探（机器事实），`.md` 走正文装订（人读出口）。
//! 只给一种时，另一种对应的信息显式缺席，不静默少一段。
//!
//! 锁产物不再被当成「不属内存/线程两域」驳回（**D-现场 41**）：`jpa-lock-report` 的
//! `.json` 进时间轴的锁块与嗅探的 SN-05，`.md` 装进「线程与锁」那一段——综合报告
//! 的段名本来就写的是《线程与锁》，不另开第 12 个段。

use std::fs;
use std::path::{Path, PathBuf};

use jpa_kernel::{ExitCode, JpaError};
use jpa_report::composite::{
    CompositeReport, Recommendation, RecommendationSection, RenderedSection, TimelineSection,
};
use jpa_report::model::timeline::TimelinePoint;
use jpa_report::{ReportFormat, TimelineReportRenderer};
use serde_json::Value;

use crate::symptom_service::SymptomService;
use crate::timeline_service::{TimelineOptions, TimelineService};

/// 内存报告 JSON 的信封标签（与 `report/src/memory.rs` 同源）。
const MEMORY_KIND: &str = "jpa-memory-report";
/// 线程报告 JSON 的信封标签。
const THREAD_KIND: &str = "jpa-thread-report";
/// 锁报告 JSON 的信封标签（与 `report/src/lock.rs` 同源）。
const LOCK_KIND: &str = "jpa-lock-report";

/// 一份产物属于哪个域。只有三个取值，因此用枚举而不是布尔：原来的
/// `is_memory: bool` 在第三域进来后会把「不是内存」当成「就是线程」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Domain {
    Memory,
    Thread,
    Lock,
}

/// `report generate` 的入参：四组已落盘产物 + 可选的症状申报。
#[derive(Debug, Clone, Default)]
pub struct GenerateOptions {
    /// 内存域产物（`jpa report memory` 的 `.json` 或 `.md`）
    pub hprof: Vec<PathBuf>,
    /// 线程域产物（`jpa report thread` 的 `.json` 或 `.md`）
    pub thread_dump: Vec<PathBuf>,
    /// 锁域产物（`jpa report lock` 的 `.json` 或 `.md`）。正文与线程正文同装进
    /// 「线程与锁」段，JSON 则进时间轴的锁块与嗅探的锁域输入
    pub lock: Vec<PathBuf>,
    /// 根因域产物（`jpa report diagnosis --format markdown` 的正文）
    pub root_cause: Vec<PathBuf>,
    /// 症状申报；省略时走 M2 嗅探
    pub symptom: Option<String>,
}

/// 一次装订的结果。
#[derive(Debug, Clone)]
pub struct CompositeOutcome {
    /// 待渲染的装订产物
    pub report: CompositeReport,
    /// 退出码
    pub exit_code: ExitCode,
    /// 装订过程中的异常回执（读不出 / 参数与 kind 不一致 / 没嗅探成）
    pub disclosures: Vec<String>,
}

/// 综合报告装订的组合根。无状态：不接数据库、不接采集器、不跑分析。
#[derive(Debug, Default)]
pub struct CompositeService;

/// 一个已读入内存的产物。
struct Loaded {
    path: String,
    /// JSON 产物的 `kind`；Markdown 产物为 `None`
    kind: Option<String>,
    text: String,
    value: Option<Value>,
}

impl CompositeService {
    /// 构造（与 [`TimelineService`] 同形）。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// 装订一份综合报告。
    ///
    /// # Errors
    ///
    /// 四组产物全空时返回 `InvalidInput`（rc=2）——没有输入的「综合报告」
    /// 只会渲染出五行「本节数据未提供」，那不是答复而是空转。
    pub fn generate(&self, options: &GenerateOptions) -> Result<CompositeOutcome, JpaError> {
        if options.hprof.is_empty()
            && options.thread_dump.is_empty()
            && options.lock.is_empty()
            && options.root_cause.is_empty()
        {
            return Err(JpaError::invalid_input(concat!(
                "`report generate` 需要至少一个已落盘产物：`--hprof <产物>` / ",
                "`--thread-dump <产物>` / `--lock <产物>` / `--root-cause <产物>` 至少给一项。",
                "它不吃原始 .hprof / .txt，也不重跑分析——先跑 `jpa report memory --file x.hprof ",
                "--format json --out out/memory.json`（再配一份 --format markdown --out out/memory.md）",
                "与 `jpa report thread --file d.txt --format markdown --out out/thread.md`。",
            ))
            .with_operation("report.generate".to_string()));
        }

        let mut disclosures: Vec<String> = Vec::new();
        let mut memory_md: Vec<(String, String)> = Vec::new();
        let mut thread_md: Vec<(String, String)> = Vec::new();
        let mut root_cause_md: Vec<(String, String)> = Vec::new();
        let mut memory_json: Vec<PathBuf> = Vec::new();
        let mut thread_json: Vec<PathBuf> = Vec::new();
        let mut lock_json: Vec<PathBuf> = Vec::new();
        let mut json_values: Vec<(String, Value)> = Vec::new();

        for (flag, paths, home) in [
            ("--hprof", &options.hprof, Domain::Memory),
            ("--thread-dump", &options.thread_dump, Domain::Thread),
            ("--lock", &options.lock, Domain::Lock),
        ] {
            for path in paths {
                match load(path) {
                    Ok(loaded) => match (loaded.kind.as_deref(), loaded.value.as_ref()) {
                        // JSON 产物按 kind 路由，而不是按它被塞进哪个参数：
                        // 递错参数是常事，静默按参数走会让时间轴少一个点。
                        (Some(MEMORY_KIND), _) => {
                            route_kind(flag, MEMORY_KIND, home == Domain::Memory, &mut disclosures, path);
                            memory_json.push(path.clone());
                            if let Some(value) = loaded.value.as_ref() {
                                json_values.push((loaded.path.clone(), value.clone()));
                            }
                        }
                        (Some(THREAD_KIND), _) => {
                            route_kind(flag, THREAD_KIND, home == Domain::Thread, &mut disclosures, path);
                            thread_json.push(path.clone());
                            if let Some(value) = loaded.value.as_ref() {
                                json_values.push((loaded.path.clone(), value.clone()));
                            }
                        }
                        (Some(LOCK_KIND), _) => {
                            route_kind(flag, LOCK_KIND, home == Domain::Lock, &mut disclosures, path);
                            lock_json.push(path.clone());
                            if let Some(value) = loaded.value.as_ref() {
                                json_values.push((loaded.path.clone(), value.clone()));
                            }
                        }
                        (Some(other), _) => disclosures.push(format!(
                            "{}：这是 `{other}` 文档，不在时间轴与嗅探的取数范围（内存/线程/锁 三域之外），未纳入（{flag}）",
                            loaded.path
                        )),
                        (None, Some(_)) => disclosures.push(format!(
                            "{}：JSON 但缺 `kind`，无法判定是哪个域的产物，未纳入",
                            loaded.path
                        )),
                        (None, None) => match home {
                            Domain::Memory => memory_md.push((loaded.path, loaded.text)),
                            // 「线程与锁」是综合报告的同一个段（`report/src/composite.rs`
                            // 的段名如此）：锁的正文装在这里，不新开一段也不丢正文
                            Domain::Thread | Domain::Lock => {
                                thread_md.push((loaded.path, loaded.text));
                            }
                        },
                    },
                    Err(detail) => disclosures.push(detail),
                }
            }
        }
        for path in &options.root_cause {
            match load(path) {
                Ok(loaded) if loaded.value.is_none() => {
                    root_cause_md.push((loaded.path, loaded.text))
                }
                Ok(loaded) => disclosures.push(format!(
                    "{}：根因段只装订已渲染正文（`--format markdown --out …`），JSON 产物不重渲染",
                    loaded.path
                )),
                Err(detail) => disclosures.push(detail),
            }
        }

        // 1) 时间轴段：M3 那套取数，一个字段都不重算
        let timeline = build_timeline(&memory_json, &thread_json, &lock_json, &mut disclosures);

        // 2) 建议段：申报优先；未申报走 M2 嗅探；两者都无依据时段缺席
        let recommendations = build_recommendations(
            options,
            &json_paths(&memory_json, &thread_json, &lock_json),
            &json_values,
            timeline.is_none(),
            &mut disclosures,
        );

        let report = CompositeReport {
            timeline,
            thread: RenderedSection::new(thread_md),
            memory: RenderedSection::new(memory_md),
            root_cause: RenderedSection::new(root_cause_md),
            recommendations,
            // 回执同时进报告体：退出码只说「不完整」，这一列说「哪一份、为什么」
            disclosures: disclosures.clone(),
        };
        let complete = report.timeline.is_some()
            && report.thread.is_some()
            && report.memory.is_some()
            && report.root_cause.is_some()
            && report.recommendations.is_some();
        let exit_code = if complete && disclosures.is_empty() {
            ExitCode::Success
        } else {
            ExitCode::PartialSuccess
        };
        Ok(CompositeOutcome {
            report,
            exit_code,
            disclosures,
        })
    }
}

/// 读一个产物。读不出与「不是 JSON」是两句话，必须分开说。
fn load(path: &Path) -> Result<Loaded, String> {
    let text = fs::read_to_string(path).map_err(|err| {
        format!(
            "{}：读不出来（{err}）；装订层不会替它补一份",
            path.display()
        )
    })?;
    let value: Option<Value> = serde_json::from_str(text.trim()).ok();
    let kind = value
        .as_ref()
        .and_then(|item| item.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Loaded {
        path: path.display().to_string(),
        kind,
        text,
        value,
    })
}

/// 参数与 `kind` 不一致时点名（不静默按参数路由，也不静默按 kind 路由）。
fn route_kind(
    flag: &str,
    kind: &str,
    matches_flag: bool,
    disclosures: &mut Vec<String>,
    path: &Path,
) {
    if !matches_flag {
        disclosures.push(format!(
            "{}：这是 `{kind}` 文档，却被递给了 {flag}；已按 `kind` 归入它自己的域",
            path.display()
        ));
    }
}

/// 时间轴段：复用 [`TimelineService`]，正文复用 [`TimelineReportRenderer`]。
fn build_timeline(
    memory_json: &[PathBuf],
    thread_json: &[PathBuf],
    lock_json: &[PathBuf],
    disclosures: &mut Vec<String>,
) -> Option<TimelineSection> {
    if memory_json.is_empty() && thread_json.is_empty() && lock_json.is_empty() {
        disclosures.push(
            "时间轴段未产出：没有 JSON 产物可取数（`--format json` 的那一份才是机器事实源）"
                .to_string(),
        );
        return None;
    }
    let report = match TimelineService::new().aggregate(&TimelineOptions {
        memory: memory_json.to_vec(),
        thread: thread_json.to_vec(),
        lock: lock_json.to_vec(),
    }) {
        Ok(report) => report,
        Err(err) => {
            disclosures.push(format!("时间轴段未产出：{}", err.summary()));
            return None;
        }
    };
    let points: Vec<TimelinePoint> = report.points.clone();
    let body = TimelineReportRenderer::new(&report).render(ReportFormat::Markdown);
    Some(TimelineSection {
        ordering_basis: report.ordering_basis,
        points,
        // 装订层唯一做的事：把域渲染器的 H1 降成 H2，正文一个字不改
        body: jpa_report::composite::shift_headings(&body),
        notes: report.notes.clone(),
    })
}

/// 参与嗅探的 JSON 路径（内存 + 线程 + 锁三侧）。
fn json_paths(
    memory_json: &[PathBuf],
    thread_json: &[PathBuf],
    lock_json: &[PathBuf],
) -> Vec<PathBuf> {
    memory_json
        .iter()
        .chain(thread_json.iter())
        .chain(lock_json.iter())
        .cloned()
        .collect()
}

/// 建议段：全部字段来自上游，本层不新增结论。
#[allow(clippy::too_many_arguments)]
fn build_recommendations(
    options: &GenerateOptions,
    json_paths: &[PathBuf],
    json_values: &[(String, Value)],
    no_timeline: bool,
    disclosures: &mut Vec<String>,
) -> Option<RecommendationSection> {
    let mut items: Vec<Recommendation> = Vec::new();

    // (a) 口径 caveat 原样搬运——这些句子是 service 层写下的「缺什么」，
    //     装订层没有资格改写它们，也没有资格替它们下结论。
    for (path, value) in json_values {
        let Some(rows) = value.get("caveats").and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            let Some(text) = row.as_str() else { continue };
            items.push(Recommendation {
                text: text.to_string(),
                origin: format!("{path} · caveats"),
            });
        }
    }

    let (source, symptom_class) = match &options.symptom {
        Some(declared) => ("DECLARED", Some(declared.clone())),
        None => {
            if json_paths.is_empty() {
                disclosures.push("建议段未嗅探：没有 JSON 产物可作观测面".to_string());
                return if items.is_empty() {
                    None
                } else {
                    Some(RecommendationSection {
                        symptom_source: "NONE",
                        symptom_class: None,
                        items,
                    })
                };
            }
            match SymptomService::new().sniff_from_products(json_paths) {
                Ok(outcome) => {
                    for limitation in outcome.limitations() {
                        items.push(Recommendation {
                            origin: "symptom_sniffer · limitation".to_string(),
                            text: limitation,
                        });
                    }
                    for candidate in &outcome.candidates {
                        items.push(Recommendation {
                            text: format!(
                                "症状 {} 由规则 {} 命中（观测 {} vs 阈值 {}）",
                                candidate.characteristic.symptom.label(),
                                candidate.rules.join("、"),
                                candidate.observed,
                                candidate.threshold
                            ),
                            origin: format!(
                                "symptom_sniffer · {} · {}",
                                candidate.characteristic.symptom.label(),
                                candidate.sources.join("、")
                            ),
                        });
                    }
                    if outcome.candidates.is_empty() {
                        items.push(Recommendation {
                            text: concat!(
                                "嗅探未命中任何症状类。空缺只说明「本层从这些已分析产物里",
                                "没看见 §5.5 规则表的判据」，不说明没有症状——",
                                "确知症状请改用 `--symptom <类>` 申报。"
                            )
                            .to_string(),
                            origin: "symptom_sniffer · 无命中".to_string(),
                        });
                    }
                    (
                        "SNIFFED",
                        outcome
                            .primary()
                            .map(|c| c.characteristic.symptom.label().to_string()),
                    )
                }
                Err(err) => {
                    disclosures.push(format!("建议段未嗅探：{}", err.summary()));
                    ("NONE", None)
                }
            }
        }
    };

    if no_timeline {
        items.push(Recommendation {
            text: concat!(
                "本报告的采集时间轴缺席：只给了 Markdown 产物。要排时间轴，",
                "把同一份分析的 `--format json --out …` 产物一起递进来。"
            )
            .to_string(),
            origin: "report.generate · 装订回执".to_string(),
        });
    }
    if items.is_empty() {
        return None;
    }
    Some(RecommendationSection {
        symptom_source: source,
        symptom_class,
        items,
    })
}

/// 锁产物的最小形状（字段名与 `report/src/lock.rs` 的 v2 信封逐字对应）。
#[cfg(test)]
fn lock_json() -> String {
    r#"{"kind":"jpa-lock-report","schema_version":2,"source_file":"td.txt",
"snapshot_count":2,
"contention":{"records":16,"hotspots":[{"lock":"a","distinct_waiters":3}]},
"graph":{"lock_count":18}}"#
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 写一份产物到临时目录，返回路径。
    fn artifact(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        let mut file = fs::File::create(&path).expect("产物可写");
        file.write_all(content.as_bytes()).expect("UTF-8 落盘");
        path
    }

    fn memory_json(ts: u64, caveat: &str) -> String {
        // 字段形状必须是 `TimelineService::read_memory` 认得的那一套（file /
        // graph.node_count / dominator 两个读数），否则时间轴拿不到点，
        // 本用例就会退化成「只测了回执」而不是「测了取数」。
        format!(
            r#"{{"kind":"jpa-memory-report","schema_version":5,"file":"a.hprof",
"header_timestamp_ms":{ts},"graph":{{"node_count":100}},
"dominator":{{"unreachable_nodes":10,"super_root_retained":999}},
"top_classes":[{{"class_name":"com.foo.Session","instance_count":9616,"retained_by_idom":4096}}],
"caveats":["{caveat}"],"leak_candidates":[]}}"#
        )
    }

    #[test]
    fn a_markdown_only_input_still_stitches_and_says_what_is_absent() {
        let dir = tempfile::tempdir().expect("临时目录");
        let md = artifact(
            dir.path(),
            "memory.md",
            "# JPA 内存分析报告\n\n## 泄漏候选\n\n- 无\n",
        );
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                hprof: vec![md],
                ..GenerateOptions::default()
            })
            .expect("一份产物就能装订");
        assert_eq!(outcome.exit_code, ExitCode::PartialSuccess);
        let text = outcome.report.markdown();
        assert!(text.contains("## 泄漏候选"), "正文进来了：{text}");
        assert_eq!(
            text.matches(jpa_report::composite::ABSENT_SECTION_LINE)
                .count(),
            4,
            "缺的四段都要说话：{text}"
        );
        // 装订层把正文里的 H1 降级，整份文档只剩自己的 H1
        assert!(!text.contains("\n# "), "除首行外不得再有 H1：{text}");
    }

    #[test]
    fn json_products_feed_the_timeline_without_re_running_analysis() {
        let dir = tempfile::tempdir().expect("临时目录");
        let json = artifact(
            dir.path(),
            "memory.json",
            &memory_json(1_767_225_600_000, "口径 A"),
        );
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                hprof: vec![json],
                ..GenerateOptions::default()
            })
            .expect("JSON 可装订");
        let section = outcome.report.timeline.expect("时间轴段在场");
        assert_eq!(section.points.len(), 1);
        assert_eq!(section.ordering_basis, "HEADER_TIMESTAMP");
        let recommendations = outcome.report.recommendations.expect("建议段在场");
        assert_eq!(recommendations.symptom_source, "SNIFFED");
        assert!(
            recommendations
                .items
                .iter()
                .any(|item| item.text == "口径 A" && item.origin.ends_with("caveats")),
            "caveat 必须原样搬运：{:?}",
            recommendations.items
        );
    }

    /// 锁产物进装订（**D-现场 41**）：`--lock` 的 JSON 给时间轴补一个 LOCK 点并让嗅探
    /// 拿得上锁域观测（SN-05），`.md` 装进「线程与锁」段——不再落进「不属两域」那条回执。
    #[test]
    fn a_lock_product_reaches_the_timeline_and_the_thread_lock_section() {
        let dir = tempfile::tempdir().expect("临时目录");
        let json = artifact(dir.path(), "lock.json", &lock_json());
        let md = artifact(
            dir.path(),
            "lock.md",
            "# JPA 锁分析报告\n\n## 免责声明\n\n- 单次快照不能证明持续锁竞争\n",
        );
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                lock: vec![json, md],
                ..GenerateOptions::default()
            })
            .expect("锁产物可装订");
        let section = outcome.report.timeline.as_ref().expect("时间轴段在场");
        let domains: Vec<&str> = section.points.iter().map(|p| p.domain).collect();
        assert_eq!(
            domains,
            vec!["LOCK"],
            "锁点自成一项，不被当成内存/线程的错配输入"
        );
        assert_eq!(section.points[0].lock_count, Some(18));
        assert_eq!(section.points[0].contention_records, Some(16));
        assert_eq!(section.points[0].max_distinct_waiters, Some(3));
        // 锁正文落进「线程与锁」那一段，而不是被静默丢弃
        let stitched = outcome.report.thread.as_ref().expect("线程与锁段在场");
        assert!(
            stitched
                .artifacts
                .iter()
                .any(|path| path.ends_with("lock.md")),
            "锁正文没被装订：{:?}",
            stitched.artifacts
        );
        assert!(outcome
            .report
            .markdown()
            .contains("单次快照不能证明持续锁竞争"));
        assert!(
            !outcome
                .disclosures
                .iter()
                .any(|row| row.contains("未纳入") || row.contains("归入它自己的域")),
            "给对了参数就不该有回执：{:?}",
            outcome.disclosures
        );
    }

    #[test]
    fn a_wrong_kind_is_named_instead_of_silently_dropped() {
        let dir = tempfile::tempdir().expect("临时目录");
        let json = artifact(
            dir.path(),
            "gc.json",
            r#"{"kind":"jpa-gc-report","schema_version":2}"#,
        );
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                hprof: vec![json],
                ..GenerateOptions::default()
            })
            .expect("装订仍要出报告");
        assert!(
            outcome
                .disclosures
                .iter()
                .any(|row| row.contains("jpa-gc-report") && row.contains("--hprof")),
            "递错域必须点名：{:?}",
            outcome.disclosures
        );
        // 一个内存/线程 JSON 都没读到 ⇒ 时间轴段缺席（而不是排出一份空轴）
        assert!(outcome.report.timeline.is_none());
        // 回执不能只留在退出码里：报告体自带同一列
        assert_eq!(outcome.report.disclosures, outcome.disclosures);
        assert!(outcome.report.markdown().contains("## 装订回执"));
    }

    #[test]
    fn a_flag_kind_mismatch_is_routed_by_kind_and_disclosed() {
        let dir = tempfile::tempdir().expect("临时目录");
        let json = artifact(dir.path(), "memory.json", &memory_json(0, "口径 B"));
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                thread_dump: vec![json],
                ..GenerateOptions::default()
            })
            .expect("装订不因为递错参数而失败");
        assert!(outcome.report.timeline.is_some(), "kind 优先于参数名");
        assert!(
            outcome
                .disclosures
                .iter()
                .any(|row| row.contains("--thread-dump") && row.contains("归入它自己的域")),
            "{:?}",
            outcome.disclosures
        );
    }

    #[test]
    fn declared_symptom_skips_the_sniffer() {
        let dir = tempfile::tempdir().expect("临时目录");
        let json = artifact(dir.path(), "memory.json", &memory_json(0, "口径 C"));
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                hprof: vec![json],
                symptom: Some("GC_PRESSURE".to_string()),
                ..GenerateOptions::default()
            })
            .expect("申报档装订");
        let section = outcome.report.recommendations.expect("建议段在场");
        assert_eq!(section.symptom_source, "DECLARED");
        assert_eq!(section.symptom_class.as_deref(), Some("GC_PRESSURE"));
        assert!(
            !section
                .items
                .iter()
                .any(|item| item.origin.starts_with("symptom_sniffer")),
            "申报档不得混进嗅探结论：{:?}",
            section.items
        );
    }

    #[test]
    fn no_input_at_all_is_a_usage_error_not_an_empty_document() {
        let error = CompositeService::new()
            .generate(&GenerateOptions::default())
            .expect_err("空输入必须报错");
        assert_eq!(error.exit_code(), ExitCode::UsageError);
        assert!(
            error.summary().contains("--hprof"),
            "空输入的话术必须给出产出命令：{}",
            error.summary()
        );
    }

    #[test]
    fn an_unreadable_artifact_is_a_receipt_and_not_a_crash() {
        let dir = tempfile::tempdir().expect("临时目录");
        let outcome = CompositeService::new()
            .generate(&GenerateOptions {
                hprof: vec![dir.path().join("missing.md")],
                ..GenerateOptions::default()
            })
            .expect("读不出也要出一份诚实的报告");
        assert!(outcome
            .disclosures
            .iter()
            .any(|row| row.contains("读不出来")));
        assert!(outcome.report.memory.is_none());
    }
}
