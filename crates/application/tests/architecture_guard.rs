//! DoD4 证据（JPA-09-003 §5.3 禁止边、JPA-09-002 §5 DoD4）：架构守护。
//!
//! 用 `cargo metadata` 读**真实依赖图**而不是读源文件文本：
//! 文本 grep 会被 `#[cfg]`、别名导入、间接 re-export 绕过，依赖图不会说谎。
//!
//! 守护内容：
//! 1. P1 九个 + P2 四个 + P3 四个 + P4 四个 + P5 三个 parser/analysis/visualization
//!    Crate 齐备，且成员集合与名单**逐字相同**（多一个少一个都算违例，包名符合 JPA-09-003 §4）；
//! 2. §5.3 的禁止边逐条断言（domain 不得碰 rusqlite/egui/clap；
//!    application 不得碰 clap/eframe；任何非入口 Crate 不得依赖入口 Crate）；
//! 3. P2 基础设施层（storage / data-format / data-access / query）不得向上引用
//!    Application 与入口，且层内方向只能是 解析/存储 → 访问 → 查询；
//! 4. 全图无环（含 dev-dependency 的环一并列出，便于区分「实现环」与「测试互引」）；
//! 5. 领域对象确实有一条落库通道（正向依赖 + 映射实现数量），且该通道只住在
//!    `data-access` 一处——`storage` / `data-format` 连 `jpa-domain` 都不许声明。
//! 6. P3（计划 §5）：四个 parser Crate 的层内方向——`parser-core` 不认得任何具体
//!    解析器（否则内置清单会形成循环，cargo 直接拒绝）、兄弟解析器互不可见、
//!    parser 层不认得 `storage`（解析器只交批次）、`analysis-*` 不认得入口（预置）、
//!    除门面外任何 crate 不得直接依赖 `parser-*`（WP-P3-003 后自研解码只经门面露出）。
//! 7. P5（计划 §Stage 1 / 裁定 §7、风险表「GC 与内存跨域建边」）：四个 analysis
//!    Crate 互不可见、也不得碰 `parser-*`——跨域共享只能以 `domain` 对象为参数。
//! 8. P6（计划 §Stage 1 第 5 条、§Stage 2 落库与「单一数据契约」）：`EntityMapping`
//!    实现数 20 → 23，且分文件必须真的被计入（漏读 `lock.rs` 会让计数守护当场
//!    判红而不是静默放行）；外加一条 §风险表 R-61 的降级手段——「架构守护外加
//!    一条 domain 内 grep 断言防漂移」，钉住关联置信度/verdict 只有一套词汇表。
//! 9. P7（计划 §Stage 1 第 1~6 条）：成员 28 → 35（六个 collector/diagnostics rlib +
//!    一个 cdylib agent）、collector 族不得碰下游层与具体解析器、`collector-*` 五兄弟
//!    互不可见、`diagnostics` 只认 `jpa-collector-core`、`jpa-agent-jvmti` 不得出现在
//!    任何 rlib 的依赖图里。
//! 10. P8（计划 §Stage 1 第 1~2 条、入口文档 **C2**）：成员 35 → **37**（
//!     `analysis-anomaly` + `analysis-root-cause`），并把两个新包一起挂进
//!     `analysis_crates_do_not_reach_each_other_or_the_parser_layer` 的遍历列表 ——
//!     根因引擎的输入恰好是异常引擎的输出，这是 §5.3 禁令第一次真的会被人
//!     「顺手 `use` 一下」绕过；跨域数据因此全部走 `domain::anomaly` / `domain::fingerprint`。
//! 11. P8 Stage 7（入口文档 **C2** 的落地面）：除「两个分析 crate 互不可见」之外，还要钉
//!     「同时依赖两者」的组合只出现在 `jpa-application`——否则禁令可以被下游包从反方向
//!     绕过（详见 `only_the_application_layer_wires_detection_into_root_cause`）。
//!
//! # 为什么 P7 起要新写三条而不是复用现有规则
//!
//! 现有规则的驱动集合全部按**包名前缀**过滤（`jpa-parser` / `jpa-analysis` /
//! `jpa-visualization`）。collector 族的名字一个都不落在这些前缀上——不显式纳管的话，
//! 「新增 7 个 crate」这件事会让六条既有禁边**同时**对新包空转而门禁全绿。这正是
//! P5/P6 已各自钉过一次、本轮计划 §Stage 1 第 2 条点名要求复跑的「前缀命中 ≠ 实跑命中」。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    /// 包 ID 列表。`--no-deps` 下 `packages` 就是工作区成员，这里只用作数量校验。
    workspace_members: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Package {
    name: String,
    /// 包自身的版本。架构规则不读它，只有 `cargo_lock_versions_match_the_workspace` 读
    /// （Stage 8e / 计划 **C5**：bump 后清单、lock、产物三处必须同点）。
    #[serde(default)]
    version: String,
    #[serde(default)]
    dependencies: Vec<Dependency>,
}

#[derive(Debug, Deserialize)]
struct Dependency {
    name: String,
    /// "normal" / "dev" / "build"
    kind: Option<String>,
    optional: bool,
}

/// 工作区根目录（`CARGO_MANIFEST_DIR` 已经是 `crates/application`，再往上两级）。
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace 根必须可定位")
        .to_path_buf()
}

