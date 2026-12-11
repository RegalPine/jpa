# 质量门禁归档 20261205T174327Z

- 结论：**FAIL**
- 命令：`scripts/quality-gate.sh --offline --fuzz --baseline --fuzz-seconds 120`
- 主机：Darwin 25.6.0 arm64
- rustc / cargo：rustc 1.99.1 (58cf8f9c3 2026-10-13) / cargo 1.99.1 (5f94df478 2026-08-27)
- clippy：clippy 0.1.99 (58cf8f9c35 2026-10-13)
- Git：42c18b8（分支 main）

## 步骤

| 步骤 | 结果 | 日志 | 字节 |
|---|---|---|---|
| 01-fmt | PASS | [01-fmt.log](./01-fmt.log) | 173 |
| 02-check | PASS | [02-check.log](./02-check.log) | 9080 |
| 03-clippy | PASS | [03-clippy.log](./03-clippy.log) | 3387 |
| 04-test | FAIL(rc=101) | [04-test.log](./04-test.log) | 323605 |
| 05-build-release | PASS | [05-build-release.log](./05-build-release.log) | 4928 |
| 06-poc-fmt | PASS | [06-poc-fmt.log](./06-poc-fmt.log) | 173 |
| 07-poc-clippy | PASS | [07-poc-clippy.log](./07-poc-clippy.log) | 418 |
| 08-poc-test | PASS | [08-poc-test.log](./08-poc-test.log) | 48678 |
| 09-poc-01 | PASS | [09-poc-01.log](./09-poc-01.log) | 1349 |
| 10-poc-02 | PASS | [10-poc-02.log](./10-poc-02.log) | 10274 |
| 11-poc-06 | PASS | [11-poc-06.log](./11-poc-06.log) | 5576 |
| 12-poc-07 | FAIL(rc=3) | [12-poc-07.log](./12-poc-07.log) | 10261 |
| 13-baseline | FAIL(rc=1) | [13-baseline.log](./13-baseline.log) | 10106 |
| 14-console-sync | PASS | [14-console-sync.log](./14-console-sync.log) | 213 |
| 15-redact-scan | PASS | [15-redact-scan.log](./15-redact-scan.log) | 74 |
| 16-poc-03 | PASS(CONDITIONAL) | [16-poc-03.log](./16-poc-03.log) | 8216 |
| 17-poc-08 | FAIL(rc=137) | [17-poc-08.log](./17-poc-08.log) | 793 |
| 18-poc-11 | PASS | [18-poc-11.log](./18-poc-11.log) | 51903 |
| 19-poc-15 | PASS | [19-poc-15.log](./19-poc-15.log) | 7875 |
| 20-fuzz-smoke | FAIL(rc=1) | [20-fuzz-smoke.log](./20-fuzz-smoke.log) | 1606 |
| 21-poc-05 | PASS(CONDITIONAL) | [21-poc-05.log](./21-poc-05.log) | 16917 |
| 21b-poc-05-selftest | PASS(CONDITIONAL) | [21b-poc-05-selftest.log](./21b-poc-05-selftest.log) | 11192 |
| 22-poc-10 | PASS(CONDITIONAL) | [22-poc-10.log](./22-poc-10.log) | 8868 |
| 22b-poc-10-selftest | PASS(CONDITIONAL) | [22b-poc-10-selftest.log](./22b-poc-10-selftest.log) | 8773 |
| 23-poc-04 | PASS | [23-poc-04.log](./23-poc-04.log) | 7922 |
| 23b-poc-04-selftest | PASS | [23b-poc-04-selftest.log](./23b-poc-04-selftest.log) | 4737 |
| 24-poc-09 | PASS | [24-poc-09.log](./24-poc-09.log) | 22459 |
| 24b-poc-09-selftest | PASS | [24b-poc-09-selftest.log](./24b-poc-09-selftest.log) | 2997 |
| 25-poc-12 | PASS(CONDITIONAL) | [25-poc-12.log](./25-poc-12.log) | 10696 |
| 25b-poc-12-selftest | PASS | [25b-poc-12-selftest.log](./25b-poc-12-selftest.log) | 2481 |
| 26-bridge-build | PASS | [26-bridge-build.log](./26-bridge-build.log) | 63 |
| 27-poc-13 | PASS(CONDITIONAL) | [27-poc-13.log](./27-poc-13.log) | 390 |
| 27b-poc-13-selftest | PASS | [27b-poc-13-selftest.log](./27b-poc-13-selftest.log) | 14222 |
| 28-poc-14 | PASS | [28-poc-14.log](./28-poc-14.log) | 724 |
| 28b-poc-14-selftest | PASS | [28b-poc-14-selftest.log](./28b-poc-14-selftest.log) | 37479 |
| 29-poc-18 | PASS | [29-poc-18.log](./29-poc-18.log) | 989 |
| 30-live-smoke | PASS(CONDITIONAL) | [30-live-smoke.log](./30-live-smoke.log) | 3347 |
| 31-poc-17 | PASS | [31-poc-17.log](./31-poc-17.log) | 148 |
| 31b-poc-17-selftest | PASS | [31b-poc-17-selftest.log](./31b-poc-17-selftest.log) | 2628 |
| 32-diagnosis-eval | PASS(CONDITIONAL) | [32-diagnosis-eval.log](./32-diagnosis-eval.log) | 3672 |

## 说明口径

- 所有日志已经过门禁层脱敏（个人主目录与用户目录前缀统一替换为字面 `$HOME`），由 `15-redact-scan` 自检。
- PoC console 产物由 `14-console-sync` 直接复制自本目录同名步骤日志，严格同源。

## 性能基线快照（产数据不做判定）

完整 CSV 仍追加在 docs/reports/baseline/，此处为本次归档的副本。

| 文件 | 行数 | 字节 |
|---|---|---|
| build-time.csv | 28 | 3110 |
| cli-latency.csv | 22 | 1031 |
| kernel-types.csv | 155 | 13683 |
| p8-arm-e2e.csv | 10 | 1230 |
| p8-detect.csv | 23 | 2353 |
| p8-root-cause.csv | 13 | 1563 |
