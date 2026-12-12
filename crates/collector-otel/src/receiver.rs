//! OTLP/HTTP 接收器的 socket 面（JPA-03-009 §14.1 十条上限的接收侧执行、§14.2 背压与
//! 响应语义、§18.1 `receiver/trace_receiver.rs`；计划 §Stage 8 第 1/3 条）。
//!
//! # 执行模型就是计划写死的那三个原语
//!
//! `std::net::TcpListener` + 独立 OS 线程 + 有界 `sync_channel`。**不用 `tokio::net`**
//! （计划 §Stage 1 的「不赌 socket2 闭包」结论）：本模块出现 `tokio::net` 就等于把
//! 「零新增外部依赖」换成「赌传递依赖恰好可用」，也让本 crate 的运行时依赖变成
//! 正确性前提而不是便利品。
//!
//! ```text
//! accept 线程 ──每连接──▶ 连接线程 ──try_send──▶ sync_channel(capacity) ──▶ 消费者（application）
//!      │                        │                                                │
//!   并发满 ⇒ 503            队列满 ⇒ 503 + 丢弃计数                        取走后落 raw_artifact
//! ```
//!
//! # 四条不可让的行为
//!
//! 1. **端口 0 起 + 实际端口回读**（计划原文）：[`BoundReceiver::port`] 读的是
//!    `listener.local_addr()` 的结果，**不是**配置里的数字——两者不等才是有用信息。
//! 2. **监听失败必须显式 `UNAVAILABLE`**：`start()` 返回 `Err` 且
//!    [`OtelHttpReceiver::status`] 落在 [`ReceiverState::Failed`] +
//!    `quality = Unavailable`。不静默、**不自动换端口重试**（换端口会让客户端配置与
//!    实际监听面分叉，那比启动失败更难查）。
//! 3. **先拒后读**：`Content-Length` 超限与 `chunked` 在**读体之前**回绝，
//!    本层永远不会为一个已判拒的请求分配体缓冲。
//! 4. **关闭是 fail-closed**：[`BoundReceiver::shutdown`] 置停 + 交出 sender 副本，
//!    之后的到达一律 503 而不是「静默收进一个没人读的队列」；未在有限等待内结束的
//!    连接线程数会作为披露项返回，不假装已经全部收干净。
//!
//! # 计数为什么用 `Mutex<struct>` 而不是原子量
//!
//! collector-core 的教训是「**帧内**度量必须 thread-local」（POC-15 的并发污染）。
//! 这里的量是「**一个接收器实例**的累计」，实例本身是每测试各建一个，
//! 因此跨线程共享的单一互斥锁既正确又能给出 `by_status` 这种映射表；
//! 用一串原子量反而要靠外部拼装，拼装规则就成了第二份真相。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jpa_kernel::{JpaError, QualityState, Timestamp};

use crate::config::{ReceiverConfig, DEFAULT_RETRY_AFTER_SECONDS};
use crate::http::{head_complete_len, parse_head, ContentType, HeadError, RequestHead, Response};
use crate::signals::{SignalCounts, SignalKind};

/// accept 轮询间隔：停位与「无新连接」共用同一个节拍，避免 `accept` 永久阻塞。
pub const ACCEPT_POLL: Duration = Duration::from_millis(5);
/// 关停时等待在途连接线程的上界附加量（在 `io_timeout` 之外）。
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// 速率窗口的长度（§14.1 第 10 条按秒计）。
pub const RATE_WINDOW: Duration = Duration::from_secs(1);

/// 一批已到达的 OTLP 载荷。
///
/// 本结构是 collector 交给 `application` 的**唯一**载体：里面只有字节与头部事实，
/// 没有任何解码结果（计划 §Stage 8「collector 不解码」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    /// 判定的信号（进入本结构的必然是 Traces，见 [`OtelHttpReceiver`] 的分派）
    pub signal: SignalKind,
    /// 声明的编码（缺失时按 OTLP 默认，且 [`Incoming::warnings`] 里有那一条）
    pub content_type: ContentType,
    /// `Content-Encoding`（原样保留，本层不解压）
    pub content_encoding: Option<String>,
    /// 请求体字节（长度已按 `content_length` 收满）
    pub body: Vec<u8>,
    /// 到达时刻（接收侧时钟，不是导出侧时钟）
    pub received_at: Timestamp,
    /// 对端地址（只可能是回环，见 `config::ReceiverConfig::binds_loopback_only`）
    pub peer: SocketAddr,
    /// 客户端声明的长度（与 `body.len()` 不等即为传输断裂，二者都保留）
    pub declared_length: u64,
    /// 解析阶段告警文案（进 `raw_artifact.notes`）
    pub warnings: Vec<String>,
    /// HTTP 版本串（§4.4「协议类型/版本信息」）
    pub http_version: String,
    /// 请求路径（已消毒）
    pub path: String,
}

impl Incoming {
    /// 体长度（实测）。
    #[must_use]
    pub fn size_bytes(&self) -> u64 {
        self.body.len() as u64
    }

    /// 声明与实收是否一致（不一致必须披露，不得只取实收）。
    #[must_use]
    pub fn length_matches_declaration(&self) -> bool {
        self.declared_length == self.size_bytes()
    }
}

/// 接收器累计统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiverStats {
    /// 已解析出请求头的请求数
    pub requests: u64,
    /// 回 200 的请求数
    pub accepted: u64,
    /// 回非 2xx 的请求数（含 501/503/429/4xx）
    pub rejected: u64,
    /// 状态码分布
    pub by_status: BTreeMap<u16, u64>,
    /// 收下并交出的体字节总数（只统计 200 的批次）
    pub bytes_in: u64,
    /// 队列满导致的丢弃批数（背压，可重试）
    pub dropped_backpressure: u64,
    /// 并发满导致的拒绝数
    pub over_concurrent: u64,
    /// 速率超限导致的拒绝数
    pub rate_limited: u64,
    /// 声明长度超上限（先拒后读）的拒绝数
    pub over_limit: u64,
    /// 被拒而未收进内存的体字节（501/503/413 分支，按**声明**体积计，不是实收体积）
    pub discarded_body_bytes: u64,
    /// 体未收满即断开的次数（声明与实收不符）
    pub short_bodies: u64,
}

impl ReceiverStats {
    /// 合计拒绝数是否与状态表自洽（自审用：报告里两个数打架是最难发现的错）。
    #[must_use]
    pub fn non_2xx_total(&self) -> u64 {
        self.by_status
            .iter()
            .filter(|(status, _)| **status >= 400)
            .map(|(_, count)| *count)
            .sum()
    }

    /// 是否有未披露的丢弃（有丢弃而统计里指不出来就是假绿）。
    #[must_use]
    pub fn has_undisclosed_loss(&self) -> bool {
        let accounted = self
            .dropped_backpressure
            .saturating_add(self.over_limit)
            .saturating_add(self.rate_limited)
            .saturating_add(self.over_concurrent)
            .saturating_add(self.short_bodies);
        self.rejected.saturating_add(self.dropped_backpressure)
            > accounted.saturating_add(self.accepted)
    }

    /// 人读三行（CLI 与报告直接打）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = vec![format!(
            "接收 {requests} 批（200 {accepted} 批 / 拒 {rejected} 批，共 {} 字节）",
            self.bytes_in,
            requests = self.requests,
            accepted = self.accepted,
            rejected = self.rejected,
        )];
        if self.dropped_backpressure > 0 {
            out.push(format!(
                "{}：队列满丢弃 {} 批（客户端已收到 503 + Retry-After）",
                crate::signals::ISSUE_BACKPRESSURE,
                self.dropped_backpressure
            ));
        }
        if self.over_concurrent > 0 {
            out.push(format!(
                "并发满拒绝 {} 次（未读体字节，共丢弃 {} 字节的声明体积）",
                self.over_concurrent, self.discarded_body_bytes
            ));
        }
        if self.rate_limited > 0 {
            out.push(format!(
                "速率超限拒绝 {} 次（429 + Retry-After）",
                self.rate_limited
            ));
        }
        if self.over_limit > 0 {
            out.push(format!(
                "{}：声明体积超上限拒绝 {} 次（先拒后读）",
                crate::signals::ISSUE_BODY_OVER_LIMIT,
                self.over_limit
            ));
        }
        if self.short_bodies > 0 {
            out.push(format!(
                "{} 次体未收满即断开（声明长度与实收不符，未落产物）",
                self.short_bodies
            ));
        }
        out
    }
}

