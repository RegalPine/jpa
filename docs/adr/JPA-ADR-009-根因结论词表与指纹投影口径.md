# JPA-ADR-009：根因结论词表与环境指纹投影口径

- **状态**：ACCEPTED（待用户复核）
- **日期**：2026-12-05（UTC 实测；沿用 P6 **PD-26** 纪律，日期取命令实测而非「上一轮 +1」）
- **决策者**：P8 Stage 0 关键裁定 **C1** / **C3**，落盘于 Stage 8（WP-P8-010 / WP-P8-001~002 收口）
- **依据**：`JPA-04-012 §16.2`（结论状态六态）、`§16.4`（强度含义）、`§16.5`（CONFIRMED 七条）、`§16.6`（有效范围六维）、`§6.3`（假设态八态）；`JPA-09-005 §4.9` WP-P8-010 行（另一套六态）；`JPA-04-011 §6.2`（环境维度 vs 被测对象标识）、`§6.3`（负载六类）、`§6.5`（七条上下文隔离条件）、`§24.10` 第 6 条（未知值不得转零）；`JPA-02-002 §11.4`（指纹不是绝对身份，必须写明参与属性与版本）；`JPA-09-003 §5.3`（分析 crate 之间不得私有互引，**C2**）
- **既有实现锚点**（逐个 `grep` 实测存在）：`crates/domain/src/root_cause.rs:357-427`（`ConclusionStatus` 六态 + `#[serde(other)] Unknown`、`ALL: [_; 6]`、`label()`、`is_actionable()`、`is_conclusive()`）、`:429-485`（`ValidityScope` 六维 + `universal_claim_is_present()`）、`:37-60`（`HypothesisStatus` 八态含 `Rejected`）；`crates/domain/src/finding.rs:884-921`（`InconclusiveReason::SPEC_TAGS[5]` + `ALL[6]` 含 `UnknownState`）；`crates/domain/src/fingerprint.rs:213-241`（`PARTICIPATING_FIELDS[12]` / `RECIPE` / `ANNOTATION_FIELDS[4]`）、`:247-455`（`project()` 六入参逐位投影）、`:472-525`（`annotation()` / `unknown_annotations()` / `diff_against()` / `is_identical()` / `unknown_fields()`）、`:613-674`（`ISOLATION_DIMENSIONS[7]` / `RECIPE` / `may_share_baseline()`）、`:683-709`（`normalize()` / `canonical_hash()` FNV-1a 64）；`crates/data-access/src/entity_store/diagnosis.rs:36,369-375`（`confidence_level` 列承载六态）
- **关联**：`JPA-P8-入口门禁判定与合规偏差.md` §0 **C1** / **C3**、§5 **D-256**（词表唯一出处）、**D-279**（投影全覆盖 + 分表）、**D-269**（外推守卫）、**D-257/D-272**（列位复用）、`JPA-ADR-008`（同为「两套词表 → 一张投影表」的先例）
- **要素完整性**：按 `JPA-09-004 §23.1` 九要素记录

---

## 1. 决策背景

P8 要交两件事，各自撞上一处「同一事实两种写法」的冲突：

**(a) 根因结论态（C1）。** 两份规范各写了一套六态，交集只有三个词：

| 词表 | 出处 | 落地状态（本轮实测） |
|---|---|---|
| CONFIRMED / PROBABLE / POSSIBLE / INCONCLUSIVE / **UNKNOWN** / **REJECTED** | `JPA-09-005 §4.9` WP-P8-010 行（台账逐字沿用） | **只有规范文字**：全仓 `grep` 无该套词表的枚举 |
| CONFIRMED / **STRONGLY_SUPPORTED** / PROBABLE / POSSIBLE / INCONCLUSIVE / **UNDETERMINED** | `JPA-04-012 §16.2`（引擎规范，`§16.4` 逐条给含义） | **已落地**，且 `conclusion.confidence_level` 列已在写它的 `label()` |

照字面各做各的，就会在**同一张 `conclusion` 表**上出现两套结论态（`JPA-09-005` 的 `UNKNOWN` 与 `JPA-04-012` 的 `UNDETERMINED` 谁写哪一格无人裁定），这正是 P7 `JPA-ADR-008` 处理过的「三套七值词表」同族失守，也是 `JPA-07-009 §3.4` / **PD-11** 族纪律禁止的第二套事实。

