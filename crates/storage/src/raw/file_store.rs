//! Raw 文件存储（§4.2 六条要求的执行者）。
//!
//! ## 唯一写入入口
//!
//! 本模块只有一个私有函数 [`RawFileStore::publish`] 会把字节写到 `raw/` 之下，
//! 其余全部方法都是读或删。这不是代码风格，而是 §4.2 禁令「原始文件不得因标准化
//! 或分析而被覆盖」的结构性保证：解析层拿不到任何「以既有 raw 路径为目标的写句柄」。
//!
//! ## 发布协议（临时文件 → 原子改名 → 置只读）
//!
//! ```text
//! 1. 算指纹（源文件/字节）
//! 2. 去重：同 (fingerprint, workspace_key) 已登记 → 直接返回既有资产，不产生第二份副本
//! 3. 写 temp/raw-*.part 并 fsync
//! 4. O_EXCL 预留最终路径；已存在且非空 → ImmutableReject（真正的覆写拒绝点）
//! 5. rename(temp → final)：只替换自己刚预留的 0 字节占位，替换前再次确认长度为 0
//! 6. set_read_only(final) 并把权限位写进登记
//! 7. 写 raw_artifact + data_asset 行（元数据在文件之后，§11.5 的中间态方向）
//! ```
//!
//! 第 4~5 步的顺序是刻意的：`rename` 本身是原子的但**会静默替换目标**，因此必须
//! 先用 `create_new` 做独占预留，才能让「不覆盖」在文件系统层面成立；只用
//! `create_new` 直接写内容则做不到崩溃后原子发布（会留下半截文件被当成已发布资产）。
//!
//! ## 依赖方向（§20.2）
//!
//! 只依赖 [`MetadataStore`] trait，不依赖 SQLite 后端类型，因此 raw 层可以在内存库
//! 或替身仓储下单独测试。

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jpa_kernel::{Timestamp, WorkspaceId};

use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::layout::WorkspaceLayout;
use crate::metadata::{EntityRow, FieldValue, IntegrityState};
use crate::raw::artifact::{mode_of, set_read_only, RawArtifact};
use crate::raw::checksum::ChecksumVerifier;
use crate::raw::fingerprint::Fingerprint;
use crate::traits::{MetadataStore, RawRegistration, RawStore};

/// 落位分类由扩展名推断（§4.2 目录布局的第四段）。
///
/// 四类都来自 `RAW_CATEGORY_DIRS`，不在表内的扩展名一律落 `file`——**不得**因为
/// 「没见过这个后缀」就把原始数据丢掉或拒绝登记。
pub fn classify_category(file_name: &str) -> &'static str {
    let lowered = file_name.to_ascii_lowercase();
    if lowered.ends_with(".hprof") || lowered.ends_with(".bin") {
        "collected"
    } else if lowered.ends_with(".log") || lowered.ends_with(".txt") {
        "stream"
    } else if lowered.ends_with(".json") || lowered.ends_with(".xml") || lowered.ends_with(".csv") {
        "external"
    } else {
        "file"
    }
}

/// Raw 不可变层实现。
pub struct RawFileStore {
    metadata: Arc<dyn MetadataStore>,
    layout: WorkspaceLayout,
}

impl std::fmt::Debug for RawFileStore {
    /// `dyn MetadataStore` 没有 `Debug`，因此手工给出足够定位的信息：
    /// 工作区根 + 已登记资产数（计数走仓储，不复制后端类型）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawFileStore")
            .field("root", &self.layout.root())
            .finish_non_exhaustive()
    }
}

impl Clone for RawFileStore {
    fn clone(&self) -> Self {
        Self {
            metadata: Arc::clone(&self.metadata),
            layout: self.layout.clone(),
        }
    }
}

impl RawFileStore {
    /// 绑定工作区并确保目录存在（§5.2 树）。
    pub fn new(metadata: Arc<dyn MetadataStore>, layout: WorkspaceLayout) -> StorageResult<Self> {
        layout
            .ensure()
            .map_err(|e| StorageFailure::Io(format!("创建工作区目录失败: {e}")))?;
        Ok(Self { metadata, layout })
    }

