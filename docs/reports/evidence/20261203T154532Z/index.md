# 质量门禁归档 20261203T154532Z

- 结论：**FAIL**
- 命令：`scripts/quality-gate.sh --offline --fuzz --baseline`
- 主机：Darwin 25.6.0 arm64
- rustc / cargo：rustc 1.99.1 (58cf8f9c3 2026-10-13) / cargo 1.99.1 (5f94df478 2026-08-27)
- clippy：clippy 0.1.99 (58cf8f9c35 2026-10-13)
- Git：1bbe794（分支 main）

## 步骤

| 步骤 | 结果 | 日志 | 字节 |
|---|---|---|---|
| 01-fmt | PASS | [01-fmt.log](./01-fmt.log) | 173 |
| 02-check | PASS | [02-check.log](./02-check.log) | 245 |
| 03-clippy | PASS | [03-clippy.log](./03-clippy.log) | 2555 |
| 04-test | PASS | [04-test.log](./04-test.log) | 189189 |
| 05-build-release | PASS | [05-build-release.log](./05-build-release.log) | 8183 |
| 06-poc-fmt | FAIL(rc=1) | [06-poc-fmt.log](./06-poc-fmt.log) | 1956 |
| 07-poc-clippy | PASS | [07-poc-clippy.log](./07-poc-clippy.log) | 1431 |
| 08-poc-test | PASS | [08-poc-test.log](./08-poc-test.log) | 41300 |
| 09-poc-01 | PASS | [09-poc-01.log](./09-poc-01.log) | 1349 |
| 10-poc-02 | PASS | [10-poc-02.log](./10-poc-02.log) | 10279 |
| 11-poc-06 | PASS | [11-poc-06.log](./11-poc-06.log) | 5573 |
| 12-poc-07 | PASS | [12-poc-07.log](./12-poc-07.log) | 10487 |
| 13-baseline | PASS | [13-baseline.log](./13-baseline.log) | 3749 |
| 14-console-sync | PASS | [14-console-sync.log](./14-console-sync.log) | 213 |
| 15-redact-scan | PASS | [15-redact-scan.log](./15-redact-scan.log) | 74 |
| 16-poc-03 | PASS(CONDITIONAL) | [16-poc-03.log](./16-poc-03.log) | 8216 |
| 17-poc-08 | PASS | [17-poc-08.log](./17-poc-08.log) | 14142 |
| 18-poc-11 | PASS | [18-poc-11.log](./18-poc-11.log) | 51981 |
| 19-poc-15 | PASS | [19-poc-15.log](./19-poc-15.log) | 7874 |
| 20-fuzz-smoke | PASS | [20-fuzz-smoke.log](./20-fuzz-smoke.log) | 2548 |
| 21-poc-05 | PASS(CONDITIONAL) | [21-poc-05.log](./21-poc-05.log) | 16917 |
| 21b-poc-05-selftest | PASS(CONDITIONAL) | [21b-poc-05-selftest.log](./21b-poc-05-selftest.log) | 11192 |
| 22-poc-10 | PASS(CONDITIONAL) | [22-poc-10.log](./22-poc-10.log) | 8867 |
| 22b-poc-10-selftest | PASS(CONDITIONAL) | [22b-poc-10-selftest.log](./22b-poc-10-selftest.log) | 8771 |
| 23-poc-04 | PASS | [23-poc-04.log](./23-poc-04.log) | 7922 |
| 23b-poc-04-selftest | PASS | [23b-poc-04-selftest.log](./23b-poc-04-selftest.log) | 4737 |
| 24-poc-09 | PASS | [24-poc-09.log](./24-poc-09.log) | 22459 |
| 24b-poc-09-selftest | PASS | [24b-poc-09-selftest.log](./24b-poc-09-selftest.log) | 2997 |
| 25-poc-12 | PASS(CONDITIONAL) | [25-poc-12.log](./25-poc-12.log) | 10696 |
| 25b-poc-12-selftest | PASS | [25b-poc-12-selftest.log](./25b-poc-12-selftest.log) | 2481 |

## 说明口径

- 所有日志已经过门禁层脱敏（个人主目录与用户目录前缀统一替换为字面 `$HOME`），由 `15-redact-scan` 自检。
- PoC console 产物由 `14-console-sync` 直接复制自本目录同名步骤日志，严格同源。

## 性能基线快照（产数据不做判定）

完整 CSV 仍追加在 docs/reports/baseline/，此处为本次归档的副本。

| 文件 | 行数 | 字节 |
|---|---|---|
| build-time.csv | 16 | 1835 |
| cli-latency.csv | 16 | 759 |
| kernel-types.csv | 111 | 9793 |
