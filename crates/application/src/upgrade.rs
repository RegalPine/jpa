//! 离线升级包（JPA-07-010 §12.4 八项 + §12.3 六项前置校验；WP-P9-012，入口文档 **C9**）。
//!
//! # 这个模块只回答一个问题：这个包现在能不能装
//!
//! §12.1 把更新服务的职责边界写死了——它只负责检查版本、取发布信息、验清单、给说明，
//! **不能因为存在更新就自动执行高风险数据库迁移**。§12.3  further 要求六项必须验证
//! （HTTPS / 清单签名 / 制品哈希 / 平台匹配 / 版本兼容 / 更新来源），并且「不得仅凭
//! 下载成功就执行安装」。因此本模块的出口是一个**结论对象** [`PackageReadiness`]，
//! 而不是一条安装路径：安装动作留在人手里（`scripts/release/*.sh`），本模块负责让
//! 「装不装得下去」这件事可以被机器复核。
//!
//! # 八项在类型层的样子
//!
//! §12.4 列的八项不是八个字段名，而是八个**必须可证的事实**。[`UpgradeManifest`] 把它们
//! 编成字段，[`UpgradeManifest::missing_items`] 负责把「形式上有个字段」与「实质上覆盖了
//! 这一项」分开——例如「签名」这一项的覆盖方式是**显式声明 Unsupported 并写出补偿控制**
//! （入口文档 **C9**：无 Developer ID 证书与公证，离线不可得），而不是留空、也不是写
//! 「已兼容」。留空会被读成「还没做」，写「已兼容」是虚报，两者都比不写更糟。
//!
//! # 为什么住在 application 而不是 contracts
//!
//! `contracts` 只依赖 kernel + domain（`architecture_guard` 那条白名单），拿不到文件系统，
//! 而 §12.4 第四项「文件哈希」必须**读盘算摘要**才有意义。版本轴本身（§4.3 九类）已经在
//! [`jpa_contracts::version::ProductVersionInfo`] 落位，这里只是把它嵌进包清单，不另建
//! 第二套版本模型。
//!
//! # 「不手填」在这条链上的兑现
//!
//! [`migration_spec`] 的 `to_schema_version` 与 `new_tables` 直接取
//! `jpa_storage::SUPPORTED_SCHEMA_VERSION` / `V3_NEW_TABLES`，与 Stage 8d 的三臂演练同源。
//! 结构校验里还有一条硬码 [`PackageProblem::SchemaVersionConflict`]：包声明的
//! `versions.database_schema_version` 必须等于 `migration.to_schema_version`——否则「清单
//! 抄了个好看的数字」这件事会在这里变红，而不是等到用户装完才发现开不了库。

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 包清单的文件名（包根下唯一入口，`load()` 只认这个名字）。
pub const MANIFEST_FILE_NAME: &str = "manifest.json";
/// 人读校验索引（§12.4 第四项的第二个可见面，供 `shasum -c` 复核）。
pub const CHECKSUM_INDEX_NAME: &str = "SHA256SUMS";
/// 摘要算法标识：清单里存的是裸 hex，算法名必须在清单里显式声明才可比对（§17.1 同一纪律）。
pub const HASH_ALGORITHM: &str = "sha256";
/// 清单自身的结构版本——与产品版本无关，改字段集就要抬它。
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// §12.4 第五项在本轮的唯一合法取值（入口文档 **C9**/**R-85**）。
pub const SIGNING_UNSUPPORTED: &str = "UNSUPPORTED";

/// §12.4 的八项，**顺序即清单里的核对顺序**。
///
/// 这是断言对象：[`UpgradeManifest::missing_items`] 的返回集必须由它驱动，少覆盖一项
/// 就是规范条款未交付。
pub const EIGHT_PACKAGE_ITEMS: [&str; 8] = [
    "main-program",
    "native-component",
    "version-manifest",
    "file-hash",
    "signature",
    "migration",
    "upgrade-guide",
    "rollback-guide",
];

/// 包内一个文件的用途角色（§12.4 用得上哪几类就列哪几类，不做开放式字符串）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageRole {
    /// 主程序（§12.4 第一项）：本轮是 `jpa` CLI 与 `JPA` Desktop 两个 Mach-O
    MainProgram,
    /// 必要 Native Component（§12.4 第二项）：`libagent_jvmti.dylib`
    NativeComponent,
    /// Migration 载体（§12.4 第六项）：迁移说明或迁移脚本
    Migration,
    /// 升级说明（§12.4 第七项）
    UpgradeGuide,
    /// 回滚说明（§12.4 第八项）
    RollbackGuide,
    /// Skill 包（07-010 §10.5：Skill 可独立升级，随包交付时必须同清单可验）
    SkillBundle,
}

impl PackageRole {
    /// 角色的稳定字符串面（清单与报告都用它，不用 `Debug` 形态）。
    pub const fn as_str(self) -> &'static str {
        match self {
            PackageRole::MainProgram => "main-program",
            PackageRole::NativeComponent => "native-component",
            PackageRole::Migration => "migration",
            PackageRole::UpgradeGuide => "upgrade-guide",
            PackageRole::RollbackGuide => "rollback-guide",
            PackageRole::SkillBundle => "skill-bundle",
        }
    }
}

/// 包内一个文件条目（§12.4 第四项「文件哈希」的载体）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageFile {
    /// 用途角色
    pub role: PackageRole,
    /// 相对包根的路径，POSIX 分隔；不得越出包根（见 [`PackageProblem::PathEscape`]）
    pub path: String,
    /// 64 位小写十六进制 SHA-256（不带 `sha256:` 前缀，算法由 `hash_algorithm` 声明）
    pub sha256: String,
    /// 声明长度：与摘要分开存，才能区分「文件被截断」与「内容被改」
    pub size_bytes: u64,
    /// 是否需要可执行位（主程序与 dylib 为真；说明文档为假）
    #[serde(default)]
    pub executable: bool,
}

/// 签名面（§12.4 第五项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningState {
    /// 已验证的 Developer ID 签名 + 公证：**本轮产出侧永不写这一支**
    Verified,
    /// 无签名：必须同时写出原因与补偿控制（入口文档 **C9**）
    Unsupported,
}

/// 签名声明的具体内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureProvenance {
    /// 签名状态
    pub state: SigningState,
    /// 状态的可读标识（`UNSUPPORTED` / `VERIFIED`），与 §4.3 的 UNSET 同一纪律：缺席要可读
    pub label: String,
    /// 签名身份；`Unsupported` 时为 `None`（不是空串——空串会被读成「有身份但没填」）
    pub identity: Option<String>,
    /// 是否公证；`Unsupported` 时为 `None`
    pub notarized: Option<bool>,
    /// `Unsupported` 时必填：为什么没有
    #[serde(default)]
    pub reason: String,
    /// `Unsupported` 时必填：拿什么替代（本轮是 sha256 清单 + 结构化 Manifest + 本地校验）
    #[serde(default)]
    pub compensating_control: String,
}

