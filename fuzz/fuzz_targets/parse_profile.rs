//! 目标四：CPU Profile 解析（`jpa-parser-profile`，WP-P4-001）。
//!
//! P3 基线 §8.4 明确把 Profile 登记为「本轮不存在、不得外推成已 fuzz 过」的一条，
//! 本文件就是那笔账的还法：collapsed 是本工程里**唯一由用户手工可写**的输入格式
//! （不像 JFR 有二进制结构挡在前面），因此畸形面比前三个目标更宽——
//! `;` 深度不一致、尾列权重写成 `1e999` / `-5` / `2.5` / 空、分号连写成 `main;;leaf`、
//! 只有权重没有帧的裸 `9`、CRLF、非法 UTF-8、单帧几 KB 的超长行都必须落进
//! `PARSE_ISSUE`/`UNPARSED_LINE` 记账而不是 panic（JPA-07-004 §15.4 宽容档、§18.4 不猜语义）。
//!
//! 与前三目标多一臂：本解析器的行为受**调用方声明**影响（`-t` 线程名前缀、
//! profile 类型、权重单位）。声明档与未声明档走的是不同的分支——未声明时首段留在
//! 栈里并记 `UNDECIDED`，声明后首段被剥出栈——只 fuzz 默认档等于把「声明 + 畸形」
//! 的组合面整个放过，而那正是 async-profiler `-t` 产物最容易出问题的地方。
//! 两臂都用同一份字节喂同一个 `jpa_fuzz::drive` 三段协议，预言机口径不因目标改变。
//!
//! 种子含 GD-P12/GD-P13 两份真实 collapsed、POC-05 的 5 份 hand-crafted 变体
//! （hc-04 就是畸形集）、以及截断/非法 UTF-8/超长单行等负例，
//! 逐个来源见 `fuzz/corpus/README.txt`。
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    // 臂一：调用方什么都不声明（§8.4「不得按字段名判定语义」的默认档）。
    jpa_fuzz::drive(&jpa_parser_profile::ProfileParser::new(), data);

    // 臂二：三项声明全开（async-profiler `-t` + CPU 事件 + 样本计数单位）。
    let declared = jpa_parser_profile::ProfileParser::new()
        .with_thread_prefix(true)
        .with_profile_type(jpa_parser_profile::DeclaredProfileType::Cpu)
        .with_weight_unit(jpa_parser_profile::DeclaredWeightUnit::Samples);
    jpa_fuzz::drive(&declared, data);
});
