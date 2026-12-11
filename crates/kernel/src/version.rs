//! 版本信息（JPA-09-003 §8.4：Schema / Producer / Parser / Dataset / Engine 五类版本）。
//!
//! 规范未强制五类版本都可解析为语义化版本（例如 JFR 的 `1.2`、GC Log 的
//! `-Xlog:gc*` 描述符、JVM 的 `21.0.2+13`），因此内部同时保留 `raw` 原文与可选的
//! 语义化三元组，比较与展示均不丢失原始信息。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 版本类别（JPA-09-003 §8.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VersionComponent {
    /// 数据模型/文件格式版本
    Schema,
    /// 产出该数据的组件版本（JVM、JFR 录制端、 profiler）
    Producer,
    /// 解析器版本
    Parser,
    /// 数据集版本（一次分析会话内所有输入的聚合版本标识）
    Dataset,
    /// 引擎版本（分析/存储/查询引擎）
    Engine,
}

impl VersionComponent {
    /// 类别标签，用于 CLI `--json` 与审计输出。
    pub const fn label(self) -> &'static str {
        match self {
            VersionComponent::Schema => "schema",
            VersionComponent::Producer => "producer",
            VersionComponent::Parser => "parser",
            VersionComponent::Dataset => "dataset",
            VersionComponent::Engine => "engine",
        }
    }
}

impl fmt::Display for VersionComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 一条版本记录。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VersionInfo {
    /// 版本类别
    component: VersionComponent,
    /// 原始版本字符串，保留来源写法
    raw: String,
    /// 解析出的主版本号；非数值版本为 `None`
    major: Option<u32>,
    /// 解析出的次版本号
    minor: Option<u32>,
    /// 解析出的补丁号
    patch: Option<u32>,
    /// 构建/预发布标识（`+13`、`-ea` 等）
    build: Option<String>,
}

impl VersionInfo {
    /// 以原文构造一条未解析的版本记录。
    pub fn new(component: VersionComponent, raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let (numbers, build) = split_build(&raw);
        let all_numeric = !numbers.is_empty()
            && numbers
                .split('.')
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        let parsed: Vec<u32> = if all_numeric {
            numbers
                .split('.')
                .filter_map(|p| p.parse::<u32>().ok())
                .take(3)
                .collect()
        } else {
            Vec::new()
        };
        Self {
            component,
            major: parsed.first().copied(),
            minor: parsed.get(1).copied(),
            patch: parsed.get(2).copied(),
            build,
            raw,
        }
    }

    /// 表示「未采集到版本」的显式占位，区别于解析失败。
    pub fn unknown(component: VersionComponent) -> Self {
        Self::new(component, "UNKNOWN")
    }

    /// 显式表示「不适用」（例如该来源没有引擎版本）。
    pub fn not_applicable(component: VersionComponent) -> Self {
        Self::new(component, "N/A")
    }

    /// 版本类别。
    pub const fn component(&self) -> VersionComponent {
        self.component
    }

    /// 原始版本字符串。
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// 主版本号。
    pub const fn major(&self) -> Option<u32> {
        self.major
    }

    /// 次版本号。
    pub const fn minor(&self) -> Option<u32> {
        self.minor
    }

    /// 补丁号。
    pub const fn patch(&self) -> Option<u32> {
        self.patch
    }

    /// 构建标识。
    pub fn build(&self) -> Option<&str> {
        self.build.as_deref()
    }

    /// 是否成功解析出至少主版本号。
    pub fn is_parsed(&self) -> bool {
        self.major.is_some()
    }

    /// 是否为显式未知占位。
    pub fn is_unknown(&self) -> bool {
        self.raw.eq_ignore_ascii_case("UNKNOWN")
    }

    /// 是否为显式「不适用」。
    pub fn is_not_applicable(&self) -> bool {
        self.raw.eq_ignore_ascii_case("N/A")
    }

    /// 与另一版本是否同属一个主版本，用于支持矩阵判定。
    pub fn same_major(&self, other: &VersionInfo) -> bool {
        match (self.major, other.major) {
            (Some(a), Some(b)) => a == b,
            _ => self.raw == other.raw,
        }
    }

    /// 三元组比较；未解析部分按 0 处理。返回 `None` 表示双方都不可排序。
    pub fn compare_versions(&self, other: &VersionInfo) -> Option<core::cmp::Ordering> {
        if !self.is_parsed() && !other.is_parsed() {
            return None;
        }
        let key = |v: &VersionInfo| {
            (
                v.major.unwrap_or(0),
                v.minor.unwrap_or(0),
                v.patch.unwrap_or(0),
            )
        };
        Some(key(self).cmp(&key(other)))
    }
}

