#!/usr/bin/env bash
#
# collect-hprof.sh —— P5 HPROF Golden Dataset 采集（GD-P10 / GD-P11 + H2~H4 规模基准）
#
# 依据：JPA-03-007 §4.1（在线获取：jcmd GC.heap_dump）、JPA-09-003 §10.3（七项元数据）、
#       JPA-08-004 §5.2/§5.3/§6.1（十项记录 + HPROF 规模表 + 不得只按文件大小定档）、
#       JPA-09-004 §7.3（H0–H4 数据集）、§7.4（十项关键实验的输入件）。
#
# 与 P4 的同构点与差别
# -------------------
# 同 P4：一次运行同时产出可互相关联的样本，采集程序、参数、原文命令行全部落盘。
# 差别（必须写清，否则是假话）：
#   1. **默认不入库**。`.gitignore` 排除 `tests/fixtures/**/raw/*.hprof`，只有
#      P5 裁定 §3 显式撤销排除的 GD-P10 目录才允许把 .hprof 落进仓库；其余档位
#      只登记 sha256 + size + 结构清单，由本脚本随时重建（POC-08 S4 的先例）。
#   2. **双 JDK 各出一份**，用来验 identifier size 两臂。但本机两个 JDK 都是
#      64 位 JVM，真实 dump 的 identifier_size 实测恒为 8 —— 32 位那臂只能由
#      `gen-synthetic-hprof.py --idsize 4` 提供。本脚本会把**实测宽度**写进
#      facts，而不是照抄计划里「双 JDK 覆盖 32/64 两臂」的说法。
#   3. **一个 JVM 内连出两份转储**（default 与 `-all`），而不是起两个进程：
#      两个独立进程的存活集本就不同，比出来的差值无法归因。
#      **臂序是本轮实测推翻的**（`jcmd <pid> help GC.heap_dump` 原文）：
#        Impact: High: ... Request a full GC unless the '-all' option is specified.
#      即 `GC.heap_dump` **不加 `-all` 会先触发一次 full GC**，垃圾被清光；
#      `-all` 才跳过该 GC、把不可达对象也写进文件。首轮实测把
#      `GC.class_histogram`（也触发 full GC）放在最前，导致两份转储对象数
#      逐字节相同、GarbageNode 一个不剩——“不可达对象”这一面被采集顺序弄掉了。
#      修正后的固定序：**all → default → class_histogram**（oracle 必须最后跑，
#      它触发的 full GC 会改变后一份转储的内容）。
#   4. 同时抓一份 `jcmd GC.class_histogram`（等价 jmap -histo）——这是本机唯一能
#      拿到的厂商级独立 oracle（裁定 §2 的第 ③ 臂），只允许复核类直方图，
#      不得拿它当 Retained Size 的对照（Rejected Alternatives 第 5 条）。
#
# 用法：tests/fixtures/scripts/collect-hprof.sh [modes=h0,h1] [outdir=tests/fixtures/hprof]
#       环境变量：KEEP_HPROF=1 把非 GD-P10 的 .hprof 也留在磁盘（默认保留，仅提示不入库）
#                 JDK21_HOME / JDK8_HOME 覆盖自动探测
#
# 幂等性：同一 mode 重复运行会**覆盖同名文件**并打印新旧 sha256；
#         换样本请分配新编号（tests/fixtures/README.md §2「版本化不得覆盖」）。
#
set -euo pipefail
# 固定 C locale：macOS 自带 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的多字节字符
# 误判为标识符字符（同 collect-jdk21.sh 的处置）。写法上统一 ${VAR} 括号。
export LC_ALL=C

MODES="${1:-h0,h1}"
OUTROOT="${2:-}"
FIXTURES="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[[ -n "$OUTROOT" ]] || OUTROOT="$FIXTURES/hprof"
SEED=20260101
WORKLOAD_SRC="$FIXTURES/workload/MemoryWorkload.java"
PLUGIN_SRC="$FIXTURES/workload/Plugin.java"
CENSUS="$FIXTURES/scripts/hprof-census.py"
GEN="$FIXTURES/scripts/gen-synthetic-hprof.py"

# 每档的堆上限与预期对象数（JPA-08-004 §6.1 的 S1/S2 分档；实达不到就记 NOT_REACHED）
xmx_for() {
  case "$1" in
    h0) echo 384m ;;
    h1) echo 1024m ;;
    h2) echo 2048m ;;
    h3) echo 4096m ;;
    h4) echo 8192m ;;
    *) echo 384m ;;
  esac
}

