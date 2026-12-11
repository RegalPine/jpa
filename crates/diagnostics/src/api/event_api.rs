//! §20.4 的事件查询 API：events / invocations / call-tree / statistics。
//!
//! # 本层只做四件事
//!
//! 1. **夹取时间窗**（§20.5「限制查询时间范围」）——按 [`MAX_WINDOW_SECS`] 收紧，
//!    并把「因为夹取而看不到」这件事说出来，而不是静默少给；
//! 2. **夹取返回量并分页**（§20.5 第 5、6 条）——[`Page`] 是全 api 目录唯一的分页件；
//! 3. **组装调用树**——只连**有证据**的边；
//! 4. **交出统计**——直接复用 [`ProbeArtifact`]，本层**不重算** §18.3 的十二项指标。
//!
//! # 为什么窗口过滤用墙上时钟而不是单调时钟
//!
//! [`EventTimestamp`] 的 `mono` 是**进程内**刻度，跨会话、跨重启都不可比；用户给的
//! 查询窗口是墙上时间。于是只有 `wall_unix_millis = Some(_)` 的事件能参与窗口判定。
//! 关键是剩下的那些事件怎么办：带窗口的查询里它们**必然不在结果里**（无法证明在窗内），
//! 但本层把它们数进 [`RecoveryDisclosure::undated`] 并打上 `UNDATED_EVENTS_EXCLUDED`，
//! 去掉窗口又能全部取回——绝不静默剔除。「查不到」与「没时刻」是两件事，
//! 后者是采集面的缺陷，必须留在结论里（§21.4 的数据完整性提示）。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use jpa_domain::method::MethodIdentity;

use crate::event::{Invocation, InvocationId, MethodEvent, MethodEventType};
use crate::probe::MethodEventKind;
use crate::result::{ProbeArtifact, TRACE_METRICS};

/// §20.4 的四个端点（逐字取原文路径）。
pub const EVENT_ENDPOINTS: [&str; 4] = [
    "/api/v1/method-traces/{taskId}/events",
    "/api/v1/method-traces/{taskId}/invocations",
    "/api/v1/method-traces/{taskId}/call-tree",
    "/api/v1/method-traces/{taskId}/statistics",
];

/// 单次查询允许跨过的最大时间窗（秒）。
///
/// 本层定数（`JPA-05-002 §20.5` 只说「限制」而未给数）：取一天是为了让「查一次
/// 全量」必须显式拆成多次，而不是一个请求把整段采集搬进内存。
pub const MAX_WINDOW_SECS: u64 = 86_400;

/// 窗口被夹取/事件没时刻时的披露标签。
pub const TIME_RANGE_DISCLOSES: [&str; 3] = [
    "WINDOW_CLAMPED",
    "UNDATED_EVENTS_EXCLUDED",
    "WINDOW_UNBOUNDED",
];

/// 分页请求（§20.5 第 6 条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// 起始下标
    pub offset: u64,
    /// 请求条数
    pub limit: u32,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: super::task_api::DEFAULT_PAGE_LIMIT,
        }
    }
}

impl Page {
    /// 构造一页。
    #[must_use]
    pub const fn new(offset: u64, limit: u32) -> Self {
        Self { offset, limit }
    }

    /// 把请求条数夹进 `(0, MAX_PAGE_LIMIT]`。
    ///
    /// `limit = 0` 不是「不给」也不是「全给」，它是**非法输入**：夹到默认值比
    /// 让一个 0 变成「无上限」安全得多（同一族纪律见 `SamplingDto::to_strategy`）。
    #[must_use]
    pub const fn clamp_limit(&self) -> u32 {
        if self.limit == 0 {
            super::task_api::DEFAULT_PAGE_LIMIT
        } else if self.limit > super::task_api::MAX_PAGE_LIMIT {
            super::task_api::MAX_PAGE_LIMIT
        } else {
            self.limit
        }
    }
}

