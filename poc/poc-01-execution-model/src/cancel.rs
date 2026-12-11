//! 取消令牌：协作式取消原语，供 Tokio 任务与 CPU Worker Pool 共用。
//!
//! 对应 JPA-09-004 §4.3 第 6 项"实现任务取消"。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

/// 一次性、可克隆、多线程共享的取消令牌。
#[derive(Clone)]
pub struct CancellationToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    /// 发出取消信号；返回 `true` 表示本次调用完成了状态翻转。
    pub fn cancel(&self) -> bool {
        if self.flag.swap(true, Ordering::AcqRel) {
            false
        } else {
            self.notify.notify_waiters();
            true
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// 暴露底层原子标志，供 CPU 密集循环做低成本轮询检查。
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    /// 异步等待取消信号；已取消时立即返回。
    pub async fn cancelled(&self) {
        loop {
            // 先注册 waiter 再检查标志，避免与 cancel() 竞争丢唤醒。
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cancel_flips_once_and_is_visible_in_clones() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        assert!(token.cancel());
        assert!(!token.cancel(), "重复取消不应再次翻转状态");
        let clone = token.clone();
        assert!(clone.is_cancelled());
        assert!(clone.flag().load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn cancelled_completes_when_signalled() {
        let token = CancellationToken::new();
        let waiter = {
            let token = token.clone();
            tokio::spawn(async move {
                token.cancelled().await;
                true
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        token.cancel();
        let observed = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("取消信号未被观察到的等待超时")
            .expect("等待任务不应 panic");
        assert!(observed);
    }

    #[tokio::test]
    async fn cancelled_returns_immediately_when_already_cancelled() {
        let token = CancellationToken::new();
        token.cancel();
        tokio::time::timeout(Duration::from_millis(200), token.cancelled())
            .await
            .expect("已取消的令牌应立即完成等待");
    }
}
