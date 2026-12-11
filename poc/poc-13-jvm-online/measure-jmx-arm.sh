#!/usr/bin/env bash
# POC-13 的 JMX 臂 + POC-14 的 B 臂（低开销监控）对照测量。
#
# 依据（JPA-09-004）：
# - §17.2 七臂里的 A 臂「无监控基线」与 B 臂「默认监控频率」——本件只跑这两臂，
#   C~G 臂（§17.2 的 JFR / CPU Profiler / 动态方法追踪 / Thread Dump / Heap Dump）
#   随 Stage 6/7 的采集件补；脚本对未跑的臂一律标
#   pending 而不是留空，免得报告里出现「没写=通过」的读法。
# - §17.3 指标项：CPU Usage / CPU Time / Allocation Rate / Heap Usage / GC
#   Frequency / GC Pause / Throughput / JVM Process Memory / 诊断操作持续时间。
#   前七项全部从目标 JVM 自己的 STATS 自报行读（`java/OnlineTarget.java`），只有
#   「诊断操作持续时间」与监视器侧内存来自 `live_smoke --json` 与 `/usr/bin/time -l`。
# - §17.4 固定条件：同一份字节码、同一 `-Xmx`、同一 JVM 参数、先预热再计数、
#   重复 ARMS_RUNS 次、并把宿主环境与工具版本落进 POC-13-env.json。
#
# 为什么目标侧数据一定要「从目标自己嘴里读」：被监视的 CPU 时间与分配量若由监视器
# 去读 `java.lang:type=OperatingSystem`，就把采集器自己的失败混进了被测对象的表现——
# 桥读不到时数字会凭空变小，而那恰恰是本 Stage 已经修过的一类缺陷形状。
#
# 用法：
#   poc/poc-13-jvm-online/measure-jmx-arm.sh
#   ARMS_RUNS=3 ARMS_SECONDS=90 poc/poc-13-jvm-online/measure-jmx-arm.sh
#
# 可覆盖的环境变量：
#   POC14_JDK      目标与桥宿主 JDK（默认 temurin-21）
#   ARMS_SECONDS   每臂每次的监控秒数（默认 60；目标实际运行 = 该值 + 10）
#   ARMS_RUNS      重复次数（默认 2，§17.4「重复」）
#   ARMS_WARMUP    预热秒数，结果丢弃（默认 20）
#   ARMS_BUILD     0=跳过 cargo release 构建（已构建过时省时间）
#
# 纪律：
# - 本机没有 `timeout` 命令，运行时长由 OnlineTarget 的 `main(millis)` 自身控制，
#   监视侧由 `--rounds × --pause-ms` 控制；两臂的目标都跑同一个时长，且监视一定
#   比目标早退——监视器在目标退出后继续 poll 会撞上断线，那会被读成测量失败。
# - 两臂之间串行跑、不并发：并发会让两个 JVM 抢核，§17.3 的 CPU 项立刻不可比。
# - 每一臂的原始输出都落盘（STATS 全量 + time 报告 + 监视 JSON），汇总只是对
#   同一批文件的一次 awk 计算——数字对不上时能回到原始文件复核。
# - 目标 pid 一律取目标自报的 `SELF pid=` 行，不用 shell 的 `$!`：`$!` 在
#   `/usr/bin/time -l java …` 形状下是 time 包装进程的 pid，attach 它会失败。
set -uo pipefail
# bash 3.2 在 UTF-8 locale 下会把紧跟变量名的全角字符并进标识符，故固定 C locale；
# 变量引用一律写 ${VAR}。
export LC_ALL=C

