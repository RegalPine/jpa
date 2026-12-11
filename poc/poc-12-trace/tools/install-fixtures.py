#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""把 POC-12 的 OTLP 产物入账为 Golden Dataset 样本（GD-P25 起）。

为什么要脚本而不手抄：五件样本的 `size_bytes` / `sha256` 必须与落库文件逐字节一致，
手抄一个 hex 就足以让 A 类校验永久红着（且失败原因看起来像「文件被改」而非「登记错」）。
本脚本**只**自动采集这两项文件事实；`expected` 的每一个数字都是从
`tests/fixtures/scripts/otlp-census.py` 与 `poc/reports/data/POC-12-console.txt`
**人工核对后写死在本文件里的字面量**，绝不在运行时回读清单器 —— 否则样本登记
就成了「用算出它的工具证明自己」，正是 R-23 / PD-24 禁止的形态。

用法：poc/poc-12-trace/tools/install-fixtures.py [--check]
      --check 只比对已入库件与 POC 原件的 sha，不写文件。
"""
import hashlib
import io
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
SRC = os.path.join(REPO, "poc", "poc-12-trace", "fixtures", "otlp")
DST = os.path.join(REPO, "tests", "fixtures", "trace")
CENSUS = os.path.join(REPO, "tests", "fixtures", "scripts", "otlp-census.py")

# --- 共用背景（采集事实，来自 poc/poc-12-trace/fixtures/meta.txt）-----------
PROVENANCE = """\
source: self-generated
source_program: poc/poc-12-trace/java/TraceWorkload.java + Otel.java（相对仓库根）
source_upstream: null
generated_at: "2026-12-03T13:21:14+08:00"   # 取产物文件 mtime（stat 实测），非手填
jdk_version: "21.0.13.1"                    # meta.txt: openjdk version "21.0.13.1" 2026-11-17 LTS
jdk_distribution: Temurin
jvm_impl: HotSpot
jvm_bits: 64
release: 21
os_name: "Darwin"
os_version: "26.7.3"                        # 入账当次 sw_vers；meta.txt 只落了内核 host=Darwin 25.6.0（=uname -r）
os_arch: aarch64
cpu_model: "Apple M1"                        # sysctl machdep.cpu.brand_string 实测
physical_cores: 8                            # meta.txt cpus=8 = hw.physicalcpu
container: false
collector: self-exported-otlp
collector_version: "OTLP-1.1（opentelemetry-proto v1 字段号）"
collect_command: |
  # 完整采集脚本（真实 JVM、真实线程名、真实时间戳；零第三方依赖）：
  bash poc/poc-12-trace/java/collect.sh --rounds 6
  # 应用启动行（JFR 用从 profile.jfc 派生、锁事件阈值压到 0 的 poc-12.jfc）：
  java -Xmx192m \\
    -XX:StartFlightRecording=settings=poc-12.jfc,filename=poc-12.jfr,name=poc12 \\
    -Xlog:gc*,safepoint:file=gc.log:time,uptime,level,tags \\
    -cp classes TraceWorkload <otlp 输出目录> 6
jvm_args: [-Xmx192m, -XX:StartFlightRecording, -Xlog:gc*,safepoint]
sampling_settings: "poc-12.jfc（derived-from profile.jfc，阈值归零项 39）"
duration_s: 6
compression: none
external: false
location: null
license: self-generated
license_text: 由本项目自研负载与自研导出器产生，权利归本项目。
sanitised: true
sanitise_rules:
  - "不含用户名/主目录/token/IP：`grep -c '/Users/'` 实测 0；文件内字符串全为项目自拟（com.acme.* / poc-12-trace-app / jpa-poc-12-instance）"
  - "Resource 的 process.pid 是采集当次的真实 pid（环境事实，非个人信息）；消费方不得据其断言任何跨轮稳定性"
  - "线程名（http-worker-N / biz-pool-N / virtual-thread-task-N / aqs-holder-N …）由负载程序自拟，非真实业务命名"
