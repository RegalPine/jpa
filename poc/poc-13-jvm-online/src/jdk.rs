//! JDK 定位与外部命令执行（本 crate 唯一的进程出口）。
//!
//! # 为什么超时逻辑必须写在这里
//!
//! 本机 macOS **没有 `timeout` 命令**（P7 入口文档 §4 已实测），所以「jcmd 挂住怎么办」
//! 这件事不能推给 shell。挂住的诊断命令不是理论风险：`jcmd <pid> Thread.print` 在目标
//! 正停在 safepoint 边界时会等，而 POC-14 F 臂要量的恰恰就是这个等待——量不到还好，
//! 量到了却把门禁轮挂死就是事故。故 [`run`] 自带 deadline，并在超时时 `kill` + `wait`
//! 收尸，绝不留僵尸进程（R-71 的 PoC 侧对应物）。
//!
//! # 为什么读管道要开线程
//!
//! `Child::wait()` 之前若不调干 stdout/stderr，子进程写满管道缓冲（macOS 通常 64 KiB）
//! 就会阻塞，父进程则阻塞在 `wait` 上 —— 双向死锁。`jstack` 一台满载 JVM 的输出远超
//! 64 KiB（本机实测 169 KB），所以这里必须并发地把两个管道读干，主线程只做轮询退出码。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// 一次外部命令的结果。
///
/// `timed_out` 与 `ok == false` 必须分开：前者是「我们没能等到答案」（本机/负载问题），
/// 后者是「命令给了答案且答案是非零退出码」（被测对象的问题）。把两者混成一个布尔，
/// F 臂的开销分布就会把超时当成快速失败而少算一大段时间。
#[derive(Clone, Debug)]
pub struct ToolRun {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub millis: u128,
    pub timed_out: bool,
    /// 连进程都没起起来（可执行文件不存在、权限不足）。此时 `code`/`millis` 无意义。
    pub spawn_error: Option<String>,
}

impl ToolRun {
    /// stdout + stderr 的合并视图：`jcmd` 把错误往 **stdout** 上写（`jstack` 往 stderr），
    /// 任何只读一侧的分类逻辑都会在某一臂上瞎掉。
    pub fn output(&self) -> String {
        let mut both = self.stdout.clone();
        if !self.stderr.is_empty() {
            if !both.is_empty() {
                both.push('\n');
            }
            both.push_str(&self.stderr);
        }
        both
    }
}

fn failed(message: String) -> ToolRun {
    ToolRun {
        ok: false,
        code: None,
        stdout: String::new(),
        stderr: String::new(),
        millis: 0,
        timed_out: false,
        spawn_error: Some(message),
    }
}

/// 把一条管道读成字符串并送回通道。读失败（含被 `kill` 后拿到 `BrokenPipe`）不致命：
/// 保留已读到的部分，因为超时那一路恰恰最需要看到「已经吐出来的半截输出」。
fn drain<R: Read + Send + 'static>(mut pipe: R, sender: std::sync::mpsc::Sender<String>) {
    let mut text = String::new();
    let _ = pipe.read_to_string(&mut text);
    let _ = sender.send(text);
}

/// 运行 `program args…`，最多等 `budget`。
///
/// 不 panic、不 `unwrap`：命令不存在也要回一个可判读的 [`ToolRun`]，因为「本机没装
/// `jstack`」是 PoC 需要**如实上报**的环境事实（⇒ SKIPPED + 退出码 2），不是崩溃。
pub fn run(program: &Path, args: &[&str], budget: Duration) -> ToolRun {
    let spawned = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => return failed(format!("无法启动 {}: {error}", program.display())),
    };
    // piped 之后 take() 一定 Some；仍写 match 是因为「假设它成立」正是死锁的来路。
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return failed(format!("{} 的管道未接上", program.display()));
    };
    let (out_sender, out_receiver) = channel();
    let (err_sender, err_receiver) = channel();
    std::thread::spawn(move || drain(stdout, out_sender));
    std::thread::spawn(move || drain(stderr, err_sender));

    let started = Instant::now();
    let mut code = None;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                code = status.code();
                break;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return failed(format!("{} 等待失败: {error}", program.display()));
            }
        }
        if started.elapsed() >= budget {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let millis = started.elapsed().as_millis();
    // 进程已退（或被 kill），管道随后 EOF；再给一个 budget 作上限，不会永久阻塞。
    let stdout = out_receiver.recv_timeout(budget).unwrap_or_default();
    let stderr = err_receiver.recv_timeout(budget).unwrap_or_default();
    ToolRun {
        ok: !timed_out && code == Some(0),
        code,
        stdout,
        stderr,
        millis,
        timed_out,
        spawn_error: None,
    }
}