HERE="$(cd "$(dirname "$0")" && pwd)"
POC="$(cd "${HERE}/.." && pwd)"
ROOT="$(cd "${POC}/.." && pwd)"
DATA="${ROOT}/poc/reports/data"
JAVA_HOME_ARM="${POC14_JDK:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
BRIDGE_SRC="${ROOT}/crates/collector-jmx/java"
TARGET_SRC="${HERE}/java/OnlineTarget.java"
OUT="${ROOT}/target/poc-13-jmx-arm"
MONITOR_SECONDS="${ARMS_SECONDS:-60}"
# 目标比监控多活 10 s：留出监控收尾与 JSON 落盘的时间，不让断线混进测量。
TARGET_SECONDS=$((MONITOR_SECONDS + 10))
RUNS="${ARMS_RUNS:-2}"
WARMUP="${ARMS_WARMUP:-20}"
BUILD="${ARMS_BUILD:-1}"
ONLY_SUMMARY="${ARMS_ONLY_SUMMARY:-0}"   # 1=不复测，只对已落盘的 runs.tsv 重算汇总
# 顺序要紧：`set -u` 下引用未定义变量直接致命，故只在 ONLY_SUMMARY 定义之后才判它。
[ "${ONLY_SUMMARY}" = "1" ] && RUNS=0
rc=0

mkdir -p "${DATA}" "${OUT}/classes" "${OUT}/target-classes"

die() {
  echo "FATAL：$*" >&2
  exit 1
}

[ -x "${JAVA_HOME_ARM}/bin/java" ] || die "${JAVA_HOME_ARM} 没有可执行的 java"
[ -x "${JAVA_HOME_ARM}/bin/javac" ] || die "${JAVA_HOME_ARM} 没有可执行的 javac（这是 JRE）"
command -v /usr/bin/time >/dev/null 2>&1 || die "缺 /usr/bin/time（macOS 资源计量入口）"

JAVA_VERSION="$("${JAVA_HOME_ARM}/bin/java" -version 2>&1 | head -1)"
echo "宿主 JDK：${JAVA_VERSION}"

# ───────────────────────── 编译：桥 + 目标（同一份字节码给两臂） ─────────────────────────
if [ "${ONLY_SUMMARY}" != "1" ]; then
CP=""
[ -f "${JAVA_HOME_ARM}/lib/tools.jar" ] && CP="-cp ${JAVA_HOME_ARM}/lib/tools.jar"
# shellcheck disable=SC2086
"${JAVA_HOME_ARM}/bin/javac" -Xlint:all -encoding UTF-8 ${CP} -d "${OUT}/classes" \
  "${BRIDGE_SRC}/com/jpa/bridge/Json.java" "${BRIDGE_SRC}/com/jpa/bridge/JmxBridge.java" \
  || die "桥编译失败"
"${JAVA_HOME_ARM}/bin/javac" -Xlint:all -encoding UTF-8 -d "${OUT}/target-classes" \
  "${TARGET_SRC}" || die "目标编译失败"

SMOKE_BIN="${ROOT}/target/release/examples/live_smoke"
if [ "${BUILD}" != "0" ]; then
  # 监视器自身的资源开销必须是 release 画像：debug 构建的 RSS/CPU 不代表交付版本，
  # 会把「监视器很贵」这个结论建立在错误的构建上。
  ( cd "${ROOT}" && cargo build --offline --release -p jpa-collector-jmx --example live_smoke ) \
    || die "live_smoke release 构建失败"
fi
[ -x "${SMOKE_BIN}" ] || die "找不到 ${SMOKE_BIN}（先不带 ARMS_BUILD=0 跑一次）"
fi

