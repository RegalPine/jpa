// POC-17 故障注入器（JPA-09-004 §20.2 的十一场景）。
//
// 纪律：
//   1. 分支名必须与 Rust 侧 `src/scenarios.rs::ALL[*].source_line` 逐字相同；
//      `selftest::injector_branch_count_matches_scenario_count` 会当场数
//      本文件里 `case "` 的出现次数并断言等于 11（P6 PD-25「6 vs 7 mode」的同形教训）。
//   2. 只用 Java 8 语法：同一份源码要能被 Temurin 21 arm64 与 Oracle 1.8.0_202
//      x86_64 各自编译运行（R-81 的两臂）。不用 var / switch 表达式 / 文本块。
//   3. 注入必须**可复现**：时长由命令行给定，不读环境、不联网、不依赖随机种子以外的
//      外部状态。随机只用于 S06 的尾延迟抽样，且固定 seed。
//   4. OTLP 由本进程自 instrument 落盘（-Djpa.otlp=<dir>），格式是 OTLP/JSON 的
//      resourceSpans/scopeSpans/spans 三层；这是 POC-12 已经验过的最小可用面，
//      不引任何 collector SDK（JPA-09-005 §4.1 零外部依赖）。
//
// 用法：java FaultApp <scenario> [seconds]
//   scenario ∈ spinCpuHotSpot churnGarbage retainObjects contendLock saturatePool
//              tailLatency inflateCallCost slowDownstream stallSafepoint mixFaults healthyBaseline

import java.io.BufferedWriter;
import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.nio.charset.Charset;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.ReentrantLock;

public final class FaultApp {

    /** 注入墙钟起点，供 OTLP 的 unixNano 换算（避免直接用 currentTimeMillis 的毫秒抖动）。 */
    private static final long WALL_BASE_MS = System.currentTimeMillis();
    private static final long NANO_BASE = System.nanoTime();

    private static final List<Span> SPANS = new ArrayList<Span>();
    private static final AtomicLong TRACE_SEQ = new AtomicLong();
    private static final AtomicLong SPAN_SEQ = new AtomicLong();

    /** S03 的保留锚点：只增不减的静态集合，这是「保留异常」的定义性特征。 */
    private static final List<byte[]> RETAINED = new ArrayList<byte[]>();

    /** S04/S10 的争用锁。 */
    private static final ReentrantLock CONTENDED = new ReentrantLock();

    private FaultApp() {
    }

    public static void main(String[] args) throws Exception {
        String mode = args.length > 0 ? args[0] : "healthyBaseline";
        int seconds = args.length > 1 ? Integer.parseInt(args[1]) : 25;
        long deadline = System.nanoTime() + seconds * 1000000000L;

        // 先落 PID，collect.sh 靠它做 jcmd / jstack 快照（System.out 重定向到文件时
        // 是块缓冲的，轮询不到，必须显式 flush）。
        File pidFile = new File(System.getProperty("jpa.pidfile", ""));
        if (pidFile.length() >= 0 && pidFile.getPath().length() > 0) {
            Writer w = new OutputStreamWriter(new FileOutputStream(pidFile), Charset.forName("UTF-8"));
            w.write("PID=" + currentPid() + "\n");
            w.close();
        }

        System.out.println("FAULTAPP mode=" + mode + " seconds=" + seconds);
        try {
            run(mode, deadline);
        } finally {
            File otlp = new File(System.getProperty("jpa.otlp", ""));
            if (otlp.getPath().length() > 0) {
                writeOtlp(otlp);
            }
            System.out.println("FAULTAPP DONE mode=" + mode + " spans=" + SPANS.size());
        }
    }

    private static void run(String mode, long deadline) throws Exception {
        switch (mode) {
            case "spinCpuHotSpot":
                spinCpuHotSpot(deadline);
                break;
            case "churnGarbage":
                churnGarbage(deadline);
                break;
            case "retainObjects":
                retainObjects(deadline);
                break;
            case "contendLock":
                contendLock(deadline);
                break;
            case "saturatePool":
                saturatePool(deadline);
                break;
            case "tailLatency":
                tailLatency(deadline);
                break;
            case "inflateCallCost":
                inflateCallCost(deadline);
                break;
            case "slowDownstream":
                slowDownstream(deadline);
                break;
            case "stallSafepoint":
                stallSafepoint(deadline);
                break;
            case "mixFaults":
                mixFaults(deadline);
                break;
            case "healthyBaseline":
                healthyBaseline(deadline);
                break;
            default:
                throw new IllegalArgumentException("unknown scenario: " + mode);
        }
    }