impl SignatureProvenance {
    /// 本轮唯一合法的构造：无签名、无公证，补偿控制写明。
    pub fn unsupported(reason: impl Into<String>, compensating_control: impl Into<String>) -> Self {
        Self {
            state: SigningState::Unsupported,
            label: SIGNING_UNSUPPORTED.to_string(),
            identity: None,
            notarized: None,
            reason: reason.into(),
            compensating_control: compensating_control.into(),
        }
    }
}

/// 数据库迁移声明（§12.4 第六项，接 §13.1「二进制回滚与数据库回滚分开」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationSpec {
    /// 可接受的最旧 schema
    pub from_schema_version: u32,
    /// 装完之后应当到达的 schema——**唯一合法来源是迁移代码里的常量**，见 [`migration_spec`]
    pub to_schema_version: u32,
    /// 单向迁移：旧版本不能直接读升级后的库（§13.1）
    pub forward_only: bool,
    /// 迁移前是否必须已有备份点（§13.2 推荐策略）
    pub requires_backup: bool,
    /// 本次新增的表名（P9 六表，与 `V3_NEW_TABLES` 同源）
    pub new_tables: Vec<String>,
    /// 是否随包附带迁移脚本；无脚本时 `None` 而不是空串
    pub script: Option<String>,
    /// 反向降级是否受支持：本轮为假，回滚只能走 §13.4 的离线整库替换
    pub downgrade_supported: bool,
}

/// 离线升级包清单（§12.4 八项 + §12.3 六项前置条件的载体）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeManifest {
    /// 清单结构版本
    pub manifest_schema_version: u32,
    /// 包标识：`{product}-{version}-{target}`
    pub package_id: String,
    /// 目标 triple（§12.3「平台匹配」）
    pub target: String,
    /// 包内产品版本（§12.3「版本兼容」的一侧）
    pub product_version: String,
    /// 允许从哪个版本起升（§12.3「版本兼容」的另一侧）
    pub min_product_version: String,
    /// §12.4 第三项：九类版本对象整体随清单交付
    pub versions: jpa_contracts::version::ProductVersionInfo,
    /// 摘要算法名
    pub hash_algorithm: String,
    /// §12.4 第五项
    pub signature: SignatureProvenance,
    /// §12.4 第六项
    pub migration: MigrationSpec,
    /// 包内文件清单（§12.4 第一、二、六、七、八项都落在这里）
    pub files: Vec<PackageFile>,
    /// §12.3「不得仅凭下载成功就执行安装」：装之前必须有人确认
    pub requires_user_confirmation: bool,
    /// §12.4「无外网环境下完成校验和安装」
    pub offline_capable: bool,
    /// 更新来源（§12.3 第六项）：离线包写明它是离线介质，不谎称 HTTPS 来源
    pub source: String,
}

impl UpgradeManifest {
    /// 按 §12.4 八项逐条核对，返回**未覆盖**的项名（全covered 时为空）。
    ///
    /// 这里的判据是实质而不是字段存在性：
    /// - `main-program` / `native-component`：清单里必须真有该角色的文件条目；
    /// - `version-manifest`：九类版本号与包声明必须自洽（[`UpgradeManifest::problems`] 里
    ///   的那条 `SchemaVersionConflict` 也算这一项的覆盖条件）；
    /// - `file-hash`：摘要算法声明一致、清单真有条目、且**每条**的摘要格式合法；
    /// - `signature`：`Unsupported` 必须带原因**且**带补偿控制；
    /// - `migration`：目标版本必须严格不小于来源版本；
    /// - 两份说明：必须各有一个条目，正文非空由 [`UpgradeManifest::problems`] 判。
    pub fn missing_items(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        let has_role = |role: PackageRole| self.files.iter().any(|f| f.role == role);
        if !has_role(PackageRole::MainProgram) {
            missing.push(EIGHT_PACKAGE_ITEMS[0]);
        }
        if !has_role(PackageRole::NativeComponent) {
            missing.push(EIGHT_PACKAGE_ITEMS[1]);
        }
        if self.versions.nine_versions().len() != 9
            || self.versions.database_schema_version != self.migration.to_schema_version
        {
            missing.push(EIGHT_PACKAGE_ITEMS[2]);
        }
        // 判据只看「有没有可信的摘要可验」，**不拿 size_bytes == 0 当代理**：空文件的
        // SHA-256（e3b0c442…）是完全合法的摘要，长度与摘要有效性是两条独立事实，
        // 长度失配已在 [`UpgradeManifest::verify_files`] 里单独报为具体问题。
        // 真实发布包里的 VCS 占位文件（.gitkeep）就是 0 字节，把它读成「文件哈希这一
        // 项没做」是假阳性（入口文档 **D-344**）。
        if self.hash_algorithm != HASH_ALGORITHM
            || self.files.is_empty()
            || self.files.iter().any(|f| !is_sha256_hex(&f.sha256))
        {
            missing.push(EIGHT_PACKAGE_ITEMS[3]);
        }
        if self.signature.state == SigningState::Unsupported
            && (self.signature.reason.trim().is_empty()
                || self.signature.compensating_control.trim().is_empty())
        {
            missing.push(EIGHT_PACKAGE_ITEMS[4]);
        }
        if self.migration.to_schema_version < self.migration.from_schema_version
            || !has_role(PackageRole::Migration)
        {
            missing.push(EIGHT_PACKAGE_ITEMS[5]);
        }
        if !has_role(PackageRole::UpgradeGuide) {
            missing.push(EIGHT_PACKAGE_ITEMS[6]);
        }
        if !has_role(PackageRole::RollbackGuide) {
            missing.push(EIGHT_PACKAGE_ITEMS[7]);
        }
        missing
    }

    /// 不读盘的结构性前置校验（§12.3 里除「制品哈希」之外的五条 + 清单自洽）。
    pub fn problems(&self, host_target: &str) -> Vec<PackageProblem> {
        let mut out = Vec::new();
        for item in self.missing_items() {
            out.push(PackageProblem::MissingItem(item));
        }
        if self.manifest_schema_version != MANIFEST_SCHEMA_VERSION {
            out.push(PackageProblem::BadManifestVersion {
                declared: self.manifest_schema_version,
                expected: MANIFEST_SCHEMA_VERSION,
            });
        }
        // C5 的手填探测：九类里的数据库 schema 轴必须等于迁移目标。两个数字一旦是从
        // 文档抄来的，就会在这里分叉（而不是等到用户装完发现开不了库）。
        if self.versions.database_schema_version != self.migration.to_schema_version {
            out.push(PackageProblem::SchemaVersionConflict {
                manifest: self.versions.database_schema_version,
                migration: self.migration.to_schema_version,
            });
        }
        if self.target != host_target {
            out.push(PackageProblem::PlatformMismatch {
                declared: self.target.clone(),
                actual: host_target.to_string(),
            });
        }
        if self.source.trim().is_empty() {
            out.push(PackageProblem::UnsignedWithoutDisclosure("source"));
        }
        if !self.offline_capable {
            out.push(PackageProblem::UnsignedWithoutDisclosure(
                "offline_capable（§12.4 要求无外网可完成校验）",
            ));
        }
        // §12.3：不得仅凭下载成功就执行安装。
        if !self.requires_user_confirmation {
            out.push(PackageProblem::InstallWithoutConfirmation);
        }
        // §13.1/§13.2：单向结构升级却没有备份要求，等于把回滚路径删掉。
        if self.migration.forward_only
            && self.migration.to_schema_version > self.migration.from_schema_version
            && !self.migration.requires_backup
        {
            out.push(PackageProblem::DowngradeWithoutBackup);
        }
        if self.migration.downgrade_supported && self.migration.forward_only {
            out.push(PackageProblem::UnsignedWithoutDisclosure(
                "migration（forward_only 与 downgrade_supported 同时为真）",
            ));
        }
        for file in &self.files {
            if !is_sha256_hex(&file.sha256) {
                out.push(PackageProblem::BadHashFormat {
                    path: file.path.clone(),
                    value: file.sha256.clone(),
                });
            }
            if is_escaping(&file.path) {
                out.push(PackageProblem::PathEscape {
                    path: file.path.clone(),
                });
            }
        }
        for guide in [PackageRole::UpgradeGuide, PackageRole::RollbackGuide] {
            if let Some(file) = self.files.iter().find(|f| f.role == guide) {
                if file.size_bytes < MIN_GUIDE_BYTES {
                    out.push(PackageProblem::GuideWithoutBody {
                        path: file.path.clone(),
                    });
                }
            }
        }
        // 同一个路径被列两次：哈希核对到底以哪条为准？含糊不得。
        let mut seen = BTreeSet::new();
        for file in &self.files {
            if !seen.insert(file.path.as_str()) {
                out.push(PackageProblem::DuplicateEntry {
                    path: file.path.clone(),
                });
            }
        }
        out
    }

