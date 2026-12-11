# JPA-ADR-003：JVM 实例身份与能力模型

- **状态**：ACCEPTED（待用户复核）
- **日期**：2026-11-29
- **决策者**：运行时/环境识别方向（首轮 PoC 执行人）
- **依据 PoC**：POC-02（结论 **PASS_WITH_LIMITATIONS**），报告 `poc/reports/POC-02-实验报告.md`，原始证据 `poc/reports/data/POC-02-*`（14 个文件）
- **关联**：JPA-09-004 §5；JPA-02-002 §7.5、§7.6、§8.3、§21.1、§21.2；JPA-02-011 §5（时间戳精度/钟域/可比较性）；JPA-ADR-001（执行模型，CPU 容量口径依赖本决策）；JPA-ADR-000（MVP 口径）
- **要素完整性**：按 JPA-09-004 §23.1 九要素记录（背景 / 待解决问题 / 可选方案 / 实验结果 / 最终选择 / 选择理由 / 负面影响 / 替代路径 / 决策状态）

## 1. 决策背景

JPA 的绝大多数分析域（线程、锁、内存、GC、JFR、Heap Dump 关联）都以「某一个 JVM 实例」为主体。诊断工具天然运行在如下的现实里：

1. **PID 会被内核复用**。一个在 t0 观测到的 PID，在 t1 可能已经属于另一个进程。JPA-02-002 §7.5 明令禁止用 PID 作身份，§7.6 要求验证 PID 复用不导致身份复用。
2. **同主机可能同时运行多个 JVM**，甚至同版本、同命令行、同工作目录（POC-02 三实例场景）。
3. **容器内外 PID 会重复**（PID namespace），跨主机的 PID 更会重复。
4. **诊断能力不是布尔量**：attach 可被目标用 `-XX:+DisableAttachMechanism` 关闭；JMX 可能未开；容器 CPU 配额可能读不到；厂商信息可能在 `release` 文件里缺失。把它们统一写成 `bool` 会把「拿不到」伪装成「不支持」，直接导致 UI 误报与功能误关。

POC-02 的任务（JPA-09-004 §5）就是用真实进程验证：身份模型是否足以支撑上述现实，能力档案是否足以承载不确定性。本决策一旦确立，将被 `parser-*`、`analysis`、`application` DTO 与 Desktop/CLI 双入口共同引用，属于核心数据模型决策，必须留 ADR。

## 2. 待解决问题

| 编号 | 问题 | 判定口径 |
|---|---|---|
| Q1 | 用什么字段组合唯一且稳定地标识一个 JVM 实例 | 构造同 PID 碰撞后完整键能否区分（§5.5 第 1 条） |
| Q2 | 「进程启动时刻」这一分量需要多高的精度才够用 | 同秒启动的两个实例能否区分 |
| Q3 | 启动时刻不可得（进程已退出 / attach 被禁用）时如何表态 | 是否会被误判为「同一实例」 |
| Q4 | 平台不支持的维度（PID namespace）如何在模型里留位 | 是否被默认值伪装成有效值 |
| Q5 | 能力可用性如何表达，才能满足「不支持的能力不伪装成支持」 | 7 态 + 原因 + 证据的齐备率 |
| Q6 | 发现层需要几个来源才不会漏实例 | `ps` 与 `jcmd -l` 的命中差 |
| Q7 | 单来源探测（`java_home`）的漏检率 | 文件系统扫描差集 |
| Q8 | 无权限/受限环境如何返回明确状态 | 是否给出可判别的原因分类（§5.5 第 3 条） |

## 3. 可选方案

### 3.1 身份模型

