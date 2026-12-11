# JPA 2.0.0 快速上手

> **适用范围**：本文只覆盖 **macOS 12+ / Apple Silicon（aarch64）**。Windows 与 Linux
> 在本版本**未经真机验证**，不要按本文的步骤在那些平台上操作并期待相同结果
> （见 `RELEASE-NOTES-2.0.0.md` 第 4 节第 2 条）。
>
> 文中每一条命令与每一段输出都是在本机实跑后贴回来的，不是按代码推测写的。

## 0. 你需要什么

| 项 | 要求 | 说明 |
|---|---|---|
| 操作系统 | macOS 12 或更高，Apple Silicon | 唯一实测平台 |
| 磁盘 | 数据目录所在卷至少留 2 GiB | 内置预算水位 `min_free_space_mb = 2048` |
| JDK | 仅在线监控与诊断需要 | 实测 JDK 21；JDK 8 走 Rosetta 做过兼容对照 |
| 网络 | 不需要 | 全部分析在本地完成 |

离线分析（GC Log / Thread Dump / HPROF / JFR / Profile / Trace）**完全不需要 JDK**，
只要你有文件。

## 1. 安装

1. 双击 `jpa-2.0.0-aarch64-apple-darwin.dmg`，把 `JPA.app` 拖进「应用程序」。
2. 把这个产物里的命令行加进 PATH（后续文档统一写作 `jpa`）：

   ```bash
   alias jpa='/Applications/JPA.app/Contents/MacOS/jpa'
   ```

3. **首次启动需要手工放行**。这个 `.app` 没有 Developer ID 签名、也没有公证，
   macOS 会拦。两种放行方式选一：

   - 图形界面：右键 `JPA.app` → 打开 → 在弹窗里再点「打开」；
   - 命令行：

     ```bash
     xattr -dr com.apple.quarantine /Applications/JPA.app
     ```

   这一步是**限制**而不是设计。原因和替代校验手段见 `docs/release/UPGRADE.md` 第 0 节。

4. 校验你拿到的是不是完整包（离线场景下这是唯一可用的完整性手段）：

   ```bash
   jpa release verify <解包目录>
   ```

## 2. 装完先跑自检

```bash
jpa version      # 十六行输出：九类版本口径 + 构建元信息 + 模块清单
jpa doctor       # 17 项环境自检，末尾给「pass/warn/fail → 退出码」汇总
```

`jpa doctor` 的输出里有 **`[ UNAVAILABLE]`** 这一档，它**不是失败**。本机常见的两条：

- `memory_rss  无法对照: 扣除底座后样本量不足` —— 单源观测，没有对照基线；
- `containers  Docker daemon 未运行，容器维度本轮不可判定` —— 没起 Docker 就是不可判定。

判据只看最后一行：`汇总：pass=15 warn=0 fail=0 -> 退出码 0`。

## 3. 数据放在哪、配置怎么读

默认数据目录是 `~/.jpa`，里面主要是这些：

| 路径 | 内容 |
|---|---|
| `workspace.db` | 数据集与资产元数据（schema v3） |
| `tasks.sqlite3` | 任务历史 |
| `audit.jsonl` | 审计事件，按行追加 |
| `raw/`、`datasets/`、`archive/` | 原始样本与导入后的数据集（`raw` 入库后只读） |
| `logs/` | 运行日志，按大小滚动 16 MiB × 5 |

配置是**五层**叠加，优先级从低到高：`builtin → user → project → env（JPA_*）→ cli`。
`jpa doctor` 的 `config` 行会逐层写明「生效 / 跳过」以及跳过原因，所以
**「我改的配置没生效」第一件该做的事是看这一行**（详见 `TROUBLESHOOTING.md` 第 3 节）。

两个最常用开关：

```bash
jpa --data-dir /path/to/dir <命令>   # 换数据目录（测试、便携、多套环境隔离）
jpa --ephemeral <命令>               # 内存模式：不落库、不写审计，退出即丢
```

**`--ephemeral` 不能用于 `data` 命令**——`data inspect` / `data import` 需要可写的
工作区存储，实测报 `退出码 2 (USAGE_ERROR)`。要临时试就配一个空目录走 `--data-dir`。

## 4. 五分钟跑一次离线分析

以一份 GC 日志为例，三步：

