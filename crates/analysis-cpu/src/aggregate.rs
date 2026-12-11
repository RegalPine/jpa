//! 四维分片聚合（WP-P4-004，JPA-02-003 §13.2、§13.3、§9.5）。
//!
//! # 形态：幺半，不是循环
//!
//! 计划对本节的原话是「核心写成 `absorb(&Sample)` + `merge(Self,Self)->Option<Self>`
//! 幺半结构（顺序无关），分析 crate 自身单线程确定；并行由 application 层把样本分片
//! 投 `task::CpuPool` 再 fold」。因此本模块的公开形状是：
//!
//! ```text
//! Aggregator::new(profile_type, window) → absorb(stack, sample)* → finish()
//!        ↑ 单线程全量扫描                        ↑ 分片 fold 时两两 merge
//! ```
//!
//! 本层**不 spawn 线程**（lib 层无 `unsafe`、无 IO、无全局状态）。把并行度放在
//! application 层有两个实测理由：① POC-08 §9.1 测出 8 worker 全面劣化，默认并行度
//! 必须是 `min(4, 逻辑核/2)` 而不是 `available_parallelism()`；② 分片数由调用方决定，
//! 才能保证「1/2/4/8 worker 结果逐位相同」这条可复现断言写在 application 侧。
//!
//! # 四个分片轴（§13.2）
//!
//! | 轴 | 键 | 键的来历 |
//! |---|---|---|
//! | 线程 | [`ThreadKey`] | `jvm_thread_identity` / `os_thread_identity`；**线程名只做展示**（§8.1） |
//! | 方法 | [`FrameKey`] | 身份可归属时取结构化身份，否则取符号名并打 `NameOnly` 标（§18.1-5） |
//! | 栈 | [`StackKey`] | `StackId`（`define_id!` 派生 `Ord`，故可直接当 BTreeMap 键） |
//! | 时间窗 | [`WindowKey`] | `Timestamp::unix_millis()` 向下取整到窗口边界 |
//!
//! # 权重与计数是两套数字，不是两套口径
//!
//! 每个格子 [`Cell`] 同时维护 `total`（该键出现在栈里的样本权重/条数）与
//! `own`（该键是栈叶子的权重/条数），两者都是 [`Sum`]，因此**都**受 §9.5 的
//! 可加性判据约束。`Sum::count` 就是「sample-count 口径」，`Sum::weight` 是
//! 「权重口径」——§9.3 禁止把计数当时间，这里靠 `unit`/`semantics` 而不是靠约定区分。
//!
//! # 排序
//!
//! 所有 `rows()` 一律按 [`crate::context::ORDER_RULE`] = `(权重降序, 键升序)` 输出。
//! 次键不是装饰：并列权重时若省掉它，顺序就取决于哈希迭代序，跨轮对账会出现假差异（P3 的
//! 「用例集合 diff = EQUIVALENT」验收口径）。

use std::collections::{BTreeMap, BTreeSet};

use jpa_domain::ids::StackId;
use jpa_domain::profile::{Frame, ProfileType, Sample, Stack};

use crate::context::{Refusal, Scope, Sum};

/// 键的合并档位——决定报告里能不能说「这是同一个方法」。
///
/// §18.1-5「Frame 身份不能只由方法名称确定」。collapsed 导出物**没有** ClassLoader
/// 与描述符，所以它的键全部落在 [`IdentityKind::NameOnly`]：同名合并是允许的
/// （火焰图本来就这么画），但必须在输出里打标，否则多 ClassLoader 场景会被
/// 静默误合并（WP-P4-010 的 `MethodIdentity::is_admissible` 是同一条纪律）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdentityKind {
    /// 具备结构化身份（Java `JavaFrameIdentity` / Native `NativeFrameIdentity`）且
    /// [`Frame::identity_is_admissible`] 通过
    Admissible,
    /// 只有符号名：可合并，但报告必须披露
    NameOnly,
    /// 连符号都没有，退到指令地址或 `frame_id`：只能算「同一个观测位置」，不能算同一个方法
    Anonymous,
}

impl IdentityKind {
    /// 全部取值（供报告穷举与测试基数断言）。
    pub const ALL: [IdentityKind; 3] = [
        IdentityKind::Admissible,
        IdentityKind::NameOnly,
        IdentityKind::Anonymous,
    ];

    /// 该档位是否足以声称「同一个方法」。
    #[must_use]
    pub const fn may_claim_same_method(self) -> bool {
        matches!(self, IdentityKind::Admissible)
    }

    /// 写给报告的话。
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            IdentityKind::Admissible => "结构化身份可归属",
            IdentityKind::NameOnly => {
                "按符号名合并，未携带 ClassLoader/描述符，多 ClassLoader 可能误合并"
            }
            IdentityKind::Anonymous => "无符号，按指令地址/帧标识合并，不代表同一方法",
        }
    }
}

/// 方法轴的合并键。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameKey {
    /// 展示名（也是排序用的次键）
    display: String,
    /// 合并档位
    kind: IdentityKind,
    /// 类名（**由帧名派生，非身份**，仅供「热点类」轴使用）
    class: Option<String>,
}

impl FrameKey {
    /// 由一帧推导出合并键。
    #[must_use]
    pub fn of(frame: &Frame) -> Self {
        if frame.java_identity.is_some() && frame.identity_is_admissible() {
            return Self {
                display: java_display(frame),
                kind: IdentityKind::Admissible,
                class: frame
                    .java_identity
                    .as_ref()
                    .and_then(|identity| identity.class_name.clone()),
            };
        }
        if frame.native_identity.is_some() && frame.identity_is_admissible() {
            return Self {
                display: native_display(frame),
                kind: IdentityKind::Admissible,
                class: None,
            };
        }
        if let Some(symbol) = frame.symbol_name.as_deref() {
            if !symbol.trim().is_empty() {
                return Self {
                    display: symbol.to_string(),
                    kind: IdentityKind::NameOnly,
                    class: class_from_name(symbol),
                };
            }
        }
        // §18.4-4 要求符号解析失败不得删除原始地址，所以地址优先于 frame_id
        let display = match frame.instruction_pointer {
            Some(ip) => format!("0x{ip:016x}"),
            None => frame.frame_id.clone(),
        };
        Self {
            display,
            kind: IdentityKind::Anonymous,
            class: None,
        }
    }

    /// 展示名。
    #[must_use]
    pub fn display(&self) -> &str {
        &self.display
    }

    /// 合并档位。
    #[must_use]
    pub fn identity(&self) -> IdentityKind {
        self.kind
    }

    /// 派生类名（可能为 `None`）；**不得**当作身份使用。
    #[must_use]
    pub fn derived_class(&self) -> Option<&str> {
        self.class.as_deref()
    }
}

/// Java 侧展示名：优先「类#方法(描述符)」，缺描述符时降到「类#方法」。
fn java_display(frame: &Frame) -> String {
    let Some(identity) = frame.java_identity.as_ref() else {
        return frame.frame_id.clone();
    };
    let class = identity
        .class_name
        .as_deref()
        .or(identity.class_identity.as_deref())
        .unwrap_or("<unknown-class>");
    let method = identity
        .method_name
        .as_deref()
        .unwrap_or("<unknown-method>");
    match identity.method_descriptor.as_deref() {
        Some(descriptor) if !descriptor.is_empty() => format!("{class}#{method}{descriptor}"),
        _ => format!("{class}#{method}"),
    }
}

/// Native 侧展示名：`模块!符号`，缺符号时退到偏移。
fn native_display(frame: &Frame) -> String {
    let Some(identity) = frame.native_identity.as_ref() else {
        return frame.frame_id.clone();
    };
    let module = identity.module.as_deref().unwrap_or("<unknown-module>");
    match identity.symbol_name.as_deref() {
        Some(symbol) if !symbol.is_empty() => format!("{module}!{symbol}"),
        _ => match identity.instruction_offset {
            Some(offset) => format!("{module}!+0x{offset:x}"),
            None => module.to_string(),
        },
    }
}

/// 从符号文本里剥出类名。
///
/// 支持 `com.foo.Bar.method`、`com.foo.Bar#method`、`Bar.method(NI)` 与
/// `<com.foo.Bar.method(NI)>` 四种常见形态。这是**启发式**，故产物只喂给
/// 「热点类」轴并强制标注来源，不参与任何身份判定。
fn class_from_name(symbol: &str) -> Option<String> {
    let trimmed = symbol.trim().trim_start_matches('<').trim_end_matches('>');
    let body = match trimmed.find('(') {
        Some(paren) => &trimmed[..paren],
        None => trimmed,
    };
    let split_at = body.rfind('#').or_else(|| body.rfind('.'))?;
    let class = &body[..split_at];
    (!class.is_empty() && class.len() < body.len()).then(|| class.to_string())
}

