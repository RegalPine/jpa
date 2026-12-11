//! Raw 不可变层（JPA-07-005 §4.2、§19.1、§17.1）。
//!
//! §4.2 给了六条要求与一句禁令：
//!
//! | §4.2 要求 | 实装位置 |
//! |---|---|
//! | 不可变 | [`file_store`]：`create_new` + 原子移动，任何覆写尝试都是错误 |
//! | 保留文件指纹 | [`fingerprint`]：SHA-256 + 长度 + 头部采样三段指纹 |
//! | 保留来源信息 | [`artifact`]：`data_source` / `source_uri` / `collected_at` 入库 |
//! | 保留采集时间 | [`artifact`]：`collected_at` 与 `registered_at` 分开存 |
//! | 支持校验和验证 | [`checksum`]：重算比对，产出 §17.2 的四态完整性 |
//! | 支持用户主动删除 | [`file_store`]：`remove` 且证据链非空时拒绝 |
//!
//! 禁令「原始文件不得因标准化或分析而被覆盖」不是靠约定实现的：本层没有任何
//! 以既有 raw 路径为目标的写函数，唯一的写入入口是
//! [`file_store::RawFileStore::ingest`]，它在文件已存在时返回
//! [`StorageFailure::ImmutableReject`]。
//!
//! 依赖方向（§20.2）：本模块只依赖 `MetadataStore` trait 而不是 SQLite 后端，
//! 因此 raw 层可以脱离 SQLite 单独测试。

pub(crate) mod artifact;
pub(crate) mod checksum;
pub(crate) mod file_store;
pub(crate) mod fingerprint;

pub(crate) use file_store::RawFileStore;
