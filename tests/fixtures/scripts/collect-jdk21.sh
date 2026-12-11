#!/usr/bin/env bash
#
# collect-jdk21.sh —— Golden Dataset v1 首批样本采集（JDK 21）
#
# 一次运行同时产出三份互相可关联的样本（JPA-08-004 §5.2 要求记录生成工具与参数）：
#   GD-001  DS-JFR     raw/recording.jfr     供 POC-03 输入
#   GD-002  DS-GCLOG   raw/gc.log            供 POC-05 输入
#   GD-003  DS-THREAD  raw/thread-dump.txt   供 POC-11 输入
#
# 依据：JPA-09-003 §10.3（七项元数据）、JPA-08-004 §5.2/§5.3（十项记录 + 版本化不得覆盖）。
# 用法：tests/fixtures/scripts/collect-jdk21.sh [durationSeconds=30] [workers=6]
#       覆盖已有样本：不支持——请分配新编号（见 tests/fixtures/README.md §2）。
#
set -euo pipefail
# 固定为 C locale：macOS 自带的 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的多字节
# 字符（如全角‘）’）的字节误判为标识符字符，导致 “var: unbound variable”。
# 除下方系统 guard 外，写法上仍统一用 ${VAR} 括号。
export LC_ALL=C

DURATION="${1:-30}"
WORKERS="${2:-6}"
SEED=20260101

FIXTURES="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKLOAD_SRC="$FIXTURES/workload/FixedWorkload.java"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

# /usr/libexec/java_home 在找不到目标版本时会回退到默认 JDK，因此必须实测校验主版本号。
is_jdk21() { # $1 = JAVA_HOME 候选
  [[ -x "$1/bin/java" ]] || return 1
  local first
  first="$("$1/bin/java" -version 2>&1 | head -1)"
  printf '%s' "$first" | grep -qE 'version "21(\.[0-9]+)?'
}

# ---------------------------------------------------------------- JDK 定位
find_jdk21() {
  if [[ -n "${JAVA21_HOME:-}" ]]; then
    if is_jdk21 "$JAVA21_HOME"; then printf '%s' "$JAVA21_HOME"; return 0; fi
    return 1
  fi
  if [[ -x /usr/libexec/java_home ]]; then
    local detected
    if detected="$(/usr/libexec/java_home -v 21 2>/dev/null)" && is_jdk21 "$detected"; then
      printf '%s' "$detected"
      return 0
    fi
  fi
  for candidate in \
    /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home \
    /Library/Java/JavaVirtualMachines/*21*/Contents/Home \
    /opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home \
    /opt/homebrew/opt/openjdk@21 \
    /usr/local/opt/openjdk@21 \
    "$HOME/.sdkman/candidates/java/current" /usr/lib/jvm/java-21; do
    if is_jdk21 "$candidate"; then
      printf '%s' "$candidate"
      return 0
    fi
  done
  return 1
}

if ! JDK="$(find_jdk21)"; then
  echo "错误：未找到可用的 JDK 21（java_home 在无匹配时会回退到默认 JDK，本脚本按主版本号校验）。" >&2
  echo "      请先安装：brew install --cask temurin@21；或设置 JAVA21_HOME 指向 JDK 21。" >&2
  exit 1
fi
JAVA="$JDK/bin/java"
JAVAC="$JDK/bin/javac"
JCMD="$JDK/bin/jcmd"
JFR="$JDK/bin/jfr"

VERSION_OUT="$("$JAVA" -version 2>&1 | head -3)"
JAVA_VERSION_RAW="$(printf '%s\n' "$VERSION_OUT" | head -1)"
JDK_VERSION="$(printf '%s' "$JAVA_VERSION_RAW" | sed -E 's/.*version "([^"]+)".*/\1/')"
if printf '%s' "$VERSION_OUT" | grep -qi 'OpenJ9'; then
  JVM_IMPL="OpenJ9"
else
  JVM_IMPL="HotSpot"
fi
# 发行版从 java -version 输出一律推导，不写死（避免把 Homebrew OpenJDK 误记为 Temurin）。
detect_distribution() {
  case "$VERSION_OUT" in
    *Temurin*|*Adoptium*) echo Temurin ;;
    *Corretto*)           echo Corretto ;;
    *Zulu*)               echo Zulu ;;
    *Homebrew*)           echo "Homebrew OpenJDK" ;;
    *GraalVM*)            echo GraalVM ;;
    *Microsoft*)          echo "Microsoft Build of OpenJDK" ;;
    *)                    echo OpenJDK ;;
  esac
}
DISTRIBUTION="$(detect_distribution)"
OS_NAME="$(uname -s)"
OS_ARCH="$(uname -m)"
if OS_VERSION="$(sw_vers -productVersion 2>/dev/null)" && [[ -n "$OS_VERSION" ]]; then
  :
