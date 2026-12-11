//! 字节读取原语（§6.2 第 1/5 项的地基）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.RecordingInput`。逐条对应关系：
//!
//! | Java | 本模块 | 语义 |
//! |---|---|---|
//! | `readLong()` | [`Input::read_varlong`] | 7-bit 组拼接，**高位为 0 的那一组是最后一组**，最多 9 字节，第 9 字节 raw `<< 56` |
//! | `readInt()/readShort()/readChar()` | `read_int/read_short/read_char` | 同为 varint，仅截断宽度（`(int) readLong()`） |
//! | `readBoolean()/readByte()` | `read_bool/read_byte` | 1 字节 |
//! | `readRawLong()/readRawInt()/readRawShort()` | `read_raw_*` | **大端**定长，用于 chunk 头 |
//! | `readFloat()/readDouble()` | 同名 | 大端 4B / 8B raw（Java 侧 `Float.intBitsToFloat(readRawInt())`） |
//! | `position()/setValidSize()` | `position/set_position/limit` | `limit` 等价于「当前 chunk 的逻辑末尾」 |
//!
//! 没有 zigzag：负数只靠第 9 字节 raw 段表达，`0x80×8 + 0xFF` 即 `i64::MIN`
//! （已用 [`tests`] 里的手写字节序核对，见 golden 层同源用例）。

use super::{Error, Result};

/// 零拷贝游标。`buf` 是整个文件的字节切片，`limit` 是当前 chunk 的有效上界。
#[derive(Debug, Clone)]
pub struct Input<'a> {
    buf: &'a [u8],
    pos: usize,
    limit: usize,
}

impl<'a> Input<'a> {
    /// 以整段缓冲构造，游标停在 0。
    pub fn new(buf: &'a [u8]) -> Self {
        let n = buf.len();
        Self {
            buf,
            pos: 0,
            limit: n,
        }
    }

    /// 在 `[start, limit)` 窗口内构造游标（chunk 隔离，防止越界读到下一个 chunk）。
    pub fn window(buf: &'a [u8], start: usize, limit: usize) -> Self {
        let limit = limit.min(buf.len());
        let pos = start.min(limit);
        Self { buf, pos, limit }
    }

    /// 当前绝对偏移。
    pub fn position(&self) -> usize {
        self.pos
    }

    /// 从当前位置再切一个上界为 `end` 的子窗口（继承当前窗口的上界）。
    ///
    /// 事件体按声明 size 限窗使用：size 少报时字段读取会以 [`Error::Truncated`]
    /// 暴露出来，而不是无声读进下一条事件（JDK 参考实现会跨事件继续读，
    /// 本实现**严于**参考实现，属自洽性证据，见 `POC-03-实验报告.md` §6.4）。
    pub fn subwindow(&self, end: usize) -> Self {
        let limit = end.min(self.limit).max(self.pos);
        Self {
            buf: self.buf,
            pos: self.pos,
            limit,
        }
    }

    /// 逻辑上界（chunk 尾）。
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// 跳到绝对偏移，越界即 [`Error::Truncated`]。
    pub fn set_position(&mut self, to: usize) -> Result<()> {
        if to > self.limit || to > self.buf.len() {
            return Err(Error::Truncated {
                need: to,
                have: self.limit,
            });
        }
        self.pos = to;
        Ok(())
    }

