//! 审计完整性保护与故障处理（JPA-05-008 §15、§16）。
//!
//! 本模块只做两件事：
//! 1. **哈希链**——把「这条记录没被改过」变成可计算的事实（§15.3）；
//! 2. **故障语义**——把「审计写不进去」变成可判定的状态，而不是一句日志（§16.4/§16.7）。
//!
//! 能力边界必须写清楚，所以 §15.5（Merkle Root）、§15.6（外部锚定）、§15.2-6（独立归档）
//! 在本轮**不实现**，用 [`NOT_IMPLEMENTED`] 显式登记：哈希链只能证明「从链头到链尾连续一致」，
//! 无法证明链没有被整体回滚或截断（§15.8）。把它说成「绝对不可篡改」是虚假承诺。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jpa_kernel::{ErrorKind, EventId, ExitCode, JpaError, JpaResult, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AuditAction, AuditEvent};

/// 当前唯一支持的哈希算法（§15.3）。写入时固定，验证时不符即判 `Algorithm` 断点。
pub const HASH_ALGORITHM: &str = "SHA-256";

/// 链头之前的前序哈希（§15.3 `PreviousEventHash` 的初值）。
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// 规范化载荷中必须排除的字段名——`IntegrityMetadata` 自身参与哈希会自指。
pub const INTEGRITY_FIELD: &str = "integrity";

/// 规范列出但本轮未实现的完整性保护方式（§15.2 / §15.5 / §15.6 / §15.7）。
///
/// 保留为常量而不是注释，是为了让验收文档与 `jpa doctor` 能直接引用，
/// 避免「看起来有完整性保护」被误读成「全部都有」。
pub const NOT_IMPLEMENTED: &[(&str, &str)] = &[
    (
        "§15.2-4 / §15.5 Merkle Root 与 Merkle Proof",
        "未实现：需要批量窗口归档与证明生成，落在 P2 数据基础设施之后",
    ),
    (
        "§15.2-5 / §15.6 外部签名、可信时间戳与外部锚定",
        "未实现：依赖密钥管理外部依赖，且单机形态无独立可信存储可用",
    ),
    (
        "§15.2-6 / §17 独立归档与冷热分层",
        "未实现：审计归档写入 SQLite 属 WP-P2-007/010 范围",
    ),
    (
        "§15.7 归档校验 / 签名验证",
        "未实现：随上述能力一并落地；当前可用的是单事件、单链、时间窗口校验",
    ),
];

/// 本模块实现了哪些保护方式（§15.2 的 1/2/3/7 项）。
pub const IMPLEMENTED: &[(&str, &str)] = &[
    (
        "§15.2-1 追加式事件写入",
        "FileAuditSink 仅以 append 模式打开，无删除接口",
    ),
    (
        "§15.2-2 事件内容哈希",
        "seal_payload() 对规范化载荷计算 SHA-256",
    ),
    ("§15.2-3 哈希链", "ChainLedger 按链维护前序哈希与序列号"),
    (
        "§15.2-7 定期完整性验证",
        "verify_events()/verify_window()/AuditSink::verify()",
    ),
];

/// 规范化事件载荷（§15.3 `CanonicalEventPayload`）。
///
/// 用 `serde_json::Value` 视图重序列化有两个作用：字段按字典序输出（`Value::Object`
/// 默认是 `BTreeMap`，与结构体字段声明顺序无关），以及能剔除 `integrity` 字段。
/// 剔除是必需的——`EventHash` 若把自己的值算进去就自指了。
pub fn canonical_payload(event: &AuditEvent) -> JpaResult<String> {
    let value = serde_json::to_value(event).map_err(|e| {
        JpaError::with_kind(ErrorKind::InternalFailure, "审计载荷规范化失败")
            .with_exit_code(ExitCode::AuditFailure)
            .with_cause(e)
    })?;
    let mut object = value.as_object().cloned().ok_or_else(|| {
        JpaError::with_kind(ErrorKind::InternalFailure, "审计事件不是 JSON 对象")
            .with_exit_code(ExitCode::AuditFailure)
    })?;
    object.remove(INTEGRITY_FIELD);
    serde_json::to_string(&serde_json::Value::Object(object)).map_err(|e| {
        JpaError::with_kind(ErrorKind::InternalFailure, "审计载荷序列化失败")
            .with_exit_code(ExitCode::AuditFailure)
            .with_cause(e)
    })
}

/// 计算 `EventHash = Hash(CanonicalEventPayload + PreviousEventHash)`（§15.3）。
pub fn seal_payload(payload: &str, previous_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    hasher.update(previous_hash.as_bytes());
    to_hex(&hasher.finalize())
}

/// 任意字节流的十六进制摘要（供幂等键、指纹等复用）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// 分链维度（§15.4）。
///
/// 规范明确不建议只用一条全局链：单链会让任一条流的写入争用拖慢其他流，
/// 也让「某条流被截断」的排查范围扩大到全部记录。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChainDimensions {
    /// Tenant
    pub tenant: Option<String>,
    /// Organization
    pub organization: Option<String>,
    /// Audit Stream——本机部署下通常取进程形态（cli/desktop/agent）
    pub audit_stream: Option<String>,
    /// Security Domain
    pub security_domain: Option<String>,
}

impl ChainDimensions {
    /// 仅按审计流分链（单机形态的默认选择）。
    pub fn for_stream(stream: impl Into<String>) -> Self {
        Self {
            audit_stream: Some(stream.into()),
            ..Default::default()
        }
    }

