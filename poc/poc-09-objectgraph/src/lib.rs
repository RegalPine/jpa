//! POC-09：对象图与支配树验证（JPA-09-004 §12）。
//!
//! 三臂（P5 裁定 §2）：① 合成件真值内生（`tests/golden/memory/synthetic-h0-*.yaml`
//! 的逐节点 Shallow/idom/Retained 与 hops）；② 独立 Python 参考实现
//! （`reference/dominator_ref.py`，含定义法暴力校验）；③ 本 Rust 臂。

pub mod alloc;
pub mod cross;
pub mod dominator;
pub mod facets;
pub mod graph;
pub mod paths;
pub mod resource;
pub mod run;
pub mod selftest;

// 必须**装上**计数分配器：`alloc::Counting` 写好了却没注册，于是 `peak_bytes()`
// 恒为 0，资源表里「峰值 ≤ 8 GiB → peak=0 B」这类行是恒真断言（假绿，发现⑩）。
// 放在 lib.rs 而不是 main.rs：`cargo test --lib` 生成的测试可执行文件也要吃到同一
// 个分配器，否则库内测试与 CLI 两条臂的峰值口径不一致。
#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting;