    /* ------------------------------------------------------------ 十一注入 */

    /** S01 CPU 热点：单方法内纯计算，栈顶自采样必然集中。 */
    private static void spinCpuHotSpot(long deadline) {
        long sink = 0L;
        while (System.nanoTime() < deadline) {
            sink += collatzChain(1000000L + (sink & 1023));
        }
        System.out.println("sink=" + sink);
    }

    /** S02 高频 GC：短命对象高分配率 + 小堆 ⇒ GC 次数与暂停占比同时抬高。 */
    private static void churnGarbage(long deadline) {
        long sink = 0L;
        while (System.nanoTime() < deadline) {
            byte[] trash = new byte[4096];
            sink += trash.length;
            String junk = "k" + sink;
            sink += junk.length();
            if ((sink & 0xFFFFF) == 0) {
                System.out.println("tick " + sink);
            }
        }
    }

    /** S03 内存保留异常：静态集合只增不减，回收后谷底不回落。 */
    private static void retainObjects(long deadline) {
        int rounds = 0;
        while (System.nanoTime() < deadline) {
            RETAINED.add(new byte[16384]);
            rounds++;
            // 每轮做一点无害分配，保证 young GC 持续发生（谷底的单调上升才是信号）。
            byte[] transient0 = new byte[8192];
            if (transient0.length != 8192) {
                throw new AssertionError();
            }
            if ((rounds & 0x3FF) == 0) {
                System.out.println("retained=" + RETAINED.size());
            }
        }
    }

    /** S04 锁竞争：8 线程抢同一把显式锁，持锁段做慢工作。 */
    private static void contendLock(long deadline) throws InterruptedException {
        ExecutorService pool = workers("pool-lock", 8);
        try {
            for (int i = 0; i < 64; i++) {
                final int round = i;
                pool.execute(new Runnable() {
                    public void run() {
                        holdAndWork(round);
                    }
                });
            }
            while (System.nanoTime() < deadline) {
                Thread.sleep(100L);
            }
        } finally {
            pool.shutdownNow();
        }
    }

    /** S05 线程池饱和：固定 4 线程 + 每任务睡眠 ⇒ 队列堆积、worker 全挂起、吞吐下降。 */
    private static void saturatePool(long deadline) throws InterruptedException {
        ExecutorService pool = workers("pool-sat", 4);
        long submitted = 0L;
        long completed = 0L;
        ConcurrentLinkedQueue<Long> dummy = new ConcurrentLinkedQueue<Long>();
        try {
            while (System.nanoTime() < deadline) {
                // 投递速度显著高于处理能力 ⇒ 无界队列堆积，这正是池饱和的定义面。
                for (int burst = 0; burst < 16; burst++) {
                    final long id = submitted++;
                    // 入队时刻必须记录：`jpa.pool.task` Span 的起点是**提交**而不是执行，
                    // 否则「排队等待」这一 S05 的核心特征在 OTLP 面上完全消失，
                    // 声明了 otlp.json 却只有执行时长 ⇒ 覆盖率好看但证据为空（首轮实测 0 span）。
                    final long queuedAt = System.nanoTime();
                    pool.execute(new Runnable() {
                        public void run() {
                            long started = System.nanoTime();
                            sleepMillis(180L);
                            dummy.add(Long.valueOf(id));
                            record("jpa.pool.task", queuedAt, System.nanoTime());
                            if ((started & 0x3F) == 0) {
                                record("jpa.queue.wait", queuedAt, started);
                            }
                        }
                    });
                }
                completed = dummy.size();
                if ((submitted & 0x1FF) == 0) {
                    System.out.println("submitted=" + submitted + " done=" + completed);
                }
                Thread.sleep(20L);
            }
        } finally {
            pool.shutdownNow();
        }
    }

