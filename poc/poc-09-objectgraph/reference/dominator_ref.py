#!/usr/bin/env python3
#
# dominator_ref.py —— POC-09 交叉验证的第 ② 臂：独立第二实现
#
# 定位（P5 裁定 §2）：本文件**不得从 Rust 产品实现翻译**，也**不得复用**
# tests/fixtures/scripts/hprof-census.py 的解析器 —— 共用前端会让两条臂退化成
# 「同一个 bug 跑两遍」，交叉验证就失去意义。这里从字节起重写：HPROF 读取、
# 图构建、Lengauer-Tarjan 支配树、Retained Size 自底向上累加、最近根路径 BFS。
#
# 自身可信度来源（第 ②.5 臂，本文件内部）：对 reachable 节点数 ≤ --brute-max 的图，
# 另用**支配的定义**直接判定 —— `n 支配 m ⇔ 删掉 n 后超级根走不到 m`，
# idom(m) = dom(m)\{m} 中被其余所有支配者支配的那个（唯一最深支配者）。
# 该暴力法是 O(V·E) 每点、与 Lengauer-Tarjan 结构完全不同，两者一致才算自洽。
#
# 用法：
#   dominator_ref.py FILE.hprof [--top N] [--brute-max 4000]
#                               [--policy strong|weak-in] [--nodes id1,id2]
#                               [--yaml OUT]
# 退出码：0 通过；2 存在 LT/暴力法不一致；3 违反支配不变量；4 输入不可读。
#
# 口径声明（必须随结论一起写，否则两臂差值无法归因）：
#   - Shallow：含对象头并按 8 字节对齐（instance 头 12、array 头 16，压缩指针下）
#     —— 即 HotSpot class histogram 的口径；与「纯 payload」口径**不等价**。
#   - Retained(o)：删掉 o 后变为不可达的对象集合的 Shallow 之和（含 o 自身），
#     在超级根为唯一入口、所有边按强引用处理时成立。
#   - 引用强度：HPROF 不标注强/软/弱/虚（裁定 §5）。默认 `strong` 把全部边当强引用；
#     `weak-in` 把 java/lang/ref/* 对象的第一条出边视作可弱化边。后者是**显式输入
#     参数**而非默认值，且只作为证据、不作语义断言。
#   - 快照不证历史：本工具不输出「泄漏」结论，也不推断分配次数与调用栈（POC-04 §7.6）。
#
import argparse
import os
import re
import struct
import sys
from collections import defaultdict, deque

# ---------------------------------------------------------------- HPROF 常量
TAG_STRING = 0x01
TAG_LOAD_CLASS = 0x02
TAG_HEAP_DUMP = 0x0C
TAG_HEAP_DUMP_SEG = 0x1C
TAG_HEAP_DUMP_END = 0x2D

# root 子记录 tag -> 名称。JDK 21 真实 dump 实测只出现 4 类（见 POC-04 报告），
# 其余按 JPA-03-007 §3.4 全集登记，未识别即计入 unknown 而不是静默跳过。
SUB_ROOT = {
    0xFF: "unknown", 0x01: "jni_global", 0x02: "jni_local", 0x03: "java_frame",
    0x04: "native_stack", 0x05: "sticky_class", 0x06: "thread_block",
    0x07: "monitor_used", 0x08: "thread_object", 0x89: "interned_string",
    0x8A: "finalizing", 0x8B: "debugger", 0x8C: "reference_cleanup",
    0x8D: "vm_internal", 0x8E: "jni_monitor",
}
# obj id **之后**的尾部：'I' = 一个 identifier（宽度取 header，不得硬编码 4），
# '4' = 一个 u4（线程序号 / 帧号）。0x01 ROOT_JNI_GLOBAL 的 JNI handle 是 id，
# 0x07 ROOT_MONITOR_USED 只有 id —— 写错宽度会让整段 heap 记录从第二条起全部错位。
SUB_ROOT_TAIL = {
    0xFF: "", 0x01: "I", 0x02: "44", 0x03: "44", 0x04: "4", 0x05: "",
    0x06: "4", 0x07: "", 0x08: "44", 0x89: "", 0x8A: "", 0x8B: "",
    0x8C: "", 0x8D: "", 0x8E: "44",
}
SUB_CLASS_DUMP = 0x20
SUB_INSTANCE_DUMP = 0x21
SUB_OBJ_ARRAY_DUMP = 0x22
SUB_PRIM_ARRAY_DUMP = 0x23

BASIC_TYPE = 2
BASIC_SIZE = {4: 1, 5: 2, 6: 4, 7: 8, 8: 1, 9: 2, 10: 4, 11: 8}
BASIC_SIG = {4: "Z", 5: "C", 6: "F", 7: "D", 8: "B", 9: "S", 10: "I", 11: "J"}

