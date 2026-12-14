//! 组合报告（**M5**，`jpa report generate` 的排版层）。
//!
//! # 这一段为什么存在
//!
//! 现场那份最终报告是**手工拼**的：四份 HPROF 各出一份内存报告、若干份线程
//! 转各出一份线程报告，再由人把它们按「时间轴 → 线程 → 内存 → 根因 → 建议」
//! 的顺序装订成一份文档（痛点 20）。本模块只做**装订**这一件事。
//!
//! # 关键纪律：不重算，也不新建第 12 个渲染器
//!
//! 计划 M5 的关键决策是「读已落盘产物聚合，不重跑分析」。这里要把一条实现约束
//! 说清楚，否则读者会以为本层偷懒没有调 [`crate::memory::MemoryReport`]：
//!
//! 产品 DTO 里大量字段是 `&'static str`（[`crate::model::thread`] 的 `verdict` /
//! [`crate::model::diagnosis`] 的 `comparability` 等，十一个产品视图里共 48 处）。这类字段**无法从 JSON
//! 反序列化**——serde 只能把借用字符串活过输入的生命周期，活不进 `'static`。
//! 于是「把已落盘 JSON 读回 DTO 再调渲染器」这条路在现有契约下不成立，除非把
//! 那 48 处改成 `String`（那是改契约，不是加功能）。
//!
//! 因此本层吃的是**渲染产物**：各域报告先用各自的渲染器落成 `.md`
//! （`jpa report memory --format markdown --out …`），`report generate` 把它们
//! 装订成一份文档。判定与排版仍只有那 11 个渲染器做过，本模块**一个字都不重写**，
//! 只做三件事：标题降级、缺席说明、以及把 M3 已经算好的时间轴读数排在最前。
//!
//! # 缺席段必须说话
//!
//! 五段全部是 `Option`。缺某一段时渲染固定一行
//! （[`ABSENT_SECTION_LINE`]），**不静默跳过**——一份少了「根因」段的报告如果
//! 直接把该段抹掉，读者就会读成「没有根因问题」，这与 M2 的 `NOT_SNIFFABLE`、
//! M4 的 `NOT_SINGLETON_CLASSES` 是同一条纪律。

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::timeline::TimelinePoint;

/// 缺席段的固定话术（计划 M5 逐字）。
pub const ABSENT_SECTION_LINE: &str = "> 本节数据未提供，无法给出结论";

/// 一段已渲染正文 + 它是从哪些产物装订来的。
///
/// `artifacts` 逐条回显，是为了让读者能顺着报告里的每一段找回它的来源文件；
/// 装订层不合并、不改写正文，所以段里出现的每个数字都仍在某一份产物里。
#[derive(Debug, Clone, Serialize)]
pub struct RenderedSection {
    /// 参与装订的产物路径（按命令行顺序）
    pub artifacts: Vec<String>,
    /// 各域渲染器产出的 Markdown 正文（原样，仅标题降级）
    pub body: String,
}

impl RenderedSection {
    /// 由若干份产物正文构造（正文按顺序以空行相接，各自带一行来源回执）。
    #[must_use]
    pub fn new(entries: Vec<(String, String)>) -> Option<Self> {
        if entries.is_empty() {
            return None;
        }
        let mut body = String::new();
        let mut artifacts = Vec::with_capacity(entries.len());
        for (path, text) in entries {
            artifacts.push(path.clone());
            body.push_str(&format!("### 产物：`{path}`\n\n"));
            body.push_str(&shift_headings(&text));
            if !body.ends_with('\n') {
                body.push('\n');
            }
        }
        Some(Self { artifacts, body })
    }
}

/// 时间轴段（依赖 L1 的 `header_timestamp_ms` 与 M3 的聚合）。
///
/// `points` 是给机器读的读数，`body` 是 M3 那个渲染器出的人读正文——**同一条
/// 数据不给两套说法**，本层不重述任何读数。
#[derive(Debug, Clone, Serialize)]
pub struct TimelineSection {
    /// 排轴依据（`HEADER_TIMESTAMP | FILE_NAME`，取自 M3 的两档）
    pub ordering_basis: &'static str,
    /// 逐份读数（M3 排好序的原样透传）
    pub points: Vec<TimelinePoint>,
    /// 人读正文
    pub body: String,
    /// 口径说明（同样透传，本层不加话）
    pub notes: Vec<String>,
}

/// 一条建议。
#[derive(Debug, Clone, Serialize)]
pub struct Recommendation {
    /// 建议正文（**全部来自上游字段**：嗅探候选、降档理由、caveat 原文）
    pub text: String,
    /// 这句话是谁说的（产物字段路径，便于回查与反驳）
    pub origin: String,
}

