//! 解析输入（JPA-07-004 §4.4）。
//!
//! §4.4 的最后一句是硬约束：**超大文件禁止默认整个读进内存**。因此本模块
//! 不提供 `read_to_end()` 这类"顺手"接口，只提供
//!
//! - [`ParserInput::reader`]：流式读取器（JFR/文本源的默认路径）；
//! - [`ParserInput::read_limited`]：显式带上限额的整读，超限直接失败；
//! - [`ParserInput::Memory`]：调用方已经把字节握在手里时使用，构造即记账。

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::{Path, PathBuf};

use bytes::Bytes;

use crate::error::{ParserError, ParserResult};

/// 可随机访问的读取器（§4.1 `detect`/`validate` 的入参形态）。
pub trait ReadSeek: Read + Seek {}

impl<T: Read + Seek> ReadSeek for T {}

/// 解析输入（JPA-07-004 §4.4）。
///
/// 规范里的 `reader: Box<dyn Read + Send>` 不要求 `Debug`，因此不能 `derive`，
/// 手写一个：打印时**绝不触碰流**（读一眼来判空会让流错位）。
pub enum ParserInput {
    /// 文件（默认形态，生产环境优先）
    File {
        /// 路径
        path: PathBuf,
    },
    /// 流（无偏移、无法随机访问）
    Stream {
        /// 读取器
        reader: Box<dyn Read + Send>,
    },
    /// 内存中的完整字节（仅限小输入）
    Memory {
        /// 数据
        data: Bytes,
    },
}

impl ParserInput {
    /// 以文件打开。不做存在性检查——检查留给 [`ParserInput::open`]，
    /// 以便 `detect` 阶段的错误分类保持一致。
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::File { path: path.into() }
    }

    /// 以流打开。
    pub fn stream(reader: impl Read + Send + 'static) -> Self {
        Self::Stream {
            reader: Box::new(reader),
        }
    }

    /// 以内存字节打开（Vec 与 &[u8] 均可）。
    pub fn memory(data: impl Into<Bytes>) -> Self {
        Self::Memory { data: data.into() }
    }

    /// 打开文件并**先验证存在与可读**，返回输入与原文件大小。
    ///
    /// 大小在此一并返回是因为 §5.3 的恢复要求「输入文件大小」是指纹的一部分，
    /// 让调用方自己去 `metadata` 只会漏。
    pub fn open(path: &Path) -> ParserResult<(Self, u64)> {
        let file = File::open(path).map_err(|error| ParserError::unreadable(path, &error))?;
        let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        drop(file);
        Ok((
            Self::File {
                path: path.to_path_buf(),
            },
            size,
        ))
    }

    /// 输入体量（已知时）。流式输入返回 `None`，不许猜。
    pub fn size_hint(&self) -> Option<u64> {
        match self {
            ParserInput::File { path } => std::fs::metadata(path).ok().map(|meta| meta.len()),
            ParserInput::Stream { .. } => None,
            ParserInput::Memory { data } => Some(data.len() as u64),
        }
    }

    /// 文件输入的完整路径；流与内存输入没有路径。
    ///
    /// 与 [`ParserInput::label`] 的区分是刻意的：`label` 只能进数据（已脱敏，
    /// 不含目录），`path` 只能用于**本地子进程调用**（如 `jfr print` 需要真实路径），
    /// 不得写进记录字段，否则把用户目录结构带进存储。
    pub fn path(&self) -> Option<&std::path::Path> {
        match self {
            ParserInput::File { path } => Some(path),
            ParserInput::Stream { .. } | ParserInput::Memory { .. } => None,
        }
    }

    /// 是否为文件输入（文件输入才能随机访问，§4.3 `random_access`）。
    pub const fn is_file(&self) -> bool {
        matches!(self, ParserInput::File { .. })
    }

    /// 来源显示名：文件取**文件名**（不含目录，避免把用户主目录写进数据），
    /// 流与内存给出固定标签。
    pub fn label(&self) -> String {
        match self {
            ParserInput::File { path } => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "<file>".to_string()),
            ParserInput::Stream { .. } => "<stream>".to_string(),
            ParserInput::Memory { .. } => "<memory>".to_string(),
        }
    }

    /// 取一个带缓冲的读取器。
    ///
    /// 文件走 `BufReader`（默认 8 KiB 缓冲对文本与变长记录都够），
    /// 内存走 `Cursor`，流原样返回。
    pub fn reader(&mut self) -> Box<dyn Read + '_> {
        match self {
            ParserInput::File { path } => {
                // 打开失败时给一个立刻报错的空读取器：错误会由第一次 `read`
                // 冒出来，避免在本接口引入 `Result` 让调用方误以为可忽略。
                match File::open(path) {
                    Ok(file) => Box::new(BufReader::new(file)),
                    Err(_) => Box::new(FailedInput),
                }
            }
            ParserInput::Memory { data } => Box::new(Cursor::new(data.clone())),
            ParserInput::Stream { reader } => Box::new(reader),
        }
    }

    /// 整读但有硬限额（§4.4 末条、§17.3 资源耗尽防御）。
    ///
    /// 这是**唯一**允许把输入变成完整字节数组的入口，超限报
    /// [`ParserError::ResourceLimitExceeded`] 而不是 OOM。
    pub fn read_limited(&mut self, limit_bytes: u64) -> ParserResult<Bytes> {
        let size = self.size_hint();
        if let Some(actual) = size {
            if actual > limit_bytes {
                return Err(ParserError::ResourceLimitExceeded(format!(
                    "输入 {actual} 字节超过整读上限 {limit_bytes} 字节，请改用流式解析"
                )));
            }
        }
        // 内存输入本来就是一块 `Bytes`：引用计数克隆即可，不要再复制一份整输入
        // （上面的体量检查已保证 `len <= limit_bytes`）。
        if let ParserInput::Memory { data } = self {
            return Ok(data.clone());
        }
        // 体量已知时一次分配到位：`Vec::new()` + `read_to_end` 的倍增扩容在峰值上会
        // 同时持有新旧两块缓冲（约 1.5~2 倍输入），大文件上这是最贵的一次分配。
        // 多留 1 字节是为了让 `take(limit + 1)` 的超限探测不触发再次扩容。
        let capacity = size
            .map(|actual| actual.min(limit_bytes).saturating_add(1))
            .and_then(|wanted| usize::try_from(wanted).ok())
            .unwrap_or(0);
        let mut buffer = Vec::with_capacity(capacity);
        let mut reader = self.reader();
        reader
            .by_ref()
            .take(limit_bytes.saturating_add(1))
            .read_to_end(&mut buffer)
            .map_err(ParserError::Io)?;
        if buffer.len() as u64 > limit_bytes {
            return Err(ParserError::ResourceLimitExceeded(format!(
                "输入超过整读上限 {limit_bytes} 字节（流式输入无 size_hint，按实际字节判定）"
            )));
        }
        Ok(Bytes::from(buffer))
    }

    /// 读取前 `length` 字节用于格式识别（§6.1 魔数与结构特征）。
    ///
    /// 只读头部而不是整份输入，是 `detect` 能用于 GB 级文件的前提。
    pub fn read_head(&mut self, length: usize) -> ParserResult<Vec<u8>> {
        let mut buffer = vec![0u8; length];
        let mut reader = self.reader();
        let mut filled = 0usize;
        while filled < length {
            match reader.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(got) => filled += got,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(ParserError::Io(error)),
            }
        }
        buffer.truncate(filled);
        Ok(buffer)
    }
}

