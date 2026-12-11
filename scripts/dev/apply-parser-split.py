#!/usr/bin/env python3
"""P3 Stage B-1 搬迁驱动：`data-format/src/{jfr,gc_log,thread_dump}.rs` →
`crates/parser-{jfr,gc-log,thread-dump}/src/*.rs`（计划 §5）。

映射表 = 本次搬迁的唯一权威记录（符号声明行号 → 目标文件）。运行前请先看
`split-module.py` 的模块文档；本脚本只做「按块搬运 + 按块体裁剪 use」，
不写任何业务逻辑，因此 diff 里出现的每一行都应当能在原文件里逐字找到。
"""
from __future__ import annotations

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from importlib import import_module

mod = import_module("split-module")
collect = mod.collect
prune = mod.prune
ROOT = mod.ROOT

# —— 三个源文件的符号 → 目标文件映射（行号取自拆分前的原文件）——
JFR = {
    102: "chunk",
    105: "chunk",
    108: "chunk",
    114: "chunk",
    117: "chunk",
    120: "lib",  # pub mod jfr_issue —— 逐字搬进 crate 根，保持 `crate::jfr_issue::X` 可解析
    159: "lib",  # pub mod record_type —— 同上
    192: "chunk",
    213: "chunk",
    290: "chunk",
    303: "chunk",
    316: "chunk",
    324: "chunk",
    343: "chunk",
    356: "chunk",
    394: "chunk",
    514: "normalizer",
    527: "normalizer",
    565: "normalizer",
    588: "normalizer",
    627: "normalizer",
    655: "normalizer",
    666: "tool",
    685: "tool",
    692: "tool",
    800: "tool",
    805: "tool",
    819: "tool",
    833: "tool",
    870: "metadata",
    883: "metadata",
    894: "metadata",
    968: "metadata",
    977: "event",
    996: "event",
    1009: "print_json",
    1012: "print_json",
    1022: "print_json",
    1037: "print_json",
    1059: "event",
    1088: "stack_trace",
    1111: "stack_trace",
    1128: "print_json",
    1165: "print_json",
    1172: "print_json",
    1183: "print_json",
    1193: "event",
    1198: "event",
    1216: "normalizer",
    1279: "normalizer",
    1345: "normalizer",
    1417: "normalizer",
    1426: "normalizer",
    1435: "stack_trace",
    1477: "metadata",
    1546: "normalizer",
    1563: "normalizer",
    1583: "normalizer",
    1622: "parser",
    1628: "parser",
    1868: "parser",
    2163: "parser",
    2197: "tests",
}

GC_LOG = {
    44: "lib",  # GC_LOG_PARSER_ID
    47: "lib",  # GC_LOG_PARSER_VERSION
    50: "lib",  # ROTATION_TOLERANCE_NS
    57: "lib",  # pub mod record_type
    98: "lib",  # pub mod gc_issue
    124: "detector",
    131: "detector",
    146: "normalizer",
    163: "normalizer",
    241: "tokenizer",  # Line
    254: "grammar",  # SizeUnit
    271: "grammar",  # SizeValue
    278: "grammar",
    315: "grammar",  # UsageTriple
    328: "grammar",
    356: "grammar",
    379: "grammar",
    401: "grammar",
    408: "grammar",
    464: "grammar",
    482: "grammar",
    498: "tokenizer",  # Decorators
    512: "tokenizer",
    557: "tokenizer",
    566: "tokenizer",  # TagKind
    581: "tokenizer",
    629: "grammar",  # PAUSE_LEVELS
    642: "grammar",  # UnifiedLine
    665: "grammar",
    781: "grammar",
    807: "grammar",  # LegacyLine
    820: "grammar",
    860: "grammar",
    871: "normalizer",  # Cycle
    891: "normalizer",
    929: "normalizer",  # Anchor
    935: "normalizer",
    961: "tokenizer",  # to_cow
    970: "normalizer",  # Tally
    983: "normalizer",
    988: "normalizer",
    1000: "parser",  # GcLogParser
    1005: "parser",
    1243: "normalizer",  # Session
    1254: "normalizer",
    1847: "normalizer",
    1874: "parser",  # impl Parser
    2387: "tests",
}

THREAD_DUMP = {
    54: "lib",  # THREAD_DUMP_PARSER_ID
    57: "lib",  # THREAD_DUMP_PARSER_VERSION
    65: "lib",  # pub mod record_type
    110: "lib",  # pub mod td_issue
    145: "thread",  # ThreadState
    162: "thread",
    249: "grammar",  # MonitorLine
    262: "grammar",  # MonitorKind
    273: "grammar",
    285: "grammar",
    340: "grammar",
    362: "grammar",  # ThreadHeader
    392: "grammar",
    394: "grammar",
    542: "grammar",  # TextLine
    557: "grammar",  # split_lines
    579: "grammar",  # ThreadBlock
    615: "grammar",
    618: "grammar",
    620: "grammar",
    742: "grammar",
    756: "grammar",  # DeadlockSection
    774: "grammar",
    775: "grammar",
    777: "grammar",
    779: "grammar",
    849: "grammar",
    858: "grammar",  # DumpSnapshot
    893: "grammar",
    932: "detector",  # DUMP_TITLE
    935: "detector",
    959: "detector",
    971: "detector",
    980: "detector",
    990: "detector",
    997: "detector",
    1008: "detector",
    1032: "grammar",  # split_snapshots
    1067: "grammar",
    1185: "grammar",
    1209: "thread",  # ThreadIdentity
    1225: "thread",
    1297: "parser",  # ThreadDumpParser
    1302: "parser",
    1364: "normalizer",  # Tally
    1382: "normalizer",  # Session
    1398: "normalizer",  # snapshot_fields
    1475: "normalizer",
    2165: "normalizer",
    2173: "detector",  # version_support
    2183: "parser",  # impl Parser
    2597: "tests",
}