| 方案 | 描述 | 优点 | 缺点 |
|---|---|---|---|
| I1 | 仅 `pid` | 零成本 | Q1 直接失败；跨主机/容器/复用全不可靠；违反 JPA-02-002 §7.5 |
| I2 | `pid + 启动时刻（秒级）` | 常规场景够用，取自 `ps` 无额外成本 | **POC-02 实测证伪**：同秒启动的两个实例字符串完全相同（§8.1） |
| **I3** | `(host_id, pid, process_start_time{value,precision,clock_domain,uncertainty}, pid_namespace, jvm_instance_id=UUIDv7)` | 与 §8.3 一致；每个分量独立表态；缺分量时仍可判定「不可比较」而非「相等」 | 需要高精度时间来源；实现复杂度高于 I1/I2 |
| I4 | 在 JVM 内注入 agent 自报身份（attach 时写入自生成 ID） | 身份最可靠，不依赖外部观测 | 需要向目标进程注入代码；`DisableAttachMechanism` 下完全失效（B 场景 7/9 能力不可用）；有安全与合规成本 |
| I5 | 用命令行哈希 + 启动时刻作身份 | 无需 PID | 同命令行重复启动（微服务常态）必然碰撞；JVM 会重写 `args` |

### 3.2 高精度启动时刻来源

| 方案 | 平台 | 实测结果 |
|---|---|---|
| T1 `ps -o lstart` | 跨平台 | 可得，**精度 1 s**，同秒不可分 |
| **T2** `jcmd <pid> VM.uptime` → `now − uptime` | 需 attach | **可得，毫秒**；实测 `3.213 s`（A 实例，C 实例 `5.626 s`）；误差半宽 = jcmd 往返（实测 83–119 ms） |
| T3 `sysctl KERN_PROC_PID` / `proc_pidinfo` | macOS | 本轮不可用：libc 0.2.191 apple target 不导出 `kinfo_proc`，`sysctl kern.proc.pid.<pid>` 返回 `unknown oid`；需自建结构 + 手工 FFI |
| T4 读 `/proc/<pid>/stat` 第 22 字段 | Linux | 未测（无 Linux 环境）；产品侧应作为 Linux 首选 |
| T5 `jcmd <pid> VM.up_time` | 需 attach | **不存在**：`Unknown diagnostic command` |

### 3.3 能力表达

| 方案 | 描述 | 缺点 |
|---|---|---|
| C1 | `bool supported` | 无法区分「平台无此概念 / 目标禁用 / 无权限 / 探针失败」，违反 §5.5 第 4 条 |
| C2 | 三态（yes/no/unknown） | 丢失原因，无法给出「要开 attach 才能看」这类可行动提示 |
| **C3** | 7 态 `ProbeValue<T>{value,state,method,evidence,reason}`（VERIFIED/OBSERVED/INFERRED/USER_PROVIDED/UNKNOWN/UNAVAILABLE/CONFLICTED） | 字段多，序列化体积大；需要统一枚举以免各模块自造 |

## 4. 实验结果

POC-02 真实运行（macOS 26.6.2 / Apple M1 / euid 501 / Homebrew openjdk 21.0.2），归档那一次 wall 18 360 ms（UTC 2026-11-28T23:33:44Z，即 `scripts/quality-gate.sh` 第 10 步）；同代码此前还跑过多轮（07:03 / 07:12 / 07:13）：

