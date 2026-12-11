# WP-P1-003 统一错误体系 —— 验收证据

依据 `JPA-09-002` §16.2；范围 `JPA-09-003` §9（§9.1 ErrorKind / §9.2 ErrorContext / §9.3 PartialResult）+ `JPA-06-002` §23.1 退出码。

## 1. 代码版本

Git `37b6c80` + 未提交工作区改动。实现位于 `crates/kernel/src/error.rs`。

## 2. 构建结果

`fmt / check / clippy -D warnings / build --release` PASS（`docs/reports/evidence/20261128T233344Z/`）。

## 3. 测试报告

计入 `jpa-kernel` 的 **79 passed**。错误体系专项断言：`ErrorKind` 11 值、`ErrorContext` 六项（operation/datasource/target/task_id/module/diagnostics）、`PartialResult { completeness, failed_units, affected_range, reasons, usable }`、`ErrorKind → CLI 退出码` 映射覆盖 `JPA-06-002` §23.1 的 0..18 共 19 个码值且每个码值唯一归属。

## 4. 测试数据版本

退出码表取自 `JPA-06-002` §23.1；`ErrorKind` 取值取自 `JPA-09-003` §9.1；禁止携带完整命令行与环境变量的规则取自 `JPA-02-002` §21.2。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-kernel --all-features`。

## 6. 性能数据

未计量（错误构造不在热路径）。CLI 侧端到端耗时随 WP-P1-009 的 parity 用例一并验证。

## 7. 已知限制

1. 错误消息模板未做 i18n（当前仅中文摘要）。
2. `partial` 结果的聚合语义在多来源并行失败场景尚未实测（属 WP-P2 解析器范围）。

## 8. 验收结论

**ACCEPTED**。验收标准「各核心模块不直接暴露不稳定的底层错误类型」由架构事实佐证：`domain/kernel/task/application/app-cli/app-desktop` 的对外签名统一返回 `JpaError`，rusqlite/serde/io 的底层错误经 `with_cause` 包链而非直传；退出码映射为查表实现并被 CLI 复用。
