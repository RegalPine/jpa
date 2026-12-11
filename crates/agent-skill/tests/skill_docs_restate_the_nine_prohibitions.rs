//! Skill 层的两条硬约束：文档与 manifest 不漂移、§18.4 九禁令在 Skill 层重申。
//!
//! # 为什么这两条要单独一个文件
//!
//! 计划 Stage 6 的验收锚要求「每个 = 完整 manifest.yaml + SKILL.md 五段」，
//! Stage 4 的 DoD 要求「§18.4 分析正确性九禁令复用各域既有断言**并在 Skill 层重申**」。
//! 两条都落在 `SKILL.md` 的文本上，而文本是最容易被「顺手改一句」改坏的东西：
//!
//! - 文档里写了 manifest 没声明的能力或权限 ⇒ Agent 照着文档申请，闸门按 manifest 拒，
//!   排查时两边说法不一致（最坏情况是评审以为已授权）；
//! - 禁令被压缩成一句「注意不要过度解读」⇒ 等于没有重申：Skill 是 Agent 的行为说明书，
//!   禁令必须以可判定的措辞出现在 `Constraints` 段，并且十条 Skill 合起来覆盖全部九条。
//!
//! # 判据为什么是「编号 + 否定式措辞」而不是关键词
//!
//! 关键词（「死锁」「因果」）会随措辞改写而失效，也会误命中正常描述。本文件要求每条
//! 重申都带 `§18.4 第 N 条` 的编号锚点（可追溯到规范原文的哪一条），并要求同一个
//! bullet 里出现否定式措辞（`不等于` / `不是` / `不得` / `不构成` / `禁止` / `≠`）——
//! 只写编号不写内容、或者写成正面断言（把禁令说成要求）都会判红。

use std::collections::{BTreeMap, BTreeSet};

use jpa_agent_skill::loader::{SkillDoc, SKILL_DOC_SECTIONS};
use jpa_agent_skill::manifest::SkillManifest;
use jpa_agent_skill::shipped::SHIPPED_SKILLS;

/// 能力 ID 的命名空间（06-003 §5 的能力表前缀）。
const CAPABILITY_NAMESPACES: [&str; 9] = [
    "analysis",
    "profile",
    "diagnostic",
    "jvm",
    "environment",
    "report",
    "investigation",
    "test",
    "data",
];

/// 权限名的命名空间（06-003 §9.2 的 dot 形式）。
const PERMISSION_NAMESPACES: [&str; 4] = ["dataset", "metrics", "dump", "report"];

/// 否定式措辞：禁令必须是否定句，写成正面要求就失去了「禁止」的语义。
const NEGATIONS: [&str; 6] = ["不等于", "不是", "不得", "不构成", "禁止", "≠"];

/// 两个诊断类 Skill（O6 的适用范围：8 分析类 + 2 诊断类）。
const DIAGNOSTIC_SKILLS: [&str; 2] = ["root-cause-investigation", "performance-regression"];

/// 取某个二级标题下的正文（到下一个二级标题为止）。
fn section<'a>(doc: &'a SkillDoc, title: &str) -> &'a str {
    let marker = format!("## {title}");
    let start = doc
        .body
        .find(&marker)
        .unwrap_or_else(|| panic!("缺二级标题 {marker}"));
    let rest = &doc.body[start + marker.len()..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    rest[..end].trim()
}