/// 拆出 `+build` / `-pre` 后缀。
fn split_build(raw: &str) -> (&str, Option<String>) {
    // 版本号本体不能含 '+' '-' '_'，例如 `21.0.2+13`、`1.8.0_202-b01`
    // JDK 8 的 `_202` 是 update 号，不是补丁号，归入 build 位保留原文
    if let Some(idx) = raw.find(['+', '-', '_']) {
        let (head, tail) = raw.split_at(idx);
        (head, Some(tail[1..].to_string()))
    } else {
        (raw, None)
    }
}

impl fmt::Display for VersionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}={}", self.component.label(), self.raw)
    }
}

/// 序列化形态：`{ "component": "ENGINE", "raw": "0.2.0", "major": 0, ... }`。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionRepr<'a> {
    component: VersionComponent,
    raw: &'a str,
    major: Option<u32>,
    minor: Option<u32>,
    patch: Option<u32>,
    build: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionOwned {
    component: VersionComponent,
    raw: String,
    #[serde(default)]
    major: Option<u32>,
    #[serde(default)]
    minor: Option<u32>,
    #[serde(default)]
    patch: Option<u32>,
    #[serde(default)]
    build: Option<String>,
}

impl Serialize for VersionInfo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        VersionRepr {
            component: self.component,
            raw: &self.raw,
            major: self.major,
            minor: self.minor,
            patch: self.patch,
            build: self.build.as_deref(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for VersionInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let owned = VersionOwned::deserialize(deserializer)?;
        Ok(Self {
            component: owned.component,
            raw: owned.raw,
            major: owned.major,
            minor: owned.minor,
            patch: owned.patch,
            build: owned.build,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_semver_like_strings() {
        let v = VersionInfo::new(VersionComponent::Engine, "0.2.0");
        assert_eq!(
            (v.major(), v.minor(), v.patch()),
            (Some(0), Some(2), Some(0))
        );
        assert!(v.is_parsed());
        assert_eq!(v.build(), None);

        let jvm = VersionInfo::new(VersionComponent::Producer, "21.0.2+13");
        assert_eq!(jvm.major(), Some(21));
        assert_eq!(jvm.minor(), Some(0));
        assert_eq!(jvm.patch(), Some(2));
        assert_eq!(jvm.build().unwrap(), "13");

        let legacy = VersionInfo::new(VersionComponent::Producer, "1.8.0_202");
        assert_eq!(legacy.major(), Some(1));
        assert_eq!(legacy.minor(), Some(8));
        assert_eq!(
            legacy.patch(),
            Some(0),
            "补丁号取自原文的第三个数字，不臆造"
        );
        assert_eq!(legacy.build(), Some("202"), "JDK 8 update 号归入 build 位");
    }

    #[test]
    fn non_numeric_versions_stay_unparsed_but_keep_raw() {
        let v = VersionInfo::new(VersionComponent::Schema, "jfr-2.0-experimental");
        assert!(!v.is_parsed());
        assert_eq!(v.raw(), "jfr-2.0-experimental");
        assert_eq!(
            VersionInfo::new(VersionComponent::Dataset, "snapshot-2026-02-11").compare_versions(
                &VersionInfo::new(VersionComponent::Dataset, "snapshot-2026-02-12")
            ),
            None,
            "双方均不可排序时返回 None 而不是伪造顺序"
        );
    }

    #[test]
    fn explicit_unknown_differs_from_parse_failure() {
        let u = VersionInfo::unknown(VersionComponent::Parser);
        assert!(u.is_unknown());
        assert!(!u.is_parsed());
        let bad = VersionInfo::new(VersionComponent::Parser, "???");
        assert!(!bad.is_unknown(), "未采集与无法解析必须可区分");
        assert!(VersionInfo::not_applicable(VersionComponent::Engine).is_not_applicable());
    }

    #[test]
    fn ordering_and_support_matrix_helper() {
        let a = VersionInfo::new(VersionComponent::Engine, "0.2.0");
        let b = VersionInfo::new(VersionComponent::Engine, "0.10.0");
        assert_eq!(a.compare_versions(&b), Some(core::cmp::Ordering::Less));
        assert!(a.same_major(&VersionInfo::new(VersionComponent::Engine, "0.2.7")));
        assert!(
            a.same_major(&b),
            "0.2.0 与 0.10.0 主版本同为 0，same_major 只看主版本号"
        );
        assert!(!a.same_major(&VersionInfo::new(VersionComponent::Engine, "1.0.0")));
        assert_eq!(a.to_string(), "engine=0.2.0");
    }

    #[test]
    fn five_components_are_distinct_and_serde_roundtrips() {
        let all = [
            VersionComponent::Schema,
            VersionComponent::Producer,
            VersionComponent::Parser,
            VersionComponent::Dataset,
            VersionComponent::Engine,
        ];
        assert_eq!(all.len(), 5, "JPA-09-003 §8.4 要求五类版本");
        let v = VersionInfo::new(VersionComponent::Schema, "1.2.0");
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("\"component\":\"SCHEMA\""), "{json}");
        let back: VersionInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);
    }
}
