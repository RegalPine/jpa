//! 环境指纹与工作负载指纹（JPA-04-011 §6 工作负载上下文、WP-P8-001 / WP-P8-002）。
//!
//! ## 本模块只做一件事：确定性规范化投影（P8 入口文档 **C3**）
//!
//! `JPA-04-011 §6` 的「环境指纹」极易被建成第二套环境模型 —— 一旦这里出现
//! `struct EnvFingerprint { os: String, jdk: String, ... }` 并自带一份字段语义，
//! 同一台主机就有了两个真相（R-17 / R-61 同族）。因此本模块的三条硬约束：
//!
//! 1. **不复制任何字段语义**。指纹的每一个分量都是从 [`crate::environment`] 与
//!    [`crate::application`] 的既有结构**投影**出来的，投影是纯函数、不引入新事实。
//! 2. **参与字段清单是显式常量**（[`EnvironmentFingerprint::PARTICIPATING_FIELDS`]），
//!    对应 `JPA-02-002 §11.4`「必须明确参与计算的属性和版本」。清单可变，但改动必须
//!    同步 `RECIPE` 版本号，否则旧指纹会被新算法误判为相同（用例
//!    `the_participating_field_list_is_the_recipe_contract`）。
//! 3. **缺失显式落 `UNKNOWN`**，不得参与哈希、也不得当成「相同」（`§24.10` 第 6 条
//!    「不允许未知值默认转成零」在指纹面的延伸：两个都缺同一字段的环境**不能**因为
//!    缺失而被判为同指纹环境，故本模块把缺失集并入 canonical 串）。
//! 4. **不参与哈希不等于不参与交付**（**C3** 的完整读法）：`JPA-04-011 §6.2` 把
//!    「被测对象标识」（`Application` / `Deployment` / `EnvironmentSnapshot`）归在
//!    运行环境维度**之外**，所以它们不得进哈希（同一环境换应用版本必须仍算同环境，
//!    否则「换版本后变慢」会被读成「换了环境」）；但也不能被丢掉——它们落在
//!    [`EnvironmentFingerprint::ANNOTATION_FIELDS`] 驱动的 `annotations` 里，让报告能说
//!    「这次比的是哪个版本、还是根本没记录版本」。两张表的分列口径见 `JPA-ADR-009` §5.2。
//!
//! 指纹**不是**绝对身份（`JPA-02-002 §11.4`），因此 [`EnvironmentFingerprint`] 只回答
//! 「可比 / 不可比」，不回答「是不是同一台机器」——后者由 `Host.id` / `machine_id` 承担。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::application::{Application, Deployment};
use crate::environment::{
    EnvironmentSnapshot, Host, JdkVersion, RuntimeConfiguration, RuntimeEnvironment,
};

/// 单个指纹分量：已知值 / 明确未知。
///
/// 刻意不用 `Option<String>`：`None` 无法区分「此项不参与本 recipe」与「参与但没采到」，
/// 而后者必须进 canonical 串（模块头第 3 条）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FingerprintSlot {
    /// 已投影到确定值（已规范化：trim、小写化由调用方在投影处完成，见各 `key_value`）。
    Known(String),
    /// 参与字段但未观测到，原因文字进指纹串本身以便复核。
    Unknown(String),
}

impl FingerprintSlot {
    /// 参与 canonical 串的写法（`UNKNOWN:<原因>` 保证缺失也改变哈希）。
    pub fn canonical(&self) -> String {
        match self {
            FingerprintSlot::Known(value) => value.clone(),
            FingerprintSlot::Unknown(reason) => format!("UNKNOWN:{}", reason.trim()),
        }
    }

    /// 是否为缺失分量。
    pub fn is_unknown(&self) -> bool {
        matches!(self, FingerprintSlot::Unknown(_))
    }
}