    /// 逐条读盘算摘要（§12.4 第四项的真正兑现）。
    pub fn verify_files(&self, root: &Path) -> Vec<PackageProblem> {
        let mut out = Vec::new();
        for file in &self.files {
            let path = match resolve_in_package(root, &file.path) {
                Some(path) => path,
                None => {
                    out.push(PackageProblem::PathEscape {
                        path: file.path.clone(),
                    });
                    continue;
                }
            };
            let (digest, size) = match hash_file(&path) {
                Ok(pair) => pair,
                Err(_) => {
                    out.push(PackageProblem::FileAbsent {
                        path: file.path.clone(),
                    });
                    continue;
                }
            };
            if size != file.size_bytes {
                out.push(PackageProblem::SizeMismatch {
                    path: file.path.clone(),
                    expected: file.size_bytes,
                    actual: size,
                });
            }
            // 长度对得上但内容被改，只有摘要能抓住——所以两条都要比，不能只比长度省事。
            if digest != file.sha256 {
                out.push(PackageProblem::HashMismatch {
                    path: file.path.clone(),
                    expected: file.sha256.clone(),
                    actual: digest,
                });
            }
            if file.executable && !has_exec_bit(&path) {
                out.push(PackageProblem::NotExecutable {
                    path: file.path.clone(),
                });
            }
        }
        out
    }
}

/// 迁移目标 schema 的取数口。
///
/// `SUPPORTED_SCHEMA_VERSION` 在 storage 侧是 `i64`（SQLite `PRAGMA user_version` 的原
/// 生宽度），而清单与版本对象都用 `u32`：转换必须显式，而且超出范围时要**炸**而不是
/// 退回 0——一个报成「schema 0」的发布清单会让排障人往完全错误的方向找。
pub fn supported_schema_version() -> u32 {
    u32::try_from(jpa_storage::SUPPORTED_SCHEMA_VERSION)
        .expect("SUPPORTED_SCHEMA_VERSION 是迁移步数计数，必须落在 u32 之内")
}

/// 迁移声明的**唯一权威构造**：两个数字与六张表名都取自迁移代码，不接受调用方传入。
///
/// 这是入口文档 **C5**「`database_schema_version` 由迁移代码权威输出、不手填」在发布面上
/// 的同一形态——清单里的数字与真正的 `apply_v3` 不可能漂移，因为它们不是两处字面量。
pub fn migration_spec() -> MigrationSpec {
    MigrationSpec {
        from_schema_version: 0,
        to_schema_version: supported_schema_version(),
        forward_only: true,
        requires_backup: true,
        new_tables: jpa_storage::V3_NEW_TABLES
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
        // 本轮没有独立的迁移脚本：升级时由 `Storage::open` 自动跑迁移链，
        // 因此这里给 `None` 而不是造一个不存在的文件名来凑第八项。
        script: None,
        downgrade_supported: false,
    }
}

/// 一次校验的结论。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageReadiness {
    /// 是否没有任何硬问题
    pub ok: bool,
    /// 全部问题（含已按 §12.4 归纳出的缺项）
    pub problems: Vec<PackageProblem>,
    /// 签名面（原样透传，便于报告直接引用，不让读者从 problems 里反推）
    pub signing: SigningState,
    /// 已覆盖的 §12.4 项数（`0..=8`）
    pub covered_items: usize,
    /// 无外网是否可完成校验
    pub installable_offline: bool,
    /// 安装前是否仍需人确认（恒为真才是合规的；为假说明清单绕过了 §12.3）
    pub requires_confirmation: bool,
}

/// 落盘的包（清单 + 包根）。
#[derive(Debug, Clone)]
pub struct UpgradePackage {
    /// 包根
    pub root: PathBuf,
    /// 已解析的清单
    pub manifest: UpgradeManifest,
}

impl UpgradePackage {
    /// 从包根读清单。读不到 / 不是合法 JSON 都算硬失败，不当成「没有问题」。
    pub fn load(root: impl AsRef<Path>) -> Result<Self, PackageError> {
        let root = root.as_ref();
        let path = root.join(MANIFEST_FILE_NAME);
        let text = std::fs::read_to_string(&path)
            .map_err(|_| PackageError::ManifestMissing(path.display().to_string()))?;
        let manifest: UpgradeManifest = serde_json::from_str(&text)
            .map_err(|err| PackageError::ManifestUnparsable(err.to_string()))?;
        Ok(Self {
            root: root.to_path_buf(),
            manifest,
        })
    }

    /// 完整前置校验：结构（不读盘）+ 文件摘要（读盘）。
    pub fn readiness(&self) -> PackageReadiness {
        let mut problems = self
            .manifest
            .problems(&jpa_contracts::version::target_triple());
        problems.extend(self.manifest.verify_files(&self.root));
        PackageReadiness {
            ok: problems.is_empty(),
            covered_items: EIGHT_PACKAGE_ITEMS.len() - self.manifest.missing_items().len(),
            signing: self.manifest.signature.state,
            installable_offline: self.manifest.offline_capable,
            requires_confirmation: self.manifest.requires_user_confirmation,
            problems,
        }
    }
}

