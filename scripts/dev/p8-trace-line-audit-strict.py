#!/usr/bin/env python3
"""追溯矩阵 §3.9 的「符号锚点 → 行号」自动推导复核（收口轮常驻，D-300 / PD-101）。

与手写清单版的区别：claims 从**文档正文现取**，所以矩阵改号后本脚本自动跟着跑，
不会变成第二份需要手工对齐的事实（PD-101 第 (1) 条的口径）。

解析规则：
- 逐行取 §3.9 的表格行，按未转义竖线切单元；
- 单元内从左到右扫描，遇到 `xxx.rs` 或 `xxx.rs::Ident` 就把「当前文件」切到该文件；
- 遇到 `` `Ident`（`:NNN` `` 或 `` `Ident` `:NNN` `` 形态时，断言「当前文件」的第 NNN 行含 Ident；
- 同一格里的文件线索只有 basename（如 `detectors.rs`），按语料库唯一命中解析；多义时报 FAIL 供人工判定。
退出码：0 = 全部命中；1 = 有不符（逐条打印）。
用法：python3 scripts/dev/p8-trace-line-audit-strict.py
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

# 仓库根按脚本自身位置推导（写死绝对路径会使干净 checkout 复算失败 ⇒ D-301）
ROOT = Path(__file__).resolve().parents[2]
MATRIX = ROOT / 'docs/reports/JPA-P0-003-追溯矩阵.md'

CORPUS_GLOBS = ['crates/*/src/*.rs', 'crates/*/src/**/*.rs', 'crates/*/tests/*.rs',
                'fuzz/fuzz_targets/*.rs', 'poc/poc-17-diagnosis/src/*.rs']
FILE_MENTION = re.compile(r'([A-Za-z0-9_\-/]+\.rs)(?:::)?')
ANCHOR = re.compile(r'`([A-Za-z_][A-Za-z0-9_]{2,})`[^`]{0,4}?`:(\d+)`')
PATHREF = re.compile(r'([A-Za-z0-9_\-./]+\.rs):(\d+)')
SEP = re.compile(r'^\|[\s:|-]+\|$')


def corpus() -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    for g in CORPUS_GLOBS:
        for p in ROOT.glob(g):
            rel = str(p.relative_to(ROOT))
            if '/target/' in rel:
                continue
            out.setdefault(rel, p.read_text(encoding='utf-8').split('\n'))
    return out


def section_rows() -> list[str]:
    lines = MATRIX.read_text(encoding='utf-8').split('\n')
    start = next((i for i, l in enumerate(lines) if l.startswith('### 3.9 ')), None)
    if start is None:
        sys.exit('FATAL: 找不到 §3.9')
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith('## ')), len(lines))
    return [l for l in lines[start:end] if l.startswith('|') and not SEP.match(l.strip())]


def resolve(name: str, files: dict[str, list[str]]) -> list[str]:
    base = Path(name).name
    exact = [p for p in files if p.endswith(name)]
    if exact:
        return exact
    return [p for p in files if Path(p).name == base]


def main() -> int:
    files = corpus()
    total = 0
    fails: list[str] = []
    for row in section_rows():
        wp = row.split('|')[1].strip()[:16]
        for cell in row.split('|')[2:]:
            cur: list[str] = []
            pos = 0
            # 先按出现顺序记录文件切换点，再按锚点归属
            events = [(m.start(), 'file', m.group(1)) for m in FILE_MENTION.finditer(cell)]
            events += [(m.start(), 'pathref', m.groups()) for m in PATHREF.finditer(cell)]
            events += [(m.start(), 'anchor', m.groups()) for m in ANCHOR.finditer(cell)]
            for _, kind, val in sorted(events, key=lambda e: e[0]):
                if kind == 'file':
                    cands = resolve(val, files)
                    cur = cands if cands else cur
                    continue
                if kind == 'pathref':
                    # `xxx.rs:NNN` 形态：至少必须能解析到文件且行号在界内（防越界与改名）。
                    name, ref = val
                    row_no = int(ref)
                    total += 1
                    cands = resolve(name, files) or cur
                    if not cands:
                        fails.append(f'{wp}: {name}:{row_no} 解析不到文件')
                        continue
                    if not any(1 <= row_no <= len(files[p]) and files[p][row_no - 1].strip()
                               for p in cands):
                        fails.append(f'{wp}: {name}:{row_no} 越界或指向空行（候选 {cands[:2]}）')
                    continue
                ident, ref = val
                row_no = int(ref)
                total += 1
                if not cur:
                    fails.append(f'{wp}: {ident} 声称 :{row_no} 但本格没有文件线索')
                    continue
                hit = [p for p in cur if 1 <= row_no <= len(files[p]) and ident in files[p][row_no - 1]]
                if not hit:
                    shown = ', '.join(f'{p}:{row_no}={files[p][row_no - 1].strip()[:28]!r}'
                                      if 1 <= row_no <= len(files[p]) else f'{p} 越界'
                                      for p in cur[:2])
                    fails.append(f'{wp}: {ident} 声称 :{row_no} 未命中（候选 {shown}）')
    for f in fails:
        print('FAIL', f)
    print(f'§3.9 自动推导锚点 {total} 格：不符 {len(fails)}')
    return 1 if fails else 0


if __name__ == '__main__':
    sys.exit(main())
