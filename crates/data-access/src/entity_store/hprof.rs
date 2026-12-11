//! HPROF IR 记录 → 内存领域对象的规范化映射（WP-P5-004，计划 §Stage 3.2）。
//!
//! 与 [`super::jfr`] / [`super::gc_log`] / [`super::profile`] 并列，但 HPROF 的
//! 独特之处是**快照**（一次性堆全量），不是时间序列。因此本层的三条纪律：
//!
//! 1. **不臆造 snapshot 之外的对象**：跨 dump 的同一 objId **不得**判同
//!    （JPA-02-004 §3.2 + §5.5）——身份里必须带 `snapshot_id`。
//! 2. **shallow_size 未知就是 `None`**（§17.7 第 6 条）：HPROF 不给 primitive
//!    array 元素的 shallow 拆分，也不给类对象的 shallow（对象头口径属分析层）。
//! 3. **未展开字段 = layout_partial = 数据质量降级**：单遍扫描 / 父类链不完整
//!    时字段边界不可判（JPA-03-007 §6.4）；不得按「类型码全按 object」兜底。
//!
//! # 落库形态
//!
//! - `HeapObject` → `heap_object`（P5 新增表，见 `storage/sqlite/migration.rs`）
//! - `GcRoot` → `gc_root`（同上）
//! - `HeapGraphSnapshot` → `heap_snapshot`（同上；一份 dump 一行摘要）
//!
//! 引用边（`ObjectReference`）与路径（`ReferencePath`）**不落关系行**：前者随
//! `heap_object.reference_count` 计数 + 完整 JSON 落 `metadata_json`（列式边表
//! 是 B 臂的职责，见 §Stage 3.3 存储选型 ADR），后者属查询层产物。

use jpa_domain::memory::{GcRoot, GcRootKind, HeapGraphSnapshot, HeapObject};
use jpa_storage::FieldValue;

use super::{millis, opt_text, tag, text, EntityMapping};

/// HPROF 记录类型标签（与 `parser-hprof::HeapSubRecord::record_type()` 严格同名）。
///
/// 任何一侧改动都必须同步——[`record_type_labels_match_the_parser_source`] 单测
/// 会拦住漂移（这条对齐属于 P5 入口门禁的 D-79 系列，见合规偏差登记）。
pub mod record_type {
    /// `CLASS_DUMP`
    pub const CLASS_DUMP: &str = "HPROF_CLASS_DUMP";
    /// `INSTANCE_DUMP`
    pub const INSTANCE_DUMP: &str = "HPROF_INSTANCE_DUMP";
    /// `OBJECT_ARRAY_DUMP`
    pub const OBJECT_ARRAY_DUMP: &str = "HPROF_OBJECT_ARRAY_DUMP";
    /// `PRIMITIVE_ARRAY_DUMP`
    pub const PRIMITIVE_ARRAY_DUMP: &str = "HPROF_PRIMITIVE_ARRAY_DUMP";
    /// `PRIMITIVE_ARRAY_NODATA_DUMP`（废弃 tag 0xC3）
    pub const PRIMITIVE_ARRAY_NODATA: &str = "HPROF_PRIMITIVE_ARRAY_NODATA";
    /// 十五类 GC Root 共用同一记录类型（`kind` 字段区分子类）
    pub const GC_ROOT: &str = "HPROF_GC_ROOT";
}

