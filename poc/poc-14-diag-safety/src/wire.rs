//! 线协议的**独立**解码器（纯 std，零依赖）。
//!
//! # 这些常量为什么必须再写一遍
//!
//! 本文件的魔数、类别码与字段偏移全部来自 `JPA-05-002 §19.4` 的帧表，**不是**从
//! `crates/diagnostics/src/ingestion/receiver.rs` 引用的。理由与 `lib.rs` 头注释同源：
//! 若产品侧把偏移写错，而复测侧引用同一份常量，两边会「一致地错」，帧会被解成一堆
//! 零值并且谁也发现不了。产品侧那份常量由
//! `crates/diagnostics/tests/agent_protocol.rs` 对着 C 源 grep 钉住；本文件与那份
//! 钉法的差异（自己解字节而不是查源码文本）就是独立证人。
//!
//! # 帧形
//!
//! `magic(4) = "JPA1"` + `kind(1)` + `len(u32 小端)`，随后 `len` 字节载荷。
//! 记录长 64 字节，字段偏移：`method_id@0 thread_id@8 timestamp_nanos@16 depth@24
//! kind@28 flags@30 pad@32 exception_tag@34 reserved@42..64`。
//! `pad` 与 `reserved` 必须为零——非零就是协议违例（不是「忽略未知字段」）。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub const FRAME_MAGIC: &[u8; 4] = b"JPA1";
pub const FRAME_HEADER_BYTES: usize = 9;
pub const KIND_HELLO: u8 = 1;
pub const KIND_BATCH: u8 = 2;
pub const KIND_DISCARD: u8 = 3;
pub const KIND_BYE: u8 = 4;
pub const KIND_CANCEL_ACK: u8 = 5;

pub const HELLO_FIXED_BYTES: usize = 65;
pub const BATCH_HEADER_BYTES: usize = 10;
pub const DISCARD_BYTES: usize = 24;
pub const BYE_BYTES: usize = 9;
pub const CANCEL_ACK_BYTES: usize = 26;
pub const EVENT_RECORD_BYTES: usize = 64;
/// 出站控制帧的类别（本 crate 只在 E3 之后用得到；写在这里是为了让「谁能反向
/// 控制谁」这件事在复测面里也是可见的：agent 不应收到任何我们没发的帧）。
pub const CTL_STOP: u8 = 0x13;

/// 单条方法事件记录。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Record {
    pub method_id: u64,
    pub thread_id: u64,
    pub timestamp_nanos: i64,
    pub depth: u32,
    /// 1 = ENTER，2 = EXIT，3 = EXCEPTION（`RECORD_*`）。
    pub kind: u16,
    pub flags: u16,
    pub exception_tag: u64,
    /// `pad != 0 || reserved 非零` 的条数：必须为 0。
    pub pad_or_reserved_dirty: bool,
}

/// HELLO 的解析结果（一次会话只应出现一条）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Hello {
    pub major: u8,
    pub minor: u8,
    pub caps: u16,
    pub ring_events: u32,
    pub seq_base: u64,
    pub instance: String,
    pub token_sha: String,
    pub build: String,
}

/// DISCARD 的解析结果（agent 侧的丢弃/溢出台账，都是**累计值**）。
///
/// 取最后一帧：同一会话里可能有多条（运行中一条、停止时一条），后面那条的
/// `dropped_total` 必然 ≥ 前面。拿它跟「解出的记录数」对账就能回答
/// §13.1「丢了多少」而不是只回答「发过 DISCARD 帧」。
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Discard {
    pub dropped_total: u64,
    pub overflow_total: u64,
    pub ring_used: u32,
    pub probes_active: u16,
    pub caps: u16,
}

/// 一次会话的全部观测。
#[derive(Debug, Default, serde::Serialize)]
pub struct Session {
    pub hello: Option<Hello>,
    pub batch_frames: usize,
    pub discard_frames: usize,
    /// 最后一帧 DISCARD 的台账（`None` = 一条也没收到）。
    pub discard: Option<Discard>,
    pub cancel_ack_frames: usize,
    /// BYE 的 reason 码；`None` = 没收到 BYE（连接被硬断或超时）。
    pub bye_reason: Option<u8>,
    pub records: Vec<Record>,
    /// 逐帧累积的协议违例描述。空 = 一条违例也没有。
    pub violations: Vec<String>,
    /// 收到的字节总数（含被拒的帧），用于披露「连接上确实有流量」。
    pub bytes_read: usize,
}

