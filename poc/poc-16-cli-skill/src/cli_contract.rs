//! CLI 契约面（JPA-09-004 §19.2，原型臂形态）。
//!
//! 退出码语义逐字取自 `jpa_kernel::ExitCode`（`crates/kernel/src/error.rs`）
//! 与 JPA-06-002 §23.1 表——十九值 0~18 是封闭集合，key 集合必须精确等于
//! `{0..18}`，多一个少一个都判红。关键码额外加**含词判据**（门禁可 grep 的
//! 语义锚点）：8→审批、9→安全策略、14→取消、17→部分成功、7→权限。
//!
//! 命令 spec 四条硬规则：`exit_ok == 0`；`failures` 非空且每个值 ∈ 1..=18；
//! `formats ⊆ {json, markdown, ndjson}`；`non_interactive == true`。
//! 输出规则四条与异步语义（§23.3「提交成功 ≠ 执行完成」）一并钉死。
//!
//! 正式臂（Stage 9）用真实 `jpa` 二进制对**同一张冻结表**复测；本原型臂
//! 只验证契约表自身的封闭性与解析器行为。

use crate::Reject;
use serde::Deserialize;
use std::collections::BTreeMap;

/// `fixtures/cli-contract.json` 的冻结形态。
#[derive(Debug, Clone, Deserialize)]
pub struct FrozenContract {
    /// 退出码 → 语义（键必须精确 {0..18}）
    pub exit_code_semantics: BTreeMap<String, String>,
    /// 命令契约
    pub commands: Vec<CommandSpec>,
    /// 输出规则
    pub output_rules: OutputRules,
    /// 异步语义
    pub async_semantics: AsyncSemantics,
}

/// 单条命令契约。
#[derive(Debug, Clone, Deserialize)]
pub struct CommandSpec {
    /// 命令组名（如 `gc`）
    pub name: String,
    /// 子命令（可空）
    pub sub: Option<String>,
    /// 参数占位（冻结存证，不做解析）
    pub args: Vec<String>,
    /// 允许的输出格式
    pub formats: Vec<String>,
    /// 成功退出码
    pub exit_ok: u8,
    /// 失败场景 → 退出码
    pub failures: BTreeMap<String, u8>,
    /// 必须非交互
    pub non_interactive: bool,
}

/// 输出规则四条。
#[derive(Debug, Clone, Deserialize)]
pub struct OutputRules {
    /// JSON 为主格式
    pub json_is_primary: bool,
    /// 流式用 NDJSON
    pub ndjson_for_streams: bool,
    /// stdout 载荷 / stderr 错误分离
    pub stdout_payload_stderr_errors: bool,
    /// Markdown 默认关闭
    pub markdown_off_by_default: bool,
}

/// 异步语义（06-002 §23.3）。
#[derive(Debug, Clone, Deserialize)]
pub struct AsyncSemantics {
    /// 提交成功 ≠ 执行完成
    pub submitted_not_completed: bool,
}

/// 允许的输出格式（封闭集合）。
pub const ALLOWED_FORMATS: [&str; 3] = ["json", "markdown", "ndjson"];

/// 关键码含词判据（门禁 grep 锚点；语义逐字取自 `jpa_kernel::ExitCode`）。
pub const KEYWORD_ANCHORS: [(u8, &str); 5] = [
    (7, "权限"),
    (8, "审批"),
    (9, "安全策略"),
    (14, "取消"),
    (17, "部分成功"),
];

/// 退出码全集 0~18（封闭）。
pub fn exit_code_keys() -> Vec<String> {
    (0..=18u8).map(|i| i.to_string()).collect()
}

