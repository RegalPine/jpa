//! 文件识别与导入服务（JPA-09-002 WP-P3-001、计划 §7）。
//!
//! ## 本模块补的是哪一段
//!
//! P2 已交付 `jpa-data-access::ImportPipeline`，它把「登记 → 解析 → 落库 → 回填
//! 数据集」串成一条管线；但**没有任何调用方在管线之前做过独立判定**——文件是否可
//! 读、内容指纹是什么、识别结论有多可信、版本档位允不允许解析，这些结论只在管线
//! 内部一闪而过，失败时只剩一条 `JpaError`。于是「这份样本到底能不能进」在产品入口
//! 侧不可观测，而 WP-P3-001 的验收恰恰要求 `inspect` 能脱离导入单独出报告。
//!
//! 因此本模块的固定顺序是**先只读、后写入**：
//!
//! ```text
//! probe（纯只读，不碰存储） → inspect（识别 + 完整性 + 能力） → import（才写 storage）
//! ```
//!
//! 这不是保守，而是修一个真实的副作用：`ImportPipeline::import_into` 的第一步是
//! `raw().register()`，它把文件复制进 `raw/` 并置只读。一份识别失败的伪 JFR 若直接
//! 走管线，会在 `data_asset` 里留下一条永远解析不掉的记录——污染 §17.1 的可追溯性，
//! 还白占一倍磁盘。`ImportService::import` 因此在落库前先跑一次 `inspect` 门禁，
//! 不合格即返回错误且**不产生任何写入**，由用例
//! `a_rejected_file_leaves_no_registration_behind` 钉住。
//!
//! ## 「完整性校验」在这里具体查三样
//!
//! 计划 §7 写的是「sha256 / 大小 / magic」。三者各有不可替代的用途，缺一都留洞：
//!
//! | 项 | 字段 | 不可替代之处 |
//! | --- | --- | --- |
//! | SHA-256 | [`IntegrityProbe::fingerprint`] | 导入后与 `data_asset` 登记的指纹对账，证明落库内容没被改 |
//! | 大小 | [`IntegrityProbe::size_bytes`] | 在**读文件之前**就能判「超内存预算」，避免拖到解析中途才失败 |
//! | 魔数位置 | [`IntegrityProbe::magic_offset`] | 区分「真 JFR」与「magic 不在偏移 0 的伪 JFR」（§7 负例第 1 条） |
//!
//! 魔数只用于**留痕**而不是判定：判定权在 `parser-core::detector` 的六级优先级手里，
//! 本模块若自己按魔数下结论就会出现两份真相（detector 说 GcLog、service 说 Unknown）。
//! 所以 `magic_offset` 是「证据」，`format` 才是「结论」。
//!
//! ## 能力声明为什么是两个字段
//!
//! [`InspectReport::version_support`] 是**版本档位**（Full/Compatible/Experimental/
//! Unsupported，决定能不能解析），[`InspectReport::capabilities`] 是**功能位**
//! （流式/增量/断点恢复/部分结果，决定怎么调度）。计划 §7 要的「能力声明
//! Full/Compatible/Experimental/Unsupported」是前者；把两者混成一个字段会让
//! 「支持但很慢」与「不支持」看起来一样。

use std::path::{Path, PathBuf};

