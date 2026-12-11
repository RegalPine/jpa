//! 兼容门面的**内容**校验（WP-P3-003 / B-4f；计划 §5「`data-format` 回归门面职责」）。
//!
//! `architecture_guard.rs` 守的是依赖图：谁能声明谁。它守不出一件更要紧的事——
//! **门面里那组 chunk 头布局常量到底还是不是解析器实际使用的那一组**。
//! B-4a 把 chunk 头定为「唯一权威」，权威的意义在于别人不再自己抄一份偏移量；
//! 如果门面导出的 `OFF_*` 与解析器读字节用的偏移漂移了，报告与门禁脚本就会拿
//! 着错的偏移去核对真样本，而这条错误恰好只会出现在最需要它的地方（验收）。
//!
//! 因此本文件的判据是**同一份字节两种取法**：门面常量直读 vs 解析器解出的
//! [`ChunkHeader`] 字段。两者任一被改动都会在这里对不上。

use std::path::{Path, PathBuf};

use jpa_data_format::{
    scan_chunks, scan_chunks_recovering, ChunkHeader, ChunkIssueKind, FILE_MAGIC,
    FLAG_BYTE_POSITION, JFR_MAGIC, MASK_FINAL_CHUNK, OFF_CHUNK_SIZE, OFF_CONSTANT_POOL_POS,
    OFF_DURATION_NANOS, OFF_FILE_STATE, OFF_MAJOR, OFF_METADATA_POS, OFF_MINOR, OFF_START_NANOS,
    OFF_START_TICKS, OFF_TICKS_PER_SECOND, SUPPORTED_MAJOR, UPDATING_CHUNK_HEADER,
};

// 降级判定入口（`JfrParser` 内部用它决定要不要走 `jfr print --json` 兜底）。
use jpa_data_format::NativeOutcome;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn gd001() -> Vec<u8> {
    let path =
        repo_root().join("tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr");
    std::fs::read(&path).unwrap_or_else(|error| panic!("夹具 {} 读不出：{error}", path.display()))
}

/// 门面 re-export 的名字本身由上面的 import 列表兜住（漏一个则本文件编译失败），
/// 下面两个用例查的是这些名字说的还是不是同一件事。
#[test]
fn the_layout_constants_describe_one_consistent_header() {
    // 偏移量必须互不重叠且都在头长之内：这条与解析器无关，纯粹是常量表自己的
    // 一致性。B-4a 之前布局抄在注释里，改一个忘改另一个没人拦得住。
    let fields = [
        ("major", OFF_MAJOR, 2),
        ("minor", OFF_MINOR, 2),
        ("chunk_size", OFF_CHUNK_SIZE, 8),
        ("constant_pool_pos", OFF_CONSTANT_POOL_POS, 8),
        ("metadata_pos", OFF_METADATA_POS, 8),
        ("start_nanos", OFF_START_NANOS, 8),
        ("duration_nanos", OFF_DURATION_NANOS, 8),
        ("start_ticks", OFF_START_TICKS, 8),
        ("ticks_per_second", OFF_TICKS_PER_SECOND, 8),
        ("file_state", OFF_FILE_STATE, 1),
    ];
    for (name, offset, width) in fields {
        assert!(
            offset + width <= 68,
            "{name} 的窗口 [{offset}, {}) 超出 chunk 头 68 字节",
            offset + width
        );
    }
    // 大端定长字段两两不重叠（`file_state` 是 1 字节、`flag` 在 67，允许并列检查）
    let mut sorted = fields
        .iter()
        .map(|(_, offset, _)| *offset)
        .collect::<Vec<_>>();
    sorted.sort_unstable();
    for pair in sorted.windows(2) {
        assert_ne!(pair[0], pair[1], "两个字段共用同一起点 {:#x}", pair[0]);
    }
    assert_eq!(
        FLAG_BYTE_POSITION, 67,
        "标志位字节位置会进报告，挪动等于改契约"
    );
    assert_eq!(MASK_FINAL_CHUNK, 1 << 1);
    assert_eq!(UPDATING_CHUNK_HEADER, 255);
    assert_eq!(FILE_MAGIC, JFR_MAGIC, "文件魔数与 chunk 魔数分两份是错的");
    assert_eq!(&FILE_MAGIC, b"FLR\0");
    assert!(
        SUPPORTED_MAJOR.contains(&2),
        "GD-001 是 2.1，门面常量表却不再接受主版本 2"
    );
}

