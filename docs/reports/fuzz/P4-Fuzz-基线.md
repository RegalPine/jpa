# P4 Fuzz 基线（计划 §6.3，满足 JPA-09-005 §7.2 的 Fuzz 行与 JPA-09-003 §10.4）

> **一句话结论**：新增第 4 个 fuzz 目标 `parse_profile`（绑 `jpa-parser-profile`，WP-P4-001），
> 与 P3 的三目标一起走 **libFuzzer + ASan/UBSan 主路径**（proptest 降级分支仍未启用，
> 因为主路径成立）；入库语料由 54 条扩到 **76 条**（profile 目标 22 条，逐条可溯源，
> 见 `fuzz/corpus/README.txt`）。基线轮四目标各 **实跑 132~133 s（时限触发退出）**，
> `unrecognized flag` 命中全为 **0**，跑前跑后 `fuzz/artifacts/` 集合差集为 **空**
> ⇒ **本轮零新崩溃、零回归用例需要转写**。零崩溃不等于预言机空转：§5 用一次
> **受控注入的 panic** 反证了「`drive` 里崩 = libFuzzer 一定判红」这条链路是活的。
> 另外两处脚本级缺陷（§3.3）在本轮被抓出并修掉，其中一条会让种子体积被报成 2 倍。

## 0. 结论速览

| 项 | 结果 | 证据 |
|---|---|---|
| 前置核实 | `cargo-fuzz 0.13.1` + `rustc 1.97.0-nightly (cb40c25f6 2026-05-04)` 可用 ⇒ 走主路径，**不降级 proptest** | `cargo +nightly fuzz --version` / `rustc +nightly --version` |
| fuzz 构建 | `cargo +nightly fuzz build` 退出码 **0**，产物四个：`fuzz/target/aarch64-apple-darwin/release/parse_{jfr,gc_log,thread_dump,profile}` | 本文 §1 |
| 第 4 目标 | `fuzz/fuzz_targets/parse_profile.rs`（两臂：未声明 / 三项声明全开） | 该文件 + `fuzz/Cargo.toml` 的第 4 个 `[[bin]]` 与 `jpa-parser-profile` 依赖 |
| 入库语料 | **76 条种子 / 1 788 492 B**（jfr 18、gc_log 18、thread_dump 18、**profile 22**），单条 ≤ 65 536 B | `fuzz/corpus/`（`README.txt` 为逐条溯源表）+ 生成器 `fuzz/seed-corpus.sh` |
| 基线实跑 | 四目标各 **132~133 s**（`-max_total_time=130` 触发），执行数 **1 299 / 2 819 / 18 760 / 11 076**，**新增崩溃 0 个** | 会话 `fuzz/sessions/20261202-131458/`（本文 §4 逐目标引用 DONE 行） |
| 反证（预言机有效性） | 往 `jpa_fuzz::drive` 注入一条越界索引 panic ⇒ `rc=1`、`ERROR: libFuzzer: deadly signal`、现场落盘 `crash-e2705dd0…`（31 B，逐字节等于探针输入） | 本文 §5（实验后已全部回滚） |
| 加长复跑 | `parse_profile` 再跑 **241 s**（`-seed=20261202` 生效，`INFO: Seed: 20261202`）：**23 848 runs、零崩溃、cov 1483** 与 130 s 轮持平 ⇒ 覆盖率已饱和 | 会话 `fuzz/sessions/20261202-133119-deep2/`（本文 §6） |
| 门禁 | `20-fuzz-smoke` 的 `FUZZ_TARGETS` 由三目标改为四目标，判定逻辑未改（函数本身按变量遍历） | `scripts/quality-gate.sh`（`FUZZ_TARGETS=` 与步骤注释） |
| 转写回归用例 | **本轮 0 条**（无新崩溃）；P3 的 14 条仍在原位 | `crates/parser-*/tests/fuzz_regressions.rs` |

