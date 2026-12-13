//! 两级索引与资源预算（JPA-03-007 §6.4 两阶段、§7.2 类身份、§11.5 预算）。
//!
//! ## 为什么是「两级」而不是一张表
//!
//! §6.4 把 heap 解析切成两个阶段：第一阶段建**结构 + 基础索引**，第二阶段才
//! 构建引用关系。落到实现上是两张规模和生命周期都完全不同的表：
//!
//! | 级别 | 内容 | 规模 | 丢条目的后果 |
//! |---|---|---|---|
//! | 第一级 [`ClassEntry`] | objId → 类名 / 父类 / instance size / 字段声明表 / 继承深度 | 类数量级（真实 dump 1~20 万） | **父类链缺失即无法定位字段边界**，实例只能标 PARTIAL |
//! | 第二级 [`ObjectEntry`] | objId → 记录位置 / 归属类 / shallow / 继承深度 / 是否 Root | 对象数量级（可达千万） | 只影响后续定位，不影响已产出的记录 |
//!
//! 第二级是内存风险所在，因此**必须**受预算约束：`JPA-03-007` §6.3 明令
//! 「无预算不得建立全量索引」。这里的选择是「建索引但带硬预算」——预算耗尽时
//! 停止插入并置 [`HprofIndex::index_exhausted`]，由 `stream.rs` 落成
//! `RESOURCE_LIMIT_EXCEEDED` + 整体 PARTIAL：既不 OOM，也不静默少数据。
//!
//! 第一级不同：**没预算也插**。缺了 CLASS_DUMP 就解不出任何实例的字段边界，
//! 降级为「全量 PARTIAL」比多占几 MB 更糟；因此超限时只记账、不丢弃（见
//! [`HprofIndex::note_class_dump`]）。这条不对称是刻意的，写在此处以免被当成笔误。
//!
//! ## 记账口径
//!
//! [`Budget`] 记的是**估算值**而不是实测值：`HashMap` 的实际占用取决于负载因子与
//! 分配器，规范要求的是「有上限且不越界」。每个条目按「固定部分 + 可变部分」线性
//! 估算并留容量余量（见各 `*_ENTRY_BYTES` 注释）。宁可高估提前降级，也不低估撑爆内存。

use std::collections::{BTreeMap, HashMap, HashSet};

use jpa_parser_core::HprofClassDump;

use crate::heap_records::{field_layout, MAX_CLASS_DEPTH};
use crate::identifier::IdentifierSize;

/// 类条目固定部分估算字节（结构体本身 + HashMap 槽位摊薄 + 两个 Vec 的头）。
const CLASS_ENTRY_BYTES: u64 = 128;
/// 每条实例字段声明的估算字节（type_code + name key + Vec 倍增余量）。
const CLASS_FIELD_BYTES: u64 = 16;
/// constant pool / static field 每条的估算字节（只为量级，不参与精确对账）。
const CLASS_TABLE_ENTRY_BYTES: u64 = 8;
/// 对象条目估算字节（`ObjectEntry` 48 字节 + `HashMap` 槽位与增长摊薄）。
///
/// 公开给入口体检做**预算预告**（**D-389**）：`data inspect` 需要在不解析全文件的
/// 前提下判断「这份堆按当前 `memory_limit_bytes` 装不进索引」，用的就是这个系数。
pub const OBJECT_ENTRY_BYTES: u64 = 64;
/// 字符串条目的固定估算字节（`String` 头 + 槽位；长度另计）。
const STRING_ENTRY_BYTES: u64 = 48;
/// root 集合每个新条目的估算字节（`HashSet<u64>` 槽位摊薄）。
const ROOT_ENTRY_BYTES: u64 = 24;

/// 深度未知哨兵。
///
/// 不能用 0：0 是「`java.lang.Object`，链到此为止」的确定结论，把未知写成 0
/// 会让下游把「层次不明」读成「根类」（§8.5 第 3 类的误判来源）。
pub const DEPTH_UNKNOWN: u32 = u32::MAX;

