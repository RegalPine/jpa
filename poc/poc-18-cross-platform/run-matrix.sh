#!/bin/bash
# POC-18 编译面矩阵（计划 §Stage 9.3 / JPA-09-004 §18）
#
# 目的：交出 P7 新增 crate（collector 五兄弟 + diagnostics + domain + kernel）在
#       多 target 上的**编译面**结论，而不是运行面结论。
#
# 纪律（与 P6/P7 门禁同族）：
#   - 全程 --offline；无网、无 Windows SDK、无 Linux target ⇒ 记「未验证/受阻」，
#     **绝不记 PASS**（O3 最后一项，PD 族）。
#   - macOS 两臂（host arm64 + x86_64 交叉）跑 cargo check，成功即 CHECK-PASS。
#   - x86_64-pc-windows-msvc 只 cargo check --offline：若因原生依赖（libsqlite3-sys
#     的 cc 构建）缺 Windows C 工具链而失败，记 CHECK-BLOCKED（编译面受阻），
#     这不是代码错误、也不是通过。
#   - Linux target 未安装 ⇒ UNVERIFIED。
#
# 结论写在 poc/reports/POC-18-实验报告.md；本脚本只产机器可复跑的原始证据。
exec < /dev/null
export LC_ALL=C
set -u

REPO="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO" || exit 1

DATA="poc/reports/data/poc-18"
LOG="$DATA/matrix.log"
mkdir -p "$DATA"
: > "$LOG"

# 参与编译面的 P7 crate（不含 app-cli/application：它们已由 host 构建+测试覆盖，
# 且会把 storage→libsqlite3-sys 的原生依赖问题与 collector 自身的可移植性混为一谈）。
PKGS=(
  jpa-domain
  jpa-kernel
  jpa-collector-core
  jpa-collector-jmx
  jpa-collector-attach
  jpa-collector-jfr
  jpa-collector-otel
  jpa-diagnostics
)
PKG_ARGS=()
for p in "${PKGS[@]}"; do PKG_ARGS+=(-p "$p"); done

installed_targets() { rustup target list --installed 2>/dev/null; }

# target -> 归档键 + 期望动作
check_target() {
  local tgt="$1" mode="$2"   # mode: real | check-only
  if ! installed_targets | grep -Fxq "$tgt"; then
    echo "=== TARGET $tgt ===" >> "$LOG"
    echo "target 未安装（rustup target list --installed 无此行）" >> "$LOG"
    echo "RESULT $tgt = UNVERIFIED" | tee -a "$LOG"
    return 0
  fi
  echo "=== TARGET $tgt (mode=$mode) ===" >> "$LOG"
  local start; start=$(( $(wc -l < "$LOG") + 1 ))
  # 交叉 macOS 臂用 --offline 的 cargo check；失败时打印尾部若干行到日志。
  if cargo check --offline --target "$tgt" "${PKG_ARGS[@]}" >> "$LOG" 2>&1; then
    echo "RESULT $tgt = CHECK-PASS" | tee -a "$LOG"
  else
    # 区分「代码编译错误」与「原生工具链缺失导致 build script 失败」：
    # 后者出现在 cc-rs / build script 层，不代表目标平台代码不可编译。
    # 只扫本轮 target 之后追加的行，避免被前序 target 的历史污染。
    if tail -n +"$start" "$LOG" | grep -q "error occurred in cc-rs"; then
      echo "RESULT $tgt = CHECK-BLOCKED (原生 C 工具链缺失, 非代码错误)" | tee -a "$LOG"
    else
      echo "RESULT $tgt = CHECK-FAIL" | tee -a "$LOG"
    fi
  fi
}

echo "# POC-18 编译面矩阵 · $(date -u +%Y-%m-%dT%H:%M:%SZ)" >> "$LOG"
echo "# 已安装 target:" >> "$LOG"
installed_targets | sed 's/^/#   /' >> "$LOG"

# 1) 宿主 arm64（实跑编译面）
check_target aarch64-apple-darwin real
# 2) x86_64-apple-darwin（交叉 macOS 编译面）
check_target x86_64-apple-darwin real
# 3) x86_64-pc-windows-msvc（仅 cargo check --offline）
check_target x86_64-pc-windows-msvc check-only
# 4) Linux：计划明确点名，本机未安装 ⇒ 记未验证（走 check_target 的 UNVERIFIED 分支）
check_target x86_64-unknown-linux-gnu check-only
check_target aarch64-unknown-linux-gnu check-only

echo "--- 汇总 ---" | tee -a "$LOG"
grep '^RESULT' "$LOG" | tee -a "$LOG"
