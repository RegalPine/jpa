package com.jpa.smoke;

import java.util.concurrent.locks.ReentrantLock;

/**
 * Thread Dump 双通道差分的目标负载（计划 §Stage 5 的实证面；POC-13 臂 5 / POC-14 F 臂）。
 *
 * <p>为什么要专门写一台而不是复用 {@code OnlineTarget}：WP-P7-009 要证的是一件
 * <b>段落级</b>的事——{@code Locked ownable synchronizers} 由 {@code -l} 决定而不是由
 * jcmd/jstack 决定。要证它必须让目标<b>确实持有</b>一把 {@code java.util.concurrent} 锁，
 * 否则两通道都回 0 条，差分恒等，什么也没测出来（首轮 POC-11 就是这个形状，
 * 并把结论错归给了工具，见 JPA-P3 交付清单 D-33）。
 *
 * <p>三件事必须同时成立，缺一件事就退化成「0 == 0」的假绿：
 * <ol>
 * <li>至少一把锁<b>被真实持有</b>（{@code HOLDERS} 个 holder 线程各持一把）；
 * <li>至少一把锁<b>有人在等</b>（{@code WAITERS} 个 waiter 线程阻塞在 {@code lock()} 上；
 * AQS 等待在 dump 里写作 {@code - parking to wait for} 而<b>不是</b> {@code waiting to lock}——
 * 后者是 monitor，两者在 {@code JPA-04-007 §8.3} 是两个不同实体，混了就证明不了自己没混）；
 * <li>虚拟线程要起（{@code VIRTUALS} 台），好让「两通道 0 出现」这个负面结论
 * 有被测对象。
 * </ol>
 *
 * <p><b>编译纪律</b>：同一份源要在 JDK 8 与 JDK 21 两臂都编过（{@code §15.7}
 * 「Bridge 版本兼容」的字面要求）。{@code Thread.ofVirtual()} 是 21 才有的 API，
 * 直接写会让 JDK 8 臂编译失败，故走反射；反射拿不到就退化成平台线程，
 * 并在 {@code virtualsMode} 里记下退化事实——这台目标的虚拟线程数会被读成 0，
 * 那正是需要落档的信息，不该由一行 {@code // TODO} 代替。
 */
public final class LockTarget {

    /** 持有锁的线程数（写死 1 就分不清「持有」与「恰好没抢到」）。 */
    private static final int HOLDERS = 2;

    /** 等锁的线程数。 */
    private static final int WAITERS = 3;

    /** 起的虚拟线程数。 */
    private static final int VIRTUALS = 4;

    /** 虚拟线程到底走的是 {@code ofVirtual} 还是退化成平台线程（进 dump 尾部便于核对）。 */
    private static String virtualsMode = "unknown";

    /** 存活秒数；到点自己退出，避免冒烟脚本被打断后留下一台僵尸目标。 */
    private static long lifeSeconds = 600L;

    private LockTarget() {
    }

    public static void main(String[] args) throws Exception {
        for (int index = 0; index + 1 < args.length; index += 2) {
            if ("--life-seconds".equals(args[index])) {
                lifeSeconds = Long.parseLong(args[index + 1]);
            }
        }
        ReentrantLock[] locks = new ReentrantLock[HOLDERS];
        for (int index = 0; index < HOLDERS; index++) {
            locks[index] = new ReentrantLock();
            final int slot = index;
            Thread holder = new Thread(new Runnable() {
                public void run() {
                    locks[slot].lock();
                    sleepForever();
                }
            }, "lock-holder-" + index);
            holder.setDaemon(true);
            holder.start();
        }
        // 持有者必须先拿到锁，否则 waiter 会与 holder 抢同一把，段内容就不可预期。
        Thread.sleep(300L);
        for (int index = 0; index < WAITERS; index++) {
            final int slot = index % HOLDERS;
            Thread waiter = new Thread(new Runnable() {
                public void run() {
                    locks[slot].lock();
                    locks[slot].unlock();
                }
            }, "lock-waiter-" + index);
            waiter.setDaemon(true);
            waiter.start();
        }
        startVirtuals();
        Thread.sleep(200L);
        report();
        // 主线程不退出：非 daemon 主线程活着才能保证进程不被 daemon 线程的结束带走。
        Thread.sleep(Math.max(1L, lifeSeconds) * 1000L);
        System.out.println("LockTarget 到期退出");
    }

    /**
     * 反射起虚拟线程；JDK 8 上没有该 API，退化为平台线程并记档。
     *
     * <p><b>为什么不能用 {@code builder.getClass()} 查方法</b>：{@code Thread.ofVirtual()}
     * 返回的实现类是 {@code java.lang.ThreadBuilders$VirtualThreadBuilder}——<b>包私有</b>。
     * 从它身上拿到的 {@code Method} 直接 {@code invoke} 会被拒（本机实测
     * {@code IllegalAccessException}），而同名方法在公开接口上，invoke 走虚分派完全
     * 合法。写错不会编译失败，只会让这台目标静默退化成平台线程——那么
     * 「两通道 0 出现」的负面结论就没有了被测对象，正好是类注释里警告的假绿形状。
     */
    private static void startVirtuals() {
        try {
            Class<?> builder = Class.forName("java.lang.Thread");
            Object virtualBuilder = builder.getMethod("ofVirtual").invoke(null);
            // 方法一律从公开接口上查，不从未公布的实现类上查。
            Class<?> builderInterface = Class.forName("java.lang.Thread$Builder");
            for (int index = 0; index < VIRTUALS; index++) {
                Object named = builderInterface
                        .getMethod("name", String.class)
                        .invoke(virtualBuilder, "busy-vt-" + index);
                Thread thread = (Thread) builderInterface
                        .getMethod("start", Runnable.class)
                        .invoke(named, new Runnable() {
                            public void run() {
                                sleepForever();
                            }
                        });
                if (thread == null) {
                    virtualsMode = "start-returned-null";
                    return;
                }
            }
            virtualsMode = "ofVirtual";
        } catch (Throwable absent) {
            virtualsMode = "platform-fallback: " + absent.getClass().getSimpleName();
            for (int index = 0; index < VIRTUALS; index++) {
                Thread thread = new Thread(new Runnable() {
                    public void run() {
                        sleepForever();
                    }
                }, "busy-vt-" + index);
                thread.setDaemon(true);
                thread.start();
            }
        }
    }

    private static void sleepForever() {
        try {
            Thread.sleep(Long.MAX_VALUE);
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
        }
    }

    /**
     * 把负载形状打到 stdout。
     *
     * <p>冒烟脚本要靠这一行核对「dump 里看到的锁持有数与目标自述的装载数是否同量级」，
     * 而不是拿一个魔数当断言。虚拟线程那行尤其重要：{@code Thread.print} 报 0 台，
     * 而这里说了 4 台，两者的差就是 WP-P7-009 要披露的 ABSENT。
     */
    private static void report() {
        System.out.println("LOCK_TARGET holders=" + HOLDERS + " waiters=" + WAITERS
                + " virtuals=" + VIRTUALS + " virtuals_mode=" + virtualsMode
                + " pid=" + pid());
        System.out.flush();
    }

    /** 进程号（JDK 8 无 {@code ProcessHandle}，走 {@code RuntimeMXBean.getName()} 的 {@code pid@host}）。 */
    private static String pid() {
        String name = java.lang.management.ManagementFactory.getRuntimeMXBean().getName();
        int at = name.indexOf('@');
        return at > 0 ? name.substring(0, at) : name;
    }
}
