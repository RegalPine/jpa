//! JDK 定位。**只**用 JDK 自带的可执行文件驱动目标进程，不引任何产品代码。
//!
//! 与 `poc-13-jvm-online/src/jdk.rs` 同口径：`POC14_JDK` 优先，其次 `JAVA_HOME`，
//! 再退回 `/usr/libexec/java_home`。找不到就返回 `None`，由调用方落 **SKIPPED**
//! 而不是让臂「静默通过」（`JPA-07-009 §5.5`）。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 一台 JDK 的入口点。
pub struct Jdk {
    pub home: PathBuf,
    /// 实测到的版本串（`java -version` 的 stderr 首行），用于报告里钉住环境。
    pub version: String,
}

impl Jdk {
    pub fn java(&self) -> PathBuf {
        self.home.join("bin").join("java")
    }

    pub fn javac(&self) -> PathBuf {
        self.home.join("bin").join("javac")
    }

    pub fn jcmd(&self) -> PathBuf {
        self.home.join("bin").join("jcmd")
    }

    pub fn has_jcmd(&self) -> bool {
        self.jcmd().exists()
    }
}

/// 按 `POC14_JDK` → 显式 `--jdk` 请求 → `JAVA_HOME` → `java_home` → 标准目录的顺序找。
///
/// **显式请求必须排在 `JAVA_HOME` 之前**：本轮实测把 `--jdk 8` 与 `POC14_AGENT` 指到
/// x86_64 臂时，因为 `JAVA_HOME` 先命中 Temurin 21，整个「JDK 8 臂」实际跑在 arm64 的
/// 21 上，dlopen 直接报「incompatible architecture」而报告里的 `jdk_version` 又是错的
/// ——环境错配的取证比拿不到取证更危险，所以这一条顺序修在主路上。
pub fn locate(request: Option<&str>) -> Option<Jdk> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(v) = std::env::var_os("POC14_JDK") {
        candidates.push(PathBuf::from(v));
    }
    if let Some(r) = request {
        candidates.extend(via_java_home(Some(r)));
    }
    if let Some(v) = std::env::var_os("JAVA_HOME") {
        candidates.push(PathBuf::from(v));
    }
    candidates.extend(via_java_home(None));
    for dir in [
        "/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home",
        "/Library/Java/JavaVirtualMachines/temurin-17.jdk/Contents/Home",
        "/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home",
        "/usr/lib/jvm/default-java",
    ] {
        candidates.push(PathBuf::from(dir));
    }
    for home in candidates {
        let java = home.join("bin").join("java");
        if !java.exists() {
            continue;
        }
        let version = run_capture_version(&java);
        // 有显式请求时不得静默降级到另一台 JDK：宁可 SKIPPED。
        match request {
            None => return Some(Jdk { home, version }),
            Some(r) if satisfies(r, &version) => return Some(Jdk { home, version }),
            Some(_) => continue,
        }
    }
    None
}

/// 版本串里的 major：`"21.0.13.1"` 与 `"1.8.0_202"` 都归一到 `21` / `8`。
fn major_of(version: &str) -> Option<String> {
    let token = version.split('"').nth(1)?;
    let head = token.split('-').next().unwrap_or(token);
    let mut parts = head.split('.');
    let first = parts.next()?;
    if first == "1" {
        parts.next().map(str::to_string)
    } else {
        Some(first.to_string())
    }
}

/// `--jdk 8` 这种写法比 major；`--jdk 1.8.0_202` 这种带点的写法比子串。
fn satisfies(request: &str, version: &str) -> bool {
    if request.contains('.') {
        version.contains(request)
    } else {
        major_of(version).as_deref() == Some(request)
    }
}

/// 目标 JDK 的 `include/jvmti.h` 是否就位（没有它就不可能编出 agent）。
pub fn jvmti_header(home: &Path) -> Option<PathBuf> {
    let p = home.join("include").join("jvmti.h");
    p.exists().then_some(p)
}

fn via_java_home(request: Option<&str>) -> Vec<PathBuf> {
    let tool = Path::new("/usr/libexec/java_home");
    if !tool.exists() {
        return Vec::new();
    }
    let mut cmd = Command::new(tool);
    if let Some(v) = request {
        cmd.arg("-v").arg(v);
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        return Vec::new();
    }
    // `-v` 只回一个路径；不带 `-v` 会按版本逐行列出并以 `:` 分隔，这里两种都收。
    text.split_whitespace()
        .map(PathBuf::from)
        .filter(|p| p.join("bin").join("java").exists())
        .collect()
}

fn run_capture_version(java: &Path) -> String {
    // `java -version` 把版本写到 **stderr**（1996 年就这样，两臂一致）。
    let out = Command::new(java).arg("-version").output();
    match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stderr);
            text.lines().next().unwrap_or("").trim().to_string()
        }
        Err(_) => String::new(),
    }
}

// 用例整族放在文件末尾（clippy `items_after_test_module`：本仓约定 tests mod 是最后一块）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn major_normalizes_legacy_18_form() {
        assert_eq!(
            major_of("java version \"1.8.0_202\" 2019-01-15").as_deref(),
            Some("8")
        );
        assert_eq!(
            major_of("openjdk version \"21.0.13.1\" 2026-11-17 LTS").as_deref(),
            Some("21")
        );
        assert_eq!(major_of("no quotes here"), None);
    }

    /// 关键反证：请求 8 时不得把 21 认成命中（上一轮就错配在这里）。
    #[test]
    fn requesting_8_does_not_match_jdk_21() {
        let v21 = "openjdk version \"21.0.13.1\" 2026-11-17 LTS";
        let v8 = "java version \"1.8.0_202\"";
        assert!(satisfies("8", v8));
        assert!(!satisfies("8", v21));
        assert!(satisfies("21", v21));
        assert!(!satisfies("21", v8));
        assert!(satisfies("1.8.0_202", v8));
    }
}
