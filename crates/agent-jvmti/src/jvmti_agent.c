/*
 * jpa-agent-jvmti —— JVMTI 探针 agent（WP-P7-011；计划 §Stage 7 第 2 条）。
 *
 * # 与 Rust 侧的字节契约（偏差 D-196）
 *
 * 帧布局与 `crates/diagnostics/src/ingestion/receiver.rs` **逐字节同源**。两侧不共享
 * 头文件（本 crate 零 jpa-* 依赖，见 `src/lib.rs` 头注释第 2 条），所以同源靠两层锁：
 * 下面的 `JPA_STATIC_ASSERT` 锁住 C 侧结构体，`crates/agent-jvmti/tests/` 拿
 * `BUSINESS_THREAD_PROHIBITIONS` 与 `record_offset::*` 去 grep 本文件锁住跨语言侧。
 * 任一侧改数字，另一侧的用例必须红——不靠评审时肉眼对。
 *
 * # 业务线程七项禁令在本文件的落点
 *
 * 事件回调运行在**业务线程**上，因此热路径只做「读只读原子数组 + 写 42 字节」。
 * 清单本体住在 Rust 侧（`ingestion/normalizer.rs` 的 `BUSINESS_THREAD_PROHIBITIONS`，
 * 逐条对应 `BusinessThreadConstraint::ALL`），此处只写「本实现用什么取代它」：
 *
 *   NETWORK_REQUEST        —— 所有 socket 读写只在 flusher / reader 两个 agent 自有
 *                            线程里发生；回调一个字节都不写出去。
 *   DISK_WRITE             —— 本文件没有任何写文件的路径（无 fopen/fwrite）；落盘是
 *                            核心侧 `storage` 的职责。stderr 只在装载与拒绝时写一次。
 *   BLOCKING_QUEUE_WAIT    —— 回调不等待缓冲腾出空间：线程私有暂存块写满就整块交接，
 *                            池空则**丢弃并计数**（§13.4 的 COUNT_DROPPED），
 *                            绝不把业务线程挂在队列上（见 emit 的失败分支）。
 *   LONG_CONTENDED_GLOBAL_LOCK
 *                          —— 两个互斥量（`g_buf.lock` / `g_track.lock`）的临界区都只是
 *                            指针搬运，不做 I/O、不做分配、不嵌套，进入频率上限分别是
 *                            「每 256 条事件一次」与「每个新类一次」。
 *   LARGE_OBJECT_SERIALIZATION
 *                          —— 记录定长 64 字节逐字段赋值，无序列化框架、无变长编码。
 *   COMPLEX_STRING_FORMATTING
 *                          —— 热路径不调任何 `*printf`；帧头用小端写入助手。
 *                            `fprintf` 只出现在 attach 线程的初始化与拒绝披露里。
 *   USER_CODE_INVOCATION   —— 全程不 `CallObjectMethod`、不触碰任何 Java 方法，只用
 *                            JVMTI 只读查询（GetClassMethods / GetMethodName /
 *                            GetLineNumberTable）。
 *
 * # 方法事件模式是全局的（必须披露的事实）
 *
 * JVMTI 的 METHOD_ENTRY / METHOD_EXIT 只能经 `SetEventNotificationMode` 全局开关，
 * **没有**「只对某个方法开启」的 API。所以本 agent 的真实开销下界是「目标 JVM 里每一次
 * 方法进入与退出都会进一次本文件的回调」，而不是「被追踪方法的调用次数」——查不到就
 * 立刻返回，但返回前的那次哈希查找仍然发生。这个事实必须进 POC-14 D/E 臂的开销画像，
 * 不许用「只装了 3 个探针」来掩盖（§17.6：不得在没有测量结果的情况下宣称某种诊断方式
 * 适合生产环境）。
 *
 * # id 空间由核心侧下发（偏差 D-197）
 *
 * 记录里的 `method_id` 不是裸 `jmethodID`，而是核心侧在装载参数里下发的整数 id，与
 * `MethodDictionary::register_install(base_id, ..)` 的 `base_id + offset` 对齐。理由：
 * §19.4 的入站帧表（HELLO/BATCH/DISCARD/BYE/CANCEL_ACK）里**没有任何一帧**能把
 * 「agent 自分配 id ↔ 方法身份」的映射带回核心，而 `jmethodID` 是进程内指针、
 * 跨会话不可复现。反向下发一次映射即可让字典主键只有核心侧一种方言。
 * 派生结论：**一个探针 = 一个精确签名**（重载由选择器展开成多个探针），否则
 * `base_id + offset` 无法与 agent 解析出的方法一一对应。
 *
 * # 类与方法怎么定位（两臂头文件的实测约束）
 *
 * 已核实 Temurin 21.0.13 与 Oracle 8u202 的 `include/jvmti.h` **都没有**
 * `GetClassFromSignature` 与 `GetMethodByName`，所以这里只能用
 * `GetLoadedClasses` + `GetClassSignature` + `GetClassMethods` + `GetMethodName`
 * 组合定位，未加载的类挂到 CLASS_LOAD 上等。代价（一次性全量扫描已加载类）写在
 * 开销画像里，而不是假装 JVMTI 有精确查找。
 */

#include <jvmti.h>
#include <jni.h>

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#ifndef JPA_AGENT_BUILD
#define JPA_AGENT_BUILD "unknown+vt=na"
#endif

/* ───────────────── 帧协议常量（与 receiver.rs 同源，改动必须过 tests/ 的 grep 锁）───────────────── */

static const char FRAME_MAGIC[4] = {'J', 'P', 'A', '1'};

#define FRAME_HEADER_BYTES 9

/* 入站（agent → 核心）类别：`FrameKind::as_u8` */
#define KIND_HELLO 1
#define KIND_BATCH 2
#define KIND_DISCARD 3
#define KIND_BYE 4
#define KIND_CANCEL_ACK 5

/* 出站（核心 → agent）类别：`CtlKind::as_u8` */
#define CTL_PAUSE 0x10
#define CTL_RESUME 0x11
#define CTL_CANCEL 0x12
#define CTL_STOP 0x13

/* HELLO：major(1)+minor(1)+caps(2)+ring(4)+seq_base(8)+instance(16)+token(32)+build_len(1) */
#define HELLO_FIXED_BYTES 65
#define HELLO_PREFIX_BYTES 64
#define INSTANCE_BYTES 16
#define TOKEN_BYTES 32
#define BUILD_MAX 64
#define BATCH_HEADER_BYTES 10
#define DISCARD_BYTES 24
#define BYE_BYTES 9
#define CANCEL_ACK_BYTES 26
#define EVENT_RECORD_BYTES 64

/* PROTOCOL_VERSION = "1.0"；`Receiver::supported_major()` 必须等于此值 */
#define PROTOCOL_MAJOR 1
#define PROTOCOL_MINOR 0

#define CAP_CANCEL_ACK 0x0001u
#define CAP_DISCARD_REPORT 0x0002u

#define RECORD_ENTER 1
#define RECORD_EXIT 2
#define RECORD_EXCEPTION 3

#define FLAG_VIRTUAL_THREAD 0x0001u
#define FLAG_COARSE_CLOCK 0x0002u
#define FLAG_RING_WRAPPED 0x0004u
#define FLAG_THREAD_TERMINATED 0x0008u

/* `AgentBye::from_code` */
#define BYE_DETACHED 1
#define BYE_TARGET_EXITING 2
#define BYE_BUFFER_EXHAUSTED 3
#define BYE_STOPPED 4

/* `StopCause::as_u8` */
#define CAUSE_UNKNOWN 0
#define CAUSE_USER_REQUESTED 1
#define CAUSE_TIMED_OUT 2
#define CAUSE_BUDGET_EXCEEDED 3
#define CAUSE_SECURITY_STOP 4
#define CAUSE_INTERNAL_FAULT 5

/*
 * 本侧上限：越界一律**拒装载**而不是夹取。夹小一个参数会让「追 600 秒」变成
 * 「追 60 秒」而下游毫不知情，那比失败更坏（与 api 层对超时的同一裁定）。
 * 字段长度上限同时决定了 `g_pending` 的静态体积：agent 是被注入目标进程的，
 * BSS 每多一分都要算进开销画像，所以这里取「够用且不铺张」的形状而不是 1 MB 起步。
 */
#define PROBE_MAX 256
#define CLASS_SIG_MAX 256
#define METHOD_NAME_MAX 128
#define METHOD_SIG_MAX 256
#define RING_EVENTS_DEFAULT 65536u
#define RING_EVENTS_MAX 1048576u
#define BLOCK_EVENTS 256
#define BATCH_MAX_RECORDS 64
#define CONNECT_TIMEOUT_MS 3000
#define IO_TIMEOUT_MS 5000
#define DRAIN_WAIT_MS 200
/* do_stop 等两个自有线程收尾的上界：覆盖 reader 的 200ms poll 周期，留一倍余量 */
#define THREAD_EXIT_WAIT_MS 500
/*
 * 暂存块在业务线程手上允许停留的最长时间。它把 §15.4 第 4 条「刷新剩余缓冲」
 * 从「停止时一次性清空」变成「运行期就有界延迟」：交接仍然只由 owning 线程自己做
 * （ctx->cur 的所有权不变），因此不需要跨线程抓块，也就不违反 §13.5。
 * 只等满块交接是不成立的——真机实测过一次：追一个调用次数少于 BLOCK_EVENTS 的方法，
 * 核心侧从头到尾只收到一个 HELLO，事件全留在各线程的暂存块里。
 */
#define FLUSH_INTERVAL_NS 200000000LL
/*
 * 补扫的限流参数。ClassLoad 事件发在类**准备**之前，而 `GetClassMethods` 要求已准备
 * （真机 error 22 = `JVMTI_ERROR_CLASS_NOT_PREPARED`，已在目标 JDK 自己的
 * `include/jvmti.h` 里逐字核对）——因此探针解算必须有一个重试入口。重试一次就是一次
 * `GetLoadedClasses` 全量扫描，所以既限频率也限总次数：一个永远不会被加载的
 * 目标类不能把业务线程变成扫描器（偏差 **D-209**）。
 */
#define RESOLVE_RETRY_NS 100000000LL
#define RESOLVE_MAX_ATTEMPTS 16

#define JPA_STATIC_ASSERT(cond, name) typedef char jpa_static_assert_##name[(cond) ? 1 : -1]

/*
 * 定长事件记录：8 个字段。`pad` 与 `reserved` 必须是零——核心侧
 * `EventRecord::reserved_is_clean()` 一发现非零就按协议违例断链，
 * 所以这里靠 `memset` + 静态断言保证，而不是靠「记得清零」。
 *
 * `exception_tag` 故意声明成 `uint8_t [8]` 而不是 `uint64_t`：它在线协议里的偏移是
 * **34**，而 `uint64_t` 对齐要求是 8——直接声明整型，编译器会把它推到 40，静态断言
 * 当场报错（就是本文件第一次编译时的三个红）。用 `packed` 能压回 34，但那是拿
 * 未对齐访问换偏移，arm64 上今天能跑不等于规范允许。线的本质是字节序而不是结构体，
 * 所以上层就按字节建模，写入统一走已有的 `put_u64`（与核心侧 `to_le_bytes` 同源）。
 */
