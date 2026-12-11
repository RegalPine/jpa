#!/usr/bin/env bash
#
# verify.sh —— Golden Dataset 完整性与预期结果校验
#
# 对 tests/fixtures/INDEX.csv 登记的每个样本执行两类校验：
#   1. 完整性：raw 文件存在、size_bytes 与 sha256 与 meta.yaml 一致（防篡改/防截断）。
#   2. 预期结果：把 meta.yaml 中 expected 列表的每条表达式求值（JPA-09-003 §10.3）。
#
# 两类校验的分工（不是重复，口径不同，混用会掩盖问题）：
#   A. meta.yaml 的 `expected:` —— 样本自身的结构事实，采集时由实测值写下界。
#   B. INDEX.csv 的 `expected_summary` —— 登记表对**跨轮复验**负责的断言（P3 计划 §6
#      末条要求 verify.sh 逐行执行它）。两条路的度量名必须同一套词表：历史上
#      collect-scenarios.sh 曾给 INDEX 写短名（`pauses`/`threads`），与 compute_metrics
#      的长名（`gc_pause_count`/`thread_count`）不匹配，B 类断言会全部判「未实现的
#      度量」而红 —— 已统一为长名（⇒ 采集脚本同步修改）。
#
# 用法：tests/fixtures/scripts/verify.sh                    # 两类都跑
#       tests/fixtures/scripts/verify.sh GD-001             # 只跑一个样本（两类都跑）
#       tests/fixtures/scripts/verify.sh --index            # 只跑 B 类（INDEX 驱动）
#       tests/fixtures/scripts/verify.sh --no-index         # 只跑 A 类（meta.yaml 驱动）
#       tests/fixtures/scripts/verify.sh --mark-quarantine  # 失败行的 status 列写 QUARANTINE
# 退出码：0 全部通过；1 存在 FAIL/QUARANTINE（此时依赖该样本的 PoC/测试结论视为不成立）。
#
set -uo pipefail
# 见 collect-jdk21.sh 同位置说明：bash 3.2 + UTF-8 locale 会误合并全角字节到变量名。
export LC_ALL=C

FIXTURES="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WANT=""
RUN_META=1
RUN_INDEX=1
MARK_QUARANTINE=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --index) RUN_META=0; RUN_INDEX=1 ;;
    --no-index) RUN_INDEX=0 ;;
    --no-meta) RUN_META=0 ;;
    --mark-quarantine) MARK_QUARANTINE=1 ;;
    -h|--help) sed -n '3,30p' "${BASH_SOURCE[0]}"; exit 0 ;;
    -*) echo "未知选项：$1" >&2; exit 64 ;;
    *) WANT="$1" ;;
  esac
  shift
done
FAIL=0
CHECKED=0
# EXTERNAL = 样本已采集并登记（sha256 可校）但文件不入仓库（GB 级夹具）。
# 它必须与 PLANNED（根本没采）分开计数并打印，否则「本轮未报红」会被
# 误读成「已验证」；也不能直接判红，否则 CI 永久红。两个计数器就为这个。
EXTERNAL_META=0
EXTERNAL_INDEX=0
# B 类失败的行只标 QUARANTINE，绝不删样本、绝不改 expected 迁就实测值。
QUARANTINE_LIST=""

sha() { shasum -a 256 "$1" | cut -d' ' -f1; }

# 从 meta.yaml 读取顶层标量字段（仅支持 `key: value` 形式，值可带引号）。
# 注意：用 -F: 时 $1 已不包含冒号，所以必须对 $0 匹配 `^key:`，而非 `^key:` 对 $1。
meta_get() { # $1 = meta.yaml, $2 = key
  awk -v k="$2" '$0 ~ "^"k":" { sub(/^[^:]*:[[:space:]]*/, ""); sub(/[[:space:]]+$/, ""); gsub(/^"|"$/, ""); print; exit }' "$1"
}