## 1. 前置核实（决定走哪条路径，不预先假定）

| 项 | 实测值 | 来源 |
|---|---|---|
| `cargo-fuzz` | 0.13.1 | `cargo +nightly fuzz --version` |
| nightly 工具链 | `rustc 1.97.0-nightly (cb40c25f6 2026-05-04)` | `rustc +nightly --version` |
| `libfuzzer-sys` | 0.4.13 | `fuzz/Cargo.lock` |
| `arbitrary` | 1.5.0 | `fuzz/Cargo.lock` |
| 全程离线 | 是（`CARGO_NET_OFFLINE=true`；新依赖是 workspace 内 path 依赖，无需网络） | `cargo +nightly fuzz build` 退出 0 |
| fuzz workspace 隔离 | `fuzz/Cargo.toml` 的 `[workspace] members = ["."]`，根 `Cargo.toml` 已 `exclude` ⇒ 不进主 workspace 的用例计数 | `fuzz/Cargo.toml` 头注释 |

构建顺带把 `fuzz/Cargo.lock` 里四个解析 crate 的版本从 `0.3.0` 对齐到 `0.5.0` 并新增
`jpa-parser-profile v0.5.0`——该锁文件是**入库交付物**（`.gitignore` 里用
`!fuzz/Cargo.lock` 显式撤销排除），所以它必须随本轮一起提交，否则下一轮的
libfuzzer-sys/arbitrary 组合就不是同一套。

## 2. 第 4 目标的形状与被测面

目标体只有三段（与现有三目标同构，`jpa_fuzz::drive` 的三段协议不变）：

```rust
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    jpa_fuzz::drive(&jpa_parser_profile::ProfileParser::new(), data);
    let declared = ProfileParser::new()
        .with_thread_prefix(true)
        .with_profile_type(DeclaredProfileType::Cpu)
        .with_weight_unit(DeclaredWeightUnit::Samples);
    jpa_fuzz::drive(&declared, data);
});
```

**为什么比前三个目标多一臂**：`ProfileParser` 的行为受调用方声明影响——未声明
`thread_prefix` 时首段留在栈里并把线程归属记成 `UNDECIDED`，声明后首段被剥出栈。
这是 P4 里唯一「同一份字节会走两条不同代码路径」的解析器。只 fuzz 默认档等于把
**「声明 × 畸形」的组合面**整个放过，而 async-profiler `-t` 产物恰恰是用户真会拿去
声明的那一类。多一臂的代价是 `exec/s` 约等于减半——本轮实测 84（仍远高于另两个
需要扫整个 chunk 的目标），可接受，且这属于**加大被测面**而非缩小（P3 基线 §10
「一律修 parser、不缩小目标」的同一纪律）。

`drive` 的三段（`detect → validate → parse(lenient)` → `parse(strict)`）逐字复用
P3 那份，没有为本目标另开预言机口径：本基线抓的是**崩溃类**缺陷
（panic / UB / OOM / 超时），语义正确性由 golden 与 `crates/*/tests/` 负责。

## 3. 语料

### 3.1 数量与构成

| 目标 | 种子数 | 字节 | 最大单条 | 来源构成 |
|---|---|---|---|---|
| `parse_jfr` | 18 | 856 163 | 65 536 | GD-001/GD-S02/GD-S05 真实录制 + P2 C-01~C-14 损坏负例 |
| `parse_gc_log` | 18 | 571 445 | 65 536 | GD-S01/03/06/07/09 + GD-002 + GD-V1~V6 两代六收集器 |
| `parse_thread_dump` | 18 | 210 474 | 18 048 | GD-S03/S06/S07 的 jcmd 与 jstack -l 双通道 + 按行改写件 |
| **`parse_profile`** | **22** | **150 410** | **65 536** | GD-P12/GD-P13 真实 collapsed + POC-05 hc-01~hc-05 + 构造边界件 |
| 合计 | **76** | **1 788 492** | — | 逐条来源与 sha256/16 见 `fuzz/corpus/README.txt` |