    /// 生成稳定的链标识。维度缺失填 `UNKNOWN`，顺序固定，避免同一逻辑链
    /// 因为字段留空次序不同而分裂成两条链。
    pub fn chain_id(&self) -> String {
        fn field(value: &Option<String>) -> &str {
            value.as_deref().unwrap_or("UNKNOWN")
        }
        format!(
            "tenant={};organization={};stream={};domain={}",
            field(&self.tenant),
            field(&self.organization),
            field(&self.audit_stream),
            field(&self.security_domain)
        )
    }
}

/// Integrity Metadata（§6.1 第 27 项、§15.3 至少保存的五字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityMetadata {
    /// 1. Event Hash
    pub event_hash: String,
    /// 2. Previous Event Hash
    pub previous_event_hash: String,
    /// 3. Hash Algorithm
    pub hash_algorithm: String,
    /// 4. Chain ID
    pub chain_id: String,
    /// 5. Sequence Number
    pub sequence: u64,
}

impl IntegrityMetadata {
    /// 封印一条载荷：链上第 `sequence` 个事件，前序哈希 `previous_event_hash`。
    pub fn seal(payload: &str, previous_event_hash: &str, chain_id: &str, sequence: u64) -> Self {
        Self {
            event_hash: seal_payload(payload, previous_event_hash),
            previous_event_hash: previous_event_hash.to_string(),
            hash_algorithm: HASH_ALGORITHM.to_string(),
            chain_id: chain_id.to_string(),
            sequence,
        }
    }

    /// 是否为链上第一个事件。
    pub fn is_genesis(&self) -> bool {
        self.previous_event_hash == GENESIS_HASH
    }

    /// 结构自检：算法、摘要长度、序列号是否成形。
    ///
    /// 这一步不看链上下文，因此**不能**证明链连续，只能证明记录没被残缺写入。
    pub fn validate_shape(&self) -> Result<(), String> {
        if self.hash_algorithm != HASH_ALGORITHM {
            return Err(format!(
                "哈希算法 {} 不是受支持的 {HASH_ALGORITHM}",
                self.hash_algorithm
            ));
        }
        for (name, value) in [
            ("event_hash", &self.event_hash),
            ("previous_event_hash", &self.previous_event_hash),
        ] {
            if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("{name} 不是 64 位十六进制摘要"));
            }
        }
        if self.sequence == 0 {
            return Err("序列号从 1 起，0 表示记录未封印".to_string());
        }
        Ok(())
    }
}

/// 单条链的推进状态。
#[derive(Debug, Clone)]
struct ChainState {
    previous_hash: String,
    sequence: u64,
}

/// 链账本：维护各链头（前序哈希 + 序列号）与已见 Event ID。
///
/// Event ID 集合用于 §16.5 幂等识别：同一 `event_id` 被写第二次不是「两条独立操作」，
/// 而是重放或 bug，必须拒收。
#[derive(Debug, Default)]
pub struct ChainLedger {
    chains: BTreeMap<String, ChainState>,
    seen: BTreeSet<EventId>,
    sealed: u64,
}

impl ChainLedger {
    /// 新建空账本（新文件即空账本）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 为载荷在本链上封印，并推进链头。
    pub fn seal(&mut self, chain_id: &str, payload: &str) -> IntegrityMetadata {
        let previous_hash = self
            .chains
            .get(chain_id)
            .map(|state| state.previous_hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.to_string());
        let sequence = self
            .chains
            .get(chain_id)
            .map(|state| state.sequence + 1)
            .unwrap_or(1);
        let metadata = IntegrityMetadata::seal(payload, &previous_hash, chain_id, sequence);
        self.chains.insert(
            chain_id.to_string(),
            ChainState {
                previous_hash: metadata.event_hash.clone(),
                sequence,
            },
        );
        self.sealed += 1;
        metadata
    }

    /// 记录一个 Event ID；返回 `false` 表示此前已出现过（重复事件）。
    pub fn remember(&mut self, event_id: EventId) -> bool {
        self.seen.insert(event_id)
    }

    /// 该 Event ID 是否已被写过。
    pub fn is_duplicate(&self, event_id: EventId) -> bool {
        self.seen.contains(&event_id)
    }

    /// 已封印条数。
    pub fn sealed(&self) -> u64 {
        self.sealed
    }

    /// 当前活跃的链数量。
    pub fn chain_count(&self) -> usize {
        self.chains.len()
    }

    /// 指定链的下一个序列号（自检与展示用）。
    pub fn next_sequence(&self, chain_id: &str) -> u64 {
        self.chains
            .get(chain_id)
            .map(|state| state.sequence + 1)
            .unwrap_or(1)
    }

    /// 各链链头哈希（便于 `doctor` 打印锚点）。
    pub fn heads(&self) -> BTreeMap<String, (String, u64)> {
        self.chains
            .iter()
            .map(|(id, state)| (id.clone(), (state.previous_hash.clone(), state.sequence)))
            .collect()
    }

    /// 快照当前链进度，用于写入失败后回滚（§16.4：失败的封印不得污染链）。
    pub fn snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot {
            chains: self.chains.clone(),
            seen: self.seen.clone(),
            sealed: self.sealed,
        }
    }

    /// 回滚到先前快照。
    pub fn restore(&mut self, snapshot: &LedgerSnapshot) {
        self.chains = snapshot.chains.clone();
        self.seen = snapshot.seen.clone();
        self.sealed = snapshot.sealed;
    }

    /// 从既有记录恢复链头与已见 ID，同时给出恢复时看到的完整性报告。
    ///
    /// 追加写进程重启后不能凭空假设自己是链头——否则重启前写的记录会被新链
    /// 覆盖掉，前序哈希断链。
    pub fn recover(&mut self, events: &[AuditEvent]) -> IntegrityReport {
        let report = verify_events(events);
        for event in &report.ordered {
            if let Some(integrity) = &event.integrity {
                self.chains.insert(
                    integrity.chain_id.clone(),
                    ChainState {
                        previous_hash: integrity.event_hash.clone(),
                        sequence: integrity.sequence,
                    },
                );
            }
            self.seen.insert(event.event_id);
        }
        self.sealed = report.verified as u64;
        report
    }
}

