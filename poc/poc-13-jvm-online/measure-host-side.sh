#!/usr/bin/env bash
# POC-14 的「宿主侧」足迹测量：监视器进程族（live_smoke + JmxBridge 子 JVM）的合计 RSS。
#
# 为什么单独立一件：`/usr/bin/time -l live_smoke` 只量得到 Rust 父进程自己。
# 真正的采集面是**两个进程**——Rust 侧 + Java 桥子进程（`crates/collector-jmx/src/bridge.rs`
# 用 tokio::process 起的），而 `getrusage(RUSAGE_CHILDREN)` 的 maxrss 是「本进程与其已等待
# 的子进程里的最大值」而不是合计值。直接拿父进程 RSS 当「诊断对宿主环境的影响」（§17.1）
# 会系统性低报，低报的量恰好是桥 JVM 的整个堆 + metaspace。
#
# 因此这里按固定周期 `ps` 采样，把同一时刻进程族内所有成员的 RSS **相加**再取峰值：
# 峰值合计才是「开一次在线监控会占掉多少宿主内存」这个问法的正确答案。
#
# 依据：JPA-09-004 §17.1（对目标 JVM 和宿主环境的影响）、§17.3（JVM Process Memory）、
# §17.4（固定负载 / 预热 / 重复 / 记录环境）。
#
# 用法：
#   poc/poc-13-jvm-online/measure-host-side.sh
#   HOST_SECONDS=90 HOST_RUNS=3 poc/poc-13-jvm-online/measure-host-side.sh
#
# 输出：poc/reports/data/POC-14-host-side.tsv（逐样本）+ POC-14-host-side.txt（汇总）
set -uo pipefail
export LC_ALL=C

HERE="$(cd "$(dirname "$0")" && pwd)"
POC="$(cd "${HERE}/.." && pwd)"
ROOT="$(cd "${POC}/.." && pwd)"
DATA="${ROOT}/poc/reports/data"
JAVA_HOME_ARM="${POC14_JDK:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
OUT="${ROOT}/target/poc-13-jmx-arm"
CLASSES="${OUT}/classes"
TARGET_CLASSES="${OUT}/target-classes"
SMOKE_BIN="${ROOT}/target/release/examples/live_smoke"

MONITOR_SECONDS="${HOST_SECONDS:-45}"
TARGET_SECONDS=$((MONITOR_SECONDS + 15))
RUNS="${HOST_RUNS:-2}"
SAMPLE_MS="${HOST_SAMPLE_MS:-500}"
TSV="${DATA}/POC-14-host-side.tsv"
SUMMARY="${DATA}/POC-14-host-side.txt"
rc=0

die() { echo "FATAL：$*" >&2; exit 1; }

[ -x "${JAVA_HOME_ARM}/bin/java" ] || die "${JAVA_HOME_ARM} 没有可执行的 java"
[ -x "${SMOKE_BIN}" ] || die "缺 ${SMOKE_BIN}（先跑 measure-jmx-arm.sh 或 cargo build --release --example live_smoke）"
[ -d "${CLASSES}" ] || die "缺桥 class：${CLASSES}"
[ -d "${TARGET_CLASSES}" ] || die "缺目标 class：${TARGET_CLASSES}"
mkdir -p "${DATA}"

# 只数进程族内的成员：Rust 监视器 + 桥 JVM。目标 JVM 不在内（它的 RSS 由
# measure-jmx-arm.sh 的 /usr/bin/time -l 量，两者混算会分不清「谁变贵了」）。
family_rss() {
  local smoke_pids bridge_pids total pid rss
  total=0
  smoke_pids="$(pgrep -x live_smoke 2>/dev/null || true)"
  bridge_pids="$(pgrep -f 'com\.jpa\.bridge\.JmxBridge' 2>/dev/null || true)"
  for pid in ${smoke_pids} ${bridge_pids}; do
    rss="$(ps -o rss= -p "${pid}" 2>/dev/null | tr -d ' ')"
    [ -n "${rss}" ] || continue
    total=$((total + rss))
  done
  echo "${total}"
}

family_members() {
  local n=0
  n=$((n + $(pgrep -x live_smoke 2>/dev/null | wc -l | tr -d ' ')))
  n=$((n + $(pgrep -f 'com\.jpa\.bridge\.JmxBridge' 2>/dev/null | wc -l | tr -d ' ')))
  echo "${n}"
}

CURRENT_TPID=""
CURRENT_MPID=""
cleanup() {
  [ -n "${CURRENT_MPID}" ] && kill "${CURRENT_MPID}" 2>/dev/null
  [ -n "${CURRENT_TPID}" ] && kill "${CURRENT_TPID}" 2>/dev/null
  pgrep -f 'com\.jpa\.bridge\.JmxBridge' 2>/dev/null | while read -r pid; do kill "${pid}" 2>/dev/null; done
  CURRENT_MPID=""; CURRENT_TPID=""
}
trap cleanup EXIT INT TERM

: >"${TSV}"
printf 'run\tsample_ms\tfamily_rss_kb\tmembers\trust_rss_kb\tbridge_rss_kb\ttarget_rss_kb\n' >>"${TSV}"

