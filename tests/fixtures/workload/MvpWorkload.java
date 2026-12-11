/*
 * MvpWorkload —— JPA P3 MVP 验收场景的可控 JVM 工作负载（GD-S01~GD-S10）。
 *
 * 与 FixedWorkload 的分工：FixedWorkload 是 GD-001~GD-003 的「一份负载同时产三件套」
 * 基线样本（混合形态）；本文件是**每个场景只放大一类现象**的对照样本，使
 * 「分析结果是否解释了我制造的已知问题」可以逐条对账（JPA-09-002 §16.3：
 * 仅验证「文件可解析」不得 ACCEPTED）。已知答案写在
 * `tests/fixtures/workload/MvpWorkload.expected.yaml`，采集时按 mode 拆到各样本目录的
 * `expected.yaml`。
 *
 * 十个 mode（`--mode` 单选，编号固定，不得复用 GD-S 段之外的编号）：
 *   GD-S01 baseline        控制组：低强度确定性生活，用于「无异常时不得报异常」
 *   GD-S02 cpu             纯计算热点，无分配 ⇒ CPU 火焰图与 self-time 对账
 *   GD-S03 young-gc        高频短命分配 ⇒ Young GC 次数下界、暂停分布
 *   GD-S04 full-gc         强引用堆积 + 显式 System.gc() ⇒ Full GC / 长暂停
 *   GD-S05 alloc-big       大块立即丢弃 ⇒ 分配速率区间（分配 ≠ 驻留）
 *   GD-S06 lock-contention monitor 竞争 + ReentrantLock 竞争 ⇒ BLOCKED 与等待者计数
 *   GD-S07 deadlock        monitor 二元环 + ReentrantLock 二元环（两环均进 JVM 死锁报告），另配两个不成环反例
 *   GD-S08 pool-exhaust    固定线程池 + 慢任务 ⇒ 活跃=池上限、队列堆积
 *   GD-S09 classload       一半从磁盘经 URLClassLoader 加载、一半纯 defineClass
 *                          ⇒ 同时产出 jdk.ClassLoad 与 jdk.ClassDefine（两者不等价，见该 mode 注释）
 *   GD-S10 longrun         10 分钟低强度稳态（P3 计划 §5 登记的时长偏差）⇒ 泄漏趋势/稳态基线
 *
 * 许可：BSD-3-Clause（随仓库 LICENSE）。来源 self-generated，无第三方代码。
 * 兼容性：**源级别 Java 8**，`javac --release 8` 至 `--release 21` 均可编译；
 * 不使用 var / 虚拟线程 / hidden class，以便进 R-13 的 JDK 矩阵。
 * 确定性：全部数据来自固定 seed 的 LCG；类名、线程名、热点方法名固定，
 * 便于跨运行做名称级对账（不依赖时序）。
 *
 * 用法：
 *   java MvpWorkload --mode young-gc [--duration 30] [--workers 4] [--seed 20261201] [--stamp DIR]
 *
 * 约定输出（供 meta.yaml / expected.yaml 断言引用，行首标记稳定）：
 *   WORKLOAD-BEGIN|mode=..|duration=..|workers=..|seed=..|java=..|arch=..
 *   WORKLOAD-TICK|elapsed_ms=..|iterations=..|bytes=..|threads_alive=..|queue=..|classes=..
 *   WORKLOAD-SUMMARY|mode=..|iterations=..|bytes=..|alloc_bytes_per_s=..|checksum=..
 *                    |threads_alive=..|classes=..|pool_active=..|pool_queue=..
 *                    |pool_active_peak=..|pool_queue_peak=..|deadlock_pairs=..
 *   WORKLOAD-CLASSLOAD|disk=..|define=..|total=..   （仅 GD-S09：两条加载路径的分解）
 *   WORKLOAD-END|ok=true
 *
 * 注意（R-31 的精确化，2026-12-01 在 Temurin 21.0.13.1 / macOS arm64 上实测本负载推翻了一开始的假设）：
 *   · `jcmd Thread.print` **不给**每线程的 `Locked ownable synchronizers` 段（0 处），
 *     `jstack -l` 给（18 处，其中 2 条非 None）⇒ 缺的是**逐线程持锁清单**；
 *   · 但 `jcmd Thread.print` 的死锁报告段**会**给出 ReentrantLock 环（两处
 *     `Found one Java-level deadlock`，第二处写的是 `waiting for ownable synchronizer …
 *     which is held by`）⇒ HotSpot 21 的环检测**已覆盖 AQS**，不能说“JVM 不自报”；
 *   · 因此采集侧仍必须并采 `jstack -l`：没有逐线程持锁清单就建不出**非死锁场景**的
 *     持锁链（GD-S06 就是这种），而只靠死锁段只能在“已经成环”时才知道谁持着什么。
 */

import java.lang.reflect.InvocationHandler;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.ReentrantLock;

public final class MvpWorkload {

