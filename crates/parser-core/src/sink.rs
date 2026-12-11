//! 解析输出汇（JPA-07-004 §4.6、§13.1）。
//!
//! §4.6 的最后一句是本模块的存在理由：**解析器不得依赖某一种具体存储实现**。
//! 因此 IR 记录只能经 [`ParseSink`] 交给下游，`data-format` 里不出现任何
//! SQLite / 列式文件的写入代码（写库的 Sink 实装在 `data-access`）。
//!
//! 两条自定的硬纪律：
//!
//! - **`finish()` 之后拒绝再接收数据**：提交后再写入的批次不会被任何清单引用，
//!   静默丢弃等于丢数；这里直接返回 [`SinkError::Closed`] 让它必然暴露。
//! - **批次大小由 [`ParseOptions::batch_size`] 决定**，而不是解析器自己攒：
//!   攒批策略影响内存上界（§17.3）与恢复粒度（§5.3），必须是可配置项。

use jpa_kernel::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{ParseIssue, ParserError};
use crate::ir::ParsedRecord;
use crate::options::ParseOptions;
use crate::result::ParseMetadata;

/// Sink 侧错误（§4.6）。
///
/// 与 [`ParserError`] 分开是有意的：「解析失败」是输入的问题，「写入失败」是
/// 下游的问题，二者的重试策略与责任方不同，混在一起就没法判断该重跑还是该修库。
#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    /// 下游背压，稍后可重试（§4.6 允许 Sink 拒绝）
    #[error("下游暂时不可写入: {0}")]
    Backpressure(String),
    /// 批次被永久拒绝（schema 不符、记录非法等）
    #[error("下游拒绝该数据: {0}")]
    Rejected(String),
    /// 下游 IO/存储错误
    #[error("下游写入失败: {0}")]
    Storage(String),
    /// Sink 已 `finish()`，不得再写入
    #[error("Sink 已关闭，后续写入会被静默丢弃，已拒绝")]
    Closed,
}

impl SinkError {
    /// 是否值得重试（背压可重试，拒绝与关闭不可）。
    pub const fn is_retryable(&self) -> bool {
        matches!(self, SinkError::Backpressure(_))
    }

    /// 稳定的错误码标签，供报告与审计使用。
    pub const fn code(&self) -> &'static str {
        match self {
            SinkError::Backpressure(_) => "SINK_BACKPRESSURE",
            SinkError::Rejected(_) => "SINK_REJECTED",
            SinkError::Storage(_) => "SINK_STORAGE_FAILURE",
            SinkError::Closed => "SINK_CLOSED",
        }
    }
}

impl From<SinkError> for ParserError {
    fn from(error: SinkError) -> Self {
        ParserError::Sink(error.to_string())
    }
}

/// 一批解析结果（§4.6 `write_batch` 的入参）。
///
/// `sequence` 从 0 起单调递增，配合 [`ParseMetadata::processed_bytes`] 就是
/// §5.3 恢复所需的「已提交批次」标识——只靠偏移量无法判断某批是否落库。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedBatch {
    /// 批次序号（本次解析内单调递增）
    pub sequence: u64,
    /// 记录
    pub records: Vec<ParsedRecord>,
    /// 本批覆盖的起始字节偏移（能定位就必须定位，§19.2）
    #[serde(default)]
    pub first_offset: Option<u64>,
    /// 本批覆盖的结束字节偏移（不含）
    #[serde(default)]
    pub last_offset: Option<u64>,
    /// 产出时间
    pub produced_at: Timestamp,
}

impl ParsedBatch {
    /// 空批（记录稍后 push）。
    pub fn new(sequence: u64, at: Timestamp) -> Self {
        Self {
            sequence,
            records: Vec::new(),
            first_offset: None,
            last_offset: None,
            produced_at: at,
        }
    }

