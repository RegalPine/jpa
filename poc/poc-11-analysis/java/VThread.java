// POC-11 虚拟线程数据采集（JPA-09-004 §14.3 最小验证）。
//
// 只验一件事，但把它做扎实：**Virtual Thread 与 Carrier Thread 的身份不得混淆**。
// 为此刻意造出四种可区分形态：
//   1) 正在挂载执行的虚拟线程（busy）
//   2) 阻塞在 LockSupport.park 的虚拟线程（可卸载 ⇒ unmounted）
//   3) 在 synchronized 块内睡觉的虚拟线程（**pinning**：载体被钉住）
//   4) 传统线程池里的平台线程（对照组，绝不该被识别成虚拟线程）
//
// 采集方式：`jcmd <pid> Thread.dump_to_file -format=json <path>`（JDK 16+），
// 该 dump 分别列出虚拟线程与其载体。
public class VThread {

    static final Object MONITOR = new Object();

    public static void main(String[] argv) throws Exception {
        long secs = argv.length > 0 ? Long.parseLong(argv[0]) : 60L;

        Thread busy = Thread.ofVirtual().name("vt-busy").start(() -> {
            long x = 0;
            while (true) {
                x++;
                if (x == Long.MAX_VALUE) {
                    System.out.print("");
                }
            }
        });

        Thread parked = Thread.ofVirtual().name("vt-parked").start(() -> {
            java.util.concurrent.locks.LockSupport.park("waiting-for-nothing");
        });

        // pinning：持有 monitor 时睡觉 ⇒ 载体不能卸载
        Thread pinned = Thread.ofVirtual().name("vt-pinned").start(() -> {
            synchronized (MONITOR) {
                try {
                    Thread.sleep(90_000);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            }
        });

        Thread parked2 = Thread.ofVirtual().name("vt-parked-2").start(() -> {
            java.util.concurrent.locks.LockSupport.park();
        });

        // 传统线程池：对照组
        java.util.concurrent.ExecutorService pool =
                java.util.concurrent.Executors.newFixedThreadPool(3, r -> new Thread(r, "pool-worker"));
        for (int i = 0; i < 3; i++) {
            pool.submit(() -> {
                try {
                    Thread.sleep(90_000);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            });
        }

        System.out.println("VT_BUSY_ID=" + busy.threadId() + " VIRTUAL=" + busy.isVirtual());
        System.out.println("VT_PARKED_ID=" + parked.threadId() + " VIRTUAL=" + parked.isVirtual());
        System.out.println("VT_PINNED_ID=" + pinned.threadId() + " VIRTUAL=" + pinned.isVirtual());
        System.out.println("VT_PARKED2_ID=" + parked2.threadId() + " VIRTUAL=" + parked2.isVirtual());
        System.out.println("PID=" + ProcessHandle.current().pid());
        System.out.flush();

        Thread.sleep(secs * 1000L);
        pool.shutdownNow();
    }
}
