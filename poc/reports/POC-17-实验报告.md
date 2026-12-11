# POC-17 实验报告：性能异常检测与根因分析（原型臂 + 正式臂 / 同一冻结数据集）

> 依据 `JPA-09-004《技术验证与 PoC 计划》.md` §20（§20.2 十一故障场景 / §20.3 诊断流程十步 /
> §20.4 九项评价指标 / §20.5 六条通过条件）执行，报告结构遵循 §22.1，结论分类遵循 §22.2，
> 证据要求对应 §22.3。判定用语 JPA-09-001 §16.5；A1 门槛取 JPA-08-005 §17.3。
>
> **本报告的头条结论是 FAIL，而且必须是 FAIL。** POC-17 要证明的是「评测面站得住」，
> 不是「引擎已经很准」。十一场景的真值把 Precision 压在 0.391（原型臂）/ 0.667（正式臂），
> 两者都低于 A1 的 0.85 —— 这正是 `JPA-09-005 §4.9` 允许 CONDITIONAL 入口时所要求登记的那份
> **误报/漏报基线**。把这份数字改成能过，需要的不是重跑，而是新增信号槽与规则
> （⇒ R-75/R-77 的全部意义就在这里）。

## 1. 基本信息

| 项目 | 内容 |
|---|---|
| PoC ID | POC-17 |
| 实验名称 | 性能异常检测与根因分析验证 |
| 规范依据 | JPA-09-004 §20；引擎规范 JPA-04-011（异常检测）/ JPA-04-012（根因分析）；门槛 JPA-08-005 §17.3 |
| 执行版本 | 工作区未提交态；`[workspace.package] version = 0.5.0`；`detector_version = p8-1.0`、`engine_version = p8-1.0` |
| 臂别 | **两臂同一数据集**（P8 入口文档 C5）：原型臂 = 静态阈值 + 既有各域可观察量；正式臂 = `crates/analysis-anomaly` + `crates/analysis-root-cause` 经 `jpa-application::diagnosis_service` 编排 |
| 工程位置 | `poc/poc-17-diagnosis/`（`lib / scenarios / groundtruth / detector / prototype / metrics / report / selftest / engine_report`）+ 产品侧采集臂 `crates/application/examples/poc17_engine_eval.rs` |
| 数据集 | 十一场景真机注入采集件（`poc/poc-17-diagnosis/fixtures/`，JDK 8 可控子集另在 `fixtures-jdk8/`）；checksum=`4355ede99ac7f43f`，frozen_at=`2026-12-05T08:41Z` |
| 分片纪律 | CALIBRATION = S01/S02/S04/S11（阈值只在此调过），EVALUATION = 其余七场（只跑一次）⇒ R-77 |
| 测试规模 | `cargo test -p poc-17-diagnosis`：**43 单元全绿**；`crates/data-access/tests/entity_store.rs` 42 例；门禁步 31/31b/32 见 §10 |
| 结论 | **FAIL（A1 未达）**，但评测面本身成立 ⇒ 按 §4.9 记 **PASS(CONDITIONAL) 入口 + 误报/漏报基线已登记**；入口文档 §3 表 12 行的上限全部 CONDITIONAL，A1 判红直接压在 WP-P8-010/012 上 |

## 2. 技术假设与验证方式

| 编号 | 技术假设 | 验证方式 | 结果 |
|---|---|---|---|
| H1 | 既有各域可观察量 + 静态阈值足以形成误报/漏报基线 | 原型臂全片 11 场实跑 | **PASS**（P 0.391 / R 0.474，非零且有判别力） |
| H2 | P8 检测内核能把基线推开（同数据集差分） | 正式臂复跑同一冻结数据集 | **部分成立**：Precision 0.391→0.667、误检 14→3，Recall 未动 |
| H3 | 根因引擎能在证据到位时进入强态档 | 两趟 `analyze` 之间补 `SUPPORTS` 边 | **未成立**：七场全落 `POSSIBLE`/`UNDETERMINED`，`CONFIRMED`/`STRONGLY_SUPPORTED` 零出现（gate 的「时间关系兼容」在单窗口数据集上永不就绪） |
| H4 | 环境不可比不会被判成性能回归 | `NOT_COMPARABLE` 硬门 + selftest 注入反证 | **PASS**（本轮命中 0 场景；注入反证见 §8） |
| H5 | 排序对同输入确定 | `selftest` 逐元素比对两次运行 | **PASS** |
| H6 | 报告数字可由库内事实重算 | 臂侧四条自校（落库计数 / 规则 ID / 关系边 / 假设回读） | **PASS**（48 项自校全绿，见 §9） |

## 3. 环境事实（本轮实测，不是引用）