/// 索引内存预算（§11.5 七项预算里的「内存」与「对象数」两项）。
#[derive(Debug, Clone)]
pub struct Budget {
    limit: u64,
    used: u64,
    exhausted: bool,
}

impl Budget {
    /// 以 `limit` 字节建预算。`limit = 0` 表示**不建第二级索引**（只流式产出记录）。
    pub const fn new(limit: u64) -> Self {
        Self {
            limit,
            used: 0,
            exhausted: false,
        }
    }

    /// 申请 `bytes` 字节；返回 `false` 表示预算已尽，调用方**必须**降级而不是硬插。
    ///
    /// 一旦超限就置位 [`Self::exhausted`]，后续不再重试：反复尝试只会把热点放在
    /// 同一条分支上，且让「哪些对象进了索引」变成随插入顺序变化的不可复现行为。
    pub fn charge(&mut self, bytes: u64) -> bool {
        if self.exhausted {
            return false;
        }
        match self.used.checked_add(bytes) {
            Some(next) if next <= self.limit => {
                self.used = next;
                true
            }
            // 加法溢出与「超过上限」同等处理：都是放不下
            _ => {
                self.exhausted = true;
                false
            }
        }
    }

    /// 已记账的估算字节。
    pub const fn used(&self) -> u64 {
        self.used
    }

    /// 预算上限。
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// 是否曾经超限。
    pub const fn exhausted(&self) -> bool {
        self.exhausted
    }
}

/// 对象节点的类别（写入 [`ObjectEntry::kind`]，也是直方图的分桶键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NodeKind {
    /// `CLASS_DUMP` 声明的类对象
    Class,
    /// `INSTANCE_DUMP`
    Instance,
    /// `OBJECT_ARRAY_DUMP`
    ObjectArray,
    /// `PRIMITIVE_ARRAY_DUMP`
    PrimitiveArray,
}

impl NodeKind {
    /// 稳定标签（入库值；与 `entity_store/hprof.rs` 的映射共用词表）。
    pub const fn label(self) -> &'static str {
        match self {
            NodeKind::Class => "CLASS",
            NodeKind::Instance => "INSTANCE",
            NodeKind::ObjectArray => "OBJECT_ARRAY",
            NodeKind::PrimitiveArray => "PRIMITIVE_ARRAY",
        }
    }
}

/// 第一级索引：类元数据（§7.2 类身份 + §7.3 字段声明表）。
#[derive(Debug, Clone)]
pub struct ClassEntry {
    /// 类名（JVM 内部形式，如 `java.lang.String`）。
    ///
    /// **只有 `LOAD_CLASS` 能给类名**——`CLASS_DUMP` 里没有名字字段。以下两种情况
    /// 都是 `None`，且必须原样暴露而不是编一个名字：
    /// 1. 该 dump 没有对应的 `LOAD_CLASS` 记录；
    /// 2. 字符串条目被预算裁掉（[`HprofIndex::dropped_strings`] 非零）。
    pub name: Option<String>,
    /// 类名的 string id（来自 `LOAD_CLASS`；0 = 未知）
    pub name_string_key: u64,
    /// 类加载序号（来自 `LOAD_CLASS`；`None` = 无 LOAD_CLASS）
    pub class_serial: Option<u32>,
    /// 父类 Class Object ID（0 = 无父类，即 `java.lang.Object`）
    pub super_key: u64,
    /// 类加载器 Object ID（0 = bootstrap）
    pub loader_key: u64,
    /// `CLASS_DUMP` 声明的 instance size（**不含对象头**，§7.6）
    pub instance_size: u32,
    /// 本类声明的实例字段类型码（按声明顺序；父类字段由 [`HprofIndex::layout_for`] 拼接）
    pub field_types: Vec<u8>,
    /// 与 [`Self::field_types`] 等长的字段名 string id
    pub field_name_keys: Vec<u64>,
    /// 继承深度（`java.lang.Object` = 0；[`DEPTH_UNKNOWN`] = 链断裂或环）
    pub depth: u32,
    /// `CLASS_DUMP` 子记录的原始字节位置（u64::MAX = 只由 LOAD_CLASS 得知）
    pub record_offset: u64,
}

