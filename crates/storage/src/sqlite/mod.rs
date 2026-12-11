//! SQLite 元数据后端（JPA-07-005 §5、§6、§10.2、§16、§21）。
//!
//! 本目录整体是**私有实现**：`lib.rs` 只 `mod sqlite;` 而不 `pub mod`，外部拿到的
//! 是 [`crate::traits`] 里的 trait 对象。这样 §20.3「不允许分析引擎直接操作数据库连接」
//! 不需要靠 code review 维持——`rusqlite::Connection` 根本不在公开 API 上出现。
//!
//! - [`connection`]：打开与 PRAGMA（WAL / foreign_keys / busy_timeout / synchronous）
//!   与「一写多读」的连接编排（§5.3）；
//! - [`migration`]：schema 目录（43 领域表 + 11 基础设施表）与 `PRAGMA user_version`
//!   迁移框架（§21.1/§21.2）；
//! - [`repository`]：`MetadataStore` / `DatasetStore` / `BatchStore` / `SchemaStore` /
//!   `ConsistencyStore` 的实现；
//! - [`transaction`]：[`WriteTx`](crate::traits::WriteTx) 的事务解释器；
//! - [`backup`]：备份、恢复与 §16.4 的崩溃启动检查。

pub(crate) mod backup;
pub(crate) mod connection;
pub(crate) mod consistency;
pub(crate) mod migration;
pub(crate) mod repository;
pub(crate) mod transaction;
