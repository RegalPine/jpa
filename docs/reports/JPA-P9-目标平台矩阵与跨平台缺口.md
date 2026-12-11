# JPA P9 · 目标平台矩阵与跨平台缺口（WP-P9-011）

> 数据源是 `scripts/release/target-matrix.tsv`，判定与复算命令是
> `scripts/release/build-matrix.sh`。JPA-07-007 §2.1 明确把「系统最低版本、Rust Target、
> 第三方工具版本」交给**发布配置**管理（不得硬编码进领域代码），所以本文件与那份 TSV
> 就是发布配置的落点；本文件的表格由 TSV 直接渲染，脚本第 6 步校「六个臂是否逐一在场」，
> 防文档与数据源漂移。

## 1. 矩阵（07-010 §5.2 要求的 8 项 + 平台/支持级/本机判定）

| triple | platform | support | sys_min | compiler | linker | native_deps | sys_libs | package | signing | local_verdict |
|---|---|---|---|---|---|---|---|---|---|---|
| aarch64-apple-darwin | macOS Apple Silicon arm64 | 正式支持 | macOS 11.0（arm64 只存在于该版本起） | rustc stable（workspace rust-version 1.85） | cc / ld64（Xcode 工具链） | libsqlite3-sys bundled C（cc-rs）；agent-jvmti cdylib（需目标 JDK include/jvmti.h） | AppKit / CoreGraphics / Metal / OpenGL（objc2 + glutin 链接系统框架） | .app + .dmg（hdiutil） | Developer ID 签名 + Notarization ⇒ 无证书，判 Unsupported（R-85） | host 本机：可构建、可运行、可挂载（本轮 Stage 8d 实测） |
| x86_64-apple-darwin | macOS Intel x86_64 | 正式支持 | 未真机验证（R-84） | rustc stable | cc / ld64 | 同上 | 同上 | .app + .dmg | 同上 | rustup std 在位 ⇒ cargo check 可跑；无 Intel 真机 ⇒ §5.5 真机验证缺口 |
| aarch64-pc-windows-msvc | Windows 11 ARM64 | 规划支持（07-007 §2.1） | 未真机验证（R-84） | rustc stable + MSVC（缺位） | link.exe（缺位） | libsqlite3-sys bundled C；agent-jvmti DLL | opengl32 / user32 / gdi32 / dwmapi（windows-sys） | 安装程序（格式未定） | Authenticode ⇒ 无证书，判 Unsupported（R-85） | rustup std 不在位 ⇒ 连 cargo check 都不可跑，全臂缺（R-84） |
| x86_64-pc-windows-msvc | Windows 10/11 x86_64 | 正式支持 | Windows 10（07-007 §2.1 名义下限；具体 build 未验证） | rustc stable + MSVC（缺位） | link.exe（缺位） | libsqlite3-sys bundled C；agent-jvmti DLL | opengl32 / user32 / gdi32 / dwmapi | 安装程序 + 可选便携包 | Authenticode ⇒ 无证书，判 Unsupported（R-85） | rustup std 在位 ⇒ 纯 Rust crate 可 cargo check（本轮实测）；无 link.exe ⇒ 不可产 exe，§5.4 第 4/5 条不满足 |
| x86_64-unknown-linux-gnu | Linux x86_64 | 正式支持 | glibc 下限未声明（R-84） | rustc stable + gcc | GNU ld | libsqlite3-sys bundled C；agent-jvmti so | X11 / Wayland + libGL（winit / glow） | AppImage / .deb / .rpm | 无（离线分发不适用） | rustup std 不在位 ⇒ 全臂缺（R-84） |
| aarch64-unknown-linux-gnu | Linux aarch64 | 正式支持 | glibc 下限未声明（R-84） | rustc stable + aarch64-linux-gnu-gcc（缺位） | GNU ld / lld | 同上 | 同上 | .deb / .rpm | 无 | rustup std 不在位 ⇒ 全臂缺（R-84） |

