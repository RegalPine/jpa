# JPA-P9 入口门禁判定与合规偏差（P9：Agent 与产品化交付，M9 / 2.0.0）

> 本文档是 P9 轮的**唯一入口出处**：M8 达成度核对、O1~O10 裁定、C1~C10 冲突裁定、
> P8 挂账处置、当轮环境实测、偏差编号池、可复算命令全部落在这里。
> 计划书（p9-ultra-plan）只保留裁定编号；正文细节以本文为准。
> 权威轮基线：P8 `docs/reports/evidence/20261207T050530Z/`（40 步全绿 + FRESH）。

## 0. 判定摘要

**入口判定：PASS(CONDITIONAL)——准予开工。**

- 硬缺口 **POC-16** 已在本轮 Stage 0 建原型臂并判 PASS（见 `poc/reports/POC-16-实验报告.md`
  §1，`POC-16-PROTOTYPE=PASS`，48 用例 + 12 臂全绿）；正式臂（agent-skill/agent-core 复测
  同一冻结集）在 Stage 9 执行（**D-316** 双阶段裁定，同 POC-17 的 D-260 形态）。
- M8 结论 PASS_WITH_LIMITATIONS 的六条限制逐条承接（§1），无一条被读成「已达成」。
- P8 §4.2 七条未达成项逐条判「接/不接」（§4）：4 接、2 不接（显式Unsupported/不在范围）、
  1 部分接（A1 只承接披露面）。
- 全部裁定与冲突在 Stage 0 落盘（§2/§3），实施期零临场猜。

## 1. M8 达成度核对（P8 清单 §4.1/§4.2 → P9 逐条）

### 1.1 M8 六条限制的承接

| M8 限制（P8 清单 §4.1） | P9 处置 |
|---|---|
| (1) A1 四项判红（P 0.667 / R 0.462 / Top-1 0.143 / Traceability 0.800） | **O6 承接**：root-cause / performance-regression 两 Skill 原样透传六态词表、证据缺口封顶与限制披露，不因 Skill 包装升格；M9 发布说明如实披露（Stage 9 判定表） |
| (2) 交付面库能力 + CLI/headless + 无 UI | **O2/O4 承接**：本轮 Desktop 12 页翻转 + CLI 完整化（Stage 7），交付面进入产品可见性轮 |
| (3) 评测只在本机单台 arm64 + 冻结数据集，缺 JDK 11/17/25 与容器臂 | 维持，登记 R-84；C8 跨平台交付面按 CONDITIONAL |
| (4) V1.1+ 七项显式 Unsupported（O6/D-262） | 原样维持（计数守护在库内），不在 P9 改判 |
| (5) 性能列是单次代价画像不外推 | P9 不新增性能主张；发布说明沿用画像 §抬头三句口径 |
| (6) `p8-detect.csv` 混入轮外手工采集（PD-97） | P9 台账不引用该批次数字；新一轮采集按 PD-96 纪律 |

### 1.2 M8 DoD 表中「不适用/未满足」行的 P9 状态

| M8 行 | P9 状态 |
|---|---|
| desktop Anomaly / Root Cause 页与统一工作区（D-91/D-266 冻结） | **解锁**：本轮 O2（bump 2.0.0 + 同轮翻 nav）同时满足 D-91/R-55 的「bump 与翻转不得只做一个」，偏差行闭环（Stage 7/8） |
| 版本 1.5.0 / M8 发布 | P9 收口轮 bump 0.5.0 → **2.0.0**（C5/D-309 单跳裁定） |
| A1 精度门槛 | **仍未满足**——P9 不修算法（不在 13 个 WP 范围），M9 结论预期 PASS_WITH_LIMITATIONS 继承此项 |

## 2. 已定裁定（O1~O10，正文以本文为准）

| # | 裁定 | 正文 |
|---|---|---|
| **O1** | 单轮全量 | 一次 Stage 0~9 走完 13 个 WP；台账收口、M9 判定、POC-16 双阶段各只做一次 |
| **O2** | 版本 bump + 同轮翻导航 | 收口轮 `[workspace.package] version` 0.5.0 → **2.0.0**（无已发布中间版，SemVer 允许单跳，**D-309**），nav 翻转同轮完成——D-91/R-55 的解锁条件在本轮同时满足 |
| **O3** | 不做自然语言意图入口 | WP-P9-001/002 只做上下文/计划对象模型 + 结构化请求的能力选择；`LanguageModel` 类接口不做，验收表判「不满足」并登记（JPA-00-005 §8.6 第 1 条）；守护用例 `no_natural_language_entry_point_exists` 钉住（Stage 3），防「顺手补个解析器」 |
| **O4** | Desktop 12 页全量翻转 | nav 按 06-001 §6.1 名单重写（含 Agent 页），全部页面数据来自既有 service 真出口，零假数据 |
| **O5** | POC-16 双阶段 CONDITIONAL | Stage 0 原型臂（`poc/poc-16-cli-skill`，零 jpa-* 依赖）判 PASS(CONDITIONAL)；Stage 9 用正式 agent-skill/agent-core 复测**同一冻结 manifest 集**，冻结集落盘后不得回改 |
| **O6** | Agent 不升格 | 诊断类 Skill 输出继承 P8 六态词表、证据缺口封顶与 A1 未达的限制披露，原样透传 |
| **O7** | 零新增依赖白名单 | 全轮只允许两个新依赖（均已 `cargo add --dry-run --offline` 实测）：`serde_yaml_ng 0.10.0`（+unsafe-libyaml 0.2.11）、`pdf-writer 0.15.0`（零依赖）。POC-16 原型臂连这两个也不用（serde/serde_json 既有） |
| **O8** | 存储复用优先 | investigation_* 不建第二套：复用 `diagnostic_session`/`hypothesis`/`evidence`/`evidence_relation`/`conclusion`/`recommendation`/`verification_plan`；只新建 **6 张**：`skill_definition`、`skill_version`、`capability_definition`、`capability_execution`、`skill_execution`、`deployment_unit`（D-259 顺延件闭环） |
| **O9** | 审批永不自执行 | L3/L4 高风险操作只产出**审批请求对象**（八项信息，06-003 §9.3），执行回 `diagnostics` 八要素闸门；自主等级 A0~A4 由平台侧闸门判定，Agent 不得自升等级 |
| **O10** | SecurityGate 单一入口 | 权限、预算、审批、审计全部走既有 `security::policy/approval` + `audit`；`ExecutionContext` 只能由可信侧构造，外部 Agent 只能提交业务上下文 |

## 3. 规范冲突裁定（C1~C10，偏差号 D-305~D-314）

| # | 冲突 | 裁定 | 偏差号 |
|---|---|---|---|
| **C1** | 06-003 §4.2 `manifest.yaml` vs 07-010 §6.4 `manifest.json` | **双格式同源**：内部以 `manifest.yaml` 为唯一源（06-003 是 Skill 专属规范），exporter 同步产出 `manifest.json`（制品面），两者由同一 `SkillManifest` 结构体序列化生成，配「YAML↔JSON 语义对账」测试防双源漂移。POC-16 原型臂以冻结 `manifest.json` 为解析形态、`manifest.yaml` 逐字节哈希钉死（`frozen-manifests.sha256`），正式臂必须 YAML 解出语义一致对象 | **D-305**（R-83 承风险） |
| **C2** | nav.rs `View::ALL`（Topology/Tasks/…无 Agent）vs 06-001 §6.1 名单 | 以 **06-001 §6.1 为唯一名单**重写 nav（Overview/JVM/Monitoring/Profiling/Memory/Threads/Traces/Diagnostics/Investigations/Reports/Agent/Settings）；`Tasks` 视图降级为 Overview 任务面板区块 + Diagnostics 页「Diagnostic Tasks」区块；`Topology` 并入 JVM 页环境拓扑区块；不新增第 13 页 | **D-306** |
| **C3** | 06-003 §13.2 建议 11 张表 vs 既有表族 | O8 复用裁定；`skill_approval` 不建表——审批落 `security::approval` + `audit` 事件（审计可从事件流投影）；`investigation_context/step/hypothesis` 分别复用 `diagnostic_session`/`diagnostic_task`/`hypothesis` | **D-307** |
| **C4** | Tool Contract 类型放 contracts 还是 agent-core | **契约数据落 `contracts`**（ToolDescriptor / CapabilityInput-Output / ResultStatus 八态 / EvidenceRef——三个入口共享）；`Capability` trait 与 router 落 `agent-core`（06-003 §12.3）；`agent-skill` 不依赖 application | **D-308** |
| **C5** | 版本阶梯 1.0.0→…→2.0.0 vs 单跳 | 单跳 0.5.0→2.0.0（无已发布中间版）；九版本对象（07-010 §4.3）以 `ProductVersionInfo` 落 contracts，`database_schema_version=3` 由迁移代码权威输出，不手填 | **D-309** |
| **C6** | POC-16 鸡生蛋（入口要求 Skill 集成已验证，框架尚不存在） | O5 双阶段；冻结集 = 10 manifest + 3 一致性场景（GC 分析 / 异常检测 / 诊断报告），Stage 0 冻结在 `poc/poc-16-cli-skill/fixtures/` | **D-316**（编号池见 §6 说明） |
| **C7** | fuzz 第 9 目标选型 | **`tool_call_input`**：打 WP-P9-003 统一输入模型 JSON（agent 参数 JSON + Skill 输入是本轮新真不可信面，root-cause 导入 JSON 同面覆盖）；P8 清单 §4.2 第 5 条挂账就此闭环 | **D-310** |
| **C8** | 07-010 §5.4「仅编译不算跨平台完成」vs 本机无交叉工具链 | WP-P9-011 交付：目标 triple 矩阵表 + `scripts/release/build-matrix.sh` 干跑校验（产出预期制品清单与缺口）+ 兼容层 `cfg` 审查 + ci.yml 三 OS 矩阵复核；Win/Linux/签名真机臂登记 R-84，WP 判 CONDITIONAL | **D-311** |
| **C9** | 07-010 §6.2 要求 Developer ID 签名 + Notarization | 无证书离线不可得：产出**无签名** `.app`/`.dmg`，签名/公证面显式 Unsupported（不是「已兼容」），升级包校验退化为 sha256 清单 + 结构化 Manifest | **D-312**（R-85 承风险） |
| **C10** | `report` crate 拆分时机（P3 计划「成熟后拆分」） | 本轮拆：`application/src/report/` 11 域迁出为 **`crates/report`（jpa-report）**，依赖 domain/visualization/query，不依赖 storage；app-cli/desktop/agent-core 改 import；HTML/PDF 导出落 `report/export/`；纯渲染迁移不带 EntityMapping，测试随码走用例名不变 | **D-313** |

> 编号池说明：C1~C10 按序占用 D-305~D-313（九条）与 D-316（C6 双阶段）；O3 的验收判
> 「不满足」单列 **D-314**；O2 的单跳 bump 归 D-309。故本偏差池从 D-305 起、含 D-316。

## 4. P8 挂账处置（P8 清单 §4.2 七条逐条判接）

| # | P8 挂账 | P9 判定 |
|---|---|---|
| 1 | A1 精度门槛（需新信号槽 + 第二时间窗数据集，非调参可得） | **不接（算法面）+ 接（披露面）**：不在 13 WP 范围；O6 承接限制披露。M9 判定表如实判「未满足」 |
| 2 | CONFIRMED / STRONGLY_SUPPORTED 强态不可达 | **不接**：数据集性质问题（无变更事件源、无第二窗），与 P9 的 Agent 面 WP 正交 |
| 3 | Desktop 两页与 nav 翻转（D-91/D-266/R-55） | **接**：Stage 7 十二页翻转（O4/C2），Stage 8 bump 后偏差行闭环 |
| 4 | 在线增量检测等七项 Unsupported（O6/D-262） | **不接**：维持显式 Unsupported + 计数守护，不是漏做 |
| 5 | `analysis-root-cause` 未建 fuzz 目标（停 8） | **接**：Stage 9 建 `tool_call_input` 第 9 目标（C7/D-310），`FUZZ_TARGETS` 8→9 + 集合断言 |
| 6 | `JPA-07-011`（GAP-3）未建档 | **不接**：不在 P9 范围（同 P8 判定） |
| 7 | 真实 JFR/.hprof → parser → 引擎端到端开销（D-285） | **不接（画像面）+ 接（功能面）**：P9 的三入口一致性样例验证的是语义对账（POC-16 §19.5），不主张开销画像；开销画像继续挂账至后续轮 |

## 5. 环境实测（2026-12-08 当轮重测，禁沿用 P8 数据）

| 项 | 实测 | 结论 |
|---|---|---|
| 网络 | `curl -I https://crates.io` → HTTP 403（前端拒 HEAD，连接可达）；`cargo search --offline` 仅报 config 弃用告警 | 维持 **--offline 全程约束**（O7 依赖实测以 dry-run --offline 为准），不依赖网络拉取 |
| JDK | Temurin **21.0.13.1** (arm64) + JDK 8u202 (x86_64 Rosetta)；11/17/25 缺位 | 同 P8 假设；JVM 兼容矩阵臂维持 CONDITIONAL |
| Docker | `docker` 命令不存在 | 容器臂不可用，R-84 |
| 交叉工具链 | rustup 已装 target：`aarch64-apple-darwin`、`x86_64-apple-darwin`、`wasm32-unknown-unknown`、**`x86_64-pc-windows-msvc`**；**无链接器/SDK**（macOS 上 link.exe 缺位），`x86_64-unknown-linux-gnu` 缺位 | 比计划摸底多一个 Windows 标准库 target，但**不可产出可执行**——C8 的 CONDITIONAL 判定不变，`build-matrix.sh` 干跑如实报缺口 |
| macOS | arm64 单机 | 同 P8 |

## 6. 偏差编号池（当轮数值序复算）

复算口径 = P8 D-303 的数值序（python 式解析编号取 max，禁用旧正则），复算时间 2026-12-08：

| 池 | P8 上界（复算实测） | P9 起点 |
|---|---|---|
| D | D-304（复算值 = 304，与登记一致） | **D-305** |
| PD | PD-103 | **PD-104** |
| R | R-82 | **R-83** |
| ADR | ADR-009 | **ADR-010**（「Agent 确定性规划与 Skill 双格式同源」，Stage 5 **已定稿**，见 `docs/adr/JPA-ADR-010-Agent确定性规划与Skill双格式同源.md`） |

本入口轮已占用：D-305~D-314（C1~C10/O3）、D-316（C6/O5 双阶段）；PD-104（POC-16 冻结集
构建期修正，见实验报告 §5）、PD-105（环境摸底修正：Windows target 标准库已装但无链接器，
§5 如实记录）；R-83~R-87（计划 §5 五条风险）。

实施期追加占用：**D-315**（Stage 1，O8/C3 的落码锚——storage v2→v3 只新建六张表
`skill_definition`/`skill_version`/`capability_definition`/`capability_execution`/
`skill_execution`/`deployment_unit`，`investigation_*` 复用既有表族，`SUPPORTED_SCHEMA_VERSION`
2→3 且 v1→v3 跨级两臂落地）。该号原先在代码注释里误写成 D-311（已归 C8），2026-12-08
改锚为本号，落点见 `crates/storage/src/sqlite/migration.rs` 的 v3 段。

**D-317**（Stage 4，agent-core 依赖面 +`jpa-visualization`）：计划 §Stage 4 要求「推断/观测
分离复用 P8 `EpistemicStatus` 六态（**D-291** 面），**不建第二套**」。复用类型必然要求一条
依赖边——要么引 `EpistemicStatus` 的原产地，要么在 agent-core 里重写一份六态（后者正是被禁止
项）。故取前者：`jpa-agent-core → jpa-visualization`。该 crate 只依赖 `kernel`+`domain`，是纯
模型 crate（不接 I/O、不触 storage/data-access），因此不触碰 §Stage 1 的两条硬禁边；
`crates/application/tests/architecture_guard.rs::agent_crates_never_reach_storage` 的允许集已
同步加入该条并把理由写进判据注释（白名单而不是黑名单，防止后续「顺手加边」）。反向确认由
`crates/agent-core/tests/entry_surface.rs::epistemic_status_is_not_reimplemented` 钉住：
agent-core 内出现任何六态同形枚举即判红。

**D-318**（Stage 5，`agent-skill` 直接依赖面）：计划 §Stage 5 要求 exporter 产 sha256 清单、
manifest 落 `manifest_hash`，二者都要哈希与 JSON 序列化。`serde_json` 与 `sha2` 都是 workspace
依赖表既有项（实测：本轮 workspace 里 30 个 crate 声明 `serde_json`、13 个声明 `sha2`，两者在
`Cargo.lock` 里早已存在），把它们从「传递可得」提为本 crate 的直接依赖**不新增任何 lockfile 条目**，
因此不触 **O7** 的零新增外部依赖白名单（O7 只管 `serde_yaml_ng` 与 `pdf-writer` 两项）。
判据可复算（本轮实测）：`grep -c '^name = "sha2"$' Cargo.lock` 与
`git show HEAD:Cargo.lock | grep -c ...` 同为 1（`serde_json` 同），即这两个包**没有新增条目**；
`git diff Cargo.lock` 里新增的 `[[package]]` 段只有五处——`jpa-agent-core`、`jpa-agent-skill`
（本轮新 workspace 成员，见 **D-308**）与 `serde_yaml_ng`、`unsafe-libyaml`、`ryu`
（**O7** 白名单第 1 项本体 + 它的两个传递依赖），与 D-318 无关。

**D-319**（Stage 5，权限/风险/版本词表单点归属 `agent-skill`）：06-003 **§9.2** 的十二项权限表
是规范里唯一以「权限」为列名的闭集表，形态是**点号**（`dataset.read`）。Stage 3 落 `agent-core`
时自造了**冒号**形态名字（`dataset:read` / `jvm:list` / `jvm:attach` / `profile:cpu` /
`diagnose:online` / `load:generate`，实测 **35 处**），而全仓规范文档没有任何一处使用冒号形态——
这类漂移对行为测试完全隐形（闸门只比字符串集合是否包含，拼错的名字永远查不到，于是伪装成一条
合法的「权限不足」结论）。裁定与落点：
① 单点建在 `crates/agent-skill/src/validator.rs`（`SKILL_PERMISSIONS: [SkillPermission; 12]` /
`SKILL_PERMISSION_IDS` / `is_known_permission()`），依 §3.1/§5.3/§6.1 另建 `CATEGORIES`（八类）、
`EXECUTION_MODES`（五模式）、`RISK_LABELS`（L0~L4）+ `risk_requires_approval`，版本基元
`parse_semver` 同住 `manifest.rs`；
② `agent-core` 侧 35 处全部改用 §9.2 名（映射：`jvm:list`→`jvm.discover`、`jvm:attach`→`jvm.read`、
`profile:cpu`→`profile.analyze`、`diagnose:online`→`diagnostic.execute`、`load:generate`→`metrics.read`；
非权限 token 如 `admin:beta`（最小权限用例的假权限）、`dataset:ds`（证据 `source_ref`）、
`target:jvm_instance`（上下文槽）保留原样）；
③ `agent-core::guard::{RISK_LABELS, risk_requires_approval}` 与 `tools::{parse_version,
risk_requires_approval}` 的副本作废，改为 `pub use` / 委托（依赖方向 `agent-core → agent-skill`
本来就成立，见 **D-308**，故复用不需新增边）；
④ §4.2 示例 manifest 里的 `analysis.execute` 不在 §9.2 表内，**如实拒绝**（`UnknownPermission`
⇒ `PERMISSION_DENIED`），取舍理由写在 `validator.rs` 模块注释；
⑤ 正向守护 `crates/agent-core/tests/entry_surface.rs::permission_names_come_from_the_nine_two_table`
扫两个 Agent crate 的权限位字面量并逐个反查 §9.2，先断言扫描集 ≥12（防自证空转），
反证实测：注入 `jvm.attach` 后判红并指名出处。

**D-320**（Stage 5，POC-16 冻结集 YAML 臂不是合法 YAML）：正式臂（**D-316**：用 `agent-skill`
真解 YAML）第一次执行就判出 `skills/{gc-analysis,lock-diagnosis,memory-analysis}/manifest.yaml`
第 5 行 `description: Analyze GC events: frequency, ...` 含裸 `": "`，libyaml 报
`mapping values are not allowed here`；同一根因随后在这三份 `SKILL.md` 的 front-matter 复现。
根因是**原型臂从不解析 YAML**（`poc/poc-16-cli-skill/src/manifest.rs` 只读 `manifest.json`，
YAML 仅按字节进 `frozen-manifests.sha256`），所以「钉了哈希」并未证明「语法合法」——
这正是 §4/ADR-010 记的「只钉字节不解析语义，等价于没有测试」。处置：给三个值加双引号
（值文本一字不差，pyyaml 断言解析值与原文相等，且与冻结 JSON 逐字段核对相等），重算
`frozen-manifests.sha256` 的 10 行 YAML 摘要（**10 行 JSON 摘要不变**），同步
`crates/agent-skill/skills/` 的随码副本。**冻结集的回改仅限语法修复**：语义内容、ID 集合、
权限值、能力引用一律未动，故 **O5**「冻结集落盘后不得回改」的实质约束（不得为了让臂变绿而改
验收锚）保持成立；复算证据三条——`shasum -a 256 -c frozen-manifests.sha256` 20/20 OK、
`cargo run -p poc-16-cli-skill` 仍 `POC-16-PROTOTYPE=PASS`、
`serialized_model_is_byte_identical_to_frozen_json` 10/10 逐字节相同。

实施期追加占用（Stage 6）：**D-321**（`dataset_id_a` 与能力参数 `dataset_id` 的命名偏差）、
**D-322**（raw 相对路径的解析归属应用侧）、**D-323**（导入行号 O(记录数×文件大小) 的性能缺陷）、
**D-324**（端到端产物形状与断言口径）、**D-325**（SKILL.md front-matter 与 manifest 分叉 +
裸冒号致 YAML 非法）。五条的冲突/裁定/落点/守护见 §9。

实施期追加占用（Stage 7）：**D-326**（egui 只排版视口内的行，12 页体量需按 R-86 降级）、
**D-327**（Desktop 预填可比性与 CLI/Skill 的「缺声明即拒」冲突）、**D-328**（火焰图口径的
第三个入口面）、**D-329**（§23.1 退出码全表对账的单点归属）、**D-330**（能力健康度无
可对账标签）。五条的冲突/裁定/落点/守护见 §11。

实施期追加占用（Stage 7d，GC 真出口口径与 POC-16 正式臂）：**D-331**（STW 双计——周期级
`GC_PAUSE` 是 `CYCLE` 的镜像）、**D-332**（阶段记录不带 collector，回落只按 `pause_source=PHASE`
窄化）、**D-333**（`gc,start`/`gc` 两行各出一条 CYCLE 致 GC 次数胖 2×）、**D-334**（jdk8 传统格式
三处解析缺陷：`[Times:]` 抢右括号、裸秒表无 `s` 后缀、DateStamps 墙钟不入锚）、**D-335**
（「算不出」与「没有 GC」必须可区分）、**D-336**（POC-16 正式臂夹具 GD-P30 的等价书写与
三入口三角形的两半闭合方式，含显示精度让步）、**D-337**（冻结集另两用例在正式臂里没有等价的
产品输入形态 → Stage 9 判定表预告）。七条见 §13；**PD-107**（口径缺陷对自洽测试全绿是隐形的）
同节。