# ───────────────────────── 环境档（§17.4「记录环境与工具版本」） ─────────────────────────
if [ "${ONLY_SUMMARY}" != "1" ]; then
ENV_JSON="${DATA}/POC-13-env.json"
# JSON 字符串值必须转义：`java -version` 的首行本身就带双引号
# （`openjdk version "21.0.13.1" 2026-11-17 LTS`），不转义直接拼进去就是一段
# **非法 JSON**——而它看起来完全像个 JSON，只有解析方才会炸。本臂首跑落盘的
# 环境档正是这么坏的（⇒ 入口 D-165）。
jstr() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}
{
  echo "{"
  echo "  \"os_product_version\": \"$(jstr "$(sw_vers -productVersion 2>/dev/null)")\","
  echo "  \"arch\": \"$(jstr "$(uname -m)")\","
  echo "  \"cpu_brand\": \"$(jstr "$(sysctl -n machdep.cpu.brand_string 2>/dev/null)")\","
  echo "  \"cpu_logic_cores\": $(sysctl -n hw.logicalcpu 2>/dev/null),"
  echo "  \"java_version\": \"$(jstr "${JAVA_VERSION}")\","
  echo "  \"java_home\": \"$(jstr "${JAVA_HOME_ARM}")\","
  echo "  \"rustc_version\": \"$(jstr "$(rustc -V 2>/dev/null)")\","
  echo "  \"cargo_version\": \"$(jstr "$(cargo -V 2>/dev/null)")\","
  echo "  \"git_commit\": \"$(jstr "$(git -C "${ROOT}" rev-parse --short HEAD 2>/dev/null)")\","
  echo "  \"git_dirty_entries\": $(git -C "${ROOT}" status --porcelain | wc -l | tr -d ' '),"
  echo "  \"monitor_seconds\": ${MONITOR_SECONDS},"
  echo "  \"target_seconds\": ${TARGET_SECONDS},"
  echo "  \"runs\": ${RUNS},"
  echo "  \"warmup_seconds\": ${WARMUP},"
  echo "  \"jvm_args\": \"-Xmx128m\","
  echo "  \"arms_measured\": [\"A-no-monitor\", \"B-default-monitor\"],"
  echo "  \"arms_pending\": [\"C-jfr\", \"D-cpu-profiler\", \"E-dynamic-method-trace\", \"F-thread-dump\", \"G-heap-dump\"]"
  echo "}"
} >"${ENV_JSON}" || die "环境档落盘失败"
# 写完必须验一次能否解析：环境档的唯一消费者是汇总脚本与报告，坏在这里却
# 等到读的时候才发现，等于把一次可复现的测量变成一个不可复现的手工表。
python3 -c "import json,sys; json.load(open(sys.argv[1]))" "${ENV_JSON}" 2>/dev/null \
  || die "环境档不是合法 JSON：${ENV_JSON}（⇒ D-165）"
echo "环境档：${ENV_JSON}"
fi

# ───────────────────────── 计量helper ─────────────────────────
# run_target <STATS 落盘路径> <TIME 落盘路径> <秒数>
run_target() {
  local stats="$1" timer="$2" seconds="$3"
  /usr/bin/time -l "${JAVA_HOME_ARM}/bin/java" -Xmx128m \
    -cp "${OUT}/target-classes" OnlineTarget "$((seconds * 1000))" \
    >"${stats}" 2>"${timer}"
  return $?
}

# /usr/bin/time -l 的两种行形状都用「标签字段的前一个字段」取数：
#   `        0.33 real         0.12 user         0.01 sys`   → 三个 label 同行
#   `     54640640  maximum resident set size`               → 多词标签，首词足够唯一
time_field() {
  awk -v lab="$2" '{ for (i = 2; i <= NF; i++) if ($i == lab) { print $(i - 1); exit } }' "$1"
}

