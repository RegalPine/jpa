//! Windows 控制台输出码页的**条件性**切换（**R6**，痛点 18 的降级方案）。
//!
//! # 这一层为什么在 kernel
//!
//! kernel 的 unsafe 面是**登记制**的（crate 级 `deny(unsafe_code)` + 本模块与
//! `procres` 两处 `allow`，由 `tests/unsafe_boundary.rs` 钉住）；全仓另两处 unsafe 落点—
//! —`agent-jvmti` 的 JVMTI C ABI 与 `collector-attach/src/discovery.rs:427` 的
//! `geteuid`（`#[cfg(unix)]`）——不在该用例的约束范围内。而 `GetConsoleOutputCP` /
//! `SetConsoleOutputCP` 是 kernel32 的 FFI——按 [`crate`] 模块头的口径「Windows 分支走
//! kernel32 的 `extern` 声明，不引入额外 crate」，这里也不为两个函数拉一个 `windows-sys`
//! 依赖（新增依赖要走 O7 白名单审批，为一个编码兜底不值当）。
//!
//! # 为什么是「条件性」而不是无条件切换
//!
//! 计划 R6 的降级理由写得很明确：`parity.rs` 钉的是 **stdout 字节**（单一 JSON
//! 文档 + stderr 为空）。无条件 `SetConsoleOutputCP(CP_UTF8)` 会改变控制台对
//! 子进程输出的解释方式，一旦某个环节按新码页重新编码，逐字节比对就红。
//! 因此本模块的闸门是三条，**缺一不切**：
//!
//! 1. 只在 Windows 上有意义（拿不到码页 ⇒ 视为「无控制台」，不动）；
//! 2. 只在 stdout 是 **tty** 时切（重定向到 pipe / 文件时，字节由我们直接写，
//!    码页不参与解释，切了只有风险没有收益）；
//! 3. 当前已是 UTF-8（65001）就不再做一次「切换」——幂等性让调用方可以把本
//!    函数放在每次启动路径上。
//!
//! # 一个显式的逃生口
//!
//! `JPA_FORCE_UTF8_CONSOLE=1` 时跳过第 2 条。这不是为了让默认行为变宽，而是因为
//! 现场的真实用法是 **PowerShell 捕获输出**（管道，非 tty）：痛点 18 的乱码就发生
//! 在那条路径上。默认关 ⇒ 测试与 CI 字节不变；用户显式开 ⇒ 能拿到正确中文。
//!
//! # 失败不阻断
//!
//! `SetConsoleOutputCP` 返回 0（老终端宿主拒绝切换）时本模块只回报
//! [`ConsoleSwitch::Failed`]，由调用方决定是沉默还是披露。**不得**因为切不动就
//! 让命令失败——那是把一个显示问题升级成功能问题。

#![allow(unsafe_code)]

/// UTF-8 控制台的 Windows 码页标识。
pub const CP_UTF8: u32 = 65_001;

/// 强制切换的环境变量名（值为 `1` / `true` / `yes` 时生效，大小写不敏感）。
pub const FORCE_ENV_VAR: &str = "JPA_FORCE_UTF8_CONSOLE";

/// 一次切换的结局。做成枚举而不是 `bool`，是为了让 `doctor` 与错误话术能说出
/// **为什么没切**——「没切」有三种完全不同的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleSwitch {
    /// 非 Windows，或进程没有关联控制台：码页概念不适用。
    NotWindows,
    /// 当前已是 UTF-8，无需切换（幂等路径）。
    AlreadyUtf8,
    /// stdout 不是 tty 且未显式强制：为保住字节输出契约，跳过。
    SkippedRedirect,
    /// 切换成功，携带切换前的码页（供披露与回滚诊断）。
    Switched {
        /// 切换前的输出码页
        previous: u32,
    },
    /// API 拒绝切换：静默降级，调用方至多披露一句。
    Failed,
}