**PD-106**（Stage 7 离屏渲染实测，egui 0.37 三条）：① 同一帧内多个默认 `ScrollArea::vertical()`
会撞同一个 auto ID（帧输出里出现 `First/Second use of ScrollArea ID`），必须逐个 `.id_salt(..)`；
② `CentralPanel` 只按视口高度排版，其后追加的 `ui.group()` 区块整块不参与排版；
③ **即使只有一个外层 ScrollArea，egui 也只把落在视口内的行送进 `FullOutput`**——JVM 页
601+3 行的实测：视口高 900px→帧内 47 条文本、6000→183、24000→554、60000→629（第 2 个区块
只在足够高的视口才出现）。③ 是本阶段的关键事实：它推翻了「面板高度耗尽」这一半对半错的
假设，直接决定了 D-326 的处置形态（界内披露 + 测试侧加高视口），也意味着「离屏测试看到全部
文本」这一断言在 1400×900 下不可能成立。

ADR-010 已在本轮 Stage 5 定稿（§6 表格预告兑现）：`docs/adr/JPA-ADR-010-Agent确定性规划与Skill双格式同源.md`，
覆盖 O3/D-314 的确定性规划面与 C1/D-305 的双格式同源面（含 §5.6 词表单点归属表）。

入口文档定稿时以 §7 命令 1 复算（含本档自身）：**D 316 / PD 105 / R 87 / ADR 10**——与
上表占用清单自洽（正则限 2~3 位以避开 `D-20261201` 型日期串；自引用不影响下轮起点语义）。
Stage 6 追加 D-321~D-325 后，本档当前复算值为 **D 325 / PD 105 / R 87 / ADR 10**；
Stage 7 追加 D-326~D-330 与 PD-106 后为 **D 330 / PD 106 / R 87 / ADR 10**；
Stage 7d 追加 D-331~D-337 与 PD-107 后为 **D 337 / PD 107 / R 87 / ADR 10**（2026-12-08 以
§7 命令 1 实测复算确认，输出逐字为 `D 337` / `PD 107` / `R 87` / `ADR 10`，与本节占用
清单自洽；下一轮起点 D-338 / PD-108 / R-88 / ADR-011）。
Stage 8a/8b 追加 D-338~D-342 与 PD-108 / PD-109 后（并登记 R-88），2026-12-08 以
§7 命令 1 实测复算为 **D 342 / PD 109 / R 88 / ADR 11**——末位是「下一轮起点 ADR-011」
这一句自引用（`docs/adr/` 实存上界仍为 ADR-010，无 ADR-011 文件）；**下一轮起点
D-343 / PD-110 / R-89 / ADR-011**。
Stage 8c 追加 D-343 与 PD-110（无新增 R 名额：跨平台面沿用 R-84、签名面沿用 R-85），
2026-12-08 以 §7 命令 1 实测复算为 **D 343 / PD 110 / R 89 / ADR 11**——末两位仍是指向
「下一轮起点」那句的自引用；**下一轮起点 D-344 / PD-111 / R-90 / ADR-011**（写完后重算
仍为 D 344 / PD 111 / R 90 / ADR 11，属同一自引用机制）。

## 7. 可复算命令（先看下面那行锚定，再看 D-304 纪律）

> **本节本身不是 cwd 无关的**——它是给人跑的命令清单，所以第一条必须是锚定。2026-12-08
> 按 PD-110 复跑时发现三个原缺陷：① 命令 1 写的是相对路径 `docs/reports`，与本节标题
> 「全部与 cwd 无关」直接矛盾；② 命令 2/5 用的是 `rg`，而**本机没装 ripgrep**
> （`command -v rg` 空，`/opt/homebrew/bin` 与 `/usr/local/bin` 均无）⇒ 这两条命令从未
> 被真跑过；③ 命令 4 的 `cd poc/…` 会把后续命令 5 的执行目录带走。三条已在下面改掉，
> 改后逐条真跑通过（输出见 §17）。

```bash
# 0. 锚定到仓库根（本节所有命令的前提）
cd "$(git rev-parse --show-toplevel)"
# 1. 编号池数值序复算（本节 §6 的来源；D-303 数值序口径，禁用旧正则）
ROOT=$(pwd) python3 - <<'PY'
import os, pathlib, re
root = pathlib.Path(os.environ["ROOT"]) / "docs" / "reports"
pats = {"D": re.compile(r"D-(\d{2,3})\b"), "PD": re.compile(r"PD-(\d{2,3})\b"), "R": re.compile(r"R-(\d{2,3})\b"), "ADR": re.compile(r"ADR-(\d{2,3})\b")}
for name, pat in pats.items():
    mx = 0
    for p in root.glob("*.md"):
        for m in pat.finditer(p.read_text(encoding="utf-8")):
            mx = max(mx, int(m.group(1)))
    print(name, mx)
PY
# 2. 存储映射基线（七处 pinned 断言 + EntityMapping + enum_cardinality）
#    用 grep 不用 rg（本机无 ripgrep，PD-110）；实测 33 行命中 + `mapped >= 44` 一条
grep -rn -E "DOMAIN_TABLES|ALL_TABLES" crates/storage/src crates/storage/tests
grep -rn "mapped >= " crates/application/tests/architecture_guard.rs
# 3. POC-16 原型臂（DoD 判据）
cargo test --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline
cargo run --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline   # POC-16-PROTOTYPE=PASS
cargo run --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline -- --selftest
# 4. 冻结哈希复核（20 条必须全过）——子 shell 里 cd，不把后续命令的目录带走
( cd poc/poc-16-cli-skill/fixtures && shasum -a 256 skills/*/manifest.json skills/*/manifest.yaml | diff - frozen-manifests.sha256 )
# 5. P8-G 式用例名对账（P9 收口时重跑：断言清单里的用例名必须全部存在于库内）
#    实测 136 条（a_/an_ 前缀去重）
grep -rho -E "fn (a_[a-z0-9_]+|an_[a-z0-9_]+)" crates/*/tests/*.rs | sort -u
# 6. 目标平台矩阵干跑（Stage 8c，WP-P9-011）
scripts/release/build-matrix.sh
```

## 8. Stage 0 DoD 清单

| DoD | 证据 | 状态 |
|---|---|---|
| 入口文档定稿 | 本文档 | ✅ |
| `cargo test --manifest-path poc/Cargo.toml -p poc-16-cli-skill` 绿 | 48 用例 0 失败（§7 命令 3） | ✅ |
| 冻结集落盘 | `poc/poc-16-cli-skill/fixtures/`（10 manifest × 3 件 + 3 case × 2 件 + 契约表 2 件 + sha256 20 行） | ✅ |
| 主仓 40 步门禁仍全绿 | 权威轮 `docs/reports/evidence/20261207T085349Z/`：**37 PASS + 3 PASS(CONDITIONAL)（27/30/32 在线臂环境未满足，属合法结论）+ 0 FAIL**，`门禁结论：PASS`，时效 **FRESH**；本轮改动只有 poc/ 新增 crate（`08-poc-test` 覆盖 poc-16 的 48 例） | ✅ |

## 9. Stage 6 实施期登记（10 Skill 端到端 + SKILL.md 深化）

Stage 6 的验收锚逐字是「8 分析类 + 2 诊断类；每个 = 完整 manifest.yaml + SKILL.md 五段 +
capabilities 映射到既有 service 真出口（report::* 11 域、diagnosis_service、anomaly 管线）。
O6：root-cause/regression 两 Skill 的输出限制披露原文透传」。落码过程中判出五条与规范/冻结集的
偏差，编号接 §6 的 D-320，逐条登记如下。

### D-321 `dataset_id_a` 不在 19 能力参数表内（manifest 与能力规格的命名偏差）

**冲突**：冻结 manifest（**O5**，不得回改）的 `jpa.performance-regression` 声明 `dataset_id_a` /
`dataset_id_b`（两者 required），而 `analysis.exception` 的 `CapabilitySpec.parameters` 要的是
`dataset_id` + `dataset_id_b`。若要求同名，则 `manifest_inputs_cover_the_parameters_of_every_
referenced_capability` 判红（manifest.inputs 未覆盖能力参数 ⇒ 端到端调用会在 validate 段被整单拒）；
若改 manifest，则触 O5 的冻结回改禁令。

**裁定**：锚点投影层按 `dataset_id` → `dataset_id_a` 的顺序取主侧锚点（`dataset_id_a` 认作当前侧），
并把 `dataset_id` / `jvm_instance_id` 归入**锚点集**而不参与 manifest.inputs 必填对账；
「A 是基线侧还是被测侧」的歧义在 `SKILL.md` 的 Purpose 段写明：**A = 当前侧（被测侧）、
B = 对照侧（基线侧）**。

**落点**：`crates/agent-core/src/runtime.rs::anchors_of`（含取舍理由注释）；
`crates/agent-skill/skills/performance-regression/SKILL.md` 的 Purpose 段。
**守护**：端到端表驱动用例的 regression 行（两侧各真跑一次 `detect`，不拿 A 的产物顶 B 的数）
与 `manifest_inputs_cover_the_parameters_of_every_referenced_capability`（锚点白名单）。

### D-322 raw 不可变层的相对路径不得由 Agent 侧解析

**冲突**：`data_source.source_uri` 存的是**相对工作区根**的路径（`raw/stream/<asset>/gc.log`），
而 `WorkspaceLayout::raw() = root.join("raw")`。Stage 6 第一版让 agent-core 直接把它当可读路径用，
`analysis.gc` 当场报 `无法读取 raw/stream/<uuid>/gc.log: No such file or directory`。
但 §Stage 1 的硬禁边是 `agent-core`/`agent-skill` → `storage`/`data-access`：Agent 侧既不能读布局，
也不该猜布局。

**裁定**：解析在应用侧做一次。新增 `ImportService::dataset_source_paths(dataset_id) -> Vec<PathBuf>`：
相对路径按 `pipeline.storage().layout().root()` 还原为绝对路径，绝对路径原样返回，
布局不可得时原样返回（由真出口如实报错，不静默拼一个猜测根）。

**落点**：`crates/application/src/import_service.rs`（紧接 `dataset_source_uris`）；
`crates/agent-core/src/skills.rs::source_files` 改为调用该桥。
**守护**：十个 Skill 的端到端用例全部经这条桥取载体（gc / hprof / collapsed / thread dump / OTLP）。

### D-323 导入行号是 O(记录数 × 文件大小)（性能缺陷，语义等价修复）

**冲突**：`StorageSink::line_at` 每条记录都从镜像头数换行（`image[..offset]` 逐字节 `filter(b'\n')`），
导入复杂度因此退化成 O(记录数 × 文件大小)。实测：4.3 MiB 的 GD-S04 跑 18 分钟未结束
（macOS `sample <pid> 3` 定位热点在 `line_at`），而 `LINE_IMAGE_LIMIT_BYTES = 64 MiB` 的上限
根本跑不完——这不是慢，是不可用。

**裁定**：建 Sink 时一次预建换行偏移升序表（`newline_offsets`），`line_at` 改
`partition_point(|position| *position < offset) + 1`（O(log 行数)）。语义逐位等价：行号仍是
「该偏移之前的换行数 + 1」，`offset > image.len()` 仍返回 `None`。

**落点**：`crates/data-access/src/import_pipeline.rs`（`StorageSink.line_index` 字段 + `new()` +
`line_at` + 自由函数 `newline_offsets`）。
**守护**：`cargo test -p jpa-data-access --test import_pipeline --offline` → 19 passed。
**连带**：端到端用例的 GC 夹具因此可以换回真跨收集器对照（GD-002 38 KB + GD-V1 51 KB），
全文件 12 例从「单例 18 分钟」降到 36 秒。

### D-324 产物 payload 的形状与端到端断言口径

**冲突**：产物 JSON 是 `outputs[唯一键] = {skill_id, skill_version, capabilities: {<能力ID>:
{findings, limitations, quality, status, summary}}, evidence}`——**`Emission` 的输出键名
（如 `profile_quality`）不进 payload**。第一版断言按关键词搜产物，真实现也判红。

**裁定**：端到端断言改为「manifest 声明的每条能力都必须有侧且带 status」
（`assert_every_declared_capability_dispatched`），关键词机制整体删除。这条判据比关键词硬：
它对的是契约结构，不受披露文案改写影响。

**落点**：`crates/agent-core/tests/skills_e2e.rs`。
**同批修正**：① `request_id` 改单调序号（原按参数条数派生，同一 Skill 第二次调用会被 §5.5 重放
判据拦下，测试自相冲突）；② `investigation.create` 补齐真出口必填项 `scope`（§4.3 六档）、
`target_type`（`DiagnosticContext::validate()` 要求 `target.entity_type == scope.entity_type()`）、
`symptom`（§5.4 十类标签）；③ 失败信息带上 `payload_text`，避免判红时只看到一句断言。

### D-325 SKILL.md front-matter 与 manifest 分叉 + 裸冒号致 YAML 非法

**冲突**：Stage 6d 深化 `SKILL.md` 时自造了 `memory-analysis` 的 description
（`Analyze heap dumps: class histogram, ...`，含裸 `": "`），`SkillDoc::parse` 判
`BadFrontMatter: mapping values are not allowed in this context at line 2 column 32`；
同时 `thread-diagnosis` 的 description 与 manifest 不是同一句。这是 **D-320** 同类问题在 SKILL.md
侧的复发：D-320 修的是 manifest.yaml 与三份 SKILL.md，本次是第四份，且根因相同——
「文本进了冻结/内嵌集」不等于「语法合法」。

**裁定**：① 十份 `SKILL.md` 的 front-matter `description` 统一为各自 manifest 的原文（值文本一字不差）；
② 新增守护用例文件把「文档与契约不漂移」钉成断言。

**落点**：`crates/agent-skill/skills/*/SKILL.md`；
`crates/agent-skill/tests/skill_docs_restate_the_nine_prohibitions.rs`（6 例）：
front-matter 与 manifest 逐字相同且 `name` = 目录名、五段结构不变且 Output 段点名输出键、
能力/权限**双向**对账（Preconditions 必须声明 manifest 的每一条；文档提到的 `namespace.name`
不得超出 manifest 声明）、九禁令覆盖 1~9 且每份 ≥1 条且必须是否定句、编号只能出现在 Constraints 段。

### 九禁令在 Skill 层的落点分布（§18.4，Stage 4 DoD 的「Skill 层重申」）

| # | 禁令（06-003 §18.4 原文） | 落点 Skill |
|---|---|---|
| 1 | 把 CPU Profile 样本数当作精确调用次数 | cpu-analysis |
| 2 | 把 Wall-clock Profile 当作 CPU Profile | cpu-analysis |
| 3 | 把 RUNNABLE 当作正在消耗 CPU | thread-diagnosis |
| 4 | 把 Heap Dump 当作历史分配记录 | memory-analysis |
| 5 | 把 GC Pause 与延迟相关性当作因果 | gc-analysis |
| 6 | 把线程 BLOCKED 数量当作死锁证据 | thread-diagnosis / lock-diagnosis |
| 7 | 把 Trace 时间重叠当作父子调用关系 | trace-analysis |
| 8 | 将统计推断伪装成直接观测 | jvm-inspection / performance-report / root-cause-investigation / performance-regression |
| 9 | 在证据不足时强行输出唯一根因 | root-cause-investigation / performance-regression |

每条在 `SKILL.md` 的 `Constraints` 段以「否定句 + `§18.4 第 N 条` 编号锚点」的形式出现；
两个诊断类另含 **O6** 重申（不升格为根因判定、限制披露原样透传）。

## 10. Stage 6 DoD 清单

| DoD | 证据 | 状态 |
|---|---|---|
| 8 分析类 + 2 诊断类各一份完整 manifest.yaml + SKILL.md 五段 | `cargo test -p jpa-agent-skill --offline`：lib 12 + `shipped_matches_the_on_disk_tree` 7 + `skill_docs_restate_the_nine_prohibitions` 6 全绿 | ✅ |
| capabilities 映射到既有 service 真出口 | 19+1 能力表逐条映射（`crates/agent-core/src/skills.rs` 各 `*_capability` 函数头注释即真出口） | ✅ |
| 10 Skill 端到端（零 mock 断言） | `cargo test -p jpa-agent-core --test skills_e2e --offline` → **12 passed / 0 failed / 36.12s** | ✅ |
| exporter 产出 10 包 + sha256 清单 | `exporter_produces_ten_packages_with_a_verifiable_sha256_index`（逐包 `verify_dir` + 重导幂等） | ✅ |
| 每 Skill ≥1 端到端用例 | `every_skill_reaches_a_real_outlet_end_to_end`（十行表驱动，三条零 mock 判据） | ✅ |
| O6 诊断类限制披露原文透传 | `diagnostic_skills_pass_their_limit_disclosures_through`（真实数据下 `unwired_slots` / `not_evaluated` / `reads_as_clean=false` 原样带出） | ✅ |
| §18.4 九禁令在 Skill 层重申 | `skill_docs_restate_the_nine_prohibitions`（覆盖 1~9、每份 ≥1、否定句、编号只在 Constraints 段） | ✅ |
| fmt / clippy（`-D warnings`）绿 | `cargo fmt --all` + `cargo clippy -p jpa-agent-core -p jpa-agent-skill -p jpa-application -p jpa-data-access --all-targets --offline -- -D warnings` → Finished，0 warning | ✅ |

## 11. Stage 7 实施期登记（Desktop 12 页翻转 + CLI 完整化）

Stage 7 的落码面上撞到五处需要裁定的冲突，按 §6 的数值序占用 D-326~D-330；离屏渲染的
实测发现单独记 **PD-106**（见 §6 末）。逐条「冲突 / 裁定 / 落点 / 守护」如下。

### D-326 egui 只排版视口内的行 → 12 页体量按 R-86 降级为「列表 + 界内披露」

**冲突**：计划 §Stage 7 要求「12 页全 Live、每页数据接既有 service 真出口」，同时 §DoD 要求
「12 页离屏测试全绿」。PD-106 的③ 表明这两条在 1400×900 视口下不可能同时以「全部文本进帧」
的形式成立：JVM 页有 601 行区块，帧里只出现前 47 条。

**裁定**：不改计划、也不缩数据。走计划 §5 **R-86** 授权的降级口径——「页面降级为列表+详情
模式」，落到实现上是三件事：① 每区块最多上屏 `MAX_RENDERED_LINES = 60` 行，**只裁上屏不裁
数据**；② 被裁的行数必须在界面上写出来（`另有 N 行未上屏（共 M 行，R-86 列表降级）；完整清单
走 Reports 页导出，本入口不在界面上截断数据本身`），否则「零假数据」(**O4**) 会被降级动作
偷换成「静默少数据」；③ 验收侧把正文类用例的视口高度提到 `CONTENT_HEIGHT = 9_000.0`，用「真的
排版出来」而不是「以为排版出来了」做断言，导航与点击类用例仍用 1400×900 常规视口。

**落点**：`crates/app-desktop/src/views.rs`（`MAX_RENDERED_LINES` / `section_lines` / 外层
单 `ScrollArea` + `id_salt`）、`crates/app-desktop/tests/offscreen.rs`（`show` / `CONTENT_HEIGHT`）。

**守护**：`jvm_page_loads_inventory_capabilities_describe_and_topology` 同时断言「区块标题进帧」
与「`行未上屏` 的披露进帧」——只有前者会放过静默截断，只有后者会放过渲染缺失。

### D-327 Desktop 预填 `comparability="direct"` 与 CLI/Skill 的「缺声明即拒」冲突

**冲突**：`PageData::fresh()` 曾把跨数据集比较的可比性预填成 `direct`。取证另两个入口：
`crates/app-cli/src/main.rs` 的 `--comparability direct|mapped | --incomparable-because <原因>`
缺失即 `Err`；`crates/agent-core/src/skills.rs` 同样以「缺可比性声明」拒绝。三个入口里只有
Desktop 悄悄给了默认值，既违反 **O4** 的零假数据，也必然让 §19.5 三入口一致性判红。

**裁定**：以 CLI/Skill 为准删除预填。界面标签同步改成 `可比性 direct|mapped|because:<原因>`，
`because:` 后的原因取值域复用 kernel 的 `IndeterminateReason::label()`（SCREAMING_SNAKE_CASE，
如 `NO_CLOCK_MAPPING`），不在入口重写一份中文词表。

**落点**：`crates/app-desktop/src/pages.rs`（`fresh()` / `PageData::comparability` 校验）、
`crates/app-desktop/src/views.rs`（输入区标签）。

**守护**：lib 单测 `comparability_accepts_the_three_declared_forms` 显式设值并断言空值必 `Err`；
offscreen 的 `a_missing_input_is_disclosed_instead_of_defaulted` 证「缺输入是披露而不是默认值」。

### D-328 火焰图口径需要第三个入口面（Desktop 两个输入框）

**冲突**：collapsed 导入的样本 `DeclaredWeightUnit = Unknown`（`crates/parser-profile/src/
normalizer.rs`），`CpuService::declare()` 仅在 `options.profile_type = Some(..)` 时补齐语义，
否则 `Layout::compute` 失败、`build_flame` 返回 `None`。CLI 靠 `--profile-type` / `--weight-unit`
出图；Desktop 的 Profiling 页此前没有这两个入口，火焰图区块恒空——看起来像「功能没做」，
实际是「口径没声明」。

**裁定**：Desktop 补同名两个输入框，取值解析**复用** `jpa_application::parse_profile_type` /
`parse_weight_unit`（与 CLI 同一个函数、同一张词表），非法值直接落到 `record(view, error)`
披露而不是回退默认；不在 `app-desktop` 建第二张 profile-type/weight-unit 表（ADR-010 §5.6
词表单点归属）。

**落点**：`crates/app-desktop/src/pages.rs`（`declared_profile_type` / `declared_weight_unit` /
`cpu_options` / `invalid_text`，`load_cpu` 与 `load_flame` 统一走 `cpu_options`）、
`crates/app-desktop/src/views.rs`（Profiling 输入区）。

**守护**：`profiling_page_loads_cpu_quality_flame_and_gc` 三条断言——两个框必须上屏、声明
`cpu`/`samples` 后火焰图区块出内容、填非法值后 note 必须含「词表」。

### D-329 §23.1 退出码全表对账的单点归属在 contracts，而不是各入口

**冲突**：`jpa skill run` / `jpa batch run` 要把 `ToolErrorCode`（§14.1 十五枚）与
`ResultStatus`（§6.4 八态）翻成 §23.1 的 19 枚进程退出码。若在 `app-cli` 写一面 `match`，
Desktop 与 Skill 侧迟早各写一面——§19.5 的一致性判据就是为这种漂移准备的。