# 目标 STATS 的第一行与最后一行之间才是可比的窗口：JVM 启动到第一次自报之间没有
# 自报开销样本，把它算进「运行时长」会虚增吞吐分母。
# stats_delta <STATS 文件> → "dt_ms ops cpu_ms alloc_bytes gc_count gc_ms heap_max threads"
stats_delta() {
  awk '
    BEGIN { first = -1 }
    /^STATS / {
      t = -1; ops = -1; cpu = -1; alloc = -1; gc = -1; gcms = -1; hmax = -1; thr = -1;
      for (i = 2; i <= NF; i++) {
        eq = index($i, "=");
        k = substr($i, 1, eq - 1);
        v = substr($i, eq + 1) + 0;
        if (k == "t") t = v;
        else if (k == "ops") ops = v;
        else if (k == "cpu_ms") cpu = v;
        else if (k == "alloc_bytes") alloc = v;
        else if (k == "gc_count") gc = v;
        else if (k == "gc_ms") gcms = v;
        else if (k == "heap_max") hmax = v;
        else if (k == "threads") thr = v;
      }
      if (first < 0) { t0 = t; o0 = ops; c0 = cpu; a0 = alloc; g0 = gc; m0 = gcms; first = 1; }
      t1 = t; o1 = ops; c1 = cpu; a1 = alloc; g1 = gc; m1 = gcms; h1 = hmax; th1 = thr; n++;
    }
    END {
      if (n < 2) { print "ERR 0 0 0 0 0 0 0 0"; exit }
      printf "%d %d %d %d %d %d %d %d\n", t1 - t0, o1 - o0, c1 - c0, a1 - a0, g1 - g0, m1 - m0, h1, th1;
    }
  ' "$1"
}

# 收尸兜底：中途失败也不给机器留下目标 JVM 与桥进程（计划风险表「Bridge 子进程
# 泄漏 / 僵尸」的实测面）。
CURRENT_TPID=""
cleanup() {
  [ -n "${CURRENT_TPID}" ] && kill "${CURRENT_TPID}" 2>/dev/null
  pgrep -f "com.jpa.bridge.JmxBridge" 2>/dev/null | while read -r pid; do
    kill "${pid}" 2>/dev/null
  done
}
trap cleanup EXIT INT TERM

TSV="${OUT}/runs.tsv"
if [ "${ONLY_SUMMARY}" = "1" ]; then
  # 汇总只是对同一批原始文件的一次 awk 计算 ⇒ 改文案/改算法后可原样重算，不必重跑测量
  [ -f "${DATA}/POC-14-B-arm-runs.tsv" ] || die "ARMS_ONLY_SUMMARY=1 但没有 ${DATA}/POC-14-B-arm-runs.tsv"
  cp "${DATA}/POC-14-B-arm-runs.tsv" "${TSV}"
else
  : >"${TSV}"
fi

if [ "${ONLY_SUMMARY}" != "1" ]; then
echo "===== 预热 ${WARMUP} s（结果丢弃，§17.4「预热」）====="
run_target "${OUT}/warmup-stats.txt" "${OUT}/warmup-time.txt" "${WARMUP}" || die "预热运行失败"
echo "预热 STATS 行数：$(grep -c '^STATS ' "${OUT}/warmup-stats.txt")"
fi