/// 一次分页结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageResult<T> {
    /// 本页条目
    pub items: Vec<T>,
    /// 起始下标
    pub offset: u64,
    /// 实际给出的条数（可能被 `clamp_limit` 改小）
    pub limit: u32,
    /// 过滤后的总条数（分页前）
    pub total_matched: u64,
    /// 是否还有后续页
    pub has_more: bool,
    /// 下一页下标；`None` = 已到末尾（不是「未知」）
    pub next_offset: Option<u64>,
}

impl<T> PageResult<T> {
    /// 是否一条都没给（空结果不是错误，但必须可见）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// 按 `Page` 切片并回填分页事实。
///
/// 长度用 `u64` 而不是 `usize` 落进 DTO：§20.4 的响应是给外部读的，
/// 让 `usize` 出现在契约里就等于让同一个响应在 32 位平台上换语义。
fn paginate<T: Clone>(matched: &[T], page: Page) -> PageResult<T> {
    let limit = usize::try_from(page.clamp_limit()).unwrap_or(usize::MAX);
    let start = usize::try_from(page.offset).unwrap_or(usize::MAX);
    let items = if start >= matched.len() {
        Vec::new()
    } else {
        matched[start..matched.len().min(start.saturating_add(limit))].to_vec()
    };
    let end = start.saturating_add(items.len());
    let has_more = end < matched.len();
    PageResult {
        items,
        offset: page.offset,
        limit: page.clamp_limit(),
        total_matched: matched.len() as u64,
        has_more,
        next_offset: has_more.then_some(end as u64),
    }
}

/// §20.4 的查询条件。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EventQuery {
    /// 限定探针
    #[serde(default)]
    pub probe_id: Option<String>,
    /// 限定事件类别（空 = 全部已登记类别）
    #[serde(default)]
    pub types: Vec<MethodEventType>,
    /// 窗口起（墙上毫秒，含）
    #[serde(default)]
    pub from_millis: Option<i64>,
    /// 窗口止（墙上毫秒，含）
    #[serde(default)]
    pub to_millis: Option<i64>,
    /// 分页
    #[serde(default)]
    pub page: Page,
}

impl EventQuery {
    /// 只给分页的最简查询（无窗口 = 全时段，必须在披露里说明）。
    #[must_use]
    pub fn paged(offset: u64, limit: u32) -> Self {
        Self {
            page: Page::new(offset, limit),
            ..Self::default()
        }
    }

    /// 窗口跨度（秒）。任一端缺省时给 `None`——「没给起点」不等于「从 epoch 开始」。
    #[must_use]
    pub fn window_secs(&self) -> Option<u64> {
        let (Some(from), Some(to)) = (self.from_millis, self.to_millis) else {
            return None;
        };
        if to < from {
            return None;
        }
        Some(((to - from) / 1_000) as u64)
    }

    /// 是否需要把窗口夹到 [`MAX_WINDOW_SECS`]，返回夹取后的 `(from, to)`。
    ///
    /// 只夹**右端**：用户给的起点是「我要从什么时候开始看」，动它等于把请求改掉；
    /// 把终点前移则只是少给，且由 [`Self::window_clamped`] 显式承认。
    #[must_use]
    pub fn clamped_window(&self) -> Option<(i64, i64)> {
        let (from, to) = (self.from_millis?, self.to_millis?);
        if to <= from {
            return Some((from, to));
        }
        let max_millis = (MAX_WINDOW_SECS as i64).saturating_mul(1_000);
        Some((from, from.saturating_add(max_millis).min(to)))
    }

    /// 窗口是否会被夹取。
    #[must_use]
    pub fn window_clamped(&self) -> bool {
        match (self.window_secs(), self.clamped_window()) {
            (Some(secs), Some((from, to))) => (to - from) / 1_000 < secs as i64,
            _ => false,
        }
    }

    /// 是否构不成一个有界窗口（**任一端**缺省都算）。
    ///
    /// 只给 `from` 同样是越窗口：把「给了一端」读成「有界窗口」，就会让一次
    /// `to` 缺省的查询无界扫描到当前时刻而不被披露。
    #[must_use]
    pub fn is_unbounded(&self) -> bool {
        self.from_millis.is_none() || self.to_millis.is_none()
    }

