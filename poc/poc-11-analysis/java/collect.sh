#!/usr/bin/env bash
# POC-11 数据采集脚本（JPA-09-004 §14.1 / §14.2 / §14.3 的测试数据来源）。
#
# 产物落在 `<crate>/fixtures/`（本脚本住在 `<crate>/java/`），并在 meta.txt 里记录
# 「命令 + 参数 + 行数 + 字节数 + sha256 前缀 + JDK 版本」，让报告里的每个数字
# 都能回溯到一次真实运行。失败的模式不猜结果：写 FAILED / NOT_SUPPORTED 并附原始 stderr。
#
# 用法：./collect.sh [--quick]
set -uo pipefail
# 不用 LC_ALL=C：javac 的 Unicode 报错在 C locale 下会变乱码，而 meta.txt 要留原始输出
export LANG="${LANG:-en_US.UTF-8}"

HERE="$(cd "$(dirname "$0")" && pwd)"
JAVA_DIR="$HERE"
CRATE="$(cd "$HERE/.." && pwd)"
OUT="$CRATE/fixtures"
QUICK=0
[[ "${1:-}" == "--quick" ]] && QUICK=1

JDK21="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
JDK8="${JAVA_HOME_8:-/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home}"
J21="$JDK21/bin/java"; J21C="$JDK21/bin/javac"; J21CMD="$JDK21/bin/jcmd"
J8="$JDK8/bin/java";   J8C="$JDK8/bin/javac"

# 版本必须实测：本机 `/usr/libexec/java_home -v 21` 会错误回落到 JDK 8
ver() { "$1" -version 2>&1 | head -1; }
[ -x "$J21" ] || { echo "找不到 JDK21：$J21"; exit 2; }
echo "JDK21: $(ver "$J21")"
[ -x "$J8" ] && echo "JDK8 : $(ver "$J8")" || echo "JDK8 : 不可得"

mkdir -p "$OUT/gc" "$OUT/threaddump" "$OUT/classes"
: > "$OUT/meta.txt"
rm -rf "$OUT/classes8"

sha() { shasum -a 256 "$1" 2>/dev/null | cut -c1-16; }
note() { echo "$@" >> "$OUT/meta.txt"; }

GC_SECS=10
[ "$QUICK" = 1 ] && GC_SECS=4

# ── 1. 编译 ──
note "java21=$(ver "$J21")"
"$J21C" -d "$OUT/classes" "$JAVA_DIR/GcWorkload.java" "$JAVA_DIR/Deadlock.java" "$JAVA_DIR/VThread.java" >>"$OUT/meta.txt" 2>&1 \
  || { echo "JDK21 编译失败（详见 meta.txt）"; exit 2; }
note "javac21=ok"

if [ -x "$J8C" ]; then
  mkdir -p "$OUT/classes8"
  # GcWorkload 只用 JDK 8 已有 API，可直接按 release 8 编译
  "$J8C" -source 8 -target 8 -d "$OUT/classes8" "$JAVA_DIR/GcWorkload.java" >>"$OUT/meta.txt" 2>&1 \
    && note "javac8=ok" || note "javac8=FAILED"
else
  note "javac8=NOT_AVAILABLE"
fi

# ── 2. GC 日志（JDK 9+ 统一格式，四种收集器 × 四种行为）──
gclog() {
  local name="$1"; shift
  local f="$OUT/gc/$name.log"
  rm -f "$f"
  "$J21" "$@" -Xlog:gc*,gc+age=trace,gc+cpu=debug,safepoint:file="$f":time,uptime,level,tags \
      -cp "$OUT/classes" GcWorkload "${MODE:-churn}" "$GC_SECS" > "$OUT/gc/$name.out" 2> "$OUT/gc/$name.err"
  rc=$?
  # 成败判据是「日志写出来了没有」：full/promote 模式本就靠内存压力逼出 Full GC，
  # 进程以 OOM 退出（rc≠0）时日志里恰恰是最有价值的 Pause Full 证据，不能算采集失败。
  if [ -s "$f" ] && [ "$(wc -l < "$f" | tr -d ' ')" -gt 20 ]; then
    note "gclog $name lines=$(wc -l < "$f" | tr -d ' ') bytes=$(stat -f%z "$f") sha=$(sha "$f") java_rc=$rc oom=$(grep -c 'OutOfMemoryError' "$OUT/gc/$name.err" | tr -d ' ') cmd=[java $* -Xlog:gc*,gc+age=trace,gc+cpu=debug,safepoint GcWorkload ${MODE:-churn} $GC_SECS]"
  else
    note "gclog $name FAILED java_rc=$rc err=$(head -c 200 "$OUT/gc/$name.err" | tr '\n' ' ')"
  fi
}

