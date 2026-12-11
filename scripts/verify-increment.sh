#!/usr/bin/env bash
# 增量复验（计划 §5 末条：「搬迁完成后立刻跑一次增量 fmt / clippy / test（不进入
# 归档）」；B-2~B-6 每个 Stage 同样复用本脚本）。
#
# 与 scripts/quality-gate.sh 的区别：门禁轮是**交付证据**（19 步 + 归档 + 负载门 +
# PoC 实跑），本脚本只做开发闭环，产出的日志明确标为「非归档增量」，不得用来判定
# DoD（JPA-09-002 §16.3）。落盘位置仍放 evidence/，前缀 POST-DOCS-VERIFY- 与 P2/P3
# 既有惯例一致，但汇总文件第一行就写 INCREMENT=1 以防被误当门禁轮引用。
#
# 用法：scripts/verify-increment.sh <TAG> [基线 test 日志]
#   TAG          本次增量的标识，例如 P3B1 → 产出 POST-DOCS-VERIFY-P3B1*.log
#   基线日志     可选。给了就做「用例名集合等价」三段比对（全名 / 叶子名 / 总数），
#                这是计划 §5 用来证明纯搬迁无行为变化的那一条。
# 退出码：0 全绿；2 fmt 未过（主或 poc）；3 clippy 未过（主或 poc）；4 test 未过（主或 poc）；64 参数错误。
#
# 为什么必须有 poc workspace 的三臂（P6 Stage 6.4 的修补 ⇒ P6 清单 **PD-29**）：
# 门禁 `quality-gate.sh` 有独立的 `06-poc-fmt` / `07-poc-clippy` / `08-poc-test` 三步，
# 而本脚本只有主 workspace 一臂——于是 P6R1~P6R5 五轮增量全绿、六次单 commit
# 全部「合规」，`poc/poc-12-trace/tests/` 的 fmt 偏差却一路推到权威门禁轮才爆，直接
# 作废一轮。口径：**门禁有 N 个检查步，增量脚本就得有 N 个等价臂**；主与 poc 是两个
# 独立依赖图，缺一个臂就等于没有那道门。
set -u
# 固定 C locale：macOS 自带 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的多字节字符
# 误判为标识符字符，触发 "var: unbound variable"（collect-scenarios.sh 同一坑）。
export LC_ALL=C

TAG="${1:-}"
BASE="${2:-}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT_DIR="$ROOT/docs/reports/evidence"
[[ -z "$TAG" ]] && { echo "用法: $0 <TAG> [基线 test 日志]" >&2; exit 64; }
mkdir -p "$OUT_DIR"

CLIPPY_LOG="$OUT_DIR/POST-DOCS-VERIFY-$TAG-clippy.log"
TEST_LOG="$OUT_DIR/POST-DOCS-VERIFY-$TAG-test.log"
SUMMARY="$OUT_DIR/POST-DOCS-VERIFY-$TAG.txt"
POC_FMT_LOG="$OUT_DIR/POST-DOCS-VERIFY-$TAG-poc-fmt.log"
POC_CLIPPY_LOG="$OUT_DIR/POST-DOCS-VERIFY-$TAG-poc-clippy.log"
POC_TEST_LOG="$OUT_DIR/POST-DOCS-VERIFY-$TAG-poc-test.log"

# 与 quality-gate.sh 同口径的脱敏：归档/落盘日志里不得出现本机用户名。
redact() {
  sed -e "s|$HOME|\$HOME|g" -e 's|/Users/[^/[:space:]":,;)]*|$HOME|g' "$1" > "$1.redacted" \
    && mv "$1.redacted" "$1"
}

# src_digest：全部 .rs 内容哈希（口径与 quality-gate.sh 一致，用于判断证据是否覆盖当前代码）。
src_digest() {
  find crates poc -type f -name '*.rs' -path '*/src/*' -not -path '*/target/*' 2>/dev/null \
    | LC_ALL=C sort | xargs shasum -a 256 2>/dev/null | shasum -a 256 | cut -c1-16
}

# test_names <日志> ：把 `test xxx ... ok` 还原成用例名并按字典序输出。
test_names() {
  grep -oE 'test [^ ]+ \.\.\. ok' "$1" | sed 's/^test //; s/ \.\.\. ok$//' | LC_ALL=C sort
}

cd "$ROOT" || exit 64
SRC_DIGEST_START="$(src_digest)"

