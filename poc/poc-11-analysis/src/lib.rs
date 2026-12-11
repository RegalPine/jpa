//! POC-11：GC 与线程分析验证（`JPA-09-004` §14）。
//!
//! 要回答的问题是：**从 GC 日志与线程 dump 里算出来的东西，语义站得住吗**。
//! §14.4 的五条通过条件没有一条是「算出来了」，全是「没算错、没说谎」：
//!
//! - `RUNNABLE` 不等于「正在用 CPU」——[`threaddump`] 里状态语义带
//!   `cpu_implied` 字段，且该字段对 RUNNABLE 恒为 `false`（有断言）；
//! - 死锁检测必须给出**等待环证据**——[`waitgraph`] 返回的每个环都带
//!   `thread → lock → thread` 的完整链路与原始 dump 行号；
//! - GC Pause 与请求延迟的关系必须证据化——[`gcanalysis`] 的 pause 指标
//!   一律附 `Provenance`（文件 + 行号 + 原文），且**不产出任何**
//!   「用户请求延迟」类结论，除非有对应的输入。
//!
//! 模块划分：
//! - [`gclog`]　GC 日志解析：JDK 9+ 统一格式 + JDK 8 传统格式（自动识别）
//! - [`gcanalysis`]　§14.1 九项：周期 / Pause / Before-After / Cause / Collector /
//!   Young-Old-Mixed-Full / 分配速率 / 晋升速率 / GC 开销
//! - [`threaddump`]　§14.2 线程 dump 解析：身份、状态、帧、monitor、ownable synchronizer
//! - [`waitgraph`]　等待图构建与环检测（含与 JVM 自身结论的交叉核对）
//! - [`vthread`]　§14.3 `jcmd Thread.dump_to_file -format=json` 的虚拟线程/载体身份分离
//! - [`report`]　§14.4 五条件的 JSON 与 console 同源输出（含脱敏）

pub mod gcanalysis;
pub mod gclog;
pub mod report;
pub mod threaddump;
pub mod vthread;
pub mod vthread_timing;
pub mod waitgraph;

/// 一条结论的来源位置（§14.4「证据化表达」的最小单元）。
///
/// 为什么必须带原文：GC 日志与 thread dump 都有「同一句话在不同收集器下
/// 含义不同」的情况（例如 `Pause Full` 只出现在停世界收集器，ZGC 的
/// `Pause Mark` 不是 heap exhaustion）。只报数字不报原文，读者无法复核语义。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Provenance {
    pub file: String,
    pub line: usize,
    pub text: String,
}

impl Provenance {
    pub fn new(file: impl Into<String>, line: usize, text: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            line,
            text: text.into(),
        }
    }

    /// 短引用，用于报告行尾。
    pub fn short(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }
}

/// 把路径里的用户主目录剥掉，证据文件不留个人路径。
pub fn redact(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => s.replace(&home, "$HOME"),
        _ => s.to_string(),
    }
}

/// 解析用的字节量：GC 日志里 K / M / G 混用（JDK 8 用 K，JDK 21 用 M）。
pub fn parse_size(tok: &str) -> Option<u64> {
    let t = tok.trim();
    let (num, mult) = if let Some(v) = t.strip_suffix('K').or_else(|| t.strip_suffix('k')) {
        (v, 1024u64)
    } else if let Some(v) = t.strip_suffix('M').or_else(|| t.strip_suffix('m')) {
        (v, 1024 * 1024)
    } else if let Some(v) = t.strip_suffix('G').or_else(|| t.strip_suffix('g')) {
        (v, 1024 * 1024 * 1024)
    } else if let Some(v) = t.strip_suffix('B') {
        (v, 1u64)
    } else {
        (t, 1u64)
    };
    num.trim()
        .parse::<f64>()
        .ok()
        .map(|f| (f * mult as f64).round() as u64)
}

/// 毫秒量解析（`1.582ms` / `0.0021141 secs` / `2,962ms` 逗号小数）。
pub fn parse_ms(tok: &str) -> Option<f64> {
    let t = tok.trim().replace(',', ".");
    // 顺序重要：`secs` 必须先于 `s` 试剥，否则 `0.0021141 secs` 会剩下
    // `0.0021141 sec` 而解析失败（写完才发现的 bug，已补进下面的断言）。
    if let Some(v) = t.strip_suffix("ms") {
        v.trim().parse::<f64>().ok()
    } else if let Some(v) = t.strip_suffix("secs").or_else(|| t.strip_suffix("sec")) {
        v.trim().parse::<f64>().ok().map(|f| f * 1000.0)
    } else if let Some(v) = t.strip_suffix('s') {
        v.trim().parse::<f64>().ok().map(|f| f * 1000.0)
    } else {
        t.parse::<f64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_units_cover_k_m_g_and_bare() {
        assert_eq!(parse_size("26195K"), Some(26195 * 1024));
        assert_eq!(parse_size("192M"), Some(192 * 1024 * 1024));
        assert_eq!(parse_size("4G"), Some(4 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("512"), Some(512));
        assert_eq!(parse_size(" 30M "), Some(30 * 1024 * 1024));
        assert_eq!(parse_size("abc"), None);
    }

    #[test]
    fn ms_units_cover_ms_and_secs() {
        assert_eq!(parse_ms("1.582ms"), Some(1.582));
        // 浮点乘法不精确（0.0021141 * 1000 = 2.1140999999999996），必须按容差比
        assert!((parse_ms("0.0021141 secs").unwrap() - 2.1141).abs() < 1e-9);
        assert_eq!(parse_ms("0.5 sec"), Some(500.0));
        // 逗号小数（欧洲 locale 的日志写法）必须能吃下，否则整行指标会凭空消失
        assert_eq!(parse_ms("2,962ms"), Some(2.962));
        assert_eq!(parse_ms(""), None);
    }

    #[test]
    fn provenance_short_is_file_and_line() {
        let p = Provenance::new("a/gc.log", 42, "raw");
        assert_eq!(p.short(), "a/gc.log:42");
    }

    #[test]
    fn redact_removes_home() {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            return;
        }
        assert_eq!(redact(&format!("x {home}/y")), "x $HOME/y");
    }
}