    /** S06 请求尾延迟：98% 快 + 2% 极慢（固定 seed 可复现），并伴随一次 STW 型操作。 */
    private static void tailLatency(long deadline) {
        Random rnd = new Random(20261205L);
        long requests = 0L;
        while (System.nanoTime() < deadline) {
            long start = System.nanoTime();
            boolean tail = rnd.nextInt(100) < 2;
            if (tail) {
                sleepMillis(700L);
            } else {
                sleepMillis(4L);
            }
            record("jpa.request", start, System.nanoTime());
            requests++;
            if ((requests & 0x1F) == 0) {
                // STW 型操作：触发 safepoint 的线程枚举，使「尾延迟」有第二个可接受根因。
                enumerateThreads();
            }
        }
        System.out.println("requests=" + requests);
    }

    /** S07 方法调用开销增加：调用量不变、单次成本变贵，栈顶未必破线。 */
    private static void inflateCallCost(long deadline) {
        long sink = 0L;
        while (System.nanoTime() < deadline) {
            for (int call = 0; call < 200; call++) {
                sink += layerA(call);
            }
        }
        System.out.println("sink=" + sink);
    }

    /** S08 Trace 下游依赖延迟：子 Span 占父 Span 的比例被人为拉高，本地工作不变。 */
    private static void slowDownstream(long deadline) {
        long requests = 0L;
        while (System.nanoTime() < deadline) {
            Trace trace = newTrace();
            long rootStart = System.nanoTime();
            long downStart = System.nanoTime();
            sleepMillis(60L); // 下游：占父时长绝大多数
            long downEnd = System.nanoTime();
            trace.child("jpa.downstream", downStart, downEnd);
            long localStart = System.nanoTime();
            busyNanos(2000000L); // 本地：恒定小量
            long localEnd = System.nanoTime();
            trace.child("jpa.local", localStart, localEnd);
            trace.root(rootStart, System.nanoTime());
            requests++;
            if ((requests & 0x3F) == 0) {
                System.out.println("downstream requests=" + requests);
            }
        }
    }

    /** S09 Safepoint 时间异常：多核满载 + 反复强制 STW 操作 ⇒ 同步时间上升而 GC 暂停不升。 */
    private static void stallSafepoint(long deadline) throws InterruptedException {
        final AtomicLong stop = new AtomicLong();
        List<Thread> spinners = new ArrayList<Thread>();
        for (int i = 0; i < 8; i++) {
            Thread t = new Thread(new Runnable() {
                public void run() {
                    long sink = 0L;
                    while (stop.get() == 0L) {
                        sink += collatzChain(1000L + (sink & 511));
                    }
                }
            }, "spin-" + i);
            t.setDaemon(true);
            t.start();
            spinners.add(t);
        }
        try {
            while (System.nanoTime() < deadline) {
                enumerateThreads();
                Thread.sleep(5L);
            }
        } finally {
            stop.set(1L);
            for (Thread t : spinners) {
                t.join(2000L);
            }
        }
    }

    /** S10 多因素混合：GC 压力 + CPU 热点 + 锁竞争同时注入，并列候选是正解。 */
    private static void mixFaults(long deadline) throws InterruptedException {
        final AtomicLong stop = new AtomicLong();
        Thread churn = new Thread(new Runnable() {
            public void run() {
                long sink = 0L;
                while (stop.get() == 0L) {
                    sink += new byte[4096].length;
                }
            }
        }, "mix-churn");
        Thread cpu = new Thread(new Runnable() {
            public void run() {
                long sink = 0L;
                while (stop.get() == 0L) {
                    sink += collatzChain(1000L + (sink & 255));
                }
            }
        }, "mix-cpu");
        churn.setDaemon(true);
        cpu.setDaemon(true);
        churn.start();
        cpu.start();
        ExecutorService pool = workers("pool-mix", 6);
        try {
            while (System.nanoTime() < deadline) {
                for (int i = 0; i < 12; i++) {
                    final int round = i;
                    pool.execute(new Runnable() {
                        public void run() {
                            holdAndWork(round);
                        }
                    });
                }
                sleepMillis(30L);
            }
        } finally {
            pool.shutdownNow();
            stop.set(1L);
            churn.join(2000L);
            cpu.join(2000L);
        }
    }

