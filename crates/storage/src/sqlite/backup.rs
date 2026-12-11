//! 备份、恢复与崩溃检查（JPA-07-005 §16）。
//!
//! ## §16.2 的两条硬要求怎么落地
//!
//! 原文：「SQLite 应使用一致性备份机制。**不能在 WAL 模式下仅复制主数据库文件，
//! 就宣称完成可靠备份**」。因此数据库这一类备份走 SQLite 的在线备份 API
//! （`Connection::backup`，逐页复制并在结束时补写自由页链表），而不是 `fs::copy`。
//! 其余六类对象本来就是不可变文件，按 §16.2 第二句「大型数据文件可以使用不可变
//! 文件快照和 Manifest 版本记录」直接复制文件并记录指纹。
//!
//! ## §16.4 末句是本模块的存在理由
//!
//! 「自动恢复不能删除唯一原始数据」——所以 [`BackupStore::restore`] 在未获得用户
//! 确认时**直接失败**，而 [`crash_scan`](BackupStore::crash_scan) 只给出事实与
//! 建议动作，绝不删任何 `raw/` 下的文件；raw 的清理只在
//! [`crate::traits::LifecycleStore`] 里且受 §15.4 的证据链前置约束。

use std::path::{Path, PathBuf};

use jpa_kernel::Timestamp;

use crate::batch::BatchId;
use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::hash::{sha256_tagged, to_hex};
use crate::layout::WorkspaceLayout;
use crate::manifest::DatasetManifest;
use crate::metadata::{EntityRow, FieldValue};
use crate::raw::artifact::{clear_read_only, set_read_only};
use crate::sqlite::migration::INDEXES;
use crate::sqlite::repository::SqliteStore;
use crate::traits::{
    BackupManifest, BackupStore, BackupTarget, BatchStore, CrashScan, MetadataStore,
    RecoveryReport, WriteTx,
};

/// 一组备份内的自描述清单文件名（§16.2：备份要能脱离数据库被识别）。
const BACKUP_MANIFEST: &str = "backup-manifest.json";

impl SqliteStore {
    /// 由元数据库路径推导工作区布局。内存库返回 `None`。
    pub(crate) fn layout(&self) -> Option<WorkspaceLayout> {
        WorkspaceLayout::from_database(self.handles().path())
    }

    /// 一致性备份数据库本体（§16.2 第一句）。
    fn backup_database(&self, dest: &Path) -> StorageResult<u64> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageFailure::Io(format!("创建备份目录失败: {e}")))?;
        }
        let conn = self.handles().lock_writer().map_err(|e| e.failure)?;
        // 先 checkpoint，把 WAL 里的内容并入主文件，避免备份集只拿到主文件而丢了尾部提交
        crate::sqlite::connection::checkpoint(&conn, false)?;
        conn.backup(rusqlite::MAIN_DB, dest, rusqlite::backup::NO_PROGRESS)
            .map_err(|e| {
                StorageFailure::Database(format!("SQLite 在线备份失败: {e}"))
                    .into_storage("backup.database")
            })?;
        drop(conn);
        let bytes = std::fs::metadata(dest)
            .map_err(|e| StorageFailure::Io(format!("备份文件不可读: {e}")))?
            .len();
        Ok(bytes)
    }

    /// 复制一棵树并累计文件数/字节数，同时逐文件算 SHA-256 写入 `checksums.txt`。
    ///
    /// 逐文件指纹是 §16.3 第 5 步「校验文件 Hash」的前提：没有它，恢复时只能比对
    /// 文件是否存在，而「存在但内容不同」才是最危险的损坏形态。
    fn copy_tree(
        &self,
        from: &Path,
        to: &Path,
    ) -> StorageResult<(u64, u64, Vec<(String, String)>)> {
        let mut files = 0_u64;
        let mut bytes = 0_u64;
        let mut digests = Vec::new();
        if !from.exists() {
            return Ok((0, 0, Vec::new()));
        }
        std::fs::create_dir_all(to)
            .map_err(|e| StorageFailure::Io(format!("创建 {} 失败: {e}", to.display())))?;
        let mut stack = vec![from.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries = std::fs::read_dir(&dir)
                .map_err(|e| StorageFailure::Io(format!("读取 {} 失败: {e}", dir.display())))?;
            for entry in entries {
                let entry = entry.map_err(|e| StorageFailure::Io(format!("目录项失败: {e}")))?;
                let path = entry.path();
                let meta = entry
                    .metadata()
                    .map_err(|e| StorageFailure::Io(format!("stat 失败: {e}")))?;
                if meta.is_dir() {
                    let rel = relative(from, &path);
                    std::fs::create_dir_all(to.join(&rel))
                        .map_err(|e| StorageFailure::Io(format!("创建目录失败: {e}")))?;
                    stack.push(path);
                    continue;
                }
                if !meta.is_file() {
                    // 符号链接与特殊文件一律不备份：§19.1 禁止把工作区数据指向外部
                    continue;
                }
                let payload = std::fs::read(&path).map_err(|e| {
                    StorageFailure::Io(format!("读取 {} 失败: {e}", path.display()))
                })?;
                let rel = relative(from, &path);
                let target = to.join(&rel);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| StorageFailure::Io(format!("创建目录失败: {e}")))?;
                }
                // 目标已存在时先只读放开，否则「恢复过一次的工作区再恢复第二次」会在
                // `fs::write` 上撞 `PermissionDenied`：raw 文件按 §4.2/§19.1 是带写位保护的，
                // 而备份点恰恰需要能反复回到它。只碰属主写位（`clear_read_only` 的
                // Unix 分支已论证为何不能用 `set_readonly(false)`）。
                if target.exists() {
                    clear_read_only(&target)?;
                }
                std::fs::write(&target, &payload).map_err(|e| {
                    StorageFailure::Io(format!("写入 {} 失败: {e}", target.display()))
                })?;
                files += 1;
                bytes += payload.len() as u64;
                digests.push((rel, sha256_tagged(&payload)));
            }
        }
        Ok((files, bytes, digests))
    }

    /// 该目标在磁盘上的源目录。
    fn source_for(target: BackupTarget, layout: &WorkspaceLayout) -> PathBuf {
        match target {
            BackupTarget::Database => layout.database(),
            BackupTarget::RawFiles => layout.raw(),
            BackupTarget::DatasetFiles => layout.datasets(),
            BackupTarget::Manifests => layout.datasets(),
            BackupTarget::Indexes => layout.indexes(),
            BackupTarget::Artifacts => layout.artifacts(),
            BackupTarget::WorkspaceConfig => layout.root().to_path_buf(),
        }
    }

    /// 把清单序列化进备份集（自描述，数据库丢了也能认出这是什么备份）。
    fn write_backup_manifest(
        &self,
        manifest: &BackupManifest,
        digests: &[(String, String)],
        dir: &Path,
    ) -> StorageResult<()> {
        let object = serde_json::json!({
            "backup_id": manifest.backup_id,
            "targets": manifest.targets.iter().map(|t| t.label()).collect::<Vec<_>>(),
            "database_path": manifest.database_path,
            "database_checksum": manifest.database_checksum,
            "file_count": manifest.file_count,
            "total_bytes": manifest.total_bytes,
            "created_at": manifest.created_at.unix_millis(),
            "files": digests
                .iter()
                .map(|(path, sum)| serde_json::json!({"path": path, "sha256": sum}))
                .collect::<Vec<_>>(),
        });
        std::fs::write(dir.join(BACKUP_MANIFEST), object.to_string()).map_err(|e| {
            StorageFailure::Io(format!("写备份清单失败: {e}")).into_storage("backup.manifest")
        })
    }

    /// 读取一个备份集的清单。
    fn read_backup_manifest(
        &self,
        backup_id: &str,
    ) -> StorageResult<(serde_json::Value, PathBuf, WorkspaceLayout)> {
        let layout = self.layout().ok_or_else(|| {
            StorageFailure::Unsupported("内存库没有备份目录，无法恢复".to_string())
                .into_storage("backup.read")
        })?;
        let dir = layout.backup_set(backup_id);
        let file = dir.join(BACKUP_MANIFEST);
        let raw = std::fs::read_to_string(&file)
            .map_err(|e| StorageFailure::NotFound(format!("备份 {backup_id} 清单不可读: {e}")))?;
        let value: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
            StorageFailure::Integrity(IntegrityTarget::Manifest, format!("备份清单损坏: {e}"))
        })?;
        Ok((value, dir, layout))
    }
}