struct probe_event {
    uint64_t method_id;      /* 0  */
    uint64_t thread_id;      /* 8  */
    int64_t timestamp_nanos; /* 16 */
    uint32_t depth;          /* 24 */
    uint16_t kind;           /* 28 */
    uint16_t flags;          /* 30 */
    uint16_t pad;            /* 32 */
    uint8_t exception_tag[8]; /* 34 */
    uint8_t reserved[22];    /* 42..64 */
};

JPA_STATIC_ASSERT(offsetof(struct probe_event, method_id) == 0, method_id_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, thread_id) == 8, thread_id_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, timestamp_nanos) == 16, timestamp_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, depth) == 24, depth_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, kind) == 28, kind_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, flags) == 30, flags_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, pad) == 32, pad_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, exception_tag) == 34, exception_tag_offset);
JPA_STATIC_ASSERT(offsetof(struct probe_event, reserved) == 42, reserved_offset);
JPA_STATIC_ASSERT(sizeof(struct probe_event) == EVENT_RECORD_BYTES, record_size_is_64);
JPA_STATIC_ASSERT(sizeof(JPA_AGENT_BUILD) - 1 <= BUILD_MAX, build_fits_hello);
JPA_STATIC_ASSERT(PROTOCOL_MAJOR == 1, protocol_major);

/* ───────────────── 状态结构 ───────────────── */

typedef struct ev_block {
    struct ev_block *next;
    uint32_t count;
    uint32_t capacity;
    struct probe_event events[BLOCK_EVENTS];
} ev_block_t;

typedef struct {
    pthread_mutex_t lock;
    ev_block_t *free_list; /* 待用块（全部在初始化时一次性分配） */
    ev_block_t *ready;     /* 已交接、等 flusher 取走（FIFO，表头最旧） */
    ev_block_t *ready_tail;
    uint32_t free_count;
} buffer_t;

/*
 * 追踪表：开放定址、只插入、不删除（停探针改 state 不动 key）。
 * 热路径只做 acquire 读；插入只在 attach 线程与类加载回调里发生。
 */
struct track_entry {
    atomic_ullong method; /* jmethodID；0 = 空槽（也是「字典不许用 0」的哨兵） */
    atomic_ullong id;     /* 核心侧下发的 method_id */
    atomic_uint state;    /* 1 = 追踪中，0 = 已停 */
};

typedef struct {
    pthread_mutex_t lock;
    struct track_entry *slots;
    uint32_t capacity;
    uint32_t mask;
    uint32_t used;
    uint32_t limit;
} track_table_t;

typedef struct thread_ctx {
    struct thread_ctx *gc_next;
    uint64_t id; /* 从 1 起：0 是核心侧 RejectReason::NoThread 的哨兵 */
    uint32_t depth;
    uint8_t terminated; /* 1 = ThreadEnd 已过 */
    ev_block_t *cur;    /* 本线程私有暂存块，只有本线程读写 */
    int64_t last_flush_ns; /* 上一次交接的时刻，只在 owning 线程上读改 */
} thread_ctx_t;

struct pending_spec {
    char class_sig[CLASS_SIG_MAX];
    char name[METHOD_NAME_MAX];
    char sig[METHOD_SIG_MAX];
    uint64_t id;
    atomic_int used; /* 1 = 待装，2 = 已装，0 = 已定论不支持（多线程读，故 atomic） */
};

static JavaVM *g_vm = NULL;
static jvmtiEnv *g_env = NULL;

/*
 * 事件模式开启的失败计数与最后一个错误码（偏差 **D-208** 的另一半）：
 * `SetEventNotificationMode` 原本没人看返回码，于是「一个事件也没产」与
 * 「事件模式没开」在证据上完全等价。两个整数换回可区分性，代价为零。
 */
static int g_mode_failures;
static jvmtiError g_last_mode_error;

/* 配置：全部来自 Agent_OnAttach 的 options，解析失败即拒装载 */
static char g_host[64];
static int g_port;
static uint8_t g_token[TOKEN_BYTES];
static uint8_t g_instance[INSTANCE_BYTES];
static uint32_t g_ring_events = RING_EVENTS_DEFAULT;
static uint32_t g_hello_caps = CAP_CANCEL_ACK | CAP_DISCARD_REPORT;
static int g_sock = -1;

/* 运行态 */
static buffer_t g_buf;
static track_table_t g_track;
static struct pending_spec g_pending[PROBE_MAX];
static int g_pending_count;
static thread_ctx_t *g_thread_list;

static atomic_int g_active;      /* 1 = 回调允许产记录 */
static atomic_int g_paused;      /* 1 = 暂停投递（暂存照旧，只是不发） */
static atomic_int g_stop_state;  /* 0 = 运行，1 = 已停：stop 幂等的唯一判据 */
static atomic_ullong g_assigned; /* 受理事件发号器（丢弃的也发号 ⇒ 序号缺口即丢失证据） */
static atomic_ullong g_flushed;  /* 已写出的记录数 */
static atomic_ullong g_dropped;  /* DISCARD.dropped_total：受理但未产出 */
static atomic_ullong g_overflow; /* DISCARD.overflow_total：缓冲满的**次数** */
static atomic_ullong g_queued;   /* 已交接未写出的事件数 */
static atomic_ullong g_staged;   /* 仍在各线程暂存块里的事件数 */
static atomic_ullong g_exception_seq;
static atomic_ullong g_unmatched_exit;
static atomic_ullong g_threads_seen;
static atomic_uint g_stopped_probes;
static atomic_int g_wrap_pending;

static uint64_t g_next_thread_id; /* 只在 g_thread_list_lock 下改 */
static pthread_cond_t g_work = PTHREAD_COND_INITIALIZER;
static pthread_mutex_t g_thread_list_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_t g_flusher;
static pthread_t g_reader;
/*
 * 线程退出交接：线程自己 detach（只用 pthread_self()，不碰别的线程的句柄），
 * do_stop 只等有界存活计数归零，不调 pthread_join。
 * 真机 JDK 8（x86_64 under Rosetta 2）四次复现 `do_stop → _pthread_join` 在
 * libsystem_pthread 内 SIGSEGV（偏差 D-211）：join 与「线程自己 detach」这两条路
 * 在退出瞬间是竞态的，而输掉竞态的代价是目标 JVM 一起带走——这违反 §17.5「停止
 * 必须拆干净」与 Test Plan「装载失败可恢复且目标 JVM 存活」。detach + 计数等待没有
 * 句柄生命周期问题，也不会因为某个线程卡在 recv 上把退出路径挂死。
 */
static atomic_int g_flusher_live;
static atomic_int g_reader_live;
static int g_coarse_clock;

static int g_probes_requested;
/*
 * 回调命中计数（偏差 **D-208**）。真机取证必需这三个数：「核心侧收到零条事件」有
 * 四种完全不同的解释——① 探针没解算成、② CLASS_LOAD 回调根本没跑、
 * ③ 事件模式没开成功、④ 目标真没调用该方法。只靠帧内容分不开，而 `SetEventNotificationMode`
 * 的返回码在装载路径上丢弃了（开了就开了，没开也只能从产出倒推）。留在产物里是
 * 一次 relaxed `fetch_add` 的代价，相对 JVMTI 方法事件自身的开销可忽略。
 */
static atomic_ullong g_cb_class_load;
#ifdef JPA_AGENT_DEBUG_SIGS
static int g_debug_sigs;
#endif
static atomic_ullong g_cb_method_entry;
static atomic_ullong g_cb_method_exit;
/*
 * 解算计数。它们是 atomic：`enable_events(1)` 与 `resolve_all_pending()` 是先后发生的，
 * 中间类加载回调已经可能在另一个业务线程上跑——写成普通 `int` 就是一个形式上的
 * 数据竞争（偏差 **D-209** 的附带项）。
 */
static atomic_int g_probes_tracked;
static atomic_int g_probes_unsupported;
static atomic_int g_probes_pending;
static atomic_int g_probes_multi_loader;
static atomic_int g_class_not_prepared;
static int g_resolve_attempts;
static int64_t g_next_resolve_ns;

static void do_stop(uint8_t bye_reason, uint8_t cause);
static void do_stop_ex(uint8_t bye_reason, uint8_t cause, int caller_is_reader);
static void drain_until_empty(void);
static void log_probe_account(const char *phase);
static void resolve_all_pending(void);
static void retry_pending(void);
static uint16_t track_stop_all(void);
static void enable_events(int on);
static uint32_t track_active_count(void);
static void ctx_cur_release(void);
static int in6addr_is_loopback(const struct in6_addr *a);

/* ───────────────── 小工具 ───────────────── */

/*
 * 时间基准只有一个：单调钟。取不到才降级到秒级墙上钟，并且**每条记录**都打
 * COARSE_CLOCK 位（`record_flag::COARSE_CLOCK`）——降级必须是可以被核心侧事后
 * 发现的，而不是只写在日志里。（JPA-02-011 的时间语义：时刻可测与时刻可关联
 * 是两件事，粒度降级属于后者。）
 */
static int64_t now_nanos(void) {
    struct timespec ts;
#if defined(CLOCK_MONOTONIC_RAW)
    if (clock_gettime(CLOCK_MONOTONIC_RAW, &ts) == 0) {
        return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
    }
#endif
#if defined(CLOCK_MONOTONIC)
    if (clock_gettime(CLOCK_MONOTONIC, &ts) == 0) {
        return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
    }
#endif
    g_coarse_clock = 1;
    return (int64_t)time(NULL) * 1000000000LL;
}

static void put_u16(uint8_t *p, uint16_t v) {
    p[0] = (uint8_t)(v & 0xffu);
    p[1] = (uint8_t)((v >> 8) & 0xffu);
}

static void put_u32(uint8_t *p, uint32_t v) {
    int i;
    for (i = 0; i < 4; i++) p[i] = (uint8_t)((v >> (8 * i)) & 0xffu);
}

static void put_u64(uint8_t *p, uint64_t v) {
    int i;
    for (i = 0; i < 8; i++) p[i] = (uint8_t)((v >> (8 * i)) & 0xffu);
}

static uint32_t le_u32(const uint8_t *p) {
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) |
           ((uint32_t)p[3] << 24);
}

static uint64_t le_u64(const uint8_t *p) {
    uint64_t v = 0;
    int i;
    for (i = 0; i < 8; i++) v |= (uint64_t)p[i] << (8 * i);
    return v;
}

/* 只允许 agent 自有线程调用（NETWORK_REQUEST 禁令的落点） */
static int write_full(int fd, const uint8_t *p, size_t n) {
    size_t done = 0;
    while (done < n) {
        ssize_t wrote = send(fd, p + done, n - done, 0);
        if (wrote > 0) {
            done += (size_t)wrote;
            continue;
        }
        if (wrote < 0 && (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK)) {
            struct pollfd pf;
            pf.fd = fd;
            pf.events = POLLOUT;
            pf.revents = 0;
            if (poll(&pf, 1, IO_TIMEOUT_MS) > 0 && (pf.revents & POLLOUT)) continue;
            return 0;
        }
        return 0;
    }
    return 1;
}