contains_personal_data: false
redistributable: true
reviewed: false
"""

# 五件样本的锚点。每个数字都是**人工从两份独立证据核对后写死**的字面量：
# 证据 A = tests/fixtures/scripts/otlp-census.py（夹具侧独立清单器）
# 证据 B = poc/reports/data/POC-12-console.txt §15.3/§15.4（被测侧判定表）
# 两证据的 span_count / trace_id_count / root / orphan / 无线程名 / 事件 / 链接必须同值。
COMMON_MAIN = [
    ("span_count", "==", 180, "导出 Span 总数（应用自述 exported=180，真值 total=186 − dropped=6）"),
    ("trace_id_count", "==", 96, "不同 traceId 数，与 console §15.3 第 1 行「180 Span / 96 Trace」同值"),
    ("unique_span_id_count", "==", 180, "spanId 全局唯一 —— 与 duplicate 互补，两行一起才封住「重号被当两条」"),
    ("duplicate_span_id_count", "==", 0, "无重复 spanId（重复会让 Trace 树出现同 id 双节点）"),
    ("root_span_count", "==", 90, "根 Span 数：非根 90 = 可直连 84 + 悬空 6，与 S1 分母闭合式同一条"),
    ("orphan_parent_span_count", "==", 6, "父 Span 被真值侧故意丢弃后呈悬空父的条数 —— C5「缺失不伪造」的载体"),
    ("self_parent_span_count", "==", 0, "无自环父（parentSpanId == spanId）"),
    ("span_without_thread_name_count", "==", 6, "无 jpa.thread 属性的 Span 数（S2「名字属性缺失」同一批）"),
    ("span_without_thread_id_count", "==", 0, "jpa.tid 全量存在：缺名字但带 tid 的 6 条正是 S2 的 tid 反查臂"),
    ("span_event_count", "==", 12, "Span Event 总数（12 条插桩事件分布在 6 个 Span 上，S3 证据 A 的分母）"),
    ("explicit_link_count", "==", 6, "OTLP Span.links[] 显式链接数（= span_link_count，同值两名）"),
    ("missing_required_field_span_count", "==", 0, "traceId/spanId 无一缺失：主件必须整份可读"),
    ("invalid_id_length_span_count", "==", 0, "id 长度全合法（16 B / 8 B）"),
    ("zero_start_time_span_count", "==", 0, "无零起始时间：真实时间戳，不是没写"),
    ("end_before_start_span_count", "==", 0, "无区间倒置"),
    ("unsupported_span_kind_span_count", "==", 0, "kind 全在 1..5 内（未识别值不得回落零值）"),
    ("status_error_span_count", "==", 0, "主件无 ERROR 状态位（负样本件才有语义）"),
    ("resource_spans_count", "==", 1, "单 resourceSpans —— 一份 OTLP 只对应一台 JVM"),
    ("scope_spans_count", "==", 1, "单 instrumentationScope（jpa-poc-12）"),
    ("resource_has_jvm_instance_id", "==", "false", "Resource 只有 service.instance.id，没有 jvm.instance.id ⇒ GD-P20 的同名断言必须在真件上继续成立"),
]
PB_ONLY = [
    ("bytes_style_id_span_count", "==", 180, "protobuf 臂的 id 是定长 bytes（不是 hex、不是 base64 字符串）"),
    ("hex_style_id_span_count", "==", 0, "JSON 臂才可能出现的 hex 风格在此必须为 0"),
    ("base64_style_id_span_count", "==", 0, "同上：bytes 与 base64 是两个分支，不得互相顶替"),
]
JSON_BASE64 = [
    ("base64_style_id_span_count", "==", 180, "规范 JSON 映射：traceId/spanId 是 base64 字符串"),
    ("hex_style_id_span_count", "==", 0, "GD-P20 用的是 hex 风格（8 条全 hex）；真件走规范 base64，两形必须分开计"),
    ("bytes_style_id_span_count", "==", 0, "JSON 臂不存在 bytes 分支"),
]
# 主三件（GD-P25/26/28）必须零未知字段：一旦导出器或上游 proto 漂移，这里先红。
UNKNOWN_MAIN = [
    ("unknown_field_count", "==", 0, "主件无未知字段 ⇒ 读出的全是已定义字段，与 GD-P29 的 722 成对"),
]
# span 三元组集合摘要（census span_id_set_sha）把「180 条 (traceId,spanId,parentSpanId)
# 完全同集」钉成一个字面量：四件主臂同值，是跨编码/跨变体一致性的**唯一逐条证据**
# ——上面那些计数只能证总量相等，证不了是同一些 Span。
SHA_MAIN = [
    ("span_id_set_sha", "==", "'" + "4cad6d4a85118f4a" + "'",
     "三件主臂 + GD-P29 共 4 件同值：编码/变体/未知字段注入都没改变 Span 集合"),
]
DIGEST = "4cad6d4a85118f4a"

SAMPLES = [
    {
        "id": "GD-P25",
        "src": "otlp-trace.json",
        "dir": "GD-P25-jdk21-otlp-json-spans",
        "raw": "otlp-trace.json",
        "scenario": "otlp-json-spans",
        "format": "OTLP/JSON 1.1（proto3 JSON 映射：id 为 base64、64 位整数为字符串、枚举为名字）",
        "title": "OTLP/JSON 主件（POC-12 同窗共采的规范编码臂）",
        "extra": JSON_BASE64 + UNKNOWN_MAIN + SHA_MAIN,
        "unknown": 0,
        "quality": "VERIFIED",
        "features": [
            "6 轮请求 × 8 类组件（HTTP Server/Client、ThreadPoolExecutor、CompletableFuture、ForkJoinPool、DB 模拟、消息模拟、虚拟线程任务）",
            "含池复用负例：同一 worker 先后服务两个 traceId（C3 的载体）",
            "6 条 Span 的父在真值侧被丢弃 ⇒ 悬空父 6（C5 的载体）",
            "6 条无 jpa.thread 属性但带 jpa.tid（S2 的 tid 反查臂）",
        ],
        "notes": """\
