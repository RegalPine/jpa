//! 字符串编码（§6.2 第 3/6 项的字面基础）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.StringParser` + 其内部枚举
//! `StringParser.Encoding`。JDK 21 的取值与载荷：
//!
//! | 编码 | 名称 | 载荷 |
//! |---|---|---|
//! | 0 | `NULL` | 无 |
//! | 1 | `EMPTY_STRING` | 无 |
//! | 2 | `CONSTANT_POOL` | `long key`（varint），查字符串常量池 |
//! | 3 | `UT8_BYTE_ARRAY` | `int size` + size 个原始字节，按 UTF-8 解码 |
//! | 4 | `CHAR_ARRAY` | `int size` + size 个 **varint 字符**（`readChar()`） |
//! | 5 | `LATIN1_BYTE_ARRAY` | `int size` + size 个字节，按 ISO-8859-1 解码 |
//!
//! 坑（本轮实测踩过，写成用例钉住）：编码 4 **不是**定长 UTF-16BE 两字节，
//! 而是每字符一个 varint；按 2 字节定长读会整体偏移 n 字节，随后出现
//! 「未知字符串编码 0x79」之类的假症状。
//!
//! `resolve` 回调把「编码 2 查哪张表」的决定权交给调用方：metadata 元素树查
//! metadata 自带的字符串池，事件与常量池查 `java.lang.String` 常量池。

use super::{Error, Input, Result};

pub const ENC_NULL: u8 = 0;
pub const ENC_EMPTY_STRING: u8 = 1;
pub const ENC_CONSTANT_POOL: u8 = 2;
pub const ENC_UTF8_BYTE_ARRAY: u8 = 3;
pub const ENC_CHAR_ARRAY: u8 = 4;
pub const ENC_LATIN1_BYTE_ARRAY: u8 = 5;

/// 编码字节 → 可读名（golden 层与报告共用）。
pub fn encoding_name(b: u8) -> &'static str {
    match b {
        ENC_NULL => "NULL",
        ENC_EMPTY_STRING => "EMPTY_STRING",
        ENC_CONSTANT_POOL => "CONSTANT_POOL",
        ENC_UTF8_BYTE_ARRAY => "UT8_BYTE_ARRAY",
        ENC_CHAR_ARRAY => "CHAR_ARRAY",
        ENC_LATIN1_BYTE_ARRAY => "LATIN1_BYTE_ARRAY",
        _ => "UNKNOWN",
    }
}

/// 五种编码的出现次数，用作「§6.2 第 3 项确实被实测覆盖」的证据。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncodingStats {
    pub null: u64,
    pub empty: u64,
    pub constant_pool: u64,
    pub utf8: u64,
    pub char_array: u64,
    pub latin1: u64,
    pub unknown: u64,
}

impl EncodingStats {
    /// 累加（多 chunk / 多阶段统计合并）。
    pub fn merge(&mut self, other: &EncodingStats) {
        self.null += other.null;
        self.empty += other.empty;
        self.constant_pool += other.constant_pool;
        self.utf8 += other.utf8;
        self.char_array += other.char_array;
        self.latin1 += other.latin1;
        self.unknown += other.unknown;
    }

    pub fn record(&mut self, b: u8) {
        match b {
            ENC_NULL => self.null += 1,
            ENC_EMPTY_STRING => self.empty += 1,
            ENC_CONSTANT_POOL => self.constant_pool += 1,
            ENC_UTF8_BYTE_ARRAY => self.utf8 += 1,
            ENC_CHAR_ARRAY => self.char_array += 1,
            ENC_LATIN1_BYTE_ARRAY => self.latin1 += 1,
            _ => self.unknown += 1,
        }
    }

    pub fn total(&self) -> u64 {
        self.null
            + self.empty
            + self.constant_pool
            + self.utf8
            + self.char_array
            + self.latin1
            + self.unknown
    }

    /// 已出现的不同编码种数（§6.2 覆盖度指标，期望 5/5）。
    pub fn distinct(&self) -> usize {
        [
            self.null > 0,
            self.empty > 0,
            self.constant_pool > 0,
            self.utf8 > 0,
            self.char_array > 0,
            self.latin1 > 0,
        ]
        .into_iter()
        .filter(|&x| x)
        .count()
    }
}

