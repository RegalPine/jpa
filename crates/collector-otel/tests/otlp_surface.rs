//! 跨 crate / 跨文档的**字面量对账**（计划 §Stage 8 第 1、2 条的可验证面）。
//!
//! # 这个文件在防什么
//!
//! 本 crate 有三处「只能靠约定维持一致」的接缝，而它们错位时**全都是静默的**：
//!
//! 1. **`raw_artifact` 十列**。本 crate 不得依赖 `jpa-storage`（计划 §Stage 1 依赖表），
//!    所以列名在 `artifact::RAW_ARTIFACT_COLUMNS` 里是第二份字面量。列名写错、漏一列、
//!    或者往一个语义是「八进制权限位」的列里填标签，落库时都不会报错——只会让
//!    `doctor` 与 `is_read_only()` 得到错的事实。
//! 2. **issue 码**。`otlp-signal-unsupported` 必须与 `parser-otel::otlp_issue::SIGNAL_UNSUPPORTED`
//!    逐字相同，否则同一条「信号不支持」在接收侧与解码侧显示成两个码，报告里就再也合不上。
//!    本层的其余码还必须**不与解码侧重名**，否则一个码会指两件事。
//! 3. **§14.1 十条上限**。规范文档里是十条中文项目符号，代码里是一张归属表。归属可以
//!    争论（本层裁定四条落接收侧、六条交解码侧，见 `config` 模块头），但**条目本身不许
//!    漂**：改文档或改表都必须让这个用例判红。
//!
//! 手法与 `crates/diagnostics/tests/agent_protocol.rs` 相同：**读兄弟 crate 的源码文本**
//! 对账，不需要新增依赖，也不需要在 CI 里装 JDK/OTel SDK。
//!
//! # 为什么有一条真跑 socket 的用例
//!
//! 「Metrics/Logs 计数显式 Unsupported」是本层对外的行为承诺。承诺的可验证形态是
//! **客户端看到的 501 条数 == `SignalCounts::unsupported_total()`**，这必须跨过真实的
//! TCP 边界去证，单元测试里数一个结构体不算。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jpa_collector_otel::artifact::{RawArtifactRow, RAW_ARTIFACT_COLUMNS};
use jpa_collector_otel::config::{LimitOwner, ReceiverConfig, LIMIT_TABLE};
use jpa_collector_otel::receiver::OtelHttpReceiver;
use jpa_collector_otel::signals::{
    issue_codes, SignalKind, ISSUE_CATALOG, ISSUE_CONTENT_ENCODING_PASSTHROUGH,
    ISSUE_CONTENT_TYPE_ASSUMED, ISSUE_SIGNAL_UNSUPPORTED,
};

/// 读同级 crate 或仓库文档的源文本。缺文件一律 panic——不写「跳过」。
fn read_sibling(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()))
}

/// 从 `crates/storage/src/sqlite/migration.rs` 取某张 `t!(...)` 的建表列（名字 + 声明类型）。
///
/// 自己剥而不引 `jpa-storage`，是因为本 crate 的依赖面里不能出现它（计划 §Stage 1）。
fn migration_columns(table: &str) -> Vec<(String, String)> {
    let src = read_sibling("../storage/src/sqlite/migration.rs");
    let anchor = format!("t!(\"{table}\"");
    let at = src
        .find(&anchor)
        .unwrap_or_else(|| panic!("migration.rs 里找不到表 `{table}`"));
    let tail = &src[at + anchor.len()..];
    let end = tail
        .find(')')
        .expect("建表宏必须以右括号闭合（找不到说明宏写法变了，对账逻辑得跟着改）");
    let body = &tail[..end];
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find('"') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else { break };
        let declared = &after[..close];
        // 列名在引号之前：取最后一个 `:` 之前、回退到非标识符边界的片段。
        let head = &rest[..open];
        if let Some(colon) = head.rfind(':') {
            let name: String = head[..colon]
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let name: String = name.chars().rev().collect();
            if !name.is_empty() {
                out.push((name, declared.to_owned()));
            }
        }
        rest = &after[close + 1..];
    }
    out
}

