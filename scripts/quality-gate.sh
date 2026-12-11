#!/usr/bin/env bash
# 本地等价质量门禁（JPA-09-003 §10.2、JPA-09-005 §4.2 WP-P1-001）。
#
# 为什么需要它：仓库当前 `git remote -v` 为空，GitHub Actions 上的
# `.github/workflows/ci.yml` 永远不会被触发，因此把同一套命令序列落到脚本里，
# 保证「门禁真实执行过」在本机可证明、可复跑、可归档原始输出。
#
# 用法：
#   scripts/quality-gate.sh                 # 全量执行并归档原始输出
#   scripts/quality-gate.sh --fast          # 只跑 fmt/check/clippy（提交前自查）
#   scripts/quality-gate.sh --offline       # 追加 --offline（无网环境，本项目默认需要）
#   scripts/quality-gate.sh --baseline      # 追加 13-baseline（性能基线，产 CSV 不做判定）
#   scripts/quality-gate.sh --no-poc        # 跳过 PoC 实跑步骤 10/11/12、16~19、21/22、23/24、25/25b、27~30 与 31/31b/32（PoC 侧未改动时沿用既有归档轮）
#   scripts/quality-gate.sh --fuzz          # 追加 20-fuzz-smoke（全目标 fuzz 烟雾测，任一新崩溃判红）
#   scripts/quality-gate.sh --fuzz-seconds N # 20-fuzz-smoke 的单目标时长，默认 30（基线轮用 ≥120）
#   scripts/quality-gate.sh --busy-limit N    # 性能门槛步骤（12/17）的起测前 busy% 上限，默认 25
#   scripts/quality-gate.sh --load-limit N    # 同上的 load(1m) 兜底上限，默认 ncpu/2（⇒ D-26）
#   scripts/quality-gate.sh --load-wait M    # 不达标时的等待预算（分钟），默认 15
#   scripts/quality-gate.sh --out DIR       # 指定原始输出归档目录
#
# 取证件落点纪律（⇒ P8 入口文档 PD-95）：**不要把门禁的控制台输出重定向到
# `target/` 下面**。13-baseline 的 build-time 臂会在工作树上做全量 release 编译，
# 期间 `target/` 是可以整体消失的（P8 首轮实测：`target/p8-gate-console.log` 与
# 同轮 `target/release/deps` 一起没了，那一步以 `could not write output …
# No such file or directory` 判红）。控制台请落仓库根或 `.scratch/`（已 gitignore）：
#   nohup scripts/quality-gate.sh … > .scratch/gate-console.log 2>&1 &
#
# 步骤清单（P2 新增 12/13/14）：
#   01~05 主 workspace：fmt / check / clippy / test / release build
#   06~11 PoC workspace：格式 / clippy / 测试 + POC-01/02/06 实跑
#   12-poc-07    存储选型实跑（1,000,000 行 × 3 次 × 三臂，计划 §11）。退出码同时
#                编码**结果正确性**与 **POC-07 §9.2 DoD-4 性能门槛**（D-11）；
#                延迟类超门槛时逐项改跑单臂隔离 20 样本并以那一次为准（§9.6）；
#                环境不达标（busy% > 25 或 load(1m) > ncpu/2）时记 DEFERRED，不拿脏数据判定。
#   16-poc-03    JFR record 解码实跑（GD-001 + 18 份损坏语料 + 四层交叉验证，计划 §6）
#   17-poc-08    大规模数据处理实跑（S0~S4，约 10 分钟、峰值工作集 ~4 GiB，计划 §11）
#   18-poc-11    GC 与线程分析实跑（需先跑 poc/poc-11-analysis/java/collect.sh 采样本，计划 §14）；
#                P6 Stage 0.3 起同时要求 §14.3 三项补验判定表（vp-*.json 四快照）
#   19-poc-15    egui 离屏帧实跑（四页 × 三规模，计划 §18）
#   21-poc-05    CPU Profile 解析实跑（三臂：JFR ExecutionSample + 合成 collapsed
#                + 手工变体，计划 §8）。P4 入口硬前置。
#   22-poc-10    Profile 聚合与火焰图实跑（§13.5 golden 逐数字对账 + §13.4 五条
#                负例 + 1k/10k/100k/1M 渲染规模档，计划 §13）。P4 入口硬前置。
#                16~19 的退出码语义：0=PASS、2=CONDITIONAL 同样算通过（PoC 的合法
#                结论），且必须在校验日志里出现判定表标题才算真跑（防空跑也绿）。
#   23-poc-04    HPROF 解析实跑（JPA-03-007 §3.2–§3.6、JPA-09-004 §7：11 个解析面 +
#                §7.4 十项实验 + §7.5 六条通过条件 + §7.6 四条禁令负例）。三臂输入 =
#                合成件（真值内生）+ JDK 21 arm64 真实 dump + JDK 8 x86_64 真实 dump
#                （identifier size 32/64 两臂）。P5 入口硬前置（计划 Stage 0.4）。
#   23b-poc-04-selftest  不读任何夹具的自证臂：夹具缺席时仍须证明 4 条禁令被拒
#                （与 21b/22b 同构的第二道防空跑探针）。
#   24-poc-09    对象图 / 支配树 / Retained Size 三臂对账实跑（JPA-04-004/005、
#                JPA-09-004 §12.3 八项算法逐项判定）。三臂 = 内生真值 golden +
#                Python 参考实现 + Rust 臂（P5 裁定 §2，任一臂不得冒充另外两臂）。
#                --census-json 由 23 步同轮产出，且 run.rs 校验其 synth_file 与本次
#                dump 同源，不同源则 E7 记 NOT_RUN（拿别的文件背书 = 假绿）。
#   24b-poc-09-selftest  构造图定义法自测：不依赖 HPROF 文件，用已知支配关系直接验
#                Lengauer-Tarjan 实现本身（含环、双入口环、不可达臂）。
#   25-poc-12    OTLP 离线接入 + Trace 跨源关联实跑（JPA-09-004 §15，P6 入口硬前置，
#                计划 Stage 0.2）。三张判定表：§15.3 十项数据来源、§15.4 六策略
#                「正确/误归属/漏关联」三数、§15.5 五通过条件。误归属合计非 0 即判红。
#   25b-poc-12-selftest  构造面反证表：不读夹具，只用手工构造的世界验五通过条件
#                不是被空跑蒙过的（每条都含「改坏必须翻红」臂，与 21b/22b/23b/24b 同构）。
#   ── P7 在线监控诊断（计划 §Stage 9.5，O3 收口）──
#   26-bridge-build  编 JmxBridge + AttachBridge 两族 Java 桥源（JDK 21 -Xlint:all），不启 JVM。
#   27-poc-13        在线四臂真机跑（Process Discovery/Attach/Thread Dump/Capability）；无 JDK ⇒ CONDITIONAL。
#   27b-poc-13-selftest  attach 假源判定面构造反证（cargo test -p jpa-collector-attach，不依赖真 JVM）。
#   28-poc-14        D/E 臂诊断安全与开销（--arm e1 有界）；缺 JDK/jvmti.h/dylib ⇒ CONDITIONAL。
#   28b-poc-14-selftest  诊断安全八要素 + §17.5 代码级反证（cargo test -p jpa-diagnostics）。
#   29-poc-18        跨平台编译面矩阵（run-matrix.sh；macOS 两臂须 PASS，Windows/Linux BLOCKED/UNVERIFIED 属预期）。
#   30-live-smoke    Attach/ThreadDump 真机冒烟（复用 smoke.sh，写 RUN_DIR 临时目录不覆写已归档证据）；无 JDK ⇒ CONDITIONAL。
#   13-baseline  调 scripts/baseline.sh，只产 CSV 不做阈值判定（需显式 --baseline）
#   20-fuzz-smoke 每个 fuzz 目标各跑 --fuzz-seconds 秒（默认 30 s），任何新崩溃
#                都判红（计划 §10 与 §6.3）。需显式 `--fuzz`：一轮完整基线是全部目标×
#                ≥120 s 加 sanitizer 构建，不该拖长可随时重跑的门禁轮；
#                不跑时留 `SKIPPED(需 --fuzz)` 留痕。语料从 `fuzz/corpus/` 复制到
#                `fuzz/sessions/<stamp>/` 再喂，保证入库种子不被 libFuzzer 回写。
#   14-console-sync 把已脱敏的 PoC 步骤日志回写为 `POC-0X-console.txt`（同源关系由门禁保证）
#   15-redact-scan  扫描归档与 PoC console 是否仍含个人主目录路径（脱敏自检）；
#                   同样覆盖 evidence/ 下的增量复验汇总件 `POST-DOCS-VERIFY-*.txt`
#                   ——它们也是入库文件，P3 Stage B 前曾是自检盲区（⇒ 清单 D-46）。
#                   P7 起再纳入 `poc/reports/data/POC-1[34]-*`（在线采集证据件，
#                   带真实 PID / 主机名 / 编译期路径 ⇒ PD-55）
#
# 为什么需要 `--no-poc`：计划 §11 的一轮定稿纪律明写「不重跑 PoC（重跑会刷新逐轮
# 数值使文档失配）」，而 10/11/12 三步是 `cargo run --release`，会覆写
# `poc/reports/data/POC-0X-*.json`——那些正是已归档报告逐表引用的原始数据。因此
# 在只改 `crates/` 的增补轮里，重跑会覆盖掉自己引用的证据。本开关只跳过三个**实跑**
# 步骤与依赖它们的 14-console-sync：06~09（PoC 的 fmt / clippy / test）仍照常执行，
# 它们不写报告文件。跳过不是敷衍：`summary.txt` 会留下 `SKIPPED(--no-poc)` 行，
# 索引里也能看到哪些步骤本轮没跑，而跳过是否成立的条件
# （`git status --porcelain poc/` 自上一轮无新改动）由调用方在归档说明里逐轮登记。
set -euo pipefail
# macOS 自带的 bash 3.2 在 UTF-8 locale 下会把紧跟变量名的全角字符（如‘：’）字节
# 误归入标识符，触发假“unbound variable”。与 collect-jdk21.sh / verify.sh 统一处理。
export LC_ALL=C

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT_DIR="docs/reports/evidence"
FAST=0
WITH_BASELINE=0
SKIP_POC=0
# 计划 §10 的 fuzz 烟雾测：默认不跑（一轮基线是全部目标×≥120 s，还要加 sanitizer
# 构建，不该拖长门禁轮），需显式 `--fuzz`；单目标时长用 `--fuzz-seconds` 调。
WITH_FUZZ=0
FUZZ_SECONDS=30
# 计划 §10 与 §6.3、§7.3、§Stage 3 的 fuzz 目标全集（P3 四个 + P4 parse_profile
# + P5 parse_hprof + P6 parse_otel + P7 parse_bridge_frame + P8 detect_anomaly
# + P9 tool_call_input），与
# `fuzz/fuzz_targets/*.rs` 一一对应；两边是否真的一一对应由 `run_fuzz_smoke()`
# 开头的集合相等断言把守，不接受只改一边。
# P7 语料目录名取 `$TARGET`（= parse_bridge_frame），计划字面写的是
# `fuzz/corpus/bridge/`；下面的目录存在性断言用的是 `$TARGET`，故按门禁口径命名，
# 差额登记为入口文档偏差（改脚本会同时改掉「清单=目录」这条断言的形状）。
# P8 的第八目标不叫 `parse_*`：P8 无新 parser，不可信字节改从**库里的 JSON 列**
# 进来，被测面是「反序列化 + 统计核」（入口文档 **D-264**）。
# P9 的第九目标同样不叫 `parse_*`（裁定 **C7**）：测的是统一 Tool / Skill 输入模型
# 的三条安全语义与 manifest 双臂同源（计划 §Stage 9）。
FUZZ_TARGETS="parse_jfr parse_gc_log parse_thread_dump parse_profile parse_hprof parse_otel parse_bridge_frame detect_anomaly tool_call_input"
CARGO_FLAGS=()

