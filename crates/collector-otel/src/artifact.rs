//! 原始 OTLP 载荷的落盘登记（JPA-03-009 §17.4「应保留原始 OTLP Artifact」、§4.4 四项必录、
//! §17.2 数据最小化；计划 §Stage 8 第 1 条「请求体**原样**落 `raw_artifact`，交
//! `application` 调 `parser-otel` 解码（**collector 不解码**）」）。
//!
//! # 本模块是「字节 + 事实」，不是「解码结果」
//!
//! 依赖边禁止 `collector-otel → parser-otel`（计划 §Stage 1 表格），因此这里出现的
//! 每一个字段都只可能来自两处：**HTTP 头部事实**与**实际收到的字节**。任何需要理解
//! protobuf 才能填出的字段（Resource 数、Span 数、属性数）在这里一律不存在——
//! 摆一个 `spans: 0` 就是把「还不知道」写成「知道是零」（P6 已钉的同族形状）。
//!
//! # §4.4 四项必录的落点
//!
//! | 规范项 | 本层落点 | 出处 |
//! |---|---|---|
//! | 协议类型 | [`ProtocolCompat::protocol`]（恒为 `OTLP/HTTP`，因为 gRPC 未交付） | 计划 §Stage 8 第 2 条 |
//! | 版本信息 | [`ProtocolCompat::http_version`] + [`ProtocolCompat::content_type`] | 请求行与头 |
//! | Protobuf Schema 版本 | [`ProtocolCompat::schema_version`] —— **本层拿不到**，只能是 `None` | 见该字段注释 |
//! | Receiver 版本 | [`ProtocolCompat::receiver_version`] | `config::ReceiverConfig` |
//!
//! 四项里第三项必然为空，这不是漏做：OTLP 的 protobuf 包**没有自述版本字段**，
//! schema 版本只能由解码侧按 `resource_spans` 等字段形态推断。把它填成 `"v1"`
//! 就是无中生有，因此这里保留 `None` 并在 [`ProtocolCompat::disclosures`] 里成行说明。
//!
//! # 两条安全纪律
//!
//! 1. **`request_id` 参与路径拼接 ⇒ 必须消毒**（[`sanitize_locator`]）：调用方给的是
//!    字符串，`../../etc` 与绝对路径都是可能的输入；不消毒就等于把落盘位置交给请求方。
//! 2. **0 字节批合法但必须披露**（[`OtelArtifact::is_empty_payload`]）：OTLP 允许空
//!    `ExportTraceServiceRequest`，落一个空文件是对的；把它当成失败则会把「对方确实
//!    什么都没导」误读成「我们没收到」。

use std::io::Write;
use std::path::{Path, PathBuf};

use jpa_kernel::{DataSize, JpaError, Timestamp};

use crate::http::ContentType;
use crate::signals::SignalKind;

/// `raw_artifact` 的列名表（与 `crates/storage/src/sqlite/migration.rs` 的建表**逐字**相同）。
///
/// 本 crate 不得依赖 `jpa-storage`（计划 §Stage 1 依赖表），故这里是第二份字面量，
/// 由 `tests/otlp_surface.rs::raw_artifact_columns_match_the_storage_migration`
/// 读文件对账，不靠注释约束。列序 = 建表列序，改动任一侧都会让该用例判红。
pub const RAW_ARTIFACT_COLUMNS: [&str; 10] = [
    "asset_id",
    "fingerprint",
    "relative_path",
    "size_bytes",
    "mode",
    "workspace_key",
    "file_name",
    "verified_at",
    "collected_at",
    "deduplicated_from",
];

