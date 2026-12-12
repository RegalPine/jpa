//! `target::resolver` —— 「用户点名的那个 JVM **是哪一个**」的收敛闸门
//! （`JPA-05-002 §19.1` 的 `target/resolver.rs`；架构图 §3.1 把这个角色画在
//! `Method Trace API` 与 `Probe Planner` 之间：`D --> E --> F`）。
//!
//! 与 [`crate::target::identity`] 的分工是一句可判定的话：那边判「**此刻**这个 JVM
//! 还是不是用户点名的那个」，本模块判「**哪一个是**用户点名的那个」。两者的合成出口
//! 只有 [`resolve_verified`]——planner 拿到的永远是「已定身且已确认」的目标，
//! 中间不存在「先抓一个候选去试试」的通路。
//!
//! # 本层定名（偏差 **D-192**）
//!
//! §19.1 只给了目录名与文件名，§19.3 的四个 trait 里没有解析器，§3.1 架构图只给了
//! 一句角色名 `Target Resolver`。下面这组类型名是本层定的，所以映射必须写死在这里，
//! 不得让读者去猜哪个规范说法对应哪个类型：
//!
//! | 规范/架构图的说法 | 本层定名 | 职责边界 |
//! |---|---|---|
//! | §3.1 `Target Resolver`（角色本身） | [`TargetResolver`] | 只交出本轮**可见**的候选集，不判唯一性 |
//! | §20.2 创建请求里的目标点名 | [`TargetQuery`] | 四条通道：PID / 实例身份 / 主类名 / 环境等级 |
//! | §3.1 `Target Resolver → Probe Planner` 的产物 | [`resolve`] | 唯一命中才放行；缺失与歧义都是**拒绝** |
//! | §20.5 第一条「校验目标身份」的执行侧 | [`resolve_verified`] + [`VerifiedTarget`] | 收敛后再过 [`confirm_identity`]，只放行 `SAME` |
//! | 无规范对应（判据的可测载体） | [`StaticTargets`] | 候选由调用方注入，本层不 fork 进程、不读进程表 |
//!
//! # 三条绕不过去的纪律
//!
//! 1. **缺失与歧义不得合并成一条拒绝**。零命中要说「点名没有对应的 JVM」（退出码 4），
//!    多命中要说「点名不足以定身，候选是这几个」（退出码 2）——两者对应的用户动作
//!    完全不同（换一个目标 vs 把点名说清楚），压成一条就等于不给指引。
//! 2. **绝不挑第一个**。`candidates()` 的顺序属于发现通道的偶然事实（进程表枚举顺序、
//!    快照写入顺序），拿它当优先级就是把偶然当成用户的决定。歧义时把候选按
//!    PID→主类名升序列出，使拒绝文案本身可复算。
//! 3. **去重按身份而不是按出现次数**。同一个 JVM 被两条发现源各报一次不是歧义；
//!    去重键复用 [`JvmTarget::audit_key`]——它已经是授权与审计的资源键，
//!    于是「算不算同一个目标」在全 crate 只有一份判据。
//!
//! # 依赖纪律
//!
//! 本 crate 依架构守护**不得**依赖 `jpa-collector-attach`（`crates/diagnostics/Cargo.toml`
//! 头部注释），所以候选集只能是一张由调用方注入的表；[`StaticTargets`] 因此存在——
//! 它让判据可测，而不需要本层去实现「发现 JVM」那件事（那住在 attach 侧）。

use jpa_kernel::{ExitCode, JpaError, JvmInstanceId, Timestamp};
use jpa_security::EnvironmentLevel;
use serde::{Deserialize, Serialize};

use crate::target::identity::{confirm_identity, JvmTarget, TargetIdentityEvidence, TargetMatch};
use crate::TraceError;

/// 解析操作的名称（进 `JpaError::operation`，供错误链定位）。
const OPERATION: &str = "diagnostics.target.resolve";
/// 确认闸门操作的名称（与 [`OPERATION`] 分开：拒绝发生时要知道死在哪一关）。
const OPERATION_VERIFIED: &str = "diagnostics.target.resolve_verified";

