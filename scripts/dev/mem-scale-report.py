#!/usr/bin/env python3
"""内存链规模基线判读件（只读）：把 `memory-scale.csv` 变成四张可判读的表 + 一张瓶颈判定表。

D-90 补账（P10）的**判读侧**。采证侧是两份测量件：
`crates/analysis-memory/tests/resource_budget.rs`（合成阶梯）与
`crates/application/tests/memory_scale_baseline.rs`（真实 HPROF 六段归因）。
本件**只读 CSV 与日志，绝不写仓内任何文件**——上一轮的教训是判读件顺手改了数据源
（`--out` 落在仓内 ⇒ 报告进了 git，判读结论与原始读数从此不可分）。

为什么用 python 而不是 powershell：用户纪律「禁止使用 powershell 脚本，使用 python」，
且仓内既有判据件（`scripts/dev/*.py`）全是 python，跨机可跑。

# 五张表

1. **阶段占比** `share(stage) = median(stage) / Σ_stage median(stage)`。
   求和只在**同 `dataset_id` + 同 `caliber` + 同 `policy`** 内进行，跨口径一律拒绝合并——
   `build` 与 `build_compact` 的差是「UUIDv7 构造成本 vs 图布局成本」，把它们加在一起的
   占比表没有任何物理含义（**D-403**）。派生行 `parse_pass2` 不参与求和（它是
   `parse_total − parse_pass1`，算进去就是把同一段成本记两遍）。
   `caliber=synth_probe` 不参与占比表：它是同一 stage 的 worker 扫描（一行一个
   `workers`），不是阶段分解，归表 3；把它按阶段求和会得到四行同名 `graph_build` 的
   假分解（首轮实跑就出现过）。
2. **增长指数** `exponent = ln(median_hi/median_lo) / ln(nodes_hi/nodes_lo)`，
   ≥3 个点再补一条 log-log 最小二乘拟合并附 R²。跨 `dataset_id` 家族或跨 `caliber` 一律
   拒算（否则会把「合成 vs 真件」拟合同一条趋势）。
   2-bis. **结构轴**（同 nodes 而 edges 或 root_count 不同）——这张不在上面的单轮纪律里，
   因为边数独立档 `synth-n3-wide` 与 `synth-n3` 的 nodes 逐字相等，在 2 的分组里它不是新档位。
   D-90 第 1 件写的是「随对象数 **/ 边数**」，只出 nodes 轴等于交一半曲线。本表不求和、
   逐行标 run_id（wide 与基准档很可能不同进程）。
3. **并行收益** `gain@K = median(workers=1) / median(workers=K)`、`efficiency = gain/K`，
   仅取 `stage=graph_build` 且 `caliber=synth_probe` 的探针行。另出一列 `gain-adj@K =
   gain@K × 边数占比`（按实际工作量归一），**判定用后者**：分片会丢跨片边，K>1 的分片
   干的活比整体少，不归一就是把少干活当成速度（**D-406**）。
4. **单位内存对账** `bytes_per_node = live_delta_bytes(graph_build) / nodes`，与
   `analysis-memory/src/lib.rs` 的两个预算常数同表输出。`> 153.0` ⇒ **budget 常数低估**
   （触发 R-46 复核）；分析层口径却 `< 27.4` ⇒ **口径冒充**（**D-85** 对偶形态）。
5. **跨轮噪声**：同一 `(run_id 以外的键)` 在两轮里的 `median` 比值。这张表存在的唯一理由
   是 `baseline/README.md` §4 的实测证据——同代码两轮差 1.17×~1.27×——因此**绝对毫秒一律
   不作判定**，只有比值与量级可用。

# 三条哨兵（缺一判红）

* **S1 敏感件防线**：扫 `memory-scale.csv` 与 `docs/reports/baseline/raw/*/memory-scale.log`
  里的盘符形态（`X:\\` / `X:/`）、家目录形态（`/Users/`、`/home/`），以及 `JPA_SENSITIVE_NEEDLES`
  （`;` 分隔）里逐条列出的客户机构名/用户名 ⇒ 必须 **0 命中**。
  **刻意不把机构名字面量写进本件**：本脚本是 git 跟踪的，把客户名硬编码进判据件本身就是一次
  泄露； needles 走 env 传入，缺省时仍拦得住盘符与家目录这两类必然形态。
  历史 `raw/*/` 日志**不在扫描范围**：`baseline/README.md` §2 逐字写明那里存的是「脱敏前的真实
  路径」，把它们算进本轮判红会得到一个第一天就红、于是被人关掉的哨兵。
* **S2 空值纪律**：`verdict ∈ {Skipped, Unavailable}` 的数值列必须**留空而非 0**
  （**D-288**：一张全是 0 的表看不出是取数失败还是测出来就是 0）。
* **S3 判定表逐字对账**：本件的 `RULES` 常量与 `docs/reports/baseline/README.md` §9.2
  的表格是同一张表的执行体与人读体，两处声称「逐字一致」就必须被机检，否则
  下一轮只会改到其中一处（本节下方的 `sentinel_rules_vs_readme`）。

用法：
    python scripts/dev/mem-scale-report.py                       # 取最新一轮 run_id
    python scripts/dev/mem-scale-report.py --run-id ID           # 指定轮次
    python scripts/dev/mem-scale-report.py --all-runs            # 跨轮并列（只出第 5 张表）
    python scripts/dev/mem-scale-report.py --out <仓外路径>/p10.md   # 落盘（必须仓外）
    JPA_SENSITIVE_NEEDLES="某机构;某用户名" python scripts/dev/mem-scale-report.py
退出码：0 = 无发现；1 = 有发现（含哨兵命中、判定表命中需要人工确认的行）；2 = 用法/数据源错误。
退出码把两类东西合成了一个值，**因此它不是哨兵结论**：报告首段的「## 哨兵自证」表才是，
它逐条打 S1/S2/S3 的命中数与 PASS/RED，并把「本轮实际扫描了几个文件」一起输出。
"""

import argparse
import contextlib
import csv
import math
import os
import pathlib
import re
import sys

# 锚到仓根，不靠 cwd（D-301/D-304 口径：判据件必须能在任意 cwd 下复算）。
ROOT = pathlib.Path(__file__).resolve().parents[2]

# 输出流固定 UTF-8。本件打印 `⇒`/`≥`/表格框线，宿主是 cp936 时 `print` 会抛
# UnicodeEncodeError —— 那是**取证据的失真**而不是判红（同族见 **D-410**：仓内既有
# 判据件曾因宿主编码被读到退码 1 而树内其实零漂移）。仓外重定向同理。
for _stream in (sys.stdout, sys.stderr):
    with contextlib.suppress(Exception):  # 被替换成无 reconfigure 的流时不因此崩。
        _stream.reconfigure(encoding="utf-8", errors="replace")
DEFAULT_CSV = ROOT / "docs" / "reports" / "baseline" / "memory-scale.csv"

