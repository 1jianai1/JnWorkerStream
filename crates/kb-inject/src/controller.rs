//! Injection Actor：独立 OS 线程 + `tokio::sync::mpsc`，串行处理注入命令。
//!
//! 为什么不是 Tokio task：`SendInput`、剪贴板、`sleep` 都是阻塞调用，占住 worker
//! 会拖慢整个 Tauri runtime；而 `HWND` 等 Win32 状态也留在自己的线程里最简单。
//!
//! 调用方拿到 [`InjectionHandle`]（`Clone`），`try_send` 不阻塞：
//!
//! ```text
//! Core / Tauri command ──Start/Final/Cancel/SetMode──▶ Actor 线程
//!        ▲                                                  │
//!        └── try_drain(): Injected / Status ◀───────────────┘
//! ```
//!
//! Phase 1 只有 `Final`（ASR 不产出 Partial）；`Cancel` 之后队列里同
//! `session_id` 的消息会在处理时被丢弃。

use std::fmt;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc as tokio_mpsc;

use crate::backend::InjectBackend;
use crate::focus::{self, FocusCheck, FocusReject};
use crate::state::{InjectionState, InjectionStatus};
use crate::{plan, InjectMode, InjectOutcome, InjectPlan};

/// 队列容量：PTT 频率远低于此；满了说明调用方一直没消费。
pub const QUEUE_CAPACITY: usize = 64;

/// 入队失败（不阻塞调用方）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueError {
    /// 队列已满。
    Full,
    /// Actor 已退出。
    Closed,
}

impl fmt::Display for EnqueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(f, "注入队列已满"),
            Self::Closed => write!(f, "注入线程已退出"),
        }
    }
}

impl std::error::Error for EnqueueError {}

/// Actor 命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectionMsg {
    /// PTT 按下：记住当前外部目标窗口，开启新会话。
    Start { session_id: u64 },
    /// ASR 最终文本：注入它。
    Final { session_id: u64, text: String },
    /// 取消会话：队列里同 `session_id` 的 `Final` 全部丢弃。
    Cancel { session_id: u64 },
    /// 运行期切换模式（`auto` / `sendinput` / `clipboard` / `off`）。
    SetMode(InjectMode),
    /// 停止 Actor 线程。
    Shutdown,
}

/// 一次注入完成（成功或失败）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedEvent {
    pub session_id: u64,
    pub text_len: usize,
    pub outcome: InjectOutcome,
    /// 实际目标窗口标题（拒绝注入时为 `None`）。
    pub target_title: Option<String>,
    /// 是否因为焦点丢失而拒绝（对应 Phase 2 的 `focus-changed`）。
    pub focus_lost: bool,
}

/// Actor → 调用方的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectionEvent {
    Injected(InjectedEvent),
    Status(InjectionStatus),
}

/// 线程安全的句柄：可以跨 Tauri 命令/`Core`/测试线程克隆。
#[derive(Clone)]
pub struct InjectionHandle {
    tx: tokio_mpsc::Sender<InjectionMsg>,
    events: Arc<Mutex<std_mpsc::Receiver<InjectionEvent>>>,
    status: Arc<Mutex<InjectionStatus>>,
}

impl InjectionHandle {
    /// PTT 按下时调用。
    pub fn start(&self, session_id: u64) -> Result<(), EnqueueError> {
        self.send(InjectionMsg::Start { session_id })
    }

    /// 提交最终文本（非阻塞）。
    pub fn final_text(
        &self,
        session_id: u64,
        text: impl Into<String>,
    ) -> Result<(), EnqueueError> {
        self.send(InjectionMsg::Final {
            session_id,
            text: text.into(),
        })
    }

    /// 取消会话（非阻塞）。
    pub fn cancel(&self, session_id: u64) -> Result<(), EnqueueError> {
        self.send(InjectionMsg::Cancel { session_id })
    }

