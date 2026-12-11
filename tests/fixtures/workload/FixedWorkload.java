/*
 * FixedWorkload —— JPA Golden Dataset 可控 JVM 工作负载。
 *
 * 目的：以确定性、可复现的方式同时产生
 *   1) 频繁 Young GC（分配压力）        → GC Log / JFR GC 事件
 *   2) 方法级 CPU 热点与调用栈          → JFR ExecutionSample
 *   3) 多种线程状态与锁竞争             → Thread Dump（RUNNABLE / WAITING / TIMED_WAITING / BLOCKED）
 *   4) 虚拟线程周期性任务（JDK 21+）     → JFR 虚拟线程事件
 *
 * 许可：BSD-3-Clause（随仓库 LICENSE）。来源标记 self-generated，无第三方代码。
 * 无任何外部依赖，可用 `javac --release 21 FixedWorkload.java` 直接编译。
 *
 * 用法：java FixedWorkload [durationSeconds=20] [workers=6] [seed=20260101]
 *
 * 确定性：所有数据由固定 seed 的线性同余生成器产生，跨运行可复现；
 * 结束前打印 `WORKLOAD-SUMMARY|iterations=..|bytes=..|checksum=..|workers=..`
 * 供样本 meta.yaml 的 expected 断言引用。
 */

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicLong;

public final class FixedWorkload {

    /** 确定性随机源（Numerical Recipes LCG），避免依赖 JDK 内部随机实现细节。 */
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

    private static final Object LOCK = new Object();
    private static final AtomicLong ITERATIONS = new AtomicLong();
    private static final AtomicLong ALLOCATED_BYTES = new AtomicLong();
    private static final AtomicLong CHECKSUM = new AtomicLong();

    private FixedWorkload() {
    }

    public static void main(String[] args) throws Exception {
        int durationSeconds = args.length > 0 ? Integer.parseInt(args[0]) : 20;
        int workers = args.length > 1 ? Integer.parseInt(args[1]) : 6;
        long seed = args.length > 2 ? Long.parseLong(args[2]) : 20260101L;

        System.out.println("WORKLOAD-BEGIN|duration=" + durationSeconds
                + "|workers=" + workers + "|seed=" + seed
                + "|java=" + System.getProperty("java.version")
                + "|vm=" + System.getProperty("jvm.name", "HotSpot")
                + "|arch=" + System.getProperty("os.arch"));

        long deadline = System.nanoTime() + durationSeconds * 1_000_000_000L;
        List<Thread> threads = new ArrayList<>();

        // 1) 分配 + CPU 混合型 worker：制造 Young GC、CPU 热点与 RUNNABLE/TIMED_WAITING 交替。
        for (int i = 0; i < workers; i++) {
            final int id = i;
            Thread t = new Thread(() -> churnWorker(id, deadline), "workload-worker-" + i);
            t.setDaemon(true);
            threads.add(t);
            t.start();
        }

        // 2) 锁持有者与竞争者：Thread Dump 中形成 BLOCKED + "locked by" 关系链。
        Thread holder = new Thread(() -> holdLock(deadline), "workload-lock-holder");
        holder.setDaemon(true);
        threads.add(holder);
        holder.start();
        for (int i = 0; i < 2; i++) {
            Thread contender = new Thread(() -> contendLock(deadline), "workload-lock-contender-" + i);
            contender.setDaemon(true);
            threads.add(contender);
            contender.start();
        }

        // 3) 长期 WAITING 线程：Object.wait() 路径。
        Thread waiter = new Thread(() -> waitForever(), "workload-waiter");
        waiter.setDaemon(true);
        threads.add(waiter);
        waiter.start();

        // 4) 虚拟线程周期任务（JDK 21+）：验证 JPA 对虚拟线程的识别能力。
        CountDownLatch virtualDone = new CountDownLatch(1);
        Thread virtualLauncher = new Thread(() -> {
            try (var executor = Executors.newVirtualThreadPerTaskExecutor()) {
                while (System.nanoTime() < deadline) {
                    for (int i = 0; i < 8; i++) {
                        executor.submit(() -> {
                            try {
                                Thread.sleep(40L);
                            } catch (InterruptedException e) {
                                Thread.currentThread().interrupt();
                            }
                            return 1;
                        });
                    }
                    sleepQuietly(200L);
                }
            }
            virtualDone.countDown();
        }, "workload-virtual-launcher");
        virtualLauncher.setDaemon(true);
        threads.add(virtualLauncher);
        virtualLauncher.start();

        // 主线程等待总时长到点。
        while (System.nanoTime() < deadline) {
            sleepQuietly(100L);
        }

        // 收尾：唤醒 waiter 使其自然退出，避免残留线程影响 JVM 关闭观察。
        synchronized (LOCK) {
            LOCK.notifyAll();
        }
        virtualDone.await();

        System.out.println("WORKLOAD-SUMMARY|iterations=" + ITERATIONS.get()
                + "|bytes=" + ALLOCATED_BYTES.get()
                + "|checksum=" + CHECKSUM.get()
                + "|workers=" + workers);
        System.out.println("WORKLOAD-END|ok=true");
    }

