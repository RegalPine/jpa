#!/usr/bin/env python3
"""GD-P21 —— 合成 GC Log 生成器（计划 §10「新增合成数据集（列式基准用）落 tests/fixtures/events/」）。

为什么要有这份样本
------------------
GD-001/002/003 是**真实采集**的样本，它们的结构事实由环境决定：行数、停顿数、
未映射行数都不由我们掌控。于是端到端与列式基准都只能写 `>=` 这类弱断言——
弱断言的问题是它会在退化时依然通过（导入悄悄丢了一半行也照样绿）。

GD-P21 反过来：它由本脚本按固定种子生成，**每一项计数都是事先知道的整数**，
所以 `import_e2e.rs` 可以写 `==`。两类样本分工不同，不能互相替代：真实样本证明
「解析器读得懂世界」，合成本样本证明「管线不吞数据、且规模够跑列式基准」。

刻意掺入的边界行（每一项都对应一类真实故障，且都可精确对账）
--------------------------------------------------------------
| 边界 | 条数 | 期望后果 |
|---|---|---|
| 无装饰器行 | 3 | 落 `LOG_LINE` 原文保留 + `UNDECORATED_LINE` 告警（§13.3 不静默丢弃） |
| 只有开始的周期 | 1 | `CYCLE_UNCLOSED` 告警，且**不得**给该周期造时长 |
| 阶段耗时无单位 | 2 | `UNIT_UNKNOWN` 告警（不得按 ms 猜） |
| 超长消息行 | 1 | `event_name` 被截断到 200 字符，定位仍须精确 |

日志轮转（`LOG_ROTATION`）与锚点漂移（`TIME_ANCHOR_DRIFT`）**刻意不掺**：本样本
要提供可精确对账的干净时间轴，那两类的负例由 `data-format` 的单测覆盖。

复现方式（结果与运行环境无关：不用 wall clock、不用随机种子以外的输入）
--------------------------------------------------------------------
    python3 tests/fixtures/scripts/gen-synthetic-events.py

生成后必须同步三处，否则样本自相矛盾：
`INDEX.csv` 的 size_bytes/sha256/record_count、`meta.yaml` 的同名字段、
以及 `import_e2e.rs` 里的 `SYNTH_*` 常量。脚本会把它们全部打印出来。
"""

from __future__ import annotations

import hashlib
import pathlib
import random

# --- 规模参数（改动后需同步 meta.yaml / INDEX.csv / import_e2e.rs）-------------
YOUNG_CYCLES = 400          # Young 周期数（含 1 个未闭合）
FULL_CYCLES = 2             # Full 周期数
INIT_LINES = 7              # 实际写出的 gc,init / Using G1 头部行数
SAFEPOINT_EXTRA = 60        # 额外安全点行（不与周期绑定的那批）
UNDECORATED_LINES = 3       # 无装饰器行 → LOG_LINE
UNCLOSED_CYCLES = 1         # 只给开始行的周期 → CYCLE_UNCLOSED
UNIT_UNKNOWN_LINES = 2      # 无单位的阶段耗时 → UNIT_UNKNOWN
LONG_MESSAGE_LINES = 1      # 超长消息（触发 event_name 截断）

BASE_ISO = "2026-11-29T10:00:00"   # 装饰器里的墙钟起点（合成值，不用当前时间）

ROOT = pathlib.Path(__file__).resolve().parents[3]
OUT = ROOT / "tests" / "fixtures" / "events" / "GD-P21-synthetic-gclog-columnar" / "raw" / "gc.log"


def decor(uptime: float, level: str, tag: str, index: int) -> str:
    """统一日志装饰器前缀，形状对齐 GD-002（level 宽 5、tag 宽 13）。"""
    iso_ms = index % 1000
    wall = f"{BASE_ISO}.{iso_ms:03d}+0800"
    return f"[{wall}][{uptime:.3f}s][{level:<5}][{tag:<13}]"


