#!/usr/bin/env bash
# POC-12 同窗共采脚本（JPA-09-004 §15.2 / §15.3）。
#
# 一次运行同时产出四类证据，且都落在同一个观测窗口内 —— 这是 §15.3「十项关联数据全部
# 有真实来源」的唯一兑现方式：分开跑再拼时间轴，就等于把推断当观测。
#   1) OTLP 两编码（JSON + Protobuf）+ 负样本 + 内生真值
#   2) JFR（含 jdk.JavaMonitorEnter / JavaMonitorWait / ThreadPark / ExecutionSample）
#   3) jstack -l（Locked ownable synchronizers）+ jcmd Thread.print 对照件
#   4) GC log
#
# meta.txt 记录「命令 + 参数 + 行数 + 字节数 + sha256 前缀 + JDK 版本」，让报告里每个
# 数字都能回溯到一次真实运行。失败不猜结果：写 FAILED / NOT_SUPPORTED 并留原始 stderr。
#
# 用法：./collect.sh [--rounds N]
set -uo pipefail
export LANG="${LANG:-en_US.UTF-8}"

HERE="$(cd "$(dirname "$0")" && pwd)"
CRATE="$(cd "$HERE/.." && pwd)"
OUT="$CRATE/fixtures"
JDK21="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
J21="$JDK21/bin/java"; J21C="$JDK21/bin/javac"
JSTACK="$JDK21/bin/jstack"; JCMD="$JDK21/bin/jcmd"; JFR_BIN="$JDK21/bin/jfr"
ROUNDS=6
[[ "${1:-}" == "--rounds" ]] && ROUNDS="${2:-6}"

ver() { "$1" -version 2>&1 | head -1; }
[ -x "$J21" ] || { echo "找不到 JDK21：$J21"; exit 2; }

sha() { shasum -a 256 "$1" 2>/dev/null | cut -c1-16; }
note() { echo "$@" >> "$OUT/meta.txt"; }
stat_z() { stat -f%z "$1" 2>/dev/null || stat -c%s "$1"; }
stat_l() { wc -l < "$1" | tr -d ' '; }

mkdir -p "$OUT/otlp" "$OUT/jfr" "$OUT/threaddump" "$OUT/gc" "$OUT/classes"
: > "$OUT/meta.txt"

note "host=$(uname -srm) cpus=$(sysctl -n hw.ncpu 2>/dev/null)"
note "java21=$(ver "$J21")"

# ── 1. 编译 ──
if "$J21C" -d "$OUT/classes" "$HERE/Otel.java" "$HERE/TraceWorkload.java" >> "$OUT/meta.txt" 2>&1; then
  note "javac21=ok"
else
  note "javac21=FAILED"; echo "编译失败，详见 $OUT/meta.txt"; exit 2
fi

# ── 2. JFC 派生：从 JDK 自带 profile.jfc 出发，只把锁事件阈值压到 0 ──
# 两个实测结论写在这里，避免后人重踩：
#   ① 手写 <configuration version="3.0.0"> 会被直接拒：This version of Flight Recorder
#      can only read JFC file format version 2.x（本轮首次采集就是这么拿到 rc=1 的）；
#   ② profile.jfc 的 jdk.JavaMonitorEnter / ThreadPark 默认 threshold=10 ms，本应用持锁窗口
#      在 10~14ms 边缘，用默认设置会「看起来没有竞争」而实际只是没过阈值——
#      这正是 §15.3 要防的「把缺失读成零」。
JFC="$OUT/jfr/poc-12.jfc"
PROFILE="$JDK21/lib/jfr/profile.jfc"
if [ -f "$PROFILE" ]; then
  awk '
    /<event name="jdk\.(JavaMonitorEnter|JavaMonitorWait|ThreadPark|ThreadForcePark)">/ { inblk=1 }
    inblk && /<setting name="threshold"/ { sub(/>[^<]*<\/setting>/, ">0 ms</setting>") ; inblk=0 }
    { print }
  ' "$PROFILE" > "$JFC"
  note "jfc derived-from profile.jfc thresholds_zeroed=$(grep -c '>0 ms</setting>' "$JFC") bytes=$(stat_z "$JFC") sha=$(sha "$JFC")"
