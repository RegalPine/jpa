import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.ForkJoinPool;
import java.util.concurrent.ForkJoinWorkerThread;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.locks.LockSupport;
import java.util.concurrent.locks.ReentrantLock;

/**
 * POC-12 测试应用（JPA-09-004 §15.2 八项组件 + §15.3 十项关联数据 + §15.5 五条通过条件的负样本）。
 *
 * <p>八项组件逐个落地，缺一项就必须在报告里写明，不得用「类似实现」代替：
 * <ol>
 *   <li>HTTP Server —— {@code com.sun.net.httpserver}（JDK 内置，不引依赖）</li>
 *   <li>HTTP Client —— {@code java.net.http.HttpClient}，跨线程传上下文</li>
 *   <li>Executor —— 单 worker 的 {@code ThreadPoolExecutor}（复用是刻意的，见负样本 N1）</li>
 *   <li>CompletableFuture —— {@code runAsync/thenRunAsync} 换池</li>
 *   <li>ForkJoinPool —— 自建实例 + 命名 ThreadFactory（不用 commonPool，线程名要可判读）</li>
 *   <li>数据库访问模拟 —— CLIENT Span + 真实持锁窗口（喂 JFR 锁事件与 {@code jstack -l}）</li>
 *   <li>消息处理模拟 —— PRODUCER/CONSUMER 跨线程，只有 Span Link 没有父子</li>
 *   <li>虚拟线程任务 —— {@code newVirtualThreadPerTaskExecutor}，tid 与平台线程交叠</li>
 * </ol>
 *
 * <p>负样本 N1~N3 + N6 对应 §15.5 五条通过条件的输入面，每条都在 {@code groundtruth.json}
 * 里留了期望，因此评测器拿的是 JVM 侧真值，不是自己解码出来的结果。
 * N4/N5（已观测 vs 推断分区）由 {@code jpa.propagation} 属性承载，不另造样本。
 */
public final class TraceWorkload {

    static final String METHOD_ROOT = "com.acme.order.OrderController#submit";
    static final String METHOD_DB = "com.acme.order.OrderRepository#insert";
    static final String METHOD_RISK = "com.acme.order.RiskService#evaluate";
    static final String METHOD_AUDIT = "com.acme.order.AuditService#record";
    static final String METHOD_NOTIFY = "com.acme.order.NotifyService#dispatch";

    static final Object MONITOR = new Object();
    static final ReentrantLock AQS_LOCK = new ReentrantLock();
    /** 快照窗口专用锁：与业务路径上的 {@link #AQS_LOCK} 分开，避免把 handler 卡住。 */
    static final ReentrantLock SNAPSHOT_LOCK = new ReentrantLock();
    static final LinkedBlockingQueue<String[]> MQ = new LinkedBlockingQueue<>();

    /** 池句柄：handler 线程拿不到 main 的局部变量，用静态袋传（仅测试应用可接受）。 */
    static final class Pools {
        static ThreadPoolExecutor biz;
        static ThreadPoolExecutor other;
        static ForkJoinPool fjp;
    }

    /** 冻结门禁：必须在 export 前置 false。
     *
     * <p>这不是可选项：三个后台线程会持续建 Span，不先收敛就导出，
     * 同一次运行里三份导出件（JSON / numeric JSON / pb）的 Span 数会互相不同——
     * 而 golden 锚点要求逐数一致。（本次采集实测到 53 vs 54 的差异，就是这么来的。）
     */
    static volatile boolean RUNNING = true;

