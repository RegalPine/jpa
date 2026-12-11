//! 产品版本对象（JPA-07-010 §4.3 九类版本 + §4.4 统一版本信息）。
//!
//! 计划入口文档 **C5** 裁定：P9 单跳 0.5.0 → 2.0.0，九版本对象以
//! [`ProductVersionInfo`] 落 `contracts`，其中 `database_schema_version` **由迁移代码
//! 权威输出，不得手填**。本模块把「谁有资格提供哪一个数字」写成类型层面的约束：
//!
//! - 三个可由本 crate 自证的字段（product / core / data schema）在 [`ProductVersionInfo::base`]
//!   里就地取常量源（workspace 版本、`jpa-domain::SCHEMA_VERSION`）；
//! - 其余六个字段一律 `Option` 或由调用方以参数交出，因为**本 crate 没有资格知道**：
//!   数据库 schema 住在 `storage`、Skill 版本住在 `agent-skill`、Native 组件是一段
//!   cdylib（`agent-jvmti` 是 `crate-type = ["cdylib"]` 且 `[lib] test = false`，没有可
//!   链接的 rlib 面，版本号只能从**制品本身**取）、外部工具兼容界住在发布配置。
//!
//! # 为什么不复用 `jpa_kernel::VersionInfo`
//!
//! 那个类型是 JPA-09-003 §8.4 的**数据侧**五类版本（Schema / Producer / Parser /
//! Dataset / Engine），描述「这份数据是谁产出的」；§4.3 的九类是**产品侧**构件版本
//! （这个安装包里的 Desktop 是多少）。两者轴不同，混用一个枚举会让 `jpa version` 的
//! 输出随数据侧改动而漂移，故分列。

use serde::{Deserialize, Serialize};

/// §4.3 要求的九类版本对象标签，**顺序即 `jpa version` 的打印顺序**。
///
/// 这是一个断言对象：[`ProductVersionInfo::nine_versions`] 的长度必须与它一致，
/// 少一类就是规范条款未交付（守护用例见本模块测试）。
pub const NINE_VERSION_LABELS: [&str; 9] = [
    "product",
    "desktop",
    "cli",
    "core-engine",
    "data-schema",
    "database-schema",
    "agent-skill",
    "native-component",
    "external-tool-compat",
];

/// 统一版本信息（JPA-07-010 §4.4 建议结构的逐字段实现）。
///
/// §4.4 的十个字段原样保留（含 `build_id` / `git_commit` / `build_timestamp` / `target`
/// 这四个制品识别面），另外补三个 `Option` 以覆盖 §4.3 的九类——补字段而不是复用
/// `core_version`，因为「Core Engine Version」与「Agent Skill Version」在升级里是
/// **不同步**的两件事（07-010 §10.5：Skill 可独立升级）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProductVersionInfo {
    /// Product Version：产品版本，取 workspace 版本（所有 jpa-* crate 同版本发布）
    pub product_version: String,
    /// Desktop Version：本进程若不是 Desktop 则为 `None`
    pub desktop_version: Option<String>,
    /// CLI Version：本进程若不是 CLI 则为 `None`
    pub cli_version: Option<String>,
    /// Core Engine Version：分析/存储/查询引擎版本
    pub core_version: String,
    /// Database Schema Version：**唯一合法来源是 `jpa_storage::SUPPORTED_SCHEMA_VERSION`**
    pub database_schema_version: u32,
    /// Data Schema Version（§4.4 定为 u32）：取 `jpa_domain::SCHEMA_VERSION` 的**主版本**
    pub data_schema_version: u32,
    /// 制品构建标识，见 [`ProductVersionInfo::build_id_of`]（可重复构建的稳定键）
    pub build_id: String,
    /// git 提交；未由构建环境提供时为 `unknown`
    pub git_commit: String,
    /// 构建时间戳；未由构建环境提供时为 `unknown`
    pub build_timestamp: String,
    /// 目标 triple，优先取构建环境注入，否则由 `cfg!` 组合推出
    pub target: String,
    /// Agent Skill Version（§4.3 第七类）：由能看见 `agent-skill` 的入口填写
    pub skill_version: Option<String>,
    /// Native Component Version（§4.3 第八类）：由打包面从制品自身取回
    pub native_component_version: Option<String>,
    /// External Tool Compatibility Version（§4.3 第九类）
    pub external_tool_compat: Option<String>,
}

