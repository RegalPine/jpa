# JPA-ADR-010：Agent 确定性规划与 Skill 双格式同源

- **状态**：ACCEPTED（待用户复核）
- **日期**：2026-12-07（UTC 实测 `date -u`；沿用 P6 **PD-26** / ADR-009 纪律，日期取命令实测而非「上一轮 +1」。注意入口文档 §5/§6 写的 2026-12-08 是 Stage 0 当轮实测值，本轮实测早一天，两处不互相改写——以各自实测为准）
- **决策者**：P9 Stage 3（WP-P9-002 规划器）+ Stage 5（WP-P9-006 Skill 框架），落点在 `crates/agent-core/src/planner.rs` 与 `crates/agent-skill/src/{manifest,validator}.rs`
- **依据**：`JPA-01-013 §9.2`（六任务必需上下文，缺失→询问或说明限制）、`§10.1`（规划流程七步）、`§11.1`（PFM-01~12 能力域表）、`§14.2`（终止条件七条）、`§8` 末句（禁止把「分析数据」自动扩大为「对生产 JVM 主动诊断」）；`JPA-06-003 §4.1`（`manifest.yaml` 是 Skill 定义形态）、`§4.2`（字段表 + 末句「导出到外部 Agent 平台必须经过格式适配」）、`§4.3`（`SKILL.md` front-matter 与五段）、`§4.4`（Skill 与 Capability 不得混为一谈）、`§9.2`（十二项权限表）、`§13.3`（Skill 版本不可被静默覆盖）；`JPA-07-010 §6.4`（制品 `manifest.json`）、`JPA-07-005 §17.1`（校验和须可判定算法）；`JPA-09-003 §5.2/§5.3`（Agent 不得触私有数据库实现）
- **既有实现锚点**（逐个 `grep` 实测存在）：`crates/agent-core/src/planner.rs:69`（`PFM_DOMAINS: [PfmDomain; 12]`）、`:194`（`TASK_DOMAINS`）、`:222`（`DataState` 四态）、`:272`（`ReaderAvailability` 唯一真出口）、`:354-382`（`TerminationReason` 七条 + `ALL: [_; 7]`）、`:515`（`TiedStep`）、`:541`（`PlanOutcome` 三臂）、`:1161`（`planner_is_a_pure_function_of_its_input`）；`crates/domain/src/agent.rs:1026`（`TaskPlan::execution_order()` Kahn + `BTreeSet::pop_first`）、`:1513`（`task_plan_execution_order_is_total_and_deterministic`）；`crates/agent-core/tests/entry_surface.rs::no_natural_language_entry_point_exists`、`::permission_names_come_from_the_nine_two_table`（本轮新增，见 §4 第 6 条）；`crates/agent-skill/src/manifest.rs:32`（`RISK_LABELS`）、`:301`（`parse_semver`）、`SkillManifest` 单结构体；`crates/agent-skill/src/validator.rs:50`（`SKILL_PERMISSIONS: [SkillPermission; 12]`）；`crates/agent-skill/tests/frozen_reconciliation.rs:118`（`serialized_model_is_byte_identical_to_frozen_json`）
- **关联**：`JPA-P9-入口门禁判定与合规偏差.md` §2 **O3/O6/O7/O9/O10**、§3 **C1**（**D-305**）/C4（**D-308**）、§6 **D-314**/**D-316**/**D-318**/**D-319**/**D-320**；`JPA-ADR-008`、`JPA-ADR-009`（同为「两套写法 → 一张投影 / 一个模型」家族件）
- **要素完整性**：按 `JPA-09-004 §23.1` 九要素记录

---

## 1. 决策背景

P9 的 Agent 面有两处「同一事实可能有两种写法」的风险，且它们本质上是同一类失守：

**(a) 规划的非确定性（Stage 3）。** `JPA-01-013 §10.1` 把规划写成一条可复核的流程（目标拆解 → 数据可用性检查 → 能力选择 → 预算评估 → 终止判定），而不是「模型输出」。一旦实现里出现哈希序、浮点累加、时钟或 `HashMap` 迭代序，同一份输入就会排出不同的 `TaskPlan`——那时「计划为什么这么做」再也无法复现，`§14.2` 的终止条件也就从「可核对的七条分支」退化为「这次恰好停了」。更危险的是入口形态：如果允许一句话文本推意图，`§8` 末句禁止的「把分析数据自动扩大为对生产 JVM 主动诊断」就有了静默通道（O3 / **D-314** 判「不满足」并登记）。

