//! 指标本体 → 元数据表行的双向映射（WP-P7-005 / WP-P7-007，JPA-02-012 §8.4/§20）。
//!
//! 与 [`super::lock`]、[`super::hprof`] 同一形态：`impl EntityMapping` 住在分文件里，
//! [`super`] 只留 P2/P4 时期已经稳定的十八则。
//!
//! # 为什么只有两则（不是四则）
//!
//! 计划 §Stage 2 给的是「三条 `impl EntityMapping`（23 → 26）」，候选是
//! `metric_definition` / `metric_point` 既有表补映射 +
//! `capability_profile` / `collection_session` / `diagnostic_task` 择三。
//! **指标侧两则 + 诊断侧一则 = 三则**，落选的两张表各有硬理由：
//!
//! - `collection_session`：它的行由 **collector-core 的会话状态机**（Stage 3）产生，
//!   而 `collector-*` 依架构守护**不得依赖 `data-access`**（计划 §Stage 1 依赖表原文）。
//!   映射只能住在 `data-access`，于是写侧必须等 Stage 9 的 `application` 组合根
//!   把会话交给仓储——现在建映射就是一则无人调用的死代码，且它的字段形态会在
//!   Stage 3 定稿后返工。登记 **D-119**。
//! - `capability_profile`：`domain::capability::CapabilityEntry` 的
//!   `support_grade` 列在 ADR-008 **I1** 下**不是字段而是投影**（`SupportGrade::project`
//!   是纯函数）。把它落库等于给投影建缓存——合法但必须先钉「缓存与投影不一致即判红」
//!   的失效路径（ADR-008 **I6**），那是 Stage 5 `capabilities.rs` 的职责而不是
//!   Stage 2 的模型层。同一偏差 **D-119** 内记录。
//!
//! # 三条落库纪律
//!
//! 1. **`value_*` 三列的槽位由领域层定一份**：落哪一列取
//!    [`jpa_domain::metric::MetricPoint::scalar_column_slot`]，本层只负责把槽位
//!    **渲染**成列值。写侧再判一次 `match value { … }` 就是第二套事实：将来
//!    领域层加一个值变体（§20.2 的七类并不封死），两处判定会悄悄分叉。
//! 2. **`Histogram` / `Distribution` 三列全 NULL**：它们不是「一个数」，
//!    硬挑一个 `mean` 落 REAL 会让 `WHERE value_real > x` 把「分布」当成标量
//!    比过去。完整形态在 `metadata_json`；降采样侧的量在 `metric_aggregate`
//!    的七个统计列里，不靠原始层兼职。
//! 3. **ABSENT 落 NULL 不落 0**：`Unsigned` 超出 `i64::MAX` 时
//!    [`jpa_domain::metric::MetricValue::as_integer`] 返回 `None`，于是整列与
//!    实列全空——宁缺勿假。

use jpa_domain::metric::{
    MetricDefinition, MetricPoint, ScalarColumnSlot, JVM_INSTANCE_ID_ATTRIBUTE,
};
use jpa_storage::FieldValue;

use super::{json_column, millis, opt_text, tag, text, EntityMapping};