/// `'static` 词表回收（反序列化侧的唯一出口）。
///
/// 指纹的键必须落在 [`EnvironmentFingerprint::PARTICIPATING_FIELDS`] /
/// [`EnvironmentFingerprint::ANNOTATION_FIELDS`] / [`WorkloadFingerprint::ISOLATION_DIMENSIONS`]
/// 里，而这三份清单本身就是 `&'static str` 常量（模块头第 2 条：清单是契约）。所以从
/// wire 上读回的 `String` 可以安全地映回 `&'static str`；映射不上就是「用陌生清单写来的
/// 指纹」，**报错**而不是静默收下 —— 否则一个字段改名会让旧数据被读成「该字段缺失」。
fn intern<const N: usize>(candidate: &str, vocabulary: [&'static str; N]) -> Option<&'static str> {
    vocabulary.into_iter().find(|known| *known == candidate)
}

/// `BTreeMap<&'static str, _>` 的 serde 适配。
///
/// `&'static str` 的 `Deserialize` 只在 `'de: 'static` 下成立，直接 derive 会让
/// 持有者（`DiagnosticContext`、存储侧的 JSON 列）失去 `DeserializeOwned` ——
/// 表现为「指纹能算出来但存不进库」。这里走 owned 形态再回收。
mod env_slots {
    use std::collections::BTreeMap;

    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

    use super::{intern, EnvironmentFingerprint, FingerprintSlot};

    pub fn serialize<S>(
        slots: &BTreeMap<&'static str, FingerprintSlot>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        slots.serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<&'static str, FingerprintSlot>, D::Error>
    where
        D: Deserializer<'de>,
    {
        BTreeMap::<String, FingerprintSlot>::deserialize(deserializer)?
            .into_iter()
            .map(|(key, slot)| {
                let known = intern(&key, EnvironmentFingerprint::PARTICIPATING_FIELDS)
                    .ok_or_else(|| D::Error::custom(format!("环境指纹参与字段不认识：{key}")))?;
                Ok((known, slot))
            })
            .collect()
    }
}

/// [`WorkloadFingerprint`] 的同形适配（词表是七条隔离条件）。
mod workload_slots {
    use std::collections::BTreeMap;

    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

    use super::{intern, FingerprintSlot, WorkloadFingerprint};

    pub fn serialize<S>(
        slots: &BTreeMap<&'static str, FingerprintSlot>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        slots.serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<&'static str, FingerprintSlot>, D::Error>
    where
        D: Deserializer<'de>,
    {
        BTreeMap::<String, FingerprintSlot>::deserialize(deserializer)?
            .into_iter()
            .map(|(key, slot)| {
                let known = intern(&key, WorkloadFingerprint::ISOLATION_DIMENSIONS)
                    .ok_or_else(|| D::Error::custom(format!("负载指纹隔离条件不认识：{key}")))?;
                Ok((known, slot))
            })
            .collect()
    }
}

/// [`EnvironmentFingerprint::annotations`] 的同形适配（词表是四个不参与哈希的
/// 「被测对象」分量，模块头第 4 条）。
mod annotation_slots {
    use std::collections::BTreeMap;

    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

    use super::{intern, EnvironmentFingerprint, FingerprintSlot};

    pub fn serialize<S>(
        slots: &BTreeMap<&'static str, FingerprintSlot>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        slots.serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<&'static str, FingerprintSlot>, D::Error>
    where
        D: Deserializer<'de>,
    {
        BTreeMap::<String, FingerprintSlot>::deserialize(deserializer)?
            .into_iter()
            .map(|(key, slot)| {
                let known = intern(&key, EnvironmentFingerprint::ANNOTATION_FIELDS)
                    .ok_or_else(|| D::Error::custom(format!("指纹说明位不认识：{key}")))?;
                Ok((known, slot))
            })
            .collect()
    }
}

/// 环境指纹（WP-P8-001；`JPA-04-011 §6.2` 的环境维度）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentFingerprint {
    /// 参与字段的取值表（键取自 [`EnvironmentFingerprint::PARTICIPATING_FIELDS`]）。
    #[serde(with = "env_slots")]
    pub slots: BTreeMap<&'static str, FingerprintSlot>,
    /// 不参与哈希的「被测对象」分量（键取自
    /// [`EnvironmentFingerprint::ANNOTATION_FIELDS`]，模块头第 4 条）。
    ///
    /// 刻意与 `slots` **分表**而不是并进去：并进去会让「参与字段清单就是 `slots` 的
    /// 键集」这条守护（`application` 侧两条用例）失真，也会让 [`Self::unknown_fields`]
    /// 把「没记录应用版本」报成「环境画像缺一项」——两者是完全不同的降级。
    /// `default` 是为旧行兼容：本轮之前写入的行没这个键，报错会让旧库打不开。
    #[serde(default, with = "annotation_slots")]
    pub annotations: BTreeMap<&'static str, FingerprintSlot>,
    /// 规范化后的确定性哈希（FNV-1a 64 位，十六进制小写，16 字符）。
    pub canonical_hash: String,
    /// 计算口径版本（写回 `RuntimeEnvironment::fingerprint_recipe`）。
    ///
    /// 取 `String` 而不是 `&'static str`：读回历史行的旧 recipe（如 `v0`）是
    /// **合法**输入 —— 它正是 [`EnvironmentFingerprint::is_identical`] 用来
    /// 判「不可比」的证据，反序列化阶段就报错会让旧库再也打不开。
    pub recipe: String,
}

impl EnvironmentFingerprint {
    /// 参与计算的字段清单（**唯一出处**；改这里就是改 recipe，必须同时递增 [`Self::RECIPE`]）。
    pub const PARTICIPATING_FIELDS: [&'static str; 12] = [
        "os_family",
        "os_arch",
        "kernel_version",
        "cpu_model",
        "logical_cpu_count",
        "memory_capacity_bytes",
        "timezone",
        "containerized",
        "jdk_distribution",
        "jdk_feature",
        "jvm_implementation",
        "gc_flags_digest",
    ];

    /// recipe 标识（含算法与字段集版本）。
    pub const RECIPE: &'static str = "env-fingerprint/v1+fnv1a64+12fields";

    /// 不参与哈希、但必须随指纹一起交付的「被测对象」分量清单（模块头第 4 条）。
    ///
    /// 与 [`Self::PARTICIPATING_FIELDS`] **不得有交集**（用例
    /// `the_annotation_fields_never_participate_in_the_hash` 钉住）：一旦交集，同一个
    /// 字段会既「影响可比性」又「不影响可比性」，而那正是第二套事实的形状。
    pub const ANNOTATION_FIELDS: [&'static str; 4] = [
        "application_identity",
        "application_version",
        "deployment_environment",
        "environment_snapshot",
    ];

    /// 从既有 domain 结构投影。任何一项传 `None` 表示该结构整体未采集，落 `UNKNOWN`。
    ///
    /// 参数是 `Option` 而不是引用，是为了让「只拿到 Host、还没有 RuntimeEnvironment」
    /// 的中间态也能出指纹（增量采集是常态），同时该态与「全部采到」必然不同哈希。
    pub fn project(
        host: Option<&Host>,
        environment: Option<&RuntimeEnvironment>,
        configuration: Option<&RuntimeConfiguration>,
        deployment: Option<&Deployment>,
        application: Option<&Application>,
        snapshot: Option<&EnvironmentSnapshot>,
    ) -> Self {
        let mut slots = BTreeMap::new();
        fn absent(reason: impl Into<String>) -> FingerprintSlot {
            FingerprintSlot::Unknown(reason.into())
        }

        slots.insert(
            "os_family",
            match host {
                Some(host) => FingerprintSlot::Known(format!("{:?}", host.os_family)),
                None => absent("host not collected"),
            },
        );
        // `os_arch` 优先取 Host，退回 RuntimeEnvironment（两者可能一个来自 `uname`、
        // 一个来自 `os.arch`；POC-17 实测 macOS 上前者是 `aarch64`、后者也是 `aarch64`，
        // 但 x86_64 走 Rosetta 时两者会分叉 —— 分叉本身就是不可比信号，故记录来源）。
        slots.insert(
            "os_arch",
            match host
                .and_then(|h| h.architecture.as_ref())
                .or_else(|| environment.and_then(|e| e.architecture.as_ref()))
            {
                Some(arch) => FingerprintSlot::Known(normalize(arch)),
                None => absent("architecture not observed"),
            },
        );
        slots.insert(
            "kernel_version",
            match host.and_then(|h| h.kernel_version.as_ref()) {
                Some(kernel) => FingerprintSlot::Known(normalize(kernel)),
                None => absent("kernel version not observed"),
            },
        );
        slots.insert(
            "cpu_model",
            match host.and_then(|h| h.cpu_model.as_ref()) {
                Some(model) => FingerprintSlot::Known(normalize(model)),
                None => absent("cpu model not observed"),
            },
        );
        slots.insert(
            "logical_cpu_count",
            match host.and_then(|h| h.logical_cpu_count) {
                Some(count) => FingerprintSlot::Known(count.to_string()),
                // §24.10 第 6 条：未观测**不得**记成 0。
                None => absent("cpu count not observed (never 0)"),
            },
        );
        slots.insert(
            "memory_capacity_bytes",
            match host.and_then(|h| h.memory_capacity_bytes) {
                Some(bytes) => FingerprintSlot::Known(bytes.to_string()),
                None => absent("memory capacity not observed"),
            },
        );
        slots.insert(
            "timezone",
            match environment
                .and_then(|e| e.timezone.as_ref())
                .or_else(|| host.and_then(|h| h.timezone.as_ref()))
            {
                Some(zone) => FingerprintSlot::Known(normalize(zone)),
                None => absent("timezone not observed"),
            },
        );
        // 容器维度只投影「是否容器化」：`Container` 的细节属于可比性说明而不是哈希分量，
        // 因为 cgroup 限额字符串在不同运行时（Docker / containerd / K8s）写法不同，
        // 直接入哈希会让同一环境在不同采集路径下得到不同指纹（假不可比）。
        slots.insert(
            "containerized",
            match environment {
                Some(environment) => FingerprintSlot::Known(
                    if environment.container_id.is_some() {
                        "yes"
                    } else {
                        "no"
                    }
                    .to_string(),
                ),
                None => absent("runtime environment not collected"),
            },
        );
        slots.insert(
            "jdk_distribution",
            match environment.map(|e| &e.java) {
                Some(java) => match java.distribution.as_ref().map(|d| format!("{d:?}")) {
                    Some(distribution) => FingerprintSlot::Known(normalize(&distribution)),
                    None => absent("distribution not resolved"),
                },
                None => absent("runtime environment not collected"),
            },
        );
        slots.insert(
            "jdk_feature",
            match environment.map(|e| &e.java) {
                Some(java) => FingerprintSlot::Known(jdk_feature(java.jdk_version.as_ref())),
                None => absent("runtime environment not collected"),
            },
        );
        slots.insert(
            "jvm_implementation",
            match environment.map(|e| &e.java) {
                Some(java) => match java.implementation.as_ref().map(|i| format!("{i:?}")) {
                    Some(implementation) => FingerprintSlot::Known(normalize(&implementation)),
                    None => absent("implementation not resolved"),
                },
                None => absent("runtime environment not collected"),
            },
        );
        // GC 相关 flag 摘要：只取键名排序后的摘要，不取值（值可能因脱敏为 `None`，
        // 且 `RuntimeConfiguration::has_redacted_items` 意味着「缺值 ≠ 缺 flag」）。
        slots.insert(
            "gc_flags_digest",
            match configuration {
                Some(configuration) => {
                    let mut keys: Vec<&str> = configuration
                        .items
                        .iter()
                        .filter(|item| {
                            item.key.starts_with("-XX:+Use")
                                || item.key == "-Xmx"
                                || item.key == "-Xms"
                        })
                        .map(|item| item.key.as_str())
                        .collect();
                    keys.sort_unstable();
                    keys.dedup();
                    if keys.is_empty() {
                        absent(format!(
                            "gc flags absent (completeness={:?})",
                            configuration.completeness
                        ))
                    } else {
                        FingerprintSlot::Known(keys.join(","))
                    }
                }
                None => absent("runtime configuration not collected"),
            },
        );
        // **C3** / 模块头第 4 条：被测对象侧的三个来源不进 12 字段哈希（§6.2 把它们
        // 归为「被测对象标识」而不是运行环境 —— 混进去会让「同一环境换版本」被算成
        // 环境不可比，一个假阴性），但**必须显式投影**：丢了它们，一份「没查应用」
        // 的指纹与一份「查了但应用未记录」的指纹就完全看不出区别。
        let annotations = BTreeMap::from([
            (
                "application_identity",
                match application {
                    // `code` 是稳定短标识（§5.1），优先于可改名的展示名。
                    Some(application) => match application.code.as_deref().map(normalize) {
                        Some(code) if !code.is_empty() => FingerprintSlot::Known(code),
                        _ => FingerprintSlot::Known(normalize(&application.name)),
                    },
                    None => absent("application not resolved"),
                },
            ),
            (
                "application_version",
                match deployment {
                    Some(deployment) => match deployment
                        .application_version
                        .as_ref()
                        .map(|version| normalize(version))
                    {
                        Some(version) if !version.is_empty() => FingerprintSlot::Known(version),
                        // §5.4：应用版本与 JDK/JVM 版本各自独立，缺就是缺。
                        _ => absent("deployment records no application_version"),
                    },
                    None => absent("deployment not resolved"),
                },
            ),
            (
                "deployment_environment",
                match deployment.map(|deployment| normalize(&deployment.environment_name)) {
                    Some(name) if !name.is_empty() => FingerprintSlot::Known(name),
                    Some(_) => absent("deployment environment name is empty"),
                    None => absent("deployment not resolved"),
                },
            ),
            (
                "environment_snapshot",
                match snapshot {
                    Some(snapshot) => match snapshot.captured_at.unix_millis() {
                        Some(millis) => FingerprintSlot::Known(format!(
                            "captured_at={millis};completeness={:?}",
                            snapshot.completeness
                        )),
                        // 边界时刻无法归档时不用 0 顶替（`report::diagnosis::BaselineRow::window`
                        // 同一纪律：1970 会被读成一个真时刻）。
                        None => absent("snapshot captured_at is not archivable"),
                    },
                    None => absent("environment snapshot not collected"),
                },
            ),
        ]);

        let canonical = Self::canonical_string(&slots);
        EnvironmentFingerprint {
            slots,
            canonical_hash: canonical_hash(&canonical),
            recipe: Self::RECIPE.to_string(),
            annotations,
        }
    }

    /// 把「字段名=值」按声明序拼成 canonical 串（顺序取 `BTreeMap` 的键序 ⇒ 与插入序无关）。
    fn canonical_string(slots: &BTreeMap<&'static str, FingerprintSlot>) -> String {
        Self::PARTICIPATING_FIELDS
            .iter()
            .map(|field| {
                let value = slots
                    .get(field)
                    .map(FingerprintSlot::canonical)
                    .unwrap_or_else(|| "MISSING-FIELD".to_string());
                format!("{field}={value};")
            })
            .collect::<String>()
    }

    /// 某个说明位的值（`None` = 该位不在 [`Self::ANNOTATION_FIELDS`] 里）。
    ///
    /// 与「有键但 `UNKNOWN`」严格分列：后者是「查了，没记录」，前者是「问了一个
    /// 本 recipe 不回答的问题」——把两者合并会让报告把拼错的维度名当成缺失。
    pub fn annotation(&self, key: &'static str) -> Option<&FingerprintSlot> {
        self.annotations.get(key)
    }

    /// 未记录的说明位清单（进报告的「被测对象版本未记录」段，**R-82** 的限定条件来源）。
    ///
    /// 与 [`Self::unknown_fields`] 分列是必要的：「没记录应用版本」与「环境画像缺
    /// 一项」是两个不同的降级，合并会让读者以为环境不可比。
    pub fn unknown_annotations(&self) -> Vec<&'static str> {
        Self::ANNOTATION_FIELDS
            .iter()
            .filter(|key| {
                self.annotations
                    .get(*key)
                    .is_none_or(FingerprintSlot::is_unknown)
            })
            .copied()
            .collect()
    }

    /// 两个环境是否可比（§6.2 的判定口径：参与字段全等；任一 `UNKNOWN` 都不算全等）。
    ///
    /// 返回差异字段清单而不是布尔值：报告必须能说「差在 `kernel_version`」，
    /// 只给 `false` 会让调用方去猜（R-81 的可复现性说明）。
    pub fn diff_against(&self, other: &EnvironmentFingerprint) -> Vec<&'static str> {
        Self::PARTICIPATING_FIELDS
            .iter()
            .filter(|field| {
                let left = self.slots.get(*field).map(FingerprintSlot::canonical);
                let right = other.slots.get(*field).map(FingerprintSlot::canonical);
                left != right
            })
            .copied()
            .collect()
    }

    /// 是否完全可比（哈希相同是必要非充分：还要求两侧都没有 `UNKNOWN` 分量）。
    pub fn is_identical(&self, other: &EnvironmentFingerprint) -> bool {
        self.canonical_hash == other.canonical_hash
            && self.recipe == other.recipe
            && !self.slots.values().any(FingerprintSlot::is_unknown)
    }

    /// 缺失分量清单（进报告的「环境画像不完整」段，R-82 的限定条件来源）。
    pub fn unknown_fields(&self) -> Vec<&'static str> {
        self.slots
            .iter()
            .filter(|(_, slot)| slot.is_unknown())
            .map(|(field, _)| *field)
            .collect()
    }
}

/// `JdkVersion` 的规范化投影：优先 feature，全空时落 `UNKNOWN`（不得记成版本 0）。
fn jdk_feature(version: Option<&JdkVersion>) -> String {
    match version {
        None => "UNKNOWN:jdk version not observed".to_string(),
        Some(version) if !version.is_known() => "UNKNOWN:no jdk version component".to_string(),
        Some(version) => match version.feature {
            Some(feature) => feature.to_string(),
            None => normalize(version.raw.as_deref().unwrap_or_default()),
        },
    }
}

/// 负载分类（JPA-04-011 §6.3 六类，**逐字**）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkloadClass {
    /// 低负载。
    LowLoad,
    /// 正常负载。
    NormalLoad,
    /// 高负载。
    HighLoad,
    /// 尖峰负载（§12.2 的 Spike 面）。
    SpikeLoad,
    /// 空闲。
    Idle,
    /// 未知（默认值；**不得**当成 `LowLoad` 参与 §6.4 的负载感知判定）。
    #[default]
    #[serde(other)]
    Unknown,
}