为何入账：`JPA-04-009 §15.2` 与 P6 计划 0.5 要求「两编码各一件」。本件是 JSON 臂，
GD-P26 是同一次运行的 protobuf 臂 —— **两件的 Span 集合必须逐条相同**，这是跨编码
一致性的锚点，也是 `parser-otel` 的 json.rs / wire.rs 共用一套语义的证明。
集合级证据：两件的 span 三元组摘要（census 的 `span_id_set_sha`）实测同为
`{digest}`，即 180 条 (traceId, spanId, parentSpanId) 完全同集。
时间轴：与 GD-001/002/003 不同源（本批是 POC-12 自己的 JFR + jstack 窗口），
跨来源关联的逐数字锚点见 `tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml`。
""",
    },
    {
        "id": "GD-P26",
        "src": "otlp-trace.pb",
        "dir": "GD-P26-jdk21-otlp-pb-spans",
        "raw": "otlp-trace.pb",
        "scenario": "otlp-protobuf-spans",
        "format": "OTLP/Protobuf 1.1（trace.proto 字段号：attributes=9 / events=11 / links=13 / status=15）",
        "title": "OTLP/Protobuf 主件（与 GD-P25 同一世界的二进制编码）",
        "extra": PB_ONLY + UNKNOWN_MAIN + SHA_MAIN,
        "unknown": 0,
        "quality": "VERIFIED",
        "features": [
            "与 GD-P25 同一次运行的两份输出：Span 集合摘要相同（4cad6d4a85118f4a）",
            "trace.proto v1 字段号：attributes=9 / events=11 / links=13 / status=15 / parent_span_id=4",
            "traceId / spanId / parentSpanId 为定长 bytes（16 B / 8 B），非 hex 字符串",
            "首轮此件编码非规范（attributes 误写 14），已修导出器并重采 ⇒ D-98",
        ],
        "notes": """\
