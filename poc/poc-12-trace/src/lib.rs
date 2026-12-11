//! POC-12：Trace 关联分析验证（`JPA-09-004 §15`）。
//!
//! 被测面只有「离线 OTLP 接入 + 跨源关联」这一件事，产出是 §15.4 六策略与
//! §15.5 五通过条件的逐条判定表，不是产品代码。判定表标题字符串是
//! `scripts/quality-gate.sh` 的 `25-poc-12` 步要 grep 的东西，改名要同步。

pub mod correlate;
pub mod evidence;
pub mod groundtruth;
pub mod otlp;
pub mod report;
pub mod selftest;

use std::path::{Path, PathBuf};

/// 夹具根目录（相对 crate）。门禁用 `--fixtures` 覆盖，便于换机复跑。
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

pub struct Inputs {
    pub dir: PathBuf,
    pub json: String,
    pub numeric: String,
    pub negative: String,
    pub pb: Vec<u8>,
    pub pb_unknown: Vec<u8>,
    pub groundtruth: String,
    pub dumps: Vec<(String, String)>,
    pub jfr: Vec<(String, String)>,
    pub gclog: String,
    pub meta: String,
}

impl Inputs {
    pub fn load(dir: &Path) -> Result<Inputs, String> {
        let rd =
            |p: PathBuf| std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()));
        let rb = |p: PathBuf| std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()));
        let otlp = dir.join("otlp");
        let jfr = dir.join("jfr");
        let td = dir.join("threaddump");
        let mut dumps = Vec::new();
        for name in [
            "jstack-l-1.txt",
            "jstack-l-2.txt",
            "jcmd-print-1.txt",
            "jcmd-print-2.txt",
        ] {
            let p = td.join(name);
            if p.exists() {
                dumps.push((name.to_string(), rd(p)?));
            }
        }
        let mut jf = Vec::new();
        for name in [
            "jdk.JavaMonitorEnter.txt",
            "jdk.JavaMonitorWait.txt",
            "jdk.ThreadPark.txt",
            "jdk.ThreadUnpark.txt",
            "jdk.ExecutionSample.txt",
            "jdk.GarbageCollection.txt",
        ] {
            let p = jfr.join(name);
            if p.exists() {
                jf.push((name.replace("jdk.", "").replace(".txt", ""), rd(p)?));
            }
        }
        Ok(Inputs {
            dir: dir.to_path_buf(),
            json: rd(otlp.join("otlp-trace.json"))?,
            numeric: rd(otlp.join("otlp-trace-numeric.json"))?,
            negative: rd(otlp.join("otlp-negative.json")).unwrap_or_default(),
            pb: rb(otlp.join("otlp-trace.pb"))?,
            pb_unknown: rb(otlp.join("otlp-trace-unknown.pb")).unwrap_or_default(),
            groundtruth: rd(otlp.join("groundtruth.json"))?,
            dumps,
            jfr: jf,
            gclog: rd(dir.join("gc").join("gc.log")).unwrap_or_default(),
            meta: rd(dir.join("meta.txt")).unwrap_or_default(),
        })
    }
}