/// 跑一次 `cargo metadata --no-deps` 并做「成员集合 == 包集合」的前置校验。
///
/// 只取工作区自身的包（`--no-deps`），避免把第三方也拉进来。
///
/// 抽成独立函数的原因：Stage 8e 需要包**版本**这一维，而下面的
/// [`load_workspace_deps`] 只返回依赖图（丢弃了 version）。与其在两个测试里
/// 各写一遍命令拼装（`--offline` 这类细节一旦分叉就会出现「一个测试联网、
/// 一个不联网」的 flaky），不如共用同一个入口。
fn workspace_metadata() -> Metadata {
    let root = workspace_root();
    let mut command = Command::new(env!("CARGO"));
    command
        .current_dir(&root)
        .args(["metadata", "--no-deps", "--format-version", "1"]);
    // CI 与本机构建都可能处于离线环境，锁定为 offline 才不会因网络重试而 flaky。
    if std::env::var("JPA_ONLINE_METADATA").is_err() {
        command.arg("--offline");
    }
    let output = command
        .output()
        .expect("`cargo metadata` 必须可执行，否则架构守护无从取证");
    assert!(
        output.status.success(),
        "`cargo metadata` 调用失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Metadata =
        serde_json::from_slice(&output.stdout).expect("`cargo metadata` 输出必须是合法 JSON");
    assert_eq!(
        metadata.workspace_members.len(),
        metadata.packages.len(),
        "`--no-deps` 下包集合必须与成员集合同数量，否则图里混进了第三方"
    );
    metadata
}

fn load_workspace_deps() -> BTreeMap<String, BTreeMap<String, Vec<String>>> {
    let metadata = workspace_metadata();

    let mut graph: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for package in metadata.packages {
        let mut buckets: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for dep in package.dependencies {
            if dep.optional {
                // 可选依赖未开启特性时不存在，不应算作架构违例。
                continue;
            }
            let kind = dep.kind.unwrap_or_else(|| "normal".to_string());
            buckets.entry(kind).or_default().push(dep.name);
        }
        graph.insert(package.name, buckets);
    }
    graph
}

fn deps_of(
    graph: &BTreeMap<String, BTreeMap<String, Vec<String>>>,
    package: &str,
    kinds: &[&str],
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(buckets) = graph.get(package) {
        for kind in kinds {
            if let Some(list) = buckets.get(*kind) {
                out.extend(list.iter().cloned());
            }
        }
    }
    out
}

fn assert_no_edge(
    graph: &BTreeMap<String, BTreeMap<String, Vec<String>>>,
    package: &str,
    forbidden: &[&str],
    rationale: &str,
) {
    if !graph.contains_key(package) {
        // P1 只建壳：包不存在时该规则自然成立，但要显式说明而不是静默跳过。
        return;
    }
    let actual = deps_of(graph, package, &["normal", "build"]);
    let hit: Vec<&String> = actual
        .iter()
        .filter(|dep| forbidden.contains(&dep.as_str()))
        .collect();
    assert!(
        hit.is_empty(),
        "{package} 触到禁止依赖 {hit:?}（禁止清单 {forbidden:?}）：{rationale}"
    );
}

#[test]
fn the_nine_planned_crates_are_all_present() {
    let graph = load_workspace_deps();
    for expected in [
        // P1（JPA-09-003 §4.2）
        "jpa-kernel",
        "jpa-domain",
        "jpa-contracts",
        "jpa-application",
        "jpa-task",
        "jpa-security",
        "jpa-audit",
        "jpa-app-cli",
        "jpa-app-desktop",
        // P2（JPA-09-003 §4.3 数据基础设施：存储 / 解析 / 访问 / 查询）
        "jpa-storage",
        "jpa-data-format",
        "jpa-data-access",
        "jpa-query",
        // P3（JPA-09-003 §4.5 解析层拆分 + 计划 §5）
        "jpa-parser-core",
        "jpa-parser-jfr",
        "jpa-parser-gc-log",
        "jpa-parser-thread-dump",
        // P4（JPA-09-003 §4.6 + 计划 §Stage 1）：CPU Profiling 与方法分析
        "jpa-parser-profile",
        "jpa-analysis-cpu",
        "jpa-analysis-method",
        "jpa-visualization",
        // P5（JPA-09-003 §4.5/§4.6 + 计划 §Stage 1）：HPROF 与内存/GC 深度分析
        "jpa-parser-hprof",
        "jpa-analysis-memory",
        "jpa-analysis-gc",
        // P6（JPA-09-003 §4.5/§4.6 + 计划 §Stage 1）：OTLP 离线接入与线程/锁/Trace 分析
        "jpa-parser-otel",
        "jpa-analysis-thread",
        "jpa-analysis-lock",
        "jpa-analysis-trace",
        // P7（JPA-09-003 §4.4/§4.8 + 计划 §Stage 1 第 1 条）：在线采集与诊断七个 crate。
        // `jpa-agent-jvmti` 也在名单里——它是 workspace 成员（cdylib），只是不被任何
        // rlib 依赖；漏掉它会让下面的集合相等断言当场判红（而这正是本规则的目的）。
        "jpa-collector-core",
        "jpa-collector-jmx",
        "jpa-collector-attach",
        "jpa-collector-jfr",
        "jpa-collector-otel",
        "jpa-diagnostics",
        "jpa-agent-jvmti",
        // P8（JPA-09-003 §4.6 + 计划 §Stage 1）：异常检测与根因分析两个 crate。
        // 把名字进名单，下面的 `roster` 才能被逐条名字而非一个计数字面量支撑。
        "jpa-analysis-anomaly",
        "jpa-analysis-root-cause",
        // P9（JPA-09-003 §4.8 + 计划 §Stage 1）：Agent 核心与 Skill 框架两个 crate。
        // `agent-core` 是唯一允许依赖 `jpa-application` 的非入口 crate（router 调
        // service 真出口）；`agent-skill` 不依赖 application（C4/D-308）。
        "jpa-agent-core",
        "jpa-agent-skill",
        // P9（计划 §Stage 8 / C10，入口文档 **D-338**）：交付物渲染层自 `application` 拆出。
        // 它是唯一允许被入口直接依赖的「渲染 crate」，但它自己不得反向碰取数层。
        "jpa-report",
    ] {
        assert!(
            graph.contains_key(expected),
            "JPA-09-003 §4 规划的 Crate {expected} 缺失，实际成员：{:?}",
            graph.keys().collect::<Vec<_>>()
        );
    }
    // 名单与实际成员必须**集合相等**：`crates/*` 是 glob 成员，任何人新建目录都会
    // 静默进图。P2 清单 §1 把这份名单写成「14 个」而列出 13 个名字（计数笔误，
    // 已登记），因此这里以名单长度为准而不是抄那个数字。
    // P7 Stage 1：28 → **35**（计划 §Stage 1 表格原文；六个 rlib + 一个 cdylib）。
    // P8 Stage 1：35 → **37**（`crates/analysis-anomaly` + `crates/analysis-root-cause`）。
    // P9 Stage 1：37 → **39**（`crates/agent-core` + `crates/agent-skill`，计划 §Stage 1）。
    // P9 Stage 8：39 → **40**（`crates/report`，计划 §Stage 8 / C10，入口文档 **D-338**）。
    let roster = 40usize;
    assert_eq!(
        graph.len(),
        roster,
        "成员数量与名单不符：名单 {roster} 个，实际 {:?}",
        graph.keys().collect::<Vec<_>>()
    );
}

#[test]
fn domain_and_kernel_stay_free_of_infrastructure_and_ui() {
    let graph = load_workspace_deps();
    // §5.3：Domain 不知道存储、UI、命令行存在。
    assert_no_edge(
        &graph,
        "jpa-domain",
        &["rusqlite", "egui", "eframe", "clap", "tracing-subscriber"],
        "JPA-09-003 §5.3 禁止 Domain 依赖存储/UI/CLI",
    );
    // Kernel 是最底层，不得反向依赖任何 jpa-* 实现 Crate。
    let kernel_deps = deps_of(&graph, "jpa-kernel", &["normal", "build"]);
    let offenders: Vec<&String> = kernel_deps
        .iter()
        .filter(|dep| dep.starts_with("jpa-"))
        .filter(|dep| dep.as_str() != "jpa-kernel")
        .collect();
    assert!(
        offenders.is_empty(),
        "jpa-kernel 不得依赖其它 jpa Crate，实际 {offenders:?}"
    );
    // Domain 也不得依赖 contracts/task：壳阶段就该保持零业务耦合。
    assert_no_edge(
        &graph,
        "jpa-domain",
        &[
            "jpa-task",
            "jpa-application",
            "jpa-app-cli",
            "jpa-app-desktop",
        ],
        "Domain 位于依赖链下游，不得引用上层",
    );
}

#[test]
fn application_service_stays_entry_point_agnostic() {
    let graph = load_workspace_deps();
    // §4.2.1：Application Service 不依赖 clap / eframe，两个入口只做 I/O 适配。
    assert_no_edge(
        &graph,
        "jpa-application",
        &["clap", "eframe", "egui"],
        "JPA-09-003 §4.2.1 明令禁止",
    );
    // 反向：Application 不得依赖任何产品入口。
    assert_no_edge(
        &graph,
        "jpa-application",
        &["jpa-app-cli", "jpa-app-desktop"],
        "依赖方向必须是 入口 -> Application",
    );
    // Task / Security / Audit 同理，不得倒过来引用应用层或入口。
    for package in ["jpa-task", "jpa-security", "jpa-audit", "jpa-contracts"] {
        assert_no_edge(
            &graph,
            package,
            &["jpa-application", "jpa-app-cli", "jpa-app-desktop"],
            "下层 Crate 不得引用上层（JPA-09-003 §5.1 分层）",
        );
    }
}

#[test]
fn parser_and_analysis_crates_may_not_reach_the_entry_points() {
    let graph = load_workspace_deps();
    // P1 不建 parser-*/analysis-*（计划 §11），本条规则对不存在的包自然成立；
    // 写成循环而不是逐包断言，是为了让 P2 建包后无需改测试。
    let gated: Vec<&String> = graph
        .keys()
        .filter(|name| {
            // `jpa-visualization` 不匹配 `jpa-parser` / `jpa-analysis` 前缀，必须
            // 显式纳管——否则这条禁门对 P4 新建的可视化 crate 完全空转。
            name.starts_with("jpa-parser")
                || name.starts_with("jpa-analysis")
                || *name == "jpa-visualization"
                // P7 Stage 1（计划 §Stage 1 第 2 条）：collector 族与 diagnostics/agent
                // 同样不匹配上面三个前缀，必须显式纳管——否则本条禁门对 P7 的七个
                // 新包全部空转，而门禁依旧全绿。
                || name.starts_with("jpa-collector")
                || *name == "jpa-diagnostics"
                || *name == "jpa-agent-jvmti"
        })
        .collect();
    // analysis-* 本轮不建（计划 §13），P3 建的四个 parser crate 已进入该集合，
    // 所以这条禁边从「预置」变成实际生效。
    assert!(
        !gated.is_empty(),
        "P3 后 gated 集合不得为空，否则本条禁边一直在空转"
    );
    // P5 计划 §Stage 1 第 3 条：前缀纳管必须**实跑命中**新增的三个 crate，
    // 否则本条禁边对新包只是在旧包上恒真（前缀漏空转）。必须在下面消费
    // `gated` 的循环之前判定——`for package in gated` 会拿走这个 Vec。
    for newcomer in [
        // P7 Stage 1 计划 §Stage 1 第 2 条：纳管断言必须**换成本轮的七个新包**——
        // 上一轮的四个包已经被前缀命中，拿它们做断言只能证明「脚本还跑着」，
        // 不能证明本轮七个新包真进了禁门（P5/P6 同教训：前缀命中 ≠ 实跑命中）。
        // 6 个 rlib + `agent-jvmti`（cdylib，同样必须落在 gated 里，否则它对新入口
        // 的反向引用无人守）。
        "jpa-collector-core",
        "jpa-collector-jmx",
        "jpa-collector-attach",
        "jpa-collector-jfr",
        "jpa-collector-otel",
        "jpa-diagnostics",
        "jpa-agent-jvmti",
    ] {
        assert!(
            gated.iter().any(|name| name.as_str() == newcomer),
            "{newcomer} 必须落在 gated 集合里，否则本条禁边对它空转"
        );
    }
    for package in gated {
        assert_no_edge(
            &graph,
            package,
            &["jpa-application", "jpa-app-cli", "jpa-app-desktop"],
            "§5.3：解析/分析层不得依赖产品入口与应用层",
        );
    }
    // 至少要守住「入口 Crate 只有两个」这一条，避免有人把业务塞进新入口绕过检查。
    // 注意必须带连字符：`jpa-app` 前缀会把 `jpa-application` 也误判为入口。
    let entries: Vec<&String> = graph
        .keys()
        .filter(|name| name.starts_with("jpa-app-"))
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "产品入口必须恰好是 cli 与 desktop 两个，实际 {entries:?}"
    );
}