| 项目 | 值 | 影响 |
|---|---|---|
| 机器内存 | 16.0 GiB | HPROF 只做小堆档，直方图代替（⇒ R-79） |
| 主臂 JDK | Temurin 21.0.13.1 aarch64 | 十一场景全部实采 |
| 可控子集 | Oracle JDK 1.8.0_202 x86_64（Rosetta） | 只有 `jdk8_runnable` 的 6 场，见 `fixtures-jdk8/`（⇒ R-81） |
| 未采臂 | JDK 11 / 17 / 25、容器 | 本报告不构成跨版本结论 |
| 采集件二进制 `.jfr` | 采完即删 | **产品 `parser-jfr` / `parser-otel` 对本数据集零覆盖**，正式臂只能吃观测契约 |

## 4. 数据集与冻结纪律

真值表唯一出处是 `poc/poc-17-diagnosis/src/groundtruth.rs`，产品侧采集臂通过
`--dump-truth` 派生一份 `ground-truth.json` 读入（不在产品侧复制第二份真值）。
指纹是行序 + `id|fault|split|expected|acceptable|source_line` 的 FNV-1a：
`4355ede99ac7f43f`。三处独立取值必须相同（臂侧现算 / 导出件记录 / 评测器现算），
`JPA-04-012 §11.5` 的「数据集冻结后不得回改」由此可被机器检查而不是被承诺。

## 5. 复跑命令（两臂同一条链，逐步可核）

```bash
# 0) 派生真值表（poc 侧唯一口径）
cargo run --offline --manifest-path poc/poc-17-diagnosis/Cargo.toml -- \
  --dump-truth .scratch/poc17-eval/ground-truth.json

# 1) 原型臂：全片 11 场（本报告 §6 的数字）
cargo run --offline --manifest-path poc/poc-17-diagnosis/Cargo.toml -- \
  --report .scratch/poc17-eval/proto-full-report.md

# 2) 观测契约重生成（写会话目录，**不写夹具目录** ⇒ 不脏冻结数据集）
cargo run --offline --manifest-path poc/poc-17-diagnosis/Cargo.toml -- \
  --split evaluation --emit-observations --observations-root .scratch/poc17-eval/obs2

# 3) 正式臂采集侧：只出事实，不出 verdict
cargo run --offline -p jpa-application --example poc17_engine_eval -- \
  --truth .scratch/poc17-eval/ground-truth.json \
  --observations .scratch/poc17-eval/obs2 \
  --fixtures poc/poc-17-diagnosis/fixtures \
  --out .scratch/poc17-eval/engine-report.json --split EVALUATION

# 4) 正式臂评测：口径回到 poc 侧，同一轮现跑原型臂作差分基线
cargo run --offline --manifest-path poc/poc-17-diagnosis/Cargo.toml -- \
  --engine-report .scratch/poc17-eval/engine-report.json \
  --observations-root .scratch/poc17-eval/obs2 \
  --report .scratch/poc17-eval/engine-arm-report.md
```

**可复现性实测**：步骤 2 重生成的七份 `observation.json` 与首轮采的**逐字节相同**；
步骤 3 重跑后七场的 `(异常 ID, 检出数, 可比较性, 结论态, 置信, 关系边数)` 元组
与首轮**逐项相同**（`python3` 差分输出 `identical`）。这不是「应该可复现」，是本轮量出来的。

## 6. 原型臂结果（全片 11 场，Stage 0 基线）

以下为 `report::render` 的原样输出（未手改任何数字）：

### 6.1 §20.2 十一故障场景判定表

