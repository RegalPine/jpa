#!/usr/bin/env python3
r"""Shell 变量名吞并检查器（只读，不改文件）——**D-347** 的常驻化。

缺陷形：macOS 自带 **bash 3.2.57** 在 UTF-8 locale 下会把紧跟变量名的非 ASCII
字符首字节读进变量名。于是 `echo "rc=$rc，失败"` 展开的是一个**不存在的变量名**
（`rc\xef…`），`set -u` 当场致命退出。`LC_ALL=C` 下不发作，所以这是只在默认
locale 下发作的潜伏雷，而且**专挑判红分支**：那条 `echo` 几乎总是写在
「失败时报错」的路径上，全绿轮永远碰不到。

本仓已被它咬过四次（P8 入口文档 **D-284** 19 处、**D-293** 的 `${trc}`、
**PD-98** 升级为纪律、P9 Stage 9 **D-347** 的 `$want_arms（` 复发）。既然
「修一次就会忘」是实测结论，就把形状检查常驻下来。

用法：
    python3 scripts/dev/shell-var-swallow.py            # 扫全仓 *.sh（含 scripts/ 与 poc/）
    python3 scripts/dev/shell-var-swallow.py a.sh b.sh  # 只扫指定文件
    python3 scripts/dev/shell-var-swallow.py --selftest  # 八条形变（3 正 5 负）自检
判定：非注释行里出现 `$NAME` 且其后第一个字符是非 ASCII（U+0080 以上）即命中；
      `${NAME}` 形式安全，不计。行内注释（`#` 之后）不计——注释里的中文不算执行面。
      **`$1`/`$?`/`$@` 这类单字符参数不计**——bash 的名字扫描器对它们是定长读取，
      实测（本机 /bin/bash 3.2.57，`-uc`）`set -- a b c; echo "$1，$2（$3"` 正常输出且
      RC=0，而 `rc=1; echo "$rc，"` 报 `rc\xef: unbound variable` 且 RC=127。
      **转义形 `\$NAME` 不计**——`\$` 展开成字面 `$`，不发生变量名读取（它把判定
      限定在未转义的 `$`）。已跟踪文件里无「成对反斜杠紧跟 `$`」的写法（实测
      `grep -rn '\\\\\$'` 命中均为正则/文档语境），故未特化该极端形。
      这三类排除加**单引号区间挖空**共四道，由 `--selftest` 的八条形变锁住，避免
      检查器自己长成一台误报机（它一旦误报，“0 处”就只是噪声滤除的副产品）。
      已知局限：不做 heredoc 的完整语法解析——包在 `<<'EOF'` 里的行理论上也不展开，
      所以**命中得人看一眼上下文**（selftest 只能保证形状判定不漂）。
退出码：0 = 交付面 0 命中；1 = 交付面有命中（逐条打印 文件:行号 与该行的可见片段）。
      `.scratch/` 是一次性驱动件且已 gitignore，不计入退出码，但**必须报数**——否则
      「0 命中」的口径会被读者误当成全仓。
"""

import os
import re
import sys

# 只有「标识符名」的变量会被吞并：bash 3.2 在 UTF-8 locale 下把紧跟的非 ASCII 首字节
# 当作名字字符继续读，于是展开出一个不存在的变量名。数字/特殊参数是定长的，安全。
HIT = re.compile(r"(?<!\\)\$[A-Za-z_][A-Za-z0-9_]*(?=[\u0080-\uffff])")

# 三正五负的形变自检：前 3 条必须命中，后 5 条必须不命中。
# 后 5 条逐一对应一类实测过的误报形：定长位置/特殊参数、转义字面量、花括号安全形、
# 单引号区间（bash 内不做任何展开）。
SELFTEST = [
    (True, 'echo "rc=$rc，失败"'),
    (True, 'echo "arm=$arm（jdk8）"'),
    (True, 'fail "带开发者身份「$TEAM」"'),
    (False, 'echo "位置参数 $1，$2（$3"'),
    (False, 'echo "特殊参数 $?，$@（"'),
    (False, 'echo "转义字面量 \\$TEAM」"'),
    (False, 'echo "花括号安全 ${TEAM}，"'),
    (False, "printf 'rc=$rc，b\\n'"),
]


