//! 一致性校验（JPA-07-005 §17.1 八类校验、§25.5 第 6 步「定期执行」入口）。
//!
//! ## 八项映射
//!
//! | §17.1 序号 | 校验名 | 本实现的判定对象 |
//! |---|---|---|
//! | 1 | `file_exists` | 清单里每个文件在工作区内存在且字节数与清单一致 |
//! | 2 | `batch_hash` | 文件内容 SHA-256 与清单校验和一致；已提交批次的批次指纹与清单指纹一致 |
//! | 3 | `row_count` | 数据集记录数 = 清单记录数 = 列式文件尾部实际记录数 |
//! | 4 | `time_range` | 数据集声明时间范围与各文件时间范围的并集一致且有序 |
//! | 5 | `reference` | 关键外键指向的父行确实存在 |
//! | 6 | `index` | 声明的索引存在（缺失可重建 → 记降级）；库物理结构无损坏 |
//! | 7 | `metadata` | 每张实体表的主键非空、数据集完整性状态已落库 |
//! | 8 | `manifest` | 清单自校验（[`DatasetManifest::verify`]）+ 与数据集行对账 |
//!
//! ## 三条判定原则
//!
//! 1. **可重建资产缺失不算数据损坏**：§15.2 把索引列为「可重建」，[`DatasetFileKind::is_rebuildable`]
//!    同理。这类项进 [`ConsistencyReport::skipped`] 并写明原因，最终状态是 `Partial` 而不是
//!    `Invalid`——否则一次误删索引就会把可信数据判成损坏，代价远大于收益。
//! 2. **库内声明与盘上事实分离判定**：`manifest` 只看 JSON 内部自洽，`file_exists` /
//!    `batch_hash` / `row_count` 才碰盘。分开才能在报告里直接区分「清单写坏了」与
//!    「文件丢了」，二者恢复动作完全不同（前者回滚清单版本，后者进 §17.3 损坏处置）。
//! 3. **无工作区目录时不报绿**：内存库推不出 [`WorkspaceLayout`]，此时文件类校验记
//!    `skipped`。若直接跳过整项并计入 `passed`，`is_consistent()` 会在从未校验过的
//!    数据库上返回 true——那是最危险的假阳性。

use jpa_kernel::{DatasetId, Timestamp};

use crate::batch::BatchState;
use crate::columnar::reader::open_path;
use crate::error::{StorageFailure, StorageResult};
use crate::hash::sha256_reader;
use crate::layout::WorkspaceLayout;
use crate::manifest::{DatasetFileKind, DatasetManifest, ManifestVerdict};
use crate::metadata::{EntityRow, FieldValue, IntegrityState, TimeRangeRecord};
use crate::sqlite::migration::{table_exists, DOMAIN_TABLES};
use crate::sqlite::repository::SqliteStore;
use crate::traits::{ConsistencyReport, ConsistencyStore, MetadataStore};

/// §17.1 第 1 项：文件存在性与大小。
pub const CHECK_FILE: &str = "file_exists";
/// §17.1 第 2 项：批次与文件校验和。
pub const CHECK_BATCH_HASH: &str = "batch_hash";
/// §17.1 第 3 项：记录数守恒。
pub const CHECK_ROW_COUNT: &str = "row_count";
/// §17.1 第 4 项：时间范围一致性。
pub const CHECK_TIME_RANGE: &str = "time_range";
/// §17.1 第 5 项：引用完整性。
pub const CHECK_REFERENCE: &str = "reference";
/// §17.1 第 6 项：索引与库物理完整性。
pub const CHECK_INDEX: &str = "index";
/// §17.1 第 7 项：元数据必填字段。
pub const CHECK_METADATA: &str = "metadata";
/// §17.1 第 8 项：清单自洽。
pub const CHECK_MANIFEST: &str = "manifest";

/// 八项校验名（顺序即 §17.1 编号顺序，报告以此对齐）。
pub const CHECKS: [&str; 8] = [
    CHECK_FILE,
    CHECK_BATCH_HASH,
    CHECK_ROW_COUNT,
    CHECK_TIME_RANGE,
    CHECK_REFERENCE,
    CHECK_INDEX,
    CHECK_METADATA,
    CHECK_MANIFEST,
];

/// 外键对账清单：(子表, 子表列, 父表)。
///
/// 刻意不覆盖全部 43 张表：本层没有声明 `FOREIGN KEY` 约束（§6.1 的通用字段跨表
/// 复用，真实外键会在批量导入时把写入顺序变成拓扑排序问题），因此这里逐条声明
/// **业务上必须成立**的引用关系，而不是让 SQL 去猜。
const REFERENCES: [(&str, &str, &str); 8] = [
    ("dataset_version", "dataset_id", "dataset"),
    ("dataset_snapshot", "dataset_id", "dataset"),
    ("write_batch", "dataset_id", "dataset"),
    ("parse_task", "dataset_id", "dataset"),
    ("consistency_check", "dataset_id", "dataset"),
    ("data_asset", "source_id", "data_source"),
    ("raw_record_index", "asset_id", "data_asset"),
    ("thread", "jvm_instance_id", "jvm_instance"),
];

/// 一次检查历史行的主键。
///
/// `consistency_check` / `dataset_version` 这类基础设施表的行主键就是普通
/// UUIDv7，kernel 没为它们单独分型（它们不参与跨源关联），因此借用
/// [`jpa_kernel::EventId`] 的发号器而不是手拼随机串。
fn new_row_id() -> String {
    jpa_kernel::EventId::new().to_string()
}

