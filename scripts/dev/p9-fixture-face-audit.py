"""GD-P10 类 hprof 夹具的登记自洽核验：磁盘 / git index / .gitignore / meta.yaml 四处对齐。

## 为什么这是一件判据件而不是探针

P9 入口文档 §23.8 **D-370** 的 7 例红被写成「夹具缺席」，而「缺席」有四种截然不同的含义：
策略上禁止入库（README §5 的 > 5 MB 阈值）、登记表已声明不入库（`variants[].committed: false`）、
本机跑过采集脚本临时产出、外部存储已登记可取回。把这四种混成一句话，就会既看不出干净检出必红，
也看不出「补进仓库」其实正面撞策略。所以本件把四处并排打印，并**只对不一致退红**：

- `committed: true` 的臂必须出现在 `git ls-files` 里（否则登记表在说谎）；
- `committed: false` 的臂必须**不在** index（否则策略与实况背离）；
- 顶层 `file` 与 `external` 必须自洽（`external = not 主臂入库`，这是生成器的定义式）；
- `location` 若带逐臂清单（h0 混合态形状），清单必须与 `committed: false` 的臂集合**逐字相同**
  （`tests/fixtures/scripts/gen-hprof-golden.py` 的 `uncommitted` 就是这句话的来源，
  重生成会改写 `location`，两者一旦漂移说明有人手改了生成物）；若无清单（h1 全不入库形状），
  只要求它非空——重建路径有登记即可；
- 磁盘上存在但未入库的 `.hprof` 逐条列出——这是「本机绿、干净检出红」的直接现场。

## 两条取证纪律（都是本轮实际踩过的）

1. `git check-ignore` **必须带 `--no-index`**：不带时对已入库文件一律回「无规则」，
   于是 `.gitignore:53` 那条白名单会被读成「这文件从没被忽略规则覆盖过」。
2. `subprocess.run(..., text=True)` 默认按 locale（中文 Windows 是 CP936）解码 git 的 UTF-8
   输出，会抛 `UnicodeDecodeError` 把证据整个吞掉 ⇒ 显式 `encoding="utf-8"`（**PD-127** 同族）。

用法：python scripts/dev/p9-fixture-face-audit.py [样本目录名…]
      缺省核验 tests/fixtures/hprof/ 下所有带 `variants:` 登记的样本。
"""
import os
import pathlib
import re
import subprocess
import sys

import yaml

# 锚在仓根，不靠 cwd（同 p9-case-name-audit.py 的口径，D-301/D-304）。
ROOT = pathlib.Path(__file__).resolve().parents[2]
MB = 1024 * 1024
# 「以下臂不入库（逐臂真值见 variants[].committed）：A、B、C；」——h0 混合态的逐臂清单。
LISTED = re.compile(r"不入库[^：:]*[：:]\s*([^；;]*)")


def git(*args):
    r = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True,
                       encoding="utf-8", errors="replace")
    return r.stdout.strip()


def face(rel_path):
    """一个夹具的三态：磁盘 / index / 命中的忽略规则（--no-index 才看得到已入库件的规则）。"""
    abs_path = ROOT / rel_path.replace("/", os.sep)
    return (
        abs_path.exists(),
        abs_path.stat().st_size if abs_path.exists() else -1,
        bool(git("ls-files", "--", rel_path)),
        git("check-ignore", "-v", "--no-index", "--", rel_path).split("\t")[0],
    )


