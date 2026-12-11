# POC-17 构造面反证（门禁 `31b-poc-17-selftest` 的完整表 + 集成面反证）

> 本件是 `POC-17-实验报告.md` §8 末尾「完整表见 `poc/reports/POC-17-构造面反证.md`」的落盘处。
> 它回答的不是「十一场景跑得怎么样」，而是**这套判定凭什么不是空跑**：每条反证都含
> 「把被测面改坏 ⇒ 该条必须翻红」的那一半，缺这一半的断言只是好天气测试。
> 纪律出处：**PD-25**（文档写的分支数必须与代码一致）、**PD-90**（每条「不得/必须」
> 都要有对应违反即判红的用例）、**PD-94**（反证纪律必须覆盖取证工具本身）。

## 0. 同源关系（本件的数字不是手抄的）

| 项 | 值 |
|---|---|
| 表的本体 | 由 `poc-17-diagnosis selftest --console <path>` 现跑生成，`selftest::render()` 是唯一出处（`poc/poc-17-diagnosis/src/selftest.rs:418`） |
| 门禁落点 | `scripts/quality-gate.sh:1154-1156`：`run_step_c "31b-poc-17-selftest" "构造面反证" cargo run --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- selftest --console "$ROOT/$RUN_DIR/POC-17-selftest.txt"`（同批相邻两步：`:1153` 的 `31-poc-17` 探针串是 `checksum=`、`:1157` 的 `32-diagnosis-eval` 是 `评测面成立`） |
| 本轮归档 | `docs/reports/evidence/20261205T163616Z/POC-17-selftest.txt`（2 235 B），与同目录 `31b-poc-17-selftest.log` 的表体逐字节相同 |
| 探针串 | `构造面反证` 只出现在表头一行（`selftest.rs:420`），门禁据此判步——**若 render 改了措辞，门禁步会直接判红**而不是静默通过 |
| 不读盘 | 十条用例全部吃合成 `Observation` / 内存真值行，**零 `fixtures/` 读取**（⇒ 无 JDK、无采集件的 CI 也能跑，这是它与 `31`/`32` 的分工线） |

## 1. 十条反证表（逐字取自本轮 `31b` 归档输出）

## POC-17 构造面反证表（不读夹具）

| # | 用例 | 断言 | 结果 | 详情 |
|---|---|---|---|---|
| 1 | `injector_branch_count_matches_scenario_count` | FaultApp.java 的 case 分支数 == 场景数 == 11，且分支名逐字 == source_line | PASS | case 分支 11 / 注入方法 18 / 场景 11 / 名字一致 true |
| 2 | `the_detector_actually_fires` | 越界必命中且命中由阈值决定（阈值放宽十倍必须全哑） | PASS | 命中 4 类；放宽阈值后命中 0 类 |
| 3 | `a_negative_control_yields_no_conclusion` | S11 健康负载下既不产异常也不排根因（R-75 主证据） | PASS | 异常 0 条 / 根因 0 个 / 负样本 1 条 |
| 4 | `not_comparable_blocks_a_latency_verdict` | 同一份 p99 数据，可比时出延迟异常、不可比时必须不出 | PASS | 可比命中 true / 不可比命中 false |
| 5 | `a_missing_artifact_is_not_run_not_clean` | 空盘 → 全批 NOT_RUN + 计数全零 + 判定不是 PASS | PASS | 场景 11 / 判定 PASS(CONDITIONAL)(11) |
| 6 | `every_threshold_has_a_written_provenance` | 八个阈值逐个带规范节号出处，且清单与 Thresholds 字段名严格同序 | PASS | 登记 8 条，同序 true，全部含节号 true |
| 7 | `breaking_a_truth_row_flips_a_metric` | 改真值 → 漏检集双向变向（指标真的吃真值表）且冻结指纹逐字不变 | PASS | S02 原表漏检 2 项 / 改后 0 项；S11 原表 0 / 改后 1；checksum 4355ede99ac7f43f |
| 8 | `ranking_ties_break_deterministically` | 两次运行逐元素相同；等强度段内按 kind 名字典序（全序 + 确定 tie-break，不是 push 序） | PASS | 命中 3 条：LATENCY_DEGRADATION<SAFEPOINT_STALL<THREAD_BLOCKAGE |
| 9 | `the_conclusion_lexicon_matches_the_normative_source` | 结论态六名逐字 = JPA-04-012 §16.2，且不复制 JPA-09-005 的 UNKNOWN/REJECTED | PASS | CONFIRMED,STRONGLY_SUPPORTED,PROBABLE,POSSIBLE,INCONCLUSIVE,UNDETERMINED |
| 10 | `coverage_is_never_folded_into_confidence` | 覆盖不同 → 档位不同；任何档位都不越过 CONFIRMED（原型臂无验证计划）；可比较性不改结论态而是单独成列 | PASS | 满覆盖 70 / 半覆盖 55 / 不可比 70 |

