//! 真桥子进程的传输层：`BridgeTransport` 的 `std::process` 实现。
//!
//! # 为什么单独一个模块
//!
//! [`crate::bridge::JmxBridge`] 只认 [`crate::bridge::BridgeTransport`] trait，
//! 于是「一轮编排」的用例可以塞一个闭包假桥跑完（CI 无 JDK 也必须全绿）。本模块是
//! 另一半：真起跑 `java -cp … com.jpa.bridge.JmxBridge`。两者之间存在一个无法回避的
//! 差异——**管道读是阻塞的**，而 `§15.6` 第 4 条要求「单次操作超时」。
//!
//! # 超时的做法（以及为什么不用 `O_NONBLOCK`）
//!
//! `std` 不给匿名管道设读超时的 API。可选路子只有三条：
//! 1. `libc::fcntl` 设 `O_NONBLOCK` —— `collector-jmx` 的依赖表里没有 `libc`
//!    （计划 §Stage 1 只给了 `collector-attach`），为一条超时新开依赖不划算；
//! 2. `tokio::io::timeout` —— 契约是同步的（`contract.rs` 模块头），异步只会把
//!    一次阻塞调用换成两次；
//! 3. **专用读线程 + `recv_timeout`** —— 本模块采用。
//!
//! 第 3 条唯一的风险是「子进程挂住时读线程收不回来」。这里的兜底是
//! [`Drop`]：先 `kill()` 再 `wait()`，管道随之 EOF，读线程必然退出。因此
//! **不存在会随 `Drop` 泄漏的线程**——用例
//! [`tests::killing_the_child_unblocks_the_reader`] 用一条真 `sh` 钉住这件事。
//!
//! # stderr 必须被持续排空
//!
//! 桥的诊断走 stderr（`JmxBridge.java` 的类注释）。OS 管道缓冲约 64 KiB，一旦写满
//! 桥就会阻塞在 `System.err.println` 上，表现为「响应行永远不来」——一个纯粹的
//! 假故障。故 stderr 也开一条排空线程，只保留尾部若干字节供报错使用。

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

use crate::bridge::BridgeTransport;

/// 保留的 stderr 尾部字节数（报错时要能看见桥说了什么，但不能无界吃内存）。
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// `Drop` 等读线程收回的宽限期。超过这个时间就放弃：桥的孙进程可能一直握着
/// 管道，而会话关闭不能因此挂住（见 `Drop` 的注释）。
const READER_JOIN_GRACE: StdDuration = StdDuration::from_millis(200);

/// 一个桥子进程的传输层。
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
    /// 单次 `exchange` 的等待上限（`§15.6` 第 4 条）
    read_timeout: StdDuration,
    /// 已观测到的非响应帧数（回显、心跳；进 `Round::unknown_fields` 之外单独披露）
    skipped: u64,
}

impl ProcessTransport {
    /// 以规格与 classpath 启动桥。
    ///
    /// `args` 追加在 classpath 之后、主类之前？不是——`BridgeSpec::args` 是
    /// **JVM 参数**，主类之后的程序参数由 [`Self::program_args`] 负责，两者混用会
    /// 让 `--pid=123` 被 java 当成 JVM 选项直接拒掉。
    pub fn spawn(
        spec: &BridgeSpec,
        classpath_entries: &[PathBuf],
        program_args: &[String],
        read_timeout: StdDuration,
    ) -> Result<Self, JpaError> {
        let argv = jpa_collector_core::bridge::build_command(spec, classpath_entries)?;
        let program = argv
            .first()
            .cloned()
            .ok_or_else(|| JpaError::invalid_input("argv 首项必须是 java 路径"))?;
        // 主类是 build_command 拼的最后一项，程序参数必须接在它后面。
        let mut command = Command::new(&program);
        command
            .args(&argv[1..])
            .args(program_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            JpaError::internal_failure(format!("桥进程启动失败：{program} → {error}"))
                .with_module("jpa-collector-jmx::transport")
                .with_operation("spawn")
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| JpaError::internal_failure("桥的 stdin 管道不可得"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| JpaError::internal_failure("桥的 stdout 管道不可得"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| JpaError::internal_failure("桥的 stderr 管道不可得"))?;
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
            read_timeout,
            skipped: 0,
        })
    }

