//! `jpa report generate` 的端到端验收（**M5**，痛点 20 的入口侧）。
//!
//! # 为什么库层绿了还要在二进制上再跑
//!
//! `composite.rs` 的 9 个单测喂的是手写正文，`composite_service.rs` 的 7 个单测喂的是
//! 手写 JSON；两者都测不到「真产物能不能被装订」这一件事。现场链路是：
//! `report memory --format json|markdown --out …` → `report thread --format …` →
//! `report diagnosis --format md --out …` → `report generate` 装订。中间任何一环断掉
//! 都不会让库测试变红：`--out` 落盘的不是 UTF-8、`kind` 漂了导致时间轴取不到数、
//! 入口把退出码硬编码 0、help 上没有新旋钮——全是这一层才会暴露的。
//!
//! # 装订层吃什么，这一条要钉住
//!
//! 计划 M5 的关键决策是 **C 方案：读已落盘产物聚合，不重跑分析**。因此本命令
//! **不解析 `.hprof` / `.txt`**：把原始 dump 递进去必须留下一条点名回执（见
//! `a_raw_hprof_…`），而不是静默出一份「五段全空」的成功报告。
//!
//! # 覆盖矩阵
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `markdown_only_products_stitch_one_document_with_one_h1` | 正文原样装订 + 整份只有一个 H1 + 缺席段逐段说话 |
//! | `json_products_add_the_timeline_without_re_running_analysis` | `--format json` 那份真被时间轴取到数（`kind` 与 `header_timestamp_ms` 双通道都通） |
//! | `a_raw_hprof_is_a_receipt_and_not_an_empty_success` | 原始 dump 进门 ⇒ rc=17 + 回执点名文件，不伪装成功 |
//! | `no_input_is_a_usage_error_that_names_the_producing_command` | rc=2 且话术给出上游命令 |
//! | `the_json_outlet_is_a_single_document_with_all_five_presence_keys` | `--json` 下 stdout 是单一文档 + `presence` 五键齐 |
//! | `the_outlet_writes_utf8_without_a_bom` | `--out` 落 UTF-8 无 BOM（痛点 18 的规避面） |
//! | `a_declared_symptom_is_validated_then_echoed_as_declared` | 拼错的症状类 rc=2；认得的标 `DECLARED` 且不混进嗅探 |
//! | `a_lock_product_reaches_the_timeline_and_the_thread_lock_section` | `--lock` 的 `.json` 进时间轴锁块、`.md` 装订进「线程与锁」段 |
//! | `the_subcommand_publishes_its_knobs` | 七个旋钮全在 help 上 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;

/// Stage 0.1 双臂合成件之一（identifier_size=8），169 节点 / 48 不可达（引用强度接线后）。
const HPROF_ID8: &str = "hprof/synthetic/synthetic-h0-id8.hprof";
/// 单份 thread dump 夹具（含多份快照，按 `Full thread dump` 切分）。
const THREAD_DUMP: &str = "threaddump/GD-003-jdk21-darwin-arm64-baseline/raw/thread-dump.txt";

/// 缺席段的固定话术（与 `report/src/composite.rs` 的 `ABSENT_SECTION_LINE` 同字）。
const ABSENT: &str = "> 本节数据未提供，无法给出结论";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

#[derive(Debug)]
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// 装订文档是**顶层展开**的（`#[serde(flatten)]`），不走 `{ok,data}` 信封。
    fn document(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout 必须是单一 JSON 文档: {error}\n{}", self.stdout))
    }
}