impl WorkloadClass {
    /// §6.3 全集。
    pub const ALL: [WorkloadClass; 6] = [
        WorkloadClass::LowLoad,
        WorkloadClass::NormalLoad,
        WorkloadClass::HighLoad,
        WorkloadClass::SpikeLoad,
        WorkloadClass::Idle,
        WorkloadClass::Unknown,
    ];

    /// 落库/CLI 字面值（与 §6.3 大写形式一致）。
    pub const fn label(self) -> &'static str {
        match self {
            WorkloadClass::LowLoad => "LOW_LOAD",
            WorkloadClass::NormalLoad => "NORMAL_LOAD",
            WorkloadClass::HighLoad => "HIGH_LOAD",
            WorkloadClass::SpikeLoad => "SPIKE_LOAD",
            WorkloadClass::Idle => "IDLE",
            WorkloadClass::Unknown => "UNKNOWN",
        }
    }

    /// 是否足以支撑 §6.4 的负载感知检测。
    ///
    /// `UNKNOWN` 返回 `false`：把「不知道负载」当成「低负载」会把正常的 90% CPU
    /// 判成异常（§6.4 例举的第二种误读），这是 R-75 误报的一条直接路径。
    pub const fn is_actionable(self) -> bool {
        !matches!(self, WorkloadClass::Unknown)
    }
}

