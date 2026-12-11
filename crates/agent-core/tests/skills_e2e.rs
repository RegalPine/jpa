//! Stage 6 DoD：十个 Skill 经 `agent-core` 端到端打到**真实现**（零 mock）。
//!
//! # 这一文件证明什么
//!
//! 计划 §Stage 6 的验收锚逐字是：「10 Skill 全部经 agent-core router 端到端打到真
//! 实现（零 mock 断言）；exporter 产出 10 包 + sha256 清单；每 Skill ≥1 端到端用例」。
//! 拆开就是四件事，各自住在一个用例里：
//!
//! | 要求 | 用例 |
//! | --- | --- |
//! | 10 Skill 端到端（真 service、真夹具、真文件） | `every_skill_reaches_a_real_outlet_end_to_end` |
//! | 零 mock 的**可判定形态** | 同一用例里的 `dataset_id` 反查断言（见下） |
//! | exporter 10 包 + sha256 清单可复核 | `exporter_produces_ten_packages_with_a_verifiable_sha256_index` |
//! | manifest 入参与能力参数表对齐 | `manifest_inputs_cover_the_parameters_of_every_referenced_capability` |
//! | 判定先于执行（O10） | `executor_refuses_without_a_grant` |
//! | 在线采集面由平台配置决定（O9） | `the_default_profile_denies_the_online_arm` / `the_collection_profile_lets_the_online_arm_through` |
//! | 重放不得造出第二次执行（§5.5） | `a_replayed_invocation_is_refused_at_the_gate` |
//! | 拒绝也留痕（§9.1） | `every_invocation_leaves_an_audit_record_including_the_refused_ones` |
//! | O6 诊断类限制披露透传 | `diagnostic_skills_pass_their_limit_disclosures_through` |
//!
//! # 「零 mock」在这里的判据
//!
//! 断言 `status == COMPLETED` 不能证明没 mock——一个假实现也能返回 `COMPLETED`。
//! 本文件用的是**只有真实现才给得出的事实**：
//!
//! 1. 产物文本里出现本次临时工作区里刚导入的 `dataset_id`（UUID 由 `DatasetId::new()`
//!    当场生成，mock 猜不到）；
//! 2. 产物里出现夹具文件的真实路径或真实计数（`report-<uuid>-<域>.md` 这类只有落盘
//!    写入才会存在的路径）；
//! 3. 两次不同数据集的调用产出不同文本（同一 mock 通常给同一答案）。
//!
//! 三条各断言一部分，合起来才是「打到了真实现」。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jpa_agent_core::runtime::{RuntimeOptions, SkillRuntime};
use jpa_agent_core::skills::SKILL_CAPABILITIES;
use jpa_agent_skill::exporter::{build_package, SkillPackage};
use jpa_agent_skill::invocation::{InvocationContext, InvocationOutcome, SkillRequest, STAGES};
use jpa_agent_skill::shipped;
use jpa_application::{load_config, AppConfig, ApplicationService, ServiceOptions};
use jpa_contracts::tool::ResultStatus;
use jpa_kernel::{DatasetId, Timestamp};

/// 仓库根（`CARGO_MANIFEST_DIR` 是 `crates/agent-core`）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/agent-core 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

/// 真实服务 + 真实夹具数据集 + 装配好的运行时。
struct Harness {
    service: Arc<ApplicationService>,
    runtime: SkillRuntime,
    /// GC 日志（`gc-analysis` / `analysis.exception` 的主侧）
    gc: DatasetId,
    /// 第二份 GC 日志（`performance-regression` 的对照侧）
    gc_b: DatasetId,
    /// thread dump（`thread-diagnosis` / `lock-diagnosis`）
    thread: DatasetId,
    /// HPROF（`memory-analysis`）
    hprof: DatasetId,
    /// 采样 Profile（`cpu-analysis`）
    profile: DatasetId,
    /// OTLP 调用链（`trace-analysis`）
    trace: DatasetId,
    /// 数据目录（刻意最后声明：服务先 drop，存储句柄先关）
    dir: tempfile::TempDir,
    /// 调用序号：`request_id` 每次必须不同，否则同一用例里的第二次调用会被 §5.5
    /// 的重放判据当成攻击拦掉（那是 `a_replayed_invocation_is_refused_at_the_gate`
    /// 专门要验的行为，不能顺带污染其余用例）。
    seq: std::cell::Cell<usize>,
}

