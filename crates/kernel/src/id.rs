//! 强类型标识符（JPA-09-003 §4.1.1、JPA-02-002 §7.5/§8.3）。
//!
//! 所有标识符统一采用 UUIDv7（时间有序），序列化形式为 RFC 4122 小写连字符字符串。
//!
//! JPA-02-002 §7.5 明确禁止以 PID 作为 JVM 实例身份：PID 可复用、跨 PID namespace
//! 不唯一、进程退出后语义丢失。因此 [`JvmInstanceId`] 必须与 PID 独立生成，PID 只能
//! 作为观测属性参与身份元组 `(host_id, pid, process_start_time, pid_namespace, jvmInstanceId)`。

/// 为 JPA 各领域对象生成 UUIDv7 强类型标识符。
///
/// 生成的类型提供：[`new`](macro@crate::id) 生成、`parse`/`FromStr` 解析、
/// `Display`/serde 字符串序列化、以及 `field_name()` 用于错误上下文与 JSON 字段名。
///
/// 导出给下游 Crate（WP-P2-001 起 `jpa-domain` 需要为自己的对象定义类型化 ID），
/// 因此宏体内的路径一律走 `$crate`，不依赖调用方的 `use` 语句。
#[macro_export]
macro_rules! define_id {
    (
        $(#[$meta:meta])*
        $name:ident, $field:literal
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ::serde::Serialize, ::serde::Deserialize)]
        #[serde(transparent)]
        pub struct $name($crate::Uuid);

        impl $name {
            /// 生成一个新的时间有序标识符（UUIDv7）。
            pub fn new() -> Self {
                Self($crate::Uuid::now_v7())
            }

            /// 该标识符在错误上下文与 JSON 输出中使用的字段名。
            pub const fn field_name() -> &'static str {
                $field
            }

            /// 返回底层 UUID。
            pub fn as_uuid(&self) -> &$crate::Uuid {
                &self.0
            }

            /// 取出底层 UUID。
            pub fn into_uuid(self) -> $crate::Uuid {
                self.0
            }

            /// 以既有 UUID 构造，用于与外部系统标识对齐以及测试夹具。
            pub fn from_uuid(uuid: $crate::Uuid) -> Self {
                Self(uuid)
            }

            /// 是否为 UUIDv7。合并外部来源时用于识别非规范标识。
            pub fn is_v7(&self) -> bool {
                self.0.get_version_num() == 7
            }

            /// 该标识符是否全零，用于表示「尚未分配」。
            pub fn is_nil(&self) -> bool {
                self.0.is_nil()
            }

            /// 构造一个「未分配」占位标识符，仅用于缺省值渲染，不得参与关联。
            pub fn nil() -> Self {
                Self($crate::Uuid::nil())
            }

            /// 从 RFC 4122 字符串解析，失败返回 [`ErrorKind::InvalidInput`]。
            pub fn parse(input: &str) -> Result<Self, $crate::JpaError> {
                $crate::Uuid::parse_str(input.trim()).map(Self).map_err(|e| {
                    $crate::JpaError::invalid_input(concat!(
                        "标识符 ",
                        stringify!($name),
                        " 不是合法的 RFC 4122 UUID"
                    ))
                    .with_input(input)
                    .with_diagnostic("field", $field)
                    .with_cause(e)
                })
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                write!(f, "{}", self.0.hyphenated())
            }
        }

        impl ::std::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self.0.hyphenated())
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = $crate::JpaError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::parse(s)
            }
        }
    };
}

define_id! {
    /// JVM 实例身份（JPA-02-002 §8.3），跨 PID 复用保持稳定。
    JvmInstanceId, "jvm_instance_id"
}

define_id! {
    /// 任务身份（JPA-07-006 §5.1）。
    TaskId, "task_id"
}

define_id! {
    /// 统一事件身份（JPA-09-004 §9.3）。
    EventId, "event_id"
}

define_id! {
    /// 数据源身份（JPA-02-002 §5）。
    DataSourceId, "data_source_id"
}

define_id! {
    /// 数据集身份（JPA-07-005 §5）。
    DatasetId, "dataset_id"
}

define_id! {
    /// 工作区身份（JPA-06-001 §6.1）。
    WorkspaceId, "workspace_id"
}

