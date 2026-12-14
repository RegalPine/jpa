//! JVM 运行时身份的多源比对与披露（R2 折中方案 / `JPA-04-012 §4.4`、`§16.5`）。
//!
//! # 边界（这条边界是整个模块存在的理由）
//!
//! [`jpa_domain::jvm_identity::JvmRuntimeIdentity`] 只承载事实；**比对**是判定，判定必须住在
//! 本 crate（`JPA-02` 系列：领域层不做启发式）。同时 §16.5 的闸门语义**不在本模块改动**：
//!
//! - `target_identity_matches` 仍由「证据目标 == 上下文目标」决定（见 `evidence::target_matches`
//!   与 `diagnosis_service` 的装载段）；
//! - 本模块回答的是另一个问题：**手上这些身份材料彼此是否指向同一实例、还差哪一项事实**。
//!   这句话进报告，用户才知道下一轮该带 `--pid` 还是该补一份 thread dump。
//!
//! 把 §16.5 的布尔判据改成「有多源身份就放行」等于把 POSSIBLE 抬成凭据不足的高档——
//! 那是规范明文禁止的（「如果无法达到确认标准，不得使用 CONFIRMED」）。
//!
//! # 三值而不是布尔
//!
//! [`facts_agree`] 返回 `Option<bool>`：两条身份**没有任何共同在场的字段**时，「一致」与
//! 「不一致」都是编造。这一档 `None` 必须一路传到报告文本，不能被折叠成 `false`
//! （与 §21.4「没判」不等于「判红」同一纪律）。

use jpa_domain::jvm_identity::{IdentitySource, JvmRuntimeIdentity, IDENTITY_FACTS};

/// 两条身份是否指向同一实例。
///
/// - `Some(true)`：至少有一项共同在场的事实相等，且**没有任何**共同事实相悖；
/// - `Some(false)`：存在相悖的共同事实（PID 相同但版本不同也算相悖——那是两次启动）；
/// - `None`：没有共同在场的事实，无从判断。
///
/// PID 复用是真实存在的现象（`JPA-02-002 §7.5` 因此禁止单靠 PID 认定身份），所以
/// 「PID 相同」只算「有一项一致」，不算「身份确认」；确认需要 `started_at_ms` 或
/// `vm_version` 这类第二分量，而那是 [`ProcessIdentity`](jpa_domain::process::ProcessIdentity)
/// 的三件套要求，不在本模块的职权内。
#[must_use]
pub fn facts_agree(a: &JvmRuntimeIdentity, b: &JvmRuntimeIdentity) -> Option<bool> {
    let shared = IDENTITY_FACTS
        .iter()
        .filter_map(|fact| Some((fact, a.field(fact)?, b.field(fact)?)));
    let mut compared = 0usize;
    for (_, left, right) in shared {
        compared += 1;
        if left != right {
            // 任一共同事实相悖即为「不是同一次运行」，不必再看后面的字段。
            return Some(false);
        }
    }
    (compared > 0).then_some(true)
}

/// 把一批身份材料投影成一句可披露的话（进 `identity_note`，不参与判定）。
///
/// 措辞纪律：只说「有哪些来源、各缺哪一项、两两是否可比」，**不**出现「身份已确认」
/// 一类升档语气——本函数被调用的那一轮往往正是闸门 unmet 的那一轮。
#[must_use]
pub fn disclose(inputs: &[JvmRuntimeIdentity]) -> String {
    if inputs.is_empty() {
        return "身份输入：本轮没有任何 JVM 运行时身份事实（既无 `--pid`，数据集也未自报）"
            .to_string();
    }
    let mut parts: Vec<String> = Vec::with_capacity(inputs.len() + 1);
    for input in inputs {
        let missing = input.missing_facts();
        // 在场事实连带取值一起报：光说「有 pid」而不说 pid 是多少，用户仍得
        // 自己回头对 `--pid`；而本行不进判定，多给一个数字不升档。
        let present: Vec<String> = IDENTITY_FACTS
            .iter()
            .filter_map(|fact| input.field(fact).map(|value| format!("{fact}={value}")))
            .collect();
        parts.push(format!(
            "{}·{}（{}；{}/{} 项事实，缺 {}）",
            input.source.label(),
            capability_of(input.source),
            if present.is_empty() {
                "无在场事实".to_string()
            } else {
                present.join(" ")
            },
            input.fact_count(),
            IDENTITY_FACTS.len(),
            if missing.is_empty() {
                "无".to_string()
            } else {
                missing.join("/")
            }
        ));
    }
    let verdict = match inputs.len() {
        0 | 1 => "只有单一来源，谈不上跨源一致".to_string(),
        _ => {
            // 两两比对，取最弱的一档作为总结论：任一对不可判定就是「不可判定」，
            // 任一对相悖就是「相悖」，全部一致才说「可比且不相悖」。
            let mut any_unknown = false;
            let mut any_conflict = false;
            for (index, left) in inputs.iter().enumerate() {
                for right in &inputs[index + 1..] {
                    match facts_agree(left, right) {
                        None => any_unknown = true,
                        Some(false) => any_conflict = true,
                        Some(true) => {}
                    }
                }
            }
            if any_conflict {
                "存在相悖的共同事实（可能是两次启动）".to_string()
            } else if any_unknown {
                "存在没有共同事实的成对来源，无法判定".to_string()
            } else {
                "共同事实可比且不相悖（仍不等于 §16.5 的身份一致判据）".to_string()
            }
        }
    };
    format!("身份输入：{}；{verdict}", parts.join("、"))
}

