//! `jpa-agent-jvmti` 的构建脚本（WP-P7-011；计划 §Stage 7 第 2 条）。
//!
//! # 本脚本承担的两件事
//!
//! 1. **找出目标 JDK 自己的 `include/jvmti.h`**，把它交给 `cc`。这是 **R-66** 的唯一
//!    防线：`JvmtiEnv` 是函数表，表内偏移随 JDK 版本变化，Rust 侧手写偏移会**静默
//!    错位**（表现为「方法事件为空」或崩溃，而不是编译错误）。只有 C 编译器经
//!    `jvmti.h` 才能取到真偏移。
//! 2. **探测目标头文件里回调的真实形参表**（见 `callback_shapes`）。
//! 3. **拿不到可编的条件时降级而不是失败**。两种情形分开落：CI 臂
//!    （`ci.yml` 的 ubuntu/macos runner）不保证装 JDK ⇒ `NO_HEADERS`；
//!    Windows 臂的 C 胶水依赖 POSIX 头（pthread/socket/poll）而尚未移植 ⇒
//!    `WINDOWS_NOT_PORTED`（计划 §9.3 把该臂限定为 `cargo check`）。本 crate 是 cdylib
//!    产物、不参与任何 rlib 依赖图，让它编译失败等于把整个 workspace 拖红。
//!    降级口径写进 `cargo:warning` 与 `JPA_AGENT_JVMTI_STATUS` 环境变量，**不静默**
//!    （计划 §Stage 7 的「无 JDK 臂走 SKIPPED + CONDITIONAL，不得伪装成 PASS」同源）。
//!
//! # 为什么还要把归档整份塞进 dylib
//!
//! `cc::Build::compile()` 产出的是**静态归档**，链接器只从中拉取「能解决未定义符号」
//! 的成员。本 crate 的 Rust 面只有一组转发函数（见 `lib.rs` 头注释与 **D-201**），
//! 它们确实会引用归档 ⇒ 成员会被拉进来。`force_load` 留在这里是为了**不把结论建立在这
//! 个前提上**：一旦转发层被改成条件不被引用，归档会再次静默消失。这不是推演——本文件
//! 的上一轮就实测过一次「编出来的 dylib `__text` 为 0、导出表为空」，靠 `nm -gU` 才看出
//! 来，而 cargo 全程报绿。macOS 用 `-force_load`，GNU ld 用 `--whole-archive`。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 归档名（`cc` 会加 `lib` 前缀与 `.a` 后缀）。
const ARCHIVE_NAME: &str = "jpa_agent_jvmti";
/// 头文件名（`cc` 的 `-I` 已给到 `include/`，平台子目录另加）。
const JVMTI_HEADER: &str = "jvmti.h";

/// 头文件发现顺序。每一步都是「真机上验证过的路径形状」，不是穷举猜测。
enum Source {
    /// `JPA_JVMTI_INCLUDE` 直接指向 `include/` 目录（最高优先级：手工指定）
    ExplicitInclude,
    /// `JAVA_HOME/include`
    JavaHome,
    /// macOS 的 `/usr/libexec/java_home -V`（列出全部已装 JDK）
    JavaHomeTool,
    /// 平台标准安装目录
    StandardDirs,
}