**(b) Skill manifest 的双格式（Stage 5，C1 / **D-305**）。** `06-003 §4.1` 定义的是 `manifest.yaml`，`07-010 §6.4` 制品面要的是 `manifest.json`。若两处各写一份文件（最常见做法：手写 YAML，再手写或代码生成一份 JSON），它们就会漂移——而漂移不会自己报错，只会在「Desktop 读到的版本」与「入库摘要」之间静默分叉。POC-16 的冻结集正好提供了实测样本：**10 份 YAML 里有 3 份不是合法 YAML**（`description` 值里含裸 `": "`），因为原型臂只解析 `manifest.json`，YAML 臂从未被真正解过（**D-320**）。这就是「第二份格式」的代价被延迟暴露的活样本。

## 2. 待解决问题

| # | 问题 | 答案形态 |
|---|---|---|
| Q1 | 规划入口能否接受自然语言 | 裁定 + 守护用例（§5.1） |
| Q2 | 能力选择的唯一出处是什么 | 常量表 + tie-break 规则（§5.2） |
| Q3 | 并列候选是静默挑一个还是如实输出 | 披露形态 |
| Q4 | 「查不动」能否折算成「数据缺失」 | 三态裁定（§5.3） |
| Q5 | YAML 与 JSON 谁是源 | 单模型裁定（§5.4） |
| Q6 | 「同源」判到什么强度算证明 | 语义等价 vs 字节等价（§5.5） |
| Q7 | 权限/风险/版本词表的持有者 | 单点归属（§5.6） |
| Q8 | 摘要为何要有两种形态 | 两种拼装 + 出处 |

## 3. 可选方案

| 方案 | 内容 | 判定 |
|---|---|---|
| **A** | 规划做意图解析（文本→`IntentCategory`），Skill manifest 双写两份文件 + 一个「同步脚本」保持一致 | 否。前者违反 O3 且打开 §8 静默扩权通道；后者的「同步脚本」是第三份真相，脚本本身会漏字段（Q6 无法回答） |
| **B** | 规划禁文本入口但能力选择交给运行时随机/评分排序；manifest 以 JSON 为源、YAML 由 JSON 生成 | 否。随机排序使计划不可复现、并列信息丢失；以 JSON 为源与 `06-003 §4.1`（Skill 专属规范的定义形态是 YAML）相反，且手写 JSON 更易错 |
| **C** | **规划 = 常量表驱动的纯函数**（结构化入口 + 全序 + 并列如实输出 + 终止七条逐分支）；**manifest = 单一 `SkillManifest` 结构体的两次序列化**，配字节级对账测试；词表单点住在 `agent-skill`，`agent-core` 复用 | **采纳** |

## 4. 既有证据（本决策不是新造，而是从已发生的实测回收）

1. **词表两处写就会两套账（D-319）**：Stage 3 曾在 `agent-core` 自造冒号形态权限名（`dataset:read`/`jvm:list` 等 **35 处**），而全仓规范文档里**没有任何一处**使用冒号形态——`06-003 §9.2` 是唯一以「权限」为列名的闭集表，用的是点号。修复是把 `SKILL_PERMISSIONS`（12 项）建在 `agent-skill::validator` 作单点，`agent-core` 侧全部改用 §9.2 名字。
2. **判据副本已经漂过一次**：`agent-core::guard::RISK_LABELS`、`guard::risk_requires_approval`、`tools::risk_requires_approval`、`tools::parse_version` 四处在 Stage 5 前都是 `agent-skill` 同源定义的副本（逻辑相同但各自持有）。Stage 5 已改为 `pub use` / 委托（**D-319**），因为「闸门与 manifest 各判一次」的错法在 POC-16 已经以另一种形式发生过。
3. **原型臂的盲区（D-320）**：`poc/poc-16-cli-skill/src/manifest.rs` 只读 `manifest.json`，YAML 仅按字节做哈希钉死——所以「YAML 语法合法」这条从未被任何臂验证过。正式臂（用 `agent-skill` 真解 YAML，**D-316**）第一次执行就判出 3 份不合法。这直接证明：**只钉字节不解析语义，等价于没有测试**。
4. **`§4.2` 的示例与 `§9.2` 的表冲突（真实存在）**：`§4.2` 示例 manifest 写了 `analysis.execute`，而 `§9.2` 表里只有 `diagnostic.execute`。`§4.2` 开头自称「示例」，`§9.2` 是闭集表，故取后者为准；`analysis.execute` 如实判 `UnknownPermission`（`validator.rs` 模块注释披露取舍理由，测试 `permission_vocabulary_is_the_nine_two_table` 钉住）。
5. **两种摘要都有既有清单要求复核**：POC-16 `frozen-manifests.sha256` 用 `shasum -a 256 -c` 兼容的裸 hex 形态（20 行 = 10 YAML + 10 JSON），而 `07-005 §17.1` 要求入库校验和可判定算法。`frozen_checksum_index_verifies_against_our_hasher` 实测 20/20 通过，说明同一 `sha256_hex` 支撑两种拼装。
6. **收口时又抓到一条同类残留（Stage 5 收尾）**：`guard.rs::permission_gap_is_reported_per_permission` 的夹具写的是 `jvm.attach`——`§9.2` 里没有这一项（最接近的是 `jvm.read`）。它不会让任何测试变红，因为闸门只比字符串集合是否包含；也就是说，这条用例当时证明的是「一个主体永远拿不到的权限缺失会被逐个报出」，而不是它声称的「补齐 §9.2 权限后成立」。修复之外还补了正向守护 `entry_surface.rs::permission_names_come_from_the_nine_two_table`：扫 `agent-core`/`agent-skill` 库代码里的**权限位**字面量（`required_permissions` / `with_permissions` / `.holds(`），逐个要求 `is_known_permission`，并先断言扫描集 ≥12 防自证空转。反证已实测：把该名字改回 `jvm.attach` 后用例判红并指名 `guard.rs: "jvm.attach" 不在 §9.2 十二项表内`。