impl Default for ClassEntry {
    fn default() -> Self {
        Self {
            name: None,
            name_string_key: 0,
            class_serial: None,
            super_key: 0,
            loader_key: 0,
            instance_size: 0,
            field_types: Vec::new(),
            field_name_keys: Vec::new(),
            depth: DEPTH_UNKNOWN,
            record_offset: u64::MAX,
        }
    }
}

/// 第二级索引：对象条目（objId → 位置 / 类 / 深度，§6.4 第一阶段的产出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectEntry {
    /// objId（与 map 键同值；镜像存放是为了让 `is_gc_root` 之类的更新能回写自身）
    pub object_key: u64,
    /// 归属类（数组时为 array class；0 = 未知）
    pub class_key: u64,
    /// 子记录原始字节位置（§3.6 第 3 条「保留原始记录位置」）
    pub record_offset: u64,
    /// Shallow 字节数（instance size / 元素数 × 宽度；**不含 JVM 对象头**，§7.6）
    pub shallow: u64,
    /// 节点类别
    pub kind: NodeKind,
    /// 归属类的继承深度（未知时为 [`DEPTH_UNKNOWN`]，不得填 0 冒充 `Object`）
    pub depth: u32,
    /// 是否被至少一条 GC Root 记录指向
    pub is_gc_root: bool,
}

/// 引用完整性计数（§8.5 六类检测 + §7.4 第 10 项的降级判据）。
///
/// 任一项非零都必须把快照标 `PARTIAL`。但「有一条 dangling 引用」与
/// 「整个 dump 解析失败」是两个结论：前者数据可用只是不完整，后者无数据可用——
/// 因此本结构只用于降级判定，不参与「解析失败」的错误路径。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Integrity {
    /// Root 记录指向不存在的对象
    pub dangling_roots: u64,
    /// 实例/数组字段引用不存在的对象（= `raw − resolved`，P5 入口 **R-50** 的双口径）
    pub dangling_references: u64,
    /// 被引用为类但没有 CLASS_DUMP 的类
    pub unknown_classes: u64,
    /// 同一 objId 被多条记录声明（后声明者胜，但必须留痕）
    pub duplicate_objects: u64,
    /// 父类链上出现环或超过 [`MAX_CLASS_DEPTH`]
    pub super_chain_cycles: u64,
    /// 实例 payload 长度与字段布局算出的字节数不一致
    pub layout_mismatch: u64,
    /// objId = 0 的无效对象声明 / 无效根
    pub null_object_ids: u64,
}

impl Integrity {
    /// 是否存在任一条完整性问题（决定快照图标 `PARTIAL`，§8.5 末段）。
    pub const fn is_degraded(&self) -> bool {
        self.total() > 0
    }

    /// 问题总数（写进 issue 文本，让「降级了多少」可量化）。
    pub const fn total(&self) -> u64 {
        self.dangling_roots
            + self.dangling_references
            + self.unknown_classes
            + self.duplicate_objects
            + self.super_chain_cycles
            + self.layout_mismatch
            + self.null_object_ids
    }
}

