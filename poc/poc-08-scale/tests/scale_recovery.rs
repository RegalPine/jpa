//! 中断恢复的真实 `SIGKILL` 实验（集成测试）。
//!
//! 放在 `tests/` 而不是 `src/` 的单元测试里，只有集成测试能拿到
//! `CARGO_BIN_EXE_poc-08-scale`——被杀的对象必须是**另一个进程**，
//! 否则测的是我自己的错误分支而不是内核把进程抹掉后的磁盘状态。

use std::path::PathBuf;

use poc_08_scale::recover;

#[test]
fn sigkill_mid_write_leaves_uncommitted_but_usable_prefix() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_poc-08-scale"));
    let dir = std::env::temp_dir().join(format!("poc08-sigkill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // 5 M 记录 = 240 MB；子进程每 8 192 条 sync 一次，200 ms 内绝对写不完，
    // 因此「被杀在中途」是结构保证而不是运气。
    let r = recover::kill_during_write(&exe, &dir, 5_000_000, 200).expect("SIGKILL 实验应能跑起来");

    assert!(r.killed, "子进程未被杀死，实验无效：{}", r.exit_status);
    assert!(!r.manifest_present, "manifest 不该存在（唯一提交点未写）");
    assert!(!r.committed, "未提交");
    assert!(r.file_bytes > 0, "残文件应有数据");
    assert!(
        r.usable_prefix_records > 0,
        "应能读出可用前缀，实测 {} 条 / {} B",
        r.usable_prefix_records,
        r.file_bytes
    );
    assert!(
        r.usable_prefix_records < 5_000_000,
        "既然被杀，就不该完整：{}",
        r.usable_prefix_records
    );
    assert!(
        r.seq_prefix_contiguous,
        "前缀 seq 必须连续，否则是中间丢记录"
    );
    assert!(
        r.verdict.contains("明确失败"),
        "未提交数据集必须判为明确失败：{}",
        r.verdict
    );
    // 重开对账的计时块里不含数据生成：几百万条的核对应是毫秒级
    assert!(
        r.reopen_ms < 2_000.0,
        "重开对账耗时异常：{:.1} ms",
        r.reopen_ms
    );
    // 撕裂尾部应小于一条记录 + 一个 flush 块（写是全块 flush 的）
    assert!(
        r.torn_tail_bytes < 8_192 * 48 + 48,
        "撕裂尾部超出一个 flush 块的量级：{}",
        r.torn_tail_bytes
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn child_write_layout_matches_the_main_generator() {
    // 被杀子进程写的字节必须与主生成器同布局，否则整个恢复实验测的是另一份数据。
    let dir = std::env::temp_dir().join(format!("poc08-child-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let raw = dir.join("c.bin");
    recover::child_write(&raw, 30_000).unwrap();
    let (c, torn) = poc_08_scale::data::recount(&raw).unwrap();
    assert_eq!(c.records, 30_000);
    assert_eq!(torn, 0);
    assert_eq!(c.raw_bytes, 30_000 * 48);
    assert!(
        c.objects > 0 && c.ref_edges > 0 && c.samples > 0 && c.spans > 0,
        "{c:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
