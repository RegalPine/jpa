//! Manifest：跨存储的提交点（JPA-07-005 §11.6、§11.5、§13.1）。
//!
//! ## 为什么 Manifest 是一等结构而不是一个 JSON 字段
//!
//! SQLite 与列式文件之间没有统一 ACID 事务（§11.5 原文）。唯一的可靠提交点只能是
//! 「一份自描述、可校验、原子的文件清单」：数据库里存的指针坏了还能从 Manifest 重建，
//! 反之则不行。因此本模块承担三件事：
//!
//! 1. **文件级事实**：每条记录带相对路径、记录数、字节数、SHA-256、分区键；
//! 2. **自校验**：[`DatasetManifest::verify`] 把 §17.1 的 Manifest 校验与 Record Count
//!    校验合成一个可判定结果，不返回 bool（要知道**哪一项**不符才能定位）；
//! 3. **版本化**：每次提交产生新 `version`，旧版本保留，使 §13.4 的快照可回溯。
//!
//! **登记偏差**：§11.6 的示例用 `dataset_id: String` 与 `created_at: i64`，本实现改用
//! kernel 的强类型 [`DatasetId`] / [`Timestamp`]（与计划 §0「类型 ID」裁定一致），
//! 序列化后仍是字符串与整数，对外 JSON 形状不变。

use serde::{Deserialize, Serialize};

use jpa_kernel::{DatasetId, Timestamp};

use crate::error::{IntegrityTarget, StorageFailure, StorageResult};

/// 清单里一条文件记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetFileEntry {
    /// 相对工作区根目录的路径（不得是绝对路径，见 [`DatasetFileEntry::is_relative`]）
    pub relative_path: String,
    /// 该文件的记录数
    pub record_count: u64,
    /// 该文件的字节数
    pub size_bytes: u64,
    /// 内容指纹，形如 `sha256:<64 hex>`
    pub checksum: String,
    /// 文件类别
    pub kind: DatasetFileKind,
    /// 分区键（§8.2，如 `{"jvm_instance_id": "..."}`；未分区时为空）
    pub partition: Vec<(String, String)>,
    /// 块数（§8.3 row-group 等价物；非列式文件为 0）
    pub block_count: u32,
    /// 该文件覆盖的时间范围（Unix 毫秒；无时间维度的文件为 None）
    pub time_range: Option<(i64, i64)>,
}

/// 清单文件类别（对应 §4.1 五层里落在磁盘上的三类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DatasetFileKind {
    /// 原始文件（不可变层）
    Raw,
    /// 列式数据文件
    Columnar,
    /// 可重建索引
    Index,
    /// 派生产物（报告、导出）
    Artifact,
}

impl DatasetFileKind {
    /// 全部取值。
    pub const ALL: [DatasetFileKind; 4] = [
        DatasetFileKind::Raw,
        DatasetFileKind::Columnar,
        DatasetFileKind::Index,
        DatasetFileKind::Artifact,
    ];

    /// 数据库标签。
    pub const fn label(self) -> &'static str {
        match self {
            DatasetFileKind::Raw => "RAW",
            DatasetFileKind::Columnar => "COLUMNAR",
            DatasetFileKind::Index => "INDEX",
            DatasetFileKind::Artifact => "ARTIFACT",
        }
    }

    /// 该类别是否可重建（§15.2「索引：可重建，按需保留」）。
    ///
    /// 可重建意味着清理时可直接删、缺失时不必把数据集标损坏。
    pub const fn is_rebuildable(self) -> bool {
        matches!(self, DatasetFileKind::Index)
    }

    /// 该类别是否受不可变约束保护（§4.2「原始文件不得因标准化或分析而被覆盖」）。
    pub const fn is_immutable(self) -> bool {
        matches!(self, DatasetFileKind::Raw)
    }
}

impl DatasetFileEntry {
    /// 列式数据文件。
    pub fn columnar(
        relative_path: impl Into<String>,
        record_count: u64,
        size_bytes: u64,
        checksum: impl Into<String>,
    ) -> Self {
        Self {
            relative_path: relative_path.into(),
            record_count,
            size_bytes,
            checksum: checksum.into(),
            kind: DatasetFileKind::Columnar,
            partition: Vec::new(),
            block_count: 0,
            time_range: None,
        }
    }

    /// 原始文件。
    pub fn raw(
        relative_path: impl Into<String>,
        size_bytes: u64,
        checksum: impl Into<String>,
    ) -> Self {
        Self {
            relative_path: relative_path.into(),
            record_count: 0,
            size_bytes,
            checksum: checksum.into(),
            kind: DatasetFileKind::Raw,
            partition: Vec::new(),
            block_count: 0,
            time_range: None,
        }
    }

