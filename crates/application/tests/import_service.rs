//! WP-P3-001 导入服务验收（计划 §7）。
//!
//! ## 覆盖矩阵
//!
//! | 计划 §7 原文 | 用例 |
//! | --- | --- |
//! | 「完整性校验（sha256 / 大小 / magic）」 | `the_probe_reports_sha256_size_and_magic_at_offset_zero` |
//! | 魔数只作证据、判定权在 detector（模块头红线） | `text_carriers_have_no_magic_and_are_judged_by_content_evidence` |
//! | §7 `data import --type` 的缺省推断 | `the_dataset_type_follows_the_detected_format` |
//! | 「识别（复用 parser-core::detector 六级优先级）」 | `the_inspect_report_reuses_the_registry_detection` |
//! | 「能力声明 Full/Compatible/Experimental/Unsupported」 | `the_report_declares_version_support_and_features` |
//! | 「质量摘要、可追溯定位」 | `text_carriers_are_locatable_by_line_binary_ones_are_not` |
//! | 两处判定不得自相矛盾 | `an_unsupported_sample_is_refused_without_touching_storage` |
//! | 「Data Source / Artifact / Import Session 登记 → Dataset 版本」 | `an_import_receipt_carries_the_dataset_version_and_fingerprint`、`importing_into_an_existing_dataset_bumps_the_version_and_keeps_v1` |
//! | 负例「magic 不在偏移 0 的伪 JFR」 | `a_magic_not_at_offset_zero_is_refused` |
//! | 负例「扩展名与内容不符」 | `an_extension_disagreeing_with_content_is_reported_not_followed` |
//! | 负例「只读文件与不可达路径」 | `an_unreachable_path_is_refused_with_its_reason`、`a_read_only_input_still_imports_while_an_unreadable_one_is_refused` |
//! | 负例「超内存预算」 | `a_budget_smaller_than_the_input_is_refused_before_any_write` |
//! | 负例「并发导入撞 SQLite 单写者（R-24）」 | `concurrent_imports_never_leave_a_half_written_dataset` |
//! | §7 `jpa data import` 的参数组合与退出码 | `the_command_level_budget_is_reported_as_exhaustion_not_a_contradiction`、`an_unknown_type_label_lists_the_allowed_values`、`a_type_and_dataset_combination_is_refused_before_any_write` |
//! | §7 `jpa data inspect <id>` 与两份真相守护 | `an_unregistered_dataset_id_exits_as_target_not_found`、`the_dataset_report_and_the_import_receipt_agree_on_partial` |
//! | 模块头承诺的「拒绝即零写入」 | `a_rejected_file_leaves_no_asset_or_dataset_behind` |
//!
//! ## 为什么这里不新建夹具
//!
//! 全部正例都跑在 P2 已入库的真实样本（GD-001~003）上：负例需要的是「被改坏的
//! 真实样本」，用合成空壳会让「拒绝」变得没有说服力——比如一个 0 字节的
//! `recording.jfr` 被拒是显然的，而一个**前缀了 20 字节 tar 头的真 JFR** 被拒才
//! 证明判定看的是内容而不是扩展名。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use jpa_application::import_service::{dataset_type_for, ImportRequest, ImportService};
use jpa_data_access::ParsingStatus;
use jpa_data_format::{DataFormat, ParseOptions, VersionSupport};
use jpa_kernel::{DatasetId, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{DatasetState, DatasetType, OpenOptions, Storage, WorkspaceLayout};

const JFR: &str = "jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr";
const GC_LOG: &str = "gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log";
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";
/// 判定「预算是否够」用的最小门限：真实样本都在数百 KB 量级。
const SMALL_BUDGET: u64 = 1024;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

/// 一个全新的工作区 + 导入服务。
struct Harness {
    dir: tempfile::TempDir,
    layout: WorkspaceLayout,
    workspace_id: WorkspaceId,
    service: ImportService,
}

impl Harness {
    fn open() -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        let service = ImportService::new(storage);
        Self {
            dir,
            layout,
            workspace_id: WorkspaceId::new(),
            service,
        }
    }

    fn at() -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }

    /// `raw/` 下已登记的副本数（用来证明「拒绝不产生写入」）。
    fn raw_objects(&self) -> usize {
        walk(&self.layout.raw())
    }

    fn datasets(&self) -> usize {
        self.service
            .pipeline()
            .datasets()
            .list(self.workspace_id, None)
            .expect("列数据集")
            .len()
    }
}