`parse_profile` 22 条按畸形类别分：

| 类别 | 种子 | 钉住的分支 |
|---|---|---|
| 真实样本（正例基线） | 01 GD-P12 全文、02 GD-P13 全文、19 GD-P12×2 | 深栈/递归/native/inline/截断混排；重复行的计数累加 |
| POC-05 hand-crafted | 03~07（hc-01 inline+native、hc-02 截断不可走、hc-03 线程名前缀、hc-04 畸形集、hc-05 wall） | 帧形态证据标注；声明臂靶子 |
| 权重取值边界 | 08 | `1e999` / `-5` / `inf` / `NaN` / `--3` / `+5` / 超 u64 / 0 / 极小浮点（§18.4 的拒绝面） |
| 长度与深度上界 | 09（1201 帧单行）、10（多条深栈截到 64 KiB）、11（整份输入就是一行且不完结） | 帧链累加、行缓冲、截断落点半截帧名 |
| 截断 | 12（GD-P12 前 40 B 不落行界） | 帧链与权重列同时被截 |
| 非本格式字节 | 13（JFR 头 4 KiB） | 非法 UTF-8 + 裸控制字符 + 无分号无权重 |
| 行尾与列间空白 | 14（CRLF）、15（制表符分隔列） | `\r` 残留在权重列尾、空白切分不是单格 |
| 编码边界 | 16（UTF-8 BOM 前缀）、17（合法 é / 孤立续字节 E9 / FF FE） | 字符边界与 lossy 转换 |
| 认领判定负例 | 18（60 行普通文本 + 1 行合法栈） | 结构证据不足即不认领 + 逐行记账 |
| 零宽与缺失列 | 20（权重列剥空）、21（全分号 / 空格段 / 裸制表符数字） | 空段、空权重 |

一条必须写清的事实：libFuzzer 在 `INITED` 时把 22 条按**特征集**合并成了 **21** 条
（日志 `INFO: seed corpus: files: 21 … total: 150410b`）。即有一条种子在初始覆盖上
与另一条等价（字节仍然互不相同，`seed-corpus.sh` 的目标内去重检查只禁逐字节重复）。
所以「22 条」这个数的含义是 **22 种被刻意构造的输入形态**，不是 22 条各自打开了新分支
——报告覆盖率时按 21 起算才不会夸大。

### 3.2 生成纪律（未改）

`fuzz/seed-corpus.sh` 仍是语料的唯一出处：幂等（先清空再重建）、每条走
`need/put/register` 三件套（来源缺失硬失败、尺寸越界硬失败、逐条记 sha）、
结尾做**目标内逐字节重复检查**。本轮该检查一次通过（76 条无重复）。

### 3.3 本轮抓出并修掉的两个脚本缺陷

| # | 现象 | 根因 | 处置 |
|---|---|---|---|
| 1 | `seed-corpus: 已生成 76 个种子（3 576 984 字节）` —— 是真实体积的 2 倍 | 汇总用 `find … -exec wc -c {} + \| awk '{s+=$1}'`，而 `wc -c` 多文件时**额外打一行 `total`**，连它一起加就翻倍 | 改为 `awk '$2 != "total" { s += $1 }'`；现报 **1 788 492 B**（与逐目标相加一致）。**P3 报告里写的 1 638 082 B 是真值**（当前三目标语料重算恰好等于它），所以受影响的一直只是脚本 stdout 那一句，P3 报告无需更正 |
| 2 | 把注释行插在 `printf … \` 的续行之中 | 第一次修 #1 时按行号插入，没注意上一行以 `\` 结尾——注释会被当成 printf 的额外实参 | 已把该注释移到 `printf` 块之前，并 `bash -n` 复验 |

第 2 条是本轮改脚本过程中**自己引入又当场收回**的，写在这里是为了让「门禁脚本的改动
也要过语法与幂等自检」这条纪律有出处，而不是遮掩。

## 4. 基线实跑（门槛：每目标 ≥120 s，沿用 P3 §10）

统一命令（与 `scripts/quality-gate.sh` 的 `run_fuzz_smoke` 完全同一套 flag）：

```
cargo +nightly fuzz run <target> fuzz/sessions/20261202-131458/<target> -- \
  -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time=130