SUPER = 0            # 虚拟超级根占 id 0（HPROF 里 0 恒为 null，天然不冲突）
# 口径开关：HotSpot 64 位 + 压缩 klass 指针下 instance 头 12 / array 头 16；
# 与合成件真值的「统一 16 字节固定头」口径不等价，必须显式选择而不是各算各的。
INSTANCE_HEADER = 12
ARRAY_HEADER = 16
HEADER = 12            # CLASS_DUMP（类对象）头，运行时由 --header 覆盖


def align8(n: int) -> int:
    return (n + 7) // 8 * 8


class Truncated(Exception):
    """越界即抛 —— 绝不允许静默返回 0 冒充「读到一个 0 值」。"""


class Reader:
    def __init__(self, buf, pos, end, idsize):
        self.b = buf
        self.p = pos
        self.end = end
        self.idsize = idsize

    def need(self, n):
        if self.p + n > self.end:
            raise Truncated(f"需要 {n} 字节，只剩 {self.end - self.p}")

    def u1(self):
        self.need(1)
        v = self.b[self.p]
        self.p += 1
        return v

    def u2(self):
        self.need(2)
        v = struct.unpack_from(">H", self.b, self.p)[0]
        self.p += 2
        return v

    def u4(self):
        self.need(4)
        v = struct.unpack_from(">I", self.b, self.p)[0]
        self.p += 4
        return v

    def id(self):
        self.need(self.idsize)
        if self.idsize == 4:
            v = struct.unpack_from(">I", self.b, self.p)[0]
        else:
            v = struct.unpack_from(">Q", self.b, self.p)[0]
        self.p += self.idsize
        return v

    def take(self, n):
        self.need(n)
        v = self.b[self.p:self.p + n]
        self.p += n
        return v


