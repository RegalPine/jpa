//! POC-04：HPROF 文件解析验证（JPA-09-004 §7）。
//!
//! 三臂输入（裁定 §2）：① 合成 HPROF（真值内生）② JDK 21 真实 dump ③ JDK 8 x86_64
//! 真实 dump（identifier size 差异）。Rust 臂与 `tests/fixtures/scripts/hprof-census.py`
//! 是**独立第二实现**，逐数字对账才有意义——同源翻译不构成验证。
//!
//! 本 crate 不引 `jpa-*`（JPA-09-005 §4.1），结论固化后按计划 Stage 3.1 迁移到
//! `crates/parser-hprof`。

pub mod census;
pub mod conditions;
pub mod experiments;
pub mod facets;
pub mod golden;
pub mod hprof;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use census::{Census, Opt};
use conditions::Arm;
use golden::{compare, compare_arms, load_expected, load_metrics, load_roots_by_type, Diff};

/// 参与对照的样本：(标签, dump 路径, census 度量文件, 是否 light)。
pub fn samples(root: &Path, with_scale: bool) -> Vec<(String, PathBuf, PathBuf, bool)> {
    let mut v = vec![
        (
            "GD-P10/jdk21-all".to_string(),
            root.join("tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof"),
            root.join("tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/census-jdk21-all-metrics.txt"),
            false,
        ),
        (
            "GD-P10/jdk8-all".to_string(),
            root.join("tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk8-all.hprof"),
            root.join("tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/census-jdk8-all-metrics.txt"),
            false,
        ),
        (
            "GD-P11/jdk21-all".to_string(),
            root.join("tests/fixtures/hprof/GD-P11-jdk21-macos-aarch64-medium/raw/heap-jdk21-all.hprof"),
            root.join("tests/fixtures/hprof/GD-P11-jdk21-macos-aarch64-medium/raw/census-jdk21-all-metrics.txt"),
            false,
        ),
    ];
    if with_scale {
        for (lvl, light) in [("h2", false), ("h3", true), ("h4", true)] {
            v.push((
                format!("POC-04-scale-{lvl}"),
                root.join(format!(
                    "tests/fixtures/hprof/POC-04-scale-{lvl}/raw/heap-jdk21-default.hprof"
                )),
                root.join(format!(
                    "tests/fixtures/hprof/POC-04-scale-{lvl}/raw/census-jdk21-default-metrics.txt"
                )),
                light,
            ));
        }
    }
    v
}

pub struct Summary {
    pub console: String,
    pub json: String,
    pub failed: usize,
    pub not_run: usize,
    pub rows_checked: usize,
    pub rows_diff: usize,
}