/// 备份七类对象（§16.1）+ 十步恢复（§16.3）+ 七项崩溃检查（§16.4）。
impl BackupStore for SqliteStore {
    fn backup(&self, targets: &[BackupTarget], at: Timestamp) -> StorageResult<BackupManifest> {
        let layout = self.layout().ok_or_else(|| {
            StorageFailure::Unsupported(
                "内存库不支持备份：§16.2 的一致性备份需要一个可寻址的数据库文件".to_string(),
            )
            .into_storage("backup")
        })?;
        if targets.is_empty() {
            return Err(
                StorageFailure::Unsupported("备份对象为空".to_string()).into_storage("backup")
            );
        }
        let ms = at.unix_millis().unwrap_or(0);
        let backup_id = format!(
            "bk-{ms}-{}",
            to_hex(&jpa_kernel::Uuid::now_v7().as_bytes()[..4])
        );
        let dir = layout.backup_set(&backup_id);
        std::fs::create_dir_all(&dir)
            .map_err(|e| StorageFailure::Io(format!("创建备份集失败: {e}")))?;

        let mut file_count = 0_u64;
        let mut total_bytes = 0_u64;
        let mut digests: Vec<(String, String)> = Vec::new();
        let mut database_path = None;
        let mut database_checksum = None;

        for target in targets {
            match target {
                BackupTarget::Database => {
                    let dest = dir.join("workspace.db");
                    let bytes = self.backup_database(&dest)?;
                    let payload = std::fs::read(&dest)
                        .map_err(|e| StorageFailure::Io(format!("读回备份库失败: {e}")))?;
                    total_bytes += bytes;
                    file_count += 1;
                    database_path = Some(format!("backups/{backup_id}/workspace.db"));
                    database_checksum = Some(sha256_tagged(&payload));
                    digests.push((
                        "workspace.db".to_string(),
                        database_checksum.clone().unwrap_or_default(),
                    ));
                }
                other => {
                    let source = Self::source_for(*other, &layout);
                    // WorkspaceConfig 是「根目录下的配置文件」而不是整棵树，单独处理
                    let (files, bytes, mut per_file) = match other {
                        BackupTarget::WorkspaceConfig => {
                            let mut n = 0_u64;
                            let mut b = 0_u64;
                            let mut list = Vec::new();
                            let dest_dir = dir.join(other.label());
                            std::fs::create_dir_all(&dest_dir).map_err(|e| {
                                StorageFailure::Io(format!("创建配置备份目录失败: {e}"))
                            })?;
                            for name in ["workspace.toml", "workspace.json", "config.toml"] {
                                let path = layout.root().join(name);
                                if let Ok(payload) = std::fs::read(&path) {
                                    std::fs::write(dest_dir.join(name), &payload).map_err(|e| {
                                        StorageFailure::Io(format!("备份配置失败: {e}"))
                                    })?;
                                    n += 1;
                                    b += payload.len() as u64;
                                    list.push((
                                        format!("{}/{name}", other.label()),
                                        sha256_tagged(&payload),
                                    ));
                                }
                            }
                            (n, b, list)
                        }
                        _ => {
                            // Manifests 只收 `manifest.json`：整份 datasets 树已在 DatasetFiles 里
                            if matches!(other, BackupTarget::Manifests) {
                                let dest = dir.join(other.label());
                                let mut n = 0_u64;
                                let mut b = 0_u64;
                                let mut list = Vec::new();
                                collect_manifests(
                                    &source, &source, &dest, &mut n, &mut b, &mut list,
                                )?;
                                (n, b, list)
                            } else {
                                let (n, b, list) =
                                    self.copy_tree(&source, &dir.join(other.label()))?;
                                // 副本落在 `<label>/...` 下，指纹路径必须带上同一前缀，
                                // 否则恢复时按相对路径找不到文件（会误判成「备份文件缺失」）
                                (
                                    n,
                                    b,
                                    list.into_iter()
                                        .map(|(path, sum)| {
                                            (format!("{}/{}", other.label(), path), sum)
                                        })
                                        .collect(),
                                )
                            }
                        }
                    };
                    digests.append(&mut per_file);
                    file_count += files;
                    total_bytes += bytes;
                }
            }
        }

        let manifest = BackupManifest {
            backup_id: backup_id.clone(),
            targets: targets.to_vec(),
            database_path,
            database_checksum,
            file_count,
            total_bytes,
            created_at: at.clone(),
        };
        self.write_backup_manifest(&manifest, &digests, &dir)?;

        // 备份记录入库（§16.3 第 10 步「允许用户查看恢复报告」需要历史可查）
        let mut row = EntityRow::empty("backup_record");
        row.set("id", FieldValue::Text(backup_id.clone()));
        row.set("backup_id", FieldValue::Text(backup_id));
        row.set(
            "targets_json",
            FieldValue::Text(
                serde_json::to_string(&targets.iter().map(|t| t.label()).collect::<Vec<_>>())
                    .unwrap_or_else(|_| "[]".to_string()),
            ),
        );
        row.set(
            "database_path",
            manifest
                .database_path
                .as_ref()
                .map_or(FieldValue::Null, |p| FieldValue::Text(p.clone())),
        );
        row.set(
            "database_checksum",
            manifest
                .database_checksum
                .as_ref()
                .map_or(FieldValue::Null, |c| FieldValue::Text(c.clone())),
        );
        row.set("file_count", FieldValue::Integer(file_count as i64));
        row.set("total_bytes", FieldValue::Integer(total_bytes as i64));
        row.set("backed_up_at", FieldValue::Integer(ms));
        row.set("created_at", FieldValue::Integer(ms));
        row.set("updated_at", FieldValue::Integer(ms));
        self.put(&row)?;
        Ok(manifest)
    }