    /** S11 负样本 / 健康基线：轻载、无阻塞、堆平稳 ⇒ 任何结论都是误报。 */
    private static void healthyBaseline(long deadline) {
        long sink = 0L;
        while (System.nanoTime() < deadline) {
            // 每轮 40ms 睡眠 + 60ms 极轻计算：吞吐稳定、无争用、无保留。
            sleepMillis(40L);
            for (int i = 0; i < 2000; i++) {
                sink += i;
            }
            if ((sink & 0xFFFFF) == 0) {
                System.out.println("tick");
            }
        }
    }

    /* ------------------------------------------------------------ 支撑函数 */

    private static void holdAndWork(int round) {
        CONTENDED.lock();
        try {
            busyNanos(1200000L + (round & 3) * 200000L);
        } finally {
            CONTENDED.unlock();
        }
    }

    /** 纯计算：把一个数推到 1，栈顶必然落在这里而不是 JDK 内部。 */
    private static long collatzChain(long seed) {
        long steps = 0L;
        long value = seed;
        while (value != 1L && steps < 100000L) {
            value = (value & 1L) == 0L ? value >>> 1 : 3L * value + 1L;
            steps++;
        }
        return steps;
    }

    private static long layerA(int call) {
        return layerB(call) + layerC(call);
    }

    private static long layerB(int call) {
        return stringCost("b-" + call) + stringCost("b2-" + call);
    }

    private static long layerC(int call) {
        return stringCost("c-" + call);
    }

    /** 每次调用做一点「贵但不集中」的工作：字符串拼接落在多个方法上。 */
    private static long stringCost(String seed) {
        StringBuilder sb = new StringBuilder(seed);
        for (int i = 0; i < 24; i++) {
            sb.append('-').append(i);
        }
        return sb.toString().hashCode();
    }

    private static void busyNanos(long nanos) {
        long until = System.nanoTime() + nanos;
        long sink = 0L;
        while (System.nanoTime() < until) {
            sink += System.nanoTime() & 1;
        }
        if (sink < 0L) {
            System.out.println("x");
        }
    }