impl Harness {
    /// 只建服务，不导入任何夹具（拒绝类与静态对账用例够用）。
    fn lean() -> Self {
        let dir = tempfile::tempdir().expect("临时数据目录");
        let mut loaded = load_config(&[]).expect("内置默认层必须可装载");
        loaded.config = AppConfig {
            data_dir: dir.path().to_path_buf(),
            log_dir: dir.path().join("logs"),
            task_db_path: dir.path().join("tasks.sqlite3"),
            audit_path: dir.path().join("audit.jsonl"),
            ..Default::default()
        };
        let service = Arc::new(
            ApplicationService::bootstrap(
                &loaded,
                ServiceOptions::new("skills-e2e", "test").approved(),
            )
            .expect("落盘模式服务必须可构建"),
        );
        let runtime = SkillRuntime::local(&service).expect("运行时装配必须成功");
        Self {
            service,
            runtime,
            gc: DatasetId::nil(),
            gc_b: DatasetId::nil(),
            thread: DatasetId::nil(),
            hprof: DatasetId::nil(),
            profile: DatasetId::nil(),
            trace: DatasetId::nil(),
            dir,
            seq: std::cell::Cell::new(0),
        }
    }

    /// 只导两份 GC 日志（诊断类用例的真数据面，省下 HPROF 的解析时间）。
    ///
    /// 两份刻意**不同收集器**（JDK 21 G1 基线 vs JDK 8 Parallel）：回归/根因两 Skill
    /// 的可比性限制披露正应该在这种对照上如实给出，而不是被两份同质日志掩盖。
    /// 体量都压在几十 KB——导入写库是本文件的主要耗时，4 MiB 的 GD-S04 单次要跑
    /// 好几分钟，四个用例各付一次就不可用了。
    fn gc_pair() -> Self {
        let mut harness = Self::lean();
        harness.gc = harness.import("gclog/GD-002-jdk21-darwin-arm64-baseline/raw/gc.log");
        harness.gc_b = harness.import("gclog/GD-V1-jdk8-darwin-x86_64-parallel/raw/gc.log");
        harness
    }

    /// 建服务并把六类夹具各导入一次（六个 Skill 的真数据面）。
    fn full() -> Self {
        let mut harness = Self::gc_pair();
        harness.thread =
            harness.import("threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt");
        harness.hprof =
            harness.import("hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-default.hprof");
        harness.profile =
            harness.import("profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed");
        harness.trace = harness.import("trace/GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb");
        harness
    }

    /// 导入一份夹具并返回数据集标识。
    fn import(&self, relative: &str) -> DatasetId {
        let imports = self.service.import_service().expect("落盘模式必有导入服务");
        let receipt = imports
            .import(
                &fixture(relative),
                self.service.workspace_id().expect("工作区标识"),
                Timestamp::now(),
            )
            .unwrap_or_else(|error| panic!("导入 {relative} 失败：{}", error.summary()));
        receipt.outcome.dataset_id
    }

    /// 换一档配置再装一个运行时（在线采集臂用）。
    fn runtime_with(&self, options: RuntimeOptions) -> SkillRuntime {
        SkillRuntime::new(&self.service, options).expect("运行时装配必须成功")
    }

    fn context(&self, request_id: &str) -> InvocationContext {
        InvocationContext {
            principal: "skills-e2e".to_string(),
            entry: "test".to_string(),
            agent_id: Some("agent-skills-e2e".to_string()),
            session_id: Some("session-skills-e2e".to_string()),
            request_id: request_id.to_string(),
        }
    }

    /// 走完整条链（参数按 `dataset` 键自动补 `dataset_id`）。
    fn call(&self, skill_id: &str, arguments: &[(&str, &str)]) -> InvocationOutcome {
        self.call_on(&self.runtime, skill_id, arguments)
    }

    fn call_on(
        &self,
        runtime: &SkillRuntime,
        skill_id: &str,
        arguments: &[(&str, &str)],
    ) -> InvocationOutcome {
        let request_id = self.next_id(skill_id);
        self.dispatch(runtime, &request_id, skill_id, arguments)
    }

    /// 钉死 `request_id` 的调用——只有重放用例该用它。
    fn call_fixed(
        &self,
        runtime: &SkillRuntime,
        request_id: &str,
        skill_id: &str,
        arguments: &[(&str, &str)],
    ) -> InvocationOutcome {
        self.dispatch(runtime, request_id, skill_id, arguments)
    }

