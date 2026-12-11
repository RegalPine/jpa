//! monitoring 域渲染器用例（C10 / D-338 自 `src/monitoring.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/monitoring.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`monitoring.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::monitor_service::{MonitorService, MonitorSource};
use jpa_report::*;
use std::path::Path;

/// 仓库根的录制夹具（本 crate 目录 = crates/application）。
fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .join("tests/fixtures/monitor/jdk21-fixture.json")
}

#[test]
fn json_envelope_uses_monitor_report_kind_and_command() {
    let svc = MonitorService::default();
    let report = svc
        .monitor_sample(&MonitorSource::Replay(fixture()), 99_999)
        .expect("录制夹具可回放");
    let text = MonitorReport::sample(&report).json();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["kind"], "jpa-monitor-report");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["command"], "sample");
    assert!(value["report"]["points"].is_array());
}

#[test]
fn markdown_puts_the_three_disclaimers_before_any_count() {
    let svc = MonitorService::default();
    let report = svc
        .monitor_sample(&MonitorSource::Replay(fixture()), 99_999)
        .expect("录制夹具可回放");
    let text = MonitorReport::sample(&report).markdown();
    let head = text.find("## 免责声明").expect("Markdown 必须有免责声明段");
    let first_count = text.find("采到点数").expect("Markdown 必须有计数段");
    assert!(head < first_count, "免责段必须前置于计数");
    for line in ["单次快照只给瞬时值", "未实测的 JDK 臂", "开销画像仅对本机"]
    {
        assert!(
            text.contains(line),
            "三条免责段应全部出现，缺「{line}」：\n{text}"
        );
    }
}

#[test]
fn watch_and_series_share_the_envelope_shape() {
    let svc = MonitorService::default();
    let watch = svc
        .monitor_watch(&MonitorSource::Replay(fixture()), 99_999, 1, 0, None)
        .expect("录制夹具可回放");
    let series = svc
        .monitor_series(&MonitorSource::Replay(fixture()), 99_999, 1, 0, None)
        .expect("录制夹具可回放");
    let watch_value: serde_json::Value =
        serde_json::from_str(&MonitorReport::watch(&watch).json()).unwrap();
    let series_value: serde_json::Value =
        serde_json::from_str(&MonitorReport::series(&series).json()).unwrap();
    assert_eq!(watch_value["command"], "watch");
    assert_eq!(series_value["command"], "series");
    assert!(series_value["report"]["series"].is_array());
}
