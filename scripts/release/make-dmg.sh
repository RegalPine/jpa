#!/usr/bin/env bash
# .dmg 打包 + 挂载 + 卷内真启动实测（WP-P9-012 / 计划 §Stage 8d DoD）。
#
# # 为什么必须真挂载
#
# 计划 §Stage 8 对 WP-P9-012 的 DoD 原话是「dmg 可挂载、headless 启动」。写出一个
# `.dmg` 文件不等于它能用：UDZO 压缩参数写错、bundle 结构缺 `Contents/`、卷名里带
# shell 不吃的空格，都只在挂载那一刻暴露。所以本脚本走完
# `create → verify → attach → 在挂载点里真跑 → detach` 五步，任何一步红就退出码 1。
#
# headless 启动实测跑的是**挂载卷里**的那份 CLI（不是 target/release 的原件），用绝对
# `--data-dir` 指向卷外的一次性目录：卷是只读的，往卷内写数据目录本身就是要抓的错。
#
# # 签名
#
# 与 `make-app-bundle.sh` 同口径：不做 `codesign`、不做 notarize，产物是**无签名** dmg
# （入口文档 **C9** / **R-85**）。脚本最后用 `codesign -dv` 反证一次「确实没有签名」，
# 免得清单里的 `UNSUPPORTED` 与实际产物悄悄不一致。
#
# # 用法
#
#   scripts/release/make-dmg.sh                     # 从 dist/JPA.app 打到 dist/
#   scripts/release/make-dmg.sh --app PATH --dist DIR
#   scripts/release/make-dmg.sh --skip-mount        # 只打不挂（CI 无 hdiutil 时）
#
# 退出码：0 = 五步全过；1 = 任一步红（含挂载后启动失败）。

set -uo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)
DIST="$ROOT/dist"
APP="$DIST/JPA.app"
SKIP_MOUNT=0

while [ $# -gt 0 ]; do
    case "$1" in
        --app) APP=${2:-}; shift 2 ;;
        --dist) DIST=${2:-}; shift 2 ;;
        --skip-mount) SKIP_MOUNT=1; shift ;;
        --help | -h)
            sed -n '1,32p' "$0" | grep -E '^#( |$)' | cut -c3-
            exit 0
            ;;
        *)
            printf '未知参数：%s（可用：--app PATH / --dist DIR / --skip-mount）\n' "$1" >&2
            exit 2
            ;;
    esac
done

RED=0
say() { printf '%s\n' "$*"; }
fail() { RED=1; printf '  [FAIL] %s\n' "$*"; }
CLEANUP_MOUNT=""

cleanup() {
    if [ -n "$CLEANUP_MOUNT" ]; then
        hdiutil detach -quiet "$CLEANUP_MOUNT" 2>/dev/null || true
        rmdir "$CLEANUP_MOUNT" 2>/dev/null || true
    fi
}
trap cleanup EXIT

if [ ! -d "$APP" ]; then
    fail "找不到 bundle：${APP}（先跑 scripts/release/make-app-bundle.sh）"
    exit 1
fi
if ! command -v hdiutil >/dev/null 2>&1; then
    fail "本机没有 hdiutil，无法产出 dmg（这不是「已兼容」，是缺工具链）"
    exit 1
fi

# 卷名与产物名里的版本一律从 bundle 的 plist 取，不在脚本里写死——写死就会随 bump 漂移。
VERSION=$(plutil -extract CFBundleShortVersionString raw "$APP/Contents/Info.plist")
TARGET=$(plutil -extract JPA-Target raw "$APP/Contents/Info.plist")
if [ -z "$VERSION" ] || [ -z "$TARGET" ]; then
    fail "plist 里取不到版本 / target，bundle 不是 make-app-bundle.sh 产的：$APP"
    exit 1
fi
DMG="$DIST/jpa-$VERSION-$TARGET.dmg"
VOLNAME="JPA $VERSION"

say "== 1. 产出 dmg（UDZO，含 bundle 而非裸目录）"
rm -f "$DMG"
# -srcfolder 直接指向 .app，挂载后卷根就是 JPA.app，与用户手工拖到 /Applications 的
# 常规形态一致。卷名带空格是有意的：它同时是对「shell 引号有没有漏」的一次实测。
if ! hdiutil create -volname "$VOLNAME" -srcfolder "$APP" -ov -format UDZO "$DMG"; then
    fail "hdiutil create 失败"
    exit 1
fi
say "  ${DMG}（$(du -h "$DMG" | cut -f1 | tr -d ' ')）"

say "== 2. hdiutil verify（校验镜像自身）"
if ! hdiutil verify "$DMG" >/dev/null 2>&1; then
    fail "hdiutil verify 不通过：镜像写入即损坏"
    exit 1
fi
SHA=$(shasum -a 256 "$DMG" | cut -d' ' -f1)
say "  sha256 = $SHA"

if [ "$SKIP_MOUNT" -eq 1 ]; then
    say "== 3~5 已跳过（--skip-mount）：本轮 DoD 的「可挂载 + headless 启动」未实测"
    say "结论：只完成产出与校验两步，不得据此写「dmg 可用」"
    exit 1
fi

