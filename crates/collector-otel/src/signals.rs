//! 信号范围、OTLP 端点与「不支持」计数（JPA-03-009 §4.2 三个 Export 接口、§18.3 信号范围；
//! 计划 §Stage 8 第 2 条「Metrics/Logs 信号计数显式 Unsupported，沿用 P6 **D-94** 口径」）。
//!
//! # 为什么「计数」而不是「拒绝就算完」
//!
//! §4.2 要求支持 `TraceService.Export` / `MetricsService.Export` / `LogsService.Export`
//! 三个接口，而本轮只交 Traces。三种做法里：
//!
//! - 只接 `/v1/traces`、其余路径一律 404 ⇒ 客户端看不出「你不支持」与「你打错了」，
//!   且服务端的证据面里**没有一行**说明 Metrics 曾到过；
//! - 接了但静默丢弃 ⇒ 正是 P6 钉过的「静默丢数据」形状；
//! - **接了、按信号计数、回 501（不可重试）** ⇒ 本 crate 采用这条：计数进
//!   [`SignalCounts`]，501 的 `code` 携带 [`ISSUE_SIGNAL_UNSUPPORTED`]，报告与审计
//!   都能指到具体条数。
//!
//! # 与 `parser-otel` 的常量对账
//!
//! 依赖边禁止 `collector-otel → parser-otel`（计划 §Stage 1 表格「只收字节不解码」），
//! 因此 issue 码在这里是**第二份字面量**。两份必须逐字相同，否则同一条「信号不支持」
//! 会在接收侧与解码侧显示成两个码。用例
//! `tests/otlp_surface.rs::issue_code_literal_is_shared_with_the_parser_side`
//! 用文件读取做对账（与 `crates/diagnostics/tests/agent_protocol.rs` 同一手法），
//! 不靠注释约束。

use std::fmt;

/// 「该信号不支持」的 issue 码字面量。
///
/// 必须与 `crates/parser-otel/src/lib.rs:115` 的 `otlp_issue::SIGNAL_UNSUPPORTED`
/// 逐字相同（P6 **D-94** 口径的落点）。
pub const ISSUE_SIGNAL_UNSUPPORTED: &str = "otlp-signal-unsupported";
/// 「Content-Type 缺失、按 OTLP 默认判为 protobuf」的告警码。
pub const ISSUE_CONTENT_TYPE_ASSUMED: &str = "otlp-content-type-assumed";
/// 「带 Content-Encoding，本层原样保留字节、不解压」的告警码。
pub const ISSUE_CONTENT_ENCODING_PASSTHROUGH: &str = "otlp-content-encoding-passthrough";
/// 「队列满 / 并发满 / 速率超限导致的主动丢弃」计数名（背压，可重试）。
pub const ISSUE_BACKPRESSURE: &str = "otlp-receiver-backpressure";
/// 「声明体积超上限，先拒后读」计数名（不可重试）。
pub const ISSUE_BODY_OVER_LIMIT: &str = "otlp-body-over-limit";
/// 「超过 §14.1 第 10 条接收速率」的拒绝码（429，可重试）。
pub const ISSUE_RATE_LIMITED: &str = "otlp-rate-limited";
/// 「并发额度已满」的拒绝码（503，可重试）。
pub const ISSUE_TOO_MANY_CONNECTIONS: &str = "otlp-too-many-connections";

