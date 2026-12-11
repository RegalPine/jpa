// POC-13 在线目标 JVM（JPA-09-004 §16.2 / JPA-03-002 §3.1 实证面）。
//
// 职责只有一条：**做一台长期存活、五项 MBean 都有真实内容的 JVM**，供
// `crates/collector-jmx` 的在线冒烟与 POC-13 的 JMX 臂附着。刻意不复用
// poc-12 的 TraceWorkload：那件跑完 rounds 就 `System.exit(0)`（它是采集夹具，
// 不是在线负载），而在线臂需要一台能被反复轮询几十秒的目标。
//
// 五项内容各自对应一族 MBean，缺一族就会把「桥没展开」与「这台 JVM 本来没这个
// 实例」混成一件事：
//   Heap / MemoryPool  —— 持续分配短命对象，逼出多块 pool 与真实 used 变化
//   GarbageCollector   —— 分配速率足够让 Young GC 真的发生（不是 0 次）
//   Threading          —— 起若干平台线程并让它们等待（线程状态计数才有非零档）
//   BufferPool         —— 分配 direct ByteBuffer（`java.nio:type=BufferPool,name=direct`）
//   OperatingSystem    —— 一段忙等，让 process CPU 时间真的往前走
//
// 不接任何 JPA 代码：目标侧必须与采集侧完全无关，否则「采集不破坏目标 JVM」
// （§16.5 第 3 条）就成了自证。
//
// STATS 自报行是 POC-14 的 B 臂对照面（§17.3 的 CPU Time / Allocation / GC /
// Throughput / Heap 都得从目标自己嘴里读）：A 臂（不监控）与 B 臂（低开销监控）
// 跑的是**同一份字节码**，自报本身的开销在两臂里相同，差值才能归给监视器
// （§17.4「固定应用版本 / 工作负载 / JVM 参数」）。自报只读 JDK 自己的 MBean，
// 不走 JMX 连接，因此不会把「被采」的成本算进「自报」的成本。
public final class OnlineTarget {

    /** 线程数：够让 ThreadCount 的 RUNNABLE/WAITING/TIMED_WAITING 三档都非零。 */
    private static final int WORKERS = 4;
    /** 每轮分配字节数：足够在默认堆下几分钟内触发多次 Young GC。 */
    private static final int CHUNK = 256 * 1024;
    /** STATS 自报周期（毫秒）。5 s 既能对上 §8.1 的最快组，也不至于把 stdout 刷成负载。 */
    private static final long REPORT_MS = 5_000L;

    private static volatile boolean running = true;

    /** 吞吐代理：忙等循环完成轮数（两臂同码，差值才可比）。 */
    private static final java.util.concurrent.atomic.AtomicLong OPS =
        new java.util.concurrent.atomic.AtomicLong();

    /** 分配量累计：各线程自己回写增量，见 [`allocatedBytes`] 的注释。 */
    private static final java.util.concurrent.atomic.AtomicLong ALLOC =
        new java.util.concurrent.atomic.AtomicLong();

    /** 主线程（报 STATS 的那个）自己的分配基准；`-1` = 尚未取样。 */
    private static final long[] MAIN_ALLOC_BASELINE = new long[] {-1L};

    /** 线程分配计数器可用；不可用时自报 -1，不把「测不到」写成「0 字节」。 */
    private static final boolean ALLOC_SUPPORTED = threadAllocSupported();

    private OnlineTarget() {
    }

