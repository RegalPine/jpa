#!/usr/bin/env bash
#
# collect-gc-variants.sh —— GC Log **版本 × 收集器**适配矩阵样本采集（GD-V1 ~ GD-V6）
#
# 为什么要有这个脚本（JPA-09-002 WP-P3-006、计划 §9）：
#   GC Log 的解析难度全在「同一个语义在不同 JDK/不同收集器下写成不同字样」。
#   GD-S 段的十份样本全是 **JDK 21 + G1 + unified**，于是解析器的版本矩阵只有
#   一个格子被真实数据证明过，其余格子是「代码里写了、没人验过」。本脚本把
#   能在这台机器上真实产生的格子补齐：
#
#     臂          Legacy(JDK 8)              Unified(JDK 21)
#     G1          GD-V2                      GD-002 / GD-S03 / GD-S04（已在库）
#     Parallel    GD-V1                      GD-V3
#     ZGC         —（8 无此收集器）          GD-V4
#     Shenandoah  —（8 无此收集器）          GD-V5
#     Serial      —（默认即 Serial，未单采） GD-V6
#
#   JDK 9-10 / 11 / 17 三档**本机没有 JVM**（`/Library/Java/JavaVirtualMachines`
#   只有 temurin-21 与 jdk1.8.0_202）⇒ 按 JPA-09-001 §11 的口径如实记限制，
#   不用手写样本冒充（README §2.6 禁止 synthetic 充当解析器正确性验收依据）。
#
# 每份样本只产 gc.log（不产 JFR/Thread Dump）：矩阵要证的是「语法适配」，
# 与同源三件套的关联验收属 GD-S 段职责，重复采集只会把体积花在无关产物上。
#
# 用法：
#   tests/fixtures/scripts/collect-gc-variants.sh              # 全 6 臂
#   tests/fixtures/scripts/collect-gc-variants.sh --only V4,V5 # 只采指定臂
#   tests/fixtures/scripts/collect-gc-variants.sh --duration 20
#   可选：--keep-large（默认单文件超 5120 KiB 拒收，同 collect-scenarios.sh）
#
# 退出码：0 = 全部臂采集并通过自校验；1 = 环境或断言失败；64 = 参数错误。
#
set -euo pipefail
# 固定 C locale：macOS 自带 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的多字节
# 字符误判为标识符字符（collect-scenarios.sh 同一坑）。
export LC_ALL=C

FIXTURES="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKLOAD_SRC="$FIXTURES/workload/MvpWorkload.java"
INDEX="$FIXTURES/INDEX.csv"

SEED=20261201
DURATION=15
MAX_KIB=5120
ONLY=""

usage() { sed -n '2,40p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --only)       ONLY="${2:-}"; shift 2 ;;
    --duration)   DURATION="${2:-15}"; shift 2 ;;
    --max-kib)    MAX_KIB="${2:-5120}"; shift 2 ;;
    -h|--help)    usage; exit 0 ;;
    *) echo "错误：未知参数 $1" >&2; usage >&2; exit 64 ;;
  esac
done

lower() { printf '%s' "$1" | tr 'A-Z' 'a-z'; }
sha()   { shasum -a 256 "$1" | cut -d' ' -f1; }
bytes() { wc -c <"$1" | tr -d ' '; }
lines() { wc -l <"$1" | tr -d ' '; }

# ---------------------------------------------------------------- 矩阵定义
# 字段：臂编号|JDK 主版|收集器标签|JVM 参数|格式|期望关键字（自校验用）
VARIANTS=(
  "V1|8|parallel|-XX:+UseParallelGC|legacy|[GC "
  "V2|8|g1|-XX:+UseG1GC|legacy|[GC pause"
  "V3|21|parallel|-XX:+UseParallelGC|unified|Pause Young"
  "V4|21|zgc|-XX:+UseZGC|unified|Pause Mark"
  "V5|21|shenandoah|-XX:+UseShenandoahGC|unified|Pause Init Mark"
  "V6|21|serial|-XX:+UseSerialGC|unified|Pause Young"
)

