//! 第 9 个 fuzz 目标 `tool_call_input` 的**入库种子可解码性**校验（P9 计划 §Stage 9、
//! 裁定 **C7**、入口文档 **D-346**）。
//!
//! ## 为什么这道测试必须存在
//!
//! 与 **D-264**（第 8 目标）完全同形，但风险更高：本目标的输入是**契约结构体**，
//! `CapabilityInput` / `ToolDescriptor` / `CapabilityOutput` 的字段全无
//! `#[serde(default)]`——少写一个键就整份判错。于是「种子写错了」的表现不是测试红，
//! 而是**门禁绿**：`20-fuzz-smoke` 只断言「语料目录存在 + 跑满时限不崩」，一条键名拼错
//! 的种子照样给绿灯，而七道预言（未声明参数、预算上限、证据签发、状态映射、双臂同源……）
//! 一条也没被跑到。这正是 **PD-10** 族「断言的名字在，覆盖的内容不在」在 fuzz 侧的形态，
//! 而本目标有 **24** 条人工构造的种子，比任何前例都更容易犯这个错。
//!
//! ## 为什么落在 `agent-skill` 而不是 `contracts`
//!
//! 被测面横跨两个 crate：契约模型住 `jpa-contracts::tool`，manifest 双臂住
//! `jpa-agent-skill::manifest`。依赖方向是 `agent-skill → contracts`（**C2** 分层），
//! 所以只有本 crate 能同时看见这五个型；把它放进 `contracts` 会需要反向依赖。
//! 这一点与 fuzz 清单只绑这两个 crate 是同一个理由。
//!
//! ## 断言是**双向**的
//!
//! 每条种子的「被哪几个型接住」都是逐一列出的期望集，实测必须**相等**：
//! 多一条 = 种子形状漂了（本来该解开的解不开了）；少一条 = 我们以为拒掉了却没拒
//! （陌生标签回绕成首个 variant 那一类）。不接受「至少一个」这种弱口径。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use jpa_agent_skill::manifest::SkillManifest;
use jpa_agent_skill::validator::{ReferenceIndex, SkillValidator, ValidationFailure};
use jpa_contracts::tool::{CapabilityInput, CapabilityOutput, EvidenceRef, ToolDescriptor};

/// 目标文件对同一份字节依次试解的五个型（`fuzz/fuzz_targets/tool_call_input.rs`）。
const DECLARED_TYPES: [&str; 5] = [
    "CapabilityInput",
    "ToolDescriptor",
    "EvidenceRef",
    "CapabilityOutput",
    "SkillManifest",
];

/// `-max_len=65536`：越界的种子会被 libFuzzer 直接丢弃，语料等于空。
const MAX_SEED_BYTES: u64 = 65_536;

/// 逐条种子的**期望接受集**：种子名 → 应当接住它的型（顺序无关）。
///
/// 空集就是下面的 [`ACCEPTS_NOTHING`]，两处都不许漏登记（未登记的种子直接判失败）。
const ACCEPTS_SOMETHING: &[(&str, &[&str])] = &[
    ("01-input-minimal.json", &["CapabilityInput"]),
    (
        "02-input-undeclared-and-odd-keys.json",
        &["CapabilityInput"],
    ),
    ("03-input-timeout-u64max.json", &["CapabilityInput"]),
    ("05-descriptor-full.json", &["ToolDescriptor"]),
    ("06-descriptor-empty-properties.json", &["ToolDescriptor"]),
    (
        "07-descriptor-properties-as-array.json",
        &["ToolDescriptor"],
    ),
    ("08-descriptor-schema-is-string.json", &["ToolDescriptor"]),
    ("10-output-completed-evidence.json", &["CapabilityOutput"]),
    ("11-output-blank-evidence-id.json", &["CapabilityOutput"]),
    ("12-output-error-timeout.json", &["CapabilityOutput"]),
    (
        "13-output-inconsistent-legacy-row.json",
        &["CapabilityOutput"],
    ),
    ("14-manifest-frozen-gc.json", &["SkillManifest"]),
    ("16-manifest-adversarial.json", &["SkillManifest"]),
    ("17-manifest-string-edge-cases.json", &["SkillManifest"]),
    ("23-evidence-ref-alone.json", &["EvidenceRef"]),
];

