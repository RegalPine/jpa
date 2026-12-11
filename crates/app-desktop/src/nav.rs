//! 一级导航模型（JPA-06-001 §6.1/§6.3，WP-P9-009）。
//!
//! P9 之前本文件只有 3 项 Live、其余 9 项以占位标注「未实现」。P9 按裁定 **O4**
//! 全量翻转：**12 页全 Live**，名单以 06-001 §6.1 为唯一真相（计划 **C2**）。
//!
//! # 与旧名单的差别（C2 的落地，不新增第 13 页）
//!
//! 旧的 `View::ALL` 写的是 `Topology / Monitor / CPU / GC / Thread / Trace /
//! Diagnosis / Report`，与规范的 `JVM / Monitoring / Profiling / Threads / Traces /
//! Diagnostics / Investigations / Reports / Agent` 不同名也不同集。翻转后：
//!
//! - `Tasks` **不再是独立一级页**：它降级为 Overview 的任务面板区块 +
//!   Diagnostics 页的「Diagnostic Tasks」区块（§6.2 的 E2 本就归 Diagnostics）；
//! - `Topology` **不再是独立一级页**：并入 JVM 页的环境拓扑区块（§6.1 第 2 项
//!   的职责就是「JVM 实例和运行环境管理」）；
//! - 新增 `Investigations`（§6.2 F 支：Findings / Evidence / Root Causes）与
//!   `Agent`（§16：会话、计划、审批、证据引用；**O3** 下不接自然语言）。
//!
//! # 为什么这里没有占位机制
//!
//! 「未实现」标注的价值是防止界面伪装能力。12 页全 Live 之后，同一纪律换成另一
//! 个形态：**每页只画真出口给的数据，没有数据就如实写空态与理由**（见
//! [`crate::pages`] 每页开头的空态串）。因此占位枚举与 `reserved_note` 一并删除，
//! 留着它们只会给「新页先挂占位再填实现」留下退路。

use std::fmt;

/// 12 个一级视图，声明顺序即 §6.1 的编号顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum View {
    /// 1/12 全局状态和最近工作
    Overview,
    /// 2/12 JVM 实例和运行环境管理（含环境拓扑区块）
    Jvm,
    /// 3/12 实时指标和趋势
    Monitoring,
    /// 4/12 CPU 和方法 Profile
    Profiling,
    /// 5/12 Heap、对象图和引用链
    Memory,
    /// 6/12 线程、线程池和锁
    Threads,
    /// 7/12 Trace、Span 和调用链
    Traces,
    /// 8/12 在线诊断操作（含 §6.2 E2 的 Diagnostic Tasks）
    Diagnostics,
    /// 9/12 证据和根因调查
    Investigations,
    /// 10/12 分析报告
    Reports,
    /// 11/12 Agent 任务和工具调用
    Agent,
    /// 12/12 系统配置和安全设置
    Settings,
}

impl View {
    /// §6.1 的 12 项，顺序与规范逐字一致。
    pub const ALL: [View; 12] = [
        View::Overview,
        View::Jvm,
        View::Monitoring,
        View::Profiling,
        View::Memory,
        View::Threads,
        View::Traces,
        View::Diagnostics,
        View::Investigations,
        View::Reports,
        View::Agent,
        View::Settings,
    ];

    /// 导航条显示名（取 §6.1 原文，不做本地化，避免名单分叉）。
    pub const fn label(self) -> &'static str {
        match self {
            View::Overview => "Overview",
            View::Jvm => "JVM",
            View::Monitoring => "Monitoring",
            View::Profiling => "Profiling",
            View::Memory => "Memory",
            View::Threads => "Threads",
            View::Traces => "Traces",
            View::Diagnostics => "Diagnostics",
            View::Investigations => "Investigations",
            View::Reports => "Reports",
            View::Agent => "Agent",
            View::Settings => "Settings",
        }
    }

    /// §6.3 页面职责表原文，逐字对齐。
    ///
    /// 这份文案会在页头渲染出来：它是「这一页该回答什么问题」的界内可见契约，
    /// 而不是注释里的承诺——将来某页接了假数据时，读者能拿职责句当场对上。
    pub const fn duty(self) -> &'static str {
        match self {
            View::Overview => "全局状态和最近工作",
            View::Jvm => "JVM 实例和运行环境管理",
            View::Monitoring => "实时指标和趋势",
            View::Profiling => "CPU 和方法 Profile",
            View::Memory => "Heap、对象图和引用链",
            View::Threads => "线程、线程池和锁",
            View::Traces => "Trace、Span 和调用链",
            View::Diagnostics => "在线诊断操作",
            View::Investigations => "证据和根因调查",
            View::Reports => "分析报告",
            View::Agent => "Agent 任务和工具调用",
            View::Settings => "系统配置和安全设置",
        }
    }

    /// 本页数据的取数出口（`jpa-application` 的服务方法名）。
    ///
    /// 与「假数据」相对：每一页都必须能回答「这些数字从哪来」。这份清单同时是
    /// 离屏测试的断言依据（`tests/offscreen.rs` 逐页核对出口标签确实渲染出来），
    /// 所以它不是文档装饰而是可执行契约。
    pub const fn outlets(self) -> &'static [&'static str] {
        match self {
            View::Overview => &[
                "ApplicationService::snapshot_dto",
                "ApplicationService::doctor",
                "ApplicationService::list_tasks",
                "ApplicationService::list_datasets",
            ],
            View::Jvm => &[
                "MonitorService::jvm_list",
                "MonitorService::jvm_capabilities",
                "MonitorService::jvm_describe",
            ],
            View::Monitoring => &[
                "MonitorService::monitor_sample",
                "MonitorService::monitor_series",
            ],
            View::Profiling => &["CpuService::analyze", "CpuService::quality"],
            View::Memory => &["MemoryService::analyze"],
            View::Threads => &["ThreadService::analyze", "LockService::analyze"],
            View::Traces => &["TraceService::analyze"],
            View::Diagnostics => &[
                "DiagnosticService::diagnose",
                "ApplicationService::list_tasks",
            ],
            View::Investigations => &[
                "DiagnosisService::detect",
                "DiagnosisService::analyze",
                "DiagnosisService::baseline_board",
            ],
            View::Reports => &["report::{11 域}::render", "ReportFormat::parse"],
            View::Agent => &[
                "SkillRuntime::skill_ids",
                "SkillRuntime::run",
                "SkillRuntime::trails",
                "ApplicationService::audit_events",
            ],
            View::Settings => &[
                "ApplicationService::config_layers",
                "ApplicationService::config",
                "ApplicationService::set_config",
            ],
        }
    }

    /// 由显示名反查视图。
    pub fn from_label(label: &str) -> Option<View> {
        Self::ALL.into_iter().find(|view| view.label() == label)
    }

    /// 导航条完整列表（12 项，全部可进入）。
    pub fn nav_items() -> Vec<View> {
        Self::ALL.to_vec()
    }
}

