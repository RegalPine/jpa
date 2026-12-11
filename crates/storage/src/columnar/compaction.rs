//! 列式小文件合并（JPA-07-005 §8.5、ADR-004 D3）。
//!
//! ## §8.5 六项要求的落点
//!
//! | 要求 | 本实现 |
//! |---|---|
//! | 合并小文件 | 读入 `inputs` 全部行，按 `target_block_rows` 重新分块写出一个 part |
//! | 重写分区 | 输出路径由调用方给（可按新的分区键命名），合并即重写 |
//! | 更新 Manifest | 返回替换后的新清单，输入项被输出项顶替 |
//! | 保留数据集版本 | `version` 原样传递，**不** `next_version`——合并是物理布局变化，不是数据内容变化 |
//! | 原子切换新旧清单 | 新 part 先按不可覆盖方式落盘，清单替换是唯一的切换点；切换前旧清单始终自洽 |
//! | 清理过期文件 | **不在这里删**：旧文件在切换后变成无主文件，由 `lifecycle` 的保留期回收 |
//!
//! ## 为什么 compaction 不删旧文件
//!
//! §8.5 末句「Compaction 不能破坏正在执行的查询」。正在跑的扫描持有的是**旧清单**
//! （或旧批次里的清单快照），它按 `relative_path` 直接取块；只要旧 part 还在盘上，
//! 该查询就完全正确。反过来若 compaction 同步 `remove_file`，正在读的游标就会变成
//! 「文件不存在」，把一个后台优化动作升级成在线故障。删除交给 lifecycle，那里有
//! 保留期与引用计数可以判断「还有没有人需要它」。
//!
//! ## 为什么这里不写数据库
//!
//! 清单的权威副本在 SQLite 的批次/数据集表里（§11.5 提交点）。本函数只产出内存清单，
//! 调用方必须走批次状态机把它提交（`files_are_written → files_are_published → commit`），
//! 否则「列式已合并、库还指着旧文件」这个中间态就没人记账。

use std::collections::BTreeSet;

use jpa_kernel::Timestamp;

use crate::columnar::reader;
use crate::columnar::schema::{ColumnSchema, Compatibility};
use crate::columnar::writer;
use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::layout::WorkspaceLayout;
use crate::manifest::{DatasetFileEntry, DatasetFileKind, DatasetManifest};
use crate::metadata::EntityRow;
use crate::traits::CompactionOutcome;

/// 合并 `inputs` 为 `output`，返回替换后的新清单与被顶替的旧文件。
pub fn compact_report(
    layout: &WorkspaceLayout,
    current: &DatasetManifest,
    inputs: &[String],
    output: &str,
    target_block_rows: u32,
    at: Timestamp,
) -> StorageResult<CompactionOutcome> {
    let selected = validate_selection(current, inputs, output)?;
    let output_path = layout.root().join(output);
    if output_path.exists() {
        return Err(StorageFailure::ImmutableReject(format!(
            "合并输出 {output} 已存在，列式文件不可覆盖"
        ))
        .into_storage("columnar.compact"));
    }

    // 读入并按输入顺序拼接：合并必须保持行序，否则「第 N 行」在前后不一致
    let mut rows: Vec<EntityRow> = Vec::new();
    let mut merged_schema: Option<ColumnSchema> = None;
    let mut rows_read = 0_u64;
    for (path, declared) in &selected {
        let scanned = reader::scan_path(layout, path, &[], &[])?;
        if scanned.record_count != declared.record_count {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::RecordCount,
                format!(
                    "{path} 清单记 {} 行，实际读出 {} 行，拒绝据此合并",
                    declared.record_count, scanned.record_count
                ),
            )
            .into_storage("columnar.compact"));
        }
        match &merged_schema {
            None => merged_schema = Some(scanned.schema),
            Some(existing) => reject_schema_drift(existing, &scanned.schema, path)?,
        }
        rows_read += scanned.rows.len() as u64;
        rows.extend(scanned.rows);
    }
    let schema = merged_schema.ok_or_else(|| {
        StorageFailure::Integrity(
            IntegrityTarget::Schema,
            "没有任何输入被读取，无法确定合并 schema".to_string(),
        )
        .into_storage("columnar.compact")
    })?;
    if rows.is_empty() || rows_read == 0 {
        return Err(StorageFailure::Integrity(
            IntegrityTarget::RecordCount,
            "输入合计 0 行，合并无意义且会产出非法 part".to_string(),
        )
        .into_storage("columnar.compact"));
    }

    let written = writer::write_part(
        layout,
        output,
        &schema,
        &rows,
        target_block_rows,
        at.clone(),
    )?;
    if written.record_count != rows_read {
        // 写后计数不符说明合并丢了行，必须报错而不是返回一份「少一截」的清单
        let _ = std::fs::remove_file(&output_path);
        return Err(StorageFailure::Integrity(
            IntegrityTarget::RecordCount,
            format!("合并读入 {rows_read} 行，写出 {} 行", written.record_count),
        )
        .into_storage("columnar.compact"));
    }

    let manifest = rebuild(current, &selected, &written.entry, &schema, at);
    manifest.ensure_ready_to_commit()?;
    Ok(CompactionOutcome {
        manifest,
        output: written.entry,
        superseded: selected.into_iter().map(|(path, _)| path).collect(),
        rows_read,
        blocks: written.blocks.len() as u32,
    })
}

