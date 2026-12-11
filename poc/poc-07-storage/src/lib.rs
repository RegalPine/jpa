//! POC-07：存储分层与选型实验（`JPA-09-004` §10；`JPA-07-005` §5/§8/§10.4/§10.5）。
//!
//! 要回答的问题只有一个：**JPA 的观测数据该落在什么介质、什么布局上**。
//! 计划的三臂是「SQLite / SQLite+Arrow / SQLite+Parquet」，但本机无网且
//! Arrow / Parquet 均不在 cargo 缓存内（已核实），因此实际可跑的臂改成
//! 「SQLite / SQLite+自研分块列式 / 纯内存下界」，与计划的差异在
//! `poc/reports/POC-07-实验报告.md` §1 与 ADR-004 里显式登记（R-22）。
//!
//! 模块划分：
//! - [`event`]　数据源：确定性事件生成器 + 与介质无关的摘要
//! - [`metrics`]　资源采样：CPU / 峰值 RSS / 目录字节
//! - [`columnar`]　自研分块列式格式（B 臂的数据层）
//! - [`backends`]　三臂统一 `Backend` 契约
//! - [`scenarios`]　§10.4 十场景
//! - [`report`]　§10.5 八指标的 JSON / console 同源输出

pub mod backends;
pub mod columnar;
pub mod event;
pub mod metrics;
pub mod report;
pub mod scenarios;

/// 主基准规模（`JPA-08-004` §3.2 的 S0）。
pub const MAIN_ROWS: usize = 1_000_000;
/// 压力规模（§10.4 要求的压力点）。
pub const PRESSURE_ROWS: usize = 3_000_000;
/// 每场景重复次数（§10.4：取中位数，避免单次抖动决定选型）。
pub const REPEATS: usize = 3;
/// 列式块行数（row-group 等价块，`JPA-07-005` §8.3）。
pub const BLOCK_ROWS: usize = 65_536;

/// 实验结果（含失败原因）统一用它，`main` 据此决定退出码。
pub type Outcome<T> = Result<T, String>;