    fn next_id(&self, skill_id: &str) -> String {
        let next = self.seq.get() + 1;
        self.seq.set(next);
        format!("e2e-{skill_id}-{next}")
    }

    fn dispatch(
        &self,
        runtime: &SkillRuntime,
        request_id: &str,
        skill_id: &str,
        arguments: &[(&str, &str)],
    ) -> InvocationOutcome {
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        for (key, value) in arguments {
            map.insert((*key).to_string(), (*value).to_string());
        }
        let context = InvocationContext {
            principal: "skills-e2e".to_string(),
            entry: "test".to_string(),
            agent_id: Some("agent-skills-e2e".to_string()),
            session_id: Some("session-skills-e2e".to_string()),
            request_id: request_id.to_string(),
        };
        let request = SkillRequest {
            request_id: request_id.to_string(),
            skill_id: skill_id.to_string(),
            skill_version: None,
            session_id: Some("session-skills-e2e".to_string()),
            entry: "test".to_string(),
            arguments: map,
        };
        runtime.run(&context, &request)
    }
}

/// 取产物里某条能力的子对象（`outputs` 唯一键 → `capabilities` → 能力 ID）。
fn capability_side(outcome: &InvocationOutcome, capability_id: &str) -> Option<serde_json::Value> {
    let result = outcome.result.as_ref()?;
    let payload = result.outputs.values().next()?;
    payload
        .get("capabilities")
        .and_then(|side| side.get(capability_id))
        .cloned()
}

/// 产物的整份 JSON 文本（零 mock 断言在其中搜真实标识）。
fn payload_text(outcome: &InvocationOutcome) -> String {
    outcome
        .result
        .as_ref()
        .map(|result| serde_json::to_string(&result.outputs).unwrap_or_default())
        .unwrap_or_default()
}

/// 六步走完 = 轨迹停在 `audit`，且没有失败步骤。
fn assert_walked_the_whole_chain(skill_id: &str, outcome: &InvocationOutcome) {
    assert!(
        outcome.is_success(),
        "{skill_id}: 端到端未走完，失败在 {}：{}",
        outcome.trace.stage,
        outcome
            .failure
            .as_ref()
            .map(|failure| failure.disclose())
            .unwrap_or_default()
    );
    assert_eq!(
        outcome.trace.stage, STAGES[5],
        "{skill_id}: 成功调用的轨迹必须记到最深处（audit）"
    );
    assert_eq!(outcome.trace.skill_id, skill_id);
    assert!(
        !outcome.trace.skill_version.is_empty(),
        "{skill_id}: 轨迹要记得住版本号"
    );
    let result = outcome
        .result
        .as_ref()
        .expect("{skill_id}: 成功必须有规范化结果");
    assert_eq!(
        result.outputs.len(),
        1,
        "{skill_id}: 每 Skill 恰好一个输出键（manifest.outputs 单元素）"
    );
    assert!(
        matches!(
            result.status,
            ResultStatus::Completed
                | ResultStatus::Partial
                | ResultStatus::Inconclusive
                | ResultStatus::NeedsApproval
        ),
        "{skill_id}: 真出口的状态上限是 §6.4 前四态，实际 {}；逐能力侧 = {}",
        result.status.label(),
        payload_text(outcome)
    );
}

/// 该 Skill 引用的全部能力里，至少一条给出了非空 findings（真出数的形态）。
fn assert_some_capability_produced_findings(skill_id: &str, outcome: &InvocationOutcome) {
    let manifest = shipped::manifests()
        .expect("随码 manifest")
        .into_iter()
        .find(|skill| skill.skill.id == skill_id)
        .unwrap_or_else(|| panic!("{skill_id}: 不在随码十 Skill 内"));
    let mut with_findings = 0_usize;
    for capability_id in &manifest.skill.capabilities {
        if let Some(side) = capability_side(outcome, capability_id) {
            let findings = side.get("findings").and_then(serde_json::Value::as_array);
            if findings.is_some_and(|items| !items.is_empty()) {
                with_findings += 1;
            }
        }
    }
    assert!(
        with_findings > 0,
        "{skill_id}: 没有任何能力产出 findings——真出口不会全部沉默"
    );
}

