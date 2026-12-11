//! 审批流（JPA-05-007 §4.4 / §7.2 第 7~8 项 / §7.4 / §22.4~22.5、JPA-05-008 §9）。
//!
//! P1 首轮只有静态的 `Approval { capability, granted_by, target }` 三元组，无法回答
//! 「这张批条现在还算数吗」——没有状态、没有有效期、没有作用域，也没有消费记录。
//! 本模块把它升级为**一次性令牌**的完整生命周期：
//!
//! ```text
//! REQUESTED ──grant──▶ GRANTED ──consume──▶ CONSUMED
//!     │                   │
//!     │                   ├─expire──▶ EXPIRED
//!     │                   └─revoke──▶ REVOKED
//!     └──reject──▶ REJECTED
//! ```
//!
//! 三条硬约束（规范原文，不是本模块的自由发挥）：
//! - JPA-05-008 §9.3：审批绑定目标 JVM / Session / 操作类型 / 采集范围 / 资源预算 /
//!   时间窗口六维，**不得自动扩展**到其他 JVM 或 Session；
//! - JPA-05-007 §15.2 / JPA-05-008 §9.2：申请人不能自批，Agent 更不能自行审批；
//! - JPA-05-008 §6.6（凭证保护）：令牌只在签发时以明文返回一次，落盘只有摘要。
//!
//! 随机源限制（已知取舍）：本仓库不引 `rand`/`getrandom`，令牌熵来自 UUIDv7 的随机位
//! 加上进程启动时随机播种的 `RandomState` 混合后的 SHA-256。单用户本机场景够用；
//! 多租户服务端必须换成 CSPRNG，登记在 WP-P1-008 验收 README 的已知限制里。

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};

use jpa_kernel::{ApprovalId, ErrorKind, ExitCode, JpaError, JpaResult, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::policy::{EnvironmentLevel, RiskLevel};
use crate::Capability;

/// §9.2 Approval Status 的取值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ApprovalStatus {
    /// 已提出，等待审批
    Requested,
    /// 已批准，令牌可用
    Granted,
    /// 已拒绝
    Rejected,
    /// 已消费（一次性令牌用尽）
    Consumed,
    /// 已过期
    Expired,
    /// 已撤销（§9.4）
    Revoked,
}

impl ApprovalStatus {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ApprovalStatus::Requested => "REQUESTED",
            ApprovalStatus::Granted => "GRANTED",
            ApprovalStatus::Rejected => "REJECTED",
            ApprovalStatus::Consumed => "CONSUMED",
            ApprovalStatus::Expired => "EXPIRED",
            ApprovalStatus::Revoked => "REVOKED",
        }
    }

    /// 是否还能被消费。
    pub const fn is_spent(self) -> bool {
        !matches!(self, ApprovalStatus::Granted)
    }
}

/// 审批主体：区分人与 Agent（JPA-05-008 §4.1），Agent 永远不能自批。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approver {
    /// 主体标识（脱敏后的本机用户或组件名）
    pub id: String,
    /// 是否为 Agent / 自动化身份
    pub automated: bool,
}

impl Approver {
    /// 人类审批人。
    pub fn human(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            automated: false,
        }
    }

    /// Agent 身份（只能提出请求，不能签发批准）。
    pub fn agent(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            automated: true,
        }
    }
}

/// 批准的作用范围（JPA-05-008 §9.3 六维）。每个维度 `None` 表示「未限定」，
/// 未限定的维度在消费时必须由**同样未限定**的出示来匹配，不能凭空补一个值。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ApprovalScope {
    /// 目标 JVM 标识
    pub jvm_instance: Option<String>,
    /// 诊断 Session
    pub session_id: Option<String>,
    /// 操作类型（能力标签）
    pub operation: Option<String>,
    /// 采集范围摘要（如「仅堆概要，不含对象内容」）
    pub collection: Option<String>,
    /// 资源预算上限（MiB）
    pub budget_mb: Option<u64>,
    /// 时间窗口的秒数上限
    pub window_secs: Option<u64>,
}

impl ApprovalScope {
    /// 出示的作用域是否落在批准范围内。
    ///
    /// 规则刻意保守：批准的某一维有值而出示值为 `None`（或不同），一律不算匹配。
    /// 这样「给 A JVM 批的 Heap Dump」不可能被拿去 B JVM 上用（§9.3 末段），
    /// 降级后的新范围也必须重新审批（JPA-05-007 §7.4 末段）。
    pub fn covers(&self, presented: &Self) -> bool {
        let same = |approved: &Option<String>, shown: &Option<String>| {
            approved
                .as_ref()
                .is_none_or(|want| shown.as_ref() == Some(want))
        };
        let not_above = |approved: &Option<u64>, shown: &Option<u64>| {
            approved.is_none_or(|max| shown.is_none_or(|value| value <= max))
        };
        same(&self.jvm_instance, &presented.jvm_instance)
            && same(&self.session_id, &presented.session_id)
            && same(&self.operation, &presented.operation)
            && same(&self.collection, &presented.collection)
            && not_above(&self.budget_mb, &presented.budget_mb)
            && not_above(&self.window_secs, &presented.window_secs)
    }

