//! 接收器配置（JPA-03-009 §14.1「Receiver 资源控制」十条 + §18.1 的 `receiver/receiver_config.rs`；
//! P7 计划 §Stage 8 第 3 条）。
//!
//! # 本节把「十条必配」逐个落到一个可判的所有者上
//!
//! §14.1 列了十条上限。计划 §Stage 8 第 1 条同时把本 crate 限成「**只做 OTLP/HTTP
//! 接收**……请求体原样落 `raw_artifact`……**collector 不解码**」。这两条原文叠在一起
//! 的直接后果是：**十条里有六条不属于本层**——最大解码深度、最大 Resource 数量、
//! 最大 Span 数量、最大 Attributes 数量、最大单个 Attribute 大小、最大批量数据点
//! 数量全部是解码期才能量的量，住在 `jpa-parser-otel`（其护栏是 D-93 的
//! `MAX_LEN = 16 MiB` / `MAX_DEPTH = 64`）。
//!
//! 本模块因此做两件事，缺一件就是假门禁：
//!
//! 1. **能落的全落**（[`ReceiverConfig`] 的字段 + [`LIMIT_TABLE`] 的 10 行所有者标注），
//!    并且接收侧的体积上限**不得超过**解析侧上限——否则「收得下、解不开」会以一种
//!    最难查的方式出现（客户端拿到 200，数据永久失踪）；
//! 2. **落不了的显式记账**（[`ReceiverConfig::deferred_limits`]）：不静默地把六条
//!    看不见的上限当成「已实现」，也不在配置结构里摆六个永远用不到的字段冒充接线。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use jpa_kernel::{ErrorKind, JpaError};

/// 最大请求体默认值（§14.1 第 1 条）。
///
/// 取 5 MiB 而不是解析侧的 16 MiB：接收侧要留出「同一会话多批 + 落盘临时副本」的
/// 余量，按上限贴边配置等于把背压留给运气。
pub const DEFAULT_MAX_BODY_BYTES: u64 = 5 * 1024 * 1024;
/// 解析侧（`parser-otel`，D-93 的 `MAX_LEN`）的硬上限：接收侧任何配置不得超过它。
pub const PARSER_CEILING_BYTES: u64 = 16 * 1024 * 1024;
/// 请求头上限（§14.1 未列，但 HTTP 行解析没有上限就是无界读；越限回 431）。
pub const DEFAULT_MAX_HEADER_BYTES: usize = 64 * 1024;
/// 最大并发请求数默认值（§14.1 第 2 条）。
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 8;
/// 并发上限的硬顶：每连接一个 OS 线程，不设顶就等于把 §14.1 第 2 条作废。
pub const MAX_CONCURRENT_CEILING: usize = 64;
/// 有界队列容量默认值（§14.1 第 9 条；计划 §Stage 8 原文「有界 `sync_channel`」）。
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;
/// 最大接收速率默认值（§14.1 第 10 条，次/秒）。
pub const DEFAULT_MAX_REQUESTS_PER_SECOND: u64 = 200;
/// 读/写套接字超时默认值：没有它，一个「连上就沉默」的客户端会永久占住并发额度。
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// 背压时的 `Retry-After` 建议值（§14.2「Retryable Error」+ 避免请求风暴）。
pub const DEFAULT_RETRY_AFTER_SECONDS: u64 = 1;

/// 某条上限的归属层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitOwner {
    /// 本 crate 的接收侧执行
    Receiver,
    /// `jpa-parser-otel` 解码侧执行（本 crate 只披露不落码）
    ParserOtel,
}