    /// 一次发布：写文件 + 置只读 + 登记元数据。
    fn publish(
        &self,
        file_name: &str,
        payload: &Payload<'_>,
        workspace_key: &str,
        collected_at: Option<Timestamp>,
        at: &Timestamp,
    ) -> StorageResult<RawRegistration> {
        let fingerprint = match payload {
            Payload::Path(path) => Fingerprint::of_file(path)?,
            Payload::Bytes(bytes) => Fingerprint::of_bytes(bytes),
        };

        // —— 第 2 步：去重。同内容不得产生第二份物理副本（§13.3 的版本语义在数据集侧）——
        if let Some(existing) = self.find_by_fingerprint(&fingerprint.sha256, workspace_key)? {
            let artifact = RawArtifact::from_row(&existing)?;
            return Ok(RawRegistration {
                asset_id: artifact.asset_id,
                fingerprint: artifact.fingerprint,
                relative_path: artifact.relative_path,
                size_bytes: artifact.size_bytes,
                deduplicated: true,
                mode: artifact.mode,
            });
        }

        let category = classify_category(file_name);
        let relative = self.reserve_relative_path(category, workspace_key, file_name);
        self.publish_to(
            &relative,
            payload,
            &fingerprint,
            workspace_key,
            collected_at,
            at,
        )
    }

    /// 发布到**指定**相对路径。与 [`Self::publish`] 的区别是它不做名字避让：
    /// 目标已存在且非空时直接 `ImmutableReject`。这条入口是崩溃后重跑导入时
    /// 「占位已被填过」的唯一防护，也是§4.2 禁令的可测试入口。
    ///
    /// `fingerprint` 由调用方传入：2 GB 的 HPROF 算两遍 SHA-256 是数十秒磁盘时间，
    /// 而这里只需要一遍（去重与写入共用同一结论）。
    fn publish_to(
        &self,
        relative: &str,
        payload: &Payload<'_>,
        fingerprint: &Fingerprint,
        workspace_key: &str,
        collected_at: Option<Timestamp>,
        at: &Timestamp,
    ) -> StorageResult<RawRegistration> {
        let file_name = Path::new(relative)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| relative.to_string());
        let absolute = self.layout.root().join(relative);
        let temp = self.write_temp(payload, fingerprint)?;

