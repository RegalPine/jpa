// POC-02 被测目标：一个可预测、可持续运行、会分配对象的 JVM。
//
// 三种场景共用本类，只靠启动参数区分（JPA-09-004 §5.4 第 1/2/7 项）：
//   A 正常可 Attach        java -Xmx128m DemoJvm 60
//   B 禁用 Attach 机制     java -XX:+DisableAttachMechanism DemoJvm 60
//   C 开启本地 JMX         java -Dcom.sun.management.jmxremote DemoJvm 60
//
// 不依赖任何第三方库，保证在 JDK 8 与 JDK 21 上都能编译运行。
public final class DemoJvm {

    private static volatile boolean stop = false;
    private static long sink = 0L;

    public static void main(String[] args) throws Exception {
        long seconds = args.length > 0 ? Long.parseLong(args[0]) : 30L;
        final long deadline = System.currentTimeMillis() + seconds * 1000L;

        Thread worker = new Thread(new Runnable() {
            public void run() {
                while (!stop && System.currentTimeMillis() < deadline) {
                    // 持续产生小对象分配，让 GC/JFR 侧有真实事件可观测
                    for (int i = 0; i < 20000; i++) {
                        sink += ("jpa-poc-02-" + i).hashCode();
                    }
                    try {
                        Thread.sleep(20L);
                    } catch (InterruptedException e) {
                        return;
                    }
                }
            }
        }, "demo-worker");
        worker.setDaemon(false);
        worker.start();

        System.out.println("DemoJvm pid=" + pid() + " seconds=" + seconds
                + " java.version=" + System.getProperty("java.version")
                + " java.home=" + System.getProperty("java.home"));
        System.out.flush();

        while (System.currentTimeMillis() < deadline) {
            Thread.sleep(200L);
        }
        stop = true;
        worker.join(1000L);
        System.out.println("DemoJvm exiting sink=" + sink);
    }

    /** JDK 9+ 有 ManagementFactory... 为了兼容 JDK 8，这里用运行时名字反解 PID。 */
    private static String pid() {
        String name = java.lang.management.ManagementFactory.getRuntimeMXBean().getName();
        int at = name.indexOf('@');
        return at > 0 ? name.substring(0, at) : name;
    }
}