pub fn run(root: &Path, with_scale: bool, top: usize) -> Result<Summary, String> {
    let inp = experiments::Inputs::new(root);
    let mut out = String::new();
    let mut failed = 0usize;
    let mut not_run = 0usize;

    out.push_str(&format!(
        "POC-04 HPROF 解析验证｜仓库根 {}\n\n",
        root.display()
    ));

    // ── 臂 ①：合成件（真值内生）
    let synth_path = inp.synth(8);
    let synth = match experiments::measure(&synth_path, Opt::default()) {
        Ok((c, secs)) => {
            out.push_str(&format!(
                "臂① 合成件 {}：{} 对象 / {} 边 / {} root / 可达 {} / 用时 {:.3} s\n",
                synth_path.display(),
                c.object_total(),
                c.edges_total(),
                c.root_count,
                c.reachable,
                secs
            ));
            Some(c)
        }
        Err(e) => {
            out.push_str(&format!("臂① 合成件缺失：{e}\n"));
            not_run += 1;
            None
        }
    };

    let golden8 = root.join("tests/golden/memory/synthetic-h0-id8.expected.yaml");
    let diff_expected: Option<Diff> = match (&synth, load_expected(&golden8)) {
        (Some(c), Ok(exp)) => Some(compare(&exp, &metric_map(c))),
        (Some(_), Err(e)) => {
            out.push_str(&format!("! golden 装载失败：{e}\n"));
            failed += 1;
            None
        }
        _ => None,
    };
    let diff_roots: Option<Diff> = match (&synth, load_roots_by_type(&golden8)) {
        (Some(c), Ok(exp)) if !exp.is_empty() => Some(compare(&exp, &metric_map(c))),
        _ => None,
    };

    // ── 臂 ②③：真实 dump，与 Python census 逐数字对照
    let mut arms: Vec<Arm> = Vec::new();
    for (label, dump, metrics, light) in samples(root, with_scale) {
        if !dump.exists() || !metrics.exists() {
            out.push_str(&format!("○ {label}：夹具或 census 产物缺失，记 NOT_RUN\n"));
            arms.push(Arm {
                label,
                census: Census::new(Opt::default(), 0),
                diff: Diff::default(),
                arm_only: Vec::new(),
                golden_only: Vec::new(),
                present: false,
            });
            not_run += 1;
            continue;
        }
        let opt = Opt {
            light,
            ..Opt::default()
        };
        match experiments::measure(&dump, opt) {
            Ok((c, secs)) => {
                let py = load_metrics(&metrics)?;
                let mine = metric_map(&c);
                let d = compare_arms(&py, &mine);
                let (only_mine, only_py) = golden::key_symmetric_difference(&mine, &py);
                out.push_str(&format!(
                    "{} {label}：{} 对象 / {} 边 / {} root / 记录 {} 条 / 峰值缓冲 {} B / 用时 {:.2} s｜两臂交集 {} 项，差异 {} 项\n",
                    if d.ok() { "✓" } else { "✗" },
                    c.object_total(),
                    c.edges_total(),
                    c.root_count,
                    c.record_count,
                    c.peak_payload,
                    secs,
                    d.checked,
                    d.rows.len()
                ));
                for (k, want, got) in d.rows.iter().take(8) {
                    out.push_str(&format!("    差异 {k}: census={want} rust={got}\n"));
                }
                if !only_py.is_empty() {
                    out.push_str(&format!(
                        "    census 侧独有键（本实现未产出）{} 个：{:?}\n",
                        only_py.len(),
                        only_py
                    ));
                }
                if !only_mine.is_empty() {
                    out.push_str(&format!(
                        "    rust 侧独有键（不参与交集对账）{} 个：{:?}\n",
                        only_mine.len(),
                        only_mine
                    ));
                }
                if !d.ok() {
                    failed += 1;
                }
                arms.push(Arm {
                    label,
                    census: c,
                    diff: d,
                    arm_only: only_mine,
                    golden_only: only_py,
                    present: true,
                });
            }
            Err(e) => {
                out.push_str(&format!("✗ {label}：解析失败 {e}\n"));
                failed += 1;
                arms.push(Arm {
                    label,
                    census: Census::new(Opt::default(), 0),
                    diff: Diff::default(),
                    arm_only: Vec::new(),
                    golden_only: Vec::new(),
                    present: false,
                });
            }
        }
    }

    // ── §7.2 十一面
    out.push_str("\n── §7.2 解析面判定（11 面）──\n");
    let facet_src = arms
        .iter()
        .find(|a| a.present)
        .map(|a| &a.census)
        .or(synth.as_ref());
    let facet_rows = match facet_src {
        Some(c) => facets::facets(c),
        None => Vec::new(),
    };
    out.push_str(&facets::render(&facet_rows));
    let fs = facets::summarize(&facet_rows);
    out.push_str(&format!(
        "\nFACETS_TOTAL={} FACETS_NOT_PASS={} DEGRADED={} FAIL={} NOT_MEASURED={}\n",
        fs.total, fs.not_pass, fs.degraded, fs.failed, fs.not_measured
    ));
    if fs.total < 11 {
        out.push_str("! 面数不足 11，说明有面未覆盖\n");
        failed += 1;
    }

    // ── §7.4 十项实验
    out.push_str("\n── §7.4 关键实验（10 项）──\n");
    let exp_rows = experiments::run_all(&inp);
    out.push_str(&experiments::render(&exp_rows));
    failed += exp_rows.iter().filter(|r| r.verdict == "FAIL").count();
    not_run += exp_rows.iter().filter(|r| r.verdict == "NOT_RUN").count();

    // ── §7.5 六条通过条件（quality-gate 的探针锚点）
    out.push_str("\n── §7.5 通过条件 ──\n");
    let bundle = conditions::Bundle {
        facets: &facet_rows,
        experiments: &exp_rows,
        synth: synth.as_ref(),
        synth_diff: diff_expected.as_ref(),
        synth_root_diff: diff_roots.as_ref(),
        real: &arms,
    };
    let cond_rows = conditions::judge(&bundle);
    out.push_str(&conditions::render(&cond_rows));
    failed += cond_rows.iter().filter(|r| r.verdict == "FAIL").count();
    not_run += cond_rows.iter().filter(|r| r.verdict == "NOT_RUN").count();

    // ── §7.6 快照约束负例
    out.push_str("\n── §7.6 快照约束负例（REFUSED 即通过）──\n");
    let neg_rows = conditions::prohibitions();
    out.push_str(&conditions::render(&neg_rows));

    // ── §7.3 数据集四维
    out.push_str("\n── §7.3 数据集四维（对象数 / 引用边数 / 文件大小 / Root 数）──\n");
    out.push_str("档 | 样本 | 对象数 | 引用边数 | 文件大小 | Root 数 | 可达性\n");
    out.push_str("---|---|---|---|---|---|---\n");
    out.push_str(&format!(
        "H0 | synthetic-h0-id8 | {} | {} | {} | {} | 已测\n",
        synth.as_ref().map(|c| c.object_total()).unwrap_or(0),
        synth.as_ref().map(|c| c.edges_total()).unwrap_or(0),
        synth.as_ref().map(|c| c.size_bytes).unwrap_or(0),
        synth.as_ref().map(|c| c.root_count).unwrap_or(0)
    ));
    for a in &arms {
        if !a.present {
            continue;
        }
        out.push_str(&format!(
            "{} | {} | {} | {} | {} | {} | {}\n",
            if a.label.contains("GD-P10") {
                if a.label.contains("jdk8") {
                    "H0-跨JDK"
                } else {
                    "H0b"
                }
            } else if a.label.contains("GD-P11") {
                "H1"
            } else if a.label.contains("h2") {
                "H2"
            } else if a.label.contains("h3") {
                "H3"
            } else {
                "H4"
            },
            a.label,
            a.census.object_total(),
            a.census.edges_total(),
            a.census.size_bytes,
            a.census.root_count,
            if a.census.opt.light {
                "light 档未测（不输出 0）"
            } else {
                "已测"
            }
        ));
    }

    // ── 直方图 top-N（与 census --histogram 同排序键，供活体臂三方对照）
    if top > 0 {
        out.push_str(&format!(
            "\n── 类直方图 top-{top}（与 census / jcmd GC.class_histogram 同列）──\n"
        ));
        if let Some(a) = arms.iter().find(|a| a.present) {
            for (name, count, bytes) in a.census.histogram(top) {
                out.push_str(&format!("{name} | {count} | {bytes}\n"));
            }
        }
    }

    let total_diff: usize = arms.iter().map(|a| a.diff.rows.len()).sum();
    let total_checked: usize = arms.iter().map(|a| a.diff.checked).sum();
    out.push_str(&format!(
        "\n汇总：两臂交集对账 {total_checked} 项，差异 {total_diff} 项；FAIL {failed} 项，NOT_RUN {not_run} 项\n"
    ));

    let json = build_json(
        &out,
        failed,
        not_run,
        total_checked,
        total_diff,
        &exp_rows,
        &cond_rows,
        &facet_rows,
        synth.as_ref().map(metric_map).as_ref(),
        &synth_path.to_string_lossy(),
    );
    Ok(Summary {
        console: out,
        json,
        failed,
        not_run,
        rows_checked: total_checked,
        rows_diff: total_diff,
    })
}