# 每个目标文件的一句话职责注释（JPA-07-004 的小节号在原文核对过）。
DOCS = {
    "crates/parser-jfr/src": {
        "chunk": "JPA-07-004 §7.2/§7.3：chunk 头解码与多 chunk 链式遍历（含 magic 扫描的假边界辨析）。",
        "metadata": "JPA-07-004 §7.3 事件类型元数据 + §13 的类型记录产出。",
        "event": "JPA-07-004 §7.4 事件字段模型与时间/周期换算。",
        "stack_trace": "JPA-07-004 §7.5 栈帧与线程身份（含 §7.7 内联帧来源缺口）。",
        "print_json": "JPA-07-004 §7.6 外部工具 `jfr print --json` 输出的解码与防御性上限。",
        "tool": "JPA-07-004 §7.6/§8 外部 `jfr` 工具的发现、调用与 `summary` 文本解析。",
        "normalizer": "JPA-07-004 §7.8 事件分类与规范化记录产出（八类输出的映射点）。",
        "parser": "解析器入口：`JfrParser` 状态机与 §4.1 `Parser` trait 四元接口实现。",
        "tests": "单元用例（搬迁自 P2 的 `jfr::tests`，逐条未改断言）。",
    },
    "crates/parser-gc-log/src": {
        "detector": "§9.3 阶段 1 格式识别：Unified（JDK 9+）与 Legacy（JDK 8）两代判据。",
        "tokenizer": "§9.3 阶段 3 Tokenization：装饰器前缀、标签、行切片，只切字段不判语义。",
        "grammar": "§9.3 阶段 4 Grammar Parsing：Unified/Legacy 行文法与堆用量取值。",
        "normalizer": "§9.3 阶段 5 Semantic Mapping：GC 周期聚合、Pause/堆变化记录与 Collector 归一化。",
        "parser": "解析器入口：`GcLogParser` 与会话状态机的四元接口实现。",
        "tests": "单元用例（搬迁自 P2 的 `gc_log::tests`，逐条未改断言）。",
    },
    "crates/parser-thread-dump/src": {
        "detector": "§10.2 格式识别：dump 标题、时间戳、PID/SMR 段与 JDK 版本判据。",
        "grammar": "§10.3/§10.4 行与块文法：线程头、栈行、监视器行、死锁段、快照切分。",
        "thread": "§10.5 线程身份与状态：`ThreadState` 归一化与 `ThreadIdentity`（虚拟线程不混淆）。",
        "normalizer": "§10.6 语义映射：快照字段、锁/等待关系记录与会话统计。",
        "parser": "解析器入口：`ThreadDumpParser` 与 `Parser` trait 实现。",
        "tests": "单元用例（搬迁自 P2 的 `thread_dump::tests`，逐条未改断言）。",
    },
}


def libinline(outdir):
    """crate 根的内联模块块暂存处（按 crate 名区分，避免互相覆盖）。"""
    return "/tmp/lib-inline-%s.txt" % outdir.split("/")[-2]


def run(src, mapping, outdir):
    header, bodies = collect(src, mapping)
    for target, body in sorted(bodies.items()):
        if target == "lib":
            # crate 根由本脚本之外手写；这里把逐字块交出来给人工拼接。
            with open("%s" % libinline(outdir), "w", encoding="utf-8") as fh:
                fh.write(body)
            print("  lib 内联块 → %s" % libinline(outdir))
            continue
        path = os.path.join(ROOT, outdir, target + ".rs")
        if target == "tests":
            # **逐字保留** `#[cfg(test)] mod tests { … }` 外壳，由 lib.rs 用
            # `include!("tests.rs")` 拼回 crate 根：这样块里的 `use super::*` 仍
            # 指向 crate 根，断言与夹具一行都不用改。
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(
                    "// 搬迁自 P2 的同名单元用例模块（断言与夹具未改）。\n"
                    "// 本文件被 lib.rs 以 `include!` 拼到 crate 根，因此不得写 `//!` 内部文档。\n"
                    + body
                )
            print("  %s/%s.rs  (逐字 %d 行)" % (outdir, target, body.count("\n")))
            continue
        uses = prune(header.split("\n"), body)
        docs = DOCS[outdir].get(target, "")
        with open(path, "w", encoding="utf-8") as fh:
            if docs:
                fh.write("//! %s\n\n" % docs)
            # 兄弟模块的公开项一律经 crate 根可达（lib.rs 做 `pub use X::*`）。
            fh.write("use crate::*;\n")
            for line in uses:
                fh.write(line + "\n")
            fh.write("\n" + body)
        print("  %s/%s.rs  (use %d 行)" % (outdir, target, len(uses)))


if __name__ == "__main__":
    run("crates/data-format/src/jfr.rs", JFR, "crates/parser-jfr/src")
    run("crates/data-format/src/gc_log.rs", GC_LOG, "crates/parser-gc-log/src")
    run("crates/data-format/src/thread_dump.rs", THREAD_DUMP, "crates/parser-thread-dump/src")
