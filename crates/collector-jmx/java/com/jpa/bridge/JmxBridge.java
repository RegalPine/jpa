package com.jpa.bridge;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.File;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.lang.management.ManagementFactory;
import java.lang.management.RuntimeMXBean;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.atomic.AtomicLong;
import javax.management.InstanceNotFoundException;
import javax.management.MBeanServerConnection;
import javax.management.ObjectInstance;
import javax.management.ObjectName;
import javax.management.openmbean.CompositeData;
import javax.management.openmbean.TabularData;
import javax.management.remote.JMXConnector;
import javax.management.remote.JMXConnectorFactory;
import javax.management.remote.JMXServiceURL;

/**
 * JMX Bridge（{@code JPA-03-002 §15.3} 的 Java 侧；P7 计划 §Stage 4 交付物）。
 *
 * <p>协议：stdin 收一行请求、stdout 回一行响应（{@code §15.5} 的版本化 JSON Lines）。
 * 除响应行之外 <b>不向 stdout 写任何东西</b>，诊断一律走 stderr——多一行装饰文本就会让
 * Rust 侧的帧解析整体错位，而且错位出现在第 N 次采集而不是第一次。
 *
 * <h2>职责边界（{@code §15.3} 十条，逐条落点）</h2>
 * <table border="1">
 *   <caption>十条职责的实现位置</caption>
 *   <tr><th>规范职责</th><th>本类位置</th></tr>
 *   <tr><td>1 JMX Connector 创建</td><td>{@link #openConnection()}</td></tr>
 *   <tr><td>2 JMX 连接管理</td><td>{@link #ensureConnected()}（断线后按请求重连一次）</td></tr>
 *   <tr><td>3 MBean 发现</td><td>{@link #listMBeans(Map)}</td></tr>
 *   <tr><td>4 属性读取</td><td>{@link #readAttributes(Map)}</td></tr>
 *   <tr><td>5 CompositeData 解析</td><td>{@link #toWire(Object)}</td></tr>
 *   <tr><td>6 TabularData 解析</td><td>{@link #toWire(Object)}</td></tr>
 *   <tr><td>7 Notification 接收</td><td><b>未交付</b>，见下方「不做的事」</td></tr>
 *   <tr><td>8 原始数据序列化</td><td>{@link Json}（自研，O4 零新增依赖）</td></tr>
 *   <tr><td>9 异常转换</td><td>{@link #attributeEntry(String, Exception)}（异常 → 三态线形）</td></tr>
 *   <tr><td>10 连接关闭</td><td>{@link #shutdown()} + {@code finally}</td></tr>
 * </table>
 *
 * <h2>不做的事（{@code §15.3} 的六条禁止 + 一处字面偏离）</h2>
 * <ul>
 *   <li>不做指标分析、不算平均、不做差分、不推断根因、不落库、不跨域关联、不做 Agent 规划。
 *       所有数值都是目标 JVM 的原样回答；派生量一律在 Rust 侧产出（否则
 *       {@code MetricPoint.quality} 会被读成 {@code OBSERVED}，而它其实是二级推断）。</li>
 *   <li><b>Notification 接收未交付</b>：{@code protocol.rs} 只有 request / response /
 *       heartbeat 三种帧，桥主动推通知会被 Rust 侧判成协议错误而不是收到事件。P7 的采集模型
 *       是 {@code §8.1} 的轮询面，通知订阅需要先在协议里加第四种帧。此为 {@code §15.3}
 *       第 7 条的字面偏离，登记在 P7 入口文档的偏差表（D-139）。</li>
 *   <li>远程 JMX 的认证与 TLS（{@code §10.2}/{@code §10.3}）不在本类：P7 只走本地连接器，
 *       {@code --url} 仅接受目标已自行开启 {@code -Dcom.sun.management.jmxremote} 的情形，
 *       凭据不走命令行（{@code §15.6} 第 3 条）。</li>
 * </ul>
 *
 * <h2>两臂（{@code §15.7}）</h2>
 * <p>本文件必须能被 JDK 8 与 JDK 21 同时编译并运行；{@code com.sun.tools.attach} 一律
 * <b>反射</b>调用，原因是 JDK 9+ 把它移进了 {@code jdk.attach} 模块、JDK 8 放在
 * {@code lib/tools.jar}，两臂的编译类路径不同而字节码只需一份。
 */
public final class JmxBridge {

    // ───────────────────────── 与 Rust 侧同源的字面量 ─────────────────────────

    /** 必须等于 {@code collector-core::protocol::PROTOCOL_VERSION}（用例交叉核对）。 */
    static final String PROTOCOL_VERSION = "1.0";

    /** 必须等于 workspace 版本（进 {@code CollectionMetadata.bridge_version}）。 */
    static final String BRIDGE_VERSION = "2.0.0";

    /** 以下六条必须与 {@code collector-jmx::bridge::operation} 逐字一致。 */
    static final String OP_PING = "ping";
    static final String OP_GET_INFO = "get_info";
    static final String OP_LIST_MBEANS = "list_mbeans";
    static final String OP_READ_ATTRIBUTES = "read_attributes";
    static final String OP_READ_THREAD_INFO = "read_thread_info";
    static final String OP_SHUTDOWN = "shutdown";

    /** 目标侧固定 ObjectName（{@code §3.1}）。 */
    private static final String RUNTIME = "java.lang:type=Runtime";
    private static final String THREADING = "java.lang:type=Threading";

    /**
     * 桥侧默认禁止读的属性（{@code §10.4} 最小权限 + {@code §10.5} 敏感数据脱敏）。
     *
     * <p>Rust 侧的默认采集集已经排除了它们（{@code mbeans.rs} 的
     * {@code AttrCandidate::sensitive}），这里仍然拦一遍：{@code plan_round} 之外还有
     * {@code jpa jvm describe} 一类的显式属性读取入口，只在采集计划层拦一道等于把
     * 「目标的 {@code -D} 口令能不能被读出来」交给调用方自觉。
     */
    private static final Set<String> REDACTED = new HashSet<String>(Arrays.asList(
            RUNTIME + "#InputArguments",
            RUNTIME + "#SystemProperties"));

    /** 本地连接器地址所在的 agent 属性键。 */
    private static final String LOCAL_CONNECTOR_KEY =
            "com.sun.management.jmxremote.localConnectorAddress";

    // ───────────────────────────── 运行态 ─────────────────────────────

    private final String pid;
    private final String url;
    private final int maxNames;
    private final int maxThreads;
    private final int maxOutputChars;
    private final long startedAtMs;

    private MBeanServerConnection server;
    private JMXConnector connector;
    /** 本次运行是否为了拿地址而在目标 JVM 里启动过本地管理代理（对目标的可见影响，必须上报）。 */
    private boolean agentStartedByBridge;
    /** 收到过 shutdown 帧（主循环靠它退出，不靠子串匹配响应文本）。 */
    private boolean stopping;

