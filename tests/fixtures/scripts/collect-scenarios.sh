#!/usr/bin/env bash
#
# collect-scenarios.sh —— P3 MVP 验收场景采集（GD-S01 ~ GD-S10）
#
# 与 collect-jdk21.sh 的分工：后者产出 GD-001~003 的**混合基线**三件套（一份负载
# 同时带 CPU/GC/锁竞争）；本脚本产出**每个场景只放大一类现象**的对照样本，使
# 「分析引擎是否解释了我故意制造的问题」可逐条对账（JPA-09-002 §16.3：仅验证
# 「文件可解析」不得 ACCEPTED）。已知答案在 workload/MvpWorkload.expected.yaml，
# 采集时按场景拆到各样本目录的 expected.yaml，于是每个样本自带判定依据。
#
# 每个场景一次 JVM 启动同时产出（JPA-08-004 §5.2 要求记录工具与参数、§5.3 不得覆盖）：
#   jfr/GD-S<nn>-jdk21-<os>-<arch>-<mode>/raw/recording.jfr        + raw/stdout.txt
#   gclog/GD-S<nn>-.../raw/gc.log                                  + raw/stdout.txt
#   threaddump/GD-S<nn>-.../raw/thread-dump.txt（jcmd Thread.print -l）
#                                    /raw/thread-dump-2.txt（第二次，用于跨快照对齐）
#                                    /raw/thread-dump-l.txt（jstack -l，R-31）
#
# 为什么 Thread Dump 要三份（R-31 的实测结论，2026-12-01 Temurin 21.0.13.1/arm64）：
#   ownable 段的有无取决于 **-l 标志**，与用 jcmd 还是 jstack 无关：同一进程实测
#   `jcmd Thread.print` 0 处 / `jcmd Thread.print -l` 13 处 / `jstack` 0 处 /
#   `jstack -l` 13 处。首轮记录的「jcmd 那份给 0 处」是 ^Locked 顶格锚定造成的
#   计数口径错（见下方 td_ownable），不是采集通道差异。
#   两份 -l 仍然都采：它们互为独立通道，线程头与 VM 级尾行格式不同，可交叉校验；
#   R-31 的真风险不变——**缺 ownable 段不得读成「没有锁持有」**。
#   两次 jcmd 快照则支撑「锁等待时长与竞争次数不得用单次快照下结论」（GD-S06 断言）。
#
# 用法：
#   tests/fixtures/scripts/collect-scenarios.sh                 # 全 10 场景（约 18 分钟）
#   tests/fixtures/scripts/collect-scenarios.sh --only S03,S07  # 只采指定场景
#   tests/fixtures/scripts/collect-scenarios.sh --exclude S10   # 跳过 10 分钟的 longrun
#   tests/fixtures/scripts/collect-scenarios.sh --quick         # 时长压到 ≤12 s，只验通路
#   可选：--duration-cap N（等价于把每场景时长取 min(d, N)）
#         --jfr-settings-longrun NAME（默认 default，见下方「JFR settings 实测」）
#         --max-kib N（单文件入库上限，默认 5120 KiB，见 README §5）
#
# 退出码：0 = 全部场景采集并通过自校验；1 = 环境或断言失败；64 = 参数错误。
#
set -euo pipefail
# 固定 C locale：macOS 自带 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的多字节字符
# 误判为标识符字符，触发 "var: unbound variable"（collect-jdk21.sh 同一坑）。
export LC_ALL=C

FIXTURES="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKLOAD_SRC="$FIXTURES/workload/MvpWorkload.java"
EXPECTED_SRC="$FIXTURES/workload/MvpWorkload.expected.yaml"
INDEX="$FIXTURES/INDEX.csv"

SEED=20261201
QUICK=false
MAX_KIB=5120
JFR_SETTINGS_LONGRUN="default"
ONLY=""
EXCLUDE=""
DURATION_CAP=0

usage() { sed -n '2,40p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --only)    ONLY="${2:-}"; shift 2 ;;
    --exclude) EXCLUDE="${2:-}"; shift 2 ;;
    --quick)   QUICK=true; shift ;;
    --duration-cap) DURATION_CAP="${2:-0}"; shift 2 ;;
    --jfr-settings-longrun) JFR_SETTINGS_LONGRUN="${2:-default}"; shift 2 ;;
    --max-kib) MAX_KIB="${2:-5120}"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "未知参数：$1（--help 看用法）" >&2; exit 64 ;;
  esac
done
# --only/--exclude 接受 S03 / GD-S03 / gd-s3 三种写法，统一成 "3 7" 这样的编号串。
# 不用 \b（BSD sed 的 -E 不支持），改成显式锚定 + 逗号两处替换；`s0?` 同时吃下
# 带前导零的 S01~S09 和不带的 S10。
norm_ids() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | tr -d ' ' | tr ',' ' ' | sed -E 's/gd-//g; s/(^|[[:space:]])s0?/\1/g'; }
ONLY_IDS="$(norm_ids "$ONLY")"
EXCLUDE_IDS="$(norm_ids "$EXCLUDE")"
selected() { # $1 = 两位编号（01..10）
  local n="${1#0}"
  if [[ -n "$ONLY_IDS" ]] && ! printf '%s ' "$ONLY_IDS" | grep -qE "(^|[[:space:]])${n}([[:space:]]|$)"; then
    return 1
  fi
  if [[ -n "$EXCLUDE_IDS" ]] && printf '%s ' "$EXCLUDE_IDS" | grep -qE "(^|[[:space:]])${n}([[:space:]]|$)"; then
    return 1
  fi
  return 0
}
if [[ "$QUICK" == true ]]; then
  DURATION_CAP=12
fi

