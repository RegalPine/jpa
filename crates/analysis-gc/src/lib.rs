//! `jpa-analysis-gc` —— GC 深度分析（JPA-04-006 GC 分析引擎规范）。
//!
//! ## 本 crate 当前的交付状态
//!
//! **这是 P5 计划 Stage 1 的脚手架**，只交付「依赖面 + 分层纪律」两件事；算法模块随
//! Stage 6 落地（`JPA-09-003 §4.6` 已为 `analysis-gc` 单列职责行，故不与
//! `analysis-memory` 合并——P5 计划 Rejected Alternatives 第 1 条）：
//!
//! | WP | 主题 | 模块 | 交付轮 |
//! |---|---|---|---|
//! | WP-P5-010 | Allocation/Promotion/Occupancy/Cause 四组指标 | `metric.rs` | Stage 6.1 |
//! | WP-P5-011 | Overhead/频率/回收效果 + 与 CPU·线程·延迟的关联 | `efficiency.rs` | Stage 6.2 |
//! | — | GC 前后 / 两窗口差分 | 复用 `domain::profile::ComparabilityVerdict` | Stage 6.3 |
//!
//! ## 三条分层纪律（不是偏好，是被守护测试钉住的边界）
//!
//! 1. **不 `use jpa_parser_::`**。GC 事件的输入一律是已落库的 domain 对象：
//!    `entity_store/gc_log.rs` 的落库事件与 `parser-jfr` 归一到
//!    `EventClass::GcEvent` 的 `jdk.GarbageCollection`（`normalizer.rs:125`）。
//!    架构守护在 `application/tests/architecture_guard.rs` 按 cargo metadata 真实
//!    依赖图守这条边，本 crate 的源码扫描守「标识符层面也不出现」。
//! 2. **不 `use jpa_analysis_memory::`，也不 `use jpa_analysis_cpu::`**
//!    （`JPA-09-003` §5.3 禁 Analysis A→B、P5 计划 Stage 6.2 原文「跨域读 profile
//!    数据只能以 **domain 对象为参数**」）。GC↔CPU 的关联是「同时窗共现 +
//!    证据引用」，靠传入的 domain 时间窗对象完成，不靠 crate 间边。
//! 3. **相关性 ≠ 因果**。`efficiency.rs` 只出共现与证据引用，因果断言一律拒答
//!    （P5 计划 Stage 6.2 硬纪律）；差分入口第一参数强制
//!    `ComparabilityVerdict`，`NotComparable` 时只出结论不出数字（仿 P4
//!    `visualization/src/diff.rs` 的「类型不可绕过」范式），**不新建第二套 verdict**
//!    （`JPA-09-005` §5.2 明令与 P5 内存差分共用同一口径）。
//!
//! 另外两条会写进 Stage 6 的口径约束在此登记，以免到时候凭记忆落实：
//! **跨收集器不可比**——Serial/Parallel/G1/ZGC 的词汇差异（JPA-08-002 的 ZGC 踩坑
//! 结论）要求按收集器分臂出数、不合并；**分母与统计窗口必须显式声明**，对齐 P4
//! `analysis-cpu/src/metric.rs` 的 caveat 纪律。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub use jpa_domain as domain;
pub use jpa_kernel as kernel;

/// WP-P5-010 GC 四组指标（Stage 6.1）。
pub mod metric;

/// WP-P5-011 GC 效率与跨域关联（Stage 6.2）。
pub mod efficiency;

/// Stage 6.3 GC 差分（复用 domain 侧 `ComparabilityVerdict`，入口不可绕过）。
pub mod diff;

#[cfg(test)]
mod tests {
    /// 源码不得引用 parser 层私有实现（JPA-09-003 §5.3 禁 Analysis → Parser）。
    #[test]
    fn crate_does_not_reach_the_parser_layer() {
        assert_no_identifier_in_shipped_source("jpa_parser_");
    }

    /// 源码不得引用兄弟 analysis crate（JPA-09-003 §5.3 禁 Analysis A→B）。
    ///
    /// 兄弟 analysis crate 互不可见在依赖图层面由
    /// `application/tests/architecture_guard.rs` 的
    /// `analysis_crates_do_not_reach_each_other_or_the_parser_layer` 守（读
    /// cargo metadata 真实图）；这里守的是**即使依赖被放行**（例如 Stage 6 有人
    /// 图省事往 Cargo.toml 里加一行并同步改守护）源码也不该出现跨域引用。两层
    /// 判据不同，故允许重叠——P5 计划风险表「GC 与内存跨域建边」一行要求的正是
    /// 「拓扑 + 手工 grep 双保险」，本函数是那条 grep 的可执行版本。
    #[test]
    fn crate_does_not_reach_sibling_analysis_crates() {
        assert_no_identifier_in_shipped_source("jpa_analysis_memory");
        assert_no_identifier_in_shipped_source("jpa_analysis_cpu");
        assert_no_identifier_in_shipped_source("jpa_analysis_method");
    }

    /// 扫描函数本身不得空转：`walk()` 返回空时上面两条断言恒真（P4 已抓到同类假绿）。
    #[test]
    fn the_source_scan_is_not_vacuous() {
        let files = walk();
        assert!(
            !files.is_empty(),
            "src/ 下没扫到任何 .rs 文件，禁边用例全部处于空转状态"
        );
        assert!(
            files
                .iter()
                .any(|path| path.file_name().map(|n| n == "lib.rs").unwrap_or(false)),
            "扫描必须覆盖 crate 根文件，实际 {files:?}"
        );
    }

    fn assert_no_identifier_in_shipped_source(forbidden: &str) {
        for entry in walk() {
            let Ok(raw) = std::fs::read_to_string(&entry) else {
                continue;
            };
            // 两道截断：① 整段截掉 `#[cfg(test)]` 之后的测试代码（禁止词的字面量
            // 就写在本函数里）；② 逐行截掉注释——crate 文档必须能把禁令说清楚
            // （「不 use jpa_analysis_memory::」这类披露只能写在注释里），而本用例
            // 要抓的是**真实代码引用**，把文档当违例只会逼人删掉披露文字。
            let text = raw
                .split("#[cfg(test)]")
                .next()
                .unwrap_or(raw.as_str())
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !text.contains(forbidden),
                "{} 直接引用了禁止层 `{forbidden}`（跨层共享只能经 domain 对象）",
                entry.display()
            );
        }
    }

    fn walk() -> Vec<std::path::PathBuf> {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&root) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk_at(&path));
            } else if path.extension().map(|ext| ext == "rs").unwrap_or(false) {
                out.push(path);
            }
        }
        out
    }

    fn walk_at(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(root)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().map(|ext| ext == "rs").unwrap_or(false))
                    .collect()
            })
            .unwrap_or_default()
    }
}
