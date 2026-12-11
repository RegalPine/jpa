//! 多 chunk 编排（`JPA-09-004` §6.2 第 1/11 项、§6.3 边界样本）。
//!
//! 单个 chunk 的处理顺序严格照 `ChunkParser`：
//! `chunk 头 → metadata 事件 → 常量池（checkpoint 链）→ 事件区`。
//! 跨 chunk 状态只有两处，且都与参考实现一致：
//!
//! 1. **常量池跨 chunk 存活**（`ConstantLookup.previous/current`）：新 chunk 只填自己的
//!    checkpoint 块，链的回溯上界是**上一个 chunk 的 constantPoolOffset**；已在旧
//!    chunk 解析过的 key 沿用旧值（本实现记为 `PoolStats::cross_chunk_reuse`）。
//! 2. **metadata 每 chunk 各有一份**：`metadataId` 相同即视为复用（Java 会重建
//!    ParserFactory，我们只需重建类型表，故只上报是否变化）。
//!
//! 降级原则（§6.5）：某个 chunk 的 metadata 或常量池坏了，只让该 chunk 降级，
//! 其余 chunk 继续解；任何被跳过/失败的记录都进 [`DecodedFile::issues`] 计数，
//! 不允许「静默丢弃」。

use std::collections::BTreeMap;

use crate::event::{self, Event, EventStats};
use crate::header::{self, ChunkHeader, ChunkIssueKind};
use crate::metadata::{self, Metadata};
use crate::pools::Pools;
use crate::strings::EncodingStats;
use crate::timestamp::TimeConverter;
use crate::{Input, Result};

/// 单个 chunk 的处置结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkStatus {
    /// 头、metadata、常量池、事件区全部走通。
    Ok,
    /// `metadataPosition` 非法（0 或越界）：该 chunk 无法解出任何事件。
    NoMetadata,
    /// metadata 事件解析失败：该 chunk 跳过（事件依赖类型表）。
    MetadataFailed(String),
    /// checkpoint 链解析失败：仍以已有池解事件，标记为部分成功。
    PoolsFailed(String),
    /// 事件区未走完（说谎 size / 零 size / 头读失败），metadata 与池可用。
    EventsAborted(String),
}

impl ChunkStatus {
    pub fn is_ok(&self) -> bool {
        matches!(self, ChunkStatus::Ok)
    }

    /// 报告用的短标签：带失败原因的状态也只占一个词，原因另行输出。
    pub fn label(&self) -> &'static str {
        match self {
            ChunkStatus::Ok => "ok",
            ChunkStatus::NoMetadata => "no-metadata",
            ChunkStatus::MetadataFailed(_) => "metadata-failed",
            ChunkStatus::PoolsFailed(_) => "pools-failed",
            ChunkStatus::EventsAborted(_) => "events-aborted",
        }
    }

    /// 失败原因文本（`Ok` 为空串）。
    pub fn reason(&self) -> &str {
        match self {
            ChunkStatus::MetadataFailed(s)
            | ChunkStatus::PoolsFailed(s)
            | ChunkStatus::EventsAborted(s) => s.as_str(),
            _ => "",
        }
    }
}

/// 一个 chunk 的解码摘要（报告的 chunk 表一行）。
#[derive(Debug, Clone)]
pub struct ChunkReport {
    pub index: usize,
    pub absolute_start: usize,
    pub chunk_size: u64,
    pub major: u16,
    pub minor: u16,
    pub file_state: u8,
    pub flag_byte: u8,
    pub metadata_offset: u64,
    pub constant_pool_offset: u64,
    pub start_nanos: u64,
    pub duration_nanos: u64,
    pub start_ticks: u64,
    pub ticks_per_second: u64,
    pub finished: bool,
    pub final_chunk: bool,
    pub updating: bool,
    pub truncated: bool,
    pub metadata_id: Option<i64>,
    /// 本 chunk 的 metadataId 与上一 chunk 相同（类型表未变）。
    pub metadata_reused: bool,
    pub types: usize,
    pub event_types: usize,
    pub pool_blocks: u64,
    pub events: u64,
    pub event_bytes: u64,
    pub status: ChunkStatus,
}

impl ChunkReport {
    fn new(h: &ChunkHeader) -> Self {
        Self {
            index: h.index,
            absolute_start: h.absolute_start,
            chunk_size: h.chunk_size,
            major: h.major,
            minor: h.minor,
            file_state: h.file_state,
            flag_byte: h.flag_byte,
            metadata_offset: h.metadata_offset,
            constant_pool_offset: h.constant_pool_offset,
            start_nanos: h.start_nanos,
            duration_nanos: h.duration_nanos,
            start_ticks: h.start_ticks,
            ticks_per_second: h.ticks_per_second,
            finished: h.is_finished(),
            final_chunk: h.is_final_chunk(),
            updating: h.is_updating(),
            truncated: h.truncated,
            metadata_id: None,
            metadata_reused: false,
            types: 0,
            event_types: 0,
            pool_blocks: 0,
            events: 0,
            event_bytes: 0,
            status: ChunkStatus::Ok,
        }
    }
}