# ---------------------------------------------------------------- 脚本自检
# heredoc 未加引号时体内的反引号会被当命令替换执行——首轮采集就因此把三段
# meta.yaml 的 notes 文字吞掉了一截（现场：stderr 出现 `jfr: command not found`）。
# 这类静默腐化靠人眼看不住，故启动时先 lint 自己一次。
lint_self() {
  local hits
  # 正则里的 `<\<EOF` 是故意转义的：写直了本 awk 会匹配到自己这一行。
  hits="$(awk '/<\<EOF/ { inhd = 1; next }
                inhd && /^EOF$/ { inhd = 0; next }
                inhd && /`/ { printf "%d: %s\n", NR, $0 }' "${BASH_SOURCE[0]}")"
  if [[ -n "$hits" ]]; then
    printf '错误：本脚本的未引号 heredoc 体内出现反引号（会被命令替换）：\n%s\n' "$hits" >&2
    printf '      改成「」或直接删掉反引号后再采集。\n' >&2
    exit 1
  fi
}
lint_self

# ---------------------------------------------------------------- JFR settings 实测
# 2026-12-01 在 Temurin 21.0.13.1 / macOS arm64 上按本负载实跑得到的结论（原样写进
# meta.yaml 的 notes，避免下一个人重新猜一遍）：
#   · JDK 21 **没有**内置 `continuous` settings（只有 default / profile / minimum）：
#     传 `settings=continuous` 会得到 `[jfr,startup] Could not find file 'continuous'`
#     且 VM 初始化失败 ⇒ 首轮 GD-S10 整场景未落盘（推翻清单 D-25 原先的处置）。
#   · `default` 不比 `profile` 瘦：JFR 体积由 **GC 阶段事件**主导（实测 young-gc 60 s
#     profile = 8 573 455 B，超出 5 120 KiB 入库上限；同样的负载换成 default 仍 2.9 MB/20 s）。
#     真正的开关是逐个关掉 jdk.GCPhaseParallel / GCPhasePauseLevel* / TenuringDistribution
#     / Metaspace* / GCReferenceStatistics / PromoteObjectInNewPLAB（实测 young-gc 20 s
#     从 2 903 388 B 降到 444 663 B，而 jdk.GarbageCollection 仍 317 条、GCHeapSummary 634 条）。
#   · 分配事件名在 JDK 16+ 已改成 `jdk.ObjectAllocationSample`：继续按
#     `jdk.ObjectAllocation(InNewTLAB|OutsideTLAB)` 统计会得到恒 0（首轮 GD-S05 即如此）。
#   · `jdk.ClassLoad` 在 default / profile 里都是关着的，需显式
#     `jdk.ClassLoad#enabled=true`（实测 5 s 内即有 18 条）⇒ GD-S09 必须带上。
# JFR_EVENT_OFF_GC：GC 场景只保留事件级 GC，关掉 phase 树（phase 明细由 GD-S01/02/05 覆盖）。
JFR_EVENT_OFF_GC=",jdk.GCPhaseParallel#enabled=false,jdk.GCPhasePause#enabled=false,\
jdk.GCPhasePauseLevel1#enabled=false,jdk.GCPhasePauseLevel2#enabled=false,\
jdk.GCPhaseConcurrent#enabled=false,jdk.TenuringDistribution#enabled=false,\
jdk.MetaspaceChunkFreeListSummary#enabled=false,jdk.MetaspaceSummary#enabled=false,\
jdk.GCReferenceStatistics#enabled=false,jdk.PromoteObjectInNewPLAB#enabled=false"
# JFR_EVENT_OFF_LONGRUN：600 s 窗口在此基础上再关采样与逐事件分配，并把 ring 上限
# 收到 4 MiB（maxsize 触发的是**旧 chunk 轮转丢弃**，宁可缩短窗口也不要超入库上限）。
JFR_EVENT_OFF_LONGRUN="${JFR_EVENT_OFF_GC},jdk.ObjectAllocationSample#enabled=false,\
jdk.NativeLibrary#enabled=false,jdk.ModuleExport#enabled=false,jdk.ModuleRequire#enabled=false"

lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

# 场景表：编号|mode|秒|workers|JFR settings|额外 JVM 参数|dump 目标模式（ERE）
# dump 目标模式决定「采到的这一份 Thread Dump 是否真的抓到了本场景的现象」——
# 抓不到就重采（最多 5 次），因为一份没 BLOCKED 的锁竞争样本对验收毫无价值。
# 第 6 列 `-` 表示无额外 JVM 参数（-Xmx192m/-XX:+UseG1GC 全场景统一，见 run_scenario）。
SCENARIO_TABLE=(
  "01|baseline|30|2|profile|-|workload-baseline"
  "02|cpu|30|4|profile|-|MvpWorkload\.hot(Leaf|Mid|Root)"
  "03|young-gc|60|4|default|-|workload-young-"
  "04|full-gc|60|4|default|-|workload-fullgc"
  "05|alloc-big|60|4|profile|-|workload-alloc-"
  "06|lock-contention|45|4|profile|-|State: BLOCKED"
  "07|deadlock|45|2|profile|-|Found one Java-level deadlock"
  "08|pool-exhaust|60|3|profile|-|pool-[0-9]+-thread-"
  "09|classload|60|2|profile|-|workload-classload"
  "10|longrun|600|3|-|-|workload-longrun-"
)

# ---------------------------------------------------------------- JDK 定位
is_jdk21() { # $1 = JAVA_HOME 候选
  [[ -x "$1/bin/java" ]] || return 1
  printf '%s' "$("$1/bin/java" -version 2>&1 | head -1)" | grep -qE 'version "21(\.[0-9]+)?'
}
find_jdk21() {
  if [[ -n "${JAVA21_HOME:-}" ]]; then
    if is_jdk21 "$JAVA21_HOME"; then printf '%s' "$JAVA21_HOME"; return 0; fi
    return 1
  fi
  if [[ -x /usr/libexec/java_home ]]; then
    local detected
    if detected="$(/usr/libexec/java_home -v 21 2>/dev/null)" && is_jdk21 "$detected"; then
      printf '%s' "$detected"; return 0
    fi
  fi
  for candidate in \
    /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home \
    /Library/Java/JavaVirtualMachines/*21*/Contents/Home \
    /opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home \
    /opt/homebrew/opt/openjdk@21 /usr/local/opt/openjdk@21 \
    "$HOME/.sdkman/candidates/java/current" /usr/lib/jvm/java-21; do
    if is_jdk21 "$candidate"; then printf '%s' "$candidate"; return 0; fi
  done
  return 1
}
if ! JDK="$(find_jdk21)"; then
  echo "错误：未找到 JDK 21（java_home 无匹配时会静默回退默认 JDK，故按主版本号校验）。" >&2
  echo "      请 brew install --cask temurin@21，或设置 JAVA21_HOME。" >&2
  exit 1
fi
JAVA="$JDK/bin/java"; JAVAC="$JDK/bin/javac"; JCMD="$JDK/bin/jcmd"
JFR="$JDK/bin/jfr"; JSTACK="$JDK/bin/jstack"

VERSION_OUT="$("$JAVA" -version 2>&1 | head -3)"
JAVA_VERSION_RAW="$(printf '%s\n' "$VERSION_OUT" | head -1)"
JDK_VERSION="$(printf '%s' "$JAVA_VERSION_RAW" | sed -E 's/.*version "([^"]+)".*/\1/')"
if printf '%s' "$VERSION_OUT" | grep -qi 'OpenJ9'; then JVM_IMPL="OpenJ9"; else JVM_IMPL="HotSpot"; fi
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
OS_NAME="$(uname -s)"; OS_ARCH="$(uname -m)"
if OS_VERSION="$(sw_vers -productVersion 2>/dev/null)" && [[ -n "$OS_VERSION" ]]; then :; else OS_VERSION="$(uname -r)"; fi
CPU_MODEL="$(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
[[ -z "$CPU_MODEL" ]] && CPU_MODEL="$(grep -m1 'model name' /proc/cpuinfo 2>/dev/null | cut -d: -f2 | tr -d ' ' || true)"
[[ -z "$CPU_MODEL" ]] && CPU_MODEL="unknown"
PHYS_CORES="$(sysctl -n hw.physicalcpu 2>/dev/null || nproc 2>/dev/null || echo 0)"
HOSTNAME_SHORT="$(hostname -s 2>/dev/null || echo unknown-host)"
OSL="$(lower "$OS_NAME")"; ARL="$(lower "$OS_ARCH")"
RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)"

echo "== 采集环境 =="
echo "  JDK          : $JDK"
echo "  java version : $JAVA_VERSION_RAW"
echo "  发行版       : $DISTRIBUTION ($JVM_IMPL, $JDK_VERSION)"
echo "  OS / arch    : $OS_NAME $OS_VERSION / $OS_ARCH  (cores=$PHYS_CORES)"
echo "  run_id       : $RUN_ID    quick=$QUICK  duration-cap=$DURATION_CAP  入库上限=${MAX_KIB} KiB"
echo

# ---------------------------------------------------------------- 编译
# 采集目录在 /tmp 下、以相对路径运行：JFR 会把命令行、user.dir/home 与
# InitialEnvironmentVariable 记进二进制，事后无法安全替换（字符串带长度前缀），
# 所以必须「源头洁净」：/tmp 目录 + env -i + 关闭 jdk.SystemProcess。
COLLECT_DIR="/tmp/jpa-gs-collect.$$"
TMP="$(mktemp -d)"
trap 'rm -rf "$COLLECT_DIR" "$TMP"' EXIT
mkdir -p "$COLLECT_DIR/classes"
# 以 --release 8 编译：既是 R-13 JDK 矩阵的准备（class v52 可被 8~21 加载），
# 也顺带证明负载没有用到 9+ 语法。javac 对 release 8 只告 obsolete 警告，不致命。
if ! "$JAVAC" -nowarn --release 8 -d "$COLLECT_DIR/classes" "$WORKLOAD_SRC" 2>"$TMP/javac.err"; then
  echo "错误：MvpWorkload.java 编译失败" >&2
  cat "$TMP/javac.err" >&2
  exit 1
fi
echo "  编译完成（--release 8）：$(ls "$COLLECT_DIR/classes" | tr '\n' ' ')"
echo

# ---------------------------------------------------------------- 工具函数
sha()    { shasum -a 256 "$1" | cut -d' ' -f1; }
bytes()  { wc -c <"$1" | tr -d ' '; }
lines()  { wc -l <"$1" | tr -d ' '; }
count()  { ere "$1"; grep -cE "$1" "$2" || true; }
has()    { ere "$1"; grep -qE "$1" "$2"; }
# ERE 守卫：`\(` `\)` `\|` 在 ERE 里是**字面**括号/竖线，写成 BRE 转义会让模式
# 永远不命中。而自校验拿到 0 会报成「样本不合格」——真实的夹具是好的，坏的是
# 判定语句。首轮 GD-S02「热点栈帧 = 0」就是这条（dump 里实实在在有
# `MvpWorkload.hotRoot`，但模式写成了 `hot\(Leaf|Mid|Root\)`）。
ere() { # $1 = 交给 grep -E 的模式
  case "$1" in
    *'\('*|*'\)'*|*'\|'*)
      echo "错误：ERE 模式里含 BRE 转义（\\( \\) \\|），它会被当成字面字符而恒不命中：$1" >&2
      exit 1 ;;
  esac
}
# 含竖线的字面串必须走 grep -F：**不能**用 `grep -E 'A\|B'`——ERE 里 ‘\|’ 是字面
# 竖线，模式永远不命中（collect-jdk21.sh 的个人信息扫描同一坑）。
has_f()  { grep -qF -- "$1" "$2"; }
trim_trailing() { awk '{ l[NR] = $0; if ($0 ~ /[^[:space:]]/) last = NR } END { for (i = 1; i <= last + 0; i++) print l[i] }' "$1"; }

expected_scalar() { # $1 = GD-Snn, $2 = 段名（structure|lower_bound）, $3 = 键
  awk -v sc="$1" -v sec="$2" -v key="$3" '
    index($0, "  " sc ":") == 1 { inblock = 1; next }
    inblock && $0 ~ /^  GD-S[0-9][0-9]:/ { exit }
    inblock && $0 ~ /^    [a-z_]+:[[:space:]]*$/ { insec = (index($0, "    " sec ":") == 1); next }
    inblock && insec && index($0, "      " key ":") == 1 {
      line = $0; sub(/^[^:]*:[ ]*/, "", line); sub(/[ ]*#.*$/, "", line); gsub(/[ \t]/, "", line); print line; exit
    }
  ' "$EXPECTED_SRC"
}

# 自校验结果累计：ok / bad 两个计数器 + 明细行，最后统一打印，避免一处失败就中断
# 整个 18 分钟的采集轮（样本已经落盘，中断只会留下半成品）。
CHECK_OK=0
CHECK_BAD=0
CHECK_LOG="$TMP/checks.txt"
: >"$CHECK_LOG"
check() { # $1 = 场景, $2 = 描述, $3 = 实际值, $4 = 表达式（">= N" / "<= N" / "== N" / "re <ERE>"）
  local pass=false op want expr="$4"
  if [[ "$expr" =~ ^(\>=|\<=|==|re)[[:space:]]*(.*)$ ]]; then
    op="${BASH_REMATCH[1]}"; want="${BASH_REMATCH[2]}"
  else
    echo "check: 表达式非法：$expr" >&2; exit 1
  fi
  case "$op" in
    '>=') awk -v a="$3" -v b="$want" 'BEGIN { exit !(a + 0 >= b + 0) }' && pass=true ;;
    '<=') awk -v a="$3" -v b="$want" 'BEGIN { exit !(a + 0 <= b + 0) }' && pass=true ;;
    '==')  [[ "$3" == "$want" ]] && pass=true ;;
    're')   [[ "$3" =~ $want ]] && pass=true ;;
  esac
  if [[ "$pass" == true ]]; then
    CHECK_OK=$((CHECK_OK + 1))
    printf '  ok   %s %s = %s（期望 %s）\n' "$1" "$2" "$3" "$4" >>"$CHECK_LOG"
  else
    CHECK_BAD=$((CHECK_BAD + 1))
    printf '  FAIL %s %s = %s（期望 %s）\n' "$1" "$2" "$3" "$4" >>"$CHECK_LOG"
  fi
}

