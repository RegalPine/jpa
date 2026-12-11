# WP-P2-001 JVM 与运行环境模型 —— 验收证据

依据 `JPA-09-002` §16.2；实现清单取自同规范 §7 `JPA-WP-P2-001`：JVM Instance / JVM Environment / JVM Version / JVM Vendor / Process / Runtime Capability。规范来源 `JPA-02-002`、`JPA-02-012` §24。

## 1. 代码版本

Git `7b52afaf2f2a5c10a23722e72ef3215b107e679`（main）+ 未提交工作区改动，workspace `0.3.0`。实现位于 `crates/domain/src/{application,jvm,process,environment,capability}.rs`；落库通道 `crates/data-access/src/entity_store.rs`。

## 2. 构建结果

`fmt / check / clippy -D warnings / test / build --release` PASS（`docs/reports/evidence/20261129T153953Z/`，定稿轮全库 1123 passed / 0 failed；最终交付态为 **1 144 passed**——增补轮 1 140（`20261130T010659Z`）+ §24.2 溯源字段补全 +3（`POST-DOCS-VERIFY.txt` §8）+ WP-P2-011 部分交付修复 +1（同文件 §9），增量均来自 WP-P2-006/009/010/011，本 WP 的用例数未变）。

## 3. 测试报告

三层证据，共 **13 个直接相关用例**：

| 层次 | 用例 | 证明内容 |
| --- | --- | --- |
| 契约（serde） | `wp_p2_001_identity_objects_roundtrip`、`wp_p2_001_jvm_and_process_roundtrip`、`wp_p2_001_environment_objects_roundtrip` | Application/Deployment/DeploymentUnit/JvmInstance/Process/Host/Container/JdkDistribution/JvmImplementation/RuntimeConfiguration/RuntimeEnvironment/EnvironmentSnapshot 序列化往返无损且 `schema_version` 可读 |
| 基数守护 | `identity_and_environment_enumerations_are_frozen`、`identity_relation_table_matches_jpa_02_002_s18_1`、`capability_inventory_matches_adr_003_and_poc_02` | 枚举与 §18.1 十三条身份关系表、ADR-003 能力清单一一同名同数 |
| **集成（真实 SQLite）** | `wp_p2_001_identity_objects_roundtrip_through_sqlite`、`identity_objects_are_findable_by_promoted_column` | 六类对象写进 `application/deployment/jvm_instance/process/host/container` 四十三张领域表中的对应表，读回 `==` 原对象；`host_name`、`cpu_count`、`java_version`、`pid` 等提升列在库里真实存在且可等值过滤 |

实现清单六项对照：JvmInstance（`jvm.rs:186`）、JVM Environment（`RuntimeEnvironment` + `JavaEnvironment`）、JVM Version（`JdkVersion` 多分量：specification/feature/update/build，不用 `1.8`/`17` 单串）、JVM Vendor（`JdkDistribution` + `JvmImplementation`/`JvmImplementationKind`）、Process（`Process` + `ProcessIdentity` 含 `PidNamespace` inode）、Runtime Capability（`CapabilityState::ALL.len() == 7`，`capability.rs:417`）。

## 4. 测试数据版本

夹具为构造的领域对象实例（`order-service` / `prod-cn-east` / JDK `21.0.2+13` / PID 4321 / pidns inode 4026531993），落库目标 schema 版本 `SUPPORTED_SCHEMA_VERSION = 1`，对象契约版本 `jpa_domain::SCHEMA_VERSION = "1.0.0"`。

## 5. 测试环境

Darwin 25.6.0 arm64；rustc 1.99.1；`cargo test --offline -p jpa-domain -p jpa-data-access --all-features`。集成用例在 `tempfile::TempDir` 上建立真实工作区布局并打开真实 SQLite。

## 6. 性能数据

未做量化基准：P2 无查询负载可对空领域模型压测。`entity_store` 14 用例合计 0.25 s，可作为「单对象写读对账」的开销量级参考，不作为性能指标。

## 7. 已知限制

1. **六类身份对象没有独立表**：`DeploymentUnit`、`RuntimeConfiguration`、`JdkDistribution`、`JvmImplementation`、`EnvironmentSnapshot` 在 `JPA-07-005` §25.2 表清单中无对应 `TableSpec`；`RuntimeEnvironment` 虽有表，但其列（`gc_collector`/`max_heap_bytes`/`jvm_args_json`…）描述的是 JVM 运行配置视图，与 `JPA-02-002` §11/§12 的领域切分不同源。**处理方式**：这些对象随宿主对象的 `metadata_json` 无损落库并可读回，不提升为列；不为其虚构表结构。登记为偏差 D-6。
2. `Process` 的 `pid_namespace` 落的是 inode 数值，跨主机不保证唯一（容器语义需 P4 平台矩阵复核）。
3. 环境对象的指纹（`fingerprint`）由采集层计算，本层不实现算法（§11.4），因此无指纹正确性证据。

## 8. 验收结论

**ACCEPTED**。判定关键在 §16.1 第 4 条与 §16.3 第 3 条：本包不止有 serde 单测——`crates/data-access/tests/entity_store.rs` 把对象真的写进 SQLite 再读回并逐列对账，`crates/application/tests/architecture_guard.rs::domain_objects_own_a_real_persistence_channel` 把「落库通道必须存在」固化为静态禁边；`unobserved_fields_stay_null_instead_of_being_guessed` 排除兜底造值，`corrupted_metadata_json_is_reported_not_hidden` 排除把损坏读成不存在。§7 第 1 条是规范内部表清单与领域切分的差异，已按「不虚构表」处理并登记偏差。
