//! 字段值解码（§6.2 第 6 项的核心，被常量池与事件 payload 共用）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.ParserFactory.createParser()` 的分派顺序，
//! 逐条对应：
//!
//! ```text
//! createParser(v, event):
//!   constantPool = isConstantPool(v)
//!   if v.isArray()            → ArrayParser(createParser(element, …, constantPool))   // int size + n 个元素
//!   if constantPool           → EventValueConstantParser / ConstantValueParser        // long key → 查池
//!   if type 有 fields          → CompositeParser                                       // 按声明顺序逐字段
//!   else                      → 基本类型解析器 / StringParser(五编码)
//! ```
//!
//! 两条**易被忽略但会决定字节对齐**的规则：
//! 1. 数组元素的 `constantPool` 标志**继承自字段本身**（Java 用同一 flag 造元素
//!    描述符），所以本模块把 flag 一路传下去，而不是只看元素类型。
//! 2. `simpleType` 类型的解析器会被**降维成它的第 0 个字段解析器**
//!    （`if (t.isSimpleType()) parsers.put(t.getId(), cp.parsers[0])`），
//!    即字节流里没有外层包装。典型是 `jdk.types.Symbol`（只包一个 String）。

use super::constant_pool::Pools;
use super::metadata::{FieldDef, Metadata, TypeDef};
use super::strings;
use super::value::{StructValue, Value};
use super::{Error, Input, Result};

/// 值树递归深度上限。正常 JFR 值树（Struct→Field→Struct）不超过约 6 层，
/// 该上限只为兜住损坏类型定义造成的环。
pub const MAX_VALUE_DEPTH: u32 = 24;

/// 字段解码过程中累计的可观测计数（进报告，用作「解码真的走通了这些路径」的证据）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FieldStats {
    pub arrays: u64,
    pub simple_types: u64,
    pub composites: u64,
    pub constant_refs: u64,
    pub unresolved_refs: u64,
    pub strings: u64,
    pub nulls: u64,
    pub multi_dim: u64,
    pub primitives: [u64; 9],
    /// 五种字符串编码的实际出现分布（证明解码器真的走遍了各分支）。
    pub encodings: super::strings::EncodingStats,
}

/// 原语类型名 → 索引（`primitives` 数组下标）。
pub fn primitive_slot(name: &str) -> Option<usize> {
    match name {
        "boolean" => Some(0),
        "byte" => Some(1),
        "short" => Some(2),
        "char" => Some(3),
        "int" => Some(4),
        "long" => Some(5),
        "float" => Some(6),
        "double" => Some(7),
        "java.lang.String" => Some(8),
        _ => None,
    }
}

impl FieldStats {
    /// 累加另一个阶段/ chunk 的字段统计。
    pub fn merge(&mut self, other: &FieldStats) {
        self.arrays += other.arrays;
        self.simple_types += other.simple_types;
        self.composites += other.composites;
        self.constant_refs += other.constant_refs;
        self.unresolved_refs += other.unresolved_refs;
        self.strings += other.strings;
        self.nulls += other.nulls;
        self.multi_dim += other.multi_dim;
        for (a, b) in self.primitives.iter_mut().zip(other.primitives.iter()) {
            *a += b;
        }
        self.encodings.merge(&other.encodings);
    }
}

pub const PRIMITIVE_NAMES: [&str; 9] = [
    "boolean",
    "byte",
    "short",
    "char",
    "int",
    "long",
    "float",
    "double",
    "java.lang.String",
];

/// 按 metadata 声明读一个字段的值。
pub fn read_field(
    input: &mut Input<'_>,
    md: &Metadata,
    pools: &Pools,
    f: &FieldDef,
    stats: &mut FieldStats,
    depth: u32,
) -> Result<Value> {
    read_value(
        input,
        md,
        pools,
        f.type_id,
        f.dimension,
        f.constant_pool,
        stats,
        depth,
        &f.name,
    )
}

