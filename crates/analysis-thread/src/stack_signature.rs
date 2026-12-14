//! 栈顶分桶、组件指纹与栈模式观测（**M1**，JPA-01-006 §10 Thread Dump 与调用栈分析）。
//!
//! ## 这一层只排布「看见了什么」
//!
//! 现场做的那件事——把 300 条线程的栈按「栈顶在等什么」分桶、把栈里出现的中间件按
//! 组件归堆、再挑出「事务边界帧与 socket 帧同栈」的线程——此前只能靠一次性脚本
//! 现拼。本模块把那三件事变成产品能力，同时守住两条线：
//!
//! | 纪律 | 落点 | 出处 |
//! |---|---|---|
//! | 措辞是「栈模式观测」而不是「反模式」 | [`StackPatternObservation`]，字段名 `co_occurrence` | JPA-04-012 §16.5；出口禁词表 |
//! | 只出共现事实，不出因果与结论 | [`StackPatternObservation::basis`] 是原值描述，无判定词 | JPA-02-006 §3.6 观测/推断分离 |
//! | 认不出就落 `Other`，不猜 | [`classify_stack_top`] 未命中即 [`WaitBucket::Other`] | JPA-04-007 §11 不得凭空归类 |
//!
//! ## 为什么规则表是硬编码前缀而不是正则
//!
//! 可审计性优先：一张 `&[(&str, T)]` 表能被逐行读、能被用例逐条打（见
//! [`WAIT_BUCKET_RULES`] 的自反用例），而正则的行为要读引擎实现才知道。栈帧匹配
//! 全是「包名前缀 / 全限定方法名」这一类**字面量**包含，正则在这里没有额外表达力，
//! 只会让误判变得不可解释。
//!
//! ## 为什么不用 `memchr`
//!
//! 计划提到走 `memchr::memmem`。本 crate 的依赖面被 Cargo.toml 钉死为
//! 「kernel + domain + serde」（架构守护规则 5），为一个亚毫秒级的扫描新增直接
//! 依赖不划算：一次全量扫描是 9 k 帧 × 30 条模式的 [`str::contains`]，实测远低于
//! 同一次解析的开销。口径不变，只是匹配原语用标准库。
//!
//! ## 覆盖边界：事务表只认 Spring，现场实测为何不扩
//!
//! [`TRANSACTION_BOUNDARY_FRAMES`] 只收 Spring 的三个切面实现帧。41 现场那次分析
//! （3control-api 的 287 个线程块）用独立脚本逐帧核对过：
//!
//! - 含 `org.springframework.transaction` 的帧 **0 条**；
//! - 全文件唯一带 `transaction` 的帧是
//!   `com.tongweb.geronimo.transaction.manager.TransactionTimer$CurrentTime.run`。
//!
//! 所以那次报出的「同栈共现 0 条」是真实观测，不是匹配器漏了。反过来把
//! 容器托管 JTA（TongWeb / Geronimo）的包名也收进表里就会误命中那个
//! `TransactionTimer` 线程——它是一条定时线程，栈里根本没有业务事务，却会被
//! 归成「事务边界与远程读写同栈」。**宁可少一个命中，不要多一个假的。**
//!
//! 因此本层的输出必须按下面的方式读：
//!
//! | 看到 | 只能读出 | 读不出 |
//! |---|---|---|
//! | `co_occurrence = true` | 同一条栈里确实躺着两类帧 | 事务正在占用连接 |
//! | 只命中事务边界帧 | 本层认出了切面，栈里没看见 socket 帧 | 没有远程调用（可能已返回） |
//! | 只命中远程读写帧 | 栈里在读写 socket，没认出已知切面帧 | 没有事务（容器/JTA 不在表内） |
//! | 一行都没有 | 这两类帧都没认出来 | 「没问题」 |
//!
//! 补充办法是调用方给的：组件指纹可用
//! [`fingerprint_components_with`] 传额外包前缀，池命名模式可用 CLI 的
//! `--extra-pool-prefix` 现场补——但两者都不改写内置表的判定口径。
//!
//! ## 输入是方法名切片而不是解析层的 `StackFrame`
//!
//! 本 crate **不得**依赖 `parser-*`（同上一条守护）。帧的结构化字段由调用方
//! （`jpa-application`）从 `ThreadBlock.frames` 里取 `method` 传入，本层只认
//! 「自顶向下的方法全名序列」，因此也不关心帧来自 Thread Dump 还是 JFR。

