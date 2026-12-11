//! 判定表渲染。
//!
//! 标题字符串是 `scripts/quality-gate.sh` 的 `25-poc-12` 步要 grep 的锚点：
//! `POC-12 §15.4 关联策略判定表`、`POC-12 §15.5 通过条件判定表`、`POC-12 结论`。
//! 改文案必须同步改门禁，否则门禁会静默放过一次没跑起来的运行。

use crate::correlate::{Condition, Outcome, Verdict};
use crate::evidence::Evidence;
use crate::groundtruth::ParsedGt;

pub const TITLE_STRATEGIES: &str = "POC-12 §15.4 关联策略判定表";
pub const TITLE_CONDITIONS: &str = "POC-12 §15.5 通过条件判定表";
pub const TITLE_SOURCES: &str = "POC-12 §15.3 关联数据来源核对表";
pub const TITLE_VERDICT: &str = "POC-12 结论";

pub struct Ctx<'a> {
    pub gt: &'a ParsedGt,
    pub ev: &'a Evidence,
    pub meta: &'a str,
}

fn row(cols: &[&str]) -> String {
    format!("| {} |\n", cols.join(" | "))
}

fn sep(n: usize) -> String {
    format!("|{}|\n", vec!["---"; n].join("|"))
}

fn strategies(v: &[Verdict]) -> String {
    let mut s = String::new();
    s.push_str(&format!("## {TITLE_STRATEGIES}\n\n"));
    s.push_str(&row(&[
        "编号",
        "策略",
        "正确",
        "误归属",
        "漏关联",
        "关键计数",
    ]));
    s.push_str(&sep(6));
    for x in v {
        let extra = x
            .extra
            .iter()
            .map(|(k, val)| format!("{k}={val}"))
            .collect::<Vec<_>>()
            .join("; ");
        s.push_str(&row(&[
            x.id,
            x.name,
            &x.correct.to_string(),
            &x.misattributed.to_string(),
            &x.missed.to_string(),
            &extra,
        ]));
    }
    s.push('\n');
    for x in v {
        if x.detail.is_empty() {
            continue;
        }
        s.push_str(&format!("### {} 明细\n\n", x.id));
        for d in &x.detail {
            s.push_str(&format!("- {d}\n"));
        }
        s.push('\n');
    }
    s
}

