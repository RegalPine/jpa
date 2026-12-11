//! 自研分块列式文件（JPA-07-005 §7/§8、ADR-004 D1/D3、WP-P2-009）。
//!
//! ## 为什么不是 Parquet
//!
//! ADR-004 的 B 臂已用 POC-07 十场景验证过分块列式可行，但本机 cargo 缓存内
//! 没有 `arrow` / `parquet`（计划的无网约束，登记为 R-22），因此本轮按 §8 的
//! 契约实装自有格式，并用 [`crate::traits::ColumnarStore`] 保留替换点：
//! 上层只认 trait，未来换 Parquet 不改调用方。
//!
//! ## 语义锚点
//!
//! | 本实现 | Parquet 对应 | 规范出处 |
//! |---|---|---|
//! | part 文件 | Row Group / 文件 | §8.1 目录结构 |
//! | block（默认 65 536 行） | Row Group | §8.3、ADR-004 第 5 节 |
//! | 列级 deflate 负载 | Page + 压缩 | §8.4 |
//! | 块内 min/max + null_count | Zone map / 统计 | §12.3 谓词下推 |
//! | 文件尾目录 | Footer | §11.6 Manifest |
//!
//! 未实现（P3 换 Parquet 时补齐，登记进交付物清单）：嵌套类型、字典编码、
//! RLE、ZSTD/LZ4、延迟物化、列裁剪之外的表达式下推。
//!
//! ## 分工
//!
//! - [`schema`]：列类型与 schema 演进（§7.4/§7.5），权威来源是 SQLite 建表目录；
//! - [`writer`]：编码与原子发布（§11.5），写完回读逐块校验 CRC 才允许进入清单；
//! - [`reader`]：按块有界读、块级跳过、投影（§12.3，D-14：不用 mmap）；
//! - [`compaction`]：小文件合并与清单原子切换（§8.5）。

use std::sync::Mutex;

use jpa_kernel::{DatasetId, Timestamp};

use crate::error::{StorageFailure, StorageResult};
use crate::layout::WorkspaceLayout;
use crate::manifest::{DatasetFileEntry, DatasetManifest};
use crate::metadata::EntityRow;
use crate::traits::{BlockSummary, ColumnFilter, ColumnarStore, CompactionOutcome, ScanReport};

pub(crate) mod compaction;
pub(crate) mod reader;
pub(crate) mod schema;
pub(crate) mod writer;

/// 文件头魔数。
pub const HEADER_MAGIC: [u8; 4] = *b"JCOL";
/// 块魔数（块头与块尾各一份，用于边界自检）。
pub const BLOCK_MAGIC: [u8; 4] = *b"JBLK";
/// 文件尾魔数。
pub const FOOTER_MAGIC: [u8; 4] = *b"JCFT";
/// 格式版本：列编码、目录布局任一变化都要 +1（§7.5 不兼容演进）。
pub const FORMAT_VERSION: u16 = 1;
/// 目录单项字节数：`offset u64 + length u32 + rows u32 + crc32 u32`。
pub const DIR_ENTRY_BYTES: usize = 8 + 4 + 4 + 4;
/// 块尾固定字节数：`block_crc u32 + head_crc u32 + head_len u32 + block_len u32 +
/// magic u32`。
///
/// `head_crc` / `head_len` 是为了让**被跳过的块**也受校验：块级跳过只读块尾和头区，
/// 若整块 CRC 是唯一防线，跳过决策就等于建立在没有校验的统计字节上——统计被改写
/// 时表现是「安静地少几行」，本层最坏的一类故障。
pub const BLOCK_TAIL_BYTES: usize = 4 * 5;
/// 文件尾固定字节数：`record_count u64 + block_count u32 + directory_len u32 +
/// footer_crc u32 + magic u32`。
pub const FOOTER_TAIL_BYTES: usize = 8 + 4 + 4 + 4 + 4;
/// 压缩标签：未压缩。
pub const COMP_NONE: u8 = 0;
/// 压缩标签：deflate（flate2 zlib，ADR-004 已验证的纯 Rust 选择）。
pub const COMP_DEFLATE: u8 = 1;

