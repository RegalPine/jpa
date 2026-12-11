#!/usr/bin/env bash
# Fuzz 种子语料生成（P3 计划 §10：「种子 = GD-S 真实样本 + P2 已有损坏/截断负例 」；
# P4 计划 §6.3 追加第 4 目标 parse_profile，种子来源多一类 POC-05 的 hand-crafted 变体；
# P5 计划 §7.3 追加第 5 目标 parse_hprof，种子来源多一类 POC-04 的合成件与八份 malformed-*；
# P6 计划 §Stage 3 追加第 6 目标 parse_otel，种子来源多两类——POC-12 自产导出器的四臂
# 真件（GD-P25/26/28/29）+ GD-P27 负样本，以及 golden 明列的四例畸形 protobuf 线型；
# P7 计划 §Stage 3 追加第 7 目标 parse_bridge_frame，种子来源再多一类：Bridge 的
# 协议帧真件在本轮还不存在（JmxBridge.java 到 Stage 4 才落），因此只能按
# `JPA-03-002 §15.5` 的字段清单构造，与 POC-05 的 hc-* collapsed 变体同族做法。
# P8 计划 §Stage 9 追加第 8 目标 detect_anomaly（入口文档 **D-264**）：首个不绑 parser 的
# 目标，被测面是「反序列化之后的输入约束与统计核」，故种子首次分成两族——JSON 形状族
# （POC-17 真机 GC log 派生的 MetricSeries + 按本 crate serde 实测输出构造的四个可解型）
# 与位模式族（合成序列臂：随机字节几乎不成 JSON，没有构造种子统计核一条也跑不到）。
#
# 为什么是脚本而不是一堆手工拷进去的文件：
# 1) 种子必须可复现——评审者能从脚本读出每个种子的来源字节区间与变换，而不必
#    相信一个来路不明的二进制；语料内容本身写进 fuzz/corpus/README.txt。
# 2) 种子必须有界。libFuzzer 的 -max_len 默认 4096，而真实 JFR 录制是 255 KB~4 MB、
#    GC Log 最大 4.3 MB；直接拷原文件会被当作「超大种子」丢弃，跑完一分钟语料里
#    连文件头都没碰到，得到的绿灯是假的。本脚本把每个种子压到 <= 64 KiB，
#    并在越界时直接失败（见 put()）。
# 3) 夹具会随采集轮次更新，脚本重跑即与当前夹具对齐。
#
# 用法：bash fuzz/seed-corpus.sh
# 幂等：每次运行先清空 fuzz/corpus/<target>/ 再重建，不累积历史种子
#      （累积的探索语料属于 fuzz/sessions/，不入库）。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

MAX_LEN=65536
CORPUS="fuzz/corpus"
FIX="tests/fixtures"
P2="poc/poc-03-jfr/corpora"
TARGETS="parse_jfr parse_gc_log parse_thread_dump parse_profile parse_hprof parse_otel parse_bridge_frame detect_anomaly tool_call_input"
MANIFEST="$(mktemp)"
trap 'rm -f "$MANIFEST"' EXIT

die() { printf 'seed-corpus: %s\n' "$1" >&2; exit 1; }

# 来源缺失就硬失败：静默跳过会让「语料已入库」变成一句空话。
need() { [[ -f "$1" ]] || die "缺少来源样本：$1（先跑 tests/fixtures/scripts/collect-scenarios.sh 或 collect-gc-variants.sh）"; }

register() { # register <target> <name> <provenance>  —— 给已落盘的种子算尺寸/摘要并记账
  local target="$1" name="$2" prov="$3" out size sha
  [[ -n "$prov" ]] || die "$target/$name 没写来源说明"
  out="$CORPUS/$target/$name"
  size="$(wc -c < "$out" | tr -d '[:space:]')"
  sha="$(shasum -a 256 "$out" | cut -c1-16)"
  (( size <= MAX_LEN )) || die "$target/$name 有 $size 字节 > max_len ${MAX_LEN}，请改用切片而不是放宽上限"
  printf '%s\t%s\t%s\t%s\t%s\n' "$target" "$name" "$size" "$sha" "$prov" >> "$MANIFEST"
}

put() { # put <target> <name> <provenance>  —— 从 stdin 接收种子字节
  local target="$1" name="$2" prov="$3"
  cat > "$CORPUS/$target/$name"
  register "$target" "$name" "$prov"
}

for t in $TARGETS; do
  rm -rf "$CORPUS/$t"
  mkdir -p "$CORPUS/$t"
done

# ───────────────────────────── parse_jfr ─────────────────────────────
# 被测面是自研 record 解码（WP-P3-003）：chunk 头、常量池、事件长度字段都是逆向+
# 实测得到的（风险 R-23 族），畸形长度造成的越界/超大分配是主要预言对象。
JFR_REAL="$FIX/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr"
JFR_CPU="$FIX/jfr/GD-S02-jdk21-darwin-arm64-cpu/raw/recording.jfr"
JFR_ALLOC="$FIX/jfr/GD-S05-jdk21-darwin-arm64-alloc-big/raw/recording.jfr"
need "$JFR_REAL"; need "$JFR_CPU"; need "$JFR_ALLOC"

: | put parse_jfr 00-empty.jfr 'P2 C-01-empty.jfr：0 字节，最短输入'
cat "$P2/C-02-short-1.jfr" | put parse_jfr 01-short-1.jfr 'P2 C-02：1 字节，连 magic 都凑不齐'
cat "$P2/C-03-short-30.jfr" | put parse_jfr 02-short-30.jfr 'P2 C-03：30 字节，magic 完整但头不完整'
cat "$P2/C-04-header-only.jfr" | put parse_jfr 03-header-only.jfr 'P2 C-04：68 字节，只有 chunk 头无正文'
head -c "$MAX_LEN" "$JFR_REAL" | put parse_jfr 04-gd001-head-64k.jfr 'GD-001 recording.jfr 前 65536 字节（真实头+常量池起始，尾部按截断处理）'
head -c "$MAX_LEN" "$JFR_CPU" | put parse_jfr 05-gds02-head-64k.jfr 'GD-S02 CPU 场景 recording.jfr 前 65536 字节（ExecutionSample 密集的常量池）'
head -c "$MAX_LEN" "$JFR_ALLOC" | put parse_jfr 06-gds05-head-64k.jfr 'GD-S05 分配场景 recording.jfr 前 65536 字节（对象/类常量条目多）'
head -c "$MAX_LEN" "$P2/C-05-bad-magic.jfr" | put parse_jfr 07-bad-magic.jfr 'P2 C-05：magic 改写后截 64 KiB，走格式判定拒绝分支'
head -c "$MAX_LEN" "$P2/C-06-version-99.jfr" | put parse_jfr 08-version-99.jfr 'P2 C-06：主/次版本改成 99.99 后截 64 KiB'
head -c "$MAX_LEN" "$P2/C-07-chunksize-zero.jfr" | put parse_jfr 09-chunksize-zero.jfr 'P2 C-07：chunk_size=0 后截 64 KiB（零步进死循环风险）'
head -c "$MAX_LEN" "$P2/C-08-chunksize-huge.jfr" | put parse_jfr 10-chunksize-huge.jfr 'P2 C-08：chunk_size 超大后截 64 KiB（越界/超大分配风险）'
head -c "$MAX_LEN" "$P2/C-09-cp-beyond.jfr" | put parse_jfr 11-cp-beyond.jfr 'P2 C-09：常量池偏移/长度指到 chunk 外后截 64 KiB'
head -c "$MAX_LEN" "$P2/C-10-md-beyond.jfr" | put parse_jfr 12-md-beyond.jfr 'P2 C-10：metadata 偏移/长度指到 chunk 外后截 64 KiB'
head -c "$MAX_LEN" "$P2/C-14-zero-size-record.jfr" | put parse_jfr 14-zero-size-record.jfr 'P2 C-14：某条 record 长度置 0 后截 64 KiB（翻转点在偏移 69，切片里保留）'
# C-13 的翻转在偏移 390980（cmp -l 已核实），切到 64 KiB 后与原始 GD-001 逐字节相同，
# 拉进去只会得到 04 的副本。所以这条种子不沿用 C-13 的切片，而是在前 64 KiB
# 正文区内自己覆写一字节，让“中部翻位”这个分支真的落在种子里。
head -c "$MAX_LEN" "$JFR_REAL" > "$CORPUS/parse_jfr/13-flip-20000.jfr"
printf '\xff' | dd of="$CORPUS/parse_jfr/13-flip-20000.jfr" bs=1 seek=20000 count=1 conv=notrunc 2>/dev/null \
  || die '无法在偏移 20000 覆写字节（13-flip-20000.jfr）'
register parse_jfr 13-flip-20000.jfr 'GD-001 前 65536 字节，并将偏移 20000 一字节改为 0xFF（正文中部事件头被打乱）'
{ head -c 65530 "$JFR_REAL"; printf '\xff\xff\xff\xff\xff\xff'; } | put parse_jfr 15-tail-garbage.jfr 'GD-001 前 65530 字节 + 6 字节 0xFF（尾部半条 record 带垃圾）'
{ head -c 32768 "$JFR_REAL"; head -c 32768 "$JFR_REAL"; } | put parse_jfr 16-two-chunks-2x32k.jfr 'GD-001 前 32768 字节重复两次（多 chunk 循环 + 第二个 chunk 本身被截断）'
dd if=/dev/zero bs=4096 count=1 2>/dev/null | put parse_jfr 17-all-zero-4k.jfr '4096 个 0 字节：magic 不合法且所有长度字段为 0 的组合分支'

# ──────────────────────────── parse_gc_log ───────────────────────────
# 被测面是 JDK8 Legacy 与 JDK9+ Unified 两代语法共用的一套 tokenizer（WP-P3-006），
# 行数与偏移都在 UNPARSED_LINE 记账里，畸形行造成越界会直接崩在这里。
GCL_S01="$FIX/gclog/GD-S01-jdk21-darwin-arm64-baseline/raw/gc.log"
GCL_S03="$FIX/gclog/GD-S03-jdk21-darwin-arm64-young-gc/raw/gc.log"
GCL_S06="$FIX/gclog/GD-S06-jdk21-darwin-arm64-lock-contention/raw/gc.log"
GCL_S07="$FIX/gclog/GD-S07-jdk21-darwin-arm64-deadlock/raw/gc.log"
GCL_S09="$FIX/gclog/GD-S09-jdk21-darwin-arm64-classload/raw/gc.log"
GCL_002="$FIX/gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log"
vcount=0
for d in "$FIX"/gclog/GD-V*/raw/gc.log; do need "$d"; vcount=$((vcount + 1)); done
(( vcount == 6 )) || die "GD-V 版本矩阵应有 6 份，实际 $vcount 份（跑 collect-gc-variants.sh）"
need "$GCL_S01"; need "$GCL_S03"; need "$GCL_002"