/// 某类身份材料的固定能力说明（与 [`disclose`] 的在场事实集互补：前者说能给什么，
/// 后者说这一次真给出了什么）。
#[must_use]
pub fn capability_of(source: IdentitySource) -> &'static str {
    match source {
        IdentitySource::HprofHeader => "文件头只有采集时刻",
        IdentitySource::ThreadDumpVmMetadata => "自报 PID/版本/时间行",
        IdentitySource::JfrChunk => "chunk 头给时刻与版本",
        IdentitySource::UserSupplied => "调用方申报",
        IdentitySource::Unknown => "出处不明，不参与一致性陈述",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(value: u32, source: IdentitySource) -> JvmRuntimeIdentity {
        JvmRuntimeIdentity::with_pid(Some(u64::from(value)), source)
    }

    #[test]
    fn two_identities_without_a_shared_fact_are_undecidable() {
        // 一条只有 PID、一条只有采集时刻：说「一致」或「不一致」都是编造。
        let only_pid = pid(4321, IdentitySource::UserSupplied);
        let only_time = JvmRuntimeIdentity {
            captured_at_ms: Some(1_767_225_600_000),
            source: IdentitySource::HprofHeader,
            ..JvmRuntimeIdentity::default()
        };
        assert_eq!(facts_agree(&only_pid, &only_time), None);
    }

    #[test]
    fn a_conflicting_shared_fact_says_so_even_when_other_facts_agree() {
        let first = JvmRuntimeIdentity {
            pid: Some(4321),
            jdk_major: Some(21),
            source: IdentitySource::ThreadDumpVmMetadata,
            ..JvmRuntimeIdentity::default()
        };
        let second = JvmRuntimeIdentity {
            pid: Some(4322),
            jdk_major: Some(21),
            source: IdentitySource::ThreadDumpVmMetadata,
            ..JvmRuntimeIdentity::default()
        };
        assert_eq!(facts_agree(&first, &second), Some(false));
    }

    #[test]
    fn agreeing_facts_report_true_but_do_not_claim_a_confirmed_identity() {
        let first = JvmRuntimeIdentity {
            pid: Some(4321),
            vm_version: Some("21.0.2+13".to_string()),
            source: IdentitySource::ThreadDumpVmMetadata,
            ..JvmRuntimeIdentity::default()
        };
        let second = JvmRuntimeIdentity {
            pid: Some(4321),
            vm_version: Some("21.0.2+13".to_string()),
            source: IdentitySource::UserSupplied,
            ..JvmRuntimeIdentity::default()
        };
        assert_eq!(facts_agree(&first, &second), Some(true));
        // 披露文本必须自带那一句「不等于 §16.5 判据」。
        let text = disclose(&[first, second]);
        assert!(text.contains("不等于 §16.5"), "{text}");
        assert!(text.contains("USER_SUPPLIED"), "{text}");
    }

    #[test]
    fn the_disclosure_names_the_missing_facts_instead_of_repeating_unmet() {
        let only_pid = pid(4321, IdentitySource::UserSupplied);
        let text = disclose(&[only_pid]);
        assert!(text.contains("USER_SUPPLIED"), "{text}");
        assert!(text.contains("缺 vm_version"), "{text}");
        assert!(text.contains("单一来源"), "{text}");
        // 在场事实要连带取值，否则用户还得自己回头对 `--pid`。
        assert!(text.contains("pid=4321"), "{text}");
        assert!(text.contains("调用方申报"), "{text}");
    }

    #[test]
    fn an_empty_input_set_says_there_was_no_identity_at_all() {
        let text = disclose(&[]);
        assert!(text.contains("没有任何 JVM 运行时身份事实"), "{text}");
    }

    #[test]
    fn conflicting_pairs_win_over_agreeing_pairs() {
        let a = pid(1, IdentitySource::UserSupplied);
        let b = pid(2, IdentitySource::ThreadDumpVmMetadata);
        let c = pid(2, IdentitySource::JfrChunk);
        let text = disclose(&[a, b, c]);
        assert!(text.contains("相悖"), "{text}");
    }
}
