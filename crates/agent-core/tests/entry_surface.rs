//! 入口面守护（JPA-09-005 WP-P9-001/002/003，入口文档 **D-314** / O3 / O10）。
//!
//! 这些用例扫的是**源码本身**，因为要防的不是「某次运行行为不对」，而是「后来有人
//! 加了一个不该存在的入口」。行为测试对这类回归是盲的：一个 `parse_intent(&str)`
//! 只要没人调用就不会失败，但它已经把 O3 判为不满足的条目变成了「部分实现」。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 仓库根（`CARGO_MANIFEST_DIR` 是 `crates/agent-core`）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/agent-core 的上两级必须是仓库根")
        .to_path_buf()
}

/// 收集 `crates/*/src` 下的全部 `.rs`（跳过 `target`，不跟符号链接）。
fn crate_sources(exclude: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let crates_dir = repo_root().join("crates");
    let mut stack = vec![crates_dir];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if !path.is_dir() {
                if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    // 只看库代码：本文件自己就在 `tests/` 下，扫进来会命中下面的禁令词；
                    // `examples`/`benches` 不是入口面。
                    if path.ancestors().any(|ancestor| {
                        matches!(
                            ancestor.file_name().and_then(|name| name.to_str()),
                            Some("tests") | Some("benches") | Some("examples")
                        )
                    }) {
                        continue;
                    }
                    if let Some(crate_name) = crate_name_of(&path) {
                        if !exclude.contains(&crate_name.as_str()) {
                            found.push(path);
                        }
                    }
                }
                continue;
            }
            if name == "target" || name.starts_with('.') {
                continue;
            }
            stack.push(path);
        }
    }
    found.sort();
    found
}

/// 从路径反推 crate 目录名（`…/crates/<crate>/src/…`）。
fn crate_name_of(path: &Path) -> Option<String> {
    let mut components = path.components();
    while let Some(component) = components.next() {
        if component.as_os_str() == "crates" {
            return components
                .next()
                .map(|name| name.as_os_str().to_string_lossy().to_string());
        }
    }
    None
}

