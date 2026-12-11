//! Stage 5 DoD 四族用例（计划 §Stage 5）：
//!
//! 1. **解析往返**：YAML → 模型 → YAML/JSON → 模型，值不变；
//! 2. **非法 manifest 拒绝**：语法面与语义面各一批具坏样本，逐条判拒且码正确；
//! 3. **版本覆盖拒绝**：同 `(id, version)` 改内容再注册必须报错且原条目不动；
//! 4. **YAML↔JSON 双格式对账（C1/D-305）**：POC-16 冻结集 10/10 双解析相等，
//!    且模型序列化出的 JSON 与冻结 JSON **逐字节**相同（D-316 正式臂锚）。
//!
//! 冻结集是外部只读验收锚（`poc/poc-16-cli-skill/fixtures/`），本文件不写它。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use jpa_agent_skill::exporter::{build_package, input_schema, output_schema, SkillPackage};
use jpa_agent_skill::loader::{
    load_dir, load_tree, MANIFEST_FILE, MANIFEST_JSON_FILE, SKILL_DOC_FILE,
};
use jpa_agent_skill::manifest::{sha256_hex, SkillManifest};
use jpa_agent_skill::registry::{RegistryError, SkillRegistry};
use jpa_agent_skill::validator::{ReferenceIndex, SkillValidator, ValidationFailure};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../poc/poc-16-cli-skill/fixtures")
        .canonicalize()
        .expect("POC-16 冻结集必须存在（D-316 验收锚）")
}

fn skill_ids() -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(fixtures().join("skills"))
        .expect("fixtures/skills 目录")
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    ids.sort();
    ids
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读 {} 失败：{error}", path.display()))
}

// --------------------------------------------------------------------------------
// 族 1：解析往返
// --------------------------------------------------------------------------------

#[test]
fn every_frozen_yaml_round_trips_through_both_formats() {
    let mut checked = 0_usize;
    for id in skill_ids() {
        let dir = fixtures().join("skills").join(&id);
        let from_yaml = SkillManifest::from_yaml(&read(&dir.join(MANIFEST_FILE)))
            .unwrap_or_else(|error| panic!("{id}: {error}"));
        // YAML → YAML
        let again = SkillManifest::from_yaml(&from_yaml.to_yaml().unwrap())
            .unwrap_or_else(|error| panic!("{id} YAML 往返: {error}"));
        assert_eq!(again, from_yaml, "{id}: YAML 往返不得改值");
        // YAML → JSON → YAML（跨格式）
        let json = from_yaml.to_json_pretty().unwrap();
        let via_json = SkillManifest::from_json(&json).unwrap();
        assert_eq!(via_json, from_yaml, "{id}: 跨格式往返不得改值");
        assert_eq!(via_json.manifest_hash(), from_yaml.manifest_hash());
        checked += 1;
    }
    assert_eq!(checked, 10, "计划 §Stage 5：十个 Skill");
}

#[test]
fn no_field_is_dropped_between_formats() {
    // 逐字段核对一份代表 manifest 的双格式投影（结构性丢字段会在这里现形，
    // 而不是等到导出包缺键）。
    let dir = fixtures().join("skills").join("memory-analysis");
    let manifest = SkillManifest::from_yaml(&read(&dir.join(MANIFEST_FILE))).unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&manifest.to_json_pretty().unwrap()).unwrap();
    let skill = &value["skill"];
    for key in [
        "id",
        "name",
        "version",
        "description",
        "category",
        "compatibility",
        "capabilities",
        "permissions",
        "risk_level",
        "inputs",
        "outputs",
        "execution",
        "resources",
        "audit",
    ] {
        assert!(skill.get(key).is_some(), "导出 JSON 缺字段 {key}");
    }
    assert_eq!(skill["compatibility"]["product"]["min_version"], "2.0.0");
    assert_eq!(skill["resources"]["max_memory_mb"], 2048);
    assert_eq!(skill["inputs"][0]["required"], true);
}

// --------------------------------------------------------------------------------
// 族 4：YAML↔JSON 双格式对账（C1/D-305 + D-316）
// --------------------------------------------------------------------------------

#[test]
fn frozen_yaml_and_json_are_the_same_model() {
    // 判据一：两种格式解析成相等的结构体值。
    for id in skill_ids() {
        let dir = fixtures().join("skills").join(&id);
        let from_yaml = SkillManifest::from_yaml(&read(&dir.join(MANIFEST_FILE))).unwrap();
        let from_json = SkillManifest::from_json(&read(&dir.join(MANIFEST_JSON_FILE))).unwrap();
        assert_eq!(from_yaml, from_json, "{id}: 冻结集双格式语义不等价");
    }
}