fn jpa(dir: &Path, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_jpa"))
        .args(["--data-dir"])
        .arg(dir)
        .args(args)
        .output()
        .expect("jpa 二进制可执行");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn arg(path: &Path) -> String {
    path.display().to_string()
}

/// 上游命令：把某域报告落成一份产物，返回路径。
///
/// 落盘而不走 stdout 是刻意的——`report generate` 的输入口径就是「用户手上留着的
/// 那份文件」，用管道传字符串会测不到 `--out` 这条真实写盘路径。
fn produce(dir: &Path, name: &str, args: &[&str]) -> PathBuf {
    let path = dir.join(name);
    let mut full: Vec<&str> = args.to_vec();
    let out = arg(&path);
    full.extend(["--out", &out]);
    let run = jpa(dir, &full);
    assert!(
        matches!(run.code, 0 | 17),
        "上游 `{}` 应退 0/17，实得 {}：\n{}",
        args.join(" "),
        run.code,
        run.stderr
    );
    assert!(path.exists(), "报告必须落到 --out 指定处：{run:?}");
    path
}

fn memory_product(dir: &Path, name: &str, format: &str) -> PathBuf {
    produce(
        dir,
        name,
        &[
            "report",
            "memory",
            "--file",
            &arg(&fixture(HPROF_ID8)),
            "--top",
            "20",
            "--format",
            format,
        ],
    )
}

fn thread_product(dir: &Path, name: &str, format: &str) -> PathBuf {
    produce(
        dir,
        name,
        &[
            "report",
            "thread",
            "--file",
            &arg(&fixture(THREAD_DUMP)),
            "--format",
            format,
        ],
    )
}

/// 锁域产物：与线程报告吃同一份 thread dump（同一张等待图）。
fn lock_product(dir: &Path, name: &str, format: &str) -> PathBuf {
    produce(
        dir,
        name,
        &[
            "report",
            "lock",
            "--file",
            &arg(&fixture(THREAD_DUMP)),
            "--format",
            format,
        ],
    )
}

/// 根因段的真实产物：`report diagnosis` 复用 `root-cause analyze` 那套旋钮（D-338 之后
/// 两侧共用一份定义），空库上也能渲染出「缺哪些段」的诚实正文。
fn root_cause_product(dir: &Path, name: &str) -> PathBuf {
    produce(
        dir,
        name,
        &[
            "report",
            "diagnosis",
            "--format",
            "md",
            "--session",
            "S-GEN",
            "--target-type",
            "JVM_INSTANCE",
            "--target-id",
            "jvm-1",
            "--scope",
            "jvm-instance",
            "--problem",
            "线程长时间阻塞",
            "--symptom",
            "contention",
            "--from",
            "1000",
            "--to",
            "2000",
            "--quality",
            "observed",
        ],
    )
}

fn generate(
    dir: &Path,
    memory: &[PathBuf],
    thread: &[PathBuf],
    lock: &[PathBuf],
    root: &[PathBuf],
) -> Run {
    // 先收集成 String 再转 &str：`args.push(&arg(path))` 借的是临时量，
    // 一句一个语句，编译期就撑不到调用结束。
    let mut owned: Vec<String> = vec!["report".into(), "generate".into()];
    for (flag, paths) in [
        ("--hprof", memory),
        ("--thread-dump", thread),
        ("--lock", lock),
        ("--root-cause", root),
    ] {
        for path in paths {
            owned.push(flag.into());
            owned.push(arg(path));
        }
    }
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    jpa(dir, &args)
}

#[test]
fn markdown_only_products_stitch_one_document_with_one_h1() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory_md = memory_product(dir.path(), "memory.md", "markdown");
    let thread_md = thread_product(dir.path(), "thread.md", "markdown");

    let run = generate(dir.path(), &[memory_md], &[thread_md], &[], &[]);
    // 只给了两份正文 ⇒ 时间轴/根因/建议三段未产出，这不是成功
    assert_eq!(run.code, 17, "缺段不得伪装成 0：\n{}", run.stdout);
    let text = run.stdout;
    for heading in [
        "# JPA 综合诊断报告",
        "## 采集时间轴",
        "## 线程与锁",
        "## 内存",
        "## 根因",
        "## 建议与待采集清单",
    ] {
        assert!(
            text.contains(heading),
            "六段标题缺一不可：{heading}\n{text}"
        );
    }
    // 缺席段逐段说话：三份未产出 = 三行固定话术
    assert_eq!(
        text.matches(ABSENT).count(),
        3,
        "缺席的三段都要留一行说明，静默抹掉就是本命令存在的理由被推翻：\n{text}"
    );
    // 正文里的域标题被降级，整份文档只剩装订层自己的 H1
    assert!(
        !text.contains("\n# "),
        "除首行外不得再有 H1：\n{}",
        heading_lines(&text)
    );
    // 装订层必须自陈身份：读者不能把它当成第 12 个分析器
    assert!(text.contains("已渲染产物的装订"), "{text}");
    assert!(text.contains("不等于该维度没有问题"), "{text}");
    assert!(
        text.contains("## 内存") && text.contains("## 线程与锁"),
        "两份正文都该进正文段：\n{}",
        heading_lines(&text)
    );
}

