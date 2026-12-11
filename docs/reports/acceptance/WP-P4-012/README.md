# WP-P4-012 方法性能差分 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-012`（实现版本、时间窗口和基线差异分析）为准。规范来源 `JPA-02-003` §12（可比性四态、差异轴、归一化策略、基线契约）、§8.5（不得用零代替未知）、`JPA-04-008` §10（方法级差分）。计划 §Stage 4.3 的硬裁定是：**第一步即可比性判定**，`NOT_COMPARABLE` 时只出结论不出数字。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-method/src/diff.rs`（864 行，lib 内 `diff::` 5 用例）。公开面：`DiffKind`（`Version` / `TimeWindow` / `Baseline`，`SPEC_LEN = 3` + `ALL`）、`NodeState`（`PresentOnBoth` / `Added` / `Removed` / `Absent` 四态）、`Side`（把「在图里」与「有这个指标的值」拆成两个字段）、`Denominators`（`new` / `is_usable` / `into_normalization` / `normalized`）、`DiffRow`（`ratio` / `emerged_from_zero`）、`MethodDiff`（`verdict` / `assessment` / `normalization` / `comparison` / `block_reason` / `may_publish_numbers` / `rows` / `added` / `removed` / `conclusion`）、`Differ`（`compare` / `with_denominators` / `with_exhaustive` / `escalate` / `diff_graphs` / `diff_values`）。可比性契约本身在 domain（`ComparabilityVerdict` / `ComparisonDimension` / `ProfileBaseline` / `ProfileComparison` / `NormalizationStrategy`，Stage 5.0 落），本包只做方法级消费，**不在本层复写四联闸**——复写就会有两套判据。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_analysis_method` lib 26 passed / 0.00 s**（其中 `diff::` 5）、**`crates/analysis-method/tests/diff.rs` 10 passed / 0.00 s**。同轮上游契约绿：`jpa_domain` lib 195 passed、`jpa_domain` `tests/enum_cardinality.rs` 19 passed、`jpa_domain` `tests/serde_contract.rs` 绿（`ComparabilityVerdict` 的四态基数被登记）。全库同轮 1 843 / 95 / 5 ignored / 0 failed；增补轮见清单 §1.2 的 P4R1。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 三类入口 | `the_three_entry_points_are_the_three_named_in_the_plan`（lib） | `DiffKind::ALL` 恰为版本 / 时间窗口 / 基线三个（数量+名字都被断言），并且各自必然带来的差异轴与定档符合模块头的三行表：版本 → `ApplicationVersion` → `COMPARABLE_WITH_WARNING`（看版本影响正是目的，判不可比等于禁掉 §12.2）；时间窗口 → `SamplingWindow` → `NORMALIZATION_REQUIRED`（两侧窗口长度不同，原始 count/weight 不可直接比，§13.4）；基线 → 无必然轴，由两份基线证据决定 |
| 可比性前置 | `a_cpu_profile_never_diffs_against_a_wall_clock_profile`、`conflicting_weight_semantics_downgrade_to_not_comparable`、`an_unstated_profile_type_never_proves_comparability` | CPU 与 wall-clock 差分直接判不可比；`WeightSemantics` 冲突把结论下调到 `NOT_COMPARABLE`；**「没人声明过 profile type」不等于「两侧相同」**——缺证据只能落到不确定态而不是放行（这是最容易被写成默认放行的地方） |
| 差异轴披露 | `a_different_runtime_environment_flags_the_jvm_parameter_axis`、`an_undeclared_axis_is_disclosed_as_uncertainty_not_as_a_difference` | 运行环境不同必须点名 `JvmParameters` 轴（不是笼统的「不可比」）；未声明的轴被披露为不确定性而不是被算成差异——反向的「用沉默冒充可比」同样被禁 |
| 分母与归一化 | `denominators_must_be_positive_finite_and_sourced`（lib）、`a_time_window_diff_needs_a_declared_denominator`、`a_workload_difference_cannot_be_masked_by_a_duration_denominator` | 分母必须正、有限、**且写明来源**（`NormalizationStrategy` 的分母来源字段）；时间窗差分没声明分母就不出归一化值；负载有差异时用「不含负载量的时长分母」去掩盖它，会被 domain 的四联闸直接拒（本用例断言的就是那道拒绝被传导到 `may_publish_numbers() == false`） |
| 缺失 ≠ 零 | `presence_and_value_are_two_different_facts`（lib）、`an_incomplete_side_reports_absence_not_disappearance`、`an_unavailable_metric_stays_none_instead_of_becoming_zero`（lib） | `Side::present` 与取值是两个事实；只有该侧图**穷尽**时缺失才是 `Removed`，否则一律 `Absent` 且**不产生差值**（`Differ::with_exhaustive` 的两个开关就是为此存在）；某指标在该节点无证据时保持 `None` 而不换算成 0（§8.5） |
| 零基线与不造数 | `emergence_from_zero_gives_a_direction_but_no_multiplier`、`a_version_diff_warns_but_still_produces_numbers` | 从 0 出现只能报「新增 + 方向」，不能报倍数（除零伪造成无穷大是差分最常见的谎）；版本差分只出警告但仍出数字，与 §12.3 的定档一致 |
| 身份维度前提 | `overloaded_methods_keep_separate_identities_and_a_missing_descriptor_stays_unresolved`（在 identity 侧）等 | 差分的合并键是 `MethodIdentity`，因此 WP-P4-010 的裁决口径直接决定差分粒度——重载不被并成一个、缺描述符者不参与逐身份配对 |
| **真实格式**（`tests/real_format.rs`） | `a_real_chain_difference_reports_a_removal_without_inventing_numbers` | 在真实 GD-S02 链之间做基线差分：`verdict == Comparable`；消失行 `candidate` 为 `None`（不是 0）且 Δ 恰等于取负的真实样本数；全部 Δ ≤ 0；变小行数恰等于被丢链上的不同身份数；PresentOnBoth 行的 \|Δ\| ≤ 被丢样本总数；**`InvocationCount` 口径下一行都不产出** |