/// 接收器自身的状态。
///
/// **这不是第二个会话状态机**：会话状态机住在 `collector-core::lifecycle`（13 态 +
/// 合法转移表 + 幂等台账），描述的是「一次采集」；本枚举描述的是「一个监听套接字」，
/// 生命周期与 `start/shutdown` 一一对应（§19.1 的 receiver 管理五个动作）。
/// 把两者混成一套会让「接收器在跑」与「某次采集在跑」变成同一个谓词，而 Stage 9 的
/// CLI `monitor watch` 需要同时回答这两件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiverState {
    /// 尚未 start
    Idle,
    /// 已绑定并在接受
    Running,
    /// 已关停
    Stopped,
    /// 绑定或运行失败，带 `UNAVAILABLE` 的理由
    Failed(String),
}

impl ReceiverState {
    /// 状态标签。
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            ReceiverState::Idle => "IDLE",
            ReceiverState::Running => "RUNNING",
            ReceiverState::Stopped => "STOPPED",
            ReceiverState::Failed(_) => "UNAVAILABLE",
        }
    }

    /// 对应的质量态（报告里的 `confidence_limit` 由此派生，不在下游重算）。
    #[must_use]
    pub const fn quality(&self) -> QualityState {
        match self {
            ReceiverState::Idle | ReceiverState::Stopped => QualityState::Unknown,
            // 已绑定并在接受：数据是直接从网络上读到的，故为 `Observed`。
            // 不能写得更强：“在听”不等于“已经收到且交叉验证过”。
            ReceiverState::Running => QualityState::Observed,
            ReceiverState::Failed(_) => QualityState::Unavailable,
        }
    }
}

/// 接收器状态快照（§19.1 `get_otel_receiver_status`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverStatus {
    /// 状态
    pub state: ReceiverState,
    /// 实际绑定地址（未启动为 `None`；端口 0 起 ⇒ 这里的端口号是回读值）
    pub bound: Option<SocketAddr>,
    /// 质量态
    pub quality: QualityState,
    /// 信号计数（含 Unsupported 的两类）
    pub signals: SignalCounts,
    /// 累计统计
    pub stats: ReceiverStats,
    /// 强制披露：交解析层的四条上限 + gRPC + TLS
    pub notes: Vec<String>,
}

/// 共享的运行期状态（accept 线程、连接线程、消费者都持 `Arc`）。
#[derive(Debug)]
struct Shared {
    bound: SocketAddr,
    config: ReceiverConfig,
    stats: Mutex<ReceiverStats>,
    signals: Mutex<SignalCounts>,
    /// 关停标志（`Arc` 而非裸值）：accept 线程与每条连接线程都要能在不复制
    /// `Shared` 的前提下读到同一个旗标，故这里必须是可克隆的句柄。
    stop: Arc<AtomicBool>,
    /// 暂停接受标志：置位后**继续接受连接但一律回 503**，accept 循环不退出。
    ///
    /// 为什么不是一个 `stop` 就足够：会话批数上限用尽时，「不再接受新数据」与
    /// 「把监听面关掉」是两件事。关掉会让后续 POST 拿到 `ECONNREFUSED`，客户端
    /// 无法区分「端口没人听」与「这里满了请重试」，而 §14.2 要的是后者。
    pause: Arc<AtomicBool>,
    active: AtomicUsize,
    rate: Mutex<RateWindow>,
}

/// 简单秒级窗口计数（§14.1 第 10 条）。
///
/// 不做滑动窗口：滑动窗需要保留每批到达时刻，那是为「限速曲线」服务的，
/// 而本层要防的是「一个客户端把队列打满」，秒级窗口足够且状态可判。
#[derive(Debug, Default)]
struct RateWindow {
    started: Option<Instant>,
    seen: u64,
}

impl RateWindow {
    /// 记一次到达；返回是否放行。
    fn admit(&mut self, limit: u64, now: Instant) -> bool {
        let restart = match self.started {
            None => true,
            Some(started) => now.duration_since(started) >= RATE_WINDOW,
        };
        if restart {
            self.started = Some(now);
            self.seen = 0;
        }
        self.seen += 1;
        self.seen <= limit
    }
}

/// OTLP/HTTP 接收器（未绑定形态）。
#[derive(Debug, Clone)]
pub struct OtelHttpReceiver {
    config: ReceiverConfig,
    state: Arc<Mutex<ReceiverState>>,
    shared: Arc<Mutex<Option<Arc<Shared>>>>,
}

impl OtelHttpReceiver {
    /// 以配置构造（不碰 socket——[`Self::preflight`] 因此可以零副作用地询问）。
    #[must_use]
    pub fn new(config: ReceiverConfig) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(ReceiverState::Idle)),
            shared: Arc::new(Mutex::new(None)),
        }
    }

    /// 当前配置。
    #[must_use]
    pub fn config(&self) -> &ReceiverConfig {
        &self.config
    }

    /// 零副作用预检（`JPA-03-004 §4.4` 的同一手法）：只回答能不能监听。
    ///
    /// 这里**不试 bind**：试一次 bind 再关掉会把「端口可用」变成一个瞬时结论，
    /// 而调用方拿到 Proceed 之后真正 bind 时仍可能被占——那正是 §16.5 第 2 条要避免的
    /// 「可识别的权限失败被埋进启动」。故本函数只判配置面，绑定失败由 `start` 显式报。
    pub fn preflight(&self) -> Result<(), JpaError> {
        self.config.validate()
    }

    /// 绑定并启动接受循环。
    ///
    /// 失败路径三件一起发生：返回 `Err`（含 `UNAVAILABLE` 前缀）、状态落
    /// [`ReceiverState::Failed`]、`status().quality == Unavailable`。
    pub fn start(&self) -> Result<BoundReceiver, JpaError> {
        if let Err(error) = self.config.validate() {
            self.mark_failed(error.summary().to_owned());
            return Err(error);
        }
        let listener = match TcpListener::bind(self.config.listen) {
            Ok(listener) => listener,
            Err(error) => {
                let reason = format!("{error} (requested {})", self.config.listen);
                let unavailable =
                    ReceiverConfig::unavailable_error(reason.clone(), Some(error.kind()));
                self.mark_failed(unavailable.summary().to_owned());
                return Err(unavailable);
            }
        };
        // 端口回读：配置写 0 时这里是内核分配的实际端口，写具体端口时这里是校验。
        let bound = match listener.local_addr() {
            Ok(bound) => bound,
            Err(error) => {
                let unavailable =
                    ReceiverConfig::unavailable_error(format!("local_addr: {error}"), None);
                self.mark_failed(unavailable.summary().to_owned());
                return Err(unavailable);
            }
        };
        if !bound.ip().is_loopback() {
            // 理论不可达（配置已判回环），但绑定面只判一次是不够的：
            // 若 `local_addr` 回来的是非回环，说明配置与内核给的地址分叉了，必须停。
            let unavailable = ReceiverConfig::unavailable_error(
                format!("绑定结果 {bound} 不是回环"),
                Some(std::io::ErrorKind::PermissionDenied),
            );
            self.mark_failed(unavailable.summary().to_owned());
            return Err(unavailable);
        }
        let shared = Arc::new(Shared {
            bound,
            config: self.config.clone(),
            stats: Mutex::new(ReceiverStats::default()),
            signals: Mutex::new(SignalCounts::new()),
            stop: Arc::new(AtomicBool::new(false)),
            pause: Arc::new(AtomicBool::new(false)),
            active: AtomicUsize::new(0),
            rate: Mutex::new(RateWindow::default()),
        });
        *self.shared.lock().expect("shared 锁不重入") = Some(Arc::clone(&shared));
        *self.state.lock().expect("state 锁不重入") = ReceiverState::Running;

        let (sender, receiver) = std::sync::mpsc::sync_channel(self.config.queue_capacity);
        listener
            .set_nonblocking(true)
            .expect("回环监听套接字必须可置为非阻塞");
        // 生产端（`SyncSender`，可 Clone）进线程；消费端（`Receiver`，不可 Clone）
        // 只有一份，留在本结构里给消费者。两者用反会直接编不过——`Receiver` 没有
        // `try_send`，而克隆生产端会让「队列是否已无人可写」变得无法判定。
        let thread_stop = Arc::clone(&shared.stop);
        let thread_shared = Arc::clone(&shared);
        let accept = std::thread::spawn(move || {
            accept_loop(listener, thread_shared, sender, thread_stop);
        });
        Ok(BoundReceiver {
            bound,
            config: self.config.clone(),
            queue: Mutex::new(receiver),
            accept: Mutex::new(Some(accept)),
            shared: Arc::clone(&self.shared),
            inner: shared,
            state: Arc::clone(&self.state),
        })
    }

    /// 当前状态快照（未启动也能问）。
    #[must_use]
    pub fn status(&self) -> ReceiverStatus {
        let state = self.state.lock().expect("state 锁不重入").clone();
        let shared = self.shared.lock().expect("shared 锁不重入").clone();
        let (bound, signals, stats) = match shared {
            Some(shared) => (
                Some(shared.bound),
                *shared.signals.lock().expect("signals 锁不重入"),
                shared.stats.lock().expect("stats 锁不重入").clone(),
            ),
            None => (None, SignalCounts::new(), ReceiverStats::default()),
        };
        ReceiverStatus {
            quality: state.quality(),
            notes: self.config.disclosures(),
            bound,
            signals,
            stats,
            state,
        }
    }

    fn mark_failed(&self, reason: String) {
        *self.state.lock().expect("state 锁不重入") = ReceiverState::Failed(reason);
    }
}

