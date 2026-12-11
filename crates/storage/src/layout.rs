//! Workspace 磁盘布局（JPA-07-005 §5.2「数据库组织」+ §8.1「目录结构」）。
//!
//! §5.2 给的树是：
//!
//! ```text
//! workspace/
//! ├── workspace.db
//! ├── raw/
//! ├── datasets/
//! ├── indexes/
//! ├── artifacts/
//! ├── cache/
//! ├── temp/
//! └── logs/
//! ```
//!
//! 本模块是这棵树的**唯一**代码化位置：raw 层写哪、列式文件放哪、临时文件放哪、
//! 备份放哪，全部由这里给出，避免各模块各自 `PathBuf::from("raw")` 造成同名不同义。
//!
//! **登记偏差 D-13**：§5.2 的树里没有备份目录，但 §16.1 要求备份七类对象、
//! §16.3 要求恢复时有明确来源。因此新增 `backups/`，位置与 §5.2 的其余目录同级。

use std::path::{Path, PathBuf};

/// §8.1 的 `datasets/` 一级分类目录（本实现按数据集类型分目录）。
pub const DATASET_CATEGORY_DIRS: [&str; 9] = [
    "profile",
    "jvm-events",
    "gc-events",
    "thread-events",
    "lock-events",
    "method-events",
    "traces",
    "metrics",
    "benchmark",
];

/// §4.4 原始层内部的来源分类（§4.2「原始文件/采集数据/字节流/外部工具导出」）。
pub const RAW_CATEGORY_DIRS: [&str; 4] = ["file", "collected", "stream", "external"];

/// 某个来源分类是否在 §4.4 四类之内。
///
/// 分类名会直接参与路径拼接，所以「不在四类里」同时意味着「可能是越界写」；
/// 把白名单做成函数而不是约定，新增分类时就会在编译期遇到这里。
pub fn is_raw_category(category: &str) -> bool {
    RAW_CATEGORY_DIRS.contains(&category)
}

/// 某个数据集分类是否在 §8.1 九类之内。
pub fn is_dataset_category(category: &str) -> bool {
    DATASET_CATEGORY_DIRS.contains(&category)
}

/// 工作区根目录及其固定子目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceLayout {
    /// 工作区根
    root: PathBuf,
}

impl WorkspaceLayout {
    /// 以根目录构造（不做存在性检查，检查在 [`WorkspaceLayout::ensure`]）。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 由元数据库路径推导：§5.2 规定 `workspace/workspace.db`，故根即 db 的父目录。
    ///
    /// `:memory:` 与无父目录的路径返回 `None`——文件层能力（raw/列式/备份）在内存库
    /// 上没有落点，必须由调用方显式处理而不是悄悄写到当前目录。
    pub fn from_database(db_path: &Path) -> Option<Self> {
        if db_path == Path::new(":memory:") {
            return None;
        }
        db_path.parent().map(Path::to_path_buf).map(Self::new)
    }

    /// 根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 元数据库文件（§5.2 `workspace.db`）。
    pub fn database(&self) -> PathBuf {
        self.root.join("workspace.db")
    }

    /// 原始层（§4.2 不可变）。
    pub fn raw(&self) -> PathBuf {
        self.root.join("raw")
    }

    /// 某个来源分类的原始目录；不在 §4.4 四类内返回 `None`。
    pub fn raw_category(&self, category: &str) -> Option<PathBuf> {
        is_raw_category(category).then(|| self.raw().join(category))
    }

    /// 列式数据集层（§8.1）。
    pub fn datasets(&self) -> PathBuf {
        self.root.join("datasets")
    }

    /// `{datasets}/{category}/{dataset_id}`；分类不在 §8.1 九类内返回 `None`。
    pub fn dataset_dir(&self, category: &str, dataset_id: &str) -> Option<PathBuf> {
        is_dataset_category(category).then(|| self.datasets().join(category).join(dataset_id))
    }

    /// 索引层。
    pub fn indexes(&self) -> PathBuf {
        self.root.join("indexes")
    }

    /// 派生产物层（§4.6 报告、火焰图、导出）。
    pub fn artifacts(&self) -> PathBuf {
        self.root.join("artifacts")
    }

    /// 缓存层（§14 可丢弃）。
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// 临时目录（§11.1 写入先落临时再原子发布；§16.4 崩溃检查扫描此处）。
    pub fn temp(&self) -> PathBuf {
        self.root.join("temp")
    }

    /// 归档目录（§15.2 冷数据归档）。
    pub fn archive(&self) -> PathBuf {
        self.root.join("archive")
    }