    // ── 确定性随机源（与 FixedWorkload 同款 LCG，避免依赖 JDK 随机实现细节）────────
    private static final class Lcg {
        private long state;

        Lcg(long seed) {
            this.state = seed == 0L ? 0x5DEECE66DL : seed;
        }

        long next() {
            state = state * 6364136223846793005L + 1442695040888963407L;
            long z = state;
            z = (z ^ (z >>> 30)) * 0xBF58476D1CE4E5B9L;
            z = (z ^ (z >>> 27)) * 0x94D049BB133111EBL;
            return z ^ (z >>> 31);
        }

        int nextInt(int bound) {
            return (int) Math.floorMod(next(), bound);
        }
    }

    /** 场景内共享的监视器锁（GD-S06 竞争、GD-S07 monitor 环）。 */
    private static final Object MONITOR_A = new Object();
    private static final Object MONITOR_B = new Object();

    /** 显式持有者锁：让 `jstack -l` 的 ownable synchronizers 半边一定有内容。 */
    private static final ReentrantLock SYNC_A = new ReentrantLock(true);

    /**
     * GD-S07 专用锁——**不得**与 GD-S06 / 反例线程复用。
     *
     * 反例必须与成环体在物理上隔开：一旦 ordered 对照组与死锁环争同一把锁，
     * 它会被永久饿死，“正常竞争”就变成了“看起来像死锁”，本场景最关键的负样本
     * （单次 dump 只能出候选、不得把有序取锁误判成死锁）当场失效。
     */
    private static final Object DEADLOCK_MON_1 = new Object();
    private static final Object DEADLOCK_MON_2 = new Object();
    private static final ReentrantLock DEADLOCK_SYNC_1 = new ReentrantLock(true);
    private static final ReentrantLock DEADLOCK_SYNC_2 = new ReentrantLock(true);

    /** 反例专用：有序取锁对（同一顺序）与重入对象。 */
    private static final Object ORDER_1 = new Object();
    private static final Object ORDER_2 = new Object();
    private static final Object REENTRANT_SELF = new Object();

    /** GD-S04 的强引用堆积区：Old 区增长是被造出来的，不是巧合。 */
    private static final List<byte[]> RETAINED = new ArrayList<byte[]>();

    private static final AtomicLong ITERATIONS = new AtomicLong();
    private static final AtomicLong ALLOCATED_BYTES = new AtomicLong();
    private static final AtomicLong CHECKSUM = new AtomicLong();
    private static final AtomicLong DEADLOCK_PAIRS = new AtomicLong();

    /** GD-S08 的池句柄，供 TICK 行报告活跃数与队列长度。 */
    private static volatile ThreadPoolExecutor pool;

    /* GD-S08 的峰值计数：池在 SUMMARY 时刻**已经排空**（36 个任务 × 3 s ÷ 3 线程
     * = 36 s < 60 s），因此结束瞬间的 active/queue 都是 0——用它当「池饱和发生过」
     * 的证据是错的。峰值由 TICK 循环（每秒一次）采样累计，实测第一次 TICK 就能看到
     * active=3 / queue=33。2026-12-01 首轮采集即因取瞬时值而自校验 FAIL。 */
    private static final AtomicLong POOL_ACTIVE_PEAK = new AtomicLong();
    private static final AtomicLong POOL_QUEUE_PEAK = new AtomicLong();

    /** GD-S09 的生成类加载器与已定义类计数。 */
    private static volatile GeneratedLoader generatedLoader;
    private static final AtomicLong CLASSES_DEFINED = new AtomicLong();
    /** GD-S09 从磁盘那条路径加载的类数（单独计数，供 ClassLoad 正例对账）。 */
    private static final AtomicLong CLASSES_LOADED = new AtomicLong();

    private MvpWorkload() {
    }

