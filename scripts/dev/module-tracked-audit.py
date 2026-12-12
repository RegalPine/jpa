#!/usr/bin/env python3
"""模块声明 ↔ git 索引对账（只读）——抓「本机全绿、干净检出编不过」的未入库源文件。

触发实例（登记为 P9 入口文档 **§23** 的 D-359 族首条）：本轮 Windows 首轮复验时发现
`crates/diagnostics/src/target.rs`（**已入库**）第 19–20 行写着 `pub mod identity;`
`pub mod resolver;`，而 `crates/diagnostics/src/target/identity.rs`、
`crates/diagnostics/src/target/resolver.rs` 两份实现**从未 `git add`**（`git status` 里停在
`??`）。本机 `cargo check`/`clippy`/`test` 恒绿，因为文件在工作树里；干净检出则直接在
`jpa-diagnostics` 上编译失败。这类缺陷没有任何既有判据能拦住它：

· 四道门禁跑的是工作树，不看索引；
· `p9-exit-gate.sh` 段十只校「文档引用的 `.scratch` 取证件是否可得」，不校源文件是否入库；
· CI 的 workspace job 有 `git remote` 才可能触发，而本仓的远端与历史形状见 §23 的实测。

判据：对**工作树里可见的每个 `.rs`**（= 已跟踪 + 未跟踪且未被 gitignore）取其
`mod NAME;` 声明，按 Rust 2018 的两条落点规则解析：

    dir/foo.rs   + mod m;  →  dir/foo/m.rs  |  dir/foo/m/mod.rs
    dir/foo/mod.rs + mod m; →  dir/foo/m.rs |  dir/foo/m/mod.rs
    dir/lib.rs   + mod m;  →  dir/m.rs      |  dir/m/mod.rs

解析不到文件的 ⇒ **缺件**（任何机器都编不过）；解析到但不在 `git ls-files` 里的 ⇒
**未入库**（只有本机编得过）。两侧集合规模一律打印（**PD-99**：不打印左集规模时，
「查了个空」与「真的没有」不可分）。

用法：
    python3 scripts/dev/module-tracked-audit.py            # 全仓
    python3 scripts/dev/module-tracked-audit.py crates/…   # 只扫给定子树
退出码：0 = 两类都为 0；1 = 有未入库或缺件（逐条打印 声明处 → 期望落点）。
"""

import re
import subprocess
import sys
import pathlib

ROOT = pathlib.Path(__file__).resolve().parents[2]
# `mod NAME;`（带分号才是外部文件声明；`mod NAME {` 是内联块，不在本件口径内）。
MOD = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(r#)?([a-z][A-Za-z0-9_]*)\s*;", re.M)


def git_lines(*args):
    out = subprocess.run(["git", *args], cwd=str(ROOT), capture_output=True, text=True)
    return [l for l in out.stdout.splitlines() if l.strip()]


def universe(scope):
    """工作树里 git 看得见的全部 .rs：已跟踪 + 未跟踪且未被忽略（被 ignore 的构建产物自然排除）。"""
    files = {pathlib.Path(l) for l in git_lines("ls-files", "--", "*.rs")}
    for line in git_lines("status", "--porcelain", "-uall"):
        if line.startswith("?? "):
            p = pathlib.Path(line[3:].strip().strip('"'))
            if p.suffix == ".rs":
                files.add(p)
    if scope:
        roots = [pathlib.Path(s) for s in scope]
        files = {f for f in files if any(f == r or r in f.parents for r in roots)}
    return files


def candidates(owner: pathlib.Path, name: str):
    """按 Rust 2018 的落点规则给出 `mod name;` 的可能文件。

    关键区分是**该文件是不是某个 crate 的根**——根文件的子模块住在**同目录**，
    非根文件（模块树里的一环）的子模块住在**与文件同名的目录**：

        src/lib.rs            + mod api;  →  src/api.rs        | src/api/mod.rs
        tests/bar.rs          + mod common; → tests/common.rs | tests/common/mod.rs
        src/api.rs            + mod event; → src/api/event.rs | src/api/event/mod.rs

    首版漏了第一条里的 `tests/` 情形，把 11 个集成测试共享的 `mod common;` 全报成
    「缺件」——假阳会让本件失去可信度（与漏检同害，见 P9 §3 对 cfg 审查的同一措辞）。
    cargo 只把 `tests/`、`benches/`、`examples/` 的**直接子文件**当测试目标根，故按目录名判定。
    """
    parent, stem = owner.parent, owner.stem
    is_root = stem in ("mod", "lib", "main") or parent.name in ("tests", "benches", "examples")
    base = parent if is_root else parent / stem
    return [base / (name + ".rs"), base / name / "mod.rs"]


def main(argv) -> int:
    files = universe(argv[1:])
    tracked = {pathlib.Path(l) for l in git_lines("ls-files", "--", "*.rs")}
    missing, untracked = [], []
    decls = 0
    for f in sorted(files):
        abs_path = ROOT / f
        if not abs_path.exists():
            continue  # 索引里有、工作树里没（被删）：那是 git 状态问题，不属本件口径
        for name in (m.group(2) for m in MOD.finditer(abs_path.read_text(encoding="utf-8", errors="replace"))):
            decls += 1
            hit = next((c for c in candidates(f, name) if (ROOT / c).exists()), None)
            if hit is None:
                missing.append((f, name, [str(c) for c in candidates(f, name)]))
            elif hit not in tracked:
                untracked.append((f, name, hit))
    print("扫描 {0} 个 .rs / 解析 `mod NAME;` 声明 {1} 处".format(len(files), decls))
    print("缺件（任何机器都编不过）{0} 处".format(len(missing)))
    for owner, name, paths in missing:
        print("  [缺件] {0} 的 `mod {1};` 解析不到文件，试过的落点：{2}".format(owner, name, " | ".join(paths)))
    print("未入库（本机编得过、干净检出编不过）{0} 处".format(len(untracked)))
    for owner, name, hit in untracked:
        print("  [未入库] {0} 的 `mod {1};` → {2}（存在于工作树，不在 git 索引）".format(owner, name, hit))
    if missing or untracked:
        print("MODULE-TRACKED-AUDIT FAIL：处置 = `git add <上述文件>`（缺件则需补实现或删声明）")
        return 1
    print("MODULE-TRACKED-AUDIT PASS（{0} 处模块声明全部落得到文件，且文件都在 git 索引里）".format(decls))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
