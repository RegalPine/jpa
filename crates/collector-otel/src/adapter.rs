//! 统一采集契约的 OTLP 接收实现（`JPA-09-003 §4.4.1` 第一条职责；计划 §Stage 8 全三条）。
//!
//! # 拉/推语义的落差在本层怎么吸收
//!
//! [`Collector`] 的五个方法是**拉**模型（`start → poll* → stop`），而 OTLP 是**推**模型
//! （客户端随时 POST）。本适配器不假装两者相同，而是把落差落在一个可判的位置上：
//!
//! ```text
//! 客户端 ──POST──▶ receiver（有界队列）──poll 时 drain──▶ 落 raw_artifact ──▶ application
//!                        │                                     │
//!                   队列满/停止中 ⇒ 503              批数上限到达 ⇒ request_stop
//! ```
//!
//! [`Collector::poll`] 因此**不是**「去问目标要数据」，而是「把已经到达并排队的批次取走
//! 并登记」。这条差别必须写清，否则 Stage 9 的 `monitor watch` 会以为 poll 会触发一次导出。
//!
//! # 三个显式结论
//!
//! 1. **`capabilities()` 返回空表、`support()` 一律 `Unknown`**：`domain::capability` 的
//!    16 项全是「目标 JVM 侧能不能做某事」，而 OTLP 接收根本不触碰目标进程——我们没有
//!    探测过，故既不是 `Supported` 也不是 `Unsupported`，只能是 `Unknown`
//!    （`SupportGrade` 的定义原文：「未探测…不得据此下任何结论」）。返回空表而不是
//!    硬凑一项，是为了让 `jpa jvm capabilities` 不会把「有个 HTTP 端口在听」读成能力。
//! 2. **一个适配器实例 = 一个监听面**（§19.1 的 receiver 是单数）：第二次 `start`
//!    用不同 `request_id` 时必须被拒成 `OverBudget`，而不是悄悄再起一个 socket——
//!    两个监听面会让「这批数据从哪来」在证据里失去答案。
//! 3. **`preflight` 不要求目标身份已校验**（`JPA-03-004 §5.5` 的二次校验在这里没有
//!    作用对象）：理由见 [`OtelCollector::preflight`] 内的注释，这是**登记过的偏差**
//!    而不是漏掉的一道闸。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jpa_collector_core::contract::{
    AdapterId, ArtifactKind, ArtifactRef, CollectionHandle, CollectionMetadata, CollectionRequest,
    CollectionResult, CollectionScope, Collector, DroppedCounts, PollOutcome, Preflight,
};
use jpa_collector_core::lifecycle::{LedgerDecision, SessionLedger};
use jpa_domain::capability::{CapabilityKind, SupportGrade};
use jpa_domain::diagnostic::CancelReason;
use jpa_kernel::{JpaError, QualityState, Timestamp};

use crate::artifact::{write_payload, OtelArtifact, PayloadDraft};
use crate::config::ReceiverConfig;
use crate::receiver::{BoundReceiver, Incoming, OtelHttpReceiver, ReceiverStats};

/// 本适配器的注册身份（[`AdapterId::OTEL`]，Stage 1 已入 `AdapterId::PLANNED`）。
pub const ADAPTER: AdapterId = AdapterId::OTEL;

/// 来源展示名（`SourceMetadata::display_name`，落库与报告都读它）。
pub const DISPLAY_NAME: &str = "OTLP/HTTP receiver (loopback)";

/// 监听面数量上限（第二次 `start` 的拒绝依据）。
pub const MAX_RECEIVERS: u64 = 1;

/// 一个采集会话在接收侧的状态。
struct Slot {
    handle: CollectionHandle,
    /// 已登记的批次数（== 下一次落盘的 `seq`）
    seq: u64,
    /// 已落盘载荷（`stop` 时转成 `ArtifactRef`）
    artifacts: Vec<OtelArtifact>,
    /// 是否已到终局（`stop`/`cancel` 之后）
    finished: bool,
    /// 取消原因（`cancel` 记下的那一条）
    cancel: Option<CancelReason>,
    /// 会话开始时刻（`CollectionMetadata::started_at`）
    started_at: Timestamp,
}

/// OTLP 接收适配器。
pub struct OtelCollector {
    receiver: OtelHttpReceiver,
    bound: Mutex<Option<BoundReceiver>>,
    ledger: Mutex<SessionLedger>,
    slots: Mutex<BTreeMap<String, Slot>>,
}

impl OtelCollector {
    /// 以接收器配置构造（不碰 socket）。
    #[must_use]
    pub fn new(config: ReceiverConfig) -> Self {
        Self {
            receiver: OtelHttpReceiver::new(config),
            bound: Mutex::new(None),
            ledger: Mutex::new(SessionLedger::default()),
            slots: Mutex::new(BTreeMap::new()),
        }
    }

    /// 默认配置（回环 + 端口 0，计划 §Stage 8 第 3 条）。
    #[must_use]
    pub fn loopback() -> Self {
        Self::new(ReceiverConfig::default())
    }

    /// 当前配置。
    #[must_use]
    pub fn config(&self) -> &ReceiverConfig {
        self.receiver.config()
    }

    /// 实际监听地址（未启动为 `None`）。
    #[must_use]
    pub fn endpoint(&self) -> Option<String> {
        self.bound
            .lock()
            .expect("bound 锁不重入")
            .as_ref()
            .map(BoundReceiver::endpoint)
    }

    /// 接收侧累计统计（含被拒批次，报告必须能指到数）。
    #[must_use]
    pub fn stats(&self) -> ReceiverStats {
        self.bound
            .lock()
            .expect("bound 锁不重入")
            .as_ref()
            .map_or_else(ReceiverStats::default, BoundReceiver::stats)
    }