| 场景 | 名称 | 分片 | 真值根因 | 可接受集 | 期望异常 | 检出异常 | 漏检 | 误检 | 证据覆盖 | 可比较性 | 置信档 | 结论态 | 判定 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| S01 | CPU 热点 | CALIBRATION | CPU_HOTSPOT | CPU_HOTSPOT | CPU_UTILIZATION,METHOD_HOTSPOT | CPU_UTILIZATION,METHOD_HOTSPOT | — | — | 2/2 | COMPARABLE | 70 | PROBABLE | HIT |
| S02 | 高频 GC | CALIBRATION | GC_PRESSURE | GC_PRESSURE | GC_OVERHEAD,ALLOCATION_RATE | ALLOCATION_RATE,CPU_UTILIZATION,METHOD_HOTSPOT | GC_OVERHEAD | CPU_UTILIZATION,METHOD_HOTSPOT | 2/2 | COMPARABLE | 70 | PROBABLE | PARTIAL |
| S03 | 内存保留异常 | EVALUATION | MEMORY_RETENTION | MEMORY_RETENTION | HEAP_PRESSURE,GC_OVERHEAD | ALLOCATION_RATE | HEAP_PRESSURE,GC_OVERHEAD | ALLOCATION_RATE | 1/3 | COMPARABLE | 55 | INCONCLUSIVE | PARTIAL |
| S04 | 锁竞争 | CALIBRATION | LOCK_CONTENTION | LOCK_CONTENTION | THREAD_BLOCKAGE,LATENCY_DEGRADATION | CPU_UTILIZATION,METHOD_HOTSPOT | THREAD_BLOCKAGE,LATENCY_DEGRADATION | CPU_UTILIZATION,METHOD_HOTSPOT | 2/2 | COMPARABLE | 70 | INCONCLUSIVE | PARTIAL |
| S05 | 线程池饱和 | EVALUATION | THREAD_POOL_SATURATION | THREAD_POOL_SATURATION | THREAD_POOL_SATURATION,LATENCY_DEGRADATION,THROUGHPUT_DROP | LATENCY_DEGRADATION,CPU_UTILIZATION,METHOD_HOTSPOT | THREAD_POOL_SATURATION,THROUGHPUT_DROP | CPU_UTILIZATION,METHOD_HOTSPOT | 3/3 | COMPARABLE | 85 | PROBABLE | PARTIAL |
| S06 | 请求尾延迟升高 | EVALUATION | DOWNSTREAM_LATENCY | DOWNSTREAM_LATENCY>SAFEPOINT_STALL | LATENCY_DEGRADATION | LATENCY_DEGRADATION | — | — | 3/3 | COMPARABLE | 85 | INCONCLUSIVE | HIT |
| S07 | 方法调用开销增加 | EVALUATION | METHOD_OVERHEAD | METHOD_OVERHEAD>CPU_HOTSPOT | METHOD_HOTSPOT | ALLOCATION_RATE,CPU_UTILIZATION,METHOD_HOTSPOT | — | ALLOCATION_RATE,CPU_UTILIZATION | 2/2 | COMPARABLE | 70 | INCONCLUSIVE | FALSE_POSITIVE |
| S08 | Trace 下游依赖延迟 | EVALUATION | DOWNSTREAM_LATENCY | DOWNSTREAM_LATENCY | LATENCY_DEGRADATION | LATENCY_DEGRADATION | — | — | 1/1 | COMPARABLE | 55 | PROBABLE | HIT |
| S09 | Safepoint 时间异常 | EVALUATION | SAFEPOINT_STALL | SAFEPOINT_STALL | SAFEPOINT_STALL,LATENCY_DEGRADATION | SAFEPOINT_STALL,CPU_UTILIZATION,METHOD_HOTSPOT | LATENCY_DEGRADATION | CPU_UTILIZATION,METHOD_HOTSPOT | 3/3 | COMPARABLE | 85 | PROBABLE | PARTIAL |
| S10 | 多因素混合 | EVALUATION | MIXED_FACTORS | GC_PRESSURE>CPU_HOTSPOT>LOCK_CONTENTION>MIXED_FACTORS | GC_OVERHEAD,CPU_UTILIZATION,THREAD_BLOCKAGE | CPU_UTILIZATION,METHOD_HOTSPOT | GC_OVERHEAD,THREAD_BLOCKAGE | METHOD_HOTSPOT | 3/3 | COMPARABLE | 85 | STRONGLY_SUPPORTED | PARTIAL |
| S11 | 无明确根因（负样本） | CALIBRATION | NO_FAULT | NO_FAULT | — | CPU_UTILIZATION,METHOD_HOTSPOT | — | CPU_UTILIZATION,METHOD_HOTSPOT | 3/3 | COMPARABLE | 85 | INCONCLUSIVE | FALSE_POSITIVE |

### 6.2 §20.4 九项评价指标

| # | 指标 | 数值 | 门槛 | 判定 |
|---|---|---|---|---|
| 1 | Precision | 0.391 (9/23) | ≥ 0.85（A1, JPA-08-005 §17.3） | FAIL |
| 2 | Recall | 0.474 (9/19) | ≥ 0.85（A1, §17.3 核心异常 Recall） | FAIL |
| 3 | F1 | 总体 0.429 (429/1000) / 逐类 Macro 0.945 (945/1000) | ≥ 0.85（A1, §17.3 核心异常 Macro-F1） | PASS |
| 4 | False Positive Rate | 1.000 (14/14) | 披露项：§17.3 未给 A1 数字门槛（R-77 禁止自造门槛） | PASS(CONDITIONAL) |
| 5 | False Negative Rate | 0.526 (10/19) | 披露项：§17.3 未给 A1 数字门槛（R-77 禁止自造门槛） | PASS(CONDITIONAL) |
| 6 | Top-K Accuracy | Top-1 0.545 (6/11) / Top-3 0.636 (7/11) / Top-5 0.636 (7/11) | Top-1 ≥ 0.65 且 Top-3 ≥ 0.80（A1, §17.3） | FAIL |
| 7 | Confidence Calibration | 最大分箱偏差 0.200 | 披露项：§17.3 说明 6 明令不得套用异常检测门槛 | PASS(CONDITIONAL) |
| 8 | Evidence Completeness | 0.926 (25/27) | 披露项：§17.3 只有「关键证据引用正确率」，无完备度门槛 | PASS(CONDITIONAL) |
| 9 | Explanation Traceability | 1.000 (11/11) | ≥ 0.95（A1, §17.3 关键证据引用正确率） | PASS |