/// 已启动的接收器。
#[derive(Debug)]
pub struct BoundReceiver {
    bound: SocketAddr,
    config: ReceiverConfig,
    /// 队列消费端。发送端（`SyncSender`）的副本在 accept 线程与每条连接线程手里：
    /// 它们全部退出后 `Receiver` 才会看到 `Disconnected`，因此关停不能只靠丢 sender，
    /// 必须**把队列里没被取走的批次数出来并披露**（[`ShutdownReport::unconsumed_batches`]）。
    queue: Mutex<std::sync::mpsc::Receiver<Incoming>>,
    accept: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<Mutex<Option<Arc<Shared>>>>,
    inner: Arc<Shared>,
    state: Arc<Mutex<ReceiverState>>,
}

impl BoundReceiver {
    /// 实际绑定地址（端口回读的落点）。
    #[must_use]
    pub fn bound_addr(&self) -> SocketAddr {
        self.bound
    }

    /// 实际端口号。计划 §Stage 8 第 3 条：配置写 0 时这里是内核给的真实端口。
    #[must_use]
    pub fn port(&self) -> u16 {
        self.bound.port()
    }

    /// 标准 OTLP 端点 URL（客户端配置用，含回读端口）。
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("http://{}/v1/traces", self.bound)
    }

    /// 取一批（不等待）。
    #[must_use]
    pub fn try_recv(&self) -> Option<Incoming> {
        self.queue.lock().expect("queue 锁不重入").try_recv().ok()
    }

    /// 取一批，最多等待 `timeout`。
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Incoming, RecvBlocked> {
        self.queue
            .lock()
            .expect("queue 锁不重入")
            .recv_timeout(timeout)
            .map_err(|error| match error {
                // `Disconnected` 只可能出现在 shutdown 之后，那是「队列已空且不会有新批次」，
                // 与超时是两件事，不得并成一个变体。
                RecvTimeoutError::Disconnected => RecvBlocked::Closed,
                RecvTimeoutError::Timeout => RecvBlocked::Timeout,
            })
    }

    /// 一次最多取 `max` 批（消费者按批落盘，`max` 来自配置的批数上限）。
    #[must_use]
    pub fn drain_bounded(&self, max: usize) -> Vec<Incoming> {
        let mut out = Vec::new();
        while out.len() < max {
            let Some(incoming) = self.try_recv() else {
                break;
            };
            out.push(incoming);
        }
        out
    }

    /// 累计统计。
    #[must_use]
    pub fn stats(&self) -> ReceiverStats {
        self.inner.stats.lock().expect("stats 锁不重入").clone()
    }

    /// 信号计数。
    #[must_use]
    pub fn signals(&self) -> SignalCounts {
        *self.inner.signals.lock().expect("signals 锁不重入")
    }

    /// 是否已被要求关停（accept 循环会因此退出）。与 [`Self::paused`] 不同：
    /// 后者只停接受、不停监听。
    #[must_use]
    pub fn stopping(&self) -> bool {
        self.inner.stop.load(Ordering::SeqCst)
    }

    /// 是否已暂停接受（对后续到达回 503，但队列与监听面仍在）。
    #[must_use]
    pub fn paused(&self) -> bool {
        self.inner.pause.load(Ordering::SeqCst) || self.inner.stop.load(Ordering::SeqCst)
    }

    /// 只置「暂停接受」、不回收：让接收面对**后续到达**回 503（可重试），但不动
    /// 队列里已有的批次，也不关监听口。
    ///
    /// 与 [`Self::shutdown`] 的区别必须存在且可判：会话批数上限用尽时我们要停的是
    /// 「继续接受」，而不是「停止交付」——已收下的批次还在队列里，`poll`/`stop` 仍须取走。
    /// 若这里直接 shutdown，`unconsumed_batches` 会变成消费者自己造成的丢弃，
    /// 而客户端只能拿到 `ECONNREFUSED`。
    pub fn request_stop(&self) {
        self.inner.pause.store(true, Ordering::SeqCst);
    }

    /// 关停并回收：置停 → 等 accept 线程 → 有限等待在途连接 → 数出没被取走的批次。
    ///
    /// 两个披露项都不省：在途连接数非零意味着仍有线程可能正在写响应，
    /// 未消费的批次数非零意味着**有数据已经进了队列而没人取**——那比拒绝更危险，
    /// 报告的措辞必须是「停了但队列里还剩 N 批」而不是「已停」。
    pub fn shutdown(mut self) -> ShutdownReport {
        self.inner.stop.store(true, Ordering::SeqCst);
        let leftover = self.join_accept();
        Self::wait_until_quiescent(&self.inner);
        let active = self.inner.active.load(Ordering::SeqCst);
        let unconsumed = self.drain_bounded(usize::MAX).len();
        let stats = self.stats();
        let signals = self.signals();
        *self.state.lock().expect("state 锁不重入") = ReceiverState::Stopped;
        if let Some(shared) = self.shared.lock().expect("shared 锁不重入").as_ref() {
            // 保留一份绑定事实供事后 status() 回答「刚才听在哪个端口」。
            debug_assert_eq!(shared.bound, self.bound);
        }
        ShutdownReport {
            bound: self.bound,
            stats,
            signals,
            leftover_accept_thread: leftover,
            in_flight_connections: active,
            unconsumed_batches: unconsumed,
            queue_capacity: self.config.queue_capacity,
        }
    }

    fn join_accept(&mut self) -> bool {
        let handle = self.accept.lock().expect("accept 锁不重入").take();
        match handle {
            // accept 循环每轮最多睡 `ACCEPT_POLL`，故 join 必然在短时间内返回。
            Some(handle) => handle.join().is_err(),
            None => true,
        }
    }

    fn wait_until_quiescent(inner: &Shared) {
        let deadline = Instant::now() + inner.config.io_timeout + SHUTDOWN_GRACE;
        while inner.active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(ACCEPT_POLL);
        }
    }
}

/// 一次取批的阻塞结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvBlocked {
    /// 等待超时尚无批次
    Timeout,
    /// 队列已关闭（已 shutdown）
    Closed,
}

/// 关停结果（报告的措辞来源）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    /// 刚才监听的地址
    pub bound: SocketAddr,
    /// 最终统计
    pub stats: ReceiverStats,
    /// 最终信号计数
    pub signals: SignalCounts,
    /// accept 线程是否未能干净退出（panic 或已被取走）
    pub leftover_accept_thread: bool,
    /// 有限等待后仍在途的连接数
    pub in_flight_connections: usize,
    /// 队列容量（披露「队列里可能还有没取走的批次」时要用）
    pub queue_capacity: usize,
    /// 关停时队列里仍未被消费者取走的批次数
    pub unconsumed_batches: usize,
}

impl ShutdownReport {
    /// 关停披露行（非零在途与未干净退出都必须成行）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = vec![format!(
            "接收器已停止（原监听 {}，队列容量 {}）",
            self.bound, self.queue_capacity
        )];
        if self.in_flight_connections > 0 {
            out.push(format!(
                "停止时有 {} 条连接线程未在有限等待内退出，其响应与丢弃计数可能未计入",
                self.in_flight_connections
            ));
        }
        if self.leftover_accept_thread {
            out.push("accept 线程未干净退出（panic 或重复关停）".to_owned());
        }
        if self.unconsumed_batches > 0 {
            out.push(format!(
                "停止时队列里仍有 {} 批已接收但未消费的载荷（已从队列取出，未落产物）",
                self.unconsumed_batches
            ));
        }
        out.extend(self.signals.disclosures());
        out.extend(self.stats.disclosures());
        out
    }
}