    /// 本层的全部强制披露（配置面 + 统计面）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = self.receiver.config().disclosures();
        out.extend(self.stats().disclosures());
        out
    }

    /// 当前是否有监听面在跑。
    #[must_use]
    pub fn listening(&self) -> bool {
        self.bound.lock().expect("bound 锁不重入").is_some()
    }

    /// 某次会话已登记的原始载荷（含 §4.4 四项与告警）。
    ///
    /// `CollectionResult.artifacts` 只能给到 `ArtifactRef`（kind/path/size/sha256），
    /// 而告警、HTTP 版本、信号判定这些**登记时的依据**不在那里。不开这个口子，
    /// 这些事实就只能在内存里存在过一下而无人能问（Stage 9 的报告需要它们）。
    #[must_use]
    pub fn recorded_artifacts(&self, request_id: &str) -> Vec<OtelArtifact> {
        self.slots
            .lock()
            .expect("slots 锁不重入")
            .get(request_id)
            .map_or_else(Vec::new, |slot| slot.artifacts.clone())
    }

    /// 取走队列里已到达的批次并落盘，返回新登记的产物。
    ///
    /// `max` 是本批取走的上限（来自配置的会话批数余量）。落盘失败**不回滚队列**：
    /// 批次已经从网络上收下来了，退回去只会丢数据；故失败作为 `reason` 返回给调用方，
    /// 由 `poll` 汇成部分结果。
    fn drain_and_record(
        &self,
        slot_key: &str,
        max: usize,
    ) -> Result<(Vec<OtelArtifact>, Vec<String>), JpaError> {
        let batches = self.take_batches(max);
        let mut written = Vec::new();
        let mut reasons = Vec::new();
        if batches.is_empty() {
            return Ok((written, reasons));
        }
        let root = self.config().artifact_dir.clone();
        let mut guard = self.slots.lock().expect("slots 锁不重入");
        let Some(slot) = guard.get_mut(slot_key) else {
            // 会话已被 `stop`/`cancel`：批次已从队列取走，必须报错而不是静默不回。
            return Err(JpaError::invalid_input(format!(
                "会话 {slot_key} 已终局，取走的 {} 批不再登记（接收面应已停止）",
                batches.len()
            ))
            .with_module("jpa-collector-otel::adapter")
            .with_operation("drain_and_record"));
        };
        let session_id = slot.handle.session_id.to_string();
        for incoming in &batches {
            let seq = slot.seq;
            slot.seq += 1;
            let draft = PayloadDraft {
                root: &root,
                request_id: slot_key,
                session_id: &session_id,
                seq,
                content_type: incoming.content_type,
                body: &incoming.body,
            };
            match write_payload(&draft) {
                Ok(mut artifact) => {
                    apply_head_facts(&mut artifact, incoming);
                    // 登记时产生的说明（§4.4 四项、头部推断、空批、摘要缺位）必须随
                    // 本批一次性进结果：只留在 `OtelArtifact.notes` 里，Stage 9 的报告
                    // 就看不到「这个编码标签是谁给的」。
                    reasons.extend(artifact.disclosures());
                    // 幂等台账的产物位是**布尔闸**（`record_artifact` 第二次返回 false），
                    // 而 OTLP 一次会话必然有多批。故这里只在首批登记，后续批数由
                    // `slot.seq` 承载，不谎称台账能数到 N（入口文档 PD 登记）。
                    let registered = self
                        .ledger
                        .lock()
                        .expect("ledger 锁不重入")
                        .record_artifact(slot_key)
                        .unwrap_or(false);
                    if !registered && written.is_empty() {
                        reasons.push(format!(
                            "批次 {seq} 已落盘但台账称该请求此前已登记过产物：\
                             两次落盘的内容需人工比对（幂等闸按请求而非按批）"
                        ));
                    }
                    written.push(artifact);
                }
                Err(error) => {
                    slot.seq = slot.seq.saturating_sub(1);
                    reasons.push(format!("批次 {seq} 落盘失败：{}", error.summary()));
                }
            }
        }
        slot.artifacts.extend(written.iter().cloned());
        Ok((written, reasons))
    }

    fn take_batches(&self, max: usize) -> Vec<Incoming> {
        let guard = self.bound.lock().expect("bound 锁不重入");
        match guard.as_ref() {
            Some(bound) => bound.drain_bounded(max),
            None => Vec::new(),
        }
    }

    /// 会话批数余量（用尽即为 0，触发 [`Self::halt_intake`]）。
    fn remaining_batches(&self, seq: u64) -> usize {
        let cap = self.config().max_batches_per_session as u64;
        cap.saturating_sub(seq) as usize
    }

    /// 停止接受新批次（批数上限用尽时调用）。
    ///
    /// 这里**不 shutdown**：已收下的批次还在队列里，必须等 `poll`/`stop` 取走。
    /// `request_stop` 只让接收面对后续到达回 503，那既是 §14.2 的可重试语义，
    /// 也让「上限已到」这件事在客户端侧可见——而不是我们单方面把数据吃掉。
    fn halt_intake(&self) {
        let guard = self.bound.lock().expect("bound 锁不重入");
        if let Some(bound) = guard.as_ref() {
            bound.request_stop();
        }
    }

    /// 关掉监听面并把最终统计取回来。
    fn close_receiver(&self) -> Option<crate::receiver::ShutdownReport> {
        let taken = self.bound.lock().expect("bound 锁不重入").take();
        taken.map(BoundReceiver::shutdown)
    }

    /// 已登记产物的转交形态。
    fn artifact_refs(&self, artifacts: &[OtelArtifact]) -> Vec<ArtifactRef> {
        let root: &Path = self.config().artifact_dir.as_path();
        artifacts.iter().map(|a| a.to_artifact_ref(root)).collect()
    }

    /// 组装一次结果（披露一律进 `completeness.reasons`，见该处注释）。
    fn build_result(
        &self,
        started_at: &Timestamp,
        artifacts: &[OtelArtifact],
        mut reasons: Vec<String>,
        dropped: DroppedCounts,
        finished: bool,
    ) -> CollectionResult {
        let mut metadata =
            CollectionMetadata::new(ADAPTER, jpa_kernel::SourceKind::OtlpTrace, DISPLAY_NAME);
        metadata.started_at = started_at.clone();
        // 质量态只回答「这批数据从哪来」：本层的字节是**直接从网络读到并原样落盘**的，
        // 未经第二来源交叉验证，故只能是 `Observed`（`QualityState` 的定义原文）。
        // 丢批次**不**改变这一判定——那是 `completeness` 与 `dropped` 的职责；把两者混在
        // 一起会出现「quality 说不可得而 artifacts 里躺着三份载荷」的自相矛盾证据。
        metadata.source.quality = if artifacts.is_empty() {
            if finished {
                // 会话已到终局而一份载荷都没收到：这不是「还不知道」，是「确实没有」。
                QualityState::Unavailable
            } else {
                QualityState::Unknown
            }
        } else {
            QualityState::Observed
        };
        // 本层没有「桥进程」，故 `bridge_id` 类的字段一律留空而不是填 0。
        let mut result = CollectionResult::empty(metadata);
        result.artifacts = self.artifact_refs(artifacts);
        result.dropped = dropped;
        // 完整性只由「有没有丢」决定；披露文字与它是两个维度，故直接附在 `reasons`
        // 上而不把一个干净运行降格成 `Partial`（`PartialResult` 的 reasons 是信息位，
        // 判定位是 `completeness` 与 `failed_units`）。
        result.completeness = if dropped.any() {
            // `failed_units` 是「哪些单元没做成」的标识（与 collector-jmx 的
            // `"bridge:shutdown"` 同形），不是披露文案：把 reasons 塞进去会让
            // Stage 9 的报告把整段说明当成一个失败单元来计数。
            jpa_kernel::PartialResult::partial(
                vec!["receiver#dropped".to_owned()],
                None,
                std::mem::take(&mut reasons),
            )
        } else {
            jpa_kernel::PartialResult::complete()
        };
        result
            .completeness
            .reasons
            .extend(self.receiver.config().disclosures());
        result.completeness.reasons.extend(reasons);
        result
    }

    /// 幂等台账对一次请求的答复（`preflight` 与 `start` 问同一个问题，答案必须同源）。
    fn decision_of(&self, request: &CollectionRequest) -> LedgerDecision {
        self.ledger.lock().expect("ledger 锁不重入").check(request)
    }

    fn slot_of(&self, handle: &CollectionHandle) -> Result<Slot, JpaError> {
        self.slots
            .lock()
            .expect("slots 锁不重入")
            .get(&handle.request_id)
            .map(|slot| Slot {
                handle: slot.handle.clone(),
                seq: slot.seq,
                artifacts: slot.artifacts.clone(),
                finished: slot.finished,
                cancel: slot.cancel,
                started_at: slot.started_at.clone(),
            })
            .ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "未知会话句柄：request_id {} 不在本适配器名下（适配器身份 {}）",
                    handle.request_id, handle.adapter
                ))
                .with_module("jpa-collector-otel::adapter")
                .with_operation("slot_of")
            })
    }
}