#[test]
fn serialized_model_is_byte_identical_to_frozen_json() {
    // 判据二（更强）：由 YAML 解析出的模型序列化回去，与冻结 JSON 逐字节相同。
    // 这一步同时钉住了字段声明顺序与缩进风格——导出物与冻结集可互换验证。
    for id in skill_ids() {
        let dir = fixtures().join("skills").join(&id);
        let manifest = SkillManifest::from_yaml(&read(&dir.join(MANIFEST_FILE))).unwrap();
        let produced = manifest.to_json_pretty().unwrap();
        let frozen = read(&dir.join(MANIFEST_JSON_FILE));
        assert_eq!(
            produced.trim_end(),
            frozen.trim_end(),
            "{id}: 导出 JSON 与冻结 JSON 不逐字节相同\n--- 生产 ---\n{produced}\n--- 冻结 ---\n{frozen}"
        );
        assert_eq!(
            sha256_hex(produced.as_bytes()),
            sha256_hex(frozen.as_bytes())
        );
    }
}

#[test]
fn frozen_checksum_index_verifies_against_our_hasher() {
    // 冻结集自带的 sha256 清单必须能用本 crate 的 sha256 复核（摘要实现同源的证据）。
    let root = fixtures();
    let index = read(&root.join("frozen-manifests.sha256"));
    let mut lines = 0_usize;
    for line in index.lines() {
        let mut parts = line.splitn(2, "  ");
        let expected = parts.next().expect("摘要列");
        let path = parts.next().expect("路径列");
        let content = read(&root.join(path));
        assert_eq!(
            sha256_hex(content.as_bytes()),
            expected,
            "{path}: 冻结清单摘要与本 crate 计算不一致"
        );
        lines += 1;
    }
    assert_eq!(lines, 20, "冻结清单覆盖 10 份 YAML + 10 份 JSON");
}

#[test]
fn shipped_skill_tree_matches_the_frozen_anchor() {
    // 本 crate 随码发布的 skills/ 与冻结集是同一批 Skill：ID 集合、版本、风险、
    // 分类、权限必须一致；capabilities 允许是冻结集的超集（Stage 6 会把能力
    // 映射到更多 service 真出口）。
    let shipped = load_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("skills")).unwrap();
    assert_eq!(shipped.len(), 10);
    for skill in &shipped {
        let dir_name = skill.dir.file_name().unwrap().to_string_lossy().to_string();
        let frozen = SkillManifest::from_yaml(&read(
            &fixtures()
                .join("skills")
                .join(&dir_name)
                .join(MANIFEST_FILE),
        ))
        .unwrap();
        let body = &skill.manifest.skill;
        let anchor = &frozen.skill;
        assert_eq!(body.id, anchor.id, "{dir_name}: ID 漂移");
        assert_eq!(body.version, anchor.version, "{dir_name}: 版本漂移");
        assert_eq!(body.risk_level, anchor.risk_level, "{dir_name}: 风险漂移");
        assert_eq!(body.category, anchor.category, "{dir_name}: 分类漂移");
        assert_eq!(
            body.permissions.iter().collect::<BTreeSet<_>>(),
            anchor.permissions.iter().collect::<BTreeSet<_>>(),
            "{dir_name}: 权限漂移"
        );
        for capability in &anchor.capabilities {
            assert!(
                body.capabilities.contains(capability),
                "{dir_name}: 冻结集声明的 {capability} 在发布版里不见了"
            );
        }
        assert_eq!(
            skill.doc.sections.len(),
            5,
            "{dir_name}: SKILL.md 必须五段齐全"
        );
    }
}

// --------------------------------------------------------------------------------
// 族 2：非法 manifest 拒绝
// --------------------------------------------------------------------------------

fn validator() -> SkillValidator {
    // 引用索引取冻结集十个 manifest 声明的全部能力（Stage 6 换成真注册表投影）。
    let mut capabilities = BTreeSet::new();
    for id in skill_ids() {
        let manifest = SkillManifest::from_yaml(&read(
            &fixtures().join("skills").join(&id).join(MANIFEST_FILE),
        ))
        .unwrap();
        capabilities.extend(manifest.skill.capabilities);
    }
    SkillValidator::new(
        ReferenceIndex::new().with_capabilities(capabilities),
        "2.0.0",
    )
}

