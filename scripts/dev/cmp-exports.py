"""搬迁校验工具（计划 §5）：比较两份 lib.rs 的 `pub use` 重导出名单。

用途是证明「兼容门面没有漏符号」——`data-format` 拆分前后重导出的名字集合必须
一致（除有意新增的 `BuiltinParsers` 与旧模块路径本身）。
"""
import re
import sys


def names(path):
    txt = open(path, encoding="utf-8").read()
    out = []
    for _mod, body in re.findall(r"^pub use ([\w:]+)::\{([^}]*)\};", txt, re.S | re.M):
        for item in body.split(","):
            item = item.strip()
            if item:
                out.append(item.split(" as ")[0].strip())
    for _mod, item in re.findall(r"^pub use ([\w:]+)::(\w+);", txt, re.M):
        out.append(item)
    return sorted(set(out))


if __name__ == "__main__":
    old = names(sys.argv[1])
    new = names(sys.argv[2])
    print("old", len(old), "new", len(new))
    print("只在旧:", [x for x in old if x not in new])
    print("只在新:", [x for x in new if x not in old])
