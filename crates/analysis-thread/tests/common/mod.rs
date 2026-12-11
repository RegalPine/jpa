//! 最小 Thread Dump 夹具读取器（**仅测试用**，不是解析器的替身）。
//!
//! # 为什么测试里要自带读取器
//!
//! 架构守护（`application/tests/architecture_guard.rs` 第 2 子断言）禁止
//! `analysis-*` → `parser-*` 的依赖，而 Stage 4 的验收要求对 **POC-11 的 11 份原始
//! dump** 与 **GD-S07 的入库夹具**逐个数字对账。端到端链路
//! （`parser-thread-dump → data-access → domain`）的验证在
//! `data-access/tests/entity_store.rs` 与 Stage 6 的 CLI 黑盒里做；本文件要验证的是
//! **纯等待图语义**，因此按 golden 头注释明的口径直接把文本投影成 domain 对象——
//! 与 `crates/analysis-cpu/tests/golden_aggregation.rs` 同一先例。
//!
//! # 这不是重复实现 parser-thread-dump
//!
//! 这里只承认 golden 表用到的五种句式（`waiting to lock` / `locked` /
//! `parking to wait for` / `Locked ownable synchronizers:` / 线程头），
//! **不做**格式识别、不认栈帧语义、不认虚拟线程标记、不认时间戳解析——那些是
//! `parser-thread-dump` 的职责并有自己的用例集。判据逐条对齐独立权威清单器
//! `tests/fixtures/scripts/waitgraph-census.py`（JPA-02-006 §14 的字面语义实现），
//! 而不是对齐 Rust 侧实现，以免同源自证（风险表 R-23 教训）。

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jpa_domain::ids::{LockId, ThreadId as EntityThreadId};
use jpa_domain::lock::{Lock, LockEvent, LockEventKind, LockEventSource, LockType};
use jpa_domain::thread::{
    JavaThreadState, Thread, ThreadId as LogicalThreadId, ThreadStateObservation, ThreadType,
};
use jpa_kernel::{Confidence, JvmInstanceId, QualityState, Timestamp, Uuid};

/// 一条等待/持有事实的原文位置与地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// 对象地址原文（`0x…`）
    pub addr: String,
    /// 1 起的行号
    pub line: u64,
}

/// 一个线程块在本读取器口径下的全部事实。
#[derive(Debug, Clone)]
pub struct DumpThread {
    /// 线程名（本读取器的身份键，与 census 同口径）
    pub name: String,
    /// 线程头行号
    pub header_line: u64,
    /// `java.lang.Thread.State:` 首见取值
    pub state: Option<JavaThreadState>,
    /// `- waiting to lock <0x…>` 首见
    pub wait_monitor: Option<Fact>,
    /// `- parking to wait for <0x…>` 首见
    pub wait_aqs: Option<Fact>,
    /// 全部 `- locked <0x…>`
    pub holds_monitor: Vec<Fact>,
    /// `Locked ownable synchronizers:` 段内全部 `- <0x…>`
    pub holds_aqs: Vec<Fact>,
}

/// 一份 dump 的读取结果 + domain 对象。
#[derive(Debug, Clone)]
pub struct Dump {
    /// 按首次出现序排列的线程（同名线程块只保留第一个，与 census 一致）
    pub threads: Vec<DumpThread>,
    /// domain 线程实体（与 `threads` 同序）
    pub entities: Vec<Thread>,
    /// domain 锁实体（按地址定序）
    pub locks: Vec<Lock>,
    /// 归一后的锁事件（等待 + 持有，按行号定序）
    pub events: Vec<LockEvent>,
    /// JVM 自述 `Found one Java-level deadlock` 段数
    pub self_report_sections: u64,
    /// JVM 自述的 `(线程, 持有者)` 对集合
    pub self_report_pairs: Vec<(String, String)>,
    /// 文本里是否出现过 `Locked ownable synchronizers:` 段头
    ///（**ABSENT 与 0 的唯一区分依据**，JPA-04-007 §8.2）
    pub ownable_section_seen: bool,
}