# 预期峰值存活堆（MiB），由 MemoryWorkload.preset() 的对象规模闭式推出：
# ChainNode 24 B / CycleNode 24 B / ParentNode 32 B / TreeNode+children[] 56 B /
# GarbageNode(含 byte[] payload) 110 B / Object[] 槽 4 B(压缩指针) /
# int[]·byte[] 按元素数 —— 不是拍脑袋，改 preset 必须同步改本表。
live_est_mib() {
  case "$1" in
    h0) echo 128 ;;
    h1) echo 96 ;;
    h2) echo 192 ;;
    h3) echo 768 ;;
    h4) echo 2304 ;;
    *) echo 128 ;;
  esac
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
fsize() { wc -c <"$1" | tr -d ' '; }

# ---------------------------------------------------------------- JDK 定位
jdk_major() { # $1 = JAVA_HOME
  [[ -x "$1/bin/java" ]] || return 1
  local raw
  raw="$("$1/bin/java" -version 2>&1 | head -1 | sed -E 's/.*version "([0-9._]+)".*/\1/')"
  # JDK 8 及更早报的是 "1.8.0_202"，主版本号在第二段；9+ 直接是 "21.0.13.1"。
  case "$raw" in
    1.*) printf '%s' "${raw#1.}" | cut -d. -f1 ;;
    *)   printf '%s' "$raw" | cut -d. -f1 ;;
  esac
}