static int read_full(int fd, uint8_t *p, size_t n) {
    size_t done = 0;
    while (done < n) {
        ssize_t got;
        struct pollfd pf;
        if (atomic_load_explicit(&g_stop_state, memory_order_relaxed)) return 0;
        pf.fd = fd;
        pf.events = POLLIN;
        pf.revents = 0;
        /* 每轮先 poll 200ms 再 recv：这样 stop 的生效延迟上界是 200ms，
         * 而不是 SO_RCVTIMEO 那一秒——do_stop 要 join 这个线程。 */
        got = poll(&pf, 1, 200);
        if (got <= 0) continue;
        got = recv(fd, p + done, n - done, 0);
        if (got > 0) {
            done += (size_t)got;
            continue;
        }
        if (got == 0) return 0; /* 对端关闭 */
        if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) continue;
        return 0;
    }
    return 1;
}

/*
 * 一帧一锁：flusher（BATCH）、reader（DISCARD / CANCEL_ACK）与 do_stop（BYE）都可能
 * 写同一个 fd，不串行就会把两条帧交错成垃圾（核心侧按 magic 直接断链）。
 * 锁只包住「一帧写完」，不跨帧、不跨等待；业务线程永远拿不到这把锁
 *（NETWORK_REQUEST 禁令的落点：所有写都在 agent 自有线程上）。
 */
static pthread_mutex_t g_write_mtx = PTHREAD_MUTEX_INITIALIZER;

static int write_frame(int fd, uint8_t kind, const uint8_t *payload, size_t len) {
    uint8_t head[FRAME_HEADER_BYTES];
    int ok;
    if (fd < 0) return 0;
    memcpy(head, FRAME_MAGIC, sizeof(FRAME_MAGIC));
    head[4] = kind;
    put_u32(head + 5, (uint32_t)len);
    pthread_mutex_lock(&g_write_mtx);
    ok = write_full(fd, head, FRAME_HEADER_BYTES) &&
         (len == 0 || write_full(fd, payload, len));
    pthread_mutex_unlock(&g_write_mtx);
    return ok;
}

/* 序号续接的事实：BATCH 的 sequence_first 取本批第一条的**发号**，
 * 于是「被丢弃的事件」在序号上留下缺口，核心侧即使没收到 DISCARD 也能判出
 * 缺口（§13.6 的 Dropped Event Count 有两条独立证据，而不是只有一条）。 */
static int send_hello(void) {
    uint8_t payload[HELLO_FIXED_BYTES + BUILD_MAX];
    size_t at = 0;
    size_t build_len = strlen(JPA_AGENT_BUILD);
    if (build_len > BUILD_MAX) build_len = BUILD_MAX;
    payload[at++] = (uint8_t)PROTOCOL_MAJOR;
    payload[at++] = (uint8_t)PROTOCOL_MINOR;
    put_u16(payload + at, (uint16_t)g_hello_caps);
    at += 2;
    put_u32(payload + at, g_ring_events);
    at += 4;
    put_u64(payload + at, atomic_load_explicit(&g_assigned, memory_order_relaxed));
    at += 8;
    memcpy(payload + at, g_instance, INSTANCE_BYTES);
    at += INSTANCE_BYTES;
    memcpy(payload + at, g_token, TOKEN_BYTES);
    at += TOKEN_BYTES;
    payload[at++] = (uint8_t)build_len;
    memcpy(payload + at, JPA_AGENT_BUILD, build_len);
    at += build_len;
    return write_frame(g_sock, KIND_HELLO, payload, at);
}

static int send_discard(void) {
    uint8_t payload[DISCARD_BYTES];
    put_u64(payload + 0, atomic_load_explicit(&g_dropped, memory_order_relaxed));
    put_u64(payload + 8, atomic_load_explicit(&g_overflow, memory_order_relaxed));
    /*
     * `ring_used` 按「此刻还在缓冲里存着多少条」报（已交接未写 + 仍在暂存块）。核心侧
     * 只把它当披露读（`AgentDiscard.ring_used` 不进任何指标），所以宁可多给一层
     * 真信息，也不要把这个字段重新定义成「环形缓冲容量」。
     */
    put_u32(payload + 16,
            (uint32_t)(atomic_load_explicit(&g_queued, memory_order_relaxed) +
                       atomic_load_explicit(&g_staged, memory_order_relaxed)));
    /* probes_active = 此刻仍在产生事件的探针数；核心侧拿它与自己的台账对账 */
    put_u16(payload + 20, (uint16_t)track_active_count());
    put_u16(payload + 22, (uint16_t)g_hello_caps);
    return write_frame(g_sock, KIND_DISCARD, payload, sizeof(payload));
}

static int send_bye(uint8_t reason) {
    uint8_t payload[BYE_BYTES];
    /* residual = 告别时还留在缓冲里的事件数：§17.5「拆干净了吗」的直接答案 */
    uint64_t residual = atomic_load_explicit(&g_queued, memory_order_relaxed) +
                        atomic_load_explicit(&g_staged, memory_order_relaxed);
    payload[0] = reason;
    put_u64(payload + 1, residual);
    return write_frame(g_sock, KIND_BYE, payload, sizeof(payload));
}

static int send_cancel_ack(const uint8_t *task, uint16_t stopped, uint64_t drained) {
    uint8_t payload[CANCEL_ACK_BYTES];
    memcpy(payload, task, INSTANCE_BYTES);
    put_u16(payload + 16, stopped);
    put_u64(payload + 18, drained);
    return write_frame(g_sock, KIND_CANCEL_ACK, payload, sizeof(payload));
}

/* ───────────────── 缓冲（一次分配、只搬指针）───────────────── */

static int buffer_init(uint32_t events) {
    uint32_t blocks;
    uint32_t i;
    ev_block_t *all;
    pthread_mutex_init(&g_buf.lock, NULL);
    if (events < BLOCK_EVENTS) events = BLOCK_EVENTS;
    blocks = (events + BLOCK_EVENTS - 1) / BLOCK_EVENTS;
    /* 一次性分配：装载之后不再 malloc，业务线程因此不可能被分配器锁住 */
    all = (ev_block_t *)calloc((size_t)blocks, sizeof(ev_block_t));
    if (all == NULL) return 0;
    pthread_mutex_lock(&g_buf.lock);
    g_buf.free_list = NULL;
    g_buf.ready = NULL;
    g_buf.ready_tail = NULL;
    g_buf.free_count = 0;
    for (i = 0; i < blocks; i++) {
        all[i].count = 0;
        all[i].capacity = BLOCK_EVENTS;
        all[i].next = g_buf.free_list;
        g_buf.free_list = &all[i];
        g_buf.free_count++;
    }
    pthread_mutex_unlock(&g_buf.lock);
    return 1;
}

static ev_block_t *block_take(void) {
    ev_block_t *b;
    pthread_mutex_lock(&g_buf.lock);
    b = g_buf.free_list;
    if (b != NULL) {
        g_buf.free_list = b->next;
        g_buf.free_count--;
        b->count = 0;
        b->next = NULL;
    }
    pthread_mutex_unlock(&g_buf.lock);
    return b;
}

/*
 * 交接 = 尾追加，因此 flusher 看到的块序 == 交接序。
 *
 * 原本这里是头插入（后进先出）：一个线程写满两块接连交接时，后一块会先发出去，
 * 于是同线程的事件流在核心侧被倒着重建——调用树的 ENTER/EXIT 配对当场失真。
 * 那比跨线程乱序更严重，因为跨线程本来就没有顺序承诺（已披露），而同线程的
 * 顺序承诺一旦写进注释就必须成立（偏差 **D-206**）。
 */
static void block_handoff(ev_block_t *b) {
    uint32_t n = b->count;
    if (n == 0) return;
    pthread_mutex_lock(&g_buf.lock);
    b->next = NULL;
    if (g_buf.ready_tail != NULL) {
        g_buf.ready_tail->next = b;
        g_buf.ready_tail = b;
    } else {
        g_buf.ready = b;
        g_buf.ready_tail = b;
    }
    pthread_mutex_unlock(&g_buf.lock);
    atomic_fetch_sub_explicit(&g_staged, (unsigned long long)n, memory_order_relaxed);
    atomic_fetch_add_explicit(&g_queued, (unsigned long long)n, memory_order_relaxed);
    /* ctx->cur 交出后置空：新块由 emit 自己从池里取（owner 单线程，无竞争） */
    ctx_cur_release();
    pthread_cond_signal(&g_work);
}

static ev_block_t *block_steal_all(void) {
    ev_block_t *head;
    pthread_mutex_lock(&g_buf.lock);
    head = g_buf.ready;
    g_buf.ready = NULL;
    g_buf.ready_tail = NULL;
    pthread_mutex_unlock(&g_buf.lock);
    return head;
}

static void block_recycle(ev_block_t *b, uint32_t delivered_count) {
    pthread_mutex_lock(&g_buf.lock);
    b->count = 0;
    b->next = g_buf.free_list;
    g_buf.free_list = b;
    g_buf.free_count++;
    pthread_mutex_unlock(&g_buf.lock);
    atomic_fetch_sub_explicit(&g_queued, delivered_count, memory_order_relaxed);
}

/* ───────────────── 追踪表 ───────────────── */

static uint64_t hash_ptr(uint64_t v) {
    v *= 0x9E3779B97F4A7C15ULL;
    v ^= v >> 29;
    return v;
}

static int track_init(uint32_t limit) {
    uint32_t cap = 16;
    pthread_mutex_init(&g_track.lock, NULL);
    while (cap < limit * 4u) cap <<= 1;
    g_track.slots = (struct track_entry *)calloc(cap, sizeof(struct track_entry));
    if (g_track.slots == NULL) return 0;
    g_track.capacity = cap;
    g_track.mask = cap - 1;
    g_track.limit = limit;
    g_track.used = 0;
    return 1;
}

/* 热路径只读不写：返回 NULL = 这个方法不在追踪集里 */
static struct track_entry *track_lookup(uint64_t method) {
    struct track_entry *slots = g_track.slots;
    uint32_t mask = g_track.mask;
    uint32_t i;
    uint64_t key;
    if (slots == NULL || method == 0) return NULL;
    i = (uint32_t)(hash_ptr(method) & (uint64_t)mask);
    for (;;) {
        key = atomic_load_explicit(&slots[i].method, memory_order_acquire);
        if (key == 0) return NULL;
        if (key == method) return &slots[i];
        i = (i + 1) & mask;
    }
}

static struct track_entry *track_insert(uint64_t method, uint64_t id) {
    struct track_entry *e;
    uint32_t i;
    uint64_t want;
    if (method == 0 || id == 0) return NULL;
    pthread_mutex_lock(&g_track.lock);
    if (g_track.used >= g_track.limit) {
        pthread_mutex_unlock(&g_track.lock);
        return NULL;
    }
    i = (uint32_t)(hash_ptr(method) & (uint64_t)g_track.mask);
    for (;;) {
        e = &g_track.slots[i];
        want = atomic_load_explicit(&e->method, memory_order_acquire);
        if (want == method) {
            pthread_mutex_unlock(&g_track.lock);
            return e; /* 同一方法重复装载：幂等，不再占一个槽 */
        }
        if (want == 0) {
            atomic_store_explicit(&e->id, id, memory_order_relaxed);
            atomic_store_explicit(&e->state, 1u, memory_order_relaxed);
            atomic_store_explicit(&e->method, method, memory_order_release);
            g_track.used++;
            pthread_mutex_unlock(&g_track.lock);
            return e;
        }
        i = (i + 1) & g_track.mask;
    }
}

