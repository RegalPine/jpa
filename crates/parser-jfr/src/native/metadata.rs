//! Metadata 解析（§6.2 第 3 项）：字符串池 + 元素树 → 类型表。
//!
//! 权威依据：`jdk.jfr.internal.{MetadataReader,MetadataDescriptor,MetadataWriter}`。
//! 二进制布局（`MetadataReader` 构造顺序）：
//!
//! ```text
//! 事件头: size(varint) typeId(varint=0) startTicks(varint) duration(varint) metadataId(varint)
//! 字符串池: int size, size 个 string（自带池，编码 2 指回本池更早的索引）
//! 元素树（递归 createElement）:
//!   name        = pool[int]
//!   attributes  = int count, 每项 (nameIdx, valueIdx) 两个 pool 索引
//!   children    = int count, 递归
//! 根元素有两个子: "metadata"（含 class/field/setting/annotation）与
//!                "region"（gmtOffset / dst / locale）
//! ```
//!
//! 属性名常量逐条取自 `MetadataDescriptor` / `MetadataReader`（**根元素下类型
//! 元素的标签是 `class` 而不是 `type`**，字段类型 id 的属性名也叫 `class`）：
//! `class`/`field`/`setting`/`annotation`、`id`/`name`/`superType`/`simpleType`/
//! `dimension`/`constantPool`/`defaultValue`。
//!
//! 与 Java 的另一处一致性要求：`Type.getFields()` **只做本类型声明的字段**，
//! 不合并父类字段，因此事件 payload 的字段顺序就是 metadata 里的声明顺序。

use std::collections::HashMap;

use super::{
    strings::{self, EncodingStats},
    Error, Input, Result, CHECKPOINT_TYPE_ID, METADATA_TYPE_ID,
};

/// 类型元素的标签名（`MetadataDescriptor.ELEMENT_TYPE`）。
pub const ELEMENT_TYPE: &str = "class";
pub const ELEMENT_FIELD: &str = "field";
pub const ELEMENT_SETTING: &str = "setting";
pub const ELEMENT_ANNOTATION: &str = "annotation";
pub const ATTR_ID: &str = "id";
pub const ATTR_NAME: &str = "name";
pub const ATTR_SUPER_TYPE: &str = "superType";
pub const ATTR_TYPE_ID: &str = "class";
pub const ATTR_DIMENSION: &str = "dimension";
pub const ATTR_CONSTANT_POOL: &str = "constantPool";
pub const ATTR_SIMPLE_TYPE: &str = "simpleType";
pub const ATTR_GMT_OFFSET: &str = "gmtOffset";
pub const ATTR_DST: &str = "dst";
pub const ATTR_LOCALE: &str = "locale";
/// 事件类型的 superType（`Type.SUPER_TYPE_EVENT = Event.class.getName()`）。
pub const SUPER_TYPE_EVENT: &str = "jdk.jfr.Event";
/// 事件头时间字段名（`EventInstrumentation.FIELD_DURATION` 等）。
pub const FIELD_START_TIME: &str = "startTime";
pub const FIELD_DURATION: &str = "duration";
/// 元素树递归深度上限（正常树深 ≤ 4，损坏文件必须在此熔断）。
pub const MAX_ELEMENT_DEPTH: u32 = 32;

/// 一个 metadata 元素（保留原树，golden 层要按元素名/属性直接对账）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Element>,
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn long_attribute(&self, name: &str, default: i64) -> i64 {
        self.attribute(name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    pub fn elements(&self, name: &str) -> Vec<&Element> {
        self.children.iter().filter(|c| c.name == name).collect()
    }

    pub fn has_attribute(&self, name: &str) -> bool {
        self.attributes.iter().any(|(n, _)| n == name)
    }

    /// 树深（不含根自身）。
    pub fn depth(&self) -> u32 {
        self.children
            .iter()
            .map(Element::depth)
            .max()
            .map_or(0, |d| d + 1)
    }

    /// 子树元素总数（含自身）。
    pub fn size(&self) -> usize {
        1 + self.children.iter().map(Element::size).sum::<usize>()
    }
}

/// 字段声明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    /// 字段类型 id（属性 `class`）。
    pub type_id: u64,
    /// > 0 表示数组（维度即数组层数）。
    pub dimension: u32,
    /// 属性 `constantPool` 存在 ⇒ 该字段值是常量池 key，不是内联结构。
    pub constant_pool: bool,
}

