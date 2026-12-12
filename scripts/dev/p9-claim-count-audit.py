#!/usr/bin/env python3
"""P9 声称例数逐格复算（只读）——把交付文档里的「N 例」对权威轮日志与当前树逐个核。

触发实例（登记为 **D-351**，纪律面 **PD-119**）：本轮往追溯矩阵 §3.10 落模块级例数时用了
`grep -c '#[test]'`，于是三格是高的——`agent-core/src/guard.rs:2277` 的文档注释里含字面
`#[test]`、`application/tests/architecture_guard.rs:1306` 的字符串里含字面 `#[test]`，而
`crates/report/src/*.rs` 的顶层 glob 取不到 `src/export/{html,pdf}.rs` 的 14 例。三种成因
分别是「注释当代码」「字符串当代码」「目录深度不够」，都不是给 grep 加个 `-v` 能修的，
所以判据必须换成两条独立口径：

    LOG  类断言 → 权威轮 `04-test.log` 里该测试目标段的 `test result: ok. N passed`；
    TREE 类断言 → `#[test]` **紧邻** `fn` 的配对式（中间不得夹别的代码）+ 目录**递归**；
                  并要求同组 TREE 之和 == 对应 LOG 值。

两个坑必须写明，否则本件自己就是新的假绿源：
1. `Doc-tests <crate>` 行**没有**括号里的 deps 路径（本仓 `04-test.log` 实测 Running 139 行
   + Doc-tests 38 行 == `test result: ok` 177 行）。只按括号内 deps 名匹配会静默丢掉
   38 个段，于是「逐包求和」永远对不上「四式总数」——本件把两式都算，并断言求和 == 总数。
2. 同名目标会出现多次（`fuzz_seeds` 住 analysis-anomaly 与 agent-skill 两包、
   `poc16_formal_arm` 住 app-cli 与 app-desktop 两包、`parity` / `isolation` 也各有两段），
   而 cargo 的 `Running tests/x.rs` 行**不带包名**。所以这类断言写成**多重集**比较，
   不写成单值——单值写法会随机命中其中一段。

只打印不断言的审计等于没有审计（PD-99），所以本件有退出码；「字面数 ≠ 配对数」的文件清单
即使全过也照样打印，供下一轮看出本仓的字面 `#[test]` 陷阱还剩几处。

用法：
    python3 scripts/dev/p9-claim-count-audit.py                 # 自动取最新含 04-test.log 的归档
    python3 scripts/dev/p9-claim-count-audit.py <归档目录名或绝对路径>   # 指定归档
    JPA_ROOT=<仓库根> python3 …                                # 副本跑时把树指回真树
退出码：0 = 全部相符；1 = 有不符或歧义（逐格打印 声称/实测/段名）。
"""
from __future__ import annotations

import os
import pathlib
import re
import sys

# ROOT 默认按脚本自身位置推（D-301/D-304：不得靠 cwd）；`JPA_ROOT` 可显式覆户口，专供
# 变异证明——把改过的副本放在仓库内别的深度下跑时，TREE 类断言必须仍指向真树，否则
# 「实测 0」会把**副本路径错**伪装成**声称错**，反证不成立。
ROOT = pathlib.Path(os.environ.get("JPA_ROOT") or pathlib.Path(__file__).resolve().parents[2])
EV = ROOT / "docs" / "reports" / "evidence"

RUN = re.compile(r"^\s*Running\s+.*?\(([A-Za-z0-9_./-]+?)-([0-9a-f]{7,})\)$")
DOCT = re.compile(r"^\s*Doc-tests\s+(\S+)\s*$")
RES = re.compile(r"^test result:\s*\w+\.\s*(\d+) passed;\s*(\d+) failed;.*?(\d+) ignored")
PAIR = re.compile(r"#\[test\]\s*\n\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+[a-z0-9_]+")

# 四式（清单 §1.2）在 P9 权威轮的读数，用于「逐包求和 == 总数」的互校。
TOTAL_PASSED = 4140

