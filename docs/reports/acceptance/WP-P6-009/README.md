# WP-P6-009 OTLP 数据接入 —— 验收证据

依据 `JPA-09-002` §16.2；包名取该规范 §11 `JPA-WP-P6-009`（建立 Trace 和 Span 统一模型的输入适配）。规范来源 `JPA-03-009` OpenTelemetry 集成规范、`JPA-07-004` 解析器技术规范、`JPA-02-008`。

## 1. 代码版本

Stage 3 commit `1fcb509`（main）；`parser-core` 侧 `TraceSpanPayload` 扩展同批。实现位于 `crates/parser-otel/`（6 模块 / lib 83 例）：`wire.rs` protobuf reader、`messages.rs` OTLP Trace 字段号表、`json.rs` proto3 JSON 映射、`detector.rs` 内容证据双门槛、`normalizer.rs` → IR 载荷。**O3 裁定：自研解码，零新增外部依赖**（不引 `prost` / `opentelemetry-proto` / `tonic` / `protoc`，⇒ D-93）。

## 2. 构建结果

唯一 P6 门禁轮 `docs/reports/evidence/20261203T161148Z/`。本包直接目标：**`jpa_parser_otel` lib 83 passed** + `tests/real_dump.rs` 7 例 + `tests/gd_p20_regression.rs` 7 例 + `tests/fuzz_regressions.rs` 7 例 = **104**；`jpa_data_format` 门面重导出 + fuzz 第 6 目标 `parse_otel`（`FUZZ_TARGETS` 5 → 6，`quality-gate.sh` 加集合相等断言）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 双门槛识别 | `json_arm_claims_only_when_both_gates_hold` / `protobuf_arm_needs_the_whole_chain` | 内容证据 + 必需字段回读**两门槛同时成立**才认领，缺一不认领 |
| 不误标 | `empty_and_text_inputs_are_never_claimed` / `detect_rejects_inputs_it_cannot_claim` | 空件与纯文本永不认领；判「不识别」而不是猜格式 |
| 编码不互相兜底 | `json_input_is_not_fallen_back_to_protobuf` | JSON 解不动**不得**退回 protobuf 再试（防止把 A 格式误读成 B） |
| 反喂负例 | `thread-dump` 侧 §16.4 反喂（Stage 3 交付） | 把 OTLP 喂进 thread-dump 检测器必须仍判不匹配 |
| 未知字段保留 | `numbers_outside_the_table_are_kept_as_unknown_not_rejected` / `unknown_json_keys_are_counted_not_dropped` / `container_level_unknown_fields_roll_up` | 表外字段号与未知 JSON key 计数保留并上卷，**绝不误读成零值** |
| 零号字段 | `zero_field_number_is_malformed_varint` | 字段号 0 是非法 varint，不当作合法缺省 |
| 上限护栏 | `declared_length_beyond_the_cap_never_allocates`（`tests/fuzz_regressions.rs`） | 声明长度超上限时不分配内存（防 OOM 攻击面） |
| 深度有界 | `nesting_depth_is_bounded_not_exhausted` / `nesting_depth_matters_more_than_key_names` | 嵌套深度是硬护栏，比 key 名字更有判定力 |
| id 语义 | `base64_accepts_std_and_url_alphabet_but_not_junk` / `hex_decode_rejects_odd_length_and_junk` / `id_style_is_hex_before_base64` / `empty_parent_span_id_is_root_not_zero_id` | base64/hex 双臂、非法不 panic、空 parent 是根而非 0 号 id |
| 时间缺失 | `missing_times_stay_absent_not_zero` | 缺 start/end 保持缺席，绝不默认 0 |
| 枚举分档 | `span_kind_distinguishes_unknown_from_unspecified` / `unknown_kind_lands_unknown_not_unspecified` | UNKNOWN 与 UNSPECIFIED 分立，不互相顶替 |
| 部分成功 | `lenient_decode_rejects_per_span_and_keeps_the_rest` / `rejects_are_carried_out_alongside_kept_records` | lenient 模式逐 Span 拒绝并保留其余，拒绝原因随结果输出 |
| Metrics/Logs | `metrics_and_logs_signals_are_counted_as_unsupported` / `metrics_and_logs_only_reject_names_the_signal` | 非 Trace 信号显式 Unsupported 计数并点名信号（本轮不做其解码，O1 冻结项） |
| 真实双臂对账 | `real_dump.rs::gd_p25_json_arm_matches_golden_number_by_number` / `parse_reports_the_same_numbers_as_census_on_real_files` | 与 `tests/fixtures/scripts/otlp-census.py` 独立清单器**双臂同数**（第三只眼，⇒ R-63/R-64 防线） |
| 截断窗口 | `truncated_protobuf_window_is_reported_not_claimed` / `validate_estimates_only_when_the_window_is_not_truncated` | 截断只报「不认领」，估算值不冒充完整读数 |
| 能力声明 | `capability_claim_matches_delivered_code` | 对外能力声明与实际交付代码一致（防文档超前） |

## 4. 测试数据版本

五件 OTLP 夹具入库（`GD-P25` JSON / `GD-P26~P29` protobuf 与变体，各带 `meta.yaml` sidecar）；`tests/fixtures/INDEX.csv` **55 → 60 行**；`bash tests/fixtures/scripts/verify.sh --index` rc 0；fuzz 语料 `fuzz/corpus/parse_otel/`（`seed-corpus.sh` 唯一生成器）。

## 5. 测试环境

Darwin 26.7.3 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`；`protoc 35.1` 在本机但**不参与构建**（不产 `build.rs`，Assumptions 第 3 条）。

## 6. 性能数据

单遍流式 reader + 上限护栏；`GD-P25`（180 Span）解码为毫秒级但**未做 10⁵ Span 实测曲线**（同 D-90 族）。fuzz 侧的 exec/s 与覆盖率见 `docs/reports/fuzz/P6-Fuzz-基线.md`。

## 7. 已知限制

1. **字段号表是人工转写**：`messages.rs` 的号码表源自 `trace.proto` 转写，存在与真实 SDK 漂移的风险（⇒ **R-63**；缓解是 `otlp-census.py` 独立清单器 + `chain_table_matches_the_protobuf_number_table` 交叉断言）。
2. **无真实 OTel SDK 导出件**：全部双臂数据来自 POC-12 自产，异厂商 SDK 的字段使用面未验证。
3. Metrics / Logs 只计数不解码；OTLP/gRPC 与 HTTP receiver 属 P7（明确不做）。
4. `first_round_defect_number_surfaces_as_unknown_not_empty_attrs` 记录了首轮字段号写错（9/11/13/15）的教训——该用例是把回归钉住，不是当前缺陷。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。误识别、零值伪造、超上限分配、非法 base64/hex panic 四条本包最大风险面各有显式用例，且与独立清单器双臂同数（不靠被测实现自证）。满足 §16.3 第 4/5/6/7/8 条。零新增外部依赖（O3）。
