//! 能力画像行 → `capability_profile` 的映射（WP-P7-002，JPA-09-004 §16.4、JPA-ADR-008）。
//!
//! 与 [`super::metric`]、[`super::lock`]、[`super::diagnostic`] 同一形态，只有**一则**。
//! 它是 P7 入口偏差 **D-119** 挂在本 Stage 的那一笔：Stage 2 只交了「领域对象在本
//! Stage 新建」的三则映射，`capability_profile` 的写入方是 WP-P7-002 的探针，故映射
//! 随探针一起落（守护门槛 27 → **28**）。
//!
//! # 为什么一行是一项能力而不是一份档案
//!
//! Stage 1 的表里有 `capability_kind` 列，索引是 `(jvm_instance_id, capability_kind)`
//! （`migration.rs:630`）——「每实例一行」装不下 16 项，硬装就得把 kind 挤进
//! `metadata_json`，那正好废掉 §16.4 逐臂表唯一的查询入口。因此行粒度取
//! [`jpa_domain::capability::CapabilityProfileRow`]（= 一份档案的一项能力），
//! 主键 `profile_id#能力编码` 由领域层给定（见该类型文档）。
//!
//! # `support_grade` 列：写投影，不写字段（ADR-008 I1/I6）
//!
//! 计划 §0.2 冲突 3 的裁定是「支持度是 `(state, reason)` 的纯函数投影」，而本表**确实
//! 有一列** `support_grade`。两者不矛盾——这一列是**缓存**，其值只能由
//! [`jpa_domain::capability::CapabilityEntry::support_grade`] 现算得到：领域类型没有
//! `support_grade` 字段，也没有接受外部等级的构造函数，所以写侧不可能塞进一个与
//! `evidence_state`+`unavailable_reason` 不一致的值。I6 要求的「缓存与投影不一致即
//! 判红」因此必须在**列**上校而不是在对象里校（对象里根本存不下第二个值）：见
//! `tests/entity_store.rs::wp_p7_002_capability_profile_row_is_self_consistent` 与
//! 它的反证臂 `…_grade_column_that_disagrees_is_rejected`。
//!
//! # 三条落库纪律
//!
//! 1. **`probed_while_alive` 落 0/1 而不是省略**：`None` 与 `false` 是两件事——
//!    POC-02 实测「目标已退出后探测到的能力」不得被读成目标的固有能力（ADR-003 D5）。
//!    布尔走 `Integer` 是既有表的一致做法（`storage::metadata::FieldValue` 无布尔变体）。
//! 2. **`observed_pid` 落 INTEGER 且可空**：未定位到进程时落 NULL，落 `0` 会被
//!    `WHERE observed_pid = 0` 读成一个真实存在过的进程（与 [`super::diagnostic`] 同条）。
//! 3. **`evidence_ref` 存证据摘要而不是外部引用**：能力结论的证据就是一段命令输出
//!    摘要，没有独立产物行可指。它与 `probe_method` 成对提升，才能在不解
//!    `metadata_json` 的前提下复核「这条结论从哪来」（migration.rs 的列注释把
//!    `probe_source` 举例为 ps/jps/libattach，那是**发现**通道；本表行是**探测**通道，
//!    两者的分工登记为 **D-167**）。

use jpa_domain::capability::CapabilityProfileRow;
use jpa_storage::FieldValue;

use super::{millis, opt_tag, opt_text, tag, text, EntityMapping};

impl EntityMapping for CapabilityProfileRow {
    const TABLE: &'static str = "capability_profile";

    fn entity_id(&self) -> String {
        self.row_id_for()
    }

    /// `capability_kind` 写**能力编码**而不是 serde 标签：`CapabilityKind::code()`
    /// 是 POC-02 与 §16.4 逐臂表在用的稳定码（如 `JCMD_DIAGNOSTIC_COMMANDS`），
    /// 而 serde 名会少一个 `S`。报告侧按码对账，换成标签就会两条通道各查各的。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("profile_id", text(self.profile_id.clone())),
            (
                "jvm_instance_id",
                opt_text(&self.jvm_instance_id.as_ref().map(ToString::to_string)),
            ),
            (
                "observed_pid",
                self.observed_pid
                    .map_or(FieldValue::Null, |pid| FieldValue::Integer(i64::from(pid))),
            ),
            ("capability_kind", text(self.entry.kind.code())),
            // 承重列：证据强度与不可得原因（ADR-003 D3/D6）。§16.4 的七态标签
            // 由这两列派生，故不入列——入了就是第三套真相。
            ("evidence_state", tag(&self.entry.state)),
            ("unavailable_reason", opt_tag(&self.entry.reason)),
            // 投影缓存列：只能现算，写侧没有第二条路径（见文件头 I1/I6 段）。
            ("support_grade", tag(&self.support_grade())),
            ("probe_method", text(self.entry.method.clone())),
            ("probe_source", tag(&self.entry.source)),
            ("evidence_ref", text(self.entry.evidence.clone())),
            ("probed_at", millis(self.entry.probed_at.as_ref())),
            (
                "probed_while_alive",
                FieldValue::Integer(i64::from(u8::from(self.entry.probed_while_alive))),
            ),
        ]
    }
}
