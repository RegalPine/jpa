//! 对外契约面（计划 §Test Plan「假 bridge，CI 无 JDK 也必须全绿」）。
//!
//! 与 `src/adapter.rs` 的单测分界：单测在 crate 内部，能碰 `pub(crate)` 助手，
//! 断的是装配逻辑；本文件只许用 `pub` 出口，断的是**别 crate 拿到的那个形状**。
//! 只有这里能证明的三件事：
//!
//! 1. [`jpa_collector_core::contract::Collector`] 经 `Arc<dyn Collector>` 注册进
//!    [`jpa_collector_core::contract::AdapterRegistry`] 后可被 Stage 9 的 CLI 取回
//!    ——trait 对象安全一旦在某次改动中丢失（加泛型方法、加 `Self: Sized` 约束），
//!    单测照样绿（它们调的是具体类型），只有这里会红。
//! 2. 交回的点带**真实 ObjectName**（计划 §Stage 4 第 5 条），而不是聚合名或占位符。
//! 3. 背压丢弃在契约层就非结论性：`CollectionResult.dropped` 与 `completeness`
//!    必须同时说话（真 JVM 冒烟实测到过「丢弃 64 条而披露 0 条」的形状）。

use jpa_collector_core::budget::OnlineBudget;
use jpa_collector_core::contract::{
    AdapterId, AdapterRegistry, CollectionRequest, CollectionScope, CollectionTarget, Collector,
    Preflight,
};
use jpa_collector_core::json::{json, Value};
use jpa_collector_core::protocol::{self, BridgeRequest, BridgeResponse};
use jpa_collector_jmx::adapter::{BridgeFactory, FnFactory, JmxAdapter, JmxConfig};
use jpa_collector_jmx::bridge::operation;
use jpa_collector_jmx::bridge::BridgeTransport;
use jpa_domain::diagnostic::CancelReason;
use jpa_domain::metric::MetricSemanticType;
use jpa_kernel::{JvmInstanceId, QualityState, Timestamp};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const TARGET_PID: u32 = 4242;
const STARTED_AT_MS: i64 = 1_700_000_000_000;

fn info_payload() -> Value {
    json!({
        "bridge_major": 21,
        "bridge_version": env!("CARGO_PKG_VERSION"),
        "protocol_version": protocol::PROTOCOL_VERSION,
        "target_jvm_version": "21.0.13+11",
        "target_pid": TARGET_PID,
        "target_started_at_ms": STARTED_AT_MS
    })
}

/// 一台「所有请求都规规矩矩回答」的假桥：只回答 `Runtime` 与 `Memory` 两族，
/// 其余对象回空 attributes——空表按 `§13.3` 是缺口而不是成功。
fn well_behaved() -> Arc<dyn BridgeFactory> {
    Arc::new(FnFactory(move |_pid: u32| {
        Ok(Box::new(
            |request: &BridgeRequest| -> Result<BridgeResponse, jpa_kernel::JpaError> {
                let result = match request.operation.as_str() {
                    operation::GET_INFO => info_payload(),
                    operation::READ_ATTRIBUTES => {
                        let name = request
                            .payload
                            .get("object_name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        match name {
                            "java.lang:type=Runtime" => json!({
                                "object_name": name,
                                "attributes": {
                                    "Uptime": {"state": "value",
                                               "value": Timestamp::now().unix_millis()
                                                          .unwrap_or(0)
                                                          .saturating_sub(STARTED_AT_MS)},
                                    "Name": {"state": "value", "value": "4242@host"}
                                }
                            }),
                            "java.lang:type=Memory" => json!({
                                "object_name": name,
                                "attributes": {
                                    "HeapMemoryUsage": {"state": "value", "value": {
                                        "init": 1_024, "used": 2_048,
                                        "committed": 4_096, "max": 8_192}},
                                    "NonHeapMemoryUsage": {"state": "value", "value": {
                                        "init": 0, "used": 512,
                                        "committed": 1_024, "max": -1}},
                                    "ObjectPendingFinalizationCount": {"state": "value", "value": 0}
                                }
                            }),
                            _ => json!({"object_name": name, "attributes": {}}),
                        }
                    }
                    operation::SHUTDOWN => json!({"closed": true}),
                    other => {
                        return Err(jpa_kernel::JpaError::invalid_input(format!(
                            "假桥没有 {other} 的录制"
                        )))
                    }
                };
                Ok(protocol::ok_response(request, result))
            },
        ) as Box<dyn BridgeTransport + Send>)
    }))
}

fn request(scope: CollectionScope) -> CollectionRequest {
    CollectionRequest::new(
        "it-1",
        AdapterId::JMX,
        CollectionTarget::verified(TARGET_PID, JvmInstanceId::new()),
        scope,
        OnlineBudget::default(),
    )
    .expect("非空 request_id")
}

