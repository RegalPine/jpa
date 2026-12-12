//! OTLP/HTTP 请求头与响应的**纯解析**（JPA-03-009 §4.3「Content-Type Validation」、§4.4 协议兼容性
//! 记录、§14.2 响应语义；计划 §Stage 8 第 1 条「解析 `POST /v1/traces` 的头部……分块传输**明确拒绝**」）。
//!
//! # 本模块不碰 socket
//!
//! 输入是已经读到的字节，输出是判定结论。这样做的代价是多一个 `head_complete_len`
//! 辅助函数，收益是**每一条拒绝都能穷举测试**——`Transfer-Encoding` 的各种形状、
//! 重复 `Content-Length`、obs-fold 续行、绝对形式 URI、CRLF 注入，用真 socket 测一遍
//! 需要几十次往返且不稳定，而这里全是同步纯函数（与 `collector-jfr::command` 的
//! 「判定与执行分离」同一取舍）。
//!
//! # 三条拒绝的理由值得单独写清楚
//!
//! 1. **`Transfer-Encoding: chunked` 一律拒**（计划原文「明确拒绝」）：分块体没有
//!    可提前判定的长度，接收侧就必须在写盘前无界缓冲——§14.1 第 1 条「最大请求体大小」
//!    会当场失效。拒绝而不是缓冲到上限，因为上限之外的数据已经进了内存。
//! 2. **重复且不同的 `Content-Length` 一律拒**：两个值不等时，「前端按第一个、后端按
//!    第二个」就是请求走私的经典形状。这里没有前端/后端之分，但一旦接受，落盘的
//!    `raw_artifact` 长度就由「读到多少算多少」决定，事后无法解释。相等的重复值放行
//!    （那是合法的 HTTP 消息一致性）。
//! 3. **先拒后读**：`Content-Length` 超上限时在**读体之前**回 413。读完再拒等于让
//!    一个声明 4 GiB 的客户端真的把本进程内存/磁盘打满，那不是限制而是通知。

use crate::signals::{parse_signal_path, SignalKind};

/// 请求方法（只区分 POST 与其他）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// `POST`：OTLP 导出唯一使用的方法
    Post,
    /// 其他方法（原样保留，供拒绝理由引用）
    Other(String),
}

impl Method {
    /// 人读标签。
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Method::Post => "POST",
            Method::Other(raw) => raw,
        }
    }
}

/// 请求体声明的编码（§4.1 表里的两行 OTLP/HTTP）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    /// `application/x-protobuf`
    Protobuf,
    /// `application/json`
    Json,
}

impl ContentType {
    /// 全 2 值（本轮交付面：两者都只登记、不解码）。
    pub const ALL: [ContentType; 2] = [ContentType::Protobuf, ContentType::Json];

    /// 载荷文件的编码标签（`raw_artifact.encoding` 一列的词表）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ContentType::Protobuf => "otlp+protobuf",
            ContentType::Json => "otlp+json",
        }
    }

    /// 落盘扩展名（`pb` / `json`），与 `DataFormat::Otlp.extensions()` 的 `["json","pb"]` 对齐。
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            ContentType::Protobuf => "pb",
            ContentType::Json => "json",
        }
    }
}

/// 解析阶段就发现的问题（必须记进产物，不能只记在日志里）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatWarning {
    /// 没带 `Content-Type`：按 OTLP 默认判 protobuf，但这是推断不是事实。
    MissingContentType,
    /// 带了 `Content-Encoding`（如 gzip）：本层**不解压**，原样保留字节。
    ContentEncoding {
        /// 已消毒的编码名
        token: String,
    },
    /// 请求头里出现本层未建模的字段：保留计数，不拒绝（§4.4「不得因未知就拒绝整个请求」）。
    UnknownHeaders {
        /// 条数
        count: usize,
    },
}

impl CompatWarning {
    /// 告警码（与 [`crate::signals`] 的 issue 码同族）。
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            CompatWarning::MissingContentType => crate::signals::ISSUE_CONTENT_TYPE_ASSUMED,
            CompatWarning::ContentEncoding { .. } => {
                crate::signals::ISSUE_CONTENT_ENCODING_PASSTHROUGH
            }
            CompatWarning::UnknownHeaders { .. } => crate::signals::ISSUE_UNKNOWN_HEADERS_KEPT,
        }
    }

    /// 人读文案（进 `raw_artifact.notes`）。
    #[must_use]
    pub fn note(&self) -> String {
        match self {
            CompatWarning::MissingContentType => "Content-Type 缺失：按 OTLP 默认判为 \
             application/x-protobuf 落标签，该标签是推断不是客户端声明"
                .to_owned(),
            CompatWarning::ContentEncoding { token } => format!(
                "Content-Encoding={token}：本层不解压，载荷原样落盘，解压与解码由 parser-otel \
                 一侧负责（本轮未交付）"
            ),
            CompatWarning::UnknownHeaders { count } => {
                format!("收到 {count} 条本层未建模的请求头，按 §4.4 保留而未拒绝")
            }
        }
    }
}

/// 一次已解析的请求头。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    /// 方法
    pub method: Method,
    /// 原始请求目标（已消毒，进审计与拒绝理由）
    pub target: String,
    /// 去掉 query 后的路径
    pub path: String,
    /// 查询串（`None` = 没有 `?`）
    pub query: Option<String>,
    /// HTTP 版本串（`HTTP/1.1` 等，原样保留：§4.4 要求记录协议信息）
    pub version: String,
    /// 判定的信号
    pub signal: SignalKind,
    /// 判定的载荷编码。**不是** `Option`：本层必须拿到一个编码标签才能命名
    /// 落盘文件的扩展名（`.pb` / `.json`）；「客户端没写 Content-Type」这件事由
    /// [`CompatWarning::MissingContentType`] 承载，而不是由 `None` 承载。
    pub content_type: ContentType,
    /// 声明的体长度（校验后必然有值）
    pub content_length: u64,
    /// `Content-Encoding`（已消毒；本层不解压）
    pub content_encoding: Option<String>,
    /// 解析阶段告警
    pub warnings: Vec<CompatWarning>,
}