    public static void main(String[] args) throws Exception {
        Path out = Path.of(args.length > 0 ? args[0] : "fixtures/otlp");
        int rounds = args.length > 1 ? Integer.parseInt(args[1]) : 3;
        Otel.init();

        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        int port = server.getAddress().getPort();
        server.createContext("/order", TraceWorkload::handle);
        server.createContext("/blind", TraceWorkload::handle);
        server.setExecutor(Executors.newFixedThreadPool(4, named("http-worker-")));
        server.start();
        System.out.println("PID=" + ProcessHandle.current().pid() + " PORT=" + port);
        // 重定向到文件时 System.out 是块缓冲的，采集脚本轮询不到这一行（实测拿不到 PID）；
        // 所以同时落一个无缓冲的小文件（与 meta.txt 同层），脚本以它为准。
        try {
            java.nio.file.Files.writeString(out.resolveSibling("app.pid"),
                    "PID=" + ProcessHandle.current().pid() + " PORT=" + port + "\n");
        } catch (IOException ignore) {}

        HttpClient client = HttpClient.newBuilder()
                .executor(Executors.newFixedThreadPool(2, named("http-client-")))
                .connectTimeout(Duration.ofSeconds(5)).build();

        // 单 worker 池：池复用是负样本 N1 的构造前提，不能改成多 worker
        ThreadPoolExecutor bizPool = new ThreadPoolExecutor(1, 1, 0L, TimeUnit.MILLISECONDS,
                new LinkedBlockingQueue<>(), named("biz-pool-"));
        ThreadPoolExecutor otherPool = new ThreadPoolExecutor(2, 2, 0L, TimeUnit.MILLISECONDS,
                new LinkedBlockingQueue<>(), named("other-pool-"));
        ForkJoinPool fjp = new ForkJoinPool(2, namedFjp("fjp-worker-"), null, false);
        Pools.biz = bizPool;
        Pools.other = otherPool;
        Pools.fjp = fjp;

        ExecutorService vtExecutor = Executors.newVirtualThreadPerTaskExecutor();
        Thread mqConsumer = new Thread(TraceWorkload::mqConsumerLoop, "mq-consumer-0");
        mqConsumer.setDaemon(true);
        mqConsumer.start();
        Thread contender = new Thread(TraceWorkload::lockContenderLoop, "lock-contender-0");
        contender.setDaemon(true);
        contender.start();
        Thread maintenance = new Thread(TraceWorkload::maintenanceLoop, "housekeeping-0");
        maintenance.setDaemon(true);
        maintenance.start();
        // 快照窗口：持有 ReentrantLock 6s，让 jstack -l 的 Locked ownable synchronizers 必然非空
        // （R-31 的量化面：只有 -l 才输出该段，且没一个固定窗口就会采到「全 None」的假正常）
        Thread aqsHolder = new Thread(TraceWorkload::snapshotLockHolder, "aqs-holder-0");
        aqsHolder.setDaemon(true);
        aqsHolder.start();
        Thread aqsWaiter = new Thread(TraceWorkload::snapshotLockWaiter, "aqs-waiter-0");
        aqsWaiter.setDaemon(true);
        aqsWaiter.start();
        Thread gcPressure = new Thread(TraceWorkload::gcPressureLoop, "gc-pressure-0");
        gcPressure.setDaemon(true);
        gcPressure.start();
        for (int i = 0; i < rounds; i++) {
            runExplicitChain(client, "http://127.0.0.1:" + port + "/order", vtExecutor, i);
            runBlindRequest(client, "http://127.0.0.1:" + port + "/blind", i);
            runPoolReuseNegative(client, "http://127.0.0.1:" + port + "/order", bizPool, i);
            runOrphanNegative(i);
            runMissingThreadName(fjp, i);
            sleep(80);
        }

        sleep(500);
        // 先冻结后台产 Span 的线程，再导出；否则三份件互不对齐
        RUNNING = false;
        try { mqConsumer.join(2_000); } catch (InterruptedException ignore) {}
        try { contender.join(2_000); } catch (InterruptedException ignore) {}
        try { maintenance.join(2_000); } catch (InterruptedException ignore) {}
        try { aqsHolder.join(2_000); } catch (InterruptedException ignore) {}
        try { aqsWaiter.join(2_000); } catch (InterruptedException ignore) {}
        try { gcPressure.join(2_000); } catch (InterruptedException ignore) {}
        server.stop(0);
        bizPool.shutdownNow();
        otherPool.shutdownNow();
        fjp.shutdownNow();
        vtExecutor.shutdownNow();
        Thread.sleep(300);

        Otel.export(out);
        System.out.println("EXPORTED total=" + Otel.totalSpanCount() + " exported=" + Otel.exportedSpanCount()
                + " dropped=" + Otel.droppedSpanIds().size()
                + " background_stopped=" + (!mqConsumer.isAlive() && !contender.isAlive() && !maintenance.isAlive()));
        System.exit(0);
    }