    public static void main(String[] args) throws Exception {
        String mode = "baseline";
        int durationSeconds = 30;
        int workers = 4;
        long seed = 20261201L;
        String stampDir = null;

        for (int i = 0; i < args.length; i++) {
            String a = args[i];
            if ("--mode".equals(a) && i + 1 < args.length) {
                mode = args[++i];
            } else if ("--duration".equals(a) && i + 1 < args.length) {
                durationSeconds = Integer.parseInt(args[++i]);
            } else if ("--workers".equals(a) && i + 1 < args.length) {
                workers = Integer.parseInt(args[++i]);
            } else if ("--seed".equals(a) && i + 1 < args.length) {
                seed = Long.parseLong(args[++i]);
            } else if ("--stamp".equals(a) && i + 1 < args.length) {
                stampDir = args[++i];
            } else {
                System.err.println("未知参数：" + a);
                System.exit(64);
            }
        }

        // GD-S10 的稳态场景默认 10 分钟（入库上限与 JFR settings 的取舍见 D-25）。
        if ("longrun".equals(mode) && durationSeconds == 30) {
            durationSeconds = 600;
        }

        System.out.println("WORKLOAD-BEGIN|mode=" + mode + "|duration=" + durationSeconds
                + "|workers=" + workers + "|seed=" + seed
                + "|java=" + System.getProperty("java.version")
                + "|vm=" + System.getProperty("java.vm.name")
                + "|arch=" + System.getProperty("os.arch")
                + "|maxmem=" + Runtime.getRuntime().maxMemory());

        long deadline = System.nanoTime() + durationSeconds * 1_000_000_000L;
        List<Thread> spawned = new ArrayList<Thread>();
        spawn(mode, workers, seed, deadline, spawned);

        // 主线程只做两件事：等 deadline、每秒打一行 TICK。TICK 是 expected.yaml
        // 里「活跃线程数 / 队列长度 / 已加载类数」断言的直接来源。
        long startedAt = System.nanoTime();
        while (System.nanoTime() < deadline) {
            sleepQuietly(1000L);
            System.out.println(tickLine(System.nanoTime() - startedAt));
        }

        System.out.println(summaryLine(mode, durationSeconds));
        if (stampDir != null) {
            writeStamp(stampDir, mode, durationSeconds);
        }

        // 死锁与池线程是守护线程外的非守护线程，必须显式收尾，否则进程不退出。
        for (Thread t : spawned) {
            if (t.isDaemon()) {
                continue;
            }
            t.interrupt();
        }
        if (pool != null) {
            pool.shutdownNow();
        }
        System.out.println("WORKLOAD-END|ok=true");
    }

    // ── 分发 ────────────────────────────────────────────────────────────────
    private static void spawn(String mode, int workers, long seed, long deadline, List<Thread> out)
            throws Exception {
        if ("baseline".equals(mode)) {
            out.add(start(out, "workload-baseline", false, baselineWorker(deadline, seed)));
        } else if ("cpu".equals(mode)) {
            for (int i = 0; i < workers; i++) {
                final int id = i;
                out.add(start(out, "workload-cpu-" + i, false, cpuWorker(id, deadline)));
            }
        } else if ("young-gc".equals(mode)) {
            for (int i = 0; i < workers; i++) {
                out.add(start(out, "workload-young-" + i, false, youngGcWorker(i, deadline)));
            }
        } else if ("alloc-big".equals(mode)) {
            for (int i = 0; i < workers; i++) {
                out.add(start(out, "workload-alloc-" + i, false, allocBigWorker(i, deadline)));
            }
        } else if ("full-gc".equals(mode)) {
            out.add(start(out, "workload-fullgc", false, fullGcWorker(deadline)));
            for (int i = 0; i < Math.max(1, workers / 2); i++) {
                out.add(start(out, "workload-fullgc-aux-" + i, false, youngGcWorker(100 + i, deadline)));
            }
        } else if ("lock-contention".equals(mode)) {
            out.add(start(out, "workload-monitor-holder", true, monitorHolder(deadline)));
            for (int i = 0; i < workers; i++) {
                out.add(start(out, "workload-monitor-contender-" + i, true, monitorContender(deadline)));
            }
            out.add(start(out, "workload-sync-holder", true, syncHolder(deadline)));
            for (int i = 0; i < workers; i++) {
                out.add(start(out, "workload-sync-contender-" + i, true, syncContender(deadline)));
            }
        } else if ("deadlock".equals(mode)) {
            // 环 1：monitor 互相持等 —— JVM 的 findDeadlock 能自报（Found one Java-level deadlock）。
            out.add(start(out, "workload-deadlock-m-1", true, monitorDeadlock(true)));
            out.add(start(out, "workload-deadlock-m-2", true, monitorDeadlock(false)));
            // 环 2：ReentrantLock 互相持等 —— 实测也进 Thread.print 的死锁报告（见文件头 R-31 精确化）。
            out.add(start(out, "workload-deadlock-s-1", true, syncDeadlock(true)));
            out.add(start(out, "workload-deadlock-s-2", true, syncDeadlock(false)));
            DEADLOCK_PAIRS.set(2L);
            // 对照线程：有序取锁（不成环），用于验证「不得把正常持锁误判成死锁」。
            out.add(start(out, "workload-ordered-1", true, orderedLock(true)));
            out.add(start(out, "workload-ordered-2", true, orderedLock(false)));
            // 对照线程：同一线程重入两次的锁（可重入 ≠ 死锁）。
            out.add(start(out, "workload-reentrant", true, reentrantSelf(deadline)));
            // 让主线程以外的所有 worker 先起不来再退出：靠 daemon + deadline 收尾。
        } else if ("pool-exhaust".equals(mode)) {
            int cores = Math.max(2, workers);
            pool = new ThreadPoolExecutor(cores, cores, 0L, TimeUnit.MILLISECONDS,
                    new LinkedBlockingQueue<Runnable>(cores * 20));
            for (int i = 0; i < cores * 12; i++) {
                final int taskId = i;
                pool.execute(slowTask(taskId));
            }
            out.add(start(out, "workload-pool-aux", false, youngGcWorker(7, deadline)));
        } else if ("classload".equals(mode)) {
            generatedLoader = new GeneratedLoader(MvpWorkload.class.getClassLoader());
            out.add(start(out, "workload-classload", false, classloadWorker(deadline)));
            out.add(start(out, "workload-classload-cpu", false, cpuWorker(9, deadline)));
        } else if ("longrun".equals(mode)) {
            out.add(start(out, "workload-longrun-churn", false, youngGcWorker(11, deadline)));
            out.add(start(out, "workload-longrun-cpu", false, cpuWorker(12, deadline)));
            out.add(start(out, "workload-longrun-idle", true, parkedForever()));
        } else {
            System.err.println("未知 mode：" + mode + "（可选 baseline/cpu/young-gc/full-gc/"
                    + "alloc-big/lock-contention/deadlock/pool-exhaust/classload/longrun）");
            System.exit(64);
        }
    }

