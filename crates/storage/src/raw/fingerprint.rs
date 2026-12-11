//! 内容指纹（§4.2「保留文件指纹」、§17.1 第 1 项「文件 Hash」）。
//!
//! ## 三段而不是一个 hash
//!
//! 单个 SHA-256 足够证明「内容相同」，但让 2 GB 的 HPROF 每次导入都全量重算
//! 是不可接受的开销（§8 采集开销与 §18.3 资源预算要求写入侧可控）。因此这里把
//! 指纹分成两类用途：
//!
//! 1. **权威指纹** [`Fingerprint::sha256`]：完整内容的 SHA-256，只在写入时算一次，
//!    之后所有比对都拿它做基准；
//! 2. **快速候选键** [`Fingerprint::identity`]：`长度 + 首 4 KiB + 尾 4 KiB` 的哈希，
//!    用于「先判断值不值得重算」。
//!
//! **`identity` 永远不得当作等价判定的结论**——它可以漏判（同长度同首尾但中间不同），
//! 因此命中后仍必须由 [`super::checksum`] 重算 SHA-256 才认定重复。这一点在类型上
//! 用两个不同的字段与两个不同的构造函数分开，避免调用方误用。

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{StorageFailure, StorageResult};
use crate::hash::to_hex;

/// 首尾采样长度（4 KiB，正好一个常见页大小）。
const SAMPLE: usize = 4 * 1024;

/// 一个原始对象的内容指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// 长度（字节）
    pub size_bytes: u64,
    /// 完整内容的 SHA-256，带 `sha256:` 前缀（§17.1 要求可判定算法）
    pub sha256: String,
    /// 首尾采样哈希（仅用于加速重复检测，见模块头）
    pub identity: String,
}

impl Fingerprint {
    /// 内存字节段的指纹。
    ///
    /// 采样口径与 [`Fingerprint::of_file`] **完全一致**（首 4 KiB + 尾 4 KiB），
    /// 否则「同一内容经由内存与经由文件得两种指纹」会让去重失效。
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let head = &bytes[..bytes.len().min(SAMPLE)];
        let tail = &bytes[bytes.len().saturating_sub(SAMPLE)..];
        Self {
            size_bytes: bytes.len() as u64,
            sha256: format!("sha256:{}", to_hex(&Sha256::digest(bytes))),
            identity: identity_join(head, tail, bytes.len() as u64),
        }
    }

    /// 文件的指纹：单次顺序读同时算出 SHA-256 与首尾采样，不重复读两遍。
    ///
    /// 2 GB 的文件读两遍的代价是数十秒磁盘时间，而这里只需要一遍。
    pub fn of_file(path: &Path) -> StorageResult<Self> {
        let mut file = std::fs::File::open(path)
            .map_err(|e| StorageFailure::Io(format!("打开 {} 失败: {e}", path.display())))?;
        let size = file
            .metadata()
            .map_err(|e| StorageFailure::Io(format!("取长度失败: {e}")))?
            .len();
        let mut hasher = Sha256::new();
        let mut head: Vec<u8> = Vec::with_capacity(SAMPLE);
        let mut tail: Vec<u8> = Vec::with_capacity(SAMPLE);
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut offset = 0_u64;
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|e| StorageFailure::Io(format!("读取失败: {e}")))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            if head.len() < SAMPLE {
                let take = SAMPLE - head.len();
                let take = take.min(read);
                head.extend_from_slice(&buffer[..take]);
            }
            // 尾部滑动窗口：始终保留最后 SAMPLE 字节
            tail.extend_from_slice(&buffer[..read]);
            if tail.len() > SAMPLE {
                let excess = tail.len() - SAMPLE;
                tail.drain(..excess);
            }
            offset += read as u64;
        }
        if offset != size {
            // 读取过程中文件被改写（长度变了）：这不是「读取失败」而是「源不可信」
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::FileHash,
                format!(
                    "{} 在计算指纹期间长度从 {size} 变为 {offset}",
                    path.display()
                ),
            )
            .into_storage("raw.fingerprint"));
        }
        let identity = identity_join(&head, &tail, size);
        Ok(Self {
            size_bytes: size,
            sha256: format!("sha256:{}", to_hex(&hasher.finalize())),
            identity,
        })
    }

    /// `sha256:<hex>` 形态，写入 `data_asset.checksum` 与 `raw_artifact.fingerprint`。
    pub fn checksum(&self) -> &str {
        &self.sha256
    }

    /// 去重键：`<size>:<identity>`。命中后仍需重算 SHA-256（见模块头）。
    pub fn dedup_key(&self) -> String {
        format!("{}:{}", self.size_bytes, self.identity)
    }
}

/// 首尾采样哈希本身不带长度信息，因此把 `size` 掺进摘要：
/// 同内容不同长度不可能出现，但同首尾不同长度（中间不同）必须能区分。
fn identity_join(head: &[u8], tail: &[u8], size: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(size.to_le_bytes());
    hasher.update(head);
    hasher.update(tail);
    format!("id:{}", &to_hex(&hasher.finalize())[..32])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_and_file_fingerprints_agree() {
        let payload: Vec<u8> = (0..5_000_u32).map(|i| (i % 253) as u8).collect();
        let dir = std::env::temp_dir().join(format!("jpa-fp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        std::fs::write(&path, &payload).unwrap();
        let by_file = Fingerprint::of_file(&path).unwrap();
        let by_mem = Fingerprint::of_bytes(&payload);
        assert_eq!(by_file, by_mem, "同一内容必须得到同一指纹");
        assert_eq!(by_file.size_bytes, 5_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn large_file_tail_change_is_still_detected_by_sha256() {
        // 首尾采样刻意看不见中间改动：这正说明 identity 不能当等价判定
        let mut payload = vec![7_u8; SAMPLE * 4];
        let before = Fingerprint::of_bytes(&payload);
        payload[SAMPLE * 2] = 9;
        let after = Fingerprint::of_bytes(&payload);
        assert_ne!(after.sha256, before.sha256, "SHA-256 必须察觉中间改动");
        assert_eq!(
            after.identity, before.identity,
            "identity 会漏判，故只作候选键"
        );
        assert_eq!(after.dedup_key(), before.dedup_key());
    }

    #[test]
    fn fingerprints_are_tagged_and_stable() {
        let f = Fingerprint::of_bytes(b"jpa");
        assert!(f.sha256.starts_with("sha256:"));
        assert!(f.identity.starts_with("id:"));
        assert!(f.dedup_key().starts_with("3:id:"));
        assert_eq!(f.checksum(), f.sha256.as_str());
    }

    #[test]
    fn empty_input_still_yields_a_distinguishable_digest() {
        let empty = Fingerprint::of_bytes(b"");
        let zero = Fingerprint::of_bytes(b"\0");
        assert_ne!(empty.sha256, zero.sha256);
        assert_eq!(empty.size_bytes, 0);
    }
}