/// 递归数文件（不含目录）。
fn walk(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    entries.fold(0usize, |mut acc, entry| {
        let Ok(entry) = entry else { return acc };
        let path = entry.path();
        acc += if path.is_dir() { walk(&path) } else { 1 };
        acc
    })
}

/// 把夹具前缀若干垃圾字节，造出「魔数不在偏移 0」的伪 JFR。
fn prefix_copy(source: &Path, target: &Path, prefix: &[u8]) {
    let mut bytes = prefix.to_vec();
    bytes.extend_from_slice(&std::fs::read(source).expect("读夹具"));
    std::fs::write(target, bytes).expect("写伪样本");
}

// --------------------------------------------------------------------------------------
// 完整性校验三样
// --------------------------------------------------------------------------------------

#[test]
fn the_probe_reports_sha256_size_and_magic_at_offset_zero() {
    let harness = Harness::open();
    let path = fixture(JFR);
    let probe = harness.service.probe(&path);

    assert!(probe.exists && probe.readable, "{}", probe.summary());
    assert_eq!(
        probe.size_bytes,
        std::fs::metadata(&path).expect("元数据").len(),
        "探测到的大小必须与文件系统一致，否则预算判定就是假的"
    );
    let fingerprint = probe.fingerprint.clone().expect("SHA-256 必须算出");
    assert!(
        fingerprint.starts_with("sha256:") && fingerprint.len() == 71,
        "指纹必须是带算法前缀的完整 SHA-256（§17.1 要求可判定算法），实得 {fingerprint}"
    );
    assert_eq!(probe.magic_label, Some("JFR"), "JFR 载体的魔数名");
    assert!(
        probe.magic_at_zero(),
        "魔数必须落在偏移 0，实得 {:?}",
        probe.magic_offset
    );
    assert!(
        probe.head_hex.starts_with("464c5200"),
        "前 4 字节必须是 FLR\\0，实得 {}",
        probe.head_hex
    );
    // identity 只能加速、不得替代 sha256（`Fingerprint` 模块头的红线）。
    assert_ne!(
        probe.identity.as_deref().expect("identity"),
        fingerprint.as_str(),
        "两个字段混用会让去重判定退化成猜"
    );
    assert!(
        probe.notes.is_empty(),
        "干净样本不该带备注: {:?}",
        probe.notes
    );
}

#[test]
fn text_carriers_have_no_magic_and_are_judged_by_content_evidence() {
    let harness = Harness::open();
    let probe = harness.service.probe(&fixture(GC_LOG));
    assert_eq!(probe.magic_offset, None, "GC 日志没有魔数，硬找会误判");
    assert!(probe.extension_formats.is_empty() || probe.extension_formats == [DataFormat::GcLog]);
    // 判定权在 detector：本模块不自立魔数规则（模块头「magic 是证据不是结论」）。
    let report = harness.service.inspect(&fixture(GC_LOG)).expect("inspect");
    assert_eq!(report.format, Some(DataFormat::GcLog));
    assert_eq!(
        report.confidence,
        harness
            .service
            .registry()
            .detect_file(&fixture(GC_LOG))
            .expect("识别")
            .confidence(),
        "置信度必须原样来自 detector，不得二次加工"
    );
}

// --------------------------------------------------------------------------------------
// 能力声明与可追溯定位
// --------------------------------------------------------------------------------------