# ---------------------------------------------------------------- 读取器
class Hprof:
    def __init__(self, path):
        with open(path, "rb") as fh:
            self.data = fh.read()
        self.path = path
        self.notes = []
        nul = self.data.find(b"\x00")
        if nul < 0:
            raise SystemExit(f"REFUSED: {path} 没有 NUL 终止的格式标识串，不是 HPROF")
        self.format_identifier = self.data[:nul].decode("ascii", "replace")
        if not self.format_identifier.startswith("JAVA PROFILE 1.0."):
            raise SystemExit(f"REFUSED: 魔数不匹配 -> {self.format_identifier!r}")
        self.identifier_size = struct.unpack_from(">I", self.data, nul + 1)[0]
        if self.identifier_size not in (4, 8):
            raise SystemExit(f"REFUSED: identifier_size={self.identifier_size} 非法（只允许 4/8）")
        self.ts_raw = struct.unpack_from(">Q", self.data, nul + 5)[0]

        self.strings = {}
        self.class_name_id = {}
        self.segments = []
        self._walk(nul + 13)

        # 第一趟 heap 段：只收 CLASS_DUMP（布局）与各类记录的**位置**，不复制 payload。
        self.layouts = {}          # class id -> [type, ...]（本类字段类型序列）
        self.super_of = {}
        self.class_name = {}
        self.inst_size = {}
        self.positions = []        # ("instance"/"objarr"/"primarr", offset)
        self.roots = []            # [(root 类型名, obj id)]，第一趟顺手收集
        for lo, hi in self.segments:
            self._scan_classes(lo, hi)
        self.flat = {}             # class -> flattened layout（本类 → 父类 → …）
        self._second_pass()

    def _walk(self, pos):
        data = self.data
        n = len(data)
        while pos + 9 <= n:
            tag = data[pos]
            length = struct.unpack_from(">I", data, pos + 5)[0]
            start = pos + 9
            end = start + length
            if end > n:
                self.notes.append(f"truncated-record@{pos}:tag={tag:#02x}"
                                  f" declared={length} avail={n - start}")
                break
            r = Reader(data, start, end, self.identifier_size)
            if tag == TAG_STRING:
                # 顺序不可写成 `self.strings[r.id()] = r.take(...)`：
                # Python 先求右值再求下标，两次读数会互换位置、整体错位。
                sid = r.id()
                sval = bytes(r.take(length - self.identifier_size))
                self.strings[sid] = sval
            elif tag == TAG_LOAD_CLASS:
                r.u4()
                cls = r.id()
                r.u4()
                self.class_name_id[cls] = r.id()
            elif tag in (TAG_HEAP_DUMP, TAG_HEAP_DUMP_SEG):
                self.segments.append((start, end))
            pos = end

    def _scan_classes(self, lo, hi):
        r = Reader(self.data, lo, hi, self.identifier_size)
        isz = self.identifier_size
        while r.p < hi:
            t = r.u1()
            if t in SUB_ROOT:
                oid = r.id()
                self._skip_root_tail(r, t)
                self.roots.append((SUB_ROOT[t], oid))
                if oid == 0:
                    self.notes.append(f"null-root@{r.p}:tag={t:#02x}")
            elif t == SUB_CLASS_DUMP:
                self.positions.append(("class", r.p - 1))
                cls = r.id()
                r.u4()                       # stack trace serial
                sup = r.id()
                r.id(); r.id(); r.id()       # loader / signers / protection domain
                r.id(); r.id()               # reserved 1/2
                r.u4()                       # instance size（声明值，不用它算 shallow）
                cp = r.u2()
                for _ in range(cp):          # constant pool
                    r.u2()
                    bt = r.u1()
                    r.p += BASIC_SIZE.get(bt, isz) if bt != BASIC_TYPE else isz
                st = r.u2()
                for _ in range(st):          # static fields
                    r.id()
                    bt = r.u1()
                    r.p += BASIC_SIZE.get(bt, isz) if bt != BASIC_TYPE else isz
                it = r.u2()
                layout = []
                for _ in range(it):          # instance fields
                    r.id()
                    bt = r.u1()
                    layout.append(bt)
                self.layouts[cls] = layout
                self.super_of[cls] = sup
                nid = self.class_name_id.get(cls, 0)
                raw = self.strings.get(nid)
                # 名称缺失（LOAD_CLASS 指向不存在的 UTF8）必须留可见痕迹，
                # 不能退化成空串 —— 那会让直方图把所有匿名类并成同一行。
                self.class_name[cls] = (raw.decode("utf-8", "replace")
                                        if isinstance(raw, bytes)
                                        else f"<class 0x{cls:X}>")
            elif t == SUB_INSTANCE_DUMP:
                self.positions.append(("instance", r.p - 1))
                r.id(); r.u4(); r.id()
                nb = r.u4()
                r.p += nb
            elif t == SUB_OBJ_ARRAY_DUMP:
                self.positions.append(("objarr", r.p - 1))
                r.id(); r.u4()
                ne = r.u4()
                r.p += ne * self.identifier_size + self.identifier_size
            elif t == SUB_PRIM_ARRAY_DUMP:
                self.positions.append(("primarr", r.p - 1))
                r.id(); r.u4()
                ne = r.u4()
                bt = r.u1()
                r.p += ne * BASIC_SIZE.get(bt, 1)
            else:
                # 未知子记录没有长度字段 ⇒ 段内无法继续。诚实终止本段而不是猜长度。
                self.notes.append(f"unknown-subrecord@{r.p - 1}:tag={t:#02x}")
                return

    def _skip_root_tail(self, r, t):
        for ch in SUB_ROOT_TAIL[t]:
            if ch == "I":
                r.id()
            else:
                r.u4()

    def _layout_of(self, cls, seen=None):
        if cls in self.flat:
            return self.flat[cls]
        seen = seen or set()
        if cls in seen or cls not in self.layouts:
            return None
        seen.add(cls)
        out = list(self.layouts[cls])
        sup = self.super_of.get(cls, 0)
        if sup:
            sup_layout = self._layout_of(sup, seen)
            if sup_layout is None:
                return None
            out = out + sup_layout
        self.flat[cls] = out
        return out

    def _second_pass(self):
        """从位置重读记录，直接产出对象表与边表（不常驻 payload 副本）。"""
        data = self.data
        isz = self.identifier_size
        self.shallow = {SUPER: 0}
        self.cls_of = {}
        self.kind_of = {}
        self.edge_slots = defaultdict(list)   # obj -> [target] 按写入序（含重复）
        self.unresolved = 0
        for kind, off in self.positions:
            r = Reader(data, off, len(data), isz)
            t = r.u1()
            if t == SUB_CLASS_DUMP:
                # 类对象自身是一个堆对象：JPA-04-004 §5.4 要求它进对象图，
                # 否则 sticky_class root 全部指向不存在的节点，可达集被系统性低估。
                cls = r.id()
                r.u4()
                sup = r.id()
                loader = r.id()
                signers = r.id()
                protdom = r.id()
                r.id(); r.id()               # reserved1 / reserved2（策略：不计边）
                r.u4()                       # instance size
                cp = r.u2()
                for _ in range(cp):
                    r.u2()
                    bt = r.u1()
                    r.p += isz if bt == BASIC_TYPE else BASIC_SIZE.get(bt, isz)
                st = r.u2()
                statics = []
                for _ in range(st):
                    r.id()
                    bt = r.u1()
                    if bt == BASIC_TYPE:
                        statics.append(r.id())
                    else:
                        r.p += BASIC_SIZE.get(bt, 0)
                it = r.u2()
                for _ in range(it):
                    r.id(); r.u1()
                self.shallow[cls] = align8(HEADER)
                self.cls_of[cls] = cls       # 类对象的方向自己（直方图用 class_name）
                self.kind_of[cls] = "class"
                # 边策略与 golden 的 edge_policy 对齐：super / loader / signers /
                # protection domain 计入，reserved 不计入。
                self.edge_slots[cls] = [x for x in (sup, loader, signers, protdom) if x] \
                    + [x for x in statics if x]
            elif t == SUB_INSTANCE_DUMP:
                # 字段顺序：id / u4(stack serial) / class id / u4(nbytes) / body。
                oid = r.id(); r.u4(); cls = r.id()
                nb = r.u4()
                body = r.take(nb)
                self.shallow[oid] = align8(INSTANCE_HEADER + nb)
                self.cls_of[oid] = cls
                self.kind_of[oid] = "instance"
                layout = self._layout_of(cls)
                if layout is None:
                    self.unresolved += 1
                    self.cls_of[oid] = cls
                    continue
                p = 0
                for bt in layout:
                    sz = isz if bt == BASIC_TYPE else BASIC_SIZE.get(bt, 0)
                    if p + sz > nb:
                        self.notes.append(f"field-overflow@0x{oid:X}")
                        break
                    if bt == BASIC_TYPE:
                        v = (struct.unpack_from(">I", body, p)[0] if isz == 4
                             else struct.unpack_from(">Q", body, p)[0])
                        if v:
                            self.edge_slots[oid].append(v)
                    p += sz
            elif t == SUB_OBJ_ARRAY_DUMP:
                oid = r.id(); r.u4()
                ne = r.u4()
                cls = r.id()
                elems = [r.id() for _ in range(ne)]
                self.shallow[oid] = align8(ARRAY_HEADER + ne * isz)
                self.cls_of[oid] = cls
                self.kind_of[oid] = "objarr"
                self.edge_slots[oid] = [e for e in elems if e]
            elif t == SUB_PRIM_ARRAY_DUMP:
                oid = r.id(); r.u4()
                ne = r.u4()
                bt = r.u1()
                sz = BASIC_SIZE.get(bt, 1)
                r.p += ne * sz
                name = f"[{BASIC_SIG.get(bt, '?')}"
                self.shallow[oid] = align8(ARRAY_HEADER + ne * sz)
                self.cls_of[oid] = None
                self.kind_of[oid] = "primarr"
                self.prim_name = getattr(self, "prim_name", {})
                self.prim_name[oid] = name
        # 类名直方图（prim array 没有 class object，用签名行名单独成行）
        for oid, nm in getattr(self, "prim_name", {}).items():
            self.cls_of[oid] = nm