    /// 该条目是否使用相对路径。
    ///
    /// 绝对路径会让备份恢复后清单全部失效（§16.3 的恢复流程在第 3 步就要校验这点），
    /// 也会把工作区搬到别的机器时泄露用户主目录。
    pub fn is_relative(&self) -> bool {
        let path = self.relative_path.as_str();
        !path.starts_with('/') && !path.starts_with('\\') && !path.contains("..")
    }

    /// 指纹是否具备算法前缀（无前缀的裸 hex 无法在换算法后判定新旧记录）。
    pub fn checksum_has_algorithm(&self) -> bool {
        self.checksum.contains(':')
    }
}

/// 数据集清单（§11.6 六字段 + 校验所需的派生信息）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetManifest {
    /// 所属数据集
    pub dataset_id: DatasetId,
    /// 数据集版本（与 §13.3 的 dataset_version 同轴）
    pub version: u64,
    /// Schema 标识（列式文件的写入侧 schema 指纹）
    pub schema_id: String,
    /// 文件清单
    pub files: Vec<DatasetFileEntry>,
    /// 记录总数（应等于各文件之和）
    pub record_count: u64,
    /// 创建时间
    pub created_at: Timestamp,
}

/// 清单自校验结果（§17.1 的 Manifest / Record Count 两类校验合并呈现）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestVerdict {
    /// 全部通过
    Consistent,
    /// 具体不符项
    Inconsistent(Vec<ManifestIssue>),
}

impl ManifestVerdict {
    /// 是否一致。
    pub const fn is_consistent(&self) -> bool {
        matches!(self, ManifestVerdict::Consistent)
    }

    /// 是否存在「必须把数据集标损坏」的不符项（§17.3）。
    pub fn corrupts_dataset(&self) -> bool {
        match self {
            ManifestVerdict::Consistent => false,
            ManifestVerdict::Inconsistent(issues) => {
                issues.iter().any(|issue| issue.corrupts_dataset())
            }
        }
    }
}

/// 清单不符项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestIssue {
    /// 声明记录数与文件之和不符（声明值, 实际和）
    RecordCountMismatch {
        /// 清单声明的记录数
        declared: u64,
        /// 各文件记录数之和
        summed: u64,
    },
    /// 同一相对路径出现两次
    DuplicatePath(String),
    /// 使用了绝对路径或含 `..`
    NonRelativePath(String),
    /// 缺少算法前缀的指纹
    WeakChecksum(String),
    /// 完全没有数据文件
    NoDataFiles,
    /// 存在 0 字节数据文件
    EmptyFile(String),
}

impl ManifestIssue {
    /// 该问题对应的 §17.1 校验项。
    pub const fn target(&self) -> IntegrityTarget {
        match self {
            ManifestIssue::RecordCountMismatch { .. } => IntegrityTarget::RecordCount,
            ManifestIssue::DuplicatePath(_)
            | ManifestIssue::NonRelativePath(_)
            | ManifestIssue::NoDataFiles
            | ManifestIssue::EmptyFile(_) => IntegrityTarget::Manifest,
            ManifestIssue::WeakChecksum(_) => IntegrityTarget::FileHash,
        }
    }

    /// 是否属于无法靠重建索引挽回的数据本体问题。
    pub fn corrupts_dataset(&self) -> bool {
        self.target().corrupts_dataset()
    }
}

impl DatasetManifest {
    /// 空清单起手。
    pub fn new(
        dataset_id: DatasetId,
        version: u64,
        schema_id: impl Into<String>,
        created_at: Timestamp,
    ) -> Self {
        Self {
            dataset_id,
            version,
            schema_id: schema_id.into(),
            files: Vec::new(),
            record_count: 0,
            created_at,
        }
    }

    /// 追加一个文件并重算记录数（保持 `record_count` 与文件之和一致）。
    pub fn push_file(&mut self, entry: DatasetFileEntry) {
        self.record_count += entry.record_count;
        self.files.push(entry);
    }