/// 链账本快照（可回滚）。
#[derive(Debug, Clone, Default)]
pub struct LedgerSnapshot {
    chains: BTreeMap<String, ChainState>,
    seen: BTreeSet<EventId>,
    sealed: u64,
}

/// 断链原因（§15.2 / §16.1 要能区分「没签」和「被改」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BreakReason {
    /// 记录没有完整性元数据（哈希链启用前写入，或被剥掉元数据）
    Unsigned,
    /// 载荷与 `EventHash` 不符：内容被改写
    Rewritten,
    /// `PreviousEventHash` 与链上前一条不符：插入、删除或重排
    ChainMismatch,
    /// 序列号不连续
    SequenceGap,
    /// 哈希算法不是受支持的算法
    Algorithm,
    /// 同一 Event ID 出现两次（§16.5）
    Duplicate,
}

impl BreakReason {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            BreakReason::Unsigned => "UNSIGNED",
            BreakReason::Rewritten => "REWRITTEN",
            BreakReason::ChainMismatch => "CHAIN_MISMATCH",
            BreakReason::SequenceGap => "SEQUENCE_GAP",
            BreakReason::Algorithm => "ALGORITHM",
            BreakReason::Duplicate => "DUPLICATE",
        }
    }

    /// 是否属于「检测到篡改」（区别于「无法证明」）。
    pub const fn is_tamper(self) -> bool {
        !matches!(self, BreakReason::Unsigned)
    }
}

/// 断点定位信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakPoint {
    /// 断因
    pub reason: BreakReason,
    /// 在参与校验的有序记录中的下标
    pub index: usize,
    /// 涉事事件
    pub event_id: Option<EventId>,
    /// 涉事链
    pub chain_id: Option<String>,
    /// 涉事序列号
    pub sequence: Option<u64>,
    /// 期望值（前序哈希 / 序列号）
    pub expected: Option<String>,
    /// 实际值
    pub found: Option<String>,
    /// 人类可读说明
    pub detail: String,
}

/// 完整性校验结果（§15.7）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityReport {
    /// 参与校验的记录（按写入序）
    pub ordered: Vec<AuditEvent>,
    /// 校验通过的条数
    pub verified: usize,
    /// 未封印（无完整性元数据）的条数
    pub unsigned: usize,
    /// 涉及的链数量
    pub chains: usize,
    /// 断点列表，按出现顺序
    pub breaks: Vec<BreakPoint>,
    /// 窗口校验时因边界外邻居缺失而无法判定的链接数（链校验恒为 0）
    pub boundary_unverified: usize,
}

impl IntegrityReport {
    /// 是否没有任何检测到的篡改。
    ///
    /// 注意返回 `true` 不等于「绝对不可篡改」（§15.8）：链被整体截断或回滚
    /// 需要外部锚定才能发现，而外部锚定本轮未实现（见 [`NOT_IMPLEMENTED`]）。
    pub fn is_intact(&self) -> bool {
        self.breaks.iter().all(|b| !b.reason.is_tamper())
    }

    /// 是否存在任何异常（含未封印记录）。
    pub fn has_findings(&self) -> bool {
        !self.breaks.is_empty() || self.unsigned > 0 || self.boundary_unverified > 0
    }

    /// 第一个篡改断点（用于 CLI 报错定位）。
    pub fn first_tamper(&self) -> Option<&BreakPoint> {
        self.breaks.iter().find(|b| b.reason.is_tamper())
    }

    /// 记录条数。
    pub fn len(&self) -> usize {
        self.ordered.len()
    }

    /// 是否为空报告（`clippy::len_without_is_empty`）。
    pub fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    /// 摘要行，供 `doctor` 与验收文档直接引用。
    pub fn summary(&self) -> String {
        format!(
            "链 {} 条 / 记录 {} 条 / 校验通过 {} 条 / 未封印 {} 条 / 断点 {} 处{}",
            self.chains,
            self.len(),
            self.verified,
            self.unsigned,
            self.breaks.len(),
            if self.boundary_unverified > 0 {
                format!(" / 窗口边界未判定 {} 处", self.boundary_unverified)
            } else {
                String::new()
            }
        )
    }
}

/// 单链校验（§15.7「单链校验」、§15.2-7「定期完整性验证」）。
///
/// 输入必须是写入序：JSONL 的行序即追加序。校验按链独立推进，
/// 因此多条链交错写在同一文件里也不会互相误判。
pub fn verify_events(events: &[AuditEvent]) -> IntegrityReport {
    verify_with(events, None)
}

/// 时间窗口校验（§15.7「时间窗口校验」）。
///
/// 只校验落在窗口内的记录：窗口首条记录的 `PreviousEventHash` 指向窗口外的记录，
/// 无法判定，记入 `boundary_unverified` 而不是误报断链。
pub fn verify_window(events: &[AuditEvent], from_millis: i64, to_millis: i64) -> IntegrityReport {
    let filtered: Vec<AuditEvent> = events
        .iter()
        .filter(|event| {
            let at = event.occurred_at.unix_millis().unwrap_or(i64::MIN);
            (from_millis..=to_millis).contains(&at)
        })
        .cloned()
        .collect();
    verify_with(&filtered, Some((from_millis, to_millis)))
}