// —— 以下十七个码是 `http::HeadError::code()` / `http::CompatWarning::code()` 的值域。
// 它们住在这里而不是就地写字面量，是为了让「本层到底会说出哪些码」有一个可枚举的
// 权威表（`ISSUE_CATALOG`），而不是散在两个 `match`  arms 里。
/// 一个字节都没读到（对端连上就断）。
pub const ISSUE_EMPTY_REQUEST: &str = "otlp-empty-request";
/// 请求行形状不合法。
pub const ISSUE_MALFORMED_REQUEST_LINE: &str = "otlp-malformed-request-line";
/// 头部行含控制字符 / 无冒号 / 裸 CR。
pub const ISSUE_INVALID_HEADER_LINE: &str = "otlp-invalid-header-line";
/// 请求头总长超上限（唯一可重试的头部拒绝）。
pub const ISSUE_HEADERS_TOO_LARGE: &str = "otlp-headers-too-large";
/// HTTP 版本不在 1.0/1.1。
pub const ISSUE_HTTP_VERSION_UNSUPPORTED: &str = "otlp-http-version-unsupported";
/// 绝对形式请求目标（代理转发形状，本层不是代理）。
pub const ISSUE_ABSOLUTE_FORM_TARGET: &str = "otlp-absolute-form-target";
/// 非 POST。
pub const ISSUE_METHOD_NOT_ALLOWED: &str = "otlp-method-not-allowed";
/// 路径不是三个 OTLP 端点之一。
pub const ISSUE_UNKNOWN_ENDPOINT: &str = "otlp-unknown-endpoint";
/// `Content-Length` 缺失。
pub const ISSUE_LENGTH_REQUIRED: &str = "otlp-length-required";
/// `Content-Length` 不是非负十进制。
pub const ISSUE_INVALID_CONTENT_LENGTH: &str = "otlp-invalid-content-length";
/// 多个不等值的 `Content-Length`（请求走私形状）。
pub const ISSUE_CONFLICTING_CONTENT_LENGTH: &str = "otlp-conflicting-content-length";
/// 同时有 `Content-Length` 与 `Transfer-Encoding`。
pub const ISSUE_CONFLICTING_FRAMING: &str = "otlp-conflicting-framing";
/// `Transfer-Encoding: chunked`（计划 §Stage 8 原文「明确拒绝」）。
pub const ISSUE_CHUNKED_NOT_SUPPORTED: &str = "otlp-chunked-not-supported";
/// 其他 `Transfer-Encoding` token。
pub const ISSUE_TRANSFER_ENCODING_UNSUPPORTED: &str = "otlp-transfer-encoding-unsupported";
/// `Content-Type` 不是 protobuf 也不是 JSON。
pub const ISSUE_CONTENT_TYPE_UNSUPPORTED: &str = "otlp-content-type-unsupported";
/// 声明长度与实收字节不符。
pub const ISSUE_INCOMPLETE_BODY: &str = "otlp-incomplete-body";
/// 出现本层未建模的请求头：保留不拒（§4.4）。
pub const ISSUE_UNKNOWN_HEADERS_KEPT: &str = "otlp-unknown-headers-kept";

// —— 以下三个码是 `adapter::OtelCollector::poll` 交出的会话面结论码（`PollOutcome::Failed`）。
/// 它们与头部拒绝码不同层：那里说的是「这一批我没收」，这里说的是「这个会话不能再拉」。
/// 会话已终局（已取消/已停）后还要 `poll`。
pub const ISSUE_SESSION_TERMINAL: &str = "otlp-session-terminal";
/// 本会话批数上限（§14.1 第 8 条的接收侧近似）已用尽。
pub const ISSUE_BATCH_CAP_REACHED: &str = "otlp-batch-cap-reached";
/// 批次已取出但落盘失败（`raw_artifact` 写不进去）。
pub const ISSUE_ARTIFACT_WRITE_FAILED: &str = "otlp-artifact-write-failed";

/// 本层会发出的**全部** issue 码（一个不多、一个不少）。
///
/// 为什么要这张表：码值原先散在 `http.rs` 的 `with_code(...)` 与两个 `code()` 的
/// arms 里，于是「本层到底会说出哪些码」只能靠通读源码回答——而 Stage 9 的报告与
/// 审计要按码归类。有了它，`tests/otlp_surface.rs` 可以把每个码拿去与
/// `parser-otel::otlp_issue` 对账，并证明本层与解码侧只共享一个同名码。
pub const ISSUE_CATALOG: [(&str, &str); 27] = [
    ("信号本轮不交付", ISSUE_SIGNAL_UNSUPPORTED),
    ("Content-Type 缺失", ISSUE_CONTENT_TYPE_ASSUMED),
    (
        "Content-Encoding 不解压",
        ISSUE_CONTENT_ENCODING_PASSTHROUGH,
    ),
    ("背压丢弃", ISSUE_BACKPRESSURE),
    ("体积超上限", ISSUE_BODY_OVER_LIMIT),
    ("速率超限", ISSUE_RATE_LIMITED),
    ("并发额度满", ISSUE_TOO_MANY_CONNECTIONS),
    ("空请求", ISSUE_EMPTY_REQUEST),
    ("请求行不合法", ISSUE_MALFORMED_REQUEST_LINE),
    ("头部行不合法", ISSUE_INVALID_HEADER_LINE),
    ("请求头超限", ISSUE_HEADERS_TOO_LARGE),
    ("HTTP 版本不支持", ISSUE_HTTP_VERSION_UNSUPPORTED),
    ("绝对形式目标", ISSUE_ABSOLUTE_FORM_TARGET),
    ("方法不允许", ISSUE_METHOD_NOT_ALLOWED),
    ("端点未知", ISSUE_UNKNOWN_ENDPOINT),
    ("缺 Content-Length", ISSUE_LENGTH_REQUIRED),
    ("Content-Length 非法", ISSUE_INVALID_CONTENT_LENGTH),
    ("Content-Length 冲突", ISSUE_CONFLICTING_CONTENT_LENGTH),
    ("分帧方式冲突", ISSUE_CONFLICTING_FRAMING),
    ("chunked 不支持", ISSUE_CHUNKED_NOT_SUPPORTED),
    (
        "Transfer-Encoding 不支持",
        ISSUE_TRANSFER_ENCODING_UNSUPPORTED,
    ),
    ("Content-Type 不支持", ISSUE_CONTENT_TYPE_UNSUPPORTED),
    ("体未收满", ISSUE_INCOMPLETE_BODY),
    ("未知头部保留", ISSUE_UNKNOWN_HEADERS_KEPT),
    ("会话已终局", ISSUE_SESSION_TERMINAL),
    ("会话批数用尽", ISSUE_BATCH_CAP_REACHED),
    ("产物落盘失败", ISSUE_ARTIFACT_WRITE_FAILED),
];