impl ConsoleSwitch {
    /// 是否真的动过控制台。
    #[must_use]
    pub const fn switched(self) -> bool {
        matches!(self, Self::Switched { .. })
    }

    /// 稳定标签（进报告 / doctor 表格，不随措辞改动）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotWindows => "NOT_WINDOWS",
            Self::AlreadyUtf8 => "ALREADY_UTF8",
            Self::SkippedRedirect => "SKIPPED_REDIRECT",
            Self::Switched { .. } => "SWITCHED",
            Self::Failed => "FAILED",
        }
    }

    /// 切换前的码页；只有真切过才有值。
    #[must_use]
    pub const fn previous_codepage(self) -> Option<u32> {
        match self {
            Self::Switched { previous } => Some(previous),
            _ => None,
        }
    }
}

/// 闸门本体：给定「stdout 是否是 tty」「是否显式强制」「当前码页」，要不要切。
///
/// 纯函数、与平台无关，因此三个分支都能在任意开发机上被测（`current` 传
/// `None` 就是在模拟非 Windows / 无控制台）。
#[must_use]
pub fn should_switch(is_terminal: bool, forced: bool, current: Option<u32>) -> bool {
    match current {
        // 没有码页可查 ⇒ 没有控制台，切了也没有读者
        None => false,
        // 已经是 UTF-8 ⇒ 不重复切（保证可放在每次启动路径上）
        Some(CP_UTF8) => false,
        // 重定向时不切，是 parity 字节契约的护城河；显式强制是用户的意思表示
        Some(_) => is_terminal || forced,
    }
}

