# JPA 2.0.0 故障排查

> 适用平台同 `QUICKSTART.md`：**macOS 12+ / Apple Silicon**。其它平台上本文的
> 命令行形态未经验证。
>
> 本文的成因与处置分两类，逐条标注：**【实测】**＝本轮在本机跑出过这条现象；
> **【规范口径】**＝语义来自规范或代码，本轮没有制造出真实样本。**不要**把后一类
> 当成已验证行为。

## 1. 三步定位法，按顺序做

```bash
jpa doctor                                   # 环境层：目录、权限、预算、策略、时钟
jpa -v <命令>                                # 把日志提到 debug，看判定是在哪一步红的
jpa --json <命令>                            # 取机器可读的 code / caveats
```

`--json` 出错时的信封是固定的，脚本里按这个取：

```json
{
  "ok": false,
  "error": {
    "code_label": "TARGET_NOT_FOUND",
    "code": 4,
    "kind": "INVALID_INPUT",
    "message": "未知任务标识"
  }
}
```

**先确认是不是「部分成功」被误读成失败**：`17 PARTIAL_SUCCESS` 表示结果可用但不完整，
它不是崩溃。判据看 `caveats` 与 `ok` 字段，不要只看进程退出码非零。

## 2. 退出码全表

码值定义住 `crates/kernel/src/error.rs`（`ExitCode`，JPA-06-002 §23.1）。

| 码 | 标签 | 含义 | 本轮是否实测 |
|---:|---|---|---|
| 0 | `SUCCESS` | 成功 | 【实测】 |
| 1 | `GENERAL_FAILURE` | 通用失败 | 未取到样本 |
| 2 | `USAGE_ERROR` | 参数或用法错误 | 【实测】 |
| 3 | `CONFIG_ERROR` | 配置非法 | 【实测】 |
| 4 | `TARGET_NOT_FOUND` | 目标不存在 | 【实测】 |
| 5 | `TARGET_UNREACHABLE` | 目标不可达 | 未取到样本 |
| 6 | `CAPABILITY_UNSUPPORTED` | 能力不支持 | 【实测】 |
| 7 | `PERMISSION_DENIED` | 权限不足 | 【实测】 |
| 8 | `APPROVAL_REQUIRED` | 缺少审批 | 未取到样本 |
| 9 | `POLICY_DENIED` | 安全策略拒绝 | 未取到样本 |
| 10 | `RESOURCE_LIMIT` | 资源限制 | 【实测】 |
| 11 | `PARSE_FAILURE` | 数据解析失败 | 未取到样本 |
| 12 | `DATA_INCOMPLETE` | 数据不完整 | 未取到样本 |
| 13 | `TIMEOUT` | 超时 | 未取到样本 |
| 14 | `CANCELLED` | 已取消 | 未取到样本 |
| 15 | `STORAGE_FAILURE` | 存储错误 | 未取到样本 |
| 16 | `AUDIT_FAILURE` | 审计错误 | 未取到样本 |
| 17 | `PARTIAL_SUCCESS` | 部分成功 | 【实测】 |
| 18 | `UNKNOWN_STATE` | 结果状态未知 | 未取到样本 |

「未取到样本」只说明本轮没构造出那个场景，**不代表那条路径不工作**。

## 3. 装不上、打不开（macOS）

| 现象 | 成因 | 处置 |
|---|---|---|
| 双击 `.app` 提示「无法验证开发者」 | 无 Developer ID 签名与公证（R-85） | 右键 → 打开；或 `xattr -dr com.apple.quarantine /Applications/JPA.app` |
| `codesign -dv` 看到 `Signature=adhoc` | Apple Silicon 的强制性链接器签名，**不是**发布者身份 | 不要据此认为「已签名」；清单里签名面就写 `UNSUPPORTED` |
| `spctl -a -vv -t exec JPA.app` 被拒 | 同上，系统不信任该产物 | 只能手工放行；这是实测结果，不是配置问题 |
| `hdiutil detach` 报「有进程仍在持有卷」 | 挂载卷里有进程存活，或 Finder 占着 | 先退出 `JPA.app` 的进程，再 `hdiutil detach -force <挂载点>` |

## 4. 改了配置没生效

**【实测】** 配置是五层叠加：`builtin → user → project → env（JPA_*）→ cli`。
低层被高层覆盖是正常行为，不是 bug。定位顺序：

```bash
jpa config show          # 打印生效值
jpa doctor               # 看 config 行的逐层「生效 / 跳过」记录
jpa config validate      # 只校验不写入
jpa config path          # 写盘位置（默认 ~/.jpa/config.json）
```

`doctor` 里 `config` 行的真实形态：

