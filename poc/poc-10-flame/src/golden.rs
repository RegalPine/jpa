//! `tests/golden/profile/*.yaml` 的期望表解析（无 yaml 依赖）。
//!
//! 为什么手写而不是引 crate：`--offline` 下零新增外部依赖是本轮硬约束（P4 计划
//! 「依赖不可得」风险条）。golden 表的结构是**我们自己定义的**（Stage 0.1），
//! 需要的只有三块：表头标量、`frames:` 的 `{ self, total }` 映射、
//! `differential_verdicts:` 的列表。逐行取键值比引一个 yaml 解析器更可审计——
//! 期望表本身出错时，读表代码必须能被单独证伪。

use serde::Serialize;

/// `frames:` 里的一条：按名聚合的期望 Self/Total。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GoldenFrame {
    pub name: String,
    pub self_w: f64,
    pub total_w: f64,
}

/// `differential_verdicts:` 里的一条：差分前置判定的期望。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GoldenVerdict {
    pub baseline: String,
    pub target: String,
    /// `COMPARABLE` / `COMPARABLE_WITH_WARNING` / `NORMALIZATION_REQUIRED` / `NOT_COMPARABLE`
    pub verdict: String,
    /// 期望的不可比/降级的差异轴（JPA-02-003 §12.3 词表）
    pub reasons: Vec<String>,
    /// `COMPARABLE` 且自身对自身的期望 Δ
    pub delta_total: Option<f64>,
}

/// 一份完整期望表。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Golden {
    pub id: String,
    pub profile_type: String,
    pub unit: String,
    pub total_weight: f64,
    pub stack_count: u64,
    pub depth_max: u64,
    pub frames: Vec<GoldenFrame>,
    /// `deep_chain` 规则展开出的中间帧（`total_each` / `depth` / `leaf`）。
    pub deep_chain: Option<DeepChain>,
    pub verdicts: Vec<GoldenVerdict>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeepChain {
    pub total_each: f64,
    pub depth: u64,
    pub leaf: String,
}

impl Golden {
    /// 逐帧期望表（含 `deep_chain` 展开的中间帧，`self = 0`）。
    ///
    /// 展开是必须的：`Σ Self == total_weight` 这条最强断言，如果不把 d0..d48 计入，
    /// 就少 49 个 self=0 的帧——不影响求和；但**逐帧对账**会漏掉 49 个 total 断言，
    /// 深栈聚合错算（比如把链截断）就抓不住。
    pub fn all_frames(&self) -> Vec<GoldenFrame> {
        let mut out = self.frames.clone();
        if let Some(dc) = &self.deep_chain {
            let leaf = self.frames.iter().find(|f| f.name == dc.leaf);
            let leaf_total = leaf.map(|f| f.total_w).unwrap_or(dc.total_each);
            let leaf_self = leaf.map(|f| f.self_w).unwrap_or(dc.total_each);
            for i in 0..dc.depth {
                let name = format!("deep.d{i}");
                // 表里已经逐行登记过的帧不重复展开：重复行会让「期望行数」这个
                // 对账指标失真（GD-P12 就把 leaf deep.d49 显式写了出来）
                if self.frames.iter().any(|f| f.name == name) {
                    continue;
                }
                if name == dc.leaf {
                    out.push(GoldenFrame {
                        name,
                        self_w: leaf_self,
                        total_w: leaf_total,
                    });
                } else {
                    out.push(GoldenFrame {
                        name,
                        self_w: 0.0,
                        total_w: dc.total_each,
                    });
                }
            }
        }
        out
    }
}

fn num(s: &str) -> Option<f64> {
    s.trim().trim_end_matches(',').parse::<f64>().ok()
}

/// 从 `{ self: 1,   total: 37 }` 取两个数。
fn brace_pair(v: &str) -> Option<(f64, f64)> {
    let inner = v.trim().trim_start_matches('{').trim_end_matches('}');
    let mut self_w = None;
    let mut total_w = None;
    for part in inner.split(',') {
        let Some((k, n)) = part.split_once(':') else {
            continue;
        };
        match k.trim() {
            "self" => self_w = num(n),
            "total" => total_w = num(n),
            _ => {}
        }
    }
    Some((self_w?, total_w?))
}

/// 剥掉行尾注释（`#` 之后的内容）。表里的注释是给人事后看的，不是数据。
fn strip_comment(line: &str) -> &str {
    match line.split_once('#') {
        Some((v, _)) => v.trim_end(),
        None => line,
    }
}

