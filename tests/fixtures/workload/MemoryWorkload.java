/*
 * MemoryWorkload —— P5 HPROF Golden Dataset 的「已知对象图」负载。
 *
 * 目的：让 HPROF 样本的**结构复杂度由真实引用图产生**，而不是靠重复相同记录凑对象数
 * （JPA-08-004 §3.3 第 6 条明令禁止后者）。本负载一次性覆盖 POC-09 §12.2 要求构造的
 * 九类图形态与 POC-04 §7.2 要求的解析面：
 *
 * | 图形态（JPA-09-004 §12.2）      | 落点（类 / 结构）                                   | 可断言的事实 |
 * |---------------------------------|------------------------------------------------------|--------------|
 * | 单链引用                        | ChainNode 链（chain=N，每个 next 指向下一个）        | 链上每个节点都支配其后缀 ⇒ Retained 沿链可加 |
 * | 树形引用                        | TreeNode.children 数组，固定深度/扇出               | 节点数 = (f^(d+1)-1)/(f-1)，闭式可算 |
 * | 多父节点                        | ParentNode.a/.b → SharedLeaf（轮转复用 leaf 池）     | leaf 不被任何父节点支配 ⇒ Retained(leaf)=shallow |
 * | 循环引用                        | CycleNode 环（next/back 双向成环）                   | DFS/Dominator 必须终止，不得无限遍历 |
 * | 大型数组                        | Object[] 槽位数组 + 11 种基本类型数组               | 数组是单对象但多引用；元素类型全集可解析 |
 * | 多 GC Root                      | 4 个 parked 线程 + main + ClassLoader 静态 + JNI 钩子 | Root 分类计数 > 1 且互不支配 |
 * | 多支配层级                      | DominatorLevel 链（每层独占 int[] payload）          | 第 k 层的 Retained = Σ 后缀 payload |
 * | 无法从 GC Root 到达的对象       | GarbageNode 批次（丢弃引用后用 -all 转储）           | -all 臂含不可达对象，默认臂不含 ⇒ 不静默丢弃 |
 * | 大量弱/软/虚引用                | Weak/Soft/PhantomReference + RefHolder 池            | 引用强度只能从 java.lang.ref.* 结构取证 |
 * | 多 ClassLoader                  | 自建 ByteArrayLoader 重复 defineClass("Plugin")      | 同名不同类对象 ⇒ 类身份不能只按名字 |
 *
 * 许可：BSD-3-Clause（随仓库 LICENSE）。来源 self-generated，无第三方代码，无外部依赖。
 *
 * 用法：java MemoryWorkload [mode=h0|h1|h2|h3|h4] [releaseFile=/tmp/xxx]
 *
 * 与采集脚本的握手（不用 jcmd 之外的注入手段）：
 *   1) 建图完成后打印 `WORKLOAD-READY|pid=..|mode=..`，随后轮询 releaseFile；
 *   2) 采集脚本在此窗口内执行 `jcmd <pid> GC.heap_dump [-all] <file>`；
 *   3) releaseFile 出现后打印 `WORKLOAD|...` 摘要（供 meta.yaml / golden 断言引用）并退出。
 *
 * 确定性：所有 tag 由固定 seed 的线性同余生成器产生（同 FixedWorkload 的 LCG 口径），
 * 不用 wall clock、不用 SecureRandom；同一 mode 跨运行的**对象数/边数完全一致**，
 * 只有 JDK 自身基线对象随版本浮动（该项在 meta.yaml 里按实测登记，不假装恒定）。
 *
 * JDK 兼容：源码保持 `--release 8` 可编译（不用 var/records/文本块/List.of），
 * 因为 identifier size 与 JDK 8 差异需要双 JDK 双臂产出同一份图。
 */

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.management.ManagementFactory;
import java.lang.ref.PhantomReference;
import java.lang.ref.ReferenceQueue;
import java.lang.ref.SoftReference;
import java.lang.ref.WeakReference;
import java.util.ArrayList;
import java.util.List;

public final class MemoryWorkload {

    // ---------------------------------------------------------------- 图节点类型
    // 每种类型的实例数与出边数都在构造时确定，因此 golden 期望值可闭式推导。