/// 建议段（派生渲染）。
#[derive(Debug, Clone, Serialize)]
pub struct RecommendationSection {
    /// 症状来源：`DECLARED`（用户 `--symptom` 申报）或 `SNIFFED`（M2 嗅探）
    pub symptom_source: &'static str,
    /// 本次用于判定的症状类标签；嗅探无命中时 `None`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symptom_class: Option<String>,
    /// 逐条建议，每条都回指来源字段
    pub items: Vec<Recommendation>,
}

/// 一份组合报告的完整形状（五段，全 `Option`）。
#[derive(Debug, Clone, Serialize)]
pub struct CompositeReport {
    /// 采集时间轴
    pub timeline: Option<TimelineSection>,
    /// 线程与锁
    pub thread: Option<RenderedSection>,
    /// 内存
    pub memory: Option<RenderedSection>,
    /// 根因
    pub root_cause: Option<RenderedSection>,
    /// 建议与待采集清单
    pub recommendations: Option<RecommendationSection>,
    /// 装订回执：读不出的产物、参数与 `kind` 不一致、某段未产出的原因。
    ///
    /// 这一列必须进两个出口。装订层把退出码降到 `PARTIAL_SUCCESS` 却不说明
    /// 为什么降，等于让读者自己去猜少了哪一段——与「缺席段必须说话」是同一条
    /// 纪律。空数组不序列化（`SUCCESS` 时不该有噪音段）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disclosures: Vec<String>,
}

/// JSON 侧的信封。字段集合与其余报告同构，便于下游用同一套读取代码。
#[derive(Debug, Serialize)]
struct Envelope<'a> {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    /// 逐段在场性（`true` = 该段有内容）。缺席在 Markdown 里是一行话术，
    /// 在这里是一个布尔，两个出口都不静默。
    presence: Presence,
    #[serde(flatten)]
    report: &'a CompositeReport,
}

#[derive(Debug, Serialize)]
struct Presence {
    timeline: bool,
    thread: bool,
    memory: bool,
    root_cause: bool,
    recommendations: bool,
}

impl CompositeReport {
    /// 按格式渲染。
    #[must_use]
    pub fn render(&self, format: ReportFormat, generated_at_unix_ms: Option<i64>) -> String {
        match format {
            ReportFormat::Markdown => self.markdown(),
            ReportFormat::Json => self.json(generated_at_unix_ms),
        }
    }

    /// JSON 形态。缺席段序列化成 `null` 而不是被抹掉。
    #[must_use]
    pub fn json(&self, generated_at_unix_ms: Option<i64>) -> String {
        let envelope = Envelope {
            kind: "jpa-composite-report",
            // v1：首版。本信封的五段形状由计划 M5 定死，增删字段才升号。
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms,
            presence: Presence {
                timeline: self.timeline.is_some(),
                thread: self.thread.is_some(),
                memory: self.memory.is_some(),
                root_cause: self.root_cause.is_some(),
                recommendations: self.recommendations.is_some(),
            },
            report: self,
        };
        let value = serde_json::to_value(&envelope).expect("报告字段都可序列化");
        let mut text = serde_json::to_string_pretty(&value).expect("序列化不落盘失败");
        text.push('\n');
        text
    }

    /// Markdown 形态：装订一份给人看的文档。
    #[must_use]
    pub fn markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# JPA 综合诊断报告\n\n");
        out.push_str(&format!(
            "- 段呈现：{}（缺席的段在下方各留一行说明，**不等于该维度没有问题**）\n",
            self.presence_line()
        ));
        out.push_str(
            "\n## 免责声明\n\n\
             - 本报告是**已渲染产物的装订**，不重跑分析、不新增判定；\n\
             - 每一段的口径、候选与红线以该段来源产物为准，段内文字来自 `jpa report <域>`；\n\
             - 装订层唯一自己写的话是「本节数据未提供」这一句。\n",
        );

        out.push_str("\n## 采集时间轴\n\n");
        match &self.timeline {
            Some(section) => {
                out.push_str(&format!("- 排轴依据：`{}`\n\n", section.ordering_basis));
                out.push_str(&section.body);
                if !section.body.ends_with('\n') {
                    out.push('\n');
                }
                for note in &section.notes {
                    out.push_str(&format!("- {note}\n"));
                }
            }
            None => out.push_str(ABSENT_SECTION_LINE),
        }

        out.push_str("\n## 线程与锁\n\n");
        out.push_str(&section_or_absent(self.thread.as_ref()));
        out.push_str("\n## 内存\n\n");
        out.push_str(&section_or_absent(self.memory.as_ref()));
        out.push_str("\n## 根因\n\n");
        out.push_str(&section_or_absent(self.root_cause.as_ref()));