    /// 追加一条记录并跟踪字节区间。
    pub fn push(&mut self, record: ParsedRecord) {
        if let Some(offset) = record.source.byte_offset {
            self.first_offset.get_or_insert(offset);
            // 饱和加：本函数是四个解析器的共用出口，而 `byte_length` 在损坏输入
            // 上可以是文件里读到的极大声明值（P3 fuzz 的 parse_jfr 第二例：
            // chunk 声明大小 u64::MAX 进到这里直接 panic = attempt to add with
            // overflow）。汇聚点不得因上游的一条脏定位而崩；饱和后的区间仍大于
            // 任何合法文件长度，“越界”语义不变。
            let end = offset.saturating_add(record.source.byte_length.unwrap_or(0));
            self.last_offset = Some(self.last_offset.map_or(end, |prev| prev.max(end)));
        }
        self.records.push(record);
    }

    /// 记录条数。
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 是否为空批（空批不得写入 Sink——会让下游的批次数与行数对不上）。
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// 部分成功记录数。
    pub fn partial_count(&self) -> usize {
        self.records
            .iter()
            .filter(|record| record.is_partial())
            .count()
    }
}

/// 解析结果接收方（JPA-07-004 §4.6，四方法逐字对应）。
pub trait ParseSink: Send {
    /// 写入一批记录。
    fn write_batch(&mut self, batch: ParsedBatch) -> Result<(), SinkError>;

    /// 写入解析元数据（§19.1 的 12 项在此落库）。
    fn write_metadata(&mut self, metadata: ParseMetadata) -> Result<(), SinkError>;

    /// 写入一条问题（§15.2 问题需要独立留存，不能只留在内存报告里）。
    fn write_issue(&mut self, issue: ParseIssue) -> Result<(), SinkError>;

    /// 收尾提交。
    fn finish(&mut self) -> Result<(), SinkError>;
}

/// 只计数的 Sink：用于 `validate` 预演、开销测试与「丢弃但必须记账」的场景。
#[derive(Debug, Default)]
pub struct CountingSink {
    /// 已接收记录数
    pub records: u64,
    /// 已接收批次数
    pub batches: u64,
    /// 已接收问题数
    pub issues: u64,
    /// 是否已收尾
    pub finished: bool,
}

impl ParseSink for CountingSink {
    fn write_batch(&mut self, batch: ParsedBatch) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.records += batch.len() as u64;
        self.batches += 1;
        Ok(())
    }

    fn write_metadata(&mut self, _metadata: ParseMetadata) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        Ok(())
    }

    fn write_issue(&mut self, _issue: ParseIssue) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.issues += 1;
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        self.finished = true;
        Ok(())
    }
}

/// 内存 Sink：测试与小输入的落地端。
#[derive(Debug, Default)]
pub struct MemorySink {
    /// 已写入批次（原序保留）
    batches: Vec<ParsedBatch>,
    /// 已写入元数据（一次解析通常 1 条）
    metadata: Vec<ParseMetadata>,
    /// 已写入问题
    issues: Vec<ParseIssue>,
    /// 是否已收尾
    finished: bool,
}

impl MemorySink {
    /// 新建。
    pub fn new() -> Self {
        Self::default()
    }

    /// 全部记录（跨批拼接，保持写入顺序）。
    pub fn records(&self) -> Vec<&ParsedRecord> {
        self.batches
            .iter()
            .flat_map(|batch| &batch.records)
            .collect()
    }

    /// 记录总数。
    pub fn record_count(&self) -> usize {
        self.batches.iter().map(|batch| batch.len()).sum()
    }

    /// 部分成功记录数（§18.3 要求降级可见，测试直接断言它）。
    pub fn partial_count(&self) -> usize {
        self.batches.iter().map(|batch| batch.partial_count()).sum()
    }

    /// 批次切片。
    pub fn batches(&self) -> &[ParsedBatch] {
        &self.batches
    }

    /// 元数据切片。
    pub fn metadata(&self) -> &[ParseMetadata] {
        &self.metadata
    }

