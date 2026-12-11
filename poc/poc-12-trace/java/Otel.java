import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.Collections;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;

/**
 * POC-12 自产 OTLP 导出器（JPA-09-004 §15 / JPA-03-009 §16）。
 *
 * <p>设计约束（计划口径 O3「零新增外部依赖」）：只用 java.base，不引 opentelemetry-java、
 * 不引 protobuf-java、不用 protoc 生成代码。OTLP/JSON 与 OTLP/Protobuf 两种编码都由
 * 本文件手工拼装，因此「编码对不对」不能只靠自己的解码器自证——本机可得的独立交叉验证面：
 * <ol>
 *   <li>{@code protoc --decode_raw}（无 schema 的通用解码）验证字节流是合法 protobuf 且
 *       嵌套结构/字段号/线型与本文件注释一致；</li>
 *   <li>独立语言的第二个解码实现（Python，无第三方库）按同一字段号表解码并与 Rust 侧逐数对账；</li>
 *   <li>内生真值 {@code groundtruth.json}：期望结构在 JVM 侧、导出之前落盘，
 *       评测器用它而不是用解码结果当答案。</li>
 * </ol>
 *
 * <p>字段号来源：OpenTelemetry {@code opentelemetry-proto} v1
 * （{@code opentelemetry/proto/trace/v1/trace.proto}、{@code common/v1/common.proto}、
 * {@code resource/v1/resource.proto}）。每个写出点都注明字段号，禁止凭手感写号。
 */
public final class Otel {

    // ── OTLP 常量 ────────────────────────────────────────────────────────────
    static final String SCOPE_NAME = "jpa-poc-12";
    static final String SCOPE_VERSION = "0.1.0";

    /** SpanKind 枚举值（trace.proto: SPAN_KIND_UNSPECIFIED=0 … CONSUMER=5）。 */
    public enum Kind {
        INTERNAL(1), SERVER(2), CLIENT(3), PRODUCER(4), CONSUMER(5);
        final int num;
        Kind(int n) { this.num = n; }
        String jsonName() { return "SPAN_KIND_" + name(); }
    }

    /** Span.Status.code（trace.proto: STATUS_CODE_UNSPECIFIED=0, OK=1, ERROR=2）。 */
    public static final int STATUS_OK = 1;
    public static final int STATUS_ERROR = 2;

    // ── 数据模型 ─────────────────────────────────────────────────────────────
    public static final class Ctx {
        final byte[] traceId;
        final byte[] spanId;
        Ctx(byte[] t, byte[] s) { this.traceId = t; this.spanId = s; }
    }

    /** Span Event（trace.proto Span.Event: time_unix_nano=1, name=2, attributes=3）。 */
    public static final class Ev {
        final long timeUnixNano; final String name; final Map<String, Object> attrs;
        Ev(long t, String n, Map<String, Object> a) { timeUnixNano = t; name = n; attrs = a; }
    }

    /** Span Link（trace.proto Span.Link: trace_id=1, span_id=2, trace_state=3, attributes=4）。 */
    public static final class Lk {
        final byte[] traceId; final byte[] spanId; final Map<String, Object> attrs;
        Lk(byte[] t, byte[] s, Map<String, Object> a) { traceId = t; spanId = s; attrs = a; }
    }

    public static final class Span {
        byte[] traceId;
        byte[] spanId;
        byte[] parentSpanId;   // null = 根 Span（不是「未知」，导出时该字段必须缺省）
        String name;
        Kind kind = Kind.INTERNAL;
        long startUnixNano;
        long endUnixNano;
        final Map<String, Object> attrs = new LinkedHashMap<>();
        final List<Ev> events = new ArrayList<>();
        final List<Lk> links = new ArrayList<>();
        int statusCode = 0;
        // 负样本开关（每个开关对应 §15.5 的一条通过条件的输入面）
        boolean omitThreadName;
        boolean omitStartTime;
        boolean omitFromExport;
    }