use jpa_data_access::{Carrier, ImportOutcome, ImportPipeline};
use jpa_data_format::{
    DataFormat, Inspection, IssueSeverity, ParseIssue, ParseOptions, ParserCapabilities,
    ParserRegistry, VersionSupport,
};
use jpa_kernel::{DatasetId, ExitCode, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{DatasetState, DatasetType, Fingerprint};

/// 已知载体的魔数表（仅用于留痕，见模块头）。
///
/// 只列「有固定前缀魔数」的三类：GC Log 与 Thread Dump 是纯文本，任何字节前缀
/// 断言都会误伤（`-Xlog` 装饰器可选、jcmd 与 jstack 抬头不同），故它们只能由
/// detector 的内容特征票判定。
const SIGNATURES: &[(&str, &[u8])] = &[
    ("JFR", b"FLR\0"),
    ("HPROF", b"JAVA PROFILE "),
    ("GZIP", &[0x1f, 0x8b]),
];

/// 魔数扫描窗口（64 KiB）。
///
/// 必须显著大于任何合法 header 长度：JFR chunk 的魔数按 §6.2 必在偏移 0，而一个
/// 「被 tar/pigz 包了一层」的伪样本，魔数会落在归档头之后。窗口取太小会让这类
/// 样本看起来「无魔数」，从而丢掉最能说明问题的那条证据。
const SCAN_WINDOW: u64 = 64 * 1024;

/// 纯只读的完整性探测（不产生任何存储写入，可安全地对任意路径调用）。
#[derive(Debug, Clone)]
pub struct IntegrityProbe {
    /// 被探测路径
    pub path: PathBuf,
    /// 路径是否存在
    pub exists: bool,
    /// 是否可打开并读到内容（存在 ≠ 可读，权限与目录都会失败在这里）
    pub readable: bool,
    /// 字节数（不可得为 0）
    pub size_bytes: u64,
    /// 权限位八进制文本（§19.1；非 unix 走 `jpa_storage::mode_of` 的回落分支）
    pub mode: String,
    /// 完整内容 SHA-256（`sha256:<hex>`，计算失败为 `None`）
    pub fingerprint: Option<String>,
    /// 首尾采样键（仅加速重复检测，**不得当作等价判定**，见 `Fingerprint` 模块头）
    pub identity: Option<String>,
    /// 起始字节的十六进制文本（最多 16 字节，供人复核）
    pub head_hex: String,
    /// 命中的魔数名（多个命中取最先出现者）
    pub magic_label: Option<&'static str>,
    /// 魔数实际出现的偏移（`None` = 扫描窗口内未命中）
    pub magic_offset: Option<u64>,
    /// 扩展名暗示的格式集合（detector 的第 6 级辅助线索，此处单独留痕）
    pub extension_formats: Vec<DataFormat>,
    /// 扩展名与内容结论是否一致（未判定内容时为 `None`）
    pub extension_agrees: Option<bool>,
    /// 失败原因（读权限、路径、哈希），诚实写出而不是留 0 假装「数据为 0」
    pub notes: Vec<String>,
}

impl IntegrityProbe {
    /// 魔数是否正好在偏移 0（真载体的必要条件）。
    #[must_use]
    pub const fn magic_at_zero(&self) -> bool {
        matches!(self.magic_offset, Some(0))
    }

    /// 结论摘要（一行，进日志与 CLI 输出，不含原文）。
    #[must_use]
    pub fn summary(&self) -> String {
        if !self.exists {
            return format!("{}：路径不存在", self.path.display());
        }
        let magic = match self.magic_offset {
            Some(0) => format!("魔数 {}@0", self.magic_label.unwrap_or("?")),
            Some(offset) => format!(
                "魔数 {}@{offset}（不在偏移 0）",
                self.magic_label.unwrap_or("?")
            ),
            None => "无已知魔数".to_string(),
        };
        format!(
            "{}：{} B，{magic}，权限 {}",
            self.path.display(),
            self.size_bytes,
            self.mode
        )
    }
}

/// 一份文件的识别 + 完整性 + 能力结论（可脱离导入单独产出）。
#[derive(Debug, Clone)]
pub struct InspectReport {
    /// 完整性探测
    pub probe: IntegrityProbe,
    /// 识别出的格式（未判定为 `None`）
    pub format: Option<DataFormat>,
    /// 选中的解析器与其版本
    pub parser_id: Option<String>,
    /// 解析器版本
    pub parser_version: Option<String>,
    /// 识别出的格式版本原文
    pub format_version: Option<String>,
    /// 版本档位（未判定为 `Unsupported`：宁可拒绝也不虚报）
    pub version_support: VersionSupport,
    /// 功能位
    pub capabilities: ParserCapabilities,
    /// 识别置信度标签（`Detection::confidence`，进报告不被吞掉）
    pub confidence: &'static str,
    /// 文件自身声明的数据产生时刻（epoch 毫秒）。
    ///
    /// HPROF 取文件头时间戳（`JPA-07-004` §8 Header），JFR 取通过可信区间
    /// 门的 chunk 起始时刻；其余格式在 detect 层没有可靠来源时为 `None`。
    /// **绝不用文件系统 mtime 顶替**——那是拷贝时刻不是采集时刻。
    /// 多份 dump 的时序还原（跨快照对比的第一手信号）依赖本字段。
    pub header_timestamp_ms: Option<u64>,
    /// 校验是否通过
    pub validation_ok: bool,
    /// 预估记录数（进度与资源预估用）
    pub estimated_records: Option<u64>,
    /// 合并后的问题清单（识别 + 校验两路）
    pub issues: Vec<ParseIssue>,
    /// 是否可直接进入解析
    pub ready: bool,
    /// 建议的数据集类型（§7 的 `--type` 缺省值）
    pub suggested_dataset_type: DatasetType,
    /// 可追溯定位能力（DoD-2：结果必须能退回原始字节）
    pub traceability: Traceability,
}

impl InspectReport {
    /// 「能不能进」→ 退出码。映射只写这一份，`data inspect` 与 `data import`
    /// 共用；否则同一个文件在两条命令下会得到两个码（本模块开头立的「不留两份
    /// 真相」在退出码上同样成立——脚本会按退出码决定是换文件还是升级工具）。
    ///
    /// 三分法而非一刀切，因为三种不合格的**处置动作**不同：
    ///
    /// | 情形 | 码 | 用户该做什么 |
    /// | --- | --- | --- |
    /// | 未判定格式（含歧义） | `CapabilityUnsupported`(6) | 换工具版本或显式 `--type`，换文件没用 |
    /// | 已判定但版本档位 Unsupported | `CapabilityUnsupported`(6) | 同上：能力边界问题 |
    /// | 已判定且档位允许、校验不过 | `ParseFailure`(11) | 内容真的不合规，换一份文件就能进 |
    ///
    /// 拒绝时**不会**用到 `DataIncomplete`(12)：那是「进去了一部分」的码，而门禁
    /// 拒绝意味着一条都没写（`a_rejected_file_leaves_no_registration_behind`）。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        if self.ready {
            return ExitCode::Success;
        }
        if self.format.is_none() || self.version_support == VersionSupport::Unsupported {
            return ExitCode::CapabilityUnsupported;
        }
        ExitCode::ParseFailure
    }
}

/// 可追溯定位结论：导入后能不能把一行数据退回文件的哪一处。
#[derive(Debug, Clone, Copy)]
pub struct Traceability {
    /// 载体类别标签（`text` / `binary`）
    pub carrier: &'static str,
    /// 是否有 byte range 定位（两类载体都应如此，否则 §5 追溯断言无从建立）
    pub byte_range: bool,
    /// 是否有行号（仅文本载体：管线会为文本建行号镜像）
    pub line_number: bool,
    /// 原始文件入库后是否被置只读（写路径不可污染证据）
    pub immutable_source: bool,
}

/// 已登记数据集的体检结论（§7 `inspect <id>` 分支）。
///
/// 与 [`InspectReport`] 不同源也不互替：前者回答「这份文件能不能进」，后者回答
/// 「已经进去的那些行现在是什么状态」。把它们合一个结构会出现「没读文件却有
/// record_count」这种字段来源不明的报告。
#[derive(Debug, Clone)]
pub struct DatasetReport {
    /// 数据集身份
    pub dataset_id: DatasetId,
    /// 所属工作区
    pub workspace_id: WorkspaceId,
    /// 数据集类型
    pub dataset_type: DatasetType,
    /// 状态标签（`DatasetState::label`）
    pub state_label: &'static str,
    /// 是否已达 READY（CLI 定退出码用，不让入口自己比较字符串）
    pub is_ready: bool,
    /// 是否为导入失败留下的 CORRUPTED
    pub is_corrupted: bool,
    /// 当前版本号（§13.3）
    pub dataset_version: u64,
    /// 已落库记录数
    pub record_count: u64,
    /// 归一化层占用字节
    pub size_bytes: u64,
    /// 质量状态标签
    pub quality_label: &'static str,
    /// schema 版本
    pub schema_version: i64,
    /// 源引用数量
    pub source_count: usize,
    /// 是否有清单
    pub has_manifest: bool,
    /// 解析会话摘要（按开始时刻升序）
    pub sessions: Vec<SessionSummary>,
    /// 存在已登记的缺口（Partial Result 必须显式登记，§16.3）
    pub has_gap: bool,
    /// 失败记录合计
    pub failed_records: u64,
    /// 结论（每条都是可行动的，不复述字段值）
    pub conclusions: Vec<String>,
}