    /// 把 §20.1 请求的三类事件映射成本层可查的事件类别。
    ///
    /// `ENTRY/EXIT/EXCEPTION` 对应 `METHOD_ENTER/METHOD_EXIT/METHOD_EXCEPTION`；
    /// 另外三类（DURATION / CALL / CONTEXT_LINK）是**派生**类别，不在请求词表里，
    /// 因此映射结果里不会出现它们——用派生类别去回答「用户请求了什么」就是把
    /// 采集结果当成采集意图。
    #[must_use]
    pub fn types_for(kinds: &[MethodEventKind]) -> Vec<MethodEventType> {
        kinds
            .iter()
            .filter_map(|kind| match kind {
                MethodEventKind::Entry => Some(MethodEventType::MethodEnter),
                MethodEventKind::Exit => Some(MethodEventType::MethodExit),
                MethodEventKind::Exception => Some(MethodEventType::MethodException),
                // 兜底档不参与映射：读不懂的请求项不该变成查询条件。
                MethodEventKind::Unknown => None,
            })
            .collect()
    }
}

/// 一次查询产生的缺口披露。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecoveryDisclosure {
    /// 窗口被夹取（给出的条数只是窗口内结果）
    pub window_clamped: bool,
    /// 未给窗口（全时段扫描）
    pub window_unbounded: bool,
    /// 因没有墙上时刻而**无法**参与窗口判定的事件数（`None` = 本次没做窗口过滤）
    pub undated: Option<u64>,
}

impl RecoveryDisclosure {
    /// 已触发的披露标签（按 [`TIME_RANGE_DISCLOSES`] 顺序）。
    #[must_use]
    pub fn tags(&self) -> Vec<&'static str> {
        let mut tags = Vec::new();
        if self.window_clamped {
            tags.push(TIME_RANGE_DISCLOSES[0]);
        }
        if self.undated.is_some_and(|count| count > 0) {
            tags.push(TIME_RANGE_DISCLOSES[1]);
        }
        if self.window_unbounded {
            tags.push(TIME_RANGE_DISCLOSES[2]);
        }
        tags
    }

    /// 是否存在需要向用户说明的事。
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        !self.tags().is_empty()
    }
}

/// 是否落在窗口内（含两端）。没有墙上时刻的事件返回 `None` = **判不了**。
fn in_window(event: &MethodEvent, window: Option<(i64, i64)>) -> Option<bool> {
    let (from, to) = window?;
    let wall = event.timestamp.wall_unix_millis?;
    Some(wall >= from && wall <= to)
}

/// §20.4 第 1 个端点：事件查询。
///
/// 返回「分页结果 + 披露」两件：只给结果就会让人以为「一共就这些事件」，
/// 而实际可能是窗口夹取或事件没时刻。
#[must_use]
pub fn query_events(
    events: &[MethodEvent],
    query: &EventQuery,
) -> (PageResult<MethodEvent>, RecoveryDisclosure) {
    let window = query.clamped_window();
    let mut undated = 0_u64;
    let matched: Vec<MethodEvent> = events
        .iter()
        .filter(|event| {
            query
                .probe_id
                .as_ref()
                .is_none_or(|probe| probe == event.probe_id.as_str())
        })
        .filter(|event| query.types.is_empty() || query.types.contains(&event.event_type))
        .filter(|event| match in_window(event, window) {
            Some(kept) => kept,
            None => {
                if window.is_some() {
                    undated += 1;
                }
                // 没给窗口时不做时刻判定，全部保留；给了窗口却判不了时也保留会
                // 把窗口外语料混进来，因此这条路径只在 window 为 None 时走到。
                window.is_none()
            }
        })
        .cloned()
        .collect();
    let disclosure = RecoveryDisclosure {
        window_clamped: query.window_clamped(),
        window_unbounded: query.is_unbounded(),
        undated: window.map(|_| undated),
    };
    (paginate(&matched, query.page), disclosure)
}

