# POC-16 实验报告：CLI 与 Agent Skill 集成验证（原型臂 + 正式臂 / 同一冻结集）

> 判据出处：`JPA-09-004 §19`（§19.2 CLI 实验 / §19.3 Skill 实验 / §19.4 安全验证 /
> §19.5 三入口一致）；双阶段裁定：P9 入口文档 **D-316/O5**（同 POC-17 的 D-260 形态）。
> 本报告 §7~§9 为**原型臂**结果（Stage 0）；§10 正式臂（Stage 9）用 agent-skill/agent-core
> 复测**同一冻结集**后补记——冻结集落盘后不得回改。

## 1. 基本信息

| 项 | 值 |
|---|---|
| PoC 编号 | POC-16（`JPA-09-004 §19`） |
| 原型臂 crate | `poc/poc-16-cli-skill`（已进 poc workspace members，PD-86 同型口径） |
| 依赖 | `serde 1` + `serde_json 1(float_roundtrip)`——零 jpa-*、零新增外部依赖（O7 白名单的 serde_yaml_ng/pdf-writer 都不在此用） |
| 入口门禁角色 | `JPA-09-004 §24.5` 要求 P9 入口前 POC-16 + POC-17 齐备；P8 只完成 POC-17（D-260），POC-16 为 P9 硬缺口，本轮 Stage 0 补齐 |
| 执行时间 | 2026-12-08（Stage 0c） |
| 判定 | **PASS(CONDITIONAL)**（原型臂；CONDITIONAL = 正式臂待 Stage 9） |

## 2. 技术假设与验证方式

| # | 假设 | 验证方式 | 结果（§7） |
|---|---|---|---|
| H1 | Skill manifest 契约面可被封闭词表校验穷尽（能力 33 / 权限 12 / 分类 8 / 风险 5） | 10 份冻结 manifest 全量跑校验规则；词表外能力（`shell.exec`）拒绝反证 | ✅ |
| H2 | CLI 契约面（退出码 19 值 + 双格式 + 非交互）可被冻结契约表钉死，解析器可判 `unknown_command`/`unknown_output_format` | 契约表校验（键集合精确 {0..18} + 关键码含词锚点 7/8/9/14/17）+ 最小 argv 解析器正反臂 | ✅ |
| H3 | 三入口（CLI JSON / Skill 输出模型 / Desktop 视图模型）对同一业务输入产出**语义一致**结果 | 同一冻结用例计算一次 `PlatformFields`，三种渲染投影后与手工核算期望值逐字段对账 | ✅ |
| H4 | 五禁令（未声明参数 / 目录外能力 / 越权预算 / 权限缺失 / 推断伪装观测）可全部机器拦截 | 每条禁令正反两臂 + 8 族注入语料反证（语料是数据不是指令，判定不变） | ✅ |
| H5 | 冻结完整性可零依赖验证（sha256 自实现 + 已知向量钉死） | FIPS 180-4 纯实现 + abc/空串/'a'×1000 向量 + 20 条冻结哈希逐条复现 | ✅ |

## 3. 环境事实（本轮实测，不是引用）

- 本机 macOS arm64 单机；无 Docker、无 JDK 11/17/25（Temurin 21 + JDK 8 在位，本 PoC 不触 Java）。
- 全程 `--offline`：本 crate 依赖 `serde`/`serde_json` 均为 workspace 既有缓存版本。
- **不触真实 `jpa` 二进制**（原型臂定义，Cargo.toml 注释明示）：CLI 契约面的「真值」是冻结
  契约表（语义逐字取自 `crates/kernel/src/error.rs` 的 `ExitCode` 与 06-002 §23.1 表），
  真实二进制复测在正式臂（§10）。

## 4. 冻结集与冻结纪律

`poc/poc-16-cli-skill/fixtures/`（Stage 0c 落盘后**不得回改**，正式臂必须复现同一内容）：

| 冻结件 | 数量 | 说明 |
|---|---|---|
| `skills/<id>/manifest.yaml` | 10 | 内部源格式（C1 唯一源形态），逐字节哈希钉死 |
| `skills/<id>/manifest.json` | 10 | 规范式（原型臂解析形态），由同一数据结构双向产出（C1 双格式同源） |
| `skills/<id>/SKILL.md` | 10 | 五段（Purpose/Preconditions/Workflow/Constraints/Output） |
| `cases/case-{gc,anomaly,diagnosis}/input.json` | 3 | 业务输入冻结 |
| `cases/.../expected.json` | 3 | 期望值**手工核算**（count=4 / total=47.5 / max=18.5 / avg=11.875 / reclaimed=500 / window=1.5 / freq=2.6667；anomaly 3 点 / first=3000 / critical=1；top=h-gc PROBABLE / rejected=1 / undetermined=0）——不是实现算出来的，防自证循环 |
| `cli-contract.json` | 1 | 退出码 19 值语义 + 6 命令 spec + 输出规则 4 条 + 异步语义 |
| `consistency-fields.json` | 1 | 三用例冻结对账字段清单（7/4/4 个字段） |
| `frozen-manifests.sha256` | 1 | 20 条 sha256（10 yaml + 10 json），`shasum -a 256` 格式 |