use std::collections::BTreeSet;

/// 栈顶等待桶（JPA-01-006 §10.3 的等待形态清单，未列者落 [`WaitBucket::Other`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WaitBucket {
    /// 阻塞在 socket 读上（`socketRead0` 一类）
    SocketRead,
    /// 阻塞在选择器轮询上（`epollWait` / `kevent0` / `SelectorImpl.select`）
    Selector,
    /// 阻塞在阻塞队列取元素上（`BlockingQueue.take`）
    BlockingQueueTake,
    /// 显式睡眠（`Thread.sleep`）
    ThreadSleep,
    /// 监视器等待（`Object.wait`）
    ObjectWait,
    /// 挂起且栈里找不到更具体的等待原因
    Park,
    /// 认不出（**含栈为空**：没栈不等于不等）
    Other,
}

impl WaitBucket {
    /// 全部取值（用例遍历用，防止加了变体却漏了标签）。
    pub const ALL: [WaitBucket; 7] = [
        WaitBucket::SocketRead,
        WaitBucket::Selector,
        WaitBucket::BlockingQueueTake,
        WaitBucket::ThreadSleep,
        WaitBucket::ObjectWait,
        WaitBucket::Park,
        WaitBucket::Other,
    ];

    /// 机器可读标签（进 JSON）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            WaitBucket::SocketRead => "SOCKET_READ",
            WaitBucket::Selector => "SELECTOR",
            WaitBucket::BlockingQueueTake => "BLOCKING_QUEUE_TAKE",
            WaitBucket::ThreadSleep => "THREAD_SLEEP",
            WaitBucket::ObjectWait => "OBJECT_WAIT",
            WaitBucket::Park => "PARK",
            WaitBucket::Other => "OTHER",
        }
    }

    /// 人读措辞（进摘要表）。**只描述帧在等什么**，不描述「为什么」。
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            WaitBucket::SocketRead => "socket 读帧",
            WaitBucket::Selector => "选择器轮询帧",
            WaitBucket::BlockingQueueTake => "阻塞队列取元素帧",
            WaitBucket::ThreadSleep => "显式睡眠帧",
            WaitBucket::ObjectWait => "监视器等待帧",
            WaitBucket::Park => "挂起帧（栈内未见更具体的等待原因）",
            WaitBucket::Other => "未落入已知等待形态",
        }
    }
}

/// 栈顶规则表：`(帧内子串, 桶)`，**顺序即优先级**，同一帧命中多条时取先者。
///
/// 只收「全限定方法名」级别的字面量，不收裸方法名（`read` / `wait` 这类会撞上
/// 无数业务方法，命中了就等于猜）。
const WAIT_BUCKET_RULES: &[(&str, WaitBucket)] = &[
    (
        "java.net.SocketInputStream.socketRead0",
        WaitBucket::SocketRead,
    ),
    ("java.net.SocketInputStream.read", WaitBucket::SocketRead),
    (
        "java.net.SocketOutputStream.socketWrite0",
        WaitBucket::SocketRead,
    ),
    ("java.net.SocketOutputStream.write", WaitBucket::SocketRead),
    ("sun.nio.ch.SocketDispatcher.read", WaitBucket::SocketRead),
    ("sun.nio.ch.SocketDispatcher.write", WaitBucket::SocketRead),
    (
        "sun.nio.ch.EPollArrayWrapper.epollWait",
        WaitBucket::Selector,
    ),
    ("sun.nio.ch.EPoll.poll", WaitBucket::Selector),
    (
        "sun.nio.ch.KQueueArrayWrapper.kevent0",
        WaitBucket::Selector,
    ),
    ("sun.nio.ch.KQueue.poll", WaitBucket::Selector),
    ("sun.nio.ch.SelectorImpl.select", WaitBucket::Selector),
    (
        "java.util.concurrent.ArrayBlockingQueue.take",
        WaitBucket::BlockingQueueTake,
    ),
    (
        "java.util.concurrent.LinkedBlockingQueue.take",
        WaitBucket::BlockingQueueTake,
    ),
    (
        "java.util.concurrent.LinkedBlockingDeque.takeFirst",
        WaitBucket::BlockingQueueTake,
    ),
    (
        "java.util.concurrent.LinkedBlockingDeque.takeLast",
        WaitBucket::BlockingQueueTake,
    ),
    (
        "java.util.concurrent.ThreadPoolExecutor.getTask",
        WaitBucket::BlockingQueueTake,
    ),
    ("java.lang.Thread.sleep", WaitBucket::ThreadSleep),
    ("java.lang.Object.wait", WaitBucket::ObjectWait),
    ("jdk.internal.misc.Unsafe.park", WaitBucket::Park),
    ("sun.misc.Unsafe.park", WaitBucket::Park),
    (
        "java.util.concurrent.locks.LockSupport.park",
        WaitBucket::Park,
    ),
];