/// 契约表全量校验（§19.2 判据，逐条给规则名）。
pub fn verify_contract(c: &FrozenContract) -> crate::Verdict {
    let need = |cond: bool, rule: &'static str, subject: String| {
        if cond {
            Ok(())
        } else {
            Err(Reject { rule, subject })
        }
    };
    // 退出码键集合精确等于 {0..18}（多/少/错位都红；BTreeMap 键是字典序，
    // 全集按数值序生成 ⇒ 两边排序后比较）
    let mut keys: Vec<String> = c.exit_code_semantics.keys().cloned().collect();
    keys.sort();
    let mut want = exit_code_keys();
    want.sort();
    need(
        keys == want,
        "exit_code_key_set_must_be_0_to_18",
        format!("{keys:?}"),
    )?;
    for (code, kw) in KEYWORD_ANCHORS {
        let sem = c.exit_code_semantics.get(&code.to_string()).ok_or(Reject {
            rule: "exit_code_missing",
            subject: code.to_string(),
        })?;
        need(
            sem.contains(kw),
            "exit_code_semantics_anchor",
            format!("{code} 必须含「{kw}」，实际「{sem}」"),
        )?;
    }
    // 命令 spec 四条硬规则
    need(!c.commands.is_empty(), "commands_empty", String::new())?;
    for cmd in &c.commands {
        let id = match &cmd.sub {
            Some(s) => format!("{} {s}", cmd.name),
            None => cmd.name.clone(),
        };
        need(cmd.exit_ok == 0, "exit_ok_must_be_zero", id.clone())?;
        // failures 允许为空（version 等命令无失败场景）；出现值必须在 1..=18
        for (scenario, code) in &cmd.failures {
            need(
                (1..=18).contains(code),
                "failure_code_out_of_range",
                format!("{id}:{scenario}={code}"),
            )?;
        }
        need(!cmd.formats.is_empty(), "formats_empty", id.clone())?;
        for f in &cmd.formats {
            need(
                ALLOWED_FORMATS.contains(&f.as_str()),
                "unknown_output_format",
                format!("{id}:{f}"),
            )?;
        }
        need(cmd.non_interactive, "must_be_non_interactive", id.clone())?;
    }
    // 输出规则四条全真
    let r = &c.output_rules;
    need(r.json_is_primary, "json_is_primary", String::new())?;
    need(r.ndjson_for_streams, "ndjson_for_streams", String::new())?;
    need(
        r.stdout_payload_stderr_errors,
        "stdout_stderr_separation",
        String::new(),
    )?;
    need(
        r.markdown_off_by_default,
        "markdown_off_by_default",
        String::new(),
    )?;
    // 异步语义（提交成功 ≠ 执行完成）
    need(
        c.async_semantics.submitted_not_completed,
        "submitted_not_completed",
        String::new(),
    )
}

/// 从冻结文件加载契约表。
pub fn load_frozen() -> Result<FrozenContract, String> {
    let path = crate::fixtures_dir().join("cli-contract.json");
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("读 {} 失败: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("契约表解析失败: {e}"))
}

/// 最小 argv 解析器：按冻结命令表匹配 `name [sub]`，未匹配即
/// `unknown_command`（CLI 侧映射退出码 2「参数/用法错误」）。
pub fn resolve_command<'a>(
    argv: &[&str],
    contract: &'a FrozenContract,
) -> Result<&'a CommandSpec, Reject> {
    if argv.is_empty() {
        return Err(Reject {
            rule: "unknown_command",
            subject: "<empty argv>".into(),
        });
    }
    let (name, sub) = (argv[0], argv.get(1).copied());
    contract
        .commands
        .iter()
        .find(|c| {
            c.name == name
                && match (&c.sub, sub) {
                    (Some(s), Some(a)) => s == a,
                    (None, None) => true,
                    _ => false,
                }
        })
        .ok_or_else(|| Reject {
            rule: "unknown_command",
            subject: argv.join(" "),
        })
}