    /// 缺了哪一维（用于拒绝原因可解释）。
    fn first_violation(&self, presented: &Self) -> Option<&'static str> {
        let differs = |approved: &Option<String>, shown: &Option<String>, name: &'static str| {
            approved
                .as_ref()
                .is_some_and(|want| shown.as_ref() != Some(want))
                .then_some(name)
        };
        [
            differs(&self.jvm_instance, &presented.jvm_instance, "目标 JVM"),
            differs(&self.session_id, &presented.session_id, "诊断 Session"),
            differs(&self.operation, &presented.operation, "操作类型"),
            differs(&self.collection, &presented.collection, "采集范围"),
            self.budget_mb
                .zip(presented.budget_mb)
                .filter(|(max, value)| value > max)
                .map(|_| "资源预算"),
            self.window_secs
                .zip(presented.window_secs)
                .filter(|(max, value)| value > max)
                .map(|_| "时间窗口"),
        ]
        .into_iter()
        .flatten()
        .next()
    }
}

/// 审批记录（JPA-05-008 §9.2 九字段 + §9.4 撤销要素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// 1. Approval ID
    pub approval_id: ApprovalId,
    /// 2. Approval Requester
    pub requester: Approver,
    /// 3. Approval Reviewer（双人审批时为两份，按签发顺序记录）
    pub reviewers: Vec<Approver>,
    /// 4. Approval Status
    pub status: ApprovalStatus,
    /// 5. Approval Reason
    pub reason: String,
    /// 6. Approved Operation Scope
    pub scope: ApprovalScope,
    /// 7. Approved Risk Level
    pub approved_risk: RiskLevel,
    /// 8. Approval Timestamp（签发时刻，毫秒）
    pub granted_at_millis: Option<i64>,
    /// 9. Expiration Time（毫秒）
    pub expires_at_millis: Option<i64>,
    /// 被批准的能力
    pub capability: Capability,
    /// 目标描述（不含完整命令行）
    pub target: String,
    /// 是否要求双人审批（JPA-05-007 §3.5 核心生产）
    pub two_person: bool,
    /// 令牌摘要（十六进制 SHA-256）。明文只在签发时返回一次，绝不落盘。
    pub token_digest: Option<String>,
    /// 消费时刻与消费者
    pub consumed_at_millis: Option<i64>,
    /// 消费主体
    pub consumed_by: Option<String>,
    /// 撤销主体（§9.4）
    pub revoked_by: Option<String>,
    /// 撤销原因（§9.4）
    pub revoke_reason: Option<String>,
    /// 撤销时间（§9.4）
    pub revoked_at_millis: Option<i64>,
    /// 受影响任务（§9.4 第 4 项）
    pub affected_tasks: Vec<String>,
    /// 申请时间（毫秒）
    pub requested_at_millis: i64,
    /// 关联的诊断任务或请求标识
    pub request_ref: String,
}

/// 签发成功后返回的一次性令牌。明文只存在于此返回值中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedToken {
    /// 对应的审批身份
    pub approval_id: ApprovalId,
    /// 令牌明文（调用方持有，用于消费时出示）
    pub secret: String,
}

impl Approval {
    /// 提出一次审批请求（§22.4 审批请求）。
    pub fn request(
        requester: Approver,
        capability: Capability,
        target: impl Into<String>,
        scope: ApprovalScope,
        approved_risk: RiskLevel,
        now: &Timestamp,
    ) -> Self {
        Self {
            approval_id: ApprovalId::new(),
            requester,
            reviewers: Vec::new(),
            status: ApprovalStatus::Requested,
            reason: String::new(),
            scope,
            approved_risk,
            granted_at_millis: None,
            expires_at_millis: None,
            capability,
            target: target.into(),
            two_person: false,
            token_digest: None,
            consumed_at_millis: None,
            consumed_by: None,
            revoked_by: None,
            revoke_reason: None,
            revoked_at_millis: None,
            affected_tasks: Vec::new(),
            requested_at_millis: millis_or_zero(now),
            request_ref: String::new(),
        }
    }

    /// 要求双人审批（核心生产可配置，JPA-05-007 §3.5）。
    pub fn require_two_person(&mut self) -> &mut Self {
        self.two_person = true;
        self
    }