/// 只列出标题行，失败时不至于把整份报告糊在断言里。
fn heading_lines(text: &str) -> String {
    text.lines()
        .filter(|line| line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn json_products_add_the_timeline_without_re_running_analysis() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory_json = memory_product(dir.path(), "memory.json", "json");
    let memory_md = memory_product(dir.path(), "memory.md", "markdown");
    let thread_json = thread_product(dir.path(), "thread.json", "json");
    let thread_md = thread_product(dir.path(), "thread.md", "markdown");
    let root_md = root_cause_product(dir.path(), "root.md");

    let run = jpa(
        dir.path(),
        &[
            "report",
            "generate",
            "--json",
            "--hprof",
            &arg(&memory_json),
            "--hprof",
            &arg(&memory_md),
            "--thread-dump",
            &arg(&thread_json),
            "--thread-dump",
            &arg(&thread_md),
            "--root-cause",
            &arg(&root_md),
        ],
    );
    let doc = run.document();
    assert_eq!(doc["kind"], "jpa-composite-report");
    assert_eq!(doc["schema_version"], 1);
    for key in [
        "timeline",
        "thread",
        "memory",
        "root_cause",
        "recommendations",
    ] {
        assert_eq!(
            doc["presence"][key],
            Value::Bool(true),
            "五段全给了输入还缺段，说明上游产物没被认出来：\n{doc}"
        );
    }
    assert!(
        doc["timeline"]["points"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "时间轴必须真取到数（`kind` 认不出时会整段缺席）：\n{}",
        doc["timeline"]
    );
    // 内存 + 线程混排：线程报告不含采集时刻，M3 的档位规则要求退回文件名轴
    assert_eq!(doc["timeline"]["ordering_basis"], "FILE_NAME");
    assert_eq!(
        run.code, 0,
        "五段齐且无异常回执时才是成功，实得 {}：\n{:?}",
        run.code, doc["disclosures"]
    );
    assert!(doc.get("disclosures").is_none(), "成功不该带回执段：{doc}");
    assert_eq!(doc["recommendations"]["symptom_source"], "SNIFFED");
}

/// **g4**：`jpa-lock-report` 从前在综合报告里没有正门——递进去只能被当作
/// 「三域之外」退回执，或者伪造成果挤进 `--thread-dump`。现在 `--lock` 一条线
/// 同时喂到时间轴（锁块）与「线程与锁」段（正文）。
#[test]
fn a_lock_product_reaches_the_timeline_and_the_thread_lock_section() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory_md = memory_product(dir.path(), "memory.md", "markdown");
    let lock_json = lock_product(dir.path(), "lock.json", "json");
    let lock_md = lock_product(dir.path(), "lock.md", "markdown");

    let run = jpa(
        dir.path(),
        &[
            "report",
            "generate",
            "--json",
            "--hprof",
            &arg(&memory_md),
            "--lock",
            &arg(&lock_json),
            "--lock",
            &arg(&lock_md),
        ],
    );
    let doc = run.document();
    // 正门进来的产物不该再被拦在取数范围外
    let flat = serde_json::to_string(&doc).expect("文档可序列化");
    assert!(
        !flat.contains("不在时间轴与嗅探的取数范围"),
        "锁产物被当成了第三域之外的东西：\n{flat}"
    );
    assert_eq!(
        doc["presence"]["timeline"],
        Value::Bool(true),
        "只给锁也能成时间轴：\n{doc}"
    );
    let points = doc["timeline"]["points"].as_array().expect("points 是数组");
    let lock_point = points
        .iter()
        .find(|point| point["domain"] == "LOCK")
        .expect("锁份必须占一个 LOCK 点");
    // 时间轴的锁读数是同名搬运，不是重算
    let source = std::fs::read_to_string(&lock_json).expect("锁产物可读");
    let lock: Value = serde_json::from_str(&source).expect("锁产物是 JSON");
    assert_eq!(lock["kind"], "jpa-lock-report");
    assert_eq!(
        lock_point["lock_count"], lock["graph"]["lock_count"],
        "`lock_count` 与锁报告不同名等值：\n{lock_point}"
    );
    assert_eq!(
        lock_point["contention_records"], lock["contention"]["records"],
        "`contention_records` 与锁报告不同名等值：\n{lock_point}"
    );
    let hotspots = lock["contention"]["hotspots"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        lock_point["hotspot_locks"].as_u64(),
        Some(hotspots.len() as u64),
        "热点锁数是榜上行数：\n{lock_point}"
    );
    // 空档≠ 0：榜上无锁时这一列必须缺席而不是 0
    let expect_max = hotspots
        .iter()
        .filter_map(|row| row["distinct_waiters"].as_u64())
        .max();
    match expect_max {
        Some(max) => assert_eq!(lock_point["max_distinct_waiters"].as_u64(), Some(max)),
        None => assert!(
            lock_point.get("max_distinct_waiters").is_none(),
            "热点榜为空时「最挤一把的等待者」必须是空档：\n{lock_point}"
        ),
    }
    // 综合报告的段名就叫「线程与锁」：锁正文装进去，不新开第 12 段也不丢正文
    assert_eq!(
        doc["presence"]["thread"],
        Value::Bool(true),
        "锁 .md 归同一段"
    );
    let artifacts = doc["thread"]["artifacts"]
        .as_array()
        .expect("artifacts 是数组");
    assert!(
        artifacts
            .iter()
            .any(|item| item.as_str().unwrap_or_default().ends_with("lock.md")),
        "锁正文没被装订进「线程与锁」段：\n{artifacts:?}"
    );
    // 嗅探第一次能从综合报告拿上锁观测（SN-05 不再因缺域而空转）
    assert_eq!(
        doc["recommendations"]["symptom_source"], "SNIFFED",
        "锁域进门后仍应走嗅探：\n{}",
        doc["recommendations"]
    );
}

#[test]
fn a_raw_hprof_is_a_receipt_and_not_an_empty_success() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let dump = fixture(HPROF_ID8);
    let run = generate(dir.path(), &[dump], &[], &[], &[]);
    assert_eq!(
        run.code, 17,
        "原始 dump 进门不能算装订成功：\n{}",
        run.stdout
    );
    let text = run.stdout;
    assert_eq!(
        text.matches(ABSENT).count(),
        5,
        "一份产物都没装订上 ⇒ 五段全须说话：\n{}",
        heading_lines(&text)
    );
    assert!(
        text.contains("## 装订回执") && text.contains("读不出来"),
        "必须点名读不出来的那份文件并说明装订层不会替它补一份：\n{text}"
    );
    // 这一条是 C 方案的反面：不重跑分析 ⇒ 也不许「顺手解一下」
    assert!(
        !text.contains("正在解析") && !text.contains("Parsing"),
        "本命令不得自行触发解析：\n{text}"
    );
}

