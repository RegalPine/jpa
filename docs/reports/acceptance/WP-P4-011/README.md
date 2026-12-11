# WP-P4-011 方法调用分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-011`（实现调用树、调用图、Self / Total 和调用关系类型）为准。规范来源 `JPA-04-008` §6（边类型与建边条件）、§7（树/图两视图与调用上下文）、§12.1（递归三分类）、`JPA-02-003` §18.3-4（样本数 ≠ 调用次数）、§8.5（不得用零代替未知）。计划 §Stage 4.2 的硬裁定是：折叠用 `Method::should_collapse_in_attribution()`（synthetic / bridge），且**递归与数据环路必须可区分**。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-method/src/callgraph.rs`（1 288 行，lib 内 `callgraph::` 6 用例）。公开面：`CallAnalyzer`（`absorb_stack` / `absorb_sample` / `collapse` / `deepest_recursion` / `context_count`）、`CallTree`（`node` / `path_to` / `occurrences`）、`CallGraph`（`keys` / `callees_of` / `callers_of` / `caller_count` / `cycles` / `recursive_cycles` / `cycles_without_recursion` / `paths_between`）、`NodeKey::{Method, Anonymous, Unresolved}`、`CallEdgeKind`（§6.4 八类，`SPEC_LEN = 8` + `ALL` + `tag()`）、`RecursionKind`（§12.1 三类）、`EdgeConfidence` / `ConsistencyEvidence`、`WeightSum` + `WeightRejection`、`NodeMetrics`。依赖仅 `jpa-kernel` + `jpa-domain`（同 WP-P4-010，`tests::crate_does_not_reach_the_cpu_analysis_layer` 断言禁 `jpa_analysis_cpu::`）。

