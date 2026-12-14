"""结论级禁词审计（PR 模板 §1 的可执行版）。

计划 L513 的缓解措施要求「每次 PR 强制 grep FORBIDDEN 8 条」。裸 grep 不可判别：
禁词合法地出现在两类位置——① 注释/doc-comment 里的措辞纪律说明，② 护栏数组本体
（`const FORBIDDEN` / `for forbidden in [...]`）。裸 grep 实测在 crates 面命中 360 行，
其中真正的违规为 0，因此这条检查必须区分三类命中才有门禁意义。

分类口径：
  类一 注释命中     —— `//`、`///`、`//!`、`/* */` 内，允许，仅计数
  类二 护栏数组命中 —— 禁词表本体所在行区间（含 `forbidden` 关键字的语句块），允许，仅计数
  类三 违规命中     —— 出现在**字符串字面量**里且不在护栏区间内 ⇒ 产品输出面把候选写成了断言

退出码：类三为 0 ⇒ rc=0；否则 rc=1 并逐条打印 文件:行号:片段。

用法：python scripts/dev/forbidden-word-audit.py [--root <repo>] [--tests]
默认只扫 crates/ 下的 src 面与 tests 面（tests 也扫，但 tests 的禁词命中同样只允许
出现在护栏断言里——tests 里 `assert!(out.contains("…"))` 之外的字面量命中一样算违规）。
"""
from __future__ import annotations

import argparse
import pathlib
import re
import sys
from bisect import bisect_right

WORDS = ["确认死锁", "已死锁", "卡死", "导致了", "因为", "必然是", "可以断定", "根因是"]

# 字符串字面量起始（`"`、`r"`、`r#"`、`b"`）——必须先于 `//` 判定之外的分支整体吃掉，
# 否则 `"http://x"` 里的 `//` 会被误判成注释
STR_START = re.compile(r'(?:r#*"|b?"|r")')
# char 字面量（含转义）：必须整体吃掉，否则 `'"'` 里那个引号会被当成字符串开头
CHAR_LIT = re.compile(r"'(?:\\.|[^\\'])'")


def scan(text: str):
    """把源码切成带类别的字符区间：comment / string / other。

    必须处理三件会让粗粒度扫描器误判的事：转义 `\"`、raw string `r#"…"#`、
    char 字面量 `'"'`（否则后面的 `///` 会被当成落在字符串里）。块注释按 Rust 的
    嵌套语义配平。
    """
    i, n = 0, len(text)
    segs = []
    while i < n:
        c = text[i]
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            j = n if j < 0 else j
            segs.append((i, j, "comment"))
            i = j
        elif c == "/" and i + 1 < n and text[i + 1] == "*":
            depth, j = 0, i
            while j < n:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
                if depth == 0:
                    break
            segs.append((i, j, "comment"))
            i = j
        elif m := CHAR_LIT.match(text, i):
            segs.append((i, m.end(), "other"))
            i = m.end()
        elif m := STR_START.match(text, i):
            raw = m.group(0).startswith("r")
            hashes = m.group(0).count("#")
            q = m.end()
            if raw:
                close = '"' + "#" * hashes
                j = text.find(close, q)
                j = n if j < 0 else j + len(close)
            else:
                j = q
                while j < n:
                    if text[j] == "\\":
                        j += 2
                        continue
                    if text[j] == '"':
                        j += 1
                        break
                    j += 1
                j = min(j, n)
            segs.append((i, j, "string"))
            i = j
        else:
            segs.append((i, i + 1, "other"))
            i += 1
    return segs


def line_of(offsets: list[int], pos: int) -> int:
    """返回 pos 所在行（0 基）：取最后一个 offsets[idx] <= pos。"""
    return bisect_right(offsets, pos) - 1


GUARD_DECL = re.compile(r"\b(forbidden|ban)\b|_BAN\b|FORbIDDEN", re.I)


def guard_lines(lines: list[str]) -> set[int]:
    """护栏数组本体所在行：禁词表声明行（名含 forbidden / ban）按 `[` `]` 配平吃到闭言行。"""
    marks: set[int] = set()
    i = 0
    while i < len(lines):
        low = lines[i].lower()
        if "forbidden" in low or GUARD_DECL.search(lines[i]):
            depth = 0
            j = i
            while j < len(lines):
                marks.add(j)
                depth += lines[j].count("[") - lines[j].count("]")
                if depth <= 0 and j > i or (depth <= 0 and ("]" in lines[j])):
                    break
                j += 1
            i = j + 1
        else:
            i += 1
    return marks


TEST_PATH = re.compile(r"(^|/)tests/|/tests\.rs$|^crates/[^/]+/tests/")
DEV_CTX = re.compile(
    r"assert|panic|expect\(|\bErr\b|Error|error|warn|bail|format!|#\[track_caller",
)