/// 单事件校验（§15.7「单事件校验」）。
///
/// 只能发现内容改写：插入与删除需要链上下文，见 [`verify_events`]。
pub fn verify_event(event: &AuditEvent) -> Result<(), BreakPoint> {
    let Some(integrity) = &event.integrity else {
        return Err(BreakPoint {
            reason: BreakReason::Unsigned,
            index: 0,
            event_id: Some(event.event_id),
            chain_id: None,
            sequence: None,
            expected: None,
            found: None,
            detail: "记录没有完整性元数据，无法校验".to_string(),
        });
    };
    if let Err(detail) = integrity.validate_shape() {
        return Err(BreakPoint {
            reason: BreakReason::Algorithm,
            index: 0,
            event_id: Some(event.event_id),
            chain_id: Some(integrity.chain_id.clone()),
            sequence: Some(integrity.sequence),
            expected: Some(HASH_ALGORITHM.to_string()),
            found: Some(integrity.hash_algorithm.clone()),
            detail,
        });
    }
    let payload = canonical_payload(event).map_err(|e| BreakPoint {
        reason: BreakReason::Rewritten,
        index: 0,
        event_id: Some(event.event_id),
        chain_id: Some(integrity.chain_id.clone()),
        sequence: Some(integrity.sequence),
        expected: None,
        found: None,
        detail: e.summary().to_string(),
    })?;
    let recomputed = seal_payload(&payload, &integrity.previous_event_hash);
    if recomputed != integrity.event_hash {
        return Err(BreakPoint {
            reason: BreakReason::Rewritten,
            index: 0,
            event_id: Some(event.event_id),
            chain_id: Some(integrity.chain_id.clone()),
            sequence: Some(integrity.sequence),
            expected: Some(integrity.event_hash.clone()),
            found: Some(recomputed),
            detail: "载荷与 EventHash 不符".to_string(),
        });
    }
    Ok(())
}

fn verify_with(events: &[AuditEvent], window: Option<(i64, i64)>) -> IntegrityReport {
    let mut heads: BTreeMap<String, ChainState> = BTreeMap::new();
    let mut seen: BTreeSet<EventId> = BTreeSet::new();
    let mut breaks: Vec<BreakPoint> = Vec::new();
    let mut verified = 0usize;
    let mut unsigned = 0usize;
    let mut boundary_unverified = 0usize;

    for (index, event) in events.iter().enumerate() {
        if !seen.insert(event.event_id) {
            breaks.push(BreakPoint {
                reason: BreakReason::Duplicate,
                index,
                event_id: Some(event.event_id),
                chain_id: event.integrity.as_ref().map(|i| i.chain_id.clone()),
                sequence: event.integrity.as_ref().map(|i| i.sequence),
                expected: None,
                found: None,
                detail: "同一 Event ID 出现两次，不得当作两次独立操作（§16.5）".to_string(),
            });
            continue;
        }
        let Some(integrity) = &event.integrity else {
            unsigned += 1;
            breaks.push(BreakPoint {
                reason: BreakReason::Unsigned,
                index,
                event_id: Some(event.event_id),
                chain_id: None,
                sequence: None,
                expected: None,
                found: None,
                detail: "记录缺完整性元数据，其真实性无法证明（§15.8 边界）".to_string(),
            });
            continue;
        };
        let expected_previous = heads
            .get(&integrity.chain_id)
            .map(|state| state.previous_hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.to_string());
        let expected_sequence = heads
            .get(&integrity.chain_id)
            .map(|state| state.sequence)
            .unwrap_or(0);

        if integrity.hash_algorithm != HASH_ALGORITHM {
            breaks.push(BreakPoint {
                reason: BreakReason::Algorithm,
                index,
                event_id: Some(event.event_id),
                chain_id: Some(integrity.chain_id.clone()),
                sequence: Some(integrity.sequence),
                expected: Some(HASH_ALGORITHM.to_string()),
                found: Some(integrity.hash_algorithm.clone()),
                detail: "哈希算法不受支持，链上后续记录一律无法信任".to_string(),
            });
        }
        let is_window_head = window.is_some() && expected_sequence == 0 && heads.is_empty();
        if integrity.previous_event_hash != expected_previous {
            if is_window_head {
                // 窗口起点之前没有可比对的记录：无法判定，不误报。
                boundary_unverified += 1;
            } else {
                breaks.push(BreakPoint {
                    reason: BreakReason::ChainMismatch,
                    index,
                    event_id: Some(event.event_id),
                    chain_id: Some(integrity.chain_id.clone()),
                    sequence: Some(integrity.sequence),
                    expected: Some(expected_previous.clone()),
                    found: Some(integrity.previous_event_hash.clone()),
                    detail: "前序哈希与链上前一条不符，可能存在插入、删除或重排".to_string(),
                });
            }
        }
        // 窗口起点豁免（首条不比对前序）与断号判定合进同一条件：
        // 嵌套 if 在这里没有分支价值，只让「什么时候不报断号」更难读。
        if integrity.sequence != expected_sequence + 1
            && !(window.is_some() && expected_sequence == 0)
        {
            breaks.push(BreakPoint {
                reason: BreakReason::SequenceGap,
                index,
                event_id: Some(event.event_id),
                chain_id: Some(integrity.chain_id.clone()),
                sequence: Some(integrity.sequence),
                expected: Some((expected_sequence + 1).to_string()),
                found: Some(integrity.sequence.to_string()),
                detail: "序列号不连续".to_string(),
            });
        }
        let payload = match canonical_payload(event) {
            Ok(payload) => payload,
            Err(e) => {
                breaks.push(BreakPoint {
                    reason: BreakReason::Rewritten,
                    index,
                    event_id: Some(event.event_id),
                    chain_id: Some(integrity.chain_id.clone()),
                    sequence: Some(integrity.sequence),
                    expected: None,
                    found: None,
                    detail: e.summary().to_string(),
                });
                continue;
            }
        };
        let recomputed = seal_payload(&payload, &integrity.previous_event_hash);
        if recomputed != integrity.event_hash {
            breaks.push(BreakPoint {
                reason: BreakReason::Rewritten,
                index,
                event_id: Some(event.event_id),
                chain_id: Some(integrity.chain_id.clone()),
                sequence: Some(integrity.sequence),
                expected: Some(integrity.event_hash.clone()),
                found: Some(recomputed),
                detail: "载荷与 EventHash 不符，内容已被改写".to_string(),
            });
        } else {
            verified += 1;
        }
        // 断链之后仍以本条为新链头继续，便于把后续所有异常一并暴露出来。
        heads.insert(
            integrity.chain_id.clone(),
            ChainState {
                previous_hash: integrity.event_hash.clone(),
                sequence: integrity.sequence,
            },
        );
    }

    let chains = heads.len();
    IntegrityReport {
        ordered: events.to_vec(),
        verified,
        unsigned,
        chains,
        breaks,
        boundary_unverified,
    }
}

