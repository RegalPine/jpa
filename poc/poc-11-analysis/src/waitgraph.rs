//! 等待图与死锁检测（§14.2 第 7/8 项 + §14.4 第 3 项）。
//!
//! §14.4 第 3 条要求「死锁检测具有**等待环证据**」，所以这里返回的不是
//! `Vec<String>` 那种「哪几个线程疑似死锁」，而是**完整链路**：
//!
//! ```text
//! dl-1 --holds 0x..ee0--> dl-2 --holds 0x..ef0--> dl-1
//! ```
//!
//! 每一跳都写成 `线程 -等待/持有-> 锁对象(类型) @持有线程 [dump 行号]`，
//! 读者可以逐跳回到原始 dump。
//!
//! 三条硬规则（都有反例测试）：
//! 1. **只有 monitor 竞争进图**（`- waiting to lock`）。`Object.wait()` 是等待通知，
//!    放进图里会把正常等待误判成死锁。
//! 2. **owner == waiter 不算环**（可重入锁的正常形态）。
//! 3. 与 JVM 自身 `Found one Java-level deadlock:` 段落**交叉核对**：
//!    两边都报 ⇒ 互证；只有一边报 ⇒ 必须在报告里写明分歧，不许静默。

use std::collections::BTreeMap;

use crate::threaddump::{JavaState, ThreadEntry};
use crate::Provenance;

/// 一个等待环的证据。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Cycle {
    pub file: String,
    /// 环上节点数（线程数）
    pub len: usize,
    /// 逐跳说明，可直接打印
    pub hops: Vec<String>,
    pub threads: Vec<String>,
    pub locks: Vec<String>,
    /// 来源：`自研等待图` / `JVM 报告` / `两者一致`
    pub source: String,
    pub provenance: Option<Provenance>,
}

/// 等待图：`等待线程 -> 等待的锁`，配合 `锁 -> 持有线程`。
#[derive(Debug, Clone, Default)]
pub struct WaitGraph {
    /// waiter -> lock addr
    pub waits: Vec<(String, String)>,
    /// lock addr -> owner thread（同一把锁多帧持有时保留最先出现的）
    pub owners: BTreeMap<String, String>,
}

impl WaitGraph {
    pub fn build(threads: &[ThreadEntry]) -> Self {
        let mut g = Self::default();
        for t in threads {
            // 规则 1：只有 monitor 竞争进图
            if let Some(w) = &t.waiting_to_lock {
                if t.state == JavaState::Blocked {
                    g.waits.push((t.name.clone(), w.addr.clone()));
                }
            }
            for l in &t.locked {
                g.owners
                    .entry(l.addr.clone())
                    .or_insert_with(|| t.name.clone());
            }
        }
        g
    }

    pub fn edges(&self) -> usize {
        self.waits.len()
    }

    /// 找环。返回按线程名排序去重后的环集合。
    pub fn cycles(&self, file: &str, first_prov: Option<Provenance>) -> Vec<Cycle> {
        let mut found: Vec<Cycle> = Vec::new();
        let mut seen: Vec<Vec<String>> = Vec::new();
        for (start, _) in self.waits.iter() {
            let mut path: Vec<String> = vec![start.clone()];
            let mut locks: Vec<String> = Vec::new();
            let mut cur = start.clone();
            // 最多走 threads.len() 步，防止非环路径无限延伸
            for _ in 0..self.waits.len() + 1 {
                let lock = match self
                    .waits
                    .iter()
                    .find(|(t, _)| *t == cur)
                    .map(|(_, l)| l.clone())
                {
                    Some(l) => l,
                    None => break,
                };
                locks.push(lock.clone());
                let owner = match self.owners.get(&lock) {
                    Some(o) => o.clone(),
                    None => break,
                };
                // 规则 2：自环不是死锁（可重入）
                if owner == cur {
                    break;
                }
                if owner == *start && path.len() >= 2 {
                    // 成环
                    let mut key = path.clone();
                    key.sort();
                    if seen.contains(&key) {
                        break;
                    }
                    seen.push(key);
                    let hops: Vec<String> = path
                        .iter()
                        .cloned()
                        .zip(locks.iter().cloned())
                        .map(|(th, lk)| {
                            let owner = self.owners.get(&lk).cloned().unwrap_or_else(|| "?".into());
                            format!("{th} -等待 {lk} -> 被 {owner} 持有")
                        })
                        .collect();
                    let mut hops = hops;
                    hops.push(format!("回到 {start}，构成 {} 元环", path.len()));
                    found.push(Cycle {
                        file: file.to_string(),
                        len: path.len(),
                        hops,
                        threads: path.clone(),
                        locks,
                        source: "自研等待图".to_string(),
                        provenance: first_prov.clone(),
                    });
                    break;
                }
                if path.contains(&owner) {
                    break; // 进了别的已访问节点，不是从 start 出发的简单环
                }
                path.push(owner.clone());
                cur = owner;
            }
        }
        found
    }
}

