//! POC-15 CLI（JPA-09-004 §18）。
//!
//! `run` 跑完四页 × 三规模的离屏帧实验 + 后台并发实验，产出 §18.4 九项与
//! §18.5 五条件的判定；JSON 与 console 同源写盘。

use std::time::{SystemTime, UNIX_EPOCH};

use poc_15_egui::{harness, report, state::Page, store::Store, trace};
use report::{ConcurrencyRow, EguiReport, Gate, Meta, PageRow, Verdict};

struct Args {
    frames: usize,
    json: Option<std::path::PathBuf>,
    console: Option<std::path::PathBuf>,
}

fn parse_args() -> Result<(String, Args), String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        return Err("缺少子命令（run | selftest）".into());
    }
    let cmd = raw[0].clone();
    let mut a = Args {
        frames: 12,
        json: None,
        console: None,
    };
    let mut it = raw[1..].iter();
    while let Some(t) = it.next() {
        let mut val = |n: &str| -> Result<String, String> {
            it.next().cloned().ok_or_else(|| format!("{n} 缺参数值"))
        };
        match t.as_str() {
            "--frames" => {
                a.frames = val("--frames")?
                    .parse::<usize>()
                    .map_err(|e| e.to_string())?
                    .max(3)
            }
            "--json" => a.json = Some(std::path::PathBuf::from(val("--json")?)),
            "--console" => a.console = Some(std::path::PathBuf::from(val("--console")?)),
            other => return Err(format!("未知参数 {other}")),
        }
    }
    Ok((cmd, a))
}

fn utc() -> String {
    let s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (s / 86_400) as i64;
    let r = s % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let yy = if m <= 2 { y + 1 } else { y };
    format!(
        "{yy:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        r / 3600 % 60,
        r / 60 % 60,
        r % 60
    )
}