/// 解码过程中的非致命发现（致命结构问题走 [`Error`] 返回）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// 关联的 chunk 序号；扫描阶段的问题可为 `None`。
    pub chunk: Option<usize>,
    pub at: usize,
    pub kind: IssueKind,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    /// 扫描阶段：声明 size 与魔数位置冲突等（见 [`crate::header::ChunkIssueKind`]）。
    ScanSizeMismatch,
    ScanUnexpectedMagic,
    /// flush 头快照（正常形态，仅信息上报）。
    ScanHeaderSnapshot,
    ScanHeaderUnreadable,
    ScanNoMetadata,
    /// byte 64 == 255：头正在被 JVM 改写，字段不可信。
    UpdatingHeader,
    /// `fileState != 0`：非终态文件（录制中副本）。
    NotFinished,
    /// 末 chunk 的 `flagByte` bit1 未置且也没有任何「已到文件尾」证据：文件可能不完整。
    NoFinalFlag,
    /// 末 chunk `flagByte` bit1 未置，但 chunk 声明尾 == 文件尾且 `fileState == 0`：
    /// JDK 靠 `isLastChunk()`（`fileSize == absoluteChunkEnd`）判定末尾，该位不影响解析
    /// （GD-001 与新鲜录制均如此，见 §10），故仅信息说明。
    LastChunkBySize,
    MetadataFailed,
    PoolsFailed,
    EventsAborted,
    /// 常量池链回溯越出本 chunk 起点（多 chunk 文件的正常形态，仅计数）。
    PoolChainCarry,
    /// 某个非末 chunk 的 `flagByte` 置了 `MASK_FINAL_CHUNK`，但它后面还有字节。
    ///
    /// 单个合法录制不会在中间 chunk 上置该位（它表示「这是本次录制的最后一个
    /// chunk」），因此一旦命中就是「把两个各自完整的文件首尾相接」的直接字节证据。
    FinalChunkMidFile,
    /// 后一个 chunk 的 `startNanos` / `startTicks` 比前一个更小（时钟基准倒退）。
    ///
    /// 同一录制里这两个字段是**录制级**基准，逐 chunk 不变（C-17 实测两份头逐字段
    /// 相等）；单调递增的 tick 不可能往回走，因此倒退只能来自不同 JVM 的两次录制。
    ClockBaseRegression,
    /// 相邻两个 chunk 的 `metadataId` 相同但**类型表内容不同**。
    ///
    /// 一个合法录制里同一 `metadataId` 必定对应同一张表；命中即两个文件被拼在了一起
    /// （two.jfr 实测 `[1,1]` 且 `jdk.ActiveRecording` / `jdk.DirectBufferStatistics`
    /// 的 id 互换）。这正是 JDK `jfr summary` 在这种文件上把行归错类型的根因。
    MetadataIdCollision,
}

impl IssueKind {
    /// 信息性上报：参考实现（JDK）读同一字节会得到同样结论，不构成解析缺陷或损坏。
    /// 报告 §8 把问题行与信息行分开，避免污染损坏/异常计数。
    pub fn is_informational(&self) -> bool {
        matches!(
            self,
            IssueKind::ScanHeaderSnapshot | IssueKind::LastChunkBySize | IssueKind::PoolChainCarry
        )
    }
}

/// 解码选项。
#[derive(Debug, Clone)]
pub struct DecodeOptions {
    /// 事件总数上限（达到即停止，`EventStats::limit_reached` 置位）。
    pub event_limit: Option<usize>,
    /// 是否保留完整事件对象（大文件冒烟测试可关闭以省内存）。
    pub keep_events: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            event_limit: None,
            keep_events: true,
        }
    }
}

/// 一个 `.jfr` 文件的完整解码结果。
#[derive(Debug, Default)]
pub struct DecodedFile {
    pub file_size: usize,
    pub chunks: Vec<ChunkReport>,
    pub events: Vec<Event>,
    /// 全文件累计（各 chunk merge 后）。
    pub stats: EventStats,
    pub pools: Pools,
    pub issues: Vec<Issue>,
    /// 各 chunk 解析出的 metadataId（顺序）。
    ///
    /// **不得拿相邻相等当作「类型表未变」**：id 是录制内编号，两份录制的首 chunk
    /// 都是 1。真正的复用判定看 [`DecodedFile::metadata_table_digests`]。
    pub metadata_ids: Vec<i64>,
    /// 各 chunk 类型表的内容摘要（只在该 chunk 的 metadata 解出来时追加，与
    /// `metadata_ids` 同长）。
    pub metadata_table_digests: Vec<u64>,
    /// 类型表里出现过的字符串编码分布（metadata 池 + 字段值合计）。
    pub string_stats: EncodingStats,
    /// 事件名 → 出现次数（跨 type id 合并，报告主视图）。
    pub event_names: BTreeMap<String, u64>,
    /// 每个 chunk 的 `TimeConverter::divisor`（tps < 1e9 时为 0，见 timestamp.rs）。
    pub divisors: Vec<i64>,
}