/// §14.1 十条资源控制的全表（顺序即规范 JPA-03-009 §14.1 的列出顺序，行内给归属）。
///
/// 用例 `every_control_of_section_14_1_has_an_owner_and_a_field` 钉住「十条一条不少、
/// 四条落在本层字段上、六条点名交 parser-otel」，把这张表变成可判的而不是文档姿态。
pub const LIMIT_TABLE: [(&str, LimitOwner); 10] = [
    ("最大请求体大小", LimitOwner::Receiver),
    ("最大并发请求数", LimitOwner::Receiver),
    ("最大解码深度", LimitOwner::ParserOtel),
    ("最大 Resource 数量", LimitOwner::ParserOtel),
    ("最大 Span 数量", LimitOwner::ParserOtel),
    ("最大 Attributes 数量", LimitOwner::ParserOtel),
    ("最大单个 Attribute 大小", LimitOwner::ParserOtel),
    // 「数据点数量」只有解开 protobuf 才数得出；本层的 `max_batches_per_session`
    // 是它的**接收侧近似**（按批不按点），故归解析层而在 `extra_guards()` 里披露近似。
    ("最大批量数据点数量", LimitOwner::ParserOtel),
    ("最大队列长度", LimitOwner::Receiver),
    ("最大接收速率", LimitOwner::Receiver),
];

/// 接收器配置。
///
/// 六条落在本层的上限全部在这里，且 [`ReceiverConfig::validate`] 是唯一的裁判：
/// 绑定面、体积面、并发面、队列面、速率面各自独立判，理由是**拒绝必须可归因**
/// （§14.2 的「部分拒绝」要求能说清是哪一条顶到了）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverConfig {
    /// 监听地址（计划 §Stage 8 第 3 条：只允许回环；端口 0 = 由内核分配后回读）
    pub listen: SocketAddr,
    /// §14.1 第 1 条：单请求体上限，超限 413 且**先拒后读**
    pub max_body_bytes: u64,
    /// 请求头上限（超限 431）
    pub max_header_bytes: usize,
    /// §14.1 第 2 条：同时在处理的连接数上限
    pub max_concurrent_requests: usize,
    /// §14.1 第 9 条：`sync_channel` 容量（满则 503 背压）
    pub queue_capacity: usize,
    /// §14.1 第 10 条：令牌桶速率（次/秒），超限 429
    pub max_requests_per_second: u64,
    /// §14.1 第 8 条的接收侧可见部分：单请求内**批数**上限（一批 = 一个 HTTP 请求体，
    /// 批内条数只有解码期才知道，故本层只能管「一次会话收多少批」）
    pub max_batches_per_session: usize,
    /// 套接字读写超时
    pub io_timeout: Duration,
    /// 原始载荷落盘目录（交 `raw_artifact` 的宿主路径）
    pub artifact_dir: PathBuf,
    /// Receiver 版本（§4.4「必须记录 Receiver 版本」）
    pub receiver_version: String,
}

impl ReceiverConfig {
    /// 计划 §Stage 8 第 3 条的推荐构造：回环 + 端口 0（实际端口由 [`Self::listen`] 的
    /// 绑定结果回读，见 `receiver::OtelHttpReceiver::start`）。
    #[must_use]
    pub fn loopback(port: u16) -> Self {
        Self {
            listen: SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), port),
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            max_header_bytes: DEFAULT_MAX_HEADER_BYTES,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            max_requests_per_second: DEFAULT_MAX_REQUESTS_PER_SECOND,
            max_batches_per_session: 4_096,
            io_timeout: DEFAULT_IO_TIMEOUT,
            artifact_dir: PathBuf::from("otel-receiver"),
            receiver_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// 监听面是否只覆盖回环（IPv4 `127.0.0.0/8` 与 IPv6 `::1`）。
    #[must_use]
    pub fn binds_loopback_only(&self) -> bool {
        self.listen.ip().is_loopback()
    }