/// §20.4 第 2 个端点：调用记录查询。
///
/// [`Invocation`] 本身**不带** `probe_id`——§18.2 的 11 个字段里没有这一项，探针归属
/// 只存在于产生它的 [`MethodEvent`] 上。于是这里把 `events` 做成必填入参：
/// 若让调用方自选「传一个可选 id 集」，就允许了「按探针过滤却不给证据」的调用，
/// 那种请求要么吐出全部记录（over-return）、要么全丢（静默空结果），
/// 两种都不是用户问的那个答案。
#[must_use]
pub fn page_invocations(
    events: &[MethodEvent],
    invocations: &[Invocation],
    query: &EventQuery,
) -> PageResult<Invocation> {
    let matched: Vec<Invocation> = match query.probe_id.as_deref() {
        None => invocations.to_vec(),
        Some(probe) => {
            let allowed: BTreeSet<u64> = events
                .iter()
                .filter(|event| event.probe_id.as_str() == probe)
                .map(|event| event.invocation_id.0)
                .collect();
            invocations
                .iter()
                .filter(|invocation| allowed.contains(&invocation.invocation_id.0))
                .cloned()
                .collect()
        }
    };
    paginate(&matched, query.page)
}

/// 一棵调用树节点（§20.4 的 `call-tree` 响应元素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallTreeNode {
    /// 调用身份
    pub invocation_id: u64,
    /// 方法可读标识
    pub method: String,
    /// 耗时（毫秒）；`None` = 未测，**不得**渲染成 0
    pub duration_millis: Option<i64>,
    /// 是否已闭合
    pub closed: bool,
    /// 子节点（按 invocation id 升序，保证同一份输入渲染同一棵树）
    pub children: Vec<CallTreeNode>,
}

impl CallTreeNode {
    /// 含未闭合后代的节点数（树上「看不到全貌」的规模）。
    #[must_use]
    pub fn open_count(&self) -> usize {
        let mut count = usize::from(!self.closed);
        count += self
            .children
            .iter()
            .map(CallTreeNode::open_count)
            .sum::<usize>();
        count
    }

    /// 树规模。
    #[must_use]
    pub fn node_count(&self) -> usize {
        1 + self
            .children
            .iter()
            .map(CallTreeNode::node_count)
            .sum::<usize>()
    }
}

/// 一次调用树装配的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTree {
    /// 根节点（父缺失或父不在本次集合内的都算根，并在 `orphans` 里计数）
    pub roots: Vec<CallTreeNode>,
    /// 因父节点不在集合内而被迫当根处理的节点数（断链规模）
    pub orphans: usize,
    /// 被丢弃的重复 invocation id 数（同一 id 出现两次是采集缺陷，不得合并）
    pub duplicates: usize,
    /// 从任何根都到不了的记录数（父子关系成环时的断口规模）
    pub unreachable: usize,
}

impl CallTree {
    /// 全部节点数。
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.roots.iter().map(CallTreeNode::node_count).sum()
    }
}

/// §20.4 第 3 个端点：调用树。
///
/// **只连有证据的边**：一条父子关系成立的条件是子记录的 `parent_invocation_id`
/// 指向集合内真实存在的父。指不到就当根并计入 [`CallTree::orphans`]——不去按
/// 时间邻近猜一个父（猜出来的调用链会在根因分析里被当成事实）。
pub fn build_call_tree(invocations: &[Invocation]) -> CallTree {
    let mut known: std::collections::BTreeMap<u64, &Invocation> = std::collections::BTreeMap::new();
    let mut duplicates = 0_usize;
    for invocation in invocations {
        if known
            .insert(invocation.invocation_id.0, invocation)
            .is_some()
        {
            duplicates += 1;
        }
    }
    let mut children: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
    let mut roots: Vec<u64> = Vec::new();
    let mut orphans = 0_usize;
    for invocation in invocations {
        let id = invocation.invocation_id.0;
        match invocation.parent_invocation_id {
            Some(parent) if known.contains_key(&parent.0) => {
                children.entry(parent.0).or_default().push(id);
            }
            Some(_) => {
                orphans += 1;
                roots.push(id);
            }
            None => roots.push(id),
        }
    }
    // 子边与根集合都排序：同一份输入必须装配出同一棵树，否则两次查询的
    // 调用链可以左右互换，报告与用例都会因此出现无意义的抖动。
    roots.sort_unstable();
    roots.dedup();
    for list in children.values_mut() {
        list.sort_unstable();
    }
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut nodes: Vec<CallTreeNode> = roots
        .iter()
        .filter_map(|id| build_node(*id, &known, &children, &mut seen))
        .collect();
    // 环上的节点从任何根都到不了。不补下面这一段，它们会**静默消失**：树上的
    // 节点数比调用记录少，而响应里没有任何一处说明为什么。这里把它们提为根，
    // 并用 `unreachable` 记下这批记录的规模。
    let detached: Vec<u64> = known
        .keys()
        .copied()
        .filter(|id| !seen.contains(id))
        .collect();
    let unreachable = detached.len();
    for id in detached {
        if let Some(node) = build_node(id, &known, &children, &mut seen) {
            nodes.push(node);
        }
    }
    CallTree {
        roots: nodes,
        orphans,
        duplicates,
        unreachable,
    }
}