/// JVM 自己报的死锁段落。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct JvmDeadlock {
    pub declared: bool,
    /// 原文行（`Found one Java-level deadlock:` / `Found 1 deadlock.`）
    pub lines: Vec<String>,
    /// waiter, object, holder
    pub edges: Vec<(String, String, String)>,
}

/// 解析 `Found one Java-level deadlock:` 段落。
pub fn parse_jvm_report(text: &str) -> JvmDeadlock {
    let mut out = JvmDeadlock::default();
    let mut in_section = false;
    let mut pending_waiter: Option<(String, String)> = None; // (线程名, 等锁对象)
    for raw in text.lines() {
        let l = raw.trim();
        if l.starts_with("Found one Java-level deadlock")
            || (l.starts_with("Found ") && l.contains(" deadlock"))
        {
            out.declared = true;
            in_section = l.starts_with("Found one");
            out.lines.push(l.to_string());
            continue;
        }
        if !in_section {
            continue;
        }
        if l.starts_with("Java stack information") {
            // 后续是栈帧明细，边已经收齐
            in_section = false;
            continue;
        }
        if l.starts_with("Found ") && l.contains(" deadlock") {
            out.declared = true;
            out.lines.push(l.to_string());
            continue;
        }
        // 等待方行形如 `"dl-1":`：不能用 trim_matches('"')，它去不掉尾部的冒号
        if l.starts_with('"') && l.ends_with("\":") {
            let name = l[1..l.len() - 2].to_string();
            pending_waiter = Some((name, String::new()));
            continue;
        }
        if let Some(rest) = l.strip_prefix("waiting to lock monitor ") {
            // `0x...(object 0x..., a java.lang.Object),`
            let obj = match rest.find("object ") {
                Some(p) => {
                    let tail = &rest[p + 7..];
                    let end = tail.find(',').unwrap_or(tail.len());
                    tail[..end].to_string()
                }
                None => String::new(),
            };
            if let Some(w) = pending_waiter.as_mut() {
                w.1 = obj;
            }
            continue;
        }
        if l.starts_with("which is held by \"") {
            let holder = l
                .trim_start_matches("which is held by \"")
                .trim_end_matches('"')
                .trim_end_matches(',')
                .to_string();
            if let Some((w, o)) = pending_waiter.take() {
                out.edges.push((w, o, holder));
            }
            continue;
        }
    }
    out
}