/// 必须采用可靠写入策略的操作（§16.3 九类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CriticalOperation {
    /// 高风险操作授权
    HighRiskAuthorization,
    /// 审批结果
    ApprovalOutcome,
    /// 动态 Agent 加载
    DynamicAgentLoad,
    /// Heap Dump 启动
    HeapDumpStart,
    /// 动态探针安装
    DynamicProbeInstall,
    /// 生产安全策略修改
    ProductionPolicyChange,
    /// 紧急停止
    EmergencyStop,
    /// 敏感文件导出
    SensitiveFileExport,
    /// 权限授予和撤销
    PermissionGrantOrRevoke,
}

impl CriticalOperation {
    /// 全部九类（顺序即 §16.3 列表序）。
    pub const ALL: [CriticalOperation; 9] = [
        CriticalOperation::HighRiskAuthorization,
        CriticalOperation::ApprovalOutcome,
        CriticalOperation::DynamicAgentLoad,
        CriticalOperation::HeapDumpStart,
        CriticalOperation::DynamicProbeInstall,
        CriticalOperation::ProductionPolicyChange,
        CriticalOperation::EmergencyStop,
        CriticalOperation::SensitiveFileExport,
        CriticalOperation::PermissionGrantOrRevoke,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CriticalOperation::HighRiskAuthorization => "HIGH_RISK_AUTHORIZATION",
            CriticalOperation::ApprovalOutcome => "APPROVAL_OUTCOME",
            CriticalOperation::DynamicAgentLoad => "DYNAMIC_AGENT_LOAD",
            CriticalOperation::HeapDumpStart => "HEAP_DUMP_START",
            CriticalOperation::DynamicProbeInstall => "DYNAMIC_PROBE_INSTALL",
            CriticalOperation::ProductionPolicyChange => "PRODUCTION_POLICY_CHANGE",
            CriticalOperation::EmergencyStop => "EMERGENCY_STOP",
            CriticalOperation::SensitiveFileExport => "SENSITIVE_FILE_EXPORT",
            CriticalOperation::PermissionGrantOrRevoke => "PERMISSION_GRANT_OR_REVOKE",
        }
    }

    /// 由审计动作推导关键操作类别；无法归类时返回 `None`（普通记录）。
    pub const fn classify(action: AuditAction) -> Option<CriticalOperation> {
        match action {
            // 紧急停止不得被审计故障阻断，单独成类（§16.4 第 2 条）。
            AuditAction::EmergencyStop => Some(CriticalOperation::EmergencyStop),
            AuditAction::ConfigChange => Some(CriticalOperation::ProductionPolicyChange),
            AuditAction::PolicyDeny => Some(CriticalOperation::HighRiskAuthorization),
            AuditAction::DataExport => Some(CriticalOperation::SensitiveFileExport),
            AuditAction::OnlineDiagnostic | AuditAction::TaskSubmit => {
                Some(CriticalOperation::HeapDumpStart)
            }
            AuditAction::TaskCancel | AuditAction::TaskFinish | AuditAction::DataRead => None,
            AuditAction::Doctor => None,
        }
    }

    /// 是否为「安全保护类」操作：即使审计不可用也必须放行（§16.4 第 2 条）。
    pub const fn must_not_be_blocked(self) -> bool {
        matches!(self, CriticalOperation::EmergencyStop)
    }
}

/// 写入结果确认（§16.2 第 7 项「写入结果确认」+ §16.3「必须明确何时可靠持久化」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteConfirmation {
    /// 落盘完成时间
    pub persisted_at: Timestamp,
    /// 是否已同步到存储介质（`sync_all` 成功）
    pub durable: bool,
    /// 是否为延迟写入（审计故障期间进入缓冲，§16.4 第 4 条）
    pub delayed: bool,
    /// 本链序列号
    pub sequence: u64,
    /// 所属链
    pub chain_id: String,
}

/// 审计服务健康状态（§16.7 四态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuditHealth {
    /// 正常
    Normal,
    /// 降级：部分事件无法保证可靠记录
    Degraded,
    /// 本地缓冲：事件在内存/本地缓冲里等待补传
    LocalBuffering,
    /// 严重故障：审计不可用
    CriticalFailure,
}

impl AuditHealth {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AuditHealth::Normal => "NORMAL",
            AuditHealth::Degraded => "DEGRADED",
            AuditHealth::LocalBuffering => "LOCAL_BUFFERING",
            AuditHealth::CriticalFailure => "CRITICAL_FAILURE",
        }
    }

    /// 能否保证可靠写入。`false` 时禁止启动新的高风险操作（§16.4 第 1 条）。
    pub const fn can_reliably_record(self) -> bool {
        matches!(self, AuditHealth::Normal | AuditHealth::Degraded)
    }

    /// 是否需要人工处理（§16.7 末段）。
    pub const fn needs_human_action(self) -> bool {
        !matches!(self, AuditHealth::Normal)
    }

    /// 四态全集，供测试与文档引用。
    pub const ALL: [AuditHealth; 4] = [
        AuditHealth::Normal,
        AuditHealth::Degraded,
        AuditHealth::LocalBuffering,
        AuditHealth::CriticalFailure,
    ];
}

