//! 测试夹具：把 `domain::memory` 的 HeapObject/ObjectReference/GcRoot 快速造出来。
//!
//! `analysis-memory` 的集成测试只关心 objKey 与 strength，不测身份/溯源/版本；
//! 因此 helper 一律用 `::new()`/`::observed()` 默认参数 + 覆盖 objKey/strength/kind 三档。

#![allow(dead_code)]

use jpa_domain::memory::{
    ArrayElementRef, FieldRef, GcRoot, GcRootKind, HeapObject, ObjectKind, ObjectReference,
    ReferenceKind, ReferenceStrength,
};
use jpa_domain::{
    GraphSnapshotId, HeapSnapshotId, JvmInstanceId, ObjectRefId, ObjectReferenceId,
};
use jpa_domain::memory::GcRootId as _; // 让 GcRootId 的 `new` 可见
use jpa_kernel::Provenance;

/// 共享的"快照三元组"——`jvm` 与 `heap` 全部测试内复用；`graph` 每个用例可以不同。
pub struct SnapshotCtx {
    pub jvm: JvmInstanceId,
    pub heap: HeapSnapshotId,
    pub graph: GraphSnapshotId,
}

impl SnapshotCtx {
    pub fn new() -> Self {
        Self {
            jvm: JvmInstanceId::new(),
            heap: HeapSnapshotId::new(),
            graph: GraphSnapshotId::new(),
        }
    }
}

impl Default for SnapshotCtx {
    fn default() -> Self {
        Self::new()
    }
}

/// 造一个 HeapObject；只填 `object_key` 与 `kind`，其他保持默认。
/// `shallow_bytes` = `None` 时不设浅大小（区别于 0，见 domain §17.7）。
pub fn object(ctx: &SnapshotCtx, object_key: u64, kind: ObjectKind, shallow_bytes: Option<u64>) -> HeapObject {
    let mut obj = HeapObject::new(
        jpa_domain::memory::ObjectIdentity::new(
            ctx.jvm,
            ctx.heap,
            ObjectRefId::new(),
        ),
        object_key,
        kind,
    );
    if let Some(bytes) = shallow_bytes {
        obj.shallow_size = Some(jpa_kernel::DataSize::from_bytes(bytes));
    }
    obj
}

/// 造一条对象引用边；只填 source/target/strength，其他默认。
pub fn reference(
    ctx: &SnapshotCtx,
    edge_key: u64,
    source_key: u64,
    target_key: u64,
    strength: ReferenceStrength,
) -> ObjectReference {
    let mut r = ObjectReference::observed(
        ObjectReferenceId::new(),
        edge_key,
        ctx.heap,
        ctx.graph,
        ObjectRefId::new(),
        ObjectRefId::new(),
        ReferenceKind::InstanceField,
        jpa_domain::memory::GraphReferenceType::Field,
        Provenance::unknown(),
    );
    r.source_key = source_key;
    r.target_key = target_key;
    r.strength = strength;
    r.field = Some(FieldRef::new(0, 0, "value"));
    r.array_element = Option::<ArrayElementRef>::None;
    r
}

/// 造一个 GC Root；只填 target_object_key 与 kind，其他默认。
pub fn root(
    ctx: &SnapshotCtx,
    root_key: u64,
    target_object_key: u64,
    kind: GcRootKind,
) -> GcRoot {
    GcRoot::new(
        jpa_domain::GcRootId::new(),
        root_key,
        ctx.heap,
        ctx.graph,
        ObjectRefId::new(),
        target_object_key,
        kind,
    )
}
