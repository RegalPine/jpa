//! **M4** 单例类实例数观察：一张**咨询性**列表，不是判定。
//!
//! ## 为什么它不是启发式（这条边界是本模块存在的唯一理由）
//!
//! [`crate::leak`] 的四条启发式（H1~H4）产出 [`crate::leak::LeakCandidate`]，
//! 走的是「retained 占可达堆的份额」这类**堆内归因**判据，阈值一改就是判定改动。
//! 本模块只做一件事：把「这个类名在堆里有几个实例」与一张**外部知识表**对照，
//! 超线就原样列出来，交给人读侧判断。因此：
//!
//! 1. **不进 `LeakCandidate`、不进 `Heuristic`**：本模块的产物与候选集在契约里
//!    是**两个平行字段**（`singleton_observations` / `leak_candidates`），
//!    任何一方都不得引用另一方的数量（P5 Stage 5.3「只出候选不出结论」红线的延伸）。
//! 2. **措辞纪律**：`rationale` 只陈述「这类通常单例」的领域事实，**不得**出现
//!    泄漏 / 缺陷 / 错误 / 异常一类判定词——由 `the_rationale_never_claims_a_defect`
//!    钉住，防止规则表扩充时顺手把「这就是 bug」写进依据。
//! 3. **没命中不等于正常**：表外的类一律沉默，所以报告段标题是「单例类实例数观察」，
//!    并在 [`NOT_SINGLETON_CLASSES`] 里点名那些「数量看着吓人但本表**不该**管」的类。
//!    本轮把它从「只写在模块头」升级成**随报告走的披露**（见 `memory_service` 的
//!    单例口径 caveat）：换项目时这张表覆盖不覆盖，读者必须能看见。
//! 4. **调用方可以补表，不能补文案**：`--extra-singleton-rule` 与配置文件的
//!    `analysis.singleton_rules` 只能给出「类名 + 上限」，依据一律用本模块的固定
//!    文案（内置条目用表里那句，用户追加条目用 [`USER_RULE_RATIONALE`]）。因此
//!    第 2 条措辞纪律不受规则来源影响——报告里的每个字都还是我们写的。
//!
//! ## 零额外遍历
//!
//! 入参是 [`crate::hotspot::class_histogram`] 已经算好的桶（每类一档），本模块只在
//! 桶上做 O(桶数 × 规则数) 的线性扫描——**不再走对象图**；规则数 = 内置 5 条 +
//! 调用方补充条数（个位数量级，所以不建哈希索引）。名字对照表住在应用层
//! （`ClassIndexTable`），故类名以回调注入，与
//! `ClassHistogramSummary::with_name` 同一范式；算法层依旧不认识任何字符串表。
//!
//! ## 同名多档（跨 ClassLoader 重复加载）
//!
//! 同一个类名可以由不同 ClassLoader 各加载一次，在直方图里就是两个 `class_idx`。
//! 本模块的计数按**类名求和**、不按档拆行：单例约束说的是「这个类在堆里有几个实例」，
//! 拆到 loader 维度会把「3 + 3 > 4」这种真实超标读成两条各自达标。

use std::borrow::Cow;

use crate::hotspot::ClassHistogramEntry;

/// 一条单例规则：`(类名, 期望上限, 依据)`。
///
/// 类型别名而非新结构体，是为了让规则表的字面形状与计划一致（`&[(&str, u64, &str)]`）；
/// 消费侧一律用解构 `for &(name, max, why) in …`，不出现 `.0/.1/.2`。
pub type SingletonRule = (&'static str, u64, &'static str);

/// 已知「正常运行时只该有个位数实例」的类。
///
/// 类名写**点号**形态；HPROF 里的 `/` 分隔形态由 [`name_eq`] 视为等价，
/// 两种形态的样本都能命中。`expected_max` 是**允许的最大值**，
/// 命中判据是 `instance_count > expected_max`（等于上限不算超线）。
///
/// 与计划的一处替换：原表第 4 条是 `javax.sql.DataSource`，但它是**接口**，
/// 堆里不存在接口实例，直方图永远没有它那一档 ⇒ 死规则。换成现场实际会出现的
/// 实现类（HikariCP / Druid 两种），并在 [`NOT_SINGLETON_CLASSES`] 里说明。
pub const KNOWN_SINGLETON_CLASSES: &[SingletonRule] = &[
    (
        "com.fasterxml.jackson.databind.ObjectMapper",
        4,
        "JSON 序列化器通常单例（线程安全，按应用一份）",
    ),
    (
        "org.apache.ibatis.session.SqlSessionFactory",
        4,
        "MyBatis 会话工厂通常单例（由 SqlSessionFactoryBean 建一次）",
    ),
    (
        "io.lettuce.core.cluster.PooledClusterConnectionProvider",
        8,
        "Lettuce 集群连接池提供者按客户端一份",
    ),
    (
        "com.zaxxer.hikari.HikariDataSource",
        8,
        "数据源按库一份；`javax.sql.DataSource` 是接口，直方图里只有实现类那一档",
    ),
    (
        "com.alibaba.druid.pool.DruidDataSource",
        8,
        "数据源按库一份（Druid 实现）",
    ),
    // 规则表可扩展：新增一行即可，本模块无其它改动点。加之前先读 NOT_SINGLETON_CLASSES。
];