### 6.3 附加门禁四项

| # | 指标 | 数值 | 门槛 | 判定 |
|---|---|---|---|---|
| 1 | 不合理确定性输出率 | 0.455 (5/11) | ≤ 0.05（A1, §17.3） | FAIL |
| 2 | 不支持结论比例 | 0.455 (5/11) | ≤ 0.05（A1, §17.3） | FAIL |
| 3 | 可比较性硬门命中 | 0 场景命中 NOT_COMPARABLE | 命中即披露（§4.9 关键约束第 1 条） | PASS |
| 4 | 排序确定性 | 同输入两次运行逐元素相同（由 selftest 钉住） | 必为 PASS（R-78） | PASS |

原型臂退出码 1（FAIL），门禁步 `31-poc-17` 因此**不判 A1 达标**，只判数据集可复现性
（见 §10 的分工说明）。

## 7. 正式臂结果（评测分片 7 场，Stage 9 验收）

以下为 `engine_report::render` 的原样输出。判定分母是 EVALUATION 七场——
CALIBRATION 四场（S01/S02/S04/S11）被 `--split EVALUATION` 过滤，
因为阈值是在它们上面调的（R-77 的先定后测）。

### 7.1 §20.4 九项指标：正式臂 vs 原型臂（同一冻结数据集）

| 指标 | 原型臂 | 正式臂 | 门槛 | 正式臂判定 |
|---|---|---|---|---|
| Precision | 0.429 (6/14) | 0.667 (6/9) | ≥ 0.85（A1, JPA-08-005 §17.3） | FAIL |
| Recall | 0.462 (6/13) | 0.462 (6/13) | ≥ 0.85（A1, §17.3 核心异常 Recall） | FAIL |
| F1 | 总体 0.444 (444/1000) / 逐类 Macro 0.917 (917/1000) | 总体 0.545 (545/1000) / 逐类 Macro 1.000 (1000/1000) | ≥ 0.85（A1, §17.3 核心异常 Macro-F1） | PASS |
| False Positive Rate | 1.000 (8/8) | 1.000 (3/3) | 披露项：§17.3 未给 A1 数字门槛（R-77 禁止自造门槛） | PASS(CONDITIONAL) |
| False Negative Rate | 0.538 (7/13) | 0.538 (7/13) | 披露项：§17.3 未给 A1 数字门槛（R-77 禁止自造门槛） | PASS(CONDITIONAL) |
| Top-K Accuracy | Top-1 0.571 (4/7) / Top-3 0.714 (5/7) / Top-5 0.714 (5/7) | Top-1 0.143 (1/7) / Top-3 0.143 (1/7) / Top-5 0.143 (1/7) | Top-1 ≥ 0.65 且 Top-3 ≥ 0.80（A1, §17.3） | FAIL |
| Confidence Calibration | 最大分箱偏差 0.700 | 最大分箱偏差 0.350 | 披露项：§17.3 说明 6 明令不得套用异常检测门槛 | PASS(CONDITIONAL) |
| Evidence Completeness | 0.889 (16/18) | 0.889 (16/18) | 披露项：§17.3 只有「关键证据引用正确率」，无完备度门槛 | PASS(CONDITIONAL) |
| Explanation Traceability | 1.000 (7/7) | 0.800 (4/5) | ≥ 0.95（A1, §17.3 关键证据引用正确率） | FAIL |
| 不合理确定性输出率 | 0.429 (3/7) | 0.800 (4/5) | ≤ 0.05（A1, §17.3） | FAIL |
| 不支持结论比例 | 0.429 (3/7) | 0.000 (0/5) | ≤ 0.05（A1, §17.3） | PASS |
| 可比较性硬门命中 | 0 场景命中 NOT_COMPARABLE | 0 场景命中 NOT_COMPARABLE | 命中即披露（§4.9 关键约束第 1 条） | PASS |
| 排序确定性 | 同输入两次运行逐元素相同（由 selftest 钉住） | 同输入两次运行逐元素相同（由 selftest 钉住） | 必为 PASS（R-78） | PASS |

原型臂那一列是**同一轮里拿评测分片现跑**的，不是 §6 那份全片（11 场）头条数字；
分片不同，两组分数不可直接互比。

### 7.2 差分怎么读（这一节是本报告真正的结论）

1. **检出面确实被推开了**：误检从 8 件降到 3 件（−62.5%），Precision 0.429→0.667。
   这是 P8 检测内核相对静态阈值的净收益，也是 §4.9 要的那份基线的「改进侧证据」。