fn conditions(c: &[Condition]) -> String {
    let mut s = String::new();
    s.push_str(&format!("## {TITLE_CONDITIONS}\n\n"));
    s.push_str(&row(&["编号", "通过条件", "判定", "反例与实测"]));
    s.push_str(&sep(4));
    for x in c {
        s.push_str(&row(&[
            x.id,
            x.name,
            if x.pass { "PASS" } else { "FAIL" },
            &x.counterexample,
        ]));
    }
    s.push('\n');
    s.push_str("逐条件计量：\n\n");
    for x in c {
        s.push_str(&format!(
            "- {} {}：{}\n",
            x.id,
            x.name,
            x.metrics
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    s.push('\n');
    s
}

/// §15.3 的十项关联数据：逐项写「来源件 + 实测数量」，缺项写 ABSENT 不写 0。
fn sources(out: &Outcome, ctx: &Ctx) -> String {
    let count = |k: &str| ctx.ev.events_of(k).len();
    let absent_if = |n: usize| -> String {
        if n == 0 {
            "ABSENT（未采集到该事件，不得读成「没有等待」）".to_string()
        } else {
            n.to_string()
        }
    };
    let dumps = ctx
        .ev
        .dumps
        .iter()
        .map(|d| {
            format!(
                "{}: {} 线程 / ownable 持有 {} 条 / 段存在 {}",
                d.label,
                d.threads.len(),
                d.threads.iter().map(|t| t.ownable.len()).sum::<usize>(),
                d.threads.iter().filter(|t| t.ownable_section).count()
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let mut s = String::new();
    s.push_str(&format!("## {TITLE_SOURCES}\n\n"));
    s.push_str(&row(&["#", "关联所需数据", "本夹具来源", "实测"]));
    s.push_str(&sep(4));
    let rows: Vec<(&str, &str, &str, String)> = vec![
        (
            "1",
            "Span 与父子关系",
            "otlp-trace.json / otlp-trace.pb",
            format!(
                "{} Span / {} Trace / 根 {}",
                out.span_total, out.traces_total, out.root_count
            ),
        ),
        (
            "2",
            "Span 线程标识",
            "OTLP 属性 jpa.thread / jpa.tid",
            format!(
                "观测 {}（其中快照未覆盖 {}）/ 按 tid 推断 {} / 无身份 {}",
                out.thread_linked_observed,
                out.thread_unverified,
                out.thread_linked_inferred,
                out.unlinked_total
            ),
        ),
        (
            "3",
            "TraceId 传播链路",
            "jpa.propagation 属性",
            ctx.gt
                .spans
                .iter()
                .filter_map(|s| s.str_attr("jpa.propagation"))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(","),
        ),
        (
            "4",
            "方法级插桩",
            "jpa.method + Span Event",
            format!(
                "带 method {} / 带事件 Span {}",
                ctx.gt
                    .spans
                    .iter()
                    .filter(|s| s.attrs.contains_key("jpa.method"))
                    .count(),
                ctx.gt.spans.iter().filter(|s| s.event_count > 0).count()
            ),
        ),
        (
            "5",
            "Monitor 竞争",
            "jfr/jdk.JavaMonitorEnter.txt",
            absent_if(count("jdk.JavaMonitorEnter")),
        ),
        (
            "6",
            "Monitor 等待",
            "jfr/jdk.JavaMonitorWait.txt",
            absent_if(count("jdk.JavaMonitorWait")),
        ),
        (
            "7",
            "AQS/条件等待",
            "jfr/jdk.ThreadPark.txt",
            absent_if(count("jdk.ThreadPark")),
        ),
        (
            "8",
            "unpark 侧证据",
            "jfr/jdk.ThreadUnpark.txt",
            absent_if(count("jdk.ThreadUnpark")),
        ),
        (
            "9",
            "锁持有（ownable synchronizers）",
            "threaddump/jstack-l-*.txt",
            dumps,
        ),
        (
            "10",
            "CPU 采样与 GC",
            "jfr/jdk.ExecutionSample.txt + gc/gc.log",
            format!(
                "采样 {} / GC 暂停 {} 条（含 safepoint）",
                count("jdk.ExecutionSample"),
                ctx.ev.gc.pauses.len()
            ),
        ),
    ];
    for (i, what, src, got) in rows {
        s.push_str(&row(&[i, what, src, &got]));
    }
    s.push('\n');
    s
}

pub fn render(out: &Outcome, ctx: &Ctx) -> String {
    let mut s = String::new();
    s.push_str("# POC-12 判定表（console 逐样本落档件）\n\n");
    s.push_str(&sources(out, ctx));
    s.push_str(&strategies(&out.strategies));
    s.push_str(&conditions(&out.conditions));
    s.push_str("## 解码面（两编码交叉 + 未知字段）\n\n");
    let d = &out.decode;
    s.push_str(&row(&["项", "值"]));
    s.push_str(&sep(2));
    for (k, v) in [
        ("OTLP/JSON Span 数", d.arm_json.to_string()),
        ("OTLP/JSON(数值枚举臂) Span 数", d.arm_numeric.to_string()),
        ("OTLP/Protobuf Span 数", d.arm_pb.to_string()),
        ("两编码 Span 集合一致", d.pb_span_bytes_agree.to_string()),
        (
            "两编码 TraceId 集合一致",
            d.json_pb_trace_ids_agree.to_string(),
        ),
        ("JSON 未知字段数", d.unknown_fields_json.to_string()),
        ("Protobuf 未知字段数", d.unknown_fields_pb.to_string()),
        (
            "Protobuf Span 级未知字段数",
            d.unknown_fields_pb_span_only.to_string(),
        ),
        ("Unsupported AnyValue 数", d.unsupported_values.to_string()),
        ("负样本件 Span 数", d.arm_negative.to_string()),
        (
            "负样本逐条拒收",
            if d.reject_reasons.is_empty() {
                "无".to_string()
            } else {
                d.reject_reasons.join(", ")
            },
        ),
        ("负样本件未知键数", d.unknown_fields_negative.to_string()),
    ] {
        s.push_str(&row(&[k, &v]));
    }
    s.push('\n');
    s.push_str("畸形输入不 panic（逐例给实际行为）：\n\n");
    for m in &d.malformed_pb_errors {
        s.push_str(&format!("- {m}\n"));
    }
    s.push('\n');
    s.push_str(&format!("## 关联结果汇总\n\n- Span 总数 {}\n- Trace 总数 {}\n- 根 Span {}\n- 孤儿 Span（父缺失，保持原样）{}\n- 合成根 {}\n- TraceCompleteness {}\n- 时间重叠对数 {}\n- 由重叠产生的调用关系 {}\n- 观测链接 {} / 推断链接 {}\n\n", out.span_total, out.traces_total, out.root_count, out.orphan_count, out.synthetic_roots_created, out.completeness, out.overlap_pairs, out.overlap_links_created, out.observed_links, out.inferred_links));
    let mis: usize = out.strategies.iter().map(|x| x.misattributed).sum();
    let zero_correct = out.strategies.iter().filter(|x| x.correct == 0).count();
    let cond_fail = out.conditions.iter().filter(|c| !c.pass).count();
    // 限制逐条落盘：§22.2 的 PASS_WITH_LIMITATIONS 不是形容词，每条都得能指回一个实测零值
    let limits = limitations(out, ctx);
    let verdict = verdict_of(out, ctx);
    s.push_str("## 限制清单（逐条登记，不得笼统写「基本满足」）\n\n");
    for l in &limits {
        s.push_str(&format!("- {l}\n"));
    }
    s.push('\n');
    s.push_str(&format!(
        "## {TITLE_VERDICT}\n\n- 六策略误归属合计 {}（必须 0）\n- 六策略中「正确=0」的策略数 {}（>0 即说明该策略在本夹具上不可评估，须登记限制）\n- 五通过条件未达 {}\n- 限制条数 {}\n- 结论分类（JPA-09-004 §22.2）：**{}**\n",
        mis, zero_correct, cond_fail, limits.len(), verdict
    ));
    s.push_str(&format!(
        "\n## 环境与夹具指纹（meta.txt 摘录）\n\n```\n{}\n```\n",
        tail(ctx.meta, 40)
    ));
    s
}

/// 限制清单：每条都得指回一个实测零值 / 缺段，不写「基本满足」这种读不出边界的词。
pub fn limitations(out: &Outcome, ctx: &Ctx) -> Vec<String> {
    let mut limits: Vec<String> = Vec::new();
    for x in &out.strategies {
        if x.missed > 0 {
            limits.push(format!("{} 漏关联 {} 项", x.id, x.missed));
        }
        if x.correct == 0 {
            limits.push(format!("{} 在本夹具上无有效命中（不可评估）", x.id));
        }
    }
    if ctx.ev.events_of("jdk.ThreadUnpark").is_empty() {
        limits.push(
            "JFR 未产出 jdk.ThreadUnpark（实测 0 事件）：unpark 侧证据缺失，唤醒归因只能单向"
                .to_string(),
        );
    }
    if out.decode.unknown_fields_json == 0 && out.decode.unknown_fields_pb > 0 {
        limits.push(format!(
            "未知字段只在 Protobuf 臂出现（pb {} / json {}）：OTLP/JSON 侧的保留语义本夹具未能同样验证",
            out.decode.unknown_fields_pb, out.decode.unknown_fields_json
        ));
    }
    let jcmd_sections: usize = ctx
        .ev
        .dumps
        .iter()
        .filter(|d| d.label.starts_with("jcmd"))
        .map(|d| d.threads.iter().filter(|t| t.ownable_section).count())
        .sum();
    if jcmd_sections == 0 {
        limits.push("jcmd Thread.print 两份快照均无 `Locked ownable synchronizers` 段（实测 0）：该来源必须读 ABSENT（风险表 R-31 再量化）".to_string());
    }
    if !ctx.ev.jfr_rebased {
        limits.push("JFR 时间轴未能从 GC log 取到时区偏移：所有窗口关联不成立".to_string());
    }
    limits.push("OTLP 由测试应用自产导出器生成，字段号取公开 opentelemetry-proto v1 规范，非真实 OTel SDK 产物：交叉验证靠四臂（本 POC Rust 解码器 / 独立 Python 解码器 / protoc --decode_raw / 夹具侧 otlp-census.py），且必须带语义锚点——protoc --decode_raw 不带 schema，接不住字段号错位（首轮实证，见报告 §10.1）".to_string());
    limits
}

/// §22.2 结论分类。误归属或未达条件直接判红；有任一限制则 PASS_WITH_LIMITATIONS。
pub fn verdict_of(out: &Outcome, ctx: &Ctx) -> &'static str {
    let mis: usize = out.strategies.iter().map(|x| x.misattributed).sum();
    let cond_fail = out.conditions.iter().filter(|c| !c.pass).count();
    if mis > 0 || cond_fail > 0 {
        "FAIL"
    } else if !limitations(out, ctx).is_empty() {
        "PASS_WITH_LIMITATIONS"
    } else {
        "PASS"
    }
}

fn tail(s: &str, n: usize) -> String {
    s.lines()
        .rev()
        .take(n)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}
