//! 脚本控制台会话（P2g / ADR-024）。
//!
//! 一个物理键（slot）一个 tab；同一键的多次运行追加在同一 tab。
//! 每 run 独立线程：1 个 wait + stdout/stderr 各 1 个读线程；输出进环形缓冲，
//! `take()` 由 `kb-app` 的 poller 按 80 ms 合批取走。
//!
//! 硬约束：
//! 1. 不阻塞 `Core::poll()`：这里只做内存操作，进程等待/读取都在独立线程；
//! 2. 输出有界：每 tab 2 000 行 / 256 KB，pending 5 000 行，超出丢最旧并计数；
//! 3. 页面未 attach 时不入待发队列（只有 opened/closed 等元事件），避免无谓 IPC。

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{ActionSpec, split_args};

/// 每个 tab 最多保留的行数。
pub const MAX_LINES_PER_TAB: usize = 2_000;
/// 每个 tab 最多保留的文本字节数（按行文本累加）。
pub const MAX_BYTES_PER_TAB: usize = 256 * 1024;
/// 单行最长字节数，超出截断。
pub const MAX_LINE_BYTES: usize = 8 * 1024;
/// 同时运行的脚本上限。
pub const MAX_CONCURRENT_SCRIPTS: usize = 4;
/// 待发送队列的行数上限，超出置 overflow（由前端重读环形缓冲）。
pub const MAX_PENDING_LINES: usize = 5_000;
/// 单次输入上限。
pub const MAX_INPUT_BYTES: usize = 8 * 1024;
/// 合批窗口（由 `kb-app` 的 poller 使用）。
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(80);

/// 单次 flush 的行数/字节上限（与 ADR-024 一致）。
pub const MAX_FLUSH_LINES: usize = 200;
pub const MAX_FLUSH_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
    System,
}

impl Stream {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Idle,
    Running,
    Ok,
    Failed,
    Timeout,
    Killed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Killed => "killed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConsoleLine {
    pub seq: u64,
    pub stream: Stream,
    pub text: Arc<str>,
}

#[derive(Debug, Clone)]
pub struct TabInfo {
    pub slot: u8,
    pub action_id: u8,
    pub title: String,
    pub shell: String,
    pub target: String,
    pub status: RunStatus,
    pub runs: u32,
    pub dropped_lines: u64,
    pub run_id: Option<u64>,
    pub pid: Option<u32>,
    pub started_at_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub exit_code: Option<i32>,
    pub last_seq: u64,
}

/// 一次 `take()` 产出的内容；`kb-app` 负责转成 Tauri 事件。
#[derive(Debug, Clone)]
pub enum Take {
    Open {
        slot: u8,
        run_id: u64,
        run_no: u32,
        action_id: u8,
        title: String,
        shell: String,
        target: String,
        pid: u32,
        at_ms: u64,
    },
    Lines {
        slot: u8,
        run_id: u64,
        stream: Stream,
        lines: Vec<(u64, Arc<str>)>,
    },
    Close {
        slot: u8,
        run_id: u64,
        action_id: u8,
        status: RunStatus,
        exit_code: Option<i32>,
        elapsed_ms: u64,
        dropped_lines: u64,
    },
    Reset {
        slot: u8,
    },
}

struct Running {
    run_id: u64,
    pid: Option<u32>,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
    shell: String,
    kill: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

struct Tab {
    info: TabInfo,
    lines: VecDeque<ConsoleLine>,
    bytes: usize,
    running: Option<Running>,
    overflow: bool,
}

enum Queued {
    Open {
        slot: u8,
        run_id: u64,
        run_no: u32,
        action_id: u8,
        title: String,
        shell: String,
        target: String,
        pid: u32,
        at_ms: u64,
    },
    Line {
        slot: u8,
        run_id: u64,
        stream: Stream,
        seq: u64,
        text: Arc<str>,
    },
    Close {
        slot: u8,
        run_id: u64,
        action_id: u8,
        status: RunStatus,
        exit_code: Option<i32>,
        elapsed_ms: u64,
        dropped_lines: u64,
    },
}

struct Inner {
    tabs: BTreeMap<u8, Tab>,
    queue: VecDeque<Queued>,
    active: usize,
}

/// 控制台会话表；`Dispatcher` 持有，`kb-app` 通过 `Dispatcher::console()` 访问。
pub struct ConsoleState {
    inner: Mutex<Inner>,
    /// 待发送条目数（粗粒度，供 poller 无锁快速判断）。
    pending: AtomicUsize,
    attach: AtomicBool,
    next_run_id: AtomicU64,
    /// 崩溃/强杀时也能回收脚本子进程（`KILL_ON_JOB_CLOSE`，ADR-024 P2g-4）。
    #[cfg(windows)]
    job: Option<winjob::JobHandle>,
}

impl Default for ConsoleState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                tabs: BTreeMap::new(),
                queue: VecDeque::new(),
                active: 0,
            }),
            pending: AtomicUsize::new(0),
            attach: AtomicBool::new(false),
            next_run_id: AtomicU64::new(1),
            #[cfg(windows)]
            job: winjob::JobHandle::new(),
        }
    }
}