# ---------------------------------------------------------------- 图与算法
def build_graph(h, policy):
    live = set(h.shallow)
    adj = defaultdict(list)
    for src, dsts in h.edge_slots.items():
        if src not in live:
            continue
        for d in dsts:
            if d in live:
                adj[src].append(d)
    pairs = list(h.roots)
    root_ids = {oid for _, oid in pairs if oid in live}
    for rid in root_ids:
        adj[SUPER].append(rid)
    weak = set()
    if policy == "weak-in":
        # 证据式规则：java/lang/ref/* 实例的第一条出边视作可弱化（不猜语义，见文件头）。
        for src, dsts in list(adj.items()):
            cls = h.cls_of.get(src)
            name = h.class_name.get(cls) if isinstance(cls, int) else None
            if name and name.startswith("java/lang/ref/") and dsts:
                weak.add((src, dsts[0]))
    preds = defaultdict(list)
    for s, ds in adj.items():
        for d in ds:
            preds[d].append(s)
    return adj, preds, root_ids, weak, pairs


def bfs(adj, src, blocked=None):
    seen = {src}
    q = deque([src])
    while q:
        u = q.popleft()
        if u == blocked:
            continue
        for v in adj.get(u, ()):
            if v not in seen and v != blocked:
                seen.add(v)
                q.append(v)
    return seen


def dfs_order(adj, nodes, root):
    """迭代 DFS 前序（避免递归深度上限）；返回 (order, parent)。"""
    parent = {root: None}
    order = [root]
    stack = [root]
    while stack:
        u = stack[-1]
        pushed = False
        for v in adj.get(u, ()):
            if v in nodes and v not in parent:
                parent[v] = u
                order.append(v)
                stack.append(v)
                pushed = True
                break
        if not pushed:
            stack.pop()
    return order, parent