        // —— 第 4 步：独占预留最终路径 ——
        if let Some(parent) = absolute.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageFailure::Io(format!("创建 {} 失败: {e}", parent.display())))?;
        }
        let outcome: StorageResult<()> = match self.create_placeholder(&absolute) {
            Ok(()) => {
                // —— 第 5 步：确认占位仍为空后原子改名 ——
                let placeholder_len = std::fs::metadata(&absolute).map(|m| m.len()).unwrap_or(0);
                if placeholder_len != 0 {
                    std::fs::remove_file(&temp).ok();
                    Err(StorageFailure::ImmutableReject(format!(
                        "{relative} 在发布窗口内已存在 {placeholder_len} 字节内容，拒绝替换已发布原始文件"
                    )))?;
                }
                std::fs::rename(&temp, &absolute).map_err(|e| {
                    StorageFailure::Io(format!("发布 {} 失败: {e}", absolute.display()))
                })?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // 已存在：只有「上一次崩溃留下的 0 字节占位」可以继续，
                // 任何非空目标都是已发布资产 → 拒绝，绝不 rename 覆盖
                let existing_len = std::fs::metadata(&absolute).map(|m| m.len()).unwrap_or(1);
                if existing_len != 0 {
                    std::fs::remove_file(&temp).ok();
                    Err(StorageFailure::ImmutableReject(format!(
                        "raw 目标 {} 已存在（{existing_len} 字节），禁止覆盖；重复导入请走数据集新版本",
                        absolute.display()
                    )))?;
                }
                std::fs::rename(&temp, &absolute).map_err(|e| {
                    std::fs::remove_file(&temp).ok();
                    StorageFailure::Io(format!("发布 {} 失败: {e}", absolute.display()))
                })?;
                Ok(())
            }
            Err(error) => {
                std::fs::remove_file(&temp).ok();
                return Err(StorageFailure::Io(format!(
                    "预留 {} 失败: {error}",
                    absolute.display()
                )))?;
            }
        };
        outcome?;

        // —— 第 6 步：置只读并记录实际权限位 ——
        set_read_only(&absolute)?;
        let mode = mode_of(&absolute)?;

        let artifact = RawArtifact {
            asset_id: new_asset_id(),
            workspace_key: workspace_key.to_string(),
            file_name,
            relative_path: relative.to_string(),
            fingerprint: fingerprint.sha256.clone(),
            size_bytes: fingerprint.size_bytes,
            mode: mode.clone(),
            collected_at,
            registered_at: at.clone(),
            verified_at: Some(at.clone()),
            deduplicated_from: None,
        };
        self.register_rows(&artifact)?;

        Ok(RawRegistration {
            asset_id: artifact.asset_id,
            fingerprint: artifact.fingerprint,
            relative_path: artifact.relative_path,
            size_bytes: artifact.size_bytes,
            deduplicated: false,
            mode,
        })
    }

    /// 写临时文件并 fsync；返回临时路径。
    fn write_temp(
        &self,
        payload: &Payload<'_>,
        fingerprint: &Fingerprint,
    ) -> StorageResult<PathBuf> {
        let temp = self.layout.temp().join(format!(
            "raw-{}-{}.part",
            fingerprint.size_bytes,
            uuid_now()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| {
                StorageFailure::Io(format!("创建临时文件 {} 失败: {e}", temp.display()))
            })?;
        let written = match payload {
            Payload::Path(source) => {
                let bytes = std::fs::read(source)
                    .map_err(|e| StorageFailure::Io(format!("读取源文件失败: {e}")))?;
                file.write_all(&bytes)
                    .map_err(|e| StorageFailure::Io(format!("写临时文件失败: {e}")))?;
                bytes.len() as u64
            }
            Payload::Bytes(bytes) => {
                file.write_all(bytes)
                    .map_err(|e| StorageFailure::Io(format!("写临时文件失败: {e}")))?;
                bytes.len() as u64
            }
        };
        file.sync_all()
            .map_err(|e| StorageFailure::Io(format!("fsync 失败: {e}")))?;
        drop(file);
        if written != fingerprint.size_bytes {
            std::fs::remove_file(&temp).ok();
            return Err(StorageFailure::Integrity(
                IntegrityTarget::FileHash,
                format!(
                    "写入 {written} 字节但指纹声明 {} 字节",
                    fingerprint.size_bytes
                ),
            )
            .into_storage("raw.publish"));
        }
        Ok(temp)
    }

    fn create_placeholder(&self, path: &Path) -> std::io::Result<()> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(drop)
    }

    /// 同名但内容不同 → 追加版本号，保证「重复导入产生新版本而非覆盖」。
    fn reserve_relative_path(
        &self,
        category: &str,
        workspace_key: &str,
        file_name: &str,
    ) -> String {
        let stem = Path::new(file_name)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "artifact".to_string());
        let extension = Path::new(file_name)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        let base = format!("raw/{category}/{workspace_key}");
        for version in 1..=u32::MAX {
            let candidate_name = if version == 1 {
                file_name.to_string()
            } else {
                format!("{stem}-v{version}{extension}")
            };
            let candidate = format!("{base}/{candidate_name}");
            if !self.layout.root().join(&candidate).exists() {
                return candidate;
            }
        }
        // 40 亿个版本不可能用尽；真到了这里也必须给个可诊断的名字
        let token = uuid_now();
        format!("{base}/{stem}-overflow-{token}{extension}")
    }

    fn register_rows(&self, artifact: &RawArtifact) -> StorageResult<()> {
        let mut asset = EntityRow::new("data_asset", artifact.asset_id.clone());
        asset.set("asset_type", FieldValue::Text("RAW".to_string()));
        asset.set(
            "storage_uri",
            FieldValue::Text(artifact.relative_path.clone()),
        );
        asset.set("checksum", FieldValue::Text(artifact.fingerprint.clone()));
        asset.set(
            "size_bytes",
            FieldValue::Integer(artifact.size_bytes as i64),
        );
        asset.set("mutable", FieldValue::boolean(false));
        asset.set("artifact_role", FieldValue::Text("raw".to_string()));
        asset.set(
            "workspace_id",
            FieldValue::Text(artifact.workspace_key.clone()),
        );
        asset.set(
            "created_at",
            FieldValue::Integer(artifact.registered_at.unix_millis().unwrap_or(0)),
        );
        asset.set(
            "updated_at",
            FieldValue::Integer(artifact.registered_at.unix_millis().unwrap_or(0)),
        );
        self.metadata
            .put_many(&[artifact.to_row(), asset])
            .map(|_| ())
    }

    fn row_of(&self, asset_id: &str) -> StorageResult<EntityRow> {
        self.metadata.get("raw_artifact", asset_id)?.ok_or_else(|| {
            StorageFailure::NotFound(format!("raw 资产 {asset_id} 未登记")).into_storage("raw.get")
        })
    }

    fn find_by_fingerprint(
        &self,
        fingerprint: &str,
        workspace_key: &str,
    ) -> StorageResult<Option<EntityRow>> {
        let query = crate::traits::EntityQuery::new("raw_artifact")
            .with_filter(crate::traits::ColumnFilter::text(
                "fingerprint",
                fingerprint,
            ))
            .with_filter(crate::traits::ColumnFilter::text(
                "workspace_key",
                workspace_key,
            ));
        let page = self.metadata.query(&query)?;
        Ok(page.items.into_iter().next())
    }

    /// 内部读取：路径必须在 raw/ 之下且不是符号链接（§19.1）。
    fn artifact_path(&self, artifact: &RawArtifact) -> StorageResult<PathBuf> {
        let path = artifact.path_under(self.layout.root());
        if !self.layout.contains(&path) {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::Reference,
                format!("登记的 raw 路径越出工作区: {}", path.display()),
            )
            .into_storage("raw.path"));
        }
        if !self.layout.contains_existing(&path) {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::Reference,
                format!("登记的 raw 路径经由符号链接: {}", path.display()),
            )
            .into_storage("raw.path"));
        }
        Ok(path)
    }
}

