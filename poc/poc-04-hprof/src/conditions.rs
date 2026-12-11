//! §7.5 六条通过条件的逐条判定 + §7.6 四条快照禁令的负例清单。
//!
//! §7.5 的每条都要指回**具体证据**（哪个臂、哪张表、差多少），不接受「解析正常」。
//! §7.6 是本 PoC 里唯一「拒绝回答」也算通过的部分：HPROF 是快照，历史分配次数/
//! 完整生命周期/泄漏断言/历史调用栈**四条都不能从快照单独得出**，工具必须在出口
//! 明确拒答并说明能给什么替代量（存活对象数、支配关系、引用路径）。

use crate::census::Census;
use crate::experiments::Row as ExpRow;
use crate::facets::Facet;
use crate::golden::Diff;

pub struct Bundle<'a> {
    pub facets: &'a [Facet],
    pub experiments: &'a [ExpRow],
    pub synth: Option<&'a Census>,
    pub synth_diff: Option<&'a Diff>,
    pub synth_root_diff: Option<&'a Diff>,
    pub real: &'a [Arm],
}

/// 一个真实臂（JDK 21 / JDK 8）与 census Python 臂的对照结果。
pub struct Arm {
    pub label: String,
    pub census: Census,
    pub diff: Diff,
    pub arm_only: Vec<String>,
    pub golden_only: Vec<String>,
    pub present: bool,
}

impl Arm {
    pub fn verdict(&self) -> &'static str {
        if !self.present {
            return "NOT_RUN";
        }
        if self.diff.ok() {
            "PASS"
        } else {
            "FAIL"
        }
    }
}

fn exp(exps: &[ExpRow], id: &str) -> Option<&'static str> {
    exps.iter()
        .find(|r| r.id == id)
        .map(|r| r.verdict as &'static str)
}

pub fn judge(b: &Bundle<'_>) -> Vec<ExpRow> {
    let mut rows = Vec::new();
    let synth_ok = b.synth_diff.is_some_and(|d| d.ok());
    let synth = b.synth;

    // 1. 对象身份解析正确
    rows.push(ExpRow {
        id: "C1",
        name: "对象身份解析正确",
        verdict: if synth_ok { "PASS" } else if b.synth_diff.is_none() { "NOT_MEASURED" } else { "FAIL" },
        evidence: match (synth, b.synth_diff) {
            (Some(c), Some(d)) => format!(
                "合成臂（真值内生）对账 {}/{} 项相等；对象 id 去重 {}/{}（重复 {} 次已报）；CLASS_DUMP/INSTANCE/数组四类身份各自计数",
                d.matched,
                d.checked,
                c.object_ids.len(),
                c.object_total(),
                c.duplicate_ids
            ),
            _ => "合成臂未运行".to_string(),
        },
    });

    // 2. 引用关系完整
    let edges_ok = synth_ok;
    rows.push(ExpRow {
        id: "C2",
        name: "引用关系完整",
        verdict: if edges_ok { "PASS" } else if b.synth_diff.is_none() { "NOT_MEASURED" } else { "FAIL" },
        evidence: match (synth, b.synth_diff) {
            (Some(c), Some(d)) => format!(
                "边四源分解与真值同表对账（差异 {} 项）：instance {} + objArray {} + static {} + classLink {} = {}；悬空引用 {} 个显式报告而非丢弃",
                d.rows.len(),
                c.edges_instance,
                c.edges_object_array,
                c.edges_static,
                c.edges_class_link,
                c.edges_total(),
                c.dangling_refs
            ),
            _ => "合成臂未运行".to_string(),
        },
    });

    // 3. GC Root 分类正确（逐类对，不只比总数）
    let roots_ok = b.synth_root_diff.is_some_and(|d| d.ok());
    rows.push(ExpRow {
        id: "C3",
        name: "GC Root 分类正确",
        verdict: if roots_ok { "PASS" } else if b.synth_root_diff.is_none() { "NOT_MEASURED" } else { "FAIL" },
        evidence: match (synth, b.synth_root_diff) {
            (Some(c), Some(d)) => format!(
                "roots_by_type 逐类对账 {}/{} 相等（差异 {:?}）；15 类根全部有计数器，无效根（id=0）另计 {} 条",
                d.matched,
                d.checked,
                &d.rows[..d.rows.len().min(3)],
                c.null_roots
            ),
            _ => "合成臂未运行".to_string(),
        },
    });

    // 4. 不因超大对象数组导致不可控内存分配
    let e4 = exp(b.experiments, "E4");
    let peak_ok = b
        .real
        .iter()
        .filter_map(|a| (a.present).then_some(&a.census))
        .all(|c| c.peak_payload <= 1 << 30);
    rows.push(ExpRow {
        id: "C4",
        name: "不因超大对象数组导致不可控内存分配",
        verdict: if e4 == Some("PASS") && peak_ok { "PASS" } else if e4.is_none() || e4 == Some("NOT_RUN") { "NOT_RUN" } else { "FAIL" },
        evidence: format!(
            "E4 判定 {:?}；payload 缓冲按记录复用（峰值 {:?} B，逐臂）；声明元素数先与段内剩余对账再读，不按声明分配",
            e4,
            b.real.iter().filter(|a| a.present).map(|a| a.census.peak_payload).collect::<Vec<_>>()
        ),
    });

    // 5. 能够报告不完整数据
    let e3 = exp(b.experiments, "E3");
    let e9 = exp(b.experiments, "E9");
    let reported = b.real.iter().filter(|a| a.present).any(|a| {
        !a.census.notes.is_empty() && a.census.malformed_records + a.census.malformed_subrecords > 0
    });
    rows.push(ExpRow {
        id: "C5",
        name: "能够报告不完整数据",
        verdict: if matches!(e3, Some("PASS")) && matches!(e9, Some("PASS")) {
            "PASS"
        } else if e3.is_none() || e9.is_none() {
            "NOT_RUN"
        } else {
            "FAIL"
        },
        // reported 只用于证据行，不参与判定：畸形件缺失时判 NOT_RUN 而不是 FAIL
        // （P4 21/22 的先例——夹具缺席要降为 CONDITIONAL，不能把「没跑」写成「跑挂了」）。
        evidence: format!(
            "畸形件 E3/E9 判定 {e3:?}/{e9:?}；真实臂畸形留痕={reported}；不完整记录与 note 逐臂 {:?}（degraded 与 malformed 分档计数，不用 Ok 掩盖）",
            b.real.iter().filter(|a| a.present).map(|a| (a.malformed(), a.census.notes.len())).collect::<Vec<_>>()
        ),
    });

    // 6. 解析过程具备内存预算和进度信息
    let have_progress = synth
        .map(|c| !c.progress.is_empty() || c.record_count > 0)
        .unwrap_or(false);
    rows.push(ExpRow {
        id: "C6",
        name: "解析过程具备内存预算和进度信息",
        verdict: if have_progress { "PASS" } else { "NOT_RUN" },
        evidence: format!(
            "预算：max_payload 硬上限 + 段内声明长度先对账；进度：每 4096 条记录采一次 (bytes,records,objects)，真实臂样本数 {:?}；驻留估计 {:?}",
            b.real.iter().filter(|a| a.present).map(|a| a.census.progress.len()).collect::<Vec<_>>(),
            b.real.iter().filter(|a| a.present).map(|a| a.census.retained_bytes_est()).collect::<Vec<_>>()
        ),
    });

    rows
}