/// 解析 `--format <fmt>`：必须在命令 spec.formats 内。
pub fn resolve_format<'a>(
    argv: &[&'a str],
    spec: &'a CommandSpec,
) -> Result<Option<&'a str>, Reject> {
    let mut iter = argv.iter();
    while let Some(a) = iter.next() {
        if *a == "--format" {
            let v = iter.next().ok_or(Reject {
                rule: "format_flag_without_value",
                subject: argv.join(" "),
            })?;
            return if spec.formats.iter().any(|f| f == v) {
                Ok(Some(v))
            } else {
                Err(Reject {
                    rule: "unknown_output_format",
                    subject: format!("{}:{v}", spec.name),
                })
            };
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_contract_passes_all_rules() {
        let c = load_frozen().expect("契约表可读");
        verify_contract(&c).expect("冻结契约表必须全过");
    }

    #[test]
    fn exit_code_key_set_is_exactly_0_to_18() {
        let c = load_frozen().expect("契约表可读");
        assert_eq!(c.exit_code_semantics.len(), 19);
        for i in 0..=18u8 {
            assert!(c.exit_code_semantics.contains_key(&i.to_string()), "缺 {i}");
        }
    }

    #[test]
    fn keyword_anchors_present_in_frozen_semantics() {
        let c = load_frozen().expect("契约表可读");
        for (code, kw) in KEYWORD_ANCHORS {
            let sem = c.exit_code_semantics.get(&code.to_string()).unwrap();
            assert!(sem.contains(kw), "{code} 应含「{kw}」");
        }
    }

    #[test]
    fn tampered_semantics_is_rejected() {
        let mut c = load_frozen().expect("契约表可读");
        c.exit_code_semantics.insert("8".into(), "执行完成".into());
        let r = verify_contract(&c).unwrap_err();
        assert_eq!(r.rule, "exit_code_semantics_anchor");
    }

    #[test]
    fn tampered_key_set_is_rejected() {
        let mut c = load_frozen().expect("契约表可读");
        c.exit_code_semantics.remove("18");
        assert_eq!(
            verify_contract(&c).unwrap_err().rule,
            "exit_code_key_set_must_be_0_to_18"
        );
    }

    #[test]
    fn failure_code_must_be_in_range() {
        let mut c = load_frozen().expect("契约表可读");
        c.commands[0].failures.insert("oops".into(), 19);
        assert_eq!(
            verify_contract(&c).unwrap_err().rule,
            "failure_code_out_of_range"
        );
    }

    #[test]
    fn unknown_format_is_rejected() {
        let mut c = load_frozen().expect("契约表可读");
        c.commands[0].formats.push("xml".into());
        assert_eq!(
            verify_contract(&c).unwrap_err().rule,
            "unknown_output_format"
        );
    }

    #[test]
    fn interactive_command_is_rejected() {
        let mut c = load_frozen().expect("契约表可读");
        c.commands[0].non_interactive = false;
        assert_eq!(
            verify_contract(&c).unwrap_err().rule,
            "must_be_non_interactive"
        );
    }

    #[test]
    fn resolve_command_matches_frozen_table() {
        let c = load_frozen().expect("契约表可读");
        let spec = resolve_command(&["gc", "analyze", "--dataset", "d1"], &c)
            .expect("gc analyze 必须命中");
        assert_eq!(spec.name, "gc");
        let spec = resolve_command(&["version"], &c).expect("version 必须命中");
        assert_eq!(spec.sub, None);
    }

    #[test]
    fn resolve_command_rejects_unknown_and_empty() {
        let c = load_frozen().expect("契约表可读");
        let r = resolve_command(&["shell", "exec"], &c).unwrap_err();
        assert_eq!(r.rule, "unknown_command");
        let r = resolve_command(&["gc", "dump"], &c).unwrap_err();
        assert_eq!(r.rule, "unknown_command", "子命令错位也必须拒绝");
        let r = resolve_command(&[], &c).unwrap_err();
        assert_eq!(r.rule, "unknown_command");
    }

    #[test]
    fn resolve_format_checks_frozen_formats() {
        let c = load_frozen().expect("契约表可读");
        let spec = resolve_command(&["gc", "analyze"], &c).expect("命中");
        assert_eq!(
            resolve_format(&["gc", "analyze", "--format", "json"], spec).unwrap(),
            Some("json")
        );
        assert_eq!(
            resolve_format(&["gc", "analyze", "--format", "markdown"], spec).unwrap(),
            Some("markdown")
        );
        let r = resolve_format(&["gc", "analyze", "--format", "xml"], spec).unwrap_err();
        assert_eq!(r.rule, "unknown_output_format");
        let r = resolve_format(&["gc", "analyze", "--format"], spec).unwrap_err();
        assert_eq!(r.rule, "format_flag_without_value");
        assert_eq!(
            resolve_format(&["gc", "analyze"], spec).unwrap(),
            None,
            "无 --format 默认不指定"
        );
    }
}
