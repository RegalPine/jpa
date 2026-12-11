//! 可视化数据模型（EPIC-P4-03 / WP-P4-007~009，JPA-04-003、JPA-02-003 §12/§13）。
//!
//! **本 crate 零 egui**（JPA-09-003 §4.7「可视化数据模型不直接依赖 egui Widget」）。
//! 这不是洁癖而是两个可验证的收益：
//!
//! 1. CLI 无 GUI 也能出火焰图——`jpa cpu analyze --flame-svg` 直接消费本 crate 的
//!    [`crate::model`] 与导出，不需要拉起桌面窗口；
//! 2. 绘制留在 `app-desktop`，那一侧的 `flame.rs` 只把本 crate 算好的矩形画成
//!    widget 层的填充矩形，于是「布局是否正确」是可单测的纯输入输出问题，
//!    而不是只能靠截图肉眼判断。
//!
//! POC-10 的渲染实测（`poc/reports/POC-10-实验报告.md` §10）决定了本 crate 的
//! 结构约束：10 万与 100 万节点下帧时解耦成立（最差 0.22 ms），条件是
//! **分层聚合到像素阈值以下 + 视口裁剪 + 后台建树**。因此：
//!
//! - 宽度只允许是「聚合权重」或「显式声明的估计值」，禁止用节点数冒充宽度（§13.4）；
//! - 布局必须暴露**视口可见区**（JPA-04-003 §8.7），否则 app-desktop 无从裁剪；
//! - 差分入口的第一个参数强制 [`ComparabilityVerdict`]：非 COMPARABLE 一律拒出树，
//!   把「可比性校验前置」做成类型不可绕过（JPA-02-003 §12.3）。
//!   该类型住在 `domain::profile`（Stage 5.0），不放本 crate 也不放任一分析 crate，
//!   否则火焰图差分与性能差分各写一套口径。
//!
//! 落地位置：`flame`（WP-P4-007）、`layout`（§7/§8）、`diff`（WP-P4-009 计算部分）、
//! `export::{json,svg}`（§14）。
//!
//! P8 增两个模块，且**只增数据模型与纯函数**（入口文档 **O2**：无 egui Widget，
//! 遵 `JPA-09-003 §4.7`）：`evidence`（`JPA-04-012 §24.2` 证据图谱的七类节点与五种边、
//! `§24.5` 的五项认识论地位，第四、五项从 `ConclusionStatus` 派生，见 **D-291**）与
//! `compare`（`§24.3` 假设比较视图的七维表格）。
//! 绘制与交互留在 `app-desktop`，理由与本 crate 的火焰图同——「图上有哪些节点、
//! 每条边属于哪一型、七维里哪一维没填」必须是可单测的纯输入输出问题，而不是只能
//! 靠截图肉眼判断。两个模块都只吃 `jpa-kernel` + `jpa-domain` 的类型，不碰 analysis：
//! 引擎产物由组合根（`application`）投影进来，否则可视化会反向依赖分析层。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod compare;
pub mod diff;
pub mod evidence;
pub mod export;
pub mod flame;
pub mod layout;

/// 本模型的口径版本（§5.1 `AnalysisVersion`、§13.6 缓存键的一维）。
///
/// 它必须进导出物：同一份数据在不同布局/差分口径下得到的图不一样，
/// 没有版本号就无法判断两张图能不能直接对比。
pub const ANALYSIS_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 模型层的稳定常量（Stage 5 的 `flame` / `layout` / `diff` 之前的地基）。
pub mod model {
    /// 一个火焰图节点可绘制的**最小像素宽度**：低于此值必须并入父节点。
    ///
    /// 这是 POC-10 用于「节点数上界 ≈ 像素宽 / MIN_NODE_PX × 深度」的那个阈值，
    /// 也是 app-desktop 分层聚合的判据。做成常量而不是散落的魔法数：帧时与节点数
    /// 解耦这一条结论成立与否，取决于所有聚合点用同一个阈值。
    pub const MIN_NODE_PX: u32 = 2;

    // 编译期就把「阈值为 0 → 聚合永不收敛」这条钉死：不靠测试被跑到，
    // 改坏常量的那一刻就编译不过。
    const _: () = assert!(
        MIN_NODE_PX >= 1,
        "阈值为 0 会让分层聚合永不停止，节点数无界"
    );

    /// 差分着色的枚举档位（JPA-04-003 §12 着色语义，不含颜色值——颜色属 UI）。
    pub const DIFF_BANDS: [&str; 5] = ["ADDED", "REMOVED", "INCREASED", "DECREASED", "UNCHANGED"];
}

#[cfg(test)]
mod tests {
    use super::model::{DIFF_BANDS, MIN_NODE_PX};

    #[test]
    fn pixel_threshold_is_positive_so_aggregation_terminates() {
        // 阈值本身的正数性由 `model` 里的 `const _: () = assert!(..)` 在编译期保证；
        // 这里守的是它换算成像素预算后的量级仍然有收敛意义（POC-10 §10 的前提）。
        let budget = 1920usize / MIN_NODE_PX as usize;
        assert!(
            budget < 1920 && budget > 0,
            "按屏宽 1920 算出的单行节点上界应远小于宽度，否则聚合没有收敛效果"
        );
    }

    #[test]
    fn diff_bands_are_the_five_declared_states() {
        assert_eq!(DIFF_BANDS.len(), 5);
        assert_eq!(DIFF_BANDS[0], "ADDED");
        let mut sorted = DIFF_BANDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), DIFF_BANDS.len(), "着色档位不得重复");
    }

    #[test]
    fn crate_is_egui_free() {
        // JPA-09-003 §4.7 的机器可检查形式：源码里不得出现 egui 的引用语法。
        // Cargo.toml 那一侧由架构守护（读 cargo metadata 真实依赖图）守住，
        // 这里守的是「即使有人把 egui 塞进依赖，代码也不许已经开始用它」。
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in rust_files(&root) {
            let Ok(raw) = std::fs::read_to_string(&entry) else {
                continue;
            };
            // 同上：本守护写在 `#[cfg(test)]` 里，截掉自己才不把禁止词字面量
            // 读成违例。依赖面的硬门仍由架构守护读 cargo metadata 真实图守住。
            let text = raw
                .split("#[cfg(test)]")
                .next()
                .unwrap_or(raw.as_str())
                .to_string();
            for forbidden in ["use egui", "egui::", "eframe"] {
                assert!(
                    !text.contains(forbidden),
                    "{} 出现了 {forbidden}：可视化模型层不得依赖 widget 层",
                    entry.display()
                );
            }
        }
    }

    fn rust_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        // 必须递归：`src/export/` 是子目录，不递归就会让新增文件默默在守护之外。
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().map(|ext| ext == "rs").unwrap_or(false) {
                    found.push(path);
                }
            }
        }
        found
    }
}