/// 线程轴的键。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThreadKey {
    /// JVM 线程身份（`ThreadReference::jvm_thread_identity`）
    Jvm(String),
    /// OS 线程身份（`ThreadReference::os_thread_identity`）
    Os(u64),
    /// 采集器完全没给线程信息
    Unattributed,
    /// 给了引用但两个身份字段都空（区别于「明确声明无法归属」）
    IdentityMissing,
}

impl ThreadKey {
    /// 由样本推导线程键；`display` 单独返回，因为**线程名永不做键**（§8.1 末段）。
    #[must_use]
    pub fn of(sample: &Sample) -> (Self, Option<String>) {
        let display = sample
            .thread_reference
            .as_ref()
            .and_then(|reference| reference.thread_name.clone());
        let key = match &sample.thread_reference {
            None => match sample.attribution {
                jpa_domain::profile::ThreadAttribution::Unattributed
                | jpa_domain::profile::ThreadAttribution::Unknown => ThreadKey::Unattributed,
                // 声称归属成功却没有引用，是数据缺陷；单列一桶而不是塞进 Unattributed
                _ => ThreadKey::IdentityMissing,
            },
            Some(reference) => {
                if let Some(identity) = reference
                    .jvm_thread_identity
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    ThreadKey::Jvm(identity.to_string())
                } else if let Some(os) = reference.os_thread_identity {
                    ThreadKey::Os(os)
                } else {
                    ThreadKey::IdentityMissing
                }
            }
        };
        (key, display)
    }

    /// 该键是否足以声称「就是这个线程」。
    #[must_use]
    pub const fn is_attributable(&self) -> bool {
        matches!(self, ThreadKey::Jvm(_) | ThreadKey::Os(_))
    }

    /// 展示名（键本身的可读形态）。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            ThreadKey::Jvm(identity) => format!("jvm:{identity}"),
            ThreadKey::Os(os) => format!("os:{os}"),
            ThreadKey::Unattributed => "未归属线程".to_string(),
            ThreadKey::IdentityMissing => "线程身份缺失".to_string(),
        }
    }
}

/// 时间窗轴的键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowKey {
    /// 窗口起点（unix 毫秒）；`None` = 时刻不可判定或未开分窗
    pub start_millis: Option<i64>,
    /// 窗口宽度（毫秒）；未开分窗时为 0
    pub span_millis: u64,
}

impl WindowKey {
    /// 不分窗：全部样本落进同一个开放窗口。
    pub const UNSPANDED: WindowKey = WindowKey {
        start_millis: None,
        span_millis: 0,
    };

    /// 时刻无法判定（`unix_millis()` 为 `None`）的样本单独成桶——
    /// 与「窗口 0」区分开，否则时间轴会凭空多出一个看起来合法的起点。
    pub const INDETERMINATE: WindowKey = WindowKey {
        start_millis: None,
        span_millis: u64::MAX,
    };

    /// 把时刻归入窗口边界（向早的方向取整，负数毫秒也成立）。
    #[must_use]
    pub const fn bucket(millis: i64, span_millis: u64) -> Self {
        if span_millis == 0 {
            return Self::UNSPANDED;
        }
        let span = span_millis as i64;
        // rem_euclid 保证负时刻也落在正确的左边界（% 对负数会往零靠）
        Self {
            start_millis: Some(millis - millis.rem_euclid(span)),
            span_millis,
        }
    }

    /// 由样本时刻求键。
    #[must_use]
    pub fn of(sample: &Sample, span_millis: u64) -> Self {
        match sample.sample_timestamp.unix_millis() {
            Some(millis) if span_millis > 0 => Self::bucket(millis, span_millis),
            Some(_) => Self::UNSPANDED,
            None => Self::INDETERMINATE,
        }
    }

    /// 是否为「无法定位到时间轴」的桶。
    #[must_use]
    pub const fn is_indeterminate(&self) -> bool {
        self.start_millis.is_none() && self.span_millis == u64::MAX
    }
}

/// 栈轴的键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StackKey(pub StackId);

impl StackKey {
    /// 由栈构造。
    #[must_use]
    pub const fn of(stack: &Stack) -> Self {
        Self(stack.stack_id)
    }
}

/// 一次吸收中，键相对这条栈的位置。
///
/// 之所以不能用一个枚举一次搞定：叶子键完全可能**同时**出现在栈中间（`a;b;a`）。
/// 按 golden 口径它既进 Total（只计一次）又进 Self，所以上下层分开调用
/// [`Shard::absorb_total`] 与 [`Shard::absorb_self`]，而不是依赖「一个代位量」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// 只进 `total`：栈中间帧，以及线程/时间窗/整栈这些无 Self 概的轴
    Inclusive,
    /// 只进 `own`：本条栈的叶子（Self 口径的唯一来源）
    Exclusive,
}

/// 一个分片格子：Total 与 Self 两套 [`Sum`]。
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    total: Sum,
    own: Sum,
}

impl Cell {
    /// 零值格子（口径从 [`Scope`] 借，不自己发明数字）。
    fn blank(scope: &Scope) -> Self {
        Self {
            total: Sum::zero(scope.clone()),
            own: Sum::zero(scope.clone()),
        }
    }

    /// Total 权重。
    #[must_use]
    pub fn total(&self) -> f64 {
        self.total.weight()
    }

    /// Total 样本条数（sample-count 口径，§9.4 `TotalSampleCount`）。
    #[must_use]
    pub fn total_count(&self) -> u64 {
        self.total.count()
    }

    /// Self 权重。
    #[must_use]
    pub fn own(&self) -> f64 {
        self.own.weight()
    }

    /// Self 样本条数。
    #[must_use]
    pub fn own_count(&self) -> u64 {
        self.own.count()
    }

    /// Total 侧的完整 [`Sum`]（需要口径/被拒账面时用）。
    #[must_use]
    pub const fn total_sum(&self) -> &Sum {
        &self.total
    }

    /// Self 侧的完整 [`Sum`]。
    #[must_use]
    pub const fn own_sum(&self) -> &Sum {
        &self.own
    }

    /// 两侧权重是否都逐位可复现（见 `context` 模块头「顺序无关与浮点末位」）。
    #[must_use]
    pub fn weight_is_exact(&self) -> bool {
        self.total.weight_is_exact() && self.own.weight_is_exact()
    }
}

/// 一轴的分片表。
///
/// `limit` 是**键基数预算**——内存上界的唯一驱动量（计划风险表「键基数建模 +
/// max_keys 溢写降级」，`tests/resource_budget.rs` 断言的就是它）。
///
/// 超出预算的**新键**不再建格子，而是并入残量（[`Shard::residual_total`] /
/// [`Shard::residual_own`]）。语义是「降级」而不是「拒绝」，理由有三条：
/// 1. 权重一分不丢——`total_weight()` / `self_weight()` 都含残量，所以
///    [`Aggregation::weight_is_conserved`] 在降级模式下仍然成立；
/// 2. 逐键细节确实丢了，但这个损失通过 [`Shard::is_degraded`] 对外可见——
///    **降级必须可声明，不许静默**（§3.6）；
/// 3. 若改成「拒绝」，样本会同时被记进 [`RefusalTally`]，报告就会把
///    「内存策略保守」误说成「数据语义有问题」，那是假信号。
///
/// 残量的**精确键数不可知**：记下被拒键名这件事本身就是被省掉的开销。
/// 因此这里只报吸收次数，不假装知道有多少个不同键——后者会编造精度。
#[derive(Debug, Clone, PartialEq)]
pub struct Shard<K> {
    scope: Scope,
    cells: BTreeMap<K, Cell>,
    /// 键数上限；`None` = 不设限
    limit: Option<usize>,
    /// 残量 Total（与格子同口径，累加仍只经 [`Sum::absorb`]）
    residual_total: Sum,
    /// 残量 Self
    residual_own: Sum,
    /// 进残量的吸收次数（一条样本在方法轴最多两次：Total + Self）
    residual_absorptions: u64,
}

/// 按预算建一张分片表（[`Aggregator`] 的四个轴共用同一个预算）。
#[must_use]
fn capped_shard<K: Ord + Clone>(scope: &Scope, limit: Option<usize>) -> Shard<K> {
    Shard::capped(scope.clone(), limit)
}

