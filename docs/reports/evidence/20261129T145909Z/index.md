# 质量门禁归档 20261129T145909Z

- 结论：**PASS**
- 命令：`scripts/quality-gate.sh --offline --baseline`
- 主机：Darwin 25.6.0 arm64
- rustc / cargo：rustc 1.99.1 (58cf8f9c3 2026-10-13) / cargo 1.99.1 (5f94df478 2026-08-27)
- clippy：clippy 0.1.99 (58cf8f9c35 2026-10-13)
- Git：7b52afa（分支 main）

## 步骤

| 步骤 | 结果 | 日志 | 字节 |
|---|---|---|---|
| 01-fmt | PASS | [01-fmt.log](./01-fmt.log) | 173 |
| 02-check | PASS | [02-check.log](./02-check.log) | 245 |
| 03-clippy | PASS | [03-clippy.log](./03-clippy.log) | 418 |
| 04-test | PASS | [04-test.log](./04-test.log) | 88172 |
| 05-build-release | PASS | [05-build-release.log](./05-build-release.log) | 6964 |
| 06-poc-fmt | PASS | [06-poc-fmt.log](./06-poc-fmt.log) | 173 |
| 07-poc-clippy | PASS | [07-poc-clippy.log](./07-poc-clippy.log) | 1278 |
| 08-poc-test | PASS | [08-poc-test.log](./08-poc-test.log) | 5091 |
| 09-poc-01 | PASS | [09-poc-01.log](./09-poc-01.log) | 1349 |
| 10-poc-02 | PASS | [10-poc-02.log](./10-poc-02.log) | 10494 |
| 11-poc-06 | PASS | [11-poc-06.log](./11-poc-06.log) | 5744 |
| 12-poc-07 | PASS | [12-poc-07.log](./12-poc-07.log) | 537 |
| 13-baseline | PASS | [13-baseline.log](./13-baseline.log) | 1412 |
| 14-redact-scan | PASS | [14-redact-scan.log](./14-redact-scan.log) | 69 |

## 说明口径

- 所有日志已经过门禁层脱敏（`/Users/*`、`/home/*`、真实 `$HOME` 均替换为字面 `$HOME`），由 `14-redact-scan` 自检。
- PoC console 产物与本目录同名步骤日志同源（见 `poc/reports/` 各报告的证据表）。

## 性能基线快照（产数据不做判定）

完整 CSV 仍追加在 docs/reports/baseline/，此处为本次归档的副本。

| 文件 | 行数 | 字节 |
|---|---|---|
| build-time.csv | 10 | 1196 |
| cli-latency.csv | 10 | 487 |
| kernel-types.csv | 67 | 5905 |