POC-17 SELFTEST PASS（10 项 / 失败 0 项）


## 2. 逐条落点：每条的「改坏必须翻红」是哪一半

| # | 用例（`selftest.rs` 锚点） | 正面对 | **反面对（改坏即红）** | 挡住的具体假绿 |
|---|---|---|---|---|
| 1 | `injector_branch_count_matches_scenario_count`（`:61`） | case 分支 11 == 场景 11，且**名字逐个** == `source_line` | 数个数只按行首 `case "` 计数（`:83`），删任一分支即不等；名字不等序也红 | P6 **PD-25** 原形：文档写 6 种 mode、代码 7 个分支，按 6 建对账少校一类场景而「11/11」仍显示通过 |
| 2 | `the_detector_actually_fires`（`:92`） | 0.60/0.90/0.80 的越界观测必命中 `GC_OVERHEAD`/`THREAD_BLOCKAGE`/`CPU_UTILIZATION` | **同一份观测**在阈值放宽十倍（`:107-116`）时必须全哑 | 「命中」其实由代码常量短路决定（写死的 `true`），换数据也报异常 |
| 3 | `a_negative_control_yields_no_conclusion`（`:132`） | S11 健康负载：异常 0 条 + 根因 0 个 + 负样本恰 1 条 | 任一命中或负样本行数≠1 都红；`ranked_faults` 也走空 | 检测器无条件吐候选 ⇒ **R-75** 误报在评测里被算成 TP |
| 4 | `not_comparable_blocks_a_latency_verdict`（`:163`） | 同一 `p99=9000 ms`：`Comparable` 出 `LATENCY_DEGRADATION` | `NotComparable` 时**必须不出**（`:179` 要求 `comparable_has && !blocked_has`） | §4.9 第 1 条硬门形同措辞：不可比只写进报告文案、不影响判定 |
| 5 | `a_missing_artifact_is_not_run_not_clean`（`:185`） | 空盘（`prototype::run(None,…)`）→ 11/11 `NOT_RUN`、计数全零 | 判定式含 `verdict != Pass`（`:198`）：夹具缺席若被折成「无异常 ⇒ PASS」即红 | 「没采到」被读成「没有异常」——采集失败伪装成干净结果 |
| 6 | `every_threshold_has_a_written_provenance`（`:209`） | 八个阈值逐个带 `§` 节号 | 清单与 `Thresholds` 字段名**严格同序**（`:222`），增删字段或漏出处即红；裸数字阈值另有 `no_literal_threshold_escapes_the_policy` 扫源码 | **R-77**：阈值在评测集上调出来再补个「规范出处」的假标签 |
| 7 | `breaking_a_truth_row_flips_a_metric`（`:242`） | 真值表 S02 行清空 ⇒ 漏检集从 2 项变 0 项；S11 行加 `GcOverhead` ⇒ 从 0 变 1 | **双向**变向都要成立（`:266`），另钉 `split_of("S11")==Calibration` 与冻结指纹 `4355ede99ac7f43f` 逐字相等（`:271`）；首轮这里写的是 `checksum()==checksum()` 永真式（`:237-238` 注释），已按 **PD-25** 族废除 | 指标不吃真值表（恒返回同一数）；数据集被回改而无人察觉（违反 `JPA-04-012 §11.5`） |
| 8 | `ranking_ties_break_deterministically`（`:296`） | 三次命中强度全为 1.0，输出 `LATENCY_DEGRADATION<SAFEPOINT_STALL<THREAD_BLOCKAGE` | 与 `detect` 的 push 序**正好相反**（`:298-299`）：tie-break 失效就会保留 push 序而判红；两次运行还须逐元素相同 | **R-78**：并列项次序随机，同一数据集两次评测给出不同 Top-K |
| 9 | `the_conclusion_lexicon_matches_the_normative_source`（`:326`） | 六名逐字 == `JPA-04-012 §16.2` | 断言里显式排除 `UNKNOWN`/`REJECTED`（`:336`）——复制第二套词表即红 | **C1/D-256** 要防的「两套事实」：`JPA-09-005` 的六态被并进来，结论态开始能被同一次诊断写成两个词 |
| 10 | `coverage_is_never_folded_into_confidence`（`:346`） | 满覆盖 70 / 半覆盖 55（覆盖不同 ⇒ 档位不同）；不可比 70（可比较性**不改**档位而是单独成列） | 任何档位不得越过 `CONFIRMED`（`:400`，原型臂无验证计划）；若把「不可比」当降档手段或把覆盖率折进置信度即红 | 用置信度数字掩盖覆盖缺口：报告里 0.85 看起来像把握，实际只用了 1/4 采集件 |

