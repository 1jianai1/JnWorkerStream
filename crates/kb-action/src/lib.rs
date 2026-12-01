//! 上位机动作执行器（P2f-4）。
//!
//! 三条硬约束（`docs/device-config-bridge-plan.md` §4.6）：
//! 1. **不阻塞 `Core::poll()`**：派发只入队，执行在独立线程；
//! 2. **只执行本地 profile 的动作**：设备只传 `action_id`，字符串一律不回来；
//! 3. **路由即意图**：设备把键配成 `host` 就表示"由上位机执行动作"（与宏/直通互斥）。
//!
//! 安全与稳定性：同一 `action_id` 300 ms 冷却、队列深度 32、脚本有超时并 kill、
//! `launch` 走 `ShellExecuteW`（不经过 cmd/powershell 拼接）。

use std::collections::HashMap;
#[cfg(not(windows))]
use std::process::Stdio;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub mod console;

pub use console::{
    ConsoleLine, ConsoleState, RunStatus, Stream, TabInfo, Take, MAX_LINES_PER_TAB,
    MAX_BYTES_PER_TAB, MAX_CONCURRENT_SCRIPTS, MAX_PENDING_LINES,
};

/// 同一动作的冷却时间（设备事件重发/连按的第二道保险）。
pub const COOLDOWN: Duration = Duration::from_millis(300);
/// 待执行队列深度；满了直接拒绝并记录。
pub const QUEUE_DEPTH: usize = 32;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 60_000;

/// 一次动作的完整描述（来自本地 profile，不来自设备）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionSpec {
    /// `launch` | `openPath` | `openUrl` | `script`
    pub kind: String,
    pub target: String,
    pub args: String,
    /// `powershell` | `pwsh` | `cmd`
    pub shell: String,
    pub timeout_ms: u64,
    /// tab 标题；空则用目标文件名。
    pub name: Option<String>,
}

impl ActionSpec {
    pub fn new(
        kind: impl Into<String>,
        target: impl Into<String>,
        args: impl Into<String>,
        shell: impl Into<String>,
        timeout_ms: u64,
    ) -> Self {
        Self {
            kind: kind.into(),
            target: target.into(),
            args: args.into(),
            shell: shell.into(),
            timeout_ms,
            name: None,
        }
    }

    pub fn with_name(mut self, name: Option<String>) -> Self {
        self.name = name.filter(|name| !name.trim().is_empty());
        self
    }

    pub fn summary(&self) -> String {
        match self.kind.as_str() {
            "launch" => format!("launch {}", self.target),
            "openPath" => format!("open {}", self.target),
            "openUrl" => format!("url {}", self.target),
            "script" => format!("{} {}", self.shell, self.target),
            other => format!("{other} {}", self.target),
        }
    }
}

/// 执行结果（回到 `Core` 变成 `key-action` 事件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobResult {
    pub slot: u8,
    pub action_id: u8,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub detail: String,
}

/// 可替换的执行后端：单测用 fake，生产用 [`SystemRunner`]。
pub trait Runner: Send + Sync + 'static {
    fn run(&self, spec: &ActionSpec) -> Result<String, String>;
}

/// 默认执行器：Windows 上按动作类型启动进程。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, spec: &ActionSpec) -> Result<String, String> {
        let target = spec.target.trim();
        if target.is_empty() {
            return Err("动作目标为空".to_string());
        }
        match spec.kind.as_str() {
            "launch" => {
                shell_open(target, &spec.args)?;
                Ok(format!("已请求启动 · {}", spec.summary()))
            }
            "openPath" => {
                shell_open(target, "")?;
                Ok(format!("已请求打开 · {target}"))
            }
            "openUrl" => {
                if !target.starts_with("http://") && !target.starts_with("https://") {
                    return Err("只允许 http/https URL".to_string());
                }
                shell_open(target, "")?;
                Ok(format!("已请求打开 URL · {target}"))
            }
            "script" => Err("script 由控制台执行（Dispatcher::run_script）".to_string()),
            other => Err(format!("未知动作类型：{other}")),
        }
    }
}