/// 通用入口：`(类型 id, 数组维度, 是否常量池引用)` → 值。
#[allow(clippy::too_many_arguments)]
pub fn read_value(
    input: &mut Input<'_>,
    md: &Metadata,
    pools: &Pools,
    type_id: u64,
    dimension: u32,
    constant_pool: bool,
    stats: &mut FieldStats,
    depth: u32,
    ctx: &str,
) -> Result<Value> {
    if depth > MAX_VALUE_DEPTH {
        return Err(Error::DepthLimitExceeded {
            limit: MAX_VALUE_DEPTH,
        });
    }
    // 1) 数组：先判维度，元素继承 constantPool 标志
    if dimension > 0 {
        if dimension > 1 {
            stats.multi_dim += 1;
        }
        let n = input.read_int()?;
        let need = usize::try_from(n).unwrap_or(usize::MAX);
        // 每个元素至少 1 字节，越界即截断（对齐 ArrayParser 的 `input.require(size, …)`）
        if need > input.remaining() {
            return Err(Error::Truncated {
                need,
                have: input.remaining(),
            });
        }
        stats.arrays += 1;
        let mut items = Vec::with_capacity(need);
        for _ in 0..n {
            items.push(read_value(
                input,
                md,
                pools,
                type_id,
                dimension - 1,
                constant_pool,
                stats,
                depth + 1,
                ctx,
            )?);
        }
        return Ok(Value::Array(items));
    }
    // 2) 常量池引用：读 varint key，查池
    if constant_pool {
        let key = input.read_long()? as u64;
        stats.constant_refs += 1;
        // 必须先查池再判 0：JDK `ConstantMap.get()` 的语义是「查不到值时，
        // id 0 用来表示 null」（源码注释 unless id is 0 which is used to represent
        // null），而枚举池的第一条就是键 0（GD-001：jdk.types.FlagValueOrigin
        // 键 [0,8]，0 => "Default"）。把键 0 短路成 null 会把枚举值读丢。
        return match pools.value(type_id, key) {
            Some(v) => Ok(v.clone()),
            None if key == 0 => {
                stats.nulls += 1;
                Ok(Value::Null)
            }
            // 不得静默丢弃：保留 (type_id, key) 让上层可见（§6.5）
            None => {
                stats.unresolved_refs += 1;
                Ok(Value::UnresolvedRef { type_id, key })
            }
        };
    }
    let ty = md.type_of(type_id).ok_or_else(|| Error::UnknownType {
        id: type_id,
        field: ctx.to_string(),
    })?;
    // 3) 基本类型与 String
    if let Some(slot) = primitive_slot(&ty.name) {
        stats.primitives[slot] += 1;
        return match ty.name.as_str() {
            "boolean" => Ok(Value::Bool(input.read_bool()?)),
            "byte" => Ok(Value::Byte(input.read_byte()? as i8)),
            "short" => Ok(Value::Short(input.read_short()?)),
            "char" => Ok(Value::Char(input.read_char()?)),
            "int" => Ok(Value::Int(input.read_int()?)),
            "long" => Ok(Value::Long(input.read_long()?)),
            "float" => Ok(Value::Float(input.read_float()?)),
            "double" => Ok(Value::Double(input.read_double()?)),
            _ => {
                // String：五编码；编码 2 查 java.lang.String 常量池
                let str_type_id = md.string_type_id().unwrap_or(type_id);
                let s = strings::read_string(
                    input,
                    &mut |k| Ok(pools.string(str_type_id, k)),
                    Some(&mut stats.encodings),
                )?;
                return Ok(match s {
                    Some(v) => {
                        // `strings` 只计真正解出的字符串；NULL 计入 `nulls`
                        stats.strings += 1;
                        Value::Str(v)
                    }
                    None => {
                        stats.nulls += 1;
                        Value::Null
                    }
                });
            }
        };
    }
    // 4) 复合类型
    if ty.fields.is_empty() {
        return Err(Error::UnknownType {
            id: type_id,
            field: format!("{ctx}:{}", ty.name),
        });
    }
    if ty.simple_type && ty.fields.len() == 1 {
        // 降维：字节流里没有外层包装
        stats.simple_types += 1;
        return read_field(input, md, pools, &ty.fields[0], stats, depth + 1);
    }
    stats.composites += 1;
    read_struct(input, md, pools, ty, stats, depth)
}