/// 数量看着大、但**不该**进单例表的类，以及它该由谁回答。
///
/// 登记这一张表的目的是防止「没报就是没有」的误读（与嗅探表的 `NOT_SNIFFABLE` 同纪律）：
/// 现场那 `MixedSqlNode × 37 488` 之所以不列进 [`KNOWN_SINGLETON_CLASSES`]，是因为
/// 它的实例数**按设计随映射语句数缩放**，给它写个上限就是编一个阈值。
pub const NOT_SINGLETON_CLASSES: &[SingletonRule] = &[
    (
        "org.apache.ibatis.scripting.xmltags.MixedSqlNode",
        0,
        "计数随映射语句数缩放，无固定上限；体量异常看 `top_classes` 份额与 H2 类集中度",
    ),
    (
        "java.lang.String",
        0,
        "基数即字符常量池 + 运行时字符串数，任何上限都是编造",
    ),
    (
        "org.apache.ibatis.mapping.MappedStatement",
        0,
        "一条映射语句一个实例，与 XML 语句数同阶；同上，看份额而非个数",
    ),
];

/// 调用方追加规则命中时的固定依据。
///
/// 措辞纪律（模块头第 2 条）同样受 `the_rationale_never_claims_a_defect` 钉住。
/// 之所以**不给**调用方自己写依据：这句要随每一份报告分发，而调用方文本只能靠
/// 运行时的红线扫描兜底——把它固定在模块里，纪律就仍在编译期。
///
/// 被 `!` 覆盖的内置条目**不**用本句：`rationale` 回答的是「为什么这类通常单例」
/// （内置表里那句仍成立），而「上限是谁定的」由 [`SingletonObservation::source`]
/// 与 [`SingletonObservation::overridden_builtin_max`] 回答。
pub const USER_RULE_RATIONALE: &str = "调用方补充的单例类规则（内置表外）";

/// 一条观察来自哪张表。
///
/// 做成字段而不是塞进 `rationale` 文案：下游若靠「文案里有没有『调用方』三个字」
/// 区分来源，就等于依赖我们的措辞永不改。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RuleSource {
    /// 内置表 [`KNOWN_SINGLETON_CLASSES`]
    Builtin,
    /// 调用方追加（内置表里没有这个类）
    User,
    /// 调用方以 `!` 覆盖了内置上限（类仍是内置那一类）
    UserOverride,
}

/// 一条**已解析**的调用方规则。
///
/// 由 [`parse_rule`] 产出，入口层（CLI flag / 配置文件）负责把文本送进来并包装错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSingletonRule {
    /// 规范类名（已把 `/` 归一为点号形态）
    pub class_name: String,
    /// 期望上限，`> 0`
    pub expected_max: u64,
    /// `true` = 文本以 `!` 起头，显式覆盖内置上限
    pub override_builtin: bool,
}

impl UserSingletonRule {
    /// 回显形态（`!` 原样带上）。报告的 `singleton_rules_extra` 用它，
    /// 而不是回显用户输入的原文：归一化后的文本才是生效的那条规则。
    #[must_use]
    pub fn as_text(&self) -> String {
        if self.override_builtin {
            format!("!{}={}", self.class_name, self.expected_max)
        } else {
            format!("{}={}", self.class_name, self.expected_max)
        }
    }
}

