//! Skill Package 导出（JPA-06-003 §5.1「Skill Exporter：导出 Agent Skill 包」、
//! §8.1「Agent Skill Package Adapter」、§8.2 图里的 `Skill Package` 分支）。
//!
//! # 包内文件（计划 §Stage 5 逐字要求）
//!
//! ```text
//! <skill-dir>/
//!   SKILL.md              §4.3 的说明书，原样透传
//!   manifest.json         由 SkillManifest 结构体序列化（D-305：不是手写第二份）
//!   schemas/inputs.schema.json
//!   schemas/outputs.schema.json
//!   sha256-manifest.txt   `<裸 hex sha256>  <相对路径>`，与 shasum -a 256 -c 互认
//! ```
//!
//! # 两种摘要形态，各有出处
//!
//! * 清单文件用**裸 hex**：要与 `shasum -a 256 -c` 以及 POC-16 冻结集
//!   `frozen-manifests.sha256` 直接互认（那份清单就是这个格式）。
//! * 入库的 `skill_version.manifest_hash` 用 **`sha256:<hex>`** 带前缀形态
//!   （JPA-07-005 §17.1 要求校验和可判定算法）。
//!
//! 两者都由 [`crate::manifest::sha256_hex`] 计算，只是拼装位置不同；混用会让
//! 「复核包完整性」和「比对入库摘要」互相验不上。
//!
//! # 外部平台字段适配不在这里
//!
//! §4.2 末句「实际导出到外部 Agent 平台时，必须经过格式适配，不应假设所有 Agent
//! 平台都支持相同字段」——本模块只产出**平台自己的** Skill Package（内部模型），
//! 外部格式（MCP tool schema 等）住在适配器侧（§8.2），不在核心模型里绑死单一格式
//! （§4.1 末句同一条纪律）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::loader::SKILL_DOC_FILE;
use crate::manifest::{sha256_hex, ManifestSyntaxError, SkillManifest};

/// 包内 manifest 文件名（导出形态）。
pub const PACKAGE_MANIFEST: &str = "manifest.json";
/// 包内 sha256 清单文件名。
pub const CHECKSUM_INDEX: &str = "sha256-manifest.txt";
/// 输入 schema 路径。
pub const INPUT_SCHEMA: &str = "schemas/inputs.schema.json";
/// 输出 schema 路径。
pub const OUTPUT_SCHEMA: &str = "schemas/outputs.schema.json";

/// 导出失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// 序列化失败。
    Syntax(ManifestSyntaxError),
    /// 读写失败。
    Io {
        /// 路径
        path: String,
        /// 错误文本
        detail: String,
    },
    /// 目标目录已存在同 `(id, version)` 但内容不同的包：不得静默覆盖。
    Conflict {
        /// 目录
        dir: String,
        /// 既有清单摘要
        existing: String,
        /// 本次摘要
        incoming: String,
    },
}

impl ExportError {
    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            ExportError::Syntax(error) => error.disclose(),
            ExportError::Io { path, detail } => format!("导出 {path} 失败：{detail}"),
            ExportError::Conflict {
                dir,
                existing,
                incoming,
            } => format!(
                "{dir} 已存在同版本 Skill 包且内容不同（清单 {existing} vs {incoming}）：需要先换版本再导出"
            ),
        }
    }
}

impl From<ManifestSyntaxError> for ExportError {
    fn from(error: ManifestSyntaxError) -> Self {
        ExportError::Syntax(error)
    }
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.disclose())
    }
}

impl std::error::Error for ExportError {}

/// 一个待写出的 Skill 包：路径 → 内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPackage {
    /// 相对路径 → 字节内容（`BTreeMap` 保证清单顺序稳定）。
    pub files: BTreeMap<String, Vec<u8>>,
}

impl SkillPackage {
    /// 包内文件数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// 是否空包。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// 读一个文件。
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    /// sha256 清单文本：`<64 位小写 hex>␣␣<相对路径>`，按路径升序，末行有换行。
    ///
    /// 清单自身不入清单（否则自指摘要无法计算，也无法用 `shasum -c` 校验）。
    #[must_use]
    pub fn checksum_index(&self) -> String {
        let mut out = String::new();
        for (path, content) in &self.files {
            out.push_str(&format!("{}  {path}\n", sha256_hex(content)));
        }
        out
    }

    /// 清单整体摘要（`sha256:<hex>`，用于目录级比对）。
    #[must_use]
    pub fn index_hash(&self) -> String {
        format!("sha256:{}", sha256_hex(self.checksum_index().as_bytes()))
    }