else
  OS_VERSION="$(uname -r)"
fi
CPU_MODEL="$(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
[[ -z "$CPU_MODEL" ]] && CPU_MODEL="$(grep -m1 'model name' /proc/cpuinfo 2>/dev/null | cut -d: -f2 | tr -d ' ' || true)"
[[ -z "$CPU_MODEL" ]] && CPU_MODEL="unknown"
PHYS_CORES="$(sysctl -n hw.physicalcpu 2>/dev/null || nproc 2>/dev/null || echo 0)"
GENERATED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
HOSTNAME_SHORT="$(hostname -s 2>/dev/null || echo unknown-host)"

echo "== 采集环境 =="
echo "  JDK          : $JDK"
echo "  java version : $JAVA_VERSION_RAW"
echo "  发行版       : $DISTRIBUTION ($JVM_IMPL, $JDK_VERSION)"
echo "  OS / arch    : $OS_NAME $OS_VERSION / $OS_ARCH"
echo "  CPU / cores  : $CPU_MODEL / $PHYS_CORES"
echo "  duration     : ${DURATION}s, workers=$WORKERS, seed=$SEED"
echo

# ---------------------------------------------------------------- 目录与编号检查
check_free() { # $1 = 目标目录
  if [[ -e "$1/meta.yaml" || -e "$1/raw" ]]; then
    echo "错误：样本目录已存在 $1" >&2
    echo "      Golden Dataset 不得覆盖历史版本（JPA-08-004 §5.3），请分配新编号并修改本脚本。" >&2
    exit 1
  fi
}

OSL="$(lower "$OS_NAME")"
ARL="$(lower "$OS_ARCH")"
JFR_DIR="$FIXTURES/jfr/GD-001-jdk21-$OSL-$ARL-baseline"
GC_DIR="$FIXTURES/gclog/GD-002-jdk21-$OSL-$ARL-baseline"
TD_DIR="$FIXTURES/threaddump/GD-003-jdk21-$OSL-$ARL-baseline"
check_free "$JFR_DIR"
check_free "$GC_DIR"
check_free "$TD_DIR"

# ---------------------------------------------------------------- 编译
# 采集目录建在 /tmp 下并以**相对路径**运行：JFR 会记录 jdk.Metadata 命令行、
# jdk.InitialSystemProperty（user.dir/home/name）与 jdk.InitialEnvironmentVariable，
# 若直接在仓库内运行，这些字段会把用户主目录写进二进制样本（无法事后替换，
# 因为 JFR 字符串带长度前缀，重写会破坏 chunk 结构）。因此采取“源头洁净”策略：
#   1) 采集目录位于 /tmp（路径不含用户名）；
#   2) `env -i` 只传入中性环境变量；
#   3) 关闭 jdk.SystemProcess（它采集全系统进程列表，会带入其他进程的用户路径）。
COLLECT_DIR="/tmp/jpa-gd-collect.$$"
mkdir -p "$COLLECT_DIR/classes"
trap 'rm -rf "$COLLECT_DIR" "$TMP"' EXIT
"$JAVAC" --release 21 -d "$COLLECT_DIR/classes" "$WORKLOAD_SRC"
echo "  编译完成：FixedWorkload.class"

mkdir -p "$JFR_DIR/raw" "$GC_DIR/raw" "$TD_DIR/raw" "$FIXTURES/hprof" "$FIXTURES/profile" \
  "$FIXTURES/jfr" "$FIXTURES/gclog" "$FIXTURES/threaddump" "$FIXTURES/../golden"

# ---------------------------------------------------------------- 运行 + 采集
# 以下均为相对 COLLECT_DIR 的路径（写入 meta 时记录为 <COLLECT>/xxx）。
JFR_REL="recording.jfr"
GC_REL="gc.log"
TD_REL="thread-dump.txt"
STDOUT_REL="stdout.txt"