/// 两份预算合并后取**较严**的那份（`None` = 不设限，故取 `min`）。
///
/// 预算是策略而不是语义轴，因此不值得为它新增一档 [`Refusal`]：§9.5 的六条禁令
/// 与 `Refusal` 档位是一一对应的，掺进一条「策略不同」会让报告把政策分歧
/// 讲成口径违规。
const fn stricter_limit(left: Option<usize>, right: Option<usize>) -> Option<usize> {
    match (left, right) {
        (Some(a), Some(b)) => Some(if a < b { a } else { b }),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

impl<K: Ord + Clone> Shard<K> {
    /// 以给定口径建空分片表（不设键数预算）。
    #[must_use]
    pub fn new(scope: Scope) -> Self {
        Self::capped(scope, None)
    }

    /// 以给定口径与**键数预算**建空分片表。
    #[must_use]
    pub fn capped(scope: Scope, limit: Option<usize>) -> Self {
        Self {
            residual_total: Sum::zero(scope.clone()),
            residual_own: Sum::zero(scope.clone()),
            residual_absorptions: 0,
            limit,
            scope,
            cells: BTreeMap::new(),
        }
    }

    /// 键数预算（`None` = 不设限）。
    #[must_use]
    pub const fn limit(&self) -> Option<usize> {
        self.limit
    }

    /// 口径。
    #[must_use]
    pub const fn scope(&self) -> &Scope {
        &self.scope
    }

    /// 键基数（内存上界的驱动量，`tests/resource_budget.rs` 断言的就是它）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// 查一个格子。
    #[must_use]
    pub fn cell(&self, key: &K) -> Option<&Cell> {
        self.cells.get(key)
    }

    /// 键的迭代序（BTreeMap 即键升序，天然确定）。
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.cells.keys()
    }

    /// 吸收一次「键 k 出现在这条栈里」（只进 Total）。
    ///
    /// 口径不合即拒且**不改任何数字**；被拒样本也不预先占格（否则 `len()` 会报出
    /// 根本不存在的键基数，`tests/resource_budget.rs` 的断言就废了）。
    pub fn absorb_total(&mut self, key: &K, sample: &Sample) -> Result<(), Refusal> {
        self.absorb_into(key, sample, Role::Inclusive)
    }

    /// 吸收一次「键 k 是这条栈的叶子」（只进 Self）。
    pub fn absorb_self(&mut self, key: &K, sample: &Sample) -> Result<(), Refusal> {
        self.absorb_into(key, sample, Role::Exclusive)
    }

    fn absorb_into(&mut self, key: &K, sample: &Sample, role: Role) -> Result<(), Refusal> {
        if !self.accepts(sample) {
            return Err(Refusal::SemanticsMismatch);
        }
        // 预算已满且是个新键：进残量，不占格子（`len()` 因此始终是真格子数，
        // `tests/resource_budget.rs` 的键基数断言才不会被凭空抬高的 `len()` 废掉）
        if self.is_residual(key) {
            let target = match role {
                Role::Inclusive => &mut self.residual_total,
                Role::Exclusive => &mut self.residual_own,
            };
            // 与格子同一条闸：残量也必须经 `Sum::absorb` 的完整校验
            target.absorb(sample)?;
            self.residual_absorptions = self.residual_absorptions.saturating_add(1);
            return Ok(());
        }
        let cell = self
            .cells
            .entry(key.clone())
            .or_insert_with(|| Cell::blank(&self.scope));
        let target = match role {
            Role::Inclusive => &mut cell.total,
            Role::Exclusive => &mut cell.own,
        };
        // `accepts` 已拦过一轮，这里仍走 `Sum::absorb`：全 crate 的校验只能存在于
        // `context::Sum::absorb` 一处，本层不得副写一份谓据
        let result = target.absorb(sample);
        debug_assert!(
            result.is_ok(),
            "accepts() 与 absorb() 判据不一致：{result:?}"
        );
        Ok(())
    }

    /// 「键 `key` 若此刻进入本轴，会不会走残量」——判据只有这一处，
    /// [`Shard::absorb_into`] 与 [`Aggregator`] 的降级记账共用它。
    #[must_use]
    fn is_residual(&self, key: &K) -> bool {
        !self.cells.contains_key(key) && self.limit.is_some_and(|limit| self.cells.len() >= limit)
    }

    /// 该键是否已因预算被降级（供调用方按样本记账，不预先占格）。
    #[must_use]
    pub fn would_overflow(&self, key: &K) -> bool {
        self.is_residual(key)
    }

    /// 是否已发生降级（有样本没拿到自己的格子）。
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.residual_absorptions > 0
    }

    /// 进残量的吸收次数。
    #[must_use]
    pub const fn residual_absorptions(&self) -> u64 {
        self.residual_absorptions
    }

    /// 残量 Total 权重。
    #[must_use]
    pub fn residual_total(&self) -> Sum {
        self.residual_total.clone()
    }

    /// 残量 Self 权重。
    #[must_use]
    pub fn residual_own(&self) -> Sum {
        self.residual_own.clone()
    }

    /// 该样本能否进本分片（同单位同语义同 Profile 类型）。
    #[must_use]
    pub fn accepts(&self, sample: &Sample) -> bool {
        sample.weight.unit == self.scope.context.unit
            && sample.weight.semantics == self.scope.context.semantics
            && sample
                .weight
                .is_consistent_with(self.scope.context.profile_type)
            && sample.weight.value.is_finite()
            && sample.weight.value >= 0.0
    }

    /// 按 [`crate::context::ORDER_RULE`] 输出全部行。
    #[must_use]
    pub fn rows(&self) -> Vec<(K, Cell)> {
        let mut rows: Vec<(K, Cell)> = self
            .cells
            .iter()
            .map(|(key, cell)| (key.clone(), cell.clone()))
            .collect();
        sort_rows(&mut rows, |row| row.1.total());
        rows
    }

    /// 按 Total 样本条数排序输出（sample-count 口径的 Top-N 用这个，
    /// 因为 §9.4 的 `SampleCount` 与 `TotalWeight` 是两个指标，排序键也不同）。
    #[must_use]
    pub fn rows_by_count(&self) -> Vec<(K, Cell)> {
        let mut rows: Vec<(K, Cell)> = self
            .cells
            .iter()
            .map(|(key, cell)| (key.clone(), cell.clone()))
            .collect();
        sort_rows(&mut rows, |row| row.1.total_count() as f64);
        rows
    }

    /// 所有格子 + 残量的 `total` 之和。
    ///
    /// 含残量是**故意**的：降级只该让「逐键明细」不全，不该让总量悄悄变小。
    #[must_use]
    pub fn total_weight(&self) -> f64 {
        self.cells.values().map(Cell::total).sum::<f64>() + self.residual_total.weight()
    }

    /// 所有格子 + 残量的 `own` 之和——**必须**等于整份 Profile 的权重合计（§13.3 的
    /// 「聚合不吞/不造权重」最强断言，golden 表逐数字对账用的就是它）。
    #[must_use]
    pub fn self_weight(&self) -> f64 {
        self.cells.values().map(Cell::own).sum::<f64>() + self.residual_own.weight()
    }

    /// 并入另一张分片表（幺半 merge），口径不合返回原因。
    ///
    /// 残量也合并；键数预算取较严的一份（见 [`stricter_limit`]）。
    pub fn merge_checked(mut self, other: Self) -> Result<Self, Refusal> {
        if let Some(reason) = self.scope.merge_refusal(&other.scope) {
            return Err(reason);
        }
        for (key, cell) in other.cells {
            let entry = self
                .cells
                .entry(key)
                .or_insert_with(|| Cell::blank(&self.scope));
            entry.total = std::mem::replace(&mut entry.total, Sum::zero(self.scope.clone()))
                .merged(cell.total.clone())?;
            entry.own = std::mem::replace(&mut entry.own, Sum::zero(self.scope.clone()))
                .merged(cell.own.clone())?;
        }
        self.limit = stricter_limit(self.limit, other.limit);
        self.residual_total =
            std::mem::replace(&mut self.residual_total, Sum::zero(self.scope.clone()))
                .merged(other.residual_total)?;
        self.residual_own =
            std::mem::replace(&mut self.residual_own, Sum::zero(self.scope.clone()))
                .merged(other.residual_own)?;
        self.residual_absorptions = self
            .residual_absorptions
            .saturating_add(other.residual_absorptions);
        Ok(self)
    }

    /// 幺半 merge 的计划签名版：口径不合即 `None`（调用方只需知道「合不了」时用）。
    #[must_use]
    pub fn merge(self, other: Self) -> Option<Self> {
        self.merge_checked(other).ok()
    }
}

/// 统一的 `(权重降序, 键升序)` 排序——只有这一处实现，`ORDER_RULE` 才是真话。
fn sort_rows<K: Ord>(rows: &mut [(K, Cell)], weight: impl Fn(&(K, Cell)) -> f64) {
    rows.sort_by(|a, b| {
        weight(b)
            .partial_cmp(&weight(a))
            .unwrap_or(core::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
}

/// 被拒原因的账面。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefusalTally {
    counts: BTreeMap<Refusal, u64>,
}

impl RefusalTally {
    /// 空账面。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            counts: BTreeMap::new(),
        }
    }

    /// 记一笔。
    pub fn record(&mut self, reason: Refusal) {
        *self.counts.entry(reason).or_insert(0) += 1;
    }

    /// 某一原因的条数。
    #[must_use]
    pub fn of(&self, reason: Refusal) -> u64 {
        self.counts.get(&reason).copied().unwrap_or(0)
    }

    /// 被拒总数。
    #[must_use]
    pub fn total(&self) -> u64 {
        self.counts.values().sum()
    }

    /// 是否一条都没拒过。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    /// 逐原因清单（按原因枚举序，稳定）。
    #[must_use]
    pub fn entries(&self) -> Vec<(Refusal, u64)> {
        self.counts.iter().map(|(k, v)| (*k, *v)).collect()
    }

    /// 并入另一份账面。
    #[must_use]
    pub fn merged(mut self, other: Self) -> Self {
        for (reason, count) in other.counts {
            *self.counts.entry(reason).or_insert(0) += count;
        }
        self
    }
}

