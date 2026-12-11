//! 随码内嵌内容与磁盘目录的对账（`shipped` 模块头承诺的守护，Stage 6）。
//!
//! # 为什么这是测试而不是注释
//!
//! [`jpa_agent_skill::shipped`] 用 `include_str!` 把十个 Skill 的 `manifest.yaml`
//! 与 `SKILL.md` 编进二进制，理由是运行时不该去找「Skill 目录在哪」（D-304 同型纪律：
//! 常驻设施不得依赖 cwd）。代价是内容有了两份，而两份会分叉：改了 `skills/` 目录却
//! 忘了重编译，磁盘与二进制就说出两个答案。本文件把「内嵌 == 磁盘」钉成断言。
//!
//! # 四族
//!
//! 1. **逐字节相同**：内嵌原文 == `skills/<dir>/<file>`（最直接的形态）；
//! 2. **目录集合相同**：磁盘既不能多出第 11 个，也不能少一个（少一个会连编译都过不了，
//!    多一个是静默漏装——只有集合断言拦得住）；
//! 3. **模型级相同**：从磁盘 `load_tree` 的结果与 `shipped::load()` 逐条相等，
//!    并把 `manifest_hash` 对齐（防止「文本不同但解析相同」的反向侥幸）；
//! 4. **与 POC-16 冻结集同源**（**O5**）：内嵌的十个 Skill 的 ID 集合等于冻结集，
//!    且冻结维度（ID/版本/风险/分类/权限/能力）逐条不漂移——「落盘后不得回改」
//!    原先只钉住磁盘目录，这一族把它推进到二进制里那份。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use jpa_agent_skill::loader::{load_tree, MANIFEST_FILE, SKILL_DOC_FILE};
use jpa_agent_skill::manifest::SkillManifest;
use jpa_agent_skill::shipped::{ShippedSkill, SHIPPED_SKILLS};

fn crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn shipped_dir(skill: &ShippedSkill) -> PathBuf {
    crate_dir().join("skills").join(skill.dir)
}

fn frozen_dir() -> PathBuf {
    crate_dir()
        .join("../../poc/poc-16-cli-skill/fixtures/skills")
        .canonicalize()
        .expect("POC-16 冻结集必须存在（D-316 验收锚）")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读 {} 失败：{error}", path.display()))
}

