//! 校验和验证（§17.1 第 1 项、§17.2 四态、§17.3 损坏处置）。
//!
//! 返回值刻意不是 `bool`：§17.3 要求「尝试定位损坏文件和记录」「提供修复和重新解析
//! 建议」，一个布尔值给不出这些结论。这里返回 [`CheckOutcome`]，带 §17.2 的四态与
//! 具体不符项，调用方（`ConsistencyStore` / doctor）据此决定把 Dataset 标成什么。

use std::path::Path;

use jpa_kernel::Timestamp;

use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::metadata::IntegrityState;
use crate::raw::artifact::RawArtifact;
use crate::raw::fingerprint::Fingerprint;

/// 一次校验的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOutcome {
    /// §17.2 四态
    pub state: IntegrityState,
    /// 不符项说明（通过时为空）
    pub findings: Vec<String>,
    /// 校验时间
    pub checked_at: Timestamp,
    /// 重算得到的指纹（文件不可读时为 `None`）
    pub recomputed: Option<String>,
}

impl CheckOutcome {
    /// 内容是否可信（§17.3「禁止将损坏数据当成完整数据分析」的判定入口）。
    pub fn content_is_trustworthy(&self) -> bool {
        self.state.is_analyzable()
    }

    /// 是否存在需要人工介入的保护缺口（PARTIAL 也算）。
    pub fn needs_attention(&self) -> bool {
        !matches!(self.state, IntegrityState::Valid)
    }
}

/// 重算并比对指纹。
#[derive(Debug, Clone, Copy)]
pub struct ChecksumVerifier;