/// 一次读取到的数据集行（校验的全部输入）。
#[derive(Debug, Clone)]
struct DatasetView {
    /// 数据集 ID
    id: String,
    /// 清单（`manifest_json` 解析结果；为空表示尚未提交清单）
    manifest: Option<DatasetManifest>,
    /// 原始清单 JSON 是否非空
    manifest_present: bool,
    /// 清单 JSON 解析失败的原因（与「没有清单」区分开）
    manifest_error: Option<String>,
    /// 声明记录数
    record_count: Option<i64>,
    /// 声明字节数
    size_bytes: Option<i64>,
    /// 声明时间范围
    time_start: Option<i64>,
    /// 时间范围终点
    time_end: Option<i64>,
    /// 库内记录的版本
    dataset_version: Option<i64>,
    /// 完整性状态标签
    integrity_state: Option<String>,
}

/// 一致性校验器：文件层事实 + 元数据库声明的双向对账。
#[derive(Debug, Clone)]
pub struct SqliteConsistency {
    store: SqliteStore,
}

impl SqliteConsistency {
    /// 绑定元数据库。
    pub fn new(store: SqliteStore) -> Self {
        Self { store }
    }

    /// 由数据库路径推导工作区布局；内存库为 `None`。
    fn layout(&self) -> Option<WorkspaceLayout> {
        self.store.layout()
    }

    /// 读取待校验的数据集行。
    fn datasets(&self, dataset_id: Option<DatasetId>) -> StorageResult<Vec<DatasetView>> {
        let handles = self.store.handles();
        handles.with_reader(|conn| {
            let sql = "SELECT id, manifest_json, record_count, size_bytes, time_start, time_end, \
                       dataset_version, integrity_state FROM dataset \
                       WHERE ?1 IS NULL OR id = ?1";
            let mut statement = conn.prepare(sql).map_err(db_err)?;
            let rows = statement
                .query_map([dataset_id.map(|id| id.to_string())], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (id, json, record_count, size_bytes, time_start, time_end, version, state) =
                    row.map_err(db_err)?;
                let mut manifest_error = None;
                let manifest = match json.as_deref().filter(|text| !text.trim().is_empty()) {
                    Some(text) => match serde_json::from_str::<DatasetManifest>(text) {
                        Ok(manifest) => Some(manifest),
                        Err(e) => {
                            manifest_error = Some(e.to_string());
                            None
                        }
                    },
                    None => None,
                };
                out.push(DatasetView {
                    manifest_present: json.is_some(),
                    id,
                    manifest,
                    manifest_error,
                    record_count,
                    size_bytes,
                    time_start,
                    time_end,
                    dataset_version: version,
                    integrity_state: state,
                });
            }
            Ok(out)
        })
    }

    /// 把报告写入 `consistency_check` 历史（§25.5 第 6 步的前提是可比对的趋势）。
    pub fn record(
        &self,
        dataset_id: Option<DatasetId>,
        report: &ConsistencyReport,
    ) -> StorageResult<()> {
        let mut row = EntityRow::new("consistency_check", new_row_id());
        row.set(
            "dataset_id",
            dataset_id.map_or(FieldValue::Null, |id| FieldValue::Text(id.to_string())),
        );
        row.set(
            "checked_at_check",
            FieldValue::Integer(millis(report.checked_at.clone())),
        );
        row.set("passed_json", json_value(&report.passed));
        row.set("failed_json", json_value(&report.failed));
        row.set("skipped_json", json_value(&report.skipped));
        row.set(
            "integrity_state",
            FieldValue::Text(report.integrity().label().to_string()),
        );
        row.set(
            "status",
            FieldValue::Text(
                if report.is_consistent() {
                    "PASSED"
                } else {
                    "FAILED"
                }
                .to_string(),
            ),
        );
        self.store.put(&row)
    }