```text
builtin [生效] 内置默认（含系统安全约束与资源上限） — schema_version=2, strict_keys=13
user [跳过] user 层未提供文件 | project [跳过] project 层未提供文件
env [跳过] JPA_* 环境变量 | cli [跳过] 0 个 flag
```

看到 `user [跳过] user 层未提供文件` 就说明你根本没写出 user 层文件——
最常见的原因是**同时用了 `--data-dir`**：`--data-dir` 会把配置写入位置一起带走，
`config set` 落到的是那个临时目录而不是 `~/.jpa`。

其它两类：

- `jpa config set nope.key 1` → **【实测】** 退出码 **3**，
  `不支持的配置键: nope.key`。可用键集合是封闭的，拼错不会静默接受。
- `jpa config set log_level 没有这个级别` → **【实测】** 退出码 **3**，
  `配置非法: [type] log_level: 必须是 trace/debug/info/warn/error`。

## 5. 导入失败或结果不符预期

| 现象 | 退出码 | 说明与处置 |
|---|---|---|
| `内存模式（--ephemeral）没有可写入的工作区存储，本命令需要正式数据目录` | 2 | **【实测】** `data` 家族（`inspect` / `import`）不能用 `--ephemeral`。改用 `--data-dir <空目录>`（同一条拒答文案由 `data` / `cpu` / `diagnose` 等共用入口出，所以写的是「本命令」而不是某个具体命令）|
| `识别：未判定（置信度 LOW）… 版本档位：UNSUPPORTED … 结论：不可导入` | 6 | **【实测】** 内容识别不出受支持格式。看输出里的扩展名行：扩展名与内容不一致时会写「与内容未参与判定」，**不会**按扩展名硬判 |
| `输入 4291861 B 超出解析内存预算 1024 B（JPA-07-004 §16.1）` | 10 | **【实测】** `--memory-limit` 给小了。这个门槛是「小于输入大小即在写入前拒绝」，拒绝发生在写入前，所以不会留下半个数据集 |
| 同一文件导入两次，`raw/` 没多一份 | 0 | **【实测】** 输出会写 `去重：内容指纹已存在，复用既有副本`。这是内容寻址复用，不是导入失败；两次拿到的是**不同的数据集 ID** |
| 想往既有数据集追加并推进版本 | — | `jpa data import <文件> --dataset <数据集 ID>`；缺省是新建数据集 |
| 单个数据集大到被拒 | 10 | 【规范口径】默认 `storage.max_dataset_mb = 20480` |

## 6. 分析结果「看起来不对」，但其实正常

这一节全部是**设计边界**，按故障修只会改坏结论。

- **GC 指标里出现 `Unknown` 分臂**：原始日志的 collector 字段没能归族的那部分事件，
  数字只在该臂内自洽。跨收集器指标**永不合并**——Serial / Parallel / G1 / ZGC 的
  词汇差异会让合并结果无意义。
- **退出码 17 (PARTIAL_SUCCESS)**：例如 GC 日志里有解析不了的行、线程快照只有一份。
  完整口径在 `--json` 的 `caveats` 或报告文件的免责声明段。
- **`jpa thread deadlock` 只给 `CANDIDATE`，不给「死锁确认」**：单次 Thread Dump 只有
  瞬时等待环，天花板就是候选。要更强结论需要多份快照（`--second-file`）＋ JFR 锁事件。
- **`RUNNABLE` 不等于正在消耗 CPU**：线程状态是 JVM 报告的语义，与 CPU 占用是两回事。
- **`jpa anomaly baseline` 看板是空的**：空看板 ≠ 一切正常，而是**没有可比基线**。
  同理 `detect` 被 `NOT_COMPARABLE` 硬门拦下时返回的是 `Ok`（一个可审计的判定），
  但**退出码非零**——「没报异常」与「无法判定」必须区分。
- **`jpa batch run` 汇总把 17 计入「失败」**：这是计数口径。上面那个 skill 步骤实际
  出了 1 条发现与 1 条证据引用。逐条真实结果走 `--json`。
- **报告里的时间是 `N/A` 或窗口两端为 `None`**：说明没给 `--window-start` / `--window-end`。
  跨窗口的指标分母由窗口定义，**不可直接比较**。

## 7. 在线监控与诊断被拦