/// 工作负载指纹（WP-P8-002；`JPA-04-011 §6.5` 上下文隔离条件的可检形式）。
///
/// 与 [`EnvironmentFingerprint`] 的关键区别：环境指纹回答「跑在什么机器上」，
/// 负载指纹回答「当时在干什么」。两者都必须能被差分成字段清单，因为报告里
/// 「不可比」必须带原因（R-81/R-82）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadFingerprint {
    /// 七个隔离条件的取值表（键取 [`WorkloadFingerprint::ISOLATION_DIMENSIONS`]）。
    #[serde(with = "workload_slots")]
    pub slots: BTreeMap<&'static str, FingerprintSlot>,
    /// 当前归档的负载分类（§6.3）。
    pub class: WorkloadClass,
    /// 确定性哈希。
    pub canonical_hash: String,
    /// 计算口径版本（同 [`EnvironmentFingerprint::recipe`] 的取舍理由）。
    pub recipe: String,
}

impl WorkloadFingerprint {
    /// §6.5 的七条「不应共用同一基线」条件（逐条对应，**不多不少**）。
    pub const ISOLATION_DIMENSIONS: [&'static str; 7] = [
        "jvm_version",
        "application_version",
        "container_cpu_quota",
        "instance_spec",
        "request_type",
        "business_period",
        "workload_phase",
    ];

