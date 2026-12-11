//! 索引管理（§10.2 索引清单 + §16.4「不完整索引」检查项）。
//!
//! 索引在本层是**可重建资产**而不是数据来源：§15.2 明确「索引：可重建」，因此
//! 本模块只做三件事——声明、补齐、判定健康；缺失时任何读路径都必须仍然可用
//! （SQLite 会走全表扫描，慢但正确）。
//!
//! 权威清单来自 [`crate::sqlite::migration::INDEXES`]，与建表迁移共用同一份常量，
//! 避免出现「迁移建了表但恢复时不知道要建哪些索引」这类双份真相。

use std::sync::Arc;

use crate::error::{StorageFailure, StorageResult};
use crate::sqlite::connection::SqliteHandles;
use crate::traits::{IndexEntry, IndexHealth, IndexStore};

/// SQLite 索引管理。
#[derive(Debug, Clone)]
pub struct SqliteIndexStore {
    handles: Arc<SqliteHandles>,
}

impl SqliteIndexStore {
    /// 绑定连接池。
    pub fn new(handles: Arc<SqliteHandles>) -> Self {
        Self { handles }
    }

    /// `sqlite_master` 中实际存在的索引名。
    fn existing(&self) -> StorageResult<Vec<String>> {
        self.handles.with_reader(|conn| {
            let mut statement = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%'")
                .map_err(|e| StorageFailure::Database(e.to_string()))?;
            let names = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| StorageFailure::Database(e.to_string()))?
                .filter_map(Result::ok)
                .collect();
            Ok(names)
        })
    }
}

impl IndexStore for SqliteIndexStore {
    fn declared(&self) -> Vec<IndexEntry> {
        crate::sqlite::migration::INDEXES
            .iter()
            .map(|spec| IndexEntry {
                name: spec.name.to_string(),
                table: spec.table.to_string(),
                columns: spec.columns.iter().map(|c| (*c).to_string()).collect(),
                unique: spec.unique,
            })
            .collect()
    }

    fn ensure(&self) -> StorageResult<u32> {
        let before = self.existing()?;
        let writer = self.handles.lock_writer()?;
        for spec in crate::sqlite::migration::INDEXES.iter() {
            // 逐条执行而不是批量：单条 CREATE INDEX 失败（例如列不存在）时，
            // 已建成的索引不必回滚——索引是可重建资产，部分完成优于整体放弃。
            let sql = crate::sqlite::migration::create_index_sql(spec);
            writer
                .execute_batch(&sql)
                .map_err(|e| StorageFailure::Database(format!("{}: {e}", spec.name)))?;
        }
        // 与 §5.3 的 WAL 检查点策略一致：建完索引立刻落盘，避免崩溃后重建整个索引
        crate::sqlite::connection::checkpoint(&writer, false)?;
        drop(writer);
        let after = self.existing()?;
        Ok((after.len().saturating_sub(before.len())) as u32)
    }