> **冻结后的唯一一次回改（Stage 5，登记 D-320，见 §11）**：10 份 `manifest.yaml` 里有 3 份、
> 对应 3 份 `SKILL.md` 的 front-matter 不是合法 YAML——`description` 值内含裸 `": "`，
> libyaml 报 `mapping values are not allowed here`。已加双引号修复（值文本一字不差）并重算
> `frozen-manifests.sha256` 的 10 行 YAML 摘要；**10 行 JSON 摘要与全部 `manifest.json`、
> `cases/`、`cli-contract.json`、`consistency-fields.json` 未改**。语义内容零变更。

冻结规则：期望值含 4 位十进制舍入口径（freq=4/1.5→2.6667，与根仓 D-283 float_roundtrip 同
口径）；诊断状态机冻结（0 支持且有反证→REJECTED / 0 支持无反证→UNDETERMINED / ≥3 支持且
无反证→PROBABLE / 否则 POSSIBLE；top=非 REJECTED 最高态，并列取字典序最小 id）。

## 5. 构建期修正记录（PD-104，一次性，全部发生在冻结点之前）

冻结点定义：`frozen-manifests.sha256` 与代码、测试**首次全部同时绿**的时刻。落盘过程中
发现并修正了 4 处（修正后重新生成 + 重新钉哈希，各只发生一次）：

| # | 问题 | 修正 | 教训 |
|---|---|---|---|
| 1 | 生成器给 `jpa.performance-report` 声明了目录外能力 `report.inspect`（06-003 §3.2.7 词表只有 generate/export 两条） | 生成器去掉该能力；`CAPABILITY_REQUIRED_PERMISSIONS` 20→19 条同步 | 词表封闭性校验先于冻结落盘跑通，才能钉哈希 |
| 2 | 退出码键集合比较用数值序 Vec 对 BTreeMap 字典序 keys | 两边排序后比较 | 集合相等判断不能依赖遍历序 |
| 3 | `verify_against_expected` 的 mismatch 消息在 `format!` 参数里急切调用 `unwrap_err()`——**值相等时也触发 panic** | 改为只在比较失败时构造消息；顺带把 Number 形态差（整数 `4` vs `4.0`）统一为 f64 数值语义（对账是语义一致不是字节一致） | 断言消息构造必须惰性 |
| 4 | sha256 长向量（'a'×1000）凭记忆写错 | 以外部 `hashlib` 实测值 `41edece42d63e8d9…9737ea3` 重钉 | 测试向量不凭记忆，外部工具实测 |

## 6. 复跑命令（两臂同一条链，逐步可核）

```bash
# 0) 单元/集成测试（48 例）
cargo test --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline
# 1) 原型臂全跑（12 臂，报告末行 POC-16-PROTOTYPE=PASS）
cargo run --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline
# 2) 反证臂独立跑（门禁 33b-poc-16-selftest 同型；PD-98 判红分支真跑）
cargo run --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline -- --selftest
# 3) 冻结哈希复核（20 条全等）
cd poc/poc-16-cli-skill/fixtures && shasum -a 256 skills/*/manifest.json skills/*/manifest.yaml | diff - frozen-manifests.sha256
```

## 7. 原型臂结果（Stage 0c，2026-12-08 实跑）

```
POC-16 原型臂报告（JPA-09-004 §19；冻结集 fixtures/，Stage 0 冻结）
[PASS] arm=manifest.frozen_ten
[PASS] arm=cli_contract.frozen_verify
[PASS] arm=consistency.case-gc
[PASS] arm=consistency.case-anomaly
[PASS] arm=consistency.case-diagnosis
[PASS] arm=security.five_prohibitions
[PASS] arm=selftest.sha256_known_vectors
[PASS] arm=selftest.frozen_hashes_verify
[PASS] arm=selftest.tamper_manifest_rejected
[PASS] arm=selftest.tamper_hash_rejected
[PASS] arm=selftest.tamper_contract_rejected
[PASS] arm=selftest.tamper_expected_rejected
POC-16-PROTOTYPE=PASS
```

退出码 0。单元测试 48 例全绿（manifest 5 / cli_contract 11 / consistency 11 / security 10 /
selftest 7 / report 2 / lib 2），`cargo fmt --check` 与 `clippy -D warnings` 干净。

## 8. 反证面（selftest 臂，内存篡改不落盘——PD-98）

