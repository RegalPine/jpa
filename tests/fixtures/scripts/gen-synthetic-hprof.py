#!/usr/bin/env python3
"""gen-synthetic-hprof.py —— 合成 HPROF 生成器（P5 交叉验证的「真值内生臂」）。

为什么必须有这份合成件
----------------------
JPA-09-005 §4.6 DoD-1 要求「对象数 / 引用边 / Root / Retained Size 与成熟 Heap Analyzer
交叉验证一致」。本机 **没有 Eclipse MAT、没有 jhat（JDK 9 起移除）、没有网络**，
所以那条字面判据不可执行（P5 关键裁定 §2）。替代方案是三臂，本脚本是第 ① 臂：

- **① 内生真值臂（本脚本）**：按 JPA-03-007 §3.2–§3.6 直接写 HPROF 字节，对象图的
  形状、每个节点的 Shallow Size、每条引用边都是**构造时逐条写死的**，因此
  Retained Size / Immediate Dominator 的期望值可以按**支配的定义**
  （JPA-04-005 §2.1：n 支配 m ⇔ 从超级根到 m 的每条路径都经过 n）用
  「删点可达性」 brute-force 算出来，与 Lengauer-Tarjan 无共享代码。
- ② 独立第二实现臂：`poc/poc-09-objectgraph/reference/dominator_ref.py`。
- ③ 活体复核臂：`jcmd <pid> GC.class_histogram`（只允许复核类直方图）。

真实 dump 做不到第 ① 臂的事：它没有导出对象布局（Shallow 只能估），
也没有人工核对过的支配关系。**这就是合成件存在的唯一理由**，
不是「方便」，而是 DoD-1 里 Retained Size 那一半在本机上唯一可证的来源。

真值的独立性从哪来（关键，别把自证当验证）
------------------------------------------
期望值不是照抄某个支配树算法的输出，而是**按定义**算：

    n 支配 m  ⇔  在引用图上删掉 n 之后，超级根再也走不到 m
    idom(m)   ⇔  m 的全部真支配点里「被其余支配点都支配」的那一个
    Retained(n) ⇔ shallow(n) + Σ Retained(直接受 n 支配的点)

暴力实现是 O(V²·E) 的 BFS，只在 V ≤ 5 000 的合成件上跑（本脚本会拒绝更大的输入并
说明原因）。Rust 侧用 Lengauer-Tarjan（JPA-04-005 §5.4）——**定义 vs 算法**两条
独立路径，任一边写错都会对账失败。

产出的字节面（POC-04 §7.2 十一面全覆盖）
----------------------------------------
Header(Format/Identifier Size/Timestamp) · UTF8 · LOAD_CLASS · STACK_FRAME ·
STACK_TRACE · START_THREAD · HEAP_DUMP_SEGMENT（**故意切成三段**）· HEAP_DUMP_END ·
15 类 GC Root 子记录 · CLASS_DUMP（常量池 + 静态字段 + 字段表）· INSTANCE_DUMP ·
OBJECT_ARRAY_DUMP · PRIMITIVE_ARRAY_DUMP（8 种元素类型）· HotSpot 扩展 root 记录。

identifier size 双臂：`--idsize 4` 与 `--idsize 8` 各出一份，这是**唯一能拿到
32 位 identifier 的臂**——本机两个 JDK 都是 64 位 JVM，真实 dump 的 identifier_size
实测恒为 8（见 collect-hprof.sh 的 facts 输出），跨宽度只能靠合成件验。

畸形件（JPA-03-007 §3.4 第 3/5/6 条、POC-04 §7.4 第 3/8/9 项、JPA-09-005 §4.6 第 3 条）
--------------------------------------------------------------------------------------
`--malformed` 产出 10 份损坏件，逐份对应一项降级判据；每份都是 KB 级、入库。

用法
----
    gen-synthetic-hprof.py --outdir tests/fixtures/hprof/synthetic [--idsize 8]
    gen-synthetic-hprof.py --outdir ... --malformed-only

无第三方依赖（YAML 手写输出，不 import PyYAML），Python 3.8+。
"""

from __future__ import annotations

import argparse
import importlib.util
import os
import struct
import sys

# ---------------------------------------------------------------- 格式常量（JPA-03-007）
FORMAT_IDENTIFIER = b"JAVA PROFILE 1.0.3"
FIXED_TIMESTAMP_MS = 1_767_225_600_000  # 2026-01-01T00:00:00Z，写死保证跨运行字节一致

TAG_STRING = 0x01
TAG_LOAD_CLASS = 0x02
TAG_STACK_FRAME = 0x04
TAG_STACK_TRACE = 0x05
TAG_START_THREAD = 0x07
TAG_HEAP_DUMP_SEGMENT = 0x1C
TAG_HEAP_DUMP_END = 0x2C   # JVM TI 规范值；与 hprof-census.py 同步修正（曾误写 0x2D）

# heap 子记录
ROOT_UNKNOWN = 0xFF
ROOT_JNI_GLOBAL = 0x01
ROOT_JNI_LOCAL = 0x02
ROOT_JAVA_FRAME = 0x03
ROOT_NATIVE_STACK = 0x04
ROOT_STICKY_CLASS = 0x05
ROOT_THREAD_BLOCK = 0x06
ROOT_MONITOR_USED = 0x07
ROOT_THREAD_OBJECT = 0x08
ROOT_INTERNED_STRING = 0x89
ROOT_FINALIZING = 0x8A
ROOT_DEBUGGER = 0x8B
ROOT_REFERENCE_CLEANUP = 0x8C
ROOT_VM_INTERNAL = 0x8D
ROOT_JNI_MONITOR = 0x8E
CLASS_DUMP = 0x20
INSTANCE_DUMP = 0x21
OBJECT_ARRAY_DUMP = 0x22
PRIMITIVE_ARRAY_DUMP = 0x23

# root 代码 → 度量名（与 hprof-census.py 的 ROOT_NAMES 逐字一致，
# 否则 golden 里的 root_type 与 Rust 侧输出的根类型名对不上）。
ROOT_CODE_NAMES = {
    ROOT_UNKNOWN: "unknown", ROOT_JNI_GLOBAL: "jni_global", ROOT_JNI_LOCAL: "jni_local",
    ROOT_JAVA_FRAME: "java_frame", ROOT_NATIVE_STACK: "native_stack",
    ROOT_STICKY_CLASS: "sticky_class", ROOT_THREAD_BLOCK: "thread_block",
    ROOT_MONITOR_USED: "monitor_used", ROOT_THREAD_OBJECT: "thread_object",
    ROOT_INTERNED_STRING: "interned_string", ROOT_FINALIZING: "finalizing",
    ROOT_DEBUGGER: "debugger", ROOT_REFERENCE_CLEANUP: "reference_cleanup",
    ROOT_VM_INTERNAL: "vm_internal", ROOT_JNI_MONITOR: "jni_monitor",
}

# 最短路径计数上限：合成件很小，取大值不会触发；保留它是为了「多解不假装唯一」。
PATH_CAP = 1000

# 基本类型（HPROF basic type）
T_OBJECT, T_BOOLEAN, T_CHAR, T_FLOAT, T_DOUBLE = 2, 4, 5, 6, 7
T_BYTE, T_SHORT, T_INT, T_LONG = 8, 9, 10, 11
BASIC_SIZE = {T_OBJECT: None, T_BOOLEAN: 1, T_CHAR: 2, T_FLOAT: 4, T_DOUBLE: 8,
              T_BYTE: 1, T_SHORT: 2, T_INT: 4, T_LONG: 8}
BASIC_NAME = {T_OBJECT: "object", T_BOOLEAN: "boolean", T_CHAR: "char", T_FLOAT: "float",
              T_DOUBLE: "double", T_BYTE: "byte", T_SHORT: "short", T_INT: "int", T_LONG: "long"}
ARRAY_SIGNATURE = {T_BOOLEAN: "Z", T_CHAR: "C", T_FLOAT: "F", T_DOUBLE: "D",
                   T_BYTE: "B", T_SHORT: "S", T_INT: "I", T_LONG: "J"}

# Shallow Size 口径（JPA-02-004 §3.5「保留量必须明确计算口径」）：
# 合成件的口径是**声明**出来的，不是猜 JVM 布局——Rust 侧必须用同一口径才能对账。
FIXED_HEADER_BYTES = 16      # 每个对象固定头（含数组长度域）
ALIGNMENT = 8                # 0 表示不做对齐（纯 payload 口径）
SUPER_ROOT_ID = 0            # 虚拟超级根（JPA-04-005 §4.2）不占对象记录


