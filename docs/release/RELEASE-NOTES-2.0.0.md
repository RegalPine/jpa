# JPA 2.0.0 发布说明

- **产品版本**：2.0.0
- **里程碑**：M9（Agent 与产品化交付）
- **判定**：**PASS_WITH_LIMITATIONS**
- **发布日期**：2026-12-08
- **权威验证轮**：`20261208T083843Z`（`docs/reports/evidence/20261208T083843Z/`）
- **基线 commit**：`f278bc854935bf64987e3894987b126226c34cee`

> **一句话边界**：2.0.0 是可安装、可运行、可验证的 macOS Apple Silicon 版本，
> **不是可签名分发版本**（M9 ≠ 可签名分发）。第 4 节的六条限制必须与本判定同屏阅读，
> 否则这张表会被读成「全绿交付」。

---

## 1. 这个版本是什么

JPA 是一个 Java 性能与故障分析工具：导入离线样本（JFR / GC Log / Thread Dump / HPROF /
CPU Profile / OTLP Trace），解析为统一数据模型，做跨数据源分析，输出可追溯到原始位置的
结论与报告。2.0.0 在此之上加入 **Agent 与 Skill 层**——把既有分析能力注册为受控的 Skill，
并给出 JSONL 计划文件的批量任务流入口。

2.0.0 覆盖的能力域（对应 CLI 20 个顶层子命令）：

| 域 | 命令 |
|---|---|
| 元信息与自检 | `jpa version`、`jpa doctor` |
| 配置与任务 | `jpa config`、`jpa task` |
| 数据接入 | `jpa data`（识别 / 体检 / 导入） |
| 离线分析 | `jpa cpu`、`jpa memory`、`jpa gc`、`jpa thread`、`jpa lock`、`jpa trace` |
| 在线监控与诊断 | `jpa jvm`、`jpa monitor`、`jpa diagnose` |
| 异常与根因 | `jpa anomaly`、`jpa root-cause` |
| 报告出口 | `jpa report` |
| **2.0.0 新增** | `jpa skill`、`jpa batch`、`jpa release` |

## 2. 2.0.0 新增

### 2.1 Agent 与 Skill（WP-P9-001~010）

- **SkillRuntime 六步链**：validate → route → plan → gate → execute → audit。七项校验
  （能力 ID / 参数 Schema / 目标身份 / 操作风险 / 权限 / 资源预算 / 用户授权）全部在运行时内完成，
  CLI 层不做任何「模拟」调用。
- **十个 Skill 定义**（`crates/agent-skill/skills/`，每个目录含 `manifest.yaml` +
  `SKILL.md` + `examples/` + `references/`，由 `shipped.rs` 以 `include_str!` 内嵌进二进制）：
  `cpu-analysis`、`gc-analysis`、`jvm-inspection`、`lock-diagnosis`、`memory-analysis`、
  `performance-regression`、`performance-report`、`root-cause-investigation`、
  `thread-diagnosis`、`trace-analysis`（对外 ID 带 `jpa.` 前缀，以 `jpa skill list` 第一列为准）。
- **每个 Skill 都真通到出口**：端到端用例零 mock。
- **诊断类 Skill 不升格**：`lock-diagnosis` 与 `thread-diagnosis` 沿用 P8 的精度判定，
  而 P8 的 A1 四项指标判红（见第 4 节第 4 条）。Skill 化只是包装，不改算法精度。
- **CLI 新入口**：`jpa skill list`、`jpa skill run <SKILL_ID> --arg k=v`（参数结构化传递，
  不经 shell 拼接）、`jpa batch run --plan <file>` 带 NDJSON 事件流。

### 2.2 产品交付（WP-P9-011~013）

- `.app` bundle 加 `hdiutil` 打 `.dmg`，实测可挂载且 headless 启动 RC=0。
- `jpa version` 输出九类版本口径（`ProductVersionInfo` 落在 contracts 层，十三字段）。
- `jpa release` 做离线升级包的**前置校验（只验不装）**，装载侧在 application 层。
- storage schema v0/v1/v2 → v3 三臂迁移演练 + `backup_record` 备份回滚。
- 发布门禁新增三步：`33-poc-16`、`33b-poc-16-selftest`、`34-release-smoke`（40 → 43 步）。