/// P3 拆分（计划 §5）后的解析层内部方向。
///
/// 守护的不是泛化禁令，而是本次搬迁的真实约束：
/// 1. `parser-core → parser-jfr` 一旦成立就是循环依赖（三个解析器已经依赖 core），
///    cargo 会直接拒绝——P2 把内置清单放在 `registry.rs` 里时看不见这条边，
///    因为它们在同一个 crate；拆分后只能靠上移到 `data-format` 组合根解决。
/// 2. 兄弟解析器互不可见是 `JPA-09-003` §5.3「Parser → 其他 Parser 的内部实现」
///    的逐字对应；一旦 GC Log 解析器引用 JFR 解析器，新增格式的代价变成 O(n)。
/// 3. 解析层不碰 `storage`：解析器只交批次（§4.5.1），落库是 `data-access` 的职责。
///    `data-format` 自己仍依赖 storage（列式导出 `columnar.rs`），因此这条只能
///    按 crate 名前缀守——这也是 `columnar.rs` 留在 `data-format` 而不进 core 的原因。
#[test]
fn parser_crates_do_not_reach_each_other_or_the_storage_layer() {
    let graph = load_workspace_deps();
    // `all[1..]` 就是具体解析器：顺序即「core 在最下」这一事实的写法。
    let all = [
        "jpa-parser-core",
        "jpa-parser-jfr",
        "jpa-parser-gc-log",
        "jpa-parser-thread-dump",
        "jpa-parser-profile",
        "jpa-parser-hprof",
        // P6 Stage 1（计划 §Stage 1 第 2 条）：追加 `jpa-parser-otel`——兄弟互不可见、
        // 不碰 storage/domain/data-access/query、必须真依赖 parser-core、门面必须
        // 重导出，四条子断言随之对新包生效（不追加则本规则对 OTLP 解析器完全空转）。
        "jpa-parser-otel",
    ];
    let concretes = &all[1..];

    // 1. 核心不认得具体解析器（dev 也守：测试互引同样会造成构建图耦合）。
    assert_no_edge(
        &graph,
        "jpa-parser-core",
        concretes,
        "计划 §5：内置清单已上移到 data-format 组合根，parser-core 不认得具体解析器",
    );
    // 同理不得反指 `data-format`（它是比 core 更高的组合根）。
    assert_no_edge(
        &graph,
        "jpa-parser-core",
        &["jpa-data-format"],
        "data-format 是兼容门面 + 组合根，方向只能是 data-format -> parser-core",
    );

    // 2. 兄弟解析器互不可见。
    for (index, package) in concretes.iter().enumerate() {
        let siblings: Vec<&str> = concretes
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, name)| *name)
            .collect();
        let actual = deps_of(&graph, package, &["normal", "dev", "build"]);
        let hit: Vec<&String> = actual
            .iter()
            .filter(|dep| siblings.contains(&dep.as_str()))
            .collect();
        assert!(
            hit.is_empty(),
            "{package} 触到兄弟解析器 {hit:?}：JPA-09-003 §5.3 禁止 Parser 引用其他 Parser 的内部实现"
        );
    }

    // 3. 四个 parser crate 都不许碰存储层与领域模型（只交批次）。
    for package in all {
        assert!(
            graph.contains_key(package),
            "{package} 必须存在，否则下面的禁边是在空转"
        );
        assert_no_edge(
            &graph,
            package,
            &["jpa-storage", "jpa-domain", "jpa-data-access", "jpa-query"],
            "计划 §5：解析器只交批次，不知道存储与领域模型长什么样",
        );
        // 正向兼验：三个具体解析器必须真的依赖 core，否则“拆分”只是目录搬迁。
        if package != "jpa-parser-core" {
            let deps = deps_of(&graph, package, &["normal"]);
            assert!(
                deps.contains("jpa-parser-core"),
                "{package} 必须依赖 jpa-parser-core 拿 trait 与 IR，实际 {deps:?}"
            );
        }
    }

    // 4. 兼容门面确实把四个 crate 都接上了（漏一个则旧路径 `jpa_data_format::jfr`
    //    会在调用方编译失败，但那条错误难定位，这里直接守前置条件）。
    let facade = deps_of(&graph, "jpa-data-format", &["normal"]);
    for required in all {
        assert!(
            facade.contains(required),
            "data-format 兼容门面必须重导出 {required}，旧路径才能不改调用方"
        );
    }

    // 5. 除 `data-format` 外，任何 crate 不得直接依赖 `parser-*`（dev 也算）。
    //    这条在 WP-P3-003 之后才有意义：自研解码住在 `parser-jfr::native`（`pub(crate)`），
    //    对外只经 `NativeOutcome` 一类门面符号露出。一旦哪个调用方图省事直接
    //    `jpa-parser-jfr = …`，门面的 0.6.0 移除计划（计划 §5）就失去了可执行性——
    //    移除时无法从依赖图里数出还剩多少调用方，只能回头 grep 源码。
    for package in graph.keys() {
        if package.starts_with("jpa-parser-") || package == "jpa-data-format" {
            continue;
        }
        let actual = deps_of(&graph, package, &["normal", "dev", "build"]);
        let hit: Vec<&String> = actual
            .iter()
            .filter(|dep| dep.starts_with("jpa-parser-"))
            .collect();
        assert!(
            hit.is_empty(),
            "{package} 直接依赖解析器 {hit:?}：解析层只能经 jpa-data-format 门面消费"
        );
    }
    // 反向兼验：`data-access`（唯一计划内消费方）必须真的依赖门面，
    // 否则上面那条禁边只是在一堆空 crate 上恒真。
    assert!(
        deps_of(&graph, "jpa-data-access", &["normal"]).contains("jpa-data-format"),
        "data-access 必须经 data-format 拿解析器，否则它无从解码任何文件"
    );
}

#[test]
fn analysis_crates_do_not_reach_each_other_or_the_parser_layer() {
    let graph = load_workspace_deps();
    // JPA-09-003 §5.3 禁止 Analysis A→B；P5 计划裁定 §7 与风险表「GC 与内存跨域建边」
    // 同口径：内存图与 GC 指标、GC 与 CPU 关联一律以 **domain 对象为参数**，不建 crate
    // 间边。注意单靠 `the_internal_dependency_graph_is_acyclic` 拦不住这条边：
    // `analysis-gc → analysis-memory` 在拓扑上完全合法，必须显式禁。
    let analysis = [
        "jpa-analysis-cpu",
        "jpa-analysis-method",
        "jpa-analysis-memory",
        "jpa-analysis-gc",
        // P6 Stage 1（计划 §Stage 1 第 3 条）：§5.3 禁 Analysis A→B 从此**真的**覆盖
        // 线程/锁/Trace 三包。不追加的话，本规则只是在四个老包上恒真——而 P6 恰好
        // 新增了三个彼此强相关的分析包（等待图在线程与锁两侧、Trace 关联在三者之间），
        // 它们是最可能「顺手 `use` 一下兄弟包」的地方。
        "jpa-analysis-thread",
        "jpa-analysis-lock",
        "jpa-analysis-trace",
        // P8 Stage 1（计划 §Stage 1 第 2 条、入口文档 **C2**）：这两个新包是
        // §5.3 禁令第一次真正有压力的地方——根因引擎的输入恰好是异常引擎的输出。
        // 不把它们纳进遍历列表，本规则就只是在七个老包上恒真。
        "jpa-analysis-anomaly",
        "jpa-analysis-root-cause",
    ];
    for (index, package) in analysis.iter().enumerate() {
        assert!(
            graph.contains_key(*package),
            "{package} 必须存在，否则下面的禁边是在空转"
        );
        // 1. 兄弟 analysis 互不可见（包括 dev：测试互引同样造成构建图耦合）。
        let siblings: Vec<&str> = analysis
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, name)| *name)
            .collect();
        let actual = deps_of(&graph, package, &["normal", "dev", "build"]);
        let hit: Vec<&String> = actual
            .iter()
            .filter(|dep| siblings.contains(&dep.as_str()))
            .collect();
        assert!(
            hit.is_empty(),
            "{package} 触到兄弟分析层 {hit:?}：JPA-09-003 §5.3 禁止 Analysis A→B，共享只能经 domain 对象"
        );
        // 2. 分析层不认得具体解析器（它们已经由「非门面不得依赖 parser-*」
        //    守住，这里重复一次是为了报错能把职责说清楚）。
        let reached: Vec<&String> = actual
            .iter()
            .filter(|dep| dep.starts_with("jpa-parser-"))
            .collect();
        assert!(
            reached.is_empty(),
            "{package} 直接依赖解析层 {reached:?}：分析输入必须是已落库的 domain 对象"
        );
        // 3. 正向兼验：四个分析 crate 必须真依赖 domain，否则上面的禁边只是在
        //    一堆空 crate 上恒真（P4 已以同句式守过 parser 拆分）。
        let normal = deps_of(&graph, package, &["normal"]);
        assert!(
            normal.contains("jpa-domain"),
            "{package} 必须依赖 jpa-domain 拿领域对象，实际 {normal:?}"
        );
    }
}

/// P8 Stage 7（入口文档 **C2** 的落地面）：把检测输出喂给根因引擎的**唯一**合法位置
/// 是 `jpa-application`。
///
/// C2 字面只禁 `analysis-root-cause → analysis-anomaly`，而那条禁边成立并不等于接线点
/// 唯一：在 `data-access` 或 CLI 里「顺手」把异常检测的候选直接喂给
/// 根因引擎也不违反 crate 边（两个包依旧互不可见），却会绕开编排层的数据集读数门禁、
/// 八要素闸门与「落库前刷会话号」三笔纪律。所以这里守的是**同时依赖两者**这个组合，
/// 而不只是「互相依赖」。
#[test]
fn only_the_application_layer_wires_detection_into_root_cause() {
    let graph = load_workspace_deps();
    let wiring_points: Vec<&String> = graph
        .keys()
        .filter(|package| {
            let deps = deps_of(&graph, package, &["normal"]);
            deps.contains("jpa-analysis-anomaly") && deps.contains("jpa-analysis-root-cause")
        })
        .collect();
    assert_eq!(
        wiring_points,
        vec!["jpa-application"],
        "同时依赖两个 P8 分析 crate 的包必须只有 jpa-application（**C2** 的唯一接线点）：\
         在别处接线会让数据集门禁与安全闸门被静默绕过"
    );
    // 反向兼验：接线点必须真的同时依赖两者，否则上面那条断言可以在空集上恒真
    //（例如两边都被摘掉时）。
    let application = deps_of(&graph, "jpa-application", &["normal"]);
    assert!(
        application.contains("jpa-analysis-anomaly")
            && application.contains("jpa-analysis-root-cause"),
        "jpa-application 必须真正依赖两个 P8 分析 crate，实际 {application:?}"
    );
    // 而 `data-access` / `query` 这两个最可能被「顺手」接线的下游包必须两边都不认：
    // 它们只认 domain 落库面（否则 **C2** 的「两 crate 各自只认 kernel + domain」被从
    // 反方向破坏）。
    for package in ["jpa-data-access", "jpa-query", "jpa-storage"] {
        let deps = deps_of(&graph, package, &["normal", "dev"]);
        let hit: Vec<&String> = deps
            .iter()
            .filter(|dep| dep.starts_with("jpa-analysis-"))
            .collect();
        assert!(
            hit.is_empty(),
            "{package} 触到分析层 {hit:?}：存储/查询侧只认 domain 对象，\
             检测与根因的衔接只发生在 application"
        );
    }
}