/// 本层全部拒绝/告警码的取值（与 [`ISSUE_CATALOG`] 同源）。
#[must_use]
pub fn issue_codes() -> Vec<&'static str> {
    ISSUE_CATALOG.iter().map(|(_, code)| *code).collect()
}

/// 一个 OTLP 信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SignalKind {
    /// Trace 导出（本轮唯一交付）
    Traces,
    /// Metrics 导出（本轮不接，计数）
    Metrics,
    /// Logs 导出（本轮不接，计数）
    Logs,
    /// 既不是三者之一：可能是健康检查、也可能是别的产品打错了端口
    Unknown,
}

impl SignalKind {
    /// 全 4 值。
    pub const ALL: [SignalKind; 4] = [
        SignalKind::Traces,
        SignalKind::Metrics,
        SignalKind::Logs,
        SignalKind::Unknown,
    ];

    /// 人读标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SignalKind::Traces => "TRACES",
            SignalKind::Metrics => "METRICS",
            SignalKind::Logs => "LOGS",
            SignalKind::Unknown => "UNKNOWN",
        }
    }

    /// 本轮是否交付该信号（`false` 的两项必须进计数，见模块头）。
    #[must_use]
    pub const fn is_delivered(self) -> bool {
        matches!(self, SignalKind::Traces)
    }

    /// 标准 OTLP/HTTP 端点（§4.2 三接口的 HTTP 映射）。
    #[must_use]
    pub const fn endpoint(self) -> Option<&'static str> {
        match self {
            SignalKind::Traces => Some("/v1/traces"),
            SignalKind::Metrics => Some("/v1/metrics"),
            SignalKind::Logs => Some("/v1/logs"),
            SignalKind::Unknown => None,
        }
    }
}

impl fmt::Display for SignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 由请求路径判定信号（不做前缀宽松匹配：`/v1/traces/x` 不是 OTLP 端点）。
///
/// 大小写按 OTLP/HTTP 的通常部署按原样比较，但允许尾部 `/`——那只是 URL 书写差异，
/// 把它判成 Unknown 会让同一批客户端分成两类计数。
#[must_use]
pub fn parse_signal_path(path: &str) -> SignalKind {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    match trimmed {
        "/v1/traces" => SignalKind::Traces,
        "/v1/metrics" => SignalKind::Metrics,
        "/v1/logs" => SignalKind::Logs,
        _ => SignalKind::Unknown,
    }
}

/// 按信号的接收计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignalCounts {
    /// 收下的 Trace 批数
    pub traces: u64,
    /// 见过的 Metrics 请求数（回 501，不计入交付能力）
    pub metrics: u64,
    /// 见过的 Logs 请求数（同上）
    pub logs: u64,
    /// 端点不认识的请求数
    pub unknown: u64,
}