: | put parse_gc_log 00-empty.log '0 字节：空日志必须出 0 事件而不是崩'
cat "$GCL_S01" | put parse_gc_log 01-gds01-full.log 'GD-S01 gc.log 全文（9989 字节，JDK21 Unified G1）'
cat "$GCL_S06" | put parse_gc_log 02-gds06-full.log 'GD-S06 gc.log 全文（锁竞争场景，Unified）'
cat "$GCL_S09" | put parse_gc_log 03-gds09-full.log 'GD-S09 gc.log 全文（类加载场景，Unified）'
cat "$GCL_002" | put parse_gc_log 04-gd002-full.log 'GD-002 gc.log 全文（38403 字节，Unified 含 pause 装饰器）'
cat "$FIX/gclog/GD-V1-jdk8-darwin-x86_64-parallel/raw/gc.log" | put parse_gc_log 05-gdv1-jdk8-parallel.log 'GD-V1 全文（51708 字节，JDK8 Legacy Parallel，无装饰器）'
head -c "$MAX_LEN" "$FIX/gclog/GD-V6-jdk21-darwin-arm64-serial/raw/gc.log" | put parse_gc_log 06-gdv6-serial-64k.log 'GD-V6 Serial 前 65536 字节'
head -c "$MAX_LEN" "$FIX/gclog/GD-V3-jdk21-darwin-arm64-parallel/raw/gc.log" | put parse_gc_log 07-gdv3-parallel-64k.log 'GD-V3 JDK21 Parallel 前 65536 字节（措辞与 G1 不同）'
head -c "$MAX_LEN" "$FIX/gclog/GD-V4-jdk21-darwin-arm64-zgc/raw/gc.log" | put parse_gc_log 08-gdv4-zgc-64k.log 'GD-V4 ZGC 前 65536 字节（Pause Mark Start/Resume 一类自定义阶段措辞）'
head -c "$MAX_LEN" "$FIX/gclog/GD-V5-jdk21-darwin-arm64-shenandoah/raw/gc.log" | put parse_gc_log 09-gdv5-shenandoah-64k.log 'GD-V5 Shenandoah 前 65536 字节'
head -c "$MAX_LEN" "$FIX/gclog/GD-V2-jdk8-darwin-x86_64-g1/raw/gc.log" | put parse_gc_log 10-gdv2-jdk8-g1-64k.log 'GD-V2 JDK8 Legacy G1 前 65536 字节'
head -c "$MAX_LEN" "$GCL_S03" | put parse_gc_log 11-gds03-phases-64k.log 'GD-S03 前 65536 字节（[gc,phases] 分层行密集）'
{ head -c 4096 "$FIX/gclog/GD-V1-jdk8-darwin-x86_64-parallel/raw/gc.log"; head -c 4096 "$GCL_S01"; } | put parse_gc_log 12-mixed-legacy-unified.log 'GD-V1 前 4096 字节 + GD-S01 前 4096 字节：两代格式混排，考验版本判定不被前后矛盾带崩'
head -c 4096 "$GCL_S03" | put parse_gc_log 13-truncated-mid-line.log 'GD-S03 前 4096 字节且不落在换行上：最后一行半截'
awk 'BEGIN { printf "[gc 1.234s 0:00:00.010] GC(0) Pause "; for (i = 0; i < 3000; i++) printf "1234567890 "; printf "\n" }' | put parse_gc_log 14-one-huge-line.log '一条约 33 KB 的单行（无换行的超长行，考验行缓冲与 max_record_size）'
head -c 4096 "$JFR_REAL" | put parse_gc_log 15-non-utf8-bytes.log 'GD-001 JFR 头 4096 字节当 GC Log 喂：非法 UTF-8 + 二进制控制字符'
head -c 4096 "$GCL_S07" | awk '{print $0 "\r"}' | put parse_gc_log 16-crlf.log 'GD-S07 前 4096 字节并把行尾改成 CRLF：Windows 换行（用 awk 而不是 sed，BSD sed 不展开 \r）'
{ head -c 2048 "$GCL_S01"; printf 'a\0b\0c\n'; tail -c 2048 "$GCL_S01"; } | put parse_gc_log 17-nul-bytes.log 'GD-S01 前 2048 字节 + 裸 NUL + GD-S01 末 2048 字节：中间夹控制字符且首尾都不落行界'

# ────────────────────────── parse_thread_dump ────────────────────────
# WP-P3-009 之后锁行、死锁段、ownable 段都会按结构解析（不再整行留在 LOG_LINE），
# 于是多出「地址不是十六进制」「held by thread 后面没数字」「线程头截半」这些新分支。
TD_S06="$FIX/threaddump/GD-S06-jdk21-darwin-arm64-lock-contention/raw/thread-dump.txt"
TD_S06L="$FIX/threaddump/GD-S06-jdk21-darwin-arm64-lock-contention/raw/thread-dump-l.txt"
TD_S07="$FIX/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt"
TD_S07L="$FIX/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump-l.txt"
TD_S03L="$FIX/threaddump/GD-S03-jdk21-darwin-arm64-young-gc/raw/thread-dump-l.txt"
for f in "$TD_S06" "$TD_S06L" "$TD_S07" "$TD_S07L" "$TD_S03L"; do need "$f"; done

: | put parse_thread_dump 00-empty.txt '0 字节 dump'
cat "$TD_S06" | put parse_thread_dump 01-gds06-jcmd.txt 'GD-S06 thread-dump.txt 全文（jcmd Thread.print -l，16625 字节，含 monitor + AQS 竞争）'
cat "$TD_S06L" | put parse_thread_dump 02-gds06-jstack-l.txt 'GD-S06 thread-dump-l.txt 全文（jstack -l 通道，与 jcmd 版本字节数不同）'
cat "$TD_S07" | put parse_thread_dump 03-gds07-jcmd.txt 'GD-S07 thread-dump.txt 全文（两个死锁段 + Found 2 deadlocks. 声明位）'
cat "$TD_S07L" | put parse_thread_dump 04-gds07-jstack-l.txt 'GD-S07 thread-dump-l.txt 全文（jstack -l 死锁版）'
cat "$TD_S03L" | put parse_thread_dump 05-gds03-jstack-l.txt 'GD-S03 thread-dump-l.txt 全文（无锁竞争的普通 dump，负例基线）'
sed -n '/^Found one Java-level deadlock:/,$p' "$TD_S07" | put parse_thread_dump 06-gds07-deadlock-only.txt 'GD-S07 从「Found one Java-level deadlock:」到文件末尾：只有死锁段、没有任何线程块'
head -c 8000 "$TD_S06" | put parse_thread_dump 07-truncated-mid-header.txt 'GD-S06 前 8000 字节且不落行界：线程头被截半'
head -n 3 "$TD_S06" | put parse_thread_dump 08-header-only.txt 'GD-S06 前 3 行（pid / 时间 / JVM 版本行），无线程'
sed 's/<0x/<0z/g' "$TD_S06" | put parse_thread_dump 09-bad-lock-hex.txt 'GD-S06 全文但所有锁地址前缀 0x 改成 0z：十六进制解析失败分支'
sed 's/which is held by "[^"]*"/which is held by/' "$TD_S07" | put parse_thread_dump 10-holder-name-stripped.txt 'GD-S07 把死锁段的 which is held by "name" 改成没有名字：持有者标识缺失'
sed -n '1,/Locked ownable synchronizers:/p' "$TD_S06L" | put parse_thread_dump 11-ownable-header-only.txt 'GD-S06 -l 版截到第一个「Locked ownable synchronizers:」行为止：段头有、条目无'
grep -E '^("|[[:space:]]+java\.lang\.Thread\.State)' "$TD_S06" | put parse_thread_dump 12-header-and-state-only.txt 'GD-S06 只保留线程头与 State 行：锁行与栈帧整体缺失'
sed 's/^Found 2 deadlocks\./Found 9 deadlocks./' "$TD_S07" | put parse_thread_dump 13-deadlock-decl-mismatch.txt 'GD-S07 把声明位改成 Found 9 deadlocks.：声明数与实际段数矛盾'
awk '{print $0 "\r"}' "$TD_S07" | put parse_thread_dump 14-crlf.txt 'GD-S07 全文改 CRLF 行尾：缩进与段落边界里的 \r'
head -c 8192 "$JFR_REAL" | put parse_thread_dump 15-non-utf8-bytes.txt 'GD-001 JFR 头 8192 字节当 dump 喂：非法 UTF-8 且无引号线程头'
# 真实夹具里搜不到 “held by thread N”（grep -rln 为空）：那是 JDK 8 jstack 的内联写法，
# Temurin 21 只用死锁段的 which is held by "name"。所以这条种子只能从真实行改写得
# 到，不是“拷现成样本”——它专门给 WP-P3-009 新加的 thread-number 转写分支喂料。
sed '/- waiting to lock/ s/$/ held by thread 37/' "$TD_S06" | put parse_thread_dump 16-inline-held-by-thread.txt 'GD-S06 四条 waiting to lock 行末尾拼上 JDK 8 形态的 held by thread 37（夹具里无此形式，按行改写得到）'
sed '/- waiting to lock/ s/$/ held by thread/' "$TD_S06" | put parse_thread_dump 17-inline-held-by-no-number.txt '同 16 但把后面的数字删掉，只留 held by thread：声明了持有者却读不出线程号'
# P5 基线轮 fuzz 回归（现场 crash-41eac479…，唯一新崩溃）：死锁段里一行恰好是 `":`（两字节），
# 旧写法 trimmed[1..len-2] 切成 [1..0] panic "byte range starts at 1 but ends at 0"（grammar.rs
# 死锁段提取）。已改为 get + saturating_sub；种子与回归用例
# parser-thread-dump/tests/fuzz_regressions.rs::a_bare_quoted_colon_line_inside_a_deadlock_section_never_slices_backwards
# 同款，防该分支退化。
printf '93140:\n2026-12-01 00:44:27\nFull thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)\nFound one Java-level deadlock:\n":\n"Thread-2":\nwaiting to lock <0x000000076ab62248> (a java.lang.Object)\nwhich is held by "Thread-1"\nFound 1 deadlock.\n' | put parse_thread_dump 18-deadlock-bare-quoted-colon.txt 'P5 fuzz 现场 crash-41eac479 最小化：死锁段含两字节 ": 行（grammar.rs 切片回归种子）'

# ───────────────────────────── parse_profile ─────────────────────────────
# 被测面是 collapsed 文本的逐行结构判定（WP-P4-001）：`;` 帧链 + 尾列权重。
# 这是四个格式里唯一「用户能手工写出来」的输入，没有二进制魔数挡在前面，
# 因此畸形面比前三个目标更宽；且解析行为受调用方声明影响（线程名前缀 /
# profile 类型 / 权重单位），目标里跑了两臂，种子必须同时喂得到声明档。
PROF_CPU="$FIX/profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed"
PROF_WALL="$FIX/profile/GD-P13-jdk21-macos-aarch64-wall/raw/wallclock.collapsed"
HC="poc/poc-05-profile/fixtures/handcrafted"
need "$PROF_CPU"; need "$PROF_WALL"
for f in "$HC"/hc-0[1-5]*.collapsed; do need "$f"; done