def lengauer_tarjan(adj, nodes, root):
    """JPA-04-005 §5.4 的 Lengauer-Tarjan；返回 {node: idom}，root 的 idom 为 None。"""
    order, tparent = dfs_order(adj, nodes, root)
    idx = {v: i for i, v in enumerate(order)}
    n = len(order)
    succ = [[idx[w] for w in adj.get(v, ()) if w in idx] for v in order]
    pred = [[] for _ in range(n)]
    for w in range(n):
        for x in succ[w]:
            pred[x].append(w)
    parent = [-1] * n
    for v in order[1:]:
        parent[idx[v]] = idx[tparent[v]]
    semi = list(range(n))
    label = list(range(n))
    vertex = [idx[v] for v in order]          # vertex[i] == i（DFS 前序即编号）
    ancestor = [-1] * n
    bucket = [[] for _ in range(n)]
    idom = [-1] * n

    def compress(v):
        path = []
        u = v
        while ancestor[u] != -1 and ancestor[ancestor[u]] != -1:
            path.append(u)
            u = ancestor[u]
        for x in reversed(path):
            if semi[label[ancestor[x]]] < semi[label[x]]:
                label[x] = label[ancestor[x]]
            ancestor[x] = ancestor[label[x]]

    def evaluate(v):
        if ancestor[v] == -1:
            return v
        compress(v)
        return label[v]

    for i in range(n - 1, 0, -1):
        w = i
        for v in pred[w]:
            u = evaluate(v)
            if semi[u] < semi[w]:
                semi[w] = semi[u]
        bucket[vertex[semi[w]]].append(w)
        ancestor[w] = parent[w]
        v = parent[w]
        for u in bucket[v]:
            c = evaluate(u)
            idom[u] = c if semi[c] < semi[u] else v
        bucket[v] = []
    for i in range(1, n):
        if idom[i] != vertex[semi[i]]:
            idom[i] = idom[idom[i]]
    return {order[i]: (order[idom[i]] if idom[i] >= 0 else None) for i in range(n)}


def brute_idom(adj, nodes, root):
    """按支配的**定义**判定 idom，结构上与 Lengauer-Tarjan 完全无关。

    dom(m) = { c : m 不在 G-c 中从 root 可达 }（含 m 自身与 root）。
    支配者按支配集大小严格全序（支配关系是棵树），所以
    idom(m) = argmax_{c in dom(m)\\{m}} |dom(c)| —— 支配集最大者即最深支配者。
    复杂度 O(V·(V+E))，只用于 --brute-max 以内的小图自证。
    """
    nodes = list(nodes)
    doms = {v: set(nodes) for v in nodes}
    for c in nodes:
        reach = bfs(adj, root, blocked=c)
        for m in nodes:
            # 删掉 c 后 m 仍可达 ⇒ c **不**支配 m，从支配集里剔除。
            # （写成 `m not in reach` 会把结论整个反过来。）
            if m != c and m in reach:
                doms[m].discard(c)
    idom = {}
    for m in nodes:
        strict = sorted(doms[m] - {m})
        # 支配链上的成员其支配集两两可比；取最大者。ties 用 id 兜底保证确定性。
        idom[m] = max(strict, key=lambda c: (len(doms[c]), -c)) if strict else None
    return idom


def retained_sizes(adj, idom, shallow, nodes):
    """Retained(o) = 以 o 为根的支配子树内 Shallow 之和。自底向上累加。"""
    children = defaultdict(list)
    for v, p in idom.items():
        if p is not None:
            children[p].append(v)
    retained = {v: shallow.get(v, 0) for v in nodes}
    order, _ = dfs_order({k: children[k] for k in nodes}, nodes, SUPER)
    for v in reversed(order):
        p = idom.get(v)
        if p is not None:
            retained[p] = retained.get(p, 0) + retained[v]
    return retained, children


