//! 事件表 → 分块列式 part 的按需导出（ADR-004 D1/N3、JPA-07-005 §8/§11.5；WP-P2-009/010）。
//!
//! ## 为什么必须有这一层
//!
//! `JPA-09-005` §4.3 的关键约束写着「**SQLite 不承担高频原始事件唯一存储**」，而
//! ADR-004 D1 把列式定位收窄成「按需产物（归档 / 导出 / 大窗口扫描）」而不是导入
//! 的默认落点。这两句要同时成立，就必须存在一条**真的会把 `event_record` 写成
//! 分块列式 part** 的产品路径。只有格式实现而没有调用方时，约束只是纸面上的：
//! 列式引擎、`ImportTransaction` 的两阶段登记、`query` 的列式读侧全都存在，但它们
//! 在真实流程里互不相见——本模块把它们接上（关闭交付物清单的 **D-10**）。
//!
//! ## 五件刻意做重的事
//!
//! 1. **产出新版本，绝不覆盖旧版本**（§13.3）：导出的目标是「同一数据集的第
//!    N+1 版，其清单指向列式文件」。旧版本（纯关系层）仍然可查、可比、可回退。
//! 2. **写侧不写一句「大概一致」**：导出完成后**回读**列式 part，与关系层逐行
//!    摘要比对（[`Reconciliation`]）。对不上就 `abort()` 批次并把错误上抛，
//!    绝不留下一个「数据库说导出成功、盘上的东西却对不上」的版本。
//! 3. **中间态可判定**（§11.5）：登记走 [`ImportTransaction`]，因此崩溃点落在
//!    `PREPARING / FILES_WRITTEN / FILE_PUBLISHED` 任一处都能被
//!    [`crate::import_transaction::RecoveryPlanner`] 扫出来处置。
//! 4. **终态不接新写**（§15.1）：`ARCHIVED / DELETED` 的数据集直接拒绝导出。
//!    这一条不能依赖存储层：`new_version` 把副本状态重置回 `CREATED`，
//!    `mark_ingested` 看到的永远是那个新副本。没有本层这道闸门，一次导出就能
//!    把用户刚归档的数据静默改回可写。
//! 5. **不重新判定完整性**（§15.2、JPA-02-012 §3.6）：导出沿用导出前的判定，
//!    `PARTIAL` 数据集导出后仍是 `PARTIAL`。提交点本身是按「一次导入走完了」
//!    设计的（它会把状态推到 `READY`），而导出只改变物理布局、没有任何新证据
//!    说明解析缺口已被补齐；不拿这一步，一次后台重排就能把「结论必须带缺口
//!    声明」的数据集洗成完整可用。
//!
//! ## 摘要口径：为什么是「256 桶 × (计数, 64 位和)」
//!
//! 对账要的是**多重集合**相等：行数相同但少一行 A 多一行 B，任何「总行数 + 首末
//! 行」检查都发现不了。逐行 sha256 再拼接可以，但它把顺序也钉住了——列式扫描的
//! 输出顺序由块布局决定，与关系层的 `rowid` 顺序没有相等义务，比顺序就是把一次
//! 正常的读序差异报成数据损坏。
//!
//! 于是取可交换累加：每行摘要按首字节落进 256 个桶，桶内累加次 8 字节的 64 位和
//! 并计数。定长 4 KiB 状态、与行数无关，既能发现增删改（单行改动同时改桶计数与
//! 桶和），又对顺序不敏感。补偿性错误（两行互换值）需要同时凑出同桶同和，概率
//! 在 2⁻⁶⁴ 量级——这是本轮接受的口径，写在 [`MultisetDigest`] 上而不是藏在实现里。
//!
//! ## 为什么扫两遍
//!
//! [`ImportTransaction::begin`] 需要在写文件之前给出 `expected_records`，而
//! 「写完才发现少了几行」正是 [`crate::import_transaction`] 模块头点名的假绿入口。
//! 因此先做一次只读预演 [`ColumnarExporter::plan`] 数出行数，再按该数写入并核对
//! 相等。多一遍顺序读的代价换回一个能真正拦住缺行的守卫，划算。

use std::collections::BTreeSet;

use jpa_kernel::{DataSourceId, DatasetId, ExitCode, JpaError, Timestamp};
use jpa_storage::{
    BatchId, ColumnFilter, ColumnarStore, DatasetManifest, DatasetRecord, DatasetState,
    EntityQuery, EntityRow, FieldValue, FilterOp, Fingerprint, SortSpec, Storage,
};

use crate::dataset_repository::{not_found, storage_error};
use crate::import_transaction::{BeginOutcome, ImportTransaction};
use crate::pagination::{PageMode, Paginator};

