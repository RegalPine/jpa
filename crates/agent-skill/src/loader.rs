//! Skill 目录装载（JPA-06-003 §4.1 目录布局、§4.3 SKILL.md 结构）。
//!
//! # 布局
//!
//! ```text
//! skills/
//!   gc-analysis/
//!     SKILL.md
//!     manifest.yaml
//!     examples/
//!     references/
//! ```
//!
//! `manifest.yaml` 是唯一源（C1/**D-305**）；目录里若同时存在 `manifest.json`，
//! 装载时按「同一结构体双解析 ⇒ 值相等」对账，不等就拒（导出物被手改过、或者
//! 有人绕过结构体直接编辑了 JSON，都在这一步暴露，而不是等到导出/入库）。
//!
//! # 不静默跳过
//!
//! [`load_tree`] 遍历 `skills/` 下每个子目录，任一目录装载失败即整体返回错误，
//! 并带上是哪一个目录：把「十个 Skill 装了九个」当成成功，等于让缺失的 Skill
//! 在注册表里安静地不存在，用户侧的表现是「Skill 列表少一行」而不是报错。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::manifest::{ManifestSyntaxError, SkillManifest};

/// manifest 文件名（唯一源）。
pub const MANIFEST_FILE: &str = "manifest.yaml";
/// manifest 的导出形态文件名（装载时只做对账，不作为源）。
pub const MANIFEST_JSON_FILE: &str = "manifest.json";
/// Skill 说明书文件名（§4.3）。
pub const SKILL_DOC_FILE: &str = "SKILL.md";
/// SKILL.md 的五个段落标题，顺序即规范给出顺序（§4.3）。
pub const SKILL_DOC_SECTIONS: [&str; 5] = [
    "Purpose",
    "Preconditions",
    "Workflow",
    "Constraints",
    "Output",
];
/// 渐进式上下文加载的两个可选子目录（§4.1）。
pub const OPTIONAL_DIRS: [&str; 2] = ["examples", "references"];

/// 装载失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// 目录或文件读不出来。
    Io {
        /// 出错路径
        path: String,
        /// 系统错误文本
        detail: String,
    },
    /// manifest 语法错误。
    Syntax(ManifestSyntaxError),
    /// 缺 manifest。
    MissingManifest {
        /// 期望路径
        path: String,
    },
    /// 缺 SKILL.md。
    MissingDoc {
        /// 期望路径
        path: String,
    },
    /// 目录名与 `skill.id` 尾巴不一致（§4.1）。
    DirNameMismatch {
        /// 目录名
        dir: String,
        /// manifest 声明的 ID
        id: String,
    },
    /// 同目录下的 `manifest.json` 与 YAML 不同源。
    JsonDrift {
        /// 目录
        path: String,
    },
    /// SKILL.md 结构不合 §4.3。
    Doc(DocViolation),
}

impl LoadError {
    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            LoadError::Io { path, detail } => format!("读取 {path} 失败：{detail}"),
            LoadError::Syntax(error) => error.disclose(),
            LoadError::MissingManifest { path } => {
                format!("{path} 缺 {MANIFEST_FILE}：Skill 必须提供机器可读元数据（§4.2）")
            }
            LoadError::MissingDoc { path } => {
                format!("{path} 缺 {SKILL_DOC_FILE}：Agent 侧没有可读的工作流说明（§4.3）")
            }
            LoadError::DirNameMismatch { dir, id } => format!(
                "目录名 {dir} 与 skill.id {id} 不一致：装载顺序会随文件系统大小写敏感性漂移"
            ),
            LoadError::JsonDrift { path } => format!(
                "{path} 的 {MANIFEST_JSON_FILE} 与 {MANIFEST_FILE} 解析结果不一致：JSON 是导出产物，不得手改"
            ),
            LoadError::Doc(violation) => violation.disclose(),
        }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.disclose())
    }
}

impl std::error::Error for LoadError {}