# 从 meta.yaml 的 expected: 列表提取断言表达式。
meta_expected() { # $1 = meta.yaml
  # 列表项可以带引号也可以不带（`- "a >= 1"` / `- a == 3`）：旧写法只削得掉带引号的
  # 一项，无引号时 `- ` 会跟着进断言，name 取空 → 整行误判「未实现度量」而红。
  #
  # P6 Stage 0.5 补修的第二个形态：**引号后还跟行尾注释**（如 GD-P20 sidecar 的
  # `- "orphan_parent_span_count == 1"   # 说明`）。旧写法用 `sub(/"$/, …)` 只能在
  # 行尾正好是引号时生效，否则尾引号连同注释一起进断言，右侧无法解析而报 FAIL——
  # 这正是该 sidecar 一直没能真正进 A 类的连带原因（⇒ 入口文档 PD-24）。
  # 现口径：带引号的项**以引号内为断言**，引号之后一律是注释；不带引号的项削掉
  # ` #` 起的首个行尾注释（度量名与 op 里不会出现 `#`）。
  awk '/^expected:[[:space:]]*(#.*)?$/ { inlist = 1; next }
       inlist && /^[[:space:]]*-[[:space:]]/ {
         line = $0
         sub(/^[[:space:]]*-[[:space:]]*/, "", line)
         if (line ~ /^"/) {
           sub(/^"/, "", line)
           q = index(line, "\"")
           if (q > 0) line = substr(line, 1, q - 1)
           else sub(/"$/, "", line)
         } else {
           sub(/[[:space:]]#.*$/, "", line)
         }
         sub(/^[[:space:]]+/, "", line); sub(/[[:space:]]+$/, "", line)
         print line; next
       }
       inlist && /^[^[:space:]]/ { inlist = 0 }
       inlist && !/^[[:space:]]+[a-z_]+:/ { inlist = 0 }' "$1"
}

# 计算给定样本文件的全部可用度量。
compute_metrics() { # $1 = type, $2 = 样本文件绝对路径
  local type="$1" file="$2"
  case "$type" in
    DS-JFR)
      local summary jfrbin cand
      summary="$(mktemp)"
      # 优先用 JDK 9+ 的 jfr 工具（JDK 8 无此命令），按候选目录逐个探测。
      jfrbin=""
      if command -v jfr >/dev/null 2>&1; then
        jfrbin="$(command -v jfr)"
      else
        for cand in "${JAVA_HOME:-}/bin/jfr" \
          /opt/homebrew/opt/openjdk@21/bin/jfr /usr/local/opt/openjdk@21/bin/jfr \
          /opt/homebrew/opt/openjdk/bin/jfr \
          /Library/Java/JavaVirtualMachines/*21*/Contents/Home/bin/jfr \
          /Library/Java/JavaVirtualMachines/*/Contents/Home/bin/jfr \
          "$(dirname "$(command -v java 2>/dev/null || echo /nonexistent)")/jfr"; do
          if [[ -x "$cand" ]]; then jfrbin="$cand"; break; fi
        done
      fi
      if [[ -n "$jfrbin" ]]; then
        "$jfrbin" summary "$file" >"$summary" 2>&1 || true
      else
        echo "   [WARN] 未找到 jfr 命令，DS-JFR 度量无法计算" >&2
      fi
      # 表格行为“事件类型 Count Size”；不能用 NF-2，窄行会产生负字段下标。
      # `jfr summary` 的头部行带前导空格（“ Chunks: 1”），不能用 /^Chunks/。
      echo "chunk_count|$(awk -F: '/^[[:space:]]*Chunks[[:space:]]*:/ { gsub(/[^0-9]/, "", $2); print $2; exit }' "$summary")"
      echo "gc_pause_count|$(awk '$1 == "jdk.GarbageCollection" { print $2; exit }' "$summary")"
      echo "jdk_execution_sample_count|$(awk '$1 == "jdk.ExecutionSample" { print $2; exit }' "$summary")"
      echo "record_count|$(awk '$1 ~ /^jdk\./ && $2 ~ /^[0-9]+$/ { s += $2 } END { print s + 0 }' "$summary")"
      # GD-S 场景断言要的三类事件计数（JPA-09-001 §19.3 的 S03/S04/S09）：
      # 分配事件要同时计 TLAB 内与 TLAB 外两个类型，只计一个会把“分配风暴”
      # 场景误判成无分配；`jfr summary` 对不存在的事件类型直接不出行，所以
      # 必须 `s + 0` 而不是留空。
      echo "jdk_object_allocation_count|$(awk '$1 ~ /^jdk\.ObjectAllocation/ { s += $2 } END { print s + 0 }' "$summary")"
      echo "jdk_class_load_count|$(awk '$1 == "jdk.ClassLoad" { print $2; exit }' "$summary")"
      # defineClass 产生的类**不**进 ClassLoad（只进 ClassDefine）——两者分开计，
      # 否则 GD-S09 的「类加载增长」会被归到一个根本不出事件的名下（首轮实测）。
      echo "jdk_class_define_count|$(awk '$1 == "jdk.ClassDefine" { print $2; exit }' "$summary")"
      echo "jdk_thread_start_count|$(awk '$1 == "jdk.ThreadStart" { print $2; exit }' "$summary")"
      rm -f "$summary"
      ;;
    DS-GCLOG)
      echo "gc_pause_count|$(grep -cE 'Pause Young|Pause Full|Pause Remark|Pause Cleanup' "$file" || true)"
      # Young / Full 分开计数：GD-S03（高频 Young）与 GD-S04（Full GC 压力）的
      # 已知答案就在两者的比值上，只有一个总数就分不开这两个场景。
      # Remark/Cleanup 归入 Young 之外：它们并发标记阶段产生，归错会让 S04 的
      # “Full 压力”断言变成假绿。
      echo "pause_young_count|$(grep -c 'Pause Young' "$file" || true)"
      echo "pause_full_count|$(grep -c 'Pause Full' "$file" || true)"
      # 跨收集器的「带时长的 pause 行」计数：G1/ZGC/Shenandoah/Serial/Parallel 的
      # pause 名字不同（`Pause Init Mark` / `Pause Mark Start` / `Pause Young` …），
      # gc_pause_count 只覆盖 G1/Serial 系字样且会把 `gc,start`（无时长）与
      # `gc` 收尾行双计（GD-S03 实测 1910 = 955×2）。拿它给 ZGC/Shenandoah 臂
      # 写断言会得到恒假条件。本 key 只认「带 `GC(n) Pause …` 且行末是带小数点的
      # ms 时长」的行：既不含无时长的开场行，也不含 `gc,stats` 的 us 汇总表。
      # （实测：G1 13/955、Parallel 491、ZGC 450、Shenandoah 354，均为 1 行/pause。）
      echo "collector_pause_count|$(grep -cE 'GC\([0-9]+\) Pause .*[0-9]\.[0-9]+ms$' "$file" || true)"
      echo "log_line_count|$(wc -l <"$file" | tr -d ' ')"
      echo "safepoint_line_count|$(grep -c 'safepoint' "$file" || true)"
      echo "has_unified_decor|$(grep -cE '^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T|\[[0-9]+\.[0-9]+s\]' "$file" || true)"
      # 行末是「冒号 + 裸数字」的**阶段耗时**：原文给了数值却没给单位（解析侧必须报
      # UNIT_UNKNOWN 而不是猜一个单位，见 JPA-07-004 §14.3）。
      # 必须限定在 gc,phases 行：`gc,init` 的 `CardTable entry size: 512` 同样以
      # 裸数字结尾，但那是按字节给的尺寸而不是耗时，混进来会让度量失去含义。
      echo "unit_unknown_line_count|$(grep -cE '\[gc,phases[^]]*\].*: [0-9]+(\.[0-9]+)?$' "$file" || true)"
      # 完全没有装饰器的行（以 `#` 开头，JDK 用它标注轮转/合并）：解析侧必须按
      # UNPARSED_LINE 原文保留而不是丢掉（旧名 LOG_LINE 已于 WP-P3-006 改名）。
      echo "undecorated_line_count|$(grep -c '^#' "$file" || true)"
      # JDK 8 传统格式（GD-V 矩阵的 Legacy 臂）根本不写 `Pause Young`，而是
      # `[GC ...` / `[Full GC ...`。没有这个度量，Legacy 样本的 pause 断言只能
      # 退化为 `gc_pause_count>=0`（恒真），等于没有断言。
      echo "legacy_pause_count|$(grep -cE '\[(Full )?GC ' "$file" || true)"
      # 既无统一日志装饰器、也不符合传统 GC 行形状的行——WP-P3-006 要求的
      # `UnparsedLine` 在原文侧的独立口径（与解析器自报条数交叉对账）。
      echo "unparsed_line_count|$(awk '
        /^[[:space:]]*$/ { next }
        /^\[[0-9]{4}-[0-9]{2}-[0-9]{2}T/ { next }
        /^\[[0-9]+\.[0-9]+s\]/ { next }
        /^\[[^]]*\][[:space:]]*[0-9]+\.[0-9]+:/ { next }
        /^[0-9]+\.[0-9]+:[[:space:]]*\[/ { next }
        /\[(Full )?GC / { next }
        { n++ }
        END { print n + 0 }
      ' "$file")"
      echo "record_count|$(wc -l <"$file" | tr -d ' ')"
      ;;
    DS-THREAD)
      echo "thread_count|$(grep -cE '^"' "$file" || true)"
      echo "state_line_count|$(grep -c 'java\.lang\.Thread\.State:' "$file" || true)"
      echo "blocked_count|$(grep -c 'State: BLOCKED' "$file" || true)"
      echo "waiting_count|$(grep -c 'State: WAITING' "$file" || true)"
      echo "timed_waiting_count|$(grep -c 'State: TIMED_WAITING' "$file" || true)"
      echo "runnable_count|$(grep -c 'State: RUNNABLE' "$file" || true)"
      echo "workload_thread_count|$(grep -cE '^"workload-' "$file" || true)"
      echo "lock_line_count|$(grep -cE '^[[:space:]]*- (locked|waiting to lock|parking|waiting on)' "$file" || true)"
      # 死锁报告段：WP-P3-009 的验收正落在这里。“Found 1 deadlock.” 不单独计入，
      # 它与 “Found one Java-level deadlock” 同属一个报告块，否则一份 dump 会算两次。
      echo "deadlock_sections|$(grep -c 'Found one Java-level deadlock' "$file" || true)"
      echo "waiting_on_count|$(grep -cE '^[[:space:]]*- waiting on' "$file" || true)"
      echo "parking_count|$(grep -c 'parking to wait for' "$file" || true)"
      # ownable_* 默认取同目录的 `-l.txt` 变体（历史上因为误信“jcmd 不给 ownable”
      # 而强制只能走 jstack 那份；实测两份都带 -l 时 ownable 头数一致）。
      # 找不到则回退到主文件并在 ownable_source 里诚实写出是哪个文件，避免“缺数据”
      # 伪装成“数据为 0”（R-31：不带 -l 的 dump 给 0 处，但那是通道未报，不是无锁）。
      local ownsrc="$file" cand
      for cand in "${file%.txt}-l.txt"; do
        if [[ -f "$cand" ]]; then ownsrc="$cand"; break; fi
      done
      echo "ownable_source|$(basename "$ownsrc")"
      echo "ownable_headers|$(grep -c 'Locked ownable synchronizers:' "$ownsrc" || true)"
      # 只统计 `- <0x…>` 形式的行；`- None` 与下一个线程头会终止当前块。
      echo "ownable_held_threads|$(awk '/Locked ownable synchronizers:/ { f = 1; next }
        f && /^[[:space:]]*- </ { c++; next }
        f && !/^[[:space:]]*- / { f = 0 }
        END { print c + 0 }' "$ownsrc")"
      echo "record_count|$(grep -cE '^"' "$file" || true)"
      ;;
    DS-PROFILE)
      # collapsed 文本：每行 `f1;...;fN weight`（尾列是权重，其余按 `;` 分成帧链）。
      # 度量口径（GD-P12/GD-P13 的 meta.yaml 与 INDEX.csv 都引用这些长名，务必逐字对齐，
      # 否则重蹈 P3 清单 D-36 的短名/长名不匹配 —— B 类断言会全判「未实现度量」而红）。
      # 帧类型（Native/Inline/Java）、采样间隔、丢样事件在 collapsed 文本里**不存在**，
      # 因此这里只算「按栈链聚合」可从 collapsed 直接核对的量；那三类语义由 POC-05
      # （JFR ExecutionSample + hand-crafted 变体）负责，不在 collapsed 上伪造。
      echo "collapsed_stack_count|$(grep -cE '^[^ ].*[[:space:]]+[0-9]+$' "$file" || true)"
      # 权重合计：取每行最后一个空白分隔字段求和（awk 默认按空白切列，$NF 即权重）。
      echo "collapsed_weight_total|$(awk 'NF{ s += $NF } END { print s + 0 }' "$file")"
      # 最大栈深度 = 各行帧数（分号数 + 1）的最大值；只取首列（帧链）里的分号。
      echo "collapsed_stack_depth_max|$(awk '{ n = gsub(/;/, ";", $1); if (n + 1 > m) m = n + 1 } END { print m + 0 }' "$file")"
      echo "record_count|$(wc -l <"$file" | tr -d ' ')"
      ;;
    DS-HPROF)
      # HPROF 是二进制格式：度量必须由结构清单器算，绝不能 grep 文本 ——
      # `grep -c` 在二进制上直接给 0，会把「读不了」伪装成「没有」（P3 D-36 同族陷阱）。
      # 度量名逐字取自 hprof-census.py 的 `name|value` 词表，不在此重写口径。
      python3 "$FIXTURES/scripts/hprof-census.py" "$file" 2>/dev/null || \
        echo "hprof_census_status|FAILED"
      ;;
    DS-TRACE)
      # OTLP 有 JSON 与 Protobuf 两编码，后者是二进制：同样不能 grep 文本（`grep -c` 在
      # 二进制上给 0，会把「读不了」伪装成「没有」）。度量名逐字取自 otlp-census.py，
      # 该清单器与 `poc/poc-12-trace` **无共享代码**（R-23 / PD-24：不得拿被测实现当 oracle）。
      # 清单器自身报错时必须给出哨兵名，不能静默输空表 —— 空表会让所有断言
      # 进 MISSING 分支，在 A 类里报红、在 B 类的 RAW 行里却被记成 UNVERIFIED。
      python3 "$FIXTURES/scripts/otlp-census.py" "$file" 2>/dev/null || \
        echo "otlp_census_status|FAILED"
      ;;
    *)
      echo "record_count|$(wc -l <"$file" | tr -d ' ')"
      ;;
  esac
}

metric_value() { # $1 = metrics 文本, $2 = 名称
  # 空值（如 jfr 工具缺失）统一归 0，避免后续算术比较报错。
  # 但「这个度量根本没有被实现」必须与「实现后算出 0」区分开：否则一条
  # `未实现度量 == 0` 的断言会永远绿着，样本校验退化成看起来在校验。
  if ! printf '%s\n' "$1" | grep -q "^$2|"; then
    printf 'MISSING'
    return
  fi
  local v
  v="$(printf '%s\n' "$1" | awk -F'|' -v k="$2" '$1 == k { print $2; exit }')"
  printf '%s' "${v:-0}"
}

# eval_assertion <表达式> <metrics> <type>：返回 0=通过、1=失败、2=度量未实现。
# 抽成函数是为了 A/B 两类校验共用同一求值语义——两处各写一份的话，
# 「同一句断言在 meta.yaml 里绿、在 INDEX.csv 里红」这种分歧就无法归因。
# 退出码 2 单独留出来：调用方需要区分「验收行用了未实现度量」（必须红）与
# 「声明不作验收的 RAW 行」（只能记 UNVERIFIED），两者同为红时 P3 的采集校验
# 会永久红着，反而掩盖真问题。
eval_assertion() {
  local assertion="$1" metrics="$2" type="$3"
  local name rest op target actual ok
  CHECKED=$((CHECKED + 1))
  name="${assertion%%[![:alnum:]_]*}"
  rest="${assertion#"$name"}"
  # 必须先剥前导空白，否则 sed 的模式 ^>= 永远不命中，target 会带着 “>=” 进入算术比较。
  target="$(printf '%s' "$rest" | sed -E 's/^[[:space:]]*(==|!=|>=|<=|=~|>|<)//' | tr -d '[:space:]')"
  op="$(printf '%s' "$rest" | sed -E 's/^[[:space:]]*(==|!=|>=|<=|=~|>|<).*/\1/')"
  actual="$(metric_value "$metrics" "$name")"
  if [[ "$actual" == "MISSING" ]]; then
    echo "   [MISS] ${assertion}（$type 不产出该度量）"
    return 2
  fi
  [[ -z "$actual" ]] && actual=0
  # 布尔断言（如 `resource_has_jvm_instance_id == false`）必须按**字符串**比较。
  # 不拦这一层的话，`false` 会被下面当成「另一个度量名」→ MISSING → rc 2；
  # GD-P20 的该条验收自 P2 写下后就**从来没被真正验过**（⇒ P6 入口文档 PD-24）。
  # 0/1 与 true/false 归一到同一空间：清单器可能两边任一形式输出，口径不得靠写法。
  if printf '%s' "$target" | grep -qE '^(true|false|True|False|TRUE|FALSE)$'; then
    local want norm bo
    want="$(printf '%s' "$target" | tr 'A-Z' 'a-z')"
    norm="$(printf '%s' "$actual" | tr 'A-Z' 'a-z')"
    [[ "$norm" == "1" ]] && norm=true
    [[ "$norm" == "0" ]] && norm=false
    bo=0
    case "$op" in
      '==') [[ "$norm" == "$want" ]] && bo=1 ;;
      '!=') [[ "$norm" != "$want" ]] && bo=1 ;;
      *) echo "   [FAIL] 布尔度量只支持 == / !=：$assertion"; FAIL=$((FAIL + 1)); return 1 ;;
    esac
    if [[ $bo -eq 1 ]]; then
      echo "   [OK]   $assertion  (actual=$actual)"
      return 0
    fi
    echo "   [FAIL] $assertion  (actual=$actual)"
    FAIL=$((FAIL + 1))
    return 1
  fi
  # 字符串字面量：右侧**整体用单引号包住**时按字符串比较（如
  # `span_id_set_sha == '4cad6d4a85118f4a'`）。不加引号的裸词仍先当「另一个度量名」
  # 解析——否则一个拼错的度量名会被静默当成字面量，正是 R-23 要防的假验证形态。
  local q
  q="'"
  if [[ "$target" == "$q"* && "$target" == *"$q" && ${#target} -ge 2 ]]; then
    local swant sok
    swant="${target:1:${#target}-2}"
    sok=0
    case "$op" in
      '==') [[ "$actual" == "$swant" ]] && sok=1 ;;
      '!=') [[ "$actual" != "$swant" ]] && sok=1 ;;
      *) echo "   [FAIL] 字符串字面量只支持 == / !=：$assertion"; FAIL=$((FAIL + 1)); return 1 ;;
    esac
    if [[ $sok -eq 1 ]]; then
      echo "   [OK]   $assertion  (actual=$actual)"
      return 0
    fi
    echo "   [FAIL] $assertion  (actual=$actual)"
    FAIL=$((FAIL + 1))
    return 1
  fi
  # 右侧可以是数字，也可以是**另一个度量名**（不变量断言，如
  # `hprof_object_count >= hprof_reachable_object_count`）。不展开的话，bash 会
  # 把它当算术变量引用，`set -u` 下直接 unbound variable 把整个 verify 打断。
  if ! printf '%s' "$target" | grep -qE '^-?[0-9]+$'; then
    local tname="$target"
    tname="${tname%%[![:alnum:]_]*}"
    if [[ -n "$tname" && "$tname" != "$target" ]]; then
      echo "   [FAIL] 断言右侧无法解析：$assertion"
      FAIL=$((FAIL + 1))
      return 1
    fi
    local tval
    tval="$(metric_value "$metrics" "$tname")"
    if [[ "$tval" == "MISSING" ]]; then
      echo "   [MISS] ${assertion}（右侧度量 $tname 未实现）"
      return 2
    fi
    [[ -z "$tval" ]] && tval=0
    target="$tval"
  fi
  ok=0
  case "$op" in
    '==') [[ "$actual" -eq "$target" ]] && ok=1 ;;
    '!=') [[ "$actual" -ne "$target" ]] && ok=1 ;;
    '>=') [[ "$actual" -ge "$target" ]] && ok=1 ;;
    '<=') [[ "$actual" -le "$target" ]] && ok=1 ;;
    '>') [[ "$actual" -gt "$target" ]] && ok=1 ;;
    '<') [[ "$actual" -lt "$target" ]] && ok=1 ;;
    '=~') printf '%s' "$actual" | grep -qE "$target" && ok=1 ;;
    *) echo "   [FAIL] 无法解析断言：$assertion"; FAIL=$((FAIL + 1)); return 1 ;;
  esac
  if [[ $ok -eq 1 ]]; then
    echo "   [OK]   $assertion  (actual=$actual)"
    return 0
  fi
  echo "   [FAIL] $assertion  (actual=$actual)"
  FAIL=$((FAIL + 1))
  return 1
}

