# WP-P3-009 Thread Dump Parser —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §8 `JPA-WP-P3-009`（解析线程、状态、堆栈和锁信息）为准，本轮按计划 §9 以**锁信息解析**为可验收重点：锁持有/等待记录、monitor 与 AQS 区分、死锁声明与候选重建、ownable synchronizers 解析、单次 dump 的结论边界。线程等待关系建模与死锁图循环检测分属官方 `JPA-WP-P3-010/011`，按计划 §0 O2 本轮不启动。规范来源 `JPA-01-006`、`JPA-02-006`、`JPA-05-005`、`JPA-03-004`。

## 1. 代码版本

Git `25ce913` + Stage B 未提交工作区改动。workspace `0.5.0`。实现位于 `crates/parser-thread-dump/`（`grammar.rs` 线程头与锁行法、`detector.rs`、记录类型 `LOCK_WAIT` / `LOCK_OWNERSHIP` / `THREAD_ENTITY` / `VM_METADATA` / `THREAD_DUMP_SNAPSHOT`）。

## 2. 构建结果

唯一 Stage B 门禁轮 `docs/reports/evidence/20261201T095850Z/` 全 PASS。本包直接目标：**`tests/lock_evidence.rs` 15 passed**、**`tests/fuzz_regressions.rs` 4 passed**、`jpa_parser_thread_dump` lib 25；全库定稿 1 403 passed / 74 目标 / 3 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 锁记录 | `locked_monitor_lines_become_lock_ownership`、`waiting_to_lock_lines_yield_all_four_monitor_contenders`、`waiting_on_and_parking_keep_distinct_monitor_kinds`、`inline_held_by_thread_number_is_transcribed`、`aqs_contention_is_not_reported_as_monitor_blocked` | `- locked <addr> (a java.lang.Object)` 转持锁记录；同一监视器的多个等待者**全部**产出（不因去重丢掉竞争者）；`waiting on` 与 `parking` 是不同形态不合并；AQS 竞争不得冒充 monitor blocked（两者诊断含义不同） |
| 不造数 | `lock_records_never_invent_holder_or_wait_duration`、`unknown_holder_placeholder_is_not_promoted_to_identity`、`negative_control_threads_never_enter_deadlock_candidates` | 持有者与等待时长缺失时保持缺失；无主地址占位符不被提升成线程身份；**负控制线程**（无辜 bystander）绝不进入死锁候选 |
| 死锁 | `deadlock_rings_are_rebuildable_from_per_thread_lock_records`、`both_deadlock_sections_survive_and_match_the_jvm_declared_total`、`deadlock_section_stack_repetition_does_not_duplicate_participants`、`single_dump_deadlock_evidence_is_candidate_only` | 死锁环可从逐线程锁记录重建；两段死锁 section 都保留且与 JVM 自报总数一致；section 内栈重复不产生重复参与者；**单次 dump 只输出候选，不输出结论**（§16.1 的关键边界） |
| 结构与留存 | `frame_kinds_separate_native_from_java_frames`、`jvm_info_section_is_parsed_into_vm_metadata`、`unclassified_lines_are_kept_as_log_lines_without_silent_drop`、`thread_dump_blocks_are_located_as_byte_ranges_and_stay_stable`（`import_pipeline`） | 原生帧与 Java 帧分类；JVM 信息段落 VM 元数据；未分类行原文保留；线程块按稳定字节区间定位 |
| fuzz 转写 | `malformed_date_line_from_fuzz_does_not_panic_the_snapshot_split`、`malformed_date_line_does_not_swallow_the_rest_of_the_dump`、`unterminated_bracket_in_thread_header_neither_panics_nor_fabricates`、`unterminated_bracket_survives_the_full_parse_in_both_modes` | 66 字节真实崩溃输入逐字节转写；未闭合 `[` 既不 panic 也不造出截断的 `stack_address`（见 `docs/reports/fuzz/P3-Fuzz-基线.md` §4.1 #1/#2/#6/#7、§4.3 #9） |

## 4. 测试数据版本