/// 校验输入集合：非空、去重、都在清单内且是列式文件，输出路径未占用。
///
/// 返回「路径 + 清单条目」而不是只有路径：调用方要拿声明行做对账，
/// 重新查找一次就会在本函数外引入一个「找不到」的 panic 分支。
fn validate_selection(
    current: &DatasetManifest,
    inputs: &[String],
    output: &str,
) -> StorageResult<Vec<(String, DatasetFileEntry)>> {
    if inputs.is_empty() {
        return Err(StorageFailure::Policy(
            "合并至少需要两个输入文件；单文件重写属于重新导入，不属于 compaction".to_string(),
        )
        .into_storage("columnar.compact"));
    }
    let unique: BTreeSet<&String> = inputs.iter().collect();
    if unique.len() != inputs.len() {
        return Err(StorageFailure::Policy(format!(
            "输入列表含重复项（{} 项 / {} 个唯一）",
            inputs.len(),
            unique.len()
        ))
        .into_storage("columnar.compact"));
    }
    if inputs.iter().any(|path| path == output) {
        return Err(StorageFailure::ImmutableReject(format!(
            "合并输出 {output} 同时是输入，等于要求覆盖自身"
        ))
        .into_storage("columnar.compact"));
    }
    if current
        .files
        .iter()
        .any(|entry| entry.relative_path == output)
    {
        return Err(
            StorageFailure::ImmutableReject(format!("合并输出 {output} 已在清单中"))
                .into_storage("columnar.compact"),
        );
    }
    let mut picked: Vec<(String, DatasetFileEntry)> = Vec::with_capacity(inputs.len());
    for path in inputs {
        let entry = current
            .files
            .iter()
            .find(|file| &file.relative_path == path);
        match entry {
            None => {
                return Err(StorageFailure::NotFound(format!(
                    "清单里没有文件 {path}，无法合并一个不属于本数据集的文件"
                ))
                .into_storage("columnar.compact"))
            }
            Some(entry) if entry.kind != DatasetFileKind::Columnar => {
                return Err(StorageFailure::Policy(format!(
                    "{path} 是 {:?} 文件，不属于列式合并范围",
                    entry.kind
                ))
                .into_storage("columnar.compact"))
            }
            Some(entry) => picked.push((path.clone(), entry.clone())),
        }
    }
    Ok(picked)
}

/// 输入的 schema 必须完全一致。
///
/// 混 schema 合并会把两份不同定义的列名写进同一个文件头，读回来的每一列都可能
/// 错位——这是「合并」二字最容易踩的坑，宁可拒绝。
fn reject_schema_drift(
    existing: &ColumnSchema,
    other: &ColumnSchema,
    path: &str,
) -> StorageResult<()> {
    if existing == other {
        return Ok(());
    }
    // 先问「是什么类型的差异」再说拒绝：只报「schema 不一致」会让调用方
    // 去看两份完整列定义；`compatibility` 能直接给出缺了哪列 / 改了哪列的类型
    let verdict = existing.compatibility(other);
    let detail = match &verdict {
        Compatibility::Additive { added } => {
            format!("仅新增可选列 {added:?}（对旧文件可读，但合并不得混布局）")
        }
        Compatibility::Conflicting { reason } => reason.clone(),
        Compatibility::Same => "列定义等价但标识不同".to_string(),
    };
    Err(StorageFailure::Integrity(
        IntegrityTarget::Schema,
        format!(
            "{path} 的 schema（{}#{}）与已合并的（{}#{}）不兼容：{detail}",
            other.schema_id,
            other.fingerprint(),
            existing.schema_id,
            existing.fingerprint()
        ),
    )
    .into_storage("columnar.compact"))
}