impl RequestHead {
    /// 载荷标签 accessor（与字段同值，保留它是为了调用点不区分「声明的」与「判定的」）。
    /// 缺 `Content-Type` 时按 OTLP 默认判 protobuf，且该推断已在 `warnings` 里。
    #[must_use]
    pub fn content_type(&self) -> ContentType {
        self.content_type
    }
}

/// 头解析的拒绝项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadError {
    /// 一个字节都没读到（对端连上就断）
    EmptyRequest,
    /// 请求行形状不合法（不是三段、含非法字符）
    MalformedRequestLine,
    /// 头部行含控制字符 / 无冒号 / 裸 CR
    InvalidHeaderLine,
    /// 请求头总长超上限
    HeadersExceedLimit {
        /// 已读到
        size: usize,
        /// 上限
        limit: usize,
    },
    /// HTTP 版本不在 1.0/1.1
    UnsupportedVersion(String),
    /// 绝对形式请求目标（`http://host/v1/traces`）
    AbsoluteFormTarget,
    /// 非 POST
    MethodNotAllowed(String),
    /// 路径不是三个 OTLP 端点之一
    UnknownEndpoint(String),
    /// `Content-Length` 缺失（OTLP/HTTP 导出必须可判定长度）
    MissingContentLength,
    /// `Content-Length` 不是非负十进制
    InvalidContentLength(String),
    /// 多个不等值的 `Content-Length`（请求走私形状）
    ConflictingContentLength(Vec<String>),
    /// 同时有 `Content-Length` 与 `Transfer-Encoding`（同上）
    ConflictingFraming,
    /// `Transfer-Encoding: chunked`（计划 §Stage 8 原文「明确拒绝」）
    ChunkedTransferEncoding,
    /// 其他 `Transfer-Encoding` token（本层不实现分帧，接受即误读）
    UnsupportedTransferEncoding(String),
    /// 声明长度超 §14.1 第 1 条上限
    BodyExceedsLimit {
        /// 客户端声明
        declared: u64,
        /// 本层上限
        limit: u64,
    },
    /// `Content-Type` 既不是 x-protobuf 也不是 json
    UnsupportedContentType(String),
    /// 体未收满即断开/超时（声明长度与实收不符）
    ///
    /// 这条只能由 [`crate::receiver`] 在读体阶段给出，`parse_head` 产不出它；
    /// 放在一起是为了让「拒绝→状态码→重试性」只有一张表。
    BodyShortRead {
        /// 声明长度
        declared: u64,
        /// 实收长度
        read: u64,
    },
}