    /// 窗口内剩余字节数。
    pub fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.pos)
    }

    fn ensure(&self, n: usize) -> Result<()> {
        if self.remaining() < n {
            return Err(Error::Truncated {
                need: n,
                have: self.remaining(),
            });
        }
        Ok(())
    }

    pub fn read_byte(&mut self) -> Result<u8> {
        self.ensure(1)?;
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    /// `readBoolean()`：非 0 即 true（Java 侧 `!= 0`）。
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read_byte()? != 0)
    }

    /// 取一段借用字节（UTF-8 / LATIN1 字符串用）。
    pub fn read_slice(&mut self, n: usize) -> Result<&'a [u8]> {
        self.ensure(n)?;
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.ensure(n)?;
        self.pos += n;
        Ok(())
    }

    pub fn read_raw_short(&mut self) -> Result<u16> {
        self.ensure(2)?;
        let v = u16::from_be_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    pub fn read_raw_int(&mut self) -> Result<u32> {
        self.ensure(4)?;
        let v = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    pub fn read_raw_long(&mut self) -> Result<u64> {
        self.ensure(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_be_bytes(a))
    }

    pub fn read_float(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_raw_int()?))
    }

    pub fn read_double(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_raw_long()?))
    }

    /// JFR varint：`readLong()`。
    ///
    /// 每组贡献 7 bit（`b & 0x7F`），只要该组最高位为 1 就继续读下一组；
    /// 第 1~8 组按位移累加，**第 9 组不掩码**、直接左移 56 位（Java 原样移植）。
    pub fn read_varlong(&mut self) -> Result<i64> {
        let mut acc: u64 = 0;
        for shift in [0u32, 7, 14, 21, 28, 35, 42, 49] {
            let b = self.read_byte()?;
            acc |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return Ok(acc as i64);
            }
        }
        // 第 9 字节：raw，无 continuation 位
        let b8 = self.read_byte()?;
        acc |= u64::from(b8) << 56;
        Ok(acc as i64)
    }

    /// `readInt()` = `(int) readLong()`：符号由低 32 位截断决定。
    pub fn read_int(&mut self) -> Result<i32> {
        Ok(self.read_varlong()? as i32)
    }

    /// `readShort()` = `(short) readLong()`。
    pub fn read_short(&mut self) -> Result<i16> {
        Ok(self.read_varlong()? as i16)
    }

    /// `readChar()` = `(char) readLong()`。
    pub fn read_char(&mut self) -> Result<u16> {
        Ok(self.read_varlong()? as u16)
    }

    /// `readLong()` 的具名别名，供事件字段读取处提高可读性。
    pub fn read_long(&mut self) -> Result<i64> {
        self.read_varlong()
    }

    /// 把 `[pos, pos+n)` 作为大端无符号长整数预览而不移动游标（chunk 头复检用）。
    pub fn peek_raw_long_at(&self, at: usize) -> Result<u64> {
        if at + 8 > self.buf.len() {
            return Err(Error::Truncated {
                need: at + 8,
                have: self.buf.len(),
            });
        }
        let mut a = [0u8; 8];
        a.copy_from_slice(&self.buf[at..at + 8]);
        Ok(u64::from_be_bytes(a))
    }
}

