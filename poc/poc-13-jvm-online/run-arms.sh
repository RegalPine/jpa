#!/usr/bin/env bash
# POC-13 四臂（Discovery / Attach / Thread Dump / Capability）的真机驱动（计划 §Stage 5 附带补验）。
#
# 为什么要有独立脚本：`src/main.rs` 依赖三个环境事实（JDK 位置、目标类目录、输出路径），
# 而这三件都不能猜——`/usr/libexec/java_home -v 1.8` 在本机实测会回一台**没有 javac 的
# JRE**（入口文档 §4），按猜的结果跑，整臂挂在「命令不存在」上会被读成「本机不支持 attach」。
# 故定位、实校、编译、收尸全部固定在脚本里，Rust 侧只接受已验证的输入。
#
# 用法：
#   poc/poc-13-jvm-online/run-arms.sh                       # 只跑 JDK 21 臂
#   POC13_JDK8=/…/jdk1.8.0_202…/Contents/Home \
#     poc/poc-13-jvm-online/run-arms.sh                     # 再加 JDK 8 臂（Rosetta）
#
# 退出码（`JPA-07-009 §5.5`）：0 全通过；1 有 FAIL；2 有 SKIPPED 且无 FAIL。
#
# 纪律（与 `crates/collector-attach/java/smoke.sh` 同源，逐字对齐输出目录 —— PD-51）：
# - 目标负载**复用产品侧那一份源**并编到同一个 `${ROOT}/target/attach-bridge/<臂>/classes`：
#   §17.4「固定条件」要求对照臂跑同一份字节码，在 poc 目录留副本迟早让两处 HOLDERS 漂移；
# - javac 必带 `-encoding UTF-8`（源码注释含中文）；
# - 本机没有 `timeout`，超时上限经 `POC13_BUDGET_SECS` 交给 Rust 侧（`jdk::run` 的 deadline）；
# - 每个 JSON 写盘出口都过 `redact`（PD-48：门禁扫描面按文件名圈定，只靠手工补等于可绕过）。
set -uo pipefail
export LC_ALL=C

# 这里曾写过一行少一个收尾引号的 `HERE="$(cd "$(dirname "$0") && pwd)"`：双引号不闭合，
# 报错却落在文件末尾（`line 157: unexpected EOF while looking for matching '"'`），靠读报错
# 行号根本找不到现场，只能用 `head -n N | bash -n` 二分定位。故写法直接沿用
# `crates/collector-attach/java/smoke.sh:30` 的已验证形状（PD-51：两处脚本同形才好对账）。
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "${HERE}/../.." && pwd)"
OUT="${ROOT}/target/attach-bridge"
DATA="${ROOT}/poc/reports/data"
STATE="${ROOT}/.scratch/probe/poc13-arms-status.txt"
JDK21="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
TARGET_SRC="${ROOT}/crates/collector-attach/java/com/jpa/smoke/LockTarget.java"
TARGET_LIFE="${POC13_TARGET_LIFE:-240}"
ROUNDS="${POC13_ROUNDS:-5}"
rc=0
skipped=0

mkdir -p "${DATA}" "$(dirname "${STATE}")"
: > "${STATE}"
note() { echo "$1" | tee -a "${STATE}"; }

redact() {
  sed -e "s|$HOME|\$HOME|g" -e 's|/Users/[^/[:space:]":,;)]*|$HOME|g' "$1" > "$1.redacted" \
    && mv "${1}.redacted" "$1"
}