impl Dump {
    /// 读出文件并投影成 domain 对象。
    pub fn load(path: &Path) -> Self {
        let raw = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()));
        Self::from_text(&raw)
    }

    /// 把 dump 文本投影成 domain 对象。
    pub fn from_text(raw: &str) -> Self {
        let threads = read_threads(raw);
        let self_report_sections = count_self_report_sections(raw);
        let self_report_pairs = read_self_report_pairs(raw);
        let (entities, locks, events) = to_domain(&threads);
        Self {
            threads,
            entities,
            locks,
            events,
            self_report_sections,
            self_report_pairs,
            ownable_section_seen: raw.contains("Locked ownable synchronizers:"),
        }
    }

    /// 线程条目数（golden `thread_count`）。
    pub fn thread_count(&self) -> u64 {
        self.threads.len() as u64
    }

    /// 有 `- waiting to lock` 的线程数（golden `monitor_waits`）。
    pub fn monitor_wait_count(&self) -> u64 {
        self.threads
            .iter()
            .filter(|t| t.wait_monitor.is_some())
            .count() as u64
    }

    /// 有 `- parking to wait for` 的线程数（golden `aqs_waits`）。
    pub fn aqs_wait_count(&self) -> u64 {
        self.threads.iter().filter(|t| t.wait_aqs.is_some()).count() as u64
    }

    /// 至少持有一把监视器的线程数（golden `monitor_held_threads`）。
    pub fn monitor_held_threads(&self) -> u64 {
        self.threads
            .iter()
            .filter(|t| !t.holds_monitor.is_empty())
            .count() as u64
    }

    /// 至少在 ownable 段列了一项的线程数（golden `ownable_held_threads`）。
    ///
    /// 这份计数就是「`jcmd Thread.print` 缺段」的落点：缺段时它是 0，而本读取器
    /// 与 census 一样**不得**把「段不存在」写成「谁都没持有」。
    pub fn ownable_held_threads(&self) -> u64 {
        self.threads
            .iter()
            .filter(|t| !t.holds_aqs.is_empty())
            .count() as u64
    }

    /// ownable 段是否存在（不存在 = ABSENT，不等同于「谁都没持有」）。
    pub fn has_ownable_section(&self) -> bool {
        self.ownable_section_seen
    }
}

/// 线程块切分。判据与 census 的 `parse()` 一一对应。
fn read_threads(raw: &str) -> Vec<DumpThread> {
    let mut by_name: BTreeMap<String, DumpThread> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    let mut in_ownable = false;

    for (index, line) in raw.lines().enumerate() {
        let line_no = index as u64 + 1;
        if let Some(name) = thread_header(line) {
            // 同名线程再次出现（JVM 自述段会重列）：保留首次出现，本块整体忽略。
            if by_name.contains_key(&name) {
                current = None;
                in_ownable = false;
                continue;
            }
            by_name.insert(
                name.clone(),
                DumpThread {
                    name: name.clone(),
                    header_line: line_no,
                    state: None,
                    wait_monitor: None,
                    wait_aqs: None,
                    holds_monitor: Vec::new(),
                    holds_aqs: Vec::new(),
                },
            );
            order.push(name.clone());
            current = Some(name);
            in_ownable = false;
            continue;
        }
        let Some(name) = current.as_deref() else {
            continue;
        };
        let Some(thread) = by_name.get_mut(name) else {
            continue;
        };
        if thread.state.is_none() {
            if let Some(state) = thread_state(line) {
                thread.state = Some(state);
                continue;
            }
        }
        if line
            .trim_start()
            .starts_with("Locked ownable synchronizers:")
        {
            in_ownable = true;
            continue;
        }
        if in_ownable {
            if let Some(addr) = angle_address(line.trim_start(), "- ") {
                thread.holds_aqs.push(Fact {
                    addr,
                    line: line_no,
                });
                continue;
            }
            // `- None` 或下一段开始 → 段结束，本行继续按其他句式判。
            in_ownable = false;
        }
        if thread.wait_monitor.is_none() {
            if let Some(addr) = address_after(line, "- waiting to lock") {
                thread.wait_monitor = Some(Fact {
                    addr,
                    line: line_no,
                });
                continue;
            }
        }
        if thread.wait_aqs.is_none() {
            if let Some(addr) = address_after(line, "- parking to wait for") {
                thread.wait_aqs = Some(Fact {
                    addr,
                    line: line_no,
                });
                continue;
            }
        }
        if let Some(addr) = address_after(line, "- locked") {
            thread.holds_monitor.push(Fact {
                addr,
                line: line_no,
            });
        }
    }

    order
        .iter()
        .filter_map(|name| by_name.remove(name))
        .collect::<Vec<_>>()
}