/// 类型声明（对应 `jdk.jfr.internal.Type`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDef {
    pub id: u64,
    pub name: String,
    pub super_type: Option<String>,
    pub simple_type: bool,
    pub fields: Vec<FieldDef>,
    /// 该类型上声明的 annotation 类型 id 列表（仅计数用）。
    pub annotations: Vec<u64>,
    /// 字段里是否出现名为 `duration` 的声明（决定 payload 是否多读一个 varint）。
    pub has_duration: bool,
}

impl TypeDef {
    pub fn is_event(&self) -> bool {
        self.super_type.as_deref() == Some(SUPER_TYPE_EVENT)
    }

    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// payload 解析要从第几个字段开始（`EventParser.startIndex` 的同型规则）。
    ///
    /// Java: `startIndex = hasDuration ? 2 : 1`——即 metadata 里事件类型的
    /// `startTime`（以及存在时的 `duration`）声明在**最前面**，其值来自事件头。
    pub fn payload_start_index(&self) -> usize {
        if self.has_duration {
            2
        } else {
            1
        }
    }

    /// 自检：头字段是否真在声明序最前（不在则说明该类型不符合 JDK 约定，
    /// 必须显式暴露而不是照猜解码）。
    pub fn header_field_anomaly(&self) -> Option<String> {
        let first = self.fields.first().map(|f| f.name.as_str());
        if first != Some(FIELD_START_TIME) {
            return Some(format!(
                "{}: 首字段是 {:?} 而非 {FIELD_START_TIME}",
                self.name, first
            ));
        }
        if self.has_duration {
            let second = self.fields.get(1).map(|f| f.name.as_str());
            if second != Some(FIELD_DURATION) {
                return Some(format!(
                    "{}: 声明了 {FIELD_DURATION} 但不在第 2 位（实际第 2 位 {:?}）",
                    self.name, second
                ));
            }
        }
        None
    }
}

/// 一个 chunk 的 metadata 解析结果。
#[derive(Debug, Clone)]
pub struct Metadata {
    /// metadata 自带字符串池（元素名与属性值都靠它）。
    pub pool: Vec<String>,
    /// 根元素（其 name 在 JDK 里是 "metadata-root"，不保证，故只按子元素定位）。
    pub root: Element,
    /// id → 类型。
    pub types: HashMap<u64, TypeDef>,
    /// 声明顺序（报告输出稳定）。
    pub type_order: Vec<u64>,
    /// 事件类型 id 列表（superType == jdk.jfr.Event）。
    pub event_ids: Vec<u64>,
    pub gmt_offset: i64,
    pub dst: i64,
    pub locale: String,
    /// 时间戳字段 id（`ATTRIBUTE_ID` 为 0 的 metadata 事件本身之外的校验用）。
    pub metadata_id: i64,
    pub start_ticks: i64,
    pub duration_ticks: i64,
    /// 池中出现 NULL 编码的次数（Java 侧会往池里塞 null，本实现以空串占位并计数）。
    pub null_pool_entries: u64,
    pub string_stats: EncodingStats,
}

impl Metadata {
    /// 只含类型表的最小 `Metadata`（合成用例与 golden 层用）。
    ///
    /// 真实样本始终走 [`parse_metadata_event`]，该构造器不参与生产路径。
    pub fn for_types(types: Vec<TypeDef>) -> Self {
        let order = types.iter().map(|t| t.id).collect::<Vec<_>>();
        let map = types
            .into_iter()
            .map(|t| (t.id, t))
            .collect::<HashMap<_, _>>();
        let event_ids = {
            let mut ids: Vec<u64> = map
                .values()
                .filter(|t| t.is_event())
                .map(|t| t.id)
                .collect();
            ids.sort_unstable();
            ids
        };
        Self {
            pool: Vec::new(),
            root: Element {
                name: "root".into(),
                attributes: Vec::new(),
                children: Vec::new(),
            },
            event_ids,
            types: map,
            type_order: order,
            gmt_offset: 0,
            dst: 0,
            locale: String::new(),
            metadata_id: 0,
            start_ticks: 0,
            duration_ticks: 0,
            null_pool_entries: 0,
            string_stats: EncodingStats::default(),
        }
    }

