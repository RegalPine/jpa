//! JVM 运行时身份事实（R2 折中方案 / `JPA-02-002 §7.5`、`JPA-04-012 §4.4`、`§16.5`）。
//!
//! # 为什么要有这个结构，而不是直接用 [`crate::process::ProcessIdentity`]
//!
//! [`ProcessIdentity`] 是**操作系统进程身份**：`host_id + pid + 启动时刻`三件套齐全才成立
//! （§7.5 明令禁止拿 PID 单独当身份）。而离线分析拿到的往往是**数据集自己声明的身份线索**：
//!
//! | 来源 | 能给出什么 | 给不出什么 |
//! | --- | --- | --- |
//! | HPROF 文件头 | 采集时刻（epoch ms） | pid、主机 |
//! | Thread dump `Full thread dump …` 段 | JVM 版本串、JDK 主版本、首行 PID、时间行 | 主机、进程启动时刻 |
//! | JFR chunk header | 采集时刻、JVM 版本 | 进程启动时刻 |
//! | 用户 `--pid` | 一个 PID | 该 PID 属于哪台主机、哪次启动 |
//!
//! 这些线索**都不足以构成 [`ProcessIdentity`]**，但它们正是 §16.5「目标身份一致」这条判据
//! 在离线场景里唯一的原始材料。此前它们散落在各自 parser 的字段里，root-cause 侧只能看
//! `--pid`，于是「离线单份 dump 永远 unmet」这句话连差在哪都说不清。
//!
//! # 承重纪律：本层只承载事实，不做判定
//!
//! `JPA-02` 系列明文「领域层不做启发式」。因此本模块：
//!
//! 1. 全部字段是 `Option`——缺就是缺，**不得**用默认值、`0`、文件名或 mtime 补一个出来；
//! 2. 不含任何阈值、分类、打分逻辑（一致性判定住 `analysis-root-cause`）；
//! 3. 不含 `jvm_instance_id`：§7.5 的身份唯一性由 UUIDv7 承载，那是注册之后的事，
//!    本结构只是注册**之前**的原始线索集合。
//!
//! 相应地，§16.5 的闸门语义**不因本结构而放宽**：`target_identity_matches` 仍需证据目标与
//! 上下文目标一致才为真。本结构的用途是把「有哪些身份来源、缺哪一项」说清楚（见
//! [`JvmRuntimeIdentity::missing_facts`]）。

use serde::{Deserialize, Serialize};

/// 身份线索的出处（R2：身份来源多元化的记录位）。
///
/// 取值即「这条身份是从哪类原始事实里读出来的」。混用出处会让一致性判定失效：
/// 用户申报的 `--pid` 与 thread dump 自报的 PID 相同，说明的是「两份材料指向同一进程」，
/// 而不是「身份被确认了两次」。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IdentitySource {
    /// HPROF 文件头（`JPA-07-004 §8 Header`：只有采集时刻）
    HprofHeader,
    /// Thread dump 的 VM 级元数据（标题行 / 时间行 / 首行 PID）
    ThreadDumpVmMetadata,
    /// JFR chunk header（`JPA-02-009`，采集时刻 + JVM 版本）
    JfrChunk,
    /// 调用方申报（CLI `--pid`、Desktop 手填）
    UserSupplied,
    /// 出处不明：与任何来源比对时都只能得「不确定」，不得当成一致
    #[default]
    Unknown,
}

impl IdentitySource {
    /// 全部取值（用于报告侧穷举与测试对账）。
    pub const ALL: [IdentitySource; 5] = [
        IdentitySource::HprofHeader,
        IdentitySource::ThreadDumpVmMetadata,
        IdentitySource::JfrChunk,
        IdentitySource::UserSupplied,
        IdentitySource::Unknown,
    ];

    /// 稳定标签（进 `--json` 与报告文本，唯一出处）。
    pub const fn label(self) -> &'static str {
        match self {
            IdentitySource::HprofHeader => "HPROF_HEADER",
            IdentitySource::ThreadDumpVmMetadata => "THREAD_DUMP_VM_METADATA",
            IdentitySource::JfrChunk => "JFR_CHUNK",
            IdentitySource::UserSupplied => "USER_SUPPLIED",
            IdentitySource::Unknown => "UNKNOWN",
        }
    }

    /// 是否是可信的第二方来源：`Unknown` 不参与任何一致性陈述。
    pub const fn is_attributable(self) -> bool {
        !matches!(self, IdentitySource::Unknown)
    }
}

