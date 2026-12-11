# WP-P6-001 线程生命周期分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §11 `JPA-WP-P6-001`（实现线程创建、运行、等待、阻塞和结束事件分析）为准。规范来源 `JPA-01-006` 线程与锁分析业务规范、`JPA-02-006` 线程与锁本体规范、`JPA-04-007` 线程与锁分析规范（GAP-1 已在 P6 Stage 0.1 重写定稿）。

## 1. 代码版本

Stage 4 commit `7936afb`（main），workspace `0.5.0`（`Cargo.toml:13`，O1 冻结不 bump）。实现位于 `crates/analysis-thread/src/lifecycle.rs`：跨快照的生命周期事件只分「已观测 / 推断」两级，**状态变化永远是推断**（两次快照之间的中间态没有被看到）；出现/消失不默认等于创建/终止。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_analysis_thread` lib 37 passed**（lifecycle 10 例在内）+ `tests/guardrails.rs` 12 例 + CLI 黑盒 `crates/app-cli/tests/thread_lock_trace.rs` 13 例。全库同轮数字见 P6 清单 §1。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 状态语义 | `every_java_state_denies_cpu_attribution` | RUNNABLE 不等于「正在占 CPU」——Java 线程状态词汇里没有 CPU 归属，禁做推断 |
| 缺值不猜 | `absent_state_maps_to_unknown_stage_not_runnable` | 状态行缺失映射为 UNKNOWN 阶段，绝不默认 RUNNABLE |
| 推断分区 | `a_state_change_between_snapshots_is_inferred_not_observed` | 两快照间状态不同只出「推断」事件，且带依据（两侧快照） |
| 负例 | `an_unchanged_snapshot_produces_no_lifecycle_event` | 完全相同的两份快照不产出任何生命周期事件（不是「全部保持」的伪事件） |
| 终止禁令 | `disappearance_is_never_read_as_termination` / `only_an_explicit_flag_makes_termination_an_observation` | 线程从下一次 dump 里消失**不得**读成结束，只有显式标记才算观测到终止 |
| 创建窗口 | `appearance_counts_as_creation_only_with_an_in_window_timestamp` | 新出现只有带落在窗口内的时间戳才计为创建 |
| 歧义披露 | `duplicate_names_are_reported_instead_of_paired` | 同名线程不自动配对，成对歧义原样上报 |
| 时钟护栏 | `window_is_absent_when_the_clock_cannot_be_normalized` | 尺度/钟域不可归一时窗口缺席，不造「恰好一秒」的间隔 |
| 完整性 | `unobserved_creation_time_marks_the_lifecycle_partial` | 创建时刻未知 ⇒ 生命周期结论标 Partial |

## 4. 测试数据版本

`tests/fixtures/threaddump/` GD-S01~S10（各带 `raw/thread-dump{,-2,-l}.txt`）+ `GD-S07-jdk21-darwin-arm64-deadlock`（双臂 `thread-dump.txt` / `thread-dump-2.txt`，时间行相差 13 s）；`tests/fixtures/INDEX.csv` 60 行逐条带来源与 sha256；构造用例在 `crates/analysis-thread/tests/common/`。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1 / cargo 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）；夹具由本机 JDK 21 (arm64) 实采，容器维度不参与结论。

## 6. 性能数据

生命周期本身是**两次快照的线性扫描**，无独立规模实测；规模化预算走 `task`/`kernel` 既有杠杆（P4/P5 口径），超预算显式降级为 Partial Result。**「创建/结束的实测时延曲线」未做**——与 D-90 同族，登记不冒充（⇒ P6 清单 §4.2）。

## 7. 已知限制

1. 生命周期只有 dump 双臂可得；单臂输入下本包全部结论退化为「无事件」，CLI 层以 `snapshot_count` 如实披露。
2. `document_anchor` 走 `RawUnit::Tick` 且不带 `tick_rate`，`normalize()` 返回 `None`——两份 dump 的**绝对先后**确实比不出来，这是设计而非缺陷（⇒ 入口文档 D-91 族）。
3. 结束事件需要 VM 侧显式标记（`JPA-02-006`），纯 dump 载体永远给不出，故本包不宣称支持终止观测的完整语义。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。§16.3 第 5/6/7 条逐条对得上：每条负例都有显式断言（不是只跑正常路径），每条事件都可回溯到快照与行定位。零新增外部依赖（O3）。