/// 吸收失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbsorbError {
    /// 求和口径不合（§9.5）
    Refused(Refusal),
    /// `sample.stack_reference` 与传入的 `stack.stack_id` 不是同一条栈
    StackMismatch,
    /// 栈一帧都没有：既无 Self 也无 Total，聚合它等于造数
    EmptyStack,
    /// 栈与样本的 Recording 不同——跨 Recording 的「栈配样本」拼接本身就是 §9.5-4
    RecordingMismatch,
}

impl AbsorbError {
    /// 话术。
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            AbsorbError::Refused(_) => "求和口径不合，样本未入合计",
            AbsorbError::StackMismatch => "样本引用的栈与传入的栈不是同一条",
            AbsorbError::EmptyStack => "空栈：没有任何帧可归属",
            AbsorbError::RecordingMismatch => "栈与样本属于不同 Recording",
        }
    }
}

/// 让 `?` 能直接把口径拒绝提升为 [`AbsorbError::Refused`]。
impl From<Refusal> for AbsorbError {
    fn from(reason: Refusal) -> Self {
        Self::Refused(reason)
    }
}

/// 四维聚合器（一次扫描建齐四张分片表）。
#[derive(Debug, Clone)]
pub struct Aggregator {
    profile_type: ProfileType,
    window_millis: u64,
    /// 每个轴的键数预算（`None` = 不设限）
    key_limit: Option<usize>,
    /// 至少有一个轴走了残量的样本条数（按样本计，不按吸收次数计）
    degraded_samples: u64,
    scope: Option<Scope>,
    threads: Option<Shard<ThreadKey>>,
    methods: Option<Shard<FrameKey>>,
    stacks: Option<Shard<StackKey>>,
    windows: Option<Shard<WindowKey>>,
    total: Option<Sum>,
    refusals: RefusalTally,
    observed: u64,
    absorbed: u64,
    depth_max: u32,
}

impl Aggregator {
    /// 声明 Profile 类型与时间窗宽度（`window_millis == 0` = 不分窗），不设键预算。
    #[must_use]
    pub const fn new(profile_type: ProfileType, window_millis: u64) -> Self {
        Self::with_key_budget(profile_type, window_millis, None)
    }

    /// 额外声明**每轴键数预算**（大规模 Profile 的内存上界入口）。
    ///
    /// 预算只限格子数，不限样本数：超预算的新键并入残量，因此
    /// [`Aggregation::total_weight`] 与 [`Aggregation::weight_is_conserved`] 仍成立，
    /// 而 [`Aggregation::is_degraded`] 会把这次降级暴露给报告（不得静默）。
    #[must_use]
    pub const fn with_key_budget(
        profile_type: ProfileType,
        window_millis: u64,
        key_limit: Option<usize>,
    ) -> Self {
        Self {
            profile_type,
            window_millis,
            key_limit,
            degraded_samples: 0,
            scope: None,
            threads: None,
            methods: None,
            stacks: None,
            windows: None,
            total: None,
            refusals: RefusalTally::new(),
            observed: 0,
            absorbed: 0,
            depth_max: 0,
        }
    }