: | put parse_profile 00-empty.collapsed '0 字节：空输入必须出 0 条样本而不是崩'
cat "$PROF_CPU" | put parse_profile 01-gdp12-full.collapsed 'GD-P12 cpu.collapsed 全文（860 字节，17 条栈，含 50 帧深栈 / 递归 / native / inline / 截断）'
cat "$PROF_WALL" | put parse_profile 02-gdp13-full.collapsed 'GD-P13 wallclock.collapsed 全文（152 字节，7 条栈，wall-clock 语义面）'
cat "$HC/hc-01-inline-native.collapsed" | put parse_profile 03-hc01-inline-native.collapsed 'POC-05 hand-crafted hc-01：inline./native./kernel./C++ 模板帧混排（含 std::vector<int, std::allocator<int> > 一类的空格与尖括号）'
cat "$HC/hc-02-truncated-unwalkable.collapsed" | put parse_profile 04-hc02-truncated.collapsed 'POC-05 hand-crafted hc-02：[unknown] / [break_stack] / [not_walkable] 三种栈不可走形态'
cat "$HC/hc-03-thread-prefix.collapsed" | put parse_profile 05-hc03-thread-prefix.collapsed 'POC-05 hand-crafted hc-03：async-profiler -t 的线程名前缀形态（声明臂的主要靶子）'
cat "$HC/hc-04-malformed.collapsed" | put parse_profile 06-hc04-malformed.collapsed 'POC-05 hand-crafted hc-04：无权重行 / 权重非数字 / 负权重 / 空段 main;;leaf / 裸数字行 / 1e999 / 小数权重 / 重复行'
cat "$HC/hc-05-wall-clock.collapsed" | put parse_profile 07-hc05-wall.collapsed 'POC-05 hand-crafted hc-05：wall-clock 全量版（权重跨三个数量级）'
# 权重列的取值边界：collapsed 没有类型系统，`inf` / `nan` / `1e999` / `--3` / `+5` 都写得出来，
# 而 SampleWeight 的 NaN 与负值拒绝是 §18.4 的硬约束。真实夹具里不存在这些形态
# （grep 过 GD-P12/GD-P13 与 hc-01~05，权重列全是非负整数），因此这条只能人工构造，
# 与 16~17 两条 thread-dump 种子同理——POC-05 报告已逐条披露哪些是构造件。
awk 'BEGIN { print "main;a 1e999"; print "main;b -5"; print "main;c inf"; print "main;d NaN"; print "main;e --3"; print "main;f +5"; print "main;g 99999999999999999999999"; print "main;h 0"; print "main;i 0.000001" }' | put parse_profile 08-weight-bounds.collapsed '九行权重取值边界（溢出 / 负 / inf / nan / 双负号 / 前导加号 / 超 u64 / 零 / 极小浮点）——夹具无此形态，按 §18.4 的拒绝面人工构造'
# 深度一致性是识别阶段的决定性证据（JPA-07-004 §6.1 结构证据）：「同一文件里深度忽深忽浅」
# 与「所有行同深」走不同判定分支，所以既给了单条超长栈也给了多条深栈混排。
awk 'BEGIN { for (i = 0; i < 1200; i++) printf "f%d;", i; printf "leaf 7\n" }' | put parse_profile 09-one-line-1200-frames.collapsed '一条 1201 帧的单行栈（约 6 KB）：帧链累加与深度记账的帧数上界形态'
head -c "$MAX_LEN" <(awk 'BEGIN { for (i = 0; i < 900; i++) { for (j = 0; j < 12; j++) printf "com.acme.pkg.Class%d.method%d;", j, i; printf "leaf %d\n", i } }') | put parse_profile 10-many-deep-lines-64k.collapsed '900 条 13 帧、帧名各约 26 字符的多行深栈取前 65536 字节（最后一行落在半截帧名上）：多行 + 长名 + 尾部截断三件事叠在一起'
head -c "$MAX_LEN" <(awk 'BEGIN { printf "main;"; for (i = 0; i < 9000; i++) printf "frame.number.under.test%d;", i; printf "tail 1\n" }') | put parse_profile 11-huge-single-line-64k.collapsed '一条无换行的超长栈取前 65536 字节：行缓冲必须吞得下「整份输入就是一行且不完结」'
head -c 40 "$PROF_CPU" | put parse_profile 12-truncated-mid-line.collapsed 'GD-P12 前 40 字节且不落行界：最后一条栈的帧链与权重列都被截半'
head -c 4096 "$JFR_REAL" | put parse_profile 13-non-utf8-bytes.collapsed 'GD-001 JFR 头 4096 字节当 collapsed 喂：非法 UTF-8 + 裸控制字符 + 无分号无权重'
awk '{print $0 "\r"}' "$PROF_CPU" | put parse_profile 14-crlf.collapsed 'GD-P12 全文改 CRLF 行尾：权重列尾部的 \r（用 awk 而不是 sed，BSD sed 不展开 \r）'
{ head -c 400 "$PROF_CPU"; printf 'main\t;sub\t;leaf\t9\n'; tail -c 300 "$PROF_WALL"; } | put parse_profile 15-tab-separated-columns.collapsed 'GD-P12 前 400 字节 + 一行制表符分隔的栈 + GD-P13 末 300 字节：列间空白不是单格的形态'
{ printf '\xef\xbb\xbf'; cat "$PROF_WALL"; } | put parse_profile 16-utf8-bom-led.collapsed 'UTF-8 BOM（EF BB BF）紧接 GD-P13 全文：首帧名带前缀三字节'
{ printf 'main;\xc3\xa9;caf\xc3\xa9 4\n'; printf 'main;\xe9;bad 2\n'; printf 'main;\xff\xfe;worse 1\n'; } | put parse_profile 17-multibyte-and-illegal.collapsed '三行帧名：合法 é（C3 A9）/ 孤立续字节 E9（非法 UTF-8）/ FF FE（非法起始字节）——字符边界与 lossy 转换分支'
awk 'BEGIN { for (i = 0; i < 60; i++) print "plain prose line without separators " i; print "main;a;leaf 3" }' | put parse_profile 18-no-structure-only-last-line.collapsed '60 行不含分号与权重的普通文本 + 末尾一条合法栈：考验「结构证据不足即不认领」与逐行记账'
{ cat "$PROF_CPU"; cat "$PROF_CPU"; } | put parse_profile 19-gdp12-repeated-twice.collapsed 'GD-P12 全文重复两次（同权重同帧名各两遍）：栈去重与计数累加路径'
{ sed 's/ [0-9]*$/ /' "$PROF_CPU"; printf 'main;z 1\n'; } | put parse_profile 20-empty-weight-column.collapsed 'GD-P12 每行权重列被剥成「帧链 + 单个空格」再补一条正常行：尾列存在但为空'
awk 'BEGIN { print ";;;;;;;; 5"; print "  ;;  a  ;; 3"; print "\t\t\t9"; print "main; ; ;leaf 2" }' | put parse_profile 21-blank-segments.collapsed '空帧链（全是分号）/ 段内全是空格 / 裸制表符数字 / 中间段是单空格：段切分的零宽形态'

# ───────────────────────────── parse_hprof ───────────────────────────
# P5 计划 §7.3 第 5 目标：HPROF 是二进制格式，损坏/截断/畸形是最高价值面。
# 种子来源三类：
#   1) tests/fixtures/hprof/synthetic/ 的 12 份 POC-04 合成件与畸形件（真值内生、
#      identifier size 双臂、八类 malformed-*）；
#   2) tests/fixtures/hprof/GD-P10*/raw/ 的真实 dump 取头部 64 KiB（原文件 10~17 MB
#      会被 libFuzzer 按 -max_len 丢弃，因此只喂 header + 首批 LOAD_CLASS / UTF8）；
#   3) 少数边界（魔数后 NUL 缺失 / identifier size = 0/16 / 只有 header 无记录 /
#      heap 段夹带非堆记录）在夹具里没有对应件，按 JPA-03-007 §3.2 的拒绝面
#      手工构造，与 parse_profile 的 08/17/21 同族做法。
HPROF_SYN="$FIX/hprof/synthetic"
HPROF_GD="$FIX/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof"
HPROF_GD8="$FIX/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk8-default.hprof"
need "$HPROF_SYN/synthetic-h0-id4.hprof"
need "$HPROF_SYN/synthetic-h0-id8.hprof"
need "$HPROF_GD"
# 双臂合成件（4 字节 & 8 字节 identifier 各一份，覆盖 POC-04 §6.1）
cat "$HPROF_SYN/synthetic-h0-id4.hprof" | put parse_hprof 00-synthetic-id4.hprof 'POC-04 合成件 id4：identifier_size=4，链/树/多父/环/大数组/多 Root 六构造'
cat "$HPROF_SYN/synthetic-h0-id8.hprof" | put parse_hprof 01-synthetic-id8.hprof 'POC-04 合成件 id8：同图 identifier_size=8 臂'
# 八份 malformed-*（每份都对应 POC-04 §7.4 一项关键实验）
cat "$HPROF_SYN/malformed-incomplete-record.hprof" | put parse_hprof 02-malformed-incomplete-record.hprof '§7.4-1 不完整记录：record length > 实际字节'
cat "$HPROF_SYN/malformed-truncated.hprof" | put parse_hprof 03-malformed-truncated.hprof '§7.4-2 堆段中间截断'
cat "$HPROF_SYN/malformed-unknown-record.hprof" | put parse_hprof 04-malformed-unknown-record.hprof '§7.4-3 未定义顶层 tag'
cat "$HPROF_SYN/malformed-unknown-subrecord.hprof" | put parse_hprof 05-malformed-unknown-subrecord.hprof '§7.4-4 未定义 heap 子记录 tag'
cat "$HPROF_SYN/malformed-huge-array.hprof" | put parse_hprof 06-malformed-huge-array.hprof '§7.4-5 超大数组：声明元素 > 段内剩余'
cat "$HPROF_SYN/malformed-missing-utf8.hprof" | put parse_hprof 07-malformed-missing-utf8.hprof '§7.4-6 引用了不存在的 UTF8'
cat "$HPROF_SYN/malformed-no-class-dump.hprof" | put parse_hprof 08-malformed-no-class-dump.hprof '§7.4-7 引用了无 CLASS_DUMP'
cat "$HPROF_SYN/malformed-null-root.hprof" | put parse_hprof 09-malformed-null-root.hprof '§7.4-8 GC Root 指向 objId=0'
cat "$HPROF_SYN/malformed-identifier-size.hprof" | put parse_hprof 10-malformed-identifier-size.hprof '§7.4-9 identifier_size ∉ {4,8}'
cat "$HPROF_SYN/malformed-duplicate-records.hprof" | put parse_hprof 11-malformed-duplicate.hprof '§7.4-10 中断恢复：重复 objId 的 CLASS_DUMP'
# 真实 dump 头部（覆盖 header + 首批记录，尾部 heap 段留待 fuzz 自己扩展）
head -c "$MAX_LEN" "$HPROF_GD" | put parse_hprof 12-gd-p10-jdk21-head.hprof 'GD-P10 jdk21-all 头 64 KiB（原 17 MB，只喂 header + 首批 UTF8/LOAD_CLASS）'
head -c "$MAX_LEN" "$HPROF_GD8" | put parse_hprof 13-gd-p10-jdk8-head.hprof 'GD-P10 jdk8-default 头 64 KiB'
# 人工构造的边界（夹具里没有对应形态）
printf 'JAVA PROFILE 1.0.2\x00\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x00' | put parse_hprof 14-header-only.hprof '只有 30 字节 header 无任何记录：magic + idsize=8 + timestamp + record count=0'
printf 'JAVA PROFILE 1.0.2\x00\x00\x00\x00\x04' | put parse_hprof 15-magic-id4-truncated.hprof '魔数后 identifier_size=4 但整文件终止（validate 分支）'
printf 'JAVA PROFILE 1.0.9\x00\x00\x00\x00\x08' | put parse_hprof 16-bad-magic-version.hprof '魔数版本号 1.0.9（未定义）'
printf 'NOT AN HPROF FILE\x00\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x00' | put parse_hprof 17-not-hprof-bytes.hprof '完全非 HPROF 的 ASCII（detect 拒绝面）'
printf 'JAVA PROFILE 1.0.2\x00\x00\x00\x00\x10\x00\x00\x00\x00\x00\x00\x00\x00' | put parse_hprof 18-idsize-16.hprof 'identifier_size=16（不合法，只能落 Unsupported）'
{ printf 'JAVA PROFILE 1.0.2\x00\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x00'; printf '\x01\x00\x00\x00\x00\x00\x00\xff\xff'; head -c 4096 "$HPROF_GD" | tail -c +31; } | put parse_hprof 19-huge-length-record.hprof 'header + 一条 UTF8 声明 length=0xFFFFFFFF + 截断字节（走 §3.4 校验拒绝分支）'

