//! 线程 dump 解析（§14.2 前六项的数据基础）。
//!
//! HotSpot `Thread.print` 的结构（本轮实测样本）：
//!
//! ```text
//! "dl-1" #20 [26883] prio=5 os_prio=31 cpu=0.26ms elapsed=1.80s tid=0x.. nid=26883 waiting for monitor entry  [0x..]
//!    java.lang.Thread.State: BLOCKED (on object monitor)
//!         at Deadlock.lambda$main$0(Deadlock.java:30)
//!         - waiting to lock <0x0000000354d15ef0> (a java.lang.Object)
//!         - locked <0x0000000354d15ee0> (a java.lang.Object)
//!
//!    Locked ownable synchronizers:
//!         - <0x0000000701f2e340> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)
//! ```
//!
//! 三类语义陷阱，全部在本模块里显式建模：
//! 1. **`RUNNABLE` 不代表正在用 CPU**。JVM 把「阻塞在 socket read / native 调用」
//!    的线程也标为 RUNNABLE。这里给每个线程算 `cpu_ms / elapsed_ms`，并在
//!    [`ThreadEntry::cpu_implied`] 里显式置 `false`——§14.4 第 2 条的断言依赖它。
//! 2. **VM 线程没有 `java.lang.Thread.State` 行**（`"VM Thread" ... runnable`），
//!    它们不是 Java 线程，不能被算进线程身份统计。
//! 3. **`- waiting to lock` 与 `- waiting on <` 是两回事**：前者是 monitor 竞争
//!    （进等待图），后者是 `Object.wait()`（不进等待图，是等待通知）。混用会
//!    把「正常 wait」误判成死锁。

use std::collections::BTreeMap;
use std::path::Path;

use crate::Provenance;

/// 六个 Java 线程状态（`java.lang.Thread.State`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub enum JavaState {
    New,
    Runnable,
    Blocked,
    Waiting,
    TimedWaiting,
    Terminated,
    /// 没有 State 行（VM 线程 / 原生线程）
    NotJavaThread,
}

impl JavaState {
    pub fn name(self) -> &'static str {
        match self {
            JavaState::New => "NEW",
            JavaState::Runnable => "RUNNABLE",
            JavaState::Blocked => "BLOCKED",
            JavaState::Waiting => "WAITING",
            JavaState::TimedWaiting => "TIMED_WAITING",
            JavaState::Terminated => "TERMINATED",
            JavaState::NotJavaThread => "(非 Java 线程)",
        }
    }
    /// **这个状态能不能推出「正在使用 CPU」。**
    ///
    /// 全部返回 `false`。RUNNABLE 也返回 false 不是偷懒：HotSpot 把
    /// 「阻塞在 native I/O」的线程标为 RUNNABLE，因此单凭状态无法成立；
    /// 真要判断必须结合 `cpu=` 增量或 CPU 时间序列（见 `cpu_ratio`）。
    pub fn implies_cpu_running(self) -> bool {
        false
    }
}

/// 一个锁引用。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct LockRef {
    /// 对象地址（`0x...`）
    pub addr: String,
    /// 类型名（括号里的 `a java.lang.Object`）
    pub kind: String,
}

/// 一个线程条目。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ThreadEntry {
    pub name: String,
    pub java_tid: Option<u64>,
    pub nid: Option<u64>,
    pub prio: Option<u64>,
    pub daemon: bool,
    pub state: JavaState,
    /// 状态行的括号说明（`on object monitor` / `waiting on condition` 等）
    pub state_note: Option<String>,
    /// 头部行的 JVM 描述（`waiting for monitor entry` / `runnable` / `sleeping`）
    pub vm_state: Option<String>,
    pub cpu_ms: Option<f64>,
    pub elapsed_ms: Option<f64>,
    pub frames: Vec<String>,
    /// `- locked <addr>` 出现过的对象（按帧顺序）
    pub locked: Vec<LockRef>,
    /// `- waiting to lock <addr>`：monitor 竞争，进等待图
    pub waiting_to_lock: Option<LockRef>,
    /// `- waiting on <addr>` / `- parking to wait for <addr>`：等待通知，不进等待图
    pub waiting_on: Option<LockRef>,
    /// `Locked ownable synchronizers` 段落
    pub ownable: Vec<LockRef>,
    pub prov: Provenance,
}