check_free() { # $1 = 目录
  if [[ -e "$1/meta.yaml" || -e "$1/raw" ]]; then
    echo "错误：样本目录已存在 $1" >&2
    echo "      Golden Dataset 不得覆盖历史版本（JPA-08-004 §5.3），请分配新编号。" >&2
    exit 1
  fi
}

jstat_get() { # $1 = summary 文件, $2 = 事件名 → Count
  local v
  v="$(awk -v ev="$2" '$1 == ev && $2 ~ /^[0-9]+$/ { print $2; exit }' "$1")"
  printf '%s' "${v:-0}"
}


# ---------------------------------------------------------------- 拆分 expected.yaml
split_expected() { # $1 = GD-Snn, $2 = 输出文件
  local raw="$TMP/exp.$1.raw"
  {
    printf '# 本文件由 scripts/collect-scenarios.sh 从 workload/MvpWorkload.expected.yaml\n'
    printf '# **原样拆出**（仅整体左移 4 空格），勿单独编辑副本——改口径请改主表后重新采集。\n'
    printf '# 拆分目的：让每个样本目录自带判定依据（JPA-09-002 §16.3）。\n'
    printf 'scenario: %s\n' "$1"
    awk -v sc="$1" '
      index($0, "  " sc ":") == 1 { inblock = 1; next }
      inblock && $0 ~ /^  GD-S[0-9][0-9]:/ { exit }
      inblock && $0 ~ /^[^[:space:]]/ { exit }
      inblock && $0 ~ /^    / { print substr($0, 5); next }
      inblock { print }
    ' "$EXPECTED_SRC"
  } >"$raw"
  trim_trailing "$raw" >"$2"
  if ! grep -q '^mode:' "$2"; then
    echo "错误：expected.yaml 拆分失败（$1 在主表里不存在或缩进不符）" >&2
    exit 1
  fi
}