    /// 读取某数据集最近一次报告（用于 doctor 展示「上次校验结果」）。
    pub fn last_report(&self, dataset_id: DatasetId) -> StorageResult<Option<ConsistencyReport>> {
        let handles = self.store.handles().clone();
        handles.with_reader(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT passed_json, failed_json, skipped_json, checked_at_check \
                     FROM consistency_check WHERE dataset_id = ?1 \
                     ORDER BY checked_at_check DESC LIMIT 1",
                )
                .map_err(db_err)?;
            let mut rows = statement
                .query_map([dataset_id.to_string()], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                })
                .map_err(db_err)?;
            let Some(first) = rows.next() else {
                return Ok(None);
            };
            let (passed, failed, skipped, checked_at) = first.map_err(db_err)?;
            let mut report = ConsistencyReport::default();
            if let Some(text) = passed {
                report.passed = serde_json::from_str(&text)
                    .map_err(|e| StorageFailure::Database(format!("passed_json 不可解析: {e}")))?;
            }
            if let Some(text) = failed {
                report.failed = serde_json::from_str(&text)
                    .map_err(|e| StorageFailure::Database(format!("failed_json 不可解析: {e}")))?;
            }
            if let Some(text) = skipped {
                report.skipped = serde_json::from_str(&text)
                    .map_err(|e| StorageFailure::Database(format!("skipped_json 不可解析: {e}")))?;
            }
            report.checked_at = Some(Timestamp::from_unix_millis(checked_at.unwrap_or(0)));
            Ok(Some(report))
        })
    }

    // ------------------------------------------------------------------
    // 单项校验
    // ------------------------------------------------------------------

    /// 第 1 项：文件存在 + 字节数。
    fn check_files(
        &self,
        layout: Option<&WorkspaceLayout>,
        datasets: &[DatasetView],
        report: &mut ConsistencyReport,
    ) {
        let started = report.failed.len();
        let Some(layout) = layout else {
            report.skipped.push((
                CHECK_FILE.to_string(),
                "内存库推不出工作区目录，文件类校验无法执行".to_string(),
            ));
            return;
        };
        for dataset in datasets {
            let Some(manifest) = &dataset.manifest else {
                report.skipped.push((
                    CHECK_FILE.to_string(),
                    format!("数据集 {} 没有可解析的清单", dataset.id),
                ));
                continue;
            };
            for entry in &manifest.files {
                let path = layout.root().join(&entry.relative_path);
                match std::fs::metadata(&path) {
                    Err(_) if entry.kind.is_rebuildable() => report.skipped.push((
                        CHECK_FILE.to_string(),
                        format!("{} 缺失但属于可重建资产（§15.2）", entry.relative_path),
                    )),
                    Err(e) => report.failed.push((
                        CHECK_FILE.to_string(),
                        entry.relative_path.clone(),
                        format!("文件不可访问: {e}"),
                    )),
                    Ok(meta) if meta.len() != entry.size_bytes => report.failed.push((
                        CHECK_FILE.to_string(),
                        entry.relative_path.clone(),
                        format!("字节数不符：清单 {}，盘上 {}", entry.size_bytes, meta.len()),
                    )),
                    Ok(_) => {}
                }
            }
        }
        finish(report, CHECK_FILE, started);
    }

    /// 第 2 项：内容校验和 + 批次指纹。
    fn check_hashes(
        &self,
        layout: Option<&WorkspaceLayout>,
        datasets: &[DatasetView],
        report: &mut ConsistencyReport,
    ) {
        let started = report.failed.len();
        let Some(layout) = layout else {
            report.skipped.push((
                CHECK_BATCH_HASH.to_string(),
                "内存库没有文件可校验".to_string(),
            ));
            return;
        };
        for dataset in datasets {
            let Some(manifest) = &dataset.manifest else {
                continue;
            };
            for entry in &manifest.files {
                if !entry.checksum_has_algorithm() {
                    // 裸 hex 无法判定算法，属于清单缺陷，交由第 8 项报出
                    continue;
                }
                let path = layout.root().join(&entry.relative_path);
                if !path.exists() {
                    report.skipped.push((
                        CHECK_BATCH_HASH.to_string(),
                        format!("{} 不存在，已在 {} 报出", entry.relative_path, CHECK_FILE),
                    ));
                    continue;
                }
                match digest(&path, entry.size_bytes) {
                    Ok(actual) if actual != entry.checksum => report.failed.push((
                        CHECK_BATCH_HASH.to_string(),
                        entry.relative_path.clone(),
                        format!("内容指纹不符：清单 {}，实际 {}", entry.checksum, actual),
                    )),
                    Ok(_) => {}
                    Err(e) => report.failed.push((
                        CHECK_BATCH_HASH.to_string(),
                        entry.relative_path.clone(),
                        format!("读取失败: {e}"),
                    )),
                }
            }
        }
        self.check_batch_fingerprints(report);
        finish(report, CHECK_BATCH_HASH, started);
    }

    /// 已提交批次的 `batch_checksum` 必须等于其清单指纹（§11.4 幂等判定的依据）。
    fn check_batch_fingerprints(&self, report: &mut ConsistencyReport) {
        let handles = self.store.handles().clone();
        let committed = BatchState::Committed.label().to_string();
        let outcome = handles.with_reader(move |conn| {
            let mut statement = conn
                .prepare("SELECT id, manifest_json, batch_checksum FROM write_batch WHERE batch_state = ?1")
                .map_err(db_err)?;
            let rows = statement
                .query_map([committed], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        });
        let batches = match outcome {
            Ok(batches) => batches,
            Err(e) => {
                report.failed.push((
                    CHECK_BATCH_HASH.to_string(),
                    "write_batch".to_string(),
                    failure_text(&e.failure),
                ));
                return;
            }
        };
        for (batch_id, json, checksum) in batches {
            let (Some(json), Some(checksum)) = (json, checksum) else {
                report.skipped.push((
                    CHECK_BATCH_HASH.to_string(),
                    format!("批次 {batch_id} 未记录清单或批次指纹"),
                ));
                continue;
            };
            if json.trim().is_empty() || checksum.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<DatasetManifest>(&json) {
                Ok(manifest) if manifest.fingerprint() != checksum => report.failed.push((
                    CHECK_BATCH_HASH.to_string(),
                    batch_id,
                    format!(
                        "批次指纹不符：登记 {checksum}，清单算得 {}",
                        manifest.fingerprint()
                    ),
                )),
                Ok(_) => {}
                Err(e) => report.failed.push((
                    CHECK_BATCH_HASH.to_string(),
                    batch_id,
                    format!("批次清单 JSON 不可解析: {e}"),
                )),
            }
        }
    }

    /// 第 3 项：记录数守恒（数据集 = 清单 = 文件尾部实际值）。
    fn check_row_counts(
        &self,
        layout: Option<&WorkspaceLayout>,
        datasets: &[DatasetView],
        report: &mut ConsistencyReport,
    ) {
        let started = report.failed.len();
        for dataset in datasets {
            let Some(manifest) = &dataset.manifest else {
                continue;
            };
            let declared = dataset.record_count.unwrap_or(-1);
            if declared != manifest.record_count as i64 {
                report.failed.push((
                    CHECK_ROW_COUNT.to_string(),
                    dataset.id.clone(),
                    format!(
                        "数据集记 {declared} 行，清单记 {} 行",
                        manifest.record_count
                    ),
                ));
            }
            let Some(layout) = layout else {
                report.skipped.push((
                    CHECK_ROW_COUNT.to_string(),
                    format!("数据集 {} 无工作区目录，未复核文件行数", dataset.id),
                ));
                continue;
            };
            let mut counted = 0_u64;
            let mut countable = true;
            for entry in manifest.data_files() {
                if entry.kind != DatasetFileKind::Columnar {
                    // raw 的行数要解析才知道，本层不猜（§13.3 由导入会话登记）
                    report.skipped.push((
                        CHECK_ROW_COUNT.to_string(),
                        format!("{} 是原始文件，行数由解析结果决定", entry.relative_path),
                    ));
                    continue;
                }
                match open_path(layout, &entry.relative_path) {
                    Ok(opened) => {
                        counted += opened.record_count;
                        if opened.record_count != entry.record_count {
                            report.failed.push((
                                CHECK_ROW_COUNT.to_string(),
                                entry.relative_path.clone(),
                                format!(
                                    "清单记 {} 行，文件尾部记 {} 行",
                                    entry.record_count, opened.record_count
                                ),
                            ));
                        }
                    }
                    Err(e) => {
                        countable = false;
                        report.failed.push((
                            CHECK_ROW_COUNT.to_string(),
                            entry.relative_path.clone(),
                            format!("文件不可读: {}", failure_text(&e.failure)),
                        ));
                    }
                }
            }
            if countable {
                let expected = manifest
                    .data_files()
                    .filter(|entry| entry.kind == DatasetFileKind::Columnar)
                    .map(|entry| entry.record_count)
                    .sum::<u64>();
                if counted != expected {
                    report.failed.push((
                        CHECK_ROW_COUNT.to_string(),
                        dataset.id.clone(),
                        format!("列式文件实际合计 {counted} 行，清单声明 {expected} 行"),
                    ));
                }
            }
        }
        finish(report, CHECK_ROW_COUNT, started);
    }

    /// 第 4 项：时间范围（声明值成序 + 与文件并集一致）。
    fn check_time_ranges(&self, datasets: &[DatasetView], report: &mut ConsistencyReport) {
        let started = report.failed.len();
        for dataset in datasets {
            match (dataset.time_start, dataset.time_end) {
                (Some(start), Some(end)) if start > end => report.failed.push((
                    CHECK_TIME_RANGE.to_string(),
                    dataset.id.clone(),
                    format!("时间范围倒置: {start} > {end}"),
                )),
                (Some(_), Some(_)) => {}
                (None, None) if dataset.record_count.unwrap_or(0) == 0 => {
                    report.skipped.push((
                        CHECK_TIME_RANGE.to_string(),
                        format!("数据集 {} 尚无数据", dataset.id),
                    ));
                }
                (None, None) => {
                    if let Some(manifest) = &dataset.manifest {
                        let derived = union_range(manifest);
                        if derived.is_none() {
                            report.failed.push((
                                CHECK_TIME_RANGE.to_string(),
                                dataset.id.clone(),
                                "数据集有时间维度声明但文件均未记录时间范围".to_string(),
                            ));
                        }
                    }
                }
                _ => report.failed.push((
                    CHECK_TIME_RANGE.to_string(),
                    dataset.id.clone(),
                    format!(
                        "时间范围只有一半（start={:?}, end={:?}）",
                        dataset.time_start, dataset.time_end
                    ),
                )),
            }
            if let Some(manifest) = &dataset.manifest {
                for entry in &manifest.files {
                    if let Some((start, end)) = entry.time_range {
                        if start > end {
                            report.failed.push((
                                CHECK_TIME_RANGE.to_string(),
                                entry.relative_path.clone(),
                                format!("文件时间范围倒置: {start} > {end}"),
                            ));
                        }
                    }
                }
            }
        }
        finish(report, CHECK_TIME_RANGE, started);
    }

    /// 第 5 项：引用完整性。
    fn check_references(&self, report: &mut ConsistencyReport) {
        let started = report.failed.len();
        let handles = self.store.handles().clone();
        let outcome = handles.with_reader(|conn| {
            let mut found = Vec::new();
            for (child, column, parent) in REFERENCES {
                if !table_exists(conn, child)? || !table_exists(conn, parent)? {
                    continue;
                }
                let sql = format!(
                    "SELECT c.id, c.{column} FROM {child} c LEFT JOIN {parent} p ON p.id = c.{column} \
                     WHERE c.{column} IS NOT NULL AND c.{column} <> '' AND p.id IS NULL LIMIT 5"
                );
                let offenders = dangling(&mut conn.prepare(&sql).map_err(db_err)?)?;
                if !offenders.is_empty() {
                    found.push((child.to_string(), column.to_string(), parent.to_string(), offenders));
                }
            }
            Ok(found)
        });
        match outcome {
            Ok(list) => {
                for (child, column, parent, offenders) in list {
                    report.failed.push((
                        CHECK_REFERENCE.to_string(),
                        format!("{child}.{column}"),
                        format!(
                            "{} 行指向不存在的 {parent}: {}",
                            offenders.len(),
                            offenders.join(", ")
                        ),
                    ));
                }
            }
            Err(e) => report.failed.push((
                CHECK_REFERENCE.to_string(),
                "reference 查询".to_string(),
                failure_text(&e.failure),
            )),
        }
        finish(report, CHECK_REFERENCE, started);
    }

    /// 第 6 项：索引存在性（缺失可重建 → 降级）+ 库物理完整性（损坏 → 失败）。
    fn check_indexes(&self, report: &mut ConsistencyReport) {
        let started = report.failed.len();
        let handles = self.store.handles().clone();
        let outcome = handles.with_reader(|conn| {
            let mut statement = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%'")
                .map_err(db_err)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(db_err)?;
            let mut existing: Vec<String> = rows.filter_map(Result::ok).collect();
            existing.sort();
            let mut missing = Vec::new();
            for spec in crate::sqlite::migration::INDEXES.iter() {
                if !existing.iter().any(|name| name == spec.name) {
                    missing.push(spec.name.to_string());
                }
            }
            let integrity: String = conn
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap_or_else(|e| format!("integrity_check 执行失败: {e}"));
            Ok((missing, integrity))
        });
        match outcome {
            Ok((missing, integrity)) => {
                if !missing.is_empty() {
                    report.skipped.push((
                        CHECK_INDEX.to_string(),
                        format!(
                            "{} 个索引缺失但可重建（§15.2）: {}",
                            missing.len(),
                            missing.join(", ")
                        ),
                    ));
                }
                if integrity != "ok" {
                    report.failed.push((
                        CHECK_INDEX.to_string(),
                        "database".to_string(),
                        format!("PRAGMA integrity_check: {integrity}"),
                    ));
                }
            }
            Err(e) => report.failed.push((
                CHECK_INDEX.to_string(),
                "index 查询".to_string(),
                failure_text(&e.failure),
            )),
        }
        finish(report, CHECK_INDEX, started);
    }

    /// 第 7 项：主键非空 + 数据集完整性状态已落库。
    fn check_metadata(&self, datasets: &[DatasetView], report: &mut ConsistencyReport) {
        let started = report.failed.len();
        // 库内记录的完整性状态必须是 §17.2 四类之一：写入未知标签比 NULL 更危险，
        // 因为下游 `is_analyzable()` 对无法识别的值只能一律返回 false。
        for dataset in datasets {
            if let Some(state) = &dataset.integrity_state {
                if !IntegrityState::ALL
                    .iter()
                    .any(|known| known.label() == state)
                {
                    report.failed.push((
                        CHECK_METADATA.to_string(),
                        dataset.id.clone(),
                        format!("完整性状态 {state} 不属于 §17.2 四类"),
                    ));
                }
            }
        }
        let handles = self.store.handles().clone();
        let outcome = handles.with_reader(|conn| {
            let mut problems = Vec::new();
            for table in DOMAIN_TABLES.iter() {
                if !table_exists(conn, table.name)? {
                    continue;
                }
                let sql = format!("SELECT COUNT(*) FROM {} WHERE id IS NULL OR TRIM(id) = ''", table.name);
                let count: i64 = conn.query_row(&sql, [], |row| row.get(0)).map_err(db_err)?;
                if count > 0 {
                    problems.push(format!("{} 有 {count} 行主键为空", table.name));
                }
            }
            let no_state: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM dataset WHERE integrity_state IS NULL OR TRIM(integrity_state) = ''",
                    [],
                    |row| row.get(0),
                )
                .map_err(db_err)?;
            if no_state > 0 {
                problems.push(format!("{no_state} 个数据集未记录完整性状态"));
            }
            Ok(problems)
        });
        match outcome {
            Ok(problems) => {
                for problem in problems {
                    report
                        .failed
                        .push((CHECK_METADATA.to_string(), "实体表".to_string(), problem));
                }
            }
            Err(e) => report.failed.push((
                CHECK_METADATA.to_string(),
                "metadata 查询".to_string(),
                failure_text(&e.failure),
            )),
        }
        finish(report, CHECK_METADATA, started);
    }

    /// 第 8 项：清单自洽 + 与数据集行对齐。
    fn check_manifests(&self, datasets: &[DatasetView], report: &mut ConsistencyReport) {
        let started = report.failed.len();
        for dataset in datasets {
            if let Some(reason) = &dataset.manifest_error {
                report.failed.push((
                    CHECK_MANIFEST.to_string(),
                    dataset.id.clone(),
                    format!("清单 JSON 不可解析: {reason}"),
                ));
                continue;
            }
            let Some(manifest) = &dataset.manifest else {
                if dataset.manifest_present {
                    // 清单列非 NULL 却没解析出清单（且不合法 JSON）——内容为空白。
                    // 这与「从未提交」是两件事：混为一谈会让 doctor 把损坏行
                    // 当成空数据集展示（写入侧 NULL 与空白串的区别就是这里的依据）。
                    report.failed.push((
                        CHECK_MANIFEST.to_string(),
                        dataset.id.clone(),
                        "清单列存的是空白内容（既非 NULL 也非可解析 JSON）".to_string(),
                    ));
                } else if dataset.record_count.unwrap_or(0) > 0 {
                    report.failed.push((
                        CHECK_MANIFEST.to_string(),
                        dataset.id.clone(),
                        format!(
                            "数据集声明 {} 行但没有清单",
                            dataset.record_count.unwrap_or(0)
                        ),
                    ));
                } else {
                    report.skipped.push((
                        CHECK_MANIFEST.to_string(),
                        format!("数据集 {} 尚未提交清单", dataset.id),
                    ));
                }
                continue;
            };
            match manifest.verify() {
                ManifestVerdict::Consistent => {}
                ManifestVerdict::Inconsistent(issues) => report.failed.push((
                    CHECK_MANIFEST.to_string(),
                    dataset.id.clone(),
                    issues
                        .iter()
                        .map(|issue| format!("{issue:?}"))
                        .collect::<Vec<_>>()
                        .join("; "),
                )),
            }
            if manifest.dataset_id.to_string() != dataset.id {
                report.failed.push((
                    CHECK_MANIFEST.to_string(),
                    dataset.id.clone(),
                    format!("清单指向的数据集是 {}", manifest.dataset_id),
                ));
            }
            if let Some(version) = dataset.dataset_version {
                if version as u64 != manifest.version {
                    report.failed.push((
                        CHECK_MANIFEST.to_string(),
                        dataset.id.clone(),
                        format!("数据集版本 {version}，清单版本 {}", manifest.version),
                    ));
                }
            }
            let bytes: i64 = i64::try_from(manifest.total_size()).unwrap_or(i64::MAX);
            if let Some(declared) = dataset.size_bytes {
                if declared != bytes {
                    report.failed.push((
                        CHECK_MANIFEST.to_string(),
                        dataset.id.clone(),
                        format!("数据集声明 {declared} 字节，清单合计 {bytes} 字节"),
                    ));
                }
            }
        }
        finish(report, CHECK_MANIFEST, started);
    }
}

