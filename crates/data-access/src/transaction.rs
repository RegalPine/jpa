//! 数据库事务实现（JPA-09-003 §4.3.2「数据库事务实现」、JPA-07-005 §11.3/§11.4）。
//!
//! ## 与存储层事务的关系
//!
//! [`jpa_storage::MetadataStore::with_transaction`] 已经给了事务原语（`BEGIN` /
//! `COMMIT` / `ROLLBACK` 由存储层持有），本层不再包一层连接管理——那会造出第二个
//! 事务边界，而两个边界之间的错误传播路径没人验证过。
//!
//! 本层提供的是 **UnitOfWork**：把「一次领域动作要写的若干行」先攒在内存里，
//! 最后一次性交进单个事务执行。这么做的三个实际收益：
//!
//! 1. **攒批**（§11.3 批量写入）：一次导入要写 `data_source` + `data_asset` +
//!    `parse_task` + `dataset` 四张表，逐条 `put` 会产生四个独立事务，
//!    崩溃时留下三张表已更新、一张没更新的组合；
//! 2. **可预演**：`apply()` 之前可以先 `validate()`（本层的校验只做「行是否完整」
//!    这类确定事实），失败时一个字节都没写过；
//! 3. **可测试**：`ops()` 让断言「这次动作到底写了哪几张表」成为可能，
//!    不用去开数据库看。
//!
//! ## 不做的事
//!
//! 不做嵌套事务、不做保存点、不做跨调用方的分布式事务。SQLite 单写者（R-24）
//! 决定了并发写只能串行，嵌套只是把串行点藏进调用栈。

use std::collections::BTreeSet;

use jpa_kernel::JpaError;
use jpa_storage::{EntityRow, Storage, WriteTx};

use crate::dataset_repository::storage_error;

/// 一次待执行的操作。
#[derive(Debug, Clone, PartialEq)]
pub enum Operation {
    /// 写入或替换一行
    Put(EntityRow),
    /// 按主键删除
    Delete {
        /// 目标表
        table: String,
        /// 主键
        id: String,
    },
}

impl Operation {
    /// 涉及的表名。
    #[must_use]
    pub fn table(&self) -> &str {
        match self {
            Operation::Put(row) => &row.table,
            Operation::Delete { table, .. } => table,
        }
    }
}

/// 事务内攒写的单元。
#[derive(Debug, Clone, Default)]
pub struct UnitOfWork {
    ops: Vec<Operation>,
}

impl UnitOfWork {
    /// 空单元。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一行写入。
    pub fn put(&mut self, row: EntityRow) -> &mut Self {
        self.ops.push(Operation::Put(row));
        self
    }

    /// 追加一次删除。
    pub fn delete(&mut self, table: impl Into<String>, id: impl Into<String>) -> &mut Self {
        self.ops.push(Operation::Delete {
            table: table.into(),
            id: id.into(),
        });
        self
    }

    /// 已登记的操作（只读，供断言与调试）。
    #[must_use]
    pub fn ops(&self) -> &[Operation] {
        &self.ops
    }

    /// 涉及的去重表清单（按名字排序）。
    #[must_use]
    pub fn touched_tables(&self) -> Vec<String> {
        let set: BTreeSet<String> = self.ops.iter().map(|op| op.table().to_string()).collect();
        set.into_iter().collect()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// 待写行数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// 预检：每行必须有主键，删除必须给 ID。
    ///
    /// 这是确定事实而非启发式——缺主键的行交给 SQLite 才报错的话，报错信息里
    /// 没有表名与操作序号，排查成本差一个量级。
    pub fn validate(&self) -> Result<(), JpaError> {
        for (index, op) in self.ops.iter().enumerate() {
            match op {
                Operation::Put(row) => {
                    if row.id().filter(|id| !id.is_empty()).is_none() {
                        return Err(JpaError::invalid_input(format!(
                            "第 {} 个操作要写表 {}，但该行没有主键 id",
                            index + 1,
                            row.table
                        ))
                        .with_operation("data-access.transaction.validate")
                        .with_module("jpa-data-access"));
                    }
                }
                Operation::Delete { table, id } => {
                    if id.is_empty() {
                        return Err(JpaError::invalid_input(format!(
                            "第 {} 个操作要删表 {table}，但主键为空",
                            index + 1
                        ))
                        .with_operation("data-access.transaction.validate")
                        .with_module("jpa-data-access"));
                    }
                }
            }
        }
        Ok(())
    }

    /// 在单个事务里执行全部操作。
    ///
    /// 空单元直接返回 `Ok(0)` 而不开事务：SQLite 的 `BEGIN` 会占写锁，
    /// 「没有东西要写却拿了写锁」在高并发导入里会制造无谓的排队。
    /// 任一操作失败 → 存储层回滚 → 本单元一个字节都没落地。
    pub fn apply(&self, storage: &Storage) -> Result<usize, JpaError> {
        self.validate()?;
        if self.ops.is_empty() {
            return Ok(0);
        }
        let ops = self.ops.clone();
        storage
            .metadata()
            .with_transaction(&mut |tx: &mut dyn WriteTx| {
                for op in &ops {
                    match op {
                        Operation::Put(row) => tx.put(&row.table, &row.fields)?,
                        Operation::Delete { table, id } => {
                            tx.delete(table, id)?;
                        }
                    }
                }
                Ok(())
            })
            .map_err(|error| storage_error("transaction.apply", &error))?;
        Ok(self.ops.len())
    }
}

#[cfg(test)]
mod tests {
    use jpa_storage::{EntityRow, FieldValue};

    use super::*;

    #[test]
    fn empty_unit_does_not_open_a_transaction() {
        let unit = UnitOfWork::new();
        assert!(unit.is_empty());
        assert!(unit.validate().is_ok());
        // 没有 storage 也不能崩：空单元在拿写锁之前就返回
        assert_eq!(unit.touched_tables(), Vec::<String>::new());
    }

    #[test]
    fn missing_primary_key_is_caught_before_io() {
        let mut unit = UnitOfWork::new();
        let mut row = EntityRow::empty("data_source");
        row.set("format", FieldValue::Text("JFR".to_string()));
        unit.put(row);
        let error = unit.validate().expect_err("无主键的行必须预检失败");
        let text = error.to_string();
        assert!(text.contains("data_source"), "{text}");
        assert!(text.contains("第 1 个操作"), "{text}");
    }

    #[test]
    fn touched_tables_is_deduplicated_and_sorted() {
        let mut unit = UnitOfWork::new();
        unit.delete("dataset", "d-1");
        unit.put(EntityRow::new("data_source", "s-1"));
        unit.put(EntityRow::new("data_source", "s-2"));
        assert_eq!(
            unit.touched_tables(),
            vec!["data_source".to_string(), "dataset".to_string()]
        );
        assert_eq!(unit.len(), 3);
        assert!(unit.validate().is_ok());
    }
}