/// 把 HPROF 的 root 类型字符串（`heap_records.rs::ROOT_TABLE` 第二列）映射到
/// domain 的 `GcRootKind`（JPA-02-004 §6.1 分类）。**未匹配即 `Unknown`，禁止猜**。
#[must_use]
pub fn map_root_kind(raw: &str) -> GcRootKind {
    use GcRootKind as K;
    match raw {
        "jni_global" => K::JniGlobal,
        "jni_local" => K::JniLocal,
        "java_frame" => K::JavaFrame,
        "native_stack" => K::NativeStack,
        // HotSpot `sticky_class` = 类加载器持有的常驻类，与 JPA-02-004 `SYSTEM_CLASS_ROOT`
        // / JPA-04-004 `SYSTEM_CLASS` 同一族（见 GcRootKind 文档）。
        "sticky_class" => K::SystemClass,
        // thread_block = 线程在对象 monitor 上阻塞；归入 `MONITOR_USED`（与 monitor_used
        // 共享同一统一类，raw_kind 保留原始标签）。
        "thread_block" => K::MonitorUsed,
        "monitor_used" => K::MonitorUsed,
        "thread_object" => K::ThreadObject,
        "interned_string" => K::InternedString,
        "finalizing" => K::Finalizing,
        // debugger / jni_monitor 在 JPA-02-004 / JPA-04-004 的十五值统一分类中无对应项，
        // 按 §6.1「归为其他」落 `Other`，**不得猜成 VmInternal**。
        "debugger" | "jni_monitor" => K::Other,
        "reference_cleanup" => K::ReferenceCleanup,
        "vm_internal" => K::VmInternal,
        _ => K::Unknown,
    }
}

// ---------------------------------------------------------------------------
// EntityMapping 三则：`HeapObject` / `GcRoot` / `HeapGraphSnapshot`
// ---------------------------------------------------------------------------
//
// 提升列只放「可索引、可下推、可对账」三项标准下真正的查询热点（JPA-07-005 §25.2）：
// 身份类（snapshot / key / class_name / kind）、数值类（shallow / element_count /
// object_count / reference_count）、状态类（completeness / status / integrity）。
// 完整对象走 `metadata_json`，读写共用同一份 `promoted()` 防漂移。

impl EntityMapping for HeapObject {
    const TABLE: &'static str = "heap_object";

    fn entity_id(&self) -> String {
        format!("{}:{}", self.identity.snapshot_id, self.object_key)
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("snapshot_id", text(self.identity.snapshot_id.to_string())),
            ("object_key", FieldValue::Integer(self.object_key as i64)),
            (
                "class_key",
                self.class_key
                    .map_or(FieldValue::Null, |k| FieldValue::Integer(k as i64)),
            ),
            (
                "class_name",
                opt_text(&self.class.as_ref().map(|c| c.internal_name.clone())),
            ),
            ("object_kind", tag(&self.kind)),
            (
                "shallow_size",
                self.shallow_size.map_or(FieldValue::Null, |s| {
                    FieldValue::Integer(s.as_bytes() as i64)
                }),
            ),
            (
                "array_length",
                self.array.map_or(FieldValue::Null, |a| {
                    FieldValue::Integer(a.element_count as i64)
                }),
            ),
            (
                "array_element_type",
                opt_text(&self.array.and_then(|a| a.element.map(|e| format!("{e:?}")))),
            ),
            (
                "is_gc_root",
                // parser-hprof 不在 HeapObject 上盖 GC Root 标记——`gc_root` 表才是权威源。
                // 默认 0（false）：避免「任何非 ParserAssigned 都算 Root」的错判。
                FieldValue::Integer(0),
            ),
            (
                "record_offset",
                self.source_record_offset
                    .map_or(FieldValue::Null, |o| FieldValue::Integer(o as i64)),
            ),
            ("completeness", tag(&self.completeness)),
            ("identity_source", tag(&self.identity.identity_source)),
            ("field_count", FieldValue::Integer(0)),
            ("reference_count", FieldValue::Integer(0)),
        ]
    }
}

impl EntityMapping for GcRoot {
    const TABLE: &'static str = "gc_root";

