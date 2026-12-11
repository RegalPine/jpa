//! POC-10：Profile 聚合与火焰图验证（`JPA-09-004` §13）。
//!
//! 要回答的问题有三句，按风险从高到低排：
//!
//! 1. **Self/Total 到底算得对不对**（§13.5）——唯一裁判是 Stage 0.1 人工构造的
//!    已知栈期望表 `tests/golden/profile/*.yaml`，逐帧对数字，不写「看起来对」。
//! 2. **五条语义约束是不是被类型堵死了，而不是被文档堵着**（§13.4）——不同权重
//!    语义不相加、不同采样周期不比原始 count、CPU 与 wall 分开、差分基线必须可比、
//!    火焰图宽度只能来自聚合权重或声明的估计值。每条都要有**负例**证明它会拒。
//! 3. **十万级节点的火焰图画不画得动**（本 PoC 的高风险缺口，POC-15 §14 未验）——
//!    结论直接决定 WP-P4-008 的实现形态，故它是硬性通过项而非附带观察。
//!
//! ## 口径（写死为约定，期望表据此生成，代码不得各猜各的）
//!
//! - **Frame Aggregation**（按名聚合）：`Total(f)` = 「帧链中出现 f」的栈的权重之和，
//!   **每条栈只计一次**（递归臂因此不会把一份权重数两遍）；`Self(f)` = 「以 f 为叶子」
//!   的栈的权重之和。恒等式 `Self(f) + Σ(子树 Self) == Total(f)`、`Σ Self == total_weight`。
//! - **Flame Tree**（按路径建树）：节点 = `(父路径, 帧名)`，`Total(node)` = 经过该节点的
//!   栈权重之和；恒等式 `Total(node) == Self(node) + Σ Total(child)`。递归折叠开关会
//!   改变树的形状，两种形态都断言、都在报告里出数——这就是「递归 vs 数据环路可区分」
//!   在聚合侧的落点。
//! - 两套口径**同时成立**才是真的对：只在其中一套上凑出期望数字，换一棵树就会崩。
//!
//! 模块划分：
//! - [`golden`]　期望表解析（含 `frames:` 子树与 `differential_verdicts` 列表）
//! - [`normalize`]　§13.3 Stack Normalization（折叠/剔除/根节点，逐项留计数）
//! - [`aggregate`]　§13.3 Stack/Frame Aggregation + Self/Total/百分比（幺半 merge）
//! - [`flame`]　§13.3 Flame Graph Tree + 布局（宽度/排序/像素预算/视口裁剪）
//! - [`diff`]　§13.3 Differential Flame Graph + §12.3 可比性四态前置
//! - [`render`]　egui 离屏帧循环（渲染可行性专项）
//! - [`report`]　§13.2/§13.3/§13.4/§13.5 判定表，JSON 与 console 同源

pub mod aggregate;
pub mod diff;
pub mod flame;
pub mod golden;
pub mod normalize;
pub mod render;
pub mod report;

/// 屏幕尺寸（与 POC-15 同一口径：1600×900 的逻辑屏，帧时才有可比性）。
pub const SCREEN: (f32, f32) = (1600.0, 900.0);

/// 每帧像素预算下限：宽度小于 1 px 的节点并入父节点（§8 风险表 607 的降级路径）。
pub const MIN_NODE_PX: f32 = 1.0;

pub use poc_05_profile::{read, redact, repo_root};

/// 中位数（毫秒），空集给 0——与 POC-15 的统计口径一致。
pub fn median_ms(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let m = s.len() / 2;
    if s.len() % 2 == 1 {
        s[m]
    } else {
        (s[m - 1] + s[m]) / 2.0
    }
}

/// 剔除冷启动帧后取最差（报告用「稳态最差帧」而不是平均帧，避免被冷启稀释）。
pub fn worst_ms(v: &[f64]) -> f64 {
    v.iter().skip(1).copied().fold(0.0f64, f64::max)
}

/// 当前进程的常驻集（bytes）。零外部依赖：走 `ps -o rss=`。
/// 返回 0 意味着**未测到**（平台/权限不支持），调用方不得把它当「无占用」。
pub fn rss_bytes() -> u64 {
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        })
        // ps 的 rss 单位是 KiB
        .map(|k| k * 1024)
        .unwrap_or(0)
}