fn metric_map(c: &Census) -> golden::Expect {
    c.metrics()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

// ---------------------------------------------------------------- selftest

/// 不依赖任何夹具的内存自检：自己按 JPA-03-007 §3.2–§3.6 写一段最小 HPROF，
/// 再解回来与**构造时已知**的数字逐项对。夹具全部缺席时，这一步仍必须能证明
/// 解析行为（P4 的 21b/22b 同构先例）。
pub fn selftest() -> Summary {
    let bytes = minimal_hprof();
    let mut c = Census::new(Opt::default(), bytes.len() as u64);
    let mut cur = std::io::Cursor::new(&bytes);
    // scan 需要 Read+Seek，Cursor<&[u8]> 两者都有。
    let halt = c.scan(&mut cur, None).err();
    c.finish();
    let truth: Vec<(&str, u64)> = vec![
        ("hprof_identifier_size", 8),
        ("hprof_object_count", 4),
        ("hprof_class_dump_count", 1),
        ("hprof_instance_dump_count", 1),
        ("hprof_object_array_dump_count", 1),
        ("hprof_primitive_array_dump_count", 1),
        ("hprof_root_count", 1),
        ("hprof_root_sticky_class_count", 1),
        ("hprof_reference_edge_count", 3),
        ("hprof_edge_static_field_count", 1),
        ("hprof_edge_instance_field_count", 1),
        ("hprof_edge_object_array_count", 1),
        ("hprof_reachable_object_count", 3),
        ("hprof_unreachable_object_count", 1),
        ("hprof_heap_dump_end_count", 1),
        ("hprof_malformed_record_count", 0),
        ("hprof_malformed_subrecord_count", 0),
        ("hprof_degraded", 0),
    ];
    let mine = metric_map(&c);
    let mut lines = String::new();
    lines.push_str("selftest：内存构造的最小 HPROF（class + static + instance + obj[] + int[] + sticky root）\n");
    lines.push_str("度量 | 构造真值 | Rust 解析 | 判定\n---|---|---|---\n");
    let mut failed = 0usize;
    for (k, v) in &truth {
        let got = mine.get(*k).copied().unwrap_or(u64::MAX);
        let ok = got == *v;
        if !ok {
            failed += 1;
        }
        lines.push_str(&format!(
            "{k} | {v} | {got} | {}\n",
            if ok { "OK" } else { "DIFF" }
        ));
    }
    // 截断件必须在内存里也能受控失败（不 panic、不无限循环）。
    let cut = minimal_truncated();
    let mut t = Census::new(Opt::default(), cut.len() as u64);
    let mut tc = std::io::Cursor::new(&cut);
    let _ = t.scan(&mut tc, None);
    t.finish();
    let trunc_ok = t.malformed_records > 0 && t.degraded == 1;
    lines.push_str(&format!(
        "截断自检 | 声明长度超出字节数 → 判不完整 {} 条，degraded={} | {}\n",
        t.malformed_records,
        t.degraded,
        if trunc_ok { "OK" } else { "DIFF" }
    ));
    if !trunc_ok {
        failed += 1;
    }
    if halt.is_some() {
        lines.push_str(&format!("! 完整件扫描返回中止：{:?}\n", halt));
        failed += 1;
    }
    let facet_rows = facets::facets(&c);
    lines.push_str("\n── §7.2 解析面判定（11 面）──\n");
    lines.push_str(&facets::render(&facet_rows));
    let exps = [experiments::Row {
        id: "E0",
        name: "内存最小件（selftest 专用）",
        verdict: if failed == 0 { "PASS" } else { "FAIL" },
        evidence: format!("{} 项构造真值逐数字对账", truth.len()),
    }];
    lines.push_str("\n── §7.4 关键实验（10 项）──\n");
    lines.push_str(&experiments::render(&exps));
    let bundle = conditions::Bundle {
        facets: &facet_rows,
        experiments: &exps,
        synth: Some(&c),
        synth_diff: None,
        synth_root_diff: None,
        real: &[],
    };
    let mut conds = conditions::judge(&bundle);
    // selftest 没跑外部件，C4/C5/C6 按「本步不适用」给结论，不伪装成 PASS。
    for r in conds.iter_mut().filter(|r| matches!(r.verdict, "NOT_RUN")) {
        r.verdict = "NOT_MEASURED(selftest 不读外部夹具)";
    }
    lines.push_str("\n── §7.5 通过条件 ──\n");
    lines.push_str(&conditions::render(&conds));
    lines.push_str("\n── §7.6 快照约束负例（REFUSED 即通过）──\n");
    let negs = conditions::prohibitions();
    lines.push_str(&conditions::render(&negs));
    // §7.6 的文案级禁令：**判定段**（§7.5 表与汇总）不得出现泄漏断言；§7.6 自己那份
    // 拒答清单必然提到「泄漏」二字，把它算成违反是本检查的假阳性（P5 出口只出
    // LeakCandidate，禁令按 section 生效）。
    let judged = lines.split("── §7.6").next().unwrap_or("");
    let leak_forbidden = judged.contains("存在内存泄漏")
        || judged.contains("确认泄漏")
        || judged.contains("判定为泄漏");
    let refuses_correctly =
        negs.iter().all(|r| r.verdict == "REFUSED") && negs[2].evidence.contains("LeakCandidate");
    lines.push_str(&format!(
        "\n文案禁令：判定段不含泄漏断言 = {}；四条禁令全部 REFUSED 且给出 LeakCandidate 替代出口 = {}\n",
        if leak_forbidden { "违反" } else { "符合" },
        if refuses_correctly { "符合" } else { "违反" }
    ));
    if !refuses_correctly {
        failed += 1;
    }
    if leak_forbidden {
        failed += 1;
    }
    Summary {
        console: lines,
        json: format!("{{\"selftest_failed\": {failed}}}"),
        failed,
        not_run: 0,
        rows_checked: truth.len(),
        rows_diff: failed,
    }
}

fn u4(v: u32) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

fn u8(v: u64) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

fn ident(v: u64) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}