/// 自一个 id 起装配子树。
///
/// `seen` 是**防环闸门**：ENTER/EXIT 乱序、断链重放都可能造出「A 的父是 B、B 的父
/// 又是 A」这种环；没有这道闸门递归就不终止，反映到 API 面就是一次查询挂死一个
/// worker。命中已访问 id 时该子边直接消失（返回 `None`）——父节点仍在树上，缺的那
/// 一支由 [`CallTree::node_count`] 与调用记录总数对不上时暴露出来。
fn build_node(
    id: u64,
    known: &BTreeMap<u64, &Invocation>,
    children: &BTreeMap<u64, Vec<u64>>,
    seen: &mut BTreeSet<u64>,
) -> Option<CallTreeNode> {
    let invocation = *known.get(&id)?;
    if !seen.insert(id) {
        return None;
    }
    let mut child_nodes = Vec::new();
    if let Some(list) = children.get(&id) {
        for child in list {
            if let Some(node) = build_node(*child, known, children, seen) {
                child_nodes.push(node);
            }
        }
    }
    Some(CallTreeNode {
        invocation_id: id,
        method: invocation.method.label(),
        // 未测就交 `None`：§9.3 明确规定时钟不可用时不得填 0，
        // 渲染成「0 毫秒」就是把「没测到」说成「瞬时返回」。
        duration_millis: invocation.duration.as_ref().map(|measured| measured.millis),
        closed: invocation.closed,
        children: child_nodes,
    })
}

/// §20.4 第 4 个端点：统计。
///
/// 直接把 §18.3 的指标面交给既有 [`ProbeArtifact`]——本层一个指标都不重算，
/// 否则「API 返回的平均耗时」与「报告里的平均耗时」迟早分家。
#[must_use]
pub fn statistics(
    task_id: Option<jpa_kernel::TaskId>,
    invocations: &[Invocation],
    dropped_event_count: u64,
    downsampled: bool,
    sample_every_n: Option<u64>,
) -> ProbeArtifact {
    ProbeArtifact::from_invocations(
        task_id,
        invocations,
        dropped_event_count,
        downsampled,
        sample_every_n,
    )
}

/// 方法身份的可读标识（调用树与查询共用一份写法）。
trait MethodLabel {
    fn label(&self) -> String;
}

impl MethodLabel for MethodIdentity {
    fn label(&self) -> String {
        format!(
            "{}#{}{}",
            self.class_identity.internal_name,
            self.name,
            self.descriptor.clone().unwrap_or_default()
        )
    }
}

/// 调用树端点可用的指标标签（与 `result::artifact` 同源，这里只是路径自述）。
pub const STATISTICS_METRICS: [&str; TRACE_METRICS.len()] = TRACE_METRICS;

/// 供用例钉住的空树（避免「没有调用记录」与「树装配失败」共用一个输出）。
#[must_use]
pub fn empty_tree() -> CallTree {
    CallTree {
        roots: Vec::new(),
        orphans: 0,
        duplicates: 0,
        unreachable: 0,
    }
}

/// 调用身份别名（让 api 层的使用者不必 import event 模块）。
pub type EventInvocationId = InvocationId;