/// 线程头：`"name" …`。只取第一对引号内的内容（census 的 `^"(?P<name>[^"]*)"`）。
fn thread_header(line: &str) -> Option<String> {
    let rest = line.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// `java.lang.Thread.State: <WORD>`（census 的 `st` 分支）。
fn thread_state(line: &str) -> Option<JavaThreadState> {
    let marker = "java.lang.Thread.State:";
    let at = line.find(marker)? + marker.len();
    let tail = line[at..].trim();
    let word = tail.split([' ', '(']).next().filter(|w| !w.is_empty())?;
    match word {
        "NEW" => Some(JavaThreadState::New),
        "RUNNABLE" => Some(JavaThreadState::Runnable),
        "BLOCKED" => Some(JavaThreadState::Blocked),
        "WAITING" => Some(JavaThreadState::Waiting),
        "TIMED_WAITING" => Some(JavaThreadState::TimedWaiting),
        "TERMINATED" => Some(JavaThreadState::Terminated),
        _ => Some(JavaThreadState::Unknown),
    }
}

/// `"<prefix> <0x…>"` 形式里取尖括号内的地址。
fn address_after(line: &str, prefix: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let at = trimmed.find(prefix)?;
    let rest = &trimmed[at + prefix.len()..];
    angle(rest)
}

/// 形如 `- <0x…>` 的行内地址（ownable 段专用，`prefix` 固定为 `- `）。
fn angle_address(line: &str, prefix: &str) -> Option<String> {
    angle(line.strip_prefix(prefix)?).filter(|value| is_hex_address(value))
}

/// 取第一段 `<…>` 的内容。
fn angle(rest: &str) -> Option<String> {
    let open = rest.find('<')?;
    let close = rest[open..].find('>')?;
    Some(rest[open + 1..open + close].to_string())
}

fn is_hex_address(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("0x") else {
        return false;
    };
    !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// JVM 自述段数（外部对照通道，不作唯一真值）。
fn count_self_report_sections(raw: &str) -> u64 {
    raw.matches("Found one Java-level deadlock").count() as u64
}

/// 自述段内的 `(waiting 线程, held by 线程)` 去重集合。
fn read_self_report_pairs(raw: &str) -> Vec<(String, String)> {
    let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (at, _) in raw.match_indices("Found one Java-level deadlock") {
        let tail = &raw[at..(at + 4000).min(raw.len())];
        let mut waiter: Option<String> = None;
        for line in tail.lines() {
            if let Some(name) = thread_header(line) {
                waiter = Some(name);
            }
            let marker = "held by \"";
            let Some(idx) = line.find(marker) else {
                continue;
            };
            let rest = &line[idx + marker.len()..];
            let Some(end) = rest.find('"') else { continue };
            if let Some(waiter) = waiter.as_deref() {
                pairs.insert((waiter.to_string(), rest[..end].to_string()));
            }
        }
    }
    pairs.into_iter().collect()
}

/// 把线程块投影成 domain 实体 + 锁旁表 + 归一事件。
fn to_domain(threads: &[DumpThread]) -> (Vec<Thread>, Vec<Lock>, Vec<LockEvent>) {
    let jvm = JvmInstanceId::from_uuid(Uuid::from_u128(0x6a70_615f_706f_635f_7468_7265_6164_5f31));
    let mut entities = Vec::with_capacity(threads.len());
    let mut addresses: BTreeSet<String> = BTreeSet::new();

    for thread in threads {
        addresses.extend(thread.holds_monitor.iter().map(|f| f.addr.clone()));
        addresses.extend(thread.holds_aqs.iter().map(|f| f.addr.clone()));
        for wait in [&thread.wait_monitor, &thread.wait_aqs]
            .into_iter()
            .flatten()
        {
            addresses.insert(wait.addr.clone());
        }
        entities.push(make_thread(thread, &jvm));
    }

    let locks = addresses
        .iter()
        .map(|addr| make_lock(addr))
        .collect::<Vec<_>>();

    let mut events: Vec<LockEvent> = Vec::new();
    for thread in threads {
        let id = entity_thread_id(&thread.name);
        if let Some(wait) = &thread.wait_monitor {
            events.push(make_event(
                wait.line,
                &id,
                &wait.addr,
                LockEventKind::MonitorAwait,
            ));
        }
        if let Some(wait) = &thread.wait_aqs {
            events.push(make_event(
                wait.line,
                &id,
                &wait.addr,
                LockEventKind::AqsConditionWait,
            ));
        }
        for held in &thread.holds_monitor {
            events.push(make_event(
                held.line,
                &id,
                &held.addr,
                LockEventKind::MonitorHold,
            ));
        }
        for held in &thread.holds_aqs {
            events.push(make_event(
                held.line,
                &id,
                &held.addr,
                LockEventKind::OwnableSynchronizerHold,
            ));
        }
    }
    events.sort_by(|a, b| {
        a.event_id.cmp(&b.event_id).then_with(|| {
            a.locator
                .as_deref()
                .unwrap_or_default()
                .cmp(b.locator.as_deref().unwrap_or_default())
        })
    });

    (entities, locks, events)
}

fn make_thread(thread: &DumpThread, jvm: &JvmInstanceId) -> Thread {
    let mut entity = Thread::new(
        entity_thread_id(&thread.name),
        LogicalThreadId {
            jvm_instance_id: *jvm,
            jvm_thread_id: jvm_thread_id(&thread.name),
            thread_type: thread_type(&thread.name),
            native_thread_id: None,
        },
    );
    entity.thread_name = Some(thread.name.clone());
    if let Some(state) = thread.state {
        entity.last_observation = Some(ThreadStateObservation::new(
            format!("obs:{}", thread.name),
            entity.identity.clone(),
            state,
            Timestamp::from_unix_millis(thread.header_line as i64),
            QualityState::Observed,
            confident(),
        ));
    }
    entity
}

fn make_lock(addr: &str) -> Lock {
    let mut lock = Lock::new(entity_lock_id(addr), addr, LockType::Unknown);
    lock.object_reference = Some(addr.to_string());
    lock
}

fn make_event(line: u64, thread: &EntityThreadId, addr: &str, kind: LockEventKind) -> LockEvent {
    let source = if kind == LockEventKind::OwnableSynchronizerHold {
        LockEventSource::OwnableSynchronizers
    } else {
        LockEventSource::ThreadDumpText
    };
    let mut event = LockEvent::new(
        format!("{}:{line:06}:{}:{}", thread, addr, kind as u8),
        entity_lock_id(addr),
        *thread,
        kind,
        source,
        confident(),
    );
    event.locator = Some(format!("line:{line}"));
    event.attempt_at = Some(Timestamp::from_unix_millis(line as i64));
    event.raw_text = Some(format!("line {line}"));
    event
}

fn confident() -> Confidence {
    Confidence::new(0.9).unwrap_or(Confidence::CERTAIN)
}

/// 线程名 → 稳定实体身份。用 FNV-1a 而不是随机 UUID：同一份 golden 表要能在
/// 不同 dump 之间指认同一个线程名（`deadlock.txt` 与 `deadlock-l.txt` 的 `dl-1`
/// 必须拿到同一个 `ThreadId`，否则「按内容定位」就只是注释里的一句话）。
fn entity_thread_id(name: &str) -> EntityThreadId {
    EntityThreadId::from_uuid(Uuid::from_u128(fnv128("thread", name)))
}

fn entity_lock_id(addr: &str) -> LockId {
    LockId::from_uuid(Uuid::from_u128(fnv128("lock", addr)))
}

fn fnv128(tag: &str, value: &str) -> u128 {
    const PRIME: u128 = 0x0000_0100_0000_0000_0000_0000_0000_01b3;
    let mut hash: u128 = 0xcbf2_9ce4_8422_2325_86c4_291c_c542_8afa;
    for byte in tag
        .bytes()
        .chain(std::iter::once(b':'))
        .chain(value.bytes())
    {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// 文本里没有 `Thread.getId()`，这里用名字的 FNV 值当逻辑号——它只用于
/// 「无名回落」，不参与任何判环（`deadlock.rs` 的 `thread_key` 优先线程名）。
fn jvm_thread_id(name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.bytes() {
        hash ^= u128::from(byte) as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash % 100_000
}

fn thread_type(name: &str) -> ThreadType {
    if name.starts_with("virtual-") || name.contains("VirtualThread") {
        ThreadType::Virtual
    } else {
        ThreadType::Platform
    }
}

/// 把状态名渲染成 golden 里的写法（只为让断言信息好读）。
pub fn state_label(state: Option<JavaThreadState>) -> &'static str {
    match state {
        Some(JavaThreadState::Runnable) => "RUNNABLE",
        Some(JavaThreadState::Blocked) => "BLOCKED",
        Some(JavaThreadState::Waiting) => "WAITING",
        Some(JavaThreadState::TimedWaiting) => "TIMED_WAITING",
        Some(JavaThreadState::New) => "NEW",
        Some(JavaThreadState::Terminated) => "TERMINATED",
        Some(JavaThreadState::Unknown) | None => "ABSENT",
    }
}
