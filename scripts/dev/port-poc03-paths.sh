#!/usr/bin/env bash
# WP-P3-003 搬迁第二步：把 native/ 里指向 poc 模块名的路径改到产品侧。
#   pools.rs        → constant_pool.rs（JPA-09-003 §6.1 明列的文件名）
#   super::header::* → super::*        （chunk 头实现合并进 crate::chunk，native 不再自带一份）
set -eu
export LC_ALL=C
D="$(cd "$(dirname "$0")/../../crates/parser-jfr/src/native" && pwd)"
mv "$D/pools.rs" "$D/constant_pool.rs"
# header.rs 由 DeleteFile 工具删除（chunk 头实现的唯一权威改成 crate::chunk），
# 不在脚本里用 rm，避免误删不可逆。
for f in "$D"/*.rs; do
  sed -i '' \
    -e 's/super::pools/super::constant_pool/g' \
    -e 's|\[super::pools::|[super::constant_pool::|g' \
    -e 's|`super::pools`|`super::constant_pool`|g' \
    -e 's/super::header::ChunkIssueKind/ChunkIssueKind/g' \
    -e 's/super::header::ChunkHeader/ChunkHeader/g' \
    -e 's/super::header::ChunkIssue/ChunkIssue/g' \
    -e 's/^use super::header::{self, ChunkHeader, ChunkIssueKind};/use super::{ChunkHeader, ChunkIssue, ChunkIssueKind};/' \
    -e 's/^use super::header::{self, ChunkHeader, ChunkIssue, ChunkIssueKind};/use super::{ChunkHeader, ChunkIssue, ChunkIssueKind};/' \
    -e 's/^use super::header::ChunkHeader;/use super::ChunkHeader;/' \
    "$f"
done
echo "剩余 header:: 引用（应为 0）："
grep -rn "header::" "$D" || true
echo "constant_pool 引用："
grep -rn "constant_pool" "$D" | head