impl ProductVersionInfo {
    /// 只填「本 crate 能自证」的四类，其余留待入口与打包面补齐。
    ///
    /// `database_schema_version` 以参数交出而**不给默认值**，是 C5「不得手填」的类型层
    /// 兑现：想构造这个结构就必须显式说明这个数字从哪来，而唯一有资格的来源是迁移代码。
    pub fn base(database_schema_version: u32) -> Self {
        let product_version = env!("CARGO_PKG_VERSION").to_string();
        let build_id = build_id_of(&product_version, &target_triple(), git_commit());
        Self {
            desktop_version: None,
            cli_version: None,
            skill_version: None,
            native_component_version: None,
            external_tool_compat: None,
            core_version: product_version.clone(),
            data_schema_version: data_schema_major(),
            git_commit: git_commit().to_string(),
            build_timestamp: option_env!("JPA_BUILD_TIMESTAMP")
                .unwrap_or("unknown")
                .to_string(),
            target: target_triple(),
            product_version,
            database_schema_version,
            build_id,
        }
    }

    /// §4.3 的九类版本视图：`(标签, 取值)`，未填写的类显式给 `UNSET`。
    ///
    /// 为什么不留空而是写 `UNSET`：`jpa version` 的 DoD 是「输出九版本对象」，
    /// 一类缺席必须**可读地**说明它缺席，而不是让读者从少一行里猜。
    pub fn nine_versions(&self) -> [(&'static str, String); 9] {
        let unset = || "UNSET".to_string();
        [
            (NINE_VERSION_LABELS[0], self.product_version.clone()),
            (
                NINE_VERSION_LABELS[1],
                self.desktop_version.clone().unwrap_or_else(unset),
            ),
            (
                NINE_VERSION_LABELS[2],
                self.cli_version.clone().unwrap_or_else(unset),
            ),
            (NINE_VERSION_LABELS[3], self.core_version.clone()),
            // 第五类给**完整串**，不把 `data_schema_version` 再拼在前面：那个 u32 就是本
            // 串的主版本，拼上去会印成 `1.1.0.0`。曾这样写过，而 `contains` 型断言对叠字
            // 恒真（假绿），所以本行下方与用例都改成精确相等。
            (
                NINE_VERSION_LABELS[4],
                jpa_domain::SCHEMA_VERSION.to_string(),
            ),
            (
                NINE_VERSION_LABELS[5],
                self.database_schema_version.to_string(),
            ),
            (
                NINE_VERSION_LABELS[6],
                self.skill_version.clone().unwrap_or_else(unset),
            ),
            (
                NINE_VERSION_LABELS[7],
                self.native_component_version.clone().unwrap_or_else(unset),
            ),
            (
                NINE_VERSION_LABELS[8],
                self.external_tool_compat.clone().unwrap_or_else(unset),
            ),
        ]
    }

    /// 纯文本面：每类一行，供 `jpa version`（不带 `--json`）直接打印。
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (label, value) in self.nine_versions() {
            out.push_str(&format!("{label:<22}{value}\n"));
        }
        out.push_str(&format!("{:<22}{}\n", "build-id", self.build_id));
        out.push_str(&format!("{:<22}{}\n", "git-commit", self.git_commit));
        out.push_str(&format!(
            "{:<22}{}\n",
            "build-timestamp", self.build_timestamp
        ));
        out.push_str(&format!("{:<22}{}\n", "target", self.target));
        out
    }
}

/// 可重复构建的稳定制品键：`{产品版本}-{triple}-{git}`。
///
/// §4.4 末句明确「构建时间用于识别制品，不应作为可重复构建的唯一标识」，所以
/// `build_timestamp` **不进**这个串；同源码同工具链必须得到同一个 `build_id`。
pub fn build_id_of(product_version: &str, target: &str, git_commit: &str) -> String {
    format!("{product_version}-{target}-{git_commit}")
}

