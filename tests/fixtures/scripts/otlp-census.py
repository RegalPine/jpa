#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""OTLP Trace 夹具独立清单器（GD-P20 / GD-P25~GD-P30 的期望值来源）。

为什么必须存在：`tests/fixtures/trace/*` 的 span 数 / 孤儿父 / 缺线程名数
不能由 `parser-otel`（Stage 3 才建档，且是**被测对象**）自己报数后回填成期望值
——那是 R-23 / R-45 反复钉过的同源自证。本脚本零第三方依赖，只用标准库重做一遍
OTLP 结构（JSON 与 protobuf wire 两条独立通道），输出的 `name|value` 词表由
`tests/fixtures/scripts/verify.sh` 的 `compute_metrics` DS-TRACE 分支直接消费，
并作为 `tests/golden/trace/*.yaml` 的逐数字锚点来源。

与 POC-12 三臂对照的关系：POC-12 报告里的 `span_set_sha=ca0cd4b35279a858` 是
**Rust 实现**的规范化摘要（Rust × protoc × Python 三方逐数一致的是计数与集合，
不是摘要字节）。本脚本另出自名 `span_id_set_sha`，只作自一致性用途，
不得与报告里那个摘要混用同名同值。

用法：
    otlp-census.py <file.json|file.pb> [--json]
    otlp-census.py <file.json|file.pb> --tid-rows <jstack-l-1.txt> [jstack-l-2.txt ...]

