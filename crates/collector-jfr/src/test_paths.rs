//! 测试侧的平台中性**绝对路径**构造（只在 `cfg(test)` 下编译，不进产物）。
//!
//! # 为什么需要这一层
//!
//! 本 crate 有三处以 `Path::is_absolute()` 为判据的硬规则：
//! [`crate::heap_dump::assess`] 的规则 1、[`crate::recording`] 的 `dump` filename 校验、
//! [`crate::policy_templates`] 的 settings 落点校验。三条理由同源——落点在**目标 JVM 的
//! 工作目录**里解析（JPA-03-007 §4.3、JPA-07-007 §18.3），判据本身是对的，不能放宽。
//!
//! 但用例里的落点字面量沿用了 POSIX 形态（`/tmp/x.hprof`）。`Path::is_absolute()` 在
//! Windows 上要求**盘符前缀**——只有根没有盘的 `/tmp/x` 被读成「相对当前盘根」，判 false。
//! 实测后果是 36 例红在「落点不合法」这一条共同的早退上，把各用例真正要审的行为全部盖住
//! （登记见 P9 入口文档的 Windows 端口性偏差族）。
//!
//! # 为什么改写请求落点而不是改写全部字面量
//!
//! 断言文本里还有一批 `/srv/jpa/…`、`/tmp/…` 是**真机回显的输入原文**（POC-14 证据件，
//! 理由见 `heap_dump/tests.rs` 头注：证据里该路径已被脱敏成 `$HOME/…`，而登记段拒相对
//! 路径，故取中性形态）。那批字符串不经过上述判据，改动等于破坏取证对照。本模块只服务
//! 「会被送进校验的请求落点」，保持原字面量的层级与末段名，只在需要的平台补前缀。

use std::path::PathBuf;

/// 把用例中**以 `/` 起始的**落点改写成本机判定为绝对的路径。
///
/// 已经绝对的原样返回（unix 上 `/tmp/x` 即如此）。Windows 上补当前盘符并保持**正斜杠**
/// （`/tmp/x` → `F:/tmp/x`），两条理由缺一不可：
///
/// 1. 盘符：`Path::is_absolute()` 在 Windows 上要求「前缀 + 根」，只有根的 `/tmp/x`
///    被读成相对当前盘根，段 2 会把它当非法落点拒掉；
/// 2. 正斜杠：`command::reject_unsafe_chars` 无条件拒绝 `\`（注入面，JPA-03-004 §8.4），
///    所以 `F:\tmp\x` 这种 Windows 原生形态**送不进 jcmd 语句**。`PathBuf::push` 在
///    Windows 上插的正是 `\`，故整串必须手工拼好后一次构造。
///
/// 盘符取自 `current_dir()` 的首段（`std::env::current_drive` 在本仓 MSRV 下仍未稳定），
/// 取不到时退回 `C:`。刻意**不**改用 `std::env::temp_dir()`：那会带上用户名短名
/// （`C:\Users\WANGQI~1\AppData\Local\Temp`），把 8.3 形态引进这些本不接触文件系统的
/// 纯逻辑用例，与同仓 **D-344** 记录的短名误判撞在同一个坑里。
pub(crate) fn abs(posix: &str) -> PathBuf {
    let path = PathBuf::from(posix);
    if path.is_absolute() {
        return path;
    }
    // 只补「有根但缺盘符」的形态。真正相对的字面量（`heap.hprof`）原样返回——
    // `a_relative_path_is_refused_before_anything_is_sent` 审的就是它必须被拒，
    // 顺手把它变绝对等于把那条硬规则从用例里抹掉。
    if !posix.starts_with('/') {
        return path;
    }
    #[cfg(windows)]
    {
        let drive = std::env::current_dir()
            .ok()
            .and_then(|cwd| {
                cwd.components().next().map(|head| {
                    head.as_os_str()
                        .to_string_lossy()
                        .trim_end_matches(['\\', '/'])
                        .to_string()
                })
            })
            .unwrap_or_else(|| "C:".to_string());
        PathBuf::from(format!("{drive}/{}", posix.trim_start_matches('/')))
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// [`abs`] 的字符串形态，供拼进 `jcmd` 语句文本、以及和被测代码的 `path.display()`
/// 对照的断言常量——两侧必须走同一个构造，否则分隔符差异会变成假红。
pub(crate) fn abs_text(posix: &str) -> String {
    abs(posix).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_yields_a_path_the_product_predicate_accepts() {
        // 反证一：本模块存在的理由就是「`abs` 的输出必须过 `is_absolute()`」。
        // 若哪天 `abs` 退化成原样返回 `/tmp/x`，这条先红，不会让 36 例一起红。
        for posix in [
            "/tmp/jpa-heap-dump-test.hprof",
            "/srv/jpa/session",
            "/etc/jpa-min.jfc",
        ] {
            assert!(abs(posix).is_absolute(), "{posix} 未被改写成绝对路径");
        }
    }

    #[test]
    fn the_helper_preserves_the_segment_tree_and_the_leaf_name() {
        // 反证二：归属判定走 `starts_with`，层级与末段名不能在前缀化时被改写。
        let root = abs("/tmp/session");
        let inside = abs("/tmp/session/dump-jdk21.jfr");
        let outside = abs("/tmp/elsewhere/x.jfr");
        assert!(inside.starts_with(&root), "{inside:?} 应落在 {root:?} 内");
        assert!(
            !outside.starts_with(&root),
            "{outside:?} 不该被算作 {root:?} 之内"
        );
        assert_eq!(
            inside
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            Some("dump-jdk21.jfr".to_string())
        );
    }

    #[test]
    fn a_relative_literal_is_left_relative() {
        // 反证四：`abs` 不得替相对路径凭空造出根。用例里 `request("heap.hprof")` 那一族
        // 审的正是「相对落点必须拒」，把它改成绝对等于用构造抹掉被审的硬规则。
        assert!(
            !abs("heap.hprof").is_absolute(),
            "相对形态被 abs 变成了绝对路径：{:?}",
            abs("heap.hprof")
        );
    }

    #[test]
    fn the_windows_form_stays_sendable_through_the_statement_guard() {
        // 反证五：补盘符只解决 `is_absolute()`；`jcmd` 语句侧还有一道拒 `\` 的注入闸门
        // （`command::reject_unsafe_chars`）。两判据必须同时成立，否则 12 例只是从
        // 「落点不合法」换成「参数含不安全字符」。非 Windows 上该形态本就无分隔符差异。
        for posix in ["/tmp/jpa-heap-dump-test.hprof", "/srv/jpa/session"] {
            let text = abs_text(posix);
            assert!(
                !text.contains('\\'),
                "{posix} 被改写成了含反斜杠的形态：{text}"
            );
            assert!(abs(posix).is_absolute());
        }
    }

    #[test]
    fn the_text_form_matches_what_the_code_under_test_renders() {
        // 反证三：断言常量与 `Path::display()` 必须同源，否则只是把差异挪了个位置。
        assert_eq!(
            abs_text("/tmp/session"),
            abs("/tmp/session").display().to_string()
        );
    }
}