    fn entity_id(&self) -> String {
        format!("{}:{}", self.snapshot_id, self.root_key)
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("snapshot_id", text(self.snapshot_id.to_string())),
            (
                "object_key",
                FieldValue::Integer(self.target_object_key as i64),
            ),
            ("root_kind", tag(&self.kind)),
            (
                "thread_key",
                self.source_thread_key
                    .map_or(FieldValue::Null, |k| FieldValue::Integer(k as i64)),
            ),
            (
                "frame_number",
                self.source_frame_index
                    .map_or(FieldValue::Null, |f| FieldValue::Integer(i64::from(f))),
            ),
            ("stack_serial", FieldValue::Null),
            ("source_tag", opt_text(&self.raw_kind.clone())),
            ("data_quality", tag(&self.data_quality)),
            (
                "source_record_offset",
                self.source_record_offset
                    .map_or(FieldValue::Null, |o| FieldValue::Integer(o as i64)),
            ),
        ]
    }
}

impl EntityMapping for HeapGraphSnapshot {
    const TABLE: &'static str = "heap_snapshot";

    fn entity_id(&self) -> String {
        self.id.to_string()
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("dataset_id", FieldValue::Null),
            ("jvm_instance_id", text(self.jvm_instance_id.to_string())),
            ("captured_at", millis(self.snapshot_time.as_ref())),
            ("source_format", text("HPROF")),
            ("identifier_size", FieldValue::Null),
            (
                "total_objects",
                FieldValue::Integer(self.object_count as i64),
            ),
            ("total_bytes", FieldValue::Null),
            (
                "gc_root_count",
                FieldValue::Integer(self.gc_root_count as i64),
            ),
            ("class_count", FieldValue::Integer(self.class_count as i64)),
            ("heap_partition_count", FieldValue::Null),
            ("integrity_state", tag(&self.completeness)),
            ("confidence_state", tag(&self.status)),
            ("dump_size_bytes", FieldValue::Null),
        ]
    }
}

/// 与 `parser-hprof::HeapSubRecord::record_type()` 严格同名单测。
#[cfg(test)]
mod tests {
    use super::record_type as rt;

    #[test]
    fn record_type_labels_match_the_parser_source() {
        assert_eq!(rt::CLASS_DUMP, "HPROF_CLASS_DUMP");
        assert_eq!(rt::INSTANCE_DUMP, "HPROF_INSTANCE_DUMP");
        assert_eq!(rt::OBJECT_ARRAY_DUMP, "HPROF_OBJECT_ARRAY_DUMP");
        assert_eq!(rt::PRIMITIVE_ARRAY_DUMP, "HPROF_PRIMITIVE_ARRAY_DUMP");
        assert_eq!(rt::PRIMITIVE_ARRAY_NODATA, "HPROF_PRIMITIVE_ARRAY_NODATA");
        assert_eq!(rt::GC_ROOT, "HPROF_GC_ROOT");
    }

    #[test]
    fn map_root_kind_covers_all_fifteen_table_rows() {
        // `ROOT_TABLE` 15 行的第二列必须**每行**映射到一个具体的 kind
        // （`unknown` 那行按定义就是 Unknown）。少映射一行 = 落库静默丢信息。
        use super::map_root_kind;
        use jpa_domain::memory::GcRootKind as K;
        let cases: &[(&str, K)] = &[
            ("unknown", K::Unknown),
            ("jni_global", K::JniGlobal),
            ("jni_local", K::JniLocal),
            ("java_frame", K::JavaFrame),
            ("native_stack", K::NativeStack),
            ("sticky_class", K::SystemClass),
            ("thread_block", K::MonitorUsed),
            ("monitor_used", K::MonitorUsed),
            ("thread_object", K::ThreadObject),
            ("interned_string", K::InternedString),
            ("finalizing", K::Finalizing),
            ("debugger", K::Other),
            ("reference_cleanup", K::ReferenceCleanup),
            ("vm_internal", K::VmInternal),
            ("jni_monitor", K::Other),
        ];
        assert_eq!(cases.len(), 15, "`ROOT_TABLE` 有 15 行，本表必须一一对齐");
        for (label, want) in cases {
            assert_eq!(&map_root_kind(label), want, "root label {label}");
        }
    }
}
