//! §10.5 线程身份与状态：`ThreadState` 归一化与 `ThreadIdentity`（虚拟线程不混淆）。

use crate::*;

/// §10.3 要求必须区分的七档 Java 线程状态。
///
/// `Unknown` 是**合法档位**而不是错误：JVM 内部线程与格式外状态本来就没有
/// Java 状态，把它硬塞进六档之一才是造假。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadState {
    /// 已创建未启动
    New,
    /// JVM 层可运行（**不代表正在占用 CPU**）
    Runnable,
    /// 阻塞在监视器获取上
    Blocked,
    /// 无限期等待
    Waiting,
    /// 带超时的等待
    TimedWaiting,
    /// 已终止
    Terminated,
    /// 无法判定（含 JVM 内部线程、格式外状态）
    Unknown,
}

impl ThreadState {
    /// 全部档位，顺序与 §10.3 列表一致。
    pub const ALL: [ThreadState; 7] = [
        ThreadState::New,
        ThreadState::Runnable,
        ThreadState::Blocked,
        ThreadState::Waiting,
        ThreadState::TimedWaiting,
        ThreadState::Terminated,
        ThreadState::Unknown,
    ];

    /// 规范标签（§10.3 全大写）。
    pub const fn label(self) -> &'static str {
        match self {
            ThreadState::New => "NEW",
            ThreadState::Runnable => "RUNNABLE",
            ThreadState::Blocked => "BLOCKED",
            ThreadState::Waiting => "WAITING",
            ThreadState::TimedWaiting => "TIMED_WAITING",
            ThreadState::Terminated => "TERMINATED",
            ThreadState::Unknown => "UNKNOWN",
        }
    }

    /// 严格匹配档位名（大小写不敏感；不在七档内返回 `None` 而不是 [`ThreadState::Unknown`]）。
    ///
    /// 区分「不认识这个词」与「认识但归为 UNKNOWN」是必要的：调用方对前者要报
    /// `UNKNOWN_SEMANTIC_FIELD` 保留原文，对后者是正常的 JVM 内部线程。
    pub fn parse(token: &str) -> Option<ThreadState> {
        match token.trim().to_ascii_uppercase().as_str() {
            "NEW" => Some(ThreadState::New),
            "RUNNABLE" => Some(ThreadState::Runnable),
            "BLOCKED" => Some(ThreadState::Blocked),
            "WAITING" => Some(ThreadState::Waiting),
            "TIMED_WAITING" => Some(ThreadState::TimedWaiting),
            "TERMINATED" => Some(ThreadState::Terminated),
            // `ZOMBIE`/`SLEEPING` 一类是 OS 描述或他厂实现的状态词，不属 §10.3 七档
            "UNKNOWN" => Some(ThreadState::Unknown),
            _ => None,
        }
    }

    /// §10.3 第二、三句的**永久编码**：任何档位都不得被解释为「正在占用 CPU」。
    ///
    /// 写成恒 `false` 的方法而不是靠注释提醒，是为了让下游若将来想按状态推断
    /// CPU 占用，必须显式改掉这里并被测试（`runnable_never_implies_cpu_running`）
    /// 拦住——`RUNNABLE` 是 JVM 层状态，采样时刻线程可能在原生调用里休眠。
    pub const fn implies_cpu_running(self) -> bool {
        false
    }

    /// 解析 `java.lang.Thread.State: TIMED_WAITING (sleeping)` 整行。
    ///
    /// 返回档位与括号内的等待原因原文。括号内容**保留而不并入档位**：
    /// `(sleeping)`、`(on object monitor)`、`(parking)` 是锁分析有用的证据，
    /// 但把它们折进状态枚举会污染 §10.3 的七档口径。
    pub fn from_state_line(line: &str) -> Option<(ThreadState, Option<String>)> {
        let marker = "java.lang.Thread.State:";
        let index = line.find(marker)?;
        let tail = line[index + marker.len()..].trim();
        if tail.is_empty() {
            return None;
        }
        let (token, note) = match tail.find('(') {
            // 括号前没有档位词时（`java.lang.Thread.State: (weird)`）判为解析失败：
            // 不把空串交给 `parse`，避免把语法异常读成一个合法档位
            Some(open) if open > 0 => (
                &tail[..open],
                Some(tail[open + 1..].trim_end_matches(')').to_string()),
            ),
            Some(_) => return None,
            None => (tail, None),
        };
        let state = Self::parse(token)?;
        Some((state, note.filter(|value| !value.is_empty())))
    }
}

