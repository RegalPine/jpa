#!/usr/bin/env bash
# Attach / Thread Dump 真机冒烟驱动（计划 §Stage 5 的实证面；POC-13 臂 2/3/5 + POC-14 F 臂）。
#
# 为什么必须有它：`src/` 里 150 条用例全跑在脚本化假源上，它们能证明判定逻辑，证不了
# 「假源里写的形状就是 HotSpot 真产出的形状」。本 Stage 最关键的一条结论——`Locked
# ownable synchronizers` 由 **`-l`** 决定而不是由 jcmd/jstack 决定——直接推翻了计划
# §Stage 5 与 `JPA-04-007:34/:368` 的原文口径（P3 D-33 已就地更正，P7 入口文档 D-156）。
# 推翻规范原文必须有可复跑的真机证据，不能只把手工 shell 观察写成代码注释。
#
# 用法：
#   crates/collector-attach/java/smoke.sh                # 只跑 JDK 21 臂
#   SMOKE_JDK8=/…/jdk1.8.0_202…/Contents/Home \
#     crates/collector-attach/java/smoke.sh              # 再加 JDK 8 臂（Rosetta）
#
# 退出码（`JPA-07-009 §5.5` 的字面要求）：
#   0 全部通过；1 有 FAIL；2 有 SKIPPED（依赖缺失）且无 FAIL。
#   「本机没装 jstack」既不是 PASS 也不是 FAIL——记 PASS 是造假，记 FAIL 会把环境问题
#   混进代码缺陷，两者都会污染门禁台账，所以单列一个码并把原因写进状态文件。
#
# 纪律（与 `collector-jmx/java/smoke.sh` 同源）：
# - `java_home` 的返回值不可信（本机实测 `-v 1.8` 会回一台没有 javac 的 JRE），
#   每臂都用 `$jdk/bin/javac -version` 实校；
# - javac 必带 `-encoding UTF-8`（源码注释含中文，JDK 8~17 默认平台编码）；
# - 本机没有 `timeout` 命令，超时逻辑在 Rust 侧（`CapturePlan::timeout` 与
#   `LockTarget --life-seconds`），不在脚本里造；
# - PID 从目标自述的 `LOCK_TARGET … pid=` 行取，不用 `pgrep` 猜（多实例并发时会串台）。
set -uo pipefail
export LC_ALL=C

HERE="$(cd "$(dirname "$0")" && pwd)"
CRATE="$(cd "${HERE}/.." && pwd)"
ROOT="$(cd "${CRATE}/../.." && pwd)"
OUT="${ROOT}/target/attach-bridge"
DATA="${SMOKE_DATA:-${ROOT}/poc/reports/data}"
STATE="${ROOT}/.scratch/probe/attach-smoke-status.txt"
JDK21="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
TARGET_LIFE="${TARGET_LIFE:-300}"
TD_ROUNDS="${TD_ROUNDS:-5}"
rc=0
skipped=0

mkdir -p "${DATA}" "$(dirname "${STATE}")"
: > "${STATE}"

note() { echo "$1" | tee -a "${STATE}"; }

# redact <文件>：入库证据的写盘出口统一脱敏。两条规则与
# `scripts/verify-increment.sh::redact` 逐字一致（先真家目录、后 `/Users/*` 泛形；
# 颠倒会让 `/Users/name/repo` 只剩 `$HOME/repo` 以外的形状）。为什么必须落在脚本里：
# 门禁 `15-redact-scan` 的扫描面按文件名模式圈定，只靠手工补脱敏等于「换个文件名
# 就绕过自检」（⇒ PD-48）。主机名与 PID 保留——它们是采集事实，删了失去证据价值。
redact() {
  sed -e "s|$HOME|\$HOME|g" -e 's|/Users/[^/[:space:]":,;)]*|$HOME|g' "$1" > "$1.redacted" \
    && mv "${1}.redacted" "$1"
}

