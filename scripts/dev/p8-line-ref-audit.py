#!/usr/bin/env python3
"""P8 交付文档里 `xxx.rs:NNN` 形态源码行号引用的取证清单（收口终检 fx10）。

解析规则：
- 引用带目录前缀时按前缀精确匹配；只给 basename 时用文档正文里出现过的目录线索兜底。
- 每条输出「文档行号 / 引用原文 / 解析到的文件 / 该行现内容」，供逐条判定是否需改。
只读，不写盘。用法：python3 scripts/dev/p8-line-ref-audit.py [--only <docglob>]
"""
from __future__ import annotations

import glob
import re
import sys
from pathlib import Path

# 仓库根按脚本自身位置推导（写死绝对路径会使干净 checkout 复算失败 ⇒ D-301）
ROOT = Path(__file__).resolve().parents[2]

DOCS = [
    'docs/reports/JPA-P8-入口门禁判定与合规偏差.md',
    'docs/reports/JPA-P8-首轮交付物清单.md',
    'docs/reports/baseline/P8-检测开销画像.md',
    'docs/reports/fuzz/P8-Fuzz-基线.md',
    'docs/adr/JPA-ADR-009-根因结论词表与指纹投影口径.md',
]
DOCS += sorted(glob.glob('docs/reports/POC-17*.md'))
# 追溯矩阵只检 §3.9（P8 段）
MATRIX = 'docs/reports/JPA-P0-003-追溯矩阵.md'

REF = re.compile(r'`?([A-Za-z0-9_\-./]+\.rs):(\d{1,5})`?')


def rs_index() -> dict[str, list[str]]:
    idx: dict[str, list[str]] = {}
    for p in ROOT.rglob('*.rs'):
        s = str(p.relative_to(ROOT))
        if '/target/' in s or '/.git/' in s:
            continue
        idx.setdefault(p.name, []).append(s)
    return idx


def resolve(name: str, idx: dict[str, list[str]], hint: str) -> list[str]:
    base = Path(name).name
    cands = idx.get(base, [])
    if '/' in name:
        return [c for c in cands if c.endswith(name)] or cands
    # 只给 basename：用引用前后 80 字里的目录线索收窄
    scored = []
    for c in cands:
        parts = Path(c).parts
        score = sum(1 for d in parts[:-1] if d in hint)
        if '.scratch/' in c:
            score -= 5
        if '/tests/' in c and 'tests' not in hint:
            score -= 1
        scored.append((score, c))
    scored.sort(reverse=True)
    return [c for _, c in scored[:2]]


def anchor_of(text: str, end: int) -> str | None:
    """引用后面紧跟的反引号标识符（`a.rs:123 fn_name` / `a.rs:123 the_xxx`）就是断言锚点。"""
    m = re.match(r'[` ]*([A-Za-z_][A-Za-z0-9_]{3,})', text[end:])
    return m.group(1) if m else None


def main() -> int:
    idx = rs_index()
    only = None
    if '--only' in sys.argv:
        only = sys.argv[sys.argv.index('--only') + 1]
    total = 0
    drift = 0
    for doc in [MATRIX] + DOCS:
        if only and only not in doc:
            continue
        lines = (ROOT / doc).read_text(encoding='utf-8').split('\n')
        lo, hi = 0, len(lines)
        if doc == MATRIX:
            lo = next(i for i, l in enumerate(lines) if l.startswith('### 3.9 '))
            hi = next(i for i in range(lo + 1, len(lines)) if lines[i].startswith('## '))
        for i in range(lo, hi):
            text = lines[i]
            for m in REF.finditer(text):
                name, row = m.group(1), int(m.group(2))
                hint = text[max(0, m.start() - 90):m.end() + 40]
                cands = resolve(name, idx, hint)
                total += 1
                ctx = text[max(0, m.start() - 34):m.end() + 4].replace('\n', ' ')
                if not cands:
                    drift += 1
                    print(f'[{doc}:{i + 1}] MISS  {name}:{row} 无同名文件 | …{ctx}…')
                    continue
                for c in cands[:1]:
                    src = (ROOT / c).read_text(encoding='utf-8').split('\n')
                    got = src[row - 1].strip()[:46] if 1 <= row <= len(src) else f'越界（{len(src)} 行）'
                    # 锚点判定：引用后紧跟的标识符必须落在该行；没有显式锚点时只报内容供人工判
                    anc = anchor_of(text, m.end())
                    if anc and anc not in (src[row - 1] if 1 <= row <= len(src) else ''):
                        drift += 1
                        print(f'[{doc}:{i + 1}] DRIFT {name}:{row} 锚点 {anc} 不在此行 -> {c} | {got!r}')
                    elif anc:
                        print(f'[{doc}:{i + 1}] OK    {name}:{row} 锚点 {anc} 命中')
                    else:
                        print(f'[{doc}:{i + 1}] SEEN  {name}:{row} -> {c} | {got!r} | …{ctx}…')
    print(f'共 {total} 条源码行号引用，其中带锚点且已漂移 {drift} 条')
    return 1 if drift else 0


if __name__ == '__main__':
    sys.exit(main())