def nearest_paths(adj, root_ids, cap=1000):
    """逐节点到最近 GC Root 的跳数 + 最短路径条数（多解显式声明）。

    方向：保留路径是 root → … → 对象（边 = "引用"），所以从 root 出发沿
    **后继** adj 做 BFS，distance 即跳数；root 自身 0 跳。
    沿前驱 preds 反向多源 BFS 是错的：那求的是"谁引用了根"，会把
    「引用了某个根本身的不可达对象」算成 1 跳保留路径 —— 假阳性。
    不可达节点因此天然不进表（调用方取到 None，不得写 0 冒充"它就是根"）。
    层内先聚合 ways 再落 hops，保证同层多个父节点全部计入最短路径条数。
    """
    hops = {}
    ways = {}
    for rid in sorted(root_ids):
        hops[rid] = 0
        ways[rid] = ways.get(rid, 0) + 1
    layer = sorted(hops)
    depth = 0
    while layer:
        depth += 1
        nxt = defaultdict(int)
        for u in layer:
            for v in adj.get(u, ()):
                if v == SUPER or v in hops:
                    continue
                nxt[v] = min(cap, nxt[v] + ways[u])
        for v, c in nxt.items():
            hops[v] = depth
            ways[v] = c
        layer = sorted(nxt)
    return hops, ways


def _scalar(tok):
    """把 YAML 标量文本转成 Python 值（只支持本文件用到的几种）。"""
    tok = tok.strip()
    if tok in ("null", "~", ""):
        return None
    # 布尔必须显式转：`if g.get("reachable")` 拿到字符串 "false" 会是真值，
    # 于是一个不可达节点被当成可达去比 idom/retained，对账整段失真。
    if tok in ("true", "True"):
        return True
    if tok in ("false", "False"):
        return False
    if tok.startswith("0x"):
        return int(tok, 16)
    if tok.startswith('"') and tok.endswith('"'):
        return tok[1:-1]
    try:
        return int(tok)
    except ValueError:
        return tok


def parse_golden(path):
    """用标准库读回 golden 的 summary / objects / paths.nodes 三段。

    不依赖 PyYAML：这台机器上有，但离线 CI 机器不保证。更关键的是
    「解析失败 → 静默当 0 条断言」会让对账假绿（P3 D-36 同族陷阱），
    所以解析不到 objects 段就直接拒绝，绝不返回空表继续比。
    """
    summary, objects, paths = {}, {}, {}
    section = None
    cur = None
    sub = None
    with open(path, encoding="utf-8") as fh:
        for raw in fh:
            line = raw.rstrip("\n")
            line = re.sub(r"\s+#.*$", "", line)   # 段标题也带行尾注释
            if not line.strip():
                continue
            head = line[:len(line) - len(line.lstrip())]
            body = line[len(head):]
            if not head and body.endswith(":"):
                section = body[:-1]
                sub = None
                cur = None
                continue
            if section == "summary" and head and ":" in body:
                k, v = body.split(":", 1)
                summary[k.strip()] = _scalar(v)
                continue
            if section == "objects":
                if body.startswith("- "):
                    cur = {}
                    k, v = body[2:].split(":", 1)
                    objects[int(v)] = cur
                    cur[k.strip()] = _scalar(v)
                elif cur is not None and head:
                    k, v = body.split(":", 1)
                    cur[k.strip()] = _scalar(v)
                continue
            if section == "paths":
                if body.strip() == "nodes:":
                    sub = "nodes"
                    cur = None
                    continue
                if sub == "nodes" and body.startswith("- "):
                    cur = {}
                    k, v = body[2:].split(":", 1)
                    paths[int(v)] = cur
                    cur[k.strip()] = _scalar(v)
                elif sub == "nodes" and cur is not None and head:
                    k, v = body.split(":", 1)
                    cur[k.strip()] = _scalar(v)
                continue
    if not objects:
        raise SystemExit(f"REFUSED: {path} 里没解析到 objects 段，对账无意义")
    return summary, objects, paths


