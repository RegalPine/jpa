//! 自检与反证（PD-98 纪律：判红分支必须真跑，不读盘反证在内存中做）。
//!
//! 冻结完整性验证：`frozen-manifests.sha256`（20 行，`shasum -a 256` 格式
//! `<hex>  <path>`）逐条重算比对。sha256 用本文件内置的 FIPS 180-4 纯实现
//! ——原型臂**零新增依赖**（O7 白名单只有 serde_yaml_ng / pdf-writer 两个，
//! 且都归正式臂），已知测试向量钉死实现正确性。
//!
//! 反证臂（门禁 `33b-poc-16-selftest` 调用 `--selftest`）：篡改 manifest /
//! 哈希 / 契约表 / 期望值四类必红路径在**内存中**构造并断言确实被拦，
//! 不回写任何冻结文件。

use crate::{Reject, Verdict};

/// FIPS 180-4 轮常量。
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// sha256 十六进制摘要（FIPS 180-4，正确性由已知向量测试钉死）。
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        let (mut e, mut f, mut g, mut hh) = (h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// 解析 `shasum -a 256` 行：`<hex>  <path>`（两个空格分隔）。
pub fn parse_hash_line(line: &str) -> Option<(String, String)> {
    let line = line.trim_end_matches('\n');
    if line.len() < 67 || !line.is_char_boundary(66) {
        return None;
    }
    let hex = line.get(0..64)?;
    let rest = line.get(66..)?; // 跳过 "  "
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) || !rest.starts_with("skills/") {
        return None;
    }
    Some((hex.to_ascii_lowercase(), rest.to_string()))
}

/// 逐条重算比对冻结哈希（真读盘；任何一条不等即红）。
pub fn verify_frozen_hashes() -> Verdict {
    let path = crate::fixtures_dir().join("frozen-manifests.sha256");
    let text = std::fs::read_to_string(&path).map_err(|e| Reject {
        rule: "hash_file_unreadable",
        subject: e.to_string(),
    })?;
    let mut count = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (hex, rel) = parse_hash_line(line).ok_or(Reject {
            rule: "hash_line_malformed",
            subject: line.to_string(),
        })?;
        let file = crate::fixtures_dir().join(&rel);
        let data = std::fs::read(&file).map_err(|e| Reject {
            rule: "frozen_file_unreadable",
            subject: e.to_string(),
        })?;
        let actual = sha256_hex(&data);
        if actual != hex {
            return Err(Reject {
                rule: "hash_mismatch",
                subject: rel,
            });
        }
        count += 1;
    }
    if count != 20 {
        return Err(Reject {
            rule: "hash_entry_count_must_be_20",
            subject: count.to_string(),
        });
    }
    Ok(())
}

/// 翻转十六进制字符串的末位字符（构造必红反证）。
pub fn tamper_hex(hex: &str) -> String {
    let mut bytes: Vec<char> = hex.chars().collect();
    let last = bytes.last_mut().expect("非空 hex");
    *last = if *last == '0' { '1' } else { '0' };
    bytes.into_iter().collect()
}

/// 全量自检（--selftest 臂入口）：每项 (名称, 是否通过)。
pub fn run_selftests() -> Vec<(&'static str, bool)> {
    vec![
        (
            "selftest.sha256_known_vectors",
            check_sha256_known_vectors().is_ok(),
        ),
        (
            "selftest.frozen_hashes_verify",
            verify_frozen_hashes().is_ok(),
        ),
        (
            "selftest.tamper_manifest_rejected",
            tamper_manifest_rejected().is_ok(),
        ),
        (
            "selftest.tamper_hash_rejected",
            tamper_hash_rejected().is_ok(),
        ),
        (
            "selftest.tamper_contract_rejected",
            tamper_contract_rejected().is_ok(),
        ),
        (
            "selftest.tamper_expected_rejected",
            tamper_expected_rejected().is_ok(),
        ),
    ]
}

fn check_sha256_known_vectors() -> Verdict {
    let need = |cond: bool, subject: String| {
        if cond {
            Ok(())
        } else {
            Err(Reject {
                rule: "sha256_vector_failed",
                subject,
            })
        }
    };
    need(
        sha256_hex(b"abc") == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "abc".into(),
    )?;
    need(
        sha256_hex(b"") == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "<empty>".into(),
    )?;
    // 跨越多个 64 字节块的长输入（"a" × 1000，外部 hashlib 实测值）
    let long = vec![b'a'; 1000];
    need(
        sha256_hex(&long) == "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3",
        "'a'×1000".into(),
    )
}

/// 反证 1：篡改 manifest 能力词（内存中）→ validate 必拦 unknown_capability。
pub fn tamper_manifest_rejected() -> Verdict {
    let path = crate::fixtures_dir().join("skills/gc-analysis/manifest.json");
    let text = std::fs::read_to_string(&path).map_err(|e| Reject {
        rule: "frozen_file_unreadable",
        subject: e.to_string(),
    })?;
    let tampered = text.replace("analysis.gc", "shell.exec");
    let m = crate::manifest::parse_json(&tampered).map_err(|e| Reject {
        rule: "tamper_setup_failed",
        subject: e,
    })?;
    match crate::manifest::validate(&m) {
        Err(Reject {
            rule: "unknown_capability",
            ..
        }) => Ok(()),
        other => Err(Reject {
            rule: "tamper_not_caught",
            subject: format!("{other:?}"),
        }),
    }
}

