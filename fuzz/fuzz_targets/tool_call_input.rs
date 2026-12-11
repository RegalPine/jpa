//! 目标九：**统一 Tool / Skill 输入模型**（`jpa-contracts::tool` + `jpa-agent-skill`，
//! 计划 §Stage 9 / 裁定 **C7**：「fuzz 第 9 目标选型 = `tool_call_input`，打 WP-P9-003
//! 统一输入模型 JSON（agent 参数 JSON + Skill 输入是本轮新真不可信面）」）。
//!
//! ## 为什么这一面必须 fuzz，而单元测不够
//!
//! P9 之前，全 workspace 只有 8 个目标，其中七个绑 `parser-*` / `collector-core`——
//! 因为它们吃**外部不可信字节**。第八个（`detect_anomaly`，**D-264**）把边界挪到了
//! 「库里的 JSON 列」。本目标挪到第三处，也是本轮真正新开的那一处：
//!
//! **Agent 提交的调用参数**。`CapabilityInput` / `ToolDescriptor` / `CapabilityOutput`
//! 一旦落库或跨进程（CLI 的 `--json` 输入、`jpa skill run` 的参数对象、别的版本导出的
//! `capability_execution` 行），它们就不再是「我们自己构造的结构体」而是**外部字节**。
//! 而这一面同时挂着三条安全语义：未声明参数必须整单拒绝（§6.2）、execution 不得抬高
//! 平台预算（§6.2 + O9）、evidence ID 必须平台签发（§6.5）。这三条的失守形态都不是
//! panic，而是**静默放行**——单元测试里它们各有一条具名用例，但用例的输入是人挑的；
//! 只有 fuzz 能在 `parameters` 键名带 NUL、`timeout_seconds` 取 `u64::MAX`、
//! `input_schema.properties` 写成数组等非人造形状上确认「拒绝判定仍然在报」。
//!
//! ## 为什么不绑 `jpa-agent-core`
//!
//! `agent-core` 依赖 `jpa-application`（router 要调 service 真出口），把它拉进 fuzz 图
//! 会把存储层与整套下游一起拖进来（编译时间与 sanitizer 内存开销都翻倍），而**校验语义
//! 本身全部住在 `contracts` 的 `#[must_use]` 谓词里**：`undeclared_parameters` /
//! `exceeded_budget_dimensions` / `effective_timeout` / `unattested_evidence` /
//! `to_result_status`。`agent-core` 只是这些谓词的调用方，它自己不判定。被测面在
//! 契约层，crate 绑定就在契约层（与本文件其余目标「目标名即被测面」同纪律）。
//!
//! ## Skill 输入面为什么并进同一个目标
//!
//! 06-003 §4.2 的 `manifest.yaml` 与 §6.4 的输入 schema 同样是可以从磁盘/别的机器
//! 拿到的字节。`SkillManifest` 解出来之后要过 `exporter::input_schema`（渲染成
//! JSON Schema）、`SkillValidator::validate`（空 `ReferenceIndex` = 最保守姿态）与
//! 双臂序列化往返。这一段与 Tool 段共用一条 fuzz 输入，是因为**同一个字节串在两处
//! 都被试解**能廉价地检查两族解析器对同一批形状（深度嵌套、超长键、非法 UTF-8
//! 边界）的护栏是否一致。
//!
//! 另外两道闭环不只在测「不崩」：校验器放行必须附带可用的目录名（§4.1，装载侧
//! 唯一守卫），词表外的风险标签若被判「不用批」就必须被校验器拒（O9）。两条
//! 都是「两个单点各自成立、合起来有缝」的形状，人工用例很难想到这里。
//!
//! ## 七道预言条件（任一失守都必须崩，而不是静默通过）
//!
//! | # | 条件 | 出处 | 静默失守形态 |
//! |---|---|---|---|
//! | 1 | 契约未声明任何参数时，请求里的每个参数都必须被报为未声明，且清单有序 | §6.2、`declared_parameters` 的空表宽解读禁令 | 一个写坏的 `input_schema` 变成全开放入口 |
//! | 2 | `effective_timeout` 同时不大于请求值、契约上限、平台上限 | §6.2「Agent 不得自行提高资源预算上限」 | 传一个巨大 `timeout_seconds` 就绕过了平台强制超时 |
//! | 3 | 请求超时严格大于 ceiling 时，`exceeded_budget_dimensions` 必须报 `timeout_seconds`（不大于时必须不报） | §6.2、`ResourceBudget::exceeded_dimensions` | 越权预算被当成合法请求放行，或拒绝面在误伤 |
//! | 4 | 平台签发集为空时，结果里**每一条**证据都必须被报为未签发（空 ID 也不例外，且两态分开报名） | §6.5、`verify_issued_by` | 伪造的 `evidence_id` 带着结论进报告 |
//! | 5 | 输出状态只能由错误码决定：`from_error` 的 status 必须等于 `code.to_result_status()`，且不携带结果负载、沿用原 `request_id` | §14.1 → §6.4 唯一映射 | 调用方自选一个「温和」的状态，退出码对不上；失败却有结论 |
//! | 6 | 八态标签双向唯一且落在 `SPEC_TAGS` 值域内，`gap_side` 只在 PARTIAL / INCONCLUSIVE 上有定义 | §6.4 语义分开钉住 | 「没数据」被读成「没有异常」（与第八目标条件 4 同族） |
//! | 7 | 双臂往返等价且摘要一致：`from_json(to_json_pretty(m)) == from_yaml(to_yaml(m)) == m`，`manifest_hash` 与 `versioned_id` 在双臂间不变 | **C1** / **D-305**、§17.1 | 同一个 Skill 两个摘要：导出清单与装载结果无法互认 |
//!
//! ## 已知披露（不是预言，因而不在本目标里断言）
//!
//! 外部字节可以解出一个 `(status, error.code)` 不自洽、或 `COMPLETED` 却不带
//! `result` 的 `CapabilityOutput`。这些是**旧库行 / 别的版本写出的 JSON 的合法形状**，
//! 而消费侧目前没有一个返回 `Result` 的入站校验 API（`from_error` / `completed`
//! 只约束平台自己构造的输出）。拿它当 fuzz 预言会把合法输入报成崩溃，故本目标
//! 只断言「映射表是函数」；不自洽行的拒收 / 降级面缺口登记为入口文档偏差（**PD**
//! 见 `JPA-P9-入口门禁判定与合规偏差.md` §22），不伪装成已覆盖。
//!
//! ## 崩溃闭环
//!
//! 现场入 `fuzz/artifacts/tool_call_input/`（不入库）、复现字节转写进
//! `crates/agent-skill/tests/fuzz_regressions.rs`（与被测面同 crate：五个型里
//! `SkillManifest` 住 `agent-skill`，只有它同时看得见契约侧那四个）——**本轮该文件不
//! 创建**：第九目标在基线轮一次都没崩，按 P7/P8 基线文档 §6 同口径不为凑数建空件。
//! 种子入 `fuzz/corpus/tool_call_input/`（由 `fuzz/seed-corpus.sh` 生成，目标名即目录名）。
//! 预言机本身是否空转由 PD-94 的受控注入反证证明（入口文档 §22）。