#[test]
fn the_report_declares_version_support_and_features() {
    let harness = Harness::open();
    let report = harness.service.inspect(&fixture(GC_LOG)).expect("inspect");
    assert!(
        VersionSupport::ALL.contains(&report.version_support),
        "档位必须落在规范的四档里，实得 {:?}",
        report.version_support
    );
    assert_ne!(
        report.version_support,
        VersionSupport::Unsupported,
        "已入库的夹具格式不得被判成不支持（否则导入入口等于自断）"
    );
    // 文本载体应当可流式；虚报能力比不报更糟（JPA-07-004 §4.3）。
    assert!(
        report.capabilities.streaming || !report.capabilities.incremental,
        "声明 incremental 却不 streaming 的组合物理上不成立：{:?}",
        report.capabilities
    );
    assert!(report.ready, "合格样本必须可直接解析: {:?}", report.issues);
}

#[test]
fn text_carriers_are_locatable_by_line_binary_ones_are_not() {
    let harness = Harness::open();
    let text = harness
        .service
        .inspect(&fixture(THREAD_DUMP))
        .expect("inspect");
    assert_eq!(text.traceability.carrier, "text");
    assert!(text.traceability.line_number, "Thread Dump 必须可行号定位");
    assert!(text.traceability.byte_range && text.traceability.immutable_source);

    let binary = harness.service.inspect(&fixture(JFR)).expect("inspect");
    assert_eq!(binary.traceability.carrier, "binary");
    assert!(
        !binary.traceability.line_number,
        "二进制载体没有行号，虚报会误导 UI"
    );
    assert!(
        binary.traceability.byte_range,
        "chunk + byte range 是 JFR 的追溯单位"
    );
}

#[test]
fn the_dataset_type_follows_the_detected_format() {
    // JPA-01-002 §6 的分类口径 + 计划 §7 的 `--type` 缺省推断。
    assert_eq!(dataset_type_for(DataFormat::Jfr), DatasetType::Event);
    assert_eq!(dataset_type_for(DataFormat::GcLog), DatasetType::Gc);
    assert_eq!(
        dataset_type_for(DataFormat::ThreadDump),
        DatasetType::Thread
    );
    assert_eq!(dataset_type_for(DataFormat::Hprof), DatasetType::Heap);
    assert_eq!(
        dataset_type_for(DataFormat::CpuProfile),
        DatasetType::Profile
    );
    assert_eq!(dataset_type_for(DataFormat::Otlp), DatasetType::Trace);
    // 外部工具产出一次带来多类记录，标 Unknown 会让下游放弃按类取数。
    assert_eq!(dataset_type_for(DataFormat::External), DatasetType::Mixed);
}

#[test]
fn the_inspect_report_reuses_the_registry_detection() {
    let harness = Harness::open();
    let path = fixture(JFR);
    let report = harness.service.inspect(&path).expect("inspect");
    let direct = harness
        .service
        .registry()
        .detect_file(&path)
        .expect("识别")
        .require_decided()
        .expect("已判定");
    assert_eq!(
        report.parser_id.as_deref(),
        Some(direct.parser_id.as_str()),
        "服务必须复用同一个注册表的判定，而不是自己再认一遍"
    );
    assert_eq!(
        report.version_support, direct.support,
        "档位也要同源，否则 inspect 与 import 会给出不同结论"
    );
}

// --------------------------------------------------------------------------------------
// 登记与 Dataset 版本
// --------------------------------------------------------------------------------------

#[test]
fn an_import_receipt_carries_the_dataset_version_and_fingerprint() {
    let harness = Harness::open();
    let receipt = harness
        .service
        .import(&fixture(GC_LOG), harness.workspace_id, Harness::at())
        .expect("导入 GC 日志");

    assert_eq!(receipt.dataset_version, 1, "新建数据集的版本从 1 起");
    assert_eq!(
        harness
            .service
            .pipeline()
            .datasets()
            .version(receipt.outcome.dataset_id)
            .expect("版本"),
        1
    );
    assert_eq!(
        receipt.outcome.format,
        receipt.inspect.format.expect("已识别"),
        "落库后回报的格式必须与落库前判定的一致——两份真相会让 CLI 的拒绝理由变假"
    );
    assert!(
        receipt.fingerprint_matches_probe(),
        "登记进 data_asset 的指纹必须等于导入前算出的那份，否则追溯断链"
    );
    assert_eq!(
        receipt.outcome.size_bytes, receipt.inspect.probe.size_bytes,
        "大小同理，必须与文件系统一致"
    );
    assert!(receipt.rows_written() > 0, "解析必须产出记录行");
    assert_eq!(harness.datasets(), 1);
}