run=1
while [ "${run}" -le "${RUNS}" ]; do
  echo "===== 第 ${run}/${RUNS} 次：进程族 RSS 采样（监控 ${MONITOR_SECONDS} s）====="
  T_STATS="${OUT}/host-side-run${run}-target.txt"
  "${JAVA_HOME_ARM}/bin/java" -Xmx128m -cp "${TARGET_CLASSES}" OnlineTarget "$((TARGET_SECONDS * 1000))" \
    >"${T_STATS}" 2>"${OUT}/host-side-run${run}-target-err.txt" &
  CURRENT_TPID=$!
  # 等到目标自报 pid 再 attach：轮询而不是固定 sleep，免得慢机器上没起来就被跳过。
  waited=0
  JVM_PID=""
  while [ "${waited}" -lt 20 ]; do
    JVM_PID="$(awk '/^SELF pid=/ { split($2, kv, "="); print kv[2]; exit }' "${T_STATS}" 2>/dev/null)"
    [ -n "${JVM_PID}" ] && break
    sleep 0.5; waited=$((waited + 1))
  done
  [ -n "${JVM_PID}" ] || { echo "FAIL：第 ${run} 次没拿到目标 pid"; rc=1; run=$((run + 1)); continue; }

  "${SMOKE_BIN}" --java-home "${JAVA_HOME_ARM}" --classes "${CLASSES}" --pid "${JVM_PID}" \
    --defaults --pause-ms 1000 --rounds "${MONITOR_SECONDS}" \
    --json "${OUT}/host-side-run${run}-monitor.json" >"${OUT}/host-side-run${run}-monitor.txt" 2>&1 &
  CURRENT_MPID=$!

  elapsed=0
  while [ "${elapsed}" -lt "$((MONITOR_SECONDS * 1000))" ]; do
    kill -0 "${CURRENT_MPID}" 2>/dev/null || break
    TOTAL="$(family_rss)"
    MEMBERS="$(family_members)"
    TRUST="$(pgrep -x live_smoke 2>/dev/null | head -1 | xargs -I{} ps -o rss= -p {} 2>/dev/null | tr -d ' ')"
    BRIDGE="$(pgrep -f 'com\.jpa\.bridge\.JmxBridge' 2>/dev/null | head -1 | xargs -I{} ps -o rss= -p {} 2>/dev/null | tr -d ' ')"
    TGT="$(ps -o rss= -p "${JVM_PID}" 2>/dev/null | tr -d ' ')"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "${run}" "${elapsed}" "${TOTAL}" "${MEMBERS}" \
      "${TRUST:-0}" "${BRIDGE:-0}" "${TGT:-0}" >>"${TSV}"
    sleep "$(awk -v ms="${SAMPLE_MS}" 'BEGIN { printf "%.3f", ms / 1000 }')"
    elapsed=$((elapsed + SAMPLE_MS))
  done

  wait "${CURRENT_MPID}"; M_STATUS=$?
  CURRENT_MPID=""
  wait "${CURRENT_TPID}" 2>/dev/null
  CURRENT_TPID=""
  LEFT="$(pgrep -f 'com\.jpa\.bridge\.JmxBridge' 2>/dev/null | wc -l | tr -d ' ')"
  echo "第 ${run} 次结束：监视器 rc=${M_STATUS}，桥残留=${LEFT}"
  [ "${M_STATUS}" = "0" ] || { tail -12 "${OUT}/host-side-run${run}-monitor.txt"; rc=1; }
  [ "${LEFT}" = "0" ] || rc=1
  run=$((run + 1))
done

# ───────────────────────── 汇总 ─────────────────────────
{
  echo "POC-14 宿主侧进程族足迹（同一时刻 live_smoke + JmxBridge 的 RSS 合计，逐 ${SAMPLE_MS} ms 采样）"
  echo "宿主 JDK：$("${JAVA_HOME_ARM}/bin/java" -version 2>&1 | head -1)"
  echo "git：$(git -C "${ROOT}" rev-parse --short HEAD)+Stage4 工作区  重复：${RUNS} 次 × ${MONITOR_SECONDS} s"
  echo
  awk -F '\t' '
    NR == 1 { next }
    {
      run = $1 + 0; total = $3 + 0; members = $4 + 0; trust = $5 + 0; bridge = $6 + 0; tgt = $7 + 0;
      if (total <= 0) next;
      samples++;
      if (members > maxmembers) maxmembers = members;
      if (total > fmax) { fmax = total; fmaxrun = run }
      sum += total;
      if (trust > tmax) tmax = trust;
      if (bridge > bmax) bmax = bridge;
      if (tgt > gmax) gmax = tgt;
    }
    END {
      if (samples == 0) { print "  没有采到任何有效样本（进程族没起来？）"; exit }
      printf "  有效样本：%d 个（每次 %d ms）\n", samples, '"${SAMPLE_MS}"';
      printf "  进程族峰值 RSS 合计：%d KB（%.1f MB，出现在第 %d 次）\n", fmax, fmax / 1024.0, fmaxrun;
      printf "  进程族均值 RSS 合计：%.0f KB（%.1f MB）\n", sum / samples, sum / samples / 1024.0;
      printf "  同时在族的进程数峰值：%d\n", maxmembers;
      printf "  分项峰值：live_smoke %.1f MB / JmxBridge %.1f MB /（目标 JVM %.1f MB，另算）\n",
        tmax / 1024.0, bmax / 1024.0, gmax / 1024.0;
      printf "  ⇒ 桥 JVM 占进程族峰值的 %.1f %%（若该比例接近 1，说明 time -l 只量父进程会严重低报）\n",
        (fmax > 0 ? bmax * 100.0 / fmax : 0);
    }
  ' "${TSV}"
  echo
  echo "口径：ps 的 rss 是瞬时驻留量，不是峰值；因此「峰值合计」取的是同一时刻的和，"
  echo "      而不是两个峰值之和——后者会把不同时刻的高点叠出来，虚增开销。"
} >"${SUMMARY}"

cat "${SUMMARY}"
echo "===== 测量总结：rc=${rc}  原始逐样本见 ${TSV} ====="
exit "${rc}"