/// 挂起帧的集合：命中它们时**允许**向下再找一层等待原因（见 [`classify_stack_top`]）。
const PARK_FRAMES: &[&str] = &[
    "jdk.internal.misc.Unsafe.park",
    "sun.misc.Unsafe.park",
    "java.util.concurrent.locks.LockSupport.park",
];

/// 单条帧的子串匹配（顺序即优先级）。
fn bucket_of(method: &str) -> Option<WaitBucket> {
    WAIT_BUCKET_RULES
        .iter()
        .find(|(pattern, _)| method.contains(pattern))
        .map(|(_, bucket)| *bucket)
}

/// 栈顶分桶（M1 痛点 5）。
///
/// **先按栈顶帧匹配**；栈顶是 park 系列时向下找第一条能说明等待原因的帧——jstack
/// 里 `BlockingQueue.take` 的栈顶恒是 `Unsafe.park`，只看栈顶会把所有队列等待压成
/// 同一个 `PARK` 桶，那正是现场要解决的问题而不是要保留的现象。向下也找不到时
/// 停在 [`WaitBucket::Park`]，**不猜**成 `Other` 以外的任何桶。
///
/// 空切片（没有栈）落 [`WaitBucket::Other`]：没观测到栈不等于线程没在等
/// （JPA-02-006 §10.4，栈缺失的 ABSENT 护栏在 [`jpa_domain`] 侧同名纪律）。
#[must_use]
pub fn classify_stack_top(methods: &[&str]) -> WaitBucket {
    let Some(top) = methods.first() else {
        return WaitBucket::Other;
    };
    let is_park = PARK_FRAMES.iter().any(|frame| top.contains(frame));
    if !is_park {
        return bucket_of(top).unwrap_or(WaitBucket::Other);
    }
    for method in methods.iter().skip(1) {
        if let Some(bucket) = bucket_of(method) {
            if bucket != WaitBucket::Park {
                return bucket;
            }
        }
    }
    WaitBucket::Park
}

/// 已识别的中间件组件（M1 痛点 6：组件指纹）。
///
/// **不用封闭枚举当白名单**：表里没有的包前缀可以由调用方补，补上的落
/// [`ComponentFingerprint::Other`] 并保留命中的原文标签，因此新增中间件不需要改
/// 本 crate。取值本身也不构成任何评价——它只是一个包名前缀的别名。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ComponentFingerprint {
    /// `com.tongweb.`
    TongWeb,
    /// `cn.com.highgo.` / `com.highgo.`
    HighGo,
    /// `org.apache.ibatis.`
    MyBatis,
    /// `com.zaxxer.hikari.`
    HikariCP,
    /// `io.lettuce.`
    Lettuce,
    /// `com.alibaba.nacos.`
    Nacos,
    /// `okhttp3.`
    OkHttp,
    /// `org.apache.skywalking.`
    SkyWalking,
    /// `com.fasterxml.jackson.`
    Jackson,
    /// 调用方补充规则命中的标签（原文，不做二次解释）
    Other(String),
}