## 3. 反证臂自身的反证

`run_selftest()` 在十条用例之后还跑一次**取空判定式**的探针（`poc/poc-17-diagnosis/src/main.rs:100-103`）：

```rust
// 反证臂自身的反证：没有注入器源文件时判定式必须为真（否则 31b 是空跑）。
if !selftest::probe_without_injector_source() {
    return Err("probe_without_injector_source 未判红：注入器计数臂可能是空跑".to_string());
}
```

`probe_without_injector_source()`（`selftest.rs:452`）把第 1 条的判定式对 `java/NoSuchFile.java`
再跑一次——读不到文件时 `unwrap_or_default()` 得到空串，`case_labels` 计数 0 ≠ 11 ⇒ 判定式为真。
它证明的是：**第 1 条不是「因为文件在所以通过」，而是「文件不在就会红」**。这是 **PD-94** 的
口径用在 PoC 侧：取证件本身也要有一次失败路径的实跑。

## 4. 集成面反证（正式臂**没有**覆盖的部分，不许被「跑通了」掩盖）

`crates/application/examples/poc17_engine_eval.rs:19-28` 已写明「本臂只读两个 JSON……
**它不走产品的 parser / import 链路**」。本轮把这句话变成可复算的事实表（全部为本机
`find` / `head` 实测，不是推断）：

| 采集件族 | 本轮数据集里是什么 | 产品侧对应 parser | 正式臂是否吃到 | 证据 |
|---|---|---|---|---|
| `jfr.txt` | `jfr print --events jdk.ExecutionSample,jdk.JavaMonitorEnter` 的**纯文本**导出，首行 `jdk.ExecutionSample {` | `parser-jfr` 吃**二进制 `.jfr`** | **否** | `head -3 fixtures/S01/jfr.txt`；`java/collect.sh:13-14`「二进制 `.jfr` 采完即删（R-79 的 16 GiB 机器规模上限）」 |
| 二进制 `.jfr` | **不存在**（`find fixtures -name '*.jfr' \| wc -l` → **0**） | 同上 | **否** | 同上命令 |
| HPROF | **不存在**（`find fixtures -name '*.hprof' \| wc -l` → **0**）；直方图走 `jcmd GC.class_histogram` 文本替身 `histogram.txt` | `parser-hprof` | **否** | `java/collect.sh:15` |
| `gc.log` | 真实 `-Xlog:gc*,safepoint` 文本（22 个 `*.log`） | `parser-gc-log` | **否**（观测由 `detector.rs` 的行抽取给出） | `fixtures/S08/meta.txt` 的 `gc_args=` |
| `threaddump/` | jstack 三张快照 | `parser-thread-dump` | **否** | `ls fixtures/S01/` |
| `otlp.json` | FaultApp 自 instrument 落盘（10 份，S03 无） | `parser-otel` | **否** | `find fixtures -name '*.json'` |

三条结论，逐条都是「不利」的：

1. **parser 层对 POC-17 数据集零覆盖。**正式臂验证的是「观测契约 `observation.json` →
   领域对象 → 检测/根因引擎」这一段，不是「原始工件 → parser → 领域对象」。因此
   「十一场景跑通」**不能**读成「JFR/GC/ThreadDump/OTLP 解析在故障负载上验过」——后者
   的证据在 P3~P7 各 PoC 与 Golden Dataset 那边，两件事不互相背书（⇒ **D-285**）。
2. **根因不在能力缺失，而在数据集定义。**`poc/poc-17-diagnosis/Cargo.toml:9-10` 明写
   「PoC 阶段不引 `jpa-*` Crate（`JPA-09-005 §4.1`）」且「刻意不手写 JFR 二进制解码」——
   原型臂按定义就不可能吃到产品 parser。这是 **C5 两臂**设计的已知代价，不是本轮的疏漏，
   但它必须写进未达成项而不是被差分数字盖住。
3. **S08 的采集面本身就缺件。**`fixtures/S08/` 只有 `app.log / gc.log / meta.txt / otlp.json / threaddump`，
   `meta.txt` 记 `artifacts=otlp.json`、`window_seconds=20`，**无 `jfr.txt`**。故 S08 在正式臂落
   `UNDETERMINED` 既是「证据不足不升档」的正例，也是「采集窗口短 + 缺件」的反例——两个原因
   在报告里必须同时出现，只写前者就是把数据集缺陷洗成引擎结论。