#[test]
fn the_exported_offsets_agree_with_what_the_parser_reads() {
    let bytes = gd001();
    assert_eq!(&bytes[..4], &FILE_MAGIC, "夹具开头不是 FLR\\0");
    let header = ChunkHeader::parse(&bytes, 0, 0).expect("GD-001 第一个 chunk 头必须可解");
    // 同一份字节两种取法：门面常量直读 vs 解析器字段。
    let u16_at = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
    let u64_at = |at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().expect("8 字节"));
    assert_eq!(
        header.major,
        u16_at(OFF_MAJOR),
        "major 的偏移与解析器不一致"
    );
    assert_eq!(
        header.minor,
        u16_at(OFF_MINOR),
        "minor 的偏移与解析器不一致"
    );
    assert_eq!(
        header.chunk_size,
        u64_at(OFF_CHUNK_SIZE),
        "chunk_size 的偏移与解析器不一致"
    );
    assert_eq!(
        header.constant_pool_offset,
        u64_at(OFF_CONSTANT_POOL_POS),
        "constant_pool_offset 的偏移与解析器不一致"
    );
    assert_eq!(
        header.metadata_offset,
        u64_at(OFF_METADATA_POS),
        "metadata_offset 的偏移与解析器不一致"
    );
    assert_eq!(
        header.start_nanos,
        u64_at(OFF_START_NANOS),
        "start_nanos 的偏移与解析器不一致"
    );
    assert_eq!(
        header.duration_nanos,
        u64_at(OFF_DURATION_NANOS),
        "duration_nanos 的偏移与解析器不一致"
    );
    assert_eq!(
        header.start_ticks,
        u64_at(OFF_START_TICKS),
        "start_ticks 的偏移与解析器不一致"
    );
    assert_eq!(
        header.ticks_per_second,
        u64_at(OFF_TICKS_PER_SECOND),
        "clock_frequency 的偏移与解析器不一致"
    );
    assert_eq!(
        header.file_state, bytes[OFF_FILE_STATE],
        "file_state 的偏移与解析器不一致"
    );
    assert_eq!(
        header.is_final_chunk(),
        bytes[FLAG_BYTE_POSITION] & MASK_FINAL_CHUNK != 0,
        "final 标志的位与字节位置与解析器不一致"
    );
}

#[test]
fn both_chunk_views_reachable_and_they_agree_on_the_sample() {
    // 严格视图与恢复视图都必须是门面可达的入口（B-4a 之后主路径共用同一份头解析）。
    let bytes = gd001();
    let strict = scan_chunks(&bytes);
    let (recovered, issues) = scan_chunks_recovering(&bytes).expect("GD-001 至少有一个 chunk 头");
    assert_eq!(
        strict.chunks.len(),
        recovered.len(),
        "两种 chunk 视图在同一个真样本上数出不同的 chunk 数：严格视图的截断判定被改坏了"
    );
    assert!(
        issues.iter().all(|issue| issue.kind.is_informational()),
        "恢复视图报出了非信息级的 chunk 损伤：{:?}",
        issues
    );
    // 但信息级的 chunk 头快照必须仍在（GD-001 实测 30 份）：把它改成不报
    // 与把它当成损坏一样红，前者会让「扫描魔数命中的不是真边界」这件事消失。
    assert!(
        issues
            .iter()
            .any(|issue| issue.kind == ChunkIssueKind::HeaderSnapshot),
        "恢复视图不再区分 chunk 头快照与真损坏，扫描魔数的假边界会被当成边"
    );
    assert_eq!(
        strict.chunks.len(),
        1,
        "GD-001 实测是单 chunk 样本，数量变了就要回头核对门禁与夹具索引"
    );
    // 降级判定入口的默认值语义（见上方文档）：默认必须是「没有可用事件」
    let empty = NativeOutcome::default();
    assert!(
        !empty.has_events(),
        "NativeOutcome 默认值不应表示原生路径可用"
    );
}