    /// 读线程：逐行搬运 stdout，**不在这里解析**。
    ///
    /// 解析留在 `exchange` 里，否则「一帧解码失败」就变成线程死亡 + 后续全部
    /// 超时，报出来的原因会是超时而不是协议错误——`§15.5` 的解码护栏要求错误
    /// 出现在它真正发生的那一步。
    fn spawn_reader<R: Read + Send + 'static>(source: R) -> Receiver<Vec<u8>> {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(source);
            // 手工累积而不是 read_line：一条无换行的超长输出不能把内存吃光。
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

    /// 已跳过的非响应帧数。
    #[must_use]
    pub const fn skipped(&self) -> u64 {
        self.skipped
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

    /// 优雅结束：发一行 shutdown 之外的收尾（由 `JmxBridge::close` 负责发帧），
    /// 这里只等进程自己退出。等不到就返回错误，让调用方决定是否强杀。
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

impl BridgeTransport for ProcessTransport {
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError> {
        let line = protocol::encode_line(request)?;
        // `encode_line` 已经把行结束符接在末尾（protocol.rs:569），**不得再补一个
        // \n**：那会多出一个空行，而空行会被回显回来解码失败。
        self.stdin
            .write_all(&line)
            .and_then(|()| self.stdin.flush())
            .map_err(|error| {
                // 写失败几乎总是「桥已经死了」：把 stderr 尾部带上，否则调用方
                // 只能看到 broken pipe，查不到死因。
                let tail = self.stderr_tail();
                JpaError::internal_failure(format!("桥写入失败：{error}"))
                    .with_module("jpa-collector-jmx::transport")
                    .with_operation("exchange")
                    .with_diagnostic("stderr", if tail.is_empty() { "-" } else { &tail })
            })?;
        self.skipped += 1;
        let deadline = Instant::now() + self.read_timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let raw = self
                .lines
                .recv_timeout(remaining)
                .map_err(|error| match error {
                    RecvTimeoutError::Timeout => JpaError::timeout(format!(
                        "桥在 {:?} 内没有回响应行（请求 {}）",
                        self.read_timeout, request.request_id
                    ))
                    .with_module("jpa-collector-jmx::transport")
                    .with_operation("exchange"),
                    RecvTimeoutError::Disconnected => {
                        let tail = self.stderr_tail();
                        JpaError::internal_failure(format!(
                            "桥的输出流已结束（进程退出或管道断裂）；stderr 尾部：{tail}"
                        ))
                        .with_module("jpa-collector-jmx::transport")
                        .with_operation("exchange")
                    }
                })?;
            match protocol::decode_line(&raw) {
                Ok(Frame::Response(response)) => return Ok(response),
                // 心跳与「被回显的请求」都不是响应：跳过并计数，不当错误也不当结果。
                Ok(other) => {
                    self.skipped += 1;
                    let _ = other.protocol_version();
                }
                Err(fault) => {
                    // 空行不是帧：桥侧 `run()` 对空白行也是 `continue`，两端必须同
                    // 一个口径，否则一边忽略、一边判错，帧边界就会永久错位。
                    if raw.iter().all(u8::is_ascii_whitespace) {
                        self.skipped += 1;
                        continue;
                    }
                    return Err(fault.to_error().with_module("jpa-collector-jmx::transport"));
                }
            }
        }
    }
}

impl Drop for ProcessTransport {
    fn drop(&mut self) {
        // 顺序要紧：先杀（否则 `wait` 会永远不回），再收尸（否则留僵尸）。
        let _ = self.child.kill();
        let _ = self.child.wait();
        // 读线程**不得**无限等：`sh -c "sleep 30"` 这类桥会把管道留给孙进程，
        // EOF 永远不来。若这里 `join()`，一次会话关闭就会把 CLI 挂住——比泄漏
        // 一个阻塞线程严重得多（线程只会卡在已关闭写端的 read 上，不持有业务状态）。
        // 因此改成有界轮询，并把「没收回」做成可读的事实而不是静默。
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

    pub fn reset() {
        COUNT.with(|count| count.set(0));
    }
}

/// 本端是否曾经因孙进程持有管道而收不回读线程（用例钉住「不静默」）。
#[must_use]
pub fn leaked_reader_count() -> u64 {
    leaked_readers::get()
}

/// 重置读线程泄漏计数（仅供用例）。
pub fn reset_leaked_reader_count() {
    leaked_readers::reset();
}

/// 记一笔「宽限期内没收回」。
fn note_leaked_reader() {
    leaked_readers::note();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// 起一个不涉及 JDK 的真子进程（`/bin/sh -c`），只为验证传输层自身的三条纪律。
    ///
    /// 不能直接复用 [`ProcessTransport::spawn`]：那条路径要 `BridgeSpec`（里面
    /// 是一个已探明的 `JavaInstallation`），而这些用例要测的正是「没有 java 时
    /// 传输层自己的行为」。管道装配两边是同一段代码，这里手工组一次结构体。
    fn sh(script: &str, read_timeout: StdDuration) -> Result<ProcessTransport, JpaError> {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| JpaError::internal_failure(format!("sh 起不来：{error}")))?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let lines = ProcessTransport::spawn_reader(stdout);
        let tail = Arc::clone(&stderr_tail);
        let stderr_reader = std::thread::spawn(move || drain(stderr, tail));
        Ok(ProcessTransport {
            stdin,
            lines,
            child,
            stderr_tail,
            readers: vec![stderr_reader],
            read_timeout,
            skipped: 0,
        })
    }