## 3. 制品与完整性校验

| 制品 | 路径 | 说明 |
|---|---|---|
| macOS Apple Silicon 安装包 | `dist/jpa-2.0.0-aarch64-apple-darwin.dmg` | 19 074 159 B |
| 应用 bundle | `dist/JPA.app` | 未签名（`Signature=adhoc`） |
| 离线升级包 | `dist/offline/jpa-2.0.0-aarch64-apple-darwin/` | 八项内容 + `SHA256SUMS` |
| 打包/校验清单 | `dist/offline-pack.json`、`dist/offline-verify.json` | 由 `jpa release` 产 |

首启需手工放行：右键 → 打开，或 `xattr -dr com.apple.quarantine /Applications/JPA.app`。
这是**限制**而不是设计，原因见第 4 节第 1 条。

## 4. 已知限制（六条，逐条挂风险号）

以下六条是本版本判定为 PASS_WITH_LIMITATIONS 的全部理由。逐条有实测依据，
不得被理解为「已在计划内的普通待办」。

1. **无 Developer ID 签名与公证**（**R-85**）——需要 Apple Developer 证书与网络公证，
   构建环境离线不可得。实测 `spctl` 拒绝、`Signature=adhoc` 不是 Developer ID，
   首启被 Gatekeeper 拦。本轮只做到 sha256 清单加结构化 Manifest 的补偿控制。
2. **Windows / Linux 未真机验证**（**R-84**）——无真机与交叉工具链，`build-matrix.sh`
   只产「预期制品 + 缺口」清单，判 **CONDITIONAL** 而非 PASS。不要在这些平台上声称可用。
3. **无自然语言意图入口**（O3 / **D-314**）——`JPA-00-005 §8.6` 第 1 条「自然语言创建任务」判
   **不满足**。`LanguageModel` 类接口不存在且有守护用例钉住。这是**产品定义缺口**，
   不是实现欠账，因此不得对外声称 NL 可用。
4. **A1 精度未达继承**（**R-82**）——P8 的根因推荐四项指标判红：Precision@1 **0.667**、
   Recall **0.462**、Top-1 **0.143**、Traceability **0.800**。2.0.0 的 Skill 层继承该结论，
   未做改善。根因类输出应作为**候选清单**使用，不应作为结论使用。
5. **Desktop 12 页无性能基线**（**R-86**）——12 个一级页面全部 Live 且有离屏渲染用例，
   但离屏功能绿**不等于**帧率 / 内存达标。无人工点击链路与可访问性验收。
6. **提示注入防护不可证全**（**R-87**）——八族注入语料全部不改变判定，
   但这不能证明不存在第九族。Agent 链处理不可信输入时须保留人工审批。

另有两条**过程度自证**必须与上面同屏：本轮**前两个权威轮先后以不同方式失效**
（**D-349** 计数漂移、**D-352** 收尾陷阱），第三个才作权威；出口门自身曾长期**假绿**
（**D-358**），它变严的那一轮才是真正终值。

## 5. 本版本未包含（属下一轮）

第 4 节是「做了但有边界」，本节是「没做」。七项，逐条来自
`docs/reports/JPA-P9-首轮交付物清单.md §4.2`：

1. 签名与公证臂（R-85）；
2. Windows / Linux 真机运行面（R-84）；
3. 自然语言意图入口（O3，产品定义缺口）；
4. **Agent 链的异步调度**——`jpa batch run` 与 Skill 执行仍是前台同步语义，
   未接 `jpa-task` 调度器；
5. **`risk_level` 类型化**——现为自由文本，词表外判「不需审批」是 fail-open 形（PD-115），
   需枚举化加 `#[serde(other)]` 兜底才闭环；
6. **Desktop 帧率 / 内存基线**（R-86 性能面保留开放），以及 `analysis-root-cause`
   外部导入结论 JSON 的独立 fuzz 目标；
