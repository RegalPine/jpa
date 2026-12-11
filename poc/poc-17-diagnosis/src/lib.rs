//! POC-17：性能异常检测与根因分析验证（`JPA-09-004 §20`）。
//!
//! 本 crate 是 P8 的 **CONDITIONAL 入口臂**（P8 入口文档 O3 / C5）：
//!
//! - **原型臂**（`prototype`）：只用「既有各域可观察量 + 静态阈值」把十一场景
//!   分类成异常候选与根因排序，产出**误报/漏报基线**。这是 §4.9「允许
//!   CONDITIONAL，需登记误报/漏报基线」里被点名的那一份基线。
//! - **验收臂**（Stage 9 用 `crates/analysis-anomaly` + `crates/analysis-root-cause`
//!   复跑**同一冻结数据集**）的产品侧采集臂在
//!   `crates/application/examples/poc17_engine_eval.rs`（只出事实、不出 verdict），
//!   评测口径住在本 crate 的 `engine_report`（唯一一份词表 / A1 门槛 / 退出码）。
//!   数据集冻结后不得回改（`JPA-04-012 §11.5`），所以真值表住在这里并被两边共同引用。
//!
//! 硬约束（逐条有对应用例，PD-90）：
//!
//! 1. 环境不可比**不得**判性能回归 —— `metrics::Comparability::NotComparable`
//!    是硬门，命中的场景从分母里剔除并单独披露，不折成「没回归」。
//! 2. **不强制唯一根因** —— 排序允许并列候选，并列必须有确定 tie-break（R-78）。
//! 3. **允许 UNKNOWN** —— 负样本 S11 的期望就是「没有根因」，输出结论即误报（R-75）。
//! 4. **不以单一置信度分数掩盖证据质量** —— 指标表分列报告「结论态」与「证据面」。
//! 5. 阈值**先定后测** —— `detector::Thresholds` 的每个数字都带规范出处，
//!    且只在 `Split::Calibration` 分片上调过，评测分片只跑一次（R-77）。

pub mod detector;
pub mod engine_report;
pub mod groundtruth;
pub mod metrics;
pub mod prototype;
pub mod report;
pub mod scenarios;
pub mod selftest;

use std::path::{Path, PathBuf};

/// 夹具目录：`collect.sh` 的真机采集件落点（不进 git，见 §采集件治理）。
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// 采集件里的每一场景子目录名（与 `scenarios::ALL` 的 `id` 同序）。
pub fn scenario_dir(root: &Path, id: &str) -> PathBuf {
    root.join(id)
}

/// 读文本夹具；缺席返回 `None` 而不是造一个空串（空串会被统计核当成
/// 「零样本」从而**假绿**——只有显式 `None` 才能落成 `NOT_RUN`）。
pub fn read_if_present(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => Some(text),
        _ => None,
    }
}

/// 采集件里约定的文件名（`collect.sh` 与本模块必须同源，改名要同时改两处）。
pub mod artifact {
    /// GC 统一日志（JDK 9+ `-Xlog:gc*`）或 JDK 8 `-XX:+PrintGCDetails` 文本。
    pub const GC_LOG: &str = "gc.log";
    /// `jcmd <pid> Thread.print` 多快照目录（每份 `thread-<n>.txt`）。
    pub const THREAD_DIR: &str = "threaddump";
    /// JDK 自带 `jfr print --events ...` 的文本导出（不是 `.jfr` 二进制）。
    pub const JFR_TEXT: &str = "jfr.txt";
    /// 堆直方图 `jcmd GC.class_histogram`（HPROF 的轻量替身，见规模上限 R-79）。
    pub const HISTOGRAM: &str = "histogram.txt";
    /// OTLP/JSON 导出件（下游依赖延迟臂，复用 POC-12 的接收面格式）。
    pub const OTLP: &str = "otlp.json";
    /// 本次采集的 JVM 自述与命令行（vendor / version / arch），R-81 的可复现证据。
    pub const META: &str = "meta.txt";
    /// 原型臂从上面几件里抽出的观测向量（缓存，避免重复解析）。
    pub const OBSERVATION: &str = "observation.json";
}