/// P7 Stage 1（计划 §Stage 1 第 3 条）：采集与诊断层不得碰下游层。
///
/// 计划原文要求：6 个 collector + `diagnostics` 全体禁
/// `jpa-storage`/`jpa-data-access`/`jpa-query`/`jpa-application`/`jpa-app-*`；
/// `diagnostics` 额外禁四个具体 collector 包（只允许 `jpa-collector-core`）；
/// `jpa-agent-jvmti` 必须**不出现在任何 rlib 的依赖图里**。
///
/// 与计划的差异一处（记 **PD-33**）：原文把最后一条写成「从 `cargo tree` 侧证」，
/// 本轮直接钉成图内断言——`cargo metadata --no-deps` 给出的就是全量成员与它们的
/// 声明依赖，逐包查比额外起一个 `cargo tree` 更能定位责任人（不新建 rlib 才能跑的
/// 入口条件，也不把未验证的命令当门禁）。
#[test]
fn collectors_do_not_reach_the_downstream_layers() {
    let graph = load_workspace_deps();
    let collectors = [
        "jpa-collector-core",
        "jpa-collector-jmx",
        "jpa-collector-attach",
        "jpa-collector-jfr",
        "jpa-collector-otel",
        "jpa-diagnostics",
    ];
    let downstream = [
        "jpa-storage",
        "jpa-data-access",
        "jpa-query",
        "jpa-application",
        "jpa-app-cli",
        "jpa-app-desktop",
    ];
    for package in collectors {
        assert!(
            graph.contains_key(package),
            "{package} 必须存在，否则本条禁边是在空转"
        );
        assert_no_edge(
            &graph,
            package,
            &downstream,
            "JPA-09-003 §5.1 分层 + 计划 §Stage 1：Collector 不得碰存储/访问/查询/应用/入口（报告住在 application，一并被禁）",
        );
        let actual = deps_of(&graph, package, &["normal", "dev", "build"]);
        // 采集层不得顺手解析：`jfr ↛ parser-jfr`、`otel ↛ parser-otel` 是计划表格的
        // 原文硬禁边，其余三家同口径（解析由 application 组合根编排）。
        let reached: Vec<&String> = actual
            .iter()
            .filter(|dep| dep.starts_with("jpa-parser-"))
            .collect();
        assert!(
            reached.is_empty(),
            "{package} 直接依赖解析层 {reached:?}：采集器只交产物与批次，解析住在 parser-*/application 侧"
        );
        let analyzed: Vec<&String> = actual
            .iter()
            .filter(|dep| dep.starts_with("jpa-analysis-") || *dep == "jpa-visualization")
            .collect();
        assert!(
            analyzed.is_empty(),
            "{package} 直接依赖分析/可视化层 {analyzed:?}：JPA-09-003 §5.1 的 Collector ̸→ Report 边"
        );
    }
    // diagnostics 的依赖倒置（计划表格原文「只认 trait，不认具体 collector」）。
    // 不钉这一条的话，Stage 4~8 里「diagnostics 顺手调一下 jfr 的具体类型」在
    // 上面的集合里根本不会被发现：四个具体 collector 不在 `downstream` 名单内。
    assert_no_edge(
        &graph,
        "jpa-diagnostics",
        &[
            "jpa-collector-jmx",
            "jpa-collector-attach",
            "jpa-collector-jfr",
            "jpa-collector-otel",
        ],
        "计划 §Stage 1：diagnostics 只允许认 jpa-collector-core 的 trait",
    );
    // 正向兼验：core 必须真被 diagnostics 依赖，否则上面那条禁边只是在空依赖上恒真
    // （与 P4/P6 守过的「前缀命中 ≠ 实跑命中」同一教训）。
    assert!(
        deps_of(&graph, "jpa-diagnostics", &["normal"]).contains("jpa-collector-core"),
        "diagnostics 必须依赖 collector-core 拿 Collector 契约与预算/会话载体"
    );
}

/// P9 Stage 1（计划 §Stage 1 第 3 条、入口文档 C4/**D-308** + O10）：Agent 不得触私有存储实现。
///
/// 计划原文把「Agent → 私有数据库实现」列为禁边（JPA-09-003 §5.2/§5.3）：Agent 的
/// 数据面只走 `query`（数据集/发现）与 `application` service 真出口；持久化（
/// `skill_definition` 等六表）由调用方（application/agent-core 之外的组合根）经
/// storage 公开实体通道完成。依赖面**白名单**（不是只禁 storage 一条——凡不在
/// 允许集内的 jpa-* 依赖都拒绝，防止「顺手加一条边」）：
/// - `agent-core` 允许 {kernel, domain, contracts, task, security, audit, query,
///   application, agent-skill, visualization}（计划 §Stage 1 表格 + **D-317**：
///   `visualization` 仅为复用 P8 `EpistemicStatus` 六态而加，该 crate 只依赖
///   kernel+domain，不触 I/O；「不建第二套」这条要求必然带来这条边）；
/// - `agent-skill` 允许 {kernel, domain, contracts}（C4：Skill 契约面不触应用组合根）。
#[test]
fn agent_crates_never_reach_storage() {
    let graph = load_workspace_deps();
    let allowed: BTreeMap<&str, Vec<&str>> = BTreeMap::from([
        (
            "jpa-agent-core",
            vec![
                "jpa-kernel",
                "jpa-domain",
                "jpa-contracts",
                "jpa-task",
                "jpa-security",
                "jpa-audit",
                "jpa-query",
                "jpa-application",
                "jpa-report",
                "jpa-agent-skill",
                "jpa-visualization",
            ],
        ),
        (
            "jpa-agent-skill",
            vec!["jpa-kernel", "jpa-domain", "jpa-contracts"],
        ),
    ]);
    for (package, permitted) in &allowed {
        assert!(
            graph.contains_key(*package),
            "{package} 必须存在，否则本条禁边是在空转"
        );
        // 1. 私有存储实现禁边（normal + dev 都算：测试互引同样造成构建图耦合）。
        assert_no_edge(
            &graph,
            package,
            &["jpa-storage", "jpa-data-access"],
            "JPA-09-003 §5.2/§5.3 + 计划 §Stage 1：Agent 不触私有数据库实现，数据面走 query/application",
        );
        // 2. jpa-* 依赖面必须落在计划允许集内（白名单而非黑名单）。
        let deps = deps_of(&graph, package, &["normal", "dev"]);
        let offenders: Vec<&String> = deps
            .iter()
            .filter(|dep| dep.starts_with("jpa-") && !permitted.contains(&dep.as_str()))
            .collect();
        assert!(
            offenders.is_empty(),
            "{package} 依赖面越界 {offenders:?}：计划 §Stage 1 的允许集是 {permitted:?}"
        );
        // 3. 正向兼验：agent-core 必须真依赖 agent-skill（Capability registry 要装
        //    Skill 面的 manifest/invocation，边不存在则 Stage 3 的 router 是空中楼阁）。
        if *package == "jpa-agent-core" {
            assert!(
                deps.contains("jpa-agent-skill"),
                "agent-core 必须依赖 agent-skill（C4：契约数据在 contracts、框架在 agent-skill）"
            );
            assert!(
                deps.contains("jpa-application"),
                "agent-core 必须依赖 application（router 调 service 真出口，C4 裁定的另一半）"
            );
        }
    }
    // 4. application 不得反向依赖 agent-core（组合根方向单一；唯一例外名单里没有它）。
    assert_no_edge(
        &graph,
        "jpa-application",
        &["jpa-agent-core", "jpa-agent-skill"],
        "组合根不得反向依赖 Agent 层：application 组装 agent-core，不认识它",
    );
}