/// 文件打开失败时使用的占位读取器：任何读取都返回原始 IO 错误。
#[derive(Debug)]
struct FailedInput;

impl Read for FailedInput {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "输入文件无法打开",
        ))
    }
}

impl std::fmt::Debug for ParserInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParserInput::File { path } => f
                .debug_struct("ParserInput::File")
                .field("path", &path.display())
                .finish(),
            ParserInput::Stream { .. } => f.write_str("ParserInput::Stream { reader: <opaque> }"),
            ParserInput::Memory { data } => f
                .debug_struct("ParserInput::Memory")
                .field("len", &data.len())
                .finish(),
        }
    }
}

/// 从随机访问读取器取前 `length` 字节（§6.1 识别只需头部）。
///
/// 与 [`ParserInput::read_head`] 同语义，但作用于 `dyn ReadSeek`：`detect`
/// 的入参形态是 `&mut dyn ReadSeek`，若只给 `ParserInput` 提供读头能力，
/// 解析器就会为了识别格式而整读输入——那正是 §4.4 末条禁止的事。
pub fn read_head(reader: &mut dyn ReadSeek, length: usize) -> ParserResult<Vec<u8>> {
    let mut buffer = vec![0u8; length];
    let mut filled = 0usize;
    while filled < length {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(got) => filled += got,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ParserError::Io(error)),
        }
    }
    buffer.truncate(filled);
    Ok(buffer)
}

/// 输入字节的 SHA-256（§18.3 `input_sha256`，供重复导入与证据固定识别）。
///
/// 放在输入层而不是某个解析器内部：所有解析器都要给同一口径的输入指纹，
/// 指纹算法不一致会让「同一份原始数据的两次导入」被判成两次不同采集。
/// 字节流的 sha256 十六进制小写（溯源与完整性校验共用）。
/// 计划 §5 拆分后由 `pub(crate)` 提升为 `pub`——三个解析器 crate 都要用它算摘要。
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 截断长文本（§17.3 单字段上限防御，且不切断多字节字符）。
/// 按字符数截断文本并加省略号（脱敏与问题回传都用它，避免超长 payload 进日志）。
/// 计划 §5 拆分后由 `pub(crate)` 提升为 `pub`。
pub fn truncate_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut cut = limit;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_never_leaks_directories() {
        let input = ParserInput::file("/Users/someone/private/recordings/rec.jfr");
        assert_eq!(input.label(), "rec.jfr");
        assert_eq!(ParserInput::stream(&b"x"[..]).label(), "<stream>");
        assert_eq!(ParserInput::memory("abc").label(), "<memory>");
    }

    #[test]
    fn limited_read_refuses_oversized_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        std::fs::write(&path, vec![7u8; 4096]).unwrap();
        let mut input = ParserInput::file(&path);
        let error = input.read_limited(1024).unwrap_err();
        assert!(
            matches!(error, ParserError::ResourceLimitExceeded(ref text) if text.contains("整读上限")),
            "{error}"
        );
        // 限额足够时必须完整读出，且字节数与 size_hint 一致
        let mut again = ParserInput::file(&path);
        assert_eq!(again.read_limited(8192).unwrap().len(), 4096);
        assert_eq!(again.size_hint(), Some(4096));
    }

    #[test]
    fn stream_input_has_no_size_hint_and_still_reads_with_cap() {
        let mut input = ParserInput::stream(&b"hello world"[..]);
        assert_eq!(input.size_hint(), None, "流式输入不许猜体量");
        assert_eq!(input.read_limited(16).unwrap().len(), 11);
    }

    #[test]
    fn head_read_is_bounded_and_tolerates_short_input() {
        let mut input = ParserInput::memory("FLR");
        let head = input.read_head(8).unwrap();
        assert_eq!(head, b"FLR".to_vec(), "不足请求长度时返回实际字节");
    }
}