/// 跨快照的线程身份（§10.4「线程身份必须考虑 JVM Instance、线程 ID、Native
/// Thread ID、名称及快照上下文」+「线程名称不能单独作为唯一身份」）。
///
/// 五要素全部显式建模，且 [`ThreadIdentity::key`] 有**确定的优先级**而不是拼接
/// 全部字段：拼进名称会让同一线程在改名（`pool-N-thread-M` 重编号）后被判成
/// 两个实体，只拼名称则违反规范禁令。优先级如下：
///
/// 1. `java_thread_id`（`#36`）—— HotSpot 进程内单调递增，最稳定；
/// 2. `thread_address`（`tid=0x…`）—— JavaThread 对象地址，无 `#N` 时的次选；
/// 3. `native_thread_id`（`nid=…`）—— OS 线程号，适合无 Java 侧字段的原生线程；
/// 4. 只剩名称 → 明确标 [`td_issue::NAME_ONLY_IDENTITY`] 并降级 `PARTIAL`，
///    因为这**不足以**唯一确定身份（§10.4 末句）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadIdentity {
    /// 采集关联键（pid + 来源标识）。**不是** kernel 的 `JvmInstanceId`：
    /// 真实实例 ID 由登记侧分配，解析器不得伪造（§14.1 第 8 条）
    pub jvm_instance_key: Option<String>,
    /// Java 线程 ID
    pub java_thread_id: Option<u64>,
    /// JavaThread 对象地址
    pub thread_address: Option<String>,
    /// 本地线程 ID
    pub native_thread_id: Option<String>,
    /// 线程名
    pub name: String,
    /// 所属快照序号（§10.4「快照上下文」）
    pub snapshot_index: u64,
}

impl ThreadIdentity {
    /// 从线程块构造身份。
    ///
    /// `instance_key` 由会话提供而不是本快照的 PID：拼接的多份 dump 里通常只有
    /// 第一份带 `78006:` 前导行，若按快照取 PID，第二份的键就退化成裸 `jid-1`，
    /// 与第一份的 `pid-78006/jid-1` 对不上，跨快照合并会直接断裂。
    pub fn from_block(
        header: &ThreadHeader,
        snapshot_index: u64,
        instance_key: Option<&str>,
    ) -> Self {
        Self {
            jvm_instance_key: instance_key.map(str::to_string),
            java_thread_id: header.java_thread_id,
            thread_address: header.thread_address.clone(),
            native_thread_id: header.native_thread_id.clone(),
            name: header.name.clone(),
            snapshot_index,
        }
    }

    /// 是否只能靠名称识别（§10.4 禁令触发条件）。
    pub const fn name_only(&self) -> bool {
        self.java_thread_id.is_none()
            && self.thread_address.is_none()
            && self.native_thread_id.is_none()
    }

    /// 跨快照匹配键：**不含线程名**，且始终带 JVM 关联侧信息。
    ///
    /// 只剩名称时返回 `None` —— 此时没有任何可跨快照复用的标识，调用方必须
    /// 把它当「本快照独有」处理，绝不能因为两份快照里都出现 `"main"` 就认定
    /// 是同一线程（那正是 §10.4 禁止的做法）。
    pub fn key(&self) -> Option<String> {
        let stable = self
            .java_thread_id
            .map(|value| format!("jid-{value}"))
            .or_else(|| {
                self.thread_address
                    .as_ref()
                    .map(|value| format!("addr-{value}"))
            })
            .or_else(|| {
                self.native_thread_id
                    .as_ref()
                    .map(|value| format!("nid-{value}"))
            })?;
        Some(match &self.jvm_instance_key {
            Some(pid) => format!("{pid}/{stable}"),
            None => stable,
        })
    }

    /// 人类可读描述（进记录的 `identity` 字段，便于 §15.4 报告直接引用）。
    pub fn describe(&self) -> String {
        let mut parts = vec![format!("name={}", self.name)];
        if let Some(value) = self.java_thread_id {
            parts.push(format!("#{}", value));
        }
        if let Some(value) = &self.thread_address {
            parts.push(format!("tid={value}"));
        }
        if let Some(value) = &self.native_thread_id {
            parts.push(format!("nid={value}"));
        }
        parts.push(format!("snapshot={}", self.snapshot_index));
        parts.join(" ")
    }
}
