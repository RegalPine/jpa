//! 交付物渲染层（JPA-09-003 §4.2 规划的 `report` crate；P9 计划 C10/**D-338** 落地）。
//!
//! # 为什么现在是独立 crate 而不是 `application::report`
//!
//! P4 起这十一份渲染器住在 `application/src/report/`，当时的理由写在 JPA-09-005
//! §285（「报告的最小能力先置 application，随第二个消费者出现再拆」）。第二个消费者
//! 在 P9 出现了：`agent-skill` 的 `performance-report` Skill 与 Desktop 的 Reports 页
//! 都要同一份文本，而 Skill 面按 C4/D-308 不得依赖 application。于是「入口继承」这条
//! P4 的隐含保证只剩一个真出口可讲——就是本 crate。计划 §Stage 8 因此明确本轮拆
//! （C10），并写明这是**纯渲染迁移**：不带 EntityMapping、不改判定、测试随码走且
//! 用例名不变。
//!
//! # 本层不做的事（P4 起原样继承，一条没松）
//!
//! - **不做判定**：所有数字、拒绝、口径声明都来自对应的报告 DTO
//!   （[`model::gc::GcAnalysisReport`] / [`model::cpu::CpuAnalysisReport`] /
//!   [`model::memory::MemoryAnalysisReport`] …），DTO 由 `application` 的 service 现算。
//!   在这里比较字段得出结论，等于给同一份数据开第二个真相。
//! - **不补数据**：报告里没有的轴（例如 collapsed 不带采集环境）就留空并说明，
//!   不用默认值填满表格。
//! - **不引模板引擎**：HTML 导出是自研零依赖模板（`export::html`），PDF 只用
//!   **O7** 白名单里的 `pdf-writer`；Markdown/JSON 两向仍由同一批字符串函数出。
//!
//! # 三入口一致性
//!
//! CLI、Desktop、Skill 三个入口都调本层的同一批 `render()`，因此 §19.5 要比的
//! 「同一用例三个出口输出语义一致」在文本层是构造保证，在字段层由
//! `crates/app-cli/tests/poc16_formal_arm.rs` 与
//! `crates/app-desktop/tests/poc16_formal_arm.rs` 钉住（D-336）。

pub mod model;

pub mod anomaly;
pub mod composite;
pub mod cpu;
pub mod diagnosis;
pub mod diagnostics;
pub mod export;
pub mod gc;
pub mod lock;
pub mod memory;
pub mod monitoring;
pub mod thread;
pub mod timeline;
pub mod trace;

pub use anomaly::AnomalyReport;
pub use composite::ABSENT_SECTION_LINE;
pub use composite::{
    CompositeReport, Recommendation, RecommendationSection, RenderedSection, TimelineSection,
};
pub use cpu::{CpuReport, ReportFormat};
pub use diagnosis::RootCauseReport;
pub use diagnostics::DiagnosticReport;
pub use gc::GcReport;
pub use lock::LockReport;
pub use memory::MemoryReport;
pub use monitoring::MonitorReport;
pub use thread::ThreadReport;
pub use timeline::TimelineReportRenderer;
pub use trace::TraceReport;