static uint32_t track_active_count(void) {
    uint32_t i, n = 0;
    if (g_track.slots == NULL) return 0;
    for (i = 0; i < g_track.capacity; i++) {
        struct track_entry *e = &g_track.slots[i];
        if (atomic_load_explicit(&e->method, memory_order_acquire) != 0 &&
            atomic_load_explicit(&e->state, memory_order_acquire) == 1u)
            n++;
    }
    return n;
}

static int track_stop_id(uint64_t id) {
    uint32_t i;
    int stopped = 0;
    if (g_track.slots == NULL) return 0;
    pthread_mutex_lock(&g_track.lock);
    for (i = 0; i < g_track.capacity; i++) {
        struct track_entry *e = &g_track.slots[i];
        if (atomic_load_explicit(&e->method, memory_order_acquire) != 0 &&
            atomic_load_explicit(&e->id, memory_order_acquire) == id) {
            atomic_store_explicit(&e->state, 0u, memory_order_relaxed);
            stopped++;
        }
    }
    atomic_fetch_add_explicit(&g_stopped_probes, (unsigned int)stopped, memory_order_relaxed);
    pthread_mutex_unlock(&g_track.lock);
    return stopped;
}

static uint16_t track_stop_all(void) {
    uint32_t i, n = 0;
    if (g_track.slots == NULL) return 0;
    pthread_mutex_lock(&g_track.lock);
    for (i = 0; i < g_track.capacity; i++) {
        struct track_entry *e = &g_track.slots[i];
        if (atomic_load_explicit(&e->method, memory_order_acquire) != 0 &&
            atomic_load_explicit(&e->state, memory_order_acquire) == 1u) {
            atomic_store_explicit(&e->state, 0u, memory_order_relaxed);
            n++;
        }
    }
    atomic_fetch_add_explicit(&g_stopped_probes, n, memory_order_relaxed);
    pthread_mutex_unlock(&g_track.lock);
    return (uint16_t)n;
}

/* ───────────────── 业务线程侧：记录产出 ───────────────── */

static __thread thread_ctx_t *t_ctx;

/* ctx 只在 owning 线程上分配与改；链表加锁只为 stop 时能数出 staged 上界 */
static thread_ctx_t *ctx_for_current(void) {
    thread_ctx_t *ctx = t_ctx;
    uint64_t id;
    if (ctx != NULL) return ctx;
    ctx = (thread_ctx_t *)calloc(1, sizeof(thread_ctx_t));
    if (ctx == NULL) return NULL;
    pthread_mutex_lock(&g_thread_list_lock);
    id = ++g_next_thread_id; /* 从 1 起：0 会被核心侧按 NoThread 拒收 */
    ctx->id = id;
    ctx->gc_next = g_thread_list;
    g_thread_list = ctx;
    pthread_mutex_unlock(&g_thread_list_lock);
    atomic_fetch_add_explicit(&g_threads_seen, 1ULL, memory_order_relaxed);
    t_ctx = ctx;
    /* calloc 交出的是 0，而 0 与第一条记录的单调时刻相减会立刻判「超时」：第一块只装一条就交接 */
    ctx->last_flush_ns = now_nanos();
    return ctx;
}

/* ctx->cur 交出后置空；只由 owning 线程自己调（block_handoff 就在该线程上跑） */
static void ctx_cur_release(void) {
    if (t_ctx != NULL) t_ctx->cur = NULL;
}

/*
 * 池空的统一处理：丢弃 + 计数 + 给下一条打 RING_WRAPPED（§13.4 COUNT_DROPPED）。
 * 这里也占一个事件序号：让丢失在序号上留下真缺口，核心侧的
 * `Dropped Event Count` 就有 DISCARD 与序号两条独立证据。与之相反，
 * 「没有配对 ENTER 的 EXIT」不占号（它不是一个被丢弃的观测，而是一个从未发生的
 * 调用），只进 dropped_total。
 */
static void account_drop(void) {
    atomic_fetch_add_explicit(&g_dropped, 1ULL, memory_order_relaxed);
    atomic_fetch_add_explicit(&g_overflow, 1ULL, memory_order_relaxed);
    atomic_fetch_add_explicit(&g_assigned, 1ULL, memory_order_relaxed);
    atomic_store_explicit(&g_wrap_pending, 1, memory_order_relaxed);
}

/*
 * 唯一的产记录入口，运行在业务线程上。
 * 失败模式只有一个：块池空 ⇒ 丢弃并计数。回调**不等**任何腾空（BLOCKING_QUEUE_WAIT）。
 */
static void emit(thread_ctx_t *ctx, uint64_t method_id, uint32_t depth, uint16_t kind,
                 uint64_t exception_tag) {
    ev_block_t *b = ctx->cur;
    struct probe_event *ev;
    uint16_t flags = 0;

    if (b != NULL && b->count >= b->capacity) {
        block_handoff(b);
        b = NULL;
    }
    if (b == NULL) {
        b = block_take();
        if (b == NULL) {
            account_drop();
            return;
        }
        ctx->cur = b;
    }
    if (g_coarse_clock) flags |= FLAG_COARSE_CLOCK;
    if (ctx->terminated) flags |= FLAG_THREAD_TERMINATED;
    if (atomic_exchange_explicit(&g_wrap_pending, 0, memory_order_relaxed))
        flags |= FLAG_RING_WRAPPED;
    /*
     * VIRTUAL_THREAD 位保持 0：两臂头文件都没有 IsVirtualThread（已核实），
     * 本 agent 因此无法区分虚拟线程。这件事经 HELLO.build 的 `+vt=na` 披露，
     * 而不是让核心把「位为 0」读成「确认不是虚拟线程」。
     */
    ev = &b->events[b->count];
    memset(ev, 0, sizeof(*ev));
    b->count++;
    atomic_fetch_add_explicit(&g_staged, 1ULL, memory_order_relaxed);
    /*
     * 序号是「受理事件」的发号器，丢弃的事件也一样占号（见 send_hello 上方注释）：
     * 于是环形缓冲溢出在序号上留下真缺口，核心侧即使一条 DISCARD 都没收到也能
     * 判出丢失。两条独立证据比一条强，而代价只是一个 fetch_add。
     */
    atomic_fetch_add_explicit(&g_assigned, 1ULL, memory_order_relaxed);
    ev->method_id = method_id;
    ev->thread_id = ctx->id;
    ev->timestamp_nanos = now_nanos();
    ev->depth = depth;
    ev->kind = kind;
    ev->flags = flags;
    ev->pad = 0;
    put_u64(ev->exception_tag, exception_tag);
    if (b->count >= b->capacity) {
        block_handoff(b);
    } else if (ev->timestamp_nanos - ctx->last_flush_ns >= FLUSH_INTERVAL_NS) {
        /*
         * 未满块但已经超龄：立刻交接，不等下一条。时刻直接复用刚算好的那一个，
         * 业务线程上不额外取时钟、不做格式化、不碰 I/O（§13.5 禁令逐条对齐）。
         */
        ctx->last_flush_ns = ev->timestamp_nanos;
        block_handoff(b);
    }
}

/* ───────────────── JVMTI 回调 ───────────────── */

/*
 * 事件回调的形参表不由我们规定：JVMTI 1.6 起每个事件回调都多出一个 `JNIEnv *`
 * 形参（VMDeath 的第二个参数也是它，而不是早期草案里的 `jthread`）。手上的两臂
 * 已经逐字核对过——Temurin 21.0.13 与 Temurin 8u202 的 `jvmti.h` 里
 * `jvmtiEventMethodEntry` / `MethodExit` / `ThreadStart` / `ThreadEnd` /
 * `ClassLoad` / `VMDeath` **全部**含 `JNIEnv*`，两臂在这一层没有差异。
 *
 * 但这一层仍然是编译期分叉点：函数指针类型不匹配是**编译错误**，强行 cast 过来
 * 就是未定义行为——这与 R-66 要钉的函数表偏移是同一类跨版本陷阱，只是发生在回调
 * 侧。因此形参表不写死，而由 `build.rs` 去读**目标 JDK 自己的 `jvmti.h`**、查出
 * 对应 typedef 里到底有没有 `JNIEnv`，把结论做成宏（偏差 D-200）。“恒为真”必须是
 * 测出来的前提，不能是手上的两臂巧合被当成了普适事实。运行时探测（拿系统属性里的
 * 版本号再分支）不行：它决定的是编译期的函数指针类型，不是行为分支。
 */
#if !defined(JPA_JVMTI_CALLBACK_JNI)
#define JPA_JVMTI_CALLBACK_JNI 0
#endif
#if !defined(JPA_JVMTI_VM_DEATH_JNI)
#define JPA_JVMTI_VM_DEATH_JNI JPA_JVMTI_CALLBACK_JNI
#endif
#if JPA_JVMTI_CALLBACK_JNI
#define JPA_CB_JNI JNIEnv *jni,
#define JPA_CB_JNI_UNUSED (void)jni;
#else
#define JPA_CB_JNI
#define JPA_CB_JNI_UNUSED
#endif
#if JPA_JVMTI_VM_DEATH_JNI
#define JPA_CB_VM_DEATH JNIEnv *death_arg
#define JPA_CB_VM_DEATH_UNUSED (void)death_arg;
#else
#define JPA_CB_VM_DEATH jthread death_arg
#define JPA_CB_VM_DEATH_UNUSED (void)death_arg;
#endif

static void JNICALL on_method_entry(jvmtiEnv *env, JPA_CB_JNI jthread thread, jmethodID method) {
    struct track_entry *e;
    thread_ctx_t *ctx;
    uint32_t depth;
    JPA_CB_JNI_UNUSED
    (void)env;
    (void)thread;
    if (!atomic_load_explicit(&g_active, memory_order_relaxed)) return;
    atomic_fetch_add_explicit(&g_cb_method_entry, 1ULL, memory_order_relaxed);
    /* 探针还没算完：在本线程上补扫一次（有限流，算完就只剩一次 relaxed 读） */
    if (atomic_load_explicit(&g_probes_pending, memory_order_relaxed) > 0) retry_pending();
    e = track_lookup((uint64_t)(uintptr_t)method);
    if (e == NULL) return;
    if (atomic_load_explicit(&e->state, memory_order_relaxed) != 1u) return;
    ctx = ctx_for_current();
    if (ctx == NULL) return;
    depth = ctx->depth;
    emit(ctx, atomic_load_explicit(&e->id, memory_order_relaxed), depth, RECORD_ENTER, 0);
    ctx->depth = depth + 1;
}

/*
 * `MethodExit` 的正式形参表是 `(env, jni, thread, method, was_popped_by_exception, value)`
 * ——没有「异常对象」那一项（已逐字核对两臂头文件）。因此 EXCEPTION 类别直接由
 * `was_popped_by_exception` 判，**不再挂 JVMTI_EVENT_EXCEPTION**：少一类全局事件就少
 * 一次「每一次异常抛出都进回调」的开销，而判定反而更准——抛出点与被抛出的方法
 * 本来就不一定是同一个方法。
 */