impl ThreadEntry {
    /// CPU 时间占已存活时间的比例。`None` 表示样本里没有可比较的量。
    pub fn cpu_ratio(&self) -> Option<f64> {
        match (self.cpu_ms, self.elapsed_ms) {
            (Some(c), Some(e)) if e > 0.0 => Some(c / e),
            _ => None,
        }
    }

    /// **是否可以从 dump 断定该线程正在使用 CPU**（§14.4 第 2 条的核心）。
    ///
    /// 规则：状态本身永远推不出（`implies_cpu_running` 恒 false）；只有当
    /// `cpu / elapsed` 比值足够高时，才可以说「有证据表明它在跑」。
    /// 返回 `(可断定, 依据说明)`。
    pub fn cpu_implied(&self) -> (bool, String) {
        match self.cpu_ratio() {
            Some(r) if r > 0.5 => (
                true,
                format!(
                    "cpu={:.2}ms / elapsed={:.2}ms = {:.2}，有 CPU 侧证据",
                    self.cpu_ms.unwrap_or(0.0),
                    self.elapsed_ms.unwrap_or(0.0),
                    r
                ),
            ),
            Some(r) => (
                false,
                format!(
                    "状态 {} 但 cpu={:.2}ms / elapsed={:.2}ms = {:.3}，无证据表明正在使用 CPU",
                    self.state.name(),
                    self.cpu_ms.unwrap_or(0.0),
                    self.elapsed_ms.unwrap_or(0.0),
                    r
                ),
            ),
            None => (
                false,
                format!(
                    "状态 {}，缺少 cpu/elapsed 字段，不能推断",
                    self.state.name()
                ),
            ),
        }
    }
}

/// 一份 dump 的统计。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DumpStat {
    pub file: String,
    pub threads: usize,
    pub java_threads: usize,
    pub vm_threads: usize,
    pub state_kinds: usize,
    pub state_hist: Vec<(String, usize)>,
    pub blocked: usize,
    pub waiting: usize,
    pub runnable: usize,
    pub locked_monitors: usize,
    pub ownable: usize,
    /// 等待图的边数（waiting_to_lock → 持有者）
    pub wait_edges: usize,
    pub cycles_found: usize,
    pub jvm_declares_deadlock: bool,
    pub jvm_deadlock_text: Vec<String>,
    /// RUNNABLE 但没有 CPU 证据的样本线程名（§14.4 第 2 条的实证）
    pub runnable_samples: Vec<String>,
    pub threads_detail: Vec<ThreadEntry>,
}

/// 解析一份 thread dump。
pub fn parse(path: &Path) -> Result<Vec<ThreadEntry>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("读失败：{e}"))?;
    Ok(parse_text(
        &crate::redact(&path.display().to_string()),
        &text,
    ))
}