/// 把声明长度转为 `usize`，负数或超出可用字节一律 [`Error::Truncated`]。
fn checked_len(declared: i32, have: usize) -> Result<usize> {
    let need = usize::try_from(declared).unwrap_or(usize::MAX);
    if need > have {
        return Err(Error::Truncated { need, have });
    }
    Ok(need)
}

/// 读一个字符串。`None` 表示编码 0（NULL）。
///
/// `resolve` 只在编码 2 时被调用；查不到不得静默变成空串——按 §6.5
/// 「解析结果保留原始来源信息」返回 [`Error::StringIndexOutOfRange`]，
/// 由上层把该事件标为解码失败并计入质量记录。
pub fn read_string<F: FnMut(u64) -> Result<Option<String>>>(
    input: &mut Input<'_>,
    resolve: &mut F,
    stats: Option<&mut EncodingStats>,
) -> Result<Option<String>> {
    let enc = input.read_byte()?;
    if let Some(s) = stats {
        s.record(enc);
    }
    match enc {
        ENC_NULL => Ok(None),
        ENC_EMPTY_STRING => Ok(Some(String::new())),
        ENC_CONSTANT_POOL => {
            let key = input.read_long()? as u64;
            if key == 0 {
                // key 0 在常量池里表示 null（Java 侧 pool.get(0) 取不到对象）
                return Ok(None);
            }
            resolve(key)
        }
        ENC_UTF8_BYTE_ARRAY => {
            let size = input.read_int()?;
            let size = checked_len(size, input.remaining())?;
            let bytes = input.read_slice(size)?;
            Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
        }
        ENC_CHAR_ARRAY => {
            let size = input.read_int()?;
            // 每字符至少 1 字节，先粗筛避免损坏长度造成巨量分配
            let size = checked_len(size, input.remaining())?;
            let mut out = String::with_capacity(size.min(64));
            for _ in 0..size {
                let c = input.read_char()?;
                out.push(char::from_u32(u32::from(c)).unwrap_or('\u{FFFD}'));
            }
            Ok(Some(out))
        }
        ENC_LATIN1_BYTE_ARRAY => {
            let size = input.read_int()?;
            let size = checked_len(size, input.remaining())?;
            let bytes = input.read_slice(size)?;
            // ISO-8859-1：字节值即码位
            Ok(Some(bytes.iter().map(|&b| char::from(b)).collect()))
        }
        other => Err(Error::UnknownStringEncoding(other)),
    }
}

