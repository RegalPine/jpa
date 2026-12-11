//! 摘要工具（JPA-07-005 §17.1 校验机制、§8.4 块 CRC）。
//!
//! 单独成模块而不是在各后端里各写一份，是为了让「校验和的可比对格式」只有一个定义：
//! `raw` 层写的是 `sha256:<64 位小写 hex>`，Manifest 里存的、备份清单里记录的、
//! 恢复时比对的必须是同一字符串，否则一次大小写差异就会把完好数据判成损坏。

use sha2::{Digest, Sha256};

/// 把摘要字节转成小写十六进制。
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 带算法前缀的 SHA-256 摘要（§17.1 要求校验和可判定算法，不接受裸 hex）。
pub(crate) fn sha256_tagged(bytes: &[u8]) -> String {
    format!("sha256:{}", to_hex(&Sha256::digest(bytes)))
}

/// 分块流式 SHA-256：读一次一段，避免把 2 GB 的 HPROF 全量载入内存。
///
/// `reader` 每轮被要求把 `buf` 填满或返回 0；返回的 `Err` 原样上抛，由调用方
/// 映射成 [`crate::error::StorageFailure::Io`]。
pub(crate) fn sha256_reader<R>(size: usize, mut reader: R) -> std::io::Result<String>
where
    R: FnMut(&mut [u8]) -> std::io::Result<usize>,
{
    const CHUNK: usize = 64 * 1024;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; CHUNK];
    let mut remaining = size;
    while remaining > 0 {
        let want = remaining.min(CHUNK);
        let read = reader(&mut buffer[..want])?;
        if read == 0 {
            // 提前 EOF：文件比声明的长度短，本身就是完整性失败，不能算出一个 hash 蒙过去
            return Err(ShortRead {
                wanted: want,
                got: read,
            }
            .into_error());
        }
        hasher.update(&buffer[..read]);
        remaining -= read;
    }
    Ok(format!("sha256:{}", to_hex(&hasher.finalize())))
}

/// 流式读取时「声明长度 > 实际可读长度」的错误。
///
/// 之所以留一个独立类型而不是就地 `io::Error`：调用方需要能区分「读失败」与
/// 「文件比声明的短」——前者可重试，后者是完整性事实，必须把数据集标损坏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortRead {
    /// 期望再读的字节数
    pub wanted: usize,
    /// 实际读到的字节数
    pub got: usize,
}

impl ShortRead {
    /// 转成 io 错误（保持本模块的签名简洁）。
    pub fn into_error(self) -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!(
                "声明长度不足：期望再读 {} 字节，实际读到 {} 字节",
                self.wanted, self.got
            ),
        )
    }
}

/// 流式 CRC32（列式块级校验，§8.4）。
pub(crate) fn crc32_of(bytes: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_lowercase_fixed_width() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xff]), "000fff");
        assert_eq!(to_hex(&[]), "");
    }

    #[test]
    fn tagged_digest_matches_oneshot() {
        let direct = sha256_tagged(b"jpa");
        assert_eq!(
            direct,
            format!("sha256:{}", to_hex(&Sha256::digest(b"jpa")))
        );
        assert!(direct.starts_with("sha256:"));
        assert_eq!(direct.len(), "sha256:".len() + 64);
    }

    #[test]
    fn chunked_stream_matches_whole_buffer() {
        let payload: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
        let mut cursor = 0_usize;
        let streamed = sha256_reader(payload.len(), |buf| {
            let end = (cursor + buf.len()).min(payload.len());
            let n = end - cursor;
            buf[..n].copy_from_slice(&payload[cursor..end]);
            cursor = end;
            Ok(n)
        })
        .unwrap();
        assert_eq!(
            streamed,
            sha256_tagged(&payload),
            "分块读取必须与全量读取同值"
        );
    }

    #[test]
    fn short_read_is_reported_not_silently_hashed() {
        // 文件只有 10 字节却声明 1000：第一轮读到 10 字节，后续必须 EOF。
        // （不能写成「每次只返 10」——那是个合法的慢读器，凑足 1000 就该成功。）
        let mut left = 10_usize;
        let error = sha256_reader(1_000, |buf| {
            let n = left.min(buf.len());
            left -= n;
            Ok(n)
        })
        .expect_err("声明 1000 只有 10 字节可读，必须报短读而不是算出 hash");
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);

        // 反向边界：声明与实际一致时不得误报短读
        let mut exact = 10_usize;
        assert!(
            sha256_reader(10, |buf| {
                let n = exact.min(buf.len());
                exact -= n;
                Ok(n)
            })
            .is_ok(),
            "读满声明长度就应当成功，EOF 不得算失败"
        );
    }

    #[test]
    fn crc32_is_stable_and_zero_sensitive() {
        assert_eq!(crc32_of(b"abc"), crc32_of(b"abc"));
        assert_ne!(crc32_of(b"abc"), crc32_of(b"abd"));
        assert_ne!(crc32_of(b""), crc32_of(b"\0"));
    }
}