MODE=churn     gclog g1-churn      -Xmx192m -XX:+UseG1GC -XX:MaxGCPauseMillis=20
MODE=promote   gclog g1-promote    -Xmx192m -XX:G1HeapRegionSize=1m -XX:+UseG1GC -XX:MaxTenuringThreshold=1
MODE=full      gclog g1-full       -Xmx96m  -XX:+UseG1GC -XX:MaxTenuringThreshold=1
MODE=humongous gclog g1-hum        -Xmx256m -XX:G1HeapRegionSize=2m -XX:+UseG1GC
# Mixed GC 需要「并发标记完成 + 老年代可回收量超阈值」，默认 IHOP=45% 在 4~10 s 的
# 短样本里很难触发（上一版 g1-promote 只有 Young/Concurrent，没有 Mixed）：
# 这里把 IHOP 压到 15% 并把 mixed 目标设为 1，让 Mixed 周期真的出现。
MODE=promote   gclog g1-mixed      -Xmx256m -XX:+UseG1GC -XX:G1HeapRegionSize=2m -XX:InitiatingHeapOccupancyPercent=15 -XX:G1MixedGCCountTarget=1 -XX:G1HeapWastePercent=1 -XX:MaxTenuringThreshold=2
MODE=churn     gclog serial-churn   -Xmx128m -XX:+UseSerialGC
MODE=churn     gclog parallel-churn -Xmx128m -XX:+UseParallelGC
MODE=promote   gclog parallel-pro   -Xmx128m -XX:+UseParallelGC
MODE=churn     gclog zgc-churn      -Xmx256m -XX:+UseZGC

# ── 3. JDK 8 传统格式（-Xloggc，非 unified）──
# 判据是「上一段真的编译成功」，而不是「JDK8 的 java 可执行文件存在」
if grep -q '^javac8=ok$' "$OUT/meta.txt"; then
  f="$OUT/gc/jdk8-serial.log"
  rm -f "$f"
  "$J8" -Xmx96m -XX:+UseSerialGC -Xloggc:"$f" -XX:+PrintGCDetails -XX:+PrintGCTimeStamps \
        -XX:+PrintGCDateStamps -XX:+PrintGCCause \
        -cp "$OUT/classes8" GcWorkload churn "$GC_SECS" > "$OUT/gc/jdk8-serial.out" 2> "$OUT/gc/jdk8-serial.err" \
    && note "gclog jdk8-serial lines=$(wc -l < "$f" | tr -d ' ') bytes=$(stat -f%z "$f") sha=$(sha "$f") cmd=[java8 -Xloggc -XX:+PrintGCDetails -XX:+PrintGCTimeStamps -XX:+PrintGCDateStamps -XX:+PrintGCCause GcWorkload churn $GC_SECS]" \
    || note "gclog jdk8-serial FAILED err=$(head -c 200 "$OUT/gc/jdk8-serial.err" | tr '\n' ' ')"
else
  note "gclog jdk8-serial NOT_SUPPORTED（JDK8 编译不可得）"
fi

# ── 4. 线程 dump（死锁环 + 三个反例）──
capture() {
  local name="$1" mode="$2" wait="$3"
  local f="$OUT/threaddump/$name.txt" log="$OUT/threaddump/$name.stdout"
  rm -f "$f" "$log"
  "$J21" -Xmx64m -cp "$OUT/classes" Deadlock "$mode" > "$log" 2>&1 &
  local jpid=""
  sleep "$wait"
  jpid="$(grep -o 'PID=[0-9]*' "$log" | head -1 | cut -d= -f2)"
  if [ -n "$jpid" ] && "$J21CMD" "$jpid" Thread.print > "$f" 2> "$OUT/threaddump/$name.jcmd.err"; then
    note "dump $name mode=$mode pid=$jpid lines=$(wc -l < "$f" | tr -d ' ') bytes=$(stat -f%z "$f") sha=$(sha "$f") jvm_deadlock=$(grep -cE '^Found (one|[0-9]+) (Java-level )?deadlock|^Found [0-9]+ deadlock' "$f" | tr -d ' ')" 
    note "dump $name jvm_verdict=$(grep -E 'Found .*deadlock' "$f" | tr '\n' '|')"
  else
    note "dump $name mode=$mode FAILED pid='${jpid:-none}' err=$(head -c 200 "$OUT/threaddump/$name.jcmd.err" 2>/dev/null | tr '\n' ' ')"
  fi
  [ -n "$jpid" ] && kill "$jpid" 2> /dev/null
  rm -f "$log" "$OUT/threaddump/$name.jcmd.err"
  sleep 0.4
}

capture deadlock    deadlock    1.6
capture threeway    threeway    1.6
capture notdeadlock notdeadlock 1.0
capture selflock    selflock    0.7
capture monitor     monitor     0.9
capture io          io          1.2
capture lifecycle   lifecycle   0.4