/// SKILL.md 结构违规。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocViolation {
    /// 没有 front-matter 块。
    NoFrontMatter,
    /// front-matter 不是合法 YAML 映射。
    BadFrontMatter(String),
    /// front-matter 缺 `name` 或 `description`。
    MissingField {
        /// 字段名
        field: &'static str,
    },
    /// 段落缺失或顺序不符 §4.3。
    Sections {
        /// 实际抓到的二级标题
        found: Vec<String>,
    },
    /// 正文为空（只有标题没有内容）。
    EmptyBody,
}

impl DocViolation {
    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            DocViolation::NoFrontMatter => {
                "SKILL.md 缺少 `---` front-matter 块（§4.3）".to_string()
            }
            DocViolation::BadFrontMatter(detail) => {
                format!("SKILL.md front-matter 不是合法 YAML 映射：{detail}")
            }
            DocViolation::MissingField { field } => {
                format!("SKILL.md front-matter 缺 {field}（§4.3 建议结构）")
            }
            DocViolation::Sections { found } => format!(
                "SKILL.md 的二级标题必须依次是 {}，实际是 {found:?}",
                SKILL_DOC_SECTIONS.join(" / ")
            ),
            DocViolation::EmptyBody => "SKILL.md 只有标题、没有内容".to_string(),
        }
    }
}

/// SKILL.md 的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDoc {
    /// front-matter 键值（保留未知键，兼容常见 Agent Skill 生态，§4.1 末句）。
    pub front_matter: BTreeMap<String, String>,
    /// 五个二级标题（按文档顺序）。
    pub sections: Vec<String>,
    /// 正文全文。
    pub body: String,
}

impl SkillDoc {
    /// 解析并校验 SKILL.md（§4.3）。
    pub fn parse(text: &str) -> Result<Self, DocViolation> {
        let rest = text
            .strip_prefix("---\n")
            .ok_or(DocViolation::NoFrontMatter)?;
        let end = rest.find("\n---").ok_or(DocViolation::NoFrontMatter)?;
        let (head, body) = rest.split_at(end);
        let front_matter: BTreeMap<String, String> = serde_yaml_ng::from_str(head)
            .map_err(|error| DocViolation::BadFrontMatter(error.to_string()))?;
        for field in ["name", "description"] {
            if !front_matter
                .get(field)
                .is_some_and(|value| !value.trim().is_empty())
            {
                return Err(DocViolation::MissingField { field });
            }
        }
        let body = body.trim_start_matches(['\n', '-']).to_string();
        if body.trim().is_empty() {
            return Err(DocViolation::EmptyBody);
        }
        let sections: Vec<String> = body
            .lines()
            .filter_map(|line| line.strip_prefix("## "))
            .map(|title| title.trim().to_string())
            .collect();
        if sections.iter().any(|title| title.trim().is_empty()) {
            return Err(DocViolation::Sections {
                found: sections.clone(),
            });
        }
        let expected = SKILL_DOC_SECTIONS.to_vec();
        if sections != expected {
            return Err(DocViolation::Sections { found: sections });
        }
        Ok(Self {
            front_matter,
            sections,
            body,
        })
    }

    /// front-matter 的 `name`。
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.front_matter.get("name").map(String::as_str)
    }
}

/// 一个已装载的 Skill。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSkill {
    /// manifest 本体。
    pub manifest: SkillManifest,
    /// SKILL.md 解析结果。
    pub doc: SkillDoc,
    /// 来源目录。
    pub dir: PathBuf,
}

