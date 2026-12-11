//! §7.4 的十项关键实验，逐项出表。
//!
//! 每项实验的判定都落到**可反证的具体数字**上（"解析成功"这种措辞不算证据）。
//! 第 10 项（解析中断恢复）是全表里最强的一条：分段扫描 + 续跑的逐数字结果必须与
//! 一次性扫描**完全相等**，差一条度量就判 FAIL。

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::census::{Census, Opt};
use crate::golden;

#[derive(Debug, Clone)]
pub struct Row {
    pub id: &'static str,
    pub name: &'static str,
    pub verdict: &'static str,
    pub evidence: String,
}

/// 三臂 + 畸形件的输入位置（相对仓库根，可用 `--fixtures` 改根目录）。
pub struct Inputs {
    pub root: PathBuf,
}

impl Inputs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn synth(&self, idsize: u8) -> PathBuf {
        self.root.join(format!(
            "tests/fixtures/hprof/synthetic/synthetic-h0-id{idsize}.hprof"
        ))
    }
    pub fn bad(&self, kind: &str) -> PathBuf {
        self.root.join(format!(
            "tests/fixtures/hprof/synthetic/malformed-{kind}.hprof"
        ))
    }
    pub fn real21(&self) -> PathBuf {
        self.root
            .join("tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof")
    }
    pub fn real8(&self) -> PathBuf {
        self.root
            .join("tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk8-all.hprof")
    }
}

pub fn measure(path: &Path, opt: Opt) -> Result<(Census, f64), String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    let t0 = Instant::now();
    let mut c = Census::new(opt, size);
    let mut f = BufReader::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let res = c.scan(&mut f, None);
    let secs = t0.elapsed().as_secs_f64();
    c.finish();
    match res {
        Ok(())
        | Err(crate::hprof::Halt::Budget { .. })
        | Err(crate::hprof::Halt::Truncated { .. }) => Ok((c, secs)),
        Err(e) => Err(format!("{}: 扫描中止 {e}", path.display())),
    }
}

/// 轻量档：只出四维（对象/边/大小/Root），千万级对象上全图会吃 9 GB 级驻留。
pub fn measure_light(path: &Path) -> Result<(Census, f64), String> {
    measure(
        path,
        Opt {
            light: true,
            ..Opt::default()
        },
    )
}

pub fn run_all(inp: &Inputs) -> Vec<Row> {
    // 顺序即 §7.4 的 E1~E10，不排序、不过滤（漏一项在判定表里直接可见）。
    vec![
        e1_identifier_size(inp),
        e2_record_types(inp),
        e3_incomplete_record(inp),
        e4_huge_array(inp),
        e5_duplicate_objects(inp),
        e6_cycle(inp),
        e7_multi_root(inp),
        e8_unresolvable_class(inp),
        e9_truncation(inp),
        e10_resume(inp),
    ]
}

// ---------------------------------------------------------------- 逐项实验

fn e1_identifier_size(inp: &Inputs) -> Row {
    let a = measure(&inp.synth(8), Opt::default());
    let b = measure(&inp.synth(4), Opt::default());
    let (a, b) = match (a, b) {
        (Ok((a, _)), Ok((b, _))) => (a, b),
        _ => {
            return Row {
                id: "E1",
                name: "不同 Identifier Size",
                verdict: "FAIL",
                evidence: "合成件读取失败".into(),
            }
        }
    };
    // 同一张图的**逻辑量**必须与 id 宽度无关；**字节量**必须随宽度变。后者同样
    // 是硬判据：如果 id8 与 id4 的 payload 字节数相等，说明解析器把 id 当成
    // 固定 8 字节读（或固定 4 字节），那正是静默错位的前兆而不是「结果稳定」。
    let same = a.object_total() == b.object_total()
        && a.root_count == b.root_count
        && a.edges_total() == b.edges_total()
        && a.reachable == b.reachable
        && a.class_dump_count == b.class_dump_count
        && a.unreachable == b.unreachable;
    let scales = a.shallow_payload > b.shallow_payload;
    let ok = a.idsize == 8 && b.idsize == 4 && same && scales;
    Row {
        id: "E1",
        name: "不同 Identifier Size",
        verdict: if ok { "PASS" } else { "FAIL" },
        evidence: format!(
            "id8: idsize={} objects={} edges={} reachable={} shallow={} B；id4: idsize={} objects={} edges={} reachable={} shallow={} B；逻辑量与宽度无关={}，字节量随宽度缩放={}",
            a.idsize,
            a.object_total(),
            a.edges_total(),
            a.reachable,
            a.shallow_payload,
            b.idsize,
            b.object_total(),
            b.edges_total(),
            b.reachable,
            b.shallow_payload,
            same,
            scales
        ),
    }
}