impl ConsoleState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attached(&self) -> bool {
        self.attach.load(Ordering::Relaxed)
    }

    /// 是否有待发送事件（供 poller 在未 attach 时快速跳过）。
    pub fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Relaxed) > 0
    }

    /// 页面挂载/卸载。挂载时清掉队列里的旧行（前端会用 `console_read` 重读）。
    pub fn set_attach(&self, attached: bool) {
        self.attach.store(attached, Ordering::Relaxed);
        if let Ok(mut inner) = self.inner.lock() {
            inner.drop_queued_lines();
        }
    }

    pub fn list(&self) -> Vec<TabInfo> {
        self.inner
            .lock()
            .map(|inner| inner.tabs.values().map(|tab| tab.info.clone()).collect())
            .unwrap_or_default()
    }

    pub fn read(&self, slot: u8, from_seq: u64) -> Option<(TabInfo, Vec<ConsoleLine>)> {
        let inner = self.inner.lock().ok()?;
        let tab = inner.tabs.get(&slot)?;
        let lines = tab
            .lines
            .iter()
            .filter(|line| line.seq > from_seq)
            .cloned()
            .collect();
        Some((tab.info.clone(), lines))
    }

    pub fn active_runs(&self) -> usize {
        self.inner.lock().map(|inner| inner.active).unwrap_or(0)
    }

    /// 启动一次脚本运行；`manual` 为真时跳过 300 ms 冷却（冷却在 `Dispatcher` 里判断）。
    pub fn run(
        self: &Arc<Self>,
        slot: u8,
        action_id: u8,
        spec: &ActionSpec,
        timeout: Option<Duration>,
    ) -> Result<u64, String> {
        if spec.target.trim().is_empty() {
            return Err("脚本目标为空".to_string());
        }
        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed);
        let shell = spec.shell.clone();
        let title = title_of(spec);
        let target = spec.target.clone();
        let now = now_ms();

        let kill = Arc::new(AtomicBool::new(false));
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "控制台状态锁损坏".to_string())?;
            if let Some(tab) = inner.tabs.get(&slot) {
                if tab.running.is_some() {
                    return Err("该脚本正在运行".to_string());
                }
            }
            if inner.active >= MAX_CONCURRENT_SCRIPTS {
                return Err("E_BUSY: 脚本并发已达上限".to_string());
            }
            let tab = inner.tabs.entry(slot).or_insert_with(|| Tab {
                info: TabInfo {
                    slot,
                    action_id,
                    title: title.clone(),
                    shell: shell.clone(),
                    target: target.clone(),
                    status: RunStatus::Idle,
                    runs: 0,
                    dropped_lines: 0,
                    run_id: None,
                    pid: None,
                    started_at_ms: None,
                    elapsed_ms: 0,
                    exit_code: None,
                    last_seq: 0,
                },
                lines: VecDeque::new(),
                bytes: 0,
                running: None,
                overflow: false,
            });
            tab.info.action_id = action_id;
            tab.info.title = title.clone();
            tab.info.shell = shell.clone();
            tab.info.target = target.clone();
            tab.info.runs = tab.info.runs.saturating_add(1);
            tab.info.status = RunStatus::Running;
            tab.info.run_id = Some(run_id);
            tab.info.pid = None;
            tab.info.started_at_ms = Some(now);
            tab.info.elapsed_ms = 0;
            tab.info.exit_code = None;
            tab.running = Some(Running {
                run_id,
                pid: None,
                stdin: None,
                shell: shell.clone(),
                kill: kill.clone(),
                alive: Arc::new(AtomicBool::new(true)),
            });
            inner.active += 1;
        }

        let mut command = match build_command(spec) {
            Ok(command) => command,
            Err(error) => {
                self.rollback_run(slot, run_id);
                return Err(error);
            }
        };
        let mut child = match command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                self.rollback_run(slot, run_id);
                return Err(format!("脚本启动失败：{error}"));
            }
        };
        // 加入 Job Object：即使应用崩溃/被强杀，句柄关闭时系统也会杀掉整棵进程树。
        #[cfg(windows)]
        if let Some(job) = self.job.as_ref() {
            let _ = job.assign(&child);
        }

        let pid = child.id();
        let stdin = child.stdin.take().map(|stdin| Arc::new(Mutex::new(stdin)));
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let alive = Arc::new(AtomicBool::new(true));

        {
            let mut inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => {
                    let _ = child.kill();
                    return Err("控制台状态锁损坏".to_string());
                }
            };
            let run_no = inner
                .tabs
                .get(&slot)
                .map(|tab| tab.info.runs)
                .unwrap_or(1);
            if let Some(tab) = inner.tabs.get_mut(&slot) {
                if let Some(running) = tab.running.as_mut() {
                    running.pid = Some(pid);
                    running.stdin = stdin.clone();
                    running.alive = alive.clone();
                }
                inner_queue_open(
                    &mut inner.queue,
                    slot,
                    run_id,
                    run_no,
                    action_id,
                    &title,
                    &shell,
                    &target,
                    pid,
                    now,
                );
            }
            self.pending.fetch_add(1, Ordering::Relaxed);
        }

        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        if let Some(pipe) = stdout {
            let state = Arc::clone(self);
            let alive = alive.clone();
            let done = done_tx.clone();
            let _ = thread::Builder::new()
                .name(format!("kb-console-out-{slot}"))
                .spawn(move || {
                    read_lines(state, slot, run_id, Stream::Stdout, pipe, alive);
                    let _ = done.send(());
                });
        }
        if let Some(pipe) = stderr {
            let state = Arc::clone(self);
            let alive = alive.clone();
            let done = done_tx.clone();
            let _ = thread::Builder::new()
                .name(format!("kb-console-err-{slot}"))
                .spawn(move || {
                    read_lines(state, slot, run_id, Stream::Stderr, pipe, alive);
                    let _ = done.send(());
                });
        }
        drop(done_tx);

        let state = Arc::clone(self);
        let alive_wait = alive.clone();
        let _ = thread::Builder::new()
            .name(format!("kb-console-wait-{slot}"))
            .spawn(move || {
                wait_child(
                    state, slot, run_id, action_id, child, timeout, alive_wait, kill, done_rx,
                )
            });

        Ok(run_id)
    }

    fn rollback_run(&self, slot: u8, run_id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(tab) = inner.tabs.get_mut(&slot) {
                if tab.running.as_ref().map(|run| run.run_id) == Some(run_id) {
                    tab.running = None;
                    tab.info.status = RunStatus::Failed;
                    tab.info.run_id = None;
                    inner.active = inner.active.saturating_sub(1);
                }
            }
        }
    }

    /// 向当前运行的 stdin 写一行；进程已退出返回 `E_NO_RUN`。
    pub fn input(&self, slot: u8, text: &str) -> Result<(), String> {
        let text = text.trim_end_matches(['\r', '\n']);
        if text.len() > MAX_INPUT_BYTES {
            return Err(format!("E_INVALID_ARG: 单次输入超过 {MAX_INPUT_BYTES} 字节"));
        }
        let (stdin, shell) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "控制台状态锁损坏".to_string())?;
            let tab = inner.tabs.get(&slot).ok_or_else(|| "E_NO_RUN: 无此会话".to_string())?;
            let running = tab
                .running
                .as_ref()
                .ok_or_else(|| "E_NO_RUN: 进程已退出".to_string())?;
            if !running.alive.load(Ordering::Relaxed) {
                return Err("E_NO_RUN: 进程已退出".to_string());
            }
            let stdin = running
                .stdin
                .clone()
                .ok_or_else(|| "E_NO_RUN: 进程已退出".to_string())?;
            (stdin, running.shell.clone())
        };
        let mut payload = encode_input(&shell, text);
        let mut guard = stdin.lock().map_err(|_| "stdin 锁损坏".to_string())?;
        guard
            .write_all(&payload)
            .and_then(|_| guard.flush())
            .map_err(|error| format!("写入 stdin 失败：{error}"))?;
        payload.clear();
        Ok(())
    }

    /// 终止运行但保留 tab 与输出。
    pub fn kill(&self, slot: u8) -> Result<(), String> {
        let pid = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "控制台状态锁损坏".to_string())?;
            let tab = inner.tabs.get(&slot).ok_or_else(|| "E_NO_RUN: 无此会话".to_string())?;
            match tab.running.as_ref() {
                Some(running) => {
                    running.kill.store(true, Ordering::Relaxed);
                    running.pid
                }
                None => return Err("E_NO_RUN: 进程已退出".to_string()),
            }
        };
        if let Some(pid) = pid {
            kill_tree(pid);
        }
        Ok(())
    }

    /// 关闭会话：杀进程 + 删除 tab（前端也会移除）。
    pub fn close(&self, slot: u8) {
        let mut pids = Vec::new();
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(tab) = inner.tabs.remove(&slot) {
                if let Some(running) = tab.running {
                    running.kill.store(true, Ordering::Relaxed);
                    if let Some(pid) = running.pid {
                        pids.push(pid);
                    }
                    inner.active = inner.active.saturating_sub(1);
                }
            }
            inner.drop_slot_queued(slot);
        }
        for pid in pids {
            kill_tree(pid);
        }
    }

    pub fn clear(&self, slot: u8) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(tab) = inner.tabs.get_mut(&slot) {
                tab.lines.clear();
                tab.bytes = 0;
                tab.info.dropped_lines = 0;
            }
        }
    }

    /// 应用退出时杀掉全部脚本。
    pub fn shutdown(&self) {
        let mut pids = Vec::new();
        if let Ok(inner) = self.inner.lock() {
            for tab in inner.tabs.values() {
                if let Some(running) = tab.running.as_ref() {
                    running.kill.store(true, Ordering::Relaxed);
                    if let Some(pid) = running.pid {
                        pids.push(pid);
                    }
                }
            }
        }
        for pid in pids {
            kill_tree(pid);
        }
    }

    /// 取待发事件：`include_lines` 为假时只取元事件（页面未打开）。
    pub fn take(&self, include_lines: bool) -> Vec<Take> {
        let mut out = Vec::new();
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return out,
        };

        // overflow 先发 reset，并丢掉该槽尚未发送的旧行（前端会重读环形缓冲）。
        let resets: Vec<u8> = inner
            .tabs
            .iter_mut()
            .filter_map(|(slot, tab)| {
                if tab.overflow {
                    tab.overflow = false;
                    Some(*slot)
                } else {
                    None
                }
            })
            .collect();
        for slot in resets {
            inner.drop_slot_queued(slot);
            out.push(Take::Reset { slot });
        }

        let mut group: Option<LineGroup> = None;
        let mut total_lines = 0usize;
        let mut total_bytes = 0usize;
        loop {
            // 单次 flush 的全局上限：即使 stdout/stderr 逐行交错，也不会生成无限多条事件。
            if include_lines {
                if let Some(Queued::Line { text, .. }) = inner.queue.front() {
                    if total_lines >= MAX_FLUSH_LINES
                        || total_bytes + text.len() > MAX_FLUSH_BYTES
                    {
                        break;
                    }
                }
            }
            let Some(item) = inner.queue.pop_front() else {
                break;
            };
            match item {
                Queued::Line {
                    slot,
                    run_id,
                    stream,
                    seq,
                    text,
                } => {
                    if !include_lines {
                        continue;
                    }
                    let len = text.len();
                    let same = group
                        .as_ref()
                        .map(|(s, r, st, _, _)| *s == slot && *r == run_id && *st == stream)
                        .unwrap_or(false);
                    let full = group
                        .as_ref()
                        .map(|(_, _, _, lines, bytes)| lines.len() >= 200 || *bytes >= 32 * 1024)
                        .unwrap_or(false);
                    if !same || full {
                        if let Some((s, r, st, lines, _)) = group.take() {
                            out.push(Take::Lines {
                                slot: s,
                                run_id: r,
                                stream: st,
                                lines,
                            });
                        }
                        group = Some((slot, run_id, stream, Vec::new(), 0));
                    }
                    if let Some((_, _, _, lines, bytes)) = group.as_mut() {
                        *bytes += len;
                        lines.push((seq, text));
                        total_lines += 1;
                        total_bytes += len;
                    }
                }
                other => {
                    if let Some((s, r, st, lines, _)) = group.take() {
                        out.push(Take::Lines {
                            slot: s,
                            run_id: r,
                            stream: st,
                            lines,
                        });
                    }
                    out.push(match other {
                        Queued::Open {
                            slot,
                            run_id,
                            run_no,
                            action_id,
                            title,
                            shell,
                            target,
                            pid,
                            at_ms,
                        } => Take::Open {
                            slot,
                            run_id,
                            run_no,
                            action_id,
                            title,
                            shell,
                            target,
                            pid,
                            at_ms,
                        },
                        Queued::Close {
                            slot,
                            run_id,
                            action_id,
                            status,
                            exit_code,
                            elapsed_ms,
                            dropped_lines,
                        } => Take::Close {
                            slot,
                            run_id,
                            action_id,
                            status,
                            exit_code,
                            elapsed_ms,
                            dropped_lines,
                        },
                        Queued::Line { .. } => unreachable!(),
                    });
                }
            }
        }
        if let Some((s, r, st, lines, _)) = group.take() {
            out.push(Take::Lines {
                slot: s,
                run_id: r,
                stream: st,
                lines,
            });
        }

        self.pending.store(inner.queue.len(), Ordering::Relaxed);
        out
    }

    fn push_line(
        &self,
        slot: u8,
        run_id: u64,
        stream: Stream,
        text: String,
        alive: &AtomicBool,
    ) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return,
        };
        if !alive.load(Ordering::Relaxed) {
            return;
        }
        let attached = self.attach.load(Ordering::Relaxed);
        let queue_full = inner.queue.len() >= MAX_PENDING_LINES;
        let mut queued_line: Option<(u64, Arc<str>)> = None;
        let mut mark_overflow = false;
        if let Some(tab) = inner.tabs.get_mut(&slot) {
            if tab.running.as_ref().map(|run| run.run_id) != Some(run_id) {
                return;
            }
            let overflow = tab.overflow;
            let (seq, line) = append_ring(tab, stream, text);
            if attached && !overflow {
                if queue_full {
                    tab.overflow = true;
                    mark_overflow = true;
                } else {
                    queued_line = Some((seq, line));
                }
            }
        } else {
            return;
        }
        if mark_overflow {
            inner.drop_slot_lines(slot);
            return;
        }
        if let Some((seq, text)) = queued_line {
            inner.queue.push_back(Queued::Line {
                slot,
                run_id,
                stream,
                seq,
                text,
            });
            self.pending.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn finish_run(
        &self,
        slot: u8,
        run_id: u64,
        action_id: u8,
        status: RunStatus,
        exit_code: Option<i32>,
        elapsed_ms: u64,
    ) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return,
        };
        let dropped: u64;
        {
            let tab = inner.tabs.get_mut(&slot);
            let Some(tab) = tab else {
                return;
            };
            let matches = tab.running.as_ref().map(|run| run.run_id) == Some(run_id);
            if !matches {
                return;
            }
            if let Some(running) = tab.running.take() {
                running.alive.store(false, Ordering::Relaxed);
            }
            tab.info.status = status;
            tab.info.exit_code = exit_code;
            tab.info.elapsed_ms = elapsed_ms;
            tab.info.run_id = None;
            tab.info.pid = None;
            dropped = tab.info.dropped_lines;
        }
        inner.active = inner.active.saturating_sub(1);
        inner.queue.push_back(Queued::Close {
            slot,
            run_id,
            action_id,
            status,
            exit_code,
            elapsed_ms,
            dropped_lines: dropped,
        });
        self.pending.fetch_add(1, Ordering::Relaxed);
    }
}

