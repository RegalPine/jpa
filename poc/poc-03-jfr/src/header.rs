//! 文件头与 chunk 解析（§6.2 第 1/2 项）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.ChunkHeader`。逐字段：
//!
//! ```text
//! 偏移  长度  字段                 读取方式
//!  0     4   "FLR\0"              verifyMagic
//!  4     2   major                readRawShort（大端）   必须 ∈ {1,2}
//!  6     2   minor                readRawShort
//!  8     8   chunkSize            readRawLong   ← JVM 更新，非可信但可用于定位
//! 16     8   constantPoolPosition readRawLong   ← 相对 chunk 起点
//! 24     8   metadataPosition     readRawLong   ← 相对 chunk 起点
//! 32     8   startNanos           readRawLong   （epoch 纳秒）
//! 40     8   durationNanos        readRawLong
//! 48     8   startTicks           readRawLong   （计时器 tick）
//! 56     8   ticksPerSecond       readRawLong
//! 64     4   ← skipBytes(Int.BYTES)；其中 byte 64 = fileState、byte 67 = flagByte
//! ```
//!
//! **两个极易读错的位**（GD-001 实测：64..67 = `00 00 00 01`）：
//! * `fileState` 是 **byte 64 单字节**，不是 int32。`ChunkHeader.refresh()` 用
//!   `readPhysicalByte()` 取两次比对，`finished = fileState == 0`；若按 int32
//!   读，GD-001 得到 1 会被误判为「未写完」。
//! * `flagByte` 是 **byte 67**，`finalChunk = (flagByte & MASK_FINAL_CHUNK) != 0`；
//!   GD-001 的 flagByte = 1，bit1 未置 ⇒ **单 chunk 终态文件也不带 FINAL_CHUNK**，
//!   因此该位只能作为证据上报，不得当作多 chunk 遍历的终止条件。
//!
//! Java 侧对 `chunkSize / cp / md / duration / fileState` 采取「先跳过、后
//! `refresh()` 重读」的策略，因为在线录制时这些值会被 JVM 并发更新。本 PoC
//! 只处理**已落盘的终态文件**（§6.3 的样本全部是 `jcmd JFR.dump` /
//! `-XX:StartFlightRecording=disk=true` 产出的 finished 文件），因此一次读足矣，
//! 但对 `metadataPosition == 0` 与 `chunkSize` 越界这两种损坏情形显式降级。

use crate::{
    Error, Result, FILE_MAGIC, FLAG_BYTE_POSITION, HEADER_SIZE, MASK_FINAL_CHUNK, OFF_CHUNK_SIZE,
    OFF_CONSTANT_POOL_POS, OFF_DURATION_NANOS, OFF_FILE_STATE, OFF_MAJOR, OFF_METADATA_POS,
    OFF_MINOR, OFF_START_NANOS, OFF_START_TICKS, OFF_TICKS_PER_SECOND, SUPPORTED_MAJOR,
};

/// 一个 chunk 的头字段快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkHeader {
    /// 文件内第几个 chunk，从 0 起。
    pub index: usize,
    /// chunk 在文件中的绝对起点。
    pub absolute_start: usize,
    pub major: u16,
    pub minor: u16,
    /// 头声明的 chunk 总长度（含 68 字节头本身）。
    pub chunk_size: u64,
    /// 常量池起点（相对 chunk）。
    pub constant_pool_offset: u64,
    /// metadata 事件起点（相对 chunk）。
    pub metadata_offset: u64,
    pub start_nanos: u64,
    pub duration_nanos: u64,
    pub start_ticks: u64,
    pub ticks_per_second: u64,
    /// byte 64：JVM 维护的文件状态；0 = 该 chunk 已写完（`finished`），
    /// 255 = `UPDATING_CHUNK_HEADER`（在线录制中正在改头，离线文件不应出现）。
    pub file_state: u8,
    /// byte 67：标志位，bit1 = `MASK_FINAL_CHUNK`。
    pub flag_byte: u8,
    /// 声明的 chunk 尾超出文件实际长度 ⇒ 截断文件。
    pub truncated: bool,
}

