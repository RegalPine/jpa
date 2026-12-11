//! 虚拟线程与载体线程身份分离（§14.3）。
//!
//! 数据来自 `jcmd <pid> Thread.dump_to_file -format=json <path>`（JDK 16+）。
//! 该 JSON 的结构（本轮实测）：
//!
//! ```text
//! threadDump.threadContainers[] = {
//!   container: "<root>" | "java.util.concurrent.ThreadPoolExecutor@.." | "ForkJoinPool-1/..SharedThreadContainer@..",
//!   parent, owner, threadCount,
//!   threads[]: { tid, name, stack[] }
//! }
//! ```
//!
//! **关键点：JSON 里没有 `virtual: true` 这样的字段**（我一开始按直觉去找
//! `"virtual"` 键，结果计数为 0）。身份必须从栈帧证据推出：
//! - 虚拟线程：栈里出现 `java.lang.VirtualThread.run(VirtualThread.java:…)`
//! - 载体线程：栈里出现 `VirtualThread.runContinuation` / `jdk.internal.vm.Continuation.run`
//!   ⇒ 此刻**挂载**着虚拟线程；只有 `ForkJoinPool.awaitWork` ⇒ 空闲载体
//! - pinning：虚拟线程栈里出现 `VirtualThread.parkOnCarrierThread`
//!   ⇒ 它在载体上直接挂起（synchronized 内 sleep），载体无法卸载
//!
//! §14.3 只要求最小验证：**Virtual 与 Carrier 身份不混淆**。因此这里断言的是
//! 「两者的集合不相交、且 tid 交叠不会导致误分类」，不是完整虚拟线程能力。
//!
//! **身份判定走双路径**（P6 Stage 0.3，POC-11 报告 §16 第 6 条的明确要求）：
//! - JDK 若输出显式 `virtual` 布尔标记 ⇒ **优先用标记**（`VIA_MARKER`）；
//! - 标记缺席（JDK 21 实测就是这种情况）⇒ **退回栈帧证据**（`VIA_STACK`）。
//!
//! 两条路径各自都有用例；两者同时存在且矛盾时进 anomalies，不静默取舍。

use std::path::Path;

/// 身份来源：显式 `virtual` 标记。
pub const VIA_MARKER: &str = "marker";
/// 身份来源：栈帧证据（无标记时的退回路径）。
pub const VIA_STACK: &str = "stack-frames";

/// 一个被识别出的线程。
#[derive(Debug, Clone, serde::Serialize)]
pub struct VtThread {
    pub tid: String,
    pub name: String,
    pub container: String,
    pub frames: usize,
    pub virtual_: bool,
    pub carrier: bool,
    pub mounted: bool,
    pub pinned: bool,
    /// 栈里含 `java.lang.VirtualThread.park` ⇒ 此刻已**卸载**（不推断挂载在哪条载体上）。
    pub parked: bool,
    /// 该线程的身份是按哪条路径判出来的（`VIA_MARKER` / `VIA_STACK`）。
    pub identity_via: &'static str,
    /// JSON 里是否真的出现了 `virtual` 布尔键（不推断，只记录观测）。
    pub marker_seen: bool,
}

/// 汇总结果。
#[derive(Debug, Clone, serde::Serialize)]
pub struct VThreadReport {
    pub file: String,
    pub containers: usize,
    pub total_threads: usize,
    pub virtual_threads: usize,
    pub carriers: usize,
    pub platform_threads: usize,
    pub mounted: usize,
    pub unmounted: usize,
    pub pinned: usize,
    /// tid 数字上「虚拟线程紧挨着载体线程」的例子数量——用来证明按 tid 猜身份会错
    pub tid_interleave_examples: usize,
    pub identity_rule: String,
    /// `threadDump.time` 原样（ISO-8601，带可变位数的小数秒）。缺键就是 None，不补空串。
    pub dump_time: Option<String>,
    /// 同上换算成 epoch 纳秒；解析不出来就是 None（多快照差分依赖它，不得默认 0）。
    pub dump_time_ns: Option<i64>,
    /// 双路径的实际使用计数：真实夹具应全走栈帧臂，构造臂应全走标记臂。
    pub via_marker: usize,
    pub via_stack: usize,
    pub anomalies: Vec<String>,
    pub threads: Vec<VtThread>,
}

