# JPA-ADR-008：在线能力与证据状态口径

- **状态**：ACCEPTED（待用户复核）
- **日期**：2026-12-04
- **决策者**：P7 Stage 0.2（在线监控与运行时诊断入口裁定）
- **依据**：`JPA-09-004 §16.4`（POC-13 七态词表）、`JPA-09-004 §24.4`（在线诊断门禁）、`JPA-ADR-003 D3/D6`（证据质量七态与原因计数）、`JPA-02-002 §21.1`（容器维度记 UNAVAILABLE 的先例）
- **既有实现锚点**：`crates/kernel/src/quality.rs:15`（`QualityState` 七值 + `ALL: [..; 7]`）、`crates/domain/src/capability.rs:28`（`pub type CapabilityState = QualityState`）、`:38`（`UnavailableReason` 七值含 `#[default] NotApplicable`）、`:93`（`ProbeValue` 不变量）、`:147`（`unprobed()` = `Unknown` + `OutOfScope`）、`:211`（`CapabilityKind::ALL` 16 值）、`POC-02` 实测输出（`poc/reports/data/POC-02-summary.txt`）
- **关联**：`JPA-P7-入口门禁判定与合规偏差.md` §0.3 冲突裁定第 3 条、WP-P7-002 / 003 / 004 / 012、`JPA-07-009 §3.4`（禁止第二套状态枚举）
- **要素完整性**：按 `JPA-09-004 §23.1` 九要素记录

---

## 1. 决策背景

仓库里现在同时存在**三套七值大写词表**，且它们度量的不是同一个东西：

| 词表 | 出处 | 度量对象 | 落地状态 |
|---|---|---|---|
| SUPPORTED / PARTIALLY_SUPPORTED / UNSUPPORTED / UNAVAILABLE / PERMISSION_DENIED / NOT_DETECTED / UNKNOWN | `JPA-09-004 §16.4`（POC-13 每能力项输出） | **支持度**（这个 JVM 能不能干这件事） | **只有规范文字，代码与 PoC 里零落地**（全仓 grep 三个独有词 `PARTIALLY_SUPPORTED` / `NOT_DETECTED` / `PERMISSION_DENIED` 在 `crates/` 与 `poc/` 均为 0 命中） |
| VERIFIED / OBSERVED / INFERRED / USER_PROVIDED / CONFLICTED / UNAVAILABLE / UNKNOWN | `JPA-ADR-003 D3` = `kernel::QualityState` | **证据质量**（这条结论是怎么来的、有多硬） | **已落地**，且 `CapabilityState` 就是它的别名 |
| `security::Capability` 九值 + `UnavailableReason` 七值 | `crates/security`、`crates/domain` | 授权面 / 不可得原因 | 已落地 |

P7 要交 WP-P7-002（Capability Detection，对 16 个 `CapabilityKind` 逐个探测并落 `capability_profile`）与 POC-13（逐能力臂出 §16.4 七态表）。**照字面各做各的，就会建出第二套状态枚举**——那与 P6 起沿用的「同一事实不得在两处维护」纪律（PD-11 族，`JPA-07-009 §7.4` 的三件套同步要求同源）相冲突，也会让同一个 JVM 在报告里出现两个互不相通的结论。

## 2. 待解决问题

| # | 问题 | 答案形态 |
|---|---|---|
| Q1 | §16.4 七态是否新建枚举 | 结论 + 依据 |
| Q2 | 支持度与证据质量如何在同一份数据上共存 | 投影方向（谁派生谁） |
| Q3 | `PERMISSION_DENIED` 与 `UNAVAILABLE` 的边界（P7 大量权限失败是构造面触发的） | 逐条映射行 |
| Q4 | `NOT_DETECTED` 与既有「未探测 vs 探测后不可得」区分的对应关系 | 映射行 + 不变量 |
| Q5 | 投影结果是否落库（两处维护风险） | 落库口径 + 一致性断言 |

## 3. 可选方案

