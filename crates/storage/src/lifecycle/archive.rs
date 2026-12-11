//! 归档（§15.1 `ARCHIVED` 阶段 + §15.2「归档不删文件」）。
//!
//! ## 归档在本层意味着什么
//!
//! §15.2 只说归档时「文件不删」，但没说归档后**凭什么还能说清**这些文件属于谁。
//! 如果只把状态改成 `ARCHIVED`，一旦数据集行被后续清理删掉（§15.4 的两步删除），
//! 磁盘上的文件就成了「有内容、无出处」的孤立文件——恢复流程只能回收它。
//!
//! 因此本模块在状态跳转**之前**写一份侧车清单到 `archive/`：它是数据集清单的
//! 不可变副本，带归档时间，使归档数据在元数据行消失后仍能自证「我曾是哪个数据集的
//! 第几版、由哪些文件构成」。这与 §11.6「Manifest 是唯一可靠提交点」同源。
//!
//! ## 不做的事
//!
//! - 不把文件搬到冷存储（§15.2 未要求，且移动会破坏清单里的相对路径，代价远大于收益）；
//! - 不删除任何文件（那是 [`cleanup`](super::cleanup) 的职责）；
//! - 不改状态（状态跳转由 [`DatasetStore::set_state`](crate::traits::DatasetStore) 完成，
//!   本层只提供跳转前应当留下的证据）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use jpa_kernel::{DatasetId, Timestamp};

use crate::dataset::{DatasetRecord, DatasetState};
use crate::error::{StorageFailure, StorageResult};
use crate::layout::WorkspaceLayout;
use crate::manifest::{DatasetFileEntry, DatasetManifest};

/// 侧车清单文件名后缀。
pub const SIDECAR_SUFFIX: &str = "json";

/// 侧车清单文件名：`{dataset_id}-v{version}.{SIDECAR_SUFFIX}`。
///
/// 带版本号是因为 §13.3 允许同一数据集多个版本共存，归档其中一版时不能覆盖
/// 另一版的证据。
pub fn sidecar_name(dataset_id: &DatasetId, version: u64) -> String {
    format!("{dataset_id}-v{version}.{SIDECAR_SUFFIX}")
}

/// 归档侧车清单（数据集清单 + 归档动作本身的事实）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveSidecar {
    /// 数据集
    pub dataset_id: DatasetId,
    /// 归档的数据集版本
    pub version: u64,
    /// Schema 标识
    pub schema_id: String,
    /// 文件清单（与数据集清单逐条一致）
    pub files: Vec<DatasetFileEntry>,
    /// 记录数
    pub record_count: u64,
    /// 清单创建时间
    pub manifest_created_at: Timestamp,
    /// 归档时间
    pub archived_at: Timestamp,
}

impl ArchiveSidecar {
    /// 由数据集清单派生。
    pub fn of(manifest: &DatasetManifest, archived_at: Timestamp) -> Self {
        Self {
            dataset_id: manifest.dataset_id,
            version: manifest.version,
            schema_id: manifest.schema_id.clone(),
            files: manifest.files.clone(),
            record_count: manifest.record_count,
            manifest_created_at: manifest.created_at.clone(),
            archived_at,
        }
    }

    /// 侧车内的文件是否都还在盘上（归档后被人手删是常见事故）。
    pub fn verify(&self, root: &Path) -> ArchiveVerify {
        let mut missing = Vec::new();
        let mut size_mismatch = Vec::new();
        for entry in &self.files {
            let path = root.join(&entry.relative_path);
            match std::fs::metadata(&path) {
                Ok(meta) if meta.len() != entry.size_bytes => {
                    size_mismatch.push(entry.relative_path.clone())
                }
                Ok(_) => {}
                Err(_) => missing.push(entry.relative_path.clone()),
            }
        }
        ArchiveVerify {
            files: self.files.len() as u64,
            missing,
            size_mismatch,
        }
    }
}

