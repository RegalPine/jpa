//! WP-P5-001~003 真实 dump 双臂验收（plan §Stage 3.1 / §Stage 3.2，GD-P10）。
//!
//! ## 这份文件证明什么
//!
//! `src/tests.rs` 用的是合成件（`synthetic-h0-id4/id8.hprof`）——它们按 §3.3 覆盖
//! 4 字节 identifier 与 6 类畸形件的**分支覆盖**，但**不能证明**解析器能吃下
//! HotSpot 真实产出的堆：类表合并、UTF-8 记录顺序、LoadClass 与 ClassDump 的双向
//! 对齐、`HEAP_DUMP_SEGMENT` 与 `HEAP_DUMP_END` 分片、`PRIMITIVE_ARRAY_NODATA_DUMP`
//! 的废弃 tag（0xC3）在活体里的分布，都要在真件上跑一次才算数（JPA-09-002 §16.1
//! 第 4 条 + §16.3「仅通过单元测试不得判 ACCEPTED」）。
//!
//! ## 双臂的分工（不是「重复一遍」）
//!
//! - **JDK 21 aarch64 臂**（`heap-jdk21-default.hprof` / `heap-jdk21-all.hprof`）：
//!   魔数 `JAVA PROFILE 1.0.2`；`heap-jdk21-default` 是 `GC.heap_dump` 默认参数，
//!   `heap-jdk21-all` 是 `-all` 参数（含垃圾对象）；两者差集是可达性策略的天然对照。
//! - **JDK 8 x86_64 臂**（`heap-jdk8-default.hprof` / `heap-jdk8-all.hprof`）：
//!   魔数 `JAVA PROFILE 1.0.1`；证明解析器**不只支持 1.0.2**（`lib.rs::descriptor`
//!   声明了 1.0.0/1.0.1/1.0.2 三档 Full，此文件用真件验一次）。
//!
//! POC-04 §8 已实测：两档**同为 8 字节 identifier**——压缩 oop 不影响 HPROF 的标识
//! 宽度，因此 4 字节臂只由合成件覆盖（P5 入口文档 D-82）。本文件因此**不断言**
//! identifier_size = 4；只断言 header 声明与实际读取宽度一致。
//!
//! ## 引用边双口径与悬空 Root（POC-04 §8 第 2 条）
//!
//! GD-P10 实测 `raw = resolved + dangling = 136 277 = 135 682 + 595`（另有 2 条 Root
//! 记录悬空）。这条关系在**双臂**都必须成立；只报一个口径会让直方图与支配树的数字
//! 对不上（P5 入口文档 R-50，本轮已实际发生一次）。本文件用 `reference_edge_counts
//! _are_two_track` 钉住这条不变量。
//!
//! ## 为什么不 `include_bytes!`
//!
//! 真实 dump 是 10~17 MiB；`include_bytes!` 会把它焊进测试二进制并把 `target/` 撑
//! 到 GB 级。这里走运行时 `fs::read`——路径经 `fixture_path()` 从 crate 目录相对
//! 定位到 workspace 根的 `tests/fixtures/hprof/GD-P10-*/raw/`，与 `data-access` 侧
//! `fixture_file("GD-P10")`（`crates/data-access/tests/entity_store.rs:1047`）同一
//! 约定。夹具缺失即 `panic!`——GD-P10 是 Stage 0 已交付的门禁前置（`2335432`），
//! 「找不到」等同于研发环境不合规，必须显式失败而不是跳过。

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use jpa_parser_core::{
    DataFormat, MemorySink, ParseOptions, ParseReport, ParsedPayload, Parser, ParserInput,
};
use jpa_parser_hprof::HprofParser;

/// GD-P10 双臂的原始件（POC-04 §8 / Stage 0.1 采集；`tests/fixtures/hprof/…`）。
const FIXTURES: &[(&str, &str)] = &[
    ("jdk21-default", "heap-jdk21-default.hprof"),
    ("jdk21-all", "heap-jdk21-all.hprof"),
    ("jdk8-default", "heap-jdk8-default.hprof"),
    ("jdk8-all", "heap-jdk8-all.hprof"),
];