| 检查 | 结果 | 对应问题 |
|---|---|---|
| 8 轮短命 JVM（存活期探针） | PID 25725→25741→25757→25773→25789→25811→25827→25843 全不重复；实例 ID 8/8 唯一；**8/8 轮在存活期完成身份探针** | Q1 |
| 构造同 PID 碰撞（两个存活实例，强行对齐 PID） | PID-only 键碰撞=**是**；完整指纹可区分=**是**；但归并规则给 **INDETERMINATE** | Q1 |
| 两者 `ps -o lstart` | 完全相同：`Sun Nov 29 07:34:16 2026` → 秒级**不可区分** | Q2 **关键负结果** |
| 两者 `VM.uptime` 反推的 epoch ms | `1795908856793` vs `1795908856831`（Δ=38 ms）**小于**不确定半宽 ±119 ms → 毫秒级仅可作指纹，不可排序/不可归并判定 | Q2 **关键负结果** |
| 历轮毫秒 Δ 重复性 | 0 / 1 / 4 / 5 / 38 ms，均 ≤ 半宽（83–119 ms）——「毫秒可区分」实为舍入巧合 | Q2 |
| 实测相邻启动间隔 | 610–623 ms（8 轮），7/7 对超出半宽→可判 DIFFERENT；即区分力下限≈±半宽 | Q2 |
| 三态归并规则用例 | 11 条（7 实测 + 1 同会话 + 3 构造）：DIFFERENT×9 / SAME×1（仅同会话）/ INDETERMINATE×2；跨会话永不返回 SAME | Q1/Q2 |
| 归并规则单测 | `cargo test -p poc-02-jvm-environment` → 7 passed，含 24 组笛积遍历 | Q1 |
| 存活实例的身份分量数 | A/C=5，B=4（最少 4 ≥ 3）；半宽 A=83、C=119、B=null | Q1/Q4 |
| 已退出短命实例的启动时刻 | 为空——因此本轮将「存活期探测」定为硬约束（D5） | Q3 |
| attach 被禁用的实例（B） | `VM.uptime` → `UNKNOWN / DISABLED_BY_TARGET`，**未被写成「无此概念」** | Q3 |
| 目标侧唯一 ID | HotSpot 21 `jcmd VM.unique_id` → `Unknown diagnostic command`，无现成目标侧唯一标识 | Q2 |
| PID namespace | macOS 无 `/proc` → `UNAVAILABLE / NOT_SUPPORTED_ON_PLATFORM`，字段保留 | Q4 |
| 跨用户 attach | 本轮未实测 → `UNKNOWN / OUT_OF_SCOPE`（非 PERMISSION_DENIED） | Q5 |
| 能力档案 | 3 份 × 9 项；A：V8/X1，B：V1/U1/X7，C：V8/X1；显式不可用/未知共 10 项，全带原因 | Q5 |
| 发现层来源对照 | `ps` 命中 3/3；`jcmd -l` 命中 2/3（看不到禁用 attach 的实例） | Q6 |
| JDK 发现对照 | 文件系统扫到 5 个；`java_home -V` 只列 3 个，**漏检 2 个 keg-only** | Q7 |
| 权限 | 真实 root 进程（pid=1 launchd）jcmd 失败；`read_dir /var/root` 真实 `EACCES` → 归类 `PermissionDenied` | Q8 |
| 版本识别 | 3/5 个安装 vendor=UNKNOWN（JDK 8 的 `release` 无 `IMPLEMENTOR`）——「无法可靠识别」的真实样本 | Q5 |
| 性能 | attach 首条命令 241–244 ms，后续 72–135 ms/条（三场景合计 1 200 / 624 / 1 222 ms）；attach 被禁用时快速失败 | — |

## 5. 最终选择

**采用 I3 + T2（并按平台退化）+ C3。**

### D1 实例身份（写入 `jpa-kernel`，`JVM_INSTANCE_ID` 语义）

```
JvmInstanceIdentity {
    jvm_instance_id: Uuid (v7),          // 唯一对外引用句柄
    host_id: ProbeValue<String>,         // 本机取 IOPlatformUUID；语义为「哪台机器/哪个宿主」
    pid: u32,                            // 仅作定位句柄，禁止作身份
    process_start_time: ProbeValue<Timestamp>,  // 必带 precision / clock_domain / uncertainty
    pid_namespace: ProbeValue<String>,   // Linux: ns inode；其它平台 UNAVAILABLE
}
```

- 任何持久化记录、事件、DTO 引用实例时使用 `jvm_instance_id`，**不得**把 PID 写进主键或跨时刻引用。
- 身份在实例**存活期间**建立并落盘；对已退出实例不重建身份，只允许按落盘记录回查（POC-02 §12 第 5 条：外部视角无法事后重建）。

### D2 启动时刻精度与可比较性

- 精度优先级：`/proc/<pid>/stat`(Linux，clk_tck) > `KERN_PROC_PID`/`proc_pidinfo`(macOS，µs，需自建 FFI) > `jcmd VM.uptime`(ms，需 attach) > `ps -o lstart`(s)。
- **秒级来源不得单独作为区分依据**：`lstart` 相同必须判为 `INDETERMINATE`（不可确定），禁止判为「同一实例」。可比较性判定复用 kernel `Timestamp::compare()` 的三态实现，不另立一套。
- 携带高精度来源时必须同时记录不确定度：`VM.uptime` 路线的误差半宽即 `jcmd` 往返耗时（实测 83–119 ms），因此**该值可用于「是否同一实例」的区分，不可用于毫秒级事件排序**；且只有当两个实例的启动间隔 **> ±半宽** 时，毫秒分量才参与区分（归档轮 8 轮实测间隔 610–623 ms → 7/7 可判；同秒实例 Δ=38 ms → 不可判）。
- 归并判定固定为四步（实现参考 `poc-02` 的 `decide_reuse`，正式实现入 `jpa-kernel`/`jpa-domain`）：