    fn restore(&self, backup_id: &str, user_confirmed: bool) -> StorageResult<RecoveryReport> {
        // §16.4「自动恢复不能删除唯一原始数据」：未经确认一律拒绝，而不是「谨慎模式」
        if !user_confirmed {
            return Err(StorageFailure::Conflict(
                "恢复会覆盖当前工作区数据，必须由用户显式确认（§16.4 末句）".to_string(),
            )
            .into_storage("backup.restore"));
        }
        let (record, dir, layout) = self.read_backup_manifest(backup_id)?;
        let mut report = RecoveryReport::default();

        // —— 第 4/5 步的前置：先验清单里的文件 Hash，再决定要不要覆盖 ——
        let files = record
            .get("files")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut mismatched: Vec<String> = Vec::new();
        for entry in &files {
            let path = entry
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let expected = entry
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let payload = std::fs::read(dir.join(path)).unwrap_or_default();
            if payload.is_empty() && !expected.is_empty() {
                report.unrecoverable.push(format!("备份文件缺失: {path}"));
                continue;
            }
            if sha256_tagged(&payload) != expected {
                mismatched.push(path.to_string());
            }
        }
        report.hashes_verified = (files.len() - mismatched.len()) as u64;
        if !mismatched.is_empty() {
            // Hash 不符时继续恢复等于用损坏数据覆盖现场，因此只报告不执行
            report.unrecoverable.extend(
                mismatched
                    .into_iter()
                    .map(|path| format!("备份内容校验失败，已停止覆盖: {path}")),
            );
            return Ok(report);
        }

        // —— 第 2/3 步：恢复 raw 与 dataset 文件 ——
        //
        // 拷回来之后必须补上「置只读」这一步（WP-P9-012 演练实测发现的缺口，**D-344**）：
        // raw 的不可变保护是靠文件权限位表达的（§4.2「原始数据不可覆盖」+ §19.1），而
        // `fs::write` 产出的是普通可写文件。少这一步的后果不是「不够安全」这么轻——
        // `RawStore::verify` 会把带写位的资产判成 `PARTIAL`（`raw/checksum.rs` 的 mode_gap），
        // 于是 §13.5 第三项「原始 Artifact 可访问」在恢复之后**永远拿不到 VALID**：
        // 字节与指纹都对，产品却只能报「有已知缺失」。那正是演练要抓的「计数好看、
        // 结论不可用」。
        let (raw_files, _, raw_digests) =
            self.copy_tree(&dir.join(BackupTarget::RawFiles.label()), &layout.raw())?;
        report.raw_files_restored = raw_files;
        for (rel, _) in &raw_digests {
            let target = layout.raw().join(rel);
            if let Err(error) = set_read_only(&target) {
                // 不静默：把「文件回来了但保护没生效」写进恢复报告，让 doctor 与用户
                // 看得见这条差异。字节本身已验过指纹，所以不推翻本次恢复。
                report.unrecoverable.push(format!(
                    "原始文件已恢复但只读保护未置位: {rel}（{error:?}）"
                ));
            }
        }
        let (dataset_files, _, _) = self.copy_tree(
            &dir.join(BackupTarget::DatasetFiles.label()),
            &layout.datasets(),
        )?;
        report.dataset_files_restored = dataset_files;

        // —— 第 1 步：恢复 Workspace 元数据。
        // 覆盖正在使用的数据库文件需要关闭所有连接，进程内做不到「原子替换」；
        // 因此从备份库以只读方式把 workspace/dataset/analysis_task 等元数据行
        // UPSERT 回当前库，语义等价且不会打断写连接。
        let db_in_backup = dir.join("workspace.db");
        if db_in_backup.exists() {
            let checksum_field = record
                .get("database_checksum")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let payload = std::fs::read(&db_in_backup)
                .map_err(|e| StorageFailure::Io(format!("读备份库失败: {e}")))?;
            if !checksum_field.is_empty() && sha256_tagged(&payload) != checksum_field {
                return Err(StorageFailure::Integrity(
                    IntegrityTarget::FileHash,
                    "备份数据库指纹不符，拒绝恢复".to_string(),
                )
                .into_storage("backup.restore"));
            }
            let source = rusqlite::Connection::open(&db_in_backup).map_err(|e| {
                StorageFailure::Database(format!("打开备份库失败: {e}"))
                    .into_storage("backup.restore")
            })?;
            source
                .execute_batch("PRAGMA query_only = ON;")
                .map_err(|e| {
                    StorageFailure::Database(e.to_string()).into_storage("backup.restore")
                })?;
            let (executed, _) = restore_metadata_rows(&source, self)?;
            report.workspace_restored = executed;
            // 第 8 步：任务状态随元数据一起回来（parse_task / analysis_task 同属元数据表）
            report.tasks_restored = count_restored_tasks(self)?;
        } else {
            report
                .unrecoverable
                .push("备份集不含数据库，工作区元数据未恢复".to_string());
        }

        // —— 第 4 步：校验 Manifest ——
        report.manifests_verified = verify_restored_manifests(self, &layout)?;

        // —— 第 6 步：重建可重建索引（§10.1「索引可从数据重建」）——
        layout
            .ensure()
            .map_err(|e| StorageFailure::Io(format!("恢复时建目录失败: {e}")))?;
        report.indexes_rebuilt = rebuild_indexes(self)?;

        // —— 第 7 步：验证引用关系 ——
        report.dangling_references = count_dangling_references(self, &layout)?;

        Ok(report)
    }