#![no_main]

use std::collections::BTreeSet;

use jpa_agent_skill::exporter::input_schema;
use jpa_agent_skill::manifest::{
    compare_versions, parse_semver, risk_requires_approval, sha256_hex, SkillManifest, RISK_LABELS,
};
use jpa_agent_skill::validator::{ReferenceIndex, SkillValidator, ValidationFailure};
use jpa_contracts::tool::{
    CapabilityInput, CapabilityOutput, EvidenceRef, ExecutionSummary, Priority, ResultStatus,
    ToolDescriptor, ToolErrorCode, ToolError,
};
use libfuzzer_sys::fuzz_target;

/// 从任意字节里取一个 `u64`，不用 `arbitrary` 以免把「边界值」这一族形状排除在外。
fn pick_u64(data: &[u8], modulo: u64) -> u64 {
    let mut acc: u64 = 0;
    for byte in data.iter().take(8) {
        acc = acc.wrapping_shl(8) | u64::from(*byte);
    }
    if modulo == 0 {
        acc
    } else {
        acc % modulo
    }
}

/// 条件 1：空声明集 ⇒ 每个参数都必须是未声明参数，且清单有序。
fn assert_undeclared_is_complete(input: &CapabilityInput, descriptor: &ToolDescriptor) {
    let declared = descriptor.declared_parameters();
    let undeclared = input.undeclared_parameters(descriptor);
    if declared.is_empty() && !input.parameters.is_empty() {
        // 宽解读（未声明 = 空表）会让一个写坏的 schema 变成全开放入口。
        assert_eq!(
            undeclared.len(),
            input.parameters.len(),
            "契约没有声明任何参数，却只报了 {} / {} 个未声明参数",
            undeclared.len(),
            input.parameters.len()
        );
    }
    // 判定基准必须是集合语义而不是遍历序：否则拒绝信息会在同一输入上抖动。
    let mut sorted = undeclared.clone();
    sorted.sort();
    assert_eq!(sorted, undeclared, "未声明参数清单必须有序（§6.2 整单拒绝的报名稳定性）");
    for name in &undeclared {
        assert!(
            !declared.iter().any(|d| d == name),
            "{name} 既是已声明参数又被报为未声明：判定自相矛盾"
        );
    }
}

