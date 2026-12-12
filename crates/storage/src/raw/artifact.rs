//! 原始资产登记记录（§4.2 来源信息 + §6.2 `data_asset` + `raw_artifact` 表）。
//!
//! 一条登记必须回答四个问题，缺一不可判定「这份原始数据还能不能用」：
//!
//! 1. 内容是什么 → `fingerprint`（SHA-256）与 `size_bytes`；
//! 2. 落在哪里 → `relative_path`（相对工作区根，绝不允许绝对路径）；
//! 3. 从哪来 → `source_uri` / `workspace_key` / `collected_at`；
//! 4. 现在还能读吗 → `verified_at` + 权限位 `mode`。
//!
//! `mode` 存的是八进制文本（如 `0444`）而不是布尔：§19.1「文件权限控制」在不同
//! 平台上的可用位不同，存原始值才能让 `doctor` 给出可核对的事实，而不是一个
//! 已经丢失信息的 true/false。

use std::path::{Path, PathBuf};

use jpa_kernel::Timestamp;

use crate::error::{StorageFailure, StorageResult};
use crate::metadata::{EntityRow, FieldValue};

/// 发布后的期望权限位：属主可读、组与其他只读，**没有任何写位**（§19.1）。
pub const READONLY_MODE: u32 = 0o444;

/// 删除前需要临时放开的最小权限（只给属主写位）。
pub const WRITABLE_MODE: u32 = 0o600;

/// 一条已登记的原始资产。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawArtifact {
    /// 资产 ID（同时作为 `raw_artifact.id` 与 `data_asset.id`）
    pub asset_id: String,
    /// 所属工作区（字符串形态，便于与 `WorkspaceId` 互转而不引入 kernel 依赖方向问题）
    pub workspace_key: String,
    /// 文件名（不含目录）
    pub file_name: String,
    /// 相对工作区根的路径
    pub relative_path: String,
    /// `sha256:<hex>`
    pub fingerprint: String,
    /// 字节数
    pub size_bytes: u64,
    /// 八进制权限位文本
    pub mode: String,
    /// 采集时间（来源侧时间，可能未知）
    pub collected_at: Option<Timestamp>,
    /// 入库时间
    pub registered_at: Timestamp,
    /// 最后一次校验时间
    pub verified_at: Option<Timestamp>,
    /// 去重来源：命中既有资产时记录那个既有 asset_id
    pub deduplicated_from: Option<String>,
}

impl RawArtifact {
    /// 主键（`raw_artifact.id`）。
    pub fn id(&self) -> &str {
        &self.asset_id
    }

    /// 落位的绝对路径。
    pub fn path_under(&self, root: &Path) -> PathBuf {
        root.join(&self.relative_path)
    }

    /// 权限位数值。解析失败返回 `None`（历史数据可能被手工改过）。
    ///
    /// 直接把整串当八进制解：`trim_start_matches('0')` 会把 `"0000"` 削成空串，
    /// 导致「无任何权限」这一最严格的只读态反而解不出来。
    pub fn mode_bits(&self) -> Option<u32> {
        let text = self.mode.trim();
        if text.is_empty() {
            return None;
        }
        u32::from_str_radix(text, 8).ok()
    }

    /// 是否已置为只读（DoD-3 第三项「只读权限位生效」的判定口径）。
    ///
    /// 判据是「**没有任何写位**」而不是 `== 0o444`：不同 umask 与平台可用位不同，
    /// 但只要 owner/group/other 的 w 位都是 0，§4.2「不得被覆盖」在文件系统层面就成立。
    pub fn is_read_only(&self) -> bool {
        match self.mode_bits() {
            Some(bits) => bits & 0o222 == 0,
            None => false,
        }
    }