```
1. 同一探测会话内                      → SAME_INSTANCE
2. host_id 不同 或 pid 不同              → DIFFERENT_INSTANCE
3. pid 相同、秒级启动时刻不同            → DIFFERENT_INSTANCE
4. pid 相同、秒级相同：
     毫秒证据缺失                      → INDETERMINATE
     |Δms| > 不确定半宽                → DIFFERENT_INSTANCE
     |Δms| ≤ 不确定半宽               → INDETERMINATE（保持为两个独立实例）
禁止分支：跨会话时返回 SAME_INSTANCE（即「不确定则默认归并」）
```

### D3 能力档案

- 统一 `ProbeValue<T>` 与 7 态 `CapabilityState` + `UnavailableReason{NotSupportedOnPlatform, PermissionDenied, DisabledByTarget, ServiceNotRunning, ProbeFailed, OutOfScope}`。
- 每个 `JvmCapabilityProfile` 项必须携带 `method`（真实执行的命令/系统调用）与 `evidence`（输出片段），可复核。
- 「未探测」与「探测后不可得」是不同状态：前者 `UNKNOWN`，后者 `UNAVAILABLE + reason`。

### D4 发现层多来源

- 进程：`ps` 与 `jcmd -l` 双来源，命中差必须呈现（不是静默取并集）。
- JDK：`java_home -V`（或注册表/`PATH`）+ 已知安装根扫描 + `release` 文件解析，vendor 允许多级退路并允许 `UNKNOWN`。
- 来源之间结论不一致时输出 `CONFLICTED`，交由上层展示，不做静默择一。

### D5 实例注册时机（本轮新增）

- 身份必须在进程**存活期间**采集并落盘；采集层必须记录 `probed_while_alive` 并把它作为硬约束（POC-02 旧版因等进程退出后才回读，8/8 轮启动时间全空）。
- 对已退出进程**不得回溯重建身份**，只允许按落盘记录回查；无法回查时记录为 `INDETERMINATE` 而非新实例或旧实例。

### D6 不确定原因分类（本轮新增）

- `UnavailableReason` 必须把「本轮没测」与「平台结构性不存在」分开：`OUT_OF_SCOPE` ≠ `NOT_SUPPORTED_ON_PLATFORM` ≠ `SERVICE_NOT_RUNNING` ≠ `PERMISSION_DENIED` ≠ `DISABLED_BY_TARGET` ≠ `PROBE_FAILED`。
- 实证：跨用户 attach 本轮未实测，若写成 `PERMISSION_DENIED` 就是凭空猜权限；若写成 `NOT_SUPPORTED_ON_PLATFORM` 就违反了 macOS 实可 `runuser` 的事实。统一写 `UNKNOWN / OUT_OF_SCOPE` 并在 evidence 里写明实验边界。

## 6. 选择理由

1. **I3 是唯一在实测中通过 Q1 的方案**，且与 JPA-02-002 §8.3 完全一致；I2 被本轮数据直接证伪（同秒实例不可分），I1 被规范禁止，I4 在被禁用 attach 的目标上整体失效（B 场景实证），I5 在微服务常态下必然碰撞。
2. **精度元数据不是「锦上添花」**：如果模型里 `process_start_time` 是裸 `i64`/字符串，`lstart` 的秒级结果会被下游当成可信唯一分量，从而**静默合并**两个实例——这是最坏类型的错误（错误归因比报错更难发现）。带精度后才可以诚实表达「不可确定」。
3. **7 态 + 原因分类是 §5.5 第 4 条的唯一可满足形态**：B 场景 7 项 `UNAVAILABLE` 全部带「目标禁用 attach」这一可行动原因，用户/上层可据此给出「请去掉 DisableAttachMechanism」的提示；布尔值只能显示「不支持」。
4. **多来源是量化必需而非防御性冗余**：漏检率实测为 2/5（JDK）与 1/3（attach 视图）。
5. **成本可控**：attach 被禁用时探针在 ~70 ms 内快速失败，不阻塞；探测不引入 JNI、不注入 agent、不要求 root。