    // ── 组件 1+2：HTTP Client 显式带头 → Server handler 在另一线程续上同一 Trace ──
    static void runExplicitChain(HttpClient client, String url, ExecutorService vtExecutor, int round) {
        Thread caller = new Thread(() -> {
            try (Otel.Scope root = Otel.startNewTrace("caller POST /order", Otel.Kind.INTERNAL)
                    .attr("jpa.method", METHOD_ROOT).attr("jpa.propagation", "origin")) {
                tagThread(root);
                try (Otel.Scope cl = Otel.start("http-client GET /order", Otel.Kind.CLIENT)
                        .attr("jpa.method", METHOD_ROOT).attr("jpa.propagation", "explicit")) {
                    tagThread(cl);
                    HttpRequest req = HttpRequest.newBuilder(URI.create(url))
                            .timeout(Duration.ofSeconds(5))
                            .header("traceparent", cl.traceIdHex() + "-" + cl.spanIdHex())
                            .GET().build();
                    try {
                        HttpResponse<String> resp = client.send(req, HttpResponse.BodyHandlers.ofString());
                        cl.attr("http.response.status_code", resp.statusCode());
                    } catch (Exception e) {
                        root.error().attr("error.type", e.getClass().getName());
                    }
                }
                // 组件 8：虚拟线程任务挂在同一 Trace 下（显式传播，身份要与平台线程分开）
                Otel.Ctx ctx = Otel.capture();
                List<java.util.concurrent.Future<?>> vts = new ArrayList<>();
                for (int k = 0; k < 4; k++) {
                    final int idx = k;
                    vts.add(vtExecutor.submit(() -> Otel.runWith(ctx, () -> {
                        try (Otel.Scope v = Otel.start("virtual-thread-task-" + idx, Otel.Kind.INTERNAL)
                                .attr("jpa.method", METHOD_NOTIFY).attr("jpa.propagation", "captured")) {
                            tagThread(v);
                            busy(6);
                        }
                    })));
                }
                for (var f : vts) {
                    try { f.get(3, TimeUnit.SECONDS); } catch (Exception ignore) {}
                }
            }
        }, "caller-" + round);
        caller.start();
        try { caller.join(20_000); } catch (InterruptedException ignore) {}
    }

    /** 服务端 handler：入口线程无上下文，父子关系只能来自请求头（策略 1 的真实跳线程面）。 */
    static void handle(HttpExchange ex) {
        String header = ex.getRequestHeaders().getFirst("traceparent");
        String path = ex.getRequestURI().getPath();
        // handler 线程起点无上下文（HttpServer 的业务线程池不会继承调用方 ThreadLocal）
        body(header, path, ex).run();
    }

