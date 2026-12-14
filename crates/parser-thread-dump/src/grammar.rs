//! §10.3/§10.4 行与块文法：线程头、栈行、监视器行、死锁段、快照切分。

use crate::input::truncate_text;
use crate::timeconv::parse_duration_with_unit;
use crate::*;
use jpa_kernel::Duration;

/// 一条监视器/锁引用行（§10.2 的 Monitor Lock / Locked Monitor / Waiting On）。
///
/// HotSpot 的四种写法共用同一结构，靠 [`MonitorLine::kind`] 区分：
/// `- locked <0x..> (a java.lang.Object)`、`- waiting to lock <0x..> (a X)`、
/// `- waiting on <0x..> (a X)`、`- parking to wait for  <0x..> (a X)`。
/// 注意 `parking to wait for` 后面是**两个空格**（JDK 源码里的既有格式），
/// 按空格切分会得到空串，因此这里按关键字前缀匹配。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorLine<'a> {
    /// 语义分类
    pub kind: MonitorKind,
    /// 对象地址原文（不含尖括号）
    pub address: &'a str,
    /// 对象类型原文（`(a java.lang.Object)` 里的部分，可能缺失）
    pub class: Option<&'a str>,
    /// JVM 在同一行里声明的持有者（`… held by thread 37`）；没写就是 `None`
    pub holder: Option<LockHolder>,
    /// 该行原文（截断保存，供溯源复核）
    pub raw: &'a str,
    /// 该锁行在文本内的行号（0 起，与 [`TextLine::lineno`] 同口径）。
    ///
    /// 死锁验收要「逐跳 `thread→lock→owner` **行号**证据」（P6 计划 §Stage 4 /
    /// WP-P3-011），而 `ThreadBlock::lineno` 只是线程头行：拿它当锁行号会让每条
    /// 证据都指向头行，报告里写「第 142 行」而原文第 142 行是别的话。因此行号
    /// 必须逐锁行记录，由 [`ThreadBlock::extract`] 在拿到 `TextLine` 时填入。
    pub lineno: u64,
}

/// JVM 写出的锁持有者线索（死锁段的 `which is held by …` 与行内 `held by thread N`）。
///
/// 本结构只**转述** JVM 自己说出的持有者：解析器不从「谁曾持锁」推断「谁现在持锁」，
/// 也不给等待时长——那需要跨快照对齐，是分析层的职责（JPA-07-004 §10.6、
/// JPA-02-006 §10.6「不能仅凭单份快照自动断言」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolder {
    /// 持有者线程名（`which is held by "worker-1"`）
    pub name: Option<String>,
    /// 持有者线程号（`held by thread 37`，部分 JVM 实现的写法）
    pub thread_id: Option<u64>,
    /// 声明原文（截断，供溯源）
    pub raw: String,
}

impl LockHolder {
    /// 两种形态共用的关键字。
    const MARKER: &'static str = "held by";

    /// 从一句话里取出持有者声明；没出现 `held by`、或 JVM 明说 unknown 时返回 `None`。
    ///
    /// `which is held by <unknown>` 是 HotSpot 在拿不到 owner 时的**真实输出**，此时
    /// 不能把 `<unknown>` 当线程名落库——那会让下游把一个字面量当成身份去建等待图。
    pub fn parse(text: &str) -> Option<Self> {
        let index = text.find(Self::MARKER)?;
        let tail = text[index + Self::MARKER.len()..].trim_start();
        let name = tail
            .strip_prefix('"')
            .and_then(|rest| rest.split('"').next())
            .filter(|value| !value.is_empty() && !is_placeholder_owner(value))
            .map(str::to_string);
        let thread_id = tail
            .find("thread")
            .map(|at| &tail[at + "thread".len()..])
            .and_then(|rest| {
                let digits: String = rest
                    .trim_start()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                digits.parse().ok()
            });
        if name.is_none() && thread_id.is_none() {
            return None;
        }
        Some(Self {
            name,
            thread_id,
            raw: truncate_text(text.trim(), 256),
        })
    }

    /// 归一化标签：名称与线程号谁在就写谁，两个都在就并列（不选一个冒充全部）。
    #[must_use]
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(name) = &self.name {
            parts.push(format!("name={name}"));
        }
        if let Some(id) = self.thread_id {
            parts.push(format!("thread={id}"));
        }
        parts.join(",")
    }
}

/// JVM 用来表达「查不到持有者」的占位词。
fn is_placeholder_owner(value: &str) -> bool {
    matches!(
        value.trim().trim_matches('<').trim_matches('>'),
        "unknown" | "?" | "-"
    )
}

/// 锁引用行的四种语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorKind {
    /// `- locked`：当前线程持有该监视器（§10.6 Lock Ownership）
    Held,
    /// `- waiting to lock`：当前线程等待获取该监视器（§10.6 Lock Wait）
    WaitingToLock,
    /// `- waiting on`：在已持有的监视器上等待条件（Object.wait）
    WaitingOn,
    /// `- parking to wait for`：AQS/`LockSupport` 等待，非监视器
    Parking,
}

impl MonitorKind {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MonitorKind::Held => "HELD",
            MonitorKind::WaitingToLock => "WAITING_TO_LOCK",
            MonitorKind::WaitingOn => "WAITING_ON",
            MonitorKind::Parking => "PARKING",
        }
    }
}

impl<'a> MonitorLine<'a> {
    /// 锁行前缀表（顺序即匹配优先级）。
    ///
    /// 用数据表而不是四级 `if let` 链：`parking to wait for` 后**没有**空格（JDK
    /// 源码里是两个空格，统一交给 `trim_start`），写成链式容易把这段写成永不命中
    /// 的前缀。
    fn classify(body: &str) -> Option<(MonitorKind, &str)> {
        const PREFIXES: [(&str, MonitorKind); 4] = [
            ("locked ", MonitorKind::Held),
            ("waiting to lock ", MonitorKind::WaitingToLock),
            ("waiting on ", MonitorKind::WaitingOn),
            ("parking to wait for", MonitorKind::Parking),
        ];
        PREFIXES
            .iter()
            .find_map(|(prefix, kind)| body.strip_prefix(*prefix).map(|rest| (*kind, rest)))
            .map(|(kind, rest)| (kind, rest.trim_start()))
    }

    /// 解析一条锁引用行。
    ///
    /// 只接受 `- <关键词> <0x..>` 的明确语法；不匹配则返回 `None`，
    /// 由调用方决定是原文保留（`other_lines`）还是丢弃——绝不猜测。
    pub fn parse(raw: &'a str, lineno: u64) -> Option<Self> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix("- ")?.trim_start();
        let (kind, rest) = Self::classify(body)?;
        let address = extract_angle_address(rest)?;
        Some(Self {
            kind,
            address,
            class: lock_class_of(rest),
            holder: LockHolder::parse(rest),
            raw: trimmed,
            lineno,
        })
    }