# ---------------------------------------------------------------- 个人信息扫描
PERSONAL_PATTERNS=()
[[ -n "${USER:-}" ]] && PERSONAL_PATTERNS+=("$USER")
PERSONAL_PATTERNS+=("$HOME" '/Users/')
SCAN_SCOPE="用户名/\$HOME/‘/Users/’"
HOST_IS_DISTINCTIVE=false
if [[ ${#HOSTNAME_SHORT} -ge 4 ]] && LC_ALL=C printf '%s' "$HOSTNAME_SHORT" | grep -q '[A-Za-z]'; then
  HOST_IS_DISTINCTIVE=true
  PERSONAL_PATTERNS+=("$HOSTNAME_SHORT")
  SCAN_SCOPE="$SCAN_SCOPE/主机名"
fi
sanitise_text() { # $1 = 输入, $2 = 输出
  local exprs=( -e "s#$HOME#<HOME>#g" -e "s#$COLLECT_DIR#<COLLECT>#g" )
  if [[ "$HOST_IS_DISTINCTIVE" == true ]]; then
    exprs+=( -e "s#$HOSTNAME_SHORT#<HOST>#g" )
  fi
  LC_ALL=C sed "${exprs[@]}" "$1" >"$2"
}
# 逐模式 grep -F：不能用 grep -E 拼 ‘\|’（ERE 里 ‘\|’ 是字面竖线，会从未命中而假绿）。
scan_personal() { # $1 = 文件, $2 = 是否二进制（true 时只扫不落盘改写）
  local pat
  for pat in "${PERSONAL_PATTERNS[@]}"; do
    if LC_ALL=C grep -qF -- "$pat" "$1"; then
      echo "错误：样本 $1 仍含个人信息（命中模式‘${pat}’），拒收入库。" >&2
      exit 1
    fi
  done
}

common_meta() { # $1 = source_program 相对路径
  cat <<EOF
version: 1
source: self-generated
jdk_distribution: "$DISTRIBUTION"
source_program: $1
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
duration_s: $dur
compression: none
external: false
location: null
quality: $QUALITY
verified_by: scripts/verify.sh
reviewed: false
license: self-generated
license_text: 由本项目自研负载 MvpWorkload 产生，权利归本项目。
sanitised: true
sanitise_rules:
  - "文本样本：用户主目录 -> <HOME>，主机名 -> <HOST>（仅当足够独特时），采集目录 -> <COLLECT>"
  - "JFR 二进制不重写（会破坏 chunk 结构）：/tmp 下相对路径采集 + env -i 注入中性环境变量 + 关闭 jdk.SystemProcess"
  - "入库前执行个人信息扫描（用户名 / \$HOME / 主机名 / /Users/）"
  - "已知代价：jdk.SystemProcess 事件被禁用，样本不覆盖该事件类型"
personal_data_scan: PASS
contains_personal_data: false
redistributable: true
correlation:
  run_id: "$RUN_ID"
  scenario: $mode
  started_at_utc: "$STARTED_AT"
  workload_mode: "$mode"
  workload_seed: $SEED
  jvm_pid_host_local: $APP_PID
  stdout_sha256: "$STDOUT_SHA"
  sibling_dirs:
    jfr: "${JFR_DIR#"$FIXTURES/"}"
    gclog: "${GC_DIR#"$FIXTURES/"}"
    threaddump: "${TD_DIR#"$FIXTURES/"}"
EOF
}

# ---------------------------------------------------------------- 单场景采集
TOTAL_FILES=0
ROWS_WRITTEN=0

run_scenario() { # $1..$7 = 场景表行字段
  local nn="$1" mode="$2" dur="$3" workers="$4" settings="$5" xjargs="$6" dpat="$7"
  local sub id gc_first dump_attempts="0"
  id="GD-S${nn}"
  sub="$COLLECT_DIR/s$nn-$mode"
  mkdir -p "$sub"
  GENERATED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  STARTED_AT="$GENERATED_AT"
  if [[ "$QUICK" == true ]]; then QUALITY=CANDIDATE; else QUALITY=VERIFIED; fi

  local jfr_dir="$FIXTURES/jfr/${id}-jdk21-${OSL}-${ARL}-${mode}"
  local gc_dir="$FIXTURES/gclog/${id}-jdk21-${OSL}-${ARL}-${mode}"
  local td_dir="$FIXTURES/threaddump/${id}-jdk21-${OSL}-${ARL}-${mode}"
  check_free "$jfr_dir"; check_free "$gc_dir"; check_free "$td_dir"

  echo "== $id mode=$mode dur=${dur}s workers=$workers settings=$settings =="
  # 逐场景的 JFR 事件开关与 ring 上限（依据见文件头「JFR settings 实测」）：
  # GC 场景关 phase 树以进 5 MiB 入库上限；GD-S09 要显式开**整个类加载事件族**；
  # GD-S10 额外把 maxsize 收到 4 MiB，防止 600 s 窗口的体积越过入库上限。
  # 为何 S09 必须两个都开（首轮实测推翻的假设）：`defineClass` 只发 `jdk.ClassDefine`、
  # 从磁盘经 URLClassLoader 加载才发 `jdk.ClassLoad`，单开后者会得到 63 条
  # 全是 `jdk.jfr.internal.*` 的噪声（0 条 jpa.generated）⇒ 八类里的「类加载」无正例。
  local jfr_extra="" jfr_maxsize="64m" xlog_spec="gc*,safepoint"
  case "$nn" in
    03|04) jfr_extra="$JFR_EVENT_OFF_GC" ;;
    09)    jfr_extra=",jdk.ClassLoad#enabled=true,jdk.ClassDefine#enabled=true" ;;
    10)    jfr_extra="$JFR_EVENT_OFF_LONGRUN"; jfr_maxsize="4m"; xlog_spec="gc,safepoint" ;;
  esac
  # `-cp classes` 写成**相对**路径（而不是 $COLLECT_DIR/classes）：JFR 会把完整
  # 命令行记进 jdk.Metadata，绝对路径无法事后重写，会把采集目录泄进二进制样本。
  ln -s "$COLLECT_DIR/classes" "$sub/classes"
  local extra_args
  declare -a extra_args
  extra_args=()
  [[ "$xjargs" != "-" ]] && extra_args=( $xjargs )
  set +e
  ( cd "$sub" && exec env -i \
    PATH=/usr/bin:/bin \
    HOME=/home/jpa-fixture USER=jpa-fixture LOGNAME=jpa-fixture \
    HOSTNAME=jpa-fixture-host TMPDIR=/tmp SHELL=/bin/zsh \
    "$JAVA" \
    -Xmx192m -XX:+UseG1GC -XX:MaxGCPauseMillis=50 \
    -Duser.name=jpa-fixture -Duser.home=/home/jpa-fixture \
    "-XX:StartFlightRecording=settings=${settings}${jfr_extra},jdk.SystemProcess#enabled=false,duration=${dur}s,filename=recording.jfr,maxsize=${jfr_maxsize},disk=true" \
    "-Xlog:${xlog_spec}:file=gc.log:time,uptime,level,tags" \
    ${extra_args[@]+"${extra_args[@]}"} \
    -cp classes MvpWorkload --mode "$mode" --duration "$dur" \
      --workers "$workers" --seed "$SEED" ) >"$sub/stdout.txt" 2>&1 &
  APP_PID=$!
  set -e

  local t1 t2
  t1=$(( dur * 40 / 100 )); [[ $t1 -lt 3 ]] && t1=3
  t2=$(( dur * 70 / 100 )); [[ $t2 -le t1 ]] && t2=$(( t1 + 2 ))

  dump_jcmd()   { ( cd "$sub" && TMPDIR=/tmp "$JCMD" "$APP_PID" Thread.print -l ); }
  dump_jstack() { ( cd "$sub" && TMPDIR=/tmp "$JSTACK" -l "$APP_PID" ); }

  # —— 快照 1：必须抓到本场景的现象，否则重采（attach 未就绪也算失败）
  sleep "$t1"
  local got=false i
  for i in 1 2 3 4 5; do
    if ! kill -0 "$APP_PID" 2>/dev/null; then
      echo "  ！JVM 已提前退出，跳过快照 1"; break
    fi
    if dump_jcmd >"$sub/thread-dump.txt" 2>&1 \
       && has 'java\.lang\.Thread\.State:' "$sub/thread-dump.txt" \
       && has "$dpat" "$sub/thread-dump.txt"; then
      got=true; break
    fi
    dump_attempts=$i
    sleep 3
  done
  if [[ "$got" != true ]]; then
    echo "  ！快照 1 未命中目标模式 /${dpat}/（尝试 ${dump_attempts:-0} 次），仍入库但自校验会记 FAIL"
  fi
  if kill -0 "$APP_PID" 2>/dev/null; then
    dump_jstack >"$sub/thread-dump-l.txt" 2>&1 || echo "  ！jstack -l 失败（R-31 的持锁清单将缺失）"
  fi

  # —— 快照 2：跨快照对齐用（GD-S06/S07 的「单次快照不得下结论」断言依赖它）
  local wait2=$(( t2 - t1 ))
  if [[ $wait2 -gt 0 ]] && kill -0 "$APP_PID" 2>/dev/null; then
    sleep "$wait2"
    dump_jcmd >"$sub/thread-dump-2.txt" 2>&1 || echo "  ！jstack/jcmd 快照 2 失败"
  fi

  set +e
  wait "$APP_PID"
  local app_rc=$?
  set -e
  if [[ $app_rc -ne 0 ]]; then
    echo "错误：$id 负载退出码 $app_rc" >&2
    tail -20 "$sub/stdout.txt" >&2 || true
    return 1
  fi
  if ! has_f 'WORKLOAD-END|ok=true' "$sub/stdout.txt"; then
    echo "错误：$id 的 stdout 缺 WORKLOAD-END|ok=true，负载未按协议收尾" >&2
    return 1
  fi
  echo "  $(grep -m1 'WORKLOAD-SUMMARY|' "$sub/stdout.txt")"

  # ---------------------------------------------------------------- 度量
  local summary="$TMP/jfr-summary-$nn.txt"
  "$JFR" summary "$sub/recording.jfr" >"$summary" 2>&1 || true
  local jfr_chunks jfr_gc jfr_sample jfr_cpuload jfr_alloc jfr_clload jfr_cldefine jfr_clstats jfr_clload_named jfr_cldef_loader jfr_events
  jfr_chunks="$(awk -F: '/^[[:space:]]*Chunks[[:space:]]*:/ { gsub(/[^0-9]/, "", $2); print $2; exit }' "$summary")"
  [[ -z "$jfr_chunks" ]] && jfr_chunks=1
  jfr_gc="$(jstat_get "$summary" jdk.GarbageCollection)"
  jfr_sample="$(jstat_get "$summary" jdk.ExecutionSample)"
  jfr_cpuload="$(jstat_get "$summary" jdk.CPULoad)"
  # 分配事件名在 JDK 16+ 已换为 jdk.ObjectAllocationSample（旧的两个名字仍列在
  # summary 里但计数为 0），三个取并集才能既适本场景又不屏蔽旧 JDK。
  jfr_alloc="$(awk '$1 ~ /^jdk\.ObjectAllocation(InNewTLAB|OutsideTLAB|Sample)$/ && $2 ~ /^[0-9]+$/ { s += $2 } END { print s + 0 }' "$summary")"
  jfr_clload="$(jstat_get "$summary" jdk.ClassLoad)"
  # 类加载族其余两个：ClassDefine 带 defineClass 那批（纯内存字节），
  # ClassLoadingStatistics 是周期性总量快照（「已加载类数增量」的时间轴靠它）。
  jfr_cldefine="$(jstat_get "$summary" jdk.ClassDefine)"
  jfr_clstats="$(jstat_get "$summary" jdk.ClassLoadingStatistics)"
  # 类名级止住假绿：`jdk.ClassLoad >= 100` 单看条数是拦不住“63 条全为
  # jdk.jfr.internal.* 的 bootstrap 加载”这种情形的（首轮就是这样）。
  # 只有确认负载自己造的 `jpa.diskgen` 出现在 ClassLoad 事件里，才能说
  # 「负载确实产生了类加载事件」而不是「JVM 自己加载了些东西」。事件里打的是
  # **点分名**（首轮用 `jpa/diskgen` 恒 0），而旧 JDK 的 jfr 工具可能打斜杠
  # ⇒ 两种分隔符都认。
  jfr_clload_named=0
  jfr_cldef_loader=0
  if [[ "$nn" == 09 ]]; then
    local cl_dump
    cl_dump="$("$JFR" print --events jdk.ClassLoad,jdk.ClassDefine "$sub/recording.jfr" 2>/dev/null || true)"
    jfr_clload_named="$(printf '%s\n' "$cl_dump" | grep -c 'loadedClass = jpa[./]diskgen' || true)"
    # 类加载器链也是已知答案：defineClass 那批必须归到 GeneratedLoader，
    # 而不是被归到 AppClassLoader（expected.yaml 的 analysis_must 第二条）。
    jfr_cldef_loader="$(printf '%s\n' "$cl_dump" | grep -c 'classLoader = MvpWorkload\$GeneratedLoader' || true)"
  fi
  jfr_events="$(awk '$1 ~ /^jdk\./ && $2 ~ /^[0-9]+$/ { s += $2 } END { print s + 0 }' "$summary")"

  local ticks sum_alloc sum_classes sum_deadlock sum_pool_active sum_queue sum_alive
  local sum_pool_active_peak sum_pool_queue_peak
  ticks="$(count '^WORKLOAD-TICK' "$sub/stdout.txt")"
  sum_of() { grep -m1 '^WORKLOAD-SUMMARY|' "$sub/stdout.txt" | tr '|' '\n' | sed -n "s/^$1=//p"; }
  sum_alloc="$(sum_of alloc_bytes_per_s)";      sum_alloc="${sum_alloc:-0}"
  sum_classes="$(sum_of classes)";              sum_classes="${sum_classes:-0}"
  sum_deadlock="$(sum_of deadlock_pairs)";      sum_deadlock="${sum_deadlock:-0}"
  sum_pool_active="$(sum_of pool_active)";      sum_pool_active="${sum_pool_active:-0}"
  sum_queue="$(sum_of pool_queue)";             sum_queue="${sum_queue:-0}"
  sum_pool_active_peak="$(sum_of pool_active_peak)";  sum_pool_active_peak="${sum_pool_active_peak:-0}"
  sum_pool_queue_peak="$(sum_of pool_queue_peak)";    sum_pool_queue_peak="${sum_pool_queue_peak:-0}"
  sum_alive="$(sum_of threads_alive)";          sum_alive="${sum_alive:-0}"

  local gc_pause gc_young gc_full gc_safepoint gc_decor
  gc_pause="$(count 'Pause (Young|Full|Remark|Cleanup)' "$sub/gc.log")"
  gc_young="$(count 'Pause Young' "$sub/gc.log")"
  gc_full="$(count 'Pause Full' "$sub/gc.log")"
  gc_safepoint="$(count 'safepoint' "$sub/gc.log")"
  gc_decor="$(count '^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T|\[[0-9]+\.[0-9]+s\]' "$sub/gc.log")"
  gc_first="$(grep -m1 -oE '^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.+]+Z?\]' "$sub/gc.log" | tr -d '[]')"
  gc_first="${gc_first:-null}"

  local td_threads td_blocked td_waiting td_timed td_runnable td_locked td_deadlock td_ownable td_ownable_held
  td_count() { # $1 = 正则, $2 = 文件
    count "$1" "$2"
  }
  td_threads="$(td_count '^"' "$sub/thread-dump.txt")"
  td_blocked="$(td_count 'java\.lang\.Thread\.State: BLOCKED' "$sub/thread-dump.txt")"
  td_waiting="$(td_count 'java\.lang\.Thread\.State: WAITING' "$sub/thread-dump.txt")"
  td_timed="$(td_count 'java\.lang\.Thread\.State: TIMED_WAITING' "$sub/thread-dump.txt")"
  td_runnable="$(td_count 'java\.lang\.Thread\.State: RUNNABLE' "$sub/thread-dump.txt")"
  td_locked="$(td_count '^[[:space:]]*- (locked|waiting to lock|parking|waiting on)' "$sub/thread-dump.txt")"
  td_deadlock="$(td_count 'Found one Java-level deadlock' "$sub/thread-dump.txt")"
  # `Locked ownable synchronizers:` 在 HotSpot 输出里带**三个空缩进**（不是行首，
  # jcmd -l 与 jstack -l 都一样），首轮用 ^Locked 锚定导致九个场景的 ownable 头
  # 恒 0（属检查口径错，不是采集错）。
  td_ownable="$(td_count '^[[:space:]]*Locked ownable synchronizers:' "$sub/thread-dump-l.txt")"
  td_ownable_held="$(awk '/^[[:space:]]*Locked ownable synchronizers:/ { getline; if ($0 !~ /None/) c++ } END { print c + 0 }' "$sub/thread-dump-l.txt")"
  local td2_threads
  td2_threads="$(td_count '^"' "$sub/thread-dump-2.txt")"

  # ---------------------------------------------------------------- 自校验
  local lb_ygc lb_pause lb_alloc lb_blocked lb_full lb_classes lb_ticks lb_pool lb_queue lb_events
  lb_ygc="$(expected_scalar "$id" lower_bound young_gc_count)"
  lb_pause="$(expected_scalar "$id" lower_bound full_gc_or_pause_count)"
  lb_alloc="$(expected_scalar "$id" lower_bound alloc_bytes_per_s)"
  lb_blocked="$(expected_scalar "$id" lower_bound blocked_threads_in_dump)"
  lb_full="$(expected_scalar "$id" lower_bound gc_events)"
  lb_classes="$(expected_scalar "$id" lower_bound loaded_class_delta)"
  lb_ticks="$(expected_scalar "$id" lower_bound workload_ticks)"
  lb_pool="$(expected_scalar "$id" lower_bound pool_active_peak)"
  lb_queue="$(expected_scalar "$id" lower_bound pool_queue_peak)"
  lb_events="$(expected_scalar "$id" lower_bound jfr_class_load_count)"

  check "$id" "workload ticks"        "$ticks"      '>= 1'
  check "$id" "jfr chunks"            "$jfr_chunks" '>= 1'
  check "$id" "dump1 线程数"           "$td_threads" '>= 5'
  check "$id" "dump1 状态行"           "$(td_count 'java\.lang\.Thread\.State:' "$sub/thread-dump.txt")" '>= 5'
  check "$id" "dump2 线程数"           "$td2_threads" '>= 5'
  check "$id" "gc.log unified decor"  "$gc_decor"   '>= 1'
  check "$id" "jstack -l ownable 头"   "$td_ownable" '>= 1'
  case "$nn" in
    01) check "$id" "deadlock 段"  "$td_deadlock" '== 0'
        check "$id" "BLOCKED"      "$td_blocked"  '<= 0' ;;
    02) # 热点栈：hotLeaf 会被 JIT 内联，实测 dump 只剩 `MvpWorkload.hotRoot`，
        # 因此判定口径与 dump 重采模式（场景表第 7 列）保持一致：hot(Root|Mid|Leaf)。
        check "$id" "热点栈帧"     "$(has 'MvpWorkload\.hot(Leaf|Mid|Root)' "$sub/thread-dump.txt" && echo 1 || echo 0)" '== 1'
        check "$id" "零分配（stdout bytes）" "$(grep -m1 '^WORKLOAD-SUMMARY|' "$sub/stdout.txt" | tr '|' '\n' | sed -n 's/^bytes=//p')" '== 0' ;;
    03) check "$id" "JFR GC 数"    "$jfr_gc"   ">=${lb_ygc:-20}"
        check "$id" "GC Log Young" "$gc_young" ">=${lb_ygc:-20}"
        check "$id" "Full GC 不占多数" "$gc_full" "<= $gc_young" ;;
    04) check "$id" "Pause Full（显式 System.gc()）" "$gc_full" ">=${lb_pause:-2}"
        check "$id" "JFR GC 数"  "$jfr_gc" '>= 3' ;;
    05) check "$id" "JFR 分配事件" "$jfr_alloc" '>= 20'
        check "$id" "分配速率"     "$sum_alloc" ">=${lb_alloc:-50000000}" ;;
    06) check "$id" "BLOCKED 线程" "$td_blocked" ">=${lb_blocked:-1}"
        check "$id" "monitor 等待行" "$(td_count 'waiting for monitor entry' "$sub/thread-dump.txt")" '>= 1'
        # AQS 等待在 dump 里写的是 `- parking to wait for  <0x..> (a ..ReentrantLock$FairSync)`，
        # `waiting to lock` 只用于 monitor（实测首轮用后者恒 0）。
        check "$id" "AQS parking 行" "$(td_count 'parking to wait for .*ReentrantLock' "$sub/thread-dump.txt")" '>= 1'
        check "$id" "ownable 持有非 None" "$td_ownable_held" '>= 1' ;;
    07) check "$id" "死锁环段数"   "$td_deadlock" '>= 2'
        check "$id" "SUMMARY deadlock_pairs" "$sum_deadlock" '== 2'
        check "$id" "ownable 持有非 None" "$td_ownable_held" '>= 2'
        check "$id" "反例线程可见" "$(td_count '^"workload-(ordered|reentrant)' "$sub/thread-dump.txt")" '>= 3' ;;
    # 池活跃/队列用**峰值**：slowTask 3 s × 36 任务 ÷ 3 线程 = 36 s 排空，而场景跑 60 s，
    # 所以 SUMMARY 的瞬时值必然为 0（首轮实测如此）——拿它当断言只能证明采样时刻选错。
    08) check "$id" "池活跃数峰值" "$sum_pool_active_peak" ">=${lb_pool:-3}"
        check "$id" "池队列峰值"   "$sum_pool_queue_peak"  ">=${lb_queue:-10}"
        check "$id" "TIMED_WAITING 池线程" "$(td_count 'java\.lang\.Thread\.State: TIMED_WAITING' "$sub/thread-dump.txt")" '>= 1' ;;
    09) check "$id" "SUMMARY classes" "$sum_classes" '>= 600'
        # 两条路径各自要钉：只钉总数会回到首轮的错误（总数够但不是 ClassLoad）。
        check "$id" "CLASSLOAD 行 disk" "$(grep -m1 '^WORKLOAD-CLASSLOAD|' "$sub/stdout.txt" | tr '|' '\n' | sed -n 's/^disk=//p')" '>= 200'
        check "$id" "JFR ClassDefine" "$jfr_cldefine" '>= 300'
        check "$id" "JFR ClassLoad 含 jpa.diskgen" "$jfr_clload_named" '>= 200'
        check "$id" "ClassDefine 归 GeneratedLoader" "$jfr_cldef_loader" '>= 200'
        check "$id" "ClassLoadingStatistics 周期数" "$jfr_clstats" '>= 3'
        check "$id" "JFR ClassLoad"   "$jfr_clload"  ">=${lb_events:-100}" ;;
    10) check "$id" "TICK 行数"  "$ticks"    ">=${lb_ticks:-500}"
        check "$id" "JFR GC 数"  "$jfr_gc"   ">=${lb_full:-10}" ;;
  esac

  # ---------------------------------------------------------------- 体积门（README §5）
  local f size
  for f in "$sub/recording.jfr" "$sub/gc.log" "$sub/thread-dump.txt" \
           "$sub/thread-dump-2.txt" "$sub/thread-dump-l.txt" "$sub/stdout.txt"; do
    if [[ ! -s "$f" ]]; then
      echo "错误：$id 缺少产物或为空：${f##*/}" >&2
      return 1
    fi
    size="$(bytes "$f")"
    if [[ "$size" -gt $(( MAX_KIB * 1024 )) ]]; then
      echo "错误：$id 的 ${f##*/} 超过入库上限 ${MAX_KIB} KiB（$size B）。" >&2
      echo "      按 README §5 应走外部存储/LFS，或下调该场景的 JFR settings（--jfr-settings-longrun）。" >&2
      echo "      本场景**不落盘入库**，其余场景继续。"
      return 1
    fi
  done

  # ---------------------------------------------------------------- 落盘 + 脱敏 + 扫描
  mkdir -p "$jfr_dir/raw" "$gc_dir/raw" "$td_dir/raw"
  cp "$sub/recording.jfr" "$jfr_dir/raw/recording.jfr"
  for f in gc.log stdout.txt; do sanitise_text "$sub/$f" "$gc_dir/raw/$f"; done
  for f in thread-dump.txt thread-dump-2.txt thread-dump-l.txt; do
    sanitise_text "$sub/$f" "$td_dir/raw/$f"
  done
  cp "$gc_dir/raw/stdout.txt" "$jfr_dir/raw/stdout.txt"
  cp "$gc_dir/raw/stdout.txt" "$td_dir/raw/stdout.txt"
  split_expected "$id" "$jfr_dir/expected.yaml"
  split_expected "$id" "$gc_dir/expected.yaml"
  split_expected "$id" "$td_dir/expected.yaml"

  # JFR 是二进制，只能扫不能改（见 common_meta 的 sanitise_rules）。
  for f in "$jfr_dir/raw/recording.jfr" "$gc_dir/raw/gc.log" "$gc_dir/raw/stdout.txt" \
           "$td_dir/raw/thread-dump.txt" "$td_dir/raw/thread-dump-2.txt" "$td_dir/raw/thread-dump-l.txt"; do
    scan_personal "$f"
  done

  local jfr_size gc_size td_size tdl_size stdout_size
  jfr_size="$(bytes "$jfr_dir/raw/recording.jfr")"
  gc_size="$(bytes "$gc_dir/raw/gc.log")"
  td_size="$(bytes "$td_dir/raw/thread-dump.txt")"
  tdl_size="$(bytes "$td_dir/raw/thread-dump-l.txt")"
  stdout_size="$(bytes "$td_dir/raw/stdout.txt")"
  STDOUT_SHA="$(sha "$td_dir/raw/stdout.txt")"
  local jfr_sha gc_sha td_sha td2_sha tdl_sha
  jfr_sha="$(sha "$jfr_dir/raw/recording.jfr")"
  gc_sha="$(sha "$gc_dir/raw/gc.log")"
  td_sha="$(sha "$td_dir/raw/thread-dump.txt")"
  td2_sha="$(sha "$td_dir/raw/thread-dump-2.txt")"
  tdl_sha="$(sha "$td_dir/raw/thread-dump-l.txt")"

  # ---------------------------------------------------------------- meta.yaml × 3
  local jvm_args="[-Xmx192m, -XX:+UseG1GC, -XX:MaxGCPauseMillis=50, -Duser.name=jpa-fixture, -Duser.home=/home/jpa-fixture,]"
  cat >"$jfr_dir/meta.yaml" <<EOF