verify_sample() { # $1 = meta.yaml 路径
  local meta="$1"
  local dir id type file abs want_size want_sha metrics assertion rc
  local actual_size actual_sha
  dir="$(dirname "$meta")"
  id="$(meta_get "$meta" id)"
  type="$(meta_get "$meta" type)"
  file="$(meta_get "$meta" file)"
  want_size="$(meta_get "$meta" size_bytes)"
  want_sha="$(meta_get "$meta" sha256)"
  abs="$dir/$file"
  # 平铺式 sidecar（`*.meta.yaml` 与样本文件同级）的 `file:` 是相对 FIXTURES 根写的
  # （GD-P20 就是这么登记的），不能一律按 meta 所在目录解析——否则「样本文件缺失」
  # 会把一个已入库的真件报成丢失。回退只在直接路径不存在时生效，不改变目录式样本的行为。
  if [[ ! -f "$abs" && -f "$FIXTURES/$file" ]]; then
    abs="$FIXTURES/$file"
  fi

  echo "── $id ($type)  $(basename "$dir")"
  if [[ ! -f "$abs" ]]; then
    # 不入库夹具（meta.yaml 的 external: true）：缺失是预期状态，记 NOTE 而不是 FAIL。
    # 但必须显式写出「本机未校验」——静默跳过会让下一轮以为 B/A 类都过了。
    if [[ "$(meta_get "$meta" external)" == "true" ]]; then
      echo "   [NOTE] EXTERNAL 样本未就位（$file 不入库）：本轮不校 sha256/断言，重采后自动恢复校验"
      EXTERNAL_META=$((EXTERNAL_META + 1))
      return
    fi
    echo "   [FAIL] 样本文件缺失：$file"
    FAIL=$((FAIL + 1))
    return
  fi
  [[ "$(meta_get "$meta" external)" == "true" ]] && \
    echo "   [NOTE] EXTERNAL 样本在本机就位，按 sha256 实校（文件不入库，CI 上会记 NOTE 跳过）"
  actual_size="$(wc -c <"$abs" | tr -d ' ')"
  actual_sha="$(sha "$abs")"
  if [[ "$actual_size" != "$want_size" ]]; then
    echo "   [FAIL] size_bytes 不符：meta=$want_size actual=$actual_size"
    FAIL=$((FAIL + 1))
  else
    echo "   [OK]   size_bytes = $actual_size"
  fi
  if [[ "$actual_sha" != "$want_sha" ]]; then
    echo "   [FAIL] sha256 不符：meta=$want_sha actual=$actual_sha"
    FAIL=$((FAIL + 1))
  else
    echo "   [OK]   sha256 = ${actual_sha:0:16}…"
  fi

  metrics="$(compute_metrics "$type" "$abs")"
  while IFS= read -r assertion; do
    [[ -z "$assertion" ]] && continue
    eval_assertion "$assertion" "$metrics" "$type"
    rc=$?
    # A 类没有 RAW/VERIFIED 分级可依赖：meta.yaml 的 expected 就是样本自身的结构
    # 事实，写了就必须算得出，以 FAIL 处理才能接住原先得出的那条红线。
    if [[ $rc -eq 2 ]]; then
      echo "   [FAIL] 断言用了未实现的度量：${assertion}（要么补实现要么删断言）"
      FAIL=$((FAIL + 1))
    fi
  done < <(meta_expected "$meta")
}