**与 WP-P4-005 的分工**（避免同一职责两处实现）：CPU Profile 的 Self/Total 聚合在 `analysis-cpu::metric`（按帧链做，输出热点表），本包的 Self/Total 挂在**身份节点**上（`NodeMetrics::{self_weight, total_weight, self_samples, sample_count}`），供 caller/callee 与路径查询用。两者的合并键不同（帧 id vs `MethodIdentity`），因此不是重复建模；这点在 `crates/analysis-cpu/src/metric.rs` 与本模块的头注释里各写了一次。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_analysis_method` lib 26 passed / 0.00 s**（其中 `callgraph::` 6）、**`crates/analysis-method/tests/callgraph.rs` 13 passed / 0.00 s**。同轮上游契约绿：`jpa_domain` lib 195 passed。全库同轮 1 843 / 95 / 5 ignored / 0 failed；本包增补后的四式见清单 §1.2 的 P4R1 增量轮（新增 `tests/real_format.rs` 4 例中有 2 例直接驱动建树器）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 边类型基数 | `edge_kinds_are_the_eight_from_s6_4`（lib） | `CallEdgeKind::ALL` 的**数量与八个大写标签**逐一对齐 `JPA-04-008` §6.4（`SYNCHRONOUS_CALL` … `UNKNOWN_RELATION`），新增或改名即红——报告层引用的是标签文本，不是枚举名 |
| 建边条件 | `a_stack_edge_carries_all_six_confidence_components`、`temporal_proximity_alone_never_builds_an_edge`（lib） | 一条边必须带满 `EdgeConfidence` 的六分量才可建立；「两方法在相近时间执行」被 `ConsistencyEvidence::temporal_only()` 显式判为**不足以建边**（§6.5 末句直接禁令），并且 `refusal()` 把拒绝理由做成可断言的文本 |
| Self / Total | `total_is_not_inflated_by_recursion_depth`、`a_stack_without_weight_stays_count_only`、`invocation_count_stays_unknown_without_counter_evidence`（lib） | 同一身份在一条栈里递归出现三次，图侧 `sample_count` 仍是 1、`total_weight` 仍是该样本的权重（不按深度乘）；树上三个层级各计一次（`tree.len()` 与 `occurrences()` 分别断言）；无权重样本只有 count 没有 weight，`value()` 出 `None` 而不是 `Some(0.0)`；**`invocations` 在没有计数器证据时永远保持 `None`**——样本数不得被换算成调用次数（`JPA-02-003` §18.3-4） |
| 跨语义相加禁令 | `weights_never_add_across_units_or_semantics`、`a_weight_sum_never_adds_across_units_or_semantics`（lib） | `WeightSum::absorb` 在 unit 或 `WeightSemantics` 不一致时返回 `WeightRejection` 并计入 `refusals()`，节点值保持原样——把 `JPA-02-003` §18 的唯一可加性判据接到调用图上，而不是在调用图这层另立一套 |
| 递归 vs 数据环路 | `direct_recursion_is_labelled_as_such`、`two_identities_repeating_on_one_stack_are_mutual_recursion`、`three_distinct_identities_between_repeats_are_indirect_recursion`、`an_aggregated_cycle_is_not_reported_as_recursion`、`a_repeated_identity_on_one_stack_keeps_its_levels` | 直接递归（父即同身份）、互递归（中间隔 1 个）、间接递归（中间隔 ≥2 个）三类各一条正例；**聚合图上出现的 a→b→c→a 环**只有当它在**单条栈内**造成身份重演时才算递归，否则只进 `cycles()` 而不进 `recursive_cycles()`（`an_aggregated_cycle_...` 同时断言这两行数）——这正是计划点名的「递归与数据环路必须可区分」 |
| 折叠归因 | `collapsing_a_bridge_frame_moves_attribution_to_the_caller`、`a_method_without_an_admissible_identity_cannot_be_registered_for_collapsing` | 折叠只认 `Method::should_collapse_in_attribution()`（synthetic / bridge），折叠后权重上移到调用方且 `tree.collapsed_nodes` 记账；**没有可采信身份的方法不得被登记折叠**（缺描述符即退化为「类名 + 方法名」→ 无身份 → `collapse()` 返回 0），否则折叠会变成第二种冒充身份的路子 |
| 两视图与查询 | `tree_and_graph_are_two_distinct_views`、`every_edge_carries_its_stack_evidence`、`a_java_to_native_neighbour_is_a_native_transition`、`node_keys_sort_deterministically_and_label_themselves`（lib） | 树保留层级（同一身份可有多个节点，`context_count()` 即调用上下文数 §7.3），图做跨栈聚合；每条边带来源 `StackId` 证据可回溯；Java→native 相邻被判为 `NativeTransition`；节点排序按 `(权重降序, sort_text 升序)` 且 `NodeKey` 自述标签，保证跨轮可复现 |
| **真实格式**（`tests/real_format.rs`） | `real_chains_build_a_tree_whose_weight_matches_the_independent_jfr_total` | 用真实 GD-S02 栈链建树：树根 `total_weight` 之和**恰等于 JDK `jfr` 工具独立报出的 10371**；从不作为叶子的方法 `Self` 为 `None`；`invocations` 全为 `None`（§18.3-4）；进入图的节点必须是可采信身份且标签带描述符；同输入两遍建树键序逐元素相同 |

## 4. 测试数据版本

**① 规则层（13 例，不读夹具）**：`tests/callgraph.rs` 经 `tests/common/mod.rs` 手搭 `Frame` / `Stack` / `Sample` / `Method`。理由是深栈、递归、环路、bridge/synthetic 折叠这四类结构在真实夹具里**不存在**——`poc/reports/data/POC-05-real-chains.txt` 只有 3 条链、最大深度 6、**无任何身份重演**（`jfr print` 复核同样只有 10369/1/1 三种形状），拿它当输入无法区分三类递归。故这些用例断言的是**规则**，期望值写在用例里且不来自被测函数返回值。

**② 真实格式层**：`tests/real_format.rs` 的建树用例吃真实 JDK 21 JFR `jdk.ExecutionSample` 栈链（`distinct=3` / `total=10371`，源头 `tests/fixtures/jfr/GD-S02-jdk21-darwin-arm64-cpu/raw/recording.jfr`，Chunks 1 / Duration 30 s），期望值由 JDK 官方 `jfr` 工具独立给出（`jfr summary` 报 10371 条、`jfr print` 聚合出 10369/1/1），两条命令与输出见 `docs/reports/acceptance/WP-P4-010/evidence/jfr-tool-crosscheck.txt`（010/011 共用同一份取证，不重复落盘）。依计划 §Stage 0 纪律「PoC 与产品代码共享数据、不共享代码」，只读 PoC 的数据文件、不 path 依赖 `poc-05-profile`。

**必须写清的一处数据让步**：真实层用例为了能让节点进图，给帧**注入了** `()V` 描述符与 ClassLoader 绑定（`tests/common::java_frame`）。这证明的是「建树器在真实链形状上权重守恒、不造未知」，**不证明**「产品路径读真实 Profile 能得到身份节点」——后者见 §7 第 2 条。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-analysis-method --all-features`。规则层用例是纯函数（无 IO / 无时钟 / 无随机，HashMap 遍历不参与输出）。真实层用例含一次文件读且会构造 `SymbolContext`（内含 `JvmInstanceId::new()`，UUIDv7）——可复现的是**输出键的标签序列**而非 UUID 本身，用例正是按标签序列做两遍比较的。