    private JmxBridge(String pid, String url, int maxNames, int maxThreads, int maxOutputChars) {
        this.pid = pid;
        this.url = url;
        this.maxNames = maxNames;
        this.maxThreads = maxThreads;
        this.maxOutputChars = maxOutputChars;
        this.startedAtMs = System.currentTimeMillis();
    }

    /**
     * 入口。
     *
     * <p>参数只接受 {@code --pid} / {@code --url} / 三个上限开关。出现疑似凭据的参数一律
     * 拒（{@code §15.6} 第 3 条），Rust 侧的 {@code BridgeSpec::validate} 也拦一遍——两道
     * 拦的是同一个错误，但桥可能被手工启动。
     */
    public static void main(String[] argv) {
        Options options;
        try {
            options = Options.parse(argv);
        } catch (IllegalArgumentException badArg) {
            System.err.println("JPA bridge: 启动参数非法 - " + badArg.getMessage());
            System.exit(2);
            return;
        }
        final JmxBridge bridge =
                new JmxBridge(options.pid, options.url, options.maxNames, options.maxThreads,
                        options.maxOutputChars);
        final AtomicLong lastActivity = new AtomicLong(System.currentTimeMillis());
        bridge.spawnWatchdog(options.idleTimeoutMs, options.maxRuntimeMs, lastActivity);
        // 目标连接是惰性的：启动就失败也要能应答，否则 Rust 侧只看到管道 EOF，
        // 报出来的是「桥死了」而不是「attach 被目标禁止」——后者才是可行动的结论。
        System.exit(bridge.run(lastActivity));
    }

    private int run(AtomicLong lastActivity) {
        Writer out = new BufferedWriter(
                new OutputStreamWriter(System.out, java.nio.charset.StandardCharsets.UTF_8));
        BufferedReader in = new BufferedReader(
                new InputStreamReader(System.in, java.nio.charset.StandardCharsets.UTF_8));
        boolean stop = false;
        try {
            String line;
            while (!stop && (line = in.readLine()) != null) {
                lastActivity.set(System.currentTimeMillis());
                if (line.trim().isEmpty()) {
                    continue;
                }
                String response = handle(line);
                out.write(response);
                out.write('\n');
                out.flush();
                lastActivity.set(System.currentTimeMillis());
                // 靠处理结果里的标志退出，而不是在响应文本里找 "shutdown" 子串：
                // 一个名为 shutdown 的自定义 MBean 属性会让桥在采集中途自尽。
                stop = stopping;
            }
        } catch (IOException pipeBroken) {
            // 读端关闭 = Rust 侧已放弃本桥，不是错误。
            System.err.println("JPA bridge: 管道结束 - " + pipeBroken.getMessage());
        } finally {
            closeQuietly();
        }
        return 0;
    }

    /**
     * 处理一行请求，返回一行响应（任何异常都在内部转成失败响应，不外抛）。
     *
     * <p>异常不外抛的理由：一个未捕获异常会终止桥进程，Rust 侧只能报「桥崩溃」，而
     * {@code §15.6} 第 8 条要求的资源回收此时靠 Drop 兜底——远不如回一条带错误码的响应
     * 精确。进程应当只在「继续跑会给出错误数据」时才退出。
     */
    String handle(String line) {
        long began = System.nanoTime();
        Map<String, Object> request;
        try {
            request = Json.parseObject(line);
        } catch (Json.JsonException malformed) {
            // 连 request_id 都拿不到：回空串 + 错误，让 Rust 侧的 request_id 校验把它
            // 判成失配（那是正确结论——我们确实不知道它属于谁）。
            return envelope("", false, null, "BAD_REQUEST", "请求行不是合法 JSON: "
                    + malformed.getMessage(), began, null, null);
        }
        String requestId = text(request, "request_id");
        String operation = text(request, "operation");
        Map<String, Object> payload = asObject(request.get("payload"));
        if (requestId == null || operation == null) {
            return envelope(requestId == null ? "" : requestId, false, null, "BAD_REQUEST",
                    "请求行缺 request_id 或 operation：不猜默认值", began, null, null);
        }
        try {
            if (OP_PING.equals(operation)) {
                Map<String, Object> pong = new LinkedHashMap<String, Object>();
                pong.put("alive", Boolean.TRUE);
                pong.put("bridge_version", BRIDGE_VERSION);
                return envelope(requestId, true, pong, null, null, began, null, operation);
            }
            if (OP_GET_INFO.equals(operation)) {
                return getInfo(requestId, began);
            }
            if (OP_LIST_MBEANS.equals(operation)) {
                return listMBeans(requestId, began, payload);
            }
            if (OP_READ_ATTRIBUTES.equals(operation)) {
                return readAttributes(requestId, began, payload);
            }
            if (OP_READ_THREAD_INFO.equals(operation)) {
                return readThreadInfo(requestId, began, payload);
            }
            if (OP_SHUTDOWN.equals(operation)) {
                return shutdown(requestId, began);
            }
            return envelope(requestId, false, null, "UNKNOWN_OPERATION",
                    "桥不支持该操作：" + operation, began, null, operation);
        } catch (InstanceNotFoundException missing) {
            return envelope(requestId, false, null, "NO_SUCH_MBEAN",
                    String.valueOf(missing.getMessage()), began, null, operation);
        } catch (IOException connectionLost) {
            // 连接断是运行期最常见的失败：码要含 CONNECTION，Rust 侧的
            // normalizer 才能把它归到 §13.1 的 ConnectionFailed 而不是 PARSE_FAILED。
            closeQuietly();
            return envelope(requestId, false, null, "CONNECTION_CLOSED",
                    String.valueOf(connectionLost.getMessage()), began, null, operation);
        } catch (Exception unexpected) {
            return envelope(requestId, false, null, "BRIDGE_INTERNAL",
                    unexpected.getClass().getName() + ": " + unexpected.getMessage(),
                    began, null, operation);
        }
    }

    // ───────────────────────── 职责 1/2：连接 ─────────────────────────

    /** 惰性建连；已连上则直接返回（{@code §15.3} 第 2 条「连接管理」）。 */
    private MBeanServerConnection ensureConnected() throws Exception {
        if (server == null) {
            openConnection();
        }
        return server;
    }

    /**
     * 建立到目标的连接。
     *
     * <p>顺序是「本地连接器优先，已开启的远程地址兜底」，且<b>绝不</b>退化成读桥自己的
     * {@code PlatformMBeanServer}：那样会得到一份「桥进程的堆使用量」并把它标成目标的观测
     * 事实，是这套协议里最坏的一种假数据。
     */
    private void openConnection() throws Exception {
        String address;
        if (url != null && !url.isEmpty()) {
            address = url;
        } else if (pid != null && !pid.isEmpty()) {
            address = localConnectorAddress(pid);
        } else {
            throw new IllegalStateException(
                    "桥既没有 --pid 也没有 --url：不猜目标，也不读桥自己的 MBeanServer");
        }
        JMXServiceURL serviceUrl = new JMXServiceURL(address);
        // 空 env：不启用凭据与 TLS（P7 未交付，见类注释）。
        JMXConnector opened = JMXConnectorFactory.connect(serviceUrl, null);
        this.connector = opened;
        this.server = opened.getMBeanServerConnection();
    }

