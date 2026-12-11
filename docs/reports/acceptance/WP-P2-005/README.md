# WP-P2-005 Trace 基础模型 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-005`：Trace、Span、Span Context、Parent Relation、Span Link。规范来源 `JPA-02-008`。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/domain/src/trace.rs`（`ParentState` 见 :494、`SpanLink` :672、`SpanContext` :918）；落库通道为 `trace` / `span` 两表映射。

## 2. 构建结果

五步门禁 PASS（`docs/reports/evidence/20261129T153953Z/`）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 契约 | `wp_p2_005_trace_and_span_roundtrip` | Trace / Span / TraceIdentity 往返；`Span::duration_is_cpu_time()` 断言为 **false**（§5.6：Span Duration 是墙钟时间，不是 CPU 时间） |
| 基数 | `trace_enumerations_are_frozen` | Span Kind / 状态 / 父关系枚举与规范原文同名同数 |
| **集成** | `wp_p2_005_trace_and_span_roundtrip_through_sqlite` | Trace 与 Span 写入 SQLite 读回 `==`；`start_time` / `end_time` / `duration_ns` 三列真实存在 |
| **集成（语义负例）** | 同上：`parent_state` 列断言 | `PARENT_UNKNOWN` 与 `ROOT` 落的是不同标签——「不知道父是谁」不得被写成「没有父」 |

实现清单五项对照：Trace（`Trace{trace_id, identity}`）、Span（`Span{span_id, trace_id, start_time, kind, ...}`）、Span Context（`SpanContext`）、Parent Relation（`ParentState`，含 `ROOT` / `PARENT_UNKNOWN` / 已知父三态）、Span Link（`SpanLink`）；`TraceIdentity::from_external(trace_id, "4bf92f3577b34da6a3ce929d0e0e4736")` 保留外部 W3C traceparent 原串，不把它当作内部身份。

## 4. 测试数据版本

夹具：W3C 风格外部 trace id `4bf92f…4736`（取自 OTel 规范示例）、`SpanKind::Server`、时长以纳秒落列。合成 OTLP 数据见 POC-06 结论（`TRACE_SPAN` 只证明模型可容纳，不作 Golden 验收）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-data-access --all-features`。

## 6. 性能数据

未做基准。跨源 Trace 关联的窗口查询性能见 WP-P2-013 与 `crates/query/tests/cross_source.rs`（16 用例 0.18 s）。

## 7. 已知限制

1. **无真实 OTLP/Jaeger 数据源验证**：`JPA-POC-06` 已判定 GD-P20 为 synthetic OTLP，故 Span Link 与跨进程上下文的**互操作正确性**只到「模型可容纳 + 落库无损」，未到「与第三方 trace 系统对得上」。这是 POC-06 既有 `PASS` 结论里的同一限制，未在本轮改变。
2. `span_id_external` 保留外部 ID，但双向映射表（external ↔ internal）只在单来源内成立，跨来源同名外部 ID 不自动合并（需 WP-P2-013 的身份关联）。
3. 未实现采样决策与尾采样策略（属 `JPA-03-009` 采集层，P7 范围）。

## 8. 验收结论

**ACCEPTED**。五项清单均有类型与断言；两条最容易失真且无法事后补救的语义——「Span 时长是墙钟不是 CPU」与「父未知 ≠ 无父」——分别由单元测试和**库层断言**锁住，符合 §16.3 对关键语义一致性的要求。§7 第 1 条与 POC-06 一致，登记为限制而非已验证能力。