# 与 `analysis-memory/src/lib.rs:65-103` 同值。写成两份是**故意的**：本件不得依赖编译产物，
# 而 lib.rs 那两处受 `missing_docs` 与单测钉住。漂移由 D-85 一族的对账行负责发现。
BYTES_PER_NODE_CONSERVATIVE = 153.0
BYTES_PER_NODE_PARSE_ONLY = 27.4

# 已知值域（超出即表头与写入方漂移，比任何数值发现都严重）。
# `streaming-graph` 是 P1 后的产品端到端行（无整份 `bytes.clone()` + 按批投影即弃）；
# `analyze_e2e` 保留是为了读得懂历史行——两值不得归为同一 series 对比。
CALIBERS = {
    "build",
    "build_compact",
    "parse_memory",
    "parse_stream",
    "analyze_e2e",
    "streaming-graph",
    "synth_probe",
}
VERDICTS = {"Measured", "Skipped", "Suspicious", "Unavailable"}
KNOWN_VERDICTS = {"Measured", "Suspicious"}
# `Skipped` / `Unavailable` 行必须留空的数值列（写入方的 `number()` 覆盖这几列）。
NUMERIC_COLUMNS = [
    "nodes",
    "edges",
    "root_count",
    "repeats",
    "median_ms",
    "min_ms",
    "max_ms",
    "live_delta_bytes",
    "peak_bytes",
    "workers",
]
# 派生行：不参与任何求和（见 docstring 表 1）。
DERIVED_STAGES = {"parse_pass2"}
# 三态行的识别：`(dataset, caliber, stage)` 与阶梯行重合，只有 `note` 能区分。
# 首版只用这条正则，结果把真实件的 `verdict=Degraded("597 条引用悬空")` 也滤掉了——那是
# 预算判定披露而非重复记录 ⇒ gd 的 graph_build / dominator_build 从占比表里消失（**PD-134**）。
# 因此收紧为「不带引号的枚举值」且只承认合成阶梯（见 `is_tri_state`），写入方另补 `tri-state=1` 令牌。
TRI_STATE = re.compile(r"(?:^|;)verdict=(?:Accepted|Rejected|Degraded)(?:;|$)")
TRI_STATE_TOKEN = "tri-state=1"
# `paths_*` 三形态无产品调用方（事实 13 / **D-402**）：量的是库能力，不参与下一步决策。
PATHS_STAGES = re.compile(r"^paths_")
# 同一家族的多档合成负载：`synth-n1` / `synth-n3-wide` → family `synth`。
FAMILY = re.compile(r"^(?P<family>.+?)-n\d")
DRIVE_LETTER = re.compile(r"[A-Za-z]:[\\/]")
HOME_DIR = re.compile(r"(?:/Users/|/home/)[^\s,;\"']+")

# ---------------------------------------------------------------------------
# 瓶颈判定表（与 `docs/reports/baseline/README.md` §9 的表格**逐字一致**，两处必须同步改）
#
# `gain@4` 的取值口径（写在这里而不是表格里，改了表格就与 README 对账不上）：第 1/2/6 条
# 用的是 **按边数归一的 gain-adj@4**（见 `table_parallel`）：分片丢弃「跨片边」使各片少干活，naive
# gain 偏高（**D-406**）⇒ 两套值都落盘，判定只用后者。README §9.2 表下同口径说明。
# ---------------------------------------------------------------------------
RULES = [
    (
        "`exponent` ∈ [0.85,1.15] ∧ `share` ≥ 0.20 ∧ `gain@4` ≥ 2.5",
        "近线性且切得动",
        "**接 D-57/D-58**：该 stage 挂 `SchedulerClass::Cpu`",
    ),
    (
        "`exponent` ∈ [0.85,1.15] ∧ `gain@4` < 1.5 ∧ `bytes_per_node` > 100",
        "访存带宽/延迟主导",
        "先改布局（D-394 那类 CSR 化），并行会加剧核间争抢",
    ),
    (
        "`parse_pass2 / parse_pass1` ≥ 0.6",
        "第二遍复用是主要成本",
        "优先「单次展开+布局缓存」或 `descriptor.parallel` 分片解析，而不是给下游提速",
    ),
    (
        "`analyze_e2e / Σ stage` ≥ 1.4",
        "有非流水线开销",
        "`bytes.clone()` 已由 P1 摘掉（`GraphSink` 按批投影）；仍 ≥ 1.4 那么先查解析两遍与驻留，再考虑并行",
    ),
    (
        "`stage` 以 `paths_` 开头",
        "**不参与决策**",
        "13 号事实：无产品调用方，只登记 **D-402**",
    ),
    (
        "`dominator` exponent ∈ [1.0,1.2] ∧ `gain@4` < 1.5",
        "LT 内禀串行（pointer-chasing）",
        "转磁盘驻留（JPA-07-008 §5.7）或 Semi-NCA 换算法评估，**不接并行**",
    ),
]


def num(row, key):
    """取数值列；空串/缺列返回 None（区分「没测」与「测得 0」）。"""
    raw = (row.get(key) or "").strip()
    if raw == "":
        return None
    try:
        return float(raw)
    except ValueError:
        return None


def load_rows(path):
    if not path.exists():
        print(f"[数据源缺失] {path}", file=sys.stderr)
        print("⇒ 先跑 scripts/baseline.sh --only mem，或等价的两条 cargo test 命令（README §8）。",
              file=sys.stderr)
        sys.exit(2)
    with open(path, newline="", encoding="utf-8") as handle:
        reader = csv.DictReader(handle)
        missing = reader.fieldnames is None or set(reader.fieldnames) != set(
            ["captured_at_utc", "run_id", "dataset_id", "caliber", "stage", "nodes", "edges",
             "root_count", "policy", "repeats", "median_ms", "min_ms", "max_ms",
             "live_delta_bytes", "peak_bytes", "os_rss_bytes", "peak_source", "workers",
             "verdict", "note"]
        )
        if missing:
            print(f"[表头漂移] 实得列：{reader.fieldnames}", file=sys.stderr)
            print("⇒ schema 一经首轮采证即冻结；改列名 = 换基线（本件按冻结表头判定）。",
                  file=sys.stderr)
            sys.exit(2)
        return [dict(r) for r in reader]


def family_of(dataset_id):
    match = FAMILY.match(dataset_id)
    return match.group("family") if match else dataset_id


def is_tri_state(row):
    """该行是否是「超预算三态」的额外记录（不参与占比求和与拟合）。

    两级判据，新行优先前者：
    1. `note` 里有 `tri-state=1` 令牌（写入方显式标记，不依赖标点）；
    2. 回退：同一家族只有合成阶梯会跑三态 ⇒ `dataset_id` 以 `synth-` 开头
       且 `note` 里是不带引号的裸枚举值。
    只靠正则的旧版把真实件的 `verdict=Degraded("…")` 误判为三态行，等于把两个产品
    stage 从基线表里删了——判读件自己造了一个假结果（**PD-134**）。
    """
    note = row.get("note") or ""
    if TRI_STATE_TOKEN in note:
        return True
    return row["dataset_id"].startswith("synth-") and bool(TRI_STATE.search(note))