    /**
     * 通过 attach 拿目标的本地连接器地址（全程反射，两臂同一份字节码）。
     *
     * <p>拿不到地址时先尝试启动目标的本地管理代理：JDK 9+ 用
     * {@code VirtualMachine.startLocalManagementAgent()}，JDK 8 用
     * {@code loadAgent($JAVA_HOME/lib/management-agent.jar)}。这一步在目标 JVM 里留下了
     * 一个可观测的副作用（多起一个本地 RMI 服务），因此通过 {@link #agentStartedByBridge}
     * 上报到 {@code get_info}，由 Rust 侧落进 {@code TargetImpact}——不做影响记录的
     * 「低风险操作」是话术，不是事实。
     */
    private String localConnectorAddress(String targetPid) throws Exception {
        Class<?> vmClass;
        try {
            vmClass = Class.forName("com.sun.tools.attach.VirtualMachine");
        } catch (ClassNotFoundException unavailable) {
            throw new IllegalStateException(
                    "当前 JVM 看不到 com.sun.tools.attach（JDK 8 需把 lib/tools.jar 拼进 "
                            + "classpath，JDK 9+ 需 jdk.attach 在模块根集里）: "
                            + unavailable.getMessage());
        }
        Method attach = vmClass.getMethod("attach", String.class);
        Method getAgentProperties = vmClass.getMethod("getAgentProperties");
        Method detach = vmClass.getMethod("detach");
        Object vm = attach.invoke(null, targetPid);
        try {
            String address = agentProperty(getAgentProperties, vm, LOCAL_CONNECTOR_KEY);
            if (address == null) {
                startLocalAgent(vmClass, vm);
                address = agentProperty(getAgentProperties, vm, LOCAL_CONNECTOR_KEY);
            }
            if (address == null) {
                throw new IllegalStateException(
                        "attach 成功但目标 JVM 仍未给出 " + LOCAL_CONNECTOR_KEY
                                + "；可能原因：目标设置了 DisableAttachMechanism 或安全策略禁止启动管理代理");
            }
            return address;
        } finally {
            // detach 只结束 attach 会话；已启动的本地连接器地址依然可用，JMX 连接独立存活。
            try {
                detach.invoke(vm);
            } catch (ReflectiveOperationException ignored) {
                System.err.println("JPA bridge: detach 失败（不影响已建立的 JMX 连接）");
            }
        }
    }

    @SuppressWarnings("unchecked")
    private static String agentProperty(Method getAgentProperties, Object vm, String key)
            throws Exception {
        Object properties = getAgentProperties.invoke(vm);
        Map<String, Object> map = (Map<String, Object>) properties;
        Object value = map.get(key);
        return value == null ? null : String.valueOf(value);
    }

    private void startLocalAgent(Class<?> vmClass, Object vm) throws Exception {
        try {
            Method start = vmClass.getMethod("startLocalManagementAgent");
            start.invoke(vm);
            agentStartedByBridge = true;
            return;
        } catch (NoSuchMethodException preModule) {
            // JDK 8 臂：没有该方法，改投递 management-agent.jar。
        }
        String javaHome = System.getProperty("java.home");
        File agentJar = new File(javaHome, "lib" + File.separator + "management-agent.jar");
        if (!agentJar.isFile()) {
            throw new IllegalStateException("JDK 8 臂需要 " + agentJar.getAbsolutePath()
                    + "，但该文件不存在（JRE 发行版可能未带）");
        }
        vmClass.getMethod("loadAgent", String.class).invoke(vm, agentJar.getAbsolutePath());
        agentStartedByBridge = true;
    }

    // ───────────────────────── 职责 3：MBean 发现 ─────────────────────────