```

语料**先复制到会话目录再喂**，`fuzz/corpus/` 全程不被 libFuzzer 回写。

| 目标 | 退出方式 | INITED cov | 末行（DONE） | 实跑 |
|---|---|---|---|---|
| `parse_jfr` | `Done 1299 runs in 131 second(s)` = 时限触发 | 18 条种子 → cov 1723 | `cov: 1850 ft: 3171 corp: 107/4293Kb lim: 65536 exec/s: 9 rss: 459Mb` | 133 s ✓ |
| `parse_gc_log` | `Done 2819 runs in 131 second(s)` | 18 → 2286 | `cov: 2766 ft: 12548 corp: 649/22Mb lim: 65536 exec/s: 21 rss: 721Mb` | 132 s ✓ |
| `parse_thread_dump` | `Done 18760 runs in 131 second(s)` | 18 → 2453 | `cov: 3282 ft: 13345 corp: 1065/9645Kb lim: 18048 exec/s: 143 rss: 541Mb` | 132 s ✓ |
| **`parse_profile`** | `Done 11076 runs in 131 second(s)` | 22 → 1414 | `cov: 1478 ft: 5291 corp: 386/3511Kb lim: 65536 exec/s: 84 rss: 681Mb` | 132 s ✓ |

四道自检逐个都做了（P3 §3.1 那次的教训）：

| 自检 | 结果 |
|---|---|
| 时限 flag 真被识别 | 四份日志 `grep -c 'unrecognized flag'` **均为 0** |
| 退出原因是时限而非崩溃 | 四份日志都有 `Done … in 131 second(s)`；`deadly signal / panicked / AddressSanitizer` 命中数 **0** |
| 不只信退出码 | 跑前跑后各取一次 `find fuzz/artifacts -type f`：都是 5 个（P3 遗留历史现场），**差集为空** |
| 实跑秒数 ≥ 请求秒数 | 133 / 132 / 132 / 132 s ≥ 130 s（`date +%s` 差量测得） |

`parse_thread_dump` 的 `lim: 18048` 不是把上限调小了：libFuzzer 的 `lim` 是**当前生效
的最大输入尺寸**，它按语料里最大种子（该目标 18 048 B）起步且本轮没长出更大的输入。
这是 inherited 观察项，记在 §7。

## 5. 反证：零崩溃不等于预言机空转

「四个目标都零崩溃」有两种可能：解析器真的稳，或者**这一步根本抓不到东西**。
本轮用一次受控注入把第二种可能排除掉——**不改产品代码**，只在
`fuzz/src/lib.rs::drive()` 开头临时插一段：

```rust
if data.starts_with(b"ORACLE-PROBE") {
    let v: Vec<u8> = Vec::new();
    let i = data.len();            // 运行时下标，绕过编译期 const 检查
    let _ = std::hint::black_box(v[i]);
}
```

拿一个 31 字节的探针输入（`ORACLE-PROBE-above-should-panic`）跑
`cargo +nightly fuzz run parse_profile <只含该探针的语料> -- -runs=100 -max_len=64`：

| 观测点 | 实测 |
|---|---|
| 退出码 | **1**（不是 0） |
| panic 定位 | `thread '<unnamed>' panicked at src/lib.rs:28:39: index out of bounds: the len is 0 but the index is 31` |
| libFuzzer 判定 | `==86901== ERROR: libFuzzer: deadly signal` + `SUMMARY: libFuzzer: deadly signal` |
| 现场落盘 | `fuzz/artifacts/parse_profile/crash-e2705dd0335ec58f2c3a87f650de8eb2e56578ac`（31 B，日志里的 hexdump 与探针逐字节相同） |
| 语料读取 | `INFO: seed corpus: files: 1 min: 31b max: 31b total: 31b` ⇒ 目标确实收到了输入 |

⇒ 结论：**Rust panic 会被 libFuzzer 当作 deadly signal 抓到，`drive` 的三段确实被执行，
崩溃现场会进 `fuzz/artifacts/`**。因此 §4 的「零新增现场」是有意义的负结果。
实验后已回滚（`fuzz/src/lib.rs` 与 HEAD 逐字节相同，`git status` 干净），并删掉了
探针语料与 `fuzz/artifacts/parse_profile/` 整个目录，历史 5 个现场不受影响。

**这个反证证明不了什么**：它只证明「崩溃能被检出」，不证明「本轮 132 s 的探索强度
足以发现解析器里所有可崩路径」。后者由 §6 的加长复跑补一部分，剩下的记在 §7。

## 6. `parse_profile` 加长复跑（把「零崩溃」的分量压一点水分出来）

| 轮次 | 时长 | 随机种子 | 执行数 | 末行 cov | 崩溃 | flag 自检 |
|---|---|---|---|---|---|---|
| 基线轮（§4） | 131 s | `Seed: 3508631860`（时间） | 11 076 | 1478 / ft 5291 / corp 386·3511Kb | 0 | `unrecognized` 0 |
| 加长轮 A | 301 s | `Seed: 3760497642` | 27 187 | **1483** / ft 5321 / corp 404·3181Kb | 0 | **`unrecognized` 1**（见下） |
| 加长轮 B | 241 s | **`Seed: 20261202`（`-seed` 显式生效）** | 23 848 | **1483** / ft 5322 / corp 404·3123Kb | 0 | `unrecognized` 0 |

两点必须写清：

1. **加长轮 A 的 `-rng_seed=20261202` 是一个不存在的 flag**（libFuzzer 的是 `-seed`），
   它只打了一行 `WARNING: unrecognized flag '-rng_seed=…'` 就照跑。也就是说 A 轮实际是
   「另一个随机种子下的 301 s」，**不是**「指定种子可复现」。这条被 `grep unrecognized`
   的自检抓到（P3 §3.1 登记过同一族坑，本轮又踩了一次，说明自检不能只写在门禁里、
   手工跑也要做）。B 轮用 `-seed=20261202` 重做，日志 `INFO: Seed: 20261202` 证实生效，
   所以**可复现锚点是 B 轮**：同命令同语料同 `-seed` 应得到同一批输入。
2. **cov 从 1478 涨到 1483 后就不再动**（A、B 两轮时长几乎翻倍、执行数 ×2 与 ×2.2，
   新覆盖只 +5 个 PC）⇒ `parse_profile` 在这个探索预算下已经**接近饱和**，继续加时长的
   边际收益低。这不是「已充分 fuzz」的证据，只是「同一套 mutation 策略下再跑不出新分支」。

## 7. 覆盖率解读与不外推声明

| 声明 | 依据 |
|---|---|
| 四目标各**有可复现基线**（cov/ft/corp 三数已锚定） | §4 的 DONE 行 + §6 的两轮复跑 |
| **不能**说「JFR 解码已充分 fuzz」 | `parse_jfr` 131 s 只跑 1 299 次（`exec/s 9`），瓶颈是 64 KiB 顶满后每次都要扫整个 chunk；P3 §8.2 已登记，本轮未改口径 |
| **不能**说「Thread Dump 的超长输入已覆盖」 | §4 注：`lim` 停在 18 048 B，本轮没长出更大输入 |
| 与 P3 的 cov 数字**不可直接比较** | 一是 fuzz 本身跨构建不确定，二是 P4 改了 `crates/parser-core/src/ir.rs`（`ProfileSamplePayload` 加两个 `Option` 字段）并把四个解析 crate 从 0.3.0 抬到 0.5.0；本轮重跑三目标的目的是**回归**（不新增崩溃），不是覆盖率增长 |

§10.4 列的六个重点面，本轮覆盖四个：

| JPA-09-003 §10.4 条目 | 本轮 | 归属 |
|---|---|---|
| JFR Parser | ✓ `parse_jfr` | P3 起 |
| GC Log Parser | ✓ `parse_gc_log` | P3 起 |
| Thread Dump Parser | ✓ `parse_thread_dump` | P3 起 |
| Profile Parser | ✓ **`parse_profile`（本轮新增）** | P4 WP-P4-001 |
| HPROF Parser | ✗ 解析器尚不存在 | 属 P5/P6（内存分析） |
| 外部数据解码 | ✗ 未进门禁 | 属 P5（OTLP/Trace） |

⇒ JPA-09-005 §7.2 的 Fuzz 行「**全部 Parser** 覆盖损坏/截断/畸形输入」在 P4 末的准确表述是：
**已存在的四个 Parser 全部有 fuzz 目标，且每个目标的种子都含损坏/截断/畸形三类**；
剩余两项是「被测物还没写」，不是「写了没 fuzz」。此口径须原样抄进
`docs/reports/JPA-P4-首轮交付物清单.md`，不得写成「§10.4 已闭合」。

## 8. 门禁接入

`scripts/quality-gate.sh` 只改了一处常量与相应注释：

```
FUZZ_TARGETS="parse_jfr parse_gc_log parse_thread_dump parse_profile"
```

`run_fuzz_smoke()` 本身按 `$FUZZ_TARGETS` 遍历，无需改动——包括它的四条判定
（构建失败 / 新崩溃 / `unrecognized flag` / 实跑秒数不足）与「跑前跑后 artifacts 差集」。
默认轮仍不跑（需显式 `--fuzz`），不跑时留 `20-fuzz-smoke=SKIPPED(需 --fuzz)`。

**注意本轮改的是 P3 报过的数字口径**：脚本内所有「三目标」字样已改为「四目标」，
`docs/reports/fuzz/P3-Fuzz-基线.md` 保持原样（它描述的是 P3 那一轮的事实，不是当前状态）。

## 9. 残留观察项（登记给下一轮）

1. **HPROF / 外部数据解码两个 §10.4 条目仍未 fuzz**（被测物未实现）；P5/P6 建解析器时
   必须同轮加目标，不要留到「补 fuzz」——P3→P4 之间这条欠账隔了一整个阶段才还。
2. **`parse_profile` 的两臂使 exec/s 减半**：若下一轮要把声明臂单独看覆盖率，
   应拆成 `parse_profile` / `parse_profile_declared` 两个目标而不是继续叠在两臂里
   （叠着的好处是同一输入自动比较两臂，代价是分不清哪一臂贡献了新覆盖）。
3. **`thread_dump` 的 `lim` 停在 18 048 B**：该目标语料里没有 18 KB 以上的种子，
   下一轮若要覆盖「超长 dump」需显式加一条 32 KB+ 的种子（当前 `MAX_LEN` 允许）。
4. **`-max_total_time` 与 `-seed` 之外的可复现旋钮**（`-runs`、`-dict`）本轮未系统化；
   P3 §8.2 提的「分档重跑」仍未做。
5. **本轮曾直接在 `fuzz/corpus/parse_profile` 上跑过一次 `-runs=0`**（做 sanity check 时
   忘了走会话目录）。已核实无副作用：22 个文件齐在、重跑 `seed-corpus.sh` 后内容与
   `README.txt` 的 sha 一致、`git status` 对三个 P3 目标语料无差异。但这是**纪律违规**，
   门禁脚本本身是对的（先 `cp -R` 再喂），下次手工跑也必须照做——libFuzzer 的
   `-runs=0` 会做语料合并/精简，有权改写传入目录。