/// O3（入口文档 **D-314** 判「不满足」）：P9 不实现自然语言入口，
/// 因此任何 crate 的库代码里都不许出现文本→意图的入口符号。
#[test]
fn no_natural_language_entry_point_exists() {
    // 禁令词分两类：意图推断入口，以及 LLM 供应商接入面。
    const FORBIDDEN: &[&str] = &[
        "fn parse_intent",
        "fn classify_intent",
        "fn infer_intent",
        "fn intent_from_text",
        "fn from_natural_language",
        "fn parse_user_text",
        "impl FromStr for IntentCategory",
        "impl From<&str> for IntentCategory",
        "impl From<String> for IntentCategory",
        "impl TryFrom<&str> for IntentCategory",
        "impl From<&str> for StructuredRequest",
        "impl Default for StructuredRequest",
        "openai",
        "anthropic",
        "llm_client",
        "chat_completion",
        "prompt_template",
    ];
    let mut hits: Vec<String> = Vec::new();
    for path in crate_sources(&[]) {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for needle in FORBIDDEN {
            if text.contains(needle) {
                hits.push(format!("{}: {needle}", path.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "O3 判不满足 = 不实现自然语言入口，出现下列符号即违规：\n{}",
        hits.join("\n")
    );
}

/// 正例补强：意图八类**只**接受 §8 的八个标签，散文一律 `None`。
///
/// 这条与上面的源码扫描配对：源码扫描防「新增入口」，本条防「把 `from_label`
/// 悄悄改成模糊匹配」——后者不需要新符号就能把 O3 破掉。
#[test]
fn intent_labels_are_exact_and_prose_is_rejected() {
    use jpa_domain::agent::IntentCategory;
    assert_eq!(IntentCategory::ALL.len(), 8);
    assert_eq!(IntentCategory::SPEC_TAGS.len(), 8);
    for category in IntentCategory::ALL {
        assert_eq!(
            IntentCategory::from_label(category.label()),
            Some(category),
            "八类标签必须自洽往返"
        );
    }
    for prose in [
        "为什么接口响应变慢？",
        "分析这份 JFR 文件",
        "explain",
        "Explain",
        "EXPLAIN 一下",
        "  EXPLAIN",
        "",
        "诊断 与 报告",
        "EXECUTE_ACTION 但先别执行",
    ] {
        assert_eq!(
            IntentCategory::from_label(prose),
            None,
            "「{prose}」不得被解析成意图：意图由调用方显式给出（O3）"
        );
    }
    // 只有执行动作类会碰目标（§8 末句的扩大禁止以此为锚）。
    assert!(IntentCategory::ExecuteAction.touches_target());
    assert!(!IntentCategory::Analyze.touches_target());
    assert!(!IntentCategory::Explain.touches_target());
}

/// 依赖 `jpa-agent-core` 的 crate 目录名（Stage 5/6/7 新增的 Skill/入口会自动纳入）。
fn agent_facing_crates() -> Vec<String> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    let crates_dir = repo_root().join("crates");
    let Ok(entries) = fs::read_dir(&crates_dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(manifest) = fs::read_to_string(dir.join("Cargo.toml")) else {
            continue;
        };
        let depends = manifest
            .lines()
            .any(|line| line.replace(['"', ' '], "").contains("jpa-agent-core"));
        if depends {
            if let Some(name) = entry.file_name().to_str().map(str::to_string) {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

/// O10：可信执行上下文与授权凭证**只能在 `agent-core` 内部签发**（06-003 §12.4 末句）。
///
/// 判据面故意只覆盖「依赖 agent-core 的 crate」：一来说明威胁模型（不依赖就拿不到
/// 类型，扫了也没意义），二来避免把 `diagnostics`/`domain` 里同名但无关的
/// `ExecutionContext` 误判成违规——那种误报会在 Stage 5 被人整条注掉。
///
/// 能力实现者**可以**按 §12.3 在 `execute` 签名里接 `&ExecutionContext`，所以这里
/// 只扫「构造形状」的符号，不扫类型名本身。
#[test]
fn execution_context_is_only_issued_inside_agent_core() {
    const FORBIDDEN: &[&str] = &[
        "ExecutionContext {",
        "ExecutionContext::new",
        "ExecutionContext::issue",
        "AccessGrant {",
        "AccessGrant::new",
        "AccessGrant::attest",
        "issue_context(",
    ];
    let crates = agent_facing_crates();
    assert!(
        !crates.is_empty(),
        "至少 agent-core 的使用方要在面上，否则本守护形同空转"
    );
    let mut hits: Vec<String> = Vec::new();
    for path in crate_sources(&["agent-core"]) {
        let in_scope = path.components().any(|part| part.as_os_str() == "crates")
            && crate_name_of(&path).is_some_and(|name| crates.contains(&name));
        if !in_scope {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for needle in FORBIDDEN {
            if text.contains(needle) {
                hits.push(format!("{}: {needle}", path.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "依赖 agent-core 的 crate 不得构造可信执行上下文（06-003 §12.4 末句）：\n{}",
        hits.join("\n")
    );
}

/// O10 的第二道闸：签发入口的可见性不得被放宽。
///
/// `pub(crate)` 是编译器层面的强约束，但一次「把 `pub(crate) fn issue` 改成
/// `pub fn issue` 以便 CLI 复用」的重构就能把它清零，而且不会让任何行为测试变红
/// ——因为改完之后外部确实「能用」了。这条用例钉住签名本身。
#[test]
fn issuance_entry_points_stay_crate_private() {
    let tools = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools.rs"))
        .expect("tools.rs 必须可读");
    for required in ["pub(crate) fn issue(", "pub(crate) fn attest("] {
        assert!(
            tools.contains(required),
            "签发入口 {required} 不见了或被放宽：ExecutionContext/AccessGrant 的构造面必须留在 agent-core 内部"
        );
    }
    for banned in ["pub fn issue(", "pub fn attest("] {
        assert!(
            !tools.contains(banned),
            "tools.rs 出现了 {banned}：外部可构造即违反 06-003 §12.4 末句"
        );
    }
    // 提交面（BusinessContext）不得长出授权字段——长出来就等于允许自授（O9/O10）。
    let business_block = tools
        .split("pub struct BusinessContext {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("BusinessContext 定义必须存在");
    for banned in ["permissions", "budget", "approval", "autonomy"] {
        assert!(
            !business_block.contains(banned),
            "BusinessContext 出现了 {banned} 字段：授权面只能由平台填写"
        );
    }
}

/// `agent-core` → `storage` / `data-access` 的禁边在依赖面上必须始终成立。
///
/// 与 `crates/application/tests/architecture_guard.rs` 的
/// `agent_crates_never_reach_storage` 同判据，但住在 agent-core 里：这样 Stage 3
/// 就能挡住「为了给 planner 找一个数据面而顺手加一条 storage 依赖」的走偏。
#[test]
fn agent_core_dependencies_stay_off_the_private_storage_layer() {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("agent-core 的 Cargo.toml 必须可读");
    // 只取 [dependencies] 段（到下一个 `[section]` 为止），dev-dependencies 允许测试夹具。
    let mut in_dependencies = false;
    let mut dependency_block: Vec<&str> = Vec::new();
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_dependencies = trimmed == "[dependencies]";
            continue;
        }
        if in_dependencies {
            dependency_block.push(trimmed);
        }
    }
    let deps: BTreeSet<&str> = dependency_block
        .iter()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|token| token.starts_with("jpa-"))
        .collect();
    for banned in ["jpa-storage", "jpa-data-access"] {
        assert!(
            !deps.contains(banned),
            "agent-core 依赖了 {banned}：Agent 的数据面只能是 query 与 application service 真出口"
        );
    }
    assert!(
        deps.contains("jpa-application"),
        "router 必须能打到应用服务"
    );
    assert!(deps.contains("jpa-security"), "闸门依赖必须在面上");
}

/// 可信度六态不得在 `agent-core` 里再实现一套（**D-317** 承诺的反向确认）。
///
/// 入口文档把 `agent-core → jpa-visualization` 这条依赖边登记为 D-317，理由是
/// 「复用 `EpistemicStatus` 而不是建第二套」。这条边一旦失去存在理由，它就只是
/// 一个多余的耦合；反过来，若有人在本 crate 里补一个同名枚举，边就变成装饰而
/// 六态会开始漂移（同一份证据在 UI 与结论准入里地位不同）。这里两头都钉：
/// 全仓只允许一个定义点，且它必须在 `visualization`；同时依赖边必须真实存在。
#[test]
fn epistemic_status_is_not_reimplemented() {
    let sources = crate_sources(&[]);
    assert!(!sources.is_empty(), "源码集合为空即本守护形同空转");
    let mut definitions = Vec::new();
    for path in &sources {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        if text.contains("pub enum EpistemicStatus") {
            definitions.push(path.clone());
        }
    }
    let expected = repo_root().join("crates/visualization/src/evidence.rs");
    assert_eq!(
        definitions,
        vec![expected.clone()],
        "EpistemicStatus 必须只有 jpa-visualization 里的一个定义点（D-291/D-317）"
    );

    // agent-core 必须真的用上游那一个，而不是靠"没有第二套"蒙混过关。
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("agent-core 的 Cargo.toml 必须可读");
    assert!(
        manifest
            .lines()
            .any(|line| line.trim().starts_with("jpa-visualization")),
        "D-317 登记的依赖边不见了：复用关系无法仅靠注释维持"
    );
    let evidence =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/evidence.rs"))
            .expect("evidence.rs 必须可读");
    assert!(
        evidence.contains("use jpa_visualization::evidence::EpistemicStatus"),
        "evidence.rs 必须直接引入上游六态"
    );
    // 六态本身：数量与顺序是规范词表（§24.5 五项 + 未记录）。
    let labels: Vec<&str> = jpa_visualization::evidence::EpistemicStatus::ALL
        .iter()
        .map(|status| status.label())
        .collect();
    assert_eq!(labels.len(), 6, "可信度词表漂移：{labels:?}");
    assert_eq!(
        jpa_visualization::evidence::EpistemicStatus::SPEC_ITEMS.len(),
        5,
        "规范只列五项，未记录是第 6 个不折算项"
    );
}
/// 权限名必须逐字来自 06-003 §9.2 十二项表（**D-319** 的单点复用证据）。
///
/// 这条用例是「行为测试对词表漂移是盲的」的典型补集：Stage 3 曾把 `dataset:read`、
/// `jvm:list`、`jvm:attach` 这类**规范里根本不存在的权限名**写进闸门与 PFM 表，
/// 所有断言照样绿——因为闸门只比「主体有没有这个字符串」，拼错的名字永远查不到，
/// 于是它伪装成一条合法的「权限不足」结论。这里扫源码而不是扫行为，正是要在
/// 「名字第一次被写下来」的那一刻判红。
///
/// 扫描范围只取**权限位**（`required_permissions` / `with_permissions` / `holds(`），
/// 不扫全部点号字符串：`profile.cpu`、`monitor.jvm` 这些是 Capability ID，
/// 与权限同名同源（§4.4）会造出第二套误报。
#[test]
fn permission_names_come_from_the_nine_two_table() {
    const MARKERS: &[&str] = &["required_permissions", "with_permissions", ".holds("];
    let mut scanned: Vec<(String, String)> = Vec::new();
    for path in crate_sources(&[]).into_iter().filter(|path| {
        crate_name_of(path).is_some_and(|name| name == "agent-core" || name == "agent-skill")
    }) {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            // 文档注释与行注释里出现的示例名不算声明点（它们由人读，不由代码读）。
            if trimmed.starts_with("//") || trimmed.starts_with("///") {
                continue;
            }
            let Some(marker) = MARKERS.iter().find(|marker| line.contains(*marker)) else {
                continue;
            };
            let after_marker = &line[line.find(marker).unwrap() + marker.len()..];
            if !after_marker.contains('"') {
                continue;
            }
            // 单行内取全部字面量；跨行的数组继续吃后续行直到括号平衡。
            let mut segment = String::from(after_marker);
            while square_depth(&segment) > 0 {
                let Some(next) = lines.get(index + 1) else {
                    break;
                };
                segment.push(' ');
                segment.push_str(next.trim_start());
                if next.contains("//") {
                    break;
                }
            }
            for token in quoted_literals(&segment) {
                scanned.push((format!("{}", path.file_name().unwrap().display()), token));
            }
        }
    }
    // 守护用例必须先证明自己扫到了东西（P8 起的纪律）。
    assert!(
        scanned.len() >= 12,
        "权限位字面量过少（{} 个），说明本守护已经与代码脱节：\n{}",
        scanned.len(),
        scanned
            .iter()
            .map(|(file, token)| format!("{file}: {token}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let unknown: Vec<String> = scanned
        .iter()
        .filter(|(_, token)| !jpa_agent_skill::validator::is_known_permission(token))
        .map(|(file, token)| format!("{file}: \"{token}\" 不在 §9.2 十二项表内"))
        .collect();
    assert!(
        unknown.is_empty(),
        "权限词表漂移（§9.2 单点 = jpa-agent-skill::validator::SKILL_PERMISSIONS，D-319）：\n{}\n表内合法值：{}",
        unknown.join("\n"),
        jpa_agent_skill::validator::SKILL_PERMISSION_IDS.join(", ")
    );
}

/// `[` / `(` 的未闭合深度（只用于判断权限数组是否跨行）。
fn square_depth(text: &str) -> usize {
    let mut depth = 0_isize;
    for ch in text.chars() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            _ => {}
        }
    }
    depth.max(0) as usize
}

/// 取出一段文本里全部双引号字面量的内容。
fn quoted_literals(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('"') {
        let tail = &rest[start + 1..];
        let Some(end) = tail.find('"') else {
            break;
        };
        found.push(tail[..end].to_string());
        rest = &tail[end + 1..];
    }
    found
}
