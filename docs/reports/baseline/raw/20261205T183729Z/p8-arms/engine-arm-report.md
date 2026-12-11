# POC-17 实验报告：综合诊断与证据分析（正式臂 / 验收臂）

- **规范依据**：JPA-09-004 §20（§20.2 场景 / §20.4 九项指标 / §20.5 通过条件）+ JPA-08-005 §17.3（A1 门槛）
- **臂别**：正式臂（`crates/analysis-anomaly` + `crates/analysis-root-cause` 经 `jpa-application` 编排）
- **被测版本**：pkg=0.5.0 detector=p8-1.0 engine=p8-1.0；臂侧 ran=7/11，split_filter=EVALUATION
- **数据集**：frozen_at=2026-12-05T08:41Z checksum=4355ede99ac7f43f（评测分片 7 场判定；校准分片 0 场只披露 ⇒ R-77）
- **判定**：FAIL（原因：Precision=0.667 (6/9)）

## 免责声明（先于任何指标数字）

1. 正式臂吃的是**观测契约**（`observation.json`）而不是原始采集件：`java/collect.sh` 采完即删二进制 `.jfr`（R-79 的 16 GiB 上限），因此产品 `parser-jfr` / `parser-otel` 的解码面对本数据集**零覆盖**，本报告不构成解析正确性的证据。
2. 全部数字只在**本机 Temurin 21 arm64 主臂 + JDK 8 x86_64 可控子集**上成立；JDK 11/17/25 与容器臂未采集（⇒ R-81）。
3. 真值表由**单专家**标注、无第二复核人（⇒ R-76），验收分级封顶 **A1**。
4. 检测阈值取 `ThresholdPolicy::default()` 的字面值，**未在本评测集上回扫**（⇒ R-77）；任何「改阈值才过」的后续变化都应判 FAIL 而不是重跑本报告。
5. §20.4 九项里有四项在 §17.3 没有 A1 数字门槛，固定为披露项 ⇒ 无条件 PASS 不可达（规范边界，不是测量缺陷）。
6. 三张 crosswalk（异常 ID→观测面、规则号→故障类、结构性未覆盖类）是本报告唯一的解释链；放宽任何一条都能涨分，所以每条都写了出处供逐条反驳（⇒ R-75/R-82）。

## §20.4 九项指标：正式臂 vs 原型臂（同一冻结数据集）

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

两臂差分本身即 JPA-08-005 §18 的回归证据：同一份冻结真值表、同一套五式、同一份 A1 门槛，唯一变量是「既有各域可观察量 + 静态阈值」换成「P8 检测内核 + 根因引擎」。

原型臂那一列是**同一轮里拿评测分片现跑**的，不是 `poc/reports/POC-17-实验报告.md`（原型臂全片 11 场）的头条数字；分片不同，两组分数不可直接互比。

## §20.2 逐场景明细（评测分片）

