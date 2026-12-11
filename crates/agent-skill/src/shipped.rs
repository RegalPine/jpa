//! 随码发布的十个 Skill（06-003 §4.1 目录布局，WP-P9-007/008，Stage 6）。
//!
//! # 为什么要内嵌一份
//!
//! [`crate::loader::load_tree`] 从文件系统装载，那是**部署态**的通道（用户自定义
//! Skill 装在数据目录里）。而产品自带的十个 Skill 如果只能从磁盘读，运行时就得到
//! 处寻找「Skill 目录在哪」——`current_exe` 的相对位置随打包方式漂移，`cwd` 更是
//! 用户可控（P8 收口时 D-304 处理过同一类问题：常驻审计不得依赖 cwd）。内嵌之后
//! 「装了哪些 Skill」是编译期事实，与调用方的工作目录无关。
//!
//! # 双源风险与它的守护
//!
//! 内嵌会产生两份内容，因此 [`crate::shipped`] 必须与 `skills/` 目录逐字节相同——
//! 这条不靠自觉，由 `tests/shipped_matches_the_on_disk_tree.rs` 用 `manifest_hash`
//! 与 `SKILL.md` 原文对账钉住。改了目录忘了重编译，测试就判红。

use std::path::PathBuf;

use crate::loader::{LoadError, LoadedSkill, SkillDoc};
use crate::manifest::SkillManifest;

/// 一条随码 Skill 的源文本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShippedSkill {
    /// 目录名（= `skill.id` 去掉 `jpa.` 前缀，§4.1）
    pub dir: &'static str,
    /// `manifest.yaml` 原文（唯一源，**C1**/**D-305**）
    pub manifest_yaml: &'static str,
    /// `SKILL.md` 原文
    pub doc_md: &'static str,
}

/// 十个随码 Skill（ID 升序，与 POC-16 冻结集同源）。
pub const SHIPPED_SKILLS: [ShippedSkill; 10] = [
    ShippedSkill {
        dir: "cpu-analysis",
        manifest_yaml: include_str!("../skills/cpu-analysis/manifest.yaml"),
        doc_md: include_str!("../skills/cpu-analysis/SKILL.md"),
    },
    ShippedSkill {
        dir: "gc-analysis",
        manifest_yaml: include_str!("../skills/gc-analysis/manifest.yaml"),
        doc_md: include_str!("../skills/gc-analysis/SKILL.md"),
    },
    ShippedSkill {
        dir: "jvm-inspection",
        manifest_yaml: include_str!("../skills/jvm-inspection/manifest.yaml"),
        doc_md: include_str!("../skills/jvm-inspection/SKILL.md"),
    },
    ShippedSkill {
        dir: "lock-diagnosis",
        manifest_yaml: include_str!("../skills/lock-diagnosis/manifest.yaml"),
        doc_md: include_str!("../skills/lock-diagnosis/SKILL.md"),
    },
    ShippedSkill {
        dir: "memory-analysis",
        manifest_yaml: include_str!("../skills/memory-analysis/manifest.yaml"),
        doc_md: include_str!("../skills/memory-analysis/SKILL.md"),
    },
    ShippedSkill {
        dir: "performance-regression",
        manifest_yaml: include_str!("../skills/performance-regression/manifest.yaml"),
        doc_md: include_str!("../skills/performance-regression/SKILL.md"),
    },
    ShippedSkill {
        dir: "performance-report",
        manifest_yaml: include_str!("../skills/performance-report/manifest.yaml"),
        doc_md: include_str!("../skills/performance-report/SKILL.md"),
    },
    ShippedSkill {
        dir: "root-cause-investigation",
        manifest_yaml: include_str!("../skills/root-cause-investigation/manifest.yaml"),
        doc_md: include_str!("../skills/root-cause-investigation/SKILL.md"),
    },
    ShippedSkill {
        dir: "thread-diagnosis",
        manifest_yaml: include_str!("../skills/thread-diagnosis/manifest.yaml"),
        doc_md: include_str!("../skills/thread-diagnosis/SKILL.md"),
    },
    ShippedSkill {
        dir: "trace-analysis",
        manifest_yaml: include_str!("../skills/trace-analysis/manifest.yaml"),
        doc_md: include_str!("../skills/trace-analysis/SKILL.md"),
    },
];