    /// 解析 `Locked ownable synchronizers` 段的裸条目 `- <0x..> (a X)`。
    ///
    /// 该段没有关键词，但语义固定是**持有**（AQS 可持有锁，非监视器）。GD-S07 的 AQS
    /// 死锁环只能从这里拿到逐线程持锁清单（不带 `-l` 的 `jcmd Thread.print` / `jstack`
    /// 完全不输出该段，实测同进程 0 处 vs `-l` 13 处），所以
    /// 必须解析出地址与类型，而不是整条存成一句话让下游没法联表。
    pub fn parse_ownable(raw: &'a str, lineno: u64) -> Option<Self> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix("- ")?.trim_start();
        if body.eq_ignore_ascii_case("none") {
            return None;
        }
        let address = extract_angle_address(body)?;
        Some(Self {
            kind: MonitorKind::Held,
            address,
            class: lock_class_of(body),
            holder: None,
            raw: trimmed,
            lineno,
        })
    }

    /// 是否为「等待」语义（进入 §10.6 Lock Wait）。
    pub const fn is_wait(&self) -> bool {
        matches!(
            self.kind,
            MonitorKind::WaitingToLock | MonitorKind::WaitingOn | MonitorKind::Parking
        )
    }
}

/// 取出锁行里的对象类型：`(a java.lang.Object)` 与死锁段的 `, a java.lang.Object)` 两种收尾。
fn lock_class_of(text: &str) -> Option<&str> {
    let tail = text
        .find("(a ")
        .map(|open| &text[open + 3..])
        .or_else(|| text.find(", a ").map(|comma| &text[comma + 4..]))?;
    let end = tail.find(')').unwrap_or(tail.len());
    let value = tail[..end].trim().trim_end_matches(',');
    (!value.is_empty()).then_some(value)
}

/// 取出 `<0x…>` 里的地址正文。
///
/// `0x` 前缀本身不属十六进制字符，必须**先剥前缀再校验**：直接对整串要求
/// `is_ascii_hexdigit()` 会让 `- locked <0x000000034da1d738>` 这类行整体解析
/// 失败，退化成未归类行（真样本里 5 处 `- locked` 全部丢净）。
fn extract_angle_address(text: &str) -> Option<&str> {
    let start = text.find('<')?;
    let end = text[start..].find('>')? + start;
    let address = &text[start + 1..end];
    let body = address
        .strip_prefix("0x")
        .or_else(|| address.strip_prefix("0X"))
        .unwrap_or(address);
    (!body.is_empty()
        && body
            .chars()
            .all(|char| char.is_ascii_hexdigit() || char == '.'))
    .then_some(address)
}

/// 线程头行（`"name" #36 [41731] daemon prio=5 …`）的语法拆解结果。
///
/// 逐字段显式建模而不是「存整行原文」，是因为 §10.2 把 Thread Name / Thread ID /
/// Native Thread ID / Priority / Daemon 列为**独立解析项**；但 `unknown_attributes`
/// 仍然保留没见过的 `key=value`，以满足 §6.2「未知字段不得静默丢弃」并为
/// JDK 25 的潜在新增属性留出口。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadHeader {
    /// 线程名（§10.2 Thread Name；**不得单独作身份**，§10.4）
    pub name: String,
    /// Java 线程 ID（`#36`；原生线程没有此字段）
    pub java_thread_id: Option<u64>,
    /// 方括号内的十进制 ID（`[41731]`，JDK 18+ 的 `tid` 别名位置）
    pub bracket_id: Option<u64>,
    /// Java Thread 对象地址（`tid=0x0000000787293800`）
    pub thread_address: Option<String>,
    /// 本地线程 ID（`nid=41731`；**保留原文**，见模块头事实 1）
    pub native_thread_id: Option<String>,
    /// 是否守护线程（§10.2 Daemon；`None` = 该行未写 `daemon`，不同于 `false`）
    pub daemon: Option<bool>,
    /// Java 优先级（§10.2 Priority）
    pub priority: Option<u32>,
    /// OS 优先级（`os_prio=31`）
    pub os_priority: Option<i32>,
    /// 累计 CPU 时间（纳秒；**状态量**，不是事件时间）
    pub cpu_ns: Option<i64>,
    /// 已运行时长（纳秒；**状态量**，不得当作 dump 内的事件时刻）
    pub elapsed_ns: Option<i64>,
    /// 线程描述位原文（`waiting for monitor entry` / `runnable` / `in Object.wait()`）
    pub description: Option<String>,
    /// 栈顶地址（行尾 `[0x000000016d752000]`）
    pub stack_address: Option<String>,
    /// 未识别的 `key=value` 属性（§6.2 保留 + §15.3 `UNKNOWN_SEMANTIC_FIELD`）
    pub unknown_attributes: Vec<(String, String)>,
}

/// 头部里已知的 `key=value` 键名（明确枚举，不用通配）。
const KNOWN_HEADER_KEYS: [&str; 6] = ["tid", "nid", "prio", "os_prio", "cpu", "elapsed"];