/// 用户点名一个 JVM 的通道集合。
///
/// # 为什么四条通道都在同一个类型里
///
/// 点名方式来自 CLI 与 API 两种入口（`--pid` / `--instance` / 主类名 / 环境过滤），
/// 拆成四个类型就会在解析层出现「先按哪个筛」的隐式优先级。放在一张表里之后，
/// [`TargetQuery::matches`] 只有一条规则：**已给出的通道必须全部吻合**，
/// 未给出的通道不参与判定（是「本轮不以此点名」，不是「匹配任意值」）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetQuery {
    /// 观测 PID（定位句柄，可被内核复用，**不是**身份；`JPA-02-002 §7.5`）
    pub pid: Option<u32>,
    /// JVM 实例身份（唯一能锁定「同一个 JVM」的通道）
    pub instance_id: Option<JvmInstanceId>,
    /// 主类名或应用名（软通道：只接受全等或末段全等，见 [`TargetQuery::matches`]）
    pub display_name: Option<String>,
    /// 环境等级（多 JVM 同名时用来定身，也用来把生产目标单挑出来）
    pub environment: Option<EnvironmentLevel>,
}

impl TargetQuery {
    /// 空点名：四条通道都没给。这样的查询在 [`resolve`] 里**必拒**——
    /// 「什么都没写」不得被读成「全部可见目标」。
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            pid: None,
            instance_id: None,
            display_name: None,
            environment: None,
        }
    }

    /// 按 PID 点名（§5.5 末句：这个 PID 之后还得过二次身份验证才算数）。
    #[must_use]
    pub fn by_pid(pid: u32) -> Self {
        Self {
            pid: Some(pid),
            ..Self::empty()
        }
    }

    /// 按实例身份点名（最强通道：可跨 PID 复用）。
    #[must_use]
    pub fn by_instance(instance_id: JvmInstanceId) -> Self {
        Self {
            instance_id: Some(instance_id),
            ..Self::empty()
        }
    }

    /// 按主类名/应用名点名。
    #[must_use]
    pub fn by_display_name(name: impl Into<String>) -> Self {
        Self {
            display_name: Some(name.into()),
            ..Self::empty()
        }
    }

    /// 按环境等级点名（通常与另一条通道合用；单用容易歧义，歧义即拒）。
    #[must_use]
    pub fn in_environment(environment: EnvironmentLevel) -> Self {
        Self {
            environment: Some(environment),
            ..Self::empty()
        }
    }

    /// 一条通道都没给。
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pid.is_none()
            && self.instance_id.is_none()
            && self.display_name.is_none()
            && self.environment.is_none()
    }

    /// 给出了几条通道（进拒绝文案：只给一条时的指引是「再加一条」）。
    #[must_use]
    pub fn channel_count(&self) -> u8 {
        u8::from(self.pid.is_some())
            + u8::from(self.instance_id.is_some())
            + u8::from(self.display_name.is_some())
            + u8::from(self.environment.is_some())
    }

    /// 人读点名描述（进审计与拒绝文案，避免「查询条件」在日志里彻底丢失）。
    #[must_use]
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(pid) = self.pid {
            parts.push(format!("pid={pid}"));
        }
        if let Some(instance) = self.instance_id {
            parts.push(format!("instance={instance}"));
        }
        if let Some(name) = &self.display_name {
            parts.push(format!("name={name}"));
        }
        if let Some(environment) = self.environment {
            parts.push(format!("env={}", environment.label()));
        }
        if parts.is_empty() {
            return "<空点名>".to_string();
        }
        parts.join(" ")
    }

    /// 该目标是否符合点名（纯判据，无副作用）。
    #[must_use]
    pub fn matches(&self, target: &JvmTarget) -> bool {
        if self
            .instance_id
            .is_some_and(|wanted| Some(wanted) != target.instance_id)
        {
            return false;
        }
        if self.pid.is_some_and(|wanted| wanted != target.pid) {
            return false;
        }
        if self
            .environment
            .is_some_and(|wanted| wanted != target.environment)
        {
            return false;
        }
        self.display_name
            .as_deref()
            .is_none_or(|wanted| name_matches(wanted, &target.display_name))
    }
}