    // ── 运行时状态 ───────────────────────────────────────────────────────────
    private static final SecureRandom RNG = new SecureRandom();
    private static final ThreadLocal<Ctx> CTX = new ThreadLocal<>();
    private static final List<Span> SPANS = Collections.synchronizedList(new ArrayList<>());
    private static final List<Map<String, Object>> TRUTH = Collections.synchronizedList(new ArrayList<>());
    private static final Set<String> DROPPED = ConcurrentHashMap.newKeySet();
    private static final AtomicLong SEQ = new AtomicLong();
    private static volatile boolean injectUnknown = false;
    private static long processStartNano;
    private static long processStartWall;

    private Otel() {}

    static void init() {
        processStartWall = System.currentTimeMillis();
        processStartNano = System.nanoTime();
    }

    /** 真实 Unix 纳秒：开机瞬间的墙上时钟 + 单调时钟差值（不用 currentTimeMillis 直读，避免抖动倒序）。 */
    static long wallNs() {
        return processStartWall * 1_000_000L + (System.nanoTime() - processStartNano) / 1L;
    }

    static byte[] randId(int len) {
        byte[] b = new byte[len];
        RNG.nextBytes(b);
        // trace.proto 要求全零 ID 非法
        boolean allZero = true;
        for (byte x : b) { if (x != 0) { allZero = false; break; } }
        if (allZero) b[b.length - 1] = 1;
        return b;
    }

    static String hex(byte[] b) {
        StringBuilder sb = new StringBuilder(b.length * 2);
        for (byte x : b) sb.append(String.format("%02x", x));
        return sb.toString();
    }

    // ── Span 生命周期 API ────────────────────────────────────────────────────

    /** 作用域句柄：close() 结束 Span 并恢复上一层上下文。 */
    public static final class Scope implements AutoCloseable {
        final Span span;
        final Ctx restore;
        Scope(Span s, Ctx r) { span = s; restore = r; }
        public Scope attr(String k, Object v) { span.attrs.put(k, v); return this; }
        public Scope event(String name, Map<String, Object> a) {
            span.events.add(new Ev(wallNs(), name, a)); return this;
        }
        public Scope link(byte[] traceId, byte[] spanId, Map<String, Object> a) {
            span.links.add(new Lk(traceId, spanId, a)); return this;
        }
        public Scope error() { span.statusCode = STATUS_ERROR; return this; }
        public Scope omitThreadName() { span.omitThreadName = true; return this; }
        public Scope omitStartTime() { span.omitStartTime = true; return this; }
        /** 该 Span 不进导出流：用来造「父 Span 缺失」的孤儿样本（不得被伪造补齐）。 */
        public Scope dropFromExport() {
            span.omitFromExport = true;
            DROPPED.add(hex(span.spanId));
            return this;
        }
        public String spanIdHex() { return hex(span.spanId); }
        public String traceIdHex() { return hex(span.traceId); }
        public byte[] spanIdBytes() { return span.spanId; }
        public byte[] traceIdBytes() { return span.traceId; }
        public String spanId() { return hex(span.spanId); }
        public byte[] traceIdHexBytes() { return span.traceId; }
        @Override public void close() {
            span.endUnixNano = wallNs();
            CTX.set(restore);
            record(span);
        }
    }

    /** 起一个子 Span：父 = 当前线程上下文（明确上下文传播的证据来源）。 */
    public static Scope start(String name, Kind kind) {
        Ctx cur = CTX.get();
        Span s = new Span();
        s.name = name;
        s.kind = kind;
        s.startUnixNano = wallNs();
        if (cur != null && cur.traceId != null) {
            s.traceId = cur.traceId;
            // cur.spanId == null 表示「知道属于哪个 trace、但不知道父是谁」，此时必须留空而不是猜
            s.parentSpanId = cur.spanId;
        } else {
            s.traceId = randId(16);
            s.parentSpanId = null;
        }
        s.spanId = randId(8);
        SPANS.add(s);
        CTX.set(new Ctx(s.traceId, s.spanId));
        return new Scope(s, cur);
    }