| 代号 | 描述 | 结论 |
|---|---|---|
| **A** | 按 §16.4 字面新建 `CapabilitySupport` 七值枚举，与 `CapabilityState` 并列，探测时二选一填写 | **拒绝**——同一事实两处维护，且必然出现「state=VERIFIED 但 support=UNKNOWN」这类自相矛盾的行 |
| **B** | 不建任何新类型，PoC 报告直接把 `QualityState` 的七个名字印成 §16.4 表 | **拒绝**——词对不上：§16.4 要 `PERMISSION_DENIED` / `NOT_DETECTED`，`QualityState` 没有；而 `UNAVAILABLE` 在两套词表里含义不同（前者=环境暂不可用，后者=证据类别）。硬印等于偷换语义 |
| **C** | 保留既有 `CapabilityEntry{state, reason}` 为**唯一事实**，新增 **5 值 `SupportGrade`** 作为其**纯函数投影**；§16.4 的**七态标签**再由 `(SupportGrade, reason, state)` 二次展开 | **采纳**——即本决策 |

## 4. 既有证据（本决策不是从实验新造，而是从已发生的实测回收）

1. **POC-02 已按证据质量口径输出**：`A-normal：… 能力 V8/O0/I0/U0/X1`、`B-no-attach：… 能力 V1/O0/I0/U1/X7`（`poc/reports/data/POC-02-summary.txt:39-40`）——即五桶计数 **V/O/I/U/X** 已是既成事实基线。
2. **目标主动禁用 attach 的既有判法是 `UNAVAILABLE` 而非「不支持」**：`B-no-attach → 目标主动禁用 attach，能力必须落到 UNAVAILABLE 而不是猜`（同件 `:35`）。这钉住了 `DisabledByTarget` 的归位。
3. **容器维度既不记「不支持」也不跳过**：`JPA-02-002 §21.1` 要求记 `UNAVAILABLE`，POC-02 C2 据此判 `PASS_WITH_LIMITATIONS`（同件 `:29`）。
4. **代码已保证「有值 ⇒ 状态不得 UNKNOWN/UNAVAILABLE」且「无值必须给原因」**（`ProbeValue::new` 的 `debug_assert` 与 `absent` 签名），本 ADR 的投影表以此为输入域，不新增构造面。
5. **`unprobed()` 已把「未探测」编码成 `(Unknown, OutOfScope)`**（`capability.rs:147-154`，注释明写「与『探测后不可得』严格区分，ADR-003 D3 最后一条」）——这给 Q4 提供了现成的可判别形状。

## 5. 最终选择：两张投影表

### 5.1 `SupportGrade`（新增，5 值，领域投影面）

```rust
/// 支持度分级（§16.4 语义的领域承载面）。
/// 由 `CapabilityEntry` / `ProbeValue` 的 `(state, reason)` 纯函数投影得到，
/// 不构成第二套状态事实（本 ADR §5.4 不变量 I1 钉住）。
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SupportGrade { Supported, PartiallySupported, Unsupported, NotDetected, Unknown }
```

语义：

| 值 | 含义 | 允许被读成 |
|---|---|---|
| `SUPPORTED` | 有直接证据表明该 JVM/环境提供该能力 | 「可以采」 |
| `PARTIALLY_SUPPORTED` | 有结论但非直接证据（推断、或用户断言未验证） | 「可用但结论强度不足」 |
| `UNSUPPORTED` | 有证据表明该维度**结构性不提供** | 「这条路在这个平台/JVM 上不存在」 |
| `NOT_DETECTED` | 探测执行过（或本轮就该探测）但没拿到可用证据，**且不等于不支持** | 「换环境/换手段可能拿到」 |
| `UNKNOWN` | 证据本身不可判（未探测、多源冲突、无原因） | 「不得据此下任何结论」 |

### 5.2 投影表 1：`(state, reason) → SupportGrade`