## 2. 本机可校验面（2026-12-08 实测，全部现算，不信表里的文字）

- `rustup target list --installed` → `aarch64-apple-darwin`、`x86_64-apple-darwin`、
  **`x86_64-pc-windows-msvc`**、`wasm32-unknown-unknown`。首轮摸底写的「Win/Linux 交叉
  工具链全部缺位」在 **std 层不准确**：Windows msvc 的 std 与 x86_64 macOS 的 std 都在位，
  缺的是 **link.exe / MSVC 头库** 与 **Linux 的 std + glibc 头**。本档按实测改口。
- `scripts/release/build-matrix.sh --check` 对每个 std 在位的臂逐 crate 真跑 `cargo check`
  （2026-12-08，原始输出 `.scratch/s8c-check/build-matrix.log`）：

  | 臂 | 通过 | 阻断 | 阻断源 |
  |---|---|---|---|
  | `aarch64-apple-darwin` | **40 / 40** | 0 | —（host 本机） |
  | `x86_64-apple-darwin` | **40 / 40** | 0 | —（std 在位且 cc 能出 x86_64 目标码，含 bundled sqlite 与 agent cdylib） |
  | `x86_64-pc-windows-msvc` | **24 / 40** | 16 | `libsqlite3-sys`（15 臂）+ `jpa-agent-jvmti`（1 臂） |

  两件事必须分开写，否则会把两条不同的坑说成一条：
  - **15 个臂经由 `rusqlite → libsqlite3-sys(bundled)` 这一条 C 依赖被阻断**：`cc` 拿的是
    本机 Xcode 的头，`--target=x86_64-pc-windows-msvc` 下 `fatal error: 'stdlib.h' file
    not found`——缺的是 MSVC CRT 头库与 `link.exe`，不是 Rust 代码；
  - **`jpa-agent-jvmti` 是被自己的构建脚本阻断**（不是上面那一条）：`build.rs:127` 无条件
    `.pic(true)`（理由就写在邻行注释里：cdylib 缺 `-fPIC` 会在 arm64 macOS 链阶段炸），
    而本机无 cl.exe ⇒ cc-rs 走「通用 clang」分支把 `-fPIC` 原样下发，Xcode clang 对
    msvc 目标报 `unsupported option '-fPIC'`；同时 `platform_dir()` 有意只认
    `darwin`/`linux` 子目录（Windows 的 `include/win32` 按计划 §9.3 不交付）。
    这两条都是**环境/范围限制**（R-84），不是新缺陷：真机上用 cl.exe 编时 `.pic(true)`
    在 MSVC 分支不产生该选项。**但它们是“从 macOS 交叉不出 agent”的实证**，所以
    §5.4 第 4/5 条对该臂直接不成立。
- 结论的边界（07-010 §5.4 第 4/5 条）：**没有一个臂做到「制品能在目标平台运行」**——
  Windows 臂连 exe 都链不出来；x86_64-apple-darwin 虽然 `cargo check` 全绿，但本机无
  Intel 真机，跑不了 §5.5 的八项真机验证。所以本 WP 判 **CONDITIONAL**，不判 PASS。

## 3. 兼容层 cfg 审查（脚本第 3 步，可执行）

扫描口径分两类，因为它们的**失败模式不同**：

- **A 类（编译期符号）** —— `libc::`、`std::os::unix`、`std::os::windows`。没对照臂就是
  那一侧臂的编译失败，所以直接判硬红。
- **B 类（运行期 POSIX 路径）** —— `Command::new("/bin/…")`、`/proc/…`、
  `/usr/libexec/java_home`。这类**能编译过**，在别的平台上只能靠降级（先判存在、早退
  `None`），grep 证明不了降级是否正确。所以不判红也不放行，采**基线钉住**
  （`scripts/release/build-matrix.cfg-baseline`，PD-107 同型纪律）：新增命中判红，
  基线里的条目消失同样判红（防基线陈旧），每一项必须在下面 §3 有一段理由。