    static Runnable body(String header, String path, HttpExchange ex) {
        return () -> {
            if (header != null && header.contains("-")) {
                String[] parts = header.split("-");
                byte[] tid = hexToBytes(parts[0]);
                byte[] psid = hexToBytes(parts[1]);
                try (Otel.Scope srv = Otel.startWithParent(tid, psid, "server " + path, Otel.Kind.SERVER)
                        .attr("jpa.method", METHOD_ROOT).attr("jpa.propagation", "http_header")
                        .attr("http.request.header.traceparent", header)) {
                    tagThread(srv);
                    srv.event("dispatch", Map.of("stage", "enter"));
                    dbAccess();
                    asyncFanout();
                    mqProduce();
                    srv.event("dispatch", Map.of("stage", "exit"));
                }
            } else {
                // 负样本 N6（§15.4 策略 6）：入站无上下文 → 只能起新 Trace 并显式标「无传播依据」
                try (Otel.Scope srv = Otel.startNewTrace("server " + path + " (no-context)", Otel.Kind.SERVER)
                        .attr("jpa.method", METHOD_ROOT).attr("jpa.propagation", "none")) {
                    tagThread(srv);
                    srv.attr("jpa.context_missing", true);
                    dbAccess();
                }
            }
            byte[] b = "ok".getBytes();
            try {
                ex.sendResponseHeaders(200, b.length);
                ex.getResponseBody().write(b);
            } catch (IOException ignore) {
            } finally {
                ex.close();
            }
        };
    }

    /** 组件 3 + 4 + 5：同一条 Trace 扇出到三种执行载体，各自带显式上下文。 */
    static void asyncFanout() {
        Otel.Ctx ctx = Otel.capture();
        // 组件 3：ThreadPoolExecutor（复用同一 worker）
        Pools.biz.execute(() -> Otel.runWith(ctx, () -> {
            try (Otel.Scope sc = Otel.start("pool-task audit", Otel.Kind.INTERNAL)
                    .attr("jpa.method", METHOD_AUDIT).attr("jpa.propagation", "captured")) {
                tagThread(sc);
                busy(10);
            }
        }));
        // 组件 4：CompletableFuture 两段，换池执行
        try {
            CompletableFuture
                    .runAsync(() -> Otel.runWith(ctx, () -> {
                        try (Otel.Scope sc = Otel.start("cf-supply", Otel.Kind.INTERNAL)
                                .attr("jpa.method", METHOD_RISK).attr("jpa.propagation", "completion-stage")) {
                            tagThread(sc);
                            busy(5);
                        }
                    }), Pools.other)
                    .thenRunAsync(() -> Otel.runWith(ctx, () -> {
                        try (Otel.Scope sc = Otel.start("cf-stage risk", Otel.Kind.INTERNAL)
                                .attr("jpa.method", METHOD_RISK).attr("jpa.propagation", "completion-stage")) {
                            tagThread(sc);
                            busy(8);
                        }
                    }), Pools.other)
                    .get(3, TimeUnit.SECONDS);
        } catch (Exception ignore) {}
        // 组件 5：ForkJoinPool 自建实例
        try {
            fjpGet(ctx);
        } catch (Exception ignore) {}
    }

    static void fjpGet(Otel.Ctx ctx) throws Exception {
        Pools.fjp.submit(() -> {
            Otel.runWith(ctx, () -> {
                try (Otel.Scope sc = Otel.start("fjp-root", Otel.Kind.INTERNAL)
                        .attr("jpa.method", METHOD_RISK).attr("jpa.propagation", "captured")) {
                    tagThread(sc);
                    busy(6);
                }
            });
            return null;
        }).get(3, TimeUnit.SECONDS);
    }

    /** 组件 6：DB 访问模拟，持锁窗口与竞争线程同窗（供 JFR 锁事件与 jstack -l 对齐）。 */
    static void dbAccess() {
        try (Otel.Scope sc = Otel.start("db insert (simulated)", Otel.Kind.CLIENT)
                .attr("jpa.method", METHOD_DB).attr("jpa.propagation", "explicit")
                .attr("db.system", "h2")
                .attr("db.statement", "INSERT INTO orders(id, amount) VALUES(?, ?)")) {
            tagThread(sc);
            // 持有 monitor 一小段，另一线程正在等它 → jdk.JavaMonitorEnter
            synchronized (MONITOR) {
                sc.attr("jpa.lock.monitor", "0x" + Integer.toHexString(System.identityHashCode(MONITOR)));
                busy(14);
            }
            // 持有 AQS 锁 → jstack -l 的 Locked ownable synchronizers 才有内容
            AQS_LOCK.lock();
            try {
                sc.attr("jpa.lock.aqs", "0x" + Integer.toHexString(System.identityHashCode(AQS_LOCK)));
                busy(10);
            } finally {
                AQS_LOCK.unlock();
            }
        }
    }

