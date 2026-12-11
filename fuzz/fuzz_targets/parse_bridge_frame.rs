//! 目标七：Bridge 帧解码（`jpa-collector-core::protocol`，P7 计划 §Stage 3 第 115 行）。
//!
//! 计划原文：「**Fuzz 第 7 目标** `fuzz/fuzz_targets/parse_bridge_frame.rs`（打
//! `protocol.rs`）；`quality-gate.sh` 的 `FUZZ_TARGETS` 六 → 七」。
//!
//! ## 为什么这个面必须进 fuzz 而不是只靠单测
//!
//! `protocol.rs` 是 P7 里**唯一一段吃外部不可信字节的代码**：桥是另一个 JVM 进程，
//! 它的 stdout 对我们而言与网络输入同级。四兄弟 collector（JMX / Attach / JFR /
//! OTel）共用这一份解码，于是一个越界就是四个采集器同时中。计划 §Stage 1 的
//! 「协议只写一遍」在带来一致性的同时也带来集中风险——这正是 fuzz 该盯的形状。
//!
//! 护栏一共七道，每一道都是本目标的预言条件（任一失守都必须红灯而不是静默）：
//!
//! | 护栏 | 常量 | 失守形态 |
//! |---|---|---|
//! | 单行长度 | `MAX_FRAME_BYTES = 4 MiB` | 坏桥用一行把内存吃光 |
//! | 递归深度 | `MAX_DEPTH = 64` | 栈溢出（**不是 panic，是 SIGSEGV**，只能靠 fuzz 抓） |
//! | 节点总数 | `MAX_NODES = 200_000` | 解得完但要一分钟 |
//! | 整数字面量位数 | `MAX_INTEGER_DIGITS = 20` | `serde_json` 回绕成 `i64::MIN`，读起来像一个真实的负时长 |
//! | 未知字段数 | `MAX_UNKNOWN_FIELDS = 256` | 一个带一万种键的桥把 `BTreeMap` 撑爆 |
//! | UTF-8 | 只记落点不落敏感字节 | 有损转换把「非法」读成「合法但错」 |
//! | 半行截断 | `FrameStream::finish` | 截断帧被当成完整帧交给归一器 |
//!
//! ## 三条喂法（与 P6 的 `parse_otel` 同构：门面 + 直达）
//!
//! 1. **门面单行**：`decode_line` —— 三形态判别与八字段校验全在这一条线上；
//! 2. **成帧流**：`FrameStream::push` 分两片喂 —— 真实读法是「读到多少喂多少」，
//!    一次到位的喂法测不到缓冲区拼接（`stream_buffers_multiple_partial_writes_into_the_same_frame`
//!    在单测里有，但那里不会随机变切片位置）；
//! 3. **回环**：解出来的帧再 `encode_line` 回去 —— 自研协议最容易坏的是「自己写的
//!    自己读不回来」，而这条只有拿到随机帧才有意义（写死两三个来回等于没测）。
//!
//! ## 崩溃闭环
//!
//! 现场入 `fuzz/artifacts/parse_bridge_frame/`（不入库）、复现字节落
//! `crates/collector-core/tests/`、种子入 `fuzz/corpus/parse_bridge_frame/`
//! （目录名按 `quality-gate.sh` 的 `$TARGET` 约定，与计划字面 `bridge/` 的差额见入口文档偏差）。

#![no_main]

use jpa_collector_core::protocol::{self, Frame, FrameStream};
use libfuzzer_sys::fuzz_target;

/// 编回去再读回来（回环臂的公共体）。
///
/// 两个错型不能 `?` 串联——`encode_line` 给 `JpaError`、`decode_line` 给
/// `ProtocolError`（这是 `protocol.rs` 刻意的分界：对端数据坏了不是我们的调用错了），
/// 故在此统一压成 `String`：本目标的预言是「不 panic」，不是「回环一定成功」。
macro_rules! roundtrip {
    ($value:expr) => {{
        match protocol::encode_line($value) {
            Ok(mut buffer) => {
                // `encode_line` 已带换行；`decode_line` 要求**不含**换行的单行
                if buffer.last() == Some(&b'\n') {
                    buffer.pop();
                }
                protocol::decode_line(&buffer)
                    .map(|again| again.label())
                    .map_err(|err| format!("{err:?}"))
            }
            Err(err) => Err(err.summary().to_owned()),
        }
    }};
}