/// 取 `crates/parser-otel/src/lib.rs` 里 `pub mod otlp_issue` 的码值表。
fn parser_issue_codes() -> Vec<(String, String)> {
    let src = read_sibling("../parser-otel/src/lib.rs");
    let at = src
        .find("pub mod otlp_issue")
        .expect("parser-otel 必须导出 otlp_issue 命名空间");
    let body = &src[at..];
    let end = body.find('}').expect("otlp_issue 模块必须闭合");
    collect_const_str_pairs(&body[..end])
}

/// 从源码片段里取全部 `pub const NAME: &str = "value";`。
fn collect_const_str_pairs(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in src.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("pub const ") else {
            continue;
        };
        let Some((name, tail)) = rest.split_once(": &str = ") else {
            continue;
        };
        let value = tail
            .trim()
            .trim_end_matches(';')
            .trim_matches('"')
            .to_owned();
        out.push((name.to_owned(), value));
    }
    out
}

/// 取本 crate `signals.rs` 里声明的全部 `ISSUE_*` 码（**声明处**，不是表）。
fn declared_issue_consts() -> Vec<(String, String)> {
    let src = read_sibling("src/signals.rs");
    collect_const_str_pairs(&src)
        .into_iter()
        .filter(|(name, _)| name.starts_with("ISSUE_"))
        .collect()
}

/// 源码里出现的全部 `"otlp-..."` 字面量（用于证明码值没有被绕过表硬写回去）。
///
/// 只取「看起来像码」的那一段：`otlp-` 后面全为小写字母/数字/连字符。 artifact.rs 里的
/// `format!("otlp-{session_id}-{:06}.{}", ..)` 是**产物文件名前缀**，不是码，形状上就
/// 应当被排除在外（它含 `{`/`}`/`.`）。
fn otlp_literals_in(relative: &str) -> Vec<String> {
    let src = read_sibling(relative);
    let mut out = Vec::new();
    let mut rest = src.as_str();
    while let Some(open) = rest.find("\"otlp-") {
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else { break };
        let literal = &after[..close];
        if is_code_shape(literal) {
            out.push(literal.to_owned());
        }
        rest = &after[close + 1..];
    }
    out
}

/// `otlp-<kebab>` 形状（全小写、数字、连字符，不含格式占位符或点号）。
fn is_code_shape(value: &str) -> bool {
    let Some(tail) = value.strip_prefix("otlp-") else {
        return false;
    };
    !tail.is_empty()
        && tail
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

// ---------------------------------------------------------------- 1. raw_artifact 列

#[test]
fn raw_artifact_columns_match_the_storage_migration() {
    let columns = migration_columns("raw_artifact");
    let names: Vec<&str> = columns.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names.len(),
        RAW_ARTIFACT_COLUMNS.len(),
        "列数漂移：migration 给 {names:?}"
    );
    assert_eq!(names, RAW_ARTIFACT_COLUMNS, "列名与列序必须与建表逐字一致");
}

#[test]
fn the_mode_column_is_octal_permission_bits_not_a_source_label() {
    // (a) 建表侧 `mode` 是 TEXT；语义侧（storage::raw::artifact）把它当八进制权限位。
    let columns = migration_columns("raw_artifact");
    let mode_type = columns
        .iter()
        .find(|(name, _)| name == "mode")
        .map(|(_, ty)| ty.clone())
        .expect("raw_artifact 必须有 mode 列");
    assert_eq!(
        mode_type, "TEXT",
        "mode 的存储类型变了，本层的空串口径要重判"
    );

    let raw = read_sibling("../storage/src/raw/artifact.rs");
    assert!(
        raw.contains("pub const READONLY_MODE: u32 = 0o444"),
        "storage 侧 mode 的取值口径变了（八进制权限位），本层的空列判定需要复算"
    );
    assert!(
        raw.contains("fn mode_bits(&self) -> Option<u32>"),
        "storage 侧不再按八进制解析 mode ⇒ 本层留空的意义要重新论证"
    );

    // (b) 本层投影必须把 mode 留空，且不能塞进任何标签。
    let mut artifact = jpa_collector_otel::artifact::OtelArtifact {
        kind_label: jpa_collector_otel::artifact::OtelArtifact::KIND_LABEL,
        relative_path: PathBuf::from("req/otlp-req-000000.pb"),
        size_bytes: 4,
        sha256: None,
        encoding_label: "otlp+protobuf",
        signal: SignalKind::Traces,
        received_at: jpa_kernel::Timestamp::now(),
        protocol: jpa_collector_otel::artifact::ProtocolCompat::new(
            "HTTP/1.1",
            jpa_collector_otel::http::ContentType::Protobuf,
            "test",
            Vec::new(),
        ),
        seq: 0,
        request_id: "req".to_owned(),
        session_id: "req".to_owned(),
        notes: Vec::new(),
    };
    artifact.sha256 = Some("ab".repeat(32));
    let row = RawArtifactRow::of(&artifact, None);
    assert!(
        matches!(row.get("mode"), Some("")),
        "mode 列必须存在且恰为空串（不是缺列、也不是标签）：{:?}",
        row.get("mode")
    );
    assert!(
        row.get("mode").unwrap_or_default().parse::<u32>().is_err(),
        "留空不会被 `mode_bits()` 当成合法的八进制值误读"
    );
    assert!(
        row.blank_columns().contains(&"mode"),
        "mode 必须被点名为本层留空的列，否则上层会以为它已经填好了"
    );
}