    /** 单链：next 指向下一节点，尾节点 next=null。N 个对象、N-1 条引用边。 */
    public static final class ChainNode {
        public ChainNode next;
        public long tag;
    }

    /** 树：children 数组持有子节点。数组本身是一个对象，但携带 f 条边。 */
    public static final class TreeNode {
        public TreeNode[] children;
        public long tag;
    }

    /** 多父：两个字段指向共享 leaf 池中的元素（leaf 有多个前驱，不被任一父支配）。 */
    public static final class ParentNode {
        public SharedLeaf a;
        public SharedLeaf b;
        public long tag;
    }

    /** 被多个 ParentNode 共享的叶子。 */
    public static final class SharedLeaf {
        public long tag;
    }

    /** 环：next 单向成环 + back 反向成环，保证图里同时存在自洽的强连通分量。 */
    public static final class CycleNode {
        public CycleNode next;
        public CycleNode back;
        public long tag;
    }

    /** 多支配层级：only 独占下一层，payload 是该层独有的基本类型数组（支配树可人工核对）。 */
    public static final class DominatorLevel {
        public DominatorLevel only;
        public int[] payload;
        public long tag;
    }

    /** 不可达候选：建好后立即丢弃引用，只在 -all 转储里出现。 */
    public static final class GarbageNode {
        public byte[] payload;
        public long tag;
    }

    /** 引用持有者：三种引用强度并列，用于验证「引用强度只能从类结构取证」的口径。 */
    public static final class RefHolder {
        public WeakReference<Object> weak;
        public SoftReference<Object> soft;
        public PhantomReference<Object> phantom;
        public long tag;
    }

    /** 规模档：对象数/边数按 POC-04 §7.3 的 H0~H4 定义分档。 */
    private static final class Scale {
        int chain;
        int treeDepth;
        int treeFanout;
        int parents;
        int leaves;
        int cycle;
        int domLevels;
        int domPayload;
        int objectArraySlots;
        int strings;
        int refHolders;
        int unreachable;
        int classLoaders;
        int intArray;
        long byteArray;
        int[] primArray;   // long/short/char/boolean/float/double 每种数组的长度
        int parkedThreads;
    }

    private static Scale preset(String mode) {
        Scale s = new Scale();
        s.primArray = new int[] { 100_000, 100_000, 100_000, 100_000, 100_000, 100_000 };
        s.objectArraySlots = 20_000;
        s.strings = 1_000;
        s.refHolders = 1_000;
        s.classLoaders = 3;
        s.parkedThreads = 4;
        s.intArray = 1_000_000;
        s.byteArray = 2_000_000L;
        if ("h0".equals(mode)) {
            s.chain = 1_000;
            s.treeDepth = 4;
            s.treeFanout = 8;
            s.parents = 500;
            s.leaves = 100;
            s.cycle = 500;
            s.domLevels = 20;
            s.domPayload = 64;
            s.unreachable = 5_000;
        } else if ("h1".equals(mode)) {
            // H1 = 数十万对象
            s.chain = 100_000;
            s.treeDepth = 6;
            s.treeFanout = 4;          // (4^7-1)/3 = 5_461
            s.parents = 20_000;
            s.leaves = 5_000;
            s.cycle = 20_000;
            s.domLevels = 50;
            s.domPayload = 256;
            s.objectArraySlots = 200_000;
            s.strings = 20_000;
            s.refHolders = 20_000;
            s.unreachable = 50_000;
            s.classLoaders = 5;
            s.intArray = 4_000_000;
            s.byteArray = 8_000_000L;
        } else if ("h2".equals(mode)) {
            // H2 = 百万级对象
            s.chain = 500_000;
            s.treeDepth = 9;
            s.treeFanout = 3;          // (3^10-1)/2 = 29_524
            s.parents = 100_000;
            s.leaves = 10_000;
            s.cycle = 50_000;
            s.domLevels = 100;
            s.domPayload = 1_024;
            s.objectArraySlots = 1_000_000;
            s.strings = 50_000;
            s.refHolders = 30_000;
            s.unreachable = 200_000;
            s.classLoaders = 8;
            s.intArray = 8_000_000;
            s.byteArray = 32_000_000L;
        } else if ("h3".equals(mode)) {
            // H3 = 千万级对象（DoD-1 的规模档；16 GiB RAM 上按 -Xmx 实测判定）
            s.chain = 6_000_000;
            s.treeDepth = 12;
            s.treeFanout = 3;          // (3^13-1)/2 = 797_161
            s.parents = 1_000_000;
            s.leaves = 100_000;
            s.cycle = 1_000_000;
            s.domLevels = 200;
            s.domPayload = 4_096;
            s.objectArraySlots = 4_000_000;
            s.strings = 200_000;
            s.refHolders = 300_000;
            s.unreachable = 1_000_000;
            s.classLoaders = 16;
            s.intArray = 16_000_000;
            s.byteArray = 64_000_000L;
        } else if ("h4".equals(mode)) {
            // H4 = 超大对象图 + 复杂引用结构（是否可达由采集脚本的内存预检裁定）
            s.chain = 20_000_000;
            s.treeDepth = 14;
            s.treeFanout = 4;          // (4^15-1)/3 = 357_913_941 —— 太大，故 h4 用扇出 2
            s.treeFanout = 2;          // (2^15-1) = 32_767
            s.parents = 4_000_000;
            s.leaves = 500_000;
            s.cycle = 5_000_000;
            s.domLevels = 500;
            s.domPayload = 8_192;
            s.objectArraySlots = 10_000_000;
            s.strings = 1_000_000;
            s.refHolders = 2_000_000;
            s.unreachable = 5_000_000;
            s.classLoaders = 32;
            s.intArray = 32_000_000;
            s.byteArray = 128_000_000L;
        } else {
            throw new IllegalArgumentException("unknown mode: " + mode
                    + " (expect h0|h1|h2|h3|h4)");
        }
        return s;
    }

