//! unsafe 边界守护（WP-P1-007）。
//!
//! kernel 的 crate 级声明是 `deny(unsafe_code)`，唯一的 `allow` 落点是 `src/procres.rs`
//! 的四个 FFI 调用点（`getrusage` / `statvfs` / `getrlimit` / `sysconf`）。
//! 放宽 forbid → deny 之后，必须有一个可执行的检查防止 unsafe 悄悄扩散——
//! 否则「唯一的 unsafe 边界」这句话就只是注释。

use std::fs;
use std::path::PathBuf;

/// 允许出现 unsafe 的文件（相对 src/）。
const ALLOWED: &[&str] = &["procres.rs"];

/// 认定 unsafe 的关键词：既包括 `unsafe {}` / `unsafe fn`，也包括解除 lint 的属性。
const MARKERS: &[&str] = &[
    "unsafe fn",
    "unsafe impl",
    "unsafe {",
    "unsafe_block",
    "allow(unsafe_code)",
];

fn sources() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("src 目录必须可读") {
            let path = entry.expect("目录项必须可读").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn only_procres_may_contain_unsafe() {
    let src_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders: Vec<String> = Vec::new();
    for file in sources() {
        let relative = file.strip_prefix(&src_root).unwrap().display().to_string();
        if ALLOWED.contains(&relative.as_str()) {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        // 注释与文档行不算 unsafe 落点，但要防止有人用字符串绕过。
        for (line_no, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if MARKERS.iter().any(|marker| line.contains(marker)) {
                offenders.push(format!("{relative}:{}", line_no + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "kernel 出现未登记的 unsafe 落点: {offenders:?}。只有 procres.rs 可以调用 FFI；\n\
         确需新增时，请同时更新本测试的 ALLOWED 与 lib.rs 的 unsafe 边界说明。"
    );
}

#[test]
fn procres_declares_its_allow_locally_and_the_crate_denies_globally() {
    let lib =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs")).unwrap();
    assert!(
        lib.contains("#![deny(unsafe_code)]"),
        "crate 级必须是 deny(unsafe_code)，不能回到 forbid（FFI 无法编译）也不能降为 allow"
    );
    assert!(
        !lib.contains("#![allow(unsafe_code)]"),
        "crate 级不得整体解除 unsafe 检查"
    );
    let procres =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/procres.rs"))
            .unwrap();
    assert!(
        procres.starts_with("//!") || procres.contains("#![allow(unsafe_code)]"),
        "procres 必须显式声明自己的 unsafe 边界"
    );
    assert!(
        procres.contains("#![allow(unsafe_code)]"),
        "procres 的 allow 必须是模块级内属性，便于定位"
    );
}

#[test]
fn every_ffi_call_site_carries_a_safety_comment() {
    let text = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/procres.rs"))
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut sites = 0;
    let mut documented = 0;
    for (index, line) in lines.iter().enumerate() {
        if !line.contains("unsafe {") {
            continue;
        }
        sites += 1;
        let window = lines[index.saturating_sub(3)..index]
            .iter()
            .any(|nearby| nearby.trim_start().starts_with("// SAFETY:"));
        if window {
            documented += 1;
        }
    }
    assert!(sites >= 4, "FFI 调用点数量异常: {sites}");
    assert_eq!(
        documented, sites,
        "每个 unsafe 调用点都必须紧邻 // SAFETY: 说明（{documented}/{sites}）"
    );
}