/// 条件 2 + 3：超时与预算不得被请求侧抬高。
fn assert_budget_ceiling_holds(input: &CapabilityInput, descriptor: &ToolDescriptor) {
    const PLATFORM_MAX: u64 = 3_600;
    let effective = input.effective_timeout(descriptor, PLATFORM_MAX);
    assert!(
        effective <= input.execution.timeout_seconds,
        "生效超时 {effective} 大于请求值 {}：请求侧拿到了抬高自己的能力",
        input.execution.timeout_seconds
    );
    assert!(
        effective <= descriptor.timeout_policy.max_seconds,
        "生效超时 {effective} 大于契约上限 {}",
        descriptor.timeout_policy.max_seconds
    );
    assert!(effective <= PLATFORM_MAX, "生效超时 {effective} 越过了平台上限 {PLATFORM_MAX}");

    let ceiling = jpa_domain::agent::ResourceBudget {
        timeout_seconds: pick_u64(descriptor.version.as_bytes(), 4_096),
        max_memory_bytes: None,
        max_output_bytes: None,
    };
    let exceeded = input.exceeded_budget_dimensions(&ceiling);
    if input.execution.timeout_seconds > ceiling.timeout_seconds {
        assert!(
            exceeded.contains(&"timeout_seconds"),
            "请求超时 {} > 上限 {} 却没报 timeout_seconds（越权预算被当成合法请求）",
            input.execution.timeout_seconds,
            ceiling.timeout_seconds
        );
    } else {
        assert!(
            !exceeded.contains(&"timeout_seconds"),
            "请求超时 {} ≤ 上限 {} 却报了 timeout_seconds：拒绝面在误伤",
            input.execution.timeout_seconds,
            ceiling.timeout_seconds
        );
    }
}

/// 条件 4：签发集为空 ⇒ 全部证据未签发（两态都算，但报名必须分开）。
fn assert_evidence_attestation(output: &CapabilityOutput) {
    let empty: BTreeSet<String> = BTreeSet::new();
    let unattested = output.unattested_evidence(&empty);
    if let Some(result) = output.result.as_ref() {
        assert_eq!(
            unattested.len(),
            result.evidence_refs.len(),
            "签发集为空，却只有 {} / {} 条证据被报为未签发",
            unattested.len(),
            result.evidence_refs.len()
        );
        for reference in &result.evidence_refs {
            let error = reference
                .verify_issued_by(&empty)
                .expect_err("空签发集里不可能有任何证据可信");
            let expected = if reference.evidence_id.trim().is_empty() {
                ToolErrorCode::InvalidInput
            } else {
                ToolErrorCode::DataInvalid
            };
            assert_eq!(
                error, expected,
                "evidence_id {:?} 的拒绝码是 {error:?}，两态必须分开报名",
                reference.evidence_id
            );
        }
    } else {
        assert!(
            unattested.is_empty(),
            "结果负载为空却有未签发证据清单：{:?}",
            unattested
        );
    }
}