# 同一目标内不允许出现逐字节相同的种子：libFuzzer 会把它们去重，但报告里写“18 个种子”
# 而其中一个只是另一个的副本，就是虚增覆盖度（上面 13 条就是这么碰出来的）。
# ───────────────────────────── parse_otel ─────────────────────────────
# P6 计划 §Stage 3 第 6 目标（WP-P6-009）。被测面有两段，缺一不可：
# · 识别面——OTLP **无魔数**，`detector::probe` 只靠内容证据（键形状 + 必需标识
#   回读双门槛），因此必须把「别的格式的头」也喂进来，才能压到误标风险（R-58，
#   与 §16.4 的跨检测器反例同源）；
# · 解码面——本仓库第一段手写 protobuf wire reader（O3 裁定不引 prost / 不产
#   build.rs ⇒ D-93），varint 终止、length 上限 16 MiB、嵌套深度 64、非法 wire
#   type 6/7 四类护栏全在自己身上，是 fuzz 唯一能系统性压到的一段（R-59 兜底）。
OTLP_JSON="$FIX/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json"
OTLP_PB="$FIX/trace/GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb"
OTLP_NUM="$FIX/trace/GD-P28-jdk21-otlp-json-numeric-enum/raw/otlp-trace-numeric.json"
OTLP_UNK="$FIX/trace/GD-P29-jdk21-otlp-pb-unknown-fields/raw/otlp-trace-unknown.pb"
OTLP_NEG="$FIX/trace/GD-P27-otlp-negative-samples/raw/otlp-negative.json"
OTLP_SYN="$FIX/trace/GD-P20-synthetic-otlp-spans.json"
need "$OTLP_JSON"; need "$OTLP_PB"; need "$OTLP_NUM"; need "$OTLP_UNK"
need "$OTLP_NEG"; need "$OTLP_SYN"

: | put parse_otel 00-empty.otlp '最短输入：0 字节（与 parse_jfr 00 同形，各目标语料独立）'
printf '{}' | put parse_otel 01-json-empty-object.otlp 'proto3 JSON 允许全键省略：无 resourceSpans 键必须判「不是 Trace 文档」而不是「零条 Span」'
printf '{"resourceSpans":[]}' | put parse_otel 02-json-empty-array.otlp '键在但零个文档：归一层 NoSpans，不得伪造一条'
printf '{"resourceSpans":[{"scopeSpans":[{}]}]}' | put parse_otel 03-json-empty-scope.otlp '容器齐、Span 缺席：逐层 Option/长度前缀的边界'
printf '{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAA","spanId":"BB","name":""}]}]}]}' | put parse_otel 04-json-bad-ids.otlp '标识长度全非法 + 空名：GD-P27 的最小化版本，逐条拒收而非整份失败'
printf '{"resourceSpans":null,"scopeSpans":{"x":1}}' | put parse_otel 05-json-wrong-types.otlp '数组写成 null / 对象：宽松臂必须按类型判定而不是当字符串走'
printf '{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"zzzz","spanId":"!!!","kind":99,"startTimeUnixNano":"-1","endTimeUnixNano":"99999999999999999999"}]}]}]}' | put parse_otel 06-json-out-of-range.otlp 'kind 越界 + 64 位整数字符串为负 / 超 u64：数字转换的边界（夹具里不存在）'
head -c 4096 "$OTLP_JSON" | put parse_otel 07-gd-p25-head-4k.otlp 'GD-P25 前 4096 字节：截在半条 Span 上的短输入'
head -c "$MAX_LEN" "$OTLP_JSON" | put parse_otel 08-gd-p25-head-64k.otlp 'GD-P25 前 65536 字节（原 146866，尾部落在数组中间 → 截断 JSON 的整份回退分支）'
head -c "$MAX_LEN" "$OTLP_NUM" | put parse_otel 09-gd-p28-head-64k.otlp 'GD-P28 枚举写整数、64 位整数写字符串的臂（与 08 同一批 Span，压枚举双接受）'
cat "$OTLP_NEG" | put parse_otel 10-gd-p27-negative.otlp 'GD-P27 负样本全件（288 字节）：非法 base64 / 长度不符 id / kind=99 三例逐条拒收'
head -c "$MAX_LEN" "$OTLP_PB" | put parse_otel 11-gd-p26-pb-full.otlp 'GD-P26 真件 OTLP/Protobuf 全件（44812 字节 < 64 KiB，不必切片）'
head -c 22406 "$OTLP_PB" | put parse_otel 12-pb-truncated-half.otlp 'golden malformed_input_behaviors「截断尾字节」= 前一半（期望 Err(unexpected eof at 0)）'
head -c 11203 "$OTLP_PB" | put parse_otel 13-pb-truncated-quarter.otlp '四分之一处截断：换一个 length 落点，避免只测同一个头'
head -c "$MAX_LEN" "$OTLP_UNK" | put parse_otel 14-gd-p29-unknown-full.otlp 'GD-P29 全件（50578 字节，注入 722 个未知字段）：未知字段保留路径'
printf '\x0a\xff\xff\xff\x7f\x01' | put parse_otel 15-pb-length-overflow.otlp 'golden「length 越界」：声明 268435455 > MAX_LEN（期望 Err(length 268435455 exceeds limit 16777216 at 5)）'
printf '\x0e\x01' | put parse_otel 16-pb-wiretype6.otlp 'golden「非法 wire type 6」：期望 Err(malformed varint at 1)'
printf '\x00' | put parse_otel 17-pb-zero-tag.otlp 'golden「零长度 tag」：字段号 0 非法，期望 Err(malformed varint at 0)'
{ printf '\x28'; printf '\xff%.0s' $(seq 11); printf '\x01'; } | put parse_otel 18-pb-varint-11b.otlp 'varint 超过 10 字节（第 11 个续位）：本仓库没有现成形态，按规则构造'
{ printf '\x0a\x90\x87\x04'; head -c 8 "$OTLP_PB"; } | put parse_otel 19-pb-length-beyond-end.otlp '声明 length=100000 而正文只有 8 字节：越界读护栏（不预分配 100000）'
python3 -c 'import sys
def v(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | 0x80 if n else b)
        if not n:
            return bytes(out)
def ld(field, body):
    return v((field << 3) | 2) + v(len(body)) + body
# AnyValue.array_value = 5 -> ArrayValue.values = 1 -> AnyValue：本 crate 唯一
# 一处解码深度随输入增长的递归（messages::read_any_value 的 ARRAY 分支）
value = ld(1, b"x")               # AnyValue.string_value = 1
for _ in range(200):
    value = ld(5, ld(1, value))
kv = ld(1, b"k") + ld(2, value)   # KeyValue.key = 1 / value = 2
rs = ld(1, ld(1, kv))             # Resource.attributes = 1 / ResourceSpans.resource = 1
sys.stdout.buffer.write(ld(1, rs))' | put parse_otel 20-pb-anyvalue-depth-200.otlp '201 层 ArrayValue 自递归（远超 MAX_DEPTH=64）：唯一真能触到深度护栏的形态——通用 field-1 套娃会被消息层当成不透明 body 吞掉，压不到 read_any_value 的递归'
python3 -c 'import sys
def v(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | 0x80 if n else b)
        if not n:
            return bytes(out)
def ld(field, body):
    return v((field << 3) | 2) + v(len(body)) + body
# AnyValue.array_value = 5 -> ArrayValue.values = 1 -> AnyValue：本 crate 唯一
# 一处解码深度随输入增长的递归（messages::read_any_value 的 ARRAY 分支）
value = ld(1, b"x")               # AnyValue.string_value = 1
for _ in range(20):
    value = ld(5, ld(1, value))
kv = ld(1, b"k") + ld(2, value)   # KeyValue.key = 1 / value = 2
rs = ld(1, ld(1, kv))             # Resource.attributes = 1 / ResourceSpans.resource = 1
sys.stdout.buffer.write(ld(1, rs))' | put parse_otel 21-pb-anyvalue-depth-20.otlp '20 层 ArrayValue（护栏内侧）：规范内合法深属性必须完整解出。与 20 对照才证明 64 不是随手写的——只测超限会让护栏被调成 1 也照样绿'
python3 -c 'import sys
body = b"\x00"
for _ in range(260):
    ln = len(body)
    head = bytes([ln]) if ln < 128 else bytes([ln & 0x7F | 0x80, ln >> 7])
    body = b"\x0a" + head + body
sys.stdout.buffer.write(body)' | put parse_otel 26-pb-generic-nesting-261.otlp '261 层 field-1 套娃（不合 OTLP schema，但 length 前缀自洽）：压 wire reader 的逐层 take/EOF 与消息层「超深字节当不透明 body」分支——它不触深度护栏，触护栏的是 20'
head -c 4096 "$OTLP_SYN" | put parse_otel 22-gd-p20-synthetic.otlp 'GD-P20 合成件（hex 风格 id，与真件的 base64 / bytes 三种风格并存）'
head -c 4096 "$HPROF_GD" | put parse_otel 23-foreign-hprof-head.otlp 'HPROF 真件头喂给 OTLP：误识别面（§16.4 禁令「宁可判不识别也不误标」）'
head -c 4096 "$JFR_REAL" | put parse_otel 24-foreign-jfr-head.otlp 'JFR 二进制头喂给 OTLP：同上，压「不误标成 JFR」的一侧'
head -c 4096 "$TD_S07L" | put parse_otel 25-foreign-threaddump.otlp 'jstack -l 文本喂给 OTLP：文本载体的歧义面（与 parse_thread_dump 的 26/27 反例互为一对）'