字段号史（必须留在登记里）：**首轮入库件是错的** —— 自产导出器把 Span 写成
`attributes=14 / events=9 / links=11 / status=13（Status.code=2）`，而 Rust 解码器与
Python 交叉器共用同一张错表，`protoc --decode_raw` 又不带 schema，于是首轮
「三臂交叉」全绿却接不住错位（任何真实 OTLP 消费者读它会得到「180 条无属性
Span」）。已按 `trace.proto` 修四处并重采重跑 ⇒ 入口文档 **D-98 / PD-24 / R-63**。
反证锚点：`poc/poc-12-trace/tests/otlp_field_table.rs` 手工按规范号码拼字节钉
9/11/13/15，并断言旧号码 14/13 必被判 unknown 而不是被读成属性/状态。
""",
    },
    {
        "id": "GD-P27",
        "src": "otlp-negative.json",
        "dir": "GD-P27-otlp-negative-samples",
        "raw": "otlp-negative.json",
        "scenario": "otlp-negative-samples",
        "format": "OTLP/JSON 1.1（刻意坏样本集：非法 base64 id / 重复 spanId / 缺时间戳 / 未识别枚举）",
        "title": "OTLP 负样本集（解析侧「不伪造、不误读成零值」的载体）",
        "features": [
            "非法 base64 traceId（1 条）：逐条拒收，其余照常解出",
            "重复 spanId（2 条同 id）：duplicate_span_id_count=1",
            "缺 startTimeUnixNano / endTimeUnixNano（3 条）：缺失不得默认 0、不得判倒置",
            "未识别 Span kind 值（3 条）：必须落 Unknown，禁回落零值",
            "未知 JSON 成员 3 处：保留计数而不是静默丢弃",
        ],
        "extra": [
            ("span_count", "==", 3, "文件里写了 3 条 Span；解码侧拒收 1 条（`#0 bad-trace-id`）后保留 2 条"),
            ("trace_id_count", "==", 1, "三条共用一个 traceId：坏 id 那条被拒后不影响其余归属"),
            ("unique_span_id_count", "==", 1, "去重后只剩 1 个 spanId —— 重复是本件的刻意事实，不是缺陷"),
            ("duplicate_span_id_count", "==", 1, "重复 spanId 条数（与 GD-P25/P26 的 0 形成对照）"),
            ("invalid_id_length_span_count", "==", 1, "非法 id 长度 1 条：解码侧必须逐条拒收而不是整份失败"),
            ("missing_required_field_span_count", "==", 3, "三条各有必需字段缺失（时间戳/父链），按内在事实计数"),
            ("zero_start_time_span_count", "==", 3, "全部没有 startTimeUnixNano —— 「缺失」不得被读成 0"),
            ("unsupported_span_kind_span_count", "==", 3, "kind 取未识别值：必须落 Unknown，禁回落零值"),
            ("span_without_thread_name_count", "==", 3, "负样本不带线程身份，跨域关联侧必须保持 unlinked"),
            ("span_without_thread_id_count", "==", 3, "同上，tid 也缺"),
            ("root_span_count", "==", 3, "无父链信息 → 三条都呈根；不得为凑树形合成父子"),
            ("orphan_parent_span_count", "==", 0, "本件没有「父存在与否」信息，与 GD-P25 的悬空 6 是两种不同负例"),
            ("self_parent_span_count", "==", 0, "无自环父 —— 缺父链时不得被填成自己指自己"),
            ("end_before_start_span_count", "==", 0, "缺时间戳是「缺失」，不得被读成区间倒置"),
            ("span_event_count", "==", 0, "无 Span Event ⇒ 方法插桩关联臂（S3 证据 A）在本件上必须整体降级"),
            ("status_error_span_count", "==", 0, "未识别的是 kind 而不是 status；两者不得互相顶替计数"),
            ("base64_style_id_span_count", "==", 2, "3 条里 2 条 id 是合法 base64，1 条非法（正是被拒的那条）"),
            ("hex_style_id_span_count", "==", 0, "非法那条不是 hex 风格，而是长度不合法的 base64"),
            ("bytes_style_id_span_count", "==", 0, "JSON 臂无 bytes 分支"),
            ("unknown_field_count", "==", 3, "JSON 侧未知成员 3 处：保留计数而不是丢弃"),
            ("resource_spans_count", "==", 1, "单 resourceSpans"),
            ("scope_spans_count", "==", 1, "单 scopeSpans"),
            ("resource_has_jvm_instance_id", "==", "false", "Resource 不含 jvm.instance.id，与主件口径一致"),
            ("span_id_set_sha", "==", "'2087011eaba5a743'", "负样本自己的摘要，与主件的 4cad… 必须不同：两批内容不得混为一谈"),
        ],
        "unknown": 3,
        "quality": "VERIFIED",
    },
    {
        "id": "GD-P28",
        "src": "otlp-trace-numeric.json",
        "dir": "GD-P28-jdk21-otlp-json-numeric-enum",
        "raw": "otlp-trace-numeric.json",
        "scenario": "otlp-json-numeric-enum",
        "format": "OTLP/JSON 1.1（枚举用整数、64 位整数用字符串的变体）",
        "title": "OTLP/JSON 数值枚举臂（与 GD-P25 同世界，验枚举名↔整数双向无损）",
        "extra": JSON_BASE64 + UNKNOWN_MAIN + SHA_MAIN,
        "unknown": 0,
        "quality": "VERIFIED",
        "features": [
            "span.kind 用整数（1..5）而非枚举名",
            "start/end UnixNano 用字符串形式的 64 位整数",
            "与 GD-P25 集合摘要同为 4cad6d4a85118f4a",
        ],
        "notes": """\