/// 解析 dump 文本。
pub fn parse_text(file: &str, text: &str) -> Vec<ThreadEntry> {
    let mut out: Vec<ThreadEntry> = Vec::new();
    let mut cur: Option<ThreadEntry> = None;
    let mut in_ownable = false;
    // 死锁段落里也有栈信息，但不是主线程段：遇到分隔线后跳过整段
    let mut in_deadlock_section = false;

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim_end();
        if t.starts_with("Found one Java-level deadlock")
            || t.starts_with("Found ") && t.contains("deadlock")
        {
            in_deadlock_section = true;
        }
        if in_deadlock_section {
            // 死锁段落单独由 waitgraph::parse_jvm_report 处理，这里不重复建线程
            continue;
        }
        let trimmed = t.trim_start();
        if trimmed.starts_with('"') {
            // 新线程开始；但死锁段里的 `"dl-1":` 形态不以 `]` / 属性出现，交给下面判断
            if let Some(e) = parse_header(file, line_no, t) {
                if let Some(prev) = cur.take() {
                    out.push(prev);
                }
                cur = Some(e);
                in_ownable = false;
                continue;
            }
        }
        let Some(c) = cur.as_mut() else { continue };
        if let Some(st) = trimmed.strip_prefix("java.lang.Thread.State:") {
            let st = st.trim();
            let (state, note) = match st.split_once(" (") {
                Some((base, rest)) => (base.trim(), Some(rest.trim_end_matches(')').to_string())),
                None => (st, None),
            };
            c.state = match state {
                "NEW" => JavaState::New,
                "RUNNABLE" => JavaState::Runnable,
                "BLOCKED" => JavaState::Blocked,
                "WAITING" => JavaState::Waiting,
                "TIMED_WAITING" => JavaState::TimedWaiting,
                "TERMINATED" => JavaState::Terminated,
                _ => JavaState::NotJavaThread,
            };
            c.state_note = note;
            continue;
        }
        if trimmed.starts_with("Locked ownable synchronizers:") {
            in_ownable = true;
            continue;
        }
        if trimmed.starts_with("JNI global refs") || trimmed.starts_with("Full thread dump") {
            in_ownable = false;
        }
        if trimmed.starts_with("- ") {
            // 锁相关行：`- locked <0x..> (a T)` / `- waiting to lock <0x..> (a T)` /
            // `- waiting on <0x..> (a T)` / `- parking to wait for  <0x..> (a T)`
            if in_ownable {
                if let Some(l) = parse_lock_ref(trimmed) {
                    c.ownable.push(l);
                }
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("- locked ") {
                if let Some(l) = parse_lock_ref(&format!("- {rest}")) {
                    c.locked.push(l);
                }
                continue;
            }
            if let Some(rest) = trimmed
                .strip_prefix("- waiting to lock ")
                .or_else(|| trimmed.strip_prefix("- waiting to lock"))
            {
                if let Some(l) = parse_lock_ref(&format!("- {rest}")) {
                    c.waiting_to_lock = Some(l);
                }
                continue;
            }
            if let Some(rest) = trimmed
                .strip_prefix("- waiting on ")
                .or_else(|| trimmed.strip_prefix("- parking to wait for "))
            {
                if let Some(l) = parse_lock_ref(&format!("- {rest}")) {
                    c.waiting_on = Some(l);
                }
                continue;
            }
            continue;
        }
        if let Some(fr) = trimmed.strip_prefix("at ") {
            c.frames.push(fr.to_string());
            in_ownable = false;
        }
    }
    if let Some(prev) = cur.take() {
        out.push(prev);
    }
    out
}

/// `"dl-1" #20 [26883] prio=5 ... nid=26883 waiting for monitor entry  [0x..]`
fn parse_header(file: &str, line_no: usize, line: &str) -> Option<ThreadEntry> {
    let l = line.trim_start();
    // 必须从下标 1 之后找闭合引号：行首第一个 `"` 在 0，`find('"')` 会返回 0
    // 使得 `l[1..0]` 直接 panic（本轮六个测试同时炸在这里）。
    let inner = l.strip_prefix('"')?;
    let close = inner.find('"')?;
    let name = inner[..close].to_string();
    let rest = &inner[close + 1..];
    let grab = |key: &str| -> Option<String> {
        let at = rest.find(key)? + key.len();
        let tail = &rest[at..];
        let end = tail.find(' ').unwrap_or(tail.len());
        Some(tail[..end].to_string())
    };
    // `#20` 是 JVM 内部序号；VM/原生线程（"VM Thread"、"GC Thread#0"）没有这一段，
    // 不能因此丢弃整条记录——它们正是「非 Java 线程」的样本。
    let java_tid = {
        let after = rest.trim_start();
        match after.strip_prefix('#') {
            Some(hash) => {
                let end = hash.find(' ').unwrap_or(hash.len());
                hash[..end].parse::<u64>().ok()
            }
            None => None,
        }
    };
    let daemon = rest.contains("daemon");
    let nid = grab("nid=").and_then(|v| v.parse::<u64>().ok());
    let prio = grab("prio=").and_then(|v| v.parse::<u64>().ok());
    let cpu_ms = grab("cpu=").and_then(|v| crate::parse_ms(&v));
    let elapsed_ms = grab("elapsed=").and_then(|v| crate::parse_ms(&v));
    // 尾部裸状态词：`waiting for monitor entry` / `runnable` / `sleeping` / `waiting on condition` / `blocked (on object monitor)`
    let vm_state = {
        let after_tid = match rest.find("nid=") {
            Some(p) => {
                let tail = &rest[p + 4..];
                let end = tail.find(' ').unwrap_or(tail.len());
                tail[end..].to_string()
            }
            None => rest.to_string(),
        };
        let s = after_tid
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim()
            .to_string();
        // 去掉栈地址尾巴
        let s = s.split("  [").next().unwrap_or(&s).trim().to_string();
        if s.is_empty() || s.starts_with("0x") {
            None
        } else {
            Some(s)
        }
    };
    Some(ThreadEntry {
        name,
        java_tid,
        nid,
        prio,
        daemon,
        state: JavaState::NotJavaThread,
        state_note: None,
        vm_state,
        cpu_ms,
        elapsed_ms,
        frames: Vec::new(),
        locked: Vec::new(),
        waiting_to_lock: None,
        waiting_on: None,
        ownable: Vec::new(),
        prov: Provenance::new(file, line_no, line.trim().to_string()),
    })
}