**(b) 环境指纹（C3）。** `JPA-04-011 §6` 的「指纹」极易被建成第二套环境模型：一旦写出 `struct EnvFingerprint { os: String, jdk: String, ... }` 并自带字段语义，同一台主机就有两个真相（R-17 / R-61 同族）。而 §6.2 又做了一件容易被读漏的区分——它把「被测对象标识」（`Application` / `Deployment` / `EnvironmentSnapshot`）归在**运行环境维度之外**。于是「参与字段清单」必须显式回答两个不同的问题：**哪些字段进哈希**（决定可比性）、**哪些字段只进交付**（决定报告能不能说清「这次比的是哪个版本、还是根本没记录版本」）。

## 2. 待解决问题

| # | 问题 | 答案形态 |
|---|---|---|
| Q1 | 两套六态以谁为唯一词表出处 | 结论 + 依据 |
| Q2 | `JPA-09-005 §4.9` 独有的 `UNKNOWN` / `REJECTED` 怎么办 | 双向映射表（§5.1） |
| Q3 | 结论态如何落库而不新建第二列 | 列位裁定 |
| Q4 | 指纹的参与字段清单是什么、从哪个结构投影 | 逐行三表（§5.2） |
| Q5 | 「不参与哈希」是否等于「可以丢弃」 | 分表裁定 |
| Q6 | canonical 串与哈希的确定性口径 | 算法 + recipe 变更纪律（§5.3） |

## 3. 可选方案

| 方案 | 内容 | 判定 |
|---|---|---|
| **A** | 建 `JPA-09-005 §4.9` 那套为 `ConclusionStatus`，把 §16.2 的 `STRONGLY_SUPPORTED` 折进 `PROBABLE` | 否。§4.9 是阶段计划里对 WP 的一句话概括，§16.2/§16.4 是引擎规范的正身；且折叠会让 §17 的 precision 指标失去「多项高质量证据」这一档（一个假合并） |
| **B** | 同时建两个枚举，落库时二选一 | 否。一表两套事实，Q3 无解：要么加列（旧行恒 NULL），要么写谁看心情 |
| **C** | **以 §16.2 为唯一词表出处**，§4.9 的差集用既有类型承载，映射表落本 ADR；指纹采**确定性投影 + 显式清单 + 哈希位/说明位分表** | **采纳** |

## 4. 既有证据（本决策不是新造，而是从已发生的实测回收）

1. **§4.9 的 `REJECTED` 语义已在别处存在**：`JPA-04-012 §6.3` 的假设八态里逐字有 `REJECTED`，`crates/domain/src/root_cause.rs:37-60` 已落码且注释即写明「这是假设态，不是结论态」。被拒绝的对象是**某个假设**，不是**一份结论**——把它复制进结论态会让「结论被拒绝」与「假设被否证」共用一个词。
2. **§4.9 的 `UNKNOWN` 语义已在别处存在**：`InconclusiveReason`（`JPA-04-012`/`finding.rs:884-921`）的 `SPEC_TAGS` 第一项就是 `"UNKNOWN"`，且 `§16.4` 给 `UNDETERMINED` 的含义正是「无法识别可靠根因」。**「不知道」需要一个原因**（证据不足 / 不可观测 / 不支持该诊断 / 相互冲突），单个 `UNKNOWN` 装不下这四个分支，而 `InconclusiveReason::ALL` 已经装好了。
3. **`STRONGLY_SUPPORTED` 不可折**：`§16.5` 的七条 CONFIRMED 标准与 `§16.4` 的「多项高质量证据支持」是两级不同的判据，`conclusion.rs` 的天花板（`ceiling()`）按它们分别给出 `CapReason`；折成一档就等于把「验证过」与「没验证但证据多」混卖（R-75 的直接路径）。
4. **落库列位已有先例**：`conclusion.confidence_level` 列在 v1 schema 里已存在（`JPA-04-012 §21` 未要求 `conclusion_status` 列），`entity_store/diagnosis.rs:369-375` 选择写 `status.label()` 进该列而不是新建列——新建列会让同一张表有两个「结论强度」事实源。
5. **指纹侧的实测教训（D-279）**：`project()` 首版收了六个参数却在尾部写 `let _ = (deployment, application, snapshot);`，三个 C3 明列来源被直接丢弃；而旧的 `with_annotations` 把说明位 `extend` 进 `slots`，反序列化只认 `PARTICIPATING_FIELDS` ⇒ 一旦真写非空说明位，指纹**存不进库**，且 `unknown_fields()` 会把「没记录版本」报成「环境缺一项」。这两条只能靠**分表**解决，不能靠「并进去 + 哈希时跳过」（那会让「参与字段清单 = slots 键集」这条守护失真）。
6. **负载侧的实测教训（D-275）**：`WorkloadFingerprint::new` 首版按语义造的七个维度名（request_mix / concurrency / …）**没有一个**落在 `ISOLATION_DIMENSIONS` 里，而该构造对未知键静默丢弃 ⇒ slots 为空、canonical hash 恒定、§6.5 污染隔离形同虚设。清单必须由常量驱动而不是由调用方给字符串。

