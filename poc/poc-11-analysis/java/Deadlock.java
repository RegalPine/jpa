// POC-11 死锁与锁竞争数据采集（JPA-09-004 §14.2）。
//
// mode:
//   deadlock    两线程按相反顺序持锁等锁 ⇒ JVM 自身会报 "Found one Java-level deadlock"
//               （这是等待环证据的**外部对照**：自研等待图必须独立找到同一个环）
//   threeway    三线程成环（A→B→C→A），验证环检测不止支持二元环
//   notdeadlock 两线程同序取锁 ⇒ 只有 BLOCKED 竞争，没有环
//               （反例：证明检测器不会把「长等待」误判成死锁）
//   selflock    同线程重入同一把锁 ⇒ 永不阻塞
//               （反例：把 owner == waiter 当环的实现会在这里误报）
//   monitor     monitor 竞争 + ownable synchronizer 拥有 + WAITING，用于锁类型区分
//
// 关键点：线程在**已进入**外层 synchronized 后阻塞在内层锁的获取上，
// 因此死锁是持久的（不是几百毫秒的窗口），dump 抓得到。
// 进程打印自身 pid 后挂住，由采集脚本用 jcmd Thread.print 取 dump。
public class Deadlock {

    static final Object A = new Object();
    static final Object B = new Object();
    static final Object C = new Object();

    public static void main(String[] argv) throws Exception {
        String mode = argv.length > 0 ? argv[0] : "deadlock";
        switch (mode) {
            case "deadlock": {
                t("dl-1", () -> {
                    synchronized (A) {
                        sleepQuiet(300);
                        synchronized (B) {
                            sleepQuietLong();
                        }
                    }
                }).start();
                t("dl-2", () -> {
                    synchronized (B) {
                        sleepQuiet(300);
                        synchronized (A) {
                            sleepQuietLong();
                        }
                    }
                }).start();
                break;
            }
            case "threeway": {
                t("dl-3a", () -> {
                    synchronized (A) {
                        sleepQuiet(300);
                        synchronized (B) {
                            sleepQuiet(200);
                            synchronized (C) {
                                sleepQuietLong();
                            }
                        }
                    }
                }).start();
                t("dl-3b", () -> {
                    synchronized (B) {
                        sleepQuiet(300);
                        synchronized (C) {
                            sleepQuiet(200);
                            synchronized (A) {
                                sleepQuietLong();
                            }
                        }
                    }
                }).start();
                t("dl-3c", () -> {
                    synchronized (C) {
                        sleepQuiet(300);
                        synchronized (A) {
                            sleepQuiet(200);
                            synchronized (B) {
                                sleepQuietLong();
                            }
                        }
                    }
                }).start();
                break;
            }
            case "notdeadlock": {
                Runnable r = () -> {
                    // 顺序一致：只排队，不成环
                    for (int i = 0; i < 40; i++) {
                        synchronized (A) {
                            sleepQuiet(120);
                            synchronized (B) {
                                sleepQuiet(120);
                            }
                        }
                    }
                };
                t("free-1", r).start();
                t("free-2", r).start();
                break;
            }
            case "selflock": {
                t("self-1", () -> {
                    synchronized (A) {
                        synchronized (A) {
                            sleepQuietLong();
                        }
                    }
                }).start();
                break;
            }
            case "monitor": {
                java.util.concurrent.locks.ReentrantLock lk = new java.util.concurrent.locks.ReentrantLock();
                t("mon-hold", () -> {
                    lk.lock();                 // 拥有 ownable synchronizer
                    sleepQuietLong();
                }).start();
                t("mon-wait", () -> {
                    synchronized (C) {         // 持 monitor
                        try {
                            C.wait(0);         // WAITING (on object monitor)
                        } catch (InterruptedException ignored) {
                            Thread.currentThread().interrupt();
                        }
                    }
                }).start();
                t("mon-blocked", () -> {
                    synchronized (A) {
                        sleepQuietLong();
                    }
                }).start();
                t("mon-blocked2", () -> {
                    sleepQuiet(200);
                    synchronized (A) {         // BLOCKED on A
                        sleepQuietLong();
                    }
                }).start();
                t("mon-parked", () -> {
                    java.util.concurrent.locks.LockSupport.park("waiting");
                }).start();
                break;
            }
            case "io": {
                // RUNNABLE 但不吃 CPU 的经典形态：阻塞在 accept/read 的线程
                // 状态是 RUNNABLE，而 cpu/elapsed 比≈0 —— §14.4 第 2 条最硬的实证
                try {
                    final java.net.ServerSocket ss = new java.net.ServerSocket(0);
                    t("io-accept", () -> {
                        try {
                            ss.accept();
                        } catch (java.io.IOException ignored) {
                        }
                    }).start();
                    final java.net.Socket c = new java.net.Socket("127.0.0.1", ss.getLocalPort());
                    t("io-read", () -> {
                        try {
                            c.getInputStream().read();
                        } catch (java.io.IOException ignored) {
                        }
                    }).start();
                    System.out.println("IO_PORT=" + ss.getLocalPort());
                } catch (java.io.IOException e) {
                    System.out.println("IO_FAIL=" + e);
                }
                break;
            }
            case "lifecycle": {
                // 短命线程：第一批立刻结束，第二批存活 ⇒ 两次快照可对比出生命周期
                for (int i = 0; i < 6; i++) {
                    final int k = i;
                    t("short-lived-" + i, () -> {
                        try {
                            Thread.sleep(1500 + k * 300);
                        } catch (InterruptedException ignored) {
                            Thread.currentThread().interrupt();
                        }
                    }).start();
                }
                for (int i = 0; i < 3; i++) {
                    t("long-lived-" + i, () -> sleepQuietLong()).start();
                }
                break;
            }
            default:
                break;
        }

        System.out.println("PID=" + ProcessHandle.current().pid() + " MODE=" + mode);
        System.out.flush();
        // 主线程挂住，等外部抓 dump
        Thread.sleep(90_000);
    }

    static Thread t(String name, Runnable r) {
        Thread th = new Thread(r, name);
        th.setDaemon(false);
        return th;
    }

    static void sleepQuiet(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    static void sleepQuietLong() {
        sleepQuiet(85_000);
    }
}