2. **Recall 一动没动（0.462 = 6/13）**：漏的七条里两条属 `ALLOCATION_RATE` /
   `THROUGHPUT_DROP` 这类**根本没有信号槽**的结构性缺口（§7.4），五条是阈值档太宽。
   换句话说：**召回没涨不是因为引擎判错，而是因为该喂的信号没喂。**
3. **Top-K 反而退化了（0.571→0.143）**。这是本轮最重要的负面发现，且不是回归：
   原型臂的排序键是「异常强度」，天然把真值类排在前面；正式引擎按 `JPA-04-012 §10`
   的 22 条规则生成假设后按证据强度排序，而在**单窗口、无历史基线**的数据集上
   `gate` 的「时间关系兼容 / 目标身份一致」两条永不就绪，排序退化成规则序。
   `P8-R21`（部署/配置变更）在 S05 上占了第 1 名，而它在真值词表里无处安放——
   本评测**显式记为不命中**而不是换个类凑分（§7.4）。
4. **置信校准变好（0.700→0.350）但强态档零出现**：七场结论态只有 `POSSIBLE`(5) 与
   `UNDETERMINED`(2)。补过 `SUPPORTS` 边后置信从 0.06 抬到 0.64，可仍卡在 `POSSIBLE`——
   证明 H3 未成立：`CONFIRMED`/`STRONGLY_SUPPORTED` 在当前数据集上**不可达**，
   这是数据集性质（无第二时间窗、无变更事件源）而非引擎缺陷，必须写清（⇒ R-82）。
5. **可回溯从 1.000 掉到 0.800**：正式臂有 5 场产出排序，其中 4 场带可回溯证据边；
   S05 因 `latency.p99` 有意不接证据臂（§18.3 / R-75：跨目标关联不做实就宁可不做）。

### 7.3 §20.2 逐场景明细（评测分片）

| 场景 | 真值根因 | 可接受集 | 期望异常 | 检出异常 | 漏检 | 误检 | 排序映射 | 覆盖 | 结论态 | 置信档 | Top-1 | 证据边 | 判定 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| S03 | MEMORY_RETENTION | MEMORY_RETENTION | HEAP_PRESSURE,GC_OVERHEAD | GC_OVERHEAD | HEAP_PRESSURE | — | GC_PRESSURE>GC_PRESSURE | 1/3 | POSSIBLE | 64 | MISS | 1 | MISSED |
| S05 | THREAD_POOL_SATURATION | THREAD_POOL_SATURATION | THREAD_POOL_SATURATION,LATENCY_DEGRADATION,THROUGHPUT_DROP | LATENCY_DEGRADATION | THREAD_POOL_SATURATION,THROUGHPUT_DROP | — | METHOD_OVERHEAD>METHOD_OVERHEAD | 3/3 | POSSIBLE | 6 | MISS | 0 | MISSED |
| S06 | DOWNSTREAM_LATENCY | DOWNSTREAM_LATENCY>SAFEPOINT_STALL | LATENCY_DEGRADATION | — | LATENCY_DEGRADATION | — | — | 3/3 | UNDETERMINED | 0 | MISS | 0 | MISSED |
| S07 | METHOD_OVERHEAD | METHOD_OVERHEAD>CPU_HOTSPOT | METHOD_HOTSPOT | GC_OVERHEAD,METHOD_HOTSPOT | — | GC_OVERHEAD | GC_PRESSURE>GC_PRESSURE | 2/2 | POSSIBLE | 64 | MISS | 1 | FALSE_POSITIVE |
| S08 | DOWNSTREAM_LATENCY | DOWNSTREAM_LATENCY | LATENCY_DEGRADATION | LATENCY_DEGRADATION | — | — | — | 1/1 | UNDETERMINED | 0 | MISS | 0 | HIT |
| S09 | SAFEPOINT_STALL | SAFEPOINT_STALL | SAFEPOINT_STALL,LATENCY_DEGRADATION | METHOD_HOTSPOT,SAFEPOINT_STALL | LATENCY_DEGRADATION | METHOD_HOTSPOT | METHOD_OVERHEAD>METHOD_OVERHEAD | 3/3 | POSSIBLE | 64 | MISS | 1 | PARTIAL |
| S10 | MIXED_FACTORS | GC_PRESSURE>CPU_HOTSPOT>LOCK_CONTENTION>MIXED_FACTORS | GC_OVERHEAD,CPU_UTILIZATION,THREAD_BLOCKAGE | GC_OVERHEAD,METHOD_HOTSPOT | CPU_UTILIZATION,THREAD_BLOCKAGE | METHOD_HOTSPOT | GC_PRESSURE>GC_PRESSURE | 3/3 | POSSIBLE | 64 | HIT | 1 | PARTIAL |

S06 的结论态是本臂推导而不是产品报的档（零检出 ⇒ 引擎未进入根因阶段）；
这一条在渲染时被显式点名，就是为了不把「我们没让它跑」读成「引擎给了 UNDETERMINED」。

