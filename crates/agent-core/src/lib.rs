//! Agent 核心（JPA-01-013 §5~§17、JPA-06-003 §6/§12，JPA-09-005 WP-P9-001~005）。
//!
//! 层位与禁边（P9 计划 §Stage 1、入口文档 C4/**D-308** + O10，与 `Cargo.toml` 同源）：
//!
//! - **依赖面**：`{application, agent-skill, contracts, domain, kernel, task,
//!   security, audit, query}`——本 crate 是「唯一允许依赖 `jpa-application` 的
//!   非入口 crate」（Capability router 调 application service 真出口）。
//! - **→ storage / data-access 是禁边**：数据面只走 query（数据集/发现）与
//!   application service；「Agent → 私有数据库实现」按 JPA-09-003 §5.2/§5.3 禁止。
//! - **SecurityGate 单一入口（O10）**：权限、预算、审批、审计全部走
//!   `jpa-security::policy/approval` + `jpa-audit`；[`ExecutionContext`] 类对象只能
//!   由可信侧（本 crate）构造，外部 Agent 只能提交业务上下文。
//! - **不做自然语言入口（O3）**：意图分类只登记结构化枚举，NL→任务链路显式不建，
//!   由守护用例 `no_natural_language_entry_point_exists` 钉住（Stage 3）。
//! - **审批永不自执行（O9）**：L3/L4 高风险操作只产出审批请求对象，执行回
//!   diagnostics 八要素闸门；自主等级 A0~A4 由平台侧判定，Agent 不得自升等级。
//!
//! # 模块（Stage 3/4 充实，骨架期不声明空模块）
//!
//! - `context`：会话/上下文管理 + 六类上下文投影（User/Target/Analysis/Session/
//!   Asset/Execution，JPA-01-013 §9.2）+ 完整性检查表；
//! - `planner`：结构化请求 → [`jpa_domain`] 计划对象：目标拆解、数据可用性检查、
//!   能力选择、预算评估、终止条件七条（§14.2）；确定性、全序、并列候选如实输出；
//! - `tools`：`Capability` trait + registry（版本化/按权限启用/健康检查）+ router
//!   （capability id → application service，结果过 `ResultStatus` 八态规范化）；
//! - `guard`：工具白名单、A0~A4 闸门、审批请求对象（八项信息）、提示注入防护层；
//! - `evidence`：结论必须携带平台 Evidence ID；推断/观测分离复用 P8 六态
//!   （D-291 面），不建第二套——配「建成第二套就判红」守护。
//! - `skills`：Skill 面 19 能力表 + 逐条真出口（Stage 6）；
//! - `runtime`：Skill 六段生命周期的平台侧装配（Stage 6）。
//!
//! POC-16 冻结集三用例是 Stage 3 router 的验收锚（D-316 正式臂）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// 会话与上下文治理（JPA-01-013 §9，WP-P9-001）：Stage 3 落位。
pub mod context;

/// 确定性规划器（JPA-01-013 §10.1 流程、§11.1 PFM 路由、§14.2 终止条件，
/// WP-P9-002）：Stage 3 落位。
pub mod planner;

/// Capability trait + 注册表 + 路由器（JPA-06-003 §12.3~§12.5，WP-P9-003）：
/// Stage 3 落位。`ExecutionContext` 只能由本 crate 构造（O10）。
pub mod tools;

/// 证据签发与结论准入（JPA-06-003 §6.5/§18.4/§18.5，WP-P9-004）：Stage 4 落位。
/// 可信度分级复用 `jpa-visualization::evidence::EpistemicStatus` 六态（D-291 面，
/// 依赖边登记为 **D-317**），本模块不建第二套词表。
pub mod evidence;

/// 安全闸门：工具白名单、A0~A4 闸门、审批请求（只出不执行）与提示注入防护层
/// （JPA-06-003 §9.1~§9.5、JPA-01-013 §16.1，WP-P9-005）：Stage 4 落位。
/// 权限/预算/审批/审计全部走既有 `jpa-security` + `jpa-audit`（O10 单一入口）。
pub mod guard;

/// Skill 面的 19 能力注册表（JPA-06-003 §12.5、09-005 WP-P9-007，Stage 6）：
/// 每条能力的 `execute` 转发到 `jpa-application` 既有 service 的真出口，零 mock。
pub mod skills;

/// Skill 生命周期的平台侧装配（06-003 §5.1~§5.2、09-005 WP-P9-007/008，Stage 6）：
/// `agent-skill` 的五个口子接到 [`guard`] 闸门 + [`tools`] 路由器 + [`evidence`] 台账，
/// 凭证一次性消费（O10：判定先于执行，绕开闸门跑不到执行段）。
pub mod runtime;

/// 骨架冒烟：确认 crate 进入构建图且依赖面最小成员可达。
#[cfg(test)]
mod smoke {
    /// skill 契约面可直达（agent-core → agent-skill 是计划允许集的正向边）。
    #[test]
    fn agent_skill_is_reachable() {
        assert!(!jpa_agent_skill::SKILL_FRAMEWORK_STAGE.is_empty());
    }

    /// domain 对象可直达（计划允许集成员；只验编译期可达，不造语义事实）。
    #[test]
    fn domain_is_reachable() {
        assert!(core::mem::size_of::<jpa_domain::ids::ApplicationId>() > 0);
    }
}