static void JNICALL on_method_exit(jvmtiEnv *env, JPA_CB_JNI jthread thread, jmethodID method,
                                   jboolean was_popped_by_exception, jvalue value) {
    struct track_entry *e;
    thread_ctx_t *ctx;
    uint32_t depth;
    uint16_t kind = RECORD_EXIT;
    uint64_t tag = 0;
    JPA_CB_JNI_UNUSED
    (void)env;
    (void)thread;
    (void)value;
    if (!atomic_load_explicit(&g_active, memory_order_relaxed)) return;
    atomic_fetch_add_explicit(&g_cb_method_exit, 1ULL, memory_order_relaxed);
    e = track_lookup((uint64_t)(uintptr_t)method);
    if (e == NULL) return;
    if (atomic_load_explicit(&e->state, memory_order_relaxed) != 1u) return;
    ctx = ctx_for_current();
    if (ctx == NULL) return;
    if (ctx->depth == 0) {
        /*
         * 装载之前就在栈上的帧，会在卸载时交出一个没有配对 ENTER 的 EXIT。
         * 这里不发号、不产出，只计入 dropped_total：写一条 depth=0 的孤立 EXIT 会让
         * 核心侧重建出一棵并不存在的调用树——凭空多结构比少一条事件更坏（§13.4）。
         */
        atomic_fetch_add_explicit(&g_unmatched_exit, 1ULL, memory_order_relaxed);
        atomic_fetch_add_explicit(&g_dropped, 1ULL, memory_order_relaxed);
        return;
    }
    ctx->depth = depth = ctx->depth - 1; /* 与配对的 ENTER 同深 */
    if (was_popped_by_exception) {
        kind = RECORD_EXCEPTION;
        /*
         * exception_tag 用 agent 本地发号，不用异常对象的 identity hash：取 hash 要在
         * 抛出点（可能是 OOM 路径）再调一次 JVMTI，递归与分配风险不值当。关联语义由
         * 「同线程 + 同深度 + 时间相邻」提供，tag 只需在会话内唯一。
         */
        tag = atomic_fetch_add_explicit(&g_exception_seq, 1ULL, memory_order_relaxed) + 1;
    }
    emit(ctx, atomic_load_explicit(&e->id, memory_order_relaxed), depth, kind, tag);
}

static void JNICALL on_thread_start(jvmtiEnv *env, JPA_CB_JNI jthread thread) {
    JPA_CB_JNI_UNUSED
    (void)env;
    (void)thread;
    (void)ctx_for_current();
}

static void JNICALL on_thread_end(jvmtiEnv *env, JPA_CB_JNI jthread thread) {
    JPA_CB_JNI_UNUSED
    (void)env;
    (void)thread;
    /*
     * 不释放 ctx：本线程仍可能交出一个 EXIT，届时要把 THREAD_TERMINATED 打上去
     * （§8.1「线程在退出事件之前终止」正是这一位）。ctx 的生命周期等于 agent 的
     * 生命周期——JVMTI 的 native library 无法安全卸载，这一点写进交付说明。
     */
    if (t_ctx != NULL) {
        t_ctx->terminated = 1;
        /*
         * 线程自己的暂存块只有它能交，而此刻它就是最后一个碰它的线程：
         * 顺手交一次，§15.4「刷新剩余缓冲」就不必靠寿命终点的全量排空（主线程
         * 的 ThreadEnd 正在 VMDeath 之前，这一条是残留不丢的唯一机会）。
         */
        if (t_ctx->cur != NULL) block_handoff(t_ctx->cur);
    }
}

static void JNICALL on_vm_death(jvmtiEnv *env, JPA_CB_VM_DEATH) {
    (void)env;
    JPA_CB_VM_DEATH_UNUSED
    /* 目标正在退出：BYE(TARGET_EXITING) 是核心侧「不得重连」的唯一依据 */
    do_stop(BYE_TARGET_EXITING, CAUSE_UNKNOWN);
}

/* ───────────────── 方法定位（只用两臂都有的 API）───────────────── */

/* 1 = 已装载，0 = 结构性不支持（无 -g），-1 = 方法不存在于该类 */
static int install_method(jmethodID m, uint64_t id) {
    jint lines = 0;
    jvmtiLineNumberEntry *table = NULL;
    jvmtiError err;
    struct track_entry *e;

    /*
     * §Stage 7 第 2 条的硬条件：无 LineNumberTable ⇒ 显式 UNSUPPORTED。
     * 这里真的去读表而不只是问「有没有」：HotSpot 对无 -g 的类返回
     * ABSENT_INFORMATION，对空表返回 NONE + count 0，两者都算不支持。
     */
    err = (*g_env)->GetLineNumberTable(g_env, m, &lines, &table);
    if (err == JVMTI_ERROR_ABSENT_INFORMATION) return 0;
    if (err != JVMTI_ERROR_NONE) {
        if (table != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)table);
        return 0;
    }
    if (lines <= 0) {
        if (table != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)table);
        return 0;
    }
    (*g_env)->Deallocate(g_env, (unsigned char *)table);

    e = track_insert((uint64_t)(uintptr_t)m, id);
    return e == NULL ? 0 : 1;
}

/* 在一个已定位的类上找一个精确签名；1/0 见 install_method，-1 = 该类没有这个方法 */
static int try_class(jclass klass, const char *name, const char *sig, uint64_t id) {
    jmethodID *methods = NULL;
    jint count = 0;
    jint i;
    jint verdict = -1;
    jvmtiError gm_err;
    gm_err = (*g_env)->GetClassMethods(g_env, klass, &count, &methods);
#ifdef JPA_AGENT_DEBUG_SIGS
    fprintf(stderr, "[jpa-agent] try_class gm_err=%d count=%d want=[%s][%s]\n", (int)gm_err,
            (int)count, name, sig);
#endif
    if (gm_err != JVMTI_ERROR_NONE) {
        /*
         * 把「类还没准备」与「真的枚举失败」分开数：前者是预期的、由补扫兼顾的
         * 正常状态，后者才需要人去查。两者都交 -2（= 保持 pending），因为它们在
         * 「本次不能定论」这一结论上是一样的。
         */
        if (gm_err == JVMTI_ERROR_CLASS_NOT_PREPARED) {
            atomic_fetch_add_explicit(&g_class_not_prepared, 1, memory_order_relaxed);
        }
        return -2;
    }
    for (i = 0; i < count; i++) {
        char *nm = NULL;
        char *sg = NULL;
        char *gn = NULL;
        if ((*g_env)->GetMethodName(g_env, methods[i], &nm, &sg, &gn) != JVMTI_ERROR_NONE) {
            continue;
        }
#ifdef JPA_AGENT_DEBUG_SIGS
        fprintf(stderr, "[jpa-agent]   method[%d] = [%s][%s]\n", (int)i, nm ? nm : "(null)",
                sg ? sg : "(null)");
#endif
        if (nm != NULL && sg != NULL && strcmp(nm, name) == 0 && strcmp(sg, sig) == 0) {
            verdict = install_method(methods[i], id);
        }
        if (nm != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)nm);
        if (sg != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)sg);
        if (gn != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)gn);
        if (verdict >= 0) break;
    }
    if (methods != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)methods);
    return verdict;
}

/*
 * 一次性扫描已加载类并把所有待装项能落的都落下来。
 *
 * 为什么不按 spec 各自扫一遗：`GetLoadedClasses` 在真机上会交回几万个 jclass，
 * N 个 spec × 全量扫描会得到 O(N × classes) 次 `GetClassSignature`——那本身
 * 就是一个不能接受的成本。这里只取一次类表，对每个类把待装项比一轮。
 *
 * 同一个类签名可能被多个 class loader 加载（Spring Boot / OSGi 是常态）。本层
 * **为每一个匹配类都装上探针但共用核心侧下发的同一个 id**（偏差 D-199）：
 * 只装第一个会把「另一个 loader 里同样的方法」静默变成没监控到，而 id 已在
 * options 里定死、无法为第二个 loader 再派一个。代价是多 loader 在字典里被
 * 合并为一个方法身份（`ClassIdentity.class_loader_id` 分不开），所以上面多了一个
 * `multi-loader` 计数写进 stderr 披露，而不是假装这个歧义不存在。
 */
static void resolve_all_pending(void) {
    jclass *classes = NULL;
    jint count = 0;
    jint i;
    int k;
    if (g_pending_count == 0) return;
    if ((*g_env)->GetLoadedClasses(g_env, &count, &classes) != JVMTI_ERROR_NONE) return;
    for (i = 0; i < count; i++) {
        char *sig = NULL;
        char *gen = NULL;
        if ((*g_env)->GetClassSignature(g_env, classes[i], &sig, &gen) != JVMTI_ERROR_NONE) {
            if (gen != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)gen);
            continue;
        }
        if (sig != NULL) {
            for (k = 0; k < g_pending_count; k++) {
                struct pending_spec *p = &g_pending[k];
                int verdict;
                if (atomic_load_explicit(&p->used, memory_order_relaxed) == 0) continue;
                if (strcmp(p->class_sig, sig) != 0) continue;
                verdict = try_class(classes[i], p->name, p->sig, p->id);
                if (verdict < 0) continue; /* 这个 loader 上的类没有该方法，继续看下一个 */
                if (verdict == 1) {
                    if (atomic_load_explicit(&p->used, memory_order_relaxed) == 1) {
                        atomic_store_explicit(&p->used, 2, memory_order_relaxed); /* 2 = 已装 */
                        atomic_fetch_add_explicit(&g_probes_tracked, 1, memory_order_relaxed);
                        atomic_fetch_sub_explicit(&g_probes_pending, 1, memory_order_relaxed);
                    } else {
                        atomic_fetch_add_explicit(&g_probes_multi_loader, 1,
                                                  memory_order_relaxed);
                    }
                } else if (atomic_load_explicit(&p->used, memory_order_relaxed) == 1) {
                    atomic_store_explicit(&p->used, 0, memory_order_relaxed);
                    atomic_fetch_add_explicit(&g_probes_unsupported, 1, memory_order_relaxed);
                    atomic_fetch_sub_explicit(&g_probes_pending, 1, memory_order_relaxed);
                }
            }
        }
        if (sig != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)sig);
        if (gen != NULL) (*g_env)->Deallocate(g_env, (unsigned char *)gen);
    }
    (*g_env)->Deallocate(g_env, (unsigned char *)classes);
}

/*
 * 未解算探针的补扫入口，跑在业务线程的方法入口回调上。
 *
 * 为什么是这里：JVMTI 把 ClassLoad 事件发在类**准备**之前，而 `GetClassMethods` 要求
 * 已准备——真机对 `TraceTarget` 拿到的就是 error 22，于是探针永远停在 pending（本轮
 * 实测）。类只要有方法在执行就必然已准备完成，所以方法入口回调是两臂都有、最早也
 * 最可靠的补扫时机。限流见 `RESOLVE_*`：一次补扫 = 一次 `GetLoadedClasses` 全量扫描，
 * 不能无条件重演（偏差 **D-209**）。
 */
static void retry_pending(void) {
    int64_t now = now_nanos();
    if (now < g_next_resolve_ns) return;
    if (g_resolve_attempts >= RESOLVE_MAX_ATTEMPTS) return;
    g_resolve_attempts++;
    g_next_resolve_ns = now + RESOLVE_RETRY_NS;
    resolve_all_pending();
}

