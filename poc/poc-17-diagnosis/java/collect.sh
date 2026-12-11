#!/usr/bin/env bash
# POC-17 真机采集：十一故障场景 × {Temurin 21 arm64 主臂, Oracle 1.8 x86_64 可控子集}
# （JPA-09-004 §20.2 场景清单，§20.3 管线的「输入数据」步；P8 入口文档 C5 / O5）
#
# 单一事实源：场景名、JVM 参数、需要哪几件全部由 Rust 侧 `--dump-plan` 导出，
# 本脚本**不复制场景表**——两处各写一份就必然漂移（R-81 可复现性的前提）。
#
# 采集面（与 `src/lib.rs::artifact` 的常量逐字同源）：
#   gc.log        JDK 21: -Xlog:gc*,safepoint:file=…（safepoint 必须并入同一文件，
#                        否则原型臂读不到逐条 Safepoint 事件行而**静默归零**）
#                 JDK  8: -Xloggc + PrintGCDetails + PrintGCApplicationStoppedTime
#   threaddump/   jstack 三张快照（间隔取窗口三等分）
#   jfr.txt       JDK 自带 `jfr print --events jdk.ExecutionSample,jdk.JavaMonitorEnter`
#                 的文本导出；二进制 .jfr 采完即删（R-79 的 16 GiB 机器规模上限）
#   histogram.txt jcmd GC.class_histogram（HPROF 的轻量替身）
#   otlp.json     FaultApp 自 instrument 落盘（不引 collector SDK）
#   meta.txt      jvm_major / os_arch / window_seconds / 完整命令行 —— R-81 证据
#
# 用法： ./collect.sh [--seconds N] [--arm 21|8|both]
# 注意：本机默认 bash 是 3.2，`set -u` 下展开空数组必须写 ${arr[@]+"${arr[@]}"}。
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SECONDS_WINDOW=20
ARM=both

while [ $# -gt 0 ]; do
  case "$1" in
    --seconds) SECONDS_WINDOW="$2"; shift 2 ;;
    --arm) ARM="$2"; shift 2 ;;
    *) echo "未知参数 $1" >&2; exit 64 ;;
  esac
done

OUT="$HERE/../fixtures"
OUT8="$HERE/../fixtures-jdk8"
J21="${JPA_JDK21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}"
J8="${JPA_JDK8:-/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home}"

have() { [ -x "$1/bin/java" ]; }
echo "== POC-17 采集 =="
echo "JDK 21 : $J21 $(have "$J21" && echo OK || echo MISSING)"
echo "JDK  8 : $J8 $(have "$J8" && echo OK || echo MISSING)"

PLAN="$(cd "$HERE/.." && cargo run --offline --quiet --manifest-path Cargo.toml -p poc-17-diagnosis -- --dump-plan)"
if [ -z "$PLAN" ]; then
  echo "!! --dump-plan 为空：场景表导出失败，拒绝用任何硬编码后备继续" >&2
  exit 1
fi
echo "-- 采集计划（来自 Rust 场景表）--"
printf '%s\n' "$PLAN"

compile() { # $1=home $2=outdir
  mkdir -p "$2" || return 1
  "$1/bin/javac" -d "$2" "$HERE/FaultApp.java"
}