/// 本层登记的 `mode` 列取空串——这不是偷懒，是**列语义不匹配**（对账用例
/// `tests/otlp_surface.rs::the_mode_column_is_octal_permission_bits`）。
///
/// `crates/storage/src/raw/artifact.rs` 把 `raw_artifact.mode` 定成**八进制权限位文本**
/// （`READONLY_MODE = 0o444`，`mode_bits()` 按八进制解析，`is_read_only()` 由它判定），
/// 而不是「RAW / DERIVED」这类来源标签。本 crate 不得依赖 `jpa-storage`（计划 §Stage 1
/// 依赖表），拿不到 `mode_of(path)` 的读取口径；在这里填 `"RAW"` 会让 `mode_bits()`
/// 返回 `None` ⇒ `is_read_only()` 恒假 ⇒ `doctor` 把一份只读资产报成「权限不可核对」。
/// 填一个看上去能过的标签，比留空让上层补更危险。
pub const MODE_UNOBSERVED: &str = "";

/// 协议兼容性事实（§4.4 四项的载体）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolCompat {
    /// 协议类型标签（恒 `OTLP/HTTP`）
    pub protocol: &'static str,
    /// HTTP 版本串（原样保留自请求行）
    pub http_version: String,
    /// 载荷编码标签（`otlp+protobuf` / `otlp+json`）
    pub content_type: &'static str,
    /// Protobuf Schema 版本（本层**不可能**知道，见模块表）
    pub schema_version: Option<String>,
    /// Receiver 版本（`config::ReceiverConfig::receiver_version`）
    pub receiver_version: String,
    /// 兼容性告警（来自头解析，逐条文案）
    pub warnings: Vec<String>,
}

impl ProtocolCompat {
    /// §4.4 的固定协议标签。计划 §Stage 8 第 2 条把 gRPC 排除在交付面之外，
    /// 因此这里不需要按请求判定——写成一个可变量反而会让人以为两种都能收。
    pub const PROTOCOL: &'static str = "OTLP/HTTP";

    /// 由头部事实构造（`warnings` 直接取自已解析请求头，不重新判定）。
    #[must_use]
    pub fn new(
        http_version: impl Into<String>,
        content_type: ContentType,
        receiver_version: impl Into<String>,
        warnings: Vec<String>,
    ) -> Self {
        Self {
            protocol: Self::PROTOCOL,
            http_version: http_version.into(),
            content_type: content_type.label(),
            // 解码侧才有依据，本层不猜。
            schema_version: None,
            receiver_version: receiver_version.into(),
            warnings,
        }
    }

    /// 四项里本层能填实的有几项（恒为 3，第 4 项必须为空）。
    #[must_use]
    pub const fn recorded_fields(&self) -> usize {
        // `protocol` 与 `http_version` 与 `receiver_version` 三项；`content_type` 是
        // 「版本信息」的一部分而不是独立一项，故不重复计数。
        3
    }

    /// 强制披露行：schema 版本缺位必须说明原因，不能只在报告里少一行。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = vec![format!(
            "§4.4 协议记录：{} {}/载荷 {}，Receiver {}",
            self.protocol, self.http_version, self.content_type, self.receiver_version
        )];
        if self.schema_version.is_none() {
            out.push(
                "§4.4「Protobuf Schema 版本」本层为空：OTLP 的 protobuf 包不自述版本，\
                 只能由 parser-otel 按字段形态推断（本 crate 不解码）"
                    .to_owned(),
            );
        }
        out.extend(self.warnings.iter().cloned());
        out
    }
}

/// 一份已落盘的原始 OTLP 载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelArtifact {
    /// 产物种类标签（`ArtifactKind::OtlpExport` 的词表，落库那列用它）
    pub kind_label: &'static str,
    /// 相对 `artifact_dir` 的落盘路径
    pub relative_path: PathBuf,
    /// 实际写入字节数
    pub size_bytes: u64,
    /// 内容摘要（本 crate 不带摘要算法依赖，故由上层注入；缺位必须披露）
    pub sha256: Option<String>,
    /// 编码标签（与 [`ProtocolCompat::content_type`] 同源，落 `encoding` 语义）
    pub encoding_label: &'static str,
    /// 判定信号（进本结构的必是 Traces）
    pub signal: SignalKind,
    /// 接收时刻（接收侧时钟）
    pub received_at: Timestamp,
    /// 协议兼容性事实
    pub protocol: ProtocolCompat,
    /// 会话内序号（同一次采集内的第几批）
    pub seq: u64,
    /// 归属请求（幂等键，消毒后的形态）
    pub request_id: String,
    /// 归属会话（全局唯一身份的来源）
    pub session_id: String,
    /// 登记附加说明（解析告警 + 空批 + 长度不符）
    pub notes: Vec<String>,
}