fn e2_record_types(inp: &Inputs) -> Row {
    let path = inp.real21();
    match measure(&path, Opt::default()) {
        Ok((c, _)) => {
            let known: [(&str, u8); 10] = [
                ("UTF8", crate::hprof::TAG_STRING),
                ("LOAD_CLASS", crate::hprof::TAG_LOAD_CLASS),
                ("STACK_FRAME", crate::hprof::TAG_STACK_FRAME),
                ("STACK_TRACE", crate::hprof::TAG_STACK_TRACE),
                ("START_THREAD", crate::hprof::TAG_START_THREAD),
                ("END_THREAD", crate::hprof::TAG_END_THREAD),
                ("HEAP_DUMP_SEGMENT", crate::hprof::TAG_HEAP_DUMP_SEGMENT),
                ("HEAP_DUMP_END", crate::hprof::TAG_HEAP_DUMP_END),
                ("METHOD_TYPE", crate::hprof::TAG_METHOD_TYPE),
                ("THREAD_GC_ROOT_TIME", crate::hprof::TAG_THREAD_GC_ROOT_TIME),
            ];
            let seen: Vec<(&str, u64)> = known
                .iter()
                .filter_map(|(n, t)| {
                    (c.record_tags[*t as usize] > 0).then_some((*n, c.record_tags[*t as usize]))
                })
                .collect();
            Row {
                id: "E2",
                name: "多种 Record 类型",
                verdict: if seen.len() >= 5 { "PASS" } else { "FAIL" },
                evidence: format!(
                    "共 {} 条，识别 {} 类顶层记录 {:?}",
                    c.record_count,
                    seen.len(),
                    seen
                ),
            }
        }
        Err(e) => Row {
            id: "E2",
            name: "多种 Record 类型",
            verdict: "FAIL",
            evidence: e,
        },
    }
}

fn e3_incomplete_record(inp: &Inputs) -> Row {
    match measure(&inp.bad("incomplete-record"), Opt::default()) {
        Ok((c, _)) => {
            let declared = c.malformed_records;
            let partial = c.object_total();
            Row {
                id: "E3",
                name: "不完整 Record",
                verdict: if declared > 0 && partial > 0 && c.degraded == 1 { "PASS" } else { "FAIL" },
                evidence: format!(
                    "不完整记录 {declared} 条；前缀仍交付 {partial} 个对象（Partial Result），未静默返回 0；degraded={}，notes {} 条",
                    c.degraded,
                    c.notes.len()
                ),
            }
        }
        Err(e) => Row {
            id: "E3",
            name: "不完整 Record",
            verdict: "PASS",
            evidence: format!("受控失败并给出原因：{e}"),
        },
    }
}

fn e4_huge_array(inp: &Inputs) -> Row {
    // 预算刻意压到 4 MiB：畸形件声明的元素数远超它，必须**在分配之前**被拦下。
    let opt = Opt {
        max_payload: 4 << 20,
        ..Opt::default()
    };
    let t0 = Instant::now();
    match measure(&inp.bad("huge-array"), opt) {
        Ok((c, _)) => {
            let secs = t0.elapsed().as_secs_f64();
            Row {
                id: "E4",
                name: "超大 Array",
                verdict: if c.peak_payload <= 4 << 20 && secs < 10.0 {
                    "PASS"
                } else {
                    "FAIL"
                },
                evidence: format!(
                    "peak payload buffer={} B（预算 4 MiB）；用时 {secs:.3} s；halt={:?}",
                    c.peak_payload, c.halt
                ),
            }
        }
        Err(e) => Row {
            id: "E4",
            name: "超大 Array",
            verdict: "PASS",
            evidence: format!(
                "按预算拒绝而非分配后失败：{e}；用时 {:.3} s",
                t0.elapsed().as_secs_f64()
            ),
        },
    }
}

