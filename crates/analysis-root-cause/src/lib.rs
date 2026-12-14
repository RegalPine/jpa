//! `jpa-analysis-root-cause` —— 性能根因分析引擎（JPA-04-012 根因分析引擎规范 §4~§23）。
//!
//! ## 本 crate 的第一条纪律：不依赖 `jpa-analysis-anomaly`
//!
//! `JPA-09-003 §5.3` 禁 Analysis A → Analysis B。P8 是这条禁令第一次真正有压力的地方：
//! 根因引擎的输入（异常、基线、指纹）恰好是另一个新 crate 的输出。裁定见 P8 入口文档
//! **C2** —— 异常侧的 `PerformanceAnomaly` / `AnomalyCandidate` / `Baseline` /
//! `ThresholdPolicy` **落 [`jpa_domain::anomaly`]**，本 crate 只读 domain。
//! 于是「A 调用 B」在类型层面无处可写：本 crate 的依赖图里没有 `jpa-analysis-anomaly`，
//! 而架构守护的 `analysis_crates_do_not_reach_each_other_or_the_parser_layer`
//! 已把两个新包同时纳入遍历列表（Stage 1 接线），使该规则对本轮不再恒真。
//!
//! ## §22.1 模块树 → 本 crate 模块的归组映射（P8 入口文档 **D-267**）
//!
//! 规范给 14 个目录组 / 30 个文件名，同样按能力归组：
//!
//! | §22.1 组 | 本 crate 模块 | 规范节号 | 状态 |
//!|---|---|---|---|
//!| `diagnostic-context/`（context / target / environment）+ `problem-characterization/`（symptom / impact） | [`context`] | §4、§5 | 已实装 |
//!| `hypothesis-engine/`（hypothesis / generator / lifecycle） | [`hypothesis`] | §6 | 已实装 |
//!| `evidence-engine/` + `temporal-analysis/` + `evidence-gap/`（evidence / provenance / quality / relation / temporal / clock / gap） | [`evidence`] | §7、§8、§13 | 已实装 |
//!| `causal-analysis/` + §10 跳域根因（causal_candidate / mechanism / confounder） | [`causal`] | §9、§10 | 已实装（图遍历自研，不引 petgraph） |
//!| `hypothesis-ranking/`（scoring / confidence / comparison） | [`ranking`] | §11、§12 | 已实装 |
//!| `verification/`（plan / executor / result） | [`verification`] | §14、§15 | 已实装；executor 只出**待授权计划**，无执行权（**O5**） |
//!| `conclusion-engine/` + `recommendation/` + `agent-integration/`（conclusion / validation / recommendation / planner / skill_contract） | [`conclusion`] | §16、§17、§18 | 已实装（§18.5「Agent 不得代替确定性分析结果」是本模块的硬断言） |
//!| `diagnostic-report/` + `root-cause-api/`（report / markdown / json / 六个 §22.2 trait） | [`api`] | §19、§22.2、§23 | 已实装；渲染在 `jpa-application` 的报告节，无 egui（**O2/D-266**） |
//!
//! ## 三条语义护栏
//!
//! 1. **结论态唯一词表**（**C1/D-256**）：六态取 `JPA-04-012 §16.2`，
//!    `JPA-09-005 §4.9` 的 `UNKNOWN` 由 `UNDETERMINED` + 既有
//!    [`jpa_domain::finding::InconclusiveReason`] 承载，`REJECTED` 属**假设态**
//!    （§6.3）不在结论态里复制一份。用例
//!    `the_conclusion_lexicon_has_exactly_one_source`。
//! 2. **不强制唯一根因**（§4.9、R-78）：排序输出是**全序**的候选列表，并列项有确定
//!    tie-break 键；`CONFIRMED` 需要证据闭环而不是「排第一」。用例
//!    `ranking_is_total_and_ties_break_deterministically`。
//! 3. **证据不足不得升档**（§13、R-75）：[`evidence::EvidenceGap`] 非空时结论态上限是
//!    `INCONCLUSIVE`，该上限在 [`conclusion`] 里是构造期不变量而不是报告期的措辞。用例
//!    `an_evidence_gap_caps_the_conclusion`。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod api;
pub mod causal;
pub mod conclusion;
pub mod context;
pub mod error;
pub mod evidence;
pub mod hypothesis;
pub mod identity;
pub mod ranking;
pub mod symptom_sniffer;
pub mod verification;

pub use error::{DiagnosticError, DiagnosticResult};

/// 根因引擎实现版本（进 `diagnostic_session` 的溯源列，`JPA-04-012 §21.6` 末条
/// 「证据来源版本必须可追溯」）。
pub const ENGINE_VERSION: &str = "p8-1.0";