    /// 写出到目录（不存在则创建）。
    ///
    /// 若目标目录已有同 `(id, version)` 包且清单摘要不同，拒绝覆盖
    /// （§13.3「版本不可被静默覆盖」在导出面的同一判据）。
    pub fn write_to(&self, dir: &Path) -> Result<(), ExportError> {
        std::fs::create_dir_all(dir).map_err(|error| ExportError::Io {
            path: dir.display().to_string(),
            detail: error.to_string(),
        })?;
        let index_path = dir.join(CHECKSUM_INDEX);
        if let Ok(existing) = std::fs::read_to_string(&index_path) {
            let existing_hash = format!("sha256:{}", sha256_hex(existing.as_bytes()));
            let incoming = self.checksum_index();
            let incoming_hash = format!("sha256:{}", sha256_hex(incoming.as_bytes()));
            // 先按文件内容逐条比对：清单文本可能因行尾差异不等而内容其实相等。
            if !self.files_match_dir(dir) {
                return Err(ExportError::Conflict {
                    dir: dir.display().to_string(),
                    existing: existing_hash,
                    incoming: incoming_hash,
                });
            }
        }
        for (path, content) in &self.files {
            let target = dir.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| ExportError::Io {
                    path: parent.display().to_string(),
                    detail: error.to_string(),
                })?;
            }
            std::fs::write(&target, content).map_err(|error| ExportError::Io {
                path: target.display().to_string(),
                detail: error.to_string(),
            })?;
        }
        std::fs::write(&index_path, self.checksum_index()).map_err(|error| ExportError::Io {
            path: index_path.display().to_string(),
            detail: error.to_string(),
        })?;
        Ok(())
    }

    /// 目录里的既有文件是否与内存包逐字节相同。
    fn files_match_dir(&self, dir: &Path) -> bool {
        self.files
            .iter()
            .all(|(path, content)| match std::fs::read(dir.join(path)) {
                Ok(on_disk) => on_disk == *content,
                Err(_) => false,
            })
    }

    /// 复核一个已写出目录：逐文件比对摘要，返回不一致的路径列表。
    ///
    /// 这是发布门禁 `34-release-smoke` 的「Skill 包 sha256 复核」判据本体。
    pub fn verify_dir(dir: &Path) -> Result<Vec<String>, ExportError> {
        let index_path = dir.join(CHECKSUM_INDEX);
        let index = std::fs::read_to_string(&index_path).map_err(|error| ExportError::Io {
            path: index_path.display().to_string(),
            detail: error.to_string(),
        })?;
        let mut mismatches = Vec::new();
        for line in index.lines() {
            let mut parts = line.splitn(2, "  ");
            let (Some(hash), Some(path)) = (parts.next(), parts.next()) else {
                mismatches.push(format!("<清单行格式非法: {line}>"));
                continue;
            };
            match std::fs::read(dir.join(path)) {
                Ok(content) if sha256_hex(&content) == hash => {}
                Ok(content) => mismatches.push(format!(
                    "{path}: 期望 {hash}，实际 {}",
                    sha256_hex(&content)
                )),
                Err(_) => mismatches.push(format!("{path}: 文件缺失")),
            }
        }
        Ok(mismatches)
    }

    /// 包内绝对路径列表（供门禁脚本打印）。
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.files.keys().map(PathBuf::from).collect()
    }
}

/// manifest 的类型标签 → JSON Schema 类型。
///
/// 只映射规范里出现过的标量与容器形态；未识别的标签（如 `gc_analysis` 这类
/// 领域结果类型）**不猜成 `string`**，而是落到 `x-jpa-type` 注记，让 schema
/// 如实说「这是一个平台领域类型」，而不是伪造一个 JSON 类型。
#[must_use]
pub fn schema_type(label: &str) -> Option<&'static str> {
    match label.trim().to_ascii_lowercase().as_str() {
        "string" | "str" | "text" => Some("string"),
        "int" | "integer" | "long" => Some("integer"),
        "float" | "double" | "number" => Some("number"),
        "bool" | "boolean" => Some("boolean"),
        "object" | "map" => Some("object"),
        "array" | "list" => Some("array"),
        _ => None,
    }
}

/// 类型标签的 schema 片段。
#[must_use]
pub fn type_node(label: &str) -> Value {
    match schema_type(label) {
        Some(json_type) => json!({ "type": json_type }),
        None => json!({
            "x-jpa-type": label,
            "x-jpa-note": "平台领域类型，未映射到 JSON Schema 基本类型"
        }),
    }
}

/// 由 manifest 生成输入 schema（§4.2 `inputs` + §6.2 输入模型）。
#[must_use]
pub fn input_schema(manifest: &SkillManifest) -> Value {
    let properties: serde_json::Map<String, Value> = manifest
        .skill
        .inputs
        .iter()
        .map(|input| (input.name.clone(), type_node(&input.kind)))
        .collect();
    let required: Vec<&str> = manifest
        .skill
        .inputs
        .iter()
        .filter(|input| input.required)
        .map(|input| input.name.as_str())
        .collect();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": format!("{}.inputs", manifest.skill.id),
        "description": manifest.skill.description,
        "type": "object",
        "properties": Value::Object(properties),
        "required": required,
        "additionalProperties": false
    })
}