    fn list(&self) -> StorageResult<Vec<BackupManifest>> {
        let query = crate::traits::EntityQuery::new("backup_record")
            .with_sort(crate::traits::SortSpec::desc("backed_up_at"))
            .with_page(crate::sqlite::repository::all_page());
        let rows = self.query(&query)?.items;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(backup_id) = row
                .text("backup_id")
                .map(str::to_string)
                .or_else(|| row.id().map(str::to_string))
            else {
                continue;
            };
            let targets = row
                .text("targets_json")
                .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(|label| {
                            BackupTarget::ALL.into_iter().find(|t| t.label() == label)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            out.push(BackupManifest {
                backup_id,
                targets,
                database_path: row.text("database_path").map(str::to_string),
                database_checksum: row.text("database_checksum").map(str::to_string),
                file_count: row.integer("file_count").unwrap_or(0).max(0) as u64,
                total_bytes: row.integer("total_bytes").unwrap_or(0).max(0) as u64,
                created_at: row
                    .integer("backed_up_at")
                    .map(Timestamp::from_unix_millis)
                    .unwrap_or_else(Timestamp::now),
            });
        }
        Ok(out)
    }

    fn crash_scan(&self) -> StorageResult<CrashScan> {
        // 检查 1：未完成写入批次。先算再入结构体，而不是「默认值 + 立刻覆写」：
        // 后者读起来像忘了初始化其它字段
        let incomplete_batches: Vec<BatchId> = self
            .scan_incomplete()?
            .iter()
            .map(|batch| batch.batch_id)
            .collect();
        let mut scan = CrashScan {
            incomplete_batches,
            ..CrashScan::default()
        };

        let layout = self.layout();

        // 检查 2：未完成 Manifest（记录了清单但自校验不通过 / 数据集停在中间态）
        if let Some(layout) = layout.as_ref() {
            for row in self.all_rows("dataset")? {
                let Some(raw) = row.text("manifest_json") else {
                    if matches!(row.text("status"), Some("INGESTING") | Some("PARTIAL")) {
                        if let Some(id) = row
                            .text("id")
                            .and_then(|text| jpa_kernel::DatasetId::parse(text).ok())
                        {
                            scan.incomplete_manifests.push(id);
                        }
                    }
                    continue;
                };
                let Ok(manifest) = serde_json::from_str::<DatasetManifest>(raw) else {
                    if let Some(id) = row
                        .text("id")
                        .and_then(|text| jpa_kernel::DatasetId::parse(text).ok())
                    {
                        scan.incomplete_manifests.push(id);
                    }
                    continue;
                };
                // §17.1「记录数对账」有两个层面：清单内部（文件求和 vs 清单声明）
                // 与清单外部（清单声明 vs 数据集行声明）。只做前者会漏掉
                // 「清单自洽但数据集记着另一个记录数」的中间态。
                let declared_rows = row.integer("record_count").unwrap_or(0).max(0) as u64;
                if !manifest.verify().is_consistent() || manifest.record_count != declared_rows {
                    scan.incomplete_manifests.push(manifest.dataset_id);
                }
                // 检查 6：缺失数据文件
                for entry in manifest.data_files() {
                    if !layout.root().join(&entry.relative_path).exists() {
                        scan.missing_files += 1;
                    }
                }
            }

            // 检查 3：临时文件
            scan.temp_files = count_files(&layout.temp())?;

            // 检查 4：未提交事务残留（WAL 文件存在且非空）
            let wal = layout.database().with_extension("db-wal");
            scan.wal_present = std::fs::metadata(&wal)
                .map(|m| m.len() > 0)
                .unwrap_or(false);

            // 检查 5：孤立文件（datasets 下未被任何 Manifest 引用的数据文件）
            scan.orphan_files = count_orphans(self, layout)?;
        }

        // 检查 7：不完整索引（目录里声明的索引未出现在 sqlite_master）
        let conn = self.handles().lock_writer()?;
        for spec in INDEXES {
            let mut statement = conn
                .prepare("SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1")
                .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("backup.scan"))?;
            let found = statement
                .exists([spec.name])
                .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("backup.scan"))?;
            if !found {
                scan.incomplete_indexes.push(spec.name.to_string());
            }
        }
        Ok(scan)
    }
}