/// 条数钉住：加 Skill 必须显式改这里（与 19 能力表同一纪律）。
const _: () = assert!(SHIPPED_SKILLS.len() == 10);

/// 解析随码 manifest（语法错误按 [`LoadError::Syntax`] 上抛，不静默跳过）。
///
/// 跳过一条坏 manifest 等于让「装了十个」这句话变成「装了至少九个」——
/// 计数断言会因此失真，所以这里一律返回结果而不是过滤。
pub fn manifests() -> Result<Vec<SkillManifest>, LoadError> {
    SHIPPED_SKILLS
        .iter()
        .map(|skill| {
            let manifest =
                SkillManifest::from_yaml(skill.manifest_yaml).map_err(LoadError::Syntax)?;
            if manifest.expected_dir_name() != Some(skill.dir) {
                return Err(LoadError::DirNameMismatch {
                    dir: skill.dir.to_string(),
                    id: manifest.skill.id.clone(),
                });
            }
            Ok(manifest)
        })
        .collect()
}

/// 解析随码 `SKILL.md` 并做 §4.3 结构校验。
pub fn docs() -> Result<Vec<SkillDoc>, LoadError> {
    SHIPPED_SKILLS
        .iter()
        .map(|skill| SkillDoc::parse(skill.doc_md).map_err(LoadError::Doc))
        .collect()
}

/// 随码 Skill 的装载结果（与 [`crate::loader::load_tree`] 同型，可直接入库）。
///
/// `dir` 填的是目录名而不是绝对路径：内嵌内容没有真实路径，编造一个可定位的
/// 路径会让错误信息指向不存在的文件。
pub fn load() -> Result<Vec<LoadedSkill>, LoadError> {
    let mut loaded = Vec::with_capacity(SHIPPED_SKILLS.len());
    for (skill, manifest) in SHIPPED_SKILLS.iter().zip(manifests()?) {
        let doc = SkillDoc::parse(skill.doc_md).map_err(LoadError::Doc)?;
        loaded.push(LoadedSkill {
            manifest,
            doc,
            dir: PathBuf::from(skill.dir),
        });
    }
    Ok(loaded)
}

/// 按目录名取随码内容（导出用例与三入口对账用）。
#[must_use]
pub fn find(dir: &str) -> Option<&'static ShippedSkill> {
    SHIPPED_SKILLS.iter().find(|skill| skill.dir == dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::SKILL_DOC_SECTIONS;

    #[test]
    fn ten_shipped_skills_parse_and_keep_the_directory_naming_rule() {
        let manifests = manifests().unwrap();
        assert_eq!(manifests.len(), 10);
        for skill in &manifests {
            assert_eq!(
                skill.expected_dir_name(),
                Some(skill.skill.id.trim_start_matches("jpa."))
            );
        }
    }

    #[test]
    fn shipped_docs_carry_the_five_sections_in_order() {
        let docs = docs().unwrap();
        assert_eq!(docs.len(), 10);
        for doc in &docs {
            assert_eq!(doc.sections, SKILL_DOC_SECTIONS.to_vec());
            assert!(doc.name().is_some());
        }
    }

    #[test]
    fn load_produces_the_same_tree_shape_as_the_filesystem_loader() {
        let loaded = load().unwrap();
        assert_eq!(loaded.len(), 10);
        assert!(loaded.iter().all(|item| item.doc.sections.len() == 5));
    }

    #[test]
    fn find_hits_only_shipped_directory_names() {
        assert!(find("gc-analysis").is_some());
        assert!(find("../etc/gc-analysis").is_none());
    }
}