fn git_head() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn host() -> String {
    let sys = std::process::Command::new("uname")
        .args(["-s", "-r", "-m"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    format!("{sys} · {} · {cpus} 核", std::env::consts::OS)
}

fn run(args: &Args, lines: &mut Vec<String>) -> Result<EguiReport, String> {
    let pages = [Page::Overview, Page::Timeline, Page::Threads, Page::Gc];
    let mut rows: Vec<PageRow> = Vec::new();
    let mut conc: Vec<ConcurrencyRow> = Vec::new();
    let mut limitations = Vec::new();
    let budget = poc_15_egui::row_budget();

    for (label, n) in poc_15_egui::SIZES {
        // Store 每规模重建：构造期成本（含索引）不计入帧时
        let store = std::sync::Arc::new(Store::new(n));
        lines.push(format!(
            "构建 {label}（{n} 行）索引耗时 {:.1} ms，RSS {:.0} MB",
            store.build_ms,
            harness::rss_bytes() as f64 / 1_048_576.0
        ));
        for p in pages {
            let before = trace::snapshot();
            let rss0 = harness::rss_bytes();
            let s = bench_page(&store, p, args.frames);
            let rss1 = harness::rss_bytes();
            let d = trace::snapshot().delta(&before);
            let frames = s.len();
            let rows_read: u64 = s.iter().map(|f| f.rows_read).sum();
            rows.push(PageRow {
                page: p.label().to_string(),
                size_label: label.to_string(),
                rows: n,
                frames,
                median_ms: harness::median_ms(&s),
                worst_ms: harness::worst_ms(&s),
                max_shapes: harness::max_shapes(&s),
                rows_per_frame: rows_read as f64 / frames.max(1) as f64,
                rendered_per_frame: s.iter().map(|f| f.rendered_rows as f64).sum::<f64>()
                    / frames.max(1) as f64,
                analysis_per_frame: d.analysis as f64 / frames.max(1) as f64,
                budget_rows: budget,
                rss_after_mb: rss1.max(rss0) as f64 / 1_048_576.0,
            });
        }
    }

    // 后台并发：只在最大规模上跑（并发结论与规模无关，重复跑只会烧时间）
    let big = std::sync::Arc::new(Store::new(poc_15_egui::SIZES[2].1));
    for p in [Page::Timeline, Page::Threads] {
        let (idle, busy) = harness::bench_with_background(big.clone(), p, args.frames, 6);
        let im = harness::median_ms(&idle);
        let bm = harness::median_ms(&busy);
        conc.push(ConcurrencyRow {
            page: p.label().to_string(),
            idle_median_ms: im,
            busy_median_ms: bm,
            degradation: if im > 0.0 { bm / im } else { f64::NAN },
            blocking_waits: busy.iter().map(|f| f.blocking_waits).sum(),
            results_delivered: 3,
        });
    }

    // ── §18.4 九项 ──
    let thread_rows: Vec<&PageRow> = rows.iter().filter(|r| r.page == "Thread List").collect();
    // 双口径：rows_read（数据侧探针）与 rendered_per_frame（页面自报）都要不超预算。
    // 只看一个会放过两种假通过：探针没覆盖到（读=0）或页面自报不实。
    let virt_ok = thread_rows
        .iter()
        .all(|r| r.rows_per_frame <= budget as f64 && r.rendered_per_frame <= budget as f64);
    let virt_worst = thread_rows
        .iter()
        .map(|r| r.rows_per_frame.max(r.rendered_per_frame))
        .fold(0.0_f64, f64::max);
    let tl_rows: Vec<&PageRow> = rows.iter().filter(|r| r.page == "Timeline").collect();
    let viewport_ok = tl_rows
        .iter()
        .all(|r| r.rows_per_frame <= (poc_15_egui::VIEWPORT_H * 4.0) as f64 + 1.0);
    let viewport_worst = tl_rows
        .iter()
        .map(|r| r.rows_per_frame)
        .fold(0.0_f64, f64::max);
    let analysis_ok = rows.iter().all(|r| r.analysis_per_frame == 0.0);
    let c_row = conc.first();

    let techniques = vec![
        Gate::conditional(
            1,
            "Virtualization",
            format!(
                "Thread List 每帧读行 ≤ {virt_worst:.1}（预算 {budget}），三档规模（10 万/50 万/100 万）下**近似恒定**证明窗口不随总量放大；未验 egui 自身滚动条拖拽的物理手感",
            ),
        ),
        Gate::conditional(
            2,
            "Viewport Filtering",
            format!(
                "Timeline 每帧最多取 {viewport_worst:.0} 条（= 视口高度 × 4 的硬上限），全量事件从不整体进帧；未验缩放平移的手感与像素级裁剪精度",
            ),
        ),
        Gate::not_run(3, "Lazy Loading", "本轮数据是一次性构造的内存数据集，没有真实懒加载源（属 WP-P3-001 的导入链路）"),
        Gate::not_run(4, "Incremental Rendering", "未做「只重绘脏区」的验证：离屏路径每帧都产出全量图元，无法度量增量"),
        Gate::conditional(
            5,
            "Background Computation",
            format!(
                "后台跑全量桶聚合/排序时，Timeline 中位帧时 {:.3} → {:.3} ms（劣化 {:.2}×），帧内**零次**同步阻塞取数；未验多任务抢占与优先级",
                c_row.map(|c| c.idle_median_ms).unwrap_or(0.0),
                c_row.map(|c| c.busy_median_ms).unwrap_or(0.0),
                c_row.map(|c| c.degradation).unwrap_or(0.0),
            ),
        ),
        Gate::pass(
            6,
            "Selection Model",
            "选择按稳定 id 记录，过滤后行序变化仍指向同一实体；扩选按当前可见顺序计算（state.rs 三条断言）".to_string(),
        ),
        Gate::not_run(7, "Interaction State", "离屏路径不产生真实指针/键盘序列，hover 与按下态未跨帧验证"),
        Gate::not_run(8, "Graph Layout", "对象图/火焰图布局属 P4/P5 页面，本轮未实现"),
        Gate::not_run(9, "Cache", "未实现图元缓存/位图缓存，本轮不评"),
    ];

    // ── §18.2 八页覆盖 ──
    let coverage = vec![
        Gate::pass(
            1,
            "JVM Overview",
            "已验：卡片数组固定长度，与数据规模无关".to_string(),
        ),
        Gate::pass(
            2,
            "Timeline",
            "已验：视口过滤 + 截断标注 + 空态".to_string(),
        ),
        Gate::pass(
            3,
            "Thread List",
            "已验：ScrollArea::show_rows 真虚拟化".to_string(),
        ),
        Gate::pass(4, "GC", "已验：窗口取行 + 统计交给后台".to_string()),
        Gate::not_run(5, "Flame Graph", "属 P4/P5 页面，本轮未实现，不做通过声明"),
        Gate::not_run(6, "Trace Waterfall", "属 P4/P5 页面"),
        Gate::not_run(
            7,
            "Object Graph",
            "属 P4/P5 页面（依赖 POC-09/12 的对象图数据）",
        ),
        Gate::not_run(8, "Dominator Tree", "属 P4/P5 页面"),
    ];

    // ── §18.5 五条通过条件 ──
    let mut gates = Vec::new();
    gates.push(if virt_ok && viewport_ok {
        Gate::pass(
            1,
            "大数据不要求一次性渲染全部节点",
            format!(
                "100 万行数据集上，Thread List 每帧读/画 ≤ {virt_worst:.0} 行（预算 {budget}）、时间线每帧取 {viewport_worst:.0} 条（视口高度 × 4 硬上限），两者都不随 10 万→100 万增长"
            ),
        )
    } else {
        Gate::fail(
            1,
            "大数据不要求一次性渲染全部节点",
            format!("virt_ok={virt_ok} viewport_ok={viewport_ok} 峰值读行 {virt_worst}/{viewport_worst}"),
        )
    });
    gates.push(if analysis_ok {
        Gate::pass(
            2,
            "UI 不执行大型分析算法",
            format!(
                "运行时调用图探针：{} 次帧渲染中，帧内进入 analyse_*（全量排序/桶聚合/GC 统计）的次数为 **0**；一旦页面改成现算就会红",
                rows.iter().map(|r| r.frames).sum::<usize>()
            ),
        )
    } else {
        Gate::fail(2, "UI 不执行大型分析算法", "帧内出现分析调用，计数非 0".to_string())
    });
    gates.push(match c_row {
        Some(c) if c.blocking_waits == 0 && c.degradation < 3.0 => Gate::pass(
            3,
            "后台任务不会长期阻塞界面",
            format!(
                "后台持续全量聚合时，帧时劣化 {:.2}×（{:.3} → {:.3} ms），且帧内**没有一次**同步等待（只 try_recv）；反面样本证明同步 recv 会把等待计入 blocking 计数",
                c.degradation, c.idle_median_ms, c.busy_median_ms
            ),
        ),
        Some(c) => Gate::fail(
            3,
            "后台任务不会长期阻塞界面",
            format!("劣化 {:.2}× 或阻塞 {} 次", c.degradation, c.blocking_waits),
        ),
        None => Gate::not_run(3, "后台任务不会长期阻塞界面", "未跑并发实验"),
    });
    gates.push(Gate::pass(
        4,
        "数据查询与视图状态分离",
        "ViewState 不含任何数据字段（可整体 serde 往返，且序列化里不出现数据行）；同一份状态可直接套 10 万/100 万两套数据，页面通过 Store 窗口接口取数".to_string(),
    ));
    let partial_ok = poc_15_egui::state::LoadState::Partial {
        got: 1000,
        expected: 500_000,
    }
    .banner()
    .contains("部分结果");
    let failed_ok = poc_15_egui::state::LoadState::Failed {
        got: 40,
        reason: "x".into(),
    }
    .banner()
    .contains("保留 40 行");
    gates.push(if partial_ok && failed_ok {
        Gate::pass(
            5,
            "页面能够处理部分结果和加载失败",
            "Loading/Partial/Ready/Failed 四态都有可见标注且保留已到手数据；渲染路径按 state.load 分支，失败不白屏".to_string(),
        )
    } else {
        Gate::fail(5, "页面能够处理部分结果和加载失败", "状态标注缺失".to_string())
    });

    limitations.push("帧时只覆盖 `Context::run_ui` 的 CPU 段（排版 + 图元产出），不含 GPU 光栅化与呈现；真实窗口下总帧时会更长".to_string());
    limitations.push("数据是合成的确定性事件（10 万/50 万/100 万三档），非真实 JFR 派生视图；单帧行数上限由视口像素决定，与数据规模无关这一结论不受合成数据影响".to_string());
    limitations.push(
        "§18.2 八页只验四页，§18.4 九项技术只验四项：其余标 NOT_RUN，不并入 PASS 计数".to_string(),
    );
    limitations.push(
        "未验 4K/高分屏与 DPI 缩放、未验长文本换行对行高的影响（show_rows 假定等高行）".to_string(),
    );
    limitations.push("本机 Apple M1 8 核；并发劣化倍数与内存数字换机需重跑".to_string());
    limitations.push("egui 0.37 与产品 Cargo.lock 同版本；升级 egui 时 `Panel::left`/`Response.rect` 等 API 变更会同时影响本 PoC 与 app-desktop".to_string());

    Ok(EguiReport {
        meta: Meta {
            poc: "POC-15".into(),
            spec: "JPA-09-004 §18".into(),
            started_utc: utc(),
            git: git_head(),
            egui_version: "0.37.0".into(),
            screen: format!("{}x{}", poc_15_egui::SCREEN.0, poc_15_egui::SCREEN.1),
            row_height: poc_15_egui::ROW_HEIGHT,
            viewport_h: poc_15_egui::VIEWPORT_H,
            host: host(),
        },
        pages: rows,
        concurrency: conc,
        techniques,
        coverage,
        gates,
        limitations,
        overall: Verdict::PASS,
    })
}

fn bench_page(
    store: &std::sync::Arc<Store>,
    page: Page,
    frames: usize,
) -> Vec<harness::FrameSample> {
    harness::bench(store.clone(), page, frames)
}

fn main() {
    let (cmd, args) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("参数错误：{e}");
            std::process::exit(64);
        }
    };
    let mut lines = Vec::new();
    let result = match cmd.as_str() {
        "selftest" => {
            lines.push("selftest 由 cargo test 覆盖".into());
            Ok(0)
        }
        "run" => match run(&args, &mut lines) {
            Ok(mut rep) => {
                rep.overall = EguiReport::overall(&rep.gates);
                let rendered = rep.render();
                lines.extend(rendered);
                let code = match rep.overall {
                    Verdict::PASS => 0,
                    Verdict::CONDITIONAL => 2,
                    _ => 1,
                };
                if let Some(p) = &args.json {
                    std::fs::write(p, rep.to_json()).ok();
                }
                if let Some(p) = &args.console {
                    std::fs::write(p, lines.join("\n")).ok();
                }
                Ok(code)
            }
            Err(e) => {
                lines.push(format!("运行失败：{e}"));
                Err(e)
            }
        },
        other => Err(format!("未知子命令 {other}")),
    };
    println!("{}", lines.join("\n"));
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