    /** 组件 7：消息处理——生产与消费跨线程，只有 Span Link，没有父子（异步解耦的真实形态）。 */
    static void mqProduce() {
        try (Otel.Scope p = Otel.start("mq produce audit-event", Otel.Kind.PRODUCER)
                .attr("jpa.method", METHOD_NOTIFY).attr("jpa.propagation", "explicit")
                .attr("messaging.system", "in-memory-queue")
                .attr("messaging.destination.name", "audit")) {
            tagThread(p);
            MQ.offer(new String[] { p.traceIdHex(), p.spanIdHex() });
        }
    }

    /** 快照窗口内占住一把 ownable 锁，并挂上自己的 Span（供锁事件×Span 时间窗对齐）。 */
    static void snapshotLockHolder() {
        SNAPSHOT_LOCK.lock();
        try (Otel.Scope sc = Otel.startNewTrace("aqs-holder-window", Otel.Kind.INTERNAL)
                .attr("jpa.method", "com.acme.internal.LockHolder#holdWindow").attr("jpa.propagation", "none")
                .attr("jpa.lock.holds", "1")
                .attr("jpa.lock.aqs", "0x" + Integer.toHexString(System.identityHashCode(SNAPSHOT_LOCK)))) {
            tagThread(sc);
            busy(6_000);
        } finally {
            SNAPSHOT_LOCK.unlock();
        }
    }

    /** 同窗口内在该锁上排队 → jstack -l 里形成「等待者 + 持有者」对，并产生 ThreadPark 事件。 */
    static void snapshotLockWaiter() {
        while (RUNNING) {
            SNAPSHOT_LOCK.lock();
            try { busy(1); } finally { SNAPSHOT_LOCK.unlock(); }
            busy(5);
        }
    }

    /** 持续的分配压力：让观测窗口内真的出现多次 GC（只有 1 次 GC 就不能声称「GC 事件有真实来源」）。 */
    static void gcPressureLoop() {
        List<byte[]> keep = new ArrayList<>();
        while (RUNNING) {
            // 1 MiB / 5 ms ≈ 200 MB/s：上一版 256 KiB / 12 ms 在整个窗口内只逼出 2 次 GC，
            // 不足以声称「GC 事件有真实来源」，所以把速率提到个位数秒内能看到多次 young GC
            byte[] b = new byte[1024 * 1024];
            for (int i = 0; i < b.length; i += 4096) b[i] = 1;
            keep.add(b);
            if (keep.size() > 48) keep.clear();
            sleep(5);
        }
    }

    static void mqConsumerLoop() {
        while (RUNNING && !Thread.currentThread().isInterrupted()) {
            String[] m;
            try { m = MQ.poll(200, TimeUnit.MILLISECONDS); } catch (InterruptedException e) { return; }
            if (m == null) continue;
            LockSupport.parkNanos(1_000_000L);              // 1 ms，制造 jdk.ThreadPark 事件
            try (Otel.Scope c = Otel.startNewTrace("mq consume audit-event", Otel.Kind.CONSUMER)
                    .attr("jpa.method", METHOD_NOTIFY).attr("jpa.propagation", "link_only")
                    .attr("messaging.operation", "process")) {
                tagThread(c);
                c.link(hexToBytes(m[0]), hexToBytes(m[1]), Map.of("messaging.operation", "process"));
                busy(5);
            }
        }
    }