| `CapabilityState` | `UnavailableReason` | `SupportGrade` | 依据 |
|---|---|---|---|
| `VERIFIED` | `None` | **SUPPORTED** | ADR-003 D3 最强档 |
| `OBSERVED` | `None` | **SUPPORTED** | 直接读取；「未交叉验证」这一层强度差异保留在 `state` 列，报告必须同时打印 `state`（I4） |
| `INFERRED` | `None` | **PARTIALLY_SUPPORTED** | 推导得出，推断类置信上限 0.75（`crates/kernel/src/quality.rs:45`） |
| `USER_PROVIDED` | `None` | **PARTIALLY_SUPPORTED** | 用户断言未经工具验证：不得升为 SUPPORTED，也不得读成不支持 |
| `CONFLICTED` | 任意 | **UNKNOWN** | 多源互斥需人工裁决（ADR-003 C3） |
| `UNKNOWN` | 任意 | **UNKNOWN** | 无结论 |
| `UNAVAILABLE` | `NotSupportedOnPlatform` | **UNSUPPORTED** | 平台结构性缺失（如 macOS 无 `/proc`） |
| `UNAVAILABLE` | `PermissionDenied` | **NOT_DETECTED** | 能力存在、本次拿不到；**真拿到 EACCES 才允许写**（既有注释硬约束） |
| `UNAVAILABLE` | `DisabledByTarget` | **NOT_DETECTED** | POC-02 B 臂实证（§4 第 2 条） |
| `UNAVAILABLE` | `ServiceNotRunning` | **NOT_DETECTED** | 依赖服务未运行（Docker daemon 缺席即此臂） |
| `UNAVAILABLE` | `ProbeFailed` | **NOT_DETECTED** | 探针执行但失败/超时 |
| `UNAVAILABLE` | `OutOfScope` | **UNKNOWN** | 本轮范围外，不该出现 `UNAVAILABLE + OutOfScope` 的正向结论 |
| `UNAVAILABLE` | `NotApplicable` | **UNKNOWN** | 默认值不该配 `UNAVAILABLE`；出现即视为构造缺陷，保守落 UNKNOWN |

### 5.3 投影表 2：`(SupportGrade, state, reason) → §16.4 七态标签`

PoC-13 报告的七态表由本表**生成**，不得手填（`JPA-P7-入口门禁判定与合规偏差.md` §3 的 CONDITIONAL 门禁以此为准）。

| SupportGrade | 条件 | §16.4 标签 |
|---|---|---|
| SUPPORTED | — | **SUPPORTED** |
| PARTIALLY_SUPPORTED | — | **PARTIALLY_SUPPORTED** |
| UNSUPPORTED | — | **UNSUPPORTED** |
| NOT_DETECTED | `reason = PermissionDenied` | **PERMISSION_DENIED** |
| NOT_DETECTED | `reason ∈ {DisabledByTarget, ServiceNotRunning}` | **UNAVAILABLE** |
| NOT_DETECTED | `reason = ProbeFailed` | **UNKNOWN** |
| UNKNOWN | `reason = OutOfScope`（含 `unprobed()` 的 `(Unknown, OutOfScope)`） | **NOT_DETECTED** |
| UNKNOWN | 其余（`Unknown`/`Conflicted`/`NotApplicable`） | **UNKNOWN** |

标签可达性：七个标签全部可达，且**没有第八个**（I2 断言像集基数 = 7）。

### 5.4 不变量（Stage 2 落码断言，逐条可测）

| # | 不变量 | 断言载体（暂定） |
|---|---|---|
| I1 | `SupportGrade` 是纯函数派生量，**不是**第二套事实：任何构造 `CapabilityEntry` 的路径都不接受外部传入的 `SupportGrade` | `crates/domain/tests/enum_cardinality.rs` + 类型面（无 `set_support_grade` 类 API） |
| I2 | 标签投影的像集恰为 §16.4 七值，不多不少 | `support_grade_all_is_five_and_report_labels_reach_exactly_seven` |
| I3 | 投影全域覆盖：`(7 states × 7 reasons)` 的 49 组合逐格有定义，**禁止 `unreachable!()` / `_ => {}` 兜底**（`JPA-07-009 §3.4` 第 3 条） | 同一用例内 49 格点名 |
| I4 | 「未探测」与「探测后不可得」不得被投影抹平：`unprobed()` 的标签 ≠ `absent(UNAVAILABLE, ProbeFailed)` 的标签 | `unprobed_and_probe_failed_are_distinct_labels` |
| I5 | `SUPPORTED` 必然 `reason.is_none()`；`PERMISSION_DENIED` 必然来自**实测** `EACCES`/属主不同，不得由「预期会失败」推得 | 反证用例（故意在无权限证据时写 `PermissionDenied` 必须判红） |
| I6 | 落库一致性：`capability_profile` 以 `state` + `reason` 为承重列，`support_grade` 列只是缓存——**缓存与 `project(state, reason)` 不一致即判红** | `crates/data-access/tests/entity_store.rs` 往返 + 一致性断言 |