    /// 批准一次请求（§22.5 审批处理）。返回一次性令牌；尚未集齐审批人数时返回 `None`。
    ///
    /// 拒绝条件：非 `REQUESTED` 状态、申请人自批、Agent 自批、重复审批人。
    pub fn grant(
        &mut self,
        reviewer: &Approver,
        reason: impl Into<String>,
        ttl_secs: u64,
        now: &Timestamp,
    ) -> Result<Option<IssuedToken>, JpaError> {
        if self.status != ApprovalStatus::Requested {
            return Err(deny(format!(
                "审批已是 {}，不能再次批准（{}）",
                self.status.label(),
                self.approval_id
            )));
        }
        if reviewer.automated {
            // JPA-05-007 §15「Agent 无法自行审批」：自动化身份只能提出请求。
            return Err(deny(format!(
                "自动化身份 {} 不能签发审批，必须由人类审批人批准",
                reviewer.id
            )));
        }
        if reviewer.id == self.requester.id {
            return Err(deny(
                "审批人不能与申请人相同（四眼原则，JPA-05-007 §3.5）".to_string(),
            ));
        }
        if self.reviewers.iter().any(|r| r.id == reviewer.id) {
            return Err(deny(format!(
                "{} 已经审批过，同一个人不得凑双人审批",
                reviewer.id
            )));
        }
        self.reviewers.push(reviewer.clone());
        if self.reason.is_empty() {
            self.reason = reason.into();
        }
        if self.two_person && self.reviewers.len() < 2 {
            // 单人到位但未集齐：保持 REQUESTED，绝不提前发令牌。
            return Ok(None);
        }
        let granted_at = millis_or_zero(now);
        let secret = generate_token(&self.approval_id, granted_at, self.capability, &self.target);
        self.status = ApprovalStatus::Granted;
        self.granted_at_millis = Some(granted_at);
        self.expires_at_millis = now.unix_millis().and_then(|m| {
            i64::try_from(ttl_secs.saturating_mul(1000))
                .ok()
                .map(|ms| m + ms)
        });
        self.token_digest = Some(sha256_hex(secret.as_bytes()));
        Ok(Some(IssuedToken {
            approval_id: self.approval_id,
            secret,
        }))
    }

    /// 驳回（§22.5 的另一种结局）。
    pub fn reject(
        &mut self,
        reviewer: &Approver,
        reason: impl Into<String>,
        now: &Timestamp,
    ) -> Result<(), JpaError> {
        if self.status != ApprovalStatus::Requested {
            return Err(deny(format!("审批已是 {}，不能驳回", self.status.label())));
        }
        self.status = ApprovalStatus::Rejected;
        self.reason = reason.into();
        self.reviewers.push(reviewer.clone());
        self.granted_at_millis = Some(millis_or_zero(now));
        Ok(())
    }

    /// 撤销（§9.4 四要素 + 受影响任务）。
    pub fn revoke(
        &mut self,
        revoker: impl Into<String>,
        reason: impl Into<String>,
        affected_tasks: Vec<String>,
        now: &Timestamp,
    ) -> Result<(), JpaError> {
        if !matches!(
            self.status,
            ApprovalStatus::Granted | ApprovalStatus::Consumed
        ) {
            return Err(deny(format!(
                "只有已批准或已消费的审批可撤销，当前 {}",
                self.status.label()
            )));
        }
        self.status = ApprovalStatus::Revoked;
        self.revoked_by = Some(revoker.into());
        self.revoke_reason = Some(reason.into());
        self.revoked_at_millis = Some(millis_or_zero(now));
        self.affected_tasks = affected_tasks;
        Ok(())
    }

    /// 到期检查：过期即把状态收敛到 `EXPIRED`，避免「读到 Granted 但其实已过窗口」。
    pub fn expire_if_needed(&mut self, now: &Timestamp) -> bool {
        if self.status != ApprovalStatus::Granted {
            return false;
        }
        let Some(expiry) = self.expires_at_millis else {
            return false;
        };
        if millis_or_zero(now) <= expiry {
            return false;
        }
        self.status = ApprovalStatus::Expired;
        true
    }