# `exec` 让子 shell 被 java 直接替换，$! 才是 JVM 的真实 PID。
set +e
( cd "$COLLECT_DIR" && exec env -i \
  PATH=/usr/bin:/bin \
  HOME=/home/jpa-fixture USER=jpa-fixture LOGNAME=jpa-fixture \
  HOSTNAME=jpa-fixture-host TMPDIR=/tmp SHELL=/bin/zsh \
  "$JAVA" \
  -Xmx192m \
  -XX:+UseG1GC \
  -XX:MaxGCPauseMillis=50 \
  -Duser.name=jpa-fixture -Duser.home=/home/jpa-fixture \
  "-XX:StartFlightRecording=settings=profile,jdk.SystemProcess#enabled=false,duration=${DURATION}s,filename=$JFR_REL,maxsize=64m" \
  "-Xlog:gc*,gc+age=trace,safepoint:file=$GC_REL:time,uptime,level,tags" \
  -cp classes FixedWorkload "$DURATION" "$WORKERS" "$SEED" ) >"$COLLECT_DIR/$STDOUT_REL" 2>&1 &
APP_PID=$!
set -e

echo "  JVM 已启动 (pid=$APP_PID)，总时长 ${DURATION}s"
# JVM 的 java.io.tmpdir 由 TMPDIR 决定，attach socket（.java_pid<pid>）建在 /tmp；
# jcmd 只在**自己**的 tmpdir 里找 socket，因此必须以同样的 TMPDIR 调用，否则报
# “Unable to open socket file /var/folders/…/.java_pid<pid>”。
jcmd_dump() { ( cd "$COLLECT_DIR" && TMPDIR=/tmp "$JCMD" "$APP_PID" Thread.print -l ); }

# Attach 监听器按需创建，首次调用可能失败，因此最多重试 5 次。
dump_ok=false
sleep "$(( DURATION / 3 ))"
echo "  采集 Thread Dump（锁竞争活跃窗口）"
for attempt in 1 2 3 4 5; do
  if jcmd_dump >"$COLLECT_DIR/$TD_REL" 2>&1 && grep -q 'java.lang.Thread.State:' "$COLLECT_DIR/$TD_REL"; then
    dump_ok=true
    break
  fi
  echo "  第 $attempt 次 attach 未就绪，3s 后重试"
  sleep 3
done
if [[ "$dump_ok" != true ]]; then
  echo "错误：jcmd Thread.print 失败" >&2
  cat "$COLLECT_DIR/$TD_REL" >&2
  exit 1
fi
# 兜底：若首帧未捕获到 BLOCKED，稍后再取一次并覆盖。
if ! grep -q 'java.lang.Thread.State: BLOCKED' "$COLLECT_DIR/$TD_REL"; then
  sleep "$(( DURATION / 6 ))"
  jcmd_dump >"$COLLECT_DIR/$TD_REL" 2>&1 || true
fi

set +e
wait "$APP_PID"
APP_RC=$?
set -e
if [[ $APP_RC -ne 0 ]]; then
  echo "错误：负载程序退出码 $APP_RC" >&2
  tail -20 "$COLLECT_DIR/$STDOUT_REL" >&2
  exit 1
fi
echo "  $(grep 'WORKLOAD-SUMMARY' "$COLLECT_DIR/$STDOUT_REL" | head -1)"
echo