#[test]
fn importing_into_an_existing_dataset_bumps_the_version_and_keeps_v1() {
    let harness = Harness::open();
    let first = harness
        .service
        .import(&fixture(GC_LOG), harness.workspace_id, Harness::at())
        .expect("首次导入");
    let second = harness
        .service
        .import_into_dataset(
            first.outcome.dataset_id,
            &fixture(THREAD_DUMP),
            harness.workspace_id,
            Harness::at(),
        )
        .expect("追加导入");

    assert_eq!(second.dataset_version, 2, "追加导入必须推进版本（§13.3）");
    let v1 = harness
        .service
        .pipeline()
        .datasets()
        .get_version(first.outcome.dataset_id, 1)
        .expect("查 v1")
        .expect("§13.3 要求旧版本行保留");
    assert_eq!(v1.dataset_version, 1);
    assert!(v1.record_count > 0, "v1 必须钉住首次导入的记录数");
    assert_eq!(
        v1.record_count,
        first.rows_written(),
        "v1 的行数必须等于首次导入后的累计值，不得被第二次导入洗掉"
    );
    assert_eq!(
        harness
            .service
            .pipeline()
            .datasets()
            .require(first.outcome.dataset_id, "test")
            .expect("当前行")
            .dataset_version,
        2
    );
}

// --------------------------------------------------------------------------------------
// 计划 §7 明列的五类负例
// --------------------------------------------------------------------------------------

#[test]
fn a_magic_not_at_offset_zero_is_refused() {
    let harness = Harness::open();
    let fake = harness.dir.path().join("recording.jfr");
    prefix_copy(&fixture(JFR), &fake, &[0u8; 20]);

    let probe = harness.service.probe(&fake);
    assert_eq!(
        probe.magic_offset,
        Some(20),
        "伪样本的魔数偏移必须被如实报出（这是判定依据，不是噪声）"
    );
    assert!(!probe.magic_at_zero());
    // 扩展名 .jfr 只能当辅助线索（§6.1 第 6 级），不得把前缀垃圾洗成真 JFR。
    assert_eq!(
        probe.extension_formats,
        vec![DataFormat::Jfr],
        "扩展名暗示 JFR"
    );

    let error = harness
        .service
        .gate(&fake, &ParseOptions::default())
        .expect_err("前缀了 20 字节的 JFR 不得被当作 JFR 导入");
    assert_eq!(
        error.kind().label(),
        "UNSUPPORTED_FORMAT",
        "期望识别未通过类错误，实得 {}：{}",
        error.kind().label(),
        error.summary()
    );
    assert_eq!(harness.raw_objects(), 0, "被拒文件不得进入 raw/ 登记");
}

#[test]
fn an_extension_disagreeing_with_content_is_reported_not_followed() {
    let harness = Harness::open();
    let mislabeled = harness.dir.path().join("gc.log.jfr");
    std::fs::copy(fixture(GC_LOG), &mislabeled).expect("复制并改名");

    let report = harness.service.inspect(&mislabeled).expect("inspect");
    assert_eq!(
        report.format,
        Some(DataFormat::GcLog),
        "内容证据优先于扩展名（§6.1 六级顺序）"
    );
    assert_eq!(
        report.probe.extension_agrees,
        Some(false),
        "不一致必须被显式报出来，而不是悄悄按内容走"
    );
    assert!(report.probe.extension_formats.contains(&DataFormat::Jfr));
    // 建议的数据集类型跟内容走，不跟扩展名走。
    assert_eq!(report.suggested_dataset_type, DatasetType::Gc);
}