/// 主类名通道的匹配规则：全等（忽略大小写）或**末段**全等。
///
/// 刻意不做子串匹配：`Order` 会同时命中 `OrderService` 与 `OrderDao`，那不是在
/// 「放宽点名」，而是把歧义偷偷变成两条命中——本层照样要拒，但拒得更晚、
/// 文案也更贵（用户以为已经定身了）。末段全等则覆盖最常见的 `--target OrderService`
/// 写法，且仍然是全等判定。空串与含 `*` 的写法一律不作为点名通道。
fn name_matches(wanted: &str, actual: &str) -> bool {
    let wanted = wanted.trim();
    if wanted.is_empty() || wanted.contains('*') {
        return false;
    }
    wanted.eq_ignore_ascii_case(actual)
        || actual
            .split(['.', '/'])
            .next_back()
            .is_some_and(|tail| tail.eq_ignore_ascii_case(wanted))
}

/// 候选目标的来源。
///
/// 刻意**不**接受 `&TargetQuery`：过滤与唯一性判定必须只有一份实现（[`resolve`]），
/// 否则每个来源各自筛一遍，「歧义必须拒」这条纪律就有 N 份可以各写歪一份的真相。
pub trait TargetResolver {
    /// 交出本轮对该主体**可见**的候选目标集（可见性过滤在调用方，本层不判权限）。
    ///
    /// `Err` 表示**发现通道本身失败**，不得降级成空集：退出码 4 说的是「查不到」，
    /// 而「查不了」是另一件事，压成空集会让用户以为他的 JVM 没在跑。
    fn candidates(&self) -> Result<Vec<JvmTarget>, TraceError>;
}

/// 由调用方直接交出的候选集（用例与「上游已经枚举好」的调用形态）。
#[derive(Debug, Clone, Default)]
pub struct StaticTargets(Vec<JvmTarget>);

impl StaticTargets {
    /// 包装一份候选目标。
    #[must_use]
    pub const fn new(targets: Vec<JvmTarget>) -> Self {
        Self(targets)
    }

    /// 候选数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// 是否没有任何候选（注意：空集的 [`resolve`] 结果是拒绝而不是成功）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl TargetResolver for StaticTargets {
    fn candidates(&self) -> Result<Vec<JvmTarget>, TraceError> {
        Ok(self.0.clone())
    }
}

/// 把点名收敛到唯一目标。
///
/// 三条出口互相不可替换：唯一命中 ⇒ 放行；零命中 ⇒ 目标不存在（4）；
/// 多命中 ⇒ 用法错误并列出全部候选（2）。**任何**出口都不返回「最接近的」目标。
pub fn resolve(
    resolver: &dyn TargetResolver,
    query: &TargetQuery,
) -> Result<JvmTarget, TraceError> {
    if query.is_empty() {
        return Err(JpaError::invalid_input(
            "空点名：不得用「什么都没写」去扫描全部可见 JVM 并取第一个（§20.5 第一条要求点名可追溯）",
        )
        .with_exit_code(ExitCode::UsageError)
        .with_operation(OPERATION));
    }
    let candidates = resolver.candidates()?;
    let total = candidates.len();
    let mut hits: Vec<JvmTarget> = candidates
        .into_iter()
        .filter(|target| query.matches(target))
        .collect();
    // 按身份去重（纪律 3）：两条发现源各报同一个 JVM 不算歧义。
    let mut keys: Vec<String> = Vec::new();
    hits.retain(|target| {
        let key = target.audit_key();
        if keys.contains(&key) {
            return false;
        }
        keys.push(key);
        true
    });

    match hits.len() {
        0 => Err(JpaError::invalid_input(format!(
            "点名 {} 在可见目标集里没有对应的 JVM（候选 {total} 个）：不得改投「最接近的那个」目标（§3.5 第 4 条）",
            query.describe()
        ))
        .with_exit_code(ExitCode::TargetNotFound)
        .with_operation(OPERATION)),
        1 => Ok(hits.remove(0)),
        ambiguous => {
            // 升序排列使拒绝文案可复算：同一批候选任何时候都给出同一份清单。
            hits.sort_by(|left, right| {
                left.pid
                    .cmp(&right.pid)
                    .then_with(|| left.display_name.cmp(&right.display_name))
            });
            let listed: Vec<String> = hits.iter().map(JvmTarget::audit_key).collect();
            Err(JpaError::invalid_input(format!(
                "点名 {} 命中 {ambiguous} 个目标，不足以定身：{}；请改用实例身份或加上环境等级再点名（本层不得挑第一个）",
                query.describe(),
                listed.join("、")
            ))
            .with_exit_code(ExitCode::UsageError)
            .with_operation(OPERATION))
        }
    }
}