impl SignalCounts {
    /// 空计数。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            traces: 0,
            metrics: 0,
            logs: 0,
            unknown: 0,
        }
    }

    /// 记一次到达（无论最终是否被接收，到达本身要留证据）。
    pub fn record(&mut self, kind: SignalKind) {
        match kind {
            SignalKind::Traces => self.traces += 1,
            SignalKind::Metrics => self.metrics += 1,
            SignalKind::Logs => self.logs += 1,
            SignalKind::Unknown => self.unknown += 1,
        }
    }

    /// 真正交付的信号数（Traces）。
    #[must_use]
    pub const fn delivered_total(&self) -> u64 {
        self.traces
    }

    /// 不支持信号数：与 P6 `SignalCounts::unsupported_total()` 同一算式（**D-94**）。
    #[must_use]
    pub const fn unsupported_total(&self) -> u64 {
        self.metrics.saturating_add(self.logs)
    }

    /// 全部到达数（含不认识的端点）。
    #[must_use]
    pub const fn arrived_total(&self) -> u64 {
        self.traces
            .saturating_add(self.metrics)
            .saturating_add(self.logs)
            .saturating_add(self.unknown)
    }

    /// 是否有不支持的信号到过（有则必须披露，见 [`Self::disclosures`]）。
    #[must_use]
    pub const fn any_unsupported(&self) -> bool {
        self.unsupported_total() > 0
    }

    /// 强制披露行：出现过的每一类都要有文案，没出现的一类都不写。
    ///
    /// 「没出现也写一行」会让报告里满是 0 值的噪声；「出现了却不写」就是静默丢数据。
    /// 两者都被用例 `unsupported_arrivals_are_never_silent` 钉住。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.metrics > 0 {
            out.push(format!(
                "{ISSUE_SIGNAL_UNSUPPORTED}：收到 {self_metrics} 个 Metrics 导出请求，本轮不接\
                 （沿用 P6 D-94 口径），已按 501 拒绝且未落任何产物",
                self_metrics = self.metrics
            ));
        }
        if self.logs > 0 {
            out.push(format!(
                "{ISSUE_SIGNAL_UNSUPPORTED}：收到 {} 个 Logs 导出请求，本轮不接（同上）",
                self.logs
            ));
        }
        if self.unknown > 0 {
            out.push(format!(
                "收到 {} 个非 OTLP 端点请求（既不是 /v1/traces 也不是 /v1/metrics、/v1/logs）",
                self.unknown
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_path_parse_covers_the_three_otlp_endpoints() {
        assert_eq!(parse_signal_path("/v1/traces"), SignalKind::Traces);
        assert_eq!(parse_signal_path("/v1/metrics"), SignalKind::Metrics);
        assert_eq!(parse_signal_path("/v1/logs"), SignalKind::Logs);
        // 尾斜杠是 URL 书写差异，不得把同一批客户端劈成两类计数。
        assert_eq!(parse_signal_path("/v1/traces/"), SignalKind::Traces);
    }

    #[test]
    fn an_unknown_path_is_not_silently_treated_as_traces() {
        // 计划 §Stage 8 只做 /v1/traces：把 /v1/trace（少个 s）读成 Traces 会让
        // 客户端以为自己接成功了，而本层实际什么信号都没判定。
        for path in ["/v1/trace", "/v1/traces/x", "/v1/", "/", "/health"] {
            assert_eq!(
                parse_signal_path(path),
                SignalKind::Unknown,
                "{path} 不该被当成 Trace"
            );
        }
        assert_eq!(SignalKind::Unknown.endpoint(), None);
    }

    #[test]
    fn only_traces_is_marked_delivered() {
        assert!(SignalKind::Traces.is_delivered());
        for kind in [SignalKind::Metrics, SignalKind::Logs, SignalKind::Unknown] {
            assert!(!kind.is_delivered(), "{kind} 本轮不交付");
        }
        assert_eq!(SignalKind::ALL.len(), 4);
    }

    #[test]
    fn unsupported_total_matches_the_p6_d94_formula() {
        let mut counts = SignalCounts::new();
        counts.record(SignalKind::Traces);
        counts.record(SignalKind::Metrics);
        counts.record(SignalKind::Metrics);
        counts.record(SignalKind::Logs);
        // D-94 口径：unsupported = metrics + logs，**不含** unknown（那是另一类披露）。
        assert_eq!(counts.unsupported_total(), 3);
        assert_eq!(counts.delivered_total(), 1);
        assert_eq!(counts.arrived_total(), 4);
        assert!(counts.any_unsupported());
    }

    #[test]
    fn unsupported_arrivals_are_never_silent() {
        // 反证形状：只要 unsupported_total > 0， disclosures() 必须非空且带上那两类的数。
        let mut counts = SignalCounts::new();
        counts.record(SignalKind::Logs);
        let text = counts.disclosures().join("\n");
        assert!(text.contains(ISSUE_SIGNAL_UNSUPPORTED), "{text}");
        assert!(text.contains("Logs"), "{text}");
        // 而全 Trace 的会话不该凭空多出「不支持」文案。
        let mut clean = SignalCounts::new();
        clean.record(SignalKind::Traces);
        assert!(
            clean.disclosures().is_empty(),
            "没有不支持的到达就不该有披露行"
        );
        assert!(!clean.any_unsupported());
    }

    #[test]
    fn unknown_arrivals_get_their_own_line_not_an_unsupported_count() {
        let mut counts = SignalCounts::new();
        counts.record(SignalKind::Unknown);
        assert_eq!(counts.unsupported_total(), 0);
        assert!(!counts.any_unsupported());
        let text = counts.disclosures().join("\n");
        assert!(text.contains("非 OTLP 端点"), "{text}");
    }
}
