#!/usr/bin/env python3
"""追溯矩阵 §3.9 / 清单声称的「模块级用例分解」对 **P8 落盘树** + 基线 commit 复算（收口终检 fx10，D-300 第 (4) 类）。

P9 修口径一处（**D-357**）：本件原先把「现值」读成**当前工作树**，于是它只在 P8 收口那一刻为真。P9 的
report 拆分（C10）把 `crates/application/src/report/{anomaly,diagnosis}.rs` 的内联 `#[cfg(test)]` 迁成独立
目标 `crates/report/tests/*.rs`，P9 的新增用例又让 `crates/domain/src` 从 **317** 进到 **332**；本件遂在
同一份没改过的文档上同时报出 `FileNotFoundError` 崩件与「声称 317 / 实测 332」不符。两个读数都是
**判据自身**的缺陷而不是文档的错：审一轮的历史声称必须钉住那一轮的那棵树（现取 P8 Stage 0~9 收口
commit `945a9a3`，实测该树下 domain/src=317、visualization/src=89、report/{anomaly,diagnosis}=4/6，与 §3.9
逐字一致），否则每前进一步都要回头改上一轮的数——那是把取证记录当草稿覆写（违 **PD-100** 双列披露）。
P9 自己的数由 `scripts/dev/p9-claim-count-audit.py` 按 P9 权威轮日志复算，两件各钉各的树，不得合并。

判据三条，缺一即 FAIL：
- (a) **分解之和 == 声称总数**：P8 查出的两处缺口正是分解少一项（domain 34 ≠ 35）或归属错文件（viz 28 记在
  模块本体文件），只看总数永远发现不了；
- (b) **每一项 == 该文件相对基线 commit 的 `#[test]` 增量**（基线计数缺失文件记 0）。
  用增量而非现值，是因为 `diagnostic.rs` 这类基线已有用例的文件现值 **7** ≠ P8 增量 **1**；
- (c) **迁移对账**（见 `RELOC`）：钉住 P8 树会让「文档指着的路径已被后续轮搬走」变隐形，所以单列一项
  显式校核——旧路径在当前树必须已不存在、新路径必须存在且 `#[test]` 数仍等于声称增量、且新路径
  在基线 commit 不存在（否则是新增而非搬迁，会把两份例数算作一份）。
另：声称路径在本轮树下不存在时**不得 traceback 崩件**——那会把「路径旧了」伪装成「审计没跑」，而在
上层 `| tail -1` 的写法下 rc 还会被吞掉（本件曾以 `FileNotFoundError` 于 DECOMP 第二段中断，后面的
DELTA 段根本没执行）。只读（含 `git show` / `git ls-tree` / `git cat-file`）。

用法：python3 scripts/dev/p8-decomposition-audit.py [基线 commit] [P8 落盘 commit|WORKTREE]
"""
from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

# 仓库根按脚本自身位置推导（写死绝对路径会使干净 checkout 复算失败 ⇒ D-301）
ROOT = Path(__file__).resolve().parents[2]
BASE = sys.argv[1] if len(sys.argv) > 1 else '42c18b8'
# 「现值」锚点：P8 声称是对 P8 那棵树的历史断言，不是对当前树的。默认钉到 P8 Stage 0~9 收口 commit；
# 传 `WORKTREE` 可强制读当前工作树（反向用：看 P9 改动会不会把 P8 的格打红）。
NOW = sys.argv[2] if len(sys.argv) > 2 else '945a9a3'
REF = None if NOW == 'WORKTREE' else NOW
TEST = re.compile(r'^\s*#\[[a-z_]*test')

# 声称总数 == 分解各项之和（§3.9 preamble 现文）
DECOMP: list[tuple[str, int, list[tuple[str, int]]]] = [
    ('jpa_analysis_anomaly lib', 45, [
        ('crates/analysis-anomaly/src/detectors.rs', 8),
        ('crates/analysis-anomaly/src/domains.rs', 8),
        ('crates/analysis-anomaly/src/baseline.rs', 7),
        ('crates/analysis-anomaly/src/pipeline.rs', 7),
        ('crates/analysis-anomaly/src/model.rs', 5),
        ('crates/analysis-anomaly/src/normalizer.rs', 5),
        ('crates/analysis-anomaly/src/quality.rs', 3),
        ('crates/analysis-anomaly/src/error.rs', 2),
    ]),
    ('jpa_analysis_root_cause lib', 102, [
        ('crates/analysis-root-cause/src/api.rs', 22),
        ('crates/analysis-root-cause/src/ranking.rs', 19),
        ('crates/analysis-root-cause/src/conclusion.rs', 13),
        ('crates/analysis-root-cause/src/evidence.rs', 11),
        ('crates/analysis-root-cause/src/causal.rs', 10),
        ('crates/analysis-root-cause/src/hypothesis.rs', 9),
        ('crates/analysis-root-cause/src/context.rs', 8),
        ('crates/analysis-root-cause/src/verification.rs', 8),
        ('crates/analysis-root-cause/src/error.rs', 2),
    ]),
    ('jpa_visualization P8 面', 28, [
        ('crates/visualization/src/evidence/tests.rs', 17),
        ('crates/visualization/src/compare/tests.rs', 11),
    ]),
    ('jpa_application P8 增量', 30, [
        ('crates/application/src/diagnosis_service.rs', 20),
        ('crates/application/src/report/anomaly.rs', 4),
        ('crates/application/src/report/diagnosis.rs', 6),
    ]),
    ('jpa_domain P8 本体增量', 35, [
        ('crates/domain/src/anomaly.rs', 12),
        ('crates/domain/src/fingerprint.rs', 12),
        ('crates/domain/src/root_cause.rs', 10),
        ('crates/domain/src/diagnostic.rs', 1),
    ]),
]

