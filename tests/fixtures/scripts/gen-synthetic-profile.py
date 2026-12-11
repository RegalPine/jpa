#!/usr/bin/env python3
"""GD-P12 / GD-P13 —— 合成 CPU / Wall-clock Profile（collapsed 文本）生成器。

为什么要有这两份样本
--------------------
P4 的火焰图聚合与 Self/Total 指标（WP-P4-004/005）需要一个**每一项计数都由我们
掌控**的验收集：真实 JFR ExecutionSample（GD-S02）能证明「解析器读得懂世界」，
但它的栈形状/权重分布由负载决定，Self/Total 只能写 `>=` 这类弱断言——弱断言会在
聚合逻辑退化（漏并一个子树、把 Sample Count 当调用次数）时依然通过。

GD-P12（CPU）/ GD-P13（Wall-clock）由本脚本按**固定、无随机**的规则生成：每条栈链
与其权重都是事先写死的整数，因此 `analysis-cpu` 的 golden 测试可以对每个帧的
Self/Total 写 `==`。这正是 POC-10 §13.5「人工构造已知调用栈数据验证 Self/Total」
在仓库里落盘的、可复用的版本——PoC（poc/poc-10-flame）与产品回归共用这份数据，
但各写各的代码（JPA-09-005 §4.1「共享数据、不共享代码」）。

覆盖的九类栈形态（JPA-09-004 §13.2）
------------------------------------
| 形态 | 落点 | 为什么 collapsed 能表达 |
|---|---|---|
| 单线程 Profile | cpu: 根帧 `main` | 单棵栈树 |
| 多线程 Profile | cpu: 根帧 `worker-1..3` / wall: `io-1..2` | 多棵并列栈树 |
| 深调用栈 | cpu: `deep.d0..d49`（深度 50） | 长链 |
| 递归调用 | cpu: `fib;fib;...;fib;base` | 同帧重复 |
| Native Frame | cpu: `native.*` 命名帧 | 见下方「collapsed 的边界」 |
| Inline Frame | cpu: `inline.*` 命名帧 | 同上 |
| 多种 Sample Weight | cpu: 权重 ∈ {1,5,10,250} / wall: 时间权重 | 尾列权重 |
| 丢样 Profile | cpu: 一条极小权重稀疏链 | 权重非整周期倍数 |
| 不同采样周期 | cpu vs wall 两份文件天然不同单位 | 跨文件不可直接比原始 count |

collapsed 的边界（诚实登记，不得假装能表达）
--------------------------------------------
async-profiler 的 collapsed 文本**每行只有「帧链 + 尾列权重」**两样东西，没有
帧类型字段、没有采样间隔、没有丢样事件、没有 weight 单位。因此：

- 「Native / Inline Frame」在这里靠**帧名前缀约定**（`native.` / `inline.`）占位，
  用于验证聚合按名字建树的正确性；**真正的 Native/Inline/Java 帧类型区分、
  采样间隔、丢样事件、Weight 单位由 POC-05 用 JFR ExecutionSample + hand-crafted
  变体验证**，不在 collapsed 上伪造这些语义。
- Weight 单位（cpu=样本计数、wall=毫秒）写在各自 `meta.yaml` 里，是样本级声明，
  不是行内字段——所以「CPU 与 Wall-clock 不混用」这条语义约束由**文件名 + meta.yaml**
  把守，聚合器跨文件相加必须被 `AggregationContext::may_sum_with` 拒绝。

复现方式（结果与运行环境无关：不用 wall clock、不用随机）
--------------------------------------------------------
    python3 tests/fixtures/scripts/gen-synthetic-profile.py

生成后必须同步三处，否则样本自相矛盾：
`INDEX.csv` 的 size_bytes/sha256/record_count、两个 `meta.yaml` 的同名字段、
以及 `tests/golden/profile/*.yaml` 的期望数字。脚本会把它们全部打印出来。
"""

from __future__ import annotations

import hashlib
import pathlib

ROOT = pathlib.Path(__file__).resolve().parents[3]