id: $id
type: DS-JFR
scenario: $mode
used_by: [WP-P3-004, WP-P3-005, P3 验收]
collector: jdk.JFRRecorder
collector_version: "$JDK_VERSION"
collect_command: |
  java -Xmx192m -XX:+UseG1GC -XX:MaxGCPauseMillis=50 \\
    -Duser.name=jpa-fixture -Duser.home=/home/jpa-fixture \\
    -XX:StartFlightRecording=settings=${settings}${jfr_extra},jdk.SystemProcess#enabled=false,duration=${dur}s,filename=recording.jfr,maxsize=${jfr_maxsize},disk=true \\
    -Xlog:${xlog_spec}:file=gc.log:time,uptime,level,tags \\
    -cp classes MvpWorkload --mode $mode --duration $dur --workers $workers --seed $SEED
jvm_args: $jvm_args
sampling_settings: "${settings}${jfr_extra}"
jfr_maxsize: "${jfr_maxsize}"
gc_log_tags: "${xlog_spec}"
file: raw/recording.jfr
size_bytes: $jfr_size
sha256: "$jfr_sha"
record_count: $jfr_events
format: JFR binary (chunk version 2)
structure_features:
  - "chunks: $jfr_chunks"
  - "jdk.GarbageCollection: $jfr_gc"
  - "jdk.ExecutionSample: $jfr_sample"
  - "jdk.CPULoad: $jfr_cpuload"
  - "jdk.ObjectAllocation(Sample|InNewTLAB|OutsideTLAB): $jfr_alloc"
  - "jdk.ClassLoad: $jfr_clload"
  - "jdk.ClassDefine: $jfr_cldefine"
  - "jdk.ClassLoadingStatistics: $jfr_clstats"
  - "事件总数: $jfr_events"