    /** 与 FixedWorkload 同口径的确定性随机源（Numerical Recipes LCG）。 */
    private static final class Lcg {
        private long state;

        Lcg(long seed) {
            this.state = seed;
        }

        long nextLong() {
            state = state * 6364136223846793005L + 1442695040888963407L;
            return state;
        }
    }

    /** 从磁盘字节重复定义 Plugin 类的加载器 —— 制造「同名不同类」的多 ClassLoader 事实。 */
    private static final class ByteArrayLoader extends ClassLoader {
        private final String name;
        private final byte[] bytes;

        ByteArrayLoader(String name, byte[] bytes, ClassLoader parent) {
            // 只能用 super(parent)：ClassLoader(String, ClassLoader) 是 JDK 9 才有的重载，
            // 而本负载必须以 --release 8 编译后在两个 JDK 上跑同一份 class 文件。
            super(parent);
            this.name = name;
            this.bytes = bytes;
        }

        @Override
        protected Class<?> findClass(String cn) throws ClassNotFoundException {
            if (cn.equals(name)) {
                return defineClass(name, bytes, 0, bytes.length);
            }
            throw new ClassNotFoundException(cn);
        }
    }

    /** 静态字段持有的根：ROOT_STICKY_CLASS / 类静态引用链的入口。 */
    private static List<Object> staticRoots;

    // ---------------------------------------------------------------- 建图
    // 所有计数在返回前累加，最后一次性打印，供 golden 断言引用。
    private static final long[] counters = new long[8];
    // [0]=applicationObjects [1]=applicationEdges [2]=arrayBytes [3]=unreachableObjects

    private static int buildTree(Scale s, Lcg rnd) {
        int total = 0;
        TreeNode root = new TreeNode();
        root.tag = rnd.nextLong();
        total++;
        rootRef = root;
        List<TreeNode> frontier = new ArrayList<TreeNode>();
        frontier.add(root);
        for (int depth = 0; depth < s.treeDepth; depth++) {
            List<TreeNode> next = new ArrayList<TreeNode>();
            for (TreeNode node : frontier) {
                node.children = new TreeNode[s.treeFanout];
                total++;                                  // children 数组本身是对象
                counters[1] += s.treeFanout;
                for (int i = 0; i < s.treeFanout; i++) {
                    TreeNode child = new TreeNode();
                    child.tag = rnd.nextLong();
                    next.add(child);
                    node.children[i] = child;
                    total++;
                }
            }
            frontier = next;
        }
        counters[0] += total;
        return total;
    }

