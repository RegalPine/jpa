#!/usr/bin/env bash
# .app bundle 组装（WP-P9-012 / 计划 §Stage 8d / 入口文档 **C9**）。
#
# # 它解决什么
#
# JPA-07-010 §6.1 要求 macOS 交付形态是 `.app` bundle，而 §6.2 要求的 Developer ID
# 签名 + Notarization 在本机不可得（无证书、无网络）。**C9** 的裁定是：产出无签名的
# `.app`，并把签名面显式写成 Unsupported，而不是跳过不做、也不是悄悄做个 ad-hoc 签名
# 冒充「已签名」。因此本脚本：
#
# 1. 只做组装，**不执行 `codesign`**（连 `-s -` 的 ad-hoc 也不手动加）。注意产物上仍会
#    出现 `Signature=adhoc`：那是 arm64 链接器的强制性签名，不是我们签的，也不是
#    Developer ID。手工签一个 ad-hoc 去冒充更高身份，才会让清单里的
#    `signature=UNSUPPORTED` 变成谎话（守护见 `crates/application/src/upgrade.rs`
#    的签名面用例与本脚本第 4 段的 `TeamIdentifier=` 反证）；
# 2. Info.plist 的四个数字全部来自**真出口**，不写字面量：
#    `CFBundleShortVersionString` / `CFBundleVersion` 取 `jpa version --json` 的
#    `data.product_version`（也就是 CARGO_PKG_VERSION），`LSMinimumSystemVersion`
#    取 `scripts/release/target-matrix.tsv` 里本机 triple 的 `sys_min` 列（07-007 §2.1
#    把系统下限交给发布配置管理，所以 TSV 是权威落点）；
# 3. Native 组件（`libjpa_agent_jvmti.dylib`）必须进 bundle——它是 §12.4 第二项，缺了它
#    attach 路径在打包产物里就是断的；注意制品名取自 **crate 名** `jpa-agent-jvmti` 的
#    下划线形式，不是目录名 `agent-jvmti`；
# 4. 组装完立刻做一次**真启动**验收：bundle 里的 CLI 用绝对 `--data-dir` 跑 `version`
#    与 `doctor`， rc 必须 0。§5.4「仅仅成功编译不算支持完成」在 bundle 层的同一形态。
#
# # 用法
#
#   scripts/release/make-app-bundle.sh                 # 组装到 dist/
#   scripts/release/make-app-bundle.sh --dist DIR      # 换输出目录
#   scripts/release/make-app-bundle.sh --skip-build    # 复用已有 target/release 制品
#   scripts/release/make-app-bundle.sh --no-verify     # 跳过真启动验收（仅调试用）
#
# 退出码：0 = bundle 组装且真启动验收通过；1 = 制品缺失 / plist 数字取不到 / 启动失败。

set -uo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)
TSV="$SCRIPT_DIR/target-matrix.tsv"
DIST="$ROOT/dist"
PROFILE=release
SKIP_BUILD=0
DO_VERIFY=1

while [ $# -gt 0 ]; do
    case "$1" in
        --dist) DIST=${2:-}; shift 2 ;;
        --profile) PROFILE=${2:-}; shift 2 ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --no-verify) DO_VERIFY=0; shift ;;
        --help | -h)
            sed -n '1,40p' "$0" | grep -E '^#( |$)' | cut -c3-
            exit 0
            ;;
        *)
            printf '未知参数：%s（可用：--dist DIR / --profile P / --skip-build / --no-verify）\n' "$1" >&2
            exit 2
            ;;
    esac
done

BIN="$ROOT/target/$PROFILE"
RED=0
say() { printf '%s\n' "$*"; }
fail() { RED=1; printf '  [FAIL] %s\n' "$*"; }

say "== 1. 制品就位（${PROFILE}）"
if [ "$SKIP_BUILD" -eq 0 ]; then
    # 三个都得建：CLI、Desktop、以及 §12.4 第二项要求的 cdylib。
    if ! (cd "$ROOT" && cargo build --offline --$PROFILE -p jpa-app-cli -p jpa-app-desktop -p jpa-agent-jvmti); then
        fail "cargo build --$PROFILE 失败"
        exit 1
    fi
fi
for artifact in "$BIN/jpa" "$BIN/jpa-desktop" "$BIN/libjpa_agent_jvmti.dylib"; do
    if [ ! -f "$artifact" ]; then
        fail "缺制品：${artifact}（先跑不带 --skip-build 的本脚本，或手工 cargo build --${PROFILE}）"
    fi
done
[ "$RED" -eq 0 ] || exit 1
# 可执行文件名是 **bin 名** `jpa-desktop`（package 名才是 `jpa-app-desktop`），
# cdylib 名是 crate 名下划线化的 `libjpa_agent_jvmti.dylib`——两者都不得凭直觉写。
say "  CLI     : $BIN/jpa"
say "  Desktop : $BIN/jpa-desktop"
say "  Native  : $BIN/libjpa_agent_jvmti.dylib"