/// P9 Stage 8（计划 §Stage 8 / C10，入口文档 **D-338 / D-340**）：`jpa-report` 是纯
/// 渲染层，不得碰到任何取数/持久化/入口面。
///
/// 拆出的目的就是把「一个出 Markdown、另一个只出 JSON」钉成不可能：只要渲染层
/// 能反向拿到 service/storage，它就会开始自己取数、自己判定，P4 起的「入口继承」
/// 保证当场失效。
///
/// 第 5 条是本阶段真实踩过的坑（不是凑数）：`report` 的 `[dev-dependencies]` 回指
/// `application` 是个编译环，而环对 `src` 内的单元测试致命——`cargo test -p
/// jpa-report` 会把本 crate 出两份元数据，同一个 DTO 被判成两个不同类型（实测
/// E0308 31 条）。集成测试目标只有一份，故需要 service 的用例必须在 `tests/`。
/// 这条形状约束对行为测试完全隐形（放回去依旧能编译到 lib，只在跑 lib test 时炸），
/// 故按 PD-107 的收口纪律钉成源码守护。
#[test]
fn report_crate_stays_a_pure_render_layer() {
    let graph = load_workspace_deps();
    assert!(
        graph.contains_key("jpa-report"),
        "jpa-report 必须存在（计划 §Stage 8 / C10），否则本条禁边是在空转"
    );
    // 1. 持久化与取数层禁边（normal + build）。
    assert_no_edge(
        &graph,
        "jpa-report",
        &[
            "jpa-storage",
            "jpa-data-access",
            "jpa-data-format",
            "jpa-application",
        ],
        "计划 C10「不依赖 storage」+ 入口文档 D-338：渲染层不碰持久化，也不得正向依 application",
    );
    // 2. 入口 crate 与 GUI 禁边：两侧必须共用同一份渲染函数。
    assert_no_edge(
        &graph,
        "jpa-report",
        &["jpa-app-cli", "jpa-app-desktop", "egui", "eframe", "clap"],
        "JPA-09-003 §4.7：渲染层不认识入口，CLI 与 Desktop 才能出同一份文本",
    );
    // 3. jpa-* 依赖面落在白名单内（不是黑名单，“顺手加边”会当场判红）。
    //    名单是实测值（不是计划 §Stage 8 那句「依赖 domain/visualization/query」）：
    //    报告 DTO 只持有 kernel + domain + analysis-memory 三个 crate 的类型，
    //    `query` 零字段引用、`visualization` 只在用例里用——把它们记成 normal 边
    //    就是在给一个不存在的耦合开后门（入口文档 **D-338**）。
    let permitted = ["jpa-kernel", "jpa-domain", "jpa-analysis-memory"];
    let deps = deps_of(&graph, "jpa-report", &["normal", "build"]);
    let offenders: Vec<&String> = deps
        .iter()
        .filter(|dep| dep.starts_with("jpa-") && !permitted.contains(&dep.as_str()))
        .collect();
    assert!(
        offenders.is_empty(),
        "jpa-report 的 normal 依赖面越界 {offenders:?}：允许集是 {permitted:?}"
    );
    // 3b. dev 面同样钉住（“只有测试能碰 service”必须可验，否则下一轮会把 dev 边
    //    当普通边用，第 2 条的白名单形同虚设）。
    let permitted_dev = [
        "jpa-application",
        "jpa-visualization",
        "jpa-analysis-gc",
        "jpa-audit",
        "jpa-security",
    ];
    let dev_deps = deps_of(&graph, "jpa-report", &["dev"]);
    let dev_offenders: Vec<&String> = dev_deps
        .iter()
        .filter(|dep| dep.starts_with("jpa-") && !permitted_dev.contains(&dep.as_str()))
        .collect();
    assert!(
        dev_offenders.is_empty(),
        "jpa-report 的 dev 依赖面越界 {dev_offenders:?}：允许集是 {permitted_dev:?}"
    );
    // 4. 正向兼验：application 必须真依赖 report（拆分后旧路径靠 `pub use` 兼容，
    //    边不存在则拆分没完成，上面那四条禁边全部退化为空转）。
    assert!(
        deps_of(&graph, "jpa-application", &["normal"]).contains("jpa-report"),
        "application 必须依赖 jpa-report（C10：取数层只组装 DTO，文本由同一份渲染器出）"
    );
    // 5. `src` 内不得出现 `jpa_application::`（dev 环只允许在 `tests/` 里用）。
    let mut src_offenders: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(workspace_root().join("crates/report/src")).expect("src 目录")
    {
        let path = entry.expect("可读目录项").path();
        if path.is_dir() {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("可读源文件");
        if text.contains("jpa_application::") {
            src_offenders.push(path.file_name().map_or_else(
                || "<未知文件名>".to_string(),
                |name| name.to_string_lossy().into_owned(),
            ));
        }
    }
    assert!(
        src_offenders.is_empty(),
        "crates/report/src 里出现了 jpa_application:: 引用 {src_offenders:?}：单元内同时存在两份 \
         jpa_report 元数据会把本 crate 自己的 DTO 判成另一个类型（E0308），需要 service 的用例请放 crates/report/tests/"
    );
    // 6. 三个消费者必须真依赖 jpa-report（计划 §Stage 8「app-cli/desktop/agent-core
    //    改 import」）：只依赖 application 的兼容 re-export 等于没改，两侧依旧可以
    //    各自绕开渲染层自己拼文本。
    for consumer in ["jpa-app-cli", "jpa-app-desktop", "jpa-agent-core"] {
        assert!(
            deps_of(&graph, consumer, &["normal"]).contains("jpa-report"),
            "{consumer} 必须直接依赖 jpa-report（C10：入口的文本出口只有一个真出处）"
        );
    }
}

/// P7 Stage 1（计划 §Stage 1 第 4 条）：`collector-*` 之间不得互相依赖。
///
/// 计划原文是「`collector-*` 之间不得互相依赖（JMX/Attach/JFR/OTel 四兄弟 + core）」：
/// 互斥集是**四个适配器**，而 `collector-core` 是唯一被允许的共同上游——依赖表里
/// 四个适配器的允许依赖列都写了 `collector-core`。把 core 一并当兄弟守会当场把
/// 合法边判红（本条初版就是这么错的），因此这里拆成三条各自能单独说清责任的断言。
///
/// 注意 `the_internal_dependency_graph_is_acyclic` **拦不住**这四条边：
/// `collector-jmx → collector-attach` 在拓扑上完全合法，必须显式禁（与 P5 守
/// analysis 族时同一论证）。
#[test]
fn collector_crates_do_not_reach_each_other() {
    let graph = load_workspace_deps();
    let adapters = [
        "jpa-collector-jmx",
        "jpa-collector-attach",
        "jpa-collector-jfr",
        "jpa-collector-otel",
    ];
    for (index, package) in adapters.iter().enumerate() {
        assert!(
            graph.contains_key(*package),
            "{package} 必须存在，否则本条禁边是在空转"
        );
        // 1. 兄弟适配器互不可见（dev/build 也算：测试互引同样造成构建图耦合）。
        //    取 index 而不是比名字：与 `analysis_*` 那条同写法，避开 `&&str` 比较陷阱。
        let siblings: Vec<&str> = adapters
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, name)| *name)
            .collect();
        let actual = deps_of(&graph, package, &["normal", "dev", "build"]);
        let hit: Vec<&String> = actual
            .iter()
            .filter(|dep| siblings.contains(&dep.as_str()))
            .collect();
        assert!(
            hit.is_empty(),
            "{package} 触到 collector 兄弟 {hit:?}：计划 §Stage 1 第 4 条与 parser 族同构，共享只能经 collector-core 的 trait 或 domain 对象"
        );
        // 2. 正向：四个适配器必须真依赖 core（否则「地基」只是目录名，而下面的
        //    禁边会在一个谁也不依赖谁的零依赖集合上恒真）。
        let normal = deps_of(&graph, package, &["normal"]);
        assert!(
            normal.contains("jpa-collector-core"),
            "{package} 必须依赖 jpa-collector-core 拿契约与协议，否则 Stage 3 的 Bridge 基建形同虚设"
        );
    }
    // 3. 反向：core 不得认得任何适配器。一旦 core 指某个具体实现，契约层就被
    //    实现污染，`JPA-09-003 §4.4.1` 的 `Collector` trait 失去可测试性
    //    （假 bridge 无法注入），而计划 Test Plan 的「夹具与假 bridge」黑盒就做不到。
    assert_no_edge(
        &graph,
        "jpa-collector-core",
        &adapters,
        "collector-core 是最底层契约，不得反向认得具体适配器",
    );
}

/// P7 Stage 1（计划 §Stage 1 表格第 7 行）：`jpa-agent-jvmti` 不得被任何 rlib 依赖。
///
/// 它是被注入目标 JVM 的 cdylib：一旦有 rlib 声明依赖，`cc` 编出的 C 代码就会被
/// 链进主程序，体积/符号冲突/装载时机三类风险同时发生（风险表 **R-66**），
/// 而「零 jpa-\* 依赖」只写在 Cargo.toml 注释里等于没写。两个方向都要守：
///
/// 1. 没有任何包（除自己）在 normal/dev/build 任一档位声明 `jpa-agent-jvmti`；
/// 2. agent 自身不得声明任何 `jpa-\*` 依赖（计划表格原文「零 jpa-\* 依赖」）。
#[test]
fn agent_jvmti_is_not_linked_into_any_rlib() {
    let graph = load_workspace_deps();
    assert!(
        graph.contains_key("jpa-agent-jvmti"),
        "jpa-agent-jvmti 必须建档，否则下面两条断言全在空转"
    );
    for package in graph.keys() {
        if package == "jpa-agent-jvmti" {
            continue;
        }
        let actual = deps_of(&graph, package, &["normal", "dev", "build"]);
        assert!(
            !actual.contains("jpa-agent-jvmti"),
            "{package} 依赖了 jpa-agent-jvmti：agent 只能由 attach 侧以**文件路径**装载，进了依赖图就是把 C 代码链进 rlib（R-66）"
        );
    }
    let own = deps_of(&graph, "jpa-agent-jvmti", &["normal", "dev", "build"]);
    let jpa_deps: Vec<&String> = own.iter().filter(|dep| dep.starts_with("jpa-")).collect();
    assert!(
        jpa_deps.is_empty(),
        "jpa-agent-jvmti 必须零 jpa-* 依赖，实际 {jpa_deps:?}：它会运行在目标 JVM 进程内"
    );
}

#[test]
fn p2_infrastructure_crates_stay_below_the_application_layer() {
    let graph = load_workspace_deps();
    // 计划 §11 的四条禁边逐字对应：domain → rusqlite（已在
    // `domain_and_kernel_stay_free_of_infrastructure_and_ui` 里守），
    // 其余三条（storage / query / data-access → app-*）在这里守。
    // 把 data-format 一并纳入是因为它同样是 P2 新建的下层 Crate，一旦开口
    // 反向引用，P3 的分析层就无法脱离桌面/CLI 宿主单独复用。
    for package in [
        "jpa-storage",
        "jpa-query",
        "jpa-data-access",
        "jpa-data-format",
    ] {
        assert!(
            graph.contains_key(package),
            "{package} 必须存在，否则下面的禁边是在空转"
        );
        assert_no_edge(
            &graph,
            package,
            &["jpa-application", "jpa-app-cli", "jpa-app-desktop"],
            "JPA-09-003 §5.1 分层：数据基础设施不得反向引用应用层与入口",
        );
    }
    // 层内方向：存储不知道解析器存在，解析不知道访问层存在，访问不知道查询存在。
    // 这三条不是抄写规范，而是层内方向的实际约束，它们决定了 P3 能不能只拿 storage+data-format 做无库分析。
    assert_no_edge(
        &graph,
        "jpa-storage",
        &["jpa-data-access", "jpa-query", "jpa-data-format"],
        "存储层位于最下，不得引用解析/访问/查询",
    );
    assert_no_edge(
        &graph,
        "jpa-data-format",
        &["jpa-data-access", "jpa-query"],
        "解析层只产出 IR，不得知道访问层怎么落库",
    );
    assert_no_edge(
        &graph,
        "jpa-data-access",
        &["jpa-query"],
        "查询构建在访问层之上，方向不得颠倒",
    );
    // domain 必须对 P2 的四个新 Crate 也一无所知：它们全是基础设施。
    assert_no_edge(
        &graph,
        "jpa-domain",
        &[
            "jpa-storage",
            "jpa-data-format",
            "jpa-data-access",
            "jpa-query",
        ],
        "领域模型不依赖任何基础设施 Crate（JPA-09-003 §5.3）",
    );
}

#[test]
fn the_internal_dependency_graph_is_acyclic() {
    let graph = load_workspace_deps();
    let packages: Vec<String> = graph.keys().cloned().collect();
    let mut indegree: HashMap<String, usize> = packages.iter().map(|p| (p.clone(), 0)).collect();
    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for package in &packages {
        for dep in deps_of(&graph, package, &["normal", "build"]) {
            if packages.contains(&dep) {
                adjacency
                    .entry(package.clone())
                    .or_default()
                    .push(dep.clone());
                *indegree.entry(dep).or_insert(0) += 1;
            }
        }
    }

    // Kahn 拓扑排序：能全部出队即无环。
    let mut queue: VecDeque<&String> = packages
        .iter()
        .filter(|p| indegree.get(*p).copied().unwrap_or(0) == 0)
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(outgoing) = adjacency.get(node) {
            for next in outgoing {
                if let Some(count) = indegree.get_mut(next) {
                    *count -= 1;
                    if *count == 0 {
                        // 借用检查：packages 与 indegree 生命周期互不相干，这里按名字回查。
                        if let Some(found) = packages.iter().find(|p| *p == next) {
                            queue.push_back(found);
                        }
                    }
                }
            }
        }
    }
    assert_eq!(
        visited,
        packages.len(),
        "内部依赖图出现环：已排序 {visited}/{}，剩余 {:?}",
        packages.len(),
        packages
            .iter()
            .filter(|p| indegree.get(*p).copied().unwrap_or(0) > 0)
            .collect::<Vec<_>>()
    );
}

