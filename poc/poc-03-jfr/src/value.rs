//! 解码产物值模型（§6.2 第 6/8/9/10 项的统一载体）。
//!
//! 设计约束：
//! 1. **不丢信息**——未知/不支持的部分必须变成可见记录，因此结构体保留
//!    `type_id` 与 `type_name`（§6.5「解析结果保留原始来源信息」）。
//! 2. **可 JSON 化**——交叉验证层 (3) 要把同一批字段值与
//!    `jdk.jfr.consumer` 导出的 JSON 逐字段对账，故这里直接给 `to_json`。
//! 3. **不冒充已解析**——常量池引用未解析成功时落 [`Value::UnresolvedRef`]，
//!    绝不静默替换成 `Null`（§6.6「不支持的必须显式标记」）。

use std::fmt;

use serde_json::{Map, Value as Json};

/// 一个已解码的字段值。
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// 显式 null（字符串编码 0、常量池 key 0）。
    Null,
    Bool(bool),
    Byte(i8),
    Short(i16),
    /// `readChar()` = `(char) readLong()`，存原始码位不强行转 `char`。
    Char(u16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Str(String),
    /// `dimension > 0` 的字段：`int size` + size 个元素（`ParserFactory.ArrayParser`）。
    Array(Vec<Value>),
    /// 复合类型值（`CompositeParser`）：按 metadata 声明顺序保存 `(字段名, 值)`。
    Struct(StructValue),
    /// 指向常量池但未能解析的引用（损坏文件或类型缺失）。
    UnresolvedRef {
        type_id: u64,
        key: u64,
    },
}

/// 复合类型的一个实例。
#[derive(Debug, Clone, PartialEq)]
pub struct StructValue {
    pub type_id: u64,
    pub type_name: String,
    pub fields: Vec<(String, Value)>,
}

impl StructValue {
    /// 按字段名取首个值（JFR 同名字段可能出现多次，取声明序首个）。
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    /// 递归取路径值，例如 `["thread", "javaName"]`（对照 `RecordingFile` 的取值方式）。
    pub fn path(&self, path: &[&str]) -> Option<&Value> {
        let (head, rest) = path.split_first()?;
        let v = self.get(head)?;
        if rest.is_empty() {
            return Some(v);
        }
        let mut cur = v;
        for seg in rest {
            cur = match cur {
                Value::Struct(s) => s.get(seg)?,
                _ => return None,
            };
        }
        Some(cur)
    }
}

