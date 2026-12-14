//! §10.2 格式识别：dump 标题、时间戳、PID/SMR 段与 JDK 版本判据。

use crate::input::truncate_text;
use crate::timeconv::parse_iso8601_with;
use crate::*;

/// 标题行前缀（HotSpot `Thread::print` 的固定输出）。
pub(crate) const DUMP_TITLE: &str = "Full thread dump";

/// 从快照标题行提取 JVM 版本串与 JDK 主版本号。
pub(crate) fn parse_title(line: &str) -> (Option<String>, Option<u32>) {
    let vm_line = line
        .strip_prefix(DUMP_TITLE)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    // 版本串在括号组内，取到空白或右括号/逗号为止（`-b08` / `+13` 这些分隔符是判定
    // 编号空间的依据，截在数字段就会把它们丢掉）：`(21.0.2+13 mixed mode)`
    let major = vm_line
        .as_deref()
        .and_then(version_token)
        .and_then(jdk_major_of_version);
    (vm_line, major)
}

/// 从标题行里挑出括号组内的版本串首段。
///
/// 不能拿第一个 `(`：Oracle 实录的 VM 名自带括号，`Java HotSpot(TM) 64-Bit Server VM
/// (25.202-b08 mixed mode)` 的第一个括号组是 `TM`，照它取数字会一个也取不到（41 号案例
/// 的现场四份是 OpenJDK 命名，没有这一层，所以两种形状都得认）。判据换成「括号组内第一
/// 段以数字开头」——`TM` 不是数字开头，跳过；`(build 25.202-b08, mixed mode)` 这种带修饰
/// 词的写法也顺带覆盖（取组内第一个数字开头的段）。
fn version_token(value: &str) -> Option<&str> {
    value.match_indices('(').find_map(|(index, _)| {
        let body = match value[index + 1..].find(')') {
            Some(offset) => &value[index + 1..index + 1 + offset],
            None => &value[index + 1..],
        };
        body.split(|char: char| char.is_ascii_whitespace() || char == ',')
            .find(|segment| segment.starts_with(|char: char| char.is_ascii_digit()))
    })
}

/// HotSpot build 主号 → JDK 主版本（**仅在版本串带 `-b` build 后缀时**查这张表）。
///
/// `25` 这一档有本机实录双向可查：`poc/poc-17-diagnosis/fixtures-jdk8/S11/meta.txt`
/// 写着 `java_version=java version "1.8.0_202"`，同目录 `threaddump` 的标题行是
/// `Java HotSpot(TM) 64-Bit Server VM (25.202-b08 mixed mode)`。`20/23/24` 是同一
/// 编号规则下的相邻档位（无本机样本，仅作映射登记）。表外的 build 主号返回 `None`——
/// §10.7 明文「不拿 `0` 也不猜一个常见主版本」。
const HOTSPOT_BUILD_MAJOR: [(u32, u32); 4] = [(20, 6), (23, 7), (24, 7), (25, 8)];

/// 把标题行括号内的版本串判成 JDK 主版本；判不出为 `None`。
///
/// 括号里印的是 `java.vm.version`，它在**两个编号空间**里取值，而这两个空间共用同一批
/// 数字——只看第一段就会把 8u432 读成 JDK 25（41 号案例，2026-12-04 现场四份 dump）：
///
/// | 形态 | 例 | 首段含义 | build 分隔符 |
/// |---|---|---|---|
/// | JEP 223（JDK 9+） | `21.0.2+13` / `9+181` | JDK 主版本 | `+` |
/// | HotSpot build 号（JDK ≤ 8） | `25.432-b11` / `23.0-b21` | **HotSpot build 主号** | `-b` |
/// | 老式 `1.x` | `1.8.0_202-b08` | 恒为 1，主版本在第二段 | `-b` |
///
/// 决定性判据是那个分隔符：JEP 223 之后 HotSpot 不再输出 `-b<两位>` 形态，而 JDK ≤ 8
/// 永不输出 `+`。所以先认分隔符再决定首段要不要过 `HOTSPOT_BUILD_MAJOR` 映射表，
/// 而不是把首段直接当主版本。两者皆无时（`(21.0.2 mixed mode, sharing)` 这类只写了
/// 版本头的实录）按首段取——真 8u 标题行永远带 `-b`，不带就不是那一档。
pub(crate) fn jdk_major_of_version(token: &str) -> Option<u32> {
    let numeric_end = token
        .find(|char: char| !(char.is_ascii_digit() || char == '.' || char == '_'))
        .unwrap_or(token.len());
    let mut numbers = token[..numeric_end]
        .split(['.', '_'])
        .filter_map(|part| part.parse::<u32>().ok());
    let first = numbers.next()?;
    if first == 1 {
        // 老式命名 `1.8.0_202`：主版本是第二段（与 `collector-core::bridge::normalize_major`
        // 同一条规则）。缺第二段就当不可判。
        return numbers.next();
    }
    // build 后缀只剩 `-b…` 一种可能（`+` 与无分隔符都走「首段即主版本」）
    if !token[numeric_end..].starts_with("-b") {
        return Some(first);
    }
    HOTSPOT_BUILD_MAJOR
        .iter()
        .find(|(build, _)| *build == first)
        .map(|(_, jdk)| *jdk)
}

