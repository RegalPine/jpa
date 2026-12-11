#!/usr/bin/env bash
# JMX 在线冒烟驱动（计划 §Stage 4 的实证面；§9.5 门禁步 `30-live-smoke` 的雏形）。
#
# 为什么要有这个脚本而不是「手工跑一次」：本 Stage 修掉的两件事——通配名展开
# （`isPattern()` + `queryNames`）与 §13.4 陈旧值接线——都属于「假桥永远测不出来」
# 的一类。CI 里一百多条用例全绿也不代表 `MemoryPool / GarbageCollector / BufferPool`
# 真能采到，必须有一件能在真 JVM 上复跑、并能被门禁调用的东西。
#
# 每臂做四步：编译桥 → 起一台在线目标 JVM → 跑 `live_smoke` example → 收尸并
# 断言没有遗留桥进程（计划风险表「Bridge 子进程泄漏 / 僵尸」的实测面）。
#
# 用法：
#   crates/collector-jmx/java/smoke.sh              # 只跑 JDK 21 臂
#   SMOKE_JDK8=/…/jdk1.8.0_202…/Contents/Home \
#     crates/collector-jmx/java/smoke.sh            # 再加 JDK 8 臂（Rosetta）
#
# 纪律：
# - `java_home` 的返回值不可信（本机实测 `-v 1.8` 会回一台没有 javac 的 JRE），
#   故每臂都用 `$JDK/bin/javac -version` 实校后才用。
# - javac 一律带 `-encoding UTF-8`：源码注释里有中文，而 JDK 8~17 的默认编码是平台
#   编码（本机回 ASCII），不带就一路 `未编码 ASCII 字符` 告警把真告警冲掉（JDK 18+
#   才默认 UTF-8）。同一份源要两臂都能编，是 `§15.7` 「Bridge 版本兼容」的字面要求。
# - 本机没有 `timeout` 命令，超时逻辑在 Rust 侧（`read_timeout`）与
#   `OnlineTarget` 的自检秒数里，不在脚本里造。
set -uo pipefail
# bash 3.2 在 UTF-8 locale 下会把紧跟变量名的全角字符并进标识符，故固定 C locale；
# 变量引用一律写 ${VAR}。
export LC_ALL=C

HERE="$(cd "$(dirname "$0")" && pwd)"
CRATE="$(cd "${HERE}/.." && pwd)"
ROOT="$(cd "${CRATE}/../.." && pwd)"
POC13="${ROOT}/poc/poc-13-jvm-online/java"
OUT="${ROOT}/target/jmx-bridge"
JDK21="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
TARGET_MS="${TARGET_MS:-60000}"
rc=0

ver() { "${1}/bin/java" -version 2>&1 | head -1; }

# run_arm <标签> <JAVA_HOME> <target javac 参数…>
run_arm() {
  local label="$1" jdk="$2"
  shift 2
  local classes="${OUT}/${label}/classes"
  local tclasses="${OUT}/${label}/target-classes"

  echo "===== 臂 ${label} ====="
  if [ ! -x "${jdk}/bin/javac" ]; then
    echo "SKIPPED：${jdk}/bin/javac 不可执行（这是一台 JRE 或路径不存在，不是「不支持」）"
    return 0
  fi
  echo "宿主：$(ver "${jdk}")"

  rm -rf "${classes}" "${tclasses}"
  mkdir -p "${classes}" "${tclasses}"

  # 桥源：JDK 8 世代需要把 tools.jar 放进 classpath（9+ 靠 jdk.attach 模块，不需要）。
  local cp=""
  if [ -f "${jdk}/lib/tools.jar" ]; then
    cp="-cp ${jdk}/lib/tools.jar"
  fi
  # shellcheck disable=SC2086
  if ! "${jdk}/bin/javac" -Xlint:all -encoding UTF-8 ${cp} -d "${classes}" \
      "${HERE}/com/jpa/bridge/Json.java" "${HERE}/com/jpa/bridge/JmxBridge.java"; then
    echo "FAIL：桥编译失败（${label}）"
    return 1
  fi
  if ! "${jdk}/bin/javac" -nowarn -encoding UTF-8 -d "${tclasses}" "${POC13}/OnlineTarget.java" "$@"; then
    echo "FAIL：目标编译失败（${label}）"
    return 1
  fi

  # 目标 JVM：先起、后采。`--add-opens` 不需要（只读标准 MBean）。
  "${jdk}/bin/java" -Xmx128m -cp "${tclasses}" OnlineTarget "${TARGET_MS}" &
  local tpid=$!
  sleep 2
  if ! kill -0 "${tpid}" 2>/dev/null; then
    echo "FAIL：目标 JVM 起不来（pid ${tpid} 已退出）"
    return 1
  fi
  echo "目标 JVM pid=${tpid}"

  local status=0
  # `SMOKE_ARGS` 原样转给 `live_smoke`：按需面（`--thread-detail --thread-cpu`）与
  # 机器可读汇总（`--json`）都得能在不改脚本的前提下开——门禁要的是同一条命令
  # 可复跑，而不是每次新增旗标就改一次脚本。
  ( cd "${ROOT}" && cargo run --offline -q -p jpa-collector-jmx --example live_smoke -- \
      --java-home "${jdk}" --classes "${classes}" --pid "${tpid}" ${SMOKE_ARGS:-} ) || status=$?

  # 收尸：目标与桥都不许留下。
  kill "${tpid}" 2>/dev/null
  wait "${tpid}" 2>/dev/null
  local left
  left="$(pgrep -f "com.jpa.bridge.JmxBridge" | wc -l | tr -d ' ')"
  if [ "${left}" != "0" ]; then
    echo "FAIL：冒烟结束后仍残留 ${left} 个桥进程（会话 Drop 必杀没生效）"
    pgrep -f "com.jpa.bridge.JmxBridge" | while read -r pid; do kill "${pid}" 2>/dev/null; done
    status=$((status == 0 ? 1 : status))
  else
    echo "桥进程残留：0"
  fi
  echo "臂 ${label} 退出码：${status}"
  return "${status}"
}

mkdir -p "${OUT}"
run_arm "jdk21" "${JDK21}" || rc=1

if [ -n "${SMOKE_JDK8:-}" ]; then
  run_arm "jdk8" "${SMOKE_JDK8}" -source 8 -target 8 || rc=1
fi

echo "===== 冒烟总结：rc=${rc} ====="
exit "${rc}"
