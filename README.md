# JPA

Java 性能与故障分析工具。**当前版本 2.0.0**（里程碑 M9 / Agent 与产品化交付），
判定 **PASS_WITH_LIMITATIONS**——可读 [发布说明](docs/release/RELEASE-NOTES-2.0.0.md)
了解六条已知限制与七项未包含内容。

> **先分清两条路**：
>
> - **我只是要用** → 看 [快速上手](docs/release/QUICKSTART.md) 与
>   [故障排查](docs/release/TROUBLESHOOTING.md)。安装包在 `dist/`，只需 macOS 12+ /
>   Apple Silicon。**本仓库不提供已签名分发物**，首启需手工放行 Gatekeeper。
> - **我要改代码** → 从下面的「构建与验证」开始，规范与验收口径看「文档索引」。

## 它能做什么

导入离线样本 → 解析为统一数据模型 → 跨数据源分析 → 输出可追溯到原始位置的结论与报告。

| 能力域 | 输入 | 入口 |
|---|---|---|
| CPU Profiling | async-profiler collapsed / JFR 采样 | `jpa cpu analyze` / `cpu quality` |
| 内存与堆 | HPROF 快照 | `jpa memory analyze` |
| GC | GC 日志（JDK 8 legacy 与 9+ unified）、JFR GC 事件 | `jpa gc metrics` |
| 线程与锁 | Thread Dump（`-l` 形态）、JFR 锁事件 | `jpa thread lifecycle / virtual / pool / deadlock`、`jpa lock contention / graph` |
| 调用链 | OTLP Trace | `jpa trace tree / critical-path / link` |
| 在线监控与诊断 | 活着的 JVM（JFR / JMX / attach） | `jpa jvm`、`jpa monitor`、`jpa diagnose` |
| 异常与根因 | 已入库的指标与事件 | `jpa anomaly detect / baseline / explain`、`jpa root-cause analyze / rank` |
| Agent 与 Skill | 结构化参数（**无自然语言入口**） | `jpa skill list / run`、`jpa batch run --plan` |
| 报告出口 | 上述任一分析结果 | `jpa report <域>`，JSON / Markdown |

三条贯穿全部能力的口径约束：**单次快照只出候选不出确认**、**跨收集器指标永不合并**、
**时间重叠永不判因果**。每个命令的输出里都带免责声明段，那是结论的一部分。

## 构建与验证

工具链：`stable`（`rust-toolchain.toml`），`rust-version = 1.85`。构建机**无外网**且仓库
**不含 `vendor/`**，依赖靠本机 `~/.cargo/registry/cache` 已存副本，因此 cargo 命令一律带
`--offline`；引入新依赖或新 feature 前必须先实跑一次 `cargo check --offline` 判定，
不能只看顶层 `.crate` 在不在缓存里。

`.cargo/config.toml` 预置了与门禁等价的别名：`qfmt` / `qcheck` / `qclippy` / `qtest` / `qgate`。

```bash
cargo build --offline                          # 40 个成员 crate
cargo qtest --offline                          # 主 workspace 全量（--workspace --all-features）
cargo run --offline -p jpa-app-cli -- doctor    # 环境自检（17 项）
```

门禁与复算：

```bash
scripts/quality-gate.sh --offline              # 43 步全量门禁，归档原始输出
scripts/quality-gate.sh --fast                 # 提交前自查（fmt / check / clippy）
bash scripts/dev/p9-exit-gate.sh               # 出口门十段（与 cwd 无关）
```

`poc/` 与 `fuzz/` 是**独立 workspace**（`Cargo.toml` 里 `exclude = ["fuzz"]`、
`poc/Cargo.toml` 自带 `[workspace]`），不参与主 workspace 的 `cargo test`：

```bash
cargo test --offline --manifest-path poc/Cargo.toml
```

fuzz 只在 nightly + sanitizer 下构建，基线与转写件见 `docs/reports/fuzz/`。

## 仓库结构