#[test]
fn an_unreachable_path_is_refused_with_its_reason() {
    let harness = Harness::open();
    let missing = harness.dir.path().join("nope/absent.jfr");

    let probe = harness.service.probe(&missing);
    assert!(!probe.exists && !probe.readable);
    assert_eq!(probe.size_bytes, 0);
    assert!(
        !probe.notes.is_empty(),
        "不可达路径必须留下原因，不能只给一串 0"
    );
    assert!(
        probe.summary().contains("不存在"),
        "摘要要能直接给人看：{}",
        probe.summary()
    );

    let error = harness
        .service
        .inspect(&missing)
        .expect_err("不可达路径不能出报告");
    assert_eq!(
        error.kind().label(),
        "INVALID_INPUT",
        "路径不存在是输入问题，不得伪装成权限错误（退出码 2 vs 11）"
    );
    assert!(
        error.summary().contains("absent.jfr"),
        "错误要指向是哪个文件：{}",
        error.summary()
    );
    assert_eq!(harness.raw_objects(), 0);
}

#[test]
fn a_read_only_input_still_imports_while_an_unreadable_one_is_refused() {
    let harness = Harness::open();
    let readonly = harness.dir.path().join("readonly.jfr");
    std::fs::copy(fixture(JFR), &readonly).expect("复制夹具");
    set_mode(&readonly, 0o444);

    // 只读是**正常输入**（采集脚本产出的样本就是只读的）：把它当负例拒绝，
    // 等于让用户没法导入自己的历史数据。
    let report = harness
        .service
        .inspect(&readonly)
        .expect("只读输入必须可判定");
    assert!(report.probe.readable, "{}", report.probe.summary());
    assert!(report.ready, "只读位不影响读取: {:?}", report.issues);

    let sealed = harness.dir.path().join("sealed.jfr");
    std::fs::copy(fixture(JFR), &sealed).expect("复制夹具");
    set_mode(&sealed, 0o000);
    if std::fs::File::open(&sealed).is_ok() {
        // 以 root 运行时 0o000 仍然可读——此时断言「不可读」就是假测试，
        // 如实跳过比制造一个必然绿的断言更有用。
        eprintln!("跳过：当前环境忽略权限位，不可读分支未覆盖");
        return;
    }
    let error = harness
        .service
        .gate(&sealed, &ParseOptions::default())
        .expect_err("不可读输入必须被拒");
    assert_eq!(
        error.kind().label(),
        "PERMISSION_DENIED",
        "期望权限类错误，实得 {}",
        error.kind().label()
    );
    assert_eq!(harness.raw_objects(), 0, "权限失败不得留下半成品资产");
}

#[test]
fn a_budget_smaller_than_the_input_is_refused_before_any_write() {
    let harness = Harness::open();
    // 单条记录上限必须一起调小：`ParseOptions::validate` 会拒绝
    // 「max_record_size > memory_limit_bytes」这种自相矛盾的预算（§17.3）。
    let options = ParseOptions {
        memory_limit_bytes: SMALL_BUDGET,
        max_record_size: 512,
        ..Default::default()
    };
    let path = fixture(GC_LOG);
    let size = std::fs::metadata(&path).expect("元数据").len();
    assert!(size > SMALL_BUDGET * 4, "夹具要足够大才能撑起这条负例");

    let error = harness
        .service
        .gate(&path, &options)
        .expect_err("超预算必须被拒");
    assert_eq!(
        error.kind().label(),
        "RESOURCE_EXHAUSTED",
        "期望资源类错误，实得 {}",
        error.kind().label()
    );
    assert_eq!(
        harness.raw_objects(),
        0,
        "预算判定落在读文件之前：等到解析器 OOM 才失败，代价是整轮 IO 白做且资产已登记"
    );

    // 取消标志同样必须在落库前生效，否则「取消」会留下一个 RUNNING 的会话。
    let cancelled = harness.dir.path().join("cancelled.jfr");
    std::fs::copy(fixture(GC_LOG), &cancelled).expect("复制");
    let flag = AtomicBool::new(true);
    let with_cancel = ParseOptions {
        cancel: std::sync::Arc::new(flag),
        ..Default::default()
    };
    let error = harness
        .service
        .gate(&cancelled, &with_cancel)
        .expect_err("已取消的任务不得落库");
    assert_eq!(
        error.kind().label(),
        "CANCELLED",
        "期望取消类错误，实得 {}",
        error.kind().label()
    );
}

