# WP-P5-001 HPROF 文件结构解析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-001`（文件头、Record、Segment 和 Identifier）为准。规范来源 `JPA-03-007` §3.2–§3.4、`JPA-07-004` §6.1（六级识别）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/parser-hprof/src/` 的 `detector.rs`（六级识别，决定性证据 = 文件头魔数 `JAVA PROFILE 1.0.[0-3]` + NUL + `identifier_size ∈ {4,8}` + 首记录 tag/length 自洽）与 `identifier.rs`（宽度取自 header，不固定 32/64 位）。依赖块只有 `jpa-kernel` + `jpa-parser-core`；注册点在组合根 `crates/data-format/src/builtin.rs`（第 5 个解析器），门面重导出在 `data-format/src/lib.rs`。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`（`scripts/quality-gate.sh --offline --fuzz`）。本包直接目标：**`jpa_parser_hprof` lib 22 passed** + `jpa_parser_hprof/tests/real_dump.rs` 6 passed；架构守护 `crates/application/tests/architecture_guard.rs` 10 例同轮 PASS（成员名单 21 → **24** 包）。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 头部识别 | `all_four_documented_header_versions_are_recognised`、`header_keeps_all_three_documented_fields` | 四个文档化版本（1.0.1~1.0.3 全表）都认领，三字段（version / identifier size / start ms）全保留 |
| 拒绝面 | `a_non_hprof_head_is_rejected_as_invalid_format_not_as_a_failure`、`a_truncated_header_does_not_panic_and_is_not_a_match` | 非 HPROF 头是「InvalidFormat」不是「崩溃」；截断头不 panic 且不冒充匹配 |
| 实验认领 | `an_unlisted_version_tail_is_claimed_at_experimental_not_rejected` | 未列出版本尾走 Experimental 认领，不静默拒绝（六级识别的中间档） |
| 能力属实 | `declared_capabilities_are_exactly_what_stage_3_does`、`every_declared_version_matches_the_header_table_and_is_deduped` | `ParserDescriptor` 声明与实现一致（`JPA-07-004` §4.3），版本表去重 |
| Identifier 宽度 | `identifier_size_other_than_4_or_8_is_not_defaulted`、`widths_drive_every_id_read_cross_width`、`cross_width_dumps_yield_the_same_object_table` | 4/8 之外的值显式 Unsupported 不静默默认（§3.3 原文）；跨宽度回归：同一对象表在 id4 与 id8 下等价 |

## 4. 测试数据版本

正例基线 `tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof`（12 014 B / sha256 `6b3714cf72e60d2d`）与 `synthetic-h0-id4.hprof`（8 338 B / `5497efe5d141237e`，跨宽度臂）；真实双臂 `tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-*.hprof` 与 `heap-jdk8-*.hprof`（四份，`heap-jdk21-default.hprof` sha256 `be0ae7103fbc253c`）。fuzz 侧 hprof 语料 20 条由 `fuzz/seed-corpus.sh` 唯一决定，逐条溯源见 `fuzz/corpus/README.txt`（⇒ `docs/reports/fuzz/P5-Fuzz-基线.md` §3）。**Mock/合成数据的角色（§16.3）**：解析器输入全部是磁盘字节，没有任何用例拿构造好的 domain 对象反向喂给解析器。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。无 JDK 侧新采集（GD-P10 双臂 dump 为 Stage 0 已采集固定件）。

## 6. 性能数据

同轮日志：`jpa_parser_hprof` lib 22 用例合计 **0.00 s**（夹具 8~12 KB）。大规模流式上界不在本包测：POC-04-scale h2/h3/h4 与 `POC-04-08-scale` 承担；解析侧内存上界由 `stream.rs` 资源预算保证（§7 个杠杆全接线，`declared_length_larger_than_file_does_not_allocate_a_huge_buffer` 钉住声明长度不做预分配）。

## 7. 已知限制

1. **扩展名 `["hprof"]` 只是弱证据**（`detector.rs` 沿用 descriptor 既有登记）：决定性判据是结构证据，扩展名不参与认领判定（六级识别的既定语义）。
2. **1.0.1 之前的版本尾**未出现于任何夹具，Experimental 档只在构造件上验过（⇒ D-89 族的真实数据限制，同 P4 D-55 口径）。
3. 头部三字段中的 start ms 不做时区/时钟推断，原样透传。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：非 HPROF 头、截断头、未列出版本、非法 identifier size 四类异常路径各有独立用例且都有「被拒 / 降级 / 显式 Unsupported」的显式断言；跨宽度回归（id4 vs id8 同一对象表）是本包的结构性验收锚点。零新增外部依赖（`--offline` 全程），禁边由架构守护双向守住。
