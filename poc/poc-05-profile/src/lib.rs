//! POC-05：CPU Profile 解析验证（`JPA-09-004` §8）。
//!
//! 要回答的问题只有一句：**不同来源的 CPU Profile，能不能统一转换成 JPA Profile
//! 模型，并且把语义差异留住而不是抹平**。§8.5 的六条通过条件没有一条是「解出来了」，
//! 全是「没把两件事当一件事」：
//!
//! - 样本数 ≠ 调用次数——[`semantics::CountKinds`] 的 `invocation_count` 恒为
//!   `None`，并把原因写进输出文案而不是写进注释；
//! - CPU ≠ wall-clock——[`model::ProfileSession::may_sum_with`] 是相加的唯一入口，
//!   跨 `profile_type` / 跨权重语义一律拒绝（§8.5-4）；
//! - 推断 ≠ 直接观测——collapsed 的 FQN 帧标 `InferredFrame`、`-t` 线程名标
//!   `Mapped`，两者都不具备结论资格（§18.4-6、§16.2.5）；
//! - 文本 ≠ 元数据——collapsed 给不出的 Session / Sample Type / Sampling Interval
//!   三面显式记 `NotExpressible`，由 JFR 臂补位（§8.3）。
//!
//! ## 三臂（§8.2）与本机现实
//!
//! | 臂 | 本机状态 |
//! |---|---|
//! | async-profiler 真实产物 | **NOT_RUN**（无二进制、无网络） |
//! | JFR `jdk.ExecutionSample` | 可用：`tests/fixtures/jfr/GD-S02-*`（VERIFIED，JDK 21 真实产物） |
//! | 合成/手工 collapsed | 可用：`tests/fixtures/profile/GD-P12/P13` + `fixtures/handcrafted/*` |
//!
//! 因此本轮结论上限是 CONDITIONAL：真实采集器的字段填法（尤其内联 marker、丢样声明）
//! 未被证明。这一点在报告与 `poc/reports/POC-05-实验报告.md` 里都必须写死，不得
//! 因为「六条门禁看着都像过了」就升格成 PASS。
//!
//! 模块划分：
//! - [`model`]　统一模型（镜像 `crates/domain/src/profile.rs` 的词表与判据）
//! - [`collapsed`]　collapsed 文本解析 + 帧形态标注（§8.3 第 4/8~11 项）
//! - [`jfr`]　`jdk.ExecutionSample` → 统一模型（§8.3 第 1/2/6/7 项的实证来源）
//! - [`semantics`]　§8.4 五类语义的证据裁决 + §8.5-3 计数区分
//! - [`report`]　§8.3 十二面 / §8.5 六条件的 JSON 与 console 同源输出

pub mod collapsed;
pub mod jfr;
pub mod model;
pub mod report;
pub mod semantics;

/// 把路径里的用户主目录剥掉，证据文件不留个人路径。
pub fn redact(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => s.replace(&home, "$HOME"),
        _ => s.to_string(),
    }
}

/// 仓库根（`poc/poc-05-profile` 的上两级）。
pub fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// 读一个夹具文件，失败时把原因带进报告而不是 panic。
pub fn read(path: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|e| format!("{} 读取失败：{e}", redact(&path.display().to_string())))
}