/// 一份数据集自报的 JVM 运行时身份线索（全部可缺）。
///
/// 构造方（parser / CLI）负责「读到了就填、读不到就 `None`」；本结构不校验取值合理性，
/// 因为「合理」是判定（住 analysis-*）。唯一例外是 [`Self::with_pid`]：PID 0 在 POSIX 上
/// 不是进程，把它收进来等于制造一个永远对不上的身份，故在边界上直接拒绝。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JvmRuntimeIdentity {
    /// 进程号。`None` = 该数据集没有自报 PID（不是「PID 未知所以 0」）。
    pub pid: Option<u32>,
    /// JVM 名称（标题行 `Full thread dump` 之后的那一段，如 `OpenJDK 64-Bit Server VM`）。
    pub vm_name: Option<String>,
    /// 版本括号内的原文（如 `21.0.2+13 mixed mode, sharing`）。注意 VM 名可以自带
    /// 括号（`Java HotSpot(TM) 64-Bit Server VM`），那一组不是版本括号。
    pub vm_version: Option<String>,
    /// JDK 主版本号（从版本串判出的数字；解析不出即 `None`）。
    ///
    /// 注意线程转储标题行括号里印的是 `java.vm.version`：JDK ≤ 8 那里是 HotSpot
    /// build 号（`25.432-b11` = JDK 8u432，不是 JDK 25），判定住在
    /// `parser-thread-dump`，本结构只承接到场事实（不在这里重新解释版本串）。
    pub jdk_major: Option<u32>,
    /// 进程启动时刻（epoch 毫秒）。数据集里没有这项事实时为 `None`——
    /// **不得**用文件 mtime 顶替，那是拷贝时刻不是启动时刻。
    pub started_at_ms: Option<u64>,
    /// 本份数据的采集时刻（epoch 毫秒）。HPROF 取文件头时间戳（`JPA-07-004 §8`），
    /// thread dump 取标题旁的 `2026-12-04 11:32:01` 时间行。
    pub captured_at_ms: Option<u64>,
    /// 这些事实的出处。一份身份只允许一个出处；多份材料各自成条，比对在 analysis 侧做。
    pub source: IdentitySource,
}

/// [`JvmRuntimeIdentity::missing_facts`] 使用的固定事实名序（进报告时顺序稳定，
/// 否则同一份数据两次分析给出两种「缺什么」清单）。
pub const IDENTITY_FACTS: [&str; 5] = [
    "pid",
    "vm_version",
    "jdk_major",
    "started_at_ms",
    "captured_at_ms",
];

impl JvmRuntimeIdentity {
    /// 带 PID 构造（`pid == 0` 视为「没有这项事实」，见类型文档）。
    #[must_use]
    pub fn with_pid(pid: Option<u64>, source: IdentitySource) -> Self {
        Self {
            // 收窄失败时宁缺不截：截断会把 4294967296 变成 0 号进程。
            pid: pid
                .filter(|value| *value != 0)
                .and_then(|value| u32::try_from(value).ok()),
            vm_name: None,
            vm_version: None,
            jdk_major: None,
            started_at_ms: None,
            captured_at_ms: None,
            source,
        }
    }

    /// 是否一条事实都没有（此时任何一致性陈述都不成立）。
    #[must_use]
    pub const fn has_no_fact(&self) -> bool {
        self.pid.is_none()
            && self.vm_name.is_none()
            && self.vm_version.is_none()
            && self.jdk_major.is_none()
            && self.started_at_ms.is_none()
            && self.captured_at_ms.is_none()
    }