/// 合批时的行分组：(slot, runId, stream, lines, bytes)。
type LineGroup = (u8, u64, Stream, Vec<(u64, Arc<str>)>, usize);

fn append_ring(tab: &mut Tab, stream: Stream, text: String) -> (u64, Arc<str>) {
    let seq = tab.info.last_seq + 1;
    tab.info.last_seq = seq;
    let text: Arc<str> = Arc::from(text);
    let len = text.len();
    tab.lines.push_back(ConsoleLine {
        seq,
        stream,
        text: text.clone(),
    });
    tab.bytes += len;
    while tab.bytes > MAX_BYTES_PER_TAB || tab.lines.len() > MAX_LINES_PER_TAB {
        if let Some(old) = tab.lines.pop_front() {
            tab.bytes = tab.bytes.saturating_sub(old.text.len());
            tab.info.dropped_lines += 1;
        } else {
            break;
        }
    }
    (seq, text)
}

impl Inner {
    fn drop_queued_lines(&mut self) {        self.queue.retain(|item| !matches!(item, Queued::Line { .. }));
    }

    fn drop_slot_lines(&mut self, slot: u8) {
        self.queue.retain(|item| match item {
            Queued::Line { slot: s, .. } => *s != slot,
            _ => true,
        });
    }

    fn drop_slot_queued(&mut self, slot: u8) {
        self.queue.retain(|item| match item {
            Queued::Open { slot: s, .. } | Queued::Line { slot: s, .. } | Queued::Close { slot: s, .. } => {
                *s != slot
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn inner_queue_open(
    queue: &mut VecDeque<Queued>,
    slot: u8,
    run_id: u64,
    run_no: u32,
    action_id: u8,
    title: &str,
    shell: &str,
    target: &str,
    pid: u32,
    at_ms: u64,
) {
    queue.push_back(Queued::Open {
        slot,
        run_id,
        run_no,
        action_id,
        title: title.to_string(),
        shell: shell.to_string(),
        target: target.to_string(),
        pid,
        at_ms,
    });
}

fn title_of(spec: &ActionSpec) -> String {
    if let Some(name) = spec.name.as_ref().filter(|name| !name.trim().is_empty()) {
        return name.clone();
    }
    let target = spec.target.trim();
    std::path::Path::new(target)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| target.to_string())
}

fn build_command(spec: &ActionSpec) -> Result<Command, String> {
    let target = spec.target.trim();
    if target.is_empty() {
        return Err("脚本目标为空".to_string());
    }
    let mut command = match spec.shell.as_str() {
        "cmd" => {
            let mut command = Command::new("cmd.exe");
            command.arg("/C").arg(target).args(split_args(&spec.args));
            command
        }
        "pwsh" => {
            let mut command = Command::new("pwsh.exe");
            command
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", target])
                .args(split_args(&spec.args));
            command
        }
        _ => {
            let mut command = Command::new("powershell.exe");
            command
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", target])
                .args(split_args(&spec.args));
            command
        }
    };
    hidden(&mut command);
    Ok(command)
}

fn read_lines<R: Read + Send + 'static>(
    state: Arc<ConsoleState>,
    slot: u8,
    run_id: u64,
    stream: Stream,
    pipe: R,
    alive: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(pipe);
    let mut buf = Vec::with_capacity(4096);
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                if !alive.load(Ordering::Relaxed) {
                    break;
                }
                let text = decode_line(&buf);
                state.push_line(slot, run_id, stream, text, &alive);
            }
            Err(_) => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_child(
    state: Arc<ConsoleState>,
    slot: u8,
    run_id: u64,
    action_id: u8,
    mut child: Child,
    timeout: Option<Duration>,
    alive: Arc<AtomicBool>,
    kill: Arc<AtomicBool>,
    done: std::sync::mpsc::Receiver<()>,
) {
    let started = Instant::now();
    let mut timeout_hit = false;
    let mut killed = false;
    let exit = loop {
        if kill.load(Ordering::Relaxed) {
            killed = true;
            kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if let Some(limit) = timeout {
            if started.elapsed() >= limit {
                timeout_hit = true;
                kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
        thread::sleep(Duration::from_millis(25));
    };

    // 等两个读线程把管道里的尾巴读完；孙进程占着管道时最多等 600 ms 就收尾。
    let _ = done.recv_timeout(Duration::from_millis(300));
    let _ = done.recv_timeout(Duration::from_millis(300));
    alive.store(false, Ordering::Relaxed);

    let (status, exit_code) = if killed {
        (RunStatus::Killed, None)
    } else if timeout_hit {
        (RunStatus::Timeout, None)
    } else {
        match exit {
            Some(exit) if exit.success() => (RunStatus::Ok, exit.code()),
            Some(exit) => (RunStatus::Failed, exit.code()),
            None => (RunStatus::Failed, None),
        }
    };
    state.finish_run(
        slot,
        run_id,
        action_id,
        status,
        exit_code,
        started.elapsed().as_millis() as u64,
    );
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Windows 下隐藏窗口并降低 CPU 优先级；其它平台无操作。
fn hidden(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// 杀掉进程树；失败时忽略（进程可能已退出）。
pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

/// 按行解码：UTF-8 优先，失败时 Windows 按 ACP（PS 5.1 中文输出）；并剥离 ANSI CSI。
fn decode_line(bytes: &[u8]) -> String {
    let mut bytes = bytes;
    while bytes.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        bytes = &bytes[..bytes.len() - 1];
    }
    if bytes.is_empty() {
        return String::new();
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            #[cfg(windows)]
            {
                acp_decode(bytes)
            }
            #[cfg(not(windows))]
            {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    };
    let text = strip_ansi(&text);
    if text.len() <= MAX_LINE_BYTES {
        return text;
    }
    let mut cut = MAX_LINE_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut text = text;
    text.truncate(cut);
    text.push('…');
    text
}

/// 去掉 CSI 序列（`ESC [ ... final`）与 OSC（`ESC ] ... BEL/ST`），避免污染终端文本。
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                        let _ = chars.next();
                        break;
                    }
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

fn encode_input(shell: &str, text: &str) -> Vec<u8> {
    let mut payload = String::with_capacity(text.len() + 2);
    payload.push_str(text);
    payload.push_str("\r\n");
    if shell == "pwsh" {
        return payload.into_bytes();
    }
    #[cfg(windows)]
    {
        acp_encode(&payload)
    }
    #[cfg(not(windows))]
    {
        payload.into_bytes()
    }
}

#[cfg(windows)]
mod win32 {
    extern "system" {
        pub fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            string: *const u8,
            length: i32,
            buffer: *mut u16,
            buffer_len: i32,
        ) -> i32;
        pub fn WideCharToMultiByte(
            code_page: u32,
            flags: u32,
            string: *const u16,
            length: i32,
            buffer: *mut u8,
            buffer_len: i32,
            default_char: *const u8,
            used_default: *mut i32,
        ) -> i32;
    }
}

#[cfg(windows)]
fn acp_decode(bytes: &[u8]) -> String {
    const CP_ACP: u32 = 0;
    unsafe {
        let needed = win32::MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if needed <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buffer = vec![0u16; needed as usize];
        let written = win32::MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buffer.as_mut_ptr(),
            needed,
        );
        if written <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&buffer[..written as usize])
    }
}

#[cfg(windows)]
fn acp_encode(text: &str) -> Vec<u8> {
    const CP_ACP: u32 = 0;
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let needed = win32::WideCharToMultiByte(
            CP_ACP,
            0,
            wide.as_ptr(),
            wide.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if needed <= 0 {
            return text.as_bytes().to_vec();
        }
        let mut buffer = vec![0u8; needed as usize];
        let written = win32::WideCharToMultiByte(
            CP_ACP,
            0,
            wide.as_ptr(),
            wide.len() as i32,
            buffer.as_mut_ptr(),
            needed,
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if written <= 0 {
            return text.as_bytes().to_vec();
        }
        buffer.truncate(written as usize);
        buffer
    }
}

#[cfg(windows)]
mod winjob {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operations: u64,
        write_operations: u64,
        other_operations: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            info: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// 持有 Job 句柄；进程退出时 OS 关闭句柄，`KILL_ON_JOB_CLOSE` 会回收整棵进程树。
    pub struct JobHandle(*mut c_void);

    // 句柄本身只被创建线程与 Drop 使用；放进 `Mutex`/`Arc` 里跨线程是安全的。
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        pub fn new() -> Option<Self> {
            unsafe {
                let job = CreateJobObjectW(ptr::null_mut(), ptr::null());
                if job.is_null() {
                    return None;
                }
                let mut info = ExtendedLimitInformation::default();
                info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                );
                if ok == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(Self(job))
            }
        }

        /// 把子进程加入 Job；失败（例如当前进程在不可嵌套的 Job 里）只忽略。
        pub fn assign(&self, child: &Child) -> bool {
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as *mut c_void) != 0 }
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {    use super::*;

    fn state() -> Arc<ConsoleState> {
        let state = Arc::new(ConsoleState::new());
        state.set_attach(true);
        state
    }

    fn spec(shell: &str, target: &str) -> ActionSpec {
        ActionSpec::new("script", target, "", shell, 5_000)
    }

    fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut predicate: F) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[cfg(windows)]
    #[test]
    fn job_object_is_available() {
        // 若当前环境不允许创建 Job（极少数受限容器），返回 None 也应能降级运行。
        let handle = super::winjob::JobHandle::new();
        assert!(handle.is_some(), "Job Object 创建失败");
    }

    #[cfg(windows)]
    #[test]
    fn job_object_kills_assigned_child_when_closed() {
        let job = super::winjob::JobHandle::new().expect("创建 Job 失败");
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn 失败");
        assert!(job.assign(&child), "AssignProcessToJobObject 失败");

        // 关闭 Job 句柄 = 应用退出/崩溃；子进程应被系统回收。
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if child.try_wait().expect("try_wait 失败").is_some() {
                return;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("Job 句柄关闭后子进程仍存活");
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn decode_line_handles_gbk_and_ansi() {
        // GBK 的「中文」。
        assert_eq!(decode_line(&[0xD6, 0xD0, 0xCE, 0xC4]), "中文");
        assert_eq!(decode_line("plain\r\n".as_bytes()), "plain");
        assert_eq!(decode_line(b"\x1b[31mred\x1b[0m"), "red");
    }

    #[test]
    fn ring_buffer_caps_lines_and_counts_dropped() {
        let state = ConsoleState::new();
        let inner = state.inner.lock().unwrap();
        drop(inner);
        // 直接构造一个 tab 并塞入超量行，验证裁剪。
        {
            let mut inner = state.inner.lock().unwrap();
            inner.tabs.insert(
                0,
                Tab {
                    info: TabInfo {
                        slot: 0,
                        action_id: 0,
                        title: "t".into(),
                        shell: "cmd".into(),
                        target: "x".into(),
                        status: RunStatus::Running,
                        runs: 1,
                        dropped_lines: 0,
                        run_id: Some(1),
                        pid: Some(1),
                        started_at_ms: Some(0),
                        elapsed_ms: 0,
                        exit_code: None,
                        last_seq: 0,
                    },
                    lines: VecDeque::new(),
                    bytes: 0,
                    running: Some(Running {
                        run_id: 1,
                        pid: Some(1),
                        stdin: None,
                        shell: "cmd".into(),
                        kill: Arc::new(AtomicBool::new(false)),
                        alive: Arc::new(AtomicBool::new(true)),
                    }),
                    overflow: false,
                },
            );
        }
        let alive = AtomicBool::new(true);
        for index in 0..(MAX_LINES_PER_TAB + 50) {
            state.push_line(0, 1, Stream::Stdout, format!("line {index}"), &alive);
        }
        let (tab, lines) = state.read(0, 0).unwrap();
        assert_eq!(lines.len(), MAX_LINES_PER_TAB);
        assert_eq!(tab.dropped_lines, 50);
        assert_eq!(lines.first().unwrap().seq, 51);
        assert_eq!(tab.last_seq, (MAX_LINES_PER_TAB + 50) as u64);
    }

    #[test]
    fn input_without_run_is_rejected() {
        let state = ConsoleState::new();
        let error = state.input(3, "hello").unwrap_err();
        assert!(error.contains("E_NO_RUN"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn script_echo_streams_and_closes_in_order() {
        let state = state();
        let run_id = state
            .run(3, 3, &spec("cmd", "echo hello"), Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = Vec::new();
        let mut closed = None;
        let ok = wait_until(Duration::from_secs(5), || {
            for take in state.take(true) {
                match take {
                    Take::Lines { lines: batch, .. } => {
                        lines.extend(batch.into_iter().map(|(_, text)| text.to_string()))
                    }
                    Take::Close { status, .. } => closed = Some(status),
                    _ => {}
                }
            }
            closed.is_some()
        });
        assert!(ok, "脚本未在 5 s 内结束");
        assert_eq!(closed, Some(RunStatus::Ok));
        assert!(lines.iter().any(|line| line.contains("hello")), "{lines:?}");
        assert!(run_id >= 1);
    }

    #[cfg(windows)]
    #[test]
    fn second_run_same_slot_is_rejected_while_running() {
        let state = state();
        let _ = state
            .run(
                4,
                4,
                &spec("cmd", "ping -n 6 127.0.0.1 >nul"),
                Some(Duration::from_secs(10)),
            )
            .unwrap();
        let error = state
            .run(4, 4, &spec("cmd", "echo second"), Some(Duration::from_secs(5)))
            .unwrap_err();
        assert!(error.contains("正在运行"), "{error}");
        state.kill(4).ok();
        state.close(4);
    }

    #[cfg(windows)]
    #[test]
    fn close_removes_tab_and_kills() {
        let state = state();
        let _ = state
            .run(
                5,
                5,
                &spec("cmd", "ping -n 10 127.0.0.1 >nul"),
                Some(Duration::from_secs(10)),
            )
            .unwrap();
        state.close(5);
        assert!(state.read(5, 0).is_none());
        assert_eq!(state.active_runs(), 0);
    }
}