/// 一台可用的 JDK（`home/bin/…` 实探过，不是纸面推断）。
#[derive(Clone, Debug)]
pub struct Jdk {
    pub home: PathBuf,
    pub major: u32,
    pub version_line: String,
}

impl Jdk {
    pub fn tool(&self, name: &str) -> PathBuf {
        self.home.join("bin").join(name)
    }

    /// 工具**文件**在位（`jstack` 在部分精简 JDK 里缺席，那是环境事实不是代码缺陷）。
    pub fn has_tool(&self, name: &str) -> bool {
        self.tool(name).is_file()
    }

    /// `openjdk version "1.8.0_202"` ⇒ 8、`"21.0.5" 2024-10-15` ⇒ 21、`"25"` ⇒ 25。
    ///
    /// 两个坑都得避开：① 真机版本串的**第一段是 `openjdk`**（不是数字），得扫到第一个
    /// 数字开头的 token；② JDK 8 的 token 形如 `1.8.0_202`，按第一段取会拿到 **1**，
    /// 于是所有 `major >= N` 的门控在 JDK 8 臂上恒假——这类错在编译期与单测里都看不见。
    pub fn major_of(version_line: &str) -> Option<u32> {
        let token = version_line
            .split_whitespace()
            .map(|part| part.trim_matches('"'))
            .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
        let mut parts = token.split(['.', '-', '_']);
        let first = parts.next()?;
        if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let head: u32 = first.parse().ok()?;
        if head != 1 {
            return Some(head);
        }
        let second = parts.next()?;
        let digits: String = second.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().ok().or(Some(1))
    }

    /// 从 `POC13_JDK` 定位。未设置 ⇒ `Err(原因)`；调用方据此落 SKIPPED，**不得猜**
    /// `/usr/libexec/java_home` 的返回值（入口文档 §4 实测 `-v 1.8` 会回一台没有
    /// `javac`/`jcmd` 的 Applet JRE，按猜的结果跑，整臂会挂在「命令不存在」上并被读成
    /// 「本机不支持 attach」）。
    pub fn from_env() -> Result<Jdk, String> {
        let home = std::env::var("POC13_JDK").map_err(|_| {
            "未设置 POC13_JDK（本 crate 刻意不调 java_home，理由见方法注释）".to_string()
        })?;
        Jdk::at(PathBuf::from(home))
    }

    /// 就地实探一台候选：`bin/java -version` 必须跑通且能解出 major。
    pub fn at(home: PathBuf) -> Result<Jdk, String> {
        let java = home.join("bin").join("java");
        if !java.is_file() {
            return Err(format!(
                "{} 不是 JDK：缺 {}",
                home.display(),
                java.display()
            ));
        }
        let probe = run(&java, &["-version"], Duration::from_secs(30));
        if !probe.ok {
            return Err(format!(
                "{} -version 未成功（timed_out={} err={}）",
                java.display(),
                probe.timed_out,
                probe.output().lines().next().unwrap_or_default()
            ));
        }
        // `java -version` 走 **stderr**——只看 stdout 会解出一个空版本串。
        let version_line = probe
            .output()
            .lines()
            .next()
            .map(|line| line.trim().to_string())
            .unwrap_or_default();
        let major = Jdk::major_of(&version_line)
            .ok_or_else(|| format!("版本串解不出 major: {version_line:?}"))?;
        Ok(Jdk {
            home,
            major,
            version_line,
        })
    }

    /// macOS 上 `/usr/libexec/java_home -V` 的全量清单（注意 `-V` 的输出在 **stderr**）。
    /// 非 macOS 直接回空表——本 crate 的 macOS 臂之外一律 SKIPPED，不假装跑过。
    pub fn installed(budget: Duration) -> Vec<Jdk> {
        let helper = Path::new("/usr/libexec/java_home");
        if !helper.is_file() {
            return Vec::new();
        }
        let listing = run(helper, &["-V"], budget);
        listing
            .output()
            .lines()
            .filter_map(|line| line.split_whitespace().last())
            .filter(|tail| tail.starts_with('/'))
            .map(PathBuf::from)
            .filter_map(|home| Jdk::at(home).ok())
            .collect()
    }
}
