# WP-P2-002 线程与方法基础模型 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单 §7 `JPA-WP-P2-002`：Thread / Platform Thread / Virtual Thread / Carrier Thread / Class / ClassLoader / Method / Method Identity。规范来源 `JPA-02-006`、`JPA-02-007`。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/domain/src/{thread,class,method}.rs`；落库通道 `crates/data-access/src/entity_store.rs`（`thread` / `class_definition` / `method_definition` 三表）。

## 2. 构建结果

五步门禁 PASS；`clippy --workspace --all-targets --all-features -- -D warnings` 零告警（`docs/reports/evidence/20261129T153953Z/`）。

## 3. 测试报告

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 契约 | `wp_p2_002_thread_class_method_roundtrip` | Thread/ClassLoader/Class/Method 四对象 serde 往返 + 版本可读 |
| 基数 | `thread_class_method_enumerations_are_frozen` | 线程状态/类型、类与方法枚举与规范原文同名同数 |
| 单元语义 | `thread.rs:500` 断言组：`ThreadType::Virtual.has_carrier()` 为真、`Platform` 为假 | 载体关系按线程类型区分，不是所有线程都挂 carrier |
| **集成** | `wp_p2_002_thread_class_method_roundtrip_through_sqlite` | 三对象写入 SQLite 后读回 `==`；`thread_type` 落 `VIRTUAL` 标签、`method_name` 落 `placeOrder` |
| **集成（负例）** | 同上：`java_state` 断言为 `FieldValue::Null` | JPA-02-006 §4.2：无观测时 Java 状态必须是 NULL，不得兜底成某个状态 |

实现清单八项对照：Thread（`ThreadId{jvm_instance_id, jvm_thread_id, thread_type, native_thread_id}`）、Platform / Virtual（`ThreadType::{Platform,Virtual}`）、**Carrier Thread**（`thread.rs:431` `carrier_thread: ThreadId`，承载关系带时间范围；§6.5 第四类「无法确认原因的 Carrier 占用」为显式变体而非猜测）、Class（`Class` + `ClassIdentity{jvm_instance_id, class_loader_id, internal_name, definition_version}`）、ClassLoader（`ClassLoader`）、Method（`Method`）、Method Identity（`MethodIdentity{class_identity, name, descriptor}`）。

## 4. 测试数据版本

夹具：`com/foo/OrderService`（含加载器身份）、方法 `placeOrder(Lcom/foo/Request;)Lcom/foo/Result;`、虚拟线程 `jvm_thread_id=42 / native=4200`。schema 版本 1 / 契约版本 `1.0.0`。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-data-access --all-features`。

## 6. 性能数据

未做基准。P2 阶段无栈展开/符号解析热路径，相关开销在 P4（`JPA-04-002`）随火焰图实测。

## 7. 已知限制

1. `ClassLoader` 与 `Stack/StackFrame` 未提升为独立列：`class_loader_id` 只在 `Class` 的 `ClassIdentity` 内，`stack_frame`/`stack_trace` 表由 WP-P2-009 的列式侧承载，本包不重复建模。
2. 同名类在不同加载器下的冲突只做**身份区分**（`class_loader_id` 参与身份），不做加载器委托链解析——后者属 P5 `JPA-04-004`。
3. 未实装 JVMTI 侧的类重定义（`definition_version` 只是字段占位，无重定义事件来源）。

## 8. 验收结论

**ACCEPTED**。八项实现清单全部有具名类型与断言；线程/类/方法三类对象经真实 SQLite 往返；「未观测不得兜底」这一最容易被抹平的语义在库层被断言为 NULL，属 §16.3 要求的关键语义一致性证据。限制项（加载器委托、类重定义）超出本 WP 清单范围，不作为拒绝理由。
