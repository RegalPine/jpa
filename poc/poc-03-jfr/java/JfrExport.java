/*
 * POC-03 交叉验证第 (3) 层（计划 §2 / JPA-09-004 §6.4）。
 *
 * 走 JDK 自带的 jdk.jfr.consumer.RecordingFile 读取同一份 .jfr，把事件的时间、
 * 线程与标量字段导出成 JSON，交给 Rust 侧 crosscheck::compare_values 逐条对账。
 *
 * 证据边界（必须写进报告）：RecordingFile 与 `jfr` 命令行、与自研解码器读的是
 * 同一份 JDK 格式理解（jdk.jfr.internal.consumer），因此本层只能证明
 * 「同一理解下两处实现一致」，不能证明该理解本身正确；格式理解由第 (4) 层
 * 字节级 golden 期望承担。运行方式（无需先编译）：
 *
 *   java JfrExport.java recording.jfr --limit 4000 \
 *        --out poc/reports/data/POC-03-gd001-export.json
 *
 * 退出码：0 成功；1 读取失败；2 参数错误。
 */

import java.io.BufferedWriter;
import java.io.IOException;
import java.io.PrintWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Instant;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeSet;

import jdk.jfr.ValueDescriptor;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordedThread;
import jdk.jfr.consumer.RecordingFile;

public final class JfrExport {

    public static void main(String[] args) {
        Path file = null;
        int limit = 0;
        Set<String> types = new TreeSet<>();
        Path out = null;
        for (int i = 0; i < args.length; i++) {
            switch (args[i]) {
                case "--limit":
                    limit = Integer.parseInt(args[++i]);
                    break;
                case "--types":
                    for (String t : args[++i].split(",")) {
                        types.add(t.trim());
                    }
                    break;
                case "--out":
                    out = Path.of(args[++i]);
                    break;
                default:
                    if (file != null) {
                        System.err.println("多余参数：" + args[i]);
                        System.exit(2);
                    }
                    file = Path.of(args[i]);
            }
        }
        if (file == null) {
            System.err.println("用法：java JfrExport.java <file.jfr> [--limit N] [--types a,b] [--out f]");
            System.exit(2);
        }
        PrintWriter w = null;
        try {
            if (out != null) {
                w = new PrintWriter(Files.newBufferedWriter(out, StandardCharsets.UTF_8));
            } else {
                w = new PrintWriter(new BufferedWriter(new java.io.OutputStreamWriter(System.out, StandardCharsets.UTF_8)));
            }
            int[] emitted = export(file, types, limit, w);
            System.err.println("导出事件 " + emitted[0] + " 条，跳过 " + emitted[1] + " 条（--limit/--types）");
            w.flush();
        } catch (IOException e) {
            System.err.println("读取失败：" + e.getMessage());
            System.exit(1);
        } finally {
            if (w != null && out != null) {
                w.close();
            } else if (w != null) {
                w.flush();
            }
        }
    }

    /** 逐事件写出 JSON；返回 {已写, 跳过}。 */
    static int[] export(Path file, Set<String> types, int limit, PrintWriter w) throws IOException {
        long total = 0;
        int written = 0;
        Map<String, Integer> perType = new LinkedHashMap<>();
        // \u5148\u5199 events\uff0c\u7edf\u8ba1\u5b57\u6bb5\u653e\u5728\u5c3e\u90e8\uff1aJSON \u5bf9\u8c61\u65e0\u987a\u5e8f\u8981\u6c42\uff0c\u907f\u514d\u4e3a\u4e86\u603b\u6570\u5148\u7f13\u51b2\u5168\u90e8\u4e8b\u4ef6\u3002
        w.println("{\"events\":[");
        try (RecordingFile rf = new RecordingFile(file)) {
            boolean first = true;
            while (rf.hasMoreEvents()) {
                RecordedEvent e = rf.readEvent();
                total++;
                String name = e.getEventType().getName();
                if (!types.isEmpty() && !types.contains(name)) {
                    continue;
                }
                int seen = perType.merge(name, 1, Integer::sum);
                if (limit > 0 && seen > limit) {
                    continue;
                }
                if (!first) {
                    w.println(",");
                }
                first = false;
                w.print(toJson(e, name));
                written++;
            }
        }
        w.println();
        w.println("],\"version\":1,\"totalRead\":" + total + ",\"written\":" + written + "}");
        System.err.println("RecordingFile 读到事件 " + total + " 条");
        return new int[] { written, (int) (total - written) };
    }