## 5. 最终选择

### 5.1 Q1：入口只有结构化请求，文本→意图的函数一个都不许存在

`StructuredRequest` 的 `task` 与 `intents` 由调用方显式填写。`planner.rs` 里没有 `parse_intent` / `from_user_text` / `classify` 任何一类符号，并由 `crates/agent-core/tests/entry_surface.rs::no_natural_language_entry_point_exists` 对 `agent-core`、`agent-skill`、`app-cli` 三个 crate 的源码做符号扫描，出现即判红。守护用例同时断言扫描集非空（P8 起的纪律：只扫不存在的符号、不校验扫到了什么，等于没有守护）。

验收表 WP-P9-001/002 的「自然语言入口」一行按 O3 判**不满足**并登记（**D-314**），不是「已满足」。

### 5.2 Q2/Q3：能力选择 = `PFM_DOMAINS` 常量表，并列如实输出并写明优先级来源

| 项 | 裁定 |
|---|---|
| 唯一出处 | `PFM_DOMAINS: [PfmDomain; 12]`，逐行抄 `§11.1` 表（编号、能力域名、典型任务原文、capability id、是否在线采集、风险标签、所需权限） |
| 并列语义 | `capability_ids` 首元是该域规范能力，其余为可替换实现 |
| tie-break | **表内声明序**，且必须写进 `TiedStep::note`（原文含「按 §11.1 表内声明序」）随计划进报告——不是实现细节隐式决定 |
| 排序 | `TaskPlan::execution_order()`：Kahn 拓扑 + `BTreeSet::pop_first`（同层并列按步骤 ID 字典序）；有重号或未解析依赖则返回 `None` 而不是给一个「差不多」的序 |
| 纯度 | `planner_is_a_pure_function_of_its_input` 重复 16 次比对整份计划（不是比对某个字段） |

预算扣减是整数加法；`estimated_seconds` 是**申报值**（来自既有 CLI 同类命令量级，不是测量结果），因此只用于「够不够」判定，不出现在结论里。

### 5.3 Q4：数据四态，`Unconfirmed` 永不折算成「缺失」

`DataState` = `Ready`（含记录数与字节数）/ `Blocked`（存在但当前不可读数）/ `Missing`（标识解析不出数据集）/ `Unconfirmed`（查询失败且原因与数据存在性无关）。真出口只有一个实现 `ReaderAvailability`（走 `jpa_query::reader::DataReader::metadata`，C4 允许的查询面）。把 `Unconfirmed`（查不动：存储故障、权限拒绝、超时）折算成 `Unavailable`，会让一次基础设施故障伪装成一条合法的「数据不存在」诊断结论——这是 §14.2 第 3 条 `CriticalDataUnavailable` 唯一不许自动满足的原因。`must_disclose_open_questions()` 对由 `Unconfirmed` 触发的终止强制披露未解决问题。

### 5.4 Q5：`manifest.yaml` 是唯一源，`manifest.json` 是同一个结构体的第二次序列化

```text
manifest.yaml ──from_yaml──► SkillManifest ──to_json_pretty──► manifest.json（导出物）
                              （唯一模型，无第二份结构体）
```