/// `- <0x0000000354d15ef0> (a java.lang.Object)` → LockRef
fn parse_lock_ref(s: &str) -> Option<LockRef> {
    let open = s.find("<0x")?;
    let close = s[open..].find('>')? + open;
    let addr = s[open + 1..close].to_string();
    let kind = match s[close + 1..].find("(a ") {
        Some(p) => {
            let tail = &s[close + 1 + p + 3..];
            let end = tail.find(')').unwrap_or(tail.len());
            tail[..end].to_string()
        }
        None => String::new(),
    };
    Some(LockRef { addr, kind })
}

/// 汇总统计（§14.2 第 1~6 项的证据都从这里出）。
pub fn stat(
    file: &str,
    threads: &[ThreadEntry],
    cycles_found: usize,
    wait_edges: usize,
    jvm_deadlock: bool,
    jvm_text: Vec<String>,
) -> DumpStat {
    let mut hist: BTreeMap<&'static str, usize> = Default::default();
    let mut java = 0usize;
    let mut vm = 0usize;
    let mut locked_monitors = 0usize;
    let mut ownable = 0usize;
    let mut runnable_samples: Vec<(bool, f64, String)> = Vec::new();
    for t in threads {
        *hist.entry(t.state.name()).or_default() += 1;
        if t.state == JavaState::NotJavaThread {
            vm += 1;
        } else {
            java += 1;
        }
        locked_monitors += t.locked.len();
        ownable += t.ownable.len();
        if t.state == JavaState::Runnable {
            let (implied, why) = t.cpu_implied();
            if !implied {
                // 优先级：明确停在 native I/O 的线程最有说服力，其次按 cpu 比升序
                let io = t.frames.iter().any(|f| {
                    f.contains("SocketDispatcher")
                        || f.contains("ServerSocket")
                        || f.contains("read0(")
                        || f.contains("accept")
                });
                let ratio = t.cpu_ratio().unwrap_or(1.0);
                let label = if io { "[native I/O] " } else { "" };
                runnable_samples.push((io, ratio, format!("{label}{}（{why}）", t.name)));
            }
        }
    }
    // 排序：native I/O 的 RUNNABLE 优先，其次 cpu 占比最低
    runnable_samples.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let runnable_samples: Vec<String> = runnable_samples
        .into_iter()
        .take(4)
        .map(|(_, _, s)| s)
        .collect();
    let state_kinds = hist.len();
    // 取数必须在 into_iter() 移走 hist 之前
    let blocked = *hist.get("BLOCKED").unwrap_or(&0);
    let waiting = *hist.get("WAITING").unwrap_or(&0) + *hist.get("TIMED_WAITING").unwrap_or(&0);
    let runnable = *hist.get("RUNNABLE").unwrap_or(&0);
    let state_hist: Vec<(String, usize)> =
        hist.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    DumpStat {
        file: file.to_string(),
        threads: threads.len(),
        java_threads: java,
        vm_threads: vm,
        state_kinds,
        state_hist,
        blocked,
        waiting,
        runnable,
        locked_monitors,
        ownable,
        wait_edges,
        cycles_found,
        jvm_declares_deadlock: jvm_deadlock,
        jvm_deadlock_text: jvm_text,
        runnable_samples,
        threads_detail: threads.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
\"main\" #1 [10243] prio=5 os_prio=31 cpu=259.57ms elapsed=10.21s tid=0x00000001029baab0 nid=10243 waiting on condition  [0x000000016d752000]
   java.lang.Thread.State: TIMED_WAITING (sleeping)
        at java.lang.Thread.sleep0(java.base@21.0.13.1/Native Method)
        at Deadlock.main(Deadlock.java:144)

   Locked ownable synchronizers:
\t- None

\"dl-1\" #20 [26883] prio=5 os_prio=31 cpu=0.26ms elapsed=1.80s tid=0x000000073ad8ea00 nid=26883 waiting for monitor entry  [0x0000000171c22000]
   java.lang.Thread.State: BLOCKED (on object monitor)
        at Deadlock.lambda$main$0(Deadlock.java:30)
        - waiting to lock <0x0000000354d15ef0> (a java.lang.Object)
        - locked <0x0000000354d15ee0> (a java.lang.Object)
        at java.lang.Thread.run(java.base@21.0.13.1/Thread.java:1583)

   Locked ownable synchronizers:
\t- <0x0000000354d16000> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)

\"Attach Listener\" #22 [33027] daemon prio=9 os_prio=31 cpu=0.39ms elapsed=0.11s tid=0x000000073afc0000 nid=33027 waiting on condition  [0x0000000000000000]
   java.lang.Thread.State: RUNNABLE

\"VM Thread\" os_prio=31 cpu=0.40ms elapsed=1.81s tid=0x000000073acd1800 nid=19715 runnable
";

    #[test]
    fn header_fields_are_extracted() {
        let ts = parse_text("d.txt", SAMPLE);
        assert_eq!(ts.len(), 4, "三个 Java 线程 + 一个 VM 线程");
        let main = &ts[0];
        assert_eq!(main.name, "main");
        assert_eq!(main.java_tid, Some(1));
        assert_eq!(main.nid, Some(10243));
        assert_eq!(main.prio, Some(5));
        assert_eq!(main.state, JavaState::TimedWaiting);
        assert_eq!(main.state_note.as_deref(), Some("sleeping"));
        assert_eq!(main.vm_state.as_deref(), Some("waiting on condition"));
        assert_eq!(main.cpu_ms, Some(259.57));
        assert_eq!(main.elapsed_ms, Some(10210.0));
        assert!(main.ownable.iter().all(|l| !l.addr.is_empty()));
        let dl = &ts[1];
        assert_eq!(dl.state, JavaState::Blocked);
        assert_eq!(
            dl.waiting_to_lock.as_ref().unwrap().addr,
            "0x0000000354d15ef0"
        );
        assert_eq!(
            dl.waiting_to_lock.as_ref().unwrap().kind,
            "java.lang.Object"
        );
        assert_eq!(dl.locked.len(), 1);
        assert_eq!(dl.locked[0].addr, "0x0000000354d15ee0");
        assert_eq!(dl.ownable.len(), 1, "ownable synchronizer 要单独成列");
        assert_eq!(
            dl.ownable[0].kind,
            "java.util.concurrent.locks.ReentrantLock$NonfairSync"
        );
        assert_eq!(dl.frames.len(), 2);
    }

    #[test]
    fn vm_threads_are_not_java_threads() {
        let ts = parse_text("d.txt", SAMPLE);
        let vm = ts.iter().find(|t| t.name == "VM Thread").unwrap();
        assert_eq!(vm.state, JavaState::NotJavaThread, "VM 线程没有 State 行");
        assert_eq!(vm.vm_state.as_deref(), Some("runnable"));
        assert!(vm.frames.is_empty());
        // daemon 标志只出现在有 `daemon` 字样的行上
        assert!(
            ts.iter()
                .find(|t| t.name == "Attach Listener")
                .unwrap()
                .daemon
        );
        assert!(!ts[0].daemon);
    }

    #[test]
    fn runnable_never_implies_cpu_running_from_state_alone() {
        // §14.4 第 2 条的硬断言：状态层永远推不出「正在用 CPU」
        for s in [
            JavaState::New,
            JavaState::Runnable,
            JavaState::Blocked,
            JavaState::Waiting,
            JavaState::TimedWaiting,
            JavaState::Terminated,
            JavaState::NotJavaThread,
        ] {
            assert!(!s.implies_cpu_running(), "{} 不该推断 CPU", s.name());
        }
        let ts = parse_text("d.txt", SAMPLE);
        let a = ts.iter().find(|t| t.state == JavaState::Runnable).unwrap();
        let (implied, why) = a.cpu_implied();
        // Attach Listener：cpu=0.39ms / elapsed=110ms ≈ 0.004 ⇒ 明确无 CPU 证据
        assert!(!implied, "{why}");
        assert!(why.contains("无证据表明"), "{why}");
    }

    #[test]
    fn wait_and_lock_kinds_do_not_mix() {
        // `Object.wait()` 用 `- waiting on`，monitor 竞争用 `- waiting to lock`：
        // 前者不进等待图。这里造一个只有 wait 的线程，确认它不产生 waiting_to_lock。
        let text = "\
\"w\" #5 [1] prio=5 os_prio=31 cpu=1.00ms elapsed=1.00s tid=0x1 nid=1 waiting on condition  [0x0]
   java.lang.Thread.State: WAITING (on object monitor)
        at java.lang.Object.wait(Native Method)
        - waiting on <0x00000000aaaa> (a java.lang.Object)
";
        let ts = parse_text("x.txt", text);
        let w = &ts[0];
        assert_eq!(w.state, JavaState::Waiting);
        assert!(w.waiting_to_lock.is_none(), "wait 不得被当成 monitor 竞争");
        assert_eq!(w.waiting_on.as_ref().unwrap().addr, "0x00000000aaaa");
    }

    #[test]
    fn real_deadlock_dump_parses_both_parties() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        let p = dir.join("deadlock.txt");
        if !p.exists() {
            return;
        }
        let ts = parse(&p).unwrap();
        let names: Vec<&str> = ts.iter().map(|t| t.name.as_str()).collect();
        assert!(
            names.contains(&"dl-1") && names.contains(&"dl-2"),
            "{names:?}"
        );
        for n in ["dl-1", "dl-2"] {
            let t = ts.iter().find(|x| x.name == n).unwrap();
            assert_eq!(t.state, JavaState::Blocked, "{n}");
            assert!(t.waiting_to_lock.is_some(), "{n} 必须有 monitor 竞争目标");
            assert_eq!(t.locked.len(), 1, "{n} 必须持有一把锁");
        }
        // 两个线程等的锁正好是对方持有的那把（等待环的前提）
        let a = ts.iter().find(|x| x.name == "dl-1").unwrap();
        let b = ts.iter().find(|x| x.name == "dl-2").unwrap();
        assert_eq!(a.waiting_to_lock.as_ref().unwrap().addr, b.locked[0].addr);
        assert_eq!(b.waiting_to_lock.as_ref().unwrap().addr, a.locked[0].addr);
    }

    #[test]
    fn ownable_synchronizers_need_jstack_l_not_jcmd_print() {
        // 本轮实测到的采集差异：`jcmd Thread.print`（不带 -l）一份都不输出 ownable
        // 段，`jstack -l` 才输出。若只用前者，§14.2 第 6 项会永远是 0 且看不出问题。
        // 归因限定（P3 Stage B-5 补做四路单变量实验）：本样本同时改了两个变量（工具
        // 与 `-l`），后续实测 `jcmd Thread.print -l` 也给 13 处 ⇒ 真正的决定因素是
        // **`-l` 标志**而不是 jcmd/jstack 本身；本用例只固定「缺 -l ⇒ 无 ownable 段」
        // 这一半事实（夹具即该形态），不得读成「jcmd 通道拿不到持锁链」。
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        let plain = dir.join("monitor.txt");
        let longopt = dir.join("monitor-l.txt");
        if !plain.exists() || !longopt.exists() {
            return;
        }
        let a = parse(&plain).unwrap();
        let b = parse(&longopt).unwrap();
        let own_a: usize = a.iter().map(|t| t.ownable.len()).sum();
        let own_b: usize = b.iter().map(|t| t.ownable.len()).sum();
        assert_eq!(own_a, 0, "jcmd Thread.print 不该有 ownable 条目");
        assert!(own_b > 0, "jstack -l 必须有 ownable 条目");
    }

    #[test]
    fn monitor_dump_separates_monitor_from_ownable() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        let p = dir.join("monitor-l.txt");
        if !p.exists() {
            return;
        }
        let ts = parse(&p).unwrap();
        let holder = ts
            .iter()
            .find(|t| t.name == "mon-hold")
            .expect("mon-hold 应在 dump 里");
        assert!(
            !holder.ownable.is_empty(),
            "ReentrantLock 的持有必须记在 ownable synchronizers 里，got {:?}",
            holder.ownable
        );
        let blocked = ts.iter().find(|t| t.name == "mon-blocked2").unwrap();
        assert_eq!(blocked.state, JavaState::Blocked);
        assert!(blocked.waiting_to_lock.is_some());
        let waiter = ts.iter().find(|t| t.name == "mon-wait").unwrap();
        assert_eq!(waiter.state, JavaState::Waiting);
        assert!(waiter.waiting_on.is_some() && waiter.waiting_to_lock.is_none());
    }
}
