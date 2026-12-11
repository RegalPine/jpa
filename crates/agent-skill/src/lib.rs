//! Agent Skill 框架（JPA-06-003 §4/§5/§12，JPA-09-005 WP-P9-006）。
//!
//! 层位与禁边（P9 计划 §Stage 1、入口文档 C4/**D-308**，与 `Cargo.toml` 注释同源）：
//!
//! - **jpa-* 只认 kernel + contracts + domain**；不依赖 `jpa-application`——Skill 是
//!   契约面，能力路由与闸门住在 [`jpa-agent-core`]，application 组合根对 Skill 面不可见。
//! - **→ storage / data-access 是禁边**：计划原文把「Agent → 私有数据库实现」列为禁边；
//!   Skill 面的持久化由调用方经 storage 公开实体通道完成（`skill_definition` /
//!   `skill_version` / `capability_definition` / `skill_execution` 等，v3）。
//! - 反方向 `agent-core → agent-skill` 才是允许的边，因此生命周期里的权限与执行判定
//!   一律以 trait 注入（见 [`invocation`] 模块头），本 crate 不含第二套闸门实现。
//!
//! # 模块
//!
//! - [`manifest`]：`SkillManifest` 模型 + YAML/JSON 双格式同源解析（C1/**D-305**）、
//!   语义版本基元、`sha256:<hex>` 摘要；
//! - [`validator`]：§4.2 字段语义校验 + §9.2 权限词表（单点定义）+ 引用存在性；
//! - [`registry`]：注册与发现，版本不可静默覆盖（§13.3）；
//! - [`loader`]：§4.1 目录布局装载 + §4.3 SKILL.md 结构校验 + JSON 兄弟文件对账；
//! - [`invocation`]：validate→route→permission→execute→normalize→audit 六段生命周期；
//! - [`exporter`]：Skill Package 导出（`SKILL.md + manifest.json + schemas/*.json +
//!   sha256 清单`）。
//!
//! POC-16 冻结集（`poc/poc-16-cli-skill/fixtures/`）是本 crate 的验收锚：正式臂必须
//! 用本 crate 解析同一 10 份 `manifest.yaml` 且与冻结 JSON 语义对账全绿（**D-316**，
//! 见 `tests/frozen_reconciliation.rs`）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod exporter;
pub mod invocation;
pub mod loader;
pub mod manifest;
pub mod registry;
pub mod shipped;
pub mod validator;

/// 框架装配阶段（`agent-core` 的冒烟用例断言它非空，语义随 Stage 推进而变）。
///
/// `stage6-skills` 表示除六个框架模块外，十个随码 Skill 也已装满（[`shipped`]）。
/// 后续 Stage 继续推进该值时，[`shipped`] 的条数与五段结构断言必须仍然成立——
/// 阶段名只是一个标记，真正钉住进度的是同一次改动里那些可跑的断言。
pub const SKILL_FRAMEWORK_STAGE: &str = "stage6-skills";

/// 常用符号一次导入。
pub mod prelude {
    pub use crate::exporter::{build_package, SkillPackage};
    pub use crate::invocation::{
        AuditRecorder, CapabilityRouter, InvocationContext, InvocationOutcome, InvocationPipeline,
        PermissionGate, RawOutcome, Rejection, RouteTarget, SkillCatalog, SkillExecutor,
        SkillRequest, StageFailure, STAGES,
    };
    pub use crate::loader::{load_dir, load_tree, LoadedSkill, SkillDoc};
    pub use crate::manifest::SkillManifest;
    pub use crate::registry::{RegistryError, SkillRegistry};
    pub use crate::shipped::{load as load_shipped, SHIPPED_SKILLS};
    pub use crate::validator::{ReferenceIndex, SkillValidator, ValidationFailure};
}

/// 骨架冒烟：确认 crate 进入构建图且依赖面最小（kernel/domain/contracts）。
#[cfg(test)]
mod smoke {
    /// kernel 类型可直达（依赖面正向兼验的第一半；另一半在架构守护）。
    #[test]
    fn kernel_types_are_reachable() {
        assert_eq!(
            jpa_kernel::Severity::default(),
            jpa_kernel::Severity::Unknown
        );
    }

    /// 六个模块都有公开出口，且阶段推进与它声称的事实同时成立。
    ///
    /// 阶段名本身只断言前缀（它是个标记）；真正的进度锚是随码 Skill 的条数——
    /// 改成 `stage6` 却没有十个内嵌 Skill，这里就判红。
    #[test]
    fn framework_modules_are_live() {
        assert!(super::SKILL_FRAMEWORK_STAGE.starts_with("stage"));
        assert_eq!(super::invocation::STAGES.len(), 6);
        assert_eq!(super::manifest::RISK_LABELS.len(), 5);
        assert_eq!(super::validator::SKILL_PERMISSIONS.len(), 12);
        assert_eq!(super::loader::SKILL_DOC_SECTIONS.len(), 5);
        assert_eq!(super::shipped::SHIPPED_SKILLS.len(), 10);
        assert_eq!(super::shipped::load().unwrap().len(), 10);
    }
}