impl ChunkHeader {
    /// 在 `absolute_start` 处解析一个 chunk 头。
    pub fn parse(buf: &[u8], absolute_start: usize, index: usize) -> Result<Self> {
        if buf.len() < HEADER_SIZE {
            return Err(Error::NoChunkData);
        }
        if absolute_start + HEADER_SIZE > buf.len() {
            return Err(Error::Truncated {
                need: HEADER_SIZE,
                have: buf.len() - absolute_start,
            });
        }
        let h = &buf[absolute_start..absolute_start + HEADER_SIZE];
        let mut magic = [0u8; 4];
        magic.copy_from_slice(&h[0..4]);
        if magic != FILE_MAGIC {
            return Err(Error::BadMagic {
                at: absolute_start,
                got: magic,
            });
        }
        let major = u16::from_be_bytes([h[OFF_MAJOR], h[OFF_MAJOR + 1]]);
        let minor = u16::from_be_bytes([h[OFF_MINOR], h[OFF_MINOR + 1]]);
        if !SUPPORTED_MAJOR.contains(&major) {
            return Err(Error::UnsupportedVersion { major, minor });
        }
        let rd = |off: usize| -> u64 {
            let mut a = [0u8; 8];
            a.copy_from_slice(&h[off..off + 8]);
            u64::from_be_bytes(a)
        };
        let chunk_size = rd(OFF_CHUNK_SIZE);
        let declared_end = absolute_start as u128 + u128::from(chunk_size);
        let truncated = chunk_size < HEADER_SIZE as u64 || declared_end > buf.len() as u128;
        Ok(Self {
            index,
            absolute_start,
            major,
            minor,
            chunk_size,
            constant_pool_offset: rd(OFF_CONSTANT_POOL_POS),
            metadata_offset: rd(OFF_METADATA_POS),
            start_nanos: rd(OFF_START_NANOS),
            duration_nanos: rd(OFF_DURATION_NANOS),
            start_ticks: rd(OFF_START_TICKS),
            ticks_per_second: rd(OFF_TICKS_PER_SECOND),
            file_state: h[OFF_FILE_STATE],
            flag_byte: h[FLAG_BYTE_POSITION],
            truncated,
        })
    }

    /// 事件区起点：头之后（`absoluteEventStart = absoluteChunkStart + HEADER_SIZE`）。
    pub fn event_start(&self) -> usize {
        self.absolute_start + HEADER_SIZE
    }

    /// chunk 绝对末尾，按文件长度钳制（截断时即为文件尾）。
    pub fn absolute_end(&self, file_size: usize) -> usize {
        (self.absolute_start + self.chunk_size as usize).min(file_size)
    }

    /// 常量池绝对偏移；声明值非法时返回 `None`（损坏）。
    pub fn absolute_cp(&self, file_size: usize) -> Option<usize> {
        let at = self.absolute_start + self.constant_pool_offset as usize;
        (self.constant_pool_offset > 0 && at < file_size).then_some(at)
    }

    /// metadata 事件绝对偏移；`metadataPosition == 0` 在 Java 侧等价于「该 chunk 无内容」。
    pub fn absolute_md(&self, file_size: usize) -> Option<usize> {
        let at = self.absolute_start + self.metadata_offset as usize;
        (self.metadata_offset >= HEADER_SIZE as u64 && at < file_size).then_some(at)
    }

    pub fn is_final_chunk(&self) -> bool {
        self.flag_byte & MASK_FINAL_CHUNK != 0
    }

    /// `fileState == 0`（`ChunkHeader.refresh()` 里的 `finished` 判据）。
    pub fn is_finished(&self) -> bool {
        self.file_state == 0
    }

    /// byte 64 == 255：JVM 正在并发更新 chunk 头，此时的 size/cp/md 不可信。
    /// 离线 PoC 只处理终态文件，出现该值必须记入诊断而不是静默使用。
    pub fn is_updating(&self) -> bool {
        self.file_state == crate::UPDATING_CHUNK_HEADER
    }
}