if [[ ! -d "$FIXTURES" ]]; then
  echo "错误：找不到 fixtures 目录 $FIXTURES" >&2
  exit 1
fi

# ---------------------------------------------------------------- B 类：INDEX.csv 驱动
# index_tsv：把 INDEX.csv 拆成 `id ⇥ type ⇥ file ⇥ expected_summary ⇥ quality ⇥ status ⇥ 行号`。
# 必须自己做引号态机而不是 awk -F,：collector 与 expected_summary 是带引号的字段
# 且内含逗号（如 `"-Xlog:gc*,safepoint"`），按逗号硬切会让后面所有列左移，
# 于是 file 列读到的是 sha256，整个校验会在不存在的文件名上全部判失败。
index_tsv() { # $1 = INDEX.csv
  awk '
    NR == 1 { next }
    /^[[:space:]]*$/ { next }
    {
      line = $0; n = 0; buf = ""; q = 0
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (c == "\"") { q = !q; continue }
        if (c == "," && q == 0) { fld[++n] = buf; buf = ""; continue }
        buf = buf c
      }
      fld[++n] = buf
      if (n < 18) { printf "MALFORMED\t%d\t%s\n", NR, line; next }
      printf "%s\t%s\t%s\t%s\t%s\t%s\t%d\n", fld[1], fld[2], fld[4], fld[14], fld[17], fld[18], NR
    }
  ' "$1"
}