    /// recipe 标识。
    pub const RECIPE: &'static str = "workload-fingerprint/v1+fnv1a64+7dimensions";

    /// 由调用方逐维给值构造（刻意不提供「从结构体自己推导」的重载：负载维度分布在
    /// `metric` / `trace` / `application` 三处，任何自动推导都会造出第二套归属关系）。
    pub fn new(values: &[(&'static str, FingerprintSlot)]) -> Self {
        let mut slots = BTreeMap::new();
        for (dimension, slot) in values {
            // 未知维度直接丢弃而不是静默收下：拼错的键会让该维度在 canonical 串里
            // 变成 `MISSING-FIELD`，从而「看起来可比」的两侧被误判为不可比。
            if Self::ISOLATION_DIMENSIONS.contains(dimension) {
                slots.insert(*dimension, slot.clone());
            }
        }
        let canonical = Self::ISOLATION_DIMENSIONS
            .iter()
            .map(|dimension| {
                format!(
                    "{dimension}={};",
                    slots
                        .get(dimension)
                        .map(FingerprintSlot::canonical)
                        .unwrap_or_else(|| "NOT-SUPPLIED".to_string())
                )
            })
            .collect::<String>();
        WorkloadFingerprint {
            slots,
            class: WorkloadClass::Unknown,
            canonical_hash: canonical_hash(&canonical),
            recipe: Self::RECIPE.to_string(),
        }
    }

    /// 与另一负载画像的差异维度（§6.5 的判定结果；空清单 ⇒ 允许共用基线）。
    pub fn baseline_isolation_conflicts(&self, other: &WorkloadFingerprint) -> Vec<&'static str> {
        Self::ISOLATION_DIMENSIONS
            .iter()
            .filter(|dimension| {
                self.slots.get(*dimension).map(FingerprintSlot::canonical)
                    != other.slots.get(*dimension).map(FingerprintSlot::canonical)
            })
            .copied()
            .collect()
    }

    /// 是否可共用同一基线（§6.5）。任一维度缺失也算冲突（「不知道」不等于「相同」）。
    pub fn may_share_baseline(&self, other: &WorkloadFingerprint) -> bool {
        self.recipe == other.recipe && self.baseline_isolation_conflicts(other).is_empty()
    }
}

/// 规范化：trim + 小写 + 连续空白折叠为单空格。
///
/// 对外公开的理由：[`FingerprintSlot::Known`] 的契约是「值已由投影处规范化」，
/// 而投影不止发生在 `project`（编排层也要按调用方交出的观测投影指纹）。
/// 不开这个口子，下游只能再写一份 trim/小写，两套口径不一致会让 canonical
/// hash 对不上，于是「同一环境」被读成两个基线（§7.7 污染隔离的反面）。
pub fn normalize(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;
    for ch in value.trim().chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// FNV-1a 64 位哈希（与 `poc/poc-17-diagnosis` 的真值表 checksum 同算法，
/// 便于两侧口径互校；不引新依赖，**O4**）。
fn canonical_hash(text: &str) -> String {
    let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        digest ^= *byte as u64;
        digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{digest:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::{OsFamily, SnapshotType};
    use crate::ids::{ApplicationId, DeploymentId, EnvironmentSnapshotId, HostId};
    use crate::kernel::Timestamp;

    #[test]
    fn the_participating_field_list_is_the_recipe_contract() {
        // C3 的可检面：清单长度必须与 recipe 自述一致，且逐项唯一。
        let fields = EnvironmentFingerprint::PARTICIPATING_FIELDS;
        assert_eq!(fields.len(), 12);
        assert!(
            EnvironmentFingerprint::RECIPE.contains(&format!("{}fields", fields.len())),
            "recipe 里的字段数与实际清单脱钩"
        );
        let mut sorted: Vec<&str> = fields.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), fields.len(), "参与字段清单出现重复项");
    }

    #[test]
    fn projection_is_deterministic_and_order_independent() {
        let first = canonical_hash("b=2;a=1;");
        let second = canonical_hash("b=2;a=1;");
        assert_eq!(first, second);
        assert_eq!(first.len(), 16);
        // 顺序敏感是刻意的：canonical 串由清单顺序生成，而不是由 map 插入顺序生成。
        assert_ne!(first, canonical_hash("a=1;b=2;"));
    }

    #[test]
    fn a_missing_field_never_hashes_like_a_known_one() {
        // 反证面：若缺失被当成空串，「没采到 kernel」与「kernel 就是空」会同指纹。
        let mut slots = BTreeMap::new();
        slots.insert(
            "kernel_version",
            FingerprintSlot::Unknown("not observed".into()),
        );
        let with_unknown = EnvironmentFingerprint::canonical_string(&slots);
        slots.insert("kernel_version", FingerprintSlot::Known(String::new()));
        let with_empty = EnvironmentFingerprint::canonical_string(&slots);
        assert_ne!(
            canonical_hash(&with_unknown),
            canonical_hash(&with_empty),
            "UNKNOWN 与空值折叠成同一指纹，缺失被抹平了"
        );
    }

    #[test]
    fn the_workload_class_lexicon_is_the_six_section_63_labels() {
        let labels: Vec<&str> = WorkloadClass::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(
            labels,
            vec![
                "LOW_LOAD",
                "NORMAL_LOAD",
                "HIGH_LOAD",
                "SPIKE_LOAD",
                "IDLE",
                "UNKNOWN"
            ]
        );
        // §6.4 反证面：UNKNOWN 不得参与负载感知判定（当成低负载就会误报）。
        assert!(!WorkloadClass::Unknown.is_actionable());
        assert!(WorkloadClass::LowLoad.is_actionable());
        assert_eq!(WorkloadClass::default(), WorkloadClass::Unknown);
    }

    #[test]
    fn unknown_workload_dimension_is_never_treated_as_equal() {
        // §6.5：七个隔离条件逐个都要真相等才能共用基线；一侧缺 `request_type`
        // 而另一侧给了值 ⇒ 必须报冲突（缺 ≠ 同）。
        let left = WorkloadFingerprint::new(&[
            ("request_type", FingerprintSlot::Known("read".into())),
            ("jvm_version", FingerprintSlot::Known("21".into())),
        ]);
        let right = WorkloadFingerprint::new(&[(
            "request_type",
            FingerprintSlot::Unknown("not supplied".into()),
        )]);
        let conflicts = left.baseline_isolation_conflicts(&right);
        assert!(conflicts.contains(&"request_type"));
        assert!(conflicts.contains(&"jvm_version"));
        assert!(!left.may_share_baseline(&right));

        let twin = WorkloadFingerprint::new(&[
            ("request_type", FingerprintSlot::Known("read".into())),
            ("jvm_version", FingerprintSlot::Known("21".into())),
        ]);
        assert!(left.may_share_baseline(&twin));
    }

    #[test]
    fn a_misspelled_dimension_cannot_silently_enter_the_hash() {
        // 拼错的键必须被丢弃（否则它不参与 canonical 串，两侧都拼错会「看起来可比」）。
        let bogus =
            WorkloadFingerprint::new(&[("request_typee", FingerprintSlot::Known("x".into()))]);
        let empty = WorkloadFingerprint::new(&[]);
        assert_eq!(bogus.slots.len(), 0, "未知维度被收进了 slots");
        assert_eq!(bogus.canonical_hash, empty.canonical_hash);
        assert_eq!(
            WorkloadFingerprint::ISOLATION_DIMENSIONS.len(),
            7,
            "§6.5 只有七条隔离条件"
        );
    }

    #[test]
    fn normalization_collapses_case_and_whitespace_but_not_content() {
        assert_eq!(normalize("  AArch64 "), "aarch64");
        assert_eq!(normalize("Intel(R)  CPU"), "intel(r) cpu");
        assert_ne!(normalize("a b"), normalize("ab"));
    }

    #[test]
    fn an_empty_jdk_version_is_unknown_and_not_zero() {
        // §24.10 第 6 条在指纹面的延伸：全空 JdkVersion 不得投影成 "0"。
        let text = jdk_feature(None);
        assert!(text.starts_with("UNKNOWN"));
        let blank = JdkVersion::default();
        assert!(jdk_feature(Some(&blank)).starts_with("UNKNOWN"));
        let feature_only = JdkVersion {
            feature: Some(21),
            ..JdkVersion::default()
        };
        assert_eq!(jdk_feature(Some(&feature_only)), "21");
    }

    #[test]
    fn diff_reports_which_field_diverges_instead_of_a_bare_boolean() {
        let mut left = BTreeMap::new();
        let mut right = BTreeMap::new();
        for field in EnvironmentFingerprint::PARTICIPATING_FIELDS {
            left.insert(field, FingerprintSlot::Known("same".into()));
            right.insert(field, FingerprintSlot::Known("same".into()));
        }
        right.insert("kernel_version", FingerprintSlot::Known("other".into()));
        let fingerprint = |slots: BTreeMap<&'static str, FingerprintSlot>| EnvironmentFingerprint {
            canonical_hash: EnvironmentFingerprint::canonical_string(&slots)
                .len()
                .to_string(),
            recipe: EnvironmentFingerprint::RECIPE.to_string(),
            slots,
            annotations: BTreeMap::new(),
        };
        let a = fingerprint(left.clone());
        let b = fingerprint(right);
        assert_eq!(a.diff_against(&b), vec!["kernel_version"]);
        // 哈希相同但 recipe 不同 ⇒ 不得判为同一环境（算法换版必须让旧指纹失效）。
        let mut stale = a.clone();
        stale.recipe = "env-fingerprint/v0".to_string();
        assert!(!stale.is_identical(&a));
    }

