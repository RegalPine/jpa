#!/usr/bin/env python3
"""追溯矩阵 §3.9 / 清单 §2~§3 声称的「每目标用例数」对权威轮日志逐格复算（fx10）。

日志口径：`04-test.log` / `08-poc-test.log` 里 `Running … <name>-<hash>` 段后紧跟的
`test result: ok. N passed; … failed; … M ignored`。同名目标多次出现时取**该目标段内**结果。
只读。用法：python3 scripts/dev/p8-claim-count-audit.py
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

# 仓库根按脚本自身位置推导（写死绝对路径会使干净 checkout 复算失败 ⇒ D-301）
ROOT = Path(__file__).resolve().parents[2]
EV = ROOT / 'docs/reports/evidence/20261207T050530Z'

RUN = re.compile(r'^\s*(?:Running|Doc-tests)\s+.*?\(([A-Za-z0-9_./-]+?)-([0-9a-f]{7,})\)')
RES = re.compile(r'^test result:\s*\w+\.\s*(\d+) passed;\s*(\d+) failed;.*?(\d+) ignored')

# (声称文本, 可执行文件名, 声称 passed, 声称 ignored 或 None)
CLAIMS = [
    ('analysis-anomaly lib', 'jpa_analysis_anomaly', 45, None),
    ('analysis-root-cause lib', 'jpa_analysis_root_cause', 102, None),
    ('domain lib', 'jpa_domain', 317, None),
    ('visualization lib', 'jpa_visualization', 89, None),
    ('application lib', 'jpa_application', 133, None),
    ('data-access entity_store 集成', 'entity_store', 42, None),
    ('domain enum_cardinality', 'enum_cardinality', 45, None),
    ('application architecture_guard', 'architecture_guard', 15, None),
    ('storage lib', 'jpa_storage', 202, None),
    ('storage migration 集成', 'migration', 6, None),
    ('collector-core lib', 'jpa_collector_core', 85, None),
    ('app-cli diagnosis 集成', 'diagnosis', 16, None),
    ('parser-gc-log fuzz_regressions', 'fuzz_regressions', None, None),
    ('parser-core fuzz_regressions', 'fuzz_regressions', 7, None),
    ('visualization p8_views', 'p8_views', 4, None),
    ('application poc 侧 fuzz_seeds', 'fuzz_seeds', 5, None),
]


def targets(log: Path) -> dict[str, list[tuple[int, int, int]]]:
    out: dict[str, list[tuple[int, int, int]]] = {}
    cur: str | None = None
    for line in log.read_text(encoding='utf-8', errors='replace').split('\n'):
        m = RUN.match(line)
        if m:
            cur = m.group(1).rsplit('/', 1)[-1]
            continue
        r = RES.match(line)
        if r and cur:
            out.setdefault(cur, []).append((int(r.group(1)), int(r.group(2)), int(r.group(3))))
            cur = None
    return out


def main() -> int:
    logs = {p.name: targets(p) for p in (EV / '04-test.log', EV / '08-poc-test.log') if p.is_file()}
    for name, t in logs.items():
        print(f'--- {name}: {len(t)} 个目标段 ---')
    bad = 0
    for label, exe, passed, ignored in CLAIMS:
        found = []
        for logname, t in logs.items():
            for key, rows in t.items():
                if key == exe or key.endswith('_' + exe) or exe in key:
                    for p, f, i in rows:
                        found.append((logname, key, p, f, i))
        if not found:
            print(f'FAIL {label}: 日志里找不到目标 {exe}')
            bad += 1
            continue
        if passed is None:
            print(f'INFO {label}: 多目标同名 {exe} → ' + '; '.join(f'{k}={p}p/{i}ign' for _, k, p, _, i in found))
            continue
        hit = [f for f in found if f[2] == passed]
        mark = 'OK  ' if hit else 'FAIL'
        if not hit:
            bad += 1
        print(f'{mark} {label}: 声称 {passed} passed → 实测 ' +
              '; '.join(f'{k}({ln})={p}p/{f}f/{i}ign' for ln, k, p, f, i in found))
    print(f'复算 {len(CLAIMS)} 格：不符/缺证 {bad}')
    return 1 if bad else 0


if __name__ == '__main__':
    sys.exit(main())
