# 提交 checklist（缺口优化轮起的强制项）

本模板把 `JPA-GAP-现场分析缺口优化` 计划「风险与缓解」里两条只能靠流程守住的措施
落到纸面：**FORBIDDEN 禁词 grep**（计划 L513）与**规范文档同步勾选**（计划 L520）。
仓库当前 `git remote -v` 为空、`.github/workflows/ci.yml` 不会被触发（偏差 D-416），
因此以下各项由人肉执行——**没勾不等于没查**，逐项写出实测命令与结果再提交。

## 1. 文案红线（任何一次改动都要过）

```bash
python scripts/dev/forbidden-word-audit.py --changed   # PR 门禁口径：只判本次新增行，期望 rc=0
python scripts/dev/forbidden-word-audit.py             # 全仓审计口径：看存量分类，期望“类三b = 0”
```

> 旧写法（一行 `python -c` 裸 grep 八个词、只排除 `tests/`）**已废弃**：2026-12-14 实测
> 它在 `crates` 面命中 **360 行**，绝大部分是护栏数组本体与措辞纪律注释，
> 无法区分“护栏”与“违规”，作为门禁不可用。现改成按语义分三类的审计件：
>
> | 类 | 含义 | 处置 | 首轮基线（全仓 / 仅新增行） |
> |---|---|---|---|
> | 类一 | 注释、doc-comment 里的命中 | 允许，只计数 | 382 / 24 |
> | 类二 | 禁词表本体（`const FORBIDDEN` / `CAUSAL_BAN` / `for forbidden in […]`） | 允许，只计数 | 49 / 40 |
> | 类三a | 测试断言消息、`panic!` / `expect()` 等**仅开发者可见**文案 | 告警不判红 | 12 / 1 |
> | 类三c | 存量豁免（带理由硬编码在脚本 `KNOWN_EXCEPT`） | 告警不判红 | 1 / 0 |
> | **类三b** | **用户可见输出的字符串字面量** | **必须 0，否则 rc=1** | **0 / 0** |

产品输出面（`crates/report/src`、`crates/app-cli/src`、`crates/application/src`）必须
**0 命中**；`crates/analysis-thread/src/stack_signature.rs` 只允许护栏位命中。
禁词表本体在 [crates/app-cli/tests/thread_lock_trace.rs](../crates/app-cli/tests/thread_lock_trace.rs)
L58-67 的 `FORBIDDEN`，改措辞前先改表；因果性禁词另一张表在
[crates/analysis-trace/src/jvm_link.rs](../crates/analysis-trace/src/jvm_link.rs) L90-97 的 `CAUSAL_BAN`。
往 `KNOWN_EXCEPT` 加项必须在描述里写明理由——它是存量台账，不是逃生门。

## 2. 五条红线回归（改到相关文件时逐条跑）

| 红线 | 命令 | 不得出现 |
|---|---|---|
| `memory analyze` 只出 `LeakCandidate` | `cargo test --offline -p jpa-app-cli --test memory_gc` | 单例/GC 观察进判据 |
| 四个 thread 剖面逐字节相同 | `cargo test --offline -p jpa-app-cli --test thread_lock_trace` | 任一侧漏字段 |
| `parity` stdout 单一 JSON + stderr 空 | `cargo test --offline -p jpa-app-cli --test parity` | 向 stderr 灌内容 |
| 报告层不得写 CONFIRMED | `cargo test --offline -p jpa-report` | 升档措辞 |
| `--json` 向后兼容 | `cargo test --offline -p jpa-app-cli` | 新字段非 `Option` / 无 `skip_serializing_if` |

## 3. 规范文档同步（改了哪面就勾哪条，全不相关也要写明）

- [ ] `docs/JPA-04-011`：跨快照对比 / 栈模式观测规则表 / 已知单例类清单
- [ ] `docs/JPA-04-012`：§5.5 嗅探规则与护栏 · §16.5.1 POSSIBLE 采集清单 · §16.5.2 身份来源
- [ ] `docs/JPA-06-002`：子命令契约 · 新旋钮 · §23.1 退出码披露位
- [ ] `docs/JPA-07-002`：新模块边界（含 `graph::Builder` 增量入口）
- [ ] `docs/JPA-07-004`：透出与抽取契约（`FileHeader.timestamp_ms` / VM_METADATA）
- [ ] `docs/reports/离线分析口径 FAQ.md`：用户侧口径

## 4. 不可打破的回归基线

`memory_gc.rs` EXIT=17 · `parity.rs` scenario-demo.json + 11 计数 ·
`poc16_formal_arm.rs` GC 严格相等 · `thread_lock_trace.rs` lifecycle ≡ deadlock 逐字节 ·
`tests/golden/memory|thread/*.yaml` · `fuzz/fuzz_targets/parse_hprof.rs|parse_thread_dump.rs` ·
`analysis-memory/tests/resource_budget.rs`。
动了以上任一文件 ⇒ 在描述里写出「为什么必须动」与逐条复跑结果。

## 5. 门禁与用例名集合

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features --no-fail-fast
scripts/verify-increment.sh          # 新增/改名用例会在两臂比对里报 DRIFT
python scripts/dev/forbidden-word-audit.py --changed
```

- [ ] DRIFT 逐条归因（新增 / 消失 / 改名各几条），**不接受「应该是」**
- [ ] 新增端到端用例已在本 crate 的覆盖矩阵表里加行
- [ ] 偏差登记进 `docs/reports/JPA-GAP-现场分析缺口优化-首轮交付物清单.md` §10（编号接最大号）
