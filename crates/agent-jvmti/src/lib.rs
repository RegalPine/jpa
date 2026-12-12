//! `jpa-agent-jvmti` —— JVMTI 探针 agent 的 C 胶水（JPA-05-002 §19、P7 计划口径 **O7**；
//! WP-P7-011 动态方法追踪的后端）。
//!
//! # Rust 面为什么不是「完全空」
//!
//! 事件模式设置、环形缓冲、幂等停止全在 C 侧（见下 R-66 段），Rust 面**只剩**三个
//! 转发函数。它们不是可有可无的样板：rustc 给 `cdylib` 传的是
//! **`-Wl,-exported_symbols_list`**（实测 linker 命令行），表外符号一律降为非外部，
//! 再叠加 `-Wl,-dead_strip` 就会被整体剔除。C 侧直接命名 `Agent_OnAttach` 编出来的
//! 是一个「`__text` 为 0、导出表为空」的 dylib——装载失败的原因在 JVM 侧只报
//! `onattach()=0:103`，`nm -gU` 只报 `no symbols`。因此 JVM 要求的符号必须由 Rust 的
//! `#[no_mangle]` 交出（偏差 **D-201**），C 侧对应改名为 `jpa_agent_on_*`。
//!
//! # 装载形态（三条不可协商）
//!
//! 1. 产物是 `libjpa_agent_jvmti.dylib`（`crate-type = ["cdylib"]`），由 **attach 侧以
//!    文件路径**经 `VirtualMachine.loadAgent` 装载，入口是 `Agent_OnAttach`；
//! 2. 本 crate **零 jpa-\* 依赖**、**不被任何 rlib 依赖**（架构守护
//!    `agent_jvmti_is_not_linked_into_any_rlib` 钉这条；漏钉就等于把 C 代码链进主程序，
//!    而「零依赖」只写在注释里等于没写）。上面的 `extern "C"` 声明指向的是**本 crate
//!    自己**经 `build.rs` 编出的归档，不构成任何 crate 间依赖；
//! 3. 只追 `javac -g` 编译的类，无 debug info / 无 LineNumberTable 者显式 `UNSUPPORTED`，
//!    **不得用 JFR 采样冒充方法事件**（计划 §风险与降级第 1 行原文）。
//!
//! # 为什么 Rust 侧不直接写 `JvmtiEnv`
//!
//! `JvmtiEnv` 是函数表，表内偏移随 JDK 版本变化：跨版本手写偏移会**静默错位**——
//! 表现为「方法事件为空」或崩溃，而不是编译错误（风险表 **R-66**）。因此事件模式设置
//! （`SetEventNotificationMode` 的 Method Entry/Exit）、环形缓冲与 `stop` 幂等全部写在
//! C 侧，由 `cc` 针对**目标 JDK 自己的 `include/jvmti.h`** 编译取真偏移
//! （已核实：Temurin 21 arm64 与 Oracle 8u202 x86_64 两臂的 `include/jvmti.h` 均在位）。
//!
//! # 降级臂（`build.rs` 报 `NO_HEADERS` 或 `WINDOWS_NOT_PORTED`）
//!
//! 该臂**不编 C**，转发层因此落到一组只打印原因、直接返回失败的桩上（`cfg` 门由
//! `build.rs` 的 `cargo:rustc-cfg=jpa_agent_compiled` 控制）。这样做的理由是：本 crate
//! 是 cdylib 产物、不进任何 rlib 依赖图，让它在 CI 臂上编译失败等于把整个 workspace
//! 拖红；而把它编成一个「装载即失败且把原因写在 stderr」的 agent，比让它缺席更可查。
//! 两种降级的**下一步动作不同**（补 JDK 头文件 vs 等 POSIX→Win32 移植完成），所以
//! `degraded()` 按 STATUS 分开说，不合成一句。降级事实经 `env!("JPA_AGENT_JVMTI_STATUS")`
//! 供用例断言，不静默。
//!
//! # 生命周期归属
//!
//! 装载 / 卸载 / 超时 / 失败恢复**不住在本 crate**，全走
//! `jpa-diagnostics::probe::lifecycle`（Stage 7）——agent 只是一段被注入的 C 代码，
//! 它没有资格自己决定何时停止。
//!
//! # 本 crate 的用例住在哪里
//!
//! `[lib] test = false` 且 `crate-type = ["cdylib"]` ⇒ 这里**没有可链接的 rlib 面**，
//! `tests/` 里的集成用例无从链接本 crate。协议逐字节对账（C 侧 `write_frame` 与核心侧
//! `encode_frame` 的同源性、七项业务线程禁令、帧宽与偏移常量）因此住在
//! `crates/diagnostics/tests/agent_protocol.rs`（对着本 crate 的 `.c` 源文件 grep），
//! 真机装载取事件住在 POC-14 的 D/E 臂。

use std::os::raw::{c_char, c_int, c_void};

#[cfg(jpa_agent_compiled)]
unsafe extern "C" {
    fn jpa_agent_on_attach(vm: *mut c_void, options: *mut c_char, reserved: *mut c_void) -> c_int;
    fn jpa_agent_on_load(vm: *mut c_void, options: *mut c_char, reserved: *mut c_void) -> c_int;
    fn jpa_agent_on_unload(vm: *mut c_void);
}