/*
 * CLASS_LOAD 只在下述前提下才有意义：类在装载之后才可能进追踪集。
 * 临界区 = 一次 GetClassSignature + 至多数次 GetClassMethods（每个新类一次），
 * 不违反 LONG_CONTENDED_GLOBAL_LOCK（见文件头七项禁令的对应说明）。
 */
static void JNICALL on_class_load(jvmtiEnv *env, JPA_CB_JNI jthread thread, jclass klass) {
    char *sig = NULL;
    char *gen = NULL;
    int i;
    JPA_CB_JNI_UNUSED
    (void)thread;
    if (!atomic_load_explicit(&g_active, memory_order_relaxed)) return;
    if (g_pending_count == 0) return;
    atomic_fetch_add_explicit(&g_cb_class_load, 1ULL, memory_order_relaxed);
    if ((*env)->GetClassSignature(env, klass, &sig, &gen) != JVMTI_ERROR_NONE) {
        if (gen != NULL) (*env)->Deallocate(env, (unsigned char *)gen);
        return;
    }
    if (sig == NULL) {
        if (gen != NULL) (*env)->Deallocate(env, (unsigned char *)gen);
        return;
    }
    for (i = 0; i < g_pending_count; i++) {
        struct pending_spec *p = &g_pending[i];
        int verdict;
        if (atomic_load_explicit(&p->used, memory_order_relaxed) == 0) continue;
#ifdef JPA_AGENT_DEBUG_SIGS
        if (g_debug_sigs < 400) {
            g_debug_sigs++;
            fprintf(stderr, "[jpa-agent] class_load want=[%s] got=[%s]\n", p->class_sig, sig);
        }
#endif
        if (strcmp(p->class_sig, sig) != 0) continue;
        verdict = try_class(klass, p->name, p->sig, p->id);
        if (verdict < 0) continue; /* 没这个方法，或类还没准备：继续等补扫 */
        if (atomic_load_explicit(&p->used, memory_order_relaxed) == 1) {
            atomic_store_explicit(&p->used, 2, memory_order_relaxed);
            atomic_fetch_sub_explicit(&g_probes_pending, 1, memory_order_relaxed);
            atomic_fetch_add_explicit(&g_probes_tracked, verdict == 1 ? 1 : 0,
                                      memory_order_relaxed);
            atomic_fetch_add_explicit(&g_probes_unsupported, verdict == 1 ? 0 : 1,
                                      memory_order_relaxed);
        } else {
            atomic_fetch_add_explicit(&g_probes_multi_loader, 1, memory_order_relaxed);
        }
    }
    (*env)->Deallocate(env, (unsigned char *)sig);
    if (gen != NULL) (*env)->Deallocate(env, (unsigned char *)gen);
}

/* ───────────────── flusher / reader（agent 自有线程，I/O 只在这里）───────────────── */

static void *flusher_run(void *arg) {
    uint8_t frame[FRAME_HEADER_BYTES + BATCH_HEADER_BYTES +
                  BATCH_MAX_RECORDS * EVENT_RECORD_BYTES];
    int64_t last_discard_report;
    (void)arg;
    pthread_detach(pthread_self()); /* 自己 detach：退出后由系统回收，无需也没人 join */
    last_discard_report = now_nanos();
    for (;;) {
        ev_block_t *stack;
        if (atomic_load_explicit(&g_stop_state, memory_order_relaxed)) break;
        stack = block_steal_all();
        if (stack == NULL) {
            struct timespec deadline;
            pthread_mutex_lock(&g_buf.lock);
            if (g_buf.ready == NULL && !atomic_load_explicit(&g_stop_state, memory_order_relaxed)) {
                clock_gettime(CLOCK_REALTIME, &deadline);
                deadline.tv_nsec += 2 * 1000000L;
                if (deadline.tv_nsec >= 1000000000L) {
                    deadline.tv_sec++;
                    deadline.tv_nsec -= 1000000000L;
                }
                pthread_cond_timedwait(&g_work, &g_buf.lock, &deadline);
            }
            pthread_mutex_unlock(&g_buf.lock);
        }
        /* 交接序 == 发送序（见 block_handoff 的 FIFO 裁定）：同线程严格有序，跨线程顺序不保证（已披露） */
        while (stack != NULL) {
            ev_block_t *block = stack;
            uint32_t total = block->count;
            uint32_t base = 0;
            stack = block->next;
            while (base < total) {
                uint32_t n;
                uint32_t i;
                size_t at;
                if (atomic_load_explicit(&g_stop_state, memory_order_relaxed)) {
                    atomic_fetch_add_explicit(&g_dropped, (unsigned long long)(total - base),
                                             memory_order_relaxed);
                    break;
                }
                if (atomic_load_explicit(&g_paused, memory_order_relaxed)) {
                    /* 暂停：数据留在手里，等恢复；核心侧的背压语义就是不丢优先慢 */
                    usleep(2000);
                    continue;
                }
                n = total - base;
                if (n > BATCH_MAX_RECORDS) n = BATCH_MAX_RECORDS;
                at = FRAME_HEADER_BYTES;
                put_u64(frame + at,
                        atomic_load_explicit(&g_flushed, memory_order_relaxed) + 1);
                put_u16(frame + at + 8, (uint16_t)n);
                at += BATCH_HEADER_BYTES;
                for (i = 0; i < n; i++) {
                    memcpy(frame + at + (size_t)i * EVENT_RECORD_BYTES,
                           &block->events[base + i], EVENT_RECORD_BYTES);
                }
                memcpy(frame, FRAME_MAGIC, sizeof(FRAME_MAGIC));
                frame[4] = KIND_BATCH;
                put_u32(frame + 5, (uint32_t)(BATCH_HEADER_BYTES + n * EVENT_RECORD_BYTES));
                if (!write_full(g_sock, frame,
                                FRAME_HEADER_BYTES + BATCH_HEADER_BYTES +
                                    (size_t)n * EVENT_RECORD_BYTES)) {
                    atomic_fetch_add_explicit(&g_dropped, (unsigned long long)(total - base),
                                             memory_order_relaxed);
                    atomic_store_explicit(&g_wrap_pending, 1, memory_order_relaxed);
                    base = total;
                    break;
                }
                atomic_fetch_add_explicit(&g_flushed, (unsigned long long)n,
                                         memory_order_relaxed);
                base += n;
            }
            block_recycle(block, total);
        }
        if (now_nanos() - last_discard_report >= 200000000LL) {
            last_discard_report = now_nanos();
            /* 只在计数真的动过时发：一条都没有丢就不制造帧 */
            if (atomic_load_explicit(&g_dropped, memory_order_relaxed) > 0 ||
                atomic_load_explicit(&g_staged, memory_order_relaxed) > 0) {
                if (!send_discard()) return NULL;
            }
        }
    }
    return NULL;
}

/* 线程出口统一走 wrapper：正文返回后把存活计数清零，do_stop 的等待才有终态 */
static void *flusher_main(void *arg) {
    void *rc = flusher_run(arg);
    atomic_store_explicit(&g_flusher_live, 0, memory_order_release);
    return rc;
}

static void *reader_run(void *arg) {
    uint8_t head[FRAME_HEADER_BYTES];
    uint8_t payload[32];
    (void)arg;
    pthread_detach(pthread_self()); /* 同上：do_stop 只等计数，不 join 句柄 */
    for (;;) {
        uint32_t len;
        uint8_t kind;
        if (atomic_load_explicit(&g_stop_state, memory_order_relaxed)) break;
        if (!read_full(g_sock, head, FRAME_HEADER_BYTES)) break;
        if (memcmp(head, FRAME_MAGIC, sizeof(FRAME_MAGIC)) != 0) break;
        kind = head[4];
        len = le_u32(head + 5);
        if (len > sizeof(payload)) break; /* 控制面载荷不可能这么长 ⇒ 对端不是我们的人 */
        if (len > 0 && !read_full(g_sock, payload, len)) break;
        if (kind == CTL_PAUSE) {
            atomic_store_explicit(&g_paused, 1, memory_order_relaxed);
        } else if (kind == CTL_RESUME) {
            atomic_store_explicit(&g_paused, 0, memory_order_relaxed);
            pthread_cond_signal(&g_work);
        } else if (kind == CTL_STOP) {
            /*
             * len 1 = 全局停止；len 9 = 只停一个 id（`CtlCommand::StopProbe`）。
             * 偏差 D-198：§19.4 的帧表没有单探针停止载荷，而 §19.3 的
             * `ProbeController::stop(probe_id)` 是逐探针的——只扩载荷不新造入站
             * 类别，这样「agent 能反向控制核心」的风险面保持为零。
             */
            if (len >= 9) {
                if (track_stop_id(le_u64(payload + 1)) == 0) {
                    /* 停了一个不存在的 id：不是错误，但必须让核心侧数得出来 */
                    atomic_store_explicit(&g_wrap_pending, 1, memory_order_relaxed);
                }
                (void)send_discard();
            } else {
                /* caller_is_reader=1：本线程正在跑 do_stop，不能等自己退出 */
                do_stop_ex(BYE_STOPPED, len >= 1 ? payload[0] : CAUSE_UNKNOWN, 1);
                break;
            }
        } else if (kind == CTL_CANCEL) {
            if (len >= INSTANCE_BYTES) {
                uint64_t before = atomic_load_explicit(&g_flushed, memory_order_relaxed);
                uint16_t stopped;
                uint64_t drained;
                atomic_store_explicit(&g_active, 0, memory_order_release);
                stopped = track_stop_all();
                /* 取消不等于丢弃：已受理的记录要先排空（§19.4 任务取消） */
                drain_until_empty();
                drained = atomic_load_explicit(&g_flushed, memory_order_relaxed) - before;
                (void)send_cancel_ack(payload, stopped, drained);
            }
        } else {
            break; /* 未知类别：立刻断开，不解释后续字节 */
        }
    }
    return NULL;
}

static void *reader_main(void *arg) {
    void *rc = reader_run(arg);
    atomic_store_explicit(&g_reader_live, 0, memory_order_release);
    return rc;
}

/* ───────────────── stop 幂等（计划点名的第三件事）───────────────── */

/*
 * 唯一的判据是那一次 CAS：第二次 stop 不再发第二条 BYE、不再关一次 fd、
 * 不再改一次事件模式。「超时 + 用户取消 + 安全停止」同时命中时若各写一条 BYE，
 * 核心侧就会数出三个不存在的结束时刻，§17.5 的停止实验当场失去意义。
 */
/*
 * 探针解算账目的唯一出口。为什么要在两个时刻各打一次（偏差 **D-207**）：`-agentpath:`
 * 预装载时本函数跑在 `Agent_OnLoad` 里，目标主类还没加载，`pending` 必然是满值——
 * 只打一次会让读者把「装载时刻」当成「最终结果」，而 E2 臂（无 `-g`）的判据
 * 恰恰落在 `unsupported` 上。停止时再打一次，两个时刻各自有名。
 */