/// 降级期间必须能回答的四个问题（§16.7）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditDegradation {
    /// 当前健康态
    pub health: AuditHealth,
    /// 哪些事件仍能可靠记录
    pub still_reliable: String,
    /// 哪些操作被禁止
    pub blocked: Vec<CriticalOperation>,
    /// 哪些事件等待补传
    pub pending_replay: usize,
    /// 是否存在审计完整性风险（含风险说明）
    pub integrity_risk: String,
}

impl AuditHealth {
    /// 生成降级说明。缓冲条数由调用方提供，避免这里去摸 sink 的内部状态。
    pub fn describe(self, pending_replay: usize) -> AuditDegradation {
        let blocked: Vec<CriticalOperation> = if self.can_reliably_record() {
            Vec::new()
        } else {
            CriticalOperation::ALL
                .iter()
                .copied()
                .filter(|op| !op.must_not_be_blocked())
                .collect()
        };
        let still_reliable = match self {
            AuditHealth::Normal => "全部事件".to_string(),
            AuditHealth::Degraded => "已封印事件；但既有记录中存在无法证明真实性的条目".to_string(),
            AuditHealth::LocalBuffering => "仅紧急停止类事件进入本地缓冲".to_string(),
            AuditHealth::CriticalFailure => {
                "仅紧急停止类事件进入本地缓冲，其余事件无法记录".to_string()
            }
        };
        let integrity_risk = match self {
            AuditHealth::Normal => "无：链连续且全部记录已封印".to_string(),
            AuditHealth::Degraded => format!(
                "存在：未封印/断链记录 {pending_replay} 条，且链截断无法由本机独立发现（§15.8）"
            ),
            AuditHealth::LocalBuffering | AuditHealth::CriticalFailure => {
                format!("存在：{pending_replay} 条事件为延迟写入，进程崩溃即丢失（§16.4 第 3 条）")
            }
        };
        AuditDegradation {
            health: self,
            still_reliable,
            blocked,
            pending_replay,
            integrity_risk,
        }
    }
}

/// 紧急停止事件的本地持久化缓冲（§16.4 第 2/3 条）。
///
/// 审计不可用时，停止动作本身不能被阻断——但事件必须留在本地，恢复后补传，
/// 因此这里既写内存也尽力落盘（落盘失败仍不阻断，只把 `durable` 记为 `false`）。
#[derive(Debug)]
pub struct EmergencyBuffer {
    path: Option<PathBuf>,
    items: Mutex<Vec<AuditEvent>>,
}

impl Default for EmergencyBuffer {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl EmergencyBuffer {
    /// 纯内存缓冲（dry-run / 测试）。
    pub fn in_memory() -> Self {
        Self {
            path: None,
            items: Mutex::new(Vec::new()),
        }
    }

    /// 带本地文件的缓冲。目录不可用时退回内存，但记录不丢。
    pub fn with_file(path: impl AsRef<Path>) -> Self {
        Self {
            path: Some(path.as_ref().to_path_buf()),
            items: Mutex::new(Vec::new()),
        }
    }

    /// 放入一条事件；返回是否已落盘。
    pub fn push(&self, event: &AuditEvent) -> bool {
        self.items
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event.clone());
        match &self.path {
            Some(path) => serde_json::to_string(event)
                .ok()
                .and_then(|line| {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .ok()
                        .and_then(|mut file| {
                            use std::io::Write;
                            writeln!(file, "{line}")
                                .ok()
                                .and_then(|_| file.sync_all().ok())
                        })
                })
                .is_some(),
            None => false,
        }
    }

