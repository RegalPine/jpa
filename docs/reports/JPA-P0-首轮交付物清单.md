# JPA-P0 首轮交付物清单与验证记录

- **对应计划**：`P0_首轮实施计划`（依据 JPA-09-005 §4.1 WP-P0-001~003、§9.1 首轮启动清单、JPA-09-004 §25 首轮顺序）
- **日期**：2026-11-28
- **环境基线**：macOS 26.6.2 / Apple M1 / aarch64 / 8 逻辑核；rustc 1.99.1；git `729885f`；样本采集 JDK：Homebrew OpenJDK 21.0.2（HotSpot, aarch64）

## 1. 交付物一览

| # | 交付物 | 路径 | 规范依据 | 状态 |
|---|---|---|---|---|
| 1 | 规范完整性审查报告 | `docs/reports/JPA-P0-001-规范完整性审查报告.md` | JPA-09-005 WP-P0-001 | ✅ 完成 |
| 2 | `PA-03-003` → `JPA-03-003` 前缀更名 | `docs/JPA-03-003 JFR 采集规范.md` | WP-P0-001 编号笔误修正 | ✅ 完成 |
| 3 | MVP 口径裁定 ADR | `docs/adr/JPA-ADR-000-MVP口径裁定.md` | JPA-09-005 §2.2 强制项 | ✅ ACCEPTED |
| 4 | 版本规划追加实施口径说明 | `docs/JPA-00-005 产品版本与演进规划.md` §5.6 | JPA-09-001 §2.1 七要素 | ✅ 完成（仅追加，未改原文主体） |
| 5 | 本体补齐核查报告 | `docs/reports/JPA-P0-002-本体补齐核查报告.md` | WP-P0-002 | ✅ 完成 |
| 6 | 追溯矩阵（规范→模块→工作包→测试） | `docs/reports/JPA-P0-003-追溯矩阵.md` | WP-P0-003 | ✅ 完成 |
| 7 | 技术风险登记表 | `docs/reports/JPA-P0-技术风险登记表.md` | JPA-09-005 §8 / WP-P0-003 | ✅ 完成（POC-01 结论已回填，新增 R-14/R-15） |
| 8 | PoC Workspace 骨架 | `poc/Cargo.toml`、`poc/rust-toolchain.toml` | JPA-09-003 单仓结构；JPA-09-004 §25 | ✅ 完成（后续 PoC 递增 member） |
| 9 | POC-01 工程 | `poc/poc-01-execution-model/`（5 个源文件，2501 行） | JPA-09-004 §4.3 九项实验内容 | ✅ 完成 |
| 10 | POC-01 实验报告 | `poc/reports/POC-01-实验报告.md` | JPA-09-004 §22.1 十六节 + §22.3 七类证据 | ✅ 结论 **PASS** |
| 11 | POC-01 原始证据 | `poc/reports/data/POC-01-{naive-runtime,isolated-pool,minimal-cli,minimal-desktop,summary}.txt` + `POC-01-console.txt`（完整 stdout）+ `POC-01-recheck-2234.txt`（复验） | §22.3 | ✅ 5 份引用证据 + 2 份运行/复验日志 |
| 12 | 执行模型 ADR | `docs/adr/JPA-ADR-001-执行模型.md` | JPA-09-004 §23.1 九要素 | ✅ ACCEPTED |
| 13 | Golden Dataset v1 仓库 | `tests/fixtures/`（README / TEMPLATE.meta.yaml / INDEX.csv / workload / scripts）+ GD-001/002/003 真实样本 | JPA-09-003 §10.3；JPA-08-004 §5.2/§5.3；JPA-08-001 §24.2 | ✅ 完成（`verify.sh` 13 条断言全通过） |
| 14 | 仓库基础设施 | `.gitignore`、`.gitattributes`、git 初始化 | JPA-09-003 仓库规范 | ✅ 完成 |

## 2. POC-01 门禁验证记录

