#!/usr/bin/env bash
# 目标平台矩阵干跑校验（WP-P9-011 / 计划 §Stage 8c / C8 裁定）。
#
# # 它解决什么
#
# JPA-07-010 §5.2 要求「每个构建目标必须定义 8 项」，§5.4 要求「仅仅成功编译不算跨
# 平台支持完成」，而本机只有 macOS arm64 + 一份 Xcode 工具链。这个脚本把「我们到底
# 支持到哪一步」变成**可执行**的判定，而不是发布说明里的一段话：
#
# 1. `scripts/release/target-matrix.tsv` 是矩阵的唯一数据源（07-007 §2.1 明确把
#    「系统最低版本 / Rust Target / 第三方工具版本」交给发布配置管理，所以这里是
#    权威落点，不在领域代码里硬编码）；
# 2. triple 必须真存在于 `rustc --print target-list`（防手写错一个字母就发布）；
# 3. 「std 是否在位」必须由 `rustup target list --installed` **当场算**，不许写在表里
#    ——写在表里就会随环境漂移（PD-98 同型纪律）；
# 4. 兼容层 cfg 审查：任何 src 侧平台专有 API 都必须有对照臂（本轮 D-343 的真缺陷
#    就是 `libc::geteuid` 裸调用，Windows 臂直接编译失败，而全仓测试在本机恒绿）；
# 5. 逐臂制品清单与缺口；缺臂一律显式 FAIL/UNSUPPORTED，禁止写「已兼容」（C8）；
# 6. `--check` 才真调 `cargo check --target`；默认干跑不动工具链。
#
# # 用法
#
#   scripts/release/build-matrix.sh              # 干跑：表自检 + cfg 审查 + 制品清单
#   scripts/release/build-matrix.sh --check      # 额外对 std 在位的臂真跑 cargo check
#   scripts/release/build-matrix.sh --out DIR    # 把原始输出落盘（门禁步用）
#
# 退出码：0 = 全绿；1 = 任一硬项红（表坏 / triple 不存在 / cfg 审查命中 / 文档漂移）。
# 「臂缺失」本身不是红——它是 R-84 登记过的环境限制，脚本把它打印成缺口清单即可；
# 真红的是「表与真环境不一致」和「兼容层没有对照臂」这两类可以当场拦住的东西。

set -uo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)
TSV="$SCRIPT_DIR/target-matrix.tsv"
DOC="$ROOT/docs/reports/JPA-P9-目标平台矩阵与跨平台缺口.md"
OUT_DIR=""
DO_CHECK=0

while [ $# -gt 0 ]; do
    case "$1" in
        --check) DO_CHECK=1; shift ;;
        --bless) BLESS=1; shift ;;
        --out) OUT_DIR=${2:-}; shift 2 ;;
        --help | -h)
            sed -n '1,40p' "$0" | grep -E '^#( |$)' | cut -c3-
            exit 0
            ;;
        *)
            printf '未知参数：%s（可用：--check / --bless / --out DIR）\n' "$1" >&2
            exit 2
            ;;
    esac
done

if [ -n "$OUT_DIR" ]; then
    mkdir -p "$OUT_DIR"
    exec 3>&1
    eval "exec 1> >(tee \"$OUT_DIR/build-matrix.log\" >&3)"
fi

RED=0
say() { printf '%s\n' "$*"; }
fail() {
    RED=1
    printf '  [FAIL] %s\n' "$*"
}

# ---------------------------------------------------------------------------
# 0. 数据源在位
# ---------------------------------------------------------------------------
say "== 0. 数据源 =="
if [ ! -f "$TSV" ]; then
    fail "矩阵数据源缺失：${TSV#$ROOT/}"
    say "BUILD-MATRIX=FAIL"
    exit 1
fi
say "  矩阵：${TSV#$ROOT/}（$(( $(wc -l <"$TSV") - 1 )) 个目标臂）"

# ---------------------------------------------------------------------------
# 1. 表自检：列数一致 + triple 真实存在
# ---------------------------------------------------------------------------
say "== 1. 表自检 =="
NCOL=$(head -1 "$TSV" | awk -F'\t' '{print NF}')
if [ "$NCOL" -ne 11 ]; then
    fail "表头应为 11 列（07-010 §5.2 的 8 项 + 平台/支持级/本机判定），实测 $NCOL"