        out.push_str("\n## 建议与待采集清单\n\n");
        match &self.recommendations {
            Some(section) => {
                out.push_str(&format!("- 症状来源：`{}`\n", section.symptom_source));
                if let Some(class) = &section.symptom_class {
                    out.push_str(&format!("- 本次判定用的症状类：`{class}`\n"));
                }
                if section.items.is_empty() {
                    out.push_str(
                        "\n_（上游产物里没有给出建议项。空缺不等于无需行动——\
                         判定与降档理由都在上面各段里。）_\n",
                    );
                } else {
                    out.push_str("\n| # | 建议 | 来源 |\n| --- | --- | --- |\n");
                    for (idx, item) in section.items.iter().enumerate() {
                        out.push_str(&format!(
                            "| {} | {} | {} |\n",
                            idx + 1,
                            escape_cell(&item.text),
                            escape_cell(&item.origin)
                        ));
                    }
                    out.push_str(
                        "\n_（每条建议都是上游字段的原样搬运，装订层不新增结论、\
                         不改写措辞；「来源」列指明它出自哪一份产物的哪个字段。）_\n",
                    );
                }
            }
            None => out.push_str(ABSENT_SECTION_LINE),
        }

        if !self.disclosures.is_empty() {
            out.push_str("\n## 装订回执\n\n");
            for item in &self.disclosures {
                out.push_str(&format!("- {item}\n"));
            }
            out.push_str("\n_（以上逐条是装订层自己的观察，不含任何分析判定。）_\n");
        }
        out
    }

    /// 五段在场性的一行摘要（人读侧先给出「这份报告装订了几段」）。
    #[must_use]
    pub fn presence_line(&self) -> String {
        let rows: [(&str, bool); 5] = [
            ("时间轴", self.timeline.is_some()),
            ("线程", self.thread.is_some()),
            ("内存", self.memory.is_some()),
            ("根因", self.root_cause.is_some()),
            ("建议", self.recommendations.is_some()),
        ];
        rows.iter()
            .map(|(name, present)| format!("{name}={}", if *present { "有" } else { "未提供" }))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// 一段正文或固定缺席话术。
fn section_or_absent(section: Option<&RenderedSection>) -> String {
    match section {
        Some(body) => body.body.clone(),
        None => ABSENT_SECTION_LINE.to_string(),
    }
}

/// 把一段 Markdown 的 ATX 标题整体降一级（`#` → `##`）。
///
/// 装订必须保证整份文档只有一个 H1，否则目录与滚动定位会散。围栏代码块内的
/// `#` 是注释不是标题，因此**跳过**围栏；围栏按 CommonMark 的 ``` / ~~~ 识别。
#[must_use]
pub fn shift_headings(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len() + 16);
    let mut inside_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            inside_fence = !inside_fence;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if inside_fence || !trimmed.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        // 只有 `#` 连续前缀 + 后随空白才算标题（`#tag` 这类行不动）
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        let rest = &trimmed[hashes..];
        if !rest.starts_with(' ') && !rest.starts_with('\t') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        out.push_str(&"#".repeat(hashes + 1));
        out.push_str(rest);
        out.push('\n');
    }
    // 去掉本函数补的收尾换行，交由调用方统一控制段间空行
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

