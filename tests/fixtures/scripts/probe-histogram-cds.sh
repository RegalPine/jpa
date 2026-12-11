#!/usr/bin/env bash
# probe-histogram-cds.sh —— 验证 `[I` 单点差异（census 1915 vs jcmd 1134）的结构性假设
#
# 已知事实（probe-histogram-pair.sh + GD-P10 实测，两次独立采集数字完全一致）：
#   census(default 文件) [I 总数 1915，其中文件根可达 546 / 根不可达 1369
#   jcmd GC.class_histogram(live) [I = 1134
#   jcmd GC.class_histogram -all  [I = 2928 ≈ census(-all 文件) 2943（差 15，命令间隔的正常抖动）
#   `[B` 两臂完全相等（9234/9234、9231/9231）——所以差异不是「census 多算了数组」这种粗错。
# 1134 既不等于 1915 也不等于 546 ⇒ 「可达性口径」解释不了它；而两次运行差值恒等于 781
# ⇒ 更像一类**结构性对象**，不是采样抖动。
#
# 假设：这些 int[] 是 CDS 归档堆（JDK 19+ 的 archive heap region）里的对象。
#   heap dump 会把归档对象一并写出，而 class histogram 的堆遍历不含归档区。
# 判据：同一负载加 `-Xshare:off` 重跑，若 census − jcmd 的差值消失或大幅缩小，
#   假设成立；若仍是 781，假设被证伪，报告里就只能写「已复现、未归因」。
set -uo pipefail
export LC_ALL=C
cd "$(dirname "$0")/../../.."
ROOT=tests/fixtures/hprof/probe-histogram-cds
RAW="$ROOT/raw"
mkdir -p "$RAW"
JDK=/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home
CENSUS=tests/fixtures/scripts/hprof-census.py
CLASSDIR=tests/fixtures/workload/classes
RELEASE="$ROOT/release"
rm -f "$RELEASE"

"$JDK/bin/java" -Xshare:off -Xmx384m -Xms64m -cp "$CLASSDIR" MemoryWorkload h0 "$RELEASE" \
    >"$RAW/workload-stdout.log" 2>&1 &
jpid=$!
pid=""
for _ in $(seq 1 600); do
  pid="$(sed -n 's/^WORKLOAD-READY|pid=\([0-9]*\).*/\1/p' "$RAW/workload-stdout.log" | head -1)"
  [[ -n "$pid" ]] && break
  sleep 0.5
done
[[ -z "$pid" ]] && { echo "PROBE-FAIL: 未进入 READY"; kill "$jpid" 2>/dev/null; exit 1; }
sleep 1

# 与 pair 探针的 C/D 保持同一顺序：先 default dump（触发 full GC），再 live histogram。
"$JDK/bin/jcmd" "$pid" GC.heap_dump "$RAW/heap-default.hprof" >"$RAW/heap-dump-default.log" 2>&1
"$JDK/bin/jcmd" "$pid" GC.class_histogram >"$RAW/histogram-live.txt" 2>&1
chmod 644 "$RAW/heap-default.hprof" 2>/dev/null || true
touch "$RELEASE"
wait "$jpid" 2>/dev/null || true

python3 "$CENSUS" --histogram 400 "$RAW/heap-default.hprof" >"$RAW/census-histogram.txt" 2>&1
python3 "$CENSUS" --arrays-split "$RAW/heap-default.hprof" >"$RAW/census-arrays-split.txt" 2>&1
python3 "$CENSUS" "$RAW/heap-default.hprof" >"$RAW/census-metrics.txt" 2>&1

printf '%-14s %10s %10s %10s\n' class census_total census_reachable jcmd_live
for cls in '[I' '[B' '[C'; do
  printf '%-14s %10s %10s %10s\n' "$cls" \
    "$(awk -F'|' -v c="$cls" '{gsub(/ /,"",$1); gsub(/ /,"",$3)} $3==c {print $1; exit}' "$RAW/census-histogram.txt")" \
    "$(awk -F'|' -v c="$cls" '{gsub(/ /,"",$1); gsub(/ /,"",$3)} $1==c {print $3; exit}' "$RAW/census-arrays-split.txt")" \
    "$(awk -v c="$cls" '$(NF-1)==c || $NF==c {print $2; exit}' "$RAW/histogram-live.txt")"
done
grep -E '^hprof_(object_count|reachable_object_count|unreachable_object_count|primitive_array_dump_count)' "$RAW/census-metrics.txt"
grep -E '^Total[[:space:]]' "$RAW/histogram-live.txt"
echo "PROBE-DONE dir=$ROOT"