    pub fn type_of(&self, id: u64) -> Option<&TypeDef> {
        self.types.get(&id)
    }

    pub fn event(&self, id: u64) -> Option<&TypeDef> {
        self.types.get(&id).filter(|t| t.is_event())
    }

    pub fn type_name(&self, id: u64) -> String {
        self.types
            .get(&id)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("unknown({id})"))
    }

    /// 类型表的内容摘要（FNV-1a 64，覆盖 id/名称/字段声明）。
    ///
    /// 用途：判定「相邻 chunk 的类型表真的没变」。**不能用 `metadataId` 相等代替**：
    /// id 是录制内编号，两份不同录制的首 chunk 都是 `metadataId=1` 但表内容完全不同
    /// （two.jfr 实测：[1,1] 且 ActiveRecording/DirectBufferStatistics 的 id 互换）。
    pub fn table_digest(&self) -> u64 {
        fn mix(h: &mut u64, bytes: &[u8]) {
            for b in bytes {
                *h ^= *b as u64;
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        mix(&mut h, &self.metadata_id.to_le_bytes());
        // 按 type_order 的声明顺序走，保证同一张表得到同一个值、且对顺序敏感。
        for id in &self.type_order {
            mix(&mut h, &id.to_le_bytes());
            let Some(t) = self.types.get(id) else {
                mix(&mut h, b"<missing>");
                continue;
            };
            mix(&mut h, t.name.as_bytes());
            mix(&mut h, &[t.simple_type as u8]);
            if let Some(s) = &t.super_type {
                mix(&mut h, s.as_bytes());
            }
            mix(&mut h, b"|");
            for f in &t.fields {
                mix(&mut h, f.name.as_bytes());
                mix(&mut h, &f.type_id.to_le_bytes());
                mix(&mut h, &f.dimension.to_le_bytes());
                mix(&mut h, &[f.constant_pool as u8, b',']);
            }
            mix(&mut h, b";");
        }
        h
    }

    pub fn class_count(&self) -> usize {
        self.root
            .elements("metadata")
            .first()
            .map_or(0, |m| m.elements(ELEMENT_TYPE).len())
    }

    pub fn field_count(&self) -> usize {
        self.types.values().map(|t| t.fields.len()).sum()
    }

    pub fn annotation_count(&self) -> usize {
        self.types.values().map(|t| t.annotations.len()).sum()
    }

    /// 按类型名查 id（`java.lang.String` 的池归属、`jdk.types.*` 的抽取用）。
    pub fn id_of_name(&self, name: &str) -> Option<u64> {
        self.types.values().find(|t| t.name == name).map(|t| t.id)
    }

    /// 按类型名列出**全部** id（升序）。
    ///
    /// 多 chunk 文件里每个 chunk 自带一张类型表，同一类型名在不同 chunk 可以拿到
    /// 不同 id（two.jfr 实测 `jdk.ActiveSetting` 同时是 1478 与 1506），因此
    /// 「名 → 唯一 id」的假设只在单 chunk 文件上成立。层 (2) 对账必须按本方法
    /// 把同名 id 的计数汇总，否则会把 A chunk 的计数去比 B chunk 的行。
    pub fn ids_of_name(&self, name: &str) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .types
            .values()
            .filter(|t| t.name == name)
            .map(|t| t.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// 字符串常量池归属的 type id。`StringParser` 为 `java.lang.String`
    /// 单独建一张 ConstantMap，所以编码 2 的 key 必须查这张池。
    pub fn string_type_id(&self) -> Option<u64> {
        self.id_of_name("java.lang.String")
    }

    /// 被声明为常量池字段的类型 id 集合（§6.2 第 4 项要建的池）。
    pub fn constant_pool_type_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .types
            .values()
            .flat_map(|t| {
                t.fields
                    .iter()
                    .filter(|f| f.constant_pool)
                    .map(|f| f.type_id)
            })
            .collect();
        ids.push(CHECKPOINT_TYPE_ID); // checkpoint 自带类型
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// 解析 metadata 事件体。`input` 必须停在**事件头 size 处**（chunk 的
/// `metadataPosition`），返回时停在事件体末尾。
pub fn parse_metadata_event(input: &mut Input<'_>) -> Result<Metadata> {
    let _size = input.read_long()?; // 事件体长度，用于跳过；此处按顺序读完
    let type_id = input.read_long()? as u64;
    if type_id != METADATA_TYPE_ID {
        return Err(Error::UnknownType {
            id: type_id,
            field: "metadata 事件头 typeId 应为 0".into(),
        });
    }
    let start_ticks = input.read_long()?;
    let duration_ticks = input.read_long()?;
    let metadata_id = input.read_long()?;
    let pool_size = input.read_int()?;
    if pool_size < 0 {
        return Err(Error::Truncated {
            need: pool_size as usize,
            have: input.remaining(),
        });
    }
    if pool_size as usize > input.remaining() {
        // 每个字符串至少 1 字节
        return Err(Error::Truncated {
            need: pool_size as usize,
            have: input.remaining(),
        });
    }
    let mut pool: Vec<String> = Vec::with_capacity(pool_size as usize);
    let mut null_pool_entries = 0u64;
    let mut stats = EncodingStats::default();
    for _ in 0..pool_size {
        let s = strings::read_string(
            input,
            &mut |k| match pool.get(k as usize) {
                Some(v) => Ok(Some(v.clone())),
                None => Err(Error::StringIndexOutOfRange {
                    index: k,
                    size: pool.len(),
                }),
            },
            Some(&mut stats),
        )?;
        match s {
            Some(v) => pool.push(v),
            None => {
                null_pool_entries += 1;
                pool.push(String::new());
            }
        }
    }
    let root = read_element(input, &pool, 0)?;
    let md = root
        .elements("metadata")
        .into_iter()
        .next()
        .ok_or_else(|| Error::MissingElement("metadata".into()))?;
    let region = root
        .elements("region")
        .into_iter()
        .next()
        .ok_or_else(|| Error::MissingElement("region".into()))?;

    let mut types: HashMap<u64, TypeDef> = HashMap::new();
    let mut type_order = Vec::new();
    // declareTypes：先建空类型（字段可能引用尚未 define 的类型）
    for te in md.elements(ELEMENT_TYPE) {
        let id = te.long_attribute(ATTR_ID, -1) as u64;
        let name = te.attribute(ATTR_NAME).unwrap_or("").to_string();
        let super_type = te.attribute(ATTR_SUPER_TYPE).map(str::to_string);
        let simple_type = te.has_attribute(ATTR_SIMPLE_TYPE);
        type_order.push(id);
        types.insert(
            id,
            TypeDef {
                id,
                name,
                super_type,
                simple_type,
                fields: Vec::new(),
                annotations: Vec::new(),
                has_duration: false,
            },
        );
    }
    // defineTypes + annotateTypes（顺序与 Java 一致：先字段后注解）
    for te in md.elements(ELEMENT_TYPE) {
        let id = te.long_attribute(ATTR_ID, -1) as u64;
        let (fields, annotations) = collect_fields_and_annotations(te, &types);
        let has_duration = fields.iter().any(|f| f.name == FIELD_DURATION);
        if let Some(t) = types.get_mut(&id) {
            t.fields = fields;
            t.annotations = annotations;
            t.has_duration = has_duration;
        }
    }
    let event_ids: Vec<u64> = types
        .iter()
        .filter(|(_, t)| t.is_event())
        .map(|(id, _)| *id)
        .collect();

    // `region` 借自 `root`：必须在把 `root` 移入 Metadata 之前把标量取完
    let gmt_offset = region.long_attribute(ATTR_GMT_OFFSET, 1);
    let dst = region.long_attribute(ATTR_DST, 0);
    let locale = region.attribute(ATTR_LOCALE).unwrap_or("").to_string();

    Ok(Metadata {
        pool,
        root,
        event_ids,
        gmt_offset,
        dst,
        locale,
        metadata_id,
        start_ticks,
        duration_ticks,
        null_pool_entries,
        string_stats: stats,
        types,
        type_order,
    })
}

fn collect_fields_and_annotations(
    te: &Element,
    types: &HashMap<u64, TypeDef>,
) -> (Vec<FieldDef>, Vec<u64>) {
    let mut fields = Vec::new();
    for fe in te.elements(ELEMENT_FIELD) {
        let type_id = fe.long_attribute(ATTR_TYPE_ID, -1) as u64;
        // Java 侧类型未定义会抛 IllegalStateException；这里保留 id 让上层显式标 Unsupported
        let _ = types.get(&type_id);
        fields.push(FieldDef {
            name: fe.attribute(ATTR_NAME).unwrap_or("").to_string(),
            type_id,
            dimension: fe.long_attribute(ATTR_DIMENSION, 0).max(0) as u32,
            constant_pool: fe.has_attribute(ATTR_CONSTANT_POOL),
        });
    }
    let annotations = te
        .elements(ELEMENT_ANNOTATION)
        .iter()
        .map(|a| a.long_attribute(ATTR_TYPE_ID, -1) as u64)
        .collect();
    (fields, annotations)
}

fn read_element(input: &mut Input<'_>, pool: &[String], depth: u32) -> Result<Element> {
    if depth > MAX_ELEMENT_DEPTH {
        return Err(Error::DepthLimitExceeded {
            limit: MAX_ELEMENT_DEPTH,
        });
    }
    let name = read_pool_ref(input, pool)?;
    let attribute_count = input.read_int()?;
    if attribute_count < 0 || attribute_count as usize > input.remaining() {
        return Err(Error::Truncated {
            need: attribute_count.max(0) as usize,
            have: input.remaining(),
        });
    }
    let mut attributes = Vec::with_capacity(attribute_count as usize);
    for _ in 0..attribute_count {
        // 二进制顺序是 (name, value)，与 MetadataWriter.writeInt(name) 先写一致
        let k = read_pool_ref(input, pool)?;
        let v = read_pool_ref(input, pool)?;
        attributes.push((k, v));
    }
    let children_count = input.read_int()?;
    if children_count < 0 || children_count as usize > input.remaining() {
        return Err(Error::Truncated {
            need: children_count.max(0) as usize,
            have: input.remaining(),
        });
    }
    let mut children = Vec::with_capacity(children_count as usize);
    for _ in 0..children_count {
        children.push(read_element(input, pool, depth + 1)?);
    }
    Ok(Element {
        name,
        attributes,
        children,
    })
}

fn read_pool_ref(input: &mut Input<'_>, pool: &[String]) -> Result<String> {
    let idx = input.read_int()?;
    match usize::try_from(idx).ok().and_then(|i| pool.get(i)) {
        Some(s) => Ok(s.clone()),
        None => Err(Error::StringIndexOutOfRange {
            index: idx as u64,
            size: pool.len(),
        }),
    }
}

#[cfg(test)]
pub(crate) use tests::synthetic_metadata_event;

#[cfg(test)]
mod tests {
    use super::*;

    /// varint 编码：统一到 [`crate::native::reader::encode_varlong`]。
    fn vi(v: i64) -> Vec<u8> {
        crate::native::reader::encode_varlong(v)
    }

    fn s_utf8(s: &str) -> Vec<u8> {
        let mut v = vec![3u8];
        v.extend_from_slice(&vi(s.len() as i64));
        v.extend_from_slice(s.as_bytes());
        v
    }

    fn s_cp(key: i64) -> Vec<u8> {
        let mut v = vec![2u8];
        v.extend_from_slice(&vi(key));
        v
    }

    /// 手拼一个完整 metadata 事件体（golden 层的构造基元）。
    /// 字符串池索引：见 `POOL`。
    const POOL: &[&str] = &[
        "root",                            // 0
        "metadata",                        // 1
        "class",                           // 2  既是类型元素名也是字段类型属性名
        "field",                           // 3
        "annotation",                      // 4
        "region",                          // 5
        "name",                            // 6
        "id",                              // 7
        "superType",                       // 8
        "dimension",                       // 9
        "constantPool",                    // 10
        "jdk.TestEvent",                   // 11
        "jdk.jfr.Event",                   // 12
        "startTime",                       // 13
        "duration",                        // 14
        "cause",                           // 15
        "long",                            // 16
        "java.lang.String",                // 17
        "1",                               // 18
        "2",                               // 19
        "100",                             // 20
        "3",                               // 21
        "jdk.jfr.Label",                   // 22
        "gmtOffset",                       // 23
        "28800",                           // 24
        "locale",                          // 25
        "en",                              // 26
        "dst",                             // 27
        "0",                               // 28
        "java.lang.annotation.Annotation", // 29 —— 注解类型的 superType
    ];

    fn element(name: i64, attrs: &[(i64, i64)], kids: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vi(name);
        out.extend_from_slice(&vi(attrs.len() as i64));
        for (k, v) in attrs {
            out.extend_from_slice(&vi(*k));
            out.extend_from_slice(&vi(*v));
        }
        out.extend_from_slice(&vi(kids.len() as i64));
        for k in kids {
            out.extend_from_slice(k);
        }
        out
    }

    /// 手拼一个完整 metadata 事件体（golden 层与 `decode` 多 chunk 用例共用）。
    /// 字符串池索引：见 `POOL`。
    pub fn synthetic_metadata_event() -> Vec<u8> {
        let mut body = Vec::new();
        // 事件头
        body.extend_from_slice(&vi(0)); // size 占位（解析时只用来跳过，这里按序读完）
        body.extend_from_slice(&vi(METADATA_TYPE_ID as i64));
        body.extend_from_slice(&vi(277_916_667)); // startTicks
        body.extend_from_slice(&vi(1_000)); // duration
        body.extend_from_slice(&vi(7)); // metadataId
                                        // 字符串池
        body.extend_from_slice(&vi((POOL.len() + 1) as i64)); // 末尾多一个常量池引用项
        for s in POOL {
            body.extend_from_slice(&s_utf8(s));
        }
        body.extend_from_slice(&s_cp(26)); // 索引 28 → "en"，验证编码 2 回查本池
                                           // 元素树
        let class_long = element(2, &[(7, 18), (6, 16)], &[]);
        let class_string = element(2, &[(7, 19), (6, 17)], &[]);
        // jdk.jfr.Label 是注解类型：superType 不是 jdk.jfr.Event，不得计入 event_ids
        let class_label = element(2, &[(7, 21), (6, 22), (8, 29)], &[]);
        let f_start = element(3, &[(6, 13), (2, 18)], &[]);
        let f_duration = element(3, &[(6, 14), (2, 18)], &[]);
        let f_cause = element(3, &[(6, 15), (2, 19), (9, 28), (10, 28)], &[]);
        let ann = element(4, &[(2, 21), (6, 28)], &[]);
        let class_event = element(
            2,
            &[(7, 20), (6, 11), (8, 12)],
            &[f_start, f_duration, f_cause, ann],
        );
        let metadata_el = element(
            1,
            &[],
            &[class_long, class_string, class_label, class_event],
        );
        let region_el = element(5, &[(23, 24), (27, 28), (25, 26)], &[]);
        let root = element(0, &[], &[metadata_el, region_el]);
        body.extend_from_slice(&root);
        body
    }

    #[test]
    fn synthetic_metadata_event_round_trips_to_type_table() {
        let bytes = synthetic_metadata_event();
        let mut i = Input::new(&bytes);
        let md = parse_metadata_event(&mut i).expect("合成 metadata 必须可解");
        // 池：28 个直接字符串 + 1 个编码 2 回查项
        assert_eq!(md.pool.len(), POOL.len() + 1);
        assert_eq!(md.pool[POOL.len()], "en", "编码 2 必须解回本池更早的条目");
        assert_eq!(md.class_count(), 4);
        assert_eq!(md.event_ids, vec![100]);
        let ev = md.event(100).expect("jdk.TestEvent 应为事件类型");
        assert_eq!(ev.name, "jdk.TestEvent");
        assert!(ev.has_duration);
        assert_eq!(ev.payload_start_index(), 2);
        assert_eq!(ev.header_field_anomaly(), None, "头字段位置应符合 JDK 约定");
        assert_eq!(ev.fields.len(), 3);
        assert_eq!(ev.fields[0].name, "startTime");
        assert_eq!(ev.fields[2].name, "cause");
        assert!(ev.fields[2].constant_pool);
        assert_eq!(ev.fields[2].type_id, 2);
        assert_eq!(ev.annotations, vec![3]);
        assert_eq!(md.type_name(1), "long");
        assert_eq!(md.gmt_offset, 28800);
        assert_eq!(md.dst, 0);
        assert_eq!(md.locale, "en");
        assert_eq!(md.metadata_id, 7);
        assert_eq!(md.start_ticks, 277_916_667);
        assert_eq!(md.string_stats.utf8, POOL.len() as u64);
        assert_eq!(md.string_stats.constant_pool, 1);
    }

    fn md_from(bytes: &[u8]) -> Metadata {
        let mut i = Input::new(bytes);
        parse_metadata_event(&mut i).expect("合成 metadata 必须可解")
    }

    #[test]
    fn table_digest_is_stable_and_sensitive_to_declarations() {
        let raw = synthetic_metadata_event();
        let a = md_from(&raw);
        let b = md_from(&raw);
        assert_eq!(a.table_digest(), b.table_digest(), "同一张表必须得同一摘要");

        // 字段名同长度改动（不动任何长度前缀）必须换来不同摘要——这才是
        // 「相邻 chunk 类型表变没变」的可靠判据，metadataId 相等不算。
        let mut changed = raw.clone();
        let at = changed
            .windows(b"cause".len())
            .position(|w| w == b"cause")
            .expect("池里必须有字段名 cause");
        changed[at..at + 5].copy_from_slice(b"causx");
        let c = md_from(&changed);
        assert_eq!(c.metadata_id, a.metadata_id, "metadataId 未动");
        assert_ne!(
            c.table_digest(),
            a.table_digest(),
            "字段名变了 ⇒ 摘要必须变"
        );

        // 声明顺序（type_order）也参与摘要：只换顺序的表不是同一张表
        let mut rev = a.clone();
        rev.type_order.reverse();
        assert_ne!(rev.table_digest(), a.table_digest(), "类型顺序不同应可区分");
    }

    #[test]
    fn wrong_metadata_type_id_is_rejected() {
        let mut bytes = synthetic_metadata_event();
        bytes[1] = 9; // typeId 改成 9
        let mut i = Input::new(&bytes);
        assert!(parse_metadata_event(&mut i).is_err());
    }

    #[test]
    fn pool_size_beyond_buffer_is_truncation() {
        // 在字符串池中途切断：必须在读完池之前报 Truncated，不得 panic
        let mut bytes = synthetic_metadata_event();
        bytes.truncate(40);
        let mut i = Input::new(&bytes);
        assert!(matches!(
            parse_metadata_event(&mut i).unwrap_err(),
            Error::Truncated { .. }
        ));
    }

    #[test]
    fn missing_region_element_is_reported_by_name() {
        // 手工只留 metadata 子树：root -> metadata
        let metadata_el = element(1, &[], &[]);
        let root = element(0, &[], &[metadata_el]);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&vi(0));
        bytes.extend_from_slice(&vi(0));
        bytes.extend_from_slice(&vi(0));
        bytes.extend_from_slice(&vi(0));
        bytes.extend_from_slice(&vi(0));
        bytes.extend_from_slice(&vi(2));
        bytes.extend_from_slice(&s_utf8("root"));
        bytes.extend_from_slice(&s_utf8("metadata"));
        bytes.extend_from_slice(&root);
        let mut i = Input::new(&bytes);
        assert_eq!(
            parse_metadata_event(&mut i).unwrap_err(),
            Error::MissingElement("region".into())
        );
    }

    #[test]
    fn pool_lookup_rejects_out_of_range() {
        // size=2，首个字符串用编码 2 指向不存在的池索引 64
        let body = [0x02u8, 0x02, 0x40, 3, 0x01, b'a'];
        let mut i = Input::new(&body);
        let r = read_string_pool_only(&mut i);
        assert_eq!(
            r.unwrap_err(),
            Error::StringIndexOutOfRange { index: 64, size: 0 }
        );
    }

    fn read_string_pool_only(i: &mut Input<'_>) -> Result<()> {
        let size = i.read_int()?;
        let mut pool: Vec<String> = Vec::new();
        for _ in 0..size {
            let s = strings::read_string(
                i,
                &mut |k| match pool.get(k as usize) {
                    Some(v) => Ok(Some(v.clone())),
                    None => Err(Error::StringIndexOutOfRange {
                        index: k,
                        size: pool.len(),
                    }),
                },
                None,
            )?;
            pool.push(s.unwrap_or_default());
        }
        Ok(())
    }

    #[test]
    fn payload_start_index_follows_java_rule() {
        let mut t = TypeDef {
            id: 1,
            name: "jdk.X".into(),
            super_type: Some(SUPER_TYPE_EVENT.into()),
            simple_type: false,
            fields: vec![FieldDef {
                name: FIELD_START_TIME.into(),
                type_id: 0,
                dimension: 0,
                constant_pool: false,
            }],
            annotations: vec![],
            has_duration: false,
        };
        assert_eq!(t.payload_start_index(), 1);
        assert_eq!(t.header_field_anomaly(), None);
        t.has_duration = true;
        assert_eq!(t.payload_start_index(), 2);
        // duration 不在第 2 位必须报异常（不得按猜测解码）
        let msg = t.header_field_anomaly().unwrap();
        assert!(msg.contains("不在第 2 位"), "{msg}");
        t.fields.push(FieldDef {
            name: FIELD_DURATION.into(),
            type_id: 0,
            dimension: 0,
            constant_pool: false,
        });
        assert_eq!(t.header_field_anomaly(), None);
    }

    #[test]
    fn anomaly_also_fires_when_first_field_is_not_start_time() {
        let t = TypeDef {
            id: 2,
            name: "jdk.Y".into(),
            super_type: Some(SUPER_TYPE_EVENT.into()),
            simple_type: false,
            fields: vec![FieldDef {
                name: "cause".into(),
                type_id: 0,
                dimension: 0,
                constant_pool: true,
            }],
            annotations: vec![],
            has_duration: false,
        };
        assert!(t.header_field_anomaly().unwrap().contains("jdk.Y"));
        assert!(t.is_event());
    }

    #[test]
    fn element_attribute_helpers_match_java_semantics() {
        let e = Element {
            name: "class".into(),
            attributes: vec![("id".into(), "45".into()), ("simpleType".into(), "".into())],
            children: vec![Element {
                name: "field".into(),
                attributes: vec![("name".into(), "duration".into())],
                children: vec![],
            }],
        };
        assert_eq!(e.long_attribute("id", -1), 45);
        assert_eq!(e.long_attribute("missing", 7), 7);
        assert!(e.has_attribute("simpleType"));
        assert_eq!(e.elements(ELEMENT_FIELD).len(), 1);
        assert_eq!(e.depth(), 1);
        assert_eq!(e.size(), 2);
    }

    #[test]
    fn constant_pool_type_ids_include_checkpoint() {
        let mut types = HashMap::new();
        types.insert(
            10,
            TypeDef {
                id: 10,
                name: "jdk.Z".into(),
                super_type: Some(SUPER_TYPE_EVENT.into()),
                simple_type: false,
                fields: vec![FieldDef {
                    name: "thread".into(),
                    type_id: 176,
                    dimension: 0,
                    constant_pool: true,
                }],
                annotations: vec![],
                has_duration: false,
            },
        );
        let md = Metadata {
            pool: vec![],
            root: Element {
                name: "root".into(),
                attributes: vec![],
                children: vec![],
            },
            event_ids: vec![10],
            types,
            type_order: vec![10],
            gmt_offset: 0,
            dst: 0,
            locale: String::new(),
            metadata_id: 0,
            start_ticks: 0,
            duration_ticks: 0,
            null_pool_entries: 0,
            string_stats: EncodingStats::default(),
        };
        assert_eq!(md.constant_pool_type_ids(), vec![1, 176]);
        assert_eq!(md.type_name(10), "jdk.Z");
        assert_eq!(md.type_name(999), "unknown(999)");
        assert_eq!(md.field_count(), 1);
    }
}