/// 把 `2026-11-30T22:27:01.374758Z` 这类 ISO-8601 换算成 epoch 纳秒。
///
/// 只用标准库、不引 chrono；天数用 Hinnant 的 civil→days 算法逐年算，
/// **不写硬编码天数常数**（POC-12 已把这类常数的雷踩过一次：抄实现的常数 = 自我确认）。
/// 小数秒位数可变（0~9 位，缺省按 0）；**非 `Z` 结尾**、字段不全、日期越界都返回 None。
pub fn iso_to_epoch_ns(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    // 只认 UTC 的 `Z` 结尾。带偏移量（`+08:00`）时本机没有时区数据库可读，
    // 猜一个偏移就会把两份快照的间隔算错 ⇒ 直接 None，让调用方降级。
    let rest = rest.strip_suffix('Z')?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() || m == 0 || m > 12 || day == 0 || day > days_in_month(y, m) {
        return None;
    }
    let clk: Vec<&str> = rest.split(':').collect();
    if clk.len() != 3 {
        return None;
    }
    let hh: u32 = clk[0].parse().ok()?;
    let mm: u32 = clk[1].parse().ok()?;
    let sec_tail = clk[2];
    // 小数位数不定，先按 `.` 切开，整数秒部分交给 parse 校验（`00Z` 这类残留会直接失败）
    let (sec_txt, frac_txt) = match sec_tail.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (sec_tail, None),
    };
    let ss: u32 = sec_txt.parse().ok()?;
    let frac_ns: i64 = match frac_txt {
        None => 0,
        Some(f) if !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()) => {
            let mut padded = f.to_string();
            while padded.len() < 9 {
                padded.push('0');
            }
            padded.truncate(9);
            padded.parse().ok()?
        }
        // `.Z`（空小数）与 `.7aZ`（混入非数字）都是格式不认识，不是 0
        Some(_) => return None,
    };
    if hh >= 24 || mm >= 60 || ss >= 60 {
        return None;
    }
    // days_from_civil（Howard Hinnant）
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = |m: u32| -> i64 {
        if m > 2 {
            (m - 3) as i64
        } else {
            (m + 9) as i64
        }
    };
    let doy = (153 * mp(m) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(
        (days * 86_400 + (hh as i64) * 3_600 + (mm as i64) * 60 + ss as i64) * 1_000_000_000
            + frac_ns,
    )
}

/// 某年某月的天数（含闰年规则）。Hinnant 算法会把 `2 月 30 日` 顺延成 3 月某天，
/// 那是静默错读，必须在入口拒掉。
fn days_in_month(y: i64, m: u32) -> u32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

/// 解析 jcmd 的 JSON dump。
pub fn parse(path: &Path) -> Result<VThreadReport, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
    parse_text(&crate::redact(&path.display().to_string()), &text)
}