/// 解析一条调用方规则：`CLASS=MAX`，或 `!CLASS=MAX`（覆盖内置上限）。
///
/// 这是**唯一**的 parser，CLI flag 与配置文件层共用（两处各写一份就是两个真相）。
/// 错误返回 [`String`] 而不是 `JpaError`：本层不拥有错误归属（operation / target
/// 由入口层定），调用方拿到的是可直接拼进用户话术的一句话。
///
/// 三条拒绝规则都有对应的失败形态要防：
///
/// - `MAX == 0` 拒绝：`0` 在本模块是「不设上限」的专用哨兵（见
///   [`NOT_SINGLETON_CLASSES`]），用户侧写 0 等于「有一个实例就算超线」。
/// - 数组档（`[Lcom/foo/Bar;`）拒绝：理由与单测
///   `an_array_bucket_never_impersonates_its_element_class` 同——数组的元素类型档
///   在直方图里是独立一档。
/// - `!` 指向内置表外的类拒绝：那不是「新增」，是笔误。
pub fn parse_rule(text: &str) -> Result<UserSingletonRule, String> {
    let raw = text.trim();
    if raw.is_empty() {
        return Err("规则为空：期望 `CLASS=MAX`".to_string());
    }
    let (override_builtin, body) = match raw.strip_prefix('!') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, raw),
    };
    let Some((name, max)) = body.split_once('=') else {
        return Err(format!("缺少 `=`：期望 `CLASS=MAX`，收到 `{raw}`"));
    };
    let class_name = name.trim().replace('/', ".");
    if class_name.is_empty() {
        return Err(format!("`{raw}` 的类名为空"));
    }
    if class_name.chars().any(|ch| ch.is_whitespace()) {
        return Err(format!("类名不得含空白：`{class_name}`"));
    }
    if class_name.starts_with('[') {
        return Err(format!(
            "`{class_name}` 是数组档——它在直方图里与元素类型各自一档，\
             拿数组实例数冒充类实例数是假读数"
        ));
    }
    if class_name.starts_with('.') || class_name.ends_with('.') {
        return Err(format!("类名首尾不得是分隔符：`{class_name}`"));
    }
    let expected_max: u64 = max
        .trim()
        .parse()
        .map_err(|err| format!("`{raw}` 的上限不是非负整数：{err}"))?;
    if expected_max == 0 {
        return Err(format!(
            "`{raw}` 的上限为 0：0 在本模块表示「不设上限」（`NOT_SINGLETON_CLASSES` 专用），\
             调用方规则必须给正整数"
        ));
    }
    if override_builtin
        && !KNOWN_SINGLETON_CLASSES
            .iter()
            .any(|&(name, _, _)| name_eq(name, &class_name))
    {
        return Err(format!(
            "`!` 只用于覆盖内置表已有的类，`{class_name}` 不在内置表里——\
             要新增一条规则请去掉 `!`"
        ));
    }
    Ok(UserSingletonRule {
        class_name,
        expected_max,
        override_builtin,
    })
}

/// 按优先级**升序**合并各层的调用方规则：后一层与前一层同名 ⇒ 后一层生效，
/// 原位替换（不打乱顺序，保证同一输入的回显与观察次序可复现）。
///
/// 入参顺序即优先级：`&[&配置文件层, &CLI 层]`。内置表不在这里参与——
/// 内置与用户同名怎么办是 [`singleton_sweep`] 的登记阶段决定的（要 `!` 才覆盖）。
#[must_use]
pub fn merge_rules(layers: &[&[UserSingletonRule]]) -> Vec<UserSingletonRule> {
    let mut out: Vec<UserSingletonRule> = Vec::new();
    for layer in layers {
        for rule in *layer {
            match out
                .iter_mut()
                .find(|kept| name_eq(&kept.class_name, &rule.class_name))
            {
                Some(slot) => *slot = rule.clone(),
                None => out.push(rule.clone()),
            }
        }
    }
    out
}

/// 一档观察结果：规则命中的类名、堆内实例数、规则上限、依据。
///
/// 全部字段都是**事实 + 规则**，没有判定字段（无 severity / verdict）——
/// 渲染层要加语气只能加在段落说明文字里，本结构只允许再扩「事实」与「来源」。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SingletonObservation {
    /// 规则表里的规范类名（点号形态）；内置条目是借用，调用方条目是自有字符串
    pub class_name: Cow<'static, str>,
    /// 该**类名**在堆里的实例合计（同名多档已求和，见模块头）
    pub instance_count: u64,
    /// 规则声明的期望上限（被 `!` 覆盖后是覆盖值）
    pub expected_max: u64,
    /// 依据一句话（措辞纪律见模块头第 2 与第 4 条）
    pub rationale: &'static str,
    /// 这条规则来自内置表还是调用方
    pub source: RuleSource,
    /// 被覆盖的那条内置上限原值；仅 [`RuleSource::UserOverride`] 有值
    ///
    /// 基线不丢：读者要能看出「本项目把 8 改成了 4」而不是以为内置就是 4。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overridden_builtin_max: Option<u64>,
}