## 5. 最终选择

### 5.1 C1：两套六态的映射表（唯一出处 = `JPA-04-012 §16.2`）

**类型**：`domain::root_cause::ConclusionStatus`，`#[serde(rename_all = "SCREAMING_SNAKE_CASE")]`，`ALL: [ConclusionStatus; 6]` 顺序即 §16.4 强度表自上而下；另有 `#[serde(other)] Unknown` **未记录态**（不在 `ALL` 里）。

**正向映射（读 `JPA-09-005 §4.9` 时用）**：

| §4.9 用词 | 承载方式 | 为什么不是新建一格 |
|---|---|---|
| `CONFIRMED` | `ConclusionStatus::Confirmed` | 两侧同词同义（§16.5 七条全过） |
| `PROBABLE` | `ConclusionStatus::Probable` | 同上 |
| `POSSIBLE` | `ConclusionStatus::Possible` | 同上 |
| `INCONCLUSIVE` | `ConclusionStatus::Inconclusive` | 同上；原因由 `InconclusiveReason::Inconclusive` 细分 |
| `UNKNOWN` | `ConclusionStatus::Undetermined` **+** 既有 `finding::InconclusiveReason::UnknownState` | §16.4 已把「无法识别可靠根因」定为 `UNDETERMINED`；「不知道」的四种成因（证据不足 / 不可观测 / 不支持 / 相互冲突）住在 `InconclusiveReason`，不在结论态里再造一个装不下原因的词 |
| `REJECTED` | **假设态** `HypothesisStatus::Rejected`（§6.3 八态之一），**不在结论态里复制** | 结论不会「被拒绝」，被拒绝的是某个假设。台账 WP-P8-010 行必须能自证这一点，否则「不建第二套事实」只是一句口号 |

**反向映射（`§16.2 → §4.9`，只有两格有等价词）**：

| §16.2 用词 | §4.9 侧读法 |
|---|---|
| `STRONGLY_SUPPORTED` | **无对应词**。对外一律按 §16.2 输出，不得压缩成 `PROBABLE`（压缩即丢 §17 precision 指标依赖的那一档） |
| `UNDETERMINED` | 等价于 §4.9 的 `UNKNOWN` |
| 其余四态 | 同名同义 |

**未记录态 `Unknown` 的三条纪律**：

1. **写侧永不产出**（`conclusion.rs` 只产 `ALL` 六态；仓内 `ConclusionStatus::Unknown` 仅出现在 `label()`、`is_conclusive()` 与一处展示臂，无任何产出点）。
2. **读侧必须收下**：外来 / 未来版本的字面值反序列化成 `Unknown` 而不是报错，否则旧库打不开。
3. **它不进 `ALL`**：进了就是七态，C1 的第二套事实当场成立。

**派生判据（两者故意不同，`root_cause.rs:403-426`）**：

| 判据 | 取值 | 用途 |
|---|---|---|
| `is_actionable()` | `CONFIRMED` / `STRONGLY_SUPPORTED` / `PROBABLE` | §19.2 报告分级：能不能作为诊断结论对外呈现 |
| `is_conclusive()` | 上述三态 **+ `POSSIBLE`**（即排除 `INCONCLUSIVE` / `UNDETERMINED` / `Unknown`） | `conclusion.conclusive` 列的唯一出处 |

差异是刻意的：`POSSIBLE` 是「给了结论但不可行动」。若在映射层另写一份 `matches!`，「列说 `conclusive=1` 而对象说未结论」就能合法成立。

**不变量（逐条已钉用例）**：