    /**
     * 用外部携带的 traceId + parentSpanId 起 Span：跨进程 / 跨线程显式上下文传播的落地点。
     * 父 Span 是否真的存在于导出流里由调用方负责，本方法不校验（孤儿样本正来自这里）。
     */
    public static Scope startWithParent(byte[] traceId, byte[] parentSpanId, String name, Kind kind) {
        Ctx cur = CTX.get();
        Span s = new Span();
        s.name = name;
        s.kind = kind;
        s.startUnixNano = wallNs();
        s.traceId = traceId != null ? traceId : randId(16);
        s.parentSpanId = parentSpanId;
        s.spanId = randId(8);
        SPANS.add(s);
        CTX.set(new Ctx(s.traceId, s.spanId));
        return new Scope(s, cur);
    }

    /** 造一个「只知 trace、不知父」的上下文载体（跨线程但父信息刻意不传播时用）。 */
    public static Ctx traceCtxOf(byte[] traceId, byte[] parentSpanId) {
        return new Ctx(traceId, parentSpanId);
    }

    /** 起一个新 Trace 的根 Span（与当前线程上下文无关）。 */
    public static Scope startNewTrace(String name, Kind kind) {
        Ctx cur = CTX.get();
        Span s = new Span();
        s.name = name;
        s.kind = kind;
        s.traceId = randId(16);
        s.spanId = randId(8);
        s.parentSpanId = null;
        s.startUnixNano = wallNs();
        SPANS.add(s);
        CTX.set(new Ctx(s.traceId, s.spanId));
        return new Scope(s, cur);
    }

    public static Ctx capture() { return CTX.get(); }

    /** 在指定上下文里执行（跨线程传播的显式载体；传 null 表示刻意不传播）。 */
    public static void runWith(Ctx ctx, Runnable body) {
        Ctx prev = CTX.get();
        CTX.set(ctx);
        try { body.run(); } finally { CTX.set(prev); }
    }

    /** 同 {@link #runWith}，但只传播 traceId 不传播 parent（造「同 trace 不可定父」样本）。 */
    public static Runnable traceOnly(byte[] traceId, Runnable body) {
        return () -> {
            Ctx prev = CTX.get();
            CTX.set(new Ctx(traceId, null));
            try { body.run(); } finally { CTX.set(prev); }
        };
    }

    public static byte[] newTraceId() { return randId(16); }

    /** 把当前上下文改挂到一个外部指定的 traceId（模拟入站请求头携带上下文）。 */
    public static void adoptTrace(byte[] traceId) {
        Ctx cur = CTX.get();
        CTX.set(new Ctx(traceId, cur == null ? null : cur.spanId));
    }

    private static void record(Span s) {
        Map<String, Object> g = new LinkedHashMap<>();
        g.put("seq", SEQ.getAndIncrement());
        g.put("trace_id", hex(s.traceId));
        g.put("span_id", hex(s.spanId));
        g.put("parent_span_id", s.parentSpanId == null ? null : hex(s.parentSpanId));
        g.put("name", s.name);
        g.put("kind", s.kind.name());
        g.put("start_unix_ns", s.startUnixNano);
        g.put("end_unix_ns", s.endUnixNano);
        g.put("thread", Thread.currentThread().getName());
        g.put("tid", Thread.currentThread().threadId());
        g.put("virtual", Thread.currentThread().isVirtual());
        g.put("exported", !s.omitFromExport);
        g.put("omitted_from_export", s.omitFromExport);
        g.put("thread_name_recorded", !s.omitThreadName);
        g.put("start_time_recorded", !s.omitStartTime);
        g.put("status_code", s.statusCode);
        g.put("attrs", new LinkedHashMap<>(s.attrs));
        g.put("event_count", s.events.size());
        g.put("link_count", s.links.size());
        TRUTH.add(g);
    }