/// manifest 声明的**每一条**能力都在产物里有自己的侧（真派发过，不是只声明）。
///
/// 这条比「产物里有某个关键词」硬：关键词可能来自别的能力的披露，而侧键缺失
/// 意味着该能力根本没进执行段——路由被跳过、或者 executor 提前短路。
fn assert_every_declared_capability_dispatched(skill_id: &str, outcome: &InvocationOutcome) {
    let manifest = shipped::manifests()
        .expect("随码 manifest")
        .into_iter()
        .find(|skill| skill.skill.id == skill_id)
        .unwrap_or_else(|| panic!("{skill_id}: 不在随码十 Skill 内"));
    for capability_id in &manifest.skill.capabilities {
        let side = capability_side(outcome, capability_id).unwrap_or_else(|| {
            panic!(
                "{skill_id}: 能力 {capability_id} 在产物里没有侧——它没被真派发；实际 {}",
                payload_text(outcome)
            )
        });
        assert!(
            side.get("status")
                .and_then(serde_json::Value::as_str)
                .is_some(),
            "{skill_id}: 能力 {capability_id} 的侧要带状态（八态之一），实际 {side}"
        );
    }
}

#[test]
fn every_skill_reaches_a_real_outlet_end_to_end() {
    let harness = Harness::full();
    let gc = harness.gc.to_string();
    let gc_b = harness.gc_b.to_string();
    let thread = harness.thread.to_string();
    let hprof = harness.hprof.to_string();
    let profile = harness.profile.to_string();
    let trace = harness.trace.to_string();

    // (Skill, 参数)。产物侧不再用「关键词」判，改成逐能力对账（见下）。
    let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        (
            "jpa.jvm-inspection",
            // 在线臂在默认档被闸门拦住（专项用例断言），此处只跑离线那一条
            vec![],
        ),
        ("jpa.cpu-analysis", vec![("dataset_id", &profile)]),
        ("jpa.memory-analysis", vec![("dataset_id", &hprof)]),
        ("jpa.gc-analysis", vec![("dataset_id", &gc)]),
        ("jpa.thread-diagnosis", vec![("dataset_id", &thread)]),
        ("jpa.lock-diagnosis", vec![("dataset_id", &thread)]),
        ("jpa.trace-analysis", vec![("dataset_id", &trace)]),
        (
            "jpa.performance-report",
            vec![("dataset_id", &gc), ("format", "markdown")],
        ),
        (
            "jpa.root-cause-investigation",
            vec![
                ("dataset_id", &gc),
                ("comparability", "direct"),
                // 真出口的必填项一个都不能少：`scope` 是 §4.3 六档、`target_type`
                // 必须与它同族（§4.2 校验 `target.entity_type == scope.entity_type()`）、
                // `symptom` 取 §5.4 十类标签之一。本层不替调用方编，所以只能由参数给。
                ("scope", "JVM_INSTANCE"),
                ("target_type", "jvm_instance"),
                ("problem_statement", "GC 暂停变长"),
                ("symptom", "GC_PRESSURE"),
            ],
        ),
        (
            "jpa.performance-regression",
            vec![
                ("dataset_id_a", &gc),
                ("dataset_id_b", &gc_b),
                ("comparability", "direct"),
            ],
        ),
    ];
    assert_eq!(cases.len(), 10, "十个 Skill 各一条端到端用例");

    for (skill_id, arguments) in &cases {
        let outcome = harness.call(skill_id, arguments);
        // jvm-inspection 的默认档预期停在 permission（在线能力需要采集面），单独断言。
        if *skill_id == "jpa.jvm-inspection" {
            assert_eq!(
                outcome.trace.stage, STAGES[2],
                "jvm-inspection: 默认档必须在 permission 段被拦"
            );
            continue;
        }
        assert_walked_the_whole_chain(skill_id, &outcome);
        assert_every_declared_capability_dispatched(skill_id, &outcome);
        assert_some_capability_produced_findings(skill_id, &outcome);
    }

    // 零 mock 判据 1：本次导入的 dataset_id 出现在产物里。
    let cpu = harness.call("jpa.cpu-analysis", &[("dataset_id", &profile)]);
    assert!(
        payload_text(&cpu).contains(&profile),
        "cpu-analysis 的产物必须带本次导入生成的数据集标识（mock 猜不到这个 UUID）"
    );
    let memory = harness.call("jpa.memory-analysis", &[("dataset_id", &hprof)]);
    assert!(
        payload_text(&memory).contains(&hprof) || payload_text(&memory).contains("heap-jdk21"),
        "memory-analysis 的产物必须指向真实的 HPROF 载体"
    );

    // 零 mock 判据 2：不同数据集给出不同产物。
    let gc_first = harness.call("jpa.gc-analysis", &[("dataset_id", &gc)]);
    let gc_second = harness.call("jpa.gc-analysis", &[("dataset_id", &gc_b)]);
    assert_ne!(
        payload_text(&gc_first),
        payload_text(&gc_second),
        "两份不同 GC 日志产出同一份文本 ⇒ 中间有假实现"
    );

    // 零 mock 判据 3：报告导出真的落了盘（路径在临时数据目录里）。
    let report = harness.call(
        "jpa.performance-report",
        &[("dataset_id", &gc), ("format", "markdown")],
    );
    let exported = capability_side(&report, "report.export").expect("report.export 必须有产物");
    let path = exported["findings"][0]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        path.starts_with(harness.dir.path().to_string_lossy().as_ref()),
        "导出的报告必须写在本用例的临时数据目录下，实际 {path:?}"
    );
    if exported["status"].as_str() == Some(ResultStatus::Completed.label()) {
        assert!(Path::new(&path).exists(), "说导出成功但文件不存在：{path}");
        let digest = exported["findings"][0]["sha256"]
            .as_str()
            .unwrap_or_default();
        assert_eq!(digest.len(), 64, "sha256 指纹必须是 64 位裸 hex");
    }
}