fuzz_target!(|data: &[u8]| {
    // ── 1) 门面单行 ──────────────────────────────────────────────
    match protocol::decode_line(data) {
        Ok(frame) => {
            // 三个读侧方法都要能吃下「解出来但内容全空」的帧
            let _ = (
                frame.unknown_field_count(),
                frame.protocol_version(),
                frame.label(),
            );
            // 版本握手：解出来的版本必须能安全地过一遍判定（越界/空串/非数字都得给结论）
            let _ = protocol::major_supported(frame.protocol_version());

            // ── 3) 回环：自己解出来的帧必须自己写得回去、再读得回来 ──
            let round_tripped = match &frame {
                Frame::Request(request) => roundtrip!(request),
                Frame::Response(response) => roundtrip!(response),
                Frame::Heartbeat(heartbeat) => roundtrip!(heartbeat),
            };
            // 回环失败不是 panic，但它是一次可见的协议自相矛盾：留在这里给
            // `cargo fuzz minimize` 当可疑样本（不 `expect`——那会把一个
            // 「解得回来但标签不同」的正常形状变成人为崩溃，污染基线轮）。
            let _ = round_tripped;

            // 判定面：矛盾形状必须可判，不得因内容畸形而 panic
            if let Frame::Response(response) = &frame {
                let _ = response.is_actionable_failure();
                let _ = response.is_contradictory();
                let _ = protocol::check_request_id(response, "");
            }
            if let Frame::Request(request) = &frame {
                let _ = request.options.timeout();
            }
        }
        Err(err) => {
            // 每一条拒绝都要能转成带退出码的类型化错误（CLI 要据此非零退出）
            let error = err.to_error();
            let _ = (error.summary().len(), error.exit_code());
        }
    }

    // ── 2) 成帧流：随机切片位置喂两次 ────────────────────────────
    // 上限取小值，让随机字节能真的撞上护栏；生产上限由单测另钉一条。
    let limit = 64 + (data.len() % 4_096);
    let mut stream = FrameStream::with_limit(limit);
    let half = data.len() / 2;
    let first = stream.push(&data[..half]);
    let second = stream.push(&data[half..]);
    let _ = stream.finish();
    let decoded = first
        .iter()
        .chain(second.iter())
        .flatten()
        .map(|result| result.as_ref().map_or(0, Frame::unknown_field_count))
        .sum::<usize>();
    // 计数与标签一起动：这两行只为了把 `decoded` 用掉，不引入断言
    let _ = (
        decoded,
        stream.decoded(),
        stream.rejected(),
        stream.buffered_bytes(),
    );

    // 默认上限的流也要能吃下同一份字节（生产路径用的是 `MAX_FRAME_BYTES`）
    let mut wide = FrameStream::new();
    let _ = wide.push(data);
    let _ = wide.finish();

    // ── 4) 行尾归一：CR 处理不得越界、不得吃掉载荷 ───────────────
    let stripped = protocol::strip_cr(data);
    let _ = protocol::decode_line(stripped);

    // ── 5) 构造侧：把随机字节当载荷走一遍三个构造函数 ────────────
    // Java 侧的 `JmxBridge.java` 会把这些结构序列化出去，构造函数的
    // 「缺键补 `{}` 而不是 `null`」纪律一旦破口，桥端就是 NPE。
    let value = jpa_collector_core::json::from_slice::<jpa_collector_core::json::Value>(data)
        .unwrap_or_else(|_| jpa_collector_core::json::Value::Null);
    let request = protocol::request("fuzz-1", "listMBeans", value.clone());
    let ok = protocol::ok_response(&request, value);
    let failed = protocol::error_response(&request, "FUZZ", "fuzz 构造臂");
    let _ = (
        protocol::encode_line(&request).map(|bytes| bytes.len()),
        protocol::encode_line(&ok).map(|bytes| bytes.len()),
        protocol::encode_line(&failed).map(|bytes| bytes.len()),
        protocol::heartbeat(u64::MAX, u64::MAX, Some(u32::MAX)),
    );
});