/// 导出的源表（ADR-004 D1：高频观测落 `event_record`）。
pub const SOURCE_TABLE: &str = "event_record";
/// 列式 part 的 schema 标识 = 表名，走 DDL 目录权威（§6.1）。
pub const SCHEMA_ID: &str = "event_record";
/// SQLite 只读伪列：KEYSET 的唯一推进键。存储层认得它但不让它进清单，
/// 因此写列式前必须剔除（见 [`strip_rowid`]）。
pub const ROWID_COLUMN: &str = "rowid";
/// 单个 part 的驻留行数。这是导出峰值内存的主项（一 part 的行必须同时在内存里，
/// 写入端才会把它们切成块），所以给成可配置常量而不是直接拿块大小当 part 行数：
/// ADR-004 的 65 536 行/块在这里变成「一个 part 一个块」。
pub const DEFAULT_ROWS_PER_PART: u32 = 10_000;
/// 块内目标行数（ADR-004 第 5 节、§8.3）。超过一个 part 的行数时由写入端收敛。
pub const DEFAULT_BLOCK_ROWS: u32 = 65_536;
/// 关系层流式读取的批大小（与 kernel `MAX_PAGE_SIZE` 同源）。
pub const DEFAULT_READ_BATCH: u32 = jpa_kernel::MAX_PAGE_SIZE;

/// 一次导出产出的 part 路径（相对工作区根）。
pub fn part_path(dataset_id: DatasetId, version: u64, ordinal: u32) -> String {
    format!(
        "datasets/{dataset_id}/v{version}/events-{ordinal:05}.col",
        version = version
    )
}

/// 合并后的单一 part 路径（§8.5）。
///
/// 刻意不复用 `events-00000.col`：`compact` 的输出路径不得与任何一个输入相同，
/// 而写入端本来就拒覆盖——撞名会让合并直接失败在一个看不出原因的报错上。
pub fn merged_path(dataset_id: DatasetId, version: u64) -> String {
    format!("datasets/{dataset_id}/v{version}/events-merged.col")
}

// --------------------------------------------------------------------------------------
// 行级摘要
// --------------------------------------------------------------------------------------

/// 一行的规范化字节：`table` + 按列名升序的 `(列名, 类型标签, 值)`。
///
/// 三处口径必须与 [`crate::entity_store`] 的写入无关而只与**表结构**有关，否则
/// 同一个数据集导出两次会得到不同摘要：
/// - 跳过 [`ROWID_COLUMN`]（它是 SQLite 的物理论位，不属于数据）；
/// - `NULL` 与「该键缺席」归一成同一个字节序列，即**都不产出字节**。这不是偷懒，而是
///   两侧读取语义本来就不同：关系层 `read_row` 会把投影内每一列都物化，NULL 列落成
///   `FieldValue::Null` 键；列式读取器反向约定「不把 `FieldValue::Null` 写回 map」
///   （否则写读不无损）。若这里给 NULL 产出标记字节，任何含 NULL 的行都会被判成
///   两侧不一致——那是对账器的假阳性，不是数据问题；
/// - 浮点取 `to_bits()`，避免 `0.1 + 0.2` 这类值在不同读取路径上被格式化掉末位。
fn canonical_row(row: &EntityRow) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(row.table.as_bytes());
    for (column, value) in &row.fields {
        if column == ROWID_COLUMN {
            continue;
        }
        // NULL 与「该键缺席」同义：连列名一起不产出（见上方两侧读取语义差异）。
        if matches!(value, FieldValue::Null) {
            continue;
        }
        out.push(0x01);
        out.extend_from_slice(column.as_bytes());
        match value {
            // 已在上面跳过，这里只为穷尽
            FieldValue::Null => {}
            FieldValue::Integer(v) => {
                out.push(b'i');
                out.extend_from_slice(&v.to_le_bytes());
            }
            FieldValue::Real(v) => {
                out.push(b'f');
                out.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            FieldValue::Text(v) => {
                out.push(b't');
                out.extend_from_slice(v.as_bytes());
            }
            FieldValue::Blob(v) => {
                out.push(b'b');
                out.extend_from_slice(&(v.len() as u64).to_le_bytes());
                out.extend_from_slice(v);
            }
        }
    }
    out
}

