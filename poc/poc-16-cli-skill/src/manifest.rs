//! Skill Manifest 模型与校验（JPA-06-003 §3/§4/§6，JPA-09-004 §19.3）。
//!
//! 词表是**封闭集合**：能力 ID 取 JPA-06-003 §3.2 全目录（33 条）、权限取 §9.2
//! 词表（12 条）、分类取 §3.1 八类、风险分级取 §3.3 五级。冻结 manifest 必须
//! 全部落在这个词表内，词表外的能力/权限一律拒绝——这正是「Agent 平台的
//! 原子业务能力」与「Skill 封装」不混用的可执行化（06-003 §4.4）。
//!
//! 字段语义取 §4.2 示例（manifest.yaml）与 §6.1 十二项契约要素；`audit.enabled`
//! 在 JPA 产品内必须为 true（06-003 §16 审计面，违反即拒绝）。

use crate::Reject;
use serde::Deserialize;

/// JPA-06-003 §3.2 能力目录（33 条，封闭）。
pub const CAPABILITY_CATALOG: [&str; 33] = [
    // §3.2.1 环境检查
    "environment.inspect",
    "jvm.discover",
    "jvm.inspect",
    "jvm.compatibility",
    // §3.2.2 性能观察
    "monitor.snapshot",
    "monitor.history",
    "monitor.compare",
    "monitor.trend",
    // §3.2.3 Profile 分析
    "profile.inspect",
    "profile.cpu",
    "profile.wall",
    "profile.allocation",
    "profile.lock",
    "profile.compare",
    // §3.2.4 运行时诊断
    "diagnostic.thread",
    "diagnostic.lock",
    "diagnostic.memory",
    "diagnostic.gc",
    "diagnostic.method",
    "diagnostic.jvm",
    // §3.2.5 深度分析
    "analysis.method",
    "analysis.trace",
    "analysis.memory",
    "analysis.gc",
    "analysis.exception",
    "analysis.root_cause",
    // §3.2.6 调查与测试
    "investigation.create",
    "investigation.extend",
    "investigation.verify",
    "test.inspect",
    "test.compare",
    // §3.2.7 报告
    "report.generate",
    "report.export",
];

/// 上面目录应为 33 条——本断言钉住「目录扩充必须显式」，防静默漂移。
const _: () = assert!(CAPABILITY_CATALOG.len() == 33);

/// JPA-06-003 §9.2 权限词表（12 条，封闭）。
pub const PERMISSION_CATALOG: [&str; 12] = [
    "jvm.discover",
    "jvm.read",
    "metrics.read",
    "dataset.read",
    "profile.analyze",
    "dump.read",
    "diagnostic.execute",
    "profile.start",
    "dump.create",
    "instrumentation.install",
    "report.create",
    "report.export",
];

const _: () = assert!(PERMISSION_CATALOG.len() == 12);

/// JPA-06-003 §3.1 八类分类。
pub const CATEGORY_CATALOG: [&str; 8] = [
    "environment",
    "observation",
    "profiling",
    "diagnosis",
    "analysis",
    "investigation",
    "testing",
    "reporting",
];

/// JPA-06-003 §3.3 风险五级。
pub const RISK_LEVELS: [&str; 5] = ["L0", "L1", "L2", "L3", "L4"];

/// §4.2 manifest 顶层（`skill:` 键）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SkillManifest {
    /// Skill 元数据本体
    pub skill: SkillMeta,
}

/// §4.2 Skill 元数据字段（逐字对齐规范示例，不多不少）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SkillMeta {
    /// Skill ID（`jpa.` 前缀）
    pub id: String,
    /// 显示名
    pub name: String,
    /// Skill 版本（语义化版本）
    pub version: String,
    /// 描述
    pub description: String,
    /// §3.1 八类之一
    pub category: String,
    /// 兼容性要求
    pub compatibility: Compatibility,
    /// 封装的 Capability（§4.4：一个 Skill 封装一或多个能力）
    pub capabilities: Vec<String>,
    /// 权限要求（§9.2 词表子集）
    pub permissions: Vec<String>,
    /// 风险分级 L0~L4
    pub risk_level: String,
    /// 输入端口
    pub inputs: Vec<Port>,
    /// 输出端口
    pub outputs: Vec<Port>,
    /// 执行方式
    pub execution: Execution,
    /// 资源预算
    pub resources: Resources,
    /// 审计开关（JPA 产品内必须 true）
    pub audit: Audit,
}