#[test]
fn no_input_is_a_usage_error_that_names_the_producing_command() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let run = jpa(dir.path(), &["report", "generate"]);
    assert_eq!(
        run.code, 2,
        "空输入是用法错误，不是空报告：\n{}",
        run.stderr
    );
    let combined = format!("{}{}", run.stderr, run.stdout);
    assert!(
        combined.contains("--hprof") && combined.contains("report memory"),
        "话术必须给出上游产出命令，否则用户不知道下一步跑什么：\n{combined}"
    );
}

#[test]
fn the_json_outlet_is_a_single_document_with_all_five_presence_keys() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory_md = memory_product(dir.path(), "memory.md", "markdown");
    let run = jpa(
        dir.path(),
        &["report", "generate", "--json", "--hprof", &arg(&memory_md)],
    );
    let doc = run.document();
    assert_eq!(doc["kind"], "jpa-composite-report");
    let presence = doc["presence"].as_object().expect("presence 是对象");
    assert_eq!(
        presence.keys().collect::<Vec<_>>(),
        vec![
            "memory",
            "recommendations",
            "root_cause",
            "thread",
            "timeline"
        ],
        "五键齐且不多不少（顺序稳定才好被下游钉住）"
    );
    assert_eq!(presence["memory"], Value::Bool(true));
    assert_eq!(presence["thread"], Value::Bool(false));
    // 缺席在 JSON 侧是 null，不是被抹掉的键——两种出口都得能判定「这一段没数据」
    assert!(
        doc["thread"].is_null(),
        "缺席段在 JSON 里也必须在场：\n{doc}"
    );
    assert!(doc["timeline"].is_null());
}