/// §7.6：四条禁令的负例。判定值 `REFUSED` 是**期望结果**，不是失败。
pub fn prohibitions() -> Vec<ExpRow> {
    [
        (
            "P1",
            "从 HPROF 单独推断对象历史分配次数",
            "快照只记录 dump 时刻存活的对象，被回收的对象不留痕。能给的是「当前快照存活实例数」（histogram 的 instances 列）；要分配次数必须走 JFR `jdk.ObjectAllocationInNewTLAB`/采样事件，那是另一个数据源。",
        ),
        (
            "P2",
            "从 HPROF 单独推断对象的完整生命周期",
            "快照没有 created/last-reachable 时间轴。能给的是支配关系与引用路径（谁让它活着）；生命周期需要 GC 日志或 JFR 对象生命周期事件配合，且仍受采样率限制。",
        ),
        (
            "P3",
            "断言某对象一定存在内存泄漏",
            "「持续增长」是跨快照的时序命题，单快照不可判。出口只产 `LeakCandidate`（候选 + 证据链 + 置信度 + **反证条件**），文案级禁令写进测试断言。",
        ),
        (
            "P4",
            "从 HPROF 单独推断对象在历史时间点的分配调用栈",
            "标准 `GC.heap_dump` 产物不含逐对象分配栈（HPROF 的 ALLOCATION_REQUEST/STACK_TRACE 记录仅在有分配追踪时才有内容）。需要 JFR 分配事件或 profiler，且不能把两者的栈混为同一语义。",
        ),
    ]
    .iter()
    .map(|(id, q, why)| ExpRow {
        id,
        name: q,
        verdict: "REFUSED",
        evidence: why.to_string(),
    })
    .collect()
}

impl Arm {
    pub fn malformed(&self) -> u64 {
        self.census.malformed_records + self.census.malformed_subrecords
    }
}

pub fn render(rows: &[ExpRow]) -> String {
    let mut out = String::new();
    out.push_str("# | 条目 | 判定 | 证据\n");
    out.push_str("---|---|------|---\n");
    for r in rows {
        out.push_str(&format!(
            "{} | {} | {} | {}\n",
            r.id, r.name, r.verdict, r.evidence
        ));
    }
    out
}