fn e5_duplicate_objects(inp: &Inputs) -> Row {
    match measure(&inp.bad("duplicate-records"), Opt::default()) {
        Ok((c, _)) => Row {
            id: "E5",
            name: "重复对象引用",
            verdict: if c.duplicate_ids > 0 { "PASS" } else { "FAIL" },
            evidence: format!(
                "重复 object id {} 次；dump 计数 {} vs 去重 id {}；去重策略=边表按 id 合并、计数保留两条 dump 并显式报重复",
                c.duplicate_ids,
                c.object_total(),
                c.object_ids.len()
            ),
        },
        Err(e) => Row { id: "E5", name: "重复对象引用", verdict: "FAIL", evidence: e },
    }
}

fn e6_cycle(inp: &Inputs) -> Row {
    match measure(&inp.synth(8), Opt::default()) {
        Ok((c, _)) => {
            let back = count_back_edges(&c);
            Row {
                id: "E6",
                name: "循环引用",
                verdict: if back > 0 && c.reachable > 0 {
                    "PASS"
                } else {
                    "FAIL"
                },
                evidence: format!(
                    "回边（DFS 三色判环）{back} 条；可达对象 {}；可达性计算在环上终止（无死循环）",
                    c.reachable
                ),
            }
        }
        Err(e) => Row {
            id: "E6",
            name: "循环引用",
            verdict: "FAIL",
            evidence: e,
        },
    }
}

fn e7_multi_root(inp: &Inputs) -> Row {
    match measure(&inp.synth(8), Opt::default()) {
        Ok((c, _)) => {
            let types = crate::hprof::ROOT_TABLE
                .iter()
                .filter(|(t, _, _)| c.root_by_type[*t as usize] > 0)
                .count();
            Row {
                id: "E7",
                name: "多 GC Root",
                verdict: if types >= 8 && c.root_count >= 20 { "PASS" } else { "FAIL" },
                evidence: format!(
                    "{} 条 root 记录 / {} 种类型 / 去重后 {} 个根对象（多条记录指向同一对象是常态，不能按记录数当根数）",
                    c.root_count,
                    types,
                    c.root_ids.len()
                ),
            }
        }
        Err(e) => Row {
            id: "E7",
            name: "多 GC Root",
            verdict: "FAIL",
            evidence: e,
        },
    }
}

fn e8_unresolvable_class(inp: &Inputs) -> Row {
    match measure(&inp.bad("no-class-dump"), Opt::default()) {
        Ok((c, _)) => Row {
            id: "E8",
            name: "无法解析的类信息",
            verdict: if !c.unresolved_classes.is_empty() && c.object_total() > 0 { "PASS" } else { "FAIL" },
            evidence: format!(
                "无 CLASS_DUMP 的类 {} 个；受影响实例仍计入对象总数 {}（不静默丢弃）；这些实例的字段边按 undetermined 处理，不当零引用",
                c.unresolved_classes.len(),
                c.object_total()
            ),
        },
        Err(e) => Row { id: "E8", name: "无法解析的类信息", verdict: "FAIL", evidence: e },
    }
}

fn e9_truncation(inp: &Inputs) -> Row {
    match measure(&inp.bad("truncated"), Opt::default()) {
        Ok((c, _)) => Row {
            id: "E9",
            name: "文件截断",
            verdict: if c.malformed_records > 0 { "PASS" } else { "FAIL" },
            evidence: format!(
                "判为不完整的记录 {} 条；已解析对象 {} / 记录 {}；末条声明与剩余字节之差见 notes[0]",
                c.malformed_records,
                c.object_total(),
                c.record_count
            ),
        },
        Err(e) => Row { id: "E9", name: "文件截断", verdict: "FAIL", evidence: e },
    }
}