/// 把头部事实并进产物登记（`write_payload` 只知道字节，不知道 HTTP）。
fn apply_head_facts(artifact: &mut OtelArtifact, incoming: &Incoming) {
    artifact.received_at = incoming.received_at.clone();
    artifact.protocol.http_version = incoming.http_version.clone();
    artifact.protocol.warnings = incoming.warnings.clone();
    artifact.signal = incoming.signal;
    if !incoming.length_matches_declaration() {
        artifact.notes.push(format!(
            "声明长度 {} 而实收 {}：载荷按实收落盘",
            incoming.declared_length,
            incoming.size_bytes()
        ));
    }
    if let Some(encoding) = &incoming.content_encoding {
        artifact.notes.push(format!(
            "Content-Encoding={encoding} 未解压即落盘（本 crate 无解压依赖，\
             交 parser-otel 一侧处理）"
        ));
    }
}

impl Collector for OtelCollector {
    fn adapter(&self) -> AdapterId {
        ADAPTER
    }

    fn capabilities(&self) -> Vec<CapabilityKind> {
        // 见模块头第 1 条：本适配器不探测目标 JVM，返回空表是事实而不是缺失。
        Vec::new()
    }

    fn support(&self, _kind: CapabilityKind) -> SupportGrade {
        SupportGrade::Unknown
    }

    /// 预检：只做判定，**不 bind、不建目录**。
    ///
    /// 关于 §5.5 的目标二次校验：本适配器**不适用**该判据，理由是它没有一个可校验的
    /// 目标——OTLP 是被动接收，`request.target.pid` 在这里只是「这批 trace 与哪台 JVM
    /// 关联」的提示，校验它需要 attach/JMX，而那属于别的适配器。所以这里不用
    /// `request.preflight_ok()` 作闸门（用了就会让「不带 JVM 的纯接收」永远起不来），
    /// 但把它作为一条披露返回，避免 Stage 9 的报告把接收读成已确认的来源。
    fn preflight(&self, request: &CollectionRequest) -> Result<Preflight, JpaError> {
        self.config().validate()?;
        if request.adapter != ADAPTER {
            return Err(JpaError::invalid_input(format!(
                "请求的适配器身份是 {}，本实现只服务 {}",
                request.adapter, ADAPTER
            ))
            .with_module("jpa-collector-otel::adapter")
            .with_operation("preflight"));
        }
        match &request.scope {
            CollectionScope::Artifact(ArtifactKind::OtlpExport) => {}
            CollectionScope::Artifact(other) => {
                return Ok(Preflight::Unavailable(
                    SupportGrade::Unsupported,
                    format!(
                        "本适配器只产 OTLP 原始载荷，不产 {other:?}（产物种类决定后续解析路径，\
                         混用会让 raw_artifact 的 kind 列与真实内容不符）"
                    ),
                ));
            }
            CollectionScope::Metrics(_) => {
                return Ok(Preflight::Unavailable(
                    SupportGrade::Unsupported,
                    "OTLP 接收不产出 MetricPoint：推送进来的是 Trace 载荷，\
                     实时指标由 collector-jmx 负责（计划 §Stage 4）"
                        .to_owned(),
                ));
            }
        }
        // 磁盘水位只能问**已存在**的目录，而产物目录正常是在首批落盘时才建的
        // （`write_payload`）。不取祖先而直接把目录交给 statvfs，会出现
        // 「目录还没建 ⇒ 预检拒绝」这个假结论；但也不能干脆不探——那是把 §14.1
        // 的体积约束整段跳过。祖先在同一文件系统上，可用空间等同。
        let check = request
            .budget
            .admit_session(Some(&disk_probe_path(&self.config().artifact_dir)))?;
        if !check.granted {
            return Ok(Preflight::OverBudget {
                limit: "otel_receiver_disk".to_owned(),
                requested: request.budget.session_disk_bytes,
                available: check
                    .granted_quota
                    .disk_bytes
                    .min(request.budget.session_disk_bytes),
            });
        }
        if self.listening() && !matches!(self.decision_of(request), LedgerDecision::InFlight(_)) {
            return Ok(Preflight::OverBudget {
                limit: "otel_receivers".to_owned(),
                requested: MAX_RECEIVERS + 1,
                available: MAX_RECEIVERS,
            });
        }
        match self.decision_of(request) {
            LedgerDecision::New => Ok(Preflight::ProceedWith(
                self.config().disclosures().join("；"),
            )),
            LedgerDecision::InFlight(session_id) => Ok(Preflight::ProceedWith(format!(
                "幂等键已在会话 {session_id} 名下运行，start 将交回原句柄而不新增监听面"
            ))),
            LedgerDecision::Replay {
                session_id,
                artifacts,
            } => Ok(Preflight::ProceedWith(format!(
                "幂等键已完成于会话 {session_id}（已登记产物位 {artifacts}），start 交回同一句柄"
            ))),
            LedgerDecision::Conflict { session_id } => {
                // 键碰撞是调用方的请求错误（同一 `request_id` 换了内容），
                // 不是一种「预检结论」：故走 `Err` 而不是硬塞进 `Preflight` 的五个变体。
                Err(JpaError::invalid_input(format!(
                    "幂等键 {} 已被会话 {session_id} 以不同内容占用：重复提交不会启动第二个接收会话",
                    request.request_id
                ))
                .with_module("jpa-collector-otel::adapter")
                .with_operation("preflight"))
            }
        }
    }

