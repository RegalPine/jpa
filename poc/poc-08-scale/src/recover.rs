//! 中断恢复（§11.3 第 8 项）。
//!
//! 用**子进程 `SIGKILL`** 制造中断，而不是「模拟一个异常返回」：前者能真的把
//! 半条记录留在盘上，后者只会测我自己写的错误分支。子进程由 CLI 的
//! `child-write` 子命令担任（`std::env::current_exe()` 自举），父进程在
//! 指定时刻发 `SIGKILL`——`SIGKILL` 不可捕获，所以不存在「程序自己收拾干净」
//! 这种作弊路径。
//!
//! 恢复语义（沿用 ADR-004 D3 的「manifest 是唯一提交点」）：
//! - manifest 不在 ⇒ 数据集**未提交**，必须明确失败，不得当成可用数据；
//! - 但残文件里的**完整记录前缀**仍可量化报告（部分结果 + 完整性标记），
//!   因为「丢弃全部」与「报告有多少可用」是两件不同的事。

use std::fs::File;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::data::{Record, REC_BYTES};

/// 一次中断恢复实验的结论。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Recovery {
    pub scenario: String,
    pub kill_ms: u64,
    /// 子进程是否真的被杀掉（`WIFSIGNALED` / 退出码非 0）。
    pub killed: bool,
    pub exit_status: String,
    pub file_bytes: u64,
    pub manifest_present: bool,
    /// 残文件里可解码的完整记录数。
    pub usable_prefix_records: u64,
    /// 尾部撕裂字节。
    pub torn_tail_bytes: u64,
    /// seq 是否为 `0..n` 连续前缀（不连续意味着中间丢了记录，不能报「可恢复」）。
    pub seq_prefix_contiguous: bool,
    /// 数据集是否被视为已提交。
    pub committed: bool,
    /// 面向用户的判定文案：恢复 / 明确失败。
    pub verdict: String,
    /// 重开 + 对账耗时（ms）。**不含**数据生成，夹具在计时块外。
    pub reopen_ms: f64,
    pub rss_delta_bytes: i64,
    /// 期望记录数（用于说明「中断发生在哪、丢了多少」）。
    pub intended_records: u64,
}

/// 子进程工作：把 `records` 条记录写进 `raw`，每 8 192 条 flush 一次。
///
/// flush 周期刻意存在：它决定了残文件的尾部形态（整块 + 零头），
/// 让撕裂是常态而不是巧合。
pub fn child_write(raw: &Path, records: u64) -> Result<(), String> {
    use std::io::Write;
    let mut f = File::create(raw).map_err(|e| format!("子进程创建文件失败：{e}"))?;
    let mut rec = crate::data::Recorder::new(records, 16, 2_000, 5_000);
    let mut buf = vec![0u8; REC_BYTES * 8_192];
    let mut i = 0usize;
    let mut n = 0u64;
    while n < records {
        let r = rec.next_record();
        r.encode_into(&mut buf[i * REC_BYTES..(i + 1) * REC_BYTES]);
        i += 1;
        n += 1;
        if i == 8_192 {
            f.write_all(&buf[..i * REC_BYTES])
                .map_err(|e| format!("子进程写失败：{e}"))?;
            f.flush().map_err(|e| format!("子进程 flush 失败：{e}"))?;
            let _ = f.sync_data();
            i = 0;
        }
    }
    if i > 0 {
        f.write_all(&buf[..i * REC_BYTES]).ok();
        f.flush().ok();
    }
    Ok(())
}