/// 两阶段解析的索引集合（第一遍扫描的产物）。
#[derive(Debug)]
pub struct HprofIndex {
    idsize: IdentifierSize,
    budget: Budget,
    strings: HashMap<u64, String>,
    /// `LOAD_CLASS` 的 class object id → name string id
    class_name_keys: HashMap<u64, u64>,
    classes: HashMap<u64, ClassEntry>,
    objects: HashMap<u64, ObjectEntry>,
    /// 被 Root 记录指向的 objId（去重集合；条数另走 [`Self::root_counts`]）
    root_keys: HashSet<u64>,
    /// root 类型 → 条数（词表与 `tests/fixtures/scripts/hprof-census.py` 逐字对齐，
    /// P3 **D-36**：词表不一致会让活体对照全线误判）
    /// 键取 `String` 而不是 `&'static str`：`GC_ROOT_INFO` 的内部 root type 未登记时要
    /// 落 `gc_root_info_0xNN` 这类动态标签（§3.6 第 4 条「不得伪装成已识别」）。
    /// 已登记部分的取值仍逐字来自 `heap_records::root_name`，与 census 词表一致。
    root_counts: BTreeMap<String, u64>,
    /// 被预算裁掉的字符串条目数
    pub dropped_strings: u64,
    /// 被预算裁掉的对象条目数
    pub dropped_objects: u64,
    /// 索引是否已因预算耗尽而停止插入第二级
    pub index_exhausted: bool,
    /// 观察到的对象声明总数（含被裁掉的，用于记录数对账）
    pub objects_observed: u64,
    /// 观察到的 root 记录总数（含指向同一对象的重复 root）
    pub roots_observed: u64,
    /// 观察到的 CLASS_DUMP 条数
    pub class_dumps_observed: u64,
    /// 完整性计数
    pub integrity: Integrity,
}

impl HprofIndex {
    /// 预算已用字节（§6.5 检查点的 `budget` 字段）。委托给 [`Budget::used`]。
    #[must_use]
    pub fn budget_used(&self) -> u64 {
        self.budget.used()
    }

    /// 以 header 宽度与内存预算建索引。
    pub fn new(idsize: IdentifierSize, budget: Budget) -> Self {
        Self {
            idsize,
            budget,
            strings: HashMap::new(),
            class_name_keys: HashMap::new(),
            classes: HashMap::new(),
            objects: HashMap::new(),
            root_keys: HashSet::new(),
            root_counts: BTreeMap::new(),
            dropped_strings: 0,
            dropped_objects: 0,
            index_exhausted: false,
            objects_observed: 0,
            roots_observed: 0,
            class_dumps_observed: 0,
            integrity: Integrity::default(),
        }
    }

    /// header 宽度（后续对账需要）。
    pub const fn identifier_size(&self) -> IdentifierSize {
        self.idsize
    }

    /// 已记账字节。
    pub const fn used_bytes(&self) -> u64 {
        self.budget.used()
    }

    /// 预算上限。
    pub const fn budget_limit(&self) -> u64 {
        self.budget.limit()
    }

    /// 类表只读视图。
    pub fn classes(&self) -> &HashMap<u64, ClassEntry> {
        &self.classes
    }

    /// 对象表只读视图。
    pub fn objects(&self) -> &HashMap<u64, ObjectEntry> {
        &self.objects
    }

    /// root 集合只读视图（图构建侧接入虚拟超级根时用）。
    pub fn root_keys(&self) -> &HashSet<u64> {
        &self.root_keys
    }

    /// root 类型计数（按规范名）。
    pub fn root_counts(&self) -> &BTreeMap<String, u64> {
        &self.root_counts
    }

    /// 记一条 UTF8 字符串；超预算时丢弃并计数（字符串是可选增强，不报错）。
    pub fn note_string(&mut self, key: u64, text: &str) {
        let cost = STRING_ENTRY_BYTES + text.len() as u64;
        if !self.budget.charge(cost) {
            self.dropped_strings += 1;
            self.index_exhausted = true;
            return;
        }
        if self.strings.insert(key, text.to_string()).is_some() {
            // 同一 string id 重复声明：后到者覆盖。这是 §8.5 第 4 类的完整性事实。
            self.integrity.duplicate_objects += 1;
        }
    }

    /// 取字符串（被裁掉时 `None`）。
    pub fn string_of(&self, key: u64) -> Option<&str> {
        self.strings.get(&key).map(String::as_str)
    }