def repo_root() -> str:
    # D-304 纪律：从脚本自身位置推仓库根，不依赖 cwd，也不写死本机绝对路径。
    return os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def shell_files(argv):
    if len(argv) > 1:
        for path in argv[1:]:
            yield path
        return
    root = repo_root()
    for base, dirs, files in os.walk(root):
        parts = base.split(os.sep)
        # target/ 与 .git/ 里不会有我们要管的脚本；fuzz/sessions/ 是运行副本。
        if any(p in {"target", ".git", "node_modules", "sessions"} for p in parts):
            continue
        for name in sorted(files):
            if name.endswith(".sh"):
                yield os.path.join(base, name)


def strip_comment(line: str) -> str:
    """去掉行内注释部分（`#` 不在单引号内才算注释起点）。"""
    quote = None
    for i, ch in enumerate(line):
        if quote:
            if ch == quote:
                quote = None
        elif ch in ("'", '"'):
            quote = ch
        elif ch == "#" and (i == 0 or line[i - 1] in " \t"):
            return line[:i]
    return line


def mask_single_quotes(line: str) -> str:
    """把单引号区间挖空。

    bash 在 `'…'` 内**不做任何展开**（反斜杠也不转义），所以单引号里的
    `$rc，` 不是执行面。不挖这一层会把「给子文件写字面量」的 `printf '\n…'`
    误报成命中（本检查器自己的变异证明行就是这一形）。双引号区间**不挖**——
    那里的 `$` 会真展开。
    """
    out = []
    quote = None
    for ch in line:
        if quote == "'":
            if ch == "'":
                quote = None
                out.append("'")
            else:
                out.append(" ")
        elif quote == '"':
            if ch == '"':
                quote = None
            out.append(ch)
        elif ch == "'":
            quote = "'"
            out.append("'")
        elif ch == '"':
            quote = '"'
            out.append(ch)
        else:
            out.append(ch)
    return "".join(out)


def in_scratch(path: str) -> bool:
    """`.scratch/` 下的一次性驱动件：不参与交付面判定，但照常报数。"""
    return os.sep + ".scratch" + os.sep in path


def hits(line: str) -> bool:
    """唯一判定管道：剥行内注释 → 挖空单引号区间 → 形状匹配。

    selftest 与扫描必须走**同一个函数**：两边各写一份判据时，selftest 全绿而扫描
    误报是可以并存的（本件初版就是这样：第 8 条形变测的是裸 `HIT.search`，而不是
    加了单层挖空的生产管道）。
    """
    return bool(HIT.search(mask_single_quotes(strip_comment(line))))


def selftest() -> int:
    bad = 0
    for want, sample in SELFTEST:
        got = hits(sample)
        if got != want:
            bad += 1
            print("SELFTEST FAIL（期望命中={0} 实际={1}）: {2}".format(want, got, sample))
    if bad:
        return 1
    print("SHELL-VAR-SWALLOW SELFTEST PASS（{0} 条形变全部符合期望）".format(len(SELFTEST)))
    return 0


def main(argv) -> int:
    if len(argv) > 1 and argv[1] == "--selftest":
        return selftest()
    deliverable, scratch = [], []
    scanned = 0
    for path in shell_files(argv):
        try:
            with open(path, encoding="utf-8") as handle:
                lines = handle.read().split("\n")
        except (OSError, UnicodeDecodeError) as error:
            print("{0}: 读不了（{1}）".format(path, error), file=sys.stderr)
            return 1
        scanned += 1
        for number, line in enumerate(lines, 1):
            if hits(line):
                row = "{0}:{1}: {2}".format(path, number, line.strip()[:90])
                (scratch if in_scratch(path) else deliverable).append(row)
    for row in deliverable:
        print(row)
    for row in scratch:
        print("[.scratch 不计入退出码] " + row)
    print("扫描 {0} 个 *.sh：交付面命中 {1} 处，一次性驱动件（.scratch/，已 gitignore）{2} 处".format(
        scanned, len(deliverable), len(scratch)))
    if deliverable:
        print("处置：把 `$var` 改成 `${var}`（bash 3.2 + UTF-8 locale + set -u 的必需形）")
        return 1
    print("SHELL-VAR-SWALLOW PASS（交付面非注释行 0 处「变量名后紧跟非 ASCII」）")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