/// 逐条**五个型全部必须拒**的种子，以及拒它的理由（写成注释而不是白名单字符串，
/// 是为了让「本该拒却没拒」与「种子形状漂了」这两种失守都落进同一条集合相等断言）。
const ACCEPTS_NOTHING: [(&str, &str); 9] = [
    (
        "00-empty.json",
        "0 字节：任何结构型都必须报错而不是造默认对象（§6.2 六段一段不缺）",
    ),
    (
        "04-input-unknown-priority-tag.json",
        "优先级陌生标签 URGENT：判定类枚举不带 `serde(other)`，必须整份报错而不是回绕成首个 variant",
    ),
    (
        "09-descriptor-deep-200.json",
        "input_schema 嵌套 201 层 > serde_json 递归上限 128：必须报错而不是栈溢出",
    ),
    (
        "15-manifest-frozen-gc.yaml",
        "YAML 载体：五个型的 JSON 臂全部拒收，它由种子层的双臂用例按 YAML 臂单列验证",
    ),
    ("18-null-document.json", "裸 null：顶层非对象"),
    ("19-array-document.json", "裸数组：顶层非对象"),
    (
        "20-foreign-jfr-head.json",
        "JFR 二进制头：非法 UTF-8 + 无结构，误识别面（宁可判不识别也不误标）",
    ),
    (
        "21-foreign-gc-log.json",
        "GC log 文本：文本载体但不是 JSON",
    ),
    (
        "22-prng-4k.bin",
        "4 KiB 伪随机字节：为四个结构臂提供最大范围的非法输入",
    ),
];

/// 仓库根：`CARGO_MANIFEST_DIR` 是 `crates/agent-skill`，弹出两级。
///
/// 一律从 manifest 目录算而不是从 cwd——门禁与 `cargo test` 的调用目录不同，按 cwd
/// 找语料会出现「一个环境绿、另一个环境红」（**D-304** 纪律）。
fn repo_root() -> PathBuf {
    let mut path = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    path.pop();
    path.pop();
    path
}

fn corpus_dir() -> PathBuf {
    repo_root()
        .join("fuzz")
        .join("corpus")
        .join("tool_call_input")
}

fn read_seed(name: &str) -> Vec<u8> {
    let path = corpus_dir().join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("读不到种子 {}（{error}）", path.display()))
}

/// 这份字节实际被哪几个型接住（与目标文件里的试解顺序一致）。
fn accepted_types(bytes: &[u8]) -> BTreeSet<&'static str> {
    let mut accepted = BTreeSet::new();
    if serde_json::from_slice::<CapabilityInput>(bytes).is_ok() {
        accepted.insert("CapabilityInput");
    }
    if serde_json::from_slice::<ToolDescriptor>(bytes).is_ok() {
        accepted.insert("ToolDescriptor");
    }
    if serde_json::from_slice::<EvidenceRef>(bytes).is_ok() {
        accepted.insert("EvidenceRef");
    }
    if serde_json::from_slice::<CapabilityOutput>(bytes).is_ok() {
        accepted.insert("CapabilityOutput");
    }
    if serde_json::from_slice::<SkillManifest>(bytes).is_ok() {
        accepted.insert("SkillManifest");
    }
    accepted
}

/// 目录里的全部种子名（不含 `README.txt`——语料说明放在上一层，正是为了不被喂进解析器）。
fn seed_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(corpus_dir())
        .unwrap_or_else(|error| panic!("语料目录不可读（{error}）：先跑 fuzz/seed-corpus.sh"))
        .map(|entry| {
            entry
                .expect("目录项可读")
                .file_name()
                .to_string_lossy()
                .to_string()
        })
        .filter(|name| name != "README.txt")
        .collect();
    names.sort();
    names
}