impl DecodedFile {
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub fn ok_chunks(&self) -> usize {
        self.chunks.iter().filter(|c| c.status.is_ok()).count()
    }

    /// 事件字节自洽率（§6.4 第 4 层核心指标；期望 1.0）。
    pub fn size_self_consistency(&self) -> f64 {
        self.stats.size_self_consistency()
    }

    pub fn walk_completed(&self) -> bool {
        self.stats.walk_completed()
    }

    /// 未知/非事件/失败三类合计：这些都不进 `stats.total`，但必须可见。
    pub fn unsupported_total(&self) -> u64 {
        self.stats.unsupported_total()
    }

    /// 是否出现「chunk 级不可用」（metadata 或头失败）。
    pub fn failed_chunks(&self) -> usize {
        self.chunks
            .iter()
            .filter(|c| {
                matches!(
                    c.status,
                    ChunkStatus::NoMetadata | ChunkStatus::MetadataFailed(_)
                )
            })
            .count()
    }

    pub fn issue_count(&self, kind: IssueKind) -> usize {
        self.issues.iter().filter(|i| i.kind == kind).count()
    }

    /// 事件数最多的前 `n` 个**类型名**（与 `jfr summary` 同口径：按名汇总全文件）。
    ///
    /// `by_type` 的 key 是 `(chunk, type id)`，同一类型名在不同 chunk 可以有多个 id
    /// （two.jfr 实测 `jdk.ActiveSetting` = 1478 + 1506），因此这里按名合并，
    /// 返回的代表 id 取最小值；逐 (chunk,id) 明细仍直接读 `stats.by_type`。
    pub fn top_types(&self, n: usize) -> Vec<(u64, String, u64, u64)> {
        let mut order: Vec<String> = Vec::new();
        let mut agg: Vec<(u64, u64, u64)> = Vec::new(); // (代表 id, events, bytes)
        for ((_, id), c) in &self.stats.by_type {
            match order.iter().position(|nm| nm == &c.name) {
                Some(i) => {
                    agg[i].0 = agg[i].0.min(*id);
                    agg[i].1 += c.events;
                    agg[i].2 += c.bytes;
                }
                None => {
                    order.push(c.name.clone());
                    agg.push((*id, c.events, c.bytes));
                }
            }
        }
        let mut v: Vec<(u64, String, u64, u64)> = order
            .into_iter()
            .zip(agg)
            .map(|(name, (id, e, b))| (id, name, e, b))
            .collect();
        v.sort_by(|a, b| (b.2, b.3).cmp(&(a.2, a.3)).then_with(|| a.1.cmp(&b.1)));
        v.truncate(n);
        v
    }
}

fn note_scan_issues(issues: &mut Vec<Issue>, scan: &[crate::header::ChunkIssue]) {
    for s in scan {
        let kind = match s.kind {
            ChunkIssueKind::SizeMismatch => IssueKind::ScanSizeMismatch,
            ChunkIssueKind::UnexpectedMagic => IssueKind::ScanUnexpectedMagic,
            ChunkIssueKind::HeaderSnapshot => IssueKind::ScanHeaderSnapshot,
            ChunkIssueKind::HeaderUnreadable => IssueKind::ScanHeaderUnreadable,
            ChunkIssueKind::NoMetadata => IssueKind::ScanNoMetadata,
        };
        issues.push(Issue {
            chunk: None,
            at: s.at,
            kind,
            detail: s.detail.clone(),
        });
    }
}

