//! 方法级分析层（EPIC-P4-04 / WP-P4-010~012，JPA-04-008、JPA-02-003 §12）。
//!
//! 与 `jpa-analysis-cpu` 的关系是**并列而非上下游**：本 crate 以 `domain` 对象
//! （`Frame` / `Sample` / `MethodIdentity`）为输入参数接收 profile 数据，
//! 绝不引用 CPU 分析 crate 的标识符
//! ——JPA-09-003 §5.3 明令禁止 Analysis A→B 的私有实现依赖，两个分析 crate 只共享
//! domain 类型。跨域的差分口径也统一回 domain（`ComparabilityVerdict` 住
//! `crates/domain/src/profile.rs`，Stage 5.0 落地），否则谁放谁就成禁边。
//!
//! 三条硬纪律：
//!
//! 1. **身份裁决只有一个入口**：`domain::method::MethodIdentity::is_admissible()`。
//!    不可判定就出显式 `Unresolved` 计数并入质量摘要，**禁止**用「类名 + 方法名」
//!    降级冒充身份（`is_class_name_plus_method_name()` 正是为此而设）。
//! 2. **递归与数据环路必须可区分**（JPA-04-008 §6）：调用图带边可信度，折叠只认
//!    `Method::should_collapse_in_attribution()`（synthetic / bridge）。
//! 3. **差分第一步是可比性判定**：`NOT_COMPARABLE` 时只出结论不出数字。
//!
//! 落地位置：`identity`（WP-P4-010）、`callgraph`（WP-P4-011）、`diff`（WP-P4-012），
//! 在计划 §Stage 4 写入；当前是 Stage 1 脚手架。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

/// 方法身份裁决（WP-P4-010）。
pub mod identity;

/// 调用树与聚合调用图（WP-P4-011）。
pub mod callgraph;

/// 方法级差分（WP-P4-012）。
pub mod diff;

/// 跨分析 crate 的纪律锚点（供测试与文档逐字引用）。
pub mod discipline {
    /// 本 crate 的唯一身份裁决入口名称，供测试与文档逐字引用。
    pub const IDENTITY_GATE: &str = "MethodIdentity::is_admissible";
    /// 差分前置：可比性判定的类型名（住在 domain，不在本 crate 定义）。
    pub const DIFF_PRECHECK: &str = "ComparabilityVerdict";
}

#[cfg(test)]
mod tests {
    use super::discipline::{DIFF_PRECHECK, IDENTITY_GATE};

    #[test]
    fn gates_point_at_the_domain_single_sources() {
        assert_eq!(IDENTITY_GATE, "MethodIdentity::is_admissible");
        assert_eq!(DIFF_PRECHECK, "ComparabilityVerdict");
    }

    #[test]
    fn crate_does_not_reach_the_cpu_analysis_layer() {
        // JPA-09-003 §5.3：Analysis A→B 是禁止边。依赖图那一层由架构守护负责，
        // 这里补一条它看不到的：源码里不得出现兄弟分析 crate 的标识符。
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in rust_files(&root) {
            let Ok(raw) = std::fs::read_to_string(&entry) else {
                continue;
            };
            // 本守护自身写在 `#[cfg(test)]` 里：整段截掉才不会把「禁止词的字面量」
            // 读成一次违例。依赖图的硬边由 application/tests/architecture_guard.rs
            // 读 cargo metadata 守住，这里只补它看不到的源码级引用。
            let text = raw
                .split("#[cfg(test)]")
                .next()
                .unwrap_or(raw.as_str())
                .to_string();
            for forbidden in ["jpa_analysis_cpu", "jpa_visualization", "jpa_parser_"] {
                assert!(
                    !text.contains(forbidden),
                    "{} 引用了 {forbidden}（两个分析 crate 只共享 domain）",
                    entry.display()
                );
            }
        }
    }

    fn rust_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(root)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.is_file() && path.extension().map(|ext| ext == "rs").unwrap_or(false)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}