/// accept 主循环。
fn accept_loop(
    listener: TcpListener,
    shared: Arc<Shared>,
    sender: SyncSender<Incoming>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, peer)) => {
                // **macOS/BSD 上 accepted socket 会继承监听套接字的非阻塞标志**（Linux 不会）。
                // 不在这里关掉，读头/读体的 `read` 会立即以 `WouldBlock` 返回而被当成
                // 「体不完整」，每一条导出都会吃 400。本层的超时一律用
                // `set_read_timeout`/`set_write_timeout` 表达，不用非阻塞轮询。
                if stream.set_nonblocking(false).is_err() {
                    // 连阻塞模式都恢复不了的套接字无法可靠读写：直接挂掉这条连接，
                    // 不把它计成「已接受」（没计 `note_request` 就不存在丢弃口径分歧）。
                    continue;
                }
                if shared.active.load(Ordering::SeqCst) >= shared.config.max_concurrent_requests {
                    let response = Response::over_concurrent(DEFAULT_RETRY_AFTER_SECONDS);
                    shared.note_request();
                    shared.note_reject(response.status, &response);
                    shared.stats.lock().expect("stats 锁不重入").over_concurrent += 1;
                    let _ = stream.set_nodelay(true);
                    let _ = stream.write_all(&response.to_bytes());
                    shutdown_after_reply(&mut stream);
                    continue;
                }
                shared.active.fetch_add(1, Ordering::SeqCst);
                let thread_shared = Arc::clone(&shared);
                let thread_sender = sender.clone();
                let thread_stop = Arc::clone(&stop);
                // 线程启动是这里唯一「把所有权交出去且不可逆」的动作，故先 dup 一份
                // 套接字：启动失败的分支才能在没有所有权的情况下把 503 写回去。
                let fallback = stream.try_clone().ok();
                let spawned = std::thread::Builder::new()
                    .name("jpa-otel-conn".to_owned())
                    .spawn(move || {
                        // 额度归还交给 guard：连接线程 panic 时也必须放行，否则
                        // `max_concurrent_requests` 这个硬顶会被泄漏的计数顶死，
                        // 后续每个到达都只能拿到 503。
                        //
                        // 收尾（FIN + 排空）刻意放在 guard **之外**：`active` 度量的是
                        // 「本层还在为这个请求做事」，响应写出之后的排空只是关闭礼节，
                        // 不该占着并发额度。放进来会改语义——并发 1 时顺序两次导出，
                        // 第二次会在服务端还没归还额度时到达，被并发门挡成 503
                        // （本机 Windows 首轮实测正是这样把 `drained_batches_come_out_in_arrival_order` 打红的）。
                        let mut stream = {
                            let _guard = ActiveGuard(Arc::clone(&thread_shared));
                            serve_connection(
                                stream,
                                peer,
                                thread_shared,
                                thread_sender,
                                thread_stop,
                            )
                        };
                        shutdown_after_reply(&mut stream);
                    });
                if let Err(error) = spawned {
                    // 起线程失败也不能静默：归还额度 + 回 503 并计数，
                    // 否则客户端只看到连接被吃掉。
                    shared.active.fetch_sub(1, Ordering::SeqCst);
                    let response = Response::over_concurrent(DEFAULT_RETRY_AFTER_SECONDS);
                    shared.note_request();
                    shared.note_reject(response.status, &response);
                    shared.stats.lock().expect("stats 锁不重入").over_concurrent += 1;
                    if let Some(mut fallback) = fallback {
                        let _ = fallback.write_all(&response.to_bytes());
                    }
                    eprintln!("jpa-collector-otel: 连接线程启动失败：{error}");
                }
            }
            // 非阻塞 accept 的「暂无连接」是常态，与真错误分开处理。
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(ACCEPT_POLL);
            }
            Err(error) => {
                // 监听套接字本身出错（fd 被回收等）：置停并留一行 stderr，
                // 不让接收器带着「仍在运行」的假状态继续对外承诺。
                eprintln!("jpa-collector-otel: accept 失败，接受循环退出：{error}");
                stop.store(true, Ordering::SeqCst);
                break;
            }
        }
    }
}

/// 拒答收尾的排空窗口：单次 `read` 最多等这么久。
///
/// 它的长度不是拍的：`Shutdown::Write` 之后套接字仍处于半关状态，对端**后续到达**的字节
/// 会被正常收进队列；一旦 `close`，同样的字节会换来一个 RST，而 Windows 会连带清掉对端
/// 已经收下的响应数据（实测 10053/10054，见 P9 入口文档 §23 的收尾矩阵）。所以这个窗口
/// 要覆盖的是「对端把剩下的体写完之前被调度出去」的抖动，而不是一次回环往返。
/// 代价有界：行为良好的客户端读完响应就关，排空以 `Ok(0)` 早退，真实耗时约一次往返；
/// 且并发额度在排空**之前**已经归还（见 `accept_loop` 里的 guard 放置）。唯一没有让出节拍的
/// 是 accept 循环内联的并发门拒绝——它最坏占用一个 grace（150 ms，远大于 `ACCEPT_POLL` 的
/// 5 ms），期间新连接留在 listen 队列里排队而不是被拒。没有改成「每条被拒连接起一个线程」：
/// 并发门的存在就是为了少做事，为拒绝再花一个线程等于让门本身成为负载。
const REJECT_DRAIN_GRACE: Duration = Duration::from_millis(150);
/// 排空的字节上限。**与 §14.1 的体积上限无关**，只给「对端持续灌数据」这一形状兜底：
/// 收尾不该变成一次无界读。超限后按第 1 步的语义关闭（接收队列仍有残数据 ⇒ RST）。
const REJECT_DRAIN_MAX_BYTES: usize = 1024 * 1024;

/// 写完响应后的收尾：半关写侧发 FIN → 丢弃式排空未读字节 → 交给 `Drop`。
///
/// 两步各挡一个实测失败形态，两步都不可省。判据是本机 Windows x86_64 的收尾矩阵
/// （4 轮 × 2 形状，逐格读数见 P9 入口文档 §23）：
///
/// | 收尾动作 | 体在关闭前已到 | 体在关闭后才到 |
/// | --- | --- | --- |
/// | 直接 `Drop` | 红 10054/10053 | 红 10053 |
/// | `Shutdown::Both` | 红 10053 | 红 10053 |
/// | 只 `Shutdown::Write` | 时红时绿（4 轮里 2 红） | **红 4/4** |
/// | `Shutdown::Write` + 排空 | 绿 4/4 | 绿 4/4 |
///
/// 1. **半关写侧发 FIN，不用 `Shutdown::Both`**。后者在 Winsock 里被定义为「等价于
///    `l_onoff = TRUE` 的 `closesocket`」，属强拆：刚写进去的 503/413 会随 RST 一起丢掉，
///    客户端 `read_to_end` 拿到错误码而不是状态行——模块头第 3 条「显式拒绝，不许静默
///    吃掉连接」被平台收尾语义破坏。矩阵第 2 行说明它连第 1 步都不如。
/// 2. **FIN 之后还要把未读字节排掉，并且别急着关**。触发 RST 的不只是「关闭时队列里有
///    未读数据」（第 1 列），更是「字节在关闭之后才到达」——那落在一个已关闭的套接字上，
///    对端栈回 RST，而 Windows 会连带清掉客户端**已经收下**的响应（第 2 列全红）。
///    排空把这两件事一起挡掉：半关后继续读，队列不残留、套接字也还活着。第 3 行的
///    「时红时绿」正是本机首轮 workspace 并发下 `10053` 的来源——只补第 1 步等于没修完。
///
/// 排空**不分配**：只用栈上的 8 KiB 缓冲循环读，读到的字节直接丢。所以模块头第 3 条
/// 「先拒后读」的不变量仍然成立——它约束的是「不为已判拒的请求分配体缓冲」，被拒的体积
/// 从不进内存；`discarded_body_bytes` 记的仍是**声明**体积而不是实收体积（两者在残体场景
/// 本就不同，混计会造出第二份真相）。
fn shutdown_after_reply(stream: &mut TcpStream) {
    // 顺序要紧：先发 FIN，客户端的 `read_to_end` 就能立刻拿到响应边界并收尾，
    // 反过来先排空会让客户端多等一个排空窗口。
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = drain_unread(stream);
}