/// 解码一个 `.jfr` 字节缓冲（调用方负责读文件；PoC 用 `std::fs::read`）。
///
/// 只有在**连一个 chunk 头都读不出来**时返回 `Err`；此后所有问题都以
/// [`ChunkStatus`] / [`Issue`] 的形式降级上报。
pub fn decode_file(buf: &[u8], opts: &DecodeOptions) -> Result<DecodedFile> {
    let (headers, scan_issues) = header::scan_chunks(buf)?;
    let mut out = DecodedFile {
        file_size: buf.len(),
        pools: Pools::default(),
        ..Default::default()
    };
    note_scan_issues(&mut out.issues, &scan_issues);

    let mut pools = Pools::default();
    let mut last_metadata_id: Option<i64> = None;
    let mut last_table_digest: Option<u64> = None;
    // 跨 chunk 形态判定的基准（FINAL_CHUNK 位置、时钟基准单调性）。
    let mut prev_header: Option<&crate::header::ChunkHeader> = None;

    for h in &headers {
        let mut rep = ChunkReport::new(h);
        if rep.updating {
            out.issues.push(Issue {
                chunk: Some(rep.index),
                at: h.absolute_start + crate::OFF_FILE_STATE,
                kind: IssueKind::UpdatingHeader,
                detail: "byte 64 = 255（UPDATING_CHUNK_HEADER）：头字段不可信".into(),
            });
        }
        if !rep.finished {
            out.issues.push(Issue {
                chunk: Some(rep.index),
                at: h.absolute_start + crate::OFF_FILE_STATE,
                kind: IssueKind::NotFinished,
                detail: format!("fileState={}", h.file_state),
            });
        }
        // 实测：GD-001 与新鲜录制（JDK 21, duration=6s, settings=default）末 chunk 均为
        // flagByte=0x01 ⇒ MASK_FINAL_CHUNK 未置，而 JDK 自己读同一位也得 finalChunk=false。
        // 因此该位绝不作遍历终止条件；只在「既没置位、又看不到文件尾证据」时计为问题。
        if rep.index + 1 == headers.len() && !rep.final_chunk {
            let ends_at_eof = rep.finished && h.absolute_end(buf.len()) == buf.len();
            out.issues.push(Issue {
                chunk: Some(rep.index),
                at: h.absolute_start + crate::FLAG_BYTE_POSITION,
                kind: if ends_at_eof { IssueKind::LastChunkBySize } else { IssueKind::NoFinalFlag },
                detail: if ends_at_eof {
                    format!(
                        "末 chunk flagByte=0x{:02x} 未置 MASK_FINAL_CHUNK，但 fileState=0 且声明尾 == 文件大小 {} ⇒ JDK isLastChunk() 同样判末尾（信息）",
                        h.flag_byte, buf.len()
                    )
                } else {
                    format!("末 chunk flagByte=0x{:02x} 未置 MASK_FINAL_CHUNK", h.flag_byte)
                },
            });
        }

        // 拼接两个各自完整的文件时，前一个文件的末 chunk 仍带着 FINAL_CHUNK 位，
        // 而它后面还有字节。这是比「时钟倒退」更硬的字节证据，单独上报。
        if rep.final_chunk && rep.index + 1 != headers.len() {
            out.issues.push(Issue {
                chunk: Some(rep.index),
                at: h.absolute_start + crate::FLAG_BYTE_POSITION,
                kind: IssueKind::FinalChunkMidFile,
                detail: format!(
                    "chunk #{} flagByte=0x{:02x} 已置 MASK_FINAL_CHUNK，但声明尾 {} < 文件大小 {} ⇒ 后面还有数据",
                    rep.index, h.flag_byte, h.absolute_start + h.chunk_size as usize, buf.len()
                ),
            });
        }
        if let Some(p) = prev_header {
            let back_nanos = h.start_nanos < p.start_nanos;
            let back_ticks = h.start_ticks < p.start_ticks;
            if back_nanos || back_ticks {
                let dn = (p.start_nanos as i128 - h.start_nanos as i128).max(0) as u128;
                let dt = (p.start_ticks as i128 - h.start_ticks as i128).max(0) as u128;
                out.issues.push(Issue {
                    chunk: Some(rep.index),
                    at: h.absolute_start + crate::OFF_START_NANOS,
                    kind: IssueKind::ClockBaseRegression,
                    detail: format!(
                        "chunk #{} 相对 chunk #{} {}{} ⇒ 两次不同录制被拼进同一文件（非法），事件绝对时间会跳出时间轴",
                        rep.index,
                        p.index,
                        if back_nanos { format!("startNanos 倒退 {dn} ns；") } else { String::new() },
                        if back_ticks { format!("startTicks 倒退 {dt}") } else { String::new() }
                    ),
                });
            }
        }
        prev_header = Some(h);

        let end = h.absolute_end(buf.len());
        let md_at = match h.absolute_md(buf.len()) {
            Some(at) => at,
            None => {
                rep.status = ChunkStatus::NoMetadata;
                out.chunks.push(rep);
                continue;
            }
        };
        let md = match parse_metadata_at(buf, md_at, end) {
            Ok(m) => m,
            Err(e) => {
                rep.status = ChunkStatus::MetadataFailed(e.to_string());
                out.issues.push(Issue {
                    chunk: Some(rep.index),
                    at: md_at,
                    kind: IssueKind::MetadataFailed,
                    detail: e.to_string(),
                });
                out.chunks.push(rep);
                continue;
            }
        };
        rep.metadata_id = Some(md.metadata_id);
        // 复用只能按表内容判定：metadataId 相等在拼接文件上会误判（two.jfr [1,1]）。
        let digest = md.table_digest();
        rep.metadata_reused = last_table_digest == Some(digest);
        if last_metadata_id == Some(md.metadata_id) && last_table_digest.is_none_or(|d| d != digest)
        {
            out.issues.push(Issue {
                chunk: Some(rep.index),
                at: md_at,
                kind: IssueKind::MetadataIdCollision,
                detail: format!(
                    "chunk #{} 与前一 chunk 同称 metadataId={} 但类型表摘要 {:016x} ≠ {:016x} ⇒ 不同录制的表撞了同一个 id",
                    rep.index,
                    md.metadata_id,
                    last_table_digest.unwrap_or(0),
                    digest
                ),
            });
        }
        last_metadata_id = Some(md.metadata_id);
        last_table_digest = Some(digest);
        rep.types = md.types.len();
        rep.event_types = md.event_ids.len();
        out.metadata_ids.push(md.metadata_id);
        out.metadata_table_digests.push(digest);
        out.string_stats.merge(&md.string_stats);

        // 常量池：跨 chunk 存活，epoch = chunk 序号
        pools.begin_chunk(rep.index as u32);
        let blocks = match pools.fill(buf, h, &md) {
            Ok(b) => b,
            Err(e) => {
                out.issues.push(Issue {
                    chunk: Some(rep.index),
                    at: h.absolute_cp(buf.len()).unwrap_or(h.absolute_start),
                    kind: IssueKind::PoolsFailed,
                    detail: e.to_string(),
                });
                rep.status = ChunkStatus::PoolsFailed(e.to_string());
                // 不 continue：已有池仍能解事件，缺失项以 UnresolvedRef 形式留证
                Vec::new()
            }
        };
        rep.pool_blocks = blocks.len() as u64;
        pools.resolve_pending();

        let conv = TimeConverter::new(h, &md);
        out.divisors.push(conv.divisor);
        let remaining = opts.event_limit.map(|n| n.saturating_sub(out.events.len()));
        let mut cstats = EventStats::default();
        let evs = event::collect_chunk_events(buf, h, &md, &pools, &conv, remaining, &mut cstats);
        rep.events = evs.len() as u64;
        rep.event_bytes = cstats.bytes_consumed();
        if !cstats.walk_completed() && !cstats.limit_reached {
            let detail = format!(
                "overrun={} zeroSize={} headerErrors={}",
                cstats.overrun, cstats.zero_size_events, cstats.header_errors
            );
            if !matches!(rep.status, ChunkStatus::PoolsFailed(_)) {
                rep.status = ChunkStatus::EventsAborted(detail.clone());
            }
            out.issues.push(Issue {
                chunk: Some(rep.index),
                at: h.event_start(),
                kind: IssueKind::EventsAborted,
                detail,
            });
        }
        for e in &evs {
            *out.event_names.entry(e.type_name.clone()).or_insert(0) += 1;
        }
        out.stats.merge(&cstats);
        if opts.keep_events {
            out.events.extend(evs);
        }
        out.chunks.push(rep);
    }

    out.pools = pools;
    Ok(out)
}