| 检查 | 命令 | 结果 |
|---|---|---|
| 格式 | `cargo fmt --all --check` | 无输出（通过） |
| Lint | `cargo clippy --release --all-targets -- -D warnings` | `Finished release profile`（零 warning） |
| 单元测试 | `cargo test --release` | `14 passed; 0 failed` |
| 实验执行 | `cargo run --release -p poc-01-execution-model` | EXIT=0，`POC-01 结论：PASS` |
| 样本校验 | `tests/fixtures/scripts/verify.sh` | EXIT=0，`verify: 全部通过（断言 13 条）` |
| 实验复验 | `cargo run --release -p poc-01-execution-model`（22:34） | EXIT=0，五条 §4.6 条件再次全部 PASS，结论 PASS；日志 `POC-01-recheck-2234.txt` |

§4.6 五条通过条件（程序判定，出处 `poc/reports/data/POC-01-summary.txt`）：

| # | 条件 | 判定 | 关键实测 |
|---|---|---|---|
| 1 | CPU 密集任务不持续阻塞 Tokio 核心 Worker | PASS | 隔离组超出 p99/max = 2.57/2.60 ms ← 对照组 924.92/2146.22 ms |
| 2 | 有界 Channel 形成有效背压 | PASS | P1 背压 287 次，生产=消费=200，收尾 0 B |
| 3 | 取消无泄漏 | PASS | 池 pending/running=0/0；长任务 4/8/4/4 收敛；`task_failures=0` |
| 4 | 内存预算超限安全停止 | PASS | P2 拦截 1 次，峰值 1.25 MB = 预算上限，未越界 |
| 5 | Desktop 与 CLI 共用 Application Service | PASS | 11 项业务计数一致；CLI 3 行 vs Desktop 20 事件 |

复验运行（同一命令，22:34）的结论与上表一致，数值在正常浮动范围内（隔离组超出 max 2.1 vs 2.6 ms、对照组 max 2083 vs 2146 ms、排队取消 max 612 vs 677 ms），说明结论可重现。为保持报告 §3～§7 引用的实测数值与证据文件严格对应，`POC-01-summary.txt` 等五份基线证据保为首轮运行结果，复验输出单独保存。

## 3. Golden Dataset v1 说明

已建立的内容：

- **目录结构**：`tests/fixtures/{jfr,gclog,threaddump,hprof,profile}/`、`tests/golden/`（期望输出基线，与 raw 分离）。
- **元数据模板** `TEMPLATE.meta.yaml`：覆盖 JPA-09-003 §10.3 七项（JDK 版本 / JVM 发行版 / OS / 采集工具 / 数据来源 / 预期结果 / 许可与脱敏）与 JPA-08-004 §5.2 十项（编号 / 版本 / 来源 / 生成工具 / 生成参数 / 大小 / 记录数量 / 结构特征 / 数据质量 / 授权脱敏），`expected` 采用可机器断言的表达式。
- **登记表** `INDEX.csv`：18 列固定表头，含 10 条 `PLANNED` 占位（HPROF 小/中大型、CPU Profile、Wall-clock Profile、长时 JFR、Trace、方法事件、多源混合、JDK 8 传统 GC Log、死锁 Thread Dump），对应 JPA-08-004 §5.3 的必备类别。
- **可控负载** `workload/FixedWorkload.java`（234 行，零依赖，`--release 21`）：同时产生分配压力、CPU 热点深栈、锁竞争（holder/contender/waiter）与 JDK 21 虚拟线程任务，结束前打印确定性 `WORKLOAD-SUMMARY` 供预期结果引用。
- **采集脚本** `tests/fixtures/scripts/collect-jdk21.sh`：一次运行产出 GD-001（JFR）/ GD-002（unified GC Log）/ GD-003（Thread Dump）三份同源样本，含脱敏（`$HOME`/采集目录 → 占位符；主机名仅在足够独特时参与）、入库前个人信息扫描、5 MB 上限与最小体积检查、sha256/大小/记录数自动采集、`meta.yaml` 生成与 `INDEX.csv` 追加。
- **校验脚本** `tests/fixtures/scripts/verify.sh`：校验 sha256/size 一致性并逐条求值 `expected` 断言。
- 两个脚本均已通过 `bash -n`，并已在实际采集与校验中跑通（非仅静态检查）。