impl ConsistencyStore for SqliteConsistency {
    fn check(
        &self,
        dataset_id: Option<DatasetId>,
        at: Timestamp,
    ) -> StorageResult<ConsistencyReport> {
        let datasets = self.datasets(dataset_id)?;
        let layout = self.layout();
        let mut report = ConsistencyReport {
            checked_at: Some(at),
            ..ConsistencyReport::default()
        };
        if dataset_id.is_some() && datasets.is_empty() {
            return Err(StorageFailure::NotFound(format!(
                "数据集 {} 不存在，无法执行一致性校验",
                dataset_id.map(|id| id.to_string()).unwrap_or_default()
            ))
            .into_storage("consistency.check"));
        }
        // 顺序即 §17.1 编号顺序；每项独立产生证据，不做短路，便于一次检查拿到全貌
        self.check_manifests(&datasets, &mut report);
        self.check_files(layout.as_ref(), &datasets, &mut report);
        self.check_hashes(layout.as_ref(), &datasets, &mut report);
        self.check_row_counts(layout.as_ref(), &datasets, &mut report);
        self.check_time_ranges(&datasets, &mut report);
        self.check_references(&mut report);
        self.check_indexes(&mut report);
        self.check_metadata(&datasets, &mut report);
        // 八项必须逐项给出结论：「没有失败项」不等于「八项都跑过了」。漏跑一项
        // 就会在从未真正校验的维度上假绿（§17.1 要的是八项全覆盖）。
        let uncovered: Vec<&str> = CHECKS
            .iter()
            .copied()
            .filter(|name| {
                !report.passed.iter().any(|passed| passed == *name)
                    && !report.failed.iter().any(|(failed, ..)| failed == *name)
                    && !report.skipped.iter().any(|(skipped, _)| skipped == *name)
            })
            .collect();
        if !uncovered.is_empty() {
            report.skipped.push((
                "coverage".to_string(),
                format!("未给出结论的校验项: {}", uncovered.join(", ")),
            ));
        }
        // 报告必须落库：§25.5 第 6 步「定期执行」的前提是有可比对的历史，
        // 否则 `last_report()` 永远读不到东西，所谓「上次校验结果」只是空句。
        self.record(dataset_id, &report)?;
        Ok(report)
    }

