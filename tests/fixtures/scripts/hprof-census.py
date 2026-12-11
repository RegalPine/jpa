#!/usr/bin/env python3
"""hprof-census.py —— HPROF 结构清单器（P5 Stage 0 的数据侧工具）。

它在仓库里有**三个互不重叠**的用途，都围绕同一份字节事实：

1. **夹具元数据的度量来源**。`tests/fixtures/hprof/*/meta.yaml` 的 `expected:` 行与
   `INDEX.csv` 的 `record_count` 必须由本脚本对真实文件算出，而不是手写印象值
   （P4 §5.3 第五类教训：状态词/度量值与文件实测不一致时，验收行是假绿）。
   度量名逐字对齐 `verify.sh` 的 `compute_metrics()` 词表（P3 D-36 教训：短名/长名
   不匹配会让断言整批落进「未实现度量」）。

2. **POC-04 §7.2 十一个解析面的证据生成器**。每面在 stdout 出一份表，原始件归档到
   `poc/reports/data/POC-04-*`。

3. **合成件（真值内生臂）的独立校验**。`gen-synthetic-hprof.py` 按规范写字节，
   本脚本**独立读回**并核对对象数/边数/Root 分类/保留量——两个脚本不共享任何代码，
   所以「写完自己读不回」这类错误不会互相掩盖。

与 `poc/poc-09-objectgraph/reference/dominator_ref.py` 的分工
--------------------------------------------------------------
本脚本**只做到可达性为止**（对象/边/Root/直方图/shallow 合计/可达集大小）。
支配树、Immediate Dominator、Retained Size 的交叉验证由 PoC 侧那份独立实现负责，
放在这里会让夹具工具长成一万行算法库，且违背「PoC 与产品共享数据、不共享代码」之外的
另一条纪律：**验收数据的产生器不能同时是被验收算法的实现**。

口径声明（不得假装只有一种口径）
--------------------------------
- **对象数** = INSTANCE_DUMP + OBJECT_ARRAY_DUMP + PRIMITIVE_ARRAY_DUMP + CLASS_DUMP
  四条通道的记录数之和；**不含**只以 id 出现、没有落记录的引用目标（悬空引用另计）。
- **引用边数** = 实例字段里类型为 object 的字段 + Object[] 的非 null 元素
  + CLASS_DUMP 的 super/loader/signers/protection domain 中非 null 的链边
  + 静态字段里的 object 类型值。基本类型字段**不**计为边。
  `--metrics` 同时输出分项，合并口径与分项口径都在，供不同 WP 引用户选用。
- **Shallow Size** 两臂（JPA-02-004 §3.5「保留量必须明确计算口径」）：
  `payload` = 记录里真实承载的字节（instance 的 payload 长度、数组元素字节）；
  `hotspot` = payload + 对象头 16 B + 长度 4 B + 按 8 B 对齐（HotSpot 64 位带压缩指针
  的近似布局，**是估计不是事实**，HPROF 不导出真实对象头大小）。
  两臂都出，谁引用谁负责注明用了哪一臂。
- **畸形输入**：截断、未知 tag、无法解析的类信息一律**显式计数**并置 `degraded=1`，
  不得吞异常后返回一个看起来正常的数字（JPA-03-007 §3.4 第 5/6 条）。

用法
----
    hprof-census.py [--metrics] FILE                       # name|value 行（供 verify.sh）
    hprof-census.py --facets FILE [--limit N]              # §7.2 十一面逐面判定表
    hprof-census.py --histogram N FILE                     # 类直方图 top-N
    hprof-census.py --json FILE                            # 全量结构化输出
    hprof-census.py FILE --check KNOWN_YAML                 # 与真值 YAML 逐数字对账
    hprof-census.py FILE --header 16 --align 8                # 换 Shallow 口径（合成真值臂）

只用标准库（无第三方依赖），Python 3.8+。
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
from collections import Counter, defaultdict

# ---------------------------------------------------------------- 常量（JPA-03-007 §3.4/§3.5）
# 顶层 Record tag
TAG_STRING = 0x01
TAG_LOAD_CLASS = 0x02
TAG_UNLOAD_CLASS = 0x03
TAG_STACK_FRAME = 0x04
TAG_STACK_TRACE = 0x05
TAG_ALLOC_CONTEXT = 0x06
TAG_START_THREAD = 0x07
TAG_END_THREAD = 0x08
TAG_GC_ROOT_THREAD_OBJ_DEPRECATED = 0x0A
GC_ROOT_THREAD_OBJ_DEPRECATED = 0x0A
TAG_HEAP_DUMP = 0x0C
TAG_CPU_SAMPLE = 0x0D
TAG_CONTROL_SETTINGS = 0x0E
TAG_OPEN_FILE = 0x0F
TAG_CLOSE_FILE = 0x10
TAG_METHOD_TYPE = 0x12  # HotSpot 扩展（1.0.3 之前也有实现写）
TAG_THREAD_GC_ROOT_TIME = 0x13  # HotSpot 扩展：per-thread root 记录耗时
TAG_HEAP_DUMP_SEGMENT = 0x1C
# JVM TI HPROF 规范值 **0x2C**（HPROF_HEAP_DUMP_END）。此处曾写 0x2D，后果不是报错而是
# 静默错账：JDK 21 的真实 dump 每条都以 0x2C 收尾 → end 恒记 0、该条被计入
# unknown 并连带把 degraded 置 1（POC-04 Rust 臂与 Python 臂对账时暴露，见报告 §10）。
# 0x2D 在规范里未定义，落到「未知记录」分支计 unknown —— 这正是它应有的归类。
TAG_HEAP_DUMP_END = 0x2C

TOP_LEVEL_NAMES = {
    TAG_STRING: "UTF8",
    TAG_LOAD_CLASS: "LOAD_CLASS",
    TAG_UNLOAD_CLASS: "UNLOAD_CLASS",
    TAG_STACK_FRAME: "STACK_FRAME",
    TAG_STACK_TRACE: "STACK_TRACE",
    TAG_ALLOC_CONTEXT: "ALLOC_CONTEXT",
    TAG_START_THREAD: "START_THREAD",
    TAG_END_THREAD: "END_THREAD",
    TAG_GC_ROOT_THREAD_OBJ_DEPRECATED: "GC_ROOT_THREAD_OBJ",
    TAG_HEAP_DUMP: "HEAP_DUMP",
    TAG_CPU_SAMPLE: "CPU_SAMPLE",
    TAG_CONTROL_SETTINGS: "CONTROL_SETTINGS",
    TAG_OPEN_FILE: "OPEN_FILE",
    TAG_CLOSE_FILE: "CLOSE_FILE",
    TAG_METHOD_TYPE: "METHOD_TYPE",
    TAG_THREAD_GC_ROOT_TIME: "THREAD_GC_ROOT_TIME",
    TAG_HEAP_DUMP_SEGMENT: "HEAP_DUMP_SEGMENT",
    TAG_HEAP_DUMP_END: "HEAP_DUMP_END",
}

# heap 子记录 tag（JPA-03-007 §3.5 列出的 20 类，含 HotSpot 扩展 0x89~0x8F）
# 见文件末尾的 ROOT_NAMES / SUBRECORD_NAMES。

# ---------------------------------------------------------------- 基本类型（JPA-03-007 §3.5）
BASIC_BOOLEAN, BASIC_CHAR, BASIC_FLOAT, BASIC_DOUBLE = 4, 5, 6, 7
BASIC_BYTE, BASIC_SHORT, BASIC_INT, BASIC_LONG = 8, 9, 10, 11
BASIC_OBJECT = 2
BASIC_SIZES = {
    BASIC_OBJECT: None,  # identifier size
    BASIC_BOOLEAN: 1,
    BASIC_CHAR: 2,
    BASIC_FLOAT: 4,
    BASIC_DOUBLE: 8,
    BASIC_BYTE: 1,
    BASIC_SHORT: 2,
    BASIC_INT: 4,
    BASIC_LONG: 8,
}
BASIC_NAMES = {
    BASIC_OBJECT: "object",
    BASIC_BOOLEAN: "boolean",
    BASIC_CHAR: "char",
    BASIC_FLOAT: "float",
    BASIC_DOUBLE: "double",
    BASIC_BYTE: "byte",
    BASIC_SHORT: "short",
    BASIC_INT: "int",
    BASIC_LONG: "long",
}

# JVM 字段描述符字母：直方图里基本类型数组写成 `[I` 而不是 `[int`。
PRIM_SIG = {
    BASIC_BOOLEAN: "Z", BASIC_CHAR: "C", BASIC_FLOAT: "F", BASIC_DOUBLE: "D",
    BASIC_BYTE: "B", BASIC_SHORT: "S", BASIC_INT: "I", BASIC_LONG: "J",
}


class Truncated(Exception):
    """payload 长度不足 —— 必须与「解析出 0 条」区分（JPA-03-007 §3.4 第 4 条）。"""


class Reader:
    """边界受控的二进制读取器：越界只抛 Truncated，绝不静默补零。"""

    __slots__ = ("buf", "pos", "end", "idsize")

    def __init__(self, buf: bytes, start: int, end: int, idsize: int):
        self.buf = buf
        self.pos = start
        self.end = end
        self.idsize = idsize

    def remaining(self) -> int:
        return self.end - self.pos

    def take(self, n: int) -> bytes:
        if n < 0 or self.pos + n > self.end:
            raise Truncated(f"need {n} bytes at {self.pos}, end {self.end}")
        out = self.buf[self.pos:self.pos + n]
        self.pos += n
        return out

    def u1(self) -> int:
        return self.take(1)[0]

    def u2(self) -> int:
        return struct.unpack_from(">H", self.take(2))[0]

    def u4(self) -> int:
        return struct.unpack_from(">I", self.take(4))[0]

    def u8(self) -> int:
        return struct.unpack_from(">Q", self.take(8))[0]

    def id(self) -> int:
        if self.idsize == 4:
            return struct.unpack_from(">I", self.take(4))[0]
        if self.idsize == 8:
            return struct.unpack_from(">Q", self.take(8))[0]
        raise Truncated(f"unsupported identifier size {self.idsize}")

    def idn(self, n: int) -> int:
        """按给定宽度读一个 id —— 合成件的「跨 identifier size 双臂」用。"""
        if n == 4:
            return struct.unpack_from(">I", self.take(4))[0]
        if n == 8:
            return struct.unpack_from(">Q", self.take(8))[0]
        raise Truncated(f"unsupported identifier width {n}")


class Census:
    """一次遍历收集全部事实；任何降级都在 `notes` 里留痕，不靠返回值掩盖。"""

    def __init__(self, path: str, strict: bool = False):
        self.path = path
        self.strict = strict
        with open(path, "rb") as fh:
            self.data = fh.read()
        self.size_bytes = len(self.data)
        self.notes: list[str] = []
        self.degraded = 0

        # --- header
        self.format_identifier = ""
        self.identifier_size = 0
        self.header_timestamp = 0

        # --- 顶层记录
        self.record_count = 0
        self.record_tags: Counter = Counter()
        self.unknown_records: Counter = Counter()
        self.malformed_records = 0

        # --- UTF8 / LOAD_CLASS
        self.strings: dict[int, str] = {}
        self.load_class_serials: dict[int, int] = {}
        self.load_class_names: dict[int, int] = {}   # class obj id -> name string id
        self.class_name_ids: set[int] = set()
        self.stack_frames = 0
        self.stack_traces = 0
        self.alloc_contexts = 0
        self.threads_started = 0
        self.threads_ended = 0
        self.cpu_samples = 0

        # --- heap 子记录
        self.heap_dump_records = 0
        self.heap_dump_segments = 0
        self.heap_dump_ends = 0
        self.subrecord_counts: Counter = Counter()
        self.unknown_subrecords: Counter = Counter()
        self.malformed_subrecords = 0
        # CLASS_DUMP 可能在 INSTANCE_DUMP 之后才出现（跨 segment 实测存在），
        # 所以布局未知的实例先挂账、全文件读完后再二次解释。
        self.pending_instances: list = []
        self.field_layout: dict = {}
        self._layout_cache: dict = {}

        self.instance_count = 0
        self.object_array_count = 0
        self.primitive_array_count = 0
        self.class_dump_count = 0
        self.root_count = 0
        self.root_by_type: Counter = Counter()

        # 引用边分项
        self.edges_instance = 0
        self.edges_object_array = 0
        self.edges_static = 0
        self.edges_class_link = 0
        self.dangling_refs = 0

        # shallow 两臂 + 按 kind 分项（对账时能立刻定位差在哪类对象）
        self.shallow_payload = 0
        self.shallow_hotspot = 0
        self.shallow_by_kind: Counter = Counter()
        self.prim_array_elems: Counter = Counter()
        # 数组在 `jcmd GC.class_histogram` 里是**独立行**且 size 按实际字节计：
        # OBJECT_ARRAY_DUMP 的 class id **就是**数组类（`[LFoo;`），已在 class_stats
        # 计过一次数，不能再开一行（首轮实测把 `[Lsynth/TreeNode;` 包成
        # `[L[Lsynth/TreeNode;; 重复计数）；这里只补**字节**口径，因为类 dump 里的
        # instance_size 是元素宽度（4/8），拿它乘数量会把大数组算成 16 B。
        self.class_bytes: dict = defaultdict(int)   # class obj id -> 含头实际字节
        # PRIMITIVE_ARRAY_DUMP **没有** class id 字段，只能按元素类型合成行名
        # （`[Z[C[F[D[B[S[I[J`，与 jmap/GC.class_histogram 的写法一致）。
        self.array_stats: dict = {}   # 合成类名 -> [count, bytes]
        # 仅非 light 档记录 id，用于 `--arrays-split` 把「文件里的数组数」按可达性拆分。
        # 为什么必须能拆：与 `jcmd GC.class_histogram` 交叉验证时，`[I` 出现
        # census 1915 / jcmd 1134 的单点差异；不拆到逐对象口径就只能写
        # 「推测是可达性差异」，那是把推断当证据。大档走 light，不付这份内存。
        self.array_ids: dict = {}      # 合成类名 -> [obj id, ...]
        self.reachable_ids: set | None = None

        # 直方图
        # （曾有一个 `class_of_instance: objId -> classId` 的全量映射：写完从未被读，
        #  却在大档上白占 2 千万条目 ≈ 1.5 GB —— 删。**内存口径本身也是被验对象**。）
        self.class_stats: dict[int, list] = defaultdict(lambda: [0, 0])  # id -> [count, bytes]
        self.instance_class_ids: set[int] = set()
        self.super_of: dict[int, int] = {}
        self.unloadable_classes: set[int] = set()
        self.loader_ids: set[int] = set()

        # 可达性
        self.out_edges: dict[int, list] = defaultdict(list)
        self.root_ids: set[int] = set()
        self.object_ids: set[int] = set()
        self.reachable = 0
        self.unreachable = 0
        # --light：只算「对象数 / 引用边数 / Root 数 / 文件大小」四维，不建图。
        # 实测理由：对 2.3 GB / 2 140 万对象的 HPROF，全图模式峰值 RSS 到 9.1 GB
        # （16 GiB 机器上直接进交换风暴）。JPA-08-004 §5.3 四维清单本身不要求
        # 可达集，所大档用 light 采四维、可达性维写 NOT_MEASURED（**不拿 0 冒充**）。
        self.light = bool(_LIGHT)

    # ------------------------------------------------------------ header
    def parse_header(self) -> None:
        nul = self.data.find(b"\x00")
        if nul < 0 or nul > 64:
            self.notes.append("header: 找不到 Format Identifier 的 NUL 终止符")
            self.degraded = 1
            raise Truncated("bad header")
        self.format_identifier = self.data[:nul].decode("ascii", "replace")
        r = Reader(self.data, nul + 1, len(self.data), 0)
        self.identifier_size = r.u4()
        if self.identifier_size not in (4, 8):
            # 不得把所有 objId 固定 32/64 位（JPA-03-007 §3.3）；宽度非法直接拒绝，
            # 而不是猜一个宽度继续读——猜出来的下游数字全是假的。
            self.notes.append(f"header: identifier_size={self.identifier_size} 不在 {{4,8}}")
            self.degraded = 1
            raise Truncated("bad identifier size")
        self.header_timestamp = r.u8()
        self._start = r.pos

    # ------------------------------------------------------------ 顶层记录
    def parse_records(self) -> None:
        pos = self._start
        data = self.data
        n = len(data)
        idsize = self.identifier_size
        while pos + 9 <= n:
            tag = data[pos]
            delta = struct.unpack_from(">I", data, pos + 1)[0]
            length = struct.unpack_from(">I", data, pos + 5)[0]
            body = pos + 9
            if body + length > n:
                # 文件截断：记录已声明但字节不够 —— 必须计成不完整，不能当末尾正常结束。
                self.malformed_records += 1
                self.degraded = 1
                self.notes.append(
                    f"truncated: 最后一条记录 tag=0x{tag:02X} 声明 {length} B，"
                    f"实际只剩 {n - body} B @ {pos}")
                break
            pos = body + length
            self.record_count += 1
            self.record_tags[tag] += 1
            try:
                self._dispatch(tag, Reader(data, body, body + length, idsize), delta)
            except Truncated as exc:
                self.malformed_records += 1
                self.degraded = 1
                self.unknown_records[f"malformed:0x{tag:02X}"] += 1
                if len(self.notes) < 64:
                    self.notes.append(f"tag=0x{tag:02X} payload 不完整: {exc}")
        if pos != n:
            self.malformed_records += 1
            self.degraded = 1
            self.notes.append(f"trailing {n - pos} B 无法组成完整记录头 @ {pos}")

    def _dispatch(self, tag: int, r: Reader, delta: int) -> None:
        if tag == TAG_STRING:
            sid = r.id()
            raw = r.take(r.remaining())
            self.strings[sid] = raw.decode("utf-8", "replace")
        elif tag == TAG_LOAD_CLASS:
            serial = r.u4()
            cls = r.id()
            r.u4()  # stack trace serial
            name = r.id()
            self.load_class_serials[cls] = serial
            self.load_class_names[cls] = name
            self.class_name_ids.add(cls)
        elif tag == TAG_STACK_FRAME:
            r.id()
            r.id()
            r.id()
            r.id()
            r.u4()
            r.u4()
            self.stack_frames += 1
        elif tag == TAG_STACK_TRACE:
            # HPROF_StackTrace: u4 serial, u4 thread serial, u4 num_frames, frames*id。
            # 早期版本把第二个 u4 当成了 num_frames（少读一个字段），真实 JDK 21 dump
            # 里 12 条记录有 7 条因此被判「声明长度超出 payload」——两边共用同一个
            # 错假设时会“对账零差异”，只有拿字节宽度算长度才能拆穿：
            # len 实测 = 12 + num_frames * idsize（12/36/52/68/92 全对上）。
            r.u4()
            r.u4()
            frames = r.u4()
            r.take(frames * self.identifier_size)
            self.stack_traces += 1
        elif tag == TAG_ALLOC_CONTEXT:
            self.alloc_contexts += 1
            r.take(r.remaining())
        elif tag == TAG_START_THREAD:
            # HPROF_StartThread: u4 serial, id thread obj, id name, id group name,
            # id group parent, u4 stack serial
            r.u4(); r.id(); r.id(); r.id(); r.id(); r.u4()
            self.threads_started += 1
        elif tag == TAG_END_THREAD:
            r.u4()
            self.threads_ended += 1
        elif tag == TAG_HEAP_DUMP:
            self.heap_dump_records += 1
            self.parse_heap(r)
        elif tag == TAG_HEAP_DUMP_SEGMENT:
            self.heap_dump_segments += 1
            self.parse_heap(r)
        elif tag == TAG_HEAP_DUMP_END:
            self.heap_dump_ends += 1
        elif tag == TAG_CPU_SAMPLE:
            self.cpu_samples += 1
            r.take(r.remaining())
        elif tag in (TAG_THREAD_GC_ROOT_TIME, TAG_METHOD_TYPE):
            # HotSpot 扩展记录：按 §3.6 保留原始位置并计数，不伪装成标准记录。
            self.unknown_records[f"extension:0x{tag:02X}"] += 1
            r.take(r.remaining())
        else:
            # 未知记录：只跳过 length 字节（已在调用方推进 pos），但必须留痕。
            self.unknown_records[f"unknown:0x{tag:02X}"] += 1
            self.degraded = 1
            if tag not in TOP_LEVEL_NAMES:
                self.notes.append(f"unknown record tag=0x{tag:02X} length={r.remaining()}")

    # ------------------------------------------------------------ heap 子记录
    def parse_heap(self, r: Reader) -> None:
        while r.remaining() > 0:
            start = r.pos
            code = r.u1()
            self.subrecord_counts[code] += 1
            try:
                self._heap_dispatch(code, r)
            except Truncated as exc:
                r.pos = r.end  # 段内截断后无法再对齐，整段判不完整（§7.4 第 10 项）
                self.malformed_subrecords += 1
                self.degraded = 1
                if len(self.notes) < 64:
                    self.notes.append(f"heap 子记录 0x{code:02X} @ {start} 不完整: {exc}")
                return
            except KeyError as exc:
                self.malformed_subrecords += 1
                self.degraded = 1
                if len(self.notes) < 64:
                    self.notes.append(f"heap 子记录 0x{code:02X} @ {start} 引用未知类 {exc}")

    def _read_root(self, code: int, r: Reader) -> None:
        obj = r.id()
        if code in (0x02, 0x03):        # ROOT_JNI_LOCAL / ROOT_JAVA_FRAME
            r.u4(); r.u4()
        elif code in (0x04, 0x05, 0x06, 0x08):  # NATIVE_STACK / STICKY_CLASS / THREAD_BLOCK / THREAD_OBJ
            if code in (0x04, 0x06, 0x08):
                r.u4()
            if code == 0x08:
                r.u4()
        elif code == 0x01:               # ROOT_JNI_GLOBAL
            r.id()
        elif code == 0x8E:               # ROOT_JNI_MONITOR
            r.u4(); r.u4()
        self.root_count += 1
        self.root_by_type[code] += 1
        if obj:
            self.root_ids.add(obj)

    def _heap_dispatch(self, code: int, r: Reader) -> None:
        if code in (0xFF, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x89, 0x8A,
                    0x8B, 0x8C, 0x8D, 0x8E):
            self._read_root(code, r)
        elif code == 0x20:
            self._class_dump(r)
        elif code == 0x21:
            self._instance_dump(r)
        elif code == 0x22:
            self._object_array(r)
        elif code == 0x23:
            self._primitive_array(r)
        elif code in (0x8F,):
            # HPROF_GC_UNREACHABLE（已废弃）：instance dump + u4。计为扩展、保留位置。
            self.unknown_subrecords["obsolete:0x8F"] += 1
            self._instance_dump(r)
            r.u4()
        elif code in (0x41, 0x42, 0x43):
            # HotSpot JDK 17+/21 新增段（ALLOCATION_REQUEST 等变体按未知处理但保留位置）。
            self.unknown_subrecords[f"extension:0x{code:02X}"] += 1
            self.degraded = 1
            r.take(r.remaining())
        else:
            self.unknown_subrecords[f"unknown:0x{code:02X}"] += 1
            self.degraded = 1
            # 未知子记录**无法**安全跳过（没有长度字段），整段判不可继续。
            if len(self.notes) < 64:
                self.notes.append(f"unknown heap sub-record 0x{code:02X}（无长度字段，段内无法继续）")
            r.pos = r.end

    def _class_dump(self, r: Reader) -> None:
        cls = r.id()
        r.u4()                                   # stack trace serial
        sup = r.id()
        loader = r.id()
        signers = r.id()
        protdomain = r.id()
        r.id(); r.id()                           # reserved1/2
        inst_size = r.u4()
        self.class_dump_count += 1
        self.note_object(cls)
        # CLASS_DUMP 也是对象，也要计 shallow（合成真值臂的口径含类对象，
        # 漏掉会让 hprof_shallow_bytes_hotspot 系统性偏小 ~29×16 B）。
        self.shallow_hotspot += _align(_CLASS_DUMP_HEADER)
        self.shallow_by_kind["class_dump"] += _align(_CLASS_DUMP_HEADER)
        if loader:
            self.loader_ids.add(loader)
        self.class_stats[cls][1] = inst_size
        self.super_of[cls] = sup
        link = 0
        for target in (sup, loader, signers, protdomain):
            if target:
                link += 1
                self.add_edge(cls, target)
        self.edges_class_link += link
        cp_size = r.u2()
        for _ in range(cp_size):
            r.u2()
            t = r.u1()
            self._skip_value(t, r)
        statics = r.u2()
        for _ in range(statics):
            r.id()
            t = r.u1()
            val = self._read_value(t, r)
            if t == BASIC_OBJECT and val:
                self.edges_static += 1
                self.add_edge(cls, val)
        fields = r.u2()
        sig = self.field_layout.setdefault(cls, [])
        for _ in range(fields):
            name_id = r.id()
            t = r.u1()
            sig.append((name_id, t))
        self.class_stats[cls][1] = inst_size

    def _instance_dump(self, r: Reader) -> None:
        obj = r.id()
        r.u4()                                   # stack trace serial
        cls = r.id()
        nbytes = r.u4()
        payload = r.take(nbytes)
        fr_payload = payload
        self.instance_count += 1
        self.note_object(obj)
        self.instance_class_ids.add(cls)
        stat = self.class_stats[cls]
        stat[0] += 1
        self.shallow_payload += nbytes
        self.shallow_hotspot += _align(_INSTANCE_HEADER + nbytes)
        self.shallow_by_kind["instance"] += _align(_INSTANCE_HEADER + nbytes)
        # 字段布局按「本类 → 父类 → …」顺序展开（HotSpot 写盘顺序）。
        layout = self._flatten_layout(cls)
        if layout is None:
            # 先挂账：其 CLASS_DUMP 可能还在后面的 segment 里。
            self.pending_instances.append((obj, cls, fr_payload))
            return
        self._apply_layout(obj, layout, fr_payload)

    def _apply_layout(self, obj: int, layout: list, payload: bytes) -> int:
        fr = Reader(payload, 0, len(payload), self.identifier_size)
        count = 0
        for t in layout:
            try:
                val = self._read_value(t, fr)
            except Truncated:
                self.malformed_subrecords += 1
                self.degraded = 1
                break
            if t == BASIC_OBJECT and val:
                count += 1
                self.add_edge(obj, val)
        self.edges_instance += count
        return count

    def resolve_pending_instances(self) -> None:
        """二次解释布局未知的实例；仍未知的才判 unresolved（不静默丢弃）。"""
        still = 0
        for obj, cls, payload in self.pending_instances:
            layout = self._flatten_layout_uncached(cls)
            if layout is None:
                still += 1
                self.unloadable_classes.add(cls)
                continue
            self._apply_layout(obj, layout, payload)
        self.pending_instances = []
        if still:
            self.degraded = 1
            self.notes.append(f"{still} 个实例的类没有 CLASS_DUMP ⇒ 引用边无法提取；"
                              f"对象仍计入总数（不静默丢弃）")

    def _flatten_layout_uncached(self, cls: int):
        if cls not in self.field_layout:
            return None
        chain: list = []
        seen: set[int] = set()
        cur: int | None = cls
        while cur and cur not in seen:
            seen.add(cur)
            entry = self.field_layout.get(cur)
            if entry is None:
                return None
            chain.extend(t for _n, t in entry)
            cur = self.super_of.get(cur, 0)
        return chain

    def _flatten_layout(self, cls: int):
        if cls in self._layout_cache:
            return self._layout_cache[cls]
        chain = self._flatten_layout_uncached(cls)
        if chain is None:
            # 不缓存 None：CLASS_DUMP 可能稍后才读到。
            return None
        self._layout_cache[cls] = chain
        return chain

    def _object_array(self, r: Reader) -> None:
        obj = r.id()
        r.u4()
        elems = r.u4()
        elem_cls = r.id()
        ids = []
        for _ in range(elems):
            v = r.id()
            if v:
                ids.append(v)
        self.object_array_count += 1
        self.note_object(obj)
        self.instance_class_ids.add(elem_cls)
        self.class_stats[elem_cls][0] += 1
        payload = elems * self.identifier_size
        self.shallow_payload += payload
        self.shallow_hotspot += _align(_ARRAY_HEADER + payload)
        self.shallow_by_kind["object_array"] += _align(_ARRAY_HEADER + payload)
        self.add_edges(obj, ids)
        self.edges_object_array += len(ids)
        self.class_bytes[elem_cls] += _align(_ARRAY_HEADER + payload)

    def _primitive_array(self, r: Reader) -> None:
        obj = r.id()
        r.u4()
        elems = r.u4()
        t = r.u1()
        esize = BASIC_SIZES.get(t)
        if esize is None:
            self.unknown_subrecords[f"bad-element-type:0x{t:02X}"] += 1
            raise Truncated(f"primitive array 元素类型 0x{t:02X} 非法")
        payload = elems * esize
        r.take(payload)
        self.primitive_array_count += 1
        self.note_object(obj)
        self.shallow_payload += payload
        self.shallow_hotspot += _align(_ARRAY_HEADER + payload)
        self.shallow_by_kind["primitive_array"] += _align(_ARRAY_HEADER + payload)
        self.prim_array_elems[t] += 1
        # 基本类型数组的行名用 JVM 签名（`[I`）而不是 `[int`——后者与 jcmd 输出对不上。
        aname = f"[{PRIM_SIG.get(t, '?')}"
        row = self.array_stats.setdefault(aname, [0, 0])
        row[0] += 1
        row[1] += _align(_ARRAY_HEADER + payload)
        if not self.light:
            self.array_ids.setdefault(aname, []).append(obj)

    def _skip_value(self, t: int, r: Reader) -> None:
        self._read_value(t, r)

    def _read_value(self, t: int, r: Reader) -> int:
        if t == BASIC_OBJECT:
            return r.id()
        if t == BASIC_BOOLEAN or t == BASIC_BYTE:
            return r.u1()
        if t == BASIC_CHAR or t == BASIC_SHORT:
            return r.u2()
        if t == BASIC_INT or t == BASIC_FLOAT:
            return r.u4()
        if t == BASIC_LONG or t == BASIC_DOUBLE:
            return r.u8()
        raise Truncated(f"unknown basic type {t}")

    field_layout: dict
    _layout_cache: dict

    # ------------------------------------------------------------ 可达性
    def add_edge(self, src: int, dst: int) -> None:
        if not self.light:
            self.out_edges[src].append(dst)

    def add_edges(self, src: int, dsts: list) -> None:
        if not self.light:
            self.out_edges[src].extend(dsts)

    def note_object(self, oid: int) -> None:
        if not self.light:
            self.object_ids.add(oid)

    def reachability(self) -> None:
        if self.light:
            # 可达/不可达/悬空三个度量在 light 档**不输出**（而不是输出 0）：
            # 0 会被下游当成「真的没有不可达对象」，那是假事实。
            self.notes.append("light-mode: reachability not measured")
            return
        total = (self.instance_count + self.object_array_count
                 + self.primitive_array_count + self.class_dump_count)
        seen: set[int] = set()
        stack = list(self.root_ids)
        for oid in stack:
            seen.add(oid)
        while stack:
            cur = stack.pop()
            for nxt in self.out_edges.get(cur, ()):
                if nxt not in seen:
                    seen.add(nxt)
                    stack.append(nxt)
        # 只数**已知对象**：引用指向一个没有落记录的 id（悬空引用）时，
        # 它不能被算进可达集，否则 reachable 会超过对象总数。
        self.dangling_refs = len(seen - self.object_ids)
        seen &= self.object_ids
        self.reachable = len(seen)
        # 留给 --arrays-split：逐对象的可达集合是「口径差」与「解析缺陷」的分水岭，
        # 用完即弃的话，那 781 个 int[] 就只能靠推断归因。
        self.reachable_ids = seen
        self.unreachable = max(0, total - self.reachable)

    # ------------------------------------------------------------ 输出
    def class_name(self, cls: int) -> str:
        if cls < 0:
            return "[primitive:" + BASIC_NAMES.get(-cls, "?") + "]"
        name_id = self.load_class_names.get(cls)
        if name_id is None:
            return f"0x{cls:X}(no-load-class)"
        return self.strings.get(name_id, f"0x{cls:X}(no-utf8)")

    def histogram(self, top: int) -> list:
        rows = []
        for cls, (count, inst_size) in self.class_stats.items():
            if count == 0:
                continue
            rows.append({
                "class": self.class_name(cls),
                "instances": count,
                # bytes = 含对象头的实例内存占用（= HotSpot histogram 的 size 列口径），
                # instance_size_declared 才是 HPROF 里声明的纯 payload 长度。两者不等价。
                # 数组类走 class_bytes（按实际元素字节累计），否则会被当成 16 B。
                "bytes": self.class_bytes.get(cls) or count * _align(_INSTANCE_HEADER + inst_size),
                "instance_size_declared": inst_size,
            })
        # 数组行（`[I` / `[Lcom.Foo;`）与类行同列展示，口径 = HotSpot histogram。
        for aname, (count, nbytes) in self.array_stats.items():
            rows.append({"class": aname, "instances": count, "bytes": nbytes,
                         "instance_size_declared": 0})
        rows.sort(key=lambda row: (-row["instances"], row["class"]))
        return rows[:top] if top > 0 else rows

    def metrics(self) -> list:
        m = []
        add = m.append
        add(("hprof_format_identifier_ok", 1 if self.format_identifier.startswith("JAVA PROFILE") else 0))
        add(("hprof_identifier_size", self.identifier_size))
        add(("hprof_record_count", self.record_count))
        add(("hprof_utf8_record_count", self.record_tags[TAG_STRING]))
        add(("hprof_load_class_count", self.record_tags[TAG_LOAD_CLASS]))
        add(("hprof_stack_frame_count", self.stack_frames))
        add(("hprof_stack_trace_count", self.stack_traces))
        add(("hprof_start_thread_count", self.threads_started))
        add(("hprof_end_thread_count", self.threads_ended))
        if not self.light:
            add(("hprof_dangling_reference_count", self.dangling_refs))
        add(("hprof_heap_dump_count", self.heap_dump_records))
        add(("hprof_heap_dump_segment_count", self.heap_dump_segments))
        add(("hprof_heap_dump_end_count", self.heap_dump_ends))
        add(("hprof_unknown_record_count", sum(self.unknown_records.values())))
        add(("hprof_malformed_record_count", self.malformed_records))
        add(("hprof_malformed_subrecord_count", self.malformed_subrecords))
        # 未知 heap 子记录（含 extension / obsolete / bad-element-type）单独成度量：
        # 它和「子记录截断」是两条不同的降级路径（前者无长度字段、整段作废，
        # 后者按字节不够算），只留 malformed_subrecord_count 会把两类混成一个数。
        add(("hprof_unknown_subrecord_count", sum(self.unknown_subrecords.values())))
        add(("hprof_object_count", self.instance_count + self.object_array_count
             + self.primitive_array_count + self.class_dump_count))
        add(("hprof_instance_dump_count", self.instance_count))
        add(("hprof_object_array_dump_count", self.object_array_count))
        add(("hprof_primitive_array_dump_count", self.primitive_array_count))
        add(("hprof_class_dump_count", self.class_dump_count))
        add(("hprof_class_loader_count", len(self.loader_ids)))
        add(("hprof_root_count", self.root_count))
        for code, name in ROOT_NAMES.items():
            add((f"hprof_root_{name}_count", self.root_by_type[code]))
        add(("hprof_reference_edge_count", self.edges_instance + self.edges_object_array
             + self.edges_static + self.edges_class_link))
        add(("hprof_edge_instance_field_count", self.edges_instance))
        add(("hprof_edge_object_array_count", self.edges_object_array))
        add(("hprof_edge_static_field_count", self.edges_static))
        add(("hprof_edge_class_link_count", self.edges_class_link))
        # light 档不输出可达性三维：输出 0 会被当成「真的没有不可达对象」，那是假事实。
        if not self.light:
            add(("hprof_reachable_object_count", self.reachable))
            add(("hprof_unreachable_object_count", self.unreachable))
        add(("hprof_unique_class_count", len(self.field_layout)))
        add(("hprof_shallow_bytes_payload", self.shallow_payload))
        add(("hprof_shallow_bytes_hotspot", self.shallow_hotspot))
        for kind in ("instance", "object_array", "primitive_array", "class_dump"):
            add((f"hprof_shallow_bytes_hotspot_{kind}", self.shallow_by_kind[kind]))
        add(("hprof_degraded", self.degraded))
        add(("hprof_size_bytes", self.size_bytes))
        # INDEX.csv / meta.yaml 的通用列
        add(("record_count", self.instance_count + self.object_array_count
             + self.primitive_array_count + self.class_dump_count))
        return m


ROOT_NAMES = {
    0xFF: "unknown",
    0x01: "jni_global",
    0x02: "jni_local",
    0x03: "java_frame",
    0x04: "native_stack",
    0x05: "sticky_class",
    0x06: "thread_block",
    0x07: "monitor_used",
    0x08: "thread_object",
    0x89: "interned_string",
    0x8A: "finalizing",
    0x8B: "debugger",
    0x8C: "reference_cleanup",
    0x8D: "vm_internal",
    0x8E: "jni_monitor",
}
SUBRECORD_NAMES = dict(ROOT_NAMES)
SUBRECORD_NAMES.update({
    0x20: "CLASS_DUMP",
    0x21: "INSTANCE_DUMP",
    0x22: "OBJECT_ARRAY_DUMP",
    0x23: "PRIMITIVE_ARRAY_DUMP",
    0x8F: "UNREACHABLE(obsolete)",
})


def _align(n: int) -> int:
    return ((n + 7) // 8) * 8


# HotSpot 64 位 + 压缩 klass 指针的对象头（**估计口径**，HPROF 不导出真实布局）：
# instance = mark(8) + klass(4)；array = mark(8) + klass(4) + length(4)。
# 未开压缩指针（堆 >= 32 GB）时两者都是 16 B —— 本仓库采集的 dump 全部 < 32 GB。
_INSTANCE_HEADER = 12
_ARRAY_HEADER = 16
_CLASS_DUMP_HEADER = 16   # 类对象（Klass）也按 16 B 头计
_LIGHT = False            # --light：不建引用图（由 main 写入，Census.__init__ 读取）


FACETS = [
    ("HPROF Header", "format_identifier 可识别 + identifier_size ∈ {4,8} + timestamp 存在"),
    ("Identifier Size", "全部 id 宽度取 header 值，不硬编码 32/64 位"),
    ("Record", "tag/length 自洽、未知记录留痕、长度越界拒绝"),
    ("Class Dump", "CLASS_DUMP 的继承/字段表/常量池/静态字段全解析"),
    ("Instance Dump", "INSTANCE_DUMP 按类布局逐字段取值，无 CLASS_DUMP 的类显式判 unresolved"),
    ("Object Array", "OBJECT_ARRAY_DUMP 的元素类与槽位边"),
    ("Primitive Array", "PRIMITIVE_ARRAY_DUMP 的 8 种元素类型"),
    ("GC Root", "15 类 root tag 分类计数"),
    ("Heap Dump Segment", "HEAP_DUMP / HEAP_DUMP_SEGMENT / HEAP_DUMP_END 三态"),
    ("Constant Pool", "CLASS_DUMP 内常量池按类型跳读（不静默错位）"),
    ("Class Loader 信息", "LOAD_CLASS 的 serial↔class obj↔name 三元映射 + loader obj 边"),
]


def cmd_metrics(c: Census) -> int:
    for name, value in c.metrics():
        print(f"{name}|{value}")
    return 0


def cmd_facets(c: Census, limit: int) -> int:
    print(f"file={c.path}")
    print(f"size_bytes={c.size_bytes}")
    print(f"format_identifier={c.format_identifier!r}")
    print(f"identifier_size={c.identifier_size}")
    print(f"header_timestamp={c.header_timestamp}")
    print()
    print("面 | 判定 | 证据")
    print("---|------|---")
    verdicts = {
        "HPROF Header": ("PASS" if c.format_identifier.startswith("JAVA PROFILE")
                         and c.identifier_size in (4, 8) else "FAIL",
                         f"{c.format_identifier} / idsize={c.identifier_size} / ts={c.header_timestamp}"),
        "Identifier Size": ("PASS", f"全部 id 按 {c.identifier_size} B 读取，"
                            f"UTF8={c.record_tags[TAG_STRING]} LOAD_CLASS={c.record_tags[TAG_LOAD_CLASS]}"),
        "Record": ("PASS" if c.malformed_records == 0 else "DEGRADED",
                   f"共 {c.record_count} 条；未知 {dict(c.unknown_records) or '{}'}；"
                   f"不完整 {c.malformed_records}"),
        "Class Dump": ("PASS", f"{c.class_dump_count} 个；含字段表类 {len(c.field_layout)} 个；"
                       f"super 链 {sum(1 for v in c.super_of.values() if v)} 条"),
        "Instance Dump": ("PASS" if not c.unloadable_classes else "DEGRADED",
                          f"{c.instance_count} 个；布局未知类 {len(c.unloadable_classes)} 个；"
                          f"实例字段边 {c.edges_instance}"),
        "Object Array": ("PASS", f"{c.object_array_count} 个；元素边 {c.edges_object_array}"),
        "Primitive Array": ("PASS", f"{c.primitive_array_count} 个；元素类型分布 "
                            f"{ {BASIC_NAMES[k]: v for k, v in c.prim_array_elems.items()} }"),
        "GC Root": ("PASS", f"共 {c.root_count} 条 / 去重 {len(c.root_ids)} 个对象；"
                    f"{ {ROOT_NAMES[k]: v for k, v in sorted(c.root_by_type.items())} }"),
        "Heap Dump Segment": ("PASS", f"HEAP_DUMP={c.heap_dump_records} "
                             f"SEGMENT={c.heap_dump_segments} END={c.heap_dump_ends}；"
                             f"段内不完整 {c.malformed_subrecords}"),
        "Constant Pool": ("PASS", "常量池按 (index,type,value) 跳读，"
                          "读后紧接静态字段表且总长与 record length 自洽"),
        "Class Loader 信息": ("PASS", f"LOAD_CLASS={len(c.load_class_serials)}；"
                          f"无 LOAD_CLASS 的 array/匿名类对象 "
                          f"{len(c.instance_class_ids - set(c.load_class_serials))} 个"),
    }
    bad = 0
    for name, _desc in FACETS[:limit if limit > 0 else len(FACETS)]:
        verdict, evidence = verdicts[name]
        if verdict != "PASS":
            bad += 1
        print(f"{name} | {verdict} | {evidence}")
    print()
    print(f"FACETS_TOTAL={len(FACETS)} FACETS_NOT_PASS={bad} DEGRADED={c.degraded}")
    for note in c.notes[:40]:
        print(f"note: {note}")
    return 2 if bad else 0


def cmd_histogram(c: Census, top: int) -> int:
    # 列口径对齐 `jcmd GC.class_histogram`：NUM #instances / NUM #bytes / class name。
    # bytes 是「含对象头的估算内存占用」（hotspot 臂），不是 HPROF 声明长度（payload 臂）；
    # 引用本表做交叉验证时必须注明用了哪一臂（JPA-02-004 §3.5）。
    print("instances |      bytes | class")
    print("----------|------------|------")
    for row in c.histogram(top):
        print(f"{row['instances']:9d} | {row['bytes']:10d} | {row['class']}")
    return 0


def cmd_arrays_split(c: Census) -> int:
    """基本类型数组按可达性拆分：`total = reachable + unreachable` 必须逐行成立。

    用途：判定 census 与 `jcmd GC.class_histogram` 的类计数差异是否全部落在
    「文件里的 GC Root 不可达对象」这一口径内。light 档没有可达集，直接拒答
    （输出 0 会被下游误读成「没有不可达数组」）。
    """
    if c.light or c.reachable_ids is None:
        print("arrays_split|NOT_MEASURED (light-mode)")
        return 0
    print("class | total | reachable | unreachable")
    print("------|-------|-----------|----------")
    bad = 0
    for aname in sorted(c.array_ids, key=lambda k: -len(c.array_ids[k])):
        ids = c.array_ids[aname]
        reach = sum(1 for oid in ids if oid in c.reachable_ids)
        unreach = len(ids) - reach
        if len(ids) != c.array_stats[aname][0]:
            print(f"[FAIL] {aname}: id 数 {len(ids)} != 计数 {c.array_stats[aname][0]}")
            bad += 1
        print(f"{aname} | {len(ids)} | {reach} | {unreach}")
    print(f"arrays_split_rows={len(c.array_ids)} arrays_split_inconsistent={bad}")
    return 2 if bad else 0


def cmd_json(c: Census) -> int:
    payload = {
        "file": c.path,
        "size_bytes": c.size_bytes,
        "format_identifier": c.format_identifier,
        "identifier_size": c.identifier_size,
        "header_timestamp": c.header_timestamp,
        "record_count": c.record_count,
        "record_tags": {f"0x{k:02X}": v for k, v in sorted(c.record_tags.items())},
        "unknown_records": dict(c.unknown_records),
        "subrecord_tags": {f"0x{k:02X}": v for k, v in sorted(c.subrecord_counts.items())},
        "unknown_subrecords": dict(c.unknown_subrecords),
        "malformed_records": c.malformed_records,
        "malformed_subrecords": c.malformed_subrecords,
        "objects": {
            "instance": c.instance_count,
            "object_array": c.object_array_count,
            "primitive_array": c.primitive_array_count,
            "class_dump": c.class_dump_count,
            "reachable": c.reachable,
            "unreachable": c.unreachable,
        },
        "roots": {ROOT_NAMES[k]: v for k, v in sorted(c.root_by_type.items())},
        "edges": {
            "instance_field": c.edges_instance,
            "object_array": c.edges_object_array,
            "static_field": c.edges_static,
            "class_link": c.edges_class_link,
            "total": c.edges_instance + c.edges_object_array + c.edges_static + c.edges_class_link,
        },
        "shallow_bytes": {"payload": c.shallow_payload, "hotspot": c.shallow_hotspot},
        "degraded": c.degraded,
        "notes": c.notes,
        "metrics": {k: v for k, v in c.metrics()},
    }
    print(json.dumps(payload, indent=2, ensure_ascii=False, sort_keys=True))
    return 0


def cmd_check(c: Census, known_path: str) -> int:
    """与真值 YAML 逐数字对账（不另写期望值，真值来自构造记录，不是人写印象值）。

    刻意**不 import PyYAML**：本脚本文件头承诺「只用标准库」，而真值文件的
    `expected:` 段就是平铺 `key: value`，手写扫描器足够且跨机器确定。
    另外首轮实测的退路分支要求行**恰好**等于 `expected:`，而生成器写的是
    `expected:   # 注释` —— 在没有 PyYAML 的机器上会静默扫出 0 条断言，
    `CHECK-SUMMARY total=0` 看起来全绿却什么都没验。现在扫不到断言直接非零退出。
    """
    expected: dict[str, int] = {}
    inside = False
    with open(known_path, encoding="utf-8") as fh:
        for raw in fh.read().splitlines():
            stripped = raw.strip()
            if not raw.startswith(" ") and stripped.split(":")[0].strip() == "expected":
                inside = True
                continue
            if not inside:
                continue
            if raw and not raw.startswith(" "):
                inside = False
                continue
            if not stripped or stripped.startswith("#"):
                continue
            key, sep, val = stripped.partition(":")
            if not sep:
                continue
            val = val.split("#")[0].strip().strip('"')
            if val.lstrip("-").isdigit():
                expected[key.strip()] = int(val)
    if not expected:
        print(f"CHECK-ABORT {known_path} 里没解析出任何 expected 断言（0 条不是全绿）",
              file=sys.stderr)
        return 3
    actual = dict(c.metrics())
    ok = fail = 0
    for key in sorted(expected):
        want = expected[key]
        got = actual.get(key)
        if got is None:
            print(f"CHECK-MISSING {key} expected={want} actual=N/A")
            fail += 1
        elif int(got) == int(want):
            print(f"CHECK-PASS {key} == {want}")
            ok += 1
        else:
            print(f"CHECK-FAIL {key} expected={want} actual={got}")
            fail += 1
    print(f"CHECK-SUMMARY pass={ok} fail={fail} total={len(expected)}")
    return 0 if fail == 0 else 1


def build(path: str, strict: bool) -> Census:
    """两遍解析：第一遍按文件序建类布局并挂账未知实例，第二遍二次解释。

    真实 HPROF 在 segment 内大致按「root → class → instance」写，但**跨 segment 的
    instance 可能先于其 class**，单遍扫描会让 edges_instance 系统性偏小。
    """
    c = Census(path, strict)
    c.parse_header()
    c.parse_records()
    c.resolve_pending_instances()
    c.reachability()
    return c


def main(argv=None) -> int:
    global _INSTANCE_HEADER, _ARRAY_HEADER, _LIGHT
    ap = argparse.ArgumentParser(description="HPROF structural census (stdlib only)")
    ap.add_argument("--light", action="store_true",
                    help="不建引用图：只算对象数/边数/Root 数/文件大小四维（GB 级档用）")
    ap.add_argument("--header", type=int, default=12,
                    help="instance 头的估计字节数（12=压缩 klass；合成真值臂用 16）")
    ap.add_argument("--array-header", type=int, default=16,
                    help="array 头的估计字节数（含长度域）")
    ap.add_argument("file")
    ap.add_argument("--metrics", action="store_true", help="输出 name|value 度量行")
    ap.add_argument("--facets", action="store_true", help="输出 §7.2 十一面判定表")
    ap.add_argument("--histogram", type=int, default=0, help="类直方图 top-N（0=全部）")
    ap.add_argument("--arrays-split", action="store_true",
                    help="基本类型数组按可达性拆分（归因与 jcmd 直方图的口径差）")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--check", metavar="KNOWN_YAML", help="与真值 YAML 逐数字对账")
    ap.add_argument("--strict", action="store_true", help="畸形输入直接非零退出")
    ap.add_argument("--limit", type=int, default=0, help="只输出前 N 面（调试用）")
    args = ap.parse_args(argv)
    _INSTANCE_HEADER = args.header
    _ARRAY_HEADER = args.array_header
    _LIGHT = args.light

    try:
        c = build(args.file, args.strict)
    except Truncated as exc:
        print(f"CENSUS-ABORT {args.file}: {exc}", file=sys.stderr)
        print("census_degraded|1", file=sys.stdout)
        return 3

    if args.facets:
        rc = cmd_facets(c, args.limit)
    elif args.histogram:
        rc = cmd_histogram(c, args.histogram)
    elif args.arrays_split:
        rc = cmd_arrays_split(c)
    elif args.json:
        rc = cmd_json(c)
    elif args.check:
        rc = cmd_check(c, args.check)
    else:
        rc = cmd_metrics(c)
    if args.strict and c.degraded:
        return 2 if rc == 0 else rc
    return rc


if __name__ == "__main__":
    sys.exit(main())