/// `from` 相对 `base` 的 POSIX 风格路径。
fn relative(base: &Path, from: &Path) -> String {
    from.strip_prefix(base)
        .unwrap_or(from)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 只收集名为 `manifest.json` 的文件（§16.1 把 Manifest 单列为备份对象）。
fn collect_manifests(
    base: &Path,
    dir: &Path,
    dest: &Path,
    files: &mut u64,
    bytes: &mut u64,
    digests: &mut Vec<(String, String)>,
) -> StorageResult<()> {
    if !dir.exists() {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|e| StorageFailure::Io(format!("读取 {} 失败: {e}", dir.display())))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_manifests(base, &path, dest, files, bytes, digests)?;
            continue;
        }
        if path
            .file_name()
            .map(|n| n.to_string_lossy() != "manifest.json")
            .unwrap_or(true)
        {
            continue;
        }
        let payload =
            std::fs::read(&path).map_err(|e| StorageFailure::Io(format!("读取清单失败: {e}")))?;
        let rel = relative(base, &path);
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageFailure::Io(format!("创建清单目录失败: {e}")))?;
        }
        std::fs::write(&target, &payload)
            .map_err(|e| StorageFailure::Io(format!("写清单副本失败: {e}")))?;
        *files += 1;
        *bytes += payload.len() as u64;
        digests.push((
            format!("{}/{rel}", BackupTarget::Manifests.label()),
            sha256_tagged(&payload),
        ));
    }
    Ok(())
}

/// 目录下常规文件数量（不含目录本身）。
fn count_files(dir: &Path) -> StorageResult<u64> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0_u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = std::fs::read_dir(&current)
            .map_err(|e| StorageFailure::Io(format!("读取 {} 失败: {e}", current.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                count += 1;
            }
        }
    }
    Ok(count)
}

