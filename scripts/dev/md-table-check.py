#!/usr/bin/env python3
"""Markdown 表格列数检查器（只读，不改文件）：GFM 按**未转义**的 `|` 拆列，
所以表格单元内代码段里的裸竖线、以及多写的一列，都会让整表错位而不会报错。

用法：
    python3 scripts/dev/md-table-check.py                # 检查默认 P8 交付件集合
    python3 scripts/dev/md-table-check.py 文件 [文件…]   # 检查指定文件
判定：每行未转义竖线数必须等于分隔行的列分隔符数 n，或 n-1（省略行尾竖线的合法写法）。
退出码：0 = 全部一致；1 = 有缺陷行（逐行打印 文件:行号 与期望/实得）。
"""

import io
import os
import re
import sys

# 仓库根按脚本自身位置推导：默认清单写的是仓库根相对路径，纯靠 cwd 会在从别处
# 调用时找不到文档（⇒ 入口文档 D-301）
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

DEFAULT = [
    "docs/reports/JPA-P8-首轮交付物清单.md",
    "docs/reports/JPA-P8-入口门禁判定与合规偏差.md",
    "docs/reports/baseline/P8-检测开销画像.md",
    "docs/reports/fuzz/P8-Fuzz-基线.md",
    "docs/reports/JPA-P0-003-追溯矩阵.md",
    "docs/reports/JPA-P0-技术风险登记表.md",
    "poc/reports/POC-17-实验报告.md",
    "poc/reports/POC-17-构造面反证.md",
    # P9 交付件。**必须显式加进来**：本件的默认清单只列了 P8 那一批，而 §22 与 §3.10
    # 一共新开了十几张表——不列入就等于新面从未被校过（与 **D-350**「抄来的判据要
    # 在新树上重证一次它测的东西存在」同形）。清单产出后同步入列（报告里的表数一律随实跑读数走，
    # 不得沿用入列前的旧读数）。
    "docs/reports/JPA-P9-入口门禁判定与合规偏差.md",
    "docs/reports/JPA-P9-目标平台矩阵与跨平台缺口.md",
    "docs/reports/JPA-P9-首轮交付物清单.md",
    "poc/reports/POC-16-实验报告.md",
    # 2026-12-08 补账轮新增的五件。同上一条理由：不列入默认清单就等于这几张表
    # 从未被校过（这五份件一共 22 张表、全清单 124 → 146 张，且面向外部读者，错位比内部件更贵）。
    "README.md",
    "docs/release/RELEASE-NOTES-2.0.0.md",
    "docs/release/QUICKSTART.md",
    "docs/release/TROUBLESHOOTING.md",
    "docs/reports/JPA-P0-正式排期基线.md",
    # 2026-12-13 P10 内存链规模画像轮新增的两件。同一个理由：`baseline/README.md` 本轮
    # 加了 §2/§8 两处行与 §9 三张表，`P10-内存链规模画像.md` 整件都是表——不列入默认
    # 清单就等于这几张表从未被校过（列错位、分隔行不齐这类缺陷只有本件会抬）。
    "docs/reports/baseline/README.md",
    "docs/reports/baseline/P10-内存链规模画像.md",
]
SEP = re.compile(r"^\|[\s:|-]+\|$")
BARE = re.compile(r"(?<!\\)\|")


def pipes(line):
    return len(BARE.findall(line))


TARGETS = [p if os.path.isabs(p) else os.path.join(ROOT, p) for p in (sys.argv[1:] or DEFAULT)]
bad, tables = 0, 0
for path in TARGETS:
    if not os.path.exists(path):
        # 默认清单里的件缺一个就是缺一个（静默跳过会把「未交付」读成「已校」）。
        print("缺文档：{0}".format(path))
        bad += 1
        continue
    lines = io.open(path, encoding="utf-8").read().split("\n")
    i = 0
    while i < len(lines) - 1:
        s = lines[i].strip()
        if SEP.match(s):
            n = pipes(s)
            tables += 1
            j = i + 1
            while j < len(lines) and lines[j].strip().startswith("|"):
                if pipes(lines[j]) not in (n, n - 1):
                    print(f"[列数不符] {path}:{j + 1} 期望 {n} 或 {n - 1}，"
                          f"实得 {pipes(lines[j])}：{lines[j][:60]}…")
                    bad += 1
                j += 1
            i = j
        else:
            i += 1
print(f"检查 {len(TARGETS)} 份文档 / {tables} 张表，缺陷行 {bad}")
sys.exit(1 if bad else 0)