/// 每行摘要（sha256，32 字节）。
fn row_digest(row: &EntityRow) -> [u8; 32] {
    let checksum = Fingerprint::of_bytes(&canonical_row(row)).sha256;
    let hex = checksum.strip_prefix("sha256:").unwrap_or(&checksum);
    let mut bytes = [0_u8; 32];
    let nibble = |c: u8| -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            other => (other | 0x20).saturating_sub(b'a').saturating_add(10),
        }
    };
    for (index, slot) in bytes.iter_mut().enumerate() {
        let hi = hex.as_bytes().get(index * 2).copied().unwrap_or(b'0');
        let lo = hex.as_bytes().get(index * 2 + 1).copied().unwrap_or(b'0');
        *slot = (nibble(hi) << 4) | nibble(lo);
    }
    bytes
}

/// 剔除 `rowid`：列式 schema 取自 DDL 目录，`rowid` 不在其中，留着会被
/// `ColumnSchema::validate_rows` 判成「未声明的列」而整批拒绝。
fn strip_rowid(row: &mut EntityRow) {
    row.fields.remove(ROWID_COLUMN);
}

/// 顺序无关的多重集合摘要（模块头给出选型理由）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MultisetDigest {
    buckets: Vec<[u64; 2]>,
    rows: u64,
}

impl MultisetDigest {
    /// 空摘要。
    #[must_use]
    pub fn new() -> Self {
        Self {
            buckets: vec![[0; 2]; 256],
            rows: 0,
        }
    }

    /// 并入一行。
    pub fn add(&mut self, digest: &[u8; 32]) {
        let bucket = usize::from(digest[0]);
        let mut word = [0_u8; 8];
        word.copy_from_slice(&digest[1..9]);
        self.buckets[bucket][0] = self.buckets[bucket][0].wrapping_add(u64::from_be_bytes(word));
        self.buckets[bucket][1] += 1;
        self.rows += 1;
    }

    /// 已并入的行数。
    #[must_use]
    pub const fn rows(&self) -> u64 {
        self.rows
    }

    /// 摘要指纹：把 256 个桶按序序列化后取 sha256，供清单与审计引用。
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut bytes = Vec::with_capacity(4 + self.buckets.len() * 16);
        bytes.extend_from_slice(&self.rows.to_le_bytes());
        for bucket in &self.buckets {
            bytes.extend_from_slice(&bucket[0].to_le_bytes());
            bytes.extend_from_slice(&bucket[1].to_le_bytes());
        }
        Fingerprint::of_bytes(&bytes).sha256
    }
}

// --------------------------------------------------------------------------------------
// 结论类型
// --------------------------------------------------------------------------------------

/// 关系层与列式层的对账结论（全部是实测计数，不是估算）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciliation {
    /// `event_record` 侧行数
    pub relational_rows: u64,
    /// 列式 part 回读行数
    pub columnar_rows: u64,
    /// 关系层行摘要指纹
    pub relational_digest: String,
    /// 列式层行摘要指纹
    pub columnar_digest: String,
}

impl Reconciliation {
    /// 两侧是否逐行一致（行数 + 多重集合摘要同时相等）。
    #[must_use]
    pub fn matches(&self) -> bool {
        self.relational_rows == self.columnar_rows && self.relational_digest == self.columnar_digest
    }

    /// 不一致时的人类可读差异（CLI 与 `data_quality` 行都用它，避免「失败但没说为什么」）。
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        if self.matches() {
            return None;
        }
        let mut parts = Vec::new();
        if self.relational_rows != self.columnar_rows {
            parts.push(format!(
                "行数不符：关系层 {}，列式 {}",
                self.relational_rows, self.columnar_rows
            ));
        }
        if self.relational_digest != self.columnar_digest {
            parts.push(format!(
                "逐行摘要不符：关系层 {}，列式 {}",
                self.relational_digest, self.columnar_digest
            ));
        }
        Some(parts.join("；"))
    }
}

/// 只读预演结论：导出前给 CLI / 报告用的规模与归属判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPlan {
    /// 数据集
    pub dataset_id: DatasetId,
    /// 参与导出的来源（`event_record.source_id`）
    pub sources: Vec<DataSourceId>,
    /// 待导出行数
    pub rows: u64,
    /// 预计 part 数
    pub parts: u32,
    /// 目标数据集版本
    pub target_version: u64,
}

impl ExportPlan {
    /// 是否可以导出：空结果必须拒绝，否则会提交一个「清单为空、记录数 0」的版本，
    /// 把数据集从 READY 拖成「有清单但没有数据」的假就绪。
    #[must_use]
    pub fn is_exportable(&self) -> bool {
        self.rows > 0
    }
}

/// 一次导出的结论。
#[derive(Debug, Clone)]
pub struct ExportOutcome {
    /// 数据集
    pub dataset_id: DatasetId,
    /// 新数据集版本（§13.3：不是覆盖）
    pub version: u64,
    /// 两阶段登记的批次
    pub batch_id: BatchId,
    /// 产出的 part 相对路径
    pub parts: Vec<String>,
    /// 导出行数
    pub rows_exported: u64,
    /// 列式文件总字节
    pub size_bytes: u64,
    /// 提交进数据集版本的清单
    pub manifest: DatasetManifest,
    /// 逐行对账结论
    pub reconciliation: Reconciliation,
}

