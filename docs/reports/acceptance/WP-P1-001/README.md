# WP-P1-001 Cargo Workspace 初始化 —— 验收证据

依据 `JPA-09-002` §16.2 八项证据；台账 `docs/reports/JPA-P1-工作包台账.csv`；范围 `JPA-09-005` §4.2 EPIC-P1-01。

## 1. 代码版本

- Git 提交：`37b6c80`（分支 `main`）
- 工作树状态：本轮改动**尚未提交**（门禁归档 `summary.txt` 记录「47 个未提交变更」）
- 关键文件：`Cargo.toml`（`members = ["crates/*"]`、`resolver = "2"`、`[workspace.package] version = "0.2.0"`）、`rust-toolchain.toml`、`rustfmt.toml`、`clippy.toml`、`.cargo/config.toml`（仅构建参数，不含镜像/凭据）

## 2. 构建结果

| 步骤 | 命令 | 结果 |
|---|---|---|
| 01 | `cargo fmt --all -- --check` | PASS |
| 02 | `cargo check --offline --workspace --all-targets` | PASS |
| 03 | `cargo clippy --offline --workspace --all-targets --all-features -- -D warnings` | PASS |
| 05 | `cargo build --offline --workspace --release` | PASS |

原始输出：`docs/reports/evidence/20261128T233344Z/`

## 3. 测试报告

- 主 workspace `cargo test --offline --workspace --all-features` → **196 passed / 0 failed**（`04-test.log`）
- 架构守护测试 `crates/application/tests/architecture_guard.rs` 用 `cargo metadata` 校验依赖方向（DoD4）
- `poc/` 保持独立 workspace：`cargo test --offline --manifest-path poc/Cargo.toml --workspace` → **28 passed**（`08-poc-test.log`）

## 4. 测试数据版本

- Crate 清单与包名对齐 `JPA-09-003` §3/§4：`kernel`→`jpa-kernel`、`domain`→`jpa-domain`、`contracts`、`application`、`task`、`security`、`audit`、`app-cli`→`jpa-app-cli`（bin `jpa`）、`app-desktop`→`jpa-app-desktop`（bin `jpa-desktop`）
- `[workspace.dependencies]` 统一版本：tokio 1 / serde / serde_json / uuid 1(v7,serde) / thiserror / clap 4 / rusqlite(bundled) / tracing* / eframe（见 `Cargo.toml`）

## 5. 测试环境

Darwin 25.6.0 arm64（Apple M1）；rustc 1.99.1、cargo 1.99.1、clippy 0.1.99；全程 `--offline`。

## 6. 性能数据

未单独计量冷/热构建耗时（登记为已知限制）。可核对的旁证：门禁 11 步单轮完整执行，含 release 构建与两个 PoC 真实运行（POC-02 单轮 wall 18 360 ms、POC-06 单轮 wall 1 199 ms）。

## 7. 已知限制

1. `git remote -v` 为空 → `.github/workflows/ci.yml` 无法在本机实跑，改由 `scripts/quality-gate.sh` 执行同一命令序列作为本地等价门禁；跨平台矩阵（macOS/Linux/Windows）仅落到 CI 定义，未实际执行。
2. `domain` 只建壳，P2 充实（按本轮裁定）。
3. 构建耗时基线未建立。

## 8. 验收结论

**ACCEPTED**。验收标准「所有基础 Crate 可独立编译，依赖方向符合架构约束」已由 02/05 两步与架构守护测试实证，非仅编译通过（§16.3 排除项已核对）。
