package com.jpa.bridge;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * 桥侧的 JSON Lines 读写（{@code JPA-03-002 §15.5} 的「JSON 读写自研」落点，P7 计划 O4：
 * Java 侧无第三方库，离线不可得任何 JSON/字节码依赖）。
 *
 * <p>为什么单独一个类而不是写在 {@link JmxBridge} 里：{@code §15.3} 给桥列的十条职责里
 * 第 8 条是「原始数据序列化」，它是桥的一项独立能力，Stage 5 的 {@code AttachBridge.java}
 * 要用同一套编解码。两处各写一份转义就会有两份「什么叫合法 JSON」——那是最难查的分歧。
 *
 * <p>三条刻意的取舍：
 * <ol>
 *   <li><b>解析失败抛 {@link JsonException}，不返回 null</b>。{@code null} 与「这个键的值
 *       是 JSON null」在 {@code §15.5} 的 payload 里是两件不同的事，混成一件会让
 *       「桥没收到 object_name」读成「object_name 是 null」。</li>
 *   <li><b>数字分长整与浮点</b>。{@code HeapMemoryUsage.used} 是 {@code long}，用
 *       {@code double} 承载会在 2^53 以上丢精度——堆大小恰好是这个量级，而丢精度是
 *       静默的，{@code §13.2} 的任何异常值判定都抓不住它。</li>
 *   <li><b>深度上限</b>。{@code CompositeData} 可以自引用（自定义 MBean 做得到），无上限
 *       的递归解析会让桥在解析阶段栈溢出——那是 {@code §15.6} 第 8 条「异常退出执行资源
 *       回收」最糟的一种触发方式：进程死了，原因只剩一行 stderr。</li>
 * </ol>
 */
public final class Json {

    /** 递归深度上限。正常 JMX 载荷不超过 5 层（CompositeData 套 TabularData 套行）。 */
    static final int MAX_DEPTH = 32;

    /** 单行长度上限（字节级近似为字符数）；与 Rust 侧 {@code protocol.rs} 的行上限同量级。 */
    static final int MAX_TEXT_CHARS = 8 * 1024 * 1024;

    private Json() {
    }

    /** 解析失败（调用方必须回一条 {@code success=false} 的响应行，而不是让桥退出）。 */
    public static final class JsonException extends Exception {
        private static final long serialVersionUID = 1L;

        public JsonException(String message) {
            super(message);
        }
    }

    // ───────────────────────────── 序列化 ─────────────────────────────

    /**
     * 把一个 Java 值写成 JSON 片段。支持 {@code Map}/{@code List}/{@code String}/
     * {@code Number}/{@code Boolean}/{@code null}，其余走 {@code String.valueOf}——
     * 兜底成字符串而不是抛异常，因为「桥认识的值」是白名单、桥回什么取决于目标 JVM 上
     * 装了哪些自定义 MBean，白名单外的一律报错会让整个采集不可用。
     */
    public static void write(StringBuilder out, Object value) {
        if (value == null) {
            out.append("null");
        } else if (value instanceof JsonNull) {
            out.append("null");
        } else if (value instanceof CharSequence) {
            escape(out, value.toString());
        } else if (value instanceof Boolean) {
            out.append(((Boolean) value) ? "true" : "false");
        } else if (value instanceof Double || value instanceof Float) {
            writeDouble(out, ((Number) value).doubleValue());
        } else if (value instanceof Number) {
            out.append(value.toString());
        } else if (value instanceof Map) {
            writeMap(out, (Map<?, ?>) value);
        } else if (value instanceof Iterable) {
            writeArray(out, (Iterable<?>) value);
        } else {
            escape(out, String.valueOf(value));
        }
    }

    /** 整行序列化（末尾不加换行；换行由写出方负责）。 */
    public static String stringify(Object value) {
        StringBuilder out = new StringBuilder(256);
        write(out, value);
        return out.toString();
    }

    private static void writeMap(StringBuilder out, Map<?, ?> map) {
        out.append('{');
        boolean first = true;
        for (Map.Entry<?, ?> entry : map.entrySet()) {
            if (!first) {
                out.append(',');
            }
            first = false;
            escape(out, String.valueOf(entry.getKey()));
            out.append(':');
            write(out, entry.getValue());
        }
        out.append('}');
    }

    private static void writeArray(StringBuilder out, Iterable<?> items) {
        out.append('[');
        boolean first = true;
        for (Object item : items) {
            if (!first) {
                out.append(',');
            }
            first = false;
            write(out, item);
        }
        out.append(']');
    }

    /**
     * 浮点写出。
     *
     * <p>非有限值（{@code NaN}/{@code Infinity}）写成 JSON {@code null} <b>而不是</b>
     * {@code NaN} 字面量：JSON 没有非有限数，写出 {@code NaN} 会让 Rust 侧整行解析失败，
     * 于是一个属性的问题放大成一次请求全废。{@code null} 会被 normalizer 记成
     * {@code §13.1} 的无效值并保留原因，这才是可披露的形状。
     */
    private static void writeDouble(StringBuilder out, double value) {
        if (Double.isNaN(value) || Double.isInfinite(value)) {
            out.append("null");
            return;
        }
        if (value == Math.floor(value) && Math.abs(value) < 1e15) {
            out.append((long) value).append(".0");
        } else {
            out.append(Double.toString(value));
        }
    }