#[test]
fn wp_p9_009_json_seeds_are_readable_by_exactly_the_declared_types() {
    let mut expected: BTreeSet<String> = BTreeSet::new();
    for (seed, types) in ACCEPTS_SOMETHING {
        assert!(
            !types.is_empty(),
            "{seed} 的空期望集应当写进 ACCEPTS_NOTHING，两处不许混淆"
        );
        for ty in types.iter() {
            assert!(
                DECLARED_TYPES.contains(ty),
                "{seed} 声明了一个不在试解清单里的型：{ty}"
            );
        }
        let first_time = expected.insert((*seed).to_string());
        assert!(first_time, "{seed} 在期望集里出现了两次");
    }
    for (seed, reason) in ACCEPTS_NOTHING {
        assert!(
            !reason.is_empty(),
            "{seed} 列在拒收清单里却没写拒的理由（评审者无法判断这条还成不成立）"
        );
        let first_time = expected.insert((*seed).to_string());
        assert!(first_time, "{seed} 同时出现在两张清单里");
    }

    let on_disk: BTreeSet<String> = seed_names().into_iter().collect();
    assert_eq!(
        on_disk, expected,
        "种子清单与验证脚本不一致：上为目录实测，下为本文件期望"
    );

    for (seed, types) in ACCEPTS_SOMETHING {
        let actual = accepted_types(&read_seed(seed));
        let want: BTreeSet<&str> = types.iter().copied().collect();
        assert_eq!(
            actual, want,
            "{seed} 的接受集与期望不符：期望 {want:?}，实测 {actual:?}"
        );
    }
    for (seed, reason) in ACCEPTS_NOTHING {
        let actual = accepted_types(&read_seed(seed));
        assert!(
            actual.is_empty(),
            "{seed} 本应五个型全拒（要拒的是：{reason}），实测却被接住了：{actual:?}"
        );
    }
}

#[test]
fn wp_p9_009_seeds_are_present_and_within_max_len() {
    let names = seed_names();
    assert!(
        names.len() >= 20,
        "种子只有 {} 条：七道预言里条件 1（空声明 / 非空声明成对）与条件 7（双臂）\
         都要求成对种子，少于 20 条意味着有一族被删了",
        names.len()
    );
    for name in &names {
        let bytes = read_seed(name);
        assert!(
            (bytes.len() as u64) <= MAX_SEED_BYTES,
            "{name} 有 {} 字节 > -max_len={MAX_SEED_BYTES}，会被 libFuzzer 丢弃",
            bytes.len()
        );
    }
    // 同一目标内不许有逐字节相同的种子（libFuzzer 会去重，报告里的条数就成了虚数）。
    // 这里按**整份字节**比对而不是前缀：01~04 四条种子的开头就是 `"{\"request_"`，
    // 拿前 8 字节当指纹会把合法的不同种子误报成重复（本函数的第一版就是这么错的）。
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    for name in &names {
        let bytes = read_seed(name);
        if bytes.is_empty() {
            // 0 字节种子单独放行：它是各目标共有的最短输入。
            continue;
        }
        assert!(seen.insert(bytes.clone()), "{name} 与另一条种子逐字节相同");
    }
}

/// 冻结集的 manifest 双臂必须解成**同一个结构**，且各自往返稳定（**C1** / **D-305**）。
///
/// 这条是条件 7 在**种子层**的对应物：fuzz 臂只在「libFuzzer 恰好变异出这份字节」时
/// 才测到它，而 14/15 是入库的真件——本用例保证「已交付的那对文件」本身满足同源，
/// 不依赖随机性。
fn the_frozen_manifest_pair_is_one_structure() -> (SkillManifest, SkillManifest) {
    let json_bytes = read_seed("14-manifest-frozen-gc.json");
    let yaml_bytes = read_seed("15-manifest-frozen-gc.yaml");
    let from_json: SkillManifest =
        serde_json::from_slice(&json_bytes).expect("14 号种子必须解得开（见本文件的接受集断言）");
    let yaml_text = String::from_utf8(yaml_bytes).expect("冻结集 YAML 必须是合法 UTF-8");
    let from_yaml = SkillManifest::from_yaml(&yaml_text)
        .expect("15 号种子必须按 YAML 臂解得开：C1 说 manifest.yaml 是唯一源");
    (from_json, from_yaml)
}

