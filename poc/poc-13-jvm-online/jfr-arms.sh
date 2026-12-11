#!/usr/bin/env bash
# POC-14 的 C 臂（启用 JFR）与 G 臂（Heap Dump）真机驱动（JPA-09-004 §17.2 七臂的后两项；
# 计划 §Stage 6「POC-14 C/G 臂」）。
#
# 与 `measure-jmx-arm.sh`（A/B 臂）和 `run-arms.sh`（POC-13 四臂）的分工：本件**不起自研桥**，
# 被测通道就是 JDK 自带的 `jcmd`。理由有两条，都必须写在档上：
# 1. C/G 臂要回答的是「JFR 与 Heap Dump 这类诊断操作对目标的开销」，操作发起方是谁不影响
#    目标侧的开销画像，而用 jcmd 可以让证据独立于本项目的胶水层（§17.6「独立证人」）；
# 2. 本 Stage 的采集件（`crates/collector-jfr`）走的正是 jcmd 通道，因此 jcmd 的**文本形状**
#    就是解析器的用例来源——脚本落盘的原始输出与 crate 的断言字面量同源，避免「凭直觉写期望」。
#
# 用法：
#   poc/poc-13-jvm-online/jfr-arms.sh                        # 只跑 JDK 21
#   POC13_JDK8=/…/jdk1.8.0_202…/Contents/Home poc/poc-13-jvm-online/jfr-arms.sh   # 再加 JDK 8
#
# 可覆盖：
#   C_ARM_SECONDS  C 臂开销窗口秒数（默认 60，与 A/B 臂同口径才可比）
#   C_ARM_WARMUP   C 臂预热秒数（默认 20，结果丢弃）
#   ARMS_BUILD=0   跳过 javac（已编过时）
#
# 退出码（JPA-07-009 §5.5）：0 全通过；1 有 FAIL；2 有 SKIPPED 且无 FAIL。
#
# 纪律：
# - 本机没有 `timeout(1)`（计划 §Assumptions 最后一条）⇒ 每条 jcmd 用 `time` 前缀取墙钟，
#   不用 timeout 包；真需要超时的是 Rust 侧 `command.rs`，那里自己做。
# 产物一律落在 `${ROOT}/target/`（gitignored），**HPROF/JFR 不进 git**，只登记 sha256+大小
# （入口文档 §7 的存档口径）。
# - 每一份落盘件（txt **与** tsv）都过 `redact_files`（PD-48）：路径含用户名。首版只在
#   run_arm **末尾**脱敏，而收尸失败会先 `return 1` ⇒ 五份带 `/Users/…` 的原件差点进了
#   git（`-calls.tsv` 里记的是完整语句，必然含绝对路径）。故脱敏必须在任何 return 之前。
set -uo pipefail
export LC_ALL=C

HERE="$(cd "$(dirname "$0")" && pwd)"
POC="$(cd "${HERE}/.." && pwd)"
ROOT="$(cd "${POC}/.." && pwd)"
DATA="${ROOT}/poc/reports/data"
OUT="${ROOT}/target/poc-13-jfr-arm"
JDK21="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
TARGET_SRC="${HERE}/java/OnlineTarget.java"
C_SECONDS="${C_ARM_SECONDS:-60}"
C_WARMUP="${C_ARM_WARMUP:-20}"
BUILD="${ARMS_BUILD:-1}"
STATE="${ROOT}/.scratch/probe/poc14-cg-status.txt"
rc=0
skipped=0

mkdir -p "${DATA}" "${OUT}" "$(dirname "${STATE}")"
: >"${STATE}"
note() { echo "$1" | tee -a "${STATE}"; }

redact() {
  sed -e "s|$HOME|\$HOME|g" -e 's|/Users/[^/[:space:]":,;)]*|$HOME|g' "$1" > "$1.redacted" \
    && mv "${1}.redacted" "$1"
}