find_jdk() { # $1 = 主版本号, $2 = 环境变量名
  local want="$1" var="$2" envval=""
  envval="${!var:-}"
  if [[ -n "$envval" ]] && [[ "$(jdk_major "$envval" 2>/dev/null || echo x)" == "$want" ]]; then
    printf '%s' "$envval"; return 0
  fi
  if [[ -x /usr/libexec/java_home ]]; then
    local detected
    # /usr/libexec/java_home 找不到时会回退默认 JDK，所以必须复核主版本号。
    if detected="$(/usr/libexec/java_home -v "$want" 2>/dev/null)" \
       && [[ "$(jdk_major "$detected" 2>/dev/null || echo x)" == "$want" ]]; then
      printf '%s' "$detected"; return 0
    fi
  fi
  local cand
  for cand in /Library/Java/JavaVirtualMachines/*/Contents/Home \
              /opt/homebrew/opt/openjdk@"$want"/libexec/openjdk.jdk/Contents/Home \
              /usr/local/opt/openjdk@"$want" "$HOME/.sdkman/candidates/java/current"; do
    if [[ "$(jdk_major "$cand" 2>/dev/null || echo x)" == "$want" ]]; then
      printf '%s' "$cand"; return 0
    fi
  done
  return 1
}

JDK21="$(find_jdk 21 JDK21_HOME || true)"
JDK8="$(find_jdk 8 JDK8_HOME || true)"
[[ -n "$JDK21" ]] || { echo "[FATAL] 未找到 JDK 21（HPROF 主采集臂）" >&2; exit 1; }
if [[ -z "$JDK8" ]]; then
  echo "[WARN] 未找到 JDK 8：identifier size 的真实双臂退化为单臂，合成件 --idsize 4 仍覆盖" >&2
fi
echo "JDK21=$JDK21 ($(${JDK21}/bin/java -version 2>&1 | head -1))"
[[ -n "$JDK8" ]] && echo "JDK8 =$JDK8 ($(${JDK8}/bin/java -version 2>&1 | head -1))" || true

# ---------------------------------------------------------------- 资源预检
# POC-08 §S4 的先例：宁可开工前判定 NOT_REACHED，也不要在跑一半时撞限给出半截数字。
total_ram_bytes() { sysctl -n hw.memsize 2>/dev/null || echo 0; }
avail_disk_kb() { df -k . | awk 'NR==2 {print $4}'; }
mem_free_bytes() {
  # 空闲 = (free + inactive + speculative) 页；只用 free 会把可回收的算成不够。
  python3 - <<'PY' 2>/dev/null || echo 0
import re, subprocess
out = subprocess.run(["vm_stat"], capture_output=True, text=True).stdout
page = int(re.search(r"page size of (\d+) bytes", out).group(1))
def field(name):
    m = re.search(name + r":\s+(\d+)\.", out)
    return int(m.group(1)) if m else 0
print((field("Pages free") + field("Pages inactive") + field("Pages speculative")) * page)
PY
}

precheck() { # $1 = mode
  local mode="$1" live need_ram need_disk free_ram free_disk
  # 预算模型：RAM = 峰值存活 × 2（GC 余量）+ 768 MiB（Metaspace/线程/代码缓存）；
  #           DISK = 峰值存活 × 1.3 + 128 MiB（HPROF 除对象外还有 UTF8/LOAD_CLASS/类记录）。
  # **为何不用 -Xmx 推 RAM**：-Xms64m 起步下 -Xmx 只是上限而非提交量，
  # 按 -Xmx 判定会把明明跑得动的 h3/h4 误判成 NOT_REACHED——那是**假降级**，
  # 违背「达不到才记 NOT_REACHED」的原意（POC-08 §5 要求的是如实判定，不是保守拒跑）。
  live=$(( $(live_est_mib "$mode") * 1024 * 1024 ))
  need_ram=$(( live * 2 + 768 * 1024 * 1024 ))
  need_disk=$(( live * 13 / 10 + 128 * 1024 * 1024 ))
  free_ram="$(mem_free_bytes)"
  free_disk=$(( $(avail_disk_kb) * 1024 ))
  if (( need_ram > free_ram )); then
    echo "PRECHECK $mode RAM=NOT_REACHED need=$((need_ram/1024/1024))MiB free=$((free_ram/1024/1024))MiB"
    return 1
  fi
  if (( need_disk > free_disk )); then
    echo "PRECHECK $mode DISK=NOT_REACHED need=$((need_disk/1024/1024))MiB avail=$((free_disk/1024/1024))MiB"
    return 1
  fi
  echo "PRECHECK $mode live_est=$((live/1024/1024))MiB xmx=$(xmx_for "$mode") RAM=OK need=$((need_ram/1024/1024))MiB free=$((free_ram/1024/1024))MiB DISK=OK need=$((need_disk/1024/1024))MiB avail=$((free_disk/1024/1024))MiB"
  return 0
}

# jcmd 在 macOS + JDK 21 上会抛
#   com.sun.tools.attach.AttachNotSupportedException: pid: N, state is not ready
#   to participate in attach handshake!
# ——attach listener 还没进入 READY（实测同一个 JVM 的第一次 jcmd 成功、
# 第二个进程的 jcmd 直接失败）。这是可重试的时序问题，不是 workload 失败；
# 不重试会把「采集手段噪声」误记成「数据集做不到」，污染 H 档结论。
jcmd_try() { # $1=jdk $2=pid $3=输出文件 其余=jcmd 参数
  local jdk="$1" pid="$2" out="$3"; shift 3
  local attempt last=""
  for attempt in 1 2 3 4 5 6 7 8; do
    if last="$("$jdk/bin/jcmd" "$pid" "$@" 2>&1)"; then
      printf '%s\n' "$last" >"$out"
      return 0
    fi
    if printf '%s' "$last" | grep -q 'AttachNotSupportedException\|state is not ready'; then
      sleep 2
      continue
    fi
    break
  done
  printf '%s\n' "$last" >"$out"
  return 1
}

# ---------------------------------------------------------------- 编译
# 用 JDK 21 的 javac 以 --release 8 产出**单一份** class 文件（version 52），
# 两个 JDK 都能加载；否则 JDK 8 读不了 v65，双臂的图形状就会不一致。
CLASSDIR="$FIXTURES/workload/classes"
mkdir -p "$CLASSDIR" "$OUTROOT"
"$JDK21/bin/javac" -J-Duser.language=en -J-Duser.country=US \
    --release 8 -nowarn -d "$CLASSDIR" "$PLUGIN_SRC" "$WORKLOAD_SRC"
echo "compiled -> $CLASSDIR"

# 目录名即夹具编号（INDEX.csv 的 file 列引用这些路径，改名必须同步改表）。
dir_for() {
  case "$1" in
    h0) echo GD-P10-jdk21-macos-aarch64-small ;;
    h1) echo GD-P11-jdk21-macos-aarch64-medium ;;
    *)  echo POC-04-scale-$1 ;;
  esac
}

# ---------------------------------------------------------------- 采集
FACTS="$OUTROOT/facts.tsv"
: >"$FACTS"
printf 'mode\tjdk\tdump\tbytes\tsha256\tidentifier_size\tobjects\tedges\troots\tunreachable\tstatus\n' >>"$FACTS"

collect_jvm() { # $1=mode $2=jdk $3=label $4=变体列表（默认 "default all"）
  local mode="$1" jdk="$2" label="$3" variants="${4:-default all}"
  local xmx pid logfile release dir summary jpid
  xmx="$(xmx_for "$mode")"
  dir="$OUTROOT/$(dir_for "$mode")"
  mkdir -p "$dir/raw"
  release="$TMP/release.$mode.$label"
  logfile="$TMP/stdout.$mode.$label"

  if ! precheck "$mode" | tee -a "$OUTROOT/precheck.log"; then
    echo "COLLECT-SKIP mode=$mode jdk=$label status=NOT_REACHED"
    record_zero "$mode" "$label" default NOT_REACHED
    record_zero "$mode" "$label" all NOT_REACHED
    return 0
  fi

  # 每个 (mode, jdk) 一个独立进程：上一档残留的堆会影响 class_histogram 基线。
  "$jdk/bin/java" -Xmx"$xmx" -Xms64m -XX:+HeapDumpOnOutOfMemoryError \
      -cp "$CLASSDIR" MemoryWorkload "$mode" "$release" >"$logfile" 2>&1 &
  jpid=$!
  pid=""
  for _ in $(seq 1 1200); do
    if [[ -s "$logfile" ]]; then
      pid="$(sed -n 's/^WORKLOAD-READY|pid=\([0-9]*\).*/\1/p' "$logfile" | head -1)"
      [[ -n "$pid" ]] && break
    fi
    sleep 0.5
  done
  if [[ -z "$pid" ]]; then
    echo "[WARN] mode=$mode jdk=$label 未进入 READY（建图失败或超时）" >&2
    kill "$jpid" 2>/dev/null || true
    for v in $variants; do record_zero "$mode" "$label" "$v" FAILED; done
    return 0
  fi
  # READY 后稍等，给 attach listener 一点初始化时间（配合 jcmd_try 的重试）。
  sleep 1

  local v
  local -a logarg
  # 固定臂序：all（不 GC，含不可达）→ default（触发 full GC，仅存活）→ 直方图。
  for v in all default; do
    [[ " $variants " == *" $v "* ]] || continue
    logarg=()
    [[ "$v" == "all" ]] && logarg=(-all)
    # jcmd GC.heap_dump 遇到已存在的目标文件会直接报错（JDK 21 才加了 -overwrite，
    # JDK 8 不认识该选项），所以统一先删目标而不传 -overwrite，保持双 JDK 同形。
    rm -f "$dir/raw/heap-${label}-${v}.hprof"
    if jcmd_try "$jdk" "$pid" "$dir/raw/heap-dump-${label}-${v}.log" \
         GC.heap_dump "${logarg[@]+"${logarg[@]}"}" "$dir/raw/heap-${label}-${v}.hprof"; then
      chmod 644 "$dir/raw/heap-${label}-${v}.hprof" 2>/dev/null || true
      record_facts "$mode" "$label" "$v" "$dir/raw/heap-${label}-${v}.hprof" "$dir"
    else
      record_zero "$mode" "$label" "$v" FAILED
    fi
  done

  # 活体 oracle（裁定 §2 第 ③ 臂）：只允许复核类直方图，不得当 Retained 的对照。
  # **必须排在两份转储之后**：GC.class_histogram 会触发 full GC，提前跑就把
  # 不可达对象清掉了（首轮实测的真相）。
  jcmd_try "$jdk" "$pid" "$dir/raw/class-histogram-${label}.txt" GC.class_histogram || \
    echo "[WARN] jcmd GC.class_histogram 失败（$label ${mode}）" >&2

  touch "$release"
  wait "$jpid" 2>/dev/null || true
  summary="$(grep '^WORKLOAD|' "$logfile" | tail -1 || true)"
  printf '%s\n' "$summary" >"$dir/raw/workload-summary-${label}.txt"
  cp "$logfile" "$dir/raw/workload-stdout-${label}.log" 2>/dev/null || true
}

