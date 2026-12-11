#!/usr/bin/env python3
"""waitgraph-census.py —— Thread Dump 等待图与死锁环的**独立**清单器（无第三方依赖）。

为什么需要它（不是把 Rust 实现再抄一遍）：
  `crates/analysis-thread/src/deadlock.rs`（WP-P3-011，P6 Stage 4）会用 Rust 侧的
  等待图判死锁环。若 golden 的期望值是从那段 Rust 代码读出来的，就变成同源自证
  （风险表 R-23 的教训：JDK 工具与自研实现都不能当唯一 oracle）。本脚本按
  `JPA-02-006 §14 死锁本体` 的字面语义**独立**实现一遍：线程→锁→持有者→环，
  并把每一跳的**原文行号**打出来，供 `tests/golden/thread/*.yaml` 逐跳锚定。

判据（与规范一致，不做外推）：
  monitor 边   ：`- waiting to lock <0x…>`  → 谁 `- locked <0x…>` 同一地址，谁是持有者
  AQS 边       ：`- parking to wait for <0x…>` → 谁在 `Locked ownable synchronizers:`
                 段里列了同一地址，谁是持有者
  自环 / 重入  ：同一线程既 wait 又 hold 同一地址**不成环**（重入不是死锁）
  时间维       ：单份 dump 只能给「瞬时状态成立」，因此输出里带 `candidate=true`，
                 绝不写「长期阻塞」（`JPA-04-007 §11.2` 语义约束）

用法：
  python3 tests/fixtures/scripts/waitgraph-census.py <thread-dump.txt> [--json]
输出：
  `name|value` 词表（供 verify.sh 交叉）+ 逐跳明细（供 golden 锚定）
"""

from __future__ import annotations

import json
import re
import sys

# 线程头：`"name" #12 [pid] prio=5 ... nid=… waiting on condition  [0x…]`
HDR = re.compile(r'^"(?P<name>[^"]*)"')
WAIT_MONITOR = re.compile(r"^\s*- waiting to lock\s+<(?P<addr>0x[0-9a-f]+)>")
HELD_MONITOR = re.compile(r"^\s*- locked\s+<(?P<addr>0x[0-9a-f]+)>")
WAIT_AQS = re.compile(r"^\s*- parking to wait for\s+<(?P<addr>0x[0-9a-f]+)>")
OWNABLE_HDR = re.compile(r"^\s*Locked ownable synchronizers:")
OWNABLE_ITEM = re.compile(r"^\s*- <(?P<addr>0x[0-9a-f]+)>")
# JVM 自己的结论段（独立通道，用来交叉校验，不当唯一真值）
JVM_SECTION = re.compile(r"Found one Java-level deadlock")
JVM_HELD_BY = re.compile(r'held by "(?P<owner>[^"]+)"')
JVM_WAITING = re.compile(r'^"(?P<t>[^"]+)":.*waiting for (?:ownable synchronizer|lock)', re.M)


def parse(path: str):
    """把 dump 拆成线程块，记录每类事实的**行号**（1 起）。"""
    threads: dict[str, dict] = {}
    order: list[str] = []
    cur: str | None = None
    in_ownable = False
    with open(path, encoding="utf-8", errors="replace") as fh:
        for no, line in enumerate(fh, 1):
            m = HDR.match(line)
            if m:
                cur = m.group("name")
                if cur in threads:  # 同名线程出现在多份拼接里：保留首次出现
                    cur = None
                    in_ownable = False
                    continue
                threads[cur] = {
                    "name": cur,
                    "header_line": no,
                    "state": None,
                    "wait_monitor": None,
                    "wait_monitor_line": None,
                    "wait_aqs": None,
                    "wait_aqs_line": None,
                    "holds_monitor": [],
                    "holds_aqs": [],
                }
                order.append(cur)
                in_ownable = False
                continue
            if cur is None:
                continue
            t = threads[cur]
            st = re.search(r"java\.lang\.Thread\.State:\s*(\S+)", line)
            if st and t["state"] is None:
                t["state"] = st.group(1)
                continue
            if OWNABLE_HDR.match(line):
                in_ownable = True
                continue
            if in_ownable:
                om = OWNABLE_ITEM.match(line)
                if om:
                    t["holds_aqs"].append((om.group("addr"), no))
                    continue
                in_ownable = False  # 段结束（`- None` 或下一线程头）
            w = WAIT_MONITOR.match(line)
            if w and t["wait_monitor"] is None:
                t["wait_monitor"] = w.group("addr")
                t["wait_monitor_line"] = no
                continue
            p = WAIT_AQS.match(line)
            if p and t["wait_aqs"] is None:
                t["wait_aqs"] = p.group("addr")
                t["wait_aqs_line"] = no
                continue
            h = HELD_MONITOR.match(line)
            if h:
                t["holds_monitor"].append((h.group("addr"), no))
    return threads, order