    /// 已建立的口径（首条合格样本确定，之后不再改变）。
    #[must_use]
    pub const fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }

    /// 被拒账面（可在 [`Aggregator::finish`] 之前查询，全拒时也要能出报告）。
    #[must_use]
    pub const fn refusals(&self) -> &RefusalTally {
        &self.refusals
    }

    /// 看到的样本条数（含被拒的）。
    #[must_use]
    pub const fn observed(&self) -> u64 {
        self.observed
    }

    /// 已因键预算而降级的样本条数（按样本计）。
    #[must_use]
    pub const fn degraded_samples(&self) -> u64 {
        self.degraded_samples
    }

    /// 真正入合计的条数。
    #[must_use]
    pub const fn absorbed(&self) -> u64 {
        self.absorbed
    }

    /// 吸收一条「栈 + 引用它的样本」。
    ///
    /// 首条口径合格的样本确立 [`Scope`]，之后所有样本都对着这个口径判——
    /// 这就是 §13.4「CPU 与 wall-clock 分开」在单次聚合内的落实。
    pub fn absorb(&mut self, stack: &Stack, sample: &Sample) -> Result<(), AbsorbError> {
        self.observed += 1;
        if sample.stack_reference != Some(stack.stack_id) {
            self.refusals.record(Refusal::DomainRefused);
            return Err(AbsorbError::StackMismatch);
        }
        if stack.frames.is_empty() {
            return Err(AbsorbError::EmptyStack);
        }
        if stack.recording_id != sample.recording_id {
            self.refusals.record(Refusal::RecordingMismatch);
            return Err(AbsorbError::RecordingMismatch);
        }
        let scope = match &self.scope {
            Some(existing) => existing.clone(),
            None => match Scope::of(sample, self.profile_type) {
                Some(scope) => {
                    self.scope = Some(scope.clone());
                    self.threads = Some(capped_shard(&scope, self.key_limit));
                    self.methods = Some(capped_shard(&scope, self.key_limit));
                    self.stacks = Some(capped_shard(&scope, self.key_limit));
                    self.windows = Some(capped_shard(&scope, self.key_limit));
                    self.total = Some(Sum::zero(scope.clone()));
                    scope
                }
                None => {
                    self.refusals.record(if sample.weight.is_valid() {
                        Refusal::WeightInconsistent
                    } else {
                        Refusal::WeightNotDeclared
                    });
                    return Err(AbsorbError::Refused(if sample.weight.is_valid() {
                        Refusal::WeightInconsistent
                    } else {
                        Refusal::WeightNotDeclared
                    }));
                }
            },
        };
        // 口径已建立后，样本自身语义不合格就单独记账，不污染任何格子
        let mut probe = Sum::zero(scope.clone());
        if let Err(reason) = probe.absorb(sample) {
            self.refusals.record(reason);
            return Err(AbsorbError::Refused(reason));
        }

        // 口径已由 `probe` 验证，四个轴共享同一个 [`Scope`]，因此不会再各自拒绝——
        // 这一事实必须写成断言而不是依赖它：若将来轴间口径不一致，这里会立即爆。
        //
        // **但有副作用的调用不能写在 `debug_assert!` 的参数位上**：该宏在 release
        // 下不求值参数，整个吸收会静默变空操作（release 档资源实测就抓到过）。
        // 因此统一先执行、再断言，两侧行为必须一致。
        //
        // 降级账按「本条样本前后残量吸收次数的增量」记，而不是预先查一次判据：
        // 一条深栈会在本次 absorb 内部就把格子填满，预测时看到的还是空表（实测
        // 会漏记）。取增量则判据只存在于 [`Shard::absorb_into`] 一处。
        let residual_before = self.residual_absorptions();
        let (thread_key, _) = ThreadKey::of(sample);
        if let Some(threads) = self.threads.as_mut() {
            let absorbed = threads.absorb_total(&thread_key, sample);
            debug_assert!(
                absorbed.is_ok(),
                "线程轴不该拒已验证口径的样本：{absorbed:?}"
            );
        }
        if let Some(stacks) = self.stacks.as_mut() {
            let absorbed = stacks.absorb_total(&StackKey::of(stack), sample);
            debug_assert!(absorbed.is_ok(), "栈轴不该拒已验证口径的样本：{absorbed:?}");
        }
        let window_key = WindowKey::of(sample, self.window_millis);
        if let Some(windows) = self.windows.as_mut() {
            let absorbed = windows.absorb_total(&window_key, sample);
            debug_assert!(
                absorbed.is_ok(),
                "时间轴不该拒已验证口径的样本：{absorbed:?}"
            );
        }
        if let Some(methods) = self.methods.as_mut() {
            let absorbed = Self::absorb_path(methods, stack, sample);
            debug_assert!(
                absorbed.is_ok(),
                "方法轴不该拒已验证口径的样本：{absorbed:?}"
            );
        }
        if let Some(total) = self.total.as_mut() {
            let absorbed = total.absorb(sample);
            debug_assert!(absorbed.is_ok(), "合计不该拒已验证口径的样本：{absorbed:?}");
        }
        if self.residual_absorptions() > residual_before {
            self.degraded_samples = self.degraded_samples.saturating_add(1);
        }
        self.depth_max = self.depth_max.max(stack.frames.len() as u32);
        self.absorbed += 1;
        Ok(())
    }

    /// 四个轴的残量吸收次数合计（仅供降级记账，不对外）。
    fn residual_absorptions(&self) -> u64 {
        self.threads
            .as_ref()
            .map_or(0, Shard::residual_absorptions)
            .saturating_add(self.methods.as_ref().map_or(0, Shard::residual_absorptions))
            .saturating_add(self.stacks.as_ref().map_or(0, Shard::residual_absorptions))
            .saturating_add(self.windows.as_ref().map_or(0, Shard::residual_absorptions))
    }

    /// 方法轴：一条栈内**去重**后逐键进 Total，叶子键单独进 Self。
    ///
    /// 「去重」是 golden 口径的原文（GD-P12.yaml 头注「每条栈计一次，即使递归多次」）：
    /// `rec;fib;fib;fib;base` 只给 `fib` 贡献一次 Total。不去重就会把递归深度
    /// 当成耗时，那是 §13.3 明确禁止的读法。
    ///
    /// 叶子单独走 [`Shard::absorb_self`]而不是「同一个吸收既加 Total 又加 Self」：
    /// 形如 `a;b;a` 的栈里，`a` 既在栈中又在叶子，两个口径必须能各自成立。
    fn absorb_path(
        methods: &mut Shard<FrameKey>,
        stack: &Stack,
        sample: &Sample,
    ) -> Result<(), Refusal> {
        let keys: Vec<FrameKey> = stack.frames.iter().map(FrameKey::of).collect();
        let mut seen: BTreeSet<&FrameKey> = BTreeSet::new();
        for key in &keys {
            // 同一条栈里重复的键只计一次 Total
            if seen.insert(key) {
                methods.absorb_total(key, sample)?;
            }
        }
        match keys.last() {
            Some(leaf) => methods.absorb_self(leaf, sample),
            // `Aggregator::absorb` 已拦过空栈，这里只是把前提写清楚
            None => Ok(()),
        }
    }

    /// 并入另一个聚合器（分片 fold 的 join）。任一侧尚无口径时直接采纳另一侧。
    #[must_use]
    pub fn merge(self, other: Self) -> Option<Self> {
        self.merge_checked(other).ok()
    }

    /// [`Aggregator::merge`] 的诊断版。
    pub fn merge_checked(mut self, other: Self) -> Result<Self, Refusal> {
        let scope = match (&self.scope, &other.scope) {
            (Some(left), Some(right)) => {
                if let Some(reason) = left.merge_refusal(right) {
                    return Err(reason);
                }
                left.clone()
            }
            (Some(_), None) => return Ok(self.recount(other)),
            (None, Some(_)) => return Ok(other.recount(self)),
            (None, None) => return Ok(self.absorb_counters(other)),
        };
        if self.scope.is_none() {
            self = Self {
                scope: Some(scope.clone()),
                threads: Some(capped_shard(&scope, self.key_limit)),
                methods: Some(capped_shard(&scope, self.key_limit)),
                stacks: Some(capped_shard(&scope, self.key_limit)),
                windows: Some(capped_shard(&scope, self.key_limit)),
                total: Some(Sum::zero(scope.clone())),
                ..self
            };
        }
        let other = {
            let mut filler = other;
            if filler.scope.is_none() {
                let limit = filler.key_limit;
                filler = Self {
                    scope: Some(scope.clone()),
                    threads: Some(capped_shard(&scope, limit)),
                    methods: Some(capped_shard(&scope, limit)),
                    stacks: Some(capped_shard(&scope, limit)),
                    windows: Some(capped_shard(&scope, limit)),
                    total: Some(Sum::zero(scope.clone())),
                    ..filler
                };
            }
            filler
        };
        let Self {
            threads,
            methods,
            stacks,
            windows,
            total,
            refusals,
            depth_max,
            degraded_samples,
            key_limit: other_limit,
            ..
        } = other;
        let self_limit = self.key_limit;
        if let Some(right) = threads {
            self.threads = Some(
                self.threads
                    .take()
                    .unwrap_or_else(|| capped_shard(&scope, self_limit))
                    .merge_checked(right)?,
            );
        }
        if let Some(right) = methods {
            self.methods = Some(
                self.methods
                    .take()
                    .unwrap_or_else(|| capped_shard(&scope, self_limit))
                    .merge_checked(right)?,
            );
        }
        if let Some(right) = stacks {
            self.stacks = Some(
                self.stacks
                    .take()
                    .unwrap_or_else(|| capped_shard(&scope, self_limit))
                    .merge_checked(right)?,
            );
        }
        if let Some(right) = windows {
            self.windows = Some(
                self.windows
                    .take()
                    .unwrap_or_else(|| capped_shard(&scope, self_limit))
                    .merge_checked(right)?,
            );
        }
        if let Some(right) = total {
            self.total = Some(
                self.total
                    .take()
                    .unwrap_or_else(|| Sum::zero(scope.clone()))
                    .merged(right)?,
            );
        }
        self.refusals = std::mem::take(&mut self.refusals).merged(refusals);
        self.depth_max = self.depth_max.max(depth_max);
        self.degraded_samples = self.degraded_samples.saturating_add(degraded_samples);
        self.key_limit = stricter_limit(self_limit, other_limit);
        Ok(self)
    }

    /// 对侧没有数据时只搬计数器与账面。
    fn recount(mut self, empty: Self) -> Self {
        self.refusals = std::mem::take(&mut self.refusals).merged(empty.refusals);
        self.observed += empty.observed;
        self.depth_max = self.depth_max.max(empty.depth_max);
        self
    }

    /// 两侧都空。
    fn absorb_counters(mut self, empty: Self) -> Self {
        self.refusals = std::mem::take(&mut self.refusals).merged(empty.refusals);
        self.observed += empty.observed;
        self
    }

    /// 出结果。一条都没吸收进去时返回 `None`（空结果不该伪装成「分析过了，全是 0」）。
    #[must_use]
    pub fn finish(self) -> Option<Aggregation> {
        Some(Aggregation {
            profile_type: self.profile_type,
            scope: self.scope?,
            threads: self.threads?,
            methods: self.methods?,
            stacks: self.stacks?,
            windows: self.windows?,
            total: self.total?,
            refusals: self.refusals,
            observed: self.observed,
            absorbed: self.absorbed,
            depth_max: self.depth_max,
            window_millis: self.window_millis,
            key_limit: self.key_limit,
            degraded_samples: self.degraded_samples,
        })
    }
}

/// 一次完整聚合的产物。
#[derive(Debug, Clone, PartialEq)]
pub struct Aggregation {
    /// 声明的 Profile 类型
    profile_type: ProfileType,
    /// 口径
    scope: Scope,
    /// 线程轴
    threads: Shard<ThreadKey>,
    /// 方法轴
    methods: Shard<FrameKey>,
    /// 栈轴
    stacks: Shard<StackKey>,
    /// 时间窗轴
    windows: Shard<WindowKey>,
    /// 合计
    total: Sum,
    /// 被拒账面
    refusals: RefusalTally,
    /// 看到的条数
    observed: u64,
    /// 入合计的条数
    absorbed: u64,
    /// 最大栈深
    depth_max: u32,
    /// 分窗宽度
    window_millis: u64,
    /// 每轴键数预算（`None` = 不设限）
    key_limit: Option<usize>,
    /// 至少有一个轴走了残量的样本条数
    degraded_samples: u64,
}

impl Aggregation {
    /// 口径。
    #[must_use]
    pub const fn scope(&self) -> &Scope {
        &self.scope
    }

    /// 声明的 Profile 类型。
    #[must_use]
    pub const fn profile_type(&self) -> ProfileType {
        self.profile_type
    }

    /// 线程轴。
    #[must_use]
    pub const fn threads(&self) -> &Shard<ThreadKey> {
        &self.threads
    }

    /// 方法轴。
    #[must_use]
    pub const fn methods(&self) -> &Shard<FrameKey> {
        &self.methods
    }

    /// 栈轴。
    #[must_use]
    pub const fn stacks(&self) -> &Shard<StackKey> {
        &self.stacks
    }

    /// 时间窗轴。
    #[must_use]
    pub const fn windows(&self) -> &Shard<WindowKey> {
        &self.windows
    }

    /// 合计格子。
    #[must_use]
    pub const fn total(&self) -> &Sum {
        &self.total
    }

    /// 权重合计。
    #[must_use]
    pub fn total_weight(&self) -> f64 {
        self.total.weight()
    }

    /// 被拒账面。
    #[must_use]
    pub const fn refusals(&self) -> &RefusalTally {
        &self.refusals
    }

    /// 看到的条数（含被拒）。
    #[must_use]
    pub const fn observed(&self) -> u64 {
        self.observed
    }

    /// 入合计的条数。
    #[must_use]
    pub const fn absorbed(&self) -> u64 {
        self.absorbed
    }

    /// 栈数（= 栈轴键基数）。
    #[must_use]
    pub fn stack_count(&self) -> usize {
        self.stacks.len()
    }

    /// 最大栈深。
    #[must_use]
    pub const fn depth_max(&self) -> u32 {
        self.depth_max
    }

    /// 分窗宽度。
    #[must_use]
    pub const fn window_millis(&self) -> u64 {
        self.window_millis
    }

    /// 合计是否逐位可复现。
    #[must_use]
    pub fn weight_is_exact(&self) -> bool {
        self.total.weight_is_exact()
    }