    private static Thread start(List<Thread> out, String name, boolean daemon, Runnable body) {
        Thread t = new Thread(body, name);
        t.setDaemon(daemon);
        out.add(t);
        t.start();
        return t;
    }

    // ── 各 mode 的负载体 ─────────────────────────────────────────────────────
    /** GD-S01：每 200 ms 算一小段、睡一小段，既不触发 GC 也不产生竞争。 */
    private static Runnable baselineWorker(final long deadline, final long seed) {
        return new Runnable() {
            @Override
            public void run() {
                Lcg rng = new Lcg(seed);
                while (System.nanoTime() < deadline) {
                    long acc = 0L;
                    for (int i = 0; i < 20_000; i++) {
                        acc = hotLeaf(acc + i);
                    }
                    CHECKSUM.addAndGet(acc);
                    ITERATIONS.incrementAndGet();
                    sleepQuietly(180L + rng.nextInt(60));
                }
            }
        };
    }

    /** GD-S02：纯 CPU，零分配。热点栈固定为 hotRoot→hotMid→hotLeaf，火焰图可逐帧核对。 */
    private static Runnable cpuWorker(final int id, final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                Lcg rng = new Lcg(0x9E3779B97F4A7C15L + id * 1099511628211L);
                while (System.nanoTime() < deadline) {
                    int n = 400_000 + rng.nextInt(100_000);
                    long acc = hotRoot(n);
                    CHECKSUM.addAndGet(acc);
                    ITERATIONS.addAndGet(n);
                }
            }
        };
    }

    /** GD-S03：每轮 128 KiB × 16 的短命分配，不驻留 ⇒ Young GC 次数是被造出来的。 */
    private static Runnable youngGcWorker(final int id, final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                Lcg rng = new Lcg(0x2545F4914F6CDD1DL + id * 2654435761L);
                while (System.nanoTime() < deadline) {
                    long acc = 0L;
                    for (int b = 0; b < 16; b++) {
                        byte[] payload = new byte[128 * 1024];
                        payload[0] = (byte) rng.next();
                        payload[payload.length - 1] = (byte) b;
                        acc += payload[0] + payload[payload.length - 1];
                        ALLOCATED_BYTES.addAndGet(payload.length);
                    }
                    CHECKSUM.addAndGet(acc);
                    ITERATIONS.incrementAndGet();
                    sleepQuietly(4L);
                }
            }
        };
    }

    /** GD-S05：大块（2 MiB）即分即弃 ⇒ 分配速率高、驻留几乎不涨（分配 ≠ 泄漏）。 */
    private static Runnable allocBigWorker(final int id, final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                Lcg rng = new Lcg(0x1F123BB5L + id);
                while (System.nanoTime() < deadline) {
                    byte[] big = new byte[2 * 1024 * 1024];
                    big[1024] = (byte) rng.next();
                    ALLOCATED_BYTES.addAndGet(big.length);
                    CHECKSUM.addAndGet(big[1024]);
                    ITERATIONS.incrementAndGet();
                    sleepQuietly(20L);
                }
            }
        };
    }

    /** GD-S04：每次驻留 4 MiB 并周期性显式 GC，逼出 Full GC / 长暂停。 */
    private static Runnable fullGcWorker(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                int round = 0;
                long budget = Math.max(8L * 1024 * 1024,
                        (long) ((Runtime.getRuntime().maxMemory() - 24L * 1024 * 1024) * 0.55));
                budget = Math.min(budget, 64L * 1024 * 1024);
                while (System.nanoTime() < deadline) {
                    int chunks = 0;
                    while (retainedBytes() < budget && chunks < 64) {
                        byte[] keep = new byte[64 * 1024];
                        keep[0] = (byte) round;
                        RETAINED.add(keep);
                        ALLOCATED_BYTES.addAndGet(keep.length);
                        chunks++;
                    }
                    ITERATIONS.addAndGet(chunks);
                    round++;
                    if (round % 3 == 0) {
                        // 先释放一半再显式 GC：让「堆使用量先降后升」在 GC 日志里可见。
                        int half = RETAINED.size() / 2;
                        for (int i = 0; i < half; i++) {
                            RETAINED.remove(RETAINED.size() - 1);
                        }
                        System.gc();
                    }
                    sleepQuietly(300L);
                }
            }
        };
    }

    /** GD-S06：monitor 持锁者睡 1.2 s，N 个竞争者排队 ⇒ dump 里应看到 BLOCKED 且「locked by」。 */
    private static Runnable monitorHolder(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                while (System.nanoTime() < deadline) {
                    synchronized (MONITOR_A) {
                        sleepQuietly(1200L);
                    }
                }
            }
        };
    }

    private static Runnable monitorContender(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                while (System.nanoTime() < deadline) {
                    synchronized (MONITOR_A) {
                        sleepQuietly(30L);
                    }
                }
            }
        };
    }

    /** GD-S06 的另一半：AQS 路径。`jcmd Thread.print` 看不到持有关系，`jstack -l` 才看得到。 */
    private static Runnable syncHolder(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                while (System.nanoTime() < deadline) {
                    SYNC_A.lock();
                    try {
                        sleepQuietly(1200L);
                    } finally {
                        SYNC_A.unlock();
                    }
                }
            }
        };
    }

    private static Runnable syncContender(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                while (System.nanoTime() < deadline) {
                    SYNC_A.lock();
                    try {
                        sleepQuietly(30L);
                    } finally {
                        SYNC_A.unlock();
                    }
                }
            }
        };
    }

    /** GD-S07 环 1：monitor 交叉持等。first=true 拿 1 等 2，false 拿 2 等 1。 */
    private static Runnable monitorDeadlock(final boolean first) {
        return new Runnable() {
            @Override
            public void run() {
                Object mine = first ? DEADLOCK_MON_1 : DEADLOCK_MON_2;
                Object theirs = first ? DEADLOCK_MON_2 : DEADLOCK_MON_1;
                synchronized (mine) {
                    sleepQuietly(120L);
                    synchronized (theirs) {
                        sleepQuietly(60_000L);
                    }
                }
            }
        };
    }

    /**
     * GD-S07 环 2：ReentrantLock 交叉持等。
     *
     * 刻意与环 1 分开：环 1 走 monitor，环 2 走 AQS。实测两者**均**会出现在
     * `Thread.print` 的 `Found one Java-level deadlock` 报告里，但只有 `jstack -l` 能给
     * 出每线程的 ownable 持有清单 ⇒ 两环的差异化价值在于验证解析器能不能分别
     * 从「monitor 行」与「ownable synchronizer 行」两条证据链各自重建出环。
     */
    private static Runnable syncDeadlock(final boolean first) {
        return new Runnable() {
            @Override
            public void run() {
                ReentrantLock mine = first ? DEADLOCK_SYNC_1 : DEADLOCK_SYNC_2;
                ReentrantLock theirs = first ? DEADLOCK_SYNC_2 : DEADLOCK_SYNC_1;
                mine.lock();
                try {
                    sleepQuietly(150L);
                    theirs.lock();
                    try {
                        sleepQuietly(60_000L);
                    } finally {
                        theirs.unlock();
                    }
                } finally {
                    mine.unlock();
                }
            }
        };
    }

    /** 反例：两线程按同一顺序取锁，永不成环，但 dump 里会出现「持一把等一把」。 */
    private static Runnable orderedLock(final boolean unused) {
        return new Runnable() {
            @Override
            public void run() {
                long until = System.nanoTime() + 60_000_000_000L;
                while (System.nanoTime() < until) {
                    synchronized (ORDER_1) {
                        synchronized (ORDER_2) {
                            sleepQuietly(40L);
                        }
                    }
                    sleepQuietly(40L);
                }
            }
        };
    }

    /** 反例：同一线程重入同一 monitor 两次（重入 ≠ 自死锁）。 */
    private static Runnable reentrantSelf(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                while (System.nanoTime() < deadline) {
                    synchronized (REENTRANT_SELF) {
                        synchronized (REENTRANT_SELF) {
                            sleepQuietly(80L);
                        }
                    }
                }
            }
        };
    }

    /** GD-S08：每个任务睡 3 s，池大小 = workers ⇒ 活跃数恒等于上限、队列持续堆积。 */
    private static Runnable slowTask(final int taskId) {
        return new Runnable() {
            @Override
            public void run() {
                sleepQuietly(3000L);
                ITERATIONS.incrementAndGet();
                CHECKSUM.addAndGet(taskId);
            }
        };
    }

    /**
     * GD-S09：两条加载路径各 300 个，累计 600 个（已知答案写在 expected.yaml）。
     *
     * <p><b>为什么必须两条</b>（Temurin 21.0.13.1 / arm64 实测，推翻了「defineClass 也算
     * ClassLoad」的假设）：{@code ClassLoader.defineClass(bytes)} <b>只</b>发
     * {@code jdk.ClassDefine}，不发 {@code jdk.ClassLoad}——首轮夹具里 600 个
     * {@code jpa.generated.Gen*} 在 ClassLoad 事件中一个都没有，那 63 条全是
     * {@code jdk.jfr.internal.*} 的 bootstrap 加载；而从磁盘经 {@code URLClassLoader}
     * 读 class 文件会<b>同时</b>发 ClassLoad 与 ClassDefine（实测 120/120）。
     * 只留 defineClass，八类里的「类加载」归一化（WP-P3-004）就没有 ClassLoad 正例
     * 可对账；只留磁盘路径，又丢掉「纯 defineClass」这一半真实场景（动态代理、
     * 字节码生成框架走的就是它）。两条各占一半，才能同时钉住两个事件名。
     *
     * <p>磁盘目录取 {@code java.io.tmpdir}（采集侧把 {@code TMPDIR} 钉成 {@code /tmp}、
     * 用户名钉成 {@code jpa-fixture}），不用 {@code File.createTempFile} 的默认位置：
     * 系统临时目录名里带本机用户名，会随 {@code jdk.ClassLoader.name} 进二进制样本。
     */
    private static Runnable classloadWorker(final long deadline) {
        return new Runnable() {
            @Override
            public void run() {
                GeneratedLoader loader = generatedLoader;
                int disk = loadFromDisk(300, deadline, loader);
                int defined = 0;
                int n = disk;
                while (System.nanoTime() < deadline && n < 600) {
                    for (int b = 0; b < 20 && n < 600; b++, n++, defined++) {
                        String name = "jpa.generated.Gen" + pad6(n);
                        try {
                            Class<?> c = loader.defineGenerated(name);
                            // 引用一次 getName() 触发初始化前的解析路径，但不实例化（无 <init>）。
                            CHECKSUM.addAndGet(c.getName().length());
                            CLASSES_DEFINED.incrementAndGet();
                        } catch (Throwable t) {
                            System.err.println("CLASSLOAD-FAIL|" + name + "|" + t);
                            System.exit(3);
                        }
                    }
                    sleepQuietly(50L);
                }
                ITERATIONS.addAndGet(defined);
                System.out.println("WORKLOAD-CLASSLOAD|disk=" + disk + "|define=" + defined
                        + "|total=" + (disk + defined));
            }
        };
    }

    /**
     * 把 {@code count} 个生成的 class 字节写到磁盘，再用 {@link java.net.URLClassLoader}
     * 逐个加载（包名 {@code jpa.diskgen}，与 defineClass 那批的 {@code jpa.generated} 分开，
     * 于是「ClassLoad 事件里必须出现 jpa/diskgen」是可判定的、不会被另一批冒充）。
     *
     * @return 实际加载数；任一环节失败即 {@code exit 3}——静默少加载会让 expected.yaml 的
     *         下界变成不可达的红灯，而那看起来像「采集脚本坏了」。
     */
    private static int loadFromDisk(int count, long deadline, ClassLoader parent) {
        java.io.File base = new java.io.File(
                System.getProperty("jpa.gen.dir",
                        new java.io.File(System.getProperty("java.io.tmpdir", "/tmp"),
                                "jpa-gd-s09-classes").getPath()),
                "jpa/diskgen");
        deleteRecursively(base.getParentFile().getParentFile());
        if (!base.isDirectory() && !base.mkdirs()) {
            System.err.println("CLASSLOAD-FAIL|mkdirs=" + base);
            System.exit(3);
        }
        int loaded = 0;
        java.net.URLClassLoader diskLoader = null;
        try {
            // 先全部落盘再加载：URLClassLoader 按名字惰性读文件，边写边读也能成，
            // 但把「文件不存在」与「加载失败」混成一类就不好定位了。
            for (int i = 0; i < count; i++) {
                String internal = "jpa/diskgen/Load" + pad6(i);
                byte[] bytes = classFile(internal);
                java.io.OutputStream os = new java.io.FileOutputStream(new java.io.File(base, "Load" + pad6(i) + ".class"));
                try {
                    os.write(bytes);
                } finally {
                    os.close();
                }
            }
            diskLoader = new java.net.URLClassLoader(
                    new java.net.URL[] { base.getParentFile().getParentFile().toURI().toURL() }, parent);
            for (int i = 0; i < count && System.nanoTime() < deadline; i++) {
                String name = "jpa.diskgen.Load" + pad6(i);
                try {
                    Class<?> c = Class.forName(name, false, diskLoader);
                    CHECKSUM.addAndGet(c.getName().length());
                    CLASSES_DEFINED.incrementAndGet();
                    CLASSES_LOADED.incrementAndGet();
                    loaded++;
                } catch (Throwable t) {
                    System.err.println("CLASSLOAD-FAIL|" + name + "|" + t);
                    System.exit(3);
                }
                // 每 20 个歇一拍：让 600 个类摊到多个 ClassLoadingStatistics 周期上，
                // 「已加载类数增量」才有时间轴可言（否则全部挤在同一秒）。
                if (i % 20 == 19) {
                    sleepQuietly(50L);
                }
            }
        } catch (Throwable t) {
            System.err.println("CLASSLOAD-FAIL|disk-setup=" + t);
            System.exit(3);
        } finally {
            if (diskLoader != null) {
                try {
                    diskLoader.close();
                } catch (java.io.IOException ignored) {
                    // 关闭失败不影响样本有效性。
                }
            }
        }
        return loaded;
    }

    /** 清掉上一轮遗留的磁盘类目录（固定路径，不清会跨轮混入陈旧类）。 */
    private static void deleteRecursively(java.io.File file) {
        if (file == null || !file.exists()) {
            return;
        }
        java.io.File[] children = file.listFiles();
        if (children != null) {
            for (java.io.File child : children) {
                deleteRecursively(child);
            }
        }
        if (!file.delete()) {
            System.err.println("CLASSLOAD-WARN|delete=" + file);
        }
    }

    /** GD-S10 的稳态观察线程：长期 PARKING，验证「WAITING ≠ 卡死」。 */
    private static Runnable parkedForever() {
        return new Runnable() {
            @Override
            public void run() {
                CountDownLatch latch = new CountDownLatch(1);
                try {
                    latch.await();
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
        };
    }

    // ── CPU 热点（栈形状固定，便于火焰图基线核对）────────────────────────────
    private static long hotRoot(int n) {
        long acc = 0L;
        for (int i = 0; i < n; i++) {
            acc = hotMid(acc + i);
        }
        return acc;
    }

    private static long hotMid(long value) {
        return hotLeaf(value * 3L + 1L);
    }

    private static long hotLeaf(long value) {
        return value * 0x517CC1B7L;
    }

    // ── 指标与输出 ───────────────────────────────────────────────────────────
    private static long retainedBytes() {
        return (long) RETAINED.size() * 64L * 1024L;
    }

    private static String tickLine(long elapsedNanos) {
        ThreadPoolExecutor p = pool;
        GeneratedLoader l = generatedLoader;
        if (p != null) {
            // 采样点在 TICK 行里，因此每个样本都自带「峰值是什么时候看到的」这件事的
            // 时间轴（elapsed_ms），不是只留一个数字。
            accumulatePeak(POOL_ACTIVE_PEAK, p.getActiveCount());
            accumulatePeak(POOL_QUEUE_PEAK, p.getQueue().size());
        }
        return "WORKLOAD-TICK|elapsed_ms=" + (elapsedNanos / 1_000_000L)
                + "|iterations=" + ITERATIONS.get()
                + "|bytes=" + ALLOCATED_BYTES.get()
                + "|threads_alive=" + liveThreads()
                + "|queue=" + (p == null ? 0 : p.getQueue().size())
                + "|classes=" + (l == null ? 0 : CLASSES_DEFINED.get());
    }

    private static String summaryLine(String mode, int durationSeconds) {
        ThreadPoolExecutor p = pool;
        if (p != null) {
            // 收尾瞬间也计入峰值，避免「只在 TICK 采样」漏掉最后 1 s 内的堆积。
            accumulatePeak(POOL_ACTIVE_PEAK, p.getActiveCount());
            accumulatePeak(POOL_QUEUE_PEAK, p.getQueue().size());
        }
        long bytes = ALLOCATED_BYTES.get();
        long rate = durationSeconds > 0 ? bytes / durationSeconds : 0L;
        return "WORKLOAD-SUMMARY|mode=" + mode
                + "|iterations=" + ITERATIONS.get()
                + "|bytes=" + bytes
                + "|alloc_bytes_per_s=" + rate
                + "|checksum=" + CHECKSUM.get()
                + "|threads_alive=" + liveThreads()
                + "|classes=" + CLASSES_DEFINED.get()
                + "|pool_active=" + (p == null ? 0 : p.getActiveCount())
                + "|pool_queue=" + (p == null ? 0 : p.getQueue().size())
                + "|pool_active_peak=" + POOL_ACTIVE_PEAK.get()
                + "|pool_queue_peak=" + POOL_QUEUE_PEAK.get()
                + "|deadlock_pairs=" + DEADLOCK_PAIRS.get();
    }

    /** 无锁峰值累计：TICK 只有主线程一个写入者，用 CAS 只是为了以后加采样点不踩坑。 */
    private static void accumulatePeak(AtomicLong holder, long observed) {
        long prev;
        while (observed > (prev = holder.get()) && !holder.compareAndSet(prev, observed)) {
            // 竞争失败就重读重试
        }
    }

    /** 当前存活线程数（不解析 ThreadGroup 私有字段，遍历即可）。 */
    private static int liveThreads() {
        ThreadGroup root = Thread.currentThread().getThreadGroup();
        while (root.getParent() != null) {
            root = root.getParent();
        }
        Thread[] buf = new Thread[Math.max(32, root.activeCount() * 2)];
        int n = root.enumerate(buf, true);
        int live = 0;
        for (int i = 0; i < n; i++) {
            if (buf[i] != null && buf[i].isAlive()) {
                live++;
            }
        }
        return live;
    }

    private static String pad6(int n) {
        String s = Integer.toString(n);
        StringBuilder sb = new StringBuilder();
        for (int i = s.length(); i < 6; i++) {
            sb.append('0');
        }
        return sb.append(s).toString();
    }

    /** 落一个时间戳文件，便于采集脚本判断「进程真的跑完了整个 duration」。 */
    private static void writeStamp(String dir, String mode, int durationSeconds) {
        try {
            java.io.File d = new java.io.File(dir);
            if (!d.isDirectory() && !d.mkdirs()) {
                return;
            }
            java.io.FileWriter w = new java.io.FileWriter(new java.io.File(d, "workload.stamp"));
            w.write("mode=" + mode + "\n");
            w.write("duration_seconds=" + durationSeconds + "\n");
            w.write("finished_at=" + System.currentTimeMillis() + "\n");
            w.write("checksum=" + CHECKSUM.get() + "\n");
            w.close();
        } catch (Exception e) {
            System.err.println("STAMP-FAIL|" + e);
        }
    }

    // ── GD-S09 支撑：最小可用 class 文件生成 + 自定义加载器 ────────────────────
    /**
     * 手写 JVMS 第四章的 class 文件字节（public class X extends Object，无方法无字段）。
     *
     * 为什么不用 ToolProvider.getSystemJavaCompiler()：那要求进程跑在 JDK 上且引入 javac
     * 依赖；类加载场景要验的是「解析器能否看见 loaded class 增长与类加载器链」，
     * 与字节码怎么来的无关。手写 60 字节比引编译器的跨 JDK 面更窄。
     */
    private static byte[] classFile(String internalName) {
        List<byte[]> pool = new ArrayList<byte[]>();
        int utfJavaLangObject = addUtf8(pool, "java/lang/Object");
        int classSuper = addClass(pool, utfJavaLangObject);
        int utfName = addUtf8(pool, internalName);
        int classThis = addClass(pool, utfName);
        int cpCount = pool.size() + 1;

        List<byte[]> out = new ArrayList<byte[]>();
        out.add(u4(0xCAFEBABEL));
        out.add(u2(0));                       // minor_version
        out.add(u2(52));                       // major_version = Java 8，向下兼容到 JDK 8
        out.add(u2(cpCount));
        for (byte[] entry : pool) {
            out.add(entry);
        }
        out.add(u2(0x0021));                   // ACC_PUBLIC | ACC_SUPER
        out.add(u2(classThis));
        out.add(u2(classSuper));
        out.add(u2(0));                        // interfaces_count
        out.add(u2(0));                        // fields_count
        out.add(u2(0));                        // methods_count
        out.add(u2(0));                        // attributes_count
        return concat(out);
    }

    private static int addUtf8(List<byte[]> pool, String value) {
        byte[] raw;
        try {
            raw = value.getBytes("UTF-8");
        } catch (Exception e) {
            throw new IllegalStateException(e);
        }
        List<byte[]> parts = new ArrayList<byte[]>();
        parts.add(new byte[] {1});
        parts.add(u2(raw.length));
        parts.add(raw);
        pool.add(concat(parts));
        return pool.size();
    }

    private static int addClass(List<byte[]> pool, int nameIndex) {
        List<byte[]> parts = new ArrayList<byte[]>();
        parts.add(new byte[] {7});
        parts.add(u2(nameIndex));
        pool.add(concat(parts));
        return pool.size();
    }

    private static byte[] u2(int v) {
        return new byte[] {(byte) (v >>> 8), (byte) v};
    }

    private static byte[] u4(long v) {
        return new byte[] {(byte) (v >>> 24), (byte) (v >>> 16), (byte) (v >>> 8), (byte) v};
    }

    private static byte[] concat(List<byte[]> parts) {
        int total = 0;
        for (byte[] p : parts) {
            total += p.length;
        }
        byte[] out = new byte[total];
        int at = 0;
        for (byte[] p : parts) {
            System.arraycopy(p, 0, out, at, p.length);
            at += p.length;
        }
        return out;
    }

    /** 把生成的字节交给一个独立的类加载器，使 dump / JFR 里的类加载器链可辨。 */
    private static final class GeneratedLoader extends ClassLoader {
        GeneratedLoader(ClassLoader parent) {
            super(parent);
        }

        Class<?> defineGenerated(String dottedName) {
            String internal = dottedName.replace('.', '/');
            byte[] bytes = classFile(internal);
            return defineClass(dottedName, bytes, 0, bytes.length);
        }
    }

    /** 预留：与 Proxy 一起使用时避免 JIT 认为 handler 无用而被消除。 */
    @SuppressWarnings("unused")
    private static final Class<?> KEEP_REF = InvocationHandler.class;

    private static void sleepQuietly(long millis) {
        try {
            Thread.sleep(millis);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }
}