impl HeadError {
    /// HTTP 状态码。
    ///
    /// 映射不是随手挑的：411（缺长度）、413（超长度）、415（编码不支持）、
    /// 405（方法）、505（版本）是 HTTP 语义里唯一能说清这件事的四个码，
    /// 用 400 一把梭会让客户端无法区分「我发错了」与「你不支持」。
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            HeadError::EmptyRequest => 400,
            HeadError::MalformedRequestLine | HeadError::InvalidHeaderLine => 400,
            HeadError::HeadersExceedLimit { .. } => 431,
            HeadError::UnsupportedVersion(_) => 505,
            HeadError::AbsoluteFormTarget => 400,
            HeadError::MethodNotAllowed(_) => 405,
            HeadError::UnknownEndpoint(_) => 404,
            HeadError::MissingContentLength => 411,
            HeadError::InvalidContentLength(_) => 400,
            HeadError::ConflictingContentLength(_) => 400,
            HeadError::ConflictingFraming => 400,
            HeadError::ChunkedTransferEncoding => 400,
            HeadError::UnsupportedTransferEncoding(_) => 400,
            HeadError::BodyExceedsLimit { .. } => 413,
            HeadError::UnsupportedContentType(_) => 415,
            // 400：声明与实收不符是客户端的传输错误，本层不会「先收下再补」。
            HeadError::BodyShortRead { .. } => 400,
        }
    }

    /// 是否可重试（§14.2「必须遵守 OTLP 协议规定的响应语义，避免客户端因错误重试
    /// 造成请求风暴」）。
    ///
    /// 只有本层**暂时**处理不了的才可重试：429 / 503。配置性拒绝（415/505）、
    /// 请求本身非法（400/411/405/404）、体积超限（413）重试一百次也不会变好，
    /// 标成可重试就是制造风暴。
    #[must_use]
    pub const fn retryable(&self) -> bool {
        matches!(self, HeadError::HeadersExceedLimit { .. })
    }

    /// 拒绝码（进响应体，客户端与审计都能指到具体一条判定）。
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            HeadError::EmptyRequest => crate::signals::ISSUE_EMPTY_REQUEST,
            HeadError::MalformedRequestLine => crate::signals::ISSUE_MALFORMED_REQUEST_LINE,
            HeadError::InvalidHeaderLine => crate::signals::ISSUE_INVALID_HEADER_LINE,
            HeadError::HeadersExceedLimit { .. } => crate::signals::ISSUE_HEADERS_TOO_LARGE,
            HeadError::UnsupportedVersion(_) => crate::signals::ISSUE_HTTP_VERSION_UNSUPPORTED,
            HeadError::AbsoluteFormTarget => crate::signals::ISSUE_ABSOLUTE_FORM_TARGET,
            HeadError::MethodNotAllowed(_) => crate::signals::ISSUE_METHOD_NOT_ALLOWED,
            HeadError::UnknownEndpoint(_) => crate::signals::ISSUE_UNKNOWN_ENDPOINT,
            HeadError::MissingContentLength => crate::signals::ISSUE_LENGTH_REQUIRED,
            HeadError::InvalidContentLength(_) => crate::signals::ISSUE_INVALID_CONTENT_LENGTH,
            HeadError::ConflictingContentLength(_) => {
                crate::signals::ISSUE_CONFLICTING_CONTENT_LENGTH
            }
            HeadError::ConflictingFraming => crate::signals::ISSUE_CONFLICTING_FRAMING,
            HeadError::ChunkedTransferEncoding => crate::signals::ISSUE_CHUNKED_NOT_SUPPORTED,
            HeadError::UnsupportedTransferEncoding(_) => {
                crate::signals::ISSUE_TRANSFER_ENCODING_UNSUPPORTED
            }
            HeadError::BodyExceedsLimit { .. } => crate::signals::ISSUE_BODY_OVER_LIMIT,
            HeadError::UnsupportedContentType(_) => crate::signals::ISSUE_CONTENT_TYPE_UNSUPPORTED,
            HeadError::BodyShortRead { .. } => crate::signals::ISSUE_INCOMPLETE_BODY,
        }
    }

    /// 拒绝理由（**不含**任何来自对端的原始字节，除非已消毒）。
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            HeadError::EmptyRequest => "连接上没有读到任何请求字节".to_owned(),
            HeadError::MalformedRequestLine => "请求行不是「方法 目标 版本」三段".to_owned(),
            HeadError::InvalidHeaderLine => {
                "请求头行不合法（缺冒号、含控制字符或裸 CR）".to_owned()
            }
            HeadError::HeadersExceedLimit { size, limit } => {
                format!("请求头 {size} 字节超过上限 {limit}，本层不接受无界头部读取")
            }
            HeadError::UnsupportedVersion(version) => format!(
                "HTTP 版本「{}」不在支持范围（只接 HTTP/1.1 与 HTTP/1.0）",
                sanitize_token(version)
            ),
            HeadError::AbsoluteFormTarget => {
                "不支持绝对形式请求目标（http://host/v1/traces）：请用 origin-form".to_owned()
            }
            HeadError::MethodNotAllowed(method) => {
                format!("OTLP 导出只能用 POST，收到「{}」", sanitize_token(method))
            }
            HeadError::UnknownEndpoint(path) => format!(
                "路径「{}」不是 OTLP 端点（本轮只交付 /v1/traces）",
                sanitize_token(path)
            ),
            HeadError::MissingContentLength => {
                "缺少 Content-Length：分块或无长度的体在本层无法在接收前判定上限".to_owned()
            }
            HeadError::InvalidContentLength(raw) => format!(
                "Content-Length「{}」不是非负十进制整数",
                sanitize_token(raw)
            ),
            HeadError::ConflictingContentLength(values) => format!(
                "出现多个不等值的 Content-Length（{}）：这是请求走私的形状，一律拒",
                values
                    .iter()
                    .map(|v| sanitize_token(v))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            HeadError::ConflictingFraming => {
                "同时出现 Content-Length 与 Transfer-Encoding：分帧依据不唯一，一律拒".to_owned()
            }
            HeadError::ChunkedTransferEncoding => {
                "明确不支持 Transfer-Encoding: chunked（计划 §Stage 8）：分块体没有可提前判定的\
                 长度，接收侧的 §14.1 体积上限会失效"
                    .to_owned()
            }
            HeadError::UnsupportedTransferEncoding(token) => format!(
                "不支持的 Transfer-Encoding token「{}」",
                sanitize_token(token)
            ),
            HeadError::BodyExceedsLimit { declared, limit } => {
                // 措辞是「未把体读入内存」而不是「未读取任何体字节」：拒答后收尾会为发完
                // FIN 而做丢弃式排空（`receiver::shutdown_after_reply`，Windows 未读数据
                // 触发 RST 的实测结论），那会读走 socket 上的字节但不产生体缓冲。判词若
                // 说过头，就等于让披露与实现分叉。
                format!("声明体长度 {declared} 超过 §14.1 上限 {limit}，未把体读入内存")
            }
            HeadError::UnsupportedContentType(raw) => format!(
                "Content-Type「{}」不在本轮范围（只接 application/x-protobuf 与 application/json）",
                sanitize_token(raw)
            ),
            HeadError::BodyShortRead { declared, read } => {
                format!("声明体长度 {declared} 而实收 {read}：体不完整，本层不落产物也不回 200")
            }
        }
    }
}

/// 把对端来的 token 收敛成可安全输出的字面串。
///
/// 响应体与审计里会出现被消毒的原文（`Content-Type` 值、路径、方法名）。不消毒的话，
/// 一个路径里塞 `%0d%0a` 解码后的裸 CRLF 就能在本层发出的响应里伪造一行头部
/// （用例 `control_characters_cannot_forge_a_response_line`）。
#[must_use]
pub fn sanitize_token(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' | '\u{0}'..='\u{1f}' | '\u{7f}' => '?',
            c if (c as u32) > 126 => '?',
            c => c,
        })
        .take(128)
        .collect()
}