expected:
  - "chunk_count >= $jfr_chunks"
  - "gc_pause_count >= $jfr_gc"
  - "jdk_execution_sample_count >= $jfr_sample"
  - "jdk_object_allocation_count >= $jfr_alloc"
  - "jdk_class_load_count >= $jfr_clload"
  - "jdk_class_define_count >= $jfr_cldefine"
notes: |
  以上七条是**实测值写下的回归下界**，度量名必须与 verify.sh 的 compute_metrics
  同一套词表（曾写成「jdk.GarbageCollection >= …（实测…）」这种形式：名字不是
  度量名、尾巴还带全角注释，会直接进不了算术比较）。本场景真正的结构性
  验收断言在 expected.yaml 的 analysis_must / lower_bound，那是给人和 Agent 读的
  语义对账；本节只放能被 verify.sh 逐行执行的，两者共同成立才算验收。
  sampling_settings 里逐项 jdk.XXX#enabled=false 是为了压进 README §5 的 5 MiB
  单文件上限：实测 JFR 体积由 GC phase 事件主导（本负载 young-gc 60 s 在 profile
  下 = 8 573 455 B），换 settings=default 并不减重（仍 2.9 MB/20 s），关掉 phase 树
  后降到 444 663 B/20 s 而 jdk.GarbageCollection 仍 317 条。代价：**本样本不覆盖 GC
  phase 级事件**（由 GD-S01/02/05/06/07/08 的 profile 样本覆盖）。另外 JDK 21 没有
  内置 continuous settings（只有 default / profile / minimum），传了会 VM 初始化失败。
  跨源对齐用 correlation.run_id 与 gc.log 的 ISO 时间戳（首个 GC 行：[$gc_first]）。
  同一 JVM 进程同时产出 DS-GCLOG / DS-THREAD 样本（目录见 correlation.sibling_dirs）。