#[test]
fn the_outlet_writes_utf8_without_a_bom() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory_md = memory_product(dir.path(), "memory.md", "markdown");
    let out = dir.path().join("composite.md");
    let run = jpa(
        dir.path(),
        &[
            "report",
            "generate",
            "--hprof",
            &arg(&memory_md),
            "--out",
            &arg(&out),
        ],
    );
    assert!(
        run.stdout.contains("报告已写入"),
        "--out 时 stdout 只给一行回执：\n{}",
        run.stdout
    );
    let bytes = std::fs::read(&out).expect("落盘可读");
    assert!(
        !bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "UTF-8 BOM 会让下游的 grep / pandoc 把首行当成乱码"
    );
    let text = String::from_utf8(bytes).expect("落盘内容必须是 UTF-8");
    assert!(
        text.starts_with("# JPA 综合诊断报告"),
        "中文标题原样落盘（不经控制台码页）：\n{}",
        text.chars().take(60).collect::<String>()
    );
}

#[test]
fn a_declared_symptom_is_validated_then_echoed_as_declared() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let memory_json = memory_product(dir.path(), "memory.json", "json");
    let memory_md = memory_product(dir.path(), "memory.md", "markdown");

    // 拼错的症状类必须挡在入口：装订层一旦把乱标签写成「已申报」，
    // 读者就会把它当成一条真症状结论（本层不猜症状，同 `diagnose --symptom`）。
    let typo_run = jpa(
        dir.path(),
        &[
            "report",
            "generate",
            "--json",
            "--symptom",
            "definitely_not_a_class",
            "--hprof",
            &arg(&memory_json),
        ],
    );
    assert_eq!(
        typo_run.code, 2,
        "非法症状类必须是用法错误：\n{}{}",
        typo_run.stderr, typo_run.stdout
    );
    assert!(
        typo_run.stderr.contains("--symptom"),
        "报错要点名是哪个旋钮：\n{}",
        typo_run.stderr
    );
    assert!(
        typo_run.stderr.contains("MEMORY_RETENTION"),
        "报错要列出可用取值，否则用户只能反复试：\n{}",
        typo_run.stderr
    );

    let declared_run = jpa(
        dir.path(),
        &[
            "report",
            "generate",
            "--json",
            "--symptom",
            "contention",
            "--hprof",
            &arg(&memory_json),
            "--hprof",
            &arg(&memory_md),
        ],
    );
    let doc = declared_run.document();
    assert_eq!(
        doc["recommendations"]["symptom_source"], "DECLARED",
        "申报档不该标成 SNIFFED：\n{doc}"
    );
    // 入口把用户写法换成规范标签（十档的唯一词表在 analysis-root-cause），
    // 大小写混写不会被装订成两种「已申报」。
    assert_eq!(
        doc["recommendations"]["symptom_class"], "CONTENTION",
        "申报值必须被入口归一：\n{doc}"
    );
    assert!(
        !doc["recommendations"]["items"]
            .as_array()
            .expect("items 是数组")
            .iter()
            .any(|item| item["origin"]
                .as_str()
                .unwrap_or_default()
                .starts_with("symptom_sniffer")),
        "申报档不得混进嗅探结论：\n{}",
        doc["recommendations"]["items"]
    );
}

#[test]
fn the_subcommand_publishes_its_knobs() {
    let dir = tempfile::tempdir().expect("临时数据目录可建");
    let help = jpa(dir.path(), &["report", "generate", "--help"]);
    assert_eq!(
        help.code, 0,
        "report generate --help 必须成功：\n{}",
        help.stderr
    );
    for flag in [
        "--hprof",
        "--thread-dump",
        "--lock",
        "--root-cause",
        "--symptom",
        "--format",
        "--out",
    ] {
        assert!(
            help.stdout.contains(flag),
            "report generate 缺 {flag}：\n{}",
            help.stdout
        );
    }
}
