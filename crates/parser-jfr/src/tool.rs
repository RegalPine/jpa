//! JPA-07-004 §7.6/§8 外部 `jfr` 工具的发现、调用与 `summary` 文本解析。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 默认向外部工具请求的事件类型（按 §7.8 十类各取真实样本里出现过的类型）。
///
/// 必须显式给 `jfr print --events`：GD-001 全量 `print --json` 实测输出 76 MB /
/// 258,642 个 `"type":`，全部读进内存直接违反 §17.3 的内存上界；过滤后实测 0.13 s。
pub const DEFAULT_EVENTS: &[&str] = &[
    "jdk.GarbageCollection",
    "jdk.ObjectAllocationSample",
    "jdk.ExecutionSample",
    "jdk.CPULoad",
    "jdk.ThreadStart",
    "jdk.ThreadEnd",
    "jdk.ThreadPark",
    "jdk.ThreadSleep",
    "jdk.JavaMonitorEnter",
    "jdk.JavaMonitorWait",
    "jdk.SafepointBegin",
    "jdk.SafepointEnd",
    "jdk.Compilation",
    "jdk.ClassLoad",
];

/// 外部工具 `jfr` 的定位结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JfrTool {
    /// 可执行文件路径
    pub program: PathBuf,
    /// `jfr` 自报版本（取不到为 `None`，不猜）
    pub version: Option<String>,
}

impl JfrTool {
    /// 按四级顺序发现 `jfr`：`JPA_JFR_BIN` → `PATH` → `JAVA_HOME/bin` → `/usr/libexec/java_home`。
    ///
    /// 这条链不是便利品而是**必须可解释**：实测 Temurin 21 的 `jfr` 不在 `PATH`，
    /// 只在 `<jdk>/Contents/Home/bin/jfr`，只查 `PATH` 会把有 JDK 的机器误判为
    /// 「工具缺失」，从而让 §10 要求的降级路径覆盖掉本可成功的解析。
    pub fn discover() -> Option<Self> {
        for candidate in Self::candidate_paths() {
            if let Some(tool) = Self::probe(&candidate) {
                return Some(tool);
            }
        }
        None
    }

    /// 候选路径（去重前的原始顺序，便于测试断言优先级）。
    pub fn candidate_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(explicit) = std::env::var("JPA_JFR_BIN") {
            if !explicit.is_empty() {
                out.push(PathBuf::from(explicit));
            }
        }
        out.push(PathBuf::from("jfr"));
        if let Ok(home) = std::env::var("JAVA_HOME") {
            if !home.is_empty() {
                out.push(PathBuf::from(home).join("bin").join("jfr"));
            }
        }
        if let Some(jdk) = macos_java_home() {
            out.push(jdk.join("bin").join("jfr"));
        }
        out
    }

    /// 试跑 `--version` 确认候选真的可用。
    pub(crate) fn probe(program: &Path) -> Option<Self> {
        let output = Command::new(program).arg("--version").output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let version = text
            .lines()
            .find_map(|line| line.split_whitespace().find(|token| is_version_like(token)))
            .map(str::to_string);
        Some(Self {
            program: program.to_path_buf(),
            version,
        })
    }

    /// 溯源用的程序名（写进 [`SourceReference::external`] 的 `program`）。
    pub fn label(&self) -> String {
        "jfr print --json / jfr summary / jfr metadata".to_string()
    }

    /// `jfr summary` 输出（chunk 数、起止时间、逐事件类型计数）。
    pub fn summary(&self, path: &Path) -> Result<String, String> {
        self.run(&["summary".to_string(), path.display().to_string()])
    }

    /// `jfr metadata --events <list>` 输出（§7.4 的事件类型定义文本）。
    pub fn metadata(&self, path: &Path, events: &[&str]) -> Result<String, String> {
        if events.is_empty() {
            return Ok(String::new());
        }
        self.run(&[
            "metadata".to_string(),
            "--events".to_string(),
            events.join(","),
            path.display().to_string(),
        ])
    }

    /// `jfr print --json --events <list>` 输出。
    pub fn print_json(&self, path: &Path, events: &[&str]) -> Result<String, String> {
        if events.is_empty() {
            return Ok(String::new());
        }
        self.run(&[
            "print".to_string(),
            "--json".to_string(),
            "--events".to_string(),
            events.join(","),
            path.display().to_string(),
        ])
    }

    pub(crate) fn run(&self, args: &[String]) -> Result<String, String> {
        let output = Command::new(&self.program)
            .args(args)
            .output()
            .map_err(|error| format!("无法执行 {}: {error}", self.program.display()))?;
        if !output.status.success() {
            return Err(format!(
                "{} {:?} 退出码 {:?}：{}",
                self.program.display(),
                args.first(),
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// `jfr --version` 输出的版本号形如 `21.0.13.1`。
fn is_version_like(token: &str) -> bool {
    token.chars().next().is_some_and(|ch| ch.is_ascii_digit()) && token.contains('.')
}

/// macOS 专用：`/usr/libexec/java_home` 给出默认 JDK 目录。
fn macos_java_home() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let output = Command::new("/usr/libexec/java_home").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// `jfr summary` 的结构化结果（用于与原生 chunk 扫描交叉校验）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryInfo {
    /// `Version: 2.1`
    pub version: Option<String>,
    /// `Chunks: 1`
    pub chunks: Option<u64>,
    /// `Start: 2026-11-28 14:28:54 (UTC)` 原文
    pub start: Option<String>,
    /// `Duration: 30 s` 原文
    pub duration: Option<String>,
    /// 逐事件类型计数（`jdk.GarbageCollection 11 220`）
    pub event_counts: Vec<(String, u64, u64)>,
}

/// 解析 `jfr summary` 输出。解析不了的行原样忽略，不报错——它是校验辅助源。
pub fn parse_summary(text: &str) -> SummaryInfo {
    let mut out = SummaryInfo::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("Version:") {
            out.version = Some(value.trim().to_string());
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("Chunks:") {
            out.chunks = value.trim().parse::<u64>().ok();
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("Start:") {
            out.start = Some(value.trim().to_string());
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("Duration:") {
            out.duration = Some(value.trim().to_string());
            continue;
        }
        // 事件类型表行：` jdk.ThreadSleep  4824  88739`
        if !trimmed.starts_with("jdk.") && !trimmed.contains('.') {
            continue;
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 3 || !fields[0].contains('.') {
            continue;
        }
        if let (Ok(count), Ok(size)) = (fields[1].parse::<u64>(), fields[2].parse::<u64>()) {
            out.event_counts.push((fields[0].to_string(), count, size));
        }
    }
    out
}