    /// 每轴键数预算（`None` = 不设限）。
    #[must_use]
    pub const fn key_limit(&self) -> Option<usize> {
        self.key_limit
    }

    /// 是否因键预算而降级（任一个轴有样本没拿到自己的格子）。
    ///
    /// 这是「完整性标记」：报告引用任何逐帧数字时都得同时把这句话带上去。
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.degraded_samples > 0
            || self.threads.is_degraded()
            || self.methods.is_degraded()
            || self.stacks.is_degraded()
            || self.windows.is_degraded()
    }

    /// 至少有一个轴走了残量的样本条数（按样本计）。
    #[must_use]
    pub const fn degraded_samples(&self) -> u64 {
        self.degraded_samples
    }

    /// 因预算没拿到格子的吸收次数（逐轴汇总，方法轴一条样本最多两次）。
    #[must_use]
    pub fn residual_absorptions(&self) -> u64 {
        self.threads
            .residual_absorptions()
            .saturating_add(self.methods.residual_absorptions())
            .saturating_add(self.stacks.residual_absorptions())
            .saturating_add(self.windows.residual_absorptions())
    }

    /// 残量里拿到的 Total 权重（降级不丢权重的直接证据）。
    #[must_use]
    pub fn residual_weight(&self) -> f64 {
        self.threads.residual_total().weight()
            + self.methods.residual_total().weight()
            + self.stacks.residual_total().weight()
            + self.windows.residual_total().weight()
    }

    /// 降级时要随数字同现的那句话；未降级返回 `None`。
    ///
    /// 不在本层写新口径：它只把「有多少条、多少权重没拿到格子」陈述成事实，
    /// 不评价结果能不能用。
    #[must_use]
    pub fn completeness_note(&self) -> Option<String> {
        if !self.is_degraded() {
            return None;
        }
        Some(format!(
            "PARTIAL：键预算 {} 已用满，{} 条样本未获得独立键格子（{} 次吸收进入残量），\
             合计与逐帧明细不一致，后者仅供排序参考",
            self.key_limit.unwrap_or(usize::MAX),
            self.degraded_samples,
            self.residual_absorptions(),
        ))
    }

    /// 「聚合不吞/不造权重」自检：`Σ Self == 合计权重`。
    ///
    /// 这是 GD-P12.yaml `notes` 里那句「最强回归断言」的类型化形态：每条栈恰好
    /// 贡献一个叶子 Self，所以两者不等就只能是「吞了或造了」。
    #[must_use]
    pub fn weight_is_conserved(&self) -> bool {
        (self.methods.self_weight() - self.total.weight()).abs() <= f64::EPSILON
    }

    /// 把两份已完成的结果并入一份（application 层 `CpuPool` 分片 fold 的 join 点）。
    ///
    /// 与 [`Aggregator::merge`] 同构，只是作用于 `finish()` 之后的产物——这让
    /// 「每片一个任务、任务直接回传结果」成为合法用法，而不必把可变的
    /// [`Aggregator`] 送进线程池。
    pub fn merge(self, other: Self) -> Option<Self> {
        self.merge_checked(other).ok()
    }

    /// [`Aggregation::merge`] 的诊断版。
    pub fn merge_checked(self, other: Self) -> Result<Self, Refusal> {
        if self.profile_type != other.profile_type {
            return Err(Refusal::ProfileTypeMismatch);
        }
        if self.window_millis != other.window_millis {
            return Err(Refusal::PeriodMismatch);
        }
        let scope = self.scope.clone();
        if scope.merge_refusal(&other.scope).is_some() {
            return Err(Refusal::RecordingMismatch);
        }
        Ok(Self {
            threads: self.threads.merge_checked(other.threads)?,
            methods: self.methods.merge_checked(other.methods)?,
            stacks: self.stacks.merge_checked(other.stacks)?,
            windows: self.windows.merge_checked(other.windows)?,
            total: self.total.merged(other.total)?,
            refusals: self.refusals.merged(other.refusals),
            observed: self.observed.saturating_add(other.observed),
            absorbed: self.absorbed.saturating_add(other.absorbed),
            depth_max: self.depth_max.max(other.depth_max),
            profile_type: self.profile_type,
            window_millis: self.window_millis,
            key_limit: stricter_limit(self.key_limit, other.key_limit),
            degraded_samples: self.degraded_samples.saturating_add(other.degraded_samples),
            scope,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::{RecordingId, SampleId};
    use jpa_domain::profile::{
        Frame, FrameType, SampleWeight, Stack, StackStatus, ThreadAttribution, ThreadReference,
        WeightSemantics, WeightUnit,
    };
    use jpa_kernel::{QualityState, Timestamp};

    fn counted(value: f64) -> SampleWeight {
        SampleWeight::raw(value, WeightUnit::Count, WeightSemantics::SampleCount)
    }

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    /// 按 collapsed 文本建一条栈（帧名 = 文本，故键落在 `NameOnly`）。
    fn stack_of(recording: RecordingId, path: &[&str], weight: f64) -> (Stack, Sample) {
        let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
        stack.stack_status = StackStatus::Complete;
        for (index, name) in path.iter().enumerate() {
            let mut frame = Frame::new(*name, index as u32, FrameType::MethodFrame);
            frame.symbol_name = Some((*name).to_string());
            stack.push_frame(frame);
        }
        let mut sample = Sample::new(
            SampleId::new(),
            recording,
            at(1_700_000_000_000),
            counted(weight),
            "collapsed",
        )
        .expect("必填四项齐备");
        sample.stack_reference = Some(stack.stack_id);
        sample.source_sample_id = Some("line-1".to_string());
        sample.sample_quality = QualityState::Observed;
        (stack, sample)
    }

    fn aggregator() -> Aggregator {
        Aggregator::new(ProfileType::CpuSampling, 0)
    }

    #[test]
    fn first_sample_fixes_the_scope_and_later_semantics_are_refused() {
        let recording = RecordingId::new();
        let mut aggregator = aggregator();
        let (stack, sample) = stack_of(recording, &["main", "a"], 4.0);
        aggregator.absorb(&stack, &sample).expect("首条建立口径");
        // 换成纳秒 CPU 时间语义：单位+语义都变了
        let mut alien = sample.clone();
        alien.weight = SampleWeight::raw(
            4.0,
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        alien.sample_id = SampleId::new();
        assert_eq!(
            aggregator.absorb(&stack, &alien),
            Err(AbsorbError::Refused(Refusal::SemanticsMismatch)),
            "同一份数据里混进不同语义的权重必须被拒并留账"
        );
        assert_eq!(aggregator.refusals().of(Refusal::SemanticsMismatch), 1);
        assert_eq!(aggregator.absorbed(), 1);
        assert_eq!(aggregator.observed(), 2);
    }

    #[test]
    fn sample_pointing_at_another_stack_is_refused_not_silently_kept() {
        let recording = RecordingId::new();
        let mut aggregator = aggregator();
        let (stack, sample) = stack_of(recording, &["main"], 1.0);
        aggregator.absorb(&stack, &sample).expect("口径成立");
        let (other, mut dangling) = stack_of(recording, &["other"], 2.0);
        dangling.stack_reference = Some(StackId::new());
        assert_eq!(
            aggregator.absorb(&stack, &dangling),
            Err(AbsorbError::StackMismatch)
        );
        assert_eq!(
            aggregator
                .absorb(&other, &sample)
                .expect_err("传入的栈与样本指向的栈不同"),
            AbsorbError::StackMismatch
        );
    }

    #[test]
    fn recursion_counts_total_once_per_stack() {
        let recording = RecordingId::new();
        let mut aggregator = aggregator();
        let (stack, sample) = stack_of(recording, &["rec", "fib", "fib", "fib", "base"], 25.0);
        aggregator.absorb(&stack, &sample).expect("吸收");
        let done = aggregator.finish().expect("有数据");
        let fib = done
            .methods()
            .keys()
            .find(|key| key.display() == "fib")
            .expect("fib 在表里");
        assert_eq!(done.methods().cell(fib).expect("fib 格子").total(), 25.0);
        assert_eq!(done.methods().cell(fib).expect("fib 格子").total_count(), 1);
        assert_eq!(done.methods().cell(fib).expect("fib 格子").own(), 0.0);
        let base = done
            .methods()
            .keys()
            .find(|key| key.display() == "base")
            .expect("base 在表里");
        assert_eq!(
            done.methods().cell(base).expect("base 格子").own(),
            25.0,
            "叶子才进 Self"
        );
    }

    #[test]
    fn self_sum_equals_grand_total() {
        let recording = RecordingId::new();
        let mut aggregator = aggregator();
        for (path, weight) in [
            (vec!["main", "a", "c"], 10.0),
            (vec!["main", "a", "d"], 5.0),
            (vec!["main"], 1.0),
            (vec!["worker-1", "task", "compute"], 20.0),
        ] {
            let (stack, sample) = stack_of(recording, &path, weight);
            aggregator.absorb(&stack, &sample).expect("吸收");
        }
        let done = aggregator.finish().expect("有数据");
        assert_eq!(done.total_weight(), 36.0);
        assert!(
            done.weight_is_conserved(),
            "ΣSelf={} 必须等于合计 {}",
            done.methods().self_weight(),
            done.total_weight()
        );
        // 只有前三条栈带 main：10 + 5 + 1 = 16（第四条是 worker 树）
        assert_eq!(
            done.methods()
                .cell(&FrameKey {
                    display: "main".to_string(),
                    kind: IdentityKind::NameOnly,
                    class: None,
                })
                .expect("main")
                .total(),
            16.0,
            "main 出现在前三条栈里，不是全部四条"
        );
    }

    #[test]
    fn merge_is_order_independent_over_shards() {
        let recording = RecordingId::new();
        let built = |paths: &[(&[&str], f64)]| {
            let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
            for (path, weight) in paths {
                let (stack, sample) = stack_of(recording, path, *weight);
                aggregator.absorb(&stack, &sample).expect("吸收");
            }
            aggregator.finish().expect("有数据")
        };
        let left = built(&[(&["main", "a", "x"], 3.0), (&["main"], 2.0)]);
        // 右片把 `a` 放在栈中间（叶子是 `run`），否则两片都会贡献 Self，
        // 测不到「Total 跳片合并、Self 仍只来自叶子」这一条
        let right = built(&[(&["worker", "a", "run"], 7.0)]);
        let forward = left.clone().merge(right.clone()).expect("同口径可合");
        let backward = right.clone().merge(left.clone()).expect("反向也可合");
        assert_eq!(forward.total_weight(), backward.total_weight());
        assert_eq!(
            forward.methods().self_weight(),
            backward.methods().self_weight()
        );
        assert_eq!(forward.total_weight(), 12.0);
        // a 在两侧都出现且都不是叶子：合并后 Total=10、Self=0
        let key = FrameKey {
            display: "a".to_string(),
            kind: IdentityKind::NameOnly,
            class: None,
        };
        let cell = backward.methods().cell(&key).expect("a 在合并结果里");
        assert_eq!((cell.total(), cell.total_count()), (10.0, 2));
        assert_eq!(cell.own(), 0.0, "两侧都不是叶子，合并也不得凭空出 Self");
    }

    #[test]
    fn merge_across_recordings_is_refused() {
        let mut left = Aggregator::new(ProfileType::CpuSampling, 0);
        let (stack, sample) = stack_of(RecordingId::new(), &["main"], 1.0);
        left.absorb(&stack, &sample).expect("口径成立");
        let mut right = Aggregator::new(ProfileType::CpuSampling, 0);
        let (other_stack, other_sample) = stack_of(RecordingId::new(), &["main"], 1.0);
        right.absorb(&other_stack, &other_sample).expect("口径成立");
        // 两条路径的 recording_id 不同：Scope 由样本 recording 声明吗？
        // `context_of` 用的是 `RecordingId::nil()`，跨 Recording 拦阻点在
        // `AggregationContext::recording_id`，故这里必须显式改写才测得到（与
        // context.rs 的 `cross_recording_merge_is_refused` 同一手法）。
        left.scope.as_mut().expect("已建口径").context.recording_id = RecordingId::new();
        right.scope.as_mut().expect("已建口径").context.recording_id = RecordingId::new();
        assert!(
            left.merge(right).is_none(),
            "§9.5-4：跨 Recording 的 fold 必须失败"
        );
    }

    #[test]
    fn thread_name_never_becomes_the_key() {
        let recording = RecordingId::new();
        let (mut stack, mut sample) = stack_of(recording, &["main"], 3.0);
        stack.stack_id = StackId::new();
        sample.stack_reference = Some(stack.stack_id);
        sample.attribution = ThreadAttribution::Direct;
        sample.thread_reference = Some(ThreadReference {
            jvm_thread_identity: None,
            os_thread_identity: None,
            thread_name: Some("pool-1-thread-7".to_string()),
            thread_id: Some(7),
            thread_lifecycle: None,
            thread_type: None,
        });
        let (key, display) = ThreadKey::of(&sample);
        assert_eq!(
            key,
            ThreadKey::IdentityMissing,
            "只有名字不构成身份（§8.1）"
        );
        assert_eq!(display.as_deref(), Some("pool-1-thread-7"), "名字只做展示");
        assert!(!key.is_attributable());
    }

    #[test]
    fn windows_bucket_by_declared_span_and_isolate_indeterminate_times() {
        let mut sample = Sample::new(
            SampleId::new(),
            RecordingId::new(),
            at(1_700_000_001_234),
            counted(1.0),
            "collapsed",
        )
        .expect("必填四项");
        assert_eq!(
            WindowKey::of(&sample, 1_000).start_millis,
            Some(1_700_000_001_000),
            "向下取整到窗口左边界"
        );
        assert_eq!(WindowKey::of(&sample, 0), WindowKey::UNSPANDED);
        // Tick 单位没有 tick 频率就归一化不出纳秒（kernel `normalize` 返回 None），
        // 这才是「时刻不可判定」的真实形态
        sample.sample_timestamp = Timestamp::from_raw(
            5,
            jpa_kernel::RawUnit::Tick,
            jpa_kernel::ClockDomainId::jvm(&jpa_kernel::JvmInstanceId::new()),
            jpa_kernel::TimeScale::JvmRelative,
        );
        assert_eq!(
            WindowKey::of(&sample, 1_000),
            WindowKey::INDETERMINATE,
            "换算不出 unix 毫秒时单独成桶，不冒充窗口 0"
        );
    }

    #[test]
    fn rows_follow_weight_desc_then_key_asc() {
        let recording = RecordingId::new();
        let mut aggregator = aggregator();
        for (path, weight) in [
            (vec!["zeta"], 5.0),
            (vec!["alpha"], 5.0),
            (vec!["mid"], 9.0),
        ] {
            let (stack, sample) = stack_of(recording, &path, weight);
            aggregator.absorb(&stack, &sample).expect("吸收");
        }
        let rows = aggregator.finish().expect("有数据").methods().rows();
        let names: Vec<&str> = rows.iter().map(|(key, _)| key.display()).collect();
        assert_eq!(
            names,
            vec!["mid", "alpha", "zeta"],
            "并列权重按键升序，否则跨轮顺序会随迭代变化"
        );
    }

    #[test]
    fn empty_stack_and_unweightable_sample_leave_no_cells() {
        let recording = RecordingId::new();
        let mut aggregator = aggregator();
        let mut bare = Stack::new(StackId::new(), recording, 0);
        bare.stack_status = StackStatus::Complete;
        let mut sample = Sample::new(SampleId::new(), recording, at(0), counted(1.0), "collapsed")
            .expect("必填四项");
        sample.stack_reference = Some(bare.stack_id);
        assert_eq!(
            aggregator.absorb(&bare, &sample),
            Err(AbsorbError::EmptyStack),
            "空栈吸收等于凭空造数"
        );
        // 语义未声明的权重：首条就立不起口径
        let (stack, mut loose) = stack_of(recording, &["main"], 1.0);
        loose.weight = SampleWeight::raw(1.0, WeightUnit::Unknown, WeightSemantics::Unknown);
        assert_eq!(
            aggregator.absorb(&stack, &loose),
            Err(AbsorbError::Refused(Refusal::WeightNotDeclared))
        );
        assert_eq!(aggregator.observed(), 2, "被拒也要数得出来");
        assert_eq!(aggregator.absorbed(), 0);
        assert!(aggregator.finish().is_none(), "什么都没吸收时不出空结果");
    }

    #[test]
    fn identity_kinds_are_ordered_by_trust_and_named_keys_carry_class() {
        assert!(IdentityKind::Admissible < IdentityKind::NameOnly);
        assert!(IdentityKind::NameOnly < IdentityKind::Anonymous);
        assert!(!IdentityKind::NameOnly.may_claim_same_method());
        for kind in IdentityKind::ALL {
            assert!(kind.explanation().chars().count() > 6, "{kind:?}");
        }
        assert_eq!(
            class_from_name("com.foo.Bar.method(NI)"),
            Some("com.foo.Bar".into())
        );
        assert_eq!(
            class_from_name("com.foo.Bar#method"),
            Some("com.foo.Bar".into())
        );
        assert_eq!(
            class_from_name("<com.foo.Bar.method>"),
            Some("com.foo.Bar".into())
        );
        assert_eq!(class_from_name("main"), None, "没有分隔符就不猜类名");
    }

    #[test]
    fn admissible_identity_beats_symbol_name_for_the_key() {
        let mut frame = Frame::new("f1", 0, FrameType::MethodFrame);
        frame.symbol_name = Some("a.b.c".to_string());
        assert_eq!(FrameKey::of(&frame).identity(), IdentityKind::NameOnly);
        frame.java_identity = Some(jpa_domain::profile::JavaFrameIdentity {
            class_identity: Some("cls-1".to_string()),
            class_loader_identity: Some("cl-1".to_string()),
            class_name: Some("com.foo.Bar".to_string()),
            method_name: Some("method".to_string()),
            method_descriptor: Some("()I".to_string()),
            class_version: None,
            code_location: None,
            symbolization: jpa_domain::profile::SymbolizationStatus::Resolved,
        });
        let key = FrameKey::of(&frame);
        assert_eq!(key.identity(), IdentityKind::Admissible);
        assert_eq!(key.display(), "com.foo.Bar#method()I");
        assert_eq!(key.derived_class(), Some("com.foo.Bar"));
        // 身份退化到「只剩类名 + 方法名」时 `identity_is_admissible` 为假
        // （`JavaFrameIdentity::is_name_only` 同时要求 class_identity /
        // class_loader_identity / method_descriptor 三者皆空），必须降回 NameOnly
        let degraded = frame.java_identity.as_mut().expect("刚设过");
        degraded.class_identity = None;
        degraded.class_loader_identity = None;
        degraded.method_descriptor = None;
        assert_eq!(
            FrameKey::of(&frame).identity(),
            IdentityKind::NameOnly,
            "§18.1-5：类名+方法名不构成身份"
        );
    }

    #[test]
    fn anonymous_key_prefers_the_instruction_pointer() {
        let mut frame = Frame::new("raw-9", 0, FrameType::NativeFrame);
        frame.instruction_pointer = Some(0x7fff_1234);
        let key = FrameKey::of(&frame);
        assert_eq!(key.identity(), IdentityKind::Anonymous);
        assert_eq!(key.display(), "0x000000007fff1234", "固定 16 位十六进制");
        let fallback = FrameKey::of(&Frame::new("raw-9", 0, FrameType::NativeFrame));
        assert_eq!(fallback.display(), "raw-9", "地址也没了才退到 frame_id");
    }

    #[test]
    fn refusal_tally_adds_up_across_merges() {
        let mut left = RefusalTally::new();
        left.record(Refusal::NotFinite);
        left.record(Refusal::NotFinite);
        left.record(Refusal::Negative);
        let mut right = RefusalTally::new();
        right.record(Refusal::NotFinite);
        let merged = left.merged(right);
        assert_eq!(merged.of(Refusal::NotFinite), 3);
        assert_eq!(merged.of(Refusal::Negative), 1);
        assert_eq!(merged.of(Refusal::PeriodMismatch), 0);
        assert_eq!(merged.total(), 4);
        assert_eq!(merged.entries().len(), 2, "只有真出现过的原因才进清单");
    }

    // -- 键基数预算（`tests/resource_budget.rs` 断言的行为基础）-----------------

    /// 一条深栈，帧名全部不同，便于精确控制键数。
    fn chain(depth: usize) -> Vec<String> {
        (0..depth).map(|index| format!("f{index:03}")).collect()
    }

    #[test]
    fn key_budget_folds_new_keys_into_the_residual_without_losing_weight() {
        let recording = RecordingId::new();
        let path = chain(10);
        let names: Vec<&str> = path.iter().map(String::as_str).collect();
        let mut aggregator = Aggregator::with_key_budget(ProfileType::CpuSampling, 0, Some(4));
        let (stack, sample) = stack_of(recording, &names, 10.0);
        aggregator.absorb(&stack, &sample).expect("吸收");
        let done = aggregator.finish().expect("有数据");

        // 前 4 个键进格子，f004..f009 进残量
        assert_eq!(done.methods().len(), 4, "格子数就是预算，不因残量而虚增");
        assert!(done.methods().is_degraded());
        assert_eq!(
            done.methods().residual_absorptions(),
            7,
            "6 个中间键进 Total 残量 + 叶子进 Self 残量"
        );
        assert_eq!(done.methods().residual_total().weight(), 60.0);
        assert_eq!(done.methods().residual_own().weight(), 10.0);
        // 一条样本最多算一次降级（按样本计而不是按吸收次计）
        assert_eq!(done.degraded_samples(), 1);
        // 降级的只是逐键明细，权重一分不丢
        assert_eq!(done.total_weight(), 10.0);
        assert!(
            done.weight_is_conserved(),
            "ΣSelf={} 必须等于合计 {}",
            done.methods().self_weight(),
            done.total_weight()
        );
        // 被降级的键没有格子可查——这正是丢掉的细节，报告不得假装还在
        let missing = FrameKey {
            display: "f009".to_string(),
            kind: IdentityKind::NameOnly,
            class: None,
        };
        assert!(done.methods().cell(&missing).is_none());
    }

    #[test]
    fn budget_only_bounds_new_keys_not_existing_ones() {
        let recording = RecordingId::new();
        // 同一栈同一批键重复吸收 5 次：键集合始终是 {main, hot}，不该碰预算
        let (stack, sample) = stack_of(recording, &["main", "hot"], 3.0);
        let mut aggregator = Aggregator::with_key_budget(ProfileType::CpuSampling, 0, Some(2));
        for _ in 0..5 {
            aggregator.absorb(&stack, &sample).expect("吸收");
        }
        let done = aggregator.finish().expect("有数据");
        assert!(
            !done.is_degraded(),
            "已有键继续累加不是降级：{:?}",
            done.completeness_note()
        );
        assert_eq!(done.methods().len(), 2);
        assert_eq!(done.total_weight(), 15.0);
        let hot = FrameKey {
            display: "hot".to_string(),
            kind: IdentityKind::NameOnly,
            class: None,
        };
        assert_eq!(done.methods().cell(&hot).expect("hot").total(), 15.0);
        assert!(done.weight_is_conserved());
    }

    #[test]
    fn degradation_is_declared_in_words_and_absent_when_unused() {
        let recording = RecordingId::new();
        // 固定栈 id：`stack_of` 每次都取新 UUID，不对齐的话「逐位相同」根本无从谈起。
        let shared_stack = StackId::new();
        let run = |limit: Option<usize>, depth: usize| {
            let path = chain(depth);
            let names: Vec<&str> = path.iter().map(String::as_str).collect();
            let mut aggregator = Aggregator::with_key_budget(ProfileType::CpuSampling, 0, limit);
            let (mut stack, mut sample) = stack_of(recording, &names, 1.0);
            stack.stack_id = shared_stack;
            sample.stack_reference = Some(shared_stack);
            aggregator.absorb(&stack, &sample).expect("吸收");
            aggregator.finish().expect("有数据")
        };

        let roomy = run(Some(99), 10);
        assert!(!roomy.is_degraded());
        assert_eq!(
            roomy.completeness_note(),
            None,
            "没降级就不许凭空声明不完整"
        );
        assert_eq!(roomy.key_limit(), Some(99));
        assert_eq!(roomy.residual_weight(), 0.0);

        let tight = run(Some(3), 10);
        assert!(tight.is_degraded());
        let note = tight.completeness_note().expect("降级必须可声明");
        assert!(note.starts_with("PARTIAL"), "完整性标记要能被 grep：{note}");
        assert!(note.contains("3"), "要说清预算是多少：{note}");
        assert!(note.contains("1 条样本"), "要说清多少条样本被降级：{note}");
        // 预算没碰到时数字逐位相同——预算是观察策略，不得改写结果。
        // 只比数据部分：`limit`/`key_limit` 本身就不相等，那正是它们该不同的字段。
        let free = run(None, 10);
        assert_eq!(free.methods().rows(), roomy.methods().rows());
        assert_eq!(free.stacks().rows(), roomy.stacks().rows());
        assert_eq!(free.threads().rows(), roomy.threads().rows());
        assert_eq!(free.total_weight(), roomy.total_weight());
        assert_eq!(free.depth_max(), roomy.depth_max());
        assert_eq!(free.refusals(), roomy.refusals());
        assert_eq!(free, run(None, 10), "同输入同策略必须逐位可复现");
    }

    #[test]
    fn merging_aggregations_adopts_the_stricter_key_budget() {
        let recording = RecordingId::new();
        let built = |limit: Option<usize>, paths: &[&[&str]]| {
            let mut aggregator = Aggregator::with_key_budget(ProfileType::CpuSampling, 0, limit);
            for path in paths {
                let (stack, sample) = stack_of(recording, path, 1.0);
                aggregator.absorb(&stack, &sample).expect("吸收");
            }
            aggregator.finish().expect("有数据")
        };
        let roomy = built(None, &[&["a", "b"]]);
        let tight = built(Some(1), &[&["c", "d"]]);
        assert!(!roomy.is_degraded());
        assert!(tight.is_degraded());

        let merged = roomy.merge(tight.clone()).expect("同口径可合");
        assert_eq!(merged.key_limit(), Some(1), "取较严者");
        assert!(merged.is_degraded(), "任一侧降级则整体降级");
        assert!(merged.completeness_note().is_some());
        assert_eq!(merged.total_weight(), 2.0, "合并不得改合计");
        assert!(merged.weight_is_conserved(), "降级侧的残量也必须参与守恒");
        assert_eq!(merged.degraded_samples(), 1);
    }
}