# ────────────────────────── parse_bridge_frame ──────────────────────
# 被测面是 `jpa-collector-core::protocol`（P7 计划 §Stage 3）：桥是另一个 JVM 进程，
# 它的 stdout 对我们而言与网络输入同级，而四个 collector（JMX/Attach/JFR/OTel）
# 共用这一份解码——一个越界就是四个采集器同时中。
#
# 真件本轮不存在：`JmxBridge.java` 到 Stage 4 才落，所以种子只能按
# `JPA-03-002 §15.5` 的消息示例 + `JPA-03-004 §5.5` 的八字段清单构造，与 POC-05 的
# hc-* collapsed 变体同族做法（每条种子在下面写明字段依据，不是随手编的）。
#
# 必须在此披露：七道护栏里有两道在 64 KiB 种子预算内不可达，故不 seeding、
# 只由单测钉住（不写清就会被读成「语料已覆盖七道护栏」）：
#   · MAX_NODES = 200_000——撞上它最少要 ~400 KB 字节，`put()` 会直接判失败；
#   · MAX_FRAME_BYTES = 4 MiB——撞上它最少要 4 MiB，同上。
# 对应单测在 `crates/collector-core/src/protocol.rs` 的节点上限与单行上限用例。
: | put parse_bridge_frame 00-empty.json '0 字节：最短输入，decode_line 必须报 EmptyLine 而不是 panic'
printf '{"protocol_version":"1.0","request_id":"req-001","operation":"read_attributes","payload":{}}' | put parse_bridge_frame 01-request-minimal.json '请求行最小合法形态（§15.5）：只有 protocol_version/request_id/operation/payload 四项，target/options 按 serde(default) 缺省'
printf '{"request_id":"req-001","target_identity":{"pid":12345,"jvm_instance_id":"jvm-1","identity_verified":true},"operation":"read_attributes","success":true,"result":{"HeapMemoryUsage":{"used":1024}},"duration":{"value":1500,"unit":"MILLISECOND"},"partial":{"collected":2,"missing":1,"reason":"pool gone"},"protocol_version":"1.0"}' | put parse_bridge_frame 02-response-ok.json '响应行八字段全在位（§5.5 + §15.5），与 protocol.rs 的往返单测同一行，逐字节一致 ⇒ 门禁语料与单测钉的是同一个形状'
printf '{"request_id":"req-002","success":false,"error_code":"TARGET_NOT_FOUND","error_message":"pid 99999 已退出","duration":{"value":3,"unit":"MILLISECOND"},"protocol_version":"1.0"}' | put parse_bridge_frame 03-response-error.json '失败响应同时带码与消息（is_actionable_failure 的正例）'
printf '{"protocol_version":"1.0","seq":7,"uptime_ms":12034,"bridge_pid":54321}' | put parse_bridge_frame 04-heartbeat.json '心跳行（§15.6 第 7 条限运行时长的载体）'
awk 'BEGIN{printf "{\"request_id\":\"r\",\"success\":true,\"protocol_version\":\"1.0\""; for(i=0;i<300;i++) printf ",\"u%d\":%d", i, i; printf "}"}' | put parse_bridge_frame 05-unknown-fields-300.json '300 个未知字段 > MAX_UNKNOWN_FIELDS=256：超限必须整帧判错而不是静默丢弃'
awk 'BEGIN{printf "{\"request_id\":\"r\",\"success\":true,\"protocol_version\":\"1.0\""; for(i=0;i<200;i++) printf ",\"u%d\":%d", i, i; printf "}"}' | put parse_bridge_frame 06-unknown-fields-200.json '200 个未知字段（护栏内侧）：与 05 成对——只测超限会让上限被调成 1 也照样绿'
awk 'BEGIN{printf "{\"protocol_version\":\"1.0\",\"request_id\":\"r\",\"operation\":\"o\",\"payload\":["; for(i=0;i<100;i++) printf "["; for(i=0;i<100;i++) printf "]"; printf "]}"}' | put parse_bridge_frame 07-depth-100.json '嵌套 100 层 > MAX_DEPTH=64：超深栈是递归下降解码器的首要崩溃面'
awk 'BEGIN{printf "{\"protocol_version\":\"1.0\",\"request_id\":\"r\",\"operation\":\"o\",\"payload\":["; for(i=0;i<40;i++) printf "["; for(i=0;i<40;i++) printf "]"; printf "]}"}' | put parse_bridge_frame 08-depth-40.json '嵌套 40 层（护栏内侧）：合法深载荷必须完整解出，与 07 成对'
printf '{"request_id":"r","success":true,"protocol_version":"1.0","duration":{"value":1234567890123456789012345,"unit":"MILLISECOND"}}' | put parse_bridge_frame 09-int-digits-25.json '数字字面量 25 位 > MAX_INTEGER_DIGITS=20：不拦会被 serde_json 回绕成一个看似真实的负耗时'
printf '{"request_id":"r","success":true,"protocol_version":"1.0","duration":{"value":1234567890123456789,"unit":"MILLISECOND"}}' | put parse_bridge_frame 10-int-digits-19.json '数字字面量 19 位（护栏内侧）：与 09 成对'
printf '{"request_id":"r","success":tru' | put parse_bridge_frame 11-truncated-mid-line.json '半行截断（无换行结尾）：读到一半桥就退了，finish() 必须报截断而不交付半个帧'
printf '{"protocol_version":"1.0","seq":1,"uptime_ms":1}\r\n' | put parse_bridge_frame 12-crlf-line.json 'CRLF 行尾：Windows 侧桥的 stdout（strip_cr 分支）'
printf '{"protocol_version":"1.0","request_id":"r","operation":"\\xff\\xfe","payload":{}}' | put parse_bridge_frame 13-bad-utf8.json '非法 UTF-8 续字节直接入文本：有损转换会把「非法」读成「合法但错」'
printf '{"protocol_version":"1.0","request_id":"a","operation":"o1","payload":{}}\nnot json at all\n{"protocol_version":"1.0","seq":2,"uptime_ms":2}\n' | put parse_bridge_frame 14-three-lines.json '一个 chunk 里三行且中间那行非法：成帧流必须逐行定成败，一行坏不得连坐丢后一行'
head -c 4096 "$JFR_REAL" | put parse_bridge_frame 15-foreign-jfr-head.json 'JFR 二进制头当帧喂：误识别面（宁可判不识别也不误标）'
head -c 4096 "$OTLP_PB" | put parse_bridge_frame 16-foreign-otel-head.json 'OTLP protobuf 二进制当帧喂：同上，与 parse_otel 的 24-foreign-jfr 互为一对'
printf '{}' | put parse_bridge_frame 17-empty-object.json '空对象：三形态判别都命中失败，必须报错而非当默认值'
printf 'null' | put parse_bridge_frame 18-null-frame.json '裸 null'
printf '[1,2,3]' | put parse_bridge_frame 19-array-frame.json '裸数组：顶层非对象'
printf '"just a string"' | put parse_bridge_frame 20-string-frame.json '裸字符串：顶层非对象'
printf -- '-0' | put parse_bridge_frame 21-number-frame.json '裸数字 -0：最短的合法 JSON 但不是帧'
printf '{"request_id":"r","success":true,"duration":1500000,"protocol_version":"1.0"}' | put parse_bridge_frame 22-bare-int-duration.json 'duration 写成裸整数：§5.5 未定类型，本实现只接对象，裸整数整帧判错而不是静默丢字段'
printf '{"request_id":"r","success":false,"partial":{"collected":0,"missing":0},"protocol_version":"1.0"}' | put parse_bridge_frame 23-contradictory-partial.json 'success=false 却带 partial（is_contradictory 正例）+ collected=0 的全缺 partial（is_consistent 反例）'
printf '{"protocol_version":"1.0","request_id":"r\\ud800","operation":"o","payload":{}}' | put parse_bridge_frame 24-lone-surrogate-escape.json '孤立高代理项转义 \\ud800：合法 JSON 文本但不是合法 UTF-8 字符串'
awk 'BEGIN{printf "{\"protocol_version\":\"1.0\",\"request_id\":\"r\",\"operation\":\"o\",\"payload\":{\"blob\":\""; for(i=0;i<65000;i++) printf "a"; printf "\"}}"}' | put parse_bridge_frame 25-near-max-len-64k.json '单行 65 KB 无换行：在 MAX_FRAME_BYTES 内侧但正好压在 -max_len=65536 边界，验证入库种子本身不被 libFuzzer 丢弃'

# ────────────────────────── detect_anomaly ────────────────────────────
# 第八目标（入口文档 **D-264**）：被测面是「反序列化 + 统计核」而不是解析层，
# 所以种子只有两类来源：(a) POC-17 真机采集的 GC log 派生序列（真值）、
# (b) 按 crate 自己的 FIELD_NAMES 清单构造的形状（与 P7 的 bridge 种子同法）。
# 第二类的必要性写在目标文件模块头：纯随机字节几乎不成 JSON，没有构造种子则
# 统计核一条也跑不到。
#
# **wire 形状不是猜的**：`Timestamp` / `Presence` / `ObservationWindow` 的键名与大写标签
# 逐个取自本 crate 的 serde 实测输出，且由
# `crates/analysis-anomaly/tests/fuzz_seeds.rs::wp_p8_012_json_seeds_are_readable_by_the_declared_types`
# 每条断言「至少四个可解型之一接得住」。理由：门禁的 `20-fuzz-smoke` 只断言「目录存在 +
# 跑完不崩」，一条拼错键名的种子照样给绿灯——那是 **PD-10** 族在 fuzz 侧的同形失守。
P17="poc/poc-17-diagnosis/fixtures"
need "$P17/S03/gc.log"
need "$P17/S07/gc.log"
UUID='018f3c2a-7b64-7c11-9d22-5f0a1b2c3d4e'

# `Timestamp` 的 wire 形状（毫秒 → 纳秒归一化，时钟域 host:wall-clock）。
# `normalized_value` 必须走算术而不是拼字符串：`"0" + "000000"` = `000000` 是**带前导零的
# 数字字面量**，不是合法 JSON——本函数的第一版就是这么写的，五条种子全部解不出来。
# 这条护栏由 `crates/analysis-anomaly/tests/fuzz_seeds.rs` 兜住（见本文件头注释）。
ts() { printf '{"raw_value":%s,"raw_unit":"MILLISECOND","clock_domain":"host:wall-clock","normalized_value":%s,"time_scale":"UNIX_TIME","precision":{"value":1000000,"unit":"NANOSECOND"},"uncertainty":{"value":1000000,"unit":"NANOSECOND"},"provenance":null}' "$1" "$(( $1 * 1000000 ))"; }
win() { printf '{"start":%s,"end":%s,"boundaries":"CLOSED_CLOSED","alignment_reference":null}' "$(ts "$1")" "$(ts "$2")"; }

