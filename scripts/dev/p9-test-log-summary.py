#!/usr/bin/env python3
"""按「Running <target>」分段汇总一轮 `cargo test --workspace --all-features` 的红点归属。

## 为什么不让 `test result:` 单独说话

一行汇总只有该 target 的四个数，看不出是**哪个 crate 的哪个目标**红。入口文档 **D-359** 族
的登记要求逐 crate 计数（「204 段 / 4128 passed / 7 failed / 9 ignored」这种总数无法复盘到
文件），所以本件把 `--no-fail-fast` 的整轮日志按 Running 段切开，给出「红点 → target → 用例名」
的可核对表。

## 两条判据（都是本轮实际踩过的，不是假设）

1. **「读不到」必须与「量为零」可分（PD-127）**。Windows PowerShell 5.1 的 `>` 重定向落
   **UTF-16LE + BOM**，固定按 UTF-8 读会得到满屏替换字符 ⇒ 正则一条不中 ⇒ 输出「汇总行 0 条 /
   passed 0」——那长得像「这轮一个测试都没跑」。故：按 BOM 选解码、把**用到的编码打印出来**，
   且文件非空而 `test result:` 行为 0 时**退 1** 并报「读不到」。
2. **跨流时序失真要显式告警（D-368(1)）**。cargo 的 stdout（`Running …`）与 stderr
   （`test result: …`）在重定向到同一文件时不保证交错顺序。若首个 `Running` 行号晚于首个
   `test result:` 行号，则前段的红点归属可能挂错 target ⇒ 打印告警并声明该轮归属不可信，
   不把可疑映射当结论用。

用法：
    python scripts/dev/p9-test-log-summary.py <日志> [日志…]
相对路径先按 cwd 解析，找不到再按仓根解析（D-301/D-304：判据件必须能在任意 cwd 下复算）。
退出码：0 = 每个日志都读到了汇总行；1 = 有日志解码/匹配失败（区别于「这轮真没有测试」）。
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]

RUN = re.compile(r"^\s*(?:Running|Doc-tests)\s+(.*)$")
RES = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
FAIL = re.compile(r"^\s{4}(\S+) *$")


def read_lines(path):
    """按 BOM 选解码，并把用到的编码回传（判据 1 的可打印性要求）。"""
    raw = pathlib.Path(path).read_bytes()
    if raw[:2] in (b"\xff\xfe", b"\xfe\xff"):
        return raw.decode("utf-16", errors="replace").split("\n"), "utf-16", len(raw)
    if raw[:3] == b"\xef\xbb\xbf":
        return raw.decode("utf-8-sig", errors="replace").split("\n"), "utf-8-sig", len(raw)
    return raw.decode("utf-8", errors="replace").split("\n"), "utf-8", len(raw)


def resolve(arg):
    p = pathlib.Path(arg)
    if p.exists():
        return p
    fallback = ROOT / arg
    return fallback if fallback.exists() else p


def summarize(lines):
    target = "?"
    rows = []
    failures = {}
    in_failure_list = False
    first_run = first_res = None
    for idx, ln in enumerate(lines):
        m = RUN.match(ln)
        if m:
            if first_run is None:
                first_run = idx
            target = m.group(1).strip()
            in_failure_list = False
            continue
        if ln.startswith("failures:"):
            in_failure_list = True
            continue
        if ln.startswith("test result:"):
            if first_res is None:
                first_res = idx
            m = RES.match(ln.strip()[:200])
            if m:
                passed, failed, ignored = (int(x) for x in m.groups())
                if failed:
                    rows.append((target, passed, failed, ignored))
            in_failure_list = False
            continue
        if in_failure_list and (mm := FAIL.match(ln)):
            failures.setdefault(target, []).append(mm.group(1))
        elif (in_failure_list and ln.strip() == ""
              and lines[idx + 1:idx + 2] and not lines[idx + 1].startswith("    ")):
            in_failure_list = False
    return rows, failures, first_run, first_res


def main(argv):
    if len(argv) < 2:
        print(__doc__.split("用法：")[1].split("退出码：")[0])
        return 2
    unreadable = []
    for arg in argv[1:]:
        path = resolve(arg)
        if not path.exists():
            print("### {0}\n  [FAIL] 文件不存在（相对路径已按 cwd 与仓根各试一次）\n".format(arg))
            unreadable.append(arg)
            continue
        lines, encoding, nbytes = read_lines(path)
        rows, failures, first_run, first_res = summarize(lines)
        results = sum(1 for ln in lines if ln.startswith("test result:"))
        total_pass = total_fail = total_ign = 0
        for ln in lines:
            if ln.startswith("test result:"):
                m = RES.match(ln.strip())
                if m:
                    a, b, c = (int(x) for x in m.groups())
                    total_pass += a
                    total_fail += b
                    total_ign += c
        print("### {0}（解码 {1} / {2} 字节 / {3} 行）".format(
            arg, encoding, nbytes, len(lines)))
        print("汇总行 {0} 条 / passed {1} / failed {2} / ignored {3}".format(
            results, total_pass, total_fail, total_ign))
        if results == 0:
            # 判据 1：这是工具/用法失败，不是「这轮没跑测试」。
            print("  [FAIL] 读到 {0} 字节却匹配到 0 条 `test result:` —— 判为**读不到**"
                  "（不是测试日志，或编码/换行/截断有问题），不判为量为零".format(nbytes))
            unreadable.append(arg)
        if first_run is not None and first_res is not None and first_run > first_res:
            # 判据 2：跨流交错失真。
            print("  [WARN] 首个 Running 行号 {0} 晚于首个 test result 行号 {1}"
                  " —— stdout/stderr 交错失真，本轮红段的 target 归属**不可信**".format(
                      first_run + 1, first_res + 1))
        for target, passed, failed, ignored in rows:
            print("  [红] {0}  -> {1} passed / {2} failed / {3} ignored".format(
                target, passed, failed, ignored))
            for name in failures.get(target, []):
                print("        - {0}".format(name))
        # cargo 会把 failures 列表打印两遍，去重后可能与上面重复，故只保留逐 target 归组视图。
        print()
    if unreadable:
        print("LOG-SUMMARY FAIL（{} 个日志读不到：{}）".format(
            len(unreadable), "、".join(unreadable)))
        return 1
    print("LOG-SUMMARY PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