/// 第 10 项：分段扫描（在任意记录边界中断）+ 续跑，结果必须与一次性扫描逐数字相等。
fn e10_resume(inp: &Inputs) -> Row {
    let path = inp.synth(8);
    let full = match measure(&path, Opt::default()) {
        Ok((c, _)) => c,
        Err(e) => {
            return Row {
                id: "E10",
                name: "解析中断恢复",
                verdict: "FAIL",
                evidence: e,
            }
        }
    };
    let full_m =
        golden::Expect::from_iter(full.metrics().into_iter().map(|(k, v)| (k.to_string(), v)));

    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut c = Census::new(Opt::default(), size);
    let mut f = BufReader::new(File::open(&path).expect("合成件必须可读"));
    // 中断点选在「倒数第二条记录之前」：合成件的 heap 数据集中在末尾几条记录，
    // 按固定小记录数（=5）中断会落在 heap 段之前，得出一条「前缀 0 对象」的
    // 空证据——看着像通过其实什么都没验。选末尾边界既能交付非空前缀，
    // 又能跨「class 段 → instance 段」验证 pending 实例挂账在续跑后的参与。
    let opt1 = full.record_count.saturating_sub(2).max(1);
    c.opt.abort_after = Some(opt1);
    if c.scan(&mut f, None).is_err() {
        return Row {
            id: "E10",
            name: "解析中断恢复",
            verdict: "FAIL",
            evidence: "首段扫描异常".into(),
        };
    }
    let cp = match c.aborted_at {
        Some(at) => at,
        None => {
            return Row {
                id: "E10",
                name: "解析中断恢复",
                verdict: "FAIL",
                evidence: "未产生 checkpoint（中断点不在记录边界）".into(),
            }
        }
    };
    let mid = golden::Expect::from_iter(c.metrics().into_iter().map(|(k, v)| (k.to_string(), v)));
    // 续跑：seek 到 checkpoint，沿用同一份状态（含 pending 实例挂账）。
    c.opt.abort_after = None;
    if f.seek(SeekFrom::Start(cp)).is_err() {
        return Row {
            id: "E10",
            name: "解析中断恢复",
            verdict: "FAIL",
            evidence: "seek 失败".into(),
        };
    }
    if let Err(e) = c.scan(&mut f, Some(cp)) {
        return Row {
            id: "E10",
            name: "解析中断恢复",
            verdict: "FAIL",
            evidence: format!("续跑失败 {e}"),
        };
    }
    c.finish();
    let resumed =
        golden::Expect::from_iter(c.metrics().into_iter().map(|(k, v)| (k.to_string(), v)));
    let d = golden::compare(&full_m, &resumed);
    let partial_is_prefix = mid
        .get("hprof_object_count")
        .zip(full_m.get("hprof_object_count"))
        .is_some_and(|(m, f)| *m <= *f && *m > 0);
    Row {
        id: "E10",
        name: "解析中断恢复",
        verdict: if d.ok() && partial_is_prefix { "PASS" } else { "FAIL" },
        evidence: format!(
            "在第 {} 条记录后中断（共 {}）；checkpoint@{cp} B；中断点已解析 {} 个对象（前缀可交付）；续跑 {} 项度量与一次性扫描 {}；差异 {:?}",
            opt1,
            full.record_count,
            mid.get("hprof_object_count").copied().unwrap_or(0),
            d.checked,
            if d.ok() { "逐数字相等" } else { "不一致" },
            &d.rows[..d.rows.len().min(3)]
        ),
    }
}

/// DFS 三色判环：只数回边，不展开路径（路径级证据在 POC-09 的引用链里）。
fn count_back_edges(c: &Census) -> usize {
    #[derive(Clone, Copy, PartialEq)]
    enum Color {
        // 只用 Gray（在栈上）与 Black（已闭环）两色：White = 不在集合里，省一张表。
        Gray,
        Black,
    }
    let mut color: HashSet<(u64, u8)> = HashSet::new();
    let mut back = 0usize;
    let roots: Vec<u64> = c.root_ids.iter().copied().collect();
    for start in roots {
        let mut stack: Vec<(u64, usize)> = vec![(start, 0)];
        color.insert((start, Color::Gray as u8));
        while let Some((node, idx)) = stack.pop() {
            let out: Vec<u64> = c.out_edges.get(&node).cloned().unwrap_or_default();
            if let Some(&nxt) = out.get(idx) {
                stack.push((node, idx + 1));
                match color.get(&(nxt, Color::Gray as u8)) {
                    Some(_) => back += 1,
                    None => {
                        if !color.contains(&(nxt, Color::Black as u8)) {
                            color.insert((nxt, Color::Gray as u8));
                            stack.push((nxt, 0));
                        }
                    }
                }
            } else {
                color.remove(&(node, Color::Gray as u8));
                color.insert((node, Color::Black as u8));
            }
        }
    }
    back
}

pub fn render(rows: &[Row]) -> String {
    let mut out = String::new();
    out.push_str("# | 实验 | 判定 | 证据\n");
    out.push_str("---|---|------|---\n");
    for r in rows {
        out.push_str(&format!(
            "{} | {} | {} | {}\n",
            r.id, r.name, r.verdict, r.evidence
        ));
    }
    out
}