## 6. 选择理由

1. **单一事实源**：证据质量（怎么知道的）是原始事实，支持度（能不能干）是它的解释。解释可以重算，原始事实不能。方案 C 把方向钉死为「质量 → 支持度」，反过来（先定支持度再补证据）就属于 `JPA-07-009 §6.4` 禁止的「先射箭再画靶」。
2. **不推翻既成实测**：POC-02 的 V/O/I/U/X 计数与「禁用 attach 记 UNAVAILABLE」是已交付证据（`JPA-09-005` 的 POC-02 门禁依赖它）。方案 A 会让 POC-02 报告需要重述，方案 B 会让它语义错位。
3. **§16.4 的信息量确实比 `QualityState` 多**，且多的那部分是**权限维度**（`PERMISSION_DENIED`）与**范围维度**（`NOT_DETECTED`）——这两维在既有模型里分别由 `UnavailableReason::PermissionDenied` 与 `unprobed()` 承载，本来就存在，只是没有对外名字。二次展开比新建枚举便宜且不会漂移。
4. **投影是纯函数 ⇒ 可全排列点名**（I3 的 49 格），这比「两套枚举 + 人工填」更容易守住，符合 `JPA-07-009 §3.4` 的穷举纪律。

## 7. 负面影响

| 影响 | 说明 | 缓解 |
|---|---|---|
| **标签层是有损映射** | `OBSERVED` 与 `VERIFIED` 都落在 `SUPPORTED`，读者只看 §16.4 表会误判强度 | I4/I6 要求 PoC 表**逐行附 `state` 列**；`POC-13-实验报告.md` 的表头固定为「能力 / §16.4 标签 / state / reason / 手段 / 证据摘要」六列 |
| **`UNAVAILABLE` 一词两义** | §16.4 的 `UNAVAILABLE`（目标禁用/服务未运行）与 `QualityState::UNAVAILABLE`（证据类别）同名不同义 | 书写纪律：领域标签一律写 `SupportGrade::*` 或 §16.4 全大写带限定语（「§16.4 UNAVAILABLE」），文档不得裸写「UNAVAILABLE」指代前者 |
| 5 值与 7 值并存仍可能被误读成两套事实 | 读者未必读到这里 | 计划 O2 第 3 条与本 ADR 是同一口径的唯一出处；`JPA-P7-入口门禁判定与合规偏差.md` §0.3 只做指针不复述表格 |
| 权限臂在本机构造面触发 | 本机单用户同 uid，真实 `EACCES` 难现 | I5 + 风险表 **R-68**（权限矩阵盲区，沿用 R-18 族口径）；报告按「构造面实证 + 真实臂未测」双列，不得写「已兼容」 |

## 8. 替代路径（若本决策被推翻时的退路）

- 若 POC-13 实测出现「同一能力同一 JVM 上 `state` 相同而支持度必须不同」的真实反例（例如「部分属性可读」需要 `PARTIALLY_SUPPORTED` 而 `state` 已是 `VERIFIED`），则**不新增枚举值**，改为在 `CapabilityEntry` 上加 `partial: Option<Coverage>`（覆盖分子/分母），标签投影按 `coverage < 1 ⇒ PARTIALLY_SUPPORTED` 细化——该变更需重开 ADR（本件转 SUPERSEDED），不得就地改表格。
- 若 M3 收口轮决定 PoC 报告直接面向用户产品面，可把 §16.4 标签升为 `application` 层的视图类型，但**投影函数仍归 `domain`**（避免 `Collector → Report` 类跨层，`JPA-09-003 §5.3`）。

## 9. 决策状态

**ACCEPTED**（2026-12-04，P7 Stage 0.2 定稿；待用户复核）。生效范围：P7 全部 12 个 WP 的能力面披露、`POC-13-实验报告.md` 的 §16.4 表、`capability_profile` 表。落码时点：Stage 2（`SupportGrade` + 投影 + I1~I6 断言）；Stage 5 首次对外产出 §16.4 表；Stage 9 权威门禁轮复验。