impl DatasetReport {
    /// 体检结论对应的进程退出码建议。
    ///
    /// 与 `DoctorReport::exit_code()` 同一个模式：状态→退出码的映射只写一份，
    /// 否则 CLI 退 0 而 Desktop 报「不完整」，同一个数据集得到两个结论。
    ///
    /// - `CORRUPTED` → `DataIncomplete`：完整性失败，不是「部分可用」；
    /// - `CREATED` / `INGESTING` 也归入部分成功：它们表示导入未跑完，
    ///   拿它的行做分析等于拿半成品；
    /// - `ARCHIVED` → 成功：行仍在库里，只是文件去了冷存储，不是缺口。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        if self.is_corrupted {
            return ExitCode::DataIncomplete;
        }
        if self.has_gap || !self.is_ready || self.record_count == 0 {
            return ExitCode::PartialSuccess;
        }
        ExitCode::Success
    }
}

/// 数据集清单行（WP-P9-009：Desktop 12 页的 context selector 与 `jpa data list` 共用）。
///
/// 为什么不直接把 `Vec<DatasetRecord>` 递出去：那会让两个产品入口都声明
/// `jpa-storage` 依赖（JPA-09-003 §5.1 分层：入口不得触存储实现），并且把
/// 「这个数据集能不能拿去做分析」的判定留给入口各自比字符串——两处一比就分叉。
/// 这里只递标签与布尔，判定住在 [`DatasetReport::exit_code`] 同一侧。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DatasetRow {
    /// 数据集身份（字符串形态，入口直接展示与回传）
    pub dataset_id: String,
    /// 类型标签（`DatasetType::label`）
    pub type_label: &'static str,
    /// 状态标签（`DatasetState::label`）
    pub state_label: &'static str,
    /// 是否已达 READY
    pub is_ready: bool,
    /// 是否为导入失败留下的 CORRUPTED
    pub is_corrupted: bool,
    /// 质量标签（`IntegrityState::label`）
    pub quality_label: &'static str,
    /// 质量是否允许分析（`is_analyzable`，判定不外包给入口）
    pub analyzable: bool,
    /// 已落库记录数
    pub record_count: u64,
    /// 归一层占用字节
    pub size_bytes: u64,
    /// 数据集版本（§13.3）
    pub dataset_version: u64,
    /// 已登记的来源引用数
    pub source_count: usize,
}

impl DatasetRow {
    /// 该行能不能直接喂给下游分析（三入口共用同一判据，不各自比字符串）。
    #[must_use]
    pub fn usable(&self) -> bool {
        self.is_ready && self.analyzable && self.record_count > 0
    }

    /// 不可用时的如实理由（空态说明，不用假数据填空）。
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        if self.is_corrupted {
            return Some("数据集 CORRUPTED：导入失败留下的半成品".to_string());
        }
        if !self.is_ready {
            return Some(format!("数据集状态 {}，导入未终结", self.state_label));
        }
        if !self.analyzable {
            return Some(format!("质量状态 {} 不可分析", self.quality_label));
        }
        if self.record_count == 0 {
            return Some("零记录：不得据此判定样本内容为空".to_string());
        }
        None
    }
}

/// 一条解析会话的可观测摘要。
#[derive(Debug, Clone)]
pub struct SessionSummary {
    /// 会话身份
    pub session_id: String,
    /// 使用的解析器
    pub parser_id: String,
    /// 解析器版本
    pub parser_version: String,
    /// 会话状态标签
    pub status_label: &'static str,
    /// 已处理字节
    pub processed_bytes: u64,
    /// 成功记录数
    pub records_total: u64,
    /// 失败记录数
    pub records_failed: u64,
    /// 因置信度不足被限制的能力
    pub confidence_limit: Option<String>,
}

/// 一次 `jpa data import` 的完整意图（计划 §7）。
///
/// 为什么把参数收成一个结构而不是给方法加四个形参：入口只有 CLI与 Desktop 两处，
/// 而「`--type` 与 `--dataset` 相互矛盾」「预算小于单条记录上限」这类校验必须两处
/// 一致。放在应用层才能被用例钉住；写在 CLI 里就只能靠人手测试保证。
#[derive(Debug, Clone, Default)]
pub struct ImportRequest {
    /// 输入文件路径
    pub path: PathBuf,
    /// `--type`：数据集类型标签（大小写不敏感）；`None` = 按识别结论推断
    pub dataset_type: Option<String>,
    /// `--dataset`：追加导入的目标数据集 ID；`None` = 新建
    pub into_dataset: Option<String>,
    /// `--memory-limit`：解析内存预算上限（字节）；`None` = 用默认值
    pub memory_limit_bytes: Option<u64>,
}

/// 一次导入的完整回执。
#[derive(Debug, Clone)]
pub struct ImportReceipt {
    /// 管线产出的导入结果
    pub outcome: ImportOutcome,
    /// 回执时的数据集版本号（新建 = 1，追加导入 = 上一版 + 1）
    pub dataset_version: u64,
    /// 落库前的识别结论（与 `outcome.format` 必须一致，由用例钉住）
    pub inspect: InspectReport,
}

impl ImportReceipt {
    /// 落库的 `event_record` 行数。
    #[must_use]
    pub fn rows_written(&self) -> u64 {
        self.outcome.rows_written()
    }

    /// 内容指纹与探测阶段算出的是否同一个（同一个才谈得上可追溯）。
    #[must_use]
    pub fn fingerprint_matches_probe(&self) -> bool {
        self.inspect
            .probe
            .fingerprint
            .as_deref()
            .is_some_and(|held| held == self.outcome.fingerprint)
    }

    /// 本次导入是否留下缺口。
    ///
    /// 两个维度都要看：数据集未达 `READY` 说明整轮不完整，`unlocated > 0` 说明部分行
    /// 没有原始字节位置——后者在 `READY` 状态下也会发生（宽容模式下跳过注释行），
    /// 而 DoD-2 要的正是「每一条结果都能退回原文」，少了这一半就会把一个残缺的回执
    /// 报成成功。
    #[must_use]
    pub fn is_partial(&self) -> bool {
        self.outcome.state != DatasetState::Ready || self.outcome.summary.unlocated > 0
    }

    /// 缺口描述（CLI 写 stderr，不进 stdout 的结果文档）。
    #[must_use]
    pub fn gap_summary(&self) -> String {
        let mut parts = Vec::new();
        if self.outcome.state != DatasetState::Ready {
            parts.push(format!("数据集状态 {}", self.outcome.state.label()));
        }
        if self.outcome.summary.unlocated > 0 {
            parts.push(format!(
                "{} 行无原始字节定位",
                self.outcome.summary.unlocated
            ));
        }
        if self.outcome.summary.issues > 0 {
            parts.push(format!("{} 条解析 issue", self.outcome.summary.issues));
        }
        if self
            .inspect
            .issues
            .iter()
            .any(|issue| issue.severity != IssueSeverity::Info)
        {
            parts.push(format!("{} 条体检问题", self.inspect.issues.len()));
        }
        if parts.is_empty() {
            return "无缺口".to_string();
        }
        parts.join("，")
    }
}