say "== 2. 版本数字取自真出口"
# 用一个一次性数据目录，避免验收动作往用户的 ~/.jpa 里写东西。
PROBE_DIR=$(mktemp -d "${TMPDIR:-/tmp}/jpa-bundle-probe.XXXXXX")
trap 'rm -rf "$PROBE_DIR"' EXIT
VERSION_JSON=$("$BIN/jpa" --json --quiet --ephemeral --data-dir "$PROBE_DIR" version)
if [ -z "$VERSION_JSON" ]; then
    fail "jpa version --json 没有输出，无法填 Info.plist"
    exit 1
fi
PRODUCT_VERSION=$(printf '%s' "$VERSION_JSON" | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"]["product_version"])')
TARGET=$(printf '%s' "$VERSION_JSON" | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"]["target"])')
BUILD_ID=$(printf '%s' "$VERSION_JSON" | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"]["build_id"])')
if [ -z "$PRODUCT_VERSION" ] || [ "$PRODUCT_VERSION" = "None" ]; then
    fail "product_version 取不到：$VERSION_JSON"
    exit 1
fi
# 系统下限：TSV 里本机 triple 那一行的 sys_min（第 4 列）里的 `主.次`。
# 不用 `sed '.*\([0-9]*\.[0-9]*\).*'`：贪婪前缀会把 `macOS 11.0` 匹成 `1.0`
#（它从第一个 `1` 也能起匹配），写进 plist 就是一个假的下限；awk 的 match() 取**最左**
# 匹配，才是真正的 11.0。
SYS_MIN=$(awk -F '\t' -v t="$TARGET" '$1==t { if (match($4, /[0-9]+\.[0-9]+/)) print substr($4, RSTART, RLENGTH); exit }' "$TSV")
if [ -z "$SYS_MIN" ]; then
    fail "target-matrix.tsv 里没有 $TARGET 的 sys_min，或格式不含 x.y"
    exit 1
fi
say "  product_version = $PRODUCT_VERSION"
say "  target          = $TARGET"
say "  build_id        = $BUILD_ID"
say "  LSMinimumSystemVersion = ${SYS_MIN}（来自 TSV 的 sys_min 列）"

say "== 3. 组装 bundle"
APP="$DIST/JPA.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/lib" "$APP/Contents/Resources/docs" "$APP/Contents/Resources/migrations"
cp "$BIN/jpa" "$APP/Contents/MacOS/jpa"
cp "$BIN/jpa-desktop" "$APP/Contents/MacOS/jpa-desktop"
# GUI 主程序叫 `jpa-desktop` 而不是惯例的 `JPA`：本机 APFS 是**大小写不敏感**卷，
# `Contents/MacOS/JPA` 会把上一行刚拷进去的 CLI `jpa` 直接盖掉（六个条目变五个那个坑）。
# LaunchServices 只要求 CFBundleExecutable 指向 MacOS/ 下的真实文件，不要求它等于 bundle 名。
# CLI 一起放进去是为了让「bundle 自带命令行」这件事成立（07-010 §6.1 的便携形态）。
cp "$BIN/libjpa_agent_jvmti.dylib" "$APP/Contents/Resources/lib/libjpa_agent_jvmti.dylib"
for guide in UPGRADE.md ROLLBACK.md; do
    if [ ! -f "$ROOT/docs/release/$guide" ]; then
        fail "缺发布说明：docs/release/$guide"
    fi
    cp "$ROOT/docs/release/$guide" "$APP/Contents/Resources/docs/$guide"
done
if [ -f "$ROOT/docs/release/MIGRATION-V2-to-V3.md" ]; then
    cp "$ROOT/docs/release/MIGRATION-V2-to-V3.md" "$APP/Contents/Resources/migrations/V2-to-V3.md"
else
    fail "缺迁移说明：docs/release/MIGRATION-V2-to-V3.md（§12.4 第六项）"
fi
[ "$RED" -eq 0 ] || exit 1

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>JPA</string>
	<key>CFBundleDisplayName</key><string>JPA</string>
	<key>CFBundleIdentifier</key><string>dev.jpa.desktop</string>
	<key>CFBundleExecutable</key><string>jpa-desktop</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
	<key>CFBundleShortVersionString</key><string>$PRODUCT_VERSION</string>
	<key>CFBundleVersion</key><string>$PRODUCT_VERSION</string>
	<key>LSMinimumSystemVersion</key><string>$SYS_MIN</string>
	<key>JPA-Target</key><string>$TARGET</string>
	<key>JPA-Build-Id</key><string>$BUILD_ID</string>
	<key>JPA-Signature</key><string>UNSUPPORTED</string>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# 没有图标资源就不写 CFBundleIconFile：写一个指不到文件的关键字，比不写更容易被
# 读成「图标做好了只是没链接」。
say "  bundle: $APP"

say "== 4. plist 自检（key 必须真在，且数字与出口一致）"
for key in CFBundleExecutable CFBundleShortVersionString LSMinimumSystemVersion JPA-Signature; do
    got=$(plutil -extract "$key" raw "$APP/Contents/Info.plist" 2>/dev/null)
    if [ -z "$got" ]; then
        fail "Info.plist 缺 key ${key}（plutil 读不出）"
    else
        say "  $key = $got"
    fi
done
got=$(plutil -extract CFBundleShortVersionString raw "$APP/Contents/Info.plist" 2>/dev/null)
[ "$got" = "$PRODUCT_VERSION" ] || fail "plist 版本 $got ≠ 出口版本 $PRODUCT_VERSION"
got=$(plutil -extract JPA-Signature raw "$APP/Contents/Info.plist" 2>/dev/null)
[ "$got" = "UNSUPPORTED" ] || fail "签名面必须是 UNSUPPORTED，实得 $got"
got=$(plutil -extract CFBundleExecutable raw "$APP/Contents/Info.plist" 2>/dev/null)
# plist 指向的可执行必须真在卷里且可读——大小写不敏感卷上「写错一个字母」也能过
# `[ -f ]`，所以这里按 plist 声明的名字反查文件，而不是硬断一个名字。
if [ ! -x "$APP/Contents/MacOS/$got" ]; then
    fail "CFBundleExecutable=$got 在 Contents/MacOS/ 下不存在或不可执行"
fi
# 签名面反证。这里有两个坑，都是实跑撞上的：
# 1. 不能写「有 `Signature=` 就是带了签名」：Apple Silicon 的链接器会给每个可执行文件
#    写 `Signature=adhoc` + `flags=0x20002(adhoc,linker-signed)`，那是 arm64 的运行前提；
# 2. 不能写 `grep '^TeamIdentifier='` 就判为有身份：codesign 对**未**签名的 bundle 会
#    输出哨兵值 `TeamIdentifier=not set`——那是「没有」而不是「有」。
# 真开发者身份的信号是：`TeamIdentifier=` 取到一个非哨兵值，或存在 `Authority=` 行。
CS_OUT=$(codesign -dv "$APP" 2>&1)
SIG_LINE=$(printf '%s' "$CS_OUT" | sed -n 's/^Signature=//p')
TEAM=$(printf '%s' "$CS_OUT" | sed -n 's/^TeamIdentifier=//p')
case "$TEAM" in
    '' | 'not set')
        say "  开发者身份：${TEAM:-codesign 未报告该字段}（无证书，与 C9 一致）" ;;
    *)
        fail "bundle 带有开发者身份「${TEAM}」，与 C9 声明的 Unsupported（无证书）冲突" ;;
esac
if printf '%s' "$CS_OUT" | grep -q '^Authority='; then
    fail "bundle 有证书链（Authority=），与 C9 的 Unsupported 声明冲突"
fi
# 这两行是比 TeamIdentifier 更强的证据：真正的 Developer ID 签名会绑定 Info.plist 并
# 封存资源；「not bound / none」就直接证明了本 bundle 从未被签过。
printf '%s\n' "$CS_OUT" | grep -E '^(Info.plist|Sealed Resources)=' | sed 's/^/  签名面：/'
if ! printf '%s' "$CS_OUT" | grep -q '^Sealed Resources=none'; then
    fail "Sealed Resources 不是 none，说明 bundle 被真正签过或封存过，与本轮声明不符"
fi
# Gatekeeper 实测：C9 说「签名/公证面不可得」，最硬的证据是系统确实不放行。
# 被拒是**预期结果**，所以只记录不判红；真被判信任才是要报的意外。
SAY_SPCTL=$(spctl -a -vv -t exec "$APP" 2>&1 | head -2 | tr '\n' ' ')
if printf '%s' "$SAY_SPCTL" | grep -qi 'accepted'; then
    fail "Gatekeeper 竟然放行了无 Developer ID 的 bundle，与 C9 口径不符：$SAY_SPCTL"
else
    say "  spctl 实测：$(printf '%s' "$SAY_SPCTL" | cut -c1-72)"
fi

if [ "$DO_VERIFY" -eq 1 ]; then
    say "== 5. bundle 内 CLI 真启动"
    RUN_DIR=$(mktemp -d "${TMPDIR:-/tmp}/jpa-bundle-run.XXXXXX")
    if ! "$APP/Contents/MacOS/jpa" --data-dir "$RUN_DIR" --json --quiet version > "$RUN_DIR/version.json"; then
        fail "bundle 里的 jpa version 非零退出"
    fi
    if ! "$APP/Contents/MacOS/jpa" --data-dir "$RUN_DIR" doctor > /dev/null; then
        fail "bundle 里的 jpa doctor 非零退出（headless 启动未通过）"
    else
        say "  doctor 通过（数据目录 ${RUN_DIR}）"
    fi
    rm -rf "$RUN_DIR"
fi

if [ "$RED" -ne 0 ]; then
    say "结论：.app 组装未通过"
    exit 1
fi
say "结论：$APP 组装并通过真启动验收"
say "      签名面：${SIG_LINE:-无签名头}——本脚本未执行 codesign，也未执行 notarize；"
say "      若显示 adhoc，那是 arm64 链接器的强制性签名，不是 Developer ID（发布记录请按此口径写）。"