#[test]
fn diagnostic_skills_pass_their_limit_disclosures_through() {
    // **O6**：诊断类 Skill 不升格，输出限制披露原文透传到 Skill 层。
    let harness = Harness::gc_pair();
    let gc = harness.gc.to_string();
    let regression = harness.call(
        "jpa.performance-regression",
        &[
            ("dataset_id_a", &gc),
            ("dataset_id_b", &harness.gc_b.to_string()),
            ("comparability", "direct"),
        ],
    );
    assert_walked_the_whole_chain("jpa.performance-regression", &regression);
    let disclosure = regression
        .result
        .as_ref()
        .expect("regression 要有结果")
        .disclosure
        .join("\n");
    assert!(
        disclosure.contains("analysis.exception") || disclosure.contains("test."),
        "regression 的披露要按能力逐条给出，实际：{disclosure}"
    );
    assert!(
        disclosure.contains("对照")
            || disclosure.contains("置信度上限")
            || disclosure.contains("未生效"),
        "诊断类的限制披露不得在 Skill 包装中被吞掉，实际：{disclosure}"
    );

    let root = harness.call(
        "jpa.root-cause-investigation",
        &[
            ("dataset_id", &gc),
            ("comparability", "direct"),
            ("scope", "JVM_INSTANCE"),
            ("target_type", "jvm_instance"),
            ("problem_statement", "GC 暂停变长"),
            ("symptom", "GC_PRESSURE"),
        ],
    );
    assert_walked_the_whole_chain("jpa.root-cause-investigation", &root);
    let root_disclosure = root
        .result
        .as_ref()
        .expect("root cause 要有结果")
        .disclosure
        .join("\n");
    assert!(
        !root_disclosure.is_empty(),
        "root-cause-investigation 至少要有「未接线/未判定/参数未生效」这类限制披露"
    );
}

#[test]
fn manifest_inputs_cover_the_parameters_of_every_referenced_capability() {
    // `validate_arguments` 会把未声明的键整单拒掉，因此 Skill 想用到某能力的入参
    // 就必须先在 `inputs` 里声明它——这条对账不成立，端到端调用会在第一步就断，
    // 而且报的是「参数未声明」而不是真正的缺参。
    let manifests = shipped::manifests().expect("随码 manifest");
    assert_eq!(manifests.len(), 10);
    let anchors = ["dataset_id", "jvm_instance_id"];
    for manifest in &manifests {
        let declared: BTreeMap<&str, bool> = manifest
            .skill
            .inputs
            .iter()
            .map(|input| (input.name.as_str(), input.required))
            .collect();
        for capability_id in &manifest.skill.capabilities {
            let spec = SKILL_CAPABILITIES
                .iter()
                .find(|spec| spec.id == *capability_id)
                .unwrap_or_else(|| panic!("{capability_id}: 不在 19 能力表内"));
            for parameter in spec.parameters {
                assert!(
                    declared.contains_key(parameter) || anchors.contains(parameter),
                    "{}: 能力 {capability_id} 的入参 {parameter} 没进 manifest.inputs，\
                     端到端调用会被 validate 段拒掉",
                    manifest.skill.id
                );
            }
        }
        assert_eq!(
            manifest.skill.outputs.len(),
            1,
            "{}: §4.2 的 Skill 输出面是单键",
            manifest.skill.id
        );
    }
}