    pub fn set_mode(&self, mode: InjectMode) -> Result<(), EnqueueError> {
        self.send(InjectionMsg::SetMode(mode))
    }

    /// 最近一次发布的状态快照。
    pub fn status(&self) -> InjectionStatus {
        lock(&self.status).clone()
    }

    /// 取走当前已产生的事件（不阻塞）。
    pub fn try_drain(&self) -> Vec<InjectionEvent> {
        let receiver = lock(&self.events);
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        events
    }

    fn send(&self, msg: InjectionMsg) -> Result<(), EnqueueError> {
        self.tx.try_send(msg).map_err(|error| match error {
            tokio_mpsc::error::TrySendError::Full(_) => EnqueueError::Full,
            tokio_mpsc::error::TrySendError::Closed(_) => EnqueueError::Closed,
        })
    }
}

/// Actor 本体：持有线程句柄，`Drop` 时发 `Shutdown` 并等待线程结束。
pub struct InjectionActor {
    handle: InjectionHandle,
    join: Option<JoinHandle<()>>,
}

impl InjectionActor {
    /// 用任意后端启动（测试传 fake，生产传 `Win32Backend`）。
    pub fn spawn<B: InjectBackend + 'static>(backend: B, mode: InjectMode) -> Self {
        let (tx, mut rx) = tokio_mpsc::channel(QUEUE_CAPACITY);
        let (event_tx, event_rx) = std_mpsc::channel();
        let mut state = InjectionState::new(mode);
        let shared = Arc::new(Mutex::new(state.status()));
        let status = Arc::clone(&shared);

        let join = thread::Builder::new()
            .name("inject-actor".to_string())
            .spawn(move || run(backend, &mut state, &mut rx, event_tx, status))
            .expect("启动注入线程失败");

        Self {
            handle: InjectionHandle {
                tx,
                events: Arc::new(Mutex::new(event_rx)),
                status: shared,
            },
            join: Some(join),
        }
    }

    /// 生产入口：SendInput 优先 + 剪贴板兜底。
    #[cfg(windows)]
    pub fn spawn_win32(config: crate::InjectConfig, mode: InjectMode) -> Self {
        Self::spawn(crate::Win32Backend::new(config), mode)
    }

    pub fn handle(&self) -> InjectionHandle {
        self.handle.clone()
    }

    /// 停止 Actor 但**不阻塞调用线程**：`Shutdown` 发出后把 `join` 丢到后台线程。
    ///
    /// 用于 UI/命令线程：注入可能正卡在 `SendInput`/剪贴板的 `sleep` 上（最长数秒），
    /// 在这里 `join` 会冻结窗口。
    pub fn shutdown_background(mut self) {
        let _ = self.handle.send(InjectionMsg::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = thread::Builder::new()
                .name("inject-actor-join".to_string())
                .spawn(move || {
                    let _ = join.join();
                });
        }
    }
}