## 4. 测试数据版本

**① 规则层（10 例，不读夹具）**：`tests/diff.rs` 经 `tests/common/mod.rs` 手搭两份 `ProfileBaseline` 与两张 `CallGraph`。理由：九类差异轴（CPU / JDK / JVM 参数 / 负载 / 采样频率 / 采集器 / ProfileType / 窗口 / 符号能力）要凑出「恰好差一根轴」的组合，真实夹具里不存在这种成对样本（`tests/fixtures/` 没有同一负载的两次不同 JVM 参数采集）。期望值是**结论态**（四态之一）与**是否出数**，写在用例里且不来自被测函数返回值。

**② 真实格式层**：`tests/real_format.rs` 的差分用例把真实 JFR 栈链拆成两侧（基线 = 全部 3 条，候选 = 丢掉唯一含 `hotMid` 的那条），被丢链的真实样本数与「被丢链上的不同身份数」都从 `poc/reports/data/POC-05-real-chains.txt` 现算，而该文件的 `distinct=3` / `total=10371` / `10369-1-1` 三组数由 **JDK 官方 `jfr` 工具**独立复核过（命令与输出见 `docs/reports/acceptance/WP-P4-010/evidence/jfr-tool-crosscheck.txt`）。依计划 §Stage 0 纪律「PoC 与产品代码共享数据、不共享代码」，只读数据不依赖 PoC crate。