static void log_probe_account(const char *phase) {
    fprintf(stderr,
            "[jpa-agent] phase=%s build=%s requested=%d tracked=%d unsupported=%d pending=%d "
            "multi-loader=%d ring=%u cbs_class_load=%llu cbs_entry=%llu cbs_exit=%llu "
            "mode_fail=%d last_mode_err=%d not_ready=%d resolve_retries=%d\n",
            phase, JPA_AGENT_BUILD, g_probes_requested,
            atomic_load_explicit(&g_probes_tracked, memory_order_relaxed),
            atomic_load_explicit(&g_probes_unsupported, memory_order_relaxed),
            atomic_load_explicit(&g_probes_pending, memory_order_relaxed),
            atomic_load_explicit(&g_probes_multi_loader, memory_order_relaxed), g_ring_events,
            atomic_load_explicit(&g_cb_class_load, memory_order_relaxed),
            atomic_load_explicit(&g_cb_method_entry, memory_order_relaxed),
            atomic_load_explicit(&g_cb_method_exit, memory_order_relaxed), g_mode_failures,
            (int)g_last_mode_error,
            atomic_load_explicit(&g_class_not_prepared, memory_order_relaxed),
            g_resolve_attempts);
}

static void do_stop(uint8_t bye_reason, uint8_t cause) {
    do_stop_ex(bye_reason, cause, 0);
}

static void do_stop_ex(uint8_t bye_reason, uint8_t cause, int caller_is_reader) {
    int expected = 0;
    (void)cause;
    if (!atomic_compare_exchange_strong_explicit(&g_stop_state, &expected, 1,
                                                memory_order_acq_rel, memory_order_acquire)) {
        return;
    }
    atomic_store_explicit(&g_active, 0, memory_order_release);
    enable_events(0);
    if (g_sock >= 0) {
        /* 事件模式已关 ⇒ 计数不会再动，此刻的账才是终账（见 log_probe_account 的 D-207） */
        log_probe_account("final");
        drain_until_empty();
        (void)send_bye(bye_reason);
    }
    /*
     * 交接：唤醒 + 有界等待存活计数，绝不 pthread_join（见 g_flusher_live 处的 D-211）。
     * 等不满就把残差打进 stderr，让复测侧数得出来「还有几个线程没收干净」，
     * 而不是假装已经拆干净。
     */
    pthread_cond_broadcast(&g_work);
    {
        long waited_us = 0;
        int live = 1;
        while (waited_us < (long)THREAD_EXIT_WAIT_MS * 1000) {
            live = atomic_load_explicit(&g_flusher_live, memory_order_acquire) +
                   (caller_is_reader ? 0
                                     : atomic_load_explicit(&g_reader_live, memory_order_acquire));
            if (live == 0) break;
            usleep(2000);
            waited_us += 2000;
        }
        fprintf(stderr, "[jpa-agent] stop_wait_us=%ld threads_live=%d caller_is_reader=%d\n",
                waited_us, live, caller_is_reader);
    }
    if (g_sock >= 0) {
        close(g_sock);
        g_sock = -1;
    }
}

static void drain_until_empty(void) {
    int64_t deadline = now_nanos() + (int64_t)DRAIN_WAIT_MS * 1000000LL;
    while (atomic_load_explicit(&g_queued, memory_order_relaxed) > 0 &&
           now_nanos() < deadline) {
        usleep(2000);
    }
    /* 暂存块里剩下的只在 owning 线程手上，够不到就如实计入丢弃，不假装已交付 */
    {
        uint64_t staged = atomic_load_explicit(&g_staged, memory_order_relaxed);
        if (staged > 0) {
            atomic_fetch_sub_explicit(&g_staged, staged, memory_order_relaxed);
            atomic_fetch_add_explicit(&g_dropped, staged, memory_order_relaxed);
        }
    }
}

/* ───────────────── options 解析 ───────────────── */

static int hex_nibble(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

/* UUID 的 36 字符规范形 → 16 字节，字节序与 `Uuid::as_bytes()` 同 */
static int parse_uuid(const char *s, uint8_t *out) {
    int i;
    int nib = 0;
    if (strlen(s) != 36) return 0;
    memset(out, 0, INSTANCE_BYTES);
    for (i = 0; i < 36; i++) {
        char c = s[i];
        int v;
        if (i == 8 || i == 13 || i == 18 || i == 23) {
            if (c != '-') return 0;
            continue;
        }
        v = hex_nibble(c);
        if (v < 0) return 0;
        if (nib & 1)
            out[nib >> 1] = (uint8_t)(out[nib >> 1] | (uint8_t)v);
        else
            out[nib >> 1] = (uint8_t)(v << 4);
        nib++;
    }
    return nib == 32;
}

static int parse_token(const char *s, uint8_t *out) {
    size_t len = strlen(s);
    size_t i;
    if (len != (size_t)TOKEN_BYTES * 2) return 0;
    for (i = 0; i < (size_t)TOKEN_BYTES; i++) {
        int hi = hex_nibble(s[i * 2]);
        int lo = hex_nibble(s[i * 2 + 1]);
        if (hi < 0 || lo < 0) return 0;
        out[i] = (uint8_t)((hi << 4) | lo);
    }
    return 1;
}

/*
 * 只允许回环。§JPA-05-007 生产环境安全控制要求诊断通道不出机器；这里刻意
 * 不调 getaddrinfo——一次域名解析既是个网络请求（能把「本机」变成任意外部主机），
 * 又让 options 里的字符串决定连接目标，等于给注入面开门。
 */
static int host_is_loopback(const char *host) {
    struct in_addr addr;
    if (strcmp(host, "127.0.0.1") == 0) return 1;
    if (strcmp(host, "localhost") == 0) return 1;
    if (strchr(host, ':') != NULL) {
        /* IPv6 只认 ::1，并且同样不做名字解析 */
        struct in6_addr a6;
        if (inet_pton(AF_INET6, host, &a6) == 1) return in6addr_is_loopback(&a6);
        return 0;
    }
    if (inet_pton(AF_INET, host, &addr) != 1) return 0;
    return (ntohl(addr.s_addr) & 0xff000000u) == 0x7f000000u;
}

static int in6addr_is_loopback(const struct in6_addr *a) {
    int i;
    for (i = 0; i < 15; i++)
        if (a->s6_addr[i] != 0) return 0;
    return a->s6_addr[15] == 1;
}

/* 取一个 `key=value` 项的值（不拷贝到全局，交给调用方限定长度后再 snprintf） */
static int parse_probe_spec(const char *value, char *cls, size_t cls_n, char *name, size_t name_n,
                            char *sig, size_t sig_n, uint64_t *id) {
    const char *fields[4];
    size_t sizes[4];
    int k = 0;
    const char *start = value;
    const char *q = value;
    char idbuf[24];
    char *end = NULL;
    unsigned long long v;

    for (;;) {
        if (*q == '|' || *q == '\0') {
            if (k >= 4) return 0;
            fields[k] = start;
            sizes[k] = (size_t)(q - start);
            k++;
            if (*q == '\0') break;
            start = q + 1;
        }
        q++;
    }
    if (k != 4) return 0;
    if (sizes[0] == 0 || sizes[0] >= sizeof(idbuf)) return 0;
    memcpy(idbuf, fields[0], sizes[0]);
    idbuf[sizes[0]] = '\0';
    v = strtoull(idbuf, &end, 10);
    if (end == NULL || *end != '\0' || v == 0) return 0; /* 0 是字典与追踪表共同的哨兵 */
    *id = v;
    if (sizes[1] == 0 || sizes[1] >= cls_n) return 0;
    memcpy(cls, fields[1], sizes[1]);
    cls[sizes[1]] = '\0';
    if (sizes[2] == 0 || sizes[2] >= name_n) return 0;
    memcpy(name, fields[2], sizes[2]);
    name[sizes[2]] = '\0';
    if (sizes[3] == 0 || sizes[3] >= sig_n) return 0;
    memcpy(sig, fields[3], sizes[3]);
    sig[sizes[3]] = '\0';
    /* 分隔符裁定：`,` 分项目、`|` 分字段。类签名/方法名/描述符都不可能含这两个字符，
     * 而描述符一定含 `;` 与 `(` `)` ⇒ 不能用它们做分隔符（已按 JVMS §4.3.2 核对）。 */
    if (strchr(name, ',') != NULL || strchr(sig, ',') != NULL) return 0;
    return 1;
}

/* options：host=..,port=..,token=<64hex>,instance=<uuid>,ring=<events>,probe=<id>|<cls>|<name>|<sig> */
static int parse_options(const char *options) {
    const char *p = options;
    if (options == NULL || *options == '\0') return 0;
    g_host[0] = '\0';
    while (*p != '\0') {
        const char *eq = strchr(p, '=');
        const char *comma = strchr(p, ',');
        const char *value;
        size_t key_len;
        size_t vlen;
        char key[16];
        char buf[1600];
        if (eq == NULL) return 0;
        if (comma != NULL && comma < eq) return 0; /* 没有值的裸项：拼错就拒，不当空值 */
        key_len = (size_t)(eq - p);
        if (key_len == 0 || key_len >= sizeof(key)) return 0;
        memcpy(key, p, key_len);
        key[key_len] = '\0';
        value = eq + 1;
        vlen = (comma != NULL) ? (size_t)(comma - value) : strlen(value);
        if (vlen == 0 || vlen >= sizeof(buf)) return 0;
        memcpy(buf, value, vlen);
        buf[vlen] = '\0';

        if (strcmp(key, "host") == 0) {
            if (vlen >= sizeof(g_host)) return 0;
            memcpy(g_host, buf, vlen + 1);
        } else if (strcmp(key, "port") == 0) {
            char *end = NULL;
            unsigned long v = strtoul(buf, &end, 10);
            if (end == NULL || *end != '\0' || v == 0 || v > 65535) return 0;
            g_port = (int)v;
        } else if (strcmp(key, "token") == 0) {
            if (!parse_token(buf, g_token)) return 0;
        } else if (strcmp(key, "instance") == 0) {
            if (!parse_uuid(buf, g_instance)) return 0;
        } else if (strcmp(key, "ring") == 0) {
            char *end = NULL;
            unsigned long v = strtoul(buf, &end, 10);
            if (end == NULL || *end != '\0') return 0;
            if (v < BLOCK_EVENTS || v > RING_EVENTS_MAX) return 0; /* 超限即拒不夹取 */
            g_ring_events = (uint32_t)v;
        } else if (strcmp(key, "probe") == 0) {
            char cls[CLASS_SIG_MAX];
            char name[METHOD_NAME_MAX];
            char sig[METHOD_SIG_MAX];
            uint64_t id = 0;
            size_t cls_len;
            if (g_probes_requested >= PROBE_MAX) return 0;
            if (!parse_probe_spec(buf, cls, sizeof(cls), name, sizeof(name), sig, sizeof(sig), &id))
                return 0;
            /*
             * 接受内部名形状（com/foo/Bar）并统一成 JVMTI 类签名形状（Lcom/foo/Bar;）。
             * 先算长度再写，否则恰好在 251–255 字节的类名会撞穿缓冲区——那是一个
             * 只在超长类名上才会出现的内存写破坏，靠用例而非靠运气钉住。
             */
            cls_len = strlen(cls);
            if (cls_len == 0 || cls[0] != 'L' || cls[cls_len - 1] != ';') {
                if (cls_len + 3 > sizeof(cls)) return 0;
                memmove(cls + 1, cls, cls_len + 1);
                cls[0] = 'L';
                cls[cls_len + 1] = ';';
                cls[cls_len + 2] = '\0';
            }
            if (g_pending_count >= PROBE_MAX) return 0;
            {
                struct pending_spec *sp = &g_pending[g_pending_count++];
                atomic_store_explicit(&sp->used, 1, memory_order_relaxed);
                sp->id = id;
                memcpy(sp->class_sig, cls, strlen(cls) + 1);
                memcpy(sp->name, name, strlen(name) + 1);
                memcpy(sp->sig, sig, strlen(sig) + 1);
            }
            g_probes_requested++;
        } else {
            /* 未知键一律拒：静默忽略会把「参数写错了」变成「用默认值跑起来了」 */
            return 0;
        }
        if (comma == NULL) break;
        p = comma + 1;
    }
    if (g_host[0] == '\0' || !host_is_loopback(g_host)) return 0;
    /* 定案之后把唯一的别名归一成数字地址：connect 面不再解名 */
    if (strcmp(g_host, "localhost") == 0) {
        memcpy(g_host, "127.0.0.1", 10);
    }
    if (g_port == 0) return 0;
    if (g_probes_requested == 0) return 0;
    /* token 全零 = 没下发密钥：一个没有认证的通道不是一个可交付的通道 */
    {
        int i;
        int zero = 1;
        for (i = 0; i < TOKEN_BYTES; i++)
            if (g_token[i] != 0) zero = 0;
        if (zero) return 0;
    }
    return 1;
}

/* ───────────────── 连接与装载 ───────────────── */

static int connect_core(void) {
    struct sockaddr_in6 sa6;
    struct sockaddr_in sa;
    const struct sockaddr *name;
    socklen_t name_len;
    int fd;
    int one = 1;
    int flags;

    memset(&sa6, 0, sizeof(sa6));
    memset(&sa, 0, sizeof(sa));
    if (strchr(g_host, ':') != NULL) {
        sa6.sin6_family = AF_INET6;
        sa6.sin6_port = htons((uint16_t)g_port);
        if (inet_pton(AF_INET6, g_host, &sa6.sin6_addr) != 1) return -1;
        name = (const struct sockaddr *)&sa6;
        name_len = sizeof(sa6);
    } else {
        sa.sin_family = AF_INET;
        sa.sin_port = htons((uint16_t)g_port);
        if (inet_pton(AF_INET, g_host, &sa.sin_addr) != 1) return -1;
        name = (const struct sockaddr *)&sa;
        name_len = sizeof(sa);
    }
    fd = socket(name->sa_family, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    {
        struct timeval tv;
        tv.tv_sec = IO_TIMEOUT_MS / 1000;
        tv.tv_usec = (IO_TIMEOUT_MS % 1000) * 1000;
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    }
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0) fcntl(fd, F_SETFL, flags | O_NONBLOCK);
    /* 非阻塞 connect + poll：attach 线程不能无上限地挂在 SYN 上 */
    if (connect(fd, name, name_len) != 0) {
        int err = errno;
        struct pollfd pf;
        if (err != EINPROGRESS) {
            close(fd);
            return -1;
        }
        pf.fd = fd;
        pf.events = POLLOUT;
        pf.revents = 0;
        if (poll(&pf, 1, CONNECT_TIMEOUT_MS) <= 0) {
            close(fd);
            return -1;
        }
        {
            int soerr = 0;
            socklen_t len = sizeof(soerr);
            if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &soerr, &len) != 0 || soerr != 0) {
                close(fd);
                return -1;
            }
        }
    }
    if (flags >= 0) fcntl(fd, F_SETFL, flags);
    return fd;
}

