// POC-11 §14.3 的 P6 补验数据采集（JPA-09-004 §14.3 留项 → P6 计划 Stage 0.3）。
//
// **不改 VThread.java，也不改既有 §14.3 结论**：本类只补三件原来明写「留 P6」的事——
//   1) Mount/Unmount 的**事件时序**（需要同一进程的多份快照 + 快照自身携带的 time 字段）；
//   2) Pinning 的**持续时长**（不能只判「有 pinning」，要给跨快照的下界）；
//   3) 虚拟线程 × 线程池的**组合语义**（四种载体混布，验「容器归属 ≠ 提交者归属」）。
//
// 采集：`jcmd <pid> Thread.dump_to_file -format=json <path>`，间隔 2 s 抓 3 份，
// 再在 pinning 结束之后抓第 4 份（用来给 pinning 时长一个上界）。
// 全程只用 JDK 内置 API，零第三方依赖。
import java.util.concurrent.CompletableFuture;

public class VThreadPools {

    static final Object MON = new Object();
    static volatile boolean stop = false;

    public static void main(String[] argv) throws Exception {
        // pinning 窗口固定 12 s：够 3 份快照落在窗口内，又能在窗口外抓到第 4 份
        long pinSecs = 12L;
        long secs = argv.length > 0 ? Long.parseLong(argv[0]) : 45L;

        // ── 1) Mount/Unmount 时序 ──
        // 一个虚拟线程反复 park，由平台线程每 700 ms unpark 一次。
        // 单快照只能给「此刻挂着/没挂」，多快照差分才能给出挂载区间。
        java.util.concurrent.atomic.AtomicReference<Thread> toWake =
                new java.util.concurrent.atomic.AtomicReference<>();
        Thread flapper = Thread.ofVirtual().name("vt-flap").start(() -> {
            while (!stop) {
                java.util.concurrent.locks.LockSupport.park("cycle");
            }
        });
        toWake.set(flapper);
        Thread waker =
                new Thread(
                        () -> {
                            while (!stop) {
                                try {
                                    Thread.sleep(700L);
                                } catch (InterruptedException e) {
                                    return;
                                }
                                java.util.concurrent.locks.LockSupport.unpark(toWake.get());
                            }
                        },
                        "waker-platform");
        waker.setDaemon(true);
        waker.start();

        // ── 2) Pinning 持续时长 ──
        // synchronized 块内 sleep：JDK 21 上挂载的载体无法卸载（JEP 491 已知限制）。
        // 时长由应用自己打印（pinSecs），解析侧只能用快照间隔给下界——这正是要验的口径。
        Thread pinned =
                Thread.ofVirtual()
                        .name("vt-pinned-window")
                        .start(
                                () -> {
                                    synchronized (MON) {
                                        try {
                                            Thread.sleep(pinSecs * 1000L);
                                        } catch (InterruptedException e) {
                                            Thread.currentThread().interrupt();
                                        }
                                    }
                                });

        // ── 3a) 虚拟线程执行器（每任务一虚拟线程）──
        java.util.concurrent.ExecutorService vpool =
                java.util.concurrent.Executors.newVirtualThreadPerTaskExecutor();
        for (int i = 0; i < 3; i++) {
            final int k = i;
            vpool.submit(
                    () -> {
                        try {
                            Thread.sleep(25_000L);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                        }
                        return k;
                    });
        }

        // ── 3b) 平台池里创建虚拟线程（容器归属陷阱）──
        // 由平台 worker 启动的虚拟线程，绝不能被算进那个 ThreadPoolExecutor 的容器里。
        java.util.concurrent.ExecutorService ppool =
                java.util.concurrent.Executors.newFixedThreadPool(2, r -> new Thread(r, "plat-worker"));
        ppool.submit(
                () -> {
                    Thread v =
                            Thread.ofVirtual()
                                    .name("vt-born-in-platform-pool")
                                    .start(
                                            () -> {
                                                try {
                                                    Thread.sleep(25_000L);
                                                } catch (InterruptedException e) {
                                                    Thread.currentThread().interrupt();
                                                }
                                            });
                    System.out.println("VT_BORN_ID=" + v.threadId());
                });

        // ── 3c) 有界平台池 + CallerRunsPolicy，由虚拟线程提交（组合语义）──
        // 池饱和后任务回落到调用者身上 ⇒ 一个「平台池的任务」实际跑在虚拟线程上。
        java.util.concurrent.BlockingQueue<Runnable> bq = new java.util.concurrent.ArrayBlockingQueue<>(1);
        java.util.concurrent.ThreadPoolExecutor bounded =
                new java.util.concurrent.ThreadPoolExecutor(
                        1,
                        1,
                        0L,
                        java.util.concurrent.TimeUnit.SECONDS,
                        bq,
                        r -> new Thread(r, "bounded-worker"),
                        new java.util.concurrent.ThreadPoolExecutor.CallerRunsPolicy());
        for (int i = 0; i < 2; i++) {
            bounded.execute(
                    () -> {
                        try {
                            Thread.sleep(25_000L);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                        }
                    });
        }
        Thread callerRuns =
                Thread.ofVirtual()
                        .name("vt-caller-runs")
                        .start(
                                () -> {
                                    // 队列已满 + 线程已满 ⇒ CallerRuns ⇒ 这段在虚拟线程上执行
                                    bounded.execute(
                                            () -> {
                                                try {
                                                    Thread.sleep(25_000L);
                                                } catch (InterruptedException e) {
                                                    Thread.currentThread().interrupt();
                                                }
                                            });
                                    while (!stop) {
                                        try {
                                            Thread.sleep(500L);
                                        } catch (InterruptedException e) {
                                            return;
                                        }
                                    }
                                });

        // ── 3d) CompletableFuture 链跨虚拟线程 ──
        java.util.concurrent.CompletableFuture<String> unused =
                CompletableFuture.supplyAsync(() -> "a", vpool)
                        .thenApplyAsync(s -> s + "b", vpool)
                        .thenComposeAsync(
                                s -> CompletableFuture.supplyAsync(() -> s + "c", vpool), vpool);

        System.out.println("PIN_SECS=" + pinSecs);
        System.out.println("FLAPPER_ID=" + flapper.threadId() + " VIRTUAL=" + flapper.isVirtual());
        System.out.println("PINNED_ID=" + pinned.threadId() + " VIRTUAL=" + pinned.isVirtual());
        System.out.println("CALLER_RUNS_ID=" + callerRuns.threadId());
        System.out.println("PID=" + ProcessHandle.current().pid());
        System.out.flush();

        Thread.sleep(secs * 1000L);
        stop = true;
        java.util.concurrent.locks.LockSupport.unpark(flapper);
        vpool.shutdownNow();
        ppool.shutdownNow();
        bounded.shutdownNow();
    }
}