| 现象 | 退出码 | 成因与处置 |
|---|---|---|
| `准入：被安全闸门拦下，未下发任何诊断动作`、`判红要素：PERMISSION_CHECK` | 7 | **【实测】** 高影响诊断没加 `--approve`。默认拒绝是设计：`security.heap_dump_requires_approval = true`、`method_trace_requires_approval = true`。加 `--approve` 表示你确实获得了授权，**不要**把它当开关习惯性带上 |
| `jvm describe 999999` 报未命中 | 4 | **【实测】** PID 不在枚举结果里。先 `jpa jvm list`；多路枚举分歧时不会静默择一 |
| 目标 JVM 连不上、attach 失败 | 5 | 【规范口径】默认 `jvm_connection.connect_timeout_secs = 10`、`allow_attach = true`。跨用户 / 跨容器 attach 受目标进程属主限制 |
| 第二个在线任务被拒 | 9 | 【规范口径】`security.max_online_concurrent = 1`，同一时刻只放行一个在线操作 |
| JDK 8 上采不到 JFR | 6 | 【实测（POC 面）】JFR 是 JDK 11+ 才默认有的通道，JDK 8 臂的「三件套」实际只有两件，不是工具缺陷 |

被拦下的动作**会留下审计记录**，输出里会给「审计引用 ID」，它与
`audit.jsonl` 里那条记录的 `event_id` 逐字相等（本轮验证成立）：

```bash
jpa diagnose thread-dump <pid>          # 被拒，末行打印「审计引用 ID：<uuid>」
grep "<那个 uuid>" ~/.jpa/audit.jsonl    # 回查判定细节
```

**回查时的一个坑**：审计行的 `exit_code` 字段记的是**判定域标签**（本例
`POLICY_DENIED`），与进程退出码 7（`PERMISSION_DENIED`）不同名。按 `event_id`
对齐，不要按这个字段过滤进程退出码。

## 8. 升级与回滚

- **schema 是单向的**：本轮 `user_version` 2 → 3，迁移标 `forward_only = true`。
  升级后**不要**用旧版本二进制打开新库，也不要用 2.0.0 的库文件回落到 0.5.0。
- **应用内「恢复」不等于回到备份点**：`BackupStore::restore` 的真实语义是
  **UPSERT 并回**——把备份集内容并回当前库，**不删除**备份点之后新增的行。要真正
  回到备份点只有离线整库替换，见 `docs/release/ROLLBACK.md` 第 3 节。
- **任务历史不在备份对象里**：`tasks.sqlite3` 不属于 JPA-07-005 §16.1 的七类备份对象
  （入口文档 **D-344** 登记的边界）。整库替换后「任务历史比数据集新」是预期结果，
  不是备份失败。
- 二进制回滚与数据库回滚是**两件事**，只换程序不换库，得到的是旧程序读新库。

## 9. 采集侧的坑（比解析更容易出错）

- **`jcmd <pid> Thread.print` 不输出 `Locked ownable synchronizers` 段**（POC-11 实测：
  同一进程 5 份 dump 全为 0 条，而 `jstack -l` 给出 13 / 16 条）。用错命令**不报错**，
  只让锁持有者这一维恒为空。要么 `jstack -l`，要么走 JFR 锁事件。
- **线程头行不一定带 `#N` 序号**：VM / 原生线程（如 `"VM Thread" ... runnable`）
  没有 `java.lang.Thread.State` 行。这类必须归为「非 Java 线程」，不能混进状态统计，
  也不能因为没有 `#` 就整条丢弃。
- **ZGC 的 STW 时长只在相位行**：汇总行（`GC(n) ... 256M(100%)->46M(18%)`）不带毫秒，
  一个周期有多段相位需求和。若指标里 ZGC 的 pause 恒空，先怀疑采集格式而不是没有停顿。
- **JDK 8 的传统 GC 日志是另一套格式**：单位 K、双时间戳、带 `[Times: user= sys= real=]`。
  观测跨度要取「纯数字.数字」那段，取错会让跨度恒为 0。
- **收集器名不能只看 `Using ` 开头**：ZGC 日志里的
  `[gc,init] Using legacy single-generation mode` 会被误当成收集器名，真正的声明行是
  `[gc] Using The Z Garbage Collector`。

## 10. 这些不是故障

如果你遇到的是下面六条之一，那是 **2.0.0 的已知限制**，不是环境坏了，
也没有本地绕法（详见 `RELEASE-NOTES-2.0.0.md` 第 4 节）：

1. 没有 Developer ID 签名与公证（R-85）；
2. Windows / Linux 未经真机验证（R-84）；
3. 没有自然语言意图入口（O3 / D-314）；
4. 根因推荐精度未达继承（R-82，四项指标判红，输出应作候选清单用）；
5. Desktop 12 页没有帧率 / 内存基线，也无人工点击与可访问性验收（R-86）；
6. 提示注入防护不可证全（R-87，Agent 链处理不可信输入须保留人工审批）。

排查不动时，把这三样一起带上，能直接定位到判定层：`jpa version` 的输出、
出错命令的 `--json` 结果、`<data-dir>/audit.jsonl` 对应 `event_id` 的那一行。