def audit(sample, problems):
    base = "tests/fixtures/hprof/" + sample
    meta_abs = ROOT / base.replace("/", os.sep) / "meta.yaml"
    if not meta_abs.exists():
        # 指定的样本名打错时必须给可行动的失败，而不是让 pathlib 抛栈——
        # 抛栈长得像「判据件坏了」，而事实是「参数不存在」（PD-127 同族）。
        print("### {}  [FAIL] 无 meta.yaml（{}）".format(sample, meta_abs.relative_to(ROOT)))
        problems.append("{}: 样本不存在或缺 meta.yaml".format(sample))
        return 0
    doc = yaml.safe_load(meta_abs.read_text(encoding="utf-8"))
    variants = doc.get("variants") or []
    print("### {}  （顶层 file={} external={}）".format(sample, doc.get("file"), doc.get("external")))

    uncommitted = [v["file"] for v in variants if not v.get("committed")]
    committed = [v["file"] for v in variants if v.get("committed")]
    for v in variants:
        rel = "{}/{}".format(base, v["file"])
        on_disk, size, tracked, rule = face(rel)
        want = "入库" if v.get("committed") else "不入库"
        flag = ""
        if v.get("committed") and not tracked:
            flag = "  ← **登记说入库，index 里没有**"
            problems.append("{}: {} committed:true 但未入库".format(sample, v["file"]))
        if not v.get("committed") and tracked:
            flag = "  ← **登记说不入库，却在 index 里**"
            problems.append("{}: {} committed:false 但已入库".format(sample, v["file"]))
        print("   {:<26} {:<6} 磁盘 {:>3} {:>11} 字节  入库 {}  忽略规则 {}{}".format(
            v["file"], want, "有" if on_disk else "无", size, "是" if tracked else "否",
            rule or "无", flag))

    # 顶层 file/external 按 `gen-hprof-golden.py` 的语义就是「主臂是否入库」（`external = not
    # committed`），逐臂真值在 `variants[].committed`。两者互斥时登记表在说谎。
    top_file = doc.get("file")
    if top_file:
        top_tracked = bool(git("ls-files", "--", "{}/{}".format(base, top_file)))
        want = doc.get("external") is not True
        print("   顶层 file 入库={} / external={} 要求入库={} → {}".format(
            top_tracked, doc.get("external"), want,
            "一致" if top_tracked == want else "**不一致**"))
        if top_tracked != want:
            problems.append("{}: 顶层 external:{} ⇒ 主臂应{}，但 index 里实际{}".format(
                sample, doc.get("external"), "入库" if want else "不入库",
                "有" if top_tracked else "无"))

    # `location` 有两种合法形状（都由生成器产出）：
    #   h0 混合态 → 带「以下臂不入库：A、B、C」逐臂清单，清单必须与 committed:false 集合**逐字相同**；
    #   h1 全不入库 → 只给重建脚本不给清单，此时只要求 location 非空（重建路径有登记）。
    location = doc.get("location") or ""
    expect = sorted(uncommitted)
    m = LISTED.search(location)
    if m:
        listed = sorted(x.strip() for x in m.group(1).split("、") if x.strip())
        ok = listed == expect
        print("   location 逐臂清单 {} 项 / committed:false {} 项 → {}".format(
            len(listed), len(expect), "一致" if ok else "**不一致**"))
        if not ok:
            problems.append("{}: location 清单 {} 与 committed:false 集合 {} 不一致".format(
                sample, listed, expect))
    else:
        print("   location 无逐臂清单（h1 形状）→ 核验非空：{}".format("是" if location else "**空**"))
        if not location:
            problems.append("{}: location 为空，不入库臂的重建路径无处登记（D-370 的成因本体）".format(
                sample))
    if committed:
        print("   committed:true 的臂：{}（主臂入库、location 不提其余臂属正常）".format(
                "、".join(committed)))

    # 磁盘有但未入库 = 「本机绿 / 干净检出红」的直接现场（D-370 的成因本体）。
    stray = []
    raw = git("ls-files", "-z", "--", base)
    tracked_set = set(x for x in raw.split("\0") if x)
    for dp, _dns, fns in os.walk(ROOT / base.replace("/", os.sep)):
        for f in fns:
            if not f.endswith(".hprof"):
                continue
            rel = os.path.relpath(os.path.join(dp, f), ROOT).replace("\\", "/")
            if rel not in tracked_set and os.path.getsize(os.path.join(dp, f)) > 0:
                stray.append((os.path.getsize(os.path.join(dp, f)), rel))
    print("   磁盘存在但未入库的 .hprof：{} 个".format(len(stray)))
    for size, rel in stray:
        print("      {:>12} ({:.1f} MB)  {}".format(size, size / MB, rel))
    return len(variants)


def main(argv):
    names = argv[1:] or sorted(
        p.name for p in (ROOT / "tests/fixtures/hprof").iterdir()
        if p.is_dir() and (p / "meta.yaml").exists())
    print("核验样本 {} 个：{}".format(len(names), "、".join(names)))
    problems = []
    total = 0
    for n in names:
        total += audit(n, problems)
    print("\n== 汇总：臂 {} 个 / 不一致 {} 处".format(total, len(problems)))
    for p in problems:
        print("   [FAIL]", p)
    if problems:
        print("FIXTURE-FACE-AUDIT FAIL（登记与仓库实况相互矛盾，见上）")
        return 1
    print("FIXTURE-FACE-AUDIT PASS（逐臂 committed 与 index/磁盘/location 全部对齐）")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