    fn start(&self, request: &CollectionRequest) -> Result<CollectionHandle, JpaError> {
        match self.decision_of(request) {
            LedgerDecision::InFlight(session_id) | LedgerDecision::Replay { session_id, .. } => {
                let existing = self
                    .slots
                    .lock()
                    .expect("slots 锁不重入")
                    .iter()
                    .find(|(_, slot)| slot.handle.session_id == session_id)
                    .map(|(_, slot)| slot.handle.clone());
                return existing.ok_or_else(|| {
                    JpaError::internal_failure(format!(
                        "台账称会话 {session_id} 在跑，但适配器里没有它的槽位：\
                         台账与会话表出现了两份真相"
                    ))
                    .with_module("jpa-collector-otel::adapter")
                    .with_operation("start")
                });
            }
            LedgerDecision::Conflict { session_id } => {
                return Err(JpaError::invalid_input(format!(
                    "幂等键 {} 与既有会话 {session_id} 内容不符，拒绝第二次启动",
                    request.request_id
                ))
                .with_module("jpa-collector-otel::adapter")
                .with_operation("start"));
            }
            LedgerDecision::New => {}
        }
        if self.listening() {
            return Err(JpaError::resource_exhausted(format!(
                "OTLP 监听面已被一个会话占用（本层上限 {MAX_RECEIVERS}）：\
                 再起一个 socket 会让「这批数据从哪来」在证据里失去答案"
            ))
            .with_module("jpa-collector-otel::adapter")
            .with_operation("start"));
        }
        // 先提交台账再绑定：绑定失败时台账里会留一条 InFlight，
        // 那是**可查**的状态；反过来做则失败后没人知道曾有人请求过。
        self.ledger
            .lock()
            .expect("ledger 锁不重入")
            .commit(request)?;
        let bound = match self.receiver.start() {
            Ok(bound) => bound,
            Err(error) => {
                // 绑定失败必须把台账落定，否则同一个 request_id 永久占位。
                self.ledger
                    .lock()
                    .expect("ledger 锁不重入")
                    .finish(&request.request_id, request.session_id);
                return Err(error);
            }
        };
        let handle = CollectionHandle {
            session_id: request.session_id,
            request_id: request.request_id.clone(),
            adapter: ADAPTER,
            // 会话内序号即代号：接收面没有目标进程，故不用 pid 派生（那会把
            // 一个只是提示的字段当身份，违反 §5.5 的本意）。
            generation: 1,
        };
        *self.bound.lock().expect("bound 锁不重入") = Some(bound);
        self.slots.lock().expect("slots 锁不重入").insert(
            handle.request_id.clone(),
            Slot {
                handle: handle.clone(),
                seq: 0,
                artifacts: Vec::new(),
                finished: false,
                cancel: None,
                started_at: Timestamp::now(),
            },
        );
        Ok(handle)
    }

    fn poll(&self, handle: &CollectionHandle) -> Result<PollOutcome, JpaError> {
        let slot = self.slot_of(handle)?;
        if slot.finished {
            return Ok(PollOutcome::Failed {
                code: crate::signals::ISSUE_SESSION_TERMINAL.to_owned(),
                message: format!(
                    "会话已终局（取消原因 {:?}），不再产出批次",
                    slot.cancel.unwrap_or(CancelReason::Unknown)
                ),
            });
        }
        let remaining = self.remaining_batches(slot.seq);
        if remaining == 0 {
            self.halt_intake();
            return Ok(PollOutcome::Failed {
                code: crate::signals::ISSUE_BATCH_CAP_REACHED.to_owned(),
                message: format!(
                    "本会话批数已达上限 {}，接收面已停止接受新批次",
                    self.config().max_batches_per_session
                ),
            });
        }
        let (written, reasons) = self.drain_and_record(&handle.request_id, remaining)?;
        if written.is_empty() && !reasons.is_empty() {
            // 有失败理由却没拿到批次：那也是本批结果，不能让调用方以为「只是还没到」。
            let stats = self.stats();
            let fresh = self.slot_of(handle)?;
            return Ok(PollOutcome::Ready(Box::new(self.build_result(
                &fresh.started_at,
                &fresh.artifacts,
                reasons,
                dropped_of(&stats),
                false,
            ))));
        }
        if written.is_empty() {
            // 只取到「还没有批次」——与「取到了但全落盘失败」是两个结论。
            if !reasons.is_empty() {
                return Ok(PollOutcome::Failed {
                    code: crate::signals::ISSUE_ARTIFACT_WRITE_FAILED.to_owned(),
                    message: reasons.join("；"),
                });
            }
            return Ok(PollOutcome::Pending);
        }
        if self.remaining_batches(self.slot_of(handle)?.seq) == 0 {
            self.halt_intake();
        }
        let fresh = self.slot_of(handle)?;
        let stats = self.stats();
        let mut all = reasons;
        all.extend(stats.disclosures());
        Ok(PollOutcome::Ready(Box::new(self.build_result(
            &fresh.started_at,
            &fresh.artifacts,
            all,
            dropped_of(&stats),
            false,
        ))))
    }

    /// 取消：置停 + 落定台账 + 保留已落盘产物。
    ///
    /// 幂等三条都做成用例：第二次取消不报错、不新增产物、不再关一次监听面
    /// （`close_receiver` 第二次拿到 `None`，这是设计上就允许的）。
    fn cancel(&self, handle: &CollectionHandle, reason: CancelReason) -> Result<(), JpaError> {
        let slot = self.slot_of(handle)?;
        if let Some(bound) = self.bound.lock().expect("bound 锁不重入").as_ref() {
            bound.request_stop();
        }
        if slot.finished {
            return Ok(());
        }
        let mut guard = self.slots.lock().expect("slots 锁不重入");
        if let Some(slot) = guard.get_mut(&handle.request_id) {
            slot.finished = true;
            slot.cancel = Some(reason);
        }
        self.ledger
            .lock()
            .expect("ledger 锁不重入")
            .finish(&handle.request_id, handle.session_id);
        Ok(())
    }