    static String toJson(RecordedEvent e, String name) {
        StringBuilder sb = new StringBuilder();
        sb.append("  {\"type\":\"").append(esc(name)).append('"');
        sb.append(",\"startNanos\":").append(toNanos(e.getStartTime()));
        sb.append(",\"durationNanos\":").append(e.getDuration().toNanos());
        RecordedThread t = safeThread(e);
        if (t != null) {
            // osName / javaName 是 java.lang.Thread 的两个不同字段（GD-001 metadata：
            // osName, osThreadId, javaName, javaThreadId, group, virtual）；
            // 只导出 getJavaName() 会让对拿我们的 osName 去比他们的 javaName。
            // getter 返回 null 时写 JSON null，与自研侧 Value::Null 对齐。
            sb.append(",\"thread\":").append(jsonString(t.getJavaName()));
            sb.append(",\"osThread\":").append(jsonString(t.getOSName()));
            // id 取原始字段值，不用 getOSThreadId()/getJavaThreadId()——后者会把
            // 虚拟线程和 0 归一成 -1，那是 JDK 的展示口径而不是字节里的值。
            sb.append(",\"javaThreadId\":").append(rawLong(t, "javaThreadId"));
            sb.append(",\"osThreadId\":").append(rawLong(t, "osThreadId"));
            sb.append(",\"virtual\":").append(Boolean.toString(t.isVirtual()));
        }
        List<String> parts = new ArrayList<>();
        for (ValueDescriptor f : e.getFields()) {
            Object v;
            try {
                v = e.getValue(f.getName());
            } catch (RuntimeException ex) {
                continue;
            }
            String enc = scalar(v);
            if (enc != null) {
                parts.add("\"" + esc(f.getName()) + "\":" + enc);
            }
        }
        if (!parts.isEmpty()) {
            sb.append(",\"fields\":{").append(String.join(",", parts)).append('}');
        }
        sb.append('}');
        return sb.toString();
    }

    /** 只导出标量与字符串；结构体/数组交给报告按类型抽样人工确认（Rust 侧同口径）。 */
    static String scalar(Object v) {
        if (v == null) {
            return "null";
        }
        if (v instanceof Boolean b) {
            return b.toString();
        }
        if (v instanceof Integer || v instanceof Long || v instanceof Short || v instanceof Byte) {
            return v.toString();
        }
        if (v instanceof Double d) {
            return d.isNaN() || d.isInfinite() ? "null" : d.toString();
        }
        if (v instanceof Float f) {
            return f.isNaN() || f.isInfinite() ? "null" : f.toString();
        }
        if (v instanceof Character c) {
            return "\"" + esc(String.valueOf(c)) + "\"";
        }
        if (v instanceof Instant i) {
            return Long.toString(toNanos(i));
        }
        if (v instanceof String s) {
            return "\"" + esc(s) + "\"";
        }
        return null;
    }

    static long toNanos(Instant i) {
        return i.getEpochSecond() * 1_000_000_000L + i.getNano();
    }

    static long rawLong(RecordedThread t, String name) {
        try {
            Object v = t.getValue(name);
            return v instanceof Number n ? n.longValue() : 0L;
        } catch (RuntimeException ex) {
            return 0L;
        }
    }

    /** JSON 字符串字面量；null 原样写 null。 */
    static String jsonString(String s) {
        return s == null ? "null" : "\"" + esc(s) + "\"";
    }

    static RecordedThread safeThread(RecordedEvent e) {
        try {
            return e.getThread();
        } catch (RuntimeException ex) {
            return null;
        }
    }

    static String esc(String s) {
        StringBuilder sb = new StringBuilder(s.length() + 8);
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"' -> sb.append("\\\"");
                case '\\' -> sb.append("\\\\");
                case '\n' -> sb.append("\\n");
                case '\r' -> sb.append("\\r");
                case '\t' -> sb.append("\\t");
                default -> {
                    if (c < 0x20) {
                        sb.append(String.format("\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
                }
            }
        }
        return sb.toString();
    }
}