def main() -> None:
    rng = random.Random(20261129)
    lines: list[str] = []
    uptime = 0.142
    index = 0

    def emit(tag: str, level: str, message: str, advance: float = 0.001) -> None:
        nonlocal uptime, index
        uptime += advance
        lines.append(f"{decor(uptime, level, tag, index)} {message}")
        index += 1

    # —— 1. 头部：gc,init ——
    emit("gc,init", "info", "CardTable entry size: 512")
    emit("gc", "info", "Using G1")
    emit("gc,init", "info", "Version: 21.0.2 (release)")
    emit("gc,init", "info", "CPUs: 8 total, 8 available")
    emit("gc,init", "info", "Memory: 16384M")
    emit("gc,init", "info", "Heap Region Size: 1M")
    emit("gc,init", "info", "Heap Max Capacity: 192M")

    # —— 2. Young 周期（最后一个刻意不闭合）——
    for cycle in range(YOUNG_CYCLES):
        unclosed = cycle >= YOUNG_CYCLES - UNCLOSED_CYCLES
        cause = "G1 Evacuation Pause" if cycle % 7 else "G1 Humongous Allocation"
        emit("gc,start", "info", f"GC({cycle}) Pause Young (Normal) ({cause})", advance=0.067)
        emit("gc,task", "info", f"GC({cycle}) Using 4 workers of 8 for evacuation")
        emit("gc,age", "debug",
             f"GC({cycle}) Desired survivor size 1048576 bytes, new threshold {cycle % 15 + 1} (max threshold 15)")
        phases = ["Pre Evacuate Collection Set", "Merge Heap Roots", "Evacuate Collection Set",
                  "Post Evacuate Collection Set", "Other"]
        unitless_slot = 4 if cycle < UNIT_UNKNOWN_LINES else -1
        for slot, phase in enumerate(phases):
            cost = f"{rng.uniform(0.0, 3.0):.1f}ms" if slot != unitless_slot else f"{rng.uniform(0.0, 3.0):.1f}"
            emit("gc,phases", "info", f"GC({cycle})   {phase}: {cost}")
        before = rng.randint(20, 60)
        after = rng.randint(4, 15)
        emit("gc,heap", "info", f"GC({cycle}) Eden regions: {before}->0({before})")
        emit("gc,heap", "info", f"GC({cycle}) Survivor regions: 2->1(2)")
        emit("gc,heap", "info", f"GC({cycle}) Old regions: 4->4")
        emit("gc,heap", "info", f"GC({cycle}) Humongous regions: 0->0")
        emit("gc,metaspace", "info",
             f"GC({cycle}) Metaspace: {2974 + cycle}K(3136K)->{2974 + cycle}K(3136K) "
             f"NonClass: 2654K(2752K)->2654K(2752K) Class: 320K(384K)->320K(384K)")
        if unclosed:
            # 刻意缺收尾行：解析器必须报 CYCLE_UNCLOSED 并且不补造时长
            continue
        pause_us = rng.randint(400, 4000)
        emit("gc", "info",
             f"GC({cycle}) Pause Young (Normal) ({cause}) {before}M->{after}M(192M) {pause_us / 1000:.3f}ms")
        emit("safepoint", "info",
             f'Safepoint "G1CollectForAllocation", Time since last: {rng.randint(1_000_000, 90_000_000)} ns, '
             f'Reaching safepoint: {rng.randint(1_000, 90_000)} ns, Cleanup: {rng.randint(1_000, 90_000)} ns, '
             f'At safepoint: {pause_us * 1000} ns, Total: {pause_us * 1000 + 50_000} ns')

    # —— 3. Full 周期 ——
    for offset in range(FULL_CYCLES):
        cycle = YOUNG_CYCLES + offset
        emit("gc,start", "info", f"GC({cycle}) Pause Full (G1 Compaction Pause)", advance=0.180)
        for phase in ["Mark Live Objects", "Promote Strong and Soft References", "Compact the heap"]:
            emit("gc,phases", "info", f"GC({cycle})   {phase}: {rng.uniform(1.0, 9.0):.3f}ms")
        emit("gc,heap", "info", f"GC({cycle}) Eden regions: 30->0(30)")
        emit("gc", "info",
             f"GC({cycle}) Pause Full (G1 Compaction Pause) 60M->8M(192M) {rng.uniform(9.0, 30.0):.3f}ms")

    # —— 4. 独立安全点行（模拟业务侧触发）——
    for _ in range(SAFEPOINT_EXTRA):
        emit("safepoint", "info",
             f'Safepoint "ICBufferFull", Time since last: {rng.randint(100_000, 9_000_000)} ns, '
             f'Reaching safepoint: {rng.randint(1_000, 90_000)} ns, Cleanup: {rng.randint(1_000, 90_000)} ns, '
             f'At safepoint: {rng.randint(1_000, 90_000)} ns, Total: {rng.randint(90_000, 900_000)} ns')

    # —— 5. 边界行 ——
    for slot in range(UNDECORATED_LINES):
        # 完全没有装饰器：解析器认不出时间/标签，只能按原文保留
        lines.append(f"# synthetic note {slot}: this line carries no unified logging decor at all")
    # 超长消息：触发 event_name 的 200 字符截断，但 byte range 必须仍然精确
    filler = "X" * 320
    emit("gc,old", "info", f"GC({YOUNG_CYCLES}) {filler}")

    OUT.parent.mkdir(parents=True, exist_ok=True)
    payload = "\n".join(lines) + "\n"
    OUT.write_text(payload, encoding="utf-8")

    raw = OUT.read_bytes()
    pause_lines = sum(1 for line in lines if "Pause Young" in line or "Pause Full" in line)
    safepoint_lines = sum(1 for line in lines if "safepoint" in line.lower())
    print(f"文件      : {OUT.relative_to(ROOT)}")
    print(f"大小      : {len(raw)}")
    print(f"sha256    : {hashlib.sha256(raw).hexdigest()}")
    print(f"行数      : {len(lines)}")
    print(f"pause 行  : {pause_lines}（含未闭合周期的开始行 {UNCLOSED_CYCLES} 条）")
    print(f"safepoint : {safepoint_lines}")
    print(f"无装饰器  : {UNDECORATED_LINES}")
    print(f"未闭合周期: {UNCLOSED_CYCLES}")
    print(f"无单位耗时: {UNIT_UNKNOWN_LINES}")
    print(f"超长消息  : {LONG_MESSAGE_LINES}")


if __name__ == "__main__":
    main()