#[test]
fn entry_crates_depend_on_the_application_layer_and_nothing_upward() {
    let graph = load_workspace_deps();
    for entry in ["jpa-app-cli", "jpa-app-desktop"] {
        let deps = deps_of(&graph, entry, &["normal"]);
        assert!(
            deps.contains("jpa-application"),
            "{entry} 必须通过 Application Service 使用业务能力，实际 {deps:?}"
        );
        // 入口之间也不得互相依赖（DoD1 要求两侧平级、共用同一服务）。
        let other = if entry == "jpa-app-cli" {
            "jpa-app-desktop"
        } else {
            "jpa-app-cli"
        };
        assert!(
            !deps.contains(other),
            "{entry} 不得依赖 {other}：两个入口必须平级"
        );
    }
}

/// 领域对象必须真的有一条落库通道，而不是只有 serde 往返单测。
///
/// 守的是 `JPA-09-002` 的两条硬规定：§16.1 第 4 条要求集成测试通过，§16.3
/// 写明「仅通过单元测试不得判 ACCEPTED」。这里出现过的真实缺陷是：
/// `data-access` 的门面文档声称「本 crate 负责 `domain` 对象 ↔ `EntityRow`
/// 的双向映射」，代码里却一处都没有——文档与实现脱节（R-17 同类）。
///
/// 同时守住「映射只有一处」：同一个对象的列清单只能住在 `data-access`，
/// 否则 `storage` 与 `data-format` 各写一半列，漂移就无法定位。
#[test]
fn domain_objects_own_a_real_persistence_channel() {
    let graph = load_workspace_deps();

    // 正向：data-access 必须同时看得见领域模型与存储层，否则映射不可能存在。
    let access_deps = deps_of(&graph, "jpa-data-access", &["normal"]);
    for required in ["jpa-domain", "jpa-storage"] {
        assert!(
            access_deps.contains(required),
            "jpa-data-access 必须依赖 {required}，否则领域对象落库只是文档承诺"
        );
    }

    // 反向：存储与解析层仍然不知道领域模型存在（列映射不得在两处各写一半）。
    // P3 拆出的四个 parser crate 一并纳入：它们比 data-format 更下层。
    for package in [
        "jpa-storage",
        "jpa-data-format",
        "jpa-parser-core",
        "jpa-parser-jfr",
        "jpa-parser-gc-log",
        "jpa-parser-thread-dump",
        "jpa-parser-profile",
        "jpa-parser-hprof",
        // P6 Stage 1（计划 §Stage 1 第 5 条）：OTLP 解析器与其余五个同层，落库映射
        // 只住在 data-access（Stage 2 的 `entity_store/lock.rs`）。
        "jpa-parser-otel",
    ] {
        assert_no_edge(
            &graph,
            package,
            &["jpa-domain"],
            "落库映射只住在 data-access；下层基础设施保持与领域模型解耦",
        );
    }

    // —— P7 Stage 1（计划 §Stage 1 第 5 条）：为什么 `jpa-collector-*` **不在**上面那份
    // 「下层禁 `jpa-domain`」名单里，且这个例外必须写成显式注释 + 正向断言 ——
    //
    // 解析层与采集层的产物性质不同：parser 交的是「文件 → IR 批次」（它不需要知道
    // 领域模型，落库映射住在 data-access）；而 collector 交的就是**领域对象本身**——
    // `JPA-02-012 §8.5` 要求采样点是 `MetricPoint{quality, provenance}`，
    // `JPA-09-004 §16.4` 要求能力探测结果是 `CapabilityEntry{state, reason}`，
    // 两者都住在 `jpa-domain`。若照搬 parser 的纪律禁掉这条边，Stage 4 只能自造
    // 一份镜像结构再在 application 里手工转接，那才是本仓库 R-17/R-61 反复出现的
    // 「第二套事实」形状。
    //
    // 因此本例外的**边界**也必须钉住：collector 可见 domain，但**不得**可见
    // storage/data-access（落库仍只走 data-access 的 `EntityMapping`，Stage 2 建）——
    // 该方向由 `collectors_do_not_reach_the_downstream_layers` 守住。而「可见」不等于
    // 「真用」：不钉下面这条正向断言，Stage 4~8 里哪个 collector 一直空着不依赖
    // domain，本注释就成了空头理由。
    for package in [
        "jpa-collector-core",
        "jpa-collector-jmx",
        "jpa-collector-attach",
        "jpa-collector-jfr",
        "jpa-collector-otel",
        "jpa-diagnostics",
    ] {
        let normal = deps_of(&graph, package, &["normal"]);
        assert!(
            normal.contains("jpa-domain"),
            "{package} 必须依赖 jpa-domain：采集/诊断的产物就是领域对象（MetricPoint / CapabilityEntry / DiagnosticTask），这是本文件唯一被显式允许的『下层可见 domain』例外"
        );
    }

    // 实体：映射文件必须存在且覆盖 WP-P2-001~006 的全部 17 类对象（含 P2 期的
    // ProfileSession / Profile / Sample），再加 WP-P4 新增的 `Stack`、
    // WP-P5-004 新增的内存侧 3 则、WP-P6-004~006 新增的线程锁侧 3 则（共 24）。
    // 数 `impl` 而不是数测试——测试可以被注释掉，实现不能。
    let source =
        std::fs::read_to_string(workspace_root().join("crates/data-access/src/entity_store.rs"))
            .expect(
                "crates/data-access/src/entity_store.rs 必须存在：它是领域对象唯一的落库映射层",
            );
    let hprof_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/hprof.rs"),
    )
    .expect("crates/data-access/src/entity_store/hprof.rs 必须存在：WP-P5-004 内存侧落库映射");
    // P6 Stage 2（计划 §Stage 2「落库」条目）：线程锁三则另立分文件，
    // 「为什么恰好三则、另外四类为何不落独立行」写在 `entity_store/lock.rs` 头部
    // （JPA-04-007 §17 只开三张表）。这里必须把它读进来——只数 `entity_store.rs`
    // 会让守护在 P6 当场判红，而不是安静放行。
    let lock_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/lock.rs"),
    )
    .expect("crates/data-access/src/entity_store/lock.rs 必须存在：WP-P6-004~006 线程锁落库映射");
    // P7 Stage 2（计划 §Stage 2「落库」条目）：指标侧与诊断侧各立分文件。
    // 必须读进来——只数旧文件会让守护在 P7 当场判红（P6 已钉的同一课）。
    let metric_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/metric.rs"),
    )
    .expect("crates/data-access/src/entity_store/metric.rs 必须存在：WP-P7-005/007 指标落库映射");
    let diagnostic_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/diagnostic.rs"),
    )
    .expect("crates/data-access/src/entity_store/diagnostic.rs 必须存在：WP-P7-010/012 诊断任务落库映射");
    // P7 Stage 5（**D-119** 挂在本 Stage 的那一笔）：`capability_profile` 的写入方是
    // WP-P7-002 的探针，故映射随探针落。必须读进来，否则门槛会数不到它。
    let capability_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/capability.rs"),
    )
    .expect(
        "crates/data-access/src/entity_store/capability.rs 必须存在：WP-P7-002 能力画像落库映射",
    );
    // P8 Stage 3（**C4**）：六张 v2 新建表 + 三张「复用既有表加列」的表（hypothesis /
    // conclusion / verification_plan）共九则。必须读进来，否则门槛数不到 P8（P6/P7 已钉的同一课）。
    let diagnosis_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/diagnosis.rs"),
    )
    .expect("crates/data-access/src/entity_store/diagnosis.rs 必须存在：WP-P8-001~012 异常与根因落库映射");
    // P8 Stage 3（**D-119 闭环**）：`collection_session` 的落库投影映射。表是 P7 Stage 1
    // 建的，本轮不加不减列；必须读进来，否则门槛数不到 D-119 承诺的那一笔。
    let session_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/session.rs"),
    )
    .expect("crates/data-access/src/entity_store/session.rs 必须存在：D-119 采集会话落库映射");
    // P9 Stage 1（06-003 §13.2，**O8/D-315**）：Agent/Skill 六表映射（五张 v3 新表
    // + 既有 `application::DeploymentUnit`）。必须读进来，否则门槛数不到 P9
    // （P6/P7/P8 已钉的同一课）。
    let agent_side = std::fs::read_to_string(
        workspace_root().join("crates/data-access/src/entity_store/agent.rs"),
    )
    .expect("crates/data-access/src/entity_store/agent.rs 必须存在：WP-P9 Agent/Skill 落库映射");
    let mapped = source.matches("impl EntityMapping for ").count()
        + hprof_side.matches("impl EntityMapping for ").count()
        + lock_side.matches("impl EntityMapping for ").count()
        + metric_side.matches("impl EntityMapping for ").count()
        + diagnostic_side.matches("impl EntityMapping for ").count()
        + capability_side.matches("impl EntityMapping for ").count()
        + diagnosis_side.matches("impl EntityMapping for ").count()
        + session_side.matches("impl EntityMapping for ").count()
        + agent_side.matches("impl EntityMapping for ").count();
    assert!(
        mapped >= 44,
        // 计划 §Summary 写的是「EntityMapping 实现 20 → 23」，但它同时注明
        // 「以权威门禁轮实测为准」：基线实测是 **21** 而不是 20——`Stack` 在 P4
        // 只被计进了集成测试数（+3），未计进映射分类数（Profile 侧实为 4 则）。
        // P6 取实测值 24 = 21 + P6 的 3；P7 Stage 2 再 + 3 = **27**；
        // P7 Stage 5 再 + 1 = **28**（D-119 的「守护门槛按 Stage 递增」）；
        // **P8 Stage 3 再 + 9 = 37**（计划 §Summary 写的「28 → 35」是书面值，
        // 实测 9 则而不是 7：三张复用表 hypothesis/conclusion/verification_plan
        // 都在本轮首次获得映射——已登记 **D-270**）；
        // **再 + 1 = 38**：`CollectionSessionRecord` 是 **D-119** 明文挂在本轮的
        // 那一笔（P7 清单 §4.2 第 1 条），门槛递增必须给出写侧，写侧即
        // `collector_core::contract::CollectionSession::to_record()`。
        // **P9 Stage 1 再 + 6 = 44**：06-003 §13.2 六表（五张 v3 新表 + 既有
        // `application::DeploymentUnit`，**D-259** 顺延件闭环）。
        "EntityMapping 实现只有 {mapped} 个，少于 WP-P2-001~006 + WP-P4 + WP-P5 + WP-P6 + WP-P7 + WP-P8 + WP-P9 的 44 类领域对象 \
         （身份 6 + 线程/类/方法 3 + 统一事件 1 + Profile 4（含 Stack）+ Trace/Span 2 \
          + Finding/Evidence 2 + P5 HeapObject/GcRoot/HeapGraphSnapshot 3 \
          + P6 LockEvent/LockContention/ThreadLifecycleEvent 3 \
          + P7 MetricDefinition/MetricPoint/DiagnosticTask/CapabilityProfileRow 4 \
          + P8 PerformanceBaseline/DetectionRun/PerformanceAnomaly/AnomalyEvidence \
            /DiagnosticSession/EvidenceRelation/RootCauseHypothesis/RootCauseConclusion \
            /VerificationPlanRecord 9 + D-119 CollectionSessionRecord 1）"
    );

    // 集成证据必须存在：这是把 WP-P2-001~006 从「只有单测」拉到可验收的那一份。
    let integration =
        std::fs::read_to_string(workspace_root().join("crates/data-access/tests/entity_store.rs"))
            .expect("领域对象落库集成测试必须存在（JPA-09-002 §16.1 第 4 条）");
    assert_eq!(
        integration.matches("#[test]").count(),
        // P4 WP-P4-001/002 增加 3 例（collapsed 落库往返 / 真实夹具端到端 / 两来源共用
        // 构造门），17 = WP-P2 的 14 + P4 的 3；P5 WP-P5-004 再增 3 例（heap_object /
        // gc_root / heap_snapshot），共 20 = 17 + 3；P6 Stage 2 再增 3 例（lock_event /
        // lock_contention / thread_lifecycle_event），共 23 = 20 + 3；P7 Stage 2 再增
        // 3 例（metric_definition / metric_point / diagnostic_task），共 **26** = 23 + 3；
        // P7 Stage 5 再增 2 例（能力画像行往返 / 等级列漂移反验），共 **28** = 26 + 2；
        // **P8 Stage 3 再增 11 例**（九则列对账 + 8 个往返/反验面）⇒ 28 + 11 = **39**；
        // **D-119 闭环再增 2 例**（会话投影往返 / 表结构不减不加对账）⇒ 共 **41**；
        // **POC-17 正式臂首跑再增 1 例**（17 位有效数字的 REAL 提升列往返 +
        // 数量级外漂移仍判红，登记 **D-283**）⇒ 共 **42**。
        // **P9 Stage 1 再增 4 例**（六则映射对账 1 + 版本不可覆盖 1 +
        // request_id 主键吸收 1 + deployment_unit 往返与通用状态列 1，
        // O8/**D-315**）⇒ 共 **46**。
        // 同步 `JPA-P2-首轮交付物清单` 与 `JPA-P6-首轮交付物清单` 的证据行。
        46,
        "entity_store 集成测试数量变化时必须同步 WP-P2/WP-P5/WP-P6/WP-P7/WP-P8/WP-P9 README 的证据清单"
    );
}