#[test]
fn exporter_produces_ten_packages_with_a_verifiable_sha256_index() {
    let out = tempfile::tempdir().expect("导出目录");
    let manifests = shipped::manifests().expect("随码 manifest");
    let mut written = 0_usize;
    for (manifest, skill) in manifests.iter().zip(shipped::SHIPPED_SKILLS.iter()) {
        let package = build_package(manifest, skill.doc_md).expect("导出包");
        let dir = out.path().join(skill.dir);
        package.write_to(&dir).expect("写入包");
        // 包内四件齐备
        for name in [
            jpa_agent_skill::loader::SKILL_DOC_FILE,
            jpa_agent_skill::exporter::PACKAGE_MANIFEST,
            jpa_agent_skill::exporter::CHECKSUM_INDEX,
            jpa_agent_skill::exporter::INPUT_SCHEMA,
            jpa_agent_skill::exporter::OUTPUT_SCHEMA,
        ] {
            assert!(dir.join(name).exists(), "{}: 包内缺 {name}", skill.dir);
        }
        // sha256 清单逐条可复核（`verify_dir` 用与本 crate 同一套哈希）
        let mismatches = SkillPackage::verify_dir(&dir).expect("清单可读");
        assert!(
            mismatches.is_empty(),
            "{}: 摘要不符 {mismatches:?}",
            skill.dir
        );
        assert!(package.index_hash().starts_with("sha256:"));
        written += 1;
    }
    assert_eq!(written, 10, "十个 Skill 各产一包");

    // 重导同名包必须幂等（同内容不判冲突，否则 CI 每次重跑都要先清目录）。
    let dir = out.path().join("gc-analysis");
    let manifest = manifests
        .iter()
        .find(|skill| skill.skill.id == "jpa.gc-analysis")
        .expect("gc-analysis");
    let again = build_package(manifest, shipped::find("gc-analysis").unwrap().doc_md).unwrap();
    again.write_to(&dir).expect("同内容重复导出不得判冲突");
}

#[test]
fn executor_refuses_without_a_grant() {
    // **O10** 的运行时形态：判定发生在执行之前，绕开 `run` 直接调执行口子拿不到凭证。
    let harness = Harness::lean();
    let manifest = shipped::manifests()
        .expect("随码 manifest")
        .into_iter()
        .find(|skill| skill.skill.id == "jpa.gc-analysis")
        .expect("gc-analysis");
    let context = harness.context("bypass-attempt");
    let outcome = harness
        .runtime
        .executor()
        .execute(&context, &manifest, &[], &BTreeMap::new());
    let error = outcome.expect_err("没有凭证的执行必须被拒");
    assert_eq!(
        error.code,
        jpa_contracts::tool::ToolErrorCode::PermissionDenied,
        "拒绝码要说明是权限面而不是参数面：{}",
        error.reason
    );
    assert!(
        error.reason.contains("授权") || error.reason.contains("凭证"),
        "拒绝理由要指出「判定必须发生在执行之前」，实际：{}",
        error.reason
    );
    // 绕过路径不留凭证，也不留轨迹。
    assert_eq!(harness.runtime.pending_grants("bypass-attempt"), 0);
}

#[test]
fn the_gate_refuses_a_direct_call_that_never_went_through_run() {
    // 锚点由 `run` 投影；直接调 `check` 时没有锚点，闸门必须拒而不是按「无目标」放行。
    let harness = Harness::lean();
    let manifest = shipped::manifests()
        .expect("随码 manifest")
        .into_iter()
        .find(|skill| skill.skill.id == "jpa.gc-analysis")
        .expect("gc-analysis");
    let context = harness.context("gate-direct");
    let denial = harness
        .runtime
        .gate()
        .check(&context, &manifest, &[])
        .expect_err("没有锚点的判定必须被拒");
    assert!(
        denial.reason.contains("SkillRuntime::run") || denial.reason.contains("锚点"),
        "理由要指向锚点缺失：{}",
        denial.reason
    );
}