$(common_meta "workload/MvpWorkload.java")
EOF

  cat >"$gc_dir/meta.yaml" <<EOF
id: $id
type: DS-GCLOG
scenario: $mode
used_by: [WP-P3-006, WP-P3-007, P3 验收]
collector: jdk-unified-logging
collector_version: "$JDK_VERSION"
collect_command: |
  -Xlog:${xlog_spec}:file=raw/gc.log:time,uptime,level,tags
  # 与 GD-002 的差别：**不带 gc+age=trace**——场景样本最长 ${dur}s，
  # region 级 trace 会把文件推到 5 MB 入库上限之外（README §5）。
  # GD-S10 只取 [gc] 主标签（xlog_spec=gc,safepoint）：实测 600 s 下
  # -Xlog:gc* 的 phase/heap/cpu 明细达 4.2 MB，逼近上限；pause 行本身已带
  # Eden/Survivors/Heap 前后量，足够 WP-P3-006/007 的长窗口趋势对账。
jvm_args: $jvm_args
sampling_settings: null
file: raw/gc.log
size_bytes: $gc_size
sha256: "$gc_sha"
record_count: $(lines "$gc_dir/raw/gc.log")
format: JDK 9+ unified GC log (-Xlog:gc*)
structure_features:
  - "Pause 行数: ${gc_pause}（Young $gc_young / Full ${gc_full}）"
  - "safepoint 行数: $gc_safepoint"
  - "带 time/uptime decor 的行数: $gc_decor"
  - "首个 GC 行时间戳: [$gc_first]"
expected:
  - "gc_pause_count >= $gc_pause"
  - "pause_young_count >= $gc_young"
  - "pause_full_count >= $gc_full"
  - "has_unified_decor >= 1"
notes: |
  与 JFR 的 jdk.GarbageCollection=$jfr_gc 构成**跨源对账**（WP-P3-007 的一致性断言
  输入：同一进程的 GC 在两条链路上必须能对到同一个数）。
  人工核对：grep -c 'Pause Young' raw/gc.log 与 jfr summary 的 GC 行数对照。
$(common_meta "workload/MvpWorkload.java")
EOF

  cat >"$td_dir/meta.yaml" <<EOF
id: $id
type: DS-THREAD
scenario: $mode
used_by: [WP-P3-009, P3 验收]
collector: "jcmd Thread.print -l + jstack -l（并采，R-31）"
collector_version: "$JDK_VERSION"
collect_command: |
  TMPDIR=/tmp jcmd <pid> Thread.print -l > raw/thread-dump.txt      # 快照 1（t=${t1}s）
  TMPDIR=/tmp jstack -l      <pid>       > raw/thread-dump-l.txt    # 同刻，补 ownable 段
  TMPDIR=/tmp jcmd <pid> Thread.print -l > raw/thread-dump-2.txt    # 快照 2（t=${t2}s）
  # TMPDIR 必须与被采 JVM 一致（本例 /tmp），否则 attach socket 寻址失败。