对照臂的判定是**就近启发式**，不是块级作用域分析 —— 这一点必须写清楚，否则读者会把
「脚本绿」误读成「编译器会证明每处平台专有代码都在守卫里」：

1. 守卫行 = 同一文件内出现 `cfg(...)` 属性或 `cfg!(...)` 运行时判（后者不裁代码，但确实
   拦住了另一侧平台的执行路径，故计入）；
2. 「就近」= A 类上溯 24 行、B 类上溯 4 行（下探 6 行）。A 类的 24 是实测出来的：
   `kernel/src/procres.rs` 用 `#[cfg(unix)] { … }` 整块写法，守卫到块内 `libc::statvfs`
   的距离达 17 行；收紧到 8 行会产三条假阳（假阳会让审查失去可信度，与漏检同害）；
3. 测试模块门认 `#[cfg(test)]` **也**认 `#[cfg(all(test, unix))]` —— 后者只在本机 unix
   测试里跑，属验证面而非跨平台缺口。首版脚本只匹配前一种写法，把
   `collector-attach/src/transport.rs:366`、`collector-jmx/src/transport.rs:338` 之后的
   各 2 处 `/bin/sh` 误判成 src 侧命中；
4. 只扫 `#[cfg(test)]`（含上述 all 形式）**之前**的行，注释行与 `//!`/`///` 免检。

为什么不做到块级：那需要真解析器（syn），而 O7 白名单只有两项外部依赖、不含 proc-macro；
且本轮要拦的头号形态恰恰是「整个函数一个守卫都没有」（下面第一条就是），文件级就近已经
拦住它。

**审查命中并已修（D-343）**：

| 位置 | 缺陷 | 处置 |
|---|---|---|
| `crates/collector-attach/src/discovery.rs::current_euid` | 裸调 `libc::geteuid()`，Windows 的 libc 不导出该符号 ⇒ **该 crate 在 msvc 臂必然编译失败**；本机全仓测试恒绿，因为它是 unix | 拆 `#[cfg(unix)]` / `#[cfg(not(unix))]` 双臂；非 unix 返回 `u32::MAX` 哨兵而不是 `0`（`0` 会把 root 属主 JVM 误判成「同 uid ⇒ 可 attach」，即把「不知道」说成「有权」；哨兵只会落到 `Unknown`，与 ADR-003 D6 同侧） |
| `crates/collector-attach/Cargo.toml` | `libc` 写在 `[dependencies]` 而非 `[target.'cfg(unix)'.dependencies]` ⇒ Windows 臂白拉一个原生依赖面（07-010 §5.3 要求逐目标检查） | 改按目标引入，与 `jpa-kernel` 同口径 |
| `crates/storage/Cargo.toml` | 声明了 `libc` 但全 crate 零引用（`statvfs` 因 `#![forbid(unsafe_code)]` 走的是写探针文件路线，注释里还留着「磁盘水位实测」的说法） | 删依赖并把「为什么不需要」写回注释 |

**审查确认已合规的站点**（每条都有对照臂，脚本不判红）：
`kernel/src/procres.rs`（`MAXRSS_RAW_UNIT` / `process_memory` / `disk_available` 三处均带
`#[cfg(not(any(target_os="macos",target_os="linux")))]` 降级臂 + `unsupported_probe`）、
`collector-core/src/bridge.rs`（`CLASSPATH_SEPARATOR` windows/not(windows)；
`exit_status_to_code` unix/not(unix)——注释里那句「拿 `MAIN_SEPARATOR_STR` 当 classpath
分隔符在 Windows 上直接坏掉」正是本类缺陷的自白）、
`storage/src/raw/artifact.rs`（`mode_of` / `clear_read_only` 双臂）、
`storage/src/sqlite/repository.rs`（`jpa_space_available` unix/not(unix) 双臂）。
测试侧的 `/bin/sh`、`/bin/chmod`、`std::os::unix::fs::PermissionsExt`（`collector-attach`、
`collector-jmx`、`collector-jfr`、`parser-jfr`、`audit`、`application`、`app-cli`、
`storage` 各用例）落在测试模块门之后，属本机验证面，不在兼容层口径内。