    /** 竞争线程：与业务持锁窗口重叠，产生真实的 monitor 等待与 park。 */
    static void lockContenderLoop() {
        int n = 0;
        while (RUNNING && !Thread.currentThread().isInterrupted()) {
            try {
                synchronized (MONITOR) { busy(3); }
                if (AQS_LOCK.tryLock(2, TimeUnit.MILLISECONDS)) { AQS_LOCK.unlock(); }
                LockSupport.parkNanos(3_000_000L);
                if (n % 25 == 0) {
                    Otel.runWith(null, () -> {
                        try (Otel.Scope sc = Otel.startNewTrace("contender-churn", Otel.Kind.INTERNAL)
                                .attr("jpa.method", "com.acme.internal.Churn#run").attr("jpa.propagation", "none")) {
                            tagThread(sc);
                            byte[] garbage = new byte[64 * 1024];   // 喂 GC 事件
                            for (int i = 0; i < garbage.length; i += 4096) garbage[i] = 1;
                            sc.attr("jpa.garbage.bytes", garbage.length);
                            busy(2);
                        }
                    });
                }
            } catch (Exception e) { return; }
            n++;
        }
    }

    /** 负样本 N4（时间重叠≠因果）：后台维护 Trace 与业务 Trace 同时段但无任何关联。 */
    static void maintenanceLoop() {
        while (RUNNING && !Thread.currentThread().isInterrupted()) {
            try (Otel.Scope sc = Otel.startNewTrace("housekeeping", Otel.Kind.INTERNAL)
                    .attr("jpa.method", "com.acme.internal.Housekeeping#sweep").attr("jpa.propagation", "none")) {
                tagThread(sc);
                sc.attr("jpa.independent_trace", true);
                busy(45);
            } catch (Exception e) { return; }
        }
    }

    /** 负样本 N6：入站请求不带任何上下文头，服务端的归属结论只能靠降级关联。 */
    static void runBlindRequest(HttpClient client, String url, int round) {
        try {
            HttpResponse<String> r = client.send(
                    HttpRequest.newBuilder(URI.create(url)).timeout(Duration.ofSeconds(5)).GET().build(),
                    HttpResponse.BodyHandlers.ofString());
            Otel.truth("no_context_request", Map.of("round", round, "status", r.statusCode(), "url", url));
        } catch (Exception ignore) {}
    }

    // ── 负样本 N1：同一 worker 先后跑两个请求，只按线程+时间窗必须会错归属 ──────
    static void runPoolReuseNegative(HttpClient client, String url, ThreadPoolExecutor biz, int round) {
        String key = "pool-reuse-" + round;
        // A：慢任务，占住唯一 worker；它的窗口在 B 开始后仍未结束
        Otel.Ctx ctxA = newTraceCtx();
        biz.execute(() -> Otel.runWith(ctxA, () -> {
            try (Otel.Scope sc = Otel.start("pool-task A (slow)", Otel.Kind.INTERNAL)
                    .attr("jpa.method", METHOD_AUDIT).attr("jpa.negative", key)
                    .attr("jpa.propagation", "captured").attr("jpa.negative_role", "victim_owner")) {
                tagThread(sc);
                busy(150);
            }
        }));
        sleep(15);
        // B：A 之后入队的快任务，落同一个 worker；B 的窗口整体落在 A 的窗口之内
        Otel.Ctx ctxB = newTraceCtx();
        biz.execute(() -> Otel.runWith(ctxB, () -> {
            try (Otel.Scope sc = Otel.start("pool-task B (fast)", Otel.Kind.INTERNAL)
                    .attr("jpa.method", METHOD_AUDIT).attr("jpa.negative", key)
                    .attr("jpa.propagation", "captured").attr("jpa.negative_role", "should_not_inherit_A")) {
                tagThread(sc);
                busy(20);
            }
        }));
        String a = Otel.hex(ctxA.traceId);
        String b = Otel.hex(ctxB.traceId);
        Otel.truth("pool_reuse_case", Map.of("key", key, "worker", "biz-pool-0", "trace_a", a, "trace_b", b));
        try {
            client.sendAsync(HttpRequest.newBuilder(URI.create(url + "?probe=1")).GET().build(),
                    HttpResponse.BodyHandlers.ofString());
        } catch (Exception ignore) {}
    }

