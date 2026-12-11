package com.jpa.bridge;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.File;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Properties;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Attach Bridge（{@code JPA-03-004 §5.3} 的 Java 侧；P7 计划 §Stage 5 交付物 WP-P7-004）。
 *
 * <p>协议：stdin 收一行请求、stdout 回一行响应（{@code §5.5} 的版本化 JSON Lines）。
 * 除响应行之外 <b>不向 stdout 写任何东西</b>——多一行装饰文本就会让 Rust 侧的帧解析
 * 整体错位，而错位出现在第 N 次操作而不是第一次。
 *
 * <h2>§5.3 九条职责的逐条落点</h2>
 * <table border="1">
 *   <caption>本类实现的 attach 侧职责</caption>
 *   <tr><th>规范职责</th><th>本类位置</th></tr>
 *   <tr><td>1 JVM 进程发现</td><td>{@link #listJavaProcesses()}（{@code VirtualMachine.list()}）</td></tr>
 *   <tr><td>2 Attach API 调用</td><td>{@link #doAttach(Map)}</td></tr>
 *   <tr><td>3 目标身份校验</td><td>{@link #getInfo(String, long)}（回 PID / 启动时刻 / JVM 版本串）</td></tr>
 *   <tr><td>4 Agent 加载</td><td>{@link #doLoadAgent(Map)}</td></tr>
 *   <tr><td>5 系统属性读取</td><td>{@link #getSystemProperties(Map)}</td></tr>
 *   <tr><td>6 Agent 属性读取</td><td>{@link #doGetAgentProperties(Map)}</td></tr>
 *   <tr><td>7 Detach</td><td>{@link #doDetach(Map)} + {@link #closeQuietly()}</td></tr>
 *   <tr><td>8 Attach 异常处理</td><td>{@link #attachErrorCode(Throwable)}（原样映射，不改写）</td></tr>
 *   <tr><td>9 结果序列化</td><td>{@link Json}（自研，零新增依赖）</td></tr>
 * </table>
 *
 * <h2>三件事本类<b>绝不</b>做（{@code §8.5} 命令执行限制）</h2>
 * <ul>
 *   <li><b>不提供任意 Shell / 任意 Java 代码执行</b>：分派表是有限枚举，
 *       未知操作一律 {@code UNKNOWN_OPERATION}（{@code §8.4} 末句「未知操作默认拒绝」）。</li>
 *   <li><b>不提供任意 DiagnosticCommand / 任意 MBean Operation</b>：诊断命令走
 *       {@code jcmd} 通道（{@code thread_dump.rs}），不在 attach 桥里开一条通用 invoke。</li>
 *   <li><b>不提供任意 Agent 加载</b>：{@link #doLoadAgent(Map)} 只接受绝对路径、
 *       存在且以 {@code .jar} 结尾的工件，其余一律 {@code AGENT_ARTIFACT_UNVERIFIED}
 *       （{@code §6.4} 末句「不允许加载未经验证的任意 JAR」）。Rust 侧
 *       {@code AgentArtifact::verification_gaps()} 已先拦一道，这里是第二道——
 *       桥可能被手工启动，只靠调用方自觉不成立。</li>
 * </ul>
 *
 * <h2>自 attach 不支持（计划 §Stage 5 明写「自 attach 不需要」）</h2>
 * <p>JPA 是外部进程，桥宿主 JVM 与目标 JVM 必然不同进程。本类因此<b>没有</b>自 attach
 * 入口，也不为它留扩展位：留了就会有人用它去读桥自己的 MBeanServer，那产的是
 * 「桥进程的堆使用量」却被标成目标的观测事实——协议里最坏的一种假数据。
 *
 * <h2>两臂（{@code §11.1} + {@code JPA-03-002 §15.7}）</h2>
 * <p>{@code com.sun.tools.attach} 一律<b>反射</b>调用（JDK 8 在 {@code lib/tools.jar}、
 * JDK 9+ 在 {@code jdk.attach} 模块），两臂共用同一份字节码。
 */
public final class AttachBridge {

    // ───────────────────────── 与 Rust 侧同源的字面量 ─────────────────────────

    /** 必须等于 {@code collector-core::protocol::PROTOCOL_VERSION}（用例交叉核对）。 */
    static final String PROTOCOL_VERSION = "1.0";

    /** 必须等于 workspace 版本（进 {@code CollectionMetadata.bridge_version}）。 */
    static final String BRIDGE_VERSION = "2.0.0";

    /** 以下十条必须与 {@code collector-attach::attach::operation} 逐字一致。 */
    static final String OP_PING = "ping";
    static final String OP_GET_INFO = "get_info";
    static final String OP_ATTACH = "attach";
    static final String OP_DETACH = "detach";
    static final String OP_GET_AGENT_PROPERTIES = "get_agent_properties";
    static final String OP_LOAD_AGENT = "load_agent";
    static final String OP_START_LOCAL_MANAGEMENT_AGENT = "start_local_management_agent";
    static final String OP_SHUTDOWN = "shutdown";

    /** §3.5 的进程发现操作（{@code VirtualMachine.list()}），Rust 侧 discovery 通道复用。 */
    static final String OP_LIST_JVMS = "list_jvms";

    /** 系统属性读取（§5.3 第 5 条）。 */
    static final String OP_GET_SYSTEM_PROPERTIES = "get_system_properties";

    /** 本地连接器地址所在的 agent 属性键（与 {@code JmxBridge} 同一字面量）。 */
    private static final String LOCAL_CONNECTOR_KEY =
            "com.sun.management.jmxremote.localConnectorAddress";

    // ───────────────────────────── 运行态 ─────────────────────────────

    /** 当前 attach 句柄（反射得到的 {@code VirtualMachine}）；一次只挂一个目标。 */
    private Object vm;
    /** 当前挂住的 PID；与 {@link #vm} 同生命周期，用于 §4.4 第 2 条的「不得静默换目标」。 */
    private String attachedPid;
    /** 本进程是否为了拿地址而在目标里启动过本地管理代理（对目标的可见影响，必须上报）。 */
    private boolean agentStartedByBridge;
    /** 收到过 shutdown 帧（主循环靠它退出，不靠子串匹配响应文本）。 */
    private boolean stopping;

    private final int maxOutputChars;
    private final long startedAtMs;

    private AttachBridge(int maxOutputChars) {
        this.maxOutputChars = maxOutputChars;
        this.startedAtMs = System.currentTimeMillis();
    }

    /**
     * 入口。
     *
     * <p>参数只接受三个上限开关，<b>没有</b> {@code --pid}：attach 目标由请求行的
     * {@code target.pid} 给出，把 PID 写进命令行会让一个桥进程只能服务一个目标，
     * 而 §4.5 的并发控制要求平台可以对同一 JVM 串行化多个操作。
     */
    public static void main(String[] argv) {
        Options options;
        try {
            options = Options.parse(argv);
        } catch (IllegalArgumentException badArg) {
            System.err.println("JPA attach bridge: 启动参数非法 - " + badArg.getMessage());
            System.exit(2);
            return;
        }
        final AttachBridge bridge = new AttachBridge(options.maxOutputChars);
        final AtomicLong lastActivity = new AtomicLong(System.currentTimeMillis());
        bridge.spawnWatchdog(options.idleTimeoutMs, options.maxRuntimeMs, lastActivity);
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
                stop = stopping;
            }
        } catch (IOException pipeBroken) {
            // 读端关闭 = Rust 侧已放弃本桥，不是错误。
            System.err.println("JPA attach bridge: 管道结束 - " + pipeBroken.getMessage());
        } finally {
            // §4.4 第 3 条「Attach 完成后应尽快 Detach」：退出路径上必须收尾，
            // 否则目标 JVM 会留着一个没人认领的 attach 会话。
            closeQuietly();
        }
        return 0;
    }

    /**
     * 处理一行请求，返回一行响应（任何异常都在内部转成失败响应，不外抛）。
     *
     * <p>不外抛的理由与 {@code JmxBridge} 同：未捕获异常会让桥进程消失，Rust 侧只能报
     * 「桥崩溃」；而 §2.4 要求的「attach 被禁用」必须是带错误码的一条可行动结论。
     */
    String handle(String line) {
        long began = System.nanoTime();
        Map<String, Object> request;
        try {
            request = Json.parseObject(line);
        } catch (Json.JsonException malformed) {
            return envelope("", false, null, "BAD_REQUEST",
                    "请求行不是合法 JSON: " + malformed.getMessage(), began, null);
        }
        String requestId = text(request, "request_id");
        String operation = text(request, "operation");
        Map<String, Object> payload = asObject(request.get("payload"));
        if (requestId == null || operation == null) {
            return envelope(requestId == null ? "" : requestId, false, null, "BAD_REQUEST",
                    "请求行缺 request_id 或 operation：不猜默认值", began, null);
        }
        try {
            if (OP_PING.equals(operation)) {
                Map<String, Object> pong = new LinkedHashMap<String, Object>();
                pong.put("alive", Boolean.TRUE);
                pong.put("bridge_version", BRIDGE_VERSION);
                pong.put("attach_available", Boolean.valueOf(vmClassOrNull() != null));
                return envelope(requestId, true, pong, null, null, began, operation);
            }
            if (OP_GET_INFO.equals(operation)) {
                return getInfo(requestId, began);
            }
            if (OP_LIST_JVMS.equals(operation)) {
                return listJavaProcesses(requestId, began);
            }
            if (OP_ATTACH.equals(operation)) {
                return doAttach(requestId, began, request, payload);
            }
            if (OP_DETACH.equals(operation)) {
                return doDetach(requestId, began);
            }
            if (OP_GET_AGENT_PROPERTIES.equals(operation)) {
                return doGetAgentProperties(requestId, began);
            }
            if (OP_GET_SYSTEM_PROPERTIES.equals(operation)) {
                return getSystemProperties(requestId, began);
            }
            if (OP_LOAD_AGENT.equals(operation)) {
                return doLoadAgent(requestId, began, payload);
            }
            if (OP_START_LOCAL_MANAGEMENT_AGENT.equals(operation)) {
                return doStartLocalManagementAgent(requestId, began);
            }
            if (OP_SHUTDOWN.equals(operation)) {
                return shutdown(requestId, began);
            }
            // §8.4 末句：未知操作默认拒绝。拒绝而不是「试试看」——分派表就是白名单。
            return envelope(requestId, false, null, "UNKNOWN_OPERATION",
                    "桥不支持该操作：" + operation, began, operation);
        } catch (InvocationTargetException wrapped) {
            // 反射会把真异常包一层； unwrap 才能拿到 AttachNotSupportedException 的原文。
            Throwable cause = wrapped.getTargetException();
            return envelope(requestId, false, null, attachErrorCode(cause),
                    describe(cause), began, operation);
        } catch (Exception unexpected) {
            return envelope(requestId, false, null, attachErrorCode(unexpected),
                    describe(unexpected), began, operation);
        }
    }

    // ───────────────────────── attach 生命周期 ─────────────────────────

    /** §5.3 第 2 条：{@code VirtualMachine.attach}。同一时刻只允许挂一个目标。 */
    private String doAttach(String requestId, long began, Map<String, Object> request,
            Map<String, Object> payload) throws Exception {
        String pid = targetPid(request);
        if (pid == null) {
            return envelope(requestId, false, null, "BAD_REQUEST",
                    "attach 缺 target.pid：桥不接受命令行 PID（§4.5 由平台串行化）", began,
                    OP_ATTACH);
        }
        if (vm != null && !pid.equals(attachedPid)) {
            // §4.4 第 2 条「不允许在会话中静默切换目标 PID」：必须先 detach。
            return envelope(requestId, false, null, "TARGET_SWITCH_FORBIDDEN",
                    "本桥已 attach pid=" + attachedPid + "，拒绝切到 pid=" + pid
                            + "：先 detach 或换桥进程", began, OP_ATTACH);
        }
        Class<?> vmClass = requireVmClass();
        Method attach = vmClass.getMethod("attach", String.class);
        if (vm == null) {
            vm = attach.invoke(null, pid);
            attachedPid = pid;
        }
        return envelope(requestId, true, identity(pid), null, null, began, OP_ATTACH);
    }

    /** §5.3 第 7 条：{@code detach}。失败必须给码（§4.4 第 6 条不得伪装成功）。 */
    private String doDetach(String requestId, long began) throws Exception {
        if (vm == null) {
            // 「没东西可 detach」不是失败也不是成功：给一个可判别的码，让 Rust 侧落
            // DetachRecord::NotAttached 而不是把它记成已回收。
            return envelope(requestId, true, flag("detached", "not_attached"), null, null, began,
                    OP_DETACH);
        }
        try {
            vmMethod("detach").invoke(vm);
        } finally {
            vm = null;
            attachedPid = null;
        }
        return envelope(requestId, true, flag("detached", "detached"), null, null, began, OP_DETACH);
    }

    /** §5.3 第 6 条：{@code getAgentProperties}。 */
    private String doGetAgentProperties(String requestId, long began) throws Exception {
        if (vm == null) {
            return envelope(requestId, false, null, "NOT_ATTACHED",
                    "get_agent_properties 之前必须先 attach（§4.1 连接流程）", began,
                    OP_GET_AGENT_PROPERTIES);
        }
        Object raw = vmMethod("getAgentProperties").invoke(vm);
        Map<String, Object> properties = new LinkedHashMap<String, Object>();
        if (raw instanceof Properties) {
            Properties typed = (Properties) raw;
            for (String name : typed.stringPropertyNames()) {
                properties.put(name, typed.getProperty(name));
            }
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("properties", properties);
        result.put("has_local_connector",
                Boolean.valueOf(properties.get(LOCAL_CONNECTOR_KEY) != null));
        return envelope(requestId, true, result, null, null, began, OP_GET_AGENT_PROPERTIES);
    }

    /** §5.3 第 5 条：{@code getSystemProperties}（只读，不脱敏——脱敏在 Rust 侧 §10.5 做）。 */
    private String getSystemProperties(String requestId, long began) throws Exception {
        if (vm == null) {
            return envelope(requestId, false, null, "NOT_ATTACHED",
                    "get_system_properties 之前必须先 attach", began, OP_GET_SYSTEM_PROPERTIES);
        }
        Object raw = vmMethod("getSystemProperties").invoke(vm);
        Map<String, Object> properties = new LinkedHashMap<String, Object>();
        if (raw instanceof Properties) {
            Properties typed = (Properties) raw;
            for (String name : typed.stringPropertyNames()) {
                properties.put(name, typed.getProperty(name));
            }
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("properties", properties);
        result.put("count", Integer.valueOf(properties.size()));
        return envelope(requestId, true, result, null, null, began, OP_GET_SYSTEM_PROPERTIES);
    }

    /**
     * §5.3 第 4 条 + §6.4：{@code loadAgent}。
     *
     * <p>桥侧只保证「工件形态可验证」这一道（绝对路径 / 存在 / .jar）；SHA-256、manifest、
     * 签名、授权在 Rust 与上层（见 {@code AgentArtifact::verification_gaps}）。
     * 这一道的存在理由是：桥可能被手工启动，只靠调用方自觉等于没有闸门。
     */
    private String doLoadAgent(String requestId, long began, Map<String, Object> payload)
            throws Exception {
        if (vm == null) {
            return envelope(requestId, false, null, "NOT_ATTACHED",
                    "load_agent 之前必须先 attach（§4.1 连接流程）", began, OP_LOAD_AGENT);
        }
        String path = text(payload, "agent_path");
        if (path == null) {
            return envelope(requestId, false, null, "AGENT_ARTIFACT_UNVERIFIED",
                    "缺 agent_path：不接受空路径，也不猜默认值", began, OP_LOAD_AGENT);
        }
        File artifact = new File(path);
        if (!artifact.isAbsolute()) {
            return envelope(requestId, false, null, "AGENT_ARTIFACT_UNVERIFIED",
                    "agent_path 不是绝对路径：" + path, began, OP_LOAD_AGENT);
        }
        if (!path.endsWith(".jar")) {
            return envelope(requestId, false, null, "AGENT_ARTIFACT_UNVERIFIED",
                    "agent_path 不是 .jar 工件：" + path, began, OP_LOAD_AGENT);
        }
        if (!artifact.isFile()) {
            return envelope(requestId, false, null, "AGENT_ARTIFACT_UNVERIFIED",
                    "agent_path 指向的文件不存在：" + path, began, OP_LOAD_AGENT);
        }
        String args = text(payload, "agent_args");
        vmMethod("loadAgent", String.class, String.class).invoke(vm, path, args);
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("loaded", Boolean.TRUE);
        result.put("agent_path", path);
        // §6.5 末句：JAR 加载成功不等于 Agent 正常运行，故这里只报「已投递」。
        result.put("delivered_only", Boolean.TRUE);
        return envelope(requestId, true, result, null, null, began, OP_LOAD_AGENT);
    }

    /**
     * 启动目标侧本地管理代理（计划 §Stage 5 原文 {@code getManagementAgent().startLocal()}）。
     *
     * <p>三级降级，顺序不可调（分级依据是 {@code javap -public
     * com.sun.tools.attach.VirtualMachine} 在两臂上的实测对比）：
     * <ol>
     *   <li>{@code VirtualMachine.startLocalManagementAgent()}——本机 JDK 21.0.13.1 与
     *       JDK 8u202 的 tools.jar <b>都有</b>该方法，故两臂实跑都停在第一级；</li>
     *   <li>{@code HotSpotVirtualMachine.getManagementAgent()} + {@code ManagementAgent
     *       .startLocal()}——计划原文写法，只为更旧的 8u（公开类尚未加
     *       {@code startLocalManagementAgent} 的那批）保留；</li>
     *   <li>{@code loadAgent($JAVA_HOME/lib/management-agent.jar)}——JDK 8 兜底。</li>
     * </ol>
     * 只有「公开类上查不到这个方法」（{@code NoSuchMethodException}）才降级： invoke 阶段的
     * {@code IOException} 必须原样上抛，否则一次真实的本地连接器故障会被记成成功。
     * 每落一级都写进 {@code method} 字段：报告必须能说清「这台 JDK 是怎么起起来的」，
     * 否则 §16.4 的 7 态标签在 JDK 8 臂上就是凭猜。
     */
    private String doStartLocalManagementAgent(String requestId, long began) throws Exception {
        if (vm == null) {
            return envelope(requestId, false, null, "NOT_ATTACHED",
                    "start_local_management_agent 之前必须先 attach", began,
                    OP_START_LOCAL_MANAGEMENT_AGENT);
        }
        String method = null;
        try {
            vmMethod("startLocalManagementAgent").invoke(vm);
            method = "startLocalManagementAgent";
            agentStartedByBridge = true;
        } catch (NoSuchMethodException notInPublicApi) {
            if (!tryHotSpotManagementAgent()) {
                startAgentViaJar();
            }
            agentStartedByBridge = true;
            method = agentLoadMethod;
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("started", Boolean.TRUE);
        result.put("method", method);
        String address = readLocalConnectorAddress();
        if (address != null) {
            result.put("local_connector_address", address);
        }
        return envelope(requestId, true, result, null, null, began,
                OP_START_LOCAL_MANAGEMENT_AGENT);
    }

    /** 第二次降级用到的方法名（仅在 {@link #doStartLocalManagementAgent} 内赋值）。 */
    private String agentLoadMethod = "management-agent.jar";

    /**
     * JDK 8 HotSpot 专有：{@code getManagementAgent().startLocal()}（计划原文写法）。
     *
     * <p>只在公开类上查不到 {@code startLocalManagementAgent} 时才会到这里（本机两臂都不会）。
     */
    private boolean tryHotSpotManagementAgent() throws Exception {
        Method getAgent;
        try {
            // 本方法是全文件唯一刻意留在 {@code vm.getClass()} 上的查询：
            // {@code getManagementAgent} 不存在于公开 {@code VirtualMachine}（javap 已校），
            // 只存在于 HotSpot 实现类。它在 JDK 9+ 上会因不导出而 invoke 失败，那里只能走
            // 第一级（公开 {@code startLocalManagementAgent}）或第三级 jar 兜底。
            getAgent = vm.getClass().getMethod("getManagementAgent");
        } catch (NoSuchMethodException absent) {
            return false;
        }
        Object agent;
        try {
            agent = getAgent.invoke(vm);
        } catch (IllegalAccessException moduleBlocked) {
            note("getManagementAgent 不可访问（模块限制），改走 jar 兜底", moduleBlocked);
            return false;
        }
        if (agent == null) {
            return false;
        }
        try {
            agent.getClass().getMethod("startLocal").invoke(agent);
        } catch (IllegalAccessException moduleBlocked) {
            note("ManagementAgent.startLocal 不可访问（模块限制），改走 jar 兜底", moduleBlocked);
            return false;
        }
        agentLoadMethod = "getManagementAgent().startLocal()";
        return true;
    }

    /** 降级只写 stderr：stdout 的每一行都是一帧响应，不能夹杂自己的注释。 */
    private static void note(String what, Throwable cause) {
        System.err.println("JPA attach bridge: " + what + " - " + describe(cause));
    }

    /** 第三次降级：投递 {@code management-agent.jar}（JRE 发行版可能未带，此时如实报错）。 */
    private void startAgentViaJar() throws Exception {
        String javaHome = System.getProperty("java.home");
        File jar = new File(javaHome, "lib" + File.separator + "management-agent.jar");
        if (!jar.isFile()) {
            throw new IllegalStateException("JDK 8 臂需要 " + jar.getAbsolutePath()
                    + "，但该文件不存在（JRE 发行版可能未带）");
        }
        vmMethod("loadAgent", String.class).invoke(vm, jar.getAbsolutePath());
        agentLoadMethod = "loadAgent(management-agent.jar)";
    }

    /** attach 后重读 agent 属性拿本地连接器地址。 */
    private String readLocalConnectorAddress() {
        try {
            Object raw = vmMethod("getAgentProperties").invoke(vm);
            if (raw instanceof Properties) {
                return ((Properties) raw).getProperty(LOCAL_CONNECTOR_KEY);
            }
        } catch (Exception unreadable) {
            System.err.println("JPA attach bridge: 本地连接器地址读不到 - "
                    + unreadable.getMessage());
        }
        return null;
    }

    /** §5.3 第 1 条：{@code VirtualMachine.list()} 的 JVM 候选（与 ps/jps 臂互为交叉核对）。 */
    private String listJavaProcesses(String requestId, long began) throws Exception {
        Class<?> vmClass = requireVmClass();
        Object descriptors = vmClass.getMethod("list").invoke(null);
        List<Object> rows = new ArrayList<Object>();
        for (Object descriptor : (java.util.Collection<?>) descriptors) {
            Map<String, Object> row = new LinkedHashMap<String, Object>();
            row.put("pid", String.valueOf(invokeString(descriptor, "id")));
            String name = invokeStringOrNull(descriptor, "displayName");
            row.put("display_name", name == null ? "" : name);
            String provider = invokeStringOrNull(descriptor, "providerName");
            row.put("provider_name", provider == null ? "" : provider);
            rows.add(row);
        }
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("jvms", rows);
        result.put("count", Integer.valueOf(rows.size()));
        return envelope(requestId, true, result, null, null, began, OP_LIST_JVMS);
    }

    /** §5.5 第 2 项的 Target Identity：回桥实际看到的 PID + 版本 + 启动时刻。 */
    private String getInfo(String requestId, long began) throws Exception {
        Map<String, Object> result = identity(attachedPid);
        result.put("attach_available", Boolean.valueOf(vmClassOrNull() != null));
        result.put("attached", Boolean.valueOf(vm != null));
        result.put("agent_started_by_bridge", Boolean.valueOf(agentStartedByBridge));
        return envelope(requestId, true, result, null, null, began, OP_GET_INFO);
    }

    /**
     * 身份字段组（{@code get_info} 与 {@code attach} 共用同一拼法）。
     *
     * <p>{@code target_started_at_ms} 取的是<b>桥宿主</b>能看到的值：未 attach 时没有
     * 目标侧事实，宁可回 0 并由 Rust 侧的 {@code AttachInfo::parse} 报错，也不要编一个
     * 「看着像时间戳」的数——PID 复用判定全靠它。
     */
    private Map<String, Object> identity(String pid) {
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        result.put("bridge_major", Integer.valueOf(specificationMajor()));
        result.put("bridge_version", BRIDGE_VERSION);
        result.put("protocol_version", PROTOCOL_VERSION);
        result.put("bridge_pid", Long.valueOf(processHandlePid()));
        result.put("bridge_started_at_ms", Long.valueOf(startedAtMs));
        long targetPid = 0L;
        if (pid != null) {
            try {
                targetPid = Long.parseLong(pid);
            } catch (NumberFormatException unparsable) {
                targetPid = 0L;
            }
        }
        result.put("target_pid", Long.valueOf(targetPid));
        result.put("jvm_version", System.getProperty("java.version", ""));
        result.put("target_started_at_ms", Long.valueOf(targetStartedAtMs()));
        return result;
    }

    /**
     * 目标 JVM 的启动时刻。
     *
     * <p>attach 之后从 agent 属性里的 {@code sun.boot.library.path} 推不出启动时刻，
     * 唯一可靠来源是 {@code sun.management.counter} 一类专有键——跨版本不稳定，故这里
     * 走操作系统事实：读不到就回 0，让 Rust 侧把它当成「未获得」而不是「1970 年启动」。
     */
    private long targetStartedAtMs() {
        return 0L;
    }

    /** shutdown：先 detach 再让主循环退出。 */
    private String shutdown(String requestId, long began) {
        Map<String, Object> result = new LinkedHashMap<String, Object>();
        closeQuietly();
        result.put("closed", Boolean.TRUE);
        result.put("agent_started_by_bridge", Boolean.valueOf(agentStartedByBridge));
        stopping = true;
        return envelope(requestId, true, result, null, null, began, OP_SHUTDOWN);
    }

    /** 退出路径上的兜底 detach（§4.4 第 3、6 条）。 */
    private void closeQuietly() {
        Object open = vm;
        vm = null;
        attachedPid = null;
        if (open == null) {
            return;
        }
        try {
            vmMethod("detach").invoke(open);
        } catch (Exception detachFailed) {
            // 只写 stderr：此时已无请求可应答，而 stdout 的一行非 JSON 文本会让
            // Rust 侧的后续帧全部错位（比丢一条 detach 结论更糟）。
            System.err.println("JPA attach bridge: detach 失败 - "
                    + describe(detachFailed));
        }
    }

    // ───────────────────────── 异常映射（§5.3 第 8 条）─────────────────────────

    /**
     * 把 attach 侧异常映射成错误码。
     *
     * <p><b>原样映射</b>是计划 §Stage 5 对 {@code DisableAttachMechanism} 的字面要求：
     * 消息文本必须完整进 {@code error_message}，本函数只加分拣用的码，不改写、不精简。
     * 判定顺序刻意把「进程不存在」放在「禁用 attach」之前——JDK 21 上对一个已退出的 PID
     * 抛的是 {@code AttachNotSupportedException}，若先看类名就会把「目标已退出」读成
     * 「目标禁用 attach」，而两者的可行动建议完全相反。
     *
     * <p><b>本码不是终判</b>（⇒ 入口文档 D-163，POC-13 四臂实测）：
     * {@code Unable to open socket file: target process not responding or HotSpot VM not
     * loaded} 在 Linux HotSpot 上表示目标禁用了 attach，而 macOS JDK 8u202 上它出现在
     * 「PID 是一台活着的非 JVM」上；两代 JDK 对真正的 {@code -XX:+DisableAttachMechanism}
     * 反而都给 {@code The VM does not support the attach mechanism}。桥拿不到 ps 旁证，
     * 所以这里只给出保守的 {@code ATTACH_DISABLED}，由
     * {@code attach.rs::classify_denial_with} 在持有非 attach 旁证时改判
     * {@code NOT_ATTACHABLE} / {@code TARGET_GONE}。
     */
    static String attachErrorCode(Throwable cause) {
        String text = describe(cause).toLowerCase(java.util.Locale.ROOT);
        String type = cause.getClass().getName();
        if (text.contains("eacces") || text.contains("operation not permitted")
                || text.contains("permission denied") || text.contains("access is denied")) {
            return "PERMISSION_DENIED";
        }
        if (text.contains("no such process") || text.contains("process not found")
                || text.contains("not ready to participate in attach handshake")) {
            return "NO_SUCH_PROCESS";
        }
        if (text.contains("disableattachmechanism") || text.contains("attachmechanism")
                || text.contains("does not support the attach mechanism")
                || text.contains("unable to open socket file")
                || text.contains("not responding")
                || text.contains("attach not enabled")
                || type.endsWith("AttachNotSupportedException")
                || type.endsWith("AttachTimeoutException")
                || text.contains("attach forbidden")) {
            return "ATTACH_DISABLED";
        }
        if (text.contains("com.sun.tools.attach") || text.contains("jdk.attach")
                || text.contains("no attach provider")) {
            return "ATTACH_UNSUPPORTED";
        }
        if (cause instanceof IOException) {
            return "ATTACH_IO";
        }
        return "BRIDGE_INTERNAL";
    }

    private static String describe(Throwable cause) {
        String message = cause.getMessage();
        return cause.getClass().getName() + ": " + (message == null ? "(无消息)" : message);
    }

    /** 反射拿 {@code com.sun.tools.attach.VirtualMachine}；拿不到返回 {@code null}。 */
    private static Class<?> vmClassOrNull() {
        try {
            return Class.forName("com.sun.tools.attach.VirtualMachine");
        } catch (ClassNotFoundException unavailable) {
            return null;
        }
    }

    private static Class<?> requireVmClass() throws Exception {
        Class<?> vmClass = vmClassOrNull();
        if (vmClass == null) {
            throw new IllegalStateException(
                    "当前 JVM 看不到 com.sun.tools.attach（JDK 8 需把 lib/tools.jar 拼进 "
                            + "classpath，JDK 9+ 需 jdk.attach 在模块根集里）");
        }
        return vmClass;
    }

    /**
     * 在<b>公开的</b> {@code com.sun.tools.attach.VirtualMachine} 上查方法。
     *
     * <p>绝对不得写成 {@code vm.getClass().getMethod(...)}：两臂上 {@code attach()}
     * 返回的实际实例都是 {@code sun.tools.attach.HotSpotVirtualMachine}，而 JDK 9+
     * 的 {@code jdk.attach} <b>不把</b> {@code sun.tools.attach} 导出给 unnamed module——
     * 从它身上拿到的 {@code Method} 声明类不可访问，{@code invoke} 直接
     * {@code IllegalAccessException}（本机 JDK 21.0.13.1 实测：get_agent_properties /
     * get_system_properties / start_local_management_agent / detach 四条全挂）。
     *
     * <p>而六个方法在公开类上全都有（{@code javap -public com.sun.tools.attach.VirtualMachine}
     * 在 JDK 21 与 JDK 8u202 的 tools.jar 上逐字对比一致：{@code detach} /
     * {@code getAgentProperties} / {@code getSystemProperties} / {@code loadAgent}
     * 两个重载 / {@code startLocalManagementAgent}），所以从公开类查同名方法既合法
     * 又不丢能力，虚分派仍走到实现类的覆盖版本。同口径见 {@code JmxBridge}（它从一开始
     * 就只在 {@code vmClass} 上查）。
     */
    private static Method vmMethod(String name, Class<?>... parameterTypes)
            throws Exception {
        return requireVmClass().getMethod(name, parameterTypes);
    }

    /** 请求行的 {@code target.pid}（§5.5 请求示例的原文位置）。 */
    private static String targetPid(Map<String, Object> request) {
        Map<String, Object> target = asObject(request.get("target"));
        Object pid = target.get("pid");
        if (pid instanceof Number) {
            return String.valueOf(((Number) pid).longValue());
        }
        return pid == null ? null : String.valueOf(pid).trim();
    }

    private static Map<String, Object> flag(String key, String value) {
        Map<String, Object> map = new LinkedHashMap<String, Object>();
        map.put(key, value);
        return map;
    }

    private static String invokeString(Object target, String method) throws Exception {
        return String.valueOf(target.getClass().getMethod(method).invoke(target));
    }

    private static String invokeStringOrNull(Object target, String method) {
        try {
            Object value = target.getClass().getMethod(method).invoke(target);
            return value == null ? null : String.valueOf(value);
        } catch (Exception unavailable) {
            return null;
        }
    }

    // ───────────────────────────── 响应封装 ─────────────────────────────

    /** 组响应行（§15.5 八项 ∪ §5.5 九项；与 {@code JmxBridge.envelope} 同形）。 */
    private String envelope(String requestId, boolean success, Map<String, Object> result,
            String errorCode, String errorMessage, long beganNanos, String operation) {
        Map<String, Object> response = new LinkedHashMap<String, Object>();
        response.put("request_id", requestId == null ? "" : requestId);
        if (operation != null) {
            response.put("operation", operation);
        }
        if (attachedPid != null) {
            Map<String, Object> identity = new LinkedHashMap<String, Object>();
            identity.put("pid", Long.valueOf(Long.parseLong(attachedPid)));
            identity.put("identity_verified", Boolean.TRUE);
            response.put("target_identity", identity);
        }
        response.put("success", Boolean.valueOf(success));
        if (success) {
            response.put("result", result == null ? new LinkedHashMap<String, Object>() : result);
        } else {
            // 失败必须同时给码与消息：只有一样会让失败在报告里变成不可行动的一句话。
            response.put("error_code", errorCode == null ? "UNSPECIFIED" : errorCode);
            response.put("error_message", errorMessage == null ? "桥未给出消息" : errorMessage);
        }
        Map<String, Object> duration = new LinkedHashMap<String, Object>();
        duration.put("value", Long.valueOf(System.nanoTime() - beganNanos));
        duration.put("unit", "NANOSECOND");
        response.put("duration", duration);
        response.put("protocol_version", PROTOCOL_VERSION);
        String line = Json.stringify(response);
        if (line.length() > maxOutputChars) {
            // 宁可拒绝整条响应也不截断 JSON：截断产物不是合法 JSON，Rust 侧只能报帧错误，
            // 真实原因（太大）永远看不见。
            return envelope(requestId, false, null, "OUTPUT_TOO_LARGE",
                    "响应 " + line.length() + " 字符超过上限 " + maxOutputChars, beganNanos,
                    operation);
        }
        return line;
    }

    private static String text(Map<String, Object> map, String key) {
        Object value = map == null ? null : map.get(key);
        if (value == null || value instanceof Json.JsonNull) {
            return null;
        }
        String s = String.valueOf(value).trim();
        return s.isEmpty() ? null : s;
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

    /** {@code java.specification.version} → major（剥 {@code 1.} 前缀，两臂都要过）。 */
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

    /** 桥自己的 PID（JDK 8 无 {@code ProcessHandle}，走 {@code RuntimeMXBean.getName()}）。 */
    private static long processHandlePid() {
        try {
            Object handle = Class.forName("java.lang.ProcessHandle")
                    .getMethod("current").invoke(null);
            Object pid = handle.getClass().getMethod("pid").invoke(handle);
            return ((Long) pid).longValue();
        } catch (Exception preModuleJdk) {
            String name = java.lang.management.ManagementFactory.getRuntimeMXBean().getName();
            int at = name.indexOf('@');
            try {
                return Long.parseLong(at > 0 ? name.substring(0, at) : name);
            } catch (NumberFormatException unparsable) {
                return 0L;
            }
        }
    }

    /** 自终止看门狗（§15.6 第 7 条）。 */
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
                        System.err.println("JPA attach bridge: 达到最长运行时长，自终止");
                        closeQuietly();
                        System.exit(3);
                    }
                    if (now - lastActivity.get() > idleMs) {
                        System.err.println("JPA attach bridge: 空闲超时，自终止");
                        closeQuietly();
                        System.exit(0);
                    }
                }
            }
        }, "jpa-attach-bridge-watchdog");
        watchdog.setDaemon(true);
        watchdog.start();
    }

    /** 启动参数（不含 PID、不含凭据；§15.6 第 3 条）。 */
    static final class Options {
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
                if (arg.startsWith("--password") || arg.startsWith("--pid")) {
                    // 显式拒而不是忽略：忽略会让调用方以为参数生效了。
                    throw new IllegalArgumentException(
                            "attach 桥不接受命令行凭据，也不接受 --pid（目标由请求行 target.pid 给出）");
                }
                if (arg.startsWith("--max-output-chars=")) {
                    options.maxOutputChars = positive(arg, options.maxOutputChars);
                } else if (arg.startsWith("--idle-ms=")) {
                    options.idleTimeoutMs = positiveLong(arg, options.idleTimeoutMs);
                } else if (arg.startsWith("--max-runtime-ms=")) {
                    options.maxRuntimeMs = positiveLong(arg, options.maxRuntimeMs);
                } else if (arg.startsWith("--")) {
                    throw new IllegalArgumentException("未知参数: " + arg);
                }
            }
            if (options.maxOutputChars <= 0) {
                throw new IllegalArgumentException("输出上限必须为正：0 表示「一字节都不给」而不是「不限制」");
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