// --------------------------------------------------------------------------------------
// 导出器
// --------------------------------------------------------------------------------------

/// 事件表 → 列式 part 的导出器。
#[derive(Debug, Clone)]
pub struct ColumnarExporter {
    storage: Storage,
    rows_per_part: u32,
    block_rows: u32,
    read_batch: u32,
    merge_parts: bool,
}

impl ColumnarExporter {
    /// 用默认块参数（[`DEFAULT_ROWS_PER_PART`] / [`DEFAULT_BLOCK_ROWS`]）装配。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self {
            storage,
            rows_per_part: DEFAULT_ROWS_PER_PART,
            block_rows: DEFAULT_BLOCK_ROWS,
            read_batch: DEFAULT_READ_BATCH,
            merge_parts: false,
        }
    }

    /// 收紧 part / 块尺寸（测试与小工作区用）。
    #[must_use]
    pub fn with_part_shape(mut self, rows_per_part: u32, block_rows: u32) -> Self {
        self.rows_per_part = rows_per_part.max(1);
        self.block_rows = block_rows.max(1);
        self
    }

    /// 导出末尾把多个小 part 合并成一个（§8.5）。
    ///
    /// 合并后的行必须逐行等于合并前——本模块把它放在同一个句柄、同一个批次里做，
    /// 回读对账用的就是合并后的清单，所以「合并丢行」不可能被记成成功导出。
    /// 打开后导出的 part 数恒为 1（输入只有一个时 `compact` 会拒，这里直接跳过）。
    ///
    /// 默认**关**：合并是「先写一份新的、旧的要等回收」，归档瞬间的磁盘占用反而
    /// 变大；而默认 10 000 行/part 本身已把文件数压到个位，§8.5 要治的「海量
    /// 小文件」在默认形状下并不存在。只在调用方明知自己把 part 调得很小时才需要开。
    #[must_use]
    pub fn with_merge(mut self, merge: bool) -> Self {
        self.merge_parts = merge;
        self
    }

    /// 数据集归属的来源集合：`dataset.source_references` ∪ 该数据集解析会话的 `source_id`。
    ///
    /// 两个来源都要看而不是只取其一：导入落库时 `source_references` 由数据集记录
    /// 维护，而 `parse_task.source_id` 是会话侧的登记，二者在中断重连的场景下可能
    /// 不同步。只取一边就会安静地少导出一批事件。
    pub fn sources_of(&self, dataset_id: DatasetId) -> Result<Vec<DataSourceId>, JpaError> {
        let mut seen = BTreeSet::new();
        if let Some(record) = self
            .storage
            .datasets()
            .get(dataset_id)
            .map_err(|error| storage_error("export.dataset.get", &error))?
        {
            for source in record.source_references {
                seen.insert(source.to_string());
            }
        }
        let paginator = Paginator::new(self.storage.clone());
        let mut page = 1_u32;
        loop {
            let query = EntityQuery::new("parse_task")
                .with_filter(ColumnFilter::text("dataset_id", dataset_id.to_string()))
                .with_sort(SortSpec::asc("started_at"));
            let outcome = paginator
                .fetch(
                    query,
                    &PageMode::Offset {
                        page,
                        page_size: DEFAULT_READ_BATCH,
                    },
                )
                .map_err(|error| context("export.sessions", error))?;
            for row in &outcome.rows {
                if let Some(value) = row.text("source_id") {
                    seen.insert(value.to_string());
                }
            }
            if !outcome.has_more {
                break;
            }
            page += 1;
        }
        let mut out = Vec::with_capacity(seen.len());
        for raw in seen {
            out.push(parse_source_id("export.sessions", &raw)?);
        }
        Ok(out)
    }

    /// 只读预演：数出要导多少行、会切成几个 part。
    pub fn plan(&self, dataset_id: DatasetId) -> Result<ExportPlan, JpaError> {
        let record = self.require_dataset(dataset_id)?;
        let sources = self.sources_of(dataset_id)?;
        let rows = self.count_rows(&sources)?;
        let parts = u32::try_from(
            rows.saturating_add(u64::from(self.rows_per_part) - 1) / u64::from(self.rows_per_part),
        )
        .map_err(|error| {
            JpaError::invalid_input(format!("part 数超出可表示范围: {error}"))
                .with_operation("data-access.export.plan")
                .with_module("jpa-data-access")
        })?;
        Ok(ExportPlan {
            dataset_id,
            sources,
            rows,
            parts,
            target_version: record.dataset_version + 1,
        })
    }

    /// 执行导出：状态闸门 → 两阶段登记 → 分块写 part → 回读对账 → 提交新版本。
    ///
    /// 对账不过时批次 `abort()` 且**不提交**：宁可让调用方拿到一个失败，也不能
    /// 提交一个「清单说有多少行、盘上对不上」的版本——那会在 §17.1 的完整性
    /// 校验里以「文件丢失」的面目出现，调查方向被彻底带偏。
    pub fn export(&self, dataset_id: DatasetId, at: Timestamp) -> Result<ExportOutcome, JpaError> {
        // 终态闸门：归档/删除态不得接受新写入（§15.1、§13.2）。
        //
        // 这道检查必须在本层而不是指望 `mark_ingested`：`DatasetRecord::new_version`
        // 会把副本状态重置成 `Created`，提交时看到的是新版本而不是归档态——少了
        // 这一句，导出会静默把 `ARCHIVED` 数据集拽回 `READY`，等于一次没人申请的复活。
        // 不拿 [`DatasetState::accepts_writes`] 判定：它只认 CREATED/INGESTING，而 §11.3
        // 明确允许向 READY/PARTIAL 追加批次，用它会把正常的二次导出误拒。
        let record = self.require_dataset(dataset_id)?;
        if matches!(record.state, DatasetState::Archived | DatasetState::Deleted) {
            return Err(JpaError::invalid_input(format!(
                "数据集 {dataset_id} 处于 {} 态，不接受列式导出（归档需先恢复为可查询态）",
                record.state.label()
            ))
            .with_exit_code(ExitCode::PolicyDenied)
            .with_operation("data-access.export")
            .with_module("jpa-data-access")
            .with_target(dataset_id.to_string()));
        }
        let plan = self.plan(dataset_id)?;
        if !plan.is_exportable() {
            return Err(JpaError::invalid_input(format!(
                "数据集 {dataset_id} 没有可导出的事件行（来源 {} 个），拒绝产出空列式版本",
                plan.sources.len()
            ))
            .with_operation("data-access.export")
            .with_module("jpa-data-access")
            .with_target(dataset_id.to_string()));
        }
        let next: DatasetRecord = record.new_version(at.clone());
        let batch_id = BatchId::new();
        let engine = self
            .storage
            .columnar(dataset_id, next.dataset_version, SCHEMA_ID, at.clone())
            .map_err(|error| storage_error("export.columnar.handle", &error))?;

        let mut txn = match ImportTransaction::begin(
            &self.storage,
            dataset_id,
            next.dataset_version,
            batch_id,
            plan.rows,
            at.clone(),
        )? {
            BeginOutcome::Fresh(transaction) => *transaction,
            // 同一批次 ID 刚生成，只可能是重放被别人抢先提交：把结论交回调用方而不是
            // 再写一遍（§11.4 幂等）。
            BeginOutcome::Replay(existing) => {
                return Err(
                    JpaError::invalid_input(format!("批次 {existing} 已提交，未重复导出"))
                        .with_operation("data-access.export.begin")
                        .with_module("jpa-data-access"),
                );
            }
        };

        let mut relational = MultisetDigest::new();
        let mut pending: Vec<EntityRow> = Vec::new();
        let mut parts: Vec<String> = Vec::new();
        let mut written: u64 = 0;
        let mut manifest: Option<DatasetManifest> = None;
        let stream_result = (|| -> Result<(), JpaError> {
            let mut stream = self
                .row_stream(&plan.sources)
                .map_err(|error| context("export.stream", error))?;
            loop {
                let batch = stream.next_batch()?;
                let Some(rows) = batch else { break };
                for mut row in rows {
                    strip_rowid(&mut row);
                    relational.add(&row_digest(&row));
                    written += 1;
                    pending.push(row);
                    if pending.len() >= self.rows_per_part as usize {
                        let path = part_path(dataset_id, next.dataset_version, parts.len() as u32);
                        manifest = Some(self.write_part(&*engine, &path, &pending, &at)?);
                        parts.push(path);
                        pending.clear();
                    }
                }
            }
            if !pending.is_empty() {
                let path = part_path(dataset_id, next.dataset_version, parts.len() as u32);
                manifest = Some(self.write_part(&*engine, &path, &pending, &at)?);
                parts.push(path);
                pending.clear();
            }
            Ok(())
        })();
        if let Err(error) = stream_result {
            let temp = txn.abort(at.clone()).unwrap_or_default();
            let detail = if temp.is_empty() {
                error
            } else {
                error.with_diagnostic("abandoned_temp_files", temp.join(","))
            };
            return Err(context("export", detail));
        }

        if written != plan.rows {
            let _ = txn.abort(at.clone());
            return Err(JpaError::corrupted_data(format!(
                "导出过程中行数与预演不符：预演 {}，实际写出 {written}（两遍扫描之间集合变了，本版本不提交）",
                plan.rows
            ))
            .with_operation("data-access.export.count")
            .with_module("jpa-data-access"));
        }

        let mut manifest = manifest.ok_or_else(|| {
            let _ = txn.abort(at.clone());
            JpaError::internal_failure("写出至少一个 part 却没有拿到清单，本版本不提交".to_string())
                .with_operation("data-access.export.manifest")
                .with_module("jpa-data-access")
        })?;
        // §8.5：合并只在同一句柄内进行——`compact` 要求输入已在累积清单里，
        // 换一个句柄就看不到本轮写的 part。不抖版本号：合并是物理布局变化。
        if self.merge_parts && parts.len() > 1 {
            let merged = merged_path(dataset_id, next.dataset_version);
            let outcome = match engine.compact(&parts, &merged, self.block_rows, at.clone()) {
                Ok(outcome) => outcome,
                Err(error) => {
                    // 合并失败同样不能留下一个已登记未提交的批次（与其他失败路径同口径）
                    let _ = txn.abort(at.clone());
                    return Err(storage_error("export.compact", &error));
                }
            };
            manifest = outcome.manifest;
            parts = vec![merged];
        }
        let size_bytes = manifest.total_size();
        // 清单自洽由 `files_are_published` 负责；「文件真的在盘上」这一条只有握着
        // 布局的本层能查（`BatchStore::commit` 拿不到 layout），故在此补齐 §11.5 第 3 步。
        if let Some(layout) = self.storage.layout() {
            let missing: Vec<&str> = manifest
                .files
                .iter()
                .map(|entry| entry.relative_path.as_str())
                .filter(|relative| !layout.root().join(relative).exists())
                .collect();
            if !missing.is_empty() {
                let _ = txn.abort(at.clone());
                return Err(JpaError::invalid_input(format!(
                    "列式文件不在盘上，不提交该版本：{}",
                    missing.join(", ")
                ))
                .with_operation("data-access.export.exists")
                .with_module("jpa-data-access"));
            }
        }

        txn.mark_files_written(written, manifest.fingerprint(), at.clone())
            .map_err(|error| context("export.files_written", error))?;
        txn.mark_files_published(&manifest, at.clone())
            .map_err(|error| context("export.files_published", error))?;

        let columnar = self
            .scan_columnar(&manifest, &at)
            .map_err(|error| context("export.readback", error))?;
        let reconciliation = Reconciliation {
            relational_rows: relational.rows(),
            columnar_rows: columnar.rows(),
            relational_digest: relational.fingerprint(),
            columnar_digest: columnar.fingerprint(),
        };
        if let Some(detail) = reconciliation.describe() {
            let _ = txn.abort(at.clone());
            return Err(JpaError::corrupted_data(format!(
                "列式导出对账失败：{detail}（批次已回滚，未提交数据集版本）"
            ))
            .with_operation("data-access.export.reconcile")
            .with_module("jpa-data-access")
            .with_target(dataset_id.to_string()));
        }

        // 完整性判定属于导入方而不是导出方（JPA-02-012 §3.6、§15.2）：导出只是把
        // 已经落库的行重排成列式副本，它没有任何新证据说明解析缺口已被补齐。`record`
        // 必须是导出前读到的那一份——`new_version` 会把副本状态重置成 CREATED，从
        // `next` 上永远看不出这批数据本来有缺口。少了这一句，一次后台导出会把解析
        // 降级留下的 PARTIAL 数据集静默抬成 READY，而 PARTIAL 的全部意义就是
        // 「结论可以引用，但必须带着缺口声明」。
        let complete = !matches!(record.state, DatasetState::Partial);
        let committed = txn
            .commit(&next, &manifest, complete, at.clone())
            .map_err(|error| context("export.commit", error))?;
        debug_assert_eq!(committed.written_records, written);

        Ok(ExportOutcome {
            dataset_id,
            version: next.dataset_version,
            batch_id,
            parts,
            rows_exported: written,
            size_bytes,
            manifest,
            reconciliation,
        })
    }

    /// 独立复查：读回某版本清单声明的列式文件并与关系层重新对账。
    ///
    /// 与 [`ColumnarExporter::export`] 的区别是**不写任何东西**，因此可以挂在
    /// doctor / 定期完整性校验上（§17.2），也可以在归档之后验证 part 没被改动。
    pub fn reconcile(
        &self,
        dataset_id: DatasetId,
        version: u64,
        at: Timestamp,
    ) -> Result<Reconciliation, JpaError> {
        let manifest = self
            .storage
            .datasets()
            .current_manifest(dataset_id)
            .map_err(|error| storage_error("export.manifest", &error))?
            .filter(|manifest| manifest.version == version)
            .ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "数据集 {dataset_id} 没有版本 v{version} 的清单，无法对账"
                ))
                .with_operation("data-access.export.reconcile")
                .with_module("jpa-data-access")
            })?;
        let relational = self
            .relational_digest(&self.sources_of(dataset_id)?)
            .map_err(|error| context("export.relational_digest", error))?;
        let columnar = self
            .scan_columnar(&manifest, &at)
            .map_err(|error| context("export.columnar_digest", error))?;
        Ok(Reconciliation {
            relational_rows: relational.rows(),
            columnar_rows: columnar.rows(),
            relational_digest: relational.fingerprint(),
            columnar_digest: columnar.fingerprint(),
        })
    }

    /// 写出一个 part，返回写入端累积到此刻的清单（空批直接报错：
    /// 0 行的 part 会让清单合计与行数对不上）。
    fn write_part(
        &self,
        engine: &dyn ColumnarStore,
        relative: &str,
        rows: &[EntityRow],
        at: &Timestamp,
    ) -> Result<DatasetManifest, JpaError> {
        engine
            .write(relative, SCHEMA_ID, rows, self.block_rows, at.clone())
            .map_err(|error| storage_error("export.write_part", &error))
    }

    /// 按 `rowid` 推进的 KEYSET 流（§12.4：大数据一律不用 OFFSET 深翻）。
    fn row_stream(
        &self,
        sources: &[DataSourceId],
    ) -> Result<crate::pagination::RowStream, JpaError> {
        let paginator = Paginator::new(self.storage.clone());
        let query = EntityQuery::new(SOURCE_TABLE)
            .with_filter(source_filter(sources))
            .with_sort(SortSpec::asc(ROWID_COLUMN));
        paginator.stream(query, self.read_batch)
    }

    /// 只数行数（预演用，不构造摘要）。
    fn count_rows(&self, sources: &[DataSourceId]) -> Result<u64, JpaError> {
        let mut stream = self
            .row_stream(sources)
            .map_err(|error| context("export.count", error))?;
        let mut total = 0_u64;
        while let Some(batch) = stream.next_batch()? {
            total += batch.len() as u64;
        }
        Ok(total)
    }

    /// 关系层侧的行摘要（流式，内存与总行数无关）。
    fn relational_digest(&self, sources: &[DataSourceId]) -> Result<MultisetDigest, JpaError> {
        let mut stream = self
            .row_stream(sources)
            .map_err(|error| context("export.digest", error))?;
        let mut digest = MultisetDigest::new();
        while let Some(batch) = stream.next_batch()? {
            for row in &batch {
                digest.add(&row_digest(row));
            }
        }
        Ok(digest)
    }

    /// 回读列式 part 并算同一口径的行摘要。
    fn scan_columnar(
        &self,
        manifest: &DatasetManifest,
        at: &Timestamp,
    ) -> Result<MultisetDigest, JpaError> {
        let engine = self
            .storage
            .columnar(
                manifest.dataset_id,
                manifest.version,
                manifest.schema_id.clone(),
                at.clone(),
            )
            .map_err(|error| storage_error("export.scan", &error))?;
        let rows = engine
            .scan(manifest, &[], &[])
            .map_err(|error| storage_error("export.scan", &error))?;
        let mut digest = MultisetDigest::new();
        for row in &rows {
            digest.add(&row_digest(row));
        }
        Ok(digest)
    }

    fn require_dataset(&self, dataset_id: DatasetId) -> Result<DatasetRecord, JpaError> {
        self.storage
            .datasets()
            .get(dataset_id)
            .map_err(|error| storage_error("export.dataset.get", &error))?
            .ok_or_else(|| not_found("数据集", &dataset_id.to_string(), "export.dataset"))
    }
}