/// 从备份库把元数据行 UPSERT 回当前库。返回是否至少恢复了一行。
/// 把备份库的元数据行 UPSERT 回当前库。
///
/// 返回 `(executed, rows)`：`executed` 表示步骤确实跑通（备份库里存在这些表），
/// `rows` 是恢复的行数。空备份恢复 0 行仍然是**完成**——§16.3 第 1 步的判据是
/// 「元数据可用性已复位」，不是「一定有影响数据的行」。
fn restore_metadata_rows(
    source: &rusqlite::Connection,
    store: &SqliteStore,
) -> StorageResult<(bool, u64)> {
    // P9 发布演练（WP-P9-012 / 入口文档 **D-344**）补进两张表：`raw_artifact` 与 `report`。
    //
    // 理由不是「顺手多恢复一点」，而是 07-010 §13.5 的第三、第五项在缺它们时**无法成立**：
    // `RawStore::read` 是按 `asset_id` 查 `raw_artifact` 取相对路径的，报告的可读性也以
    // `report` 行为入口（`storage_uri` 挂在那一行）。原名单只六张表时，备份里的原始文件
    // 字节会全数拷回 `raw/` 目录，但登记行回不来 —— 于是 `restore` 报 `raw_files_restored ≥ 1`
    // 而紧接着的读取失败（演练实测：`raw 资产 raw-01a2… 未登记`）。那属于「计数好看、
    // 出口寻不到址」的假恢复，正是 §13.5 要挡的东西。
    const RESTORE_TABLES: [&str; 8] = [
        "workspace",
        "data_source",
        "data_asset",
        "raw_artifact",
        "dataset",
        "parse_task",
        "analysis_task",
        "report",
    ];
    let mut executed = false;
    let mut restored_rows = 0_u64;
    let mut conn = store.handles().lock_writer().map_err(|e| e.failure)?;
    // 备份库里的表可能在旧 schema 版本上缺列：按两库列名交集复制，
    // 缺的列留 NULL（§0 裁定「字段冲突取并集并允许 NULL」）
    for table in RESTORE_TABLES {
        let Some(current_cols) = crate::sqlite::transaction::allowed_columns(table) else {
            continue;
        };
        let statement = match source.prepare(&format!("SELECT * FROM {table}")) {
            Ok(statement) => statement,
            Err(_) => continue,
        };
        let source_cols: Vec<String> = (0..statement.column_count())
            .filter_map(|i| statement.column_name(i).ok().map(str::to_string))
            .collect();
        let shared: Vec<&'static str> = current_cols
            .iter()
            .copied()
            .filter(|name| source_cols.iter().any(|c| c == name))
            .collect();
        if !shared.contains(&"id") {
            continue;
        }
        let select = format!("SELECT {} FROM {table}", shared.join(","));
        let mut reader = source
            .prepare(&select)
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("backup.restore"))?;
        let mut rows: Vec<std::collections::BTreeMap<String, FieldValue>> = Vec::new();
        let mapped = reader
            .query_map([], |row| {
                let mut fields = std::collections::BTreeMap::new();
                for (index, column) in shared.iter().enumerate() {
                    let value: rusqlite::types::Value = row.get(index)?;
                    fields.insert((*column).to_string(), from_sql_value(value));
                }
                Ok(fields)
            })
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("backup.restore"))?;
        for row in mapped.flatten() {
            rows.push(row);
        }
        drop(reader);
        if rows.is_empty() {
            continue;
        }
        crate::sqlite::connection::checkpoint(&conn, false)?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("backup.restore"))?;
        {
            let mut tx = crate::sqlite::transaction::SqliteTx::new(&mut conn);
            for fields in &rows {
                tx.put(table, fields)?;
            }
        }
        conn.execute_batch("COMMIT")
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("backup.restore"))?;
        executed = true;
        restored_rows += rows.len() as u64;
    }
    Ok((executed, restored_rows))
}

fn from_sql_value(value: rusqlite::types::Value) -> FieldValue {
    match value {
        rusqlite::types::Value::Null => FieldValue::Null,
        rusqlite::types::Value::Integer(v) => FieldValue::Integer(v),
        rusqlite::types::Value::Real(v) => FieldValue::Real(v),
        rusqlite::types::Value::Text(v) => FieldValue::Text(v),
        rusqlite::types::Value::Blob(v) => FieldValue::Blob(v),
    }
}

/// 已入库任务数（§16.3 第 8 步的可见指标）。
fn count_restored_tasks(store: &SqliteStore) -> StorageResult<u64> {
    let mut total = 0_u64;
    for table in ["parse_task", "analysis_task"] {
        total += store.count(table).unwrap_or(0);
    }
    Ok(total)
}

/// 校验库内所有 Manifest（§16.3 第 4 步）。返回通过的清单数。
fn verify_restored_manifests(store: &SqliteStore, layout: &WorkspaceLayout) -> StorageResult<u64> {
    let mut verified = 0_u64;
    for row in store.all_rows("dataset")? {
        let Some(raw) = row.text("manifest_json") else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<DatasetManifest>(raw) else {
            continue;
        };
        if manifest.verify().is_consistent()
            && manifest
                .files
                .iter()
                .all(|entry| layout.root().join(&entry.relative_path).exists())
        {
            verified += 1;
        }
    }
    Ok(verified)
}

/// 重建 SQLite 侧二级索引（§16.3 第 6 步）。
fn rebuild_indexes(store: &SqliteStore) -> StorageResult<u32> {
    let conn = store.handles().lock_writer().map_err(|e| e.failure)?;
    let mut rebuilt = 0_u32;
    for spec in INDEXES {
        let sql = crate::sqlite::migration::create_index_sql(&spec);
        // 先 DROP 再 CREATE：残留的半成品索引若已存在，CREATE IF NOT EXISTS 不会修复它
        let _ = conn.execute_batch(&format!("DROP INDEX IF EXISTS {};", spec.name));
        conn.execute_batch(&sql).map_err(|e| {
            StorageFailure::Database(format!("重建索引 {} 失败: {e}", spec.name))
                .into_storage("backup.index")
        })?;
        rebuilt += 1;
    }
    Ok(rebuilt)
}

/// 悬空引用（§16.3 第 7 步）：Manifest 指向不存在的文件 + 批次指向不存在的数据集。
fn count_dangling_references(store: &SqliteStore, layout: &WorkspaceLayout) -> StorageResult<u64> {
    let mut dangling = 0_u64;
    for row in store.all_rows("dataset")? {
        if let Some(raw) = row.text("manifest_json") {
            if let Ok(manifest) = serde_json::from_str::<DatasetManifest>(raw) {
                dangling += manifest
                    .files
                    .iter()
                    .filter(|entry| !layout.root().join(&entry.relative_path).exists())
                    .count() as u64;
            }
        }
    }
    for row in store.all_rows("write_batch")? {
        let Some(dataset_id) = row.text("dataset_id") else {
            dangling += 1;
            continue;
        };
        if !store.exists("dataset", dataset_id)? {
            dangling += 1;
        }
    }
    Ok(dangling)
}