record_zero() { # $1=mode $2=label $3=variant $4=status
  printf '%s\t%s\t%s\t0\t\t0\t0\t0\t0\t0\t0\t%s\n' "$1" "$2" "$3" "$4" >>"$FACTS"
  echo "$4 mode=$1 jdk=$2 variant=$3"
}

record_facts() { # $1=mode $2=label $3=variant $4=dump $5=dir
  local mode="$1" label="$2" variant="$3" dump="$4" dir="$5"
  if [[ ! -s "$dump" ]]; then
    record_zero "$mode" "$label" "$variant" FAILED
    return 0
  fi
  local tag ident objects edges roots unreach metrics light=""
  # 千万对象以上用 --light：实测全图模式对 2.3 GB / 2 140 万对象的 dump
  # 峰值 RSS 到 9.1 GB（16 GiB 机器上进交换风暴）。JPA-08-004 §5.3 要求的
  # 四维（对象/边/大小/Root）light 全部覆盖；可达性维**不输出**而不是输 0。
  case "$mode" in h3|h4) light="--light" ;; esac
  tag="$(fsize "$dump")"
  metrics="$(python3 "$CENSUS" $light "$dump" 2>/dev/null || true)"
  ident="$(printf '%s\n' "$metrics" | awk -F'|' '$1=="hprof_identifier_size"{print $2}')"
  objects="$(printf '%s\n' "$metrics" | awk -F'|' '$1=="hprof_object_count"{print $2}')"
  edges="$(printf '%s\n' "$metrics" | awk -F'|' '$1=="hprof_reference_edge_count"{print $2}')"
  roots="$(printf '%s\n' "$metrics" | awk -F'|' '$1=="hprof_root_count"{print $2}')"
  unreach="$(printf '%s\n' "$metrics" | awk -F'|' '$1=="hprof_unreachable_object_count"{print $2}')"
  printf '%s\n' "$metrics" >"$dir/raw/census-${label}-${variant}-metrics.txt"
  python3 "$CENSUS" $light --facets "$dump" >"$dir/raw/census-${label}-${variant}-facets.txt" 2>&1 || true
  python3 "$CENSUS" $light --histogram 60 "$dump" >"$dir/raw/census-${label}-${variant}-histogram.txt" 2>&1 || true
  python3 "$CENSUS" $light --json "$dump" >"$dir/raw/census-${label}-${variant}.json" 2>&1 || true
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$mode" "$label" "$variant" "$tag" "$(sha "$dump")" "${ident:-0}" "${objects:-0}" \
    "${edges:-0}" "${roots:-0}" "${unreach:-NOT_MEASURED}" "COLLECTED" >>"$FACTS"
  echo "COLLECTED mode=$mode jdk=$label variant=$variant bytes=$tag idsize=${ident:-?} objects=${objects:-?} edges=${edges:-?} roots=${roots:-?} unreachable=${unreach:-?}"
}