/// `ShellExecuteW`：交给 Windows Shell 处理 `.exe/.lnk/.bat/URL/文件关联`。
///
/// 比 `CreateProcess` 可靠：快捷方式、UAC 提权、默认程序关联都能工作；
/// 参数以原始命令行字符串传入（与资源管理器“打开方式”一致）。
#[cfg(windows)]
fn shell_open(target: &str, parameters: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }

    fn wide(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let operation = wide("open");
    let file = wide(target);
    let params = wide(parameters);
    let result = unsafe {
        ShellExecuteW(
            0,
            operation.as_ptr(),
            file.as_ptr(),
            if parameters.trim().is_empty() {
                std::ptr::null()
            } else {
                params.as_ptr()
            },
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if result as usize <= 32 {
        // ShellExecuteW 的返回值 <=32 是错误码，不是进程句柄。
        Err(format!("ShellExecuteW 失败（code={}）", result as usize))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn shell_open(target: &str, parameters: &str) -> Result<(), String> {
    let mut command = Command::new(target);
    command.args(split_args(parameters));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("启动失败：{error}"))?;
    Ok(())
}

/// Windows 下隐藏子进程窗口；其它平台无操作。
#[allow(dead_code)]
fn hidden(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// 极简参数拆分：支持双引号/单引号包裹与 `\"` 转义。
pub fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            // 只把 `\"`、`\'`、`\\` 当转义；`C:\Program Files` 里的反斜杠要保留。
            if ch == '"' || ch == '\'' || ch == '\\' {
                current.push(ch);
            } else {
                current.push('\\');
                current.push(ch);
            }
            escaped = false;
            has_token = true;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' | '\'' => {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                } else {
                    current.push(ch);
                }
                has_token = true;
            }
            ' ' | '\t' if quote.is_none() => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                current.push(ch);
                has_token = true;
            }
        }
    }
    if escaped {
        current.push('\\');
    }
    if has_token {
        args.push(current);
    }
    args
}

struct Job {
    slot: u8,
    action_id: u8,
    spec: ActionSpec,
}

/// 异步动作派发器：`dispatch()` 只入队，结果通过 `try_recv()` 取回。
///
/// 脚本不走这个队列：`run_script()` 直接创建控制台会话（ADR-024），
/// 否则一个长脚本会堵住后续所有按键动作。
pub struct Dispatcher {
    tx: SyncSender<Job>,
    rx: Receiver<JobResult>,
    last: Mutex<HashMap<u8, Instant>>,
    console: Arc<ConsoleState>,
    // 持有发送端即可；线程在通道关闭后自然退出。
    _worker: thread::JoinHandle<()>,
}

impl Dispatcher {
    pub fn start(runner: Box<dyn Runner>) -> Self {
        let (tx, job_rx) = mpsc::sync_channel::<Job>(QUEUE_DEPTH);
        let (result_tx, rx) = mpsc::channel::<JobResult>();
        let worker = thread::Builder::new()
            .name("kb-action".to_string())
            .spawn(move || worker_loop(runner, job_rx, result_tx))
            .expect("spawn kb-action thread");
        Self {
            tx,
            rx,
            last: Mutex::new(HashMap::new()),
            console: Arc::new(ConsoleState::new()),
            _worker: worker,
        }
    }

    pub fn console(&self) -> &Arc<ConsoleState> {
        &self.console
    }

    /// 冷却检查；`bypass` 为真时放行（手动运行）。
    fn touch_cooldown(&self, action_id: u8, bypass: bool) -> Result<(), String> {
        if bypass {
            return Ok(());
        }
        let mut last = self.last.lock().map_err(|_| "冷却表锁损坏".to_string())?;
        if let Some(previous) = last.get(&action_id) {
            if previous.elapsed() < COOLDOWN {
                return Err(format!("动作冷却中（{} ms）", COOLDOWN.as_millis()));
            }
        }
        last.insert(action_id, Instant::now());
        if last.len() > 128 {
            let cutoff = Instant::now() - COOLDOWN;
            last.retain(|_, at| *at > cutoff);
        }
        Ok(())
    }

    /// 非脚本动作入队；`Err` 是给 UI 的可读原因（冷却中 / 队列满）。
    pub fn dispatch(&self, slot: u8, action_id: u8, spec: ActionSpec) -> Result<(), String> {
        if spec.kind == "script" {
            return Err("script 请用 run_script（控制台会话）".to_string());
        }
        self.touch_cooldown(action_id, false)?;

        if let Err(error) = self.tx.try_send(Job {
            slot,
            action_id,
            spec,
        }) {
            // 入队失败要撤销冷却，否则用户重按会被误判。
            if let Ok(mut last) = self.last.lock() {
                last.remove(&action_id);
            }
            return Err(format!("动作队列不可用：{error}"));
        }
        Ok(())
    }