# ── 4b. jstack -l 对照采集（ownable synchronizers 只在 -l 下输出）──
JSTACK="$JDK21/bin/jstack"
capture_l() {
  local name="$1" mode="$2" wait="$3"
  local f="$OUT/threaddump/$name-l.txt" log="$OUT/threaddump/$name-l.stdout"
  rm -f "$f" "$log"
  "$J21" -Xmx64m -cp "$OUT/classes" Deadlock "$mode" > "$log" 2>&1 &
  local jpid=""
  sleep "$wait"
  jpid="$(grep -o 'PID=[0-9]*' "$log" | head -1 | cut -d= -f2)"
  if [ -n "$jpid" ] && "$JSTACK" -l "$jpid" > "$f" 2>"$OUT/threaddump/$name-l.err"; then
    note "dump $name-l mode=$mode pid=$jpid lines=$(wc -l < "$f" | tr -d ' ') bytes=$(stat -f%z "$f") sha=$(sha "$f") ownable=$(grep -c 'Locked ownable synchronizers' "$f" | tr -d ' ')"
  else
    note "dump $name-l mode=$mode FAILED pid="''${jpid:-none}' err=$(head -c 200 "$OUT/threaddump/$name-l.err" 2>/dev/null | tr '\n' ' ')'
  fi
  [ -n "$jpid" ] && kill "$jpid" 2>/dev/null
  rm -f "$log" "$OUT/threaddump/$name-l.err"
  sleep 0.4
}
capture_l deadlock deadlock 1.6
capture_l monitor  monitor  0.9

# lifecycle 需要同一进程的两次快照才能对比线程起止
lf="$OUT/threaddump"; "$J21" -Xmx64m -cp "$OUT/classes" Deadlock lifecycle > "$lf/lifecycle.pid" 2>&1 &
# 第 2 次抓取必须晚于短命线程的存活上限（1.5~3.0 s），否则差集为空
sleep 1.0
lpid="$(grep -o 'PID=[0-9]*' "$lf/lifecycle.pid" | head -1 | cut -d= -f2)"
[ -n "$lpid" ] && "$J21CMD" "$lpid" Thread.print > "$lf/lifecycle-1.txt" 2>/dev/null
sleep 3.0
[ -n "$lpid" ] && "$J21CMD" "$lpid" Thread.print > "$lf/lifecycle-2.txt" 2>/dev/null
[ -n "$lpid" ] && kill "$lpid" 2>/dev/null
rm -f "$lf/lifecycle.pid"
note "lifecycle snapshots 1=$(wc -l < "$lf/lifecycle-1.txt" | tr -d ' ')lines 2=$(wc -l < "$lf/lifecycle-2.txt" | tr -d ' ')lines"

# ── 5. 虚拟线程 JSON dump ──
vf="$OUT/threaddump/virtual.json"
rm -f "$vf" "$OUT/threaddump/virtual.out"
"$J21" -Xmx64m -cp "$OUT/classes" VThread 40 > "$OUT/threaddump/virtual.out" 2>&1 &
sleep 2.5
vpid="$(grep -o 'PID=[0-9]*' "$OUT/threaddump/virtual.out" | head -1 | cut -d= -f2)"
if [ -n "$vpid" ]; then
  "$J21CMD" "$vpid" Thread.dump_to_file -format=json "$vf" > "$OUT/threaddump/virtual.jcmd.log" 2>&1
  # jcmd 可能把文件落在自己的默认位置，按输出里的实际路径取回
  actual="$(tr -d '\n' < "$OUT/threaddump/virtual.jcmd.log" | grep -oE '[^ ]+\.json' | head -1)"
  [ -n "$actual" ] && [ -f "$actual" ] && [ "$actual" != "$vf" ] && mv "$actual" "$vf"
  kill "$vpid" 2> /dev/null
fi
if [ -f "$vf" ]; then
  note "vthread json bytes=$(stat -f%z "$vf") sha=$(sha "$vf") vt_names=$(grep -c '"name": "vt-' "$vf" | tr -d ' ') vt_run_frames=$(grep -c 'VirtualThread.run(VirtualThread.java' "$vf" | tr -d ' ') carriers=$(grep -c 'ForkJoinPool-1-worker' "$vf" | tr -d ' ') mounted=$(grep -c 'VirtualThread.runContinuation' "$vf" | tr -d ' ') pinned=$(grep -c 'parkOnCarrierThread' "$vf" | tr -d ' ')"
else
  note "vthread json NOT_SUPPORTED: $(head -c 300 "$OUT/threaddump/virtual.jcmd.log" 2> /dev/null | tr '\n' ' ')"
fi

echo "采集完成 → $OUT"
cat "$OUT/meta.txt"
