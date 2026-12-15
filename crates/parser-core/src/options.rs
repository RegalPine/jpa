//! 解析选项（JPA-07-004 §4.5、§15.4、§17.2/§17.3）。
//!
//! 两点容易被忽略的规范约束在这里被硬性实现：
//!
//! - **宽容模式不得放松安全限制**（§15.4 末句）：`strict_mode = false` 只改变
//!   「遇到错误是否继续」，不改变任何上限；因此 [`ParseOptions::lenient`] 复用
//!   同一组限额，测试钉住这一点。
//! - **指纹必须覆盖全部限额**（§5.3 恢复、§19.3 可重复性）：限额变了还沿用旧
//!   断点，就会用一套从未验证过的参数继续写数据。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::error::{ParserError, ParserResult};

const MIB: u64 = 1024 * 1024;

/// 解析选项（JPA-07-004 §4.5，9 项 + 恢复/取消 2 项扩展）。
#[derive(Debug, Clone)]
pub struct ParseOptions {
    /// 严格模式：结构错误即停止、未知关键字段拒绝（§15.4）
    pub strict_mode: bool,
    /// 允许部分结果（§18.3）
    pub allow_partial: bool,
    /// 校验和校验（raw 层已登记指纹时执行）
    pub validate_checksum: bool,
    /// 单条记录最大字节数（§17.3）
    pub max_record_size: u64,
    /// 最大嵌套深度（栈/引用层级，§17.3）
    pub max_nesting_depth: u32,
    /// 单个字符串最大字节数（§17.3）
    pub max_string_length: u64,
    /// 可累计的错误条数，超出即终止（§15.4 宽容模式的「记录每个错误」有界）
    pub max_errors: u64,
    /// 每批记录数（下游批写的 flush 粒度）
    pub batch_size: usize,
    /// 解析过程内存上限（§16.1 资源可控）
    pub memory_limit_bytes: u64,
    /// 取消标志（§5.1 的 CANCELLED 状态由此驱动，不靠超时猜）
    pub cancel: Arc<AtomicBool>,
    /// 断点偏移（§5.3 恢复；必须由调用方校验输入指纹后才填入）
    pub resume_offset: Option<u64>,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            // 默认宽容：导入历史数据时「先拿到能拿的」比「一错全废」更符合用途，
            // 但前提是每条降级都被记录（见 `allow_partial` 与 issue 上报）。
            strict_mode: false,
            allow_partial: true,
            validate_checksum: true,
            max_record_size: 16 * MIB,
            max_nesting_depth: 64,
            max_string_length: 4 * MIB,
            max_errors: 1_000,
            batch_size: 4_096,
            memory_limit_bytes: 256 * MIB,
            cancel: Arc::new(AtomicBool::new(false)),
            resume_offset: None,
        }
    }
}

impl ParseOptions {
    /// 严格模式：结构错误停止、未知关键字段拒绝、不允许部分结果（§15.4）。
    pub fn strict() -> Self {
        Self {
            strict_mode: true,
            allow_partial: false,
            ..Self::default()
        }
    }

    /// 宽容模式：**限额与默认完全一致**，只放宽「是否继续」。
    pub fn lenient() -> Self {
        Self {
            strict_mode: false,
            allow_partial: true,
            ..Self::default()
        }
    }

    /// 自检配置本身是否自洽（§4.5「必须存在合理默认值」）。
    pub fn validate(&self) -> ParserResult<()> {
        if self.batch_size == 0 {
            return Err(ParserError::InvalidRecord(
                "batch_size 不得为 0（会造成永不 flush 的静默丢数）".to_string(),
            ));
        }
        if self.max_record_size == 0 || self.max_string_length == 0 {
            return Err(ParserError::InvalidRecord(
                "记录/字符串上限为 0 会让任何输入都判为越界".to_string(),
            ));
        }
        if self.max_record_size > self.memory_limit_bytes {
            return Err(ParserError::InvalidRecord(format!(
                "单记录上限 {} 超过内存上限 {}，限额互相矛盾",
                self.max_record_size, self.memory_limit_bytes
            )));
        }
        if self.max_errors == 0 {
            return Err(ParserError::InvalidRecord(
                "max_errors 为 0 等价于禁止任何 issue，应改用 strict_mode".to_string(),
            ));
        }
        Ok(())
    }

    /// 单记录长度守卫（§17.3）。
    pub fn guard_record_size(&self, size: u64, offset: u64) -> ParserResult<()> {
        if size > self.max_record_size {
            return Err(ParserError::ResourceLimitExceeded(format!(
                "记录长度 {size} 字节超过上限 {}",
                self.max_record_size
            ))
            .with_location(Some(offset), None));
        }
        if size == 0 {
            return Err(ParserError::InvalidRecord("记录长度不得为 0".to_string())
                .with_location(Some(offset), None));
        }
        Ok(())
    }