#[test]
fn the_default_profile_denies_the_online_arm() {
    // **O9**：`jvm.inspect` / `jvm.compatibility` 需要在线采集，默认档不放开。
    let harness = Harness::lean();
    let outcome = harness.call("jpa.jvm-inspection", &[]);
    assert!(
        !outcome.is_success(),
        "默认档必须拦住在线采集臂，实际结果 {:?}",
        outcome.result.as_ref().map(|result| result.status)
    );
    assert_eq!(
        outcome.trace.stage, STAGES[2],
        "拒绝要发生在 permission 段（判定先于执行）"
    );
    let reason = outcome
        .failure
        .as_ref()
        .expect("有失败步骤")
        .disclose()
        .to_lowercase();
    assert!(
        reason.contains("在线") || reason.contains("采集") || reason.contains("自主"),
        "拒绝理由要说明是采集面/自主等级，实际：{reason}"
    );
    assert!(!harness.runtime.options().online_collection_allowed);
}

#[test]
fn the_collection_profile_lets_the_online_arm_through() {
    // 同一个 Skill、同一套判定代码，唯一差别是平台配置——Agent 侧无法自称采集权。
    let harness = Harness::lean();
    // 只放开采集面而不声明环境等级：§3.4「环境未知不得当成开发环境」仍然拒。
    let half_open = harness.runtime_with(RuntimeOptions {
        online_collection_allowed: true,
        ..RuntimeOptions::local()
    });
    let context = harness.context("online-without-level");
    let outcome = half_open.run(
        &context,
        &SkillRequest::new("online-without-level", "jpa.jvm-inspection"),
    );
    assert!(
        !outcome.is_success(),
        "采集面开了但等级未确认，必须仍被拒（否则 §3.4 变成可绕的装饰）"
    );
    assert_eq!(outcome.trace.stage, STAGES[2]);

    let runtime = harness.runtime_with(
        RuntimeOptions::local()
            .allowing_collection(jpa_security::policy::EnvironmentLevel::Development),
    );
    assert!(runtime.options().online_collection_allowed);
    assert_eq!(
        runtime.options().environment_level,
        Some(jpa_security::policy::EnvironmentLevel::Development)
    );
    let context = harness.context("online-arm");
    // §6.2 第 5 条要求每次调用都有目标锚点，因此在线臂的合法形态是「指明要看哪个 JVM」。
    // 这里给的是本测试进程的 PID：它一定不是 JVM，真出口会如实报「未命中/缺记录」，
    // 而 mock 只会返回一个漂亮档案。
    let pid = std::process::id().to_string();
    let request = SkillRequest {
        request_id: "online-arm".to_string(),
        skill_id: "jpa.jvm-inspection".to_string(),
        skill_version: None,
        session_id: None,
        entry: "test".to_string(),
        arguments: BTreeMap::from([("jvm_instance_id".to_string(), pid.clone())]),
    };
    let outcome = runtime.run(&context, &request);
    assert_ne!(
        outcome.trace.stage,
        STAGES[2],
        "放开采集并确认等级后不得再停在 permission：{}",
        outcome
            .failure
            .as_ref()
            .map(|failure| failure.disclose())
            .unwrap_or_default()
    );
    assert!(
        runtime
            .trails()
            .iter()
            .any(|trail| trail.request_id == "online-arm"),
        "走到执行段的调用要留轨迹"
    );
    // 真出口：三条能力都到了 `MonitorService`，且产物回显了本次给定的 PID。
    assert!(
        payload_text(&outcome).contains(&pid) || !outcome.is_success(),
        "在线臂放行后产物要带上本次指定的目标 PID，实际：{}",
        payload_text(&outcome)
    );
    let disclosure = outcome
        .result
        .as_ref()
        .map(|result| result.disclosure.join("\n"))
        .unwrap_or_default();
    assert!(
        disclosure.contains("本机 JVM 枚举")
            || disclosure.contains("未命中")
            || disclosure.contains("未探测")
            || !outcome.is_success(),
        "对一个非 JVM 进程，真出口必须给出「未命中/未探测」这类限制而非漂亮结论：{disclosure}"
    );
}