    /// 清单覆盖的字节总量。
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|entry| entry.size_bytes).sum()
    }

    /// 清单覆盖的数据文件（不含可重建索引与派生产物）。
    pub fn data_files(&self) -> impl Iterator<Item = &DatasetFileEntry> {
        self.files
            .iter()
            .filter(|entry| matches!(entry.kind, DatasetFileKind::Columnar | DatasetFileKind::Raw))
    }

    /// 自校验（不做任何 IO，纯清单内部一致性）。
    pub fn verify(&self) -> ManifestVerdict {
        let mut issues = Vec::new();

        let summed: u64 = self.files.iter().map(|entry| entry.record_count).sum();
        if summed != self.record_count {
            issues.push(ManifestIssue::RecordCountMismatch {
                declared: self.record_count,
                summed,
            });
        }

        let mut seen: Vec<&str> = self
            .files
            .iter()
            .map(|entry| entry.relative_path.as_str())
            .collect();
        let before = seen.len();
        seen.sort_unstable();
        seen.dedup();
        if seen.len() != before {
            // 找出具体的重复项，便于定位文件
            let mut logged = false;
            let mut paths: Vec<&str> = self
                .files
                .iter()
                .map(|e| e.relative_path.as_str())
                .collect();
            paths.sort_unstable();
            for pair in paths.windows(2) {
                if pair[0] == pair[1] && !logged {
                    issues.push(ManifestIssue::DuplicatePath(pair[0].to_string()));
                    logged = true;
                }
            }
        }

        for entry in &self.files {
            if !entry.is_relative() {
                issues.push(ManifestIssue::NonRelativePath(entry.relative_path.clone()));
            }
            if !entry.checksum_has_algorithm() {
                issues.push(ManifestIssue::WeakChecksum(entry.relative_path.clone()));
            }
            if entry.kind == DatasetFileKind::Columnar && entry.size_bytes == 0 {
                issues.push(ManifestIssue::EmptyFile(entry.relative_path.clone()));
            }
        }

        if self.data_files().next().is_none() && self.record_count > 0 {
            issues.push(ManifestIssue::NoDataFiles);
        }

        if issues.is_empty() {
            ManifestVerdict::Consistent
        } else {
            ManifestVerdict::Inconsistent(issues)
        }
    }

    /// 提交前的硬校验：不一致即返回错误，把「清单没对齐就写库」挡在 API 边界外。
    pub fn ensure_ready_to_commit(&self) -> StorageResult<()> {
        match self.verify() {
            ManifestVerdict::Consistent => Ok(()),
            ManifestVerdict::Inconsistent(issues) => Err(StorageFailure::Integrity(
                IntegrityTarget::Manifest,
                issues
                    .iter()
                    .map(|issue| format!("{issue:?}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
            .into_storage("manifest.ensure_ready_to_commit")),
        }
    }

    /// 派生下一版清单（§11.6「应支持版本化更新」）。
    ///
    /// 保留既有文件而不是原地改版本号：新版本必须能独立自证。
    pub fn next_version(&self, created_at: Timestamp) -> Self {
        Self {
            dataset_id: self.dataset_id,
            version: self.version + 1,
            schema_id: self.schema_id.clone(),
            files: self.files.clone(),
            record_count: self.record_count,
            created_at,
        }
    }

    /// 清单覆盖的时间跨度：各数据文件 `time_range` 的并集。
    ///
    /// 提交点需要它。若 commit 不带时间范围，数据集的 `time_start` / `time_end`
    /// 会停在「未知」上，§12.2 的时间范围查询只能退化为全扫——而块级 min/max
    /// 明明已经把范围算出来了，那是白白丢掉的证据。
    /// 只统计 `data_files()`：索引与产物文件不参与时间语义（§11.6）。
    pub fn time_span(&self) -> Option<(i64, i64)> {
        let mut span: Option<(i64, i64)> = None;
        for entry in self.data_files() {
            let Some((start, end)) = entry.time_range else {
                continue;
            };
            span = Some(match span {
                Some((low, high)) => (low.min(start), high.max(end)),
                None => (start, end),
            });
        }
        span
    }

    /// 清单指纹：对「文件相对路径 + 记录数 + 字节数 + 校验和」的规范串联取 SHA-256。
    ///
    /// 用途是批次级比对（§17.1 第 2 项 BatchHash）：同一清单两次算出的指纹必须
    /// 一致，因此这里按 `relative_path` 排序后串联，不依赖调用方的 `push_file` 顺序。
    pub fn fingerprint(&self) -> String {
        let mut lines: Vec<String> = self
            .files
            .iter()
            .map(|entry| {
                format!(
                    "{}\t{}\t{}\t{}",
                    entry.relative_path, entry.record_count, entry.size_bytes, entry.checksum
                )
            })
            .collect();
        lines.sort();
        let canonical = format!(
            "{}\n{}\n{}",
            self.dataset_id,
            self.version,
            lines.join("\n")
        );
        crate::hash::sha256_tagged(canonical.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{DatasetRecord, DatasetType};
    use jpa_kernel::{ClockDomainId, RawUnit, TimeScale, WorkspaceId};

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_raw(
            millis,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn entry(path: &str, records: u64) -> DatasetFileEntry {
        DatasetFileEntry::columnar(path, records, 1024, "sha256:deadbeef")
    }

    #[test]
    fn manifest_carries_six_spec_fields() {
        let manifest = DatasetManifest::new(DatasetId::new(), 1, "schema-v1", ts(10));
        // §11.6 的六个字段全部可读写
        let json = serde_json::to_string(&manifest).unwrap();
        for field in [
            "dataset_id",
            "version",
            "schema_id",
            "files",
            "record_count",
            "created_at",
        ] {
            assert!(json.contains(field), "§11.6 缺 {field}");
        }
        assert_eq!(manifest.files.len(), 0);
        assert_eq!(manifest.record_count, 0);
    }

    #[test]
    fn push_file_keeps_record_count_in_sync() {
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "s", ts(0));
        manifest.push_file(entry("a.col", 3));
        manifest.push_file(entry("b.col", 4));
        assert_eq!(manifest.record_count, 7);
        assert!(manifest.verify().is_consistent());
        assert_eq!(manifest.total_size(), 2048);
    }

    #[test]
    fn inconsistent_manifest_is_reported_item_by_item() {
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "s", ts(0));
        manifest.files.push(entry("a.col", 3));
        manifest.files.push(entry("a.col", 4)); // 重复路径
        manifest.record_count = 99; // 与文件之和不符
        let verdict = manifest.verify();
        let ManifestVerdict::Inconsistent(ref issues) = verdict else {
            panic!("不一致清单必须给出问题清单");
        };
        assert!(issues.iter().any(|i| matches!(
            i,
            ManifestIssue::RecordCountMismatch {
                declared: 99,
                summed: 7
            }
        )));
        assert!(issues
            .iter()
            .any(|i| matches!(i, ManifestIssue::DuplicatePath(_))));
        assert!(verdict.corrupts_dataset(), "记录数不符属数据本体问题");
        assert!(manifest.ensure_ready_to_commit().is_err());
    }

    #[test]
    fn absolute_and_bare_checksum_paths_are_rejected() {
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "s", ts(0));
        let mut bad = entry("/Users/dev/tmp/a.col", 1);
        bad.checksum = "deadbeef".to_string();
        manifest.files.push(bad);
        manifest.record_count = 1;
        let ManifestVerdict::Inconsistent(issues) = manifest.verify() else {
            panic!("绝对路径与裸指纹必须各报一项");
        };
        assert!(issues
            .iter()
            .any(|i| matches!(i, ManifestIssue::NonRelativePath(_))));
        assert!(issues
            .iter()
            .any(|i| matches!(i, ManifestIssue::WeakChecksum(_))));
        assert!(manifest.data_files().next().is_some());
    }

    #[test]
    fn missing_data_files_with_records_is_inconsistent() {
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "s", ts(0));
        manifest.files.push(DatasetFileEntry {
            kind: DatasetFileKind::Index,
            record_count: 0,
            ..entry("t.idx", 0)
        });
        manifest.record_count = 0;
        assert!(
            manifest.verify().is_consistent(),
            "无记录且只有索引：合法的空数据集清单"
        );
        manifest.record_count = 5;
        assert!(
            !manifest.verify().is_consistent(),
            "有记录却无数据文件必须失败"
        );
    }

    #[test]
    fn file_kind_semantics_split_rebuildable_and_immutable() {
        assert!(DatasetFileKind::Index.is_rebuildable());
        assert!(!DatasetFileKind::Columnar.is_rebuildable());
        assert!(DatasetFileKind::Raw.is_immutable());
        assert!(!DatasetFileKind::Artifact.is_immutable());
        assert_eq!(DatasetFileKind::ALL.len(), 4);
    }

    #[test]
    fn versioned_manifest_is_independent_of_previous() {
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "s", ts(0));
        manifest.push_file(entry("a.col", 2));
        let mut next = manifest.next_version(ts(10));
        next.push_file(entry("b.col", 3));
        assert_eq!(manifest.version, 1);
        assert_eq!(manifest.record_count, 2, "旧版本不得被新版本改写");
        assert_eq!(next.version, 2);
        assert_eq!(next.record_count, 5);
        assert!(next.verify().is_consistent());
    }

    #[test]
    fn dataset_and_manifest_agree_on_record_count() {
        let mut record = DatasetRecord::created(
            DatasetId::new(),
            WorkspaceId::new(),
            DatasetType::Profile,
            1,
            ts(0),
        );
        let mut manifest = DatasetManifest::new(record.id, 1, "s", ts(1));
        manifest.push_file(entry("a.col", 100));
        record
            .mark_ingested(
                100,
                manifest.total_size(),
                crate::metadata::TimeRangeRecord::closed(0, 1),
                true,
                ts(2),
            )
            .unwrap();
        assert_eq!(
            record.integrity_from_manifest(&manifest),
            crate::metadata::IntegrityState::Valid
        );
    }
}