fn record(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend_from_slice(&u4(0));
    v.extend_from_slice(&u4(payload.len() as u32));
    v.extend_from_slice(payload);
    v
}

fn minimal_hprof() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"JAVA PROFILE 1.0.2\0");
    b.extend_from_slice(&u4(8));
    b.extend_from_slice(&u8(1_767_225_600_000));
    // UTF8: id=100 "synth.A"
    let mut p = ident(100);
    p.extend_from_slice(b"synth.A");
    b.extend_from_slice(&record(hprof::TAG_STRING, &p));
    // LOAD_CLASS: serial=1 cls=200 stack=0 name=100
    let mut p = u4(1);
    p.extend_from_slice(&ident(200));
    p.extend_from_slice(&u4(0));
    p.extend_from_slice(&ident(100));
    b.extend_from_slice(&record(hprof::TAG_LOAD_CLASS, &p));
    // HEAP_DUMP_SEGMENT
    let mut seg = Vec::new();
    seg.push(hprof::heap_tag::ROOT_STICKY_CLASS);
    seg.extend_from_slice(&ident(200));
    // CLASS_DUMP 200：一个 object 静态字段（→1000）、一个 object 实例字段
    seg.push(hprof::heap_tag::CLASS_DUMP);
    seg.extend_from_slice(&ident(200));
    seg.extend_from_slice(&u4(0));
    for _ in 0..6 {
        seg.extend_from_slice(&ident(0));
    }
    seg.extend_from_slice(&u4(8));
    // 三个 u2 计数**连着放**（JVM TI 规范），类名不在这里 —— 见 hprof.rs::parse_class_dump。
    seg.extend_from_slice(&[0, 0]); // constant pool size
    seg.extend_from_slice(&[0, 1]); // statics size = 1
    seg.extend_from_slice(&ident(110));
    seg.push(2);
    seg.extend_from_slice(&ident(1000));
    seg.extend_from_slice(&[0, 1]); // fields size = 1
    seg.extend_from_slice(&ident(120));
    seg.push(2);
    // INSTANCE_DUMP 1000 of 200，payload 一个 id = 1001
    seg.push(hprof::heap_tag::INSTANCE_DUMP);
    seg.extend_from_slice(&ident(1000));
    seg.extend_from_slice(&u4(0));
    seg.extend_from_slice(&ident(200));
    seg.extend_from_slice(&u4(8));
    seg.extend_from_slice(&ident(1001));
    // OBJECT_ARRAY 1001：2 个元素（含一个 null，不得计边）
    seg.push(hprof::heap_tag::OBJECT_ARRAY_DUMP);
    seg.extend_from_slice(&ident(1001));
    seg.extend_from_slice(&u4(0));
    seg.extend_from_slice(&u4(2));
    seg.extend_from_slice(&ident(400));
    seg.extend_from_slice(&ident(1000));
    seg.extend_from_slice(&ident(0));
    // PRIM_ARRAY 1002：4 个 int
    seg.push(hprof::heap_tag::PRIMITIVE_ARRAY_DUMP);
    seg.extend_from_slice(&ident(1002));
    seg.extend_from_slice(&u4(0));
    seg.extend_from_slice(&u4(4));
    seg.push(10);
    for i in 0..4u32 {
        // 元素类型 10 = int，**每个 4 字节**：写成 8 字节会让段里多出 16 B 垃圾，
        // 后续子记录从错位处读起 —— 这正是 §3.5 里最贵的那类静默缺陷。
        seg.extend_from_slice(&[0, 0, 0, i as u8]);
    }
    b.extend_from_slice(&record(hprof::TAG_HEAP_DUMP_SEGMENT, &seg));
    b.extend_from_slice(&record(hprof::TAG_HEAP_DUMP_END, &[]));
    b
}