#[test]
fn integer_columns_only_ever_get_a_number_or_blank_from_this_layer() {
    let columns = migration_columns("raw_artifact");
    let artifact = jpa_collector_otel::artifact::OtelArtifact {
        kind_label: jpa_collector_otel::artifact::OtelArtifact::KIND_LABEL,
        relative_path: PathBuf::from("req/otlp-req-000000.pb"),
        size_bytes: 17,
        sha256: None,
        encoding_label: "otlp+protobuf",
        signal: SignalKind::Traces,
        received_at: jpa_kernel::Timestamp::now(),
        protocol: jpa_collector_otel::artifact::ProtocolCompat::new(
            "HTTP/1.1",
            jpa_collector_otel::http::ContentType::Protobuf,
            "test",
            Vec::new(),
        ),
        seq: 0,
        request_id: "req".to_owned(),
        session_id: "req".to_owned(),
        notes: Vec::new(),
    };
    // 给一个明确的 verified_at，验证「已知的 INTEGER 列一定写成数字」。
    let row = RawArtifactRow::of(&artifact, Some(jpa_kernel::Timestamp::now()));
    for (name, ty) in &columns {
        let value = row.get(name).unwrap_or_else(|| panic!("投影缺列 {name}"));
        if ty == "INTEGER" {
            assert!(
                value.is_empty() || value.parse::<i64>().is_ok(),
                "{name} 声明为 INTEGER，本层给出的 {value:?} 两者都不是"
            );
        }
    }
    assert!(
        row.get("size_bytes")
            .unwrap_or_default()
            .parse::<i64>()
            .is_ok(),
        "size_bytes 是本层能确证的事实，必须是数字"
    );
    assert!(
        !row.get("collected_at").unwrap_or_default().is_empty(),
        "collected_at 产生在接收瞬间，没有理由留空"
    );
}

// ---------------------------------------------------------------- 2. issue 码

#[test]
fn issue_code_literal_is_shared_with_the_parser_side() {
    let parser = parser_issue_codes();
    let signal = parser
        .iter()
        .find(|(name, _)| name == "SIGNAL_UNSUPPORTED")
        .map(|(_, value)| value.clone())
        .expect("parser-otel 必须有 otlp_issue::SIGNAL_UNSUPPORTED");
    assert_eq!(
        signal, ISSUE_SIGNAL_UNSUPPORTED,
        "同一个语义必须是同一个码字面量"
    );
    // 501 的响应体必须带上这个码，否则「计数显式 Unsupported」在客户端侧不可见。
    // 这里钉的是「`http.rs` 真的引了这个共享常量」而不是自己写了一个同值字面量。
    let http_src = read_sibling("src/http.rs");
    assert!(
        http_src.contains("crate::signals::ISSUE_SIGNAL_UNSUPPORTED"),
        "http.rs 必须以共享常量构造 501 的码，不得就地写字面量"
    );
    let response = jpa_collector_otel::http::Response::unsupported_signal(SignalKind::Metrics);
    assert_eq!(response.status, 501);
    assert!(
        response.body_text().contains(ISSUE_SIGNAL_UNSUPPORTED),
        "501 响应体必须携带共享码：{}",
        response.body_text()
    );
}

