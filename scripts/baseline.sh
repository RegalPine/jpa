#!/usr/bin/env bash
# 性能基线采集（Stage A §5；`JPA-08-006` §9「阈值须由产品质量策略决定」）。
#
# 为什么单独一个脚本而不是并进 quality-gate.sh：本脚本**产数据不做判定**。
# 门禁里的 01~11 步是「过 / 不过」，这里的产物是「现在多快」。把两者混在一起
# 会带来两个后果：一是每次提交都花十几分钟重测构建，二是基线数字被门禁结论
# 淹没、没人去看。因此 quality-gate.sh 的 `13-baseline` 只在显式要求时调用本脚本。
#
# 用法：
#   scripts/baseline.sh                 # 热构建 + CLI 端到端 + kernel 微基准 + RSS 校准 + 内存链规模曲线
#   scripts/baseline.sh --cold          # 追加冷构建（空 target 目录全量 release，耗时最长）
#   scripts/baseline.sh --offline       # 兼容旧调用（本项目默认已离线，等价于不传）
#   scripts/baseline.sh --no-offline    # 去掉 --offline（有网环境下想让 cargo 解析新依赖时用）
#   scripts/baseline.sh --out DIR       # CSV 输出目录（默认 docs/reports/baseline）
#   scripts/baseline.sh --only STEPS    # 只跑指定步骤，逗号分隔：build,cli,kernel,p8,rss,cpu,mem
set -uo pipefail
# macOS 自带 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的全角字符字节误归入标识符。
export LC_ALL=C

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT_DIR="docs/reports/baseline"
COLD=0
# 本机无网：默认全部命令带 --offline（`--no-offline` 可退出）。
# 注意不能在命令里再硬编码一次 --offline —— cargo 会报「参数重复」而整步失败。
CARGO_FLAGS=("--offline")
ONLY="build,cli,kernel,p8,rss,cpu,mem"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --cold) COLD=1; shift ;;
    --offline) shift ;;
    --no-offline) CARGO_FLAGS=(); shift ;;
    --out) OUT_DIR="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    -h | --help)
      sed -n '1,17p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "未知参数：$1" >&2
      exit 64
      ;;
  esac
done

mkdir -p "$OUT_DIR"
# 必须转成绝对路径：`cargo test` 把集成测试二进制的 cwd 设为**包目录**
# （crates/app-cli），传相对路径会让 CSV 落到 crates/app-cli/docs/... 里去。
OUT_DIR="$(cd "$OUT_DIR" && pwd)"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RAW_DIR="$OUT_DIR/raw/$STAMP"
mkdir -p "$RAW_DIR"

RUSTC_VERSION="$(rustc --version 2>/dev/null | head -1 || echo 未知)"
CARGO_VERSION="$(cargo --version 2>/dev/null | head -1 || echo 未知)"
HOST="$(uname -srm)"
CORES="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 未知)"
# Linux 分支补上（D-399：本机无 bash，这段在本机从未被执行过，Linux/macOS 参考机首跑时要核）。
# `MemTotal` 是 kB，乘 1024 换成字节，与 `sysctl hw.memsize` 同量纲——两者混用会让
# 内存保护闸门（memory_scale_baseline.rs 的 0.8×RAM 判据）差 1024 倍。
MEM_BYTES="$(sysctl -n hw.memsize 2>/dev/null || awk '/MemTotal/{print $2*1024}' /proc/meminfo 2>/dev/null || echo 0)"
# 探测失败一律退化为 0 而不是空串：下游两个闸门（本脚本的披露行 +
# memory_scale_baseline.rs 的 JPA_MACHINE_RAM_BYTES）都要拿它做算术。
[[ "$MEM_BYTES" =~ ^[0-9]+$ ]] || MEM_BYTES=0