首批样本采集结果（`tests/fixtures/scripts/collect-jdk21.sh 30 6`，seed=20260101）：三份同次运行的真实样本已入库并通过 `verify.sh`：

| 编号 | 类型 | 文件 | 大小 | sha256（前 16） | 实测关键事实 |
|---|---|---|---|---|---|
| GD-001 | DS-JFR | `jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr` | 651,633 B | `7c952df9b84df2a2` | 1 chunk（v2.1）、GC 事件 11、ExecutionSample 284、CPULoad 28、事件总数 18,666 |
| GD-002 | DS-GCLOG | `gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log` | 38,403 B | `6b4b5321…81c2a7f1` | 327 行全 unified decor、Pause 26、safepoint 31、G1 |
| GD-003 | DS-THREAD | `threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt` | 24,346 B | `63bf0a37…adb758a0` | 44 线程、34 行 State、BLOCKED 2、锁行 21、`workload-*` 11 |

采集过程中发现并修正的 6 个实际缺陷（均已回写脚本并注释原因）：

1. `jcmd` 与被采 JVM 的 `TMPDIR` 不一致导致 attach socket 寻址失败；后台任务的 `$!` 不是 JVM PID（需 `exec` 替换子 shell）。
2. bash 3.2 在 UTF-8 locale 下将紧跟变量名的全角‘）’字节归入标识符，触发假 `unbound variable`（改为 `${VAR}` + `export LC_ALL=C`）。
3. `sed: RE error: illegal byte sequence` 与 JFR 不可重写→ 改为“源头洁净”三重策略（实测样本内 `wangqingsong` 曾出现 4 次，现为 0）。
4. 个人信息扫描原用 `grep -qE` 拼 `\|`，在 ERE 中是字面竖线，从未命中（假绿）；改为 `grep -F` 逐模式。
5. `count()` 形参错位（使用 `$2/$3` 而调用方传 2 个参数）。
6. `jfr summary` 头部行带前导空格（` Chunks: 1`），`/^Chunks/` 永不命中，只能靠默认值碰巧正确；`verify.sh` 的断言解析也未先剥操作符前的空白（13 条全误报 FAIL）；均已修正。

另：`hostname -s` 在本机返回纯数字“192”，无差别全局替换会把 `-Xmx192m` 改成垃圾，因此增加“主机名足够独特（含字母且长度 ≥ 4）才参与脱敏/扫描”的护栏。

## 4. 仓库基础设施调整

- `.gitignore`：新增 `!tests/fixtures/**/*.log`（GD-002 的 unified GC Log 属测试数据，必须入库）、`!tests/fixtures/**/raw/recording.jfr`；保留 `tests/fixtures/**/raw/*.hprof` 与 `*-large.jfr` 的排除（大文件走外部存储/LFS）。已用 `git check-ignore -v` 验证三条规则的实际生效方向。
- `.gitattributes`（新增）：`*.jfr`/`*.hprof`/样本 `*.log` 标记为 `binary`，防止换行转换损坏样本；`poc/reports/data/*.txt` 标记 `linguist-generated`。

## 5. 首轮出口条件对照（JPA-09-005 §3.1 DoD）

| DoD 项 | 达成情况 |
|---|---|
| 规范缺项与引用完整性有结论 | ✅ JPA-P0-001（缺 `JPA-03-003`→已更名、`JPA-07-009`、GAP-1 `JPA-04-007` 等已登记并设门禁） |
| MVP 口径冲突已裁定 | ✅ ADR-000（1.0.0 取 JPA-09-001 §19.1 严口径；宽口径能力映射到 1.1.0/1.2.0/1.4.0/2.0.0） |
| 本体完成度可判定 | ✅ JPA-P0-002 |
| 追溯矩阵与风险登记建立 | ✅ JPA-P0-003 + 风险登记表（15 项，POC-01 结论已回填） |
| POC-01 通过并形成 ADR | ✅ 结论 PASS + ADR-001 ACCEPTED |
| Golden Dataset v1 初始化 | ✅ 仓库结构/模板/登记/采集与校验脚本就绪，GD-001/002/003 三份真实样本已入库并通过 `verify.sh`（13 条断言） |
| 后续 PoC 顺序明确 | ✅ JPA-09-004 §25：POC-01 → 02 → 06 → 03 → 05 → 07 → 08 → 15 → 04 → 09~18 |

