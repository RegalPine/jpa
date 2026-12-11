//! `jpa-desktop` 二进制入口（JPA-06-001、WP-P1-010）。
//!
//! 这里只做两件事：安装计数分配器、把 [`jpa_app_desktop::run`] 接到 `main`。
//! 自动化测试永不经过本文件，因此 CI 不会弹出真实窗口。

/// 安装带字节计数的全局分配器（WP-P1-007）。
///
/// 与 CLI 同一口径：内存双源对照的第二来源只能由二进制入口提供，
/// 装在库里的话任何 `use jpa_app_desktop` 的宿主进程都会被劫持。
#[global_allocator]
static ALLOCATOR: jpa_kernel::CountingGlobalAllocator = jpa_kernel::CountingGlobalAllocator::new();

fn main() -> eframe::Result<()> {
    jpa_app_desktop::run()
}