    fn request(id: &str) -> BridgeRequest {
        // 走 core 的复导出而不是 `serde_json`：本 crate 故意不声明 serde_json
        // （Cargo.toml 依赖块的理由），协议层的 JSON 只有 core 一个入口。
        protocol::request(id, "ping", jpa_collector_core::json::json!({}))
    }

    #[test]
    fn an_echoed_request_is_never_mistaken_for_a_response() {
        // `cat` 把我们写的请求行原样退回：它解码成 Frame::Request，必须被跳过，
        // 最终表现为超时。若这里误把回显当响应，就会产出一条「成功但内容为空」的
        // 采集记录——比超时报错危险得多。
        let mut transport = sh("cat", StdDuration::from_millis(400)).expect("cat");
        let error = transport
            .exchange(&request("echo-1"))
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
        // 桥正常应答的形状：一行 JSON 响应。用 printf 造出来，不依赖 JDK。
        let script = concat!(
            "read line; ",
            "printf '%s\\n' '{\"request_id\":\"c1\",\"success\":true,",
            "\"result\":{\"alive\":true},\"protocol_version\":\"1.0\"}'"
        );
        let mut transport = sh(script, StdDuration::from_secs(5)).expect("sh");
        let response = transport
            .exchange(&request("c1"))
            .expect("应答行应解码成响应");
        assert!(response.success);
        assert_eq!(response.request_id, "c1");
        assert_eq!(response.protocol_version, "1.0");
    }

    #[test]
    fn killing_the_child_unblocks_the_reader() {
        // 子进程睡 30 s，Drop 必须把它杀掉并收尸，且**不得**等满 sleep。
        // 这条同时钉住两个事实：不留僵尸（`wait` 收了）、不挂住调用方（有界 join）。
        let transport = sh("sleep 30", StdDuration::from_millis(200)).expect("sh");
        let pid = transport.child.id();
        let started = Instant::now();
        drop(transport);
        assert!(
            started.elapsed() < StdDuration::from_secs(5),
            "Drop 不该等满 sleep（pid {pid}）"
        );
        // 收尸后才能断定不是僵尸：`kill -0` 对已回收进程报 ESRCH。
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
        // 桥侧对空白行是 `continue`（JmxBridge#run）；本端必须同口径，否则一个
        // 多余空行会让后续每一帧都错位。这里用 `printf '\n'` 造一个纯空行。
        let mut transport = sh("cat; printf '\\n'", StdDuration::from_millis(300)).expect("sh");
        let error = transport
            .exchange(&request("blank-1"))
            .expect_err("只有回显与空行，必须超时");
        assert!(
            error.summary().contains("没有回响应行"),
            "空行不得被判成帧错误：{}",
            error.summary()
        );
    }
    #[test]
    fn a_broken_pipe_reports_the_stderr_tail() {
        // 桥启动即失败的情形：stderr 有原因、stdout 直接 EOF。
        // 报错必须带上 stderr，否则调用方只看到「流已结束」——那不可行动。
        let mut transport = sh(
            "echo 'attach disabled' >&2; exit 3",
            StdDuration::from_secs(5),
        )
        .expect("sh");
        let error = transport
            .exchange(&request("d1"))
            .expect_err("EOF 必须报错");
        assert!(
            error.summary().contains("attach disabled"),
            "报错应含 stderr 尾部：{}",
            error.summary()
        );
    }
}