    /// 校验配置；不合法时给**带数字**的拒绝理由（§14.2「拒绝要可归因」）。
    pub fn validate(&self) -> Result<(), JpaError> {
        let fail = |summary: String| {
            JpaError::invalid_input(summary)
                .with_module("jpa-collector-otel::config")
                .with_operation("validate")
        };
        if !self.binds_loopback_only() {
            return Err(fail(format!(
                "只允许监听回环地址（JPA-05-001 §12 之外的网络暴露面按未交付披露），收到 {}",
                self.listen
            )));
        }
        if self.max_body_bytes == 0 {
            return Err(fail("最大请求体为 0：那等于任何导出都收不下".to_owned()));
        }
        if self.max_body_bytes > PARSER_CEILING_BYTES {
            return Err(fail(format!(
                "最大请求体 {} 超过解析侧上限 {PARSER_CEILING_BYTES}：接收会成功而解码必然失败，\
                 数据以 200 的姿态失踪",
                self.max_body_bytes
            )));
        }
        if self.max_header_bytes == 0 {
            return Err(fail("请求头上限为 0：行解析没有可推进的窗口".to_owned()));
        }
        if self.max_concurrent_requests == 0
            || self.max_concurrent_requests > MAX_CONCURRENT_CEILING
        {
            return Err(fail(format!(
                "最大并发请求数 {} 不在 1..={MAX_CONCURRENT_CEILING}（每连接一个 OS 线程，\
                 不设顶等于把 §14.1 第 2 条作废）",
                self.max_concurrent_requests
            )));
        }
        if self.queue_capacity == 0 {
            return Err(fail(
                "队列容量为 0：有界队列退化成「全部丢弃」，那不是背压而是黑洞".to_owned(),
            ));
        }
        if self.max_requests_per_second == 0 {
            return Err(fail(
                "接收速率为 0：与队列容量 0 同形，所有请求都会被计成丢弃".to_owned(),
            ));
        }
        if self.max_batches_per_session == 0 {
            return Err(fail("单会话批数上限为 0：本会话一批都收不下".to_owned()));
        }
        if self.io_timeout.is_zero() {
            return Err(fail(
                "套接字超时为 0：沉默的客户端会永久占住并发额度（§14.1 第 2 条被绕开）".to_owned(),
            ));
        }
        if self.artifact_dir.as_os_str().is_empty() {
            return Err(fail("产物目录为空：无法确定原始载荷的落点".to_owned()));
        }
        if self.receiver_version.trim().is_empty() {
            return Err(fail(
                "Receiver 版本为空：§4.4 要求「必须记录 Receiver 版本」，缺位即无法追溯兼容性告警"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// 交给解析层的六条上限（点名列举，供状态、审计与报告直接引用）。
    #[must_use]
    pub fn deferred_limits() -> Vec<&'static str> {
        LIMIT_TABLE
            .iter()
            .filter(|(_, owner)| *owner == LimitOwner::ParserOtel)
            .map(|(name, _)| *name)
            .collect()
    }

    /// §14.1 中落在本层的四条（行序与 [`LIMIT_TABLE`] 一致）。
    #[must_use]
    pub fn owned_controls(&self) -> Vec<String> {
        vec![
            format!("max_body_bytes={}", self.max_body_bytes),
            format!("max_concurrent_requests={}", self.max_concurrent_requests),
            format!("queue_capacity={}", self.queue_capacity),
            format!("max_requests_per_second={}", self.max_requests_per_second),
        ]
    }

    /// 本层自加、**不在 §14.1 十条之内**的两条护栏。
    ///
    /// 把它们与上一处分开的理由：混在一起会让报告读者以为 §14.1 要求了请求头上限，
    /// 而实际要求只到「最大请求体大小」；反过来，把 `max_header_bytes` 说成
    /// 「§14.1 第 1 条的一部分」就是把自加的护栏藏进规范条目里。
    #[must_use]
    pub fn extra_guards(&self) -> Vec<String> {
        vec![
            format!("max_header_bytes={}", self.max_header_bytes),
            format!("max_batches_per_session={}", self.max_batches_per_session),
        ]
    }

    /// 本层实际生效的全部上限（四条 §14.1 所求 + 两条自加护栏）。
    #[must_use]
    pub fn effective_limits(&self) -> Vec<String> {
        let mut out = self.owned_controls();
        out.extend(self.extra_guards());
        out
    }

    /// 配置面的强制披露四行：十条上限的归属 + 本层自加的两条护栏 + 未交付的 gRPC/TLS。
    ///
    /// 计划 §Stage 8 第 2 条要求「TLS 不做……按未交付披露」，因此这三行不是可选文案：
    /// [`crate::receiver`] 的状态里出现不了它们，就等于报告里出现不了它们。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = vec![format!(
            "§14.1 十条上限中本层落地 {} 条，交 `parser-otel` 的 {} 条：{}",
            LIMIT_TABLE
                .iter()
                .filter(|(_, owner)| *owner == LimitOwner::Receiver)
                .count(),
            Self::deferred_limits().len(),
            Self::deferred_limits().join("、")
        )];
        out.push(format!(
            "本层自加、不在 §14.1 十条之内的护栏：{}",
            self.extra_guards().join("、")
        ));
        out.push(
            "gRPC receiver 未交付（需 HTTP/2 + protobuf 代码生成，与口径 O4 冲突）".to_owned(),
        );
        out.push(
            "TLS 未交付：只监听回环不等于已具备生产可用的传输安全（JPA-05-001 §12）".to_owned(),
        );
        out
    }