**两处必须点名的产品事实**：

- **S08 检出对了却生成 0 条假设**：症状 `DEPENDENCY_LATENCY` 在 `JPA-04-012 §10`
  的规则表里没有可命中的候选生成路径（下游占比越界只触发 `P8-R15/R16/R17`，
  而它们的绑定条件要 trace 侧的目标身份对齐信息）。这不是评测口径问题，
  是**结构性缺口**，已登记为 WP-P8-009（Causal Candidate Graph） 的 CONDITIONAL 依据。
- **S05 的证据臂没接**：`evidence_arm_engaged=false`，因为 `an-latency-p99-ms-high`
  有意不映射到任何叶（§18.3 纪律：宁可少一条 SUPPORTS 边，也不要一条说不清的边）。

### 7.4 结构性缺口披露（不折进任何判定分母）

| 异常类 | 原因 |
|---|---|
| ALLOCATION_RATE | 无分配速率信号槽：`SignalSlot` 清单里没有 allocation_bytes_per_second（C8 未做） |
| THREAD_POOL_SATURATION | 无队列深度/活跃线程比信号槽；观测契约只有 thread_peak 与 parked_worker_count |
| THROUGHPUT_DROP | 吞吐率类检测器不在 V1.0 清单（§30），本轮显式 Unsupported |

- raw Recall = 0.462 (6/13)（TP 6 / FN 7）；**headline 取这一档**。
- 覆盖内 Recall = 0.545 (6/11)（剔掉 2 条结构性漏报，可覆盖 FN 5）——**只披露不判定**。
  把它当达标口径就是「把没实现报成很准」。
- 真值词表映射不到的规则号：`P8-R21`（部署/配置变更）。它在 S05 上占第 1 名，
  记为不命中。映射到 `MIXED_FACTORS` 能让它在 S10 上白拿一次命中，所以不映射。

观测契约未绑定的信号槽（两臂共同的上游限制，直接解释 §7.2 第 2 条）：

| 信号槽 | 未绑原因 |
|---|---|
| cpu_utilization | OBSERVATION_CONTRACT_HAS_NO_SUCH_FIELD(cpu_sample_count 是样本条数，不是利用率) |
| heap_used_ratio | OBSERVATION_CONTRACT_HAS_NO_SUCH_FIELD |
| heap_valley_rise_bytes_per_second | FIELD_IS_NULL |
| thread_count / blocked_ratio | FIELD_IS_NULL |
| top_method_share / p99_latency_ms / downstream_share | FIELD_IS_NULL |
| gc_time_ratio / gc_per_minute | FIELD_IS_NULL |

## 8. 反证面（构造面，`selftest` 臂）

`cargo run -- --engine-report` 之外，`selftest` 用**构造面注入**证明判定式不是空跑：
十条反证各有「注入前判绿 / 注入后判红」两半，其中与本轮直接相关的三条：

1. 环境不可比注入 ⇒ 该场景必须从分母剔除并单独披露，不得折成「没有回归」；
2. 同输入两次运行 ⇒ 排序逐元素相同，否则 tie-break 不确定（R-78）；
3. 注入器源文件缺席时判定式必须为真 ⇒ 证明 `31b` 不是空跑。

`selftest` 不读盘，因此门禁步 `31b-poc-17-selftest` 在 CI 无 JDK 时也能跑。
完整表见 `poc/reports/POC-17-构造面反证.md`。

## 9. 评测可信度自校（48 项全绿）

评测器的立场写死在代码里：**自校判红可以把结论压到 FAIL，但反过来不行**——
分数好看掩盖不了前提塌了。六条全局（含 `EVALUATION_SPLIT_COMPLETE`）+ 每场六条
（`DETECTION_COUNT_AGREES_WITH_STORED_ROWS`、`NO_UNKNOWN_RULE_IDS`、
`EVIDENCE_RELATIONS_ALL_WRITTEN`、`ANALYSIS_FOLLOWS_DETECTION`、
`HYPOTHESIS_ROWS_MATCH_THE_REPORT`、`OBSERVATION_LOADED`）= 5 + 7×6 + 1 = **48 项**本轮全 ✓：

- 真值指纹三处一致 = `4355ede99ac7f43f`；frozen_at 一致；文件 11 行 = 真值表 11 行；
- 引擎侧 `failures=[]`；`ran=7/7`（评测分片完整）；
- 每场「报告检出数 == 落库行数」「回读假设数 == 引擎报生成数」全对得上。

这六条里有两条是本轮被咬过之后补的，教训记在这里：

- **`HYPOTHESIS_ROWS_MATCH_THE_REPORT`**：正式臂首跑把裸会话名 `sess-poc17-S03` 传给
  `hypotheses_for_session`，而落库的 `session_id` 列是 `session:` 前缀形 ⇒ 回读恒空，
  证据臂**静默空转**了一整轮（`hypotheses=[]`、`pass1==pass2`、置信 0.06→0.06）。
  数字看起来完全正常。修法：改用 `report.session_id` 回查 + 臂侧对不上就直接 `Err`。