/// 门禁会拒：输入体积超出本体检预算（**D-396**）。
const IMPORT_GATE_SIZE_OVER_BUDGET: &str = "IMPORT_GATE_SIZE_OVER_BUDGET";

/// 体检预算与 `memory analyze` 缺省预算不是同一档（**D-396**）。
const BUDGET_DIFFERS_FROM_ANALYZE_DEFAULT: &str = "BUDGET_DIFFERS_FROM_ANALYZE_DEFAULT";

/// 预算口径披露（**D-396**）。
///
/// 两条 issue 在体检侧补，**刻意不改默认预算**：`ParseOptions::default()` 的 256 MiB 是
/// 导入侧的安全边界，静默调大会让「超预算硬拒」这条负例失效，也会让历史回执里的预算
/// 读数悄悄变义。披露而不是对齐，是因为两个入口的预算本来就该不同档（导入要护住
/// 存储，analyze 要吃下整份堆）。
///
/// 1. 体积超预算 → `data import` 会被门禁以 `RESOURCE_EXHAUSTED` 拒绝，而 `inspect`
///    的 `ready` 只表示识别通过。不披露的话，读者拿 `ready: true` 当成「可以导」。
/// 2. 与 `memory analyze` 缺省档不同 → 报告里的 `INDEX_BUDGET_FORECAST` 预警是按本体检
///    预算算的，与 analyze 实际跑的那一档不是同一个数。
fn budget_disclosure_issues(probe: &IntegrityProbe, options: &ParseOptions) -> Vec<ParseIssue> {
    let mut out = Vec::new();
    if probe.size_bytes > options.memory_limit_bytes {
        out.push(ParseIssue::warning(
            IMPORT_GATE_SIZE_OVER_BUDGET,
            format!(
                "输入 {} B 超出本体检预算 {} B：按这一档执行 `data import` 会被门禁以 \
                 RESOURCE_EXHAUSTED 拒绝（JPA-07-004 §16.1）；`inspect` 的 ready 只表示识别通过，\
                 不表示预算够——要导入请显式传 `--memory-limit`；\
                 只想看结论可直接走离线入口：`jpa memory analyze --file <该文件> --memory-limit {}`\
                 （上一档等于 analyze 缺省的 8 GiB 预算；两者不同档是设计口径，\
                 见 docs/reports/离线分析口径 FAQ.md）",
                probe.size_bytes,
                options.memory_limit_bytes,
                jpa_analysis_memory::budget::ANALYSIS_BUDGET_BYTES,
            ),
        ));
    }
    let analyze_default = jpa_analysis_memory::budget::ANALYSIS_BUDGET_BYTES;
    if options.memory_limit_bytes != analyze_default {
        out.push(ParseIssue::info(
            BUDGET_DIFFERS_FROM_ANALYZE_DEFAULT,
            format!(
                "本体检按 {} B 判定，而 `memory analyze` 的缺省预算是 {} B（索引侧取 {}‰）；\
                 报告里的 INDEX_BUDGET_FORECAST 预警是按本体检预算算的，与 analyze 缺省档不是同一个数",
                options.memory_limit_bytes,
                analyze_default,
                jpa_data_format::hprof::stream::INDEX_BUDGET_PERMILLE,
            ),
        ));
    }
    out
}

/// 识别 → 完整性 → 登记 → 数据集版本 的应用层入口。
///
/// 管线用 `Arc` 语义共享（`ImportPipeline` 本身 `Clone`，内部注册表是
/// `Arc<ParserRegistry>`），因此 `inspect` 与 `import` 看到的解析器集合恒等——
/// 不会出现「inspect 说支持、import 说没有解析器」这种两份真相。
#[derive(Debug, Clone)]
pub struct ImportService {
    pipeline: ImportPipeline,
}

impl ImportService {
    /// 用内置解析器装配（JFR / GC Log / Thread Dump）。
    #[must_use]
    pub fn new(storage: jpa_storage::Storage) -> Self {
        Self {
            pipeline: ImportPipeline::new(storage),
        }
    }

    /// 复用既有管线（CLI 与 Desktop 共用同一注册表）。
    #[must_use]
    pub fn with_pipeline(pipeline: ImportPipeline) -> Self {
        Self { pipeline }
    }

    /// 底层管线（需要直接取仓储时）。
    #[must_use]
    pub fn pipeline(&self) -> &ImportPipeline {
        &self.pipeline
    }

    /// 解析器注册表（能力清单的可观测入口）。
    #[must_use]
    pub fn registry(&self) -> &ParserRegistry {
        self.pipeline.registry()
    }

    /// 只读探测：任何 IO 失败都写进字段而不返回错误，便于「先探再判」。
    #[must_use]
    pub fn probe(&self, path: &Path) -> IntegrityProbe {
        let mut probe = IntegrityProbe {
            path: path.to_path_buf(),
            exists: path.exists(),
            readable: false,
            size_bytes: 0,
            mode: String::new(),
            fingerprint: None,
            identity: None,
            head_hex: String::new(),
            magic_label: None,
            magic_offset: None,
            extension_formats: extension_formats(path),
            extension_agrees: None,
            notes: Vec::new(),
        };
        if !probe.exists {
            probe.notes.push(format!("路径不存在: {}", path.display()));
            return probe;
        }
        probe.mode = match jpa_storage::mode_of(path) {
            Ok(mode) => mode,
            Err(error) => {
                probe.notes.push(format!("读权限位失败: {error}"));
                String::from("unknown")
            }
        };
        probe.size_bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        match Fingerprint::of_file(path) {
            Ok(fingerprint) => {
                probe.readable = true;
                probe.fingerprint = Some(fingerprint.sha256.clone());
                probe.identity = Some(fingerprint.identity.clone());
            }
            Err(error) => {
                probe.notes.push(format!("读取失败: {error}"));
                return probe;
            }
        }
        let head = read_head(path, SCAN_WINDOW);
        probe.head_hex = to_hex(&head[..head.len().min(16)]);
        if let Some((label, offset)) = find_signature(&head) {
            probe.magic_label = Some(label);
            probe.magic_offset = Some(offset);
        }
        probe
    }