def check_golden(golden, h, lt, ret, hops, nodes_set):
    """逐数字对账第 ① 臂（构造真值）与第 ② 臂（Lengauer-Tarjan）。

    覆盖 summary 全量 + **全部** 节点（不做 top-N 截断）的 shallow / idom /
    retained / hops。任何一项不一致都非零退出 —— 这条命令是 POC-09 的
    交叉验证证据，不是提示。
    """
    summary, objects, paths = parse_golden(golden)
    bad = 0
    kinds = defaultdict(int)
    for v in h.kind_of.values():
        kinds[{"class": "class_dumps", "instance": "instances",
               "objarr": "object_arrays", "primarr": "primitive_arrays"}[v]] += 1
    mine = {
        "objects_total": len(h.shallow) - 1,
        "instances": kinds["instances"],
        "object_arrays": kinds["object_arrays"],
        "primitive_arrays": kinds["primitive_arrays"],
        "class_dumps": kinds["class_dumps"],
        "gc_root_records": len(h.roots),
        "gc_root_objects": len({oid for _, oid in h.roots if oid in h.shallow}),
        "reference_edges": sum(len(v) for v in h.edge_slots.values()),
        "reachable_objects": len(nodes_set) - 1,
        "unreachable_objects": (len(h.shallow) - 1) - (len(nodes_set) - 1),
        "shallow_bytes_total": sum(v for k, v in h.shallow.items() if k != SUPER),
        "retained_bytes_super_root": ret.get(SUPER, 0),
    }
    for k, want in sorted(summary.items()):
        got = mine.get(k)
        if got is None:
            print(f"gold_skip|{k}（第 ② 臂未实现该口径，不做静默通过）")
            continue
        ok = got == want
        print(f"gold_{'ok' if ok else 'DIFF'}|{k} ref={got} golden={want}")
        if not ok:
            bad += 1
    ncmp = nidom = nret = nshallow = 0
    convention_only = 0
    for oid, g in sorted(objects.items()):
        if oid not in h.shallow:
            print(f"gold_diff|object 0x{oid:X} 第 ② 臂未登记")
            bad += 1
            continue
        ncmp += 1
        if g.get("shallow_bytes") != h.shallow[oid]:
            print(f"gold_diff|shallow 0x{oid:X} ref={h.shallow[oid]}"
                  f" golden={g.get('shallow_bytes')}")
            nshallow += 1
        if g.get("reachable"):
            if g.get("idom") != lt.get(oid):
                print(f"gold_diff|idom 0x{oid:X} ref={lt.get(oid)} golden={g.get('idom')}")
                nidom += 1
            if g.get("retained_bytes") != ret.get(oid):
                print(f"gold_diff|retained 0x{oid:X} ref={ret.get(oid)}"
                      f" golden={g.get('retained_bytes')}")
                nret += 1
        else:
            convention_only += 1
            # 不可达节点无支配点（JPA-04-005 §2.3）；golden 的 retained_bytes 是
            # 「不是支配树成员 ⇒ 退化为自身 shallow」的约定值，只校验该约定。
            if g.get("idom") is not None:
                print(f"gold_diff|unreachable 0x{oid:X} golden 却给了 idom")
                nidom += 1
            if g.get("retained_bytes") != h.shallow[oid]:
                print(f"gold_diff|unreachable 0x{oid:X} retained"
                      f" golden={g.get('retained_bytes')} != shallow")
                nret += 1
    nhop = 0
    for oid, g in sorted(paths.items()):
        if g.get("hops") != hops.get(oid):
            print(f"gold_diff|hops 0x{oid:X} ref={hops.get(oid)} golden={g.get('hops')}")
            nhop += 1
    print(f"gold_nodes_compared|{ncmp} unreachable_convention_only|{convention_only}")
    print(f"gold_diff_shallow|{nshallow} gold_diff_idom|{nidom}"
          f" gold_diff_retained|{nret} gold_diff_hops|{nhop}")
    bad += nshallow + nidom + nret + nhop
    print(f"GOLD-SUMMARY|{'PASS' if bad == 0 else f'FAIL diffs={bad}'}")
    return 0 if bad == 0 else 5