    #[test]
    fn fingerprints_round_trip_through_owned_serde() {
        // `&'static str` 键 + derive 会让结构只拿到 `Deserialize<'static>`，
        // 于是「能算出来但存不进库」（Stage 3 的 JSON 列靠 `DeserializeOwned`）。
        // 这两个断言就是那条隐形依赖的显式替身。
        fn assert_deserialize_owned<T: serde::de::DeserializeOwned>() {}
        assert_deserialize_owned::<EnvironmentFingerprint>();
        assert_deserialize_owned::<WorkloadFingerprint>();

        let mut slots = BTreeMap::new();
        for field in EnvironmentFingerprint::PARTICIPATING_FIELDS {
            slots.insert(field, FingerprintSlot::Known(field.to_string()));
        }
        let fingerprint = EnvironmentFingerprint {
            canonical_hash: "0123456789abcdef".into(),
            recipe: EnvironmentFingerprint::RECIPE.to_string(),
            slots,
            annotations: BTreeMap::from([(
                "application_version",
                FingerprintSlot::Known("1.4.2".into()),
            )]),
        };
        let json = serde_json::to_string(&fingerprint).expect("指纹必须可序列化");
        let back: EnvironmentFingerprint = serde_json::from_str(&json).expect("必须可反序列化");
        assert_eq!(back, fingerprint, "往返不得丢字段");

        // 陌生键必须报错而不是静默当成缺失。
        let hostile = json.replace("\"kernel_version\"", "\"kernel_version_renamed\"");
        assert!(
            serde_json::from_str::<EnvironmentFingerprint>(&hostile).is_err(),
            "参与字段清单是契约，改名不得被读成缺失"
        );

        // 说明位走同一纪律：`application_version` 改名后读回来必须报错，而不是
        // 被当成「没记录版本」（那会把一份有版本的历史误降为无版本）。
        let hostile_annotation = json.replace("\"application_version\"", "\"app_ver\"");
        assert!(
            serde_json::from_str::<EnvironmentFingerprint>(&hostile_annotation).is_err(),
            "说明位清单同样是契约"
        );
    }

