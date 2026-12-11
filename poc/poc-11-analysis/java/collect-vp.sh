#!/usr/bin/env bash
# POC-11 §14.3 补验夹具采集（P6 计划 Stage 0.3）。
#
# 只新增夹具，不覆盖既有 `virtual.json` / `virtual.jcmd.log` / `virtual.out`——
# 既有 §14.3 结论引用的原件必须逐字节不动。
# 产物：fixtures/threaddump/vp-{1,2,3,4}.json + vp-meta.txt（逐份 time/sha/字节数）。
set -uo pipefail
cd "$(dirname "$0")/.."
OUT=fixtures/threaddump
META="$OUT/vp-meta.txt"
CLASSES=classes-vp
mkdir -p "$OUT" "$CLASSES"

host="$(uname -s) $(uname -r) $(uname -m)"
{
  echo "host=$host cpus=$(sysctl -n hw.ncpu 2>/dev/null || echo '?')"
  echo "java21=$(java -version 2>&1 | head -1)"
} >"$META"

javac -d "$CLASSES" java/VThreadPools.java 2>&1 | tee -a "$META"
if [[ ! -f "$CLASSES/VThreadPools.class" ]]; then
  echo "javac failed" >>"$META"
  exit 1
fi

rm -f "$OUT"/vp-*.json
java -cp "$CLASSES" VThreadPools 45 >"$OUT/vp.out" 2>"$OUT/vp.err" &
SHELL_PID=$!
# 等应用打印 PID（最多 25 s）
PID=""
for _ in $(seq 1 250); do
  PID="$(sed -n 's/^PID=\([0-9]*\).*/\1/p' "$OUT/vp.out" 2>/dev/null | head -1)"
  [[ -n "$PID" ]] && break
  sleep 0.1
done
if [[ -z "$PID" ]]; then
  echo "app pid not found" >>"$META"
  kill "$SHELL_PID" 2>/dev/null
  exit 1
fi
echo "app launched shell_pid=$SHELL_PID jvm_pid=$PID" >>"$META"
grep -E '^(PIN_SECS|FLAPPER_ID|PINNED_ID|CALLER_RUNS_ID|VT_BORN_ID)=' "$OUT/vp.out" >>"$META"

# t≈1s/3s/5s 三份落在 pinning 窗口内，第 4 份落在窗口之外（给时长上界）
for spec in "1 1" "2 3" "3 5" "4 20"; do
  set -- $spec
  n="$1"; at="$2"
  # 以应用启动时刻为基准补睡到目标点（近似即可，真实间隔取快照内 time 字段）
  sleep "$at"
  f="$OUT/vp-$n.json"
  jcmd "$PID" Thread.dump_to_file -format=json "$f" >"$OUT/vp-$n.jcmd.log" 2>&1
  echo "vp-$n at=${at}s rc=$? bytes=$(wc -c <"$f" 2>/dev/null | tr -d ' ') sha=$(shasum -a 256 "$f" 2>/dev/null | cut -c1-16) dump_time=$(sed -n 's/.*"time": "\([^"]*\)".*/\1/p' "$f" 2>/dev/null | head -1)" >>"$META"
done

wait "$SHELL_PID"
echo "app exit rc=$?" >>"$META"
ls -l "$OUT"/vp-*.json >>"$META" 2>&1
echo "collect done"