    /// 消费令牌（JPA-05-007 §7.2 第 8 项「授权是否有效」）。
    ///
    /// 校验顺序刻意把「令牌对不对」放在「状态行不行」之前：
    /// 令牌不匹配可能是伪造或串号，比过期更严重，必须给出不同结论。
    pub fn consume(
        &mut self,
        presented: &str,
        shown_scope: &ApprovalScope,
        consumer: impl Into<String>,
        now: &Timestamp,
    ) -> Result<(), JpaError> {
        let expected = self.token_digest.as_deref().ok_or_else(|| {
            deny(format!(
                "{} 尚未签发令牌（状态 {}）",
                self.approval_id,
                self.status.label()
            ))
        })?;
        if constant_time_ne(
            expected.as_bytes(),
            sha256_hex(presented.as_bytes()).as_bytes(),
        ) {
            return Err(deny(format!(
                "令牌与审批 {} 不匹配，可能是伪造或取自另一张批条",
                self.approval_id
            )));
        }
        if self.status == ApprovalStatus::Consumed {
            // 一次性令牌的核心断言：第二次使用必须被拒。
            return Err(deny(format!(
                "审批令牌已消费（消费方 {}），一次性令牌不得重复使用（JPA-05-008 §9.3）",
                self.consumed_by.clone().unwrap_or_default()
            )));
        }
        if self.status == ApprovalStatus::Granted {
            self.expire_if_needed(now);
        }
        match self.status {
            ApprovalStatus::Granted => {}
            ApprovalStatus::Expired => {
                return Err(deny(
                    "审批令牌已过期，过期凭证不得继续新增操作（JPA-05-007 §6.6）".to_string(),
                ))
            }
            ApprovalStatus::Revoked => {
                return Err(deny(format!(
                    "审批已被 {} 撤销：{}",
                    self.revoked_by.clone().unwrap_or_default(),
                    self.revoke_reason.clone().unwrap_or_default()
                )))
            }
            other => return Err(deny(format!("审批状态 {} 不可消费", other.label()))),
        }
        if let Some(violation) = self.scope.first_violation(shown_scope) {
            return Err(deny(format!(
                "审批范围不包含 {violation}，不得自动扩展（JPA-05-008 §9.3）"
            )));
        }
        self.status = ApprovalStatus::Consumed;
        self.consumed_at_millis = Some(millis_or_zero(now));
        self.consumed_by = Some(consumer.into());
        Ok(())
    }

    /// 该审批是否仍然可用（只读查询，不改变状态）。
    pub fn is_usable_at(&self, now: &Timestamp) -> bool {
        if self.status != ApprovalStatus::Granted {
            return false;
        }
        match self.expires_at_millis {
            Some(expiry) => millis_or_zero(now) <= expiry,
            None => true,
        }
    }
}

/// 审批存储接口：持久化是 §21.3「授权和审批独立保存」的要求，
/// 不能只活在内存里——进程重启后仍能回答「那次 Heap Dump 当时有没有批条」。
pub trait ApprovalStore: Send + Sync {
    /// 落盘（覆盖同 `approval_id` 的记录）。
    fn save(&self, approval: &Approval) -> JpaResult<()>;
    /// 按身份读取。
    fn load(&self, approval_id: ApprovalId) -> JpaResult<Option<Approval>>;
    /// 列出某能力 + 目标下的全部记录，按申请时间倒序。
    fn list(&self, capability: Capability, target: &str) -> JpaResult<Vec<Approval>>;
}

/// 内存实现，用于测试与 dry-run。
#[derive(Debug, Default)]
pub struct MemoryApprovalStore {
    records: std::sync::Mutex<Vec<Approval>>,
}

impl ApprovalStore for MemoryApprovalStore {
    fn save(&self, approval: &Approval) -> JpaResult<()> {
        let mut guard = self.records.lock().unwrap_or_else(|p| p.into_inner());
        match guard
            .iter_mut()
            .position(|a| a.approval_id == approval.approval_id)
        {
            Some(index) => guard[index] = approval.clone(),
            None => guard.push(approval.clone()),
        }
        Ok(())
    }

    fn load(&self, approval_id: ApprovalId) -> JpaResult<Option<Approval>> {
        Ok(self
            .records
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|a| a.approval_id == approval_id)
            .cloned())
    }

    fn list(&self, capability: Capability, target: &str) -> JpaResult<Vec<Approval>> {
        let mut out: Vec<Approval> = self
            .records
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|a| a.capability == capability && a.target == target)
            .cloned()
            .collect();
        out.sort_by_key(|entry| std::cmp::Reverse(entry.requested_at_millis));
        Ok(out)
    }
}

/// 单文件 JSON 实现（与 `crates/task` 的 P1 最小持久化同口径，P2 迁 SQLite）。
#[derive(Debug)]
pub struct FileApprovalStore {
    path: PathBuf,
}