/// 经注册表取回的适配器必须能跑完一个会话并交出带真实来源的点。
#[test]
fn the_adapter_is_usable_through_the_registry_as_a_trait_object() {
    let mut registry = AdapterRegistry::new();
    registry
        .register(Arc::new(JmxAdapter::new(
            well_behaved(),
            JmxConfig::default(),
        )))
        .expect("首次注册");
    let collector: Arc<dyn Collector> = registry.get(AdapterId::JMX).expect("注册身份必须查得到");
    assert_eq!(collector.adapter(), AdapterId::JMX);

    let handle = collector
        .start(&request(CollectionScope::Metrics(Vec::new())))
        .expect("握手成功");
    let mut polled = 0_usize;
    for _ in 0..4 {
        if let jpa_collector_core::contract::PollOutcome::Ready(batch) =
            collector.poll(&handle).expect("可读")
        {
            polled += batch.points.len();
        }
    }
    let stopped = collector.stop(&handle).expect("停止交结果");
    assert!(
        !stopped.points.is_empty(),
        "一轮都没采到点：契约面等于没接上"
    );
    // 累计台账与增量之和的关系由单测钉；这里只钉「polled 过就不能是空会话」。
    assert!(polled > 0, "poll 交回的增量必须非空");
    for point in &stopped.points {
        // 计划 §Stage 4 第 5 条：provenance 的来源写真实 ObjectName。假桥只回答了
        // 这两族，出现任何别的名字都说明来源是从聚合名或规则表倒推的。
        let source = point
            .provenance
            .source
            .as_ref()
            .expect("点必须带来源元信息");
        assert!(
            source.display_name == "java.lang:type=Runtime"
                || source.display_name == "java.lang:type=Memory",
            "来源写了非真实 ObjectName：{}",
            source.display_name
        );
        assert!(
            !point.attributes.contains_key("mbean")
                || point.attributes["mbean"] == source.display_name,
            "`mbean` 属性与 provenance 来源分叉：{:?}",
            point.attributes
        );
    }
    assert_eq!(registry.len(), 1, "注册表不得被一次会话改动");
}

/// 重复注册必须判错并在消息里点名身份（Stage 9 的组合根靠这条挡住双份适配器）。
#[test]
fn a_second_registration_of_the_same_adapter_is_refused_by_name() {
    let mut registry = AdapterRegistry::new();
    let factory = well_behaved();
    registry
        .register(Arc::new(JmxAdapter::new(
            Arc::clone(&factory),
            JmxConfig::default(),
        )))
        .expect("首次注册");
    let error = registry
        .register(Arc::new(JmxAdapter::new(factory, JmxConfig::default())))
        .expect_err("同一身份不得注册两次");
    assert!(
        error.to_string().contains("jmx"),
        "拒绝理由要点名冲突身份：{error}"
    );
}

/// 预检是零副作用的询问：不起桥、不占会话。
#[test]
fn preflight_refuses_without_touching_the_bridge() {
    let opens = Arc::new(AtomicUsize::new(0));
    let counting = Arc::new(FnFactory({
        let opens = Arc::clone(&opens);
        move |_pid: u32| {
            opens.fetch_add(1, Ordering::SeqCst);
            Err(jpa_kernel::JpaError::invalid_input("不该被调用"))
        }
    }));
    let adapter = JmxAdapter::new(counting, JmxConfig::default());

    // 适配器身份不符 ⇒ 直接 Err（不是 Unavailable：那是「请求写错了」）。
    let mut foreign = request(CollectionScope::Metrics(Vec::new()));
    foreign.adapter = AdapterId::JFR;
    assert!(adapter.preflight(&foreign).is_err(), "身份不符必须报错");

    // 目标身份未过二次校验 ⇒ Unavailable 且不带任何副作用。
    let mut unverified = request(CollectionScope::Metrics(Vec::new()));
    unverified.target = CollectionTarget::unverified(TARGET_PID);
    match adapter.preflight(&unverified).expect("预检本身不失败") {
        Preflight::Unavailable(grade, reason) => {
            assert!(
                reason.contains("身份"),
                "拒绝理由要说清是身份没过：{reason}"
            );
            assert_eq!(grade.label(), "NOT_DETECTED");
        }
        other => panic!("身份未校验却通过预检：{other:?}"),
    }
    assert_eq!(opens.load(Ordering::SeqCst), 0, "预检不得开桥");
    assert_eq!(adapter.active_sessions(), 0, "预检不得占会话");
}

/// 范围限定要落在「少发请求」上，而不是落在「发了但丢掉结果」上。
#[test]
fn the_scope_reaches_the_wire_and_not_just_the_result() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&seen);
    let factory: Arc<dyn BridgeFactory> = Arc::new(FnFactory(move |_pid: u32| {
        let recorded = Arc::clone(&recorded);
        Ok(Box::new(
            move |request: &BridgeRequest| -> Result<BridgeResponse, jpa_kernel::JpaError> {
                if request.operation == operation::READ_ATTRIBUTES {
                    if let Some(name) = request.payload.get("object_name").and_then(Value::as_str) {
                        recorded
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(name.to_string());
                    }
                }
                let result = match request.operation.as_str() {
                    operation::GET_INFO => info_payload(),
                    operation::READ_ATTRIBUTES => json!({
                        "object_name": request
                            .payload
                            .get("object_name")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                        "attributes": {}
                    }),
                    _ => json!({"closed": true}),
                };
                Ok(protocol::ok_response(request, result))
            },
        ) as Box<dyn BridgeTransport + Send>)
    }));
    let adapter = JmxAdapter::new(factory, JmxConfig::default());
    let handle = adapter
        .start(&request(CollectionScope::Metrics(vec![
            MetricSemanticType::HeapUsage,
        ])))
        .expect("握手成功");
    let _ = adapter.poll(&handle);
    let observed: Vec<String> = seen
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert!(
        observed.iter().any(|name| name == "java.lang:type=Memory"),
        "只要堆用量，Memory 族仍该发：{observed:?}"
    );
    assert!(
        !observed
            .iter()
            .any(|name| name.contains("GarbageCollector") || name.contains("BufferPool")),
        "范围之外的族被发了请求（scope 只在结果侧过滤等于没过滤）：{observed:?}"
    );
    adapter.cancel(&handle, CancelReason::UserRequested).ok();
}

