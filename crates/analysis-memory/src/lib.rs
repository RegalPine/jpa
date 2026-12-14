//! `jpa-analysis-memory` —— 内存对象图分析（JPA-04-004 对象图、JPA-04-005 支配树与引用链）。
//!
//! ## 本 crate 当前的交付状态
//!
//! **这是 P5 计划 Stage 1 的脚手架**，只交付「依赖面 + 资源预算口径」两件事；
//! 算法模块随 Stage 4~5 落地，逐 WP 对应如下：
//!
//! | WP | 主题 | 模块 | 交付轮 |
//! |---|---|---|---|
//! | WP-P5-005 | 紧凑索引对象图 + 虚拟超级根 | `graph.rs` | Stage 4.1 |
//! | WP-P5-006 | 对象 → GC Root 引用路径（nearest/all/to_root_group） | `paths.rs` | Stage 4.2 |
//! | WP-P5-007 | Lengauer-Tarjan 支配树 + Retained Size | `dominator.rs` | Stage 5.1 |
//! | WP-P5-008 | 类直方图 / 大对象 / ClassLoader 保留量 | `hotspot.rs` | Stage 5.2 |
//! | WP-P5-009 | 泄漏候选（只出候选，永不出结论） | `leak.rs` | Stage 5.3 |
//!
//! ## 三条分层纪律（不是偏好，是被守护测试钉住的边界）
//!
//! 1. **算法不住 `domain`**。`crates/domain/src/lib.rs` 硬约束 1 禁止领域层出现
//!    启发式判定与阈值比较，因此支配树、retained、泄漏候选一律在本 crate；
//!    `domain::memory` 只持有快照事实与不变量（P5 计划 Rejected Alternatives 第 3 条）。
//! 2. **不 `use jpa_analysis_gc::`，也不 `use jpa_analysis_cpu::`**。跨 analysis
//!    crate 的共享一律以 `domain` 对象为参数（`JPA-09-003` §5.3 禁 Analysis A→B、
//!    P5 裁定 §7）。差分口径复用 `domain::profile::ComparabilityVerdict`，
//!    **不新建第二套 verdict**（`JPA-09-005` §5.2 明令）。
//! 3. **纯函数 + 显式 `merge` 幺半 + 单线程确定序**，沿用 P4 `analysis-cpu` 范式；
//!    排序统一按 `(键升序)`，保证跨轮可复现（P4 已立同款纪律）。
//!
//! ## 资源口径：本 crate 的一切预算以 POC-09 实测为准
//!
//! P5 裁定 §4 把「16 GiB RAM」定为本轮最硬上界，`domain::memory::HeapObject`
//! 只允许出现在落库边界，不得常驻千万级副本。下面的常量是 POC-09 `resource`
//! 子命令的实测结论，**取证见 `poc/reports/POC-09-实验报告.md` §11.3~§11.4**、
//! 原始件 `poc/reports/data/POC-09-resource-h2h3.txt` 的 `R-FIT` / `R-BIND` 行。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub use jpa_domain as domain;
pub use jpa_kernel as kernel;

/// WP-P5-005 紧凑索引对象图（Stage 4.1）。
pub mod graph;

/// WP-P5-006 对象 → GC Root 引用路径（Stage 4.2）。
pub mod paths;

/// WP-P5-007 Lengauer-Tarjan 支配树 + Retained Size（Stage 5.1）。
pub mod dominator;

/// WP-P5-008 类直方图 / 大对象 / 大集合 / ClassLoader 保留量（Stage 5.2）。
pub mod hotspot;

/// WP-P5-009 泄漏候选（只出候选，永不出结论）（Stage 5.3）。
pub mod leak;

/// M3 跨 dump 横向对比（类直方图 diff / 候选形状配对 / 占比走势）。
pub mod timeline;

/// M4 单例类实例数观察（咨询性列表，**不进** `leak` 启发式）。
pub mod singleton;

