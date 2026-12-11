#!/usr/bin/env bash
# probe-histogram-pair.sh —— 归因第 ③ 臂唯一差异：`[I` 实例数 census 1915 vs jcmd 1134
#
# 为什么要有这个探针：
#   golden 的 live_oracle 里 60 类只有 1 类不一致（`[I`）。不解释清楚，报告只能写
#   「1 处不一致」——那是把**可解释的口径差**当成解析缺陷，属于假失败。
#
# 前一版（probe-histogram-all.sh）的结论是错的，错在两处方法学缺陷，必须留档：
#   1) `hprof-census.py --histogram` 的参数是 **top-N 的 N**，写成 `--histogram >file`
#      会让 argparse 直接报错，census 一臂根本没出数（当时的空输出就是这个）。
#   2) 命令配对错了：`GC.class_histogram`（不带 -all）**会触发 full GC**。
#      旧脚本按 live → -all 的顺序跑，等 -all 执行时垃圾已被上一次调用清干净，
#      于是得到「live 与 -all 完全相同（1134）」——这不是「不可达集不解释差异」的证据，
#      而是「测的时候已经没有不可达对象」的证据。
#
# 正确做法：让**每个 dump 与它同口径的 histogram 相邻**，且 -all 臂排在前面
# （-all 需要保留垃圾，任何 full GC 都会毁掉它）。
#   A: GC.heap_dump -all      → 文件含垃圾
#   B: GC.class_histogram -all → 与 A 同口径（期望 ≈ census(A)）
#   C: GC.heap_dump (default)  → 先 full GC，文件≈存活集
#   D: GC.class_histogram      → 与 C 同口径（期望 ≈ census(C)）
# 判据：若 census(C)[`[I`] ≈ 1915 而 D[`[I`] ≈ 1134 且 census(B) ≈ census(A)，
# 则差异属「文件里的不可达对象是否计入」，解析无缺陷。
set -uo pipefail
export LC_ALL=C
cd "$(dirname "$0")/../../.."
ROOT=tests/fixtures/hprof/probe-histogram-pair
RAW="$ROOT/raw"
mkdir -p "$RAW"
JDK=/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home
CENSUS=tests/fixtures/scripts/hprof-census.py
CLASSDIR=tests/fixtures/workload/classes
RELEASE="$ROOT/release"
rm -f "$RELEASE"

"$JDK/bin/java" -Xmx384m -Xms64m -cp "$CLASSDIR" MemoryWorkload h0 "$RELEASE" \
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

# A/B 必须先做：B 依赖 A 留下的垃圾堆。
"$JDK/bin/jcmd" "$pid" GC.heap_dump -all "$RAW/heap-all.hprof" >"$RAW/heap-dump-all.log" 2>&1
"$JDK/bin/jcmd" "$pid" GC.class_histogram -all >"$RAW/histogram-all.txt" 2>&1
"$JDK/bin/jcmd" "$pid" GC.heap_dump "$RAW/heap-default.hprof" >"$RAW/heap-dump-default.log" 2>&1
"$JDK/bin/jcmd" "$pid" GC.class_histogram >"$RAW/histogram-live.txt" 2>&1
chmod 644 "$RAW"/*.hprof 2>/dev/null || true

touch "$RELEASE"
wait "$jpid" 2>/dev/null || true

python3 "$CENSUS" --histogram 400 "$RAW/heap-all.hprof" >"$RAW/census-all-histogram.txt" 2>&1
python3 "$CENSUS" --histogram 400 "$RAW/heap-default.hprof" >"$RAW/census-default-histogram.txt" 2>&1
python3 "$CENSUS" "$RAW/heap-all.hprof" >"$RAW/census-all-metrics.txt" 2>&1
python3 "$CENSUS" "$RAW/heap-default.hprof" >"$RAW/census-default-metrics.txt" 2>&1

# census 行形 `     1915 |    4555640 | [I`；jcmd 行形 `   1:  1134  4046024  [I (java.base@21)`
c_census() { awk -v c="$2" '$3 == c {print $1; exit}' "$1"; }
c_jcmd() { awk -v c="$2" '$NF == c || $(NF-1) == c {print $2; exit}' "$1"; }
printf '%-22s %10s %10s %10s %10s\n' class census-all census-default jcmd-all jcmd-live
for cls in '[I' '[B' '[C' 'java/lang/String'; do
  printf '%-22s %10s %10s %10s %10s\n' "$cls" \
    "$(c_census "$RAW/census-all-histogram.txt" "$cls")" \
    "$(c_census "$RAW/census-default-histogram.txt" "$cls")" \
    "$(c_jcmd "$RAW/histogram-all.txt" "$cls")" \
    "$(c_jcmd "$RAW/histogram-live.txt" "$cls")"
done
grep -E '^hprof_(object_count|unreachable_object_count|primitive_array_dump_count|reachable_object_count)' \
  "$RAW/census-all-metrics.txt" | sed 's/^/all    /'
grep -E '^hprof_(object_count|unreachable_object_count|primitive_array_dump_count|reachable_object_count)' \
  "$RAW/census-default-metrics.txt" | sed 's/^/default/'
echo "PROBE-DONE dir=$ROOT"