| # | 不变量 | 钉住它的用例 |
|---|---|---|
| I1 | `ALL.len() == 6` 且 label 序列逐字等于 §16.2 | `crates/domain/tests/enum_cardinality.rs:3339 wp_p8_010_conclusion_lexicon_has_exactly_one_source` |
| I2 | 六态 label 不含 `UNKNOWN` / `REJECTED` | 同上 + `crates/analysis-root-cause/src/conclusion.rs:934 the_conclusion_lexicon_has_exactly_one_source` |
| I3 | `REJECTED` 只存在于假设态（八态） | `wp_p8_010_hypothesis_status_has_eight_and_rejected_is_a_hypothesis_state` |
| I4 | 落库写 `conclusion.confidence_level` 既有列，不新建 `conclusion_status` 列 | `crates/data-access/tests/entity_store.rs:3365 wp_p8_010_conclusion_roundtrip_writes_the_status_into_confidence_level` |
| I5 | 未记录态与 §4.9 的 `UNKNOWN` **撞同一个字面值**，因此「库里读到 UNKNOWN」= 外来写入，不是本引擎自认无知 | `wp_p8_010_the_unrecorded_fallback_reads_the_section_49_unknown_word`（本轮新增） |
| I6 | §16.5 七条表达为 `RootCauseConclusion::confirmation_blockers()`（返回缺哪几条），不做加权评分 | `analysis-root-cause/src/conclusion.rs` 的 `an_evidence_gap_caps_the_conclusion` 等天花板用例 |
| I7 | §16.6 六维全部是 `ScopeSlot`，写 `ALL` / `ANY` / `*` 即普适声明并被判红（R-82） | `universal_claim_is_present()`（**D-269**）+ `wp_p8_011_session_and_scope_slots_are_locked` |

### 5.2 C3：三张字段清单（参与哈希位 / 说明位 / 隔离维）

**总纪律**：指纹是 `domain::environment::{Host, RuntimeEnvironment, JavaEnvironment, RuntimeConfiguration, EnvironmentSnapshot, Container}` 与 `domain::application::{Application, Deployment}` 的**确定性规范化投影**（纯函数），不复制任何字段语义。缺失一律显式 `FingerprintSlot::Unknown(原因)`，**不得**转成 `0` / 空串 / 省略键（`§24.10` 第 6 条）。

#### 表 A — `EnvironmentFingerprint::PARTICIPATING_FIELDS[12]`（进 canonical 串 + 进哈希）

| # | 字段 | 投影来源（优先序） | 规范化 | 缺失时的显式原因 |
|---|---|---|---|---|
| 1 | `os_family` | `Host::os_family`（枚举 `{:?}`） | 枚举名 | `host not collected` |
| 2 | `os_arch` | `Host::architecture` → 退 `RuntimeEnvironment::architecture` | `normalize` | `architecture not observed` |
| 3 | `kernel_version` | `Host::kernel_version` | `normalize` | `kernel version not observed` |
| 4 | `cpu_model` | `Host::cpu_model` | `normalize` | `cpu model not observed` |
| 5 | `logical_cpu_count` | `Host::logical_cpu_count` | 十进制串 | `cpu count not observed (never 0)` |
| 6 | `memory_capacity_bytes` | `Host::memory_capacity_bytes` | 十进制串 | `memory capacity not observed` |
| 7 | `timezone` | `RuntimeEnvironment::timezone` → 退 `Host::timezone` | `normalize` | `timezone not observed` |
| 8 | `containerized` | `RuntimeEnvironment::container_id` 是否 `Some` | `yes` / `no` | `runtime environment not collected` |
| 9 | `jdk_distribution` | `RuntimeEnvironment::java.distribution`（枚举） | `normalize` | `distribution not resolved` / `runtime environment not collected` |
| 10 | `jdk_feature` | `RuntimeEnvironment::java.jdk_version`（`jdk_feature()`：feature 优先，退 `raw`） | 见 `jdk_feature()` | `jdk version not observed` / `no jdk version component` |
| 11 | `jvm_implementation` | `RuntimeEnvironment::java.implementation`（枚举） | `normalize` | `implementation not resolved` / `runtime environment not collected` |
| 12 | `gc_flags_digest` | `RuntimeConfiguration::items` 过滤 `-XX:+Use*` / `-Xmx` / `-Xms` 的**键名**，排序去重后 `,` join | 键名集合（**不取值**） | `gc flags absent (completeness=…)` / `runtime configuration not collected` |

三处刻意的取舍（都写进了代码注释，此处给出口径出处）：

- **第 2 / 7 条双来源**：`Host` 与 `RuntimeEnvironment` 可能一个来自 `uname`、一个来自 `os.arch`；x86_64 走 Rosetta 时两者分叉，而**分叉本身就是不可比信号**，故记录优先序而不是要求一致。
- **第 8 条只投「是否容器化」**：cgroup 限额串在 Docker / containerd / K8s 下写法不同，直接入哈希会让同一环境在不同采集路径下得到不同指纹（**假不可比**）。
- **第 12 条只取键名不取值**：值可能因脱敏为 `None`（`RuntimeConfiguration::has_redacted_items`），而「缺值 ≠ 缺 flag」。