    /// 绑定失败时统一构造的 `UNAVAILABLE` 错误（计划 §Stage 8 第 3 条「不静默」）。
    ///
    /// `UNAVAILABLE` 是 `kernel::QualityState` 的规范标签，不是新的错误码体系：
    /// 因此错误里同时带 `ErrorKind`（决定 CLI 退出码）与 `quality=UNAVAILABLE` 诊断项
    /// （决定报告口径），两者缺一都会出现「退出码像权限问题而报告显示不可得」。
    #[must_use]
    pub fn unavailable_error(reason: String, io_kind: Option<std::io::ErrorKind>) -> JpaError {
        let kind = match io_kind {
            Some(std::io::ErrorKind::PermissionDenied) => ErrorKind::PermissionDenied,
            Some(std::io::ErrorKind::AddrInUse) | Some(std::io::ErrorKind::AddrNotAvailable) => {
                ErrorKind::InvalidInput
            }
            _ => ErrorKind::InternalFailure,
        };
        JpaError::with_kind(kind, format!("UNAVAILABLE：监听 {reason}"))
            .with_module("jpa-collector-otel::config")
            .with_operation("bind")
    }
}

impl Default for ReceiverConfig {
    fn default() -> Self {
        // 端口 0 是计划要求的默认，不是「随便挑一个」。
        Self::loopback(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ReceiverConfig {
        ReceiverConfig::loopback(0)
    }

    #[test]
    fn the_planned_default_binds_loopback_on_port_zero() {
        let cfg = ReceiverConfig::default();
        assert_eq!(cfg.listen.port(), 0, "计划 §Stage 8：端口 0 起");
        assert!(cfg.binds_loopback_only());
        assert_eq!(
            cfg.listen.ip(),
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            "默认必须是 127.0.0.1而不是 0.0.0.0"
        );
        cfg.validate().expect("默认配置必须合法");
    }

    #[test]
    fn every_control_of_section_14_1_has_an_owner_and_a_field() {
        // 十条不少 + 四条落本层字段 + 六条点名交解析层。
        assert_eq!(LIMIT_TABLE.len(), 10);
        let owned = LIMIT_TABLE
            .iter()
            .filter(|(_, owner)| *owner == LimitOwner::Receiver)
            .count();
        assert_eq!(
            owned, 4,
            "§14.1 里接收层能当场量的只有四条（体积/并发/队列/速率）"
        );
        assert_eq!(config().owned_controls().len(), owned);
        assert_eq!(ReceiverConfig::deferred_limits().len(), 10 - owned);
        // `effective_limits()` 是「四条所求 + 两条自加」，与 LIMIT_TABLE 的计数不同源。
        assert_eq!(
            config().effective_limits().len(),
            owned + config().extra_guards().len()
        );
    }

    #[test]
    fn the_extra_guards_are_named_as_what_they_are() {
        // 自加护栏不得混进 §14.1 的行里，也不得从披露里消失。
        let text = config().disclosures().join("\n");
        assert!(text.contains("不在 §14.1 十条之内"), "{text}");
        for guard in config().extra_guards() {
            assert!(text.contains(&guard), "自加护栏 {guard} 必须出现在披露里");
        }
        for owned in config().owned_controls() {
            let name = owned.split('=').next().unwrap_or_default();
            assert!(
                ReceiverConfig::deferred_limits()
                    .iter()
                    .all(|item| !item.contains(name)),
                "落本层的 {name} 不得同时被说成交解析层"
            );
        }
    }

    #[test]
    fn deferred_limits_name_the_six_decode_time_controls() {
        let deferred = ReceiverConfig::deferred_limits();
        for expected in [
            "最大解码深度",
            "最大 Resource 数量",
            "最大 Span 数量",
            "最大单个 Attribute 大小",
            "最大 Attributes 数量",
            "最大批量数据点数量",
        ] {
            assert!(
                deferred.contains(&expected),
                "{expected} 必须被点名为交解析层"
            );
        }
    }

    #[test]
    fn a_non_loopback_bind_is_refused_with_the_address_in_the_reason() {
        for bad in ["0.0.0.0:4318", "10.0.0.1:4318", "192.168.1.5:4318"] {
            let mut cfg = config();
            cfg.listen = bad.parse().unwrap();
            let error = cfg.validate().expect_err(&format!("{bad} 必须被拒"));
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert!(
                error.summary().contains(bad),
                "拒绝理由必须带上被拒的地址：{error}"
            );
        }
    }

    #[test]
    fn loopback_v6_is_accepted_because_the_discriminator_is_loopback_not_v4() {
        // 计划写「只监听 127.0.0.1」。本实现判的是 `is_loopback()`，因此 ::1 也放行：
        // 收紧到「只有 127.0.0.1」会禁掉一个同样不回网的地址，放宽到「非链路本地」
        // 才会真的漏。取舍登记在入口文档（Stage 8 偏差节）。
        let mut cfg = config();
        cfg.listen = "[::1]:0".parse().unwrap();
        assert!(cfg.binds_loopback_only());
        cfg.validate().expect("::1 是回环");
    }

    #[test]
    fn body_limit_may_not_exceed_the_parser_ceiling() {
        let mut cfg = config();
        cfg.max_body_bytes = PARSER_CEILING_BYTES + 1;
        let error = cfg.validate().expect_err("超解析侧上限必须被拒");
        assert!(
            error.summary().contains(&PARSER_CEILING_BYTES.to_string()),
            "拒绝理由要给出上限数字：{error}"
        );
    }

    #[test]
    fn zero_valued_limits_are_refused_rather_than_silently_disabling_the_gate() {
        let mut cfg = config();
        cfg.queue_capacity = 0;
        assert!(cfg.validate().is_err());
        cfg = config();
        cfg.max_requests_per_second = 0;
        assert!(cfg.validate().is_err());
        cfg = config();
        cfg.max_concurrent_requests = 0;
        assert!(cfg.validate().is_err());
        cfg = config();
        cfg.max_concurrent_requests = MAX_CONCURRENT_CEILING + 1;
        assert!(cfg.validate().is_err());
        cfg = config();
        cfg.io_timeout = Duration::ZERO;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn an_empty_receiver_version_is_refused_because_section_4_4_requires_it() {
        // §4.4「必须记录 Receiver 版本」：留空等于兼容性告警无法归因到某个接收器版本。
        let mut cfg = config();
        cfg.receiver_version = " ".to_owned();
        let error = cfg.validate().expect_err("版本留空必须被拒");
        assert!(error.summary().contains("§4.4"), "{error}");
    }

    #[test]
    fn disclosures_name_grpc_tls_and_the_deferred_four_without_being_asked() {
        let text = config().disclosures().join("\n");
        assert!(text.contains("gRPC"), "{text}");
        assert!(text.contains("TLS"), "{text}");
        assert!(text.contains("最大解码深度"), "{text}");
    }

    #[test]
    fn bind_failure_carries_the_unavailable_label_and_a_kind_that_maps_to_an_exit_code() {
        let in_use = ReceiverConfig::unavailable_error(
            "Address already in use (os error 48)".to_owned(),
            Some(std::io::ErrorKind::AddrInUse),
        );
        assert!(in_use.summary().starts_with("UNAVAILABLE"), "{in_use}");
        assert_eq!(in_use.kind(), ErrorKind::InvalidInput);
        // 退出码必须由 kind 派生而不是写死：CLI 靠它区分「端口被占」与「没权限」。
        assert_ne!(
            in_use.exit_code(),
            ReceiverConfig::unavailable_error(
                "x".to_owned(),
                Some(std::io::ErrorKind::PermissionDenied)
            )
            .exit_code()
        );
    }
}