    public static void main(String[] args) throws Exception {
        long millis = args.length > 0 ? Long.parseLong(args[0]) : 120_000L;
        // 自报身份行：测量脚本要拿**这台 JVM 的 pid**去 attach，而 shell 后台任务的
        // $! 在 `/usr/bin/time -l java …` 形状下是 time 包装进程的 pid（不是 JVM 的）。
        // 由目标自己报 pid 比脚本去 `pgrep` 可靠：并发跑两臂时后者会抓错。
        // `RuntimeMXBean.getName()` 的 `pid@host` 形状从 JDK 5 起就在，两臂通用。
        System.out.println("SELF pid=" + runtimeNamePid()
            + " name=" + java.lang.management.ManagementFactory.getRuntimeMXBean().getName());
        System.out.flush();
        ThreadGroup group = new ThreadGroup("online-target");
        for (int i = 0; i < WORKERS; i++) {
            Thread worker = new Thread(group, OnlineTarget::waitLoop, "target-wait-" + i);
            worker.setDaemon(true);
            worker.start();
        }
        Thread busy = new Thread(group, OnlineTarget::busyLoop, "target-busy");
        busy.setDaemon(true);
        busy.start();
        Thread allocation = new Thread(group, OnlineTarget::allocate, "target-alloc");
        allocation.setDaemon(true);
        allocation.start();

        long begin = System.nanoTime();
        long next = begin + REPORT_MS * 1_000_000L;
        long deadline = begin + millis * 1_000_000L;
        while (System.nanoTime() < deadline) {
            if (System.nanoTime() >= next) {
                report((System.nanoTime() - begin) / 1_000_000L);
                next += REPORT_MS * 1_000_000L;
            }
            Thread.sleep(200L);
        }
        running = false;
        // 不留非守护线程：靠 sleep 到期后自然退出，便于脚本 `wait` 收尸而不 kill。
        busy.join(2_000L);
        allocation.join(2_000L);
        // 收尾再报一次：脚本只读最后一行，早先的行留着供人看趋势。
        report((System.nanoTime() - begin) / 1_000_000L);
    }

    /** 一行自报：字段名固定、值为纯数字，awk 与 shell 都能直接吃。 */
    private static void report(long elapsedMs) {
        java.lang.management.OperatingSystemMXBean os =
            java.lang.management.ManagementFactory.getOperatingSystemMXBean();
        long cpuMs = -1L;
        long cpuPct = -1L;
        if (os instanceof com.sun.management.OperatingSystemMXBean) {
            com.sun.management.OperatingSystemMXBean hotspot =
                (com.sun.management.OperatingSystemMXBean) os;
            cpuMs = hotspot.getProcessCpuTime() / 1_000_000L;
            cpuPct = hotspot.getProcessCpuLoad() >= 0.0
                ? Math.round(hotspot.getProcessCpuLoad() * 100.0) : -1L;
        }
        long gcCount = 0L;
        long gcMs = 0L;
        for (java.lang.management.GarbageCollectorMXBean gc
                : java.lang.management.ManagementFactory.getGarbageCollectorMXBeans()) {
            // 计数器本身可能是 -1（未定义），累加前必须逐项判：把 -1 当 0 会把
            // 「这台 JVM 不给 GC 计数」洗成「这台 JVM 没发生 GC」。
            if (gc.getCollectionCount() >= 0L) {
                gcCount += gc.getCollectionCount();
            }
            if (gc.getCollectionTime() >= 0L) {
                gcMs += gc.getCollectionTime();
            }
        }
        java.lang.management.MemoryMXBean memory =
            java.lang.management.ManagementFactory.getMemoryMXBean();
        System.out.println("STATS t=" + elapsedMs
            + " ops=" + OPS.get()
            + " cpu_ms=" + cpuMs
            + " cpu_pct=" + cpuPct
            + " alloc_bytes=" + allocatedBytes()
            + " gc_count=" + gcCount
            + " gc_ms=" + gcMs
            + " heap_used=" + memory.getHeapMemoryUsage().getUsed()
            + " heap_max=" + memory.getHeapMemoryUsage().getMax()
            + " threads=" + java.lang.management.ManagementFactory
                .getThreadMXBean().getThreadCount());
    }

    /** 从 `RuntimeMXBean.getName()`（`pid@host`）里取本机 pid；解析不了回 -1。 */
    private static long runtimeNamePid() {
        String name = java.lang.management.ManagementFactory.getRuntimeMXBean().getName();
        int at = name.indexOf('@');
        if (at <= 0) {
            return -1L;
        }
        try {
            return Long.parseLong(name.substring(0, at));
        } catch (NumberFormatException nfe) {
            return -1L;
        }
    }

    /**
     * 分配速率代理：本进程内各线程累计分配的字节数。
     *
     * POC-14 的 §17.3 指标项里有 Allocation Rate 一项，而 JMX 读取本身是在
     * 目标 JVM 里跑的（会分配）——不拿它就无法把「监视器在目标里花掉的堆」与
     * 「负载自己花的堆」分开。计数器不可用时回 -1，把「没有数据」与「分配了
     * 0 字节」分开写：两个不同的事实不得长同一个形状。
     *
     * 计数是**逐线程累增量**而不是在自报时对活线程求和：`getThreadAllocatedBytes`
     * 只统计还活着的线程，而收尾那一行是在两个工作线程 join 之后打的——按活线程
     * 求和会把它们贡献的几百万字节一起带走（首跑实测 Δalloc 是个负数）。
     */
    private static long allocatedBytes() {
        if (!ALLOC_SUPPORTED) {
            return -1L;
        }
        trackAllocation(MAIN_ALLOC_BASELINE);
        return ALLOC.get();
    }