- **`OBSERVATION_LOADED`**：评测器初版从 `poc/poc-17-diagnosis/` 目录跑，而臂报里的
  `observation_path` 是相对仓库根的 ⇒ 七份观测全读不到，覆盖率静默变成 `0/3`、
  Evidence Completeness 算成 0.000，看起来像「引擎证据很差」而不是「文件没找到」。
  修法：加 `--observations-root` 解析链，并让读不到当场判红。
  回归钉住：`engine_report::tests::a_relative_observation_path_resolves_against_the_given_root`。

## 10. 门禁分工（31 / 31b / 32 为什么不判 A1 达标）

| 步 | 判什么 | 不判什么 | rc 语义 |
|---|---|---|---|
| `31-poc-17` | 冻结数据集可复现性：真值导出指纹 == 报告记录的 `4355ede99ac7f43f`；十一场景采集件齐备；**同一批采集件连抽两次 ⇒ 观测逐字节相同**（本轮实测：11/11 份 `diff -rq` 无差异） | **不判 A1 指标**（A1 结论是 FAIL，写进门禁只会让这道门永远红、最终被人绕过） | 0 PASS / 2 CONDITIONAL（夹具缺席） / 1 FAIL（指纹漂移 = 数据集被回改；观测不可复现；场景数≠11） |
| `31b-poc-17-selftest` | 十条构造面反证全过 | 不读盘、不需要 JDK | 0 / 1 |
| `32-diagnosis-eval` | 正式臂可复跑：**48 项自校零 `✗`**；§20.4 指标表与本报告 §7.1 **逐字符相同**（数字漂移 = 有人改了阈值/映射表却没重跑报告） | 不把 A1 未达判成门禁失败 | 2 PASS(CONDITIONAL)（A1 未达但已登记） / 1 FAIL（自校红或数字漂移） |

三步的 rc 语义已经过**反证**而不是只跑了好的一面：把归档报告 §7.1 的 Precision 改成
`0.999 (9/9)` ⇒ `32` 退 1（`FAIL: §20.4 指标表与归档报告逐字符不一致`）；把报告里的指纹末位
改一个字符 ⇒ `31` 退 1（`FAIL: 真值指纹漂移 checksum=… recorded=…`）。复原后两步各自回到
0 / 2。实现见 `scripts/quality-gate.sh::run_poc_17_dataset_step` 与 `run_diagnosis_eval_step`。

## 11. §20.5 六条通过条件（两臂分别对账）

| # | 条件（原文） | 原型臂 | 正式臂 | 依据 |
|---|---|---|---|---|
| 1 | 诊断结论有可追溯证据 | PASS | **FAIL** | Traceability 0.800 < 0.95；S05 无 SUPPORTS 边 |
| 2 | 反证和替代解释能够表达 | PASS(CONDITIONAL) | **PASS** | 正式臂有 `contradicting` 计数与 `CONTRADICTS` 关系面（本轮 0 条反证边，故仍未达强态） |
| 3 | 不确定时允许 UNKNOWN | FAIL | **PASS** | 正式臂 S06/S08 落 `UNDETERMINED`，`inconclusive_reason=UnknownState` 逐字可见，不折成「已排除」 |
| 4 | 多根因场景能够表达多个候选 | PASS | PASS | S05 生成 3 条、S03/S09 各 2 条假设 |
| 5 | Agent 不能代替确定性分析结果 | PASS(CONDITIONAL) | PASS(CONDITIONAL) | 两臂均无 Agent 参与（§4.1 PoC 不引 LLM）；边界在 P9 |
| 6 | 根因排序能够说明主要依据 | PASS | PASS | 每条排序行带 `confidence/supporting/contradicting/family`，另有 gate 的 unmet 清单 |

`§20.5` 第 1 条在正式臂上**不成立**，这与 §7.2 第 3 条是同一件事的两面：
证据面接到了（4/5 场有边），但接到的那部分不足以支撑引用正确率达标。

## 12. 结论与限制（不得被读成已达成）

1. **POC-17 综合判定：FAIL（A1 未达）/ 评测面 PASS**。按 `JPA-09-005 §4.9`
   「允许 CONDITIONAL，需登记误报/漏报基线」的口径，P8 阶段的入口条件成立；
   WP-P8-003（性能基线管理）、WP-P8-004~007（静态阈值 / 统计 / 趋势变化点 / 多指标关联四个检测面）、WP-P8-010（Root Cause Ranking）、WP-P8-012（综合诊断报告）**上限 CONDITIONAL**，
   不得因「有 CLI」写成已交付。
2. **正式臂吃的是观测契约，不是原始采集件**：`parser-jfr` / `parser-otel` 对本数据集
   零覆盖，本报告**不构成**解析正确性或端到端在线链路的证据。