# 从真机 GC log 取前 N 个 Pause 时长构成一条 MetricSeries（JFR 之外的第二取证面）。
gc_series() { # gc_series <gc.log> <uuid> <limit> <name> <provenance>
  python3 - "$1" "$2" "$3" <<'PY' | put detect_anomaly "$4" "$5"
import json, re, sys
path, uuid, limit = sys.argv[1], sys.argv[2], int(sys.argv[3])
# 只取带总时长的行（形如 `GC(0) Pause Young (Normal) (…) 24M->3M(256M) 2.505ms`）：
# gc,start 那行没有时长，把它当观测点就是把「尚未发生」读成 0（§24.10 第 6 条）。
line = re.compile(r'^\[([^\]]+)\]\[([0-9.]+)s\]\[info\]\[gc\s*\]\s+GC\((\d+)\).*?([0-9.]+)ms\s*$')
points = []
with open(path, encoding='utf-8', errors='replace') as handle:
    for raw in handle:
        hit = line.match(raw.rstrip('\n'))
        if not hit:
            continue
        points.append({
            'collected_at': round(float(hit.group(2)) * 1000.0),
            'value': float(hit.group(4)),
        })
        if len(points) >= limit:
            break
assert points, 'GC log 里一条 Pause 时长都没抽到，夹具形状变了'
# 只有 1~2 个点的“真值序列”进不了统计核（min_samples=12），拿它与不拿一样：
# 这里硬下限 8，否则语料会默默退化成单点序列而门禁照绿。
assert len(points) >= 8, f'只抽到 {len(points)} 个 Pause，不够构成一条序列'


def stamp(ms):
    return {
        'raw_value': ms, 'raw_unit': 'MILLISECOND', 'clock_domain': 'host:wall-clock',
        'normalized_value': ms * 1_000_000, 'time_scale': 'UNIX_TIME',
        'precision': {'value': 1_000_000, 'unit': 'NANOSECOND'},
        'uncertainty': {'value': 1_000_000, 'unit': 'NANOSECOND'}, 'provenance': None,
    }


first, last = points[0]['collected_at'], points[-1]['collected_at']
json.dump({
    'metric': uuid,
    'target': {'entity_type': 'JVM_INSTANCE', 'entity_id': 'jvm-fuzz', 'scope': None},
    'unit': 'MILLIS',
    'points': points,
    'window': {'start': stamp(first), 'end': stamp(last),
               'boundaries': 'CLOSED_CLOSED', 'alignment_reference': None},
    'coverage': {'got': len(points), 'want': len(points)},
}, sys.stdout, separators=(',', ':'))
PY
}
gc_series "$P17/S03/gc.log" 018f3c2a-7b64-7001-9d22-5f0a1b2c3d4e 48 \
  01-series-real-gc-pauses-s03.json \
  'POC-17 真机采集（Temurin 21.0.13.1 aarch64，S03 retainObjects）的 gc.log 前 48 个 Pause 时长；本目标唯一一类真值序列'
gc_series "$P17/S07/gc.log" 018f3c2a-7b64-7002-9d22-5f0a1b2c3d4e 128 \
  02-series-real-gc-pauses-s07.json \
  '同上但取 S07（inflateCallCost）臂的前 128 个 Pause，与 01 配成一对长度/跳度形状不同的真实列；S07 的真值故障不是 GC，这里只取它的时间序列形状（fuzz 语料不做真值对账，不跨 R-77 的标定/留出线）；原打算取 S11（混合故障），但它的 gc.log 只有 1 次 Pause 凑不出序列，已换成 S07'

printf '{"metric":"%s","target":{"entity_type":"JVM_INSTANCE","entity_id":"jvm-1","scope":null},"unit":"MILLIS","points":[{"collected_at":0,"value":1e400},{"collected_at":1,"value":2.0}],"window":%s,"coverage":{"got":1,"want":2}}' "$UUID" "$(win 0 1)" | put detect_anomaly 03-series-overflow-to-inf.json '值写成 1e400：实测 serde_json 直接判错而不是折成 +inf（§5.4 非有限值拒收在读侧的第一道）。正因如此，NaN/Inf 只能从合成位模式臂（21 号种子）抵达统计核——这条事实就是「为什么必须有合成臂」的证据。'
printf '{"metric":"%s","target":{"entity_type":"JVM_INSTANCE","entity_id":"jvm-1","scope":null},"unit":"MILLIS","points":[{"collected_at":0,"value":NaN}],"window":%s,"coverage":{"got":1,"want":1}}' "$UUID" "$(win 0 0)" | put detect_anomaly 04-series-nan-literal.json '裸 NaN 字面量：不是合法 JSON，必须解失败而不是当成 0.0（条件 1）'
printf '{"metric":"%s","target":{"entity_type":"JVM_INSTANCE","entity_id":"jvm-1","scope":null},"unit":"RATIO","points":[{"collected_at":9,"value":0.1},{"collected_at":3,"value":0.2},{"collected_at":6,"value":0.3}],"window":%s,"coverage":{"got":3,"want":3}}' "$UUID" "$(win 3 9)" | put detect_anomaly 05-series-unsorted-points.json '时间乱序点：§13 窗口计算依赖有序，validate() 必须判错而不是静默排序（解得开但跑不动的一条）'
printf '{"metric":"%s","target":{"entity_type":"JVM_INSTANCE","entity_id":"jvm-1","scope":null},"unit":"COUNT","points":[],"window":%s,"coverage":{"got":0,"want":0}}' "$UUID" "$(win 0 0)" | put detect_anomaly 06-series-empty-points.json '空序列 + want=0：§21.1 的分母为 0 必须安全（条件 4）'
printf '{"metric":"%s","target":{"entity_type":"JVM_INSTANCE","entity_id":"jvm-1","scope":null},"unit":"MICROSECOND","points":[{"collected_at":0,"value":1.0}],"window":%s,"coverage":{"got":1,"want":1}}' "$UUID" "$(win 0 0)" | put detect_anomaly 07-series-foreign-unit-tag.json '本实现没有的单位标签 MICROSECOND：旧库/别的版本写来的行（条件 1），不得回绕成首个 variant'
printf '{"metric":"%s","unknown_column":1,"target":{"entity_type":"JVM_INSTANCE","entity_id":"jvm-1","scope":null},"unit":"BYTES","points":[{"collected_at":0,"value":7.0}],"window":%s,"coverage":{"got":1,"want":1}}' "$UUID" "$(win 0 0)" | put detect_anomaly 08-series-extra-field.json '多一个陌生字段：字段改名后旧行的形状（可读不可误，不新建第二套事实）'

printf '{"cpu_utilization":{"ABSENT":"NOT_REQUESTED"},"heap_used_ratio":{"ABSENT":"CAPABILITY_MISSING"},"heap_valley_rise_bytes_per_second":{"ABSENT":"UNSUPPORTED_VERSION"},"gc_time_ratio":{"ABSENT":"KNOWN_EMPTY"},"gc_per_minute":{"ABSENT":"UNRECORDED"},"thread_count":{"ABSENT":"NOT_REQUESTED"},"blocked_ratio":{"ABSENT":"CAPABILITY_MISSING"},"safepoint_max_ms":{"ABSENT":"NOT_REQUESTED"},"top_method_share":{"ABSENT":"NOT_REQUESTED"},"p99_latency_ms":{"ABSENT":"NOT_REQUESTED"},"downstream_share":{"ABSENT":"NOT_REQUESTED"}}' | put detect_anomaly 09-signals-all-absent.json '11 槽全 ABSENT 且五种原因各出现一次：「完全未采」必须让每个域给 not_evaluated 而不是「全部正常」（§21.4）'
printf '{"cpu_utilization":{"MEASURED":0.0},"heap_used_ratio":{"MEASURED":1.0},"heap_valley_rise_bytes_per_second":{"MEASURED":-0.0},"gc_time_ratio":{"MEASURED":0.0},"gc_per_minute":{"MEASURED":0},"thread_count":{"MEASURED":1.0},"blocked_ratio":{"MEASURED":0.0},"safepoint_max_ms":{"MEASURED":0.0},"top_method_share":{"MEASURED":0.0},"p99_latency_ms":{"MEASURED":0.0},"downstream_share":{"MEASURED":0.0}}' | put detect_anomaly 10-signals-all-zero-measured.json '全 0 但都是 MEASURED：0 是合法观测值（健康）与「没采到」的分界，此处只能判「不越阈」而不能判「未采集」'
printf '{"cpu_utilization":{"MEASURED":1e308},"heap_used_ratio":{"MEASURED":-1e308},"heap_valley_rise_bytes_per_second":{"MEASURED":1.7976931348623157e308},"gc_time_ratio":{"MEASURED":-1.7976931348623157e308},"gc_per_minute":{"MEASURED":4294967295},"thread_count":{"MEASURED":-0.0},"blocked_ratio":{"MEASURED":1e-320},"safepoint_max_ms":{"MEASURED":5e-324},"top_method_share":{"MEASURED":1e308},"p99_latency_ms":{"MEASURED":-1e308},"downstream_share":{"MEASURED":0.0}}' | put detect_anomaly 11-signals-extremes.json '有限极值（最大可表示值 / 次正规 / -0.0 / u32 上界计数）：阈值比较与千分比反推不得溢成 inf 后默默不报（条件 2/3）。故意不写 1e400——serde_json 对溢出字面量直接判错（见 03 号种子），带上它整条种子就进不了信号臂。'
printf '{"cpu_utilization":{"MEASURED":0.4},"heap_used_ratio":{"GONE":"NOT_REQUESTED"}}' | put detect_anomaly 12-signals-unknown-presence-tag.json 'Presence 的陌生标签 GONE：外部标签枚举遇到未记录值必须报错（条件 1），不得当成 MEASURED(null)'

printf '{"gc_time_ratio_permille":0,"gc_per_minute":0,"top_method_share_permille":0,"blocked_ratio_permille":0,"downstream_share_permille":0,"safepoint_starved_ms":0,"heap_valley_bytes_per_second":0,"p99_latency_ms":0,"min_samples":0}' | put detect_anomaly 13-policy-all-zero.json '全零策略：每条阈值的除数都可能为 0（条件 3 最短的一条），min_samples=0 又让条件 4 失效'
printf '{"gc_time_ratio_permille":4294967295,"gc_per_minute":4294967295,"top_method_share_permille":4294967295,"blocked_ratio_permille":4294967295,"downstream_share_permille":4294967295,"safepoint_starved_ms":4294967295,"heap_valley_bytes_per_second":18446744073709551615,"p99_latency_ms":4294967295,"min_samples":18446744073709551615}' | put detect_anomaly 14-policy-u32-max.json '整数上界字面量：进千分比反推与乘 1000 时不得回绕成负数（与 parse_bridge_frame 的 19 位数字同族护栏）'
printf '{"gc_time_ratio_permille":-1,"gc_per_minute":0,"top_method_share_permille":0,"blocked_ratio_permille":0,"downstream_share_permille":0,"safepoint_starved_ms":0,"heap_valley_bytes_per_second":0,"p99_latency_ms":0,"min_samples":0}' | put detect_anomaly 15-policy-negative-unsigned.json '无符号字段写负数：必须报错而不是静默回绕成 u32::MAX（那会把一条阈值翻转成「永不越界」）'