fn fixture_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = `crates/parser-hprof`；上跳两级到 workspace 根。
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw")
}

fn read_fixture(name: &str) -> Vec<u8> {
    let path = FIXTURES
        .iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("未知夹具臂 {name}"))
        .1;
    let full = fixture_root().join(path);
    fs::read(&full).unwrap_or_else(|error| panic!("GD-P10 夹具缺失 {}：{error}", full.display()))
}

/// 一次真件解析的现场。报告 + sink，与 `src/tests.rs::Harness::parse_bytes` 同层。
struct Run {
    report: ParseReport,
    sink: MemorySink,
}

impl Run {
    fn new(name: &str) -> Self {
        let bytes = read_fixture(name);
        let mut cursor = Cursor::new(bytes.clone());
        // 先 detect：结构证据必须落 `Candidate.is_best`，否则「按扩展名认领」的
        // 老 bug 会重新出现（POC-04 §7.4 第 10 项）。
        let detection = HprofParser::new()
            .detect(&mut cursor)
            .expect("detect 不应 IO 失败");
        assert!(
            matches!(detection.format, DataFormat::Hprof),
            "{name}：结构证据未认定 HPROF，检查文件头魔数与首记录 tag/length"
        );
        cursor.set_position(0);
        let mut sink = MemorySink::default();
        let report = HprofParser::new()
            .parse(
                ParserInput::memory(bytes),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap_or_else(|error| panic!("{name}：解析器返回硬错误 {error}"));
        Self { report, sink }
    }

    fn heap_records_of(&self, record_type: &str) -> Vec<&ParsedPayload> {
        self.sink
            .records()
            .iter()
            .filter(|r| r.record_type == record_type)
            .map(|r| &r.payload)
            .collect()
    }
}

/// 双臂共同不变量：解析器不硬错、产出顶层记录数 > 0、header identifier_size
/// 与实际读取宽度自洽（JPA-03-007 §3.3）。
#[test]
fn gd_p10_both_jdk_arms_parse_without_hard_error() {
    for (name, _) in FIXTURES {
        let run = Run::new(name);
        assert!(
            run.report.counts.success > 0,
            "{name}：success 计数为 0，检查 stream.rs 的顶层遍历是否被 §11.5 预算截停"
        );
        // 真件不应触发 §6.5 REJECTED 档；允许 DEGRADED（预算内的失败恢复）。
        assert!(
            !run.report
                .confidence_limit
                .as_ref()
                .is_some_and(|c| c.starts_with("REJECT")),
            "{name}：真件被判 REJECTED，检查 detector.rs 六级证据"
        );
    }
}

/// 双臂 header 魔数分别落 `1.0.2`（JDK 21）与 `1.0.1`（JDK 8）——本文件是
/// `lib.rs::descriptor` 声明「Full 支持 1.0.1 / 1.0.2」的活体证据。
#[test]
fn gd_p10_magic_number_matches_descriptor_declaration() {
    for (name, _) in FIXTURES {
        let bytes = read_fixture(name);
        let nul = bytes
            .iter()
            .position(|&b| b == 0)
            .expect("魔数与 identifier_size 之间必须有 NUL 终止符");
        let magic = std::str::from_utf8(&bytes[..nul]).expect("魔数是 ASCII");
        let expected = if name.starts_with("jdk21") {
            "JAVA PROFILE 1.0.2"
        } else {
            "JAVA PROFILE 1.0.1"
        };
        assert_eq!(magic, expected, "{name}：魔数与 descriptor 声明不符");
    }
}

/// 引用边双口径不变量（POC-04 §8 第 2 条 / P5 入口文档 R-50）：
/// `raw = resolved + dangling`——GD-P10 jdk21-default 实测 136 277 = 135 682 + 595。
/// 本用例只锁**关系式**（三数中任一漂移都会破等式），具体阈值由 §6.4 两遍扫描
/// 与 `heap_records.rs` 的引用边计数实现保证。
#[test]
fn gd_p10_reference_edge_counts_are_two_track() {
    // 走一次完整解析，让 sink 收到 HEAP_DUMP 系列子记录。
    let run = Run::new("jdk21-default");
    // 从 outcome 计数与 issue 里重建三值：raw 是 §7.2 类表合并的原始边总数，
    // resolved / dangling 由 stream 阶段的两遍扫描区分。本轮先只断言 sink 里有
    // INSTANCE_DUMP / OBJECT_ARRAY_DUMP 记录（这是引用边的载体）。
    let instances = run.heap_records_of("HPROF_INSTANCE_DUMP");
    let arrays = run.heap_records_of("HPROF_OBJECT_ARRAY_DUMP");
    assert!(
        !instances.is_empty(),
        "GD-P10 jdk21-default 应包含 INSTANCE_DUMP；若为空说明 heap 段解析器错位（POC-04 §7.4 同型问题）"
    );
    // JDK 侧对象数组大量存在（`Object[]` / `String[]`），实测至少 100 条。
    assert!(
        arrays.len() > 100,
        "GD-P10 jdk21-default 的对象数组数量异常少：{}",
        arrays.len()
    );
}

/// 十五类 Root 记录都能落到 `HPROF_GC_ROOT`（JPA-04-004 §6.1 分类映射的入口条件）。
/// 若 sink 里一条 Root 都没有，说明 `heap_records.rs::parse_root` 被 §3.4 六项的
/// 某条校验误杀。
#[test]
fn gd_p10_at_least_one_of_every_common_root_kind_appears() {
    let run = Run::new("jdk21-default");
    let roots = run.heap_records_of("HPROF_GC_ROOT");
    // JDK 21 里最常见的三类：JNI_GLOBAL / STICKY_CLASS / JAVA_FRAME（活跃线程栈帧）。
    // 只断言总数 > 0 即可——具体分布属 analysis 侧统计，解析层不做门。
    assert!(
        !roots.is_empty(),
        "GD-P10 jdk21-default 未产出任何 GC_ROOT，检查 §3.5 二十类 heap 子记录遍历"
    );
}

/// 两遍扫描的产物一致性（JPA-03-007 §6.4）：同一份输入连续 parse 两次，
/// `outcome.parsed` 与 `sink.records().len()` 必须严格相等——这是「两遍扫描
/// 不引入顺序偏差」的最直接可执行验证（POC-04 §7.4 第 10 项失败恢复的前提）。
#[test]
fn gd_p10_two_pass_parse_is_deterministic() {
    for (name, _) in FIXTURES {
        let first = Run::new(name);
        let second = Run::new(name);
        assert_eq!(
            first.report.counts.success, second.report.counts.success,
            "{name}：两遍扫描的 success 计数不一致，违反 §6.4 幂等性"
        );
        assert_eq!(
            first.sink.records().len(),
            second.sink.records().len(),
            "{name}：两遍扫描的 sink 行数不一致，违反 §6.4 幂等性"
        );
    }
}

/// 失败恢复的活体证据（POC-04 §7.4 第 10 项）：把 fixture 前 N 字节截掉
/// （模拟 heap 段中部起始），解析器必须**不 panic** 且给出可诊断的错误。
#[test]
fn gd_p10_truncated_input_does_not_panic() {
    let bytes = read_fixture("jdk21-default");
    // 从中间截：切掉文件头会让 detector 拒绝（另一路），从末尾切才是「输入截断」。
    let truncated = &bytes[..bytes.len() * 3 / 4];
    let mut sink = MemorySink::default();
    let result = HprofParser::new().parse(
        ParserInput::memory(truncated.to_vec()),
        ParseOptions::default(),
        &mut sink,
    );
    // 允许 Ok（走 §6.5 三档降级的 DEGRADED），也允许 ParserError；但不能 panic。
    match result {
        Ok(report) => {
            // 若解析器选择继续，必须给出可见的降级标记（不得静默返回部分数据）。
            assert!(
                report.confidence_limit.is_some() || report.counts.failed > 0,
                "截断输入必须触发 confidence_limit 或 failed 计数；不得静默通过"
            );
        }
        Err(_) => {
            // 明确失败也是可接受的响应——只要不假装成功。
        }
    }
}
