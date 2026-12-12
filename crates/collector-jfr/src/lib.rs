//! `jpa-collector-jfr` —— 在线 JFR Recording 生命周期与 Heap Dump 诊断流程
//! （JPA-03-003 §4/§7/§8、JPA-03-007 §4.3~§4.5/§5；P7 计划 §Stage 1 建档、§Stage 6 落地实现；
//! WP-P7-008 在线 JFR Recording / WP-P7-010 Heap Dump 诊断）。
//!
//! # 本 crate 当前的交付状态
//!
//! Stage 1 建档为空壳，Stage 6 交付的模块清单：
//!
//! | 模块 | 内容 | 规范锚点 |
//! |---|---|---|
//! | `command.rs` | `jcmd` 外部命令通道：不经 shell、超时按语句、**退出码不参与成功判定** | `JPA-03-004 §4/§8.4` |
//! | `recording.rs` | `jcmd JFR.start/check/dump/stop` 四操作生命周期 + chunk 落地交接 | `JPA-03-003 §4`（生命周期实际在 §4，计划写 §5，见 D-168） |
//! | `policy_templates.rs` | 三档策略 × §7.2 八模板映射 + §7.3 O0~O4 + §7.4 第 6 条无上限即拒 | `JPA-03-003 §7` |
//! | `heap_dump.rs` | **四段缺一不可**：授权 → 资源评估 → 执行 → 登记 | `JPA-03-007 §4.3/§4.5`、计划 §4.8 |
//!
//! # 四条硬事实（后两条为 Stage 6 真机取证，推翻计划的两处字面）
//!
//! 1. **`rc=0` 不等于操作成功**（本机实测）：`JFR.stop name=nope` 回
//!    `Could not stop recording "nope".` 而退出码是 0。只有 attach 层失败与
//!    `Unknown diagnostic command` 才回 1。因此 [`command::classify`] 的文本针表是唯一
//!    成功判据，退出码只作为通道证据保留。
//! 2. **多 chunk / 拼接文件的两条已核实铁律必须沿用**（`JPA-ADR-005 §5` D3/D4）：
//!    type id 与 metadataId 是**录制内**编号，键必须是 `(chunk, type id)`；扫魔数只用于
//!    诊断、不用于前进，前进量是 `absoluteChunkEnd = start + chunkSize`。本 crate 只读
//!    16 字节定代际与完整性，**不复制 chunk 遍历**（那是 `parser-jfr::chunk` 的职责）。
//! 3. **JDK 8u202 有 JFR，但可录不可读**（实测，修正计划 §Assumptions 第 2 条与 Test Plan
//!    「JDK 8 臂出 UNSUPPORTED」的字面）：`jcmd help` 含 JFR 四操作；商业门控由
//!    `VM.unlock_commercial_features` 解锁后**真的能录**，但产物是 **JFR 格式 0.9**，
//!    JDK 21 的 `jfr` 工具直接拒读（`File version 0.9. Only … 1.x and 2.x`），JDK 8 又不带
//!    `jfr` 工具。故 8 臂的结论是「录制生命周期可用、产物解码不可用」——本 crate 只声明
//!    代际并交给上层判 UNSUPPORTED，不冒充能解析（D-169）。
//! 4. **Heap Dump 不得被读成普通低成本操作**（计划 §4.8 关键约束原文）：四段里
//!    「资源评估」不足即拒并**给出数字**（堆已用量 / 磁盘剩余 / 会话预算），
//!    「执行」必须记录「可能触发长暂停」的 `TargetImpact`。
//!
//! # 依赖纪律（本 crate 最重要的一条在标题里）
//!
//! **不得依赖 `jpa-parser-jfr` / `jpa-parser-hprof`**：只产录制文件与生命周期状态，
//! 解析由 `application` 组合根编排（JPA-09-003 §4.4.3 原文、计划 §Stage 1 表格）。
//! 也不得依赖 collector 兄弟包与 storage/data-access：产物登记走 `raw_artifact`
//! 的组合根，不在采集层落库。

/// `jcmd` 外部命令通道（唯一成功判据是文本针表，不是退出码）。
pub mod command;
/// Heap Dump 诊断四段：授权 → 资源评估 → 执行 → 登记（JPA-03-007 §4.3~§4.5）。
pub mod heap_dump;
/// 策略模板、开销分级与预算闸门（JPA-03-003 §7）。
pub mod policy_templates;
/// Recording 生命周期：七态机 + `jcmd` 四操作映射 + chunk 边界交接（JPA-03-003 §4）。
pub mod recording;
/// 测试侧的平台中性绝对路径构造（只在 `cfg(test)` 下编译，理由见模块头注）。
#[cfg(test)]
pub(crate) mod test_paths;