# LOG：(声称文本, 段名, 期望 passed 的**多重集**（同名多段时给多个）)
LOG_CLAIMS = [
    ("jpa-agent-core lib", "jpa_agent_core", [78]),
    ("jpa-agent-skill lib", "jpa_agent_skill", [62]),
    ("jpa-report lib（C10 拆分后）", "jpa_report", [23]),
    ("agent-core/tests/entry_surface.rs", "entry_surface", [7]),
    ("agent-core/tests/skills_e2e.rs", "skills_e2e", [12]),
    ("agent-skill/tests/frozen_reconciliation.rs", "frozen_reconciliation", [12]),
    ("fuzz_seeds 两段（analysis-anomaly 5 / agent-skill 7）", "fuzz_seeds", [5, 7]),
    ("agent-skill/tests/shipped_matches_the_on_disk_tree.rs", "shipped_matches_the_on_disk_tree", [7]),
    ("agent-skill/tests/skill_docs_restate_the_nine_prohibitions.rs", "skill_docs_restate_the_nine_prohibitions", [6]),
    ("application/tests/architecture_guard.rs", "architecture_guard", [19]),
    ("app-desktop/tests/offscreen.rs", "offscreen", [25]),
    ("app-cli/tests/skill_batch.rs", "skill_batch", [11]),
    ("app-cli/tests/version_surface.rs", "version_surface", [6]),
    ("poc16_formal_arm 两段（app-desktop 4 / app-cli 5）", "poc16_formal_arm", [4, 5]),
    ("report/tests/export_parity.rs", "export_parity", [7]),
    ("storage/tests/migration.rs", "migration", [7]),
    ("jpa-domain lib（agent.rs +15）", "jpa_domain", [332]),
    ("jpa-application lib（report 拆出后）", "jpa_application", [114]),
    ("jpa-storage lib", "jpa_storage", [204]),
    ("data-access entity_store", "entity_store", [46]),
    ("domain/tests/enum_cardinality.rs（计划 §4：登记基数 45 → 实测 47）", "enum_cardinality", [47]),
    ("jpa-visualization lib", "jpa_visualization", [89]),
]

# TREE：(声称文本, 仓库相对路径（文件或目录）, 声称例数)
TREE_CLAIMS = [
    ("agent-core/src/context.rs", "crates/agent-core/src/context.rs", 10),
    ("agent-core/src/planner.rs", "crates/agent-core/src/planner.rs", 15),
    ("agent-core/src/tools.rs", "crates/agent-core/src/tools.rs", 18),
    ("agent-core/src/guard.rs", "crates/agent-core/src/guard.rs", 22),
    ("agent-core/src/evidence.rs", "crates/agent-core/src/evidence.rs", 11),
    ("agent-skill src 八文件", "crates/agent-skill/src", 62),
    ("report src（含子目录 export/）", "crates/report/src", 23),
    ("contracts/src/tool.rs", "crates/contracts/src/tool.rs", 8),
    ("domain/src/agent.rs", "crates/domain/src/agent.rs", 15),
    ("application/src/upgrade.rs", "crates/application/src/upgrade.rs", 19),
    ("report/tests 九文件", "crates/report/tests", 38),
    ("agent-skill/tests 四文件", "crates/agent-skill/tests", 32),
    ("app-desktop 四测试目标（offscreen 25 + isolation 2 + parity 2 + poc16 4）", "crates/app-desktop/tests", 33),
    # LOG 只按段名匹配，段名不含包名 ⇒ 「谁家的 enum_cardinality」全靠 label 自觉。此处补一条
    # 文件系统侧断言，把「测试住在 crates/domain/tests/」钉住（P9 复算时曾把它写成 data-access，
    # 值 47 对得上、归属是错的——归属错不会让本件变红，只有这条 TREE 断言会）。
    ("domain/tests/enum_cardinality.rs 归属校验", "crates/domain/tests/enum_cardinality.rs", 47),
    ("data-access/tests/entity_store.rs 归属校验", "crates/data-access/tests/entity_store.rs", 46),
]

