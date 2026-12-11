# 质量门禁归档 20261130T231703Z

- 结论：**FAIL**
- 命令：`scripts/quality-gate.sh --offline`
- 主机：Darwin 25.6.0 arm64
- rustc / cargo：rustc 1.99.1 (58cf8f9c3 2026-10-13) / cargo 1.99.1 (5f94df478 2026-08-27)
- clippy：clippy 0.1.99 (58cf8f9c35 2026-10-13)
- Git：c6b7478（分支 main）

## 步骤

| 步骤 | 结果 | 日志 | 字节 |
|---|---|---|---|
| 01-fmt | PASS | [01-fmt.log](./01-fmt.log) | 173 |
| 02-check | PASS | [02-check.log](./02-check.log) | 245 |
| 03-clippy | PASS | [03-clippy.log](./03-clippy.log) | 418 |
| 04-test | PASS | [04-test.log](./04-test.log) | 91258 |
| 05-build-release | PASS | [05-build-release.log](./05-build-release.log) | 247 |
| 06-poc-fmt | PASS | [06-poc-fmt.log](./06-poc-fmt.log) | 173 |
| 07-poc-clippy | PASS | [07-poc-clippy.log](./07-poc-clippy.log) | 418 |
| 08-poc-test | PASS | [08-poc-test.log](./08-poc-test.log) | 26917 |
| 09-poc-01 | PASS | [09-poc-01.log](./09-poc-01.log) | 1349 |
| 10-poc-02 | PASS | [10-poc-02.log](./10-poc-02.log) | 10304 |
| 11-poc-06 | PASS | [11-poc-06.log](./11-poc-06.log) | 5573 |
| 12-poc-07 | FAIL(rc=3) | [12-poc-07.log](./12-poc-07.log) | 10552 |
| 14-console-sync | PASS | [14-console-sync.log](./14-console-sync.log) | 213 |
| 15-redact-scan | PASS | [15-redact-scan.log](./15-redact-scan.log) | 73 |
| 16-poc-03 | PASS(CONDITIONAL) | [16-poc-03.log](./16-poc-03.log) | 8216 |
| 17-poc-08 | PASS | [17-poc-08.log](./17-poc-08.log) | 13968 |
| 18-poc-11 | PASS | [18-poc-11.log](./18-poc-11.log) | 46945 |
| 19-poc-15 | PASS | [19-poc-15.log](./19-poc-15.log) | 7874 |

## 说明口径

- 所有日志已经过门禁层脱敏（个人主目录与用户目录前缀统一替换为字面 `$HOME`），由 `15-redact-scan` 自检。
- PoC console 产物由 `14-console-sync` 直接复制自本目录同名步骤日志，严格同源。
