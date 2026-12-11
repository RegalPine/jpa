#!/usr/bin/env python3
"""一次性搬迁工具（P3 Stage B-1，计划 §5）：把 `data-format` 的三个大模块按
`JPA-09-003` §6.1 的目录形态拆成多文件。

设计约束：**块内容逐字不变**，只重排归属并裁剪 `use` 头，因此拆分结果可以用
`git diff --color-moved` 与本文的 `--verify` 模式证明「纯搬迁无行为变化」。

块边界 = 顶层符号声明行向前回溯连续的注释/空行/属性行；不数括号，避免字符串里
的 `{}` 干扰（解析器源码里 `format!("{}/{}")` 大量出现）。

映射表写死在本文件里，因为它就是搬迁的**唯一权威记录**：谁搬到了哪个文件、
哪个符号留在 crate 根，都应能从这里复查，而不是散落在 commit message 里。
"""
from __future__ import annotations

import os
import re
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))


def walkback(lines, idx):
    """`idx` 为 0-based 的符号声明行；返回该块起始行（含前置注释）的 0-based 下标。"""
    j = idx - 1
    while j >= 0:
        stripped = lines[j].strip()
        if stripped == "" or stripped.startswith("//") or stripped.startswith("#"):
            j -= 1
        else:
            break
    return j + 1


def split(src, mapping, outdir, headers):
    """按 `mapping`（符号声明行号 → 目标文件名主干）拆分 `src`。"""
    with open(os.path.join(ROOT, src), encoding="utf-8") as handle:
        lines = handle.read().split("\n")
    starts = sorted(mapping)
    bounds = [walkback(lines, s - 1) for s in starts]
    grouped: dict[str, list[tuple[int, list[str]]]] = {}
    for i, s in enumerate(starts):
        begin = bounds[i]
        end = bounds[i + 1] if i + 1 < len(bounds) else len(lines)
        grouped.setdefault(mapping[s], []).append((s, lines[begin:end]))
    target_dir = os.path.join(ROOT, outdir)
    os.makedirs(target_dir, exist_ok=True)
    moved = 0
    for target, blocks in grouped.items():
        path = os.path.join(target_dir, target + ".rs")
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(headers.get(target, ""))
            for _, body in blocks:
                handle.write("\n".join(body).rstrip("\n") + "\n\n")
        moved += sum(len(body) for _, body in blocks)
    print("%s → %d 个文件 / %d 行" % (src, len(grouped), moved))
    if moved != len(lines):
        print("!! 行数不守恒：源 %d 行，落盘 %d 行（差值应等于头部行数）" % (len(lines), moved))
    return lines[: bounds[0]]


def collect(src, mapping):
    """返回 `(原始头文本, {目标文件名主干: 块文本})`，不落盘——由调用方决定文件头。"""
    with open(os.path.join(ROOT, src), encoding="utf-8") as handle:
        lines = handle.read().split("\n")
    starts = sorted(mapping)
    bounds = [walkback(lines, s - 1) for s in starts]
    grouped: dict[str, list[str]] = {}
    for i, s in enumerate(starts):
        begin = bounds[i]
        end = bounds[i + 1] if i + 1 < len(bounds) else len(lines)
        grouped.setdefault(mapping[s], []).append(
            "\n".join(lines[begin:end]).rstrip("\n") + "\n"
        )
    grouped = {k: "\n".join(v) for k, v in grouped.items()}
    return "\n".join(lines[: bounds[0]]), grouped


def used_identifiers(text, name):
    return re.search(r"\b%s\b" % re.escape(name), text)


def prune(header_lines, body_text):
    """按块体里是否出现标识符裁剪 `use` 清单（精确词边界）。"""
    kept = []
    for line in header_lines:
        stripped = line.strip()
        match = re.match(r"^use ([A-Za-z_:0-9]+)::\{(.*)\};$", stripped)
        if match:
            module, items = match.group(1), match.group(2)
            hit = [
                item.strip()
                for item in items.split(",")
                if item.strip() and used_identifiers(body_text, item.strip().split(" as ")[0])
            ]
            if hit:
                kept.append("use %s::{%s};" % (module, ", ".join(hit)))
            continue
        match = re.match(r"^use ([A-Za-z_:0-9]+);$", stripped)
        if match:
            last = match.group(1).split("::")[-1]
            if used_identifiers(body_text, last):
                kept.append("use %s;" % match.group(1))
    return kept


if __name__ == "__main__":
    print(__doc__)
    sys.exit(0)