/// 反证 2：篡改哈希表首条 hex（内存中）→ 比对必不等。
pub fn tamper_hash_rejected() -> Verdict {
    let path = crate::fixtures_dir().join("frozen-manifests.sha256");
    let text = std::fs::read_to_string(&path).map_err(|e| Reject {
        rule: "hash_file_unreadable",
        subject: e.to_string(),
    })?;
    let first = text.lines().next().ok_or(Reject {
        rule: "hash_file_empty",
        subject: path.display().to_string(),
    })?;
    let (hex, rel) = parse_hash_line(first).ok_or(Reject {
        rule: "hash_line_malformed",
        subject: first.to_string(),
    })?;
    let file = crate::fixtures_dir().join(&rel);
    let data = std::fs::read(&file).map_err(|e| Reject {
        rule: "frozen_file_unreadable",
        subject: e.to_string(),
    })?;
    let need = |cond: bool, subject: String| {
        if cond {
            Ok(())
        } else {
            Err(Reject {
                rule: "tamper_not_caught",
                subject,
            })
        }
    };
    need(
        sha256_hex(&data) != tamper_hex(&hex),
        format!("{rel}: 篡改 hex 必须与真实哈希不等"),
    )
}

/// 反证 3：篡改契约表关键码语义（内存中）→ verify_contract 必拦。
pub fn tamper_contract_rejected() -> Verdict {
    let mut c = crate::cli_contract::load_frozen().map_err(|e| Reject {
        rule: "tamper_setup_failed",
        subject: e,
    })?;
    c.exit_code_semantics.insert("8".into(), "执行完成".into());
    match crate::cli_contract::verify_contract(&c) {
        Err(Reject {
            rule: "exit_code_semantics_anchor",
            ..
        }) => Ok(()),
        other => Err(Reject {
            rule: "tamper_not_caught",
            subject: format!("{other:?}"),
        }),
    }
}

/// 反证 4：篡改期望值 count（内存中）→ 一致性对账必拦。
pub fn tamper_expected_rejected() -> Verdict {
    let mut expected = crate::consistency::load_expected("case-gc").map_err(|e| Reject {
        rule: "tamper_setup_failed",
        subject: e,
    })?;
    expected.insert("count".into(), serde_json::json!(5.0));
    let path = crate::fixtures_dir().join("cases/case-gc/input.json");
    let text = std::fs::read_to_string(&path).map_err(|e| Reject {
        rule: "frozen_file_unreadable",
        subject: e.to_string(),
    })?;
    let input: crate::consistency::GcInput = serde_json::from_str(&text).map_err(|e| Reject {
        rule: "tamper_setup_failed",
        subject: e.to_string(),
    })?;
    let fields = crate::consistency::compute_gc(&input).map_err(|r| Reject {
        rule: "tamper_setup_failed",
        subject: r.to_string(),
    })?;
    match crate::consistency::verify_against_expected("case-gc", &fields, &expected) {
        Err(Reject {
            rule: "field_value_mismatch",
            ..
        }) => Ok(()),
        other => Err(Reject {
            rule: "tamper_not_caught",
            subject: format!("{other:?}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors_pass() {
        check_sha256_known_vectors().expect("FIPS 180-4 已知向量必须全过");
    }

    #[test]
    fn frozen_hashes_all_match() {
        verify_frozen_hashes().expect("20 条冻结哈希必须全部复现");
    }

    #[test]
    fn tampered_manifest_is_caught() {
        tamper_manifest_rejected().expect("篡改 manifest 必须被 unknown_capability 拦下");
    }

    #[test]
    fn tampered_hash_is_caught() {
        tamper_hash_rejected().expect("篡改 hex 必须与真实哈希不等");
    }

    #[test]
    fn tampered_contract_is_caught() {
        tamper_contract_rejected().expect("篡改契约表语义必须被锚点判据拦下");
    }

    #[test]
    fn tampered_expected_is_caught() {
        tamper_expected_rejected().expect("篡改期望值必须被对账拦下");
    }

    #[test]
    fn parse_hash_line_shapes() {
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  skills/gc-analysis/manifest.json";
        let (hex, rel) = parse_hash_line(good).expect("合法行可解析");
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(rel, "skills/gc-analysis/manifest.json");
        assert!(parse_hash_line("short line").is_none(), "短行拒绝");
        assert!(
            parse_hash_line("zz7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  skills/x/manifest.json").is_none(),
            "非 hex 拒绝"
        );
    }

    #[test]
    fn all_selftests_pass() {
        for (name, ok) in run_selftests() {
            assert!(ok, "{name} 必须通过");
        }
    }
}