/// 清单本身读不到时的错误（与「清单里有问题」是两类事）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageError {
    /// 包根下没有 `manifest.json`
    ManifestMissing(String),
    /// 清单不是合法 JSON / 字段集不对
    ManifestUnparsable(String),
    /// 包里有既不属于任何角色、也不是清单/索引的文件（不能默默略过）
    UnclassifiedFiles(Vec<String>),
    /// 包里缺某个必须存在的角色（§12.4 第一、二、六、七、八项之一）
    MissingRole(PackageRole),
    /// 打包时的 I/O 失败（读目录 / 算摘要）——与「清单内容不对」必须分流
    PackIo(String),
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackageError::ManifestMissing(path) => write!(f, "离线包缺少清单文件: {path}"),
            PackageError::ManifestUnparsable(reason) => {
                write!(f, "离线包清单无法解析: {reason}")
            }
            PackageError::UnclassifiedFiles(paths) => write!(
                f,
                "包里有 {} 个无法归类的文件，拒绝打包（宁可拒包也不默默略过）: {}",
                paths.len(),
                paths.join(", ")
            ),
            PackageError::MissingRole(role) => {
                write!(f, "包里缺 §12.4 要求的构件: {}", role.as_str())
            }
            PackageError::PackIo(reason) => write!(f, "离线包扫描失败: {reason}"),
        }
    }
}

impl std::error::Error for PackageError {}

/// 一条前置校验问题。
///
/// 只导 `Serialize` 不导 `Deserialize`：`MissingItem(&'static str)` 借的是静态生命周期，
/// 反序列化拿不到同等寿命的源，硬要收回来只能把项名退化成 `String`，而那样就丢掉了
/// 「名字必须来自 [`EIGHT_PACKAGE_ITEMS`]」这个编译期约束。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum PackageProblem {
    /// §12.4 八项之一未覆盖
    MissingItem(&'static str),
    /// 清单声明的文件不在盘上
    FileAbsent {
        /// 包内相对路径
        path: String,
    },
    /// 内容被改（长度可能没变）
    HashMismatch {
        /// 包内相对路径
        path: String,
        /// 清单声明的摘要
        expected: String,
        /// 本机实测的摘要
        actual: String,
    },
    /// 文件比声明的长/短
    SizeMismatch {
        /// 包内相对路径
        path: String,
        /// 清单声明的字节数
        expected: u64,
        /// 盘上实测的字节数
        actual: u64,
    },
    /// 摘要字段不是 64 位小写 hex
    BadHashFormat {
        /// 包内相对路径
        path: String,
        /// 清单里那个不合法的字面值
        value: String,
    },
    /// 目标平台与本机不符（§12.3 平台匹配）
    PlatformMismatch {
        /// 清单声明的 triple
        declared: String,
        /// 本机 triple
        actual: String,
    },
    /// 清单声明的 schema 与迁移目标不一致（C5 的手填 detector）
    SchemaVersionConflict {
        /// 版本对象里那个数
        manifest: u32,
        /// 迁移链声明的那个数
        migration: u32,
    },
    /// 单向结构升级没要求备份点（§13.1/§13.2）
    DowngradeWithoutBackup,
    /// 未经确认就能装（§12.3）
    InstallWithoutConfirmation,
    /// 该披露的地方是空的（签名原因、来源、互相矛盾的两个声明）
    UnsignedWithoutDisclosure(&'static str),
    /// 路径越出包根（`..`/绝对路径）——离线包的真实攻击面
    PathEscape {
        /// 被拒绝的清单路径
        path: String,
    },
    /// 同一路径列了两次
    DuplicateEntry {
        /// 重复出现的包内路径
        path: String,
    },
    /// 说明文件短到不可能是正文
    GuideWithoutBody {
        /// 说明文件的包内路径
        path: String,
    },
    /// 声明需要可执行位但盘上没有
    NotExecutable {
        /// 缺可执行位的包内路径
        path: String,
    },
    /// 清单结构版本不符
    BadManifestVersion {
        /// 清单声明的结构版本
        declared: u32,
        /// 本轮认的结构版本
        expected: u32,
    },
}

impl std::fmt::Display for PackageProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackageProblem::MissingItem(item) => write!(f, "§12.4 八项未覆盖: {item}"),
            PackageProblem::FileAbsent { path } => write!(f, "清单声明的文件不存在: {path}"),
            PackageProblem::HashMismatch {
                path,
                expected,
                actual,
            } => write!(f, "文件内容与清单摘要不符: {path}（期望 {expected}，实得 {actual}）"),
            PackageProblem::SizeMismatch {
                path,
                expected,
                actual,
            } => write!(f, "文件长度与清单不符: {path}（期望 {expected}，实得 {actual}）"),
            PackageProblem::BadHashFormat { path, value } => {
                write!(f, "摘要字段不是合法的 {HASH_ALGORITHM} 小写十六进制: {path} = {value}")
            }
            PackageProblem::PlatformMismatch { declared, actual } => {
                write!(f, "目标平台不匹配: 包为 {declared}，本机 {actual}")
            }
            PackageProblem::SchemaVersionConflict { manifest, migration } => write!(
                f,
                "清单的 database_schema_version {manifest} 与迁移目标 {migration} 不一致（数字必须来自迁移代码）"
            ),
            PackageProblem::DowngradeWithoutBackup => write!(
                f,
                "单向结构升级未要求备份点：升级失败时没有可回到的一致性位置"
            ),
            PackageProblem::InstallWithoutConfirmation => {
                write!(f, "清单允许未经用户确认即安装（违反 §12.3）")
            }
            PackageProblem::UnsignedWithoutDisclosure(field) => {
                write!(f, "{field} 为空或自相矛盾：该披露的事实必须可读")
            }
            PackageProblem::PathEscape { path } => {
                write!(f, "清单路径越出包根，拒绝解析: {path}")
            }
            PackageProblem::DuplicateEntry { path } => {
                write!(f, "同一路径在清单里出现两次，摘要核对无法确定以哪条为准: {path}")
            }
            PackageProblem::GuideWithoutBody { path } => {
                write!(f, "说明文件没有正文（少于 {MIN_GUIDE_BYTES} 字节）: {path}")
            }
            PackageProblem::NotExecutable { path } => {
                write!(f, "清单声明需要可执行位但盘上没有: {path}")
            }
            PackageProblem::BadManifestVersion { declared, expected } => write!(
                f,
                "清单结构版本不符: 声明 {declared}，本版本认 {expected}"
            ),
        }
    }
}

/// 说明文件的最小正文长度：一份只有标题行的说明不足以指导一次升级或回滚。
pub const MIN_GUIDE_BYTES: u64 = 200;

/// 摘要字段的形状判据（64 位小写 hex）。
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch))
}

/// 清单路径是否试图越出包根。
fn is_escaping(path: &str) -> bool {
    let p = Path::new(path);
    path.is_empty()
        || p.is_absolute()
        || path.contains('\\')
        || p.components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
}

/// 把清单路径解析到包根之下；越界返回 `None`（调用方判 [`PackageProblem::PathEscape`]）。
///
/// 这里**不能**用 `fs::canonicalize` 之后再比前缀：文件还不存在时 canonicalize 直接失败，
/// 而「清单声明了但盘上缺文件」是另一条更该报出来的问题。
pub fn resolve_in_package(root: &Path, path: &str) -> Option<PathBuf> {
    if is_escaping(path) {
        return None;
    }
    Some(root.join(path))
}

/// 流式算一个文件的 SHA-256 与长度。
fn hash_file(path: &Path) -> std::io::Result<(String, u64)> {
    const CHUNK: usize = 64 * 1024;
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; CHUNK];
    let mut total = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok((hex, total))
}