# 模块本体文件必须为 0 条（用例走 `mod tests;` 外链），否则 viz 归属声称过期
ZERO: list[str] = [
    'crates/visualization/src/evidence.rs',
    'crates/visualization/src/compare.rs',
]

# P9 的 C10 拆分使 §3.9 指着的路径在当前树已不存在（判据 (c)）：搬迁不改例数，4 / 6 逐字守恒。
RELOC: list[tuple[str, str, int]] = [
    ('crates/application/src/report/anomaly.rs', 'crates/report/tests/anomaly.rs', 4),
    ('crates/application/src/report/diagnosis.rs', 'crates/report/tests/diagnosis.rs', 6),
]

# 声称的「基线 → P8 现值」总数（增量列 = 现值 − 基线，须等于分解声称）
DELTA: list[tuple[str, str, int, int]] = [
    ('jpa_domain', 'crates/domain/src', 282, 317),
    ('jpa_visualization', 'crates/visualization/src', 61, 89),
]


def _ls_tree(rel: str, ref: str, recursive: bool) -> list[str]:
    args = ['git', '-C', str(ROOT), 'ls-tree'] + (['-r'] if recursive else []) + ['--name-only', ref, '--', rel]
    return subprocess.run(args, capture_output=True, text=True).stdout.split()


def count_at(rel: str, ref: str | None, missing_ok: bool) -> int:
    """数 `#[test]` 行：ref=None 读工作树，否则读该 commit。目录一律递归（D-351 的「目录深度不够」教训）。

    `missing_ok=False` 时路径不存在要抛 `FileNotFoundError` 交由调用方降级为「该项不符」——既不静默记 0
    （会把搬迁读成例数归零），也不让 traceback 崩掉整件。
    """
    if ref is None:
        p = ROOT / rel
        if not p.exists():
            if missing_ok:
                return 0
            raise FileNotFoundError(rel)
        if p.is_dir():
            return sum(count_at(str(q.relative_to(ROOT)), None, missing_ok) for q in sorted(p.rglob('*.rs')))
        return len([l for l in p.read_text(encoding='utf-8').split('\n') if TEST.match(l)])
    # 用非递归 ls-tree 判 blob / tree，避开「文件路径又进目录分支」的自指递归
    kinds = [l.split('\t', 1)[0].split()[1] for l in subprocess.run(
        ['git', '-C', str(ROOT), 'ls-tree', ref, '--', rel], capture_output=True, text=True).stdout.splitlines()
        if l.strip() and len(l.split('\t', 1)[0].split()) > 1]
    if 'tree' in kinds:
        return sum(count_at(f, ref, missing_ok) for f in _ls_tree(rel, ref, True) if f.endswith('.rs'))
    if 'blob' in kinds:
        r = subprocess.run(['git', '-C', str(ROOT), 'show', f'{ref}:{rel}'], capture_output=True, text=True)
        return len([l for l in r.stdout.split('\n') if TEST.match(l)])
    if missing_ok:                 # 该 commit 里没有这个路径
        return 0
    raise FileNotFoundError(f'{ref}:{rel}')


def count_now(rel: str) -> int:
    return count_at(rel, REF, missing_ok=False)


def count_base(rel: str) -> int:
    return count_at(rel, BASE, missing_ok=True)


def count_delta(rel: str) -> int:
    return count_now(rel) - count_base(rel)


def refs_resolvable() -> list[tuple[str, str]]:
    """BASE / NOW 两个锚点是否真在当前对象库里。

    本件默认钉两个历史 commit（`42c18b8` / `945a9a3`）。当它们不在只有单个提交的克隆里时，
    BASE 侧的 `count_at(..., missing_ok=True)` 会把「拿不到基线」**静默记成 0**，于是打印出
    「实测 0 → 332（增量 +332）」这种长得像测量的数（NOW 侧相反，`missing_ok=False` 直接抛
    `FileNotFoundError` 崩件）——同一根因一次运行里两种失真。见入口文档 **D-374**。
    这里只加诊断、不改任何断言阈值：宁可显式「不可跑」，也不产出伪读数。
    """
    out = []
    for tag, ref in (("BASE", BASE), ("NOW", REF)):
        if ref is None:
            continue
        if subprocess.run(['git', '-C', str(ROOT), 'cat-file', '-t', ref],
                          capture_output=True).returncode != 0:
            out.append((tag, ref))
    return out


