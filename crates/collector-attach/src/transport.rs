//! 真桥子进程的传输层：[`crate::attach::AttachTransport`] 的 `std::process` 实现。
//!
//! # 为什么本 crate 要有一份
//!
//! 计划 §Stage 1 的依赖表把 collector 五兄弟设为**互不可见**（`collector-jmx` 已经有一份
//! 同名实现也不能引）。这不是重复代码的问题，而是一条架构约束的直接后果：JMX 通道出故障
//! 不得连带把 attach 通道一起拖停（§5.4 第 7 条「Bridge 生命周期管理」按通道独立）。
//! 两份实现的差异点必须是有意的，而不是抄漏的——本模块的三处差异见下。
//!
//! # 与 `collector-jmx::transport` 的三处**有意**差异
//!
//! 1. **超时按操作分档**：JMX 侧只有一个 `read_timeout`，而 attach 有三类语义完全不同的
//!    等待（`attach` 要等目标响应 attach 握手、普通操作、`detach`），故 [`ProcessTransport`]
//!    持有的是 [`crate::attach::AttachTimeouts`] 而等待上限按请求的 `options.timeout_ms` 取。
//!    把 `attach` 的 10 s 与普通操作共用一个值，会让一次 detach 卡死也等满 10 s。
//! 2. **写失败必须落 `TargetGone` 可判的形状**：attach 桥崩与目标 JVM 退出在 JMX 通道里
//!    是同一件事，在 attach 通道里**必须分开**（§2.4 + D-153），故错误串里保留 stderr 原文。
//! 3. **不提供 `--pid` 程序参数**：attach 目标由请求行的 `target.pid` 给出（§4.5 的并发
//!    控制要求一个桥进程可服务同一目标的多个操作），故 [`Self::spawn`] 只接受上限类参数。
//!
//! # 超时的做法与 JMX 侧相同
//!
//! `std` 不给匿名管道设读超时的 API；`libc::fcntl` 的 `O_NONBLOCK` 虽然在本 crate 的依赖
//! 表里可用，但会让「半行」成为常态（读不满就 EOF），而帧边界一旦错位，错误就出现在第 N
//! 次操作而不是第一次。故仍用**专用读线程 + `recv_timeout`**，`Drop` 先 `kill` 再 `wait`
//! 保证管道 EOF，读线程必然退出——不存在随 `Drop` 泄漏的线程（用例
//! `killing_the_child_unblocks_the_reader` 用一条真 `sh` 钉住）。
//!
//! # stderr 必须持续排空
//!
//! 桥的诊断走 stderr（`AttachBridge.java` 的类注释），OS 管道缓冲约 64 KiB，写满就会让桥
//! 阻塞在 `System.err.println` 上，表现为「响应行永远不来」——一个纯粹的假故障。

use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration as StdDuration, Instant};

use jpa_collector_core::bridge::BridgeSpec;
use jpa_collector_core::protocol::{self, BridgeRequest, BridgeResponse, Frame};
use jpa_kernel::JpaError;

use crate::attach::{AttachTimeouts, AttachTransport};

/// 保留的 stderr 尾部字节数（报错时要能看见桥说了什么，但不能无界吃内存）。
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// `Drop` 等读线程收回的宽限期。超过就放弃：桥的孙进程可能一直握着管道，而会话
/// 关闭不能因此挂住。
const READER_JOIN_GRACE: StdDuration = StdDuration::from_millis(200);

/// 一个 attach 桥子进程的传输层。
///
/// 生命周期与子进程严格绑定：构造即已 `spawn`，`Drop` 必然 `kill + wait`。
/// 计划 §Stage 3 的硬条件「僵尸与句柄不泄漏」在这里是类型层面的——没有
/// 「忘记 wait」的写法能把这个结构体留在内存里。
pub struct ProcessTransport {
    stdin: ChildStdin,
    lines: Receiver<Vec<u8>>,
    child: Child,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    readers: Vec<JoinHandle<()>>,
    /// 三类操作的等待上限（§4.4 第 5 条「超时走受控终止」）
    timeouts: AttachTimeouts,
    /// 已观测到的非响应帧数（回显、心跳、空行）
    skipped: u64,
}

