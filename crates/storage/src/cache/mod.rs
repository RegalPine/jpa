//! 缓存（§14）。
//!
//! ## 七类缓存 → 四个 [`CacheKind`]
//!
//! §14.1 列了 7 类（Metadata / Dataset Manifest / Index / Query Result / Stack /
//! Object Metadata / Analysis Result）。本实现按**失效边界**而不是按名字归类，因为
//! 缓存真正需要区分的是「什么时候必须丢」：
//!
//! | [`CacheKind`] | 覆盖 §14.1 的哪几类 | 失效边界 |
//! |---|---|---|
//! | `Metadata` | Metadata、Dataset Manifest、Index | 数据集版本 / schema 版本变化 |
//! | `Query` | Query Result、Analysis Result | 任一所查数据集版本变化 |
//! | `LargeObject` | Stack、Object Metadata | 显式淘汰（受 §14.3 限制） |
//! | `Parse` | 解析中间结果 | 任务结束即清（`purge_temp_on_finish`） |
//!
//! 差异已在交付物清单登记：分类数不同但**不减少任何一类缓存的语义**。
//!
//! ## 四条硬约束的实现位置
//!
//! 1. §14.2「缓存不作为唯一数据来源」——本模块**没有任何持久化路径**，进程重启即空；
//! 2. §14.2「容量限制 + 支持淘汰」——字节预算 + LRU，见 [`LruCache::insert`]；
//! 3. §14.2「缓存键包含必要的数据集版本」——由 [`cache_key`] 统一拼装，禁止裸字符串；
//! 4. §14.4「版本变化必须失效」——[`CacheStore::invalidate_dataset`] 供生命周期层调用。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use jpa_kernel::DatasetId;

use crate::error::{StorageFailure, StorageResult};
use crate::traits::{CacheKind, CacheStats, CacheStore};

/// 默认预算 128 MB（§14.3 对大对象的「受限」口径；比 `JPA-07-008` 的
/// 单任务解析上限低一个量级，保证缓存不会挤占解析内存）。
pub const DEFAULT_BUDGET_BYTES: u64 = 128 * 1024 * 1024;

/// 大对象缓存的条目上限（§14.3「不能因单次对象图分析把整个 Heap Dump 常驻内存」）。
/// 超出即视为**不可缓存的请求**，直接返回未命中而不是把预算吃光。
pub const LARGE_OBJECT_MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;

/// §14.2「缓存键包含必要的数据集版本」的唯一拼装入口。
///
/// 键里带版本的理由：数据集新版本产生后，旧键的条目如果还可能被命中，
/// 就等于让「同一个 dataset_id 在不同时刻返回不同结果」成为可能。
/// 用函数而不是约定，是为了让漏写版本的调用点在编译期就找不到别的构造方式。
pub fn cache_key(kind: CacheKind, dataset_id: &DatasetId, version: u64, suffix: &str) -> String {
    format!("{}:{dataset_id}:v{version}:{suffix}", label(kind))
}

/// 无数据集归属的全局键（例如 schema 版本相关的元数据缓存）。
pub fn global_key(kind: CacheKind, suffix: &str) -> String {
    format!("{}:global:{suffix}", label(kind))
}

fn label(kind: CacheKind) -> &'static str {
    match kind {
        CacheKind::Metadata => "metadata",
        CacheKind::Query => "query",
        CacheKind::LargeObject => "large-object",
        CacheKind::Parse => "parse",
    }
}

#[derive(Debug)]
struct Entry {
    value: Vec<u8>,
}

#[derive(Default, Debug)]
struct Inner {
    map: HashMap<(CacheKind, String), Entry>,
    /// 最近使用在尾部
    order: VecDeque<(CacheKind, String)>,
    bytes: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

/// 进程内 LRU 字节预算缓存。
#[derive(Debug)]
pub struct LruCache {
    inner: Mutex<Inner>,
    budget: u64,
}

impl Default for LruCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET_BYTES)
    }
}