/// 扫描阶段的非致命发现：必须写进报告，不得当作「文件只有一个 chunk」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkIssue {
    pub at: usize,
    pub kind: ChunkIssueKind,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkIssueKind {
    /// 声明 size 与下一个魔数位置不一致（长度字段被改写或存在垃圾尾巴）。
    SizeMismatch,
    /// 尾部字节里又出现魔数 ⇒ 上一个 chunk 的 size 说谎。
    UnexpectedMagic,
    /// chunk 内部出现的**头快照**：JVM 每次 flush 会在事件平铺流里追加一条
    /// `size = 27 + 68` 的 in-stream checkpoint 记录（typeId=1），其后 68 字节是
    /// 当时的 chunk 头副本。它是**正常形态**，不是损坏：size 前缀保证按 size
    /// 前进的解析器天然跳过（GD-001 实测 30 条，见 §10）。
    HeaderSnapshot,
    /// 头解析失败，扫描停止。
    HeaderUnreadable,
    /// `metadataPosition == 0`：该 chunk 无 metadata，无法解事件。
    NoMetadata,
}

/// 收集 `[from, to)` 内的全部魔数位置（`to` 为本 chunk 声明尾）。
fn collect_magics(buf: &[u8], from: usize, to: usize) -> Vec<usize> {
    let limit = to.min(buf.len());
    let mut out = Vec::new();
    let mut i = from;
    while i + 6 <= limit {
        if buf[i..i + 4] == FILE_MAGIC
            && SUPPORTED_MAJOR.contains(&u16::from_be_bytes([buf[i + 4], buf[i + 5]]))
        {
            out.push(i);
        }
        i += 1;
    }
    out
}

/// 判定 `at` 处的魔数是否是 JVM 写的头快照：快照的 `chunkSize` 字段写的是
/// 「本快照自身的结束位置」（GD-001 实测 30/30 成立：`field == pos + 68`），
/// 而非「本 chunk 的相对长度」。两种读法都接受，因为跨 chunk 时快照究竟是
/// 以绝对还是相对位置记账尚无实测样本，返回命中的形态供报告引用。
fn snapshot_form(buf: &[u8], at: usize, chunk_start: usize) -> Option<&'static str> {
    if at + OFF_CHUNK_SIZE + 8 > buf.len() || at < chunk_start {
        return None;
    }
    let field = u64::from_be_bytes([
        buf[at + OFF_CHUNK_SIZE],
        buf[at + OFF_CHUNK_SIZE + 1],
        buf[at + OFF_CHUNK_SIZE + 2],
        buf[at + OFF_CHUNK_SIZE + 3],
        buf[at + OFF_CHUNK_SIZE + 4],
        buf[at + OFF_CHUNK_SIZE + 5],
        buf[at + OFF_CHUNK_SIZE + 6],
        buf[at + OFF_CHUNK_SIZE + 7],
    ]);
    if field == at as u64 + HEADER_SIZE as u64 {
        Some("绝对位置")
    } else if field == (at - chunk_start) as u64 + HEADER_SIZE as u64 {
        Some("chunk 内相对位置")
    } else {
        None
    }
}