#[test]
fn the_catalog_is_the_single_source_for_every_declared_code() {
    let declared = declared_issue_consts();
    assert!(
        declared.len() >= ISSUE_CATALOG.len(),
        "signals.rs 里声明的 ISSUE_* 少于登记表"
    );
    let catalog = issue_codes();
    assert_eq!(
        catalog.len(),
        ISSUE_CATALOG.len(),
        "登记表自相矛盾（有重复码）"
    );
    for (name, value) in &declared {
        assert!(
            catalog.contains(&value.as_str()),
            "{name} = {value:?} 没进 ISSUE_CATALOG，等于漏登一个对外承诺的码"
        );
        assert!(
            is_code_shape(value),
            "{name} 的码值 {value:?} 不符合 `otlp-<kebab>` 形状"
        );
    }
    // 本层任何源文件都不许出现「绕过登记表的码字面量」。
    for file in [
        "src/http.rs",
        "src/receiver.rs",
        "src/adapter.rs",
        "src/artifact.rs",
        "src/signals.rs",
    ] {
        for literal in otlp_literals_in(file) {
            assert!(
                catalog.contains(&literal.as_str()),
                "{file} 里硬写了码 {literal:?}，它不在 ISSUE_CATALOG 之内"
            );
        }
    }
}

#[test]
fn receiver_and_parser_namespaces_share_exactly_one_code() {
    let parser: Vec<String> = parser_issue_codes().into_iter().map(|(_, v)| v).collect();
    let ours = issue_codes();
    let shared: Vec<String> = ours
        .iter()
        .map(|code| (*code).to_owned())
        .filter(|code| parser.contains(code))
        .collect();
    assert_eq!(
        shared,
        vec![ISSUE_SIGNAL_UNSUPPORTED.to_owned()],
        "接收侧与解码侧只应共享「信号不支持」这一个码；多一个就说明有一处把两层混成了同码"
    );
    // 解码侧特有的码不得被本层「顺手实现」——本层不解码。
    for (name, value) in parser_issue_codes() {
        if value == ISSUE_SIGNAL_UNSUPPORTED {
            continue;
        }
        assert!(
            !ours.contains(&value.as_str()),
            "本层不该发解码侧的码 {name} = {value:?}（collector 不解码）"
        );
    }
}

// ---------------------------------------------------------------- 3. §14.1 十条

#[test]
fn the_limit_table_is_the_spec_section_14_1_bullet_list() {
    let doc = read_sibling("../../docs/JPA-03-009 OpenTelemetry 集成规范.md");
    let at = doc
        .find("### 14.1 Receiver 资源控制")
        .expect("规范里必须有 §14.1");
    let body = &doc[at..];
    let end = body.find("\n### ").expect("§14.1 必须有下一节");
    let bullets: Vec<String> = body[..end]
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- "))
        // 规范行文带句末「。」，代码里的条目名不带；只剥行末那一个点号。
        .map(|item| item.trim_end_matches('。').to_owned())
        .collect();
    assert_eq!(bullets.len(), 10, "§14.1 原文应是十条必须配置项");
    let table: Vec<&str> = LIMIT_TABLE.iter().map(|(name, _)| *name).collect();
    let spec: Vec<&str> = bullets.iter().map(String::as_str).collect();
    assert_eq!(
        table, spec,
        "LIMIT_TABLE 的条目与顺序必须与规范 §14.1 逐字一致"
    );
    // 归属裁定：本层落地 4 条，其余 6 条点名交 parser-otel（`config` 模块头的论证）。
    let owned = LIMIT_TABLE
        .iter()
        .filter(|(_, owner)| matches!(owner, LimitOwner::Receiver))
        .count();
    assert_eq!(
        owned, 4,
        "落在接收侧的 §14.1 条目数变了，模块头与画像文档要一起改"
    );
    assert_eq!(LIMIT_TABLE.len() - owned, 6);
}