#[test]
fn concurrent_imports_never_leave_a_half_written_dataset() {
    // R-24：SQLite 单写者下并发导入是真实场景（Desktop 里用户连点两次导入）。
    // 这里的红线**不是**「必须全部成功」——撞锁是数据库的正常反馈——而是
    // 「失败必须可重试、且数据集与会话都不得停在中间态」。一个停在
    // CREATED/INGESTING 的行会让后续的恢复逻辑无从归属。
    let harness = Harness::open();
    let mut handles = Vec::new();
    for index in 0..4 {
        let service = harness.service.clone();
        let workspace_id = harness.workspace_id;
        handles.push(std::thread::spawn(move || {
            let outcome = service.import(
                &fixture(if index % 2 == 0 { GC_LOG } else { THREAD_DUMP }),
                workspace_id,
                Timestamp::from_unix_millis(1_700_000_000_000 + index),
            );
            outcome.map(|receipt| receipt.outcome.dataset_id)
        }));
    }
    let results: Vec<Result<_, JpaError>> = handles
        .into_iter()
        .map(|handle| handle.join().expect("线程不得 panic"))
        .collect();
    let succeeded = results.iter().filter(|outcome| outcome.is_ok()).count();
    let failed = results.len() - succeeded;
    assert_eq!(succeeded + failed, 4, "四个并发导入都要有明确结论");

    for error in results.iter().filter_map(|outcome| outcome.as_ref().err()) {
        assert!(
            error.is_retryable(),
            "并发导入的失败必须是可重试类（撞锁），实得 {}：{}",
            error.kind().label(),
            error.summary()
        );
    }

    // 管线是「先建数据集行再解析」，所以失败也会留下一行——它必须被推到
    // 终态而不是留在 CREATED/INGESTING。
    let datasets = harness
        .service
        .pipeline()
        .datasets()
        .list(harness.workspace_id, None)
        .expect("列数据集");
    assert!(
        datasets.len() >= succeeded && datasets.len() <= 4,
        "数据集行数必须落在 [成功次数, 尝试次数] 里，实得 {}（成功 {succeeded}）",
        datasets.len()
    );
    for record in &datasets {
        assert!(
            matches!(
                record.state,
                DatasetState::Ready | DatasetState::Partial | DatasetState::Corrupted
            ),
            "数据集 {} 停在中间态 {:?}（恢复无从归属）",
            record.id,
            record.state
        );
        for session in harness
            .service
            .pipeline()
            .sessions()
            .sessions_for_dataset(record.id)
            .expect("列解析会话")
        {
            assert!(
                matches!(
                    session.status,
                    ParsingStatus::Completed | ParsingStatus::Partial | ParsingStatus::Failed
                ),
                "会话 {} 停在 {:?}，崩溃恢复会把它当成仍在跑",
                session.id,
                session.status
            );
        }
    }
    let corrupted = datasets
        .iter()
        .filter(|record| record.state == DatasetState::Corrupted)
        .count();
    if datasets.len() == results.len() {
        assert_eq!(
            corrupted, failed,
            "建行均成功时，失败数必须等于被标损坏的行数：成功 {succeeded} 失败 {failed} 损坏 {corrupted}"
        );
    } else {
        // 否则部分失败发生在建行之前（创建本身就撞了写锁），此时不得出现孤儿损坏行。
        assert_eq!(corrupted, 0, "未建行即失败时不得留下 Corrupted 孤儿行");
    }
    if failed > 0 {
        // 撞锁本身要能被观测到才算真的跑过这条负例（而不是并发没发生）。
        eprintln!("R-24 观测到 {failed} 次可重试失败（单写者约束生效）");
    }
    // 同一文件的两次导入必须去重而不是复制两份 raw 副本。
    let objects = harness.raw_objects();
    assert!(
        objects <= succeeded,
        "登记副本数不得超过成功次数（去重失效）：{objects} > {succeeded}"
    );
}