#### 表 B — `EnvironmentFingerprint::ANNOTATION_FIELDS[4]`（**不进哈希**，但必须随指纹交付）

| 键 | 投影来源 | 缺失时的显式原因 | 为什么不进哈希 |
|---|---|---|---|
| `application_identity` | `Application::code`（稳定短标识，§5.1）→ 退 `Application::name` | `application not resolved` | §6.2 把它归入「被测对象标识」而非运行环境 |
| `application_version` | `Deployment::application_version` | `deployment not resolved` / `deployment records no application_version` | 同一环境换版本必须仍算同环境，否则「换版本后变慢」被读成「换了环境」（假阴性） |
| `deployment_environment` | `Deployment::environment_name` | `deployment not resolved` / `deployment environment name is empty` | 同上（部署名是人给的标签，不是机器事实） |
| `environment_snapshot` | `EnvironmentSnapshot::captured_at.unix_millis()` → `captured_at={ms};completeness={:?}` | `snapshot captured_at is not archivable`（**不用 0 顶替**）/ `environment snapshot not collected` | 采集时刻是「哪一次观测」的身份，不是「什么机器」的属性 |

**表 A 与表 B 不得有交集**（`the_annotation_fields_never_participate_in_the_hash` 钉住）：一旦交集，同一字段会既「影响可比性」又「不影响可比性」，而那正是第二套事实的形状。**两表分列而不是并表**（**D-279**）：并表会让「参与字段清单 = `slots` 键集」这条守护失真，并让 `unknown_fields()` 把「没记录应用版本」报成「环境画像缺一项」——两个完全不同的降级。

**与负载侧的分工（不是矛盾）**：`application_version` **同时**出现在表 B 与表 C。因为这是两个不同的问题——「是不是同一台机器」（表 A/B 回答，版本不参与）与「能不能共用同一条基线」（表 C 回答，§6.5 明列应用版本为隔离条件）。同一事实被两个正交问题引用，不等于第二套事实；反证是仓内没有第二份版本字符串，两侧都读 `Deployment::application_version`。

#### 表 C — `WorkloadFingerprint::ISOLATION_DIMENSIONS[7]`（§6.5 七条，逐条对应，不多不少）

`jvm_version` · `application_version` · `container_cpu_quota` · `instance_spec` · `request_type` · `business_period` · `workload_phase`

- 构造入参必须与 `ISOLATION_DIMENSIONS` **一一对位**、维名由该常量驱动（**D-275**：原实现对未知键静默丢弃 ⇒ slots 空 ⇒ 哈希恒定 ⇒ 隔离形同虚设），由 `crates/application/src/diagnosis_service.rs:2982 the_workload_projection_uses_the_declared_isolation_dimensions` 钉「每一维都有值」而不只是「条数对得上」。
- **吞吐与数据规模不在其中**：它们是 §6.3 `WorkloadClass`（六类：`LOW_LOAD` / `NORMAL_LOAD` / `HIGH_LOAD` / `SPIKE_LOAD` / `IDLE` / `UNKNOWN`）的口径，而不是 §6.5 的隔离条件。
- `WorkloadClass::Unknown` 的 `is_actionable()` 为 `false`：把「不知道负载」当成「低负载」会把正常的 90% CPU 判成异常（R-75 的一条直接路径）。
- `may_share_baseline()` 要求 recipe 相等 **且** 冲突清单为空；任一维度缺失也算冲突（「不知道」不等于「相同」）。

### 5.3 canonical 串、哈希与 recipe