    /**
     * 字符串转义。
     *
     * <p>控制字符必须转义：{@code InputArguments} 一类属性可能带换行或制表符，一个裸
     * {@code \n} 会直接截断 JSON Lines 的帧边界，Rust 侧读到的就是「半行」——那会被判成
     * 协议错误，而真实原因永远查不出来。
     */
    private static void escape(StringBuilder out, String text) {
        out.append('"');
        for (int index = 0; index < text.length(); index++) {
            char ch = text.charAt(index);
            switch (ch) {
                case '"':
                    out.append("\\\"");
                    break;
                case '\\':
                    out.append("\\\\");
                    break;
                case '\n':
                    out.append("\\n");
                    break;
                case '\r':
                    out.append("\\r");
                    break;
                case '\t':
                    out.append("\\t");
                    break;
                case '\b':
                    out.append("\\b");
                    break;
                case '\f':
                    out.append("\\f");
                    break;
                default:
                    //  surrogate 原样写出：UTF-8 写出方负责编码，这里拆成 Unicode
                    //  转义反而会让日志里的人读不出原始命令行。（注：源码注释里
                    //  不得出现反斜杠加 u 的两字面量，javac 会在词法阶段把它当
                    //  Unicode 转义展开并报「非法的 Unicode 逃逸」。）
                    if (ch < 0x20) {
                        out.append(String.format("\\u%04x", Integer.valueOf(ch)));
                    } else {
                        out.append(ch);
                    }
                    break;
            }
        }
        out.append('"');
    }

    // ───────────────────────────── 解析 ─────────────────────────────

    /** 解析一个 JSON 值；顶层允许多余空白，但不允许可见尾随内容（防止半行被当成完整帧）。 */
    public static Object parse(String text) throws JsonException {
        if (text == null) {
            throw new JsonException("输入为 null：与 JSON null 不同义");
        }
        if (text.length() > MAX_TEXT_CHARS) {
            throw new JsonException("输入长度 " + text.length() + " 超过上限 " + MAX_TEXT_CHARS);
        }
        Reader reader = new Reader(text);
        reader.skipWhitespace();
        Object value = reader.value(0);
        reader.skipWhitespace();
        if (!reader.exhausted()) {
            throw new JsonException("JSON 之后仍有未解析内容（疑似半行或拼接帧）");
        }
        return value;
    }

    /** 解析成对象（请求行的入口）：不是对象就报错，而不是返回空表。 */
    @SuppressWarnings("unchecked")
    public static Map<String, Object> parseObject(String text) throws JsonException {
        Object value = parse(text);
        if (!(value instanceof Map)) {
            throw new JsonException("请求行必须是 JSON 对象，实际为 " + typeName(value));
        }
        return (Map<String, Object>) value;
    }

    private static String typeName(Object value) {
        if (value == null) {
            return "null";
        }
        if (value instanceof Map) {
            return "object";
        }
        if (value instanceof List) {
            return "array";
        }
        if (value instanceof CharSequence) {
            return "string";
        }
        if (value instanceof Boolean) {
            return "boolean";
        }
        return "number";
    }

    /** 递归下降解析器（一次性使用，不是线程共享状态）。 */
    private static final class Reader {
        private final String text;
        private int cursor;

        Reader(String text) {
            this.text = text;
        }

        boolean exhausted() {
            return cursor >= text.length();
        }

        void skipWhitespace() {
            while (cursor < text.length()) {
                char ch = text.charAt(cursor);
                if (ch == ' ' || ch == '\t' || ch == '\n' || ch == '\r') {
                    cursor++;
                } else {
                    return;
                }
            }
        }

        Object value(int depth) throws JsonException {
            if (depth > MAX_DEPTH) {
                throw new JsonException("嵌套深度超过上限 " + MAX_DEPTH);
            }
            if (exhausted()) {
                throw new JsonException("输入意外结束");
            }
            char ch = text.charAt(cursor);
            switch (ch) {
                case '{':
                    return object(depth);
                case '[':
                    return array(depth);
                case '"':
                    return string();
                case 't':
                    expect("true");
                    return Boolean.TRUE;
                case 'f':
                    expect("false");
                    return Boolean.FALSE;
                case 'n':
                    expect("null");
                    return JsonNull.INSTANCE;
                default:
                    return number();
            }
        }