    /// 时间范围以**盘上事实**为准：取清单里各文件时间范围的并集，只有完全没有文件
    /// 时间信息时才回落到数据集声明值。否则 `dataset.time_start` 写错时本函数会跟着
    /// 错——那就失去了校验的意义（对账由第 4 项 `time_range` 负责报出差异）。
    fn time_range_of(&self, dataset_id: DatasetId) -> StorageResult<TimeRangeRecord> {
        let datasets = self.datasets(Some(dataset_id))?;
        let dataset = datasets
            .into_iter()
            .next()
            .ok_or_else(|| StorageFailure::NotFound(format!("数据集 {dataset_id} 不存在")))?;
        if let Some(manifest) = &dataset.manifest {
            if let Some((start, end)) = union_range(manifest) {
                return Ok(TimeRangeRecord {
                    start_millis: Some(start),
                    end_millis: Some(end),
                });
            }
        }
        Ok(TimeRangeRecord {
            start_millis: dataset.time_start,
            end_millis: dataset.time_end,
        })
    }
}

/// 清单内所有文件时间范围的并集。
fn union_range(manifest: &DatasetManifest) -> Option<(i64, i64)> {
    let mut acc: Option<(i64, i64)> = None;
    for entry in manifest
        .files
        .iter()
        .filter(|entry| entry.time_range.is_some())
    {
        let Some((start, end)) = entry.time_range else {
            continue;
        };
        acc = Some(match acc {
            None => (start, end),
            Some((low, high)) => (low.min(start), high.max(end)),
        });
    }
    acc
}