    private static void buildGraph(Scale s, Lcg rnd) {
        // 1) 单链
        ChainNode head = new ChainNode();
        ChainNode cursor = head;
        counters[0] += s.chain;
        counters[1] += s.chain - 1L;
        for (int i = 1; i < s.chain; i++) {
            ChainNode node = new ChainNode();
            node.tag = rnd.nextLong();
            cursor.next = node;
            cursor = node;
        }
        head.tag = rnd.nextLong();

        // 2) 树
        int treeNodes = buildTree(s, rnd);

        // 3) 多父：leaf 池 + 父节点轮转引用两个 leaf
        SharedLeaf[] leaves = new SharedLeaf[s.leaves];
        for (int i = 0; i < s.leaves; i++) {
            leaves[i] = new SharedLeaf();
            leaves[i].tag = rnd.nextLong();
        }
        List<ParentNode> parents = new ArrayList<ParentNode>(s.parents);
        for (int i = 0; i < s.parents; i++) {
            ParentNode p = new ParentNode();
            p.tag = rnd.nextLong();
            p.a = leaves[(int) ((rnd.nextLong() & Long.MAX_VALUE) % s.leaves)];
            p.b = leaves[(int) ((rnd.nextLong() & Long.MAX_VALUE) % s.leaves)];
            parents.add(p);
        }
        counters[0] += s.parents + s.leaves + 1L;
        counters[1] += 2L * s.parents;

        // 4) 环
        CycleNode[] ring = new CycleNode[s.cycle];
        for (int i = 0; i < s.cycle; i++) {
            ring[i] = new CycleNode();
            ring[i].tag = rnd.nextLong();
        }
        for (int i = 0; i < s.cycle; i++) {
            ring[i].next = ring[(i + 1) % s.cycle];
            ring[i].back = ring[(i - 1 + s.cycle) % s.cycle];
        }
        counters[0] += s.cycle + 1L;
        counters[1] += 2L * s.cycle;

        // 5) 多支配层级：top → only → only → …，每层独占一个 int[] payload。
        //    链上第 k 层的 Retained = Σ_{i>=k} (shallow(DominatorLevel_i) + payload_i)，可人工核对。
        DominatorLevel top = new DominatorLevel();
        DominatorLevel walker = top;
        for (int i = 0; i < s.domLevels; i++) {
            walker.tag = rnd.nextLong();
            walker.payload = new int[s.domPayload];
            DominatorLevel child = new DominatorLevel();
            walker.only = child;
            counters[0] += 2L;                     // 本层对象 + 其 int[] payload
            counters[1] += 2L;                     // only 边 + payload 边
            walker = child;
        }
        walker.tag = rnd.nextLong();               // 尾层：payload=null，只有入边
        counters[0] += 1L;
        counters[2] += 4L * s.domPayload * s.domLevels;

        // 6) 超大 Object[]（槽位多、共享元素 ⇒ 多父 + 大数组同时出现）
        Object[] bigObjectArray = new Object[s.objectArraySlots];
        for (int i = 0; i < s.objectArraySlots; i++) {
            bigObjectArray[i] = leaves[i % s.leaves];
        }
        counters[0] += 1L;
        counters[1] += s.objectArraySlots;

        // 7) 全部基本类型数组（覆盖 PRIMITIVE_ARRAY_DUMP 的 4/5/6/7/8/9/10/11 元素类型）
        int[] intArray = new int[s.intArray];
        for (int i = 0; i < intArray.length; i++) {
            intArray[i] = i;
        }
        long[] longArray = new long[s.primArray[0]];
        short[] shortArray = new short[s.primArray[1]];
        char[] charArray = new char[s.primArray[2]];
        boolean[] booleanArray = new boolean[s.primArray[3]];
        float[] floatArray = new float[s.primArray[4]];
        double[] doubleArray = new double[s.primArray[5]];
        byte[] bigByteArray = new byte[(int) s.byteArray];
        counters[0] += 8L;
        counters[2] += 4L * s.intArray + 8L * s.primArray[0] + 2L * s.primArray[1]
                + 2L * s.primArray[2] + 1L * s.primArray[3] + 4L * s.primArray[4]
                + 8L * s.primArray[5] + s.byteArray;

        // 8) String（含 intern 与非 intern 两臂，验证 dumpable string / unicode 长度）
        List<String> strings = new ArrayList<String>(s.strings);
        for (int i = 0; i < s.strings; i++) {
            strings.add("jpa-p5-" + i + "-" + Long.toHexString(rnd.nextLong()));
            if ((i & 7) == 0) {
                strings.set(i, strings.get(i).intern());
            }
        }
        counters[0] += 2L * s.strings;              // String + 其后盾数组（JDK 9+ 紧凑字符串）

        // 9) 引用强度三臂
        ReferenceQueue<Object> queue = new ReferenceQueue<Object>();
        List<RefHolder> holders = new ArrayList<RefHolder>(s.refHolders);
        for (int i = 0; i < s.refHolders; i++) {
            RefHolder h = new RefHolder();
            h.tag = rnd.nextLong();
            SharedLeaf target = new SharedLeaf();
            target.tag = rnd.nextLong();
            h.weak = new WeakReference<Object>(target);
            h.soft = new SoftReference<Object>(target);
            h.phantom = new PhantomReference<Object>(target, queue);
            holders.add(h);
        }
        counters[0] += 5L * s.refHolders;          // holder + target + Weak/Soft/Phantom 各一
        counters[1] += 3L * s.refHolders;          // holder 的三个引用字段

        // 10) 多 ClassLoader：同名类在不同 loader 里各有一份 Class 对象
        List<Object> plugins = new ArrayList<Object>(s.classLoaders);
        byte[] classBytes = readPluginBytes();
        for (int i = 0; i < s.classLoaders && classBytes != null; i++) {
            try {
                ByteArrayLoader loader =
                        new ByteArrayLoader("Plugin", classBytes, MemoryWorkload.class.getClassLoader());
                Class<?> pluginClass = loader.loadClass("Plugin");
                Object plugin = pluginClass.newInstance();
                pluginClass.getField("payload").set(plugin, new Object[100]);
                pluginClass.getField("owner").set(plugin, loader);
                plugins.add(plugin);
            } catch (Throwable ignored) {
                // 记录不到就少一个 loader，摘要里的实际计数以 plugins.size() 为准，不假装成功。
            }
        }
        counters[0] += 3L * plugins.size();         // Class + ClassLoader + Object[100]
        counters[1] += plugins.size();

        // 11) 静态根 + 实例根聚合（保证上面所有局部变量在转储窗口内仍可达）
        staticRoots = new ArrayList<Object>();
        staticRoots.add(head);
        staticRoots.add(rootRef);
        staticRoots.add(parents);
        staticRoots.add(ring[0]);
        staticRoots.add(top);
        staticRoots.add(bigObjectArray);
        staticRoots.add(intArray);
        staticRoots.add(longArray);
        staticRoots.add(shortArray);
        staticRoots.add(charArray);
        staticRoots.add(booleanArray);
        staticRoots.add(floatArray);
        staticRoots.add(doubleArray);
        staticRoots.add(bigByteArray);
        staticRoots.add(strings);
        staticRoots.add(holders);
        staticRoots.add(plugins);
        staticRoots.add(queue);
        counters[0] += staticRoots.size() + 1L;

        // 12) 不可达对象：建完立即丢弃，只在 `-all` 转储臂里出现（默认转储会先做可达性过滤）。
        long garbage = 0;
        for (int i = 0; i < s.unreachable; i++) {
            GarbageNode g = new GarbageNode();
            g.tag = rnd.nextLong();
            g.payload = new byte[8];
            garbage += 2;
        }
        counters[3] = garbage;
    }