| 场景 | 真值根因 | 可接受集 | 期望异常 | 检出异常 | 漏检 | 误检 | 排序映射 | 覆盖 | 结论态 | 置信档 | Top-1 | 证据边 | 判定 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| S03 | MEMORY_RETENTION | MEMORY_RETENTION | HEAP_PRESSURE,GC_OVERHEAD | GC_OVERHEAD | HEAP_PRESSURE | — | GC_PRESSURE>GC_PRESSURE | 1/3 | POSSIBLE | 64 | MISS | 1 | MISSED |
| S05 | THREAD_POOL_SATURATION | THREAD_POOL_SATURATION | THREAD_POOL_SATURATION,LATENCY_DEGRADATION,THROUGHPUT_DROP | LATENCY_DEGRADATION | THREAD_POOL_SATURATION,THROUGHPUT_DROP | — | METHOD_OVERHEAD>METHOD_OVERHEAD | 3/3 | POSSIBLE | 6 | MISS | 0 | MISSED |
| S06 | DOWNSTREAM_LATENCY | DOWNSTREAM_LATENCY>SAFEPOINT_STALL | LATENCY_DEGRADATION | — | LATENCY_DEGRADATION | — | — | 3/3 | UNDETERMINED | 0 | MISS | 0 | MISSED |
| S07 | METHOD_OVERHEAD | METHOD_OVERHEAD>CPU_HOTSPOT | METHOD_HOTSPOT | GC_OVERHEAD,METHOD_HOTSPOT | — | GC_OVERHEAD | GC_PRESSURE>GC_PRESSURE | 2/2 | POSSIBLE | 64 | MISS | 1 | FALSE_POSITIVE |
| S08 | DOWNSTREAM_LATENCY | DOWNSTREAM_LATENCY | LATENCY_DEGRADATION | LATENCY_DEGRADATION | — | — | — | 1/1 | UNDETERMINED | 0 | MISS | 0 | HIT |
| S09 | SAFEPOINT_STALL | SAFEPOINT_STALL | SAFEPOINT_STALL,LATENCY_DEGRADATION | METHOD_HOTSPOT,SAFEPOINT_STALL | LATENCY_DEGRADATION | METHOD_HOTSPOT | METHOD_OVERHEAD>METHOD_OVERHEAD | 3/3 | POSSIBLE | 64 | MISS | 1 | PARTIAL |
| S10 | MIXED_FACTORS | GC_PRESSURE>CPU_HOTSPOT>LOCK_CONTENTION>MIXED_FACTORS | GC_OVERHEAD,CPU_UTILIZATION,THREAD_BLOCKAGE | GC_OVERHEAD,METHOD_HOTSPOT | CPU_UTILIZATION,THREAD_BLOCKAGE | METHOD_HOTSPOT | GC_PRESSURE>GC_PRESSURE | 3/3 | POSSIBLE | 64 | HIT | 1 | PARTIAL |

未跑的场景在「判定」列落 `NOT_RUN`，其期望异常整列计入漏报（**不得**折成「没异常」）。

「结论态」列里 1 是**本臂推导**而不是产品报的档（零检出 ⇒ 引擎未进入根因阶段）：S06。

## 结构性缺口披露（不折进任何判定分母）

### 没有检测规则的期望异常类

| 异常类 | 原因 |
|---|---|
| ALLOCATION_RATE | 无分配速率信号槽：`SignalSlot` 清单里没有 allocation_bytes_per_second（C8 未做） |
| THREAD_POOL_SATURATION | 无队列深度/活跃线程比信号槽；观测契约只有 thread_peak 与 parked_worker_count |
| THROUGHPUT_DROP | 吞吐率类检测器不在 V1.0 清单（§30），本轮显式 Unsupported |

### raw 与覆盖内（headline 取 raw）

- raw Recall = 0.462 (6/13)（TP 6 / FN 7）
- 覆盖内 Recall = 0.545 (6/11)（剔掉 2 条结构性漏报，可覆盖 FN 5）
- 两者之差全部来自上表三类，**不是**引擎判错；把它当达标口径就是「把没实现报成很准」

### 真值词表映射不到的规则号（记为不命中）

- `P8-R21`：部署/配置变更：§20.2 的十类里没有「变更」类。映射到 MIXED_FACTORS 会让它在S10 上白拿一次命中，故显式记为不可映射＝不命中

### 观测契约未绑定的信号槽（两臂共同的上游限制）

| 信号槽 | 未绑原因 |
|---|---|
| cpu_utilization | OBSERVATION_CONTRACT_HAS_NO_SUCH_FIELD(cpu_sample_count 是样本条数，不是利用率) |
| heap_used_ratio | OBSERVATION_CONTRACT_HAS_NO_SUCH_FIELD |
| heap_valley_rise_bytes_per_second | FIELD_IS_NULL |
| thread_count | FIELD_IS_NULL |
| blocked_ratio | FIELD_IS_NULL |
| top_method_share | FIELD_IS_NULL |
| p99_latency_ms | FIELD_IS_NULL |
| downstream_share | FIELD_IS_NULL |
| gc_time_ratio | FIELD_IS_NULL |
| gc_per_minute | FIELD_IS_NULL |

## 评测可信度自校（任一条不过 ⇒ 上面的分数作废）