def pct(value):
    return f"{value * 100:.1f}%"


def fmt(value, digits=1):
    return "—" if value is None else f"{value:.{digits}f}"


# ---------------------------------------------------------------------------
# 表 1 阶段占比
# ---------------------------------------------------------------------------
# 按设计只落单一 stage 的 `(caliber, policy)` 组合：阶段占比表对它们本就不适用。
# 首轮判读把 6 个这样的组全报成「测量件半途而废？」——那是**假红**（哨兵天天假红就会被
# 关掉，比没有哨兵更糟），真实原因是分组键带了 caliber/policy，而测量件为了对账目的
# 故意开了单行口径（**PD-134** 同族）。
SINGLE_STAGE_CALIBERS = {
    ("build", "StrongOnly"): "双口径对账行，只为分离 UUIDv7 构造成本（D-403）",
    ("parse_stream", "StrongOnly"): "单遍差分臂，只产 parse_pass1（D-404）",
    ("analyze_e2e", "StrongOnly"): "历史 caliber（P1 前的流水线），本就一行",
    ("streaming-graph", "StrongOnly"): "产品端到端对照行（P1 流式流水线），本就一行",
    ("build_compact", "AllReferences"): "policy 旁证只追加一行，避免 policy × tier 笛卡尔积",
}


def table_share(rows, findings):
    print("\n## 表 1 · 阶段占比（同 dataset_id + 同 caliber + 同 policy 才求和）\n")
    groups = {}
    probes = 0
    tri_rows = 0
    tri_ms = 0.0
    for row in rows:
        if row["verdict"] not in KNOWN_VERDICTS:
            continue
        if is_tri_state(row):
            # **PD-134**：剔除类判据必须自证「剔了几行 / Σ 动多少」，否则一条过宽的正则
            # 等价于一次未申报的数据删除（首版就是这样把 gd 的两个产品 stage 静默删掉的）。
            tri_rows += 1
            tri_ms += num(row, "median_ms") or 0.0
            continue
        if row["stage"] in DERIVED_STAGES:
            continue
        if row["caliber"] == "synth_probe":
            probes += 1  # worker 扫描不是阶段分解，归表 3
            continue
        key = (row["dataset_id"], row["caliber"], row["policy"])
        groups.setdefault(key, []).append(row)
    if tri_rows:
        print(f"_已剔除 {tri_rows} 行超预算三态实验行（合计 median {tri_ms:.1f} ms）"
              "⇒ 它们与阶梯行同 `(dataset, caliber, stage)`，不摘就是把同一负载记两遍。_")
    if probes:
        print(f"_已剔除 {probes} 行 `caliber=synth_probe`（并行探针的 worker 扫描）⇒ 见表 3。_")
    if not groups:
        print("_无 Measured 行。_")
        return {}
    share = {}
    for (dataset_id, caliber, policy), group in sorted(groups.items()):
        total = sum(num(r, "median_ms") or 0.0 for r in group)
        stages = {r["stage"] for r in group}
        # 只有一个 stage 的组里占比恒为 100%，把它送进判定表就是在用常数判定。
        usable = len(stages) >= 3
        suffix = "" if usable else "，**不送入判定表 share**：本组只有 " \
                 f"{len(stages)} 个 stage"
        print(f"### {dataset_id} · `caliber={caliber}` · `policy={policy}`  "
              f"（Σ median = {fmt(total)} ms，{len(group)} 行{suffix}）\n")
        print("| stage | median_ms | share | 参与下一步决策 |")
        print("|---|---:|---:|---|")
        for row in sorted(group, key=lambda r: -(num(r, "median_ms") or 0.0)):
            median = num(row, "median_ms") or 0.0
            value = median / total if total > 0 else 0.0
            if usable:
                share[(dataset_id, caliber, row["stage"])] = value
            decided = "否（D-402 无产品调用方）" if PATHS_STAGES.match(row["stage"]) else "是"
            print(f"| `{row['stage']}` | {fmt(median)} | {pct(value)} | {decided} |")
        if not usable and (caliber, policy) not in SINGLE_STAGE_CALIBERS:
            findings.append(f"{dataset_id}/{caliber}/{policy}：只有 {len(stages)} 个不同 stage "
                            "且不属于已知的单行口径 ⇒ 六段归因没跑全（测量件半途而废？）")
    return share


# ---------------------------------------------------------------------------
# 表 2 增长指数
# ---------------------------------------------------------------------------
def regress(points):
    """(ln nodes, ln median) 上的最小二乘：返回 (slope, r2)。"""
    n = len(points)
    sx = sum(p[0] for p in points)
    sy = sum(p[1] for p in points)
    sxx = sum(p[0] * p[0] for p in points)
    sxy = sum(p[0] * p[1] for p in points)
    denom = n * sxx - sx * sx
    if denom == 0:
        return None, None
    slope = (n * sxy - sx * sy) / denom
    intercept = (sy - slope * sx) / n
    mean_y = sy / n
    ss_tot = sum((p[1] - mean_y) ** 2 for p in points)
    ss_res = sum((p[1] - (slope * p[0] + intercept)) ** 2 for p in points)
    r2 = 1.0 - ss_res / ss_tot if ss_tot > 0 else None
    return slope, r2


