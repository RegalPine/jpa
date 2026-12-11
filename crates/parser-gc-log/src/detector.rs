//! §9.3 阶段 1 格式识别：Unified（JDK 9+）与 Legacy（JDK 8）两代判据。

/// GC 日志世代（§9.1 点名的两类格式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcLogGeneration {
    /// JDK 9+ Unified Logging（`[时间][uptime][级别][标签]` 装饰器前缀）
    Unified,
    /// JDK 8 及以前的传统格式（`1.234: [GC (cause) …]`）
    Legacy,
}

impl GcLogGeneration {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            GcLogGeneration::Unified => "UNIFIED",
            GcLogGeneration::Legacy => "LEGACY",
        }
    }
}