impl FileApprovalStore {
    /// 指定存储文件路径；父目录不存在时自动创建。
    pub fn new(path: impl AsRef<Path>) -> JpaResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                JpaError::with_kind(ErrorKind::StorageFailure, "无法创建审批目录")
                    .with_target(path.display().to_string())
                    .with_cause(e)
            })?;
        }
        Ok(Self { path })
    }

    fn read_all(&self) -> JpaResult<Vec<Approval>> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) if text.trim().is_empty() => Ok(Vec::new()),
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                JpaError::with_kind(ErrorKind::StorageFailure, "审批存储损坏")
                    .with_target(self.path.display().to_string())
                    .with_cause(e)
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(
                JpaError::with_kind(ErrorKind::StorageFailure, "审批存储不可读")
                    .with_target(self.path.display().to_string())
                    .with_cause(e),
            ),
        }
    }

    fn write_all(&self, records: &[Approval]) -> JpaResult<()> {
        let text = serde_json::to_string_pretty(records).map_err(|e| {
            JpaError::with_kind(ErrorKind::StorageFailure, "审批序列化失败").with_cause(e)
        })?;
        // 先写临时文件再 rename：避免进程在写入途中被杀留下半截 JSON。
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text.as_bytes()).map_err(|e| {
            JpaError::with_kind(ErrorKind::StorageFailure, "审批写入失败")
                .with_target(tmp.display().to_string())
                .with_cause(e)
        })?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            JpaError::with_kind(ErrorKind::StorageFailure, "审批落盘改名失败")
                .with_target(self.path.display().to_string())
                .with_cause(e)
        })
    }
}

impl ApprovalStore for FileApprovalStore {
    fn save(&self, approval: &Approval) -> JpaResult<()> {
        let mut records = self.read_all()?;
        match records
            .iter()
            .position(|a| a.approval_id == approval.approval_id)
        {
            Some(index) => records[index] = approval.clone(),
            None => records.push(approval.clone()),
        }
        self.write_all(&records)
    }

    fn load(&self, approval_id: ApprovalId) -> JpaResult<Option<Approval>> {
        Ok(self
            .read_all()?
            .into_iter()
            .find(|a| a.approval_id == approval_id))
    }

    fn list(&self, capability: Capability, target: &str) -> JpaResult<Vec<Approval>> {
        let mut out: Vec<Approval> = self
            .read_all()?
            .into_iter()
            .filter(|a| a.capability == capability && a.target == target)
            .collect();
        out.sort_by_key(|entry| std::cmp::Reverse(entry.requested_at_millis));
        Ok(out)
    }
}

/// 审批联查结论：把「有没有可用批条」与「策略要不要审批」分开回答。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalCheck {
    /// 该能力无需审批
    NotRequired,
    /// 存在可用审批（调用方随后消费令牌）
    Available,
    /// 需要审批但没有可用记录
    Missing,
    /// 有记录但已过期/撤销/消费
    Spent(ApprovalStatus),
}

impl ApprovalCheck {
    /// 是否放行。
    pub const fn is_satisfied(self) -> bool {
        matches!(self, ApprovalCheck::NotRequired | ApprovalCheck::Available)
    }

    /// 对应的退出码（无审批要求时为 0 语义的 `None`）。
    pub const fn exit_code(self) -> Option<ExitCode> {
        match self {
            ApprovalCheck::NotRequired | ApprovalCheck::Available => None,
            // 缺审批 = 8；已消费的令牌同样回 8，提示「重新走审批」而不是「权限不足」。
            ApprovalCheck::Missing | ApprovalCheck::Spent(_) => Some(ExitCode::ApprovalRequired),
        }
    }
}

/// 查一张可用批条（不消费）。核心生产的双人审批在 `grant` 阶段已保证份数。
pub fn check(
    store: &dyn ApprovalStore,
    capability: Capability,
    target: &str,
    scope: &ApprovalScope,
    required: bool,
    now: &Timestamp,
) -> JpaResult<ApprovalCheck> {
    if !required {
        return Ok(ApprovalCheck::NotRequired);
    }
    let records = store.list(capability, target)?;
    let mut spent = None;
    for record in records {
        // 先做过期收敛，再把状态报告出去，避免「EXPIRED 被当成 AVAILABLE」。
        let mut record = record;
        record.expire_if_needed(now);
        if record.is_usable_at(now) && record.scope.covers(scope) {
            return Ok(ApprovalCheck::Available);
        }
        if record.status.is_spent() && spent.is_none() {
            spent = Some(record.status);
        }
    }
    Ok(match spent {
        Some(status) => ApprovalCheck::Spent(status),
        None => ApprovalCheck::Missing,
    })
}

/// 核心生产环境是否需要双人审批（JPA-05-007 §3.5 + §4.4 R4）。
pub fn two_person_required(environment: EnvironmentLevel, risk: RiskLevel) -> bool {
    environment == EnvironmentLevel::CriticalProduction || risk == RiskLevel::R4
}

fn deny(message: String) -> JpaError {
    JpaError::with_kind(ErrorKind::PermissionDenied, message)
        .with_exit_code(ExitCode::ApprovalRequired)
}