**一条必须留档的实现级踩坑**（它改变了用例构造）：差分两侧若**各建一份** `SymbolContext`，同一个类会因 `SymbolContext::new(jvm())` 里的 `JvmInstanceId::new()` 是 UUIDv7（时间+随机）、叠上 `definition_version` 按下标分配，而被归到不同身份上 ⇒ 身份键完全不相交。首轮实测就是这样红的：期望「1 个身份消失」，实得 6 个。根因不是差分逻辑，而是**证据上下文没对齐**——`ClassIdentity` 四分量（`crates/domain/src/class.rs:160-169`）全参与合并。修法是在用例里加 `shared_context()` 令两侧共用同一份绑定。这件事本身就是 §12.3「可比性」在实现层的镜像：合并键不稳时，差分自己会先骗人，而且是往「差异很大」的方向骗。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-analysis-method --all-features`。规则层用例是纯函数。真实层用例含一次文件读，且因构造 `SymbolContext` 会碰 UUIDv7——可复现的是逐身份明细的**标签序列与 Δ 数值**，不是 UUID。差分结论跨轮稳定的前提是绑定表一致，这一条由 §4 末段保证。

## 6. 性能数据

同轮日志：`jpa_analysis_method` lib 26 用例 **0.00 s**、`tests/diff.rs` 10 用例 **0.00 s**、`tests/real_format.rs` 4 用例 **0.00 s**。差分是两侧节点键的**一次有序合并**（两侧键各自已按 `(权重降序, sort_text 升序)` 排好），复杂度随两侧身份并集数而非样本数增长；`MethodDiff::rows()` 在不可比时直接返回空切片，不做「算完再丢」的浪费。未设绝对时延门槛（属计划 §6.4 之外，登记为限制）。

## 7. 已知限制

1. **本包尚无产品出口**（⇒ 清单偏差 **D-64**）：`Differ` 不被 `crates/application` 引用，CLI/桌面上没有方法级差分视图。与 WP-P4-009 的火焰图差分是两套独立实现（一个在 `visualization::diff` 做节点匹配着色，一个在本包做身份级明细），共用 domain §12 契约而不共用代码——这是刻意的，避免可视化层与身份层互相牵连。
2. **CLI 的跨数据集差分只出结论**（⇒ 清单偏差 **D-63**）：`jpa cpu analyze --diff` 在两个数据集之间只做可比性判定与轴披露，不产出逐身份 Δ 表，因为跨数据集的绑定证据（ClassLoader / 类定义版本）在 P4 首轮的落库路径里不齐全（⇒ **D-65**）。
3. **真实输入上逐身份差分无行可出**：这不是判定过严而是身份缺失的直接后果——两侧节点都落在 `Unresolved` / `Anonymous` 上时，按身份配对没有可采信键。§4 的真实层用例是**注入绑定证据**后跑的，因此它证明的是「配对与 Δ 口径正确」，不证明「产品路径今天能出方法差分表」。
4. **`Absent` 与 `Removed` 的区分依赖调用方如实声明穷尽性**（`with_exhaustive`）。调用方若把不穷尽的一侧谎报为穷尽，本包无法反证——来源侧的完整性标记（`ParseReport.confidence_limit` / `OutcomeCounts`）在 WP-P4-002 有，但把那个标记自动接到这里的开关没接（属下一轮出口工作）。
5. 差分方向只有「基线 → 候选」单向；三向（A/B/C 两两）与滑动窗口批量差分未做（§12.2 未要求，登记为范围）。

## 8. 验收结论

**ACCEPTED（带 §7 限制，范围按 §本文开头的项目内裁定）**。判定关键在 §16.3 第 3/5/8 条：本包不是「只验正常路径」——10 例集成用例里 7 例是负例（不可比、缺分母、掩盖负载差、不穷尽侧、零基线、语义冲突、未声明 profile type），且 `NOT_COMPARABLE` 时的规定动作是**逐身份明细也恒空**（只拦汇总不拦明细等于没拦）；关键语义与 `JPA-02-003` §12.1~§12.4 逐条对齐，四联闸复用 domain 而不复写。§4 末段那条踩坑记录是本包最有价值的部分之一：它把「可比性」从一句口号变成了能被上下文构造方式直接破坏、也就能被用例守住的性质。**§7 第 1~3 条是本包不进产品可见面的原因**，写成偏差而非沉默。