/// 识别「看起来像 dump 时刻」的行（`2026-11-28 22:29:04` 或带时区形式）。
///
/// 先按**固定形状**筛（前 4 位数字 + 第 5/8 位是 `-`），再交给 `parse_iso8601_with`
/// 确认。形状前置是必需的：后者对任何合法 ISO 串都返回 `Some`，单靠它会把
/// 其它含日期的正文行误判成时间行，进而影响快照边界划分。
pub(crate) fn looks_like_timestamp(text: &str) -> bool {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 19 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return false;
    }
    bytes[..4].iter().all(u8::is_ascii_digit)
        && (parse_iso8601_with(trimmed, None).is_some()
            || parse_iso8601_with(trimmed, Some(0)).is_some())
}

/// 识别 PID 行（`78006:` —— 纯数字后跟冒号，独占一行）。
pub(crate) fn parse_pid_line(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    let body = trimmed.strip_suffix(':')?;
    (!body.is_empty() && body.chars().all(|char| char.is_ascii_digit()))
        .then(|| body.parse().ok())
        .flatten()
}

/// 提取 `_java_thread_list=0x…, length=34` 里的 `length`。
pub(crate) fn parse_smr_length(text: &str) -> Option<u64> {
    let index = text.find("length=")?;
    let digits: String = text[index + "length=".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// `Threads class SMR info:` 段落标题（JDK 15+ 的 `jstack` / `jcmd Thread.print`）。
pub(crate) const SMR_INFO_HEAD: &str = "Threads class SMR info:";

/// 是否为 SMR 地址清单行（`0x00000007871c8000, 0x…,` 平铺形式）。
///
/// 要求**每个非空逗号段都是 `0x` + 十六进制**，避免把其他顶格内容误归入清单；
/// 行尾带逗号的写法必须容忍（真样本每行末尾都有 `,`，按「每段都非空」要求
/// 会让 34 个地址只剩最后一行的 2 个）。
pub(crate) fn is_smr_address_line(text: &str) -> bool {
    text.starts_with("0x")
        && text.split(',').all(|token| {
            let token = token.trim();
            token.is_empty()
                || (token.starts_with("0x")
                    && token[2..].chars().all(|char| char.is_ascii_hexdigit()))
        })
}

/// JVM 自述信息段的已知键（计划 §9 WP-P3-009 的 `JVM_INFO` 项）。
///
/// 这些键的值不是数字，因而走**显式白名单**而不是放宽通用规则：一旦把「值以数字
/// 开头」这条取消，线程块里的 `at 类名.方法(源文件:行)` 也会因 `key.contains('.')`
/// 以外的形状被当成元数据，比丢行更难查。`jstack -e`/`jcmd Thread.print` 在不同
/// JDK 版本里给的措辞不统一，所以四个都列上（没见过的仍进 `other_lines`）。
const JVM_INFO_KEYS: [&str; 4] = ["JDK version", "JVM version", "VM version", "JRE version"];

/// 是否为 **`YYYY-MM-DD` 日期形状前缀**（只看形状，不判断数值合法性）。
///
/// 这是 P3 fuzz 在 `parse_thread_dump` 上找到的第二个问题，它不是 panic 而是
/// **语义造假**：`2026-12-01 $0:44:27` 这类畸形 dump 时刻行过不了
/// [`looks_like_timestamp`]（小时位上的 `$` 让 ISO 解析失败），却正好符合
/// `key:value` 形状 —— 于是被 [`parse_metadata_line`] 收成
/// `VM_METADATA(key="2026-12-01 $0", value="44:27")`，一行残缺的时间戳被
/// 重新解释成「JVM 自述元数据」。真实元数据的键永远是 `JNI global refs` 这类
/// 标识符，不会以日期开头，因此按形状拒绝即可，原文仍由 `other_lines` 保留。
pub(crate) fn starts_with_date_shape(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

/// 提取 `JNI global refs: 48, weak refs: 4` 这类 VM 元数据键值。
pub(crate) fn parse_metadata_line(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    if starts_with_date_shape(trimmed) {
        // 日期形状的行是「没读通的时间戳」，不是元数据（见 [`starts_with_date_shape`]）
        return None;
    }
    let (key, value) = trimmed.split_once(':')?;
    let key = key.trim();
    let value = value.trim();
    let declared_info = JVM_INFO_KEYS
        .iter()
        .any(|known| key.eq_ignore_ascii_case(known));
    // 只收「短键 + 数值型尾部」，避免把 Java 帧行、线程块误登记为元数据
    let plausible = !key.is_empty()
        && key.len() <= 48
        && !key.contains('(')
        && !key.contains('.')
        && value
            .chars()
            .next()
            .is_some_and(|char| char.is_ascii_digit());
    (declared_info || plausible).then(|| (key.to_string(), truncate_text(value, 256)))
}

/// §10.1 声明支持的 JDK 档位 → 支持级别。
///
/// 8/11/17/21 是**有真实样本或既有 PoC 验证**的档位；22~25 只做过格式推导，
/// 因此给 `Experimental` 而不是 `Full`——§6.2 要求版本判定必须诚实到能提示风险。
pub(crate) fn version_support(major: Option<u32>) -> VersionSupport {
    match major {
        Some(8..=21) => VersionSupport::Full,
        Some(22..=25) => VersionSupport::Experimental,
        Some(other) if other > 25 => VersionSupport::Experimental,
        None => VersionSupport::Compatible,
        Some(_) => VersionSupport::Unsupported,
    }
}