/// 列式写入引擎：一个数据集版本一个句柄。
///
/// 之所以把 `dataset_id / version` 绑在构造期而不是方法参数：§11.5 的提交点要求
/// 「本轮写了哪些 part」是一个整体，多次 [`ColumnarStore::write`] 必须累积进同一份
/// 清单，而不是让调用方自己拼接——拼接就会漏文件。
#[derive(Debug)]
pub struct ColumnarEngine {
    /// 工作区布局
    layout: WorkspaceLayout,
    /// 目标数据集
    dataset_id: DatasetId,
    /// 目标数据集版本
    version: u64,
    /// 累积中的清单
    manifest: Mutex<DatasetManifest>,
}

impl ColumnarEngine {
    /// 为某数据集版本建立写入句柄。
    pub fn new(
        layout: WorkspaceLayout,
        dataset_id: DatasetId,
        version: u64,
        schema_id: impl Into<String>,
        at: Timestamp,
    ) -> Self {
        Self {
            layout,
            dataset_id,
            version,
            manifest: Mutex::new(DatasetManifest::new(dataset_id, version, schema_id, at)),
        }
    }

    /// 当前累积的清单。
    pub fn manifest(&self) -> DatasetManifest {
        self.manifest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 解析 `schema_id`：目录内表名走 DDL 权威，否则从数据推断。
    fn resolve_schema(
        &self,
        schema_id: &str,
        rows: &[EntityRow],
    ) -> StorageResult<schema::ColumnSchema> {
        if let Some(from_catalog) = schema::ColumnSchema::from_catalog(schema_id) {
            // 目录命中但数据里有目录没有的列 → 报错，不能让调用方以为写进去了
            from_catalog.validate_rows(rows)?;
            return Ok(from_catalog);
        }
        schema::ColumnSchema::infer(schema_id, rows)
    }

    /// 写入并累积一个 part，返回文件级产物（清单条目 + 块摘要）。
    pub fn write_part(
        &self,
        relative_path: &str,
        schema_id: &str,
        rows: &[EntityRow],
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<writer::PartOutcome> {
        let resolved = self.resolve_schema(schema_id, rows)?;
        let outcome = writer::write_part(
            &self.layout,
            relative_path,
            &resolved,
            rows,
            target_block_rows,
            at,
        )?;
        self.push_entry(&outcome.entry, &resolved);
        Ok(outcome)
    }

    /// 把 part 追加进清单，并把该文件的 schema 记进清单的 `schema_id` 一致性检查。
    fn push_entry(&self, entry: &DatasetFileEntry, resolved: &schema::ColumnSchema) {
        let mut manifest = self
            .manifest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if manifest.schema_id != resolved.schema_id && manifest.files.is_empty() {
            // 首块决定清单 schema 标识，后续块必须一致
            manifest.schema_id = resolved.schema_id.clone();
        }
        manifest.push_file(entry.clone());
    }

    /// 读取一个 part 的全部行与块计数（`scan_report` 与 compaction 共用）。
    pub fn read_part(
        &self,
        relative_path: &str,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<reader::ScanOutcome> {
        reader::scan_path(&self.layout, relative_path, filters, projection)
    }

    /// 清单必须属于本句柄绑定的数据集版本（§11.5）。
    ///
    /// 没有这道守卫，一个误用的句柄就能把 A 数据集的 part 路径写进 B 的清单，
    /// 而两边看起来都“成功”了——提交后表观为「文件丢失」，调查方向完全错。
    fn ensure_manifest_identity(&self, manifest: &DatasetManifest) -> StorageResult<()> {
        if manifest.dataset_id != self.dataset_id || manifest.version != self.version {
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::DatasetVersion,
                format!(
                    "句柄绑定 {}/v{}，但清单声明 {}/v{}",
                    self.dataset_id, self.version, manifest.dataset_id, manifest.version
                ),
            )
            .into_storage("columnar.identity"));
        }
        Ok(())
    }
}

impl ColumnarStore for ColumnarEngine {
    fn write(
        &self,
        relative_path: &str,
        schema_id: &str,
        rows: &[EntityRow],
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<DatasetManifest> {
        self.write_part(relative_path, schema_id, rows, target_block_rows, at)?;
        Ok(self.manifest())
    }

    fn scan(
        &self,
        manifest: &DatasetManifest,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<Vec<EntityRow>> {
        // 只保留一条读取路径：`scan` 曾是独立实现，两份循环意味着「修了跳过
        // 逻辑忘了改另一份」——下推正确性不容两套真相。
        self.scan_report(manifest, filters, projection)
            .map(|report| report.rows)
    }

    fn scan_report(
        &self,
        manifest: &DatasetManifest,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<ScanReport> {
        self.ensure_manifest_identity(manifest)?;
        let missing = missing_parts(&self.layout, manifest);
        if !missing.is_empty() {
            // 先把全部缺失项列出再报错：逐文件失败会让调用方修一个跑一次，
            // 而清单与盘面的差异通常是一次事故造成的
            return Err(StorageFailure::Integrity(
                crate::error::IntegrityTarget::FileHash,
                format!("清单声明的列式文件不存在：{}", missing.join(", ")),
            )
            .into_storage("columnar.scan"));
        }
        let mut out = ScanReport {
            records_in_file: manifest.record_count,
            schema_id: manifest.schema_id.clone(),
            ..ScanReport::default()
        };
        for entry in &manifest.files {
            if entry.kind != crate::manifest::DatasetFileKind::Columnar {
                // 原始文件与索引不由列式引擎解释（§4.1 五层各管一段）
                continue;
            }
            let scanned = self.read_part(&entry.relative_path, filters, projection)?;
            if scanned.record_count != entry.record_count {
                return Err(StorageFailure::Integrity(
                    crate::error::IntegrityTarget::RecordCount,
                    format!(
                        "{} 清单记 {} 行，实际读出 {} 行",
                        entry.relative_path, entry.record_count, scanned.record_count
                    ),
                )
                .into_storage("columnar.scan"));
            }
            out.blocks_total += scanned.blocks_total;
            out.blocks_decoded += scanned.blocks_decoded;
            out.rows.extend(scanned.rows);
        }
        Ok(out)
    }

    fn inspect(&self, relative_path: &str) -> StorageResult<Vec<BlockSummary>> {
        reader::inspect_path(&self.layout, relative_path).map(|opened| opened.blocks)
    }

    fn compact(
        &self,
        inputs: &[String],
        output: &str,
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<CompactionOutcome> {
        let current = self.manifest();
        let outcome = compaction::compact_report(
            &self.layout,
            &current,
            inputs,
            output,
            target_block_rows,
            at,
        )?;
        // 合并后旧文件已从清单消失，同步重设累积器：否则下一次 `write` 会把
        // 已被顶替的 part 再加回去，等于把合并回滚了一次
        *self
            .manifest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome.manifest.clone();
        Ok(outcome)
    }
}

/// 列出清单里声明但盘上不存在的列式文件（§17.1 文件存在性检查）。
pub(crate) fn missing_parts(layout: &WorkspaceLayout, manifest: &DatasetManifest) -> Vec<String> {
    manifest
        .files
        .iter()
        .filter(|entry| entry.kind == crate::manifest::DatasetFileKind::Columnar)
        .filter(|entry| !layout.root().join(&entry.relative_path).exists())
        .map(|entry| entry.relative_path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::FieldValue;
    use crate::traits::FilterOp;

    fn layout(tag: &str) -> WorkspaceLayout {
        let dir = std::env::temp_dir().join(format!("jpa-columnar-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        layout
    }

    fn event_rows(count: u32) -> Vec<EntityRow> {
        (0..count)
            .map(|index| {
                let mut row = EntityRow::new("event", format!("e{index}"));
                row.set("event_time", FieldValue::Integer(i64::from(index) * 1_000));
                row.set("thread_id", FieldValue::Integer(i64::from(index % 4)));
                row.set("kind", FieldValue::Text(format!("k{}", index % 3)));
                row
            })
            .collect()
    }

    #[test]
    fn engine_accumulates_parts_into_one_manifest() {
        let layout = layout("engine");
        let dataset_id = DatasetId::new();
        let engine = ColumnarEngine::new(
            layout.clone(),
            dataset_id,
            1,
            "event",
            Timestamp::from_unix_millis(0),
        );
        let manifest = engine
            .write(
                "datasets/a.part.col",
                "event",
                &event_rows(10),
                4,
                Timestamp::from_unix_millis(1),
            )
            .unwrap();
        assert_eq!(manifest.record_count, 10);
        assert_eq!(manifest.files.len(), 1);
        let again = engine
            .write(
                "datasets/b.part.col",
                "event",
                &event_rows(6),
                4,
                Timestamp::from_unix_millis(2),
            )
            .unwrap();
        assert_eq!(again.files.len(), 2, "两次写入必须累积进同一份清单");
        assert_eq!(again.record_count, 16, "清单记录数 = 各 part 之和");
        assert!(again.verify().is_consistent(), "{again:?}");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn scan_round_trips_and_checks_record_count() {
        let layout = layout("roundtrip");
        let engine = ColumnarEngine::new(
            layout.clone(),
            DatasetId::new(),
            1,
            "event",
            Timestamp::from_unix_millis(0),
        );
        let rows = event_rows(12);
        let manifest = engine
            .write(
                "datasets/rt.col",
                "event",
                &rows,
                5,
                Timestamp::from_unix_millis(1),
            )
            .unwrap();
        let read = engine.scan(&manifest, &[], &[]).unwrap();
        assert_eq!(read.len(), 12);
        assert_eq!(read[0].fields, rows[0].fields, "写读必须逐字段无损");
        assert_eq!(read[11].text("kind"), rows[11].text("kind"));

        // 清单记数与实际不符必须拒读，而不是返回少一半的结果
        let mut lying = manifest.clone();
        lying.files[0].record_count = 999;
        assert!(engine.scan(&lying, &[], &[]).is_err());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn projection_and_filters_narrow_the_result() {
        let layout = layout("projection");
        let engine = ColumnarEngine::new(
            layout.clone(),
            DatasetId::new(),
            1,
            "event",
            Timestamp::from_unix_millis(0),
        );
        let manifest = engine
            .write(
                "datasets/p.col",
                "event",
                &event_rows(20),
                5,
                Timestamp::from_unix_millis(1),
            )
            .unwrap();
        let projection = vec!["event_time".to_string()];
        let read = engine.scan(&manifest, &[], &projection).unwrap();
        assert_eq!(read.len(), 20);
        assert!(read.iter().all(|row| row.fields.len() == 1), "投影只留一列");
        let filtered = engine
            .scan(
                &manifest,
                &[ColumnFilter {
                    column: "thread_id".to_string(),
                    op: FilterOp::Eq(FieldValue::Integer(2)),
                }],
                &[],
            )
            .unwrap();
        assert_eq!(filtered.len(), 5, "thread_id=2 共 5 行（index % 4）");
        assert!(filtered
            .iter()
            .all(|row| row.integer("thread_id") == Some(2)));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn unknown_schema_id_falls_back_to_inference() {
        let layout = layout("inferred");
        let engine = ColumnarEngine::new(
            layout.clone(),
            DatasetId::new(),
            1,
            "custom-events",
            Timestamp::from_unix_millis(0),
        );
        let manifest = engine
            .write(
                "datasets/i.col",
                "custom-events",
                &event_rows(3),
                2,
                Timestamp::from_unix_millis(1),
            )
            .unwrap();
        assert_eq!(
            engine
                .read_part("datasets/i.col", &[], &[])
                .unwrap()
                .rows
                .len(),
            3
        );
        assert_eq!(manifest.files[0].record_count, 3);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn missing_part_files_are_listed_not_panicked() {
        let layout = layout("missing");
        let mut manifest =
            DatasetManifest::new(DatasetId::new(), 1, "s", Timestamp::from_unix_millis(0));
        manifest.push_file(DatasetFileEntry::columnar(
            "datasets/gone.col",
            1,
            1,
            "sha256:aa",
        ));
        manifest.push_file(DatasetFileEntry::raw("raw/gone.jfr", 8, "sha256:bb"));
        assert_eq!(
            missing_parts(&layout, &manifest),
            vec!["datasets/gone.col"],
            "只有列式 part 由本层核对存在性，raw 属于 RawStore"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn part_files_are_not_overwritable() {
        let layout = layout("immutable");
        let engine = ColumnarEngine::new(
            layout.clone(),
            DatasetId::new(),
            1,
            "event",
            Timestamp::from_unix_millis(0),
        );
        let at = Timestamp::from_unix_millis(1);
        engine
            .write("datasets/x.col", "event", &event_rows(4), 4, at.clone())
            .unwrap();
        let error = engine
            .write("datasets/x.col", "event", &event_rows(9), 4, at)
            .expect_err("同名 part 不得覆盖");
        assert!(
            matches!(error.failure, StorageFailure::ImmutableReject(_)),
            "{error}"
        );
        assert_eq!(
            engine.scan(&engine.manifest(), &[], &[]).unwrap().len(),
            4,
            "被拒的写入不得污染已发布文件"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