    /// 待补传条数。
    pub fn pending(&self) -> usize {
        self.items.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 取出并清空缓冲（补传时用）。
    pub fn drain(&self) -> Vec<AuditEvent> {
        std::mem::take(&mut *self.items.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuditAction, AuditOutcome};

    fn event(target: &str) -> AuditEvent {
        AuditEvent::new(
            "alice",
            AuditAction::OnlineDiagnostic,
            target,
            AuditOutcome::Allowed,
        )
    }

    #[test]
    fn chain_ids_are_stable_and_dimension_scoped() {
        assert_eq!(
            ChainDimensions::for_stream("cli").chain_id(),
            "tenant=UNKNOWN;organization=UNKNOWN;stream=cli;domain=UNKNOWN"
        );
        let dims = ChainDimensions {
            tenant: Some("t1".to_string()),
            audit_stream: Some("cli".to_string()),
            ..Default::default()
        };
        assert_ne!(
            dims.chain_id(),
            ChainDimensions::for_stream("cli").chain_id()
        );
        assert_eq!(
            ChainDimensions::default().chain_id(),
            "tenant=UNKNOWN;organization=UNKNOWN;stream=UNKNOWN;domain=UNKNOWN"
        );
    }

    #[test]
    fn ledger_links_each_record_to_its_predecessor() {
        let mut ledger = ChainLedger::new();
        let chain = ChainDimensions::for_stream("cli").chain_id();
        let first = event("pid=1");
        let p1 = canonical_payload(&first).unwrap();
        let m1 = ledger.seal(&chain, &p1);
        assert!(m1.is_genesis());
        assert_eq!(m1.sequence, 1);
        assert_eq!(m1.hash_algorithm, HASH_ALGORITHM);
        let mut first = first;
        first.integrity = Some(m1.clone());

        let second = event("pid=2");
        let p2 = canonical_payload(&second).unwrap();
        let m2 = ledger.seal(&chain, &p2);
        assert_eq!(m2.previous_event_hash, m1.event_hash, "必须前序相接");
        assert_eq!(m2.sequence, 2);
        assert_eq!(ledger.chain_count(), 1);
        assert_eq!(ledger.next_sequence(&chain), 3);
    }

    #[test]
    fn streams_chain_independently() {
        let mut ledger = ChainLedger::new();
        let cli = ChainDimensions::for_stream("cli").chain_id();
        let desktop = ChainDimensions::for_stream("desktop").chain_id();
        let a = ledger.seal(&cli, "a");
        let b = ledger.seal(&desktop, "b");
        assert_eq!(a.previous_event_hash, GENESIS_HASH);
        assert_eq!(b.previous_event_hash, GENESIS_HASH, "分链各自从链头起算");
        assert_eq!(ledger.chain_count(), 2);
    }

    #[test]
    fn canonical_payload_excludes_integrity_and_orders_keys() {
        let mut e = event("pid=1");
        let payload = canonical_payload(&e).unwrap();
        assert!(!payload.contains(INTEGRITY_FIELD), "{payload}");
        let alpha = payload.find("\"action\"").expect("有 action");
        let zeta = payload.find("\"trace_id\"").expect("有 trace_id");
        assert!(
            alpha < zeta,
            "serde_json 按键排序，链计算才与字段声明顺序无关"
        );
        e.integrity = Some(IntegrityMetadata::seal(&payload, GENESIS_HASH, "c", 1));
        assert_eq!(
            canonical_payload(&e).unwrap(),
            payload,
            "封印不得改变规范化载荷，否则自检必然失败"
        );
    }

    #[test]
    fn verify_detects_rewrite_insertion_and_deletion() {
        let chain = ChainDimensions::for_stream("cli").chain_id();
        let mut ledger = ChainLedger::new();
        let mut events = Vec::new();
        for i in 0..5 {
            let mut e = event(&format!("pid={i}"));
            let payload = canonical_payload(&e).unwrap();
            let meta = ledger.seal(&chain, &payload);
            e.integrity = Some(meta);
            events.push(e);
        }
        let intact = verify_events(&events);
        assert!(intact.is_intact(), "{}", intact.summary());
        assert_eq!(intact.verified, 5);
        assert_eq!(intact.chains, 1);
        assert!(intact.breaks.is_empty(), "{}", intact.summary());
        assert_eq!(intact.first_tamper(), None);

        // 改写中间记录的载荷
        let mut rewritten = events.clone();
        rewritten[2].detail = Some("偷偷改掉".to_string());
        let report = verify_events(&rewritten);
        let break_point = report.first_tamper().expect("必须检出改写");
        assert_eq!(break_point.reason, BreakReason::Rewritten);
        assert_eq!(break_point.index, 2, "必须定位到被改的那条");

        // 插入一条未经签名的记录：它自己无法被证明，且不得把链冲正常
        let mut inserted = events.clone();
        inserted.insert(2, event("pid=injected"));
        let report = verify_events(&inserted);
        let reasons: Vec<BreakReason> = report.breaks.iter().map(|b| b.reason).collect();
        assert!(reasons.contains(&BreakReason::Unsigned), "{reasons:?}");

        // 插入一条「从另一条链拆过来的已封印记录」：前序哈希瞒不了本链
        let mut foreign = ChainLedger::new();
        let mut rogue = event("pid=rogue");
        rogue.integrity = Some(foreign.seal(&chain, &canonical_payload(&rogue).unwrap()));
        let mut spliced = events.clone();
        spliced.insert(2, rogue);
        let report = verify_events(&spliced);
        assert_eq!(
            report.first_tamper().map(|b| b.reason),
            Some(BreakReason::ChainMismatch),
            "拼接的已封印记录必须表现为前序哈希不符：{}",
            report.summary()
        );

        // 删除一条
        let mut deleted = events.clone();
        deleted.remove(2);
        let report = verify_events(&deleted);
        assert_eq!(
            report.first_tamper().map(|b| b.reason),
            Some(BreakReason::ChainMismatch),
            "删除必须表现为后继前序哈希不符"
        );

        // 重排
        let mut shuffled = events.clone();
        shuffled.swap(1, 2);
        let report = verify_events(&shuffled);
        assert!(!report.is_intact(), "重排必须被检出");
    }

    #[test]
    fn duplicate_event_id_is_reported_not_double_counted() {
        let mut e = event("pid=1");
        let chain = ChainDimensions::for_stream("cli").chain_id();
        let mut ledger = ChainLedger::new();
        let meta = ledger.seal(&chain, &canonical_payload(&e).unwrap());
        e.integrity = Some(meta);
        let report = verify_events(&[e.clone(), e]);
        assert!(report
            .breaks
            .iter()
            .any(|b| b.reason == BreakReason::Duplicate));
        assert_eq!(report.verified, 1, "重复记录不得计为两次成功");
    }

    #[test]
    fn sequence_gap_is_detected() {
        let mut e = event("pid=1");
        e.integrity = Some(IntegrityMetadata {
            event_hash: seal_payload(&canonical_payload(&e).unwrap(), GENESIS_HASH),
            previous_event_hash: GENESIS_HASH.to_string(),
            hash_algorithm: HASH_ALGORITHM.to_string(),
            chain_id: "c".to_string(),
            sequence: 7,
        });
        let report = verify_events(&[e]);
        assert!(report
            .breaks
            .iter()
            .any(|b| b.reason == BreakReason::SequenceGap));
    }

    #[test]
    fn single_event_check_cannot_prove_chain_continuity() {
        let mut e = event("pid=1");
        let chain = ChainDimensions::for_stream("cli").chain_id();
        let mut ledger = ChainLedger::new();
        e.integrity = Some(ledger.seal(&chain, &canonical_payload(&e).unwrap()));
        assert_eq!(verify_event(&e), Ok(()), "未封印记录必须报错");
        let unsigned = event("pid=2");
        assert_eq!(
            verify_event(&unsigned).err().map(|b| b.reason),
            Some(BreakReason::Unsigned)
        );
    }

    #[test]
    fn window_verification_marks_boundary_instead_of_breaking() {
        let chain = ChainDimensions::for_stream("cli").chain_id();
        let mut ledger = ChainLedger::new();
        let mut events = Vec::new();
        let base = 1_700_000_000_000i64;
        for i in 0..4 {
            let mut e = event(&format!("pid={i}"));
            let at = (base + i * 1_000) * 1_000_000;
            // 必须在封印之前定稿时间：否则事后改 `occurred_at` 就是真实的载荷改写
            e.occurred_at.raw_value = at;
            e.occurred_at.normalized_value = Some(at);
            let meta = ledger.seal(&chain, &canonical_payload(&e).unwrap());
            e.integrity = Some(meta);
            events.push(e);
        }
        let report = verify_window(&events, base + 2_000, base + 3_000);
        assert_eq!(report.len(), 2, "窗口内只应有两条");
        assert!(report.is_intact(), "{}", report.summary());
        assert_eq!(
            report.boundary_unverified, 1,
            "窗口首条的前序在窗口外，必须标为未判定而不是断链"
        );
    }

    #[test]
    fn recovery_adopts_existing_chain_heads() {
        let chain = ChainDimensions::for_stream("cli").chain_id();
        let mut first_pass = ChainLedger::new();
        let mut events = Vec::new();
        for i in 0..3 {
            let mut e = event(&format!("pid={i}"));
            let meta = first_pass.seal(&chain, &canonical_payload(&e).unwrap());
            e.integrity = Some(meta);
            events.push(e);
        }
        let mut restart = ChainLedger::new();
        let report = restart.recover(&events);
        assert!(report.is_intact());
        assert_eq!(restart.next_sequence(&chain), 4, "重启后必须接上原链头");
        assert!(
            restart.is_duplicate(events[1].event_id),
            "已见 Event ID 必须恢复"
        );
        let mut fresh = event("pid=3");
        fresh.integrity = Some(restart.seal(&chain, &canonical_payload(&fresh).unwrap()));
        events.push(fresh);
        assert!(verify_events(&events).is_intact(), "跨重启仍需链连续");
    }

    #[test]
    fn critical_operations_cover_nine_categories() {
        assert_eq!(CriticalOperation::ALL.len(), 9, "§16.3 必须九类");
        let labels: Vec<&str> = CriticalOperation::ALL.iter().map(|o| o.label()).collect();
        assert!(labels.contains(&"EMERGENCY_STOP"));
        assert!(labels.contains(&"DYNAMIC_PROBE_INSTALL"));
        assert!(labels.contains(&"PERMISSION_GRANT_OR_REVOKE"));
        assert!(CriticalOperation::EmergencyStop.must_not_be_blocked());
        assert!(!CriticalOperation::HeapDumpStart.must_not_be_blocked());
        assert_eq!(
            CriticalOperation::classify(AuditAction::EmergencyStop),
            Some(CriticalOperation::EmergencyStop)
        );
        assert_eq!(
            CriticalOperation::classify(AuditAction::DataExport),
            Some(CriticalOperation::SensitiveFileExport)
        );
        assert_eq!(CriticalOperation::classify(AuditAction::Doctor), None);
    }

    #[test]
    fn health_states_answer_four_questions() {
        assert_eq!(AuditHealth::ALL.len(), 4);
        assert_eq!(AuditHealth::LocalBuffering.label(), "LOCAL_BUFFERING");
        assert!(AuditHealth::Normal.can_reliably_record());
        assert!(!AuditHealth::CriticalFailure.can_reliably_record());
        let degradation = AuditHealth::CriticalFailure.describe(2);
        assert_eq!(degradation.blocked.len(), 8, "只放行紧急停止");
        assert_eq!(degradation.pending_replay, 2);
        assert!(degradation.integrity_risk.starts_with("存在"));
        assert!(degradation.health.needs_human_action());
        assert!(AuditHealth::Normal.describe(0).blocked.is_empty());
    }

    #[test]
    fn emergency_buffer_keeps_events_without_blocking() {
        let memory = EmergencyBuffer::in_memory();
        assert!(!memory.push(&event("pid=1")), "纯内存缓冲不能声称已落盘");
        assert_eq!(memory.pending(), 1);

        let dir = tempfile::tempdir().unwrap();
        let buffer = EmergencyBuffer::with_file(dir.path().join("emergency.jsonl"));
        assert!(buffer.push(&event("pid=2")), "文件缓冲应报告已落盘");
        assert!(buffer.push(&event("pid=3")));
        assert_eq!(buffer.pending(), 2);
        let drained = buffer.drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(buffer.pending(), 0, "补传后缓冲必须清空");
        let lines = std::fs::read_to_string(dir.path().join("emergency.jsonl")).unwrap();
        assert_eq!(lines.lines().count(), 2, "缓冲必须可跨进程重启保存");
    }

    #[test]
    fn not_implemented_list_is_explicit() {
        assert!(NOT_IMPLEMENTED.len() >= 4);
        assert!(NOT_IMPLEMENTED
            .iter()
            .any(|(item, _)| item.contains("Merkle")));
        assert!(NOT_IMPLEMENTED
            .iter()
            .any(|(item, _)| item.contains("外部")));
        assert!(IMPLEMENTED
            .iter()
            .any(|(item, _)| item.contains("定期完整性验证")));
    }
}