else
  JFC="profile"   # 退回 JDK 内置具名配置，不中断采集
  note "jfc profile.jfc NOT_FOUND，退回 settings=profile（锁事件阈值保持 10 ms，相应在报告记限制）"
fi

# ── 3. 同窗共采 ──
JFR_FILE="$OUT/jfr/poc-12.jfr"
GC_LOG="$OUT/gc/gc.log"
OTLP_DIR="$OUT/otlp"
rm -f "$JFR_FILE" "$GC_LOG" "$OTLP_DIR"/*.json "$OTLP_DIR"/*.pb "$OUT/app.pid"

"$J21" -Xmx192m \
  -XX:StartFlightRecording=settings="$JFC",filename="$JFR_FILE",name=poc12 \
  -Xlog:gc*,safepoint:file="$GC_LOG":time,uptime,level,tags \
  -cp "$OUT/classes" TraceWorkload "$OTLP_DIR" "$ROUNDS" \
  > "$OUT/otlp/app.stdout" 2> "$OUT/otlp/app.stderr" &
APP_PID=$!

# 等应用把 PID 写进 fixtures/app.pid（System.out 重定向到文件时是块缓冲的，轮询不到）
for _ in $(seq 1 40); do
  [ -s "$OUT/app.pid" ] && break
  sleep 0.25
done
JVM_PID="$(grep -o 'PID=[0-9]*' "$OUT/app.pid" 2>/dev/null | head -1 | cut -d= -f2)"
[ -z "${JVM_PID:-}" ] && JVM_PID="$(grep -o 'PID=[0-9]*' "$OUT/otlp/app.stdout" 2>/dev/null | head -1 | cut -d= -f2)"
# 最后才退回 shell 子进程 PID（此处的 java 是直系子进程，两者相同）
[ -z "${JVM_PID:-}" ] && JVM_PID="$APP_PID" && note "jvm pid fallback=shell_child_pid"
note "app launched shell_pid=$APP_PID jvm_pid=$JVM_PID rounds=$ROUNDS pid_source=$([ -s "$OUT/app.pid" ] && echo app.pid || echo fallback)"

# jstack -l 两次快照（含 ownable synchronizers）+ jcmd Thread.print 对照（不含该段）
snap() {
  local tag="$1"
  [ -n "${JVM_PID:-}" ] || { note "jstack -l $tag SKIPPED（未取到 JVM PID）"; note "jcmd Thread.print $tag SKIPPED（未取到 JVM PID）"; return; }
  # attach 偶发「state is not ready to participate in attach handshake」（本轮 snap 2 实测到），
  # 这是瞬时状态，重试而不是当成「采集不可得」
  local attempt rc=1
  for attempt in 1 2 3; do
    "$JSTACK" -l "$JVM_PID" > "$OUT/threaddump/jstack-l-$tag.txt" 2> "$OUT/threaddump/jstack-l-$tag.err" && { rc=0; break; }
    sleep 0.5
  done
  if [ "$rc" = 0 ]; then
    # ownable_nonempty = 真持有锁对象的条目数。两个实测陷阱：
    #   ① 行首是制表符不是「-」，拿 '^- ' 匹配会永远得 0（本脚本首两版就这么漏判，
    #      而 dump 里明明有 ReentrantLock$NonfairSync）；
    #   ② 「- None」是「没持有」，不能算持有证据——混进去就是把缺失读成零。
    ownable_nonempty="$(grep -A1 'Locked ownable synchronizers' "$OUT/threaddump/jstack-l-$tag.txt" | grep -cE '^[[:space:]]*- <' | tr -d ' ')"
    ownable_none="$(grep -cE '^[[:space:]]*- None' "$OUT/threaddump/jstack-l-$tag.txt" | tr -d ' ')"
    note "jstack -l $tag attempts=$attempt lines=$(stat_l "$OUT/threaddump/jstack-l-$tag.txt") threads=$(grep -c '^"' "$OUT/threaddump/jstack-l-$tag.txt") bytes=$(stat_z "$OUT/threaddump/jstack-l-$tag.txt") sha=$(sha "$OUT/threaddump/jstack-l-$tag.txt") ownable_sections=$(grep -c 'Locked ownable synchronizers' "$OUT/threaddump/jstack-l-$tag.txt") ownable_nonempty=$ownable_nonempty ownable_none=$ownable_none"
  else
    note "jstack -l $tag FAILED attempts=$attempt err=$(head -c 200 "$OUT/threaddump/jstack-l-$tag.err" | tr '\n' ' ')"
  fi
  local rc2=1
  for attempt in 1 2 3; do
    "$JCMD" "$JVM_PID" Thread.print > "$OUT/threaddump/jcmd-print-$tag.txt" 2> "$OUT/threaddump/jcmd-print-$tag.err" && { rc2=0; break; }
    sleep 0.5
  done
  [ "$rc2" = 0 ] \
    && note "jcmd Thread.print $tag attempts=$attempt lines=$(stat_l "$OUT/threaddump/jcmd-print-$tag.txt") ownable_sections=$(grep -c 'Locked ownable synchronizers' "$OUT/threaddump/jcmd-print-$tag.txt") bytes=$(stat_z "$OUT/threaddump/jcmd-print-$tag.txt") sha=$(sha "$OUT/threaddump/jcmd-print-$tag.txt")" \
    || note "jcmd Thread.print $tag FAILED attempts=$attempt"
}
sleep 1.5; snap 1
sleep 2.0; snap 2

wait "$APP_PID"; APP_RC=$?
note "app exit rc=$APP_RC"
grep -o 'EXPORTED .*' "$OUT/otlp/app.stdout" | head -1 | sed 's/^/app /' >> "$OUT/meta.txt"

# ── 4. JFR 文本转写（供 Rust 侧按时间窗对齐；不引第三方解码器） ──
if [ -s "$JFR_FILE" ]; then
  note "jfr bytes=$(stat_z "$JFR_FILE") sha=$(sha "$JFR_FILE")"
  "$JFR_BIN" summary "$JFR_FILE" > "$OUT/jfr/summary.txt" 2>&1 && note "jfr summary ok"
  for ev in jdk.JavaMonitorEnter jdk.JavaMonitorWait jdk.ThreadPark jdk.ThreadUnpark jdk.ExecutionSample jdk.GarbageCollection; do
    "$JFR_BIN" print --events "$ev" "$JFR_FILE" > "$OUT/jfr/$ev.txt" 2> "$OUT/jfr/$ev.err" \
      && note "jfr print $ev events=$(grep -c "^$ev {" "$OUT/jfr/$ev.txt") lines=$(stat_l "$OUT/jfr/$ev.txt") bytes=$(stat_z "$OUT/jfr/$ev.txt") sha=$(sha "$OUT/jfr/$ev.txt")" \
      || note "jfr print $ev FAILED err=$(head -c 160 "$OUT/jfr/$ev.err" | tr '\n' ' ')"
    rm -f "$OUT/jfr/$ev.err"
  done
else
  note "jfr NOT_PRODUCED（$JFR_FILE 不存在或为空）"
fi

# ── 5. 产物清单 ──
for f in "$OTLP_DIR"/otlp-trace.json "$OTLP_DIR"/otlp-trace-numeric.json "$OTLP_DIR"/otlp-trace.pb \
         "$OTLP_DIR"/otlp-trace-unknown.pb "$OTLP_DIR"/otlp-negative.json "$OTLP_DIR"/groundtruth.json; do
  [ -f "$f" ] && note "artifact $(basename "$f") lines=$(stat_l "$f") bytes=$(stat_z "$f") sha=$(sha "$f")" \
              || note "artifact $(basename "$f") MISSING"
done
[ -s "$GC_LOG" ] && note "gclog lines=$(stat_l "$GC_LOG") bytes=$(stat_z "$GC_LOG") sha=$(sha "$GC_LOG")" \
                 || note "gclog MISSING"

echo "采集完成 → $OUT"
cat "$OUT/meta.txt"