要补的那一步（登记为后续轮事项，本轮不做）：让正式臂增加一条**从 `fixtures/` 原始件走
`parser-*` 再进引擎**的臂，并保留 `observation.json` 臂作为对照，才能把「集成面」纳入覆盖。

## 5. 判定分支的实跑（31 / 32 的失败路径，PD-94）

| 步 | 注入 | 实测 | 复原后 |
|---|---|---|---|
| `32-diagnosis-eval` | 把归档报告 §7.1 的 Precision 改成 `0.999 (9/9)` | 退 **1**：`FAIL: §20.4 指标表与归档报告逐字符不一致` | 回到 **2**（`PASS(CONDITIONAL)`，A1 未达已登记） |
| `31-poc-17` | 把报告里的指纹末位改一个字符 | 退 **1**：`FAIL: 真值指纹漂移 checksum=… recorded=…` | 回到 **0** |

`31b` 的失败路径等价证据是 §3 的探针：把 `java/FaultApp.java` 藏掉就会让第 1 条判红，
`run()` 收集到非空 `failed` 后返回 `Err`（`selftest.rs:42-51`），`main.rs` 据此给非零码。

## 6. 冻结与不可回改

- 真值表冻结指纹：`FROZEN_CHECKSUM = "4355ede99ac7f43f"`（`selftest.rs:239`），本轮 `31` 与 `31b`
  两处独立读出同一值（`31-poc-17.log` 首行、本件 §1 第 7 行详情）。
- 数据集分片：`S11 ∈ Calibration`（第 7 条钉住）；评测分片 7/7 场跑齐（`32-diagnosis-eval.log` 的
  `EVALUATION_SPLIT_COMPLETE`），标定分片四场在评测口径下一律 `NOT_RUN(SPLIT_FILTER_EVALUATION)`——
  阈值在标定片定、判定不吃标定片，这是 **R-77** 的机器面。
- **数据集冻结后不得回改**（`JPA-04-012 §11.5`）：任何改动真值行的提交都必须同时改
  `FROZEN_CHECKSUM`，否则 `31b` 第 7 条当场判红。

## 7. 上限与未覆盖项（读本件时必须一起读）

1. A1 四项判红（Precision 0.667 / Recall 0.462 / Top-K 0.143 / Traceability 0.800）**不在本件**，
   在 `POC-17-实验报告.md` §7.1；本件只保证「这些数字不是空跑出来的」。
2. §4 的集成面缺口 ⇒ 台账 `WP-P8-009/010` 的上限停在 CONDITIONAL（入口文档 §3 表第五列）。
3. JDK 11/17/25 与容器臂未采（**R-81**）、HPROF 规模上限（**R-79**）、真值单专家无仲裁（**R-76**）
   三条不由本件任何一条反证覆盖。

## 8. 可复算命令

```bash
# (1) 重跑构造面反证（不读夹具、不需要 JDK）
cargo run --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- selftest

# (2) 校本件 §1 的表与门禁归档逐字节同源（期望：diff 无输出）
python3 - <<'PY'
import pathlib, re
doc = pathlib.Path('poc/reports/POC-17-构造面反证.md').read_text(encoding='utf-8')
raw = pathlib.Path('docs/reports/evidence/20261205T163616Z/POC-17-selftest.txt').read_text(encoding='utf-8')
table = raw[raw.index('| # |'):]
body  = doc[doc.index('## 1. 十条反证表'):doc.index('## 2. 逐条落点')]
print('SAME' if table.strip() in body and 'POC-17 SELFTEST PASS' in body else 'DRIFT')
PY

# (3) 十条用例名与代码实名一一对应（期望：差集为空、计数 10）
grep -oE '`[a-z_0-9]+`（`:' poc/poc-17-diagnosis/src/selftest.rs >/dev/null  # 仅为可读性锚
grep -c '^| [0-9]* | `' poc/reports/POC-17-构造面反证.md
grep -nE '^fn [a-z_]+\(\) -> Check' poc/poc-17-diagnosis/src/selftest.rs | wc -l

# (4) 集成面三条事实（期望：0 / 0 / `jdk.ExecutionSample {`）
find poc/poc-17-diagnosis/fixtures -name '*.jfr' | wc -l
find poc/poc-17-diagnosis/fixtures -name '*.hprof' | wc -l
head -1 poc/poc-17-diagnosis/fixtures/S01/jfr.txt

# (5) 判定分支的失败面（改坏→必须红，跑完请 `git checkout` 复原）
grep -n 'FROZEN_CHECKSUM' poc/poc-17-diagnosis/src/selftest.rs
```