/// 侧车校验结论。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArchiveVerify {
    /// 清单内文件数
    pub files: u64,
    /// 已不存在的文件
    pub missing: Vec<String>,
    /// 大小与清单不符的文件
    pub size_mismatch: Vec<String>,
}

impl ArchiveVerify {
    /// 归档内容是否完好。
    pub fn is_intact(&self) -> bool {
        self.missing.is_empty() && self.size_mismatch.is_empty()
    }
}

/// 该数据集当前是否允许进入归档（§15.1 的 `ARCHIVED` 只接「已存在数据」的状态）。
pub fn is_eligible(record: &DatasetRecord) -> bool {
    match record.state {
        DatasetState::Ready | DatasetState::Partial | DatasetState::Corrupted => {
            // 没有清单的归档等于把文件交给一个不记得自己有什么的地方
            record.manifest.is_some()
        }
        DatasetState::Created | DatasetState::Ingesting => false,
        DatasetState::Archived | DatasetState::Deleted => false,
    }
}

/// 写侧车清单，返回其路径。
///
/// 已存在同版本侧车时**不覆盖**而直接复用：归档证据必须单调累积，
/// 二次归档（例如审计补录）不得改写上一次的结论。
pub fn write_archive_manifest(
    layout: &WorkspaceLayout,
    manifest: &DatasetManifest,
    archived_at: &Timestamp,
) -> StorageResult<PathBuf> {
    let dir = layout.archive();
    std::fs::create_dir_all(&dir)
        .map_err(|e| StorageFailure::Io(format!("创建归档目录失败: {e}")))?;
    let path = dir.join(sidecar_name(&manifest.dataset_id, manifest.version));
    if path.exists() {
        return Ok(path);
    }
    let sidecar = ArchiveSidecar::of(manifest, archived_at.clone());
    let payload = serde_json::to_vec_pretty(&sidecar)
        .map_err(|e| StorageFailure::Io(format!("序列化侧车清单失败: {e}")))?;
    // 独占创建：并发归档同一版本时后到者读到已存在即复用，不出现半写文件
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                StorageFailure::Io(format!("侧车清单并发写入: {e}"))
            } else {
                StorageFailure::Io(format!("写入侧车清单失败: {e}"))
            }
        })?;
    use std::io::Write;
    file.write_all(&payload)
        .and_then(|()| file.sync_all())
        .map_err(|e| StorageFailure::Io(format!("侧车清单落盘失败: {e}")))?;
    Ok(path)
}

/// 读取指定版本的侧车清单。
pub fn read_archive_manifest(
    layout: &WorkspaceLayout,
    dataset_id: &DatasetId,
    version: u64,
) -> StorageResult<Option<ArchiveSidecar>> {
    let path = layout.archive().join(sidecar_name(dataset_id, version));
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| StorageFailure::Io(format!("读取侧车清单失败: {e}")))?;
    let sidecar: ArchiveSidecar = serde_json::from_str(&text).map_err(|e| {
        StorageFailure::Io(format!("侧车清单不是合法 JSON: {e}")).into_storage("archive.read")
    })?;
    Ok(Some(sidecar))
}