    /** 交替进行「分配/计算」与「短暂休眠」，使线程在 RUNNABLE 与 TIMED_WAITING 间循环。 */
    private static void churnWorker(int id, long deadline) {
        Lcg rng = new Lcg(0x9E3779B97F4A7C15L + id * 1099511628211L);
        long localIterations = 0L;
        long localChecksum = 0L;
        while (System.nanoTime() < deadline) {
            // 分配 64 KB 载荷并保留强引用若干轮，触发 G1 Young GC。
            List<byte[]> retained = new ArrayList<>(16);
            int batches = 4 + rng.nextInt(4);
            for (int b = 0; b < batches; b++) {
                byte[] payload = new byte[64 * 1024];
                payload[0] = (byte) rng.next();
                payload[payload.length - 1] = (byte) (localIterations & 0xFF);
                retained.add(payload);
                localChecksum ^= mix(payload, rng);
            }
            ALLOCATED_BYTES.addAndGet((long) batches * 64 * 1024);
            localIterations += batches;

            // 制造有深度的 CPU 调用栈，供 JFR ExecutionSample 采样。
            localChecksum += deepCompute(200_000 + rng.nextInt(100_000));

            // 让出一段时间片，形成 TIMED_WAITING 状态。
            sleepQuietly(30L + rng.nextInt(40));
        }
        ITERATIONS.addAndGet(localIterations);
        CHECKSUM.addAndGet(localChecksum);
    }

    /** 混合字节内容到 64 位校验和（避免 JIT 消除分配）。 */
    private static long mix(byte[] payload, Lcg rng) {
        long sum = rng.next();
        for (int i = 0; i < payload.length; i += 4096) {
            sum = sum * 131L + payload[i];
        }
        return sum;
    }

    /** 递归 + 循环的 CPU 热点，栈深度稳定，便于火焰图基线核对。 */
    private static long deepCompute(int iterations) {
        long acc = 0L;
        for (int i = 0; i < iterations; i++) {
            acc = frame3(acc + i);
        }
        return acc;
    }

    private static long frame3(long value) {
        return frame2(value * 3L + 1L);
    }

    private static long frame2(long value) {
        return frame1(value ^ (value >>> 17));
    }

    private static long frame1(long value) {
        return value * 0x517CC1B7L;
    }

    private static void holdLock(long deadline) {
        while (System.nanoTime() < deadline) {
            synchronized (LOCK) {
                sleepQuietly(1200L);
            }
            sleepQuietly(120L);
        }
    }

    private static void contendLock(long deadline) {
        while (System.nanoTime() < deadline) {
            synchronized (LOCK) {
                sleepQuietly(50L);
            }
            sleepQuietly(150L);
        }
    }

    private static void waitForever() {
        synchronized (LOCK) {
            try {
                LOCK.wait();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private static void sleepQuietly(long millis) {
        try {
            Thread.sleep(millis);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }
}