# 必须在首次 shift 之前采集，否则归档索引里的「复现命令」就丢了原始参数。
INVOCATION="scripts/quality-gate.sh $*"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --fast) FAST=1; shift ;;
    --baseline) WITH_BASELINE=1; shift ;;
    --no-poc) SKIP_POC=1; shift ;;
    --fuzz) WITH_FUZZ=1; shift ;;
    --fuzz-seconds) FUZZ_SECONDS="$2"; shift 2 ;;
    --offline) CARGO_FLAGS+=("--offline"); shift ;;
    --out) OUT_DIR="$2"; shift 2 ;;
    # 性能门槛步骤（12 / 17）的环境上限与等待预算，默认 busy% ≤ 25、load ≤ ncpu/2、15 分钟。
    --busy-limit) BUSY_LIMIT="$2"; shift 2 ;;
    --load-limit) LOAD_LIMIT="$2"; shift 2 ;;
    --load-wait) LOAD_WAIT_MIN="$2"; shift 2 ;;
    -h | --help)
      sed -n '1,40p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "未知参数：$1" >&2
      exit 64
      ;;
  esac
done

STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN_DIR="$OUT_DIR/$STAMP"
mkdir -p "$RUN_DIR"

CARGO_VERSION="$(cargo --version 2>/dev/null | head -1)"
RUSTC_VERSION="$(rustc --version 2>/dev/null | head -1)"
# 不能写 `cargo clippy --version 2>&1 | head -1`：`set -o pipefail` 下 head 提前关管
# 会让上游收到 SIGPIPE 而整条流水线判失败，从而多拼一行无关文本。
CLIPPY_VERSION="$(cargo clippy --version 2>/dev/null | head -1 || true)"
if [[ -z "$CLIPPY_VERSION" ]]; then
  CLIPPY_VERSION="不可用"
fi
FLAGS_TEXT="（无）"
if [[ ${#CARGO_FLAGS[@]} -gt 0 ]]; then
  FLAGS_TEXT="${CARGO_FLAGS[*]}"
fi
echo "环境：$RUSTC_VERSION / $CARGO_VERSION / clippy $CLIPPY_VERSION"

STATUS_FILE="$RUN_DIR/summary.txt"
{
  echo "JPA 质量门禁原始输出"
  echo "时间(UTC)   : $STAMP"
  echo "主机        : $(uname -srm)"
  echo "rustc       : $RUSTC_VERSION"
  echo "cargo       : $CARGO_VERSION"
  echo "clippy      : $CLIPPY_VERSION"
  echo "cargo 参数  : $FLAGS_TEXT"
  echo "Git 提交    : $(git rev-parse HEAD 2>/dev/null || echo '未提交')"
  echo "Git 分支    : $(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo '未知')"
  echo "工作树状态  : $(git status --porcelain 2>/dev/null | wc -l | tr -d ' ') 个未提交变更"
  echo "主 workspace: $(ls crates 2>/dev/null | tr '\n' ' ')"
  echo "poc 成员    : $(ls -d poc/poc-* 2>/dev/null | xargs -n1 basename 2>/dev/null | tr '\n' ' ')"
} >"$STATUS_FILE"

FAILED=0

# ── 证据时效自检（P3 计划 §1；根治 R-30 与「拿旧证据判新代码」）───────────────
# 为什么需要：P2 曾出现「归档轮之后又改了代码，但文档仍引用那一轮的 PASS」。
# 单看 mtime 不够（改注释、touch 都会动它，而 checkout 可能把 mtime 刷新得比
# 归档更晚），所以**内容哈希优先于 mtime**：
#   · src_digest_start / src_digest_end：轮内不一致 ⇒ 跑门禁的同时有人在改代码，
#     这一轮的证据根本不自洽；
#   · latest_code_mtime > archive_started ⇒ 有源文件在本轮开始之后被动过，标
#     EVIDENCE_STALE（不直接判 FAIL，但必须在归档与清单里留痕）。
code_files() {
  find crates poc -type f -name '*.rs' -path '*/src/*' -not -path '*/target/*' 2>/dev/null \
    | LC_ALL=C sort
}

# src_digest：全部 .rs 按路径排序后的汇总哈希（取前 16 位，够定位且能写进文档）。
src_digest() {
  code_files | xargs shasum -a 256 2>/dev/null | shasum -a 256 | cut -c1-16
}

# file_mtime <路径>：BSD `stat -f` 与 GNU `stat -c` 两套语法都要照顾。
file_mtime() {
  stat -f %m "$1" 2>/dev/null || stat -c %Y "$1" 2>/dev/null || true
}

# latest_code_mtime：源文件里最新的 mtime（读不到则为 0，不阻断门禁）。
latest_code_mtime() {
  local f m
  LATEST=0
  while IFS= read -r f; do
    [[ -n "$f" ]] || continue
    m="$(file_mtime "$f")"
    if [[ -n "$m" ]] && (( m > LATEST )); then
      LATEST=$m
    fi
  done < <(code_files)
  echo "$LATEST"
}

ARCHIVE_STARTED_EPOCH="$(date -u +%s)"
SRC_DIGEST_START="$(src_digest)"
LATEST_CODE_MTIME="$(latest_code_mtime)"

# ── 归档脱敏（计划 §11「PoC console 统一脱敏 /Users/」）──────────────────────
# 为什么落在门禁层而不是逐个改 PoC 的 println：归档的是 cargo 自己的 stderr
# （`Compiling … /Users/<you>/…`、`$HOME/.cargo/config` 告警），PoC 代码根本管不到这些行。
# 在唯一写盘出口处脱敏，才能覆盖全部步骤；PoC 产物文件侧另有 poc-07 的 `redact()`。
# 每个规则前面必须自带 -e：只给 sed 写一次 `-e` 时，后面的规则会被当成文件名。
REDACT_RULES=(
  -e 's|/Users/[^/[:space:]":,;)]*|$HOME|g'
  -e 's|/home/[^/[:space:]":,;)]*|$HOME|g'
)
if [[ -n "${HOME:-}" ]]; then
  # 双引号里的 `\$HOME` 展开为字面 `$HOME`，正是替换文本想要的写法。
  REDACT_RULES+=(-e "s|$HOME|\$HOME|g")
fi

NCPU="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 8)"
# 环境门的主判据是 **busy% = 100 − %idle**，不是 load average（⇒ D-26）。
# 反证来自本机 2026-12-01 的实测：`vm.loadavg = 2.10` 时 `top` 第二次采样给
# `%idle = 88.16`、`iostat` 给 86~87，前五名 CPU 消费者（Qoder Helper 33.1% /
# WindowServer 27.6% …）合计不足 1 核——机器其实闲着。macOS 的 load average 含
# 不可中断/IO 等待线程且衰减慢，以它当主门（曾取 ncpu/4 = 2）会系统性等到超时：
# ABORTED-20261201T004220Z 的 12-poc-07 就是这么只剩 DEFERRED 的。
BUSY_LIMIT="${BUSY_LIMIT:-25}"
# load 降为**风暴兜底**（仍取 ncpu/2）：它挡的是 r2 那种门禁自我污染（`poc-08` 占
# 630.9% CPU 时 load 与 busy% 同时爆表），也挡编译风暴，但不作为唯一判据。
# 为什么还要留一个上限：2026-12-01 的 r1/r2 轮显示 load(1m) 3.44~3.64 足以把
# `B-hybrid` 读路径整体抬升（同进程 `thread-filter` p50 114.25 → 144.13 ms），
# 那测的是邻居负载而不是被测代码。
LOAD_LIMIT="${LOAD_LIMIT:-$(( NCPU / 2 > 0 ? NCPU / 2 : 1 ))}"
LOAD_WAIT_MIN="${LOAD_WAIT_MIN:-15}"

# load1：1 分钟负载均值（macOS 走 `vm.loadavg`，Linux 走 /proc/loadavg）。
load1() {
  sysctl -n vm.loadavg 2>/dev/null | tr -d '{}' | awk '{print $1}' \
    || awk '{print $1}' /proc/loadavg 2>/dev/null || true
}

# idle_pct：打印 0..100 的整数空闲率；读不到输出空串。
# macOS 取 `top -l 2 -n 0 -s 1` 的**第二个**采样（第一个是开机以来均值），
# 行形如 “CPU usage: 7.73% user, 4.9% sys, 88.16% idle” ⇒ %idle 在行尾倒数第二位；
# Linux 用 /proc/stat 两次采样求差（idle+iowait 视为不忙）。
idle_pct() {
  if [[ -r /proc/stat ]]; then
    local t1 t2
    t1="$(awk 'NR==1 { print $2+$3+$4+$5+$6+$7+$8+$9, $5+$6 }' /proc/stat)"
    sleep 1
    t2="$(awk 'NR==1 { print $2+$3+$4+$5+$6+$7+$8+$9, $5+$6 }' /proc/stat)"
    awk -v a="$t1" -v b="$t2" 'BEGIN {
      split(a, x, " "); split(b, y, " ")
      dt = y[1] - x[1]; di = y[2] - x[2]
      if (dt <= 0) { print ""; exit }
      printf "%d", 100 * (1 - di / dt)
    }'
    return 0
  fi
  top -l 2 -n 0 -s 1 2>/dev/null | awk '/CPU usage/ { line = $0 } END {
    if (line == "") { exit }
    n = split(line, a, /[ ,%]+/)
    for (i = 1; i <= n; i++) if (a[i] ~ /^[0-9]+(\.[0-9]+)?$/ && a[i + 1] == "idle") { printf "%d", a[i]; exit }
  }'
}

busy_pct() { # 100 − idle；读不到输出空串
  local i
  i="$(idle_pct)"
  [[ -z "$i" ]] && return 0
  printf '%d' $(( 100 - i ))
}

# top_consumers <日志>：把起测前的前五名 CPU 消费者写进日志，用于事后归因。
# （r2 轮只有“判红”而没有“谁在污染”，只能靠 PoC 自记的 load_avg 反推 ⇒ D-23。）
top_consumers() {
  local log="$1"
  if ps -Aceo pcpu,comm -r >/dev/null 2>&1; then
    ps -Aceo pcpu,comm -r 2>/dev/null | head -6 | sed 's/^/[env]   /' >>"$log"
  else
    ps -eo pcpu,comm --sort=-pcpu 2>/dev/null | head -6 | sed 's/^/[env]   /' >>"$log"
  fi
}

# load_gt <a> <b>：a > b 是否成立（load 是小数，bash 不能直接比）。
load_gt() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a > b) }'; }

# wait_quiet <步骤名> <日志文件>：把环境读数写进日志，不达标则有界等待。
#
# 为什么必须有这一步：本机是用户的日常工作机，12/17 两步判的是延迟与吞吐门槛。
# 实测 2026-12-01 07:13 在 8 核机器上 load(1m)=13.4（Playwright chromium + 另一
# 项目的 node dev server 抢占），同一份 `A-sqlite/time-range` 负载 p50 从归档基线
# 36.64 ms 涨到 180.77 ms（4.9×，p95 252.79 / min 92.26 / max 328.60）——那测的是邻居负载，不是被测代码。
# 口径：主门 busy% ≤ BUSY_LIMIT 且兜底 load(1m) ≤ LOAD_LIMIT；等待后仍超标 ⇒ 记
# **DEFERRED**，既不判 PASS 也不判 FAIL（拿脏数据判红等于把环境噪声写成回归，
# 拿它判绿同样无效），门槛证据沿用最近一次满足本协议的实测轮，并在 summary.txt
# 与清单里留痕。两个上限与等待预算见 --busy-limit/--load-limit/--load-wait。
wait_quiet() {
  local name="$1" log="$2" deadline now l b left
  echo "[env] ${name}：${NCPU} 核，主门 busy% ≤ ${BUSY_LIMIT}、兜底 load(1m) ≤ ${LOAD_LIMIT}，等待预算 ${LOAD_WAIT_MIN} 分钟" >>"$log"
  deadline=$(( $(date -u +%s) + LOAD_WAIT_MIN * 60 ))
  while :; do
    l="$(load1)"
    b="$(busy_pct)"
    if [[ -z "$b" ]]; then
      echo "[env] 读不到 CPU 占用（top//proc/stat 均不可用）→ 不判性能门槛" >>"$log"
      return 1
    fi
    if [[ "$b" -le "$BUSY_LIMIT" ]] && { [[ -z "$l" ]] || ! load_gt "$l" "$LOAD_LIMIT"; }; then
      echo "[env] 起测前实测 busy=${b}% load(1m)=${l:-N/A} → 允许判门槛" >>"$log"
      top_consumers "$log"
      return 0
    fi
    now=$(date -u +%s)
    if (( now >= deadline )); then
      echo "[env] 等待后 busy=${b}% load(1m)=${l:-N/A} 仍超标 → 本步记 DEFERRED，不做门槛判定" >>"$log"
      top_consumers "$log"
      return 1
    fi
    left=$(( (deadline - now) / 60 ))
    echo "[env] busy=${b}% load(1m)=${l:-N/A} 超标，20 s 后复探（剩余 ${left} 分钟）" >>"$log"
    sleep 20
  done
}