impl ComponentFingerprint {
    /// 报告用的短标签。
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            ComponentFingerprint::TongWeb => "TongWeb",
            ComponentFingerprint::HighGo => "HighGo",
            ComponentFingerprint::MyBatis => "MyBatis",
            ComponentFingerprint::HikariCP => "HikariCP",
            ComponentFingerprint::Lettuce => "Lettuce",
            ComponentFingerprint::Nacos => "Nacos",
            ComponentFingerprint::OkHttp => "OkHttp",
            ComponentFingerprint::SkyWalking => "SkyWalking",
            ComponentFingerprint::Jackson => "Jackson",
            ComponentFingerprint::Other(text) => text,
        }
    }
}

/// 内置组件规则表：`(包前缀, 指纹)`。前缀写到**包名**级别，不写类名，
/// 这样同包内的重构不影响命中；也不会像 `com.alibaba.` 那样宽到把无关组件并进来。
static COMPONENT_RULES: &[(&str, ComponentFingerprint)] = &[
    ("com.tongweb.", ComponentFingerprint::TongWeb),
    ("cn.com.highgo.", ComponentFingerprint::HighGo),
    ("com.highgo.", ComponentFingerprint::HighGo),
    ("org.apache.ibatis.", ComponentFingerprint::MyBatis),
    ("com.zaxxer.hikari.", ComponentFingerprint::HikariCP),
    ("io.lettuce.", ComponentFingerprint::Lettuce),
    ("com.alibaba.nacos.", ComponentFingerprint::Nacos),
    ("okhttp3.", ComponentFingerprint::OkHttp),
    ("org.apache.skywalking.", ComponentFingerprint::SkyWalking),
    ("com.fasterxml.jackson.", ComponentFingerprint::Jackson),
];

/// 组件指纹（M1 痛点 6）：扫一遍方法名，返回命中的组件集合。
///
/// 未命中任何前缀时返回**空集合**而不是 `{Other}`——「没认出来」不是一种组件，
/// 塞一个 `Other` 进集合会让「有 3 个组件」与「一个都不认识」在计数上等价。
///
/// 输出顺序是变体声明序（`Other` 收尾，其内部按标签字典序），与命中顺序无关，
/// 因此同一份 dump 两次运行的 JSON 逐字节相同。
#[must_use]
pub fn fingerprint_components(methods: &[&str]) -> BTreeSet<ComponentFingerprint> {
    fingerprint_components_with(methods, &[])
}

/// 带调用方补充规则的组件指纹。
///
/// `extra` 的每一项是 `(包前缀, 标签)`，命中产出 [`ComponentFingerprint::Other`]。
/// 内置表先匹配：同一前缀两边都写时以内置为准，避免补充项悄悄改写既有标签口径。
#[must_use]
pub fn fingerprint_components_with(
    methods: &[&str],
    extra: &[(&str, &str)],
) -> BTreeSet<ComponentFingerprint> {
    let mut out = BTreeSet::new();
    for method in methods {
        if let Some((_, fingerprint)) = COMPONENT_RULES
            .iter()
            .find(|(prefix, _)| method.starts_with(prefix))
        {
            out.insert(fingerprint.clone());
            continue;
        }
        if let Some((_, label)) = extra.iter().find(|(prefix, _)| method.starts_with(prefix)) {
            out.insert(ComponentFingerprint::Other((*label).to_string()));
        }
    }
    out
}

/// 事务边界帧的字面量清单。
///
/// 注意命中的是**事务切面的实现帧**（Spring 的 interceptor / aspect / template），
/// 而不是 `@Transactional` 注解本身——注解不出现在栈里。这一点必须写进
/// [`StackPatternObservation::basis`]，否则「没命中」会被读成「没有事务」。
const TRANSACTION_BOUNDARY_FRAMES: &[&str] = &[
    "org.springframework.transaction.interceptor.TransactionInterceptor.invoke",
    "org.springframework.transaction.interceptor.TransactionAspectSupport.invokeWithinTransaction",
    "org.springframework.transaction.support.TransactionTemplate.execute",
];