printf '{"coverage":{"got":100,"want":100},"sufficiency":"Enough","freshness":"CURRENT","time_alignment":"VERIFIED"}' | put detect_anomaly 16-reliability-fully-healthy.json '四项全好：permits_detection() 为真、blockers() 应为空（形状取自 Reliability 的 serde 实测输出）'
printf '{"coverage":{"got":0,"want":0},"sufficiency":{"TooFew":{"got":0,"required":0}},"freshness":"UNKNOWN","time_alignment":"CONFLICTED"}' | put detect_anomaly 17-reliability-all-blocked.json '四项全坏：blockers() 四条齐发，不得因 want=0 把完整率算成 100%'

printf 'null' | put detect_anomaly 18-null-document.json '裸 null：四个可解型全部必须报错而不是造默认对象'
printf '[1,2,3]' | put detect_anomaly 19-array-document.json '裸数组：顶层非对象'
printf '"just a string"' | put detect_anomaly 20-string-document.json '裸字符串：与 §16.2 陌生字面值同形（条件 1）'

python3 - <<'PY' | put detect_anomaly 21-f64-bits-extremes.bin '合成序列臂的位模式种子：八个 f64 依次是 NaN / +inf / -inf / 次正规 / -0.0 / 全 1 位 / f64::MAX / 0.0（直接走位模式才进得了非有限值分支）'
import struct, sys
for bits in [0x7FF8000000000000, 0x7FF0000000000000, 0xFFF0000000000000,
             0x0000000000000005, 0x8000000000000000, 0xFFFFFFFFFFFFFFFF,
             0x7FEFFFFFFFFFFFFF, 0x0000000000000000]:
    sys.stdout.buffer.write(struct.pack('<Q', bits))
PY
python3 - <<'PY' | put detect_anomaly 22-f64-bits-staircase.bin '阶跃序列（变化点正例形状）：前 16 点 1.0、后 16 点 1e6，参考段前 1/4 的 MAD=0 时除零护栏必须接住'
import struct, sys
for value in [1.0] * 16 + [1.0e6] * 16:
    sys.stdout.buffer.write(struct.pack('<d', value))
PY
python3 - <<'PY' | put detect_anomaly 23-f64-bits-flat.bin '常数序列（尺度恰为 0）：zscore 与 deviation_permille 的除数均为 0，条件 3 最短的一条'
import struct, sys
for _ in range(32):
    sys.stdout.buffer.write(struct.pack('<d', 42.0))
PY
python3 - <<'PY' | put detect_anomaly 24-f64-bits-time-noise.bin '位流噪声：奇数段全 NaN、偶数段 ±1e308 交替，让 collected_at 与 value 同时越界（时间列由 index 派生，故越界只来自 value）'
import struct, sys
for index in range(64):
    payload = float('nan') if index % 2 else (1e308 if index % 4 == 0 else -1e308)
    sys.stdout.buffer.write(struct.pack('<d', payload))
PY
python3 - <<'PY' | put detect_anomaly 25-f64-bits-random-walk.bin '随机游走（可复现：LCG 固定种子 12345）：覆盖 trend / CUSUM 的长序列分支，256 段 × 8 字节'
import struct, sys
value = 12345
for _ in range(256):
    value = (value * 1103515245 + 12345) & 0xFFFFFFFF
    sys.stdout.buffer.write(struct.pack('<I', value) + struct.pack('<I', value ^ 0x5A5A5A5A))
PY

# 第九目标（裁定 **C7**）：统一 Tool / Skill 输入模型。【为什么必须有构造种子】
# 纯随机字节几乎解不出 `CapabilityInput`（十二个字段全无 `serde(default)`，少一个
# 键就整份判错），于是七道预言一条也跑不到——与 detect_anomaly 同一失守形状。每条
# 种子的 wire 形状不是猜的：字段清单取自 `crates/contracts/src/tool.rs` 的
# `CONTRACT_FIELDS` / `descriptor()` 单测夹具，标签取自实测的 `SPEC_TAGS`，并由
# `crates/agent-skill/tests/fuzz_seeds.rs` 逐条断言「该解的解得开、该拒的拒得掉」
# （落点在 agent-skill 而不是 contracts：五个型里 SkillManifest 住 agent-skill，
#  依赖方向是 agent-skill → contracts，只有前者能同时看见全部五个）。
TCI_CONTRACT='{"request_id":"req-1","capability":"jpa.gc-analysis","capability_version":"1.0.0","context":{"dataset_id":"ds-1","jvm_instance_id":null},"parameters":{"top_n":10},"execution":{"timeout_seconds":30,"priority":"NORMAL"}}'
TCI_DESCRIPTOR='{"capability_id":"profile.cpu","version":"1.0","description":"CPU 热点","input_schema":{"type":"object","properties":{"top_n":{"type":"integer"},"duration":{"type":"string"}}},"output_schema":{"type":"object"},"preconditions":["dataset.ready"],"required_permissions":["analysis.read"],"risk_level":"L2","timeout_policy":{"default_seconds":30,"max_seconds":300,"cancellable":true},"resource_budget":{"timeout_seconds":300,"max_memory_bytes":null,"max_output_bytes":null},"error_types":["INVALID_INPUT","EXECUTION_TIMEOUT"],"audit_policy":{"required":true,"record_input":false,"record_output_summary":true}}'
TCI_OUTPUT='{"request_id":"req-1","task_id":"task-1","status":"COMPLETED","result":{"result_id":"res-1","result_type":"gc-analysis","summary":"两个长停顿","findings":[],"evidence_refs":[{"evidence_id":"ev-1","evidence_type":"GC_PAUSE","source":{"dataset_id":"ds-1","recording_id":"rec-1"},"method":null,"metric":null,"quality":{"status":"OK","precision":"EXACT"}}],"quality":{"status":"OK","limitations":[]}},"execution":{"started_at":"2026-12-07T00:00:00Z","completed_at":"2026-12-07T00:00:01Z","duration_ms":1000},"error":null}'

: | put tool_call_input 00-empty.json '0 字节：最短输入，四个试解臂都必须报错而不是造默认对象'
printf '%s' "$TCI_CONTRACT" | put tool_call_input 01-input-minimal.json 'CapabilityInput 最小合法六段（§6.2 CONTRACT_FIELDS）：参数名与描述符里已声明的 top_n 对齐，条件 1 的「无未声明参数」侧'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["parameters"] = {"top_n": 10, "unknown_flag": True, "": 0, "a" * 4096: None, "with\u0000nul": 1, "emoji\U0001F600": 2}
json.dump(value, sys.stdout, ensure_ascii=False, separators=(",", ":"))' <<<"$TCI_CONTRACT" | put tool_call_input 02-input-undeclared-and-odd-keys.json '五个未声明参数（含空键 / 4096 字节长键 / 裸 NUL / 非 BMP emoji）：条件 1 的「空声明与多声明都必须整单报」+ 排序稳定性'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["execution"]["timeout_seconds"] = 18446744073709551615
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_CONTRACT" | put tool_call_input 03-input-timeout-u64max.json '请求超时写成 u64 上界：条件 2/3 最直接的靶子——min() 写错一个就会被抬到 5 万亿秒'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["execution"]["timeout_seconds"] = 0
value["execution"]["priority"] = "URGENT"
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_CONTRACT" | put tool_call_input 04-input-unknown-priority-tag.json '优先级陌生标签 URGENT + 超时 0：陌生枚举值必须整份报错而不是回绕成首个 variant（与 §16.2 同口径）'
printf '%s' "$TCI_DESCRIPTOR" | put tool_call_input 05-descriptor-full.json 'ToolDescriptor 十二项齐备（§6.1，取自本 crate 单测夹具同形）：条件 1 的「已声明」侧与条件 2 的契约上限 300'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["input_schema"]["properties"] = {}
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_DESCRIPTOR" | put tool_call_input 06-descriptor-empty-properties.json 'properties 为空对象：一个写坏的 input_schema 不得退化成全开放入口（条件 1 的主靶）'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["input_schema"]["properties"] = [{"name": "top_n"}]
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_DESCRIPTOR" | put tool_call_input 07-descriptor-properties-as-array.json 'properties 写成数组而非对象：declared_parameters() 必须给空表（保守宽）而不是猜出一堆名字'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["input_schema"] = "not-an-object"
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_DESCRIPTOR" | put tool_call_input 08-descriptor-schema-is-string.json 'input_schema 整体是字符串：非对象 schema 的解析不得 panic（同一份字节还要过 CapabilityInput 臂）'
awk 'BEGIN { s = "{\"type\":\"object\",\"properties\":{\"a\":"; for (i = 0; i < 200; i++) s = s "{\"type\":\"object\",\"properties\":{\"a\":"; s = s "1"; for (i = 0; i < 200; i++) s = s "}}"; s = s "}}"; printf "%s", s }' | put tool_call_input 09-descriptor-deep-200.json 'input_schema 嵌套 201 层：递归解码的深度护栏（与 parse_bridge_frame 07 同族，但不合法时必须报错而不是栈溢出）'
printf '%s' "$TCI_OUTPUT" | put tool_call_input 10-output-completed-evidence.json 'COMPLETED 带一条已签发形状的证据：条件 4 的正例（空签发集下它必须被报未签发且码为 DATA_INVALID）'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["result"]["evidence_refs"].append({"evidence_id":"   ","evidence_type":"GC_PAUSE","source":{"dataset_id":None,"recording_id":None},"method":None,"metric":None,"quality":{"status":"","precision":""}})
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_OUTPUT" | put tool_call_input 11-output-blank-evidence-id.json '两条证据：一条正常、一条 id 是空白：条件 4 要求两态分开报名（空白 ID 判 INVALID_INPUT、未签发判 DATA_INVALID）'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["status"] = "TIMED_OUT"
value["result"] = None
value["error"] = {"code":"EXECUTION_TIMEOUT","message":"超时","request_id":"req-1","task_id":None,"retryable":True,"details":[],"remediation":None}
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_OUTPUT" | put tool_call_input 12-output-error-timeout.json '由错误码造形的输出（EXECUTION_TIMEOUT → 状态 TIMED_OUT，自洽）：构造臂与映射表的对照种子'
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
value["status"] = "COMPLETED"
value["result"] = None
value["error"] = {"code":"INVALID_INPUT","message":"旧库行","request_id":"req-1","task_id":None,"retryable":False,"details":[],"remediation":None}
json.dump(value, sys.stdout, separators=(",", ":"))' <<<"$TCI_OUTPUT" | put tool_call_input 13-output-inconsistent-legacy-row.json '故意不自洽的旧库形状（COMPLETED 无负载且带 INVALID_INPUT）：必须是合法输入而不是崩溃——这条种子的存在就是「不把构造器不变量当预言」的反证'
POC16_SKILLS="poc/poc-16-cli-skill/fixtures/skills"
need "$POC16_SKILLS/gc-analysis/manifest.json"
need "$POC16_SKILLS/gc-analysis/manifest.yaml"
cat "$POC16_SKILLS/gc-analysis/manifest.json" | put tool_call_input 14-manifest-frozen-gc.json 'POC-16 冻结集 gc-analysis 的 JSON 臂（真件，896 字节）：条件 7 的双臂往返正例'
cat "$POC16_SKILLS/gc-analysis/manifest.yaml" | put tool_call_input 15-manifest-frozen-gc.yaml '同一 Skill 的 YAML 臂（**C1** 唯一源的另一侧，625 字节）：与 14 解出的结构必须逐字段相等'
python3 - <<'PY' | put tool_call_input 16-manifest-adversarial.json '恶意/写坏的 manifest：id 恰好是前缀本身（jpa.）、version 写成 1..0、min_version 是 YAML 关键字 yes、陌生 category/risk、重名输入、空类型名、五种越权权限——条件 7 与 O9 fail-open 闭环的靶子'
import json
manifest = {
    "skill": {
        "id": "jpa.",
        "name": "  ",
        "version": "1..0",
        "description": "",
        "category": "bogus",
        "compatibility": {"product": {"min_version": "yes"}},
        "capabilities": ["", "jpa.unknown-capability"],
        "permissions": ["root.everything"],
        "risk_level": "L9",
        "inputs": [{"name": "a", "type": "string", "required": True},
                   {"name": "a", "type": "", "required": False}],
        "outputs": [{"name": "", "type": "object"}],
        "execution": {"mode": "telepathy", "timeout_seconds": 0},
        "resources": {"max_memory_mb": 0, "max_cpu_percent": 0},
        "audit": {"enabled": False},
    }
}
print(json.dumps(manifest, ensure_ascii=False, separators=(",", ":")))
PY
python3 - <<'PY' | put tool_call_input 17-manifest-string-edge-cases.json '全字段填 YAML 危险标量（null / true / 0x10 / 1e3 / 前导空格 / 尾换行 / 多行串 / 反斜杠）：双臂往返必须不丢不改，否则同一 Skill 会得到两个摘要'
import json
weird = ["null", "~", "true", "0x10", "1e3", ".inf", " lead", "trail ", "a\nb\n", "back\\slash", "'quoted'", "[bracket", "{brace", "@at", "`tick", ""]
manifest = {
    "skill": {
        "id": "jpa." + "-".join(weird[:4]),
        "name": weird[4],
        "version": "1.0.0",
        "description": "\n".join(weird),
        "category": "analysis",
        "compatibility": {"product": {"min_version": weird[5]}},
        "capabilities": [weird[6], weird[7]],
        "permissions": [weird[8]],
        "risk_level": "L0",
        "inputs": [{"name": weird[9], "type": weird[10], "required": True}],
        "outputs": [{"name": weird[11], "type": weird[12]}],
        "execution": {"mode": "request_response", "timeout_seconds": 1},
        "resources": {"max_memory_mb": 1, "max_cpu_percent": 1},
        "audit": {"enabled": True},
    }
}
print(json.dumps(manifest, ensure_ascii=False, separators=(",", ":")))
PY
printf 'null' | put tool_call_input 18-null-document.json '裸 null：四个可解型全部必须报错（与 detect_anomaly 18 同形但字节不重复，因为本目标的可解型不同）'
printf '[1,2,3]' | put tool_call_input 19-array-document.json '裸数组：顶层非对象'
head -c 4096 "$JFR_REAL" | put tool_call_input 20-foreign-jfr-head.json 'JFR 二进制头当契约 JSON 喂：非法 UTF-8 + 无结构（三个目标的误识别面互为一对）'
head -c 4096 "$GCL_S01" | put tool_call_input 21-foreign-gc-log.json 'GC log 文本当契约 JSON 喂：文本载体但不是 JSON'
python3 - <<'PY' | put tool_call_input 22-prng-4k.bin '固定 LCG（种子 20261207）的 4 KiB 伪随机字节：可复现，为四个结构臂提供最大范围的非法输入'
import struct, sys
state = 20261207
for _ in range(1024):
    state = (state * 1103515245 + 12345) & 0xFFFFFFFF
    sys.stdout.buffer.write(struct.pack('<I', state))
