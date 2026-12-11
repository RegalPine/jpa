//! C 侧 agent 与核心侧接收器的**逐字节对账**（计划 §Stage 7 第 2 条的可验证面）。
//!
//! # 为什么用例住在这里而不是 `crates/agent-jvmti/tests/`
//!
//! 那个 crate 是 `crate-type = ["cdylib"]` 且 `test = false`，集成用例**无从链接**它
//! （没有 rlib 面）。而这里要钉的东西本来就不需要链接 agent——需要的是**读它的源码**。
//! 于是用例住在核心侧这一边，用 `CARGO_MANIFEST_DIR` 走到兄弟 crate 的 `.c` 文件。
//!
//! # 这个文件在防什么
//!
//! 协议两端的错位是**静默**的：C 侧把 `exception_tag` 写到偏移 40 而不是 34，核心侧
//! 照样能解出一条记录，只是解出来的是别的字段；agent 少发一个字节，接收侧只会
//! 按 magic 断链并归因成「对端异常」。编译与单测都看不见这件事，所以必须有人把两侧
//! 的字面量钉在同一张表上（偏差 **D-196**）。
//!
//! 七项业务线程禁令同理：C 侧无法在类型系统里表达「这里不许发网络请求」，只能靠
//! 断言把清单与源码钉在一起（`BUSINESS_THREAD_PROHIBITIONS` 的落点）。

use jpa_diagnostics::ingestion::{
    record_offset, CtlKind, FrameKind, Receiver, BUILD_MAX, BUSINESS_THREAD_PROHIBITIONS,
    HELLO_FIXED_BYTES, INSTANCE_BYTES, RECORD_FIELD_COUNT, STOP_GLOBAL_BYTES, STOP_PROBE_BYTES,
    TOKEN_BYTES,
};

/// C 侧 agent 源码（与本 crate 同级）。
fn agent_source() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-jvmti/src/jvmti_agent.c");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读不到 agent 源码 {}：{e}", path.display()))
}

/// Rust 侧转发层源码（D-201 的可测面）。
fn agent_glue_source() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-jvmti/src/lib.rs");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读不到 agent 转发层源码 {}：{e}", path.display()))
}

/// 取 `#define NAME <token>` 的数值。缺失或不是整数即 panic——不写「跳过」。
///
/// 这里必须自己剥注释与整数后缀，因为 C 侧的写法不统一：`#define TOKEN_BYTES 32u`
/// 与 `#define FRAME_MAGIC ... /* 四字节 */` 都要能读出来，否则「解析不出来」会
/// 被误报成「常量不存在」，而这个测试要防的恰恰是两侧脱钩。
fn c_define(src: &str, name: &str) -> u64 {
    let prefix = format!("#define {name}");
    for line in src.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let code = rest.split("//").next().unwrap_or_default();
        let code = code.split("/*").next().unwrap_or_default();
        let Some(token) = code.split_whitespace().next() else {
            continue;
        };
        let token = token.trim_end_matches(['u', 'U', 'l', 'L']);
        let parsed = match token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
        {
            Some(hex) => u64::from_str_radix(hex, 16),
            None => token.parse::<u64>(),
        };
        if let Ok(value) = parsed {
            return value;
        }
    }
    panic!("C 侧找不到可解析的 `#define {name}`：协议常量被删、改名或换成了非整数值");
}