/// 读当前控制台输出码页。非 Windows 返回 `None`。
#[must_use]
pub fn console_output_codepage() -> Option<u32> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetConsoleOutputCP() -> u32;
        }
        // SAFETY: `GetConsoleOutputCP` 无参数、无指针，返回 u32（无控制台时为 0，
        // 0 不是任何有效码页，交由调用方判空）。
        let cp = unsafe { GetConsoleOutputCP() };
        if cp == 0 {
            None
        } else {
            Some(cp)
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 按三条闸门尝试把控制台输出码页切成 UTF-8。
///
/// `is_terminal` 由调用方传入（`std::io::stdout().is_terminal()`）：本模块不去
/// 探测标准流，免得把「谁在读」这件事变成两处真相——入口层知道自己往哪个 fd 写。
#[must_use]
pub fn switch_console_output_to_utf8(is_terminal: bool) -> ConsoleSwitch {
    let current = console_output_codepage();
    // 先判「有没有码页可切」再看环境变量：非 Windows 上直接返回，
    // 不去读 `env`——并行用例里一处读一处写会变成飘红的测不准。
    let Some(previous) = current.filter(|cp| *cp != CP_UTF8) else {
        return if current.is_some() {
            ConsoleSwitch::AlreadyUtf8
        } else {
            ConsoleSwitch::NotWindows
        };
    };
    if !should_switch(is_terminal, force_requested(), current) {
        return ConsoleSwitch::SkippedRedirect;
    }
    set_console_output_cp(CP_UTF8, previous)
}

/// 是否显式要求强制切换。
#[must_use]
pub fn force_requested() -> bool {
    std::env::var(FORCE_ENV_VAR)
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            value == "1" || value == "true" || value == "yes"
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn set_console_output_cp(cp: u32, previous: u32) -> ConsoleSwitch {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleOutputCP(code_page: u32) -> i32;
    }
    // SAFETY: 参数是本函数栈上的 u32，返回 BOOL（0 = 失败）。不跨线程共享状态，
    // 且调用点已在进程启动的最前段（尚无其它线程读取码页）。
    let ok = unsafe { SetConsoleOutputCP(cp) };
    if ok == 0 {
        ConsoleSwitch::Failed
    } else {
        ConsoleSwitch::Switched { previous }
    }
}

#[cfg(not(windows))]
fn set_console_output_cp(_cp: u32, _previous: u32) -> ConsoleSwitch {
    // 非 Windows 根本走不到这里（`console_output_codepage()` 恒为 `None`）。
    // 写一个不说「切换成功」的兜底分枝，而不是 unreachable!：会说谎的兜底分支
    // 只会在未来有人拆掉前面的闸门时才被踩到，那时它必须仍是诚实的。
    ConsoleSwitch::NotWindows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_requires_a_codepage_utf8_gap_and_a_reason() {
        // 无控制台 / 非 Windows：无论另外两条怎么都不切
        assert!(!should_switch(true, true, None));
        assert!(!should_switch(false, true, None));
        // 已是 UTF-8：幂等，不重复切
        assert!(!should_switch(true, true, Some(CP_UTF8)));
        // 有码页且非 UTF-8：tty 或强制才切
        assert!(should_switch(true, false, Some(936)));
        assert!(!should_switch(false, false, Some(936)));
        assert!(should_switch(false, true, Some(936)));
    }

    #[test]
    fn a_redirection_is_never_switched_by_default() {
        // 这一条是 parity.rs 的护城河，单独钉一次：管道 / 文件重定向 + 未强制 ⇒ 不切
        assert!(!should_switch(false, false, Some(437)));
        assert!(!should_switch(false, false, Some(936)));
    }

    #[test]
    fn only_a_real_switch_carries_a_previous_codepage() {
        assert_eq!(ConsoleSwitch::AlreadyUtf8.previous_codepage(), None);
        assert_eq!(ConsoleSwitch::Failed.previous_codepage(), None);
        assert_eq!(
            ConsoleSwitch::Switched { previous: 936 }.previous_codepage(),
            Some(936)
        );
        assert!(ConsoleSwitch::Switched { previous: 936 }.switched());
        assert!(!ConsoleSwitch::SkippedRedirect.switched());
    }

    #[test]
    fn every_outcome_has_a_stable_label_for_disclosure() {
        let rows = [
            ConsoleSwitch::NotWindows,
            ConsoleSwitch::AlreadyUtf8,
            ConsoleSwitch::SkippedRedirect,
            ConsoleSwitch::Switched { previous: 936 },
            ConsoleSwitch::Failed,
        ];
        let mut seen: Vec<&str> = Vec::new();
        for row in rows {
            let label = row.label();
            assert!(!label.is_empty(), "标签不能是空串");
            assert!(
                label
                    .chars()
                    .all(|ch| ch.is_uppercase() || ch == '_' || ch.is_ascii_digit()),
                "标签是 SCREAMING_SNAKE，不是散文：{label}"
            );
            seen.push(label);
        }
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), rows.len(), "五种结局必须有五个不同标签");
    }

    #[test]
    fn the_force_switch_only_accepts_obvious_truthy_values() {
        // 本用例只在测试进程内改环境变量，而 std 的 env 在 Windows 上是进程全局的：
        // 用一组**唯一**的取值断言，避免与其它用例并行时互相污染。
        for (value, expected) in [
            ("1", true),
            ("TRUE", true),
            (" yes ", true),
            ("0", false),
            ("", false),
        ] {
            std::env::set_var(FORCE_ENV_VAR, value);
            assert_eq!(force_requested(), expected, "`{value}` 的判定不符合预期");
        }
        std::env::remove_var(FORCE_ENV_VAR);
        assert!(!force_requested(), "变量缺失时默认不强制");
    }

    #[cfg(unix)]
    #[test]
    fn a_non_windows_process_reports_not_windows_instead_of_failing() {
        // 三个平台都要绿：非 Windows 上「没切」必须是有名字的结局，而不是 panic 或错误
        assert_eq!(
            switch_console_output_to_utf8(true),
            ConsoleSwitch::NotWindows,
            "unix 上不得声称切换成功"
        );
    }
}
