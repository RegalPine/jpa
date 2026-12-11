//! `jpa-analysis-anomaly` —— 性能异常检测引擎（JPA-04-011 性能异常检测规范 §5~§26）。
//!
//! ## 建档理由与层位
//!
//! `JPA-09-003 §4.6` 为「异常检测」单列职责行，`JPA-09-005 §4.9` 的 WP-P8-003~007
//! 全部落在本 crate。依赖面只有 `kernel + domain + serde`（见 Cargo.toml），三条硬禁边
//! 由 `crates/application/tests/architecture_guard.rs` 钉住：不引 parser、不引兄弟
//! analysis（**含 `jpa-analysis-root-cause`**）、不引入口 crate。
//!
//! ## §25.1 模块树 → 本 crate 模块的归组映射（P8 入口文档 **D-267**）
//!
//! 规范给的是 19 个目录组 / 44 个文件名。**按能力归组而非按节号复制**：一个能力一个
//! Rust 模块，模块内用 `pub` 子类型覆盖该组全部文件；理由是逐文件镜像会把 4 行的
//! `unit.rs` 变成 4 个需要各自维护文档头与测试面的编译单元，而本仓库的守护是按
//! 模块扫描源码文本（标识符层面）的，文件越碎、恒真断言越多。
//!
//! | §25.1 组 | 本 crate 模块 | 规范节号 | 状态 |
//!|---|---|---|---|
//!| `anomaly-model/`（anomaly / finding / evidence / lifecycle） | [`model`] | §4、§19、§20 | 已实装 |
//!| `metric-normalizer/`（metric / unit / aggregation） | [`normalizer`] | §5 | 已实装 |
//!| `data-quality/`（quality / freshness / missing_data） | [`quality`] | §21 | 已实装 |
//!| `workload-context/`（workload / environment） | 复用 `domain::fingerprint`（Stage 2） | §6 | 已实装（投影在 domain） |
//!| `baseline-engine/`（baseline / rolling / seasonal / quality） | [`baseline`] | §7 | 已实装，seasonal 显式 `Unsupported` |
//!| `threshold-detector/` + `statistical-detector/` + `trend-detector/` + `change-point/` + `burst-detector/` + `multivariate-detector/` | [`detectors`] | §8、§9、§10、§11、§12、§13 | 已实装（§13.4 多变量统计模型显式 `Unsupported`） |
//!| `domain-detectors/`（cpu / memory / gc / thread / lock / method / trace / jvm_internal）+ `regression-detector/` | [`domains`] | §14、§15、§16 | 已实装 |
//!| `anomaly-aggregator/` + `severity-engine/` + `evidence-engine/` + `anomaly-lifecycle/` + `anomaly-api/` | [`pipeline`] | §17、§18、§19、§20、§26 | 已实装 |
//!
//! 一组一个 `pub mod` 的代价是把六个检测器放进了同一个编译单元；收益是本仓库的守护
//! 与文档对账都按模块扫描，44 个文件意味着 44 份需要各自成立的文档头与测试面。
//! 上表逐组给出「规范文件名 → 本模块内的具体入口」，模块内部再以 `pub use` 边界区分。
//!
//! ## 本阶段**不做**的能力（显式 `Unsupported`，不得静默缺失；P8 入口文档 **O6/C8**）
//!
//! | 能力 | 规范出处 | 落点 | 钉住用例 |
//!|---|---|---|---|
//!| 季节性基线（STL / 周期项建模） | §7.4、§25.1 `baseline-engine/seasonal.rs` | [`baseline::BaselineKind::Seasonal`] → `Unsupported` | `seasonal_and_multivariate_models_are_explicitly_unsupported` |
//!| 多变量统计检测（PCA / 马氏距离 / 模型法） | §13.4、§25.1 `multivariate-detector/model.rs` | [`detectors::MultivariateMethod::Model`] → `Unsupported` | 同上 |
//!| 在线增量检测 | §7.6、§25.3 | [`baseline::UpdateMode::Online`] → `Unsupported` | 同上 |
//!| 跨服务异常聚合 | §18.3 | [`pipeline::Grouping::CrossService`] → `Unsupported` | 同上 |
//!| 自动部署事件关联 | §16.5 | [`domains::CauseHint::Deployment`] → `Unsupported` | 同上 |
//!
//! 每一条都在 `lib.rs` 的这张表里可 grep，且对应用例断言「返回的是 `Unsupported`
//! 而不是一个凑数的 Ok」——这是 **PD-90** 反证纪律：无对应用例的纪律条目不得出现在文档里。
//!
//! ## 四条语义护栏（每条都有机器可检断言）
//!
//! 1. **`NOT_COMPARABLE` 是硬门**（WP-P8-007、§16.2、R-80）：环境或负载不可比时
//!    **不得**判性能回归，也不得出延迟类异常结论。判定在 [`quality`] 的
//!    `permits_regression` / `permits_latency_verdict`（消费 `domain::temporal::ComparableState`，
//!    不另建可比性枚举），消费点在 [`pipeline::DetectionPipeline::detect`]，用例
//!    `not_comparable_blocks_regression_and_latency_verdicts`。
//! 2. **样本不足 ≠ 正常**（§21、`JPA-08-005 §17` 说明 3）：零样本或低于窗口下界一律
//!    `InsufficientSamples`，不得折算成「未检出」。见 [`quality::Sufficiency`]。
//! 3. **阈值先定后测**（R-77）：全部阈值是 [`jpa_domain::anomaly::ThresholdPolicy`] 的常量并逐项
//!    带规范节号出处，`ThresholdPolicy::provenance` 与字段清单**同序等长**，
//!    用例 `threshold_provenance_lines_up_field_for_field`（出处面）与
//!    `no_literal_threshold_escapes_the_policy`（消费面）。
//! 4. **观测与推断分离**（§20.2）：`AnomalyCandidate` 是推断结果，必须携带
//!    `basis`（哪个检测器、哪条规则、什么窗口）；[`model`] 不给「只带分数」的构造路径。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod baseline;
pub mod detectors;
pub mod domains;
pub mod error;
pub mod model;
pub mod normalizer;
pub mod pipeline;
pub mod quality;

pub use error::{AnomalyError, AnomalyResult};

/// 检测器与规则的实现版本（§24.3 `detector_version` 列、§22.2 规则版本管理）。
///
/// 为什么必须有：同一份输入在阈值或算法改动后必须能被区分出来，否则「检测结果可重算」
/// （§24.5 第 4 条）就只是口号。该常量进 `performance_anomaly.detector_version`，
/// 改动算法必须同步改这里（`tests/guardrails.rs` 钉住格式与单调性）。
pub const DETECTOR_VERSION: &str = "p8-1.0";

/// `JPA-04-011 §30` 的 V1.0 能力清单长度（P8 交付面，入口文档 **D-262**）。
///
/// 深度取 V1.0 字面清单而不是按「M8 = 1.5.0」推到的 V1.1，因此这个数是可以被用例
/// 钉住的常量：多做一个 V1.1 项、或少一项 V1.0 项，都会让本表与实现对不上。
pub const V1_CAPABILITY_COUNT: usize = 11;