// ---------------------------------------------------------------- 4. 真跑：501 计数

/// 起一个回环接收器并把载荷 POST 上去，返回响应文本。
fn post_endpoint(path: &str, body: &[u8], artifact_dir: &Path) -> (String, Vec<String>) {
    let mut config = ReceiverConfig::loopback(0);
    config.artifact_dir = artifact_dir.to_path_buf();
    let receiver = OtelHttpReceiver::new(config);
    let bound = receiver.start().expect("回环绑定必须成功");
    let response = {
        let mut stream = TcpStream::connect(("127.0.0.1", bound.port())).expect("连接回环端口");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("设读超时");
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-protobuf\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).expect("写请求");
        stream.write_all(body).expect("写体");
        stream.flush().expect("flush");
        let mut out = Vec::new();
        stream.read_to_end(&mut out).expect("读响应");
        String::from_utf8_lossy(&out).into_owned()
    };
    let report = bound.shutdown();
    (response, report.disclosures())
}

#[test]
fn metrics_and_logs_arrivals_answer_501_once_each_and_are_counted() {
    let dir = std::env::temp_dir().join(format!("jpa-otel-surface-{}", std::process::id()));
    let mut unsupported = 0_usize;
    for path in ["/v1/metrics", "/v1/logs"] {
        let (response, _) = post_endpoint(path, b"\x0a\x00", &dir);
        assert!(response.starts_with("HTTP/1.1 501"), "{path} ⇒ {response}");
        assert!(
            response.contains(ISSUE_SIGNAL_UNSUPPORTED),
            "{path} 的 501 必须带共享码：{response}"
        );
        assert!(
            !response.contains("retry-after"),
            "501 不可重试，否则客户端会形成请求风暴：{response}"
        );
        unsupported += 1;
    }
    // 计数的可验证形态：状态码分布里的 501 条数 == unsupported 信号数 == 披露提到的条数。
    let mut config = ReceiverConfig::loopback(0);
    config.artifact_dir = dir.join("second");
    let receiver = OtelHttpReceiver::new(config);
    let bound = receiver.start().expect("第二个接收器用另一个端口");
    for path in ["/v1/metrics", "/v1/logs"] {
        let mut stream = TcpStream::connect(("127.0.0.1", bound.port())).unwrap();
        let payload = b"\x0a\x01\x02";
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-protobuf\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(payload).unwrap();
        stream.flush().unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        assert!(
            String::from_utf8_lossy(&out).starts_with("HTTP/1.1 501"),
            "{path}"
        );
    }
    let stats = bound.stats();
    let signals = bound.signals();
    let report = bound.shutdown();
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(
        stats.by_status.get(&501).copied().unwrap_or(0) as usize,
        unsupported,
        "501 的条数必须等于本用例发出的不交付信号条数"
    );
    assert_eq!(
        signals.unsupported_total() as usize,
        unsupported,
        "「计数显式 Unsupported」的承诺落在这里，少一笔就是静默丢弃"
    );
    assert!(signals.any_unsupported());
    let disclosures = report.disclosures().join("\n");
    assert!(
        disclosures.contains(ISSUE_SIGNAL_UNSUPPORTED)
            || disclosures.contains("不支持")
            || disclosures.contains("Metrics"),
        "关停披露必须让不交付信号可见：{disclosures}"
    );
    // 交付面只有 Traces：另外两条 endpoint 路径必须存在但标记不交付。
    assert_eq!(SignalKind::Traces.endpoint(), Some("/v1/traces"));
    assert_eq!(SignalKind::Metrics.endpoint(), Some("/v1/metrics"));
    assert_eq!(SignalKind::Logs.endpoint(), Some("/v1/logs"));
    assert!(!SignalKind::Metrics.is_delivered());
    assert!(!SignalKind::Logs.is_delivered());
    // 两个告警码也必须是登记表里的（它们出现在 §4.4 披露里）。
    let codes = issue_codes();
    assert!(codes.contains(&ISSUE_CONTENT_TYPE_ASSUMED));
    assert!(codes.contains(&ISSUE_CONTENT_ENCODING_PASSTHROUGH));
}