impl Drop for InjectionActor {
    fn drop(&mut self) {
        let _ = self.handle.send(InjectionMsg::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run<B: InjectBackend>(
    mut backend: B,
    state: &mut InjectionState,
    rx: &mut tokio_mpsc::Receiver<InjectionMsg>,
    events: std_mpsc::Sender<InjectionEvent>,
    status: Arc<Mutex<InjectionStatus>>,
) {
    // `blocking_recv` 只能在非 async 线程调用；本线程是 `thread::Builder` 起的。
    while let Some(msg) = rx.blocking_recv() {
        let injected = match msg {
            InjectionMsg::Start { session_id } => {
                let current = backend.foreground();
                // 只记录外部窗口；上位机自己不算目标。
                let (target, title) = if current != 0 && !backend.is_own_process(current) {
                    (Some(current), Some(backend.title(current)))
                } else {
                    (None, None)
                };
                state.begin(session_id, target, title);
                None
            }
            InjectionMsg::Final { session_id, text } => {
                if state.accept_final(session_id) {
                    Some(inject_final(
                        &mut backend,
                        state,
                        session_id,
                        &text,
                    ))
                } else {
                    None
                }
            }
            InjectionMsg::Cancel { session_id } => {
                state.cancel(session_id);
                None
            }
            InjectionMsg::SetMode(mode) => {
                state.set_mode(mode);
                None
            }
            InjectionMsg::Shutdown => break,
        };

        // 先更新共享快照，再发事件：调用方收到事件时 `status()` 已一致。
        let snapshot = state.status();
        *lock(&status) = snapshot.clone();
        if let Some(event) = injected {
            let _ = events.send(InjectionEvent::Injected(event));
        }
        let _ = events.send(InjectionEvent::Status(snapshot));
    }
}

fn inject_final<B: InjectBackend>(
    backend: &mut B,
    state: &mut InjectionState,
    session_id: u64,
    text: &str,
) -> InjectedEvent {
    let text_len = text.chars().count();
    let mode = state.mode();
    let plan = plan(mode, text_len);
    let stored = state.target();
    let mut focus_lost = false;

    let (outcome, target_title) = if text_len == 0 {
        (InjectOutcome::success("none", 0), None)
    } else if plan == InjectPlan::Off {
        (
            InjectOutcome::failure("none", text_len, "注入已关闭（voice.inject_mode=off）"),
            None,
        )
    } else {
        let current = backend.foreground();
        match focus::check(current, stored, backend) {
            FocusCheck::Rejected(reject) => {
                focus_lost = matches!(reject, FocusReject::FocusLost { .. });
                (
                    InjectOutcome::failure("none", text_len, focus::describe(&reject)),
                    None,
                )
            }
            FocusCheck::Ready {
                target,
                target_title,
            } => {
                let outcome = backend.inject(text, plan, target);
                (outcome, Some(target_title))
            }
        }
    };

    if outcome.ok {
        state.record_success(text);
    } else {
        state.record_failure(outcome.error.as_deref().unwrap_or("注入失败"));
    }

    // 真机手工验收用：Actor 路径的成败在这一行，成功时 `win::inject_at` 还会另打
    // `[inject] result`；焦点被拒时不会走到 Win32，所以只有这一行。
    eprintln!(
        "[inject] actor session={session_id} ok={} method={} chars={} focus_lost={} error={}",
        outcome.ok,
        outcome.method,
        outcome.chars,
        focus_lost,
        outcome.error.as_deref().unwrap_or("-"),
    );

    InjectedEvent {
        session_id,
        text_len,
        outcome,
        target_title,
        focus_lost,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::backend::FocusProbe;

    const OWN: isize = 0xAAA;
    const TARGET: isize = 0x1234;

    /// 记录型 fake：可控制前台窗口、是否本进程、是否密码框、是否失败与耗时。
    #[derive(Clone, Default)]
    struct FakeBackend {
        foreground: Arc<AtomicIsize>,
        own: Arc<AtomicBool>,
        sensitive: Arc<AtomicBool>,
        fail: Arc<AtomicBool>,
        delay_ms: u64,
        calls: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl FakeBackend {
        fn new(foreground: isize) -> Self {
            let fake = Self {
                delay_ms: 0,
                ..Self::default()
            };
            fake.foreground.store(foreground, Ordering::SeqCst);
            fake
        }

        fn with_delay(mut self, ms: u64) -> Self {
            self.delay_ms = ms;
            self
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn log(&self) -> Vec<String> {
            lock(&self.log).clone()
        }
    }

    impl FocusProbe for FakeBackend {
        fn is_own_process(&mut self, _hwnd: isize) -> bool {
            self.own.load(Ordering::SeqCst)
        }

        fn is_sensitive(&mut self, _hwnd: isize) -> bool {
            self.sensitive.load(Ordering::SeqCst)
        }

        fn title(&mut self, _hwnd: isize) -> String {
            "目标窗口".to_string()
        }
    }

    impl InjectBackend for FakeBackend {
        fn foreground(&mut self) -> isize {
            self.foreground.load(Ordering::SeqCst)
        }

        fn inject(&mut self, text: &str, _plan: InjectPlan, _target: isize) -> InjectOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            lock(&self.log).push(format!("S:{text}"));
            if self.delay_ms > 0 {
                thread::sleep(Duration::from_millis(self.delay_ms));
            }
            if self.fail.load(Ordering::SeqCst) {
                lock(&self.log).push("F".to_string());
                return InjectOutcome::failure("sendinput", 3, "部分成功：3/9 事件");
            }
            lock(&self.log).push(format!("E:{text}"));
            InjectOutcome::success("sendinput", text.chars().count())
        }
    }

    fn wait_injected(handle: &InjectionHandle, count: usize) -> Vec<InjectedEvent> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut found = Vec::new();
        while found.len() < count {
            for event in handle.try_drain() {
                if let InjectionEvent::Injected(event) = event {
                    found.push(event);
                }
            }
            assert!(
                Instant::now() < deadline,
                "等待注入事件超时：只收到 {} / {}",
                found.len(),
                count
            );
            thread::sleep(Duration::from_millis(5));
        }
        found
    }

    fn wait_phase(handle: &InjectionHandle, phase: crate::InjectionPhase) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while handle.status().phase != phase {
            assert!(
                Instant::now() < deadline,
                "等待 phase={} 超时（当前 {}）",
                phase.as_str(),
                handle.status().phase.as_str()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn final_only_injects_once_per_session() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        handle.final_text(1, "你好ab").unwrap();
        let events = wait_injected(&handle, 1);

        assert_eq!(events[0].session_id, 1);
        assert!(events[0].outcome.ok);
        assert_eq!(events[0].outcome.method, "sendinput");
        assert_eq!(events[0].outcome.chars, 4);
        assert_eq!(events[0].target_title.as_deref(), Some("目标窗口"));
        assert_eq!(fake.calls(), 1);

        let status = handle.status();
        assert_eq!(status.committed_len, 4);
        assert_eq!(status.injected_chars, 4);
        assert_eq!(status.phase, crate::InjectionPhase::Idle);
    }

    #[test]
    fn actor_serializes_concurrent_sessions() {
        let fake = FakeBackend::new(TARGET).with_delay(25);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let first = actor.handle();
        let second = actor.handle();

        let a = thread::spawn(move || {
            first.start(1).unwrap();
            first.final_text(1, "AAAAA").unwrap();
        });
        let b = thread::spawn(move || {
            second.start(2).unwrap();
            second.final_text(2, "BBBBB").unwrap();
        });
        a.join().unwrap();
        b.join().unwrap();

        let events = wait_injected(&actor.handle(), 2);
        assert_eq!(events.len(), 2);

        let log = fake.log();
        let expected_a = vec![
            "S:AAAAA".to_string(),
            "E:AAAAA".to_string(),
            "S:BBBBB".to_string(),
            "E:BBBBB".to_string(),
        ];
        let expected_b = vec![
            "S:BBBBB".to_string(),
            "E:BBBBB".to_string(),
            "S:AAAAA".to_string(),
            "E:AAAAA".to_string(),
        ];
        assert!(
            log == expected_a || log == expected_b,
            "两次注入不应交错：{log:?}"
        );
    }

    #[test]
    fn cancel_drops_queued_final_for_the_same_session() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        handle.cancel(1).unwrap();
        handle.final_text(1, "不该被注入").unwrap();

        // 取消后状态回到 idle；等一小会儿确认没有注入发生。
        thread::sleep(Duration::from_millis(80));
        assert_eq!(fake.calls(), 0);
        assert!(fake.log().is_empty());
        assert_eq!(handle.status().dropped, 1);
        assert_eq!(handle.status().phase, crate::InjectionPhase::Idle);
    }

    #[test]
    fn stale_session_is_dropped() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        handle.start(2).unwrap();
        handle.final_text(1, "上一条").unwrap();

        thread::sleep(Duration::from_millis(80));
        assert_eq!(fake.calls(), 0);
        assert_eq!(handle.status().dropped, 1);
    }

    #[test]
    fn focus_lost_never_injects_and_never_switches_back() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        wait_phase(&handle, crate::InjectionPhase::Listening);
        // 用户点回上位机：当前前台变成自己。
        fake.foreground.store(OWN, Ordering::SeqCst);
        fake.own.store(true, Ordering::SeqCst);
        handle.final_text(1, "你好").unwrap();

        let events = wait_injected(&handle, 1);
        assert!(events[0].focus_lost);
        assert!(!events[0].outcome.ok);
        assert_eq!(fake.calls(), 0, "焦点丢失时不得注入任何字符");
        assert!(events[0]
            .outcome
            .error
            .as_deref()
            .unwrap()
            .contains("已不在前台"));
        assert!(handle.status().phase == crate::InjectionPhase::Failed);
    }

    #[test]
    fn own_window_is_rejected_even_without_stored_target() {
        let fake = FakeBackend::new(OWN);
        fake.own.store(true, Ordering::SeqCst);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        handle.final_text(1, "你好").unwrap();

        let events = wait_injected(&handle, 1);
        assert!(!events[0].focus_lost);
        assert_eq!(fake.calls(), 0);
        assert!(events[0]
            .outcome
            .error
            .as_deref()
            .unwrap()
            .contains("上位机自己"));
    }

    #[test]
    fn sensitive_target_is_rejected() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        fake.sensitive.store(true, Ordering::SeqCst);
        handle.final_text(1, "密码").unwrap();

        let events = wait_injected(&handle, 1);
        assert_eq!(fake.calls(), 0);
        assert!(events[0]
            .outcome
            .error
            .as_deref()
            .unwrap()
            .contains("密码框"));
    }

    #[test]
    fn off_mode_does_not_touch_the_backend() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Off);
        let handle = actor.handle();