# mark_quarantine <id> <type>：只改该行的最后一列（status）。
# 不用 awk -F, 重建整行：那会洗掉字段里的引号，使 INDEX.csv 不再是采集时
# 落盘的那份字节。status 固定在末尾且从不加引号，所以「末逗号之后」定位是安全的。
mark_quarantine() {
  local tmp rc
  tmp="$(mktemp)"
  awk -v id="$1" -v tp="$2" '
    NR == 1 { print; next }
    index($0, id "," tp ",") == 1 {
      p = match($0, /,[^,]*$/)
      print substr($0, 1, p - 1) ",QUARANTINE"
      hit = 1
      next
    }
    { print }
    END { exit !hit }
  ' "$INDEX_CSV" >"$tmp" && mv "$tmp" "$INDEX_CSV"
  rc=$?
  [[ $rc -ne 0 ]] && rm -f "$tmp"
  return $rc
}

verify_index() {
  local id type file expr quality status lineno abs metrics one row_bad rc
  local hit_rows=0 planned=0 quarantined=0 unverified=0
  # 字段分隔必须用显式 $'\t'：写 `IFS=<真 tab> read` 的话，bash 把紧跟 `IFS=`
  # 的空白当成分词而不是值，得到的是“IFS 为空、整行进第一个变量”。
  local TAB=$'\t'
  echo
  echo "══ B 类：逐行执行 INDEX.csv 的 expected_summary"
  while IFS="$TAB" read -r id type file expr quality status lineno; do
    if [[ "$id" == "MALFORMED" ]]; then
      echo "   [FAIL] 第 $type 行列数不足 18（登记格式损坏，后面的列全都不可信）：$file"
      FAIL=$((FAIL + 1))
      continue
    fi
    [[ -n "$WANT" && "$id" != "$WANT" ]] && continue
    # EXTERNAL：登记的是真实存在但**不入库**的样本。B 类在 CI 上无文件可算，
    # 既不能当 PLANNED 静默丢弃（那是已采集的夹具，数字已进 golden），
    # 也不能报「登记的文件不存在」而把整轮验证染红。
    if [[ "$status" == "EXTERNAL" ]]; then
      EXTERNAL_INDEX=$((EXTERNAL_INDEX + 1))
      if [[ -f "$FIXTURES/$file" ]]; then
        echo "── $id/$type  [EXTERNAL 本机就位] 按登记断言实校"
      else
        echo "── $id/$type  [EXTERNAL] 文件不入库，B 类跳过（sha256 已登记，重采后可校）"
        continue
      fi
    fi
    if [[ "$status" == "PLANNED" || -z "$file" ]]; then
      planned=$((planned + 1))
      continue
    fi
    hit_rows=$((hit_rows + 1))
    abs="$FIXTURES/$file"
    row_bad=0
    if [[ ! -f "$abs" ]]; then
      echo "── $id/$type  [FAIL] 登记的文件不存在：$file"
      FAIL=$((FAIL + 1))
      row_bad=1
    else
      echo "── $id/$type  $(basename "$(dirname "$abs")")  quality=$quality status=$status"
      metrics="$(compute_metrics "$type" "$abs")"
      while IFS= read -r one; do
        # `0` 是采集脚本在 jfr 工具缺失时留下的占位，不是断言。
        [[ -z "$one" || "$one" == "0" ]] && continue
        # 不是 `度量 运算符 值` 形状的段是登记时的说明文字（GD-P20/GD-P21 的
        # 首段就是「synthetic（…，不作 Golden 验收）」）——全角括号里的逗号曾被
        # 当成列分隔，一度使整个字段进不到断言解析。不能当断言判红，也不能静默丢弃。
        if ! printf '%s' "$one" | grep -qE '^[[:space:]]*[A-Za-z_][A-Za-z0-9_]*[[:space:]]*(==|!=|>=|<=|=~|>|<)'; then
          echo "   [NOTE] $one"
          continue
        fi
        eval_assertion "$one" "$metrics" "$type"
        rc=$?
        if [[ $rc -eq 2 ]]; then
          if [[ "$quality" == "VERIFIED" ]]; then
            echo "   [FAIL] 验收行用了未实现的度量：${one}（要么补实现要么删断言）"
            FAIL=$((FAIL + 1))
            row_bad=1
          else
            # 显式披露而不是缺席：RAW 行的这些断言确实没被验证过，写出来才能
            # 防止下一轮把「没报红」误读成「已验证」。
            echo "   [UNVERIFIED] $one"
            unverified=$((unverified + 1))
          fi
        elif [[ $rc -ne 0 ]]; then
          row_bad=1
        fi
      done < <(printf '%s\n' "$expr" | tr ';' '\n')
    fi
    if [[ $row_bad -eq 1 ]]; then
      quarantined=$((quarantined + 1))
      QUARANTINE_LIST="${QUARANTINE_LIST}${id}:${type} "
    fi
  done < <(index_tsv "$INDEX_CSV")

  if [[ $hit_rows -eq 0 ]]; then
    echo "   （无已采集行可校，PLANNED $planned 行不计）"
    return 0
  fi
  echo "   小计：校了 $hit_rows 行，QUARANTINE $quarantined 行，PLANNED 跳过 $planned 行，UNVERIFIED $unverified 条，EXTERNAL $EXTERNAL_INDEX 行"

  if [[ -n "$QUARANTINE_LIST" ]]; then
    echo
    echo "[QUARANTINE] 以下登记行未过 expected_summary，不得作为验收输入："
    for pair in $QUARANTINE_LIST; do
      echo "  - ${pair%%:*}/${pair##*:}"
    done
    if [[ $MARK_QUARANTINE -eq 1 ]]; then
      for pair in $QUARANTINE_LIST; do
        if mark_quarantine "${pair%%:*}" "${pair##*:}"; then
          echo "   已写 status=QUARANTINE：${pair%%:*}/${pair##*:}"
        else
          echo "   [FAIL] 回写失败（未找到该行）：${pair%%:*}/${pair##*:}"
        fi
      done
    else
      echo "   （本轮未改写 INDEX.csv；加 --mark-quarantine 才会把 status 列写为 QUARANTINE）"
    fi
  fi
}