# 求和互校：TREE 组必须回到对应 LOG 值（只改单格而不回求和 = 把错值换成另一个错值）。
SUMS = [
    ("agent-core 六模块 → jpa_agent_core lib 78", 78,
     ["crates/agent-core/src/context.rs", "crates/agent-core/src/planner.rs",
      "crates/agent-core/src/tools.rs", "crates/agent-core/src/guard.rs",
      "crates/agent-core/src/evidence.rs", "crates/agent-core/src/lib.rs"]),
    ("report/src 四文件 → jpa_report lib 23", 23,
     ["crates/report/src/cpu.rs", "crates/report/src/memory.rs",
      "crates/report/src/export/html.rs", "crates/report/src/export/pdf.rs"]),
]


def parse_log(path: pathlib.Path):
    """返回 [(段名, passed, failed, ignored)]；`Running` 取括号内 deps 名，`Doc-tests` 取包名。"""
    out, cur = [], None
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        s = line.rstrip()
        m = RUN.match(s)
        if m:
            cur = m.group(1).rsplit("/", 1)[-1]
            continue
        d = DOCT.match(s)
        if d:
            cur = "doctest-" + d.group(1)
            continue
        r = RES.match(s.strip())
        if r and cur:
            out.append((cur, int(r.group(1)), int(r.group(2)), int(r.group(3))))
            cur = None
    return out


def paired(path: pathlib.Path) -> int:
    return len(PAIR.findall(path.read_text(encoding="utf-8", errors="replace")))


def tree_count(rel: str) -> int:
    p = ROOT / rel
    files = [p] if p.is_file() else sorted(x for x in p.rglob("*.rs"))
    return sum(paired(f) for f in files), len(files)


def complete(p: pathlib.Path) -> bool:
    """归档是否跑到了收尾行。缺 `结论=` = 轮被中断（**D-352** 那种死法），
    它的 `04-test.log` 只覆盖到一半，拿它复算例数会把「没跑到」读成「不符」。"""
    s = p / "summary.txt"
    if not s.exists():
        return False
    return re.search(r"^结论=", s.read_text(encoding="utf-8", errors="replace"), re.M) is not None


def archive(argv) -> pathlib.Path:
    if len(argv) > 1:
        # 允许绝对路径：变异证明需要把改过的副本放到仓库内别的深度下跑，而 ROOT 是按脚本
        # 自身位置推的（D-301/D-304）——只收目录名的话，副本会因 ROOT 不同而报「找不到归档」，
        # 于是 rc=1 是**错因**退出，不构成反证。
        p = pathlib.Path(argv[1])
        p = p if p.is_absolute() else EV / p
        if not complete(p):
            print("告：指定归档 {0} 无收尾行（轮未跑完，其日志不足以当权威复算）".format(p.name),
                  file=sys.stderr)
        return p
    cands = sorted(p for p in EV.glob("*")
                   if re.fullmatch(r"\d{8}T\d{6}Z", p.name) and (p / "04-test.log").exists()
                   and complete(p))
    if not cands:
        raise SystemExit("找不到「已跑到收尾行」的非 ABORTED 归档（进行中/宕掉的轮一律不取）")
    return cands[-1]


def latest_src_mtime() -> float:
    """仓内全部 .rs 的最新 mtime（粗筛用；**不得单独当判据**，见下）。"""
    newest = 0.0
    for base in ("crates", "poc"):
        for f in (ROOT / base).rglob("*.rs"):
            if "target" in f.parts:
                continue
            mtime = f.stat().st_mtime
            if mtime > newest:
                newest = mtime
    return newest


def src_files():
    out = []
    for base in ("crates", "poc"):
        for f in (ROOT / base).rglob("*.rs"):
            if "target" in f.parts:
                continue
            out.append(f)
    return out