        handle.start(1).unwrap();
        handle.final_text(1, "你好").unwrap();

        let events = wait_injected(&handle, 1);
        assert_eq!(fake.calls(), 0);
        assert!(events[0]
            .outcome
            .error
            .as_deref()
            .unwrap()
            .contains("注入已关闭"));
    }

    #[test]
    fn partial_failure_is_not_retried() {
        let fake = FakeBackend::new(TARGET);
        fake.fail.store(true, Ordering::SeqCst);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.start(1).unwrap();
        handle.final_text(1, "123456789").unwrap();

        let events = wait_injected(&handle, 1);
        assert!(!events[0].outcome.ok);
        assert_eq!(events[0].outcome.chars, 3, "部分成功只报实际发送数");
        assert_eq!(fake.calls(), 1, "部分成功不得整段重发");
        assert_eq!(fake.log(), vec!["S:123456789".to_string(), "F".to_string()]);
    }

    #[test]
    fn set_mode_is_applied_to_later_finals() {
        let fake = FakeBackend::new(TARGET);
        let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
        let handle = actor.handle();

        handle.set_mode(InjectMode::Off).unwrap();
        handle.start(1).unwrap();
        handle.final_text(1, "你好").unwrap();

        let _ = wait_injected(&handle, 1);
        assert_eq!(fake.calls(), 0);
        assert_eq!(handle.status().mode, InjectMode::Off);
    }

    #[test]
    fn dropping_the_actor_shuts_the_thread_down() {
        let fake = FakeBackend::new(TARGET);
        let handle = {
            let actor = InjectionActor::spawn(fake.clone(), InjectMode::Auto);
            actor.handle()
        };
        // Actor 已 Drop（join 完成），队列关闭。
        assert_eq!(
            handle.start(9),
            Err(EnqueueError::Closed)
        );
    }
}