/// 远程 IO 帧的字面量清单（只收 socket 层）。
///
/// JDBC / HTTP 客户端**不在此列**：它们只有走到 socket 帧才算发生了远程读写。
/// 把 `PreparedStatement.execute` 当成远程 IO 就是在替用户下结论。
const REMOTE_IO_FRAMES: &[&str] = &[
    "java.net.SocketInputStream.socketRead0",
    "java.net.SocketInputStream.read",
    "java.net.SocketOutputStream.socketWrite0",
    "java.net.SocketOutputStream.write",
    "sun.nio.ch.SocketDispatcher.read",
    "sun.nio.ch.SocketDispatcher.write",
    "sun.nio.ch.SocketChannelImpl.read",
    "sun.nio.ch.SocketChannelImpl.write",
];

/// 栈模式观测的机器名（**刻意不叫 anti-pattern**：措辞即结论，红线在出口禁词表）。
pub const STACK_PATTERN_TRANSACTION_WITH_REMOTE_IO: &str =
    "transaction_boundary_with_remote_io_frames";

/// 一条栈的模式观测（M1 痛点 7）。
///
/// 三个字段全是**位置事实**：两类帧各在第几帧、是否同栈共现。没有「这会导致连接
/// 占用」一类推断——那句话属于根因层，且需要规范给的闸门（JPA-04-012 §16.5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackPatternObservation {
    /// 模式机器名
    pub pattern: &'static str,
    /// 事务边界帧序号（自顶向下 0 基）；未命中为 `None`
    pub transactional_frame_idx: Option<usize>,
    /// 远程 IO 帧序号；未命中为 `None`
    pub remote_io_frame_idx: Option<usize>,
    /// 两类帧是否同栈共现（事实字段，不是判定）
    pub co_occurrence: bool,
    /// 事实描述：写了命中了什么、没写就是没命中
    pub basis: String,
}