fi
TARGETS=$(rustc --print target-list 2>/dev/null)
if [ -z "$TARGETS" ]; then
    fail "rustc --print target-list 取不到（工具链不可用），triple 校验无法进行"
fi
ARMS=()
while IFS= read -r line; do
    [ -z "$line" ] && continue
    cols=$(printf '%s' "$line" | awk -F'\t' '{print NF}')
    triple=$(printf '%s' "$line" | cut -f1)
    if [ "$cols" -ne "$NCOL" ]; then
        fail "行 $triple 有 $cols 列，与表头 $NCOL 不符"
    fi
    if [ -n "$TARGETS" ] && ! printf '%s\n' "$TARGETS" | grep -qx "$triple"; then
        fail "triple 不存在于当前 rustc：$triple"
    fi
    ARMS+=("$triple")
done < <(tail -n +2 "$TSV")
say "  triple 逐条对 rustc target-list 校验：${#ARMS[@]} 条"

# ---------------------------------------------------------------------------
# 2. std 在位性：必须现算，不信表里的文字
# ---------------------------------------------------------------------------
say "== 2. 本机可校验面（rustup 现算）=="
INSTALLED=$(rustup target list --installed 2>/dev/null || true)
if [ -z "$INSTALLED" ]; then
    say "  rustup 不可用 ⇒ 逐臂 check 面记为不可得（不影响表自检）"
fi
STD_ARMS=""
for triple in "${ARMS[@]}"; do
    if printf '%s\n' "$INSTALLED" | grep -qx "$triple"; then
        say "  $triple  std=在位"
        STD_ARMS="$STD_ARMS $triple"
    else
        say "  $triple  std=缺位（R-84：交叉工具链不可得，连 cargo check 都跑不了）"
    fi
done

# ---------------------------------------------------------------------------
# 3. 兼容层 cfg 审查（D-343 的可执行化）
# ---------------------------------------------------------------------------
say "== 3. 兼容层 cfg 审查 =="
python3 - "$ROOT" "${BLESS:-0}" <<'PY'
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1]) / "crates"
baseline_path = root.parent / "scripts" / "release" / "build-matrix.cfg-baseline"
bless = sys.argv[2] == "1"

# 两类平台专有面，严重性不同：
# · A 类（编译期）：只在一侧平台存在的符号 —— 没对照臂就是该臂的**编译失败**；
# · B 类（运行期）：POSIX 绝对路径 —— 能编译，但在别的平台上只能靠降级（早退 None /
#   先判存在），grep 无法证明降级正确，故采「基线钉住」：新出现的 B 类命中判红，
#   已枚举的必须仍在那儿（基线陈旧也判红，PD-107 同型纪律）。
CLASS_A = {
    "libc::": r"\blibc::",
    "std::os::unix": r"std::os::unix",
    "std::os::windows": r"std::os::windows",
}
CLASS_B = {
    "POSIX 绝对路径": r'Command::new\("/bin/|"/proc/|/usr/libexec/java_home|Command::new\("/bin/chmod\)',
}
# `#[cfg(...)]` 属性与 `cfg!(...)` 运行时判都算对照臂（后者不会编译掉代码，但确实拦住了
# 另一条平台上的执行路径）。
GUARD = re.compile(r"cfg[!(]\s*\(?\s*(unix|windows|target_os|target_family|target_arch|all\(|any\()")
# 测试模块的门可以写成 `#[cfg(test)]`，也可以写成 `#[cfg(all(test, unix))]`——后者同时
# 含 test 与平台条件，其下的 `/bin/sh` 只能在 unix 测试里跑，属于本机验证面而非跨平台
# 缺口，必须正确识别（本轮实测漏掉过 attach/jmx 两个 transport.rs 各 2 处）。
TEST_GATE = re.compile(r"#\[cfg\((all\(|any\()?[^\n]*\btest\b")


