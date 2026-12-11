#!/usr/bin/env bash
# 离线升级包组装（WP-P9-012 / 计划 §Stage 8d / JPA-07-010 §12.4 八项）。
#
# # 八项在本脚本里的落点
#
# | §12.4 项 | 落点 | 由谁保证 |
# | --- | --- | --- |
# | 1 主程序 | `bin/jpa` + `bin/jpa-desktop` | 从 `target/$PROFILE` 拷入 |
# | 2 必要 Native Component | `lib/libjpa_agent_jvmti.dylib` | 同上（attach 路径的制品） |
# | 3 版本 Manifest | `manifest.json` 的 `versions` | 由**包内 CLI 自己**报出（C5） |
# | 4 文件哈希 | `manifest.json` 的 `files[].sha256` + `SHA256SUMS` | `jpa release pack` 逐文件算 |
# | 5 签名 | `manifest.json` 的 `signature` | 恒为 `UNSUPPORTED` + 原因 + 补偿控制（**C9**） |
# | 6 Migration | `migrations/V2-to-V3.md` + `migration` 段 | 数字取 `jpa_storage` 的常量 |
# | 7 升级说明 | `docs/UPGRADE.md` | 仓库内正文，不是占位 |
# | 8 回滚说明 | `docs/ROLLBACK.md` | 同上 |
#
# # 三个关键设计
#
# 1. **清单是程序产的，不是脚本拼的**：`jpa release pack` 会扫描目录、按角色归类、逐文件
#    流式算 SHA-256，版本九类与迁移轴分别取自入口出口与迁移代码。用 shell 拼 JSON 的话，
#    第三、六项就成了「人抄的数」，正是 C5 禁止的形态。
# 2. **未归类的文件会拒包**：包里多一个没规则的文件（临时产物、`.DS_Store`）时报错退出，
#    而不是默默略过——清单看不到的载荷就是发布风险。
# 3. **用 `shasum -c` 交叉验一次**：这是拿独立实现复核我们自己的流式摘要，两边不一致就
#    说明我们的「文件哈希」项是假的。这比只跑自家 verify 强。
#
# # 用法
#
#   scripts/release/make-offline-package.sh
#   scripts/release/make-offline-package.sh --dist DIR --profile release --from-version 0.5.0
#
# 退出码：0 = 包产出且 `release verify` 与 `shasum -c` 双双通过；1 = 任一步红。

set -uo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)
DIST="$ROOT/dist"
PROFILE=release
# 一次**发布决策**（本轮 C5：单跳 0.5.0 → 2.0.0），不是代码事实，所以由调用方给；
# 缺省值与入口文档一致，改动它必须同步改 §19 的偏差登记。
FROM_VERSION=0.5.0

while [ $# -gt 0 ]; do
    case "$1" in
        --dist) DIST=${2:-}; shift 2 ;;
        --profile) PROFILE=${2:-}; shift 2 ;;
        --from-version) FROM_VERSION=${2:-}; shift 2 ;;
        --help | -h)
            sed -n '1,36p' "$0" | grep -E '^#( |$)' | cut -c3-
            exit 0
            ;;
        *)
            printf '未知参数：%s（可用：--dist DIR / --profile P / --from-version V）\n' "$1" >&2
            exit 2
            ;;
    esac
done

BIN="$ROOT/target/$PROFILE"
RED=0
say() { printf '%s\n' "$*"; }
fail() { RED=1; printf '  [FAIL] %s\n' "$*"; }

say "== 0. 制品与正文就位"
for artifact in "$BIN/jpa" "$BIN/jpa-desktop" "$BIN/libjpa_agent_jvmti.dylib"; do
    [ -f "$artifact" ] || fail "缺制品：${artifact}（先跑 scripts/release/make-app-bundle.sh）"
done
for guide in UPGRADE.md ROLLBACK.md MIGRATION-V2-to-V3.md; do
    [ -f "$ROOT/docs/release/$guide" ] || fail "缺正文：docs/release/$guide"
done
[ "$RED" -eq 0 ] || exit 1