# run_case <home> <out-root> <id> <case> <artifacts> <jvmargs>
# 读取全局：jvm_major / os_arch / classes / SECONDS_WINDOW
run_case() {
  home="$1"; root="$2"; id="$3"; case="$4"; artifacts="$5"; jvmargs="$6"
  dir="$root/$id"

  rm -rf "$dir"
  mkdir -p "$dir/threaddump" || { echo "  [$id] !! 建目录失败"; return 1; }

  if [ "$jvm_major" = 21 ]; then
    gcargs=("-Xlog:gc*,safepoint:file=$dir/gc.log:time,uptime,level,tags")
  else
    gcargs=("-Xloggc:$dir/gc.log" "-XX:+PrintGCDetails" \
            "-XX:+PrintGCApplicationStoppedTime" "-XX:+PrintGCTimeStamps")
  fi

  jfr=""
  jfrflag=""
  case "$artifacts" in *jfr.txt*)
    if [ -x "$home/bin/jfr" ]; then
      jfr="$dir/recording.jfr"
      jfrflag="-XX:StartFlightRecording=duration=${SECONDS_WINDOW}s,filename=$jfr,settings=profile,maxsize=64m"
    fi ;;
  esac

  # `set -f` 关词名展开：GC 参数里的 `-Xlog:gc*` 含通配符，走变量分裂会被
  # 当作 glob 模式（默认定不中而原样保留，但 `nullglob`/`failglob` 环境下会直接丢参）。
  set -f
  # shellcheck disable=SC2086
  "$home/bin/java" "${gcargs[@]}" ${jfrflag:+"$jfrflag"} $jvmargs \
      -Djpa.otlp="$dir" -Djpa.pidfile="$dir/pid.txt" \
      -cp "$classes" FaultApp "$case" "$SECONDS_WINDOW" >"$dir/app.log" 2>&1 &
  set +f
  jpid=$!

  # 等 pid.txt（FaultApp 显式 flush 的那一行），最多 10s；拿不到就退回 shell 的 pid。
  waited=0
  while [ ! -s "$dir/pid.txt" ] && [ "$waited" -lt 10 ]; do sleep 1; waited=$((waited + 1)); done
  pid="$(sed -n 's/^PID=//p' "$dir/pid.txt" 2>/dev/null | head -1)"
  [ -n "$pid" ] || pid="$jpid"

  third=$((SECONDS_WINDOW / 3))
  [ "$third" -ge 1 ] || third=1
  for i in 1 2 3; do
    sleep "$third"
    "$home/bin/jstack" "$pid" >"$dir/threaddump/thread-$i.txt" 2>"$dir/threaddump/thread-$i.err" || true
  done
  case "$artifacts" in *histogram.txt*)
    "$home/bin/jcmd" "$pid" GC.class_histogram >"$dir/histogram.txt" 2>&1 || true ;;
  esac
  wait "$jpid"
  rc=$?
  rm -f "$dir/pid.txt"

  case "$artifacts" in *jfr.txt*)
    if [ -n "$jfr" ] && [ -f "$jfr" ]; then
      "$home/bin/jfr" print --events jdk.ExecutionSample,jdk.JavaMonitorEnter "$jfr" \
        >"$dir/jfr.txt" 2>"$dir/jfr.err" || true
      rm -f "$jfr"
    else
      : >"$dir/jfr.missing"
    fi ;;
  esac
  # `jpa.otlp` 是**目录**（FaultApp.writeOtlp 对入参做 mkdirs 后写 dir/otlp.json）。
  # 首轮误传了文件路径，FaultApp 就把目录建在 `$dir/otlp.json/` 里再写一层同名文件，
  # 表现为「otlp.json 是目录」且 `-s` 判假 ⇒ 补写空件而真件永不生效。
  case "$artifacts" in *otlp.json*)
    [ -s "$dir/otlp.json" ] || echo '{"resourceSpans":[]}' >"$dir/otlp.json" ;;
  esac

  {
    echo "scenario=$id"
    echo "case=$case"
    echo "jvm_major=$jvm_major"
    echo "os_arch=$os_arch"
    echo "window_seconds=$SECONDS_WINDOW"
    echo "exit_code=$rc"
    echo "artifacts=$artifacts"
    echo "jvm_args=$jvmargs"
    echo "gc_args=${gcargs[*]}"
    echo "java_version=$("$home/bin/java" -version 2>&1 | head -1)"
  } >"$dir/meta.txt"
  echo "  [$id] rc=$rc 件=$(ls "$dir" | tr '\n' ' ')"
  return 0
}

FAILED=0
if [ "$ARM" = 21 ] || [ "$ARM" = both ]; then
  if have "$J21"; then
    if compile "$J21" "$HERE/../target/classes"; then
      classes="$HERE/../target/classes"
      jvm_major=21
      os_arch="$("$J21/bin/java" -XshowSettings:properties -version 2>&1 | sed -n 's/.*os.arch = //p' | head -1)"
      while IFS="	" read -r id case jdk8flag artifacts jvmargs; do
        [ -n "$id" ] || continue
        echo "-- JDK21 $id $case"
        run_case "$J21" "$OUT" "$id" "$case" "$artifacts" "$jvmargs" || FAILED=1
      done <<< "$PLAN"
    else
      echo "!! JDK 21 编译 FaultApp.java 失败" >&2
      FAILED=1
    fi
  else
    echo "!! JDK 21 不可得：主臂整批不采（报告将落 NOT_RUN 而不是 0）" >&2
    FAILED=2
  fi
fi

if [ "$ARM" = 8 ] || [ "$ARM" = both ]; then
  if have "$J8"; then
    if compile "$J8" "$HERE/../target/classes-8"; then
      classes="$HERE/../target/classes-8"
      jvm_major=8
      os_arch="$("$J8/bin/java" -XshowSettings:properties -version 2>&1 | sed -n 's/.*os.arch = //p' | head -1)"
      while IFS="	" read -r id case jdk8flag artifacts jvmargs; do
        [ -n "$id" ] || continue
        if [ "$jdk8flag" != jdk8 ]; then
          echo "-- JDK8 $id 跳过（场景标 no-jdk8）"
          continue
        fi
        echo "-- JDK8 $id $case"
        # JDK 8 无 `jfr print`（Flight Recorder 在 8 上是商用特性），该臂的 jfr.txt
        # 一律缺席。覆盖率分母仍按场景定义计，报告里以 x/y 直接暴露「少采了一件」，
        # 不得为了好看把分母改成实采件数（那等于把 R-81 的缺口抹平）。
        run_case "$J8" "$OUT8" "$id" "$case" "$artifacts" "$jvmargs" || FAILED=1
      done <<< "$PLAN"
    else
      echo "!! JDK 8 编译 FaultApp.java 失败" >&2
      FAILED=1
    fi
  else
    echo "!! JDK 8 不可得：跨版本臂不采（⇒ R-81 已登记）" >&2
  fi
fi

echo "== 采集完成：$OUT / $OUT8 (FAILED=$FAILED) =="
exit "$FAILED"