| 项 | 口径 |
|---|---|
| canonical 串 | 按清单**声明序**（非插入序）拼 `{field}={value};`；键不在 `slots` 里写 `MISSING-FIELD`；`Unknown` 分量写成 `UNKNOWN:{原因}` ⇒ **缺失本身会改变哈希**（两个都缺同一字段的环境不得被判为同指纹） |
| 哈希算法 | FNV-1a 64 位（offset `0xcbf29ce484222325`、prime `0x100000001b3`），输出 16 位小写十六进制。**与 `poc/poc-17-diagnosis` 真值表 checksum 同算法**，便于两侧口径互校；不引新依赖（**O4**） |
| 环境 recipe | `env-fingerprint/v1+fnv1a64+12fields` |
| 负载 recipe | `workload-fingerprint/v1+fnv1a64+7dimensions` |
| recipe 变更纪律 | 改任一张清单**必须**同时递增 `RECIPE`；`recipe` 字段是 `String` 而非 `&'static str`，以便读回历史 v0 行作为「不可比」的**证据**（反序列化阶段报错会让旧库再也打不开） |
| `is_identical()` | 哈希相等 **且** recipe 相等 **且** 参与位无 `UNKNOWN` —— 哈希相等只是必要非充分 |
| 反序列化词表纪律 | 三张清单都是 `&'static str` 常量，故 wire 上的 `String` 键可安全 `intern` 回 `&'static str`；**映射不上即报错**，不静默收下（一个字段改名会让旧数据被读成「该字段缺失」）。`&'static str` 键的 map 必须走 owned 适配模块（`env_slots` / `workload_slots` / `annotation_slots`），否则持有者失去 `DeserializeOwned` ⇒ 「指纹能算出来但存不进库」 |
| 规范化 | `normalize()` = trim + 小写 + 连续空白折叠为单空格；**对外公开**（`pub`，**D-275**），因为编排层也要按观测投影指纹；不开口子下游就会再写一份 trim/小写，两套口径不一致会让「同一环境」读成两条基线 |

### 5.4 证据关系七类 ↔ 证据极性五标签（同为「两套词表」的家族件，**D-269**）

`root_cause.rs:662` 与 `entity_store/diagnosis.rs:294` 都把映射口径指向本件，因此必须在此给出。
[`domain::root_cause::EvidenceRelationKind`]（§7.7 七类）与 [`domain::finding::EvidencePolarity`]（§8.3 五标签）**不得合并**：`DERIVED_FROM` / `INDEPENDENT_OF` 在极性面上没有对应值，而 `NEUTRAL` 在关系面上无法指向一个假设。投影是**单向**的（`to_polarity()`），**不**提供 `from_polarity`（反向会丢语义）。

| §7.7 关系（`evidence_relation.kind` 列） | 极性（`to_polarity()`） | 计入 §11 排序？ |
|---|---|---|
| `SUPPORTS` | `SUPPORTING` | 是（正向；`is_polar()`） |
| `CONTRADICTS` | `CONTRADICTING` | 是（负向；`is_polar()`） |
| `QUALIFIES` | `CONTEXTUAL` | 否（只限定成立条件） |
| `DERIVED_FROM` | `CONTEXTUAL` | 否，且 `is_dependent_copy()` ⇒ 不得重复增强置信（§7.6） |
| `CORRELATED_WITH` | `NEUTRAL` | 否——异常触发的证据走这一类（它是症状不是论据，**D-276**） |
| `INDEPENDENT_OF` | `NEUTRAL` | 否，但作 §7.6 独立性判定的**输入** |
| `DUPLICATES` | `NEUTRAL` | 否，且 `is_dependent_copy()`（读成 `SUPPORTING` 就是「同一采样计三次」） |
| 未记录 `Unknown`（**不在** `ALL[7]` 内） | `UNKNOWN` | 否 |

**两套词表的「未记录位」归属故意不同**，这是可检事实而不是风格差异：`ConclusionStatus::Unknown` 与 `EvidenceRelationKind::Unknown` **不在** `ALL` 里（§16.2 / §7.7 原文只给六 / 七个），而 `EvidencePolarity::Unknown` **在** `ALL[5]` 里（§8.3 原文五个标签里就有 `UNKNOWN`）。因此不得把三个计数守护强行纳进同一模板。用例：`root_cause.rs:1237 the_evidence_polarity_and_relation_lexicons_are_not_merged`、`:1176 only_polar_evidence_relations_count_toward_a_hypothesis`、`wp_p8_008_evidence_relation_and_context_cardinality`。

### 5.5 §11.4 权重与混杂扣减：声明式常数，不参与拟合（R-77）

`ranking.rs:19` 与 `causal.rs:156` 都写「改动即需回写本件」，因此常数值在本节而非实现注释里定口径：

| 项 | 值 | 出处 |
|---|---|---|
| `ScoreWeights::SECTION_11_4` 正向五项 `evidence` / `quality` / `temporal` / `mechanism` / `scope` | 各 `0.2` | §11.4 公式分量顺序 + 等权约定 |
| 负向两项 `contradiction` / `missing` | 各 `0.25` | §11.5 与 §16.5 都要求「宁可保留不确定也不误判」⇒ 负向略重 |
| `ScoreWeights::COMPONENTS` | `7` | §11.4 七项 |
| `Confounder::confidence_penalty()` | `0.15` / 项 | §11.4 的 \(U\)（关键证据缺失程度）在同一归一化尺度上的对偶量：「一个混杂因素 ≈ 一个关键证据缺失」 |
| `Confounder::invalidates_comparison()` | 仅 `COLLECTION_POLICY_CHANGE` / `JVM_RESTART` | 这两类使两侧**不可比**，不是「扣分」能表达的（与 §5.2 表 A 同纪律） |