/// 载荷来源。
enum Payload<'a> {
    Path(&'a Path),
    Bytes(&'a [u8]),
}

/// 取一个 UUIDv7 简写形态（时间有序，便于按登记顺序排查）。
fn uuid_now() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

/// 资产主键：`raw-<UUIDv7>`。刻意不含文件名——文件名可能带路径分隔符与用户数据。
fn new_asset_id() -> String {
    format!("raw-{}", uuid_now())
}

impl RawStore for RawFileStore {
    fn register(
        &self,
        source_path: &str,
        workspace_id: WorkspaceId,
        at: Timestamp,
    ) -> StorageResult<RawRegistration> {
        let path = Path::new(source_path);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .ok_or_else(|| StorageFailure::Io(format!("源路径 {} 没有文件名", path.display())))?;
        self.publish(
            &file_name,
            &Payload::Path(path),
            &workspace_key(&workspace_id),
            None,
            &at,
        )
    }

    fn register_bytes(
        &self,
        file_name: &str,
        bytes: &[u8],
        workspace_id: WorkspaceId,
        at: Timestamp,
    ) -> StorageResult<RawRegistration> {
        self.publish(
            file_name,
            &Payload::Bytes(bytes),
            &workspace_key(&workspace_id),
            None,
            &at,
        )
    }

    fn verify(&self, asset_id: &str) -> StorageResult<IntegrityState> {
        let row = self.row_of(asset_id)?;
        let artifact = RawArtifact::from_row(&row)?;
        let outcome = ChecksumVerifier::verify(&artifact, self.layout.root(), Timestamp::now());
        // 校验结论要落库：否则 doctor 每次看到的都是「从未校验过」的资产。
        // mode 同步为实际读到的权限位，避免库里存着一个已经过期的旧值。
        let mut updated = artifact.clone();
        updated.verified_at = Some(outcome.checked_at.clone());
        if let Ok(mode) = mode_of(&artifact.path_under(self.layout.root())) {
            updated.mode = mode;
        }
        self.register_rows(&updated)?;
        Ok(outcome.state)
    }

    fn read(&self, asset_id: &str) -> StorageResult<Vec<u8>> {
        let row = self.row_of(asset_id)?;
        let artifact = RawArtifact::from_row(&row)?;
        let path = self.artifact_path(&artifact)?;
        let bytes = std::fs::read(&path)
            .map_err(|e| StorageFailure::Io(format!("读取 {} 失败: {e}", path.display())))?;
        // §17.3「禁止将损坏数据当成完整数据分析」：读出即校验，不符就是错误而不是脏数据
        if !ChecksumVerifier::verify_content(&artifact.fingerprint, &bytes)? {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::FileHash,
                format!("raw 资产 {asset_id} 内容与登记指纹不符，拒绝交付"),
            )
            .into_storage("raw.read"));
        }
        Ok(bytes)
    }

    fn list(&self, workspace_id: WorkspaceId) -> StorageResult<Vec<String>> {
        let query = crate::traits::EntityQuery::new("raw_artifact").with_filter(
            crate::traits::ColumnFilter::text("workspace_key", workspace_key(&workspace_id)),
        );
        let page = self.metadata.query(&query)?;
        Ok(page
            .items
            .iter()
            .filter_map(|row| row.text("relative_path").map(str::to_string))
            .collect())
    }

    fn exists_with_fingerprint(&self, fingerprint: &str) -> StorageResult<Option<String>> {
        let query = crate::traits::EntityQuery::new("raw_artifact")
            .with_filter(crate::traits::ColumnFilter::text(
                "fingerprint",
                fingerprint,
            ))
            .with_projection(&["id"]);
        let page = self.metadata.query(&query)?;
        Ok(page
            .items
            .first()
            .and_then(|row| row.id().map(str::to_string)))
    }

    fn remove(&self, asset_id: &str, evidence_chain_is_empty: bool) -> StorageResult<bool> {
        if !evidence_chain_is_empty {
            Err(StorageFailure::Conflict(format!(
                "raw 资产 {asset_id} 的证据链非空，删除会使既有结论不可复核（§4.2/§25.3）"
            )))?;
        }
        let row = self.row_of(asset_id)?;
        let artifact = RawArtifact::from_row(&row)?;
        let path = self.artifact_path(&artifact)?;
        if path.exists() {
            crate::raw::artifact::clear_read_only(&path)?;
            std::fs::remove_file(&path)
                .map_err(|e| StorageFailure::Io(format!("删除 {} 失败: {e}", path.display())))?;
        }
        self.metadata.delete("raw_artifact", asset_id)?;
        self.metadata.delete("data_asset", asset_id)?;
        Ok(true)
    }
}