jvm_args: $jvm_args
sampling_settings: null
file: raw/thread-dump.txt
size_bytes: $td_size
sha256: "$td_sha"
record_count: $td_threads
format: HotSpot thread dump (full stack + -l lock info)
extra_files:
  - { path: raw/thread-dump-2.txt, size_bytes: $(bytes "$td_dir/raw/thread-dump-2.txt"), sha256: "$td2_sha", threads: $td2_threads, purpose: "跨快照对齐（单次快照只能出候选）" }
  - { path: raw/thread-dump-l.txt, size_bytes: $tdl_size, sha256: "$tdl_sha", ownable_headers: $td_ownable, ownable_held: $td_ownable_held, purpose: "独立通道的逐线程 Locked ownable synchronizers（-l 才给，与 thread-dump.txt 互校）" }
  - { path: raw/stdout.txt, size_bytes: $stdout_size, sha256: "$STDOUT_SHA", purpose: "负载协议行（WORKLOAD-BEGIN/TICK/SUMMARY），已知答案的直接来源" }
structure_features:
  - "线程总数: $td_threads"
  - "RUNNABLE: $td_runnable / WAITING: $td_waiting / TIMED_WAITING: $td_timed / BLOCKED: $td_blocked"
  - "锁与等待行（locked/waiting to lock/parking）: $td_locked"
  - "死锁报告段（Found one Java-level deadlock）: $td_deadlock"
  - "ownable 头行数: ${td_ownable}（非 None: ${td_ownable_held}）"
  - "池指标峰值: active=$sum_pool_active_peak queue=${sum_pool_queue_peak}（SUMMARY 瞬时值 $sum_pool_active/${sum_queue}，池已排空故常为 0）"
expected:
  - "thread_count >= $td_threads"
  - "blocked_count >= $td_blocked"
  - "deadlock_sections >= $td_deadlock"
  - "ownable_held_threads >= $td_ownable_held"
notes: |
  ownable_held_threads 由同目录的 raw/thread-dump-l.txt 计算（verify.sh 会自动
  探测该文件并在 ownable_source 里写出它用的哪份）。两份都是 -l 采集，实测
  每个场景的 ownable 头数一致（GD-S06 各 24 处、GD-S07 各 21 处）；不带 -l 的
  采集才给 0 处——那种情况下必须显式记账为「通道未给该段」，不得读成「无锁持有」
  （R-31）。
  计数口径实测补充：ownable 头行带**三个空缩进**，不是顶格；用 ^Locked 锚定会让
  所有场景的 ownable 头恒 0（首轮就是这样报了 9 个假 FAIL）。同理 AQS 等待在 dump 里是「parking to wait for …
  ReentrantLock\$FairSync」，不是「waiting to lock」（后者只用于 monitor）。
  实测的计数写在这里作为**回归下界**；真正的验收断言在 expected.yaml 的
  analysis_must / analysis_must_not（含负样本：不得把有序取锁报成死锁等）。
$(common_meta "workload/MvpWorkload.java")
EOF

  # ---------------------------------------------------------------- INDEX 登记
  local env_fields="$JDK_VERSION,$JVM_IMPL,$DISTRIBUTION,$OS_NAME $OS_VERSION,$OS_ARCH"
  # 一个场景 = 3 行（同 id、不同 type）：INDEX 的唯一键是 id+type，见 README §2。
  printf '%s,DS-JFR,%s,%s,%s,%s,%s,%s,"%s","%s",self-generated,true,%s,COLLECTED\n' \
    "$id" "$mode" "${jfr_dir#"$FIXTURES/"}/raw/recording.jfr" "$jfr_size" "$jfr_sha" "$jfr_events" \
    "$env_fields" "jdk.JFRRecorder(${settings})" "chunk_count>=${jfr_chunks};gc_pause_count>=${jfr_gc};jdk_execution_sample_count>=${jfr_sample};jdk_object_allocation_count>=${jfr_alloc};jdk_class_load_count>=${jfr_clload};jdk_class_define_count>=${jfr_cldefine}" "$QUALITY" >>"$INDEX"
  printf '%s,DS-GCLOG,%s,%s,%s,%s,%s,%s,"%s","%s",self-generated,true,%s,COLLECTED\n' \
    "$id" "$mode" "${gc_dir#"$FIXTURES/"}/raw/gc.log" "$gc_size" "$gc_sha" "$(lines "$gc_dir/raw/gc.log")" \
    "$env_fields" "-Xlog:gc*,safepoint" "gc_pause_count>=${gc_pause};pause_young_count>=${gc_young};pause_full_count>=${gc_full};has_unified_decor>=1" "$QUALITY" >>"$INDEX"
  printf '%s,DS-THREAD,%s,%s,%s,%s,%s,%s,"%s","%s",self-generated,true,%s,COLLECTED\n' \
    "$id" "$mode" "${td_dir#"$FIXTURES/"}/raw/thread-dump.txt" "$td_size" "$td_sha" "$td_threads" \
    "$env_fields" "jcmd Thread.print -l + jstack -l" "thread_count>=${td_threads};blocked_count>=${td_blocked};deadlock_sections>=${td_deadlock};ownable_held_threads>=${td_ownable_held}" "$QUALITY" >>"$INDEX"
  ROWS_WRITTEN=$(( ROWS_WRITTEN + 3 ))
  TOTAL_FILES=$(( TOTAL_FILES + 6 ))
  printf '  入库：jfr=%s B gc=%s B dump=%s B(+dump2/jstack/stdout)  expected.yaml × 3\n' "$jfr_size" "$gc_size" "$td_size"
  echo
}

# ---------------------------------------------------------------- 主循环
if [[ ! -f "$INDEX" ]]; then
  echo "id,type,scenario,file,size_bytes,sha256,record_count,jdk,jvm,distribution,os,arch,collector,expected_summary,license,sanitised,quality,status" >"$INDEX"
fi

FAILED=""
RAN=0
for row in "${SCENARIO_TABLE[@]}"; do
  IFS='|' read -r nn mode dur workers settings xjargs dpat <<EOF
$row
EOF
  if ! selected "$nn"; then
    echo "-- 跳过 GD-S$nn ($mode)：不在 --only/--exclude 选定范围内"
    continue
  fi
  if [[ "$nn" == "10" ]]; then
    settings="$JFR_SETTINGS_LONGRUN"
  fi
  if [[ "$DURATION_CAP" -gt 0 ]] && [[ "$dur" -gt "$DURATION_CAP" ]]; then
    dur="$DURATION_CAP"
  fi
  RAN=$(( RAN + 1 ))
  if ! run_scenario "$nn" "$mode" "$dur" "$workers" "$settings" "$xjargs" "$dpat"; then
    FAILED="$FAILED ${nn}($mode)"
    echo "  ✗ $nn($mode) 采集失败，继续下一个场景"
    echo
  fi
done

# ---------------------------------------------------------------- 汇总
echo "== 自校验明细 =="
cat "$CHECK_LOG"
echo
echo "== 完成 =="
echo "  场景数        : ${RAN}（失败:${FAILED:- 无}）"
echo "  自校验        : ok=$CHECK_OK fail=$CHECK_BAD"
echo "  入库文件      : $TOTAL_FILES 份，登记 $ROWS_WRITTEN 行到 tests/fixtures/INDEX.csv"
echo "  run_id        : $RUN_ID"
if [[ "$QUICK" == true ]]; then
  echo "  注意          : --quick 样本 quality=CANDIDATE，只证明通路，不作为验收基线"
fi
echo "  下一步        : tests/fixtures/scripts/verify.sh"
[[ -z "$FAILED" ]] && [[ "$CHECK_BAD" -eq 0 ]]