**裁定**：映射表落 `crates/contracts/src/tool.rs::ToolErrorCode::exit_code()`，与既有的
`to_result_status()` 并列、同一条理由（由错误码单方面决定状态与码值）。不覆盖的七枚码写清来源
并分类：3/11/15/16 从 service 侧 `JpaError` 直接带出；9 由 `security::policy` 闸门带出；
17/18 是「一次调用/一批步骤的整体结局」，由入口按状态机给出（`jpa skill run` 的
PARTIAL/INCONCLUSIVE→17、`jpa batch run` 的混合结局→17、`jpa task recover` 的阻塞项→18）。
`jpa skill run` 额外为 `StageFailure::Audit` 特判 16——§14.1 把它并入 `InternalError`，而
§23.2 的审计强依赖要求「审计没记上」在退出码上与「能力内部异常」可区分。

**落点**：`crates/contracts/src/tool.rs`（映射表 + 单测）、`crates/app-cli/src/main.rs`
（`exit_code_of_invocation` / `batch_exit_code`）。批处理进程级码三条规则按优先级写死：
首错即停保留该失败码 → 安全类（7/8/16）优先 → 有成有败 17 → 全败取首个失败码。

**守护**：`every_tool_error_maps_to_a_nonzero_spec_exit_code` 断言「十五枚全落非零、码值可
反查、且能力侧覆盖 §23.1 去掉那七枚后的全部码值」（闭合断言防止「有码没映」）；CLI 侧
`skill_batch.rs` 黑盒覆盖 0/2/4/7/17/18 六枚，其中 7 用例直接钉 §23.2「权限拒绝不能返回成功」。

### D-330 能力健康度没有可对账的标签（原先只能打 `Debug`）

**冲突**：`HealthStatus` 原本只有 `is_dispatchable()`。Desktop Agent 页用 `{health:?}` 打印，
CLI 侧要给出 §28.2 的能力清单时没有稳定字符串可用；三入口若各自 `format!("{_:?}")`，等于把
呈现口径绑死在标准库的枚举调试形态上，§19.5 比不出东西。

**裁定**：在 `agent-core::HealthStatus` 上加 `label()`（`healthy|degraded|unavailable`）/
`detail()` / `disclose()`（`label[:原因]`）三点，标签是词表、原因文本另走一档，两者不得混在
一句里做等值比较。Desktop 与 CLI 都只调 `disclose()`。

**落点**：`crates/agent-core/src/tools.rs`、`crates/app-desktop/src/pages.rs`（原先的
`format!("  {health:?}")` 改为 `id version disclose()`）、`crates/app-cli/src/main.rs`
（`run_skill_list` 同一行形态）。

**守护**：`health_status_has_a_single_label_vocabulary`（三枚标签 + detail + disclose +
不可派发判据）；CLI 黑盒 `the_capability_health_lines_share_one_label_vocabulary` 断言标签
只会是词表内三值、且人读行尾形态与 Desktop 一致。

### Stage 7 的两处刻意不做

1. **不做自然语言入口**（**O3** / D-314）：Agent 页与 `jpa skill run` 都只接受结构化
   `--arg k=v` / 表单参数，界面上的限制说明原样呈现。
2. **审批不自动执行**（**O9**）：`skill run` 只报告 `pending_grants` 计数，界面上写
   「待授权凭证只报告、本入口不代为批准」；不提供 `--auto-approve` 一类的旗标。

## 12. Stage 7 DoD 清单

| DoD（计划 §Stage 7） | 证据 | 状态 |
|---|---|---|
| nav 重写：12 页全 Live（C2） | `a_frame_renders_headlessly_with_all_twelve_live_entries` + `clicking_any_of_the_twelve_entries_switches_the_view`（12 次真实导航点击逐个切视图） | ✅ |
| 每页数据接既有 service 真出口 | `every_page_prints_its_duty_and_its_outlet_list`（12 页的职责句与出口清单逐页非空）+ 九个真出口用例 | ✅ |
| 重图形复用 `visualization` | Profiling 页火焰图走既有 `flame::render`（`visualization` 模型，不重写布局） | ✅ |
| egui 离屏渲染测试逐页覆盖（12 页全绿） | `cargo test -p jpa-app-desktop --test offscreen --offline` → **25 passed / 0 failed** | ✅ |
| Agent 页 = 会话/计划/审批/证据引用展示，不接 LLM（O3） | `agent_page_lists_skills_runs_one_and_shows_trails_grants_audit` | ✅ |
| CLI `jpa skill list` / `jpa skill run` | `cargo test -p jpa-app-cli --test skill_batch --offline` → **11 passed / 0 failed** | ✅ |
| CLI `jpa batch run --plan <file>`（JSONL 任务流） | `a_two_step_jsonl_plan_runs_to_completion`、`an_unknown_plan_kind_is_a_usage_error_naming_the_line`、`a_batch_stops_at_the_first_failure_by_default` | ✅ |
| NDJSON 事件流（06-002 §21.5） | `the_event_stream_is_line_by_line_parseable_json`（每行可独立解析 + 末尾收口 + 诊断不混通道） | ✅ |
| 退出码全表对账（§23.1） | D-329 的 contracts 闭合单测 + 黑盒 0/2/4/7/17/18 六枚可达 | ✅ |
| 中断任务重启恢复演示 | `a_killed_submitter_leaves_a_task_that_recover_classifies`（真 SIGKILL 后扫描/四分类/七步报告） | ✅ |
| 三入口一致性样例（§19.5 判据正式臂） | D-336：`cargo test -p jpa-app-cli --test poc16_formal_arm`（5 passed）+ `cargo test -p jpa-app-desktop --test poc16_formal_arm`（4 passed），三臂七字段逐字等于冻结 `expected.json` | ✅ |
| fmt / clippy（`-D warnings`）绿 | `cargo fmt --check -p jpa-app-cli -p jpa-agent-core -p jpa-app-desktop -p jpa-contracts` → 0 diff；`cargo clippy <同上> --all-targets -- -D warnings` → Finished | ✅ |

## 13. Stage 7d 实施期登记（GC 真出口口径 + POC-16 正式臂）

计划 §Stage 7 DoD 的最后一行（三入口一致性正式臂）要求把冻结用例真跑在真出口上。
跑之前先撞出四处 GC 出口缺陷——它们不是新写的代码坏了，而是**P5~P8 期间没人拿外部
冻结实测对过账**（⇒ 本节末 PD-107）。取证方法：临时探针把 10 份真采日志按
`(gc_kind, pause_source) → (条数, 时长和)` 全量列出，与 `poc/reports/data/POC-11-analysis.json`
的 `gc[*].latency` 逐文件对（探针定稿入库为 `crates/application/tests/gc_stw_caliber.rs`）。

### D-331 STW 双计：周期级 `GC_PAUSE` 是 `CYCLE` 的镜像，不是第 2 次停死

**冲突**：冻结夹具 `case-gc`（4 次 Young 停顿，合计 47.5ms）在 CLI 上出的是
`stw_total_ms = 95.0 / stw_events = 8`——正好 2×。POC-11 的 8 份真采日志同样全胖。

**取证**（硬证据，不是推测）：每份日志里 `CYCLE` 的时长和**逐字节等于**
`PAUSE/pause_source=CYCLE` 的时长和（g1-churn：两侧都是 1302 条 / 456.352ms），而
`PAUSE/pause_source=PHASE` 是额外分量（6510 条 / 332.190ms）。根因在解析层
`crates/parser-gc-log/src/normalizer.rs` 的周期收尾分支：同一轮 GC 既落
`GC_EVENT`(CYCLE) 又落一条时长完全相同的 `GC_PAUSE`(pause_source=CYCLE)——后者本就是
为了「停顿次数不被阶段行胖 6 倍」而设的镜像行（该文件 §pause_source 的原注释）。

**裁定**：STW 分子只累加 `GcEventType::Pause`；「哪条源记录算一次 `Pause`」由**取数侧**
按 `pause_source` + 收集器家族投影，判据来自 POC-11 冻结值的方向本身：串行/吞吐/G1 系
→ 周期级保留 `Pause`、阶段级降 `Phase`；并发系（ZGC/Shenandoah）周期级时长是**并发墙钟
跨度**（zgc-churn 868ms）而冻结值是阶段级合计（10.157ms）→ 周期级降 `Cycle`、阶段级升
`Pause`；无 `pause_source` 的记录（JFR / 数据集读回通道）照原样算一次停顿，**不猜**它是
哪一级（猜错就重复计数）。口径单一出处写在 `analysis-gc::efficiency::compute` 的文档注释，
取数侧只决定身份，两处不各写一套。

**落点**：`crates/analysis-gc/src/efficiency.rs`（STW 只累加 `Pause`；`frequency_per_sec`
的分母从「全部事件」改为 `gc_cycles`；新增 `gc_cycles` / `avg_pause_ms` /
`reclaimed_total_bytes` 三枚出数字段，删除只用于旧分母的 `FamilyAcc::total`）、
`crates/application/src/gc_service.rs`（`unified_to_gc_event` 的投影表）、
`crates/application/src/report/gc.rs`（分臂表 14→16 列：`gc` 改为周期数、新增
`pauses` / `avg pause ms` / `reclaim MB`）、`crates/app-cli/src/main.rs`（`gc_brief` 同行扩字段）。

**遗留披露（不改判据，只登记）**：metric 层 `event_count`（冻结夹具 = 12）与效率侧事件
样本（= 8）不是同一口径，两者在报告里并列出现且**不合并**；「这个臂跑了几次 GC」一律
读 `gc_cycles`。`CollectorArmSummary::stw_events` 的文档注释写明了这一点。

**守护**：`gc_stw_caliber.rs::stw_caliber_matches_poc11_frozen_numbers`（8 份真采日志，
±2ms / ±6 事件容差，g1-full 与 g1-mixed 未纳入的原因写在用例注释里而不是沉默跳过）、
`POC-16` 正式臂三臂七字段严格相等。

### D-332 阶段记录不带 `collector`：回落必须窄到 `pause_source=PHASE`

**冲突**：ZGC 的 `Pause Mark Start/End/Relocate Start` 行在 `-Xlog:gc` 下 payload **没有
`collector` 键**（标签只在 `gc` 汇总行上）。这类记录落 `Unknown` 臂，而 `merge_arms` 只
遍历 metric 臂 → 整臂从报告里凭空消失，ZGC 的 STW 恒为 0。这是「少报一个臂」而不是
「报错了数」，人读报告看不出来。

**裁定**：取数侧做日志级回落，但**只**对 `pause_source == PHASE` 的记录生效，且只在
整份日志只有一个 collector 标签时启用（`sole_collector_label` 见到第二个不同标签即返回
`None`，宁缺勿错归族）。有值但归不了族的记录（`collector=WeirdGC`）与不带 `pause_source`
的记录仍落 `Unknown`。

**为什么不是整份日志一刀切回落**：首轮实现就是这么做的，结果把 P5 就钉住的
`gc_metrics_splits_arms_by_family_and_discloses_unknown` / `gc_report_markdown_never_merges_families`
两条 Unknown 披露判据吞掉了（合成日志 GD-P21 的 `gc,init`/`gc,task`/`gc,age` 记录一并被
归成 G1）。「识别不了必须看得见」是 JPA-08-002 那条“绝不默认 Serial”踩坑换来的纪律，
不能为了修 ZGC 而拆。窄化后两条判据与 ZGC 臂同时绿。

**落点**：`crates/application/src/gc_service.rs`（`sole_collector_label` /
`unified_to_gc_event` 的回落分支）。

**守护**：`gc_stw_caliber.rs::concurrent_family_counts_phase_pauses_not_cycle_span`（zgc-churn
`stw_total_ms = 10.157`、`gc_cycles ≈ 430`）+ `cargo test -p jpa-app-cli --test memory_gc`
（8 passed，两条 Unknown 判据原样成立）。

### D-333 同一周期的两条 CYCLE：按 `gc_id` 合回一条

**冲突**：ZGC 的 `gc,start` 与 `gc` 两行各出一条 `GC_EVENT`(CYCLE)，846 条记录只对应 430
个唯一 `GC(n)` → GC 次数胖≈2×，连带 `frequency_per_sec` 与平均停顿全偏。

**裁定**：`dedup_cycle_records` 按 payload 的 `gc_id` 合并，保留优先级「有 `heap_state`
（+2）> 有实测时长（+1）> 后到」；`gc_id` 缺失的记录（jdk8 传统格式）**不参与合并**
——没身份就不得按“相似”丢弃。边界差：修后 zgc 得 `gc_cycles = 431` 而 POC-11 是 430，
差 1 是日志末尾未收尾的周期；对账用 ±6 事件容差并在注释里写明原因，不假装精确。

**落点/守护**：`crates/application/src/gc_service.rs::dedup_cycle_records`；
`gc_stw_caliber.rs` 的周期数断言。

### D-334 jdk8 传统格式三处解析缺陷（一份日志零指标）

**现象**：`GD-V1` / `poc-11` 的 `jdk8-serial.log`（`PrintGCDateStamps` + `PrintGCTimeStamps`）
在修复前**什么都算不出来**：`arms` 空、STW 0。

**三处根因与修法**（均在 `crates/parser-gc-log/`）：
1. `grammar.rs::LegacyLine::parse` 的 `body.rsplit_once(']')` 落在
   `[Times: user=… real=0.00 secs]` 的右括号上，尾巴变成 `real=0.00 secs` → 时长 `None`。
   先 `split_once("[Times:")` 截断再取尾部。
2. `legacy_uptime` 走 `parse_relative_seconds_ns`，而该函数**要求** `s` 后缀——JDK8 秒表
   写作 `0.105:`，永远解析失败 → 整份日志没有时间轴。改为 `rsplit(':')` 取最后一段并
   补 `s` 后走 `parse_duration_with_unit`。
3. `parser.rs::build_anchor` 只从统一日志装饰行采锚，传统行的行首墙钟不进锚 →
   第 2 条换算出的相对秒仍得不到绝对时间。新增 `legacy_date_stamp()` 识别行首墙钟，
   并给 `build_anchor` 加「无装饰器但带 DateStamps 的传统行也贡献锚点」分支。

**修复后**：jdk8-serial `gc=1781 / pauses=1781 / stw=550.616ms / max=3.194ms`，
POC-11 冻结值 1776 / 549.224ms（差值来自末尾未收尾周期与亚毫秒舍入，±2ms/±6 容差内）。

**守护**：`gc_stw_caliber.rs::jdk8_legacy_lines_yield_stw_and_timestamps`。

### D-335 「算不出」与「没有 GC」必须可区分

**冲突**：D-334 修复前那种「有事件、但一个时间戳都没有」的形态会静静交回一个空
`arms` 报告。读报告的人无从分辨「这份日志真的没 GC」与「解析器拿不到时间轴」。

**裁定**：`GcService::analyze` 新增 `no_timestamps` 判定，命中时写 caveat
「全部事件都没有可用时间戳（传统格式缺双时间轴锚点），分臂指标为空——这是「算不出」
而不是「没有 GC」」，并纳入 `exit_code = PartialSuccess` 条件（与已有的
`has_unknown` / 窗口未闭合同档）。

### D-336 POC-16 正式臂：夹具等价书写 + 三入口三角形的两半闭合

**冻结集不回改（O5 / D-320）**：正式臂需要的是「同一份业务输入穿过真出口」。冻结
`case-gc/input.json` 是事件清单而不是 GC 日志，故新建 **GD-P30**
（`tests/fixtures/gclog/GD-P30-synthetic-poc16-case-gc/`）：四条 Young 停顿
12.5/9.0/18.5/7.5ms、堆 200→120/260→130/300→140/280→150MB、时间轴 1/31/61/91s，
与 `input.json` 逐项同值的**字节形态**。登记：`INDEX.csv` 一行（GD-P30 / DS-GCLOG /
VERIFIED / COLLECTED）+ `meta.yaml` 全字段 + `tests/fixtures/scripts/verify.sh GD-P30`
→ 两类共 6 条断言全过（`gc_pause_count==4`、`collector_pause_count==4`、
`has_unified_decor==8`）。本件刻意只写周期级行（无 `gc,phases`），把「阶段叠加会不会
双计」留给 D-331 的真采用例。

**三角形为什么分两个文件**：三入口平级，`app-cli → app-desktop` 是禁边（JPA-09-003
§4.7 CLI 不带 GUI 依赖），没有任何一个测试能同时 import 另两个入口。闭合方式：

| 文件 | 钉住的边 | 实测 |
| --- | --- | --- |
| `crates/app-cli/tests/poc16_formal_arm.rs` | CLI == 冻结、Skill == 冻结、CLI == Skill | 5 passed |
| `crates/app-desktop/tests/poc16_formal_arm.rs` | Desktop 模型 == 冻结、Desktop 渲染文本 == 模型、Desktop Skill == Desktop 模型 | 4 passed |

Skill 臂在两处都被断言，它是两半的公共节点，所以 CLI == Skill == Desktop 是传递必立
而不是目测。投影器在两个文件里各写一份（抽共享 test-support crate 要动计划 §4 的
成员数断言 39，且共享投影会成为「第四个实现」），但取整口径 `round4` 与判据（七字段、
严格相等、`undeclared_field`/`field_missing` 双向闭合）逐字沿用冻结集，本轮不重定义。

**三臂出数（实测逐字相同）**：`count=4`、`total_pause_ms=47.5`、`max_pause_ms=18.5`、
`avg_pause_ms=11.875`、`reclaimed_total_mb=500`、`window_minutes=1.5`、
`freq_per_min=2.6667`。退出码三臂一致为 17（`PARTIAL_SUCCESS`，窗口未显式声明的既有规则）。

**登记的唯一让步——显示精度**：`GcReport::markdown()` 的分臂表固定三位小数
（`fmt_opt_f64`）。本用例的七个冻结值都在 3 位内可精确表示，故文本臂仍走**严格相等**；
例外是 `freq /s` 这一格（0.044444… 显示成 0.044，反推 ×60 = 2.64 ≠ 2.6667），所以该格按
显示精度核对（±0.0005），`freq_per_min` 由同一行里精确出数的 `gc` 列与 `observed_span_ms`
行按冻结公式 `round4(count / window_minutes)` 反推。**若今后冻结字段精度高于 3 位小数**，
这条让步不成立，Desktop 臂必须改走结构化输出（登记为 Stage 9 的前置检查项）。

### D-337 冻结集的 case-anomaly / case-diagnosis 在正式臂里没有等价的产品输入形态

**冲突**：`case-anomaly` 给的是「`static_threshold` / 500ms / critical_ratio 1.8 + 六个点」，
`case-diagnosis` 给的是「三条候选 + 支持/反证证据计数」。而正式实现的 anomaly 管线输入
是**数据集时序**（JFR / monitor），root-cause 的候选是引擎从证据图**推导**出来的——
它不接受外部递进来的候选清单（接受就等于让调用方自结结论，违反 O6）。所以这两例不能
像 `case-gc` 那样“字节形态化”后直接重跑。

**裁定**：本轮**不改冻结判据**（O5）。正式臂对 §19.5 的满足以 `case-gc` 为准（三入口
全等），另两例推到 Stage 9 的 `33-poc-16` 步：判定表逐条给 PASS / PASS_WITH_LIMITATIONS，
预告的两个可选形式是（a）补写等价夹具 GD-P31（时序件）/ GD-P32（证据图件），
（b）改以「库内出口 + CLI 双入口」对账并把 Desktop 缺页的局部限制写进判定表。
本条是**预告不是结论**，Stage 9 落定后回填。

### PD-107 口径缺陷对「自洽测试全绿」是隐形的

本轮四项 GC 缺陷（D-331~D-334）全部住在 P2~P5 就已「全绿」的代码里，瞒过每一轮
门禁（40 步、全仓 `cargo test`）与 P8 出口审计。原因很具体：那些测试比的是
**输出与自身一致**（有臂、非零、字段齐、格式对），而不是**输出与外部实测一致**。
只有拿 POC-11 的冻结 `latency` 真值对账（以及拿一个手工核算的冻结用例对账）时，
「2× 双计」与「整个臂丢了」才会响。

**进收口纪律**：凡产品出口的「一个计数、一个求和」类字段，必须至少一件外部锚——
外部实测冻结值（POC-11 形式）或手工核算冻结值（POC-16 形式），并把容差与容差原因
写进断言注释。Stage 9 的 `33-poc-16` 步与发布验收判定表沿用此口径；P9 后续新增出口
（report 拆分后的 HTML/PDF 语义一致用例）同样不得只自比。

## 14. Stage 7d DoD 清单

| DoD | 证据 | 状态 |
|---|---|---|
| GC 真出口与外部冻结实测对账 | `cargo test -p jpa-application --test gc_stw_caliber` → **3 passed / 0 failed**（8 份 POC-11 真采日志 ±2ms/±6） | ✅ |
| jdk8 传统格式从「零指标」到可出全臂 | `jdk8_legacy_lines_yield_stw_and_timestamps` + `grammar.rs`/`parser.rs` 三处修正 | ✅ |
| 回归：四个受影响 crate 全绿 | `cargo test --no-fail-fast -p jpa-parser-gc-log -p jpa-analysis-gc -p jpa-application -p jpa-app-cli -p jpa-app-desktop` → 全部 `test result: ok`（含 `memory_gc` 8、`offscreen` 25、`skill_batch` 11、两个 `poc16_formal_arm` 5+4） | ✅ |
| 三入口一致性正式臂（§19.5） | D-336 的两半表（CLI/Skill/Desktop 六臂 × 七字段严格相等） | ✅ |
| 冻结集未回改 | `shasum -a 256 -c poc/poc-16-cli-skill/fixtures/frozen-manifests.sha256` 20/20 OK；`cases/case-gc/expected.json` 与 `input.json` 零改动（只新增仓内 GD-P30） | ✅ |
| 夹具入库可校 | `tests/fixtures/scripts/verify.sh GD-P30` → 全部通过（断言 6 条） | ✅ |
| fmt / clippy（`-D warnings`） | `cargo fmt --all` 后 `cargo clippy --all-targets -p jpa-parser-gc-log -p jpa-analysis-gc -p jpa-application -p jpa-app-cli -p jpa-app-desktop -- -D warnings` | ✅ |
| 另两例冻结用例的正式臂 | D-337 → Stage 9 `33-poc-16` 判定表 | ⏭ Stage 9 |

## 15. Stage 8a/8b 实施期登记（report 拆分 + HTML/PDF 导出）

### D-338 C10 拆分让 roster 到 **40**，而计划 §4 计数总表的 P9 目标写的是 39

**偏差**：计划 §4 表格「workspace 成员 / roster guard：现值 37 → P9 目标 **39**（bump 时机
Stage 1）」只算了 Stage 1 的 `agent-core` + `agent-skill`，而 §Stage 8 的 C10 又要求把
`application/src/report` 拆成**第四个**新 crate（`crates/report`）。两条要求各自自洽，
但 §4 的目标值不可能与 §Stage 8 同时成立——按 §4 起钉会把拆分本身判红。