# 一个臂的全部落盘件：正文、调用台账、产物台账、STATS。**逐件脱敏**，漏一件就是
# redact-scan 的 FAIL（首版漏了 tsv）。
redact_files() {
  local base="$1"
  for file in "${base}.txt" "${base}-calls.tsv" "${base}-artifacts.tsv" "${base}-stats.txt"; do
    [ -f "${file}" ] && redact "${file}"
  done
  return 0
}

# chunk 表（recording.rs 的头号铁律取证）：**只按 chunkSize 前进**，绝不用魔数重同步。
# JDK 8u202 的 `JFR.dump` 产物实测是「首块 header 声明 171 866 字节、文件 395 864 字节」
# （run3 的数，每台目标会变）——即 dump 是拼接文件，按文件大小读会把第二块当成第一块的尾巴。本探针把链上每一块
# 的 (offset, magic, major, minor, chunkSize) 打进证据，并统计文件内 `FLR\0` 出现次数
# 与真实块数的差（魔数在块内也会出现在字节序列里 ⇒ 扫魔数只能作诊断）。
chunk_table() {
  local path="$1" label="$2"
  python3 - "$path" "$label" <<'PY' >>"${EVIDENCE}" 2>&1
import struct, sys
path, label = sys.argv[1], sys.argv[2]
data = open(path, 'rb').read()
MAGIC = b'FLR\x00'
print(f'--- chunk 表 {label}：file_size={len(data)} ---')
chain, offset, guard = [], 0, 0
while offset + 16 <= len(data) and guard < 64:
    guard += 1
    if data[offset:offset + 4] != MAGIC:
        print(f'  offset={offset} magic=ABSENT（链在此断开：不得跳到下一个魔数）')
        break
    major, minor = struct.unpack_from('>HH', data, offset + 4)
    (chunk_size,) = struct.unpack_from('>Q', data, offset + 8)
    end = offset + chunk_size
    print(f'  offset={offset} magic=FLR0 major={major} minor={minor} '
          f'chunkSize={chunk_size} absoluteChunkEnd={end} '
          f'{"越界" if end > len(data) else ""}{"零/负长度" if chunk_size <= 0 else ""}')
    chain.append((offset, chunk_size))
    if end <= offset:
        break
    offset = end
magic_hits = -1
probe = 0
while True:
    at = data.find(MAGIC, probe)
    if at < 0:
        break
    magic_hits += 1
    probe = at + 1
print(f'  块数（按 chunkSize 前进得到）={len(chain)}；文件内 FLR0 出现次数={magic_hits}')
# 注释必须分叉：只有「魔数比链多」才证「扫魔数会多算」；差值为 0 时这条不成立，
# 此时真正证「不得按魔数前进」的是上面的 `magic=ABSENT（链在此断开）` 与
# 「链末端 absoluteChunkEnd < file_size」的差额（首版无条件写死同一句括号 ⇒ D-187）。
if magic_hits != len(chain):
    print(f'  差值 {magic_hits - len(chain)}：魔数计数与链上块数不等 ⇒ 「扫魔数只能诊断、不能用来前进」的实证')
else:
    print(f'  差值 0：本件魔数次数与链长一致，故前进证据在链侧：'
          f'末端 absoluteChunkEnd={chain[-1][0] + chain[-1][1] if chain else 0} vs file_size={len(data)}'
          + ('（链未覆盖全部文件字节）' if chain and chain[-1][0] + chain[-1][1] < len(data) else ''))
PY
}

now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }

# 一次 jcmd 调用：把语句、墙钟、退出码、原始 stdout/stderr 全量落进当前证据文件。
# 关键点是 **rc 与正文一起记**：本臂的头号发现就是「rc=0 但操作失败」，只记 rc 或只记
# 正文都证不了这件事（计划 Test Plan 的「JDK 8 臂出 UNSUPPORTED」也靠这个形状判读）。
JCMD=""
EVIDENCE=""
run_jcmd() {
  local pid="$1" statement="$2"
  local t0 t1 dt code
  t0="$(now_ms)"
  # 不开全局 `set -e`：本脚本的负面用例（不存在的录制、缺 filename、非法 duration）
  # 就是要让 jcmd 失败并把 rc 记下来；一旦开了 -e，第一条失败语句就会把整臂带走。
  "${JCMD}" "${pid}" "${statement}" >>"${EVIDENCE}" 2>&1
  code=$?
  t1="$(now_ms)"
  dt=$((t1 - t0))
  echo "[rc=${code} wall_ms=${dt}] jcmd ${pid} ${statement}" >>"${EVIDENCE}"
  echo "----" >>"${EVIDENCE}"
  printf '  %-46s rc=%-3s wall=%sms\n' "${statement}" "${code}" "${dt}"
  # 只回显到证据文件，不回显正文：正文里可能带目标工作目录的绝对路径。
  # 制表符必须写在**格式串**里：`printf '%s\n' "a\tb"` 不展开参数内的转义（D-180），
  # 首版就是这么写的，于是 -calls.tsv 落盘的是字面 `\t` 而不是分隔符——名为 TSV 实则单列。
  printf '%s\t%s\t%s\n' "${statement}" "${code}" "${dt}" >>"${EVIDENCE%.txt}-calls.tsv"
}

# stats_delta <STATS 文件> → "dt_ms ops cpu_ms alloc_bytes gc_count gc_ms heap_max threads"
# 与 measure-jmx-arm.sh:157 同一算法（首末两行 STATS 之差），改动必须两处同步，否则
# A/B 与 C/G 的开销对照就不是同口径（§17.4「固定条件」）。
stats_delta() {
  awk '
    /^STATS / {
      t = -1; ops = -1; cpu = -1; alloc = -1; gc = -1; gcms = -1; hmax = -1; thr = -1;
      for (i = 2; i <= NF; i++) {
        eq = index($i, "="); if (eq < 2) continue
        k = substr($i, 1, eq - 1); v = substr($i, eq + 1) + 0;
        if (k == "t") t = v; else if (k == "ops") ops = v; else if (k == "cpu_ms") cpu = v;
        else if (k == "alloc_bytes") alloc = v; else if (k == "gc_count") gc = v;
        else if (k == "gc_ms") gcms = v; else if (k == "heap_max") hmax = v;
        else if (k == "threads") thr = v;
      }
      if (first != 1) { t0 = t; o0 = ops; c0 = cpu; a0 = alloc; g0 = gc; m0 = gcms; first = 1 }
      t1 = t; o1 = ops; c1 = cpu; a1 = alloc; g1 = gc; m1 = gcms; h1 = hmax; th1 = thr; n++;
    }
    END {
      if (n < 2) { print "ERR 0 0 0 0 0 0 0 0"; exit }
      printf "%d %d %d %d %d %d %d %d\n", t1 - t0, o1 - o0, c1 - c0, a1 - a0, g1 - g0, m1 - m0, h1, th1;
    }
  ' "$1"
}

# 产物登记：大小 + sha256 + 权限位 + JFR 头 16 字节 / HPROF 头。
# 这一段是 recording.rs 与 heap_dump.rs 的「登记段」实证面：JDK 8 的 heap dump 只回裸
# `Heap dump file created`（不带大小与耗时），故大小**必须**由我们自己 stat。
describe_artifact() {
  local path="$1" kind="$2"
  if [ ! -f "${path}" ]; then
    echo "artifact ${kind} ABSENT path=$(redact_path "${path}")" >>"${EVIDENCE}"
    return 1
  fi
  local size mode sha head
  size="$(wc -c <"${path}" | tr -d ' ')"
  mode="$(stat -f '%Sp' "${path}" 2>/dev/null || stat -c '%A' "${path}")"
  sha="$(shasum -a 256 "${path}" | cut -d' ' -f1)"
  head="$(xxd -p -l 16 "${path}" | tr -d '\n')"
  {
    echo "artifact ${kind} size=${size} mode=${mode} sha256=${sha} head16=${head}"
    echo "  path_tail=$(basename "${path}")"
  } >>"${EVIDENCE}"
  printf '%s\t%s\t%s\t%s\t%s\n' "${kind}" "${size}" "${mode}" "${sha}" "${head}" \
    >>"${EVIDENCE%.txt}-artifacts.tsv"
  echo "  artifact ${kind}: size=${size} mode=${mode} sha256=${sha:0:12}… head=${head}"
  return 0
}