/// §风险表 **R-61**（关联置信度出现第二套类型）的降级手段原文：「强制复用
/// `query::correlation`；架构守护外加一条 domain 内 grep 断言防漂移」。
///
/// # 为什么禁边不够
///
/// `analysis-trace` 依赖 `jpa-kernel` 与 `jpa-domain`，所以它**有权**同时看见
/// `kernel::Confidence` 与 `relation::CorrelationMetadata`。依赖图拦得住「看不见」，
/// 拦不住「看得见却另建一枚」：一枚本地的 `enum Confidence` 或一个 `struct
/// ContentionVerdict` 在依赖图上完全合法，而它会把 §14.1 的策略上限与 §13 的
/// 观测/推断分区拆成两处真相——这正是本仓库 R-17 / R-61 反复出现的形状。
///
/// # 三条断言各守什么
///
/// 1. **置信度只有一枚**：`Confidence` / `ConfidenceLevel` 的定义只许住在
///    `crates/kernel`，domain 与 P6 的四个新 crate 内出现即判红。
///    注意 `analysis-memory::leak::Confidence` 是 P5 泄漏趋势的**分级标签**、
///    不参与关联三元组，故本条按「哪些 crate 可能被 Stage 2/5 顺手再造一枚」划界，
///    而不是全 workspace 一刀切。
/// 2. **domain 的 verdict 词汇表恰好两份**：`profile::ComparabilityVerdict`（差分
///    入口继续消费的既有类型）+ `thread::CauseVerdict`（饥饿原因，不是关联判定）。
///    集合相等而非 `<=`：第三份 `*Verdict` 就意味着有人在替关联判定另起一套说法。
/// 3. **三元组只有一个载体**：关联三元组「来源 + 关联方法 + 置信度」住在
///    [`jpa_domain::relation::CorrelationMetadata`]，P6 的四个关联对象
///    （`AsyncContextLink` / `SpanTaskRelation` / `LogicalCallRelation` /
///    `CorrelationEvidence`）必须把它**作为字段持有**，而不是抄三份字段。
#[test]
fn the_correlation_confidence_vocabulary_has_exactly_one_owner() {
    /// 递归收集一个 crate 的 `src/**/*.rs`（目录不存在时返回空，由调用方判红）。
    fn rust_files(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut stack = vec![dir.to_path_buf()];
        let mut files = Vec::new();
        while let Some(current) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        files.sort();
        files
    }

    fn read_all(files: &[PathBuf]) -> String {
        files
            .iter()
            .map(|path| {
                std::fs::read_to_string(path)
                    .unwrap_or_else(|e| panic!("{} 必须可读: {e}", path.display()))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    // 断言 1：置信度类型的唯一定义地。
    let kernel = rust_files(&workspace_root().join("crates/kernel/src"));
    assert!(
        !kernel.is_empty(),
        "crates/kernel/src 必须存在：它是置信度类型的唯一定义地"
    );
    let defining = |haystack: &str| {
        [
            "pub struct Confidence",
            "pub enum Confidence ",
            "pub struct ConfidenceLevel",
            "pub enum ConfidenceLevel",
        ]
        .into_iter()
        .map(|needle| (needle, haystack.matches(needle).count()))
        .filter(|(_, hits)| *hits > 0)
        .collect::<Vec<_>>()
    };
    let kernel_hits = defining(&read_all(&kernel));
    assert!(
        kernel_hits.iter().map(|(_, hits)| hits).sum::<usize>() >= 2,
        "kernel 必须定义 Confidence 与 ConfidenceLevel，实测 {kernel_hits:?}"
    );

    // P6 新增的落点：Stage 2 的 domain 三个模型文件 + Stage 1 建档、Stage 4/5 填充的
    // 四个 crate。逐个 crate 断言目录可读，避免「目录改名 → 空集合恒真」的空转守护
    // （这是 P5 Stage 1 已钉的「前缀命中 ≠ 实跑命中」同一教训）。
    for crate_name in [
        "analysis-thread",
        "analysis-lock",
        "analysis-trace",
        "parser-otel",
    ] {
        let files = rust_files(&workspace_root().join(format!("crates/{crate_name}/src")));
        assert!(
            !files.is_empty(),
            "{crate_name} 的 src 必须可读，否则本守护对它恒真是假通过"
        );
        let leaked = defining(&read_all(&files));
        assert!(
            leaked.is_empty(),
            "{crate_name} 内出现了第二套置信度类型定义 {leaked:?}：\
             关联三元组只许复用 jpa_kernel::Confidence / jpa_domain::relation::CorrelationMetadata"
        );
    }

    // 断言 2：domain 的 verdict 词汇表集合相等。
    let domain_files = rust_files(&workspace_root().join("crates/domain/src"));
    let domain = read_all(&domain_files);
    let mut verdicts = BTreeSet::new();
    for capture in domain.split_whitespace().collect::<Vec<_>>().windows(3) {
        // 匹配 `pub enum XVerdict` / `pub struct XVerdict`，只取类型名本体。
        if matches!(capture[1], "enum" | "struct") && capture[2].ends_with("Verdict") {
            verdicts.insert(capture[2].trim_end_matches('{').to_string());
        }
    }
    assert_eq!(
        verdicts,
        [
            "ComparabilityVerdict".to_string(),
            "CauseVerdict".to_string()
        ]
        .into_iter()
        .collect::<BTreeSet<_>>(),
        "domain 内的 verdict 类型必须恰好是这两份：ComparabilityVerdict（差分入口的\
         既有裁定，JPA-04-009 §16）+ CauseVerdict（饥饿原因，不是关联判定）。\
         多出来的那一份就是 R-61 说的第二套 verdict"
    );
    let domain_confidence = defining(&domain);
    assert!(
        domain_confidence.is_empty(),
        "domain 内定义了置信度类型 {domain_confidence:?}：它必须住在 kernel，\
         否则 serde 契约与上限比较会在两处各自演进"
    );

    // 断言 3：P6 四个关联对象把 `CorrelationMetadata` 作为字段持有。
    let trace = std::fs::read_to_string(workspace_root().join("crates/domain/src/trace.rs"))
        .expect("crates/domain/src/trace.rs 必须存在");
    // 只数**字段声明**而不数构造参数：`CorrelationEvidence::new(metadata: …)` 也是
    // `: CorrelationMetadata,` 形状，把它计进来会让守护把 5 当 4 误判红。
    let carried = trace
        .matches("pub correlation: CorrelationMetadata,")
        .count()
        + trace.matches("pub metadata: CorrelationMetadata,").count();
    assert_eq!(
        carried, 4,
        "P6 的关联对象必须逐个持有既有的 CorrelationMetadata 字段，实测 {carried} 处：\
         AsyncContextLink / SpanTaskRelation / LogicalCallRelation / CorrelationEvidence\
         少一处就说明有人在抄三元组的字段而不是复用类型"
    );
    // 反向：P6 模型文件确实会直接带一枚置信度（`lock_event.confidence` 是 §17 的
    // 一列，`LockEvent::promoted()` 必须能读到一个标量），所以禁的不是「有字段」
    // 而是「字段换了类型」：每一处 `pub confidence:` 都必须写 `kernel::Confidence`。
    // 一旦有人新增 `pub confidence: MyGrade`，两处的比值就会失配。
    for file in ["trace.rs", "lock.rs", "thread.rs", "quality.rs"] {
        let path = workspace_root().join(format!("crates/domain/src/{file}"));
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} 必须可读: {e}", path.display()));
        let declared = source.matches("pub confidence: ").count();
        let reused = source.matches("pub confidence: Confidence,").count();
        assert_eq!(
            declared, reused,
            "{file} 里有 {declared} 个 `pub confidence:` 字段但只有 {reused} 个复用\
             kernel::Confidence：多出的那一枚就是 R-61 的第二套置信度结构"
        );
        let ceilings = source.matches("pub ceiling: ").count();
        let reused_ceilings = source.matches("pub ceiling: ConfidenceLevel,").count();
        assert_eq!(
            ceilings, reused_ceilings,
            "{file} 里的置信度上限必须写 kernel::ConfidenceLevel，实测 {ceilings} vs {reused_ceilings}"
        );
    }
}

/// `Cargo.lock` 的 `[[package]]` 块扫描：name -> (version, 是否带 `source`)。
///
/// 手写行级扫描而不引入 toml 解析依赖，两个理由：计划 **O7** 的零新增外部依赖
/// 白名单只有 `serde_yaml_ng` 与 `pdf-writer` 两项，为一条守护加第三项不成比例；
/// 而 lock 是 cargo 自动生成的，`[[package]]` 一律顶格、键序固定。注意文件开头的
/// `version = 3` 出现在第一个块之前，不落入任何块；依赖列表里的内联表带缩进，
/// 也不会误命中顶格前缀。
fn load_lock_packages() -> BTreeMap<String, (String, bool)> {
    let path = workspace_root().join("Cargo.lock");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} 必须可读: {e}", path.display()));
    parse_lock_packages(&text)
}

/// 上述扫描的可注入内核。抽出来的唯一目的：让「扫错了」这一分支能被真跑验证——
/// 直接改真 `Cargo.lock` 是做不到的，`cargo test` 会在跑用例之前重新求解并把锁写回去，
/// 于是端到端的失败分支会自愈（登记于入口文档 **D-344** 同族的「不能自证的守护要拆
/// 到能自证的粒度」）。
fn parse_lock_packages(text: &str) -> BTreeMap<String, (String, bool)> {
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    for line in text.lines() {
        if line == "[[package]]" {
            blocks.push(Vec::new());
        } else if let Some(last) = blocks.last_mut() {
            last.push(line);
        }
    }
    let mut out = BTreeMap::new();
    for block in &blocks {
        let mut name = None;
        let mut version = None;
        let mut external = false;
        for line in block {
            if let Some(value) = line.strip_prefix("name = ") {
                name = Some(value.trim_matches('"').to_string());
            } else if let Some(value) = line.strip_prefix("version = ") {
                version = Some(value.trim_matches('"').to_string());
            } else if line.starts_with("source = ") {
                external = true;
            }
        }
        if let (Some(n), Some(v)) = (name, version) {
            out.insert(n, (v, external));
        }
    }
    out
}

/// Stage 8e（计划 §Stage 8 / WP-P9-012 的「bump 2.0.0」，入口文档 **C5** 与 **O2**）：
/// 版本号必须单点——`cargo metadata` 声明的成员版本与 `Cargo.lock` 的锁定版本逐包
/// 相等，且 bump 不得波及任何第三方锁。
///
/// 为什么这条值得钉住：本轮 bump 用的是 `cargo update --workspace`，而不是对 lock 做
/// 全文替换。实测 bump 前 lock 里有 43 处 `version = "0.5.0"`，其中只有 40 处是工作区
/// 成员，另外三处属于 `foreign-types` / `glutin-winit` / `heck`。一次
/// `sed -i 's/0.5.0/2.0.0/g' Cargo.lock` 会把这三枚第三方锁一起改掉，而「锁里出现清单
/// 里不存在的版本」这种不一致在开发机上不会响，只会在下游以解析失败的形式炸开。
/// 反方向的同一类事故（改了 `Cargo.toml` 却忘记重新求解 lock）由断言 2 抓住。
#[test]
fn cargo_lock_versions_match_the_workspace_members() {
    let metadata = workspace_metadata();
    let lock = load_lock_packages();

    // 断言 1：成员集合 == lock 里的本地条目集合（无 `source` 即 path 依赖）。
    // 成员数量不在此重复断言：名单与 40 这个数由
    // `the_nine_planned_crates_are_all_present` 单点持有，这里再抄一遍字面量只会
    // 多造一处需要同步演进的地方。
    let members: BTreeSet<String> = metadata.packages.iter().map(|p| p.name.clone()).collect();
    let local: BTreeSet<String> = lock
        .iter()
        .filter(|(_, (_, external))| !*external)
        .map(|(name, _)| name.clone())
        .collect();
    assert_eq!(
        members,
        local,
        "工作区成员与 Cargo.lock 的本地条目集合不相等，只在一侧出现的有 {:?}：成员侧多出来说明 \
         lock 没跟上新增包，lock 侧多出来说明有包被移出了工作区而锁没清理",
        members.symmetric_difference(&local).collect::<Vec<_>>()
    );

    // 断言 2：逐包版本一致，且全工作区只有入口 crate 自报的这一枚版本。
    let workspace_version = env!("CARGO_PKG_VERSION");
    for package in &metadata.packages {
        let (locked, _) = lock
            .get(&package.name)
            .unwrap_or_else(|| panic!("{} 在 Cargo.lock 里没有条目", package.name));
        assert_eq!(
            locked, &package.version,
            "{}：Cargo.lock 锁的是 {locked}，清单声明的是 {}。分叉意味着 bump 之后忘了用 \
             `cargo update --workspace` 重新求解——正确做法是让 cargo 写 lock，不是手改它",
            package.name, package.version
        );
        assert_eq!(
            locked, workspace_version,
            "{} 锁在 {locked}，而版本单点是 {workspace_version}：成员全部继承 \
             `[workspace.package] version`，出现第二枚就意味着九版本对象与产物自报会分叉",
            package.name
        );
    }

    // 断言 3：第三方锁不得被 bump 带走。用计数而不是点名三枚包加旧版本号：点名会把
    // 「0.5.0」这枚已过期的数字永久钉进守护，下次 bump 又得改；「锁里落在工作区版本上
    // 的条目数 == 成员数」是不依赖历史数字的等价判据。
    let at_workspace_version = lock
        .iter()
        .filter(|(_, (version, _))| version == workspace_version)
        .count();
    assert_eq!(
        at_workspace_version,
        members.len(),
        "Cargo.lock 里有 {at_workspace_version} 枚包锁在 {workspace_version}，成员只有 {} 枚：\
         多出来的那一枚就是全文替换式 bump 误伤的第三方锁（本轮 bump 前实测为 \
         foreign-types / glutin-winit / heck 三枚）",
        members.len()
    );
}

/// 钉住上面的 lock 扫描器本身：它必须把「本地包 / 第三方包」分对，并且不被两处
/// 噪声带偏——文件头的 `version = 3`（不属于任何包）与依赖列表里的内联表。
///
/// 这条是断言 3 的失败分支证明：如果扫描器把带 `source` 的块也算成本地条目，
/// 或者把 `version = 3` 读成一枚包，上面的守护就会绿得没有意义。
#[test]
fn lock_scanner_separates_local_packages_from_third_party_ones() {
    let synthetic = "# This file is automatically @generated by Cargo.\n\
         version = 3\n\
         \n\
         [[package]]\n\
         name = \"jpa-kernel\"\n\
         version = \"2.0.0\"\n\
         dependencies = [\n\
         \t\"libc\",\n\
         ]\n\
         \n\
         [[package]]\n\
         name = \"heck\"\n\
         version = \"0.5.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"9442d49…\"\n\
         \n\
         [[package]]\n\
         name = \"vendor-moved\"\n\
         version = \"2.0.0\"\n\
         source = \"git+https://example.invalid/x#deadbeef\"\n\
         dependencies = [\n\
         \t{ name = \"jpa-kernel\", version = \"2.0.0\" }\n\
         ]\n";
    let parsed = parse_lock_packages(synthetic);

    // 文件头的 `version = 3` 不得被读成一枚包（否则集合比对会多出一个空名条目）。
    assert_eq!(
        parsed.len(),
        3,
        "合成 lock 只有三枚包，实测读到 {:?}",
        parsed.keys().collect::<Vec<_>>()
    );
    assert_eq!(parsed.get("jpa-kernel").map(|(_, e)| *e), Some(false));
    assert_eq!(parsed.get("heck").map(|(_, e)| *e), Some(true));
    // 第三方也可能天然落在同一枚版本上：区分本地/第三方靠 `source` 行，
    // 不靠版本号——这正是断言 3 能同时抓住误伤又不把自然同版本误判的前提。
    assert_eq!(parsed.get("vendor-moved").map(|(_, e)| *e), Some(true));
    assert_eq!(
        parsed.get("heck").map(|(v, _)| v.as_str()),
        Some("0.5.0"),
        "块内的 version 必须属于它所在的块，不能泄漏到下一块"
    );
    // 依赖列表里的内联表 `{ name = …, version = … }` 带缩进，不得被当成块字段：
    // 若误读，vendor-moved 的版本会被后面的内联表覆盖。
    assert_eq!(
        parsed.get("vendor-moved").map(|(v, _)| v.as_str()),
        Some("2.0.0")
    );
}