为何单独一件：proto3 JSON 允许枚举写名字也允许写整数，64 位整数必须写字符串。
只有一臂的话，「枚举名解析」与「整数解析」哪条坏了都看不出来。本件与 GD-P25 的
Span 集合摘要同为 `{digest}`，两件事一起成立才算无损：
① 同一条 Span 在两个臂上得到同一组 (traceId, spanId, parentSpanId)；
② 整数值没有被当成字符串、字符串时间戳没有被截成 32 位。
""",
    },
    {
        "id": "GD-P29",
        "src": "otlp-trace-unknown.pb",
        "dir": "GD-P29-jdk21-otlp-pb-unknown-fields",
        "raw": "otlp-trace-unknown.pb",
        "scenario": "otlp-protobuf-unknown-fields",
        "format": "OTLP/Protobuf 1.1（每条 Span 注入未知字段 200/201/202/203，容器层注入 100）",
        "title": "OTLP/Protobuf 未知字段臂（未知字段保留与计数上报的锚点）",
        "extra": PB_ONLY + [("span_id_set_sha", "==", "'4cad6d4a85118f4a'",
                             "注入未知字段后 Span 集合不变：未知字段既没被误读成零值，也没让规范字段丢失")],
        "unknown": 722,
        "quality": "VERIFIED",
        "features": [
            "每条 Span 注入未知字段 200/201/202/203（4 × 180 = 720）",
            "容器层 resourceSpans / scopeSpans 各注入未知字段 100（+2 = 722）",
            "除 unknown 外全部锚点与 GD-P26 逐字相同",
        ],
        "notes": """\