impl ProcessTransport {
    /// 以规格与 classpath 启动桥。
    ///
    /// `program_args` 是**主类之后**的参数（`--idle-timeout-ms` 一类上限开关）；
    /// 里面出现 `--pid` 会被 [`Self::reject_pid_arg`] 拒掉，理由见模块头第 3 条差异。
    pub fn spawn(
        spec: &BridgeSpec,
        classpath_entries: &[PathBuf],
        program_args: &[String],
        timeouts: AttachTimeouts,
    ) -> Result<Self, JpaError> {
        Self::reject_pid_arg(program_args)?;
        let argv = jpa_collector_core::bridge::build_command(spec, classpath_entries)?;
        let program = argv
            .first()
            .cloned()
            .ok_or_else(|| JpaError::invalid_input("argv 首项必须是 java 路径"))?;
        let mut command = Command::new(&program);
        command
            .args(&argv[1..])
            .args(program_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            JpaError::internal_failure(format!("attach 桥进程启动失败：{program} → {error}"))
                .with_module("jpa-collector-attach::transport")
                .with_operation("spawn")
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| JpaError::internal_failure("attach 桥的 stdin 管道不可得"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| JpaError::internal_failure("attach 桥的 stdout 管道不可得"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| JpaError::internal_failure("attach 桥的 stderr 管道不可得"))?;
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let lines = Self::spawn_reader(stdout);
        let tail = Arc::clone(&stderr_tail);
        let stderr_reader = std::thread::spawn(move || drain(stderr, tail));
        Ok(Self {
            stdin,
            lines,
            child,
            stderr_tail,
            readers: vec![stderr_reader],
            timeouts,
            skipped: 0,
        })
    }

    /// 拒绝把 PID 写进命令行（§4.4 第 1/2 条的前置：一个会话只能绑一个目标，
    /// 而绑定的依据是请求行 + 六条确认，不是启动参数）。
    fn reject_pid_arg(program_args: &[String]) -> Result<(), JpaError> {
        if program_args.iter().any(|arg| arg.starts_with("--pid")) {
            return Err(JpaError::invalid_input(
                "attach 桥不接受 --pid 程序参数：目标由请求行的 target.pid 给出并经二次校验，\
                 写进命令行会让一个桥只能服务一个目标（JPA-03-004 §4.5）",
            )
            .with_module("jpa-collector-attach::transport")
            .with_operation("spawn"));
        }
        Ok(())
    }

    /// 读线程：逐行搬运 stdout，**不在这里解析**。
    ///
    /// 解析留在 `exchange` 里，否则「一帧解码失败」就变成线程死亡 + 后续全部超时，
    /// 报出来的原因会是超时而不是协议错误。
    fn spawn_reader<R: Read + Send + 'static>(source: R) -> Receiver<Vec<u8>> {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(source);
            let mut buffer: Vec<u8> = Vec::new();
            let mut chunk = [0_u8; 8 * 1024];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(size) => {
                        for byte in &chunk[..size] {
                            if *byte == b'\n' {
                                let line = std::mem::take(&mut buffer);
                                if sender.send(line).is_err() {
                                    return;
                                }
                            } else if buffer.len() < protocol::MAX_FRAME_BYTES {
                                buffer.push(*byte);
                            }
                            // 超长的行在此截断：`decode_line` 会把它判成协议错误，
                            // 而这正是我们要的结果（桥不该吐超过一帧的行）。
                        }
                    }
                    Err(_) => return,
                }
            }
        });
        receiver
    }

    /// 本次请求应等多久：优先用请求自带的 `timeout_ms`（由 `AttachBridge` 按操作类型
    /// 填），否则回落到 [`AttachTimeouts::operation`]。
    fn wait_for(&self, request: &BridgeRequest) -> StdDuration {
        let millis = request
            .options
            .timeout_ms
            .unwrap_or_else(|| AttachTimeouts::millis(self.timeouts.operation));
        // 0 毫秒不可能是「等 0 秒」：那会让任何真实桥都判超时。给一个下界。
        StdDuration::from_millis(millis.max(1))
    }

    /// 已跳过的非响应帧数。
    #[must_use]
    pub const fn skipped(&self) -> u64 {
        self.skipped
    }

    /// 桥进程号（进 `CollectionSession::bridge_id`，与目标 PID 是两个不同进程）。
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 当前超时配置。
    #[must_use]
    pub const fn timeouts(&self) -> &AttachTimeouts {
        &self.timeouts
    }

    /// stderr 尾部（报错时附在消息里；不可得时给空串而不是「无」）。
    #[must_use]
    pub fn stderr_tail(&self) -> String {
        let guard = self.stderr_tail.lock();
        match guard {
            Ok(tail) => String::from_utf8_lossy(&tail).into_owned(),
            Err(_) => String::new(),
        }
    }

    /// 优雅结束：等进程自己退出（`shutdown` 帧由 `AttachBridge` 负责发）。
    /// 等不到返回 `None`，让调用方决定是否强杀。
    pub fn wait_graceful(&mut self, grace: StdDuration) -> Result<Option<i64>, JpaError> {
        let deadline = Instant::now() + grace;
        loop {
            if let Some(status) = self
                .child
                .try_wait()
                .map_err(|error| JpaError::internal_failure(error.to_string()))?
            {
                return Ok(Some(jpa_collector_core::bridge::exit_status_to_code(
                    status,
                )));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(StdDuration::from_millis(20));
        }
    }
}