# --- CPU Profile（GD-P12）：单棵/多棵栈树，权重单位=样本计数（collapsed 默认）------
# 每一项都精心设计成 Self/Total 可用手算核对的整数。
# 线程身份通过根帧名表达（worker-N）；main 是单线程臂。
CPU_STACKS: list[tuple[str, int]] = [
    # (帧链, 权重)
    # --- 单线程：main -> a -> b -> c（a 的 Self=0,Total=合计；叶子 c 吃 Self）---
    ("main;a;b;c", 10),
    ("main;a;b;d", 5),
    ("main;a;e", 3),
    # main 自身叶子样本（Self 非零）
    ("main", 1),
    # --- 多线程：worker-1..3，验证跨线程不串树 ---
    ("worker-1;task;compute", 20),
    ("worker-1;task;wait", 2),
    ("worker-2;task;compute", 20),
    ("worker-3;task;serialize", 7),
    # --- 深调用栈：deep.d0..d49（链长 50），验证深度建树与 Total 沿链传递 ---
    (
        ";".join(f"deep.d{i}" for i in range(50)),
        15,
    ),
    # --- 递归：fib 自相似 6 层 + base 叶子 ---
    ("rec;fib;fib;fib;fib;fib;fib;base", 25),
    ("rec;fib;fib;fib;base", 8),
    # --- Native Frame（命名约定占位，语义由 POC-05 承接）---
    ("main;jni;native.Java_java_lang_System_arraycopy", 4),
    ("main;jni;native.G1ParScanThreadState_copy_to_survivor", 2),
    # --- Inline Frame（命名约定占位）---
    ("main;a;inline.java.util.HashMap_get", 6),
    ("main;a;inline.java.util.HashMap_hash", 6),
    # --- 不同权重取值：1 / 5 / 10 / 250 ---
    ("bulk;hotpath", 250),
    # --- 丢样臂：一条极小权重的稀疏链（权重非整周期倍数，代表采样缺口下的残留）---
    ("sparse;sample", 1),
]

# --- Wall-clock Profile（GD-P13）：含阻塞态样本，权重单位=毫秒（meta.yaml 声明）------
# 刻意与 CPU 用**不同的帧名空间**（io./block.），使得「CPU 与 Wall-clock 混聚」
# 在语义守卫测试里可被显式构造并断言拒绝。
WALL_STACKS: list[tuple[str, int]] = [
    ("io-1;handle;read", 120),
    ("io-1;handle;parse", 30),
    ("io-1;block;lock_wait", 500),      # 阻塞态：占大头，wall-clock 才有、cpu 没有
    ("io-2;handle;read", 90),
    ("io-2;block;pool_queue", 410),     # 线程池排队（非 CPU）
    ("main;runloop", 200),
    ("main;block;sleep", 1000),         # sleep：wall 流逝但 CPU 不消耗
]


def render(stacks: list[tuple[str, int]]) -> bytes:
    """collapsed 文本：每行 `frame;...;frame weight`，UTF-8，LF 结尾，无表头无空行。

    刻意不加任何 `#` 注释行：async-profiler 的 collapsed 消费者按「整行是数据」解析，
    加注释会让解析器要么特殊处理要么误当一条栈——保持纯数据最贴近真实产物。
    """
    lines = [f"{frames} {weight}" for frames, weight in stacks]
    return ("\n".join(lines) + "\n").encode("utf-8")


def facts(data: bytes) -> tuple[int, str]:
    return len(data), hashlib.sha256(data).hexdigest()


def main() -> None:
    targets = [
        (
            "GD-P12-jdk21-macos-aarch64-cpu",
            "cpu.collapsed",
            CPU_STACKS,
        ),
        (
            "GD-P13-jdk21-macos-aarch64-wall",
            "wallclock.collapsed",
            WALL_STACKS,
        ),
    ]
    print("── 合成 Profile 样本生成（供 GD-P12/GD-P13 同步 INDEX.csv + meta.yaml）")
    for gd, filename, stacks in targets:
        raw_dir = ROOT / "tests" / "fixtures" / "profile" / gd / "raw"
        raw_dir.mkdir(parents=True, exist_ok=True)
        out = raw_dir / filename
        data = render(stacks)
        out.write_bytes(data)
        size, digest = facts(data)
        weight_total = sum(w for _, w in stacks)
        depth_max = max(len(f.split(";")) for f, _ in stacks)
        print(f"\n[{gd}]  file=raw/{filename}")
        print(f"  size_bytes  = {size}")
        print(f"  sha256      = {digest}")
        print(f"  record_count(collapsed_stack_count) = {len(stacks)}")
        print(f"  collapsed_weight_total = {weight_total}")
        print(f"  collapsed_stack_depth_max = {depth_max}")


if __name__ == "__main__":
    main()