/// HPROF 类名与规则类名是否同一个类。
///
/// 只有分隔符 `/` 与 `.` 互换视为相等，其余逐字节相等，因此
/// `[Lcom/foo/Bar;`（数组档）**不会**命中 `com.foo.Bar`——数组的元素类型档
/// 在直方图里是独立一档，混进来会让「数组实例数」冒充「类实例数」。
#[must_use]
pub const fn name_eq(hprof_name: &str, rule_name: &str) -> bool {
    let (left, right) = (hprof_name.as_bytes(), rule_name.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len() {
        let (a, b) = (left[i], right[i]);
        let same_separator = is_separator(a) && is_separator(b);
        if a != b && !same_separator {
            return false;
        }
        i += 1;
    }
    true
}

/// 分隔符：`.`（Java 源码形态）与 `/`（HPROF / JVM internal 形态）。
const fn is_separator(byte: u8) -> bool {
    byte == b'.' || byte == b'/'
}

/// 扫描期间的一行规则状态（私有）：只在 [`singleton_sweep`] 函数体内活。
struct Row {
    class_name: Cow<'static, str>,
    expected_max: u64,
    rationale: &'static str,
    source: RuleSource,
    overridden_builtin_max: Option<u64>,
    instance_count: u64,
    /// 该类名在本快照直方图里至少出现过一档（只对调用方规则有意义）
    seen: bool,
}

/// 一趟扫描的全部产物。
#[derive(Debug, Clone)]
pub struct SingletonSweep {
    /// 超线的观察（内置 + 调用方，排序见 [`singleton_sweep`]）
    pub observations: Vec<SingletonObservation>,
    /// 与内置表同名但**未加** `!` 的调用方规则（已按内置口径丢弃，回显形态）
    pub ignored_conflicts: Vec<String>,
    /// 在本快照直方图里一档都没命中的调用方规则（回显形态）
    ///
    /// 只对调用方规则统计：内置表里的类在本项目没出现是常态（只是没用那个框架），
    /// 而调用方写下一条永不命中的规则通常是笔误——接口名、包名少一段、数组档。
    /// 不点名的话，这条规则会与「本表没这个类」永久同形。
    pub dead_rules: Vec<String>,
}

/// 扫描直方图桶，列出超线的单例类观察（内置表 + 调用方补充规则）。
///
/// - `histogram`：[`crate::hotspot::class_histogram`] 的输出（**全量桶**，不是 Top-N 窗口
///   ——`ObjectMapper × 32` 的 retained 排不进前 100，只扫窗口等于永远不命中）；
/// - `name_of`：`class_idx` → 类名 的对照（应用层的 `ClassIndexTable::name`）；
///   返回 `None` 的档直接跳过，**不拿索引猜名字**；
/// - `extra`：[`parse_rule`] 产出的调用方规则（已经 [`merge_rules`] 合层）。
///
/// 输出顺序：`(instance_count 降序, class_name 升序)`，跨轮可复现。
#[must_use]
pub fn singleton_sweep<'a, F>(
    histogram: &[ClassHistogramEntry],
    mut name_of: F,
    extra: &[UserSingletonRule],
) -> SingletonSweep
where
    F: FnMut(u32) -> Option<&'a str>,
{
    // 行 = 一条规则。内置行先建，调用方追加行按登记顺序排在后面；求和与判据都在
    // 同一趟桶扫描之后，跨 ClassLoader 的同名合档因此仍成立。
    let mut rows: Vec<Row> = KNOWN_SINGLETON_CLASSES
        .iter()
        .map(|&(class_name, expected_max, rationale)| Row {
            class_name: Cow::Borrowed(class_name),
            expected_max,
            rationale,
            source: RuleSource::Builtin,
            overridden_builtin_max: None,
            instance_count: 0,
            seen: false,
        })
        .collect();
    // 规则登记先于扫描：同名撞内置而未加 `!` ⇒ 丢弃并点名。
    let mut ignored_conflicts: Vec<String> = Vec::new();
    // (行号, 回显文本)：死规则点名用，不看内置行。
    let mut watched: Vec<(usize, String)> = Vec::new();
    for rule in extra {
        let builtin_row = rows.iter().position(|row| {
            row.source == RuleSource::Builtin && name_eq(&row.class_name, &rule.class_name)
        });
        match (rule.override_builtin, builtin_row) {
            (true, Some(idx)) => {
                // 覆盖改的是 `expected_max`，与求和无关；判据 `> expected_max`
                // 一律留到求和之后（`a_sum_that_lands_exactly_on_the_line_is_not_reported`）。
                let row = &mut rows[idx];
                row.overridden_builtin_max = Some(row.expected_max);
                row.expected_max = rule.expected_max;
                row.source = RuleSource::UserOverride;
                watched.push((idx, rule.as_text()));
            }
            (false, Some(_)) => ignored_conflicts.push(rule.as_text()),
            (_, None) => {
                // 内置表里没有这个类 ⇒ 追加一行。`override_builtin == true` 走到这里
                // 只能是绕过 [`parse_rule`] 直接构造，退化为追加而不是报错。
                if let Some(idx) = rows.iter().position(|row| {
                    row.source != RuleSource::Builtin && name_eq(&row.class_name, &rule.class_name)
                }) {
                    // 多条规则指向同一类名：合成一行，但每条文本都要点名。
                    watched.push((idx, rule.as_text()));
                    continue;
                }
                rows.push(Row {
                    class_name: Cow::Owned(rule.class_name.clone()),
                    expected_max: rule.expected_max,
                    rationale: USER_RULE_RATIONALE,
                    source: RuleSource::User,
                    overridden_builtin_max: None,
                    instance_count: 0,
                    seen: false,
                });
                let idx = rows.len() - 1;
                watched.push((idx, rule.as_text()));
            }
        }
    }
    // 零额外遍历：每档只查一次名字，规则数含调用方补充项。
    for entry in histogram {
        let Some(name) = name_of(entry.class_idx) else {
            continue;
        };
        for row in rows.iter_mut() {
            if name_eq(name, &row.class_name) {
                row.instance_count += entry.instance_count;
                row.seen = true;
            }
        }
    }
    let dead_rules: Vec<String> = watched
        .iter()
        .filter(|pair| !rows[pair.0].seen)
        .map(|(_, text)| text.clone())
        .collect();
    let mut out: Vec<SingletonObservation> = rows
        .iter()
        .filter(|row| row.instance_count > row.expected_max)
        .map(|row| SingletonObservation {
            class_name: row.class_name.clone(),
            instance_count: row.instance_count,
            expected_max: row.expected_max,
            rationale: row.rationale,
            source: row.source,
            overridden_builtin_max: row.overridden_builtin_max,
        })
        .collect();
    out.sort_by(|a, b| {
        b.instance_count
            .cmp(&a.instance_count)
            .then_with(|| a.class_name.cmp(&b.class_name))
    });
    SingletonSweep {
        observations: out,
        ignored_conflicts,
        dead_rules,
    }
}

