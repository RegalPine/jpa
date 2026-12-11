//! Fuzz 回归（P3 计划 §10「发现崩溃一律修 parser 或补边界」）。
//!
//! `parse_jfr` 目标跑出的崩溃是 chunk 头里三个 u64 偏移字段被改成极大值：
//! `ChunkHeader::absolute_md` 里 `absolute_start + metadata_offset as usize`
//! 在 usize 上溢出（修复前的 `chunk.rs:250`，panic = attempt to add with overflow）。
//!
//! 崩溃现场 27 630 字节（`fuzz/artifacts/parse_jfr/crash-4e94627f…`，该目录不入库），
//! 实测结构是**两个 chunk 头**：魔数分别在偏移 0 与 18 533，panic 发生在扫描器推进到
//! 第二个头之后。因此这里的夹具同样建成两段式——**越界头必须落在非零
//! `absolute_start` 上**：偏移 0 时 `0 + usize::MAX` 在 64 位 `usize` 上并不溢出，
//! 用例反而钉不住修复（本文件最初以偏移 0 起草，做反证时三条断言全绿才暴露这点）。
//!
//! 为什么这不只是「debug 才有的 panic」：release 关闭溢出检查时同一行**回绕**成
//! 一个落在文件内的小地址，越界读被伪装成合法偏移，之后所有按该偏移取数的
//! 结论都是错的而没有任何告警。

use jpa_parser_core::MemorySink;
use jpa_parser_jfr::{
    scan_chunks_recovering, ChunkHeader, ChunkIssueKind, JfrParser, ParseOptions, Parser,
    ParserInput, CHUNK_HEADER_BYTES, FILE_MAGIC, OFF_CHUNK_SIZE, OFF_CONSTANT_POOL_POS,
    OFF_DURATION_NANOS, OFF_FILE_STATE, OFF_MAJOR, OFF_METADATA_POS, OFF_MINOR, OFF_START_NANOS,
};

/// 第一段 chunk 的字节数（68 头 + 8 正文），也是第二段头的起始偏移。
const SECOND_CHUNK_AT: usize = CHUNK_HEADER_BYTES + 8;

/// 往大端布局里写一个 u64。
fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

/// 写一个合法魔数 + 版本头。
fn put_magic(bytes: &mut [u8], at: usize) {
    bytes[at..at + 4].copy_from_slice(&FILE_MAGIC);
    bytes[at + OFF_MAJOR..at + OFF_MAJOR + 2].copy_from_slice(&2u16.to_be_bytes());
    bytes[at + OFF_MINOR..at + OFF_MINOR + 2].copy_from_slice(&0u16.to_be_bytes());
}

/// 两段式文件：第一段合法且 size 自洽指向第二段，第二段三个偏移字段全是 `u64::MAX`。
fn two_chunk_file() -> Vec<u8> {
    let mut bytes = vec![0u8; SECOND_CHUNK_AT * 2];
    // 第一段：唯一「说谎」的是 metadataPosition=0（无 metadata），偏移本身都在界内
    put_magic(&mut bytes, 0);
    put_u64(&mut bytes, OFF_CHUNK_SIZE, SECOND_CHUNK_AT as u64);
    put_u64(&mut bytes, OFF_START_NANOS, 1_795_876_134_000_000_000);
    put_u64(&mut bytes, OFF_DURATION_NANOS, 1_000_000_000);
    bytes[OFF_FILE_STATE] = 1;
    // 第二段：崩溃形态所在。时间字段给可信值，确保溢出的是偏移换算而不是别处
    put_magic(&mut bytes, SECOND_CHUNK_AT);
    put_u64(&mut bytes, SECOND_CHUNK_AT + OFF_CHUNK_SIZE, u64::MAX);
    put_u64(
        &mut bytes,
        SECOND_CHUNK_AT + OFF_CONSTANT_POOL_POS,
        u64::MAX,
    );
    put_u64(&mut bytes, SECOND_CHUNK_AT + OFF_METADATA_POS, u64::MAX);
    put_u64(
        &mut bytes,
        SECOND_CHUNK_AT + OFF_START_NANOS,
        1_795_876_135_000_000_000,
    );
    put_u64(
        &mut bytes,
        SECOND_CHUNK_AT + OFF_DURATION_NANOS,
        1_000_000_000,
    );
    bytes[SECOND_CHUNK_AT + OFF_FILE_STATE] = 1;
    bytes
}

/// 极大偏移必须换算成「超出可寻址范围」，而不是回绕成文件内的小地址。
#[test]
fn u64_max_offsets_at_nonzero_chunk_start_saturate_instead_of_wrapping() {
    let bytes = two_chunk_file();
    let header =
        ChunkHeader::parse(&bytes, SECOND_CHUNK_AT, 1).expect("头本身字段合法，必须解析成功");
    assert_eq!(
        header.absolute_start, SECOND_CHUNK_AT,
        "夹具必须复现现场的「非零 chunk 起点」，否则溢出不会被触发"
    );

    assert_eq!(
        header.saturating_abs(u64::MAX),
        usize::MAX,
        "偏移饱和到 usize::MAX（修复前这一行就是 add with overflow）"
    );
    assert_eq!(
        header.absolute_end(bytes.len()),
        bytes.len(),
        "声明尾越界 ⇒ 钳到文件尾"
    );
    assert_eq!(
        header.absolute_cp(bytes.len()),
        None,
        "常量池偏移超出可寻址范围 ⇒ 按损坏处理，不得回绕成合法位置"
    );
    assert_eq!(
        header.absolute_md(bytes.len()),
        None,
        "metadata 偏移同理：这正是 fuzz 找到的 panic 点（修复前 chunk.rs:250）"
    );
}

/// 恢复视图扫描必须把这类头**记成问题**并继续，而不是 panic 或静默当作正常 chunk。
#[test]
fn scan_chunks_recovering_reports_instead_of_panicking() {
    let bytes = two_chunk_file();
    let (headers, issues) =
        scan_chunks_recovering(&bytes).expect("越界偏移是可报告问题，不是致命错误：两段都要扫出来");

    assert_eq!(headers.len(), 2, "第二段越界不得让扫描器丢掉已识别的结构");
    assert_eq!(
        headers[1].chunk_size as usize,
        bytes.len() - SECOND_CHUNK_AT,
        "size 说谎时按文件尾重建第二段边界"
    );
    let at_second: Vec<ChunkIssueKind> = issues
        .iter()
        .filter(|issue| issue.at == SECOND_CHUNK_AT)
        .map(|issue| issue.kind)
        .collect();
    assert!(
        at_second.contains(&ChunkIssueKind::SizeMismatch),
        "第二段越界声明 size 必须记 SizeMismatch，实际={at_second:?}"
    );
    assert!(
        at_second.contains(&ChunkIssueKind::NoMetadata),
        "metadataPosition 非法必须记 NoMetadata，实际={at_second:?}"
    );
}

/// 整条解析路径（两种模式）都不许 panic，且要把损坏如实落进 report。
#[test]
fn full_parse_of_max_offset_chunk_survives_both_modes() {
    let bytes = two_chunk_file();
    for (label, options) in [
        ("lenient", ParseOptions::default()),
        ("strict", ParseOptions::strict()),
    ] {
        let mut sink = MemorySink::new();
        let report = JfrParser::new()
            .parse(ParserInput::memory(bytes.clone()), options, &mut sink)
            .expect("越界偏移不构成整份文件不可解析");
        assert!(
            !report.issues.is_empty(),
            "{label} 模式下损坏必须留痕，不能悄悄吞掉"
        );
    }
}