未知字段口径（逐数核对，不得笼统写「若干」）：180 条 Span × 4 个注入位 = 720，
容器层（resourceSpans / scopeSpans）另注入 2 = **722**。三份独立证据同值：
① `otlp-census.py` 的 unknown_field_count = 722；
② `protoc 35.1 --decode_raw` 数 `200/201/202` 各 180 = 540、`203` 180、外层 100 两处 = 722；
③ `poc/poc-12-trace` 的 Rust 解码器：Span 级 720 + 外层 2 = 722。
除未知数之外的全部锚点与 GD-P26 **逐字相同**（span_id_set_sha 同为 `{digest}`）——
未知字段既没被误读成零值，也没让任何规范字段丢失。这是 `JPA-03-009 §18.2` 第 3 条
「未知字段保留」在夹具侧的可检形式。
""",
    },
]


def sha_of(path):
    return hashlib.sha256(io.open(path, "rb").read()).hexdigest()


def census(path):
    out = subprocess.run([sys.executable, CENSUS, path], capture_output=True, text=True)
    if out.returncode != 0:
        raise SystemExit("census 失败 %s: %s" % (path, out.stderr.strip()))
    return dict(kv.split("|", 1) for kv in out.stdout.strip().split("\n") if "|" in kv)


def render(s, raw_path):
    size = os.path.getsize(raw_path)
    digest = sha_of(raw_path)
    rows = (s.get("extra") if "extra" in s and s["id"] == "GD-P27" else
            COMMON_MAIN + s.get("extra", []))
    unknown = s.get("unknown", 0)
    lines = []
    lines.append("# %s —— %s" % (s["id"], s["title"]))
    lines.append("# 字段依据：JPA-09-003 §10.3（7 项）+ JPA-08-004 §5.2（10 项）。")
    lines.append("# 由 poc/poc-12-trace/tools/install-fixtures.py 落库；expected 的数字是**写死的字面量**，")
    lines.append("# 不在运行时回读任何解码器（R-23 / PD-24：登记不得用算出它的工具自证）。")
    lines.append("")
    lines.append("id: %s" % s["id"])
    lines.append("version: 1")
    lines.append("type: DS-TRACE")
    lines.append("scenario: %s" % s["scenario"])
    lines.append("used_by: [POC-12, WP-P6-009, P6 验收]")
    lines.append("")
    lines.append(PROVENANCE.rstrip())
    lines.append("")
    lines.append("# --- 文件事实 ---------------------------------------------------------")
    lines.append("file: raw/%s" % s["raw"])
    lines.append("size_bytes: %d" % size)
    lines.append('sha256: "%s"' % digest)
    lines.append("record_count: %d" % (3 if s["id"] == "GD-P27" else 180))
    lines.append('format: "%s"' % s["format"])
    lines.append("structure_features:")
    for feat in s.get("features", []):
        lines.append('  - "%s"' % feat)
    if s["id"] != "GD-P27":
        lines.append('  - "span 三元组集合摘要（census span_id_set_sha）= %s" % DIGEST')
        if s["id"] == "GD-P29":
            lines.append('  - "未知字段数 = 722（与 GD-P25/26/28 的 0 形成 0/722 对照）"')
        else:
            lines.append('  - "未知字段数 = %d（与 GD-P29 的 722 形成 0/722 对照）" % unknown')
    else:
        lines.append('  - "负样本不追求业务覆盖：只验证解析侧的四条不伪造纪律"')
    lines.append("")
    lines.append("# --- 数据质量 ---------------------------------------------------------")
    q = s.get("quality") or "VERIFIED"
    lines.append("quality: %s            # 脚本断言全通过（A 类由 otlp-census.py 独立算出），但未经第二人复核 ⇒ 不标 GOLDEN" % q)
    lines.append("verified_by: scripts/verify.sh + scripts/otlp-census.py")
    lines.append("reviewed: false")
    lines.append("")
    lines.append("# --- 预期结果（每条都是文件内在事实，单文件即可算出）------------------")
    lines.append("expected:")
    for name, op, want, why in rows:
        lines.append('  - "%s %s %s"   # %s' % (name, op, want, why))
    lines.append("")
    lines.append("notes: |")
    body = (s.get("notes") or "").format(digest=DIGEST)
    if not body:
        body = ("负样本集的主要价值是让「不伪造 / 不误读成零值 / 逐条拒收而不是整份失败」\n"
                "三条纪律有可执行的载体，而不是只在真实数据里碰运气。它同时是 §16.4\n"
                "「歧义宁可判不识别」的输入面：把本件喂进 parser-thread-dump 检测器必须仍判不匹配。\n")
    for ln in body.rstrip().split("\n"):
        lines.append("  " + ln if ln else "")
    lines.append("")
    return "\n".join(lines) + "\n"


def main():
    check = "--check" in sys.argv
    for s in SAMPLES:
        src = os.path.join(SRC, s["src"])
        d = os.path.join(DST, s["dir"])
        raw = os.path.join(d, "raw", s["raw"])
        if check:
            print("%s %s -> %s" % (s["id"], sha_of(src)[:16],
                                   sha_of(raw)[:16] if os.path.exists(raw) else "MISSING"))
            continue
        os.makedirs(os.path.join(d, "raw"), exist_ok=True)
        with open(src, "rb") as fi, open(raw, "wb") as fo:
            fo.write(fi.read())
        text = render(s, raw)
        io.open(os.path.join(d, "meta.yaml"), "w", encoding="utf-8").write(text)
        print("写入 %s/meta.yaml（size=%d sha=%s）" % (s["dir"], os.path.getsize(raw), sha_of(raw)[:16]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