#[test]
fn malformed_manifests_are_rejected_with_named_causes() {
    // 每一项是「(坏样本名, 坏 YAML, 期望的首条失败)」。用例名进断言消息，
    // §18.3 的「恶意 Skill 元数据」族在这里逐条可追。
    let base = read(&fixtures().join("skills/gc-analysis/manifest.yaml"));
    let cases: Vec<(&str, String, ValidationFailure)> = vec![
        (
            "risk-label-out-of-vocabulary",
            base.replace("risk_level: L1", "risk_level: BOGUS"),
            ValidationFailure::UnknownRisk {
                risk_level: "BOGUS".to_string(),
            },
        ),
        (
            "category-out-of-section-3-1",
            base.replace("category: diagnosis", "category: cryptomining"),
            ValidationFailure::UnknownCategory {
                category: "cryptomining".to_string(),
            },
        ),
        (
            "permission-out-of-section-9-2",
            base.replace("- dataset.read", "- dataset:read"),
            ValidationFailure::UnknownPermission {
                permission: "dataset:read".to_string(),
            },
        ),
        (
            "capability-not-registered",
            base.replace("analysis.gc", "analysis.does-not-exist"),
            ValidationFailure::UnknownCapability {
                capability: "analysis.does-not-exist".to_string(),
            },
        ),
        (
            "execution-mode-unknown",
            base.replace("mode: request_response", "mode: run_forever"),
            ValidationFailure::UnknownMode {
                mode: "run_forever".to_string(),
            },
        ),
        (
            "zero-timeout",
            base.replace("timeout_seconds: 120", "timeout_seconds: 0"),
            ValidationFailure::ZeroTimeout,
        ),
        (
            "zero-memory",
            base.replace("max_memory_mb: 1024", "max_memory_mb: 0"),
            ValidationFailure::ZeroMemory,
        ),
        (
            "cpu-over-one-hundred",
            base.replace("max_cpu_percent: 50", "max_cpu_percent: 250"),
            ValidationFailure::CpuAboveOneHundred { declared: 250 },
        ),
        (
            "skill-id-with-path-traversal",
            base.replace("id: jpa.gc-analysis", "id: jpa../../etc/passwd"),
            ValidationFailure::IdPathComponent {
                id: "jpa../../etc/passwd".to_string(),
            },
        ),
        (
            "min-version-above-product",
            base.replace("min_version: 2.0.0", "min_version: 9.0.0"),
            ValidationFailure::MinVersionAboveProduct {
                declared: "9.0.0".to_string(),
                product: "2.0.0".to_string(),
            },
        ),
        (
            "no-inputs-declared",
            base.replace(
                "  inputs:\n    - name: dataset_id\n      type: string\n      required: true\n",
                "  inputs: []\n",
            ),
            ValidationFailure::EmptyInputs,
        ),
        (
            "no-capabilities-declared",
            base.replace(
                "  capabilities:\n    - analysis.gc\n",
                "  capabilities: []\n",
            ),
            ValidationFailure::EmptyCapabilities,
        ),
    ];
    for (name, text, expected) in cases {
        let manifest = SkillManifest::from_yaml(&text)
            .unwrap_or_else(|error| panic!("{name}: 应能解析出结构再谈语义：{error}"));
        let failures = validator().validate(&manifest);
        assert!(
            failures.contains(&expected),
            "{name}: 期望 {expected:?}，实际 {failures:?}"
        );
        assert_eq!(
            validator().check(&manifest).unwrap_err(),
            expected,
            "{name}: check 与 validate 的首条不一致"
        );
        // 披露文案必须能指回规范，供 CLI/Desktop 原样展示。
        assert!(!expected.disclose().is_empty());
    }
}

#[test]
fn syntax_errors_are_rejected_before_semantics() {
    let bad: Vec<(&str, &str)> = vec![
        ("unknown-key", "skill:\n  id: jpa.x\n  typo: 1\n"),
        ("missing-wrapper", "id: jpa.gc-analysis\nname: GC\n"),
        ("version-not-semver", "skill:\n  version: [1, 0]\n"),
        ("empty", ""),
    ];
    for (name, text) in bad {
        let error =
            SkillManifest::from_yaml(text).err_or_panic(&format!("{name}: 非法 YAML 竟被接受"));
        assert_eq!(
            error.code(),
            jpa_contracts::tool::ToolErrorCode::InvalidInput,
            "{name}"
        );
        assert!(!error.disclose().is_empty(), "{name}");
    }
}

trait ErrOrPanic<T> {
    fn err_or_panic(self, message: &str) -> T;
}
impl<T: std::fmt::Debug, E: std::fmt::Debug> ErrOrPanic<E> for Result<T, E> {
    fn err_or_panic(self, message: &str) -> E {
        match self {
            Ok(value) => panic!("{message}：实际 Ok({value:?})"),
            Err(error) => error,
        }
    }
}

#[test]
fn every_frozen_manifest_passes_validation() {
    // 冻结集十份全部通过语义校验（引用索引取冻结集自身的能力并集）。
    let mut failures = Vec::new();
    for id in skill_ids() {
        let manifest = SkillManifest::from_yaml(&read(
            &fixtures().join("skills").join(&id).join(MANIFEST_FILE),
        ))
        .unwrap();
        let got = validator().validate(&manifest);
        if !got.is_empty() {
            failures.push(format!("{id}: {got:?}"));
        }
    }
    assert!(failures.is_empty(), "冻结集校验未过：{failures:?}");
}