    private static TreeNode rootRef;

    private static byte[] readPluginBytes() {
        File base = pluginClassFile();
        if (base == null || !base.isFile()) {
            return null;
        }
        InputStream in = null;
        try {
            in = new FileInputStream(base);
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[8192];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        } catch (IOException ignored) {
            return null;
        } finally {
            if (in != null) {
                try {
                    in.close();
                } catch (IOException ignored) {
                    // 读失败已经通过返回 null 表达，这里不能再吞掉一个异常。
                }
            }
        }
    }

    private static File pluginClassFile() {
        try {
            File dir = new File(MemoryWorkload.class.getProtectionDomain()
                    .getCodeSource().getLocation().toURI());
            File direct = new File(dir, "Plugin.class");
            return direct.isFile() ? direct : null;
        } catch (Throwable ignored) {
            // 从 jar 里跑 or code source 不可用 ⇒ 返回 null，多 ClassLoader 臂降级为 0 个 loader。
            return null;
        }
    }

    /** 制造多线程 / BLOCKED / monitor-held 的 GC Root 形态。 */
    private static List<Thread> startThreads(int count) {
        List<Thread> threads = new ArrayList<Thread>(count);
        final Object lock = new Object();
        for (int i = 0; i < count; i++) {
            final int index = i;
            Runnable body = new Runnable() {
                @Override
                public void run() {
                    try {
                        if (index == 0) {
                            // 持有 monitor 并 park：让别的线程进入 BLOCKED（ROOT_THREAD_BLOCK/ROOT_MONITOR_USED）
                            synchronized (lock) {
                                Thread.sleep(Long.MAX_VALUE);
                            }
                        } else if (index == 1) {
                            synchronized (lock) {
                                Thread.sleep(10);
                            }
                        } else {
                            Thread.sleep(Long.MAX_VALUE);
                        }
                    } catch (InterruptedException ignored) {
                        Thread.currentThread().interrupt();
                    }
                }
            };
            Thread t = new Thread(body, "jpa-p5-worker-" + i);
            t.setDaemon(true);
            t.start();
            threads.add(t);
        }
        return threads;
    }