    /// 启动一次脚本运行；`manual` 为真时跳过冷却（手动「运行」）。
    pub fn run_script(
        &self,
        slot: u8,
        action_id: u8,
        spec: &ActionSpec,
        manual: bool,
    ) -> Result<u64, String> {
        self.touch_cooldown(action_id, manual)?;
        // `timeout_ms = 0` 表示不限时：适合 `uv`/`npm` 这类首次运行要拉环境、可能超过 1 分钟的场景。
        let timeout = if spec.timeout_ms == 0 {
            None
        } else {
            Some(Duration::from_millis(
                spec.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS),
            ))
        };
        match self.console.run(slot, action_id, spec, timeout) {
            Ok(run_id) => Ok(run_id),
            Err(error) => {
                if !manual {
                    if let Ok(mut last) = self.last.lock() {
                        last.remove(&action_id);
                    }
                }
                Err(error)
            }
        }
    }

    pub fn try_recv(&self) -> Option<JobResult> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    /// 应用退出或 `Core` 释放时终止所有脚本。
    pub fn shutdown(&self) {
        self.console.shutdown();
    }
}

impl Drop for Dispatcher {
    fn drop(&mut self) {
        self.console.shutdown();
    }
}

fn worker_loop(runner: Box<dyn Runner>, jobs: Receiver<Job>, results: Sender<JobResult>) {
    while let Ok(job) = jobs.recv() {
        let started = Instant::now();
        let outcome = runner.run(&job.spec);
        let result = match outcome {
            Ok(detail) => JobResult {
                slot: job.slot,
                action_id: job.action_id,
                ok: true,
                elapsed_ms: started.elapsed().as_millis() as u64,
                detail,
            },
            Err(error) => JobResult {
                slot: job.slot,
                action_id: job.action_id,
                ok: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                detail: error,
            },
        };
        if results.send(result).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct FakeRunner {
        calls: Arc<AtomicUsize>,
        fail: bool,
    }

    impl Runner for FakeRunner {
        fn run(&self, _spec: &ActionSpec) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err("fake failure".to_string())
            } else {
                Ok("fake ok".to_string())
            }
        }
    }

    fn fake(fail: bool) -> (Dispatcher, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let dispatcher = Dispatcher::start(Box::new(FakeRunner {
            calls: calls.clone(),
            fail,
        }));
        (dispatcher, calls)
    }

    fn spec() -> ActionSpec {
        ActionSpec::new("launch", "notepad.exe", "", "powershell", 5000)
    }

    #[test]
    fn split_args_handles_quotes_and_escapes() {
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(split_args("a b"), vec!["a", "b"]);
        assert_eq!(
            split_args("\"C:\\Program Files\\App.exe\" --x"),
            vec!["C:\\Program Files\\App.exe", "--x"]
        );
        assert_eq!(split_args("'a b' c"), vec!["a b", "c"]);
        assert_eq!(split_args("a\\\"b"), vec!["a\"b"]);
    }

    #[test]
    fn dispatch_runs_runner_and_reports_result() {
        let (dispatcher, calls) = fake(false);
        dispatcher.dispatch(6, 6, spec()).unwrap();
        let result = wait_result(&dispatcher);
        assert!(result.ok);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(result.slot, 6);
    }

    #[test]
    fn cooldown_rejects_second_press() {
        let (dispatcher, calls) = fake(false);
        dispatcher.dispatch(6, 6, spec()).unwrap();
        let error = dispatcher.dispatch(6, 6, spec()).unwrap_err();
        assert!(error.contains("冷却"), "{error}");
        let _ = wait_result(&dispatcher);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn runner_failure_is_reported() {
        let (dispatcher, _) = fake(true);
        dispatcher.dispatch(6, 6, spec()).unwrap();
        let result = wait_result(&dispatcher);
        assert!(!result.ok);
        assert!(result.detail.contains("fake failure"));
    }

    #[test]
    #[ignore = "会真的启动一个 cmd 子进程，仅手工 smoke 用"]
    fn system_runner_shell_execute_smoke() {
        let spec = ActionSpec::new(
            "launch",
            "C:\\Windows\\System32\\cmd.exe",
            "/c exit 0",
            "cmd",
            5000,
        );
        let detail = SystemRunner.run(&spec).expect("ShellExecuteW 应成功");
        assert!(detail.contains("cmd.exe"), "{detail}");
    }

    fn wait_result(dispatcher: &Dispatcher) -> JobResult {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(result) = dispatcher.try_recv() {
                return result;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("action result timeout");
    }
}