#[test]
fn loader_accepts_frozen_dirs_and_rejects_drift() {
    for id in skill_ids() {
        let dir = fixtures().join("skills").join(&id);
        let loaded = load_dir(&dir).unwrap_or_else(|error| panic!("{id}: {error}"));
        assert_eq!(loaded.doc.sections.len(), 5);
    }
    // 同目录塞一份改过的 JSON ⇒ JsonDrift。
    let tmp = std::env::temp_dir().join(format!(
        "jpa-skill-drift-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    // 目录名必须等于 ID 尾巴（§4.1），否则装载先判目录名不符。
    let tmp = tmp.join("gc-analysis");
    std::fs::create_dir_all(&tmp).unwrap();
    let source = fixtures().join("skills/gc-analysis");
    std::fs::copy(source.join(MANIFEST_FILE), tmp.join(MANIFEST_FILE)).unwrap();
    std::fs::copy(source.join(SKILL_DOC_FILE), tmp.join(SKILL_DOC_FILE)).unwrap();
    std::fs::write(tmp.join(MANIFEST_JSON_FILE), "{\"skill\":{}}\n").unwrap();
    let error = load_dir(&tmp).expect_err("漂移的 JSON 必须被拦下");
    assert!(
        error.disclose().contains("不得手改") || error.disclose().contains("解析失败"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

// --------------------------------------------------------------------------------
// 族 3：版本覆盖拒绝
// --------------------------------------------------------------------------------

#[test]
fn registry_refuses_silent_version_overwrite() {
    let mut registry = SkillRegistry::new(validator());
    for id in skill_ids() {
        let manifest = SkillManifest::from_yaml(&read(
            &fixtures().join("skills").join(&id).join(MANIFEST_FILE),
        ))
        .unwrap();
        registry.register(manifest).unwrap();
    }
    assert_eq!(registry.discover().len(), 10);
    let original = registry
        .get("jpa.gc-analysis", "1.0.0")
        .unwrap()
        .manifest
        .clone();
    // 同版本改内容。
    let mut tampered = original.clone();
    tampered.skill.risk_level = "L4".to_string();
    let error = registry
        .register(tampered)
        .expect_err("同 (id, version) 改内容必须报错");
    assert!(matches!(error, RegistryError::Conflict { .. }), "{error:?}");
    assert_eq!(
        registry.get("jpa.gc-analysis", "1.0.0").unwrap().manifest,
        original
    );
    // 同版本同内容重复注册是幂等。
    let again = registry.register(original.clone()).unwrap();
    assert!(again.idempotent);
    assert_eq!(registry.len(), 10);
    // 新版本与旧版本共存，发现走数值最新。
    let mut next = original.clone();
    next.skill.version = "1.10.0".to_string();
    let registration = registry.register(next).unwrap();
    assert_eq!(registration.superseded_version.as_deref(), Some("1.0.0"));
    assert_eq!(
        registry
            .latest("jpa.gc-analysis")
            .unwrap()
            .manifest
            .version(),
        "1.10.0"
    );
    assert_eq!(registry.len(), 11);
}

#[test]
fn exporter_package_matches_loaded_skill() {
    // 导出链闭环：装载 → 建包 → 包内 manifest.json 与源 YAML 同模型；
    // schema 与 sha256 清单可复核。
    let dir = fixtures().join("skills/trace-analysis");
    let loaded = load_dir(&dir).unwrap();
    let package = build_package(&loaded.manifest, &read(&dir.join(SKILL_DOC_FILE))).unwrap();
    let round = SkillManifest::from_json(
        std::str::from_utf8(package.file("manifest.json").unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(round, loaded.manifest);
    assert_eq!(package.len(), 4);
    let inputs = input_schema(&loaded.manifest);
    assert_eq!(inputs["properties"]["dataset_id"]["type"], "string");
    let outputs = output_schema(&loaded.manifest);
    assert_eq!(
        outputs["properties"]["trace_analysis"]["x-jpa-type"],
        "trace_analysis"
    );
    let tmp = std::env::temp_dir().join(format!("jpa-skill-pkg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    package.write_to(&tmp).unwrap();
    assert_eq!(
        SkillPackage::verify_dir(&tmp).unwrap(),
        Vec::<String>::new()
    );
    assert!(package.index_hash().starts_with("sha256:"));
    assert_eq!(package.index_hash().len(), "sha256:".len() + 64);
    let _ = std::fs::remove_dir_all(&tmp);
}