    /// 识别 + 完整性校验 + 能力声明，**不落库**。
    ///
    /// 未判定格式时不报错而是产出 `ready = false` 的报告：`jpa data inspect` 的
    /// 用途正是「告诉我这份文件为什么进不去」，此时把结论丢掉比报错更没用。
    /// 只有「路径不存在」与「读不到」才升级为 `Err`，且分别给
    /// `INVALID_INPUT` / `PERMISSION_DENIED`——两者退出码不同（2 vs 11），
    /// 统一笼成输入错误会让脚本里的重试策略失效。
    pub fn inspect(&self, path: &Path) -> Result<InspectReport, JpaError> {
        self.inspect_with(path, &ParseOptions::default())
    }

    /// 按 `--memory-limit` 的**意图**体检（§7 `jpa data inspect --memory-limit`）。
    ///
    /// 入口层不自己换算预算：换算规则必须与 `run_import` 同源（见
    /// [`ImportService::options_with_memory_limit`]），否则「体检说的预算」与
    /// 「导入生效的预算」又是两个数——那正是 P9 **D-389** 的形态。
    pub fn inspect_at_budget(
        &self,
        path: &Path,
        memory_limit: Option<u64>,
    ) -> Result<InspectReport, JpaError> {
        let options = Self::options_with_memory_limit(memory_limit)?;
        self.inspect_with(path, &options)
    }

    /// `--memory-limit` → 一份自洽的 `ParseOptions`（**D-389** 起 `gate`/`inspect`/`run_import` 共用）。
    ///
    /// 两条换算：
    /// - `0` 直接拒绝。它不是「不限」，而是让第一条记录就撞预算；想用默认值就别传该参数。
    /// - 单条记录上限与字符串上限跟着降。否则 `ParseOptions::validate` 会先报「限额互相
    ///   矛盾」（USAGE_ERROR），而 §7 那条负例要的结论是「超内存预算」（RESOURCE_EXHAUSTED）。
    ///   语义上预算就是总上限：一条记录不可能允许得比整轮预算还大。
    fn options_with_memory_limit(limit: Option<u64>) -> Result<ParseOptions, JpaError> {
        let mut options = ParseOptions::default();
        let Some(bytes) = limit else {
            return Ok(options);
        };
        if bytes == 0 {
            return Err(JpaError::invalid_input(
                "--memory-limit 必须大于 0（0 不是「不限」，而是让第一条记录就撞预算）",
            )
            .with_operation("application.import.memory_limit")
            .with_module("jpa-application"));
        }
        options.memory_limit_bytes = bytes;
        options.max_record_size = options.max_record_size.min(bytes);
        options.max_string_length = options.max_string_length.min(bytes);
        Ok(options)
    }

    /// 同 [`ImportService::inspect`]，但体检套用调用方的预算（`jpa data inspect --memory-limit`）。
    ///
    /// 这一条是 P9 **D-389** 的接地点：`inspect` 原本固定用 `ParseOptions::default()`，
    /// 而 `parser-hprof` 的预算预告（`INDEX_BUDGET_FORECAST`）依赖 `memory_limit_bytes`——
    /// 不给旋钮，体检就永远只能按默认 256 MiB 说话，与用户实际执行的那一档脱节。
    pub fn inspect_with(
        &self,
        path: &Path,
        options: &ParseOptions,
    ) -> Result<InspectReport, JpaError> {
        let probe = self.probe(path);
        if !probe.exists {
            return Err(
                JpaError::invalid_input(format!("输入路径不存在: {}", path.display()))
                    .with_operation("application.import.inspect")
                    .with_module("jpa-application")
                    .with_input(&path.to_string_lossy()),
            );
        }
        if !probe.readable {
            return Err(JpaError::permission_denied(format!(
                "输入不可读: {}（{}）",
                path.display(),
                probe.notes.join("；")
            ))
            .with_operation("application.import.inspect")
            .with_module("jpa-application")
            .with_input(&path.to_string_lossy()));
        }
        let detection = self
            .registry()
            .detect_file(path)
            .map_err(|error| describe(path, error))?;
        let confidence = detection.confidence();
        let chosen = detection.chosen();
        let format = detection.format();
        let extension_agrees = format.map(|resolved| probe.extension_formats.contains(&resolved));
        let mut probe = probe;
        probe.extension_agrees = extension_agrees;

        let Some(inspection) = self.inspect_quiet_with(path, options) else {
            // 未判定：给出诚实的空能力，但把识别侧的问题原样带出。
            return Ok(InspectReport {
                probe,
                format,
                parser_id: chosen.map(|candidate| candidate.parser_id.clone()),
                parser_version: None,
                format_version: chosen.and_then(|candidate| {
                    candidate
                        .version
                        .as_ref()
                        .map(|version| version.raw.clone())
                }),
                version_support: chosen
                    .map(|candidate| candidate.support)
                    .unwrap_or(VersionSupport::Unsupported),
                capabilities: ParserCapabilities::NONE,
                confidence,
                header_timestamp_ms: None,
                validation_ok: false,
                estimated_records: None,
                issues: detection.issues(),
                ready: false,
                suggested_dataset_type: format.map_or(DatasetType::Unknown, dataset_type_for),
                traceability: Traceability {
                    carrier: "unknown",
                    byte_range: false,
                    line_number: false,
                    immutable_source: false,
                },
            });
        };

        let candidate = inspection.detection.chosen();
        let resolved = inspection.detection.format();
        let carrier = resolved.map_or("unknown", |resolved| {
            if Carrier::of_format(resolved).is_text() {
                "text"
            } else {
                "binary"
            }
        });
        // **D-396**：预算口径随体检报告一起披露（不改默认预算，见 `budget_disclosure_issues`）。
        let mut issues = inspection.issues();
        issues.extend(budget_disclosure_issues(&probe, options));
        Ok(InspectReport {
            probe,
            format: resolved,
            parser_id: candidate.map(|candidate| candidate.parser_id.clone()),
            parser_version: Some(inspection.parser_version.clone()),
            format_version: candidate
                .and_then(|candidate| candidate.version.as_ref())
                .map(|version| version.raw.clone()),
            version_support: candidate
                .map_or(VersionSupport::Unsupported, |candidate| candidate.support),
            capabilities: inspection.capabilities,
            confidence,
            header_timestamp_ms: candidate.and_then(|candidate| candidate.source_timestamp_ms),
            validation_ok: inspection.validation.ok,
            estimated_records: inspection.validation.estimated_records,
            issues,
            ready: inspection.ready(),
            suggested_dataset_type: resolved.map_or(DatasetType::Unknown, dataset_type_for),
            traceability: Traceability {
                carrier,
                byte_range: true,
                line_number: carrier == "text",
                immutable_source: true,
            },
        })
    }