VERSION=$("$BIN/jpa" --json --quiet --ephemeral --data-dir "$(mktemp -d)" version \
    | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"]["product_version"])')
TARGET=$("$BIN/jpa" --json --quiet --ephemeral --data-dir "$(mktemp -d)" version \
    | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"]["target"])')
PKG="$DIST/offline/jpa-$VERSION-$TARGET"
say "  版本 $VERSION / triple $TARGET"
say "  包根 $PKG"

say "== 1. 摆布局"
rm -rf "$PKG"
mkdir -p "$PKG/bin" "$PKG/lib" "$PKG/migrations" "$PKG/docs" "$PKG/skills"
cp "$BIN/jpa" "$PKG/bin/jpa"
cp "$BIN/jpa-desktop" "$PKG/bin/jpa-desktop"
# 名字不靠大小写区分：本机 APFS 大小写不敏感，`bin/jpa` 与 `bin/JPA` 是同一个文件
# （这条已在 upgrade.rs 的打包用例里踩过并钉住）。
cp "$BIN/libjpa_agent_jvmti.dylib" "$PKG/lib/libjpa_agent_jvmti.dylib"
cp "$ROOT/docs/release/MIGRATION-V2-to-V3.md" "$PKG/migrations/V2-to-V3.md"
cp "$ROOT/docs/release/UPGRADE.md" "$PKG/docs/UPGRADE.md"
cp "$ROOT/docs/release/ROLLBACK.md" "$PKG/docs/ROLLBACK.md"
# Skill 随包交付（§10.5 可独立升级 → 必须在包里，且必须同清单可验）。
cp -R "$ROOT"/crates/agent-skill/skills/* "$PKG/skills/"
# `.DS_Store` 这类 Finder 产物、以及 `.gitkeep` 这类**仓库占位文件**会让打包拒收（未
# 归类）——这正是我们要的守护，但发布脚本不应当把环境包袱和 VCS 包袱带进判定，所以先清。
# 注意：Rust 侧不得因此放松——未归类就拒包的规则必须保持严格，否则另一个不清理的
# 打包路径就会静默少验一个载荷。
find "$PKG" \( -name '.DS_Store' -o -name '.gitkeep' \) -delete
# 清完占位后留下的空目录不该进包（它们在清单里只会以「什么都没有」的形式出现）。
find "$PKG" -type d -empty -delete
chmod +x "$PKG/bin/jpa" "$PKG/bin/jpa-desktop"

say "== 2. 生成清单（jpa release pack）"
if ! "$PKG/bin/jpa" --data-dir "$(mktemp -d)" --json --quiet release pack \
        --from-version "$FROM_VERSION" --source offline-medium "$PKG" > "$DIST/offline-pack.json"; then
    fail "release pack 非零退出（见 $DIST/offline-pack.json）"
    cat "$DIST/offline-pack.json"
    exit 1
fi
[ -f "$PKG/manifest.json" ] || { fail "pack 没有写出 manifest.json"; exit 1; }
[ -f "$PKG/SHA256SUMS" ] || { fail "pack 没有写出 SHA256SUMS"; exit 1; }
python3 - "$PKG/manifest.json" <<'PY'
import json, sys
m = json.load(open(sys.argv[1]))
sig = m["signature"]
print("  文件条目 %d 个" % len(m["files"]))
print("  签名面   %s（原因：%s）" % (sig["label"], sig["reason"][:28] + "…"))
print("  迁移轴   %s → %s，新增 %d 表" % (
    m["migration"]["from_schema_version"], m["migration"]["to_schema_version"],
    len(m["migration"]["new_tables"])))
print("  九类版本 database_schema_version = %s" % m["versions"]["database_schema_version"])
PY

say "== 3. 自校验（jpa release verify）"
if ! "$PKG/bin/jpa" --data-dir "$(mktemp -d)" --json --quiet release verify "$PKG" \
        > "$DIST/offline-verify.json"; then
    fail "release verify 判红（见 $DIST/offline-verify.json）"
    python3 -c 'import json;d=json.load(open("'"$DIST"'/offline-verify.json"));[print("   -",p) for p in d["data"]["problems"]]' 2>/dev/null \
        || cat "$DIST/offline-verify.json"
    exit 1
fi
say "  verify 通过：八项齐、逐文件摘要一致"

say "== 4. 八项覆盖表（jpa release checklist）"
"$PKG/bin/jpa" --data-dir "$(mktemp -d)" --quiet release checklist "$PKG" | sed 's/^/  /'

say "== 5. 用 shasum -c 独立复核清单"
# 这一步是拿第三方实现验我们自己的摘要：不一致就说明 §12.4 第四项是假的。
if ! (cd "$PKG" && shasum -a 256 -c SHA256SUMS >/dev/null); then
    fail "shasum -c 与 manifest 的摘要不一致（自家流式实现有缺陷）"
    (cd "$PKG" && shasum -a 256 -c SHA256SUMS 2>&1 | grep -v ': OK' | sed 's/^/   /')
    exit 1
fi
say "  shasum -a 256 -c：全部 OK"

PKG_SHA=$(shasum -a 256 "$PKG/manifest.json" | cut -d' ' -f1)
if [ "$RED" -ne 0 ]; then
    say "结论：离线升级包未通过"
    exit 1
fi
say "结论：$PKG"
say "      manifest sha256 = ${PKG_SHA}（发布记录请引用它，不要引用包内目录）"