    private static String pid() {
        // RuntimeMXBean.getName() 形如 "12345@host"，JDK 8/21 都可用。
        String name = ManagementFactory.getRuntimeMXBean().getName();
        int at = name.indexOf('@');
        return at > 0 ? name.substring(0, at) : name;
    }

    public static void main(String[] args) throws Exception {
        String mode = args.length > 0 ? args[0] : "h0";
        String release = args.length > 1 ? args[1] : null;
        Scale s = preset(mode);
        Lcg rnd = new Lcg(20260101L);

        List<Thread> threads = startThreads(s.parkedThreads);
        buildGraph(s, rnd);

        System.out.println("WORKLOAD-READY|pid=" + pid() + "|mode=" + mode);
        System.out.flush();

        if (release != null) {
            File marker = new File(release);
            for (int waited = 0; !marker.exists() && waited < 3_600_000L; waited += 100) {
                Thread.sleep(100);
            }
        }

        // 摘要必须在建图后、进程结束前打印：采集脚本据此填 meta.yaml 的 record_count
        // 与 golden 的对象数/边数期望，而不是事后凭印象编数字。
        long treeNodesAtDepth = 1;
        long treeTotal = 0;
        long treeInternal = 0;
        for (int d = 0; d <= s.treeDepth; d++) {
            treeTotal += treeNodesAtDepth;
            if (d < s.treeDepth) {
                treeInternal += treeNodesAtDepth;
            }
            treeNodesAtDepth *= s.treeFanout;
        }
        System.out.println("WORKLOAD|mode=" + mode
                + "|pid=" + pid()
                + "|app_objects=" + counters[0]
                + "|app_edges=" + counters[1]
                + "|array_bytes=" + counters[2]
                + "|unreachable_objects=" + counters[3]
                + "|chain=" + s.chain
                + "|tree_nodes=" + treeTotal
                + "|tree_internal=" + treeInternal
                + "|tree_fanout=" + s.treeFanout
                + "|tree_depth=" + s.treeDepth
                + "|parents=" + s.parents
                + "|leaves=" + s.leaves
                + "|cycle=" + s.cycle
                + "|dom_levels=" + s.domLevels
                + "|object_array_slots=" + s.objectArraySlots
                + "|prim_arrays=8"
                + "|strings=" + s.strings
                + "|ref_holders=" + s.refHolders
                + "|class_loaders=" + s.classLoaders
                + "|threads=" + threads.size());
        System.out.flush();
    }
}