| 目录 | 内容 |
|---|---|
| `crates/` | 40 个正式 crate：`kernel` / `domain` / `contracts` / `application` / 七个 `parser-*` / 九个 `analysis-*` / 五个 `collector-*` / `storage` / `query` / `report` / `visualization` / `app-cli` / `app-desktop` / `agent-*` 等 |
| `docs/` | 86 份规范（`JPA-NN-NNN`）、11 份 ADR（`JPA-ADR-000 ~ 010`） |
| `docs/reports/` | 分阶段交付清单、入口门禁判定、追溯矩阵、风险登记表、验收件（`acceptance/WP-*/`）、证据轮（`evidence/<UTC>/`） |
| `docs/release/` | 对外交付文档：发布说明、快速上手、故障排查、升级、回滚、迁移 |
| `poc/` | 技术验证工程（18 个）与实验报告（19 份），独立 workspace |
| `fuzz/` | 9 个 fuzz 目标 |
| `tests/fixtures/` | Golden Dataset（`GD-*` 夹具，`INDEX.csv` 登记 JDK / OS / 采集工具 / 许可） |
| `scripts/` | `quality-gate.sh` 门禁主件、`release/` 打包面、`dev/` 审计与复算件 |

分层与禁边由 `crates/application/tests/architecture_guard.rs` 钉住：成员名单
**集合相等**（40 个），解析层不得触达存储与入口层，`agent-*` 不得依赖 `application`
与 `storage`。加新 crate 必须同步这张名单，否则守护直接判红。

## 文档索引

| 你要找什么 | 位置 |
|---|---|
| 产品定位与需求 | `docs/JPA-00-*`、`docs/JPA-01-*` |
| 领域本体 | `docs/JPA-02-*` |
| 架构与仓库结构 | `docs/JPA-03-*`、`docs/JPA-09-003` |
| 分析引擎（CPU / 内存 / GC / 线程 / Trace / 异常 / 根因） | `docs/JPA-04-*` |
| 在线诊断与生产安全 | `docs/JPA-05-*` |
| 接口与数据契约 | `docs/JPA-06-*`、`docs/JPA-07-*` |
| 算法与指标口径 | `docs/JPA-08-*` |
| 研发流程与排期 | `docs/JPA-09-001`、`09-002`、`09-004`、`09-005` |
| 架构决策 | `docs/adr/`（ADR-000 是 MVP 口径裁定，其余按主题） |
| 工作包台账 | `docs/reports/JPA-P1-工作包台账.csv`（120 个 WP 行 + 3 个 PoC 行） |
| 规范↔实现↔测试追溯 | `docs/reports/JPA-P0-003-追溯矩阵.md` |
| 技术风险 | `docs/reports/JPA-P0-技术风险登记表.md` |
| P1~P3 正式排期基线 | `docs/reports/JPA-P0-正式排期基线.md`（**实测回填件，不是事前承诺**；它的三条硬口径住 §1、五处缺口逐条列在 §11） |

**读规范时的口径规则**：同一事实若在多处出现，以阶段清单与追溯矩阵为准；
偏差按「历史轮快照不回改、新口径只在新节追加」处理（见矩阵 §4）。

## 已知边界

以下六条是 2.0.0 判定为 PASS_WITH_LIMITATIONS 的全部理由，**不是计划内的普通待办**：

1. 无 Developer ID 签名与公证（R-85）；
2. Windows / Linux 未经真机验证（R-84）；
3. 无自然语言意图入口（O3 / D-314），这是产品定义缺口；
4. 根因推荐精度未达继承（R-82），输出应作候选清单用；
5. Desktop 12 页无帧率 / 内存基线，也无人工点击与可访问性验收（R-86）；
6. 提示注入防护不可证全（R-87），Agent 链处理不可信输入须保留人工审批。

展开见 `docs/release/RELEASE-NOTES-2.0.0.md` 第 4 节；未包含项在第 5 节。

## 许可与贡献

`license = "UNLICENSED"`、`publish = false`（`Cargo.toml` `[workspace.package]`）——
内部项目，不对外分发源码，也不发布到 registry。

贡献前的硬性约定：改动必须让 `scripts/quality-gate.sh --fast` 过；新增 P0/P1 优先级
工作包要先在追溯矩阵登记行再进 READY；Golden Dataset 新增夹具必须同步
`tests/fixtures/INDEX.csv` 的声明尺寸与摘要，否则 `fixture_files_match_their_declared_size_and_digest`
判红。