/// 由 manifest 生成输出 schema（§4.2 `outputs` + §6.3 输出模型）。
#[must_use]
pub fn output_schema(manifest: &SkillManifest) -> Value {
    let properties: serde_json::Map<String, Value> = manifest
        .skill
        .outputs
        .iter()
        .map(|output| {
            let mut node = type_node(&output.kind);
            // 每个输出都必须能挂证据引用与限制披露（§6.5、§18.4 末段）。
            if let Some(object) = node.as_object_mut() {
                object.insert(
                    "x-jpa-evidence-required".to_string(),
                    Value::Bool(manifest.skill.audit.enabled),
                );
            }
            (output.name.clone(), node)
        })
        .collect();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": format!("{}.outputs", manifest.skill.id),
        "type": "object",
        "properties": Value::Object(properties),
        "required": manifest
            .skill
            .outputs
            .iter()
            .map(|output| output.name.clone())
            .collect::<Vec<String>>(),
        "additionalProperties": false
    })
}

/// 构造 Skill 包。
///
/// `doc` 是 SKILL.md 全文（由调用方给出：`crates/agent-skill/skills/` 里的源文件，
/// Stage 6 会带上 §18.4 九禁令的 Skill 层重申）。导出侧不改写说明书内容——改了
/// 就等于导出物与源不一致，sha256 清单反而成了掩盖手段。
pub fn build_package(manifest: &SkillManifest, doc: &str) -> Result<SkillPackage, ExportError> {
    let manifest_json = manifest.to_json_pretty()?;
    let mut files = BTreeMap::new();
    files.insert(SKILL_DOC_FILE.to_string(), doc.as_bytes().to_vec());
    files.insert(PACKAGE_MANIFEST.to_string(), manifest_json.into_bytes());
    files.insert(
        INPUT_SCHEMA.to_string(),
        serde_json::to_vec_pretty(&input_schema(manifest))
            .map_err(|error| ExportError::Syntax(ManifestSyntaxError::Json(error.to_string())))?
            .into_iter()
            .chain(std::iter::once(b'\n'))
            .collect(),
    );
    files.insert(
        OUTPUT_SCHEMA.to_string(),
        serde_json::to_vec_pretty(&output_schema(manifest))
            .map_err(|error| ExportError::Syntax(ManifestSyntaxError::Json(error.to_string())))?
            .into_iter()
            .chain(std::iter::once(b'\n'))
            .collect(),
    );
    Ok(SkillPackage { files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::SkillManifest;

    const DOC: &str = "---\nname: gc-analysis\ndescription: Analyze GC events.\n---\n\n# GC Analysis\n\n## Purpose\n\nx\n\n## Preconditions\n\nx\n\n## Workflow\n\nx\n\n## Constraints\n\nx\n\n## Output\n\nx\n";

    fn manifest() -> SkillManifest {
        SkillManifest::from_yaml(
            r#"skill:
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
"#,
        )
        .unwrap()
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jpa-agent-skill-export-{}-{tag}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn package_has_the_four_required_artifacts() {
        let package = build_package(&manifest(), DOC).unwrap();
        assert_eq!(package.len(), 4);
        assert!(package.file(SKILL_DOC_FILE).is_some());
        assert!(package.file(PACKAGE_MANIFEST).is_some());
        assert!(package.file(INPUT_SCHEMA).is_some());
        assert!(package.file(OUTPUT_SCHEMA).is_some());
        // SKILL.md 原样透传，不改写。
        assert_eq!(
            String::from_utf8(package.file(SKILL_DOC_FILE).unwrap().to_vec()).unwrap(),
            DOC
        );
    }

    #[test]
    fn exported_manifest_json_is_the_same_model_serialized() {
        // C1/D-305：包里的 manifest.json 必须能反解回同一个 SkillManifest。
        let manifest = manifest();
        let package = build_package(&manifest, DOC).unwrap();
        let text = String::from_utf8(package.file(PACKAGE_MANIFEST).unwrap().to_vec()).unwrap();
        let parsed = SkillManifest::from_json(&text).unwrap();
        assert_eq!(parsed, manifest);
        assert_eq!(parsed.manifest_hash(), manifest.manifest_hash());
    }

    #[test]
    fn schemas_carry_declared_names_and_required_flags() {
        let value = input_schema(&manifest());
        assert_eq!(value["type"], "object", "输入 schema 的顶层是对象");
        assert_eq!(
            value["properties"]["dataset_id"]["type"], "string",
            "dataset_id 声明的是 string"
        );
        assert_eq!(value["required"][0], "dataset_id");
        assert_eq!(value["additionalProperties"], false);
        let outputs = output_schema(&manifest());
        assert_eq!(
            outputs["properties"]["gc_analysis"]["x-jpa-type"],
            "gc_analysis"
        );
        assert_eq!(
            outputs["properties"]["gc_analysis"]["x-jpa-evidence-required"],
            true
        );
    }

    #[test]
    fn unknown_type_labels_are_annotated_instead_of_guessed() {
        // 不把领域类型猜成 string：猜错会让外部平台按字符串校验通过、内容却是对象。
        assert_eq!(schema_type("string"), Some("string"));
        assert_eq!(schema_type("BOOLEAN"), Some("boolean"));
        assert_eq!(schema_type("gc_analysis"), None);
        assert_eq!(type_node("heap_dump")["x-jpa-type"], "heap_dump");
        assert!(type_node("heap_dump").get("type").is_none());
    }

    #[test]
    fn checksum_index_is_shasum_compatible() {
        let package = build_package(&manifest(), DOC).unwrap();
        let index = package.checksum_index();
        let lines: Vec<&str> = index.lines().collect();
        assert_eq!(lines.len(), 4);
        for line in &lines {
            let (hash, path) = line.split_once("  ").expect("清单行必须是「摘要␣␣路径」");
            assert_eq!(hash.len(), 64, "裸 hex 64 位，不带 sha256: 前缀");
            assert!(hash
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert_eq!(
                hash,
                sha256_hex(package.file(path).unwrap()),
                "{path} 的摘要必须与包内字节一致"
            );
        }
        // 清单顺序按路径升序（BTreeMap 保证），否则同一内容两次导出摘要顺序会漂。
        let paths: Vec<&str> = lines
            .iter()
            .map(|line| line.split_once("  ").unwrap().1)
            .collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        assert_eq!(paths, sorted);
        // 清单自身不在清单里。
        assert!(!index.contains(CHECKSUM_INDEX));
    }

    #[test]
    fn writing_then_verifying_round_trips() {
        let root = TempDir::new("write");
        let package = build_package(&manifest(), DOC).unwrap();
        package.write_to(&root.0).unwrap();
        assert_eq!(
            SkillPackage::verify_dir(&root.0).unwrap(),
            Vec::<String>::new()
        );
        // 幂等重写：内容相同不报冲突。
        package.write_to(&root.0).unwrap();
    }

    #[test]
    fn tampered_file_is_caught_by_the_index() {
        let root = TempDir::new("tamper");
        let package = build_package(&manifest(), DOC).unwrap();
        package.write_to(&root.0).unwrap();
        std::fs::write(root.0.join(PACKAGE_MANIFEST), b"{\"skill\":{}}\n").unwrap();
        let mismatches = SkillPackage::verify_dir(&root.0).unwrap();
        assert_eq!(mismatches.len(), 1);
        assert!(mismatches[0].contains(PACKAGE_MANIFEST), "{mismatches:?}");
    }

    #[test]
    fn missing_file_is_reported_not_skipped() {
        let root = TempDir::new("missing");
        let package = build_package(&manifest(), DOC).unwrap();
        package.write_to(&root.0).unwrap();
        std::fs::remove_file(root.0.join(INPUT_SCHEMA)).unwrap();
        let mismatches = SkillPackage::verify_dir(&root.0).unwrap();
        assert_eq!(mismatches.len(), 1);
        assert!(mismatches[0].contains("文件缺失"), "{mismatches:?}");
    }

    #[test]
    fn rewriting_a_different_package_is_refused() {
        // §13.3 的导出面：同 (id, version) 内容变了必须换版本，不能顶掉已发布的包。
        let root = TempDir::new("conflict");
        build_package(&manifest(), DOC)
            .unwrap()
            .write_to(&root.0)
            .unwrap();
        let mut moved = manifest();
        moved.skill.description = "Changed after release.".to_string();
        let error = build_package(&moved, DOC)
            .unwrap()
            .write_to(&root.0)
            .expect_err("同版本改内容要拒");
        assert!(matches!(error, ExportError::Conflict { .. }), "{error}");
        assert!(error.disclose().contains("先换版本"));
        // 原包不被改动。
        assert_eq!(
            SkillPackage::verify_dir(&root.0).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn malformed_index_line_is_reported() {
        let root = TempDir::new("bad-index");
        std::fs::write(root.0.join(CHECKSUM_INDEX), "not-a-valid-line\n").unwrap();
        let mismatches = SkillPackage::verify_dir(&root.0).unwrap();
        assert_eq!(mismatches.len(), 1);
        assert!(mismatches[0].contains("清单行格式非法"), "{mismatches:?}");
    }
}