impl ChecksumVerifier {
    /// 校验一条登记：先看文件在不在，再看长度，最后看 SHA-256，最后看权限位。
    ///
    /// 顺序是有意的：长度比对是 O(1)，能挡掉绝大多数「被截断/被替换」的情形，
    /// 避免每次都为一个已经明显不对的 2 GB 文件算完整哈希。
    pub fn verify(artifact: &RawArtifact, root: &Path, at: Timestamp) -> CheckOutcome {
        let path = artifact.path_under(root);
        let mut findings = Vec::new();

        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) => {
                findings.push(format!("原始文件不可读: {} ({error})", path.display()));
                return CheckOutcome {
                    state: IntegrityState::Invalid,
                    findings,
                    checked_at: at,
                    recomputed: None,
                };
            }
        };
        if !meta.is_file() {
            findings.push(format!("登记指向的不是常规文件: {}", path.display()));
            return CheckOutcome {
                state: IntegrityState::Invalid,
                findings,
                checked_at: at,
                recomputed: None,
            };
        }
        if meta.len() != artifact.size_bytes {
            findings.push(format!(
                "长度不符：登记 {} 字节，实际 {} 字节",
                artifact.size_bytes,
                meta.len()
            ));
            // 长度已不符，无需再算哈希——但也不得据此判 VALID
            return CheckOutcome {
                state: IntegrityState::Invalid,
                findings,
                checked_at: at,
                recomputed: None,
            };
        }

        let recomputed = match Fingerprint::of_file(&path) {
            Ok(fingerprint) => fingerprint.sha256,
            Err(error) => {
                findings.push(format!("指纹计算失败: {}", error.summary()));
                return CheckOutcome {
                    state: IntegrityState::Invalid,
                    findings,
                    checked_at: at,
                    recomputed: None,
                };
            }
        };
        if recomputed != artifact.fingerprint {
            findings.push(format!(
                "SHA-256 不符：登记 {}，实际 {recomputed}",
                artifact.fingerprint
            ));
        }

        // 内容可信但保护缺口要单独报出来：这是 PARTIAL 而不是 INVALID——
        // §17.2 对 PARTIAL 的定义正是「有已知缺失但不影响已存数据可信度」。
        let mut mode_gap = None;
        match crate::raw::artifact::mode_of(&path) {
            Ok(mode) => {
                let probe = RawArtifact {
                    mode,
                    ..artifact.clone()
                };
                if !probe.is_read_only() {
                    mode_gap = Some(format!(
                        "权限位 {} 含写位，raw 不可变保护未生效（应为无写位）",
                        probe.mode
                    ));
                }
            }
            Err(error) => mode_gap = Some(format!("权限位不可读: {}", error.summary())),
        }

        let state = if findings.is_empty() {
            match mode_gap {
                Some(gap) => {
                    findings.push(gap);
                    IntegrityState::Partial
                }
                None => IntegrityState::Valid,
            }
        } else {
            IntegrityState::Invalid
        };
        CheckOutcome {
            state,
            findings,
            checked_at: at,
            recomputed: Some(recomputed),
        }
    }

    /// 只比对内容，不看权限位（备份恢复的第 5 步「校验文件 Hash」）。
    pub fn verify_content(expected_checksum: &str, payload: &[u8]) -> StorageResult<bool> {
        let fingerprint = Fingerprint::of_bytes(payload);
        // 算法前缀不符即视为校验不通过：拿 md5 值比对 sha256 会永远不等，
        // 静默返回 false 比报错更难查，因此这里要求调用方给的是可判定的标签
        if !expected_checksum.starts_with("sha256:") {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::FileHash,
                format!("校验和缺少算法前缀: {expected_checksum}"),
            )
            .into_storage("raw.checksum"));
        }
        Ok(fingerprint.sha256 == expected_checksum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::artifact::{mode_of, set_read_only};

    fn dir(tag: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("jpa-ck-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn registered(root: &Path, payload: &[u8], readonly: bool) -> RawArtifact {
        let relative = "raw/file/app.jfr".to_string();
        let path = root.join(&relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, payload).unwrap();
        if readonly {
            set_read_only(&path).unwrap();
        }
        let fingerprint = Fingerprint::of_file(&path).unwrap();
        RawArtifact {
            asset_id: "a-1".into(),
            workspace_key: "ws".into(),
            file_name: "app.jfr".into(),
            mode: mode_of(&path).unwrap(),
            relative_path: relative,
            fingerprint: fingerprint.sha256,
            size_bytes: payload.len() as u64,
            collected_at: None,
            registered_at: Timestamp::from_unix_millis(1),
            verified_at: None,
            deduplicated_from: None,
        }
    }

    #[test]
    fn intact_readonly_asset_is_valid() {
        let root = dir("ok");
        let payload = b"MARKER 0 1780000000 jfr record".to_vec();
        let artifact = registered(&root, &payload, true);
        let outcome = ChecksumVerifier::verify(&artifact, &root, Timestamp::from_unix_millis(2));
        assert_eq!(
            outcome.state,
            IntegrityState::Valid,
            "{:?}",
            outcome.findings
        );
        assert!(outcome.content_is_trustworthy());
        assert!(!outcome.needs_attention());
        assert_eq!(
            outcome.recomputed.as_deref(),
            Some(artifact.fingerprint.as_str())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tampered_content_is_invalid_and_names_the_hash_gap() {
        let root = dir("tamper");
        let payload = b"original bytes".to_vec();
        let artifact = registered(&root, &payload, true);
        // 绕过权限位（真实攻击面：拿到属主进程的用户）后改内容并改回只读
        crate::raw::artifact::clear_read_only(&root.join(&artifact.relative_path)).unwrap();
        std::fs::write(root.join(&artifact.relative_path), b"original byteX").unwrap();
        let outcome = ChecksumVerifier::verify(&artifact, &root, Timestamp::from_unix_millis(3));
        assert_eq!(outcome.state, IntegrityState::Invalid);
        assert!(!outcome.content_is_trustworthy());
        assert!(outcome.findings.iter().any(|f| f.contains("SHA-256 不符")));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn truncated_file_is_caught_before_hashing() {
        let root = dir("trunc");
        let artifact = registered(&root, &vec![7_u8; 4096], true);
        crate::raw::artifact::clear_read_only(&root.join(&artifact.relative_path)).unwrap();
        std::fs::write(root.join(&artifact.relative_path), b"short").unwrap();
        let outcome = ChecksumVerifier::verify(&artifact, &root, Timestamp::from_unix_millis(4));
        assert_eq!(outcome.state, IntegrityState::Invalid);
        assert!(outcome.findings.iter().any(|f| f.contains("长度不符")));
        assert!(outcome.recomputed.is_none(), "长度已不符时不得再算哈希");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_file_is_invalid_not_unknown() {
        let root = dir("gone");
        let artifact = registered(&root, b"data", true);
        crate::raw::artifact::clear_read_only(&root.join(&artifact.relative_path)).unwrap();
        std::fs::remove_file(root.join(&artifact.relative_path)).unwrap();
        let outcome = ChecksumVerifier::verify(&artifact, &root, Timestamp::from_unix_millis(5));
        assert_eq!(
            outcome.state,
            IntegrityState::Invalid,
            "唯一副本丢失必须判 INVALID"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn writable_bit_downgrades_to_partial_not_valid() {
        let root = dir("writable");
        let artifact = registered(&root, b"data", false);
        let outcome = ChecksumVerifier::verify(&artifact, &root, Timestamp::from_unix_millis(6));
        assert_eq!(
            outcome.state,
            IntegrityState::Partial,
            "内容完好但不可变保护缺失应是 PARTIAL"
        );
        assert!(
            !outcome.content_is_trustworthy(),
            "PARTIAL 不得当完整数据分析"
        );
        assert!(outcome.needs_attention());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn content_only_check_rejects_untagged_checksum() {
        let error = ChecksumVerifier::verify_content("md5:abcd", b"x")
            .expect_err("无算法前缀的校验和必须报错");
        assert!(matches!(
            error.failure,
            StorageFailure::Integrity(IntegrityTarget::FileHash, _)
        ));
        assert!(
            ChecksumVerifier::verify_content(&Fingerprint::of_bytes(b"x").sha256, b"x").unwrap()
        );
    }
}
