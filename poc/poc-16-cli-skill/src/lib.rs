//! POC-16：CLI 与 Agent Skill 集成验证（JPA-09-004 §19）。
//!
//! 原型臂（本 crate）在无 jpa-* 依赖的前提下验证三件事：
//!
//! 1. **Skill 契约面**（§19.3）：manifest 模型、能力/权限词表、风险分级、
//!    超时与资源预算的校验规则非空跑（10 个冻结 manifest 全过 + 篡改必红）。
//! 2. **CLI 契约面**（§19.2）：退出码语义、JSON/Markdown 双格式、stdout 与
//!    stderr 分离、非交互，以冻结契约表（`cli_contract.json`，语义逐字取自
//!    `jpa_kernel::ExitCode` 与 JPA-06-002 §23.1）钉死；正式臂（Stage 9）
//!    用真实 `jpa` 二进制对同一张表复测。
//! 3. **三入口语义一致**（§19.5）：同一冻结业务用例的平台结果渲染成
//!    CLI JSON / Skill 输出模型 / Desktop 视图模型三形态，按冻结对账字段
//!    清单（`consistency-fields.json`）逐字段相等。
//!
//! 冻结纪律（P9 入口文档 C6 / O5）：`fixtures/` 为冻结集，Stage 0 起不得回改；
//! `frozen-manifests.sha256` 把 10 份 `manifest.yaml` + `manifest.json` 逐字节
//! 钉死，正式臂必须复现同一哈希。安全验证（§19.4 五禁令）见 [`security`]。
//!
//! 原型臂 ≠ 验收臂：本 crate 不引 jpa-*、不跑真实 CLI/Agent 运行时；它与
//! POC-17 的关系同构——正式臂在 Stage 9 用 agent-core/agent-skill 复测同一冻结集。

pub mod cli_contract;
pub mod consistency;
pub mod manifest;
pub mod report;
pub mod security;
pub mod selftest;

/// 校验失败的单一错误形态：让所有臂都能输出「哪条规则拦了什么」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reject {
    /// 规则名（可 grep，如 `unknown_capability` / `execution_budget_override`）
    pub rule: &'static str,
    /// 被拦对象（skill id / capability id / 参数名）
    pub subject: String,
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "reject[{}]: {}", self.rule, self.subject)
    }
}

/// 统一校验结果：`Ok(())` 或第一条拒绝（诊断面最小化，不掩盖后续问题）。
pub type Verdict = Result<(), Reject>;

/// fixtures 根目录（随 crate 定位，与 cwd 无关——D-304 纪律）。
pub fn fixtures_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// 逐字段 JSON 相等断言 helper：两边必须是同一组键且值相等。
pub fn assert_json_eq(left: &serde_json::Value, right: &serde_json::Value) -> Verdict {
    if left == right {
        Ok(())
    } else {
        Err(Reject {
            rule: "json_mismatch",
            subject: format!("{left} != {right}"),
        })
    }
}