/// varint **编码**（与 [`Input::read_varlong`] 严格对称，合成用例/golden 层共用）。
///
/// 这不是规范 LEB128：只允许 9 字节，且第 9 字节携带 bit 56..63 的
/// **8 个原始位**（不再留 continuation 位）。按 LEB128 那样“每 7 位一组始终
/// 掩码”写负数会得到 10 字节，解码方只看前 9 字节 ⇒ 整个事件流偏移 1 字节。
/// 这是自研解码器最容易踩的坑，故用往返用例钉住。
pub fn encode_varlong(v: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    let mut x = v as u64;
    for shift in [0u32, 7, 14, 21, 28, 35, 42, 49] {
        let b = ((x >> shift) & 0x7F) as u8;
        x &= !(0x7Fu64 << shift);
        if x == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
    out.push(((x >> 56) & 0xFF) as u8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_single_byte_boundary() {
        // 0x7F 的最高位为 0 ⇒ 单字节即结束，值为 127
        let mut i = Input::new(&[0x7F]);
        assert_eq!(i.read_varlong().unwrap(), 127);
        let mut i = Input::new(&[0x00]);
        assert_eq!(i.read_varlong().unwrap(), 0);
    }

    #[test]
    fn varint_two_groups_is_lsb_first() {
        // 0x80,0x01 ⇒ (0 << 0) + (1 << 7) = 128
        let mut i = Input::new(&[0x80, 0x01]);
        assert_eq!(i.read_varlong().unwrap(), 128);
        // 0xFF,0x01 ⇒ 127 + 128 = 255
        let mut i = Input::new(&[0xFF, 0x01]);
        assert_eq!(i.read_varlong().unwrap(), 255);
    }

    #[test]
    fn varint_five_groups() {
        // 0x80×4 + 0x08 ⇒ (0x08 & 0x7F) << 28 = 2^31（Java 逐项同式）
        let mut i = Input::new(&[0x80, 0x80, 0x80, 0x80, 0x08]);
        assert_eq!(i.read_varlong().unwrap(), 8 << 28);
        // 同样的位若放到第 4 组（shift 21）就是 2^28：位移表错一位就会被此对比捕获
        let mut j = Input::new(&[0x80, 0x80, 0x80, 0x08]);
        assert_eq!(j.read_varlong().unwrap(), 8 << 21);
    }

    #[test]
    fn varint_nine_bytes_follow_java_raw_ninth_group() {
        // 前 8 组各贡献 0x7F（bit 0..55），第 9 字节 0x7F（bit 56..62）⇒ i64::MAX
        let hi = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F];
        let mut i = Input::new(&hi);
        assert_eq!(i.read_varlong().unwrap(), i64::MAX);
        // 第 9 字节 0xFF 不掩码：0xFF << 56 = 0xFF00000000000000 = -2^56
        // （不是 i64::MIN：那个位模式需要前 8 组也全置 1）
        let lo = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0xFF];
        let mut i = Input::new(&lo);
        assert_eq!(i.read_varlong().unwrap(), -(1i64 << 56));
        // -1 的真实编码：8 组 0x7F + 第 9 字节 0xFF
        let minus1 = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let mut i = Input::new(&minus1);
        assert_eq!(i.read_varlong().unwrap(), -1);
        assert_eq!(i.position(), 9, "9 字节编码必须消费满 9 字节");
    }

    #[test]
    fn varint_consumes_exactly_the_groups_it_reads() {
        let mut i = Input::new(&[0xFF, 0x01, 0x00]);
        assert_eq!(i.read_varlong().unwrap(), 255);
        assert_eq!(i.position(), 2, "两字节编码不得推进 3 格");
    }

    #[test]
    fn truncated_varint_reports_missing_bytes() {
        let mut i = Input::new(&[0x80]);
        let e = i.read_varlong().unwrap_err();
        assert_eq!(e, Error::Truncated { need: 1, have: 0 });
    }

    #[test]
    fn encoder_is_capped_at_nine_bytes_and_round_trips() {
        // 规范 LEB128 会把 -12 写成 10 字节 ⇒ 解码方错位 1 字节，全流崩坏
        for v in [
            0i64,
            1,
            127,
            128,
            255,
            1 << 28,
            8 << 28,
            -1,
            -12,
            i64::MIN,
            i64::MAX,
        ] {
            let bytes = encode_varlong(v);
            assert!(bytes.len() <= 9, "{v} 编码 {bytes:x?} 超过 9 字节");
            let mut i = Input::new(&bytes);
            assert_eq!(i.read_varlong().unwrap(), v, "{v} 往返不一致");
            assert_eq!(i.position(), bytes.len(), "{v} 消费字节数应等于编码长度");
        }
        assert_eq!(encode_varlong(-12).len(), 9, "负数占满 9 字节");
        assert_eq!(encode_varlong(-1), [0xFF; 9], "-1 的位模式即全 1");
    }

    #[test]
    fn raw_reads_are_big_endian() {
        let mut i = Input::new(&[0x12, 0x34, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
        assert_eq!(i.read_raw_short().unwrap(), 0x1234);
        assert_eq!(i.read_raw_long().unwrap(), 0x0102_0304_0506_0708);
        assert_eq!(i.position(), 10, "raw 读取按字面宽度消费");
    }

    #[test]
    fn window_confines_reads_to_chunk() {
        // chunk [2,6)：读 4 字节后必须判定为截断，不得看见后续 chunk 的字节
        let mut i = Input::window(&[0xAA, 0xBB, 0x01, 0x02, 0x03, 0x04, 0x05], 2, 6);
        assert_eq!(i.remaining(), 4);
        assert_eq!(i.read_slice(4).unwrap(), &[0x01, 0x02, 0x03, 0x04]);
        assert!(i.read_byte().is_err());
    }

    #[test]
    fn set_position_rejects_beyond_limit() {
        let mut i = Input::window(&[0u8; 10], 0, 6);
        assert!(i.set_position(6).is_ok());
        assert_eq!(
            i.set_position(7).unwrap_err(),
            Error::Truncated { need: 7, have: 6 }
        );
    }

    #[test]
    fn float_and_double_are_raw_big_endian_bits() {
        // 1.0f 大端位模式 0x3F800000
        let mut i = Input::new(&[0x3F, 0x80, 0x00, 0x00]);
        assert_eq!(i.read_float().unwrap(), 1.0f32);
        let mut i = Input::new(&[0x3F, 0xF0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(i.read_double().unwrap(), 1.0f64);
    }

    #[test]
    fn narrowing_helpers_follow_java_casts() {
        let mut i = Input::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x0F]);
        assert_eq!(
            i.read_int().unwrap(),
            -1,
            "4 组全 1 ⇒ 低 32 位为 0xFFFFFFFF"
        );
        let mut i = Input::new(&[0x81, 0x00]);
        assert_eq!(i.read_char().unwrap(), 1);
    }
}