    /** 负样本 N2：父 Span 被丢弃，子 Span 的 parentSpanId 指向不存在的 Span（不得伪造补齐）。 */
    static void runOrphanNegative(int round) {
        String key = "orphan-parent-" + round;
        try (Otel.Scope p = Otel.startNewTrace("orphan-parent (dropped)", Otel.Kind.SERVER)
                .attr("jpa.negative", key).attr("jpa.propagation", "explicit")) {
            tagThread(p);
            String parentHex = p.spanIdHex();
            String traceHex = p.traceIdHex();
            p.dropFromExport();                 // P 不进导出流，G 的 parent 就是悬空引用
            try (Otel.Scope g = Otel.start("orphan-grandchild", Otel.Kind.INTERNAL)
                    .attr("jpa.negative", key).attr("jpa.propagation", "explicit")
                    .attr("jpa.expected_orphan_of", parentHex)) {
                tagThread(g);
                Otel.truth("orphan_case", Map.of("key", key, "missing_parent", parentHex,
                        "orphan_span", g.spanIdHex(), "trace", traceHex));
                busy(6);
            }
        }
    }

    /** 负样本 N3：Span 不记录线程名（策略 2 必须显式判「无法按线程关联」，不得猜）。 */
    static void runMissingThreadName(ForkJoinPool fjp, int round) {
        String key = "missing-thread-" + round;
        Otel.Ctx ctx = newTraceCtx();
        fjp.execute(() -> Otel.runWith(ctx, () -> {
            try (Otel.Scope sc = Otel.start("span-without-thread-name", Otel.Kind.INTERNAL)
                    .attr("jpa.negative", key).attr("jpa.method", METHOD_NOTIFY)) {
                sc.omitThreadName();            // 只抹线程名，tid 保留
                sc.attr("jpa.tid", Thread.currentThread().threadId());
                sc.attr("jpa.tid_present_only", true);
                busy(10);
            }
        }));
        Otel.truth("missing_thread_case", Map.of("key", key, "trace", Otel.hex(ctx.traceId)));
    }

    static Otel.Ctx newTraceCtx() { return Otel.traceCtxOf(Otel.newTraceId(), null); }

    // ── 工具 ────────────────────────────────────────────────────────────────
    static void tagThread(Otel.Scope sc) {
        Thread t = Thread.currentThread();
        sc.attr("jpa.thread", t.getName()).attr("jpa.tid", t.threadId());
        if (t.isVirtual()) sc.attr("jpa.virtual", true);
    }

    static void busy(long ms) {
        long until = System.nanoTime() + ms * 1_000_000L;
        double x = 0;
        while (System.nanoTime() < until) { for (int i = 0; i < 2000; i++) x += Math.sqrt(i); }
        if (x < 0) System.out.print("");
    }

    static void sleep(long ms) {
        try { Thread.sleep(ms); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
    }

    static byte[] hexToBytes(String s) {
        byte[] b = new byte[s.length() / 2];
        for (int i = 0; i < b.length; i++) {
            b[i] = (byte) Integer.parseInt(s.substring(i * 2, i * 2 + 2), 16);
        }
        return b;
    }

    static ThreadFactory named(String prefix) {
        AtomicInteger n = new AtomicInteger();
        return r -> { Thread t = new Thread(r, prefix + n.getAndIncrement()); t.setDaemon(true); return t; };
    }

    static ForkJoinPool.ForkJoinWorkerThreadFactory namedFjp(String prefix) {
        AtomicInteger n = new AtomicInteger();
        return pool -> {
            ForkJoinWorkerThread t = ForkJoinPool.defaultForkJoinWorkerThreadFactory.newThread(pool);
            try { t.setName(prefix + n.getAndIncrement()); } catch (Exception ignore) {}
            return t;
        };
    }
}