## 7. 负面影响

| 影响 | 说明 | 缓解 |
|---|---|---|
| 实现复杂度 | 身份五分量每个都要独立探测与表态，代码量与状态机分支显著多于「用 PID」 | 已在 `jpa-kernel` 用 `ProbeValue<T>` 统一，禁止各模块自造枚举 |
| 序列化体积 | POC-02 单份档案 3.8 KB（含证据文本） | 正式实现区分「紧凑传输态」与「带证据诊断态」，默认只传状态与原因码 |
| 高精度时间依赖 attach | 禁用 attach 的实例拿不到毫秒级时刻，身份强度退化到秒级+UUID | 退化必须显式记为 `UNKNOWN`，禁止用秒级值冒充实测值 |
| `VM.uptime` 反推有百毫秒级误差 | 不能用于毫秒排序 | 排序只用 JFR/事件侧时间戳（见 JPA-ADR-002） |
| 每命令独立 attach 的耗时 | 122 ms/条，实例数多时线性放大 | 正式实现复用 attach 会话，列为 P2 性能门槛 |
| host_id 语义随平台变化 | macOS=IOPlatformUUID，Linux 通常 `/etc/machine-id`，容器内需另议 | 保留 `host_id_kind` 标注来源；跨主机比较前必须校验 kind 一致 |
| 本轮环境单点 | 六维矩阵 1 MISSING + 3 PARTIAL，容器/Linux/多用户未实测 | 作为开放项登记进风险表，P2/P3 入口前复测 |

## 8. 替代路径

若后续出现下列情况，本决策的对应部分需要重开：

1. **需要在被禁用 attach 的目标上取得可靠身份** → 回到 I4（agent 注入）或 T3（`proc_pidinfo` 平台原生 FFI），届时需新增安全/合规评审。
2. **需要在无 root 情况下区分同命令行多实例** → 引入 cgroup / 会话 ID / JVM 内自报（`VM.uptime` 与 `VM.version` 组合哈希）作为附加分量。
3. **跨主机汇聚分析成为主场景** → `host_id` 必须升级为部署拓扑身份（K8s podUID + containerID），I3 的 `pid_namespace` 分量届时从「保留字段」变为「必得字段」。
4. **只做离线文件分析（无在线进程）** → 身份退化为 `provenance.file + jvm_instance_id(from JFR metadata)`，本 ADR 的 D1 中 PID 相关分量不适用，但 D3 的 7 态纪律仍然适用。

## 9. 决策状态

- **ACCEPTED（待用户复核）**：POC-02 达成 §5.5 五条通过条件（C1 PASS，C2 PASS_WITH_LIMITATIONS，C3/C4/C5 PASS），整体 **PASS_WITH_LIMITATIONS**。判定口径为「规则层确定性证据为主、五元组/精度层为辅」，因此不随机器时序波动：历轮运行（Δ ∈ {0, 1, 4, 5, 38} ms）结论一致。
- 生效范围：`jpa-kernel` 的 `JvmInstanceId` / `Timestamp` 精度口径、后续 `parser-*` 的 `Provenance` 字段、`analysis` 的实例归因、Desktop/CLI 的「能力不可用」提示。
- 未达成而遗留（不得因本 ADR ACCEPTED 而视为已解决）：容器 PID namespace 与 cgroup 限制实测、Windows/Linux 平台验证、Java 11/17/25 矩阵、不同用户属主 JVM 路径。以上已写入 `docs/reports/JPA-P0-技术风险登记表.md` 与 `docs/reports/JPA-P1-首轮交付物清单.md` 的偏差/下一轮章节。
- 复现命令（`--out` 默认由 `CARGO_MANIFEST_DIR` 推导，不依赖 CWD，故任意目录均可复跑）：
  `cargo run --release --offline --manifest-path poc/Cargo.toml -p poc-02-jvm-environment -- --rounds 8`
- 归并规则回归门禁：`cargo test --offline --manifest-path poc/Cargo.toml -p poc-02-jvm-environment` → 7 passed / 0 failed（含 24 组笛积遍历断言「跨会话永不返回 SAME_INSTANCE」）。