    /** 场景外追加真值断言料（如「这两个 Span 只是时间重叠、无因果关系」）。 */
    public static void truth(String category, Object payload) {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("category", category);
        m.put("payload", payload);
        TRUTH.add(m);
    }

    static void enableUnknownFieldInjection() { injectUnknown = true; }

    // ── OTLP/Protobuf 编码（手工拼 wire format） ─────────────────────────────
    // 线型：0=varint, 1=fixed64, 2=length-delimited, 5=fixed32

    static void varint(ByteArrayOutputStream o, long v) {
        while (true) {
            if ((v & ~0x7FL) == 0) { o.write((int) v); return; }
            o.write((int) ((v & 0x7F) | 0x80));
            v >>>= 7;
        }
    }

    static void tag(ByteArrayOutputStream o, int field, int wire) {
        varint(o, ((long) field << 3) | wire);
    }

    static void pbString(ByteArrayOutputStream o, int field, String s) {
        byte[] b = s.getBytes(StandardCharsets.UTF_8);
        tag(o, field, 2); varint(o, b.length); o.write(b, 0, b.length);
    }

    static void pbBytes(ByteArrayOutputStream o, int field, byte[] b) {
        tag(o, field, 2); varint(o, b.length); o.write(b, 0, b.length);
    }

    static void pbVarintField(ByteArrayOutputStream o, int field, long v) {
        tag(o, field, 0); varint(o, v);
    }

    static void pbFixed64(ByteArrayOutputStream o, int field, long v) {
        tag(o, field, 1);
        for (int i = 0; i < 8; i++) { o.write((int) (v & 0xFF)); v >>>= 8; }
    }

    static void pbMsg(ByteArrayOutputStream o, int field, ByteArrayOutputStream body) {
        byte[] b = body.toByteArray();
        tag(o, field, 2); varint(o, b.length); o.write(b, 0, b.length);
    }

    /** AnyValue（common.proto: string=1, bool=2, int=3, double=4, array=5, kvlist=6, bytes=7）。 */
    static ByteArrayOutputStream anyValue(Object v) {
        ByteArrayOutputStream a = new ByteArrayOutputStream();
        if (v instanceof String s) {
            pbString(a, 1, s);                       // field 1: string_value
        } else if (v instanceof Boolean b) {
            pbVarintField(a, 2, b ? 1 : 0);          // field 2: bool_value
        } else if (v instanceof Integer || v instanceof Long) {
            pbVarintField(a, 3, ((Number) v).longValue()); // field 3: int_value
        } else if (v instanceof Double d) {
            tag(a, 4, 1);                            // field 4: double_value（fixed64）
            long bits = Double.doubleToLongBits(d);
            for (int i = 0; i < 8; i++) { a.write((int) (bits & 0xFF)); bits >>>= 8; }
        } else if (v instanceof List<?> list) {
            ByteArrayOutputStream arr = new ByteArrayOutputStream(); // field 5: array_value
            for (Object e : list) pbMsg(arr, 1, anyValue(e));        // ArrayValue.values=1
            pbMsg(a, 5, arr);
        } else {
            // 未支持类型：写一个规范里不存在的字段号 99，让解码器必须判 Unsupported 而不是零值
            pbVarintField(a, 99, 7);
        }
        return a;
    }

    /** KeyValue（common.proto: key=1, value=2）。 */
    static ByteArrayOutputStream keyValue(String k, Object v) {
        ByteArrayOutputStream kv = new ByteArrayOutputStream();
        pbString(kv, 1, k);
        pbMsg(kv, 2, anyValue(v));
        return kv;
    }

    static void writeAttrs(ByteArrayOutputStream out, int field, Map<String, Object> attrs) {
        for (Map.Entry<String, Object> e : attrs.entrySet()) {
            pbMsg(out, field, keyValue(e.getKey(), e.getValue()));
        }
    }