**裁定**：以 §Stage 8 为准（拆分是 C10 的明文交付件），roster guard 落 **40**，
`crates/application/tests/architecture_guard.rs` 的增量注释逐轮记全（35→37→39→40）并把
「37 个名字」那句陈旧解释改写为不依赖具体数值的表述；`scripts/dev/p8-exit-gate.sh:38`
的读数注释同步为「P8 轮实测 37 / 38，P9 后 **40 / 44**」。§4 表格不改（它是入口轮基线
快照），本条即其 P9 增量补记。

**拆分的六条硬约束已钉成源码守护**（`crates/application/tests/architecture_guard.rs::
report_crate_stays_a_pure_render_layer`，六条均真断言非空转）：(1) **依赖方向**——
`report` 的 normal/build 面允许集只有 `jpa-kernel`/`jpa-domain`/`jpa-analysis-memory`
三枚（计划 §Stage 8 写的「依赖 domain/visualization/query」与实测不符：`visualization`
只在用例里用、`query` 零字段引用，故记入 dev 允许集而不是 normal，给一个不存在的耦合
开 normal 边就是在开后门）；`storage`/`data-access`/`data-format` 与三个入口 crate 全
部禁边；(2) **不得回指 application**——`src` 内出现 `jpa_application::` 直接判红（dev 环
会让 `cargo test -p jpa-report` 出两份元数据、同一个 DTO 被判成两个类型，实测 E0308
31 条，故需要 service 的用例必须在 `tests/`）；(3) **正向兼验**——`application` 必须真
依赖 `report`，且 `app-cli`/`app-desktop`/`agent-core` **三个消费者各自直依**`jpa-report`
（只靠兼容 re-export 等于没改 import）；(4) **入口面不破**——`crates/application/src/lib.rs`
保留 `pub use jpa_report::{…11 个渲染器 + ReportFormat}`，旧调用点不需要知道渲染层搬了家；
(5) **测试随码走且用例名不变**——按 §7 命令 5 的口径逐模块对账 `HEAD:crates/application/src/
report/*.rs` 的 `#[test] fn` 名单与新落点（`crates/report/src/*.rs` 内联 + `crates/report/
tests/*.rs` 集成）的并集：**十个模块 40 条用例名，丢失 0 条、新增 0 条**（anomaly 4 /
cpu 6 / diagnosis 6 / diagnostics 3 / gc 3 / lock 3 / memory 3 / monitoring 3 / thread 4 /
trace 5）。用例从 `src` 的内联 `mod tests` 提到集成测试就是第 (2) 条的结果，**名字与
断言逐字未动**。

### D-339 计划 §Stage 8 让「PDF 图表限制」登记 R-86，但该号已被 Desktop 渲染体量占用

**偏差**：计划 §Stage 8 原文「图表以文本摘要呈现的限制登记 **R-86**」，而 §5 风险清单里
R-86 是「Desktop 12 页体量与 egui 大数据渲染」，且该号已在 Stage 7 的 **D-326** 里被引用
为页面降级依据。一个号挂两事会让 Stage 9 的风险主行批次无法落笔。

**裁定**：PDF 无图形这条限制取下一个空号 **R-88**（本轮实测号池：`R 87`，Stage 9 前无
其它新增），落点三处一致：`crates/report/src/export/pdf.rs` 的模块注释、PDF 正文末尾的
自披露句（`风险登记表 R-88`）、以及 `tests/export_parity.rs` 里断言该句必须在 PDF 文本里
在场（只拿 PDF 的读者也要知道「PDF 无图形、数值仍以正文表格为准」）。**R-83~R-88 六条
主行仍按计划在 Stage 9 收口时一次性进 `JPA-P0-技术风险登记表.md` 主表**——本条只登记改号，
不提前占主表行。

### D-340 HTML/PDF 是 **库出口**，不扩 `ReportFormat` 词表：CLI/Desktop 至今只认 md/json

**背景**：`ReportFormat` 只有 `Json`/`Markdown` 两枚，且这三处把它当**契约面**用——
`admitted_labels()` 进 CLI 报错文本、`agent-core/src/skills.rs::format_tag` 进 Skill 产物
字段、POC-16 冻结集的 `expected.json` 里写着 `format` 的取值。加两枚变体等于改冻结契约
（违 O5）+ 改词表单点（违 PD-42/ADR-010 §5.6）+ 动 `enum_cardinality` 守护。

**裁定**：本轮**不接入口开关**——计划 §Stage 8 的交付项是「HTML/PDF 导出**落**
`report/export/`」与「HTML/PDF 对同一 report 语义一致测试」，没有要求 `--format html` 这个
用户可见取值。导出层以 `jpa_report::export::{to_html, to_pdf}` 的形态提供，**消费点是
Stage 9 的 `34-release-smoke` 步**（该步要求产真制品并复核 sha256），因此不是无出口的
死代码；把它接成用户可见开关需要契约面同步扩项，属 2.0.0 之后的独立 WP，本档如实记为
**未接**而不是「已支持」。

### D-341 GD-V1 的停顿基线 **0 → 338**（Stage 7d 解析修复的下游账）

**现象**：Stage 8a 的全仓回归里 `jpa-data-format --test fixtures_real` 报
`gc_log_version_matrix_is_parsed_and_reconciled` 红：`GD-V1 的停顿记录数变了（实测 338，
基线 0）`。

**取证（两向）**：(1) 临时探针实测六臂，**只有 GD-V1 变数**——GD-V1 `events=338
pauses=338 unparsed=13`，其余五臂与首轮基线逐字相同（GD-V2 `750/150/3309`、GD-V3
`500/2500/500`、GD-V4 `151/4532/453`、GD-V5 `384/3336/384`、GD-V6 `304/1520/304`）；
(2) 文本侧用**独立实现**复核（python 正则，不走被测解析器）：GD-V1 共 353 行，legacy 形
式 338 行，其中带 `, x secs]` 的 338 行、带 `[Times:]` 的 338 行。探针文件用后即删，未
留在仓内。

**裁定**：**338 是正解，0 是缺陷产物**。jdk8 传统 Parallel 的一行本身就是一次 STW
（`0.146: [GC (Allocation Failure) [PSYoungGen: …], 0.0071591 secs] [Times: …]`），
`pauses == events` 是这一族该有的形；Stage 7d 之前 `grammar.rs` 的两处缺陷（时长被
`[Times: … secs]` 吃掉、秒表被要求带 `s` 后缀）让 `duration_ns` 恒为 `None`，而
`normalizer.rs` 只在 `duration_ns.is_some()` 时发 `GC_PAUSE`，于是停顿数被算成 0。
按 PD-107 的纪律，重定必须留独立第二证据——理由与上述数字已写进
`crates/data-format/tests/fixtures_real.rs` 的 `GC_V_ARMS` 文档注释（引 D-334 / D-341）。
**不改 `tests/fixtures/INDEX.csv`**：GD-V1 的条件是区间式
`legacy_pause_count>=304;unparsed_line_count<=16`，0→338 落在同一判定内，夹具索引语义不变。

### PD-108 修解析器不重算下游 Golden 基线：Stage 7d 的回归漏跑 `jpa-data-format`

**过程缺陷（比 D-341 本身更该记）**：Stage 7d 修 `parser-gc-log` 时，回归只跑了
`-p jpa-parser-gc-log -p jpa-analysis-gc -p jpa-application -p jpa-app-cli -p jpa-app-desktop`
五个 crate——`jpa-data-format` 里那份**六臂硬编码条数**的矩阵用例不在这条清单上，于是
漂移被留到 Stage 8a 的全仓复跑才响。同型的失守在 PD-96/PD-102 已出现过：**改动面 ≠ 回归面**。

**进收口纪律**：凡修复「解析/归一化」层的输出计数，回归面必须由**引用该层的 crate 反查**
得出而不是手工列举——本轮起的反查口径：`rg -l "jpa-parser-gc-log|jpa-analysis-gc" crates/*/Cargo.toml`
得到的 crate 集合必须整体进 `cargo test -p …`；Stage 9 的门禁新增步若涉及同类修复，沿用这条
反查而不是抄本段的五个名字。

### D-342 宽表的版面裁定：三重互斥 ⇒ **整份转横向页**，而不是切数字或重复表头

**现象**：真渲染器验收（`sips -s format png` + PIL 数暗像素）暴露第一版 `pdf.rs` 的
版面缺陷——GD-P30 的分臂表有 **16 列**，竖版 A4 的可用宽只有
`595 - 56 - 56 = 483pt`，而这 16 列的**列间距本身就吃掉 150pt**（`COL_GAP=10 × 15`）。
首页实测有墨列带跑到 `x=594`（页宽 595、版面右界 539），即表格被推出页面。

**三重互斥（这是裁定的根据，不是调参结果）**：竖版 483pt 内下列三条不能同时成立——
(1) **不把数字从中间切开**（列宽下限必须 ≥ 该列最长 token，否则 `5242880.000` 会被
切成 `524288` + `0.000`，而一个被切开的数字就是一个不存在的指标）；
(2) **不重复表头文字**（数字多重集口径要求块模型里每个字符串恰好出现一次，列名
`occ p95` 自带数字 `95`）；
(3) **保住真表格形**（退成「一列一组」虽然不切数字，但读者拿不到跨列对照）。

**逐项排除的过程（三轮才收敛，见 PD-109）**：
- 第一版给 `wrap` 加超长 token 硬切 ⇒ 数字被切开，`the_number_multiset_…` 判红；
- 第二版改「字号与列宽同比例缩」——这一条本身是对的（token 宽与列宽都正比于字号，
  缩放不改变「放不放得下」的答案），但 16 列缩到 `ROW_SIZE_MIN=6.0` 仍需 ~858pt，
  触底后硬切仍在切数字；
- 第三版改「列宽永不窄于最长 token + 放不下转堆叠形」⇒ 数字保住了，但**按行**的
  `表头 = 值` 堆叠形把 `occ p95` 重复成每行前缀，PDF 侧 `95` 计数 2 vs 正文 1，
  多重集仍不等。

**裁定**：顺序改为「**竖版真表 → 横向真表 → 横向仍放不下才堆叠**」。
引入 `Layout{PORTRAIT,LANDSCAPE}`（`usable()`/`top()`），`to_pdf` 先走竖版，
`flow` 回报「有表被压到堆叠形」，一旦为真就整体改用 LANDSCAPE 重排；同一份 PDF
不混用两种朝向（混用会让读者以为换了报告）。堆叠形同时改为**按列成组**——每列先出
表头、再按源行顺序出该列各值，列间用不带文字的分隔线；这样即使落到最后一档，
「块模型里每个字符串恰好出现一次」也成立（不给行补序号，序号就是凭空多出的数字）。

**证据（本轮实测）**：
- GD-P30 真链路产物的页字典为 `MediaBox [0 0 842 595]`（横向），首页 PIL 复核
  `842×595`、暗像素 `3.9156%`、有墨列带 `56..747`（版面右界 `842-56=786` 之内）、
  有墨行带 `78..432`（下界 `595-68=527` 之内）——**不再冲出页面**；
- 钉住裁定的两条用例：`crates/report/src/export/pdf.rs` 的
  `a_wide_table_forces_the_whole_document_to_landscape`（14 列合成人造表，同时验
  「窄表不得无故转横向」的反向纪律），与 `crates/report/tests/export_parity.rs` 的
  `the_wide_arm_table_is_kept_as_a_real_table_on_a_landscape_page`（真夹具）；
- 导出层用例数：lib `23 passed`、`export_parity` `7 passed`。

**代价如实记**：宽表报告的默认纸型变了（横向），打印时读者需知道这一点；这属于
R-88 的同一披露面（PDF 侧图表以文本摘要呈现 + 非嵌入 CJK 字体），不另开 R 号。

### PD-109 只跑「字节反解」自检验不出版面缺陷，必须上真渲染器

**过程缺陷**：`pdf.rs` 首版的三条自检（`extract_text` 取回全部正文 token、数字多重集
相等、分页不丢序）**全部绿**，而 `sips` 渲染出的 PNG 实测表格冲出页面右界 55pt。
根因是内容流里 `Td` 给的是坐标而字节流只有文本顺序——**反解只能验「字在不在」，
验不了「字在页内不在页内」**。同理，`the_number_multiset_…` 也验不了「一个数字被从
中间切开后是否还是同一个数字」（切成两段后字符串不相等，反而是它拦住了切数字）。

**进收口纪律**：凡产出可分页制品（PDF / 打印视图 / 图位）的改动，验收必须包含一个
**与生成代码无关的第三方渲染器**（本轮用 macOS `sips` + PIL 数暗像素与墨带边界），
并把页幅/墨带写进偏差行而不是只留在终端日志；同理 Desktop 侧靠的是 egui `RawInput`
离屏测试（§11）而不是自侧 `run_ui` 返回值——自侧口径只能自洽，不能自证。另：本轮
三轮才收敛的直接原因是先改代码后算宽度；若第一轮就把「列宽下限=最长 token」写成
一个可断言的不变量（已落进 `column_widths` 的注释与用例），互斥会在纸面上先暴露。


## 16. Stage 8a/8b DoD 清单（report 拆分 + HTML/PDF 导出）

| DoD / 交付项 | 证据 | 状态 |
|---|---|---|
| C10 拆分：`application/src/report` → `crates/report`（jpa-report） | `ls crates \| wc -l` = **40**；`architecture_guard.rs:237` `let roster = 40usize`；`application` 与三个入口 crate 直依 `jpa-report`（D-338 六项守护） | ✅ |
| 测试随码走、**用例名不变** | python 逐模块比对 `git show HEAD:crates/application/src/report/<mod>.rs` 的 `#[test] fn` 名单与新落点（`crates/report/src\|tests`）并集 ⇒ 十模块 **40 条，丢失 0、新增 0**（anomaly 4 / cpu 6 / diagnosis 6 / diagnostics 3 / gc 3 / lock 3 / memory 3 / monitoring 3 / thread 4 / trace 5） | ✅ |
| 依赖面不越界（纯渲染层，不依 storage） | `report_crate_stays_a_pure_render_layer` 通过；normal 面只允许 `jpa-kernel`/`jpa-domain`/`jpa-analysis-memory` | ✅ |
| `export/html.rs`：零依赖模板 + HTML escape + SVG 内嵌 | lib 侧 `export::html::tests` **5 passed**；`escaping_covers_the_four_shapes_text_can_reach`、`the_round_trip_keeps_every_visible_token`、`a_chart_value_absent_from_the_body_is_refused` | ✅ |
| `export/pdf.rs`：pdf-writer 0.15.0 出文本/表格/结论证据清单 | lib 侧 `export::pdf::tests` **8 passed**（含折行不丢字、CJK 走 Type0/UTF-16BE、长报告分页不丢序、超长 token 硬切、宽表转横向） | ✅ |
| **HTML/PDF 对同一 report 语义一致**（计划 §Stage 8 DoD） | `cargo test -p jpa-report --test export_parity` → **7 passed / 0 failed**；走真出口 `GcService::analyze_gc_log_file(GD-P30)` → `GcReport::markdown()` → 块模型 → 两侧序列化器，四条口径见该文件头注释 | ✅ |
| PDF 真渲染可验（PD-109 纪律） | `sips -s format png` rc=0 → `842×595`；PIL 白底合成后暗像素 `3.9156%`、有墨列带 `56..747`（右界 786 内）、有墨行带 `78..432`（下界 527 内） | ✅ |
| 图表以文本摘要呈现的限制登记 | 计划写 **R-86**，该号已被 Desktop 渲染体量占用 ⇒ 落 **R-88**（D-339）；PDF 内部自披露，`pdf.contains("R-88")` 由用例钉住 | ✅ |
| 导出层有仓内真消费者（不留死代码） | `cargo run -p jpa-report --example export_sample -- .scratch/s8b-artifacts` 产三件：`report.md` 1464B `df1b1b87…4c94d0`、`report.html` 3287B `995963d8…a77d800`、`report.pdf` 5833B `6c3bd280…92e69d`（sha256 由 `shasum -a 256` 复核）；CLI/Desktop 可见开关**未接**，判为 Stage 9 `34-release-smoke` 消费（D-340） | ✅ |
| O7 零新增依赖名额 | 本轮只 `pdf-writer 0.15.0`（+ 已有 `serde_yaml_ng`）；HTML 模板/转义/SVG/PDF 排版全自研 | ✅ |
| fmt / clippy（`-D warnings`）/ 全仓回归 | `cargo fmt --all` 无差异；`cargo clippy --all-targets -p jpa-report -- -D warnings` EXIT=0；`cargo test --workspace --no-fail-fast` → **173 组 `test result: ok`、0 失败、EXIT=0**（`.scratch/s8b-fulltest-2.log`，含 `gc_log_version_matrix_is_parsed_and_reconciled` 复绿，D-341） | ✅ |
| triple 矩阵表 + `scripts/release/build-matrix.sh` | — | ⏭ Stage 8c |
| `ProductVersionInfo` + `.app`/`.dmg` + 离线升级包 + v0/v1/v2→v3 三臂迁移 + 恢复验证七项 | — | ⏭ Stage 8d |
| 版本 bump 0.5.0→2.0.0 + Cargo.lock 一致断言 | — | ⏭ Stage 8e |

## 17. Stage 8c 实施期登记（目标平台矩阵 + 兼容层 cfg 审查）

### D-343 跨平台支持的权威落点是 `scripts/release/`，不是领域代码；cfg 审查必须两类分治

**计划要求**（§Stage 8 / C8 / WP-P9-011）：目标 triple 矩阵表 + `scripts/release/build-matrix.sh`
干跑校验（产出预期制品清单与缺口）+ 兼容层 `cfg` 审查 + `ci.yml` 三 OS 矩阵复核；
Win/Linux/签名真机臂登记 R-84，WP 判 **CONDITIONAL**。

**落点选择的依据**：JPA-07-007 §2.1 明确把「系统最低版本、Rust Target、第三方工具版本」
交给**发布配置**管理并写了「不得硬编码进领域代码」。所以矩阵的权威数据源是
`scripts/release/target-matrix.tsv`（11 列 = 07-010 §5.2 的 8 项 + platform/support/
local_verdict），`docs/reports/JPA-P9-目标平台矩阵与跨平台缺口.md` §1 由它渲染，脚本第 6 步
反向校「六个臂是否逐一出现在文档里」——**文档漂移由脚本拦住**，不留给人工记忆。
不可推导的格子一律写「未真机验证（R-84）」而不是猜一个数字：macOS arm64 的下限写
「11.0（arm64 只存在于该版本起）」是唯一能从架构事实推出的，其余留空即结论。

**cfg 审查为什么要分两类**（这是本轮真正想清楚的一件事）：

| 类别 | 标志 | 失败模式 | 处置 |
|---|---|---|---|
| A 编译期符号 | `libc::`、`std::os::unix`、`std::os::windows` | 该臂**必然编译失败** | 就近无对照臂 ⇒ 硬红 |
| B 运行期 POSIX 路径 | `Command::new("/bin/…")`、`/proc/…`、`/usr/libexec/java_home` | 能编译，换平台只能靠降级 | **基线钉住**（`build-matrix.cfg-baseline`） |

B 类不能判硬红，因为它命中了不代表错（先判存在再降级是合法写法），而 grep 证明不了降级
是否正确；也不能不管，因为它是 Windows/Linux 臂上唯一的静默行为差异来源。钉基线 = 把
「新增」变成红、「消失」也变成红（PD-107 同型纪律）。当前在册 2 处，都是
`discovery.rs:766/881` 的**溯源标签字符串**而非文件系统访问（真访问点 231/241 行有
`cfg!` 早退），理由逐项写在矩阵文档 §3。

**三项真缺陷命中并已修**（审查的产出，不是先验清单——是先跑脚本才暴露的）：

1. `collector-attach/src/discovery.rs::current_euid` 裸调 `libc::geteuid()`。Windows 的
   libc 不导出该符号 ⇒ 该 crate 在 msvc 臂**必然编译失败**，而本机全仓测试恒绿（因为它
   是 unix）。这是「本机恒绿掩盖跨平台不可编译」的教科书样本。处置：拆 `#[cfg(unix)]` /
   `#[cfg(not(unix))]` 双臂；非 unix 返回 `u32::MAX` 哨兵而**不是 `0`**——`0` 会让每个
   root 属主的 JVM 落到 `judge_access` 的「同 uid ⇒ 可 attach」分支，等于把「不知道」
   说成「有权」，与 O9（审批永不自执行）、ADR-003 D6 相反侧；哨兵只会落到 `Unknown`。
   顺带把 `read_cmdline` / `read_exe` 的平台条件从注释写进代码（`if !cfg!(target_os =
   "linux") { return None; }`），行为不变，但审查规则能看见它。
2. `collector-attach/Cargo.toml` 把 `libc` 写在 `[dependencies]` ⇒ Windows 臂白拉一个
   原生依赖面（07-010 §5.3 要求逐目标检查）。改 `[target.'cfg(unix)'.dependencies]`。
3. `storage/Cargo.toml` 声明 `libc` 但**全 crate 零引用**（`statvfs` 因
   `#![forbid(unsafe_code)]` 走的是写探针文件路线，注释里还留着旧说法）。删依赖 +
   把「为什么不需要」写回注释。

**审查口径的边界必须自己说清楚**（否则读者会把「脚本绿」读成「编译器证明了每处平台
专有代码都在守卫里」）：它是 **lint 强度的就近启发式**，不是块级作用域分析。守卫行含
`cfg(...)` 与 `cfg!(...)`；A 类上溯 24 行、B 类 4 行（下探 6）。两个数字都是**实测校准**
出来的：收紧到 8 行时 `kernel/src/procres.rs:635/637/772` 产三条假阳（那里是
`#[cfg(unix)] { 长块 }` 写法，守卫到块内符号距离 17 行）；首版把测试门写成只认
`#[cfg(test)]`，于是 `collector-attach/src/transport.rs:366`、`collector-jmx/src/transport.rs:338`
的 `#[cfg(all(test, unix))]` 匹配不到，各 2 处 `/bin/sh` 被误判成 src 侧命中。**假阳与漏检
同害**：前者让审查失去可信度，后者让缺陷出厂。做块级需要真解析器，而 O7 白名单只有两项
外部依赖、不含 proc-macro——所以选「就近 + 如实标注强度」。

**ci.yml 复核的一条硬事实**：`workspace` job 三 OS 齐备且 `fail-fast: false`，符合
§5.1；`poc` job 只有 macOS/Ubuntu 是有意为之（Windows runner 的 JDK 与路径分隔符差异会把
POC 变成噪声臂）。但本仓库 `git remote -v` **为空** ⇒ 该 workflow **从未被触发**，同一套
命令序列的权威执行面始终是 `scripts/quality-gate.sh` 的本地跑批 + 原始输出归档。所以
「CI 有三 OS 矩阵」≠「三 OS 真跑过」，后者仍受 R-84 约束——这句必须写在结论里，否则
矩阵文档会被引用成「跨平台已被 CI 验证」。