第二种用法是为 golden 的**行级**清单服务的：`correlation_inputs` 那组计数只说明
「推断侧有 6 条」，不说明「是哪 6 条、反查落到哪个线程名」。少了这条通道，行级清单
就只能靠人工从 Span 名拟出来——GD-P25 首版正是这么错的（⇒ D-99）。该模式把 OTLP
侧的 `jpa.tid` 与 jstack -l 侧的 `"name" #N` 两个来源做一次交叉，产出可复算的行表。
"""
import base64
import binascii
import hashlib
import json
import re
import sys

MAX_DEPTH = 64
MAX_LEN = 16 * 1024 * 1024

# --- OTLP Trace 字段号表（来源：opentelemetry-proto trace.proto / common.proto）---
# 只列本轮夹具实际出现的层级；未列字段号一律计入 unknown_field_count 并保留跳过。
F_REQUEST = {1: "resourceSpans"}
F_RESOURCE_SPANS = {1: "resource", 2: "scopeSpans", 3: "schemaUrl"}
F_RESOURCE = {1: "attributes", 2: "droppedAttributesCount"}
F_SCOPE_SPANS = {1: "scope", 2: "spans", 3: "schemaUrl"}
F_SCOPE = {1: "name", 2: "version", 3: "attributes", 4: "droppedAttributesCount"}
# --- opentelemetry-proto trace.proto v1.x 的权威定义（与本仓库自产导出器无关）---
# 字段号逐个比对官方 proto，**不得从被测实现回读**：POC-12 首轮就踩过
# 「导出器与解码器共用一张错的表」——Span.attributes 写成 14、events 写成 9、
# links 写成 11、status 写成 13，而 `protoc --decode_raw` 只按号码转写、不带 schema，
# 根本接不住这类错。详见 POC-12 报告的口径更正与 P6 入口文档的纪律偏差。
F_SPAN = {
    1: "traceId", 2: "spanId", 3: "traceState", 4: "parentSpanId", 5: "name",
    6: "kind", 7: "startTimeUnixNano", 8: "endTimeUnixNano", 9: "attributes",
    10: "droppedAttributesCount", 11: "events", 12: "droppedEventsCount",
    13: "links", 14: "droppedLinksCount", 15: "status", 16: "flags",
}
# Span.Event：time_unix_nano = 1，name = 2（顺序容易记反，错一帧则 name 被读成定长 8）
F_SPAN_EVENT = {1: "timeUnixNano", 2: "name", 3: "attributes", 4: "droppedAttributesCount"}
F_SPAN_LINK = {1: "traceId", 2: "spanId", 3: "traceState", 4: "attributes",
               5: "droppedAttributesCount", 6: "flags"}
F_KEY_VALUE = {1: "key", 2: "value"}
F_ANY_VALUE = {1: "stringValue", 2: "boolValue", 3: "intValue", 4: "doubleValue",
               5: "arrayValue", 6: "kvlistValue", 7: "bytesValue"}
F_ARRAY = {1: "values"}
F_KVLIST = {1: "values"}
F_STATUS = {2: "message", 3: "code"}
SPAN_KIND_NAMES = {"SPAN_KIND_UNSPECIFIED": 0, "SPAN_KIND_INTERNAL": 1,
                   "SPAN_KIND_SERVER": 2, "SPAN_KIND_CLIENT": 3,
                   "SPAN_KIND_PRODUCER": 4, "SPAN_KIND_CONSUMER": 5}
STATUS_CODE_NAMES = {"STATUS_CODE_UNSET": 0, "STATUS_CODE_OK": 1, "STATUS_CODE_ERROR": 2}

# 线程身份属性键：GD-P20 用官方语义约定名，POC-12 自产导出器用 `jpa.*`。
# 两条都在口径内，否则同一份清单器对两批夹具会给出不可比的数。
THREAD_NAME_KEYS = ("thread.name", "jpa.thread")
THREAD_ID_KEYS = ("thread.id", "jpa.tid")


class DecodeError(Exception):
    pass


# ---------------------------------------------------------------- protobuf wire
def _varint(buf, i):
    shift = 0
    val = 0
    while True:
        if i >= len(buf):
            raise DecodeError("unexpected eof in varint")
        b = buf[i]
        i += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            return val, i
        shift += 7
        if shift > 63:
            raise DecodeError("malformed varint")


def _tag(buf, i):
    raw, i = _varint(buf, i)
    return raw >> 3, raw & 0x07, i


def _fields(buf, depth=0):
    """返回 [(field_no, wire_type, value)]；未知字段号与未知 wire type 一律保留。"""
    if depth > MAX_DEPTH:
        raise DecodeError("nesting too deep")
    out = []
    i = 0
    while i < len(buf):
        num, wt, i = _tag(buf, i)
        if wt == 0:
            v, i = _varint(buf, i)
            out.append((num, wt, v))
        elif wt == 1:
            if i + 8 > len(buf):
                raise DecodeError("unexpected eof in fixed64")
            out.append((num, wt, buf[i:i + 8]))
            i += 8
        elif wt == 5:
            if i + 4 > len(buf):
                raise DecodeError("unexpected eof in fixed32")
            out.append((num, wt, buf[i:i + 4]))
            i += 4
        elif wt == 2:
            ln, i = _varint(buf, i)
            if ln > MAX_LEN or i + ln > len(buf):
                raise DecodeError("length %d out of bounds" % ln)
            out.append((num, wt, buf[i:i + ln]))
            i += ln
        else:
            # wire type 3/4/6（group / 保留）：不可解码，但**必须被计上**——
            # 静默丢弃会让「读不懂」伪装成「没有未知字段」。
            out.append((num, wt, None))
            raise DecodeError("unsupported wire type %d at field %d" % (wt, num))
    return out


def _sub(buf, table, depth):
    """解一段嵌套消息，返回 (已知字段字典, 未知字段数)。"""
    known = {}
    unknown = 0
    for num, wt, val in _fields(buf, depth):
        name = table.get(num)
        if name is None:
            unknown += 1
            continue
        known.setdefault(name, []).append((wt, val))
    return known, unknown


def _first(known, name):
    vs = known.get(name)
    return None if not vs else vs[-1][1]


def _pb_text(known, name):
    v = _first(known, name)
    return "" if v is None else v.decode("utf-8", "replace")


def _pb_varint(known, name):
    v = _first(known, name)
    if v is None:
        return None
    return v if isinstance(v, int) else int.from_bytes(v, "little")


def _pb_ids(known, name, size):
    v = _first(known, name)
    if v is None:
        return None, "absent"
    if not isinstance(v, bytes) or len(v) != size:
        return (v.hex() if isinstance(v, bytes) else ""), "invalid"
    return v.hex(), "bytes"


def _pb_keyvalue(buf, depth):
    """解**一条** KeyValue（OTLP 的 `repeated KeyValue attributes` 是内联重复，
    不是 AttributeArray 包裹；把重复字段误当成容器会整片丢属性）。"""
    kv, unknown = _sub(buf, F_KEY_VALUE, depth)
    key = _pb_text(kv, "key")
    av = _first(kv, "value")
    kind = "none"
    # 第三个返回值是「可直接相比的文本形态」：intValue 转十进制、stringValue 原文，
    # 其余类型给空串。只有键名不够用——tid 反查要的是 `43` 这个数字本身，而 jstack
    # 的 `#43` 与属性里的 `43` 必须在同一文本口径上才可比。
    text = ""
    if av is not None:
        av_known, u2 = _sub(av, F_ANY_VALUE, depth + 1)
        unknown += u2
        for nm in F_ANY_VALUE.values():
            if nm in av_known:
                kind = nm
                if nm == "intValue":
                    iv = _pb_varint(av_known, nm)
                    text = "" if iv is None else str(iv)
                elif nm == "stringValue":
                    text = _pb_text(av_known, nm)
                break
    return key, kind, text, unknown


def decode_protobuf(raw):
    """ExportTraceServiceRequest → 归一化 span 列表 + 文档级信息。"""
    top, unk_root = _sub(raw, F_REQUEST, 0)
    spans = []
    res_keys = []
    unknown = unk_root
    scope_count = 0
    resource_count = 0
    for _, val in top.get("resourceSpans", []):
        rs, u = _sub(val, F_RESOURCE_SPANS, 1)
        unknown += u
        resource_count += 1
        rv = _first(rs, "resource")
        if rv is not None:
            rk, u2 = _sub(rv, F_RESOURCE, 2)
            unknown += u2
            for _, av in rk.get("attributes", []):
                if av is None:
                    unknown += 1
                    continue
                key, _, _, u3 = _pb_keyvalue(av, 3)
                unknown += u3
                res_keys.append(key)
        # repeated scopeSpans 逐个解：_first 只取最后一个，多 scope 文档会少计
        # span（POC-12 是单 scope，但口径不能按夹具特例写）。
        for _, ss in rs.get("scopeSpans", []):
            if ss is None:
                unknown += 1
                continue
            ssk, u = _sub(ss, F_SCOPE_SPANS, 2)
            unknown += u
            scope_count += 1
            for _, sp in ssk.get("spans", []):
                if sp is None:
                    unknown += 1
                    continue
                rec, u2 = span_from_pb(sp, 3)
                unknown += u2
                spans.append(rec)
    return spans, {"unknown_field_count": unknown, "resource_count": resource_count,
                   "scope_span_count": scope_count, "resource_keys": res_keys,
                   "arm": "protobuf"}


def span_from_pb(buf, depth):
    known, unknown = _sub(buf, F_SPAN, depth)
    tid, tid_h = _pb_ids(known, "traceId", 16)
    sid, sid_h = _pb_ids(known, "spanId", 8)
    parent, par_h = _pb_ids(known, "parentSpanId", 8)
    attrs = []
    attr_text = {}
    for _, val in known.get("attributes", []):
        if val is None:
            unknown += 1
            continue
        key, _, text, u = _pb_keyvalue(val, depth + 1)
        unknown += u
        attrs.append(key)
        attr_text.setdefault(key, text)
    ev_n = 0
    for _, val in known.get("events", []):
        if val is not None:
            ev_known, u = _sub(val, F_SPAN_EVENT, depth + 1)
            unknown += u
            # Event.attributes 是 repeated KeyValue，逐条解才能拿到属性键
            for _, av in ev_known.get("attributes", []):
                if av is None:
                    unknown += 1
                    continue
                _, _, _, u2 = _pb_keyvalue(av, depth + 2)
                unknown += u2
        ev_n += 1
    lk_n = 0
    for _, val in known.get("links", []):
        if val is not None:
            lk_known, u = _sub(val, F_SPAN_LINK, depth + 1)
            unknown += u
            for _, av in lk_known.get("attributes", []):
                if av is None:
                    unknown += 1
                    continue
                _, _, _, u2 = _pb_keyvalue(av, depth + 2)
                unknown += u2
        lk_n += 1
    status_code = 0
    st = _first(known, "status")
    if st is not None:
        stk, u = _sub(st, F_STATUS, depth + 1)
        unknown += u
        status_code = _pb_varint(stk, "code") or 0
    kind_raw = _pb_varint(known, "kind")
    return {
        "trace_id": tid, "span_id": sid, "parent_span_id": parent or None,
        "name": _pb_text(known, "name"),
        "kind": kind_raw, "kind_style": "number",
        "start": _pb_varint(known, "startTimeUnixNano"),
        "end": _pb_varint(known, "endTimeUnixNano"),
        "attr_keys": attrs,
        "attr_text": attr_text,
        "event_count": ev_n, "link_count": lk_n, "status_code": status_code,
        "id_style": tid_h, "span_unknown": unknown,
    }, unknown


# ---------------------------------------------------------------- JSON
HEX_RE = re.compile(r"^[0-9a-fA-F]+$")


def _json_id(v, size):
    """OTLP/JSON 规范是 base64；本仓库 GD-P20 用的是 hex。两种都解，但必须计上风格。"""
    if v is None or v == "":
        return None, "absent"
    if not isinstance(v, str):
        return "", "invalid"
    if HEX_RE.match(v) and len(v) == size * 2:
        return v.lower(), "hex"
    try:
        b = base64.b64decode(v + "=" * (-len(v) % 4), validate=False)
    except (binascii.Error, ValueError):
        return "", "invalid"
    if len(b) == size:
        return b.hex(), "base64"
    return "", "invalid"


def _json_any_text(v):
    """AnyValue → 文本形态（与 `_pb_keyvalue` 的第三个返回值同口径）。

    proto3 JSON 把 64 位整数写成字符串，故 `intValue` 既可能是 JSON number 也可能是
    string；两者都取十进制原文。其他类型（bool / double / bytes / 复合）本轮 tid
    用不到，统一给空串而不是报错——清单器多一类行为就多一处「测试自己造出来的行为」。
    """
    if not isinstance(v, dict):
        return ""
    if isinstance(v.get("stringValue"), str):
        return v["stringValue"]
    if "intValue" in v:
        iv = _as_int(v["intValue"])
        return "" if iv is None else str(iv)
    return ""


def _json_attrs(lst):
    keys = []
    texts = {}
    unknown = 0
    if not isinstance(lst, list):
        return keys, texts, 1
    for item in lst:
        if not isinstance(item, dict):
            unknown += 1
            continue
        unknown += len(set(item) - {"key", "value"})
        key = item.get("key", "")
        keys.append(key)
        texts.setdefault(key, _json_any_text(item.get("value")))
    return keys, texts, unknown


def decode_json(doc):
    spans = []
    unknown = 0
    res_keys = []
    scope_count = 0
    resource_count = 0
    unknown += len(set(doc) - {"resourceSpans"})
    for rs in doc.get("resourceSpans", []) or []:
        resource_count += 1
        unknown += len(set(rs) - set(F_RESOURCE_SPANS.values()))
        res = rs.get("resource") or {}
        unknown += len(set(res) - set(F_RESOURCE.values()))
        for a in res.get("attributes", []) or []:
            if isinstance(a, dict):
                res_keys.append(a.get("key", ""))
        for ss in rs.get("scopeSpans", []) or []:
            scope_count += 1
            unknown += len(set(ss) - set(F_SCOPE_SPANS.values()))
            for sp in ss.get("spans", []) or []:
                rec, u = span_from_json(sp)
                unknown += u
                spans.append(rec)
    return spans, {"unknown_field_count": unknown, "resource_count": resource_count,
                   "scope_span_count": scope_count, "resource_keys": res_keys,
                   "arm": "json"}


def span_from_json(sp):
    unknown = len(set(sp) - set(F_SPAN.values()) - {"droppedAttributesCount"})
    tid, tid_h = _json_id(sp.get("traceId"), 16)
    sid, _ = _json_id(sp.get("spanId"), 8)
    parent, _ = _json_id(sp.get("parentSpanId"), 8)
    keys, texts, ua = _json_attrs(sp.get("attributes"))
    kind_raw = sp.get("kind")
    kind_style = "number" if isinstance(kind_raw, int) else "name"
    return {
        "trace_id": tid, "span_id": sid, "parent_span_id": parent,
        "name": sp.get("name", ""),
        "kind": kind_raw, "kind_style": kind_style,
        "start": _as_int(sp.get("startTimeUnixNano")),
        "end": _as_int(sp.get("endTimeUnixNano")),
        "attr_keys": keys,
        "attr_text": texts,
        "event_count": len(sp.get("events") or []),
        "link_count": len(sp.get("links") or []),
        "status_code": _status_code_json(sp.get("status")),
        "id_style": tid_h, "span_unknown": unknown + ua,
    }, unknown + ua


def _as_int(v):
    if v is None:
        return None
    if isinstance(v, bool):
        return None
    if isinstance(v, int):
        return v
    try:
        return int(str(v))
    except ValueError:
        return None


def _status_code_json(st):
    if not isinstance(st, dict):
        return 0
    c = st.get("code")
    if isinstance(c, int):
        return c
    return STATUS_CODE_NAMES.get(c, 0)


# ---------------------------------------------------------------- 共同度量
def analyse(spans, doc):
    ids = [s["span_id"] for s in spans if s["span_id"]]
    id_set = set(ids)
    trace_ids = set(s["trace_id"] for s in spans if s["trace_id"])
    root = [s for s in spans if not s["parent_span_id"]]
    orphan = [s for s in spans
              if s["parent_span_id"] and s["parent_span_id"] not in id_set]
    self_parent = [s for s in spans
                   if s["parent_span_id"] and s["parent_span_id"] == s["span_id"]]
    no_thread = [s for s in spans
                 if not any(k in s["attr_keys"] for k in THREAD_NAME_KEYS)]
    no_tid = [s for s in spans
              if not any(k in s["attr_keys"] for k in THREAD_ID_KEYS)]
    missing_required = [s for s in spans
                        if not s["trace_id"] or not s["span_id"] or not s["name"]
                        or s["start"] is None or s["end"] is None]
    bad_len = [s for s in spans if s["id_style"] == "invalid"]
    hex_style = [s for s in spans if s["id_style"] == "hex"]
    b64_style = [s for s in spans if s["id_style"] == "base64"]
    zero_start = [s for s in spans if not s["start"]]
    inverted = [s for s in spans
                if s["start"] is not None and s["end"] is not None and s["end"] < s["start"]]
    dup = len(ids) - len(id_set)
    bad_kind = [s for s in spans
                if not (isinstance(s["kind"], int) and 1 <= s["kind"] <= 5
                        or s["kind"] in SPAN_KIND_NAMES and SPAN_KIND_NAMES[s["kind"]] >= 1)]
    m = {
        "span_count": len(spans),
        "trace_id_count": len(trace_ids),
        "unique_span_id_count": len(id_set),
        "duplicate_span_id_count": dup,
        "root_span_count": len(root),
        "orphan_parent_span_count": len(orphan),
        "self_parent_span_count": len(self_parent),
        "span_without_thread_name_count": len(no_thread),
        "span_without_thread_id_count": len(no_tid),
        "missing_required_field_span_count": len(missing_required),
        "invalid_id_length_span_count": len(bad_len),
        "hex_style_id_span_count": len(hex_style),
        "base64_style_id_span_count": len(b64_style),
        # protobuf 臂的 id 是定长 bytes，与 JSON 臂的 base64 / hex 同属一种语义：
        # 单调一个计数器才能看出「两臂解出的 hex 字符串可否直接相比」。
        "bytes_style_id_span_count": len([s for s in spans if s["id_style"] == "bytes"]),
        "zero_start_time_span_count": len(zero_start),
        "end_before_start_span_count": len(inverted),
        "unsupported_span_kind_span_count": len(bad_kind),
        "span_event_count": sum(s["event_count"] for s in spans),
        "span_link_count": sum(s["link_count"] for s in spans),
        # 同一事实、两个名字：GD-P20 的 sidecar 与 POC-06 报告用的是
        # `explicit_link_count`（指 OTLP `Span.links[]` 的显式链接，区别于父链推导的
        # 隐式关系），P6 的 golden 锚点用 `span_link_count`。保留两名是为了不去
        # 改写已归档的 INDEX.csv 行与 POC-06 证据；两处必须同值，故共用一个表达式。
        "explicit_link_count": sum(s["link_count"] for s in spans),
        "status_error_span_count": sum(1 for s in spans if s["status_code"] == 2),
        "resource_spans_count": doc["resource_count"],
        "scope_spans_count": doc["scope_span_count"],
        "unknown_field_count": doc["unknown_field_count"],
        "resource_has_jvm_instance_id":
            "true" if "jvm.instance.id" in doc["resource_keys"] else "false",
        # 独立摘要：与 Rust 实现的同名摘要不必相等，只作跨臂/跨轮自一致性用。
        "span_id_set_sha": hashlib.sha256("\n".join(sorted(
            "%s/%s/%s" % (s["trace_id"], s["span_id"], s["parent_span_id"] or "")
            for s in spans)).encode()).hexdigest()[:16],
    }
    return m


# ---------------------------------------------------------------- tid 反查行表
# 两个来源的交叉：OTLP 属性侧的 `jpa.tid` / `thread.id`，jstack -l 侧的 `"name" #N`。
# 与 POC-12 `evidence::parse_dump` 同判据：只认线程头行，名字为空者不入索引。
JSTACK_HEAD_RE = re.compile(r'^"([^"]*)"\s+#(\d+)')


def load_thread_names(paths):
    """读 `jstack -l` 快照，产出 `tid → {名字集合}`（多份快照取并集）。

    并集而不是「取最后一份」：线程可能在两份快照之间结束，只读一份会把「快照未
    覆盖」误算成「查无此人」。而同一 tid 在不同快照里映射到不同名字时**必须保留两个**
    ——那是线程号复用，不是可以挑一个的歧义（行表会把它计为 conflict）。
    """
    index = {}
    for path in paths:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                hit = JSTACK_HEAD_RE.match(line)
                if hit and hit.group(1):
                    index.setdefault(hit.group(2), set()).add(hit.group(1))
    return index


def emit_tid_rows(spans, index, m):
    """把「无名 Span 的 tid 反查」逐行打出来，附汇总计数。

    只重算不新增口径：无名集的定义与 `span_without_thread_name_count` 逐字同一
    （`attr_keys` 里既无 `thread.name` 也无 `jpa.thread`），否则两边的数就不可比。
    """
    rows = []
    for s in spans:
        if any(k in s["attr_keys"] for k in THREAD_NAME_KEYS):
            continue
        tid = ""
        for key in THREAD_ID_KEYS:
            if s["attr_text"].get(key):
                tid = s["attr_text"][key]
                break
        names = sorted(index.get(tid, []))
        rows.append({"span": s["span_id"], "trace": s["trace_id"], "tid": tid,
                     "names": names, "resolved": len(names) == 1,
                     "conflict": len(names) > 1})
    rows.sort(key=lambda r: r["span"])
    for r in rows:
        print("tid_inferred_row|%s|%s|%s|%s" % (
            r["span"], r["tid"], ",".join(r["names"]) or "UNRESOLVED",
            "conflict" if r["conflict"] else ("ok" if r["resolved"] else "miss")))
    threads = sorted({n for r in rows for n in r["names"]})
    print("tid_inferred_count|%d" % len(rows))
    print("tid_inferred_resolved|%d" % sum(1 for r in rows if r["resolved"]))
    print("tid_inferred_unresolved|%d" % sum(1 for r in rows if not r["names"]))
    print("tid_inferred_conflict|%d" % sum(1 for r in rows if r["conflict"]))
    print("tid_inferred_distinct_threads|%d" % len(threads))
    print("tid_inferred_threads|%s" % (",".join(threads) or "-"))
    # 同一个线程名承接多条不同 trace：这是池复用的直接形态，不是 tid 反查的失败。
    # golden 用它支撑「推断侧必须压在复用上限以下并带反证」这条护栏。
    print("tid_inferred_distinct_traces|%d" % len({r["trace"] for r in rows}))
    by_thread = {}
    for r in rows:
        for n in r["names"]:
            by_thread.setdefault(n, set()).add(r["trace"])
    print("tid_inferred_max_traces_per_thread|%d" % (
        max([len(v) for v in by_thread.values()] or [0])))
    print("tid_inferred_name_keys_total|%d" % m["span_without_thread_name_count"])
    return 0


def main(argv):
    if not argv:
        sys.stderr.write("usage: otlp-census.py <file> [--json] "
                         "[--tid-rows <jstack-file> ...]\n")
        return 2
    path = argv[0]
    want_json = "--json" in argv[1:]
    dump_rows = []
    if "--tid-rows" in argv[1:]:
        rest = argv[1 + argv[1:].index("--tid-rows"):]
        dump_rows = [a for a in rest[1:] if not a.startswith("--")]
    with open(path, "rb") as fh:
        raw = fh.read()
    if raw[:1] == b"{" or path.endswith(".json"):
        try:
            doc0 = json.loads(raw.decode("utf-8"))
            spans, doc = decode_json(doc0)
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            sys.stderr.write("NOT_JSON: %s\n" % exc)
            return 1
    else:
        try:
            spans, doc = decode_protobuf(raw)
        except DecodeError as exc:
            sys.stderr.write("NOT_PROTOBUF: %s\n" % exc)
            return 1
    m = analyse(spans, doc)
    m["record_count"] = m["span_count"]
    if dump_rows:
        return emit_tid_rows(spans, load_thread_names(dump_rows), m)
    if want_json:
        print(json.dumps({"arm": doc["arm"], "metrics": m,
                          "spans": spans[:4] if len(spans) <= 4 else spans},
                         ensure_ascii=False, indent=1))
        return 0
    for k in sorted(m):
        print("%s|%s" % (k, m[k]))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