```bash
# 1) 体检：识别格式、算摘要、声明能力，不写任何东西
jpa data inspect /path/to/gc.log

# 2) 分析：出分 CollectorFamily 的指标与效率
jpa gc metrics --file /path/to/gc.log

# 3) 出报告：写文件而不是刷屏
jpa report gc --file /path/to/gc.log --out ./gc-report.md --format md
```

第 1 步的典型输出：

```text
文件：/path/to/gc.log
完整性：4291861 B，权限 0644，sha256:867c3716...
识别：GC_LOG（置信度 MEDIUM，解析器 gc-log 2.0.0）
版本档位：FULL，数据集类型：GC
能力：incremental/partial_result/resumable/streaming
追溯：载体 text，byte range 是，行号 是，入库只读 是
结论：可直接导入
```

第 2 步的典型输出：

```text
事件：46096（过滤前 46096）；窗口：[N/A, N/A]；实测跨度：60111ms
分臂指标（family 内自洽，跨 family 不合并）：
  G1：events=6313 gc=2515 pauses=2515 alloc=944178002B/s overhead=0.0% stw=1626.200ms avg=0.647ms max=28.263ms reclaim=44.8%
  Unknown：events=1899 gc=0 pauses=0 alloc=N/A/s overhead=0.0% stw=0.000ms avg=N/Ams max=N/Ams reclaim=N/A
退出码：17（PARTIAL_SUCCESS）
```

**看到 `Unknown` 分臂不要当成解析失败**：那是原始日志的 collector 字段没能归族的
那部分事件，数字只在该臂内自洽。跨收集器的指标**永不合并**（Serial / Parallel / G1 /
ZGC 词汇差异太大，合并等于造假）。

## 5. 各分析域的入口

| 你要看什么 | 命令 |
|---|---|
| CPU 热点与火焰图 | `jpa cpu analyze` / `jpa cpu quality` |
| 堆快照直方图、支配树、泄漏候选 | `jpa memory analyze` |
| GC 指标与效率 | `jpa gc metrics` |
| 线程生命周期 / 虚拟线程 / 线程池 / 死锁候选 | `jpa thread lifecycle \| virtual \| pool \| deadlock` |
| 锁竞争与等待图 | `jpa lock contention \| graph` |
| 调用链与关键路径 | `jpa trace tree \| critical-path \| link` |
| 异常检测与解释链 | `jpa anomaly detect \| baseline \| explain` |
| 根因排序 | `jpa root-cause analyze \| rank \| verify-plan \| relate` |
| 结果导出 | `jpa report <域>`，13 个导出目标 |

线程分析拿一份 `jstack -l` 的输出：

```bash
jpa thread deadlock --file ./thread-dump.txt
```

输出会明确写「**只出候选，不出确认**」，并且和 JVM 自述段做对账：

```text
- 候选环 2 个，涉及线程 4；等级 CANDIDATE；图完备度 PARTIAL
- 与 JVM 自述一致：是（自述段 2）；负结论可断言：否；单次快照天花板 CANDIDATE
```

采集侧的一条硬约束：**`jcmd <pid> Thread.print` 不输出 `Locked ownable synchronizers` 段**，
要拿锁持有者信息必须用 `jstack -l <pid>`。用错命令不会报错，只会让那一维恒为空。

## 6. Desktop

```bash
open /Applications/JPA.app
# 或直接用二进制（便于看 stderr）
/Applications/JPA.app/Contents/MacOS/jpa-desktop
```

12 个一级页面全部接入真实数据面，未接后端时页面显示为空而不是假数据。
Desktop 与 CLI 是**同一套核心**，三入口（Desktop / CLI / Skill）对同一用例的
结果语义一致已由 POC-16 复测。

## 7. Skill 与批量

Skill 不是自然语言入口（本版本没有自然语言入口），而是**受控的结构化调用**：
参数以 `k=v` 传入，不经 shell 拼接。先看有什么：

```bash
jpa skill list
```

```text
已注册 Skill 10 个（六步唯一构造口：agent-core local 档，不做自然语言入口，O3）
  jpa.cpu-analysis CPU Analysis v1.0.0 [profiling] risk=L1 capabilities=3
  jpa.gc-analysis GC Analysis v1.0.0 [diagnosis] risk=L1 capabilities=1
  ...
```

**分析类 Skill 的入参是 `dataset_id`，不是文件路径**，所以要先导入再调用：