    /// 记一条 `LOAD_CLASS`：类名的唯一权威来源（§7.2）。
    pub fn note_load_class(&mut self, class_object_key: u64, serial: u32, name_string_key: u64) {
        self.class_name_keys
            .insert(class_object_key, name_string_key);
        let entry = self.classes.entry(class_object_key).or_default();
        entry.name_string_key = name_string_key;
        entry.class_serial = Some(serial);
        if entry.name.is_none() {
            entry.name = self.strings.get(&name_string_key).cloned();
        }
    }

    /// 记一条 `CLASS_DUMP`（§7.2 类身份 + §7.3 字段声明表）。
    ///
    /// 与 `LOAD_CLASS` 落到同一条 [`ClassEntry`] 上：两条记录给的是同一个类的
    /// 不同侧面，谁先到都必须能合并（HotSpot 先写 LOAD_CLASS，其它实现不保证）。
    pub fn note_class_dump(&mut self, dump: &HprofClassDump) {
        self.class_dumps_observed += 1;
        let cost = CLASS_ENTRY_BYTES
            + CLASS_FIELD_BYTES * dump.instance_fields.len() as u64
            + CLASS_TABLE_ENTRY_BYTES
                * (dump.constant_pool.len() + dump.static_fields.len()) as u64;
        // 第一级索引「超限也插」：丢弃会让全量实例标 PARTIAL，比多占内存更糟
        if !self.budget.charge(cost) {
            self.index_exhausted = true;
        }
        let name_key = self
            .class_name_keys
            .get(&dump.class_key)
            .copied()
            .unwrap_or(0);
        let name = self.strings.get(&name_key).cloned();
        let entry = self.classes.entry(dump.class_key).or_default();
        entry.super_key = dump.super_class_key;
        entry.loader_key = dump.class_loader_key;
        entry.instance_size = dump.instance_size;
        entry.field_types = dump.instance_fields.iter().map(|f| f.type_code).collect();
        entry.field_name_keys = dump
            .instance_fields
            .iter()
            .map(|f| f.name_string_key)
            .collect();
        if entry.name.is_none() {
            entry.name = name;
        }
        if entry.name_string_key == 0 {
            entry.name_string_key = name_key;
        }
        if entry.record_offset == u64::MAX {
            entry.record_offset = dump.source_record_offset;
        }
    }

    /// 记一条 §3.6 的 `CLASS_DUMP_INFO`：类名的**补充**来源。
    ///
    /// 只在类还没有名字时才生效——`LOAD_CLASS` 是权威来源（§7.2），
    /// 用扩展记录覆盖它会把正确值换成可能不完整的值。
    pub fn note_class_dump_info(&mut self, class_key: u64, name_string_key: u64) {
        if name_string_key == 0 {
            return;
        }
        let entry = self.classes.entry(class_key).or_default();
        if entry.name_string_key == 0 {
            entry.name_string_key = name_string_key;
        }
        if entry.name.is_none() {
            entry.name = self.strings.get(&name_string_key).cloned();
        }
    }

    /// 解析类名：`LOAD_CLASS` 的字符串优先；无名字时返回 `None`（不得编）。
    pub fn class_name(&self, class_key: u64) -> Option<&str> {
        self.classes
            .get(&class_key)
            .and_then(|entry| entry.name.as_deref())
    }

    /// 第一遍扫描结束后回填类名。
    ///
    /// 为什么需要单独一步：`note_load_class` / `note_class_dump` 只能看到**当时**已在表
    /// 里的字符串，而 HPROF 不保证 `UTF8` 记录先于引用它的 `LOAD_CLASS` 出现。不回填的
    /// 症状是「部分类有名、部分无名」，且集顺序相关——比全部无名更难诊断。
    pub fn finalize_names(&mut self) {
        let pending: Vec<u64> = self
            .classes
            .iter()
            .filter(|(_, entry)| entry.name.is_none())
            .map(|(key, _)| *key)
            .collect();
        for key in pending {
            let string_key = self
                .classes
                .get(&key)
                .map(|entry| entry.name_string_key)
                .filter(|sk| *sk != 0)
                .or_else(|| {
                    self.class_name_keys
                        .get(&key)
                        .copied()
                        .filter(|sk| *sk != 0)
                });
            let name = string_key.and_then(|sk| self.strings.get(&sk).cloned());
            if let Some(name) = name {
                if let Some(entry) = self.classes.get_mut(&key) {
                    entry.name = Some(name);
                }
            }
        }
    }