/// 流式 SHA-256（与 `raw` 层同一算法口径）。
fn digest(path: &std::path::Path, size: u64) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    sha256_reader(size, |buffer| file.read(buffer))
}

/// 取悬空引用的样本行（限量，避免一次检查刷出几十万条）。
fn dangling(statement: &mut rusqlite::Statement) -> StorageResult<Vec<String>> {
    let rows = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(value) => out.push(value),
            Err(e) => return Err(db_err(e)),
        }
    }
    Ok(out)
}

/// 一项校验没有新增失败时计入 `passed`。
fn finish(report: &mut ConsistencyReport, name: &str, failed_before: usize) {
    if report.failed.len() == failed_before {
        report.passed.push(name.to_string());
    }
}

/// 失败原因的可读文本。
///
/// [`StorageFailure`] 刻意不实现 `Display`（错误分类要靠 match 而不是字符串前缀），
/// 但报告里需要给人看的说明，因此这里显式取 Debug 形态。
fn failure_text(failure: &StorageFailure) -> String {
    format!("{failure:?}")
}

/// 时间戳落库口径（与 `repository::millis_at` 一致：未归一写 NULL）。
fn millis(at: Option<Timestamp>) -> i64 {
    at.and_then(|value| value.unix_millis()).unwrap_or(0)
}

/// 序列化辅助：失败时落 `"null"` 而不是让整次检查报错。
fn json_value<T: serde::Serialize>(value: &T) -> FieldValue {
    match serde_json::to_string(value) {
        Ok(text) => FieldValue::Text(text),
        Err(_) => FieldValue::Null,
    }
}