    fn stop(&self, handle: &CollectionHandle) -> Result<CollectionResult, JpaError> {
        let started_at = self.slot_of(handle)?.started_at.clone();
        // 先把还在队列里的批次收干净：数据已经进来了，`stop` 不该把它丢掉。
        // `drain_and_record` 内部已将新产物登记进 `slot.artifacts`，此处不得再 extend
        // 一次——那是同一批落两份登记、两个同名文件的形状。
        let (_, mut reasons) = self.drain_and_record(&handle.request_id, usize::MAX)?;
        let report = self.close_receiver();
        if let Some(report) = &report {
            reasons.extend(report.disclosures());
            if report.unconsumed_batches > 0 {
                // 到这里不该再有未消费批次（上面刚 drain 过）；非零说明有并发 drain，
                // 必须披露而不是忽略。
                reasons.push(format!(
                    "关停后仍数出 {} 批未消费载荷，本结果未包含它们",
                    report.unconsumed_batches
                ));
            }
        }
        let stats = report
            .as_ref()
            .map(|report| report.stats.clone())
            .unwrap_or_else(|| self.stats());
        let mut guard = self.slots.lock().expect("slots 锁不重入");
        let slot = guard
            .get_mut(&handle.request_id)
            .ok_or_else(|| unknown_session(&handle.request_id))?;
        slot.finished = true;
        let artifacts = slot.artifacts.clone();
        drop(guard);
        self.ledger
            .lock()
            .expect("ledger 锁不重入")
            .finish(&handle.request_id, handle.session_id);
        // `DroppedCounts` 的三项语义在这里各有对应物：`events` 装接收面主动丢弃的
        // 批次数（背压/并发/速率/上限），`points` 恒 0（本层不产点），`frames` 恒 0
        // （不属桥帧路径）。把批数塞进 `points` 会让 Stage 9 的报告显示「丢了 N 个
        // 指标点」，而本层一个点都没采。
        let dropped = dropped_of(&stats);
        Ok(self.build_result(&started_at, &artifacts, reasons, dropped, true))
    }
}

/// 磁盘水位探测用的路径：取最近的**已存在**祖先（不建目录、不改权限）。
///
/// 为什么不用 `artifact_dir` 本身：预检阶段目录通常还不存在（首次落盘才建），
/// 而 `statvfs` 对不存在的路径返回错误；一个“还没建”不等于“磁盘不可用”。
#[must_use]
fn disk_probe_path(dir: &Path) -> PathBuf {
    let mut cursor = dir;
    while !cursor.exists() {
        match cursor.parent() {
            Some(parent) => cursor = parent,
            // 一路到根仍不存在（理论不可达）：交回原路径，让下层把真错误报出来。
            None => return dir.to_path_buf(),
        }
    }
    cursor.to_path_buf()
}

/// 未知会话的错误（与 [`OtelCollector::slot_of`] 同一措辞，避免两处文案分叉）。
fn unknown_session(request_id: &str) -> JpaError {
    JpaError::invalid_input(format!(
        "未知会话句柄：request_id {request_id} 不在本适配器名下"
    ))
    .with_module("jpa-collector-otel::adapter")
    .with_operation("stop")
}

/// 接收统计 → 契约丢弃计数。
fn dropped_of(stats: &ReceiverStats) -> DroppedCounts {
    DroppedCounts {
        points: 0,
        events: stats
            .dropped_backpressure
            .saturating_add(stats.over_concurrent)
            .saturating_add(stats.rate_limited)
            .saturating_add(stats.over_limit)
            .saturating_add(stats.short_bodies),
        frames: 0,
    }
}

impl Drop for OtelCollector {
    /// 析构时关掉监听面：不让一个被丢弃的适配器留下仍在监听的 socket 与线程。
    ///
    /// 这里不 panic 也不报错——`Drop` 里做不出可行动的响应；真正的失败路径是
    /// 显式的 `stop`/`cancel`，本函数只是兜住「忘了调」这一种误用。
    fn drop(&mut self) {
        let taken = self.bound.lock().expect("bound 锁不重入").take();
        if let Some(bound) = taken {
            bound.shutdown();
        }
    }
}