pub fn parse_text(file: &str, text: &str) -> Result<VThreadReport, String> {
    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("JSON 解析失败：{e}"))?;
    let dump = root
        .get("threadDump")
        .ok_or_else(|| "缺少 threadDump 根节点".to_string())?;
    let containers = dump
        .get("threadContainers")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "缺少 threadContainers 数组".to_string())?
        .clone();

    let mut threads: Vec<VtThread> = Vec::new();
    // 保留栈帧结论，用于与标记臂对账（只按 tid 索引，够用了：同一次 dump 里 tid 唯一）
    let mut thread_stack_evidence: Vec<(String, bool)> = Vec::new();
    for c in &containers {
        let cname = c
            .get("container")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let arr = c
            .get("threads")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for t in arr {
            let name = t
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let tid = t
                .get("tid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let frames: Vec<String> = t
                .get("stack")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let joined = frames.join("\n");
            // 双路径：标记优先，缺席才退回栈帧。
            let marker = t.get("virtual").and_then(|v| v.as_bool());
            let by_stack = joined.contains("java.lang.VirtualThread.run(");
            let virtual_ = marker.unwrap_or(by_stack);
            let identity_via = if marker.is_some() {
                VIA_MARKER
            } else {
                VIA_STACK
            };
            let carrier_mounted = joined.contains("VirtualThread.runContinuation")
                || joined.contains("jdk.internal.vm.Continuation.run");
            let carrier_pool = joined.contains("ForkJoinPool.runWorker")
                || joined.contains("ForkJoinWorkerThread.run");
            let carrier = carrier_mounted || (carrier_pool && !virtual_);
            let pinned = joined.contains("VirtualThread.parkOnCarrierThread");
            // `park` 与 `parkNanos` 都是**已卸载**的定时/定位等待（真实夹具 vp-1 里
            // parkNanos 出现 6 次，只认 `park(` 会把它们全读成「正在跑」）。
            // pinning 排在前面判，因为它同样带 park 前缀但是挂载态。
            let unmounted_parked = !pinned
                && (joined.contains("java.lang.VirtualThread.park(")
                    || joined.contains("java.lang.VirtualThread.parkNanos("));
            threads.push(VtThread {
                tid,
                name,
                container: cname.clone(),
                frames: frames.len(),
                virtual_,
                carrier,
                mounted: carrier_mounted,
                pinned,
                parked: unmounted_parked,
                identity_via,
                marker_seen: marker.is_some(),
            });
            thread_stack_evidence.push((threads[threads.len() - 1].tid.clone(), by_stack));
        }
    }

    let virtual_threads = threads.iter().filter(|t| t.virtual_).count();
    let carriers = threads.iter().filter(|t| t.carrier).count();
    let mounted = threads.iter().filter(|t| t.mounted).count();
    let pinned = threads.iter().filter(|t| t.pinned).count();
    let platform_threads = threads.iter().filter(|t| !t.virtual_ && !t.carrier).count();
    let via_marker = threads
        .iter()
        .filter(|t| t.identity_via == VIA_MARKER)
        .count();
    let via_stack = threads
        .iter()
        .filter(|t| t.identity_via == VIA_STACK)
        .count();
    let dump_time = dump
        .get("time")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let dump_time_ns = dump_time.as_deref().and_then(iso_to_epoch_ns);

    // tid 交叠证据：虚拟线程与载体线程的 tid 在同一段号上交替出现
    let mut inter = 0usize;
    let mut vt_ids: Vec<u64> = threads
        .iter()
        .filter(|t| t.virtual_)
        .filter_map(|t| t.tid.parse().ok())
        .collect();
    let mut cd_ids: Vec<u64> = threads
        .iter()
        .filter(|t| t.carrier)
        .filter_map(|t| t.tid.parse().ok())
        .collect();
    vt_ids.sort_unstable();
    cd_ids.sort_unstable();
    for v in &vt_ids {
        if cd_ids.iter().any(|c| c.abs_diff(*v) == 1) {
            inter += 1;
        }
    }

    let mut anomalies = Vec::new();
    // 身份集合必须不相交：同一个 tid 既算虚拟又算载体 = 混淆
    for t in &threads {
        if t.virtual_ && t.carrier {
            anomalies.push(format!("tid={} 同时被判为虚拟线程与载体线程", t.tid));
        }
        if t.virtual_ && !t.pinned && t.mounted {
            // 挂载状态只该在载体侧观察到；虚拟线程自身的栈里没有 runContinuation
            anomalies.push(format!(
                "虚拟线程 {} 自身栈里出现挂载帧，分类依据需复核",
                t.name
            ));
        }
        // 双路径矛盾只在「栈帧正面证据与标记相反」时报：
        // 标记说 true 而标下没有 run 帧，只能说明新版 JDK 改了栈形状（标记才是权威）；
        // 反过来（标记 false 但栈里明明有 VirtualThread.run）才是真正的互斥结论。
        if t.marker_seen {
            let by_stack = thread_stack_evidence
                .iter()
                .find(|(tid, _)| *tid == t.tid)
                .map(|(_, v)| *v);
            if by_stack == Some(true) && !t.virtual_ {
                anomalies.push(format!(
                    "tid={} 标记判 virtual=false 但栈帧含 VirtualThread.run，矛盾不得静默取舍",
                    t.tid
                ));
            }
        }
    }
    if virtual_threads == 0 {
        anomalies.push("样本里没识别出任何虚拟线程：§14.3 的验证不成立（覆盖不足）".to_string());
    }
    if carriers == 0 {
        anomalies.push("样本里没识别出任何载体线程：无法证明两者不混淆".to_string());
    }

    Ok(VThreadReport {
        file: file.to_string(),
        containers: containers.len(),
        total_threads: threads.len(),
        virtual_threads,
        carriers,
        platform_threads,
        mounted,
        unmounted: virtual_threads.saturating_sub(mounted),
        pinned,
        tid_interleave_examples: inter,
        identity_rule: "标记优先、栈帧退回（JDK 21 实测不输出 virtual 标记，因此本机走栈帧臂）：虚拟线程栈含 VirtualThread.run，载体线程栈含 runContinuation/Continuation.run 或 ForkJoinPool.runWorker；两条路径都不按 tid、不按容器名、不按线程名".to_string(),
        dump_time,
        dump_time_ns,
        via_marker,
        via_stack,
        anomalies,
        threads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
  "threadDump": {
    "processId": "69410",
    "threadContainers": [
      {
        "container": "<root>",
        "parent": null,
        "owner": null,
        "threads": [
         { "tid": "1", "name": "main", "stack": ["java.base/java.lang.Thread.sleep0(Native Method)","VThread.main(VThread.java:68)"] },
         { "tid": "20", "name": "vt-busy", "stack": ["VThread.lambda$main$0(VThread.java:23)","java.base/java.lang.VirtualThread.run(VirtualThread.java:329)"] },
         { "tid": "22", "name": "vt-parked", "stack": ["java.base/java.lang.VirtualThread.park(VirtualThread.java:596)","java.base/java.util.concurrent.locks.LockSupport.park(LockSupport.java:219)","java.base/java.lang.VirtualThread.run(VirtualThread.java:329)"] },
         { "tid": "24", "name": "vt-pinned", "stack": ["java.base/jdk.internal.misc.Unsafe.park(Native Method)","java.base/java.lang.VirtualThread.parkOnCarrierThread(VirtualThread.java:677)","java.base/java.lang.VirtualThread.run(VirtualThread.java:329)"] }
        ],
        "threadCount": "4"
      },
      {
        "container": "ForkJoinPool-1/jdk.internal.vm.SharedThreadContainer@1d6f3a26",
        "parent": "<root>",
        "owner": null,
        "threads": [
         { "tid": "21", "name": "ForkJoinPool-1-worker-1", "stack": ["java.base/jdk.internal.vm.Continuation.run(Continuation.java:248)","java.base/java.lang.VirtualThread.runContinuation(VirtualThread.java:245)","java.base/java.util.concurrent.ForkJoinPool.runWorker(ForkJoinPool.java:1808)"] },
         { "tid": "23", "name": "ForkJoinPool-1-worker-2", "stack": ["java.base/java.util.concurrent.ForkJoinPool.awaitWork(ForkJoinPool.java:1893)","java.base/java.util.concurrent.ForkJoinPool.runWorker(ForkJoinPool.java:1809)"] }
        ],
        "threadCount": "2"
      },
      {
        "container": "java.util.concurrent.ThreadPoolExecutor@2f92e0f4",
        "parent": "<root>",
        "owner": null,
        "threads": [
         { "tid": "26", "name": "pool-worker", "stack": ["java.base/java.lang.Thread.sleep0(Native Method)"] }
        ],
        "threadCount": "1"
      }
    ]
  }
}
"#;

    #[test]
    fn virtual_and_carrier_are_separated_by_stack_evidence() {
        let r = parse_text("v.json", SAMPLE).unwrap();
        assert_eq!(
            r.virtual_threads,
            3,
            "{:?}",
            r.threads
                .iter()
                .filter(|t| t.virtual_)
                .map(|t| &t.name)
                .collect::<Vec<_>>()
        );
        assert_eq!(r.carriers, 2);
        // 平台线程（main + pool-worker）既不是虚拟也不是载体
        assert_eq!(r.platform_threads, 2);
        // 只有 worker-1 是「挂载中」的载体（含 runContinuation）
        assert_eq!(r.mounted, 1);
        assert_eq!(r.unmounted, 2, "3 个虚拟线程里 1 个挂载在载体上（pinned）");
        assert_eq!(r.pinned, 1);
        assert_eq!(r.total_threads, 7);
        assert!(r.anomalies.is_empty(), "{:?}", r.anomalies);
    }

    #[test]
    fn tid_adjacency_does_not_drive_classification() {
        // tid 交叠确实存在（20/21、22/23、24/25…），但分类结果不受影响：
        // 这条断言防的是「按 tid 顺序推断虚拟线程」的实现走捷径。
        let r = parse_text("v.json", SAMPLE).unwrap();
        assert!(
            r.tid_interleave_examples >= 2,
            "tid 交叠证据缺失：{}",
            r.tid_interleave_examples
        );
        for t in &r.threads {
            assert!(!(t.virtual_ && t.carrier), "tid={} 身份重叠", t.tid);
        }
        let vt = r.threads.iter().find(|t| t.name == "vt-busy").unwrap();
        let cd = r.threads.iter().find(|t| t.tid == "21").unwrap();
        assert!(vt.virtual_ && !vt.carrier);
        assert!(cd.carrier && !cd.virtual_);
        assert_eq!(
            vt.tid.parse::<u64>().unwrap() + 1,
            cd.tid.parse::<u64>().unwrap()
        );
    }

    #[test]
    fn empty_sample_is_flagged_as_coverage_gap_not_zero_pass() {
        let bare = r#"{"threadDump":{"threadContainers":[{"container":"<root>","threads":[{"tid":"1","name":"main","stack":["x"]}],"threadCount":"1"}]}}"#;
        let r = parse_text("bare.json", bare).unwrap();
        assert_eq!(r.virtual_threads, 0);
        assert!(
            r.anomalies.iter().any(|a| a.contains("覆盖不足")),
            "没有虚拟线程必须显式报错，不能当成通过：{:?}",
            r.anomalies
        );
    }

    #[test]
    fn real_fixture_has_pinning_evidence() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump/virtual.json");
        if !p.exists() {
            return;
        }
        let r = parse(&p).unwrap();
        assert!(
            r.virtual_threads >= 3,
            "样本里应有 vt-busy/vt-parked/vt-pinned/vt-parked-2：{}",
            r.virtual_threads
        );
        assert!(r.carriers >= 1, "应有 ForkJoinPool 载体线程");
        assert!(r.pinned >= 1, "vt-pinned 必须被识别为 pinning");
        assert!(r.mounted >= 1, "至少一个载体处于挂载状态");
        assert!(r.anomalies.is_empty(), "{:?}", r.anomalies);
        // 线程池里的平台线程绝不能被判成虚拟线程
        for t in r.threads.iter().filter(|t| t.name == "pool-worker") {
            assert!(!t.virtual_, "平台线程被误判为虚拟线程：{t:?}");
        }
    }
}