run=1
while [ "${run}" -le "${RUNS}" ]; do
  echo "===== 第 ${run}/${RUNS} 次：A 臂（无监控基线）====="
  A_STATS="${DATA}/POC-14-A-arm-run${run}.txt"
  A_TIME="${OUT}/A-arm-run${run}-time.txt"
  run_target "${A_STATS}" "${A_TIME}" "${TARGET_SECONDS}" || {
    echo "FAIL：A 臂运行失败"
    rc=1
  }
  read -r A_DT A_OPS A_CPU A_ALLOC A_GC A_GCMS A_HMAX A_THR <<<"$(stats_delta "${A_STATS}")"
  [ "${A_DT}" != "ERR" ] || die "A 臂 STATS 不足两行，无法算增量"
  A_WALL="$(time_field "${A_TIME}" real)"
  A_RSS="$(time_field "${A_TIME}" maximum)"

  echo "===== 第 ${run}/${RUNS} 次：B 臂（默认监控频率 ${MONITOR_SECONDS} s）====="
  B_STATS="${DATA}/POC-14-B-arm-run${run}.txt"
  B_TIME="${OUT}/B-arm-run${run}-target-time.txt"
  M_TIME="${DATA}/POC-14-B-arm-run${run}-monitor-time.txt"
  M_JSON="${DATA}/POC-14-B-arm-run${run}-monitor.json"
  M_LOG="${OUT}/B-arm-run${run}-monitor.txt"
  run_target "${B_STATS}" "${B_TIME}" "${TARGET_SECONDS}" &
  CURRENT_TPID=$!
  sleep 3
  JVM_PID="$(awk '/^SELF pid=/ { split($2, kv, "="); print kv[2]; exit }' "${B_STATS}")"
  if [ -z "${JVM_PID}" ] || [ "${JVM_PID}" = "-1" ]; then
    die "没从 ${B_STATS} 读到 SELF pid 行（目标没起来或自报被截断）"
  fi
  echo "目标 JVM pid=${JVM_PID}"
  # `--defaults`：不压间隔、不关抖动——B 臂的口径就是 §8.1 的默认建议频率。
  # rounds×1 s 比目标少 15 s，保证监视器先退（见文件头「纪律」第 2 条）。
  /usr/bin/time -l "${SMOKE_BIN}" \
    --java-home "${JAVA_HOME_ARM}" --classes "${OUT}/classes" --pid "${JVM_PID}" \
    --defaults --pause-ms 1000 --rounds "$((MONITOR_SECONDS - 15))" \
    --json "${M_JSON}" >"${M_LOG}" 2>"${M_TIME}"
  M_STATUS=$?
  wait "${CURRENT_TPID}"
  CURRENT_TPID=""
  if [ "${M_STATUS}" != "0" ]; then
    echo "FAIL：监视器退出码 ${M_STATUS}（详见 ${M_LOG}）"
    tail -20 "${M_LOG}"
    rc=1
  fi
  read -r B_DT B_OPS B_CPU B_ALLOC B_GC B_GCMS B_HMAX B_THR <<<"$(stats_delta "${B_STATS}")"
  [ "${B_DT}" != "ERR" ] || die "B 臂 STATS 不足两行，无法算增量"
  B_WALL="$(time_field "${B_TIME}" real)"
  B_RSS="$(time_field "${B_TIME}" maximum)"
  M_REAL="$(time_field "${M_TIME}" real)"
  M_USER="$(time_field "${M_TIME}" user)"
  M_SYS="$(time_field "${M_TIME}" sys)"
  M_RSS="$(time_field "${M_TIME}" maximum)"
  LEFT="$(pgrep -f "com.jpa.bridge.JmxBridge" | wc -l | tr -d ' ')"
  [ "${LEFT}" = "0" ] || {
    echo "FAIL：本轮结束后残留 ${LEFT} 个桥进程"
    rc=1
  }

  # 每行一次运行的全部原始量；派生量（速率/开销）留给末尾统一 awk 计算，
  # 免得两处算法不一致。列序见文件尾的表头说明。
  printf 'A\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "${run}" "${A_DT}" "${A_OPS}" "${A_CPU}" "${A_ALLOC}" "${A_GC}" "${A_GCMS}" "${A_HMAX}" \
    "${A_THR}" "${A_WALL}" "${A_RSS}" >>"${TSV}"
  printf 'B\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "${run}" "${B_DT}" "${B_OPS}" "${B_CPU}" "${B_ALLOC}" "${B_GC}" "${B_GCMS}" "${B_HMAX}" \
    "${B_THR}" "${B_WALL}" "${B_RSS}" "${M_REAL}" "${M_USER}" "${M_SYS}" "${M_RSS}" \
    "${M_STATUS}" >>"${TSV}"
  echo "第 ${run} 次完成：A ops=${A_OPS} cpu=${A_CPU}ms alloc=${A_ALLOC}B /${A_DT}ms"
  echo "                B ops=${B_OPS} cpu=${B_CPU}ms alloc=${B_ALLOC}B /${B_DT}ms  监视 rc=${M_STATUS} 桥残留=${LEFT}"
  run=$((run + 1))
done