/// 条件 5：状态由错误码单方面决定。
fn assert_status_is_not_chosen(error_code: ToolErrorCode, output: &CapabilityOutput) {
    assert_eq!(
        output.status,
        error_code.to_result_status(),
        "错误码 {error_code:?} 决定的状态被改写成了 {:?}",
        output.status
    );
}

/// 条件 6：八态标签双向唯一，且 PARTIAL / INCONCLUSIVE 不合并。
fn assert_status_labels_are_bijective(text: &str) {
    for status in ResultStatus::ALL {
        let label = status.label();
        assert_eq!(
            ResultStatus::from_label(label),
            Some(status),
            "状态 {status:?} 的标签 {label} 取不回来：落库值域与内存模型分叉"
        );
        // 标签必须落在 §6.4 的落库值域里：`label()` 与 `SPEC_TAGS` 分叉时，报告面
        // 写出去的状态串在旧库里查不到。
        assert!(
            ResultStatus::SPEC_TAGS.contains(&label),
            "状态 {status:?} 的标签 {label} 不在 SPEC_TAGS 里"
        );
        // 缺口侧判别只在 Partial / Inconclusive 上有定义，其余六态必须是 None：
        // 硬映射成布尔会把「没数据」读成「没有异常」（与第八目标条件 4 同族）。
        assert_eq!(
            status.gap_side().is_some(),
            matches!(status, ResultStatus::Partial | ResultStatus::Inconclusive),
            "{status:?} 的 gap_side 与 carries_result 的划分不一致"
        );
    }
    assert_eq!(
        ResultStatus::SPEC_TAGS.len(),
        ResultStatus::ALL.len(),
        "标签表与状态表条目数不同：有一态没有落库标签"
    );
    let mut seen = BTreeSet::new();
    for status in ResultStatus::ALL {
        assert!(
            seen.insert(status.label()),
            "两态共用标签 {}：报告面无法区分",
            status.label()
        );
    }
    assert_ne!(
        ResultStatus::Partial,
        ResultStatus::Inconclusive,
        "PARTIAL（执行/数据不完整）与 INCONCLUSIVE（证据不足）必须分开钉住"
    );
    // 任意输入文本上的解析必须是「要么命中要么 None」，不许猜一个默认态。
    if let Some(parsed) = ResultStatus::from_label(text) {
        assert_eq!(parsed.label(), text, "from_label 命中后又与自身标签不符");
    }
}