/// 扫描整个文件的多 chunk 布局（§6.3「多 Chunk 文件」+ §6.5「大文件流式解析」）。
///
/// 策略：按声明 size 前进；同时**独立地**搜索后续魔数，用两条路径交叉核对，
/// 从而能如实报告损坏文件的真实结构（外部工具不会给这个结论）。
///
/// 参考实现对照：`ChunkHeader.nextHeader()` 只按 `absoluteChunkEnd = start +
/// chunkSize` 跳到下一个 chunk，**从不扫描 chunk 内部的魔数**；因此内部出现魔
/// 数本身不构成异常，必须先用 [`snapshot_form`] 区分「flush 头快照」与「真损坏」。
pub fn scan_chunks(buf: &[u8]) -> Result<(Vec<ChunkHeader>, Vec<ChunkIssue>)> {
    let mut headers = Vec::new();
    let mut issues = Vec::new();
    if buf.is_empty() {
        return Err(Error::Empty);
    }
    let mut pos = 0usize;
    let mut index = 0usize;
    while pos < buf.len() {
        let h = match ChunkHeader::parse(buf, pos, index) {
            Ok(h) => h,
            Err(e) => {
                if headers.is_empty() {
                    return Err(e);
                }
                issues.push(ChunkIssue {
                    at: pos,
                    kind: ChunkIssueKind::HeaderUnreadable,
                    detail: e.to_string(),
                });
                break;
            }
        };
        let declared = h.absolute_start + h.chunk_size as usize;
        if h.chunk_size < HEADER_SIZE as u64 {
            // size 说谎（或被清零）：退化为「按下一个魔数找边界」
            let next = find_next_magic(buf, h.absolute_start + HEADER_SIZE);
            let at_magic = next.map_or_else(|| "EOF".to_string(), |n| n.to_string());
            issues.push(ChunkIssue {
                at: h.absolute_start,
                kind: ChunkIssueKind::SizeMismatch,
                detail: format!(
                    "声明 chunkSize={} 小于头长度，按魔数重建边界 → {at_magic}",
                    h.chunk_size
                ),
            });
            let end = next.unwrap_or(buf.len());
            headers.push(ChunkHeader {
                chunk_size: (end - h.absolute_start) as u64,
                ..h
            });
            if next.is_none() {
                break;
            }
            pos = end;
            index += 1;
            continue;
        }
        // 声明 size 是否自洽：不得越过文件尾
        let size_ok = declared <= buf.len();
        let mut end = declared;
        if size_ok {
            // size 自洽时以声明为准（JDK 对 finished chunk 即如此）。
            // 区间内出现魔数分两类：JVM flush 写的头快照（正常，只计数说明），
            // 以及既不是快照、又没落在声明边界上的魔数（真异常，必须报）。
            let inside = collect_magics(buf, h.absolute_start + HEADER_SIZE, declared);
            let mut snapshots = 0usize;
            let mut first_snapshot: Option<usize> = None;
            let mut last_snapshot = 0usize;
            let mut form = "";
            let mut identical_tail = false;
            let mut real_magic = None;
            for m in &inside {
                match snapshot_form(buf, *m, h.absolute_start) {
                    Some(f) => {
                        snapshots += 1;
                        if first_snapshot.is_none() {
                            first_snapshot = Some(*m);
                        }
                        last_snapshot = *m;
                        form = f;
                        identical_tail |= buf[*m..*m + HEADER_SIZE]
                            == buf[h.absolute_start..h.absolute_start + HEADER_SIZE];
                    }
                    None => {
                        if real_magic.is_none() {
                            real_magic = Some(*m);
                        }
                    }
                }
            }
            if snapshots > 0 {
                issues.push(ChunkIssue {
                    at: first_snapshot.unwrap_or(h.absolute_start),
                    kind: ChunkIssueKind::HeaderSnapshot,
                    detail: format!(
                        "区间 [{:#x},{:#x}) 内 {snapshots} 份 chunk 头快照（首份 {first_snapshot:#?}、末份 {last_snapshot}，{form}形态，\
                         随 flush 追加在 in-stream checkpoint 记录里）；有与 chunk 头逐字节相同的快照={identical_tail}\
                         （GD-001 实测同一形态，非损坏）",
                        h.absolute_start + HEADER_SIZE,
                        declared
                    ),
                });
            }
            if let Some(next) = real_magic {
                if next != declared {
                    issues.push(ChunkIssue {
                        at: h.absolute_start,
                        kind: ChunkIssueKind::UnexpectedMagic,
                        detail: format!(
                            "声明 chunk 尾 {declared}，但非快照形态的魔数出现在 {next}"
                        ),
                    });
                }
            }
            // 边界上的真实下一 chunk 头（合法多 chunk）单独说明，便于 §6.3 结论核对。
            if declared < buf.len()
                && declared + 4 <= buf.len()
                && buf[declared..declared + 4] != FILE_MAGIC
            {
                issues.push(ChunkIssue {
                    at: h.absolute_start,
                    kind: ChunkIssueKind::UnexpectedMagic,
                    detail: format!(
                        "声明 chunk 尾 {declared} 处没有魔数，后续 {:?} 字节无法归位",
                        buf.len() - declared
                    ),
                });
            }
        } else {
            // 越过文件尾：要么是真截断（无后续魔数），要么 size 被改大。
            match find_next_magic(buf, h.absolute_start + HEADER_SIZE) {
                Some(next) if next > h.absolute_start => {
                    issues.push(ChunkIssue {
                        at: h.absolute_start,
                        kind: ChunkIssueKind::SizeMismatch,
                        detail: format!(
                            "声明 chunk 尾 {declared} 越过文件尾 {}，按魔数重建边界 → {next}",
                            buf.len()
                        ),
                    });
                    end = next;
                }
                _ => {
                    issues.push(ChunkIssue {
                        at: h.absolute_start,
                        kind: ChunkIssueKind::SizeMismatch,
                        detail: format!(
                            "chunk 声明 size={} 越过文件尾 {}，按 EOF 截断处理",
                            h.chunk_size,
                            buf.len()
                        ),
                    });
                    end = buf.len();
                }
            }
        }
        if h.absolute_md(buf.len()).is_none() {
            issues.push(ChunkIssue {
                at: h.absolute_start,
                kind: ChunkIssueKind::NoMetadata,
                detail: format!("metadataPosition={}", h.metadata_offset),
            });
        }
        headers.push(if end == declared {
            h
        } else {
            ChunkHeader {
                chunk_size: (end - h.absolute_start) as u64,
                ..h
            }
        });
        if end <= pos {
            break; // 防止 size=0 造成死循环
        }
        pos = end;
        index += 1;
    }
    Ok((headers, issues))
}