# ───────────────────────── 汇总 ─────────────────────────
SUMMARY="${DATA}/POC-14-B-arm.txt"
cp "${TSV}" "${DATA}/POC-14-B-arm-runs.tsv"
awk -F '\t' -v mon="${MONITOR_SECONDS}" -v tgt="${TARGET_SECONDS}" '
  {
    arm = $1; dt = $3 + 0;
    rate = (dt > 0 ? dt / 1000.0 : 0);
    n[arm]++;
    win[arm] += dt;
    tput[arm] += (rate > 0 ? $4 / rate : 0);
    cpuus[arm] += (rate > 0 ? $5 / rate : 0);
    alloc[arm] += (rate > 0 ? $6 / rate : 0);
    gcfreq[arm] += (rate > 0 ? $7 / rate : 0);
    gcpause[arm] += (rate > 0 ? $8 / rate : 0);
    heap[arm] = $9 + 0;
    thr[arm] = $10 + 0;
    trss[arm] += $12 + 0;
  }
  END {
    printf "POC-14 B 臂（低开销监控）对照汇总\n";
    printf "A=无监控基线，B=live_smoke --defaults（§8.1 默认建议频率）\n";
    # 重复次数取已落盘行数而不是 ${RUNS}：汇总必须只由原始数据决定，
    # 否则 ARMS_ONLY_SUMMARY=1（RUNS=0）重算时会写出「重复 0 次」这种自相矛盾的存档。
    printf "每臂重复 %d 次（取自已落盘记录行数）；目标每次运行 %d s，监控覆盖其中约 %d s；预热结果已丢弃\n", n["A"], tgt, mon - 12;
    printf "派生量一律取 STATS 首末行之差再按窗口归一（§17.4 固定条件）\n\n";
    printf "%-28s %14s %14s %12s %9s\n", "指标", "A 臂", "B 臂", "差值", "差值 %";
    na = (n["A"] > 0 ? n["A"] : 1);
    nb = (n["B"] > 0 ? n["B"] : 1);
    ta = tput["A"] / na; tb = tput["B"] / nb;
    printf "%-28s %14.1f %14.1f %12.1f %8.2f%%\n", "Throughput (ops/s)", ta, tb, tb - ta, (ta > 0 ? (tb - ta) * 100.0 / ta : 0);
    ca = cpuus["A"] / na; cb = cpuus["B"] / nb;
    printf "%-28s %14.1f %14.1f %12.1f %8.2f%%\n", "CPU Time (ms/s)", ca, cb, cb - ca, (ca > 0 ? (cb - ca) * 100.0 / ca : 0);
    aa = alloc["A"] / na; ab = alloc["B"] / nb;
    printf "%-28s %14.1f %14.1f %12.1f %8.2f%%\n", "Allocation Rate (MB/s)", aa / 1048576.0, ab / 1048576.0, (ab - aa) / 1048576.0, (aa > 0 ? (ab - aa) * 100.0 / aa : 0);
    fa = gcfreq["A"] / na; fb = gcfreq["B"] / nb;
    printf "%-28s %14.4f %14.4f %12.4f %8.2f%%\n", "GC Frequency (次/s)", fa, fb, fb - fa, (fa > 0 ? (fb - fa) * 100.0 / fa : 0);
    pa = gcpause["A"] / na; pb = gcpause["B"] / nb;
    printf "%-28s %14.2f %14.2f %12.2f %8.2f%%\n", "GC Pause (ms/s)", pa, pb, pb - pa, (pa > 0 ? (pb - pa) * 100.0 / pa : 0);
    printf "%-28s %14.0f %14.0f\n", "Heap max (bytes)", heap["A"], heap["B"];
    printf "%-28s %14.0f %14.0f\n", "Thread count (末行)", thr["A"], thr["B"];
    printf "%-28s %14.0f %14.0f\n", "目标峰值 RSS (bytes)", trss["A"] / na, trss["B"] / nb;
  }