        Map<String, Object> object(int depth) throws JsonException {
            Map<String, Object> map = new LinkedHashMap<String, Object>();
            cursor++; // '{'
            skipWhitespace();
            if (!exhausted() && text.charAt(cursor) == '}') {
                cursor++;
                return map;
            }
            while (true) {
                skipWhitespace();
                if (exhausted() || text.charAt(cursor) != '"') {
                    throw new JsonException("对象的键必须是字符串，位置 " + cursor);
                }
                String key = string();
                skipWhitespace();
                if (exhausted() || text.charAt(cursor) != ':') {
                    throw new JsonException("键 " + key + " 之后缺少冒号");
                }
                cursor++;
                skipWhitespace();
                map.put(key, value(depth + 1));
                skipWhitespace();
                if (exhausted()) {
                    throw new JsonException("对象未闭合（疑似半行）");
                }
                char sep = text.charAt(cursor++);
                if (sep == '}') {
                    return map;
                }
                if (sep != ',') {
                    throw new JsonException("对象成员之间必须是逗号，位置 " + (cursor - 1));
                }
            }
        }

        List<Object> array(int depth) throws JsonException {
            List<Object> list = new ArrayList<Object>();
            cursor++; // '['
            skipWhitespace();
            if (!exhausted() && text.charAt(cursor) == ']') {
                cursor++;
                return list;
            }
            while (true) {
                skipWhitespace();
                list.add(value(depth + 1));
                skipWhitespace();
                if (exhausted()) {
                    throw new JsonException("数组未闭合（疑似半行）");
                }
                char sep = text.charAt(cursor++);
                if (sep == ']') {
                    return list;
                }
                if (sep != ',') {
                    throw new JsonException("数组元素之间必须是逗号，位置 " + (cursor - 1));
                }
            }
        }

        String string() throws JsonException {
            cursor++; // '"'
            StringBuilder out = new StringBuilder();
            while (true) {
                if (exhausted()) {
                    throw new JsonException("字符串未闭合（疑似半行）");
                }
                char ch = text.charAt(cursor++);
                if (ch == '"') {
                    return out.toString();
                }
                if (ch != '\\') {
                    out.append(ch);
                    continue;
                }
                if (exhausted()) {
                    throw new JsonException("转义序列在行尾截断");
                }
                char esc = text.charAt(cursor++);
                switch (esc) {
                    case '"':
                        out.append('"');
                        break;
                    case '\\':
                        out.append('\\');
                        break;
                    case '/':
                        out.append('/');
                        break;
                    case 'b':
                        out.append('\b');
                        break;
                    case 'f':
                        out.append('\f');
                        break;
                    case 'n':
                        out.append('\n');
                        break;
                    case 'r':
                        out.append('\r');
                        break;
                    case 't':
                        out.append('\t');
                        break;
                    case 'u':
                        if (cursor + 4 > text.length()) {
                            throw new JsonException("\\u 转义不足四位");
                        }
                        String hex = text.substring(cursor, cursor + 4);
                        cursor += 4;
                        try {
                            out.append((char) Integer.parseInt(hex, 16));
                        } catch (NumberFormatException rejected) {
                            throw new JsonException("\\u 转义不是十六进制：" + hex);
                        }
                        break;
                    default:
                        throw new JsonException("非法转义 \\" + esc);
                }
            }
        }

        Object number() throws JsonException {
            int start = cursor;
            if (!exhausted() && (text.charAt(cursor) == '-' || text.charAt(cursor) == '+')) {
                cursor++;
            }
            boolean floating = false;
            while (!exhausted()) {
                char ch = text.charAt(cursor);
                if (ch >= '0' && ch <= '9') {
                    cursor++;
                } else if (ch == '.' || ch == 'e' || ch == 'E' || ch == '-' || ch == '+') {
                    floating = floating || ch == '.' || ch == 'e' || ch == 'E';
                    cursor++;
                } else {
                    break;
                }
            }
            String literal = text.substring(start, cursor);
            if (literal.isEmpty()) {
                throw new JsonException("位置 " + start + " 不是合法的 JSON 值");
            }
            try {
                if (floating) {
                    return Double.valueOf(literal);
                }
                // 整数一律先按 long：见类注释第 2 条取舍。超出 long 的整数（自定义 MBean
                // 的 BigInteger）退回 double 并在调用方失去整数语义，这比解析失败好用，
                // 但绝不用 BigDecimal 假装无损。
                return Long.valueOf(literal);
            } catch (NumberFormatException overflow) {
                try {
                    return Double.valueOf(literal);
                } catch (NumberFormatException stillBad) {
                    throw new JsonException("数字字面量非法：" + literal);
                }
            }
        }

        void expect(String literal) throws JsonException {
            if (!text.startsWith(literal, cursor)) {
                throw new JsonException("位置 " + cursor + " 期望 " + literal);
            }
            cursor += literal.length();
        }
    }

    /**
     * JSON 的 {@code null} 与 Java 的 {@code null} 的显式区分。
     *
     * <p>解析结果里放这个哨兵，序列化时再写回 {@code null}。它的存在让
     * {@code map.get("k") == null} 能读出「没有这个键」，而 {@code instanceof JsonNull}
     * 读出「有键且值是 null」——{@code §13.1} 的 ABSENT 与「属性值为 null」正是两条
     * 不同的质量结论，编解码层必须能分辨。
     */
    public enum JsonNull {
        /** 唯一实例。 */
        INSTANCE;

        @Override
        public String toString() {
            return "null";
        }
    }
}
