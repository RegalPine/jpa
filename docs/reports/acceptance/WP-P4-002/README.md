# WP-P4-002 Profile Parser —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §9 `JPA-WP-P4-002`（解析 Sample、Stack、Frame、Weight 和 Thread）为准。规范来源 `JPA-07-004` §8、`JPA-02-003` §18（尤其 §18.4 六条：推断帧不得伪装直接采集、语义不得按字段名判定）。

## 1. 代码版本

Git `f35bc41`（main）+ P4 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/parser-profile/`（新建 crate，2 905 行 src / 6 文件）：`detector.rs` 371、`grammar.rs` 277、`frames.rs` 367、`normalizer.rs` 718、`parser.rs` 529、`tests.rs` 507（经 `lib.rs` 的 `include!` 拼回，既有约定）。依赖块逐字照抄 `parser-thread-dump`：**只有** `jpa-kernel` + `jpa-parser-core` + `sha2`。注册点在组合根 `crates/data-format/src/builtin.rs`（第 4 个解析器），门面重导出在 `data-format/src/lib.rs:106-109`。

## 2. 构建结果

唯一 P4 门禁轮 `docs/reports/evidence/20261202T054051Z/`。本包直接目标：**`jpa_parser_profile` lib 63 passed**、`jpa_data_format/tests/fixtures_real.rs` + `tests/facade.rs` 无回归；架构守护 `crates/application/tests/architecture_guard.rs` 同轮 PASS（成员名单 21 包、`parser_crates_do_not_reach_each_other_or_the_storage_layer` 覆盖 `jpa-parser-profile`）。全库同轮 1 843 / 95 / 5 ignored / 0 failed。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 识别（六级） | `detect_accepts_collapsed_and_rejects_foreign_text`、`html_variant_is_refused_instead_of_being_misparsed_as_collapsed`、`non_utf8_head_is_refused_without_lossy_claim` | 决定性证据是「每行 `f1;…;fn weight` 且权重可解析、分号深度一致」的**结构证据**；`ParserDescriptor` 显式声明 html 未支持，因此不会把 html 当 collapsed 硬解；非法 UTF-8 头直接拒而非 lossy 后假装解析成功 |
| 能力属实 | `descriptor_declares_only_capabilities_the_implementation_has`、`format_registration_matches_the_descriptor`、`parser_is_registry_shaped_and_send_sync` | 描述符声明与实现一致（`JPA-07-004` §4.3）；注册形状由守护用例而非口头约定钉住 |
| 结构事实 | `parse_records_every_structural_fact_of_the_mini_profile`、`deep_and_recursive_chains_are_distinguished`、`recording_is_the_last_record_and_the_session_the_first`、`every_sample_references_a_stack_that_was_emitted_before_it`、`repeated_chain_reuses_one_stack_record` | Session / Recording / Stack / Sample 四类 record 齐备且顺序可依赖；递归与深栈是两件事；同链复用一条 `STACK_TRACE`（批量去重） |
| 帧形态证据 | `frame_kind_counts_reach_the_stack_record` | Java / native（`[kernel]`）/ inline 只标**证据**，不猜语义（§18.4-6） |
| 声明 × 降级 | `undeclared_profile_type_degrades_the_report_and_never_becomes_cpu`、`declared_thread_prefix_moves_the_head_out_of_the_stack`、`without_a_declaration_the_head_stays_a_frame_and_attribution_is_undecided` | §8.4「不得按字段名判定语义」：未声明即保持未知并把降级写进 `confidence_limit`；`-t` 前缀只有在声明后才从栈里剥出 |
| 畸形与记账 | `zero_and_illegal_weights_are_visible_not_silently_repaired`、`malformed_and_comment_lines_survive_as_raw_text`、`garbage_input_is_refused_by_parse_not_returned_as_empty_success`、`report_confidence_limit_follows_a_fixed_precedence`、`payload_weights_are_carried_as_i64_and_absent_when_illegal` | 三档 `OutcomeCounts` + `ParseReport.confidence_limit` 表达部分失败，**不用 `Ok` 掩盖**；非法权重是「可见」而不是被修成 0 |

## 4. 测试数据版本

正例基线 `tests/fixtures/profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed`（860 B / sha256 `366eb413…` / 17 行）与 `GD-P13-…-wall/raw/wallclock.collapsed`（152 B / `d1eefdc6…` / 7 行）；负例基线 `poc/poc-05-profile/fixtures/handcrafted/hc-01~hc-05`（inline+native / 截断不可走 / 线程名前缀 / 畸形集 / wall）。fuzz 侧 22 条种子由 `fuzz/seed-corpus.sh` 唯一决定，逐条溯源见 `fuzz/corpus/README.txt`（⇒ `docs/reports/fuzz/P4-Fuzz-基线.md` §3）。

**Mock/合成数据的角色（§16.3）**：本包的输入**全部是磁盘上的真实字节**（GD-P12/P13 虽为合成 collapsed，但它们是 collapsed 这一格式的正常路径产物，且期望值来自与解析器无关的独立算法 `tests/fixtures/scripts/verify.sh` 的 `compute_metrics`）。§16.3 第 4 条「使用 Mock 数据替代真实格式验证」在本包上的实际约束是：**没有任何用例拿 `Sample`/`Stack` 构造好的对象反向喂给解析器**——解析器的输出只能是 `ParsedRecord`。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-parser-profile --all-features`。无 async-profiler 二进制、无 JDK 侧新采集（同 WP-P4-001 §5）。

## 6. 性能数据

同轮日志：`jpa_parser_profile` lib 63 用例合计 **0.01 s**（夹具为 KB 级）。大规模流式上界不在本包测：`crates/analysis-cpu/tests/resource_budget.rs` 与 POC-10 的 1k/10k/100k/1M 档承担；解析侧内存上界由 `BatchWriter` 流式交付 + `parser.rs` 的 sink 边界保证（`debug_counts_agrees_with_the_sink_bound_path` 钉住计数与 sink 边界一致）。

## 7. 已知限制

1. **只认领 collapsed**（+ 可选 stack 多行）：async-profiler 的 `.html`、JFR `.jfr` 不在本解析器范围（`.jfr` 属 `parser-jfr`，其 `jdk.ExecutionSample` 臂由 WP-P4-001 收敛进同一模型）。
2. **事件类型与权重单位必须由调用方声明**（§7 同 WP-P4-001 第 2 条）：`with_profile_type` / `with_weight_unit` / `with_thread_prefix` 三个旋钮是解析语义的第二输入源，缺省即降级而非猜测。
3. **无真实 profiler 产物**（⇒ 清单 §3 的 POC-05 CONDITIONAL 判定与偏差 **D-55**）：`-d` 时间戳前缀等 async-profiler 变体只在构造件上验证过形状。
4. `pp_issue_never_collides_with_spec_codes` 只保证本包 issue 码与规范码不撞，不代表码表已对外冻结。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：畸形、截断、非法 UTF-8、非法权重、超深链、注释行六类异常路径各有独立用例且都有「可见 / 被拒 / 记账」的显式断言，不存在「只验正常路径」；产物逐记录带 `SourceReference`，可回溯到字节偏移（继承 P2 的 10 字段溯源契约）。零新增外部依赖（`--offline` 全程），依赖块与禁边由架构守护双向守住。
