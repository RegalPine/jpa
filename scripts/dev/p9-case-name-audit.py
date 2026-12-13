#!/usr/bin/env python3
"""交付文档具名用例存在性审计（只读）——防「文档里的用例名查无此人」（P8 **D-280** 同类）。

P9 的触发实例（登记为 **D-350**）：入口文档 §22.5 第 4 项写的是
`malformed_skill_metadata_risk_label_is_rejected`，而仓内实名是
`malicious_skill_metadata_risk_label_is_rejected`（`crates/agent-core/src/guard.rs:1725`）——
一个按语义顺手编出来的近名，编译与测试都不会红，只有回到树上逐个 grep 才抓得住。

判据：把指定文档区间里所有**反引号包住的裸小写标识符**当用例名候选，逐个回当前树找
`fn <name>`。找不到的进嫌疑清单；嫌疑必须在 `EXPLAINED` 里逐条写明「它不是用例名，是 X」
才不判红。两侧集合规模一律打印（**PD-99**：不打印左集规模时，「换源」与「真缺陷」不可分）。

候选形态原本是**裸标识符闭反引号**一种，于是写成 `` `foo()` `` / `` `foo(bar)` `` 的具名引用
一律不进候选（**D-382**：同一区间实测 19 个名字只以括号形出现，其中 10 个确是树内 `fn`——
说明文档确实按这个形态引用真用例，而判据对这个形态失明；变异反证见 §23.13）。现在正则放宽到
可带参数尾巴，被引用面同时扩到 `scripts/` 下的 `*.py` / `*.sh`：那些是本轮大量引用的**门禁函数**
（`pick_pybin` / `sha_norm` / `check_poc16_report` 等），只按目录判会误伤成假嫌疑。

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

# 锚到仓根，不靠 cwd（入口文档 **D-301** / **D-304** 的口径：判据件必须能在任意 cwd 下复算）。
# 原先 `DOC` 与 `SEARCH_ROOTS` 都是相对路径，在 `scripts/dev/` 下直接跑会得到「找不到文档」，
# 而那看起来像「文档被删了」而不是「我站错目录了」。
ROOT = pathlib.Path(__file__).resolve().parents[2]
DOC = ROOT / "docs/reports/JPA-P9-入口门禁判定与合规偏差.md"
MARK = "## 22. Stage 9"
CAND = re.compile(r"`([a-z][a-z0-9_]{5,})(?:\([^`]*\))?`")
DEF = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?fn\s+([a-z][a-z0-9_]*)", re.M)
# 门禁件侧的定义面（**D-382**）：文档同样逐字引用 shell 函数与 python 函数名，
# 只收 `*.rs` 会把它们推成嫌疑——而它们既不是假名也不是需要豁免的引用。
PY_DEF = re.compile(r"^(?:async\s+)?def\s+([a-z][a-z0-9_]*)", re.M)
SH_DEF = re.compile(r"^\s*([a-z][a-z0-9_]*)(?:\(\))?[ \t]*\{", re.M)
SEARCH_ROOTS = ("crates", "poc", "fuzz")
SCRIPT_ROOTS = ("scripts", "tests/fixtures/scripts")
# cargo 构建产物在 `target/` 下的特征子目录名。
ARTIFACT_CHILDREN = ("debug", "release", "incremental", "tmp", "doc")


def is_build_artifact(path: pathlib.Path) -> bool:
    """区分「cargo 的 target 目录」与「恰好叫 target 的源码目录」。

    原判据是 `"target" in path.parts: continue`——一条按**目录名**而非按**角色**的过滤，
    于是 `crates/diagnostics/src/target/{identity,resolver}.rs` 整块被跳过：这两个模块里的
    `fn` 永不进 `defined`，文档引用它们时本该「查无此人」却判 PASS。这与本轮查出的
    `.gitignore` `**/target/` 吞源码是**同一词形的两处失守**（**D-350 族**：按名字猜角色）。
    真产物的判据不是目录叫 target，而是它位于仓根的 `target/debug|release|...` 之下。
    """
    parts = path.parts
    if "target" not in parts:
        return False
    index = parts.index("target")
    if "src" in parts:
        # 源码树里的 target 目录一律要扫，宁可多扫不可漏扫。
        return False
    if index == 0:
        return True
    return len(parts) > index + 1 and parts[index + 1] in ARTIFACT_CHILDREN


# 非用例名但合法的反引号引用，逐条给理由；空集时本表就是零成本。
EXPLAINED = {
    "architecture_guard": "测试目标文件名（crates/application/tests/architecture_guard.rs），非用例名",
    "assert_cmd": "Cargo 依赖名，非用例",
    "code_files": "quality-gate.sh 的函数名（src_digest 的输入集）",
    "contracts": "crate 名，非用例",
    "crates": "目录名（workspace 成员所在树），§23.13 D-382 引它列本件的 `SEARCH_ROOTS` 清单",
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
    # ---- 以下 10 条由 §23（Windows 真机首轮）引入，逐条给身份而非放宽判据 ----
    "binary": "git attribute 值（`.gitattributes:6` = `*.hprof binary`），§23.8 D-370b 引它证明未启用 LFS",
    "closesocket": "Winsock API 名（见 `crates/collector-otel/src/receiver.rs` 的收尾注释），非用例",
    # 两个 commit 号是**被证伪的锚点本身**：§23.9 第 2 行登记 `git cat-file -t` 对它们全部报
    # `fatal: Not a valid object name`。文档必须继续出现它们，否则那条登记无从指认。
    "daac955": "commit 号字面量（§23.9 第 2 行：当前对象库不可解析，引用的是「不可解」这件事本体）",
    "f278bc8": "同上，commit 号短写（P9 权威轮 `src_digest` 互校引用它）",
    "expect": "Rust 方法名 `Result::expect`，出现在 §23.10 的逐字 panic 签名里",
    "getrusage": "POSIX API 名（`crates/kernel/src/procres.rs` 等 23 个文件），§23.7 D-369 的 `cfg(unix)` 门控族之一",
    "reference_edges": "`meta.yaml` 的 `variants[]` 字段名，§23.8 引它列四臂的对象数/边数",
    "sha256": "`meta.yaml` 字段名（`variants[].sha256`），§23.8 用它证明「缺的是文件而非校验依据」",
    "skills_e2e": "测试目标文件名（`crates/agent-core/tests/skills_e2e.rs`），非用例名",
    # 这条 lint 名经核为真：`cargo::unused_workspace_dependencies` 在本机 cargo 1.100 默认 warn，
    # 28 份告警归档里都有 `set to `warn` by default` 的 note 行（§23.4 D-365 依赖它的存在）。
    "unused_workspace_dependencies": "cargo lint 名，非用例",
    # ---- 以下 5 条由 §23.8 末「决策② 落地」/ §23.10 / §23.11 的终稿引入，同样逐条证真 ----
    "f278bc8549": "commit 号全写（§23.9 第 2 行与 §23.11 第 1 条引用的是「它在当前对象库不可解析」这件事本体）",
    "finally": "Python 关键字，§23.10 PD-129 用它指认「只在收尾统一还原」这个错误写法",
    "py_compile": "Python 标准库模块名（`.qoder-tmp/verify-ext.py` 用它做语法门），非用例",
    "uncommitted": "`gen-hprof-golden.py:513` 的局部变量名（本轮新增），§23.8 引它说明逐臂清单的来源",
    "variants": "`meta.yaml` 的顶层键名（`variants[]`），§23.8 D-372 用它证明 verify.sh 从不遍历（全文命中 0 次）",
    # ---- 以下 1 条由 §23.13 D-373 的「弱锚边界」引入 ----
    # 它不是符号名也不是用例名：P7 入口文档 `:323` 逐字引用的断言失败输出首词，
    # 而 §23.13 登记的正是「`anchor_of()` 把这个词当成锚点」这一缺陷本体。
    "assertion": "断言失败输出的首词（P7 文档 `:323` 逐字引文），§23.13 D-373 用它指认弱锚缺陷本体",
    # ---- 以下 7 条由 **D-382** 引入：候选正则扩到括号形态后新进来的，全是外部命令名/标准库方法名 ----
    "as_posix": "Python 标准库方法名（`pathlib.PurePath.as_posix`），仓内调用点 5 处（本文件同级 `p8-line-ref-audit.py` ×2、`p9-claim-count-audit.py` ×3），§23.13 D-378 的修法本体",
    "mktemp": "外部命令名（coreutils / BSD），`scripts/quality-gate.sh:836`、`scripts/baseline.sh:182`、`scripts/dev/p9-exit-gate.sh:169`；§23.13 D-380 说的正是它的 BSD/GNU 语义差",
    "nosuchsha": "故意不存在的命令名——§23.13 D-379 的反证用它替换 `shasum`，文档引用的是「它跑不起来」这件事本体（探针 `.qoder-tmp/d379-probe.sh` 未入库，见 §23.11 第 5 条）",
    "python": "解释器命令名，`pick_pybin` 候选之一（`scripts/dev/p9-exit-gate.sh:45`），本机最终选中的就是它",
    "python3": "解释器命令名（POSIX 惯例名），§23.13 D-376 登记的 Microsoft Store app execution alias 桩正是这个名字",
    "sha256sum": "外部命令名（coreutils），`scripts/dev/p9-exit-gate.sh:61` 探名的第二候选，本机命中它",
    "shasum": "外部命令名（perl 摘要工具），`scripts/quality-gate.sh:202`、`scripts/verify-increment.sh:50` 的 `src_digest` 只认它——D-376 的缺席即发生在这里",
    # ---- 以下 14 条由 §23.14（真实生产数据能力验证）引入，逐条核过仓内声明位置 ----
    # 这一批几乎全不是 `fn`：结构体字段、局部变量、SQLite 表/列名、标准库方法。
    # 判据件的定义面只收 `fn`/`def`/shell 函数头，所以对「字段」这一整类引用天然失明——
    # 与 **D-382**（候选面只认裸标识符）是同一枚硬币的两面。此处逐条给身份而**不放宽 DEF**，
    # 因为放宽到「任意 `name:`」会把真正的假引证也一并放过。
    "class_idx": "结构体字段名（`crates/report/src/model/memory.rs:17` 的 `ClassHistogramSummary.class_idx`、`crates/analysis-memory/src/graph.rs` 的 `Node.class_idx`），§23.14 D-386 引用的正是这个字段被硬写为 0 这件事",
    "cls_super": "仓外探针 `.qoder-tmp/hprof-refs.py` 的字典键（按 **D-301** 口径探针不入仓，故树内查无此人），§23.14 引它说明类继承关系的对照取数方式",
    # 这一条是**判据件自身的覆盖面缺口**，不是假引证：它在仓内是真定义，只是 `DEF` 不认 `const fn`
    # 形态（`DEF` 只允许 `pub` / `pub(...)` / `unsafe` 三种前缀后紧跟 `fn`）。
    # 同区间还有 `async fn` / `extern "…" fn` 两种形态同样收不进来，故登记为 **D-391** 待裁，
    # 不在此处放宽——放宽规则要连带给出「漏收面有多大」的量化，否则「靠树过」与「靠豁免过」不可分（PD-99）。
    "dangling_edges": "真定义，非字段：`crates/analysis-memory/src/dominator.rs:277` 的 `pub const fn dangling_edges(&self) -> u64`（同名字段在 `:72`）。判据件 `DEF` 不认 `const fn` 前缀所以收不到它 ⇒ 见 **D-391**",
    "dropped_objects": "结构体字段名（`crates/parser-hprof/src/index.rs:262` 的 `HprofIndex.dropped_objects`，doc 注释逐字「被预算裁掉的对象条目数」），§23.14 D-387 用它证明跨遍重复记账",
    "dropped_strings": "结构体字段名（`crates/parser-hprof/src/index.rs:260`，逐字「被预算裁掉的字符串条目数」），§23.14 D-386 引它说明类名解析断链的一环",
    "filter": "Rust 标准库迭代器方法名（`Iterator::filter`），§23.14 引的是 `crates/analysis-memory/src/leak.rs:217` 的 `filter(|e| e.class_idx != u32::MAX)` 这一句",
    "index_exhausted": "结构体字段名（`crates/parser-hprof/src/index.rs:264`，逐字「索引是否已因预算耗尽而停止插入第二级」），§23.14 D-387/D-388 的短路条件本体",
    "instance_count": "结构体字段名（`crates/report/src/model/memory.rs:18` 的 `ClassHistogramSummary.instance_count`），§23.14 D-386 用它做 3397149 == instance_dumps 的对账",
    "objects_observed": "结构体字段名（`crates/parser-hprof/src/index.rs:266`，逐字「观察到的对象声明总数（含被裁掉的，用于记录数对账）」）——该注释正是 §23.14 D-387 判定「丢弃数 > 观测数」为违反不变量的文档依据",
    "parse_task": "SQLite 表名（`workspace.db`，76 张表之一），§23.14 D-387 的反证读的是它的 `status` / `records_total` / `started_at` 三列",
    "records_total": "SQLite 列名（`parse_task.records_total`）与 JSON 字段名，§23.14 D-387 引的逐字读数 4540890 来自它",
    "resolved_edges": "结构体字段名（`crates/parser-hprof/src/stream.rs:213`），§23.14 D-388 用它与 `dangling_edges` 双双为 0 证明边统计被短路",
    "retained_sum": "结构体字段名（`crates/report/src/model/memory.rs:20` 的 `ClassHistogramSummary.retained_sum`；累加点在 `crates/analysis-memory/src/hotspot.rs:114-116`），§23.14 D-384 说的就是它按支配子树重复计数",
    "total_heap": "局部变量名（`crates/analysis-memory/src/leak.rs:134`），§23.14 D-385 引它证明百分比的分子分母量纲不一致",
    # ---- 以下 6 条由 §23.15（**D-391**，判据件定义面漏收）引入 ----
    # 前两条是 Rust 关键字，出现在「`DEF` 的前缀交替只允许 pub / pub(...) / unsafe」这句
    # 对本件自身正则的描述里；后四条是配套报告**自己造出又自己撤回**的假名本体，
    # 与 `malformed_skill_metadata_risk_label_is_rejected` 同例——缺陷本体必须继续可见。
    "unsafe": "Rust 关键字，§23.15 引的是本件 `DEF` 前缀交替里的三种合法前缀之一",
    "extern": "Rust 关键字（`extern \"…\" fn` 形态），§23.15 用它说明 `DEF` 漏收的第二种 fn 前缀",
    "lettucef": "配套报告 §3 登记的**作者自造假池名**（逐字不在 jpa.exe 输出里，实名 `lettuce-nioEventLoop`）——引用的是「它曾出现在初稿」这件事本体",
    "pool_kind": "同上，**不存在的字段名**（该键在四份 JSON 里根本不存在）",
    "top_locks": "同上，**不存在的字段名**（真实路径是 `data.contention.hotspots`），配套报告 §3.6 开头已登记",
    "hotspot_count": "同上，**不存在的字段名**（真实读数 20 条，初稿误写为空榜）",
    # ---- 以下 14 条由 §23.16（**D-392** ~ **D-397**）引入 ----
    # 与 §23.15 同一形态：全是结构体字段名 / 形参名 / 模块名 / git 短哈希，
    # `DEF` 只认 `fn` 所以整批落进嫌疑。本节同样**不改判据**（D-391 仍待裁），只逐条写清它是什么。
    "a476b88": "本轮基线的 **git commit 短哈希**（`test: P9 Windows x86_64 真机首轮验证与跨平台缺陷修复`），既非用例名也非标识符",
    "class_loader_key": "结构体字段名（`crates/parser-core/src/ir.rs:608` 的 `pub class_loader_key: u64`；domain 侧同名可选字段在 `crates/domain/src/memory.rs:1075`），§23.16 D-394 用它说明「仅旁证命中」被单独计成 `id_only_hits`",
    "graph_verdict": "`decide_exit_code` 的形参名（`crates/application/src/memory_service.rs:806`），§23.16 D-397 说的就是旧实现只看了它和 `confidence_limit` 两个入参",
    "id_only_hits": "结构体字段名（`crates/application/src/memory_service.rs:414`，`LoaderClassifier` 的统计项），装「只靠 CLASS_DUMP 的 loader id 旁证命中」的实例数",
    "issue_details": "结构体字段名（`crates/report/src/model/memory.rs:171` 的 `pub issue_details: Vec<ParseIssueSummary>`），§23.16 D-395 新增——改前回执里根本没有这个键",
    "leak_candidates": "结构体字段名（`crates/report/src/model/memory.rs:145`），§23.16 用它做「13 条 H1 候选改前改后逐字节相同」的对账",
    "load_classes": "结构体字段名（`crates/report/src/model/memory.rs:179`），§23.16 D-395 的 LOAD_CLASS 计数落点，实测 45 787",
    "loaded_classes": "结构体字段名（`crates/analysis-memory/src/hotspot.rs:82` 的 `ClassLoaderRetained.loaded_classes`，报告侧同名字段在 `crates/report/src/model/memory.rs:85`），§23.16 D-394 用它证明多层 loader 的累加已穿透",
    "max_record_size": "结构体字段名（`crates/parser-core/src/options.rs:30`），§23.16 D-392 说的「调小它之后体检走位从文件中间读起」调的就是它",
    "memory_service": "模块名（`crates/application/src/lib.rs:37` 的 `pub mod memory_service;`），§23.16 用它标注 D-393 / D-394 / D-397 三处的落点文件",
    "other_heap_records": "结构体字段名（`crates/report/src/model/memory.rs:183`），§23.16 D-395 八项等式的最后一项，实测 0",
    "retained_by_idom": "结构体字段名（`crates/analysis-memory/src/hotspot.rs:54`，报告侧在 `crates/report/src/model/memory.rs:31`），§23.16 的分轮边界就是被它卡住的：`leak.rs` 引用它而它声明在第一条 commit 里",
    "unmodeled_heap_records": "结构体字段名（`crates/report/src/model/memory.rs:181`），§23.16 D-395 八项等式的第七项，实测 0",
    "vertex": "结构体字段名（`crates/analysis-memory/src/dominator.rs:66` 的 `vertex: Vec<u32>`），`dfs_order()` 返回的就是它——§23.16 D-394 的「逆 dfs 序即拓扑序」落在这条切片上",
    # ---- 以下 17 条由 §24（P10 内存链规模基线）引入，全不是 `fn` ----
    # 这一批的身份只有三类：`memory-scale.csv` 的**列名**、列的**取值**、以及
    # parser/graph 层的**字段名与边类型名**。本件的定义面只收 `fn`/`def`/shell 函数头，
    # 对数据 schema 这一整类引用天然失明（同 **D-382**）⇒ 逐条给身份而不放宽 DEF，
    # 否则真正的假引证也会被一并放过。
    "analyze_e2e": "CSV 的 `caliber` / `stage` 取值（产品端到端对照行），写入点 `crates/application/tests/memory_scale_baseline.rs` 的 measured(…, \"analyze_e2e\", …)，非用例名",
    "budget_ms": "CSV 列名（本表**故意没有**的那一列，口径见 `docs/reports/baseline/README.md` §9.1 第 ⑥ 条）；它被引用的是「不存在」这件事",
    "caliber": "CSV 列名（口径轴：`build` / `build_compact` / `parse_memory` / `parse_stream` / `analyze_e2e` / `synth_probe`），非用例名",
    "class_link": "四分解边类型名（`crates/analysis-memory/src/graph.rs:21` 的注释与 `parser-hprof` 的 `EdgeCounts`），§24.2 D-401 用它解释 census 边数与本层的 2 541 差额",
    "dominator_build": "CSV 的 `stage` 取值（支配树构建段），非用例名",
    "equivalence": "CSV `note` 列内的字段名（并行探针的等价性标记，本轮改为 PASS / NODES-ONLY / FAIL 三值），§24.3 PD-135 登记的缺陷本体就是它",
    "graph_build": "CSV 的 `stage` 取值（建图段），非用例名",
    "instance_field": "四分解边类型名（同 `class_link`，另见 `crates/domain/src/memory.rs:1220`），§24.2 D-407 用它证明本层边集是 census 边集的子集",
    "live_delta_bytes": "CSV 列名（计数分配器口径的活量增量），§24.4 第 2 件用它的两轮逐字节相同做「内存可绝对对账」的论证",
    "obj_to_idx": "私有结构体字段名（`crates/analysis-memory/src/graph.rs:146` 的 `obj_to_idx: HashMap<u64, u32>`），非用例名；D-406 的「跨片边」丢弃成因就是它只在片内可见",
    "parse_pass2": "CSV 的 `stage` 取值（派生行：`parse_total − parse_pass1`），不参与求和（§24.2 D-404）",
    "parse_stream": "CSV 的 `caliber` 取值（单遍差分臂），非用例名",
    "parse_total": "CSV 的 `stage` 取值（两遍解析总成本），§24.4 第 1 件的真件侧第一成本项",
    "paths_to_root_group": "CSV 的 `stage` 取值；对应的真函数是 `crates/analysis-memory/src/paths.rs` 的 `to_root_group_paths`（已进入定义面命中集），本名只是行标签",
    "static_field": "四分解边类型名（同 `class_link`，另见 `crates/parser-core/src/ir.rs:632`），§24.2 D-401 追加事实引用它",
    "unreachable": "CSV `note` 列内的字段名与 `facts.tsv` 的列名（不可达对象数），§24.2 D-407 说的是它不可等式对账",
    "workers": "CSV 列名（并行分片探针的 K 值），PD-134 里「表 5 键缺 workers」引用的就是它",
    # ---- 以下 7 条由 §24.6（守护验证实测）、**D-409**、**PD-136** 与 **PD-137** 引入 ----
    # 这一批连「数据 schema」都不是：测试目标文件名、cargo 输出里的固定词、
    # CSV 列取值、Python 标准库方法名、Rust 关键字。它们被引用的是「某个命令给出了
    # 某个数」或「改了这一处可见性编译就退」这件事，而不是任何仓内 `fn`。
    "memory_scale_baseline": "测试目标文件名（`crates/application/tests/memory_scale_baseline.rs`，本轮新建），非用例名",
    "resource_budget": "测试目标文件名（本轮新建的 `crates/analysis-memory/tests/resource_budget.rs`；同名件在 `crates/analysis-cpu/tests/` 早已存在，是本轮骨架的照抄来源），非用例名",
    "ignored": "cargo `test result:` 行的固定列名（本轮 §24.6 引的是 14 / 3 / 2 三个计数），另与 Rust 属性 `#[ignore]` 同名，两者都不是用例名",
    "splitlines": "Python 标准库方法名（`str.splitlines`），**PD-136** 用它作为行数的真值取法",
    "synth_probe": "CSV 的 `caliber` 取值（并行分片探针行），PD-134 里「被当成阶段分解」引用的就是它，非用例名",
    # 这条是 Rust 关键字，只出现在 **D-409** 的反证描述里（「把 `pub struct LoaderStats`
    # 改回 `struct` 后 `cargo check` 退 101」）——引用的是可见性变更这件事本体。
    "struct": "Rust 关键字，§24.2 **D-409** 的反证句「把 `pub struct LoaderStats` 改回 `struct`」引用的是可见性变更本体，非用例名",
    # **PD-137** 描述的「判据件入口固定输出流编码」引用的是 Python 标准库方法本身。
    "reconfigure": "Python 标准库方法名（`io.TextIOWrapper.reconfigure`），§24.3 **PD-137** 里判据件入口固定 stdout/stderr 编码用的就是它，非用例名",
    # ---- 以下 5 条由 §24.3 **PD-138** 引入：`announce_knobs` 的输出字段名 ----
    # 它们不是仓内符号也不是 CSV 列，而是两侧测量件开口自报落点时的 `println!` 键名
    # （定义在 `resource_budget.rs` / `memory_scale_baseline.rs` 的 `fn announce_knobs`）。
    # 文档引它们是为了说「下一轮起日志里能看到落点」这件事本体。
    "csv_name": "`announce_knobs` 的输出字段名（基线 CSV 的目标文件名），§24.3 **PD-138** 的处置本体",
    "csv_env_overridden": "同上输出字段名（`JPA_MEM_SCALE_CSV` 是否被显式指定），**PD-138** 要暴露的就是它",
    "big_tier": "同上输出字段名（`JPA_SCALE_TIER=big` 的解析结果），非仓内符号",
    "hprof_set": "application 侧 `announce_knobs` 的输出字段名（`JPA_SCALE_HPROF` 只报布尔、绝不回显路径），**PD-138** 的敏感纪律",
    "ram_bytes_set": "application 侧 `announce_knobs` 的输出字段名（`JPA_MACHINE_RAM_BYTES` 只报布尔），非仓内符号",
    # ---- 以下 1 条由 §24.2 **D-410** 引入：CSV 的 `stage` 取值 ----
    "retained_seed": "CSV `stage` 列取值（合成阶梯第三段，`resource_budget.rs` 的逆 dfs 序累加），"
                     "**D-410** 的表 2-bis 发现清单里引它，非仓内 `fn`",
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

    rs_defined = set()
    files = 0
    skipped = []
    for base in SEARCH_ROOTS:
        root = ROOT / base
        if not root.exists():
            continue
        for path in root.rglob("*.rs"):
            if is_build_artifact(path):
                skipped.append(str(path.relative_to(ROOT)))
                continue
            files += 1
            rs_defined.update(DEF.findall(path.read_text(encoding="utf-8", errors="replace")))

    # 门禁件与夹具脚本侧的定义面：`*.py` 的 `def`、`*.sh` 的函数头（**D-382**）。
    script_defined = set()
    n_scripts = 0
    for base in SCRIPT_ROOTS:
        root = ROOT / base
        if not root.exists():
            continue
        for path in sorted(root.rglob("*")):
            if path.suffix == ".py":
                pat = PY_DEF
            elif path.suffix == ".sh":
                pat = SH_DEF
            else:
                continue
            n_scripts += 1
            script_defined.update(pat.findall(path.read_text(encoding="utf-8", errors="replace")))

    defined = rs_defined | script_defined
    # 回归哨兵：`is_build_artifact` 若被改回「按目录名一刀切」，源码目录就会重新进到这个列表里，
    # 而本件会静默变绿（漏检的是判据自己）。这里把它抬成硬断言，宁可崩也不假绿。
    inside_src = [p for p in skipped if "src" in pathlib.Path(p).parts]
    hits = [n for n in cited if n in defined]
    suspects = [n for n in cited if n not in defined and n not in EXPLAINED]
    print("审计 {0} 之「{1}」之后：候选标识符 {2} 个 / 树内 *.rs {3} 个 / 命中定义 {4} 个".format(
        doc, mark, len(cited), files, len(hits)))
    # 两侧规模都要打印（**PD-99**）：脚本面扩容是这次放宽里唯一让判据**变松**的动作，
    # 不亮出它贡献了多少个名字，下一次就没人能分辨「靠树过」与「靠豁免过」。
    print("定义面：*.rs 的 fn {0} 个 / 门禁件 {1} 份（*.py 的 def + *.sh 的函数头）另给 {2} 个".format(
        len(rs_defined), n_scripts, len(script_defined - rs_defined)))
    print("按构建产物跳过的 *.rs {0} 个，其中落在 src/ 下的 {1} 个（必须为 0）".format(
        len(skipped), len(inside_src)))
    if inside_src:
        print("[自指异常] 判据把源码目录当成构建产物跳过了：{0}".format(", ".join(sorted(inside_src)[:10])))
        return 1
    print("未解释嫌疑 {0} 个".format(len(suspects)))
    for name in suspects:
        print("  嫌疑：{0}".format(name))
    if suspects:
        print("处置：改文档为仓内实名，或（确属合法引用时）在 EXPLAINED 里写明它是什么")
        return 1
    print("CASE-NAME-AUDIT PASS（{0} 个具名引用全部回得到树内定义，或已逐条解释）".format(len(cited)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