    /// 日志目录。
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// 备份目录（见模块头的 D-13）。
    pub fn backups(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// 一组备份的目录。
    pub fn backup_set(&self, backup_id: &str) -> PathBuf {
        self.backups().join(backup_id)
    }

    /// 全部固定子目录。
    pub fn subdirectories(&self) -> Vec<PathBuf> {
        vec![
            self.raw(),
            self.datasets(),
            self.indexes(),
            self.artifacts(),
            self.cache(),
            self.temp(),
            self.archive(),
            self.logs(),
            self.backups(),
        ]
    }

    /// 创建缺失的目录（幂等）。
    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        for dir in self.subdirectories() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// 该路径是否落在工作区根之内（防止 `../../etc` 之类的越界写）。
    ///
    /// 只做词法归一化比较，不调用 `canonicalize`：后者会解析符号链接，而 §19.1
    /// 明确要求「不得通过符号链接把数据写到工作区外」，因此符号链接必须被当作
    /// **不可解析**的路径处理，见 [`WorkspaceLayout::contains_existing`]。
    pub fn contains(&self, path: &Path) -> bool {
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let normalized = normalize_lexically(&joined);
        normalized.starts_with(&self.root)
    }

    /// 已存在路径的包含性检查：拒绝任何一层是符号链接的落点。
    pub fn contains_existing(&self, path: &Path) -> bool {
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        if !self.contains(&joined) {
            return false;
        }
        // 从根往下逐段检查符号链接（含文件本身）
        let relative = match joined.strip_prefix(&self.root) {
            Ok(rest) => rest,
            Err(_) => return false,
        };
        let mut cursor = self.root.clone();
        for part in relative.components() {
            cursor = cursor.join(part.as_os_str());
            if std::fs::symlink_metadata(&cursor)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false)
            {
                return false;
            }
        }
        true
    }
}

/// 词法折叠 `.` 与 `..`，不触碰文件系统。
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> WorkspaceLayout {
        WorkspaceLayout::new("/tmp/jpa-ws")
    }

    #[test]
    fn five_layer_dirs_are_all_present() {
        let l = layout();
        assert_eq!(l.database(), PathBuf::from("/tmp/jpa-ws/workspace.db"));
        assert_eq!(l.raw(), PathBuf::from("/tmp/jpa-ws/raw"));
        assert_eq!(l.datasets(), PathBuf::from("/tmp/jpa-ws/datasets"));
        assert_eq!(l.indexes(), PathBuf::from("/tmp/jpa-ws/indexes"));
        assert_eq!(l.temp(), PathBuf::from("/tmp/jpa-ws/temp"));
        assert_eq!(l.subdirectories().len(), 9);
    }

    #[test]
    fn dataset_path_follows_spec_tree() {
        // §8.1: datasets/{category}/{dataset_id}/{metadata.json,schema/,data/,manifest.json}
        let dir = layout()
            .dataset_dir("profile", "d-1")
            .expect("profile 是 §8.1 声明的分类");
        assert_eq!(dir, PathBuf::from("/tmp/jpa-ws/datasets/profile/d-1"));
        assert!(is_dataset_category("profile"));
        assert_eq!(DATASET_CATEGORY_DIRS.len(), 9);
        // 未知分类不得拼出路径：那等于让调用方递一个目录穿越串
        assert!(layout().dataset_dir("../../etc", "d-1").is_none());
        assert!(layout().raw_category("file").is_some());
        assert!(layout().raw_category("collec ted").is_none());
    }

    #[test]
    fn memory_database_has_no_file_layout() {
        assert!(WorkspaceLayout::from_database(Path::new(":memory:")).is_none());
    }

    #[test]
    fn traversal_attempts_leave_the_root() {
        let l = layout();
        assert!(l.contains(Path::new("raw/a.jfr")));
        assert!(
            !l.contains(Path::new("raw/../../../etc/passwd")),
            "../ 逃逸必须被识别"
        );
        assert!(l.contains(Path::new("raw/./sub/../a.jfr")));
    }

    #[test]
    fn absolute_paths_outside_root_are_rejected() {
        let l = layout();
        assert!(!l.contains(Path::new("/etc/passwd")));
        assert!(l.contains(Path::new(
            "/tmp/jpa-ws/datasets/profile/d-1/data/part-1.col"
        )));
    }

    #[test]
    fn ensure_creates_every_directory_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("jpa-layout-{}", std::process::id()));
        let l = WorkspaceLayout::new(&dir);
        l.ensure().unwrap();
        l.ensure().unwrap();
        for sub in l.subdirectories() {
            assert!(sub.is_dir(), "{} 应已创建", sub.display());
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