impl ThreadHeader {
    /// 解析线程头行。
    ///
    /// 语法位置明确：以 `"` 开始、第二个 `"` 结束线程名，其余按空格切 token，
    /// 每个 token 用**确定的形状规则**归类。无法归类的裸词进 `description`，
    /// 无法归类的 `key=value` 进 `unknown_attributes`——两条路都不丢信息。
    pub fn parse(line: &str) -> Option<Self> {
        let mut out = Self::default();
        if !line.starts_with('"') {
            return None;
        }
        let name_end = line[1..].find('"')?;
        out.name = line[1..name_end + 1].to_string();
        let rest = line[name_end + 2..].trim();
        let mut description: Vec<String> = Vec::new();

        let mut index = 0usize;
        let bytes = rest.as_bytes();
        while index < bytes.len() {
            // 跳过分隔空白
            while index < bytes.len() && bytes[index] == b' ' {
                index += 1;
            }
            if index >= bytes.len() {
                break;
            }
            // 中括号 token：纯数字 → bracket_id；0x 开头 → stack_address；其余当描述
            //
            // 只有**真的找到 `]`** 才当中括号 token。旧写法在找不到时把行尾当右括号
            // （`close = bytes.len() - 1`），两个后果：① `[` 正好是最后一个字节时
            // `index + 1 > close`，切片 panic（P3 fuzz 现场 grammar.rs:298
            // “byte range starts at 239 but ends at 238”）；② 就算不崩，那个假边界也会
            // 把 `index` 直接推到行尾，截断的括号内容既不记为 token 也不进 description，
            // 违反本函数“两条路都不丢信息”的约定。没闭合就当普通 token 往下走。
            if bytes[index] == b'[' {
                if let Some(offset) = rest[index + 1..].find(']') {
                    let close = index + 1 + offset;
                    let inner = rest[index + 1..close].trim();
                    if inner
                        .split('.')
                        .all(|part| !part.is_empty() && part.chars().all(char::is_alphanumeric))
                        && inner.chars().any(|char| char.is_ascii_digit())
                    {
                        if inner.starts_with("0x") || inner.starts_with("0X") {
                            out.stack_address = Some(inner.to_string());
                        } else if let Ok(value) = inner.parse::<u64>() {
                            if out.bracket_id.is_none() {
                                out.bracket_id = Some(value);
                            }
                        }
                    }
                    index = close + 1;
                    continue;
                }
            }
            let start = index;
            while index < bytes.len() && bytes[index] != b' ' {
                index += 1;
            }
            // 括号段可能跨空格（`in Object.wait()`、`blocked (on object monitor)`）：
            // 遇到未闭合的 `(` 就一路吃到匹配的 `)`，否则会把它拆成两个描述词。
            if rest[start..].contains('(') && !rest[start..].contains(')') {
                if let Some(close) = rest[index..].find(')') {
                    index += close + 1;
                }
            }
            let token = rest[start..index.min(bytes.len())].trim();
            if token.is_empty() {
                continue;
            }
            match token.split_once('=') {
                Some((key, value)) if KNOWN_HEADER_KEYS.contains(&key) => {
                    Self::assign(&mut out, key, value)
                }
                Some((key, value)) => out
                    .unknown_attributes
                    .push((key.to_string(), value.to_string())),
                None => match token {
                    "daemon" => out.daemon = Some(true),
                    value if value.starts_with('#') => {
                        out.java_thread_id = value[1..].parse().ok();
                    }
                    other => description.push(other.to_string()),
                },
            }
        }
        // 没写 `daemon` 是「未标注」，与「显式非守护」不同：这里保持 None。
        out.description = (!description.is_empty()).then(|| description.join(" "));
        Some(out)
    }

    /// 把已知的 `key=value` 写入对应字段。
    pub(crate) fn assign(out: &mut Self, key: &str, value: &str) {
        match key {
            "tid" => out.thread_address = Some(value.to_string()),
            "nid" => out.native_thread_id = Some(value.to_string()),
            "prio" => out.priority = value.parse().ok(),
            "os_prio" => out.os_priority = value.parse().ok(),
            "cpu" => out.cpu_ns = parse_duration_with_unit(value),
            "elapsed" => out.elapsed_ns = parse_duration_with_unit(value),
            _ => {}
        }
    }

    /// 判定线程种类（§10.5 Virtual / Carrier / Platform 三分）。
    ///
    /// 顺序不可调换，且每一步都只认**明确证据**：
    ///
    /// 1. `virtual#N` 命名 → 虚拟线程（JDK 21+ 未挂载虚拟线程的打印形式）；
    /// 2. 名为 `CarrierThread`，或块内出现 `a java.lang.VirtualThread` 挂载证据
    ///    → 载体线程；**载体线程状态不得解释为所挂载虚拟线程的状态**（§10.5 末句），
    ///    该约束由 [`crate::ir::ThreadKind::Carrier`] +
    ///    [`td_issue::VIRTUAL_MOUNT_UNKNOWN`] 共同表达；
    /// 3. 有 `tid=0x..`（JavaThread 对象地址）→ 平台线程，含 `VM Thread`、
    ///    `VirtualThread-unparker` 这类 JDK 内部平台线程；
    /// 4. 其余 → [`ThreadKind::Unmarked`]，不猜。
    pub fn classify(&self, block_body_has_virtual_mount: bool) -> ThreadKind {
        let lower = self.name.to_ascii_lowercase();
        if lower.starts_with("virtual#") || lower == "virtual thread" {
            return ThreadKind::Virtual;
        }
        if self.name == "CarrierThread" || block_body_has_virtual_mount {
            return ThreadKind::Carrier;
        }
        if self.thread_address.is_some() {
            return ThreadKind::Platform;
        }
        ThreadKind::Unmarked
    }

    /// 状态量 `cpu=` / `elapsed=` 转成 kernel [`Duration`]。
    pub const fn cpu_duration(&self) -> Option<Duration> {
        match self.cpu_ns {
            Some(value) if value >= 0 => Some(Duration::from_nanos(value)),
            _ => None,
        }
    }

    /// `elapsed=` 的时长视图。
    pub const fn elapsed_duration(&self) -> Option<Duration> {
        match self.elapsed_ns {
            Some(value) if value >= 0 => Some(Duration::from_nanos(value)),
            _ => None,
        }
    }
}

/// 栈帧的定位形态（计划 §9 WP-P3-009 的「JNI/native 帧」识别依据）。
///
/// HotSpot 不说「这是 JNI 帧」，它只在括号里给方法实现位置：`Native Method` 是
/// Java 侧声明为 native、执行已进入 C/C++ 的帧（JNI 边界），`JVM Native Method` 是
/// 帧在 JVM 内部实现；`(Compiled Code)` / `(Interpreted Frame)` 是老版本 HotSpot
/// 给 JIT/解释帧的措辞。**不存在对应措辞时必须落 `Other` 而不是猜成 Java 帧**，
/// 否则 `analysis` 层会把一个不知道是什么的帧计入业务帧。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// 有源文件或行号可定位的 Java 帧
    Java,
    /// `(Native Method)`：已进入 JNI / 本机实现的帧
    Native,
    /// `(JVM Native Method)`：帧在 JVM 内部实现
    JvmNative,
    /// `(Compiled Code)` / `(Compiled Method)`
    Compiled,
    /// `(Interpreted Frame)` / `(Interpreted Method)`
    Interpreted,
    /// `(Unknown Source)` / `(Unknown Code)`：是 Java 帧但无源可定
    UnknownSource,
    /// 括号里的措辞不在已知集内——保留原文，不强行归类
    Other,
}

impl FrameKind {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            FrameKind::Java => "JAVA",
            FrameKind::Native => "NATIVE",
            FrameKind::JvmNative => "JVM_NATIVE",
            FrameKind::Compiled => "COMPILED",
            FrameKind::Interpreted => "INTERPRETED",
            FrameKind::UnknownSource => "UNKNOWN_SOURCE",
            FrameKind::Other => "OTHER",
        }
    }

    /// 是否属于「执行体不在 Java 字节码里」的帧（native/JVM 内部）。
    ///
    /// 供 §6.5 Native Method 相关 Pinning 做证据用：本层只回答「帧在不在 Java
    /// 代码里」，不回答「虚拟线程是否被 pin」。
    pub const fn is_native_backed(self) -> bool {
        matches!(self, FrameKind::Native | FrameKind::JvmNative)
    }

    /// 括号措辞 → 档位。只认完整短语，不用 `contains("native")` 这种宽匹配。
    fn from_location(location: &str) -> Option<Self> {
        let token = location.trim();
        Some(match token {
            "Native Method" => FrameKind::Native,
            "JVM Native Method" => FrameKind::JvmNative,
            "Compiled Code" | "Compiled Method" => FrameKind::Compiled,
            "Interpreted Frame" | "Interpreted Method" => FrameKind::Interpreted,
            "Unknown Source" | "Unknown Code" | "no source file available" => {
                FrameKind::UnknownSource
            }
            _ => return None,
        })
    }
}