impl OtelArtifact {
    /// 产物种类标签（与 `collector-core::ArtifactKind::OtlpExport` 的 serde 词一致）。
    pub const KIND_LABEL: &'static str = "OTLP_EXPORT";

    /// 全局可判的资产定位串：`<session uuid>-<seq>`。
    ///
    /// 这是**定位**而不是 `data_asset` 主键（主键由 storage 侧分配），但它已经全局唯一，
    /// 因此 Stage 9 落库时可以直接作为 `asset_id` 而不必再造一层映射表。
    #[must_use]
    pub fn locator(&self) -> String {
        format!("{}-{:06}", self.session_id, self.seq)
    }

    /// 文件名（含扩展名，`raw_artifact.file_name` 一列）。
    #[must_use]
    pub fn file_name(&self) -> String {
        self.relative_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// 是否为空载荷（合法但必须披露，见模块头第 2 条）。
    #[must_use]
    pub const fn is_empty_payload(&self) -> bool {
        self.size_bytes == 0
    }

    /// 声明与实收不符（进 `notes` 也进披露）。
    #[must_use]
    pub fn declares_length(&self, declared: u64) -> bool {
        declared == self.size_bytes
    }

    /// 转成 collector 契约里的产物引用（`CollectionResult.artifacts` 的元素）。
    #[must_use]
    pub fn to_artifact_ref(&self, root: &Path) -> jpa_collector_core::contract::ArtifactRef {
        jpa_collector_core::contract::ArtifactRef {
            kind: jpa_collector_core::contract::ArtifactKind::OtlpExport,
            path: root.join(&self.relative_path),
            size: Some(DataSize::from_bytes(self.size_bytes)),
            sha256: self.sha256.clone(),
        }
    }

    /// 汇总披露行（配置披露由调用方并进来，本函数只报本份载荷的事实）。
    #[must_use]
    pub fn disclosures(&self) -> Vec<String> {
        let mut out = self.protocol.disclosures();
        if self.is_empty_payload() {
            out.push(format!(
                "{} 字节空载荷已落盘：OTLP 允许空 ExportTraceServiceRequest，\
                 这不等于接收失败",
                self.size_bytes
            ));
        }
        if self.sha256.is_none() {
            out.push("摘要未计算：本 crate 不带摘要算法依赖，由 application 落库时注入".to_owned());
        }
        out.extend(self.notes.iter().cloned());
        out
    }
}

/// `raw_artifact` 的一行投影（十列，与 [`RAW_ARTIFACT_COLUMNS`] 一一对应）。
///
/// 为什么本 crate 要产出「行」而不是只产出一个 `OtelArtifact`：`storage` 不可依赖，
/// 但十列的**取值依据**全部产生在接收瞬间（`collected_at`、`relative_path`、
/// `size_bytes`、`mode`）。把这一层投影放在生成处，Stage 9 的 application 只做搬运，
/// 就不会出现「落库时才补一个语义不明的默认值」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawArtifactRow {
    /// 逐列取值（键序 == [`RAW_ARTIFACT_COLUMNS`] 序）
    pub values: Vec<(&'static str, String)>,
}

impl RawArtifactRow {
    /// 由一份已落盘载荷投影（四列本层拿不到 ⇒ 显式空串而不是编造）。
    #[must_use]
    pub fn of(artifact: &OtelArtifact, verified_at: Option<Timestamp>) -> Self {
        let collected_at = artifact
            .received_at
            .unix_millis()
            .map(|millis| millis.to_string())
            .unwrap_or_default();
        let verified = verified_at
            .and_then(|moment| moment.unix_millis())
            .map(|millis| millis.to_string())
            .unwrap_or_default();
        Self {
            values: vec![
                ("asset_id", artifact.locator()),
                (
                    "fingerprint",
                    artifact
                        .sha256
                        .as_ref()
                        .map(|sum| format!("sha256:{sum}"))
                        .unwrap_or_default(),
                ),
                (
                    "relative_path",
                    artifact.relative_path.to_string_lossy().into_owned(),
                ),
                ("size_bytes", artifact.size_bytes.to_string()),
                // 权限位由落库侧从文件系统读（见 [`MODE_UNOBSERVED`]），本层不猜。
                ("mode", MODE_UNOBSERVED.to_owned()),
                ("workspace_key", artifact.session_id.clone()),
                ("file_name", artifact.file_name()),
                ("verified_at", verified),
                ("collected_at", collected_at),
                // 去重来源：本层每批各落一文件，不做去重，故恒空。
                ("deduplicated_from", String::new()),
            ],
        }
    }