| 自校项 | 结果 | 事实 |
|---|---|---|
| TRUTH_CHECKSUM_AGREES_WITH_FROZEN_TABLE | ✓ | 臂侧现算 4355ede99ac7f43f / 导出 4355ede99ac7f43f / 本模块现算 4355ede99ac7f43f |
| FROZEN_AT_MATCHES_DATASET_RECORD | ✓ | 臂侧 2026-12-05T08:41Z / 真值表 2026-12-05T08:41Z |
| TRUTH_TABLE_COMPLETE | ✓ | 文件 11 行 / 真值表 11 行 |
| ARM_REPORTED_NO_FAILURES | ✓ | 引擎侧零报错 |
| VERSIONS_RECORDED | ✓ | pkg=0.5.0 detector=p8-1.0 engine=p8-1.0 |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S03] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S03] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S03] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S03] | ✓ | 检出 1 条 / analyze 跑了 2 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S03] | ✓ | analyze 报生成 2 条 / 回读落库 2 条 |
| OBSERVATION_LOADED[S03] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S03/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S05] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S05] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S05] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S05] | ✓ | 检出 1 条 / analyze 跑了 2 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S05] | ✓ | analyze 报生成 3 条 / 回读落库 3 条 |
| OBSERVATION_LOADED[S05] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S05/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S06] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S06] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S06] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S06] | ✓ | 检出 0 条 / analyze 跑了 0 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S06] | ✓ | analyze 报生成 0 条 / 回读落库 0 条 |
| OBSERVATION_LOADED[S06] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S06/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S07] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S07] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S07] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S07] | ✓ | 检出 2 条 / analyze 跑了 2 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S07] | ✓ | analyze 报生成 2 条 / 回读落库 2 条 |
| OBSERVATION_LOADED[S07] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S07/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S08] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S08] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S08] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S08] | ✓ | 检出 1 条 / analyze 跑了 2 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S08] | ✓ | analyze 报生成 0 条 / 回读落库 0 条 |
| OBSERVATION_LOADED[S08] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S08/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S09] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S09] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S09] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S09] | ✓ | 检出 2 条 / analyze 跑了 2 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S09] | ✓ | analyze 报生成 3 条 / 回读落库 3 条 |
| OBSERVATION_LOADED[S09] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S09/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| DETECTION_COUNT_AGREES_WITH_STORED_ROWS[S10] | ✓ | counts_agree=Some(true) |
| NO_UNKNOWN_RULE_IDS[S10] | ✓ | [] |
| EVIDENCE_RELATIONS_ALL_WRITTEN[S10] | ✓ | [] |
| ANALYSIS_FOLLOWS_DETECTION[S10] | ✓ | 检出 2 条 / analyze 跑了 2 趟（补边前后各一趟） |
| HYPOTHESIS_ROWS_MATCH_THE_REPORT[S10] | ✓ | analyze 报生成 2 条 / 回读落库 2 条 |
| OBSERVATION_LOADED[S10] | ✓ | 路径 /Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs/S10/observation.json / 解析根 Some("/Users/wangqingsong/Documents/JPA/docs/reports/baseline/raw/20261205T183729Z/p8-arms/obs") |
| EVALUATION_SPLIT_COMPLETE | ✓ | 评测分片跑了 7/7 场 |

## 校准分片（阈值在此定，判定不用它 ⇒ R-77）

| 场景 | 真值根因 | 检出异常 | 结论态 | 置信档 | 判定 |
|---|---|---|---|---|---|
| S01 | CPU_HOTSPOT | NOT_RUN(SPLIT_FILTER_EVALUATION) | — | 0 | NOT_RUN |
| S02 | GC_PRESSURE | NOT_RUN(SPLIT_FILTER_EVALUATION) | — | 0 | NOT_RUN |
| S04 | LOCK_CONTENTION | NOT_RUN(SPLIT_FILTER_EVALUATION) | — | 0 | NOT_RUN |
| S11 | NO_FAULT | NOT_RUN(SPLIT_FILTER_EVALUATION) | — | 0 | NOT_RUN |