/// 一个结构化后的栈帧（`at com.foo.Bar.baz(Bar.java:12)`）。
///
/// 拆成 `class.method` + 定位三段（模块@版本 / 源文件 / 行号）而不是只存整行，是因为
/// §10.2 把 Stack Trace 列为独立解析项，而 GD-S07 的验收要求「死锁环线程的栈里
/// 必须看得到业务帧」——没有结构化的类名就只能靠字符串包含，那个口径经不起
/// 模块名里恰好含 `MvpWorkload` 的反例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame<'a> {
    /// 方法全名（括号前的部分，含包名/内类 `$`）
    pub method: &'a str,
    /// 括号内定位原文（`java.base@21.0.13.1/LockSupport.java:221`）
    pub location: &'a str,
    /// JPMS 模块名（无模块信息时为 `None`）
    pub module: Option<&'a str>,
    /// 模块版本（`java.base@21.0.13.1` 的 `21.0.13.1`）
    pub module_version: Option<&'a str>,
    /// 源文件名（`LockSupport.java`）
    pub source_file: Option<&'a str>,
    /// 行号
    pub line: Option<u32>,
    /// 定位形态
    pub kind: FrameKind,
    /// 帧行原文（已 trim）
    pub raw: &'a str,
}

impl<'a> StackFrame<'a> {
    /// 解析一条 `at ` 帧行。
    ///
    /// 对已确认为帧的行**不会失败**：拆不出结构时给 `kind = Other` + 原文，而不是
    /// 把帧丢弃（§13.3 不得静默丢弃）。
    pub fn parse(raw: &'a str) -> Option<Self> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix("at ")?;
        let open = body.find('(');
        let (method, location) = match open {
            Some(index) => {
                let tail = &body[index + 1..];
                (
                    body[..index].trim(),
                    tail.strip_suffix(')').unwrap_or(tail).trim(),
                )
            }
            None => (body.trim(), ""),
        };
        let mut out = Self {
            method,
            location,
            module: None,
            module_version: None,
            source_file: None,
            line: None,
            kind: FrameKind::Other,
            raw: trimmed,
        };
        // 模块前缀只在有 `/` 时存在（JDK 9+ 带模块，JDK 8 没有）
        let file = match location.rsplit_once('/') {
            Some((head, file)) => {
                let (module, version) = match head.split_once('@') {
                    Some((module, version)) => (Some(module), Some(version)),
                    None => (Some(head), None),
                };
                out.module = module;
                out.module_version = version;
                file
            }
            None => location,
        };
        if let Some(kind) = FrameKind::from_location(file) {
            out.kind = kind;
            return Some(out);
        }
        // 形如 `Foo.java:123`：剥源文件与行号；剥不出行号也算 Java 帧（有源文件名）
        if let Some(position) = file.find(".java") {
            out.source_file = Some(&file[..position + ".java".len()]);
            let rest = &file[position + ".java".len()..];
            out.line = rest
                .strip_prefix(':')
                .and_then(|digits| digits.parse().ok());
            out.kind = FrameKind::Java;
            return Some(out);
        }
        // 括号里既不是已知措辞也不是源文件：保持默认 `Other`（不猜成 Java 帧），
        // 但 `location` 原文已留着供溯源。
        Some(out)
    }

    /// 所属类名（去掉最后一段方法名）。
    #[must_use]
    pub fn class(&self) -> &'a str {
        match self.method.rfind('.') {
            Some(index) => &self.method[..index],
            None => self.method,
        }
    }
}

/// 一行原始文本及其字节定位（§13.2 溯源的最小载体）。
///
/// 生命周期绑定整份文本：`parse` 先把字节做一次 lossy 转换得到 `String`，再按
/// `\n` 切出借用。Thread Dump 实际上是 ASCII，此时**文本内偏移 == 文件字节偏移**；
/// 含非 UTF-8 字节时两者会有偏差，`parse` 检测到就报 `INVALID_ENCODING` 说明偏移
/// 口径，而不是悄悄给出对不上号的字节区间（§13.2 定位必须可复核）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextLine<'a> {
    /// 行内容（已去行尾 `\r`）
    pub text: &'a str,
    /// 行首偏移
    pub byte_start: u64,
    /// 行末偏移（含行尾换行符）
    pub byte_end: u64,
    /// 行号（从 0 起）
    pub lineno: u64,
}

/// 按 `\n` 切行并给出偏移。
///
/// 与 `gc_log::tokenize` 同口径：换行符归入本行的 `byte_end`，`\r` 从行文本里
/// 剥掉但仍算行内字节，这样多份快照拼接时行区间首尾相接、不留空洞也不重叠。
pub fn split_lines(text: &str) -> Vec<TextLine<'_>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for (lineno, raw) in text.split('\n').enumerate() {
        let body = raw.strip_suffix('\r').unwrap_or(raw);
        out.push(TextLine {
            text: body,
            byte_start: offset as u64,
            byte_end: (offset + raw.len() + 1).min(text.len()) as u64,
            lineno: lineno as u64,
        });
        offset += raw.len() + 1;
    }
    out
}

/// 一个线程块（线程头 + 状态行 + 帧 + 锁行 + synchronizers 段）。
///
/// §10.2 列出的十四项里，除 Thread Name/ID/Native ID/State/Priority/Daemon 在头部外，
/// 其余全部落在本结构；`thread_group` 在 HotSpot 默认输出里**不存在**，字段保留但为
/// `None`，并在快照级问题上说明——这比假装解析到要诚实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadBlock<'a> {
    /// 线程头解析结果
    pub header: ThreadHeader,
    /// Java 状态（§10.3；`None` = 无 `java.lang.Thread.State:` 行）
    pub java_state: Option<ThreadState>,
    /// 状态行括号内的等待原因原文
    pub state_note: Option<String>,
    /// 状态行原文（用于报 `UNKNOWN_SEMANTIC_FIELD`）
    pub state_line: Option<&'a str>,
    /// 栈帧（自上而下，顺序即调用序，§10.2 Stack Trace）
    pub frames: Vec<StackFrame<'a>>,
    /// 持有的监视器（§10.2 Locked Monitor）
    pub locked_monitors: Vec<MonitorLine<'a>>,
    /// 等待获取的监视器（§10.2 Monitor Lock）
    pub waiting_to_lock: Vec<MonitorLine<'a>>,
    /// `Object.wait` 所在监视器（§10.2 Waiting On）
    pub waiting_on: Vec<MonitorLine<'a>>,
    /// AQS park 等待对象
    pub parking_on: Vec<MonitorLine<'a>>,
    /// `Locked ownable synchronizers` 段条目（§10.2 Ownable Synchronizer）
    pub ownable_synchronizers: Vec<MonitorLine<'a>>,
    /// 线程组（§10.2 Thread Group；HotSpot 默认输出无此项）
    pub thread_group: Option<String>,
    /// JVM 明确写了 `No stack trace`
    pub no_stack_trace: bool,
    /// 未能归类的行（含字节定位，§13.3 不静默丢弃）
    pub other_lines: Vec<TextLine<'a>>,
    /// 块起始字节（= 线程头行起始）
    pub byte_start: u64,
    /// 块结束字节（不含尾随空行的换行符之后）
    pub byte_end: u64,
    /// 线程头行号
    pub lineno: u64,
}

