//! 交叉验证第 (4) 层的入库 golden 语料实跑（计划 §2 / `JPA-09-004` §6.4）。
//!
//! 与 `src/golden.rs` 的单元测试不同，这里读的是仓库里真实的
//! `golden/*.expected.yaml` 与 `tests/fixtures/jfr/GD-001-*/raw/recording.jfr`：
//! 期望值是手算誊写的，样本字节是 JDK 产出的，两者没有任何共同代码路径。
//! 因此本测试红了就意味着「格式理解」出了问题，而层 (2)(3)（`jfr` 命令行与
//! `jdk.jfr.consumer`）因为与自研同源不会报——这正是 R-23 验证循环的补丁。

use std::path::{Path, PathBuf};

use poc_03_jfr::golden;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("poc/poc-03-jfr 必须在仓库根下两层")
        .to_path_buf()
}

#[test]
fn golden_dir_is_present_and_parsed() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("golden");
    let names: Vec<String> = std::fs::read_dir(&dir)
        .expect("golden 目录必须入库")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".expected.yaml"))
        .collect();
    assert!(
        names.iter().any(|n| n == "format-semantics.expected.yaml"),
        "缺 format-semantics.expected.yaml：{names:?}"
    );
    assert!(
        names.iter().any(|n| n == "gd-001.expected.yaml"),
        "缺 gd-001.expected.yaml：{names:?}"
    );
}

#[test]
fn golden_cases_all_pass() {
    let root = repo_root();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("golden");
    let reports = golden::load_dir(&dir, &|rel| std::fs::read(root.join(rel)).ok());
    assert_eq!(reports.len(), 2, "两份 golden 文档都应被装载");

    let mut total = 0usize;
    let mut failures = Vec::new();
    for r in &reports {
        total += r.total();
        for f in r.failures() {
            failures.push(format!("{} / {}：{}", r.file, f.name, f.detail));
        }
    }
    // 语料条数下限：varint 11 + header 2 + strings 6 + pool 3 + timestamp 6 + walk 1
    assert!(total >= 29, "golden 用例过少，可能被静默跳过：{total}");
    assert!(
        failures.is_empty(),
        "golden 层 (4) 判红：\n{}",
        failures.join("\n")
    );
}