# ---------------------------------------------------------------- JDK 定位
jdk_home_for() { # $1 = 主版本号
  local major="$1" candidate pattern
  # JDK 8 的 `java -version` 写的是 "1.8.0_202"，不特判就会永远认不出。
  if [[ "$major" == "8" ]]; then pattern='version "1\.8'; else pattern="version \"$major(\.|_)"; fi
  for candidate in \
    /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home \
    /Library/Java/JavaVirtualMachines/openjdk-21*/Contents/Home \
    /opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home; do
    [[ -x "$candidate/bin/java" ]] || continue
    if "$candidate/bin/java" -version 2>&1 | head -1 | grep -qE "$pattern"; then
      printf '%s' "$candidate"; return 0
    fi
  done
  for candidate in /Library/Java/JavaVirtualMachines/*/Contents/Home; do
    [[ -x "$candidate/bin/java" ]] || continue
    if "$candidate/bin/java" -version 2>&1 | head -1 | grep -qE "$pattern"; then
      printf '%s' "$candidate"; return 0
    fi
  done
  return 1
}

JAVA21="$(jdk_home_for 21 || true)"
JAVA8="$(jdk_home_for 8 || true)"
if [[ -z "$JAVA21" ]]; then
  echo "错误：未找到 JDK 21，矩阵的 Unified 臂无从采集。" >&2
  exit 1
fi

OS_NAME="$(uname -s)"; OS_VERSION="$(sw_vers -productVersion 2>/dev/null || uname -r)"
RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)"
GENERATED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

echo "== GC Log 版本矩阵采集 =="
echo "  JDK 21      : ${JAVA21:-缺失}"
echo "  JDK 8       : ${JAVA8:-缺失（Legacy 臂将跳过）}"
echo "  时长/臂     : ${DURATION}s   入库上限 ${MAX_KIB} KiB   run_id=$RUN_ID"
echo

# ---------------------------------------------------------------- 编译
COLLECT_DIR="/tmp/jpa-gv-collect.$$"
TMP="$(mktemp -d)"
trap 'rm -rf "$COLLECT_DIR" "$TMP"' EXIT
mkdir -p "$COLLECT_DIR/classes"
# --release 8：Legacy 臂要跑在 JDK 8 上，字节码必须 v52。
if ! "$JAVA21/bin/javac" -nowarn --release 8 -d "$COLLECT_DIR/classes" "$WORKLOAD_SRC" 2>"$TMP/javac.err"; then
  echo "错误：MvpWorkload.java 编译失败" >&2
  cat "$TMP/javac.err" >&2
  exit 1
fi

# ---------------------------------------------------------------- 个人信息
PERSONAL_PATTERNS=()
[[ -n "${USER:-}" ]] && PERSONAL_PATTERNS+=("$USER")
PERSONAL_PATTERNS+=("$HOME" '/Users/')
HOSTNAME_SHORT="$(hostname -s 2>/dev/null || echo unknown-host)"
if [[ ${#HOSTNAME_SHORT} -ge 4 ]] && LC_ALL=C printf '%s' "$HOSTNAME_SHORT" | grep -q '[A-Za-z]'; then
  PERSONAL_PATTERNS+=("$HOSTNAME_SHORT")
fi
sanitise_text() { # $1 = 输入, $2 = 输出
  LC_ALL=C sed -e "s#$HOME#<HOME>#g" -e "s#$COLLECT_DIR#<COLLECT>#g" "$1" >"$2"
}
scan_personal() { # $1 = 文件
  local pat
  for pat in "${PERSONAL_PATTERNS[@]}"; do
    if LC_ALL=C grep -qF -- "$pat" "$1"; then
      echo "错误：样本 $1 仍含个人信息（命中模式「${pat}」），拒收入库。" >&2
      exit 1
    fi
  done
}

reject_existing() { # $1 = 目录（README §2.4 不得覆盖）
  if [[ -e "$1/raw/gc.log" || -e "$1/meta.yaml" ]]; then
    echo "错误：$1 已存在，Golden Dataset 不得覆盖历史版本（JPA-08-004 §5.3）。" >&2
    exit 1
  fi
}

# ---------------------------------------------------------------- 采集主循环
ROWS_WRITTEN=0
TOTAL_BYTES=0
declare -a SUMMARY_ROWS=()

for spec in "${VARIANTS[@]}"; do
  IFS='|' read -r arm major collector flags format expect <<<"$spec"
  if [[ -n "$ONLY" ]] && ! printf '%s' ",$ONLY," | grep -qi ",$arm,"; then continue; fi

  home_var="JAVA$major"
  home="${!home_var:-}"
  if [[ -z "$home" ]]; then
    echo "-- ${arm}（jdk$major/${collector}）跳过：本机无该 JDK"
    SUMMARY_ROWS+=("$arm SKIPPED no-jdk")
    continue
  fi

  arch="$("$home/bin/java" -version 2>&1 | grep -oE '64-Bit|arm|aarch64|x86_64' | head -1 || true)"
  # JDK 8 在本机只有 x86_64 发行版，靠 Rosetta 运行 ⇒ 架构按 JVM 自报记，
  # 并在 meta.yaml 里声明「不代表真实 x86 硬件行为」（计划 §6 硬约束）。
  if [[ "$major" == "8" ]]; then OS_ARCH="x86_64"; ROSETTA=true; else OS_ARCH="$(uname -m)"; ROSETTA=false; fi
  jdk_version="$("$home/bin/java" -version 2>&1 | head -1 | sed -E 's/.*version "([^"]+)".*/\1/')"
  distribution="unknown"
  case "$("$home/bin/java" -version 2>&1 | tr '\n' ' ')" in
    *Temurin*|*Adoptium*) distribution=Temurin ;;
    *Java\(TM\)*SE*)      distribution="Oracle JDK" ;;
    *Homebrew*)           distribution="Homebrew OpenJDK" ;;
  esac

  dir="$FIXTURES/gclog/GD-$arm-jdk$major-$(lower "$OS_NAME")-$OS_ARCH-$collector"
  reject_existing "$dir"
  mkdir -p "$dir/raw"
  gc_file="$dir/raw/gc.log"
  sub="$COLLECT_DIR/run-$arm"
  mkdir -p "$sub"
  ln -s "$COLLECT_DIR/classes" "$sub/classes"

  echo "-- ${arm}（jdk$major/$collector/${format}）采集中 …"
  # GC 日志必须落文件：Legacy 走 -Xloggc，Unified 走 -Xlog 的 file= 字段。
  # 不用 stdout 重定向——JVM 的行缓冲会让日志与 stdout 协议行混在一起。
  (
    cd "$sub"
    if [[ "$format" == "legacy" ]]; then
      env -i PATH=/usr/bin:/bin HOME="$sub" TMPDIR=/tmp \
        "$home/bin/java" $flags -Xmx256m \
        -Xloggc:"$gc_file" -XX:+PrintGCDetails -XX:+PrintGCTimeStamps -XX:+PrintGCCause \
        -cp classes MvpWorkload --mode young-gc --duration "$DURATION" --workers 4 --seed "$SEED" \
        >"$TMP/stdout-$arm.txt" 2>&1
    else
      env -i PATH=/usr/bin:/bin HOME="$sub" TMPDIR=/tmp \
        "$home/bin/java" $flags -Xmx256m \
        -Xlog:gc*,safepoint:file="$gc_file":time,uptime,level,tags \
        -cp classes MvpWorkload --mode young-gc --duration "$DURATION" --workers 4 --seed "$SEED" \
        >"$TMP/stdout-$arm.txt" 2>&1
    fi
  ) || {
    echo "   负载非零退出，stdout/stderr 尾部如下：" >&2
    tail -5 "$TMP/stdout-$arm.txt" >&2
    exit 1
  }

  [[ -s "$gc_file" ]] || { echo "错误：$gc_file 为空，$arm 采集失败" >&2; exit 1; }
  sanitise_text "$gc_file" "$TMP/clean-$arm.log" && mv "$TMP/clean-$arm.log" "$gc_file"
  scan_personal "$gc_file"
  sanitise_text "$TMP/stdout-$arm.txt" "$dir/raw/stdout.txt"
  scan_personal "$dir/raw/stdout.txt"

  size="$(bytes "$gc_file")"
  if (( size > MAX_KIB * 1024 )); then
    echo "错误：$gc_file 达 $size B，超入库上限 $((MAX_KIB * 1024)) B（README §5）。" >&2
    exit 1
  fi

  # ---------------------------------------------------------------- 自校验
  # 三个计数与 scripts/verify.sh 的同名 key **逐字同式**：本脚本拿它们算下界，
  # verify.sh 拿同一个定义复核。两边定义不一致时，写出来的条件不是「松」而是
  # 「没人校得上」，这比没有条件更危险。
  pause_collector="$(grep -cE 'GC\([0-9]+\) Pause .*[0-9]\.[0-9]+ms$' "$gc_file" || true)"
  pause_legacy="$(grep -cE '\[(Full )?GC ' "$gc_file" || true)"
  pause_total=$((pause_collector + pause_legacy))
  decorated="$(grep -cE '^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T|^\[[0-9]+\.[0-9]+s\]' "$gc_file" || true)"
  unparsed="$(awk '
    /^[[:space:]]*$/ { next }
    /^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T/ { next }
    /^\[[0-9]+\.[0-9]+s\]/ { next }
    /^\[[^]]*\][[:space:]]*[0-9]+\.[0-9]+:/ { next }
    /^[0-9]+\.[0-9]+:[[:space:]]*\[/ { next }
    /\[(Full )?GC / { next }
    { n++ } END { print n + 0 }' "$gc_file")"
  if ! grep -qF -- "$expect" "$gc_file"; then
    echo "错误：$arm 的 GC 日志里没有期望关键字「${expect}」，收集器可能没生效。" >&2
    grep -m 5 'Using\|Pause\|GC(' "$gc_file" >&2 || true
    exit 1
  fi
  # 每臂的最低门槛：至少 3 次可测回收。低于此值说明负载没有真正压到该收集器，
  # 收下这份样本只会让矩阵「有格子没数据」。
  if (( pause_total < 3 )); then
    echo "错误：$arm 只有 $pause_total 条回收记录（门槛 3），不足以证明语法适配。" >&2
    exit 1
  fi

  floor_pause=$((pause_total - pause_total / 10 - 1))
  (( floor_pause >= 1 )) || floor_pause=1
  floor_legacy=$((pause_legacy - pause_legacy / 10 - 1))
  (( floor_legacy >= 0 )) || floor_legacy=0
  ceil_unparsed=$((unparsed + unparsed / 5 + 1))
  floor_decor=$((decorated - decorated / 10 - 1))
  (( floor_decor >= 0 )) || floor_decor=0

  sha256="$(sha "$gc_file")"
  out_sha="$(sha "$dir/raw/stdout.txt")"
  total_lines="$(lines "$gc_file")"
  # 断言先算一份，meta.yaml 的 `expected:`（A 类）与 INDEX.csv 的 `expected_summary`
  # （B 类）共用它：两份写成不同的下界，红的时候就分不清是样本退化还是登记表说谎。
  # 条件只用 verify.sh 已实现的 key。Legacy 臂不写 `Pause Young`，因此
  # gc_pause_count 对它是 0——只断 legacy_pause_count，否则得到的是一个恒真条件。
  if [[ "$format" == "legacy" ]]; then
    expected="legacy_pause_count>=${floor_pause};unparsed_line_count<=${ceil_unparsed}"
  else
    expected="collector_pause_count>=${floor_pause};has_unified_decor>=${floor_decor};unparsed_line_count<=${ceil_unparsed}"
  fi
  expected_list=""
  old_ifs="$IFS"
  IFS=';'
  for term in $expected; do
    if [[ -z "$expected_list" ]]; then
      expected_list="  - \"${term}\""
    else
      expected_list="${expected_list}
  - \"${term}\""
    fi
  done
  IFS="$old_ifs"
  mkdir -p "$dir"
  cat >"$dir/meta.yaml" <<EOF
version: 1
id: GD-$arm
type: DS-GCLOG
scenario: gc-variant-$collector
source: self-generated
purpose: GC Log 版本 × 收集器适配矩阵（JPA-09-002 WP-P3-006）
jdk_distribution: "$distribution"
jdk_version: "$jdk_version"
jvm_impl: HotSpot
os_name: "$OS_NAME"
os_version: "$OS_VERSION"
os_arch: "$OS_ARCH"
generated_at: "$GENERATED_AT"
format: "$format"
collector: $collector
jvm_flags: "$flags -Xmx256m $( [[ "$format" == legacy ]] && echo '-Xloggc + PrintGCDetails/PrintGCTimeStamps/PrintGCCause' || echo '-Xlog:gc*,safepoint:time,uptime,level,tags' )"
duration_s: $DURATION
workload_mode: young-gc
workload_seed: $SEED
used_by: [WP-P3-006, WP-P3-007, P3 验收]
file: raw/gc.log
size_bytes: $size
sha256: "$sha256"
line_count: $total_lines
expected:
$expected_list
quality: VERIFIED
verified_by: scripts/verify.sh
license: self-generated
sanitised: true
contains_personal_data: false
rosetta: $ROSETTA
caveats:
  - "rosetta=${ROSETTA}：$( [[ "$ROSETTA" == true ]] && echo 'JDK 8 为 x86_64 发行版，经 Rosetta 运行，不代表真实 x86 硬件行为（JPA-09-001 §6）' || echo '原生 arm64 运行' )"
  - "本机无 JDK 9/10/11/17 ⇒ 该三档的 Unified 早期/中期语法未在真实 JVM 上验证（JPA-09-001 §11 记限制）"
correlation:
  run_id: "$RUN_ID"
  stdout_sha256: "$out_sha"
EOF

  # ---------------------------------------------------------------- INDEX 登记
  scenario="gc-$collector"
  if [[ ! -f "$INDEX" ]]; then
    echo "id,type,scenario,file,size_bytes,sha256,record_count,jdk,jvm,distribution,os,arch,collector,expected_summary,license,sanitised,quality,status" >"$INDEX"
  fi
  if grep -q "^GD-$arm,DS-GCLOG," "$INDEX"; then
    echo "错误：INDEX.csv 已有 GD-$arm 的 DS-GCLOG 行，不得重复登记。" >&2
    exit 1
  fi
  # `os` 列写的是「Darwin 26.6.2」这种带空格不含逗号的值，不能加引号：
  # 在双引号包裹的 printf 格式串里再写 `"` 会把串提前掉断（首轮实测行被截成 11 列）。
  printf '%s\n' "GD-$arm,DS-GCLOG,$scenario,gclog/$(basename "$dir")/raw/gc.log,$size,$sha256,$total_lines,$jdk_version,HotSpot,$distribution,$OS_NAME $OS_VERSION,$OS_ARCH,$collector,\"$expected\",self-generated,true,VERIFIED,COLLECTED" >>"$INDEX"

  ROWS_WRITTEN=$((ROWS_WRITTEN + 1))
  TOTAL_BYTES=$((TOTAL_BYTES + size))
  SUMMARY_ROWS+=("$arm OK jdk$major/$collector pause=$pause_total legacy=$pause_legacy unparsed=$unparsed")
done

echo
echo "== 采集结果 =="
for row in "${SUMMARY_ROWS[@]}"; do echo "  $row"; done
echo "  入库行数: $ROWS_WRITTEN  合计 $TOTAL_BYTES B"