    private String listMBeans(String requestId, long began, Map<String, Object> payload)
            throws Exception {
        MBeanServerConnection target = ensureConnected();
        String pattern = text(payload, "domain_pattern");
        ObjectName filter = pattern == null ? null : new ObjectName(pattern);
        Set<ObjectInstance> instances = target.queryMBeans(filter, null);
        List<Object> names = new ArrayList<Object>();
        boolean truncated = instances.size() > maxNames;
        for (ObjectInstance instance : instances) {
            if (names.size() >= maxNames) {
                break;
            }
            names.add(instance.getObjectName().toString());
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("object_names", names);
        result.put("total", Integer.valueOf(instances.size()));
        result.put("max_names", Integer.valueOf(maxNames));
        return envelope(requestId, true, result, null, null, began,
                truncated ? partial(names.size(), instances.size() - names.size(),
                        "对象数超过 max_names，已截断") : null,
                OP_LIST_MBEANS);
    }

    // ─────────────────── 职责 4/5/6/9：属性读取与编码 ───────────────────

    /**
     * 读一个对象的多个属性（{@code §15.5} 的消息示例形状）。
     *
     * <p>逐属性给三态结论，<b>不</b>整块失败：{@code §13.3} 要求部分成功，而
     * {@code getAttributes} 对单个属性失败时可能直接抛出（取决于 agent 实现），因此这里
     * 先批量读、抛了就退化成逐个读——退化路径慢一些但能把「哪三个能读」问出来。
     */
    private String readAttributes(String requestId, long began, Map<String, Object> payload)
            throws Exception {
        String objectName = text(payload, "object_name");
        if (objectName == null) {
            return envelope(requestId, false, null, "BAD_REQUEST",
                    "payload 缺 object_name：不猜目标对象", began, null, OP_READ_ATTRIBUTES);
        }
        List<Object> requested = asList(payload.get("attributes"));
        if (requested.isEmpty()) {
            return envelope(requestId, false, null, "BAD_REQUEST",
                    "attributes 为空：一次空读取只会产出一条看不出问题的记录",
                    began, null, OP_READ_ATTRIBUTES);
        }
        MBeanServerConnection target = ensureConnected();
        ObjectName name = new ObjectName(objectName);
        if (name.isPattern()) {
            return readPatternAttributes(requestId, began, name, objectName, target, requested);
        }
        Map<String, Object> blocked = new LinkedHashMap<String, Object>();
        int[] blockedCount = new int[1];
        String[] allowed = splitAllowed(objectName, requested, blocked, blockedCount);
        AttributeOutcome outcome = readAllowed(target, name, allowed);
        Map<String, Object> attributes = outcome.attributes;
        attributes.putAll(blocked);
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("object_name", objectName);
        result.put("attributes", attributes);
        int missing = outcome.missing + blockedCount[0];
        int collected = outcome.collected;
        Map<String, Object> partialResult =
                missing > 0 ? partial(collected, missing, "部分属性未取到值") : null;
        return envelope(requestId, true, result, null, null, began, partialResult,
                OP_READ_ATTRIBUTES);
    }

    /**
     * 通配名展开成实例后逐个读（{@code §3.1} 的 MemoryPool / GarbageCollector /
     * BufferPool 三族本来就是按实例声明的）。
     *
     * <p>不展开会怎样：{@code getAttributes} 对一个带通配的 ObjectName 直接抛
     * {@code InstanceNotFoundException}，于是「五族」实际只剩 Heap 的三条曲线，而
     * 线形上看不出是「没采到」还是「这台 JVM 没有池」。展开后每个实例一份属性表，
     * 实例身份由 {@code object_name} 承载（Rust 侧再投影成 {@code pool}/{@code gc}/
     * {@code buffer} 维度属性）。
     *
     * <p>{@code matched == 0} 不是错误：JDK 8 就没有 {@code java.nio:type=BufferPool}
     * 的实例（8u20 之前），那是一条环境事实，交空数组让 Rust 侧记为无实例而不是失败。
     */
    private String readPatternAttributes(String requestId, long began, ObjectName pattern,
            String patternText, MBeanServerConnection target, List<Object> requested)
            throws Exception {
        Set<ObjectName> found = target.queryNames(pattern, null);
        List<Object> instances = new ArrayList<Object>();
        int collected = 0;
        int missing = 0;
        for (ObjectName one : found) {
            if (instances.size() >= maxNames) {
                break;
            }
            String oneText = one.toString();
            Map<String, Object> blocked = new LinkedHashMap<String, Object>();
            int[] blockedCount = new int[1];
            String[] allowed = splitAllowed(oneText, requested, blocked, blockedCount);
            // 一个实例读失败不拖垮整族：它自己记一条 error，其余实例照常交回。
            Map<String, Object> attributes;
            try {
                AttributeOutcome outcome = readAllowed(target, one, allowed);
                attributes = outcome.attributes;
                collected += outcome.collected;
                missing += outcome.missing;
            } catch (Exception oneFailed) {
                attributes = new LinkedHashMap<String, Object>();
                for (String attribute : allowed) {
                    attributes.put(attribute, attributeEntry(attribute, oneFailed));
                }
                missing += allowed.length;
            }
            attributes.putAll(blocked);
            missing += blockedCount[0];
            Map<String, Object> entry = new LinkedHashMap<String, Object>();
            entry.put("object_name", oneText);
            entry.put("attributes", attributes);
            instances.add(entry);
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("object_name", patternText);
        result.put("instances", instances);
        result.put("matched", Integer.valueOf(found.size()));
        result.put("truncated", Boolean.valueOf(found.size() > instances.size()));
        Map<String, Object> partialResult = null;
        if (missing > 0 || found.size() > instances.size()) {
            partialResult = partial(collected, missing, "部分实例属性未取到值或被截断");
        }
        return envelope(requestId, true, result, null, null, began, partialResult,
                OP_READ_ATTRIBUTES);
    }

    /**
     * 先过敏感名单（{@code §10.4} 默认禁止 + {@code §10.5} 脱敏）。
     *
     * <p>被拦下的属性不进入请求，但必须出现在响应里并标上原因——静默少一个属性与
     * 「桥查不到」同形。返回允许读取的属性数组，拦截项写进 {@code blocked}。
     */
    private String[] splitAllowed(String objectName, List<Object> requested,
            Map<String, Object> blocked, int[] blockedCount) {
        List<Object> allowed = new ArrayList<Object>();
        for (Object item : requested) {
            String attribute = String.valueOf(item);
            if (isRedacted(objectName, attribute)) {
                blocked.put(attribute, absent("REDACTED_BY_BRIDGE_POLICY"));
                blockedCount[0]++;
                continue;
            }
            allowed.add(attribute);
        }
        String[] names = new String[allowed.size()];
        for (int index = 0; index < names.length; index++) {
            names[index] = String.valueOf(allowed.get(index));
        }
        return names;
    }

    /** 一组属性的读取结论（三态表 + 取到/缺失计数）。 */
    private static final class AttributeOutcome {
        final Map<String, Object> attributes = new LinkedHashMap<String, Object>();
        int collected;
        int missing;
    }

    /**
     * 读一组已放行的属性（{@code §13.3} 的部分成功形状）。
     *
     * <p>逐属性给三态结论，<b>不</b>整块失败：{@code getAttributes} 对单个属性失败时
     * 可能直接抛出（取决于 agent 实现），因此先批量读、抛了就退化成逐个读——退化路径
     * 慢一些但能把「哪几个能读」问出来。对象本身不存在时把异常原样上抛：那是
     * 「这个 MBean 不在」而不是「这个属性读不到」，混进属性表就丢了这层区别。
     */
    private AttributeOutcome readAllowed(MBeanServerConnection target, ObjectName name,
            String[] names) throws Exception {
        AttributeOutcome outcome = new AttributeOutcome();
        if (names.length == 0) {
            return outcome;
        }
        try {
            javax.management.AttributeList list = target.getAttributes(name, names);
            // AttributeList 只能按下标取（没有 get(String)），故先按名字成表：
            // 它返回的顺序不保证与请求顺序一致，按下标对齐会拿错值。
            Map<String, Object> returned = new LinkedHashMap<String, Object>();
            for (int index = 0; index < list.size(); index++) {
                // get(int) 声明返回 Object（AttributeList 内部持的是数组），必须显式下转；
                // 非 Attribute 元素直接略过——它们会在全表里被记成 NOT_RETURNED。
                Object element = list.get(index);
                if (!(element instanceof javax.management.Attribute)) {
                    continue;
                }
                javax.management.Attribute attribute = (javax.management.Attribute) element;
                returned.put(attribute.getName(), attribute.getValue());
            }
            for (String attribute : names) {
                if (!returned.containsKey(attribute)) {
                    // 批量接口没回这一项：可能是该 agent 对失败属性静默略过。
                    outcome.attributes.put(attribute, absent("NOT_RETURNED"));
                    outcome.missing++;
                    continue;
                }
                Object value = returned.get(attribute);
                outcome.attributes.put(attribute, valueEntry(value));
                if (value != null) {
                    outcome.collected++;
                } else {
                    outcome.missing++;
                }
            }
        } catch (Exception batchFailed) {
            if (batchFailed instanceof InstanceNotFoundException) {
                throw (InstanceNotFoundException) batchFailed;
            }
            // 批量接口整体抛异常：退化成逐个读。
            for (String attribute : names) {
                try {
                    outcome.attributes.put(attribute, valueEntry(target.getAttribute(name, attribute)));
                    outcome.collected++;
                } catch (Exception oneFailed) {
                    if (oneFailed instanceof InstanceNotFoundException) {
                        throw (InstanceNotFoundException) oneFailed;
                    }
                    outcome.attributes.put(attribute, attributeEntry(attribute, oneFailed));
                    outcome.missing++;
                }
            }
        }
        return outcome;
    }

    /**
     * 一个属性值 → 三态线形（{@code value} / {@code absent} / {@code error}）。
     *
     * <p>{@code null} 值不能写成 {@code {"state":"value","value":null}} 之外的形状：
     * 「属性存在且值为 null」与「属性不存在」是 {@code §13.1} 的两行，前者是事实、
     * 后者是缺口。
     */
    private static Map<String, Object> valueEntry(Object value) {
        Map<String, Object> entry = new LinkedHashMap<String, Object>();
        if (value == null) {
            entry.put("state", "absent");
            entry.put("reason", "VALUE_IS_NULL");
            return entry;
        }
        entry.put("state", "value");
        entry.put("value", toWire(value));
        return entry;
    }

    /** 桥侧异常 → 三态线形（{@code §15.3} 第 9 条「异常转换」）。 */
    private static Map<String, Object> attributeEntry(String attribute, Exception cause) {
        Map<String, Object> entry = new LinkedHashMap<String, Object>();
        String message = cause.getClass().getSimpleName() + ": " + cause.getMessage();
        if (cause instanceof javax.management.AttributeNotFoundException) {
            // ABSENT 而不是 0：拿不到与值为零是两件事（crate 纪律第 1 条）。
            entry.put("state", "absent");
            entry.put("reason", "ATTRIBUTE_NOT_FOUND");
            entry.put("detail", message);
            return entry;
        }
        if (cause instanceof InstanceNotFoundException) {
            entry.put("state", "absent");
            entry.put("reason", "MBEAN_NOT_FOUND");
            entry.put("detail", message);
            return entry;
        }
        entry.put("state", "error");
        entry.put("code", error_code(attribute, cause));
        entry.put("message", message);
        return entry;
    }

    /** 错误码：保留异常类型原文，不映射成更好听的说法。 */
    private static String error_code(String attribute, Exception cause) {
        String simple = cause.getClass().getSimpleName();
        if (simple.isEmpty()) {
            // 匿名异常类（某些 agent 会造）：用类全名末段兼底，不留空串。
            String full = cause.getClass().getName();
            int dot = full.lastIndexOf('.');
            simple = dot >= 0 ? full.substring(dot + 1) : full;
        }
        return simple.isEmpty() ? "UNKNOWN" : simple.toUpperCase();
    }

    /** {@code §15.3} 第 5/6 条：CompositeData / TabularData / 数组 → 可序列化结构。 */
    static Object toWire(Object value) {
        if (value == null) {
            return null;
        }
        if (value instanceof CompositeData) {
            CompositeData data = (CompositeData) value;
            Map<String, Object> map = new LinkedHashMap<String, Object>();
            for (String key : data.getCompositeType().keySet()) {
                map.put(key, toWire(data.get(key)));
            }
            return map;
        }
        if (value instanceof TabularData) {
            TabularData table = (TabularData) value;
            List<Object> rows = new ArrayList<Object>();
            for (Object row : table.values()) {
                rows.add(toWire(row));
            }
            return rows;
        }
        if (value instanceof ObjectName) {
            return value.toString();
        }
        if (value instanceof Object[]) {
            List<Object> items = new ArrayList<Object>();
            for (Object item : (Object[]) value) {
                items.add(toWire(item));
            }
            return items;
        }
        if (value instanceof long[]) {
            List<Object> items = new ArrayList<Object>();
            for (long item : (long[]) value) {
                items.add(Long.valueOf(item));
            }
            return items;
        }
        if (value instanceof int[]) {
            List<Object> items = new ArrayList<Object>();
            for (int item : (int[]) value) {
                items.add(Integer.valueOf(item));
            }
            return items;
        }
        if (value instanceof boolean[]) {
            List<Object> items = new ArrayList<Object>();
            for (boolean item : (boolean[]) value) {
                items.add(Boolean.valueOf(item));
            }
            return items;
        }
        if (value instanceof Number || value instanceof Boolean || value instanceof CharSequence) {
            return value;
        }
        if (value instanceof Enum) {
            return ((Enum<?>) value).name();
        }
        if (value instanceof java.util.Date) {
            return Long.valueOf(((java.util.Date) value).getTime());
        }
        // 其余类型（MemoryType/GarbageCollectorMXBean 之类）落字符串：可披露、可 grep，
        // 而 toWire 递归调用它不会丢类型信息——类型信息本来就只在这些叶子节点上。
        return String.valueOf(value);
    }

    // ─────────────────── 线程详情（§3.7 状态计数的唯一来源） ───────────────────

    /**
     * {@code read_thread_info}：属性 {@code AllThreadIds} + 操作 {@code getThreadInfo}。
     *
     * <p>实测事实（POC-13 JMX 臂，JDK 21 arm64 与 JDK 8 x86_64 两臂一致）：
     * {@code ThreadMXBean#getAllThreadIds()} 在 Java 层是方法，但<b>不出现在 JMX 暴露的
     * 操作表里</b>——{@code java.lang:type=Threading} 的操作表只有
     * {@code dumpAllThreads / getThreadInfo / findDeadlockedThreads /
     * findMonitorDeadlockedThreads / getThreadCpuTime / getThreadUserTime /
     * getThreadAllocatedBytes / resetPeakThreadCount}；线程 id 集合走的是<b>属性
     * {@code AllThreadIds}</b>。invoke 不存在的操作只会拿到 {@code ReflectionException}。
     *
     * <p>这条不在 {@code §15.3} 十条职责里——属性读取不含接口方法调用。计划要求的
     * 「线程状态计数」与「每线程 CPU」只能由它产出，故在此扩展并登记偏差（D-137）。
     *
     * <p>行形状是 {@code {"id":12,"state":"RUNNABLE",...}}：Rust 侧的
     * {@code metrics::thread_state_census} 按 {@code id / state} 取，两处的字面量由
     * {@code bridge.rs} 的用例与本类的 {@code --selftest}（{@code live_smoke --thread-detail}）
     * 两头核对，不靠注释互指。
     */
    private String readThreadInfo(String requestId, long began, Map<String, Object> payload)
            throws Exception {
        MBeanServerConnection target = ensureConnected();
        ObjectName threading = new ObjectName(THREADING);
        int requestedDepth = intValue(payload, "max_depth", 0);
        int depth = requestedDepth < 0 ? 0 : (requestedDepth > 16 ? 16 : requestedDepth);
        boolean wantCpu = booleanValue(payload, "thread_cpu_time", false);
        // {@code §3.7} 尾两句：线程 CPU 时间要先看「支持」与「启用」两个状态位，而桥
        // <b>不得</b>为了拿到值去调 {@code setThreadCpuTimeEnabled(true)}——那是在改目标
        // JVM 的运行状态，且开启本身的开销由目标承担，不属于只读采集器。
        Boolean supported = booleanAttr(target, threading, "ThreadCpuTimeSupported");
        Boolean enabled = booleanAttr(target, threading, "ThreadCpuTimeEnabled");
        boolean cpuUsable = wantCpu
                && Boolean.TRUE.equals(supported)
                && Boolean.TRUE.equals(enabled);
        Object rawIds = target.getAttribute(threading, "AllThreadIds");
        if (!(rawIds instanceof long[])) {
            // 形状不对就报错，不强转：把「拿不到线程集合」写成 0 个线程，
            // 与目标真的没有活线程同形，而后者是可下结论的事实。
            return envelope(requestId, false, null, "ATTRIBUTE_UNAVAILABLE",
                    "AllThreadIds 未返回 long[]（实际 " + className(rawIds) + "）：不猜线程集合",
                    began, null, OP_READ_THREAD_INFO);
        }
        long[] ids = (long[]) rawIds;
        // 本轮上限：命令行 `--max-threads` 是硬上限，payload 只能在它**之下**再收紧
        // （`§3.7` 的「最大线程数」与「每次请求返回数量」是两条限制），不能放宽。
        int requestedLimit = intValue(payload, "max_threads", maxThreads);
        int limit = requestedLimit <= 0 ? maxThreads : Math.min(requestedLimit, maxThreads);
        boolean truncated = ids.length > limit;
        long[] batch = ids;
        if (truncated) {
            batch = Arrays.copyOf(ids, limit);
        }
        List<Object> threads = new ArrayList<Object>();
        int nulls = 0;
        int cpuAbsent = 0;
        if (batch.length > 0) {
            Object rawInfos = target.invoke(
                    threading, "getThreadInfo",
                    new Object[]{batch, Integer.valueOf(depth)},
                    // JMX 的签名串是<b>类名</b>而不是 JVM 描述符：写 "I" 会得到
                    // 「Operation exists but not with this signature」（实测）。
                    // long[].class.getName() 恰好就是 "[J"，int 则必须是 "int"。
                    new String[]{"[J", "int"});
            if (!(rawInfos instanceof CompositeData[])) {
                return envelope(requestId, false, null, "ATTRIBUTE_UNAVAILABLE",
                        "getThreadInfo 未返回 CompositeData[]（实际 " + className(rawInfos)
                                + "）：不猜线程详情", began, null, OP_READ_THREAD_INFO);
            }
            for (CompositeData info : (CompositeData[]) rawInfos) {
                if (info == null) {
                    // 线程在两次调用之间退出：这是事实，不是错误，但也不能凭空造一条。
                    nulls++;
                    continue;
                }
                // 逐线程组一行而不是 {@code toWire(info)} 整份照抄：栈与监视器数组会让
                // 一个上千线程的目标产出一帧几十万字节的响应，直接顶穿 {@code maxOutputChars}
                // ——那时整帧被截，{@code §13.1} 只能读到 PARSE_FAILED，而完整的一份
                // 线程状态分布本来是可以交出来的。栈只留到 {@code max_depth}，完整的调用栈
                // 属于 WP-P7-009 的 thread dump 臂（那里交 {@code parser-thread-dump}）。
                Map<String, Object> row = new LinkedHashMap<String, Object>();
                Object id = info.get("threadId");
                row.put("id", id);
                row.put("name", info.get("threadName"));
                String state = threadStateName(info.get("threadState"));
                if (state != null) {
                    row.put("state", state);
                }
                if (info.containsKey("blockedCount")) {
                    row.put("blocked_count", info.get("blockedCount"));
                }
                if (info.containsKey("waitedCount")) {
                    row.put("waited_count", info.get("waitedCount"));
                }
                if (depth > 0) {
                    row.put("frames", framesOf(info.get("stackTrace"), depth));
                }
                if (cpuUsable && id instanceof Number) {
                    long tid = ((Number) id).longValue();
                    long cpu = longInvoke(target, threading, "getThreadCpuTime", tid);
                    long user = longInvoke(target, threading, "getThreadUserTime", tid);
                    // -1 是 JVM 的「该线程已不存在或取不到」约定，<b>不是</b> CPU 时间为 0：
                    // 写成 0 会把一个退出的热点线程读成一个不耗 CPU 的线程。
                    if (cpu >= 0) {
                        row.put("cpu_ns", Long.valueOf(cpu));
                    } else {
                        cpuAbsent++;
                    }
                    if (user >= 0) {
                        row.put("user_ns", Long.valueOf(user));
                    }
                }
                threads.add(row);
            }
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("object_name", THREADING);
        result.put("thread_count", Integer.valueOf(ids.length));
        result.put("returned", Integer.valueOf(threads.size()));
        result.put("exited_before_dump", Integer.valueOf(nulls));
        result.put("threads", threads);
        result.put("max_depth", Integer.valueOf(depth));
        // 三个能力位只在有答案时写键：缺键与 {@code null} 在 {@code §13.1} 里是两件事
        // （前者 = 这台 JVM 没暴露该属性，后者 = 暴露了但值为 null）。
        result.put("thread_cpu_time_requested", Boolean.valueOf(wantCpu));
        if (supported != null) {
            result.put("thread_cpu_time_supported", supported);
        }
        if (enabled != null) {
            result.put("thread_cpu_time_enabled", enabled);
        }
        StringBuilder reason = new StringBuilder();
        if (truncated) {
            reason.append("线程数超过 max_threads，已截断; ");
        }
        if (nulls > 0) {
            reason.append("部分线程在取详情前已退出; ");
        }
        if (wantCpu && !cpuUsable) {
            reason.append("线程 CPU 时间不可用（支持=").append(supported)
                    .append(" 启用=").append(enabled).append("）; ");
        }
        if (cpuAbsent > 0) {
            reason.append("部分线程的 CPU 时间返回 -1; ");
        }
        int missing = (truncated ? ids.length - batch.length : 0) + nulls + cpuAbsent;
        return envelope(requestId, true, result, null, null, began,
                missing > 0 ? partial(threads.size(), missing, reason.toString()) : null,
                OP_READ_THREAD_INFO);
    }

    /**
     * {@code ThreadInfo.threadState} → 枚举名。
     *
     * <p>JMX 把枚举映射成 {@code TabularData}（行里只有 {@code type / name} 两列），而不是
     * 一个字符串；不拆这一层，Rust 侧看到的就是一个数组而拿不到状态。这也是
     * {@code §15.3} 第 6 条「TabularData 解析」本应包含的形状转换。
     */
    private static String threadStateName(Object value) {
        if (value instanceof TabularData) {
            TabularData table = (TabularData) value;
            for (Object row : table.values()) {
                if (row instanceof CompositeData) {
                    Object name = ((CompositeData) row).get("name");
                    if (name != null) {
                        return String.valueOf(name);
                    }
                }
                break;
            }
            return null;
        }
        if (value instanceof Enum) {
            return ((Enum<?>) value).name();
        }
        return value == null ? null : String.valueOf(value);
    }

    /** 栈帧取前 {@code depth} 条，每帧压成 {@code 类.方法(文件:行)}（{@code §3.7} 的栈深度限制）。 */
    private static List<Object> framesOf(Object stackTrace, int depth) {
        List<Object> frames = new ArrayList<Object>();
        if (!(stackTrace instanceof Object[])) {
            return frames;
        }
        Object[] elements = (Object[]) stackTrace;
        for (int i = 0; i < elements.length && i < depth; i++) {
            if (!(elements[i] instanceof CompositeData)) {
                continue;
            }
            CompositeData frame = (CompositeData) elements[i];
            frames.add(String.valueOf(frame.get("className")) + "." + String.valueOf(frame.get("methodName"))
                    + "(" + String.valueOf(frame.get("fileName")) + ":" + String.valueOf(frame.get("lineNumber")) + ")");
        }
        return frames;
    }

    /** 取一个布尔属性；属性不存在或形状不对直接返 {@code null}（= 该 JVM 没回答这个问题）。 */
    private Boolean booleanAttr(MBeanServerConnection target, ObjectName name, String attribute) {
        try {
            Object value = target.getAttribute(name, attribute);
            return value instanceof Boolean ? (Boolean) value : null;
        } catch (Exception notThere) {
            return null;
        }
    }

    /** 无返回值的 {@code long} 型单参 invoke；异常或类型不对给 {@code -1}（= 拿不到，不是 0）。 */
    private long longInvoke(MBeanServerConnection target, ObjectName name, String operation, long argument) {
        try {
            Object value = target.invoke(name, operation,
                    new Object[]{Long.valueOf(argument)}, new String[]{"long"});
            return value instanceof Number ? ((Number) value).longValue() : -1L;
        } catch (Exception notThere) {
            return -1L;
        }
    }

    /** payload 里的布尔开关（缺失或类型不对取默认值，不猜反）。 */
    private static boolean booleanValue(Map<String, Object> map, String key, boolean fallback) {
        Object value = map == null ? null : map.get(key);
        return value instanceof Boolean ? ((Boolean) value).booleanValue() : fallback;
    }

    /** 空安全类名（错误消息要能区分「返回了 null」与「返回了别的类型」）。 */
    private static String className(Object value) {
        return value == null ? "null" : value.getClass().getName();
    }

    // ───────────────────────── 职责 1/10：握手与关闭 ─────────────────────────

    /**
     * {@code get_info}：桥自述 + 目标自述，两边分开命名（{@code §15.7} 尾句）。
     *
     * <p>{@code bridge_major} 与 {@code target_jvm_version} 必须是两个字段：合成一个
     * 就会出现「用 21 跑通了就宣称 8 兼容」这种结论——POC-13 两臂的存在意义正是把它们
     * 分开测。
     */
    private String getInfo(String requestId, long began) throws Exception {
        MBeanServerConnection target = ensureConnected();
        ObjectName runtime = new ObjectName(RUNTIME);
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("bridge_major", Integer.valueOf(specificationMajor()));
        result.put("bridge_version", BRIDGE_VERSION);
        result.put("bridge_java_version", System.getProperty("java.version", ""));
        result.put("protocol_version", PROTOCOL_VERSION);
        result.put("agent_started_by_bridge", Boolean.valueOf(agentStartedByBridge));
        result.put("target_jvm_version",
                String.valueOf(target.getAttribute(runtime, "VmVersion")));
        result.put("target_spec_version",
                String.valueOf(target.getAttribute(runtime, "SpecVersion")));
        RuntimeMXBean proxy = ManagementFactory.newPlatformMXBeanProxy(
                target, RUNTIME, RuntimeMXBean.class);
        // RuntimeMXBean#getName() 的形状是 "<pid>@<host>"（HotSpot 实现约定）。
        String jvmName = proxy.getName();
        int at = jvmName.indexOf('@');
        long targetPid = -1L;
        if (at > 0) {
            try {
                targetPid = Long.parseLong(jvmName.substring(0, at));
            } catch (NumberFormatException unparsable) {
                targetPid = -1L;
            }
        }
        result.put("target_pid", Long.valueOf(targetPid));
        result.put("target_name", jvmName);
        // 启动时刻是身份分量之一（JPA-ADR-003 D2）：PID 会被复用，启动时刻不会。
        result.put("target_started_at_ms", Long.valueOf(proxy.getStartTime()));
        result.put("target_uptime_ms", Long.valueOf(proxy.getUptime()));
        result.put("bridge_started_at_ms", Long.valueOf(startedAtMs));
        return envelope(requestId, true, result, null, null, began, null, OP_GET_INFO);
    }

    /** {@code §15.3} 第 10 条：关闭连接。落帧后由主循环退出。 */
    private String shutdown(String requestId, long began) {
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("closed", Boolean.TRUE);
        closeQuietly();
        stopping = true;
        return envelope(requestId, true, result, null, null, began, null, OP_SHUTDOWN);
    }

    private void closeQuietly() {
        server = null;
        JMXConnector open = connector;
        connector = null;
        if (open == null) {
            return;
        }
        try {
            open.close();
        } catch (IOException ignored) {
            System.err.println("JPA bridge: 关闭连接时报错（已按退出处理）");
        }
    }

    /**
     * {@code java.specification.version} → major。
     *
     * <p>JDK 8 报 {@code "1.8"}、JDK 9+ 报 {@code "11"}/{@code "21"}；两臂都要过，所以
     * {@code 1.x} 前缀必须剥掉。返回 0 表示读不出来——此时桥宁可报错，也不要让 Rust 侧
     * 拿到一个「看着像 JDK 0」的臂判定。
     */
    static int specificationMajor() {
        String raw = System.getProperty("java.specification.version", "");
        String trimmed = raw.trim();
        if (trimmed.startsWith("1.")) {
            trimmed = trimmed.substring(2);
        }
        int dot = trimmed.indexOf('.');
        if (dot > 0) {
            trimmed = trimmed.substring(0, dot);
        }
        try {
            return Integer.parseInt(trimmed);
        } catch (NumberFormatException unparsable) {
            return 0;
        }
    }

    // ───────────────────────────── 响应封装 ─────────────────────────────

    /**
     * 组响应行（{@code §15.5} 八项 ∪ {@code §5.5} 九项）。
     *
     * <p>{@code success=false} 时绝不带 {@code partial}：Rust 侧把这对组合判成
     * {@code CONTRADICTORY_PARTIAL} 并整条拒绝，所以约束必须写在唯一的出口函数里，
     * 而不是靠每个调用点记得。
     */
    private String envelope(
            String requestId,
            boolean success,
            Map<String, Object> result,
            String errorCode,
            String errorMessage,
            long beganNanos,
            Map<String, Object> partialResult,
            String operation) {
        Map<String, Object> response = new LinkedHashMap<String, Object>();
        response.put("request_id", requestId == null ? "" : requestId);
        if (operation != null) {
            response.put("operation", operation);
        }
        response.put("success", Boolean.valueOf(success));
        if (success) {
            response.put("result", result == null ? new LinkedHashMap<String, Object>() : result);
            // 只在成功时带 partial（见方法注释）。
            if (partialResult != null) {
                response.put("partial", partialResult);
            }
        } else {
            // 失败必须同时给码与消息：只有一样会让失败在报告里变成不可行动的一句话。
            response.put("error_code", errorCode == null ? "UNSPECIFIED" : errorCode);
            response.put("error_message",
                    errorMessage == null ? "桥未给出消息" : errorMessage);
        }
        Map<String, Object> duration = new LinkedHashMap<String, Object>();
        duration.put("value", Long.valueOf(System.nanoTime() - beganNanos));
        duration.put("unit", "NANOSECOND");
        response.put("duration", duration);
        response.put("protocol_version", PROTOCOL_VERSION);
        if (pid != null && !pid.isEmpty()) {
            try {
                response.put("target_pid", Long.valueOf(Long.parseLong(pid)));
            } catch (NumberFormatException unparsable) {
                // 不写 target_identity：写了错的 PID 比不写更糟（PID 复用会串会话）。
            }
        }
        String line = Json.stringify(response);
        if (line.length() > maxOutputChars) {
            // 宁可拒绝整条响应，也不截断 JSON——截断产物不是合法 JSON，Rust 侧只能报
            // 帧错误，真实原因（太大）永远看不见。
            Map<String, Object> shrink = new LinkedHashMap<String, Object>();
            shrink.put("object_name", result == null ? "" : result.get("object_name"));
            return envelope(requestId, false, null, "OUTPUT_TOO_LARGE",
                    "响应 " + line.length() + " 字符超过上限 " + maxOutputChars,
                    beganNanos, null, operation);
        }
        return line;
    }

    private static Map<String, Object> partial(int collected, int missing, String reason) {
        Map<String, Object> map = new LinkedHashMap<String, Object>();
        map.put("collected", Integer.valueOf(collected));
        map.put("missing", Integer.valueOf(missing));
        map.put("reason", reason);
        return map;
    }

    /** {@code §13.1} 的 ABSENT 三态项（与 {@link #valueEntry} 同形，避免两处拼字段）。 */
    private static Map<String, Object> absent(String reason) {
        Map<String, Object> entry = new LinkedHashMap<String, Object>();
        entry.put("state", "absent");
        entry.put("reason", reason);
        return entry;
    }

    // ───────────────────────────── 参数与工具 ─────────────────────────────

    private static String text(Map<String, Object> map, String key) {
        Object value = map == null ? null : map.get(key);
        if (value == null || value instanceof Json.JsonNull) {
            return null;
        }
        String text = String.valueOf(value).trim();
        return text.isEmpty() ? null : text;
    }

    private static int intValue(Map<String, Object> map, String key, int fallback) {
        Object value = map == null ? null : map.get(key);
        if (value instanceof Number) {
            return ((Number) value).intValue();
        }
        return fallback;
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> asObject(Object value) {
        return value instanceof Map ? (Map<String, Object>) value
                : new LinkedHashMap<String, Object>();
    }

    @SuppressWarnings("unchecked")
    private static List<Object> asList(Object value) {
        return value instanceof List ? (List<Object>) value : new ArrayList<Object>();
    }

    /** 敏感属性拦截：默认禁止读取，返回 ABSENT 而不是抛异常（{@code §10.4}/{@code §10.5}）。 */
    private static boolean isRedacted(String objectName, String attribute) {
        return REDACTED.contains(objectName + "#" + attribute);
    }

    /**
     * 自终止看门狗（{@code §15.6} 第 7 条「限制运行时长」）。
     *
     * <p>Rust 侧也会按空闲超时杀进程，但那是外部信号；本进程先一步自己退出可以确保
     * 「被监督」不是唯一的一道防线——一个不响应 SIGTERM 的子进程在监督逻辑里就是泄漏。
     */
    private void spawnWatchdog(final long idleMs, final long maxRuntimeMs,
            final AtomicLong lastActivity) {
        Thread watchdog = new Thread(new Runnable() {
            @Override
            public void run() {
                long deadline = startedAtMs + maxRuntimeMs;
                while (true) {
                    try {
                        Thread.sleep(1000L);
                    } catch (InterruptedException interrupted) {
                        return;
                    }
                    long now = System.currentTimeMillis();
                    if (now > deadline) {
                        System.err.println("JPA bridge: 达到最长运行时长，自终止");
                        closeQuietly();
                        System.exit(3);
                    }
                    if (now - lastActivity.get() > idleMs) {
                        System.err.println("JPA bridge: 空闲超时，自终止");
                        closeQuietly();
                        System.exit(0);
                    }
                }
            }
        }, "jpa-bridge-watchdog");
        watchdog.setDaemon(true);
        watchdog.start();
    }

    /** 启动参数（不含任何凭据；{@code §15.6} 第 3 条）。 */
    static final class Options {
        String pid;
        String url;
        int maxNames = 2000;
        int maxThreads = 1000;
        int maxOutputChars = 4 * 1024 * 1024;
        long idleTimeoutMs = 60_000L;
        long maxRuntimeMs = 30L * 60L * 1000L;

        static Options parse(String[] argv) {
            Options options = new Options();
            for (int index = 0; index < argv.length; index++) {
                String arg = argv[index];
                if (arg == null) {
                    continue;
                }
                if (arg.startsWith("--password") || arg.startsWith("-Djmx.password")) {
                    // 显式拒，而不是「忽略掉」：忽略会让调用方以为凭据生效了。
                    throw new IllegalArgumentException(
                            "桥不接受命令行凭据（JPA-03-002 §15.6 第 3 条）");
                }
                if (arg.startsWith("--pid=")) {
                    options.pid = value(arg);
                } else if (arg.startsWith("--url=")) {
                    options.url = value(arg);
                } else if (arg.startsWith("--max-names=")) {
                    options.maxNames = positive(arg, options.maxNames);
                } else if (arg.startsWith("--max-threads=")) {
                    options.maxThreads = positive(arg, options.maxThreads);
                } else if (arg.startsWith("--max-output-chars=")) {
                    options.maxOutputChars = positive(arg, options.maxOutputChars);
                } else if (arg.startsWith("--idle-ms=")) {
                    options.idleTimeoutMs = positiveLong(arg, options.idleTimeoutMs);
                } else if (arg.startsWith("--max-runtime-ms=")) {
                    options.maxRuntimeMs = positiveLong(arg, options.maxRuntimeMs);
                } else if (arg.startsWith("--")) {
                    throw new IllegalArgumentException("未知参数: " + arg);
                }
            }
            if (options.url == null && options.pid == null) {
                throw new IllegalArgumentException("必须给 --pid=<目标> 或 --url=<已开启的连接器地址>");
            }
            if (options.maxOutputChars <= 0 || options.maxNames <= 0 || options.maxThreads <= 0) {
                throw new IllegalArgumentException("三个上限必须为正：0 表示「一字节都不给」而不是「不限制」");
            }
            return options;
        }

        private static String value(String arg) {
            String value = arg.substring(arg.indexOf('=') + 1).trim();
            if (value.isEmpty()) {
                throw new IllegalArgumentException("参数值为空: " + arg);
            }
            return value;
        }

        private static int positive(String arg, int fallback) {
            try {
                int parsed = Integer.parseInt(value(arg));
                return parsed > 0 ? parsed : fallback;
            } catch (NumberFormatException unparsable) {
                throw new IllegalArgumentException("参数必须是整数: " + arg);
            }
        }

        private static long positiveLong(String arg, long fallback) {
            try {
                long parsed = Long.parseLong(value(arg));
                return parsed > 0L ? parsed : fallback;
            } catch (NumberFormatException unparsable) {
                throw new IllegalArgumentException("参数必须是整数: " + arg);
            }
        }
    }
}