say "== 3. 挂载（只读、不进 Finder）"
MOUNT=$(mktemp -d "${TMPDIR:-/tmp}/jpa-dmg-mount.XXXXXX")
CLEANUP_MOUNT="$MOUNT"
if ! hdiutil attach -readonly -nobrowse -mountpoint "$MOUNT" "$DMG" >/dev/null; then
    fail "hdiutil attach 失败：dmg 不可挂载"
    exit 1
fi
if [ ! -d "$MOUNT/JPA.app/Contents/MacOS" ]; then
    fail "挂载后卷根里没有 JPA.app/Contents/MacOS，bundle 结构不对"
    ls -la "$MOUNT"
    exit 1
fi
say "  挂载点 $MOUNT"

say "== 4. 卷内 headless 启动实测"
RUN_DIR=$(mktemp -d "${TMPDIR:-/tmp}/jpa-dmg-run.XXXXXX")
MOUNTED_CLI="$MOUNT/JPA.app/Contents/MacOS/jpa"
if [ ! -x "$MOUNTED_CLI" ]; then
    fail "卷内 CLI 不可执行（挂载时丢了可执行位）：$MOUNTED_CLI"
else
    if ! "$MOUNTED_CLI" --data-dir "$RUN_DIR" --json --quiet version > "$RUN_DIR/version.json"; then
        fail "卷内 jpa version 非零退出"
    else
        got=$(python3 -c 'import json;print(json.load(open("'"$RUN_DIR"'/version.json"))["data"]["product_version"])' 2>/dev/null)
        if [ "$got" != "$VERSION" ]; then
            fail "卷内程序自报版本 $got ≠ plist 声明 $VERSION"
        else
            say "  version 出口自证：$got"
        fi
        # 九类版本对象必须在卷内产物里也齐（DoD 的「version 输出九版本对象」）。
        # 断言的是**九个 label 精确到位**，不只是一个数：len==9 可以被六个真项加三个
        # 凑数项满足，而 07-010 §4.3 要的是那九个具体的版本轴。
        labels=$(python3 -c 'import json;d=json.load(open("'"$RUN_DIR"'/version.json"))["data"];print(",".join(sorted(x["label"] for x in d["nine_versions"])))' 2>/dev/null)
        want=$(python3 -c 'print(",".join(sorted(["product","desktop","cli","core-engine","data-schema","database-schema","agent-skill","native-component","external-tool-compat"])))')
        if [ "$labels" != "$want" ]; then
            fail "卷内九类版本对象不齐：实得 ${labels}（应为 ${want}）"
        else
            say "  九类版本 label 齐备（database-schema 取自迁移代码：$(python3 -c 'import json;d=json.load(open("'"$RUN_DIR"'/version.json"))["data"];print([x["value"] for x in d["nine_versions"] if x["label"]=="database-schema"][0])')）"
        fi
    fi
    if ! "$MOUNTED_CLI" --data-dir "$RUN_DIR" doctor >/dev/null; then
        fail "卷内 jpa doctor 非零退出：headless 启动未通过"
    else
        say "  doctor 通过（数据目录在卷外：${RUN_DIR}）"
    fi
    # 卷是只读的：往卷内写必须失败。真失败了才说明我们没在「可写的假卷」上做验收。
    if touch "$MOUNT/JPA.app/Contents/MacOS/.probe" 2>/dev/null; then
        rm -f "$MOUNT/JPA.app/Contents/MacOS/.probe"
        fail "挂载卷竟然可写，本次验收的前提不成立"
    else
        say "  卷只读性确认（写探针被拒）"
    fi
fi
rm -rf "$RUN_DIR"

say "== 5. 卸载"
if ! hdiutil detach "$MOUNT" >/dev/null; then
    fail "hdiutil detach 失败：有进程仍在持有卷"
else
    CLEANUP_MOUNT=""
fi

# 与 make-app-bundle.sh 同口径，包括两个哨兵值陷阱：链接器写的 `Signature=adhoc` 不等于
# Developer ID；而 `TeamIdentifier=not set` 说的是「没有」，不匹配就判红是假阳性。
# 真与 C9 冲突的是非哨兵的 TeamIdentifier 或存在 `Authority=`。
DMG_CS=$(codesign -dv "$DMG" 2>&1)
DMG_SIG=$(printf '%s' "$DMG_CS" | sed -n 's/^Signature=//p')
DMG_TEAM=$(printf '%s' "$DMG_CS" | sed -n 's/^TeamIdentifier=//p')
case "$DMG_TEAM" in
    '' | 'not set')
        say "  开发者身份：${DMG_TEAM:-codesign 未报告该字段}（无证书，与 C9 一致）" ;;
    *)
        fail "dmg 带有开发者身份「${DMG_TEAM}」，与 C9 的 Unsupported 声明冲突" ;;
esac
if printf '%s' "$DMG_CS" | grep -q '^Authority='; then
    fail "dmg 有证书链（Authority=），与 C9 的 Unsupported 声明冲突"
fi

if [ "$RED" -ne 0 ]; then
    say "结论：dmg 验收未通过"
    exit 1
fi
say "结论：$DMG 可挂载、卷内 headless 启动通过"
say "      签名面：${DMG_SIG:-无签名头}——未做 Developer ID 签名、未 notarize（制品内部的 adhoc 是 arm64 链接器签名，不是发布者身份）"
say "      发布记录请写：sha256=$SHA target=$TARGET"