/// 装载单个 Skill 目录。
///
/// 目录里必须有 `manifest.yaml` 与 `SKILL.md`；`examples/`、`references/` 可选
/// （§4.1 的渐进式上下文加载），缺失不判错但也不假装存在。
pub fn load_dir(dir: &Path) -> Result<LoadedSkill, LoadError> {
    let manifest_path = dir.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&manifest_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            LoadError::MissingManifest {
                path: manifest_path.display().to_string(),
            }
        } else {
            LoadError::Io {
                path: manifest_path.display().to_string(),
                detail: error.to_string(),
            }
        }
    })?;
    let manifest = SkillManifest::from_yaml(&text).map_err(LoadError::Syntax)?;

    // 目录名 == ID 尾巴（§4.1）。
    let dir_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    if manifest.expected_dir_name() != Some(dir_name.as_str()) {
        return Err(LoadError::DirNameMismatch {
            dir: dir_name,
            id: manifest.skill.id.clone(),
        });
    }

    // 同目录若有 JSON，按双格式同源对账（D-305）。
    let json_path = dir.join(MANIFEST_JSON_FILE);
    if json_path.exists() {
        let json = std::fs::read_to_string(&json_path).map_err(|error| LoadError::Io {
            path: json_path.display().to_string(),
            detail: error.to_string(),
        })?;
        let from_json = SkillManifest::from_json(&json).map_err(LoadError::Syntax)?;
        if from_json != manifest {
            return Err(LoadError::JsonDrift {
                path: dir.display().to_string(),
            });
        }
    }

    let doc_path = dir.join(SKILL_DOC_FILE);
    let doc_text = std::fs::read_to_string(&doc_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            LoadError::MissingDoc {
                path: doc_path.display().to_string(),
            }
        } else {
            LoadError::Io {
                path: doc_path.display().to_string(),
                detail: error.to_string(),
            }
        }
    })?;
    let doc = SkillDoc::parse(&doc_text).map_err(LoadError::Doc)?;

    // SKILL.md 的 name 必须指回同一个 Skill（否则 Agent 读到的说明与平台加载的
    // manifest 是两个对象）。
    if doc.name().unwrap_or_default() != dir_name {
        return Err(LoadError::Doc(DocViolation::Sections {
            found: vec![format!(
                "front-matter name={} 与目录名 {dir_name} 不一致",
                doc.name().unwrap_or("<缺>")
            )],
        }));
    }

    Ok(LoadedSkill {
        manifest,
        doc,
        dir: dir.to_path_buf(),
    })
}