impl Session {
    /// ENTER / EXIT / EXCEPTION 的条数。
    pub fn kind_counts(&self) -> (usize, usize, usize) {
        let enter = self.records.iter().filter(|r| r.kind == 1).count();
        let exit = self.records.iter().filter(|r| r.kind == 2).count();
        let exc = self.records.iter().filter(|r| r.kind == 3).count();
        (enter, exit, exc)
    }

    /// 同一 `thread_id` 上时刻是否单调不减（乱序即结构缺陷：跨线程不承诺顺序，
    /// 同线程承诺，见 `jvmti_agent.c` 的 `block_handoff` 裁定）。
    pub fn same_thread_monotonic(&self) -> bool {
        let mut threads: std::collections::BTreeMap<u64, i64> = Default::default();
        for r in &self.records {
            if let Some(prev) = threads.insert(r.thread_id, r.timestamp_nanos) {
                if r.timestamp_nanos < prev {
                    return false;
                }
            }
        }
        true
    }
}

fn le_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le_u64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

fn le_i64(b: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(i64_bytes(b, at))
}

fn i64_bytes(b: &[u8], at: usize) -> [u8; 8] {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    a
}

/// 从连接里读帧，直到收到 BYE、对端关闭或 `deadline` 到点。
///
/// 读超时按 `tick` 设置而不是把 `deadline` 一次挂上：BYE 之后对端会关 socket，
/// 但目标进程可能在同一毫秒就退了，两种结束方式都要能在 `tick` 内被察觉。
pub fn read_session(stream: &mut TcpStream, deadline: Instant, tick: Duration) -> Session {
    let mut s = Session::default();
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut scratch = [0u8; 8192];
    stream
        .set_read_timeout(Some(tick))
        .expect("设置读超时不该失败");
    loop {
        // 帧头不足：先补齐。
        while buf.len() < FRAME_HEADER_BYTES {
            if Instant::now() >= deadline {
                return finish(&mut s);
            }
            match stream.read(&mut scratch) {
                Ok(0) => return finish(&mut s),
                Ok(n) => {
                    s.bytes_read += n;
                    buf.extend_from_slice(&scratch[..n]);
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return finish(&mut s),
            }
        }
        if &buf[..4] != FRAME_MAGIC {
            s.violations
                .push(format!("魔数不是 JPA1：{:02x?}", &buf[..4]));
            return finish(&mut s);
        }
        let kind = buf[4];
        let len = le_u32(&buf, 5) as usize;
        if len > (1 << 20) {
            s.violations.push(format!("长度超限：{len}"));
            return finish(&mut s);
        }
        while buf.len() < FRAME_HEADER_BYTES + len {
            if Instant::now() >= deadline {
                s.violations.push(format!(
                    "帧不完整即到期：kind={kind} 需要 {} 字节",
                    FRAME_HEADER_BYTES + len
                ));
                return finish(&mut s);
            }
            match stream.read(&mut scratch) {
                Ok(0) => {
                    s.violations.push(format!("载荷未读尽即断开：kind={kind}"));
                    return finish(&mut s);
                }
                Ok(n) => {
                    s.bytes_read += n;
                    buf.extend_from_slice(&scratch[..n]);
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return finish(&mut s),
            }
        }
        let payload = buf[FRAME_HEADER_BYTES..FRAME_HEADER_BYTES + len].to_vec();
        buf.drain(..FRAME_HEADER_BYTES + len);
        handle_frame(&mut s, kind, &payload);
        if kind == KIND_BYE {
            return finish(&mut s);
        }
    }
}

fn finish(s: &mut Session) -> Session {
    std::mem::take(s)
}

fn handle_frame(s: &mut Session, kind: u8, p: &[u8]) {
    match kind {
        KIND_HELLO => {
            if p.len() < HELLO_FIXED_BYTES {
                s.violations
                    .push(format!("HELLO 短于 {HELLO_FIXED_BYTES} 字节：{}", p.len()));
                return;
            }
            if s.hello.is_some() {
                s.violations.push("一次会话出现第二条 HELLO".to_string());
                return;
            }
            let build_len = p[64] as usize;
            let build = if p.len() > HELLO_FIXED_BYTES {
                let take = build_len.min(p.len() - HELLO_FIXED_BYTES);
                String::from_utf8_lossy(&p[HELLO_FIXED_BYTES..HELLO_FIXED_BYTES + take]).to_string()
            } else {
                String::new()
            };
            if build.len() > build_len {
                s.violations.push("build 串比声明的长度还长".to_string());
            }
            s.hello = Some(Hello {
                major: p[0],
                minor: p[1],
                caps: le_u16(p, 2),
                ring_events: le_u32(p, 4),
                seq_base: le_u64(p, 8),
                instance: hex(&p[16..32]),
                // token 不进报告：这是密钥，落盘即泄漏（Stage 5 的同类裁定）。
                token_sha: format!("sha256:{}", hex(&p[32..64][..8])),
                build,
            });
        }
        KIND_BATCH => {
            s.batch_frames += 1;
            if p.len() < BATCH_HEADER_BYTES {
                s.violations.push(format!(
                    "BATCH 头短于 {BATCH_HEADER_BYTES} 字节：{}",
                    p.len()
                ));
                return;
            }
            let n = le_u16(p, 8) as usize;
            if p.len() != BATCH_HEADER_BYTES + n * EVENT_RECORD_BYTES {
                s.violations.push(format!(
                    "BATCH 长度与记录数不自洽：声明 {n} 条 ⇒ 应为 {} 字节，实为 {}",
                    BATCH_HEADER_BYTES + n * EVENT_RECORD_BYTES,
                    p.len()
                ));
                return;
            }
            for i in 0..n {
                let at = BATCH_HEADER_BYTES + i * EVENT_RECORD_BYTES;
                let r = &p[at..at + EVENT_RECORD_BYTES];
                let dirty = le_u16(r, 32) != 0 || r[42..64].iter().any(|b| *b != 0);
                s.records.push(Record {
                    method_id: le_u64(r, 0),
                    thread_id: le_u64(r, 8),
                    timestamp_nanos: le_i64(r, 16),
                    depth: le_u32(r, 24),
                    kind: le_u16(r, 28),
                    flags: le_u16(r, 30),
                    exception_tag: le_u64(r, 34),
                    pad_or_reserved_dirty: dirty,
                });
            }
        }
        KIND_DISCARD => {
            s.discard_frames += 1;
            if p.len() != DISCARD_BYTES {
                s.violations.push(format!(
                    "DISCARD 应为 {DISCARD_BYTES} 字节，实为 {}",
                    p.len()
                ));
            } else {
                s.discard = Some(Discard {
                    dropped_total: le_u64(p, 0),
                    overflow_total: le_u64(p, 8),
                    ring_used: le_u32(p, 16),
                    probes_active: le_u16(p, 20),
                    caps: le_u16(p, 22),
                });
            }
        }
        KIND_BYE => {
            if p.len() != BYE_BYTES {
                s.violations
                    .push(format!("BYE 应为 {BYE_BYTES} 字节，实为 {}", p.len()));
            }
            if !p.is_empty() {
                s.bye_reason = Some(p[0]);
            }
        }
        KIND_CANCEL_ACK => {
            s.cancel_ack_frames += 1;
            if p.len() != CANCEL_ACK_BYTES {
                s.violations.push(format!(
                    "CANCEL_ACK 应为 {CANCEL_ACK_BYTES} 字节，实为 {}",
                    p.len()
                ));
            }
        }
        other => {
            s.violations
                .push(format!("未知入站类别 {other}：agent 不得反向发明帧型"));
        }
    }
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

/// 给「只想要一个能读写的已连接 socket」的调用方收尾用：主动 shutdown 写方向，
/// 让 agent 的 reader 线程立刻看到 EOF 而不是等 5 秒 SO_RCVTIMEO。
pub fn shutdown_write(stream: &TcpStream) {
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

/// 把字节写到 `Vec` 的辅助（本 crate 不发控制帧，但保留一个出口以便扩臂）。
pub fn write_raw(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(bytes)?;
    stream.flush()
}
