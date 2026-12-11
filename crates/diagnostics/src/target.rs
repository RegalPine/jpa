//! `target` —— 诊断目标 JVM 的身份与解析（`JPA-05-002 §19.1` 的 `target/{resolver,identity}`）。
//!
//! 两模块的分工是一句可判定的话，不是风格问题：
//!
//! - [`identity`] 回答「**此刻**这个 JVM 还是不是用户点名的那个」——§20.5 第一条
//!   「校验目标身份」的判据表，产出 [`identity::TargetMatch`] 四态；
//! - [`resolver`] 回答「用户点名的那个 JVM 是哪一个」——把查询收敛到唯一目标，
//!   歧义与缺失都必须是**拒绝**，不得挑第一个。
//!
//! # 为什么身份判据在这里再写一遍（不是抄 `collector-attach`）
//!
//! `jpa-collector-attach::identity` 负责「从多个发现源把一个 JVM 认出来」（五分量组 +
//! 四步归并），输入是发现源集合；本模块负责「执行探针前的那次确认还算不算数」，
//! 输入是「请求时的身份」与「此刻的证据」两个快照。而且本 crate 依架构守护
//! **不得**依赖 `jpa-collector-attach`（计划 §Stage 1：只认 `collector-core` 的 trait），
//! 所以这里只能是一张**纯判据表**，证据由调用方注入——把 attach 的实现搬过来既
//! 违反禁边，也会让「发现」与「确认」两件事在两个 crate 里各有一份真相。

pub mod identity;
pub mod resolver;

pub use identity::{
    confirm_identity, EvidenceSource, JvmTarget, TargetIdentityEvidence, TargetMatch,
};
pub use resolver::{
    resolve, resolve_verified, StaticTargets, TargetQuery, TargetResolver, VerifiedTarget,
};