    /// 嵌套深度守卫（§17.3）。
    pub fn guard_depth(&self, depth: u32) -> ParserResult<()> {
        if depth > self.max_nesting_depth {
            return Err(ParserError::ResourceLimitExceeded(format!(
                "嵌套深度 {depth} 超过上限 {}",
                self.max_nesting_depth
            )));
        }
        Ok(())
    }

    /// 字符串长度守卫（§17.3）。
    pub fn guard_string_length(&self, length: u64) -> ParserResult<()> {
        if length > self.max_string_length {
            return Err(ParserError::ResourceLimitExceeded(format!(
                "字符串长度 {length} 超过上限 {}",
                self.max_string_length
            )));
        }
        Ok(())
    }

    /// 错误预算是否已耗尽（超出即应终止任务而不是无限堆 issue）。
    pub fn errors_exhausted(&self, seen: u64) -> bool {
        seen >= self.max_errors
    }

    /// 是否已请求取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// 取消句柄（供任务层设置标志）。
    pub fn cancellation_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// 选项指纹（§5.3「解析选项指纹」、§19.3「Parser Configuration Hash」）。
    ///
    /// 逐字段拼定长文本再取 SHA-256，不用 `serde_json`：字段顺序必须稳定，
    /// 而 JSON 序列化在此结构上没有保证，指纹抖动会让恢复判定误报「输入变了」。
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(format!(
            "strict={};partial={};checksum={};record={};depth={};string={};errors={};batch={};memory={}",
            self.strict_mode,
            self.allow_partial,
            self.validate_checksum,
            self.max_record_size,
            self.max_nesting_depth,
            self.max_string_length,
            self.max_errors,
            self.batch_size,
            self.memory_limit_bytes,
        ));
        let digest = hasher.finalize();
        // 十六进制编码不逐字节 `format!` 出临时 `String`（原先 32 次分配）。
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest.iter() {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_self_consistent() {
        ParseOptions::default().validate().unwrap();
        ParseOptions::strict().validate().unwrap();
        ParseOptions::lenient().validate().unwrap();
    }

    #[test]
    fn zero_batch_size_is_refused_because_it_silently_drops() {
        let options = ParseOptions {
            batch_size: 0,
            ..ParseOptions::default()
        };
        let error = options.validate().unwrap_err();
        assert!(matches!(error, ParserError::InvalidRecord(text) if text.contains("batch_size")));
    }

    #[test]
    fn lenient_mode_keeps_every_safety_limit() {
        // §15.4 末句：宽容模式不得忽略安全限制
        let default = ParseOptions::default();
        let lenient = ParseOptions::lenient();
        assert_eq!(lenient.max_record_size, default.max_record_size);
        assert_eq!(lenient.max_nesting_depth, default.max_nesting_depth);
        assert_eq!(lenient.max_string_length, default.max_string_length);
        assert_eq!(lenient.memory_limit_bytes, default.memory_limit_bytes);
        assert_eq!(
            lenient.fingerprint(),
            default.fingerprint(),
            "默认值与 lenient() 只差在模式位，指纹必须一致"
        );
    }

    #[test]
    fn fingerprint_changes_when_any_limit_changes() {
        let base = ParseOptions::default();
        let changed = ParseOptions {
            max_errors: base.max_errors + 1,
            ..ParseOptions::default()
        };
        assert_ne!(base.fingerprint(), changed.fingerprint());
        assert_eq!(base.fingerprint().len(), 64, "SHA-256 十六进制");
    }

    #[test]
    fn guards_report_which_limit_was_hit() {
        let options = ParseOptions {
            max_record_size: 128,
            ..ParseOptions::default()
        };
        assert!(options.guard_record_size(64, 0).is_ok());
        let too_long = options.guard_record_size(4096, 88).unwrap_err();
        assert!(
            matches!(too_long, ParserError::ResourceLimitExceeded(text) if text.contains("4096"))
        );
        // 0 长度是格式问题而不是资源问题，分类不能混
        assert!(matches!(
            options.guard_record_size(0, 12),
            Err(ParserError::InvalidRecord(_))
        ));
        assert!(matches!(
            options.guard_depth(999),
            Err(ParserError::ResourceLimitExceeded(_))
        ));
    }

    #[test]
    fn cancellation_is_shared_through_the_arc() {
        let options = ParseOptions::default();
        let flag = options.cancellation_flag();
        assert!(!options.is_cancelled());
        flag.store(true, Ordering::Relaxed);
        assert!(options.is_cancelled(), "任务层置位必须能被解析循环立即看到");
    }
}