def src_digest() -> str:
    """与门禁 `src_digest()` 同口径（quality-gate.sh:195-203）：`crates` + `poc` 下
    `*/src/*.rs` 按 `LC_ALL=C sort` 排序，两级 sha256 取前 16 位。本件用它而不是 mtime 来
    判时效，理由同门禁注释：mtime 会被 `touch` 推动而内容不变。

    **必须 `as_posix()`**（**D-378**）：排序键与被哈希的那一行都含路径，而 `find` 在哪个平台都给
    正斜杠。写成 `str(relative_to(...))` 时，Windows 上得到的是反斜杠路径——排序键被 `\\`(0x5C)
    的字典序改写，被哈希的字节流也与门禁不同形，于是「同口径」这句在 Windows 上根本不成立。
    本机三个值：修复前本件 **a6807600677813ec**；只修本函数而 shell 侧不归一时 shell 给
    **7cd68c101c95c41f**（差在 `sha256sum` 用 `*` 分隔而 `shasum` 用两空格，见 **D-378**）；
    两侧都修后同为 **9f5dc5b0ef77f257**——两个语言的独立实现互校，这才是本函数存在的意义。
    """
    import hashlib
    buf = b""
    for f in sorted((p for p in src_files() if "src" in p.parts),
                    key=lambda p: p.relative_to(ROOT).as_posix().encode()):
        digest = hashlib.sha256(f.read_bytes()).hexdigest()
        buf += "{0}  {1}\n".format(digest, f.relative_to(ROOT).as_posix()).encode()
    return hashlib.sha256(buf).hexdigest()[:16]


def git_tracked(rel: str) -> bool:
    import subprocess
    return bool(subprocess.run(["git", "ls-files", "--", rel], cwd=str(ROOT),
                               capture_output=True, text=True).stdout.strip())


def git_clean(rel: str, ref: str = "HEAD") -> bool:
    import subprocess
    return subprocess.run(["git", "diff", "--quiet", ref, "--", rel],
                          cwd=str(ROOT)).returncode == 0


def head_commit() -> str:
    import subprocess
    return subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(ROOT),
                          capture_output=True, text=True).stdout.strip()