def hits_for(path, table):
    lines = path.read_text(encoding="utf-8").splitlines()
    test_at = next((i for i, ln in enumerate(lines) if TEST_GATE.search(ln)), len(lines))
    guards = [i for i, ln in enumerate(lines) if GUARD.search(ln)]
    out = []
    for name, pat in table.items():
        for i, ln in enumerate(lines):
            if not re.search(pat, ln) or i >= test_at:
                continue
            if ln.lstrip().startswith(("//!", "///", "//")):
                continue
            # 对照臂必须**就近**：只要求「同文件曾有任何一个 cfg」会被一个无关的早期
            # 守卫整体免检，那正是本类审查要拦的形态（本轮 D-343 的 `libc::geteuid`
            # 裸调用就是被同文件后面的守卫假豁免的例子）。A 类窗口取 24 行，因为
            # `kernel/src/procres.rs` 用 `#[cfg(unix)] { 长块 }` 写法，守卫到块内符号
            # 的距离实测达 17 行；B 类窗口收紧到 4 行，POSIX 路径的降级判据必须贴着写。
            # 这是 lint 强度的就近启发式，**不是块级作用域分析**——矩阵文档 §3 如实说明。
            window = 24 if table is CLASS_A else 4
            if not any(i - window <= g <= i + 6 for g in guards):
                out.append((name, i + 1))
    return out


hard_fail = 0
class_a = 0
soft = []
files = 0
for path in sorted(root.glob("*/src/**/*.rs")):
    if not path.read_text(encoding="utf-8").strip():
        continue
    files += 1
    rel = str(path.relative_to(root.parent))
    for name, at in hits_for(path, CLASS_A):
        hard_fail += 1
        class_a += 1
        print(f"  [FAIL] {rel}:{at} 引用 {name} 但没有就近的平台对照臂（该臂必然编译失败）")
    for name, at in hits_for(path, CLASS_B):
        # 键内分隔必须与基线文件一致（tab），否则写出来只有 2 列、读回来判红。
        soft.append(f"{rel}\t{name}")

counts = {}
for key in soft:
    counts[key] = counts.get(key, 0) + 1

if bless:
    body = "".join(f"{k}\t{v}\n" for k, v in sorted(counts.items()))
    baseline_path.write_text(
        "# build-matrix.sh 的 B 类（运行期平台专有路径）命中基线。\n"
        "# 格式：`相对路径<TAB>标记名<TAB>条数`。新增命中会判红；基线里的条目消失也判红。\n"
        "# 重算：scripts/release/build-matrix.sh --bless\n" + body,
        encoding="utf-8",
    )
    print(f"  已落基线：{baseline_path.name}（{len(counts)} 个文件位点）")
else:
    want = {}
    if baseline_path.exists():
        for ln in baseline_path.read_text(encoding="utf-8").splitlines():
            if ln.startswith("#") or not ln.strip():
                continue
            fields = ln.split("\t")
            if len(fields) < 3:
                print(f"  [FAIL] 基线行列数不足：{ln!r}")
                hard_fail += 1
                continue
            want[f"{fields[0]}\t{fields[1]}"] = int(fields[2])
    for key in sorted(set(want) | set(counts)):
        shown = key.replace("\t", " · ")
        if counts.get(key, 0) > want.get(key, 0):
            hard_fail += 1
            print(f"  [FAIL] {shown}：新增运行期平台专有命中 {counts.get(key, 0)} 处（基线 {want.get(key, 0)}）")
        elif counts.get(key, 0) < want.get(key, 0):
            hard_fail += 1
            print(f"  [FAIL] {shown}：基线记 {want[key]} 处，实测只剩 {counts.get(key, 0)} 处（基线陈旧，重跑 --bless）")
    if counts:
        print("  B 类已钉住（逐项已在矩阵文档 §3 登记理由）：" + ", ".join(sorted(k.replace('\t', ' · ') for k in counts)))
print(f"  扫描 src 侧文件 {files} 个；A 类未挡 {class_a} 处，B 类命中位点 {len(counts)} 个")
sys.exit(1 if hard_fail else 0)
PY
if [ $? -ne 0 ]; then
    RED=1
fi