/// 表格单元里的竖线与换行会破表，装订时按原样搬运但做最小转义。
fn escape_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(body: &str) -> Option<RenderedSection> {
        RenderedSection::new(vec![("out/x.md".to_string(), body.to_string())])
    }

    #[test]
    fn every_absent_section_renders_the_fixed_line() {
        let report = CompositeReport {
            timeline: None,
            thread: None,
            memory: None,
            root_cause: None,
            recommendations: None,
            disclosures: Vec::new(),
        };
        let text = report.markdown();
        // 五段一处不落：静默少一段就是本模块存在的理由被推翻
        assert_eq!(
            text.matches(ABSENT_SECTION_LINE).count(),
            5,
            "缺席段必须逐段说话：{text}"
        );
        assert!(text.contains("不等于该维度没有问题"));
    }

    #[test]
    fn present_sections_are_stitched_without_rewriting_the_body() {
        let report = CompositeReport {
            timeline: None,
            thread: rendered("# JPA 线程分析报告\n\n- 线程数：10\n"),
            memory: rendered("# JPA 内存分析报告\n\n## 泄漏候选\n\n- 无\n"),
            root_cause: None,
            recommendations: None,
            disclosures: Vec::new(),
        };
        let text = report.markdown();
        assert!(text.contains("- 线程数：10"), "正文原样搬运：{text}");
        assert!(text.contains("## 泄漏候选"), "段内相对层次保留：{text}");
        // 装订层只动标题层级，不得改写段内的字段名与数字
        assert!(text.contains("## JPA 线程分析报告"), "H1 已降级：{text}");
        // 整份文档只有一个 H1：正文里的 `# 标题` 必须被降级，否则目录会散
        assert!(text.starts_with("# JPA 综合诊断报告"), "{text}");
        assert!(!text.contains("\n# "), "除首行外不得再有 H1：{text}");
    }

    #[test]
    fn headings_are_shifted_one_level_and_fenced_blocks_are_untouched() {
        let src = "# 标题\n\n## 小节\n\n```text\n# 这是注释\n```\n\n#tag 不是标题\n";
        let shifted = shift_headings(src);
        assert!(shifted.starts_with("## 标题"), "{shifted}");
        assert!(shifted.contains("### 小节"), "{shifted}");
        assert!(shifted.contains("# 这是注释"), "围栏内不得动：{shifted}");
        assert!(shifted.contains("#tag 不是标题"), "{shifted}");
    }

    #[test]
    fn json_keeps_absent_sections_visible_as_null() {
        let report = CompositeReport {
            timeline: None,
            thread: rendered("# T\n"),
            memory: None,
            root_cause: None,
            recommendations: Some(RecommendationSection {
                symptom_source: "SNIFFED",
                symptom_class: None,
                items: Vec::new(),
            }),
            disclosures: Vec::new(),
        };
        let value: serde_json::Value =
            serde_json::from_str(&report.json(None)).expect("JSON 是单一文档");
        assert_eq!(value["kind"], "jpa-composite-report");
        assert_eq!(value["schema_version"], 1);
        assert!(value["timeline"].is_null(), "缺席段在 JSON 里也必须在场");
        assert!(value["memory"].is_null());
        assert_eq!(value["presence"]["timeline"], false);
        assert_eq!(value["presence"]["thread"], true);
        // 空建议集是「上游没给」而不是「这一段没内容」，两者必须可分
        assert!(value["recommendations"]["items"].is_array());
        assert!(value["recommendations"]["symptom_class"].is_null());
    }

    #[test]
    fn the_stitching_layer_never_writes_a_verdict_word() {
        // 本模块自己写的只有固定话术，扫一遍装订层的措辞红线
        let report = CompositeReport {
            timeline: Some(TimelineSection {
                ordering_basis: "FILE_NAME",
                points: Vec::new(),
                body: String::new(),
                notes: Vec::new(),
            }),
            thread: None,
            memory: None,
            root_cause: None,
            recommendations: Some(RecommendationSection {
                symptom_source: "DECLARED",
                symptom_class: Some("GC_PRESSURE".to_string()),
                items: Vec::new(),
            }),
            disclosures: Vec::new(),
        };
        let text = report.markdown();
        for forbidden in ["内存泄漏", "确认泄漏", "缺陷", "错误", "必然是", "根因是"]
        {
            assert!(
                !text.contains(forbidden),
                "装订层出现判定词 {forbidden}：{text}"
            );
        }
    }

    #[test]
    fn no_entries_yields_no_section_rather_than_an_empty_one() {
        assert!(RenderedSection::new(Vec::new()).is_none());
    }

    #[test]
    fn multiple_artifacts_keep_their_order_and_each_carries_a_receipt() {
        let section = RenderedSection::new(vec![
            ("out/a.md".to_string(), "# A\n\n- 1\n".to_string()),
            ("out/b.md".to_string(), "# B\n\n- 2\n".to_string()),
        ])
        .expect("两份产物");
        assert_eq!(section.artifacts, vec!["out/a.md", "out/b.md"]);
        let first = section.body.find("out/a.md").expect("来源回执在");
        let second = section.body.find("out/b.md").expect("来源回执在");
        assert!(first < second, "装订顺序不得颠倒在文本里: {first} {second}");
    }

    #[test]
    fn a_disclosure_reaches_both_outlets_instead_of_only_the_exit_code() {
        let report = CompositeReport {
            timeline: None,
            thread: None,
            memory: None,
            root_cause: None,
            recommendations: None,
            disclosures: vec!["out/x.json：读不出来（权限）".to_string()],
        };
        assert!(report.markdown().contains("- out/x.json：读不出来（权限）"));
        let value: serde_json::Value =
            serde_json::from_str(&report.json(None)).expect("JSON 是单一文档");
        assert_eq!(value["disclosures"][0], "out/x.json：读不出来（权限）");
        // 无回执时不凭空多一段
        let clean = CompositeReport {
            disclosures: Vec::new(),
            ..report.clone()
        };
        assert!(!clean.markdown().contains("## 装订回执"));
        assert!(clean.json(None).contains("\"presence\""));
        assert!(
            !clean.json(None).contains("\"disclosures\""),
            "空回执不该序列化出一个空数组让下游当成异常"
        );
    }

    #[test]
    fn table_cells_are_escaped_so_a_caveat_cannot_break_the_table() {
        assert_eq!(escape_cell("a|b"), "a\\|b");
        assert_eq!(escape_cell("第一行\n第二行"), "第一行 第二行");
    }
}