fn subdirs(root: &Path) -> BTreeSet<String> {
    std::fs::read_dir(root)
        .unwrap_or_else(|error| panic!("读 {} 失败：{error}", root.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
        .collect()
}

// --------------------------------------------------------------------------------
// 族 1：逐字节
// --------------------------------------------------------------------------------

#[test]
fn embedded_manifest_text_is_byte_identical_to_the_on_disk_file() {
    for skill in SHIPPED_SKILLS.iter() {
        let path = shipped_dir(skill).join(MANIFEST_FILE);
        assert_eq!(
            skill.manifest_yaml,
            read(&path).as_str(),
            "{}: 内嵌 manifest 与磁盘不同（改目录后忘了重编译，或反之）",
            skill.dir
        );
    }
}

#[test]
fn embedded_doc_text_is_byte_identical_to_the_on_disk_file() {
    for skill in SHIPPED_SKILLS.iter() {
        let path = shipped_dir(skill).join(SKILL_DOC_FILE);
        assert_eq!(
            skill.doc_md,
            read(&path).as_str(),
            "{}: 内嵌 SKILL.md 与磁盘不同",
            skill.dir
        );
    }
}

// --------------------------------------------------------------------------------
// 族 2：集合
// --------------------------------------------------------------------------------

#[test]
fn the_shipped_set_and_the_directory_set_are_the_same_ten() {
    let embedded: BTreeSet<&str> = SHIPPED_SKILLS.iter().map(|skill| skill.dir).collect();
    let on_disk = subdirs(&crate_dir().join("skills"));
    assert_eq!(embedded.len(), 10, "随码 Skill 必须恰好十个");
    assert_eq!(
        embedded,
        on_disk
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<&str>>(),
        "磁盘目录与内嵌清单必须一一对应：多出的是漏装，缺少的是幽灵条目"
    );
}

#[test]
fn directory_names_match_the_skill_id_after_dropping_the_prefix() {
    for skill in SHIPPED_SKILLS.iter() {
        let manifest = SkillManifest::from_yaml(skill.manifest_yaml)
            .unwrap_or_else(|error| panic!("{}: {}", skill.dir, error));
        assert_eq!(
            manifest.skill.id.trim_start_matches("jpa."),
            skill.dir,
            "{}: §4.1 目录命名规则",
            skill.dir
        );
    }
}

// --------------------------------------------------------------------------------
// 族 3：模型级
// --------------------------------------------------------------------------------

#[test]
fn loading_from_disk_yields_the_same_skills_as_the_embedded_tree() {
    let from_disk = load_tree(&crate_dir().join("skills")).expect("磁盘装载");
    let from_embed = jpa_agent_skill::shipped::load().expect("内嵌装载");
    assert_eq!(from_disk.len(), from_embed.len());
    for (disk, embed) in from_disk.iter().zip(from_embed.iter()) {
        assert_eq!(
            disk.manifest, embed.manifest,
            "{}: 模型级不一致",
            embed.manifest.skill.id
        );
        assert_eq!(
            disk.manifest.manifest_hash(),
            embed.manifest.manifest_hash(),
            "{}: manifest_hash 必须同源",
            embed.manifest.skill.id
        );
    }
}

// --------------------------------------------------------------------------------
// 族 4：与 POC-16 冻结集同源（O5）
// --------------------------------------------------------------------------------

#[test]
fn shipped_skills_are_the_frozen_poc16_set() {
    let frozen = subdirs(&frozen_dir());
    let shipped: BTreeSet<String> = SHIPPED_SKILLS
        .iter()
        .map(|skill| SkillManifest::from_yaml(skill.manifest_yaml).expect("内嵌 manifest"))
        .map(|manifest| manifest.skill.id.trim_start_matches("jpa.").to_string())
        .collect();
    assert_eq!(shipped, frozen, "随码十 Skill 的 ID 集合必须等于冻结集");
}

#[test]
fn embedded_manifests_keep_the_frozen_dimensions() {
    // 冻结维度（ID/版本/风险/分类/权限）逐条对，`capabilities` 只要求冻结集声明的
    // 每条都还在（Stage 6 允许增补真出口映射）。整份 `manifest_hash` 在这里**故意
    // 不对**：`inputs`/`outputs` 不在冻结范围内，Stage 6 要按能力参数表深化它们，
    // 拿整份摘要去钉等于禁止深化——那会让改动者绕过测试而不是修正内容。
    for skill in SHIPPED_SKILLS.iter() {
        let frozen_path = frozen_dir().join(skill.dir).join(MANIFEST_FILE);
        if !frozen_path.exists() {
            panic!("冻结集缺 {}（正式臂锚 D-316）", skill.dir);
        }
        let embedded = SkillManifest::from_yaml(skill.manifest_yaml).expect("内嵌 manifest");
        let frozen = SkillManifest::from_yaml(&read(&frozen_path)).expect("冻结 manifest");
        let (body, anchor) = (&embedded.skill, &frozen.skill);
        assert_eq!(body.id, anchor.id, "{}: ID 漂移", skill.dir);
        assert_eq!(body.version, anchor.version, "{}: 版本漂移", skill.dir);
        assert_eq!(
            body.risk_level, anchor.risk_level,
            "{}: 风险漂移",
            skill.dir
        );
        assert_eq!(body.category, anchor.category, "{}: 分类漂移", skill.dir);
        assert_eq!(
            body.permissions.iter().collect::<BTreeSet<_>>(),
            anchor.permissions.iter().collect::<BTreeSet<_>>(),
            "{}: 权限漂移",
            skill.dir
        );
        for capability in &anchor.capabilities {
            assert!(
                body.capabilities.contains(capability),
                "{}: 冻结集声明的 {capability} 在内嵌版里不见了",
                skill.dir
            );
        }
    }
}