# run_arm <标签> <JAVA_HOME> <javac 附加参数…>
run_arm() {
  local label="$1" jdk="$2"
  shift 2
  local classes="${OUT}/${label}/classes"
  local javac="${jdk}/bin/javac"
  local json="${DATA}/POC-13-arms-${label}.json"
  local log="${OUT}/${label}/arms.log"

  echo "===== 臂 ${label} ====="
  if [ ! -d "${jdk}" ]; then
    note "${label}: SKIPPED —— ${jdk} 不存在（不是「不支持」）"
    skipped=1
    return 0
  fi
  if [ ! -x "${javac}" ]; then
    note "${label}: SKIPPED —— ${javac} 不可执行（这是一台 JRE）"
    skipped=1
    return 0
  fi
  if [ ! -f "${TARGET_SRC}" ]; then
    note "${label}: FAIL —— 缺 ${TARGET_SRC}，四臂没有目标可起"
    return 1
  fi

  rm -rf "${classes}"
  # `mkdir -p` 不可省：JDK 8 的 javac 对 `-d` 指向不存在的目录直接报「找不到目录」退出（JDK 9+ 会自建），
  # 而在 `LC_ALL=C` 下那行中文错误还被打成 `?????:`（本机实测）—— 两者叠起来会把「没建目录」
  # 伪装成一个读不懂的非法参数错误。与 smoke.sh 的编译前 mkdir 同形。
  mkdir -p "${classes}" "$(dirname "${log}")"
  # 只编目标负载：本 crate 的四臂刻意不起 AttachBridge.java（臂 4 用 JDK 自带 jcmd 当独立
  # 证人，起桥就等于把产品侧的胶水层也算进了被测面，独立性当场归零）。
  if ! "${javac}" -Xlint:all -encoding UTF-8 "$@" -d "${classes}" "${TARGET_SRC}" \
      >"${log}" 2>&1; then
    note "${label}: FAIL —— 目标负载编译失败（详见 ${log}）"
    cat "${log}"
    return 1
  fi
  note "${label}: javac=$("${javac}" -version 2>&1 | head -1)"

  if ! cargo build --offline --release --manifest-path "${ROOT}/poc/Cargo.toml" \
      -p poc-13-jvm-online >>"${log}" 2>&1; then
    note "${label}: FAIL —— poc-13-jvm-online 编译失败（详见 ${log}）"
    return 1
  fi

  POC13_JDK="${jdk}" \
  POC13_CLASSES="${classes}" \
  POC13_OUT="${json}" \
  POC13_ROUNDS="${ROUNDS}" \
  POC13_TARGET_LIFE="${TARGET_LIFE}" \
  POC13_BUDGET_SECS="${POC13_BUDGET_SECS:-30}" \
    cargo run --offline --release --manifest-path "${ROOT}/poc/Cargo.toml" \
      -p poc-13-jvm-online >>"${log}" 2>&1
  local code=$?
  redact "${json}" 2>/dev/null

  case "${code}" in
    0) note "${label}: PASS —— 四臂全部实测（rc=0，证据 ${json}）" ;;
    2)
      note "${label}: SKIPPED —— 环境不具备（rc=2）：$(grep -m1 '^SKIPPED' "${log}" | cut -c1-160)"
      skipped=1
      ;;
    *)
      note "${label}: FAIL —— rc=${code}：$(grep -m1 '^FINDING' "${log}" | cut -c1-160)"
      return 1
      ;;
  esac

  # 四臂的判定行抽出来直接进状态文件：报告 §8.2 要逐字引用，不能让读者去翻 JSON。
  grep -oE '"capability": "[^"]*", "label": "[^"]*"' "${json}" \
    | sed 's/"capability": //; s/"label": //' | tee -a "${STATE}" >/dev/null

  # ── 收尸：目标与负面臂的 JVM 都不许留下（R-71 的 PoC 侧对应物）──
  sleep 1
  local left
  left="$(pgrep -f "com.jpa.smoke.LockTarget" | wc -l | tr -d ' ')"
  if [ "${left}" != "0" ]; then
    note "${label}: FAIL —— 跑完残留 ${left} 台目标（kill+wait 没生效）"
    pgrep -f "com.jpa.smoke.LockTarget" | while read -r pid; do kill "${pid}" 2>/dev/null; done
    return 1
  fi
  note "${label}: 残留进程 0"

  # 独立复测的关键结论必须落在档上（PD-50：行首锚在 `--nocapture` 下会静默丢数据，
  # 故用 -oE 抓「键: 值」形状并断言条数）。
  local determinant
  determinant="$(grep -oE '"determinant": "[^"]*"' "${json}" | head -1 | cut -d'"' -f4)"
  local claim
  claim="$(grep -oE '"spec_claim_holds": (true|false)' "${json}" | head -1 | cut -d' ' -f2)"
  if [ -z "${determinant}" ] || [ -z "${claim}" ]; then
    note "${label}: FAIL —— 证据里读不到 determinant/spec_claim_holds（写盘或抽行失效）"
    return 1
  fi
  note "${label}: 独立复测 determinant=${determinant} spec_claim_holds=${claim}"
  return 0
}

mkdir -p "${OUT}"
run_arm "jdk21" "${JDK21}" || rc=1

if [ -n "${POC13_JDK8:-}" ]; then
  # JDK 8 臂的看点：Rosetta 下同一份字节码 + `jstack -l` 与 `jcmd Thread.print -l` 是否同形。
  run_arm "jdk8" "${POC13_JDK8}" -source 8 -target 8 || rc=1
else
  note "jdk8: SKIPPED —— 未设 POC13_JDK8，本臂整体未跑（不是「不支持」）"
  skipped=1
fi

if [ "${rc}" -eq 0 ] && [ "${skipped}" -ne 0 ]; then
  echo "===== POC-13 四臂：rc=2（无 FAIL，但有 SKIPPED 臂；详见 ${STATE}）====="
  exit 2
fi
echo "===== POC-13 四臂：rc=${rc}（状态文件 ${STATE}）====="
exit "${rc}"