三条纪律：(1) 任何权重/扣减改动必须先在 POC-17 **冻结**数据集上重跑两臂差分再回写本节（数据集冻结后不得回改，§11.5）；(2) `ranking.rs:880 weights_are_declared_not_fitted` 断言逐项值与和，「为了让评测分数好看而调权重」当场判红；(3) `score_with()` 在权重不合法（`is_normalized()` 为假）时**报错而不是悄悄回落默认值**；排序键固定为 `(score_desc, hypothesis_id_asc)` 不接受调用方传入比较器（`ranking.rs:915 ranking_is_total_and_ties_break_deterministically`）。

### 5.6 C8 的显式 Unsupported 面（扩面必须先改本件）

本轮只裁下面七项，每项都是**带能力名的 `Unsupported` 变体或返回值**（不落布尔位），且各有计数守护钉「只此一种」：

| 被裁能力 | 落点 | 钉住的用例 |
|---|---|---|
| 季节性基线 | `analysis-anomaly/baseline.rs:358` | `baseline.rs:462 seasonal_and_multivariate_models_are_explicitly_unsupported`；`domain/anomaly.rs baseline_kind_labels_are_the_six_section_73_kinds`（unsupported 集合恰为 `[Seasonal]`） |
| 在线增量基线 | `analysis-anomaly/baseline.rs:370` | 同上 |
| 多变量统计模型 | `analysis-anomaly/detectors.rs:539` | 同上 |
| 跨服务异常聚合 | `analysis-anomaly/pipeline.rs:180`（`group()` 入口） | `pipeline.rs:560 grouping_is_stable_and_cross_service_refuses_to_fake_it` |
| 自动部署事件关联 | `analysis-anomaly/domains.rs:482` | `domains.rs:712 deployment_event_correlation_is_explicitly_unsupported` |
| 贝叶斯假设评估 | `analysis-root-cause/ranking.rs` | `ranking.rs:1126 bayesian_scoring_stays_unsupported_until_priors_exist` |
| 历史案例检索 | `HypothesisOrigin::HistoricalCase` | `wp_p8_008_hypothesis_family_has_six_and_eighteen_leaves`（unsupported 集合恰为 `[HistoricalCase]`，注释即「扩面必须先改 ADR-009」） |

另：多指标关联只做 §13 的**规则式**组合（`detectors.rs:504` 对 `correlation` 直接返 `Unsupported`）。`anomaly.rs:1110` 与 `enum_cardinality.rs:3424` 两处注释均声明「只裁一种，扩面必须先改本件」——目的是让 C8 的口径集中在一处，而不是散落在实现注释里（否则下一阶段可以「就地多裁一项」而无人发现）。

## 6. 选择理由

1. **引擎规范优于计划概括**：`JPA-04-012 §16.2` 有 `§16.4` 的逐条含义与 `§16.5` 的判据，`JPA-09-005 §4.9` 只是台账里的一行括号。以有语义的一方为出处，映射表才是「翻译」而不是「猜」。
2. **两个差集各有现成承载者**（§4 第 1、2 条）：`REJECTED` 住 §6.3 假设态、`UNKNOWN` 住 `InconclusiveReason`。**不需要新建任何类型**就能完整表达 §4.9 的六词，这是「不建第二套事实」最省证据的形式。
3. **投影表而非新枚举**（沿用 `JPA-ADR-008` 同法）：映射是纯函数、可穷举点名，比「两套枚举 + 人工填」更守得住。
4. **分表能同时守住三件事**：参与清单是唯一契约（表 A）、被测对象必须交付（表 B）、两者不互相污染（无交集用例 + 两个独立的 unknown 清单）。并表在三件事里至少丢一件。
5. **列位复用而不是新建列**（§4 第 4 条）：`conclusion` 表已有 `confidence_level`，再加 `conclusion_status` 就会有一对必须永远相等的列——而「必须永远相等的两列」正是漂移的温床。
6. **字面值撞车是已知代价，明示优于暗改**（I5）：`Unknown.label() == "UNKNOWN"` 与 §4.9 用词同形。把它钉成用例，比把它改成 `X_UNKNOWN` 之类的避让名更诚实——后者会破坏 §16.2 的逐字性。