真实样本：GD-003（Thread Dump 24,346 B，与 GD-001/GD-002 同次运行采集）、**GD-S06 = `lock-contention` mode（监视器/锁竞争场景）与 GD-S07 = `deadlock` mode（死锁场景）**（两者均已逐个回读 `meta.yaml` 的 `workload_mode` 与 `INDEX.csv` 校对；`MvpWorkload` **没有名为 `monitor` 的 mode**，十 mode 实名见清单 §5.2 ⇒ **D-51**）、POC-11 的 `deadlock.txt` / `deadlock-l.txt` / `monitor.txt` / `monitor-l.txt` 四路单变量对照（这套住在 `poc/poc-11-analysis/fixtures/threaddump/`，不是 `tests/fixtures/` 的 GD 样本）。锁证据的**是否可得**由 `-l` 决定：同一进程实测 `jcmd Thread.print` 0 处 / `jcmd Thread.print -l` **13** 处 / `jstack` 0 / `jstack -l` 13 ⇒ 决定因素是 `-l` 而非工具（归因修正见清单 §5 偏差 D-33 与 R-31 回填）。**Mock/合成数据的角色（`JPA-09-002` §16.3）**：`jpa_parser_thread_dump` lib 的 25 项里确有用内联堆栈文本的单元断言，但它们只证明行级识别与分类不互串；**验收依据是上表 GD-003 / GD-S06 / GD-S07 与 POC-11 四路真实 dump 上的数字对账**（`crates/parser-thread-dump/tests/lock_evidence.rs` 15 项与 `crates/parser-thread-dump/tests/fuzz_regressions.rs` 4 项——`parser-core` 与 `parser-jfr` 也各有同名 `fuzz_regressions.rs`（5 项 / 3 项），故路径必须写全，⇒ 同一教训见清单 **D-51**），内联文本不得也不曾被拿去充当「锁信息解析正确」的结论证据。

## 5. 测试环境

Darwin 26.6.2 arm64；rustc 1.99.1；`cargo test --offline -p jpa-parser-thread-dump --all-features`。采集侧 JDK 21.0.2（arm64，`jcmd` / `jstack -l`）+ JDK 8u202（x86_64 Rosetta）。虚拟线程（`JPA-01-006` 的载体语义）只在 POC-11 §14.3 做过最小验证，本包无对应夹具。

## 6. 性能数据

同轮测试日志：`tests/lock_evidence.rs` 15 用例 **0.03 s**、`jpa_parser_thread_dump` lib 25 用例 0.01 s（夹具均为内存文本）。万级线程 dump 的解析开销与锁图重建复杂度**未测**（`JPA-08-004` 属 P8），因此本包不给可扩展性结论。POC-11 侧的规模证据是 5 份 dump × 每份数百线程的人工可核对样本，量级远小于生产。

## 7. 已知限制

1. **单次 dump 不能判死锁**：`single_dump_deadlock_evidence_is_candidate_only` 把这条边界固化进代码，但产品层（UI/报告）如何呈现「候选 vs 结论」属 WP-P3-014（下一轮）。
2. **无等待时长**：Thread Dump 本身不含等待时间，`lock_records_never_invent_holder_or_wait_duration` 保证不编；时长需 JFR `jdk.JavaMonitorWait` 或 `JPA-05-005` 在线诊断，跨源关联属下一轮。
3. **ownable 段依赖采集带 `-l`**：不带 `-l` 的 dump 里字段缺失与字段为空被区分处理（不都归为 `None`），但**采集侧的 `-l` 约束尚未接线**——它属 `JPA-03-004` 采集适配器的采集参数，不在本轮八个 WP 内（注意：`JPA-WP-P3-008` 是基础 GC 分析，不是本项的归属包）。⇒ R-31 因此只标「部分收敛」。
4. **倾斜锁 / 公平锁 / `synchronized` 之外的并发工具**（StampedLock、Phaser）未建模，其栈帧会落到 `description` 与未分类行，不产出锁记录。
5. 虚拟线程的 carrier 关系、`jdk.VirtualThreadSubmitFailed` 语义未实现。
6. **JDK 8 臂声明在本包不适用**（计划 §6 硬要求的逐包交代 ⇒ 清单 D-52）：`tests/fixtures/threaddump/` 的 **11 个目录全名为 `jdk21-darwin-arm64`**（本轮 `ls` 实测，无 `jdk8-*`），本包不消费 Rosetta x86_64 样本——§4 那条 Rosetta 提及说的是夹具采集背景，不是本包的验收输入。同时不得把 GD-S06 / GD-S07 的锁证据结论外推到 x86 硬件或其他 JDK 版本（R-36 / R-38 / R-40）。

## 8. 验收结论

**ACCEPTED**（带 §7 限制）。判定关键在 §16.1 第 5 条与 §16.3 第 5/7 条：本包的价值不在「解析出锁」，而在三条负面约束全部可执行——负控制线程不进候选、缺字段不编造、单次 dump 只出候选；并有四路 `-l` 单变量对照样本把「无锁信息 ≠ 无锁持有」这一误读钉死。§7 第 3 条是唯一未闭环项（采集侧接线），已保留在 R-31 而非关闭。