/// 未挂载虚拟线程的栈提示行（部分 JDK 版本输出）。
const NO_STACK_TRACE_MARKER: &str = "No stack trace";

/// `Locked ownable synchronizers:` 段标记。
const OWNABLE_SECTION: &str = "Locked ownable synchronizers:";

impl<'a> ThreadBlock<'a> {
    /// 从属于本块的连续行切出各语义位。
    ///
    /// 帧行与锁行都以缩进开始，靠**前缀词**区分（`at ` / `- locked` / `- waiting …`），
    /// 而不是靠缩进深度：`- locked` 夹在 `at` 帧之间（真样本
    /// `FixedWorkload.holdLock` 之后紧跟 `- locked <0x..>`），按段落假设会漏掉。
    pub fn extract(
        header_line: &TextLine<'a>,
        header: ThreadHeader,
        body: &[TextLine<'a>],
    ) -> Self {
        let mut out = Self {
            header,
            java_state: None,
            state_note: None,
            state_line: None,
            frames: Vec::new(),
            locked_monitors: Vec::new(),
            waiting_to_lock: Vec::new(),
            waiting_on: Vec::new(),
            parking_on: Vec::new(),
            ownable_synchronizers: Vec::new(),
            thread_group: None,
            no_stack_trace: false,
            other_lines: Vec::new(),
            byte_start: header_line.byte_start,
            byte_end: header_line.byte_end,
            lineno: header_line.lineno,
        };
        let mut in_ownable_section = false;
        for line in body {
            out.byte_end = line.byte_end;
            let trimmed = line.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((state, note)) = ThreadState::from_state_line(trimmed) {
                out.java_state = Some(state);
                out.state_note = note;
                out.state_line = Some(line.text);
                continue;
            }
            if trimmed.starts_with("java.lang.Thread.State:") {
                // 有状态行但档位词不在 §10.3 七档内：记 UNKNOWN 语义位并保留原文
                out.java_state = Some(ThreadState::Unknown);
                out.state_line = Some(line.text);
                out.other_lines.push(*line);
                continue;
            }
            if trimmed.starts_with(OWNABLE_SECTION) {
                in_ownable_section = true;
                continue;
            }
            if trimmed.starts_with(NO_STACK_TRACE_MARKER) {
                out.no_stack_trace = true;
                continue;
            }
            if let Some(group) = thread_group_of(trimmed) {
                out.thread_group = Some(group.to_string());
                in_ownable_section = false;
                continue;
            }
            if let Some(monitor) = MonitorLine::parse(line.text, line.lineno) {
                in_ownable_section = false;
                match monitor.kind {
                    MonitorKind::Held => out.locked_monitors.push(monitor),
                    MonitorKind::WaitingToLock => out.waiting_to_lock.push(monitor),
                    MonitorKind::WaitingOn => out.waiting_on.push(monitor),
                    MonitorKind::Parking => out.parking_on.push(monitor),
                }
                continue;
            }
            if trimmed.starts_with("at ") {
                // 帧行按结构拆（native / JVM 内部 / Java 帧的区分是锁分析要用的证据），
                // 拆不出形状时 `StackFrame::parse` 仍返回 `Other` 变体，不会丢行
                if let Some(frame) = StackFrame::parse(trimmed) {
                    out.frames.push(frame);
                } else {
                    out.other_lines.push(*line);
                }
                continue;
            }
            // ownable 段里的裸条目形如 `- <0x..> (a java.util.concurrent…)`，
            // 上面 MonitorLine::parse 已认出的（`- locked …`）不会走到这里。
            if in_ownable_section {
                if let Some(monitor) = MonitorLine::parse_ownable(trimmed, line.lineno) {
                    out.ownable_synchronizers.push(monitor);
                    continue;
                }
                if trimmed
                    .strip_prefix("- ")
                    .is_some_and(|entry| entry.trim().eq_ignore_ascii_case("none"))
                {
                    continue;
                }
            }
            out.other_lines.push(*line);
        }
        out
    }

    /// 块内是否存在虚拟线程挂载证据（§10.5 判定 Carrier 的依据之一）。
    pub fn has_virtual_mount_evidence(&self) -> bool {
        let in_monitors = self
            .waiting_on
            .iter()
            .chain(self.parking_on.iter())
            .chain(self.waiting_to_lock.iter())
            .any(|line| {
                line.class
                    .is_some_and(|class| class.contains("VirtualThread"))
            });
        in_monitors
            || self
                .other_lines
                .iter()
                .any(|line| line.text.contains("java.lang.VirtualThread"))
    }

    /// 本块出现过的全部锁引用（按语义顺序，用于生成 §10.6 的锁记录）。
    pub fn monitors(&self) -> Vec<&MonitorLine<'a>> {
        let mut out = Vec::new();
        out.extend(self.locked_monitors.iter());
        out.extend(self.waiting_to_lock.iter());
        out.extend(self.waiting_on.iter());
        out.extend(self.parking_on.iter());
        out.extend(self.ownable_synchronizers.iter());
        out
    }

    /// 指定形态的帧数（GD-S06/S07 的「native 帧」计数口径单一来源）。
    #[must_use]
    pub fn count_frames(&self, kind: FrameKind) -> usize {
        self.frames
            .iter()
            .filter(|frame| frame.kind == kind)
            .count()
    }

    /// 是否存在 native / JVM 内部帧（§6.5 Pinning 的证据位，不是结论）。
    #[must_use]
    pub fn has_native_frame(&self) -> bool {
        self.frames
            .iter()
            .any(|frame| frame.kind.is_native_backed())
    }
}

/// 识别线程组行（部分 JVM 实现输出 `"name" … / Thread Group: main`）。
fn thread_group_of(trimmed: &str) -> Option<&str> {
    let marker = "Thread Group:";
    trimmed
        .find(marker)
        .map(|index| trimmed[index + marker.len()..].trim())
}