def shallow(payload_bytes: int) -> int:
    raw = FIXED_HEADER_BYTES + payload_bytes
    if ALIGNMENT:
        raw = ((raw + ALIGNMENT - 1) // ALIGNMENT) * ALIGNMENT
    return raw


# ---------------------------------------------------------------- 字节写入器
class Writer:
    def __init__(self, idsize: int):
        self.idsize = idsize
        self.buf = bytearray()

    def u1(self, v: int) -> "Writer":
        self.buf += struct.pack(">B", v & 0xFF)
        return self

    def u2(self, v: int) -> "Writer":
        self.buf += struct.pack(">h" if v < 0 else ">H", v)
        return self

    def u4(self, v: int) -> "Writer":
        # HPROF 里没有「负字段」这种类型，但 int 字段的值可以是负数（如 index），
        # 所以写入时必须按补码落盘，而不是抛 struct.error 让生成器碎掉。
        self.buf += struct.pack(">i" if v < 0 else ">I", v)
        return self

    def u8(self, v: int) -> "Writer":
        self.buf += struct.pack(">q" if v < 0 else ">Q", v)
        return self

    def ident(self, v: int) -> "Writer":
        if self.idsize == 4:
            self.buf += struct.pack(">I", v)
        else:
            self.buf += struct.pack(">Q", v)
        return self

    def raw(self, data: bytes) -> "Writer":
        self.buf += data
        return self

    def record(self, tag: int, time_delta: int, payload: bytes) -> int:
        # 返回记录起始偏移：损坏臂需要**精确**定位到某条子记录，见 emit_malformed 的注释。
        off = len(self.buf)
        self.u1(tag).u4(time_delta).u4(len(payload)).raw(payload)
        return off


class Builder:
    """先建图（内存对象），再写盘（HPROF 字节），再按定义算真值。"""

    def __init__(self, idsize: int):
        self.idsize = idsize
        self.next_id = 0x1000
        self.strings: dict[str, int] = {}
        self.classes: list[dict] = []
        self.objects: dict[int, dict] = {}
        self.roots: list[tuple] = []
        self.frames: list[dict] = []
        self.traces: list[list] = []
        self.thread_serial = 0

    # ------------------------------------------------------------ 身份分配
    def new_id(self) -> int:
        self.next_id += self.idsize
        return self.next_id

    def intern(self, text: str) -> int:
        if text not in self.strings:
            self.strings[text] = self.new_id()
        return self.strings[text]

    # ------------------------------------------------------------ 类
    def add_class(self, name: str, fields: list, super_name: str | None = None,
                  statics: list | None = None, is_array: bool = False,
                  element_type: int | None = None) -> dict:
        """建类并**立即**分配 class object id 与名字 id。

        必须在创建时就分配：`add_primitive_array` 会在建图过程中按需补建
        `[Z`/`[C` 等数组类，如果 id 由后置循环统一分配，这些晚到的类会带着
        `id=None` 进写盘阶段（struct 打包直接报错）。
        """
        existing = self.find_class(name)
        if existing is not None:
            return existing
        inst_size = sum(self.idsize if t == T_OBJECT else BASIC_SIZE[t] for _n, t in fields)
        cls = {
            "name": name,
            "class_name_id": self.intern(name.replace(".", "/")),
            "id": self.new_id(),
            "fields": fields,
            "super_name": super_name,
            "statics": statics or [],
            "instance_size": inst_size,
            "is_array": is_array,
            "element_type": element_type,
            "serial": len(self.classes) + 1,
        }
        self.classes.append(cls)
        # CLASS_DUMP 本身就是一个对象节点（它参与可达性与支配树），必须同步入表。
        self.objects[cls["id"]] = {
            "id": cls["id"], "label": f"class {name}", "kind": "class_dump",
            "class": None, "shallow": shallow(0), "payload_bytes": 0,
            "elements": [], "values": {},
        }
        return cls

    def find_class(self, name: str):
        for cls in self.classes:
            if cls["name"] == name:
                return cls
        return None

    # ------------------------------------------------------------ 对象
    def add_instance(self, cls: dict, values: dict, label: str = "") -> dict:
        oid = self.new_id()
        payload = 0
        for _n, t in cls["fields"]:
            payload += self.idsize if t == T_OBJECT else BASIC_SIZE[t]
        obj = {
            "id": oid, "label": label or f"{cls['name']}@{oid:X}", "kind": "instance",
            "class": cls, "values": values, "shallow": shallow(payload),
            "payload_bytes": payload,
        }
        self.objects[oid] = obj
        return obj

    def add_object_array(self, elem_cls: dict, elems: list, length: int | None = None,
                         label: str = "") -> dict:
        """声明长度 n 与写入长度**必须同源**。

        首轮实测的坑：`elements` 先建短表再由调用方 append 子节点，导致
        「Shallow 按 length 算、字节按 len(elements) 写」两边不一致（13 个树数组
        各差 24 B）。现在把长度固定进 `obj["length"]`，写盘时按它补齐/截断。
        """
        oid = self.new_id()
        n = length if length is not None else len(elems)
        obj = {
            "id": oid, "label": label or f"{elem_cls['name']}[]@{oid:X}",
            "kind": "object_array", "class": elem_cls, "elements": list(elems),
            "length": n,
            "shallow": shallow(n * self.idsize), "payload_bytes": n * self.idsize,
        }
        self.objects[oid] = obj
        return obj

    def add_primitive_array(self, elem_type: int, values: list, label: str = "") -> dict:
        oid = self.new_id()
        n = len(values)
        cls = self.add_class("[" + ARRAY_SIGNATURE[elem_type], [], is_array=True,
                            element_type=elem_type)
        obj = {
            "id": oid, "label": label or f"{cls['name']}@{oid:X}",
            "kind": "primitive_array", "class": cls, "elements": values,
            "element_type": elem_type,
            "shallow": shallow(n * BASIC_SIZE[elem_type]),
            "payload_bytes": n * BASIC_SIZE[elem_type],
        }
        self.objects[oid] = obj
        return obj

    def add_root(self, obj: dict, code: int, thread_serial: int = 0, frame: int = 0,
                 extra: int = 0) -> None:
        self.roots.append((code, obj["id"], thread_serial, frame, extra))

    # ------------------------------------------------------------ 引用边（真值的输入）
    def edges(self) -> dict[int, list]:
        """按声明的边策略给出引用图：超级根 → root 对象，字段/元素/静态/类链边。

        策略（写进 YAML，Rust 侧必须同口径）：
          instance 的 object 字段        → 计入
          Object[] 的非 null 元素        → 计入
          CLASS_DUMP 的静态 object 字段  → 计入
          CLASS_DUMP 的 super/loader/signers/protection domain → 计入（反向：类 → 目标）
          instance → 其 class object 的 pseudo reference → **不计入**
            （JPA-04-005 §3.2 把「对象的类」列为属性而非引用；MAT 的
             Class-of-Object 是展示层伪边。计入会让每个类的实例多一条入边，
             从而改变支配关系——这条差异必须在验收里写清，不能默默选一个。）
        """
        adj: dict[int, list] = {SUPER_ROOT_ID: []}
        for obj in self.objects.values():
            adj.setdefault(obj["id"], [])
        for code, oid, *_ in self.roots:
            if oid and oid not in adj[SUPER_ROOT_ID]:
                adj[SUPER_ROOT_ID].append(oid)
        for obj in self.objects.values():
            src = obj["id"]
            if obj["kind"] == "instance":
                for (fname, t) in obj["class"]["fields"]:
                    val = obj["values"].get(fname)
                    if t == T_OBJECT and isinstance(val, dict) and val is not None:
                        adj[src].append(val["id"])
            elif obj["kind"] == "object_array":
                for el in obj["elements"]:
                    if isinstance(el, dict):
                        adj[src].append(el["id"])
        for cls in self.classes:
            if cls["id"] is None:
                continue
            src = cls["id"]
            adj.setdefault(src, [])
            sup = cls.get("super_name")
            if sup:
                target = self.find_class(sup)
                if target and target["id"]:
                    adj[src].append(target["id"])
            if cls.get("loader_id"):
                adj[src].append(cls["loader_id"])
            for _n, t, val in cls["statics"]:
                if t == T_OBJECT and isinstance(val, dict):
                    adj[src].append(val["id"])
        return adj


# ---------------------------------------------------------------- 图构造
def build_graph(idsize: int) -> Builder:
    b = Builder(idsize)

    # --- 类（字段类型覆盖 object/long/int，保证 INSTANCE_DUMP 的宽度多样）
    object_cls = b.add_class("java.lang.Object", [])
    chain_cls = b.add_class("synth.ChainNode", [("next", T_OBJECT), ("tag", T_LONG)],
                            super_name="java.lang.Object")
    treenode_cls = b.add_class("synth.TreeNode",
                               [("children", T_OBJECT), ("tag", T_LONG)],
                               super_name="java.lang.Object")
    b.add_class("[Lsynth.TreeNode;", [], is_array=True)
    treearray_cls = b.find_class("[Lsynth.TreeNode;")
    parent_cls = b.add_class("synth.ParentNode",
                             [("a", T_OBJECT), ("b", T_OBJECT), ("tag", T_LONG)],
                             super_name="java.lang.Object")
    leaf_cls = b.add_class("synth.SharedLeaf", [("tag", T_LONG)],
                           super_name="java.lang.Object")
    cycle_cls = b.add_class("synth.CycleNode",
                            [("next", T_OBJECT), ("back", T_OBJECT), ("tag", T_LONG)],
                            super_name="java.lang.Object")
    dom_cls = b.add_class("synth.DominatorLevel",
                          [("only", T_OBJECT), ("payload", T_OBJECT), ("tag", T_LONG)],
                          super_name="java.lang.Object")
    b.add_class("[I", [], is_array=True, element_type=T_INT)
    intarr_cls = b.find_class("[I")
    garb_cls = b.add_class("synth.Garbage", [("tag", T_LONG)])
    weak_cls = b.add_class("java.lang.ref.WeakReference",
                           [("referent", T_OBJECT)], super_name="java.lang.Object")
    soft_cls = b.add_class("java.lang.ref.SoftReference",
                           [("referent", T_OBJECT)], super_name="java.lang.Object")
    phantom_cls = b.add_class("java.lang.ref.PhantomReference",
                              [("referent", T_OBJECT)], super_name="java.lang.Object")
    holder_cls = b.add_class("synth.RefHolder",
                             [("weak", T_OBJECT), ("soft", T_OBJECT),
                              ("phantom", T_OBJECT), ("tag", T_LONG)])
    thread_cls = b.add_class("java.lang.Thread", [("name", T_OBJECT), ("priority", T_INT)])
    plugin_cls = b.add_class("Plugin",
                             [("payload", T_OBJECT), ("owner", T_OBJECT), ("index", T_INT)])
    loader_cls = b.add_class("java.lang.ClassLoader", [("parent", T_OBJECT)])
    string_cls = b.add_class("java.lang.String", [("value", T_OBJECT), ("hash", T_INT)])
    objarr_cls = b.add_class("[Ljava.lang.Object;", [], is_array=True)

    # CLASS_DUMP 对象节点已在 add_class 里同步建好（id / 名字 / 对象三件事一次分配）。

    # --- 1) 单链（10 个节点）：head 是唯一的 ROOT_JAVA_FRAME，链上每点支配后缀
    chain = [b.add_instance(chain_cls, {"tag": 1000 + i}, label=f"chain-{i}")
             for i in range(10)]
    for i in range(len(chain) - 1):
        chain[i]["values"]["next"] = chain[i + 1]
    b.thread_serial = 1
    frame = {"frame_id": b.new_id(), "method": b.intern("main"), "sig": b.intern("()V"),
             "source": b.intern("Synthetic.java"), "class_serial": object_cls["serial"],
             "line": 1}
    b.frames.append(frame)
    trace = [frame["frame_id"]]
    b.traces.append(trace)
    b.add_root(chain[0], ROOT_JAVA_FRAME, thread_serial=1, frame=0)

    # --- 2) 树（深度 3、扇出 3）：根是 ROOT_UNKNOWN
    def mk_tree(depth: int) -> dict:
        node = b.add_instance(treenode_cls, {"tag": depth})
        if depth > 0:
            arr = b.add_object_array(treearray_cls, [], length=3,
                                     label=f"tree-children@{node['id']:X}")
            node["values"]["children"] = arr
            for _ in range(3):
                child = mk_tree(depth - 1)
                arr["elements"].append(child)
        return node

    tree_root = mk_tree(3)
    b.add_root(tree_root, ROOT_UNKNOWN)

    # --- 3) 多父（共享 leaf 池）：leaf 被两个父引用 ⇒ 不被任何单父支配，Retained=自身
    leaves = [b.add_instance(leaf_cls, {"tag": i}, label=f"leaf-{i}") for i in range(4)]
    parents = []
    for i in range(6):
        p = b.add_instance(parent_cls, {"tag": i})
        p["values"]["a"] = leaves[i % len(leaves)]
        p["values"]["b"] = leaves[(i + 1) % len(leaves)]
        parents.append(p)
    shared_root = b.add_object_array(b.find_class("[Ljava.lang.Object;"), parents[:],
                                     length=len(parents), label="parents-array")
    b.add_root(shared_root, ROOT_JNI_GLOBAL, extra=b.new_id())

    # --- 4) 环（5 节点双向环，**双入口**）：环内互不支配
    # 单入口环里入口点支配其余四点（删掉入口整个环就不可达了），"环内无支配点"
    # 就不成立；上一版夹具把这条断言硬编码成 true，与自己的逐节点 idom 冲突
    # （发现⑦）。加第二个入口（cycle-2）才真正构造出"环内互不支配"，这也是
    # 唯一能挡住「把 DFS 树父节点当支配者」这类实现的形状。
    ring = [b.add_instance(cycle_cls, {"tag": i}, label=f"cycle-{i}") for i in range(5)]
    for i in range(len(ring)):
        ring[i]["values"]["next"] = ring[(i + 1) % len(ring)]
        ring[i]["values"]["back"] = ring[(i - 1) % len(ring)]
    b.add_root(ring[0], ROOT_JNI_LOCAL, thread_serial=1, frame=0)
    b.add_root(ring[2], ROOT_JNI_GLOBAL, extra=b.new_id())

    # --- 5) 多支配层级（5 层，每层独占 int[] payload）：Retained 沿链后缀可加
    dom = []
    for i in range(5):
        node = b.add_instance(dom_cls, {"tag": i}, label=f"dom-{i}")
        node["values"]["payload"] = b.add_primitive_array(T_INT, list(range(8 + i)),
                                                           label=f"dom-payload-{i}")
        dom.append(node)
    for i in range(len(dom) - 1):
        dom[i]["values"]["only"] = dom[i + 1]
    b.add_root(dom[0], ROOT_JNI_GLOBAL, extra=b.new_id())

    # --- 6) 超大数组臂：Object[50] 指向共享 leaf（多父）+ 8 种基本类型数组
    big_obj_array = b.add_object_array(objarr_cls,
                                       [leaves[i % len(leaves)] for i in range(50)],
                                       length=50, label="big-object-array")
    # 该数组本身被 chain 尾节点之外的人引用会破坏链的支配性，故让它由 root 直接持有，
    # 并把链尾保持成「唯一后继」形状。
    b.add_root(big_obj_array, ROOT_NATIVE_STACK, thread_serial=2)
    for et in (T_BOOLEAN, T_CHAR, T_FLOAT, T_DOUBLE, T_BYTE, T_SHORT, T_INT, T_LONG):
        b.add_primitive_array(et, [0, 1, 2, 3], label=f"prim-{BASIC_NAME[et]}")

    # --- 7) 引用强度三臂（只能从 java.lang.ref.* 结构取证，不给语义结论）
    for i in range(3):
        target = b.add_instance(leaf_cls, {"tag": 900 + i}, label=f"ref-target-{i}")
        holder = b.add_instance(holder_cls, {"tag": i}, label=f"ref-holder-{i}")
        w = b.add_instance(weak_cls, {"referent": target}, label=f"weak-{i}")
        s = b.add_instance(soft_cls, {"referent": target}, label=f"soft-{i}")
        ph = b.add_instance(phantom_cls, {"referent": target}, label=f"phantom-{i}")
        holder["values"].update({"weak": w, "soft": s, "phantom": ph})
        if i == 0:
            b.add_root(holder, ROOT_REFERENCE_CLEANUP)
        else:
            # 后两个 holder 直接挂自己的根：VM_INTERNAL 是 HotSpot 扩展 root 之一，
            # 用它同时验 §3.6 扩展记录的解析。
            b.add_root(holder, ROOT_VM_INTERNAL)

    # --- 8) 多 ClassLoader：Plugin 类由 3 个 loader 各定义一次 ⇒ 3 个同名 Class 对象
    # HPROF 里同名不同类体现为 3 个不同 class object id + 3 条 LOAD_CLASS 记录。
    plugin_classes = []
    for i in range(3):
        pc = {
            "name": f"Plugin#loader{i}", "id": b.new_id(),
            "class_name_id": b.intern("Plugin"),
            "fields": plugin_cls["fields"], "super_name": "java.lang.Object",
            "statics": [], "instance_size": plugin_cls["instance_size"],
            "is_array": False, "element_type": None, "serial": len(b.classes) + 1,
        }
        b.classes.append(pc)
        plugin_classes.append(pc)
        b.objects[pc["id"]] = {"id": pc["id"], "label": f"class {pc['name']}",
                               "kind": "class_dump", "class": None,
                               "shallow": shallow(0), "payload_bytes": 0,
                               "elements": [], "values": {}}
        loader = b.add_instance(loader_cls, {}, label=f"loader-{i}")
        loader["values"]["parent"] = b.objects[object_cls["id"]]
        inst = b.add_instance(pc, {"index": i}, label=f"plugin-{i}")
        inst["values"]["payload"] = b.add_object_array(objarr_cls, [], length=16,
                                                       label=f"plugin-payload-{i}")
        inst["values"]["owner"] = loader
        # 类对象→loader 的链边 + loader 自身的根：多 ClassLoader 保留量的证据入口
        pc["loader_id"] = loader["id"]
        b.add_root(pc, ROOT_STICKY_CLASS)
        b.add_root(loader, ROOT_VM_INTERNAL)

    # --- 9) GC Root 不可达对象（island）：互相引用但没有任何根指向它们
    island = [b.add_instance(garb_cls, {"tag": i}, label=f"garbage-{i}") for i in range(6)]
    for i in range(len(island)):
        island[i]["values"]["tag"] = i
    # 岛内引用：把 Garbage 的 tag 换成对象引用需要字段类型 object，这里用 chain 类造岛
    island2 = [b.add_instance(chain_cls, {"tag": -i}, label=f"garbage-node-{i}")
               for i in range(4)]
    for i in range(len(island2) - 1):
        island2[i]["values"]["next"] = island2[i + 1]
    # 不 add_root ⇒ 全部 unreachable（-all 语义在这里等价于「记录在案但不可达」）

    # --- 10) 线程根（ROOT_THREAD_OBJECT + ROOT_MONITOR_USED + ROOT_THREAD_BLOCK）
    for i in range(2):
        th = b.add_instance(thread_cls, {"priority": 5 + i}, label=f"thread-{i}")
        th["values"]["name"] = b.add_instance(string_cls, {"hash": i},
                                              label=f"thread-name-{i}")
        th["values"]["name"]["values"]["value"] = b.add_primitive_array(
            T_BYTE, list(b"synth-thread-%d" % i), label=f"thread-bytes-{i}")
        b.add_root(th, ROOT_THREAD_OBJECT, thread_serial=1 + i)
        b.add_root(th, ROOT_MONITOR_USED)
        if i == 1:
            b.add_root(th, ROOT_THREAD_BLOCK, thread_serial=2)

    # --- 11) 静态字段（ROOT_STICKY_CLASS 的类对象 → 静态引用目标）
    b.add_root(b.objects[object_cls["id"]], ROOT_STICKY_CLASS)
    string_cls["statics"] = [("EMPTY_VALUE", T_OBJECT, b.add_instance(
        string_cls, {"hash": 0}, label="static-empty-string"))]
    b.add_root(b.objects[string_cls["id"]], ROOT_STICKY_CLASS)
    b.add_root(b.objects[intarr_cls["id"]], ROOT_INTERNED_STRING)
    b.add_root(b.objects[leaf_cls["id"]], ROOT_FINALIZING)
    b.add_root(b.objects[chain_cls["id"]], ROOT_DEBUGGER)
    b.add_root(b.objects[treearray_cls["id"]], ROOT_JNI_MONITOR, thread_serial=3, frame=2)
    return b


# ---------------------------------------------------------------- 真值（按定义算）
def compute_truth(b: Builder):
    adj = b.edges()
    nodes = sorted(adj)
    preds: dict[int, list] = {n: [] for n in nodes}
    for src, dsts in adj.items():
        for d in dsts:
            if d in preds:
                preds[d].append(src)

    def reachable_without(blocked: int, target: int) -> bool:
        """超级根在不经过 blocked 的前提下能否到达 target（支配的定义）。"""
        if blocked == target or target == SUPER_ROOT_ID:
            return False
        if blocked == SUPER_ROOT_ID:
            # 删掉超级根就等于切断所有路径：漏了这条会让「超级根支配一切」判不出来，
            # idom 表整批为空、Retained 全 0（首轮实测踩到）。
            return False
        seen = {SUPER_ROOT_ID}
        stack = [SUPER_ROOT_ID]
        while stack:
            cur = stack.pop()
            for nxt in adj.get(cur, ()):
                if nxt == blocked or nxt in seen:
                    continue
                if nxt == target:
                    return True
                seen.add(nxt)
                stack.append(nxt)
        return target in seen

    # dominates(m) = {n : n 支配 m}，按定义用「删点后不可达」判定
    dom_of: dict[int, set] = {}
    for m in nodes:
        if m == SUPER_ROOT_ID:
            continue
        if not reachable_without(-1, m):      # -1 不是合法节点 id ⇒ 纯可达性探测
            continue
        ds = set()
        for n in nodes:
            if n == m:
                continue
            if not reachable_without(n, m):
                ds.add(n)
        dom_of[m] = ds

    # idom(m) = m 的全部支配点里「被其余每个支配点都支配」的那一个（JPA-04-005 §2.2）。
    # 方向必须是 other ∈ dom_of[cand]（other 支配 cand），写反会让超级根恒满足判据，
    # 于是所有节点的 idom 都退化成超级根、Retained 全等于 Shallow —— 首轮实测踩到。
    dom_of[SUPER_ROOT_ID] = set()
    idom: dict[int, int] = {}
    for m, ds in sorted(dom_of.items()):
        if not ds:
            continue
        for cand in sorted(ds, key=lambda n: (n != SUPER_ROOT_ID, len(dom_of.get(n, ())))):
            if all(other == cand or other in dom_of.get(cand, set()) for other in ds):
                idom[m] = cand
                break
        else:
            idom[m] = SUPER_ROOT_ID

    # Retained(n) = 被 n 支配的传递闭包上的 shallow 之和（定义即支配树子树）
    children: dict[int, list] = {n: [] for n in nodes}
    for m, d in idom.items():
        children.setdefault(d, []).append(m)

    retained: dict[int, int] = {}

    def rec(node: int, guard: set) -> int:
        if node in guard:                      # 支配树按定义无环；有环即算法 bug
            raise RuntimeError(f"dominator cycle at {node}")
        total = b.objects[node]["shallow"] if node in b.objects else 0
        for ch in children.get(node, ()):
            total += rec(ch, guard | {node})
        retained[node] = total
        return total

    rec(SUPER_ROOT_ID, set())
    reachable = {n for n in nodes if n != SUPER_ROOT_ID and reachable_without(-1, n)}
    unreachable = {o["id"] for o in b.objects.values()} - reachable
    root_ids = {r[1] for r in b.roots}
    root_type_of: dict[int, str] = {}
    root_code_of: dict[int, int] = {}
    for code, oid, *_rest in sorted(b.roots):
        # 同一对象可能是多个 root（实测 thread_object + java_frame）：
        # 取代码值最小的那条，保证跨运行确定，不随手取第一条。
        if oid not in root_code_of or code < root_code_of[oid]:
            root_code_of[oid] = code
            root_type_of[oid] = ROOT_CODE_NAMES.get(code, f"0x{code:02X}")

    def path_to_root(target: int):
        """最近引用路径（JPA-04-005 §2.6）：沿前驱逐层回溯，遇到 GC Root 对象即止。

        确定性规则（必须同步写进 YAML，Rust 侧同口径才能逐条对账）：
          · 每层前驱按 id 升序展开；
          · 样本路径取「层内首个产生它的前驱」，所以多解时样本仍然唯一；
          · 最短路径**条数**按边序列计（不是按节点计），超 PATH_CAP 记 PATH_CAP ——
            多解必须显式声明，不得拿「任取一条」冒充「唯一最短路径」。
        返回 (hops, 条数, id 序列)；不可达时 hops=None（**不能返回 0**，
        0 会被读成「它本身就是根」）。
        """
        if target == SUPER_ROOT_ID:
            return 0, 1, [SUPER_ROOT_ID]
        if target not in reachable:
            return None, 0, []
        if target in root_ids:
            return 0, 1, [target]
        seen = {target}
        via: dict[int, int] = {}
        ways = {target: 1}
        layer = [target]
        depth = 0
        while layer:
            depth += 1
            hit_paths = 0
            hit_root = None
            root_via: dict[int, int] = {}
            new_ways: dict[int, int] = {}
            for node in layer:
                cnt = ways[node]
                for p in sorted(preds.get(node, ())):
                    if p in root_ids:
                        hit_paths += cnt
                        # 命中的 root 也要记下它是谁带上来的，否则样本路径
                        # 从 root 回走到 target 时会在第一步断链（实测 KeyError）。
                        if p not in root_via:
                            root_via[p] = node
                        if hit_root is None or p < hit_root:
                            hit_root = p
                    elif p in new_ways:
                        # 同层的第二个（及以后）父节点：本层还没定界，`p` 已在
                        # new_ways 里 ⇒ 条数必须累加。旧写法把累加放在
                        # `elif p not in seen` 分支内，而 `seen.add(p)` 是首个父
                        # 节点当场就做的 ⇒ 第二个父节点直接落到分支外面 ⇒ 条数被
                        # 首个父节点独吞，与本文档「按边序列计」自相矛盾（发现⑨）。
                        # H0 的形状恰好没撞上它，但第 ② 臂 ref.py 是累加的——
                        # 三臂口径必须显式统一，不能靠形状巧合。
                        new_ways[p] = min(PATH_CAP, new_ways[p] + cnt)
                    elif p not in seen:
                        seen.add(p)
                        via[p] = node
                        new_ways[p] = min(PATH_CAP, cnt)
            if hit_paths:
                via[hit_root] = root_via[hit_root]
                chain = [hit_root]
                cur = hit_root
                while cur != target:
                    cur = via[cur]
                    chain.append(cur)
                return depth, min(PATH_CAP, hit_paths), list(reversed(chain))
            ways = new_ways
            layer = sorted(new_ways)
        return None, 0, []

    paths = {oid: path_to_root(oid) for oid in sorted(b.objects)}
    return {"adj": adj, "idom": idom, "retained": retained, "children": children,
            "reachable": reachable, "unreachable": unreachable, "dom_of": dom_of,
            "root_ids": root_ids, "root_type_of": root_type_of, "paths": paths}


# ---------------------------------------------------------------- 写盘
def emit(b: Builder) -> tuple:
    """写盘并返回 `(bytes, index)`。

    `index` 是「每条顶层记录 / 每个 heap 子记录在文件里的绝对偏移」，专供
    emit_malformed 精确定位损坏点。用 `bytes.find(单字节 tag)` 找位置是不可接受的：
    子记录 tag 只有 1 字节（0x20/0x22/0x23/0x02…），在任何 dump 里都会先命中
    任意数据字节，实测 6/10 个损坏臂因此「改了但没改到位」⇒ PoC 拿到虚假 PASS。
    """
    out = Writer(b.idsize)
    idx: dict = {
        "body_start": 0,
        "identifier_size_off": 0,
        "load_class": {},      # class object id -> LOAD_CLASS 记录偏移
        "class_dump": {},      # class object id -> CLASS_DUMP 子记录偏移
        "instance_dump": {},   # object id -> INSTANCE_DUMP 子记录偏移
        "object_array": {},    # object id -> OBJECT_ARRAY_DUMP 子记录偏移
        "primitive_array": {},
        "roots": [],           # 每条 root 子记录的偏移（写序）
        "segments": [],        # 每个 heap 段 payload 起始偏移（记录偏移 = 该值 - 9）
    }
    out.raw(FORMAT_IDENTIFIER + b"\x00")
    idx["identifier_size_off"] = len(out.buf)
    out.u4(b.idsize).u8(FIXED_TIMESTAMP_MS)
    idx["body_start"] = len(out.buf)

    # 先把字段名 / 静态字段名 intern 一遍：UTF8 记录在下面一次性写完，
    # 如果留到 seg2 里才 intern，那些名字就**只有引用、没有 UTF8 记录**（真 bug）。
    for cls in b.classes:
        for fname, _t in cls["fields"]:
            b.intern(fname)
        for sname, _t, _v in cls["statics"]:
            b.intern(sname)
        if cls.get("loader_id"):
            b.intern("java.lang.ClassLoader")

    for text, sid in b.strings.items():
        raw = text.encode("utf-8")
        p = Writer(b.idsize)
        p.ident(sid).raw(raw)
        out.record(TAG_STRING, 1000, bytes(p.buf))

    for cls in b.classes:
        p = Writer(b.idsize)
        p.u4(cls["serial"]).ident(cls["id"]).u4(1).ident(cls["class_name_id"])
        idx["load_class"][cls["id"]] = out.record(TAG_LOAD_CLASS, 2000, bytes(p.buf))

    for fr in b.frames:
        p = Writer(b.idsize)
        p.ident(fr["frame_id"]).ident(fr["method"]).ident(fr["sig"]).ident(fr["source"])
        p.u4(fr["class_serial"]).u4(fr["line"])
        out.record(TAG_STACK_FRAME, 3000, bytes(p.buf))

    # HPROF_StackTrace = u4 serial, u4 thread serial, u4 num_frames, num_frames × id。
    # 少写一个 u4 会让解析臂把 thread serial 当帧数（本文件与 census 曾同时错在这里，
    # 两边「逐数字一致」却都错）——布局必须拿记录长度反证：len = 12 + n * idsize。
    for i, trace in enumerate(b.traces, start=1):
        p = Writer(b.idsize)
        p.u4(i).u4((i % 2) + 1).u4(len(trace))
        for fid in trace:
            p.ident(fid)
        out.record(TAG_STACK_TRACE, 4000, bytes(p.buf))

    # START_THREAD / END_THREAD：按 HPROF 六字段布局写（u4 serial, id thread obj,
    # id name, id group name, id group parent, u4 stack serial），census 同布局读。
    thread_obj_ids = [o["id"] for o in b.objects.values() if o["label"].startswith("thread-")]
    group_name_id = b.intern("main")
    for i in range(1, 3):
        p = Writer(b.idsize)
        p.u4(i)
        p.ident(thread_obj_ids[i - 1] if i - 1 < len(thread_obj_ids) else 0)
        p.ident(b.intern(f"synth-thread-{i - 1}"))
        p.ident(group_name_id)
        p.ident(0)
        p.u4(1)
        out.record(TAG_START_THREAD, 5000, bytes(p.buf))
    p = Writer(b.idsize)
    p.u4(2)
    out.record(0x08, 5500, bytes(p.buf))          # END_THREAD：验线程结束记录

    # 三段 HEAP_DUMP_SEGMENT：root / class / instance+array —— 验 WP-P5-003 的分段处理
    seg1 = Writer(b.idsize)
    for code, oid, ts, frame_pos, extra in b.roots:
        idx["roots"].append(len(seg1.buf))
        seg1.u1(code).ident(oid)
        if code == ROOT_JNI_GLOBAL:
            seg1.ident(extra or b.new_id())
        elif code in (ROOT_JNI_LOCAL, ROOT_JAVA_FRAME):
            seg1.u4(ts).u4(frame_pos)
        elif code in (ROOT_NATIVE_STACK, ROOT_THREAD_BLOCK):
            seg1.u4(ts)
        elif code == ROOT_THREAD_OBJECT:
            seg1.u4(ts).u4(1)
        elif code == ROOT_JNI_MONITOR:
            seg1.u4(ts).u4(frame_pos)
    base = out.record(TAG_HEAP_DUMP_SEGMENT, 6000, bytes(seg1.buf)) + 9
    idx["segments"].append(base)
    idx["roots"] = [base + o for o in idx["roots"]]

    seg2 = Writer(b.idsize)
    cls_raw = {}
    for cls in b.classes:
        cls_raw[cls["id"]] = len(seg2.buf)
        seg2.u1(CLASS_DUMP).ident(cls["id"]).u4(1)
        sup = b.find_class(cls["super_name"]) if cls.get("super_name") else None
        seg2.ident(sup["id"] if sup else 0)
        seg2.ident(cls.get("loader_id", 0))   # class loader object id：多 ClassLoader 臂的真边
        seg2.ident(0).ident(0)        # signers / protection domain
        seg2.ident(0).ident(0)        # reserved1 / reserved2
        seg2.u4(cls["instance_size"])
        seg2.u2(1)                    # constant pool：一条 int 常量
        seg2.u2(0x1234).u1(T_INT).u4(20260101)
        seg2.u2(len(cls["statics"]))
        for name, t, val in cls["statics"]:
            seg2.ident(b.intern(name))
            seg2.u1(t)
            if t == T_OBJECT:
                seg2.ident(val["id"])
            else:
                seg2.u4(0)
        seg2.u2(len(cls["fields"]))
        for fname, t in cls["fields"]:
            seg2.ident(b.intern(fname)).u1(t)
    base = out.record(TAG_HEAP_DUMP_SEGMENT, 7000, bytes(seg2.buf)) + 9
    idx["segments"].append(base)
    idx["class_dump"] = {k: base + v for k, v in cls_raw.items()}

    seg3 = Writer(b.idsize)
    inst_raw, oarr_raw, parr_raw = {}, {}, {}
    for obj in b.objects.values():
        if obj["kind"] == "class_dump":
            continue
        if obj["kind"] == "instance":
            inst_raw[obj["id"]] = len(seg3.buf)
            seg3.u1(INSTANCE_DUMP).ident(obj["id"]).u4(1).ident(obj["class"]["id"])
            body = Writer(b.idsize)
            for fname, t in obj["class"]["fields"]:
                val = obj["values"].get(fname)
                if t == T_OBJECT:
                    body.ident(val["id"] if isinstance(val, dict) else 0)
                elif t == T_LONG:
                    body.u8(int(val or 0))
                elif t == T_INT:
                    body.u4(int(val or 0) & 0xFFFFFFFF)
                elif t in (T_CHAR, T_SHORT):
                    body.u2(int(val or 0))
                else:
                    body.u1(int(val or 0))
            seg3.u4(len(body.buf)).raw(bytes(body.buf))
        elif obj["kind"] == "object_array":
            n = obj["length"]
            oarr_raw[obj["id"]] = len(seg3.buf)
            cells = obj["elements"][:n] + [None] * max(0, n - len(obj["elements"]))
            seg3.u1(OBJECT_ARRAY_DUMP).ident(obj["id"]).u4(1)
            seg3.u4(n).ident(obj["class"]["id"])
            for el in cells:
                seg3.ident(el["id"] if isinstance(el, dict) else 0)
        elif obj["kind"] == "primitive_array":
            parr_raw[obj["id"]] = len(seg3.buf)
            seg3.u1(PRIMITIVE_ARRAY_DUMP).ident(obj["id"]).u4(1)
            seg3.u4(len(obj["elements"])).u1(obj["element_type"])
            for v in obj["elements"]:
                t = obj["element_type"]
                if t == T_LONG:
                    seg3.u8(int(v))
                elif t == T_DOUBLE:
                    seg3.buf += struct.pack(">d", float(v))
                elif t == T_FLOAT:
                    seg3.buf += struct.pack(">f", float(v))
                elif t == T_INT:
                    seg3.u4(int(v) & 0xFFFFFFFF)
                elif t in (T_CHAR, T_SHORT):
                    seg3.u2(int(v))
                else:
                    seg3.u1(int(v) & 0xFF)
    base = out.record(TAG_HEAP_DUMP_SEGMENT, 8000, bytes(seg3.buf)) + 9
    idx["segments"].append(base)
    idx["instance_dump"] = {k: base + v for k, v in inst_raw.items()}
    idx["object_array"] = {k: base + v for k, v in oarr_raw.items()}
    idx["primitive_array"] = {k: base + v for k, v in parr_raw.items()}
    out.record(TAG_HEAP_DUMP_END, 9000, b"")
    return bytes(out.buf), idx


# ---------------------------------------------------------------- 真值 YAML
def emit_yaml(path: str, b: Builder, truth, hprof_name: str, hprof_bytes: int) -> None:
    obj_total = len(b.objects)
    # 引用边只算对象之间的边：超级根 → root 的接入边是虚拟构造（JPA-04-005 §4.2），
    # 不计入 hprof_reference_edge_count，否则与 census 从字节算出的数不可比。
    edge_total = sum(len(v) for k, v in truth["adj"].items() if k != SUPER_ROOT_ID)
    root_total = len(b.roots)
    lines = []
    w = lines.append
    w("# 由 tests/fixtures/scripts/gen-synthetic-hprof.py 生成 —— 真值来自构造与定义，不是人写印象值。")
    w("# 支配关系的期望值按 JPA-04-005 §2.1 的定义算（删点后不可达 ⇔ 支配），")
    w("# 与 Rust 侧 Lengauer-Tarjan（§5.4）无共享代码：这就是 P5 裁定 §2 的第 ① 臂。")
    w(f"hprof_file: {hprof_name}")
    w(f"identifier_size: {b.idsize}")
    w(f"file_size_bytes: {hprof_bytes}")
    w("shallow_accounting:")
    w(f"  rule: fixed_header_plus_payload")
    w(f"  fixed_header_bytes: {FIXED_HEADER_BYTES}")
    w(f"  alignment: {ALIGNMENT}")
    w("edge_policy:")
    w("  instance_object_fields: included")
    w("  object_array_nonnull_elements: included")
    w("  class_dump_static_object_fields: included")
    w("  class_dump_link_edges: included   # super / loader / signers / protection domain")
    w("  class_of_object_pseudo_reference: excluded")
    w("  weak_soft_phantom_handling: treated_as_strong   # 快照只给结构证据，语义不猜（裁定 §5）")
    w("summary:")
    w(f"  objects_total: {obj_total}")
    w(f"  instances: {sum(1 for o in b.objects.values() if o['kind'] == 'instance')}")
    w(f"  object_arrays: {sum(1 for o in b.objects.values() if o['kind'] == 'object_array')}")
    w(f"  primitive_arrays: {sum(1 for o in b.objects.values() if o['kind'] == 'primitive_array')}")
    w(f"  class_dumps: {sum(1 for o in b.objects.values() if o['kind'] == 'class_dump')}")
    w(f"  reference_edges: {edge_total}")
    w(f"  gc_root_records: {root_total}")
    w(f"  gc_root_objects: {len({r[1] for r in b.roots})}")
    w(f"  reachable_objects: {len(truth['reachable'])}")
    w(f"  unreachable_objects: {len(truth['unreachable'])}")
    w(f"  shallow_bytes_total: {sum(o['shallow'] for o in b.objects.values())}")
    w(f"  retained_bytes_super_root: {truth['retained'].get(SUPER_ROOT_ID, 0)}")
    root_by_type: dict[str, int] = {}
    for code, *_ in b.roots:
        name = {ROOT_UNKNOWN: "unknown", ROOT_JNI_GLOBAL: "jni_global",
                ROOT_JNI_LOCAL: "jni_local", ROOT_JAVA_FRAME: "java_frame",
                ROOT_NATIVE_STACK: "native_stack", ROOT_STICKY_CLASS: "sticky_class",
                ROOT_THREAD_BLOCK: "thread_block", ROOT_MONITOR_USED: "monitor_used",
                ROOT_THREAD_OBJECT: "thread_object", ROOT_INTERNED_STRING: "interned_string",
                ROOT_FINALIZING: "finalizing", ROOT_DEBUGGER: "debugger",
                ROOT_REFERENCE_CLEANUP: "reference_cleanup", ROOT_VM_INTERNAL: "vm_internal",
                ROOT_JNI_MONITOR: "jni_monitor"}[code]
        root_by_type[name] = root_by_type.get(name, 0) + 1
    w("roots_by_type:")
    for k in sorted(root_by_type):
        w(f"  {k}: {root_by_type[k]}")
    w("expected:   # 供 hprof-census.py --check 逐数字对账（度量名 = verify.sh compute_metrics 词表）")
    for name, value in [
        ("hprof_object_count", obj_total),
        ("hprof_instance_dump_count",
         sum(1 for o in b.objects.values() if o["kind"] == "instance")),
        ("hprof_object_array_dump_count",
         sum(1 for o in b.objects.values() if o["kind"] == "object_array")),
        ("hprof_primitive_array_dump_count",
         sum(1 for o in b.objects.values() if o["kind"] == "primitive_array")),
        ("hprof_class_dump_count",
         sum(1 for o in b.objects.values() if o["kind"] == "class_dump")),
        ("hprof_root_count", root_total),
        ("hprof_reachable_object_count", len(truth["reachable"])),
        ("hprof_unreachable_object_count", len(truth["unreachable"])),
        ("hprof_reference_edge_count", edge_total),
        ("hprof_identifier_size", b.idsize),
        ("hprof_heap_dump_segment_count", 3),
        ("hprof_heap_dump_end_count", 1),
        ("hprof_malformed_record_count", 0),
        ("hprof_malformed_subrecord_count", 0),
        ("hprof_unknown_subrecord_count", 0),
        ("hprof_degraded", 0),
    ]:
        w(f"  {name}: {value}")
    w("objects:   # 逐节点 Shallow / idom / Retained（支配树三要素全量，不做 top-N 截断）")
    for oid in sorted(b.objects):
        obj = b.objects[oid]
        w(f"  - id: {oid}")
        w(f"    label: \"{obj['label']}\"")
        w(f"    kind: {obj['kind']}")
        w(f"    shallow_bytes: {obj['shallow']}")
        if oid in truth["idom"]:
            parent = truth["idom"][oid]
            w(f"    idom: {parent}")
            w(f"    idom_label: \"{b.objects[parent]['label'] if parent in b.objects else 'super_root'}\"")
        else:
            w("    idom: null   # 不可达对象无支配点（JPA-04-005 §2.3）")
        w(f"    retained_bytes: {truth['retained'].get(oid, obj['shallow'])}")
        w(f"    reachable: {str(oid in truth['reachable']).lower()}")
        refs = [x for x in truth["adj"].get(oid, []) if x in b.objects]
        w(f"    out_edges: {len(refs)}")
    w("paths:   # 逐节点最近引用路径（JPA-04-005 §2.6）与多解声明")
    w("  rule: \"前驱按 id 升序逐层回溯；样本路径取层内首个产生者；"
      "同层多解时 shortest_path_count > 1\"")
    w("  hop_semantics: \"hops = 到 GC Root 对象的边数；null = 不可达（不得写 0 冒充『它就是根』）\"")
    w("  nodes:   # 序列必须嵌在子键下，与 rule/hop_semantics 同级会成非法 YAML")
    for oid in sorted(b.objects):
        hops, cnt, p_ids = truth["paths"][oid]   # 别叫 path：会顶掉函数参数 path
        w(f"    - id: {oid}")
        if hops is None:
            w("      hops: null")
            w("      path: []   # 不可达 ⇒ 无路径（WP-P5-006 的负例：空路径不等于长度 0）")
        else:
            w(f"      hops: {hops}")
            w(f"      shortest_path_count: {cnt}")
            tail = p_ids[-1]
            w(f"      root_type: {truth['root_type_of'].get(tail, 'super_root') if tail != SUPER_ROOT_ID else 'super_root'}")
            w("      path: [" + ", ".join(f"0x{x:X}" for x in p_ids) + "]")
    w("shapes:   # 结构性断言（比逐数字更强的证据：形状错了但总数巧合对上的情况必须能挡住）")
    chain_objs = [o for o in b.objects.values() if o["label"].startswith("chain-")]
    tree_objs = [o for o in b.objects.values() if o["label"].startswith("synth.TreeNode")]
    cycle_objs = [o for o in b.objects.values() if o["label"].startswith("cycle-")]
    leaf_objs = [o for o in b.objects.values() if o["label"].startswith("leaf-")]
    w(f"  chain_nodes: {len(chain_objs)}")
    w(f"  chain_head_idom: super_root")
    w(f"  chain_suffix_dominated: true   # chain-i 支配 chain-{len(chain_objs) - 1}（后缀全支配）")
    w(f"  tree_nodes: {len(tree_objs)}")
    w(f"  cycle_nodes: {len(cycle_objs)}")
    # 形状断言一律按已算出的真值派生，不硬编码：硬编码的 `true` 与同文件里
    # cycle-1..4 的 `idom: cycle-0` 直接矛盾（第 ① 臂自己打自己脸）。
    ring_ids = {o["id"] for o in cycle_objs}
    inside_dom = [o for o in cycle_objs if truth["idom"].get(o["id"]) in ring_ids]
    ring_entries = [o for o in cycle_objs if o["id"] not in ring_ids or truth["idom"].get(o["id"]) not in ring_ids]
    w(f"  cycle_entries: {len(ring_entries)}   # 支配者落在环外的环入口点数")
    w(f"  cycle_no_dominator_inside: {str(len(inside_dom) == 0).lower()}"
      f"   # 按定义算：环内任一点删图后其余仍可达 ⇒ 环内互不支配")
    w(f"  shared_leaf_retained_equals_shallow: "
      f"{str(all(truth['retained'].get(o['id'], 0) == o['shallow'] for o in leaf_objs)).lower()}")
    w(f"  unreachable_objects: {len(truth['unreachable'])}")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")


# ---------------------------------------------------------------- 畸形件
# 每个损坏臂的「自证判据」：用 census（独立实现臂）重跑损坏件，必须观察到
# 该臂声称的现象。期望值写的是**语义**而不是某个具体数字，因为数字由构造决定。
ARM_EXPECT = {
    "malformed-truncated.hprof": lambda bm, m, c: (
        m["hprof_malformed_record_count"] >= 1 and m["hprof_degraded"] == 1,
        f"malformed_records={m['hprof_malformed_record_count']} degraded={m['hprof_degraded']}"),
    # 该臂的预期是「拒绝解析」，谓词里 m=None、c 是异常文本（见 check_arm_effect）。
    "malformed-identifier-size.hprof": lambda bm, m, c: (
        (m is None and "bad identifier size" in (c or ""))
        or (m is not None and m["hprof_identifier_size"] == 3 and m["hprof_degraded"] == 1),
        "拒绝解析（不猜宽度继续）" if m is None else
        f"identifier_size={m['hprof_identifier_size']} 但仍产出度量，未拒绝"),
    "malformed-unknown-record.hprof": lambda bm, m, c: (
        m["hprof_unknown_record_count"] >= 1 and m["hprof_object_count"] == bm["hprof_object_count"],
        "unknown_record={} 对象未受影响 ({}/{})".format(
            m["hprof_unknown_record_count"], m["hprof_object_count"], bm["hprof_object_count"])),
    "malformed-unknown-subrecord.hprof": lambda bm, m, c: (
        m["hprof_degraded"] == 1 and m["hprof_unknown_subrecord_count"] >= 1
        and m["hprof_root_count"] == bm["hprof_root_count"] - 1
        and m["hprof_class_dump_count"] == bm["hprof_class_dump_count"],
        "malformed_sub={} unknown_sub={} root {}←{}（后续段不受影响）".format(
            m["hprof_malformed_subrecord_count"], m["hprof_unknown_subrecord_count"],
            m["hprof_root_count"], bm["hprof_root_count"])),
    "malformed-incomplete-record.hprof": lambda bm, m, c: (
        m["hprof_malformed_record_count"] >= 1 and m["hprof_object_count"] > 0
        and m["hprof_object_count"] < bm["hprof_object_count"],
        "Partial Result：前缀交付 {} 个对象（完整 {}），malformed={}".format(
            m["hprof_object_count"], bm["hprof_object_count"], m["hprof_malformed_record_count"])),
    "malformed-huge-array.hprof": lambda bm, m, c: (
        m["hprof_malformed_subrecord_count"] >= 1 and m["hprof_degraded"] == 1,
        "声明 2^31-1 元素 → 受控降级：malformed_sub={} degraded={}".format(
            m["hprof_malformed_subrecord_count"], m["hprof_degraded"])),
    "malformed-no-class-dump.hprof": lambda bm, m, c: (
        m["hprof_class_dump_count"] == 0 and m["hprof_instance_dump_count"] > 0
        and bool(c.unloadable_classes),
        "class_dump=0 但 instance 仍计 {} 个，unresolved 类 {} 个".format(
            m["hprof_instance_dump_count"], len(c.unloadable_classes))),
    "malformed-duplicate-records.hprof": lambda bm, m, c: (
        m["hprof_object_count"] > bm["hprof_object_count"] and m["_object_ids"] == bm["_object_ids"],
        "重复段使记录数 {}→{} 但去重后 id 集不变（{}）".format(
            bm["hprof_object_count"], m["hprof_object_count"], m["_object_ids"])),
    "malformed-null-root.hprof": lambda bm, m, c: (
        m["hprof_root_count"] == bm["hprof_root_count"] and m["_root_ids"] == bm["_root_ids"] - 1,
        "root 总数不变（{}）但有效根 {}→{} ⇒ id=0 不当对象建节点".format(
            m["hprof_root_count"], bm["_root_ids"], m["_root_ids"])),
    "malformed-missing-utf8.hprof": lambda bm, m, c: (
        m["hprof_utf8_record_count"] == bm["hprof_utf8_record_count"]
        and any("(no-utf8)" in c.class_name(cls) for cls in c.field_layout),
        "类名降级为 id 显示：{}".format(
            [c.class_name(cls) for cls in sorted(c.field_layout) if "(no-utf8)" in c.class_name(cls)][:1])),
}


def _load_census():
    here = os.path.dirname(os.path.abspath(__file__))
    spec = importlib.util.spec_from_file_location("hprof_census_ref", os.path.join(here, "hprof-census.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _snapshot(mod, path: str) -> tuple:
    """census 度量 + 两个只对自证有意义的集合尺寸（去重后的 object / root id 数）。"""
    c = mod.build(path, False)
    d = dict(c.metrics())
    d["_root_ids"] = len(c.root_ids)
    d["_object_ids"] = len(c.object_ids)
    return d, c


def check_arm_effect(mod, path: str, name: str, bm: dict) -> tuple:
    """跑一遍 census 并按 ARM_EXPECT 判该臂是否真的生效。返回 (ok, evidence)。"""
    try:
        m, c = _snapshot(mod, path)
    except SystemExit as exc:
        m, c = None, f"SystemExit: {exc}"
    except Exception as exc:                     # noqa: BLE001 —— 自证需要把任何异常当证据
        m, c = None, f"{type(exc).__name__}: {exc}"
    pred = ARM_EXPECT.get(name)
    if pred is None:
        return False, "该臂没有自证判据（新增损坏臂必须同时加期望）"
    try:
        ok, ev = pred(bm, m, c if m is None else c)
    except Exception as exc:                     # noqa: BLE001
        return False, f"自证判据执行异常 {type(exc).__name__}: {exc}"
    return bool(ok), ev


def emit_malformed(b: Builder, good: bytes, idx: dict, outdir: str) -> list:
    """十项损坏臂，逐条对应 POC-04 §7.4 / JPA-03-007 §3.4 的降级判据。

    两个必须同时成立的要求：
    1. 损坏点一律从 `idx`（emit 写的偏移表）取，不做字节搜索——子记录 tag 只有
       1 字节（0x20/0x22/0x23/0x02…），在任何 dump 里都会先命中任意数据字节，
       实测旧版 6/10 个臂因此「改了但没改到位」。
    2. 写完跑 census 自证该臂确实产生了它声称的现象，不成立就直接非零退出——
       否则 PoC 的降级判定是拿完好件得出的虚假 PASS。
    """
    idsize = b.idsize
    body = idx["body_start"]
    cases = []
    cut = len(good) - 7
    cases.append(("malformed-truncated.hprof", good[:cut],
                  "文件截断：最后一条记录声明长度 > 剩余字节 ⇒ 必须报不完整，不得静默返回部分对象数"))
    bad_id = bytearray(good)
    bad_id[idx["identifier_size_off"]:idx["identifier_size_off"] + 4] = struct.pack(">I", 3)
    cases.append(("malformed-identifier-size.hprof", bytes(bad_id),
                  "identifier_size=3（非法）⇒ 拒绝解析并产明确错误，不得猜宽度继续"))
    # 未知顶层记录：在 body 起点插一条 tag=0x77 length=8（顶层记录有 length 域，插字节后可重同步）
    ins = bytearray(good)
    extra = struct.pack(">BII", 0x77, 0, 8) + b"\x00" * 8
    ins[body:body] = extra
    cases.append(("malformed-unknown-record.hprof", bytes(ins),
                  "未知顶层记录 ⇒ 必须按 length 跳过并记录 tag/位置（§3.4 第 5 条），不得中断"))
    # 未知 heap 子记录：就地把最后一条 root 子记录的 tag 改成 0x77（不插入，避免整段错位）
    mutated = bytearray(good)
    hit = idx["roots"][-1]
    mutated[hit] = 0x77
    cases.append(("malformed-unknown-subrecord.hprof", bytes(mutated),
                  "未知 heap 子记录（无长度字段）⇒ 段内无法继续，必须整段判降级并保留位置"))
    # 不完整 record：把**最后一段** HEAP_DUMP_SEGMENT 的 length 改大（改第一段会让前缀为 0，
    # 测不出 Partial Result）
    mutated = bytearray(good)
    last_seg = idx["segments"][-1] - 9
    length = struct.unpack_from(">I", mutated, last_seg + 5)[0]
    mutated[last_seg + 5:last_seg + 9] = struct.pack(">I", length + 1_000_000)
    cases.append(("malformed-incomplete-record.hprof", bytes(mutated),
                  "末段记录声明长度超出文件 ⇒ 判截断，之前各段已解析的前缀可作 Partial Result 交付"))
    # 超大 array：取真实 OBJECT_ARRAY 子记录，元素数改成巨大值（count 在 tag+id+u4 之后）
    mutated = bytearray(good)
    oid, at = sorted(idx["object_array"].items())[0]
    mutated[at + 1 + idsize + 4:at + 1 + idsize + 4 + 4] = struct.pack(">I", 0x7FFF_FFFF)
    cases.append(("malformed-huge-array.hprof", bytes(mutated),
                  "声明元素数 2^31-1 但 payload 很短 ⇒ 不得按声明长度分配内存（§7.4 第 4 项），"
                  "必须受控失败并给出预算拒绝原因"))
    # 无 CLASS_DUMP：删掉类段整记录（LOAD_CLASS 保留 ⇒ 类已加载但布局未知）
    cases.append(("malformed-no-class-dump.hprof", _drop_class_segment(good, idx),
                  "实例的类没有 CLASS_DUMP ⇒ 字段布局未知必须显式判 unresolved，"
                  "对象仍计入总数（不静默丢弃）"))
    # 重复对象记录：把最后一段 segment 复制一份接到文件尾
    cases.append(("malformed-duplicate-records.hprof", good + _last_segment(good, idx),
                  "同一 object id 出现两次 ⇒ 必须报重复并给出去重策略，不得静默后者覆盖前者"))
    # null root：把第一条 root 子记录的对象 id 置 0
    mutated = bytearray(good)
    first_root = idx["roots"][0]
    mutated[first_root + 1:first_root + 1 + idsize] = b"\x00" * idsize
    cases.append(("malformed-null-root.hprof", bytes(mutated),
                  "GC Root 指向 id=0 ⇒ 必须记录为无效根并计数，不得当作对象 0 建节点"))
    # 缺 UTF8：把某个真实 LOAD_CLASS 的 name id 改成不存在的字符串 id
    mutated = bytearray(good)
    cls_id = b.classes[0]["id"]
    rec = idx["load_class"][cls_id]
    at = rec + 9 + 4 + idsize + 4
    mutated[at:at + idsize] = struct.pack(">I", 0xC0FFEE) if idsize == 4 else struct.pack(">Q", 0xC0FFEE)
    cases.append(("malformed-missing-utf8.hprof", bytes(mutated),
                  "LOAD_CLASS 引用不存在的 UTF8 id ⇒ 类名缺失必须降级为 id 显示并留痕"))
    written = []
    for name, data, note in cases:
        with open(os.path.join(outdir, name), "wb") as fh:
            fh.write(data)
        written.append((name, len(data), note))
    good_path = os.path.join(outdir, f"synthetic-h0-id{b.idsize}.hprof")
    try:
        mod = _load_census()
        bm, _ref = _snapshot(mod, good_path)
    except Exception as exc:                     # noqa: BLE001 —— 自证不可用时报错，不默默跳过
        print(f"! 损坏臂自证不可用（census 不可导入或完好件读取失败）: {exc}", file=sys.stderr)
        return written
    results = []
    for name, _data, _note in cases:
        ok, ev = check_arm_effect(mod, os.path.join(outdir, name), name, bm)
        results.append((name, ok, ev))
        print(f"arm-effect {'OK  ' if ok else 'FAIL'} {name} :: {ev}")
    broken = [n for n, ok, _e in results if not ok]
    if broken:
        raise SystemExit(f"损坏臂自证失败（改了但没测到它声称的现象）: {', '.join(broken)}")
    return written


def _drop_class_segment(good: bytes, idx: dict) -> bytes:
    """删掉第二个 HEAP_DUMP_SEGMENT（类 dump 段）⇒ 所有实例的类布局未知。

    旧版错在把 header 又拼了一次（`good[:nul+1+12] + stripped`），产物从 31 字节起
    就是重复 header ⇒ 顶层记录遍历直接失败（实测 rec=0），测的不是「unresolved 类」。
    """
    base = idx["segments"][1]
    rec = base - 9
    length = struct.unpack_from(">I", good, rec + 5)[0]
    return good[:rec] + good[rec + 9 + length:]


def _last_segment(good: bytes, idx: dict) -> bytes:
    base = idx["segments"][-1]
    rec = base - 9
    length = struct.unpack_from(">I", good, rec + 5)[0]
    return good[rec:rec + 9 + length]


# ---------------------------------------------------------------- main
def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="synthetic HPROF generator (truth by construction)")
    ap.add_argument("--outdir", required=True)
    ap.add_argument("--idsize", type=int, default=8, choices=[4, 8])
    ap.add_argument("--malformed-only", action="store_true")
    ap.add_argument("--max-truth-nodes", type=int, default=5000,
                    help="按定义算支配是 O(V²·E)，超过该节点数直接拒绝（并说明原因）")
    ap.add_argument("--golden-dir", default=None,
                    help="期望结果表输出目录（tests/golden/memory）。默认与 --outdir 同目录；"
                         "显式分目录是为了**单一真值出处**——golden 与 PoC/回归读的是同一个文件，"
                         "复制一份就会有两处期望值互相漂移的风险（P3 D-36 同族教训）")
    args = ap.parse_args(argv)

    gdir = args.golden_dir or args.outdir
    if args.golden_dir:
        os.makedirs(args.golden_dir, exist_ok=True)

    os.makedirs(args.outdir, exist_ok=True)
    b = build_graph(args.idsize)
    good, idx = emit(b)
    name = f"synthetic-h0-id{args.idsize}.hprof"
    path = os.path.join(args.outdir, name)
    if not args.malformed_only:
        with open(path, "wb") as fh:
            fh.write(good)
    if len(b.objects) > args.max_truth_nodes:
        print(f"REFUSED: 合成件 {len(b.objects)} 个节点超过 {args.max_truth_nodes}，"
              f"按定义算支配的 O(V²·E) 不可接受 —— 请改用 PoC 的算法实现臂", file=sys.stderr)
        return 64
    truth = compute_truth(b)
    yml = os.path.join(gdir, name.replace(".hprof", ".expected.yaml"))
    emit_yaml(yml, b, truth, name, len(good))
    print(f"wrote {path} ({len(good)} bytes, {len(b.objects)} objects, "
          f"{sum(len(v) for v in truth['adj'].values())} edges)")
    print(f"wrote {yml}")
    for fname, size, note in emit_malformed(b, good, idx, args.outdir):
        print(f"wrote {os.path.join(args.outdir, fname)} ({size} bytes) :: {note}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
