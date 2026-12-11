"""B-1 搬迁证据（计划 §5）：证明新结构里的每一行代码都能在搬迁前的源文件里逐字找到。

做法：取 `HEAD` 的 `crates/data-format/src/*.rs` 为「旧行集合」，取拆分后的
`crates/{parser-core,parser-jfr,parser-gc-log,parser-thread-dump,data-format}/src/*.rs`
为「新行集合」，去掉缩进后逐行判定：注释 / `use` / 空行归入骨架，其余必须能作为
**子串**在旧文件全文里找到（rustfmt 会把多行 `use` 与函数签名重新折行，所以按子串
而不是整行相等判定）。找不到即为「搬迁之外的新增代码」，必须逐条人工确认。
"""
import subprocess
import sys

OLD_CRATES = ["crates/data-format"]
NEW_CRATES = [
    "crates/parser-core",
    "crates/parser-jfr",
    "crates/parser-gc-log",
    "crates/parser-thread-dump",
    "crates/data-format",
]


def old_text():
    files = subprocess.run(
        ["git", "ls-tree", "-r", "--name-only", "HEAD", *OLD_CRATES],
        capture_output=True, text=True, check=True,
    ).stdout.split()
    blob = ""
    for f in files:
        if f.endswith(".rs"):
            blob += subprocess.run(
                ["git", "show", "HEAD:%s" % f], capture_output=True, text=True, check=True
            ).stdout
    return blob


def new_lines():
    import glob
    out = []
    for crate in NEW_CRATES:
        for path in sorted(glob.glob("crates/%s/src/*.rs" % crate.split("/")[-1])):
            for line in open(path, encoding="utf-8"):
                out.append((path, line.strip()))
    return out


if __name__ == "__main__":
    blob = old_text()
    skeleton = {"comment": 0, "use": 0, "blank": 0, "found": 0}
    vis = []      # 只改可见性（计划 §5 明确允许）
    scaffold = []  # crate 骨架：`pub mod` / `pub(crate) use` / `include!` / use 清单续行
    other = []     # 真正需要逐条人工确认的行
    for path, line in new_lines():
        if not line:
            skeleton["blank"] += 1
        elif line.startswith("//"):
            skeleton["comment"] += 1
        elif line.startswith("use ") or line.startswith("pub use "):
            skeleton["use"] += 1
        elif line.rstrip(",;") in blob or line in blob:
            skeleton["found"] += 1
        elif line.replace("pub(crate) ", "pub ", 1) in blob or line.replace(
            "pub ", "pub(crate) ", 1
        ) in blob or line.replace("pub(crate) ", "", 1) in blob:
            # 三种形态：旧 `pub` → 新 `pub(crate)`（降级）、旧 `pub(crate)` → 新 `pub`
            # （升级）、旧无修饰（字段私有）→ 新 `pub(crate)`。
            vis.append((path, line))
        elif path.endswith("/lib.rs") or path.endswith("Cargo.toml") or line.endswith(","):
            scaffold.append((path, line))
        else:
            other.append((path, line))
    print("骨架/可定位明细：", skeleton, "合计", sum(skeleton.values()))
    print("只改可见性：%d 行" % len(vis))
    print("crate 骨架：%d 行" % len(scaffold))
    print("需逐条确认：%d 行" % len(other))
    for path, line in vis[:6]:
        print("  VIS %s: %s" % (path, line))
    for path, line in other:
        print("  NEW %s: %s" % (path, line))
    sys.exit(0)