/// 列出归档目录内全部侧车清单（不解析内容，供 doctor 统计）。
pub fn list_sidecars(layout: &WorkspaceLayout) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(layout.archive()) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some(SIDECAR_SUFFIX) {
            out.push(path);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::DatasetFileEntry;
    use jpa_kernel::{ClockDomainId, RawUnit, TimeScale};

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_raw(
            millis,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn layout(tag: &str) -> WorkspaceLayout {
        let dir = std::env::temp_dir().join(format!("jpa-archive-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(dir);
        layout.ensure().unwrap();
        layout
    }

    fn manifest(id: DatasetId) -> DatasetManifest {
        let mut manifest = DatasetManifest::new(id, 1, "schema-v1", ts(1));
        manifest.push_file(DatasetFileEntry::columnar(
            "datasets/a.col",
            5,
            7,
            "sha256:aa",
        ));
        manifest
    }

    #[test]
    fn sidecar_round_trips_and_records_archive_time() {
        let layout = layout("roundtrip");
        let id = DatasetId::new();
        let manifest = manifest(id);
        let path = write_archive_manifest(&layout, &manifest, &ts(99)).unwrap();
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            sidecar_name(&id, 1)
        );
        let read = read_archive_manifest(&layout, &id, 1)
            .unwrap()
            .expect("侧车必须可读回");
        assert_eq!(read.dataset_id, id);
        assert_eq!(read.version, 1);
        assert_eq!(read.schema_id, "schema-v1");
        assert_eq!(read.record_count, 5);
        assert_eq!(read.archived_at, ts(99));
        assert_eq!(read.files.len(), 1);
        assert_eq!(read.manifest_created_at, ts(1));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn rewriting_the_same_version_never_clobbers_the_first_evidence() {
        let layout = layout("noclobber");
        let id = DatasetId::new();
        let manifest = manifest(id);
        let first = write_archive_manifest(&layout, &manifest, &ts(10)).unwrap();
        let second = write_archive_manifest(&layout, &manifest, &ts(20)).unwrap();
        assert_eq!(first, second, "同版本复用同一路径");
        assert_eq!(
            read_archive_manifest(&layout, &id, 1)
                .unwrap()
                .unwrap()
                .archived_at,
            ts(10),
            "二次归档不得改写上一次的归档时间"
        );
        // 新版本另起一份证据
        let next = manifest.next_version(ts(30));
        write_archive_manifest(&layout, &next, &ts(30)).unwrap();
        assert_eq!(list_sidecars(&layout).len(), 2);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn verify_detects_deleted_and_truncated_archive_files() {
        let layout = layout("verify");
        let id = DatasetId::new();
        let manifest = manifest(id);
        std::fs::create_dir_all(layout.datasets()).unwrap();
        let file = layout.root().join("datasets/a.col");
        std::fs::write(&file, b"payload").unwrap();
        let sidecar = ArchiveSidecar::of(&manifest, ts(5));
        assert!(sidecar.verify(layout.root()).is_intact());

        // 被截断
        std::fs::write(&file, b"pay").unwrap();
        let verdict = sidecar.verify(layout.root());
        assert!(!verdict.is_intact());
        assert_eq!(verdict.size_mismatch, vec!["datasets/a.col".to_string()]);
        assert!(verdict.missing.is_empty());

        // 被删除
        std::fs::remove_file(&file).unwrap();
        let verdict = sidecar.verify(layout.root());
        assert_eq!(verdict.missing, vec!["datasets/a.col".to_string()]);
        assert_eq!(verdict.files, 1);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn eligibility_follows_the_state_machine() {
        let id = DatasetId::new();
        let mut record = crate::dataset::DatasetRecord::created(
            id,
            jpa_kernel::WorkspaceId::new(),
            crate::dataset::DatasetType::Profile,
            1,
            ts(0),
        );
        assert!(!is_eligible(&record), "CREATED 还没有数据，无内容可归档");
        record.manifest = Some(manifest(id));
        assert!(!is_eligible(&record), "CREATED 即使有清单也不是归档候选");
        for state in [
            DatasetState::Ready,
            DatasetState::Partial,
            DatasetState::Corrupted,
        ] {
            record.state = state;
            assert!(is_eligible(&record), "{state:?} 应可归档");
        }
        record.state = DatasetState::Archived;
        assert!(!is_eligible(&record), "重复归档无意义");
        record.state = DatasetState::Deleted;
        assert!(!is_eligible(&record), "已删除不再归档");
        // 有状态但没清单：归档必须能列出文件
        record.state = DatasetState::Ready;
        record.manifest = None;
        assert!(!is_eligible(&record), "无清单不得归档，否则文件失去出处");
    }
}