/// 同样 Minimal 件，但最后一条记录声明长度改为远超剩余字节。
fn minimal_truncated() -> Vec<u8> {
    let mut b = minimal_hprof();
    let at = b.len();
    b.extend_from_slice(&record(hprof::TAG_HEAP_DUMP_SEGMENT, &[0u8; 4]));
    // 顶层记录头 = tag(1) | delta(4) | length(4)，长度字段在 at+5..at+9。
    b[at + 5] = 0x7f;
    b[at + 6] = 0xff;
    b[at + 7] = 0xff;
    b[at + 8] = 0xff;
    b.truncate(at + 10); // 只留 1 字节 payload，声明却接近 2 GiB
    b
}

// JSON 是 PoC 出口件，键序与字段集合由 POC-09 的取数契约固定（metrics /
// synth_file / facets / conditions / experiments / prohibitions），拆成参数
// 结构体只会把「键 ← 来源」的对应关系搬远一层，故按 poc-02/03/06 的先例 allow。
#[allow(clippy::too_many_arguments)]
fn build_json(
    console: &str,
    failed: usize,
    not_run: usize,
    checked: usize,
    diff: usize,
    exps: &[experiments::Row],
    conds: &[experiments::Row],
    facets: &[facets::Facet],
    // 臂① 合成件的 census 计数以**机器可读**形式落盘。POC-09 §12.3 第 7 项要在
    // 「两遍扫描建图」与「流式 census」两条独立实现之间逐数字对对象数/边数，
    // 只把结论写进 evidence 文本是无法被脚本消费的（对账只能靠人读），所以这里
    // 输出 metrics 映射，POC-09 用 `--census-json` 直接取数。
    synth_metrics: Option<&golden::Expect>,
    synth_file: &str,
) -> String {
    let mut root: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    root.insert(
        "verdict".to_string(),
        serde_json::json!(if failed > 0 {
            "FAIL"
        } else if not_run > 0 {
            "PASS_WITH_LIMITATIONS"
        } else {
            "PASS"
        }),
    );
    root.insert("failed".to_string(), serde_json::json!(failed));
    root.insert("not_run".to_string(), serde_json::json!(not_run));
    root.insert("arm_cross_checked".to_string(), serde_json::json!(checked));
    root.insert("arm_cross_diff".to_string(), serde_json::json!(diff));
    root.insert(
        "facets".to_string(),
        serde_json::json!(facets
            .iter()
            .map(|f| BTreeMap::from([
                ("name", f.name),
                ("verdict", f.verdict),
                ("evidence", f.evidence.as_str())
            ]))
            .collect::<Vec<_>>()),
    );
    root.insert(
        "experiments".to_string(),
        serde_json::json!(exps
            .iter()
            .map(|r| BTreeMap::from([
                ("id", r.id),
                ("name", r.name),
                ("verdict", r.verdict),
                ("evidence", r.evidence.as_str())
            ]))
            .collect::<Vec<_>>()),
    );
    root.insert(
        "conditions".to_string(),
        serde_json::json!(conds
            .iter()
            .map(|r| BTreeMap::from([
                ("id", r.id),
                ("name", r.name),
                ("verdict", r.verdict),
                ("evidence", r.evidence.as_str())
            ]))
            .collect::<Vec<_>>()),
    );
    root.insert(
        "prohibitions".to_string(),
        serde_json::json!(conditions::prohibitions()
            .iter()
            .map(|r| BTreeMap::from([
                ("id", r.id),
                ("name", r.name),
                ("verdict", r.verdict),
                ("evidence", r.evidence.as_str())
            ]))
            .collect::<Vec<_>>()),
    );
    root.insert(
        "console_lines".to_string(),
        serde_json::json!(console.lines().count()),
    );
    match synth_metrics {
        Some(m) => {
            root.insert("synth_file".to_string(), serde_json::json!(synth_file));
            root.insert("metrics".to_string(), serde_json::json!(m));
        }
        None => {
            root.insert("synth_file".to_string(), serde_json::json!(synth_file));
            root.insert("metrics".to_string(), serde_json::json!(null));
        }
    }
    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string())
}