impl EntityMapping for MetricDefinition {
    const TABLE: &'static str = "metric_definition";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    /// `status` 列写 **指标类型**而不是语义类型：`semantic_type` 已经有自己的列，
    /// 而 `metric_type`（§8.3 七值）决定了 §20.4 允许哪些聚合、表里却没有对应列。
    /// 借用通用 `status` 列把它变成可 `WHERE` 的一轴，比再开一列诚实——
    /// `TableSpec` 在 Stage 1 已定稿，本层不为迁就映射临时加列（**D-119** 同条纪律）。
    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.metric_type))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("metric_name", text(self.name.clone())),
            ("description", opt_text(&self.description)),
            ("semantic_type", tag(&self.semantic_type)),
            ("value_type", tag(&self.value_type)),
            // 单位整体序列化而不是只取维度标签：`METABYTES` 与 `BYTES` 共用
            // `Memory` 维度，落维度会让「按单位换算」丢失换算基数。
            ("unit", json_column(&self.unit)),
            // 空数组与「未声明」在 JSON 里同为 `[]`，因此 §20.1 第 6 条的
            // 「空表示未声明」必须靠本列的文本形态回查 `metadata_json`；
            // 这里存原样而不是替它补默认值。
            ("aggregation_json", json_column(&self.aggregation)),
            ("scope", tag(&self.scope)),
            // `jvm_instance_id` **不提升**：定义是全局契约，作用域由 `scope` 表达，
            // 「该定义在哪些 JVM 上可采」由 `source_compatibility` 表达，
            // 两者都不是单一实例身份。写这一列就得替定义绑一个实例，是假的。
        ]
    }
}

impl EntityMapping for MetricPoint {
    const TABLE: &'static str = "metric_point";

    fn entity_id(&self) -> String {
        self.point_id.to_string()
    }

    /// `status` 列写值类型标签：与 `metric_point` 表一样，该表没有 `value_type` 列，
    /// 而「这条点是不是标量」直接决定下游能不能对它做窗口聚合。
    fn status_label(&self) -> Option<FieldValue> {
        Some(tag(&self.value.type_tag()))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        // 槽位判定只读领域层一份（纪律 1）。三个槽位互斥是结构上的：
        // 一个 `slot` 值只填一列，另两列写 NULL 而不是不写——显式写 NULL 才能让
        // `read_back` 对账覆盖到它们（漂移检测靠的就是「现算值 == 库中值」）。
        let (integer, real, text_value) = match self.scalar_column_slot() {
            Some(ScalarColumnSlot::Integer) => (self.value.as_integer(), None, None),
            Some(ScalarColumnSlot::Real) => (None, self.value.as_floating(), None),
            // `Structured` 落 JSON 文本：它是该列唯一的合法内容（§20.2 没有
            // 字符串值类型）。拿它做等值过滤可行（同一组属性序列化稳定），
            // 拿它做范围比较不可行——列注释已写死这一条。走 `json_column`
            // 而不是手拼 `to_string().unwrap_or_default()`：后者会把序列化
            // 失败当成「空字符串」写进去，而空串是一个合法的结构化值表示。
            Some(ScalarColumnSlot::Text) => (None, None, Some(json_column(&self.value))),
            None => (None, None, None),
        };
        vec![
            ("metric_id", text(self.metric_id.to_string())),
            // `metric_time` 取观测时刻而不是采集时刻：§8.4 的 `timestamp` 与
            // `provenance.collected_at` 分离是 ADR-002 D3 的核心纪律，
            // 用采集时刻兜底会把「迟到采集的历史点」排到时间轴末尾。
            ("metric_time", millis(Some(&self.timestamp))),
            (
                "value_integer",
                integer.map_or(FieldValue::Null, FieldValue::Integer),
            ),
            (
                "value_real",
                real.map_or(FieldValue::Null, FieldValue::Real),
            ),
            ("value_text", text_value.unwrap_or(FieldValue::Null)),
            ("attributes_json", json_column(&self.attributes)),
            // JVM 归属经约定维度键回查（D-123）：键不存在就落 NULL，
            // 不猜「大概是当前唯一那个实例」。
            (
                "jvm_instance_id",
                opt_text(&self.attributes.get(JVM_INSTANCE_ID_ATTRIBUTE).cloned()),
            ),
            (
                "source_id",
                self.provenance
                    .source
                    .as_ref()
                    .map_or(FieldValue::Null, |source| text(source.id.to_string())),
            ),
            ("quality_state", tag(&self.quality)),
            (
                "quality_score",
                FieldValue::Real(f64::from(self.quality.confidence_cap())),
            ),
        ]
    }
}