3. **强态档在本数据集上不可达**（单窗口、无历史基线、无变更事件源）：
   `CONFIRMED`/`STRONGLY_SUPPORTED` 的可达性必须在有双窗口的数据集上重验，
   在此之前不得声称 §16.2 六态已全部实测（⇒ R-82）。
4. **JDK 矩阵 2/5 臂**、**HPROF 小堆档**、**跨源时钟单域**三条限制沿用 §3。
5. **从未被正式臂排到首位的根因类**：`MEMORY_RETENTION`、`THREAD_POOL_SATURATION`、
   `DOWNSTREAM_LATENCY`、`SAFEPOINT_STALL`、`LOCK_CONTENTION` —— 这些类不得声称已覆盖。
6. **两臂差分只锁可复现性，不锁达标**：将来若有人为了让 §7.1 变绿而改阈值，
   `32` 步会因数字漂移判红，而他必须同时改本报告 —— 这就是 R-77 想要的可见性。

## 13. 撞出来的三个缺陷（不是本报告的假设，是副产品）

| 编号 | 症状 | 根因 | 处置 |
|---|---|---|---|
| **D-282** | `collect_signals` 把毫秒当纳秒写进 `metric_point` | 槽位单位折算漏了一步 | 已在臂侧修，量纲随值一起落库 |
| **D-283** | 「写得进、读不出」：`metric_point.value_real` 列与领域对象差 1 ULP ⇒ `EntityStore` 判成漂移并 `STORAGE_FAILURE`，正式臂首轮 5/7 场挂掉 | `serde_json` 默认的十进制→`f64` 解析**不保证正确舍入**；领域对象整体走 `metadata_json` 往返 ⇒ 一次正常写入静默改领域值 | 根 `Cargo.toml` 与 poc 侧同启 `serde_json/float_roundtrip`（只作用于解析侧，**输出文本一字节不变**）；列/对象对账**保持严格相等**，绝不放宽容差。回归钉住：`wp_p8_a_seventeen_digit_real_survives_the_readback_drift_check`（entity_store 用例 41→42） |
| **D-284** | 门禁脚本**在失败路径上自己崩掉**：任一步判红时 bash 报 "rc<变量名尾巴>: unbound variable" 并直接终止整轮，而不是记 FAIL 后继续跑 | macOS 自带 bash 3.2 在 UTF-8 locale 下把紧跟变量名的全角标点字节当成标识符的一部分（`$rc`+全角逗号被读成一个变量名）；而 `set -u` 把这种展开错误变成致命错误 | 全仓 `*.sh` 的「变量名后接非 ASCII 字符」一律改写成 `${var}`（`scripts/quality-gate.sh` / `scripts/baseline.sh` / `fuzz/seed-corpus.sh` 共 19 处）；`LC_ALL=C` 下旧写法不报错，所以这是**只在默认 locale 下发作的潜伏雷**。回归探针：`bash -uc 'rc=1; echo "a rc=$rc，b"'` 修前退 127、修后原样输出 |

D-283 的原始失败输出留档在 `.scratch/poc17-eval/engine-stdout.txt`，其中
`Real(0.00012764999999999999)` vs `Real(0.00012765)` 正是 S05 的 GC 时间占比
`2.553 / 20000.0`——测试用例里的数值不是编的。

## 14. 证据落点

| 件 | 路径 |
|---|---|
| 正式臂事实文件 | `.scratch/poc17-eval/engine-report.json`（第二跑 `engine-report-2.json`，两者差分 `identical`） |
| 正式臂评测件 | `.scratch/poc17-eval/engine-arm-report.md` |
| 原型臂评测件 | `.scratch/poc17-eval/proto-full-report.md` |
| 观测契约重生成 | `.scratch/poc17-eval/obs2/S{03,05,06,07,08,09,10}/observation.json` |
| 缺陷原始输出 | `.scratch/poc17-eval/engine-stdout.txt`、`engine-stderr.txt` |
| 权威门禁轮 | `docs/reports/evidence/<UTC>/31-poc-17.log`、`31b-poc-17-selftest.log`、`32-diagnosis-eval.log` |
| 权威轮内的同一套臂件 | `docs/reports/evidence/<UTC>/POC-17-ground-truth.json`、`POC-17-obs-1/`、`POC-17-obs-2/`、`POC-17-selftest.txt`、`poc17-eval/{ground-truth.json,obs/,engine-report.json,engine-arm-report.md}` |

**`.scratch/` 不入库**，因此上表前五行是开发过程的现场留痕，权威证据以门禁轮的
`docs/reports/evidence/<UTC>/` 为准：`31`/`32` 两步现在会在自己的归档目录里重新导出
真值、重跑观测与评测并落 md/JSON，第三方无需 `.scratch` 即可复算。
