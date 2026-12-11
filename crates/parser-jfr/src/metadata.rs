//! JPA-07-004 §7.3 事件类型元数据 + §13 的类型记录产出。

use crate::*;

/// `jfr metadata` 输出里的一个事件类型定义（§7.4 七项信息的载体）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventTypeDefinition {
    /// `@Name("jdk.GarbageCollection")`
    pub name: Option<String>,
    /// `class GarbageCollection extends jdk.jfr.Event` 的类名
    pub class_name: Option<String>,
    /// 父类型
    pub super_class: Option<String>,
    /// 类型级 annotation 原文（`@Label`/`@Category`/`@Description`/`@Since`…）
    pub type_annotations: Vec<String>,
    /// 字段：`(字段名, 字段类型, 该字段的 annotation 原文列表)`
    pub fields: Vec<(String, String, Vec<String>)>,
}

impl EventTypeDefinition {
    /// 事件类型名；`@Name` 缺失时退回类名（§7.4「Event Name」）。
    pub fn event_name(&self) -> Option<&str> {
        self.name.as_deref().or(self.class_name.as_deref())
    }
}

/// 解析 `jfr metadata` 的文本描述块。
///
/// 实测形状（GD-001 + Temurin 21）：块之间空行分隔，块内先是 `@Xxx(...)` 注解行，
/// 再是 `class Name extends Super {`，字段同样是「注解行 + `类型 字段名;`」。
pub fn parse_metadata(text: &str) -> Vec<EventTypeDefinition> {
    let mut out: Vec<EventTypeDefinition> = Vec::new();
    let mut current: Option<EventTypeDefinition> = None;
    let mut pending: Vec<String> = Vec::new();
    let mut in_fields = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            // 真输出在字段之间也空行（`long startTime;` 后就有），
            // 所以块内空行只能忽略，不能当块结束——否则事件类型定义会被碎片化。
            if !in_fields {
                if let Some(done) = current.take() {
                    out.push(done);
                }
            }
            continue;
        }
        if trimmed.starts_with('@') {
            pending.push(trimmed.to_string());
            continue;
        }
        if let Some(body) = trimmed
            .strip_prefix("class ")
            .or_else(|| trimmed.strip_prefix("interface "))
        {
            let mut event = EventTypeDefinition {
                type_annotations: std::mem::take(&mut pending),
                ..EventTypeDefinition::default()
            };
            event.name = event
                .type_annotations
                .iter()
                .find_map(|annotation| extract_quoted(annotation, "@Name"));
            let head = body.split('{').next().unwrap_or(body).trim();
            let mut parts = head.split_whitespace();
            event.class_name = parts.next().map(str::to_string);
            if let Some("extends") = parts.next() {
                event.super_class = parts.next().map(str::to_string);
            }
            in_fields = true;
            current = Some(event);
            continue;
        }
        if in_fields {
            if trimmed == "}" {
                if let Some(done) = current.take() {
                    out.push(done);
                }
                pending.clear();
                in_fields = false;
                continue;
            }
            if let Some(declaration) = trimmed.strip_suffix(';') {
                if let Some((field_type, field_name)) = declaration.rsplit_once(char::is_whitespace)
                {
                    current
                        .get_or_insert_with(EventTypeDefinition::default)
                        .fields
                        .push((
                            field_name.to_string(),
                            field_type.trim().to_string(),
                            std::mem::take(&mut pending),
                        ));
                }
            }
        }
    }
    if let Some(done) = current.take() {
        out.push(done);
    }
    out
}

/// 从 `@Name("jdk.X")` 这样的注解里取出引号内容。
fn extract_quoted(annotation: &str, key: &str) -> Option<String> {
    let rest = annotation.strip_prefix(key)?;
    let first = rest.find('"')? + 1;
    let last = rest[first..].find('"')? + first;
    Some(rest[first..last].to_string())
}

/// 把一个 [`EventTypeDefinition`] 转为 `JFR_EVENT_TYPE` 记录（§7.4 八项）。
pub(crate) fn event_type_record(
    definition: &EventTypeDefinition,
    source: &SourceReference,
    record_id: &str,
    count: Option<u64>,
) -> Option<ParsedRecord> {
    let event_name = definition.event_name()?.to_string();
    let mut fields: Vec<(String, String)> = vec![
        (
            "field_count".to_string(),
            definition.fields.len().to_string(),
        ),
        (
            "super_type".to_string(),
            definition.super_class.clone().unwrap_or_default(),
        ),
        (
            "declared_class".to_string(),
            definition.class_name.clone().unwrap_or_default(),
        ),
    ];
    for (name, type_name, annotations) in &definition.fields {
        push_field(&mut fields, &format!("field.{name}.type"), type_name);
        if !annotations.is_empty() {
            push_field(
                &mut fields,
                &format!("field.{name}.annotations"),
                &annotations.join(" "),
            );
        }
    }
    for annotation in &definition.type_annotations {
        push_field(
            &mut fields,
            "type_annotation",
            &clamp_chars(annotation, MAX_FIELD_CHARS),
        );
    }
    if let Some(count) = count {
        fields.push(("record_count_in_file".to_string(), count.to_string()));
    }
    let payload = JvmEventPayload {
        event_name: format!("jfr.EventType.{event_name}"),
        // §7.4「Event Type ID」：`jfr metadata` 文本不输出数值 type id，
        // 这里留 None 并在 uncertainty 里说明，不得伪造。
        type_id: None,
        jvm_instance_id: None,
        duration: None,
        timestamp: None,
        fields,
    };
    let quality = RecordQuality::verified().partial(
        "事件类型定义取自 `jfr metadata` 文本，未包含数值 Event Type ID；\
         若该类型的注解含 Thread/StackTrace 字段，其引用语义未经原生解码验证（§7.4/§7.5）",
    );
    Some(ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::EVENT_TYPE,
        ParsedPayload::JvmEvent(payload),
        quality,
    ))
}