# run_arm <标签> <JAVA_HOME> <目标 javac 附加参数…>
run_arm() {
  local label="$1" jdk="$2"
  shift 2
  local classes="${OUT}/${label}/classes"
  local javac="${jdk}/bin/javac"
  local jcmd="${jdk}/bin/jcmd"
  local jstack="${jdk}/bin/jstack"

  echo "===== 臂 ${label} ====="
  note "${label}: JAVA=$( "${jdk}/bin/java" -version 2>&1 | head -1 )"

  if [ ! -x "${javac}" ]; then
    note "${label}: SKIPPED —— ${javac} 不可执行（这是一台 JRE 或路径不存在，不是「不支持」）"
    skipped=1
    return 0
  fi

  rm -rf "${classes}"
  mkdir -p "${classes}"
  local cp=""
  if [ -f "${jdk}/lib/tools.jar" ]; then
    cp="-cp ${jdk}/lib/tools.jar"
  fi
  # shellcheck disable=SC2086
  if ! "${javac}" -Xlint:all -encoding UTF-8 ${cp} "$@" -d "${classes}" \
      "${HERE}/com/jpa/bridge/Json.java" "${HERE}/com/jpa/bridge/AttachBridge.java" \
      "${HERE}/com/jpa/smoke/LockTarget.java"; then
    note "${label}: FAIL —— 桥或目标负载编译失败"
    return 1
  fi

  local target_log="${OUT}/${label}/lock-target.log"
  "${jdk}/bin/java" -Xmx128m -cp "${classes}" com.jpa.smoke.LockTarget \
      --life-seconds "${TARGET_LIFE}" > "${target_log}" 2>&1 &
  local tpid=""
  local waited=0
  while [ "${waited}" -lt 30 ]; do
    tpid="$(sed -n 's/.* pid=\([0-9][0-9]*\)$/\1/p' "${target_log}" | head -1)"
    [ -n "${tpid}" ] && break
    sleep 1
    waited=$((waited + 1))
  done
  if [ -z "${tpid}" ]; then
    note "${label}: FAIL —— 目标 JVM 没自述 pid（日志见 ${target_log}）"
    return 1
  fi
  echo "目标 pid=${tpid}：$(cat "${target_log}" | head -1)"
  note "${label}: LOCK_TARGET ${tpid} $(head -1 "${target_log}")"

  local status=0

  # ── 第 1 步：Attach 桥六操作往返（attach_live_smoke example）──
  local json="${DATA}/POC-13-attach-${label}.json"
  if ( cd "${ROOT}" && cargo run --offline -q -p jpa-collector-attach --example attach_live_smoke -- \
        --java-home "${jdk}" --classes "${classes}" --pid "${tpid}" --json "${json}" ); then
    redact "${json}"
    note "${label}: PASS —— attach 六操作往返（数据 ${json}，已脱敏）"
  else
    note "${label}: FAIL —— attach 链路未走通（详见上方 FAIL 条目）"
    status=1
  fi

  # ── 第 2 步：Thread Dump 双通道差分（真 jcmd / jstack）──
  if [ ! -x "${jcmd}" ] || [ ! -x "${jstack}" ]; then
    note "${label}: SKIPPED —— 缺 jcmd 或 jstack（${jcmd} / ${jstack}），\
差分臂未跑；本结论来自缺臂环境，不得计入 PASS"
    skipped=1
  else
    local td_log="${DATA}/POC-13-threaddump-${label}.txt"
    # 先落盘再判文件：直接接 `| grep -q` 会让 grep 匹配后提前关管道，`tee` 收到
    # SIGPIPE 而在 `pipefail` 下把整条流水判成非零——真采到了却报 FAIL。
    ( cd "${ROOT}" && JPA_TD_PID="${tpid}" JPA_TD_JCMD="${jcmd}" JPA_TD_JSTACK="${jstack}" \
        JPA_TD_MAJOR="${JPA_TD_MAJOR:-21}" JPA_TD_HELD=2 JPA_TD_ROUNDS="${TD_ROUNDS}" \
        cargo test --offline -p jpa-collector-attach --test thread_dump_live -- \
        --nocapture --test-threads=1 ) 2>&1 | tee "${td_log}"
    if grep -q 'test result: ok\.' "${td_log}"; then
      redact "${td_log}"
      note "${label}: PASS —— 双通道差分 ${TD_ROUNDS} 轮（数据 ${td_log}，已脱敏）"
      # 不得用 `^F 臂：` 这一类行首锚：`--nocapture` 下 cargo 会先把
      # `test <名> ... ` 写到同一行，eprintln 的内容落在行中而不是行首。本轮实测
      # 锚定写法只捞出了第二条（它正好落在新行上），F 臂开销与自污染两行全部丢失。
      grep -oE 'F 臂：.*|真机虚拟线程可见性：.*|自持锁注入：.*' "${td_log}" \
        > "${DATA}/POC-14-F-arm-${label}.txt"
      redact "${DATA}/POC-14-F-arm-${label}.txt"
      cat "${DATA}/POC-14-F-arm-${label}.txt"
    else
      note "${label}: FAIL —— 真机差分未过（详见 ${td_log}）"
      status=1
    fi
  fi

  # ── 收尸：目标与桥都不许留下 ──
  kill "${tpid}" 2>/dev/null
  sleep 1
  kill -9 "${tpid}" 2>/dev/null
  local left_target left_bridge
  left_target="$(pgrep -f "com.jpa.smoke.LockTarget" | wc -l | tr -d ' ')"
  left_bridge="$(pgrep -f "com.jpa.bridge.AttachBridge" | wc -l | tr -d ' ')"
  if [ "${left_target}" != "0" ] || [ "${left_bridge}" != "0" ]; then
    note "${label}: FAIL —— 冒烟后残留 目标 ${left_target} / 桥 ${left_bridge}（Drop 必杀没生效）"
    pgrep -f "com.jpa.bridge.AttachBridge" | while read -r pid; do kill "${pid}" 2>/dev/null; done
    pgrep -f "com.jpa.smoke.LockTarget" | while read -r pid; do kill "${pid}" 2>/dev/null; done
    status=1
  else
    note "${label}: 残留进程 0（目标与桥都已收尸）"
  fi
  return "${status}"
}