{
  echo "INCREMENT=1（非门禁轮，不作为 DoD 证据；JPA-09-002 §16.3）"
  echo "标识：$TAG"
  echo "UTC：$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "HEAD：$(git rev-parse --short HEAD)"
  echo "工具链：$(rustc -V 2>/dev/null) / $(cargo -V 2>/dev/null) / $(cargo clippy -V 2>/dev/null | head -1)"
  echo "src_digest_start=$SRC_DIGEST_START"
} >"$SUMMARY"

# ── 1. fmt（主 workspace = 门禁 01-fmt）────────────────────────────────────────
if cargo fmt --all --check >>"$SUMMARY" 2>&1; then
  FMT=PASS
else
  FMT=FAIL
fi

# ── 2. clippy（-D warnings，全目标全特性）─────────────────────────────────────
cargo clippy --offline --workspace --all-targets --all-features -- -D warnings \
  >"$CLIPPY_LOG" 2>&1
CLIPPY_RC=$?
redact "$CLIPPY_LOG"
[[ $CLIPPY_RC -eq 0 ]] && CLIPPY=PASS || CLIPPY=FAIL

# ── 3. test（主 workspace，全特性）────────────────────────────────────────────
# --no-fail-fast（清单 **PD-80**，与门禁 04-test 同步改）：默认第一个红的目标就
# 中止整个运行，于是本轮的「用例名集合等价」比对拿的是一份残缺日志。
cargo test --offline --workspace --all-features --no-fail-fast >"$TEST_LOG" 2>&1
TEST_RC=$?
redact "$TEST_LOG"
[[ $TEST_RC -eq 0 ]] && TEST=PASS || TEST=FAIL

# ── 3b. poc workspace 三臂（与门禁 06-poc-fmt / 07-poc-clippy / 08-poc-test 逐字同命令 ⇒ PD-29）
if cargo fmt --manifest-path poc/Cargo.toml --all -- --check >"$POC_FMT_LOG" 2>&1; then
  POC_FMT=PASS
else
  POC_FMT=FAIL
fi
# POC_FMT_LOG 以前**没有**脱敏（clippy/test/poc-clippy/poc-test/汇总件五个都有）：
# `cargo fmt` 会把 `warning: `/Users/<user>/.cargo/config` is deprecated` 原文写进
# 日志，于是 P6R6 起每一轮的 `*-poc-fmt.log` 都带个人主目录路径（⇒ 清单 **PD-47**）。
# 与 D-46 同一类：入库件不脱敏就等于没脱敏。
redact "$POC_FMT_LOG"
cargo clippy --offline --manifest-path poc/Cargo.toml --workspace --all-targets --all-features -- -D warnings \
  >"$POC_CLIPPY_LOG" 2>&1
POC_CLIPPY_RC=$?
redact "$POC_CLIPPY_LOG"
[[ $POC_CLIPPY_RC -eq 0 ]] && POC_CLIPPY=PASS || POC_CLIPPY=FAIL
cargo test --offline --manifest-path poc/Cargo.toml --workspace --no-fail-fast >"$POC_TEST_LOG" 2>&1
POC_TEST_RC=$?
redact "$POC_TEST_LOG"
[[ $POC_TEST_RC -eq 0 ]] && POC_TEST=PASS || POC_TEST=FAIL
SRC_DIGEST_END="$(src_digest)"

# ── 4. 用例集合计数（计划 §11 固定四式，逐字采用；poc 侧同四式）──────────────
PASSED="$(grep -cE '^test [^ ].* ok$' "$TEST_LOG")"
FAILED="$(grep -cE '^test [^ ].* FAILED$' "$TEST_LOG")"
TARGETS="$(grep -c '^test result: ok' "$TEST_LOG")"
IGNORED="$(awk '/^test result:/{s+=$8} END{print s+0}' "$TEST_LOG")"
POC_PASSED="$(grep -cE '^test [^ ].* ok$' "$POC_TEST_LOG")"
POC_FAILED="$(grep -cE '^test [^ ].* FAILED$' "$POC_TEST_LOG")"
POC_TARGETS="$(grep -c '^test result: ok' "$POC_TEST_LOG")"
POC_IGNORED="$(awk '/^test result:/{s+=$8} END{print s+0}' "$POC_TEST_LOG")"