* 一个 `SkillManifest` 结构体，`#[serde(deny_unknown_fields)]`；**字段声明顺序就是 JSON 输出顺序**（这是刻意的：顺序也是导出物的一部分，否则「同源」只能证到语义层）。
* `from_yaml` / `from_json` / `to_yaml` / `to_json_pretty` 四个入口都通向它，不存在「YAML 专用模型 + JSON 专用模型」两个 struct。
* 装载判据链（`loader.rs`）：目录名必须等于 `skill.id` 去掉 `jpa.` 前缀的尾巴；同目录若有 `manifest.json`，必须与 YAML 解析值**相等**，否则 `LoadError::JsonDrift`。即：手写第二份 JSON 不会「也能用」，而是当场判红。

### 5.5 Q6：同源判到字节等价，不是语义等价

DoD 四族里 C1 一族给两级判据，弱的一级不能替代强的：

| 判据 | 用例 | 强度 |
|---|---|---|
| 语义等价 | `frozen_yaml_and_json_are_the_same_model`（10/10 解出相等的结构体值） | 必要但不足——丢字段、改顺序都可能仍语义等价 |
| **字节等价** | `serialized_model_is_byte_identical_to_frozen_json`（YAML 解析 → 模型 → `to_json_pretty`，与冻结 JSON 逐字节相同，10/10） | 采纳为验收锚：同时钉住字段集合、声明顺序与缩进风格 |
| 摘要同源 | `frozen_checksum_index_verifies_against_our_hasher`（冻结清单 20 行全部用本 crate 的 `sha256_hex` 复核通过） | 证明导出面与既有清单互认 |
| 跨格式往返 | `every_frozen_yaml_round_trips_through_both_formats`（YAML→YAML、YAML→JSON→YAML，值与 `manifest_hash` 均不变） | 防「某一格式能解但回写丢信息」 |

### 5.6 Q7：词表单点归属 `agent-skill`，`agent-core` 复用

| 词表 | 唯一出处 | 复用方 |
|---|---|---|
| §9.2 十二项权限（点号形态） | `agent-skill::validator::SKILL_PERMISSIONS` / `SKILL_PERMISSION_IDS` / `is_known_permission()` | `agent-core::planner` 的 12 行 `required_permissions`、`guard` 夹具；由 `entry_surface.rs::permission_names_come_from_the_nine_two_table` 逐个反查 |
| §6.1 风险标签 `L0~L4` + 「L3/L4 需审批」 | `agent-skill::manifest::RISK_LABELS` / `risk_requires_approval` | `agent-core::guard`（`pub use`）、`agent-core::tools`（委托） |
| §3.1 八类能力分类 / §5.3 五种执行模式 | `agent-skill::manifest::CATEGORIES` / `EXECUTION_MODES` | manifest 校验器 |
| §10 生命周期六步 | `jpa_domain::agent::SkillExecution::STAGES` | `agent-skill::invocation::STAGES`（直接取常量，不另立标签） |
| 语义版本解析 | `agent-skill::manifest::parse_semver` | `agent-core::tools::parse_version`（委托） |
| §6.4 八态结果 | `jpa_contracts::tool::ResultStatus`（既有，P8 前已是单点） | normalize 段核验 |

`§4.4` 的 Skill/Capability 区分也落在同一层纪律：`registry::find_by_capability()` 提供反查，Skill 的 `capabilities` 必须引用已注册 Capability（`UnknownCapability` ⇒ `ToolErrorCode::CapabilityNotFound`，与「输入非法」区分开）。

### 5.7 Q8：两种摘要形态，各有出处，不许混用

| 形态 | 内容 | 用在哪 | 为什么 |
|---|---|---|---|
| `sha256:<hex>` | 带算法前缀 | 入库列 `skill_version.manifest_hash` | `07-005 §17.1` 要求校验和可判定算法 |
| `<裸 hex>␣␣<相对路径>` | `shasum -a 256 -c` 兼容 | 导出包 `sha256-manifest.txt`、POC-16 `frozen-manifests.sha256` | 要与既有工具链和既有清单直接互认 |

两者都由同一个 `sha256_hex()` 计算，只是拼装位置不同；混用会让「复核包完整性」与「比对入库摘要」互相验不上。清单自身不入清单（否则自指摘要无法计算）。

### 5.8 §13.3 的落点：版本不可静默覆盖（registry 与 exporter 同一条判据）