    /// 该类是否有 CLASS_DUMP（`unknown_classes` 的判据）。
    pub fn has_class(&self, class_key: u64) -> bool {
        self.classes.contains_key(&class_key)
    }

    /// 第二遍扫描前调用：算出每个类的继承深度并检出父类环（§7.2「类层次」）。
    ///
    /// 必须等**全部** CLASS_DUMP 落表后再算：HotSpot 不保证父类先于子类出现，
    /// 早算会把「父类还没读到」错读成「没有父类」。
    pub fn finalize_depths(&mut self) {
        let keys: Vec<u64> = self.classes.keys().copied().collect();
        for key in keys {
            self.resolve_depth(key);
        }
    }

    /// 沿父类链迭代求深度（递归会在一千层畸形链上爆栈，fuzz 输入即触发）。
    fn resolve_depth(&mut self, key: u64) {
        let mut chain: Vec<u64> = Vec::new();
        let mut current = key;
        // `base`：链上第一个「深度已知」节点给出的基准；`None` = 链断裂或成环
        let base = loop {
            let Some(entry) = self.classes.get(&current) else {
                break None;
            };
            if entry.depth != DEPTH_UNKNOWN {
                break Some(entry.depth);
            }
            if entry.super_key == 0 {
                break Some(0);
            }
            if chain.contains(&current) || chain.len() as u32 >= MAX_CLASS_DEPTH {
                self.integrity.super_chain_cycles += 1;
                break None;
            }
            chain.push(current);
            current = entry.super_key;
        };
        // 回填：`chain` 是自入口向上走的顺序，逆序回填才能让「靠近基准的节点」先拿到值
        for (offset, node) in chain.iter().rev().enumerate() {
            if let Some(entry) = self.classes.get_mut(node) {
                entry.depth = base.map_or(DEPTH_UNKNOWN, |value| value + offset as u32 + 1);
            }
        }
    }

    /// 把类的继承深度下传给对象节点（§6.4 第一阶段收尾的第三步）。
    ///
    /// 必须排在 [`Self::finalize_depths`] 之后：类深度本身要等全表就位才能算。
    /// 这里不能直接 `values_mut()` 边读边写——同一 `HashMap` 的借用会冲突，
    /// 因此先快照一份 `class_key → depth`，再逐条回填（数千万对象时多一张小表，
    /// 容量按类数而不是按对象数算，§11.5 内存预算不受影响）。
    pub fn finalize_object_depths(&mut self) {
        let depths: HashMap<u64, u32> = self
            .classes
            .iter()
            .map(|(key, entry)| (*key, entry.depth))
            .collect();
        for entry in self.objects.values_mut() {
            if let Some(depth) = depths.get(&entry.class_key) {
                entry.depth = *depth;
            }
        }
    }

    /// 实例字段布局：本类 + 父类链的类型码（§7.3 末段）。
    ///
    /// 返回 `None` = 父类链上有 CLASS_DUMP 缺失，此时**不得猜**字段边界，
    /// 调用方把该实例标 `layout_partial`。
    pub fn layout_for(&self, class_key: u64) -> Option<Vec<u8>> {
        field_layout(class_key, &self.classes)
    }