{
  echo "fmt=$FMT clippy=$CLIPPY(rc=$CLIPPY_RC) test=$TEST(rc=$TEST_RC)"
  echo "测试总量：$PASSED passed / $TARGETS 个测试目标 / $IGNORED ignored / $FAILED failed"
  echo "poc workspace：fmt=$POC_FMT clippy=$POC_CLIPPY(rc=$POC_CLIPPY_RC) test=$POC_TEST(rc=$POC_TEST_RC)"
  echo "poc 测试总量：$POC_PASSED passed / $POC_TARGETS 个测试目标 / $POC_IGNORED ignored / $POC_FAILED failed"
  echo "src_digest_end=$SRC_DIGEST_END"
  [[ "$SRC_DIGEST_START" != "$SRC_DIGEST_END" ]] \
    && echo "证据时效=CHURNED（复验期间源码有改动，结论只覆盖尾部状态）" \
    || echo "证据时效=FRESH"
} >>"$SUMMARY"

# ── 5. 与基线的用例名等价比对（纯搬迁的判定口径）─────────────────────────────
if [[ -n "$BASE" && -f "$BASE" ]]; then
  test_names "$BASE" >"$OUT_DIR/POST-DOCS-VERIFY-$TAG-names-base.txt"
  test_names "$TEST_LOG" >"$OUT_DIR/POST-DOCS-VERIFY-$TAG-names.txt"
  BASE_FILE="$OUT_DIR/POST-DOCS-VERIFY-$TAG-names-base.txt"
  NEW_FILE="$OUT_DIR/POST-DOCS-VERIFY-$TAG-names.txt"
  FULL_DIFF="$(LC_ALL=C diff "$BASE_FILE" "$NEW_FILE" | grep -c '^[<>]')"
  BASE_LEAF="$OUT_DIR/POST-DOCS-VERIFY-$TAG-leaf-base.txt"
  NEW_LEAF="$OUT_DIR/POST-DOCS-VERIFY-$TAG-leaf.txt"
  awk -F:: '{print $NF}' "$BASE_FILE" | LC_ALL=C sort >"$BASE_LEAF"
  awk -F:: '{print $NF}' "$NEW_FILE" | LC_ALL=C sort >"$NEW_LEAF"
  LEAF_DIFF="$(LC_ALL=C diff "$BASE_LEAF" "$NEW_LEAF" | grep -c '^[<>]')"
  BASE_TOTAL="$(wc -l <"$BASE_FILE" | tr -d ' ')"
  NEW_TOTAL="$(wc -l <"$NEW_FILE" | tr -d ' ')"
  {
    echo "基线对比：基线 $BASE"
    echo "用例总数：基线 $BASE_TOTAL → 本次 $NEW_TOTAL"
    echo "全名差异行：${FULL_DIFF}（含模块路径变化，逐条需可归因）"
    echo "叶子名差异行：${LEAF_DIFF}（0 即用例未增未减，计划 §5 的判据）"
    if [[ "$LEAF_DIFF" -ne 0 ]]; then
      echo "叶子名差异明细（< 仅基线有 / > 仅本次有）："
      LC_ALL=C diff "$BASE_LEAF" "$NEW_LEAF" | grep '^[<>]' | head -40 | sed 's/^/  /'
    fi
    if [[ "$LEAF_DIFF" -eq 0 && "$BASE_TOTAL" -eq "$NEW_TOTAL" ]]; then
      echo "集合等价判定=EQUIVALENT（叶子名多重集相同且总数相同）"
    else
      echo "集合等价判定=DRIFT —— 必须逐条归因后才可继续"
    fi
  } >>"$SUMMARY"
else
  echo "基线对比：未提供基线日志，跳过用例集合等价判定" >>"$SUMMARY"
fi

# 汇总件同样必须脱敏：上面两个 `cargo` 步骤会把 rustup / cargo 的 `config is deprecated`
# 告警原文写进 `$SUMMARY`（含本机用户目录），而 `redact` 以前只用在两份日志上 ⇒
# P3 Stage B 定稿时发现 6 份 `POST-DOCS-VERIFY-P3*.txt` 全部漏了脱敏（⇒ 清单 D-46）。
# 不脱敏就不能进 `docs/reports/evidence/`：那是入库文件。
redact "$SUMMARY"

cat "$SUMMARY"

# 与基线的用例名集合差异**不自动判红**：计划 §5 要求的是「逐条可归因」，而不是
# 「必须为 0」——新增一个守护用例就会让叶子名 +1。因此这里只输出明细与结论字样，
# 退出码仍只由 fmt / clippy / test 三色决定（与 quality-gate.sh 的口径一致），但
# 每一色都是「主与 poc 两臂取与」——poc 臂红就等于该色红，不再另开退出码。
[[ "$FMT" == PASS && "$POC_FMT" == PASS ]] || exit 2
[[ "$CLIPPY" == PASS && "$POC_CLIPPY" == PASS ]] || exit 3
[[ "$TEST" == PASS && "$POC_TEST" == PASS ]] || exit 4
exit 0