def main() -> int:
    dead = refs_resolvable()
    if dead:
        n = subprocess.run(['git', '-C', str(ROOT), 'rev-list', '--count', 'HEAD'],
                           capture_output=True, text=True).stdout.strip()
        print("DECOMP-UNAVAILABLE：{} 不在当前对象库（`git cat-file -t` 全部 "
              "fatal: Not a valid object name；`rev-list --count HEAD` = {}，"
              "`rev-parse --is-shallow-repository` = false）".format(
                  " / ".join("{0} {1}".format(t, r) for t, r in dead), n))
        # 提示语里的解释器名跟着本次调用走：写死 `python3` 在 Windows 上会把人指到
        # Microsoft Store 的桩上去（同 **D-376** 的形状，只是这次在建议行）。
        exe = Path(sys.executable).name
        print("继续跑只会把「缺基线」读成「基线为 0」（**D-374**）。要在此克隆上复算，"
              "显式传可解析的锚点：{0} {1} <BASE> <NOW|WORKTREE>".format(
                  exe[:-4] if exe.endswith('.exe') else exe, Path(__file__).name))
        return 2
    bad = 0
    for label, claimed_total, parts in DECOMP:
        s = sum(n for _, n in parts)
        if s != claimed_total:
            bad += 1
            print(f'FAIL {label}: 分解之和 {s} != 声称总数 {claimed_total}')
            continue
        mism = []
        for rel, n in parts:
            try:
                got = count_delta(rel)
            except FileNotFoundError:
                mism.append(f'{rel} 路径不存在（疑已随改动面迁移，本清单需前进）')
                continue
            if got != n:
                mism.append(f'{rel} 声称增量 {n} 实测 {got}（现值 {count_now(rel)} − 基线 {count_base(rel)}）')
        if mism:
            bad += 1
            print(f'FAIL {label}: 分解 {s} == 声称 {claimed_total}，但 ' + '; '.join(mism))
        else:
            print(f'OK   {label}: {claimed_total} = ' + ' + '.join(str(n) for _, n in parts) + '（逐文件增量核对通过）')
    for rel in ZERO:
        try:
            got = count_now(rel)
        except FileNotFoundError:
            bad += 1
            print(f'FAIL {rel}: 路径不存在（疑已迁移，本清单需前进）')
            continue
        if got != 0:
            bad += 1
            print(f'FAIL {rel}: 本体文件现有 {got} 条 `#[test]`，与「用例住 tests 子文件」的声称冲突')
        else:
            print(f'OK   {rel}: 本体 0 条（用例经 `mod tests;` 外链）')
    for label, rel, base_claim, now_claim in DELTA:
        gb, gn = count_base(rel), count_now(rel)
        mark = 'OK  ' if (gb, gn) == (base_claim, now_claim) else 'FAIL'
        if mark == 'FAIL':
            bad += 1
        print(f'{mark} {label}: 声称 {base_claim} → {now_claim}（增量 +{now_claim - base_claim}）'
              f'| 实测 {gb} → {gn}（增量 +{gn - gb}）')
    for old, new, claimed in RELOC:
        notes = []
        if (ROOT / old).exists():
            notes.append(f'旧路径 {old} 在当前树仍在（搬迁声称过期）')
        if not (ROOT / new).exists():
            notes.append(f'新路径 {new} 不存在')
        else:
            got = count_at(new, None, missing_ok=True)
            if got != claimed:
                notes.append(f'新路径现有 {got} 条 ≠ 声称 {claimed}')
        if count_at(new, BASE, missing_ok=True):
            notes.append(f'新路径在基线 commit 已存在（属新增而非搬迁，两份例数会重复计）')
        if notes:
            bad += 1
            print(f'FAIL 迁移对账 {old} → {new}（声称 {claimed}）: ' + '; '.join(notes))
        else:
            print(f'OK   迁移对账 {old} → {new}: {claimed} 条守恒，旧路径已不在当前树、新路径基线不存在')
    # 钉树后必须让「当前树已前进」可见，否则本件会把后续轮增量读成不存在（只披露、不断言）。
    if REF is not None:
        for label, rel, _, now_claim in DELTA:
            wt = count_at(rel, None, missing_ok=True)
            if wt != now_claim:
                print(f'INFO 当前工作树 {label} {rel} = {wt}（锚点 {now_claim}，差 {wt - now_claim:+d} 属后续轮增量，'
                      f'由 scripts/dev/p9-claim-count-audit.py 复算）')
    total = len(DECOMP) + len(ZERO) + len(DELTA) + len(RELOC)
    print(f'复算 {total} 项（BASE {BASE} / NOW {NOW}）：不符 {bad}')
    return 1 if bad else 0


if __name__ == '__main__':
    sys.exit(main())