    /** 线程分配计数器是否真的可用（三个条件缺一不可）。 */
    private static boolean threadAllocSupported() {
        java.lang.management.ThreadMXBean threads =
            java.lang.management.ManagementFactory.getThreadMXBean();
        if (!(threads instanceof com.sun.management.ThreadMXBean)) {
            return false;
        }
        com.sun.management.ThreadMXBean hotspot = (com.sun.management.ThreadMXBean) threads;
        return hotspot.isThreadAllocatedMemorySupported()
            && hotspot.isThreadAllocatedMemoryEnabled();
    }

    /**
     * 把调用线程自上次取样以来的分配增量累进全局计数。
     *
     * `box` 是每线程私有的基准值（JDK 8 没有值类型，用 `long[]` 当可变盒子）：
     * 共用一份基准会让四个线程互相覆盖出假增量。
     *
     * 本线程 id 取 `Thread.getId()` 而不是 `threadId()`：后者是 JDK 19+ 才有的，
     * 而同一份源必须两臂都能编（§15.7 同族纪律）。JDK 21 会报过时告警，故带
     * `@SuppressWarnings("deprecation")` 并在此说明理由，而不是把告警当噪声删掉。
     */
    @SuppressWarnings("deprecation")
    private static void trackAllocation(long[] box) {
        java.lang.management.ThreadMXBean threads =
            java.lang.management.ManagementFactory.getThreadMXBean();
        if (!(threads instanceof com.sun.management.ThreadMXBean)) {
            return;
        }
        com.sun.management.ThreadMXBean hotspot = (com.sun.management.ThreadMXBean) threads;
        long id = Thread.currentThread().getId();
        long now = hotspot.getThreadAllocatedBytes(id);
        if (now < 0L) {
            return;
        }
        if (box[0] >= 0L && now > box[0]) {
            ALLOC.addAndGet(now - box[0]);
        }
        box[0] = now;
    }

    /** 等待中的线程：让 `ThreadCount` 与状态计数出现 WAITING 档。 */
    private static void waitLoop() {
        long[] box = new long[] {-1L};
        while (running) {
            trackAllocation(box);
            synchronized (OnlineTarget.class) {
                try {
                    OnlineTarget.class.wait(500L);
                } catch (InterruptedException ie) {
                    Thread.currentThread().interrupt();
                    return;
                }
            }
        }
    }

    /** 忙等：`getProcessCpuTime` 必须往前走，否则 CPU 族读到 0 分不清是负载还是采集失败。 */
    private static void busyLoop() {
        double sink = 0.0;
        long local = 0L;
        long[] box = new long[] {-1L};
        while (running) {
            for (int i = 0; i < 200_000; i++) {
                sink += Math.sqrt(i);
            }
            local++;
            if ((local & 15L) == 0L) {
                // 每 16 轮才回写一次全局计数：原子累加本身是两臂共有的开销，但每轮
                // 都敲会在 4 个核上造出一条不存在的争用线（吞吐代理就不纯了）。
                OPS.addAndGet(local);
                trackAllocation(box);
                local = 0L;
            }
            if (sink < 0.0) {
                System.out.print("");
            }
            try {
                Thread.sleep(20L);
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                return;
            }
        }
        OPS.addAndGet(local);
    }

    /** 短命对象 + direct buffer：产出 Heap/MemoryPool/GC/BufferPool 的真实值。 */
    private static void allocate() {
        java.util.List<java.nio.ByteBuffer> kept = new java.util.ArrayList<>();
        long[] box = new long[] {-1L};
        while (running) {
            trackAllocation(box);
            byte[] junk = new byte[CHUNK];
            junk[0] = 1;
            if (junk.length < 0) {
                System.out.print("");
            }
            if (kept.size() < 64) {
                kept.add(java.nio.ByteBuffer.allocateDirect(CHUNK));
            }
            try {
                Thread.sleep(50L);
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                return;
            }
        }
        kept.clear();
    }
}