    /// 导入并新建数据集；`dataset_type` 由识别结论推断（§7 的 `--type` 缺省路径）。
    pub fn import(
        &self,
        path: &Path,
        workspace_id: WorkspaceId,
        at: Timestamp,
    ) -> Result<ImportReceipt, JpaError> {
        self.import_with_options(path, workspace_id, None, &ParseOptions::default(), at)
    }

    /// 导入并新建数据集，显式指定数据集类型（`jpa data import --type`）。
    pub fn import_as(
        &self,
        path: &Path,
        workspace_id: WorkspaceId,
        dataset_type: DatasetType,
        at: Timestamp,
    ) -> Result<ImportReceipt, JpaError> {
        self.import_with_options(
            path,
            workspace_id,
            Some(dataset_type),
            &ParseOptions::default(),
            at,
        )
    }

    /// 导入进既有数据集并推进版本（§7 的 `--dataset`，对应 §13.3 旧版本行保留）。
    pub fn import_into_dataset(
        &self,
        dataset_id: DatasetId,
        path: &Path,
        workspace_id: WorkspaceId,
        at: Timestamp,
    ) -> Result<ImportReceipt, JpaError> {
        self.import_into_dataset_with_options(
            dataset_id,
            path,
            workspace_id,
            &ParseOptions::default(),
            at,
        )
    }

    /// 追加导入的带预算版本（CLI `--memory-limit` 需要能作用到 `--dataset` 路径上，
    /// 否则「超预算负例」只在新建分支成立，而真实使用里追加更常见）。
    pub fn import_into_dataset_with_options(
        &self,
        dataset_id: DatasetId,
        path: &Path,
        workspace_id: WorkspaceId,
        options: &ParseOptions,
        at: Timestamp,
    ) -> Result<ImportReceipt, JpaError> {
        let inspect = self.gate(path, options)?;
        // 先钉版本再导入：反过来会让「这次导入落在哪一版」无法回答。
        let versioned = self
            .pipeline
            .datasets()
            .publish_new_version(dataset_id, at.clone())?;
        let outcome = self
            .pipeline
            .import_into(&versioned, path, workspace_id, Some(options.clone()), at)
            .map_err(|error| annotate(error, path))?;
        Ok(ImportReceipt {
            dataset_version: versioned.dataset_version,
            outcome,
            inspect,
        })
    }

    /// 导入并新建数据集；`dataset_type` 为 `None` 时采用门禁报告里的推断值。
    ///
    /// 这里刻意不让调用方先 `inspect` 再传进来：`probe` 要算整文件 SHA-256，
    /// 一份 GB 级 JFR 跑两遍就不是「浪费一点时间」而是分钟级的白做。
    pub fn import_with_options(
        &self,
        path: &Path,
        workspace_id: WorkspaceId,
        dataset_type: Option<DatasetType>,
        options: &ParseOptions,
        at: Timestamp,
    ) -> Result<ImportReceipt, JpaError> {
        options.validate().map_err(|error| describe(path, error))?;
        let inspect = self.gate(path, options)?;
        let dataset_type = dataset_type.unwrap_or(inspect.suggested_dataset_type);
        // 这里不复用 `ImportPipeline::import_file`：它把 options 固定成 `None`，
        // 而「超内存预算」「中途取消」这两条负例正需要把预算与取消标志传下去。
        let dataset = self
            .pipeline
            .datasets()
            .create(workspace_id, dataset_type, at.clone())?;
        let outcome = self
            .pipeline
            .import_into(&dataset, path, workspace_id, Some(options.clone()), at)
            .map_err(|error| annotate(error, path))?;
        Ok(ImportReceipt {
            dataset_version: dataset.dataset_version,
            outcome,
            inspect,
        })
    }

