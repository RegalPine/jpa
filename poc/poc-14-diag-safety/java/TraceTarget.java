// POC-14 D/E 臂的受控目标。契约极简，且**故意**与产品代码零耦合：
//   args[0] = 被测调用次数（自检行里原样回显，供复测侧对账）
//   args[1] = 起跑前的忙等毫秒数（0 = 不忙等）
//   args[2] = 计时前的预热调用次数（0 = 不预热；只有 cost 三臂给非零）
//
// 为什么要预热：本轮实测 JDK 8 的 cost-baseline 三样本 innerNs =
// [52.8ms, 14.7ms, 16.1ms]——被测循环 `work()` 在计时区内才触发 OSR/C2 编译，
// 解释执行与编译后的差一个量级，「单跑不可信」在基线臂上以另一种形式复现。
// 把编译挪到计时区之外，三臂测的才是同一个稳态。
//
// 为什么要「忙等」而不是「sleep」：JVMTI 把 ClassLoad 事件发在类**准备之前**，
// 探针的解算入口挂在方法回调上，所以补扫窗口里必须真的有方法入口在跑。
// sleep 期间没有方法入口，忙等的 `tick()` 才有。
//
// 被追踪的只有 work(int)long —— 描述符 (I)J，无递归、无重载；tick(int)int 故意
// 不被追踪，于是 cost 三臂能干净地问「命中探针的那一段循环」值多少钱：
// 忙等段三臂完全相同，被计量的 innerNs 段只差「有没有 agent / 探针有没有命中」。
public class TraceTarget {
    static long work(int n) {
        long x = n;
        for (int i = 0; i < 16; i++) {
            x = x * 31 + i;
        }
        return x;
    }

    // 不被追踪的填充方法：只负责制造方法入口事件。必须**每轮取值都不同**——
    // 上一版写成 `(n ^ 1) & mask`，在 0/1 之间振荡，于是 `busyCalls` 恒为 0 或 1，
    // 「忙等段真跑到了」这条公平性判据当场判红（本轮实测踩到的）。
    static int tick(int n) {
        return n * 31 + 7;
    }

    public static void main(String[] args) throws Exception {
        int calls = args.length > 0 ? Integer.parseInt(args[0]) : 12;
        long busyMs = args.length > 1 ? Long.parseLong(args[1]) : 0L;
        int warm = args.length > 2 ? Integer.parseInt(args[2]) : 0;
        long busyCalls = 0;
        if (busyMs > 0) {
            long until = System.currentTimeMillis() + busyMs;
            int s = 0;
            do {
                s = tick(s);
                busyCalls++;
            } while (System.currentTimeMillis() < until);
        }
        long acc = 0;
        for (int i = 0; i < warm; i++) {
            acc += work(i);
        }
        long innerStart = System.nanoTime();
        for (int i = 0; i < calls; i++) {
            acc += work(i);
        }
        long innerNs = System.nanoTime() - innerStart;
        System.out.println("SELFREPORT calls=" + calls + " busyMs=" + busyMs
                + " busyCalls=" + busyCalls + " warmCalls=" + warm
                + " innerNs=" + innerNs + " acc=" + acc);
    }
}