    /// 字段布局 + 逐字段的名称 string id（两者等长；§7.3 的字段名与类型码交错存放）。
    ///
    /// [`Self::layout_for`] 只能定边界，落库侧还需要字段名才能产出可读的
    /// `domain::memory::ObjectField`，因此这里把两条表沿父类链拼成同序的两列。
    /// 布局不可得（父类链断裂 / 超深 / 成环）时返回 `None`，与 [`Self::layout_for`]
    /// 同口径——**不得用「类型码全按 object」兜底**，那会让整份 dump 的引用边凭空多出若干条。
    pub fn layout_names_for(&self, class_key: u64) -> Option<(Vec<u8>, Vec<u64>)> {
        let mut types = Vec::new();
        let mut names = Vec::new();
        let mut current = Some(class_key);
        let mut hops = 0u32;
        while let Some(key) = current {
            if hops > MAX_CLASS_DEPTH {
                return None;
            }
            let entry = self.classes.get(&key)?;
            // 两条表按构造等长；真出现不等长（畸形写入）时按短的一边取，
            // 余下的类型码留空由调用方按 unattributed 记账，不猜名字。
            let take = entry.field_types.len().min(entry.field_name_keys.len());
            types.extend_from_slice(&entry.field_types[..take]);
            names.extend_from_slice(&entry.field_name_keys[..take]);
            current = (entry.super_key != 0).then_some(entry.super_key);
            hops += 1;
        }
        Some((types, names))
    }

    /// 记一个对象节点；预算耗尽时只计数不插入（第二级索引可裁剪）。
    pub fn note_object(&mut self, mut entry: ObjectEntry) {
        self.objects_observed += 1;
        if entry.object_key == 0 {
            // objId 为 0 不是对象：不得建节点（负例件 malformed-null-root 的判据）
            self.integrity.null_object_ids += 1;
            return;
        }
        entry.is_gc_root |= self.root_keys.contains(&entry.object_key);
        if !self.budget.charge(OBJECT_ENTRY_BYTES) {
            self.dropped_objects += 1;
            self.index_exhausted = true;
            return;
        }
        let replaced = self.objects.insert(entry.object_key, entry);
        if replaced.is_some() {
            // 同一 objId 重复声明：后声明者覆盖位置与 shallow，但 root 事实不可丢
            self.integrity.duplicate_objects += 1;
            if let Some(previous) = replaced {
                if previous.is_gc_root {
                    if let Some(current) = self.objects.get_mut(&entry.object_key) {
                        current.is_gc_root = true;
                    }
                }
            }
        }
    }

    /// 记一条 GC Root 事实（§6.1：root 不是节点，是「某个对象是根」的属性）。
    pub fn note_root(&mut self, object_key: u64, kind: &str) {
        self.roots_observed += 1;
        *self.root_counts.entry(kind.to_string()).or_insert(0) += 1;
        if object_key == 0 {
            // 无效根：计数并留痕，不得当成「0 号对象」（POC-04 §7.4 第 8 项）
            self.integrity.null_object_ids += 1;
            return;
        }
        if !self.budget.charge(ROOT_ENTRY_BYTES) {
            self.index_exhausted = true;
            return;
        }
        if self.root_keys.insert(object_key) {
            if let Some(entry) = self.objects.get_mut(&object_key) {
                entry.is_gc_root = true;
            }
        }
    }

    /// root 集合里指向不存在对象的条数（§8.5 第 1 类）。
    ///
    /// **必须在两遍扫描都结束后调用**：第一遍只收了 root，对象表要等第二遍才完整。
    pub fn count_dangling_roots(&mut self) -> u64 {
        let missing = self
            .root_keys
            .iter()
            .filter(|key| !self.objects.contains_key(key))
            .count() as u64;
        self.integrity.dangling_roots = missing;
        missing
    }

    /// 类总数（§6.5 检查点第 2 项）。
    pub fn class_count(&self) -> u64 {
        self.classes.len() as u64
    }

    /// 已索引对象数（≠ 观察到的对象数，差额是 [`Self::dropped_objects`]）。
    pub fn indexed_object_count(&self) -> u64 {
        self.objects.len() as u64
    }
}