    /// 列数自检（用例里也用，避免「十列变九列」在报告里静默发生）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// 恒为 `false`（十列一行都要出现，空列是空串而不是缺列）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// 取某列。
    #[must_use]
    pub fn get(&self, column: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(name, _)| *name == column)
            .map(|(_, value)| value.as_str())
    }

    /// 本层留空的列（空载荷之外的空串列 ⇒ 这些必须由上层补，不能当 0 用）。
    #[must_use]
    pub fn blank_columns(&self) -> Vec<&'static str> {
        self.values
            .iter()
            .filter(|(_, value)| value.is_empty())
            .map(|(name, _)| *name)
            .collect()
    }

    /// 人读一行（CLI 与审计）。
    #[must_use]
    pub fn render(&self) -> String {
        self.values
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// §17.4 标准化数据的六项必录（**交接口**，不是本层的成品）。
///
/// 本层能确证的只有三项：Source ID、Artifact ID、Ingestion Time。Parser/Normalizer/
/// Schema 三个版本只能由 `parser-otel` 一侧产出，因此 [`Self::collector_side`] 把它们
/// 置 `None` 并由 [`Self::missing`] 列出——Stage 9 若在某处看到六项齐备，
/// 就说明补全发生在上层，而不是本层偷偷填了值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestionFacts {
    /// 数据源身份
    pub source_id: String,
    /// 产物身份（[`OtelArtifact::locator`]）
    pub artifact_id: String,
    /// Parser 版本（本层不可知）
    pub parser_version: Option<String>,
    /// Normalizer 版本（本层不可知）
    pub normalizer_version: Option<String>,
    /// Schema 版本（本层不可知）
    pub schema_version: Option<String>,
    /// 进入 ingestion 的时刻
    pub ingestion_time: Timestamp,
}

impl IngestionFacts {
    /// 接收侧的半成品（后三项显式空）。
    #[must_use]
    pub fn collector_side(source_id: impl Into<String>, artifact: &OtelArtifact) -> Self {
        Self {
            source_id: source_id.into(),
            artifact_id: artifact.locator(),
            parser_version: None,
            normalizer_version: None,
            schema_version: None,
            ingestion_time: artifact.received_at.clone(),
        }
    }

    /// 六项中缺位的项名（本层恒为三项）。
    #[must_use]
    pub fn missing(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.source_id.is_empty() {
            out.push("Source ID");
        }
        if self.artifact_id.is_empty() {
            out.push("Artifact ID");
        }
        if self.parser_version.is_none() {
            out.push("Parser Version");
        }
        if self.normalizer_version.is_none() {
            out.push("Normalizer Version");
        }
        if self.schema_version.is_none() {
            out.push("Schema Version");
        }
        if self.ingestion_time.unix_millis().is_none() {
            out.push("Ingestion Time");
        }
        out
    }
}