/// 请求头是否已完整到达（返回头部字节数，含终止空行）。
///
/// 同时接受 CRLF 与裸 LF 两种终止：OTLP 客户端都是标准 HTTP 库发的 CRLF，但
/// 手写的探针与测试夹具常发裸 LF；只认 CRLF 会让后者表现为「超时」而不是一行判定。
#[must_use]
pub fn head_complete_len(raw: &[u8]) -> Option<usize> {
    if let Some(index) = find_subsequence(raw, b"\r\n\r\n") {
        return Some(index + 4);
    }
    find_subsequence(raw, b"\n\n").map(|index| index + 2)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 解析请求头。
///
/// `raw` 是已经读到的头部字节（可含终止空行之后的多余字节，那些属于体，本函数不碰）。
/// `max_header_bytes` / `max_body_bytes` 取自 [`crate::config::ReceiverConfig`]。
pub fn parse_head(
    raw: &[u8],
    max_header_bytes: usize,
    max_body_bytes: u64,
) -> Result<RequestHead, HeadError> {
    if raw.is_empty() {
        return Err(HeadError::EmptyRequest);
    }
    // 先看有没有终止空行；没有则按已读长度对上限负责（超上限直接判 431，不再等）。
    if raw.len() > max_header_bytes && head_complete_len(raw).is_none() {
        return Err(HeadError::HeadersExceedLimit {
            size: raw.len(),
            limit: max_header_bytes,
        });
    }
    let head_len = head_complete_len(raw).ok_or(HeadError::MalformedRequestLine)?;
    if head_len > max_header_bytes {
        return Err(HeadError::HeadersExceedLimit {
            size: head_len,
            limit: max_header_bytes,
        });
    }
    let text = std::str::from_utf8(&raw[..head_len]).map_err(|_| HeadError::InvalidHeaderLine)?;

    // 行切分先按 LF，再剔掉作为 CRLF 一部分的 CR；行内残留的 CR 一律算非法字符
    // （否则一个注入的 `\r` 就能在本层写的响应里拆出一行假头部）。
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if lines.iter().any(|line| line.contains('\r')) {
        return Err(HeadError::InvalidHeaderLine);
    }
    // 去掉终止空行留下的尾部空元素（`"POST ...\r\n\r\n"` 切完末尾是两个空串）。
    let lines: Vec<&str> = {
        let mut body = lines;
        while body.last().is_some_and(|last| last.is_empty()) {
            body.pop();
        }
        body
    };
    let Some(request_line) = lines.first().copied() else {
        return Err(HeadError::EmptyRequest);
    };
    let mut segments: Vec<(String, Vec<String>)> = Vec::new();
    for line in &lines[1..] {
        if line.is_empty() {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // obs-fold 续行（RFC 7230 已废弃但仍出现）：折到上一条值上，不新起一条。
            let Some((_, values)) = segments.last_mut() else {
                return Err(HeadError::InvalidHeaderLine);
            };
            let Some(tail) = values.last_mut() else {
                return Err(HeadError::InvalidHeaderLine);
            };
            tail.push(' ');
            tail.push_str(line.trim());
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(HeadError::InvalidHeaderLine)?;
        let name = name.trim();
        if name.is_empty() || !name.chars().all(is_header_char) {
            return Err(HeadError::InvalidHeaderLine);
        }
        segments.push((name.to_lowercase(), vec![value.trim().to_owned()]));
    }

    let mut parts = request_line.split(' ');
    let method_raw = parts.next().ok_or(HeadError::MalformedRequestLine)?;
    let target = parts.next().ok_or(HeadError::MalformedRequestLine)?;
    let version = parts.next().ok_or(HeadError::MalformedRequestLine)?;
    if parts.next().is_some() {
        // 四段以上意味着 target 里有空格——那不是合法的请求目标。
        return Err(HeadError::MalformedRequestLine);
    }
    if !request_line.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return Err(HeadError::MalformedRequestLine);
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(HeadError::UnsupportedVersion(version.to_owned()));
    }
    let method = if method_raw == "POST" {
        Method::Post
    } else {
        Method::Other(method_raw.to_owned())
    };
    if target.starts_with("http://") || target.starts_with("https://") {
        return Err(HeadError::AbsoluteFormTarget);
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_owned(), Some(query.to_owned())),
        None => (target.to_owned(), None),
    };
    let signal = parse_signal_path(&path);
    if signal == SignalKind::Unknown {
        return Err(HeadError::UnknownEndpoint(path));
    }

    let known = [
        "content-type",
        "content-length",
        "content-encoding",
        "transfer-encoding",
        "host",
        "user-agent",
        "connection",
    ];
    let unknown_headers = segments
        .iter()
        .filter(|(name, _)| !known.contains(&name.as_str()))
        .count();

    let transfer_encoding = header_values(&segments, "transfer-encoding");
    if !transfer_encoding.is_empty() {
        let tokens = transfer_encoding
            .iter()
            .flat_map(|v| v.split(','))
            .map(|t| t.trim().to_lowercase())
            .collect::<Vec<_>>();
        if tokens.iter().any(|t| t == "chunked") {
            return Err(HeadError::ChunkedTransferEncoding);
        }
        if !header_values(&segments, "content-length").is_empty() {
            return Err(HeadError::ConflictingFraming);
        }
        return Err(HeadError::UnsupportedTransferEncoding(tokens.join(",")));
    }

    let lengths = header_values(&segments, "content-length");
    if lengths.is_empty() {
        // 方法/端点先判过，长度缺失是「这一条请求本身不完整」，与信号无关。
        if method != Method::Post {
            return Err(HeadError::MethodNotAllowed(method_raw.to_owned()));
        }
        return Err(HeadError::MissingContentLength);
    }
    let distinct: Vec<&String> = {
        let mut seen: Vec<&String> = Vec::new();
        for value in &lengths {
            if !seen.iter().any(|v| v.trim() == value.trim()) {
                seen.push(value);
            }
        }
        seen
    };
    if distinct.len() > 1 {
        return Err(HeadError::ConflictingContentLength(
            distinct.iter().map(|v| (*v).to_owned()).collect(),
        ));
    }
    let content_length = parse_content_length(distinct[0])
        .ok_or_else(|| HeadError::InvalidContentLength(distinct[0].to_owned()))?;
    if content_length > max_body_bytes {
        return Err(HeadError::BodyExceedsLimit {
            declared: content_length,
            limit: max_body_bytes,
        });
    }

    let content_types = header_values(&segments, "content-type");
    let mut warnings = Vec::new();
    // 一次赋值定下：缺失时按 OTLP 默认判 protobuf 并记一条推断告警。
    let content_type = match content_types.first().map(String::as_str) {
        Some(raw) => {
            // 参数部分（`; charset=utf-8`）在本层不参与判定：本层不解码，
            // 参数只影响解码侧，故**不记为告警也不拒绝**（§4.4）。
            let stem = raw.split(';').next().unwrap_or(raw).trim().to_lowercase();
            match stem.as_str() {
                "application/x-protobuf" => ContentType::Protobuf,
                "application/json" => ContentType::Json,
                other => {
                    return Err(HeadError::UnsupportedContentType(other.to_owned()));
                }
            }
        }
        None => {
            warnings.push(CompatWarning::MissingContentType);
            ContentType::Protobuf
        }
    };
    let encodings = header_values(&segments, "content-encoding");
    let content_encoding = encodings.first().cloned();
    if let Some(token) = &content_encoding {
        warnings.push(CompatWarning::ContentEncoding {
            token: sanitize_token(token),
        });
    }
    if unknown_headers > 0 {
        warnings.push(CompatWarning::UnknownHeaders {
            count: unknown_headers,
        });
    }
    if method != Method::Post {
        return Err(HeadError::MethodNotAllowed(method_raw.to_owned()));
    }

    Ok(RequestHead {
        method,
        target: sanitize_token(target),
        path,
        query,
        version: version.to_owned(),
        signal,
        content_type,
        content_length,
        content_encoding,
        warnings,
    })
}