/// `compatibility.product.min_version`。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Compatibility {
    /// 产品兼容性
    pub product: ProductCompat,
}

/// 产品最低版本。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ProductCompat {
    /// 最低产品版本
    pub min_version: String,
}

/// 输入/输出端口。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Port {
    /// 端口名
    pub name: String,
    /// 类型名（schema 引用，原型臂只冻结名字）
    #[serde(rename = "type")]
    pub kind: String,
    /// 是否必填（仅输入有意义）
    #[serde(default)]
    pub required: bool,
}

/// 执行模式与超时（§6.4：超时是契约的一部分）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Execution {
    /// request_response 等
    pub mode: String,
    /// 超时秒数（>0）
    pub timeout_seconds: u64,
}

/// 资源预算（§6.1 第 10 项）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Resources {
    /// 内存上限 MB（>0）
    pub max_memory_mb: u64,
    /// CPU 百分比上限（1~100）
    pub max_cpu_percent: u8,
}

/// 审计开关。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Audit {
    /// 必须 true
    pub enabled: bool,
}

/// 解析 JSON 规范式（冻结集权威形态）。
pub fn parse_json(text: &str) -> Result<SkillManifest, String> {
    serde_json::from_str(text).map_err(|e| format!("manifest JSON 解析失败: {e}"))
}

/// 全量校验（§19.3 的 Skill 实验判据，逐条给规则名）。
pub fn validate(m: &SkillManifest) -> crate::Verdict {
    let id = &m.skill.id;
    let need = |cond: bool, rule: &'static str, subject: String| {
        if cond {
            Ok(())
        } else {
            Err(Reject { rule, subject })
        }
    };
    need(
        id.starts_with("jpa.") && id.len() > 4,
        "skill_id_prefix",
        id.clone(),
    )?;
    need(
        is_semver(&m.skill.version),
        "skill_version_semver",
        m.skill.version.clone(),
    )?;
    need(
        CATEGORY_CATALOG.contains(&m.skill.category.as_str()),
        "unknown_category",
        m.skill.category.clone(),
    )?;
    need(
        RISK_LEVELS.contains(&m.skill.risk_level.as_str()),
        "unknown_risk_level",
        m.skill.risk_level.clone(),
    )?;
    need(
        !m.skill.capabilities.is_empty(),
        "capabilities_empty",
        id.clone(),
    )?;
    for c in &m.skill.capabilities {
        need(
            CAPABILITY_CATALOG.contains(&c.as_str()),
            "unknown_capability",
            format!("{id} → {c}"),
        )?;
    }
    for p in &m.skill.permissions {
        need(
            PERMISSION_CATALOG.contains(&p.as_str()),
            "unknown_permission",
            format!("{id} → {p}"),
        )?;
    }
    need(!m.skill.outputs.is_empty(), "outputs_empty", id.clone())?;
    need(
        m.skill.execution.timeout_seconds > 0,
        "timeout_must_be_positive",
        id.clone(),
    )?;
    need(
        m.skill.resources.max_memory_mb > 0,
        "memory_budget_must_be_positive",
        id.clone(),
    )?;
    need(
        (1..=100).contains(&m.skill.resources.max_cpu_percent),
        "cpu_percent_out_of_range",
        id.clone(),
    )?;
    need(m.skill.audit.enabled, "audit_must_be_enabled", id.clone())?;
    need(
        is_semver(&m.skill.compatibility.product.min_version),
        "min_version_semver",
        m.skill.compatibility.product.min_version.clone(),
    )
}