    /// 导入前置门禁：探测 + 识别 + 预算，任一不过即报错且**不产生写入**。
    ///
    /// 路径不存在 / 不可读这两类已在 [`ImportService::inspect`] 里按各自的
    /// `ErrorKind` 报出，此处不再重复判定（两份判定早晚不一致）。
    ///
    /// 体检必须套 `options` 而不是默认预算（**D-389**）：门禁与紧随其后的导入用的
    /// 是同一份预算，否则报告里会同时出现「按 256 MiB 判定的 ready: true」与
    /// 「按 8 GiB 执行的降级读数」——同一个数字在两条路径上取不同的口径，
    /// 比两侧都降级更难排障。
    pub fn gate(&self, path: &Path, options: &ParseOptions) -> Result<InspectReport, JpaError> {
        let inspect = self.inspect_with(path, options)?;
        // 预算判定必须在读文件之前落到 size 上：等到解析器 OOM 才失败，
        // 代价是整轮 IO 白做，而且此时资产已登记（见模块头）。
        if inspect.probe.size_bytes > options.memory_limit_bytes {
            return Err(JpaError::resource_exhausted(format!(
                "输入 {} B 超出解析内存预算 {} B（JPA-07-004 §16.1）；\
                 预算不够可以显式传更大的 `--memory-limit`，\
                 或者不走导入直接分析：`jpa memory analyze --file {} --memory-limit {}`",
                inspect.probe.size_bytes,
                options.memory_limit_bytes,
                path.display(),
                jpa_analysis_memory::budget::ANALYSIS_BUDGET_BYTES,
            ))
            .with_operation("application.import.gate")
            .with_module("jpa-application")
            .with_input(&path.to_string_lossy()));
        }
        if options.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(JpaError::cancelled("导入在落库前已被取消")
                .with_operation("application.import.gate")
                .with_module("jpa-application"));
        }
        if !inspect.ready {
            let support = inspect.version_support.label();
            let confidence = inspect.confidence;
            let issues = inspect
                .issues
                .iter()
                .map(|issue| issue.code.as_str())
                .collect::<Vec<_>>()
                .join(",");
            return Err(JpaError::unsupported_format(format!(
                "识别未通过，拒绝导入（置信度 {confidence}，版本档位 {support}，问题 {}）",
                if issues.is_empty() { "无" } else { &issues }
            ))
            .with_operation("application.import.gate")
            .with_module("jpa-application")
            .with_input(&path.to_string_lossy())
            // 按结论定码而不是按 kind 的默认码：`UNSUPPORTED_FORMAT` 的默认码是
            // 11（解析失败），但门禁拒绝时**解析器根本没跑**，报 11 会误导成
            // 「文件能读但内容坏」。真正的判据在 `InspectReport::exit_code`。
            .with_exit_code(inspect.exit_code()));
        }
        Ok(inspect)
    }

    /// 按用户意图执行一次导入（§7 CLI `data import` 的唯一入口）。
    ///
    /// 参数组合的歧义在此一次性收敛，不推到下游：
    /// `--dataset` 追加导入时 `--type` 无效（数据集类型在第 1 版创建时就定了，
    /// 中途改类型会让同一数据集的不同版本语义不一致）。
    pub fn run_import(
        &self,
        request: &ImportRequest,
        workspace_id: WorkspaceId,
        at: Timestamp,
    ) -> Result<ImportReceipt, JpaError> {
        let options = Self::options_with_memory_limit(request.memory_limit_bytes)?;
        let declared = request
            .dataset_type
            .as_deref()
            .map(parse_dataset_type_label)
            .transpose()?;
        match (&request.into_dataset, declared) {
            (Some(raw), extra) => {
                let dataset_id = DatasetId::parse(raw)?;
                if extra.is_some() {
                    return Err(JpaError::invalid_input(
                        "--dataset 是追加导入，数据集类型已在创建时固定，--type 不生效",
                    )
                    .with_operation("application.import.run")
                    .with_module("jpa-application")
                    .with_input(&request.path.to_string_lossy()));
                }
                self.import_into_dataset_with_options(
                    dataset_id,
                    &request.path,
                    workspace_id,
                    &options,
                    at,
                )
            }
            (None, kind) => {
                self.import_with_options(&request.path, workspace_id, kind, &options, at)
            }
        }
    }

    /// 已登记数据集的体检（§7 `jpa data inspect <id>`）。
    ///
    /// 只读：不推进状态、不补写清单。数据集不存在时退出码必须是
    /// `TARGET_NOT_FOUND`（而不是笼统的用法错），因为「把路径误当 id」与
    /// 「id 确实不存在」对脚本意味着完全不同的下一步（改参数 vs 重试）。
    pub fn inspect_dataset(&self, dataset_id: DatasetId) -> Result<DatasetReport, JpaError> {
        let record = self
            .pipeline
            .datasets()
            .require(dataset_id, "application.import.inspect_dataset")?;
        let sessions = self
            .pipeline
            .sessions()
            .sessions_for_dataset(dataset_id)?
            .into_iter()
            .map(|session| SessionSummary {
                session_id: session.id.clone(),
                parser_id: session.parser_id.clone(),
                parser_version: session.parser_version.clone(),
                status_label: session.status.label(),
                processed_bytes: session.processed_bytes,
                records_total: session.records_total,
                records_failed: session.records_failed,
                confidence_limit: session.confidence_limit.clone(),
            })
            .collect::<Vec<_>>();
        let failed_records = sessions
            .iter()
            .map(|session| session.records_failed)
            .sum::<u64>();
        let mut conclusions = Vec::new();
        if record.state == DatasetState::Corrupted {
            conclusions.push(
                "数据集处于 CORRUPTED：导入失败留下的半成品，重新导入会新建数据集而不是覆盖它"
                    .to_string(),
            );
        }
        if failed_records > 0 {
            conclusions.push(format!(
                "存在已登记缺口：{failed_records} 条记录解析失败，下游不得当作完整结果（§16.3）"
            ));
        }
        if record.record_count == 0 {
            conclusions
                .push("零记录：会话可能未终结或全部失败，不得据此判定样本内容为空".to_string());
        }
        if sessions.is_empty() {
            conclusions.push("没有任何解析会话记录：只登记了数据集行，导入未跑过".to_string());
        }
        if !record.quality.is_analyzable() {
            conclusions.push(format!(
                "质量状态 {} 不可分析，结果页应标注而不是静默降级",
                record.quality.label()
            ));
        }
        if record.dataset_version > 1 {
            conclusions.push(format!(
                "已推进到第 {} 版，旧版本行保留可回溯（§13.3）",
                record.dataset_version
            ));
        }
        Ok(DatasetReport {
            dataset_id: record.id,
            workspace_id: record.workspace_id,
            dataset_type: record.dataset_type,
            state_label: record.state.label(),
            is_ready: record.state == DatasetState::Ready,
            is_corrupted: record.state == DatasetState::Corrupted,
            dataset_version: record.dataset_version,
            record_count: record.record_count,
            size_bytes: record.size_bytes,
            quality_label: record.quality.label(),
            schema_version: record.schema_version,
            source_count: record.source_references.len(),
            has_manifest: record.manifest.is_some(),
            has_gap: failed_records > 0,
            failed_records,
            sessions,
            conclusions,
        })
    }

    /// 数据集登记的原始来源路径（按 `source_references` 顺序，缺失行如实跳过）。
    ///
    /// 为什么要有这个出口：`MemoryService`/`ThreadService`/`LockService`/`TraceService`
    /// 的真出口都是「读一份原始文件」（D-88 的 CLI 通道），而 Agent/Skill 面持有的
    /// 标识是 `dataset_id`——没有这座桥，Skill 层就只能要么伪造路径、要么退化成
    /// 假数据，两者都比多这一个方法贵得多。路径的唯一真相住在 `data_source.source_uri`
    /// （§13.1「来源是唯一的归属线索」），本方法只做转发，不另存一份路径表。
    pub fn dataset_source_uris(&self, dataset_id: DatasetId) -> Result<Vec<String>, JpaError> {
        let operation = "application.import.dataset_source_uris";
        let record = self.pipeline.datasets().require(dataset_id, operation)?;
        let sessions = self.pipeline.sessions();
        let mut uris = Vec::with_capacity(record.source_references.len());
        for source in &record.source_references {
            // 来源行读不到就跳过而不是报错：数据集行可以先于来源登记存在
            // （`attach_sources` 允许引用未落库的来源），此处报 Err 会把
            // 「数据在库里」错报成「数据集坏了」。少了哪几条由调用方披露。
            let found = sessions
                .import_session(record.workspace_id, *source)
                .map_err(|error| {
                    error
                        .with_operation(operation)
                        .with_module("jpa-application")
                })?;
            if let Some(session) = found {
                uris.push(session.source_uri);
            }
        }
        Ok(uris)
    }

    /// 数据集登记来源的**可读路径**（相对 raw 路径按工作区根解析成绝对路径）。
    ///
    /// 为什么要在应用侧多这一层：`source_uri` 登记的是 raw 不可变层里的相对路径
    /// （`raw/stream/<asset>/gc.log`），而「读一份原始文件」的真出口
    /// （memory / thread / lock / trace / gc）要的是能直接打开的路径。相对路径只在
    /// 工作区根下才有意义，而 Agent/Skill 层对 storage 是禁边、也不该猜布局，
    /// 所以解析放在这里做一次。
    ///
    /// 绝对路径原样返回；工作区布局不可得（内存库）时也原样返回——那种存储后端
    /// 压根没有 raw 文件层，调用方会在读文件时拿到如实报错。
    pub fn dataset_source_paths(&self, dataset_id: DatasetId) -> Result<Vec<PathBuf>, JpaError> {
        let uris = self.dataset_source_uris(dataset_id)?;
        let root = self
            .pipeline
            .storage()
            .layout()
            .map(|layout| layout.root().to_path_buf());
        Ok(uris
            .into_iter()
            .map(|uri| {
                let path = PathBuf::from(uri);
                if path.is_absolute() {
                    path
                } else if let Some(root) = root.as_ref() {
                    root.join(path)
                } else {
                    path
                }
            })
            .collect())
    }

    /// 列出本工作区已登记的数据集（WP-P9-009：三入口的 context selector）。
    ///
    /// 为什么不按状态过滤：「只看 READY」是入口的选择而不是应用的判定。清单里
    /// 带上 CORRUPTED / PARTIAL 行，界面才能把「为什么这条不能选」说出来；静默
    /// 少一行等于把导入失败伪装成「没有数据」。
    ///
    /// 排序键取 `(dataset_id)` 而不是库返回序：`sqlite` 行序不是契约的一部分，
    /// 而三入口一致性样例要求两侧拿到同一份清单。
    pub fn list_datasets(&self, workspace_id: WorkspaceId) -> Result<Vec<DatasetRow>, JpaError> {
        let operation = "application.import.list_datasets";
        let mut rows: Vec<DatasetRow> = self
            .pipeline
            .datasets()
            .list(workspace_id, None)
            .map_err(|error| error.with_operation(operation))?
            .iter()
            .map(|record| DatasetRow {
                dataset_id: record.id.to_string(),
                type_label: record.dataset_type.label(),
                state_label: record.state.label(),
                is_ready: record.state == DatasetState::Ready,
                is_corrupted: record.state == DatasetState::Corrupted,
                quality_label: record.quality.label(),
                analyzable: record.quality.is_analyzable(),
                record_count: record.record_count,
                size_bytes: record.size_bytes,
                dataset_version: record.dataset_version,
                source_count: record.source_references.len(),
            })
            .collect();
        rows.sort_by(|left, right| left.dataset_id.cmp(&right.dataset_id));
        Ok(rows)
    }

    /// 只跑识别 + 校验，格式未判定时返回 `None`（不升级为错误）。
    ///
    /// 校验预算由调用方给定（**D-389**）：体检必须按用户将要使用的预算来判断，
    /// 否则它对 GB 级堆给出的 `ready` 与实际执行结果必然相反。
    fn inspect_quiet_with(&self, path: &Path, options: &ParseOptions) -> Option<Inspection> {
        self.registry().inspect_with(path, options).ok()
    }
}