/// 读干接收队列里已到的一切，返回丢弃的字节数。
///
/// 结束条件有三：对端已 FIN（`Ok(0)`）、一个读窗口内没有新数据（`TimedOut`/
/// `WouldBlock`）、连接已被重置。三者都意味着「再等也排不出东西」，不是错误。
fn drain_unread(stream: &mut TcpStream) -> usize {
    let mut chunk = [0_u8; 8192];
    let mut drained = 0_usize;
    let _ = stream.set_read_timeout(Some(REJECT_DRAIN_GRACE));
    while drained < REJECT_DRAIN_MAX_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(got) => drained += got,
            Err(ref error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    drained
}

/// 连接线程的并发额度归还闸。
///
/// 为什么不是一个普通的 `fetch_sub` 调用：`max_concurrent_requests` 是硬顶，而一次
/// 处理里的任何 panic（写失败后的 unwrap、队列异常）都会跳过后面的语句。把归还做成
/// `Drop`，泄漏计数就不可能因控制流形状而发生。
struct ActiveGuard(Arc<Shared>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Shared {
    /// 记一次完整到达的请求头（无论后续接受还是拒绝）。
    fn note_request(&self) {
        self.stats.lock().expect("stats 锁不重入").requests += 1;
    }

    /// 记一次拒绝（状态码 + 响应）。**不动 `requests`**，否则一次请求会被计两次。
    fn note_reject(&self, status: u16, response: &Response) {
        let mut stats = self.stats.lock().expect("stats 锁不重入");
        stats.rejected += 1;
        *stats.by_status.entry(status).or_insert(0) += 1;
        debug_assert_eq!(response.status, status, "状态码与响应体不一致");
    }

    fn note_discarded(&self, bytes: u64) {
        self.stats
            .lock()
            .expect("stats 锁不重入")
            .discarded_body_bytes += bytes;
    }
}

/// 处理一条连接：读头 → 判定 → 分派 → 读体 → 入队 → 写响应。
///
/// 把 `stream` 交回调用方而不是就地关闭，是为了让收尾落在 [`ActiveGuard`] 之外
/// （理由见 `accept_loop` 里的调用点）。
fn serve_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<Shared>,
    sender: SyncSender<Incoming>,
    stop: Arc<AtomicBool>,
) -> TcpStream {
    let response = serve(&mut stream, peer, &shared, &sender, &stop);
    // 写响应失败（客户端先断）不算本层错误，但计数不能因此少一笔：
    // response 已经生成，`serve` 内部就已记账。
    let _ = stream.set_nodelay(true);
    let _ = stream.write_all(&response.to_bytes());
    stream
}

fn serve(
    stream: &mut TcpStream,
    peer: SocketAddr,
    shared: &Shared,
    sender: &SyncSender<Incoming>,
    stop: &AtomicBool,
) -> Response {
    let limit = shared.config.max_header_bytes;
    let body_limit = shared.config.max_body_bytes;
    let (head, primed) = match read_head(stream, limit, shared.config.io_timeout) {
        Ok(head) => head,
        Err(error) => {
            let response = Response::rejected(&error);
            shared.note_request();
            shared.note_reject(response.status, &response);
            return response;
        }
    };
    let parsed = match parse_head(&head, limit, body_limit) {
        Ok(parsed) => parsed,
        Err(error) => {
            if matches!(error, HeadError::BodyExceedsLimit { .. }) {
                shared.stats.lock().expect("stats 锁不重入").over_limit += 1;
            }
            let response = Response::rejected(&error);
            shared.note_request();
            shared.note_reject(response.status, &response);
            // 声明体积超上限 ⇒ 不为它分配体缓冲（先拒后读）。收尾的丢弃式排空会读走
            // socket 上已到达的字节，那是为了关闭时走 FIN 而不是 RST，不改变这一条。
            if let HeadError::BodyExceedsLimit { declared, .. } = error {
                shared.note_discarded(declared);
            }
            return response;
        }
    };
    dispatch(&parsed, stream, peer, shared, sender, stop, primed)
}

/// 按信号分派并（仅对 Trace）读体入队。`primed` 是读头时一并到带的体字节。
fn dispatch(
    parsed: &RequestHead,
    stream: &mut TcpStream,
    peer: SocketAddr,
    shared: &Shared,
    sender: &SyncSender<Incoming>,
    stop: &AtomicBool,
    primed: Vec<u8>,
) -> Response {
    shared
        .signals
        .lock()
        .expect("signals 锁不重入")
        .record(parsed.signal);
    shared.note_request();

    if !parsed.signal.is_delivered() {
        // Metrics / Logs：识别得到，本轮不交付 ⇒ 501 + 计数（模块头论证）。
        // 不把体读进内存：读了也只是丢弃，而那会把 §14.1 的体积上限变成内存压力。
        shared.note_discarded(parsed.content_length);
        let response = Response::unsupported_signal(parsed.signal);
        shared.note_reject(response.status, &response);
        return response;
    }
    if stop.load(Ordering::SeqCst) || shared.paused() {
        // 关停中或已达会话批数上限：同样的 503 + 可重试，区别在谁触发的（调用方从
        // `ReceiverStats` 与自己的状态机里能分辨）。
        shared.note_discarded(parsed.content_length);
        let response = Response::backpressure(DEFAULT_RETRY_AFTER_SECONDS);
        shared
            .stats
            .lock()
            .expect("stats 锁不重入")
            .dropped_backpressure += 1;
        shared.note_reject(response.status, &response);
        return response;
    }
    if !shared.admit_rate() {
        shared.note_discarded(parsed.content_length);
        let response = Response::rate_limited(DEFAULT_RETRY_AFTER_SECONDS);
        shared.stats.lock().expect("stats 锁不重入").rate_limited += 1;
        shared.note_reject(response.status, &response);
        return response;
    }
    let body = match read_body(
        stream,
        parsed.content_length,
        shared.config.io_timeout,
        primed,
    ) {
        Ok(body) => body,
        Err(error) => {
            let response = Response::rejected(&error);
            shared.stats.lock().expect("stats 锁不重入").short_bodies += 1;
            shared.note_reject(response.status, &response);
            return response;
        }
    };
    let incoming = to_incoming(parsed, peer, body);
    let accepted_bytes = incoming.size_bytes();
    match sender.try_send(incoming) {
        Ok(()) => {
            let mut stats = shared.stats.lock().expect("stats 锁不重入");
            stats.accepted += 1;
            stats.bytes_in += accepted_bytes;
            *stats.by_status.entry(200).or_insert(0) += 1;
            Response::accepted()
        }
        Err(error) => {
            // `Full`（队列满）与 `Disconnected`（消费端已释放）都是「没收到」，
            // 都计入丢弃且可重试；但后者语义上是接收面自己的故障，必须能从 stderr
            // 看到——它只会发生在 `BoundReceiver` 已被释放的异常路径上。
            let disconnected = matches!(error, std::sync::mpsc::TrySendError::Disconnected(_));
            let discarded = match error {
                std::sync::mpsc::TrySendError::Full(incoming)
                | std::sync::mpsc::TrySendError::Disconnected(incoming) => incoming.size_bytes(),
            };
            if disconnected {
                eprintln!(
                    "jpa-collector-otel: 队列消费端已释放（BoundReceiver 被提前 drop），\
                     本批按丢弃计入统计并回可重试 503"
                );
            }
            let response = Response::backpressure(DEFAULT_RETRY_AFTER_SECONDS);
            let mut stats = shared.stats.lock().expect("stats 锁不重入");
            stats.dropped_backpressure += 1;
            stats.rejected += 1;
            stats.discarded_body_bytes += discarded;
            *stats.by_status.entry(response.status).or_insert(0) += 1;
            response
        }
    }
}

/// 把已解析的头 + 已收满的体组装成交付载体。
fn to_incoming(parsed: &RequestHead, peer: SocketAddr, body: Vec<u8>) -> Incoming {
    Incoming {
        signal: parsed.signal,
        content_type: parsed.content_type(),
        content_encoding: parsed.content_encoding.clone(),
        received_at: Timestamp::now(),
        peer,
        declared_length: parsed.content_length,
        warnings: parsed.warnings.iter().map(|w| w.note()).collect(),
        http_version: parsed.version.clone(),
        path: parsed.path.clone(),
        body,
    }
}

impl Shared {
    /// 是否应拒绝后续到达（暂停接受或已关停）。
    fn paused(&self) -> bool {
        self.pause.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst)
    }

    fn admit_rate(&self) -> bool {
        let limit = self.config.max_requests_per_second;
        let mut window = self.rate.lock().expect("rate 锁不重入");
        window.admit(limit, Instant::now())
    }
}

/// 读到头部终止；上限与超时都在这里判。返回（头部字节, **已一并读到的体字节**）。
///
/// 第二个返回值不是可选项而是必须处理的事实：TCP 不分消息边界，一次 `read`
/// 极可能把头部与体一起带回来。若只取头部而丢掉尾部，后续读体会拿到
/// 「声明 4 字节而实收 0」，而客户端已把所有字节发完——那是一个无法重试发现的假拒。
fn read_head(
    stream: &mut TcpStream,
    max_header_bytes: usize,
    io_timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>), HeadError> {
    stream
        .set_read_timeout(Some(io_timeout))
        .map_err(|_| HeadError::MalformedRequestLine)?;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        if let Some(len) = head_complete_len(&buf) {
            let primed = buf.split_off(len);
            return Ok((buf, primed));
        }
        if buf.len() >= max_header_bytes {
            return Err(HeadError::HeadersExceedLimit {
                size: buf.len(),
                limit: max_header_bytes,
            });
        }
        match stream.read(&mut chunk) {
            Ok(0) => {
                // 连上就断：一个字节都没有 ⇒ EmptyRequest；有但不完整 ⇒ 畸形。
                return Err(if buf.is_empty() {
                    HeadError::EmptyRequest
                } else {
                    HeadError::MalformedRequestLine
                });
            }
            Ok(read) => buf.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err(if buf.is_empty() {
                    HeadError::EmptyRequest
                } else {
                    HeadError::MalformedRequestLine
                })
            }
        }
    }
}