/// 孤立文件（§16.4 第 5 项）：`datasets/` 下存在但没有被任何 Manifest 引用的文件。
fn count_orphans(store: &SqliteStore, layout: &WorkspaceLayout) -> StorageResult<u64> {
    let mut referenced: Vec<String> = Vec::new();
    for row in store.all_rows("dataset")? {
        if let Some(raw) = row.text("manifest_json") {
            if let Ok(manifest) = serde_json::from_str::<DatasetManifest>(raw) {
                referenced.extend(
                    manifest
                        .files
                        .iter()
                        .map(|entry| entry.relative_path.clone()),
                );
            }
        }
    }
    let datasets = layout.datasets();
    if !datasets.exists() {
        return Ok(0);
    }
    // 未完批次的清单也算引用：文件已原子发布到 datasets/ 但数据库提交尚未
    // 落地时，它是「在途资产」而不是孤立文件。误判为孤立会让恢复流程把刚
    // 发布的数据当成残留处理（§16.4「自动恢复不能删除唯一原始数据」）。
    for batch in store.scan_incomplete()? {
        if let Some(manifest) = batch.manifest.as_ref() {
            referenced.extend(
                manifest
                    .files
                    .iter()
                    .map(|entry| entry.relative_path.clone()),
            );
        }
    }
    let mut orphans = 0_u64;
    let mut stack = vec![datasets.clone()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            // metadata.json / backup-manifest.json 这类辅助文件不参与引用计数
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if name == "metadata.json" || name == "manifest.json" {
                continue;
            }
            let rel = relative(layout.root(), &path);
            if !referenced
                .iter()
                .any(|r| r == &rel || rel.ends_with(r.as_str()))
            {
                orphans += 1;
            }
        }
    }
    Ok(orphans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::DatasetFileEntry;
    use crate::traits::DatasetStore;

    #[test]
    fn relative_paths_are_posix_style() {
        let base = Path::new("/ws/raw");
        assert_eq!(
            relative(base, Path::new("/ws/raw/file/jfr/a.jfr")),
            "file/jfr/a.jfr"
        );
        assert_eq!(relative(base, base), "");
    }

    #[test]
    fn memory_store_cannot_backup_or_restore() {
        let store = super::SqliteStore::new(
            crate::sqlite::connection::SqliteHandles::in_memory(
                &crate::sqlite::connection::OpenOptions::default(),
            )
            .unwrap()
            .shared(),
        );
        let error = store
            .backup(&[BackupTarget::Database], Timestamp::now())
            .expect_err("内存库没有可备份的文件");
        assert!(matches!(error.failure, StorageFailure::Unsupported(_)));
        assert!(BackupStore::list(&store).unwrap().is_empty());
    }

    #[test]
    fn file_backed_backup_produces_consistent_database_snapshot() {
        let dir = std::env::temp_dir().join(format!("jpa-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = crate::sqlite::connection::SqliteHandles::open(
            &layout.database(),
            &crate::sqlite::connection::OpenOptions::default(),
        )
        .unwrap()
        .shared();
        let store = SqliteStore::new(handles);

        let manifest = store
            .backup(
                &[
                    BackupTarget::Database,
                    BackupTarget::Manifests,
                    BackupTarget::RawFiles,
                ],
                Timestamp::from_unix_millis(1_700_000_000_000),
            )
            .unwrap();
        assert!(manifest.database_path.is_some());
        let checksum = manifest.database_checksum.clone().unwrap();
        assert!(checksum.starts_with("sha256:"));
        assert!(layout
            .backup_set(&manifest.backup_id)
            .join("workspace.db")
            .exists());
        assert!(layout
            .backup_set(&manifest.backup_id)
            .join(BACKUP_MANIFEST)
            .exists());

        let listed = BackupStore::list(&store).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].backup_id, manifest.backup_id);
        assert_eq!(
            listed[0].database_checksum.as_deref(),
            Some(checksum.as_str())
        );

        // 备份出的库能被独立打开并带着同一 schema（§16.2 一致性备份的验收口径）
        let copy = crate::sqlite::connection::SqliteHandles::open(
            &layout.backup_set(&manifest.backup_id).join("workspace.db"),
            &crate::sqlite::connection::OpenOptions {
                auto_migrate: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            copy.schema_version().unwrap(),
            crate::error::SUPPORTED_SCHEMA_VERSION
        );
        assert!(copy.integrity_check().unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_requires_confirmation_and_never_touches_data_otherwise() {
        let dir = std::env::temp_dir().join(format!("jpa-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = crate::sqlite::connection::SqliteHandles::open(
            &layout.database(),
            &crate::sqlite::connection::OpenOptions::default(),
        )
        .unwrap()
        .shared();
        let store = SqliteStore::new(handles);
        // 备份前先落一条工作区元数据，备份后从现场删掉：恢复必须把它带回来，
        // 否则「workspace_restored」只是空库上的自证。
        let mut workspace = EntityRow::new("workspace", "ws-restore-1");
        workspace.set("root_path", FieldValue::Text(dir.display().to_string()));
        workspace.set("name", FieldValue::Text("恢复验证".to_string()));
        store.put(&workspace).unwrap();
        let manifest = store
            .backup(&[BackupTarget::Database], Timestamp::now())
            .unwrap();
        store.delete("workspace", "ws-restore-1").unwrap();
        assert!(
            MetadataStore::get(&store, "workspace", "ws-restore-1")
                .unwrap()
                .is_none(),
            "备份后应已把该行从现场删除，否则恢复无从证明"
        );

        let error = store
            .restore(&manifest.backup_id, false)
            .expect_err("未确认必须拒绝");
        assert!(matches!(error.failure, StorageFailure::Conflict(_)));

        let report = store.restore(&manifest.backup_id, true).unwrap();
        assert!(report.workspace_restored, "元数据恢复步骤必须已执行");
        assert!(
            MetadataStore::get(&store, "workspace", "ws-restore-1")
                .unwrap()
                .is_some(),
            "§16.3 第 1 步：备份里的元数据必须回到当前库"
        );
        assert_eq!(report.indexes_rebuilt, INDEXES.len() as u32);
        assert!(!report.has_unrecoverable(), "{:?}", report.unrecoverable);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_scan_on_a_fresh_workspace_is_clean() {
        let dir = std::env::temp_dir().join(format!("jpa-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = crate::sqlite::connection::SqliteHandles::open(
            &layout.database(),
            &crate::sqlite::connection::OpenOptions::default(),
        )
        .unwrap()
        .shared();
        let store = SqliteStore::new(handles);
        let scan = store.crash_scan().unwrap();
        assert!(scan.is_clean(), "{scan:?}");
        assert_eq!(scan.action_count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_scan_detects_incomplete_batches_temp_files_and_missing_data() {
        let dir = std::env::temp_dir().join(format!("jpa-scan2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        let handles = crate::sqlite::connection::SqliteHandles::open(
            &layout.database(),
            &crate::sqlite::connection::OpenOptions::default(),
        )
        .unwrap()
        .shared();
        let store = SqliteStore::new(handles);
        let at = Timestamp::from_unix_millis(1);

        store
            .register(&crate::batch::BatchRecord::preparing(
                crate::batch::BatchId::new(),
                jpa_kernel::DatasetId::new(),
                1,
                1,
                at.clone(),
            ))
            .unwrap();
        std::fs::write(layout.temp().join("half-written.col"), b"junk").unwrap();

        // A：一个指向不存在文件的 Manifest，但清单本身与数据集记录数都对得上——
        // 它只应进 missing_files，不得被误判为「未完成清单」。
        let ghost_id = jpa_kernel::DatasetId::new();
        let mut dataset = crate::dataset::DatasetRecord::created(
            ghost_id,
            jpa_kernel::WorkspaceId::new(),
            crate::dataset::DatasetType::Profile,
            crate::error::SUPPORTED_SCHEMA_VERSION,
            at.clone(),
        );
        let mut manifest = DatasetManifest::new(ghost_id, 1, "schema-1", at.clone());
        manifest.push_file(DatasetFileEntry::columnar(
            "data/ghost.col",
            1,
            10,
            "sha256:aa",
        ));
        dataset.manifest = Some(manifest);
        dataset.record_count = 1;
        store.create(&dataset).unwrap();

        // B：清单内部不符——声明 9 条，文件之和 2 条（§17.1 第 4 项 Manifest 校验）
        std::fs::write(layout.datasets().join("b.col"), b"payload-b").unwrap();
        let broken_inner_id = jpa_kernel::DatasetId::new();
        let mut dataset_b = crate::dataset::DatasetRecord::created(
            broken_inner_id,
            jpa_kernel::WorkspaceId::new(),
            crate::dataset::DatasetType::Profile,
            crate::error::SUPPORTED_SCHEMA_VERSION,
            at.clone(),
        );
        let mut manifest_b = DatasetManifest::new(broken_inner_id, 1, "schema-1", at.clone());
        manifest_b.push_file(DatasetFileEntry::columnar(
            "datasets/b.col",
            2,
            9,
            "sha256:bb",
        ));
        manifest_b.record_count = 9;
        dataset_b.manifest = Some(manifest_b.clone());
        dataset_b.record_count = manifest_b.record_count;
        store.create(&dataset_b).unwrap();

        // C：清单自洽但与数据集行不符——清单 3 条、数据集记着 4 条
        // （§17.1 第 5 项 Record Count 的跨层对账，只做前者会漏掉这种中间态）
        std::fs::write(layout.datasets().join("c.col"), b"payload-c").unwrap();
        let cross_id = jpa_kernel::DatasetId::new();
        let mut dataset_c = crate::dataset::DatasetRecord::created(
            cross_id,
            jpa_kernel::WorkspaceId::new(),
            crate::dataset::DatasetType::Profile,
            crate::error::SUPPORTED_SCHEMA_VERSION,
            at.clone(),
        );
        let mut manifest_c = DatasetManifest::new(cross_id, 1, "schema-1", at.clone());
        manifest_c.push_file(DatasetFileEntry::columnar(
            "datasets/c.col",
            3,
            9,
            "sha256:cc",
        ));
        dataset_c.manifest = Some(manifest_c);
        dataset_c.record_count = 4;
        store.create(&dataset_c).unwrap();

        let scan = store.crash_scan().unwrap();
        assert_eq!(scan.incomplete_batches.len(), 1);
        assert_eq!(scan.temp_files, 1);
        assert_eq!(scan.missing_files, 1, "引用不存在的列式文件必须被发现");
        assert_eq!(
            scan.incomplete_manifests.len(),
            2,
            "清单内部不符与跨层不符都必须被对账抓出：{:#?}",
            scan.incomplete_manifests
        );
        assert!(
            !scan.incomplete_manifests.contains(&ghost_id),
            "仅文件缺失不构成清单不一致"
        );
        assert!(scan.incomplete_manifests.contains(&broken_inner_id));
        assert!(scan.incomplete_manifests.contains(&cross_id));
        assert!(!scan.is_clean());
        assert!(scan.action_count() >= 5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