/// JVM 明确报告的死锁段（§10.2 Deadlock Section）。
///
/// **只有** HotSpot 自己写出 `Found one Java-level deadlock:` / `Found N deadlock.`
/// 时才构造本结构。解析器绝不自行做「等待图成环」推断：§10.6 明确
/// 「不能仅凭单份快照自动断言系统存在长期死锁」——单份快照里 A 等 B、B 等 A
/// 也可能在下一瞬间自行解开，那只是瞬时竞争而不是死锁。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeadlockSection {
    /// JVM 是否明确声明存在 Java 级死锁
    pub reported: bool,
    /// 段落内出现的线程名（按声明顺序）
    pub participants: Vec<String>,
    /// 「谁在等哪个对象」的结构化条目（含 JVM 声明的持有者）
    pub waits: Vec<DeadlockWait>,
    /// `Found N deadlock.` 自述数量
    pub declared_count: Option<u64>,
    /// 段落原文摘要（截断）
    pub excerpt: String,
    /// 段落起始字节
    pub byte_start: u64,
    /// 段落结束字节
    pub byte_end: u64,
}

/// JVM 死锁声明的两种标题（JDK 8~21 实测措辞）。
const DEADLOCK_HEAD: &str = "Found one Java-level deadlock:";

const DEADLOCK_HEAD_DINK: &str = "Found one Java-level deadlock (via deadlocks detection):";

/// 死锁数量声明。
const DEADLOCK_TOTAL: &str = "Found ";

/// 死锁段里的 JVM 声明等待边（`waiting …` 行与其后的 `which is held by …` 行合成一条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadlockWait {
    /// 等待者线程名（段落内上一个 `"name":` 声明行）
    pub waiter: String,
    /// 被等待对象的地址（尖括号内或裸 `0x…`）
    pub lock_address: String,
    /// 对象类型原文（`(a X)` / `, a X)`）
    pub lock_class: Option<String>,
    /// JVM 声明的持有者；没写或写了 `<unknown>` 时为 `None`
    pub holder: Option<LockHolder>,
    /// 等待形态（决定是监视器竞争还是 AQS 竞争）
    pub form: DeadlockWaitForm,
    /// 等待行原文（截断）
    pub raw: String,
}

/// JVM 死锁声明里的两种等待形态。
///
/// 两者的状态机不同（BLOCKED vs WAITING (parking)），误并一类会改变结论，所以
/// GD-S06 的 `analysis_must_not` 直接把「不得把 AQS 等待者报成 BLOCKED」列为验收项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlockWaitForm {
    /// `waiting to lock monitor … (object 0x…, a X)`：监视器竞争
    Monitor,
    /// `waiting for ownable synchronizer 0x…, (a X)`：AQS / `ReentrantLock` 竞争
    Ownable,
    /// 措辞不在已知形态里：只留原文，不猜
    Other,
}

impl DeadlockWaitForm {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DeadlockWaitForm::Monitor => "MONITOR",
            DeadlockWaitForm::Ownable => "OWNABLE",
            DeadlockWaitForm::Other => "OTHER",
        }
    }
}

impl DeadlockWait {
    /// 解析一行等待声明。
    ///
    /// 支持三种实测/已声明措辞：JDK 8~21 监视器形（`waiting to lock monitor 0x…
    /// (object 0x…, a X)`）、JDK 21 的 ownable 形（`waiting for ownable synchronizer
    /// 0x…, (a X)`，**没有**尖括号）、以及行内形（`- waiting to lock <0x…> … held by
    /// thread N`）。地址抽不到时返回 `None`，由调用方按「证据不全」处理而不是
    /// 造一条空地址的边（空地址无法与持锁清单联表）。
    fn parse(text: &str, waiter: Option<String>) -> Option<Self> {
        let form = if text.contains("ownable synchronizer") {
            DeadlockWaitForm::Ownable
        } else if text.contains("waiting to lock monitor")
            || text.contains("waiting to lock")
            || text.contains("waiting for lock")
        {
            DeadlockWaitForm::Monitor
        } else {
            return None;
        };
        let lock_address = extract_wait_address(text)?;
        Some(Self {
            waiter: waiter.unwrap_or_default(),
            lock_address,
            lock_class: lock_class_of(text).map(str::to_string),
            holder: LockHolder::parse(text),
            form,
            raw: truncate_text(text, 512),
        })
    }
}

/// 死锁段里的对象地址：先取 `(object 0x…)` 的对象地址（监视器行里 monitor 地址在前，
/// 取第一个 `0x` 会拿到 monitor 地址），再退到尖括号，最后退到裸 `0x…`。
fn extract_wait_address(text: &str) -> Option<String> {
    if let Some(index) = text.find("(object ") {
        if let Some(address) = bare_address(&text[index + "(object ".len()..]) {
            return Some(address);
        }
    }
    if let Some(address) = extract_angle_address(text) {
        return Some(address.to_string());
    }
    let keyword = text
        .find("synchronizer")
        .or_else(|| text.find("waiting to lock"))
        .or_else(|| text.find("waiting for lock"))?;
    bare_address(&text[keyword..])
}

/// 取句子里第一个 `0x…` 十六进制串（到非十六进制字符为止）。
///
/// 与 [`extract_angle_address`] 同一条铁律：**先剥 `0x` 前缀再校验**——`x` 不是十六进制
/// 字符，直接整串要求 `is_ascii_hexdigit()` 只会得到 `"0x"`，然后被长度门掉。
fn bare_address(text: &str) -> Option<String> {
    let start = text.find("0x")?;
    let digits = &text[start + "0x".len()..];
    let end = digits
        .find(|char: char| !(char.is_ascii_hexdigit() || char == '.'))
        .unwrap_or(digits.len());
    let value = &digits[..end];
    (!value.is_empty()).then(|| format!("0x{value}"))
}

/// 死锁段后面的「栈信息重列」标题：它之后的线程名行是同一批线程的栈，
/// 不是新的等待声明（把它们再计入 participants 会把一个 2 线程环报成 4 参环）。
const DEADLOCK_STACKS_HEAD: &str = "Java stack information for the threads listed above";

impl DeadlockSection {
    /// 判断某行是否死锁段标题。
    pub fn is_head(text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.starts_with(DEADLOCK_HEAD) || trimmed.starts_with(DEADLOCK_HEAD_DINK)
    }