/// 把外部给的定位串消毒成可安全参与路径拼接的形态。
///
/// 三条规则：字符集收敛到 `[A-Za-z0-9._-]`、长度截 64、其余一律替成 `_`。
/// 不做「拒绝」而是做「替换」的理由是：`request_id` 是调用方生成的，因字符集不同
/// 而让整个会话启动失败，比把它映射成一个安全别名更难排查；但**空串与纯点号**
/// 必须拒绝，因为那两个值会塌缩成当前目录或上级目录。
#[must_use]
pub fn sanitize_locator(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(64));
    for ch in raw.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            ch
        } else {
            '_'
        };
        // 连续的点折叠成一个：`../` 替成 `.._` 仍然含 `..`，而一个目录名里出现
        // `..` 就足以让后续任何人手拼路径时踩坑。叠点之后 `..` 在词法上不可表示。
        if mapped == '.' && out.ends_with('.') {
            continue;
        }
        out.push(mapped);
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    // 只剩点号/下划线 => 不能定位任何东西。
    if !trimmed.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(out)
}

/// 一次落盘的输入（避免 `write_payload` 的参数超过 clippy 阈值）。
#[derive(Debug, Clone)]
pub struct PayloadDraft<'a> {
    /// 落盘根目录（`ReceiverConfig::artifact_dir`）
    pub root: &'a Path,
    /// 归属请求（原始串，内部消毒）
    pub request_id: &'a str,
    /// 归属会话身份
    pub session_id: &'a str,
    /// 会话内序号
    pub seq: u64,
    /// 编码（决定扩展名）
    pub content_type: ContentType,
    /// 体字节
    pub body: &'a [u8],
}

/// 载荷落盘文件名。
#[must_use]
pub fn payload_file_name(session_id: &str, seq: u64, content_type: ContentType) -> String {
    format!("otlp-{session_id}-{:06}.{}", seq, content_type.extension())
}