/// `Constraints` 段按 bullet 切开（每个 bullet 是一条独立的约束）。
fn bullets(constraints: &str) -> Vec<&str> {
    constraints
        .split("\n- ")
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

/// 一个 bullet 命中的禁令编号（`§18.4 第 N 条`）。
fn prohibition_numbers(bullet: &str) -> Vec<u8> {
    (1_u8..=9)
        .filter(|number| bullet.contains(&format!("§18.4 第 {number} 条")))
        .collect()
}

/// 扫出文本里形如 `namespace.name` 的标识（能力 ID 与权限名的共同形态）。
fn dotted_tokens(text: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let bytes: Vec<char> = text.chars().collect();
    let is_word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_alphabetic() && bytes[index] != '_' {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && is_word(bytes[index]) {
            index += 1;
        }
        // 只有「点 + 字母」才继续吃，构成 `a.b` 形态。
        if index + 1 < bytes.len() && bytes[index] == '.' && bytes[index + 1].is_ascii_alphabetic()
        {
            let mut end = index + 1;
            while end < bytes.len() && is_word(bytes[end]) {
                end += 1;
            }
            tokens.insert(bytes[start..end].iter().collect());
            index = end;
        }
    }
    tokens
}

fn parse_all() -> Vec<(String, SkillManifest, SkillDoc)> {
    SHIPPED_SKILLS
        .iter()
        .map(|skill| {
            let manifest = SkillManifest::from_yaml(skill.manifest_yaml)
                .unwrap_or_else(|error| panic!("{}: manifest 解析失败 {error:?}", skill.dir));
            let doc = SkillDoc::parse(skill.doc_md).unwrap_or_else(|error| {
                panic!("{}: SKILL.md 违规 {}", skill.dir, error.disclose())
            });
            (skill.dir.to_string(), manifest, doc)
        })
        .collect()
}

#[test]
fn front_matter_agrees_with_the_manifest_and_the_directory_name() {
    // 两份说法必须一致：SKILL.md 是 Agent 看的说明书，manifest 是闸门看的契约。
    // description 分叉时，Agent 会按文档理解能力范围，而闸门按 manifest 判定。
    for (dir, manifest, doc) in parse_all() {
        assert_eq!(
            doc.name(),
            Some(dir.as_str()),
            "{dir}: front-matter 的 name 必须是目录名（§4.1）"
        );
        assert_eq!(
            doc.front_matter.get("description").map(String::as_str),
            Some(manifest.skill.description.as_str()),
            "{dir}: SKILL.md 的 description 必须与 manifest 逐字相同"
        );
    }
}

#[test]
fn every_shipped_doc_keeps_the_five_sections_and_names_its_single_output_key() {
    for (dir, manifest, doc) in parse_all() {
        assert_eq!(
            doc.sections,
            SKILL_DOC_SECTIONS.to_vec(),
            "{dir}: §4.3 的五段必须齐备且顺序不变"
        );
        assert_eq!(
            manifest.skill.outputs.len(),
            1,
            "{dir}: §4.2 的输出面是单键"
        );
        let output = &manifest.skill.outputs[0].name;
        assert!(
            section(&doc, "Output").contains(output.as_str()),
            "{dir}: Output 段必须点名输出键 {output}，否则调用方不知道产物落在哪"
        );
        // 五段都不能是空壳：只有标题没有内容的 SKILL.md 等于没写。
        for title in SKILL_DOC_SECTIONS {
            assert!(
                section(&doc, title).len() > 20,
                "{dir}: {title} 段是空壳（不足 20 字符）"
            );
        }
    }
}

#[test]
fn every_shipped_doc_declares_exactly_the_capabilities_and_permissions_of_its_manifest() {
    for (dir, manifest, doc) in parse_all() {
        let preconditions = section(&doc, "Preconditions");
        for capability in &manifest.skill.capabilities {
            assert!(
                preconditions.contains(capability.as_str()),
                "{dir}: Preconditions 段没有声明 manifest 的能力 {capability}"
            );
        }
        for permission in &manifest.skill.permissions {
            assert!(
                preconditions.contains(permission.as_str()),
                "{dir}: Preconditions 段没有声明 manifest 的权限 {permission}"
            );
        }
        // 反向：文档不得声称 manifest 没给的能力/权限（Agent 照文档申请会被闸门拒）。
        let declared: BTreeSet<&str> = manifest
            .skill
            .capabilities
            .iter()
            .chain(manifest.skill.permissions.iter())
            .map(String::as_str)
            .collect();
        for token in dotted_tokens(&doc.body) {
            let (namespace, _) = token.split_once('.').expect("dotted");
            let is_capability = CAPABILITY_NAMESPACES.contains(&namespace);
            let is_permission = PERMISSION_NAMESPACES.contains(&namespace);
            if !is_capability && !is_permission {
                continue;
            }
            assert!(
                declared.contains(token.as_str()),
                "{dir}: SKILL.md 提到 {token}，但 manifest 既没声明这条能力也没声明这条权限"
            );
        }
    }
}

#[test]
fn the_nine_prohibitions_are_restated_across_the_shipped_skill_docs() {
    let mut coverage: BTreeMap<u8, BTreeSet<String>> = BTreeMap::new();
    for (dir, _, doc) in parse_all() {
        let constraints = section(&doc, "Constraints");
        let mut hits = BTreeSet::new();
        for bullet in bullets(constraints) {
            let numbers = prohibition_numbers(bullet);
            if numbers.is_empty() {
                continue;
            }
            assert!(
                NEGATIONS.iter().any(|negation| bullet.contains(negation)),
                "{dir}: 禁令条目必须是否定句（{} 之一），实际：{bullet}",
                NEGATIONS.join(" / ")
            );
            for number in numbers {
                hits.insert(number);
                coverage.entry(number).or_default().insert(dir.clone());
            }
        }
        assert!(
            !hits.is_empty(),
            "{dir}: Constraints 段一条 §18.4 禁令都没有——Skill 层必须重申适用禁令"
        );
    }
    let covered: BTreeSet<u8> = coverage.keys().copied().collect();
    let expected: BTreeSet<u8> = (1_u8..=9).collect();
    assert_eq!(
        covered,
        expected,
        "十条 Skill 的 Constraints 段合起来必须覆盖 §18.4 全部九条禁令，缺：{:?}",
        expected.difference(&covered).collect::<Vec<_>>()
    );
}

#[test]
fn the_two_diagnostic_skills_restate_the_inference_and_no_unique_root_cause_rules() {
    for (dir, _, doc) in parse_all() {
        if !DIAGNOSTIC_SKILLS.contains(&dir.as_str()) {
            continue;
        }
        let constraints = section(&doc, "Constraints");
        let numbers: BTreeSet<u8> = bullets(constraints)
            .iter()
            .flat_map(|bullet| prohibition_numbers(bullet))
            .collect();
        for required in [8_u8, 9_u8] {
            assert!(
                numbers.contains(&required),
                "{dir}: 诊断类必须重申 §18.4 第 {required} 条（统计推断不得伪装成观测 / \
                 证据不足不得输出唯一根因），实际命中 {numbers:?}"
            );
        }
        assert!(
            constraints.contains("O6"),
            "{dir}: 诊断类必须重申 O6（不升格为根因判定、限制披露原样透传）"
        );
        assert!(
            section(&doc, "Output").contains("限制披露原样透传"),
            "{dir}: Output 段必须写明限制披露原样透传（O6）"
        );
    }
}

#[test]
fn prohibition_anchors_point_at_real_bullets_not_at_prose() {
    // 防「把编号写进 Purpose 段充数」：编号只能出现在 Constraints 段。
    for (dir, _, doc) in parse_all() {
        for title in SKILL_DOC_SECTIONS {
            let text = section(&doc, title);
            let mentions = (1_u8..=9).any(|number| text.contains(&format!("§18.4 第 {number} 条")));
            assert_eq!(
                mentions,
                title == "Constraints",
                "{dir}: §18.4 禁令编号只应出现在 Constraints 段，却出现在 {title} 段"
            );
        }
    }
}