/// 已解析**且已确认身份**的目标：[`resolve`] 与 [`confirm_identity`] 的合成产物。
///
/// 保留 `verdict` 与 `evidence` 而不是只留目标，是为了让「放行」也拿得出凭据——
/// 否则审计里就只有「没人拦」这一种证据形状。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedTarget {
    /// 已定身的目标
    pub target: JvmTarget,
    /// 判定结论（恒为 [`TargetMatch::Same`]，否则构造不出本类型）
    pub verdict: TargetMatch,
    /// 判定所依据的那份证据快照
    pub evidence: TargetIdentityEvidence,
}

impl VerifiedTarget {
    /// 授权与审计用的资源键（转发目标的三段键，不另拼一份）。
    #[must_use]
    pub fn audit_key(&self) -> String {
        self.target.audit_key()
    }

    /// 确认时刻（即证据的观测时刻）。
    #[must_use]
    pub const fn confirmed_at(&self) -> &Timestamp {
        &self.evidence.observed_at
    }

    /// 证实同一性用的是哪条通道（`JPA-03-004 §5.5` 末句的披露位）。
    #[must_use]
    pub fn evidence_channel(&self) -> String {
        self.evidence.source.label().to_string()
    }

    /// 结论是否仍然成立（为 `verdict` 是公开字段而保留的复核口）。
    #[must_use]
    pub fn is_confirmed(&self) -> bool {
        self.verdict.is_confirmed()
    }
}

/// 解析 + 身份确认的**唯一**放行通路。
///
/// 证据由调用方注入（本层不采集），并且只放行 [`TargetMatch::Same`]：
/// `DIFFERENT` / `INDETERMINATE` / `UNVERIFIABLE` 三态一律拒绝并说明「请重新选择目标」
/// ——`JPA-03-004 §3.5` 末句禁止的是「确认不了就自动执行」，包括确认不了就猜一个。
pub fn resolve_verified(
    resolver: &dyn TargetResolver,
    query: &TargetQuery,
    evidence: &TargetIdentityEvidence,
) -> Result<VerifiedTarget, TraceError> {
    let target = resolve(resolver, query)?;
    let verdict = confirm_identity(&target, evidence);
    match verdict {
        TargetMatch::Same => Ok(VerifiedTarget {
            target,
            verdict,
            evidence: evidence.clone(),
        }),
        ref other => Err(refusal(&target, other, evidence)),
    }
}