redact_path() { sed -e "s|$HOME|\$HOME|g" <<<"$1"; }

run_arm() {
  local label="$1" jdk="$2"
  shift 2
  local classes="${OUT}/${label}/target-classes"
  local work="${OUT}/${label}/run"
  local javac="${jdk}/bin/javac"
  JCMD="${jdk}/bin/jcmd"
  local cfile="${DATA}/POC-14-C-arm-${label}.txt"
  local gfile="${DATA}/POC-14-G-arm-${label}.txt"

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
  if [ ! -x "${JCMD}" ]; then
    note "${label}: SKIPPED —— ${JCMD} 不存在（JRE 不含 jcmd）"
    skipped=1
    return 0
  fi

  if [ "${BUILD}" != "0" ]; then
    # mkdir 不可省：JDK 8 的 javac 对 -d 指向不存在的目录直接退出（run-arms.sh:76 同记）。
    mkdir -p "${classes}"
    "${javac}" -Xlint:all -encoding UTF-8 "$@" -d "${classes}" "${TARGET_SRC}" \
      || { note "${label}: FAIL —— OnlineTarget 编译失败"; return 1; }
  fi
  [ -f "${classes}/OnlineTarget.class" ] \
    || { note "${label}: FAIL —— 缺 ${classes}/OnlineTarget.class（先不带 ARMS_BUILD=0）"; return 1; }

  # 目标的 CWD 固定到 scratch：实测 JDK 21 的 `JFR.start` 不给 filename 会往**目标 CWD**
  # 写 hotspot-pid-<pid>-id-<n>-<ts>.jfr（含 PID，属脱敏面）。把它钉在一个可删目录里，
  # 既拿到「默认落点」的证据，又不污染仓库（本轮曾在仓库根生成过 680128 字节真档）。
  rm -rf "${work}"; mkdir -p "${work}"
  note "${label}: JDK=$("${jdk}/bin/java" -version 2>&1 | head -1)"

  # ───────────────────────────── C 臂：JFR 生命周期 + 开销 ─────────────────────────────
  EVIDENCE="${cfile}"
  : >"${EVIDENCE}"
  : >"${EVIDENCE%.txt}-calls.tsv"
  : >"${EVIDENCE%.txt}-artifacts.tsv"
  {
    echo "POC-14 C 臂（启用 JFR）—— 臂 ${label}"
    echo "jdk: $("${jdk}/bin/java" -version 2>&1 | head -1)"
    echo "jcmd: ${JCMD}"
    echo "负载：OnlineTarget（与 A/B 臂同一份源，§17.4 固定条件）"
    echo
  } >>"${EVIDENCE}"

  echo "-- C 预热 ${C_WARMUP} s（丢弃）--"
  ( cd "${work}" && "${jdk}/bin/java" -Xmx128m -cp "${classes}" OnlineTarget \
      "$((C_WARMUP * 1000))" >"${work}/warmup-stats.txt" 2>&1 ) || {
    note "${label}: FAIL —— C 臂预热运行失败"; redact_files "${cfile%.txt}"; return 1; }
  rm -f "${work}"/hotspot-pid-*.jfr

  echo "-- C 正式窗口 ${C_SECONDS} s --"
  ( cd "${work}" && "${jdk}/bin/java" -Xmx128m -cp "${classes}" OnlineTarget \
      "$(((C_SECONDS + 10) * 1000))" >"${DATA}/POC-14-C-arm-${label}-stats.txt" 2>"${work}/c-target-err.txt" ) &
  local cpid_job
  cpid_job=$!
  sleep 3
  local tpid
  tpid="$(awk '/^SELF pid=/ { split($2, kv, "="); print kv[2]; exit }' \
    "${DATA}/POC-14-C-arm-${label}-stats.txt")"
  if [ -z "${tpid}" ] || [ "${tpid}" = "-1" ]; then
    note "${label}: FAIL —— 没读到 C 臂 SELF pid"
    kill "${cpid_job}" 2>/dev/null
    redact_files "${cfile%.txt}"
    return 1
  fi
  echo "目标 pid=${tpid}"
  echo "### 1. 生命周期（每条 jcmd 的原文 + rc + 墙钟）" >>"${EVIDENCE}"

  run_jcmd "${tpid}" "JFR.check"
  run_jcmd "${tpid}" "VM.unlock_commercial_features"
  run_jcmd "${tpid}" "JFR.configure filename=${work}/cfg-${label}.jfr"
  run_jcmd "${tpid}" "JFR.start name=jpa-c settings=default"
  run_jcmd "${tpid}" "JFR.check"
  run_jcmd "${tpid}" "JFR.dump name=jpa-c filename=${work}/dump-${label}.jfr"
  run_jcmd "${tpid}" "JFR.start name=jpa-c settings=default"
  run_jcmd "${tpid}" "JFR.stop name=jpa-c"
  run_jcmd "${tpid}" "JFR.stop name=jpa-c"
  run_jcmd "${tpid}" "JFR.check"
  run_jcmd "${tpid}" "JFR.start name=jpa-bad duration=notanumber"
  run_jcmd "${tpid}" "NoSuch.command"
  sleep "$((C_SECONDS - 15))"
  run_jcmd "${tpid}" "JFR.dump name=jpa-c filename=${work}/late-${label}.jfr"

  echo
  echo "### 2. 产物登记（大小 / 权限 / sha256 / 头 16 字节）" >>"${EVIDENCE}"
  echo "" >>"${EVIDENCE}"
  describe_artifact "${work}/dump-${label}.jfr" "jfr-dump" || rc=1
  describe_artifact "${work}/cfg-${label}.jfr" "jfr-configured"
  # chunk 链必须在**删产物之前**取（取证一次就够，但只能趁文件还在时）。
  [ -f "${work}/dump-${label}.jfr" ] && chunk_table "${work}/dump-${label}.jfr" "dump-${label}.jfr"
  echo "默认落点残留（JFR.start 无 filename 时目标 CWD 里的 hotspot-pid-*.jfr）：" >>"${EVIDENCE}"
  ls -l "${work}" 2>/dev/null | grep 'hotspot-pid' >>"${EVIDENCE}" \
    || echo "  无（本机该臂未产生默认落点文件）" >>"${EVIDENCE}"

  # 官方工具交叉验证：JDK 21 的 `jfr summary` 是独立证人；JDK 8 不带该工具，
  # 缺席本身就是「8 臂可录不可读」的证据（D-169），不得拿 21 的结果替代。
  echo "" >>"${EVIDENCE}"
  echo "### 3. 官方 jfr 工具交叉验证" >>"${EVIDENCE}"
  if [ -x "${jdk}/bin/jfr" ]; then
    echo "--- jfr summary dump-${label}.jfr（原文）---" >>"${EVIDENCE}"
    "${jdk}/bin/jfr" summary "${work}/dump-${label}.jfr" >>"${EVIDENCE}" 2>&1
  else
    echo "该 JDK 不带 jfr 工具（bin 目录：$(ls "${jdk}/bin/" | tr '\n' ' ')）" >>"${EVIDENCE}"
  fi

  wait "${cpid_job}"
  echo "" >>"${EVIDENCE}"
  echo "### 4. STATS 自报（与 A 臂同口径）" >>"${EVIDENCE}"
  grep -c '^STATS ' "${DATA}/POC-14-C-arm-${label}-stats.txt" >>"${EVIDENCE}" 2>&1
  local c_dt c_ops c_cpu c_alloc c_gc c_gcms c_hmax c_thr
  read -r c_dt c_ops c_cpu c_alloc c_gc c_gcms c_hmax c_thr \
    <<<"$(stats_delta "${DATA}/POC-14-C-arm-${label}-stats.txt")"
  echo "C-arm: ${label} dt_ms=${c_dt} ops=${c_ops} cpu_ms=${c_cpu} alloc_bytes=${c_alloc} gc_count=${c_gc} gc_ms=${c_gcms} heap_max=${c_hmax} threads=${c_thr}" \
    >>"${EVIDENCE}"
  echo "  C 臂窗口：dt=${c_dt}ms ops=${c_ops} cpu=${c_cpu}ms alloc=${c_alloc}B gc=${c_gc}/${c_gcms}ms"

  # ───────────────────────────── G 臂：Heap Dump ─────────────────────────────
  EVIDENCE="${gfile}"
  : >"${EVIDENCE}"
  : >"${EVIDENCE%.txt}-calls.tsv"
  : >"${EVIDENCE%.txt}-artifacts.tsv"
  {
    echo "POC-14 G 臂（Heap Dump）—— 臂 ${label}"
    echo "jdk: $("${jdk}/bin/java" -version 2>&1 | head -1)"
    echo "负载：OnlineTarget，-Xmx128m（堆上限固定才谈得上「大小预算」，JPA-03-007 §4.5）"
    echo
    echo "### 1. 命令文本与退出码（每条含 rc/wall）" >>"${EVIDENCE}"
  } >>"${EVIDENCE}"

  echo "-- G 臂：起目标 --"
  ( cd "${work}" && "${jdk}/bin/java" -Xmx128m -cp "${classes}" OnlineTarget 60000 \
      >"${work}/g-stats.txt" 2>&1 ) &
  local gpid_job
  gpid_job=$!
  sleep 3
  tpid="$(awk '/^SELF pid=/ { split($2, kv, "="); print kv[2]; exit }' "${work}/g-stats.txt")"
  if [ -z "${tpid}" ] || [ "${tpid}" = "-1" ]; then
    note "${label}: FAIL —— 没读到 G 臂 SELF pid"
    kill "${gpid_job}" 2>/dev/null
    redact_files "${gfile%.txt}"
    return 1
  fi
  run_jcmd "${tpid}" "GC.heap_dump ${work}/heap-${label}.hprof"
  run_jcmd "${tpid}" "GC.heap_dump ${work}/heap-${label}.hprof"
  run_jcmd "${tpid}" "GC.heap_dump -overwrite ${work}/heap-${label}.hprof"
  run_jcmd "${tpid}" "GC.heap_dump -all ${work}/heap-${label}-all.hprof"
  run_jcmd "${tpid}" "GC.heap_dump -gz=1 ${work}/heap-${label}.gz.hprof"
  run_jcmd "${tpid}" "GC.heap_dump"
  run_jcmd "${tpid}" "GC.heap_dump ${work}/nodir/heap.hprof"
  run_jcmd "${tpid}" "GC.heap_dump ${work}/heap-${label}.hprof"

  echo "" >>"${EVIDENCE}"
  echo "### 2. 产物登记" >>"${EVIDENCE}"
  describe_artifact "${work}/heap-${label}.hprof" "hprof" || rc=1
  describe_artifact "${work}/heap-${label}-all.hprof" "hprof-all"
  describe_artifact "${work}/heap-${label}.gz.hprof" "hprof-gz"

  echo "" >>"${EVIDENCE}"
  echo "### 3. HPROF 头（前 32 字节）与 parse 侧代际" >>"${EVIDENCE}"
  xxd "${work}/heap-${label}.hprof" 2>/dev/null | head -2 >>"${EVIDENCE}"
  printf '  hprof head: %s\n' "$(xxd -p -l 32 "${work}/heap-${label}.hprof" 2>/dev/null | tr -d '\n')"

  # 关键：`( cd … && java … ) &` 的 job 是**子 shell**，`kill $job` 只杀子 shell、
  # **不转发给 java**（实测两台臂都以“轮询 10 s 仍残留 1 台”FAIL）。必须同时杀
  # 目标自身的 pid（从 SELF pid 行读的 tpid）。
  kill "${gpid_job}" 2>/dev/null
  kill "${tpid}" 2>/dev/null
  wait "${gpid_job}" 2>/dev/null

  # 脱敏必须在收尸判定之前：首版把 redact 放在收尸之后，而收尸 FAIL 会 `return 1`
  # 跳过脱敏 ⇒ 带用户名的原件留在工作区等被 git add。
  redact_files "${cfile%.txt}"
  redact_files "${gfile%.txt}"

  rm -f "${work}"/heap-*.hprof "${work}"/heap-*.gz.hprof "${work}"/hotspot-pid-*.jfr

  # 收尸：不留目标进程（R-71 的 PoC 侧对应物）。**轮询而不是 sleep 1**：刚做完 heap dump
  # 的目标在 SIGTERM 后还要走完 shutdown，实测 1 s 内未退不等于「拒不死」——把前者
  # 报成 FAIL 是假阳（首版就是这么误判两台臂），只有一直不退才是真泄漏。
  local left waited=0 escalated=0
  while [ "${waited}" -lt 10 ]; do
    left="$(pgrep -f "OnlineTarget" | wc -l | tr -d ' ')"
    [ "${left}" = "0" ] && break
    sleep 1
    waited=$((waited + 1))
  done
  if [ "${left}" != "0" ]; then
    # 升级一次 SIGKILL 再给 3 s：SIGTERM 被 shutdown hook 卡住不等于进程杀不掉。
    pgrep -f "OnlineTarget" | while read -r pid; do kill -9 "${pid}" 2>/dev/null; done
    while [ "${escalated}" -lt 3 ]; do
      left="$(pgrep -f "OnlineTarget" | wc -l | tr -d ' ')"
      [ "${left}" = "0" ] && break
      sleep 1
      escalated=$((escalated + 1))
    done
  fi
  if [ "${left}" != "0" ]; then
    note "${label}: FAIL —— SIGTERM ${waited}s + SIGKILL ${escalated}s 后仍残留 ${left} 台目标"
    return 1
  fi
  note "${label}: 残留进程 0（SIGTERM ${waited}s + SIGKILL ${escalated}s）"

  local calls
  calls="$(wc -l <"${cfile%.txt}-calls.tsv" | tr -d ' ')"
  note "${label}: C 臂 ${calls} 条 jcmd 已落档（rc 与正文同记）"
  return 0
}

run_arm "jdk21" "${JDK21}" || rc=1
if [ -n "${POC13_JDK8:-}" ]; then
  run_arm "jdk8" "${POC13_JDK8}" -source 8 -target 8 || rc=1
else
  note "jdk8: SKIPPED —— 未设 POC13_JDK8，本臂整体未跑（不是「不支持」）"
  skipped=1
fi

if [ "${rc}" -eq 0 ] && [ "${skipped}" -ne 0 ]; then
  echo "===== POC-14 C/G 臂：rc=2（无 FAIL，但有 SKIPPED；详见 ${STATE}）====="
  exit 2
fi
echo "===== POC-14 C/G 臂：rc=${rc}（状态文件 ${STATE}）====="
exit "${rc}"