/// 发 `SIGKILL`。跨平台留 fallback（非 unix 直接 `kill()` 子进程 API）。
pub fn sigkill(child: &mut Child) {
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

/// 重开并核对残文件（**这就是被测对象**，计时只包这里）。
///
/// 返回 `(可用前缀记录数, 尾部撕裂字节, seq 是否连续, manifest 是否存在, 耗时 ms)`。
/// 定义上就只统计「从头连续不断的完整记录」：一旦遇到坏记录就停，
/// 因为跳过中段继续读会把「丢数据」洗成「数据正常」。
pub fn reopen_and_verify(
    raw: &Path,
    manifest: &Path,
) -> Result<(u64, u64, bool, bool, f64), String> {
    let start = std::time::Instant::now();
    let mut f = File::open(raw).map_err(|e| format!("重开失败：{e}"))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut buf = [0u8; REC_BYTES];
    let mut n = 0u64;
    let mut contiguous = true;
    loop {
        if !crate::read_exact_or_eof(&mut f, &mut buf).map_err(|e| format!("读失败：{e}"))? {
            break;
        }
        match Record::decode(&buf) {
            Some(r) => {
                if r.seq != n {
                    contiguous = false;
                }
                n += 1;
            }
            None => break,
        }
    }
    let torn = len.saturating_sub(n * REC_BYTES as u64);
    let committed = manifest.exists();
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    Ok((n, torn, contiguous, committed, ms))
}

/// 场景 A：子进程在写数据途中被 `SIGKILL`（manifest 必然不存在）。
pub fn kill_during_write(
    exe: &Path,
    dir: &Path,
    records: u64,
    kill_ms: u64,
) -> Result<Recovery, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let raw = dir.join("raw-KILL.bin");
    let manifest = dir.join("manifest.json");
    let _ = std::fs::remove_file(&raw);
    let _ = std::fs::remove_file(&manifest);
    let before = poc_07_storage::metrics::sample();
    let mut child = Command::new(exe)
        .args(["child-write", "--raw"])
        .arg(&raw)
        .arg("--records")
        .arg(records.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动子进程失败：{e}"))?;
    // 先等文件出现（最多 5 s），再跑 kill_ms：否则「等进程启动」会被计入
    // kill 时刻，debug 构建下会杀在首次 flush 前得到空文件（假失败）。
    let born = std::time::Instant::now();
    while !raw.exists() {
        if born.elapsed().as_secs() > 5 {
            child.kill().ok();
            let _ = child.wait();
            return Err(format!("子进程 5 s 内没创建 {}", raw.display()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(kill_ms));
    sigkill(&mut child);
    let status = child.wait().map_err(|e| e.to_string())?;
    let file_bytes = crate::file_bytes(&raw);
    if file_bytes == 0 {
        // 子进程没写出数据：要么没启动（exe 路径错），要么在等待窗口内连文件都没创
        // 建（机器负载高 / 进程启动失败），要么被杀在首次 flush 前（debug 构建可达 3 s）。
        // 无论哪种，实验本身没成立，必须把现场抱出来而不是笼统报「重开失败」。
        let listing: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| {
                        format!(
                            "{}:{}B",
                            e.file_name().to_string_lossy(),
                            e.metadata().map(|m| m.len()).unwrap_or(0)
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        return Err(format!(
            "子进程未写出任何数据：exe={} dir={} (存在={}) 内容={listing:?} status={status:?}",
            exe.display(),
            dir.display(),
            dir.exists()
        ));
    }
    // 期望数据由子进程产出，父进程只做重开对账 ⇒ 计时块内不含生成开销。
    let (usable, torn, contiguous, _committed, ms) = reopen_and_verify(&raw, &manifest)?;
    let after = poc_07_storage::metrics::sample();
    let manifest_present = manifest.exists();
    let killed = !status.success();
    Ok(Recovery {
        scenario: "A · 写入途中 SIGKILL（manifest 未写）".to_string(),
        kill_ms,
        killed,
        exit_status: format!("{status:?}"),
        file_bytes,
        manifest_present,
        usable_prefix_records: usable,
        torn_tail_bytes: torn,
        seq_prefix_contiguous: contiguous,
        committed: manifest_present,
        verdict: if manifest_present {
            "manifest 意外存在：提交点协议被绕过".to_string()
        } else if usable == 0 {
            "明确失败：无可用前缀".to_string()
        } else {
            format!(
                "明确失败（未提交）+ 部分结果：{} 条完整记录可用（占期望 {} 的 {:.1}%），尾部撕裂 {} B",
                usable,
                records,
                usable as f64 * 100.0 / records as f64,
                torn
            )
        },
        reopen_ms: ms,
        rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
        intended_records: records,
    })
}

/// 场景 B：数据集已提交，之后尾部被追加了一段垃圾（模拟外部误写 / 磁盘尾部损坏）。
///
/// 期望行为：**已提交数据集仍可读**，同时必须报告尾部有不可解析字节，
/// 而不是把垃圾当记录读进来，也不是整包判死。
pub fn committed_with_garbage_tail(dir: &Path) -> Result<Recovery, String> {
    let before = poc_07_storage::metrics::sample();
    let ds = crate::data::Dataset::committed(dir).ok_or("目录里没有已提交数据集")?;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&ds.raw)
        .map_err(|e| e.to_string())?;
    use std::io::Write;
    f.write_all(&[0u8; 13]).map_err(|e| e.to_string())?; // 13 B 垃圾（非 48 整倍，制造零头）
    drop(f);
    let (usable, torn, contiguous, _committed, ms) = reopen_and_verify(&ds.raw, &ds.manifest)?;
    let after = poc_07_storage::metrics::sample();
    Ok(Recovery {
        scenario: "B · 已提交数据集 + 尾部垃圾".to_string(),
        kill_ms: 0,
        killed: false,
        exit_status: "n/a（未杀进程）".to_string(),
        file_bytes: crate::file_bytes(&ds.raw),
        manifest_present: true,
        usable_prefix_records: usable,
        torn_tail_bytes: torn,
        seq_prefix_contiguous: contiguous,
        committed: true,
        verdict: format!(
            "恢复成功：{} 条记录可读（manifest 声明 {}），尾部 {} B 垃圾已标记并丢弃",
            usable, ds.counts.records, torn
        ),
        reopen_ms: ms,
        rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
        intended_records: ds.counts.records,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::generate;
    use std::path::PathBuf;

    fn dir_of(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("poc08-recover-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn reopen_counts_only_complete_records() {
        // 纯逻辑侧：撕裂文件必须给出「可用前缀 + 撕裂字节」，且 seq 连续。
        let d = dir_of("reopen");
        let ds = generate(&d, "S0", 6_000, 8, 300, 500, |_| {}).unwrap();
        let keep = 5_000 * REC_BYTES + 11;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&ds.raw)
            .unwrap();
        f.set_len(keep as u64).unwrap();
        drop(f);
        let (usable, torn, contiguous, committed, ms) =
            reopen_and_verify(&ds.raw, &ds.manifest).unwrap();
        assert_eq!(usable, 5_000);
        assert_eq!(torn, 11);
        assert!(contiguous, "seq 前缀必须连续");
        assert!(committed, "manifest 还在 ⇒ 视为已提交");
        assert!(ms >= 0.0);
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn garbage_after_the_last_record_never_enters_the_count() {
        let d = dir_of("garbage");
        let ds = generate(&d, "S0", 3_000, 8, 200, 400, |_| {}).unwrap();
        let r = committed_with_garbage_tail(&d).unwrap();
        assert_eq!(r.usable_prefix_records, 3_000, "垃圾不得被计成记录");
        assert_eq!(r.torn_tail_bytes, 13);
        assert!(r.committed);
        assert!(r.verdict.contains("恢复成功"), "{}", r.verdict);
        assert!(r.seq_prefix_contiguous);
        std::fs::remove_dir_all(d).ok();
        let _ = ds;
    }

    #[test]
    fn missing_manifest_means_not_committed() {
        let d = dir_of("nomanifest");
        let ds = generate(&d, "S0", 1_000, 4, 50, 100, |_| {}).unwrap();
        std::fs::remove_file(&ds.manifest).unwrap();
        let (usable, torn, _, committed, _) = reopen_and_verify(&ds.raw, &ds.manifest).unwrap();
        assert_eq!(usable, 1_000, "数据仍在");
        assert_eq!(torn, 0);
        assert!(!committed, "无 manifest 绝不能算已提交");
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn child_write_produces_the_same_layout_as_generate() {
        // 子进程写入路径必须与主生成器同布局，否则 SIGKILL 实验测的是另一份数据。
        let d = dir_of("childlayout");
        std::fs::create_dir_all(&d).unwrap();
        let raw = d.join("c.bin");
        child_write(&raw, 4_000).unwrap();
        let (c, torn) = crate::data::recount(&raw).unwrap();
        assert_eq!(c.records, 4_000);
        assert_eq!(torn, 0);
        assert_eq!(c.raw_bytes, 4_000 * REC_BYTES as u64);
        // 与 generate 的同参数产物比较记录数与撕裂口径
        let ds = generate(&d, "S0", 4_000, 16, 2_000, 5_000, |_| {}).unwrap();
        assert_eq!(ds.counts.records, c.records);
        std::fs::remove_dir_all(d).ok();
    }
}