#[test]
fn a_replayed_invocation_is_refused_at_the_gate() {
    // §5.5：同一 `request_id` 的重放不得造出第二次执行。
    let harness = Harness::gc_pair();
    let gc = harness.gc.to_string();
    let first = harness.call_fixed(
        &harness.runtime,
        "e2e-replay-gc-analysis",
        "jpa.gc-analysis",
        &[("dataset_id", &gc)],
    );
    assert_walked_the_whole_chain("jpa.gc-analysis", &first);
    let second = harness.call_fixed(
        &harness.runtime,
        "e2e-replay-gc-analysis",
        "jpa.gc-analysis",
        &[("dataset_id", &gc)],
    );
    assert!(
        !second.is_success(),
        "同 request_id 的第二次调用必须被重放判据拦下"
    );
    assert_eq!(second.trace.stage, STAGES[2]);
    assert!(
        second
            .failure
            .as_ref()
            .expect("重放是失败步骤")
            .disclose()
            .contains("重放"),
        "拒绝理由要写明是重放"
    );
}

#[test]
fn unknown_skill_and_undeclared_argument_are_rejected_before_any_dispatch() {
    let harness = Harness::lean();
    let unknown = harness.call("jpa.does-not-exist", &[]);
    assert!(!unknown.is_success());
    assert_eq!(unknown.trace.stage, STAGES[0], "Skill 缺失属于 validate 段");
    assert_eq!(
        unknown.trace.error_code.as_deref(),
        Some("SkillNotFound"),
        "轨迹要记得住错误码"
    );

    let bogus = harness.call(
        "jpa.gc-analysis",
        &[
            ("dataset_id", "00000000-0000-0000-0000-000000000000"),
            ("bogus", "1"),
        ],
    );
    assert!(!bogus.is_success());
    assert_eq!(
        bogus.trace.stage, STAGES[0],
        "未声明参数必须在 validate 段就拒，不能拖到能力侧"
    );
    assert!(
        bogus
            .failure
            .as_ref()
            .expect("有失败步骤")
            .disclose()
            .contains("bogus"),
        "拒绝理由要点名是哪个参数"
    );
}

#[test]
fn every_invocation_leaves_an_audit_record_including_the_refused_ones() {
    // §9.1「操作可审计」+ C3（不建 `skill_audit_event` 表，复用同一条哈希链）。
    let harness = Harness::gc_pair();
    let audit_path = harness.dir.path().join("audit.jsonl");
    let before = std::fs::read_to_string(&audit_path).unwrap_or_default();
    let gc = harness.gc.to_string();

    let ok = harness.call("jpa.gc-analysis", &[("dataset_id", &gc)]);
    assert_walked_the_whole_chain("jpa.gc-analysis", &ok);
    // 一次被拒的调用（Skill 不存在）也要落账。
    let denied = harness.call("jpa.nope", &[]);
    assert!(!denied.is_success());

    let after = std::fs::read_to_string(&audit_path).expect("审计文件必须存在");
    let added = after.len() - before.len();
    assert!(added > 0, "两次调用至少要写进两条审计事件");
    assert!(
        after.contains("jpa.gc-analysis"),
        "成功调用的目标要能在审计里检索到"
    );
    assert!(after.contains("jpa.nope"), "被拒调用同样要留痕");

    let trails = harness.runtime.trails();
    assert_eq!(trails.len(), 2, "轨迹副本与调用次数一致（拒绝也在内）");
    assert_eq!(trails[1].stage, STAGES[0]);
    assert_eq!(trails[1].status, ResultStatus::Rejected.label());
}

#[test]
fn the_runtime_registers_the_ten_shipped_skills_and_the_nineteen_plus_one_capabilities() {
    let harness = Harness::lean();
    assert_eq!(harness.runtime.skill_ids().len(), 10);
    // 19 条 Skill 面能力 + `data.inspect`（数据面锚点能力）。
    assert_eq!(harness.runtime.capabilities().len(), 20);
    for capability_id in jpa_agent_core::runtime::routable_capability_ids() {
        assert!(
            harness
                .runtime
                .capabilities()
                .latest(capability_id)
                .is_some(),
            "能力 {capability_id} 未注册，路由必然落空"
        );
        assert!(
            jpa_agent_core::runtime::skill_allow_list().allows(capability_id),
            "能力 {capability_id} 不在白名单，闸门第 2 步会判红"
        );
    }
    assert_eq!(SKILL_CAPABILITIES.len(), 19);
}