    #[test]
    fn the_annotation_fields_never_participate_in_the_hash() {
        // 模块头第 4 条的可检面：两张表不得有交集，且「只换应用版本」必须仍同指纹。
        for annotated in EnvironmentFingerprint::ANNOTATION_FIELDS {
            assert!(
                !EnvironmentFingerprint::PARTICIPATING_FIELDS.contains(&annotated),
                "{annotated} 同时出现在两张表里：它既影响又不影响可比性"
            );
        }
        let host = Host::new(HostId::new(), OsFamily::MacOS);
        let with_version = EnvironmentFingerprint::project(
            Some(&host),
            None,
            None,
            Some(&deployment(Some("1.4.2"))),
            None,
            None,
        );
        let with_another = EnvironmentFingerprint::project(
            Some(&host),
            None,
            None,
            Some(&deployment(Some("1.5.0"))),
            None,
            None,
        );
        assert_eq!(
            with_version.canonical_hash, with_another.canonical_hash,
            "同一环境换应用版本被算成环境不可比（§6.2 假阴性）"
        );
        assert!(with_version.diff_against(&with_another).is_empty());
        // 上面两个断言不够：本用例的 `Host::new` 只给了 `os_family`，其余参与字段全是
        // `UNKNOWN`，而 `is_identical` 的定义还要求「无 UNKNOWN 分量」——直接断言它只会
        // 得到一个与版本无关的假失败。故先把参与字段补齐，再判「同环境不同版本仍完全可比」。
        let fully_known = |base: &EnvironmentFingerprint| {
            let mut filled = base.clone();
            for slot in filled.slots.values_mut() {
                *slot = FingerprintSlot::Known("observed".to_string());
            }
            assert!(filled.unknown_fields().is_empty());
            filled
        };
        assert!(
            fully_known(&with_version).is_identical(&fully_known(&with_another)),
            "应用版本进了完全可比判定：同一环境换版本会被读成换了环境（§6.2）"
        );
        assert_ne!(
            with_version.annotation("application_version"),
            with_another.annotation("application_version"),
            "版本换了而说明位没反映：那这份指纹就说不清比的是什么"
        );
    }

