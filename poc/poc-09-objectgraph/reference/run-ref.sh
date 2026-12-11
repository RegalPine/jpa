#!/usr/bin/env bash
# 一次性驱动：为 POC-09 的第 ② 臂采集峰值资源（/usr/bin/time -l 给 maximum RSS）。
# 保留在本仓库是因为「资源上界结论必须可复算」——裁定 §4 与 JPA-08-004 §6.1 都要数字。
set -uo pipefail
cd "$(dirname "$0")/../../.."
REF=poc/poc-09-objectgraph/reference/dominator_ref.py
OUT=poc/reports/data
mkdir -p "$OUT"
HP=tests/fixtures/hprof
run() { # $1=标签 $2=dump
  /usr/bin/time -l python3 "$REF" "$2" --top 10 >"$OUT/POC-09-ref-$1.txt" 2>"$OUT/POC-09-ref-$1.time.txt"
  echo "run $1 rc=$? rss=$(awk '/maximum resident set size/{print $1}' "$OUT/POC-09-ref-$1.time.txt")"
}
for v in all default; do
  run "h0-jdk21-$v" "$HP/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-$v.hprof"
  run "h0-jdk8-$v" "$HP/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk8-$v.hprof"
done
run "h1-jdk21-all" "$HP/GD-P11-jdk21-macos-aarch64-medium/raw/heap-jdk21-all.hprof"
run "h1-jdk21-default" "$HP/GD-P11-jdk21-macos-aarch64-medium/raw/heap-jdk21-default.hprof"
