//! 期望值装载与逐数字对账（裁定 §2 的第 ① 臂入口）。
//!
//! 两种输入格式都要吃，因为「真值」在仓库里有两处出处，且**必须是同一处**：
//! - `tests/golden/memory/*.yaml` 的 `expected:` 块（`key: value`，两空格缩进）；
//! - `tests/fixtures/hprof/**/raw/census-*-metrics.txt`（`name|value`，census 的原始输出）。
//!
//! 不做通用 YAML 解析：PoC 阶段零新增依赖（`--offline`），而且只需要 `expected:` 这一段。
//! 只解析需要的键、忽略注释行，读不到的键算「该臂未覆盖」而不是 0 —— 把缺失当 0 是
//! P3 D-36 那类误判的源头。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub type Expect = BTreeMap<String, u64>;

/// 读 `name|value` 形式的度量表（census 的 `--metrics` 默认输出）。
pub fn load_metrics(path: &Path) -> Result<Expect, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut m = Expect::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('|') else {
            continue;
        };
        match v.trim().parse::<u64>() {
            Ok(n) => {
                m.insert(k.trim().to_string(), n);
            }
            // NOT_MEASURED 之类的哨兵必须保留可见：跳过它会让「未测」和「测得 0」混淆。
            Err(_) => {
                m.insert(format!("{}__unparsed", k.trim()), u64::MAX);
            }
        }
    }
    Ok(m)
}

/// 读 golden YAML 的 `expected:` 块。遇到第一个非缩进/非该块的键即停。
pub fn load_expected(path: &Path) -> Result<Expect, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut m = Expect::new();
    let mut inside = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if !inside {
            if line == "expected:" || line.starts_with("expected:") {
                inside = true;
            }
            continue;
        }
        if !line.starts_with(' ') && !line.is_empty() {
            break; // 回到顶层键，块结束
        }
        let body = line.trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        // 行内注释（`hprof_degraded: 0   # …`）要先削掉再解析数值。
        let body = body.split('#').next().unwrap_or("").trim();
        if let Some((k, v)) = body.split_once(':') {
            if let Ok(n) = v.trim().parse::<u64>() {
                m.insert(k.trim().to_string(), n);
            }
        }
    }
    if m.is_empty() {
        return Err(format!(
            "{}: 没找到 expected: 块或块内无可解析数值",
            path.display()
        ));
    }
    Ok(m)
}

/// 读 golden YAML 的 `roots_by_type:` 块，并翻成 census 词表的度量名。
/// §7.5 第 3 条（GC Root 分类正确）要逐类对，只比总数会把「分类错但总数碰对」洗过去。
pub fn load_roots_by_type(path: &Path) -> Result<Expect, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut m = Expect::new();
    let mut inside = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if !inside {
            if line.starts_with("roots_by_type:") {
                inside = true;
            }
            continue;
        }
        if !line.starts_with(' ') && !line.is_empty() {
            break;
        }
        let body = line.trim().split('#').next().unwrap_or("").trim();
        if let Some((k, v)) = body.split_once(':') {
            if let Ok(n) = v.trim().parse::<u64>() {
                m.insert(format!("hprof_root_{}_count", k.trim()), n);
            }
        }
    }
    Ok(m)
}

#[derive(Debug, Default)]
pub struct Diff {
    pub checked: usize,
    pub matched: usize,
    pub rows: Vec<(String, u64, u64)>, // key, golden, mine
    pub missing_in_mine: Vec<String>,
}

impl Diff {
    pub fn ok(&self) -> bool {
        self.rows.is_empty() && self.missing_in_mine.is_empty() && self.checked > 0
    }
}

/// 逐数字对账。`golden` 侧的键必须是 `mine` 的子集，否则该臂根本没覆盖到那条真值。
pub fn compare(golden: &Expect, mine: &Expect) -> Diff {
    let mut d = Diff::default();
    for (k, want) in golden {
        match mine.get(k) {
            None => d.missing_in_mine.push(k.clone()),
            Some(got) => {
                d.checked += 1;
                if got == want {
                    d.matched += 1;
                } else {
                    d.rows.push((k.clone(), *want, *got));
                }
            }
        }
    }
    d
}

/// 两个实现臂（Rust / census Python）在同一文件上的交集对账：交集必须逐数字相等。
pub fn compare_arms(a: &Expect, b: &Expect) -> Diff {
    let mut d = Diff::default();
    for (k, av) in a {
        if let Some(bv) = b.get(k) {
            d.checked += 1;
            if av == bv {
                d.matched += 1;
            } else {
                d.rows.push((k.clone(), *av, *bv));
            }
        }
    }
    d
}

/// 列出只在某一侧出现的键——两臂词表不一致时，这比数值差异更早暴露问题。
pub fn key_symmetric_difference(a: &Expect, b: &Expect) -> (Vec<String>, Vec<String>) {
    (
        a.keys().filter(|k| !b.contains_key(*k)).cloned().collect(),
        b.keys().filter(|k| !a.contains_key(*k)).cloned().collect(),
    )
}