INDEX_CSV="$FIXTURES/INDEX.csv"

found=0
if [[ $RUN_META -eq 1 ]]; then
  while IFS= read -r meta; do
    if [[ -n "$WANT" ]]; then
      if [[ "$(meta_get "$meta" id)" != "$WANT" ]]; then
        continue
      fi
    fi
    found=1
    verify_sample "$meta"
  # TEMPLATE.meta.yaml 是空白模板（id=GD-000、file=raw/recording.jfr 都是占位），
  # 扩平铺式扫描后必须显式排除，否则「模板字段写了断言但没文件」会永久报红。
  done < <(find "$FIXTURES" \( -name meta.yaml -o \( -name '*.meta.yaml' ! -name 'TEMPLATE.meta.yaml' \) \) | sort)

  if [[ $found -eq 0 && $RUN_INDEX -eq 0 ]]; then
    # 必须写 ${WANT}：bash 3.2 在 UTF-8 locale 下会把后继全角括号‘）’的字节误归入变量名。
    echo "未找到匹配的样本 ${WANT:+（${WANT}）}。若尚未采集，请运行 tests/fixtures/scripts/collect-jdk21.sh" >&2
    exit 1
  fi
fi

if [[ $RUN_INDEX -eq 1 ]]; then
  if [[ -f "$INDEX_CSV" ]]; then
    verify_index
  else
    echo "   [FAIL] 缺 $INDEX_CSV —— 登记表丢失时 B 类校验不能默写成通过。"
    FAIL=$((FAIL + 1))
  fi
fi

echo
if [[ $EXTERNAL_META -gt 0 || $EXTERNAL_INDEX -gt 0 ]]; then
  echo "verify: EXTERNAL 样本 meta $EXTERNAL_META 个 / INDEX 行 $EXTERNAL_INDEX 行 —— 它们**未被验证**，"
  echo "        不得据此声明夹具已完成验收（重采命令：tests/fixtures/scripts/collect-hprof.sh）"
fi
if [[ $FAIL -eq 0 ]]; then
  echo "verify: 全部通过（断言 $CHECKED 条）"
  exit 0
fi
echo "verify: $FAIL 项失败（断言 $CHECKED 条；未过的登记行只能标 QUARANTINE，不得删样本或改断言迁就实测值）"
exit 1