/// [`singleton_sweep`] 的「只看内置表」形态（M4 原签名，行为逐项不变）。
#[must_use]
pub fn singleton_observations<'a, F>(
    histogram: &[ClassHistogramEntry],
    name_of: F,
) -> Vec<SingletonObservation>
where
    F: FnMut(u32) -> Option<&'a str>,
{
    singleton_sweep(histogram, name_of, &[]).observations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(class_idx: u32, instance_count: u64) -> ClassHistogramEntry {
        ClassHistogramEntry {
            class_idx,
            instance_count,
            shallow_sum: instance_count * 64,
            retained_sum: instance_count * 512,
            retained_by_idom: instance_count * 448,
        }
    }

    /// 名字对照表的最小替身：`class_idx` → 给定名字。
    fn table<'p, 'a>(pairs: &'p [(u32, &'a str)]) -> impl FnMut(u32) -> Option<&'a str> + 'p {
        move |idx| pairs.iter().find(|(i, _)| *i == idx).map(|(_, n)| *n)
    }

    /// 测试侧的用户规则构造器：走真 parser，不手接字段（手接能造出 parser 拒的形态）。
    fn user(text: &str) -> UserSingletonRule {
        parse_rule(text).unwrap_or_else(|err| panic!("测试里的规则文本不合法：`{text}` — {err}"))
    }

    #[test]
    fn a_breach_is_emitted_with_the_rule_threshold_and_rationale() {
        let hist = [bucket(1, 32)];
        let names = [(1, "com.fasterxml.jackson.databind.ObjectMapper")];
        let out = singleton_observations(&hist, table(&names));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].instance_count, 32);
        assert_eq!(out[0].expected_max, 4);
        assert!(
            out[0].rationale.contains("单例"),
            "依据必须说清「为什么期望单例」，实测 {}",
            out[0].rationale
        );
    }

    #[test]
    fn the_threshold_is_exclusive() {
        // 等于上限不算超线：规则表写的是「期望最大值」，不是「告警阈值」。
        let hist = [bucket(1, 4), bucket(2, 5)];
        let names = [
            (1, "com.fasterxml.jackson.databind.ObjectMapper"),
            (2, "org.apache.ibatis.session.SqlSessionFactory"),
        ];
        let out = singleton_observations(&hist, table(&names));
        assert!(
            out.iter()
                .all(|o| &*o.class_name != "com.fasterxml.jackson.databind.ObjectMapper"),
            "4 == expected_max 不得命中：{out:?}"
        );
        assert_eq!(out.len(), 1, "5 > 4 才命中");
        assert_eq!(out[0].instance_count, 5);
    }

    #[test]
    fn the_hprof_slash_form_and_the_dotted_rule_form_are_the_same_class() {
        let hist = [bucket(7, 102)];
        let names = [(7, "io/lettuce/core/cluster/PooledClusterConnectionProvider")];
        let out = singleton_observations(&hist, table(&names));
        assert_eq!(out.len(), 1, "HPROF 的 `/` 形态必须能命中点号规则");
        assert_eq!(
            &*out[0].class_name,
            "io.lettuce.core.cluster.PooledClusterConnectionProvider"
        );
    }

    #[test]
    fn an_array_bucket_never_impersonates_its_element_class() {
        // `[L…;` 是直方图里的独立一档；若被规则吃掉，数组实例数会冒充类实例数。
        let hist = [bucket(3, 9_999)];
        let names = [(3, "[Lcom/fasterxml/jackson/databind/ObjectMapper;")];
        assert!(singleton_observations(&hist, table(&names)).is_empty());
    }

    #[test]
    fn same_name_across_class_loaders_is_summed_not_split() {
        // 两档各 3 / 2 个实例：拆行看都不超线，合起来 5 > 4 才是堆的真实读数。
        let hist = [bucket(1, 3), bucket(2, 2)];
        let name = "com.fasterxml.jackson.databind.ObjectMapper";
        let names = [(1, name), (2, name)];
        let out = singleton_observations(&hist, table(&names));
        assert_eq!(out.len(), 1, "同名多档只出一条");
        assert_eq!(out[0].instance_count, 5);
    }

    #[test]
    fn a_sum_that_lands_exactly_on_the_line_is_not_reported() {
        // 求和后 4 == expected_max：拆行看（2 / 2）与合计都到不了「超过上限」。
        // 本用例守的是聚合与判据的**先后顺序**——先判后加会得到两条 2 的漏报。
        let hist = [bucket(1, 2), bucket(2, 2)];
        let dotted = "com.alibaba.druid.pool.DruidDataSource";
        let names = [(1, dotted), (2, "com/alibaba/druid/pool/DruidDataSource")];
        assert!(singleton_observations(&hist, table(&names)).is_empty());
    }

    #[test]
    fn an_unresolved_class_idx_is_skipped_rather_than_guessed() {
        let hist = [bucket(u32::MAX, 100_000)];
        let names: [(u32, &str); 0] = [];
        assert!(singleton_observations(&hist, table(&names)).is_empty());
    }

    #[test]
    fn the_scan_walks_each_bucket_exactly_once() {
        // 「零额外遍历」的可执行版本：回调调用次数 == 桶数，与规则数无关。
        let hist: Vec<ClassHistogramEntry> = (0..500).map(|i| bucket(i, i as u64)).collect();
        let names: Vec<(u32, &'static str)> = Vec::new();
        let mut calls = 0usize;
        let mut name_of = |idx| {
            calls += 1;
            names.iter().find(|(i, _)| *i == idx).map(|(_, n)| *n)
        };
        let _ = singleton_observations(&hist, &mut name_of);
        assert_eq!(calls, hist.len(), "每档只查一次名字：calls={calls}");

        // 规则数含用户项：多两条规则不得多一次遍历。
        let extra = vec![
            user("org.redisson.Redisson=8"),
            user("io.netty.channel.nio.NioEventLoopGroup=4"),
        ];
        let mut calls_with_extra = 0usize;
        let mut name_of = |idx| {
            calls_with_extra += 1;
            names.iter().find(|(i, _)| *i == idx).map(|(_, n)| *n)
        };
        let _ = singleton_sweep(&hist, &mut name_of, &extra);
        assert_eq!(
            calls_with_extra,
            hist.len(),
            "补充规则不得引入第二次遍历：calls={calls_with_extra}"
        );
    }

    #[test]
    fn observations_are_ordered_by_count_then_name() {
        let hist = [bucket(1, 32), bucket(2, 102), bucket(3, 9)];
        let names = [
            (1, "com.fasterxml.jackson.databind.ObjectMapper"),
            (2, "io.lettuce.core.cluster.PooledClusterConnectionProvider"),
            (3, "com.zaxxer.hikari.HikariDataSource"),
        ];
        let out = singleton_observations(&hist, table(&names));
        let counts: Vec<u64> = out.iter().map(|o| o.instance_count).collect();
        assert_eq!(counts, vec![102, 32, 9], "必须按实例数降序给人看");
        // 幂等：同一输入两次调用逐项相等（跨轮可复现纪律）。
        assert_eq!(out, singleton_observations(&hist, table(&names)));
    }

    #[test]
    fn the_rationale_never_claims_a_defect() {
        // 措辞纪律：咨询性列表不得自带判定语气。
        const FORBIDDEN: [&str; 7] = ["泄漏", "缺陷", "错误", "异常", "bug", "leak", "故障"];
        let mut all: Vec<(&str, &str)> = KNOWN_SINGLETON_CLASSES
            .iter()
            .map(|&(name, _, rationale)| (name, rationale))
            .collect();
        // 调用方文案同样受限：它也随每一份报告分发，而写它的人不是我们。
        all.push(("USER_RULE_RATIONALE", USER_RULE_RATIONALE));
        for (name, rationale) in all {
            for word in FORBIDDEN {
                assert!(
                    !rationale.contains(word),
                    "规则 {name} 的依据含判定词 `{word}`：{rationale}"
                );
            }
        }
    }

    #[test]
    fn the_two_tables_never_share_a_class() {
        // 一张表里既是单例规则又是「本表不管」= 规则自相矛盾。
        for &(known, _, _) in KNOWN_SINGLETON_CLASSES {
            for &(excluded, _, _) in NOT_SINGLETON_CLASSES {
                assert!(!name_eq(known, excluded), "{known} 同时出现在两张表里");
            }
        }
    }

    #[test]
    fn every_rule_is_reachable_by_its_own_matcher() {
        // 防死规则：每条规则的类名都能被 `name_eq` 命中自己，且两种分隔符形态等价。
        for &(name, expected_max, _) in KNOWN_SINGLETON_CLASSES {
            assert!(name_eq(name, name), "{name} 匹配不到自身");
            let slashed = name.replace('.', "/");
            assert!(
                name_eq(&slashed, name),
                "{slashed} 应等价于 {name}（HPROF 形态）"
            );
            assert!(
                expected_max > 0,
                "{name} 的上限必须 > 0：NOT_SINGLETON_CLASSES 才用 0 表示「不设上限」"
            );
        }
    }

    #[test]
    fn name_eq_rejects_lookalikes() {
        assert!(!name_eq("com.foo.Bar", "com.foo.Baz"));
        assert!(!name_eq("com.foo.Bar", "com.foo.BarBaz"));
        assert!(!name_eq("com.foo.Bar", "com/foo/Barr"));
        // 长度相同但分隔符位置不同：`co.mfoo.Bar` vs `com/foo/Bar`
        assert!(!name_eq("co.mfoo/Bar", "com/foo/Bar"));
    }

    // -----------------------------------------------------------------------
    // 调用方补充规则（M4 的跨项目扩展）
    // -----------------------------------------------------------------------

    #[test]
    fn a_user_rule_can_supply_a_class_the_builtin_table_does_not_have() {
        let hist = [bucket(1, 40)];
        let names = [(1, "org.redisson.Redisson")];
        let extra = [user("org.redisson.Redisson=8")];
        let sweep = singleton_sweep(&hist, table(&names), &extra);
        assert_eq!(sweep.observations.len(), 1);
        let o = &sweep.observations[0];
        assert_eq!(&*o.class_name, "org.redisson.Redisson");
        assert_eq!(o.instance_count, 40);
        assert_eq!(o.expected_max, 8);
        assert_eq!(o.source, RuleSource::User);
        assert_eq!(o.rationale, USER_RULE_RATIONALE);
        assert!(sweep.ignored_conflicts.is_empty());
        assert!(sweep.dead_rules.is_empty());
        // 来源字段进 JSON 是大写形态（与 `strength_counts` 同风格）。
        let json = serde_json::to_value(o).expect("观察体可序列化");
        assert_eq!(json["source"], "USER");
        assert!(
            json.get("overridden_builtin_max").is_none(),
            "未覆盖时不得给 `null` 占位：{json}"
        );
    }

    #[test]
    fn a_builtin_name_is_ignored_unless_the_rule_carries_bang() {
        let hist = [bucket(1, 32)];
        let names = [(1, "com.fasterxml.jackson.databind.ObjectMapper")];
        let extra = [user("com.fasterxml.jackson.databind.ObjectMapper=100")];
        let sweep = singleton_sweep(&hist, table(&names), &extra);
        // 内置上限 4 仍生效：用户不能靠重名静默放宽口径。
        assert_eq!(sweep.observations.len(), 1, "32 > 4 仍按内置命中");
        assert_eq!(sweep.observations[0].expected_max, 4);
        assert_eq!(sweep.observations[0].source, RuleSource::Builtin);
        assert_eq!(
            sweep.ignored_conflicts,
            vec!["com.fasterxml.jackson.databind.ObjectMapper=100".to_string()]
        );
        assert!(
            sweep.dead_rules.is_empty(),
            "已丢弃的规则不再进死规则，否则一条规则两条噪声"
        );
    }

    #[test]
    fn a_bang_rule_replaces_the_builtin_cap_and_keeps_the_old_value() {
        let hist = [bucket(1, 9)];
        let names = [(1, "com.zaxxer.hikari.HikariDataSource")];
        // 收紧：9 > 4 命中，且内置原值仍可读出。
        let tight = [user("!com.zaxxer.hikari.HikariDataSource=4")];
        let sweep = singleton_sweep(&hist, table(&names), &tight);
        assert_eq!(sweep.observations.len(), 1);
        let o = &sweep.observations[0];
        assert_eq!(o.expected_max, 4);
        assert_eq!(o.overridden_builtin_max, Some(8));
        assert_eq!(o.source, RuleSource::UserOverride);
        // 依据仍是内置表那句（「为什么这类通常单例」不随上限变）；
        // 「上限被改了」由 `source` + `overridden_builtin_max` 两个字段说。
        assert!(o.rationale.contains("数据源按库一份"), "{}", o.rationale);
        assert!(sweep.dead_rules.is_empty());
        assert!(sweep.ignored_conflicts.is_empty());
        let json = serde_json::to_value(o).expect("观察体可序列化");
        assert_eq!(json["source"], "USER_OVERRIDE");
        assert_eq!(json["overridden_builtin_max"], 8);
        // 放宽：多数据源应用把上限抬到 16，9 就不再是观察。
        let loose = [user("!com.zaxxer.hikari.HikariDataSource=16")];
        assert!(
            singleton_sweep(&hist, table(&names), &loose)
                .observations
                .is_empty(),
            "9 <= 16 不得命中"
        );
    }

    #[test]
    fn a_bang_on_a_class_outside_the_builtin_table_is_a_parse_error() {
        let err = parse_rule("!org.redisson.Redisson=8").unwrap_err();
        assert!(err.contains("不在内置表里"), "{err}");
    }

    #[test]
    fn malformed_rules_are_rejected_without_panicking() {
        for bad in [
            "",
            "com.foo.Bar",
            "!com.foo.Bar=4",
            "=4",
            "com.foo.Bar=",
            "com.foo.Bar=0",
            "com.foo.Bar=-1",
            "com.foo.Bar=4.5",
            "[Lcom.foo.Bar;=4",
            "com. foo.Bar=4",
            ".com.foo.Bar=4",
            "com.foo.Bar.=4",
        ] {
            assert!(parse_rule(bad).is_err(), "`{bad}` 必须被拒");
        }
        // 两种分隔符等价，且 `/` 归一为点号；`!` 只在内置表命中时被接受。
        let ok = parse_rule("!com/alibaba/druid/pool/DruidDataSource=16").unwrap();
        assert_eq!(ok.class_name, "com.alibaba.druid.pool.DruidDataSource");
        assert!(ok.override_builtin);
        assert_eq!(ok.as_text(), "!com.alibaba.druid.pool.DruidDataSource=16");
    }

    #[test]
    fn a_user_rule_that_never_matches_the_histogram_is_named_not_silently_dropped() {
        let hist = [bucket(1, 40)];
        let names = [(1, "java.lang.String")];
        let extra = [
            user("javax.sql.DataSource=4"),
            user("org.redisson.Redisson=8"),
        ];
        let sweep = singleton_sweep(&hist, table(&names), &extra);
        assert!(sweep.observations.is_empty());
        assert_eq!(
            sweep.dead_rules,
            vec!["javax.sql.DataSource=4", "org.redisson.Redisson=8"]
        );
        // 内置表的类一个都没出现不算死规则：那只是本项目没用那个框架。
        let bare = singleton_sweep(&hist, table(&names), &[]);
        assert!(bare.dead_rules.is_empty() && bare.ignored_conflicts.is_empty());
    }

    #[test]
    fn a_later_layer_rule_replaces_the_earlier_one_in_place() {
        let config_layer = [user("org.redisson.Redisson=8"), user("com.example.Cache=2")];
        let cli_layer = [user("org.redisson.Redisson=32")];
        let merged = merge_rules(&[&config_layer, &cli_layer]);
        assert_eq!(merged.len(), 2, "同名不得留两条");
        assert_eq!(merged[0].expected_max, 32, "CLI 层覆盖配置文件层");
        assert_eq!(
            merged[1].class_name, "com.example.Cache",
            "原位替换而不打乱次序（回显与观察次序要可复现）"
        );
    }

    #[test]
    fn a_user_rule_sums_across_class_loaders_just_like_a_builtin_one() {
        // 同名跨 ClassLoader 两档：3 + 2 > 4，拆行看都不超线。
        let hist = [bucket(1, 3), bucket(2, 2)];
        let name = "org.redisson.Redisson";
        let names = [(1, name), (2, name)];
        let extra = [user("org/redisson/Redisson=4")];
        let sweep = singleton_sweep(&hist, table(&names), &extra);
        assert_eq!(sweep.observations.len(), 1, "合档后只出一条");
        assert_eq!(sweep.observations[0].instance_count, 5);
    }
}