// --------------------------------------------------------------------------------------
// 拒绝即零写入
// --------------------------------------------------------------------------------------

#[test]
fn a_rejected_file_leaves_no_asset_or_dataset_behind() {
    let harness = Harness::open();
    let junk = harness.dir.path().join("mystery.bin");
    std::fs::write(&junk, b"this is neither JFR nor a log file at all").expect("写噪声样本");

    let report = harness.service.inspect(&junk).expect("未判定也得出报告");
    assert!(!report.ready, "无格式命中不得被判成可解析");
    assert_eq!(
        report.version_support,
        VersionSupport::Unsupported,
        "未判定时宁可虚高也不得虚报支持"
    );
    assert!(
        !report.issues.is_empty(),
        "拒绝理由必须可观测（NO_PARSER / ONLY_SECONDARY_EVIDENCE 之一）"
    );
    assert_eq!(report.suggested_dataset_type, DatasetType::Unknown);

    let error = harness
        .service
        .import(&junk, harness.workspace_id, Harness::at())
        .expect_err("不合格文件不得导入");
    assert_eq!(error.kind().label(), "UNSUPPORTED_FORMAT");
    assert_eq!(harness.raw_objects(), 0, "登记不得先于判定发生");
    assert_eq!(harness.datasets(), 0, "门禁不过时连数据集行都不该出现");
}

#[test]
fn an_unsupported_sample_is_refused_without_touching_storage() {
    // §6.1 末句「不支持版本不得解析」在应用层的落点：gate 必须挡住，
    // 而且拦下的结论与报告的结论必须是同一份（不得出现两处判定不一致）。
    let harness = Harness::open();
    let truncated = harness.dir.path().join("cut.jfr");
    let bytes = std::fs::read(fixture(JFR)).expect("读夹具");
    std::fs::write(&truncated, &bytes[..bytes.len() / 2]).expect("写截断样本");

    let report = harness.service.inspect(&truncated).expect("inspect");
    let options = ParseOptions::strict();
    match harness.service.gate(&truncated, &options) {
        Ok(allowed) => {
            assert!(allowed.ready, "放行时 ready 必须为真，否则 gate 在自相矛盾");
            assert_eq!(
                allowed.validation_ok, report.validation_ok,
                "gate 与 inspect 不得给出两份结论"
            );
        }
        Err(error) => {
            assert!(
                !report.ready,
                "报告说可解析却被 gate 拒了：两份真相会让 CLI 的拒绝理由是假的"
            );
            assert_eq!(
                error.kind().label(),
                "UNSUPPORTED_FORMAT",
                "实得 {}：{}",
                error.kind().label(),
                error.summary()
            );
            assert_eq!(harness.raw_objects(), 0, "被拒不得产生登记");
            assert_eq!(harness.datasets(), 0, "被拒不得产生数据集行");
        }
    }
}

/// 设置权限位（非 unix 直接跳过，调用方不依赖它判定正确性）。
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("设权限");
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

// --------------------------------------------------------------------------------------
// CLI 入口层（`run_import` / `inspect_dataset`）——计划 §7 的 `jpa data` 命令组
// --------------------------------------------------------------------------------------

/// `--memory-limit` 必须得到「超预算」而不是「限额互相矛盾」。
///
/// 这是真实踩过的：`ParseOptions::validate` 拒绝 `max_record_size > memory_limit_bytes`，
/// 而用户只调了一个——此时报用法错会把一个合理的预算限制当成写错参数。
#[test]
fn the_command_level_budget_is_reported_as_exhaustion_not_a_contradiction() {
    let harness = Harness::open();
    let request = ImportRequest {
        path: fixture(GC_LOG),
        memory_limit_bytes: Some(SMALL_BUDGET),
        ..ImportRequest::default()
    };
    let error = harness
        .service
        .run_import(&request, harness.workspace_id, Harness::at())
        .expect_err("预算小于输入必须被拒");
    assert_eq!(
        error.kind().label(),
        "RESOURCE_EXHAUSTED",
        "实得 {}：{}",
        error.kind().label(),
        error.summary()
    );
    assert_eq!(harness.raw_objects(), 0, "超预算不得先拷贝再失败");
    assert_eq!(harness.datasets(), 0, "超预算不得留下数据集行");
}