    /// 转成入库行。
    pub fn to_row(&self) -> EntityRow {
        let mut row = EntityRow::empty("raw_artifact");
        row.set("id", FieldValue::Text(self.asset_id.clone()));
        row.set("asset_id", FieldValue::Text(self.asset_id.clone()));
        row.set(
            "workspace_key",
            FieldValue::Text(self.workspace_key.clone()),
        );
        row.set("workspace_id", FieldValue::Text(self.workspace_key.clone()));
        row.set("file_name", FieldValue::Text(self.file_name.clone()));
        row.set(
            "relative_path",
            FieldValue::Text(self.relative_path.clone()),
        );
        row.set("fingerprint", FieldValue::Text(self.fingerprint.clone()));
        row.set("size_bytes", FieldValue::Integer(self.size_bytes as i64));
        row.set("mode", FieldValue::Text(self.mode.clone()));
        row.set(
            "collected_at",
            self.collected_at
                .as_ref()
                .and_then(|t| t.unix_millis())
                .map_or(FieldValue::Null, FieldValue::Integer),
        );
        row.set(
            "verified_at",
            self.verified_at
                .as_ref()
                .and_then(|t| t.unix_millis())
                .map_or(FieldValue::Null, FieldValue::Integer),
        );
        row.set(
            "deduplicated_from",
            self.deduplicated_from
                .as_ref()
                .map_or(FieldValue::Null, |id| FieldValue::Text(id.clone())),
        );
        row.set("status", FieldValue::Text("REGISTERED".to_string()));
        row.set(
            "created_at",
            FieldValue::Integer(self.registered_at.unix_millis().unwrap_or(0)),
        );
        row.set(
            "updated_at",
            FieldValue::Integer(
                self.verified_at
                    .as_ref()
                    .and_then(|t| t.unix_millis())
                    .or_else(|| self.registered_at.unix_millis())
                    .unwrap_or(0),
            ),
        );
        row.set(
            "schema_version",
            FieldValue::Integer(crate::error::SUPPORTED_SCHEMA_VERSION),
        );
        row
    }

    /// 从库行还原。缺关键字段一律报错而不是给默认值——一条没有指纹的 raw 记录
    /// 后续所有校验都会「通过」，那是最危险的静默失败。
    pub fn from_row(row: &EntityRow) -> StorageResult<Self> {
        let require = |column: &str| -> StorageResult<String> {
            row.text(column).map(str::to_string).ok_or_else(|| {
                StorageFailure::Integrity(
                    crate::error::IntegrityTarget::Reference,
                    format!("raw_artifact {} 缺少 {column}", row.id().unwrap_or("?")),
                )
                .into_storage("raw.artifact")
            })
        };
        let asset_id = require("asset_id")?;
        let millis = |column: &str| row.integer(column).map(Timestamp::from_unix_millis);
        Ok(Self {
            asset_id: asset_id.clone(),
            workspace_key: require("workspace_key")?,
            file_name: require("file_name")?,
            relative_path: require("relative_path")?,
            fingerprint: require("fingerprint")?,
            size_bytes: row.integer("size_bytes").unwrap_or(0).max(0) as u64,
            mode: require("mode")?,
            collected_at: millis("collected_at"),
            registered_at: millis("created_at").unwrap_or_else(Timestamp::now),
            verified_at: millis("verified_at"),
            deduplicated_from: row.text("deduplicated_from").map(str::to_string),
        })
    }
}

/// 读取文件权限位并格式化成八进制文本。
///
/// 非 Unix 平台没有 POSIX 位模型，`set_readonly` 是唯一可用手段，因此返回
/// 一个表示「只读已置位」的合成值（`0o444` / `0o644`），并在 `RawArtifact::mode`
/// 里如实记录该合成值。
#[cfg(unix)]
pub fn mode_of(path: &Path) -> StorageResult<String> {
    use std::os::unix::fs::PermissionsExt;
    let meta =
        std::fs::metadata(path).map_err(|e| StorageFailure::Io(format!("读取权限失败: {e}")))?;
    Ok(format!("0{:o}", meta.permissions().mode() & 0o777))
}

/// [`mode_of`] 的非 Unix 臂：把「只读标记」合成为八进制文本（`0444` / `0644`）。
///
/// 合成而不是报错，是因为 §19.1 的权限披露在三个平台上都要有一行可写；诚实的做法
/// 是让调用方看得见「这是合成值」（`RawArtifact::mode` 原样记录），而不是让非 Unix
/// 臂缺席那一行。
#[cfg(not(unix))]
pub fn mode_of(path: &Path) -> StorageResult<String> {
    let meta =
        std::fs::metadata(path).map_err(|e| StorageFailure::Io(format!("读取权限失败: {e}")))?;
    Ok(if meta.permissions().readonly() {
        "0444".to_string()
    } else {
        "0644".to_string()
    })
}

