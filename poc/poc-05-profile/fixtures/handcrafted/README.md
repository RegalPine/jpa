# 手工构造 collapsed 变体（JPA-09-004 §8.2 输入来源第 3 项）

本机没有 async-profiler 二进制也没有网络，§8.2 第一臂只能 NOT_RUN。这批文件的作用是
**把 §8.3 的 12 个解析面里「真实产物才能证明的那几项」拆成两半**：

- 统一模型**能不能表达**这个概念 —— 这批文件能证；
- 真实采集器**是不是这样填**这个概念 —— 这批文件不能证，只能在报告里记 NOT_RUN。

## marker 约定是本项目的，不是 async-profiler 的

| marker | 判定结果 | 依据 |
|---|---|---|
| `inline.` 前缀 | `MethodFrame` + `RecoveredInlineFrame` | 本项目约定，用于验证 §8.5-5 的可区分性 |
| `native.` 前缀 | `NativeFrame` + `ObservedMachineFrame` | 本项目约定 |
| `kernel.` / `[kernel.kallsyms]` | `KernelFrame` | 内核符号形态 |
| `Java_` 前缀 | `NativeFrame` | **async-profiler 真实会出现**：JNI 导出符号命名规则 |
| `::` / `(args)` | `NativeFrame` | **async-profiler 真实会出现**：C++ 签名 |
| `[unknown]` `[unknown_Java]` `[not_walkable]` `[break_stack]` `[missing]` | `UnknownFrame` + 栈 `UnwindFailed` | **async-profiler 真实会出现**的栈展开失败标记 |
| 点分 `a.b.C.method` | `MethodFrame` + **`InferredFrame`** | 命名习惯启发，故身份不可采纳 |

也就是说：`inline.` / `native.` 两个前缀属于「模型能力验证」，`Java_` / C++ 签名 /
`[unknown]` 三类属于「已核对的真实形态」。报告 §限制 里必须保留这条区分，不得笼统
写成「已验证 async-profiler 兼容」。

## 文件清单

| 文件 | 验证目标 |
|---|---|
| `hc-01-inline-native.collapsed` | §8.3 第 10/11/12 项：inline / native / kernel / JNI 四种形态同栈共存 |
| `hc-02-truncated-unwalkable.collapsed` | §8.5-6：栈截断与无法走栈必须留原因、留原文 |
| `hc-03-thread-and-timestamp.collapsed` | §8.3 第 7 项：`-t` 线程前缀与 `-d` 时间戳的启发式识别（只配 `Mapped`） |
| `hc-04-malformed.collapsed` | 降级而非失败：缺权重/非数字/负数/空帧/超长栈逐类计数 |
| `hc-05-wall-clock.collapsed` | §8.5-4：wall 与 CPU 的权重不可相加（单位 ms vs count） |
