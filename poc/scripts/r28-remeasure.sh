#!/usr/bin/env bash
# R-28 复测：B-hybrid / concurrent-read 的 ≥20 样本 + 臂序反序控制实验。
#
# 为什么需要这三步（P3 计划 §1、POC-07 报告 §9.5 / §12 第 3 条）：
# 最终门禁轮 B concurrent-read 中位 202.56 / max 241.29 ms 超 §9.2 门槛 181.91，
# 而基线四轮是 125.73 / 126.56 / 133.61 / max 139.93——两组区间不重叠。
# 3 次重复压不住尾部，无法区分「整体右移的真实回归」与「单点 outlier」，
# 也无法排除「同进程串行里后跑臂被前跑臂垫高」（§9.1 已实测臂末高水位随臂序翻转）。
# 因此：
#   step 1  单臂单场景 24 样本（隔离环境，无跨臂副作用）→ 拿真实 p95 与分布
#   step 2  三臂正序 24 样本（与基线同上下文，但样本量足够）
#   step 3  三臂反序 24 样本（控制实验：若 B 在反序里变快 → 臂序混淆因子成立）
# 判定规则（写死在这里，避免事后挑选）：
#   · p95 ≤ 181.91 → DoD-4 转 PASS（R-28 关闭）
#   · p95 > 181.91 且正序/反序两轮方向一致 → 真实回归，走新 ADR 修订门槛
#   · p95 > 181.91 但两轮方向不一致 → 臂序/环境混淆，维持 CONDITIONAL 并登记
set -euo pipefail
export LC_ALL=C
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
BIN="poc/target/release/poc-07-storage"
DATA="poc/reports/data"
mkdir -p "$DATA"
[[ -x "$BIN" ]] || cargo build --offline --release --manifest-path poc/Cargo.toml -p poc-07-storage

run() {
  local label="$1"; shift
  echo "════════ $label ════════"
  local log="$DATA/R28-$label.log"
  set +e
  "$@" >"$log" 2>&1
  local rc=$?
  set -e
  echo "退出码=$rc 日志=$log"
  grep -E "concurrent-read" "$log" | head -6 || true
  echo
}

# step 1：单臂单场景 24 样本（--no-gate：单臂必然缺另外两臂的门槛项）
run forward-b-24 "$BIN" remeasure \
  --arm B-hybrid --scenario concurrent-read --samples 24 --stem R28-forward-b-24 --no-gate
rm -rf "$DATA/1000000rows-remeasure"

# step 2：三臂正序 20 样本（与基线同上下文，但样本量足够）
run forward-3arm-20 "$BIN" run --arm-order forward --samples 20 --stem R28-forward-3arm-20 --no-gate
rm -rf "$DATA/1000000rows" "$DATA/1000000rows-remeasure"

# step 3：三臂反序 20 样本（控制实验）
run reverse-3arm-20 "$BIN" run --arm-order reverse --samples 20 --stem R28-reverse-3arm-20 --no-gate
rm -rf "$DATA/1000000rows" "$DATA/1000000rows-remeasure"

echo "R-28 复测三步全部执行完毕"