/// 图节点成本口径（POC-09 实测）。
///
/// 这里同时保留**两个口径**并要求调用方显式选择，是本轮抓到的一处假绿的直接后果：
/// POC-09 的 `R-FIT` 用最小二乘拟合 `bytes = c0 + cn·n + ce·e`，而合成曲线每个数据
/// 点都是 2 条边，于是 `n` 与 `e` 完全共线、两个系数在数学上不可分辨，且 `cn` 只是
/// CSR + Lengauer-Tarjan 的**解析口径下限**（不含 objId→索引映射、shallow 表、
/// 类名表、解析暂存）。拿 `cn` 单独反推上界会系统性乐观——本机实测乐观 **5.6 倍**
/// （27.4 B/节点 vs 153.0 B/节点）。登记为 P5 入口文档 **D-85 / R-46**。
pub mod budget {
    /// **保守口径**：累计 high-water / 对象数，取 H3 最大档实测值（字节/节点）。
    ///
    /// 来源：`heap-jdk21-default.hprof` 的 `n = 11 094 134`、
    /// 累计峰值 `1 697 351 897 B` ⇒ `153.0 B/节点`。**产品侧的预算判定默认走这一档。**
    pub const BYTES_PER_NODE_CONSERVATIVE: f64 = 153.0;

    /// **乐观口径（解析下限，禁止用于对外承诺）**：`R-FIT` 拟合的 `cn`。
    ///
    /// 保留它是为了能对账，而不是为了拿来算上界；引用前必须同时打印
    /// [`BYTES_PER_NODE_CONSERVATIVE`] 并标注口径（R-46 的缓解措施）。
    pub const BYTES_PER_NODE_PARSE_ONLY: f64 = 27.4;

    /// 分析层预算上限（字节）：8 GiB，对应 POC-09 `resource.rs` 的 `BOUND_ANALYSIS`。
    pub const ANALYSIS_BUDGET_BYTES: u64 = 8 * 1024 * 1024 * 1024;

    /// 整机上限（字节）：16 GiB，对应 POC-09 `resource.rs` 的 `BOUND_MACHINE`。
    pub const MACHINE_LIMIT_BYTES: u64 = 16 * 1024 * 1024 * 1024;

    // 预算与上限的大小关系放到**编译期**：两常量写反（分析预算 ≥ 整机上限）根本
    // 过不了编译，比运行期断言更早，也不会像 `assert!(A < B)` 那样被 clippy
    // `assertions_on_constants` 判为无价值断言（clippy 的建议同方向）。
    const _: () = assert!(ANALYSIS_BUDGET_BYTES < MACHINE_LIMIT_BYTES);