def build_edges(threads):
    """thread → (lock, owner, kind, wait_line, owner_hold_line)。多持有者取全部（R-50 族：
    宁可报「来源冲突」也不静默取其一）。"""
    mon_owner: dict[str, list[tuple[str, int]]] = {}
    aqs_owner: dict[str, list[tuple[str, int]]] = {}
    for t in threads.values():
        for addr, line in t["holds_monitor"]:
            mon_owner.setdefault(addr, []).append((t["name"], line))
        for addr, line in t["holds_aqs"]:
            aqs_owner.setdefault(addr, []).append((t["name"], line))
    edges = []
    for t in threads.values():
        for kind, addr, wline, owners in (
            ("monitor", t["wait_monitor"], t["wait_monitor_line"], mon_owner),
            ("aqs", t["wait_aqs"], t["wait_aqs_line"], aqs_owner),
        ):
            if addr is None:
                continue
            holders = owners.get(addr, [])
            # 重入自环排除：同一线程自己持有的锁不构成边
            holders = [h for h in holders if h[0] != t["name"]]
            for owner, oline in holders:
                edges.append(
                    {
                        "from": t["name"],
                        "lock": addr,
                        "to": owner,
                        "kind": kind,
                        "wait_line": wline,
                        "owner_hold_line": oline,
                    }
                )
    return edges, mon_owner, aqs_owner


def find_cycles(edges):
    """每个线程在 wait-for 图里至多一条出边（同一地址族），按走环法找环。"""
    nxt = {}
    for e in edges:
        nxt.setdefault(e["from"], []).append(e)
    seen: set[tuple[str, ...]] = set()
    cycles = []
    for start in list(nxt):
        path, cur, used = [], start, set()
        hops = []
        while cur in nxt and cur not in used:
            used.add(cur)
            path.append(cur)
            e = nxt[cur][0]
            hops.append(e)
            cur = e["to"]
        if cur in path:  # 回到路径上的某点 → 环
            ring = path[path.index(cur) :]
            ring_hops = hops[hops.index(next(h for h in hops if h["from"] == cur)) :]
            key = tuple(sorted(ring))
            if key not in seen and len(ring) >= 2:
                seen.add(key)
                cycles.append({"threads": ring, "hops": ring_hops})
    return cycles


def jvm_declared(path: str):
    """JVM 自述的死锁对（`(thread, owner)` 集合），作交叉校验用。"""
    with open(path, encoding="utf-8", errors="replace") as fh:
        text = fh.read()
    pairs = set()
    sections = 0
    for m in JVM_SECTION.finditer(text):
        sections += 1
        tail = text[m.end() : m.end() + 4000]
        # 段落里每个线程块：`"X" ... waiting to lock <..> held by "Y"`
        for blk in re.finditer(
            r'^"(?P<t>[^"]+)".*?(?=\n"|\Z)', tail, re.S | re.M
        ):
            owners = JVM_HELD_BY.findall(blk.group(0))
            for o in owners:
                pairs.add((blk.group("t"), o))
    return sections, sorted(pairs)


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    path = sys.argv[1]
    as_json = "--json" in sys.argv
    threads, order = parse(path)
    edges, mon_owner, aqs_owner = build_edges(threads)
    cycles = find_cycles(edges)
    sections, declared = jvm_declared(path)

    metrics = {
        "thread_count": len(threads),
        "wait_for_edge_count": len(edges),
        "monitor_wait_count": sum(1 for t in threads.values() if t["wait_monitor"]),
        "aqs_wait_count": sum(1 for t in threads.values() if t["wait_aqs"]),
        "ownable_held_threads": len({n for v in aqs_owner.values() for n, _ in v}),
        "monitor_held_threads": len({n for v in mon_owner.values() for n, _ in v}),
        "deadlock_candidate_cycles": len(cycles),
        "deadlock_cycle_threads": sum(len(c["threads"]) for c in cycles),
        "deadlock_sections": sections,
        "jvm_declared_pairs": len(declared),
    }
    if as_json:
        print(json.dumps({"metrics": metrics, "cycles": cycles, "edges": edges}, ensure_ascii=False, indent=2))
        return 0
    for k, v in metrics.items():
        print(f"{k}|{v}")
    print("# cycles")
    for i, c in enumerate(cycles, 1):
        print(f"cycle[{i}] threads={'/'.join(c['threads'])}")
        for h in c["hops"]:
            print(
                f"  hop {h['from']} -{h['kind']}-> {h['lock']} -> {h['to']}"
                f" @wait_line={h['wait_line']} @owner_hold_line={h['owner_hold_line']}"
            )
        print(f"  closes_back_to {c['threads'][0]}")
    print("# jvm_declared_pairs")
    for t, o in declared:
        print(f"  {t} held_by {o}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