# 毫秒级计时器。`date +%s` 的 1 秒粒度会把「2 秒的热构建」和「3 秒的热构建」
# 记成同一个量，而热构建本来就是秒级 —— 基线表里全是噪声。
#
# `</dev/null` 不是冗余防御，是修一个实测踩过的坑：本脚本被 `nohup … &` 从别的
# 会话唤起时，fd 0 可能指向一个已经关掉的管道，CPython 初始化标准流会当场
# `Fatal Python error: init_sys_streams: can't initialize sys standard streams /
# OSError: [Errno 9] Bad file descriptor` 退掉。ms_now 于是返回**空串**，
# `$((end - start))` 把空串当 0，产出的是一张全是 0 的表：门禁轮
# `20261205T174327Z` 的 `p8-arm-e2e.csv` 三行全 0 ms、`build-time.csv` 两步全 0 s，
# 表里没有任何一处能看出「这不是时长，这是取数失败」（⇒ 入口文档 **D-288**）。
# 退化路径（perl → date）只在毫秒时钟彻底不可用时开，且**必须**往 stderr 喊一声，
# 宁可留下秒级噪声，也不能留下静默的 0。
ms_now() {
  local v
  v="$(python3 -c 'import time; print(int(time.time() * 1000))' </dev/null 2>/dev/null)" || v=""
  [[ "$v" =~ ^[0-9]+$ ]] || v="$(perl -MTime::HiRes=time -e 'printf "%.0f", time()*1000' </dev/null 2>/dev/null)"
  if [[ ! "$v" =~ ^[0-9]+$ ]]; then
    echo "ms_now: 毫秒时钟不可用（python3 与 perl 均未返回数字），本行退化为秒粒度" >&2
    v="$(( $(date +%s) * 1000 ))"
  fi
  printf '%s\n' "$v"
}

dir_bytes() {
  # du 在目录不存在时返回非零；基线表宁可少一行也不能因为探测失败而中断。
  du -sk "$1" 2>/dev/null | awk '{printf "%d", $1 * 1024}'
}