    static byte[] encodeSpanPb(Span s) {
        ByteArrayOutputStream sp = new ByteArrayOutputStream();
        pbBytes(sp, 1, s.traceId);                            // trace_id = 1
        pbBytes(sp, 2, s.spanId);                             // span_id = 2
        if (s.parentSpanId != null) pbBytes(sp, 4, s.parentSpanId); // parent_span_id = 4
        pbString(sp, 5, s.name);                              // name = 5
        pbVarintField(sp, 6, s.kind.num);                     // kind = 6
        if (!s.omitStartTime) pbFixed64(sp, 7, s.startUnixNano); // start_time_unix_nano = 7
        pbFixed64(sp, 8, s.endUnixNano);                      // end_time_unix_nano = 8
        for (Ev ev : s.events) {                              // events = 11
            ByteArrayOutputStream e = new ByteArrayOutputStream();
            pbFixed64(e, 1, ev.timeUnixNano);                 // Event.time_unix_nano = 1
            pbString(e, 2, ev.name);                          // Event.name = 2
            writeAttrs(e, 3, ev.attrs);                       // Event.attributes = 3
            pbMsg(sp, 11, e);
        }
        for (Lk lk : s.links) {                               // links = 13
            ByteArrayOutputStream l = new ByteArrayOutputStream();
            pbBytes(l, 1, lk.traceId);                        // Link.trace_id = 1
            pbBytes(l, 2, lk.spanId);                         // Link.span_id = 2
            writeAttrs(l, 4, lk.attrs);                       // Link.attributes = 4
            pbMsg(sp, 13, l);
        }
        if (s.statusCode != 0) {                              // status = 15
            ByteArrayOutputStream st = new ByteArrayOutputStream();
            pbVarintField(st, 3, s.statusCode);               // Status.code = 3（2 是 message）
            pbMsg(sp, 15, st);
        }
        Map<String, Object> attrs = new LinkedHashMap<>(s.attrs);
        if (s.omitThreadName) attrs.remove("jpa.thread");
        writeAttrs(sp, 9, attrs);                             // attributes = 9
        if (injectUnknown) {
            // 未知字段（trace.proto 当前未占用 200~203），解码器必须保留而不是误读
            pbVarintField(sp, 200, 4242);                     // wire 0
            pbString(sp, 201, "unknown-ld");                  // wire 2
            pbFixed64(sp, 202, 0x1122334455667788L);          // wire 1
            ByteArrayOutputStream nest = new ByteArrayOutputStream();
            pbVarintField(nest, 1, 9);                        // wire 2 且内部再嵌未知
            pbMsg(sp, 203, nest);
        }
        return sp.toByteArray();
    }

    static byte[] encodeProtobuf() {
        ByteArrayOutputStream root = new ByteArrayOutputStream();     // ExportTraceServiceRequest
        ByteArrayOutputStream rs = new ByteArrayOutputStream();        // ResourceSpans

        ByteArrayOutputStream res = new ByteArrayOutputStream();       // Resource
        Map<String, Object> ra = new LinkedHashMap<>();
        ra.put("service.name", "poc-12-trace-app");
        ra.put("service.instance.id", "jpa-poc-12-instance");
        ra.put("jvm.version", System.getProperty("java.version"));
        ra.put("process.pid", (int) ProcessHandle.current().pid());
        ByteArrayOutputStream rAttrs = new ByteArrayOutputStream();
        writeAttrs(rAttrs, 1, ra);                                     // Resource.attributes = 1
        pbMsg(res, 1, rAttrs);
        pbMsg(rs, 1, res);                                            // ResourceSpans.resource = 1

        ByteArrayOutputStream scope = new ByteArrayOutputStream();     // InstrumentationScope
        pbString(scope, 1, SCOPE_NAME);                               // scope.name = 1
        pbString(scope, 2, SCOPE_VERSION);                            // scope.version = 2
        ByteArrayOutputStream ss = new ByteArrayOutputStream();        // ScopeSpans
        pbMsg(ss, 1, scope);                                          // ScopeSpans.scope = 1
        int exported = 0;
        synchronized (SPANS) {
            for (Span s : SPANS) {
                if (s.omitFromExport) continue;
                pbMsg(ss, 2, new ByteArrayOutputStream() {{            // ScopeSpans.spans = 2
                    try { write(encodeSpanPb(s)); } catch (IOException e) { throw new IllegalStateException(e); }
                }});
                exported++;
            }
        }
        pbMsg(rs, 2, ss);
        pbString(rs, 3, "1.0.0");                                     // ResourceSpans.schema_url = 3
        if (injectUnknown) pbVarintField(rs, 100, 1);                 // 容器层未知字段
        pbMsg(root, 1, rs);                                            // resource_spans = 1
        if (injectUnknown) pbVarintField(root, 100, 1);
        LAST_EXPORTED.set(exported);
        return root.toByteArray();
    }