/// 把来源集合翻成一个 `IN` 条件。
fn source_filter(sources: &[DataSourceId]) -> ColumnFilter {
    ColumnFilter {
        column: "source_id".to_string(),
        op: FilterOp::In(
            sources
                .iter()
                .map(|source| FieldValue::Text(source.to_string()))
                .collect(),
        ),
    }
}

fn parse_source_id(operation: &str, raw: &str) -> Result<DataSourceId, JpaError> {
    raw.parse::<DataSourceId>().map_err(|error| {
        JpaError::corrupted_data(format!("来源标识 {raw} 非法: {error}"))
            .with_operation(format!("data-access.{operation}"))
            .with_module("jpa-data-access")
    })
}

fn context(stage: &str, error: JpaError) -> JpaError {
    error.with_operation(format!("data-access.{stage}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, created: i64) -> EntityRow {
        let mut row = EntityRow::new(SOURCE_TABLE, id);
        row.set("event_time", FieldValue::Integer(created));
        row.set("event_type", FieldValue::Text("GC_PAUSE".to_string()));
        row
    }

    #[test]
    fn the_digest_ignores_rowid_but_keeps_every_data_column() {
        let plain = row("a", 1);
        let mut with_rowid = row("a", 1);
        with_rowid.set(ROWID_COLUMN, FieldValue::Integer(7_000));
        assert_eq!(
            row_digest(&plain),
            row_digest(&with_rowid),
            "rowid 是物理论位，不能进摘要"
        );
        strip_rowid(&mut with_rowid);
        assert!(!with_rowid.fields.contains_key(ROWID_COLUMN));

        let mut shifted = row("a", 2);
        shifted.set("event_type", FieldValue::Text("GC_PAUSE".to_string()));
        assert_ne!(row_digest(&plain), row_digest(&shifted));
    }

    #[test]
    fn null_and_absent_mean_the_same_row() {
        let mut with_null = row("a", 1);
        with_null.set("note", FieldValue::Null);
        let without = row("a", 1);
        assert_eq!(
            row_digest(&with_null),
            row_digest(&without),
            "关系层把 NULL 物化成键而列式层不写回 NULL，不归一会把每一行都报成差异"
        );
        // 但空字符串与 NULL 必须不同——归一只到 NULL/缺席为止
        let mut with_empty = row("a", 1);
        with_empty.set("note", FieldValue::Text(String::new()));
        assert_ne!(row_digest(&with_empty), row_digest(&without));
    }

    #[test]
    fn the_accumulator_is_order_free_but_counts_rows() {
        let mut forward = MultisetDigest::new();
        let mut backward = MultisetDigest::new();
        let rows = vec![row("a", 1), row("b", 2), row("c", 3)];
        for row in &rows {
            forward.add(&row_digest(row));
        }
        for row in rows.iter().rev() {
            backward.add(&row_digest(row));
        }
        assert_eq!(forward.fingerprint(), backward.fingerprint());
        assert_eq!(forward.rows(), 3);

        // 少一行必须改变摘要：这正是「行数相同但内容不同」要能被发现的那一档
        let mut missing = MultisetDigest::new();
        for row in rows.iter().take(2) {
            missing.add(&row_digest(row));
        }
        missing.add(&row_digest(&row("a", 1)));
        assert_eq!(missing.rows(), 3);
        assert_ne!(missing.fingerprint(), forward.fingerprint());
    }

    #[test]
    fn reconciliation_needs_both_rows_and_digest_to_agree() {
        let ok = Reconciliation {
            relational_rows: 5,
            columnar_rows: 5,
            relational_digest: "sha256:a".into(),
            columnar_digest: "sha256:a".into(),
        };
        assert!(ok.matches());
        assert!(ok.describe().is_none());
        let torn = Reconciliation {
            relational_rows: 5,
            columnar_rows: 4,
            relational_digest: "sha256:a".into(),
            columnar_digest: "sha256:b".into(),
        };
        assert!(!torn.matches());
        let detail = torn.describe().expect("不一致必须给出原因");
        assert!(detail.contains("行数不符"), "{detail}");
        assert!(detail.contains("逐行摘要不符"), "{detail}");
    }

    #[test]
    fn part_paths_are_relative_and_do_not_collide_across_versions() {
        let id = DatasetId::new();
        assert_eq!(
            part_path(id, 2, 0),
            format!("datasets/{id}/v2/events-00000.col")
        );
        assert_ne!(part_path(id, 2, 0), part_path(id, 3, 0), "§13.3 不得覆盖");
        assert!(!part_path(id, 2, 1).starts_with('/'));
        // 合并输出不得撞上任何一个 part（写入端拒覆盖，撞名就是一个误诊入口）
        assert_ne!(merged_path(id, 2), part_path(id, 2, 0));
        assert!(!merged_path(id, 2).starts_with('/'));
    }

    #[test]
    fn an_empty_plan_is_not_exportable() {
        let plan = ExportPlan {
            dataset_id: DatasetId::new(),
            sources: Vec::new(),
            rows: 0,
            parts: 0,
            target_version: 2,
        };
        assert!(!plan.is_exportable(), "0 行不得提交空清单版本");
    }
}