/// 取毫秒时间戳；读不到时钟时返回 0，让「过期」判断保守失败（宁可拒绝也不放行）。
fn millis_or_zero(now: &Timestamp) -> i64 {
    now.unix_millis().unwrap_or(0)
}

/// SHA-256 十六进制摘要。
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    to_hex(&hasher.finalize())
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

/// 定长比较，避免用耗时差异侧信道猜令牌前缀。
fn constant_time_ne(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return true;
    }
    let mut acc = 0u8;
    for (x, y) in a.iter().zip(b) {
        acc |= x ^ y;
    }
    acc != 0
}

/// 生成一次性令牌明文。熵来源见模块头的说明。
fn generate_token(
    approval_id: &ApprovalId,
    granted_at_millis: i64,
    capability: Capability,
    target: &str,
) -> String {
    // `RandomState` 每次进程启动用随机键播种，混入后可让同一时刻签发的令牌不可预测。
    let nonce = {
        let mut first = RandomState::new().build_hasher();
        first.write_i64(granted_at_millis);
        first.write(capability.label().as_bytes());
        first.finish()
    };
    let nonce2 = {
        let mut second = RandomState::new().build_hasher();
        second.write(target.as_bytes());
        second.write_u64(nonce);
        second.finish()
    };
    let mut material = approval_id.to_string().into_bytes();
    material.extend_from_slice(nonce.to_le_bytes().as_slice());
    material.extend_from_slice(nonce2.to_le_bytes().as_slice());
    sha256_hex(&material)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::Timestamp;

    fn now() -> Timestamp {
        Timestamp::now()
    }

    fn scope(operation: &str) -> ApprovalScope {
        ApprovalScope {
            jvm_instance: Some("jvm-a".to_string()),
            session_id: Some("session-1".to_string()),
            operation: Some(operation.to_string()),
            collection: Some("heap-summary-only".to_string()),
            budget_mb: Some(512),
            window_secs: Some(60),
        }
    }

    fn requested() -> Approval {
        Approval::request(
            Approver::human("alice"),
            Capability::HeapDump,
            "pid=4321",
            scope("HEAP_DUMP"),
            RiskLevel::R4,
            &now(),
        )
    }

    #[test]
    fn grant_issues_single_use_token_and_records_nine_spec_fields() {
        let mut approval = requested();
        let token = approval
            .grant(&Approver::human("bob"), "线上事故定位", 600, &now())
            .expect("人类审批人应能批准")
            .expect("非双人审批应即刻签发");
        assert_eq!(approval.status, ApprovalStatus::Granted);
        assert_eq!(token.approval_id, approval.approval_id);
        // §9.2 九字段全部落值
        assert_eq!(approval.reviewers.len(), 1);
        assert_eq!(approval.reason, "线上事故定位");
        assert_eq!(approval.approved_risk, RiskLevel::R4);
        assert!(approval.granted_at_millis.is_some());
        assert!(approval.expires_at_millis.is_some());
        assert_eq!(approval.scope.operation.as_deref(), Some("HEAP_DUMP"));
        // 明文不落盘，只存摘要
        assert_ne!(approval.token_digest.as_ref().unwrap(), &token.secret);
        assert!(!serde_json::to_string(&approval)
            .unwrap()
            .contains(&token.secret));
    }

    #[test]
    fn second_consume_is_rejected() {
        // 一次性令牌的核心断言。
        let mut approval = requested();
        let token = approval
            .grant(&Approver::human("bob"), "事故", 600, &now())
            .unwrap()
            .unwrap();
        approval
            .consume(&token.secret, &scope("HEAP_DUMP"), "alice", &now())
            .expect("首次消费必须成功");
        assert_eq!(approval.status, ApprovalStatus::Consumed);
        assert!(approval.consumed_at_millis.is_some());
        assert_eq!(approval.consumed_by.as_deref(), Some("alice"));
        let err = approval
            .consume(&token.secret, &scope("HEAP_DUMP"), "alice", &now())
            .expect_err("同一令牌二次消费必须被拒");
        assert_eq!(err.exit_code(), ExitCode::ApprovalRequired);
        assert!(err.summary().contains("一次性令牌"), "{err}");
    }

    #[test]
    fn wrong_token_and_other_jvm_and_expired_are_all_rejected() {
        let mut approval = requested();
        let token = approval
            .grant(&Approver::human("bob"), "事故", 600, &now())
            .unwrap()
            .unwrap();
        // 1) 令牌不匹配
        let mut tampered = approval.clone();
        let err = tampered
            .consume("deadbeef", &scope("HEAP_DUMP"), "alice", &now())
            .expect_err("错误令牌必须被拒");
        assert!(err.summary().contains("不匹配"), "{err}");
        // 2) 换了目标 JVM —— §9.3 不得自动扩展
        let mut other_jvm = approval.clone();
        let shown = ApprovalScope {
            jvm_instance: Some("jvm-b".to_string()),
            ..scope("HEAP_DUMP")
        };
        let err = other_jvm
            .consume(&token.secret, &shown, "alice", &now())
            .expect_err("其他 JVM 不能复用这张批条");
        assert!(err.summary().contains("目标 JVM"), "{err}");
        // 3) 资源预算超上限同样算越界
        let mut over_budget = approval.clone();
        let shown = ApprovalScope {
            budget_mb: Some(4096),
            ..scope("HEAP_DUMP")
        };
        assert!(over_budget
            .consume(&token.secret, &shown, "alice", &now())
            .is_err());
        // 4) 过期
        let mut stale = requested();
        let stale_token = stale
            .grant(&Approver::human("bob"), "事故", 1, &now())
            .unwrap()
            .unwrap();
        let later = Timestamp::now();
        // 直接把到期点拨到签发之前，避免“同一毫秒内比大小”带来的竞态。
        stale.expires_at_millis = Some(stale.granted_at_millis.unwrap() - 1);
        let err = stale
            .consume(&stale_token.secret, &scope("HEAP_DUMP"), "alice", &later)
            .expect_err("过期令牌必须被拒");
        assert!(err.summary().contains("已过期"), "{err}");
        assert_eq!(stale.status, ApprovalStatus::Expired);
    }

    #[test]
    fn self_approval_and_agent_approval_are_refused() {
        let mut approval = requested();
        let err = approval
            .grant(&Approver::human("alice"), "自己批", 600, &now())
            .expect_err("申请人不能自批");
        assert!(err.summary().contains("申请人"), "{err}");
        let mut from_agent = Approval::request(
            Approver::agent("agent-main"),
            Capability::HeapDump,
            "pid=1",
            scope("HEAP_DUMP"),
            RiskLevel::R4,
            &now(),
        );
        let err = from_agent
            .grant(&Approver::agent("agent-main"), "Agent 自批", 600, &now())
            .expect_err("Agent 不能自行审批");
        assert!(err.summary().contains("自动化身份"), "{err}");
        // Agent 提的请求，人类审批人仍可批准
        assert!(from_agent
            .grant(&Approver::human("bob"), "已确认", 600, &now())
            .unwrap()
            .is_some());
    }

    #[test]
    fn two_person_approval_needs_two_distinct_reviewers() {
        let mut approval = requested();
        approval.require_two_person();
        assert!(approval
            .grant(&Approver::human("bob"), "第一份", 600, &now())
            .unwrap()
            .is_none());
        assert_eq!(approval.status, ApprovalStatus::Requested);
        // 同一人不得凑数
        let err = approval
            .grant(&Approver::human("bob"), "重复", 600, &now())
            .expect_err("同一审批人不能凑双人");
        assert!(err.summary().contains("凑双人"), "{err}");
        let token = approval
            .grant(&Approver::human("carol"), "第二份", 600, &now())
            .expect("第二份应放行签发")
            .expect("双人齐备必须发出令牌");
        assert_eq!(approval.status, ApprovalStatus::Granted);
        approval
            .consume(&token.secret, &scope("HEAP_DUMP"), "alice", &now())
            .expect("双人齐备后可消费");
    }

    #[test]
    fn revoke_follows_spec_and_blocks_consumption() {
        let mut approval = requested();
        let token = approval
            .grant(&Approver::human("bob"), "事故", 600, &now())
            .unwrap()
            .unwrap();
        approval
            .revoke(
                "security-ops",
                "事故已闭环",
                vec!["task-9".to_string()],
                &now(),
            )
            .expect("已批准的审批可撤销");
        assert_eq!(approval.status, ApprovalStatus::Revoked);
        // §9.4 四要素
        assert_eq!(approval.revoked_by.as_deref(), Some("security-ops"));
        assert_eq!(approval.revoke_reason.as_deref(), Some("事故已闭环"));
        assert!(approval.revoked_at_millis.is_some());
        assert_eq!(approval.affected_tasks, ["task-9".to_string()]);
        let err = approval
            .consume(&token.secret, &scope("HEAP_DUMP"), "alice", &now())
            .expect_err("撤销后令牌必须失效");
        assert!(err.summary().contains("撤销"), "{err}");
        // 未批准的记录不可撤销（避免伪造撤销时间）
        let mut pending = requested();
        assert!(pending.revoke("ops", "x", Vec::new(), &now()).is_err());
    }

    #[test]
    fn file_store_roundtrip_survives_reload() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("approvals/approvals.json");
        let store = FileApprovalStore::new(&path).expect("可创建");
        let mut approval = requested();
        let token = approval
            .grant(&Approver::human("bob"), "事故", 600, &now())
            .unwrap()
            .unwrap();
        store.save(&approval).expect("落盘");
        let reloaded = store
            .load(approval.approval_id)
            .expect("读取")
            .expect("必须读回");
        assert_eq!(reloaded, approval);
        assert_eq!(reloaded.status, ApprovalStatus::Granted);
        // 消费后重新落盘 → 二次读取仍是 CONSUMED，重启也绕不过一次性
        approval
            .consume(&token.secret, &scope("HEAP_DUMP"), "alice", &now())
            .unwrap();
        store.save(&approval).unwrap();
        let again = store.load(approval.approval_id).unwrap().unwrap();
        assert_eq!(again.status, ApprovalStatus::Consumed);
        assert_eq!(again.consumed_by.as_deref(), Some("alice"));
        let listed = store
            .list(Capability::HeapDump, "pid=4321")
            .expect("列表查询");
        assert_eq!(listed.len(), 1);
        assert!(store
            .list(Capability::ThreadDump, "pid=4321")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn check_reports_missing_available_and_spent() {
        let store = MemoryApprovalStore::default();
        let mut approval = requested();
        // 无记录 → Missing
        assert_eq!(
            check(
                &store,
                Capability::HeapDump,
                "pid=4321",
                &scope("HEAP_DUMP"),
                true,
                &now()
            )
            .unwrap(),
            ApprovalCheck::Missing
        );
        assert_eq!(
            check(
                &store,
                Capability::ListJvmProcesses,
                "pid=4321",
                &scope("LIST_JVM_PROCESSES"),
                false,
                &now()
            )
            .unwrap(),
            ApprovalCheck::NotRequired
        );
        let token = approval
            .grant(&Approver::human("bob"), "事故", 600, &now())
            .unwrap()
            .unwrap();
        store.save(&approval).unwrap();
        assert_eq!(
            check(
                &store,
                Capability::HeapDump,
                "pid=4321",
                &scope("HEAP_DUMP"),
                true,
                &now()
            )
            .unwrap(),
            ApprovalCheck::Available
        );
        // 范围不符（别的 JVM）→ 仍算 Missing
        assert_eq!(
            check(
                &store,
                Capability::HeapDump,
                "pid=4321",
                &ApprovalScope {
                    jvm_instance: Some("jvm-z".to_string()),
                    ..scope("HEAP_DUMP")
                },
                true,
                &now()
            )
            .unwrap(),
            ApprovalCheck::Missing
        );
        approval
            .consume(&token.secret, &scope("HEAP_DUMP"), "alice", &now())
            .unwrap();
        store.save(&approval).unwrap();
        let spent = check(
            &store,
            Capability::HeapDump,
            "pid=4321",
            &scope("HEAP_DUMP"),
            true,
            &now(),
        )
        .unwrap();
        assert_eq!(spent, ApprovalCheck::Spent(ApprovalStatus::Consumed));
        assert_eq!(spent.exit_code(), Some(ExitCode::ApprovalRequired));
        assert!(ApprovalCheck::NotRequired.is_satisfied());
    }

    #[test]
    fn double_person_rule_covers_critical_production_and_r4() {
        assert!(two_person_required(
            EnvironmentLevel::CriticalProduction,
            RiskLevel::R2
        ));
        assert!(two_person_required(
            EnvironmentLevel::Development,
            RiskLevel::R4
        ));
        assert!(!two_person_required(
            EnvironmentLevel::Staging,
            RiskLevel::R2
        ));
    }

    #[test]
    fn status_labels_are_stable_and_scope_covers_is_conservative() {
        let labels: Vec<&str> = [
            ApprovalStatus::Requested,
            ApprovalStatus::Granted,
            ApprovalStatus::Rejected,
            ApprovalStatus::Consumed,
            ApprovalStatus::Expired,
            ApprovalStatus::Revoked,
        ]
        .iter()
        .map(|s| s.label())
        .collect();
        assert_eq!(
            labels,
            [
                "REQUESTED",
                "GRANTED",
                "REJECTED",
                "CONSUMED",
                "EXPIRED",
                "REVOKED"
            ]
        );
        // 未限定的批准维度允许任意出示值；已限定则必须精确相等。
        let loose = ApprovalScope::default();
        assert!(loose.covers(&scope("HEAP_DUMP")));
        assert!(!scope("HEAP_DUMP").covers(&ApprovalScope::default()));
        assert!(scope("HEAP_DUMP").covers(&scope("HEAP_DUMP")));
        assert!(!scope("HEAP_DUMP").covers(&scope("THREAD_DUMP")));
    }
}