    private static final AtomicLong LAST_EXPORTED = new AtomicLong();

    /** 独立计数：让调用方能拿「实际写出的 Span 数」与 JSON/Protobuf 两臂对账。 */
    public static int exportedSpanCount() {
        int n = 0;
        synchronized (SPANS) { for (Span s : SPANS) if (!s.omitFromExport) n++; }
        return n;
    }
    public static int totalSpanCount() { synchronized (SPANS) { return SPANS.size(); } }
    public static Set<String> droppedSpanIds() { return new java.util.HashSet<>(DROPPED); }
    public static List<Map<String, Object>> truth() {
        synchronized (TRUTH) { return new ArrayList<>(TRUTH); }
    }

    // ── OTLP/JSON 编码（proto3 JSON 映射） ──────────────────────────────────

    static String jStr(String s) {
        StringBuilder sb = new StringBuilder("\"");
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"' -> sb.append("\\\"");
                case '\\' -> sb.append("\\\\");
                case '\n' -> sb.append("\\n");
                case '\r' -> sb.append("\\r");
                case '\t' -> sb.append("\\t");
                default -> {
                    if (c < 0x20) sb.append(String.format("\\u%04x", (int) c));
                    else sb.append(c);
                }
            }
        }
        return sb.append('"').toString();
    }

    static String b64(byte[] b) { return Base64.getEncoder().encodeToString(b); }

    static String anyJsonValue(Object v) {
        if (v instanceof String s) return "{\"stringValue\":" + jStr(s) + "}";
        if (v instanceof Boolean b) return "{\"boolValue\":" + (b ? "true" : "false") + "}";
        if (v instanceof Integer || v instanceof Long) return "{\"intValue\":" + ((Number) v).longValue() + "}";
        if (v instanceof Double d) return "{\"doubleValue\":" + d + "}";
        if (v instanceof List<?> list) {
            StringBuilder sb = new StringBuilder("{\"arrayValue\":{\"values\":[");
            for (int i = 0; i < list.size(); i++) {
                if (i > 0) sb.append(',');
                sb.append(anyJsonValue(list.get(i)));
            }
            return sb.append("]}}").toString();
        }
        return "{\"jpaUnsupportedType\":\"" + v.getClass().getName() + "\"}";
    }

    static String attrsJson(Map<String, Object> attrs, String indent) {
        StringBuilder sb = new StringBuilder("[").append(indent).append("  ");
        int i = 0;
        for (Map.Entry<String, Object> e : attrs.entrySet()) {
            if (i++ > 0) sb.append(',').append(indent).append("  ");
            sb.append("{\"key\":").append(jStr(e.getKey()))
              .append(",\"value\":").append(anyJsonValue(e.getValue())).append('}');
        }
        return sb.append(indent).append(']').toString();
    }

    /**
     * @param enumAsName true → kind 写枚举名（proto3 JSON 允许）；false → 写整数
     * @param intAsString true → 64 位时间戳写字符串（proto3 JSON 的规范形态）；false → 写数字
     */
    static String encodeJson(boolean enumAsName, boolean intAsString) {
        StringBuilder sb = new StringBuilder();
        sb.append("{\n  \"resourceSpans\": [\n    {\n");
        Map<String, Object> ra = new LinkedHashMap<>();
        ra.put("service.name", "poc-12-trace-app");
        ra.put("service.instance.id", "jpa-poc-12-instance");
        ra.put("jvm.version", System.getProperty("java.version"));
        ra.put("process.pid", (int) ProcessHandle.current().pid());
        sb.append("      \"resource\": {\n        \"attributes\": ")
          .append(attrsJson(ra, "          ")).append("\n      },\n");
        sb.append("      \"scopeSpans\": [\n        {\n")
          .append("          \"scope\": {\"name\": ").append(jStr(SCOPE_NAME))
          .append(", \"version\": ").append(jStr(SCOPE_VERSION)).append("},\n")
          .append("          \"spans\": [\n");
        List<Span> out = new ArrayList<>();
        synchronized (SPANS) {
            for (Span s : SPANS) if (!s.omitFromExport) out.add(s);
        }
        for (int i = 0; i < out.size(); i++) {
            Span s = out.get(i);
            sb.append("            {\n");
            sb.append("              \"traceId\": ").append(jStr(b64(s.traceId))).append(",\n");
            sb.append("              \"spanId\": ").append(jStr(b64(s.spanId)));
            if (s.parentSpanId != null) {
                sb.append(",\n              \"parentSpanId\": ").append(jStr(b64(s.parentSpanId)));
            }
            sb.append(",\n              \"name\": ").append(jStr(s.name)).append(",\n");
            sb.append("              \"kind\": ")
              .append(enumAsName ? jStr(s.kind.jsonName()) : String.valueOf(s.kind.num)).append(",\n");
            if (!s.omitStartTime) {
                sb.append("              \"startTimeUnixNano\": ")
                  .append(intAsString ? jStr(String.valueOf(s.startUnixNano)) : String.valueOf(s.startUnixNano))
                  .append(",\n");
            }
            sb.append("              \"endTimeUnixNano\": ")
              .append(intAsString ? jStr(String.valueOf(s.endUnixNano)) : String.valueOf(s.endUnixNano))
              .append(",\n");
            if (!s.events.isEmpty()) {
                sb.append("              \"events\": [");
                for (int e = 0; e < s.events.size(); e++) {
                    Ev ev = s.events.get(e);
                    if (e > 0) sb.append(',');
                    sb.append("{\"timeUnixNano\":").append(jStr(String.valueOf(ev.timeUnixNano)))
                      .append(",\"name\":").append(jStr(ev.name))
                      .append(",\"attributes\":").append(attrsJson(ev.attrs, "                    ")).append('}');
                }
                sb.append("],\n");
            }
            if (!s.links.isEmpty()) {
                sb.append("              \"links\": [");
                for (int l = 0; l < s.links.size(); l++) {
                    Lk lk = s.links.get(l);
                    if (l > 0) sb.append(',');
                    sb.append("{\"traceId\":").append(jStr(b64(lk.traceId)))
                      .append(",\"spanId\":").append(jStr(b64(lk.spanId)))
                      .append(",\"attributes\":").append(attrsJson(lk.attrs, "                    ")).append('}');
                }
                sb.append("],\n");
            }
            if (s.statusCode != 0) {
                sb.append("              \"status\": {\"code\": ")
                  .append(enumAsName ? jStr(s.statusCode == STATUS_ERROR ? "STATUS_CODE_ERROR" : "STATUS_CODE_OK")
                                      : String.valueOf(s.statusCode))
                  .append("},\n");
            }
            Map<String, Object> attrs = new LinkedHashMap<>(s.attrs);
            if (s.omitThreadName) attrs.remove("jpa.thread");
            if (injectUnknown) {
                attrs.put("jpa.unknown.field", "kept-as-attribute");
            }
            sb.append("              \"attributes\": ").append(attrsJson(attrs, "              ")).append("\n");
            sb.append("            }");
            if (i + 1 < out.size()) sb.append(',');
            sb.append('\n');
        }
        sb.append("          ]\n        }\n      ],\n");
        sb.append("      \"schemaUrl\": \"1.0.0\"\n    }\n  ]\n}\n");
        return sb.toString();
    }

    /** 负样本：手工造一份「非法但可预期」的 JSON，测解码器不 panic 且不默认补零。 */
    public static String malformedJsonSample() {
        return "{\"resourceSpans\":[{\"scopeSpans\":[{\"spans\":["
            + "{\"traceId\":\"!!!not-base64!!!\",\"spanId\":\"ZZ\",\"name\":\"bad-b64\"},"
            + "{\"traceId\":\"AAAAAAAAAAAAAAAAAAAAAA==\",\"spanId\":\"AAAAAAAAAAA=\",\"name\":\"short-trace-id\",\"kind\":99},"
            + "{\"traceId\":\"AAAAAAAAAAAAAAAAAAAAAA==\",\"spanId\":\"AAAAAAAAAAA=\",\"name\":\"no-times\"}"
            + "]}]}]}";
    }

    static void writeString(Path p, String content) throws IOException {
        Files.createDirectories(p.toAbsolutePath().getParent());
        Files.writeString(p, content, StandardCharsets.UTF_8);
    }

    /** 落盘全部导出件 + 内生真值。 */
    public static void export(Path dir) throws IOException {
        Files.createDirectories(dir);
        writeString(dir.resolve("otlp-trace.json"), encodeJson(true, true));
        writeString(dir.resolve("otlp-trace-numeric.json"), encodeJson(false, false));
        Files.write(dir.resolve("otlp-trace.pb"), encodeProtobuf());
        boolean saved = injectUnknown;
        injectUnknown = true;
        Files.write(dir.resolve("otlp-trace-unknown.pb"), encodeProtobuf());
        injectUnknown = saved;
        writeString(dir.resolve("otlp-negative.json"), malformedJsonSample());
        List<Map<String, Object>> t = truth();
        StringBuilder gt = new StringBuilder("{\n  \"records\": [\n");
        for (int i = 0; i < t.size(); i++) {
            gt.append("    ").append(jsonify(t.get(i)));
            if (i + 1 < t.size()) gt.append(',');
            gt.append('\n');
        }
        gt.append("  ],\n  \"exported_span_count\": ").append(exportedSpanCount())
          .append(",\n  \"total_span_count\": ").append(totalSpanCount())
          .append(",\n  \"dropped_span_ids\": [");
        int i = 0;
        for (String d : droppedSpanIds()) { if (i++ > 0) gt.append(','); gt.append(jStr(d)); }
        gt.append("]\n}\n");
        writeString(dir.resolve("groundtruth.json"), gt.toString());
    }

    static String jsonify(Object v) {
        if (v == null) return "null";
        if (v instanceof Boolean || v instanceof Integer || v instanceof Long) return v.toString();
        if (v instanceof Double) return v.toString();
        if (v instanceof String s) return jStr(s);
        if (v instanceof Map<?, ?> m) {
            StringBuilder sb = new StringBuilder("{");
            boolean first = true;
            for (Map.Entry<?, ?> e : m.entrySet()) {
                if (!first) sb.append(',');
                first = false;
                sb.append(jStr(String.valueOf(e.getKey()))).append(':').append(jsonify(e.getValue()));
            }
            return sb.append('}').toString();
        }
        if (v instanceof List<?> l) {
            StringBuilder sb = new StringBuilder("[");
            for (int i = 0; i < l.size(); i++) { if (i > 0) sb.append(','); sb.append(jsonify(l.get(i))); }
            return sb.append(']').toString();
        }
        return jStr(String.valueOf(v));
    }
}
