//! JVM 侧内生真值（`groundtruth.json`）。
//!
//! 这是评测的 oracle，**不是**被测对象的一部分：策略实现一律不得读它，
//! 只有判定环节拿它对账。否则「用同一个来源验证自己」就成了 §22.3 明令禁止的自证。

use crate::otlp::AttrValue;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GtSpan {
    pub seq: u64,
    pub trace_id: String,
    pub span_id: String,
    #[serde(default)]
    pub parent_span_id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    pub start_unix_ns: u64,
    pub end_unix_ns: u64,
    #[serde(default)]
    pub thread: String,
    #[serde(default)]
    pub tid: u64,
    #[serde(rename = "virtual", default)]
    pub is_virtual: bool,
    #[serde(default)]
    pub exported: bool,
    #[serde(default)]
    pub omitted_from_export: bool,
    #[serde(default)]
    pub thread_name_recorded: bool,
    #[serde(default)]
    pub start_time_recorded: bool,
    #[serde(default)]
    pub status_code: u8,
    #[serde(default)]
    pub attrs: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub event_count: usize,
    #[serde(default)]
    pub link_count: usize,
}

impl GtSpan {
    pub fn flag(&self, k: &str) -> bool {
        matches!(self.attrs.get(k), Some(serde_json::Value::Bool(true)))
    }
    pub fn str_attr(&self, k: &str) -> Option<&str> {
        self.attrs.get(k).and_then(|v| v.as_str())
    }
    /// 真值里「有线程名可查」＝非空。空串是虚拟线程匿名命名的显式缺失，不是没写。
    pub fn has_thread_name(&self) -> bool {
        !self.thread.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct GtEvent {
    pub category: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GroundTruth {
    pub records: Vec<serde_json::Value>,
    #[serde(default)]
    pub exported_span_count: usize,
    #[serde(default)]
    pub total_span_count: usize,
    #[serde(default)]
    pub dropped_span_ids: Vec<String>,
}

/// 池复用负样本：同一个 worker 先后跑两个 traceId。
#[derive(Debug, Clone)]
pub struct PoolReuseCase {
    pub key: String,
    pub trace_a: String,
    pub trace_b: String,
    pub worker: String,
}

#[derive(Debug, Clone)]
pub struct OrphanCase {
    pub key: String,
    pub orphan_span: String,
    pub missing_parent: String,
    pub trace: String,
}

#[derive(Debug, Clone)]
pub struct ParsedGt {
    pub spans: Vec<GtSpan>,
    pub pool_reuse: Vec<PoolReuseCase>,
    pub orphans: Vec<OrphanCase>,
    pub missing_thread: Vec<String>,
    pub no_context: Vec<String>,
    pub exported_span_count: usize,
    pub total_span_count: usize,
    pub dropped_span_ids: Vec<String>,
}

impl ParsedGt {
    pub fn exported(&self) -> Vec<&GtSpan> {
        self.spans.iter().filter(|s| s.exported).collect()
    }
    pub fn by_span_id(&self, hex: &str) -> Option<&GtSpan> {
        self.spans.iter().find(|s| s.span_id == hex)
    }
    /// 真值里的父子边（只算两端都在导出集里的）。
    pub fn edges(&self) -> Vec<(String, String)> {
        let ids: std::collections::HashSet<String> =
            self.exported().iter().map(|s| s.span_id.clone()).collect();
        self.exported()
            .iter()
            .filter_map(|s| {
                s.parent_span_id
                    .clone()
                    .filter(|p| ids.contains(p))
                    .map(|p| (p, s.span_id.clone()))
            })
            .collect()
    }
    /// 真值里父被故意丢弃的 Span（悬空 parent）。
    pub fn dangling(&self) -> Vec<&GtSpan> {
        let ids: std::collections::HashSet<&str> =
            self.exported().iter().map(|s| s.span_id.as_str()).collect();
        self.exported()
            .into_iter()
            .filter(|s| {
                s.parent_span_id
                    .as_deref()
                    .is_some_and(|p| !ids.contains(p))
            })
            .collect()
    }
}

pub fn parse(text: &str) -> Result<ParsedGt, String> {
    let g: GroundTruth =
        serde_json::from_str(text).map_err(|e| format!("groundtruth.json: {e}"))?;
    let mut spans = Vec::new();
    let mut pool_reuse = Vec::new();
    let mut orphans = Vec::new();
    let mut missing_thread = Vec::new();
    let mut no_context = Vec::new();
    for rec in &g.records {
        if let Some(cat) = rec.get("category").and_then(|c| c.as_str()) {
            let p = |k: &str| {
                rec.get("payload")
                    .and_then(|x| x.get(k))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            match cat {
                "pool_reuse_case" => pool_reuse.push(PoolReuseCase {
                    key: p("key"),
                    trace_a: p("trace_a"),
                    trace_b: p("trace_b"),
                    worker: p("worker"),
                }),
                "orphan_case" => orphans.push(OrphanCase {
                    key: p("key"),
                    orphan_span: p("orphan_span"),
                    missing_parent: p("missing_parent"),
                    trace: p("trace"),
                }),
                "missing_thread_case" => missing_thread.push(p("key")),
                "no_context_request" => no_context.push(p("url")),
                other => return Err(format!("未知真值事件类别 {other}")),
            }
            continue;
        }
        let s: GtSpan = serde_json::from_value(rec.clone()).map_err(|e| format!("gt span: {e}"))?;
        spans.push(s);
    }
    spans.sort_by_key(|s| s.seq);
    Ok(ParsedGt {
        spans,
        pool_reuse,
        orphans,
        missing_thread,
        no_context,
        exported_span_count: g.exported_span_count,
        total_span_count: g.total_span_count,
        dropped_span_ids: g.dropped_span_ids,
    })
}

/// 供判定环节把 OTLP 解码结果的属性值转成可读文本（报告里要逐条列证据）。
pub fn fmt_attr(v: &AttrValue) -> String {
    match v {
        AttrValue::Str(s) => s.clone(),
        AttrValue::Bool(b) => b.to_string(),
        AttrValue::Int(i) => i.to_string(),
        AttrValue::Double(d) => d.to_string(),
        AttrValue::Array(a) => {
            format!("[{}]", a.iter().map(fmt_attr).collect::<Vec<_>>().join(","))
        }
        AttrValue::Bytes(b) => format!("<bytes {}>", b.len()),
        AttrValue::Unsupported(s) => format!("<unsupported {s}>"),
    }
}
