// POC-11 GC 数据采集负载（JPA-09-004 §14.1）。
//
// 一个类覆盖 §14.1 需要区分的四种 GC 形态，靠 mode 参数切换分配行为：
//   churn     短命对象高频分配        → Young GC（G1 Evacuation Pause）
//   promote   持续存活对象晋升        → 老年代增长 + Mixed GC + 晋升速率可测
//   full      存活集逼近堆上限        → Pause Full（含 to-space exhausted 路径）
//   humongous 超大对象分配            → G1 Humongous Allocation 触发原因
//
// 输出走 stdout 的计数行，便于与 GC 日志交叉核对（「分配速率」这类指标
// 必须有独立的应用侧计数作对照，否则只能自说自话）。
//
// 注意：本文件必须同时能被 JDK 8 编译（只用 JDK 8 已有 API），
// 因此这里不能用 ProcessHandle 等新 API。
public class GcWorkload {

    // 保留区：promote/full 模式下把对象挂进来，防止被立即回收。
    static final java.util.ArrayDeque<Object> KEEP = new java.util.ArrayDeque<Object>();
    static volatile long sunk;

    /** 当前堆使用率（用于把活集压在可控区间，而不是把样本跑成 OOM）。 */
    static double usedRatio() {
        Runtime r = Runtime.getRuntime();
        long used = r.totalMemory() - r.freeMemory();
        long max = r.maxMemory();
        return max <= 0 ? 0.0 : (double) used / (double) max;
    }

    public static void main(String[] argv) throws Exception {
        String mode = argv.length > 0 ? argv[0] : "churn";
        long secs = argv.length > 1 ? Long.parseLong(argv[1]) : 10L;
        long deadline = System.currentTimeMillis() + secs * 1000L;
        long allocatedBytes = 0L;
        long batches = 0L;
        int round = 0;

        while (System.currentTimeMillis() < deadline) {
            round++;
            if ("churn".equals(mode)) {
                // 每批 2 MB 短命对象，方法返回即不可达
                byte[] a = new byte[64 * 1024];
                byte[] b = new byte[64 * 1024];
                byte[] c = new byte[64 * 1024];
                byte[] d = new byte[64 * 1024];
                a[0] = 1; b[0] = 1; c[0] = 1; d[0] = 1;
                sunk = a[0] + b[0] + c[0] + d[0];
                allocatedBytes += 4L * 64 * 1024;
            } else if ("promote".equals(mode)) {
                // 每轮保留 64 KB，活集持续增长 ⇒ 必然晋升老年代并触发 Mixed GC。
                // 到 60% 堆占用就丢掉四分之一：既保住「高存活率」形态，又不至于
                // 直接 OOM（OOM 的样本只适合看 Pause Full，看不到稳态 Mixed 周期）
                KEEP.add(new byte[64 * 1024]);
                allocatedBytes += 64L * 1024;
                if (usedRatio() > 0.60) {
                    for (int i = 0; i < KEEP.size() / 4 && !KEEP.isEmpty(); i++) {
                        KEEP.poll();
                    }
                }
            } else if ("full".equals(mode)) {
                // 逼近堆上限：保留大块直到触发 Full GC / to-space 失败
                KEEP.add(new byte[512 * 1024]);
                allocatedBytes += 512L * 1024;
                if (KEEP.size() > 4096) {
                    // 释放一半，让 Full GC 有可回收空间但活集仍然很高
                    for (int i = 0; i < 2048 && !KEEP.isEmpty(); i++) {
                        KEEP.poll();
                    }
                }
            } else if ("humongous".equals(mode)) {
                // 3 MB 单块：超过 G1 区域一半 ⇒ 走 humongous 分配路径
                byte[] big = new byte[3 * 1024 * 1024];
                big[0] = 1;
                sunk = big[0];
                allocatedBytes += 3L * 1024 * 1024;
            } else {
                Thread.sleep(50);
            }
            batches++;
            if (round % 2048 == 0) {
                Thread.sleep(2);
            }
        }

        // 应用侧对账行：POC-11 的分配速率指标要与此数量级一致才算互相印证
        System.out.println("WORKLOAD mode=" + mode
                + " batches=" + batches
                + " allocated_bytes=" + allocatedBytes
                + " kept=" + KEEP.size()
                + " heap_mb=" + (Runtime.getRuntime().totalMemory() / 1048576)
                + " free_mb=" + (Runtime.getRuntime().freeMemory() / 1048576));
    }
}