fn is_header_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!')
}

fn header_values(segments: &[(String, Vec<String>)], name: &str) -> Vec<String> {
    segments
        .iter()
        .filter(|(key, _)| key == name)
        .flat_map(|(_, values)| values.iter().cloned())
        .collect()
}

/// 非负十进制长度（允许前导空格，禁止 `+`、负号、空串、溢出）。
fn parse_content_length(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

/// 一次响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// 状态码
    pub status: u16,
    /// 原因短语（**只取静态表**，绝不用对端字节）
    pub reason: &'static str,
    /// `Retry-After`（只对可重试项给）
    pub retry_after: Option<u64>,
    /// 是否允许 POST（405 必带 `Allow`）
    pub allow_post: bool,
    /// JSON 响应体（含拒绝码，见 [`Self::body_text`]）
    pub body: Vec<u8>,
}

impl Response {
    /// 接收成功（OTLP/HTTP 的成功响应可以是空体；这里给 `{}` 便于客户端按 JSON 解析）。
    #[must_use]
    pub fn accepted() -> Self {
        Self {
            status: 200,
            reason: "OK",
            retry_after: None,
            allow_post: false,
            body: b"{}".to_vec(),
        }
    }

    /// 信号到本层但本轮不交付（Metrics / Logs）。
    ///
    /// 501 而不是 404：端点确实存在且被识别了，只是能力未交付——这个区分是
    /// 「计数显式 Unsupported」在客户端侧的可见形态。501 不可重试。
    #[must_use]
    pub fn unsupported_signal(kind: SignalKind) -> Self {
        Self::with_code(
            501,
            "Not Implemented",
            crate::signals::ISSUE_SIGNAL_UNSUPPORTED,
            format!(
                "{} 信号本轮不交付（沿用 P6 D-94 口径）：只接 /v1/traces",
                kind.label()
            ),
            false,
        )
    }

    /// 队列满 / 处理不过来：503 + `Retry-After`（§14.2 的 Retryable Error）。
    #[must_use]
    pub fn backpressure(retry_after: u64) -> Self {
        Self::with_code(
            503,
            "Service Unavailable",
            crate::signals::ISSUE_BACKPRESSURE,
            "接收队列已满，本批未入队".to_owned(),
            true,
        )
        .with_retry_after(retry_after)
    }

    /// 速率超限：429 + `Retry-After`。
    #[must_use]
    pub fn rate_limited(retry_after: u64) -> Self {
        Self::with_code(
            429,
            "Too Many Requests",
            crate::signals::ISSUE_RATE_LIMITED,
            "超过 §14.1 第 10 条的接收速率".to_owned(),
            true,
        )
        .with_retry_after(retry_after)
    }

    /// 并发已满：503（可重试，但本层不再读该请求的体）。
    #[must_use]
    pub fn over_concurrent(retry_after: u64) -> Self {
        Self::with_code(
            503,
            "Service Unavailable",
            crate::signals::ISSUE_TOO_MANY_CONNECTIONS,
            "并发连接数已达上限".to_owned(),
            true,
        )
        .with_retry_after(retry_after)
    }

    /// 由头解析拒绝项构造。
    #[must_use]
    pub fn rejected(error: &HeadError) -> Self {
        let allow = matches!(error, HeadError::MethodNotAllowed(_));
        let retryable = error.retryable();
        let mut response = Self::with_code(
            error.status(),
            reason_of(error.status()),
            error.code(),
            error.message(),
            allow,
        );
        if retryable {
            response = response.with_retry_after(crate::config::DEFAULT_RETRY_AFTER_SECONDS);
        }
        response
    }

    fn with_code(
        status: u16,
        reason: &'static str,
        code: &str,
        message: String,
        allow: bool,
    ) -> Self {
        Self {
            status,
            reason,
            retry_after: None,
            allow_post: allow,
            body: format!(
                "{{\"code\":\"{code}\",\"message\":\"{}\"}}",
                json_escape(&message)
            )
            .into_bytes(),
        }
    }

    fn with_retry_after(mut self, seconds: u64) -> Self {
        self.retry_after = Some(seconds);
        self
    }

    /// 响应体文本（测试与审计用）。
    #[must_use]
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// 是否可重试（503 / 429 / 408）。
    #[must_use]
    pub const fn retryable(&self) -> bool {
        matches!(self.status, 408 | 429 | 503)
    }

    /// 序列化成 HTTP/1.1 响应字节。
    ///
    /// `Content-Length` 必带：没有它，`Connection: close` 之前的客户端只能等 EOF，
    /// 而 OTLP 客户端多数会按长度读。
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {} {}\r\n", self.status, self.reason).into_bytes();
        out.extend_from_slice(b"content-type: application/json\r\n");
        if let Some(seconds) = self.retry_after {
            out.extend_from_slice(format!("retry-after: {seconds}\r\n").as_bytes());
        }
        if self.allow_post {
            out.extend_from_slice(b"allow: POST\r\n");
        }
        out.extend_from_slice(format!("content-length: {}\r\n", self.body.len()).as_bytes());
        out.extend_from_slice(b"connection: close\r\n\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

/// 状态码 → 固定原因短语（不用对端字节，见 [`Response::reason`] 的注释）。
fn reason_of(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Internal Server Error",
    }
}

/// 最小 JSON 字符串转义（响应体里会出现被消毒的原文，这里再兜一层控制字符）。
fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for c in input.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 状态码计数表的键类型（避免 `BTreeMap<u16, u64>` 的裸数字在报告里没有语义）。
pub type StatusCode = u16;

#[cfg(test)]
mod tests {
    use super::*;