    private static void sleepMillis(long millis) {
        try {
            Thread.sleep(millis);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    /** 强制一次 STW 的线程枚举（JFR/Safepoint 同步时间的可靠触发点）。 */
    private static void enumerateThreads() {
        try {
            java.lang.management.ThreadMXBean bean =
                    java.lang.management.ManagementFactory.getThreadMXBean();
            long[] ids = bean.getAllThreadIds();
            if (ids != null && ids.length < 0) {
                throw new AssertionError();
            }
            Thread.getAllStackTraces();
        } catch (Throwable ignored) {
            // 某些 JDK 上无权限：不猜结果，collect.sh 会在 meta.txt 记 NOT_SUPPORTED。
        }
    }

    private static ExecutorService workers(final String prefix, int size) {
        return Executors.newFixedThreadPool(size, new ThreadFactory() {
            private final AtomicLong seq = new AtomicLong();

            public Thread newThread(Runnable r) {
                Thread t = new Thread(r, prefix + "-" + seq.incrementAndGet());
                t.setDaemon(true);
                return t;
            }
        });
    }

    private static String currentPid() {
        // Java 8 没有 Process.pid()：从运行时名里取（"12345@host"）。
        String name = java.lang.management.ManagementFactory.getRuntimeMXBean().getName();
        int at = name.indexOf('@');
        return at > 0 ? name.substring(0, at) : name;
    }

    /* ------------------------------------------------------------ OTLP 面 */

    private static final class Span {
        final String traceId;
        final String spanId;
        final String parentSpanId;
        final String name;
        long startNano;
        long endNano;
        boolean root;

        Span(String traceId, String spanId, String parentSpanId, String name) {
            this.traceId = traceId;
            this.spanId = spanId;
            this.parentSpanId = parentSpanId;
            this.name = name;
            this.startNano = 0L;
            this.endNano = 0L;
            this.root = parentSpanId == null;
        }
    }

    /**
     * 一次请求的 Span 组。`parentSpanId` 必须指向父 Span 的 **spanId**（不是 traceId）——
     * `detector::observe_otlp_json` 按 spanId 建索引回查父时长，写错就永远算不出
     * downstream_share，而且不会报错，只会静默得 0（正是本 PoC 要防的那类假绿）。
     */
    private static final class Trace {
        final String traceId;
        final String rootSpanId;
        final List<String> childSpanIds = new ArrayList<String>();

        Trace(String traceId, String rootSpanId) {
            this.traceId = traceId;
            this.rootSpanId = rootSpanId;
        }

        void root(long start, long end) {
            Span s = new Span(traceId, rootSpanId, null, "jpa.entry");
            s.startNano = start;
            s.endNano = end;
            s.root = true;
            SPANS.add(s);
        }

        void child(String name, long start, long end) {
            String id = newSpan();
            Span s = new Span(traceId, id, rootSpanId, name);
            s.startNano = start;
            s.endNano = end;
            s.root = false;
            childSpanIds.add(id);
            SPANS.add(s);
        }
    }

    private static Trace newTrace() {
        return new Trace(String.format("%032x", Long.valueOf(TRACE_SEQ.incrementAndGet() * 7919L + 13L)),
                newSpan());
    }

    private static String newSpan() {
        return String.format("%016x", Long.valueOf(SPAN_SEQ.incrementAndGet() * 104729L + 7L));
    }

    /** 独立根 Span（S06 的尾延迟臂：只有服务端观测到的请求耗时，无子 Span）。 */
    private static void record(String name, long start, long end) {
        Span s = new Span(newTraceId(), newSpan(), null, name);
        s.startNano = start;
        s.endNano = end;
        s.root = true;
        SPANS.add(s);
    }

    private static String newTraceId() {
        return String.format("%032x", Long.valueOf(TRACE_SEQ.incrementAndGet() * 7919L + 13L));
    }

    /**
     * 落 OTLP/JSON。`unixNano` 由 (墙钟基准 + 单调纳秒偏移) 换算到微秒粒度，
     * 保证同一次运行内所有 Span 处在同一时钟域（跨源时钟偏差是 R-80 的落点，
     * 这里刻意不引入第二个时钟源）。
     */
    private static void writeOtlp(File dir) throws Exception {
        if (!dir.isDirectory() && !dir.mkdirs()) {
            System.err.println("OTLP_DIR_UNREACHABLE " + dir.getPath());
            return;
        }
        File out = new File(dir, "otlp.json");
        Writer raw = new OutputStreamWriter(new FileOutputStream(out), Charset.forName("UTF-8"));
        BufferedWriter w = new BufferedWriter(raw);
        w.write("{\"resourceSpans\":[{\"resource\":{\"attributes\":[");
        w.write("{\"key\":\"service.name\",\"value\":{\"stringValue\":\"jpa-poc-17\"}}");
        w.write("]},\"scopeSpans\":[{\"scope\":{\"name\":\"poc-17\"},\"spans\":[");
        for (int i = 0; i < SPANS.size(); i++) {
            Span s = SPANS.get(i);
            if (i > 0) {
                w.write(",");
            }
            w.write("{\"traceId\":\"" + s.traceId + "\"");
            w.write(",\"spanId\":\"" + s.spanId + "\"");
            if (s.parentSpanId != null && s.parentSpanId.length() > 0) {
                w.write(",\"parentSpanId\":\"" + s.parentSpanId + "\"");
            }
            w.write(",\"name\":\"" + s.name + "\",\"kind\":2");
            w.write(",\"startTimeUnixNano\":\"" + unixNano(s.startNano) + "\"");
            w.write(",\"endTimeUnixNano\":\"" + unixNano(s.endNano) + "\"");
            w.write(",\"status\":{\"code\":1}}");
        }
        w.write("]}]}]}\n");
        w.close();
        System.out.println("OTLP_WRITTEN " + out.getPath() + " spans=" + SPANS.size());
    }

    private static long unixNano(long monoNanos) {
        return WALL_BASE_MS * 1000000L + ((monoNanos - NANO_BASE) / 1000L) * 1000L;
    }
}
