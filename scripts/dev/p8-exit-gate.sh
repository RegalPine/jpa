#!/usr/bin/env bash
# P8 出口门复算：逐字执行入口文档 §9 的可复算命令，输出留档 .scratch/p8-exit-gate.log
# 纪律（PD-95）：取证输出落 .scratch/，不落 target/。
set -uo pipefail
# 仓库根按脚本自身位置推导（写死绝对路径会使干净 checkout 复算失败 ⇒ D-301）
cd "$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)" || exit 1

echo "### 编号池上界（防撞号）"
python3 - <<'PY'
import re, pathlib
best = {}
for p in pathlib.Path('docs/reports').rglob('*.md'):
    for m in re.finditer(r'(?<![A-Z])(D|PD|R)-(\d+)\b', p.read_text(encoding='utf-8', errors='replace')):
        best.setdefault(m.group(1), set()).add(int(m.group(2)))
for k in ('D', 'PD', 'R'):
    s = sorted(best.get(k, []))
    print(f'{k}: 上界 {s[-1]}  最近三个 {s[-3:]}  全历史总数 {len(s)}')
PY
ls docs | grep 'ADR-'

echo
echo "### 台账"
wc -l docs/reports/JPA-P1-工作包台账.csv
python3 -c "import io;ls=io.open('docs/reports/JPA-P1-工作包台账.csv',encoding='utf-8').read().split('\n');print([(i,len(l.split(','))) for i,l in enumerate(ls,1) if l and len(l.split(','))!=14])"
python3 -c "import io;print('WP-P8 行数', sum(1 for l in io.open('docs/reports/JPA-P1-工作包台账.csv',encoding='utf-8') if 'WP-P8-' in l))"
python3 -c "import io;print('WP-P8 ACCEPTED', sum(1 for l in io.open('docs/reports/JPA-P1-工作包台账.csv',encoding='utf-8') if l.startswith('JPA-WP-P8-') and l.split(',')[5]=='ACCEPTED'))"
grep -n '^### 3\.' docs/reports/JPA-P0-003-追溯矩阵.md | wc -l
grep -c '^| R-' docs/reports/JPA-P0-技术风险登记表.md
python3 -c "import io;ls=io.open('docs/reports/JPA-P0-技术风险登记表.md',encoding='utf-8').read().split('\n');print('变更记录', sum(1 for l in ls if l.startswith('| 2026-')))"