/// 按声明顺序读一个结构体（`CompositeParser`）。
pub fn read_struct(
    input: &mut Input<'_>,
    md: &Metadata,
    pools: &Pools,
    ty: &TypeDef,
    stats: &mut FieldStats,
    depth: u32,
) -> Result<Value> {
    let mut fields = Vec::with_capacity(ty.fields.len());
    for f in &ty.fields {
        let v = read_field(input, md, pools, f, stats, depth + 1)?;
        fields.push((f.name.clone(), v));
    }
    Ok(Value::Struct(StructValue {
        type_id: ty.id,
        type_name: ty.name.clone(),
        fields,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::metadata::{Element, TypeDef};

    fn md_with(types: Vec<TypeDef>) -> Metadata {
        let map: HashMap<u64, TypeDef> = types.into_iter().map(|t| (t.id, t)).collect();
        let order = map.keys().copied().collect::<Vec<_>>();
        Metadata {
            pool: vec![],
            root: Element {
                name: "root".into(),
                attributes: vec![],
                children: vec![],
            },
            event_ids: vec![],
            types: map,
            type_order: order,
            gmt_offset: 0,
            dst: 0,
            locale: String::new(),
            metadata_id: 0,
            start_ticks: 0,
            duration_ticks: 0,
            null_pool_entries: 0,
            string_stats: crate::native::strings::EncodingStats::default(),
        }
    }

    fn ty(id: u64, name: &str, fields: Vec<FieldDef>, simple: bool) -> TypeDef {
        TypeDef {
            id,
            name: name.into(),
            super_type: None,
            simple_type: simple,
            fields,
            annotations: vec![],
            has_duration: false,
        }
    }

    fn fd(name: &str, type_id: u64, dim: u32, cp: bool) -> FieldDef {
        FieldDef {
            name: name.into(),
            type_id,
            dimension: dim,
            constant_pool: cp,
        }
    }

    /// varint 编码：统一用与解码器对称的 [`crate::native::reader::encode_varlong`]。
    fn vi(v: i64) -> Vec<u8> {
        crate::native::reader::encode_varlong(v)
    }

    use std::collections::HashMap;

    #[test]
    fn all_eight_primitive_types_use_declared_widths() {
        let md = md_with(vec![
            ty(1, "boolean", vec![], false),
            ty(2, "byte", vec![], false),
            ty(3, "short", vec![], false),
            ty(4, "char", vec![], false),
            ty(5, "int", vec![], false),
            ty(6, "long", vec![], false),
            ty(7, "float", vec![], false),
            ty(8, "double", vec![], false),
        ]);
        // 逐个原语的字宽：bool 1、byte 1、short varint 2、char varint 1、
        // int varint 1、long varint 1 ⇒ 共 7 字节（不是 6）
        let mut bytes = vec![1u8, 0x7B, 0x80, 0x01, 0x41, 0x02, 0x64];
        bytes.extend_from_slice(&[0x3F, 0x80, 0x00, 0x00]);
        bytes.extend_from_slice(&[0x3F, 0xF0, 0, 0, 0, 0, 0, 0]);
        let mut i = Input::new(&bytes);
        let mut st = FieldStats::default();
        let pools = Pools::default();
        for id in 1..=6u64 {
            read_value(&mut i, &md, &pools, id, 0, false, &mut st, 0, "t").unwrap();
        }
        assert_eq!(i.position(), 7, "前六个原语共消费 7 字节");
        let f = read_value(&mut i, &md, &pools, 7, 0, false, &mut st, 0, "t").unwrap();
        assert_eq!(f, Value::Float(1.0));
        let d = read_value(&mut i, &md, &pools, 8, 0, false, &mut st, 0, "t").unwrap();
        assert_eq!(d, Value::Double(1.0));
        assert_eq!(st.primitives[7], 1, "double 计数落在自己的槽位");
    }

    #[test]
    fn pool_key_zero_is_looked_up_before_being_null() {
        // JDK `ConstantMap.get()`：先查表，只有查不到时 id 0 才表示 null；
        // 而枚举池的首条就是键 0（GD-001 jdk.types.FlagValueOrigin 0 => "Default"）。
        let md = md_with(vec![ty(1, "long", vec![], false)]);
        let mut pools = Pools::default();
        pools.insert(1, 0, 0, Value::Str("Default".into()));
        let mut st = FieldStats::default();
        let bytes = vi(0);
        let mut i = Input::new(&bytes);
        assert_eq!(
            read_value(&mut i, &md, &pools, 1, 0, true, &mut st, 0, "origin").unwrap(),
            Value::Str("Default".into())
        );
        // 池里没有键 0 才回落到显式 null
        let empty = Pools::default();
        let zero = vi(0);
        let mut j = Input::new(&zero);
        assert_eq!(
            read_value(&mut j, &md, &empty, 1, 0, true, &mut st, 0, "origin").unwrap(),
            Value::Null
        );
        // 非 0 键查不到 ⇒ 显式未解析引用，不得静默丢弃
        let nine = vi(9);
        let mut k = Input::new(&nine);
        assert_eq!(
            read_value(&mut k, &md, &empty, 1, 0, true, &mut st, 0, "origin").unwrap(),
            Value::UnresolvedRef { type_id: 1, key: 9 }
        );
        assert_eq!(st.nulls, 1, "只有回落情形计入 null");
        assert_eq!(st.unresolved_refs, 1);
    }

    #[test]
    fn array_element_inherits_constant_pool_flag() {
        // long(=1) 且 constantPool：数组元素必须按 key→查池 解读
        let md = md_with(vec![ty(1, "long", vec![], false)]);
        let mut pools = Pools::default();
        pools.insert(1, 7, 0, Value::Long(700));
        pools.insert(1, 9, 0, Value::Long(900));
        let mut bytes = vec![0x02u8];
        bytes.extend_from_slice(&vi(7));
        bytes.extend_from_slice(&vi(9));
        let mut i = Input::new(&bytes);
        let mut st = FieldStats::default();
        let v = read_value(&mut i, &md, &pools, 1, 1, true, &mut st, 0, "pids").unwrap();
        assert_eq!(
            v,
            Value::Array(vec![Value::Long(700), Value::Long(900)]),
            "元素必须走常量池解引用，而不是把 varint 当值本身"
        );
        assert_eq!(st.constant_refs, 2);
        assert_eq!(st.arrays, 1);
    }

    /// 计划 §8 用例：sequence（数组）字段必须**逐元素原样**重建，不是差分、不是 delta 前缀。
    ///
    /// 计划 §2 原本假设 JFR 的 sequence encoding 是「同类型差分 + delta 数组」。
    /// POC-03 对 JDK 21 读路径逐行核对的结论是否定：`ArrayParser` 先读 `int size`，
    /// 再读 size 个元素，每个元素走与标量同一套 `readLong`，既无前缀和也无 zigzag
    /// 偏移（POC-03 报告 §16、ADR-005）。唯一的 delta 语义是 checkpoint 链的 `delta`
    /// （指向更旧 checkpoint 的字节偏移），与数组无关。
    ///
    /// 所以本用例断言的是**实测语义**；同时把「若按差分解读会得到什么」写在断言里，
    /// 使这条用例真的在区分两种格式而不是空跑。
    #[test]
    fn sequence_encoding_deltas_reconstruct_arrays() {
        let md = md_with(vec![ty(1, "long", vec![], false)]);
        let pools = Pools::default();
        let mut st = FieldStats::default();

        // 递增序列：字面解读得 10/17/100/3000，差分解读得 10/27/127/3127
        let seq = [10i64, 17, 100, 3000];
        let mut bytes = vi(seq.len() as i64);
        for v in seq {
            bytes.extend_from_slice(&vi(v));
        }
        let mut i = Input::new(&bytes);
        let v = read_value(&mut i, &md, &pools, 1, 1, false, &mut st, 0, "ticks").unwrap();
        let items: Vec<i64> = v
            .as_array()
            .expect("dimension=1 ⇒ 数组值")
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        assert_eq!(items, seq.to_vec(), "元素必须按字面值还原");
        assert_eq!(i.position(), bytes.len(), "读完即消费，不得回退或多读");
        assert_eq!(st.arrays, 1);

        // 非单调、含负数与 0 的序列同样原样还原 ⇒ 排除「偏移/前缀和」编码
        let seq2 = [5i64, -3, 0, 1_000_000, -1];
        let mut b2 = vi(seq2.len() as i64);
        for x in seq2 {
            b2.extend_from_slice(&vi(x));
        }
        let mut j = Input::new(&b2);
        let v2 = read_value(&mut j, &md, &pools, 1, 1, false, &mut st, 0, "ticks").unwrap();
        let items2: Vec<i64> = v2
            .as_array()
            .expect("数组")
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        assert_eq!(items2, seq2.to_vec(), "负数元素不得被当成差分符号位");

        // 负向对照：差分解读结果与实测不同，所以上面的断言有区分力
        let mut cumulative: Vec<i64> = Vec::new();
        let mut acc = 0i64;
        for x in seq {
            acc += x;
            cumulative.push(acc);
        }
        assert_ne!(
            items, cumulative,
            "JDK 读路径不存在 delta 数组；若存在本行应红"
        );

        // 空数组是合法的长度前缀形态，不得当成缺字段 / 不得报成未解析
        let empty = vec![0u8];
        let mut k = Input::new(&empty);
        let v3 = read_value(&mut k, &md, &pools, 1, 1, false, &mut st, 0, "ticks").unwrap();
        assert_eq!(v3, Value::Array(Vec::new()));
        assert_eq!(
            st.unresolved_refs, 0,
            "空数组不是常量池引用失败，不得计入未解析"
        );
    }

    #[test]
    fn unresolved_constant_ref_is_recorded_not_dropped() {
        let md = md_with(vec![ty(1, "long", vec![], false)]);
        let pools = Pools::default();
        let b42 = vi(42);
        let mut i = Input::new(&b42);
        let mut st = FieldStats::default();
        let v = read_value(&mut i, &md, &pools, 1, 0, true, &mut st, 0, "thread").unwrap();
        assert_eq!(
            v,
            Value::UnresolvedRef {
                type_id: 1,
                key: 42
            }
        );
        assert_eq!(st.unresolved_refs, 1);
        assert_eq!(i.position(), 1, "读过即消费，不得回退");
    }

    #[test]
    fn constant_key_zero_is_null_without_pool_lookup() {
        let md = md_with(vec![ty(1, "long", vec![], false)]);
        let mut i = Input::new(&[0x00]);
        let mut st = FieldStats::default();
        let v = read_value(&mut i, &md, &Pools::default(), 1, 0, true, &mut st, 0, "x").unwrap();
        assert_eq!(v, Value::Null);
        assert_eq!(st.nulls, 1);
    }

    #[test]
    fn simple_type_unwraps_to_its_single_field() {
        // jdk.types.Symbol{ value: String(constantPool) } → 字节里无外层包装
        let md = md_with(vec![
            ty(1, "java.lang.String", vec![], false),
            ty(2, "jdk.types.Symbol", vec![fd("value", 1, 0, true)], true),
        ]);
        let mut pools = Pools::default();
        pools.insert(1, 5, 0, Value::Str("java.lang.String".into()));
        let b5 = vi(5);
        let mut i = Input::new(&b5);
        let mut st = FieldStats::default();
        let v = read_value(&mut i, &md, &pools, 2, 0, false, &mut st, 0, "name").unwrap();
        assert_eq!(v, Value::Str("java.lang.String".into()));
        assert_eq!(st.simple_types, 1);
        assert_eq!(st.composites, 0, "降维后不得再算一层结构体");
    }

    #[test]
    fn composite_reads_fields_in_declaration_order() {
        let md = md_with(vec![
            ty(1, "int", vec![], false),
            ty(2, "java.lang.String", vec![], false),
            ty(
                3,
                "jdk.types.Frame",
                vec![
                    fd("lineNumber", 1, 0, false),
                    fd("bytecodeIndex", 1, 0, false),
                ],
                false,
            ),
        ]);
        let mut bytes = vec![0x0A, 0x14];
        bytes.extend_from_slice(&[0x05, 0x02]); // 再一个 Frame
        let mut i = Input::new(&bytes);
        let mut st = FieldStats::default();
        let v = read_value(&mut i, &md, &Pools::default(), 3, 0, false, &mut st, 0, "f").unwrap();
        let s = v.as_struct().unwrap();
        assert_eq!(s.type_name, "jdk.types.Frame");
        assert_eq!(
            s.fields.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            vec!["lineNumber", "bytecodeIndex"]
        );
        assert_eq!(s.get("lineNumber").unwrap(), &Value::Int(10));
        // 第二个 Frame 从字节 2 起
        let v2 = read_value(&mut i, &md, &Pools::default(), 3, 0, false, &mut st, 0, "f").unwrap();
        assert_eq!(
            v2.as_struct().unwrap().get("lineNumber").unwrap(),
            &Value::Int(5)
        );
    }

    #[test]
    fn string_field_uses_five_encodings_and_pool_lookup() {
        let md = md_with(vec![ty(2, "java.lang.String", vec![], false)]);
        let mut pools = Pools::default();
        pools.insert(2, 11, 0, Value::Str("G1 Young Generation".into()));
        let mut bytes = vec![2u8];
        bytes.extend_from_slice(&vi(11));
        bytes.extend_from_slice(&[1u8]); // EMPTY
        bytes.extend_from_slice(&[0u8]); // NULL
        let mut i = Input::new(&bytes);
        let mut st = FieldStats::default();
        let f = fd("cause", 2, 0, false);
        let v = read_field(&mut i, &md, &pools, &f, &mut st, 0).unwrap();
        assert_eq!(v, Value::Str("G1 Young Generation".into()));
        assert_eq!(
            read_field(&mut i, &md, &pools, &f, &mut st, 0).unwrap(),
            Value::Str(String::new())
        );
        assert_eq!(
            read_field(&mut i, &md, &pools, &f, &mut st, 0).unwrap(),
            Value::Null
        );
        assert_eq!(st.strings, 2);
        assert_eq!(st.primitives[8], 3, "String 槽位计三次（含 NULL）");
    }

    #[test]
    fn unknown_type_id_is_error_not_empty_struct() {
        let md = md_with(vec![]);
        let mut i = Input::new(&[0x01]);
        let mut st = FieldStats::default();
        let e = read_value(
            &mut i,
            &md,
            &Pools::default(),
            999,
            0,
            false,
            &mut st,
            0,
            "x",
        )
        .unwrap_err();
        assert_eq!(
            e,
            Error::UnknownType {
                id: 999,
                field: "x".into()
            }
        );
    }

    #[test]
    fn array_length_beyond_buffer_is_truncation_before_allocating() {
        let md = md_with(vec![ty(1, "int", vec![], false)]);
        let mut bytes = vi(1_000_000);
        bytes.extend_from_slice(&[0x01, 0x02]);
        let mut i = Input::new(&bytes);
        let mut st = FieldStats::default();
        assert!(matches!(
            read_value(
                &mut i,
                &md,
                &Pools::default(),
                1,
                1,
                false,
                &mut st,
                0,
                "sizes"
            )
            .unwrap_err(),
            Error::Truncated { .. }
        ));
    }

    #[test]
    fn depth_limit_breaks_self_referencing_type() {
        // 构造自引用类型：A.a -> A（非 constantPool，直接内联）
        let md = md_with(vec![ty(1, "A", vec![fd("a", 1, 0, false)], false)]);
        let mut i = Input::new(&[0u8; 64]);
        let mut st = FieldStats::default();
        let e =
            read_value(&mut i, &md, &Pools::default(), 1, 0, false, &mut st, 0, "a").unwrap_err();
        assert!(
            matches!(e, Error::DepthLimitExceeded { .. }),
            "自引用必须熔断而非栈溢出: {e:?}"
        );
    }
}