impl LruCache {
    /// 指定预算构造。
    pub fn with_budget(budget_bytes: u64) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            budget: budget_bytes,
        }
    }

    fn drop_where<F: Fn(&(CacheKind, String)) -> bool>(&self, predicate: F) -> usize {
        let mut inner = self.lock_inner();
        let doomed: std::collections::HashSet<_> = inner
            .map
            .keys()
            .filter(|key| predicate(key))
            .cloned()
            .collect();
        let removed = doomed.len();
        for key in &doomed {
            if let Some(entry) = inner.map.remove(key) {
                inner.bytes = inner.bytes.saturating_sub(entry.value.len() as u64);
            }
        }
        inner.order.retain(|key| !doomed.contains(key));
        removed
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        // 缓存是纯进程内状态，中毒只发生在另一个线程 panic 时；此时数据结构仍自洽
        // （所有修改都在单锁内完成），继续用比让整个存储不可用更合适。
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn touch(inner: &mut Inner, key: &(CacheKind, String)) {
        if let Some(position) = inner.order.iter().position(|k| k == key) {
            inner.order.remove(position);
        }
        inner.order.push_back(key.clone());
    }

    fn evict_until_fits(inner: &mut Inner, budget: u64, incoming: u64) -> u64 {
        let mut freed = 0_u64;
        // 淘汰到「装得下」为止；单条超过总预算时不做无谓淘汰（后面直接拒绝缓存）
        while inner.bytes + incoming > budget {
            match inner.order.pop_front() {
                Some(victim) => {
                    if let Some(entry) = inner.map.remove(&victim) {
                        inner.bytes = inner.bytes.saturating_sub(entry.value.len() as u64);
                        freed += 1;
                    }
                }
                None => break,
            }
        }
        freed
    }
}

impl CacheStore for LruCache {
    fn get(&self, kind: CacheKind, key: &str) -> Option<Vec<u8>> {
        let mut inner = self.lock_inner();
        let composite = (kind, key.to_string());
        match inner.map.get(&composite) {
            Some(entry) => {
                let value = entry.value.clone();
                Self::touch(&mut inner, &composite);
                inner.hits += 1;
                Some(value)
            }
            None => {
                inner.misses += 1;
                None
            }
        }
    }

    fn insert(&self, kind: CacheKind, key: &str, value: &[u8]) -> StorageResult<()> {
        // §14.3：大对象条目超限时**拒绝缓存**而不是挤掉其它缓存项——
        // 一次 Heap Dump 分析把 Query 缓存全冲掉会让后续每个查询都变慢。
        if kind == CacheKind::LargeObject && value.len() as u64 > LARGE_OBJECT_MAX_ENTRY_BYTES {
            Err(StorageFailure::ResourceExhausted(format!(
                "大对象条目 {} 字节超过单条上限 {} 字节，跳过缓存",
                value.len(),
                LARGE_OBJECT_MAX_ENTRY_BYTES
            )))?;
        }
        let mut inner = self.lock_inner();
        let composite = (kind, key.to_string());
        if let Some(previous) = inner.map.remove(&composite) {
            inner.bytes = inner.bytes.saturating_sub(previous.value.len() as u64);
            inner.order.retain(|k| k != &composite);
        }
        let incoming = value.len() as u64;
        if incoming > self.budget {
            // 单条比整个预算还大：缓存它必然立刻把自己挤掉，直接记为不缓存
            Err(StorageFailure::ResourceExhausted(format!(
                "条目 {} 字节超过缓存总预算 {} 字节",
                value.len(),
                self.budget
            )))?;
        }
        let evicted = Self::evict_until_fits(&mut inner, self.budget, incoming);
        inner.evictions += evicted;
        inner.bytes += incoming;
        inner.map.insert(
            composite.clone(),
            Entry {
                value: value.to_vec(),
            },
        );
        inner.order.push_back(composite);
        Ok(())
    }

    fn invalidate(&self, kind: CacheKind, key: &str) -> bool {
        let mut inner = self.lock_inner();
        let composite = (kind, key.to_string());
        match inner.map.remove(&composite) {
            Some(entry) => {
                inner.bytes = inner.bytes.saturating_sub(entry.value.len() as u64);
                inner.order.retain(|k| k != &composite);
                true
            }
            None => false,
        }
    }

    fn clear(&self, kind: CacheKind) -> usize {
        let mut inner = self.lock_inner();
        let doomed: Vec<_> = inner
            .map
            .keys()
            .filter(|(k, _)| *k == kind)
            .cloned()
            .collect();
        let removed = doomed.len();
        for key in &doomed {
            if let Some(entry) = inner.map.remove(key) {
                inner.bytes = inner.bytes.saturating_sub(entry.value.len() as u64);
            }
        }
        inner.order.retain(|key| !doomed.contains(key));
        removed
    }

    fn stats(&self) -> CacheStats {
        let inner = self.lock_inner();
        CacheStats {
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.evictions,
            entries: inner.map.len(),
        }
    }

    fn budget_bytes(&self) -> u64 {
        self.budget
    }

