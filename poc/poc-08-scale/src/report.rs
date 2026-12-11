//! 报告装配（§22.1 结构、§22.2 结论分类、§22.3 证据要求）。
//!
//! JSON 与 console **同源**：两者都由同一批结构体渲染，不存在「手写一段结论
//! 但原始数据里没有」的情况。所有路径经 [`redact`] 剥掉用户主目录。

use serde::Serialize;

use crate::agg::AggResult;
use crate::budget::Outcome;
use crate::data::Counts;
use crate::index::Index;
use crate::parallel::{Contention, ParRun};
use crate::partition::PruneStats;
use crate::recover::Recovery;
use crate::stream::Scan;

/// 判定用语（JPA-09-001 §16.5 / JPA-09-004 §22.2）。
///
/// 变体名故意保持与规范里的字面量一致（全大写），因为 JSON 证据里它们就是
/// 门槛表读者要看的词；camelCase 约定在这里会让证据与规范对不上。
#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    PASS,
    FAIL,
    CONDITIONAL,
    NOT_RUN,
    NOT_REACHED,
    UNSUPPORTED,
}

#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    pub id: u32,
    pub name: String,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Gate {
    pub fn pass(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::PASS,
            evidence: evidence.into(),
        }
    }
    pub fn fail(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::FAIL,
            evidence: evidence.into(),
        }
    }
    pub fn not_run(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::NOT_RUN,
            evidence: evidence.into(),
        }
    }
    pub fn conditional(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::CONDITIONAL,
            evidence: evidence.into(),
        }
    }
    pub fn not_reached(id: u32, name: &str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            verdict: Verdict::NOT_REACHED,
            evidence: evidence.into(),
        }
    }
}

/// §11.3 十项实验内容的一项结论。
pub type Item = Gate;

/// 单规模的完整一行（§11.2 八项 + 各实验指标）。
#[derive(Debug, Clone, Serialize)]
pub struct LevelReport {
    pub level: String,
    pub records: u64,
    pub reached: bool,
    pub reason: Option<String>,
    pub counts: Counts,
    pub stream: Option<Scan>,
    pub agg_thread_kind: Option<AggResultLite>,
    pub agg_method: Option<AggResultLite>,
    pub budget: Option<BudgetLite>,
    pub partition: Option<PartLite>,
    pub index: Option<IndexLite>,
    pub parallel: Vec<ParRun>,
    pub generate_secs: f64,
}

/// `AggResult` 的可序列化投影（原类型带 `Vec<(u64,u64)>`，序列化后不可读）。
#[derive(Debug, Clone, Serialize)]
pub struct AggResultLite {
    pub scope: String,
    pub keys: usize,
    pub observed: u64,
    pub total: u64,
    pub spills: usize,
    pub spilled_bytes: u64,
    pub runs_merged: usize,
    pub peak_map_len: usize,
    pub top: Vec<(String, u64)>,
}