impl Value {
    /// 浮点 → JSON：`serde_json::Number` 只承载有限值，NaN/±Inf 落 `null`。
    fn json_f64(v: f64) -> Json {
        serde_json::Number::from_f64(v).map_or(Json::Null, Json::Number)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// 类型名，用于「字段类型是否被正确识别」的对账列。
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Byte(_) => "byte",
            Value::Short(_) => "short",
            Value::Char(_) => "char",
            Value::Int(_) => "int",
            Value::Long(_) => "long",
            Value::Float(_) => "float",
            Value::Double(_) => "double",
            Value::Str(_) => "string",
            Value::Array(_) => "array",
            Value::Struct(_) => "struct",
            Value::UnresolvedRef { .. } => "unresolved-ref",
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Byte(v) => Some(i64::from(*v)),
            Value::Short(v) => Some(i64::from(*v)),
            Value::Char(v) => Some(i64::from(*v)),
            Value::Int(v) => Some(i64::from(*v)),
            Value::Long(v) => Some(*v),
            Value::Bool(v) => Some(i64::from(*v)),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Float(v) => Some(f64::from(*v)),
            Value::Double(v) => Some(*v),
            _ => self.as_i64().map(|v| v as f64),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&StructValue> {
        match self {
            Value::Struct(s) => Some(s),
            _ => None,
        }
    }

    /// 数组元素若是同类型结构，抽出为结构切片（Stack Trace 的 `frames` 用）。
    pub fn as_struct_array(&self) -> Option<Vec<&StructValue>> {
        self.as_array()
            .map(|a| a.iter().filter_map(Value::as_struct).collect())
    }

    /// 该值（含子树）是否含有未解析引用；报告据此统计「解码不完整」事件数。
    pub fn has_unresolved(&self) -> bool {
        match self {
            Value::UnresolvedRef { .. } => true,
            Value::Array(a) => a.iter().any(Value::has_unresolved),
            Value::Struct(s) => s.fields.iter().any(|(_, v)| v.has_unresolved()),
            _ => false,
        }
    }

    /// 值树最大深度（用于证明「损坏文件的自引用不会把解析器拖爆」）。
    pub fn depth(&self) -> usize {
        match self {
            Value::Array(a) => a.iter().map(Value::depth).max().unwrap_or(0) + 1,
            Value::Struct(s) => s.fields.iter().map(|(_, v)| v.depth()).max().unwrap_or(0) + 1,
            _ => 1,
        }
    }

    /// 转 JSON。浮点 NaN/Inf 落 `null`（`serde_json` 的 Number 无法承载）。
    pub fn to_json(&self) -> Json {
        match self {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(*b),
            Value::Byte(v) => Json::from(*v),
            Value::Short(v) => Json::from(*v),
            Value::Char(v) => Json::from(u32::from(*v)),
            Value::Int(v) => Json::from(*v),
            Value::Long(v) => Json::from(*v),
            Value::Float(v) => Value::json_f64(f64::from(*v)),
            Value::Double(v) => Value::json_f64(*v),
            Value::Str(s) => Json::String(s.clone()),
            Value::Array(a) => Json::Array(a.iter().map(Value::to_json).collect()),
            Value::Struct(s) => {
                let mut m = Map::with_capacity(s.fields.len() + 2);
                m.insert("__typeId".into(), Json::from(s.type_id));
                m.insert("__typeName".into(), Json::String(s.type_name.clone()));
                for (k, v) in &s.fields {
                    m.insert(k.clone(), v.to_json());
                }
                Json::Object(m)
            }
            Value::UnresolvedRef { type_id, key } => {
                let mut m = Map::with_capacity(3);
                m.insert("__unresolved".into(), Json::Bool(true));
                m.insert("typeId".into(), Json::from(*type_id));
                m.insert("key".into(), Json::from(*key));
                Json::Object(m)
            }
        }
    }

    /// 单行紧凑形式，供 console 表与 golden 对账文本使用。
    pub fn compact(&self) -> String {
        match self {
            Value::Null => "-".into(),
            Value::Str(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Byte(v) => v.to_string(),
            Value::Short(v) => v.to_string(),
            // `u16` 可能落在代理区，`from_u32` 失败时输出转义形式而不是 panic
            Value::Char(v) => match char::from_u32(u32::from(*v)) {
                Some(c) => c.to_string(),
                None => format!("\\u{v:04X}"),
            },
            Value::Int(v) => v.to_string(),
            Value::Long(v) => v.to_string(),
            Value::Float(v) => format!("{v}"),
            Value::Double(v) => format!("{v}"),
            Value::Array(a) => {
                let items: Vec<String> = a.iter().take(4).map(Value::compact).collect();
                if a.len() > 4 {
                    format!("[{} …+{}]({})", items.join(","), a.len() - 4, a.len())
                } else {
                    format!("[{}]({})", items.join(","), a.len())
                }
            }
            Value::Struct(s) => format!("{}{{{}}}", s.type_name, s.fields.len()),
            Value::UnresolvedRef { type_id, key } => format!("ref({type_id},{key})"),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.compact())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, pairs: Vec<(&str, Value)>) -> Value {
        Value::Struct(StructValue {
            type_id: 1,
            type_name: name.to_string(),
            fields: pairs.into_iter().map(|(n, v)| (n.to_string(), v)).collect(),
        })
    }

    #[test]
    fn kind_names_match_java_primitive_spellings() {
        assert_eq!(Value::Long(1).kind(), "long");
        assert_eq!(Value::Char(1).kind(), "char");
        assert_eq!(Value::Str("a".into()).kind(), "string");
        assert_eq!(
            Value::UnresolvedRef { type_id: 1, key: 2 }.kind(),
            "unresolved-ref"
        );
    }

    #[test]
    fn struct_path_walks_nested_values() {
        let v = s(
            "jdk.ExecutionSample",
            vec![
                (
                    "sampledThread",
                    s(
                        "java.lang.Thread",
                        vec![("javaName", Value::Str("main".into()))],
                    ),
                ),
                ("stackTrace", Value::Null),
            ],
        );
        assert_eq!(
            v.as_struct().unwrap().path(&["sampledThread", "javaName"]),
            Some(&Value::Str("main".into()))
        );
        assert!(v.as_struct().unwrap().path(&["missing"]).is_none());
        // 中途不是结构体必须返回 None 而不是 panic
        assert!(v.as_struct().unwrap().path(&["stackTrace", "x"]).is_none());
    }

    #[test]
    fn unresolved_refs_are_visible_not_dropped() {
        let v = s(
            "jdk.types.StackTrace",
            vec![(
                "frames",
                Value::Array(vec![Value::UnresolvedRef {
                    type_id: 209,
                    key: 7,
                }]),
            )],
        );
        assert!(v.has_unresolved());
        let j = serde_json::to_string(&v.to_json()).unwrap();
        assert!(j.contains("\"__unresolved\":true"), "未解析必须进产物: {j}");
        assert!(!j.contains("\"__unresolved\":false"));
    }

    #[test]
    fn json_keeps_type_identity_for_traceability() {
        let j = s(
            "java.lang.Class",
            vec![("name", Value::Str("java.lang.String".into()))],
        )
        .to_json();
        assert_eq!(j["__typeName"].as_str(), Some("java.lang.Class"));
        assert_eq!(j["__typeId"].as_u64(), Some(1));
        assert_eq!(j["name"].as_str(), Some("java.lang.String"));
    }

    #[test]
    fn nan_and_inf_floats_degrade_to_null_instead_of_poisoning_output() {
        let v = Value::Double(f64::NAN);
        assert!(v.to_json().is_null());
        let v = Value::Float(f32::INFINITY);
        assert!(v.to_json().is_null());
    }

    #[test]
    fn numeric_widening_follows_declared_type_not_signedness() {
        assert_eq!(Value::Byte(-1).as_i64(), Some(-1));
        assert_eq!(Value::Char(65_535).as_i64(), Some(65_535));
        assert_eq!(Value::Bool(true).as_i64(), Some(1));
        assert_eq!(Value::Int(7).as_f64(), Some(7.0));
    }

    #[test]
    fn compact_truncates_long_arrays_and_keeps_count() {
        let a = Value::Array((0..10).map(Value::Int).collect());
        let c = a.compact();
        assert!(c.ends_with("(10)"), "{c}");
        assert!(c.contains("+6"), "{c}");
    }

    #[test]
    fn depth_measures_value_tree_not_field_count() {
        let v = s("a", vec![("b", s("c", vec![("d", Value::Int(1))]))]);
        assert_eq!(v.depth(), 3);
        assert_eq!(Value::Int(1).depth(), 1);
    }
}