def main():
    ap = argparse.ArgumentParser(description="independent HPROF dominator reference")
    ap.add_argument("file")
    ap.add_argument("--top", type=int, default=10)
    ap.add_argument("--brute-max", type=int, default=4000)
    ap.add_argument("--policy", default="strong", choices=["strong", "weak-in"])
    ap.add_argument("--nodes", default=None, help="逗号分隔的对象 id，输出逐节点表")
    ap.add_argument("--yaml", default=None)
    ap.add_argument("--header", type=int, default=12,
                    help="instance/class 固定头字节数（合成件真值口径是 16）")
    ap.add_argument("--array-header", type=int, default=16,
                    help="array 固定头字节数")
    ap.add_argument("--check-golden", default=None,
                    help="与 tests/golden/memory/*.expected.yaml 逐数字对账；不一致即非零退出")
    args = ap.parse_args()

    # 口径必须在构造 Hprof 之前写入（shallow 在 __init__ 里就算完了）。
    global INSTANCE_HEADER, ARRAY_HEADER, HEADER
    INSTANCE_HEADER = HEADER = args.header
    ARRAY_HEADER = args.array_header

    if not os.path.exists(args.file):
        print(f"MISSING|{args.file}", file=sys.stderr)
        return 4
    h = Hprof(args.file)
    adj, preds, root_ids, weak, pairs = build_graph(h, args.policy)
    reach = bfs(adj, SUPER)
    nodes = sorted(reach)
    total_obj = len(h.shallow) - 1

    lt = lengauer_tarjan(adj, set(nodes), SUPER)
    ret, children = retained_sizes(adj, lt, h.shallow, set(nodes))

    print(f"ref_file|{os.path.basename(args.file)}")
    print(f"ref_identifier_size|{h.identifier_size}")
    print(f"ref_object_count|{total_obj}")
    print(f"ref_reference_edge_count|{sum(len(v) for v in h.edge_slots.values())}")
    print(f"ref_root_record_count|{len(pairs)}")
    print(f"ref_root_count|{len(root_ids)}")
    print(f"ref_reachable_object_count|{len(nodes) - 1}")
    print(f"ref_unreachable_object_count|{total_obj - (len(nodes) - 1)}")
    print(f"ref_total_shallow_bytes|{sum(v for k, v in h.shallow.items() if k != SUPER)}")
    print(f"ref_total_retained_bytes|{ret.get(SUPER, 0)}")
    print(f"ref_dominator_tree_edges|{sum(1 for v, p in lt.items() if p is not None)}")
    print(f"ref_unresolved_layout_instances|{h.unresolved}")
    # 弱引用证据集（裁定 §5）：weak-in 下被判定为可弱化的第一条出边条数。
    # strong 策略恒为 0；不打印就等于"算而不用"，第 ③ 臂无从对账。
    print(f"ref_weak_edge_count|{len(weak)}")
    print(f"ref_policy|{args.policy}")
    for note in h.notes[:10]:
        print(f"ref_note|{note}")

    # 不变量（JPA-04-005 §2.3/§5.6）：违反即非零退出，不写「看起来对」的数字
    rc = 0
    for v in nodes:
        if v == SUPER:
            continue
        if ret.get(v, 0) < h.shallow.get(v, 0):
            print(f"INVARIANT-FAIL retained<{shallow} for 0x{v:X}", file=sys.stderr)
            rc = 3
            break
    if rc == 0:
        for v in nodes:
            for c in children[v]:
                if ret[c] > ret[v]:
                    print(f"INVARIANT-FAIL child retained>parent at 0x{c:X}", file=sys.stderr)
                    rc = 3
                    break
            if rc:
                break
    print(f"ref_invariants_ok|{1 if rc == 0 else 0}")

    if len(nodes) <= args.brute_max:
        bid = brute_idom(adj, set(nodes), SUPER)
        mism = sum(1 for v, p in bid.items() if v in lt and lt[v] != p)
        print(f"ref_bruteforce_nodes|{len(bid)}")
        print(f"ref_bruteforce_mismatches|{mism}")
        print(f"ref_lt_vs_bruteforce|{'PASS' if mism == 0 else 'FAIL'}")
        if mism:
            rc = rc or 2
    else:
        print("ref_bruteforce_nodes|0")
        print(f"ref_bruteforce_mismatches|NOT_RUN")
        print(f"ref_lt_vs_bruteforce|SKIPPED reachable={len(nodes)} > --brute-max={args.brute_max}")

    print("ref_top_retained|rank,bytes,id,class")
    ranked = sorted((v for v in nodes if v != SUPER), key=lambda x: (-ret.get(x, 0), x))
    for i, v in enumerate(ranked[: args.top], 1):
        cls = h.class_name.get(h.cls_of.get(v)) or h.cls_of.get(v) or "?"
        print(f"ref_top_retained|{i},{ret[v]},{v},{cls}")

    if args.nodes:
        # 方向必须与 check_golden 一致：nearest_paths 的 docstring 明说沿 preds
        # 反向多源 BFS 求的是"谁引用了根"，会把引用根的对象算成 1 跳（假阳性）。
        hops, ways = nearest_paths(adj, root_ids)
        print("ref_node|id,shallow,retained,idom,hops,paths")
        for tok in args.nodes.split(","):
            oid = int(tok, 0)
            # 不可达对象没有支配点，Retained 按 JPA-04-005 §2.3 / golden 的口径
            # 取自身 Shallow（写 0 会让第 ② 臂与第 ① 臂在 44 个节点上"差异"，
            # 而那是口径分歧、不是算法分歧——必须消掉，否则对账表读不出真问题）。
            print(f"ref_node|{oid},{h.shallow.get(oid, 0)},{ret.get(oid, h.shallow.get(oid, 0))}, "
                  f"{lt.get(oid)},{hops.get(oid, 'NULL')},{ways.get(oid, 0)}")

    gold_rc = 0
    if args.check_golden:
        hops, ways = nearest_paths(adj, root_ids)
        gold_rc = check_golden(args.check_golden, h, lt, ret, hops, set(nodes))

    if rc == 0 and gold_rc == 0:
        print("REF-SUMMARY|PASS")
    else:
        print(f"REF-SUMMARY|FAIL rc={rc or gold_rc}")
    return rc or gold_rc


if __name__ == "__main__":
    sys.exit(main())