/// `--type` 写错时要直接给出可用值，不让用户去翻文档。
#[test]
fn an_unknown_type_label_lists_the_allowed_values() {
    let harness = Harness::open();
    let request = ImportRequest {
        path: fixture(GC_LOG),
        dataset_type: Some("gclog".to_string()),
        ..ImportRequest::default()
    };
    let error = harness
        .service
        .run_import(&request, harness.workspace_id, Harness::at())
        .expect_err("`gclog` 不是数据集类型（那是格式名）");
    assert_eq!(error.kind().label(), "INVALID_INPUT");
    assert!(
        error.summary().contains("GC/") && error.summary().contains("MIXED"),
        "报错必须列出可用值，实得：{}",
        error.summary()
    );
    assert_eq!(harness.datasets(), 0, "参数错不得产生写入");
}

/// `--dataset` 与 `--type` 同时给是矛盾请求：追加导入不得改数据集类型。
#[test]
fn a_type_and_dataset_combination_is_refused_before_any_write() {
    let harness = Harness::open();
    let first = harness
        .service
        .import(&fixture(GC_LOG), harness.workspace_id, Harness::at())
        .expect("首次导入");
    let before = harness.datasets();

    let request = ImportRequest {
        path: fixture(THREAD_DUMP),
        dataset_type: Some("THREAD".to_string()),
        into_dataset: Some(first.outcome.dataset_id.to_string()),
        ..ImportRequest::default()
    };
    let error = harness
        .service
        .run_import(&request, harness.workspace_id, Harness::at())
        .expect_err("矛盾参数必须被拒");
    assert_eq!(error.kind().label(), "INVALID_INPUT");
    assert_eq!(harness.datasets(), before, "拒绝不得提前进一个版本");
    let report = harness
        .service
        .inspect_dataset(first.outcome.dataset_id)
        .expect("体检仍可用");
    assert_eq!(report.dataset_version, 1, "被拒的追加导入不得推进版本");
}

/// 未登记的数据集 ID 要与「不是合法 UUID」区分开：前者可重试，后者要改参数。
#[test]
fn an_unregistered_dataset_id_exits_as_target_not_found() {
    let harness = Harness::open();
    let missing = DatasetId::new();
    let error = harness
        .service
        .inspect_dataset(missing)
        .expect_err("不存在的数据集必须报错");
    assert_eq!(
        error.exit_code(),
        jpa_kernel::ExitCode::TargetNotFound,
        "实得 {}",
        error.error_code_label()
    );
    // 路径当 id 传入属于另一类错：连 UUID 都不是。
    let error = DatasetId::parse("/tmp/some/file.jfr").expect_err("路径不是 UUID");
    assert_eq!(error.kind().label(), "INVALID_INPUT");
}

/// 同一个数据集，导入回执与体检报告不得给出两个结论（两份真相守护）。
#[test]
fn the_dataset_report_and_the_import_receipt_agree_on_partial() {
    let harness = Harness::open();
    let receipt = harness
        .service
        .import(&fixture(JFR), harness.workspace_id, Harness::at())
        .expect("导入");
    let report = harness
        .service
        .inspect_dataset(receipt.outcome.dataset_id)
        .expect("体检");
    assert_eq!(
        receipt.is_partial(),
        report.exit_code() != jpa_kernel::ExitCode::Success,
        "回执 partial={}，体检退出码={}（同一事实两个入口必须同结论）",
        receipt.is_partial(),
        report.exit_code().as_i32()
    );
    assert_eq!(
        report.record_count,
        receipt.rows_written(),
        "体检的入库行数必须就是回执里那个数，否则两边各自维护了一份计数"
    );
    assert_eq!(
        report.dataset_version, receipt.dataset_version,
        "版本号也必须同源"
    );
}