## 6. 性能数据

同轮日志：`jpa_analysis_method` lib 26 用例 **0.00 s**、`tests/callgraph.rs` 13 用例 **0.00 s**、`tests/real_format.rs` 4 用例 **0.00 s**。三处复杂度都被有意压过：`paths_between` 带 `limit` 参数（不做无界 DFS）、`cycles()` / `recursive_cycles()` 只在聚合图上跑一次并缓存、Top-N 排序在 `keys()` 出口做而不在每次 `absorb` 内做。节点数上界随**唯一身份数**而非样本数增长（与 WP-P4-005 的键基数口径一致）。本包未设绝对时延门槛（属计划 §6.4 之外，登记为限制）。

## 7. 已知限制

1. **本包尚无产品出口**（⇒ 清单偏差 **D-64**）：与 WP-P4-010 同因——`jpa-analysis-method` 无任何消费者，`jpa cpu analyze` 的调用栈热点来自 `analysis-cpu` 的帧链路径，不经过本包的 `CallGraph`。
2. **真实输入上调用图里没有身份节点**（⇒ 清单偏差 **D-65**）：产品路径的两条来源都不产出可采信身份（collapsed 不填 descriptor/ClassLoader，见 `crates/data-access/src/entity_store/profile.rs:465-478`；JFR 路径不建 `JavaFrameIdentity`），所以按现状喂真实 Profile 进 `CallAnalyzer`，节点只会落在 `NodeKey::Unresolved` / `Anonymous` 上。调用图在真实数据上仍然可用（权重守恒、未知不补零都由真实层用例证过），但「按方法身份看 caller/callee」这一卖点首轮兑现不了。
3. **八类边只实际产出两类**：`classify_edge()`（`callgraph.rs:1086-1098`）只返回 `SynchronousCall` 与 `NativeTransition`。异步提交 / 异步执行 / 回调续接 / Future 续接 / 反射调用这五类需要事件侧证据（`JPA-04-008` §6.4 的语义前提），而 P4 首轮的 Profile 来源里没有；`UNKNOWN_RELATION` 同理保留但未产出。枚举与标签已冻结（§3 第 1 行），**没有把「判不出来」伪装成「同步调用」**——这是本条限制成立的前提。
4. **差分侧的合并键依赖外部绑定**：两侧共用 `SymbolContext` 才能得到可比的身份键（`tests/common/mod.rs` 的 `context_for` 注释已写死这条约束）。跨进程/跨数据集比对需要先从库里把绑定证据读回，属 D-64 出口缺失的直接后果（WP-P4-012 §4 记录了首轮踩坑实例）。
5. 折叠表由调用方经 `collapse(&[Method])` 传入，本包不做 synthetic/bridge 的**自动识别**（识别需要方法元数据，来源侧缺字段时宁可不折）。

## 8. 验收结论

**ACCEPTED（带 §7 限制，范围按 §本文开头的项目内裁定）**。判定关键在 §16.3 第 4/5/6/8 条：真实 GD-S02 链上权重守恒（对第三方工具读数）、异常路径各有独立用例（无权重样本、不可采信身份不得折叠、跨 unit/semantics 相加被拒、聚合环不当作递归、时间邻近不建边），且关键语义与 `JPA-04-008` §6/§7/§12.1、`JPA-02-003` §18.3-4 逐条对齐。本包的 ACCEPTED **只覆盖库能力**：调用树/图两视图、Self-Total 的身份侧口径、递归三分类与环路区分、折叠归因上移。§7 第 2、3 条是本包不进产品可见面的原因，写成偏差而非沉默。