def main(argv) -> int:
    ar = archive(argv)
    log = ar / "04-test.log"
    if not log.exists():
        print("归档缺 04-test.log：{0}".format(ar), file=sys.stderr)
        return 1
    rows = parse_log(log)
    bad = 0
    print("复算归档 {0}：解出 {1} 段（日志内 Running {2} + Doc-tests {3}）".format(
        ar.name, len(rows),
        sum(1 for l in log.read_text(encoding="utf-8", errors="replace").splitlines() if RUN.match(l.rstrip())),
        sum(1 for l in log.read_text(encoding="utf-8", errors="replace").splitlines() if DOCT.match(l.rstrip()))))

    # 第三道互校：归档必须不早于当前代码——否则本件声称的「权威轮逐包真值」复算的是**上一份代码**（
    # P9 实跑中发生过：权威轮在跑时自动选中了 Stage 0 的 40 步轮，22 格全报不符）。
    # 但**光看 mtime 会把良性 touch 读成陈旧**（**D-356**）：`scripts/baseline.sh:176` 为了测
    # 「改底层 crate 后的增量构建」故意 `touch crates/kernel/src/lib.rs`，内容一字不变而 mtime
    # 前进——权威轮自己的 13-baseline 步就会触发。故这里分两层：mtime 只做粗筛，定性一律回到
    # 内容（src 面回 `src_digest`，其余 .rs 回 `git diff HEAD`），只有内容真变了才算不符。
    log_mtime = log.stat().st_mtime
    stale = [f for f in src_files() if f.stat().st_mtime > log_mtime]
    if not stale:
        print("时效：无 .rs 晚于归档 04-test.log（余量 {0:.0f} s）".format(
            log_mtime - latest_src_mtime()))
    else:
        recorded = None
        round_commit = None
        s = (ar / "summary.txt")
        if s.exists():
            text = s.read_text(encoding="utf-8", errors="replace")
            m = re.search(r"^src_digest=([0-9a-f]+)", text, re.M)
            recorded = m.group(1) if m else None
            g = re.search(r"^Git \u63d0\u4ea4\s*:\s*([0-9a-f]{7,40})", text, re.M)
            round_commit = g.group(1) if g else None
        now = src_digest()
        same_head = bool(round_commit) and head_commit().startswith(round_commit)
        real, touched = [], []
        for f in stale:
            rel = str(f.relative_to(ROOT))
            # 两条内容侧证明，命中任一即算良性 touch：① src 面的 `src_digest` 与轮内记录相同；
            # ② 文件被跟踪且与**轮内那个 commit** 比内容无差异。轮还在跑时①拿不到
            # （summary 末尾行未写），②仍能定性——否则 baseline.sh 的 touch 会永远被读成「改了代码」。
            # ② 不得再叠 `same_head`：**本轮收口 commit `daac955` 一落，HEAD 就不再等于轮内 commit**，
            # 而 `crates/kernel/tests/bench_types.rs` 只在 17:00 被 touch 过（与 f278bc8 比内容一字未变），
            # 叠上该条件就会把「已入库且未改内容」误判为陈旧——**D-356** 说的是定性回到内容，
            # 而 HEAD 是否动过不是内容。`git diff --quiet <轮内 commit>` 本身就是内容对比，
            # 真改了仍会退红（反证见交付清单 §5.1 第 19 条）。
            if "src" in f.parts and recorded and now == recorded:
                touched.append(rel)
            elif git_tracked(rel) and round_commit and git_clean(rel, round_commit):
                touched.append(rel)
            else:
                real.append(rel)
        # 「同轮=是/否」用等号而不是空格：汉字间夹单空格会被门禁七d 的 CJK 夹空格复扫判红，
        # 而本行是文档要逐字回抄的输出（入口文档 §23.11 D-375）。
        print("时效：{0} 个 .rs 的 mtime 晚于归档日志（src_digest 现算 {1} / 轮内 {2} / HEAD 同轮="
              "{3}；HEAD 不同轮不等于内容变了，定性看 {4}）".format(
                  len(stale), now, recorded or "未记录", "是" if same_head else "否",
                  "git diff --quiet <轮内 commit>"))
        if touched:
            print("[良性] 内容未变（touch 型，多为 baseline.sh 的增量构建臂）：{0}".format(
                ", ".join(sorted(touched))))
        if real:
            print("[陈旧] 内容真变了，本件的逐包真值对这些文件不再成立，必须对新归档重跑：{0}".format(
                ", ".join(sorted(real))))
            bad += 1

    # 口径 1：逐包求和必须等于四式的 passed 总数。
    got_total = sum(r[1] for r in rows)
    if got_total != TOTAL_PASSED:
        print("[不符] 逐包求和 {0} != 四式 passed 总数 {1}".format(got_total, TOTAL_PASSED))
        bad += 1
    else:
        print("互校：逐包求和 == 四式 passed 总数 == {0}".format(got_total))

    # 口径 2：逐格。
    for label, name, expect in LOG_CLAIMS:
        got = sorted(r[1] for r in rows if r[0] == name)
        if not got:
            print("[歧义] LOG 段缺失：{0}（name={1}）".format(label, name))
            bad += 1
        elif got != sorted(expect):
            print("[不符] LOG {0} 声称 {1}，实测 {2}".format(label, sorted(expect), got))
            bad += 1

    for label, rel, claim in TREE_CLAIMS:
        got, nfiles = tree_count(rel)
        if got != claim:
            print("[不符] TREE {0} 声称 {1}，实测 {2}（{3} 个文件）".format(label, claim, got, nfiles))
            bad += 1

    for label, expect, rels in SUMS:
        got = sum(tree_count(r)[0] for r in rels)
        if got != expect:
            print("[不符] 求和 {0} 应为 {1}，实得 {2}".format(label, expect, got))
            bad += 1

    # 即使全过也打印：字面 `#[test]` 次数 ≠ 配对次数的文件 = 本仓注释/字符串陷阱清单。
    traps = []
    for f in sorted((ROOT / "crates").rglob("*.rs")):
        txt = f.read_text(encoding="utf-8", errors="replace")
        if txt.count("#[test]") != len(PAIR.findall(txt)):
            traps.append("{0}（字面 {1} / 配对 {2}）".format(
                f.relative_to(ROOT), txt.count("#[test]"), len(PAIR.findall(txt))))
    print("字面 `#[test]` 与配对数不等的文件 {0} 个：{1}".format(
        len(traps), "、".join(traps) if traps else "无"))
    if bad:
        print("CLAIM-COUNT-AUDIT FAIL（{0} 处不符/歧义）".format(bad))
        return 1
    print("CLAIM-COUNT-AUDIT PASS（LOG {0} 格 + TREE {1} 格 + 求和 {2} 组 + 总数互校全部相符）".format(
        len(LOG_CLAIMS), len(TREE_CLAIMS), len(SUMS)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