/// 盘上是否带可执行位（非 POSIX 平台没有权限位，视为「无从判定」返回真，由平台门另判）。
#[cfg(unix)]
fn has_exec_bit(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn has_exec_bit(_path: &Path) -> bool {
    true
}

/// 从包根扫描并**生成**清单（§12.4 八项的生成侧）。
///
/// 为什么要一个生成侧而不是手写 `manifest.json`：第三项（版本 Manifest）与第六项
/// （Migration）的数字一旦是人抄的，就会出现「清单说 schema 3、迁移代码只到 2」而
/// 装完才暴。这里九类版本取自传入的
/// [`jpa_contracts::version::ProductVersionInfo`]（入口自己的出口），迁移轴取自
/// [`migration_spec`]（迁移代码），两者都不是字面量。
///
/// `min_product_version` 是个例外：它是**一次发布决策**（本轮 C5：单跳 0.5.0 → 2.0.0），
/// 代码里没有这个事实的源，所以下给调用方而不是在库里写一个默认值。
pub fn build_manifest(
    root: &Path,
    versions: jpa_contracts::version::ProductVersionInfo,
    min_product_version: &str,
    source: &str,
) -> Result<UpgradeManifest, PackageError> {
    let mut files = Vec::new();
    let mut unknown = Vec::new();
    let mut walk = Vec::new();
    walk.push(root.to_path_buf());
    while let Some(dir) = walk.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|err| PackageError::PackIo(format!("读包目录失败: {err}")))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk.push(path);
                continue;
            }
            let rel = relative_posix(root, &path);
            // 清单与它的人读索引不是被验对象，不能自包含（否则每次重包摘要都变）。
            if rel == MANIFEST_FILE_NAME || rel == CHECKSUM_INDEX_NAME {
                continue;
            }
            let Some(role) = role_of(&rel) else {
                unknown.push(rel);
                continue;
            };
            let (sha256, size_bytes) = hash_file(&path)
                .map_err(|err| PackageError::PackIo(format!("算摘要失败 {rel}: {err}")))?;
            files.push(PackageFile {
                role,
                path: rel,
                sha256,
                size_bytes,
                executable: has_exec_bit(&path),
            });
        }
    }
    if !unknown.is_empty() {
        // 宁可拒包也不默默略过：一个没归类的文件进了发布包，就是清单上看不到的载荷。
        return Err(PackageError::UnclassifiedFiles(unknown));
    }
    for role in [
        PackageRole::MainProgram,
        PackageRole::NativeComponent,
        PackageRole::Migration,
        PackageRole::UpgradeGuide,
        PackageRole::RollbackGuide,
    ] {
        if !files.iter().any(|file| file.role == role) {
            return Err(PackageError::MissingRole(role));
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let migration = migration_spec();
    let target = jpa_contracts::version::target_triple();
    Ok(UpgradeManifest {
        manifest_schema_version: MANIFEST_SCHEMA_VERSION,
        package_id: format!("{}-{}-{}", "jpa", versions.product_version, target),
        target,
        product_version: versions.product_version.clone(),
        min_product_version: min_product_version.to_string(),
        versions,
        hash_algorithm: HASH_ALGORITHM.to_string(),
        signature: SignatureProvenance::unsupported(
            SIGNING_UNSUPPORTED_REASON,
            SIGNING_UNSUPPORTED_CONTROL,
        ),
        migration,
        files,
        requires_user_confirmation: true,
        offline_capable: true,
        source: source.to_string(),
    })
}

/// 本轮产出侧固定的两句签名声明（入口文档 **C9**/**R-85**）。
pub const SIGNING_UNSUPPORTED_REASON: &str =
    "构建环境无 Developer ID 证书与公证凭据，离线不可得；打包未执行 codesign，因此无发布者身份（TeamIdentifier/Authority 缺失）。注：Apple Silicon 链接器会写入强制性 adhoc 签名（linker-signed），那是运行前提而不是发布者签名";
/// 无签名时的补偿控制。
pub const SIGNING_UNSUPPORTED_CONTROL: &str =
    "sha256 清单 + 结构化 Manifest + 本机 `jpa release verify` 逐文件复算";

/// 包内路径→角色的归类规则（打包面与测试共用一份，避免两处各写一套）。
pub fn role_of(rel: &str) -> Option<PackageRole> {
    if rel == "docs/UPGRADE.md" {
        Some(PackageRole::UpgradeGuide)
    } else if rel == "docs/ROLLBACK.md" {
        Some(PackageRole::RollbackGuide)
    } else if rel.starts_with("migrations/") {
        Some(PackageRole::Migration)
    } else if rel.starts_with("bin/") {
        Some(PackageRole::MainProgram)
    } else if rel.starts_with("lib/") || rel.ends_with(".dylib") || rel.ends_with(".so") {
        Some(PackageRole::NativeComponent)
    } else if rel.starts_with("skills/") {
        Some(PackageRole::SkillBundle)
    } else {
        None
    }
}

/// 把绝对路径转成包内 POSIX 相对路径。
fn relative_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<String>>()
        .join("/")
}