    /// 问题切片。
    pub fn issues(&self) -> &[ParseIssue] {
        &self.issues
    }

    /// 是否已收尾。
    pub const fn finished(&self) -> bool {
        self.finished
    }

    /// 按 `record_type` 过滤记录（报告与断言常用）。
    pub fn records_of_type(&self, record_type: &str) -> Vec<&ParsedRecord> {
        self.records()
            .into_iter()
            .filter(|record| record.record_type == record_type)
            .collect()
    }
}

impl ParseSink for MemorySink {
    fn write_batch(&mut self, batch: ParsedBatch) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        if batch.is_empty() {
            return Err(SinkError::Rejected(
                "空批次会让下游的批次数与行数对不上".to_string(),
            ));
        }
        self.batches.push(batch);
        Ok(())
    }

    fn write_metadata(&mut self, metadata: ParseMetadata) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.metadata.push(metadata);
        Ok(())
    }

    fn write_issue(&mut self, issue: ParseIssue) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.issues.push(issue);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        self.finished = true;
        Ok(())
    }
}

/// 攒批写入器：按 `options.batch_size` 自动 flush（解析器的唯一写出口）。
///
/// 存在的意义是把「flush 粒度」从解析器里剥离：解析器只管
/// [`push`](Self::push) 记录，取消/超限/收尾时由本类型保证「已攒但未写的部分
/// 要么写掉、要么显式丢弃并计数」，不会出现攒了 4000 条然后 OOM 退出就蒸发的情况。
#[derive(Debug)]
pub struct BatchWriter<'a, S: ParseSink + ?Sized> {
    sink: &'a mut S,
    options: &'a ParseOptions,
    buffer: ParsedBatch,
    /// 已提交批次数
    flushed: u64,
    /// 已提交记录数
    records_flushed: u64,
    /// 因错误被丢弃的记录数（计入 §18.3 的 failed）
    dropped: u64,
    next_sequence: u64,
}

impl<'a, S: ParseSink + ?Sized> BatchWriter<'a, S> {
    /// 绑定 Sink 与选项。
    pub fn new(sink: &'a mut S, options: &'a ParseOptions, at: Timestamp) -> Self {
        Self {
            sink,
            options,
            buffer: ParsedBatch::new(0, at),
            flushed: 0,
            records_flushed: 0,
            dropped: 0,
            next_sequence: 1,
        }
    }

    /// 当前批已攒条数。
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// 已提交批次数。
    pub const fn flushed(&self) -> u64 {
        self.flushed
    }

    /// 已提交记录数。
    pub const fn records_flushed(&self) -> u64 {
        self.records_flushed
    }

    /// 被丢弃记录数。
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 记一条被丢弃的记录（坏记录必须计数，不能 `continue` 了事）。
    pub fn mark_dropped(&mut self, count: u64) {
        self.dropped += count;
    }

    /// 追加一条记录，满批自动提交。
    pub fn push(&mut self, record: ParsedRecord, at: Timestamp) -> Result<(), ParserError> {
        self.buffer.push(record);
        if self.buffer.len() >= self.options.batch_size {
            self.flush(at)?;
        }
        Ok(())
    }

    /// 透传问题到 Sink（Sink 拒绝问题时不算解析失败，只降级）。
    pub fn write_issue(&mut self, issue: ParseIssue) -> Result<(), ParserError> {
        self.sink.write_issue(issue).map_err(Into::into)
    }