/// 置为只读（§19.1 文件权限控制）。
pub fn set_read_only(path: &Path) -> StorageResult<()> {
    let mut perms = std::fs::metadata(path)
        .map_err(|e| StorageFailure::Io(format!("读取权限失败: {e}")))?
        .permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(path, perms)
        .map_err(|e| StorageFailure::Io(format!("置只读失败: {e}")).into_storage("raw.readonly"))
}

/// 临时放开写权限（仅限删除流程使用）。
///
/// Unix 上**不能**用 `set_readonly(false)`：它按 `0o222` 加写位，会把 `0444`
/// 变成全局可写，等于在删除窗口内给同机其它用户开了改写 raw 资产的口子，
/// 直接违反 §4.2/§19.1 的不可变保护。这里只补属主写位，组与其它位原样保留。
#[cfg(unix)]
pub fn clear_read_only(path: &Path) -> StorageResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta =
        std::fs::metadata(path).map_err(|e| StorageFailure::Io(format!("读取权限失败: {e}")))?;
    let mode = (meta.permissions().mode() & 0o777) | (WRITABLE_MODE & 0o200);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| StorageFailure::Io(format!("放开权限失败: {e}")).into_storage("raw.writable"))
}

/// 非 Unix 平台没有 POSIX 位模型，`set_readonly(false)` 是唯一手段，其语义即
/// 「撤销只读标记」，不会扩大他人可见的写权限。
///
/// 因此这里**刻意不改成** Unix 臂那套补属主写位的写法：NTFS 上没有「组写位」可保留，
/// 而 clippy 的 `permissions_set_readonly_false` 是按 Unix 语义发警的（它担心的是
/// `0o222` 全局可写），在本臂恰好不适指——按上面的理由豁免，而不是删掉这条真实需求。
#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
pub fn clear_read_only(path: &Path) -> StorageResult<()> {
    let mut perms = std::fs::metadata(path)
        .map_err(|e| StorageFailure::Io(format!("读取权限失败: {e}")))?
        .permissions();
    perms.set_readonly(false);
    std::fs::set_permissions(path, perms)
        .map_err(|e| StorageFailure::Io(format!("放开权限失败: {e}")).into_storage("raw.writable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact() -> RawArtifact {
        RawArtifact {
            asset_id: "a-1".into(),
            workspace_key: "ws".into(),
            file_name: "app.jfr".into(),
            relative_path: "raw/file/app.jfr".into(),
            fingerprint: "sha256:aa".into(),
            size_bytes: 10,
            mode: "0444".into(),
            collected_at: None,
            registered_at: Timestamp::from_unix_millis(1),
            verified_at: None,
            deduplicated_from: None,
        }
    }

    #[test]
    fn read_only_judgement_ignores_non_write_bits() {
        assert!(artifact().is_read_only());
        let mut loose = artifact();
        loose.mode = "0644".into();
        assert!(!loose.is_read_only(), "owner 有写位即不满足不可变");
        let mut group_writable = artifact();
        group_writable.mode = "0464".into();
        assert!(!group_writable.is_read_only());
        let mut zero = artifact();
        zero.mode = "0000".into();
        assert!(zero.is_read_only(), "无写位即视为只读");
    }

    #[test]
    fn row_round_trip_keeps_every_field() {
        let original = artifact();
        let back = RawArtifact::from_row(&original.to_row()).unwrap();
        assert_eq!(back, original);
    }

    #[test]
    fn missing_fingerprint_is_rejected_not_defaulted() {
        let mut row = artifact().to_row();
        row.fields.remove("fingerprint");
        let error = RawArtifact::from_row(&row).expect_err("缺指纹不得还原");
        assert!(matches!(
            error.failure,
            StorageFailure::Integrity(crate::error::IntegrityTarget::Reference, _)
        ));
    }

    #[test]
    fn mode_helpers_report_and_apply_readonly() {
        let dir = std::env::temp_dir().join(format!("jpa-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.bin");
        std::fs::write(&path, b"data").unwrap();
        set_read_only(&path).unwrap();
        let mode = mode_of(&path).unwrap();
        assert_eq!(mode, "0444", "只读后应为 0444，实际 {mode}");
        clear_read_only(&path).unwrap();
        let relaxed = mode_of(&path).unwrap();
        assert_ne!(relaxed, "0444");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bits = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                bits & 0o222,
                0o200,
                "放开只读只能加属主写位，实际 {bits:#o} 泄漏了组/其它写位"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