impl Source {
    const fn label(self) -> &'static str {
        match self {
            Source::ExplicitInclude => "JPA_JVMTI_INCLUDE",
            Source::JavaHome => "JAVA_HOME",
            Source::JavaHomeTool => "/usr/libexec/java_home",
            Source::StandardDirs => "标准安装目录",
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src/jvmti_agent.c");
    println!("cargo:rerun-if-changed=build.rs");
    // `lib.rs` 的转发层靠这个 cfg 在「编了 C」与「无 JDK 降级臂」之间切换。
    // 不声明 `check-cfg` 的话，`unexpected_cfgs` 会在 `-D warnings` 的门禁臂上报红。
    println!("cargo:rustc-check-cfg=cfg(jpa_agent_compiled)");
    for var in [
        "JPA_JVMTI_INCLUDE",
        "JAVA_HOME",
        "CARGO_HOME",
        "JPA_AGENT_JVMTI_SKIP",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    // Windows 臂**必须在这里就降级**，而不是往下走让 `cc` 撞墙。计划 §9.3 把
    // `x86_64-pc-windows-msvc` 限定为只做 `cargo check`，但「不交付」本身不足以说明为什么
    // 要提前返回——真正的原因是 `src/jvmti_agent.c` 依赖 6 条 POSIX 专有头
    // （`pthread.h`、`sys/socket.h`、`poll.h`、`arpa/inet.h`、`netinet/in.h`、
    // `netinet/tcp.h`），MSVC 与 Windows SDK 里没有同名对应物（要换成
    // `winsock2.h` + `WSAPoll` + Windows 线程，是一次移植而不是补一个 `-I`）。
    // 计数口径：该文件 17 条 `#include` 里只数无同名对应物的，`errno.h`、`fcntl.h`、
    // `sys/types.h`、`time.h`、`stdatomic.h` 不计（MSVC 侧有同名头）。本注释原先写作「7 条」
    // 并把 `unistd.h` 列进去，而该头**不在文件里**——是按「网络 C 代码总会包含 unistd.h」推
    // 出来的，回树逐条 grep 才抓住（入口文档 **D-350** 同族：注释里的清单也是声称）。
    // 补上 JDK 的 `include/win32` 只能救 `jni_md.h`，救不了这六条。继续往下走的后果
    // 是把「本平台尚未移植」报成「本仓库编译坏了」——本轮实测到的失败正文正是
    // `fatal error C1083: 无法打开包括文件: "jni_md.h"`，而 `cargo check --workspace`
    // 因此在 Windows 上整片红。
    //
    // 也别把这条门读成「本机没有 C 编译器」：`cl.exe` 不在 PATH，但 `cc` 仍能发现并执行它
    // （失败正文 `C1083` 是 MSVC 自己的错误号），同一台机器上 `libsqlite3-sys(bundled)` 还真
    // 编出了 `sqlite3.o` 与 `sqlite3.lib`（见 `target/debug/build/libsqlite3-sys/*/out`）。
    // 阻塞点是**那六条头在 Windows 侧没有对应物**，不是工具链缺位——前者要移植 C，后者只要装
    // 环境，两者混为一谈会让下一轮去装 VS 而不是改 `jvmti_agent.c`。
    //
    // 这道门的反证不需要用例：把它删掉，Windows 上的 `cargo check --workspace`
    // 就会回到上面那条失败正文（本轮已实测）。
    if target_os() == "windows" {
        degrade(
            "WINDOWS_NOT_PORTED",
            "JPA_AGENT_JVMTI_DEGRADED=WINDOWS_NOT_PORTED：\
             jvmti_agent.c 依赖 pthread/socket/poll 等 POSIX 头，本平台未移植（计划 §9.3 \
             的 Windows 臂只做 cargo check），按要求不编 C",
        );
        return;
    }

    // 降级臂需要一个能主动触发的入口。靠「把机器上的 JDK 卸掉」来验证降级不现实，
    // 而在真装了 JDK 的开发机上又永远跑不到那个分支——没有这个开关，降级分支就只能
    // 被读到、从来跑不到。它走的是与「找不到头文件」完全相同的代码路径（同一个
    // `else` 分支），只是原因不同，所以 STATUS 也相同：验证的是行为，不是原因。
    let forced_skip = std::env::var_os("JPA_AGENT_JVMTI_SKIP").is_some_and(|v| v == "1");
    if forced_skip {
        println!(
            "cargo:warning=JPA_AGENT_JVMTI_DEGRADED=SKIP_REQUESTED：\
             JPA_AGENT_JVMTI_SKIP=1，按要求不编 C"
        );
    }

    let found = if forced_skip { None } else { discover() };
    let Some(include_dir) = found else {
        // 降级：不编 C，但把这件事显式说出来，并且让下游用例读得到。
        degrade(
            "NO_HEADERS",
            "JPA_AGENT_JVMTI_DEGRADED=JVMTI_HEADERS_MISSING：\
             未找到 include/jvmti.h（设 JPA_JVMTI_INCLUDE 或 JAVA_HOME 后重跑可编出 agent）",
        );
        return;
    };

    let header = include_dir.join(JVMTI_HEADER);
    let os_dir = platform_dir(&include_dir);
    let build_tag = build_tag(&header);
    // 头文件本身也要监听：换了 JDK（`JAVA_HOME` 指到另一臂）而路径形状不变时，
    // 只监听 `build.rs` 与 `.c` 会让 cargo 复用上一臂编出的归档——那是一份
    // 「按另一臂的函数表偏移编出来的 agent」，装载后不会报错，只会乱码或崩溃。
    println!("cargo:rerun-if-changed={}", header.display());
    let (entry_jni, death_jni) = match callback_shapes(&header) {
        Some(shapes) => shapes,
        None => {
            println!(
                "cargo:warning=JPA_AGENT_JVMTI_CALLBACK_PROBE_FAILED：无法从 {} 读出 \
                 jvmtiEventMethodEntry/VMDeath 的形参表，按两臂实测值处理",
                header.display()
            );
            (true, true)
        }
    };

    let mut build = cc::Build::new();
    // 必须带引号交给 C：`JPA_AGENT_BUILD` 在 C 侧是**字符串字面量**（`strlen`/`memcpy`
    // 用它，兜底 `#define JPA_AGENT_BUILD "unknown"` 也是字面量）。裸值会让构建串里的
    // `-`、`/`、`.0`、`@`、`#` 被当作记号展开，报的是「undeclared identifier 'jpa'」
    // 和「invalid suffix '.0' on floating constant」这类完全指不到根因的错。
    let build_define = format!("\"{build_tag}\"");
    build
        .file("src/jvmti_agent.c")
        .include(&include_dir)
        // cdylib 里链进去的目标代码必须位置无关。`cc` 猜不到本 crate 的 crate-type
        // 是 cdylib（它只看 `TARGET`），漏 `-fPIC` 时 arm64 macOS 会以
        // 「absolute architecture not supported for relocation」失败在链接阶段。
        .pic(true)
        .warnings(true)
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        // 刻意不加 `-Werror`：两臂（JDK8 / JDK21）的头文件对 `const` 限定的严格程度
        // 不同，把一个警告变成失败会让「装不上 JDK 的臂」与「真有问题的臂」混成同一种红。
        .define("JPA_AGENT_BUILD", Some(build_define.as_str()))
        // 回调形参表按**目标头文件自己的 typedef** 决定（偏差 D-200）：写死一种形参表
        // 就是把手上的两臂事实当成了普适事实，换一臂（更老的 JDK、或日后 JDK 再加参）
        // 报错的是「函数指针类型不兼容」，指向不到「形参表猜错了」这个根因。
        .define(
            "JPA_JVMTI_CALLBACK_JNI",
            Some(if entry_jni { "1" } else { "0" }),
        )
        .define(
            "JPA_JVMTI_VM_DEATH_JNI",
            Some(if death_jni { "1" } else { "0" }),
        );
    if let Some(os) = os_dir.as_ref() {
        build.include(os);
    }
    build.compile(ARCHIVE_NAME);

    force_load(ARCHIVE_NAME);
    println!("cargo:rustc-cfg=jpa_agent_compiled");
    println!("cargo:rustc-env=JPA_AGENT_JVMTI_STATUS=COMPILED");
    println!(
        "cargo:rustc-env=JPA_AGENT_JVMTI_HEADER={}",
        header.display()
    );
    println!("cargo:rustc-env=JPA_AGENT_JVMTI_BUILD={build_tag}");
    if os_dir.is_none() {
        println!(
            "cargo:warning=JPA_AGENT_JVMTI_OS_INCLUDE_MISSING：\
             {} 下没有 darwin/linux/win32 子目录，jni_md.h 可能取不到",
            include_dir.display()
        );
    }
}

/// 从目标 JDK 的 `jvmti.h` 里读出两个回调 typedef 的形参表是否含 `JNIEnv`。
///
/// 为什么读文本而不是直接 `sizeof`/编译探针：`jvmtiEventCallbacks` 是一个大结构，
/// 字段名与顺序随版本变化，任何「先按某形状声明再断言大小」的做法都要先假设形状——
/// 而假设正是这里要避免的东西。typedef 本身是头文件里唯一的权威声明，形参表就在
/// 它下面到第一个 `;` 之间，读它不需要知道结构的形状。
///
/// 两臂实测（Temurin 21.0.13、Temurin 8u202）：`MethodEntry`/`MethodExit`/
/// `ThreadStart`/`ThreadEnd`/`ClassLoad`/`VMDeath` 的形参表**都**含 `JNIEnv*`——
/// JVMTI 1.6 起所有事件回调统一加了该形参。因此这里大概率恒为 `true`，但恒为
/// `true` 是**测出来的**，不是我们规定的；探测让它变成可核对的前提。
fn callback_shapes(header: &Path) -> Option<(bool, bool)> {
    let text = std::fs::read_to_string(header).ok()?;
    let entry = typedef_params(&text, "jvmtiEventMethodEntry")?.contains("JNIEnv");
    let death = typedef_params(&text, "jvmtiEventVMDeath")?.contains("JNIEnv");
    Some((entry, death))
}

/// 取出 `typedef ... (*name)` 后面到第一个 `;` 为止的形参表。
fn typedef_params<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let marker = format!("*{name})");
    let at = text.find(&marker)? + marker.len();
    let rest = &text[at..];
    let end = rest.find(';')?;
    // 形参表是 `(...)`；返回第一个 `)` 之前的内容，避免把尾随注释算进来。
    let params = &rest[..end];
    Some(match params.find('(') {
        Some(open) => &params[open..],
        None => params,
    })
}

/// 本次构建的**目标**平台（`macos` / `linux` / `windows` / …）。
///
/// 刻意不用 `cfg!(target_os = ...)`：build script 里的 `cfg!` 读的是**编译这段脚本那台
/// 机器**的平台，交叉编译时会把宿主结论套到目标臂上（宿主 Windows、目标 macOS 的臂
/// 就会走错分支）。`CARGO_CFG_TARGET_OS` 才是 cargo 保证与目标一致的那一份。
/// 本文件的四处平台判定（Windows 降级门、`platform_dir`、`standard_dirs`、`force_load`）
/// 一律走这里，不留 `cfg!` 的第五处——否则前四种里会出现「宿主说 A、目标说 B」的混用。
fn target_os() -> String {
    std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default()
}

/// 落一条**不静默**的降级：三件 `rustc-env` 必须一起给（少一件下游的 `env!` 就编译不过），
/// 原因同时写进 `cargo:warning`，使「这个 agent 装不上」在构建日志与二进制里各留一处证据。
fn degrade(status: &str, warning: &str) {
    println!("cargo:warning={warning}");
    println!("cargo:rustc-env=JPA_AGENT_JVMTI_STATUS={status}");
    println!("cargo:rustc-env=JPA_AGENT_JVMTI_HEADER=UNSET");
    println!("cargo:rustc-env=JPA_AGENT_JVMTI_BUILD=UNSET");
}

/// 平台相关的头目录：`include/darwin`（macOS）、`include/linux`、`include/win32`。
///
/// `jvmti.h` → `jni.h` → `jni_md.h`，而 `jni_md.h` 只在平台子目录里；漏掉它
/// 编译会以「找不到 jni_md.h」失败，而不是以「本臂不支持」失败——那样就看不出是
/// 路径没给全还是 JDK 装坏了。
fn platform_dir(include_dir: &Path) -> Option<PathBuf> {
    let name = match target_os().as_str() {
        "macos" => "darwin",
        "linux" => "linux",
        // Windows 臂今天到不了这里（[`main`] 在更早处就降级返回了）。这一支是为
        // POSIX→Win32 移植完成后预留的真实形状：本机 JDK 21 的
        // `include/win32/jni_md.h` 已核实存在，缺的从来不是这个目录而是那六条 POSIX 头。
        "windows" => "win32",
        _ => return None,
    };
    let dir = include_dir.join(name);
    dir.is_dir().then_some(dir)
}

/// 把归档整份塞进 cdylib。
fn force_load(name: &str) {
    let Some(out_dir) = std::env::var_os("OUT_DIR") else {
        return;
    };
    let archive = Path::new(&out_dir).join(format!("lib{name}.a"));
    if !archive.exists() {
        println!(
            "cargo:warning=JPA_AGENT_JVMTI_ARCHIVE_MISSING={}",
            archive.display()
        );
        return;
    }
    let archive = archive.to_string_lossy().into_owned();
    if target_os() == "macos" {
        println!("cargo:rustc-link-arg=-Wl,-force_load,{archive}");
    } else {
        println!("cargo:rustc-link-arg=-Wl,--whole-archive,{archive},--no-whole-archive");
    }
}

/// 写进 `HELLO.build` 的构建串：crate 版本 + JDK 目录名 + 头文件指纹 + 虚拟线程能力。
///
/// 为什么不是 `env!("CARGO_PKG_VERSION")`  alone：agent 一旦装载进目标 JVM，
/// 事后唯一的溯源线索就是它自己报上来的这一串。只带 crate 版本的话，
/// 「同一个 crate 版本对 JDK8 和 JDK21 编出的两份 agent」在审计链上无法区分。
///
/// 为什么只取 JDK 目录名而不是全路径：`HELLO` 的 build 字段上限是 `BUILD_MAX = 64`
/// 字节，而接收侧是**静默截断**（`build.len().min(BUILD_MAX)`）——带全路径会让最有
/// 信息量的尾部正好被切掉，留下的是一串每个臂都相同的前缀。`jvmti_agent.c` 里
/// 另有一条静态断言把这件事钉在编译期。
fn build_tag(header: &Path) -> String {
    let home = header.parent().and_then(|inc| inc.parent());
    let home_name = home.map(jdk_label).unwrap_or_else(|| "unknown".to_string());
    let digest = std::fs::metadata(header).map(|m| m.len()).unwrap_or(0);
    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    // `+vt=na`：两臂头文件都没有 `IsVirtualThread`（已核实 Temurin 21.0.13 与 8u202），
    // agent 因此上报不了虚拟线程身份。这件事必须随会话一起报出去，而不是只留在注释里
    //（`jvmti_agent.c` 的 VIRTUAL_THREAD 位说明就是它的 counterpart）。
    format!("jpa-agent/{pkg}+{home_name}#{digest:x}+vt=na")
}

/// 从 JDK Home 路径里取一个**能区分臂**的名字。
///
/// 不能直接取 `file_name()`：macOS 的布局是 `<name>.jdk/Contents/Home`，两臂的末段都叫
/// `Home`——那样最有信息量的一层（哪个 JDK）恰好丢了，而这一串是 agent 装进目标 JVM 后
/// 唯一的溯源线索（除了头文件字节数，两臂碰巧不同时才能分辨）。所以按路径段往上剥掉
/// `Home` / `Contents` / `include` 这些每个臂都同形的中间层，露出真正的 JDK 目录名；
/// Linux 的 `/usr/lib/jvm/<name>` 也走同一条规则。
fn jdk_label(home: &Path) -> String {
    let mut parts: Vec<String> = home
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    loop {
        let generic = match parts.last() {
            None => break,
            Some(last) => last == "Home" || last == "Contents" || last == "include",
        };
        if !generic {
            break;
        }
        parts.pop();
    }
    parts
        .last()
        .filter(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| "unknown".to_string())
}

/// 头文件发现：按优先级逐路尝试，命中即返回。
fn discover() -> Option<PathBuf> {
    for (source, dirs) in [
        (Source::ExplicitInclude, explicit()),
        (Source::JavaHome, from_java_home()),
        (Source::JavaHomeTool, macos_java_home_tool()),
        (Source::StandardDirs, standard_dirs()),
    ] {
        for dir in dirs {
            if dir.join(JVMTI_HEADER).is_file() {
                println!(
                    "cargo:warning=JPA_AGENT_JVMTI_HEADER_FROM={}",
                    source.label()
                );
                return Some(dir);
            }
        }
    }
    None
}

fn explicit() -> Vec<PathBuf> {
    std::env::var_os("JPA_JVMTI_INCLUDE")
        .map(PathBuf::from)
        .into_iter()
        .collect()
}

fn from_java_home() -> Vec<PathBuf> {
    std::env::var_os("JAVA_HOME")
        .map(|home| PathBuf::from(home).join("include"))
        .into_iter()
        .collect()
}

/// `/usr/libexec/java_home -V` 把所有已装 JDK 打到 **stderr**（stdout 只给默认那一个）。
///
/// 只看 stdout 就只能拿到默认臂，另一臂（这里是 JDK8）永远选不到，
/// 而计划要求两臂都验。
fn macos_java_home_tool() -> Vec<PathBuf> {
    if target_os() != "macos" {
        return Vec::new();
    }
    let tool = Path::new("/usr/libexec/java_home");
    if !tool.is_file() {
        return Vec::new();
    }
    let Ok(output) = Command::new(tool).arg("-V").output() else {
        return Vec::new();
    };
    let mut homes: Vec<PathBuf> = Vec::new();
    for stream in [&output.stdout[..], &output.stderr[..]] {
        let text = String::from_utf8_lossy(stream);
        for line in text.lines() {
            // 形状：`    21.0.10 (arm64) "Eclipse Adoptium" - "OpenJDK 21.0.10" /Library/.../Home`
            if let Some(path) = line
                .rsplit(" - ")
                .next()
                .and_then(|rest| rest.split(' ').next_back())
            {
                let home = PathBuf::from(path.trim());
                if home.is_dir() {
                    homes.push(home.join("include"));
                }
            }
        }
    }
    // 新的排前面：`-V` 本身按版本降序输出，这里保持原序即可。
    homes
}

/// 平台标准安装目录（用 glob 形状而不是硬编码具体版本目录名）。
fn standard_dirs() -> Vec<PathBuf> {
    let patterns: &[&str] = if target_os() == "macos" {
        &[
            "/Library/Java/JavaVirtualMachines/*/Contents/Home/include",
            "/System/Library/Java/JavaVirtualMachines/*/Contents/Home/include",
        ]
    } else {
        &[
            "/usr/lib/jvm/*/include",
            "/usr/java/*/include",
            "/opt/java/*/include",
        ]
    };
    let mut found = Vec::new();
    for pattern in patterns {
        for path in glob_like(pattern) {
            found.push(path);
        }
    }
    found
}

/// 极简 glob：只支持路径段里一个 `*`，且按段名字典序**降序**展开。
///
/// 为什么不引 `glob` crate：本 crate 的依赖表是**刻意为空**的（cdylib 的每一分
/// 体积都要进目标进程），而这里只是找目录，不值得为此把依赖链带进 build。
/// 降序是为了在多个 JDK 并存时优先选较新的头文件——`jvmti.h` 只增不改，
/// 用新头编出的 agent 对旧 JVM 仍可用，反向则不成立。
fn glob_like(pattern: &str) -> Vec<PathBuf> {
    let mut current = vec![PathBuf::from("")];
    let absolute = pattern.starts_with('/');
    for seg in pattern.trim_start_matches('/').split('/') {
        let mut next = Vec::new();
        for base in &current {
            if seg == "*" {
                let Ok(entries) = std::fs::read_dir(if base.as_os_str().is_empty() {
                    PathBuf::from(if absolute { "/" } else { "." })
                } else {
                    base.clone()
                }) else {
                    continue;
                };
                let mut names: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                names.sort();
                names.reverse();
                next.extend(names);
            } else {
                let joined = if base.as_os_str().is_empty() {
                    if absolute {
                        PathBuf::from(format!("/{seg}"))
                    } else {
                        PathBuf::from(seg)
                    }
                } else {
                    base.join(seg)
                };
                next.push(joined);
            }
        }
        current = next;
    }
    current
}