#[test]
fn wp_p9_009_the_frozen_manifest_pair_decodes_to_one_structure() {
    let (from_json, from_yaml) = the_frozen_manifest_pair_is_one_structure();
    assert_eq!(
        from_json, from_yaml,
        "同一 Skill 的 JSON 臂与 YAML 臂解出不同结构：导出清单与装载结果会有两个摘要"
    );
    assert_eq!(
        from_json.manifest_hash(),
        from_yaml.manifest_hash(),
        "内容摘要在双臂间不一致"
    );
    // 双臂各自往返：序列化→反序列化必须回到原结构，且摘要不变。
    let json_text = from_json.to_json_pretty().expect("JSON 序列化不得失败");
    let yaml_text = from_yaml.to_yaml().expect("YAML 序列化不得失败");
    let again_json = SkillManifest::from_json(&json_text).expect("JSON 自产文本必须可解");
    let again_yaml = SkillManifest::from_yaml(&yaml_text).expect("YAML 自产文本必须可解");
    assert_eq!(again_json, from_json, "JSON 往返不等价");
    assert_eq!(again_yaml, from_yaml, "YAML 往返不等价");
    assert_eq!(
        again_yaml.canonical_json(),
        from_json.canonical_json(),
        "YAML 走一圈后 canonical JSON 变了：sha256 清单与入库行会对不上"
    );
    // `canonical_json()` 就是 `to_json_pretty()`，而 14 号种子正是这份文本：
    // 三者相等才说明「存的那份」和「算摘要的那份」是同一份字节。
    assert_eq!(
        from_json.canonical_json().as_bytes(),
        read_seed("14-manifest-frozen-gc.json").as_slice(),
        "冻结集里的 JSON 与 canonical_json 不是同一份字节"
    );
}