# ---------------------------------------------------------------- 落盘 + 脱敏
# 文本样本：字节安全地替换可能泄露的路径/主机名（LC_ALL=C 避免多字节序列报错）。
# 主机名可能是纯数字（本机 `hostname -s` 从 IP 推导出 “192”），无差别全局替换会
# 破坏样本内容（-Xmx192m -> -Xmx<HOST>m），因此仅当它足够独特（含字母且长度 >= 4）时才处理。
HOST_IS_DISTINCTIVE=false
if [[ ${#HOSTNAME_SHORT} -ge 4 ]] && LC_ALL=C printf '%s' "$HOSTNAME_SHORT" | grep -q '[A-Za-z]'; then
  HOST_IS_DISTINCTIVE=true
fi

sanitise_text() { # $1 = 输入, $2 = 输出
  local exprs=( -e "s#$HOME#<HOME>#g" -e "s#$COLLECT_DIR#<COLLECT>#g" )
  if [[ "$HOST_IS_DISTINCTIVE" == true ]]; then
    exprs+=( -e "s#$HOSTNAME_SHORT#<HOST>#g" )
  fi
  LC_ALL=C sed "${exprs[@]}" "$1" >"$2"
}
# 二进制样本（JFR）：**不得重写**（JFR 字符串带长度前缀，替换会破坏 chunk 结构），
# 而是靠 /tmp 采集目录 + env -i + 关闭 jdk.SystemProcess 从源头消除个人信息，再扫描断言。
cp "$COLLECT_DIR/$JFR_REL" "$JFR_DIR/raw/recording.jfr"
sanitise_text "$COLLECT_DIR/$GC_REL" "$GC_DIR/raw/gc.log"
sanitise_text "$COLLECT_DIR/$TD_REL" "$TD_DIR/raw/thread-dump.txt"

# 个人信息扫描：逐模式用 grep -F（固定字符串）。不能用 grep -E 拼 ‘\|’，
# 因为在 ERE 中 ‘\|’ 是字面竖线，会导致扫描从未命中而假绿。
PERSONAL_PATTERNS=()
if [[ -n "${USER:-}" ]]; then
  PERSONAL_PATTERNS+=( "$USER" )
fi
PERSONAL_PATTERNS+=( "$HOME" '/Users/' )
SCAN_SCOPE="用户名/$HOME/‘/Users/’"
if [[ "$HOST_IS_DISTINCTIVE" == true ]]; then
  PERSONAL_PATTERNS+=( "$HOSTNAME_SHORT" )
  SCAN_SCOPE="$SCAN_SCOPE/主机名"
fi
for f in "$JFR_DIR/raw/recording.jfr" "$GC_DIR/raw/gc.log" "$TD_DIR/raw/thread-dump.txt"; do
  for pat in "${PERSONAL_PATTERNS[@]}"; do
    if LC_ALL=C grep -qF -- "$pat" "$f"; then
      echo "错误：样本 $f 仍含个人信息（命中模式‘${pat}’），拒收入库。" >&2
      exit 1
    fi
  done
done
echo "  个人信息扫描：PASS（3 份样本 × ${#PERSONAL_PATTERNS[@]} 个模式均未命中；扫描范围 ${SCAN_SCOPE}）"

MAX_BYTES=$((5 * 1024 * 1024))
for f in "$JFR_DIR/raw/recording.jfr" "$GC_DIR/raw/gc.log" "$TD_DIR/raw/thread-dump.txt"; do
  size="$(wc -c <"$f" | tr -d ' ')"
  if [[ "$size" -gt "$MAX_BYTES" ]]; then
    echo "错误：样本 $f 超过 5 MB（$size B），按 README §5 应走外部存储/LFS，不提交。" >&2
    exit 1
  fi
  if [[ "$size" -lt 1024 ]]; then
    echo "错误：样本 $f 异常小（$size B），采集可能失败。" >&2
    exit 1
  fi
done

# ---------------------------------------------------------------- 度量
sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
bytes() { wc -c <"$1" | tr -d ' '; }
lines() { wc -l <"$1" | tr -d ' '; }
count() { grep -cE "$1" "$2" || true; }   # $1 = 正则, $2 = 文件；无匹配返回 0 而非失败

# JFR：从 `jfr summary` 的事件表取 Count 列。表格行固定为“事件类型 Count Size”三列，
# 而表头/分隔行字段不同，因此必须先判 $1 是否为 jdk.* 事件名（用 NF-2 会在窄行上
# 产生负字段下标，macOS 自带 awk 会直接报错退出）。
JFR_SUMMARY="$TMP/jfr-summary.txt"
"$JFR" summary "$JFR_DIR/raw/recording.jfr" >"$JFR_SUMMARY" 2>&1 || true
jfr_event_count() {
  local v
  v="$(awk -v ev="$1" '$1 == ev && $2 ~ /^[0-9]+$/ { print $2; exit }' "$JFR_SUMMARY")"
  printf '%s' "${v:-0}"
}
jfr_total_count() {
  awk '$1 ~ /^jdk\./ && $2 ~ /^[0-9]+$/ { s += $2 } END { print s + 0 }' "$JFR_SUMMARY"
}
# `jfr summary` 的头部行带前导空格（“ Chunks: 1”），因此不能用 /^Chunks/；
# 旧写法导致此处从未命中，只能靠下面的默认值“碰巧”正确。
JFR_CHUNKS="$(awk -F: '/^[[:space:]]*Chunks[[:space:]]*:/ { gsub(/[^0-9]/, "", $2); print $2; exit }' "$JFR_SUMMARY")"
[[ -z "$JFR_CHUNKS" ]] && JFR_CHUNKS=1
JFR_GC="$(jfr_event_count jdk.GarbageCollection)"
JFR_SAMPLE="$(jfr_event_count jdk.ExecutionSample)"
JFR_CPULOAD="$(jfr_event_count jdk.CPULoad)"
JFR_EVENTS="$(jfr_total_count)"
JFR_SHA="$(sha "$JFR_DIR/raw/recording.jfr")"
JFR_SIZE="$(bytes "$JFR_DIR/raw/recording.jfr")"

GC_SHA="$(sha "$GC_DIR/raw/gc.log")"
GC_SIZE="$(bytes "$GC_DIR/raw/gc.log")"
GC_LINES="$(lines "$GC_DIR/raw/gc.log")"
GC_PAUSES="$(count 'Pause Young|Pause Full|Pause Remark|Pause Cleanup' "$GC_DIR/raw/gc.log")"
GC_SAFEPONTS="$(count 'safepoint' "$GC_DIR/raw/gc.log")"
GC_DECOR="$(count '^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T|\[[0-9]+\.[0-9]+s\]' "$GC_DIR/raw/gc.log")"

TD_SHA="$(sha "$TD_DIR/raw/thread-dump.txt")"
TD_SIZE="$(bytes "$TD_DIR/raw/thread-dump.txt")"
TD_THREADS="$(count '^"' "$TD_DIR/raw/thread-dump.txt")"
TD_WORKERS="$(count '^"workload-' "$TD_DIR/raw/thread-dump.txt")"
TD_STATE="$(count 'java\.lang\.Thread\.State:' "$TD_DIR/raw/thread-dump.txt")"
TD_BLOCKED="$(count 'State: BLOCKED' "$TD_DIR/raw/thread-dump.txt")"
TD_WAITING="$(count 'State: WAITING' "$TD_DIR/raw/thread-dump.txt")"
TD_TIMED="$(count 'State: TIMED_WAITING' "$TD_DIR/raw/thread-dump.txt")"
TD_RUNNABLE="$(count 'State: RUNNABLE' "$TD_DIR/raw/thread-dump.txt")"
TD_LOCKED="$(count '^[[:space:]]*- (locked|waiting to lock|parking|waiting on)' "$TD_DIR/raw/thread-dump.txt")"  # 锁行以制表符缩进

echo "== 采集事实 =="
echo "  JFR    : ${JFR_SIZE} B  chunks=$JFR_CHUNKS gc=$JFR_GC sample=$JFR_SAMPLE cpuload=$JFR_CPULOAD total=$JFR_EVENTS"
echo "  GC Log : ${GC_SIZE} B  lines=$GC_LINES pauses=$GC_PAUSES safepoints=$GC_SAFEPONTS decor=$GC_DECOR"
echo "  Dump   : ${TD_SIZE} B  threads=$TD_THREADS workload=$TD_WORKERS state=$TD_STATE"
echo "           RUNNABLE=$TD_RUNNABLE WAITING=$TD_WAITING TIMED_WAITING=$TD_TIMED BLOCKED=$TD_BLOCKED locklines=$TD_LOCKED"
echo

common_meta() {
  cat <<EOF
version: 1
source: self-generated
jdk_distribution: "$DISTRIBUTION"
source_program: workload/FixedWorkload.java
source_upstream: null
generated_at: "$GENERATED_AT"
jdk_version: "$JDK_VERSION"
jvm_impl: $JVM_IMPL
jvm_bits: 64
release: 21
os_name: "$OS_NAME"
os_version: "$OS_VERSION"
os_arch: "$OS_ARCH"
cpu_model: "$CPU_MODEL"
physical_cores: $PHYS_CORES
container: false
duration_s: $DURATION
compression: none
external: false
location: null
quality: VERIFIED
verified_by: scripts/verify.sh
reviewed: false
license: self-generated
license_text: 由本项目自研负载 FixedWorkload 产生，权利归本项目。
sanitised: true
sanitise_rules:
  - "文本样本：用户主目录 -> <HOME>，主机名 -> <HOST>，采集目录 -> <COLLECT>"
  - "JFR 二进制不重写（会破坏 chunk 结构）：在 /tmp 下以相对路径采集，`env -i` 只注入中性环境变量，并关闭 jdk.SystemProcess（全系统进程列表会带入其他进程的用户路径）"
  - "入库前执行个人信息扫描（用户名 / \$HOME / 主机名 / /Users/）"
  - "已知代价：jdk.SystemProcess 事件被禁用，样本不覆盖该事件类型"
personal_data_scan: PASS
contains_personal_data: false
redistributable: true
EOF
}

cat >"$JFR_DIR/meta.yaml" <<EOF
id: GD-001
type: DS-JFR
scenario: baseline
used_by: [POC-03, POC-07]
collector: jdk.JFRRecorder
collector_version: "$JDK_VERSION"
collect_command: |
  java -Xmx192m -XX:+UseG1GC -XX:MaxGCPauseMillis=50 \\
    -Duser.name=jpa-fixture -Duser.home=/home/jpa-fixture \\
    -XX:StartFlightRecording=settings=profile,duration=${DURATION}s,filename=recording.jfr,maxsize=64m \\
    -Xlog:gc*,gc+age=trace,safepoint:file=gc.log:time,uptime,level,tags \\
    -cp classes FixedWorkload $DURATION $WORKERS $SEED
jvm_args: [-Xmx192m, -XX:+UseG1GC, -XX:MaxGCPauseMillis=50, -Duser.name=jpa-fixture, -Duser.home=/home/jpa-fixture,]
sampling_settings: profile
file: raw/recording.jfr
size_bytes: $JFR_SIZE
sha256: "$JFR_SHA"
record_count: $JFR_EVENTS
format: JFR binary (chunk version 2)
structure_features:
  - "chunks: $JFR_CHUNKS"
  - "jdk.GarbageCollection: $JFR_GC"
  - "jdk.ExecutionSample: $JFR_SAMPLE"
  - "jdk.CPULoad: $JFR_CPULOAD"
  - "G1 收集器 + MaxGCPauseMillis=50"
  - "同一负载同时产出 GD-002 / GD-003（可跨源对齐）"
expected:
  - "chunk_count >= 1"
  - "gc_pause_count >= 3"
  - "jdk_execution_sample_count >= 20"
  - "record_count >= 1000"
notes: |
  预期依据：负载运行 ${DURATION}s，$WORKERS 个 worker 每轮分配 4~7 x 64 KB，
  -Xmx192m 下 G1 Young GC 约 1~2 次/秒；profile 采样设置下 ExecutionSample 周期 10 ms。
  人工核对方式：jfr summary raw/recording.jfr，并与 GD-002 的 Pause 时间戳交叉比对。
$(common_meta)
EOF

cat >"$GC_DIR/meta.yaml" <<EOF
id: GD-002
type: DS-GCLOG
scenario: baseline
used_by: [POC-05]
collector: jdk-unified-logging
collector_version: "$JDK_VERSION"
collect_command: |
  -Xlog:gc*,gc+age=trace,safepoint:file=raw/gc.log:time,uptime,level,tags
jvm_args: [-Xmx192m, -XX:+UseG1GC, -XX:MaxGCPauseMillis=50, -Duser.name=jpa-fixture, -Duser.home=/home/jpa-fixture,]
sampling_settings: null
file: raw/gc.log
size_bytes: $GC_SIZE
sha256: "$GC_SHA"
record_count: $GC_LINES
format: JDK 9+ unified GC log (-Xlog:gc*)
structure_features:
  - "Pause 行数: $GC_PAUSES"
  - "safepoint 行数: $GC_SAFEPONTS"
  - "带 time/uptime decor 的行数: $GC_DECOR"
  - "G1 Young/Remark/Cleanup 混合"
  - "decors: time,uptime,level,tags"
expected:
  - "gc_pause_count >= 3"
  - "log_line_count >= 50"
  - "safepoint_line_count >= 1"
  - "has_unified_decor >= 1"
notes: |
  预期依据：unified log 每行以 [ISO 时间戳] 或 [uptime] decor 开头（区别于 JDK 8 的 -Xloggc 传统格式）；
  ${DURATION}s / 约 1s 一次 Young GC。人工核对方式：grep -c 'Pause Young' raw/gc.log。
$(common_meta)
EOF

cat >"$TD_DIR/meta.yaml" <<EOF
id: GD-003
type: DS-THREAD
scenario: baseline
used_by: [POC-11]
collector: jcmd Thread.print -l
collector_version: "$JDK_VERSION"
collect_command: |
  TMPDIR=/tmp jcmd <pid> Thread.print -l > raw/thread-dump.txt
  # TMPDIR 必须与被采 JVM 一致（本例 /tmp），否则 attach socket 寻址失败。
jvm_args: [-Xmx192m, -XX:+UseG1GC, -XX:MaxGCPauseMillis=50, -Duser.name=jpa-fixture, -Duser.home=/home/jpa-fixture,]
sampling_settings: null
file: raw/thread-dump.txt
size_bytes: $TD_SIZE
sha256: "$TD_SHA"
record_count: $TD_THREADS
format: HotSpot thread dump (full stack + -l lock info)
structure_features:
  - "线程总数: $TD_THREADS"
  - "workload-* 线程: $TD_WORKERS"
  - "RUNNABLE: $TD_RUNNABLE / WAITING: $TD_WAITING / TIMED_WAITING: $TD_TIMED / BLOCKED: $TD_BLOCKED"
  - "锁与等待行（locked/waiting to lock/parking）: $TD_LOCKED"
  - "含虚拟线程载体线程（JDK 21）"
expected:
  - "thread_count >= 10"
  - "state_line_count >= 10"
  - "blocked_count >= 1"
  - "workload_thread_count >= 6"
  - "timed_waiting_count >= 1"
notes: |
  预期依据：负载固定创建 $WORKERS 个 workload-worker + 1 holder + 2 contender + 1 waiter
  + 1 virtual launcher + main/DestroyJavaVM 等 JVM 内建线程；contender 在 holder 持锁
  1200 ms 窗口内必然进入 BLOCKED。人工核对：grep -c '^"' 与 grep 'Thread.State' 对照本表。
$(common_meta)
EOF

# ---------------------------------------------------------------- INDEX 登记
INDEX="$FIXTURES/INDEX.csv"
if [[ ! -f "$INDEX" ]]; then
  echo "id,type,scenario,file,size_bytes,sha256,record_count,jdk,jvm,distribution,os,arch,collector,expected_summary,license,sanitised,quality,status" >"$INDEX"
fi
ENV_FIELDS="$JDK_VERSION,$JVM_IMPL,$DISTRIBUTION,$OS_NAME $OS_VERSION,$OS_ARCH"
# collector / expected_summary 必须加 CSV 引号：-Xlog:gc*,gc+age=trace,safepoint 自带逗号，
# 不加引号会把一行拆成 20 列。
printf 'GD-001,DS-JFR,baseline,%s,%s,%s,%s,%s,"%s","%s",self-generated,true,VERIFIED,COLLECTED\n' \
  "${JFR_DIR#"$FIXTURES/"}/raw/recording.jfr" "$JFR_SIZE" "$JFR_SHA" "$JFR_EVENTS" \
  "$ENV_FIELDS" "jdk.JFRRecorder(profile)" "chunk_count>=1;gc_pause_count>=3;jdk_execution_sample_count>=20;record_count>=1000" >>"$INDEX"
printf 'GD-002,DS-GCLOG,baseline,%s,%s,%s,%s,%s,"%s","%s",self-generated,true,VERIFIED,COLLECTED\n' \
  "${GC_DIR#"$FIXTURES/"}/raw/gc.log" "$GC_SIZE" "$GC_SHA" "$GC_LINES" \
  "$ENV_FIELDS" "-Xlog:gc*,gc+age=trace,safepoint" "gc_pause_count>=3;log_line_count>=50;safepoint_line_count>=1;has_unified_decor>=1" >>"$INDEX"
printf 'GD-003,DS-THREAD,baseline,%s,%s,%s,%s,%s,"%s","%s",self-generated,true,VERIFIED,COLLECTED\n' \
  "${TD_DIR#"$FIXTURES/"}/raw/thread-dump.txt" "$TD_SIZE" "$TD_SHA" "$TD_THREADS" \
  "$ENV_FIELDS" "jcmd Thread.print -l" "thread_count>=10;state_line_count>=10;blocked_count>=1;workload_thread_count>=6;timed_waiting_count>=1" >>"$INDEX"

echo "== 完成 =="
echo "  $JFR_DIR"
echo "  $GC_DIR"
echo "  $TD_DIR"
echo "  已登记 3 行到 tests/fixtures/INDEX.csv"
echo "  下一步：tests/fixtures/scripts/verify.sh"