/// 生成新清单：第一个输入的位置换成输出文件，其余输入删除，其它条目原样保留。
fn rebuild(
    current: &DatasetManifest,
    inputs: &[(String, DatasetFileEntry)],
    output: &DatasetFileEntry,
    schema: &ColumnSchema,
    at: Timestamp,
) -> DatasetManifest {
    let names: Vec<&String> = inputs.iter().map(|(path, _)| path).collect();
    let mut next = DatasetManifest::new(
        current.dataset_id,
        current.version,
        schema.schema_id.clone(),
        at,
    );
    let mut replaced = false;
    for entry in &current.files {
        if names.contains(&&entry.relative_path) {
            if !replaced {
                // 顶替第一个输入的位置，保持清单里的相对顺序稳定
                next.push_file(output.clone());
                replaced = true;
            }
            continue;
        }
        next.push_file(entry.clone());
    }
    if !replaced {
        next.push_file(output.clone());
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::FieldValue;
    use jpa_kernel::DatasetId;

    fn layout(tag: &str) -> WorkspaceLayout {
        let dir = std::env::temp_dir().join(format!("jpa-compact-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = WorkspaceLayout::new(&dir);
        layout.ensure().unwrap();
        layout
    }

    fn rows(table: &str, from: u32, count: u32) -> Vec<EntityRow> {
        (from..from + count)
            .map(|index| {
                let mut row = EntityRow::new(table, format!("r{index}"));
                row.set("event_time", FieldValue::Integer(i64::from(index) * 1_000));
                row.set("thread_id", FieldValue::Integer(i64::from(index % 3)));
                row
            })
            .collect()
    }

    /// 造一份已写入三个 part 的清单。
    fn seeded(tag: &str) -> (WorkspaceLayout, DatasetManifest) {
        let layout = layout(tag);
        let at = Timestamp::from_unix_millis(1);
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "merge-src", at.clone());
        for (index, path) in ["datasets/m0.col", "datasets/m1.col", "datasets/m2.col"]
            .iter()
            .enumerate()
        {
            let written = writer::write_part(
                &layout,
                path,
                &schema_for(),
                &rows("merge-src", (index as u32) * 4, 4),
                2,
                at.clone(),
            )
            .unwrap();
            manifest.push_file(written.entry);
        }
        (layout, manifest)
    }

    fn schema_for() -> ColumnSchema {
        ColumnSchema::infer("merge-src", &rows("merge-src", 0, 1)).unwrap()
    }

    #[test]
    fn compact_merges_parts_and_switches_the_manifest() {
        let (layout, manifest) = seeded("merge");
        let inputs = vec!["datasets/m0.col".to_string(), "datasets/m1.col".to_string()];
        let outcome = compact_report(
            &layout,
            &manifest,
            &inputs,
            "datasets/m01.col",
            65_536,
            Timestamp::from_unix_millis(9),
        )
        .unwrap();
        assert_eq!(outcome.rows_read, 8);
        assert_eq!(
            outcome.manifest.record_count, 12,
            "未参与的 m2 必须原样保留"
        );
        assert_eq!(outcome.manifest.files.len(), 2, "两个输入换成一个输出");
        assert_eq!(outcome.manifest.files[0].relative_path, "datasets/m01.col");
        assert_eq!(outcome.superseded, inputs);
        assert!(outcome.manifest.verify().is_consistent());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn merged_rows_equal_original_rows() {
        let (layout, manifest) = seeded("equal");
        let inputs = vec!["datasets/m0.col".to_string(), "datasets/m1.col".to_string()];
        let before = reader::scan_path(&layout, "datasets/m0.col", &[], &[]).unwrap();
        let mut original = before.rows;
        original.extend(
            reader::scan_path(&layout, "datasets/m1.col", &[], &[])
                .unwrap()
                .rows,
        );
        compact_report(
            &layout,
            &manifest,
            &inputs,
            "datasets/m01.col",
            65_536,
            Timestamp::from_unix_millis(9),
        )
        .unwrap();
        let merged = reader::scan_path(&layout, "datasets/m01.col", &[], &[]).unwrap();
        assert_eq!(merged.rows.len(), original.len());
        for (left, right) in merged.rows.iter().zip(original.iter()) {
            assert_eq!(left.fields, right.fields, "合并必须逐字段无损");
            assert_eq!(left.table, right.table);
        }
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn compact_keeps_version_and_non_columnar_entries() {
        let (layout, mut manifest) = seeded("version");
        manifest.push_file(DatasetFileEntry::raw("raw/jfr/a.jfr", 40, "sha256:aa"));
        let outcome = compact_report(
            &layout,
            &manifest,
            &["datasets/m0.col".to_string(), "datasets/m1.col".to_string()],
            "datasets/m01.col",
            65_536,
            Timestamp::from_unix_millis(9),
        )
        .unwrap();
        assert_eq!(
            outcome.manifest.version, manifest.version,
            "§8.5：合并不得抬升数据集版本"
        );
        assert_eq!(
            outcome.superseded,
            vec!["datasets/m0.col".to_string(), "datasets/m1.col".to_string()],
            "被顶替的旧文件必须交出来，否则 lifecycle 无从回收"
        );
        assert!(
            outcome
                .manifest
                .files
                .iter()
                .any(|entry| entry.kind == DatasetFileKind::Raw),
            "raw 条目必须存活"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn compact_does_not_delete_superseded_files() {
        // §8.5「不能破坏正在执行的查询」：切换清单后旧 part 仍必须在盘上可读
        let (layout, manifest) = seeded("keep");
        let inputs = vec!["datasets/m0.col".to_string(), "datasets/m1.col".to_string()];
        compact_report(
            &layout,
            &manifest,
            &inputs,
            "datasets/m01.col",
            65_536,
            Timestamp::from_unix_millis(9),
        )
        .unwrap();
        for path in &inputs {
            assert!(
                layout.root().join(path).exists(),
                "{path} 被 compaction 删掉了，持有旧清单的查询会失败"
            );
        }
        let stale = reader::scan_path(&layout, "datasets/m0.col", &[], &[]).unwrap();
        assert_eq!(stale.rows.len(), 4, "旧清单指向的文件仍可完整读取");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn compact_rejects_bad_selections() {
        let (layout, manifest) = seeded("reject");
        let at = Timestamp::from_unix_millis(9);
        let two = || vec!["datasets/m0.col".to_string(), "datasets/m1.col".to_string()];

        // 空输入
        assert!(compact_report(&layout, &manifest, &[], "datasets/x.col", 4, at.clone()).is_err());
        // 重复输入
        assert!(compact_report(
            &layout,
            &manifest,
            &["datasets/m0.col".to_string(), "datasets/m0.col".to_string()],
            "datasets/x.col",
            4,
            at.clone()
        )
        .is_err());
        // 不在清单内
        assert!(compact_report(
            &layout,
            &manifest,
            &[
                "datasets/m0.col".to_string(),
                "datasets/other.col".to_string()
            ],
            "datasets/x.col",
            4,
            at.clone()
        )
        .is_err());
        // 输出即输入
        assert!(
            compact_report(&layout, &manifest, &two(), "datasets/m0.col", 4, at.clone()).is_err()
        );
        // 非列式条目不参与合并
        let mut with_raw = manifest.clone();
        with_raw.push_file(DatasetFileEntry::raw("raw/jfr/b.jfr", 12, "sha256:bb"));
        assert!(compact_report(
            &layout,
            &with_raw,
            &["datasets/m0.col".to_string(), "raw/jfr/b.jfr".to_string()],
            "datasets/x.col",
            4,
            at
        )
        .is_err());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn compact_refuses_to_overwrite_existing_output() {
        let (layout, manifest) = seeded("overwrite");
        let at = Timestamp::from_unix_millis(9);
        let inputs = vec!["datasets/m0.col".to_string(), "datasets/m1.col".to_string()];
        compact_report(
            &layout,
            &manifest,
            &inputs,
            "datasets/m01.col",
            65_536,
            at.clone(),
        )
        .unwrap();
        let error = compact_report(
            &layout,
            &manifest,
            &["datasets/m1.col".to_string(), "datasets/m2.col".to_string()],
            "datasets/m01.col",
            65_536,
            at,
        )
        .expect_err("同名输出不得覆盖");
        assert!(
            matches!(error.failure, StorageFailure::ImmutableReject(_)),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn compact_refuses_mixed_schemas() {
        let layout = layout("mixed");
        let at = Timestamp::from_unix_millis(1);
        let mut manifest = DatasetManifest::new(DatasetId::new(), 1, "mixed", at.clone());
        let plain = writer::write_part(
            &layout,
            "datasets/a.col",
            &schema_for(),
            &rows("merge-src", 0, 3),
            2,
            at.clone(),
        )
        .unwrap();
        manifest.push_file(plain.entry);
        // 另一份 schema：多一列 weight
        let mut heavier: Vec<EntityRow> = rows("other-src", 0, 3);
        for row in &mut heavier {
            row.set("weight", FieldValue::Real(1.5));
        }
        let other = ColumnSchema::infer("other-src", &heavier).unwrap();
        let second =
            writer::write_part(&layout, "datasets/b.col", &other, &heavier, 2, at.clone()).unwrap();
        manifest.push_file(second.entry);
        let error = compact_report(
            &layout,
            &manifest,
            &["datasets/a.col".to_string(), "datasets/b.col".to_string()],
            "datasets/ab.col",
            65_536,
            at,
        )
        .expect_err("不同 schema 不得合并进同一文件");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(IntegrityTarget::Schema, _)
            ),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