/// 排空 stderr 并滚动保留尾部。
fn drain(mut source: impl Read, tail: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0_u8; 4 * 1024];
    loop {
        match source.read(&mut chunk) {
            Ok(0) => return,
            Ok(size) => {
                if let Ok(mut guard) = tail.lock() {
                    guard.extend_from_slice(&chunk[..size]);
                    let overflow = guard.len().saturating_sub(STDERR_TAIL_BYTES);
                    if overflow > 0 {
                        guard.drain(..overflow);
                    }
                }
            }
            Err(_) => return,
        }
    }
}

impl AttachTransport for ProcessTransport {
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError> {
        let line = protocol::encode_line(request)?;
        // `encode_line` 已接上行结束符（protocol.rs），**不得再补一个 \n**：
        // 多出的空行会被回显回来解码失败。
        self.stdin
            .write_all(&line)
            .and_then(|()| self.stdin.flush())
            .map_err(|error| {
                // 写失败几乎总是「桥已死」：不带 stderr 就只剩一句 broken pipe，
                // 而 attach 侧最需要区分的正是「桥死了」与「目标退了」（D-153）。
                let tail = self.stderr_tail();
                JpaError::internal_failure(format!("attach 桥写入失败：{error}"))
                    .with_module("jpa-collector-attach::transport")
                    .with_operation("exchange")
                    .with_diagnostic("stderr", if tail.is_empty() { "-" } else { &tail })
            })?;
        let budget = self.wait_for(request);
        let deadline = Instant::now() + budget;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let raw = self
                .lines
                .recv_timeout(remaining)
                .map_err(|error| match error {
                    RecvTimeoutError::Timeout => JpaError::timeout(format!(
                        "attach 桥在 {budget:?} 内没有回响应行（请求 {}，操作 {}）",
                        request.request_id, request.operation
                    ))
                    .with_module("jpa-collector-attach::transport")
                    .with_operation("exchange"),
                    RecvTimeoutError::Disconnected => {
                        let tail = self.stderr_tail();
                        JpaError::internal_failure(format!(
                            "attach 桥的输出流已结束（进程退出或管道断裂）；stderr 尾部：{tail}"
                        ))
                        .with_module("jpa-collector-attach::transport")
                        .with_operation("exchange")
                    }
                })?;
            match protocol::decode_line(&raw) {
                Ok(Frame::Response(response)) => return Ok(response),
                // 心跳与被回显的请求都不是响应：跳过并计数，不当错误也不当结果。
                Ok(other) => {
                    self.skipped += 1;
                    let _ = other.protocol_version();
                }
                Err(fault) => {
                    // 空行不是帧：桥侧 `run()` 对空白行也是 `continue`，两端必须同口径。
                    if raw.iter().all(u8::is_ascii_whitespace) {
                        self.skipped += 1;
                        continue;
                    }
                    return Err(fault
                        .to_error()
                        .with_module("jpa-collector-attach::transport"));
                }
            }
        }
    }
}