/// 取消之后既不能停、也不能再取产物——同一次采集不得既有取消又有产物。
#[test]
fn a_cancelled_session_leaves_nothing_behind() {
    let adapter = JmxAdapter::new(well_behaved(), JmxConfig::default());
    let handle = adapter
        .start(&request(CollectionScope::Metrics(Vec::new())))
        .expect("握手成功");
    assert_eq!(adapter.active_sessions(), 1);
    adapter
        .cancel(&handle, CancelReason::BudgetExceeded)
        .expect("取消首次必成");
    assert_eq!(adapter.active_sessions(), 0, "取消必须出册");
    assert!(
        adapter.stop(&handle).is_err(),
        "取消后再 stop 会交出第二份产物"
    );
    adapter
        .cancel(&handle, CancelReason::BudgetExceeded)
        .expect("重复取消不是错误");
    // 取消后的句柄再 poll 只能得到 Pending：`IdentityChanged` 会把一次预算截断
    // 读成「目标换了」，而 `Err` 会让上层把已知的取消当成桥故障重试。
    assert_eq!(
        format!("{:?}", adapter.poll(&handle).expect("已出册的句柄不报错")),
        "Pending"
    );
}

/// 丢弃与它的披露必须一起过契约边界。
///
/// 真 JVM 首跑实测到相反的形状：`dropped.points=64` 而 `completeness.reasons` 为空，
/// 于是只看完整度的报告把一条被背压采稀的曲线当成全量。单测钉的是「哪个组被挡」，
/// 本例钉的是「只要总账非零，出口就不能是结论性完整」。
#[test]
fn drops_and_their_disclosure_arrive_together() {
    let adapter = JmxAdapter::new(well_behaved(), JmxConfig::default());
    let handle = adapter
        .start(&request(CollectionScope::Metrics(Vec::new())))
        .expect("握手成功");
    let mut saw_drop = false;
    for _ in 0..3 {
        if let jpa_collector_core::contract::PollOutcome::Ready(batch) =
            adapter.poll(&handle).expect("可读")
        {
            if batch.dropped.points == 0 {
                continue;
            }
            saw_drop = true;
            assert!(
                !batch.completeness.completeness.is_conclusive(),
                "有主动丢弃却读成完整：{:?}",
                batch.completeness
            );
            assert!(
                batch
                    .completeness
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("主动丢弃")),
                "丢弃只住在数字里：{:?}",
                batch.completeness.reasons
            );
        }
    }
    assert!(
        saw_drop,
        "并发预算（默认 4）小于定时组数（8），三轮里一次都没挡下东西——闸门没接上预算"
    );
    let stopped = adapter.stop(&handle).expect("停止交结果");
    if stopped.dropped.points > 0 {
        assert!(
            !stopped.completeness.completeness.is_conclusive(),
            "累计产物有丢弃却读成完整：{:?}",
            stopped.completeness
        );
    }
}

/// 证据质量在契约层可见：观测到的点是 OBSERVED，被推断的是 INFERRED。
#[test]
fn point_quality_survives_the_public_boundary() {
    let adapter = JmxAdapter::new(well_behaved(), JmxConfig::default());
    let handle = adapter
        .start(&request(CollectionScope::Metrics(Vec::new())))
        .expect("握手成功");
    let mut fresh = 0_usize;
    let mut replayed = 0_usize;
    for _ in 0..3 {
        if let jpa_collector_core::contract::PollOutcome::Ready(batch) =
            adapter.poll(&handle).expect("可读")
        {
            for point in &batch.points {
                match point.quality {
                    QualityState::Observed => fresh += 1,
                    QualityState::Inferred => replayed += 1,
                    other => panic!("JMX 直读的点只能这两态，收到 {other:?}"),
                }
            }
        }
    }
    assert!(fresh > 0, "一轮都没产出 OBSERVED 的点");
    let stopped = adapter.stop(&handle).expect("停止交结果");
    // 累计台账里不该有陈旧重发（§13.4 的重发是一次新的展示事件，不是新的观测）。
    assert!(
        stopped
            .points
            .iter()
            .all(|point| point.quality == QualityState::Observed),
        "陈旧重发进了累计台账：聚合会数两遍（此前 Inferred={replayed}）"
    );
}