**判定**：WP-P9-011 = **CONDITIONAL**。矩阵六臂定义齐备且可复算；跨平台**编译**面两臂已
真跑（40/40、40/40、24/40）；跨平台**运行与真机**面一臂未达（R-84）；签名与公证显式
**Unsupported**（R-85）。缺臂本身不是脚本红项（它是已登记的环境限制），脚本拦的是
「表与真环境不一致」和「兼容层没有对照臂」这两类可以当场拦住的东西。

### PD-110 「可复算命令」没真跑过 = 虚假承诺；本机工具缺席会让整条口径静默失效

本轮为登记 D-343 而重跑 §7 命令时，发现该节自己的三个缺陷：

1. 标题写「全部与 cwd 无关——D-304 纪律」，而命令 1 的 python 用的是**相对路径**
   `docs/reports` ⇒ 换目录跑就得不同结果，标题与内容直接矛盾；
2. 命令 2/5 用 `rg`，而**本机根本没装 ripgrep**（`command -v rg` 空，
   `/opt/homebrew/bin`、`/usr/local/bin` 均无）⇒ 这两条从未被真跑过，却支撑着
   「33 行 pinned 断言」「136 条用例名」这类基线叙述。它们此前是被**其它手段**（工具内
   Grep）验证的，文档里却写成了 shell 命令；
3. 命令 4 的 `cd poc/…` 未包子 shell ⇒ 执行完命令 4 后，命令 5 的
   `crates/*/tests/*.rs` glob 会在错误目录下展开成空。

已全部改掉（§7 现以 `cd "$(git rev-parse --show-toplevel)"` 开头，rg 换 POSIX `grep -rn -E`，
cd 进子 shell），并**逐条真跑**通过：命令 1 → 当时输出 `D 343 / PD 110 / R 89 / ADR 11`（本节
登记完再跑为 `D 344 / PD 111 / R 90 / ADR 11`，差异全部来自「下一轮起点」那句的自引用，
详见 §6）；命令 2 →
33 行 + `mapped >= 44`；命令 3 → poc-16 三组 `test result: ok`；命令 4 → diff 空（20 条全过）；
命令 5 → 136 条；命令 6 → `BUILD-MATRIX=PASS`。

**可复用教训**：文档里给出的每一条「复算命令」都必须**在本机 shell 里真跑一次**，并把
输出贴进文档当证据；引入环境依赖工具（`rg` / `jq` / `sips` / `hdiutil`）前必须先确认它在
PATH 上，否则「可复算」只是纸面属性。判据：命令的退出码与关键输出行是否被逐字记录。
适用边界：本仓所有 `docs/**` 里的复算段、门禁步脚本、以及「权威轮」叙述的取证链。

## 18. Stage 8c DoD 清单（目标平台矩阵 + cfg 审查 + CI 复核）

| DoD / 交付项 | 证据 | 状态 |
|---|---|---|
| 目标 triple 矩阵表（唯一数据源，不进领域代码） | `scripts/release/target-matrix.tsv`：表头 11 列，6 臂（macOS arm64/x86_64、Windows arm64(规划)/x86_64、Linux x86_64/aarch64）；07-007 §2.1 落点依据见 D-343 | ✅ |
| `build-matrix.sh` 干跑产出制品清单与缺口 | `.scratch/s8c-matrix.log`；第 4 步逐臂打印 8 项，第 5 步缺口四条（§5.4 第 4/5 条 6 臂全不成立、§5.5 真机 8 项仅 1 臂有证据、§6.2 Win/Linux 制品不可产、签名 Unsupported） | ✅ |
| 表自检拦住「手写错一个字母就发布」 | 逐 triple 对 `rustc --print target-list`（6/6 存在）；列数不等即红；`set -u` 下 CJK 紧跟变量名会吞字节 ⇒ 全部 `${var}` 形式（实测踩过） | ✅ |
| 「std 是否在位」必须现算不信表 | 第 2 步调 `rustup target list --installed`：实测在位 3 臂（含 `x86_64-pc-windows-msvc`），首轮摸底「Win/Linux 交叉工具链全部缺位」在 std 层不准确，已按实测改口 | ✅ |
| 兼容层 cfg 审查可执行 | 扫描 `crates/*/src/**/*.rs` **394 个文件**；A 类未挡 **0** 处、B 类命中位点 **1** 个（2 处标签，已 `--bless` 入基线并逐项写理由） | ✅ |
| 审查命中的真缺陷已修且已回归 | `discovery.rs` `geteuid` 双臂 + `read_cmdline`/`read_exe` 显式 `cfg!` 早退；`collector-attach` libc 改按目标引入；`storage` 删除零引用 libc。`cargo test --offline -p jpa-collector-attach -p jpa-storage -p jpa-kernel --no-fail-fast` → **13 组全 ok、EXIT=0**（`.scratch/s8c-regress.log`） | ✅ |
| 脚本两条失败分支真跑过（PD-94） | ① 删 `#[cfg(unix)]` ⇒ `EXIT=1` 且命中行精确指 `discovery.rs:428`；② 基线计数 2→5 ⇒ `EXIT=1` 报「基线记 5 处，实测只剩 2 处」；两处均已还原并复跑绿 | ✅ |
| `--check` 真跑逐臂 cargo check 的实测数 | aarch64-apple-darwin **40/40**、x86_64-apple-darwin **40/40**、x86_64-pc-windows-msvc **24/40**（阻断：15 臂经 `libsqlite3-sys(bundled)`，1 臂 = `jpa-agent-jvmti` 自身 `.pic(true)` + 无 `include/win32`）；`.scratch/s8c-check/build-matrix.log` | ✅ |
| `ci.yml` 三 OS 矩阵复核 | §4 四条：workspace 三 OS 齐备 / poc 两 OS 有意为之 / `git remote -v` 空 ⇒ workflow 从未触发 ⇒「有矩阵」≠「真跑过」 | ✅ |
| 文档与数据源不漂移 | 脚本第 6 步：6 个臂逐一出现在矩阵文档（输出 `6 个臂…：6`）；矩阵文档 §2 的悬空引用「见命令 3 实测输出」已换成实测表 | ✅ |
| §7 复算命令逐条真跑 | PD-110：三处缺陷已改，命令 0–6 全部实跑通过，输出记录在 §17 | ✅ |
| 矩阵脚本接入权威门禁步 | — | ⏭ Stage 9（与 `34-release-smoke` 同批，40→43 步） |
| `ProductVersionInfo` + `.app`/`.dmg` + 离线升级包 + v0/v1/v2→v3 三臂迁移 + 恢复验证七项 | — | ⏭ Stage 8d |
| 版本 bump 0.5.0→2.0.0 + Cargo.lock 一致断言 | — | ⏭ Stage 8e |

## 19. Stage 8d 实施期登记（发布工程：.app/.dmg + 离线升级包 + 九版本）

### D-344 发布面的七项真缺陷——全部由**首次真跑**命中，不是先验清单

**计划要求**（§Stage 8 / WP-P9-012 / C9）：`ProductVersionInfo` 落 contracts；`.app` bundle
+ `hdiutil` 打 `.dmg`；离线升级包（Manifest + sha256 + Migration + 升级/回滚说明；签名
Unsupported）；DB v0/v1/v2→v3 三臂迁移演练 + `backup_record` 备份回滚 + 恢复验证七项
（07-010 §13.5）。DoD 硬项：「**dmg 可挂载、headless 启动**；迁移三臂绿；`jpa version`
输出九版本对象」。

本轮之前已落盘的只有模型与脚本正文（三份 `scripts/release/*.sh` 一个都没跑过）。把它们
真跑起来之后，**七项缺陷在两条命令内全部暴露**。逐项记录如下，每项都给了「证据 + 处置 +
为什么单看代码想不出来」。

| # | 真缺陷 | 暴露方式（实测） | 处置 |
|---|---|---|---|
| 1 | `config.rs` 目录项校验用 `path.extension().is_some()`，把**末段带点的合法目录**判为非法 | `mktemp -d` 产物直接报 `配置非法: [path] data_dir: 该项应为目录，不应带扩展名`，三份脚本的每处临时数据目录全红 | 判定改为**文件系统事实**（`exists() && !is_dir()`），并补双向用例 `a_directory_whose_name_contains_a_dot_is_not_rejected` / `an_existing_file_in_a_directory_key_is_rejected` |
| 2 | `upgrade.rs` 的 `file-hash` 覆盖判据拿 `size_bytes == 0` 当「摘要不可信」的代理 | `jpa release verify` 对**真包**报 `MissingItem("file-hash")`、`ok:false`；清单里 20 个条目命中 | 判据改为「算法声明一致 + 清单非空 + 每条摘要格式合法」；空文件的 `e3b0c442…` 是合法摘要，长度失配已在 `verify_files` 单独报 |
| 3 | 发布包载荷混入 20 个 `.gitkeep`（每个 Skill 的 `examples/`、`references/` 各一个） | 同上清单的 `files` 表 | 打包脚本清理 `.DS_Store` 与 `.gitkeep` 并删空目录；**Rust 侧不放松**「未归类即拒包」，否则另一条不清理的打包路径会静默少验一个载荷 |
| 4 | 签名面声明「不做 ad-hoc 签名」在 Apple Silicon 上**不成立** | `codesign -dv` 显示 `Signature=adhoc` + `flags=0x20002(adhoc,linker-signed)`——链接器强制写的，不是我们能「不做」的 | `SIGNING_UNSUPPORTED_REASON` 常量、`UPGRADE.md` §0、两份脚本注释全部改为「**无发布者身份**」口径，并写明 adhoc 是运行前提 |
| 5 | 脚本自己违反了自己注释里的警告：`Contents/MacOS/JPA` 会盖掉上一行刚拷的 `MacOS/jpa` | 代码审查 + APFS 事实（缺陷 #2 同一坑的第二现场） | GUI 可执行改名 `jpa-desktop`，`CFBundleExecutable` 同步；plist 自检改为**按声明名反查文件**，不在大小写不敏感卷上硬断 |
| 6 | 制品名两处凭直觉写错：bin 名不是 `jpa-app-desktop`、cdylib 不是 `libagent_jvmti.dylib` | `ls target/release/` + `[[bin]] name` + crate 名 | 改为 `jpa-desktop`（package 名才是 `jpa-app-desktop`）与 `libjpa_agent_jvmti.dylib`（crate 名下划线形式） |
| 7 | shell 里 `$VAR` 紧跟全角标点，在 C locale 下被并入变量名 | `make-app-bundle.sh: line 66: PROFILE\<bad byte\>: unbound variable` | 全仓 `scripts/**/*.sh` 机械改写 14 处为 `${VAR}`（含 `quality-gate.sh` **1 处既存缺陷**）；复扫 0 命中，并在 `LC_ALL=C` 下重跑三份脚本验证 |

**由 #4 顺带发现的两个哨兵值陷阱**（同一轮里连撞两次，值得单列）：

- 「`grep Signature=` 即判已签名」是错的——arm64 链接器必然写 `Signature=adhoc`；
- 「`grep '^TeamIdentifier='` 即判有开发者身份」也是错的——codesign 对**未**签名的 bundle
  输出哨兵值 `TeamIdentifier=not set`，那说的是「没有」。修成 `case` 判空/`not set`，
  并补 `Authority=` 与 `Sealed Resources=none` 两道更强的反证（真 Developer ID 会绑定
  Info.plist 并封存资源）。实测留档：`Info.plist=not bound`、`Sealed Resources=none`。

**系统下限抽取的贪婪匹配缺陷**：`sed 's/.*\([0-9]*\.[0-9]*\).*/\1/p'` 对 TSV 里的
`macOS 11.0（arm64 只存在于该版本起）` 抽出的是 **`1.0`** 而不是 `11.0`——贪婪前缀 `.*`
可以从第一个 `1` 之后起匹配。写进 Info.plist 就是一个假的 `LSMinimumSystemVersion`。
改用 `awk` 的 `match()`（取**最左**匹配）后实测为 `11.0`。

**`sha2` 直依赖的 O7 合规论证**：`crates/application/Cargo.toml` 新增 `sha2 = { workspace = true }`
用于**流式**摘要（`storage::hash` 是 `pub(crate)`、`jpa_audit::integrity::sha256_hex` 一次性整读，
都不适用于 21 MB 制品）。`sha2 0.11` 早已在 workspace 依赖表内（storage/audit/security/
parser-core/agent-skill 共用），**Cargo.lock 包集合不因本行改变**；O7 白名单只约束**新增外部
依赖**（本轮为 `serde_yaml_ng 0.10.0` + `pdf-writer 0.15.0` 两项），此处是把既有依赖多开一条
使用边，不是新增依赖。全仓亦无 Cargo.lock/外部依赖集守护测试（grep `Cargo.lock`、`O7` 在
tests 与 `quality-gate.sh` 内零命中），故无需同步基线。

### PD-111 三种「自我旧结论」型假信号：未跑、记供、字段存在不等于有值

本轮最有价值的过纪律收获，来处都是**我自己上一轮留下的结论或声明**：

1. **「写完没跑」不等于绿**。上一轮记的是「五 crate clippy 全绿」，但本轮真跑
   `cargo build --release` 立即抓到两个编译错：`CHECKSUM_INDEX_NAME` 没进 app-cli 的
   import 列表、`UpgradePackage::load` 的 `match` 对五 variant 只写了两分支（非穷尽）。
   结论：那次 clippy 覆盖的不是最新代码。**「绿」只能指本次跑过的命令的本次退出码**，
   不能从上轮搬运。同理，`PackageError` 的 match 刻意不用 `_ =>`：`_` 会把「以后新增
   一个错误形态」变成静默的退出码漏网。
2. **凭上一轮结论写断言会写坏正确代码**。上轮我得出「`nine_versions` 不是 serde 字段」，
   本轮差点据此改掉 `make-dmg.sh` 的 `len(nine_versions) == 9`；先跑了真出口才发现
   CLI `version` 的 `data.nine_versions` **确实存在且 len=9**——上轮那个结论说的是
   `UpgradeManifest.versions`（另一个类型）。两个教训合一：**结论必须当轮复测**，
   尤其当它马上要变成代码时。本轮只把它从「数数」加强为「九个 label 精确匹配 §4.3」，
   而不是改掉。
3. **grep 到字段名不等于字段有值**（哨兵值）。`Signature=adhoc` 与 `TeamIdentifier=not set`
   在同一轮里连撞两次：前者把验收判成「竟然签了」，后者把「没签」判成「有开发者身份」。
   反证类检查必须先看**真输出全文**再定条件，不能按字段名推理。
4. **假绿断言的第三种形态**（延续 PD-109）：`assert_eq!(spec.to_schema_version,
   supported_schema_version())` 是同源自比恒真。本轮又得到一个实例：新用例里填
   `ProductVersionInfo::base(0)` 被 `SchemaVersionConflict` 拖住 `version-manifest` 而红——
   那是一次**有用的红**，它证明 C5 的手填探测真在工作。断言要往**未经转换的源**上推
   （`i64::from(u32) == jpa_storage::SUPPORTED_SCHEMA_VERSION`）。
5. **untracked 文件的还原不能用 `git checkout`**（静默无效）。本轮失败分支真跑全部先
   `cp` 副本再改，跑完 `cp` 回去；`git status` 对未跟踪路径不会报错，只会给你一个
   「已还原」的错觉。
6. **贪婪正则抽版本会静默出错**：`.*\([0-9]+\.[0-9]+\).*` 对 `macOS 11.0` 抽出 `1.0`。
   抽取类操作一律跑一次并把实得值打出来看，不要只看「非空」。

### 失败分支真跑留档（PD-94 纪律）

三条退出码路径全部在**真制品**上跑过，不靠用例推断：

| 注入 | 期望 | 实测 |
|---|---|---|
| `docs/UPGRADE.md` 尾部追加若干字节 | 12 `DataIncomplete` | **12**，且同时报 `SizeMismatch{5794→5816}` + `HashMismatch{0465a5df…→27488e03…}` |
| `mv manifest.json` | 4 `TargetNotFound` | **4** |
| `manifest.json` 截成非法 JSON | 11 `ParseFailure` | **11** |
| 全部还原后复验 | 0 | **0** |

还原一律用 `cp` 副本（见 PD-111 第 5 条）。

## 20. Stage 8d DoD 清单（发布工程）

| 项 | 实测证据 | 结果 |
|---|---|---|
| `jpa version` 输出九版本对象（§4.3） | 真出口 `data.nine_versions` 九个 label 齐（product/desktop/cli/core-engine/data-schema/database-schema/agent-skill/native-component/external-tool-compat）；`desktop` 诚实写 `UNSET` | ✅ |
| `database_schema_version` 不手填（C5） | 出口与迁移目标均为 **3**；`release pack` 取包内 CLI 自报值；手填探测用真红验证过（填 `base(0)` 即触发 `SchemaVersionConflict`） | ✅ |
| `.app` bundle 组装 + plist 数字取真出口 | `make-app-bundle.sh` RC=0；`LSMinimumSystemVersion=11.0`（从 TSV `sys_min` 抽）、版本从 `jpa version --json`、`CFBundleExecutable` 按声明名反查文件存在且可执行 | ✅ |
| **dmg 可挂载**（计划 DoD 原话） | `hdiutil create`(UDZO) → `verify` → `attach -readonly -nobrowse` → 卷根有 `JPA.app/Contents/MacOS` → `detach` 全链绿；产物 19,070,067 B，sha256=`6d76b34c7de9344d73430c19ff133f14b579ec3371c6c45240447613fcc7da3b` | ✅ |
| **卷内 headless 启动**（计划 DoD 原话） | 跑的是挂载卷里的那份 CLI（非 `target/release` 原件）：`version` 自证 0.5.0 + 九 label 齐、`doctor` 退 0、**写探针被拒**确认卷真只读 | ✅ |
| 离线升级包 §12.4 八项 | `release checklist` 输出 **8/8 覆盖**、26 个文件、`problems: 0 条`；签名/版本/哈希三项为属性项也判实质覆盖 | ✅ |
| 逐文件摘要独立可验 | `jpa release verify` 绿 + **`shasum -a 256 -c SHA256SUMS` 全部 OK**（拿第三方实现交叉复核自家流式摘要）；manifest sha256=`e7e9ff84e1501dad2a4c302dc360968bd85fc7ed14d048d3d34a02bf23ca9864` | ✅ |
| 只验不装（§12.1/§12.3） | CLI **无 `install` 子命令**，出口停在校验；`requires_user_confirmation=true` 与 `requires_backup=true` 有守护用例 | ✅ |
| 三条退出码真跑 | 12 / 4 / 11 均在真制品上注入后得到，还原后复验 0 | ✅ |
| 迁移三臂 v0/v1/v2→v3 + 备份回滚 | `crates/storage/tests/upgrade_drill.rs`（上轮）；本轮额外在包内清单验证 `migration` 段 0→3 与六表清单 | ✅ |
| 恢复验证七项（§13.5） | 真出口用例（上轮）；`UPGRADE.md` 附表透传其中一项为已修缺口（D-344） | ✅ |
| 发布正文三份 | `docs/release/{UPGRADE,ROLLBACK,MIGRATION-V2-to-V3}.md` 均为非占位正文（够 `MIN_GUIDE_BYTES`），随包交付并被清单索引 | ✅ |
| 签名面 Unsupported 而非「已兼容」 | plist `JPA-Signature=UNSUPPORTED`；`codesign` 反证三重：`TeamIdentifier=not set`、无 `Authority=`、`Sealed Resources=none`；`spctl -a -vv -t exec` 实测拒（`code has no resources but signature indicates they must be present`） | ✅ |
| 新代码门禁复跑 | `cargo fmt --all --check` RC=0；`clippy --all-targets -- -D warnings`（application/app-cli）RC=0；`architecture_guard` **17 passed**；`upgrade::` **19 passed**；`config::` **28 passed** | ✅ |
| 三份脚本接入权威门禁（`34-release-smoke`） | — | ⏭ Stage 9（40→43 步） |
| 版本 bump 0.5.0→2.0.0 | 已完成并重跑三份脚本：`CFBundleShortVersionString = 2.0.0`、`dist/jpa-2.0.0-aarch64-apple-darwin.dmg`、离线包 manifest 换为 2.0.0 轴（逐项实测见 §21） | ✅ Stage 8e |

Stage 8d 追加 **D-344** 与 **PD-111**（本轮**不占新 R 名额**：签名面沿用 **R-85**、
跨平台臂沿用 **R-84**）。2026-12-08 在写入本节**之后**以 §7 命令 1 实测复算为
**D 345 / PD 112 / R 91 / ADR 11**，逐项成因已查明而不是一句「自引用」放过：
D-345 / PD-112 / R-91 **各仅 1 处**，均来自下面那句「下一轮起点」；已正式登记的编号
上界是 **D 344 / PD 111**。`docs/adr/` 实存上界仍为 **ADR-010**，`ADR-011` 同样是该
自引用机制的产物。

**但 R 维度的复算结果不能照上面读**（本轮新查出的一处跨文档缺口，它比号池本身重要）：

| 事实 | 实测 |
|---|---|
| 风险主表上界 | `docs/reports/JPA-P0-技术风险登记表.md` 的表内行只到 **R-82**（P8 收口态，140 行） |
| P9 六条风险的落册情况 | **R-83 4 处 / R-84 20 处 / R-85 10 处 / R-86 8 处 / R-87 1 处 / R-88 8 处** 引用，但主表行 **全为 0** |
| 口径不一致 | 本文档 109 行写「R-83~R-87（计划 §5 五条风险）」，751 行又写「R-83~R-88 六条」 |

即：P9 的六条风险一直只在入口文档里被**引用**，从未按计划 §Stage 9 原文「风险主行
R-83~R-86」落进主表。因此：**风险主行的真实起点是 R-83**（不是号池扫到的 R-91），
而号池里的 R-89~R-91 全部是历史与本轮「下一轮起点」句的自引用，**不得拿它们当起点起号**。
本项连同「五条 vs 六条」的口径归一已挂 **Stage 9 收口必做**（见 §20 表尾与计划 §Stage 9）。

因此**下一轮起点：D-345 / PD-112 / R-83（风险主行从 R-83 起补登记，不是 R-91）/ ADR-011**。

## 21. Stage 8e 实施期登记（版本 bump 2.0.0 + Cargo.lock 一致守护）

计划 §Stage 8 / WP-P9-012 的最后一项是「bump 到 2.0.0」。本轮真的把
`[workspace.package] version` 从 `0.5.0` 改成了 `2.0.0`，并把发布三脚本重跑了一遍。
以下是这一项的取证，以及两项新登记。

### D-345 `Cargo.lock` 一致守护的失败分支在端到端层面不可真跑：cargo 会自愈