echo
echo "### 存储与映射基线"
grep -n 'pub const DOMAIN_TABLES\|assert_eq!(DOMAIN_TABLES.len()\|assert_eq!(ALL_TABLES' crates/storage/src/sqlite/migration.rs
grep -n -A 1 'table_count(),' crates/storage/tests/migration.rs   # 两处（:86 新库 / :316 迁移后）均 70；原写 assert_eq!(... 因断言跨行永不命中 ⇒ D-296
grep -n 'SUPPORTED_SCHEMA_VERSION: i64' crates/storage/src/error.rs
grep -n '(0, 1) => apply_v1' crates/storage/src/sqlite/migration.rs
grep -c 'impl EntityMapping for ' crates/data-access/src/entity_store*.rs crates/data-access/src/entity_store/*.rs
grep -n 'let roster = \|mapped >= ' crates/application/tests/architecture_guard.rs   # P8 轮实测 37 / 38，P9 后 **40 / 44**（入口文档 D-338 / D-316）；旧字面量是 Stage 0 基线 ⇒ D-296

echo
echo "### POC-17 现场"
ls poc | tr '\n' ' '
echo
grep -c 'poc-' poc/Cargo.toml
grep -c 'case "' poc/poc-17-diagnosis/java/FaultApp.java

echo
echo "### fuzz 与门禁"
ls fuzz/fuzz_targets | wc -l
grep -n 'FUZZ_TARGETS=' scripts/quality-gate.sh
grep -on 'run_step[_c]* "[0-9a-z-]*"' scripts/quality-gate.sh | sed 's/run_step//;s/_c//' | sort -t'"' -k2 | wc -l

echo
echo "### 反证用例名可 grep"
grep -rc 'fn wp_p8_010_conclusion_lexicon_has_exactly_one_source\|fn analysis_crates_do_not_reach_each_other_or_the_parser_layer\|fn isolating_a_window_degrades_quality_and_is_visible\|fn not_comparable_blocks_regression_and_latency_verdicts' crates --include='*.rs' | grep -v ':0$' | wc -l

echo
echo "### P8-G 全仓用例名对账（三条差集必须为空 / 只剩存量两条）"
# PD-99：管道下游一律 -hoE（BSD grep 2.6.0 的 `-r` 无文件操作数时不读 stdin 而递归扫 `.`），
# 且差集断言必须同时打印左右集合规模，否则「换源」与「真缺陷」不可分。
c() { grep -c . || true; }
L1=$(grep -h -v '^| \*\*D-280\*\*' docs/reports/*.md | grep -hoE 'wp_p8_[0-9]{3}_[a-z_0-9]+' | sort -u)
R1=$(grep -rhoE 'fn (wp_p8_[0-9_a-z]+)' crates | sed -E 's/fn //;s/\(//' | sort -u)
echo "left1=$(printf '%s\n' "$L1" | c) right1=$(printf '%s\n' "$R1" | c)"
printf '%s\n' "$L1" | comm -23 - <(printf '%s\n' "$R1")
echo "A-rc=$?"
L2=$(grep -h -v '^| \*\*D-280\*\*' docs/reports/*.md | grep -hoE '用例 ?`[a-z0-9_]+`' | sed -E 's/.*`([a-z0-9_]+)`/\1/' | sort -u)
R2=$(grep -rhoE '^[[:space:]]*(pub )?fn [a-z0-9_]+' --include='*.rs' crates poc | sed -E 's/.*fn //' | sort -u)
echo "left2=$(printf '%s\n' "$L2" | c) right2=$(printf '%s\n' "$R2" | c)"
printf '%s\n' "$L2" | comm -23 - <(printf '%s\n' "$R2")
echo "B-rc=$?"
L3=$(grep -rhoE '用例 ?`[a-z0-9_]+`' --include='*.rs' crates/analysis-anomaly crates/analysis-root-cause crates/domain/src/anomaly.rs crates/domain/src/fingerprint.rs crates/application/src/diagnosis_service.rs | sed -E 's/.*`([a-z0-9_]+)`/\1/' | sort -u)
echo "left3=$(printf '%s\n' "$L3" | c)"
printf '%s\n' "$L3" | comm -23 - <(printf '%s\n' "$R2")
echo "C-rc=$?"

echo
echo "### 权威轮四判据复算（20261207T050530Z）"
S=docs/reports/evidence/20261207T050530Z/summary.txt
echo "步数=$(grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=' "$S")"
echo "红/跳=$(grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=(FAIL|SKIPPED|DEFERRED|ERROR)' "$S")"
echo "PASS=$(grep -cE '^[0-9]{2}[a-z]?-[a-z0-9-]+=PASS$' "$S")"
echo "CONDITIONAL=$(grep -c '=PASS(CONDITIONAL)$' "$S")"
grep -E '证据时效|结论=|src_digest|latest_code_mtime|archive_started|工作树状态' "$S"

echo
echo
echo "### 采集件入库 vs 忽略三测（D-298 / PD-100 / D-302）：未 add 时期望 231 / 0 / 231，add 或 commit 后第 1 测归 0 属正常、改读第 3 测"
git ls-files --others --exclude-standard poc/poc-17-diagnosis | wc -l
find poc/poc-17-diagnosis/fixtures poc/poc-17-diagnosis/fixtures-jdk8 -type f | git check-ignore --stdin | wc -l
git ls-files poc/poc-17-diagnosis | wc -l

echo "### 原型臂退出码与头条读数（D-299）：期望 rc=1 / Precision=0.391 (9/23)"
cargo run --offline --release --manifest-path poc/Cargo.toml -p poc-17-diagnosis -- --prototype 2>&1 </dev/null | tail -1
echo "PROTO-rc=${PIPESTATUS[0]}"

echo "### 31/32 两步门禁判定（D-299）：期望 31=PASS、32=PASS(CONDITIONAL)"
grep -nE '^3[12][a-z]*-' "$S"

echo "### 权威轮 src 覆盖性复验（PD-96）：期望现算 == 轮内记录"
find crates poc -type f -name '*.rs' -path '*/src/*' -not -path '*/target/*' | LC_ALL=C sort \
  | xargs shasum -a 256 | shasum -a 256 | cut -c1-16
grep -n 'src_digest' "$S"
echo "### D-292 回归确在轮内（期望 >= 2 条 7 passed）"
grep -c 'test result: ok. 7 passed' docs/reports/evidence/20261207T050530Z/04-test.log

echo "### 交付文档表格列数一致性（D-297）"
python3 scripts/dev/md-table-check.py
echo "TABLE-rc=$?"

echo "### 交付文档源码行号引用复算（D-300）：期望漂移 0 条 / §3.9 不符 0 格"
python3 scripts/dev/p8-line-ref-audit.py | tail -1
echo "LREF-rc=${PIPESTATUS[0]}"
python3 scripts/dev/p8-trace-line-audit-strict.py | tail -1
echo "TRACE-rc=${PIPESTATUS[0]}"

echo "### §3.9 每格用例数对权威轮日志复算（D-300）：期望不符/缺证 0"
python3 scripts/dev/p8-claim-count-audit.py | tail -1
echo "COUNT-rc=${PIPESTATUS[0]}"

echo "### 模块级用例分解对当前树 + 基线 commit 复算（D-300 第 (4) 类）：期望不符 0"
python3 scripts/dev/p8-decomposition-audit.py | tail -1
echo "DECOMP-rc=${PIPESTATUS[0]}"
