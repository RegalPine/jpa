#!/usr/bin/env python3
"""POC-12 第二臂：与 Rust 实现完全无关的独立 OTLP/Protobuf 解码器。

用途只有一个——交叉验证 `crates/parser-otel` 前身（本 POC 内的 `otlp.rs`）
不是「自己对自己作证」。三条独立产出：

1. Span 条数（按 OTLP 字段号表逐层走，不依赖任何 protobuf 库，离线可跑）；
2. traceId / spanId 集合大小与排序后的 SHA-256（与 Rust 侧同法可对账）；
3. 未知字段条数（只认公开 opentelemetry-proto v1 里存在的字段号，其余计入未知）。

用法：python3 tools/cross_decode.py fixtures/otlp/otlp-trace.pb [更多件...]
"""
import hashlib
import sys

# 字段号表：来源 = opentelemetry-proto v1 collector/trace/v1 与 trace/v1
# Span 必须逐号具名：只写 `set(range(1,17))` 会把「号码错位」伪装成「字段已知」
# （首轮就是这么漏过 attributes=14 / events=9 / links=11 / status=13 的）。
SPAN_FIELDS = {
    1: "traceId", 2: "spanId", 3: "traceState", 4: "parentSpanId", 5: "name",
    6: "kind", 7: "startTimeUnixNano", 8: "endTimeUnixNano", 9: "attributes",
    10: "droppedAttributesCount", 11: "events", 12: "droppedEventsCount",
    13: "links", 14: "droppedLinksCount", 15: "status", 16: "flags",
}
# 反查表：代码里按**语义名**取号，避免手写数字时又错一次。
SP = {v: k for k, v in SPAN_FIELDS.items()}
KNOWN = {
    "ExportTraceServiceRequest": {1, 2, 3},          # resourceSpans / (Metrics/Logs 不解析)
    "ResourceSpans": {1, 2, 3},                      # resource / scopeSpans / schemaUrl
    "ScopeSpans": {1, 2, 3},                         # scope / spans / schemaUrl
    "Span": set(SPAN_FIELDS),
    "Resource": {1, 2, 3},                            # attributes / droppedAttributesCount / entity_indices
    "Scope": {1, 2, 3},                               # name / version / attributes
    "KeyValue": {1, 2},
    "AnyValue": set(range(1, 8)),
    "ArrayValue": {1},
    "KeyValueList": {1},
    "SpanEvent": set(range(1, 5)),                    # timeUnixNano=1 / name=2 / attributes=3 / dropped=4
    "SpanLink": set(range(1, 7)),                     # traceId/spanId/traceState/attributes/dropped/flags
    "Status": {2, 3},                                 # message=2, code=3（1 已废弃）
}


def fields(buf):
    """产出 (field_no, wire_type, value)。value: int | bytes | (fixed64 bytes) 等。"""
    i, n = 0, len(buf)
    while i < n:
        tag = 0
        shift = 0
        while True:
            if i >= n:
                raise ValueError("varint(tag) 越界")
            b = buf[i]
            i += 1
            tag |= (b & 0x7F) << shift
            if not b & 0x80:
                break
            shift += 7
            if shift > 63:
                raise ValueError("varint(tag) 超过 64 位")
        num, wire = tag >> 3, tag & 7
        if num == 0:
            raise ValueError("字段号 0 非法")
        if wire == 0:
            v = 0
            shift = 0
            while True:
                if i >= n:
                    raise ValueError("varint 值越界")
                b = buf[i]
                i += 1
                v |= (b & 0x7F) << shift
                if not b & 0x80:
                    break
                shift += 7
            yield num, wire, v
        elif wire == 1:
            yield num, wire, buf[i:i + 8]
            i += 8
        elif wire == 5:
            yield num, wire, buf[i:i + 4]
            i += 4
        elif wire == 2:
            ln = 0
            shift = 0
            while True:
                if i >= n:
                    raise ValueError("length 越界")
                b = buf[i]
                i += 1
                ln |= (b & 0x7F) << shift
                if not b & 0x80:
                    break
                shift += 7
            if i + ln > n:
                raise ValueError("length 声明超出缓冲区")
            yield num, wire, buf[i:i + ln]
            i += ln
        else:
            raise ValueError("保留 wire type %d 不参与自洽校验" % wire)


def walk(name, buf, unknown, out):
    for num, wire, val in fields(buf):
        if num not in KNOWN[name]:
            unknown[0] += 1
            continue
        if name == "ExportTraceServiceRequest" and num == 1:
            walk("ResourceSpans", val, unknown, out)
        elif name == "ResourceSpans" and num == 2:
            walk("ScopeSpans", val, unknown, out)
        elif name == "ScopeSpans" and num == 2:
            span(val, unknown, out)
        elif name == "Resource" and num == 1:
            walk("KeyValue", val, unknown, out)


def span(buf, unknown, out):
    t = s = None
    attrs = 0
    for num, wire, val in fields(buf):
        if num not in KNOWN["Span"]:
            unknown[0] += 1
            continue
        if num == 1:
            t = val
        elif num == 2:
            s = val
        elif num == SP["attributes"]:
            walk("KeyValue", val, unknown, out)
            attrs += 1
        elif num == SP["events"]:
            walk("SpanEvent", val, unknown, out)
        elif num == SP["links"]:
            walk("SpanLink", val, unknown, out)
        elif num == SP["status"]:
            walk("Status", val, unknown, out)
    if t is None or s is None:
        unknown["missing_required"] += 1
        return
    out.append((bytes(t).hex(), bytes(s).hex()))
    if attrs:
        unknown["spans_with_attrs"] += 1


def decode(path):
    data = open(path, "rb").read()
    unknown = {0: 0}
    unknown["missing_required"] = 0
    unknown["spans_with_attrs"] = 0
    spans = []
    walk("ExportTraceServiceRequest", data, unknown, spans)
    ids = sorted(set(spans))
    keys = ["%s:%s" % xy for xy in ids]
    digest = hashlib.sha256("\n".join(keys).encode()).hexdigest()
    return {
        "file": path,
        "bytes": len(data),
        "spans": len(spans),
        "unique_span_ids": len(ids),
        "traces": len(set(a for a, _ in ids)),
        "unknown_fields": unknown[0],
        "missing_required": unknown["missing_required"],
        "spans_with_attrs": unknown["spans_with_attrs"],
        "span_set_sha256": digest[:16],
        "min_key": keys[0] if keys else "-",
        "max_key": keys[-1] if keys else "-",
    }


def main(argv):
    if not argv:
        print(__doc__)
        return 2
    for p in argv:
        try:
            r = decode(p)
        except ValueError as e:
            # 不是 protobuf 流就明说：这正好是「OTLP 无魔数」判定的一个负样本面
            print("file=%s NOT_PROTOBUF(%s)" % (p, e))
            continue
        print("file=%s bytes=%d spans=%d unique=%d traces=%d unknown=%d missing_required=%d "
              "spans_with_attrs=%d span_set_sha=%s min=%s max=%s"
              % (r["file"], r["bytes"], r["spans"], r["unique_span_ids"], r["traces"],
                 r["unknown_fields"], r["missing_required"], r["spans_with_attrs"],
                 r["span_set_sha256"], r["min_key"], r["max_key"]))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
