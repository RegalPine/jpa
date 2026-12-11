# CPU 采样分析层（EPIC-P4-02 / WP-P4-004~006）

`jpa-analysis-cpu` 是 P4 的第一个 analysis crate，落地计划 §Stage 3：

| 模块 | 工作包 | 内容 |
|---|---|---|
| `context` | WP-P4-004 | `AggregationContext` 构造 + 加性 wrapper（一切求和必经 `may_sum_with`） |
| `aggregate` | WP-P4-004 | 线程 / 方法 / 栈 / 时间窗四维分片，`absorb` + `merge` 幺半 |
| `metric` | WP-P4-005 | Self / Total / Self% / Total% + 归一化，口径引用 `ProfileMetric::caveat()` |
| `hotspot` | WP-P4-006 | 热点线程 / 方法 / 类 / 调用栈 Top-N（固定堆选择） |
| `quality` | WP-P4-003 | 丢样 / 时间异常 / 栈缺失 / 权重异常四维检测 |

依赖面锁死为 `jpa-kernel` + `jpa-domain` + `serde`：不碰 `parser-*`、不碰
`jpa-analysis-method`（JPA-09-003 §5.3 禁 Analysis A→B 私有实现）、不碰入口 crate。
本目录当前是脚手架，算法在 Stage 3 落地。