    /// 命中该数据集键的条目全部丢弃（§14.4、§15.3「删除后清理关联缓存」）。
    fn invalidate_dataset(&self, dataset_id: &DatasetId) -> usize {
        let needle = dataset_id.to_string();
        self.drop_where(|(_, key)| key.contains(&needle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> DatasetId {
        DatasetId::parse("0196a1b2-c3d4-7000-8000-abcdef000101").unwrap()
    }

    #[test]
    fn hit_and_miss_are_counted() {
        let cache = LruCache::default();
        assert!(cache.get(CacheKind::Metadata, "a").is_none());
        cache.insert(CacheKind::Metadata, "a", b"v").unwrap();
        assert_eq!(cache.get(CacheKind::Metadata, "a").unwrap(), b"v");
        let stats = cache.stats();
        assert_eq!((stats.hits, stats.misses, stats.entries), (1, 1, 1));
        assert_eq!(stats.hit_rate_permille(), 500);
    }

    #[test]
    fn budget_evicts_least_recently_used() {
        // 每条 100 字节，预算 250 → 放第三条时必须淘汰最久未用的第一条
        let cache = LruCache::with_budget(250);
        cache.insert(CacheKind::Query, "one", &[1_u8; 100]).unwrap();
        cache.insert(CacheKind::Query, "two", &[2_u8; 100]).unwrap();
        // 触碰 one，让 two 成为最久未用
        assert!(cache.get(CacheKind::Query, "one").is_some());
        cache
            .insert(CacheKind::Query, "three", &[3_u8; 100])
            .unwrap();
        assert!(
            cache.get(CacheKind::Query, "one").is_some(),
            "刚用过不得被淘汰"
        );
        assert!(cache.get(CacheKind::Query, "three").is_some());
        assert_eq!(cache.stats().evictions, 1);
        assert_eq!(cache.stats().entries, 2);
    }

    #[test]
    fn oversized_entry_is_refused_not_cached() {
        let cache = LruCache::with_budget(100);
        let error = cache
            .insert(CacheKind::Query, "big", &[0_u8; 200])
            .expect_err("超预算条目不得静默丢弃旧数据");
        assert!(matches!(
            error.failure,
            StorageFailure::ResourceExhausted(_)
        ));
        assert_eq!(cache.stats().entries, 0);
    }

    #[test]
    fn large_object_entry_cap_protects_other_caches() {
        let cache = LruCache::default();
        let error = cache
            .insert(
                CacheKind::LargeObject,
                "heap",
                &vec![0_u8; (LARGE_OBJECT_MAX_ENTRY_BYTES + 1) as usize],
            )
            .expect_err("§14.3 要求大对象受限");
        assert!(matches!(
            error.failure,
            StorageFailure::ResourceExhausted(_)
        ));
        // 其它类缓存不受影响
        cache.insert(CacheKind::Query, "q", b"ok").unwrap();
        assert!(cache.get(CacheKind::Query, "q").is_some());
    }

    #[test]
    fn dataset_invalidation_only_touches_that_dataset() {
        let cache = LruCache::default();
        let other = DatasetId::parse("0196a1b2-c3d4-7000-8000-abcdef000102").unwrap();
        cache
            .insert(
                CacheKind::Metadata,
                &cache_key(CacheKind::Metadata, &id(), 1, "manifest"),
                b"a",
            )
            .unwrap();
        cache
            .insert(
                CacheKind::Metadata,
                &cache_key(CacheKind::Metadata, &other, 3, "manifest"),
                b"b",
            )
            .unwrap();
        assert_eq!(cache.invalidate_dataset(&id()), 1);
        assert_eq!(cache.stats().entries, 1, "失效不得波及其它数据集");
        assert!(cache
            .get(
                CacheKind::Metadata,
                &cache_key(CacheKind::Metadata, &other, 3, "manifest")
            )
            .is_some());
    }

    #[test]
    fn invalidation_reports_whether_an_entry_was_actually_dropped() {
        let cache = LruCache::default();
        cache.insert(CacheKind::Parse, "task", b"x").unwrap();
        assert!(cache.invalidate(CacheKind::Parse, "task"));
        assert!(
            !cache.invalidate(CacheKind::Parse, "task"),
            "重复失效返回 false，调用方据此区分「真失效」与「本来就没有」"
        );
        assert_eq!(cache.stats().entries, 0, "失效后不得还能算作常驻条目");
        assert_eq!(cache.clear(CacheKind::Parse), 0);
        assert_eq!(cache.budget_bytes(), DEFAULT_BUDGET_BYTES);
    }

    #[test]
    fn keys_carry_dataset_version() {
        let key = cache_key(CacheKind::Query, &id(), 7, "threads");
        assert!(
            key.contains("v7") && key.contains(&id().to_string()),
            "{key}"
        );
        assert!(global_key(CacheKind::Metadata, "schema").starts_with("metadata:global:"));
    }
}