#[cfg(test)]
mod tests {
    use super::*;

    use crate::api::task_api::{DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};
    use crate::event::{
        ClockSource, CompletionStatus, DataQuality, EventTimestamp, MonotonicMillis, ThreadIdentity,
    };
    use crate::probe::ProbeId;
    use jpa_domain::class::ClassIdentity;
    use jpa_kernel::JvmInstanceId;

    /// 墙上时钟基准（用例里的窗口都绕它展开，不取 `now()` 才能复现）。
    const BASE: i64 = 1_700_000_000_000;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn method() -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: "createOrder".to_string(),
            descriptor: Some("()V".to_string()),
        }
    }

    /// 造一条进入事件：`wall = None` 用来造「有单调读数但没有墙上时刻」的缺陷样本。
    fn entered_with(probe: &str, id: u64, wall: Option<i64>) -> MethodEvent {
        MethodEvent::new(
            MethodEventType::MethodEnter,
            ProbeId::new(probe),
            instance(),
            method(),
            InvocationId(id),
            None,
            ThreadIdentity::platform(7, Some("worker-1".to_string())),
            EventTimestamp {
                mono: MonotonicMillis(id as i64),
                wall_unix_millis: wall,
                clock: ClockSource::Monotonic,
            },
            CompletionStatus::Pending,
            DataQuality::complete(),
        )
    }

    fn entered(probe: &str, id: u64) -> MethodEvent {
        entered_with(probe, id, Some(BASE + id as i64))
    }

    /// 父子关系直接写在记录上（`opened` 会带出 `parent_invocation_id`）。
    fn child_of(id: u64, parent: u64) -> MethodEvent {
        let mut event = entered("probe-1", id);
        event.parent_invocation_id = Some(InvocationId(parent));
        event
    }

    fn invocation_of(event: &MethodEvent) -> Invocation {
        Invocation::opened(event, 1)
    }

    fn invocation(id: u64, parent: Option<u64>) -> Invocation {
        // 父子边一律经 `child_of` 落笔：让「记录上的父」只有一种写法，
        // 否则改了一处忘一处，`build_call_tree` 的用例就会验到一条假边。
        let event = match parent {
            Some(parent) => child_of(id, parent),
            None => entered("probe-1", id),
        };
        invocation_of(&event)
    }

    fn window(from: i64, to: i64) -> EventQuery {
        EventQuery {
            from_millis: Some(from),
            to_millis: Some(to),
            ..EventQuery::default()
        }
    }

    #[test]
    fn the_four_endpoints_are_the_spec_paths_in_spec_order() {
        // §20.4 的四个端点一个不多一个不少，且都是任务作用域下的路径。
        let tails: Vec<&str> = EVENT_ENDPOINTS
            .iter()
            .map(|path| path.trim_start_matches("/api/v1/method-traces/{taskId}/"))
            .collect();
        assert_eq!(tails, ["events", "invocations", "call-tree", "statistics"]);
        assert!(EVENT_ENDPOINTS.iter().all(|path| path.contains("{taskId}")));
    }

    #[test]
    fn an_over_long_window_is_clamped_and_always_disclosed() {
        let query = window(BASE, BASE + MAX_WINDOW_SECS as i64 * 1_000 + 60_000);
        assert!(query.window_clamped(), "超上界必须判为被夹取");
        let (page, disclosure) = query_events(&[entered("probe-1", 1)], &query);
        assert_eq!(page.total_matched, 1);
        assert!(disclosure.window_clamped);
        assert!(disclosure.tags().contains(&TIME_RANGE_DISCLOSES[0]));
        assert!(disclosure.needs_attention(), "夹取了就必须可见");
    }

    #[test]
    fn a_window_inside_the_cap_is_left_alone() {
        let query = window(BASE, BASE + 60_000);
        assert!(!query.window_clamped());
        assert_eq!(query.clamped_window(), Some((BASE, BASE + 60_000)));
        let (_, disclosure) = query_events(&[], &query);
        assert!(!disclosure.needs_attention(), "没夹取就不该凭空造披露");
    }

    #[test]
    fn a_half_given_window_is_no_span_and_counts_as_unbounded() {
        let only_from = EventQuery {
            from_millis: Some(BASE),
            ..EventQuery::default()
        };
        // 「没给起点」不等于「从 epoch 开始」：跨度必须交 None，而不是一个假数。
        assert_eq!(only_from.window_secs(), None);
        assert_eq!(only_from.clamped_window(), None);
        assert!(only_from.is_unbounded(), "只给一端仍然是无界查询");
        let (_, disclosure) = query_events(&[entered("probe-1", 1)], &only_from);
        assert!(disclosure.tags().contains(&"WINDOW_UNBOUNDED"));
        assert_eq!(disclosure.undated, None, "没做窗口判定就不该报 undated");
    }

    #[test]
    fn an_event_without_a_wall_clock_is_counted_not_silently_dropped() {
        let dated = entered("probe-1", 1);
        let undated = entered_with("probe-1", 2, None);
        let (page, disclosure) = query_events(
            &[dated.clone(), undated.clone()],
            &window(BASE, BASE + 10_000),
        );
        assert_eq!(page.total_matched, 1, "有时刻的留下、判不了的不进窗口结果");
        assert_eq!(disclosure.undated, Some(1), "判不了必须被数出来");
        assert!(disclosure.tags().contains(&"UNDATED_EVENTS_EXCLUDED"));
        // 去掉窗口就能全部取回：它不是「不存在」，只是「无法定位」。
        let (all, _) = query_events(&[dated, undated], &EventQuery::default());
        assert_eq!(all.total_matched, 2);
    }

    #[test]
    fn a_requested_limit_is_always_a_real_ceiling() {
        // 0 与超限都不能读成「不限」：那是把非法输入当最大的合法输入。
        assert_eq!(Page::new(0, 0).clamp_limit(), DEFAULT_PAGE_LIMIT);
        assert_eq!(
            Page::new(0, MAX_PAGE_LIMIT + 1).clamp_limit(),
            MAX_PAGE_LIMIT
        );
        assert_eq!(Page::new(0, 50).clamp_limit(), 50);
        let events: Vec<MethodEvent> = (1..=5).map(|id| entered("probe-1", id)).collect();
        let (page, _) = query_events(&events, &EventQuery::paged(0, 0));
        assert_eq!(page.items.len(), 5, "夹到默认值后仍能看完这一小批");
        assert_eq!(page.limit, DEFAULT_PAGE_LIMIT);
    }

    #[test]
    fn walking_the_pages_returns_every_event_exactly_once() {
        let events: Vec<MethodEvent> = (1..=5).map(|id| entered("probe-1", id)).collect();
        let mut seen = Vec::new();
        let mut next = Some(Page::new(0, 2));
        let mut rounds = 0;
        while let Some(page) = next {
            let (result, _) = query_events(
                &events,
                &EventQuery {
                    page,
                    ..EventQuery::default()
                },
            );
            assert_eq!(result.total_matched, 5, "分页不能改变总量口径");
            seen.extend(result.items.iter().map(|event| event.invocation_id.0));
            next = result.next_offset.map(|offset| Page::new(offset, 2));
            rounds += 1;
            assert!(rounds <= 5, "翻页必须收敛");
        }
        assert_eq!(seen, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn an_offset_past_the_end_is_an_empty_page_not_an_error() {
        let (result, _) = query_events(&[entered("probe-1", 1)], &EventQuery::paged(99, 10));
        assert!(result.is_empty());
        assert_eq!(result.total_matched, 1);
        assert!(!result.has_more);
        assert_eq!(result.next_offset, None, "到头就是 None，不是 0 也不是未测");
    }

    #[test]
    fn the_probe_filter_on_invocations_runs_through_event_evidence() {
        let events = vec![entered("probe-1", 1), entered("probe-2", 2)];
        let invocations: Vec<Invocation> = events.iter().map(invocation_of).collect();
        let query = EventQuery {
            probe_id: Some("probe-2".to_string()),
            ..EventQuery::default()
        };
        let page = page_invocations(&events, &invocations, &query);
        assert_eq!(
            page.items.len(),
            1,
            "Invocation 没有 probe_id，只能由事件证据定归属"
        );
        assert_eq!(page.items[0].invocation_id, InvocationId(2));
        assert_eq!(
            page_invocations(&events, &invocations, &EventQuery::default())
                .items
                .len(),
            2
        );
    }

    #[test]
    fn nested_calls_are_linked_by_evidence_only() {
        let tree = build_call_tree(&[
            invocation(1, None),
            invocation(2, Some(1)),
            invocation(3, Some(2)),
        ]);
        assert_eq!((tree.orphans, tree.duplicates, tree.unreachable), (0, 0, 0));
        assert_eq!(tree.node_count(), 3);
        let root = &tree.roots[0];
        assert_eq!(root.invocation_id, 1);
        assert_eq!(root.children[0].invocation_id, 2);
        assert_eq!(root.children[0].children[0].invocation_id, 3);
        // 未闭合的调用：closed=false 且耗时 None，不得填 0。
        assert!(!root.closed);
        assert_eq!(root.duration_millis, None);
        assert_eq!(root.open_count(), 3);
    }

    #[test]
    fn a_broken_parent_link_becomes_a_root_and_an_orphan_not_a_guessed_parent() {
        let tree = build_call_tree(&[invocation(1, Some(99))]);
        assert_eq!(tree.roots.len(), 1);
        assert_eq!(tree.roots[0].invocation_id, 1);
        assert_eq!(tree.orphans, 1, "断链必须计出来，而不是按时间邻近猜一个父");
        assert_eq!(tree.unreachable, 0);
    }

    #[test]
    fn a_parent_child_cycle_terminates_and_stays_visible() {
        let tree = build_call_tree(&[invocation(1, Some(2)), invocation(2, Some(1))]);
        // 两条记录互相为父：没有任何根入口。旧写法会让它们静默消失。
        assert_eq!(tree.orphans, 0, "父都在集合内，不算断链");
        assert_eq!(tree.unreachable, 2, "环的规模必须单独交出来");
        assert_eq!(tree.node_count(), 2, "环只走一遍且一条记录不丢");
        assert_eq!(tree.roots.len(), 1);
    }

    #[test]
    fn a_repeated_invocation_id_is_counted_and_not_merged() {
        let tree = build_call_tree(&[invocation(1, None), invocation(1, None)]);
        assert_eq!(tree.duplicates, 1);
        assert_eq!(tree.roots.len(), 1, "同 id 只渲染一个节点");
    }

    #[test]
    fn the_tree_is_deterministic_for_the_same_input() {
        let forward = vec![
            invocation(1, None),
            invocation(2, Some(1)),
            invocation(3, Some(1)),
        ];
        let mut backward = forward.clone();
        backward.reverse();
        assert_eq!(build_call_tree(&forward), build_call_tree(&backward));
    }

    #[test]
    fn statistics_delegate_to_the_shared_artifact() {
        let invocations = vec![invocation(1, None)];
        let artifact = statistics(None, &invocations, 7, true, Some(4));
        assert_eq!(artifact.dropped_event_count, 7);
        assert_eq!(artifact.invocation_count, 1);
        assert!(artifact.downsampled);
        assert_eq!(artifact.sample_every_n, Some(4));
        assert!(artifact.estimated, "降采样必须标成估计值");
        assert!(artifact.lossy, "有丢弃必须可见");
        assert_eq!(STATISTICS_METRICS.len(), TRACE_METRICS.len());
    }

    #[test]
    fn request_kinds_map_only_onto_directly_observed_event_types() {
        // DURATION / CALL / CONTEXT_LINK 是派生类别，不能出现在「用户请求了什么」里。
        let mapped = EventQuery::types_for(&[
            MethodEventKind::Entry,
            MethodEventKind::Unknown,
            MethodEventKind::Exit,
        ]);
        assert_eq!(
            mapped,
            vec![MethodEventType::MethodEnter, MethodEventType::MethodExit]
        );
        assert!(EventQuery::types_for(&[MethodEventKind::Unknown]).is_empty());
    }
}