    /// 从死锁段的行序列中提取声明信息。
    ///
    /// 逐行按明确前缀识别（`"<name>":`、`waiting … lock/ownable synchronizer …`、
    /// `which is held by …`），不认识的原行进 `excerpt` 而不猜测语义。「栈信息重列」
    /// 标题之后的内容只进 `excerpt`，不再参与 participants/waits 计数（那些行是同一批
    /// 线程的栈，不是新声明）。
    pub fn extract(lines: &[TextLine<'_>]) -> Self {
        let mut out = Self {
            reported: true,
            byte_start: lines.first().map_or(0, |line| line.byte_start),
            byte_end: lines.last().map_or(0, |line| line.byte_end),
            ..Self::default()
        };
        let mut pending_waiter: Option<String> = None;
        let mut excerpt = String::new();
        let mut in_stacks = false;
        for line in lines {
            let trimmed = line.text.trim();
            excerpt.push_str(trimmed);
            excerpt.push('\n');
            if trimmed.starts_with(DEADLOCK_TOTAL) {
                let digits: String = trimmed
                    .chars()
                    .skip("Found ".len())
                    .take_while(char::is_ascii_digit)
                    .collect();
                out.declared_count = digits.parse().ok();
                continue;
            }
            if trimmed.starts_with(DEADLOCK_STACKS_HEAD) {
                in_stacks = true;
                continue;
            }
            if in_stacks {
                continue;
            }
            // `"Thread-2":` —— 线程名声明行（必须以 `":` 结束）。
            // 切片用 `get` 而不是裸 `[..]`：恰好为 `":` 的两字节行会让
            // `[1..len-2]` 退化成 `[1..0]`（fuzz 现场 crash-41eac479…）。
            if trimmed.starts_with('"') && trimmed.ends_with("\":") {
                if let Some(name) = trimmed.get(1..trimmed.len().saturating_sub(2)) {
                    let name = name.to_string();
                    out.participants.push(name.clone());
                    pending_waiter = Some(name);
                }
                continue;
            }
            if let Some(wait) = DeadlockWait::parse(trimmed, pending_waiter.clone()) {
                out.waits.push(wait);
                continue;
            }
            if trimmed.contains("held by") {
                if let Some(last) = out.waits.last_mut() {
                    last.holder = LockHolder::parse(trimmed);
                }
                continue;
            }
        }
        excerpt.retain(|char| char != '=');
        out.excerpt = truncate_text(excerpt.trim(), 1024);
        out
    }

    /// 声明与条目是否自相矛盾（§15.3 类问题：JVM 自述不完整）。
    pub fn is_inconsistent(&self) -> bool {
        match self.declared_count {
            Some(count) if count > 0 => self.participants.is_empty() || self.waits.is_empty(),
            None => self.reported && self.participants.is_empty(),
            Some(_) => false,
        }
    }
}

/// 一份 thread dump 快照（§10.4 第 2 层）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpSnapshot<'a> {
    /// 快照序号（Session 内从 0 起，§10.4「快照上下文」）
    pub index: u64,
    /// `Full thread dump …` 标题行原文
    pub title: Option<&'a str>,
    /// dump 时刻原文（紧邻标题行之前的时间行，可能缺失）
    pub time_raw: Option<&'a str>,
    /// JVM 版本串（标题括号内，如 `OpenJDK 64-Bit Server VM (21.0.2 mixed mode, sharing)`）
    pub vm_line: Option<String>,
    /// JDK 主版本号（先挑对括号组、再按 build 分隔符判编号空间，见 `detector::parse_title`；
    /// 判不出为 `None`）
    pub jdk_major: Option<u32>,
    /// 首行 PID（`kill -3` / `jstack` 输出的 `78006:` 形式）
    pub pid: Option<u64>,
    /// `Threads class SMR info` 自报的 `_java_thread_list` 长度（交叉校验用）
    pub smr_length: Option<u64>,
    /// 实际列出的 JavaThread 地址个数（`elements={…}` 里的条目）。
    ///
    /// 真样本 JDK 21 把 34 个地址按行平铺在顶格，不单独建模就会全部沦为「无主
    /// 行」；而「自报 length vs 实列条目」是比「自报 length vs 状态行数」更直接的
    /// JVM 内部自洽校验。
    pub smr_elements: Option<u64>,
    /// 线程块
    pub blocks: Vec<ThreadBlock<'a>>,
    /// 死锁段
    pub deadlocks: Vec<DeadlockSection>,
    /// JVM 自报的死锁总数（`Found N deadlocks.`）——这是**快照级**声明，不属于某一段。
    ///
    /// 该行只出现在最后一个死锁块之后，因此单看 [`DeadlockSection::declared_count`]
    /// 会得到「前 N-1 段都没声明」的假象；把它提到快照级才能与
    /// [`DumpSnapshot::deadlocks`] 的段数做一致性比对（GD-S07 的
    /// `analysis_must`：线程对数必须与 deadlock_pairs 一致，不一致报「来源冲突」）。
    pub deadlock_declared_total: Option<u64>,
    /// VM 级元数据行（`JNI global refs: …` 等）
    pub metadata: Vec<(String, String)>,
    /// 未能归类的行（§13.3）
    pub other_lines: Vec<&'a str>,
    /// 快照起始字节
    pub byte_start: u64,
    /// 快照结束字节
    pub byte_end: u64,
}

impl<'a> DumpSnapshot<'a> {
    /// 空快照骨架。
    fn new(index: u64, byte_start: u64) -> Self {
        Self {
            index,
            title: None,
            time_raw: None,
            vm_line: None,
            jdk_major: None,
            pid: None,
            smr_length: None,
            smr_elements: None,
            blocks: Vec::new(),
            deadlocks: Vec::new(),
            deadlock_declared_total: None,
            metadata: Vec::new(),
            other_lines: Vec::new(),
            byte_start,
            byte_end: byte_start,
        }
    }

    /// 有 `java.lang.Thread.State:` 行的线程数（用于与 `smr_length` 交叉校验）。
    pub fn java_state_count(&self) -> usize {
        self.blocks
            .iter()
            .filter(|block| block.state_line.is_some())
            .count()
    }

    /// 指定状态的线程数（§10.6 Thread State 统计的原料）。
    pub fn count_state(&self, state: ThreadState) -> usize {
        self.blocks
            .iter()
            .filter(|block| block.java_state == Some(state))
            .count()
    }
}