/// 便捷版：不统计编码分布。
pub fn read_string_plain<F: FnMut(u64) -> Result<Option<String>>>(
    input: &mut Input<'_>,
    resolve: &mut F,
) -> Result<Option<String>> {
    read_string(input, resolve, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool_lookup<'a>(pool: &'a [String]) -> impl FnMut(u64) -> Result<Option<String>> + 'a {
        move |k| match pool.get(k as usize) {
            Some(s) => Ok(Some(s.clone())),
            None => Err(Error::StringIndexOutOfRange {
                index: k,
                size: pool.len(),
            }),
        }
    }

    #[test]
    fn encoding_zero_is_null_and_one_is_empty_not_the_same() {
        let mut i = Input::new(&[0]);
        assert_eq!(read_string_plain(&mut i, &mut |_| Ok(None)).unwrap(), None);
        let mut i = Input::new(&[1]);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None))
                .unwrap()
                .as_deref(),
            Some("")
        );
    }

    #[test]
    fn encoding_two_reads_a_varint_key() {
        let pool = vec!["a".to_string(), "bc".to_string()];
        let mut i = Input::new(&[2, 0x01]);
        assert_eq!(
            read_string(&mut i, &mut pool_lookup(&pool), None)
                .unwrap()
                .as_deref(),
            Some("bc")
        );
        assert_eq!(i.position(), 2);
    }

    #[test]
    fn encoding_two_with_key_zero_is_null() {
        let mut i = Input::new(&[2, 0x00]);
        assert!(read_string(&mut i, &mut |_| Err(Error::Empty), None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn encoding_two_missing_index_is_an_error_not_an_empty_string() {
        let pool = vec!["x".to_string()];
        let mut i = Input::new(&[2, 0x07]);
        assert_eq!(
            read_string(&mut i, &mut pool_lookup(&pool), None).unwrap_err(),
            Error::StringIndexOutOfRange { index: 7, size: 1 }
        );
    }

    #[test]
    fn encoding_three_is_raw_utf8_bytes() {
        // "中文" 的 UTF-8 是 6 字节
        let mut bytes = vec![3, 6];
        bytes.extend_from_slice("中文".as_bytes());
        let mut i = Input::new(&bytes);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None))
                .unwrap()
                .as_deref(),
            Some("中文")
        );
    }

    #[test]
    fn encoding_four_is_varint_per_char_not_utf16() {
        // 关键用例：[4, size=3, 'A'(0x41), 128(0x80,0x01), 0xFFFF 需 9 字节则用 0x7F 代替]
        let mut i = Input::new(&[4, 0x02, 0x41, 0x80, 0x01]);
        let s = read_string_plain(&mut i, &mut |_| Ok(None)).unwrap();
        assert_eq!(s.as_deref(), Some("A\u{80}"));
        assert_eq!(i.position(), 5, "两字符必须恰好消费 5 字节");
    }

    #[test]
    fn encoding_five_is_latin1_one_byte_per_char() {
        // ISO-8859-1 的 0xE9 = 'é'
        let mut i = Input::new(&[5, 0x02, b'a', 0xE9]);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None))
                .unwrap()
                .as_deref(),
            Some("aé")
        );
    }

    #[test]
    fn unknown_encoding_is_reported() {
        let mut i = Input::new(&[0x79]);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None)).unwrap_err(),
            Error::UnknownStringEncoding(0x79)
        );
    }

    #[test]
    fn declared_length_beyond_buffer_is_truncation() {
        let mut i = Input::new(&[3, 0x7F, b'a']);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None)).unwrap_err(),
            Error::Truncated { need: 127, have: 1 }
        );
    }

    #[test]
    fn negative_declared_length_is_truncation_not_panic() {
        // 编码 3 + varint -1（4 组 0xFF + 0x0F）⇒ readInt 截断为 -1，
        // 必须报截断，不得下溢成巨量分配
        let bytes = [3u8, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F];
        let mut i = Input::new(&bytes);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None)).unwrap_err(),
            Error::Truncated {
                need: usize::MAX,
                have: 0
            }
        );
    }

    #[test]
    fn nine_byte_group_collapsing_to_zero_reads_as_empty_string() {
        // [0x80×8, 0xFF] = -2^56，`(int)` 只取低 32 位 ⇒ size = 0；
        // Java 的 readInt() = (int) readLong() 同样如此，不是本实现发明的宽容
        let bytes = [3u8, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0xFF];
        let mut i = Input::new(&bytes);
        assert_eq!(
            read_string_plain(&mut i, &mut |_| Ok(None)).unwrap(),
            Some(String::new())
        );
        assert_eq!(i.position(), 10, "size 的 9 字节 varint 必须全部消费");
    }

    #[test]
    fn stats_count_all_six_kinds_and_report_distinct() {
        let mut st = EncodingStats::default();
        for b in 0u8..=5 {
            st.record(b);
        }
        st.record(9);
        assert_eq!(st.distinct(), 6, "含 NULL 共六种编码全部出现");
        assert_eq!(st.unknown, 1);
        assert_eq!(st.total(), 7);
        assert_eq!(encoding_name(4), "CHAR_ARRAY");
        assert_eq!(encoding_name(200), "UNKNOWN");
    }

    #[test]
    fn distinct_counts_only_observed_encodings() {
        let mut st = EncodingStats::default();
        st.record(3);
        st.record(3);
        assert_eq!(st.distinct(), 1);
        assert_eq!(st.utf8, 2);
    }
}