' "${TSV}" >"${SUMMARY}"

# ───────────── §17.3 的仪表量（CPU Usage / Heap Usage）─────────────
# 这两项是 gauge 不是 counter，不能取首末差。更关键的陷阱：监控只覆盖目标寿命
# 的一段（本脚本里 ≈ 46 s），若整窗求均值就把 B 臂未被监控的那 ≈ 16 s 也算了进去，
# 开销会被系统性稀释。因此同时给「整窗」与「同窗可比」两档，后者把两臂都裁到
# 监控实际覆盖的 t 区间 —— 只有同窗数字能用来回答「开销画像」（§17.6）。
MON_REAL_FIRST="$(awk -F '\t' '$1 == "B" && $13 != "" { print $13; exit }' "${TSV}")"
WIN_HI_MS="$(awk -v r="${MON_REAL_FIRST:-0}" 'BEGIN { printf "%d", 3000 + (r > 0 ? r * 1000 : 45000) }')"
WIN_HI_S="$(awk -v w="${WIN_HI_MS}" 'BEGIN { printf "%.1f", w / 1000 }')"

# window_stats <STATS 文件...> → 同窗可比区间的派生量
# 逐文件分段：多个 run 文件的 t 都从 0 起算，直接把全部行连读会把上一段的末行
# 当成下一段的首行（于是增量算成一个巨大的负数）。
# 输出字段：ops/s  cpu_ms/s  核数  cpu_usage%(按逻辑核归一)  cpu_pct均值
#          cpu_pct越界样本数  heap均值MB  heap峰值MB  gc次/s  gc_ms/s  参与段数  行数
NCPU="$(sysctl -n hw.logicalcpu 2>/dev/null || echo 1)"
window_stats() {
  awk -v whi="${WIN_HI_MS}" -v ncpu="${NCPU}" '
    function flush() {
      if (nr >= 2) {
        sum_dt += t1 - t0
        sum_ops += ops1 - ops0
        sum_cpu += cpu1 - cpu0
        sum_gc += gc1 - gc0
        sum_gcms += gcms1 - gcms0
        segs++
      }
      nr = 0
    }
    FNR == 1 { flush() }
    /^STATS / {
      t = -1; ops = -1; cpums = -1; cpupct = -1; hu = -1; gc = -1; gcms = -1
      for (i = 2; i <= NF; i++) {
        eq = index($i, "=")
        if (eq < 2) continue
        k = substr($i, 1, eq - 1)
        v = substr($i, eq + 1) + 0
        if (k == "t") t = v
        else if (k == "ops") ops = v
        else if (k == "cpu_ms") cpums = v
        else if (k == "cpu_pct") cpupct = v
        else if (k == "heap_used") hu = v
        else if (k == "gc_count") gc = v
        else if (k == "gc_ms") gcms = v
      }
      if (t < 5000 || t > whi) next
      if (nr == 0) { t0 = t; ops0 = ops; cpu0 = cpums; gc0 = gc; gcms0 = gcms }
      t1 = t; ops1 = ops; cpu1 = cpums; gc1 = gc; gcms1 = gcms; nr++
      if (cpupct >= 0) { psum += cpupct; pn++; if (cpupct > 100) pout++ }
      if (hu >= 0) { hsum += hu; hn++; if (hu > hmax) hmax = hu }
    }
    END {
      flush()
      rs = (sum_dt > 0 ? sum_dt / 1000.0 : 0)
      cores = (rs > 0 ? sum_cpu / rs / 1000.0 : 0)
      printf "%.2f %.2f %.4f %.2f %.2f %d %.1f %.1f %.4f %.2f %d %d\n",
        (rs > 0 ? sum_ops / rs : 0), (rs > 0 ? sum_cpu / rs : 0), cores,
        (ncpu > 0 ? cores * 100.0 / ncpu : 0),
        (pn ? psum / pn : -1), pout,
        (hn ? hsum / hn / 1048576 : -1), (hn ? hmax / 1048576 : -1),
        (rs > 0 ? sum_gc / rs : 0), (rs > 0 ? sum_gcms / rs : 0), segs, hn
    }
  ' "$@"
}