mkdir -p "${OUT}"
run_arm "jdk21" "${JDK21}" || rc=1

if [ -n "${SMOKE_JDK8:-}" ]; then
  # JDK 8 的 Thread.print 只认 -l（实测第 5 条），且 jstack 8u202 连 -e 都没有；
  # 这一臂跑的是「同一份源两代 JDK 都编得过 + attach 通道在 tools.jar 下仍可用」。
  JPA_TD_MAJOR=8 run_arm "jdk8" "${SMOKE_JDK8}" -source 8 -target 8 || rc=1
else
  note "jdk8: SKIPPED —— 未设 SMOKE_JDK8，本臂整体未跑（不是「不支持」）"
  skipped=1
fi

# ───────────────────────── 出口脱敏普查（不得逐件依赖各步自己 redact） ─────────────────────────
# 本轮实测：`POC-13-attach-{jdk21,jdk8}.json` 里带着 `$HOME` 绝对路径（含用户名）进了
# 证据目录——那一步确实调了 `redact`，但文件是**手工跑 `attach_live_smoke --json`** 产出的，
# 根本没进本脚本的逐步管道（⇒ 入口 PD-55）。所以收尾无条件扫一遍目录而不是只在
# 自己的步骤里洗：手工跑出的文件也会被洗掉，且洗不掉就判 FAIL。
verify_redacted() {
  local leaked=0 f
  for f in "${DATA}"/POC-13-attach-*.json "${DATA}"/POC-13-threaddump-*.txt \
           "${DATA}"/POC-13-arms-*.json "${DATA}"/POC-14-F-arm-*.txt; do
    [ -f "${f}" ] || continue
    grep -q '/Users/' "${f}" && redact "${f}"
    if grep -q "/Users/\|$(printf '%s' "${HOME}")" "${f}"; then
      note "redact: FAIL —— ${f} 仍带本机绝对路径"
      leaked=1
    fi
  done
  return "${leaked}"
}
if ! verify_redacted; then
  rc=1
fi

if [ "${rc}" -eq 0 ] && [ "${skipped}" -ne 0 ]; then
  echo "===== 冒烟总结：rc=2（无 FAIL，但有 SKIPPED 臂；详见 ${STATE}）====="
  exit 2
fi
echo "===== 冒烟总结：rc=${rc}（状态文件 ${STATE}）====="
exit "${rc}"