/// 在指定偏移解 metadata 事件（独立成函数便于 golden 层复用）。
pub fn parse_metadata_at(buf: &[u8], at: usize, end: usize) -> Result<Metadata> {
    let mut input = Input::window(buf, at, end);
    metadata::parse_metadata_event(&mut input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pools::synthetic_header;
    use crate::reader::encode_varlong as vi;
    use crate::value::Value;

    /// 一个 chunk：头 + 事件区 + metadata + 一块 checkpoint。
    struct ChunkParts {
        events: Vec<u8>,
        md: Vec<u8>,
        pools: Vec<u8>,
    }

    impl ChunkParts {
        fn build(&self) -> Vec<u8> {
            let md_at = crate::HEADER_SIZE + self.events.len();
            let cp_at = md_at + self.md.len();
            let size = cp_at + self.pools.len();
            let mut out = synthetic_header(size as u64, cp_at as u64, md_at as u64);
            out.extend_from_slice(&self.events);
            out.extend_from_slice(&self.md);
            out.extend_from_slice(&self.pools);
            out
        }
    }

    /// 把 metadata 测试层的合成事件体补上**真实 size**（那边写的是 0 占位）。
    ///
    /// 必要性：JFR 的事件区是「size 前缀记录平铺」，metadata 事件也在同一平铺里；
    /// size=0 会让遍历按 [`Error::ZeroEventSize`] 中断（与 JDK 一致）。
    fn md_record() -> Vec<u8> {
        let all = metadata::synthetic_metadata_event();
        let rest = &all[1..]; // 丢掉 1 字节的 size 占位
        let mut n = 1usize;
        loop {
            let enc = vi((rest.len() + n) as i64);
            if enc.len() == n {
                let mut out = enc;
                out.extend_from_slice(rest);
                return out;
            }
            n = enc.len();
        }
    }

    fn s_utf8(s: &str) -> Vec<u8> {
        let mut v = vec![3u8];
        v.extend_from_slice(&vi(s.len() as i64));
        v.extend_from_slice(s.as_bytes());
        v
    }

    /// 一块 checkpoint：池类型 `pid`，条目值由调用方给原始字节。
    fn cp_block(pid: u64, entries: &[(u64, Vec<u8>)], delta: i64, flush: bool) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&vi(crate::CHECKPOINT_TYPE_ID as i64));
        body.extend_from_slice(&vi(1_000)); // timestamp
        body.extend_from_slice(&vi(0)); // duration
        body.extend_from_slice(&vi(delta));
        body.push(if flush { 1 } else { 0 });
        body.extend_from_slice(&vi(1)); // poolCount
        body.extend_from_slice(&vi(pid as i64));
        body.extend_from_slice(&vi(entries.len() as i64));
        for (k, v) in entries {
            body.extend_from_slice(&vi(*k as i64));
            body.extend_from_slice(v);
        }
        let mut out = vi((body.len() + vi(body.len() as i64).len()) as i64);
        out.extend_from_slice(&body);
        out
    }

    /// jdk.TestEvent(id=100, hasDuration) 的一条事件：payload 只剩 cause(String,池引用)
    fn event_100(ticks: i64, dur: i64, cause_key: i64) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&vi(ticks));
        body.extend_from_slice(&vi(dur));
        body.extend_from_slice(&vi(cause_key));
        let mut out = vi((body.len() + 2) as i64);
        out.extend_from_slice(&vi(100));
        out.extend_from_slice(&body);
        debug_assert_eq!(out.len(), body.len() + 2);
        out
    }

    fn parts(events: Vec<u8>) -> ChunkParts {
        ChunkParts {
            events,
            md: md_record(),
            pools: cp_block(2, &[(5, s_utf8("external"))], 0, false),
        }
    }

    #[test]
    fn empty_buffer_is_fatal_error() {
        let e = decode_file(&[], &DecodeOptions::default()).unwrap_err();
        assert_eq!(e, crate::Error::Empty);
    }

    #[test]
    fn single_chunk_decodes_events_pools_and_metadata() {
        let file = parts(event_100(1_000, 10, 5)).build();
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert_eq!(d.chunk_count(), 1);
        assert!(d.chunks[0].status.is_ok(), "{:?}", d.chunks[0].status);
        assert_eq!(d.chunks[0].metadata_id, Some(7));
        assert_eq!(d.chunks[0].types, 4);
        assert_eq!(d.chunks[0].event_types, 1);
        assert_eq!(d.chunks[0].pool_blocks, 1);
        assert_eq!(d.stats.total, 1);
        assert_eq!(d.events.len(), 1);
        // 池里 key=5 → 42 必须可用（cause 是 java.lang.String 池，值为 long 用例故意不匹配，
        // 因此这里断言的是「引用被消解」而不是「类型正确」）
        assert_eq!(d.events[0].type_name, "jdk.TestEvent");
        assert!(d.events[0].size_ok);
        assert_eq!(d.size_self_consistency(), 1.0);
        assert!(d.walk_completed());
        assert_eq!(d.issue_count(IssueKind::PoolsFailed), 0);
        // checkpoint 里的 (typeId=2, key=5) 必须已进池，且事件里的引用能查到值
        assert_eq!(d.pools.value(2, 5), Some(&Value::Str("external".into())));
        assert_eq!(
            d.events[0].get("cause"),
            Some(&Value::Str("external".into())),
            "cause 是 java.lang.String 池引用，填充后应被消解"
        );
        assert_eq!(d.stats.with_unresolved, 0, "池已填充 ⇒ 引用应被消解");
        assert_eq!(d.stats.skipped_metadata, 1, "metadata 事件也在同一平铺流里");
        assert_eq!(d.stats.skipped_checkpoint, 1);
    }

    #[test]
    fn multi_chunk_file_walks_every_chunk() {
        let mut file = parts(event_100(1_000, 10, 5)).build();
        let second = parts(event_100(2_000, 20, 5)).build();
        file.extend_from_slice(&second);
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert_eq!(d.chunk_count(), 2);
        assert_eq!(d.chunks[1].absolute_start, file.len() - second.len());
        assert_eq!(d.stats.total, 2);
        assert_eq!(d.events.len(), 2);
        assert!(d.chunks[1].metadata_reused, "同 metadataId=7 应标记复用");
        assert_eq!(
            d.metadata_table_digests,
            vec![d.metadata_table_digests[0]; 2],
            "同一张表 ⇒ 摘要相等"
        );
        assert_eq!(d.issue_count(IssueKind::MetadataIdCollision), 0);
        assert_eq!(d.metadata_ids, vec![7, 7]);
        // 同 key 在新 chunk 重复出现：沿用旧值（ConstantLookup.previous 语义）
        assert_eq!(d.pools.stats.cross_chunk_reuse, 1);
        assert!(d.ok_chunks() == 2, "{:?}", d.chunks);
        // 同一时钟基准、中间 chunk 未置 FINAL_CHUNK ⇒ 两项新检查不得误报
        assert_eq!(d.issue_count(IssueKind::FinalChunkMidFile), 0);
        assert_eq!(d.issue_count(IssueKind::ClockBaseRegression), 0);
    }

    #[test]
    fn same_metadata_id_with_different_table_is_a_collision() {
        // two.jfr 的真实形态：两个 chunk 都声称 metadataId=7，但类型表内容不同。
        // 旧实现拿「相邻 metadataId 相等」当作「类型表未变」，在这种文件上会误标复用。
        let mut file = parts(event_100(1_000, 10, 5)).build();
        let mut second = parts(event_100(2_000, 20, 5)).build();
        let old = b"jdk.TestEvent"; // 池里的类型名，13 字节
        let at = second
            .windows(old.len())
            .position(|w| w == old)
            .expect("合成 metadata 里必须有这个类型名");
        // 同长度改名字：不动任何长度字段，metadataId 仍为 7，但表内容变了
        second[at..at + old.len()].copy_from_slice(b"jdk.TestEvenu");
        file.extend_from_slice(&second);

        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert_eq!(d.metadata_ids, vec![7, 7], "两份 metadata 都声称 id=7");
        assert_eq!(d.metadata_table_digests.len(), 2, "摘要表必须与 ids 同长");
        assert_ne!(
            d.metadata_table_digests[0], d.metadata_table_digests[1],
            "表内容不同 ⇒ 摘要必须不同"
        );
        assert!(!d.chunks[1].metadata_reused, "同 id 不同表不得判为复用");
        assert_eq!(
            d.issue_count(IssueKind::MetadataIdCollision),
            1,
            "{:?}",
            d.issues
        );
        assert_eq!(d.stats.total, 2, "不得影响事件读取");
    }

    #[test]
    fn concatenated_recordings_are_reported_as_structural_issues() {
        // two.jfr 的真实形态复制：前一个 chunk 已置 MASK_FINAL_CHUNK（实测 flagByte=0x03）
        // 而后面的 chunk 来自另一次录制（startNanos 倒退 506 s）。
        let mut file = parts(event_100(1_000, 10, 5)).build();
        let mut second = parts(event_100(2_000, 20, 5)).build();
        file[crate::FLAG_BYTE_POSITION] |= crate::MASK_FINAL_CHUNK;
        let back_nanos: u64 = 506_325_199_000;
        let sn = 1_700_000_000_000_000_000u64 - back_nanos;
        second[crate::OFF_START_NANOS..crate::OFF_START_NANOS + 8]
            .copy_from_slice(&sn.to_be_bytes());
        let st = 277_916_667u64 - 271_400_417;
        second[crate::OFF_START_TICKS..crate::OFF_START_TICKS + 8]
            .copy_from_slice(&st.to_be_bytes());
        file.extend_from_slice(&second);

        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        // FINAL_CHUNK 从不终止遍历（GD-001 实测），两个 chunk 仍应全部解出
        assert_eq!(d.chunk_count(), 2);
        assert_eq!(d.stats.total, 2, "置位不得影响事件读取");
        assert_eq!(
            d.issue_count(IssueKind::FinalChunkMidFile),
            1,
            "{:?}",
            d.issues
        );
        assert_eq!(
            d.issue_count(IssueKind::ClockBaseRegression),
            1,
            "{:?}",
            d.issues
        );
        // 两者都是实质问题，不得归入信息类（否则 corpora / 报告会把非法拼接当成正常）
        assert!(!IssueKind::FinalChunkMidFile.is_informational());
        assert!(!IssueKind::ClockBaseRegression.is_informational());
        let f = d
            .issues
            .iter()
            .find(|i| i.kind == IssueKind::FinalChunkMidFile)
            .unwrap();
        assert_eq!(f.chunk, Some(0));
        assert!(f.detail.contains("后面还有数据"), "{}", f.detail);
        let c = d
            .issues
            .iter()
            .find(|i| i.kind == IssueKind::ClockBaseRegression)
            .unwrap();
        assert_eq!(c.chunk, Some(1));
        assert!(c.detail.contains(&back_nanos.to_string()), "{}", c.detail);
        assert!(c.detail.contains("startTicks 倒退"), "{}", c.detail);
    }

    #[test]
    fn missing_metadata_position_degrades_only_that_chunk() {
        let good = parts(event_100(1_000, 10, 5)).build();
        // 第二个 chunk：md 偏移写成 0 ⇒ 无 metadata，事件一律解不出
        let mut bad = synthetic_header(good.len() as u64, crate::HEADER_SIZE as u64, 0);
        bad.extend_from_slice(&event_100(1, 1, 1));
        let mut file = good.clone();
        file.extend_from_slice(&bad);
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert_eq!(d.chunk_count(), 2);
        assert_eq!(d.failed_chunks(), 1);
        assert_eq!(d.chunks[0].status, ChunkStatus::Ok);
        assert_eq!(d.chunks[1].status, ChunkStatus::NoMetadata);
        assert_eq!(d.stats.total, 1, "坏 chunk 不得拖累好 chunk");
        assert_eq!(d.issue_count(IssueKind::ScanNoMetadata), 1);
    }

    #[test]
    fn garbage_metadata_event_is_reported_not_panicked() {
        let mut p = parts(event_100(1_000, 10, 5));
        p.md = vec![0xFF; 24]; // 池大小读出来就是天文数字
        let file = p.build();
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert!(matches!(d.chunks[0].status, ChunkStatus::MetadataFailed(_)));
        assert_eq!(d.stats.total, 0);
        assert_eq!(d.issue_count(IssueKind::MetadataFailed), 1);
    }

    #[test]
    fn pool_failure_still_decodes_events_with_unresolved_refs() {
        let mut p = parts(event_100(1_000, 10, 5));
        p.pools = vec![0x80, 0x80, 0x80]; // checkpoint 头读不出合法 size
        let file = p.build();
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert!(matches!(d.chunks[0].status, ChunkStatus::PoolsFailed(_)));
        assert_eq!(d.stats.total, 1, "池坏掉不得让事件消失");
        assert_eq!(d.issue_count(IssueKind::PoolsFailed), 1);
        assert!(d.stats.with_unresolved + d.stats.field_stats.unresolved_refs >= 1);
    }

    #[test]
    fn event_limit_stops_walk_and_is_visible() {
        let mut evs = Vec::new();
        for i in 0..5 {
            evs.extend_from_slice(&event_100(1_000 + i, 10, 5));
        }
        let file = parts(evs).build();
        let d = decode_file(
            &file,
            &DecodeOptions {
                event_limit: Some(2),
                keep_events: true,
            },
        )
        .unwrap();
        assert_eq!(d.events.len(), 2);
        assert!(d.stats.limit_reached, "命中上限必须上报");
        assert!(!d.walk_completed(), "未走完事件区就是未完整");
    }

    #[test]
    fn keep_events_false_keeps_counters_only() {
        let file = parts(event_100(1_000, 10, 5)).build();
        let d = decode_file(
            &file,
            &DecodeOptions {
                event_limit: None,
                keep_events: false,
            },
        )
        .unwrap();
        assert!(d.events.is_empty());
        assert_eq!(d.stats.total, 1, "丢对象不丢计数");
    }

    #[test]
    fn last_chunk_without_final_flag_is_flagged() {
        // GD-001 实测形态：fileState=0、flagByte=1 ⇒ bit1 未置，但声明尾 == 文件尾
        // ⇒ 按 JDK `isLastChunk()` 这仍是完整末尾，只作信息上报（不判损坏）。
        let p = parts(event_100(1_000, 10, 5));
        let file = p.build();
        let mut f = file;
        f[crate::FLAG_BYTE_POSITION] = 1;
        let d = decode_file(&f, &DecodeOptions::default()).unwrap();
        assert_eq!(d.issue_count(IssueKind::LastChunkBySize), 1);
        assert_eq!(d.issue_count(IssueKind::NoFinalFlag), 0);
        assert_eq!(d.stats.total, 1, "该位只上报不拦截");
        assert!(!d.chunks[0].final_chunk);
    }

    #[test]
    fn unfinished_chunk_without_final_flag_is_a_problem() {
        // 反例：声明尾没到文件尾（或 fileState != 0）⇒ 末尾证据缺失，NoFinalFlag 仍计问题。
        let p = parts(event_100(1_000, 10, 5));
        let mut f = p.build();
        f[crate::OFF_FILE_STATE] = 3;
        f.extend_from_slice(&[0u8; 8]);
        let d = decode_file(&f, &DecodeOptions::default()).unwrap();
        assert_eq!(d.issue_count(IssueKind::NoFinalFlag), 1);
        assert_eq!(d.issue_count(IssueKind::LastChunkBySize), 0);
    }

    #[test]
    fn top_types_sorts_by_events_then_bytes() {
        let mut evs = Vec::new();
        for i in 0..3 {
            evs.extend_from_slice(&event_100(1_000 + i, 10, 5));
        }
        let file = parts(evs).build();
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        let top = d.top_types(10);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0], (100, "jdk.TestEvent".into(), 3, 3 * 6));
        assert_eq!(d.event_names["jdk.TestEvent"], 3);
    }
}