/// 数据侧 schema 的主版本（§4.4 把该字段定为 `u32`）。
///
/// 这是个**有意的信息损失**：u32 只能承载「不兼容轴」，也就是主版本；完整串
/// （`1.0.0`）由 [`ProductVersionInfo::nine_versions`] 的第五类给出。取不到主版本
/// 时给 0 而不是 panic——版本串来自常量，坏到解析不出时更应该让 `jpa version`
/// 仍可运行以便用户报告问题。
fn data_schema_major() -> u32 {
    jpa_domain::SCHEMA_VERSION
        .split('.')
        .next()
        .and_then(|head| head.trim().parse().ok())
        .unwrap_or(0)
}

/// git 提交短串：由构建环境注入（`scripts/release/*` 会 `export JPA_GIT_COMMIT`）。
fn git_commit() -> &'static str {
    option_env!("JPA_GIT_COMMIT").unwrap_or("unknown")
}

/// 当前编译目标的 rustc triple。
///
/// 优先信构建环境注入（打包跨架构时必须注入，否则 `cfg!` 只能反映编译这一臂——
/// 而 `cfg!` 恰恰是随编译目标变化的，这一点是**对的**：本字段描述「这个二进制是谁」）。
/// 未注入时按 `cfg!` 组合出标准 triple 形状，覆盖 07-010 §5.1 的全部支持臂。
pub fn target_triple() -> String {
    if let Some(injected) = option_env!("JPA_TARGET_TRIPLE") {
        return injected.to_string();
    }
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "unknown-arch"
    };
    let (vendor, os, env) = if cfg!(target_os = "macos") {
        ("apple", "darwin", "")
    } else if cfg!(target_os = "windows") {
        ("pc", "windows", "-msvc")
    } else if cfg!(target_os = "linux") {
        ("unknown", "linux", "-gnu")
    } else {
        ("unknown", "unknown", "")
    };
    format!("{arch}-{vendor}-{os}{env}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **C5 的正面交付**：九类版本一类不缺，且标签顺序就是 §4.3 的列举顺序。
    #[test]
    fn nine_version_objects_are_all_addressable() {
        let info = ProductVersionInfo::base(3);
        let nine = info.nine_versions();
        assert_eq!(nine.len(), NINE_VERSION_LABELS.len(), "§4.3 要求九类");
        for (index, (label, value)) in nine.iter().enumerate() {
            assert_eq!(*label, NINE_VERSION_LABELS[index]);
            // 四类可由本 crate 自证 ⇒ 不许是 UNSET；其余五类在未接入口时必须是**可读的**缺席
            let must_be_present = matches!(index, 0 | 3 | 4 | 5);
            if must_be_present {
                assert_ne!(value, "UNSET", "第 {} 类不该缺席：{label}", index + 1);
            } else {
                assert!(!value.is_empty(), "{label} 的空串会让表格错位");
            }
        }
    }

    /// 数据 schema 的 u32 只承载主版本，完整串必须在九类视图里同时在场。
    #[test]
    fn data_schema_keeps_both_the_incompatible_axis_and_the_full_string() {
        let info = ProductVersionInfo::base(3);
        assert_eq!(
            info.data_schema_version, 1,
            "domain SCHEMA_VERSION = 1.0.0 的主版本"
        );
        let full = info
            .nine_versions()
            .into_iter()
            .find(|(label, _)| *label == "data-schema")
            .map(|(_, value)| value)
            .unwrap_or_default();
        assert_eq!(
            full,
            jpa_domain::SCHEMA_VERSION,
            "九类面第五类必须就是完整串本身"
        );
        // 反向断言：u32 轴不许叠在完整串前面（`1.1.0.0` 这类形状曾真实输出过）。
        assert!(
            !full.starts_with(&format!("{}.", info.data_schema_version + 1))
                && !full.starts_with(&format!(
                    "{}{}",
                    info.data_schema_version, info.data_schema_version
                )),
            "主版本被重复了一次：{full}"
        );
        assert_eq!(
            full.matches('.').count(),
            jpa_domain::SCHEMA_VERSION.matches('.').count(),
            "第五类的段数必须与 domain 常量一致（叠字会多出一段）：{full}"
        );
    }

    /// §4.4 末句：构建时间不得进可重复构建的制品键。
    #[test]
    fn the_build_id_is_stable_across_rebuilds_and_excludes_the_timestamp() {
        let first = build_id_of("2.0.0", "aarch64-apple-darwin", "abc1234");
        let second = build_id_of("2.0.0", "aarch64-apple-darwin", "abc1234");
        assert_eq!(first, second);
        let info = info_now();
        // 制品键只能由「版本 + triple + 提交」这三个**非时间**输入构成：
        // 当构建环境真注入了时间戳时，它还必须不出现在键里（本机未注入时
        // `build_timestamp == "unknown"`，拿它做子串断言会得到假阳）。
        assert_eq!(
            info.build_id,
            build_id_of(&info.product_version, &info.target, &info.git_commit),
            "build_id 必须等于非时间三元组的拼接"
        );
        if info.build_timestamp != "unknown" {
            assert!(
                !info.build_id.contains(&info.build_timestamp),
                "时间戳进了制品键：{}",
                info.build_id
            );
        }
        // 三个轴各自都能改变键：版本升、换臂、换提交都必须产出不同的 build_id
        assert_ne!(
            first,
            build_id_of("2.0.1", "aarch64-apple-darwin", "abc1234")
        );
        assert_ne!(
            first,
            build_id_of("2.0.0", "x86_64-apple-darwin", "abc1234")
        );
        assert_ne!(
            first,
            build_id_of("2.0.0", "aarch64-apple-darwin", "def5678")
        );
    }

    fn info_now() -> ProductVersionInfo {
        ProductVersionInfo::base(3)
    }

    /// triple 形状必须落在 §5.1 的支持面里（`unknown-arch` 一类兜底串只在真不支持时出现）。
    #[test]
    fn the_derived_triple_looks_like_a_rust_target() {
        let triple = target_triple();
        let parts: Vec<&str> = triple.split('-').collect();
        assert!(parts.len() >= 3, "triple 至少三段：{triple}");
        assert_ne!(triple, "unknown-arch-unknown-unknown");
        // 本机臂必须是 §5.1 那六个 triple 之一（本轮实测在 macOS arm64 上）
        let known = [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "aarch64-pc-windows-msvc",
            "x86_64-pc-windows-msvc",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
        ];
        assert!(known.contains(&triple.as_str()), "{triple} 不在支持面里");
    }

    /// `jpa version` 的文本面必须九行都在，且每行都带标签（表格错位是可诊断性问题）。
    #[test]
    fn the_text_surface_prints_all_nine_lines() {
        let info = ProductVersionInfo::base(3);
        let text = info.text();
        for label in NINE_VERSION_LABELS {
            assert!(text.contains(label), "文本面缺 {label}：\n{text}");
        }
        assert_eq!(text.lines().count(), NINE_VERSION_LABELS.len() + 4);
    }

    /// 序列化面：`--json` 走 serde，字段名必须稳定（三入口一致性用例按名字取）。
    #[test]
    fn the_json_field_names_are_stable() {
        let info = ProductVersionInfo::base(3);
        let value: serde_json::Value =
            serde_json::to_value(&info).expect("ProductVersionInfo 必须可序列化");
        for key in [
            "product_version",
            "desktop_version",
            "cli_version",
            "core_version",
            "database_schema_version",
            "data_schema_version",
            "build_id",
            "git_commit",
            "build_timestamp",
            "target",
            "skill_version",
            "native_component_version",
            "external_tool_compat",
        ] {
            assert!(value.get(key).is_some(), "JSON 缺字段 {key}");
        }
        let back: ProductVersionInfo = serde_json::from_value(value).unwrap();
        assert_eq!(back, info);
    }
}