impl From<&AggResult> for AggResultLite {
    fn from(a: &AggResult) -> Self {
        Self {
            scope: format!("{:?}", a.scope),
            keys: a.keys,
            observed: a.observed,
            total: a.total(),
            spills: a.spills,
            spilled_bytes: a.spilled_bytes,
            runs_merged: a.runs_merged,
            peak_map_len: a.peak_map_len,
            top: a.top(5),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BudgetLite {
    pub disposition: String,
    pub detail: String,
    pub budget_mb: u64,
    pub floor_mb: u64,
    pub max_keys: usize,
    pub records: u64,
    pub keys: usize,
    pub spills: usize,
    pub spilled_bytes: u64,
    pub secs: f64,
    pub cpu_secs: f64,
    pub rss_delta_mb: f64,
    pub totals_match: bool,
}

impl From<&Outcome> for BudgetLite {
    fn from(o: &Outcome) -> Self {
        let detail = match &o.disposition {
            crate::budget::Disposition::Passed => "全内存".to_string(),
            crate::budget::Disposition::Degraded(s) | crate::budget::Disposition::Rejected(s) => {
                s.clone()
            }
        };
        Self {
            disposition: o.disposition.label().to_string(),
            detail,
            budget_mb: o.plan.budget_bytes / 1_048_576,
            floor_mb: o.plan.floor_bytes / 1_048_576,
            max_keys: o.plan.max_keys,
            records: o.records,
            keys: o.keys,
            spills: o.spills,
            spilled_bytes: o.spilled_bytes,
            secs: o.secs,
            cpu_secs: o.cpu_secs,
            rss_delta_mb: o.rss_delta_bytes as f64 / 1_048_576.0,
            totals_match: o.totals_match,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PartLite {
    pub parts: usize,
    pub query: PruneStats,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexLite {
    pub anchors: usize,
    pub stride: u64,
    pub records: u64,
    pub sparse_mb: f64,
    pub postings_mb: f64,
    pub postings_threads: usize,
    pub postings_truncated: usize,
    pub range_scanned: u64,
    pub range_matched: u64,
    pub full_scan_records: u64,
}

impl IndexLite {
    fn from_parts(idx: &Index, hit: &crate::index::RangeHit, all: u64) -> Self {
        Self {
            anchors: idx.sparse.len(),
            stride: idx.stride,
            records: idx.records,
            sparse_mb: idx.sparse_bytes as f64 / 1_048_576.0,
            postings_mb: idx.postings_bytes as f64 / 1_048_576.0,
            postings_threads: idx.postings.len(),
            postings_truncated: idx.postings_truncated,
            range_scanned: hit.scanned,
            range_matched: hit.matched,
            full_scan_records: all,
        }
    }
}

/// 整轮报告。
#[derive(Debug, Clone, Serialize)]
pub struct ScaleReport {
    pub meta: Meta,
    pub levels: Vec<LevelReport>,
    pub items: Vec<Item>,
    pub gates: Vec<Gate>,
    pub limitations: Vec<String>,
    pub overall: Verdict,
}

#[derive(Debug, Clone, Serialize)]
pub struct Meta {
    pub poc: String,
    pub spec: String,
    pub started_utc: String,
    pub git: String,
    pub host: String,
    pub budget_mb: u64,
    pub kill_ms: u64,
    pub workers: Vec<usize>,
    pub stream_block_bytes: usize,
    pub partitions: usize,
    pub index_stride: u64,
    pub disk_free_mb_at_start: u64,
    pub load1_at_start: f64,
    pub recover_a: Option<Recovery>,
    pub recover_b: Option<Recovery>,
    pub contention: Option<Contention>,
}

/// 剥掉用户主目录，证据文件里不留个人路径。
pub fn redact(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => s.replace(&home, "$HOME"),
        _ => s.to_string(),
    }
}

impl ScaleReport {
    pub fn overall(gates: &[Gate]) -> Verdict {
        if gates.iter().any(|g| g.verdict == Verdict::FAIL) {
            Verdict::FAIL
        } else if gates.iter().all(|g| g.verdict == Verdict::PASS) {
            Verdict::PASS
        } else {
            Verdict::CONDITIONAL
        }
    }

    /// console 渲染：JSON 的同一批数据，换成人读排版。
    pub fn render(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!(
            "POC-08 大规模数据处理验证 · 预算 {} MiB · 杀进程 {} ms · 分区 {} · 索引 stride {}",
            self.meta.budget_mb, self.meta.kill_ms, self.meta.partitions, self.meta.index_stride
        ));
        out.push(format!(
            "环境：{} · 起始磁盘余量 {} GiB · load1 {:.2}",
            redact(&self.meta.host),
            self.meta.disk_free_mb_at_start / 1024,
            self.meta.load1_at_start
        ));
        out.push(String::new());
        out.push("── §11.2 规模等级与八项指标 ──".to_string());
        out.push("── §11.2 规模等级与八项指标（记录数 / 文件 / 对象 / 引用边 / 样本 / Span / 线程 / 方法）──".to_string());
        for l in &self.levels {
            if !l.reached {
                out.push(format!(
                    "{:<4} {:>10}  NOT_REACHED —— {}",
                    l.level,
                    l.records,
                    l.reason.clone().unwrap_or_default()
                ));
                continue;
            }
            let c = &l.counts;
            out.push(format!(
                "{:<4} 记录 {:>10} · 文件 {:>8.1} MiB · 对象 {:>9} · 引用边 {:>10} · 样本 {:>9} · Span {:>9} · 线程 {:>5} · 方法 {:>8}",
                l.level,
                c.records,
                c.raw_bytes as f64 / 1_048_576.0,
                c.objects,
                c.ref_edges,
                c.samples,
                c.spans,
                c.threads,
                c.methods
            ));
            if let Some(s) = &l.stream {
                out.push(format!(
                    "     流式：窗口 {} B · 批次 {} · 单批峰值 {} 条 · complete={} · {}",
                    s.block_bytes,
                    s.batches,
                    s.max_batch_records,
                    s.complete,
                    s.integrity()
                ));
            }
            if let Some(a) = &l.agg_method {
                out.push(format!(
                    "     聚合(方法维)：键 {} · 观测 {} · 溢出写 {} 次 / {} B · 内存表峰值 {} 键",
                    a.keys, a.observed, a.spills, a.spilled_bytes, a.peak_map_len
                ));
            }
            if let Some(b) = &l.budget {
                out.push(format!(
                    "     预算：{} · 预算 {} MiB · 驻留差 {} MiB · 高水位(仅上界) · 键上限 {} · 完整性 {}",
                    b.disposition,
                    b.budget_mb,
                    b.rss_delta_mb,
                    b.max_keys,
                    if b.totals_match { "OK" } else { "丢数" }
                ));
            }
            if let Some(p) = &l.partition {
                out.push(format!(
                    "     分区：{} 个 · 查询读 {} 跳 {} · 读 {:.1} MiB 跳 {:.1} MiB · 命中 {}",
                    p.parts,
                    p.query.read,
                    p.query.skipped,
                    p.query.bytes_read as f64 / 1_048_576.0,
                    p.query.bytes_skipped as f64 / 1_048_576.0,
                    p.query.matched
                ));
            }
            if let Some(i) = &l.index {
                out.push(format!(
                    "     索引：锚点 {} ({:.2} MiB) · 倒排 {:.2} MiB / 截断 {} · 范围查询扫 {} 条 vs 全扫 {} 条",
                    i.anchors, i.sparse_mb, i.postings_mb, i.postings_truncated, i.range_scanned, i.full_scan_records
                ));
            }
            for pr in &l.parallel {
                out.push(format!(
                    "     并行 {} worker：wall {:.0} ms · CPU {:.2} 核秒 · 驻留差 {:.1} MiB · load1 {:.2}→{:.2} · 记录 {}",
                    pr.workers,
                    pr.secs * 1000.0,
                    pr.cpu_secs,
                    pr.rss_delta_bytes as f64 / 1_048_576.0,
                    pr.load1_before,
                    pr.load1_after,
                    pr.records
                ));
            }
        }
        out.push(String::new());
        out.push("── §11.3 十项实验内容 ──".to_string());
        for it in &self.items {
            out.push(format!(
                "[{:>11}] #{} {}",
                format!("{:?}", it.verdict),
                it.id,
                it.name
            ));
            out.push(format!(
                "            {}",
                it.evidence.replace('\n', "\n            ")
            ));
        }
        if let Some(r) = &self.meta.recover_a {
            out.push(String::new());
            out.push(format!("── 中断恢复 · {}", r.scenario));
            out.push(format!(
                "     文件 {} B · manifest={} · 可用前缀 {} 条 · 撕裂 {} B · seq 连续={} · 重开 {:.1} ms",
                r.file_bytes,
                r.manifest_present,
                r.usable_prefix_records,
                r.torn_tail_bytes,
                r.seq_prefix_contiguous,
                r.reopen_ms
            ));
            out.push(format!("     判定：{}", redact(&r.verdict)));
        }
        if let Some(r) = &self.meta.recover_b {
            out.push(format!("── 中断恢复 · {}", r.scenario));
            out.push(format!("     判定：{}", redact(&r.verdict)));
        }
        if let Some(c) = &self.meta.contention {
            out.push(format!(
                "── 资源竞争：独占中位 {:.2} ms · 并发中位 {:.2} ms · 劣化 {:.2}× · 扫描推进={} · 查询 {}/{} 成功",
                c.isolated_ms, c.contended_ms, c.ratio, c.scan_progressed, c.queries_ok, c.queries_total
            ));
        }
        out.push(String::new());
        out.push("── §11.4 通过条件 ──".to_string());
        out.push("-".repeat(60));
        for g in &self.gates {
            out.push(format!(
                "[{:>13}] #{} {}",
                format!("{:?}", g.verdict),
                g.id,
                g.name
            ));
            out.push(format!(
                "               {}",
                g.evidence.replace('\n', "\n               ")
            ));
        }
        out.push("-".repeat(60));
        out.push(format!(
            "整体结论：{:?}（未达 / 未跑 {} 条）",
            self.overall,
            self.gates
                .iter()
                .filter(|g| matches!(
                    g.verdict,
                    Verdict::NOT_RUN | Verdict::NOT_REACHED | Verdict::CONDITIONAL
                ))
                .count()
        ));
        for l in &self.limitations {
            out.push(format!("  - 限制：{}", redact(l)));
        }
        out
    }

    pub fn to_json(&self) -> String {
        let v = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        // 递归剥主目录：证据里出现 /Users/xxx 就算脱敏失败
        strip_json(&redact(
            &serde_json::to_string_pretty(&v).unwrap_or_default(),
        ))
    }
}

fn strip_json(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => s.replace(&home, "$HOME"),
        _ => s.to_string(),
    }
}

/// 便捷构造：把 `Index` + 一次范围查询的结果打包成报告行。
pub fn index_lite(idx: &Index, hit: &crate::index::RangeHit, all: u64) -> IndexLite {
    IndexLite::from_parts(idx, hit, all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_is_fail_when_any_gate_fails() {
        let gs = vec![
            Gate::pass(1, "a", ""),
            Gate::fail(2, "b", "爆了"),
            Gate::not_run(3, "c", "没跑"),
        ];
        assert_eq!(ScaleReport::overall(&gs), Verdict::FAIL);
        let ok = vec![Gate::pass(1, "a", ""), Gate::pass(2, "b", "")];
        assert_eq!(ScaleReport::overall(&ok), Verdict::PASS);
        let mixed = vec![Gate::pass(1, "a", ""), Gate::not_run(2, "b", "缺样本")];
        assert_eq!(ScaleReport::overall(&mixed), Verdict::CONDITIONAL);
    }

    #[test]
    fn redact_removes_home_dir_from_paths_and_json() {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            return;
        }
        assert_eq!(redact(&format!("路径 {home}/tmp/x")), "路径 $HOME/tmp/x");
        // 反例：不含主目录的字符串必须原样通过（不能误伤）
        assert_eq!(redact("/usr/local/bin"), "/usr/local/bin");
    }

    #[test]
    fn render_is_nonempty_and_carries_no_home_path() {
        let home = std::env::var("HOME").unwrap_or_default();
        let rep = ScaleReport {
            meta: Meta {
                poc: "POC-08".into(),
                spec: "JPA-09-004 §11".into(),
                started_utc: "2026-11-30T00:00:00Z".into(),
                git: "c6b7478".into(),
                host: format!("Darwin {home}"),
                budget_mb: 512,
                kill_ms: 400,
                workers: vec![1, 2, 4],
                stream_block_bytes: 4 << 20,
                partitions: 16,
                index_stride: 512,
                disk_free_mb_at_start: 27_000,
                load1_at_start: 3.5,
                recover_a: None,
                recover_b: None,
                contention: None,
            },
            levels: vec![LevelReport {
                level: "S0".into(),
                records: 100_000,
                reached: false,
                reason: Some("磁盘不足".into()),
                counts: Counts::default(),
                stream: None,
                agg_thread_kind: None,
                agg_method: None,
                budget: None,
                partition: None,
                index: None,
                parallel: vec![],
                generate_secs: 0.0,
            }],
            items: vec![Item::not_run(1, "流式解析", "未跑")],
            gates: vec![Gate::not_run(1, "内存可控", "未跑")],
            limitations: vec![format!("限制 {home}")],
            overall: Verdict::CONDITIONAL,
        };
        let text = rep.render().join("\n");
        assert!(text.contains("NOT_REACHED"), "{text}");
        assert!(text.contains("磁盘不足"));
        assert!(!text.contains(&home), "console 泄漏了用户主目录");
        let j = rep.to_json();
        assert!(!j.contains(&home), "JSON 泄漏了用户主目录");
    }
}