## 6. 下一轮（P0 续）启动项

1. GD-001/002/003 当前状态为 `COLLECTED` + `quality: VERIFIED`；需第二人复核后置 `reviewed: true` 并升级为 `GOLDEN`。Temurin 21 由用户自行安装（本轮已经用户裁定接受偏差），到位后按新编号（GD-004~006）补采第二供应商样本，不覆盖现有三份。
2. 按 §25 顺序启动 **POC-02（JVM 运行环境识别）** 与 **POC-06（存储与查询基线）**，在 `poc/` workspace 递增 member。
3. POC-03（JFR 解析）以 GD-001 为输入；POC-05（GC Log）以 GD-002 为输入；POC-11（Thread Dump/虚拟线程）以 GD-003 为输入。
4. 关闭 R-14（队列取消响应）与 R-15（预算记账 vs 真实 RSS）：分别落在 POC-07/08 压测与 POC-06 内存计量。
5. 补齐兼容性矩阵所需 JDK 11/17（R-02/R-13），并在 POC-02 前完成。

## 7. 边界说明

- 本轮未修改 JPA-00~08 规范正文，除两处经裁定的动作：`JPA-03-003` 文件更名、`JPA-00-005` §5.6 追加口径说明。
- 审查范围计数：计划文本记为“全部 79 份规范”，实际 `ls docs/*.md` 为 **85 份**；JPA-P0-001 报告按实测 85 份口径审查（差异属计划侧估算偏差，不构成规范侧缺项）。
- 本轮不执行 JFR/HPROF/Profile 解析类 PoC。
- `poc/` 为临时验证工程，不产出正式产品 Crate。
- git 提交未在本轮进行（计划 §4 明确「仅在用户要求时提交」）；当前工作区状态：`.gitignore`、`docs/JPA-00-005` 已修改，`.gitattributes`、`docs/adr/`、`docs/reports/`、`poc/`、`tests/` 未跟踪。

## 8. 环境准备偏差（计划 §一）

| 项 | 计划要求 | 实际 | 影响 |
|---|---|---|---|
| JDK 8（兼容对照） | 保留现有 x86_64 JDK 8 | ✅ `/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk` | 无 |
| JDK 21（主验证） | `brew install --cask temurin@21` | ⚠️ 未装 Temurin；改用本机已有的 **Homebrew OpenJDK 21.0.2（HotSpot, aarch64）**，已实际用于 GD-001/002/003 采集 | JFR（chunk v2.1）/ unified GC Log / 虚拟线程三项能力均已验证，计划意图达成 |
| Temurin 21 本身 | 同上 | ⛔ 本轮未装：后台下载 59 min 仍仅 ~74/180 MB（≈1.4 MB/min），且 cask 的 .pkg 安装器**需要管理员密码**（本环境 `sudo -n` 返回 a password is required），代理无法代为完成 | **已经用户裁定（2026-11-28）**：接受偏差，Homebrew OpenJDK 21.0.2 作为 P0 阶段 JDK 21 主验证环境；Temurin 移入下一轮作为第二供应商样本（用户自行执行 `brew install --cask temurin@21`） |
| 仓库 git 化 | `git init` + `.gitignore` + JPA-09-003 单仓布局 | ✅ HEAD `729885f`；`docs/`、`poc/`、`tests/` 同级；另补 `.gitattributes` | 无 |

因此计划 §一.1 以“等效能力”而非“指定发行版”达成，此偏差已经用户明确同意；它不阻塞任何已交付结论（POC-01 PASS 与 Golden Dataset v1 均基于已就绪的 JDK 21）。