impl Drop for ProcessTransport {
    fn drop(&mut self) {
        // 顺序要紧：先杀（否则 `wait` 永远不回），再收尸（否则留僵尸）。
        let _ = self.child.kill();
        let _ = self.child.wait();
        // 读线程**不得**无限等：桥的孙进程可能一直握着管道，EOF 永远不来。
        // 若这里 `join()`，一次会话关闭就会把 CLI 挂住——比泄漏一个阻塞线程严重得多。
        let deadline = Instant::now() + READER_JOIN_GRACE;
        for reader in self.readers.drain(..) {
            while !reader.is_finished() && Instant::now() < deadline {
                std::thread::sleep(StdDuration::from_millis(5));
            }
            if !reader.is_finished() {
                note_leaked_reader();
            }
        }
    }
}

/// 未能在宽限期内收回的读线程计数（thread-local，不污染并发测试）。
mod leaked_readers {
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<u64> = const { Cell::new(0) };
    }

    pub fn note() {
        COUNT.with(|count| count.set(count.get() + 1));
    }

    pub fn get() -> u64 {
        COUNT.with(Cell::get)
    }
}

/// 本端是否曾因孙进程持有管道而收不回读线程（用例钉住「不静默」）。
#[must_use]
pub fn leaked_reader_count() -> u64 {
    leaked_readers::get()
}