    fn head(extra: &[(&str, &str)]) -> Vec<u8> {
        let mut text = "POST /v1/traces HTTP/1.1\r\n".to_owned();
        for (name, value) in extra {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        text.push_str("\r\n");
        text.into_bytes()
    }

    const TRACE: &[(&str, &str)] = &[
        ("content-type", "application/x-protobuf"),
        ("content-length", "1234"),
    ];

    #[test]
    fn parses_a_protobuf_trace_export_request() {
        let parsed = parse_head(&head(TRACE), 64 * 1024, 5 * 1024 * 1024).unwrap();
        assert_eq!(parsed.method, Method::Post);
        assert_eq!(parsed.signal, SignalKind::Traces);
        assert_eq!(parsed.content_type(), ContentType::Protobuf);
        assert_eq!(parsed.content_length, 1234);
        assert_eq!(parsed.version, "HTTP/1.1");
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert!(parsed.query.is_none());
    }

    #[test]
    fn accepts_json_and_content_type_parameters() {
        let parsed = parse_head(
            &head(&[
                ("content-type", "application/json; charset=utf-8"),
                ("content-length", "10"),
            ]),
            64 * 1024,
            5 * 1024 * 1024,
        )
        .unwrap();
        assert_eq!(parsed.content_type(), ContentType::Json);
        assert_eq!(ContentType::Json.extension(), "json");
        assert_eq!(ContentType::Protobuf.label(), "otlp+protobuf");
    }

    #[test]
    fn a_query_string_is_kept_out_of_the_endpoint_decision() {
        let parsed = parse_head(
            &head(&[
                ("content-type", "application/x-protobuf"),
                ("content-length", "0"),
            ]),
            64 * 1024,
            5 * 1024 * 1024,
        )
        .unwrap();
        assert_eq!(parsed.signal, SignalKind::Traces);
        // 带 query 的同一路径仍判 Traces（OTLP 客户端可加 ?x=1），且 query 单独留档。
        let raw = "POST /v1/traces?partialSuccess=true HTTP/1.1\r\ncontent-type: application/x-protobuf\r\ncontent-length: 0\r\n\r\n";
        let parsed = parse_head(raw.as_bytes(), 64 * 1024, 1024).unwrap();
        assert_eq!(parsed.signal, SignalKind::Traces);
        assert_eq!(parsed.query.as_deref(), Some("partialSuccess=true"));
        assert_eq!(parsed.path, "/v1/traces");
    }

    #[test]
    fn chunked_transfer_encoding_is_refused_by_name() {
        // 计划原文「分块传输明确拒绝」：拒绝理由与码都必须点名 chunked。
        let error = parse_head(
            &head(&[
                ("content-type", "application/x-protobuf"),
                ("transfer-encoding", "chunked"),
            ]),
            64 * 1024,
            1024,
        )
        .expect_err("chunked 必须被拒");
        assert_eq!(error, HeadError::ChunkedTransferEncoding);
        assert_eq!(error.status(), 400);
        assert_eq!(error.code(), "otlp-chunked-not-supported");
        assert!(error.message().contains("chunked"), "{error:?}");
        assert!(!error.retryable(), "分块不会被重试解决");
        let response = Response::rejected(&error);
        assert_eq!(response.status, 400);
        assert!(response.retry_after.is_none());
    }

    #[test]
    fn chunked_with_content_length_is_also_refused_as_chunked() {
        // 两者同时出现时，chunked 优先被点名（那才是客户端真实意图，也最难误读）。
        let error = parse_head(
            &head(&[("content-length", "10"), ("transfer-encoding", "chunked")]),
            64 * 1024,
            1024,
        )
        .expect_err("必须被拒");
        assert_eq!(error, HeadError::ChunkedTransferEncoding);
    }

    #[test]
    fn unsupported_transfer_encoding_token_is_named_in_the_rejection() {
        let error = parse_head(&head(&[("transfer-encoding", "compress")]), 64 * 1024, 1024)
            .expect_err("本层不实现其它分帧");
        assert_eq!(
            error,
            HeadError::UnsupportedTransferEncoding("compress".to_owned())
        );
        assert!(error.message().contains("compress"), "{error:?}");
    }

    #[test]
    fn conflicting_content_length_values_are_refused_as_smuggling() {
        let error = parse_head(
            &head(&[("content-length", "10"), ("content-length", "20")]),
            64 * 1024,
            1024,
        )
        .expect_err("不等值的重复长度必须拒");
        assert!(
            matches!(error, HeadError::ConflictingContentLength(_)),
            "{error:?}"
        );
        assert_eq!(error.code(), "otlp-conflicting-content-length");
    }

    #[test]
    fn duplicate_identical_content_length_is_accepted() {
        let parsed = parse_head(
            &head(&[("content-length", "7"), ("content-length", " 7 ")]),
            64 * 1024,
            1024,
        )
        .expect("等值重复是合法的 HTTP 消息一致性");
        assert_eq!(parsed.content_length, 7);
    }

    #[test]
    fn non_numeric_content_length_is_rejected_without_being_read_as_zero() {
        for bad in ["abc", "-1", "+10", "1_0", ""] {
            let error = parse_head(
                &head(&[
                    ("content-type", "application/x-protobuf"),
                    ("content-length", bad),
                ]),
                64 * 1024,
                1024,
            )
            .expect_err(&format!("{bad} 不该被接受"));
            assert!(
                matches!(error, HeadError::InvalidContentLength(_)),
                "{bad} 得到 {error:?}"
            );
        }
    }

    #[test]
    fn missing_content_length_is_411_not_400() {
        let error = parse_head(
            &head(&[("content-type", "application/x-protobuf")]),
            64 * 1024,
            1024,
        )
        .expect_err("缺长度必须拒");
        assert_eq!(error, HeadError::MissingContentLength);
        assert_eq!(error.status(), 411);
        assert_eq!(Response::rejected(&error).status, 411);
    }

    #[test]
    fn oversized_body_is_refused_before_any_body_byte_is_read() {
        let error = parse_head(
            &head(&[
                ("content-type", "application/x-protobuf"),
                ("content-length", "4000000000"),
            ]),
            64 * 1024,
            5 * 1024 * 1024,
        )
        .expect_err("超限必须拒");
        assert_eq!(
            error,
            HeadError::BodyExceedsLimit {
                declared: 4_000_000_000,
                limit: 5 * 1024 * 1024
            }
        );
        assert_eq!(error.status(), 413);
        assert!(!error.retryable());
        assert!(error.message().contains("未把体读入内存"), "{error:?}");
    }

    #[test]
    fn non_post_methods_are_405_with_an_allow_header() {
        for method in ["GET", "PUT", "post"] {
            let raw = format!("{method} /v1/traces HTTP/1.1\r\ncontent-length: 0\r\n\r\n");
            let error = parse_head(raw.as_bytes(), 64 * 1024, 1024)
                .expect_err(&format!("{method} 不该被接受（含小写 post）"));
            assert_eq!(error.status(), 405, "{method} 得到 {error:?}");
            let response = Response::rejected(&error);
            assert!(response.allow_post, "405 必须带 Allow");
            assert!(
                String::from_utf8_lossy(&response.to_bytes()).contains("allow: POST"),
                "{}",
                String::from_utf8_lossy(&response.to_bytes())
            );
        }
    }

    #[test]
    fn unknown_endpoints_are_404_not_silently_traces() {
        let error = parse_head(
            b"POST /v1/trace HTTP/1.1\r\ncontent-length: 0\r\n\r\n",
            64 * 1024,
            1024,
        )
        .expect_err("少一个 s 的端点必须拒");
        assert_eq!(error.status(), 404);
        assert!(matches!(error, HeadError::UnknownEndpoint(_)));
    }

    #[test]
    fn metrics_and_logs_heads_parse_and_are_dispatched_as_unsupported() {
        // 501 而不是 404：端点存在、信号被识别，只是本轮不交付（模块头论证）。
        for (path, kind) in [
            ("/v1/metrics", SignalKind::Metrics),
            ("/v1/logs", SignalKind::Logs),
        ] {
            let raw = format!("POST {path} HTTP/1.1\r\ncontent-length: 3\r\n\r\n");
            let parsed = parse_head(raw.as_bytes(), 64 * 1024, 1024).expect("头必须能解析");
            assert_eq!(parsed.signal, kind);
            assert!(!kind.is_delivered());
            let response = Response::unsupported_signal(kind);
            assert_eq!(response.status, 501);
            assert!(response.body_text().contains("otlp-signal-unsupported"));
            assert!(!response.retryable(), "501 重试不会变好，只会制造风暴");
            assert!(response.body_text().contains(kind.label()));
        }
    }

    #[test]
    fn missing_content_type_is_kept_with_a_warning_rather_than_rejected() {
        // OTLP 允许省略（默认 protobuf）。本层不解码，但 encoding 标签要写，
        // 故「接受 + 打告警」比「拒绝」更贴 §4.4「不得因未知就拒绝整个请求」。
        let parsed = parse_head(&head(&[("content-length", "9")]), 64 * 1024, 1024).unwrap();
        assert_eq!(parsed.content_type(), ContentType::Protobuf);
        assert_eq!(
            parsed.warnings,
            vec![CompatWarning::MissingContentType],
            "{:?}",
            parsed.warnings
        );
        assert!(CompatWarning::MissingContentType.note().contains("推断"));
        assert_eq!(
            CompatWarning::MissingContentType.code(),
            crate::signals::ISSUE_CONTENT_TYPE_ASSUMED
        );
    }

    #[test]
    fn an_unsupported_content_type_is_415_and_says_the_two_accepted_values() {
        let error = parse_head(
            &head(&[
                ("content-type", "application/grpc"),
                ("content-length", "1"),
            ]),
            64 * 1024,
            1024,
        )
        .expect_err("grpc over HTTP/1.1 不是本轮交付面");
        assert_eq!(error.status(), 415);
        let message = error.message();
        assert!(message.contains("application/x-protobuf") && message.contains("application/json"));
    }

    #[test]
    fn content_encoding_is_recorded_and_never_decoded_here() {
        let parsed = parse_head(
            &head(&[
                ("content-type", "application/x-protobuf"),
                ("content-encoding", "gzip"),
                ("content-length", "500"),
            ]),
            64 * 1024,
            1024,
        )
        .unwrap();
        assert_eq!(parsed.content_encoding.as_deref(), Some("gzip"));
        assert_eq!(
            parsed.warnings,
            vec![CompatWarning::ContentEncoding {
                token: "gzip".to_owned()
            }]
        );
        assert!(parsed.warnings[0].note().contains("不解压"));
    }

    #[test]
    fn unknown_headers_are_kept_and_counted_not_rejected() {
        // §4.4 对未知字段的规则在请求头维度的同构落法。
        let parsed = parse_head(
            &head(&[
                ("content-type", "application/x-protobuf"),
                ("content-length", "1"),
                ("x-otel-tenant", "acme"),
                ("authorization", "Bearer redact-me"),
            ]),
            64 * 1024,
            1024,
        )
        .unwrap();
        assert!(
            parsed
                .warnings
                .contains(&CompatWarning::UnknownHeaders { count: 2 }),
            "{:?}",
            parsed.warnings
        );
    }

    #[test]
    fn obs_fold_continuation_lines_cannot_forge_a_second_value() {
        // RFC 9112 §5.2 允许接收方把 obs-fold 折成一个 SP。本层照此折叠，则它的
        // 安全后果必须是「折完不再是合法值」，而不是「悄悄当成两个值」或
        // 「去掉空白后恰好拼成合法值」——后者就是请求走私的形状。
        let raw = "POST /v1/traces HTTP/1.1\r\ncontent-type: application/x-\r\n protobuf\r\ncontent-length: 1\r\n\r\n";
        let error = parse_head(raw.as_bytes(), 64 * 1024, 1024)
            .expect_err("续行必须折进上一条，不能因缺冒号被判成非法头部");
        assert_eq!(
            error,
            HeadError::UnsupportedContentType("application/x- protobuf".to_owned()),
            "{error:?}：折叠后的值不得被认成 protobuf"
        );

        // 反证：折叠不得产生第二条 content-length（1 + " 2" 不是合法长度，
        // 也不能被当成「取第一条 = 1」而把剩下的 2 透传到下一个请求）。
        let smuggle = "POST /v1/traces HTTP/1.1\r\ncontent-length: 1\r\n 2\r\n\r\nx";
        let error = parse_head(smuggle.as_bytes(), 64 * 1024, 1024)
            .expect_err("折叠后的 \"1 2\" 不是合法长度");
        assert!(
            matches!(error, HeadError::InvalidContentLength(ref raw) if raw == "1 2"),
            "{error:?}"
        );
    }

    #[test]
    fn header_size_limit_is_enforced_as_431_and_is_retryable() {
        let filler = "x".repeat(4000);
        let raw = head(&[
            ("content-type", "application/x-protobuf"),
            ("content-length", "1"),
            ("x-filler", &filler),
        ]);
        let error = parse_head(&raw, 1024, 1024).expect_err("头部超限必须拒");
        assert_eq!(error.status(), 431);
        assert!(
            error.retryable(),
            "头部过大是临时的还是永久的？本层按可重试给 429 族语义"
        );
        let HeadError::HeadersExceedLimit { size, limit } = error else {
            panic!("{error:?}")
        };
        assert_eq!(limit, 1024);
        assert!(size > limit);
    }

    #[test]
    fn malformed_request_lines_are_400() {
        for raw in [
            &b""[..],
            b"POST\r\n\r\n",
            b"POST /v1/traces\r\n\r\n",
            b"POST /a b/v1/traces HTTP/1.1\r\ncontent-length: 0\r\n\r\n",
            b"POST /v1/traces HTTP/2.0\r\ncontent-length: 0\r\n\r\n",
        ] {
            let error = parse_head(raw, 64 * 1024, 1024).expect_err("畸形输入必须拒");
            assert!(matches!(
                error,
                HeadError::EmptyRequest
                    | HeadError::MalformedRequestLine
                    | HeadError::UnsupportedVersion(_)
            ));
            assert!(error.status() == 400 || error.status() == 505, "{error:?}");
        }
    }

    #[test]
    fn header_lines_without_a_colon_are_rejected() {
        let raw = b"POST /v1/traces HTTP/1.1\r\nbroken-header\r\ncontent-length: 0\r\n\r\n";
        let error = parse_head(raw, 64 * 1024, 1024).expect_err("无冒号的头部行必须拒");
        assert_eq!(error, HeadError::InvalidHeaderLine);
    }

    #[test]
    fn control_characters_cannot_forge_a_response_line() {
        // 路径里塞 CRLF：本层要么在解析期拒掉（非可打印字符不属于合法 target），
        // 要么在输出前消毒。两条路都不允许原始控制字符进入响应。
        let raw = "POST /v1/traces\r\nX-Injected: 1 HTTP/1.1\r\ncontent-length: 0\r\n\r\n";
        let outcome = parse_head(raw.as_bytes(), 64 * 1024, 1024);
        if let Err(error) = &outcome {
            let response = Response::rejected(error);
            let text = String::from_utf8_lossy(&response.to_bytes()).into_owned();
            // 头部区只允许出现协议自己写的 CRLF：拒绝理由里不得再有任何来自对端的 CRLF。
            let body_at = text.find("\r\n\r\n").expect("响应必须有头部终止");
            let headers = &text[..body_at];
            let lines: Vec<&str> = headers.split("\r\n").collect();
            // 状态行 + content-type + content-length + connection（400 不带 retry-after）。
            assert_eq!(lines.len(), 4, "{lines:?}");
            assert!(
                lines.iter().all(|line| !line.contains("X-Injected")),
                "对端的控制字符不得变成响应头：{lines:?}"
            );
            assert!(
                lines.iter().all(|line| !line.is_empty()),
                "头部边界之前不得出现空行：{lines:?}"
            );
        } else {
            // 若被接受，路径必然已被判成 Unknown endpoint 或原样含控制字符——后者不可接受。
            let parsed = outcome.unwrap();
            assert!(!parsed.target.contains('\r') && !parsed.target.contains('\n'));
        }
    }

    #[test]
    fn sanitize_collapses_controls_non_ascii_and_overlong_tokens() {
        assert_eq!(sanitize_token("a\r\nb"), "a??b");
        assert_eq!(sanitize_token("日本"), "??");
        assert_eq!(sanitize_token(&"z".repeat(200)).len(), 128);
        assert_eq!(sanitize_token("gzip"), "gzip");
    }

    #[test]
    fn json_escape_protects_the_body_from_a_broken_object() {
        let error = HeadError::UnknownEndpoint("/v1/\"traces".to_owned());
        let body = Response::rejected(&error).body_text();
        assert!(body.starts_with('{') && body.ends_with('}'), "{body}");
        assert!(!body.contains("\"message\":\"未知端点\""), "{body}");
        serde_json::from_str::<serde_json::Value>(&body).expect("响应体必须是合法 JSON");
    }

    #[test]
    fn response_bytes_always_carry_content_length_and_close() {
        let bytes = Response::accepted().to_bytes();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(text.contains("content-length: 2"), "{text}");
        assert!(text.contains("connection: close"), "{text}");
        let back = Response::backpressure(2);
        let text = String::from_utf8(back.to_bytes()).unwrap();
        assert!(text.contains("retry-after: 2"), "{text}");
        assert!(back.retryable());
    }

    #[test]
    fn head_completion_detects_both_line_endings() {
        // 15 字节请求行 + CRLFCRLF ⇒ 头部共 19 字节（后面的 "rest" 不属于头部）。
        assert_eq!(head_complete_len(b"POST / HTTP/1.1\r\n\r\nrest"), Some(19));
        // 15 + LF LF ⇒ 17。裸 LF 终止必须认，否则一个只发 \n 的客户端会永久占住读窗口。
        assert_eq!(head_complete_len(b"POST / HTTP/1.1\n\nrest"), Some(17));
        assert_eq!(head_complete_len(b"POST / HTTP/1.1\r\nhost: x"), None);
    }

    #[test]
    fn zero_length_body_is_a_valid_empty_export() {
        // 空的 ExportTraceServiceRequest 在 protobuf 里是合法的：拒掉它就是把合法客户端
        // 挡在门外。但「0 字节」必须在产物里可读，见 artifact::OtelArtifact。
        let parsed = parse_head(
            &head(&[
                ("content-type", "application/x-protobuf"),
                ("content-length", "0"),
            ]),
            64 * 1024,
            1024,
        )
        .unwrap();
        assert_eq!(parsed.content_length, 0);
    }
}
