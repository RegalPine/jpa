#!/usr/bin/env python3
"""交付文档具名用例存在性审计（只读）——防「文档里的用例名查无此人」（P8 **D-280** 同类）。

P9 的触发实例（登记为 **D-350**）：入口文档 §22.5 第 4 项写的是
`malformed_skill_metadata_risk_label_is_rejected`，而仓内实名是
`malicious_skill_metadata_risk_label_is_rejected`（`crates/agent-core/src/guard.rs:1725`）——
一个按语义顺手编出来的近名，编译与测试都不会红，只有回到树上逐个 grep 才抓得住。

判据：把指定文档区间里所有**反引号包住的裸小写标识符**当用例名候选，逐个回当前树找
`fn <name>`。找不到的进嫌疑清单；嫌疑必须在 `EXPLAINED` 里逐条写明「它不是用例名，是 X」
才不判红。两侧集合规模一律打印（**PD-99**：不打印左集规模时，「换源」与「真缺陷」不可分）。

注意「在 src/ 下找到」**不等于**不是用例——本仓 agent-core 的单测写在模块内
`#[cfg(test)] mod tests` 里（context/planner/tools/guard/evidence 五文件共 77 例），
所以本件按 `fn` 定义存在性判定，不按目录判定。

用法：
    python3 scripts/dev/p9-case-name-audit.py                     # 默认审计 P9 入口文档 §22
    python3 scripts/dev/p9-case-name-audit.py <doc.md> <锚串>       # 审计指定区间
退出码：0 = 嫌疑全部被解释；1 = 有未解释嫌疑（或锚不存在）。
"""
import pathlib
import re
import sys

DOC = pathlib.Path("docs/reports/JPA-P9-入口门禁判定与合规偏差.md")
MARK = "## 22. Stage 9"
CAND = re.compile(r"`([a-z][a-z0-9_]{5,})`")
DEF = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?fn\s+([a-z][a-z0-9_]*)", re.M)
SEARCH_ROOTS = ("crates", "poc", "fuzz")

# 非用例名但合法的反引号引用，逐条给理由；空集时本表就是零成本。
EXPLAINED = {
    "architecture_guard": "测试目标文件名（crates/application/tests/architecture_guard.rs），非用例名",
    "assert_cmd": "Cargo 依赖名，非用例",
    "code_files": "quality-gate.sh 的函数名（src_digest 的输入集）",
    "contracts": "crate 名，非用例",
    "enum_cardinality": "测试目标文件名（crates/domain/tests/enum_cardinality.rs），非用例名；§22.6 第 8 项专门纠过它的归属",
    "continue": "散文里引用的 Rust 关键字",
    "dataset_id": "结构体字段名（端到端用例的反查键）",
    "hdiutil": "外部命令名",
    "idx_skill_execution_session": "storage 索引名（migration.rs）",
    "jpa_agent_core": "04-test.log 里的包段名（逐包复算的 key）",
    "jpa_application": "同上（§3.9 / §22.6 第 9 项引的是 P8 逐包归集口径的包名）",
    "jpa_domain": "同上（§22.6 第 9 项的 282 → 317 就是该包的 `src/` 例数）",
    "jpa_agent_skill": "同上（Stage 5 新建 crate 的日志段名）",
    "jpa_report": "同上（C10 拆分后的新包）",
    "panicked": "fuzz 日志里的关键行，非用例",
    "release_detach": "quality-gate.sh 步骤函数内的局部清理函数名（D-352）",
    # §22.7 把「§4.2 的六项」改为「七项」时逐条列名带进来的（清单 §5.1 第 14 条）。
    # 它是字段名与 manifest 键，而 O9 要类型化的正是它 ⇒ 不是用例名。
    "risk_level": "结构体字段名与 Skill manifest 键（`crates/contracts/src/tool.rs:521`、`crates/agent-skill/src/manifest.rs:103`），非用例名",
    "run_release_smoke_step": "quality-gate.sh 的步骤函数名（34 步）",
    "run_step": "quality-gate.sh 的步骤驱动函数名",
    "run_step_c": "quality-gate.sh 的函数名",
    "skill_execution": "storage 表名",
    "src_digest": "quality-gate.sh 写的 summary 键名（也同名函数）",
    "archive_started": "quality-gate.sh 写的 summary 键名（归档起始时刻，证据时效判据的一边）",
    "latest_code_mtime": "quality-gate.sh 写的 summary 键名（仓内最新代码 mtime，**D-356** 说的就是它不能单独定案）",
    "tool_call_input": "fuzz 目标名（第 9 目标）",
    # 两条 sha256 是注入反证的三态摘要，逐字符引用（§22.2）。
    "e16d3bce6ec06a08d6dd181e06fe0b2b337da25a4a203722f7155dfc99a7b23d": "sha256 字面量",
    "ff0e43199226fb5db3c57be3b6c862a4ab65477659bedce5fbe64736fa6e7f80": "sha256 字面量",
    # 空集的 sha256 前 16 位：§22.6 D-352 用它证明「harness 放错深度 = 测空气」。
    "e3b0c44298fc1c14": "空输入的 sha256 前 16 位（字面量，非用例名）",
    "edf20faad9142fb1": "P9 权威轮的 `src_digest` 值（**D-356** 引用的是 summary 里的哈希字面量）",
    # 这一条是**被纠正的旧名本身**：§22.4 末段专门记录它曾查无此人，故必须留在文档里。
    "the_desktop_side_projection_rules_are_reproducible_here": "§22.4 记录的已被纠正旧名（缺陷本体）",
    # 同理：§22.6 D-350 登记的假引证名本体（文档当场写明它查无此人并给出实名）。
    "malformed_skill_metadata_risk_label_is_rejected": "§22.6 D-350 登记的假引证名（缺陷本体，实名 malicious_…）",
}


def main(argv) -> int:
    doc = pathlib.Path(argv[1]) if len(argv) > 1 else DOC
    mark = argv[2] if len(argv) > 2 else MARK
    if not doc.exists():
        print("文档不存在：{0}".format(doc), file=sys.stderr)
        return 1
    text = doc.read_text(encoding="utf-8", errors="replace")
    at = text.find(mark)
    if at < 0:
        print("找不到锚「{0}」，审计无意义".format(mark), file=sys.stderr)
        return 1
    cited = sorted(set(CAND.findall(text[at:])))

    defined = set()
    files = 0
    for base in SEARCH_ROOTS:
        root = pathlib.Path(base)
        if not root.exists():
            continue
        for path in root.rglob("*.rs"):
            if "target" in path.parts:
                continue
            files += 1
            defined.update(DEF.findall(path.read_text(encoding="utf-8", errors="replace")))

    hits = [n for n in cited if n in defined]
    suspects = [n for n in cited if n not in defined and n not in EXPLAINED]
    print("审计 {0} 之「{1}」之后：候选标识符 {2} 个 / 树内 *.rs {3} 个 / 命中 fn 定义 {4} 个".format(
        doc, mark, len(cited), files, len(hits)))
    print("未解释嫌疑 {0} 个".format(len(suspects)))
    for name in suspects:
        print("  嫌疑：{0}".format(name))
    if suspects:
        print("处置：改文档为仓内实名，或（确属合法引用时）在 EXPLAINED 里写明它是什么")
        return 1
    print("CASE-NAME-AUDIT PASS（{0} 个具名引用全部回得到树内 `fn`，或已逐条解释）".format(len(cited)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