**B 类基线在册项及其理由**（共 2 处，同一文件）：

| 位点 | 内容 | 为什么不算缺口 |
|---|---|---|
| `collector-attach/src/discovery.rs:766` | `format!("/proc/{pid}/exe")` | 这是 `ProbeValue::new` 的第三个参数 = **溯源标签字符串**，不是文件系统访问；真访问在 `SystemProcFs::read_exe`（241 行），那处已被本轮新增的 `if !cfg!(target_os = "linux") { return None; }` 挡住，故 241 行本身不入选 | 
| `collector-attach/src/discovery.rs:881` | `format!("/proc/{pid}/cmdline")` | 同上，标签；真访问在 `read_cmdline`（231 行），同样有 `cfg!` 前置早退。非 Linux 上 `read_*` 返回 `None` ⇒ 这两行根本不会被构造，走到的是 772 行「两路都没给出」的 `absent` 分支 |

基线重算：`scripts/release/build-matrix.sh --bless`（写盘后必须人工确认条数与上面这张表
一致，不许盲 bless）。

**脚本自身的两条失败分支已真跑验证**（PD-94 纪律：只跑绿不跑红等于没验证）：

1. 临时删掉 `discovery.rs` 的 `#[cfg(unix)]` 守卫 ⇒ `EXIT=1`，命中行精确指到
   `discovery.rs:428`（`libc::geteuid()` 本体），随后还原并复跑绿；
2. 临时把基线计数由 2 改成 5 ⇒ `EXIT=1`，报「基线记 5 处，实测只剩 2 处（基线陈旧）」，
   随后还原并复跑绿。

## 4. `ci.yml` 三 OS 矩阵复核

- `workspace` job：`os: [macos-latest, ubuntu-latest, windows-latest]` +
  `fail-fast: false`，步骤为 fmt --check / check --workspace --all-targets /
  clippy --all-features -D warnings / test --all-features / build --release。
  **三 OS 齐备，符合 07-010 §5.1 的支持面**。
- `poc` job：只有 `macos-latest` 与 `ubuntu-latest`。这是**有意为之**：POC-02 要真起
  `java`、POC-16 要读冻结 manifest 目录，Windows runner 的 JDK 与路径分隔符差异会把它
  变成一条与结论无关的噪声臂。此处不扩臂，登记为「CI 的 Windows 面只覆盖 workspace」。
- 两处**共同**的既有限制（不是本轮新缺陷，但复核必须说）：本仓库 `git remote -v` 为空 ⇒
  该 workflow **从未被触发**，同一套命令序列的权威执行面是 `scripts/quality-gate.sh`
  的本地跑批 + 原始输出归档（P1 首轮即登记过）。所以「CI 有三 OS 矩阵」不等于
  「三 OS 真跑过」——后者仍受 R-84 约束。

## 5. 复算命令

```bash
# 1. 干跑校验（表自检 + triple 存在性 + std 现算 + cfg 审查 + 制品清单 + 文档一致性）
scripts/release/build-matrix.sh
# 2. 真跑逐臂 cargo check（只对 std 在位的臂）+ 落盘原始输出
scripts/release/build-matrix.sh --check --out .scratch/s8c-check
# 3. 只看某臂某个 crate 的阻断源
cargo check --offline -q -p jpa-storage --target x86_64-pc-windows-msvc 2>&1 | tail -20
# 4. 重算 B 类基线（写完必须人工对照 §3 那张表）
scripts/release/build-matrix.sh --bless
```

## 6. 判定

WP-P9-011 = **CONDITIONAL**（C8 预期结论）：
矩阵六臂的定义齐备且可复算；跨平台**编译**面里两臂（x86_64-apple-darwin、
x86_64-pc-windows-msvc 的纯 Rust 面）已真跑；跨平台**运行与真机**面一臂未达
（R-84）；签名与公证面显式 **Unsupported**（R-85）。