def table_exponent(rows, findings):
    print("\n## 表 2 · 增长指数（exponent = d ln(median) / d ln(nodes)）\n")
    groups = {}
    for row in rows:
        if row["verdict"] not in KNOWN_VERDICTS or is_tri_state(row):
            continue
        nodes = num(row, "nodes")
        median = num(row, "median_ms")
        if not nodes or not median or nodes <= 0 or median <= 0:
            continue
        key = (family_of(row["dataset_id"]), row["caliber"], row["stage"], row["policy"])
        groups.setdefault(key, []).append((nodes, median, row["dataset_id"]))
    if not groups:
        print("_没有可比档位（需要同一 family 下 ≥2 个不同 nodes 的 Measured 行）。_")
        return {}
    exponents = {}
    for (family, caliber, stage, policy), points in sorted(groups.items()):
        # 同一 dataset 可能因多轮/多行出现重复，按 nodes 取中位再去重。
        by_nodes = {}
        for nodes, median, _ in points:
            by_nodes.setdefault(nodes, []).append(median)
        series = sorted((nodes, sorted(vals)[len(vals) // 2]) for nodes, vals in by_nodes.items())
        if len(series) < 2:
            continue
        print(f"### family=`{family}` · `caliber={caliber}` · `stage={stage}`"
              f"（{len(series)} 档）\n")
        print("| 区间 | nodes | median_ms | exponent |")
        print("|---|---:|---:|---:|")
        for (lo_nodes, lo_ms), (hi_nodes, hi_ms) in zip(series, series[1:]):
            if lo_nodes == hi_nodes:
                continue
            exponent = math.log(hi_ms / lo_ms) / math.log(hi_nodes / lo_nodes)
            exponents[(family, caliber, stage, hi_nodes)] = exponent
            print(f"| {int(lo_nodes)} → {int(hi_nodes)} | {int(hi_nodes)} | {fmt(hi_ms)} "
                  f"| {exponent:.2f} |")
        if len(series) >= 3:
            points_xy = [(math.log(n), math.log(m)) for n, m in series]
            slope, r2 = regress(points_xy)
            fitted = f"{slope:.2f}" if slope is not None else "—"
            quality = f"{r2:.3f}" if r2 is not None else "—"
            print(f"\n拟合：`exponent={fitted}`，`R²={quality}`，区间 "
                  f"`{int(series[0][0])}…{int(series[-1][0])}` 节点。")
            if r2 is not None and r2 < 0.9:
                findings.append(f"{family}/{caliber}/{stage}：R²={r2:.3f} < 0.9 ⇒ "
                                "曲线在该区间不是幂律形态，拟合值不得外推（D-68 一族）")
        else:
            findings.append(f"{family}/{caliber}/{stage}：只有 2 档 ⇒ 不给拟合，只给单点比值")
    return exponents


# ---------------------------------------------------------------------------
# 表 2-bis 结构轴（同 nodes 不同 edges / roots）
# ---------------------------------------------------------------------------
def table_structure(all_rows, findings):
    """边数轴与 root 密度轴的对照（D-90 第 1 件的另一半）。

    表 2 只拟 **nodes** 轴，而 D-90 第 1 件写的是「峰值随**对象数 / 边数**增长曲线」。
    `synth-n3-wide` 与 `synth-n3` 的 nodes 逐字相等（都是 1 000 000）⇒ 在表 2 的分组里它
    不是「新档位」而是同一点的重复读数，**整张表无处安放它**：边数轴的数据进了 CSV 却出不了
    报告。本表按 `(stage, caliber, policy, workers)` 分组，把**同 nodes 而 edges 或
    root_count 不同**的两档配成一对，给出比值与隐含指数。

    **跨 run_id 取数**：wide 行来自收尾补采轮（**PD-138**），与 n3 不在同一轮。这跟表 1~4
    的「单轮内求和」纪律不冲突——**本表不做任何求和**，只出两个独立测量值的比值，
    且逐行印出两侧 run_id：轮次漂移 1.19×~2.43× 是实测事实，读数是否跨进程必须让读者看见。
    """
    def dimension(row):
        nodes = num(row, "nodes")
        edges = num(row, "edges")
        root = num(row, "root_count")
        if not nodes or not edges:
            return None
        return (int(nodes), int(edges), int(root or 0))

    pools = {}
    for row in all_rows:
        if row["verdict"] not in KNOWN_VERDICTS or is_tri_state(row):
            continue
        dims = dimension(row)
        if dims is None:
            continue
        key = (row["stage"], row["caliber"], row["policy"], row["workers"] or "1")
        pools.setdefault(key, {}).setdefault(dims, []).append(row)

    printed_header = False
    # 同键先规约为一行（取最后一次采到的），否则下面 `next(...)` 会拿到早期轮次的重复行。
    for pool in pools.values():
        for key, cands in pool.items():
            if len(cands) > 1:
                pool[key] = [max(cands, key=lambda r: r.get("captured_at_utc") or "")]
    # (轴名, 变化维度在 dims 里的下标, 其余维度的固定取法)——要求**只动一个结构量**，
    # 否则「边数轴」的配对里混进 root 差异，指数就归不到任何一个量上。
    axes = (("edges", 1, lambda d: (d[0], d[2])), ("roots", 2, lambda d: (d[0], d[1])))
    for (stage, caliber, policy, workers), pool in sorted(pools.items()):
        if len(pool) < 2:
            continue
        entries = [(dims, rows[0]) for dims, rows in pool.items()]
        for axis, idx, fixed in axes:
            buckets = {}
            for dims, _ in entries:
                buckets.setdefault(fixed(dims), set()).add(dims[idx])
            for key, values in sorted(buckets.items()):
                vals = sorted(v for v in values if v > 0)
                if len(vals) < 2 or vals[-1] / vals[0] <= 1.5:
                    continue
                ratio = vals[-1] / vals[0]
                base_row = next(r for d, r in entries if fixed(d) == key and d[idx] == vals[0])
                other_row = next(r for d, r in entries if fixed(d) == key and d[idx] == vals[-1])
                # 时间与内存**各自成列**：只取一个的话，「支配树内存在两档逐字节相同」
                # 这条就出不了报告——而它是补采轮最有用的内存侧结论（只随 nodes 走）。
                t_b, t_o = num(base_row, "median_ms"), num(other_row, "median_ms")
                if not t_b or not t_o or t_b <= 0 or t_o <= 0:
                    t_b = t_o = None
                m_b, m_o = num(base_row, "live_delta_bytes"), num(other_row, "live_delta_bytes")
                if not m_b or not m_o or m_b <= 0 or m_o <= 0:
                    m_b = m_o = None
                if t_b is None and m_b is None:
                    continue
                if not printed_header:
                    print("\n## 表 2-bis · 结构轴（同 nodes 不同 edges / roots，"
                          "**跨轮取数、不做求和**）\n")
                    print("| stage | caliber | 轴 | 基准档 → 对照档 | 结构比 | "
                          "时延（base → other） | 比值 | 指数 | "
                          "live_delta（base → other） | 比值 | 指数 | 两侧 run_id |")
                    print("|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---|")
                    printed_header = True
                exp_t = exp_m = None
                if t_b is not None:
                    exp_t = math.log(t_o / t_b) / math.log(ratio)
                    time_cell = f"{fmt(t_b)} → {fmt(t_o)} ms | {t_o / t_b:.2f}× | {exp_t:.2f}"
                else:
                    time_cell = "— | — | —"
                if m_b is not None:
                    exp_m = math.log(m_o / m_b) / math.log(ratio)
                    mem_cell = f"{int(m_b)} → {int(m_o)} B | {m_o / m_b:.2f}× | {exp_m:.2f}"
                else:
                    mem_cell = "— | — | —"
                print(f"| `{stage}` | `{caliber}` | {axis} | `{base_row['dataset_id']}` → "
                      f"`{other_row['dataset_id']}` | {ratio:.2f}× | {time_cell} | {mem_cell} | "
                      f"`{base_row['run_id']}` / `{other_row['run_id']}` |")
                if exp_t is not None and exp_t <= 0.15:
                    findings.append(f"{stage}/{caliber}/{axis} 轴：结构比 {ratio:.2f}× 而时延指数仅 "
                                    f"{exp_t:.2f} ⇒ 本 stage 对 **{axis}** 不敏感（只随 nodes 走）")
                elif exp_t is not None and exp_t >= 1.3:
                    findings.append(f"{stage}/{caliber}/{axis} 轴：时延指数 {exp_t:.2f} ⇒ 成本超线性于 "
                                    f"{axis}，该维度本身是杠杆点")
                if m_b is not None and m_b == m_o:
                    findings.append(f"{stage}/{caliber}/{axis} 轴：live_delta 在两档**逐字节相同**"
                                    f"（{int(m_b)} B）⇒ 该内存量只随 nodes 走，与本轴无关")
    if not printed_header:
        print("\n## 表 2-bis · 结构轴\n")
        print("_没有可用的结构配对（需同 nodes 而 edges 或 root_count 差 ≥1.5× 的两档；"
              "`synth-n3-tall` 未采 ⇒ root 密度轴至今无实测点，见 **D-399**）。_")
        findings.append("结构轴：root 密度档（`synth-n3-tall`）无行 ⇒ D-90 第 1 件的第三个维度仍未闭合")
    else:
        findings.append("结构轴：边数轴首次有独立实测点（见 表 2-bis）；root 密度轴仍无行")


# ---------------------------------------------------------------------------
# 表 3 并行收益
# ---------------------------------------------------------------------------
def table_parallel(rows, findings):
    print("\n## 表 3 · 并行收益（仅 `stage=graph_build` ∧ `caliber=synth_probe`）\n")
    print("_判定取 `gain-adj`（按边数归一）：分片按 objId 区间切时，目标落在其他分片的边在片内"
          "查不到索引 ⇒ 整条丢弃。K>1 时分片干的活比整体少，naive `gain` 把少干的活当成跑得快，"
          "**偏高**。见 **D-406**。_\n")
    probe = {}
    for row in rows:
        if row["stage"] != "graph_build" or row["caliber"] != "synth_probe":
            continue
        if row["verdict"] not in KNOWN_VERDICTS:
            continue
        workers = num(row, "workers")
        median = num(row, "median_ms")
        if not workers or not median:
            continue
        probe.setdefault((row["dataset_id"], row["policy"]), {})[int(workers)] = (
            median,
            num(row, "edges") or 0.0,
        )
    if not probe:
        print("_没有探针行（`parallel_shard_gain_probe` 未跑，或 `JPA_PERF_MEASURE` 未设）。_")
        return {}
    gains = {}
    print("| dataset | workers | median_ms | 边数占比 | gain@K | gain-adj@K | efficiency-adj |")
    print("|---|---:|---:|---:|---:|---:|---:|")
    for (dataset_id, policy), by_workers in sorted(probe.items()):
        base = by_workers.get(1)
        if base is None:
            findings.append(f"{dataset_id}：探针缺 workers=1 基准行 ⇒ gain 无法归一，"
                            "这张表整组作废")
            continue
        base_ms, base_edges = base
        for workers in sorted(by_workers):
            median, edges = by_workers[workers]
            gain = base_ms / median
            # 工作量代理：边数（节点数在各 K 下恒等，已在写入方断言 node-sum 相等）。
            ratio = edges / base_edges if base_edges > 0 else 1.0
            gain_adj = gain * min(ratio, 1.0)
            # 判定用保守值：规则里的阈值（1.5 / 2.5）问的是「切得动吗」，
            # 而拿少干活的比值去答这个问题会把不可并行的负载误判为可并行。
            gains[(dataset_id, workers)] = gain_adj
            flag = ""
            if workers == 4 and gain_adj < 1.5:
                flag = " ⚠ bandwidth-bound-suspect"
            if workers == 4 and gain_adj >= 2.5:
                flag = " ⚑ 值得接并行"
            if ratio < 1.0:
                findings.append(f"{dataset_id}/K={workers}：分片只得回 {pct(ratio)} 的边 ⇒ "
                                f"naive gain@{workers}={gain:.2f} 有上偏，且分片结果与整体"
                                "不等价（**D-406**，接 D-57 的阻塞项未解）")
            print(f"| `{dataset_id}` ({policy}) | {workers} | {fmt(median)} | {fmt(ratio, 3)} "
                  f"| {gain:.2f} | {gain_adj:.2f} | {gain_adj / workers:.2f}{flag} |")
    return gains


# ---------------------------------------------------------------------------
# 表 4 单位内存对账
# ---------------------------------------------------------------------------
def table_bytes_per_node(rows, findings):
    print("\n## 表 4 · 单位内存对账（`live_delta_bytes / nodes` vs budget 常数）\n")
    print(f"常数：`BYTES_PER_NODE_CONSERVATIVE={BYTES_PER_NODE_CONSERVATIVE}`、"
          f"`BYTES_PER_NODE_PARSE_ONLY={BYTES_PER_NODE_PARSE_ONLY}`（均为 B/**节点**）\n")
    print("| dataset | caliber | nodes | live_delta_bytes | bytes_per_node | 判读 |")
    print("|---|---|---:|---:|---:|---|")
    per_node = {}
    for row in rows:
        if row["stage"] != "graph_build" or row["verdict"] not in KNOWN_VERDICTS:
            continue
        if is_tri_state(row):
            continue
        nodes = num(row, "nodes")
        delta = num(row, "live_delta_bytes")
        if not nodes or not delta:
            continue
        value = delta / nodes
        per_node[(row["dataset_id"], row["caliber"])] = value
        verdict = "落在两常数之间（不判）"
        if value > BYTES_PER_NODE_CONSERVATIVE:
            verdict = "**budget 常数低估 ⇒ 触发 R-46 复核**"
            findings.append(f"{row['dataset_id']}/{row['caliber']}：实测 "
                            f"{value:.1f} B/节点 > {BYTES_PER_NODE_CONSERVATIVE} ⇒ 预算常数低估")
        elif value < BYTES_PER_NODE_PARSE_ONLY and row["caliber"] in {"build", "build_compact"}:
            verdict = "**口径冒充（D-85 对偶形态）**"
            findings.append(f"{row['dataset_id']}/{row['caliber']}：实测 {value:.1f} B/节点 < "
                            f"{BYTES_PER_NODE_PARSE_ONLY} 而 caliber 是分析层 ⇒ 该行大概率跑空")
        print(f"| `{row['dataset_id']}` | `{row['caliber']}` | {int(nodes)} | {int(delta)} "
              f"| {value:.1f} | {verdict} |")
    if not per_node:
        print("\n_无 `graph_build` 测量行。_")
    return per_node


# ---------------------------------------------------------------------------
# 表 5 跨轮噪声（绝对毫秒不判定，只看比值）
# ---------------------------------------------------------------------------
def table_cross_run(all_rows, findings):
    print("\n## 表 5 · 跨轮噪声（同键不同 run_id 的 median_ms 比值）\n")
    # 一个 run_id 内同一键理论上可能多行（重复落盘/多轮采样），先取中位再跨轮对比。
    # `workers` 必须进键：否则 synth_probe 的 1/2/4/8 四行会被当成同一负载的重复采样。
    by_key = {}
    for row in all_rows:
        if row["verdict"] not in KNOWN_VERDICTS or is_tri_state(row):
            continue
        median = num(row, "median_ms")
        if not median:
            continue
        key = (row["dataset_id"], row["caliber"], row["stage"], row["policy"],
               row["workers"])
        by_key.setdefault(key, {}).setdefault(row["run_id"], []).append(median)
    noisy = 0
    print("| dataset | caliber | stage | 轮数 | min | max | 比值 |")
    print("|---|---|---|---:|---:|---:|---:|")
    for (dataset_id, caliber, stage, policy, workers), by_run in sorted(by_key.items()):
        if len(by_run) < 2:
            continue
        medians = [sorted(vals)[len(vals) // 2] for vals in by_run.values()]
        lo, hi = min(medians), max(medians)
        ratio = hi / lo if lo else 0.0
        noisy += 1
        mark = " ⚠ >2.5 ⇒ 机器不独占或热降频" if ratio > 2.5 else ""
        head = f"| `{dataset_id}` | `{caliber}` | `{stage}`"
        if workers not in ("", "1"):
            head += f" (workers={workers})"
        print(f"{head} | {len(medians)} | {fmt(lo)} "
              f"| {fmt(hi)} | {ratio:.2f}{mark} |")
        if ratio > 2.5:
            findings.append(f"{dataset_id}/{caliber}/{stage}：跨轮比值 {ratio:.2f} > 2.5 ⇒ "
                            "这些行应整组标 Suspicious 并排除出求和")
    if noisy == 0:
        print("\n_只有一轮采证 ⇒ 本轮无法给噪声量级；README §4 的 1.17×~1.27× 是既有证据。_")


# ---------------------------------------------------------------------------
# 判定表
# ---------------------------------------------------------------------------
def table_rules(shares, exponents, gains, per_node, rows, findings):
    print("\n## 表 6 · 瓶颈判定表（与 README §9 逐字一致）\n")
    print("| 条件 | 结论 | 下一步杠杆 | 命中 |")
    print("|---|---|---|---|")
    hits = {index: [] for index in range(len(RULES))}
    notes = []  # 解释行必须排在表尾：插在表头与数据行之间会把 markdown 表拆断

    # 规则 1/2/6：需要 exponent + share（规则 1 另需 gain@4）。
    # 指数键带 hi_nodes，逐档都算；判定用**最后一档**（顶格区间）而不是全部两两组合。
    main = {}
    for (family, caliber, stage, hi_nodes), exponent in exponents.items():
        main[(family, caliber, stage)] = (exponent, hi_nodes)
    for (family, caliber, stage), (exponent, hi_nodes) in sorted(main.items()):
        share = share_for(shares, rows, family, caliber, stage)
        gain4 = gain_for(gains, family, 4)
        bpn = per_node_for(per_node, family, caliber)
        near_linear = 0.85 <= exponent <= 1.15
        if near_linear and share is not None and share >= 0.20 and gain4 is not None and gain4 >= 2.5:
            hits[0].append(f"`{family}/{caliber}/{stage}` exponent={exponent:.2f}, "
                           f"share={pct(share)}, gain@4={gain4:.2f}")
        if near_linear and gain4 is not None and gain4 < 1.5 and bpn is not None and bpn > 100:
            hits[1].append(f"`{family}/{caliber}/{stage}` exponent={exponent:.2f}, "
                           f"gain@4={gain4:.2f}, bytes_per_node={bpn:.1f}")
        if stage == "dominator_build" and 1.0 <= exponent <= 1.2 and gain4 is not None \
                and gain4 < 1.5:
            hits[5].append(f"`{family}/{caliber}/{stage}` exponent={exponent:.2f}, "
                           f"gain@4={gain4:.2f}")

    # 规则 3：第二遍复用成本占比。
    for row in rows:
        if row["stage"] != "parse_pass2" or row["verdict"] not in KNOWN_VERDICTS:
            continue
        pass2 = num(row, "median_ms") or 0.0
        pass1 = next((num(r, "median_ms") for r in rows
                      if r["stage"] == "parse_pass1" and r["dataset_id"] == row["dataset_id"]
                      and r["verdict"] in KNOWN_VERDICTS), None)
        if not pass1:
            hits[2].append(f"`{row['dataset_id']}`：`parse_pass1` 缺失（未设 Stream 臂或该档 "
                           "Skipped）⇒ 规则 3 无法评估，**不是**「已通过」")
            continue
        ratio = pass2 / pass1
        if ratio >= 0.6:
            hits[2].append(f"`{row['dataset_id']}` pass2/pass1={ratio:.2f} ≥ 0.6")

    # 规则 4：e2e 与 Σ stage 的比值（两次独立运行，只作线索不作断言）。
    # Σ 有两个版本，而**只有产品链路版可用于判定**：
    #   · 全量 Σ 把 `caliber=parse_stream` 的单遍差分臂也算进去 ⇒ 同一次解析被记两遍
    #     （`parse_total` 已含两遍），Σ 虚高、比值虚低，规则 4 永远不命中；
    #   · 再含 `paths_*`（**D-402**：无产品调用方）就是把产品根本不跑的段算进基数，
    #     同样把比值往下拉——而这条规则的触发方向是「≥ 1.4」，往下偏等于静默放过。
    for row in rows:
        if row["stage"] != "analyze_e2e" or row["verdict"] not in KNOWN_VERDICTS:
            continue
        dataset_id = row["dataset_id"]
        total_all = stage_sum(rows, dataset_id, product_only=False)
        total = stage_sum(rows, dataset_id, product_only=True)
        e2e = num(row, "median_ms") or 0.0
        if total > 0:
            ratio = e2e / total
            ratio_all = e2e / total_all if total_all else 0.0
            notes.append(
                f"（`{dataset_id}`：`analyze_e2e` = {fmt(e2e)} ms；Σ stage 全量 = "
                f"{fmt(total_all)} ms ⇒ 比值 {ratio_all:.2f}；Σ stage 产品链路（剔 `paths_*` "
                f"与 `parse_stream` 差分臂）= {fmt(total)} ms ⇒ 比值 **{ratio:.2f}**。"
                "e2e 自带重读重解析，且与分段臂不是同一次运行 ⇒ 比值只作线索。"
                "判定取产品链路版。）"
            )
            if ratio >= 1.4:
                hits[3].append(f"`{dataset_id}` e2e/Σ 产品 stage={ratio:.2f} ≥ 1.4")

    # 规则 5：paths_* 一律登记不参与决策。
    paths = sorted({r["stage"] for r in rows if PATHS_STAGES.match(r["stage"])
                    and r["verdict"] in KNOWN_VERDICTS})
    if paths:
        hits[4].append("`" + "`, `".join(paths) + "`")

    for index, (condition, conclusion, lever) in enumerate(RULES):
        found = hits[index]
        mark = f"**{len(found)} 条**：" + "；".join(found) if found else "未命中"
        print(f"| {condition} | {conclusion} | {lever} | {mark} |")
        if found and index != 4:
            findings.append(f"判定表第 {index + 1} 条命中 ⇒ 下一步杠杆：{lever}")
    for note in notes:
        print(f"\n{note}")
    return hits


def stage_sum(rows, dataset_id, *, product_only):
    """同一 dataset 的 stage 求和（规则 4 的分母）。

    剔除项逐条声明：派生行 `parse_pass2`（已含在 `parse_total` 里）、`analyze_e2e` 自身
    （分子）、三态重复行、`caliber=parse_stream` 差分臂（与 `parse_total` 是同一段成本的
    两种进法，不能相加）；`product_only` 额外剔 `paths_*`（D-402：产品不跑）。
    """
    total = 0.0
    for r in rows:
        if r["dataset_id"] != dataset_id or r["verdict"] not in KNOWN_VERDICTS:
            continue
        if r["stage"] in DERIVED_STAGES or r["stage"] == "analyze_e2e":
            continue
        if r["caliber"] == "parse_stream" or is_tri_state(r):
            continue
        if product_only and PATHS_STAGES.match(r["stage"]):
            continue
        total += num(r, "median_ms") or 0.0
    return total


def share_for(shares, rows, family, caliber, stage):
    """取该家族**节点数最大那一档**的占比。

    旧版取字典里第一个命中项，而 `synth-n1 < synth-n2 < synth-n3`——于是拿 N1 的占比去
    判 N3 的结论（本轮 paths 行 N1=35.6% / N3=92.2%，差 2.6 倍）。指数用顶格区间，
    占比也必须用同一档，否则两个输入量描述的是不同负载。
    """
    best, best_nodes = None, -1.0
    for row in rows:
        if family_of(row["dataset_id"]) != family or row["caliber"] != caliber \
                or row["stage"] != stage:
            continue
        if row["verdict"] not in KNOWN_VERDICTS or is_tri_state(row):
            continue
        nodes = num(row, "nodes") or 0.0
        if nodes > best_nodes:
            best_nodes, best = nodes, row["dataset_id"]
    if best is None:
        # 回退：这一口径的行走不进占比表（比如只有单行口径），直接拿 shares 里首个命中。
        for (dataset_id, row_caliber, row_stage), value in shares.items():
            if family_of(dataset_id) == family and row_caliber == caliber and row_stage == stage:
                return value
        return None
    return shares.get((best, caliber, stage))


def gain_for(gains, family, workers):
    for (dataset_id, count), value in gains.items():
        if family_of(dataset_id) == family and count == workers:
            return value
    return None


def per_node_for(per_node, family, caliber):
    for (dataset_id, row_caliber), value in per_node.items():
        if family_of(dataset_id) == family and row_caliber == caliber:
            return value
    return None


# ---------------------------------------------------------------------------
# 哨兵
# ---------------------------------------------------------------------------
def sentinel_blank_discipline(rows, findings):
    for index, row in enumerate(rows, start=2):  # 表头占第 1 行
        if row["verdict"] in KNOWN_VERDICTS:
            continue
        offenders = [col for col in NUMERIC_COLUMNS if (row.get(col) or "").strip() not in ("",)]
        if offenders:
            findings.append(f"S2 空值纪律：CSV 第 {index} 行 verdict={row['verdict']} 而数值列"
                            f"非空（{', '.join(offenders)}）⇒ 读起来像测出来是 0")


README_SECTION = ROOT / "docs" / "reports" / "baseline" / "README.md"


def sentinel_rules_vs_readme(findings):
    """S3：判定表两处必须逐字一致——本件的 `RULES` 是执行体，README §9.2 是给人读的那一份。

    为什么需要机检而不是靠注释里的提醒：本轮写 README 时表格是从脚本里抄的，
    而下一轮改判据的人只会看到其中一处。「同一概念两处真值来源」的失效形态
    不是没人抄，而是**拷贝之后无人回访**（D-85 / D-303 同族）。读不到 README 时
    不默默跳过而是进发现清单——「未能验证」与「验证通过」必须可区分（D-288 同形）。
    """
    if not README_SECTION.exists():
        findings.append("S3 判定表对账：读不到 `docs/reports/baseline/README.md`"
                        "（§9.2 与 RULES 的一致性本轮未验，不是已通过）")
        return
    text = README_SECTION.read_text(encoding="utf-8", errors="replace")
    marker = "### 9.2"
    at = text.find(marker)
    if at < 0:
        findings.append("S3 判定表对账：README 里找不到 §9.2 节标题 ⇒ 一致性无法验证")
        return
    cells = []
    for line in text[at:].splitlines():
        stripped = line.strip()
        if not stripped.startswith("|"):
            if cells:
                break
            continue
        parts = [p.strip() for p in stripped.strip("|").split("|")]
        if len(parts) != 3 or parts[0] == "条件" or set(parts[0]) <= {"-", ":", " "}:
            continue
        cells.append(tuple(parts))
    if len(cells) != len(RULES):
        findings.append(f"S3 判定表对账：README §9.2 有 {len(cells)} 行而 RULES 有 {len(RULES)} 条"
                        " ⇒ 两处已分叉，逐行比对作废，必须人工定一份为准")
        return
    for index, ((condition, conclusion, lever), got) in enumerate(zip(RULES, cells), start=1):
        for label, want, have in (("条件", condition, got[0]), ("结论", conclusion, got[1]),
                                  ("杠杆", lever, got[2])):
            if want != have:
                findings.append(f"S3 判定表第 {index} 条的「{label}」两处不一致："
                                f"RULES=`{want}` / README=`{have}`")


def log_targets(csv_path, explicit):
    if explicit:
        return [pathlib.Path(p) for p in explicit]
    raw_root = csv_path.parent / "raw"
    if not raw_root.exists():
        return []
    return sorted(raw_root.glob("*/memory-scale.log"))


def sentinel_selfcheck(counts, existing):
    """三哨兵各出一行 PASS/RED，并把「扫了哪些文件」一起摊开。

    为什么单列一段（**PD-134** 同口径：过滤 / 剔除类判据必须自证）：
    - 退出码 1 同时装着「哨兵命中」与「判定表命中需人工确认」两类，拿它当哨兵结论会读反；
    - S1 在 `raw/*/memory-scale.log` 一个都不存在时只会打「1 个文件」——不把
      「无日志可扫」写成一行，**「未验证」就会被当成「验证通过」**（D-288 同形）。
    本轮采证恰是这种形态：D-399（本机无 `bash`）⇒ 采证走等价 `cargo test` 命令，
    日志没进 `raw/`，因此 S1 的可复核范围只有 CSV 一份。
    """
    print("\n## 哨兵自证（逐条命中数；**退出码不等于本段结论**）\n")
    print("| 哨兵 | 命中 | 判定 |")
    print("|---|---:|---|")
    labels = (("S1", "S1 敏感件防线"), ("S2", "S2 空值纪律"), ("S3", "S3 判定表逐字对账"))
    for key, label in labels:
        hits = counts.get(key, 0)
        print(f"| {label} | {hits} | {'PASS' if hits == 0 else 'RED'} |")
    total = sum(counts.get(key, 0) for key, _ in labels)
    print(f"\n（三条合计 {total} 条命中 ⇒ "
          + ("本轮敏感串 / 空值 / 双份判定表均无可复核违例。）" if total == 0
             else "存在违例，逐条见下方发现清单。）"))
    if not existing:
        print("（本轮 `docs/reports/baseline/raw/*/memory-scale.log` **无文件可扫**"
              "——D-399：非 bash 环境采证不产该日志 ⇒ S1 只覆盖 CSV 一份载体，不是两处。）")
    else:
        print(f"（S1 扫了 CSV + {len(existing)} 份 raw 日志："
              + ", ".join(f"`{p.parent.name}`" for p in existing) + "。）")


def sentinel_sensitive(csv_path, targets, findings):
    needles = [n.strip() for n in os.environ.get("JPA_SENSITIVE_NEEDLES", "").split(";") if n.strip()]
    scanned = [csv_path] + [p for p in targets if p.exists()]
    for path in scanned:
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError as error:
            findings.append(f"S1 无法读取 {path}：{error}")
            continue
        for pattern, label in ((DRIVE_LETTER, "盘符形态"), (HOME_DIR, "家目录形态")):
            for match in pattern.finditer(text):
                findings.append(f"S1 敏感件防线：{path.name} 命中{label} `{match.group(0)}`")
        for needle in needles:
            if needle in text:
                findings.append(f"S1 敏感件防线：{path.name} 命中 needle（已按 env 提供，不回显）")
    print(f"\n## S1 敏感件扫描：{len(scanned)} 个文件"
          f"（范围 = memory-scale.csv + raw/*/memory-scale.log；needles {len(needles)} 条来自 env）")
    if not needles:
        print("（JPA_SENSITIVE_NEEDLES 未设 ⇒ 只拦盘符与家目录两类必然形态；"
              "跑 ext 档的轮次必须设它，否则机构名漏检无人知晓。）")


def main():
    parser = argparse.ArgumentParser(description="memory-scale.csv 判读件（只读）")
    parser.add_argument("--csv", default=str(DEFAULT_CSV), help="默认 docs/reports/baseline/memory-scale.csv")
    parser.add_argument("--run-id", help="只看指定轮次；默认取行数最多的轮次")
    parser.add_argument("--all-runs", action="store_true", help="跨轮并列，只出表 5 与哨兵")
    parser.add_argument("--raw", nargs="*", default=None, help="额外扫描的日志路径")
    parser.add_argument("--out", help="报告落盘路径（必须在仓外；默认打到 stdout）")
    args = parser.parse_args()

    csv_path = pathlib.Path(args.csv)
    if not csv_path.is_absolute():
        csv_path = (pathlib.Path.cwd() / csv_path).resolve()
    if args.out:
        out = pathlib.Path(args.out).resolve()
        try:
            out.relative_to(ROOT)
            inside = True
        except ValueError:
            inside = False
        if inside:
            print(f"[用法错误] --out 指向仓内路径 {out}；本件不得写仓库文件"
                  "（判读结论进仓只能由人工写进 docs/reports/baseline/ 的报告件）。", file=sys.stderr)
            return 2
    else:
        out = None

    all_rows = load_rows(csv_path)
    runs = {}
    for row in all_rows:
        runs.setdefault(row["run_id"], 0)
        runs[row["run_id"]] += 1
    if not runs:
        print("[数据源为空] 只有表头 ⇒ 首轮采证尚未落盘。", file=sys.stderr)
        return 2

    findings = []
    # 所有表都用裸 print()，因此 `--out` 靠 redirect_stdout 整体接管，而不是给
    # 每个函数多传一个 sink 参数（后者总会漏掉一两个 print，而漏掉的那些
    # 恰好把报告留在 stdout 里——一个写了 `--out` 却只拿到半份的坑）。
    handle = None
    if out is not None:
        out.parent.mkdir(parents=True, exist_ok=True)
        handle = open(out, "w", encoding="utf-8")
    context = contextlib.redirect_stdout(handle) if handle else contextlib.nullcontext()
    try:
        with context:
            print(f"# 内存链规模画像 · 判读输出\n\n数据源：`{csv_path}`（{len(all_rows)} 行，"
                  f"{len(runs)} 个 run_id）")
            targets = log_targets(csv_path, args.raw)
            counts = {}
            for key, call in (("S1", lambda: sentinel_sensitive(csv_path, targets, findings)),
                              ("S2", lambda: sentinel_blank_discipline(all_rows, findings)),
                              ("S3", lambda: sentinel_rules_vs_readme(findings))):
                before = len(findings)
                call()
                counts[key] = len(findings) - before
            sentinel_selfcheck(counts, [p for p in targets if p.exists()])
            if args.all_runs:
                table_cross_run(all_rows, findings)
            else:
                run_id = args.run_id or max(runs, key=lambda key: runs[key])
                rows = [r for r in all_rows if r["run_id"] == run_id]
                print(f"\n本轮 run_id = `{run_id}`（{len(rows)} 行；候选："
                      + ", ".join(f"`{k}`×{v}" for k, v in sorted(runs.items())) + "）")
                print("\n（表 1~4、6 只在**单个 run_id** 内求和/拟合——本 CSV 只追加不覆盖，"
                      "跨轮混算等于把两次采样当成一次负载。例外是表 2-bis：它**不求和**，"
                      "只出两个独立读数的比值，并把两侧 run_id 逐行印出。）")
                shares = table_share(rows, findings)
                exponents = table_exponent(rows, findings)
                # 结构轴必须吃 all_rows：wide 行与 n3 行不在同一 run_id（见该函数文档）。
                table_structure(all_rows, findings)
                gains = table_parallel(rows, findings)
                per_node = table_bytes_per_node(rows, findings)
                table_rules(shares, exponents, gains, per_node, rows, findings)
                if args.run_id is None and len(runs) > 1:
                    table_cross_run(all_rows, findings)
                skipped = [r for r in rows if r["verdict"] in {"Skipped", "Unavailable"}]
                skipped_all = [r for r in all_rows if r["verdict"] in {"Skipped", "Unavailable"}]
                if skipped_all:
                    print(f"\n## Skipped / Unavailable 行（全表 {len(skipped_all)} 条，其中本轮 "
                          f"run_id 内 {len(skipped)} 条；一律不计入任何求和）\n")
                    print("| dataset | stage | verdict | note | run_id |")
                    print("|---|---|---|---|---|")
                    for row in skipped_all:
                        note = row["note"].replace("|", "\\|")
                        print(f"| `{row['dataset_id']}` | `{row['stage']}` | {row['verdict']} "
                              f"| {note} | `{row['run_id']}` |")
            print("\n## 发现清单")
            if findings:
                for item in findings:
                    print(f"* {item}")
            else:
                print("* 无")
    finally:
        if handle is not None:
            handle.close()
            print(f"报告已落盘（仓外）：{out}", file=sys.stderr)
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