    fn health(&self, name: &str) -> StorageResult<IndexHealth> {
        let existing = self.existing()?;
        if !existing.iter().any(|n| n == name) {
            return Ok(IndexHealth::Missing);
        }
        // Stale 只能靠数据库自身的结构校验判定：SQLite 没有「单索引校验」原语。
        // 用 quick_check 而不是 integrity_check——它跳过逐页校验和比对，代价低得多，
        // 足以发现索引与表之间的结构断裂（本函数的用途是 doctor，不是热路径）。
        let ok = self.handles.with_reader(|conn| {
            let mut statement = conn
                .prepare("PRAGMA quick_check")
                .map_err(|e| StorageFailure::Database(e.to_string()))?;
            let verdict = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| StorageFailure::Database(e.to_string()))?
                .next()
                .transpose()
                .map_err(|e| StorageFailure::Database(e.to_string()))?;
            Ok(verdict.as_deref() == Some("ok"))
        })?;
        Ok(if ok {
            IndexHealth::Complete
        } else {
            IndexHealth::Stale
        })
    }

    fn drop_index(&self, name: &str) -> StorageResult<bool> {
        // 白名单校验：不得让调用方删掉迁移不认识的名字（那会静默破坏 §10.2 清单）
        let declared = self.declared();
        if !declared.iter().any(|entry| entry.name == name) {
            Err(StorageFailure::NotFound(format!(
                "{name} 不在 §10.2 声明索引清单内，拒绝删除"
            )))?;
        }
        let existed = self.existing()?.iter().any(|n| n == name);
        if !existed {
            return Ok(false);
        }
        let writer = self.handles.lock_writer()?;
        // 索引名来自本 crate 的常量清单，且已做等值校验，拼接不引入外部输入
        writer
            .execute_batch(&format!("DROP INDEX IF EXISTS {name}"))
            .map_err(|e| StorageFailure::Database(format!("删除索引 {name} 失败: {e}")))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::SUPPORTED_SCHEMA_VERSION;
    use crate::sqlite::connection::{OpenOptions, SqliteHandles};
    use crate::sqlite::migration::INDEXES;

    fn store(tag: &str) -> SqliteIndexStore {
        let path = std::env::temp_dir().join(format!("jpa-index-{}-{tag}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let handles = Arc::new(SqliteHandles::open(&path, &OpenOptions::default()).unwrap());
        {
            let mut writer = handles.lock_writer().unwrap();
            crate::sqlite::migration::migrate(
                &mut writer,
                SUPPORTED_SCHEMA_VERSION,
                &mut Vec::new(),
            )
            .unwrap();
        }
        SqliteIndexStore::new(handles)
    }

    #[test]
    fn declared_matches_migration_manifest() {
        let store = store("declared");
        let declared = store.declared();
        assert_eq!(declared.len(), INDEXES.len(), "声明清单必须与迁移同源");
        assert!(declared
            .iter()
            .all(|e| !e.name.is_empty() && !e.columns.is_empty()));
        assert!(
            declared.iter().any(|e| e.unique),
            "至少要有唯一索引（去重依赖）"
        );
    }

    #[test]
    fn ensure_is_idempotent_and_reports_created_count() {
        // migrate() 已按 §10.2 建完索引，所以新鲜库上 ensure() 必须是 0；
        // 要验「补齐计数」得先把索引抽掉，模拟崩溃/降级后的缺失态。
        let store = store("ensure");
        assert_eq!(
            store.ensure().unwrap(),
            0,
            "迁移已建好索引时 ensure 不得重复创建"
        );
        let declared: Vec<String> = store.declared().iter().map(|e| e.name.clone()).collect();
        for name in &declared {
            assert!(
                store.drop_index(name).unwrap(),
                "删除已存在的索引必须报 true"
            );
        }
        assert_eq!(
            store.ensure().unwrap() as usize,
            declared.len(),
            "全部缺失时 ensure 应把它们全部补回"
        );
        assert_eq!(store.ensure().unwrap(), 0, "二次调用不得重复创建");
    }

    #[test]
    fn dropped_index_is_reported_missing_and_can_be_rebuilt() {
        let store = store("drop");
        store.ensure().unwrap();
        let name = INDEXES[0].name;
        assert_eq!(store.health(name).unwrap(), IndexHealth::Complete);
        assert!(store.drop_index(name).unwrap());
        assert_eq!(
            store.health(name).unwrap(),
            IndexHealth::Missing,
            "删除后必须可被崩溃恢复识别为缺失"
        );
        assert_eq!(store.ensure().unwrap(), 1, "ensure 应把它补回来");
        assert_eq!(store.health(name).unwrap(), IndexHealth::Complete);
    }

    #[test]
    fn undeclared_index_name_is_refused() {
        let store = store("whitelist");
        let error = store
            .drop_index("idx_user_custom")
            .expect_err("清单外名字不得被当作可删索引");
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));
    }
}