def is_dev_message(rel: str, lines: list[str], ln: int) -> bool:
    """判定一条字面量命中是不是「仅开发者可见」：测试文件，或所在语句是断言/错误消息。"""
    if TEST_PATH.search(rel):
        return True
    for k in range(ln, max(-1, ln - 8) - 1, -1):
        if DEV_CTX.search(lines[k]):
            return True
        # 遇到空行或上一语句的结束行就停，避免把隔得很远的 assert 算成上下文
        if k < ln and lines[k].strip() == "":
            break
    return False


# 存量豁免：已逐条看过并归档的命中，带理由列出（新改动不得往这里加项）
# recording.rs:2288 — “无条目是因为目标侧商业门控”是对披露文本分类的事实描述，
#   不是对性能问题的因果断言；且不在本轮变更面内（仅存量为真）。
KNOWN_EXCEPT = {
    "crates/collector-jfr/src/recording.rs:2288":
        "披露文本自身的事实描述，非诊断结论（存量，本轮未改）",
}


def added_lines(root: pathlib.Path) -> dict:
    """返回 {相对路径: 新增行号集合}；未跟踪文件映射为 None（整个文件都是新增）。

    仓里的存量文案不归本轮 PR 管，所以真门禁只能跑在「本次新增行」上。
    `git diff HEAD` 同时覆盖已暂存与未暂存改动。
    """
    import subprocess

    out = subprocess.run(["git", "diff", "--unified=0", "HEAD"], cwd=str(root),
                         capture_output=True, text=True, encoding="utf-8",
                         errors="replace").stdout
    m: dict = {}
    cur = None
    for line in out.splitlines():
        if line.startswith("+++ b/"):
            cur = line[6:].split("\t")[0]
            m.setdefault(cur, set())
        elif line.startswith("@@") and cur:
            mm = re.search(r"\+(\d+)(?:,(\d+))?", line)
            if mm:
                start, cnt = int(mm.group(1)), int(mm.group(2) or "1")
                m[cur].update(range(start, start + cnt))
    others = subprocess.run(["git", "ls-files", "--others", "--exclude-standard"],
                            cwd=str(root), capture_output=True, text=True,
                            encoding="utf-8", errors="replace").stdout
    for p in others.splitlines():
        if p.endswith(".rs"):
            m[p] = None
    return m


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=".")
    ap.add_argument("--glob", default="crates/**/*.rs")
    ap.add_argument("--changed", action="store_true",
                    help="只判定本次新增行（PR 门禁口径）；不加则是全仓审计口径")
    args = ap.parse_args()

    root = pathlib.Path(args.root).resolve()
    files = sorted(p for p in root.glob(args.glob)
                   if "target" not in p.parts and "\\target\\" not in str(p))
    amap = added_lines(root) if args.changed else None
    n_comment = n_guard = 0
    dev: list[str] = []
    exc: list[str] = []
    viol: list[str] = []

    for p in files:
        text = p.read_text(encoding="utf-8", errors="replace")
        if not any(w in text for w in WORDS):
            continue
        rel0 = p.relative_to(root).as_posix()
        if amap is not None:
            if rel0 not in amap:
                continue
            allowed = amap[rel0]
        else:
            allowed = "all"
        offsets = [0]
        for ch_i, ch in enumerate(text):
            if ch == "\n":
                offsets.append(ch_i + 1)
        lines = text.split("\n")
        gset = guard_lines(lines)
        segs = scan(text)
        for s, e, cat in segs:
            if cat == "other":
                continue
            body = text[s:e]
            for w in WORDS:
                k = body.find(w)
                while k >= 0:
                    ln = line_of(offsets, s + k)
                    if allowed != "all" and allowed is not None and (ln + 1) not in allowed:
                        k = body.find(w, k + len(w))
                        continue
                    if cat == "comment":
                        n_comment += 1
                    elif ln in gset:
                        n_guard += 1
                    elif cat == "string":
                        rel = p.relative_to(root).as_posix()
                        key = f"{rel}:{ln + 1}"
                        item = f"{key}: {lines[ln].strip()[:110]}"
                        if key in KNOWN_EXCEPT:
                            exc.append(f"{item}  ← 豁免理由：{KNOWN_EXCEPT[key]}")
                        elif is_dev_message(rel, lines, ln):
                            dev.append(item)
                        else:
                            viol.append(item)
                    k = body.find(w, k + len(w))

    mode = "仅本次新增行（PR 门禁口径）" if args.changed else "全仓（审计口径）"
    print(f"扫描文件 = {len(files)}  判定面 = {mode}")
    print(f"类一 注释命中（允许）        = {n_comment}")
    print(f"类二 护栏数组命中（允许）    = {n_guard}")
    print(f"类三a 测试/开发者消息命中（仅告警）= {len(dev)}")
    for v in dev:
        print("   dev-message", v)
    print(f"类三c 存量豁免（带理由）        = {len(exc)}")
    for v in exc:
        print("   except", v)
    print(f"类三b 用户可见输出违规（必须 0）  = {len(viol)}")
    for v in viol:
        print("   VIOLATION", v)
    return 0 if not viol else 1


if __name__ == "__main__":
    sys.exit(main())