## 7. 负面影响

| 影响 | 说明 | 缓解 |
|---|---|---|
| **`UNKNOWN` 一词两义** | 未记录兜底位的 label 与 §4.9 独有的 `UNKNOWN` 同形；库里读到它**不能**推断「本引擎自认无知」 | I5 用例 + 书写纪律：指本引擎的无知状态一律写 `UNDETERMINED`，裸写 `UNKNOWN` 必须带限定语「§4.9 用词」或「未记录回退」 |
| 台账用词与代码用词不同 | 读 `JPA-09-005 §4.9` 的人拿 `UNKNOWN/REJECTED` 去 grep 代码会 0 命中 | 台账 WP-P8-010 行与本 ADR 互指；`root_cause.rs` 模块头带 §5.1 精简表 |
| 表 A 的 12 项是**本轮推定**而非规范原字面 | §6.2 只给维度方向，未给字段名清单；12 项是工程裁定（R-77 同族的「先定后测」要求显式披露） | `RECIPE` 串自带 `12fields`；清单一改必须递增 recipe（`the_participating_field_list_is_the_recipe_contract`），旧数据不会被新算法误判为相同 |
| 说明位使指纹体积变大 | 4 个键随指纹一起落 JSON 列 | 说明位不进哈希，因此不影响可比性判定，只影响存储体积；`#[serde(default)]` 保证本轮已写的行仍可读 |
| `is_identical` 的严格性可能显得「太容易不可比」 | 任一分量 `UNKNOWN` 即判不完全相同 | 这是刻意的（§24.10 第 6 条）；报告侧同时给 `diff_against()` 的差异字段清单与 `unknown_fields()` / `unknown_annotations()` 两个缺项清单，读者能看到「差在哪、为什么缺」而不是只看到 `false` |
| 单机环境无法验证跨时钟域 / 多容器臂 | 表 A 的 `containerized` 与时区维度只有本机一条臂 | 风险表 **R-80 / R-81** 明示为**未验证**，不得写「已兼容」 |

## 8. 替代路径（若本决策被推翻时的退路）

- 若后续 `JPA-09-005` 修订把 §4.9 改成与 §16.2 同词，则**删除本 ADR §5.1 正向表的最后两行**并把 `UNKNOWN/REJECTED` 的历史出现记为已消解，`ConclusionStatus` 不动。
- 若真机评测证明「同一环境换应用版本」确实需要被判为不可比（例如 JIT 分层编译产物随版本变化导致基线失效），**不要把 `application_version` 移进表 A**：正确做法是把它作为 §6.5 的隔离条件收紧（表 C 已有），即「不可共用基线」而不是「不可比环境」。这会改变 `RECIPE` 版本并需重开 ADR（本件转 SUPERSEDED）。
- 若指纹需要跨机比较（当前 `JPA-02-002 §11.4` 明示指纹不是绝对身份），身份维度应继续使用 `Host::id` / `machine_id`，**不得**在本模块加第三张表。
- 若 §4.9 的 `REJECTED` 被产品要求出现在结论视图上，做法是**渲染层联合展示** `HypothesisStatus::Rejected` 的假设计数，而不是给 `ConclusionStatus` 加一个值。

## 9. 决策状态

**ACCEPTED**（2026-12-05，P8 Stage 8 定稿；待用户复核）。生效范围：

- `JPA-WP-P8-010` 的结论词表、`conclusion.confidence_level` 落库、`JPA-P8` 台账与追溯矩阵的 §4.9 用词口径；
- `JPA-WP-P8-001/002` 的指纹清单（表 A / B / C）与 recipe；
- `JPA-WP-P8-008/009` 的证据关系↔极性投影（§5.4）、`JPA-WP-P8-010` 的排序权重与混杂扣减（§5.5）；
- **C8** 的七个显式 `Unsupported` 面（§5.6）——任何扩面先改本件；
- `JPA-P8-入口门禁判定与合规偏差.md` **D-256 / D-272 / D-275 / D-279 / D-269** 五条偏差的裁定依据。

落码时点：Stage 2（`ConclusionStatus` + 三张清单 + 计数守护）、Stage 3（列位复用 + v1→v2 迁移）、Stage 8（本件落盘 + I5 用例）。收口复验：Stage 9 权威门禁轮跑 `crates/domain`（enum_cardinality 45 项）+ `crates/application`（131 项）+ `crates/app-cli --test diagnosis`（16 项）。