/// 恶意/写坏的 manifest：解得开（结构合法）≠ 过得了校验（语义合法）。
#[test]
fn wp_p9_009_adversarial_manifest_decodes_but_is_rejected_by_the_validator() {
    let bytes = read_seed("16-manifest-adversarial.json");
    let manifest: SkillManifest =
        serde_json::from_slice(&bytes).expect("16 号种子结构上必须合法，否则拒的是语法而不是语义");
    let failures = SkillValidator::new(ReferenceIndex::new(), "2.0.0").validate(&manifest);
    let kinds: BTreeSet<String> = failures
        .iter()
        .map(|failure| {
            format!("{failure:?}")
                .split(['{', '('])
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .collect();
    // **期望集是穷举而不是「至少包含」**：多一条 = 校验器在合法字段上误伤，
    // 少一条 = 某个越权面无人守（O9/O10 的失败恰好是「少一条」）。
    let want: BTreeSet<String> = [
        "EmptyName",
        "EmptyDescription",
        "BadVersion",
        "BadMinVersion",
        "UnknownCategory",
        "UnknownRisk",
        "BlankCapability",
        "UnknownCapability",
        "UnknownPermission",
        "BlankInputType",
        "DuplicateInput",
        "BlankOutputName",
        "UnknownMode",
        "ZeroTimeout",
        "ZeroMemory",
        "ZeroCpu",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(
        kinds, want,
        "16 号种子的校验失败集与期望不符（上为实测，下为期望）"
    );
    // 两个「没报」同样是结论：id 恰好等于前缀本身不触 EmptyId / IdPathComponent
    // （它靠装载侧的目录名比对拒收，见下一条用例）。
    assert!(
        !kinds.contains("EmptyId") && !kinds.contains("IdPathComponent"),
        "id = \"jpa.\" 被判成空 ID 或路径注入：与装载侧的拒收方式不一致"
    );
    // 实测披露：§4.2 的说法是「三段语义版本」，而 `parse_semver` 对缺位补零（所以上面
    // 用的是 `1..0` 而不是 `1.0` 才能触发 BadVersion）。这条差异登记为入口文档偏差。
    assert!(
        jpa_agent_skill::manifest::parse_semver("1.0").is_some(),
        "parse_semver 的缺位补零行为变了，本文件关于 BadVersion 触发条件的说明需同步"
    );
    // O9 fail-open 闭环在种子层的对应物：词表外的风险标签被判「不用批」时，
    // 必须能在本条路径上被抓出来（`risk_requires_approval("L9") == false`）。
    let declared = &manifest.skill.risk_level;
    assert!(
        !jpa_agent_skill::manifest::risk_requires_approval(declared),
        "L9 被判成需要审批说明词表本身变了，本用例的前提不成立"
    );
    assert!(
        failures
            .iter()
            .any(|failure| matches!(failure, ValidationFailure::UnknownRisk { .. })),
        "词表外风险标签既不判需审批、又不被校验器拒：O9 fail-open"
    );
    // 每条失败都得报得出可读信息与契约码（空描述会让审计面写出一行没法定位的记录）。
    for failure in &failures {
        assert!(
            !failure.disclose().trim().is_empty(),
            "{failure:?} 的披露为空"
        );
    }
}

/// 校验器放行的 manifest 必须给出**可用的目录名**（§4.1，装载侧唯一守卫）。
#[test]
fn wp_p9_009_valid_manifests_have_a_usable_directory_name() {
    let (frozen, _) = the_frozen_manifest_pair_is_one_structure();
    // 冻结集引用的 Capability 就是 `analysis.gc`：`ReferenceIndex` 为空时它必被报
    // UnknownCapability（最保守姿态），所以「原样过校验」必须把真注册表喂进去。
    let references = ReferenceIndex::new().with_capabilities(["analysis.gc"]);
    let failures = SkillValidator::new(references, "2.0.0").validate(&frozen);
    assert!(
        failures.is_empty(),
        "冻结集必须原样过校验，实测：{failures:?}"
    );
    let tail = frozen.expected_dir_name().expect("冻结集 ID 带 jpa. 前缀");
    assert!(
        !tail.trim().is_empty()
            && !tail.contains('/')
            && !tail.contains('\\')
            && !tail.contains(".."),
        "校验通过的 manifest 给出了不可用的目录名 {tail:?}"
    );
    assert_eq!(
        tail, "gc-analysis",
        "目录名与 §4.1 的 skills/<目录名>/ 布局不符"
    );
    // 反证：ID 恰好等于前缀本身（16 号种子）时目录名是空串——装载侧会拒收，
    // 所以它必须留在「校验不过」那一侧，不能被当成合法 Skill。
    let adversarial: SkillManifest =
        serde_json::from_slice(&read_seed("16-manifest-adversarial.json")).expect("结构合法");
    assert_eq!(
        adversarial.expected_dir_name(),
        Some(""),
        "id == \"jpa.\" 时目录名必须是空串，本用例的反证前提才成立"
    );
    assert!(
        !SkillValidator::new(ReferenceIndex::new(), "2.0.0")
            .validate(&adversarial)
            .is_empty(),
        "空目录名的 manifest 被判成了合法：§4.1 布局在装载侧失守"
    );
}

/// 条件 1 的两个方向都必须有种子真的走到（而不是「清单里有个名字」）。
#[test]
fn wp_p9_009_declared_and_undeclared_seeds_reach_the_predicate() {
    let descriptor: ToolDescriptor =
        serde_json::from_slice(&read_seed("05-descriptor-full.json")).expect("05 必须解得开");
    assert_eq!(
        descriptor.declared_parameters(),
        vec!["duration".to_string(), "top_n".to_string()],
        "05 号种子的已声明集必须是有序两项（条件 1 的「已声明」侧）"
    );

    let minimal: CapabilityInput =
        serde_json::from_slice(&read_seed("01-input-minimal.json")).expect("01 必须解得开");
    assert!(
        minimal.undeclared_parameters(&descriptor).is_empty(),
        "01 只传了已声明的 top_n，却被报有未声明参数"
    );

    let odd: CapabilityInput =
        serde_json::from_slice(&read_seed("02-input-undeclared-and-odd-keys.json"))
            .expect("02 必须解得开");
    let undeclared = odd.undeclared_parameters(&descriptor);
    assert_eq!(
        undeclared.len(),
        5,
        "02 号种子共 6 个参数、top_n 是已声明的，应当报 5 个未声明，实测：{undeclared:?}"
    );
    let mut sorted = undeclared.clone();
    sorted.sort();
    assert_eq!(
        sorted, undeclared,
        "未声明清单必须有序（整单拒绝的报名稳定性）"
    );

    // 空声明侧：把描述符换成 06（properties 为空对象）后，01 的那一个参数也必须被报。
    let empty_schema: ToolDescriptor =
        serde_json::from_slice(&read_seed("06-descriptor-empty-properties.json"))
            .expect("06 必须解得开");
    assert!(
        empty_schema.declared_parameters().is_empty(),
        "06 号种子的 properties 必须是空表"
    );
    assert_eq!(
        minimal.undeclared_parameters(&empty_schema).len(),
        minimal.parameters.len(),
        "契约什么都没声明却只报了一部分：一个写坏的 input_schema 会变成全开放入口"
    );

    // 条件 2/3：u64 上界请求在契约上限 300 / 平台上限 3600 之下必须各自被夹住并报名。
    let huge: CapabilityInput =
        serde_json::from_slice(&read_seed("03-input-timeout-u64max.json")).expect("03 必须解得开");
    assert_eq!(
        huge.effective_timeout(&descriptor, 3_600),
        300,
        "u64::MAX 的请求没有被夹到契约上限 300"
    );
    let ceiling = jpa_domain::agent::ResourceBudget {
        timeout_seconds: 300,
        max_memory_bytes: None,
        max_output_bytes: None,
    };
    assert_eq!(
        huge.exceeded_budget_dimensions(&ceiling),
        vec!["timeout_seconds"],
        "越权预算必须逐项报名"
    );
    assert!(
        minimal.exceeded_budget_dimensions(&ceiling).is_empty(),
        "请求 30 ≤ 上限 300 却被报越权：拒绝面在误伤"
    );

    // 条件 4：空签发集下 11 号种子的两条证据都必须被报，且两态分开。
    let output: CapabilityOutput =
        serde_json::from_slice(&read_seed("11-output-blank-evidence-id.json"))
            .expect("11 必须解得开");
    let issued = BTreeSet::new();
    let unattested = output.unattested_evidence(&issued);
    let result = output.result.as_ref().expect("11 带结果负载");
    assert_eq!(
        unattested.len(),
        result.evidence_refs.len(),
        "签发集为空却只报了一部分证据"
    );
    for reference in &result.evidence_refs {
        let error = reference
            .verify_issued_by(&issued)
            .expect_err("空签发集里不可能有任何证据可信");
        let expected = if reference.evidence_id.trim().is_empty() {
            jpa_contracts::tool::ToolErrorCode::InvalidInput
        } else {
            jpa_contracts::tool::ToolErrorCode::DataInvalid
        };
        assert_eq!(
            error, expected,
            "evidence_id {:?} 的两态报名分叉",
            reference.evidence_id
        );
    }
}

/// 语料目录名与 fuzz 目标一一对应，且目标数恰为 9（与门禁 `run_fuzz_smoke()` 的
/// 集合相等断言同口径，但那条只在 `--fuzz` 臂跑，本条在无 nightly 的机器上也能挡）。
#[test]
fn wp_p9_009_corpus_directories_match_the_fuzz_targets() {
    let targets: BTreeSet<String> = repo_root()
        .join("fuzz")
        .join("fuzz_targets")
        .read_dir()
        .expect("fuzz 目标目录必须存在")
        .filter_map(|entry| {
            let name = entry
                .expect("目录项可读")
                .file_name()
                .to_string_lossy()
                .to_string();
            name.strip_suffix(".rs").map(|stem| stem.to_string())
        })
        .collect();
    let corpora: BTreeSet<String> = repo_root()
        .join("fuzz/corpus")
        .read_dir()
        .expect("语料根目录必须存在")
        .filter_map(|entry| {
            let path = entry.expect("目录项可读").path();
            if !path.is_dir() {
                return None;
            }
            Some(path.file_name()?.to_string_lossy().to_string())
        })
        .collect();
    assert_eq!(
        targets, corpora,
        "fuzz 目标与入库语料目录不一致（上为清单，下为目录实测）"
    );
    assert_eq!(
        targets.len(),
        9,
        "P9 之后应当恰有 9 个 fuzz 目标，实测：{targets:?}"
    );
    assert!(targets.contains("tool_call_input"), "第 9 目标未落盘");
}