{
  echo
  echo "§17.3 同窗可比（两臂都裁到目标 t ∈ [5 s, ${WIN_HI_S} s]，即 B 臂监控实际覆盖段）："
  printf "  %-3s %9s %10s %8s %12s %12s %10s %17s %8s %9s\n" "臂" "ops/s" "CPU ms/s" "核数" "CPU Usage%" "cpu_pct均值" "cpu_pct越界" "Heap均值/峰值MB" "GC次/s" "GC ms/s"
  for arm in A B; do
    read -r W_OPS W_CPUMS W_CORES W_USAGE W_PCTMEAN W_POUT W_HEAPMEAN W_HEAPMAX W_GCFREQ W_GCPAUSE W_SEGS W_ROWS <<<"$(window_stats "${DATA}"/POC-14-"${arm}"-arm-run*.txt)"
    printf "  %-3s %9s %10s %8s %12s %12s %10s %7s / %-7s %8s %9s  [%s 段 / %s 行]\n" "${arm}" "${W_OPS}" "${W_CPUMS}" "${W_CORES}" "${W_USAGE}" "${W_PCTMEAN}" "${W_POUT}" "${W_HEAPMEAN}" "${W_HEAPMAX}" "${W_GCFREQ}" "${W_GCPAUSE}" "${W_SEGS}" "${W_ROWS}"
  done
  echo "  口径说明："
  echo "    CPU Usage% 是权威口径 —— 由单调计数器 getProcessCpuTime 的窗内增量除以墙钟，"
  echo "      再按 ${NCPU} 逻辑核归一（核数列是未归一的绝对核数）。"
  echo "    cpu_pct均值 是直读 com.sun.management.OperatingSystemMXBean#getProcessCpuLoad 的逐行均值，"
  echo "      仅供对照：本机（macOS arm64 / JDK 21）实测出现过 >100 的越界样本（见越界列），"
  echo "      所以该 gauge 不能当权威：目标侧把比例乘了 100 才会出现 147；采集侧读的是"
  echo "      原始 0.0~1.0，超出上限由 normalizer::bounded_ratio 判 INVALID_VALUE 并披露，"
  echo "      不会静默入台账。"
  echo "    均值/峰值都是 gauge，取窗内逐行统计而不是首末差。"
} >>"${SUMMARY}"

{
  echo
  echo "监视器自身开销（/usr/bin/time -l，release 构建）："
  awk -F '\t' '$1 == "B" {
    printf "  run %s：real=%s s user=%s s sys=%s s 峰值 RSS=%s bytes 监视 rc=%s\n", $2, $13, $14, $15, $16, $17;
  }' "${TSV}"
  echo
  echo "采集侧事实（live_smoke --json 出口）："
  awk -F '\t' '$1 == "B" { printf "  run %s → POC-14-B-arm-run%s-monitor.json\n", $2, $2 }' "${TSV}"
  echo
  echo "本次未测的 §17.3 项与原因："
  echo "  Request Latency / P50-P95-P99：OnlineTarget 不是请求型负载，没有端到端"
  echo "  请求可测；该项随 Stage 7 的诊断任务编排（有明确起止的操作）一并补。"
  echo
  echo "未跑臂（§17.2 原文口径）：C 启用 JFR / D 启用 CPU Profiler / E 动态方法追踪 / F Thread Dump / G Heap Dump"
  echo "—— 随 Stage 6/7 的 JFR、Heap Dump 与诊断件补验，不得按「未列出」读成已验证。"
} >>"${SUMMARY}"

cat "${SUMMARY}"
echo "===== 测量总结：rc=${rc} ====="
exit "${rc}"