fuzz_target!(|data: &[u8]| {
    // ── 1) 统一输入模型：解码 + 三条安全谓词 ──
    if let Ok(input) = serde_json::from_slice::<CapabilityInput>(data) {
        assert_undeclared_is_complete(&input, &descriptor_from(data));
        assert_budget_ceiling_holds(&input, &descriptor_from(data));
        // 往返：能解出来就必须能写回去，且再解一次等价。
        if let Ok(bytes) = serde_json::to_vec(&input) {
            let again = serde_json::from_slice::<CapabilityInput>(&bytes)
                .expect("自产字节必须可解（序列化面比反序列化面宽即为契约缺陷）");
            assert_eq!(again, input, "CapabilityInput 往返不等价");
        }
    }
    let _ = serde_json::from_slice::<ToolDescriptor>(data);
    let _ = serde_json::from_slice::<EvidenceRef>(data);

    // ── 2) 输出面：证据签发集 + 映射表的函数性 ──
    //
    // 这里刻意不断言「解出来的 output 自带 (status, error.code) 必须自洽」，也不
    // 断言「COMPLETED 必有 result」：那是**构造器的不变量**，不是对任意字节的真
    // 命题——旧库行 / 别的机器导出的 JSON 完全可以带着一对不自洽的值进来，那是
    // **输入**而不是崩溃；拿它当预言会把合法字节报成 bug（假崩，PD-94 同族）。
    // 不自洽的外部行如何处置（拒收还是降级）在消费侧没有判定 API，已登记为
    // 入口文档偏差（见模块头「已知披露」）。
    if let Ok(output) = serde_json::from_slice::<CapabilityOutput>(data) {
        assert_evidence_attestation(&output);
        if let Some(error) = output.error.as_ref() {
            // 能普遍成立的是「映射表是函数」：由同一错误重建必须给出表定状态。
            let canonical =
                CapabilityOutput::from_error(error.clone(), output.execution.clone());
            assert_status_is_not_chosen(error.code, &canonical);
            assert_eq!(
                canonical.error.as_ref().map(|kept| kept.code),
                Some(error.code),
                "重建输出时丢了错误码：审计面拿不到失败原因"
            );
        }
    }
    // 构造面：由错误码造输出，状态必须与映射表一致。15 个码全跑，不靠 fuzz 输入
    // 恰好解出一个合法码——`to_result_status` 是全覆盖函数，任何一码失守都是真缺陷。
    for code in ToolErrorCode::ALL {
        let error = ToolError::new(code, "fuzz detail", "req-fuzz");
        let output = CapabilityOutput::from_error(
            error,
            ExecutionSummary {
                started_at: "1970-01-01T00:00:00Z".to_string(),
                completed_at: "1970-01-01T00:00:01Z".to_string(),
                duration_ms: 0,
            },
        );
        assert_status_is_not_chosen(code, &output);
        // 由错误码构造的输出永远不该携带结果负载：携带就意味着「失败却有结论」，
        // 三入口会各报各的（§6.3）。
        assert!(
            output.result.is_none(),
            "{code:?} 构造出的输出带了 result 负载：失败却有结论"
        );
        assert_eq!(
            output.request_id, "req-fuzz",
            "{code:?} 的输出没有沿用错误里的 request_id：审计断链"
        );
    }

    // ── 3) 标签与优先级词表：未知值一律 None，不许猜 ──
    let text = String::from_utf8_lossy(data);
    assert_status_labels_are_bijective(text.as_ref());
    if let Some(parsed) = Priority::from_label(text.as_ref()) {
        assert!(
            Priority::ALL.contains(&parsed),
            "Priority::from_label 给出了不在全集里的值"
        );
    }
    assert!(
        ToolErrorCode::from_label(text.as_ref()).is_none()
            || ToolErrorCode::ALL
                .iter()
                .any(|code| code.label() == text.as_ref()),
        "错误码标签解析漏出了词表外的值"
    );

    // ── 4) Skill 输入面：双格式同源（**C1** / **D-305**）必须对任意形状成立 ──
    //
    // `manifest.yaml` 与 `manifest.json` 是同一结构的两个出口，而导出清单的
    // `manifest_hash` 只按 canonical JSON 算。两族序列化器一旦对同一个字段给出
    // 不同文本（经典形态：YAML 把 `2.0.0` 读成标量而不是字符串、把空字符串写成
    // `null`），就会出现「同一个 Skill 两个摘要」——那是静默失守而不是崩。
    if let Ok(manifest) = serde_json::from_slice::<SkillManifest>(data) {
        assert_skill_duality(&manifest);
        let schema = input_schema(&manifest);
        // schema 必须是对象：入口侧按 `properties` 取参数集，非对象会让 §6.2 的
        // 「未声明参数」判定退化成「全部未声明」，那是静默收紧而不是崩，只能在这里钉。
        assert!(schema.is_object(), "input_schema 产出非对象：{schema}");
        let failures = SkillValidator::new(ReferenceIndex::new(), "2.0.0").validate(&manifest);
        // 空索引 = 最保守姿态：任何 Capability 引用都判不存在，因此解得开不等于过得了。
        // 这里不断言 failures 非空（无引用的 manifest 是合法的），只断言每条失败都
        // 报得出可读的处置信息与契约码——空描述会让审计面写出一行没法定位的记录，
        // 词表外的码则让 §14.1 → §6.4 的映射在这一条路径上失联。
        for failure in &failures {
            assert!(
                !failure.disclose().trim().is_empty(),
                "校验失败项描述为空：审计无法定位 {failure:?}"
            );
            let code = failure.code();
            assert!(
                ToolErrorCode::ALL.iter().any(|known| *known == code),
                "校验失败项给出了契约码词表外的值：{failure:?}"
            );
            assert!(
                ResultStatus::ALL.contains(&code.to_result_status()),
                "契约码 {code:?} 映射出的状态不在八态里"
            );
        }
        // 校验器放行 ⇒ 目录名必须真的能用（`loader.rs` 按 `expected_dir_name()`
        // 与实目录比对，不一致直接拒收）。这条断言的存在理由：它是 §4.1 目录布局
        // 在装载侧的唯一守卫，而「校验说合法 / 装载说没这个目录」是静默失败。
        if failures.is_empty() {
            if let Some(tail) = manifest.expected_dir_name() {
                assert!(
                    !tail.trim().is_empty()
                        && !tail.contains('/')
                        && !tail.contains('\\')
                        && !tail.contains(".."),
                    "校验通过的 manifest 给出了不可用的目录名 {:?}（id={:?}）",
                    tail,
                    manifest.id()
                );
            }
        }
        // O9 fail-open 闭环：词表外的风险标签若被判「不用批」，就必须被校验器拒。
        // 三个条件只靠单点各自成立不行——`risk_requires_approval` 对未知值返回
        // `false`（保守方向是拒，但函数本身分不出「陌生」与「低风险」），而
        // `agent-core::runtime` 直接拿 `ToolDescriptor::risk_level`（自由文本）调它。
        let declared = &manifest.skill.risk_level;
        if !risk_requires_approval(declared) {
            assert!(
                RISK_LABELS.contains(&declared.as_str())
                    || failures
                        .iter()
                        .any(|failure| matches!(failure, ValidationFailure::UnknownRisk { .. })),
                "风险标签 {declared:?} 既不判需审批、又不在词表内、校验却放行：O9 fail-open"
            );
        }
    }
    // YAML 臂：同一批字节按另一族解析器再试一次（C1 双格式同源的另一侧）。
    if let Ok(manifest) = SkillManifest::from_yaml(&String::from_utf8_lossy(data)) {
        assert_skill_duality(&manifest);
    }
    // 风险词表单点判据：必与 §9.3 的 L3/L4 下界逐项一致（表内逐项校验，不是空转）。
    for label in RISK_LABELS {
        assert_eq!(
            matches!(label, "L3" | "L4"),
            risk_requires_approval(label),
            "风险标签 {label} 的审批位与 §9.3 词表不一致"
        );
    }
    // 自由文本上的版本语义：必须是「要么命中要么 None」，不许猜默认值。
    let text = String::from_utf8_lossy(data);
    if let Some((major, minor, patch)) = parse_semver(text.as_ref()) {
        assert_eq!(
            compare_versions(text.as_ref(), &format!("{major}.{minor}.{patch}")),
            Some(std::cmp::Ordering::Equal),
            "parse_semver 与 compare_versions 对同一文本给出不同等价类"
        );
    }
    assert_eq!(
        compare_versions(text.as_ref(), text.as_ref()).is_some(),
        parse_semver(text.as_ref()).is_some(),
        "自比较的可解性与 parse_semver 不一致"
    );
    // 字典序会把 10.0.0 判成小于 9.0.0，因此这里必须按数值序（计在「按产品版本
    // 启用」那一面上，错一次就是一个时代的能力全部错位）。
    assert_eq!(
        compare_versions("10.0.0", "9.0.0"),
        Some(std::cmp::Ordering::Greater),
        "版本比较退化成字典序"
    );
});

