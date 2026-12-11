# WP-P6-002 虚拟线程分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-002`（实现虚拟线程与 Carrier Thread 的身份和生命周期关联）。规范来源 `JPA-02-006`、`JPA-04-007` §虚拟线程章节、`JPA-01-006`。

## 1. 代码版本

Stage 4 commit `7936afb`（main），workspace `0.5.0`。实现位于 `crates/analysis-thread/src/virtual_threads.rs`：身份判定**双路径**（`virtual` 标记优先、无标记时退回栈帧特征），两条路径各自留用例；Carrier 归属只在同一快照内成立，跨快照不借用。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_thread` lib 37 passed**（virtual_threads 11 例在内）+ `tests/guardrails.rs` 12 例中的 4 例（`the_real_tid_numbers_do_not_separate_virtual_from_carrier` 等）+ CLI `jpa thread virtual` 黑盒（`thread_lock_trace.rs` 13 例内）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 归属禁令 | `carrier_cpu_never_moves_to_a_virtual_thread` | Carrier 的 CPU 时间**不得**挪到虚拟线程名下（两口径分开出数） |
| 区间口径 | `a_closed_interval_gives_an_exact_span` | 两端都观测到才给精确时长 |
| 下界纪律 | `an_open_interval_is_a_lower_bound_not_a_duration` / `still_pinned_at_the_last_snapshot_has_no_upper_bound` | 开口区间只给下界；末快照仍 pinned 则**无上界** |
| 单快照 | `a_single_snapshot_yields_no_durations_only_a_carrier_census` | 单次 dump 只出 Carrier 普查，不出任何时长 |
| 尾部未知 | `missing_observation_through_leaves_the_tail_unbounded` | 中间快照缺失段不外推，尾部保持无界 |
| 自相矛盾 | `pinned_without_a_reason_is_counted_as_incoherent` | pinned 却无原因 → 计入 incoherent，不挑一个解释 |
| 唯一性 | `one_carrier_never_holds_two_virtual_threads_at_once` | 同一 Carrier 同时挂载两个虚拟线程 = 数据不自洽，拒绝配对 |
| 不可比 | `unnormalized_bounds_are_not_judged_as_overlap` | 尺度不可归一时不判交叠（既不判真也不判假） |
| tid 交叠 | `overlapping_tid_spaces_refuse_pairing` + `guardrails::the_real_tid_numbers_do_not_separate_virtual_from_carrier` | 载体与虚拟线程的 tid 空间**真实交叠**，只用数字分不了身份——身份必须来自标记或栈帧 |
| 一致性 | `identity_and_relationship_must_agree` | 身份判定与关联关系必须一致，冲突者不入库 |

## 4. 测试数据版本

`tests/fixtures/threaddump/GD-S01~S10`（含 `jstack -l` 变体 `-l.txt`）+ `crates/analysis-thread/tests/common/` 构造的 pinned/mounted 负样本；`GD-S07` 双臂参与交叠断言。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；虚拟线程夹具由本机 JDK 21 (arm64) 实采（POC-11 采集件）。

## 6. 性能数据

无独立规模实测：普查与配对是 O(线程数) 单遍，未做 10⁴+ 线程曲线（同 D-90 族，登记不冒充）。

## 7. 已知限制

1. **JDK 25 无法实测**：本机只有 JDK 21 arm64 与 JDK 8 x86_64，故本包只写「JDK 21 实测」，**不得**读成「兼容 JDK 25」（⇒ 入口文档 D-91 族 / 风险表环境限制条目）。
2. 虚拟线程的调度时延真实分辨率受 `jstack` 采样时刻限制，本包给的是区间而非事件序列。
3. `mount/unmount` 事件流需要 JFR 或 VM 侧探针，纯 dump 载体给不出，跨快照的挂载历史只做区间拼接。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。身份判定双路径两侧都有用例、tid 交叠有真实数据断言、三类口径（精确/下界/无上界）分立不合并——满足 §16.3 第 5/6/7 条。零新增外部依赖。