static void enable_events(int on) {
    jvmtiEventMode mode = on ? JVMTI_ENABLE : JVMTI_DISABLE;
    static const jvmtiEvent kinds[] = {
        JVMTI_EVENT_METHOD_ENTRY, JVMTI_EVENT_METHOD_EXIT, JVMTI_EVENT_CLASS_LOAD,
        JVMTI_EVENT_THREAD_START, JVMTI_EVENT_THREAD_END,   JVMTI_EVENT_VM_DEATH,
    };
    size_t i;
    if (g_env == NULL) return;
    for (i = 0; i < sizeof(kinds) / sizeof(kinds[0]); i++) {
        jvmtiError err = (*g_env)->SetEventNotificationMode(g_env, mode, kinds[i], NULL);
        if (err != JVMTI_ERROR_NONE) {
            g_mode_failures++;
            g_last_mode_error = err;
        }
    }
}

static jvmtiError attach_impl(const char *options) {
    jvmtiEventCallbacks cbs;
    jvmtiCapabilities caps;

    if (!parse_options(options)) {
        fprintf(stderr, "[jpa-agent] options 非法，已拒绝装载: %s\n", options ? options : "(null)");
        return JVMTI_ERROR_ILLEGAL_ARGUMENT;
    }
    if ((*g_vm)->GetEnv(g_vm, (void **)&g_env, JVMTI_VERSION_1_2) != JNI_OK || g_env == NULL) {
        return JVMTI_ERROR_UNSUPPORTED_VERSION;
    }
    memset(&caps, 0, sizeof(caps));
    caps.can_generate_method_entry_events = 1;
    caps.can_generate_method_exit_events = 1;
    /* GetLineNumberTable 需要这一位；拿不到就产不出 UNSUPPORTED 判定，只能拒装载 */
    caps.can_get_line_numbers = 1;
    if ((*g_env)->AddCapabilities(g_env, &caps) != JVMTI_ERROR_NONE) {
        fprintf(stderr, "[jpa-agent] AddCapabilities 失败：目标 JVM 不允许方法事件采集\n");
        return JVMTI_ERROR_NOT_AVAILABLE;
    }
    if (!track_init((uint32_t)PROBE_MAX * 2u)) return JVMTI_ERROR_OUT_OF_MEMORY;
    if (!buffer_init(g_ring_events)) return JVMTI_ERROR_OUT_OF_MEMORY;

    memset(&cbs, 0, sizeof(cbs));
    cbs.MethodEntry = &on_method_entry;
    cbs.MethodExit = &on_method_exit;
    cbs.ThreadStart = &on_thread_start;
    cbs.ThreadEnd = &on_thread_end;
    cbs.ClassLoad = &on_class_load;
    cbs.VMDeath = &on_vm_death;
    if ((*g_env)->SetEventCallbacks(g_env, &cbs, (jint)sizeof(cbs)) != JVMTI_ERROR_NONE) {
        return JVMTI_ERROR_WRONG_PHASE;
    }

    g_sock = connect_core();
    if (g_sock < 0) {
        fprintf(stderr, "[jpa-agent] 连接核心侧 %s:%d 失败: %s\n", g_host, g_port,
                strerror(errno));
        return JVMTI_ERROR_INTERNAL;
    }
    atomic_store_explicit(&g_active, 1, memory_order_release);
    enable_events(1);

    /* 先扫已加载类，剩下的挂到 CLASS_LOAD 上等（类没加载不是失败，必须被披露） */
    atomic_store_explicit(&g_probes_pending, g_probes_requested, memory_order_relaxed);
    resolve_all_pending();

    if (!send_hello()) {
        enable_events(0);
        atomic_store_explicit(&g_active, 0, memory_order_relaxed);
        close(g_sock);
        g_sock = -1;
        return JVMTI_ERROR_INTERNAL;
    }
    /* 先置计数再建线程：秒退的线程不能把 0 覆盖成 1；线程自己 detach，这里不碰句柄 */
    atomic_store_explicit(&g_flusher_live, 1, memory_order_relaxed);
    if (pthread_create(&g_flusher, NULL, flusher_main, NULL) != 0) {
        atomic_store_explicit(&g_flusher_live, 0, memory_order_relaxed);
        goto thread_fail;
    }
    atomic_store_explicit(&g_reader_live, 1, memory_order_relaxed);
    if (pthread_create(&g_reader, NULL, reader_main, NULL) != 0) {
        atomic_store_explicit(&g_reader_live, 0, memory_order_relaxed);
        goto thread_fail;
    }

    if (atomic_load_explicit(&g_probes_tracked, memory_order_relaxed) == 0 &&
        atomic_load_explicit(&g_probes_pending, memory_order_relaxed) == 0) {
        /*
         * 一个都没装成且没有待装 ⇒ 结构性不支持。回报走 Attach 应答通道
         * （偏差 D-195：§19.4 的入站帧表没有「装载结果」这一帧，而
         * `Agent_OnAttach` 的返回码会变成 Attach 应答里的 `ERR <reason>`，
         * 这是唯一既有的同步出口）。
         */
        fprintf(stderr, "[jpa-agent] %d 个探针全部无 -g/LineNumberTable，判 UNSUPPORTED\n",
                g_probes_requested);
        log_probe_account("load");
        return JVMTI_ERROR_ABSENT_INFORMATION;
    }
    log_probe_account("load");
    return JVMTI_ERROR_NONE;

thread_fail:
    enable_events(0);
    atomic_store_explicit(&g_active, 0, memory_order_relaxed);
    do_stop(BYE_DETACHED, CAUSE_INTERNAL_FAULT);
    return JVMTI_ERROR_INTERNAL;
}

/* ───────────────── 入口（内部名，导出由 lib.rs 转发，见 D-201）───────────────── */

/*
 * 入口（偏差 **D-201**）：本文件定义的是 `jpa_agent_on_*` 三个**内部名**，JVM 要求的
 * `Agent_OnAttach` / `Agent_OnLoad` / `Agent_OnUnload` 由 `src/lib.rs` 的
 * `#[no_mangle] pub extern "C"` 转发。不在 C 侧直接命名 JVM 要求的符号，是因为
 * rustc 给 cdylib 传的是 **`-Wl,-exported_symbols_list`**（实测 linker 命令行）：不在
 * 该表里的符号一律变成非外部，再叠加 `-Wl,-dead_strip`，整个归档被剔干净——
 * 产物是一个 `__text` 为 0、导出表为空的 dylib。JVM 侧表现为
 * 「loadAgent 报 `onattach()=0:103`」，而 `nm -gU` 只能看到「no symbols」，完全指不到
 * 「导出被 rustc 接管」这个根因。转发层同时把这一层规约固定成一个可测的位置。
 */

JNIEXPORT jint JNICALL jpa_agent_on_attach(JavaVM *vm, char *options, void *reserved) {
    (void)reserved;
    g_vm = vm;
    return (jint)attach_impl((const char *)options);
}

/*
 * 静态 `-agentlib:` 形态共用同一份实现。port 只有在核心侧起来之后才知道，
 * 所以这条入口只服务于「先起 agent 再连核心」的手工排障，不在 P7 交付路径上
 * （计划里装载形态是 attach 侧按文件路径 loadAgent，见 lib.rs 头注释第 1 条）。
 */
JNIEXPORT jint JNICALL jpa_agent_on_load(JavaVM *vm, char *options, void *reserved) {
    return jpa_agent_on_attach(vm, options, reserved);
}

JNIEXPORT void JNICALL jpa_agent_on_unload(JavaVM *vm) {
    (void)vm;
    do_stop(BYE_DETACHED, CAUSE_UNKNOWN);
}