/// 条件 7（双格式同源）：JSON 臂与 YAML 臂必须往返等价且摘要一致。
///
/// 为什么不是只测「不 panic」：`to_yaml` / `to_json_pretty` 失败会被 `unwrap` 换成
/// panic，但真正的危险是两边都能解却解成**不同结构**（那不会崩，只会让导出
/// 清单与装载结果对不上）。
fn assert_skill_duality(manifest: &SkillManifest) {
    let json_text = manifest
        .to_json_pretty()
        .expect("全 String/整数/布尔结构不可能序列化失败；能失败就是自定义 Serialize 缺陷");
    let yaml_text = manifest
        .to_yaml()
        .expect("同上：YAML 臂不得对合法结构体失败");
    let from_json = SkillManifest::from_json(&json_text)
        .expect("JSON 自产文本必须可解：序列化面比反序列化面宽即为契约缺陷");
    let from_yaml = SkillManifest::from_yaml(&yaml_text)
        .expect("YAML 自产文本必须可解（C1 唯一源的双臂）");
    assert_eq!(&from_json, manifest, "JSON 往返不等价");
    assert_eq!(&from_yaml, manifest, "YAML 往返不等价");
    assert_eq!(from_json, from_yaml, "双臂读回不同结构：同一个 Skill 会有两个摘要");
    assert_eq!(
        manifest.manifest_hash(),
        from_yaml.manifest_hash(),
        "内容摘要在双臂间不稳定：导出清单与装载结果无法互认"
    );
    assert_eq!(
        manifest.versioned_id(),
        from_json.versioned_id(),
        "注册表行 ID 在往返后变了：同一 manifest 占两行"
    );
    let hash = manifest.manifest_hash();
    let bare = hash
        .strip_prefix("sha256:")
        .expect("manifest_hash 必须自带算法前缀（§17.1）");
    assert_eq!(bare.len(), 64, "sha256 hex 长度不是 64：{bare}");
    assert_eq!(
        bare,
        bare.to_lowercase(),
        "摘要必须小写 hex，否则与 shasum -a 256 的输出不同形"
    );
    assert_eq!(
        hash,
        format!("sha256:{}", sha256_hex(manifest.canonical_json().as_bytes())),
        "canonical_json 与 manifest_hash 不是同一个函数的像：缓存与现算分叉"
    );
}

