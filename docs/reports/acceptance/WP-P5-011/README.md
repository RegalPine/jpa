# WP-P5-011 GC 效率分析 —— 验收证据

依据 `JPA-09-002` §16.2；包名以该规范 §10 `JPA-WP-P5-011`（GC 开销、频率和回收效果分析）为准。规范来源 `JPA-04-006` §5~§6、计划硬纪律（**相关性 ≠ 因果**）。

## 1. 代码版本

Git `3327fc0`（main）+ Stage 7 未提交工作区改动，workspace `0.5.0`。实现位于 `crates/analysis-gc/src/efficiency.rs`（Overhead = STW 时间占比 / GC 频率 / 回收效果 / **与 CPU·线程·延迟的关联**——只到「同时窗共现 + 证据引用」，因果断言一律拒答；跨域读 profile 数据只以 domain 对象为参数，**绝不 `use jpa_analysis_memory::` 或 `use jpa_analysis_cpu::`**，JPA-09-003 §5.3）与 `src/diff.rs`（GC 前后 / 两个窗口差分，入口第一参数强制 `ComparabilityVerdict`，`NotComparable` 只出结论不出数字——复用 P4 `visualization/src/diff.rs` 范式）。

## 2. 构建结果

唯一 P5 门禁轮 `docs/reports/evidence/20261203T013941Z/`。本包直接目标：**`jpa_analysis_gc` lib 15 passed**（efficiency 3 + diff 5 + lib 3 在内）+ CLI 黑盒 `gc_report_markdown_never_merges_families`。全库同轮 **1991 passed / 104 目标 / 5 ignored / 0 failed**。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 空语义 | `empty_events_returns_zero_window`、`family_acc_none_when_window_missing` | 空事件返回零窗口；缺窗口的分族累计是 None 不是 0 |
| **因果纪律** | `cross_domain_correlation_carries_disclaimer` | 跨域共现输出**必带免责声明**（相关性 ≠ 因果的机械可检形式） |
| 不可比拒绝 | `not_comparable_verdict_returns_no_numbers_at_all` 同款：`not_comparable_verdict_returns_no_numbers` | `NotComparable` 判定下差分**零数字**（只出结论） |
| 降级可比 | `normalization_required_still_allows_numbers_per_domain_semantics` | 需归一化时按 domain 语义仍可出数（verdict 中间档不误伤） |
| 正常差分 | `comparable_yields_delta_per_field`、`missing_pair_yields_none_delta` | 可比时逐字段 delta；缺配对字段的 delta 是 None 不是 0 |
| 摘要文本 | `summarize_arm_has_readable_text` | 分臂摘要有可读文本（报告层不断言数字缺失态） |
| CLI 出口 | `gc_report_markdown_never_merges_families` | Markdown 报告**永不合并收集器族**（分臂纪律在报告层复检） |

## 4. 测试数据版本

构造事件序列（efficiency/diff 内联测试）+ `tests/fixtures/` 合成 GC Log（CLI 黑盒）。差分不可比负例 ≥ 半数（plan Stage 6 要求）：5 例中 `not_comparable` / `normalization_required` / `missing_pair` 三例是负例或边界（≥ 半数达标）。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline --workspace --all-features`（门禁轮 04 步）。

## 6. 性能数据

效率指标是窗口聚合，规模档无独立实测（同 **D-90**）。Overhead 的分母（STW 时间）来自 GC 日志自报 pause 字段，**不外推**到无 pause 记录的窗口。

## 7. 已知限制

1. **跨域关联只验证过「构造面」**：`cross_domain_correlation_carries_disclaimer` 用构造的共现事件验证免责声明存在——真实 CPU profile 与 GC 日志的**同窗对齐**无真实数据案例（GD-S* 只有 GC 日志单面，⇒ D-89 族）。
2. **回收效果指标依赖 GC 前后堆占用自报**：日志缺 `before/after` 字段时回收效果为 None（不推断）。
3. `diff.rs` 的窗口差分要求两窗显式声明窗口，隐式窗口（相邻 GC 间隔）不自动配对。

## 8. 验收结论

**ACCEPTED（带 §7 限制）**。判定关键在 §16.3 第 5/6/7 条：因果免责声明机械可检、不可比零数字、缺字段 None 三态、负例 ≥ 半数四条全达标；跨域禁边（不 use 兄弟 analysis crate）由 `crate_does_not_reach_sibling_analysis_crates` 与 `the_source_scan_is_not_vacuous`（`analysis-gc/src/lib.rs` 内联）钉住。零新增外部依赖。