    #[test]
    fn the_object_under_test_is_projected_and_not_dropped() {
        // **C3** 逐字要求 `Application` / `Deployment` / `EnvironmentSnapshot` 是
        // 投影输入。丢弃入参是最坏的失败形状：它不报错，只是让两份不同的事实
        // 算出同一个结果，而报告看起来完全正常。
        let host = Host::new(HostId::new(), OsFamily::Linux);
        let application = Application::manual(
            ApplicationId::new(),
            "Order Service",
            Timestamp::from_unix_millis(1_700_000_000_000),
        );
        let mut pre_prod = Deployment::new(DeploymentId::new(), application.id, "PRE_PROD");
        pre_prod.application_version = Some(" 1.4.2 ".to_string());
        let snapshot = EnvironmentSnapshot::new(
            EnvironmentSnapshotId::new(),
            crate::kernel::JvmInstanceId::new(),
            Timestamp::from_unix_millis(1_700_000_001_000),
            SnapshotType::Diagnostic,
        );
        let full = EnvironmentFingerprint::project(
            Some(&host),
            None,
            None,
            Some(&pre_prod),
            Some(&application),
            Some(&snapshot),
        );
        assert!(
            full.unknown_annotations().is_empty(),
            "三个来源都给了，却仍有说明位未被投影：{:?}",
            full.unknown_annotations()
        );
        // 版本走 `normalize`：首尾空格不得让同一版本算出两个文字。
        assert_eq!(
            full.annotation("application_version"),
            Some(&FingerprintSlot::Known("1.4.2".to_string()))
        );
        assert_eq!(
            full.annotation("application_identity"),
            Some(&FingerprintSlot::Known("order service".to_string()))
        );

        let bare = EnvironmentFingerprint::project(None, None, None, None, None, None);
        assert_eq!(
            bare.unknown_annotations().len(),
            EnvironmentFingerprint::ANNOTATION_FIELDS.len(),
            "什么都没给时必须逐位显式记 UNKNOWN，而不是省略（**C3**）"
        );
        // 分列纪律：「没记录应用版本」不得被 `unknown_fields()` 报成环境缺项。
        let missing_env: Vec<&str> = bare.unknown_fields();
        assert!(
            !missing_env
                .iter()
                .any(|field| EnvironmentFingerprint::ANNOTATION_FIELDS.contains(field)),
            "被测对象侧的缺失污染了环境缺项清单：{:?}",
            missing_env
        );
    }

    /// 一条可投影的部署（`application_version` 是唯一的可变项）。
    fn deployment(version: Option<&str>) -> Deployment {
        let mut item = Deployment::new(DeploymentId::new(), ApplicationId::new(), "PROD");
        item.application_version = version.map(str::to_string);
        item
    }
}