/// 写一份 §12.4 第四项的人读索引（`shasum -a 256 -c` 可直接吃）。
pub fn checksum_index(manifest: &UpgradeManifest) -> String {
    let mut out = String::new();
    for file in &manifest.files {
        out.push_str(&format!("{}  {}\n", file.sha256, file.path));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一份正文够长的说明（够不够长由**声明长度**判，见 [`MIN_GUIDE_BYTES`]）。
    fn guide_text(title: &str) -> String {
        let mut text = format!("# {title}\n\n");
        for index in 0..12 {
            text.push_str(&format!(
                "{index}. 这一步必须做完再进下一步，跳过会把回滚路径删掉。\n"
            ));
        }
        text
    }

    /// 写一个包内文件并回它的清单条目（摘要是**真算出来的**，不是填的假值）。
    fn entry(
        dir: &Path,
        role: PackageRole,
        rel: &str,
        bytes: &[u8],
        executable: bool,
    ) -> PackageFile {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let (sha256, size_bytes) = hash_file(&path).unwrap();
        PackageFile {
            role,
            path: rel.to_string(),
            sha256,
            size_bytes,
            executable,
        }
    }

    /// 一份八项齐的清单（默认全部落盘）。
    fn scene(dir: &Path) -> UpgradeManifest {
        let files = vec![
            entry(
                dir,
                PackageRole::MainProgram,
                "bin/jpa",
                b"Mach-O-CLI",
                true,
            ),
            entry(
                dir,
                PackageRole::NativeComponent,
                "lib/libagent_jvmti.dylib",
                b"Mach-O-DYLIB",
                true,
            ),
            entry(
                dir,
                PackageRole::Migration,
                "migrations/V2-to-V3.md",
                guide_text("迁移说明").as_bytes(),
                false,
            ),
            entry(
                dir,
                PackageRole::UpgradeGuide,
                "docs/UPGRADE.md",
                guide_text("升级说明").as_bytes(),
                false,
            ),
            entry(
                dir,
                PackageRole::RollbackGuide,
                "docs/ROLLBACK.md",
                guide_text("回滚说明").as_bytes(),
                false,
            ),
        ];
        let migration = migration_spec();
        UpgradeManifest {
            manifest_schema_version: MANIFEST_SCHEMA_VERSION,
            package_id: format!(
                "jpa-{}-{}",
                env!("CARGO_PKG_VERSION"),
                jpa_contracts::version::target_triple()
            ),
            target: jpa_contracts::version::target_triple(),
            product_version: env!("CARGO_PKG_VERSION").to_string(),
            min_product_version: "0.5.0".to_string(),
            versions: jpa_contracts::version::ProductVersionInfo::base(migration.to_schema_version),
            hash_algorithm: HASH_ALGORITHM.to_string(),
            signature: SignatureProvenance::unsupported(
                "构建环境无 Developer ID 证书与公证凭据（入口文档 C9/R-85）",
                "sha256 清单 + 结构化 Manifest + 本机 verify_files 复核",
            ),
            migration,
            files,
            requires_user_confirmation: true,
            offline_capable: true,
            source: "offline-medium".to_string(),
        }
    }

    /// §12.4 八项齐的包必须**一条问题都不报**——这条是其余用例的对照臂。
    #[test]
    fn the_eight_package_items_are_covered_by_a_well_formed_package() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = scene(dir.path());
        assert_eq!(
            manifest.missing_items(),
            Vec::<&'static str>::new(),
            "八项应当全部覆盖"
        );
        assert_eq!(manifest.verify_files(dir.path()), Vec::new());
        let host = jpa_contracts::version::target_triple();
        assert_eq!(
            manifest.problems(&host),
            Vec::new(),
            "齐件的包不该有任何硬问题"
        );
    }

    /// **缺项要按名字报出来**，不能只给一个「校验失败」。
    #[test]
    fn dropping_the_rollback_guide_names_the_missing_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = scene(dir.path());
        manifest
            .files
            .retain(|f| f.role != PackageRole::RollbackGuide);
        assert_eq!(manifest.missing_items(), vec!["rollback-guide"]);
        let problems = manifest.problems(&manifest.target.clone());
        assert!(
            problems.contains(&PackageProblem::MissingItem("rollback-guide")),
            "缺第八项必须以名字出现在问题集里: {problems:?}"
        );
    }

    /// **签名面的 C9 口径**：Unsupported 必须带原因与补偿控制，且 label 恒为 UNSUPPORTED。
    #[test]
    fn an_unsupported_signature_must_carry_reason_and_compensating_control() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = scene(dir.path());
        assert_eq!(manifest.signature.state, SigningState::Unsupported);
        assert_eq!(manifest.signature.label, SIGNING_UNSUPPORTED);
        assert!(manifest.signature.identity.is_none() && manifest.signature.notarized.is_none());

        let mut hollow = scene(dir.path());
        hollow.signature.reason = "  ".to_string();
        assert_eq!(hollow.missing_items(), vec!["signature"]);
        // 「写了字段但内容空」与「没这项」在 §12.4 的核对里是同一件事：都不算覆盖。
    }

    /// 本轮**不得**产出 `Verified`：签名面虚报成「已签名」是 C9 明确禁止的形态。
    #[test]
    fn the_verified_signing_state_is_not_reachable_from_this_release() {
        let json = serde_json::to_value(scene_struct_only()).unwrap();
        assert_eq!(json["signature"]["state"], "unsupported");
        assert_eq!(json["signature"]["label"], SIGNING_UNSUPPORTED);
        assert!(
            json["signature"]["identity"].is_null(),
            "Unsupported 的签名身份必须是 null，空串会被读成「有身份没填」: {json}"
        );
    }

    /// 只含清单结构、不依赖临时目录的版本（给 serde 用例用）。
    fn scene_struct_only() -> UpgradeManifest {
        let migration = migration_spec();
        UpgradeManifest {
            manifest_schema_version: MANIFEST_SCHEMA_VERSION,
            package_id: "jpa-test".to_string(),
            target: jpa_contracts::version::target_triple(),
            product_version: env!("CARGO_PKG_VERSION").to_string(),
            min_product_version: "0.5.0".to_string(),
            versions: jpa_contracts::version::ProductVersionInfo::base(migration.to_schema_version),
            hash_algorithm: HASH_ALGORITHM.to_string(),
            signature: SignatureProvenance::unsupported("无证书", "sha256 清单"),
            migration,
            files: Vec::new(),
            requires_user_confirmation: true,
            offline_capable: true,
            source: "offline-medium".to_string(),
        }
    }

    /// **C5 的手填探测**：清单的数据库轴 ≠ 迁移目标时必须变红。
    #[test]
    fn a_hand_copied_schema_number_diverges_from_the_migration_target() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = scene(dir.path());
        let host = manifest.target.clone();
        assert!(
            !manifest
                .problems(&host)
                .iter()
                .any(|p| matches!(p, PackageProblem::SchemaVersionConflict { .. })),
            "同源的数字不该被判冲突"
        );
        // 抄一个「看起来对」的旧值：迁移链还没到 3 时候的 2。
        manifest.versions.database_schema_version = manifest.migration.to_schema_version - 1;
        let problems = manifest.problems(&host);
        assert!(
            problems
                .iter()
                .any(|p| matches!(p, PackageProblem::SchemaVersionConflict { .. })),
            "抄来的 schema 数字必须被抓到: {problems:?}"
        );
        // 同时它也毁掉第三项的覆盖（清单版本号不再自洽）。
        assert!(manifest.missing_items().contains(&"version-manifest"));
    }

    /// **迁移声明来自迁移代码**，不是这里的字面量。
    #[test]
    fn migration_spec_is_sourced_from_the_migration_code() {
        let spec = migration_spec();
        // 这里与**未经转换的源**比：只比 `supported_schema_version()` 自己是个恒等式（假绿），
        // 换成把 u32 推回 i64 去对 storage 常量，才能挡住“清单里随手写个 4”。
        assert_eq!(
            i64::from(spec.to_schema_version),
            jpa_storage::SUPPORTED_SCHEMA_VERSION,
            "迁移目标必须等于 storage 的权威常量"
        );
        assert_eq!(
            spec.new_tables,
            jpa_storage::V3_NEW_TABLES
                .iter()
                .map(|name| (*name).to_string())
                .collect::<Vec<String>>(),
            "新增表清单必须与 apply_v3 的断言对象同一份"
        );
        assert!(spec.forward_only && spec.requires_backup && !spec.downgrade_supported);
    }

    /// 越界路径既不解析也不允许进清单（离线包的真实攻击面）。
    #[test]
    fn paths_that_escape_the_package_root_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["../evil", "/etc/passwd", "a/../../b", "win\\path"] {
            assert!(
                resolve_in_package(dir.path(), bad).is_none(),
                "{bad} 必须被拒绝"
            );
        }
        assert!(resolve_in_package(dir.path(), "bin/jpa").is_some());

        let mut manifest = scene_struct_only();
        manifest.files.push(PackageFile {
            role: PackageRole::MainProgram,
            path: "../jpa".to_string(),
            sha256: "a".repeat(64),
            size_bytes: 10,
            executable: true,
        });
        let problems = manifest.problems(&manifest.target.clone());
        assert!(
            problems
                .iter()
                .any(|p| matches!(p, PackageProblem::PathEscape { .. })),
            "越界条目必须变红: {problems:?}"
        );
    }

    /// §12.3「不得仅凭下载成功就执行安装」。
    #[test]
    fn install_never_proceeds_without_confirmation_or_backup() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = scene(dir.path());
        let host = manifest.target.clone();
        manifest.requires_user_confirmation = false;
        assert!(
            manifest
                .problems(&host)
                .contains(&PackageProblem::InstallWithoutConfirmation),
            "允许静默安装必须变红"
        );

        let mut no_backup = scene(dir.path());
        no_backup.migration.requires_backup = false;
        assert!(
            no_backup
                .problems(&host)
                .contains(&PackageProblem::DowngradeWithoutBackup),
            "单向结构升级不要求备份点，等于删掉回滚路径"
        );
    }

    /// **改一个字节就要变红**，而且长度没变——只比长度是抓不到的。
    #[test]
    fn tampering_one_byte_breaks_the_digest_without_changing_the_size() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = scene(dir.path());
        let path = dir.path().join("bin/jpa");
        let original = std::fs::read(&path).unwrap();
        let mut tampered = original.clone();
        tampered[0] ^= 0xff;
        std::fs::write(&path, &tampered).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            original.len() as u64,
            "本用例的前提是长度不变"
        );
        let problems = manifest.verify_files(dir.path());
        assert_eq!(problems.len(), 1, "只该报被改的那一条: {problems:?}");
        assert!(matches!(
            problems[0],
            PackageProblem::HashMismatch { ref path, .. } if path == "bin/jpa"
        ));
    }

    /// 文件缺失与文件被截断是两类问题，报告里不许混成一个。
    #[test]
    fn an_absent_file_and_a_truncated_file_are_different_problems() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = scene(dir.path());

        std::fs::remove_file(dir.path().join("lib/libagent_jvmti.dylib")).unwrap();
        let problems = manifest.verify_files(dir.path());
        assert!(
            problems.iter().any(|p| matches!(
                p,
                PackageProblem::FileAbsent { path } if path == "lib/libagent_jvmti.dylib"
            )),
            "缺文件必须报 FileAbsent: {problems:?}"
        );

        std::fs::write(dir.path().join("bin/jpa"), b"Mach-O-C").unwrap();
        let problems = manifest.verify_files(dir.path());
        assert!(
            problems
                .iter()
                .any(|p| matches!(p, PackageProblem::SizeMismatch { .. })),
            "被截断必须另报 SizeMismatch: {problems:?}"
        );
        assert!(
            !problems
                .iter()
                .any(|p| matches!(p, PackageProblem::FileAbsent { path } if path == "bin/jpa")),
            "bin/jpa 还在盘上，不该被误报成缺失（上面那条 FileAbsent 是上半截删掉的 dylib）: {problems:?}"
        );
    }

    /// 只有一行标题的说明文件不算交付了 §12.4 第七/八项。
    #[test]
    fn a_placeholder_guide_is_reported_without_body() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = scene(dir.path());
        let guide = manifest
            .files
            .iter_mut()
            .find(|f| f.role == PackageRole::RollbackGuide)
            .unwrap();
        guide.sha256 = {
            let (digest, _) = hash_file(&dir.path().join(&guide.path)).unwrap();
            digest
        };
        std::fs::write(dir.path().join(&guide.path), "# 回滚\n").unwrap();
        guide.size_bytes = 8;
        let host = manifest.target.clone();
        assert!(
            manifest
                .problems(&host)
                .iter()
                .any(|p| matches!(p, PackageProblem::GuideWithoutBody { .. })),
            "占位正文必须判为未交付"
        );
    }

    /// 清单必须能被机器复核：八项在 JSON 面上都要有键。
    #[test]
    fn the_manifest_serializes_with_all_eight_items_visible() {
        let json = serde_json::to_value(scene_struct_only()).unwrap();
        for key in [
            "package_id",
            "target",
            "product_version",
            "min_product_version",
            "versions",
            "hash_algorithm",
            "signature",
            "migration",
            "files",
            "requires_user_confirmation",
            "offline_capable",
            "source",
        ] {
            assert!(json.get(key).is_some(), "清单缺键 {key}: {json}");
        }
        // 第三项（版本 Manifest）必须是 §4.3 九类的**整体**，不是单个字符串：九个字段名
        // 逐个在场才算数（只比字段个数会把“多一个无关字段”当成覆盖）。
        let versions = json["versions"].as_object().expect("清单必须带版本对象");
        for key in [
            "product_version",
            "desktop_version",
            "cli_version",
            "core_version",
            "database_schema_version",
            "data_schema_version",
            "skill_version",
            "native_component_version",
            "external_tool_compat",
        ] {
            assert!(versions.contains_key(key), "版本清单缺 {key}: {json}");
        }
        // 第六项的两个数字来自迁移代码，因此 JSON 面上也必须是 3。
        assert_eq!(
            json["migration"]["to_schema_version"].as_i64(),
            Some(jpa_storage::SUPPORTED_SCHEMA_VERSION)
        );
        assert_eq!(
            json["migration"]["new_tables"].as_array().map(Vec::len),
            Some(jpa_storage::V3_NEW_TABLES.len())
        );
    }

    /// `SHA256SUMS` 的形态必须能被 `shasum -a 256 -c` 直接吃。
    #[test]
    fn checksum_index_lists_every_declared_file() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = scene(dir.path());
        let index = checksum_index(&manifest);
        assert_eq!(index.lines().count(), manifest.files.len());
        for line in index.lines() {
            let mut parts = line.split("  ");
            let digest = parts.next().unwrap_or_default();
            let path = parts.next().unwrap_or_default();
            assert!(is_sha256_hex(digest), "索引里的摘要列不合法: {line}");
            assert!(
                manifest.files.iter().any(|f| f.path == path),
                "索引列出了一个清单之外的路径: {line}"
            );
        }
    }

    /// 从包根读盘 → 完整结论；缺清单是错误，不是「零问题」。
    #[test]
    fn loading_a_package_without_manifest_is_an_error_not_a_clean_bill() {
        let dir = tempfile::tempdir().unwrap();
        let err = UpgradePackage::load(dir.path()).unwrap_err();
        assert!(matches!(err, PackageError::ManifestMissing(_)));

        let manifest = scene(dir.path());
        std::fs::write(
            dir.path().join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let package = UpgradePackage::load(dir.path()).unwrap();
        let readiness = package.readiness();
        assert_eq!(readiness.covered_items, EIGHT_PACKAGE_ITEMS.len());
        assert!(readiness.ok, "齐件的包应当通过: {:?}", readiness.problems);
        assert_eq!(readiness.signing, SigningState::Unsupported);
        assert!(readiness.installable_offline && readiness.requires_confirmation);
    }

    /// 一个**合法的空文件**不得把 §12.4 第四项判成未覆盖。真实发布包里就有这种文件
    /// （每个 Skill 的 `examples/` 与 `references/` 下的 `.gitkeep`，本轮实测 20 个），
    /// 旧实现拿 `size_bytes == 0` 当「摘要不可信」的代理，于是 `jpa release verify` 对
    /// **任何**真包都判红。空文件的 SHA-256 是 `e3b0c442…`，本身完全合法。
    #[test]
    fn a_legitimately_empty_file_is_still_a_covered_hash() {
        let dir = tempfile::tempdir().unwrap();
        seed_package(dir.path());
        std::fs::create_dir_all(dir.path().join("skills/gc-analysis/examples")).unwrap();
        std::fs::write(dir.path().join("skills/gc-analysis/examples/.gitkeep"), b"").unwrap();
        // 版本轴必须对齐迁移目标：这里故意用 `migration_spec()` 而不是字面量——上一版本用
        // 例填了 `base(0)`，于是被 `SchemaVersionConflict` 拖住 `version-manifest` 而红。那
        // 是一次有用的红：它证明手填一个 schema 数字确实会被抓住（**C5**）。
        let versions =
            jpa_contracts::version::ProductVersionInfo::base(migration_spec().to_schema_version);
        let mut manifest = build_manifest(dir.path(), versions, "0.5.0", "offline-medium").unwrap();
        let empty = manifest
            .files
            .iter()
            .find(|f| f.size_bytes == 0)
            .expect("包里的 .gitkeep 应该成为一个条目");
        assert!(
            is_sha256_hex(&empty.sha256),
            "空文件必须有合法摘要，实得 {}",
            empty.sha256
        );
        assert_eq!(
            empty.sha256, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "这就是空字节串的标准 SHA-256，说明摘要真算过而不是没算"
        );
        assert_eq!(
            manifest.missing_items(),
            Vec::<&'static str>::new(),
            "含空文件的包不得把 file-hash 误判为未覆盖"
        );

        // 反方向：清单里一个条目都没有时，「文件哈希」确实是空的，必须报出来。
        // 这才是旧实现拿长度当代理时想真正拦住的那个情形。
        manifest.files.clear();
        assert!(
            manifest.missing_items().contains(&"file-hash"),
            "空清单不应该算作已覆盖文件哈希"
        );
    }

    /// 按发布包布局塞六个文件（两个主程序 + dylib + 迁移说明 + 两份指南）。
    ///
    /// 主程序叫 `bin/jpa` 与 `bin/jpa-desktop` 而不是 `bin/jpa` / `bin/JPA`：本机 APFS
    /// 是**大小写不敏感**卷，两个名字在盘上是同一个文件（本用例首跑就是 6 个条
    /// 目变 5 个才发现这一点）。发布包内的构件命名不得靠大小写区分，否则在
    /// macOS/Windows 上打包会静默少一个构件。
    fn seed_package(dir: &Path) {
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        for rel in ["bin/jpa", "bin/jpa-desktop", "lib/libjpa_agent_jvmti.dylib"] {
            let path = dir.join(rel);
            std::fs::write(&path, format!("Mach-O 制品 {rel}")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        std::fs::write(
            dir.join("migrations/V2-to-V3.md"),
            guide_text("迁移说明").as_bytes(),
        )
        .unwrap();
        std::fs::write(
            dir.join("docs/UPGRADE.md"),
            guide_text("升级说明").as_bytes(),
        )
        .unwrap();
        std::fs::write(
            dir.join("docs/ROLLBACK.md"),
            guide_text("回滚说明").as_bytes(),
        )
        .unwrap();
    }

    /// 归类规则：发布布局的每一个路径都要有个说得出名字的角色。
    #[test]
    fn the_pack_rules_classify_the_release_layout() {
        for (rel, role) in [
            ("bin/jpa", PackageRole::MainProgram),
            ("bin/jpa-desktop", PackageRole::MainProgram),
            ("lib/libagent_jvmti.dylib", PackageRole::NativeComponent),
            ("lib/x86_64/libagent.so", PackageRole::NativeComponent),
            ("migrations/V2-to-V3.md", PackageRole::Migration),
            ("docs/UPGRADE.md", PackageRole::UpgradeGuide),
            ("docs/ROLLBACK.md", PackageRole::RollbackGuide),
            ("skills/gc-analysis/SKILL.md", PackageRole::SkillBundle),
        ] {
            assert_eq!(role_of(rel), Some(role), "{rel} 归类不对");
        }
        // 没规则的路径必须是 `None`：正是这个分支让下面的「拒包」用例能成立。
        assert_eq!(role_of("README.md"), None);
        assert_eq!(role_of("etc/jpa.conf"), None);
    }

    /// **一个没归类的文件就要拒包**：清单看不到的载荷就是发布风险。
    #[test]
    fn packing_refuses_a_package_with_an_unclassified_file() {
        let dir = tempfile::tempdir().unwrap();
        seed_package(dir.path());
        std::fs::write(dir.path().join("extra.bin"), b"payload").unwrap();
        let versions =
            jpa_contracts::version::ProductVersionInfo::base(migration_spec().to_schema_version);
        let err = build_manifest(dir.path(), versions, "0.5.0", "offline-medium").unwrap_err();
        match &err {
            PackageError::UnclassifiedFiles(paths) => {
                assert_eq!(paths, &["extra.bin".to_string()], "{err}")
            }
            other => panic!("应该报未归类，实得 {other:?}"),
        }
    }

    /// 缺回滚说明时打包必须拒——那是 §12.4 第八项，不是可选附件。
    #[test]
    fn packing_refuses_a_package_without_the_rollback_guide() {
        let dir = tempfile::tempdir().unwrap();
        seed_package(dir.path());
        std::fs::remove_file(dir.path().join("docs/ROLLBACK.md")).unwrap();
        let versions =
            jpa_contracts::version::ProductVersionInfo::base(migration_spec().to_schema_version);
        let err = build_manifest(dir.path(), versions, "0.5.0", "offline-medium").unwrap_err();
        assert_eq!(err, PackageError::MissingRole(PackageRole::RollbackGuide));
    }

    /// 端到端：造包 → 生成清单 → 落盘 → 重新读回 → 八项齐且零问题。
    ///
    /// 这条是发布面的“形式通过”门：它跑的是真盘、真摘要、真 JSON 往回，
    /// 任何一处字段集与结构不匹配都会在这里红。
    #[test]
    fn a_packed_directory_verifies_itself_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        seed_package(dir.path());
        let versions =
            jpa_contracts::version::ProductVersionInfo::base(migration_spec().to_schema_version);
        let manifest =
            build_manifest(dir.path(), versions.clone(), "0.5.0", "offline-medium").unwrap();
        assert_eq!(manifest.files.len(), 6, "布局塑了六个文件");
        assert_eq!(manifest.missing_items(), Vec::<&'static str>::new());
        // 第三项与第六项的数字来自入口与迁移代码，不是手抄。
        assert_eq!(manifest.versions, versions);
        assert_eq!(manifest.target, jpa_contracts::version::target_triple());

        std::fs::write(
            dir.path().join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(CHECKSUM_INDEX_NAME),
            checksum_index(&manifest),
        )
        .unwrap();
        // 重读时清单与索引必须被跳过，不能反过来把自己算成第八个未归类文件。
        let repacked = build_manifest(dir.path(), versions, "0.5.0", "offline-medium").unwrap();
        assert_eq!(repacked.files, manifest.files, "清单与索引不该进被验集合");

        let package = UpgradePackage::load(dir.path()).unwrap();
        let readiness = package.readiness();
        assert!(
            readiness.ok,
            "自己包的包应当自检通过: {:?}",
            readiness.problems
        );
    }
}