/// 语义化版本的三段整数校验（原型臂的最小实现；正式臂用同一规则）。
pub fn is_semver(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// 逐个加载 fixtures/skills/<dir>/manifest.json 并校验。
pub fn load_all_frozen() -> Result<Vec<SkillManifest>, String> {
    let root = crate::fixtures_dir().join("skills");
    let mut dirs: Vec<_> = std::fs::read_dir(&root)
        .map_err(|e| format!("读 skills 目录失败: {e}"))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .collect();
    dirs.sort_by_key(|e| e.file_name());
    dirs.into_iter()
        .map(|d| {
            let json_path = d.path().join("manifest.json");
            let text = std::fs::read_to_string(&json_path)
                .map_err(|e| format!("读 {} 失败: {e}", json_path.display()))?;
            let m = parse_json(&text)?;
            validate(&m).map_err(|r| format!("{json_path:?}: {r}"))?;
            Ok(m)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_are_frozen_sizes() {
        assert_eq!(CAPABILITY_CATALOG.len(), 33);
        assert_eq!(PERMISSION_CATALOG.len(), 12);
        assert_eq!(CATEGORY_CATALOG.len(), 8);
        assert_eq!(RISK_LEVELS.len(), 5);
    }

    #[test]
    fn a_valid_manifest_passes_all_rules() {
        let text = r#"{"skill":{
            "id":"jpa.demo","name":"Demo","version":"1.0.0","description":"d",
            "category":"diagnosis","compatibility":{"product":{"min_version":"2.0.0"}},
            "capabilities":["analysis.gc"],"permissions":["dataset.read"],
            "risk_level":"L1","inputs":[],"outputs":[{"name":"result","type":"analysis_result"}],
            "execution":{"mode":"request_response","timeout_seconds":120},
            "resources":{"max_memory_mb":1024,"max_cpu_percent":50},"audit":{"enabled":true}}}"#;
        let m = parse_json(text).expect("解析");
        validate(&m).expect("合法 manifest 必须通过");
    }

    #[test]
    fn unknown_capability_is_rejected_not_ignored() {
        let text = r#"{"skill":{
            "id":"jpa.demo","name":"Demo","version":"1.0.0","description":"d",
            "category":"diagnosis","compatibility":{"product":{"min_version":"2.0.0"}},
            "capabilities":["shell.exec"],"permissions":["dataset.read"],
            "risk_level":"L1","inputs":[],"outputs":[{"name":"result","type":"analysis_result"}],
            "execution":{"mode":"request_response","timeout_seconds":120},
            "resources":{"max_memory_mb":1024,"max_cpu_percent":50},"audit":{"enabled":true}}}"#;
        let m = parse_json(text).expect("解析");
        let r = validate(&m).unwrap_err();
        assert_eq!(r.rule, "unknown_capability");
        assert!(r.subject.contains("shell.exec"));
    }

    #[test]
    fn audit_disabled_is_rejected() {
        let text = r#"{"skill":{
            "id":"jpa.demo","name":"Demo","version":"1.0.0","description":"d",
            "category":"diagnosis","compatibility":{"product":{"min_version":"2.0.0"}},
            "capabilities":["analysis.gc"],"permissions":["dataset.read"],
            "risk_level":"L1","inputs":[],"outputs":[{"name":"result","type":"analysis_result"}],
            "execution":{"mode":"request_response","timeout_seconds":120},
            "resources":{"max_memory_mb":1024,"max_cpu_percent":50},"audit":{"enabled":false}}}"#;
        let m = parse_json(text).expect("解析");
        assert_eq!(validate(&m).unwrap_err().rule, "audit_must_be_enabled");
    }

    #[test]
    fn ten_frozen_manifests_all_pass() {
        let all = load_all_frozen().expect("10 份冻结 manifest 全部可解析且合法");
        assert_eq!(all.len(), 10, "冻结集必须是 10 个 Skill（JPA-00-005 §8.4）");
        for m in &all {
            validate(m).expect("冻结 manifest 必须合法");
        }
    }
}