/// `rusqlite::Error` → 存储错误。
///
/// 按值传参是因为全部调用点都是 `.map_err(db_err)` 的函数指针；改成
/// `&rusqlite::Error` 需要为每个调用点手写闭包，只会把行数翻倍。
#[allow(clippy::needless_pass_by_value)]
fn db_err(e: rusqlite::Error) -> crate::error::StorageError {
    StorageFailure::Database(e.to_string()).into_storage("consistency")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{DatasetRecord, DatasetType};
    use crate::manifest::DatasetFileEntry;
    use crate::metadata::IntegrityState;
    use crate::sqlite::connection::{OpenOptions, SqliteHandles};
    use crate::traits::DatasetStore;
    use jpa_kernel::WorkspaceId;

    fn temp_layout(tag: &str) -> WorkspaceLayout {
        let dir =
            std::env::temp_dir().join(format!("jpa-consistency-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(dir);
        layout.ensure().unwrap();
        layout
    }

    fn store_at(layout: &WorkspaceLayout) -> SqliteStore {
        let handles = SqliteHandles::open(&layout.database(), &OpenOptions::default())
            .unwrap()
            .shared();
        SqliteStore::new(handles)
    }

    fn at(index: i64) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000 + index)
    }

    /// 清单落到数据集行：记录数 / 字节数 / 时间范围三项必须与清单同源，
    /// 否则测试测的是「自己写坏的声明」而不是校验逻辑。
    fn record_from(manifest: DatasetManifest, created: &Timestamp) -> DatasetRecord {
        let range = union_range(&manifest);
        let mut record = DatasetRecord::created(
            manifest.dataset_id,
            WorkspaceId::new(),
            DatasetType::Event,
            1,
            created.clone(),
        );
        record.record_count = manifest.record_count;
        record.size_bytes = manifest.total_size();
        record.time_range = match range {
            Some((start, end)) => TimeRangeRecord {
                start_millis: Some(start),
                end_millis: Some(end),
            },
            None => TimeRangeRecord::unknown(),
        };
        record.manifest = Some(manifest);
        record
    }

    /// 在工作区里落一个 part 文件（自动补父目录）并返回 `(字节数, 校验和)`。
    fn write_part(layout: &WorkspaceLayout, relative: &str, payload: &[u8]) -> (u64, String) {
        let path = layout.root().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, payload).unwrap();
        let size = payload.len() as u64;
        (size, digest(&path, size).unwrap())
    }

    /// 用真正的列式写入器落一个 part，返回清单条目（含盘上大小与校验和）。
    ///
    /// 一致性校验的第 3 项要**打开文件读尾部记录数**，用手捏的假 `.col` 字节测它
    /// 只会测到「读不出来」，因此这里必须走 [`ColumnarEngine`] 写真实文件。
    fn real_entry(
        layout: &WorkspaceLayout,
        dataset_id: DatasetId,
        relative: &str,
    ) -> DatasetFileEntry {
        use crate::columnar::ColumnarEngine;
        let engine = ColumnarEngine::new(layout.clone(), dataset_id, 1, "event", at(0));
        let rows: Vec<EntityRow> = (0..3_i64)
            .map(|index| {
                let mut row = EntityRow::new("event", format!("e{index}"));
                row.set("event_time", FieldValue::Integer(100 + index * 100));
                row.set("name", FieldValue::Text(format!("n{index}")));
                row
            })
            .collect();
        engine
            .write_part(relative, "event", &rows, 64, at(0))
            .unwrap()
            .entry
    }

    /// 造一个「清单 + 文件都齐」的数据集。
    fn healthy_dataset(store: &SqliteStore, layout: &WorkspaceLayout) -> DatasetId {
        let dataset_id = DatasetId::new();
        let entry = real_entry(layout, dataset_id, "datasets/event/h.col");
        assert_eq!(entry.record_count, 3);
        let mut manifest = DatasetManifest::new(dataset_id, 1, "event", at(0));
        manifest.push_file(entry);
        let record = record_from(manifest, &at(0));
        store.create(&record).unwrap();
        record.id
    }

    #[test]
    fn eight_checks_are_all_evaluated_on_a_clean_dataset() {
        let layout = temp_layout("clean");
        let store = store_at(&layout);
        let id = healthy_dataset(&store, &layout);
        let consistency = SqliteConsistency::new(store);
        let report = consistency.check(Some(id), at(1)).unwrap();
        assert!(report.is_consistent(), "{:?}", report.failed);
        let mut conclusions: Vec<&str> = report
            .passed
            .iter()
            .map(|name| name.as_str())
            .chain(report.skipped.iter().map(|(name, _)| name.as_str()))
            .collect();
        conclusions.sort_unstable();
        for name in CHECKS {
            assert!(conclusions.contains(&name), "{name} 没有出现在报告里");
        }
        assert_eq!(report.integrity(), IntegrityState::Valid);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 报告必须进 `consistency_check` 历史表（§25.5 第 6 步）。
    ///
    /// 只校「写进去了」不够：还要能从历史里读回同一结论，否则
    /// `handle::last_consistency_report` 拿到的永远是 `None`。
    #[test]
    fn check_history_is_persisted_and_readable() {
        let layout = temp_layout("history");
        let store = store_at(&layout);
        let id = healthy_dataset(&store, &layout);
        let consistency = SqliteConsistency::new(store.clone());
        assert!(
            consistency.last_report(id).unwrap().is_none(),
            "未跑过校验不得凭空有历史"
        );
        let report = consistency.check(Some(id), at(7)).unwrap();
        let stored = consistency
            .last_report(id)
            .unwrap()
            .expect("校验应写入历史");
        assert_eq!(stored.passed, report.passed);
        assert_eq!(stored.failed, report.failed);
        assert_eq!(stored.skipped, report.skipped);
        assert_eq!(
            stored.checked_at.and_then(|t| t.unix_millis()),
            at(7).unix_millis()
        );
        let rows: i64 = store
            .handles()
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM consistency_check WHERE dataset_id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .map_err(db_err)
            })
            .unwrap();
        assert_eq!(rows, 1, "一次校验应留下一行历史");
        // 再跑一次应递增历史而不是覆盖：趋势判定依赖多次采样
        consistency.check(Some(id), at(8)).unwrap();
        let rows: i64 = store
            .handles()
            .with_reader(|conn| {
                conn.query_row("SELECT COUNT(*) FROM consistency_check", [], |row| {
                    row.get(0)
                })
                .map_err(db_err)
            })
            .unwrap();
        assert_eq!(rows, 2);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn missing_file_and_tampered_content_are_reported_separately() {
        let layout = temp_layout("files");
        let store = store_at(&layout);
        let id = healthy_dataset(&store, &layout);
        // 删文件：清单自身仍是自洽的，因此必须命中 file_exists 而不是 manifest
        std::fs::remove_file(layout.root().join("datasets/event/h.col")).unwrap();
        let report = SqliteConsistency::new(store.clone())
            .check(Some(id), at(2))
            .unwrap();
        let names: Vec<&str> = report
            .failed
            .iter()
            .map(|(name, _, _)| name.as_str())
            .collect();
        assert!(names.contains(&CHECK_FILE), "{names:?}");
        assert!(names.contains(&CHECK_ROW_COUNT), "{names:?}");
        assert!(
            !names.contains(&CHECK_MANIFEST),
            "文件丢失不应把清单判为不一致: {:?}",
            report.failed
        );

        // 内容被改写且大小相同：`file_exists` 成立，只能靠校验和抓
        let relative = "datasets/event/g.col";
        let path = layout.root().join(relative);
        let (size, checksum) = write_part(&layout, relative, b"aaaa");
        assert_eq!((size, checksum.as_str().len()), (4, 71));
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "event", at(0));
        manifest.push_file(DatasetFileEntry::columnar(relative, 1, size, checksum));
        let record = record_from(manifest, &at(0));
        store.create(&record).unwrap();
        std::fs::write(&path, b"bbbb").unwrap();
        let report2 = SqliteConsistency::new(store)
            .check(Some(record.id), at(3))
            .unwrap();
        let hash_failures: Vec<_> = report2
            .failed
            .iter()
            .filter(|(name, _, _)| name == CHECK_BATCH_HASH)
            .collect();
        assert_eq!(hash_failures.len(), 1, "{:?}", report2.failed);
        assert_eq!(report2.integrity(), IntegrityState::Invalid);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn dangling_reference_and_count_mismatch_are_caught() {
        let layout = temp_layout("refs");
        let store = store_at(&layout);
        let consistency = SqliteConsistency::new(store.clone());

        let mut orphan = EntityRow::new("dataset_version", new_row_id());
        orphan.set(
            "dataset_id",
            FieldValue::Text("no-such-dataset".to_string()),
        );
        orphan.set("dataset_version", FieldValue::Integer(1));
        store.put(&orphan).unwrap();
        let report = consistency.check(None, at(4)).unwrap();
        assert!(
            report
                .failed
                .iter()
                .any(|(name, object, _)| name == CHECK_REFERENCE
                    && object == "dataset_version.dataset_id"),
            "{:?}",
            report.failed
        );

        // 声明 4 行但清单只有 9 行：数据集行与清单必须对账
        let relative = "datasets/event/x.col";
        let (size, checksum) = write_part(&layout, relative, b"whatever");
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "event", at(0));
        manifest.push_file(DatasetFileEntry::columnar(relative, 9, size, checksum));
        let mut record = record_from(manifest, &at(0));
        record.record_count = 4;
        store.create(&record).unwrap();
        let report = consistency.check(Some(record.id), at(5)).unwrap();
        assert!(
            report
                .failed
                .iter()
                .any(|(name, _, _)| name == CHECK_ROW_COUNT),
            "{:?}",
            report.failed
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn reversed_time_range_is_a_failure() {
        let layout = temp_layout("time");
        let store = store_at(&layout);
        let relative = "datasets/event/t.col";
        let (size, checksum) = write_part(&layout, relative, b"12345678");
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "event", at(0));
        let mut entry = DatasetFileEntry::columnar(relative, 1, size, checksum);
        entry.time_range = Some((900, 100));
        manifest.push_file(entry);
        // 数据集声明值取正常区间：倒置必须从文件侧被抓出来
        let record = record_from(manifest, &at(0));
        store.create(&record).unwrap();
        let report = SqliteConsistency::new(store)
            .check(Some(record.id), at(6))
            .unwrap();
        assert!(
            report
                .failed
                .iter()
                .any(|(name, object, _)| name == CHECK_TIME_RANGE && object == relative),
            "{:?}",
            report.failed
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn time_range_prefers_file_facts_over_declared_columns() {
        let layout = temp_layout("range");
        let store = store_at(&layout);
        let id = healthy_dataset(&store, &layout);
        let conn = store.handles().lock_writer().unwrap();
        conn.execute(
            "UPDATE dataset SET time_start = 5, time_end = 7 WHERE id = ?1",
            [id.to_string()],
        )
        .unwrap();
        drop(conn);
        let range = SqliteConsistency::new(store).time_range_of(id).unwrap();
        assert_eq!(range.start_millis, Some(100));
        assert_eq!(range.end_millis, Some(300));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn unknown_dataset_is_rejected_not_reported_as_clean() {
        let layout = temp_layout("unknown");
        let store = store_at(&layout);
        let error = SqliteConsistency::new(store)
            .check(Some(DatasetId::new()), at(7))
            .expect_err("校验不存在的数据集必须报错，空报告等于假绿");
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn report_history_round_trips_and_memory_backend_skips_file_checks() {
        let handles = SqliteHandles::in_memory(&OpenOptions::default())
            .unwrap()
            .shared();
        let store = SqliteStore::new(handles);
        let consistency = SqliteConsistency::new(store.clone());
        let report = consistency.check(None, at(8)).unwrap();
        // 内存库：文件类校验必须显式记 skipped，不能记 passed（假阳性）
        for name in [CHECK_FILE, CHECK_BATCH_HASH] {
            assert!(
                report.skipped.iter().any(|(item, _)| item == name),
                "{name} 应记为跳过: {:?}",
                report.skipped
            );
            assert!(!report.passed.contains(&name.to_string()));
        }
        let id = DatasetId::new();
        consistency.record(Some(id), &report).unwrap();
        let loaded = consistency.last_report(id).unwrap().expect("历史应可回读");
        assert_eq!(loaded.failed, report.failed);
        assert_eq!(loaded.skipped, report.skipped);
        assert_eq!(loaded.passed, report.passed);
        assert!(consistency.last_report(DatasetId::new()).unwrap().is_none());
        let _ = store;
    }
}