/// 从 `from` 起搜索下一个 `FLR\0`（4 字节对齐并非必需，但 JFR 的 chunk 起点总是 8 对齐）。
pub fn find_next_magic(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 4 <= buf.len() {
        if buf[i..i + 4] == FILE_MAGIC {
            // 二次确认：紧随其后的 major 必须是 1 或 2
            if i + 6 <= buf.len()
                && SUPPORTED_MAJOR.contains(&u16::from_be_bytes([buf[i + 4], buf[i + 5]]))
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手工拼一个合法 chunk 头（golden 层的字节级期望基元）。
    fn header_bytes(major: u16, minor: u16, chunk_size: u64, cp: u64, md: u64) -> Vec<u8> {
        let mut v = vec![b'F', b'L', b'R', 0];
        v.extend_from_slice(&major.to_be_bytes());
        v.extend_from_slice(&minor.to_be_bytes());
        v.extend_from_slice(&chunk_size.to_be_bytes());
        v.extend_from_slice(&cp.to_be_bytes());
        v.extend_from_slice(&md.to_be_bytes());
        v.extend_from_slice(&1_700_000_000_000_000_000u64.to_be_bytes()); // startNanos
        v.extend_from_slice(&1_000_000_000u64.to_be_bytes()); // durationNanos
        v.extend_from_slice(&277_916_667u64.to_be_bytes()); // startTicks
        v.extend_from_slice(&1_000_000_000u64.to_be_bytes()); // ticksPerSecond
                                                              // 64..68：byte 64 = fileState（0 = 已写完），byte 67 = flagByte
        v.extend_from_slice(&[0u8, 0, 0, 0]);
        debug_assert_eq!(v.len(), HEADER_SIZE);
        v
    }

    #[test]
    fn parses_all_ten_header_fields_big_endian() {
        let mut buf = header_bytes(2, 1, 68, 60, 40);
        buf.extend_from_slice(&[0u8; 128]);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert_eq!((h.major, h.minor), (2, 1));
        assert_eq!(h.chunk_size, 68);
        assert_eq!(h.constant_pool_offset, 60);
        assert_eq!(h.metadata_offset, 40);
        assert_eq!(h.start_nanos, 1_700_000_000_000_000_000);
        assert_eq!(h.duration_nanos, 1_000_000_000);
        assert_eq!(h.start_ticks, 277_916_667);
        assert_eq!(h.ticks_per_second, 1_000_000_000);
        assert_eq!(h.file_state, 0);
        assert!(h.is_finished());
        assert!(!h.is_final_chunk());
        assert!(!h.truncated);
    }

    #[test]
    fn rejects_bad_magic_and_unsupported_version() {
        let mut bad = header_bytes(2, 1, 68, 60, 40);
        bad[1] = b'X';
        assert_eq!(
            ChunkHeader::parse(&bad, 0, 0).unwrap_err(),
            Error::BadMagic {
                at: 0,
                got: [b'F', b'X', b'R', 0]
            }
        );
        let v3 = header_bytes(3, 0, 68, 60, 40);
        assert_eq!(
            ChunkHeader::parse(&v3, 0, 0).unwrap_err(),
            Error::UnsupportedVersion { major: 3, minor: 0 }
        );
        // JDK 21 消费端接受 1.x（旧格式）
        let v1 = header_bytes(1, 0, 68, 60, 40);
        assert_eq!(ChunkHeader::parse(&v1, 0, 0).unwrap().major, 1);
    }

    #[test]
    fn short_buffer_is_not_chunk_data() {
        let buf = [b'F', b'L', b'R', 0, 2, 1];
        assert_eq!(
            ChunkHeader::parse(&buf, 0, 0).unwrap_err(),
            Error::NoChunkData
        );
    }

    #[test]
    fn file_state_is_byte_64_not_the_whole_word() {
        // GD-001 实测 64..67 = 00 00 00 01：按 int32 读会得 1 并误判为未完成
        let mut buf = header_bytes(2, 0, 68, 60, 40);
        buf[FLAG_BYTE_POSITION] = 1;
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert_eq!(h.file_state, 0);
        assert!(h.is_finished(), "finished 只看 byte 64");
        assert!(!h.is_final_chunk(), "bit1 未置");
        // 255 = UPDATING_CHUNK_HEADER（在线更新中），不是 finished
        let mut live = header_bytes(2, 0, 68, 60, 40);
        live[OFF_FILE_STATE] = crate::UPDATING_CHUNK_HEADER;
        let h = ChunkHeader::parse(&live, 0, 0).unwrap();
        assert!(!h.is_finished());
        assert!(h.is_updating());
    }

    #[test]
    fn final_chunk_flag_is_read_from_byte_67() {
        let mut buf = header_bytes(2, 0, 68, 60, 40);
        buf[FLAG_BYTE_POSITION] = MASK_FINAL_CHUNK;
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert!(h.is_final_chunk());
        assert_eq!(h.flag_byte, 2);
    }

    #[test]
    fn oversized_chunk_is_marked_truncated() {
        let buf = header_bytes(2, 0, 10_000, 60, 40);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert!(h.truncated);
        assert_eq!(h.absolute_end(buf.len()), buf.len());
    }

    #[test]
    fn zero_metadata_position_yields_none() {
        let mut buf = header_bytes(2, 0, 200, 150, 0);
        buf.resize(200, 0);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        assert_eq!(h.absolute_md(buf.len()), None);
        assert_eq!(h.absolute_cp(buf.len()), Some(150));
    }

    #[test]
    fn multi_chunk_file_is_walked_by_declared_size() {
        // 合法两 chunk：chunk0 声明 size=100（68 头 + 32 数据），下一个魔数恰在 100
        let mut buf = header_bytes(2, 0, 100, 90, 68);
        buf.resize(100, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 68, 60, 0)[..]);
        assert_eq!(buf.len(), 168);
        let (hs, issues) = scan_chunks(&buf).unwrap();
        assert_eq!(hs.len(), 2, "两个 chunk 都得被看见");
        assert_eq!(hs[1].index, 1);
        assert_eq!(hs[1].absolute_start, 100);
        assert_eq!(
            issues.iter().map(|i| i.at).collect::<Vec<_>>(),
            vec![100],
            "只有 chunk1 缺 metadata；chunk0 结构自洽不得误报"
        );
        assert_eq!(issues[0].kind, ChunkIssueKind::NoMetadata);
    }

    #[test]
    fn lie_about_size_is_reported_and_repaired_by_magic() {
        // 头声明 size=200 但文件只有 136 字节，第二个魔数在 68：size 说谎
        let mut buf = header_bytes(2, 0, 200, 150, 80);
        buf.extend_from_slice(&header_bytes(2, 0, 68, 60, 0)[..]);
        assert_eq!(buf.len(), 136);
        let (hs, issues) = scan_chunks(&buf).unwrap();
        assert_eq!(hs.len(), 2);
        assert_eq!(hs[0].chunk_size, 68, "应以魔数位置重建边界");
        assert!(hs[0].truncated, "说谎的原始声明必须保留为证据");
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::SizeMismatch && i.at == 0));
    }

    #[test]
    fn truncated_tail_chunk_is_clamped_to_eof() {
        let mut buf = header_bytes(2, 0, 4096, 150, 80);
        buf.resize(300, 0); // 写入中断
        let (hs, issues) = scan_chunks(&buf).unwrap();
        assert_eq!(hs.len(), 1);
        assert_eq!(hs[0].chunk_size, 300, "边界应钳到 EOF");
        assert!(hs[0].truncated);
        assert!(issues.iter().any(|i| i.detail.contains("按 EOF 截断处理")));
    }

    #[test]
    fn zero_size_does_not_loop_forever() {
        let buf = header_bytes(2, 0, 0, 0, 0);
        let (hs, issues) = scan_chunks(&buf).unwrap();
        assert_eq!(hs.len(), 1);
        assert_eq!(
            hs[0].chunk_size, HEADER_SIZE as u64,
            "退化边界必须等于文件长度"
        );
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::SizeMismatch));
    }

    #[test]
    fn empty_file_is_an_error_not_a_zero_chunk_file() {
        assert_eq!(scan_chunks(&[]).unwrap_err(), Error::Empty);
    }

    #[test]
    fn magic_search_requires_plausible_version() {
        // 64 起是一个魔数，但 major=9 不合理 ⇒ 不算 chunk 起点
        let mut buf = vec![0u8; 64];
        buf.extend_from_slice(&[b'F', b'L', b'R', 0, 0, 9]);
        assert_eq!(find_next_magic(&buf, 0), None);
        buf[69] = 2; // major = 0x0002
        assert_eq!(find_next_magic(&buf, 64), Some(64));
    }

    #[test]
    fn flush_header_snapshot_is_informational_not_corruption() {
        // GD-001 / 新鲜录制实测形态：chunk 内部有 JVM flush 追加的头快照，
        // 快照自身的 chunkSize 字段写的是「自己的结束位置」（200 + 68 = 268）。
        // 必须归为信息，不得报「size 说谎」。
        let mut buf = header_bytes(2, 0, 300, 150, 80);
        buf.resize(200, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 268, 173, 80));
        buf.resize(300, 0);
        let (_, issues) = scan_chunks(&buf).unwrap();
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::HeaderSnapshot));
        assert!(!issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::UnexpectedMagic));
    }

    #[test]
    fn non_snapshot_magic_inside_chunk_still_flags_unexpected() {
        // 反证：区间内的魔数不是快照形态（字段不等于自身结束位置）⇒ 必须报警。
        let mut buf = header_bytes(2, 0, 300, 150, 80);
        buf.resize(200, 0);
        buf.extend_from_slice(&header_bytes(2, 0, 4096, 3000, 80));
        buf.resize(300, 0);
        let (_, issues) = scan_chunks(&buf).unwrap();
        assert!(issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::UnexpectedMagic));
        assert!(!issues
            .iter()
            .any(|i| i.kind == ChunkIssueKind::HeaderSnapshot));
    }
}
