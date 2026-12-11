//! 测试专用：合成**可解码**的 JFR chunk。
//!
//! 这些助手原先写在 `native/decode.rs` 的 `#[cfg(test)] mod tests` 里，只有解码器
//! 自己造得出文件。但记录层（[`crate::native::records`]）与 crate 根的端到端用例
//! （`unsupported_event_schema_is_recorded_not_dropped`）同样需要「结构合法、但类型表
//! 里查不到某个 type id」的输入，提到模块级共用一份，避免第二份字节布局写法——两份
//! 写法迟早漂移，而漂移会让「测试通过」与「真实文件」脱钩。
//!
//! # 类型表事实
//!
//! metadata 由 [`crate::native::metadata::synthetic_metadata_event`] 生成，其中
//! **只有 `jdk.TestEvent`（type id 100）是事件类型**；`java.lang.Thread`（10）存在但
//! 非事件，`long`/`double` 是简单类型。因此：
//!
//! * 写 `type_id = 100` ⇒ 正常事件；
//! * 写 `type_id = 10` ⇒ 计入 `not_an_event`；
//! * 写其它 id（如 777）⇒ 计入 `unknown_type_ids`，跳过但按声明 size 继续平铺。

use crate::native::constant_pool::synthetic_header;
use crate::native::metadata;
use crate::native::reader::encode_varlong as vi;

/// 一个 chunk：头 + 事件区 + metadata + 一块 checkpoint 常量池。
pub(crate) struct ChunkParts {
    pub events: Vec<u8>,
    pub md: Vec<u8>,
    pub pools: Vec<u8>,
}

impl ChunkParts {
    pub fn build(&self) -> Vec<u8> {
        let md_at = crate::native::HEADER_SIZE + self.events.len();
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
/// size=0 会让遍历按 [`crate::native::Error::ZeroEventSize`] 中断（与 JDK 一致）。
pub(crate) fn md_record() -> Vec<u8> {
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

/// UTF-8 字符串编码（编码号 3）。
pub(crate) fn s_utf8(s: &str) -> Vec<u8> {
    let mut v = vec![3u8];
    v.extend_from_slice(&vi(s.len() as i64));
    v.extend_from_slice(s.as_bytes());
    v
}

/// 一块 checkpoint：池类型 `pid`，条目值由调用方给原始字节。
pub(crate) fn cp_block(pid: u64, entries: &[(u64, Vec<u8>)], delta: i64, flush: bool) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&vi(crate::native::CHECKPOINT_TYPE_ID as i64));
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

/// `jdk.TestEvent(id=100, hasDuration)` 的一条事件：payload 只剩 cause(String,池引用)。
pub(crate) fn event_100(ticks: i64, dur: i64, cause_key: i64) -> Vec<u8> {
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

/// 与 [`event_100`] 同结构但 type id 可指定的事件（造「类型表查不到」的记录用）。
///
/// `type_id` 必须仍占 1 字节 varint（0..=127），否则声明 size 与实际字节会失配，
/// 用例就先踩到自己造的尺寸坑上而不是在测解码器。
pub(crate) fn event_with_type(type_id: i64, ticks: i64, dur: i64, cause_key: i64) -> Vec<u8> {
    assert!(
        (0..=127).contains(&type_id),
        "type_id {type_id} 需要多字节 varint，声明 size 会失配"
    );
    let mut body = Vec::new();
    body.extend_from_slice(&vi(ticks));
    body.extend_from_slice(&vi(dur));
    body.extend_from_slice(&vi(cause_key));
    let mut out = vi((body.len() + 2) as i64);
    out.extend_from_slice(&vi(type_id));
    out.extend_from_slice(&body);
    out
}

/// 默认夹具：一条正常事件 + metadata + 一块含 `pid=2` 条目的 checkpoint 池。
pub(crate) fn parts(events: Vec<u8>) -> ChunkParts {
    ChunkParts {
        events,
        md: md_record(),
        pools: cp_block(2, &[(5, s_utf8("external"))], 0, false),
    }
}

/// 把多条事件拼进同一个 chunk 并建成文件字节。
pub(crate) fn file_of(events: &[Vec<u8>]) -> Vec<u8> {
    let mut flat = Vec::new();
    for e in events {
        flat.extend_from_slice(e);
    }
    parts(flat).build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::decode::{decode_file, DecodeOptions};

    /// 夹具自检：合成出来的必须是「解码器认账」的文件，
    /// 否则任何用它做的负例都可能因为夹具本身坏掉而假通过。
    #[test]
    fn synthesized_chunk_is_decodable_and_declares_one_event_type() {
        let file = file_of(&[event_100(1_000, 10, 5)]);
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert_eq!(d.chunk_count(), 1);
        assert!(d.chunks[0].status.is_ok(), "{:?}", d.chunks[0].status);
        assert_eq!(d.stats.total, 1);
        assert_eq!(d.stats.unknown_types, 0);
        assert_eq!(d.stats.not_an_event, 0);
        assert!(d.stats.walk_completed(), "夹具必须平铺到底");
        assert!(d.stats.size_mismatch == 0, "声明 size 必须自洽");
    }

    /// 造负例的入口本身要可信：type id 不在类型表 ⇒ 计入 unknown 而非崩溃。
    #[test]
    fn unknown_type_id_fixture_hits_the_unknown_bucket() {
        let file = file_of(&[event_with_type(77, 1_000, 10, 5), event_100(2_000, 20, 5)]);
        let d = decode_file(&file, &DecodeOptions::default()).unwrap();
        assert_eq!(d.stats.unknown_type_ids.get(&77), Some(&1));
        assert_eq!(d.stats.failed, 0, "查不到类型不是解码失败");
        assert_eq!(
            d.event_names.values().sum::<u64>(),
            1,
            "未知类型的记录不混进事件计数"
        );
        assert!(d.stats.walk_completed(), "跳过项按声明 size 前进");
    }
}