/// `WorkspaceId` → 目录名（十六进制无连字符，避免 ID 里的 `-` 影响路径匹配）。
fn workspace_key(workspace_id: &WorkspaceId) -> String {
    workspace_id.to_string().replace('-', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 替身仓储：raw 层不得依赖 SQLite 后端（§20.2），测试里用内存表即可。
    #[derive(Default)]
    struct MemoryStore {
        rows: std::sync::Mutex<Vec<EntityRow>>,
    }

    impl MemoryStore {
        fn snapshot(&self) -> Vec<EntityRow> {
            self.rows.lock().unwrap().clone()
        }
    }

    use crate::traits::EntityQuery;

    impl MetadataStore for MemoryStore {
        fn put(&self, row: &EntityRow) -> StorageResult<()> {
            let mut rows = self.rows.lock().unwrap();
            rows.retain(|r| !(r.table == row.table && r.id() == row.id()));
            rows.push(row.clone());
            Ok(())
        }
        fn put_many(&self, rows: &[EntityRow]) -> StorageResult<u64> {
            for row in rows {
                self.put(row)?;
            }
            Ok(rows.len() as u64)
        }
        fn get(&self, table: &str, id: &str) -> StorageResult<Option<EntityRow>> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .find(|r| r.table == table && r.id() == Some(id))
                .cloned())
        }
        fn delete(&self, table: &str, id: &str) -> StorageResult<bool> {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|r| !(r.table == table && r.id() == Some(id)));
            Ok(rows.len() < before)
        }
        fn query(&self, query: &EntityQuery) -> StorageResult<jpa_kernel::Page<EntityRow>> {
            let rows: Vec<EntityRow> = self
                .rows
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.table == query.table)
                .filter(|r| {
                    query.filters.iter().all(|f| match &f.op {
                        crate::traits::FilterOp::Eq(value) => {
                            r.get(&f.column).is_some_and(|stored| *stored == *value)
                        }
                        _ => true,
                    })
                })
                .cloned()
                .collect();
            let total = rows.len() as u64;
            Ok(jpa_kernel::Page::new(rows, query.page, Some(total), false))
        }
        fn count(&self, table: &str) -> StorageResult<u64> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.table == table)
                .count() as u64)
        }
        fn with_transaction(
            &self,
            work: &mut dyn FnMut(&mut dyn crate::traits::WriteTx) -> StorageResult<()>,
        ) -> StorageResult<()> {
            struct NoTx;
            impl crate::traits::WriteTx for NoTx {
                fn put(
                    &mut self,
                    _t: &str,
                    _f: &std::collections::BTreeMap<String, FieldValue>,
                ) -> StorageResult<()> {
                    Ok(())
                }
                fn delete(&mut self, _t: &str, _i: &str) -> StorageResult<bool> {
                    Ok(false)
                }
                fn get(&mut self, _t: &str, _i: &str) -> StorageResult<Option<EntityRow>> {
                    Ok(None)
                }
                fn count(&mut self, _t: &str) -> StorageResult<u64> {
                    Ok(0)
                }
            }
            work(&mut NoTx)
        }
    }

    fn store(tag: &str) -> (RawFileStore, Arc<MemoryStore>, PathBuf) {
        let root = std::env::temp_dir().join(format!("jpa-raw-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = WorkspaceLayout::new(root.clone());
        let memory = Arc::new(MemoryStore::default());
        (
            RawFileStore::new(memory.clone(), layout).unwrap(),
            memory,
            root,
        )
    }

    fn ws() -> WorkspaceId {
        WorkspaceId::parse("0196a1b2-c3d4-7000-8000-abcdef000001").unwrap()
    }

    #[test]
    fn ingest_lands_in_category_dir_and_is_readonly() {
        let (store, _memory, root) = store("layout");
        let registration = store
            .register_bytes(
                "app.jfr",
                b"JFR HEADER BYTES",
                ws(),
                Timestamp::from_unix_millis(10),
            )
            .unwrap();
        assert_eq!(
            registration.relative_path,
            "raw/file/<ws>/app.jfr".replace("<ws>", &workspace_key(&ws()))
        );
        assert!(registration.fingerprint.starts_with("sha256:"));
        assert!(!registration.deduplicated);
        assert_eq!(registration.mode, "0444", "发布后必须无写位");
        assert!(root.join(&registration.relative_path).exists());
        let written = std::fs::write(root.join(&registration.relative_path), b"override")
            .expect_err("只读位必须挡住覆写");
        assert!(written.kind() == std::io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn same_content_imports_once_and_reports_dedup() {
        let (store, memory, root) = store("dedup");
        let first = store
            .register_bytes("a.bin", b"payload", ws(), Timestamp::from_unix_millis(11))
            .unwrap();
        let second = store
            .register_bytes("b.bin", b"payload", ws(), Timestamp::from_unix_millis(12))
            .unwrap();
        assert_eq!(first.asset_id, second.asset_id, "同内容必须命中同一资产");
        assert!(second.deduplicated);
        assert_eq!(
            memory
                .snapshot()
                .iter()
                .filter(|r| r.table == "raw_artifact")
                .count(),
            1,
            "去重不得产生第二条登记"
        );
        assert_eq!(store.list(ws()).unwrap().len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn same_name_different_content_gets_a_new_version_path() {
        let (store, _memory, root) = store("version");
        let first = store
            .register_bytes("app.jfr", b"first", ws(), Timestamp::from_unix_millis(13))
            .unwrap();
        let second = store
            .register_bytes("app.jfr", b"second", ws(), Timestamp::from_unix_millis(14))
            .unwrap();
        assert_ne!(
            first.relative_path, second.relative_path,
            "同名不同内容必须另起版本"
        );
        assert_ne!(first.fingerprint, second.fingerprint);
        assert_eq!(
            store.read(&first.asset_id).unwrap(),
            b"first",
            "旧版本内容必须不变"
        );
        assert_eq!(
            second.relative_path.rsplit('/').next().unwrap(),
            "app-v2.jfr"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn category_is_derived_from_extension() {
        assert_eq!(classify_category("x.jfr"), "file");
        assert_eq!(classify_category("dump.hprof"), "collected");
        assert_eq!(classify_category("gc.log"), "stream");
        assert_eq!(classify_category("jfr.json"), "external");
        assert_eq!(classify_category("unknown.ext"), "file");
        assert!(crate::layout::RAW_CATEGORY_DIRS.contains(&classify_category("whatever")));
    }

    #[test]
    fn verify_reports_tampering_and_read_refuses_corrupt_content() {
        let (store, _memory, root) = store("verify");
        let registration = store
            .register_bytes(
                "app.jfr",
                b"original",
                ws(),
                Timestamp::from_unix_millis(15),
            )
            .unwrap();
        assert_eq!(
            store.verify(&registration.asset_id).unwrap(),
            IntegrityState::Valid
        );
        let path = root.join(&registration.relative_path);
        crate::raw::artifact::clear_read_only(&path).unwrap();
        std::fs::write(&path, b"originaX").unwrap();
        set_read_only(&path).unwrap();
        assert_eq!(
            store.verify(&registration.asset_id).unwrap(),
            IntegrityState::Invalid
        );
        let error = store
            .read(&registration.asset_id)
            .expect_err("内容不符时不得交付字节");
        assert!(matches!(
            error.failure,
            StorageFailure::Integrity(IntegrityTarget::FileHash, _)
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn publishing_to_an_existing_relative_path_is_rejected() {
        // §4.2 禁令的直接证据：同一相对路径的二次发布不会改变已落位内容
        let (store, _memory, root) = store("reject");
        let first = store
            .publish_to(
                "raw/file/ws/app.jfr",
                &Payload::Bytes(b"first"),
                &Fingerprint::of_bytes(b"first"),
                "ws",
                None,
                &Timestamp::from_unix_millis(17),
            )
            .unwrap();
        let error = store
            .publish_to(
                "raw/file/ws/app.jfr",
                &Payload::Bytes(b"second"),
                &Fingerprint::of_bytes(b"second"),
                "ws",
                None,
                &Timestamp::from_unix_millis(18),
            )
            .expect_err("同路径二次发布必须被拒");
        assert!(matches!(error.failure, StorageFailure::ImmutableReject(_)));
        assert_eq!(
            std::fs::read(root.join(&first.relative_path)).unwrap(),
            b"first",
            "被拒的发布不得留下任何字节改动"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn remove_requires_empty_evidence_chain() {
        let (store, memory, root) = store("remove");
        let registration = store
            .register_bytes("app.jfr", b"data", ws(), Timestamp::from_unix_millis(16))
            .unwrap();
        let error = store
            .remove(&registration.asset_id, false)
            .expect_err("有证据链时禁止删除");
        assert!(matches!(error.failure, StorageFailure::Conflict(_)));
        assert!(root.join(&registration.relative_path).exists());
        assert!(store.remove(&registration.asset_id, true).unwrap());
        assert!(!root.join(&registration.relative_path).exists());
        assert_eq!(memory.count("raw_artifact").unwrap(), 0);
        assert_eq!(memory.count("data_asset").unwrap(), 0);
        std::fs::remove_dir_all(&root).ok();
    }
}