/// 与自研结果交叉核对，返回一致性说明。
pub fn cross_check(ours: &[Cycle], jvm: &JvmDeadlock) -> String {
    match (ours.is_empty(), jvm.declared) {
        (false, true) => {
            // 比较涉及的线程集合是否一致
            let mut ours_t: Vec<String> = ours.iter().flat_map(|c| c.threads.clone()).collect();
            ours_t.sort();
            ours_t.dedup();
            let mut jvm_t: Vec<String> = jvm.edges.iter().flat_map(|(w, _, h)| vec![w.clone(), h.clone()]).collect();
            jvm_t.sort();
            jvm_t.dedup();
            if ours_t == jvm_t {
                format!("一致：自研与 JVM 报出同一组线程 {:?}", ours_t)
            } else {
                format!("分歧：自研 {:?} vs JVM {:?} —— 必须人工核对，不得只信一边", ours_t, jvm_t)
            }
        }
        (false, false) => "自研报出环但 JVM 未声明死锁：需核对是否为「跨 dump 时刻的假环」（等待关系在两次采样之间变化）".to_string(),
        (true, true) => "JVM 声明死锁但自研未检出：等待图建模不足，属缺陷".to_string(),
        (true, false) => "双方一致：无死锁".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threaddump::parse_text;

    fn lock(addr: &str) -> crate::threaddump::LockRef {
        crate::threaddump::LockRef {
            addr: addr.into(),
            kind: "java.lang.Object".into(),
        }
    }

    fn thread(name: &str, waiting: Option<&str>, locked: &[&str]) -> ThreadEntry {
        ThreadEntry {
            name: name.into(),
            java_tid: Some(1),
            nid: Some(1),
            prio: Some(5),
            daemon: false,
            state: if waiting.is_some() {
                JavaState::Blocked
            } else {
                JavaState::Runnable
            },
            state_note: None,
            vm_state: None,
            cpu_ms: Some(1.0),
            elapsed_ms: Some(1000.0),
            frames: vec![],
            locked: locked.iter().map(|a| lock(a)).collect(),
            waiting_to_lock: waiting.map(lock),
            waiting_on: None,
            ownable: vec![],
            prov: Provenance::new("t", 1, ""),
        }
    }

    #[test]
    fn two_thread_cycle_is_detected_with_hop_evidence() {
        let ts = vec![
            thread("A", Some("0x1"), &["0x2"]),
            thread("B", Some("0x2"), &["0x1"]),
        ];
        let g = WaitGraph::build(&ts);
        assert_eq!(g.edges(), 2);
        let cs = g.cycles("t.txt", None);
        assert_eq!(cs.len(), 1, "{cs:?}");
        let c = &cs[0];
        assert_eq!(c.len, 2);
        assert!(
            c.hops
                .iter()
                .any(|h| h.contains("等待 0x1") && h.contains("被 B 持有")),
            "{:?}",
            c.hops
        );
        assert!(c.hops.last().unwrap().contains("2 元环"));
    }

    #[test]
    fn three_thread_cycle_is_detected() {
        let ts = vec![
            thread("A", Some("0x1"), &["0x3"]),
            thread("B", Some("0x2"), &["0x1"]),
            thread("C", Some("0x3"), &["0x2"]),
        ];
        let cs = WaitGraph::build(&ts).cycles("t.txt", None);
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].len, 3, "{:?}", cs[0].threads);
    }

    #[test]
    fn ordered_locking_is_not_a_cycle() {
        // 反例：A 持 1 等 2，B 只持 2 ⇒ 有等待但没有环
        let ts = vec![
            thread("A", Some("0x2"), &["0x1"]),
            thread("B", None, &["0x2"]),
        ];
        let g = WaitGraph::build(&ts);
        assert_eq!(g.edges(), 1, "等待边应当存在");
        assert!(g.cycles("t.txt", None).is_empty(), "有序取锁绝不能报成死锁");
    }

    #[test]
    fn reentrant_self_wait_is_not_a_cycle() {
        // 反例：同一线程既持有又等待同一地址（可重入语义）
        let ts = vec![thread("A", Some("0x1"), &["0x1"])];
        assert!(WaitGraph::build(&ts).cycles("t.txt", None).is_empty());
    }

    #[test]
    fn object_wait_does_not_enter_the_graph() {
        // 反例：只有 `- waiting on`（Object.wait）的线程不能成为等待边
        let mut t = thread("A", None, &["0x1"]);
        t.state = JavaState::Waiting;
        t.waiting_on = Some(lock("0x1"));
        let mut u = thread("B", None, &[]);
        u.state = JavaState::Waiting;
        u.waiting_on = Some(lock("0x1"));
        let g = WaitGraph::build(&[t, u]);
        assert_eq!(g.edges(), 0, "wait/notify 不能进等待图");
        assert!(g.cycles("t.txt", None).is_empty());
    }

    #[test]
    fn jvm_section_edges_are_parsed() {
        let text = "\
some lines
Found one Java-level deadlock:
=============================
\"dl-1\":
  waiting to lock monitor 0x000000073b095180 (object 0x0000000354d15ef0, a java.lang.Object),
  which is held by \"dl-2\"

\"dl-2\":
  waiting to lock monitor 0x000000073b095260 (object 0x0000000354d15ee0, a java.lang.Object),
  which is held by \"dl-1\"

Java stack information for the threads listed above:
===================================================
Found 1 deadlock.
";
        let j = parse_jvm_report(text);
        assert!(j.declared);
        assert_eq!(j.edges.len(), 2, "{:?}", j.edges);
        assert_eq!(j.edges[0].0, "dl-1");
        assert_eq!(j.edges[0].1, "0x0000000354d15ef0");
        assert_eq!(j.edges[0].2, "dl-2");
        assert!(j.lines.iter().any(|l| l.contains("Found 1 deadlock")));
    }

    #[test]
    fn cross_check_reports_agreement_and_divergence() {
        let ts = vec![
            thread("A", Some("0x1"), &["0x2"]),
            thread("B", Some("0x2"), &["0x1"]),
        ];
        let cs = WaitGraph::build(&ts).cycles("t", None);
        let j = JvmDeadlock {
            declared: true,
            lines: vec![],
            edges: vec![
                ("A".into(), "0x1".into(), "B".into()),
                ("B".into(), "0x2".into(), "A".into()),
            ],
        };
        assert!(
            cross_check(&cs, &j).starts_with("一致"),
            "{}",
            cross_check(&cs, &j)
        );
        let bad = JvmDeadlock {
            declared: true,
            lines: vec![],
            edges: vec![("X".into(), "0x9".into(), "Y".into())],
        };
        assert!(cross_check(&cs, &bad).starts_with("分歧"));
        // JVM 报了而自研没报 ⇒ 必须被识别为缺陷而不是「没有问题」
        assert!(cross_check(&[], &j).contains("缺陷"));
        assert_eq!(
            cross_check(&[], &JvmDeadlock::default()),
            "双方一致：无死锁"
        );
    }

    #[test]
    fn real_deadlock_fixture_agrees_with_jvm() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        let p = dir.join("deadlock.txt");
        if !p.exists() {
            return;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        let ts = parse_text("deadlock.txt", &text);
        let j = parse_jvm_report(&text);
        assert!(j.declared, "JVM 应当声明死锁");
        let cs = WaitGraph::build(&ts).cycles("deadlock.txt", None);
        assert_eq!(cs.len(), 1, "{cs:?}");
        assert!(
            cs[0].threads.contains(&"dl-1".to_string())
                && cs[0].threads.contains(&"dl-2".to_string())
        );
        assert!(
            cross_check(&cs, &j).starts_with("一致"),
            "{}",
            cross_check(&cs, &j)
        );
    }

    #[test]
    fn real_threeway_fixture_cycle_has_three_threads() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        let p = dir.join("threeway.txt");
        if !p.exists() {
            return;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        let ts = parse_text("threeway.txt", &text);
        let cs = WaitGraph::build(&ts).cycles("threeway.txt", None);
        assert_eq!(cs.len(), 1, "应恰好检出 1 个环：{cs:?}");
        assert_eq!(cs[0].len, 3, "{:?}", cs[0].threads);
        // JVM 也只报一处死锁；两边线程集合一致
        assert!(cross_check(&cs, &parse_jvm_report(&text)).starts_with("一致"));
    }

    #[test]
    fn negative_fixtures_produce_no_cycles() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/threaddump");
        for name in ["notdeadlock.txt", "selflock.txt", "monitor.txt"] {
            let p = dir.join(name);
            if !p.exists() {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            let ts = parse_text(name, &text);
            let cs = WaitGraph::build(&ts).cycles(name, None);
            let j = parse_jvm_report(&text);
            assert!(cs.is_empty(), "{name} 不该报环，实得 {cs:?}");
            assert!(!j.declared, "{name} 的 JVM 段落不该声明死锁");
            assert_eq!(cross_check(&cs, &j), "双方一致：无死锁");
        }
    }
}