/// 把整份文本切成若干快照（§10.4：一个文件可含多份 dump）。
///
/// 切分**只认标题行**：拼接的多份 dump 之间可能没有任何分隔，而「出现第二个
/// `"xxx"` 线程头」并不是快照边界（同一份 dump 里线程头本来就有几十个）。
/// 标题行之前的前置行（PID、时间行）归属紧随其后的那份快照——`kill -3` 与
/// `jcmd Thread.print` 都是这个顺序。完全不含标题行时整体算一份快照，由调用方
/// 报 [`td_issue::MISSING_DUMP_TIME`]，不因此丢数据。
pub fn split_snapshots<'a>(lines: &[TextLine<'a>]) -> Vec<DumpSnapshot<'a>> {
    let boundaries: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.text.trim().starts_with(DUMP_TITLE))
        .map(|(position, _)| position)
        .collect();
    if boundaries.is_empty() {
        return vec![build_snapshot(lines, 0, lines.len(), 0)];
    }
    let mut out = Vec::with_capacity(boundaries.len());
    for (index, start) in boundaries.iter().enumerate() {
        // 首份从文件开头起，才能拿到 PID 与独立成行的 dump 时刻
        let from = if index == 0 { 0 } else { *start };
        let to = match boundaries.get(index + 1) {
            Some(next) => {
                // 下一份标题前的时间行属于下一份，不得划到本份末尾
                let mut cut = *next;
                if cut > from && looks_like_timestamp(lines[cut - 1].text) {
                    cut -= 1;
                }
                cut
            }
            None => lines.len(),
        };
        out.push(build_snapshot(lines, from, to, index as u64));
    }
    out
}

/// 按行区间构建一份快照。
///
/// 行分类完全靠**前缀形状**，顺序即优先级：死锁标题 > 线程头 > 块内行 >
/// 元数据行。线程块一旦开始，后面所有缩进行都归本块，直到下一个线程头
/// 或死锁标题出现——这保证 `- locked` 夹在帧中间的写法不会被截断。
fn build_snapshot<'a>(
    lines: &[TextLine<'a>],
    from: usize,
    to: usize,
    index: u64,
) -> DumpSnapshot<'a> {
    let slice = &lines[from..to.max(from)];
    let byte_start = slice.first().map_or(0, |line| line.byte_start);
    let byte_end = slice.last().map_or(byte_start, |line| line.byte_end);
    let mut out = DumpSnapshot::new(index, byte_start);
    out.byte_end = byte_end;

    let mut pending: Option<(TextLine<'_>, ThreadHeader)> = None;
    let mut body: Vec<TextLine<'_>> = Vec::new();
    let mut deadlock: Option<Vec<TextLine<'_>>> = None;
    // `Threads class SMR info:` 段落里的地址清单计数（只在段落内有效）
    let mut smr_block = false;
    let mut smr_count = 0u64;

    for line in slice {
        let trimmed = line.text.trim();
        if DeadlockSection::is_head(trimmed) {
            flush_block(&mut out, pending.take(), &body);
            body.clear();
            // 上一段没读到 `Found N deadlock.` 就撞上新的死锁标题：GD-S07 实测一份
            // dump 里可以同时有两个死锁环（monitor 环 + AQS 环），直接覆盖会把
            // 前一个环的证据整段丢掉。
            if let Some(indices) = deadlock.take() {
                out.deadlocks.push(DeadlockSection::extract(&indices));
            }
            deadlock = Some(vec![*line]);
            continue;
        }
        if let Some(indices) = deadlock.as_mut() {
            indices.push(*line);
            if trimmed.starts_with(DEADLOCK_TOTAL) {
                let section = DeadlockSection::extract(indices);
                // `Found N deadlocks.` 是整份快照的总数声明，同时记到快照级
                out.deadlock_declared_total = section.declared_count;
                out.deadlocks.push(section);
                deadlock = None;
            }
            continue;
        }
        // 线程头必须顶格以 `"` 开始：缩进的 `"…"` 只会出现在块内锁行里
        if let Some(header) = ThreadHeader::parse(line.text) {
            flush_block(&mut out, pending.replace((*line, header)), &body);
            body.clear();
            continue;
        }
        if pending.is_some() {
            // **顶格行结束线程块**：HotSpot 线程块的每一行都是缩进的（状态行 3 空格、
            // 帧行 8/9 空格、`- locked` 缩进、`Locked ownable synchronizers:` 缩进），
            // 而 VM 级尾行（`JNI global refs: …`）与下一个线程头一样顶格。
            // 不能按空行收敛：真格式在帧行与 ownable 段之间**本来就有一个空行**。
            if !trimmed.is_empty() && !line.text.starts_with(' ') && !line.text.starts_with('\t') {
                flush_block(&mut out, pending.take(), &body);
                body.clear();
            } else {
                // 块内行一律归本块（含空行，由 `extract` 自己跳过），
                // 不再参与块外结构行判定，以免 `at …` 帧里的冒号被误读成元数据
                body.push(*line);
                continue;
            }
        }
        if trimmed.is_empty() {
            continue;
        }
        // 块外的结构行：PID / dump 时刻 / SMR 自报长度 / VM 元数据
        if let Some(pid) = parse_pid_line(trimmed) {
            out.pid = Some(pid);
            continue;
        }
        if trimmed.starts_with(DUMP_TITLE) {
            out.title = Some(line.text);
            let (vm_line, major) = parse_title(trimmed);
            out.vm_line = vm_line;
            out.jdk_major = major;
            continue;
        }
        if trimmed.starts_with("_java_thread_list=") {
            out.smr_length = parse_smr_length(trimmed);
            smr_block = true;
            continue;
        }
        if trimmed.starts_with(SMR_INFO_HEAD) {
            // 该标题本身是 JVM 自述信息，不是「无主噪声」；不当成元数据也不
            // 落 other_lines，而是开启地址清单段落的读取
            smr_block = true;
            continue;
        }
        if smr_block && (trimmed == "}" || is_smr_address_line(trimmed)) {
            smr_count += trimmed
                .split(',')
                .filter(|token| token.trim().starts_with("0x"))
                .count() as u64;
            if trimmed == "}" {
                smr_block = false;
                out.smr_elements = Some(smr_count);
            }
            continue;
        }
        if looks_like_timestamp(trimmed) && out.time_raw.is_none() {
            out.time_raw = Some(line.text);
            continue;
        }
        if let Some((key, value)) = parse_metadata_line(line.text) {
            out.metadata.push((key, value));
            continue;
        }
        out.other_lines.push(line.text);
    }
    flush_block(&mut out, pending.take(), &body);
    if smr_block && smr_count > 0 {
        // 清单没读到 `}` 就结束（文件被截断）：已数到的条目仍如实上报
        out.smr_elements = Some(smr_count);
    }
    if let Some(indices) = deadlock {
        // 死锁段没读到 `Found N deadlock.` 就结束（文件截断）：仍产出证据，
        // 但快照级声明位保持 `None`，由下游按「JVM 未自报总数」处理
        out.deadlocks.push(DeadlockSection::extract(&indices));
    }
    out
}

/// 把已累积的线程头 + 块内行收敛成一个 [`ThreadBlock`]。
fn flush_block<'a>(
    out: &mut DumpSnapshot<'a>,
    pending: Option<(TextLine<'a>, ThreadHeader)>,
    body: &[TextLine<'a>],
) {
    let Some((head, header)) = pending else {
        return;
    };
    out.blocks.push(ThreadBlock::extract(&head, header, body));
}