`SkillRegistry` 以 `(id, version)` 为键（等于 `domain::SkillVersion::derived_id()` 的 `{skill_id}#{skill_version}`）：同键不同摘要 ⇒ `RegistryError::Conflict` 且**原条目不动**；同摘要 ⇒ 幂等；换版本 ⇒ 共存并回显 `superseded_version`；`latest` / `versions` 按数值语义版本排序（1.10.0 > 1.9.0）。`SkillPackage::write_to()` 用同一条判据（先逐文件比内容，不因行尾差异误判冲突）。用例 `registry_refuses_silent_version_overwrite` 与 `rewriting_a_different_package_is_refused` 分别钉两侧。

## 6. 选择理由

1. **可复现性是 Agent 面的唯一卖点**。JPA 的 Agent 不是聊天机器人：它产出的计划要进报告、要被用户复核。计划不可复现（同一输入两种输出）等于结论不可追溯，与 ADR-008/009 处理「词表漂」的动机同源。
2. **单模型比双模型少一类错误**。双格式漂移的典型表现是「新字段只加在一边」；`deny_unknown_fields` + 单一 struct + 字节级对账把这类错误变成编译期或测试期失败，而不是线上分叉。
3. **判据副本必然漂**：D-319/D-320 都是同一模式的事后回收——一份写法定了事实，另一份副本从未被执行过（权限冒号形态被 planner 真用了；YAML 臂从未被解析所以非法语法活了很久）。因此单点必须有唯一持有者，其余位置只能 `pub use` / 委托。
4. **正式臂的价值正在这里**（**D-316** 双阶段裁定兑现）：如果 Stage 9 只复跑原型臂，D-320 会被永久遗漏。

## 7. 负面影响

| # | 代价 | 处置 |
|---|---|---|
| 1 | 结构化入口意味着 CLI/Desktop 必须自己填 `task`/`intents`，用户敲一句话不能直接跑 | 这是 O3 判「不满足」的既定后果；入口层做参数装配，不做意图推断 |
| 2 | 字节等价断言很脆：改一个字段声明顺序、换 serde 版本、改缩进都会红 | 这是**有意**的脆——它正是我们要的检测灵敏度。改动时按纪律同步更新冻结集并在 §6 编号池登记，禁止把断言放宽成语义比较 |
| 3 | `analysis.execute` 之类的示例值被判非法，可能被人当成「校验太严」而绕过 | 拒绝是如实的：§9.2 是闭集表。要新增权限必须改规范表并登记新偏差号，不是改校验器放水 |
| 4 | 导出 schema 里领域类型（`gc_analysis`、`heap_dump`）映射不到 JSON Schema 基本类型 | 不猜成 `string`，落 `x-jpa-type` + `x-jpa-note` 注记，让 schema 如实说「这是平台领域类型」 |
| 5 | `estimated_seconds` 是申报值，预算判定可能偏保守或偏乐观 | 明确标注非测量结果；预算的**强制**在 `guard.rs`（Stage 4），planner 只做申报 |

## 8. 替代路径（若本决策被推翻时的退路）

* **Q1 被推翻**（要做自然语言入口）：必须先撤 O3/D-314 并登记新偏差号，且解析层只能产 `StructuredRequest` 候选 + 置信度，由人在场确认后才能进规划——不得让解析结果直接触发在线采集类能力（§8 末句）。
* **Q5 被推翻**（JSON 为源）：则 `loader.rs` 的 `JsonDrift` 判据要反转为「YAML 必须等于 JSON」，且 POC-16 冻结集的 10 份 YAML 降级为文档样例；同时须新开偏差号说明为何 `06-003 §4.1` 的定义形态不再是源。
* **Q6 被推翻**（只判语义等价）：`serialized_model_is_byte_identical_to_frozen_json` 不得删除，可新增更强的判据；放宽断言必须连同 §7 第 2 条一起改写，避免「测试还在但已失去灵敏度」。

## 9. 决策状态

**ACCEPTED**（待用户复核）。本件在 P9 Stage 5 定稿（入口文档 §6 表格预告的「Stage 5 定稿」即此件）。

* 已生效范围：`agent-core::planner`（Stage 3）、`agent-skill` 六模块（Stage 5）；`agent-core::guard`/`tools` 的复用作废各自副本（**D-319**）。
* 复核触发条件：① 新增 Skill manifest 字段或调整 `SkillManifest` 声明顺序；② `06-003 §9.2` / `§6.1` / `§3.1` / `§5.3` 任一词表变更；③ 摘要形态或 `frozen-manifests.sha256` 重算；④ POC-16 正式臂（Stage 9）结论与本件 §5.5 判据不符。
* 未覆盖：Skill 导出到**外部** Agent 平台的字段适配（`§4.2` 末句、`§8.2` 适配器），住 `agent-core`/入口侧，不在本件裁定范围——本件只保证平台内部两格式同源。
