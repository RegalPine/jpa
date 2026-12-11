//! CPU 采样分析层（EPIC-P4-02 / WP-P4-004~006，JPA-02-003 §13、§18）。
//!
//! 本 crate 是 P4 分析层的第一个 crate，因此它同时确立三个后续 crate 要沿用的范式
//! （计划 §关键裁定 3：本轮**不建 `analysis-core`**，共享的是 domain 类型而不是
//! 分析实现）：
//!
//! 1. **纯函数**：模块不持全局状态、不做 IO、不 spawn 线程。并行由 application 层
//!    把样本分片投 `task::CpuPool` 再 fold（JPA-09-004 POC-08 实测：默认并行度
//!    `min(4, 逻辑核/2)`，绝不沿用 `available_parallelism()`）。
//! 2. **显式 merge 幺半**：`absorb(&Sample)` + `merge(Self, Self) -> Option<Self>`，
//!    顺序无关；`merge` 返回 `None` 就是「不可相加」，用类型而不是文档堵死
//!    CPU/wall、不同 WeightSemantics、跨 Recording 的混聚（§18、§13.4）。
//! 3. **单一入口在 domain**：求和判据只走 `AggregationContext::may_sum_with`
//!    （`domain/src/profile.rs:1709`）与 `SampleWeight::summable_with`；
//!    身份判据只走 `Frame::identity_is_admissible` / `MethodIdentity::is_admissible`。
//!    本 crate 不重新定义任何 `WeightSemantics` 等价物。
//!
//! 落地位置见 `README.md` 的模块表；当前是 Stage 1 脚手架，算法在 Stage 3 写入。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

/// 四维分片聚合（WP-P4-004）：线程/方法/栈/时间窗，`absorb` + `merge` 幺半。
pub mod aggregate;
/// 聚合上下文与加性 wrapper（WP-P4-004 前置）：`Sum` 是本 crate 唯一的求和入口 。
pub mod context;
/// 热点 Top-N（WP-P4-006）：线程/方法/类/调用栈四轴，固定堆选择 + 显式分母 + caveat。
pub mod hotspot;
/// Self/Total 指标与 inclusive 树（WP-P4-005）：两套数字 + 显式分母 + 树形恒等式核对。
pub mod metric;
/// Profile 质量检测（WP-P4-003）：丢样 / 时间异常 / 栈缺失 / 权重异常四维，只记录观测值不打分。
pub mod quality;

#[cfg(test)]
mod tests {
    use super::context::ORDER_RULE;

    #[test]
    fn ordering_rule_is_documented_once() {
        assert_eq!(ORDER_RULE, "WEIGHT_DESC_KEY_ASC");
    }

    #[test]
    fn crate_does_not_reach_the_parser_layer() {
        // 依赖面守护在 `application/tests/architecture_guard.rs` 里逐包做（读
        // cargo metadata 的真实图），这里只钉一件它管不到的事：源码里不得出现
        // `jpa_parser_` 标识符（§5.3 禁 Analysis → Parser 私有实现）。
        for entry in walk() {
            let Ok(raw) = std::fs::read_to_string(&entry) else {
                continue;
            };
            // 只扫被测代码本体：本守护自身写在 `#[cfg(test)]` 里，整段截掉才不会
            // 把「禁止词的字面量」读成一次违例（依赖面的硬门在架构守护读
            // cargo metadata 真实图，那里连 dev-dependency 都管）。
            let text = raw
                .split("#[cfg(test)]")
                .next()
                .unwrap_or(raw.as_str())
                .to_string();
            assert!(
                !text.contains("jpa_parser_"),
                "{} 直接引用了 parser 层私有实现（应经 domain 对象接收数据）",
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