7. **真人点击链路与可访问性**——offscreen 是库内渲染，不等于 UI 验收。

## 6. 验证证据

全部读数取自唯一权威轮 `20261208T083843Z`，可用 `scripts/dev/p9-exit-gate.sh` 复算（与 cwd 无关）。

| 项 | 读数 |
|---|---|
| 门禁轮判定 | 43 步 = 34 PASS + 9 PASS(CONDITIONAL) + **0 FAIL + 0 SKIPPED**，`结论=PASS`、`证据时效=FRESH` |
| 主 workspace 测试 | **4 140** passed / 177 目标 / 9 ignored / **0 failed** |
| PoC workspace 测试 | **608** passed / 55 目标 / 5 ignored / **0 failed** |
| Fuzz | 9 目标、合计 **1 686 673** runs、入库语料 199 条、0 新崩溃 |
| 出口门 | `rc=0`、不符判据 **0**（十段） |
| 冻结集完整性 | POC-16 冻结集 sha256 20/20 OK、0 失配 |

## 7. 支持矩阵（实测面）

| 维度 | 已实测 | 未实测（不得声称） |
|---|---|---|
| OS / 架构 | macOS 26.7.3 / Apple M1（aarch64） | Windows、Linux、x86_64 macOS |
| JDK | 21（Homebrew OpenJDK，主验证）、8（Rosetta x86_64，兼容对照） | 11、17、25 |
| 采集通道 | JFR、unified GC Log、`jstack -l`、HPROF、CPU Profile、OTLP | JDK 8 无 JFR 通道——该臂的「三件套」实际只有两件 |
| Golden Dataset | 10 个 MVP 验收场景全部达成 | 样本全来自上述两个 JDK 与单一 OS，**不构成兼容矩阵** |

## 8. 升级与回滚

- 从 0.5.0 升级：见 `docs/release/UPGRADE.md`。
- 回滚：见 `docs/release/ROLLBACK.md`（含 `backup_record` 备份回滚路径）。
- 存储 schema：v0/v1/v2 → v3 三臂迁移均有演练，见 `docs/release/MIGRATION-V2-to-V3.md`。
- **不要**用 2.0.0 的库文件回落到 0.5.0 二进制打开（schema 单向）。

## 9. 版本口径披露

`JPA-09-005 §2.1` 规划了 0.3.0 → 1.0.0 → 1.1.0 → … → 1.5.0 → 2.0.0 的版本阶梯。
实际执行中 **M3 / 1.0.0 从未宣布**，版本停在 `0.5.0` 直到 2.0.0 单跳。
该偏离已在两处书面登记：P4 入口 **D-P4-01**（承认违反 §4.5 入口条件第 1 项与 §3 原则 1）
与 P9 **D-309**（以「无已发布中间版本」为 SemVer 单跳依据）。
没有外部用户持有 1.x，因此单跳不破坏向后兼容承诺。

## 10. 内部文档索引

对外发布只给本文件。以下是对内审计件，需要复核结论时按名索引：

| 内容 | 位置 |
|---|---|
| M9 出口条件判定表与未达成项 | `docs/reports/JPA-P9-首轮交付物清单.md §4` |
| 两张发布验收表（06-003 §18.5 十二项 + JPA-00-005 §8.6 八项） | `docs/reports/JPA-P9-入口门禁判定与合规偏差.md §22.5` |
| P9 偏差台账（D-305~D-358、PD-104~PD-124） | 同上 `§6`/`§9~§22` |
| 目标平台矩阵与跨平台缺口 | `docs/reports/JPA-P9-目标平台矩阵与跨平台缺口.md` |
| 技术风险登记表 | `docs/reports/JPA-P0-技术风险登记表.md` |
| 工作包台账 | `docs/reports/JPA-P1-工作包台账.csv` |
| 出口门复算件 | `scripts/dev/p9-exit-gate.sh` |
| 用户上手与故障排查 | `docs/release/QUICKSTART.md`、`docs/release/TROUBLESHOOTING.md` |
