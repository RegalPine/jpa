//! 测试替身：脚本化命令源（`discovery` / `capabilities` / `thread_dump` 四处共用）。
//!
//! 抽出来的理由与 `collector-jmx` 的 `BridgeTransport` 同一纪律：假源一旦在多个模块里
//! 各写一份，「未命中时默认返回什么」就会在各处各自演化——而这个默认值直接决定
//! 「探针没写脚本」是被读成「探针失败」还是「探针成功但零命中」。**假源的语义必须是
//! 单一真相**。
//!
//! 未命中时的默认答案是 `status = 1` + `stderr = "no script"`：即「命令跑了但失败」。
//! 它刻意**不是**成功——把没写脚本的探针读成成功，等于让测试在漏覆盖时变绿。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration as StdDuration;

use crate::discovery::{CommandOutput, CommandRunner, DiscoveryError};

/// 按 `(program, args)` 精确匹配的脚本化命令源。
#[derive(Default)]
pub(crate) struct ScriptedRunner {
    answers: Mutex<HashMap<String, Result<CommandOutput, DiscoveryError>>>,
    calls: Mutex<Vec<String>>,
}

impl ScriptedRunner {
    /// 空脚本（一切未命中都是「跑了但失败」）。
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 调用键（与 [`CommandRunner::run`] 实际拼出的命令行逐字一致）。
    pub(crate) fn key(program: &str, args: &[&str]) -> String {
        format!("{program} {}", args.join(" "))
    }

    /// 脚本化一次成功调用。
    pub(crate) fn ok(&self, program: &str, args: &[&str], stdout: &str) {
        self.answers.lock().expect("锁").insert(
            Self::key(program, args),
            Ok(CommandOutput {
                status: Some(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
                command: Self::key(program, args),
            }),
        );
    }

    /// 脚本化一次**非零退出**（命令跑了但失败；与「启动不了」是两件事）。
    pub(crate) fn fail(&self, program: &str, args: &[&str], stderr: &str) {
        self.answers.lock().expect("锁").insert(
            Self::key(program, args),
            Ok(CommandOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: stderr.to_string(),
                command: Self::key(program, args),
            }),
        );
    }

    /// 脚本化任意一份 `CommandOutput`。
    ///
    /// `ok` / `fail` 不够用的那一类：`thread_dump` 要测的两个形状都是「退出码与
    /// 正文互相矛盾」（rc=1 但 stdout 是一整份 dump；rc=0 但 stdout 里带
    /// `Exception` 栈），而 `fail` 硬编了 `stdout = ""`。
    pub(crate) fn with(&self, program: &str, args: &[&str], output: CommandOutput) {
        let mut output = output;
        if output.command.is_empty() {
            output.command = Self::key(program, args);
        }
        self.answers
            .lock()
            .expect("锁")
            .insert(Self::key(program, args), Ok(output));
    }

    /// 脚本化一次超时（与「启动失败」不同：命令跑了但被 kill）。
    pub(crate) fn timeout(&self, program: &str, args: &[&str], millis: u64) {
        self.answers.lock().expect("锁").insert(
            Self::key(program, args),
            Err(DiscoveryError::Timeout {
                program: program.to_string(),
                millis,
            }),
        );
    }

    /// 脚本化一次**启动失败**（程序不存在，如本机没有 `docker`）。
    pub(crate) fn error(&self, program: &str, args: &[&str], detail: &str) {
        self.answers.lock().expect("锁").insert(
            Self::key(program, args),
            Err(DiscoveryError::Spawn {
                program: program.to_string(),
                detail: detail.to_string(),
            }),
        );
    }

    /// 实际发生过的调用序列（反证「探针写了但没人调」与「有副作用的命令被误调」）。
    pub(crate) fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("锁").clone()
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        _timeout: StdDuration,
    ) -> Result<CommandOutput, DiscoveryError> {
        let key = Self::key(program, args);
        self.calls.lock().expect("锁").push(key.clone());
        self.answers
            .lock()
            .expect("锁")
            .get(&key)
            .cloned()
            .unwrap_or_else(|| {
                Ok(CommandOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "no script".to_string(),
                    command: key,
                })
            })
    }
}