FLAGS=()
if [[ ${#CARGO_FLAGS[@]} -gt 0 ]]; then
  FLAGS=("${CARGO_FLAGS[@]}")
fi

wants() {
  case ",$ONLY," in
    *",$1,"*) return 0 ;;
    *) return 1 ;;
  esac
}

# 毫秒级跑一次外部命令并只回时长。退出码一律吃掉：POC-17 两臂的码是**指标判定**
# （A1 未达退 1、缺样本退 2），不是链路状态，拿它当失败会把一条正常基线判红。
# 时钟读法沿用本脚本已有的 `ms_now()`（python3）⇒ 每行带一个 ~40 ms 的**常量**
# 启动开销。对秒级的两臂是 2~4 % 偏差，且三行同法可比；不拿去跟库内 ns/op 混读。
time_once_ms() {
  local start end
  start="$(ms_now)"
  "$@" >/dev/null 2>&1 || true
  end="$(ms_now)"
  echo $((end - start))
}

# record_arm <臂名> <note> <命令...>：先空跑一次预热（不计入），再跑 3 次取中位/最小/最大。
# 预热必需：首轮实测 formal-arm-engine 的三个样本是 667 / 126 / 125 ms——
# 冷启动（dyld / 页缓存）会把 min 拉到完全不可读。取中位而不取均值同理：
# 3 次里一次被系统调度打断就会把均值拖高 30 %。
record_arm() {
  local arm="$1" note="$2" a b c sorted lo med hi
  shift 2
  "$@" >/dev/null 2>&1 || true
  a="$(time_once_ms "$@")"
  b="$(time_once_ms "$@")"
  c="$(time_once_ms "$@")"
  sorted="$(printf '%s\n' "$a" "$b" "$c" | sort -n)"
  lo="$(printf '%s\n' "$sorted" | sed -n '1p')"
  med="$(printf '%s\n' "$sorted" | sed -n '2p')"
  hi="$(printf '%s\n' "$sorted" | sed -n '3p')"
  echo "$(date -u +%Y-%m-%dT%H:%M:%SZ),${arm},3,${med},${lo},${hi},${note}" >>"$ARM_CSV"
  echo "  ${arm} = ${med} ms（3 次 ${a}/${b}/${c}）"
}

echo "环境：$RUSTC_VERSION / $CARGO_VERSION / $HOST / $CORES 核 / $((MEM_BYTES / 1024 / 1024 / 1024)) GiB"
echo "输出：${OUT_DIR}（原始日志：${RAW_DIR}）"

BUILD_CSV="$OUT_DIR/build-time.csv"
if [[ ! -f "$BUILD_CSV" ]]; then
  echo "captured_at_utc,mode,target_dir,seconds,exit,status,artifact_bytes,rustc,host,cores,mem_bytes" >"$BUILD_CSV"
fi

# record_build <mode> <target_dir> <日志文件> <命令...>
record_build() {
  local mode="$1" target="$2" log="$3"
  shift 3
  local start end secs status code artifact
  echo "▶ build/${mode}：$*"
  start="$(ms_now)"
  if [[ -n "$target" ]]; then
    CARGO_TARGET_DIR="$target" "$@" >"$log" 2>&1
  else
    "$@" >"$log" 2>&1
  fi
  code=$?
  end="$(ms_now)"
  secs=$(( (end - start) / 1000 ))
  if [[ "$code" -eq 0 ]]; then status=PASS; else status=FAIL; fi
  if [[ -n "$target" ]]; then
    artifact="$(dir_bytes "$target")"
  else
    artifact="$(dir_bytes target/release)"
  fi
  echo "$(date -u +%Y-%m-%dT%H:%M:%SZ),$mode,${target:-target},$secs,$code,$status,$artifact,$RUSTC_VERSION,$HOST,$CORES,$MEM_BYTES" >>"$BUILD_CSV"
  echo "  $mode = $secs s（${status}，退出码 ${code}，产物 $artifact 字节）"
  [[ "$code" -eq 0 ]] || tail -n 15 "$log" | sed 's/^/    /'
  return "$code"
}

FAILED=0

if wants build; then
  # 1) 无改动增量构建：cargo 判定全部 fresh 时的固定开销（调度 + 元数据）。
  record_build "hot-noop" "" "$RAW_DIR/build-hot-noop.log" \
    cargo build ${FLAGS[@]+"${FLAGS[@]}"} --workspace --release || FAILED=1
  # 2) 改动底层 crate 后的增量构建：真实开发循环里最常见的一次「等编译」。
  #    触碰 kernel 会连带重建全部下游 crate，比触碰叶子 crate 更有代表性。
  touch crates/kernel/src/lib.rs
  record_build "hot-touched-kernel" "" "$RAW_DIR/build-hot-touched.log" \
    cargo build ${FLAGS[@]+"${FLAGS[@]}"} --workspace --release || FAILED=1
  # 3) 冷构建：空 target 目录全量编译。默认不跑（本机实测十几分钟），
  #    需要时用 --cold 显式开启。
  if [[ "$COLD" -eq 1 ]]; then
    COLD_DIR="$(mktemp -d "${TMPDIR:-/tmp}/jpa-cold-target.XXXXXX")"
    echo "冷构建 target：${COLD_DIR}（结束后删除）"
    record_build "cold-full" "$COLD_DIR" "$RAW_DIR/build-cold.log" \
      cargo build ${FLAGS[@]+"${FLAGS[@]}"} --workspace --release || FAILED=1
    rm -rf "$COLD_DIR"
  else
    echo "○ 跳过冷构建（加 --cold 开启）"
    echo "$(date -u +%Y-%m-%dT%H:%M:%SZ),cold-full,未采集,,,SKIPPED,,,," >>"$BUILD_CSV"
  fi
fi

if wants cli; then
  echo "▶ cli/端到端延迟"
  JPA_PERF_CSV="$OUT_DIR/cli-latency.csv" \
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-app-cli --test perf_baseline -- --ignored --nocapture \
    >"$RAW_DIR/cli-latency.log" 2>&1 || FAILED=1
  grep -E '^\[perf:' "$RAW_DIR/cli-latency.log" | sed 's/^/  /'
fi

if wants kernel; then
  echo "▶ kernel/类型微基准"
  JPA_KERNEL_BENCH_CSV="$OUT_DIR/kernel-types.csv" \
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-kernel --test bench_types -- --ignored --nocapture \
    >"$RAW_DIR/kernel-types.log" 2>&1 || FAILED=1
  grep -cE '^\[bench:release\]' "$RAW_DIR/kernel-types.log" | sed 's/^/  采集条数: /'
fi

if wants rss; then
  # WP-P1-007 的双源实测校准行：RSS 增量 / 计数器增量 / 偏差 / 页大小。
  # 这一行同时是「资源探测不是假的」这条断言的原始证据，归档而不只留在终端。
  echo "▶ task/RSS 双源实测校准"
  cargo test ${FLAGS[@]+"${FLAGS[@]}"} -p jpa-task --test resource_budget -- --nocapture \
    >"$RAW_DIR/rss-calibration.log" 2>&1 || FAILED=1
  grep -E '^\[WP-P1-007 实测校准\]' "$RAW_DIR/rss-calibration.log" | sed 's/^/  /'
fi

if wants cpu; then
  # P4 Stage 3.5：CPU 聚合的键基数成本模型 + 键预算上界实测。
  # 两个作用，缺一不成立：
  # ① 采数据——把「每键多少字节、预算压掉多少」写进日志归档；
  # ② release 档语义回归——整个文件（含不标 ignore 的用例）都在 --release 下跑，
  #    首轮实测正是靠它抓到「有副作用的调用写在 debug_assert! 参数位上」导致
  #    release 档四轴吸收全变空操作。只跑 debug 的门禁永远抓不到这类缺陷。
  echo "▶ analysis-cpu/键基数成本与预算上界（release）"
  cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-analysis-cpu --test resource_budget \
    -- --ignored --nocapture --test-threads=1 \
    >"$RAW_DIR/cpu-key-budget.log" 2>&1 || FAILED=1
  grep -E '键(基数成本模型|预算)：' "$RAW_DIR/cpu-key-budget.log" | sed 's/^/  /'
  # 整包在 release 下再过一遍（不含 ignore）：golden 逐数字对账与 semantics 负例
  # 都带硬数字，它们才是能拦住「release 与 debug 行为不一致」的那张网。
  cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-analysis-cpu \
    >"$RAW_DIR/cpu-release-semantics.log" 2>&1 || FAILED=1
  grep -E '^test result:' "$RAW_DIR/cpu-release-semantics.log" | sed 's/^/  release 档: /'
fi

if wants p8; then
  # P8 检测/根因开销（入口文档 `JPA-P8-入口门禁判定与合规偏差.md` §0：「P8 的检测开销
  # 进入 JPA-04-011 §22 的可测面，原型臂 + 正式臂各一次实测，但不跨机复现」）。
  # 两个数据件口径不同，不能互读：
  #   ① p8-detect.csv / p8-root-cause.csv —— 库内 ns/op，不含 IO，线性度硬断言在测试里；
  #   ② p8-arm-e2e.csv —— 进程级墙钟 ms，含启动与读写，只回答「用户等多久」。
  echo "▶ p8/检测与根因开销（release）"
  JPA_P8_DETECT_CSV="$OUT_DIR/p8-detect.csv" \
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-analysis-anomaly --test bench_detect \
    -- --ignored --nocapture >"$RAW_DIR/p8-detect.log" 2>&1 || FAILED=1
  grep -cE '^\[bench:release\]' "$RAW_DIR/p8-detect.log" | sed 's/^/  检测侧采集条数: /'
  grep -E '^\[(linearity|shape)\]' "$RAW_DIR/p8-detect.log" | sed 's/^/  /'
  JPA_P8_ROOT_CAUSE_CSV="$OUT_DIR/p8-root-cause.csv" \
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-analysis-root-cause --test bench_engine \
    -- --ignored --nocapture >"$RAW_DIR/p8-root-cause.log" 2>&1 || FAILED=1
  grep -cE '^\[bench:release\]' "$RAW_DIR/p8-root-cause.log" | sed 's/^/  根因侧采集条数: /'
  grep -E '^\[(linearity|quadratic|shape)\]' "$RAW_DIR/p8-root-cause.log" | sed 's/^/  /'

  # —— 两臂进程级墙钟 ——
  # 先把两个产物 build 出来再直接执行：`cargo run` 每次带 0.2~0.4 s 新鲜度判定，
  # 而正式臂本体也就几秒——把 cargo 的调度算进「引擎开销」会得出假数字。
  ARM_CSV="$OUT_DIR/p8-arm-e2e.csv"
  if [[ ! -f "$ARM_CSV" ]]; then
    echo "captured_at_utc,arm,runs,median_ms,min_ms,max_ms,note" >"$ARM_CSV"
  fi
  P8_WORK="$RAW_DIR/p8-arms"
  mkdir -p "$P8_WORK/obs"
  if cargo build ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-17-diagnosis \
       >"$RAW_DIR/p8-build-poc.log" 2>&1 &&
     cargo build ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-application --example poc17_engine_eval \
       >"$RAW_DIR/p8-build-engine.log" 2>&1; then
    P8_POC="poc/target/release/poc-17-diagnosis"
    P8_ENGINE="target/release/examples/poc17_engine_eval"
    # 前置两步只造输入，不计时（它们不是 P8 要量的东西）。
    "$P8_POC" --dump-truth "$P8_WORK/ground-truth.json" >/dev/null 2>&1 || true
    "$P8_POC" --emit-observations --observations-root "$P8_WORK/obs" >/dev/null 2>&1 || true
    record_arm "prototype-arm" "原型臂：既有 Finding + 静态阈值，P8 前的基线形态" \
      "$P8_POC" --split EVALUATION
    record_arm "formal-arm-engine" "正式臂：analysis-anomaly 检测 + analysis-root-cause 引擎，只出事实不判分" \
      "$P8_ENGINE" --truth "$P8_WORK/ground-truth.json" --observations "$P8_WORK/obs" \
      --fixtures "$ROOT/poc/poc-17-diagnosis/fixtures" --out "$P8_WORK/engine-report.json" --split EVALUATION
    record_arm "formal-arm-eval" "正式臂评测：poc 侧按 §20.4 出判定（口径住在 poc 侧，非 P8 引擎开销）" \
      "$P8_POC" --engine-report "$P8_WORK/engine-report.json" \
      --observations-root "$P8_WORK/obs" --report "$P8_WORK/engine-arm-report.md"
  else
    echo "  ○ 两臂产物 build 失败，只跳 e2e（库内基准已落盘）" \
      | tee "$RAW_DIR/p8-build-skipped.txt"
    tail -n 10 "$RAW_DIR/p8-build-poc.log" "$RAW_DIR/p8-build-engine.log" 2>/dev/null | sed 's/^/    /'
    FAILED=1
  fi
fi

if wants mem; then
  # D-90 补账（P10）：内存链规模曲线 —— 合成阶梯 + 真实 HPROF 六段归因。
  # 刻意放在最后：这是本轮最长的两步，前面那些短步骤的日志应当先拿到手。
  #
  # 三条接线缺一个就是「写了但跑不到」：
  # ① JPA_MEM_SCALE_CSV 必须是绝对路径——cargo 把集成测试二进制的 cwd 设成**包目录**
  #    （crates/analysis-memory 与 crates/application），传相对路径会让 CSV 落到包目录里去；
  # ② JPA_PERF_MEASURE=1 是测量闸门，不设时两个文件只跑冒烟且不写行（防误进常规轮）；
  # ③ --test-threads=1 必需：两个文件都用 `#[global_allocator]` 的活量增量做锚，
  #    并发跑会把别人的分配算到本 stage 头上。
  RUN_ID="${STAMP}-$(git rev-parse --short HEAD 2>/dev/null || echo nogit)"
  echo "▶ memory-scale/内存链规模曲线（release，run_id=${RUN_ID}）"
  if [[ "$MEM_BYTES" -gt 0 ]]; then
    echo "  RAM=${MEM_BYTES} 字节 ⇒ 内存保护闸门可用"
  else
    # 披露而不是失败（与 ms_now 退化时往 stderr 喊一声同口径）。
    echo "  RAM 未知 ⇒ 只跑 N1~N3 + gd-p10-h0（ext 档仅按 ANALYSIS_BUDGET 判）" >&2
  fi
  # 两个档位旋钮只回显、不设默认值（未设 = 测试自己跑全档）：
  #   JPA_SCALE_TIERS  逗号清单，未选中的档落 Skipped 行而不是静默缺失；
  #   JPA_SCALE_TIER   =big 才放开 N4/N5。
  # 首轮实测：16 GiB 单机上 N3-wide（8 边/节点）与 N3-tall（root 扇出 98 900）
  # 单档成本高于 N3 本身，而测件把行攒到循环结束才写⇒「跑到一半」等于「一无所获」。
  # 测件改为逐档落盘后，这两个旋钮就是控制采证窗口的唯一入口（口径见画像件 P10）。
  echo "  JPA_SCALE_TIERS=${JPA_SCALE_TIERS:-<未设 ⇒ 全档>} / JPA_SCALE_TIER=${JPA_SCALE_TIER:-<未设 ⇒ N4/N5 落 Skipped>}"
  JPA_PERF_MEASURE=1 \
  JPA_MEM_SCALE_CSV="$OUT_DIR/memory-scale.csv" \
  JPA_RUN_ID="$RUN_ID" \
  JPA_MACHINE_RAM_BYTES="$MEM_BYTES" \
  JPA_SCALE_TIERS="${JPA_SCALE_TIERS-}" \
  JPA_SCALE_TIER="${JPA_SCALE_TIER-}" \
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-analysis-memory --test resource_budget \
    -- --ignored --nocapture --test-threads=1 \
    >"$RAW_DIR/memory-scale.log" 2>&1 || FAILED=1
  grep -E '^(合成阶梯|超预算三态|并行分片探针|冒烟完成):?' "$RAW_DIR/memory-scale.log" | sed 's/^/  /'
  # 真实 HPROF 链只能住 application 层：`analysis-memory` 禁依赖 `parser-*`，
  # dev-dependency 同样被 architecture_guard 拦（deps_of 的 kind 集合含 dev）。
  # 外部件不在本脚本里设——`JPA_SCALE_HPROF` 的敏感路径不得进日志（日志目录是 git 跟踪的）。
  JPA_PERF_MEASURE=1 \
  JPA_MEM_SCALE_CSV="$OUT_DIR/memory-scale.csv" \
  JPA_RUN_ID="$RUN_ID" \
  JPA_MACHINE_RAM_BYTES="$MEM_BYTES" \
    cargo test ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-application --test memory_scale_baseline \
    -- --ignored --nocapture --test-threads=1 \
    >>"$RAW_DIR/memory-scale.log" 2>&1 || FAILED=1
  grep -E 'gd-p10-h0:|^test result:' "$RAW_DIR/memory-scale.log" | sed 's/^/  /'
  # 这里只报行数、不判数值：全 0 的表与取数失败的表在计数上看不出区别（D-288），
  # 因此下面只做一个 grep -c 的行数汇总，数值合法性交给 scripts/dev/mem-scale-report.py 的哨兵。
  grep -cE '^[0-9]{4}-[0-9]{2}-[0-9]{2}T' "$OUT_DIR/memory-scale.csv" | sed 's/^/  memory-scale.csv 累计行数: /'
fi

echo "────────────────────────────"
if [[ "$FAILED" -eq 0 ]]; then
  echo "基线采集：完成（原始日志见 ${RAW_DIR}）"
else
  echo "基线采集：存在失败步骤（原始日志见 ${RAW_DIR}）"
fi
exit "$FAILED"