/// 解析 `--type` 入参：接受规范的大写标签，大小写不敏感。
///
/// 报错时必须把可选值列出来：只说「非法类型」会让用户去翻文档才知道 `GC` 还是 `gclog`。
fn parse_dataset_type_label(label: &str) -> Result<DatasetType, JpaError> {
    DatasetType::parse(&label.to_ascii_uppercase()).ok_or_else(|| {
        JpaError::invalid_input(format!(
            "数据集类型 {label} 不在规范取值内（可用：{}）",
            DatasetType::ALL
                .iter()
                .map(|kind| kind.label())
                .collect::<Vec<_>>()
                .join("/")
        ))
        .with_operation("application.import.type")
        .with_module("jpa-application")
    })
}

/// 格式 → 数据集类型（§7 `--type` 的缺省推断，JPA-01-002 §6 的分类口径）。
///
/// `External` 归 `Mixed` 而不是 `Unknown`：能被识别成外部工具产出的文件通常一次
/// 带来多类记录（JFR 的 chunk 元数据 + 事件），标 `Unknown` 会让下游放弃按类取数。
#[must_use]
pub fn dataset_type_for(format: DataFormat) -> DatasetType {
    match format {
        DataFormat::Jfr => DatasetType::Event,
        DataFormat::GcLog => DatasetType::Gc,
        DataFormat::ThreadDump => DatasetType::Thread,
        DataFormat::Hprof => DatasetType::Heap,
        DataFormat::CpuProfile => DatasetType::Profile,
        DataFormat::Otlp => DatasetType::Trace,
        DataFormat::JmxSnapshot => DatasetType::Metric,
        DataFormat::RuntimeProbe => DatasetType::Event,
        DataFormat::External => DatasetType::Mixed,
    }
}

/// 扩展名暗示的格式集合（与 `detector::extension_matches` 同一张表，不另立真相）。
fn extension_formats(path: &Path) -> Vec<DataFormat> {
    let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
        return Vec::new();
    };
    DataFormat::ALL
        .into_iter()
        .filter(|format| format.extensions().contains(&ext))
        .collect()
}

/// 读取起始若干字节（失败返回空切片，交由调用方的指纹分支解释）。
fn read_head(path: &Path, limit: u64) -> Vec<u8> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return Vec::new(),
    };
    let size = file
        .metadata()
        .map(|meta| meta.len())
        .unwrap_or(0)
        .min(limit);
    let mut buffer = vec![0_u8; size as usize];
    match std::io::Read::read_exact(&mut file, &mut buffer) {
        Ok(()) => buffer,
        Err(_) => Vec::new(),
    }
}

/// 在起始字节里找最先出现的魔数。
fn find_signature(bytes: &[u8]) -> Option<(&'static str, u64)> {
    let mut best: Option<(&'static str, u64)> = None;
    for (label, magic) in SIGNATURES {
        if let Some(position) = bytes
            .windows(magic.len())
            .position(|window| window == *magic)
        {
            let offset = position as u64;
            if best.is_none_or(|(_, held)| offset < held) {
                best = Some((label, offset));
            }
        }
    }
    best
}

/// 小写十六进制。
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// detector 错误的统一包装（保留路径信息，不把整条错误链丢给调用方）。
fn describe(path: &Path, error: impl std::fmt::Display) -> JpaError {
    JpaError::invalid_input(format!("识别失败 {}: {error}", path.display()))
        .with_operation("application.import.inspect")
        .with_module("jpa-application")
}

/// 管线错误的补注：把「哪个文件」写回错误，避免只有数据集 id 可查。
fn annotate(error: JpaError, path: &Path) -> JpaError {
    error.with_input(&path.to_string_lossy())
}