/// 供 Stage 9 与测试复用的落盘根目录读取口。
#[must_use]
pub fn artifact_root(config: &ReceiverConfig) -> PathBuf {
    config.artifact_dir.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signals::SignalKind;
    use jpa_collector_core::budget::OnlineBudget;
    use jpa_collector_core::contract::{AdapterId, CollectionTarget};
    use jpa_domain::ids::CollectionSessionId;

    fn config(tag: &str) -> ReceiverConfig {
        let mut cfg = ReceiverConfig::loopback(0);
        cfg.max_body_bytes = 4096;
        cfg.io_timeout = std::time::Duration::from_millis(500);
        cfg.artifact_dir =
            std::env::temp_dir().join(format!("jpa-otel-adapter-{}-{tag}", std::process::id()));
        cfg
    }

    /// 从 [`OtelCollector::endpoint`] 的 URL 里取端口（形式 `http://127.0.0.1:PORT/v1/traces`）。
    ///
    /// 不是 `rsplit(':').next()?.parse()`：最后一段冒号之后是「端口 + 路径」，
    /// 直接 parse 必败，而败在测试里会被误读成「没绑上端口」。
    fn endpoint_port(collector: &OtelCollector) -> u16 {
        let url = collector.endpoint().expect("启动后必须回读出实际端口");
        let rest = url.strip_prefix("http://").unwrap_or(&url);
        let after_colon = &rest[rest.find(':').expect("URL 必须带端口") + 1..];
        after_colon
            .split('/')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
            .expect("端口必须是数字")
    }

    fn request(adapter: AdapterId, scope: CollectionScope, id: &str) -> CollectionRequest {
        let mut req = CollectionRequest::new(
            id,
            adapter,
            CollectionTarget::unverified(0),
            scope,
            OnlineBudget::default(),
        )
        .expect("构造请求");
        req.session_id = CollectionSessionId::new();
        req
    }

    fn otlp_request(id: &str) -> CollectionRequest {
        request(
            ADAPTER,
            CollectionScope::Artifact(ArtifactKind::OtlpExport),
            id,
        )
    }

    /// 直接对本机监听面发一次 POST（不引 HTTP 客户端依赖，手写请求行）。
    fn push(port: u16, path: &str, body: &[u8]) -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/x-protobuf\r\ncontent-length: {}\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        stream.flush()?;
        let mut out = Vec::new();
        stream.read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn the_adapter_is_the_fourth_planned_identity_with_an_empty_capability_table() {
        let collector = OtelCollector::new(config("caps"));
        assert_eq!(collector.adapter(), ADAPTER);
        assert!(AdapterId::PLANNED.contains(&ADAPTER));
        // 空表 + Unknown 投影：见模块头第 1 条。
        assert!(collector.capabilities().is_empty());
        for kind in CapabilityKind::ALL {
            assert_eq!(
                collector.support(kind),
                SupportGrade::Unknown,
                "{kind:?} 没探测过就不能下结论"
            );
        }
    }

    #[test]
    fn preflight_is_side_effect_free_and_carries_the_three_forced_disclosures() {
        let collector = OtelCollector::new(config("preflight"));
        let preflight = collector
            .preflight(&otlp_request("pre-1"))
            .expect("默认配置应放行");
        assert!(preflight.is_proceeding());
        assert!(
            preflight.refusal().is_none(),
            "放行的预检不得同时给出拒绝文案"
        );
        let detail = match preflight {
            Preflight::ProceedWith(detail) => detail,
            other => panic!("预检结论应为 ProceedWith，收到 {other:?}"),
        };
        assert!(detail.contains("gRPC"), "{detail}");
        assert!(detail.contains("TLS"), "{detail}");
        assert!(detail.contains("parser-otel"), "{detail}");
        assert!(!collector.listening(), "预检不得绑定 socket");
        assert!(!collector.config().artifact_dir.exists(), "预检不得建目录");
    }

    #[test]
    fn the_disk_probe_walks_to_an_existing_ancestor_without_creating_anything() {
        // 「目录还没建」不得被读成「磁盘不可用」：预检必须仍然给出 ProceedWith。
        let collector = OtelCollector::new(config("probe-ancestor"));
        let missing = collector.config().artifact_dir.join("deeper/still-deeper");
        assert!(!missing.exists());
        let probe = disk_probe_path(&missing);
        assert!(probe.exists(), "探测路径必须存在：{probe:?}");
        assert_ne!(probe, missing, "不得拿不存在的目录去问 statvfs");
        assert!(
            std::env::temp_dir().starts_with(&probe) || probe == std::env::temp_dir(),
            "祖先必须在临时目录链上：{probe:?}"
        );
        assert!(
            !missing.exists(),
            "探测本身不得把目录建出来（否则与「预检无副作用」矛盾）"
        );
        let preflight = collector
            .preflight(&otlp_request("probe-1"))
            .expect("缺目录不得让预检报错");
        assert!(preflight.is_proceeding(), "{preflight:?}");
    }

    #[test]
    fn preflight_refuses_the_two_scopes_this_adapter_cannot_produce() {
        let collector = OtelCollector::new(config("scope"));
        let heap = collector
            .preflight(&request(
                ADAPTER,
                CollectionScope::Artifact(ArtifactKind::HeapDump),
                "pre-heap",
            ))
            .expect("可判结论");
        assert!(!heap.is_proceeding(), "HeapDump 不该由 OTLP 适配器承诺");
        let metrics = collector
            .preflight(&request(
                ADAPTER,
                CollectionScope::Metrics(Vec::new()),
                "pre-metrics",
            ))
            .expect("可判结论");
        assert!(!metrics.is_proceeding(), "OTLP 不产 MetricPoint");
        // 身份不符是请求错误而不是能力结论。
        let wrong = collector
            .preflight(&request(
                AdapterId::JMX,
                CollectionScope::Artifact(ArtifactKind::OtlpExport),
                "pre-jmx",
            ))
            .expect_err("适配器身份必须核对");
        assert!(wrong.summary().contains("jmx"), "{}", wrong.summary());
    }

    #[test]
    fn start_binds_once_and_a_second_distinct_session_is_refused_as_over_budget() {
        let collector = OtelCollector::new(config("singleton"));
        let first = collector.start(&otlp_request("solo-1")).expect("首个会话");
        assert!(collector.listening());
        assert!(collector
            .endpoint()
            .unwrap()
            .starts_with("http://127.0.0.1:"));
        let second = collector
            .start(&otlp_request("solo-2"))
            .expect_err("同一监听面不得起第二个 socket");
        assert_eq!(second.kind(), jpa_kernel::ErrorKind::ResourceExhausted);
        assert!(second.summary().contains("监听面"), "{}", second.summary());
        // 预检也必须在启动前就把这件事说清（不能等到 start 才报错）。
        let preflight = collector
            .preflight(&otlp_request("solo-3"))
            .expect("预检本身可判");
        match preflight {
            Preflight::OverBudget {
                limit,
                requested,
                available,
            } => {
                assert_eq!(limit, "otel_receivers");
                assert_eq!((requested, available), (MAX_RECEIVERS + 1, MAX_RECEIVERS));
            }
            other => panic!("第二个会话的预检应报预算不足，收到 {other:?}"),
        }
        let result = collector.stop(&first).expect("停止要拿回结果");
        assert!(result.artifacts.is_empty(), "没发数据就该零产物");
    }

    #[test]
    fn the_same_request_id_replays_the_original_handle_instead_of_a_second_receiver() {
        // JPA-05-001 §7.5：幂等键重复提交不得创建第二个会话。
        let collector = OtelCollector::new(config("replay"));
        let request = otlp_request("dup-1");
        let first = collector.start(&request).expect("首次启动");
        let again = collector.start(&request).expect("重复提交不得报错");
        assert_eq!(first, again, "重放必须交回同一句柄");
        assert_eq!(
            collector.endpoint().unwrap(),
            collector.endpoint().unwrap(),
            "重放期间监听面只有一个（endpoint 稳定）"
        );
        collector.stop(&first).expect("停止");
    }

    #[test]
    fn a_colliding_request_id_is_refused_and_keeps_the_original_session() {
        let collector = OtelCollector::new(config("conflict"));
        let original = otlp_request("collide");
        let handle = collector.start(&original).expect("首次启动");
        // 同键不同内容（换了 scope）⇒ 幂等碰撞。
        let mutated = request(
            ADAPTER,
            CollectionScope::Artifact(ArtifactKind::Unknown),
            "collide",
        );
        let error = collector
            .start(&mutated)
            .expect_err("同键不同内容必须判碰撞，不能覆盖");
        assert!(error.summary().contains("collide"), "{}", error.summary());
        // 原会话必须仍可停止并交出结果。
        assert!(collector.stop(&handle).is_ok());
    }

    #[test]
    fn a_pushed_export_becomes_an_artifact_after_poll_and_is_answered_200() {
        let collector = OtelCollector::new(config("push"));
        let handle = collector.start(&otlp_request("push-1")).expect("启动");
        let port = endpoint_port(&collector);
        let body = vec![0x0a_u8, 0x04, 0x01, 0x02, 0x03, 0x04];
        let response = push(port, "/v1/traces", &body).expect("POST 往返");
        assert!(
            String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        // poll 是「取走已到达的」，不是「触发一次导出」。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let outcome = loop {
            let outcome = collector.poll(&handle).expect("poll 不报错");
            if !matches!(outcome, PollOutcome::Pending) || std::time::Instant::now() > deadline {
                break outcome;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let result = match outcome {
            PollOutcome::Ready(result) => *result,
            other => panic!("批次必须在 poll 时到达，收到 {other:?}"),
        };
        assert_eq!(result.artifacts.len(), 1);
        let artifact = &result.artifacts[0];
        assert_eq!(artifact.kind, ArtifactKind::OtlpExport);
        assert_eq!(
            artifact.size,
            Some(jpa_kernel::DataSize::from_bytes(body.len() as u64))
        );
        let on_disk = std::fs::read(&artifact.path).expect("读回落盘");
        assert_eq!(on_disk, body, "collector 不解码：落的是原始字节");
        assert!(result.points.is_empty(), "本层不产 MetricPoint");
        assert!(!result.dropped.any(), "{:?}", result.dropped);
        assert!(result.is_complete());
        // 强制披露必须随结果走，否则 Stage 9 的报告可以把它整段省掉。
        let text = result.completeness.reasons.join("\n");
        assert!(text.contains("gRPC"), "{text}");
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
        collector.stop(&handle).expect("停止");
    }

    #[test]
    fn an_unsupported_signal_is_counted_and_never_becomes_an_artifact() {
        let collector = OtelCollector::new(config("signal"));
        let handle = collector.start(&otlp_request("signal-1")).expect("启动");
        let port = endpoint_port(&collector);
        let response = push(port, "/v1/metrics", b"1234").expect("POST");
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 501"));
        let outcome = collector.poll(&handle).expect("poll");
        assert!(
            matches!(outcome, PollOutcome::Pending),
            "Metrics 不得进队列：{outcome:?}"
        );
        let stats = collector.stats();
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.accepted, 0);
        let result = collector.stop(&handle).expect("停止");
        assert!(result.artifacts.is_empty());
        assert!(
            result
                .completeness
                .reasons
                .iter()
                .any(|line| line.contains("otlp-signal-unsupported")),
            "不支持的信号必须成行：{:?}",
            result.completeness.reasons
        );
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
    }

    #[test]
    fn a_dropped_batch_is_visible_in_the_result_not_only_in_the_stats() {
        // 队列容量 1：第二批撞满 ⇒ 503，而 `stop` 的结果里必须有这一笔丢弃。
        let mut cfg = config("backpressure");
        cfg.queue_capacity = 1;
        let collector = OtelCollector::new(cfg);
        let handle = collector.start(&otlp_request("bp-1")).expect("启动");
        let port = endpoint_port(&collector);
        let body = vec![0x0a, 0x01, 0x09, 0x09];
        let first = push(port, "/v1/traces", &body).expect("第一次 POST");
        assert!(String::from_utf8_lossy(&first).starts_with("HTTP/1.1 200"));
        let second = push(port, "/v1/traces", &body).expect("第二次 POST");
        assert!(String::from_utf8_lossy(&second).starts_with("HTTP/1.1 503"));
        // 不取走第一批，队列就一直是满的。
        let stats = collector.stats();
        assert_eq!(stats.dropped_backpressure, 1);
        let result = collector.stop(&handle).expect("停止");
        assert!(
            result.dropped.any(),
            "背压丢弃必须进结果：{:?}",
            result.dropped
        );
        assert_eq!(result.dropped.points, 0, "本层没有指标点可丢");
        assert!(!result.is_complete(), "有丢弃就不能读成完整");
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
    }

    #[test]
    fn stop_keeps_arrived_data_and_releases_the_listening_port() {
        let collector = OtelCollector::new(config("stop"));
        let handle = collector.start(&otlp_request("stop-1")).expect("启动");
        let port = endpoint_port(&collector);
        let body = vec![0x0a, 0x02, 0x7f, 0x7f];
        push(port, "/v1/traces", &body).expect("POST");
        std::thread::sleep(std::time::Duration::from_millis(80));
        let result = collector.stop(&handle).expect("停止");
        // `stop` 先 drain 再关：已到达的一批必须出现在结果里。
        assert_eq!(result.artifacts.len(), 1, "{:?}", result.artifacts);
        assert!(!collector.listening());
        assert!(collector.endpoint().is_none());
        // 端口真被放掉：同一端口可以再绑一次。
        let again = std::net::TcpListener::bind(("127.0.0.1", port));
        assert!(again.is_ok(), "停止后端口未释放：{}", again.unwrap_err());
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
    }

    #[test]
    fn cancel_is_idempotent_and_produces_no_second_artifact_set() {
        let collector = OtelCollector::new(config("cancel"));
        let handle = collector.start(&otlp_request("cancel-1")).expect("启动");
        collector
            .cancel(&handle, CancelReason::UserRequested)
            .expect("首次取消");
        collector
            .cancel(&handle, CancelReason::SecurityPolicy)
            .expect("二次取消必须幂等不报错");
        // 终局之后 poll 报终局而不是「还没到」。
        let outcome = collector.poll(&handle).expect("poll");
        assert!(outcome.is_terminal(), "{outcome:?}");
        let result = collector.stop(&handle).expect("停止仍可拿到结果");
        assert!(result.artifacts.is_empty());
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
    }

    #[test]
    fn an_unknown_handle_is_an_error_rather_than_a_pending() {
        let collector = OtelCollector::new(config("unknown"));
        let ghost = CollectionHandle {
            session_id: CollectionSessionId::new(),
            request_id: "never-started".to_owned(),
            adapter: ADAPTER,
            generation: 1,
        };
        // `poll` 与 `stop` 返回不同类型，故不能写成数组一次循环；两者都必须报错。
        let poll_error = collector
            .poll(&ghost)
            .expect_err("未知句柄的 poll 必须报错");
        assert!(
            poll_error.summary().contains("never-started"),
            "{}",
            poll_error.summary()
        );
        let stop_error = collector
            .stop(&ghost)
            .expect_err("未知句柄的 stop 必须报错");
        assert!(
            stop_error.summary().contains("never-started"),
            "{}",
            stop_error.summary()
        );
        collector
            .cancel(&ghost, CancelReason::Unknown)
            .expect_err("取消未知句柄同样报错");
    }

    #[test]
    fn a_head_warning_reaches_the_artifact_notes_not_only_the_http_response() {
        // 无 Content-Type 的一批：本层按 OTLP 默认判 protobuf，但该推断必须落在
        // 产物登记里（否则事后看文件根本不知道标签是谁给的）。
        use std::io::{Read, Write};
        let collector = OtelCollector::new(config("warn"));
        let handle = collector.start(&otlp_request("warn-1")).expect("启动");
        let port = endpoint_port(&collector);
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "POST /v1/traces HTTP/1.1\r\ncontent-length: 3\r\n\r\n"
        )
        .unwrap();
        stream.write_all(b"xyz").unwrap();
        stream.flush().unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 200"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let artifacts = loop {
            let outcome = collector.poll(&handle).expect("poll");
            if let PollOutcome::Ready(result) = outcome {
                // 推断说明必须随**登记那一次**的结果走（poll 就是登记时刻）。
                let text = result.completeness.reasons.join("\n");
                assert!(
                    text.contains("otlp-content-type-assumed")
                        || text.contains("Content-Type 缺失"),
                    "头部推断要能追到：{text}"
                );
                break result.artifacts.clone();
            }
            if std::time::Instant::now() > deadline {
                panic!("批次未到");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(artifacts.len(), 1);
        let recorded = collector.recorded_artifacts("warn-1");
        assert_eq!(recorded.len(), 1, "登记表与结果必须同源");
        assert!(
            !recorded[0].protocol.warnings.is_empty(),
            "告警必须留在产物登记里，不只是随 HTTP 响应消失：{:?}",
            recorded[0]
        );
        let result = collector.stop(&handle).expect("停止");
        // 停止不得把同一批再登一次（一个文件只能有一份登记）。
        assert_eq!(result.artifacts.len(), 1, "{:?}", result.artifacts);
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
    }

    #[test]
    fn the_batch_cap_stops_intake_instead_of_silently_dropping() {
        let mut cfg = config("batch-cap");
        cfg.max_batches_per_session = 1;
        let collector = OtelCollector::new(cfg);
        let handle = collector.start(&otlp_request("cap-1")).expect("启动");
        let port = endpoint_port(&collector);
        let body = vec![0x0a, 0x01, 0x05, 0x05];
        push(port, "/v1/traces", &body).expect("第一批");
        let outcome = collector.poll(&handle).expect("poll");
        assert!(matches!(outcome, PollOutcome::Ready(_)), "{outcome:?}");
        // 上限已到 ⇒ 接收面已置停，第二批拿到的是可重试的显式拒绝。
        let second =
            String::from_utf8_lossy(&push(port, "/v1/traces", &body).unwrap()).into_owned();
        assert!(
            second.starts_with("HTTP/1.1 503"),
            "上限后必须显式拒绝而不是静默吃下：{second}"
        );
        let result = collector.stop(&handle).expect("停止");
        assert_eq!(result.artifacts.len(), 1, "只有第一批落盘");
        std::fs::remove_dir_all(collector.config().artifact_dir.clone()).ok();
    }

    #[test]
    fn head_facts_are_merged_into_the_registration() {
        let slot = Slot {
            handle: CollectionHandle {
                session_id: CollectionSessionId::new(),
                request_id: "req-x".to_owned(),
                adapter: ADAPTER,
                generation: 1,
            },
            seq: 0,
            artifacts: Vec::new(),
            finished: false,
            cancel: None,
            started_at: Timestamp::now(),
        };
        assert_eq!(slot.seq, 0);
        let incoming = Incoming {
            signal: SignalKind::Traces,
            content_type: crate::http::ContentType::Json,
            content_encoding: Some("gzip".to_owned()),
            body: b"{}".to_vec(),
            received_at: Timestamp::now(),
            peer: "127.0.0.1:1".parse().unwrap(),
            declared_length: 99,
            warnings: vec!["告警".to_owned()],
            http_version: "HTTP/1.0".to_owned(),
            path: "/v1/traces".to_owned(),
        };
        let mut artifact = OtelArtifact {
            kind_label: OtelArtifact::KIND_LABEL,
            relative_path: PathBuf::from("req-x/otlp-s-000000.json"),
            size_bytes: 2,
            sha256: None,
            encoding_label: "otlp+json",
            signal: SignalKind::Traces,
            received_at: Timestamp::now(),
            protocol: crate::artifact::ProtocolCompat::new(
                "HTTP/1.1",
                crate::http::ContentType::Json,
                "v",
                Vec::new(),
            ),
            seq: 0,
            request_id: "req-x".to_owned(),
            session_id: "s".to_owned(),
            notes: Vec::new(),
        };
        apply_head_facts(&mut artifact, &incoming);
        assert_eq!(
            artifact.protocol.http_version, "HTTP/1.0",
            "版本串取自请求行"
        );
        assert_eq!(artifact.protocol.warnings, vec!["告警".to_owned()]);
        assert!(
            artifact
                .notes
                .iter()
                .any(|line| line.contains("声明长度 99")),
            "长度不符必须记一笔：{:?}",
            artifact.notes
        );
        assert!(
            artifact.notes.iter().any(|line| line.contains("gzip")),
            "未解压必须记一笔：{:?}",
            artifact.notes
        );
        let row = crate::artifact::RawArtifactRow::of(&artifact, None);
        assert_eq!(row.get("size_bytes"), Some("2"));
    }

    #[test]
    fn dropped_counts_map_receiver_discards_onto_the_events_slot() {
        let stats = ReceiverStats {
            dropped_backpressure: 3,
            over_concurrent: 2,
            rate_limited: 1,
            over_limit: 4,
            short_bodies: 5,
            ..ReceiverStats::default()
        };
        let dropped = dropped_of(&stats);
        assert_eq!(dropped.points, 0);
        assert_eq!(dropped.frames, 0);
        assert_eq!(dropped.events, 15, "五类丢弃都要并进来");
        assert!(dropped.any());
    }

    #[test]
    fn dropping_the_collector_releases_the_socket() {
        let collector = OtelCollector::new(config("drop"));
        collector.start(&otlp_request("drop-1")).expect("启动");
        let port = endpoint_port(&collector);
        drop(collector);
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "Drop 必须关掉监听面，否则测试之间会互相占端口"
        );
    }
}