/// JVM attach 入口（转发到 C 侧 `jpa_agent_on_attach`）。
///
/// # Safety
///
/// 由 JVM 调用，不由 Rust 代码调用。`vm` 必须是 `Agent_OnAttach` 交出的有效
/// `JavaVM*`，`options` 必须是 NUL 结尾字符串或 `NULL`（两者 C 侧都处理）。
#[cfg(jpa_agent_compiled)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Agent_OnAttach(
    vm: *mut c_void,
    options: *mut c_char,
    reserved: *mut c_void,
) -> c_int {
    // SAFETY: 三个指针原样转发，本函数不解引用；`options` 允许为 NULL，
    // C 侧 `parse_options` 对 NULL 判失败而不是解引用。
    unsafe { jpa_agent_on_attach(vm, options, reserved) }
}

/// 静态 `-agentlib:` 入口，与 [`Agent_OnAttach`] 共用一份实现。
///
/// # Safety
///
/// 同 [`Agent_OnAttach`]。
#[cfg(jpa_agent_compiled)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Agent_OnLoad(
    vm: *mut c_void,
    options: *mut c_char,
    reserved: *mut c_void,
) -> c_int {
    // SAFETY: 同上；静态 `-agentlib:` 与动态 attach 共用一份实现。
    unsafe { jpa_agent_on_load(vm, options, reserved) }
}

/// JVM 卸载入口（转发到 C 侧 `jpa_agent_on_unload`，那里走幂等 `do_stop`）。
///
/// # Safety
///
/// 由 JVM 调用；`vm` 只被丢弃，所以即使传 `NULL` 也不会崩——但仍不得由 Rust 侧
/// 自己当普通函数调：`do_stop` 会关 fd、改事件模式，重复调用只靠 C 侧那一次 CAS 拦住。
#[cfg(jpa_agent_compiled)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Agent_OnUnload(vm: *mut c_void) {
    // SAFETY: 转发不做解引用；C 侧 `jpa_agent_on_unload` 把 `vm` 转成 `(void)` 丢弃。
    unsafe { jpa_agent_on_unload(vm) }
}

/// JVMTI 的 `jvmtiError` 里表示「装载失败」的通用码。只在降级臂用得到：编了 C 的臂把
/// 返回码的决算权完全交给 C 侧（那里区分 `ILLEGAL_ARGUMENT` / `ABSENT_INFORMATION` /
/// `OUT_OF_MEMORY`，而降级臂只能报「根本没能装载」）。
#[cfg(not(jpa_agent_compiled))]
const JVMTI_ERROR_ONLOAD_FAILURE: c_int = 104;

/// 无 JDK 头文件臂：装载即失败，并把原因写在 stderr。
///
/// 返回 `JVMTI_ERROR_ONLOAD_FAILURE` 而不是 0——返回 0 意味着「装载成功」，核心侧会
/// 接着等一条永远不来的 `HELLO`，把一个「编不出来」的问题伪装成「连不上」。
///
/// # Safety
///
/// 不读任何入参；`unsafe` 只是为了与 [`Agent_OnAttach`] 的编译臂保持同一签名形状。
#[cfg(not(jpa_agent_compiled))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Agent_OnAttach(
    _vm: *mut c_void,
    _options: *mut c_char,
    _reserved: *mut c_void,
) -> c_int {
    degraded();
    JVMTI_ERROR_ONLOAD_FAILURE
}

/// 静态 `-agentlib:` 形态的降级臂，语义同上面的 [`Agent_OnAttach`]。
///
/// # Safety
///
/// 同上：不读任何入参。
#[cfg(not(jpa_agent_compiled))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Agent_OnLoad(
    _vm: *mut c_void,
    _options: *mut c_char,
    _reserved: *mut c_void,
) -> c_int {
    degraded();
    JVMTI_ERROR_ONLOAD_FAILURE
}

/// 降级臂的卸载入口：什么都没做（装载从未成功，也就没有可停的东西）。
///
/// # Safety
///
/// 不读入参；`unsafe` 只为与编译臂同一签名形状。
#[cfg(not(jpa_agent_compiled))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Agent_OnUnload(_vm: *mut c_void) {}

#[cfg(not(jpa_agent_compiled))]
fn degraded() {
    use std::io::Write;
    let status = env!("JPA_AGENT_JVMTI_STATUS");
    // 两种降级的下一步动作不同，说成一句就是把指引给错了人：`NO_HEADERS` 的主人
    // 该去设 `JPA_JVMTI_INCLUDE`/`JAVA_HOME` 再重编，而 `WINDOWS_NOT_PORTED` 的主人
    // 设了这两个变量也不会变——缺的是 POSIX→Win32 的移植，不是路径。
    let advice = if status == "WINDOWS_NOT_PORTED" {
        "本平台的 C 胶水尚未从 POSIX 移植到 Win32（依赖 pthread/socket/poll 一类头），\
         计划 §9.3 把该臂限定为 cargo check；设 JPA_JVMTI_INCLUDE 或换 JDK 都不改变结论"
    } else {
        "设 JPA_JVMTI_INCLUDE 或 JAVA_HOME 后重新构建才能装载"
    };
    let _ = writeln!(
        std::io::stderr(),
        "[jpa-agent] 本 dylib 未编入 C（JPA_AGENT_JVMTI_STATUS={}, \
         JPA_AGENT_JVMTI_HEADER={}）；{}",
        status,
        env!("JPA_AGENT_JVMTI_HEADER"),
        advice,
    );
}