/// 由四态结论产出一条拒绝（退出码分开：三态要用户做的事不同）。
///
/// 类别统一取 `INVALID_INPUT` 而**不**借用八要素的 `DiagnosticError`：§20.5 把
/// 「校验目标身份」与「校验权限」列成两条独立约束，把它塞进 `PERMISSION_CHECK`
/// 就会让审计里的「这条拒绝是某一要素产出的」变成假话（`lib.rs` 的
/// `a_foreign_error_reports_unknown_instead_of_a_guessed_element` 守的就是这类顺手贴标签）。
fn refusal(
    target: &JvmTarget,
    verdict: &TargetMatch,
    evidence: &TargetIdentityEvidence,
) -> TraceError {
    let code = match verdict {
        // 实证进程已退出 ⇒ 「目标存在但不可达，可能已退出」（码 5 的原文案）
        TargetMatch::Different(_) if proven_exited(evidence) => ExitCode::TargetUnreachable,
        // 身份不符但进程还活着 = 你点名的那个实例不在这儿；登记里压根没身份 = 无从定身
        TargetMatch::Different(_) | TargetMatch::Unverifiable(_) => ExitCode::TargetNotFound,
        // 证据不足以下结论：既不是「没有」也不是「不合法」，是状态未知
        TargetMatch::Indeterminate(_) => ExitCode::UnknownState,
        // 放行态在此不可达，写出来是为了让「将来加一态」必须在这里做一次决定
        TargetMatch::Same => ExitCode::Success,
    };
    JpaError::invalid_input(format!(
        "目标身份校验未过（{}）：{}；目标 {} 不得自动执行，请重新选择目标（§3.5 末句）",
        verdict.label(),
        verdict.reason().unwrap_or("判据未给出理由"),
        target.audit_key()
    ))
    .with_exit_code(code)
    .with_operation(OPERATION_VERIFIED)
}