/// 读满 `declared` 字节，从头部读取时已带回来的 `primed` 接着算。
fn read_body(
    stream: &mut TcpStream,
    declared: u64,
    io_timeout: Duration,
    mut body: Vec<u8>,
) -> Result<Vec<u8>, HeadError> {
    let want = declared as usize;
    // 只预分配到实际还缺的量，且封顶 64 KiB：`declared` 已在上限处判过，
    // 但一个声明 5 MiB 只发 10 字节的客户端不该白拿 5 MiB 保留内存。
    body.reserve(want.saturating_sub(body.len()).min(64 * 1024));
    let mut chunk = [0_u8; 8192];
    let deadline = Instant::now() + io_timeout;
    while body.len() < want {
        if Instant::now() >= deadline {
            return Err(HeadError::BodyShortRead {
                declared,
                read: body.len() as u64,
            });
        }
        match stream.read(&mut chunk) {
            Ok(0) => {
                return Err(HeadError::BodyShortRead {
                    declared,
                    read: body.len() as u64,
                })
            }
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err(HeadError::BodyShortRead {
                    declared,
                    read: body.len() as u64,
                })
            }
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpStream;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        // 进程内单调序号而不是时间：`Instant` 没有 `subsec_nanos`，而拿时钟做唯一性
        // 在并行用例下会碰（同纳戳两个线程真的会发生）。
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "jpa-otel-recv-{}-{tag}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst),
        ));
        std::fs::create_dir_all(&path).expect("临时目录");
        path
    }

    fn receiver(max_body: u64, capacity: usize, concurrent: usize, rate: u64) -> OtelHttpReceiver {
        let mut config = ReceiverConfig::loopback(0);
        config.max_body_bytes = max_body;
        config.queue_capacity = capacity;
        config.max_concurrent_requests = concurrent;
        config.max_requests_per_second = rate;
        config.artifact_dir = temp_dir("start");
        config.io_timeout = Duration::from_millis(700);
        OtelHttpReceiver::new(config)
    }

    fn post(port: u16, head: &str, body: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.write_all(head.as_bytes())?;
        stream.write_all(body)?;
        stream.flush()?;
        let mut out = Vec::new();
        stream.read_to_end(&mut out)?;
        Ok(out)
    }

    /// 头部与体**分两段送、中间留延迟**的投递。
    ///
    /// 形状的意义在收尾语义：`post` 把头部与体连着写完，服务端作答时体多半已经在接收队列
    /// 里，于是只剩「关闭时队列有未读数据」这一半分量，`Shutdown::Write` 单独也能蒙对。
    /// 真实负载下客户端会被调度出去，体在服务端写完成响应之后才到达——那时它落在一个已关闭
    /// 的套接字上，对端栈回 RST，而 Windows 会连带清掉客户端**已经收下**的响应（本机实测
    /// 矩阵：该形状下只半关写侧 4/4 红，见 P9 入口文档 §23）。把延迟做成参数，是为了让
    /// 「排空缺席」变成确定红，而不是竞态绿。
    ///
    /// 返回响应字节。写体自身的失败**不**算用例前置错误——被拒的连接上对端先关是允许的
    /// 形态，要判的是「已写出的状态行能不能送达」。
    fn post_split(port: u16, head: &str, body: &[u8], delay: Duration) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("连接接收器");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("客户端读超时");
        stream.write_all(head.as_bytes()).expect("头部可写出");
        stream.flush().expect("flush 头部");
        std::thread::sleep(delay);
        let _ = stream.write_all(body);
        let mut out = Vec::new();
        stream
            .read_to_end(&mut out)
            .expect("响应必须送达（收尾未排空 ⇒ RST 连带清掉已收下的响应）");
        out
    }

    fn traces_head(length: usize) -> String {
        format!(
            "POST /v1/traces HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/x-protobuf\r\ncontent-length: {length}\r\n\r\n"
        )
    }

    #[test]
    fn port_zero_binds_and_reads_back_the_actual_port() {
        // 计划 §Stage 8 第 3 条：端口 0 起 + 实际端口回读。
        let rx = receiver(1024, 4, 2, 100);
        assert_eq!(
            rx.config().listen.port(),
            0,
            "配置里请求的必须是 0，否则本用例证不了回读"
        );
        let bound = rx.start().expect("回环端口 0 必然可绑");
        assert_ne!(bound.port(), 0, "回读端口不可能是 0");
        assert!(bound.bound_addr().ip().is_loopback());
        assert_eq!(
            bound.endpoint(),
            format!("http://{}/v1/traces", bound.bound_addr())
        );
        let expected = bound.bound_addr();
        let report = bound.shutdown();
        assert_eq!(
            report.bound, expected,
            "关停报告必须回指当初真实绑定的地址，而不是配置值"
        );
        assert_eq!(report.in_flight_connections, 0, "关停后不该有在途连接");
        assert!(!report.leftover_accept_thread);
        assert_eq!(report.unconsumed_batches, 0, "没发过请求就不该有未消费批次");
    }

    #[test]
    fn a_trace_export_is_queued_and_answered_200() {
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let payload = vec![0x0a_u8, 0x02, 0x01, 0x02];
        let response = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        assert!(
            String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        let incoming = bound
            .recv_timeout(Duration::from_secs(2))
            .expect("批次必须到队列");
        assert_eq!(incoming.signal, SignalKind::Traces);
        assert_eq!(incoming.content_type, ContentType::Protobuf);
        assert_eq!(incoming.body, payload);
        assert!(incoming.length_matches_declaration());
        assert!(incoming.warnings.is_empty());
        // `peer` 是**客户端**的临时端口，不是监听端口：两者相等才是 bug。
        // 不记 peer 就等于把「这批数据从哪个连接来的」丢掉（§17.4 的可追溯要求）。
        assert!(incoming.peer.ip().is_loopback(), "{:?}", incoming.peer);
        assert_ne!(
            incoming.peer.port(),
            bound.bound_addr().port(),
            "连接两端不可能同端口"
        );
        let stats = bound.stats();
        assert_eq!(stats.accepted, 1);
        assert_eq!(stats.bytes_in, payload.len() as u64);
        assert_eq!(stats.rejected, 0);
        let report = bound.shutdown();
        assert_eq!(report.signals.traces, 1);
        assert_eq!(report.signals.unsupported_total(), 0);
    }

    #[test]
    fn a_body_that_arrives_with_the_head_is_not_lost() {
        // 回归：TCP 不分消息边界，客户端把头部与体一次写出时，读头会一并带回体字节。
        // 丢掉那截尾部会得到「声明 6 字节而实收 0」的 400 假拒——而且客户端已发完，
        // 重试也只会拿到同一个错，是难查的数据失踪形状。
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let payload = vec![0x0a_u8, 0x04, 0x01, 0x02, 0x03, 0x04];
        let mut stream = TcpStream::connect(("127.0.0.1", bound.port())).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("客户端读超时");
        let mut wire = traces_head(payload.len()).into_bytes();
        wire.extend_from_slice(&payload);
        stream.write_all(&wire).expect("一次写出头与体");
        stream.flush().expect("flush");
        let mut out = Vec::new();
        stream.read_to_end(&mut out).expect("读到响应");
        assert!(
            String::from_utf8_lossy(&out).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&out)
        );
        let incoming = bound
            .recv_timeout(Duration::from_secs(2))
            .expect("体必须完整入队");
        assert_eq!(incoming.body, payload);
        assert_eq!(incoming.size_bytes(), payload.len() as u64);
        assert!(incoming.length_matches_declaration());
        let report = bound.shutdown();
        assert_eq!(report.stats.short_bodies, 0, "同段到达不得被判成体不完整");
        assert_eq!(report.stats.accepted, 1);
        assert_eq!(report.unconsumed_batches, 0);
    }

    #[test]
    fn request_stop_answers_503_but_keeps_the_queued_batches() {
        // 会话批数上限用尽时走这条路：后续到达拿可重试 503，而监听面不能因此消失
        // （否则客户端拿到的是 ECONNREFUSED，与「没人听」无法区分）。
        let rx = receiver(1024, 8, 2, 100);
        let bound = rx.start().unwrap();
        let payload = vec![0x0a_u8, 0x02, 0x07, 0x07];
        let first = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        assert!(
            String::from_utf8_lossy(&first).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&first)
        );
        bound.request_stop();
        assert!(bound.paused(), "暂停接受必须可问");
        assert!(!bound.stopping(), "暂停接受不等于要求关停");
        let after = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        let text = String::from_utf8_lossy(&after).into_owned();
        assert!(text.starts_with("HTTP/1.1 503"), "{text}");
        assert!(text.contains("retry-after"), "503 必须可重试：{text}");
        let queued = bound.drain_bounded(usize::MAX);
        assert_eq!(queued.len(), 1, "暂停接受不得丢掉已入队的批次");
        assert_eq!(queued[0].body, payload);
        let report = bound.shutdown();
        assert_eq!(report.unconsumed_batches, 0, "已被取走就不该再计未消费");
        assert_eq!(report.stats.dropped_backpressure, 1, "503 必须计成背压丢弃");
        assert_eq!(report.stats.accepted, 1, "只有第一批真的收到");
    }

    #[test]
    fn a_refusal_answered_before_the_body_arrives_still_reaches_the_client() {
        // 本用例钉的是**关闭语义**，不是拒绝语义。形状：客户端写完头部就被调度出去，服务端
        // 在读到头部后判定、写出 503 并收尾；晚到的体若落在已关闭的套接字上，对端会回 RST，
        // 而 Windows 连带清掉客户端已经收下的响应——`read_to_end` 拿到 10053/10054 而不是
        // 状态行，模块头第 3 条「显式拒绝，不许静默吃掉连接」就此失效。
        //
        // 判据能跑红：把 `shutdown_after_reply` 里的 `drain_unread` 摘掉，本用例在本机是
        // 确定红（同一形状的裸 socket 矩阵 4/4 红，见 P9 入口文档 §23），不是竞态绿。
        //
        // 体取 20 KiB，大于 `drain_unread` 的 8 KiB 栈缓冲：排空必须循环多次才走得完，
        // 只读一次的实现在这里仍会留下未读数据。
        let late = Duration::from_millis(60);
        assert!(
            late < REJECT_DRAIN_GRACE,
            "迟到窗口必须落在排空窗口之内，否则本用例测的是一个我们不承诺的形状"
        );
        let rx = receiver(64 * 1024, 8, 2, 1_000);
        let bound = rx.start().unwrap();
        let payload = vec![0x0a_u8; 20 * 1024];
        let head = traces_head(payload.len());
        let first = post(bound.port(), &head, &payload).unwrap();
        assert!(
            String::from_utf8_lossy(&first).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&first)
        );
        // 走已入队上限/关停这条 503：它是**连接线程**里的拒答，与并发门（accept 循环里）
        // 共用同一个收尾函数，两条路都得把响应送到对端。
        bound.request_stop();
        let response = post_split(bound.port(), &head, &payload, late);
        let text = String::from_utf8_lossy(&response).into_owned();
        assert!(text.starts_with("HTTP/1.1 503"), "{text}");
        assert!(text.contains("retry-after"), "503 必须可重试：{text}");
        let queued = bound.drain_bounded(usize::MAX);
        assert_eq!(queued.len(), 1, "被拒的那一批不得往队列里塞东西");
        assert_eq!(queued[0].body, payload);
        let report = bound.shutdown();
        assert_eq!(report.stats.accepted, 1);
        assert_eq!(report.stats.dropped_backpressure, 1);
        assert_eq!(
            report.stats.discarded_body_bytes,
            payload.len() as u64,
            "丢弃量按声明体积计，与排空实读量无关"
        );
        assert_eq!(report.unconsumed_batches, 0);
    }

    #[test]
    fn chunked_post_is_refused_without_producing_an_artifact() {
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let head = "POST /v1/traces HTTP/1.1\r\ncontent-type: application/x-protobuf\r\ntransfer-encoding: chunked\r\n\r\n";
        let response = post(bound.port(), head, b"0\r\n\r\n").unwrap();
        let text = String::from_utf8_lossy(&response).into_owned();
        assert!(text.starts_with("HTTP/1.1 400"), "{text}");
        assert!(text.contains("otlp-chunked-not-supported"), "{text}");
        assert!(bound.try_recv().is_none(), "被拒的请求不得进队列");
        let stats = bound.stats();
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.accepted, 0);
        assert_eq!(stats.dropped_backpressure, 0);
        bound.shutdown();
    }

    #[test]
    fn oversized_declared_body_is_refused_before_allocation() {
        let rx = receiver(64, 4, 2, 100);
        let bound = rx.start().unwrap();
        // 声明 1 MiB 而本层上限 64 字节：客户端不必先发体就能拿到 413，体也不会进内存。
        let response = post(bound.port(), &traces_head(1024 * 1024), b"").unwrap();
        let text = String::from_utf8_lossy(&response).into_owned();
        assert!(text.starts_with("HTTP/1.1 413"), "{text}");
        assert!(text.contains("未把体读入内存"), "{text}");
        let stats = bound.stats();
        assert_eq!(stats.over_limit, 1);
        assert_eq!(stats.discarded_body_bytes, 1024 * 1024);
        assert!(bound.try_recv().is_none());
        bound.shutdown();
    }

    #[test]
    fn metrics_endpoint_counts_as_unsupported_and_returns_501() {
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let head = "POST /v1/metrics HTTP/1.1\r\ncontent-type: application/x-protobuf\r\ncontent-length: 8\r\n\r\n";
        let response = post(bound.port(), head, b"12345678").unwrap();
        assert!(
            String::from_utf8_lossy(&response).starts_with("HTTP/1.1 501"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        let signals = bound.signals();
        assert_eq!(signals.metrics, 1);
        assert_eq!(signals.unsupported_total(), 1);
        assert_eq!(signals.traces, 0);
        assert_eq!(signals.disclosures().len(), 1);
        // 体未读：501 分支只记声明体积为丢弃量，不分配缓冲（见 dispatch 注释）。
        assert_eq!(bound.stats().discarded_body_bytes, 8);
        bound.shutdown();
    }

    #[test]
    fn queue_backpressure_answers_503_with_retry_after_and_is_counted() {
        // 队列容量 1：第一批进队列但**不取走**，第二批必须撞满。
        let rx = receiver(1024, 1, 2, 100);
        let bound = rx.start().unwrap();
        let payload = b"ab".to_vec();
        let first = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        assert!(String::from_utf8_lossy(&first).starts_with("HTTP/1.1 200"));
        let second = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        let text = String::from_utf8_lossy(&second).into_owned();
        assert!(text.starts_with("HTTP/1.1 503"), "{text}");
        assert!(text.contains("retry-after: 1"), "{text}");
        assert!(text.contains("otlp-receiver-backpressure"), "{text}");
        let stats = bound.stats();
        assert_eq!(stats.accepted, 1);
        assert_eq!(stats.dropped_backpressure, 1);
        assert_eq!(stats.bytes_in, 2);
        assert!(stats
            .disclosures()
            .iter()
            .any(|line| line.contains("队列满丢弃 1 批")));
        drop(bound.recv_timeout(Duration::from_millis(100)).unwrap());
        bound.shutdown();
    }

    #[test]
    fn concurrent_cap_answers_503_without_dropping_the_accepted_batch() {
        // 并发 1：第一条连接挂在服务端（发了头但不发体），第二条必被并发门挡下。
        let rx = receiver(1024, 8, 1, 100);
        let bound = rx.start().unwrap();
        let mut stuck = TcpStream::connect(("127.0.0.1", bound.port())).unwrap();
        stuck
            .write_all(traces_head(100).as_bytes())
            .expect("挂起的连接必须能发出头部");
        stuck.flush().unwrap();
        // 等到服务端把这条算成在途连接。
        let mut waited = Duration::from_millis(0);
        while bound.stats().requests == 0 && waited < Duration::from_secs(2) {
            std::thread::sleep(ACCEPT_POLL);
            waited += ACCEPT_POLL;
        }
        let second = post(bound.port(), &traces_head(2), b"zz");
        let text = String::from_utf8_lossy(&second.unwrap()).into_owned();
        // 并发门或读超时都可能先命中；两者都是显式拒绝，不许静默吃掉连接。
        assert!(
            text.starts_with("HTTP/1.1 503") || text.starts_with("HTTP/1.1 400"),
            "{text}"
        );
        let _ = stuck.shutdown(std::net::Shutdown::Both);
        let stats = bound.stats();
        assert!(stats.rejected >= 1, "{stats:?}");
        bound.shutdown();
    }

    #[test]
    fn rate_limit_answers_429_and_is_retryable() {
        let rx = receiver(1024, 32, 4, 1);
        let bound = rx.start().unwrap();
        let payload = b"ab".to_vec();
        let first = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        assert!(String::from_utf8_lossy(&first).starts_with("HTTP/1.1 200"));
        let second = post(bound.port(), &traces_head(payload.len()), &payload).unwrap();
        let text = String::from_utf8_lossy(&second).into_owned();
        assert!(text.starts_with("HTTP/1.1 429"), "{text}");
        assert!(text.contains("retry-after"), "{text}");
        assert_eq!(bound.stats().rate_limited, 1);
        let report = bound.shutdown();
        assert!(report.signals.disclosures().is_empty());
    }

    #[test]
    fn short_body_is_refused_and_recorded_as_a_length_mismatch() {
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        // 声明 100 字节只发 3 字节然后半关：不得当成「收到了 3 字节的合法批」。
        let mut stream = TcpStream::connect(("127.0.0.1", bound.port())).unwrap();
        stream.write_all(traces_head(100).as_bytes()).unwrap();
        stream.write_all(b"abc").unwrap();
        stream.flush().unwrap();
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("半关不得失败");
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        assert!(text.starts_with("HTTP/1.1 400"), "{text}");
        assert!(text.contains("otlp-incomplete-body"), "{text}");
        let stats = bound.stats();
        assert_eq!(stats.short_bodies, 1);
        assert_eq!(stats.accepted, 0);
        assert!(bound.try_recv().is_none());
        bound.shutdown();
    }

    #[test]
    fn a_silent_connection_is_never_counted_as_a_received_batch() {
        // 连上就关：读超时/EOF 都必须表现为拒绝，不能给一个 200 也不能零计数。
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let stream = TcpStream::connect(("127.0.0.1", bound.port())).unwrap();
        drop(stream);
        let mut waited = Duration::from_millis(0);
        while bound.stats().requests == 0 && waited < Duration::from_secs(2) {
            std::thread::sleep(ACCEPT_POLL);
            waited += ACCEPT_POLL;
        }
        assert_eq!(bound.stats().requests, 1, "{:?}", bound.stats());
        assert_eq!(bound.stats().accepted, 0);
        assert_eq!(bound.stats().rejected, 1);
        bound.shutdown();
    }

    #[test]
    fn binding_a_busy_fixed_port_reports_unavailable_and_is_not_silent() {
        // 计划原文：监听失败给 UNAVAILABLE 不静默。
        let occupier = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = occupier.local_addr().unwrap().port();
        let mut config = ReceiverConfig::loopback(port);
        config.artifact_dir = temp_dir("busy");
        let rx = OtelHttpReceiver::new(config);
        let error = rx.start().expect_err("端口被占必须失败");
        assert!(
            error.summary().starts_with("UNAVAILABLE"),
            "错误必须带规范标签：{error}"
        );
        let status = rx.status();
        assert!(
            matches!(status.state, ReceiverState::Failed(ref reason) if reason.starts_with("UNAVAILABLE")),
            "失败状态必须携带同一句理由：{:?}",
            status.state
        );
        assert_eq!(status.quality, QualityState::Unavailable);
        assert_eq!(status.bound, None, "失败时不得声称已绑定");
        assert!(status.notes.iter().any(|line| line.contains("TLS")));
        // 不自动换端口：第二次 start 仍以同样理由失败。
        assert!(rx.start().is_err());
        drop(occupier);
    }

    #[test]
    fn start_revalidates_configuration_and_never_touches_the_os_on_a_bad_bind() {
        let mut config = ReceiverConfig::loopback(0);
        config.listen = "0.0.0.0:4318".parse().unwrap();
        config.artifact_dir = temp_dir("bad");
        let rx = OtelHttpReceiver::new(config);
        assert!(rx.preflight().is_err(), "preflight 必须能独立问出这个问题");
        let error = rx.start().expect_err("非回环必须被拒");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert_eq!(rx.status().quality, QualityState::Unavailable);
    }

    #[test]
    fn preflight_creates_no_listener_and_changes_no_state() {
        let rx = receiver(1024, 4, 2, 100);
        rx.preflight().expect("默认配置合法");
        let status = rx.status();
        assert_eq!(status.state, ReceiverState::Idle);
        assert_eq!(status.bound, None);
        assert_eq!(status.stats, ReceiverStats::default());
        assert_eq!(status.quality, QualityState::Unknown);
    }

    #[test]
    fn the_port_is_released_after_shutdown_so_the_next_start_can_take_it() {
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let port = bound.port();
        let report = bound.shutdown();
        assert!(report
            .disclosures()
            .iter()
            .any(|line| line.contains("接收器已停止")));
        // 真占一次刚放掉的端口：绑得上才说明线程与 fd 都收干净了。
        let again = OtelHttpReceiver::new(ReceiverConfig {
            listen: SocketAddr::from(([127, 0, 0, 1], port)),
            artifact_dir: temp_dir("again"),
            io_timeout: Duration::from_millis(300),
            ..ReceiverConfig::loopback(0)
        })
        .start()
        .expect("关停后端口必须可复用");
        assert_eq!(again.port(), port);
        again.shutdown();
    }

    #[test]
    fn drained_batches_come_out_in_arrival_order() {
        // 只起 1 个并发 ⇒ 连接串行处理，队列顺序 == 到达顺序（消费者按序落盘的前提）。
        let rx = receiver(1024, 8, 1, 1_000);
        let bound = rx.start().unwrap();
        for tag in 0..5_u8 {
            let body = vec![tag; 4];
            let response = post(bound.port(), &traces_head(body.len()), &body).unwrap();
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"));
        }
        let batches = bound.drain_bounded(3);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].body, vec![0; 4]);
        assert_eq!(batches[2].body, vec![2; 4]);
        let rest = bound.drain_bounded(16);
        assert_eq!(rest.len(), 2);
        assert_eq!(rest[0].body, vec![3; 4]);
        bound.shutdown();
    }

    #[test]
    fn zero_length_export_is_delivered_as_an_empty_batch() {
        let rx = receiver(1024, 4, 2, 100);
        let bound = rx.start().unwrap();
        let response = post(bound.port(), &traces_head(0), b"").unwrap();
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200"));
        let incoming = bound.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(incoming.body.is_empty());
        assert!(incoming.length_matches_declaration());
        assert_eq!(bound.stats().bytes_in, 0);
        bound.shutdown();
    }

    #[test]
    fn the_two_eof_shapes_have_distinct_codes() {
        // 读头阶段的两个 EOF 形状（一个字节都没到 / 到了但不完整）必须分成两码：
        // 前者是探针误连端口，后者是客户端发了半截头部，处置方式完全不同。
        // 真 socket 形状见 `a_silent_connection_is_never_counted_as_a_received_batch`。
        assert_eq!(HeadError::EmptyRequest.status(), 400);
        assert_eq!(HeadError::MalformedRequestLine.status(), 400);
        assert_eq!(HeadError::EmptyRequest.code(), "otlp-empty-request");
        assert_eq!(
            HeadError::MalformedRequestLine.code(),
            "otlp-malformed-request-line"
        );
        assert_ne!(
            HeadError::EmptyRequest.code(),
            HeadError::MalformedRequestLine.code()
        );
        assert!(
            !HeadError::EmptyRequest.retryable(),
            "重连一个空连接不是重试策略"
        );
    }

    #[test]
    fn stats_rejection_total_is_self_consistent_with_the_status_table() {
        let stats = ReceiverStats {
            requests: 4,
            rejected: 3,
            accepted: 1,
            by_status: BTreeMap::from([(200_u16, 1_u64), (400, 2), (501, 1)]),
            ..ReceiverStats::default()
        };
        assert_eq!(stats.non_2xx_total(), 3);
        assert_eq!(stats.non_2xx_total(), stats.rejected);
    }

    #[test]
    fn receiver_state_labels_map_one_to_one_onto_quality_states() {
        assert_eq!(ReceiverState::Running.label(), "RUNNING");
        assert_eq!(ReceiverState::Idle.label(), "IDLE");
        assert_eq!(ReceiverState::Stopped.label(), "STOPPED");
        assert_eq!(ReceiverState::Failed("x".into()).label(), "UNAVAILABLE");
        assert_eq!(
            ReceiverState::Failed("x".into()).quality(),
            QualityState::Unavailable
        );
        assert_eq!(ReceiverState::Idle.quality(), QualityState::Unknown);
        assert_eq!(ReceiverState::Stopped.quality(), QualityState::Unknown);
    }

    #[test]
    fn rate_window_restarts_after_the_window_and_counts_within_it() {
        let now = Instant::now();
        let mut window = RateWindow::default();
        assert!(window.admit(2, now));
        assert!(window.admit(2, now + Duration::from_millis(200)));
        assert!(!window.admit(2, now + Duration::from_millis(400)));
        // 过了 1 s 窗口重开：否则一次突发会把之后所有请求都判成 429。
        assert!(window.admit(2, now + Duration::from_millis(1_100)));
    }
}