/// 取 `JPA_STATIC_ASSERT(offsetof(struct probe_event, FIELD) == N, ...)` 里的 `N`。
fn c_field_offset(src: &str, field: &str) -> usize {
    let marker = format!("offsetof(struct probe_event, {field}) == ");
    for line in src.lines() {
        if let Some(at) = line.find(&marker) {
            let rest = &line[at + marker.len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            return digits
                .parse()
                .unwrap_or_else(|_| panic!("字段 {field} 的偏移断言读不出数字"));
        }
    }
    panic!("C 侧没有 `offsetof(..., {field})` 的静态断言：那个字段的偏移再没人钉住");
}

/// 取一个 C 函数的源码文本（从签名首行到行首 `}`）。
///
/// 判据是「顶格 + 含 `name(` + 不以 `;` 结尾」：顶格排掉缩进的调用点，`;` 排掉
/// 前置声明。不这么写的话，`static void emit(...)` 这种换行参数表会匹配不到。
fn c_function(src: &str, name: &str) -> String {
    let needle = format!("{name}(");
    let start = src
        .lines()
        .position(|line| {
            !line.starts_with([' ', '\t', '/', '#'])
                && line.contains(&needle)
                && !line.trim_end().ends_with(';')
        })
        .unwrap_or_else(|| {
            panic!("C 侧找不到函数 `{name}` 的定义：热路径改名字了，禁令断言会失效")
        });
    let mut body = String::new();
    for line in src.lines().skip(start) {
        if line.starts_with('}') {
            assert!(!body.is_empty(), "函数 `{name}` 的签名行后面找不到函数体");
            return body;
        }
        body.push_str(line);
        body.push('\n');
    }
    panic!("函数 `{name}` 找不到结束大括号（缩进风格变了）");
}

#[test]
fn the_c_frame_constants_match_the_rust_wire_table() {
    let src = agent_source();
    assert_eq!(
        c_define(&src, "FRAME_HEADER_BYTES") as usize,
        jpa_diagnostics::ingestion::FRAME_HEADER_BYTES,
        "帧头宽度两侧不一致：接收侧会按 magic 断链，报的是「对端异常」而不是「头变了」"
    );
    assert_eq!(
        c_define(&src, "HELLO_FIXED_BYTES") as usize,
        HELLO_FIXED_BYTES
    );
    assert_eq!(c_define(&src, "INSTANCE_BYTES") as usize, INSTANCE_BYTES);
    assert_eq!(c_define(&src, "TOKEN_BYTES") as usize, TOKEN_BYTES);
    assert_eq!(c_define(&src, "BUILD_MAX") as usize, BUILD_MAX);
    assert_eq!(
        c_define(&src, "EVENT_RECORD_BYTES"),
        64,
        "定长记录是预算面的基数"
    );
    assert_eq!(c_define(&src, "BATCH_HEADER_BYTES"), 10);
    assert_eq!(c_define(&src, "DISCARD_BYTES"), 24);
    assert_eq!(c_define(&src, "BYE_BYTES"), 9);
    assert_eq!(c_define(&src, "CANCEL_ACK_BYTES"), 26);
    // 主版本号两侧各有一份字面量，必须跟 Receiver 的协商基准同源。
    assert_eq!(
        c_define(&src, "PROTOCOL_MAJOR"),
        u64::from(Receiver::supported_major()),
        "C 侧上报的主版本与 Receiver::supported_major() 不一致，握手会被当场拒掉"
    );
    assert_eq!(
        c_define(&src, "PROTOCOL_MINOR"),
        0,
        "次版本号不参与协商，改了只能靠这里发现"
    );
    // 魔数是四个字面量，不是 `#define`：单独钉，否则改成 "JPA2" 不会有任何测试变红。
    assert!(
        src.contains("{'J', 'P', 'A', '1'}"),
        "FRAME_MAGIC 的字面量形状变了，两侧魔数就不再同源"
    );
}

#[test]
fn the_c_inbound_and_outbound_frame_codes_match_the_rust_tables() {
    let src = agent_source();
    let inbound = [
        ("KIND_HELLO", FrameKind::Hello),
        ("KIND_BATCH", FrameKind::Batch),
        ("KIND_DISCARD", FrameKind::Discard),
        ("KIND_BYE", FrameKind::Bye),
        ("KIND_CANCEL_ACK", FrameKind::CancelAck),
    ];
    for (name, kind) in inbound {
        assert_eq!(
            c_define(&src, name),
            u64::from(kind.as_u8()),
            "入站类别 {name} 与 FrameKind::{kind:?} 不一致"
        );
    }
    let outbound = [
        ("CTL_PAUSE", CtlKind::Pause),
        ("CTL_RESUME", CtlKind::Resume),
        ("CTL_CANCEL", CtlKind::Cancel),
        ("CTL_STOP", CtlKind::Stop),
    ];
    for (name, kind) in outbound {
        assert_eq!(
            c_define(&src, name),
            u64::from(kind.as_u8()),
            "出站命令 {name} 与 CtlKind::{kind:?} 不一致"
        );
    }
    // 两个取值空间必须真的不重叠：重叠意味着一侧会把控制帧当数据帧解。
    for (_, inbound_kind) in &inbound {
        for (_, outbound_kind) in &outbound {
            assert_ne!(inbound_kind.as_u8(), outbound_kind.as_u8());
        }
    }
}

#[test]
fn the_c_record_field_offsets_match_the_rust_offsets() {
    let src = agent_source();
    let fields = [
        ("method_id", record_offset::METHOD_ID),
        ("thread_id", record_offset::THREAD_ID),
        ("timestamp_nanos", record_offset::TIMESTAMP_NANOS),
        ("depth", record_offset::DEPTH),
        ("kind", record_offset::KIND),
        ("flags", record_offset::FLAGS),
        ("pad", record_offset::PAD),
        ("exception_tag", record_offset::EXCEPTION_TAG),
        ("reserved", record_offset::RESERVED),
    ];
    for (name, rust_offset) in fields {
        assert_eq!(
            c_field_offset(&src, name),
            rust_offset,
            "字段 {name} 的偏移两侧不一致（C 静态断言 vs record_offset::{name}）"
        );
    }
    // 字段数 8 与「保留区 = 64 - 42」这两条也得对得上，否则 budget.rs 的字节估算会偏。
    assert_eq!(RECORD_FIELD_COUNT, 8);
    assert_eq!(c_field_offset(&src, "reserved"), 64 - 22);
}

#[test]
fn the_c_event_and_flag_literals_match_the_rust_tables() {
    let src = agent_source();
    use jpa_diagnostics::ingestion::{hello_cap, record_flag, record_kind};
    assert_eq!(
        c_define(&src, "RECORD_ENTER"),
        u64::from(record_kind::ENTER)
    );
    assert_eq!(c_define(&src, "RECORD_EXIT"), u64::from(record_kind::EXIT));
    assert_eq!(
        c_define(&src, "RECORD_EXCEPTION"),
        u64::from(record_kind::EXCEPTION)
    );
    assert_eq!(
        c_define(&src, "FLAG_VIRTUAL_THREAD"),
        u64::from(record_flag::VIRTUAL_THREAD)
    );
    assert_eq!(
        c_define(&src, "FLAG_COARSE_CLOCK"),
        u64::from(record_flag::COARSE_CLOCK)
    );
    assert_eq!(
        c_define(&src, "FLAG_RING_WRAPPED"),
        u64::from(record_flag::RING_WRAPPED)
    );
    assert_eq!(
        c_define(&src, "FLAG_THREAD_TERMINATED"),
        u64::from(record_flag::THREAD_TERMINATED)
    );
    assert_eq!(
        c_define(&src, "CAP_CANCEL_ACK"),
        u64::from(hello_cap::CANCEL_ACK)
    );
    assert_eq!(
        c_define(&src, "CAP_DISCARD_REPORT"),
        u64::from(hello_cap::DISCARD_REPORT)
    );
    // BYE 与 StopCause 的传输码同样两侧各写了一遍，必须一起钉住。
    for (code, name) in [
        ("BYE_DETACHED", 1u8),
        ("BYE_TARGET_EXITING", 2),
        ("BYE_BUFFER_EXHAUSTED", 3),
        ("BYE_STOPPED", 4),
    ] {
        assert_eq!(c_define(&src, code), u64::from(name), "{code} 的传输码漂移");
    }
    for (code, name) in [
        ("CAUSE_UNKNOWN", 0u8),
        ("CAUSE_USER_REQUESTED", 1),
        ("CAUSE_TIMED_OUT", 2),
        ("CAUSE_BUDGET_EXCEEDED", 3),
        ("CAUSE_SECURITY_STOP", 4),
        ("CAUSE_INTERNAL_FAULT", 5),
    ] {
        assert_eq!(c_define(&src, code), u64::from(name), "{code} 的传输码漂移");
    }
}

#[test]
fn every_business_thread_prohibition_is_named_in_the_agent_source() {
    // 七条一条都不许少：清单在 Rust 侧，落点在 C 侧，中间只靠这段文本连接。
    let src = agent_source();
    for tag in BUSINESS_THREAD_PROHIBITIONS {
        assert!(
            src.contains(tag),
            "禁令 {tag} 在 jvmti_agent.c 里既没有落点也没有说明（清单与源码脱钩）"
        );
    }
    assert_eq!(BUSINESS_THREAD_PROHIBITIONS.len(), 7);
}

#[test]
fn the_hot_path_bodies_call_none_of_the_prohibited_apis() {
    // 注释里写了禁令不算数——真正的判据是热路径函数体里没有那些调用。
    let src = agent_source();
    let banned = [
        "send(",
        "recv(",
        "write(",
        "read(",
        "fopen",
        "fwrite",
        "fprintf",
        "malloc(",
        "realloc(",
        "sprintf",
        "snprintf",
        "getaddrinfo",
        "CallObjectMethod",
        "CallStatic",
        "GetCallingContext",
    ];
    for function in ["on_method_entry", "on_method_exit"] {
        let body = c_function(&src, function);
        for call in banned {
            assert!(
                !body.contains(call),
                "`{function}` 里出现了 {call}：业务线程回调不许做这件事"
            );
        }
    }
    // 产记录入口也不许现场分配：块池在装载时一次性建好。
    let emit = c_function(&src, "emit");
    for call in ["malloc(", "realloc(", "sprintf", "fprintf", "write("] {
        assert!(
            !emit.contains(call),
            "`emit` 里出现了 {call}：热路径现场分配会把开销推到被追进程上"
        );
    }
}

#[test]
fn the_single_probe_stop_payload_is_agreed_on_both_sides() {
    // D-198：Stop 帧靠载荷长度区分「全局停」与「只停一个探针」，两侧判据必须一致。
    let src = agent_source();
    assert_eq!(STOP_GLOBAL_BYTES, 1);
    assert_eq!(STOP_PROBE_BYTES, 9);
    assert!(
        src.contains("len >= 9"),
        "C 侧不再按 9 字节判单探针停止，StopProbe 会被当成全局停"
    );
    assert!(
        src.contains("le_u64(payload + 1)"),
        "C 侧读 method_id 的偏移不再是 cause 之后 1 字节"
    );
}

#[test]
fn the_jvm_entry_points_are_exported_from_rust_and_not_from_c() {
    // D-201 的回归锁：C 侧一旦直接命名 `Agent_OnAttach`，rustc 的
    // `-Wl,-exported_symbols_list` 会把它降为非外部、再被 `-Wl,-dead_strip` 剔除，
    // 编出一个导出表为空的 dylib——cargo 全程报绿，只有 JVM 装载时才失败。
    let src = agent_source();
    let glue = agent_glue_source();
    for internal in [
        "jpa_agent_on_attach",
        "jpa_agent_on_load",
        "jpa_agent_on_unload",
    ] {
        assert!(
            src.contains(internal),
            "C 侧少了内部入口 {internal}：转发层会链接失败"
        );
    }
    assert!(
        !src.contains("JNICALL Agent_On"),
        "C 侧又直接命名了 JVM 入口，导出会被 rustc 的符号表接管而静默丢弃"
    );
    let lines: Vec<&str> = glue.lines().collect();
    for exported in ["Agent_OnAttach", "Agent_OnLoad", "Agent_OnUnload"] {
        // 逐入口查「紧邻上方有没有 `#[unsafe(no_mangle)]`」：只全局查一次会让
        // 「三个入口只挂了一个属性」这种形状过关，而它恰好是 cfg 分支里会犯的错。
        // 两个 cfg 臂（编译成与没编译成）共四处定义都要查，不能只看第一处。
        let needle = format!("pub unsafe extern \"C\" fn {exported}(");
        let sites: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.trim_start().starts_with(&needle))
            .map(|(index, _)| index)
            .collect();
        assert!(
            !sites.is_empty(),
            "Rust 侧找不到 `{exported}` 的 extern \"C\" 定义：入口符号没交出去"
        );
        for at in sites {
            let from = at.saturating_sub(2);
            assert!(
                lines[from..=at]
                    .iter()
                    .any(|line| line.trim_start() == "#[unsafe(no_mangle)]"),
                "`{exported}` 在第 {} 行处的定义上方三行内没有 `#[unsafe(no_mangle)]`：\
                 这一支会被导出表丢掉",
                at + 1
            );
        }
    }
    // 降级臂必须导出同名符号并返回失败，而不是缺席——缺席会让「没装 JDK」看起来像「装上了」。
    assert!(
        glue.contains("JVMTI_ERROR_ONLOAD_FAILURE") && glue.contains("jpa_agent_compiled"),
        "无 JDK 头文件臂的降级入口不见了"
    );
}