/// 解析期望表。缺必需字段返回 `None`（调用方必须把它当**失败**，见 POC-05 §8.5）。
pub fn parse(text: &str) -> Option<Golden> {
    let mut id = None;
    let mut profile_type = None;
    let mut unit = None;
    let mut total_weight = None;
    let mut stack_count = None;
    let mut depth_max = None;
    let mut frames = Vec::new();
    let mut deep: Option<(Option<f64>, Option<u64>, Option<String>)> = None;
    let mut verdicts: Vec<GoldenVerdict> = Vec::new();

    // 状态机：`frames:` / `deep_chain:` / `differential_verdicts:` 三个块。
    enum Block {
        Top,
        Frames,
        Deep,
        Verdicts,
    }
    let mut block = Block::Top;
    let mut cur: Option<GoldenVerdict> = None;

    for raw in text.lines() {
        let line = strip_comment(raw);
        if line.trim().is_empty() {
            continue;
        }
        let indented = line.starts_with(' ');
        let key_line = line.trim_start();
        let Some((k, v)) = key_line.split_once(':') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();

        if !indented {
            // 顶格键 = 换块
            match k {
                "frames" => block = Block::Frames,
                "deep_chain" => block = Block::Deep,
                "differential_verdicts" => block = Block::Verdicts,
                "notes" => block = Block::Top,
                _ if !v.is_empty() => match k {
                    "id" => id = Some(v.to_string()),
                    "profile_type" => profile_type = Some(v.to_string()),
                    "unit" => unit = Some(v.to_string()),
                    "total_weight" => total_weight = num(v),
                    "stack_count" => stack_count = num(v).map(|n| n as u64),
                    "depth_max" => depth_max = num(v).map(|n| n as u64),
                    _ => {}
                },
                _ => block = Block::Top,
            }
            continue;
        }

        match block {
            Block::Frames => {
                if let Some((s, t)) = brace_pair(v) {
                    frames.push(GoldenFrame {
                        name: k.to_string(),
                        self_w: s,
                        total_w: t,
                    });
                }
            }
            Block::Deep => match k {
                "total_each" => deep.get_or_insert((None, None, None)).0 = num(v),
                "depth" => deep.get_or_insert((None, None, None)).1 = num(v).map(|n| n as u64),
                "leaf" => deep.get_or_insert((None, None, None)).2 = Some(v.to_string()),
                _ => {}
            },
            Block::Verdicts => {
                // 列表项：`- baseline: GD-P13`（缩进后仍以 `-` 开头）
                if let Some(rest) = key_line.strip_prefix('-') {
                    if let Some(prev) = cur.take() {
                        verdicts.push(prev);
                    }
                    let mut g = GoldenVerdict {
                        baseline: String::new(),
                        target: String::new(),
                        verdict: String::new(),
                        reasons: Vec::new(),
                        delta_total: None,
                    };
                    let (kk, vv) = rest.trim().split_once(':').unwrap_or(("baseline", ""));
                    match kk.trim() {
                        "baseline" => g.baseline = vv.trim().to_string(),
                        "target" => g.target = vv.trim().to_string(),
                        "verdict" => g.verdict = vv.trim().to_string(),
                        _ => {}
                    }
                    cur = Some(g);
                } else if let Some(g) = cur.as_mut() {
                    match k {
                        "baseline" => g.baseline = v.to_string(),
                        "target" => g.target = v.to_string(),
                        "verdict" => g.verdict = v.to_string(),
                        "reasons" => {
                            g.reasons = v
                                .trim_start_matches('[')
                                .trim_end_matches(']')
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
                        "delta_total" => g.delta_total = num(v),
                        _ => {}
                    }
                }
            }
            Block::Top => {}
        }
    }
    if let Some(g) = cur.take() {
        verdicts.push(g);
    }

    let deep_chain = deep.and_then(|(t, d, l)| {
        Some(DeepChain {
            total_each: t?,
            depth: d?,
            leaf: l?,
        })
    });

    Some(Golden {
        id: id?,
        profile_type: profile_type?,
        unit: unit?,
        total_weight: total_weight?,
        stack_count: stack_count?,
        depth_max: depth_max?,
        frames,
        deep_chain,
        verdicts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# 注释
id: GD-T
profile_type: CPU
unit: samples
total_weight: 12
stack_count: 2
depth_max: 3
frames:
  main:  { self: 0, total: 12 }   # 行尾注释必须被剥掉
  a:     { self: 7, total: 7 }
  deep.d2: { self: 5, total: 5 }
deep_chain:
  total_each: 5
  depth: 3
  leaf: deep.d2
notes: |
  不该被读成数据
differential_verdicts:
  - baseline: GD-T
    target: GD-U
    verdict: NOT_COMPARABLE
    reasons: [profile_type, weight_unit]
  - baseline: GD-T
    target: GD-T
    verdict: COMPARABLE
    delta_total: 0
";

    #[test]
    fn parses_header_frames_and_verdicts() {
        let g = parse(SAMPLE).expect("表头完整");
        assert_eq!((g.stack_count, g.depth_max, g.total_weight), (2, 3, 12.0));
        assert_eq!(g.frames.len(), 3);
        assert_eq!(g.frames[0].total_w, 12.0);
        assert_eq!(g.frames[0].self_w, 0.0);
        assert_eq!(g.verdicts.len(), 2);
        assert_eq!(g.verdicts[0].verdict, "NOT_COMPARABLE");
        assert_eq!(
            g.verdicts[0].reasons,
            vec!["profile_type".to_string(), "weight_unit".to_string()]
        );
        assert_eq!(g.verdicts[1].delta_total, Some(0.0));
    }

    #[test]
    fn deep_chain_expands_to_every_intermediate_frame() {
        let g = parse(SAMPLE).unwrap();
        let all = g.all_frames();
        // 3 个显式帧 + d0/d1（self=0,total=5），d2 已在显式表里，不重复计
        let d0 = all.iter().find(|f| f.name == "deep.d0").expect("d0 已展开");
        assert_eq!((d0.self_w, d0.total_w), (0.0, 5.0));
        assert_eq!(all.iter().filter(|f| f.name == "deep.d2").count(), 1);
    }

    #[test]
    fn missing_header_field_is_none_not_zero() {
        // 表头缺 `total_weight` 时必须整体失败：静默补 0 会让对账变成「0 == 0」的假绿
        let broken = SAMPLE.replace("total_weight: 12\n", "");
        assert!(parse(&broken).is_none());
    }
}
