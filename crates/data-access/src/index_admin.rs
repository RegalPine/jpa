//! 索引管理（JPA-07-005 §10、§10.5；JPA-09-003 §4.3.2「索引管理」；WP-P2-010）。
//!
//! ## 本层只做三件判定，不重建索引机制
//!
//! 索引的建、删、健康检查都在 `jpa-storage::IndexStore`。数据访问层需要补的是
//! **能不能删** 这条判断，因为 §10.5 把索引定义为「可重建的加速结构」，而
//! 「可重建」不等于「可以随手丢」：
//!
//! - 时间索引、栈索引丢了会让查询退化成全表扫，用户感知是「工具突然变慢」，
//!   排查方向却指向 JVM——所以删除必须显式确认并留下重建提示；
//! - 唯一索引若被删掉，重复导入会开始静默入库（§11.4 幂等靠它），这是数据正确性
//!   问题而不是性能问题，因此本层**禁止**删除声明为唯一的索引。
//!
//! 另外 §16.4 把「不完整索引」列为崩溃恢复检查项，[`IndexAdmin::health_report`]
//! 就是给 doctor / 恢复流程用的那份清单。

use jpa_kernel::JpaError;
use jpa_storage::{IndexEntry, IndexHealth, Storage};

use crate::dataset_repository::storage_error;

/// 一次索引体检的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexHealthReport {
    /// 声明的索引总数
    pub declared: usize,
    /// 与数据一致
    pub complete: Vec<String>,
    /// 缺失（可重建）
    pub missing: Vec<String>,
    /// 存在但与数据不一致（需重建）
    pub stale: Vec<String>,
    /// 声明为唯一的索引个数：幂等入库依赖它，因此删除入口据此拒绝
    pub unique_count: usize,
}

impl IndexHealthReport {
    /// 是否全部健康。
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        self.missing.is_empty() && self.stale.is_empty()
    }

    /// 需要重建的索引（缺失 + 陈旧），按名字排序。
    #[must_use]
    pub fn needing_rebuild(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .missing
            .iter()
            .chain(self.stale.iter())
            .cloned()
            .collect();
        out.sort();
        out
    }

    /// 一句话结论（doctor 输出直接用）。
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "索引 {} 声明 / {} 就绪 / {} 缺失 / {} 需重建（唯一索引 {} 个）",
            self.declared,
            self.complete.len(),
            self.missing.len(),
            self.stale.len(),
            self.unique_count
        )
    }
}

/// 索引管理器。
#[derive(Debug, Clone)]
pub struct IndexAdmin {
    storage: Storage,
}

impl IndexAdmin {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 声明的索引清单（§10.1 类型与 §10.2 落点都以此为准）。
    pub fn declared(&self) -> Vec<IndexEntry> {
        self.storage.index().declared()
    }

    /// 创建缺失索引（幂等，可重复调用）。返回本次实际创建的个数。
    pub fn ensure(&self) -> Result<u32, JpaError> {
        self.storage
            .index()
            .ensure()
            .map_err(|error| storage_error("index.ensure", &error))
    }

    /// 单个索引健康状态。
    pub fn health(&self, name: &str) -> Result<IndexHealth, JpaError> {
        self.storage
            .index()
            .health(name)
            .map_err(|error| storage_error("index.health", &error))
    }

    /// 全量体检。
    pub fn health_report(&self) -> Result<IndexHealthReport, JpaError> {
        let entries = self.declared();
        let mut report = IndexHealthReport {
            declared: entries.len(),
            complete: Vec::new(),
            missing: Vec::new(),
            stale: Vec::new(),
            unique_count: entries.iter().filter(|e| e.unique).count(),
        };
        for entry in entries {
            match self.health(&entry.name)? {
                IndexHealth::Complete => report.complete.push(entry.name),
                IndexHealth::Missing => report.missing.push(entry.name),
                IndexHealth::Stale => report.stale.push(entry.name),
            }
        }
        Ok(report)
    }

    /// 重建全部缺失或陈旧的索引（先 `ensure` 补结构，再返回受影响清单）。
    pub fn rebuild(&self) -> Result<Vec<String>, JpaError> {
        let targets = self.health_report()?.needing_rebuild();
        self.ensure()?;
        Ok(targets)
    }

    /// 删除索引。
    ///
    /// 唯一索引一律拒绝（见模块头），非唯一索引要求 `confirmed`——它是性能资产，
    /// 误删的后果是「查询突然变慢但没人知道为什么」。
    pub fn drop(&self, name: &str, confirmed: bool) -> Result<bool, JpaError> {
        let entry = self
            .declared()
            .into_iter()
            .find(|entry| entry.name == name)
            .ok_or_else(|| {
                JpaError::invalid_input(format!(
                    "索引 {name} 不在声明清单里（§10.5：索引版本由声明清单管理，未声明的索引不该存在）"
                ))
                .with_operation("data-access.index.drop")
                .with_module("jpa-data-access")
            })?;
        if entry.unique {
            return Err(JpaError::permission_denied(format!(
                "索引 {} 是唯一索引，删除会让重复导入静默入库（§11.4 幂等依赖它）",
                entry.name
            ))
            .with_operation("data-access.index.drop")
            .with_module("jpa-data-access"));
        }
        if !confirmed {
            return Err(JpaError::permission_denied(format!(
                "删除索引 {} 需要显式确认：它属于可重建的加速结构，误删会让查询退化为全表扫描",
                entry.name
            ))
            .with_operation("data-access.index.drop")
            .with_module("jpa-data-access"));
        }
        self.storage
            .index()
            .drop_index(name)
            .map_err(|error| storage_error("index.drop", &error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_classifies_and_sorts_rebuild_targets() {
        let report = IndexHealthReport {
            declared: 4,
            complete: vec!["idx_a".to_string()],
            missing: vec!["idx_c".to_string()],
            stale: vec!["idx_b".to_string()],
            unique_count: 1,
        };
        assert!(!report.is_healthy());
        assert_eq!(report.needing_rebuild(), vec!["idx_b", "idx_c"]);
        assert_eq!(report.unique_count, 1);
        let healthy = IndexHealthReport {
            declared: 1,
            complete: vec!["idx_a".to_string()],
            missing: Vec::new(),
            stale: Vec::new(),
            unique_count: 0,
        };
        assert!(healthy.is_healthy());
        assert!(healthy.needing_rebuild().is_empty());
    }
}