    /// 按给定口径推算 `limit` 字节内可容纳的对象数上界。
    ///
    /// 只算节点：边/节点比在真实 dump 上是 H3 实测的 `1.76`，把它做成入参而不是
    /// 常量，是因为该比值随负载强烈变化（POC-09 §12 第 5 条限制），写死等于假装知道。
    ///
    /// 注意与 POC-09 的 `R-BIND` 行会有 **0.05% 量级**的差：那边用的是未取整的
    /// 每节点成本 `1 697 351 897 / 11 094 134 = 152.99544`，本常量是上报用的
    /// `153.0`。取整而不是拿原值，是为了让预算常量在代码里可解释、可 grep。
    pub fn max_nodes(limit_bytes: u64, bytes_per_node: f64) -> u64 {
        // 成本为 0 或非法时不返回「无限」：返回 0 让调用方一眼看出配置错了。
        if !bytes_per_node.is_finite() || bytes_per_node <= 0.0 {
            return 0;
        }
        (limit_bytes as f64 / bytes_per_node).floor() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::budget::*;

    #[test]
    fn the_conservative_bound_is_the_smaller_node_count() {
        // 两口径必须给出**不同**上界，且保守档更小——这条断言防的是「把两值写反」。
        let conservative = max_nodes(MACHINE_LIMIT_BYTES, BYTES_PER_NODE_CONSERVATIVE);
        let parse_only = max_nodes(MACHINE_LIMIT_BYTES, BYTES_PER_NODE_PARSE_ONLY);
        assert!(
            conservative < parse_only,
            "保守口径 {conservative} 必须小于解析口径 {parse_only}，否则 D-85 的修正失效"
        );
        // 与 POC-09 报告 §11.4 的 R-BIND 行对齐（16 GiB ≈ 112 290 074 节点）。
        // 容差 0.1%：本 crate 把每节点成本取整为 153.0，PoC 用的是 152.99544。
        let tolerance = 112_290_074f64 * 0.001;
        assert!(
            (conservative as f64 - 112_290_074f64).abs() <= tolerance,
            "16 GiB 保守上界应≈ 112 290 074 节点（±0.1%），实测 {conservative}"
        );
    }

    #[test]
    fn the_analysis_budget_is_strictly_below_the_machine_limit() {
        // 大小关系本身在 `budget` 里是编译期恒等（`const _: () = assert!(…)`），
        // 本用例守的是它得**传导到容量**：预算更小则可容纳节点数必须更小。
        let analysis = max_nodes(ANALYSIS_BUDGET_BYTES, BYTES_PER_NODE_CONSERVATIVE);
        let machine = max_nodes(MACHINE_LIMIT_BYTES, BYTES_PER_NODE_CONSERVATIVE);
        assert!(
            analysis < machine,
            "预算更小则容量必须更小：{analysis} vs {machine}"
        );
        // 线性性：预算翻倍容量翻倍（只允许 floor 带来的 ±1 差）。
        assert!(
            machine - analysis * 2 <= 1,
            "口径里不得混进与节点数无关的常量项：analysis={analysis} machine={machine}"
        );
        // 与 POC-09 的 8 GiB 行对齐（≈ 56 145 037）。
        assert!(
            (analysis as f64 - 56_145_037f64).abs() <= 56_145_037f64 * 0.001,
            "8 GiB 保守上界应≈ 56 145 037（±0.1%），实测 {analysis}"
        );
    }

    #[test]
    fn a_zero_or_non_finite_cost_is_refused_rather_than_unbounded() {
        // 0 / 负数 / NaN / Infinity 一律返回 0，不得返回「无限」也不是 panic。
        assert_eq!(max_nodes(MACHINE_LIMIT_BYTES, 0.0), 0);
        assert_eq!(max_nodes(MACHINE_LIMIT_BYTES, -1.0), 0);
        assert_eq!(max_nodes(MACHINE_LIMIT_BYTES, f64::NAN), 0);
        assert_eq!(max_nodes(MACHINE_LIMIT_BYTES, f64::INFINITY), 0);
    }

    // —— 分层纪律自查（与 `analysis-cpu` / `analysis-gc` 同款写法）——

    /// 源码不得引用 parser 层私有实现（JPA-09-003 §5.3 禁 Analysis → Parser）。
    /// 图数据只能从已落库的 `domain::memory` 对象构建（WP-P5-004 的出口）。
    #[test]
    fn crate_does_not_reach_the_parser_layer() {
        assert_no_identifier_in_shipped_source("jpa_parser_");
    }

    /// 源码不得引用兄弟 analysis crate（JPA-09-003 §5.3 禁 Analysis A→B）。
    ///
    /// 依赖图层面的禁边住在 `application/tests/architecture_guard.rs` 的
    /// `analysis_crates_do_not_reach_each_other_or_the_parser_layer`；本用例是
    /// P5 计划风险表要求的「手工 grep 双保险」的可执行版本，两层判据不同故允许重叠。
    #[test]
    fn crate_does_not_reach_sibling_analysis_crates() {
        assert_no_identifier_in_shipped_source("jpa_analysis_gc");
        assert_no_identifier_in_shipped_source("jpa_analysis_cpu");
        assert_no_identifier_in_shipped_source("jpa_analysis_method");
    }

    /// 扫描本身不得空转：`walk()` 返回空时上面两条断言恒真。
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
            // 就写在本函数里）；② 逐行截掉注释——crate 文档必须能把禁令说清楚，
            // 而本用例要抓的是**真实代码引用**。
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