```bash
jpa data import /path/to/gc.log
# → 数据集：01a25580-afd2-7517-a2d3-b4f9cd7f79c4 第 1 版，状态 READY

jpa skill run jpa.gc-analysis --arg dataset_id=01a25580-afd2-7517-a2d3-b4f9cd7f79c4
```

典型输出（退出码 17 是正常的部分成功，不是崩溃）：

```text
Skill jpa.gc-analysis v1.0.0（请求 cli-01a25581-8c27-777d-9449-d0ecd3a2a1c8）
状态 PARTIAL｜到达步骤 audit｜退出码 17 (PARTIAL_SUCCESS)
结果引用 gc_analysis
发现 1 条 / 证据引用 1 条
  限制：analysis.gc：跨收集器指标按 CollectorFamily 分臂出数，不合并
```

批量走 JSONL 计划文件，一行一个 JSON 对象，`kind` 只接受
`skill` / `task` / `report` 三种，写别的键或多余键直接判红：

```bash
cat > plan.jsonl <<'JSONL'
{"kind":"task","name":"nightly","cpu_busy":2,"wait":10}
{"kind":"skill","skill":"jpa.gc-analysis","args":{"dataset_id":"01a25580-afd2-7517-a2d3-b4f9cd7f79c4"}}
JSONL

jpa batch run --plan plan.jsonl            # 默认首错即停
jpa batch run --plan plan.jsonl --continue-on-error --events
```

```text
计划 plan.jsonl：2 条，成功 1，失败 1（首错即停）
  [0] task ok → 码 0 (SUCCESS)
  [1] skill fail → 码 17 (PARTIAL_SUCCESS)
进程退出码 17 (PARTIAL_SUCCESS)；逐条详情走 `--json` 或 `--events`
```

注意汇总行把 **17（部分成功）计入「失败」**——这是计数口径，不代表那一步没出结果；
要看真实产物走 `--json`。另外 `jpa batch run` 与 Skill 执行目前是**前台同步**语义，
没有接任务调度器（属下一轮，见发布说明第 5 节第 4 条）。

## 8. 在线监控与诊断

这三组命令会碰活着的 JVM，因此受安全闸门管：

```bash
jpa jvm list                                  # 枚举本机 JVM 候选
jpa jvm capabilities <pid>                    # 16 项能力逐个探测
jpa monitor series <pid>                      # 连续采样并聚成时间序列
jpa diagnose thread-dump <pid> --approve      # 高影响动作必须显式授权
```

`diagnose` 家族（`thread-dump` / `heap-dump` / `jfr-start` / `jfr-stop` /
`method-trace` / `cancel`）**不加 `--approve` 会被闸门拦下**，实测退出码
**7 (PERMISSION_DENIED)**，并且不向目标 JVM 下发任何动作。这不是 bug，是设计：
默认拒绝，授权是显式动作。

PID 不在枚举结果里时报 **4 (TARGET_NOT_FOUND)**，此时不要靠猜 PID，先 `jpa jvm list`。

## 9. 怎么读输出

- **免责声明段是内容的一部分**，不是页脚装饰。它写了这条结论的证据边界与置信度上限。
- **退出码 17 (PARTIAL_SUCCESS)** 表示结果可用但不完整，例如解析到不可识别的行、
  或某一分臂缺证据。完整口径走 `--json` 里的 `caveats`。
- **`NOT_COMPARABLE`** 是一个可审计的判定而不是错误：它的意思是「没有可比基线」，
  不等于「一切正常」。空看板永远不该被读成绿灯。
- **`--json` 让 stdout 只含一个 JSON 文档**，日志走 stderr；脚本化时配
  `-q` 抑制 stderr 更干净。
- 日志里的路径与载荷默认**脱敏**（`redact_paths` / `redact_payload` 均为 `true`），
  所以 `doctor` 里看到 `/Users/<user>/.jpa` 是正常现象。

退出码全表与逐项处置在 `TROUBLESHOOTING.md`。

## 10. 接下来

| 你要做的事 | 去哪份文档 |
|---|---|
| 升级、离线包校验 | `docs/release/UPGRADE.md` |
| 回滚（含数据库回滚） | `docs/release/ROLLBACK.md` |
| schema v2 → v3 迁移 | `docs/release/MIGRATION-V2-to-V3.md` |
| 这个版本的边界与未包含项 | `docs/release/RELEASE-NOTES-2.0.0.md` 第 4、5 节 |
| 命令报错怎么定位 | `docs/release/TROUBLESHOOTING.md` |