    /// 提交当前批；空批是 no-op。
    pub fn flush(&mut self, at: Timestamp) -> Result<(), ParserError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(&mut self.buffer, ParsedBatch::new(self.next_sequence, at));
        let count = batch.len() as u64;
        match self.sink.write_batch(batch) {
            Ok(()) => {
                self.flushed += 1;
                self.records_flushed += count;
                self.next_sequence += 1;
                Ok(())
            }
            Err(SinkError::Backpressure(_)) if self.options.allow_partial => {
                // 允许部分结果时把整批记为 dropped，让报告知道这段范围不可信
                self.dropped += count;
                Err(ParserError::Sink(
                    "下游背压，本批未写入（已计入丢弃记录数）".to_string(),
                ))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// 收尾：先 flush 尾批，再提交 Sink。尾批失败时必须报错而不是静默跳过。
    pub fn finish(mut self, metadata: ParseMetadata, at: Timestamp) -> Result<(), ParserError> {
        self.flush(at)?;
        self.sink.write_metadata(metadata)?;
        self.sink.finish()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{RecordQuality, SourceReference};
    use crate::result::ParseMetadata;
    use jpa_kernel::Timestamp;

    fn at() -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }

    fn record(index: u64, offset: u64) -> ParsedRecord {
        ParsedRecord::new(
            format!("rec-{index}"),
            SourceReference::native("src-1", "gclog", "0.1.0").with_bytes(offset, 10),
            "jdk.GarbageCollection",
            crate::ir::ParsedPayload::Log(crate::ir::LogPayload {
                message: "x".to_string(),
                ..Default::default()
            }),
            RecordQuality::verified(),
        )
    }

    #[test]
    fn batch_tracks_byte_span() {
        let mut batch = ParsedBatch::new(0, at());
        batch.push(record(0, 100));
        batch.push(record(1, 110));
        assert_eq!(batch.first_offset, Some(100));
        assert_eq!(batch.last_offset, Some(120));
        assert_eq!(batch.len(), 2);
    }

    #[test]
    fn closed_sink_refuses_late_writes_instead_of_dropping_them() {
        let mut sink = MemorySink::new();
        sink.finish().unwrap();
        let error = sink
            .write_batch(batch_with(1))
            .expect_err("finish 之后必须报错，不能静默丢数");
        assert_eq!(error.code(), "SINK_CLOSED");
        assert!(!error.is_retryable());
    }

    #[test]
    fn empty_batch_is_rejected() {
        let mut sink = MemorySink::new();
        let error = sink
            .write_batch(ParsedBatch::new(0, at()))
            .expect_err("空批次必须被拒绝");
        assert!(matches!(error, SinkError::Rejected(_)));
    }

    #[test]
    fn batch_writer_flushes_on_batch_size() {
        let mut sink = MemorySink::new();
        let options = ParseOptions {
            batch_size: 3,
            ..ParseOptions::default()
        };
        {
            let mut writer = BatchWriter::new(&mut sink, &options, at());
            for index in 0..7 {
                writer.push(record(index, index * 10), at()).unwrap();
            }
            assert_eq!(writer.flushed(), 2, "7 条按 3 一批应已提交 2 批");
            assert_eq!(writer.buffered(), 1, "尾批还在内存里");
            let metadata = ParseMetadata::started(
                "parse-1",
                "src-1",
                "gclog",
                "0.1.0",
                crate::descriptor::DataFormat::GcLog,
                100,
                at(),
            );
            writer.finish(metadata, at()).unwrap();
        }
        assert_eq!(sink.record_count(), 7);
        assert_eq!(sink.batches().len(), 3, "尾批必须在 finish 时被写出去");
        assert_eq!(sink.batches()[2].len(), 1);
        assert!(sink.finished());
        assert_eq!(sink.metadata().len(), 1);
    }

    #[test]
    fn dropped_records_are_counted_not_forgotten() {
        let mut sink = MemorySink::new();
        let options = ParseOptions::default();
        let mut writer = BatchWriter::new(&mut sink, &options, at());
        writer.mark_dropped(4);
        assert_eq!(writer.dropped(), 4);
        assert_eq!(writer.records_flushed(), 0);
    }

    fn batch_with(count: u64) -> ParsedBatch {
        let mut batch = ParsedBatch::new(0, at());
        for index in 0..count {
            batch.push(record(index, index));
        }
        batch
    }
}