计划要求「Cargo.lock 一致断言」。守护写好后按 **PD-94** 纪律要做失败分支真跑，但
**直接改真 `Cargo.lock` 是做不到的**：`cargo test` 在用例执行之前会重新求解依赖并
把锁写回去，注入的错误先被它修好了——于是这种「验证」只会得到绿，而那是一枚假绿。

处置是把守护拆到**能自证的粒度**：

1. 扫描器抽成可注入文本的 `parse_lock_packages(&str)`，另加一条合成夹具用例钉住三处
   会误判的噪声——文件头的 `version = 3`（不属于任何包）、块间 version 泄漏、
   依赖列表里的内联表 `{ name = …, version = … }`；
2. 源码级变异真跑：把 `source = ` 的判定短路为 `external = false`，
   `cargo_lock_versions_match_the_workspace_members` 与
   `lock_scanner_separates_local_packages_from_third_party_ones` **同时 FAILED**，
   前者把 308 枚第三方包全部当成本地条目（差异集里当场出现 `foreign-types` /
   `glutin-winit` / `heck`）；还原后 `architecture_guard` **19 passed**（17 → 19）。

守护本身的三条断言：成员集合 == lock 的本地条目集合（双向）、逐包
`lock.version == cargo metadata 声明版本 == env!("CARGO_PKG_VERSION")`、
以及「锁里落在工作区版本上的条目数 == 成员数」——最后一条是防**全文替换式 bump**：
实测 bump 前 `Cargo.lock` 有 43 处 `version = "0.5.0"`，只有 40 处是工作区成员，
另三处属于 `foreign-types` / `glutin-winit` / `heck`。因此本轮用的是
`cargo update --workspace`，不是 `sed`。用计数而不是点名三枚包加旧版本号：后者会把
`0.5.0` 这枚已过期的数字永久钉进守护，下次 bump 又得改。

### PD-112 「grep 排除失败行」会把测试函数名读成失败组

统计本轮全仓回归时用 `grep "^test result" | grep -v "0 failed"` 筛失败，结果返回 27 行——
逐行看下去全部是**测试函数名**里带 `result::` 的行（如
`test result::artifact::tests::… ... ok`），一行失败也没有。这不是「0 失败」的运气，而是
统计口径写错：`^test result` 并不只匹配 `test result: ok. …` 汇总行，也匹配以
`result::` 模块名开头的用例行。本项登记的意义在于：**用词表形状做统计，必须再钉一次
正向条件**（本轮的权威判据是 `cargo test` 的 **EXIT=0**，而不是我自己 grep 出来的行数）。

### 跨语言 bump 的两个守护也做了变异证明

把两个 `.java` 的 `BRIDGE_VERSION` 回退到 `"0.5.0"` ⇒
`attach::tests::operation_names_match_the_java_dispatch_table` 与
`bridge::tests::operation_names_match_the_java_dispatch_table` **同时判红**（断言文本
「Java 的 BRIDGE_VERSION 与本 crate 版本不符」）；改回 `"2.0.0"` 后各自 `1 passed`。

C5 裁定里「必须保持」的一侧也已守住：`crates/application/src/upgrade.rs` 的
`min_product_version: "0.5.0"`（两处）与 `build_manifest(…, "0.5.0", …)` 的五个夹具
调用点是**可升来源下限 / 来源版本**，不是当前版本，bump 时一律不改。

### bump 后保留的 `0.5.0` 清单（刻意保留，不是漏改）

| 位置 | 为何保留 |
|---|---|
| `upgrade.rs` `min_product_version` ×2、`build_manifest` 来源轴 ×5 | C5：单跳 `0.5.0 → 2.0.0` 的**来源端** |
| `scripts/release/make-offline-package.sh` `FROM_VERSION=0.5.0` | 同上，它是发布决策的默认值，不是代码事实 |
| `collector-{jmx,attach}` 测试里的 `"bridge_version": "0.5.0"` ×3 | 合成握手载荷，只用于「缺字段即报错」用例，不参与与产品版本的等值比对 |
| `diagnostics` 的 `jpa-agent/0.5.0+fixture` / `jpa-agent-0.5.0` | 显式标注为 fixture 的构建串 |
| `domain/src/gc.rs` 的 `VersionComponent::Parser, "0.5.0"` ×2 | Parser 轴，与产品轴无关 |

另有两处「文字上的旧号」要分开看：`contracts/src/version.rs` 的 **C5** 注释本就写的
「0.5.0 → 2.0.0」，它是裁定本身，**不改**；需要改的是 `agent-core/src/skills.rs` 的
`MIN_PRODUCT_VERSION` 注释——它原写「Stage 6（产品仍是 0.5.0）」，常量 `1.0.0`
的区分是对的，但那句括注把「本轮产品版本」当成事实钉进了注释，bump 当天它就变成
一条错话，而且会诱使下一个读代码的人去「修正」常量本身。已改写为与发布号无关的表述。

### bump 后三份发布脚本重跑（全 RC=0）

| 制品 | 实测 |
|---|---|
| `dist/JPA.app` | `CFBundleShortVersionString = 2.0.0`、`LSMinimumSystemVersion = 11.0`、`JPA-Signature=UNSUPPORTED`；开发者身份 `not set`、`Sealed Resources=none`、`spctl` 仍拒；bundle 内 `doctor` 退 0 |
| `.dmg` | `dist/jpa-2.0.0-aarch64-apple-darwin.dmg` 19,074,159 B，`sha256=fe37c3971df9682f3e97b7b2ec1d963d3feafca4b5ff08b40159290340e60d80`；只读挂载 + 卷内 headless `version` 自证 2.0.0 + 九 label 齐（`database-schema=3`）+ 写探针被拒 |
| 离线升级包 | 26 个文件、§12.4 八项 **8/8**、`jpa release verify` 0 问题、`shasum -a 256 -c` 全 OK；manifest `sha256=76d845bb1a9a9e1ed6d782c1c8e26ca425c468ef21c04fecf57db2e015c6bec6` |
| CLI 直读 | `jpa version`：`product/cli/core-engine = 2.0.0`、`database-schema = 3`、`native-component = jpa-agent/2.0.0+temurin-21.jdk#1447b+vt=na`、`build-id = 2.0.0-aarch64-apple-darwin-unknown`；`desktop = UNSET` 是 **frozen 设计**（`app-cli/tests/version_surface.rs:191` 钉住「CLI 进程不是 Desktop ⇒ 必须是可读的缺席」），不是缺陷 |
| 旧制品 | `dist/jpa-0.5.0-aarch64-apple-darwin.dmg`（上一轮产物）仍在目录里，**以文件时间区分**；权威制品是上面那枚 2.0.0 |

### 本 Stage 门禁复跑

- `cargo test --offline --workspace --no-fail-fast` → **EXIT=0**；`^test result:` 汇总行共
  **176 组，全部 `ok`**（同一条 grep 还会带回 27 行函数名里带 `result::` 的用例行，
  它们不是失败组，见 **PD-112**）；
- `cargo fmt --check` 无差异；`cargo clippy -p jpa-application --tests --all-features -- -D warnings` RC=0；
- `architecture_guard` **19 passed**（本 Stage 新增两条：`cargo_lock_versions_match_the_workspace_members`、`lock_scanner_separates_local_packages_from_third_party_ones`）。

Stage 8e 追加 **D-345** 与 **PD-112**（不占新 R 名额：bump 面不产生新风险，签名面与
跨平台臂仍沿用 **R-85** / **R-84**）。写入本节**之后**以 §7 命令 1 实测复算为
**D 346 / PD 113 / R 91 / ADR 11**（前三项末位仍是指向「下一轮起点」那句的自引用，
R 维度维持 §20 已查明的结论：主表实存上界仍是 **R-82**）。
**下一轮起点：D-346 / PD-113 / R-83（风险主行仍从
R-83 起补登记）/ ADR-011**。

> 上面那句是 **Stage 8e 当时**写的。Stage 8e 之后 **R-83~R-88 六行已落主表**（87 行、ID 上界 R-88），
> 而 Stage 9 全程登记的号是 **D-346~D-358 / PD-114~PD-124**（不是一句「D-346 / D-347 / D-348 +
> PD-114 / PD-115」能盖住的——仅本节 §22.6 一项就写了 D-349~D-358 十条），起点以 **§22.8** 那行为准。

---

## 22. Stage 9 实施期登记（fuzz 第 9 目标 + 门禁 43 步 + 两张判定表）

### 22.1 fuzz 第 9 目标 `tool_call_input`（裁定 **C7** / 偏差 **D-346**）

| 项 | 实测 |
|---|---|
| 被测面 | `jpa-contracts` 的统一 Tool 输入输出模型（`CapabilityInput` / `ToolDescriptor` / `CapabilityOutput` / `EvidenceRef`）+ `jpa-agent-skill` 的 `SkillManifest` 双臂 |
| 为什么不绑 `jpa-agent-core` | `agent-core → application → storage` 会把 sanitizer 图拖进整个存储层，而三条安全谓词的**判定本体全住 `contracts`**；绑定越宽，单位时间的有效探索越少 |
| 预言条件 | 七道（未声明参数拒收集完备、预算上取整不越过平台上限、`verify_issued_by` 三态、十五错误码×状态映射、status 八态卡、C1 双臂同源、O9 fail-open 闭环） |
| 语料 | 24 条入库种子（目标名即目录名）；全仓 **199 条 / 2 443 951 B**。**口径**：这是排除 `fuzz/corpus/README.txt` 的种子数（现算 `find fuzz/corpus -type f ! -name README.txt` 同得 199 / 2 443 951）；直接 `find fuzz/corpus -type f` 得 **200 / 2 481 307 B**，差的 1 件就是根 `README.txt`（**37 356 B**，两口径逐字节互校），不得读成语料长了 |
| 种子层证明 | `crates/agent-skill/tests/fuzz_seeds.rs` 七用例全绿（**7 passed; 0 failed**），全部是**双向集合相等**而不是「至少一条能解」 |
| 基线 | 9 目标各 ≥120 s 全 `rc=0`（下表），会话 `fuzz/sessions/20261208T071010Z-p9-fleet/` |

| 目标 | rc | 墙钟 s | runs | deadly | unrecognized |
|---|---|---|---|---|---|
| parse_jfr | 0 | 133 | 1 284 | 0 | 0 |
| parse_gc_log | 0 | 132 | 2 448 | 0 | 0 |
| parse_thread_dump | 0 | 132 | 23 452 | 0 | 0 |
| parse_profile | 0 | 133 | 9 938 | 0 | 0 |
| parse_hprof | 0 | 133 | 85 969 | 0 | 0 |
| parse_otel | 0 | 133 | 66 568 | 0 | 0 |
| parse_bridge_frame | 0 | 132 | 534 406 | 0 | 0 |
| detect_anomaly | 0 | 133 | 167 461 | 0 | 0 |
| **tool_call_input** | 0 | 141 | **795 147** | 0 | 0 |
| 合计 | — | — | **1 686 673** | 0 | 0 |

三条读数口径：

1. **第九目标的单位时间执行数在九个里排第一**（795 147 runs / 141 s）。这不是「覆盖更好」：
   单条输入只是一次 JSON 解码加几次谓词调用，无 IO、无大分配。按 P7 §8 / P8 §8 同口径，
   **执行数高只说明单次便宜，不等于分支覆盖高**，不外推成「Agent 面比 GC 面安全」。
2. **入库语料没被回写**：跑后 `ls fuzz/corpus/tool_call_input | wc -l` 仍为 **24**，而会话副本
   `fuzz/sessions/20261208T071010Z-p9-fleet/tool_call_input` 长出 **4 273** 个文件——libFuzzer 的
   新发现全部落在 `sessions/`，这是 `run_fuzz_smoke()` 「先复制再喂」纪律的直接证据。
   （基线驱动件末尾的 `git status --porcelain fuzz/corpus` 报了两行：` M README.txt` 与
   `?? tool_call_input/`。两者都是**本轮新增交付物本身**（改注释后重跑 `seed-corpus.sh` 的生成物
   与新目标目录），不是 fuzz 回写；靠上一条的文件数双测与逐字节摘要区分这两种成因。）
3. `fuzz/artifacts` 跑前后**差集为空**（跑前既有 7 份历史崩溃件按 D-292「现场不删」保留，
   `tool_call_input/` 目录本轮为 0 件）。

**本轮新建的接线面三处必须同时改**（缺一处就是「只在某一边存」的漂）：`fuzz/Cargo.toml` 的
第 9 个 `[[bin]]`、`scripts/quality-gate.sh:121` 的 `FUZZ_TARGETS`（8→9）、`fuzz/seed-corpus.sh`
的 `TARGETS`。三者是否真的一一对应由 `run_fuzz_smoke()` 开头的集合相等断言与
`wp_p9_009_corpus_directories_match_the_fuzz_targets` 两用例双向把守。

### 22.2 PD-94 注入反证：零崩溃不等于预言机空转

注入位置是 `fuzz/fuzz_targets/tool_call_input.rs` 的 `fuzz_target!` 体首，运行时下标（绕过
编译期 const 折叠），前缀哨兵保证只有探针字节能触发：

```rust
if data.starts_with(b"ORACLE-PROBE") {
    let probe: Vec<u8> = Vec::new();
    let idx = data.len(); // 运行时下标，绕过编译期 const 折叠
    let _ = std::hint::black_box(probe[idx]);
}
```

探针 `ORACLE-PROBE-above-should-panic`（31 B）只写进探针专用会话副本
`fuzz/sessions/probe-p9-20261208/probe.bin`——**不写 `fuzz/corpus/`、不动基线会话目录**。
实测关键行逐字转录（全文存 `.scratch/p9-inject-probe.log`）：

```
thread '<unnamed>' (33883237) panicked at fuzz_targets/tool_call_input.rs:263:43:
index out of bounds: the len is 0 but the index is 31
==70774== ERROR: libFuzzer: deadly signal
SUMMARY: libFuzzer: deadly signal
artifact_prefix='/Users/…/fuzz/artifacts/tool_call_input/'; Test unit written to
  /Users/…/fuzz/artifacts/tool_call_input/crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac
```

退出码 **rc=1**、`grep -c 'unrecognized flag'` = **0**（证明 `-max_total_time` 与 `-max_len`
都是被真识别的 flag，探针不是靠参数写错才红）⇒ sanitizer 确实挂在第九目标的被测路径上。

**回滚证据用双哈希往返而不是 `git diff`**：`fuzz/fuzz_targets/tool_call_input.rs` 是未跟踪件，
`git diff` 对它恒为空、证明不了任何事（P8 **D-294** 的同一教训）。本轮三态：

| 态 | 行 / 字节 | sha256 |
|---|---|---|
| 注入前（含本轮崩溃闭环注释纠偏） | 512 / 26 901 | `e16d3bce6ec06a08d6dd181e06fe0b2b337da25a4a203722f7155dfc99a7b23d` |
| 注入态（真跑出崩溃的那份） | 518 / 27 231 | `ff0e43199226fb5db3c57be3b6c862a4ab65477659bedce5fbe64736fa6e7f80` |
| 回滚态 | 512 / 26 901 | `e16d3bce6e…`（与注入前逐字节相同，`cmp` 无差异） |

往返证明：删探针后回到 `e16d3bce…` → 用脚本**重放同一补丁**得到 `ff0e4319…` 与真跑出崩溃那份
**逐字相等** → 再回到 `e16d3bce…`。故 512 行那份就是注入前的原文件，而崩溃日志里的
`tool_call_input.rs:263:43` 就是注入态的行号。

两件收尾：探针崩溃件 `crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac` 就地删除，
`ls fuzz/artifacts/tool_call_input | wc -l` = **0**；回滚后从入库语料的新副本
`fuzz/sessions/rerun-clean-p9/` 以 `-seed=20261208` 锚定复跑，实测 **rc=0**、
`Done 812 854 runs in 131 second(s)`、全日志无 `deadly signal` / `ERROR` / `panicked`，
跑后 `fuzz/artifacts/tool_call_input/` 仍 **0** 件 ⇒ 崩溃只属于注入态，回滚后的目标干净
（日志存 `.scratch/p9-rerun-clean.log`，15 272 行）。

> 该崩溃件名与 P8 §5 的探针崩溃件名逐字相同（`crash-e2705dd0…`）。原因是两边喂的是同一段
> 31 B 探针字节，libFuzzer 的件名就是测试单元的 sha1 —— 这是**预期相等**，不是抄来的旧证据。

### 22.3 门禁新增步 33 / 33b / 34（40 → **43** 步）

| 步 | 判定面 | 探针（日志必须出现） | 环境不满足时 |
|---|---|---|---|
| `33-poc-16` | POC-16 原型臂全跑 12 臂（五族齐） | `POC-16-ARMSET PASS` | 不适用（不需 JDK/真机） |
| `33b-poc-16-selftest` | 反证臂**单跑** 6 臂且不含任何非 selftest 臂 | `POC-16-SELFTEST-ONLY PASS` | 同上（PD-98 口径的构造面反证） |
| `34-release-smoke` | 卷内九对象 label 精确 + `database-schema=3` + `skill list` 十包 + 离线包 26 项清单复算 + Skill 包 20 项源侧对账 | `RELEASE-SMOKE PASS` | `dist/` 或 `hdiutil` 缺席退 2 ⇒ PASS(CONDITIONAL) |

三步都走 `run_step_c`（rc=0 且探针命中才算真跑；rc=2 落 PASS(CONDITIONAL) 而不是伪造成 PASS）。
`34` 不进 `--no-poc` 分支：它跑的是已发布产物（`dist/` 不入库），与 PoC 臂无关；**33/33b 进**，
因为它们是 POC-16 的两臂。`33` 与 `31b` 同口径理解「不读盘」：不依赖归档数据集 / JDK / 真机。

**为什么探针不能只 grep 报告末行的 `POC-16-PROTOTYPE=PASS`**（本轮收口的实质结论）：
该锚在两种模式下字相同，且臂集是代码里 `push` 出来的——把某个臂的早退改成 `continue` 仍然能
得到一摞 `[PASS]` 与一个 PASS 锚。所以判定核 `check_poc16_report()` 校的是四件：锚必须是
**末行**、`[FAIL] arm=` 必须为 **0**、`[PASS] arm=` 条数必须**精确等于**期望（12 / 6）、族前缀
必须齐（33 要求 `manifest.` / `cli_contract.` / `consistency.` / `security.` / `selftest.` 各自至少
一条）。33b 额外校「六条绿臂全部落在 `selftest.` 族」，这才是「单跑」而不是「全臂里顺带跑到」。

**判定分支真跑反证（PD-94）**：驱动件 `.scratch/probe-p9-gate-steps.sh`（结论存
`.scratch/p9-branch-proof.log`）。它不复制实现，而是用 `grep`/`awk` 现场定位行区间后
`sed -n` 从 `scripts/quality-gate.sh` 抽出**真函数体** `eval`，避免探针与本体漂。11 条分支全过：

| 组 | 分支 | 期望 | 实测 |
|---|---|---|---|
| A1 | 12 臂五族齐 | rc=0 | ✓ 0 |
| A2 | 少一臂（删 `security.five_prohibitions`，锚仍报 PASS） | rc=1 | ✓ 1 |
| A3 | 混进一条 `[FAIL] arm=` | rc=1 | ✓ 1 |
| A4 | 锚不在末行（后面拖一行噪声） | rc=1 | ✓ 1 |
| A5 | 锚本身是 `POC-16-PROTOTYPE=FAIL` | rc=1 | ✓ 1 |
| B1 | 无 `dist/` | rc=2（CONDITIONAL，不是静默跳过） | ✓ 2 |
| B2 | bundle 在而 dmg 缺 | rc=1 | ✓ 1 |
| B3 | plist 取不到版本/target（不是 `make-app-bundle.sh` 产的） | rc=1 | ✓ 1 |
| C1 | 33 全臂真跑 | rc=0 且含 ARMSET 哨兵 | ✓ 0 |
| C2 | 33b 反证臂单跑真跑 | rc=0 且含 SELFTEST-ONLY 哨兵 | ✓ 0 |
| C3 | 34 发布冒烟真跑 | rc=0 | ✓ 0 |

C3 的逐项实测：`卷内自证：product=2.0.0 database-schema=3 skill 包=10`、
`离线包清单复算：26/26 项 OK`、`Skill 包 sha256 复核：20/20 与仓库源逐字节同摘要`。
第三条是「Skill 包 sha256 复核」的本体：**让清单自己算自己永远自洽**，只有跳回仓库源
逐文件对摘要才能拦「发布包里的 Skill 与仓库不同源」。

**偏差 D-347**（反证过程里抓到的本轮自引入缺陷）+ **既有防护的实测分层**：
初版 `check_poc16_report()` 把提示写成 `$want_arms（臂集漂了…）`。首轮驱动件停在 A1 之后——
不是 fuzz 争锁，而是这条 `echo` 在 **bash 3.2.57 + `C.UTF-8` + `set -u`** 下展开出一个不存在
的变量名 `want_arms\xef…`，当场 `unbound variable` 把整个 driver 吹掉（**RC=127**）。

但**必须把「谁的现场」分清**，否则本节就是在给自己贴金：`scripts/quality-gate.sh:94-96` 早
就有处置并写了注释（`export LC_ALL=C`），所以**权威轮里新增的那两处全角形根本不会发作**。
真正发作的是反证驱动件：它按 **D-304** 只 `sed -n 1019,1241p` 抽出函数体 `eval`，把源脚本的
前置（shebang / `set` / `LC_ALL`）一并丢了。四格实测（本机 /bin/bash 3.2.57）：

| 前置 | 写法 | 实测 |
|---|---|---|
| `set -u` + `LC_ALL=C` | `echo "rc=$rc，"` | RC=0、原样输出（既有防护有效） |
| `set -u` + 默认 `C.UTF-8` | `echo "rc=$rc，"` | `rc\xef: unbound variable`，**RC=127** |
| **无** `set -u` + 默认 locale | `echo "x=$rc，end"` | 不致命，但变量被吞成空值 → 输出 `x=end`（**静默错值**） |
| 任意 | `${rc}，` / `$1，` / `\$rc」` | 安全（花括号 / 定长参数 / 转义） |

第三行是本节最有价值的一条：`set -u` 缺席时这个雷**不报错**，只是把变量读成空——
`test "$acc" = 12 || echo "非 12（实测 $acc）"` 那种件即使发作也只是打印空串。所以
「只有带 `set -u` 的脚本才需要防」是错的，**花括号才是与前置无关的形**。

处置三件，均真跑过：

1. 新增段落的变量一律加花括号；驱动件补 `export LC_ALL=C` 并把「抽函数体 `eval` 会丢源脚本
   前置」写成文件头注释 ⇒ 登记 **PD-116**。补前置后重跑，**11 条分支仍全过**且两份日志
   （`.scratch/p9-branch-proof.log` / `-2.log`）**逐字节相同** ⇒ 修的是形而不是判据。