PY
python3 -c 'import json,sys
value = json.loads(sys.stdin.read())
json.dump(value["result"]["evidence_refs"][0], sys.stdout, separators=(",", ":"))' <<<"$TCI_OUTPUT" | put tool_call_input 23-evidence-ref-alone.json '裸 EvidenceRef（从 10 号种子拆出）：目标对同一批字节还试解这个型，不拆就没有一条种子进得了那一臂'

dups="$(find "$CORPUS" -type f ! -name 'README.txt' -exec shasum -a 256 {} + \
  | awk '{ p = $2; sub(/\/[^\/]*$/, "", p); k = p "|" $1; c[k]++ } END { for (kk in c) if (c[kk] > 1) print kk }')"
[[ -z "$dups" ]] || die "以下目标内存在内容重复的种子：$dups"

# ─────────────────────────── README.txt ─────────────────────────────
# 说明放在 fuzz/corpus/ 这一层而不是每个目标目录里：libFuzzer 会把目标目录下的
# 每个文件都当种子读一遍，README 放进去就会被喂给解析器，污染覆盖率统计。
{
  cat <<'HEADER'
# Fuzz 种子语料（P3 计划 §10 三目标 + P4 计划 §6.3 第 4 目标 parse_profile + P5 计划 §7.3 第 5 目标 parse_hprof + P6 计划 §Stage 3 第 6 目标 parse_otel + P7 计划 §Stage 3 第 7 目标 parse_bridge_frame）

本目录由 fuzz/seed-corpus.sh 生成，重跑即重建（不累积历史种子）。
每轮探索产生的中间语料在 fuzz/sessions/，崩溃现场在 fuzz/artifacts/，两者都不入库。
注意第一句只在「按下面的跑法带上会话目录」时成立：`cargo fuzz run <target>` 不带位置
参数时，cargo-fuzz 会把探索语料直接回填进 fuzz/corpus/<target>/——本目录随即被污染
（P7 Stage 3 手工烟雾跑过一次，3541 个文件 vs 26 个种子）。

口径：
- 所有种子 <= 64 KiB。真实夹具是 255 KB~4.3 MB，原样拷进来会被 libFuzzer 按
  "大于 -max_len" 丢弃，语料等于空；因此统一取头部切片并保留被破坏的字段。
- 来源只有三类，逐条落在下面的「来源与变换」列里：
  1) tests/fixtures 下的 GD-* 真实采集样本；
  2) poc/poc-03-jfr/corpora 下 P2 已入库的损坏/截断负例（C-01~C-18）；
  3) poc/poc-05-profile/fixtures/handcrafted 下 POC-05 为 inline / native /
     截断 / 畸形四类语义面构造的 collapsed 变体（hc-01~hc-05）。
  另有少数边界形态（权重 inf / nan / 溢出、非法 UTF-8 续字节、JDK 8 内联
  held by thread）在任何夹具里都不存在，只能按脚本注释写明的规则构造。
  它们不是「伪样本」，而是被拒绝面的最小代表：每条都在下面的来源列里写清
  了原文件与变换，POC-05 报告同样逐条披露了哪些是构造件。
- P7 的 parse_bridge_frame 是一个特例：Bridge 真件本轮不存在（JmxBridge.java
  到 Stage 4 才落），因此该目标的所有种子都是按 `JPA-03-002 §15.5` /
  `JPA-03-004 §5.5` 字段清单构造的，与上面第 3 类同源做法；Stage 4 交出真帧
  后必须回填真件种子并删掉这段说明。
- P8 的 detect_anomaly 是第二个特例，也是第一个「测不到 parser」的目标：它的真值来源
  是 poc/poc-17-diagnosis/fixtures 的 gc.log（01/02 两条由 Pause 时长派生），其余按
  本 crate 的 serde 实测输出构造。**构造种子的键名与大写标签不是猜的**——由
  `crates/analysis-anomaly/tests/fuzz_seeds.rs` 逐条断言「四个可解型之一接得住」，并把
  故意坏的负例逐条列白名单。缺了这道断言，拼错一个键名的种子照样过门禁
  `20-fuzz-smoke`（它只看「目录存在 + 跑完不崩」），而 libFuzzer 从中学不到任何
  有效前缀——那是 PD-10 族在 fuzz 侧的同形失守。
- P9 的 tool_call_input（裁定 **C7**）是第三个「测不到 parser」的目标，也是唯一真新开一面
  的：不可信字节是 **Agent 提交的调用参数与 Skill manifest**。它同样分成两族：契约形状族
  （上面 `TCI_*` 三段取自 `crates/contracts/src/tool.rs` 的字段清单，由
  `crates/agent-skill/tests/fuzz_seeds.rs` 逐条验证）与真件族（14/15 两条直接 cat POC-16
  冻结集的 manifest 双臂，所以条件 7 测的是**已交付的那份文件**而不是人造样本）。
- 单位是字节；sha256 取前 16 位，用于确认「你跑出来的种子和报告里写的是同一份」。

跑法（每个目标 >= 120 s；基线见 docs/reports/fuzz/P3-Fuzz-基线.md 与 P4-Fuzz-基线.md）：
  session=fuzz/sessions/$(date +%Y%m%d-%H%M%S)
  cp -R fuzz/corpus/<target> "$session/<target>"
  cargo +nightly fuzz run <target> "$session/<target>" -- \
    -max_len=65536 -timeout=60 -rss_limit_mb=4096
  # 位置参数就是种子输入目录；省略它即写回本目录。scripts/quality-gate.sh 的
  # run_fuzz_smoke() 走的正是上面这条带会话目录的形式，故门禁不会污染入库种子。
  # 万一污染了：重跑 `bash fuzz/seed-corpus.sh` 即可回到确定性状态（rm -rf 后重建）。

HEADER
  target=""
  while IFS=$'\t' read -r t name size sha prov; do
    if [[ "$t" != "$target" ]]; then
      target="$t"
      printf '\n## %s（%s）\n\n' "$t" "$(grep -c "^$t" "$MANIFEST")"
      printf '%-38s %8s  %-16s  %s\n' "种子" "字节" "sha256/16" "来源与变换"
    fi
    printf '%-38s %8s  %-16s  %s\n' "$name" "$size" "$sha" "$prov"
  done < "$MANIFEST"
} > "$CORPUS/README.txt"

# `$2 != "total"` 是必须的：`wc -c` 多文件时会额外打一行合计，连它一起加就把体积报成 2 倍。
printf 'seed-corpus: 已生成 %s 个种子（%s 字节）\n' \
  "$(wc -l < "$MANIFEST" | tr -d '[:space:]')" \
  "$(find "$CORPUS" -type f ! -name 'README.txt' -exec wc -c {} + | awk '$2 != "total" { s += $1 } END {print s+0}')"
printf 'seed-corpus: 溯源清单 %s\n' "$CORPUS/README.txt"