    /// 已持有的事实条数（0..=5）。这是计数不是判定。
    #[must_use]
    pub fn fact_count(&self) -> usize {
        IDENTITY_FACTS
            .iter()
            .filter(|fact| self.holds(fact))
            .count()
    }
    /// 缺失的事实名（按 [`IDENTITY_FACTS`] 的稳定序）。
    ///
    /// 这个方法存在的理由：§16.5「目标身份一致」unmet 时，报告必须能说出**差在哪一项**，
    /// 而不是只重复一遍「不满足」。
    #[must_use]
    pub fn missing_facts(&self) -> Vec<&'static str> {
        IDENTITY_FACTS
            .iter()
            .filter(|fact| !self.holds(fact))
            .copied()
            .collect()
    }

    /// 某条事实的字符串形态（跨源比对与披露用的统一接口）。
    ///
    /// `None` = 该事实不在场。名字表取 [`IDENTITY_FACTS`]，另支持 `vm_name`（它不计入
    /// 事实计数，因为与 `vm_version` 同源同失）。未知名字返回 `None`。
    #[must_use]
    pub fn field(&self, fact: &str) -> Option<String> {
        match fact {
            "pid" => self.pid.map(|value| value.to_string()),
            "vm_version" => self.vm_version.clone(),
            "vm_name" => self.vm_name.clone(),
            "jdk_major" => self.jdk_major.map(|value| value.to_string()),
            "started_at_ms" => self.started_at_ms.map(|value| value.to_string()),
            "captured_at_ms" => self.captured_at_ms.map(|value| value.to_string()),
            _ => None,
        }
    }

    /// 某条事实是否在场（名字取自 [`IDENTITY_FACTS`]；未知名字按「不在场」处理）。
    #[must_use]
    fn holds(&self, fact: &str) -> bool {
        self.field(fact).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_identity_carries_no_fact_and_says_so() {
        // 「读不到」必须能被区分于「读到的是 0」：默认构造一条事实都不带。
        let empty = JvmRuntimeIdentity::default();
        assert!(empty.has_no_fact());
        assert_eq!(empty.fact_count(), 0);
        assert_eq!(empty.missing_facts(), IDENTITY_FACTS.to_vec());
        assert_eq!(empty.source, IdentitySource::Unknown);
    }

    #[test]
    fn pid_zero_is_refused_rather_than_recorded() {
        // POSIX 上没有 0 号进程身份；收下它只会造出一个永远对不上的身份。
        let none = JvmRuntimeIdentity::with_pid(Some(0), IdentitySource::UserSupplied);
        assert_eq!(none.pid, None);
        let absent = JvmRuntimeIdentity::with_pid(None, IdentitySource::UserSupplied);
        assert_eq!(absent.pid, None);
    }

    #[test]
    fn an_out_of_range_pid_is_dropped_not_truncated() {
        // 截断会把 2^32 变成 0：宁缺不假。
        let wide =
            JvmRuntimeIdentity::with_pid(Some(u64::from(u32::MAX) + 1), IdentitySource::JfrChunk);
        assert_eq!(wide.pid, None);
        assert_eq!(wide.source, IdentitySource::JfrChunk);
    }

    #[test]
    fn the_fact_vocabulary_is_stable_and_unique() {
        // 名字漂了会让 `missing_facts()` 的输出与规范文本对不上。
        assert_eq!(IDENTITY_FACTS.len(), 5);
        for (index, name) in IDENTITY_FACTS.iter().enumerate() {
            assert!(
                !IDENTITY_FACTS[..index].contains(name),
                "事实名重复：{name}"
            );
        }
    }

    #[test]
    fn every_identity_source_has_a_unique_label() {
        assert_eq!(IdentitySource::ALL.len(), 5);
        let labels: Vec<&str> = IdentitySource::ALL.iter().map(|s| s.label()).collect();
        for (index, label) in labels.iter().enumerate() {
            assert!(!labels[..index].contains(label), "标签重复：{label}");
        }
        assert!(!IdentitySource::Unknown.is_attributable());
        assert!(IdentitySource::HprofHeader.is_attributable());
    }

    #[test]
    fn the_identity_holds_no_verdict_fields() {
        // 守门（计划「风险与缓解 · domain 层污染」）：本结构只有事实字段。
        // 加一个 `is_confident: bool` 或 `matches(other)` 就是把判定搬进 domain。
        let identity = JvmRuntimeIdentity {
            pid: Some(78006),
            vm_name: Some("OpenJDK 64-Bit Server VM".to_string()),
            vm_version: Some("21.0.2+13".to_string()),
            jdk_major: Some(21),
            started_at_ms: None,
            captured_at_ms: Some(1_767_225_600_000),
            source: IdentitySource::ThreadDumpVmMetadata,
        };
        assert_eq!(identity.fact_count(), 4);
        assert_eq!(identity.missing_facts(), vec!["started_at_ms"]);
        // JSON 形态：缺省项仍要出现为 `null`，让下游能区分「字段没值」与「字段没实现」。
        let text = serde_json::to_string(&identity).expect("身份可序列化");
        assert!(
            text.contains("\"source\":\"THREAD_DUMP_VM_METADATA\""),
            "{text}"
        );
        assert!(text.contains("\"started_at_ms\":null"), "{text}");
    }
}