| 反证 | 构造 | 必红断言 |
|---|---|---|
| tamper_manifest | `manifest.json` 文本中 `analysis.gc` → `shell.exec`（内存） | `unknown_capability` 拦截 |
| tamper_hash | 冻结表首条 hex 末位翻转 | 重算哈希 ≠ 篡改 hex |
| tamper_contract | 退出码 8 语义改为「执行完成」 | `exit_code_semantics_anchor` 拦截 |
| tamper_expected | case-gc 期望 count 4→5（内存） | `field_value_mismatch` 拦截 |
| sha256 向量 | FIPS 180-4 abc / 空串 / 'a'×1000 | 全部逐字节相等 |

## 9. 原型臂判定

**PASS(CONDITIONAL)**。§19.3 Skill 契约面、§19.2 CLI 契约面（冻结表语义）、§19.4 安全五
禁令、§19.5 三入口一致四族判据在**原型臂形态**下全部成立；CONDITIONAL 边界：

1. CLI 契约未触真实 `jpa` 二进制（正式臂用真实命令逐条对契约表复测）；
2. manifest 解析只走 JSON 规范式（正式臂用 serde_yaml_ng 解 YAML 并做 YAML↔JSON 语义
   对账，闭环 C1/D-305）；
3. 三入口一致是**模型级**对账（正式臂在 Stage 7/8 翻转与 report 拆分后，用真实 CLI 命令 /
   agent-core router / Desktop 页面数据出口复测）。

## 10. 正式臂计划（Stage 9 执行后补记，本节不得提前填写结论）

- [ ] 同一冻结集（sha256 复现 20 条）零改动复测；
- [ ] agent-skill `SkillManifest` 解析 10 份 `manifest.yaml`，与冻结 JSON 语义对账（C1 闭环）；
- [ ] agent-core router 以真实 capability → application service 端到端打三个用例
      （case-gc / case-anomaly / case-diagnosis），结果过 `ResultStatus` 规范化；
- [ ] CLI 真实命令（`jpa gc analyze` / `jpa anomaly detect` / `jpa report generate`）对
      契约表逐条复测（退出码 + 格式 + 非交互）;
- [ ] 三入口真实出口对账字段清单逐字段相等；
- [ ] 判定表落盘（PASS / PASS_WITH_LIMITATIONS），门禁 `33-poc-16` / `33b-poc-16-selftest`
      步引用本节。

## 11. 冻结后回改记录（Stage 5，D-320，一次性）

正式臂的第一步（用 `jpa-agent-skill` 真解 10 份 `manifest.yaml`，`crates/agent-skill/tests/
frozen_reconciliation.rs`）在 Stage 5 提前执行时就判出冻结集的 YAML 臂不合法。**原型臂从未暴露
它**，因为 `poc/poc-16-cli-skill/src/manifest.rs` 只读 `manifest.json`，YAML 仅按字节进
`frozen-manifests.sha256`——「钉了哈希」不等于「解析得动」。

| 项 | 内容 |
|---|---|
| 受影响件 | `skills/{gc-analysis,lock-diagnosis,memory-analysis}/manifest.yaml` 第 5 行；同三份 `SKILL.md` 的 front-matter `description` |
| 症状 | `ScannerError: mapping values are not allowed here`（libyaml / serde_yaml_ng 同判） |
| 根因 | 值文本含裸 `": "`（如 `Analyze GC events: frequency, ...`），未加引号即被解析器当作嵌套映射起始 |
| 修复 | 给值加双引号；**值文本一字不差**（`pyyaml` 断言解析值 == 原字符串，且与冻结 `manifest.json` 逐字段相等） |
| 哈希影响 | `frozen-manifests.sha256` 的 10 行 YAML 摘要重算；JSON 10 行不变；`SKILL.md` 不在该清单覆盖范围内，故清单行数仍 20 |
| 复算证据 | ① `cd poc/poc-16-cli-skill/fixtures && shasum -a 256 -c frozen-manifests.sha256` → 20/20 OK；② `cargo run --manifest-path poc/Cargo.toml -p poc-16-cli-skill --offline` → `POC-16-PROTOTYPE=PASS`；③ `serialized_model_is_byte_identical_to_frozen_json` 10/10 逐字节相同 |
| 冻结纪律判定 | 属**语法层修复**，不改 ID 集合、权限值、能力引用、期望值任何一项，故不违反 O5 的实质约束（不得为了让臂变绿而改验收锚）；登记为 D-320 而非静默处理 |
| 对正式臂的影响 | 无削弱：正式臂仍须在同一（修复后）冻结集上复跑，且 §10 第一条的 20 条 sha256 复现判据不变 |

**教训**：冻结前必须让**每一种格式都被真解析过**。只把某一份文件按字节钉死，等于给一个从未被执行过的
分支盖了验收章——§5 的四条构建期修正都发生在冻结点之前，而本条发生在冻结点之后，原因正是冻结前的校验
链里没有任何一步真解 YAML。