/// 把一批载荷原样写盘，返回登记记录。
///
/// 三条例外都必须显式失败而不是静默：
/// 1. `request_id` 消毒后为空 ⇒ 无法定位目录（`InvalidInput`）；
/// 2. 目录创建失败 ⇒ 磁盘/权限问题（`StorageFailure`，由 `JpaError` 转换兜底）；
/// 3. **写入字节数与 `body.len()` 不符** ⇒ 短写。短写必须删除半成品并报错：
///    留下一个「声称 4 KiB 实际 1 KiB」的文件，会让下游把一个截断的 protobuf
///    解成「数据少但合法」，那是本层能造成的最难查的假象。
pub fn write_payload(draft: &PayloadDraft<'_>) -> Result<OtelArtifact, JpaError> {
    let request_id = sanitize_locator(draft.request_id).ok_or_else(|| {
        JpaError::invalid_input(format!(
            "request_id {:?} 消毒后无法用作路径分量：空串或纯点号会塌缩成目录本身",
            draft.request_id
        ))
        .with_module("jpa-collector-otel::artifact")
        .with_operation("write_payload")
    })?;
    let session_id = sanitize_locator(draft.session_id).ok_or_else(|| {
        JpaError::invalid_input(format!(
            "session_id {:?} 消毒后无法用作文件名分量",
            draft.session_id
        ))
        .with_module("jpa-collector-otel::artifact")
        .with_operation("write_payload")
    })?;
    let dir = draft.root.join(&request_id);
    std::fs::create_dir_all(&dir).map_err(|error| {
        JpaError::from(error)
            .with_module("jpa-collector-otel::artifact")
            .with_operation("create_artifact_dir")
            .with_input(&dir.display().to_string())
    })?;
    let file_name = payload_file_name(&session_id, draft.seq, draft.content_type);
    let path = dir.join(&file_name);
    // §4.2「原始资产登记不可覆盖」在这里做成**内核保证**而不是约定。用 `fs::write`
    // 的话，`request_id` 不同而 `(session_id, seq)` 相同的两批会静默互相覆盖：
    // 磁盘上躺着后一批的字节，台账里记的是前一批的 `received_at` 与体积，
    // 而两者都已经无法从数据本身区分——`create_new` 把这件事变成一次可重试的失败。
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);
    let mut file = match opened {
        Ok(file) => file,
        Err(error) => {
            let module = "jpa-collector-otel::artifact";
            return Err(if error.kind() == std::io::ErrorKind::AlreadyExists {
                JpaError::invalid_input(format!(
                    "载荷路径 {} 已存在：raw_artifact 按 §4.2 不可覆盖，\
                     请核对 request_id / session_id / seq 是否重复分配",
                    path.display()
                ))
                .with_module(module)
                .with_operation("write_payload")
            } else {
                JpaError::from(error)
                    .with_module(module)
                    .with_operation("write_payload")
                    .with_input(&path.display().to_string())
            });
        }
    };
    if let Err(error) = file.write_all(draft.body).and_then(|()| file.flush()) {
        drop(file);
        std::fs::remove_file(&path).ok();
        return Err(JpaError::from(error)
            .with_module("jpa-collector-otel::artifact")
            .with_operation("write_payload")
            .with_input(&path.display().to_string()));
    }
    drop(file);
    let written = std::fs::metadata(&path).map_err(|error| {
        std::fs::remove_file(&path).ok();
        JpaError::from(error)
            .with_module("jpa-collector-otel::artifact")
            .with_operation("verify_payload")
    })?;
    if written.len() != draft.body.len() as u64 {
        std::fs::remove_file(&path).ok();
        return Err(JpaError::internal_failure(format!(
            "载荷短写：欲写 {} 字节而文件为 {} 字节，半成品已删除",
            draft.body.len(),
            written.len()
        ))
        .with_module("jpa-collector-otel::artifact")
        .with_operation("verify_payload"));
    }
    let relative_path = PathBuf::from(&request_id).join(&file_name);
    Ok(OtelArtifact {
        kind_label: OtelArtifact::KIND_LABEL,
        relative_path,
        size_bytes: written.len(),
        sha256: None,
        encoding_label: draft.content_type.label(),
        signal: SignalKind::Traces,
        received_at: Timestamp::now(),
        protocol: ProtocolCompat::new(
            "HTTP/1.1",
            draft.content_type,
            env!("CARGO_PKG_VERSION"),
            Vec::new(),
        ),
        seq: draft.seq,
        request_id,
        session_id,
        notes: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn tmp(tag: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("jpa-otel-artifact-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&path).expect("临时目录");
        path
    }

    fn draft<'a>(root: &'a Path, request_id: &'a str, body: &'a [u8]) -> PayloadDraft<'a> {
        PayloadDraft {
            root,
            request_id,
            session_id: "0190f0aa-7c1f-7abc-9def-0123456789ab",
            seq: 7,
            content_type: ContentType::Protobuf,
            body,
        }
    }

    #[test]
    fn the_column_table_is_exactly_the_migration_table() {
        assert_eq!(RAW_ARTIFACT_COLUMNS.len(), 10);
        assert_eq!(RAW_ARTIFACT_COLUMNS[0], "asset_id");
        assert_eq!(RAW_ARTIFACT_COLUMNS[9], "deduplicated_from");
        // 十列互不重复（重复列会让 `get` 只命中第一条而静默给出错值）。
        let mut sorted = RAW_ARTIFACT_COLUMNS.to_vec();
        sorted.sort_unstable();
        let before = sorted.len();
        sorted.dedup();
        assert_eq!(sorted.len(), before, "列名不得重复");
    }

    #[test]
    fn a_written_payload_is_locatable_and_untouched_byte_for_byte() {
        let root = tmp("write");
        let body: Vec<u8> = vec![0x0a, 0x00, 0x11, 0xff, b'\n'];
        let artifact = write_payload(&draft(&root, "req-1", &body)).expect("落盘");
        assert_eq!(artifact.size_bytes, body.len() as u64);
        assert_eq!(artifact.kind_label, "OTLP_EXPORT");
        assert_eq!(artifact.signal, SignalKind::Traces);
        let on_disk = std::fs::read(root.join(&artifact.relative_path)).expect("读回");
        assert_eq!(on_disk, body, "原样落盘：一字节都不许被改写");
        let disclosures = artifact.disclosures();
        assert!(
            disclosures
                .iter()
                .any(|line| line.starts_with("§4.4 协议记录")),
            "§4.4 协议四项必须成行：{disclosures:?}"
        );
        assert!(
            disclosures.iter().any(|line| line.contains("Schema 版本")),
            "本层解不开 schema 版本，必须以披露形式交出去：{disclosures:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_traversal_request_id_cannot_escape_the_artifact_dir() {
        let root = tmp("traversal");
        // 调用方完全可能给出带 `../` 的幂等键（外部系统拼接而来）。
        let artifact =
            write_payload(&draft(&root, "../../etc/passwd", b"xy")).expect("消毒后仍可写");
        let full = root.join(&artifact.relative_path);
        assert!(full.starts_with(&root), "{full:?} 必须仍在 root 之下");
        assert!(
            !artifact.request_id.contains(".."),
            "消毒后的定位串不得含 `..`：{}",
            artifact.request_id
        );
        assert_eq!(
            artifact.relative_path.components().count(),
            2,
            "只允许 dir/file 两层"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unlocatable_request_id_is_refused_not_defaulted() {
        let root = tmp("empty-locator");
        // 空串与 "...." 都会塌缩成目录本身：必须报错，不能悄悄换成 "unknown"。
        for bad in ["", "....", "/"] {
            let error = write_payload(&draft(&root, bad, b"x")).expect_err("{bad} 必须被拒");
            assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
            assert!(
                error.summary().contains("request_id"),
                "报错要点名是哪个字段：{}",
                error.summary()
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_empty_payload_is_recorded_and_disclosed_not_failed() {
        let root = tmp("empty-body");
        let artifact = write_payload(&draft(&root, "req-empty", b"")).expect("空批合法");
        assert!(artifact.is_empty_payload());
        assert!(
            artifact
                .disclosures()
                .iter()
                .any(|line| line.contains("空载荷")),
            "空批必须有一行披露：{:?}",
            artifact.disclosures()
        );
        assert!(root.join(&artifact.relative_path).exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_receiver_side_cannot_invent_the_three_parser_versions() {
        let root = tmp("facts");
        let artifact = write_payload(&draft(&root, "req-2", b"abc")).expect("落盘");
        let facts = IngestionFacts::collector_side("source-1", &artifact);
        // 六项里本层确证三项，缺位三项必须被点名（而不是六项齐备地假绿）。
        assert_eq!(facts.missing().len(), 3, "{:?}", facts.missing());
        for expected in ["Parser Version", "Normalizer Version", "Schema Version"] {
            assert!(
                facts.missing().contains(&expected),
                "{expected} 必须记为缺位"
            );
        }
        assert_eq!(facts.artifact_id, artifact.locator());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn protocol_compat_records_four_items_and_names_the_absent_one() {
        let compat = ProtocolCompat::new(
            "HTTP/1.1",
            ContentType::Json,
            "0.0.0-test",
            vec!["Content-Type 缺失".to_owned()],
        );
        assert_eq!(compat.protocol, ProtocolCompat::PROTOCOL);
        assert_eq!(compat.content_type, "otlp+json");
        assert_eq!(compat.schema_version, None, "本层不可能知道 schema 版本");
        assert_eq!(compat.recorded_fields(), 3);
        let text = compat.disclosures().join("\n");
        assert!(text.contains("OTLP/HTTP"), "{text}");
        assert!(text.contains("0.0.0-test"), "{text}");
        assert!(text.contains("Schema"), "缺位那一行的理由必须在：{text}");
        assert!(text.contains("Content-Type 缺失"), "告警要原样带出：{text}");
    }

    #[test]
    fn the_row_projection_keeps_all_ten_columns_in_order() {
        let root = tmp("row");
        let artifact = write_payload(&draft(&root, "req-3", b"abcd")).expect("落盘");
        let row = RawArtifactRow::of(&artifact, None);
        assert_eq!(row.len(), RAW_ARTIFACT_COLUMNS.len());
        let names: Vec<&str> = row.values.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, RAW_ARTIFACT_COLUMNS, "列序必须与建表列序一致");
        assert_eq!(row.get("size_bytes"), Some("4"));
        assert_eq!(row.get("nope"), None);
        // `mode` 必须是空串而不是任何标签：它的列语义是八进制权限位（见
        // [`MODE_UNOBSERVED`]），本层无依赖也无从读。
        assert_eq!(row.get("mode"), Some(MODE_UNOBSERVED));
        assert!(
            row.get("mode").unwrap_or_default().parse::<u32>().is_err(),
            "空串不会被当成八进制权限位误读"
        );
        // 本层留空的列被点名，而不是带着空串冒充完整。
        let blanks = row.blank_columns();
        for expected in ["fingerprint", "verified_at", "deduplicated_from", "mode"] {
            assert!(
                blanks.contains(&expected),
                "{expected} 应为空列：{blanks:?}"
            );
        }
        assert!(row.render().contains("asset_id="));
        assert!(!row.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_second_write_to_the_same_path_is_refused_not_an_overwrite() {
        let root = tmp("no-clobber");
        let first = vec![0x0a_u8, 0x01, 0x02];
        let second = vec![0x0a_u8, 0x09, 0x08, 0x07];
        write_payload(&draft(&root, "req-4", &first)).expect("首批必须落盘");
        let path = root.join("req-4").join(payload_file_name(
            "0190f0aa-7c1f-7abc-9def-0123456789ab",
            7,
            ContentType::Protobuf,
        ));
        assert_eq!(std::fs::read(&path).expect("原文件必须存在"), first);
        // 同 `request_id` + 同 `seq` ⇒ 同路径（重启后台账丢了但磁盘还在）。第二写
        // 必须被拒，而不是把一个已登记的资产就地改写掉。
        let refused =
            write_payload(&draft(&root, "req-4", &second)).expect_err("同名载荷不得被覆盖（§4.2）");
        assert!(format!("{refused:?}").contains("不可覆盖"), "{refused:?}");
        assert_eq!(
            std::fs::read(&path).expect("拒写不得删掉原文件"),
            first,
            "拒写不得改动已登记字节"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn file_name_carries_the_encoding_extension_of_the_declared_content_type() {
        assert_eq!(
            payload_file_name("sid", 12, ContentType::Protobuf),
            "otlp-sid-000012.pb"
        );
        assert_eq!(
            payload_file_name("sid", 12, ContentType::Json),
            "otlp-sid-000012.json"
        );
    }

    #[test]
    fn the_artifact_ref_is_the_otlp_kind_not_the_unknown_bucket() {
        let root = tmp("ref");
        let artifact = write_payload(&draft(&root, "req-4", b"zz")).expect("落盘");
        let reference = artifact.to_artifact_ref(&root);
        assert_eq!(
            reference.kind,
            jpa_collector_core::contract::ArtifactKind::OtlpExport,
            "D-223：已知种类不得落兜底位"
        );
        assert_eq!(reference.size, Some(DataSize::from_bytes(2)));
        assert!(reference.sha256.is_none(), "本层不带摘要依赖");
        assert!(reference.path.starts_with(&root));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sanitization_maps_separators_but_never_stretches_past_the_cap() {
        assert_eq!(sanitize_locator("a b/c").as_deref(), Some("a_b_c"));
        assert_eq!(sanitize_locator("req.01").as_deref(), Some("req.01"));
        let long = "x".repeat(200);
        assert_eq!(sanitize_locator(&long).map(|v| v.len()), Some(64));
        assert_eq!(sanitize_locator(""), None);
    }
}