2. 常驻检查 `scripts/dev/shell-var-swallow.py`（138 行，cwd 无关，D-304）：`--selftest` 锁七条
   形变（三正四负，含 `$1，`/`$?，`/`\$x」`/`${x}，` 四个必须**不**命中的反例）——初版把其中
   **5 处当命中**（4 处定长参数 + 1 处转义形），不修好它就没有可信的「0 处」；变异证明
   `/tmp/var-swallow-mutant.sh:4: echo "a rc=$rc，b"` 被精准抓到（RC=1）。
3. 首跑读数（不是形容词）：**扫描 58 个 `*.sh`，交付面 15 处 + `.scratch/` 8 处**，逐处分类：

| 类别 | 处数 | 是否活雷 | 处置 |
|---|---|---|---|
| `tests/fixtures/scripts/{verify,collect-scenarios,collect-gc-variants,collect-hprof}.sh` | 13 | 否（都 `export LC_ALL=C`） | 仍改成 `${var}`：加固 + 让检查器能常驻进出门口而不用给它们开后门 |
| `scripts/release/make-{app-bundle,dmg}.sh` | 2 | **是**（`set -u` 且无 `LC_ALL=C`） | 已修；两条都在 C9 签名冲突的 `fail` 分支上——报警的那行自己会先死 |
| `.scratch/{probe-p9-gate-steps,run-p9-fuzz-baseline}.sh` | 3 | **是**（同上，且含「抽不到函数区间」那条 FATAL 守卫本身） | 已修 |
| `.scratch/p7s99-{block,rerun}.sh`（4）+ `.scratch/p7-final-audit.sh`（1） | 5 | 否（前者无 `set -u` ⇒ 第三格静默空值；后者有 `LC_ALL=C`） | **不修**：已交付轮的一次性驱动件；`.scratch/` 已 gitignore，不计退出码但**照报数** |

修后复算：交付面 **0 处** / `.scratch/` 5 处，`SHELL-VAR-SWALLOW PASS` RC=0；八个被改文件
`bash -n` 全过；`verify.sh` 全量复跑 **RC=0（585 条断言，FAIL 0，耗时 5 m 37 s）**——证明
加固没有改变夹具验收判定（日志 `.scratch/p9-verify-after-fix.log`）。

该雷的真实后果不是「报错」而是「**判红分支自己崩在报红的路上**（或静默打印空值）」——与
**PD-94** 的定性完全同形：不真跑失败分支就永远看不到。本仓现有两层规避：`export LC_ALL=C`
（与前置绑定，会被「抽函数体」手法卸掉）与「那条分支从没被执行过」（`make-*.sh` 靠这个）；
检查器接进 `scripts/dev/p9-exit-gate.sh` 的 P9 增量项后，两层都不再是唯一防线。

### 22.4 POC-16 正式臂复测（裁定 **O5** / 同一冻结集）

「复测同一冻结集」的可执行含义 = **不换样本、不重算期望**：20 份 manifest（10 Skill ×
YAML/JSON 双格式）逐字节仍等于 `frozen-manifests.sha256`，七字段期望仍读 `expected.json` 本身。
本轮实测六个面（每条都是真跑，不是引用旧轮）：

| 面 | 判据 | 具名证据 | 实测 | 判定 |
|---|---|---|---|---|
| 冻结集完整性 | 20 份 manifest 摘要全过 | `shasum -a 256 -c frozen-manifests.sha256` 现场复跑 | 20 行全 `OK`、**RC=0**；冻结集未回改 | 满足 |
| manifest 契约 | 双格式同源 / 字段不丢 / 字节相同 / 拒畸形 / 拒漂移 / 拒静默版本覆盖 / 导出包==加载件 | `crates/agent-skill/tests/frozen_reconciliation.rs`（**12** 例） | 12 passed; 0 failed | 满足 |
| 发货树与磁盘同源 | 内嵌清单逐字节等于磁盘件、十件集合相等、目录名==去前缀 skill_id | `shipped_matches_the_on_disk_tree.rs`（**7** 例） | 7 passed | 满足 |
| CLI 臂 / Skill 臂 | 真二进制 `jpa gc metrics` 与六步链 `jpa skill run jpa.gc-analysis` 逐字段 == 冻结值 | `crates/app-cli/tests/poc16_formal_arm.rs`（**5** 例） | 5 passed; 0 failed | 满足 |
| Desktop 臂 | 模型 == 冻结值、渲染文本 == 模型、Desktop Skill == Desktop 模型 | `crates/app-desktop/tests/poc16_formal_arm.rs`（**4** 例） | 4 passed; 0 failed | 满足 |
| 反证（防空跑） | 篡改一个字段、缺一个字段都必须翻红 | `a_tampered_field_breaks_the_parity`、`a_missing_field_breaks_the_desktop_arm` | 两条均真跑且判红有效 | 满足 |
| 不读盘自证 | 33b 六臂单跑且全部落在 `selftest.` 族 | 门禁 `33b-poc-16-selftest` + `.scratch/p9-branch-proof-3.log` | `POC-16-SELFTEST-ONLY PASS` | 满足 |

**POC-16 正式臂判定：PASS_WITH_LIMITATIONS**。三条限制必须写清（不是谦辞，是覆盖面事实）：

1. **三入口逐字段对账只覆盖冻结集里的 `case-gc` 一例**。另两例 `case-anomaly` /
   `case-diagnosis` 在正式臂里**无人引用**（实测
   `grep -rn "case-anomaly\|case-diagnosis" --include='*.rs' crates/` → **0 命中**），它们只在
   原型臂里对账过。按 **O5** 不回改冻结集，也不为了凑三角形新造期望值 ⇒ 登记 **PD-117**。
2. **Desktop 臂是库内 offscreen**（`app.load_gc()` 区块文本 + `app.run_agent_skill()` 产物），
   不是真人点击链路；真人链路由 Stage 7b 的 12 页离屏用例覆盖（`navigation_lists_twelve_items_in_spec_order`
   钉页集），两者**不互相背书**。
3. 正式臂吃的 `tests/fixtures/gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log` 是冻结
   `case-gc/input.json` 的**事件等价书写**而不是字节等价（§19.5 口径），夹具侧的说明行由
   `verify.sh` 以 `[NOTE]` 输出（本轮复跑日志 `.scratch/p9-verify-after-fix.log`）。

本轮顺手修一处**文档与代码的漂**：`crates/app-cli/tests/poc16_formal_arm.rs` 的用例表里写的
`the_desktop_side_projection_rules_are_reproducible_here` **在仓内不存在**（实名为
`the_projection_rules_are_internally_consistent`）。它是模块注释里的旧名，不会被编译接住，
但会被 P8-G 式用例名对账接住（形同 D-280 那一类「文档里的用例名查无此人」）。

### 22.5 发布验收判定表

#### (1) JPA-06-003 §18.5 十二项

| # | 验收项 | 标准 | 具名证据（本轮实测存活的用例） | 判定 |
|---|---|---|---|---|
| 1 | Skill 发现 | 能发现并加载有效 Skill | `the_runtime_registers_the_ten_shipped_skills_and_the_nineteen_plus_one_capabilities`、`loader_accepts_frozen_dirs_and_rejects_drift` | 满足 |
| 2 | Skill 校验 | 能拒无效定义 | `malformed_manifests_are_rejected_with_named_causes`、`syntax_errors_are_rejected_before_semantics` | 满足 |
| 3 | Capability 路由 | 能正确路由已注册能力 | `router_calls_the_application_service_for_real`、`unknown_capability_and_missing_dependency_are_distinct_refusals` | 满足 |
| 4 | 权限控制 | 能拒未授权操作 | `over_privileged_call_is_denied_before_execution`、`the_default_profile_denies_the_online_arm`、`executor_refuses_without_a_grant` | 满足 |
| 5 | 审批机制 | 高风险操作可要求审批 | `approval_denial_carries_the_eight_item_request_and_never_executes`、`human_granted_approval_unblocks_a_high_risk_ask`、`unapproved_instrumentation_is_denied`（**O9** 永不自执行） | 满足 |
| 6 | 任务管理 | 支持异步、取消和查询 | 异步/取消/查询住 `jpa-task`（`worker.rs` 的 `JoinHandle`）与 `TaskCommand::{Submit,List,Status,Cancel,Recover}`（`app-cli/src/main.rs:385`）；Agent 侧取消由 `cancelled_context_never_reaches_a_capability` 钉 | **满足（限定）** |
| 7 | 结果规范化 | 统一输出契约 | `normalization_keeps_status_and_payload_consistent` + 十五错误码映射 + 第 9 fuzz 目标的往返预言 | 满足 |
| 8 | 证据引用 | 结果能追溯 Evidence | `evidence_must_be_attested_by_the_platform`、`verify_issued_by` 三态（§22.1 预言面） | 满足 |
| 9 | 审计 | 完整记录关键调用 | `every_invocation_leaves_an_audit_record_including_the_refused_ones`、`audit_failure_fails_closed` | 满足 |
| 10 | 安全 | 不允许绕过核心安全控制 | `the_gate_refuses_a_direct_call_that_never_went_through_run`、`forged_agent_identity_cannot_issue_its_own_approval`、`autonomy_cannot_be_self_raised`、`prompt_injection_cannot_widen_authority` | 满足（**PD-115** 披露一处 fail-open 形） |
| 11 | 兼容性 | Skill 与 Capability 版本管理 | `registry_never_silently_overwrites_a_version`、`explicit_version_unavailable_is_reported_as_version_unsupported`、`enablement_follows_product_version_permissions_and_health`、`parse_version_orders_numerically_not_lexically` | 满足（**D-348** 别名面） |
| 12 | 多协议 | 不同接入协议语义一致 | §22.4 三入口逐字段全等 + `every_skill_reaches_a_real_outlet_end_to_end` | 满足（限 `case-gc`） |

第 6 项的限定不是谦辞：实测
`grep -rn "task_service\|TaskService\|submit" --include='*.rs' crates/agent-core/src` → **0 命中**
⇒ **Agent/Skill 调用链当前是同步执行**，不进 `jpa-task` 调度器。它拿到了「取消能真生效」
（`ExecutionContext` 取消态入闸），但没有拿到异步队列那一套并发上限与预算配额。列入 P10 候选。

#### (2) JPA-00-005 §8.6 P4 八项

| # | 验收标准 | 实测 | 判定 |
|---|---|---|---|
| 1 | 能够从自然语言创建结构化诊断任务 | 按计划裁定 **O3** 本轮**不做 NL 入口**；守护用例 `no_natural_language_entry_point_exists`（`crates/agent-core/tests/entry_surface.rs`）反向钉住「入口面只有 CLI/Desktop/Skill 三径」 | **不满足**（预期不满足，不是回归） |
| 2 | 能够生成可解释的分析计划 | `planner_is_a_pure_function_of_its_input`、`pfm_table_has_twelve_rows_and_routes_the_six_tasks`、`seven_termination_conditions_short_circuit_in_spec_order`、`budget_lines_are_a_replayable_ledger` | 满足 |
| 3 | 能够调用 CLI 完成分析 | §22.4 的 CLI 臂与 Skill 臂都是从**真二进制** `assert_cmd` 取数（零 mock）；`jpa batch run --plan` 走 NDJSON 与退出码对账 | 满足 |
| 4 | 能够识别权限和风险限制 | `permission_names_come_from_the_nine_two_table`、`permission_gap_is_reported_per_permission`、`risk_and_environment_feed_the_existing_two_person_rule`、`malicious_skill_metadata_risk_label_is_rejected` | 满足 |
| 5 | 能够引用真实分析证据 | `every_skill_reaches_a_real_outlet_end_to_end` + `assert_walked_the_whole_chain` + `dataset_id` 反查（本次临时工作区的 UUID 必须出现在产物文本里） | 满足 |
| 6 | 能够输出结构化诊断结果 | `manifest_inputs_cover_the_parameters_of_every_referenced_capability` + `diagnostic_skills_pass_their_limit_disclosures_through`（**O6** 六态词表原样透传不升格） | 满足 |
| 7 | 能够支持用户批准后继续执行 | `human_granted_approval_unblocks_a_high_risk_ask`、`spent_approval_is_reported_as_spent_not_missing`、`a_replayed_invocation_is_refused_at_the_gate` | 满足 |
| 8 | 能够复用历史分析结果 | 复用单位是「已导入数据集 + 已落库执行记录」：Skill 臂吃已有 `dataset_id`（§22.4 六步链），`skill_execution` 表有按会话的索引（`migration.rs:889` `idx_skill_execution_session`）与六表映射用例；但**无结果级缓存**（同 dataset + 同 Skill 再跑仍重算，实测无 dedup 路径） | **部分满足** |

八项：**6 满足 / 1 不满足（O3 预期）/ 1 部分满足**；十二项：**12 满足，其中 2 项带限定**
（第 6 项同步执行、第 11 项版本别名）。两表的「满足」全部能回到具名用例，没一格是
形容词——这是 §18.5 / §8.6 两张表的验收口径本身。

### 22.6 两个权威轮先后作废、三处**读数本身**的纠偏，以及判据件与忽略清单自己的缺口（偏差 **D-349**~**D-358** / 纪律 **PD-118**~**PD-124**）

第一次起的 43 步权威轮（归档 `docs/reports/evidence/ABORTED-20261208T075115Z/`，按仓内既有
`ABORTED-*` 命名惯例保留现场）在 **01-fmt 与 04-test 两步就红**，跑到 12-poc-07 时被人为终止
（判据已定，继续跑只是烧 CPU）。两条根因都不是「代码写错了」，而是**接线只接了一半**与
**检查器自己带假阳性**——这两类比逻辑缺陷更难拦，所以逐条落盘。

#### (1) **D-349**：P8 钉死的 fuzz 计数断言没随第 9 目标前进

`crates/analysis-anomaly/tests/fuzz_seeds.rs:449` 里 `assert_eq!(targets.len(), 8, …)` 是 P8 出口
的号，C7 加了第 9 目标后它必然翻红，实测：

```
assertion `left == right` failed: P8 出口要求 fuzz 目标 7 → 8，
实测 {"detect_anomaly", "parse_bridge_frame", … , "tool_call_input"}
  left: 9   right: 8
```

**我漏了它的确切原因**：Stage 9 落地第 9 目标时改的是三处接线（`fuzz/Cargo.toml` 的 `[[bin]]`、
`scripts/quality-gate.sh:121` 的 `FUZZ_TARGETS`、`fuzz/seed-corpus.sh` 的 `TARGETS`），§22.1 末段
还专门写了「三处必须同时改」——**但计数断言总表里还有第四处住在 P8 的测试里**，它不在任何一条
「接线」清单上，只在计划 §4 的总表里作为**期望值**存在。我把 §4 总表当成了「要改哪些号」的
改动清单，而它的实际用途是**改完后逐条回查的检查清单**；同一段还挂着 `crates/agent-skill/tests/
fuzz_seeds.rs:541` 断言 9（新写的，对），于是「一边 8 一边 9」在同一个 commit 里并存。

同时 01-fmt 红 11 处，全部在 `crates/agent-skill/tests/fuzz_seeds.rs`（我写该文件时没跑
`cargo fmt --all`，而 Stage 6/7 的「fmt 绿」结论是在此之前测的）。

**处置与反证**（都实测过，不是「应该好了」）：

| 件 | 动作 | 实测 |
|---|---|---|
| `analysis-anomaly/tests/fuzz_seeds.rs` | 号 8 → **9** + 改写提示语把「P8 7→8、P9 8→9」两跳都写进文案 + 追加 `targets.contains("tool_call_input")` | 光改数字仍会被「改名不改数」绕过，加集合成员断言才是完整判据 |
| 同上 | 不删断言、不放宽成 `>= 8` | 留字面量是刻意的：**每加一个目标都必须显式前进它**，这正是这条断言的全部价值 |
| `cargo fmt --all` | 全仓格式化 | 复跑 `--check` → `^Diff in` 计数 **0** |
| 定向回归 | `cargo test -p jpa-analysis-anomaly --test fuzz_seeds` / `-p jpa-agent-skill --test fuzz_seeds` | **5 passed** / **7 passed**（前者修前是 4 passed + 1 failed） |
| clippy 预跑 | 两个受影响包 `--all-targets --all-features -- -D warnings` | RC=0、`^error` 计数 0 |
| 重起权威轮 | 同参数 `--offline --fuzz --baseline` | **3** 轮才绿：作废轮 `ABORTED-20261208T075115Z`（**D-349** 计数漂移）、作废轮 `ABORTED-20261208T081125Z`（**D-352** 收尾陷阱）、权威轮 `20261208T083843Z`（四判据全中，见 **§22.7**） |

**纪律 PD-118**（本条的可复用形状）：**权威门禁轮不得当第一道 fmt/test 检查器用**。它单轮
60+ 分钟，而 `cargo fmt --all -- --check` 与受影响包的定向回归各是秒级~分钟级；起轮前的最小
前置 = 本轮改动面的定向回归 + 全仓 `fmt --check` + 受影响包 clippy。判据：凡出现「结论=FAIL 的
归档 + 红在 01/04 这种最早期步骤」就是本纪律被违反的现场，无需等到步末。

#### (2) **D-350**：两处**判据自己错**——文档假引证与 CSV 列数假红

这类比 D-349 更危险：判据错时，**绿灯不代表通过，红灯也不代表失败**。

1. **交付文档里的用例名查无此人**（P8 **D-280** 同形）。§22.5 第 4 项写的是
   `malformed_skill_metadata_risk_label_is_rejected`，仓内**实名**是
   `malicious_skill_metadata_risk_label_is_rejected`（`crates/agent-core/src/guard.rs:1725`）——
   按语义顺手编出来的近名，编译与测试都不会红。它靠把 §22 全部反引号标识符逐个回树 grep
   `fn <name>` 才抓出来（`.scratch` 首版 → 常驻件 `scripts/dev/p9-case-name-audit.py`）：
   候选 **59** 个 / 树内 `*.rs` **671** 个 / 命中 `fn` **46** 个 / 嫌疑 **14** → 逐条分类后
   **13** 条合法（crate 名、表名、索引名、命令名、sha256 字面量、被纠正的旧名本身）写进
   `EXPLAINED`，**1** 条是真缺陷已改。反证：往文档副本插一个不存在的用例名 →
   `MUTANT-rc=1`（否则「0 嫌疑」只是查不出）。注意本件**不按目录判定**：agent-core 的单测住在
   模块内 `#[cfg(test)] mod tests`（context 10 + planner 15 + tools 18 + guard 22 + evidence 11 +
   lib 2 = **78** 例，与权威轮 `jpa_agent_core` 段的 passed 逐字相等），「在 `src/` 下找到」不等于不是用例。
2. **从 `p8-exit-gate.sh` 沿用的台账列数判据是假红**。旧写法 `line.split(',')` 报「非 14 列 2 行」
   （第 15 / 71 行），而按真 CSV 语义（`csv.reader`）**97 行全部 14 列**——那两行的正文里有被
   引号包住的逗号。也就是说 P8 出口门里这一段的读数一直是错的（它只打印不断言，所以没造成
   假绿）。`p9-exit-gate.sh` 段二已改 `csv.reader`，并把「左右集合规模都打印」写成注释。

两条合起来是一条更一般的结论：**新增判定分支时，凡是抄来的判据都要在新树上重证一次它测的
东西存在**（PD-99 的「打印两侧集合规模」与 PD-94 的「变异证明」在这里同时适用）。

3. **本轮自己写进追溯矩阵 §3.10 的模块级例数是高的**（偏差 **D-351**，纪律面 **PD-119**；
   P8 **D-300**「每格用例数」同族，但成因不同）。成因有三，都是 `grep -c '#\[test\]'` 这一
   个动作担不了的：

   | 成因 | 错值 | 真值 | 机制 |
   |---|---|---|---|
   | 文档注释里含字面 `#[test]` | guard.rs 23 | **22** | `crates/agent-core/src/guard.rs:2277` 写的是「每一项都必须指向一个真实存在的 `#[test]` 函数」 |
   | 字符串里含字面 `#[test]` | architecture_guard 20 | **19** | `crates/application/tests/architecture_guard.rs:1306` 是 `integration.matches("#[test]").count()` |
   | glob 只取顶层目录 | report src 9 | **23** | `crates/report/src/*.rs` 不含 `src/export/{html,pdf}.rs` 的 14 例 |

   三处已按权威轮 `04-test.log` 逐包聚合纠正（`jpa_agent_core` **78** / `jpa_report` **23** /
   `architecture_guard` **19**），且两个细分各自求和恰好回到包级真值（10+15+18+22+11+2 = 78、
   6+3+5+9 = 23）——只改单格而不回求和互校，就是把错值改另一个错值。**为什么编译与测试都不
   能拦住它**：这类数字只住在文档正文里，仓内无任何断言引用它。常驻反证件是
   `scripts/dev/p9-claim-count-audit.py`（P8 `p8-claim-count-audit.py` 的 P9 对应件，把 §3.10
   与 §22 声称的每格 passed 对权威轮日志逐格复算），已接入 `scripts/dev/p9-exit-gate.sh`。

4. **第二个权威轮不是判红，而是死于本轮新增步自己的收尾陷阱**（偏差 **D-352**）。归档
   `docs/reports/evidence/ABORTED-20261208T081125Z/`：`01`~`34` 全绿（含新增的 `33-poc-16` /
   `33b-poc-16-selftest` / `34-release-smoke`），但 `34` 打印 PASS 之后整轮宕掉：

   ```text
   scripts/quality-gate.sh: line 1136: mount: unbound variable
   ```

   读数与根因：`summary.txt` 只有 **41** 行步数而应有 **43**，且**无**「结论 / 证据时效 /
   `src_digest`」收尾行、**无** `index.md`——缺的两行正是排在最后的 `15-redact-scan` 与
   `20-fuzz-smoke`。成因是 `run_release_smoke_step` 里的 `trap release_detach RETURN`：bash 3.2.57
   （实测 `BASH_VERSION`，无 `trap … RETURN <funcname>` 限定形）会把函数内设的 RETURN 陷阱
   **留在陷阱表里对后续每一次函数返回再生效**，于是 `run_step` 返回时 `release_detach` 第二次
   触发，而那时 `mount` 这个 `local` 已出作用域 → `set -u` 下直接炸轮。这与 P8 被弃轮
   `20261207T025758Z` 同型（也是靠「缺哪两行」认定轮被中断），但成因完全不同：那次是外部中断，
   这次是**本轮新写的判定分支自己**把轮带倒。

   处置与反证（PD-94/98/116）：`release_detach` 改两道自带——`${mount:-}` 为空即 no-op、
   动完手立刻 `trap - RETURN` 使陷阱只生效一次。驱动件 `.scratch/probe-gate-34.sh` **不抄函数体**
   而是 `sed -n "1,1254p" scripts/quality-gate.sh` 把真件的前置（`set -euo pipefail`、`ROOT`、
   `run_step`、全部步骤函数）原样抽出来再追加一个 `outer()` 包一层，复刻真实的「外层函数调用
   步骤函数」形态：

   | 臂 | 结果 |
   |---|---|
   | 修后 | `STEP-rc=0` + `STILL-ALIVE=1` + `残留挂载=0`（卷真的被卸了，不是没挂） |
   | 旧版复原 | `line 1142: mount: unbound variable` 且无 `STILL-ALIVE` ⇒ 缺陷重现 |

   反证本身还附了一条纪律：**harness 必须落在仓库内第 2 层**。首轮把它丢到 `/tmp` 时，
   `ROOT="$(dirname "${BASH_SOURCE[0]}")/.."` 解成 `/`，于是 `code_files` 的 `find crates poc` 采空、
   `src_digest` 得 `e3b0c44298fc1c14`（**空输入**的 sha256）——看着跑完了，实则测的是空气。