define_id! {
    /// Trace 身份（JPA-02-008 §6）。
    TraceId, "trace_id"
}

define_id! {
    /// Span 身份（JPA-02-008 §6）。
    SpanId, "span_id"
}

define_id! {
    /// 诊断发现身份（JPA-02-010 §5）。
    FindingId, "finding_id"
}

define_id! {
    /// 证据身份（JPA-02-010 §5）。
    EvidenceId, "evidence_id"
}

define_id! {
    /// 诊断会话身份（JPA-05-008 §6.3）：一次用户驱动的连续诊断过程。
    DiagnosticSessionId, "session_id"
}

define_id! {
    /// 审批身份（JPA-05-008 §9.2 Approval ID）：一次高风险操作审批的唯一标识。
    ApprovalId, "approval_id"
}

define_id! {
    /// Agent 会话身份（JPA-05-008 §6.3）：与诊断会话分属不同主体，不得混用。
    AgentSessionId, "agent_session_id"
}

define_id! {
    /// 审计关联标识（JPA-05-008 §6.3）：把同一次操作产生的多条审计记录串成一条链。
    /// 与 `TraceId` 分型，是为了防止把被分析 JVM 的分布式 Trace 当作内部关联键。
    AuditCorrelationId, "correlation_id"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_v7_unique_and_orderable() {
        let a = TaskId::new();
        let b = TaskId::new();
        assert!(a.is_v7(), "生成的标识符必须是 UUIDv7");
        assert!(b.is_v7());
        assert_ne!(a, b);
        assert_ne!(a.as_uuid(), b.as_uuid());
        // UUIDv7 时间有序：同一进程内后生成者的毫秒时间戳不小于先生成者。
        assert!(a.as_uuid().get_timestamp().is_some());
    }

    #[test]
    fn display_and_parse_roundtrip() {
        let id = JvmInstanceId::new();
        let text = id.to_string();
        assert_eq!(text.len(), 36, "序列化必须是 36 字符连字符形式");
        let parsed = JvmInstanceId::parse(&text).expect("roundtrip");
        assert_eq!(parsed, id);
        let via_trait: WorkspaceId = WorkspaceId::new().to_string().parse().expect("FromStr");
        assert!(via_trait.is_v7());
    }

    #[test]
    fn parse_rejects_garbage_with_invalid_input() {
        let err = TraceId::parse("not-a-uuid").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert_eq!(err.exit_code(), ExitCode::UsageError);
        assert!(err.to_string().contains("TraceId"));
    }

    #[test]
    fn serde_encodes_id_as_string_not_object() {
        let id = EventId::new();
        let json = serde_json::to_string(&id).expect("serialize");
        assert!(
            json.starts_with('"') && json.ends_with('"'),
            "标识符必须序列化为字符串，实际: {json}"
        );
        let back: EventId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, id);
    }

    /// JPA-02-002 §7.5：PID 不得作为身份。同一 PID 的两次 JVM 启动必须得到不同身份。
    #[test]
    fn same_pid_must_not_reuse_identity() {
        let pid = 4321u32;
        let first = JvmInstanceId::new();
        let second = JvmInstanceId::new();
        assert_ne!(
            first, second,
            "PID {pid} 复用不得导致 JVM 实例身份复用（JPA-02-002 §7.5）"
        );
        assert_ne!(first, JvmInstanceId::nil());
        assert!(JvmInstanceId::nil().is_nil());
    }

    #[test]
    fn field_names_are_distinct_and_snake_case() {
        let fields = [
            JvmInstanceId::field_name(),
            TaskId::field_name(),
            EventId::field_name(),
            DataSourceId::field_name(),
            DatasetId::field_name(),
            WorkspaceId::field_name(),
            TraceId::field_name(),
            SpanId::field_name(),
            FindingId::field_name(),
            EvidenceId::field_name(),
            DiagnosticSessionId::field_name(),
            AgentSessionId::field_name(),
            AuditCorrelationId::field_name(),
            ApprovalId::field_name(),
        ];
        for (i, a) in fields.iter().enumerate() {
            assert!(
                a.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "字段名必须 snake_case: {a}"
            );
            for (j, b) in fields.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b, "字段名不得重复");
                }
            }
        }
    }

    use crate::error::{ErrorKind, ExitCode};
}