impl fmt::Display for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §6.1 名单逐字对账：顺序与拼写都必须与规范一致（C2 的「唯一名单」口径）。
    #[test]
    fn navigation_lists_twelve_items_in_spec_order() {
        let labels: Vec<&str> = View::ALL.iter().copied().map(View::label).collect();
        assert_eq!(
            labels,
            vec![
                "Overview",
                "JVM",
                "Monitoring",
                "Profiling",
                "Memory",
                "Threads",
                "Traces",
                "Diagnostics",
                "Investigations",
                "Reports",
                "Agent",
                "Settings",
            ]
        );
    }

    /// **O4**：12 页全部可进入，界面上不再出现「未实现」。
    #[test]
    fn every_entry_is_live() {
        assert_eq!(View::ALL.len(), 12);
        for view in View::ALL {
            assert_eq!(
                View::from_label(view.label()),
                Some(view),
                "{} 必须能由显示名反查，否则导航项点不进去",
                view.label()
            );
            assert!(
                !view.duty().is_empty() && !view.outlets().is_empty(),
                "{} 必须同时有职责句与取数出口",
                view.label()
            );
        }
        assert_eq!(View::nav_items(), View::ALL.to_vec());
    }

    /// C2 的两处降级必须真的发生：旧名单里的 `Tasks`/`Topology` 不再是导航名。
    #[test]
    fn the_two_retired_names_are_not_navigation_entries() {
        for retired in [
            "Tasks",
            "Topology",
            "CPU",
            "GC",
            "Thread",
            "Trace",
            "Monitor",
            "Diagnosis",
            "Report",
        ] {
            assert!(
                View::from_label(retired).is_none(),
                "{retired} 仍在反查表里，说明 nav 没有按 §6.1 重写"
            );
        }
        // 而它们的内容并未消失：任务区块归 Overview + Diagnostics，拓扑归 JVM。
        assert!(View::Overview
            .outlets()
            .contains(&"ApplicationService::list_tasks"));
        assert!(View::Diagnostics
            .outlets()
            .contains(&"ApplicationService::list_tasks"));
        assert!(View::Jvm.outlets().contains(&"MonitorService::jvm_list"));
    }

    /// 标签唯一性：`from_label` 靠名字反查，重名会让两页共用一个命中区。
    #[test]
    fn labels_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for view in View::ALL {
            assert!(seen.insert(view.label()), "标签重复：{}", view.label());
        }
        assert_eq!(seen.len(), 12);
    }

    /// §6.3 职责表是规范原文，抄错就等于给「页面该显示什么」开了第二个真相。
    #[test]
    fn duties_quote_the_spec_table() {
        assert_eq!(View::Overview.duty(), "全局状态和最近工作");
        assert_eq!(View::Jvm.duty(), "JVM 实例和运行环境管理");
        assert_eq!(View::Monitoring.duty(), "实时指标和趋势");
        assert_eq!(View::Profiling.duty(), "CPU 和方法 Profile");
        assert_eq!(View::Memory.duty(), "Heap、对象图和引用链");
        assert_eq!(View::Threads.duty(), "线程、线程池和锁");
        assert_eq!(View::Traces.duty(), "Trace、Span 和调用链");
        assert_eq!(View::Diagnostics.duty(), "在线诊断操作");
        assert_eq!(View::Investigations.duty(), "证据和根因调查");
        assert_eq!(View::Reports.duty(), "分析报告");
        assert_eq!(View::Agent.duty(), "Agent 任务和工具调用");
        assert_eq!(View::Settings.duty(), "系统配置和安全设置");
        assert_eq!(View::Agent.to_string(), "Agent");
    }
}