IFS=',' read -r -a MODE_LIST <<<"$MODES"
for mode in "${MODE_LIST[@]}"; do
  [[ -n "$mode" ]] || continue
  # GD-P10 / GD-P11：双 JDK × 双变体（格式与可达性两轴的差异都在夹具里留证）。
  # h2~h4（POC-04 §7.3 规模基准）：只出 JDK 21 的 default 单份——规模档要的是
  # 解析吞吐与内存曲线，不是格式差异，四份 GB 级重复件只吃磁盘不加证据。
  if [[ "$mode" == "h0" || "$mode" == "h1" ]]; then
    collect_jvm "$mode" "$JDK21" jdk21 "default all"
    [[ -n "$JDK8" ]] && collect_jvm "$mode" "$JDK8" jdk8 "default all"
  else
    collect_jvm "$mode" "$JDK21" jdk21 "default"
  fi
done

# ---------------------------------------------------------------- 合成件（真值内生臂）
SYN="$OUTROOT/synthetic"
mkdir -p "$SYN"
python3 "$GEN" --outdir "$SYN" --idsize 8
python3 "$GEN" --outdir "$SYN" --idsize 4
for f in "$SYN"/synthetic-h0-id8.hprof "$SYN"/synthetic-h0-id4.hprof; do
  echo "SYNTHETIC $(basename "$f") bytes=$(fsize "$f") sha256=$(sha "$f")"
  python3 "$CENSUS" "$f" --check "${f%.hprof}.expected.yaml" | tail -1
done

echo
echo "== facts.tsv =="
cat "$FACTS"
echo
echo "提示：除 GD-P10 之外的 .hprof 受 .gitignore 排除，入库状态请用"
echo "      git ls-files tests/fixtures/hprof 复算（P4 PD-14 教训），不要凭印象宣称已入库。"