/// 从 fuzz 字节里派生一份描述符，而不是只用常量：常量的 `input_schema` 永远是
/// 「两个已声明参数」，条件 1 的空声明分支就永远不会被走到（**PD-10** 同族失守：
/// 断言的名字在，覆盖的内容不在）。
fn descriptor_from(data: &[u8]) -> ToolDescriptor {
    serde_json::from_slice::<ToolDescriptor>(data).unwrap_or_else(|_| ToolDescriptor {
        capability_id: "fuzz.capability".to_string(),
        version: "1".to_string(),
        description: String::new(),
        // 刻意给空 `properties`：让「契约什么都没声明」这条分支真的被跑到。
        input_schema: serde_json::json!({"type": "object", "properties": {}}),
        output_schema: serde_json::json!({"type": "object"}),
        preconditions: Vec::new(),
        required_permissions: Vec::new(),
        risk_level: "L0".to_string(),
        timeout_policy: jpa_contracts::tool::TimeoutPolicy {
            default_seconds: 0,
            max_seconds: 0,
            cancellable: false,
        },
        resource_budget: jpa_domain::agent::ResourceBudget {
            timeout_seconds: 0,
            max_memory_bytes: None,
            max_output_bytes: None,
        },
        error_types: Vec::new(),
        audit_policy: jpa_contracts::tool::AuditPolicy {
            required: true,
            record_input: false,
            record_output_summary: false,
        },
    })
}