5. **出口门自己的选档判据会在权威轮在跑时挑到上一轮的归档**（偏差 **D-353**，纪律面 **PD-120**）。
   `scripts/dev/p9-claim-count-audit.py` 无入参时取 `docs/reports/evidence/` 下名字形如
   `\d{8}T\d{6}Z` 且含 `04-test.log` 的**最新**目录。第三轮权威轮（`20261208T083843Z`）跑到一半时
   它的 `04-test.log` 尚未落盘，于是候选回退到 **Stage 0 的 40 步轮 `20261207T085349Z`**（那轮是
   P9 代码进来之前跑的），复算输出逐字为：

   ```
   复算归档 20261207T085349Z：解出 149 段（日志内 Running 114 + Doc-tests 35）
   [不符] 逐包求和 3799 != 四式 passed 总数 4140
   [歧义] LOG 段缺失：jpa-agent-core lib（name=jpa_agent_core）  …（共 22 处）
   ```

   那 22 处**不是文档写错**，而是判据拿错了基准：`jpa_agent_core` / `jpa_agent_skill` / `jpa_report`
   三个包在 Stage 0 轮里根本不存在（C10 拆分与两个新 crate 都是它之后的事）。修两道：
   ① `complete()`——只取 `summary.txt` 里有 `^结论=` 收尾行的归档（**D-352** 那种宕掉的轮其日志
   只覆盖一半，不能当权威）；② 新增第三道互校——归档 `04-test.log` 的 mtime 必须不早于仓内
   最新 `.rs`，否则直接报 `[陈旧]` 并计入不符。修后重跑同一现场：

   ```
   [陈旧] 归档 20261207T085349Z 的 04-test.log 比仓内最新 .rs 早 84164 s：代码在轮后又动过，
   本件必须对新归档重跑
   ```

   即失败的第一行就是**成因**，而不是把「没跑到」伪装成 22 条文档缺陷。权威轮跑完后本件须对新
   归档重跑并回到 PASS（`TOTAL_PASSED=4140` 那条断言本身就是这道闸的哨兵）。

6. **判据件自己也用了刚被禁掉的动作**（偏差 **D-354**，纪律面 **PD-121** / **PD-122**）。三处命中
   全部在**检查器与本轮新写的文档**里，不在被测代码里：

   | 命中 | 形态 | 处置 |
   |---|---|---|
   | `scripts/dev/p9-exit-gate.sh` 段七 | `grep -c '#\[test\]'` 数四个测试文件的例数——正是 **D-351** 的成因 | 改为「`#[test]` 紧邻 `fn` 配对」式，实测 `poc16_formal_arm.rs` 5 / 4、`frozen_reconciliation.rs` 12、`shipped_matches_the_on_disk_tree.rs` 7 例（与 §3.10 逐格相符） |
   | `docs/reports/JPA-P9-首轮交付物清单.md` §6 | 表格单元里写了未转义的字面竖线 ⇒ `md-table-check` 报「期望 3 或 2，实得 5」 | 改写为「竖线行」描述；本清单入列后复跑为 `检查 12 份文档 / 116 张表，缺陷行 0`（旧读数 11 份 / 106 张的差额即本清单与 §22.6 新增的表） |
   | 复核命令取 rc | 交互 shell 是 **zsh**，`${PIPESTATUS[0]}` 恒空（zsh 对应的是 1 基小写数组），于是 `real-rc=` 空值被当成「没报错」 | 所有取 rc 的复核一律包进 bash 再取；本轮 `p9-case-name-audit.py` 的真/变异两臂即以此法得 `real-rc=0` / `mut-rc=1` |

   七b 的反证同时重做过：把 §22 区间内一个**真存在**的用例名尾部加 `z` 生成副本
   （`.scratch/probe-casename/mutated.md`），审计报「未解释嫌疑 1 个 / rc=1」——第一次尝试把
   变异打在 §22 区间**之前**的 occurrence 上，两臂都 PASS，那种反证不成立（PD-116 同形）。
   另为 `p9-case-name-audit.py` 的 `EXPLAINED` 补 10 条合法引用（`release_detach`、
   `run_release_smoke_step`、`run_step`、`code_files`、`src_digest` 是 `quality-gate.sh` 的函数名/
   summary 键；`jpa_agent_core`、`jpa_report`、`architecture_guard` 是包段名/测试目标文件名；
   `e3b0c44298fc1c14` 是空输入摘要字面量；`malformed_…` 是 **D-350** 登记的假名本体），
   补完为「70 个具名引用全部回得到树内 `fn` 或已逐条解释 / 未解释嫌疑 0」（候选数从 69 变 70 是
   本条登记自身往 §22 区间里新开的标识符——审计面也跟着长，这类数不得沿用上一秒的读数）。

7. **发布产物始终不在忽略清单里**（偏差 **D-355**，P4 **PD-14** / P8 **D-294** 同族）。`34-release-smoke`
   的注释与本轮入口文档都写着「发布产物不入库」，但 `.gitignore` 里**从来没有 `dist/` 这一条**：
   实测 `git ls-files dist | wc -l` = **0**（历轮从未提交）而 `git ls-files --others --exclude-standard -- dist`
   = **67** 个文件、`du -sh dist` = **175 MB**，里面既有本轮的 `jpa-2.0.0-aarch64-apple-darwin.dmg`
   （**19 074 159 B**）也有 **bump 之前** Stage 0 留下的 `jpa-0.5.0-aarch64-apple-darwin.dmg`
   （**19 070 067 B**）——`make-dmg.sh` 只算当前版本名、不清旧版，两个 dmg 共存。于是「`git add -A`
   收口」会把 175 MB 二进制和一份**版本号已被取代的旧包**一起带进仓库。

   | 测 | 命令 | 修前 | 修后 |
   |---|---|---|---|
   | 规则命中 | `git check-ignore -v dist/offline` | 无输出（rc=1） | `.gitignore:85:dist/` |
   | 工作件计数 | `git ls-files --others --exclude-standard \| wc -l` | **544** | **477**（差 67） |
   | dist 残留 | `git ls-files --others --exclude-standard -- dist \| wc -l` | 67 | **0** |
   | 负控 | `git ls-files --others --exclude-standard -- docs/reports/evidence \| wc -l` | 222 | **222**（未过度匹配，归档仍随收口 commit 入库） |

   处置：只在 `.gitignore` 加 `dist/` 一条 + 注释引本偏差；**不删盘上的旧版 dmg**（属取证现场，
   删二进制也不是收口动作）。另两件事只是隐式成立但不等价，因此不当作已修：① 发布三脚本无
   「清旧版制品」步骤（旧 dmg 可长期驻留），② `34-release-smoke` 只验当前版本的 bundle/dmg 存在，
   不会发现目录里多了一个旧号包。另有两点必须说清，否则本条会被读成「已闭环」：它是
   **防护缺失**而不是功能缺陷（门禁与发布脚本都不依赖 git 状态），且旧版 dmg 仍在盘上。

8. **新鲜度闸抄了 mtime，被权威轮自己的 baseline 步打红**（偏差 **D-356**，纪律面 **PD-123**）。
   第三轮跑到 13-baseline 之后，`p9-claim-count-audit.py` 按 **D-353** 新加的那道闸报：

   ```
   [陈旧] 归档 20261208T083843Z 的 04-test.log 比仓内最新 .rs 早 466 s：代码在轮后又动过，本件必须对新归档重跑
   ```

   但它点名的文件是 `crates/kernel/src/lib.rs`，而 `git diff --quiet HEAD -- crates/kernel/src/lib.rs`
   干净、`src_digest` 现算与轮内口径一致——**内容一字未变**。成因就在门禁自己的基线臂里：
   `scripts/baseline.sh:176` 为测「改底层 crate 后的增量构建」而 `touch crates/kernel/src/lib.rs`（行旁
   注释即写明「触碰 kernel 会连带重建全部下游 crate」）。`scripts/quality-gate.sh:189-194` 早就知道这件事
   （注释：「单看 mtime 不够（改注释、touch 都会动它）」，故 `src_digest` 优先、mtime 只标
   `EVIDENCE_STALE` 而不判 FAIL），而我在 D-353 里补的闸恰恰抄的是 mtime，于是**权威轮的 13-baseline
   步必然把复算件打红**。

   危害不是「多一条告警」而是**自触发循环**：本件的处置文案写着「必须对新归档重跑」，照做就会起
   第四轮，第四轮的 baseline 步再 touch 一次 ⇒ 再红。判据在**正确的事实**上给出**错误的定性**，
   这类形状比数值错更难拦。

   | 测 | 修前 | 修后 |
   |---|---|---|
   | 定性依据 | `latest_src_mtime() > 04-test.log mtime` 直接计不符 | mtime 只做粗筛；定性一律回内容两条证明——① `*/src/*.rs` 比 `src_digest`（与 `quality-gate.sh:195-203` 逐字同口径，脚本内复制并用 shell recipe 互校，两侧同得 `edf20faad9142fb1`）；② 其余 `.rs` 比 `git diff --quiet <轮内 Git 提交>` 且 HEAD 未动 |
   | 良性命中 | 无此分支 | 打 `[良性] 内容未变（touch 型）` 且**不计不符**；本轮实测命中 `crates/kernel/src/lib.rs` 一条 |
   | 归属断言 | LOG 段名不含包名，「谁家的 enum_cardinality」全靠 label 自觉 | `TREE_CLAIMS` 补两条：`crates/domain/tests/enum_cardinality.rs` = **47**、`crates/data-access/tests/entity_store.rs` = **46**（原 label 把 enum_cardinality 记在 data-access 名下，值对而归属错，只有这两条能拦） |

   反证（PD-94）：给 `crates/kernel/tests/bench_types.rs` 追加一行注释后复跑 → 报「2 个 .rs 的 mtime
   晚于归档日志」并出 `[陈旧] … bench_types.rs` / **rc=1**；把内容还原（mtime 仍是新的）再跑 → 回到
   `[良性]` 两文件 / **rc=0**——既不误放也不误杀。计划 §4 的 `enum_cardinality 登记基数 45 → 实测`
   一并取回终值 **47**（+2 条：`wp_p9_agent_five_enums_are_locked`、
   `wp_p9_plan_status_edge_set_is_the_s22_2_diagram`，与 HEAD 版的配对集逐名 diff 得）。

   **PD-123**（本条的纪律面）：以工作树状态为判据的复算件，落盘前必须先回答一句——**权威轮自己
   会不会触发它**。本轮的 `touch` 就住在同一个 `scripts/` 目录里，而 mtime 类判据一律要退到内容侧
   （哈希或 `git diff`），否则它报的不是「代码旧了」而是「跑过基线了」。

9. **判据件自己审自己的三处失守：钉错树、不聚合退码、哨兵 label 与 rc 口径错**（偏差 **D-357**、
   **D-358**，纪律面 **PD-124**）。触发点是本轮第一次把 `scripts/dev/p9-exit-gate.sh` 整体跑到底
   （前几轮都只看单件），日志于是同时给出 `EXIT-GATE-rc=0`、`LREF-rc=1`、`DECOMP-rc=1`——
   一个报「全绿」的出口门里挂着两条红。三件事分别是：

   **(1) D-357 · `p8-decomposition-audit.py` 把「现值」读成当前工作树。** 该件审的是 P8 追溯矩阵 §3.9
   的分解声称（`jpa_domain` 282 → **317**、`jpa_application` 103 → **133**），但它数的是**此刻的树**：
   P9 未提交的工作树里 `crates/domain/src` 已到 **332**（+15 条 P9 用例），而 C10 的 report 拆分又把
   `crates/application/src/report/{anomaly,diagnosis}.rs` 迁成 `crates/report/tests/*.rs`。于是同一份
   **一字未改**的 P8 文档被后继轮读出两个互不相干的结论：先以 `FileNotFoundError` 崩在 DECOMP 第二段
   （后面的 DELTA 段根本没执行，`| tail -1` 又把 traceback 吞成一行），崩件修掉后又报「声称 317 / 实测 332」。
   两个读数都不是 P8 写错——**审一轮的历史声称必须钉住那一轮的那棵树**：

   | 测 | 修前 | 修后 |
   |---|---|---|
   | 现值锚点 | `count_now()` 读工作树 ⇒ 只在 P8 收口那一刻为真 | 现值读 **P8 落盘 commit** `945a9a3`（实测该树下 domain/src=**317**、visualization/src=**89**、`report/{anomaly,diagnosis}.rs`=**4/6**，与 §3.9 逐字一致；P8 权威轮 summary 记的 `Git 提交` 是基线号 `42c18b8`，说明那轮跑在未提交的工作树上，故只有收口 commit 能复现它的数）；第二参数传 `WORKTREE` 可强制切回当前树 |
   | 路径迁移 | 直接把清单改成 P9 的新路径 ⇒ 覆写了 P8 的取证现场（违 **PD-100** 双列披露） | 清单保留 P8 原路径，另加判据 (c) **迁移对账** `RELOC`：旧路径在当前树必须已不存在、新路径必须存在且 `#[test]` 数仍等于声称增量、新路径在基线 commit 必须不存在（否则是新增而非搬迁，两份例数会重复计） |
   | 缺件处理 | `count_now()` 抛 `FileNotFoundError` → traceback 崩掉整件 | 降级为「该项不符」并继续跑完，复算项数 9 → **11** |
   | 后继轮可见性 | 无 | 钉树后追加一行 **INFO**（只披露不断言）：当前工作树 `crates/domain/src` = 332，差 +15 属后续轮增量，由 `p9-claim-count-audit.py` 复算——两件各钉各的树，不合并 |

   反证（PD-94）：`python3 scripts/dev/p8-decomposition-audit.py 42c18b8 WORKTREE` → 崩件消失而改为
   两条 `FAIL`（路径不存在 + 声称 317 / 实测 332）/ **rc=1**；默认锚点下 **rc=0**（11 项全 OK）。

   **(2) D-358 · `p9-exit-gate.sh` 只打印各子件 rc，从不聚合。** 脚本结尾是一句 `echo "P9-EXIT-GATE DONE"`，
   所以整体**永远退 0**——上面那个「`EXIT-GATE-rc=0` 与两条 rc=1 并存」就是它的现场。这是 **PD-99**
   （只打印不断言的审计等于没有审计）在**我自己写的判据件**上的复发，而且比子件更危险：出口门是
   最后一道，它退 0 会让前面所有 rc 变成装饰。修法是全件加 `BAD` 计数与 `tally()` 站点，收尾
   `[ "$BAD" -eq 0 ] || exit 1`，并把此前只读数的段抬成断言：段二台账数据行 **109** / WP-P9 全
   ACCEPTED **13** / 非 14 列 **0**，段三 §3.x 小节 **10** / 风险主表 **87** 行 / R-83~R-88 六行在册，
   段四 fuzz 目标 **9**，段八四判据（步数 43、红跳 0、PASS+CONDITIONAL==步数、`结论=PASS` 与
   `证据时效=FRESH` 各 1、`index.md` 存在）与 `src_digest` 现算==轮内。

   反证：复制一份把「权威轮步数」期望从 43 改成 44 跑全件 → 打印
   `!! 判据不符：权威轮步数… 实测 43（期望 44）`、`不符判据 1`、**rc=1**；还原后 **rc=0 / 不符判据 0**。

   **(3) 同轮查出的两处口径错（不是崩溃，是判据写得不对）。** 一是段四把三枚哨兵写成「期望各 1」
   而实测一直是 **2**——门禁里每枚哨兵本来就写两遍（函数内 `echo` 一次、`run_step_c` 的期望串一次），
   那是结构不是缺陷，且「唯一」这个说法本身没在断言任何事；改判为「哨兵各 2 处 + 步骤注册各 1 次」
   并纳入聚合。二是段六冻结集完整性写成 `( shasum -c | grep -c ': OK$' )`，取的是 **grep** 的 rc——
   只要还剩一条 OK 就退 0。实测反证：把副本里 `skills/cpu-analysis/manifest.json` 追加一行篡改，
   旧判据给出「OK=19 / rc=**0**」（假绿），新判据给出「shasum rc=**1** / OK=19 / 失配=1 / 条目=20」
   三条全退红；正本未动（O5 / **D-320** 不回改）。

   **PD-124**（本条的纪律面）：跨轮的历史声称要钉住**那一轮的树**来复算，不得拿当前树回头判上一轮
   对错；而**判据件自身也是被审面**——它的 label、期望常量和退码路径都要过一遍「这条断言现在为假时，
   它会退红吗」，否则最后一道门只是把漏报印得整齐一点。

### 22.7 M9 结论：**PASS_WITH_LIMITATIONS**（唯一权威轮 `20261208T083843Z`）

数值型读数按 §4 第 6 条的防漂移约束**只在 `JPA-P9-首轮交付物清单 §1` 落盘一次**，本节只给判定与
引源；两处若不一致以清单 §1 为准，而「不一致」本身由 `scripts/dev/p9-claim-count-audit.py` 拦。

| # | M9 出口判据（计划 §Stage 9） | 期望 | 实测与引源 | 判定 |
|---|---|---|---|---|
| 1 | 权威门禁轮步数（40 → 43） | 43 且 0 FAIL / 0 SKIPPED | 清单 §1 首行：34 PASS + 9 PASS(CONDITIONAL)，九条均为历轮继承臂 | 达 |
| 2 | 三步新探针先真跑失败分支（PD-94 / PD-98） | 反证留档 | §22.3 的 BRANCH-PROOF 与 `33b` 六臂单跑 | 达 |
| 3 | 证据时效与轮内自证 | FRESH | 清单 §1（`latest_code_mtime` < `archive_started`、`src_digest` 现算等值） | 达 |
| 4 | 测试总量 | 全 passed 且 0 failed | 清单 §1：主仓 **4 140 / 177 / 9 ignored**、poc **608 / 55 / 5** | 达 |
| 5 | 计划 §4 十条计数断言 | 十条全中 | §5.1 与清单 §1 逐条（含 `enum_cardinality` 45 → **47**） | 达 |
| 6 | fuzz 第 9 目标 + 九目标基线轮 | 每目标 ≥120 s、0 新崩溃 | §22.1 / §22.2（**1 686 673 runs** / 语料 199 条） | 达 |
| 7 | POC-16 正式臂复测同一冻结集 | 判定表逐条 | §22.4：**PASS_WITH_LIMITATIONS**（三入口只闭合两半） | 限定 |
| 8 | 发布验收两张表 | §18.5 十二项 + §8.6 八项逐条 | §22.5：10 满足 + 2 限定；「自然语言创建任务」判**不满足**（O3） | 达 |
| 9 | 收口四件（台账 / 追溯矩阵 / 清单 / 风险主行） | 13 行 / §3.10 / §0~§8 / R-83~ | 清单 §1 与 §2（台账 109 数据行、§3.x 十节、主表 87 行） | 达 |
| 10 | 出口门复算（沿用六件 + P9 增量，与 cwd 无关） | 全部判据退绿 | §22.6 第 9 项修后不符判据 **0** / rc=0 | 达 |

**结论：M9 = PASS_WITH_LIMITATIONS（产品版本 2.0.0）**。六条限制逐条挂风险号，不得被读成已达成：

1. **无 Developer ID 签名与公证**（**R-85**）——`spctl` 实测拒、`Signature=adhoc` 不是 Developer ID，首启被 Gatekeeper 拦；
2. **Win / Linux 未真机验证**（**R-84**）——仅到预期制品清单与交叉可编层，未跑过真机；
3. **无自然语言意图入口**（O3 / **D-314**）——§8.6 第 1 条判不满足，不得对外声称 NL 可用；
4. **A1 精度未达继承**（**R-82**）——Skill 化不改 P8 算法精度判定，发布说明须如实披露 P8 判红；
5. **Desktop 12 页无性能基线**（**R-86**）——离屏功能绿不等于帧率 / 内存达标；
6. **提示注入防护不可证全**（**R-87**）——八族语料不能证明不存在第九族。

另有两条**过程度自证**必须与结论同屏，否则这张表会被读成「全绿交付」：一是本轮**两个权威轮
先后以不同方式失效**（**D-349** 计数漂移、**D-352** 收尾陷阱），第三个才作权威；二是出口门自己
曾长期**假绿**（**D-358**），它变严的那一轮才是本轮真正的终值。

**M9 ≠ 可签名分发**。对外发布说明须同时披露清单 **§4.2 的七项**未达成项（定稿后按 `^\d+\. ` 逐行实取：1 签名与公证 / 2 Windows–Linux 真机 / 3 自然语言入口 / 4 Agent 异步调度 / 5 `risk_level` 类型化 / 6 Desktop 帧率与内存基线 / 7 真人点击与可访问性。**本行曾写「六项」，与 §4.2 的实条数不符 ⇒ 假引证，自审命中见交付清单 §5.1 第 14 条**）与上面六条限制（计划 §Stage 9 的
「A1 继承」条要求后者写进发布说明，而不是只留在内部台账）。

### 22.8 编号池终登记（数值序实测，**D-303** 口径）

以定稿树跑 `scripts/dev/p9-exit-gate.sh` 段一的同款命令，得：

| 维度 | 引用上界（全历史号数） | 自引用部分 | **实存上界**（才是账） | 下一轮起点 |
|---|---|---|---|---|
| D | 358（353 个） | 无 | **D-358**（§22.6 第 9 项） | **D-359** |
| PD | 124（115 个） | 无 | **PD-124**（同上） | **PD-125** |
| R | 91（92 个） | R-89~R-91 来自 §20 与本轮「下一轮起点」句 | 风险主表 **87 数据行**、实存上界 **R-88** | **R-89** |
| ADR | 11（12 个） | 「ADR-011」只作占位出现 | `docs/` 实存到 **JPA-ADR-010**（011 无文件） | **ADR-011** |

本表写下的四个「下一轮起点」号会**立刻把引用上界抬高到自己**（**PD-101** 的自指现象：复跑后 D 列
变 359、PD 列变 125），所以必须区分「引用上界」与「实存上界」——只有后者参与防撞号。
**P9 全程新增**：偏差 **D-305~D-358**（含两个作废轮）、纪律 **PD-104~PD-124**、风险主行
**R-83~R-88**（六行已在主表）、后果件 **JPA-ADR-010**；台账新增 **13** 行 WP-P9 全 ACCEPTED。