# ---------------------------------------------------------------------------
# 4. 逐臂制品清单与缺口
# ---------------------------------------------------------------------------
say "== 4. 预期制品清单（每臂）=="
tail -n +2 "$TSV" | while IFS=$'\t' read -r a b c d e f g h i j k; do
    say "  ── ${a}（${b} / ${c}）"
    say "     系统下限：${d}"
    say "     工具链：${e} · ${f}"
    say "     原生依赖：${g}"
    say "     系统库：${h}"
    say "     制品：${i}"
    say "     签名：${j}"
    say "     本机：${k}"
done

say "== 5. 缺口汇总（不得改写成「已兼容」——C8）=="
say "  §5.4 交叉编译 5 条：第 1/2/3 条只对 std 在位的臂成立；第 4/5 条（制品能在目标平台运行 + 关键功能目标平台测试）全部 6 臂均不成立 ⇒ R-84"
say "  §5.5 真机验证 8 项（JVM 发现 / Attach / Native Profiler / JVMTI / 动态库加载 / Desktop 渲染 / 安装卸载 / 系统权限）：仅 aarch64-apple-darwin 一臂有证据 ⇒ R-84"
say "  §6.2 Windows 安装程序与 Linux AppImage/.deb/.rpm：本机不可产 ⇒ R-84"
say "  Developer ID 签名 + Notarization：无证书，判 Unsupported 而非「已兼容」⇒ R-85"

# ---------------------------------------------------------------------------
# 6. 文档一致性：矩阵文档必须与 TSV 同臂同数
# ---------------------------------------------------------------------------
say "== 6. 文档一致性 =="
if [ ! -f "$DOC" ]; then
    fail "矩阵文档缺失：${DOC#$ROOT/}"
else
    doc_rows=0
    for triple in "${ARMS[@]}"; do
        if grep -q "$triple" "$DOC"; then
            doc_rows=$((doc_rows + 1))
        else
            fail "矩阵文档未登记臂 $triple"
        fi
    done
    say "  ${#ARMS[@]} 个臂在 ${DOC##*/} 里逐一出现：$doc_rows"
fi

# ---------------------------------------------------------------------------
# 7. 可选：真跑 cargo check（只对 std 在位的臂）
# ---------------------------------------------------------------------------
if [ "$DO_CHECK" -eq 1 ]; then
    say "== 7. 逐臂 cargo check（真跑）=="
    LOG=$(mktemp -t jpa-matrix-check)
    trap 'rm -f "$LOG"' EXIT
    for triple in $STD_ARMS; do
        ok=0
        blocked=0
        blockers=""
        for crate_dir in "$ROOT"/crates/*/; do
            # 包名从 Cargo.toml 读而不是从目录名猜：“jpa-$(basename)”一旦与
            # [[package]].name 不同，cargo 会报 “package not found”，而那条失败会被
            # 当成“被原生依赖阻断”计数 —— 数字静默失真比脚本错更坏。
            name=$(awk -F'"' '/^name[[:space:]]*=/ {print $2; exit}' "$crate_dir/Cargo.toml")
            if [ -z "$name" ]; then
                fail "${crate_dir#$ROOT/} 读不到 [[package]].name"
                continue
            fi
            if cargo check --offline -q -p "$name" --target "$triple" >"$LOG" 2>&1; then
                ok=$((ok + 1))
            else
                blocked=$((blocked + 1))
                who=$(grep -oE 'custom build command for [^ ]+' "$LOG" | head -1 | awk '{print $NF}')
                [ -n "$who" ] && blockers="$blockers $who"
            fi
        done
        say "  ${triple}：check 通过 $ok / 被原生依赖阻断 $blocked"
        if [ -n "$blockers" ]; then
            say "    阻断源（去重）：$(printf '%s\n' $blockers | sort -u | tr '\n' ' ')"
        fi
    done
fi

say ""
if [ "$RED" -eq 0 ]; then
    say "BUILD-MATRIX=PASS（矩阵自洽 + cfg 审查无未挡命中；跨平台真机面按 R-84/R-85 判 CONDITIONAL）"
else
    say "BUILD-MATRIX=FAIL"
fi
exit "$RED"