/// 证据是否**实证**了进程已退出（`false` 必须来自可信观测，而不是缺值）。
fn proven_exited(evidence: &TargetIdentityEvidence) -> bool {
    evidence.process_alive.is_available() && evidence.process_alive.value == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::EvidenceSource;
    use jpa_domain::capability::CapabilityState;

    const AT: i64 = 1_700_000_000_000;
    const UID: u32 = 501;

    fn instance(tag: &str) -> JvmInstanceId {
        JvmInstanceId::parse(tag).expect("用例里用的是固定的合法 UUID")
    }

    fn one() -> JvmInstanceId {
        instance("01a241da-44cf-71d8-a355-1ee70e81f7db")
    }

    fn two() -> JvmInstanceId {
        instance("0fcd4e3a-2f6b-7c11-9a44-6b1d2c3e4f50")
    }

    fn identified(pid: u32, instance_id: JvmInstanceId, name: &str) -> JvmTarget {
        JvmTarget::identified(
            pid,
            instance_id,
            AT,
            UID,
            name,
            EnvironmentLevel::Production,
        )
    }

    fn now() -> Timestamp {
        Timestamp::from_unix_millis(AT + 60_000)
    }

    /// 针对 `identified(1234, one(), ...)` 的一份全绿证据。
    fn sound() -> TargetIdentityEvidence {
        TargetIdentityEvidence::new(EvidenceSource::AttachHandshake, now())
            .with_observed_pid(1234)
            .with_instance(
                Some(one()),
                CapabilityState::Verified,
                "attach",
                "回执 jvmInstanceId",
            )
            .with_start_time(
                Some(AT),
                CapabilityState::Verified,
                "uptime",
                "反推启动时刻",
            )
            .with_uid(Some(UID), CapabilityState::Observed, "ps", "uid=501")
            .with_alive(Some(true), CapabilityState::Observed, "kill -0", "进程表内")
    }

    /// 通道不可证实的证据（发现层快照 + 未探测分量）。
    fn stale() -> TargetIdentityEvidence {
        TargetIdentityEvidence::new(EvidenceSource::DiscoverySnapshot, now())
    }

    #[test]
    fn an_empty_query_is_refused_instead_of_scanning_every_visible_jvm() {
        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let error = resolve(&resolver, &TargetQuery::empty()).expect_err("空点名必拒");
        assert_eq!(error.exit_code(), ExitCode::UsageError);
        assert!(error.summary().contains("空点名"), "{}", error.summary());
        assert!(TargetQuery::empty().is_empty());
        assert_eq!(TargetQuery::empty().channel_count(), 0);
        assert_eq!(TargetQuery::empty().describe(), "<空点名>");
    }

    #[test]
    fn a_unique_hit_is_returned_and_only_that_one() {
        let resolver = StaticTargets::new(vec![
            identified(1234, one(), "com.example.OrderService"),
            identified(4321, two(), "com.example.PaymentService"),
        ]);
        let target = resolve(&resolver, &TargetQuery::by_pid(4321)).expect("唯一命中");
        assert_eq!(target.pid, 4321);
        assert_eq!(target.instance_id, Some(two()));
    }

    #[test]
    fn a_zero_hit_query_is_target_not_found_instead_of_the_nearest_match() {
        // 反证「放宽成最接近的」：同主类但不同实例，实例身份通道必须让它零命中。
        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let error = resolve(&resolver, &TargetQuery::by_instance(two())).expect_err("不得命中");
        assert_eq!(error.exit_code(), ExitCode::TargetNotFound);
        assert!(
            error.summary().contains("最接近"),
            "拒绝文案要说清「没有近似可换」：{}",
            error.summary()
        );
    }

    #[test]
    fn an_ambiguous_query_lists_every_candidate_and_never_picks_the_first() {
        let resolver = StaticTargets::new(vec![
            identified(4321, two(), "com.example.App"),
            identified(1234, one(), "com.other.App"),
        ]);
        // 末段同名 + 同环境 ⇒ 真歧义，而不是「顺序在前的那个赢」
        let query = TargetQuery {
            display_name: Some("App".to_string()),
            environment: Some(EnvironmentLevel::Production),
            ..TargetQuery::empty()
        };
        let error = resolve(&resolver, &query);
        match error {
            Ok(chosen) => panic!("歧义必须拒，却挑了一个：{chosen:?}"),
            Err(error) => {
                assert_eq!(error.exit_code(), ExitCode::UsageError);
                let text = error.summary();
                assert!(text.contains("pid=1234"), "候选必须全列：{text}");
                assert!(text.contains("pid=4321"), "候选必须全列：{text}");
                assert!(
                    text.find("pid=1234") < text.find("pid=4321"),
                    "候选按 PID 升序才可复算：{text}"
                );
            }
        }
    }

    #[test]
    fn two_discovery_records_for_the_same_target_are_not_ambiguity() {
        // 同一 JVM 被两条发现源各报一次：身份相同 ⇒ 同一个目标，不得判歧义。
        let resolver = StaticTargets::new(vec![
            identified(1234, one(), "com.example.App"),
            identified(1234, one(), "com.example.App"),
        ]);
        let target = resolve(&resolver, &TargetQuery::by_display_name("App")).expect("去重后唯一");
        assert_eq!(target.instance_id, Some(one()));
    }

    #[test]
    fn a_resolver_failure_is_not_downgraded_to_an_empty_candidate_set() {
        struct Failing;
        impl TargetResolver for Failing {
            fn candidates(&self) -> Result<Vec<JvmTarget>, TraceError> {
                Err(JpaError::timeout("attach 发现通道无应答"))
            }
        }
        let error = resolve(&Failing, &TargetQuery::by_pid(1234)).expect_err("通道失败不是空集");
        assert_eq!(
            error.exit_code(),
            ExitCode::Timeout,
            "原分类必须活下来，不得被本层改写成 4"
        );
    }

    #[test]
    fn name_channel_is_exact_or_last_segment_never_substring() {
        let app = identified(1234, one(), "com.example.OrderService");
        assert!(TargetQuery::by_display_name("OrderService").matches(&app));
        assert!(TargetQuery::by_display_name("orderservice").matches(&app));
        assert!(TargetQuery::by_display_name("com.example.OrderService").matches(&app));
        assert!(
            !TargetQuery::by_display_name("Order").matches(&app),
            "子串匹配会把歧义伪装成命中"
        );
        assert!(!TargetQuery::by_display_name("").matches(&app));
        assert!(!TargetQuery::by_display_name("*").matches(&app));
    }

    #[test]
    fn every_given_channel_must_match_and_a_missing_one_is_not_a_wildcard_value() {
        let app = identified(1234, one(), "com.example.App");
        let mixed = TargetQuery {
            pid: Some(1234),
            environment: Some(EnvironmentLevel::Development),
            ..TargetQuery::empty()
        };
        assert!(
            !mixed.matches(&app),
            "环境不符必须判不符，而不是「没给的那条算通配」"
        );
        assert_eq!(mixed.channel_count(), 2);
        assert!(mixed.describe().contains("env=DEVELOPMENT"));
    }

    #[test]
    fn resolve_verified_passes_only_same_and_keeps_the_evidence() {
        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let verified = resolve_verified(&resolver, &TargetQuery::by_pid(1234), &sound())
            .expect("身份可证实应当放行");
        assert!(verified.is_confirmed());
        assert_eq!(verified.target.instance_id, Some(one()));
        assert_eq!(verified.evidence, sound());
        assert_eq!(verified.evidence_channel(), "ATTACH_HANDSHAKE");
        assert!(verified.audit_key().contains("pid=1234"));
        assert_eq!(verified.confirmed_at(), &now());
    }

    #[test]
    fn an_unverifiable_target_is_refused_with_target_not_found() {
        // 登记侧只有 PID（无实例身份）⇒ UNVERIFIABLE：不是「不匹配」而是「无从定身」
        let resolver =
            StaticTargets::new(vec![JvmTarget::by_pid(4321, "App", EnvironmentLevel::Test)]);
        let query = TargetQuery::by_pid(4321);
        let error =
            resolve_verified(&resolver, &query, &sound()).expect_err("PID-only 目标不得自动执行");
        assert_eq!(error.exit_code(), ExitCode::TargetNotFound);
        assert!(
            error.summary().contains("重新选择"),
            "§3.5 末句要求给出下一步动作：{}",
            error.summary()
        );
    }

    #[test]
    fn a_foreign_channel_never_opens_the_gate() {
        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let error = resolve_verified(&resolver, &TargetQuery::by_instance(one()), &stale())
            .expect_err("发现层快照不能证实同一性");
        assert_eq!(error.exit_code(), ExitCode::UnknownState);
        assert!(
            error.summary().contains("INDETERMINATE"),
            "{}",
            error.summary()
        );
    }

    #[test]
    fn a_falsified_identity_is_not_reported_as_unreachable_when_the_process_lives() {
        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let alive_but_foreign =
            sound().with_instance(Some(two()), CapabilityState::Verified, "attach", "别的实例");
        let error = resolve_verified(
            &resolver,
            &TargetQuery::by_instance(one()),
            &alive_but_foreign,
        )
        .expect_err("身份不符必须拒");
        assert_eq!(error.exit_code(), ExitCode::TargetNotFound);
        assert!(error.summary().contains("DIFFERENT"), "{}", error.summary());
    }

    #[test]
    fn a_proven_exit_is_reported_as_unreachable_rather_than_not_found() {
        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let exited =
            sound().with_alive(Some(false), CapabilityState::Observed, "kill -0", "已退出");
        let error = resolve_verified(&resolver, &TargetQuery::by_pid(1234), &exited)
            .expect_err("已退出的目标不得继续");
        assert_eq!(error.exit_code(), ExitCode::TargetUnreachable);
    }

    #[test]
    fn a_query_and_a_verified_target_survive_serde() {
        let query = TargetQuery {
            pid: Some(1234),
            instance_id: Some(one()),
            display_name: Some("com.example.App".to_string()),
            environment: Some(EnvironmentLevel::Staging),
        };
        let text = serde_json::to_string(&query).expect("序列化");
        assert_eq!(
            serde_json::from_str::<TargetQuery>(&text).expect("反"),
            query
        );

        let resolver = StaticTargets::new(vec![identified(1234, one(), "com.example.App")]);
        let verified = resolve_verified(&resolver, &TargetQuery::by_pid(1234), &sound())
            .expect("放行件要能进审计");
        let text = serde_json::to_string(&verified).expect("序列化");
        assert_eq!(
            serde_json::from_str::<VerifiedTarget>(&text).expect("反"),
            verified
        );
    }

    #[test]
    fn static_targets_reports_its_own_size_and_default_is_an_empty_set() {
        let empty = StaticTargets::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        let error = resolve(&empty, &TargetQuery::by_pid(1)).expect_err("空集不是放行");
        assert_eq!(error.exit_code(), ExitCode::TargetNotFound);
        assert!(
            error.summary().contains("候选 0 个"),
            "文案要交代可见集规模：{}",
            error.summary()
        );
    }
}
