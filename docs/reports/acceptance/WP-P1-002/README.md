# WP-P1-002 基础类型系统 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-005` §4.2 WP-P1-002（ID / Timestamp / Duration / DataSize / Confidence / Severity / Provenance）。

## 1. 代码版本

Git `37b6c80` + 未提交工作区改动。实现位于 `crates/kernel/src/{id,timestamp,duration,datasize,confidence,severity,provenance,source,version,paging}.rs`。

## 2. 构建结果

`fmt / check / clippy -D warnings / build --release` 四步 PASS（`docs/reports/evidence/20261128T233344Z/0{1,2,3,5}-*.log`）。

## 3. 测试报告

`jpa-kernel` 单元测试 **79 passed / 0 failed**，覆盖：`define_id!` 生成的 10 类 ID（UUIDv7）、Timestamp 八字段与 RawUnit 7 值 / TimeScale 8 值、`compare()` 三态（可比较 / 已映射可比较 / 不可确定）、Duration i64 纳秒 checked 运算溢出边界、DataSize 1024 基数与 human Display、Confidence ∈[0,1] 与五档边界（0.90/0.75/0.50/0.25）、Severity 六值、Provenance + SourceMetadata 五类版本、serde 往返。

## 4. 测试数据版本

序列化必须带单位与时间尺度标签、禁止裸整数（`JPA-09-003` §8.2/§8.3）——由 serde 往返用例断言；边界值取自 `JPA-02-011` §5.2/§5.3 与 `JPA-02-010` §19.2。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-kernel --all-features`。

## 6. 性能数据

未做微基准（类型均为用户态 struct/enum，无热路径实测需求）。登记为已知限制。

## 7. 已知限制

1. `Timestamp::compare()` 的跨钟域换算目前只覆盖 epoch 墙钟与 JVM 相对时钟（uptime）两类映射，PTP/NTP 校正状态未建模。
2. 无微基准，序列化开销未量化。

## 8. 验收结论

**ACCEPTED**。验收标准「统一类型具有明确单位、序列化规则和边界检查」由 79 个单测逐条实证（含溢出边界与跨尺度不可判定路径），满足 §16.1 第 3/7 条，且不属于 §16.3「仅通过单元测试」——该类型同时被 task/application/CLI/Desktop 与两个 PoC 实际消费。