# redact_file <源> <目标>：整份重写，不做原地 sed（BSD/GNU 的 -i 语义不一致）。
# **禁止 in==out**：`sed in > out` 的重定向会在读取之前就把文件截断为空——
# 本轮 16-poc-03 的归档就是这么变成 0 字节日志、判定表探针读不到而误判失败。
redact_file() {
  if [[ "$1" == "$2" ]]; then
    echo "redact_file：源与目标同名，拒绝原地脱敏" >&2
    return 1
  fi
  sed "${REDACT_RULES[@]}" "$1" >"$2"
}

# run_step <名称> <命令...>：把 stdout/stderr 原样落到归档，失败不中断后续步骤，
# 这样一次跑完就能看到全部未达标项，而不是逐条重试。
run_step() {
  local name="$1"
  shift
  local log="$RUN_DIR/$name.log"
  local raw="$RUN_DIR/.raw-$name.log"
  echo "▶ ${name}：$*"
  local rc=0
  "$@" >"$raw" 2>&1 || rc=$?
  redact_file "$raw" "$log"
  rm -f "$raw"
  if [[ "$rc" -eq 4 ]]; then
    echo "  ○ $name 未判定（环境负载超上限，见 ${log}）"
    echo "$name=DEFERRED(env-load)" >>"$STATUS_FILE"
  elif [[ "$rc" -eq 0 ]]; then
    echo "  ✓ $name 通过"
    echo "$name=PASS" >>"$STATUS_FILE"
  else
    echo "  ✗ $name 失败（原始输出：${log}，退出码 ${rc}）"
    tail -n 25 "$log" | sed 's/^/    /'
    # 失败自述（P8 首轮教训，⇒ 入口文档 D-286）：编译产物目录在本步期间被清空时，
    # 红的是**取证环境**而不是被测面。这里只**标注**不**改判**——判绿会把一次真实
    # 的环境事故洗成无事，收口轮就拿不到「哪步被环境吃过」这个数字。
    local tag=""
    if grep -q 'could not write output to .*/target/.*: No such file or directory' "$log"; then
      tag=",env:target-vanished"
      echo "    ⚠ 本步失败签名是 target/ 在编译期间消失（环境事故，不是代码回归）"
    fi
    echo "$name=FAIL(rc=${rc}${tag})" >>"$STATUS_FILE"
    FAILED=1
  fi
}

