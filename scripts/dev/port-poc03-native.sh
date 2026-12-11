#!/usr/bin/env bash
# WP-P3-003 一次性搬迁脚本：把 POC-03 已验证的解码器模块搬进 crates/parser-jfr/src/native/。
# 只做 `crate::` → `super::` 的路径改写（模块内部互引全部变成兄弟模块），
# 其余内容逐字不变——搬迁的正当性与行数守恒在清单 §5.4 登记。
set -eu
export LC_ALL=C
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SRC="$ROOT/poc/poc-03-jfr/src"
DST="$ROOT/crates/parser-jfr/src/native"
mkdir -p "$DST"
for f in reader value metadata pools strings timestamp fields event decode header; do
  sed 's/crate::/super::/g' "$SRC/$f.rs" >"$DST/$f.rs"
  echo "$f.rs -> native/$f.rs ($(wc -l <"$DST/$f.rs" | tr -d ' ') 行)"
done