/// 装载 `skills/` 整棵树（子目录名升序，结果与文件系统枚举顺序无关）。
///
/// 这里不需要「同一 Skill 出现两次」的去重判据：[`load_dir`] 要求目录名等于
/// `skill.id` 尾巴，而一个目录树里不可能有两个同名目录，所以同 ID 的第二份
/// manifest 必然落在别的目录名下、先被判 [`LoadError::DirNameMismatch`]。
/// 判据链条因此是单道的：目录名 ⇒ ID ⇒ manifest，不存在「先重复再改名」的旁路
/// （测试 `tree_load_is_sorted_and_refuses_a_second_dir_with_the_same_id` 钉住）。
pub fn load_tree(root: &Path) -> Result<Vec<LoadedSkill>, LoadError> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(root).map_err(|error| LoadError::Io {
        path: root.display().to_string(),
        detail: error.to_string(),
    })? {
        let entry = entry.map_err(|error| LoadError::Io {
            path: root.display().to_string(),
            detail: error.to_string(),
        })?;
        if entry.path().is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    let mut loaded = Vec::with_capacity(dirs.len());
    for dir in dirs {
        loaded.push(load_dir(&dir)?);
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"skill:
  id: jpa.gc-analysis
  name: GC Analysis
  version: 1.0.0
  description: Analyze GC events.
  category: diagnosis
  compatibility:
    product:
      min_version: 2.0.0
  capabilities:
    - analysis.gc
  permissions:
    - dataset.read
  risk_level: L1
  inputs:
    - name: dataset_id
      type: string
      required: true
  outputs:
    - name: gc_analysis
      type: gc_analysis
  execution:
    mode: request_response
    timeout_seconds: 120
  resources:
    max_memory_mb: 1024
    max_cpu_percent: 50
  audit:
    enabled: true
"#;

    const DOC: &str = "---\nname: gc-analysis\ndescription: Analyze GC events.\n---\n\n# GC Analysis\n\n## Purpose\n\n统计 GC 频率与暂停。\n\n## Preconditions\n\n存在 GC 数据集。\n\n## Workflow\n\n1. 规范化事件\n\n## Constraints\n\n相关性不等于因果。\n\n## Output\n\n返回 gc_analysis。\n";

    /// 每个用例一个独立临时目录（避免并行跑测试时互相踩）。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jpa-agent-skill-loader-{}-{tag}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn skill_dir(&self, name: &str) -> PathBuf {
            let dir = self.0.join(name);
            std::fs::create_dir_all(dir.join("examples")).unwrap();
            dir
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loads_a_complete_skill_directory() {
        let root = TempDir::new("ok");
        let dir = root.skill_dir("gc-analysis");
        std::fs::write(dir.join(MANIFEST_FILE), MANIFEST).unwrap();
        std::fs::write(dir.join(SKILL_DOC_FILE), DOC).unwrap();
        let loaded = load_dir(&dir).unwrap();
        assert_eq!(loaded.manifest.id(), "jpa.gc-analysis");
        assert_eq!(loaded.doc.sections.len(), 5);
        assert_eq!(loaded.doc.name(), Some("gc-analysis"));
        // 可选目录缺失不判错。
        assert!(!dir.join("references").exists());
        assert_eq!(OPTIONAL_DIRS.len(), 2);
    }

    #[test]
    fn missing_files_are_named_not_skipped() {
        let root = TempDir::new("missing");
        let dir = root.skill_dir("gc-analysis");
        assert_eq!(
            load_dir(&dir).unwrap_err(),
            LoadError::MissingManifest {
                path: dir.join(MANIFEST_FILE).display().to_string()
            }
        );
        std::fs::write(dir.join(MANIFEST_FILE), MANIFEST).unwrap();
        assert_eq!(
            load_dir(&dir).unwrap_err(),
            LoadError::MissingDoc {
                path: dir.join(SKILL_DOC_FILE).display().to_string()
            }
        );
    }

    #[test]
    fn dir_name_must_match_the_skill_id_tail() {
        let root = TempDir::new("mismatch");
        let dir = root.skill_dir("wrong-name");
        std::fs::write(dir.join(MANIFEST_FILE), MANIFEST).unwrap();
        std::fs::write(dir.join(SKILL_DOC_FILE), DOC).unwrap();
        let error = load_dir(&dir).unwrap_err();
        assert_eq!(
            error,
            LoadError::DirNameMismatch {
                dir: "wrong-name".to_string(),
                id: "jpa.gc-analysis".to_string()
            }
        );
        assert!(error.disclose().contains("装载顺序"));
    }

    #[test]
    fn sibling_json_is_reconciled_against_the_yaml() {
        let root = TempDir::new("drift");
        let dir = root.skill_dir("gc-analysis");
        std::fs::write(dir.join(MANIFEST_FILE), MANIFEST).unwrap();
        std::fs::write(dir.join(SKILL_DOC_FILE), DOC).unwrap();
        // 一致的 JSON：装载通过。
        let manifest = SkillManifest::from_yaml(MANIFEST).unwrap();
        std::fs::write(dir.join(MANIFEST_JSON_FILE), manifest.canonical_json()).unwrap();
        assert!(load_dir(&dir).is_ok());
        // 有人绕过结构体手改了 JSON 的风险值。
        std::fs::write(
            dir.join(MANIFEST_JSON_FILE),
            manifest.canonical_json().replace("\"L1\"", "\"L4\""),
        )
        .unwrap();
        assert_eq!(
            load_dir(&dir).unwrap_err(),
            LoadError::JsonDrift {
                path: dir.display().to_string()
            }
        );
    }

    #[test]
    fn doc_structure_follows_section_4_3() {
        // 缺 front-matter
        assert_eq!(
            SkillDoc::parse("# T\n\n## Purpose\n"),
            Err(DocViolation::NoFrontMatter)
        );
        // 缺 description
        let no_desc = "---\nname: gc-analysis\n---\n\n## Purpose\n\nx\n## Preconditions\n\nx\n## Workflow\n\nx\n## Constraints\n\nx\n## Output\n\nx\n";
        assert_eq!(
            SkillDoc::parse(no_desc),
            Err(DocViolation::MissingField {
                field: "description"
            })
        );
        // 段落顺序被打乱
        let shuffled = "---\nname: gc-analysis\ndescription: d\n---\n\n## Purpose\n\nx\n## Preconditions\n\nx\n## Constraints\n\nx\n## Workflow\n\nx\n## Output\n\nx\n";
        assert!(matches!(
            SkillDoc::parse(shuffled),
            Err(DocViolation::Sections { .. })
        ));
        // 少一段
        let short = "---\nname: gc-analysis\ndescription: d\n---\n\n## Purpose\n\nx\n## Preconditions\n\nx\n## Workflow\n\nx\n## Constraints\n\nx\n";
        assert!(matches!(
            SkillDoc::parse(short),
            Err(DocViolation::Sections { .. })
        ));
    }

    #[test]
    fn tree_load_is_sorted_and_refuses_a_second_dir_with_the_same_id() {
        let root = TempDir::new("tree");
        let a = root.skill_dir("b-second");
        std::fs::write(
            a.join(MANIFEST_FILE),
            MANIFEST.replace("jpa.gc-analysis", "jpa.b-second"),
        )
        .unwrap();
        std::fs::write(
            a.join(SKILL_DOC_FILE),
            DOC.replace("name: gc-analysis", "name: b-second"),
        )
        .unwrap();
        let b = root.skill_dir("a-first");
        std::fs::write(
            b.join(MANIFEST_FILE),
            MANIFEST.replace("jpa.gc-analysis", "jpa.a-first"),
        )
        .unwrap();
        std::fs::write(
            b.join(SKILL_DOC_FILE),
            DOC.replace("name: gc-analysis", "name: a-first"),
        )
        .unwrap();
        let loaded = load_tree(&root.0).unwrap();
        assert_eq!(
            loaded
                .iter()
                .map(|skill| skill.manifest.id())
                .collect::<Vec<_>>(),
            vec!["jpa.a-first", "jpa.b-second"],
            "结果顺序必须来自目录名排序而不是 read_dir 顺序"
        );

        // 第二个目录再装同一份 manifest ⇒ 目录名与 ID 尾巴不符，装载树在
        // 「重复 Skill」成型之前就把改名旁路堵掉。
        let dup = root.skill_dir("a-dup");
        std::fs::write(
            dup.join(MANIFEST_FILE),
            MANIFEST.replace("jpa.gc-analysis", "jpa.a-first"),
        )
        .unwrap();
        std::fs::write(
            dup.join(SKILL_DOC_FILE),
            DOC.replace("name: gc-analysis", "name: a-first"),
        )
        .unwrap();
        let error = load_tree(&root.0).expect_err("同 ID 换个目录名也要拒");
        assert!(
            matches!(error, LoadError::DirNameMismatch { .. }),
            "{}",
            error.disclose()
        );
    }

    #[test]
    fn shipped_skill_tree_loads() {
        // 本 crate 自带的 skills/ 十个目录必须全部可装载（骨架期就钉住，
        // 免得 Stage 6 才发现某个目录少 SKILL.md）。
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
        let loaded = load_tree(&root).expect("crate 自带 skills/ 必须能整树装载");
        assert_eq!(loaded.len(), 10, "计划 §Stage 5：十个 Skill 目录");
        for skill in &loaded {
            assert!(skill.manifest.skill.audit.enabled);
        }
    }
}