# macOS 自带 bash 3.2 在 `set -u` 下展开空数组会报 unbound variable，统一走这个包装。
FLAGS=()
if [[ ${#CARGO_FLAGS[@]} -gt 0 ]]; then
  FLAGS=("${CARGO_FLAGS[@]}")
fi


# run_poc <步骤名> <crate> <必须出现的探针串> [--perf] <子命令与参数...>
#
# 探针串支持用 `|` 串联多个必需片段（18-poc-11 要同时验 §14.4 通过条件与
# P6 的 §14.3 补验判定表）；只有一个片段时行为与之前逐字一致。
#
# PoC 的退出码有语义：0=PASS、2=CONDITIONAL（有门槛未跑，属合法结论）、
# 1/其他=FAIL。所以这里**不能只认 rc==0**，否则 POC-03/08 的 CONDITIONAL
# 会被门禁当成失败。
#
# 探针串是防「空跑也绿」的：12-poc-07 那条踩过的坑（不带子命令时只打印用法
# 也以 0 退出）。没有真正的判定表落进日志，这一步就判失败。
#
# `--perf`：该步骤的门槛是时间/吞吐类（目前只有 17-poc-08），先过 wait_quiet。
# 负载不达标时记 DEFERRED 而不是拿脏数据判红/判绿。
run_poc() {
  local name="$1" crate="$2" probe_str="$3"
  shift 3
  local perf=0
  if [[ "${1:-}" == "--perf" ]]; then
    perf=1
    shift
  fi
  local raw="$RUN_DIR/.raw-$name.log"
  local rc=0
  : >"$raw"
  if [[ "$perf" -eq 1 ]] && ! wait_quiet "$name" "$raw"; then
    cp "$raw" "$RUN_DIR/$name.log" 2>/dev/null
    rm -f "$raw"
    echo "  ○ $name 未判定：环境不达标，本轮不做门槛判定（见 $name.log 的 [env] 行）"
    echo "$name=DEFERRED(env-load)" >>"$STATUS_FILE"
    return 0
  fi
  cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p "$crate" -- "$@" 2>&1 \
    | tee -a "$raw" >/dev/null || rc=${PIPESTATUS[0]}
  redact_file "$raw" "$RUN_DIR/$name.log"
  rm -f "$raw"
  local -a needles
  IFS='|' read -r -a needles <<<"$probe_str"
  local probe_ok=1 needle
  for needle in "${needles[@]}"; do
    grep -qF "$needle" "$RUN_DIR/$name.log" 2>/dev/null || probe_ok=0
  done
  if [[ "$probe_ok" -eq 1 ]] && { [[ "$rc" -eq 0 || "$rc" -eq 2 ]]; }; then
    local verdict="PASS"
    [[ "$rc" -eq 2 ]] && verdict="PASS(CONDITIONAL)"
    echo "  ✓ ${name} 通过（rc=${rc}，判定表已产出）"
    echo "$name=$verdict" >>"$STATUS_FILE"
  else
    echo "  ✗ ${name} 失败（rc=${rc}；判定表「${probe_str}」$( [[ "$probe_ok" -eq 1 ]] && echo 已产出 || echo 未全部出现)）"
    tail -n 20 "$RUN_DIR/$name.log" 2>/dev/null | sed 's/^/    /'
    echo "$name=FAIL(rc=$rc)" >>"$STATUS_FILE"
    FAILED=1
  fi
}

# run_baseline：13-baseline 的实现。基线**产数据不做判定**（JPA-08-006 §9「阈值须由
# 产品质量策略决定」，本轮不编阈值），所以这一步只记录脚本自身是否跑完。
# 真正让“基线已跑”可证明的是后面的 CSV 快照：没快照的话，归档里只剩一行 PASS。
# run_fuzz_smoke：20-fuzz-smoke 的实现（计划 §10「fuzz 全目标基线」）。
#
# 退出码：0=全部目标都跑完且**没有新崩溃**；3=环境或语料前置不成立（缺 cargo-fuzz
# 或缺入库种子）——这种情况不能假装绿，也不能降级成 proptest（§10 的降级
# 路径只在主路径不成立时才开）；1=至少一个目标报崩或构建失败。
#
# 语料必须**先复制到 `fuzz/sessions/<stamp>/` 再喂**：libFuzzer 会把新覆盖的输入
# 写回传入的目录，直接在 `fuzz/corpus/` 上跑会把入库种子变成不成版的机器产物
# （那目录的内容由 `fuzz/seed-corpus.sh` 唯一决定，是交付物）。
run_fuzz_smoke() {
  local rc=0
  local t
  if ! cargo +nightly fuzz --version >/dev/null 2>&1; then
    # 反引号在双引号里是命令替换：这一行曾真的去执行 `cargo install cargo-fuzz`。
    echo "cargo-fuzz 不可用：主路径要求它，按计划 §10 需先装「cargo install cargo-fuzz」"
    return 3
  fi
  local declared actual
  declared="$(printf '%s\n' $FUZZ_TARGETS | LC_ALL=C sort)"
  actual="$(for f in fuzz/fuzz_targets/*.rs; do basename "$f" .rs; done | LC_ALL=C sort)"
  if [[ "$declared" != "$actual" ]]; then
    echo "FUZZ_TARGETS 与 fuzz/fuzz_targets/ 不一致（上为清单，下为目录实际）："
    diff <(printf '%s\n' "$declared") <(printf '%s\n' "$actual") | sed 's/^/  /'
    return 3
  fi
  for t in $FUZZ_TARGETS; do
    if [[ ! -d "fuzz/corpus/$t" ]]; then
      echo "缺少入库语料 fuzz/corpus/${t}，先跑 fuzz/seed-corpus.sh"
      return 3
    fi
  done
  local session="fuzz/sessions/$(date +%Y%m%d-%H%M%S)"
  mkdir -p "$session"
  for t in $FUZZ_TARGETS; do
    cp -R "fuzz/corpus/$t" "$session/$t"
  done
  echo "会话目录：${session}（入库种子不变）"
  local before after
  before="$(find fuzz/artifacts -type f 2>/dev/null | sort)"
  CARGO_NET_OFFLINE=true cargo +nightly fuzz build || { echo "fuzz 构建失败" ; return 1; }
  local tlog t0 t1
  for t in $FUZZ_TARGETS; do
    echo "▶ fuzz ${t}：-max_total_time=$FUZZ_SECONDS"
    tlog="$session/$t.fuzz-log"
    t0="$(date +%s)"
    # `-artifact_prefix` 由 cargo-fuzz 自己注入（绝对路径 fuzz/artifacts/<target>/），
    # 这里再传一个相对的同名参数只会产生两个真相，故不传。
    # trc 是**本目标**的退出码。早前这里只有累计 rc，于是第一个目标崩了之后，
    # 后面所有目标都被自检段误标成「因崩溃提前退出」——20261207T040310Z 轮里
    # parse_gc_log 真崩，detect_anomaly 等 6 个跑满时限的目标全被记成假红。
    local trc=0
    if ! CARGO_NET_OFFLINE=true cargo +nightly fuzz run "$t" "$session/$t" -- \
      -max_len=65536 -timeout=60 -rss_limit_mb=4096 -max_total_time="$FUZZ_SECONDS" \
      >"$tlog" 2>&1; then
      trc=1
      # 反引号在双引号里是命令替换：这一行曾真的去执行 glob 出来的文件名（Permission denied）。
      # 变量一律带花括号：bash 3.2 在 UTF-8 区域里会把紧跟全角标点的字节读进变量名，
      # `${trc}，` 变成未绑定变量并把 `set -u` 的整步炸掉（探针实测）。
      echo "  ✗ ${t} 报崩（rc=${trc}，现场在 fuzz/artifacts/${t}/，需转写回「crates/*/tests/fuzz_regressions.rs」）"
      rc=1
    fi
    t1=$(( $(date +%s) - t0 ))
    tail -3 "$tlog" | sed 's/^/  /'
    # 两道「这一步是否真的跑了」自检，都是本机踩过的坑：
    # 1) 时限 flag 名字写错时 libFuzzer 只打一行 WARNING 就照跑（曾把 -duration 当成
    #    生效参数，结果全部目标全靠崩溃才退出，「各 130 s」是假的）；
    # 2) 提前退出（非时限触发）也会让日志看起来正常收尾。
    if grep -q 'unrecognized flag' "$tlog"; then
      echo "  ✗ $t 有 flag 未被 libFuzzer 识别，时限可能没生效："
      grep 'unrecognized flag' "$tlog" | sed 's/^/    /'
      rc=1
    elif (( trc != 0 )); then
      echo "  ✗ ${t} 因崩溃提前退出（实跑 ${t1} s，本目标 rc=${trc}），已进入判红分支"
    elif (( t1 < FUZZ_SECONDS )); then
      echo "  ✗ $t 实际只跑了 $t1 s（要求 $FUZZ_SECONDS s），非时限触发的提前退不可作为通过证据"
      rc=1
    else
      echo "  ✓ $t 实跑 $t1 s（时限触发退出）"
    fi
  done
  after="$(find fuzz/artifacts -type f 2>/dev/null | sort)"
  local new_crashes
  new_crashes="$(comm -13 <(printf '%s\n' "$before") <(printf '%s\n' "$after"))"
  if [[ -n "$new_crashes" ]]; then
    echo "  本轮新增崩溃现场："
    printf '    %s\n' $new_crashes
    rc=1
  fi
  printf 'Done: %s 个入库种子喂全部目标各 %s s（时限由 -max_total_time 触发），新增崩溃 %s 个\n' \
    "$(find fuzz/corpus -type f ! -name README.txt | wc -l | tr -d ' ')" \
    "$FUZZ_SECONDS" "$(printf '%s' "$new_crashes" | grep -c . || true)"
  return "$rc"
}

run_baseline() {
  local rc=0
  scripts/baseline.sh ${FLAGS[@]+"${FLAGS[@]}"} || rc=$?
  mkdir -p "$RUN_DIR/baseline"
  cp docs/reports/baseline/*.csv "$RUN_DIR/baseline/" 2>/dev/null || true
  ls -1 "$RUN_DIR/baseline" | sed 's/^/  CSV: /'
  return "$rc"
}

# run_poc_07：12-poc-07 的实现。**必须显式带 `-- run`**：不带子命令时
# `poc-07-storage` 只打印用法并以 0 退出，直接 `cargo run -p poc-07-storage` 会
# 「空跑也绿」（本轮实测踩过：归档里只有 537 B 用法文本）。这里跑完还要
# 确认控制台里真的出现了八指标报表头，否则整步判失败。
#
# 环境前置：三臂主基准是 100 s 级的延迟/吞吐实测，负载不达标时直接返 4
# （run_step 记 DEFERRED）——本机实测 load(1m)=13.4 时 A-sqlite/time-range 的 p50
# 从基线 36.64 ms 跳到 180.77 ms（4.9×），那种数字既不能判红也不能判绿。
run_poc_07() {
  local probe="$RUN_DIR/.poc-07-probe.txt"
  local rc=0
  : >"$probe"
  if ! wait_quiet "12-poc-07" "$probe"; then
    cat "$probe"
    rm -f "$probe"
    return 4
  fi
  # 不传 --rows：走 lib.rs 的 MAIN_ROWS（1,000,000）与 REPEATS（3），与 POC-07
  # 实验报告的主基准同口径，报告数字才能直接与归档对账。
  # **必须 tee -a**：`tee "$probe"`（无 -a）会截断文件，把上面 wait_quiet 写的
  # `[env]` 行一起抹掉——20261130T231703Z 轮正是因此只剩「判红」而无起测环境读数，
  # 事后无法区分「邻居污染」与「真回归」，这块证据丢了就得重跑整轮。
  cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-07-storage -- run 2>&1 \
    | tee -a "$probe" || rc=$?
  echo "[env] 主基准结束 busy=$(busy_pct)% load(1m)=$(load1)" >>"$probe"
  if grep -q "POC-07 存储选型实验" "$probe"; then
    echo "[guard] 已确认主基准真的执行（非仅打印用法）"
  else
    echo "[guard] 未在主基准输出中找到八指标报表头 → 判失败"
    rc=$((rc == 0 ? 1 : rc))
  fi
  # ── §9.6 的协议升级：跨臂污染与环境负载不得变成门禁抖动/假回归────────────────
  # 三臂同进程串行时，后跑臂的读延迟受「前一臂留下的堆与页缓存」影响（正序暖机
  # 瞬态最高 331 ms、反序全程 285~293 ms，而 A / C 两轮不变）。POC-07 §12 第 13 条
  # 因此规定：延迟门槛以**单臂隔离协议**为准。这里对所有超门槛的**延迟类**行
  # 逐项改跑 `remeasure --samples 20`（§9.2 门槛值一字不改），并以隔离那一次为准；
  # 吞吐类（bulk-write，门槛 ≥）与正确性失败**不豁免**——避免用一个豁免盖住真回归。
  if [[ "$rc" -eq 3 ]]; then
    local fail_rows lat_rows bulk_rows row arm sc iso bad
    fail_rows="$(grep -E '✗' "$probe" | awk '{print $1"/"$2}' | sort -u | tr '\n' ' ')"
    lat_rows=""
    bulk_rows=""
    for row in $fail_rows; do
      sc="${row#*/}"
      if [[ "$sc" == bulk-write ]]; then
        bulk_rows="$bulk_rows$row "
      else
        lat_rows="$lat_rows$row "
      fi
    done
    if [[ -n "$bulk_rows" ]]; then
      echo "[protocol] 吞吐类超门槛（${bulk_rows}）→ 不适用隔离协议豁免，保持判红" >&2
    elif [[ -z "$lat_rows" ]]; then
      echo "[protocol] rc=3 但未解析到超门槛行 → 保持判红" >&2
    else
      echo "[protocol] 超门槛项全为延迟类（${lat_rows}）→ 逐项改跑单臂隔离 20 样本复测（POC-07 §9.6 / §12 第 13 条）"
      bad=0
      deferred=0
      for row in $lat_rows; do
        arm="${row%%/*}"
        sc="${row#*/}"
        # 隔离复测本身也是门槛测量：负载不达标时它给出的「仍超门槛」同样不可判红。
        if ! wait_quiet "12-poc-07 ${arm}/${sc} 隔离复测" "$probe"; then
          echo "[protocol] 隔离复测窗口负载不达标 → 本步记 DEFERRED，不做门槛判定" >&2
          deferred=1
          break
        fi
        iso=0
        cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-07-storage -- \
          remeasure --arm "$arm" --scenario "$sc" --samples 20 \
          --stem "POC-07-gate-${arm}-${sc}" 2>&1 | tee -a "$probe" >/dev/null || iso=$?
        echo "[env] ${arm}/${sc} 隔离复测结束 busy=$(busy_pct)% load(1m)=$(load1)" >>"$probe"
        if [[ "$iso" -eq 0 ]]; then
          echo "[protocol] $arm/$sc 隔离协议 p95 达标（rc=0）"
        else
          echo "[protocol] $arm/$sc 隔离协议仍超门槛（rc=${iso}）→ 真回归，判红" >&2
          bad=1
        fi
      done
      if [[ "$deferred" -eq 1 ]]; then
        rc=4
      elif [[ "$bad" -eq 0 ]]; then
        echo "[protocol] 延迟类逐项均过隔离协议 → 12-poc-07 判通过（三臂轮数字保留为干扰证据）"
        rc=0
      fi
    fi
  fi
  rm -f "$probe"
  return "$rc"
}

# sync_poc_console：把门禁归档里已脱敏的 PoC 步骤日志回写为 `POC-0X-console.txt`。
# 为什么由门禁而不是人工 cp：P1 的 console.txt 是手工 `tee` 出来的，一度与其余证据
# 不同源（POC-02 报告 §5 登记过这个坑）；让门禁写死同源关系，才能证明
# 「console = 门禁日志」而不是另一份手拼输出。只同步步骤日志就是 console 的那三个；
# POC-01 的 console 来自 `cargo run`（步骤 09 是 `cargo test`），复制它会伪称同源。
sync_poc_console() {
  local pair step dest copied=0
  for pair in "10-poc-02:POC-02" "11-poc-06:POC-06" "12-poc-07:POC-07"; do
    step="${pair%%:*}"
    dest="poc/reports/data/${pair#*:}-console.txt"
    if [[ ! -f "$RUN_DIR/$step.log" ]]; then
      echo "  ○ 跳过 ${step}（本档未执行该步）"
      continue
    fi
    cp "$RUN_DIR/$step.log" "$dest"
    echo "  同源复制：$dest ← $step.log"
    copied=$((copied + 1))
  done
  [[ "$copied" -gt 0 ]]
}

# scan_archive：脱敏自检。只报「哪个文件几条」而不报命中行本身——否则命出行会被
# run_step 的再脱敏洗白，归档里看起来干净而实际泄露。
scan_archive() {
  local bad=0 hits total=0
  local f
  # P7 起把在线证据件纳入扫描面（⇒ PD-55）：`poc/reports/data/POC-13-*` 与 `POC-14-*`
  # 带真实 PID、主机名与编译期绝对路径，而旧扫描面只认 `POC-*-console.txt`——
  # 「redact-scan PASS」当时根本证明不了这些件是干净的。历史件（POC-01/02/03/10、
  # R28-*）仍带 `/Users/`，按 PD-48 的裁定先不清（删了失去证据价值），故只收 P7 新增两族。
  local files
  files="$(printf '%s\n' \
    "$RUN_DIR"/*.log "$STATUS_FILE" poc/reports/data/POC-*-console.txt \
    poc/reports/data/POC-1[34]-* "$OUT_DIR"/POST-DOCS-VERIFY-*.txt 2>/dev/null | sort -u)"
  # 目录形态的证据件必须展开（⇒ PD-66）：`POC-14-E-arm/` 是一整个目录（java-*/time-*
  # 逐样本件 + JSON），旧写法 `[[ -f ]] || continue` 会把它**整族静默跳过**——
  # 于是「扫描 12 个文件全干净」实际什么都没证明。跳过的代价正好落在最敏感的一族上
  # （子进程 stderr 原样落盘，带 `-agentpath:` 的绝对路径回显）。
  local expanded=()
  while IFS= read -r f; do
    [[ -n "$f" ]] || continue
    if [[ -d "$f" ]]; then
      while IFS= read -r sub; do expanded+=("$sub"); done < <(
        find "$f" -type f ! -name '*.class' | LC_ALL=C sort)
    elif [[ -f "$f" ]]; then
      expanded+=("$f")
    fi
  done <<<"$files"
  # `${expanded[@]+…}` 不是洁癖：bash 3.2（macOS 自带）+ `set -u` 下，**空数组的
  # `"${arr[@]}"` 会直接 unbound variable 退出**（本轮实测 rc=127），而 scan_archive
  # 是 `run_step` 调的——那会让门禁变成「15-redact-scan 莫名 FAIL」而不是可见的泄漏报告。
  for f in ${expanded[@]+"${expanded[@]}"}; do
    total=$((total + 1))
    hits="$(grep -c -e '/Users/' -e '/home/' "$f" 2>/dev/null || true)"
    if [[ "${hits:-0}" -gt 0 ]]; then
      printf '  泄漏 %s：%s 行\n' "${f#"$ROOT"/}" "$hits"
      bad=$((bad + 1))
    fi
  done
  if [[ "$bad" -gt 0 ]]; then
    printf '脱敏自检失败：%s 个文件仍含个人主目录路径（共扫描 %s 个）\n' "$bad" "$total"
    return 1
  fi
  printf '脱敏自检通过：%s 个归档文件均无个人主目录路径命中\n' "$total"
}

# step_status <步骤名>：从 summary.txt 反查结果，不重新执行任何命令。
step_status() {
  grep -m1 "^$1=" "$STATUS_FILE" 2>/dev/null | cut -d= -f2- || true
}

# write_run_index：本次归档的目录索引（P1 遗留项 7）。
# 之前归档目录只有一堆裸 .log + summary.txt，回答不了「这次到底跑了什么、哪步红、
# 证据在哪」；index.md 把步骤、结果、文件大小一次列出，且只读存量、不重跑任何命令。
write_run_index() {
  local idx="$RUN_DIR/index.md"
  local verdict="FAIL"
  if [[ "$FAILED" -eq 0 ]]; then verdict="PASS"; fi
  {
    echo "# 质量门禁归档 $STAMP"
    echo
    echo "- 结论：**$verdict**"
    echo "- 命令：\`$INVOCATION\`"
    echo "- 主机：$(uname -srm)"
    echo "- rustc / cargo：$RUSTC_VERSION / $CARGO_VERSION"
    echo "- clippy：$CLIPPY_VERSION"
    echo "- Git：$(git rev-parse --short HEAD 2>/dev/null || echo 未提交)（分支 $(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo 未知)）"
    echo
    echo "## 步骤"
    echo
    echo "| 步骤 | 结果 | 日志 | 字节 |"
    echo "|---|---|---|---|"
    local name status log size
    for log in "$RUN_DIR"/*.log; do
      [[ -f "$log" ]] || continue
      name="$(basename "$log" .log)"
      status="$(step_status "$name")"
      [[ -n "$status" ]] || status="未记录"
      size="$(wc -c <"$log" | tr -d ' ')"
      echo "| $name | $status | [$(basename "$log")](./$(basename "$log")) | $size |"
    done
    echo
    echo '## 说明口径'
    echo
    echo '- 所有日志已经过门禁层脱敏（个人主目录与用户目录前缀统一替换为字面 `$HOME`），由 `15-redact-scan` 自检。'
    echo '- PoC console 产物由 `14-console-sync` 直接复制自本目录同名步骤日志，严格同源。'
    if [[ -d "$RUN_DIR/baseline" ]]; then
      echo
      echo "## 性能基线快照（产数据不做判定）"
      echo
      echo "完整 CSV 仍追加在 docs/reports/baseline/，此处为本次归档的副本。"
      echo
      echo "| 文件 | 行数 | 字节 |"
      echo "|---|---|---|"
      local csv
      for csv in "$RUN_DIR"/baseline/*.csv; do
        [[ -f "$csv" ]] || continue
        echo "| $(basename "$csv") | $(wc -l <"$csv" | tr -d ' ') | $(wc -c <"$csv" | tr -d ' ') |"
      done
    fi
  } >"$idx"
}

# write_catalog_index：整个归档目录的台账（否则历史归档越攒越多却无人能选）。
write_catalog_index() {
  local idx="$OUT_DIR/index.md"
  local d stamp verdict fails
  {
    echo "# 质量门禁归档台账"
    echo
    echo '由 `scripts/quality-gate.sh` 每次执行后重写，只登记已归档的内容。'
    echo
    echo "| 时间(UTC) | 结论 | 失败步骤 | rustc |"
    echo "|---|---|---|---|"
    for d in "$OUT_DIR"/*/; do
      [[ -f "$d/summary.txt" ]] || continue
      stamp="$(basename "$d")"
      verdict="$(grep -m1 '^结论=' "$d/summary.txt" 2>/dev/null | cut -d= -f2- || true)"
      [[ -n "$verdict" ]] || verdict="未记录"
      fails="$(grep -c '=FAIL' "$d/summary.txt" 2>/dev/null || true)"
      printf '| [%s](./%s/index.md) | %s | %s | %s |\n' \
        "$stamp" "$stamp" "$verdict" "${fails:-0}" \
        "$(grep -m1 '^rustc ' "$d/summary.txt" 2>/dev/null | cut -d: -f2- | sed 's/^ //')"
    done
  } >"$idx"
}

# ── P7 在线门禁步（26~30，计划 §Stage 9.5）───────────────────────────────
# 在线臂按计划风险表可 CONDITIONAL；无 JDK / 无 Rosetta 一律 SKIPPED+CONDITIONAL，
# 不得伪装成 PASS。EXIT 码沿用 poc-* 的 JPA-07-009 §5.5 纪律（0=PASS、2=CONDITIONAL/SKIPPED、
# 1=FAIL），这里用一个 CONDITIONAL-aware 的 step 包装把它们映射到门禁台账。

# run_step_c <名称> <必需探针串或 '-'> <命令...>：run_step 的在线臂变体——
# 除 rc 0/4 外语义同 run_poc：rc 2 记 PASS(CONDITIONAL)（合法结论、不算失败）。
# 探针串为 '-' 时不校探针；否则日志里必须出现该串才算真跑（防空跑也绿）。
run_step_c() {
  local name="$1" probe="$2"; shift 2
  local log="$RUN_DIR/$name.log" raw="$RUN_DIR/.raw-$name.log"
  echo "▶ ${name}：$*"
  local rc=0
  "$@" >"$raw" 2>&1 || rc=$?
  redact_file "$raw" "$log"; rm -f "$raw"
  local probe_ok=1
  if [[ "$probe" != "-" ]]; then
    grep -qF "$probe" "$log" 2>/dev/null || probe_ok=0
  fi
  if [[ "$rc" -eq 0 && "$probe_ok" -eq 1 ]]; then
    echo "  ✓ $name 通过"; echo "$name=PASS" >>"$STATUS_FILE"
  elif [[ "$rc" -eq 2 ]]; then
    echo "  ○ $name CONDITIONAL（在线臂环境未满足，属合法结论）"; echo "$name=PASS(CONDITIONAL)" >>"$STATUS_FILE"
  elif [[ "$rc" -eq 4 ]]; then
    echo "  ○ $name 未判定（env-load）"; echo "$name=DEFERRED(env-load)" >>"$STATUS_FILE"
  else
    echo "  ✗ $name 失败（rc=${rc}，探针$( [[ "$probe_ok" -eq 1 ]] && echo 命中 || echo 未命中 )，见 ${log}）"
    tail -n 25 "$log" | sed 's/^/    /'
    echo "$name=FAIL(rc=$rc)" >>"$STATUS_FILE"; FAILED=1
  fi
}

# 26-bridge-build：编 JmxBridge + AttachBridge 两族桥源（JDK 21，-Xlint:all）。不启 JVM。
run_bridge_build() {
  if ! command -v javac >/dev/null 2>&1; then echo "CONDITIONAL: 无 javac，桥源编译面未验证"; return 2; fi
  local home; home="$(/usr/libexec/java_home -v 21 2>/dev/null || true)"
  if [[ -z "$home" || ! -x "$home/bin/javac" ]]; then echo "CONDITIONAL: 无 JDK 21 javac"; return 2; fi
  local out rc=0; out="$(mktemp -d)"
  "$home/bin/javac" -Xlint:all -encoding UTF-8 -d "$out" crates/collector-jmx/java/com/jpa/bridge/JmxBridge.java crates/collector-jmx/java/com/jpa/bridge/Json.java || rc=$?
  "$home/bin/javac" -Xlint:all -encoding UTF-8 -d "$out" crates/collector-attach/java/com/jpa/bridge/AttachBridge.java crates/collector-attach/java/com/jpa/bridge/Json.java || rc=$?
  rm -rf "$out"
  if [[ "$rc" -eq 0 ]]; then echo "BRIDGE-BUILD PASS：两族桥源 JDK21 -Xlint:all 编译通过"; return 0; fi
  echo "BRIDGE-BUILD FAIL：桥源编译不过"; return 1
}

# 27-poc-13：在线四臂真机跑（有界）；无 JDK ⇒ 由 poc 本体退 2（CONDITIONAL）。
run_poc_13_step() {
  POC13_ROUNDS=1 POC13_TARGET_LIFE=25 POC13_BUDGET_SECS=40 \
    cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-13-jvm-online
}

# 28-poc-14：D/E 臂安全与开销真机跑（只跑一个廉价臂 e1，reps=1）；无 JDK/agent ⇒ CONDITIONAL。
run_poc_14_step() {
  # ⇒ PD-85：`--manifest-path poc/Cargo.toml` 把子进程 CWD 切到 `poc/`，故 `$RUN_DIR`（相对仓库根）
  #   必须绝对化，否则 E-arm-lite 会散到 `poc/docs/...`（权威轮 20261205T044450Z 即如此，
  #   但本行不影响任何步判定或 src_digest，只影响该副产物落点；由 .gitignore 的 `poc/docs/` 兜住）。
  cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-14-diag-safety -- \
    --arm e1 --reps 1 --out "$ROOT/${RUN_DIR}/POC-14-E-arm-lite"
}

# 30-live-smoke：Attach/ThreadDump 真机冒烟（复用既有 smoke.sh，有界）；无 JDK ⇒ 退 2。
# 写到 RUN_DIR 下的临时目录（SMOKE_DATA），不覆写 poc/reports/data 的 POC-13 已归档证据。
run_live_smoke_step() {
  TARGET_LIFE=30 TD_ROUNDS=2 SMOKE_DATA="${RUN_DIR}/live-smoke-data" crates/collector-attach/java/smoke.sh
}

# ── P8 异常/根因门禁步（31/31b/32，计划 §Stage 9；入口文档 D-265）──────────
# 这三步**都不判 A1 达标**（POC-17 报告 §10 的分工表）：正式臂的 A1 结论就是 FAIL
# （Precision 0.667 < 0.85），把「没达标」写进门禁 = 这道门永远红 = 最终被人绕过；
# 把「达标」写进门禁 = 自评。它们判的是可复现性与判定式有效性。

# 抽 §20.4 两臂对照表：从表头行起、到第一个非表格行止。表头是
# `engine_report::render` 的字面，改列名要同步这里；漏同步的后果不是静默相等，
# 而是抽到空串 ⇒ 32 步的空串断言当场判红。
extract_eval_table() {
  awk '/^\| 指标 \| 原型臂 \| 正式臂 \| 门槛 \| 正式臂判定 \|/{p=1} p{ if ($0 !~ /^\|/) exit; print }' "$1"
}

# 31-poc-17：POC-17 **冻结数据集**的可复现性，判三件（POC-17 报告 §10）：
#   ① 十一场景采集件齐备 —— 缺席退 2（CONDITIONAL）：没采到不等于没异常（入口 O3）；
#   ② 真值表现算指纹 == 已归档报告记录的指纹 —— 不等退 1：`JPA-04-012 §11.5`
#      的「冻结后不得回改」正是这条门要拦的事，而不是靠报告里写一句承诺；
#   ③ 观测抽取两次落地逐字节相同 —— 不等退 1：同一输入产不同观测就谈不上复现。
# 归档报告是判据的一部分，所以它不在时判 FAIL 而非静默跳过（「没有基线」必须可见）。
run_poc_17_dataset_step() {
  local fixtures="poc/poc-17-diagnosis/fixtures" report_md="poc/reports/POC-17-实验报告.md"
  if [[ ! -d "$fixtures" ]]; then
    echo "CONDITIONAL: 无 ${fixtures}（真机采集件未随仓），冻结数据集本轮不可复现（⇒ R-81）"
    return 2
  fi
  if [[ ! -f "$report_md" ]]; then
    echo "FAIL: 归档报告 $report_md 不在，指纹基线缺失（不是「无需比对」）"
    return 1
  fi
  local out
  local truth="$ROOT/$RUN_DIR/POC-17-ground-truth.json"
  if ! out="$(cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --dump-truth "$truth" 2>&1)"; then
    echo "FAIL: 真值表导出失败"; printf '%s\n' "$out"; return 1
  fi
  # 报告里的指纹用反引号包着（`checksum=4355ede99ac7f43f`），所以按「提到 checksum
  # 或指纹的行上出现的 16 位十六进制」取，而不是要求某种固定写法。多值 = 基线含糊，判红。
  local want
  want="$(grep -E 'checksum|指纹' "$report_md" | grep -oE '[0-9a-f]{16}' | sort -u || true)"
  if [[ "$(printf '%s\n' "$want" | grep -c .)" -ne 1 ]]; then
    echo "FAIL: 归档报告里的数据集指纹不是唯一值（$(printf '%s\n' "$want" | tr '\n' ' ')），无法据此对账"
    return 1
  fi
  local got
  got="$(sed -n 's/.*"checksum": *"\([0-9a-f]\{16\}\)".*/\1/p' "$truth" | head -1)"
  local n
  n="$(find "$fixtures" -maxdepth 1 -type d -name 'S[0-9][0-9]' | wc -l | tr -d ' ')"
  local obs1="$ROOT/$RUN_DIR/POC-17-obs-1" obs2="$ROOT/$RUN_DIR/POC-17-obs-2"
  # 抽观测这两跑的**退出码不能当判据**：同一条命令在原型臂 A1 未达时也退 1
  # （那是指标判定码，不是链路状态）。真正的判据是「观测到底抽出来了没有」。
  local k1 k2
  cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --emit-observations --observations-root "$obs1" >/dev/null 2>&1 || true
  cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --emit-observations --observations-root "$obs2" >/dev/null 2>&1 || true
  k1="$(find "$obs1" -name observation.json 2>/dev/null | wc -l | tr -d ' ')"
  k2="$(find "$obs2" -name observation.json 2>/dev/null | wc -l | tr -d ' ')"
  if [[ "$k1" -ne 11 || "$k2" -ne 11 ]]; then
    echo "FAIL: 观测抽取份数不足（$k1/${k2}，应为 11），采集件或抽取臂有缺"
    return 1
  fi
  if ! diff -rq "$obs1" "$obs2" >/dev/null 2>&1; then
    echo "FAIL: 同一批采集件两次抽出的观测不逐字节相同（抽取臂不确定）"
    diff -rq "$obs1" "$obs2" | head -10
    return 1
  fi
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: 真值指纹漂移 checksum=$got recorded=${want}（数据集被回改，或报告没重跑）"
    return 1
  fi
  if [[ "$n" -ne 11 ]]; then
    echo "FAIL: 采集件场景数不是 11（fixtures=${n}），十一场景集残缺"
    return 1
  fi
  echo "POC-17 冻结数据集可复现：checksum=${got}（与归档报告一致）/ 采集件 $n 场 / 观测 $k1 份两次落地逐字节相同"
  return 0
}

# 32-diagnosis-eval：正式臂**可复跑** + 分数确实由库内事实推出。判两件：
#   ① 自校表零 `✗` 且必须有绿行（只有 0 行也判红 —— 防「空跑也绿」，P6 的 537 B 教训）；
#   ② §20.4 两臂指标表与已归档报告**逐字符相同**（数字漂移 = 有人改了阈值/映射表却没重跑报告）。
# A1 未达属已登记结论（报告 §7），不是本步判据 ⇒ 评测面成立时退 2 = PASS(CONDITIONAL)。
# 缺样本时评测器自己退 2（NOT_ENOUGH_SAMPLES），同样落 CONDITIONAL 而不折成通过（D-265）。
run_diagnosis_eval_step() {
  local report_md="poc/reports/POC-17-实验报告.md"
  local work="$ROOT/$RUN_DIR/poc17-eval"
  local truth="$work/ground-truth.json" obs="$work/obs" arm="$work/engine-report.json" out_md="$work/engine-arm-report.md"
  if [[ ! -d poc/poc-17-diagnosis/fixtures || ! -f "$report_md" ]]; then
    echo "CONDITIONAL: POC-17 夹具或归档报告缺席，正式臂评测本轮未跑"
    return 2
  fi
  if ! mkdir -p "$work"; then
    echo "FAIL: 建评测工作目录失败 $work"
    return 1
  fi
  local out rc=0
  # 四步一条链：派生真值 → 抽观测（写会话目录，**不写夹具目录**，否则脏了冻结数据集）
  # → 产品侧采集臂只出事实 → poc 侧评测器出判定。口径住在 poc 侧，产品侧不写 verdict。
  # 不能用 `&&` 串：`--emit-observations` 走的是原型臂的**判定码**（A1 未达就退 1），
  # 串起来会在评测器之前就断链。每一步只校它该产出的件，最后一步的码才当结论看。
  out="$(
    {
      cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --dump-truth "$truth"
      cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --emit-observations --observations-root "$obs"
      cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release -p jpa-application --example poc17_engine_eval -- --truth "$truth" --observations "$obs" --fixtures "$ROOT/poc/poc-17-diagnosis/fixtures" --out "$arm" --split EVALUATION
      cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --engine-report "$arm" --observations-root "$obs" --report "$out_md"
    } 2>&1
  )" || rc=$?
  printf '%s\n' "$out" | tail -40
  if [[ ! -s "$arm" ]]; then
    echo "FAIL: 产品侧采集臂没产出事实文件 ${arm}（rc=${rc}），评测器拿到的是空输入"
    return 1
  fi
  if [[ ! -s "$out_md" ]]; then
    echo "FAIL: 正式臂评测没产出报告（rc=${rc}），链路在评测器之前就断了"
    return 1
  fi
  local seg green red
  seg="$(awk '/^## 评测可信度自校/,/^## 校准分片/' "$out_md")"
  green="$(printf '%s\n' "$seg" | grep -c '^|.*| ✓' || true)"
  red="$(printf '%s\n' "$seg" | grep -c '^|.*| ✗' || true)"
  if [[ "$green" -eq 0 ]]; then
    echo "FAIL: 自校表一行都没有（32 步成了空跑）"
    return 1
  fi
  if [[ "$red" -ne 0 ]]; then
    echo "FAIL: 自校 $red/$((green + red)) 项判红，上面的分数不可信"
    printf '%s\n' "$seg" | grep '^|.*| ✗' | head -10
    return 1
  fi
  local tbl_new tbl_arch
  tbl_new="$(extract_eval_table "$out_md")"
  tbl_arch="$(extract_eval_table "$report_md")"
  if [[ -z "$tbl_arch" ]]; then
    echo "FAIL: 归档报告里抽不到 §20.4 两臂对照表，基线缺失"
    return 1
  fi
  if [[ "$tbl_new" != "$tbl_arch" ]]; then
    echo "FAIL: §20.4 指标表与归档报告逐字符不一致（数字漂移）"
    diff <(printf '%s\n' "$tbl_arch") <(printf '%s\n' "$tbl_new") | head -20
    return 1
  fi
  if [[ "$rc" -eq 0 ]]; then
    echo "POC-17 正式臂评测面成立且 A1 达标：自校 $green 项全绿、指标表与归档逐字符相同"
    return 0
  fi
  echo "POC-17 正式臂评测面成立（自校 $green 项全绿、指标表与归档逐字符相同）；A1 未达/样本不足属已登记结论（⇒ R-75/R-77），不判门禁失败"
  return 2
}

# ── P9 门禁步（33/33b/34，计划 §Stage 9）─────────────────────────────────
# 33/33b 判 POC-16 双臂（原型臂全跑 / 反证臂单跑），34 判发布形态可验收。
# 三步都不判「Agent 有效」（那是 06-003 §18.5 十二项判定表的活，见入口文档 §22）。

# 校 POC-16 报告的形状：末行必须是判定锚，`[FAIL] arm=` 必须为 0，`[PASS] arm=`
# 必须正好 $2 条，且 $3 起每个族前缀都至少出现一次。只 grep 判定锚是不够的——
# 报告里 `[PASS] arm=` 的行数会随「某臂整条没被执行」而变少，而锚仍然可以是 PASS
# （arm 集合是代码里 push 出来的，但把某个臂的早退改成 `continue` 就能静默少一臂）。
check_poc16_report() {
  local out="$1" want_arms="$2"; shift 2
  printf '%s\n' "$out" | tail -20
  if [[ "$(printf '%s\n' "$out" | tail -1)" != "POC-16-PROTOTYPE=PASS" ]]; then
    echo "FAIL: POC-16 判定锚不是末行的 POC-16-PROTOTYPE=PASS"
    return 1
  fi
  local green red
  green="$(printf '%s\n' "$out" | grep -c '^\[PASS\] arm=' || true)"
  red="$(printf '%s\n' "$out" | grep -c '^\[FAIL\] arm=' || true)"
  if [[ "$red" -ne 0 ]]; then
    echo "FAIL: POC-16 有 $red 条臂判红（锚却报 PASS 的可能不存在，但报告形状已不干净）"
    printf '%s\n' "$out" | grep '^\[FAIL\] arm=' | head -5
    return 1
  fi
  if [[ "$green" -ne "$want_arms" ]]; then
    echo "FAIL: POC-16 绿臂数 $green ≠ 期望 ${want_arms}（臂集漂了要同步这里）"
    return 1
  fi
  local prefix
  for prefix in "$@"; do
    if ! printf '%s\n' "$out" | grep -q "^\[PASS\] arm=${prefix}"; then
      echo "FAIL: POC-16 报告里缺 $prefix* 族的臂（该族整条没跑到）"
      return 1
    fi
  done
  return 0
}

# 33-poc-16：原型臂全跑，12 臂 = manifest 1 + cli_contract 1 + consistency 3
# + security 1 + selftest 6（`poc/poc-16-cli-skill/src/main.rs::all_arms`）。
# 冻结集不回改（裁定 O5）：本步只复算，不改写 fixtures/ 与归档报告。
run_poc_16_step() {
  local out rc=0
  out="$(cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-16-cli-skill 2>&1)" || rc=$?
  if [[ "$rc" -ne 0 ]]; then
    echo "FAIL: poc-16-cli-skill 退出码 $rc"; printf '%s\n' "$out" | tail -20
    return 1
  fi
  check_poc16_report "$out" 12 manifest. cli_contract. consistency. security. selftest. || return 1
  echo "POC-16-ARMSET PASS（12 臂全绿，五族齐）"
  return 0
}

# 33b-poc-16-selftest：反证臂**单跑**（PD-98：判红分支必须独立真跑，不能只靠
# 33 里顺带执行）。6 臂全是构造面篡改（sha256 已知向量 + 冻结哈希 + 四类篡改必拦），
# 不读归档数据集、不需 JDK/真机 ⇒ 沿用 31b 的「构造面反证」口径。
# 探针刻意与 33 不同：这里必须证明 `--selftest` 真的只跑反证族（全跑时报告里
# 同样含这 6 行，所以只 grep 臂名会空转），判据是「六臂齐且不含任何非 selftest 臂」。
run_poc_16_selftest_step() {
  local out rc=0
  out="$(cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-16-cli-skill -- --selftest 2>&1)" || rc=$?
  if [[ "$rc" -ne 0 ]]; then
    echo "FAIL: poc-16-cli-skill --selftest 退出码 $rc"; printf '%s\n' "$out" | tail -20
    return 1
  fi
  check_poc16_report "$out" 6 selftest. || return 1
  # 「单跑」的证据：六条绿臂必须**全部**落在 selftest. 族里。只校条数会漏掉
  # 「把全臂模式的 selftest 子集打印两遍」这类假单跑。
  if printf '%s\n' "$out" | grep '^\[PASS\] arm=' | grep -v '^\[PASS\] arm=selftest\.' | grep -q .; then
    echo "FAIL: --selftest 模式里混进了非 selftest 族臂，反证臂并非单跑"
    printf '%s\n' "$out" | grep '^\[PASS\] arm=' | grep -v '^\[PASS\] arm=selftest\.' | head -5
    return 1
  fi
  echo "POC-16-SELFTEST-ONLY PASS（反证 6 臂单跑，无磁盘冻结集依赖）"
  return 0
}

# 34 步自己的分行输出（写进日志供事后审阅，不参与判定）。
say_line() { printf '  %s\n' "$*"; }

# 34-release-smoke：发布形态冒烟（计划 §Stage 9 字面三项判据）。
#
# 与 scripts/release/make-dmg.sh 的分工：那个脚本是**产出侧**（create→verify→
# attach→卷内跑→detach，会覆写 dist/），本步是**消费侧**（不重建产物，只验收已
# 发布的 dmg 与离线包）。因此这里绝不 `hdiutil create`：门禁轮必须可反复重跑且
# 不改 dist/（否则 src_digest 之外的交付物每轮漂移）。
#
# 判据：
#   ① dmg 挂载（只读）→ 卷内 CLI 自报九类版本对象 label 精确齐 + database-schema=3
#      + product_version 与 bundle plist 声明一致 + `skill list` 十包可读；
#   ② 离线包 SHA256SUMS 逐文件复算（26 项）全 OK；
#   ③ 包内 10 个 Skill 的 SKILL.md/manifest.yaml 与仓库源**逐字节**同摘要（20 项）
#      —— 这条是「Skill 包 sha256 复核」的本体：清单自己算自己永远自洽，只有
#      跨到源侧对账才能抓到「发布包里的 Skill 与仓库不同源」。
# dist/ 与 hdiutil 缺席都退 2：发布产物不入库（干净 checkout 没有它），这是环境
# 未满足，不是产物坏了 ⇒ CONDITIONAL（不得伪装 PASS，也不得判红）。
run_release_smoke_step() {
  local dist="$ROOT/dist"
  local app="$dist/JPA.app"
  if [[ ! -d "$app" ]]; then
    echo "CONDITIONAL: 无 ${app}（发布产物不入库，需先跑 scripts/release/make-app-bundle.sh）"
    return 2
  fi
  if ! command -v hdiutil >/dev/null 2>&1; then
    echo "CONDITIONAL: 本机无 hdiutil，dmg 挂载面未验证"
    return 2
  fi
  # 版本与 target 一律从 plist 取，与 make-dmg.sh 同口径：写死就会随 bump 漂移。
  local version target dmg
  version="$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist" 2>/dev/null || true)"
  target="$(plutil -extract JPA-Target raw "$app/Contents/Info.plist" 2>/dev/null || true)"
  if [[ -z "$version" || -z "$target" ]]; then
    echo "FAIL: bundle plist 里取不到版本 / target，它不是 make-app-bundle.sh 产的"
    return 1
  fi
  dmg="$dist/jpa-$version-$target.dmg"
  if [[ ! -f "$dmg" ]]; then
    echo "FAIL: bundle 在但 dmg 不在（${dmg}）：发布产物不完整，不能只验半边"
    return 1
  fi
  local work="$ROOT/$RUN_DIR/release-smoke"
  mkdir -p "$work" || { echo "FAIL: 建工作目录失败 $work"; return 1; }
  local mount rc=0
  mount="$(mktemp -d "${TMPDIR:-/tmp}/jpa-smoke-mount.XXXXXX")" || { echo "FAIL: mktemp 失败"; return 1; }
  # 释放必须无条件执行：中途任何 return 都不能把卷留在挂载态（残留卷会让下一轮
  # 的 make-dmg 在 detach 上假失败，排查成本极高）。但 `trap … RETURN` 写在函数体内时，
  # bash 3.2 会把它留在陷阱表里并对**之后的每一次函数返回**再生效（本 bash 无
  # `trap … RETURN <funcname>` 限定形，`BASH_VERSION` 3.2.57 实测），于是本函数返回后
  # `mount` 这个 local 已出作用域，下一次触发就在 `set -u` 下把整个门禁轮炸掉：P9 第二轮
  # 实跑就在 `34-release-smoke=PASS` 落盘之后死于 line 1136，导使 `15-redact-scan` /
  # `20-fuzz-smoke` 两步根本没跑（summary 只有 41 行且无收尾行）⇒ **D-352**。两道自带：
  # 变量空则 no-op，动完手立刻 `trap - RETURN`，让陷阱只生效一次。
  release_detach() {
    if [[ -z "${mount:-}" ]]; then trap - RETURN; return 0; fi
    hdiutil detach -quiet "$mount" 2>/dev/null || true
    rmdir "$mount" 2>/dev/null || true
    mount=""
    trap - RETURN
  }
  trap release_detach RETURN
  if ! hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$dmg" >/dev/null 2>&1; then
    echo "FAIL: $dmg 不可挂载（只读挂载都失败，谈不上交付）"
    return 1
  fi
  local cli="$mount/JPA.app/Contents/MacOS/jpa"
  if [[ ! -x "$cli" ]]; then
    echo "FAIL: 卷内 CLI 不可执行（挂载丢了可执行位）：$cli"
    return 1
  fi
  # 数据目录指卷外：卷是只读的，往卷内写数据目录本身就是要抓的缺陷。
  local rundir="$work/data"
  mkdir -p "$rundir"
  if ! "$cli" --data-dir "$rundir" --json --quiet version >"$work/version.json" 2>&1; then
    echo "FAIL: 卷内 jpa version 非零退出"; tail -5 "$work/version.json"
    return 1
  fi
  if ! "$cli" --data-dir "$rundir" --json --quiet skill list >"$work/skills.json" 2>&1; then
    echo "FAIL: 卷内 jpa skill list 非零退出"; tail -5 "$work/skills.json"
    return 1
  fi
  # 九类版本对象：断言的是九个 label 精确到位，不是「个数对得上」——
  # 六个真项加三个凑数项也能满足 len==9（与 make-dmg.sh 同一教训）。
  local labels got_product got_db got_skill_count want_labels
  want_labels="agent-skill,cli,core-engine,data-schema,database-schema,desktop,external-tool-compat,native-component,product"
  labels="$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]))["data"];print(",".join(sorted(x["label"] for x in d["nine_versions"])))' "$work/version.json" 2>/dev/null || true)"
  if [[ "$labels" != "$want_labels" ]]; then
    echo "FAIL: 卷内九类版本对象不齐"; echo "  实得: $labels"; echo "  期望: $want_labels"
    return 1
  fi
  got_product="$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]))["data"];print(d["product_version"])' "$work/version.json" 2>/dev/null || true)"
  got_db="$(python3 -c 'import json,sys;d=json.load(open(sys.argv[1]))["data"];print([x["value"] for x in d["nine_versions"] if x["label"]=="database-schema"][0])' "$work/version.json" 2>/dev/null || true)"
  got_skill_count="$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["data"]["count"])' "$work/skills.json" 2>/dev/null || true)"
  if [[ "$got_product" != "$version" ]]; then
    echo "FAIL: 卷内程序自报版本 $got_product ≠ bundle 声明 $version"
    return 1
  fi
  # database_schema_version=3 是 Stage 1 storage v3 的出口自证（SUPPORTED=3）。
  if [[ "$got_db" != "3" ]]; then
    echo "FAIL: 卷内 database-schema 不是 3（实得 ${got_db}），storage v3 未随包生效"
    return 1
  fi
  # 10 包 = exporter/装载侧的 Skill 数（Stage 6 的 19 能力映射到 10 Skill）。
  if [[ "$got_skill_count" != "10" ]]; then
    echo "FAIL: 卷内 skill list 不是 10 包（实得 ${got_skill_count}）"
    return 1
  fi
  say_line "卷内自证：product=$got_product database-schema=$got_db skill 包=$got_skill_count"

  # ── ② 离线包清单逐文件复算 ──
  local pkg="$dist/offline/jpa-$version-$target"
  if [[ ! -f "$pkg/SHA256SUMS" ]]; then
    echo "FAIL: 离线包清单缺失（${pkg}/SHA256SUMS），而 bundle 已就绪：发布件只有一半"
    return 1
  fi
  local sums_total sums_ok
  sums_total="$(grep -c . "$pkg/SHA256SUMS" || true)"
  if ! ( cd "$pkg" && shasum -a 256 -c SHA256SUMS ) >"$work/shasum-check.txt" 2>&1; then
    echo "FAIL: 离线包 SHA256SUMS 复算有文件不符（${sums_total} 项）"
    grep -v ': OK$' "$work/shasum-check.txt" | head -10
    return 1
  fi
  sums_ok="$(grep -c ': OK$' "$work/shasum-check.txt" || true)"
  if [[ "$sums_ok" -ne "$sums_total" ]]; then
    echo "FAIL: SHA256SUMS 复算行数 $sums_ok ≠ 清单条数 ${sums_total}（有文件既非 OK 也未被报红）"
    return 1
  fi
  say_line "离线包清单复算：$sums_ok/$sums_total 项 OK"

  # ── ③ Skill 包源侧对账（sha256 复核本体）──
  local src_skills="$ROOT/crates/agent-skill/skills" n bad=0 pairs=0
  if [[ ! -d "$src_skills" ]]; then
    echo "FAIL: 仓库源 $src_skills 不在，源侧对账无从做起（不是「跳过」）"
    return 1
  fi
  for n in "$src_skills"/*/; do
    n="$(basename "$n")"
    local f
    for f in SKILL.md manifest.yaml; do
      pairs=$((pairs + 1))
      local a b
      a="$(shasum -a 256 "$src_skills/$n/$f" 2>/dev/null | cut -d' ' -f1 || true)"
      b="$(shasum -a 256 "$pkg/skills/$n/$f" 2>/dev/null | cut -d' ' -f1 || true)"
      if [[ -z "$a" || -z "$b" ]]; then
        echo "  [FAIL] skills/${n}/${f}：一侧不存在（源 a=${a:0:12} 包 b=${b:0:12}）"
        bad=$((bad + 1))
      elif [[ "$a" != "$b" ]]; then
        echo "  [FAIL] skills/${n}/${f}：发布包与仓库源不同摘要"
        bad=$((bad + 1))
      fi
    done
  done
  if [[ "$pairs" -eq 0 ]]; then
    echo "FAIL: 源侧一个 Skill 目录都没找到（34 步成了空跑）"
    return 1
  fi
  if [[ "$bad" -ne 0 ]]; then
    echo "FAIL: Skill 包源侧对账 ${bad}/${pairs} 不符"
    return 1
  fi
  say_line "Skill 包 sha256 复核：$pairs/$pairs 与仓库源逐字节同摘要"
  if [[ "$rc" -ne 0 ]]; then return "$rc"; fi
  echo "RELEASE-SMOKE PASS"
  return 0
}

run_step "01-fmt" cargo fmt --all -- --check
run_step "02-check" cargo check ${FLAGS[@]+"${FLAGS[@]}"} --workspace --all-targets
run_step "03-clippy" cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} --workspace --all-targets --all-features -- -D warnings

if [[ "$FAST" -eq 0 ]]; then
  # --no-fail-fast（清单 **PD-80**）：默认行为是第一个红的测试目标就中止整个
  # workspace 运行，于是后面几十个目标的结论根本不存在——P7R8 实跑只得到
  # 40 目标 / 917 条（应约 138 / 3460），用例名集合比对瞬间变成噪声。
  run_step "04-test" cargo test ${FLAGS[@]+"${FLAGS[@]}"} --workspace --all-features --no-fail-fast
  run_step "05-build-release" cargo build ${FLAGS[@]+"${FLAGS[@]}"} --workspace --release
  # PoC 是独立 workspace（根 Cargo.toml 注释已说明），必须单独跑。
  # 只跑它的测试是不够的：POC 产出的证据质量同样受本门禁约束。
  if [[ -d poc/poc-01-execution-model ]]; then
    run_step "06-poc-fmt" cargo fmt --manifest-path poc/Cargo.toml --all -- --check
    run_step "07-poc-clippy" cargo clippy ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml --workspace --all-targets --all-features -- -D warnings
    run_step "08-poc-test" cargo test ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml --workspace --no-fail-fast
    run_step "09-poc-01" cargo test ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-01-execution-model
  fi
  if [[ -d poc/poc-02-jvm-environment ]] && [[ "$SKIP_POC" -eq 0 ]]; then
    run_step "10-poc-02" cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-02-jvm-environment
  fi
  if [[ -d poc/poc-06-unified-event ]] && [[ "$SKIP_POC" -eq 0 ]]; then
    run_step "11-poc-06" cargo run ${FLAGS[@]+"${FLAGS[@]}"} --release --manifest-path poc/Cargo.toml -p poc-06-unified-event
  fi
  if [[ -d poc/poc-07-storage ]] && [[ "$SKIP_POC" -eq 0 ]]; then
    run_step "12-poc-07" run_poc_07
  fi
  # ── P3 入口门禁的四项 PoC 实跑（步骤号取 P3 计划固定的 16~19，
  #    执行顺序按依赖排在 12-poc-07 之后，编号与执行序无关）──
  JFR_BIN="${JAVA_HOME_21:-/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home}/bin/jfr"
  if [[ "$SKIP_POC" -eq 0 ]]; then
    if [[ -d poc/poc-03-jfr ]]; then
      if [[ -x "$JFR_BIN" && -f tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr ]]; then
        run_poc "16-poc-03" poc-03-jfr "门槛判定（JPA-09-004 §6.5" \
          run tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr \
          --golden-dir poc/poc-03-jfr/golden --corpora poc/poc-03-jfr/corpora \
          --jfr-bin "$JFR_BIN" --export poc/reports/data/POC-03-gd001-export.json \
          --console poc/reports/data/POC-03-gd001-gates.txt --json poc/reports/data/POC-03-gd001-gates.json
      else
        echo "○ 跳过 16-poc-03：缺 JDK21 的 jfr 工具或 GD-001 夹具（层 (2) 无法交叉验证）"
        echo "16-poc-03=SKIPPED(无 jfr 或夹具)" >>"$STATUS_FILE"
      fi
    fi
    if [[ -d poc/poc-08-scale ]]; then
      # S0~S4 全跑（约 10 分钟、峰值工作集 ~4 GiB，跑完自删）
      run_poc "17-poc-08" poc-08-scale "§11.4 通过条件" --perf \
        run --levels S0,S1,S2,S3,S4 --dir "${TMPDIR:-/tmp}/poc-08-gate" \
        --json poc/reports/data/POC-08-scale.json --console poc/reports/data/POC-08-console.txt
    fi
    if [[ -d poc/poc-11-analysis ]]; then
      if compgen -G "poc/poc-11-analysis/fixtures/gc/*.log" >/dev/null; then
        run_poc "18-poc-11" poc-11-analysis "§14.4 通过条件|POC-11 §14.3 P6 补验判定表" \
          run --console poc/reports/data/POC-11-console.txt --json poc/reports/data/POC-11-analysis.json
      else
        echo "○ 跳过 18-poc-11：未采集样本，先跑 poc/poc-11-analysis/java/collect.sh"
        echo "18-poc-11=SKIPPED(无 fixtures 样本)" >>"$STATUS_FILE"
      fi
    fi
    if [[ -d poc/poc-15-egui ]]; then
      run_poc "19-poc-15" poc-15-egui "§18.5 通过条件" \
        run --json poc/reports/data/POC-15-egui.json --console poc/reports/data/POC-15-console.txt
    fi
    # ── P4 入口门禁的两项 PoC 实跑（JPA-09-004 §4.5「POC-05、POC-10 PASS」硬前置）──
    if [[ -d poc/poc-05-profile ]]; then
      # JFR 臂靠 `find_jfr()` 自动发现 GD-S02；夹具缺席时该臂记 NOT_RUN 并降为
      # CONDITIONAL（退出码 2），仍算门禁通过——POC 判定诚实性要求，见报告 §12。
      run_poc "21-poc-05" poc-05-profile "§8.5 通过条件" \
        run --json poc/reports/data/POC-05-result.json --console poc/reports/data/POC-05-console.txt
      # 无外部输入档：夹具全缺席也必须能证明解析行为（防空跑的第二道探针）
      run_poc "21b-poc-05-selftest" poc-05-profile "§8.5 通过条件" selftest
    fi
    if [[ -d poc/poc-10-flame ]]; then
      # --quick：只跑 ≤10k 节点的渲染档、每档 4 帧。门禁轮不做 1M 压测
      #（那属性能轮，见 13-baseline / scripts/baseline.sh 的口径），否则一轮
      # 要多吃十几秒并常驻 1 GB，与 P3 D-49/R-37 的机器预算冲突。
      run_poc "22-poc-10" poc-10-flame "── 通过条件 ──" \
        run --quick --frames 6 --json poc/reports/data/POC-10-gate.json \
        --console poc/reports/data/POC-10-gate-console.txt
      run_poc "22b-poc-10-selftest" poc-10-flame "── 通过条件 ──" selftest
    fi
    # ── P5 入口门禁的两项 PoC 实跑（JPA-09-004 §4.6「POC-04、POC-09 PASS（含 H0–H4
    # 数据集基准与 Retained Size 交叉验证）」硬前置，见 P5 计划 Stage 0.4）──
    if [[ -d poc/poc-04-hprof ]]; then
      # 默认档（不带 --scale）即覆盖合成件两臂 + GD-P10/GD-P11 真实 dump，一轮 <1 s；
      # H2/H3/H4 千万级档属报告轮（POC-04 §7.3 规模表），门禁轮不跑——与 22-poc-10 的
      # --quick 同一口径（P3 D-49 / R-37 的 16 GiB 机器预算，报告轮另有原始件归档）。
      run_poc "23-poc-04" poc-04-hprof "── §7.5 通过条件 ──" \
        run --console poc/reports/data/POC-04-console.txt --json poc/reports/data/POC-04-result.json
      # 夹具全缺席也必须能证明解析行为（§7.6 四条禁令的负例臂），第二道防空跑探针。
      run_poc "23b-poc-04-selftest" poc-04-hprof "── §7.5 通过条件 ──" selftest
    fi
    if [[ -d poc/poc-09-objectgraph ]]; then
      # golden 与夹具成对入库（tests/golden/memory/）；参考实现臂缺 python3 时记
      # NOT_RUN 并降为 CONDITIONAL（rc=2 仍算门禁通过，但限制要在报告里逐条披露）。
      run_poc "24-poc-09" poc-09-objectgraph "§12.3 八项算法 + 三臂对账判定表" \
        run tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof --synthetic --policy strong \
        --compare-policy --golden tests/golden/memory/synthetic-h0-id8.expected.yaml \
        --ref-script poc/poc-09-objectgraph/reference/dominator_ref.py \
        --census-json poc/reports/data/POC-04-result.json \
        --resource-log poc/reports/data/POC-09-resource-h2h3.txt
      # 构造图定义法：不读 HPROF，直接验 LT 与 Retained Size 的算法内核。
      run_poc "24b-poc-09-selftest" poc-09-objectgraph "构造图自测表 汇总" selftest
    fi
    # ── P6 入口门禁的 PoC 实跑（JPA-09-004 §15 POC-12，计划 Stage 0.2）──
    # 解除入口封锁点 ③：POC-12 从未执行 → WP-P6-004~006 不得进 READY。
    # 探针取 §15.4 判定表标题（`report.rs::TITLE_STRATEGIES`），改名要同步；
    # rc=2 = PASS_WITH_LIMITATIONS 算通过，但限制必须逐条进 POC-12 报告 §12。
    if [[ -d poc/poc-12-trace ]]; then
      run_poc "25-poc-12" poc-12-trace "POC-12 §15.4 关联策略判定表" \
        run --console poc/reports/data/POC-12-console.txt
      # 夹具全缺席也必须能证明五条件不被空跑蒙过（改坏不翻红 = 没有判定）。
      run_poc "25b-poc-12-selftest" poc-12-trace "POC-12 构造面自测表 汇总" \
        selftest --console poc/reports/data/POC-12-selftest.txt
    fi
  fi
  if [[ "$SKIP_POC" -eq 1 ]]; then
    echo "○ 跳过 10/11/12 与 16~19、21/22、23~25 PoC 实跑及 14-console-sync（--no-poc：沿用既有归档轮的 PoC 证据）"
    echo "10/11/12-poc-run=SKIPPED(--no-poc)" >>"$STATUS_FILE"
    echo "16/17/18/19-poc-run=SKIPPED(--no-poc)" >>"$STATUS_FILE"
    echo "21/21b/22/22b-poc-run=SKIPPED(--no-poc)" >>"$STATUS_FILE"
    echo "23/23b/24/24b-poc-run=SKIPPED(--no-poc)" >>"$STATUS_FILE"
    echo "25/25b-poc-run=SKIPPED(--no-poc)" >>"$STATUS_FILE"
    echo "14-console-sync=SKIPPED(--no-poc)" >>"$STATUS_FILE"
  fi
  if [[ "$WITH_BASELINE" -eq 1 ]]; then
    run_step "13-baseline" run_baseline
  else
    echo "○ 跳过 13-baseline（基线产数据不做判定，需显式 --baseline，见 scripts/baseline.sh）"
    echo "13-baseline=SKIPPED(需 --baseline)" >>"$STATUS_FILE"
  fi
  if [[ "$SKIP_POC" -eq 0 ]]; then
    run_step "14-console-sync" sync_poc_console
  fi
fi

# ── P7 在线/编译面门禁步（26~30，计划 §Stage 9.5）────────────────────────
# 26/29 不需 JVM，总是跑；27/28/30 是真机在线臂，无 JDK 时由本体退 2 ⇒ CONDITIONAL（算通过、不伪装）。
# 27b/28b 是构造面反证（不依赖真 JVM、CI 无 JDK 也能跑）：attach 假源判定面 + 诊断安全八要素反证。
run_step_c "26-bridge-build" "BRIDGE-BUILD PASS" run_bridge_build
if [[ "$SKIP_POC" -eq 0 ]]; then
  run_step_c "27-poc-13" "POC-13" run_poc_13_step
  run_step "27b-poc-13-selftest" cargo test ${FLAGS[@]+"${FLAGS[@]}"} -p jpa-collector-attach --no-fail-fast
  run_step_c "28-poc-14" "JDK" run_poc_14_step
  run_step "28b-poc-14-selftest" cargo test ${FLAGS[@]+"${FLAGS[@]}"} -p jpa-diagnostics --no-fail-fast
else
  echo "○ 跳过 27/27b/28/28b/30（--no-poc：沿用 POC-13/POC-14 既有归档轮的真机证据）"
  echo "27/27b/28/28b/30=SKIPPED(--no-poc)" >>"$STATUS_FILE"
fi
run_step "29-poc-18" bash poc/poc-18-cross-platform/run-matrix.sh
if [[ "$SKIP_POC" -eq 0 ]]; then
  run_step_c "30-live-smoke" "冒烟总结" run_live_smoke_step
  # ── P8 异常/根因三步（31/31b/32，入口文档 D-265；分工见 POC-17 报告 §10）──
  # 31 判数据集可复现性、31b 判构造面反证（不读盘，CI 无 JDK 也能跑）、
  # 32 判正式臂可复跑 + 数字未漂移。三步都不判 A1 达标（见上面的函数注释）。
  run_step_c "31-poc-17" "checksum=" run_poc_17_dataset_step
  run_step_c "31b-poc-17-selftest" "构造面反证" \
    cargo run ${FLAGS[@]+"${FLAGS[@]}"} --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- \
    selftest --console "$ROOT/$RUN_DIR/POC-17-selftest.txt"
  run_step_c "32-diagnosis-eval" "评测面成立" run_diagnosis_eval_step
  # ── P9 的 POC-16 两步（33/33b，计划 §Stage 9）─────────────────────
  # 33 是原型臂全跑（12 臂），33b 是反证臂单跑（6 臂）。不读归档数据集、不需 JDK。
  run_step_c "33-poc-16" "POC-16-ARMSET PASS" run_poc_16_step
  run_step_c "33b-poc-16-selftest" "POC-16-SELFTEST-ONLY PASS" run_poc_16_selftest_step
else
  echo "○ 跳过 31/31b/32/33/33b（--no-poc：沿用 POC-17/POC-16 既有归档轮的数据集与双臂证据）"
  echo "31/31b/32=SKIPPED(--no-poc)" >>"$STATUS_FILE"
  echo "33/33b=SKIPPED(--no-poc)" >>"$STATUS_FILE"
fi

# 34-release-smoke 不进 --no-poc 分支：它跑的是已发布产物（dist/），与 PoC 无关；
# 产物缺席时由本体退 2 ⇒ CONDITIONAL（发布不入库是事实，不是失败）。
run_step_c "34-release-smoke" "RELEASE-SMOKE PASS" run_release_smoke_step

# 计划 §10 的 fuzz 全目标基线。不进默认轮：一次基线是 sanitizer 构建 +
# 每个目标各 ≥120 s，而门禁轮要能随时重跑；不跑时在 summary.txt 留痕，
# 与 13-baseline 同一纪律（跳过必须可见，不能假装成 PASS）。放在
# 15-redact-scan **之前**：该步日志含文件路径，也要进脱敏自检的范围。
if [[ "$WITH_FUZZ" -eq 1 ]]; then
  run_step "20-fuzz-smoke" run_fuzz_smoke
else
  echo "○ 跳过 20-fuzz-smoke（需显式 --fuzz，时长 --fuzz-seconds，见 fuzz/seed-corpus.sh）"
  echo "20-fuzz-smoke=SKIPPED(需 --fuzz)" >>"$STATUS_FILE"
fi

run_step "15-redact-scan" scan_archive

echo "────────────────────────────"
echo "归档目录：$RUN_DIR"

# ── 证据时效结论（与门禁结论写进同一个 summary.txt，但不改写 PASS/FAIL 本身）──
SRC_DIGEST_END="$(src_digest)"
EVIDENCE="FRESH"
if [[ "$SRC_DIGEST_START" != "$SRC_DIGEST_END" ]]; then
  # 内容变了就是变了：mtime 怎么算都不重要了。
  EVIDENCE="EVIDENCE_MUTATED_DURING_RUN"
elif (( LATEST_CODE_MTIME > ARCHIVE_STARTED_EPOCH )); then
  EVIDENCE="EVIDENCE_STALE"
fi
echo "latest_code_mtime=$LATEST_CODE_MTIME" >>"$STATUS_FILE"
echo "archive_started=$ARCHIVE_STARTED_EPOCH" >>"$STATUS_FILE"
echo "src_digest=$SRC_DIGEST_START" >>"$STATUS_FILE"
[[ "$SRC_DIGEST_END" == "$SRC_DIGEST_START" ]] || echo "src_digest_end=$SRC_DIGEST_END" >>"$STATUS_FILE"
echo "证据时效=$EVIDENCE" >>"$STATUS_FILE"
echo "时效自检：latest_code_mtime=$LATEST_CODE_MTIME archive_started=$ARCHIVE_STARTED_EPOCH src_digest=$SRC_DIGEST_START → $EVIDENCE"
if [[ "$EVIDENCE" != "FRESH" ]]; then
  # 不翻转门禁总结论：这一轮的步骤结果仍然成立，只是它覆盖的代码集合可疑，
  # 需要人（或清单 §1）明确写一句「本轮证据不适用于当前工作树」。
  echo "⚠ 证据时效异常：本轮不能当作当前代码的判定证据使用（登记到交付物清单）"
  echo "$EVIDENCE=1" >>"$STATUS_FILE"
fi

if [[ "$FAILED" -eq 0 ]]; then
  echo "门禁结论：PASS"
  echo "结论=PASS" >>"$STATUS_FILE"
else
  echo "门禁结论：FAIL"
  echo "结论=FAIL" >>"$STATUS_FILE"
fi
write_run_index
write_catalog_index
echo "索引：$RUN_DIR/index.md 与 $OUT_DIR/index.md"
exit "$FAILED"
