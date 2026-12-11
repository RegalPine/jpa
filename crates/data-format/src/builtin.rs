//! 内置解析器清单（计划 §5 拆分后的组合根；`JPA-07-004` §20.1 的 `parser-registry` 工厂入口）。
//!
//! P2 把这段放在 `parser-core` 的 `registry.rs` 里（`ParserRegistry::with_builtin_parsers`）。
//! 拆成多个 crate 后那条边变成 `parser-core → parser-jfr`，而各解析器 crate 又必须
//! 依赖 `parser-core` 的 trait —— cargo 直接拒绝循环依赖。清单因此上移到本 crate：
//! `data-format` 同时依赖 `parser-core` 与六个解析器，方向合法。
//!
//! 「内置清单单点维护」这条 P2 已登记的理由不变：装配方仍然不得自己 `register` 三个
//! 解析器，否则「哪些格式能导入」会随调用点不同而变化。为保持调用写法
//! `ParserRegistry::with_builtin_parsers()` 不变，这里用 extension trait 挂回去；
//! 代价是使用方需 `use jpa_data_format::BuiltinParsers;` 把 trait 带入作用域
//! （Rust 的硬约束，已按计划 §5 登记为偏差）。

use jpa_parser_core::ParserRegistry;
use jpa_parser_gc_log::{GcLogParser, GC_LOG_PARSER_ID};
use jpa_parser_hprof::{HprofParser, HPROF_PARSER_ID};
use jpa_parser_jfr::{JfrParser, JFR_PARSER_ID};
use jpa_parser_otel::{OtelParser, OTLP_PARSER_ID};
use jpa_parser_profile::{ProfileParser, PROFILE_PARSER_ID};
use jpa_parser_thread_dump::{ThreadDumpParser, THREAD_DUMP_PARSER_ID};

/// 把内置解析器装配回 [`ParserRegistry`]。
pub trait BuiltinParsers {
    /// 装配 P2 的三个 + P4 的一个 + P5 的一个 + P6 的一个内置解析器（共六个）。
    fn with_builtin_parsers() -> Self;

    /// 内置解析器 id（升序），供守护测试核对「六个都装上了」。
    fn builtin_ids() -> Vec<&'static str>;
}

impl BuiltinParsers for ParserRegistry {
    /// JFR 用 [`JfrParser::new`]（允许外部 `jfr` 工具）而不是 `native_only`，因为
    /// 计划 §10 要求 GD-001 的 record 级解码在工具可用时必须发生；
    /// 工具缺失时它自己降级为 `PartialResult`，不静默丢数据。
    fn with_builtin_parsers() -> Self {
        let mut registry = Self::new();
        // 四个 id 互不相同，register 只可能因空 id 失败；用 debug_assert 兜住
        for parser in [
            std::sync::Arc::new(GcLogParser::new()) as std::sync::Arc<dyn jpa_parser_core::Parser>,
            std::sync::Arc::new(ThreadDumpParser::new()),
            std::sync::Arc::new(JfrParser::new()),
            // P4 WP-P4-002：内置装配用默认声明（profile 类型与权重单位皆 UNDECLARED）。
            // 这是**故意不用便利值**：内置清单如果自带 `cpu` 默认，就等于替所有调用方
            // 猜了采样语义，直接违反 §8.4。要声明走 `ProfileParser::with_profile_type`。
            std::sync::Arc::new(ProfileParser::new()),
            // P5 WP-P5-001~003：HPROF 解析器在脚手架阶段就**必须**进内置清单，理由两条：
            // 1. 架构守护规则 4（`parser_crates_do_not_reach_each_other_or_the_storage_layer`）
            //    要求门面接上每一个 parser crate；
            // 2. 不装它则 `.hprof` 导入表现为「找不到解析器」，而当时装上它表现为
            //    「已识别但未支持」——后者才是真结论，也是 Stage 3 能直接在上面
            //    填实现的接口（P5 Stage 3 已落地，档位现为 `Full`/`Experimental`）。
            std::sync::Arc::new(HprofParser::new()),
            // P6 WP-P6-009：OTLP 离线接入（Stage 3 起为真实现）。它与 HPROF 同为
            // parser crate，但**识别形态不同**：HPROF 按 `JAVA PROFILE` 魔数给出决定性
            // 证据，OTLP 无魔数（`JPA-03-009 §18.2` 第 1 条），识别靠 `detector.rs` 的
            // 内容证据 + 必需字段回读双门槛，证据级别是 `Structure`；两编码（JSON /
            // Protobuf）均认领，能力档位给 `Compatible` 而不是 `Full`（D-96 / R-57）。
            // 仍然**必须装**：① 架构守护规则 4 要求门面接上每一个 parser crate；
            // ② 不装它则 `.json`/`.pb` 的 OTLP 导入表现为「找不到解析器」，而真实
            //    结论是「能识别、能解析、但不保证覆盖全部字段」。
            std::sync::Arc::new(OtelParser::new()),
        ] {
            let id = parser.descriptor().id;
            if registry.register(parser).is_err() {
                debug_assert!(false, "内置解析器 {id} 注册失败");
            }
        }
        registry
    }

    fn builtin_ids() -> Vec<&'static str> {
        vec![
            JFR_PARSER_ID,
            GC_LOG_PARSER_ID,
            THREAD_DUMP_PARSER_ID,
            PROFILE_PARSER_ID,
            HPROF_PARSER_ID,
            OTLP_PARSER_ID,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_parser_core::ParserRegistry;

    #[test]
    fn builtin_registry_ships_exactly_the_six_p2_p4_p5_p6_parsers() {
        // P2 计划 §10 给了三个导入器，P4 计划 §Stage 1 加 parser-profile，P5 计划
        // §Stage 1 加 parser-hprof，P6 计划 §Stage 1 加 parser-otel（共六个）；
        // 多装或少装都会在这里暴露。
        let registry = ParserRegistry::with_builtin_parsers();
        assert_eq!(registry.len(), 6, "内置解析器个数应为 6");
        let mut ids = registry.ids();
        ids.sort();
        let mut expected = ParserRegistry::builtin_ids()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(ids, expected, "注册表内容必须与内置清单逐项一致");
        for id in ParserRegistry::builtin_ids() {
            assert!(registry.get(id).is_some(), "内置解析器 {id} 取不到");
        }
        // 六种格式各自只有一名代表：格式→解析器是分派的唯一路径
        let formats = registry.formats();
        assert_eq!(
            formats.len(),
            6,
            "六个解析器应声称六种不同格式: {formats:?}"
        );
        for format in &formats {
            assert_eq!(
                registry.for_format(*format).len(),
                1,
                "{}/{} 格式应有且只有一个解析器",
                format.label(),
                registry.for_format(*format).len()
            );
        }
    }

    #[test]
    fn builtin_registration_refuses_a_second_copy_of_the_same_parser() {
        // 「用的是哪个解析器」是审计事实，静默覆盖会让 §19.1 的溯源失真
        let mut registry = ParserRegistry::with_builtin_parsers();
        let again = std::sync::Arc::new(JfrParser::new());
        let error = registry.register(again).expect_err("重复 id 必须被拒绝");
        assert!(
            error.to_string().contains(JFR_PARSER_ID),
            "报错要指名冲突的 id: {error}"
        );
        assert_eq!(registry.len(), 6, "拒绝后注册表不应变动");
    }
}