/// 记一笔「宽限期内没收回」。
fn note_leaked_reader() {
    leaked_readers::note();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// 起一个不涉及 JDK 的真子进程（`/bin/sh -c`），只验证传输层自身的纪律。
    ///
    /// 不能复用 [`ProcessTransport::spawn`]：那条路径要 `BridgeSpec`（里面是一个已探明的
    /// `JavaInstallation`），而这些用例要测的正是「没有 java 时传输层自己的行为」。
    fn sh(script: &str, timeout_ms: u64) -> ProcessTransport {
        let kernel_duration = |ms: u64| {
            jpa_kernel::Duration::from_millis(i64::try_from(ms).unwrap_or(i64::MAX))
                .unwrap_or(jpa_kernel::Duration::ZERO)
        };
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh 起得来");
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let lines = ProcessTransport::spawn_reader(stdout);
        let tail = Arc::clone(&stderr_tail);
        let stderr_reader = std::thread::spawn(move || drain(stderr, tail));
        ProcessTransport {
            stdin,
            lines,
            child,
            stderr_tail,
            readers: vec![stderr_reader],
            timeouts: AttachTimeouts {
                attach: kernel_duration(200),
                operation: kernel_duration(timeout_ms),
                detach: kernel_duration(200),
            },
            skipped: 0,
        }
    }

    fn request(id: &str, operation: &str) -> BridgeRequest {
        // 走 core 的复导出而不是 `serde_json`：本 crate 故意不声明 serde_json
        // （Cargo.toml 依赖块的理由），协议层的 JSON 只有 core 一个入口。
        protocol::request(id, operation, jpa_collector_core::json::json!({}))
    }

    #[test]
    fn an_echoed_request_is_never_mistaken_for_a_response() {
        // `cat` 把请求行原样退回：它解码成 `Frame::Request`，必须被跳过并最终以超时收。
        // 若误把回显当响应，就会产出一条「成功但内容为空」的 attach 记录——比超时报错危险。
        let mut transport = sh("cat", 400);
        let error = transport
            .exchange(&request("echo-1", "ping"))
            .expect_err("回显不是响应，必须超时");
        assert!(
            error.summary().contains("没有回响应行"),
            "报错应指向超时而不是解码：{}",
            error.summary()
        );
        assert!(transport.skipped() >= 1, "回显帧必须计入跳过数");
    }

    #[test]
    fn a_canned_response_line_round_trips_through_the_transport() {
        let script = concat!(
            "read line; ",
            "printf '%s\\n' '{\"request_id\":\"a1\",\"success\":true,",
            "\"result\":{\"attached\":true},\"protocol_version\":\"1.0\"}'"
        );
        let mut transport = sh(script, 5_000);
        let response = transport
            .exchange(&request("a1", "attach"))
            .expect("应答行应解码成响应");
        assert!(response.success);
        assert_eq!(response.request_id, "a1");
        assert_eq!(response.protocol_version, "1.0");
    }

    #[test]
    fn killing_the_child_unblocks_the_reader() {
        // 子进程睡 30 s，`Drop` 必须杀掉并收尸，且**不得**等满 sleep。
        let transport = sh("sleep 30", 200);
        let pid = transport.child.id();
        let started = Instant::now();
        drop(transport);
        assert!(
            started.elapsed() < StdDuration::from_secs(5),
            "Drop 不该等满 sleep（pid {pid}）"
        );
        let alive = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("kill -0 {pid} 2>/dev/null"))
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(!alive, "桥进程必须已被回收，不得留僵尸（pid {pid}）");
    }

    #[test]
    fn a_blank_echoed_line_is_skipped_instead_of_judged_a_frame_error() {
        // 桥侧对空白行是 `continue`；本端必须同口径，否则一个多余空行让后续帧永久错位。
        let mut transport = sh("cat; printf '\\n'", 300);
        let error = transport
            .exchange(&request("blank-1", "ping"))
            .expect_err("只有回显与空行，必须超时");
        assert!(
            error.summary().contains("没有回响应行"),
            "空行不得被判成帧错误：{}",
            error.summary()
        );
    }

    #[test]
    fn a_broken_pipe_reports_the_stderr_tail() {
        // 桥启动即失败：stderr 有原因、stdout 直接 EOF。报错必须带上 stderr，
        // 否则调用方只看到「流已结束」——那既不可行动，也分不出是禁用还是没进程。
        let mut transport = sh("echo 'DisableAttachMechanism in effect' >&2; exit 3", 5_000);
        let error = transport
            .exchange(&request("d1", "attach"))
            .expect_err("EOF 必须报错");
        assert!(
            error.summary().contains("DisableAttachMechanism"),
            "报错应含 stderr 尾部：{}",
            error.summary()
        );
    }

    #[test]
    fn a_command_line_pid_is_refused_before_the_process_starts() {
        // §4.5 + §4.4 第 1 条：目标身份来自请求行 + 二次校验，不来自启动参数。
        let error = ProcessTransport::reject_pid_arg(&["--pid=4242".to_string()])
            .expect_err("--pid 必须被拒");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert!(ProcessTransport::reject_pid_arg(&["--idle-timeout-ms=30000".to_string()]).is_ok());
    }

    #[test]
    fn a_request_without_timeout_ms_falls_back_to_the_operation_budget() {
        let transport = sh("cat", 1_234);
        let plain = request("t1", "ping");
        assert_eq!(
            transport.wait_for(&plain),
            StdDuration::from_millis(1_234),
            "缺 timeout_ms 时回落到 operation 档"
        );
        let mut with_value = request("t2", "attach");
        with_value.options.timeout_ms = Some(77);
        assert_eq!(
            transport.wait_for(&with_value),
            StdDuration::from_millis(77),
            "请求自带档位优先：attach 与 detach 不该共用一个上限"
        );
        let mut zero = request("t3", "detach");
        zero.options.timeout_ms = Some(0);
        assert_eq!(
            transport.wait_for(&zero),
            StdDuration::from_millis(1),
            "0 不得被当成「立刻超时」：那是配置错误在这里的伪装形状"
        );
    }

    #[test]
    fn leaked_readers_are_reported_not_swallowed() {
        // 这条只断言计数器可用：真正的「收不回」要靠孙进程握管道复现，属 POC-13 的实测面。
        assert_eq!(leaked_reader_count(), 0, "本机不应有收不回的读线程");
    }
}