/// 扫描一条栈，产出命中的栈模式观测。
///
/// 只要**任一侧**命中就出一行：只命中事务边界帧时 `co_occurrence` 为 `false`，
/// 这条「看见事务切面但栈里没看见 socket 帧」同样是事实，压掉它就没法解释为什么
/// 共现数是 0。两侧都没命中 ⇒ 空清单（不给没有观测的行占位）。
#[must_use]
pub fn observe_stack_patterns(methods: &[&str]) -> Vec<StackPatternObservation> {
    let transactional = TRANSACTION_BOUNDARY_FRAMES.iter().find_map(|needle| {
        methods
            .iter()
            .position(|method| method.contains(needle))
            .map(|index| (*needle, index))
    });
    let remote = REMOTE_IO_FRAMES.iter().find_map(|needle| {
        methods
            .iter()
            .position(|method| method.contains(needle))
            .map(|index| (*needle, index))
    });
    let (Some(transactional), Some(remote)) = (transactional, remote) else {
        let Some(transactional) = transactional else {
            let Some(remote) = remote else {
                return Vec::new();
            };
            return vec![StackPatternObservation {
                pattern: STACK_PATTERN_TRANSACTION_WITH_REMOTE_IO,
                transactional_frame_idx: None,
                remote_io_frame_idx: Some(remote.1),
                co_occurrence: false,
                basis: format!(
                    "栈内第 {} 帧命中远程读写帧 `{}`；未命中已知事务边界帧（注解不入栈，\
                     未命中只说明本层没认出切面帧）",
                    remote.1, remote.0
                ),
            }];
        };
        return vec![StackPatternObservation {
            pattern: STACK_PATTERN_TRANSACTION_WITH_REMOTE_IO,
            transactional_frame_idx: Some(transactional.1),
            remote_io_frame_idx: None,
            co_occurrence: false,
            basis: format!(
                "栈内第 {} 帧命中事务边界帧 `{}`；栈内未见 socket 层读写帧",
                transactional.1, transactional.0
            ),
        }];
    };
    vec![StackPatternObservation {
        pattern: STACK_PATTERN_TRANSACTION_WITH_REMOTE_IO,
        transactional_frame_idx: Some(transactional.1),
        remote_io_frame_idx: Some(remote.1),
        co_occurrence: true,
        basis: format!(
            "同一条栈内共现：第 {} 帧 `{}` 与第 {} 帧 `{}`（共现不等于因果）",
            transactional.1, transactional.0, remote.1, remote.0
        ),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 规则表自反：每条模式拿去做栈顶，必须落回自己声明的桶。顺序写错时这条
    /// 会直接指出是哪一条，而不是让某个真实栈悄悄分错桶。
    #[test]
    fn every_rule_still_matches_the_bucket_it_declares() {
        for (pattern, bucket) in WAIT_BUCKET_RULES {
            let got = classify_stack_top(&[pattern]);
            if *bucket == WaitBucket::Park {
                // park 允许向下解释，单帧栈里没有下文 ⇒ 必须停在 Park。
                assert_eq!(got, WaitBucket::Park, "{pattern} 应停在 PARK");
                continue;
            }
            assert_eq!(got, *bucket, "规则 {pattern} 没有落进自己声明的桶");
        }
    }

    #[test]
    fn a_park_on_top_falls_through_to_the_reason_frame_below() {
        // jstack 的真实形态：worker 等任务时栈顶是 Unsafe.park，take 在下一帧。
        let stack = [
            "jdk.internal.misc.Unsafe.park(Native Method)",
            "java.util.concurrent.locks.LockSupport.park(LockSupport.java:371)",
            "java.util.concurrent.LinkedBlockingQueue.take(LinkedBlockingQueue.java:435)",
            "java.util.concurrent.ThreadPoolExecutor.getTask(ThreadPoolExecutor.java:1063)",
        ];
        assert_eq!(classify_stack_top(&stack), WaitBucket::BlockingQueueTake);
    }

    #[test]
    fn a_park_without_any_known_reason_stays_park() {
        let stack = [
            "jdk.internal.misc.Unsafe.park(Native Method)",
            "java.util.concurrent.locks.LockSupport.parkNanos(LockSupport.java:269)",
            "java.util.concurrent.CountDownLatch.await(CountDownLatch.java:230)",
        ];
        assert_eq!(
            classify_stack_top(&stack),
            WaitBucket::Park,
            "规范没给 `await` 的桶，不得就近塞进 ObjectWait"
        );
    }

    #[test]
    fn an_absent_stack_is_other_not_a_guessed_bucket() {
        assert_eq!(classify_stack_top(&[]), WaitBucket::Other);
        assert_eq!(
            classify_stack_top(&["com.acme biz.OrderService.place(OrderService.java:88)"]),
            WaitBucket::Other
        );
    }

    #[test]
    fn component_fingerprints_come_from_package_prefixes() {
        let stack = [
            "com.tongweb.web.util.threads.TaskThread$WrapRunnable.run(TaskThread.java:61)",
            "com.zaxxer.hikari.pool.HikariPool.getConnection(HikariPool.java:180)",
            "okhttp3.internal.connection.RealConnection.connect(RealConnection.java:1)",
            "com.acme.order.OrderService.place(OrderService.java:88)",
        ];
        let found = fingerprint_components(&stack);
        let labels: Vec<&str> = found.iter().map(ComponentFingerprint::label).collect();
        // 稳定序 = 变体声明序（即内置表序），不是字典序：新增中间件时只需决定它排在
        // 哪一档，输出顺序不会因为名字首字母而变。`Other` 永远在最后。
        assert_eq!(
            labels,
            ["TongWeb", "HikariCP", "OkHttp"],
            "集合须按声明序稳定输出，不得依赖插入顺序"
        );
    }

    #[test]
    fn nothing_recognised_is_an_empty_set_not_an_other_entry() {
        assert!(
            fingerprint_components(&["com.acme.order.OrderService.place(x.java:1)"]).is_empty()
        );
        // 补充规则命中才产出 `Other`，且标签就是调用方写的那个。
        let found = fingerprint_components_with(
            &["io.netty.channel.nio.NioEventLoop.run(x.java:1)"],
            &[("io.netty.", "Netty")],
        );
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            vec![ComponentFingerprint::Other("Netty".to_string())]
        );
    }

    #[test]
    fn transaction_and_socket_read_in_one_stack_are_recorded_as_co_occurrence() {
        let stack = [
            "java.net.SocketInputStream.socketRead0(Native Method)",
            "org.postgresql.core.VisibleBufferedInputStream.read(VisibleBufferedInputStream.java:187)",
            "com.acme.dao.OrderDao.select(OrderDao.java:44)",
            "org.springframework.transaction.interceptor.TransactionInterceptor.invoke(TransactionInterceptor.java:119)",
        ];
        let rows = observe_stack_patterns(&stack);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.pattern, STACK_PATTERN_TRANSACTION_WITH_REMOTE_IO);
        assert_eq!(row.remote_io_frame_idx, Some(0));
        assert_eq!(row.transactional_frame_idx, Some(3));
        assert!(row.co_occurrence);
        assert!(row.basis.contains("共现不等于因果"), "{}", row.basis);
    }

    #[test]
    fn a_transaction_frame_without_any_socket_frame_is_still_an_observation() {
        let stack = [
            "com.acme.service.OrderService.pay(OrderService.java:31)",
            "org.springframework.transaction.interceptor.TransactionInterceptor.invoke(TransactionInterceptor.java:119)",
        ];
        let rows = observe_stack_patterns(&stack);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].co_occurrence, "没看见 socket 帧就不能报共现");
        assert_eq!(rows[0].remote_io_frame_idx, None);
    }

    #[test]
    fn a_jdbc_call_frame_alone_is_not_counted_as_remote_io() {
        // 客户端 API 帧不算远程读写，只有走到 socket 层才算——否则就是在替用户下结论。
        let stack = [
            "com.zaxxer.hikari.pool.HikariPreparedStatement.execute(HikariPreparedStatement.java:52)",
            "org.springframework.transaction.support.TransactionTemplate.execute(TransactionTemplate.java:137)",
        ];
        let rows = observe_stack_patterns(&stack);
        assert_eq!(rows.len(), 1, "事务侧仍要出这一行");
        assert!(rows[0].transactional_frame_idx.is_some());
        assert_eq!(rows[0].remote_io_frame_idx, None);
        assert!(!rows[0].co_occurrence);
    }

    #[test]
    fn a_stack_with_neither_side_produces_no_row() {
        assert!(observe_stack_patterns(&["java.lang.Thread.run(Thread.java:1583)"]).is_empty());
    }

    /// 措辞红线常驻：本模块产出的每一条文本都不得带结论级禁词。
    #[test]
    fn no_generated_text_uses_a_conclusion_level_word() {
        let forbidden = [
            "确认死锁",
            "已死锁",
            "卡死",
            "导致了",
            "因为",
            "必然是",
            "可以断定",
            "根因是",
            "反模式",
        ];
        let mut corpus = String::new();
        for bucket in WaitBucket::ALL {
            corpus.push_str(bucket.label());
            corpus.push_str(bucket.describe());
        }
        corpus.push_str(&observe_stack_patterns(&[
            "java.net.SocketInputStream.socketRead0(Native Method)",
            "org.springframework.transaction.interceptor.TransactionInterceptor.invoke(x.java:1)",
        ])
        .into_iter()
        .map(|row| row.basis)
        .collect::<Vec<_>>()
        .join("\n"));
        corpus.push_str(&observe_stack_patterns(&[
            "org.springframework.transaction.interceptor.TransactionInterceptor.invoke(x.java:1)",
        ])
        .into_iter()
        .map(|row| row.basis)
        .collect::<Vec<_>>()
        .join("\n"));
        corpus.push_str(
            &observe_stack_patterns(&["java.net.SocketInputStream.socketRead0(Native Method)"])
                .into_iter()
                .map(|row| row.basis)
                .collect::<Vec<_>>()
                .join("\n"),
        );
        for word in forbidden {
            assert!(
                !corpus.contains(word),
                "本模块出口出现禁词 {word}:\n{corpus}"
            );
        }
    }
}
