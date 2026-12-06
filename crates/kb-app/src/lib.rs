//! 应用核心（无 Tauri 依赖）：链路状态机 + 帧/分段路由 + 语音识别 + 事件与快照。
//!
//! 分层（`docs/architecture.md` §5、ADR-006）：
//!
//! - 本 crate 是**唯一状态源**：连接状态、解析统计、语音结果都在这里；
//! - `src-tauri` 只做三件事：命令转发、把 [`CoreEvent`] 原样 emit、把 [`Snapshot`] 原样返回；
//! - 事件名与字段遵循 `docs/interfaces.md` §2.3，快照遵循 §2.4。
//!
//! 为什么不在 `src-tauri` 里写：本机拉不到 Tauri 依赖，写在壳里等于无法编译验证。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kb_action::console::{TabInfo, Take, FLUSH_INTERVAL};
use kb_action::{ActionSpec, Dispatcher, RunStatus, SystemRunner};
use kb_audio::VoiceSession;
use kb_inject::{InjectionActor, InjectionEvent, InjectionHandle, InjectionStatus};
use kb_profile::ProfileStore;
use kb_protocol::{
    FrameParser, MAX_PAYLOAD, TYPE_AUDIO_CTL, TYPE_AUDIO_DATA, TYPE_KB_CFG_RSP, TYPE_KB_EVENT,
    TYPE_KB_EVENT_ACK,
};
use kb_transport::{
    BleCfg, LinkInfo, LinkTransport, SidecarLaunch, Transport, TransportCfg, TransportEvent, UsbCfg,
};
use kb_voice::{
    AsrClient, TextInjector, TranscribeFailure, Transcription, VoicePipeline, VoiceResult,
};
use serde::Serialize;

pub mod adopt;
pub mod devcfg;

pub use adopt::{AdoptReport, AdoptResult};
pub use devcfg::{DevEvent, DeviceConfig, KeyConfigInput, KeysSnapshot, SlotSnapshot, StepInput};
pub use kb_profile::{Profile, ProfileAction, ProfileKey, ProfileStep};

/// 本地 profile：读写器 + 内存副本（点「应用」才落盘）。
struct ProfileContext {
    store: ProfileStore,
    profile: Profile,
}

/// 一次 `poll()` 里最多处理的事件数，避免单帧卡住调用方。
pub const MAX_EVENTS_PER_POLL: usize = 512;

/// 链路状态（`link.state.state`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
    Error,
}

impl LinkState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Reconnecting => "reconnecting",
            Self::Disconnected => "disconnected",
            Self::Error => "error",
        }
    }
}

/// `link.state` 事件的载荷（`docs/interfaces.md` §2.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkSnapshot {
    pub revision: u64,
    pub state: &'static str,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_payload: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconnect_attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_ms: Option<u64>,
}

/// `frame.batch` 里的一条（音频 PCM 不出现，只放元数据）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FrameBrief {
    pub seq: u16,
    #[serde(rename = "type")]
    pub ty: u8,
    pub flags: u8,
    pub len: usize,
    pub at_ms: u64,
}

/// `frame.batch` 载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FrameBatch {
    pub revision: u64,
    pub dropped: u64,
    pub frames: Vec<FrameBrief>,
}

/// `voice.result` 载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceEvent {
    pub revision: u64,
    pub seg_id: i32,
    pub text: String,
    pub language: String,
    pub audio_ms: u64,
    pub latency_ms: u64,
    pub inject: InjectReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 注入结果（`voice.result.inject`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InjectReport {
    pub mode: &'static str,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 核心产出的事件；`name()` 即 Tauri 事件名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEvent {
    LinkState(LinkSnapshot),
    FrameBatch(FrameBatch),
    VoiceResult(VoiceEvent),
    /// 设备行为按键（`0x12`），已自动回 ACK。
    KeyEvent(KeyEventPayload),
    /// 设备配置镜像变化（拉取完成 / 下发校验通过 / 断链）。
    KeysState(KeysSnapshot),
    /// 已把设备配置合并进本地 profile（连接后自动执行一次）。
    ProfileUpdated(ProfileUpdatedPayload),
    /// 行为键触发的上位机动作（本期只记录，不执行）。
    KeyAction(KeyActionPayload),
    /// 脚本控制台（P2g，ADR-024）。
    Console(ConsoleEventPayload),
    Error {
        revision: u64,
        message: String,
    },
}

/// `key-event` 载荷（Tauri 事件名 `key-event`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyEventPayload {
    pub revision: u64,
    pub seq: u16,
    pub slot: u8,
    pub action_id: u8,
    pub pressed: bool,
    pub synthetic: bool,
    /// 同一 seq 的重发（去重后仍会 ACK）。
    pub duplicate: bool,
    pub dev_ms: u32,
    pub at_ms: u64,
}

/// `key-action` 载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyActionPayload {
    pub revision: u64,
    pub slot: u8,
    pub action_id: u8,
    pub pressed: bool,
    pub executed: bool,
    pub note: String,
}

/// `profile-updated` 载荷（连接后自动从设备同步本地 profile）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileUpdatedPayload {
    pub revision: u64,
    pub cfg_seq: u32,
    /// 绑定字段确实发生变化并写盘。
    pub changed: bool,
    pub updated_slots: Vec<u8>,
    pub skipped_slots: Vec<u8>,
    pub warnings: Vec<String>,
}

/// `console-event` 载荷：`kind` 区分 opened / output / closed / reset（ADR-024）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ConsoleEventPayload {
    Opened {
        revision: u64,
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
    Output {
        revision: u64,
        chunks: Vec<ConsoleChunk>,
    },
    Closed {
        revision: u64,
        slot: u8,
        run_id: u64,
        status: String,
        exit_code: Option<i32>,
        elapsed_ms: u64,
        dropped_lines: u64,
    },
    Reset {
        revision: u64,
        slot: u8,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleChunk {
    pub slot: u8,
    pub run_id: u64,
    pub stream: String,
    pub lines: Vec<ConsoleLineDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleLineDto {
    pub seq: u64,
    pub stream: String,
    pub text: String,
}

/// `console_list` / `console_read` 的 tab 形态（含该槽当前是否仍是脚本动作）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleTabDto {
    pub slot: u8,
    pub action_id: u8,
    pub title: String,
    pub shell: String,
    pub target: String,
    /// idle / running / ok / failed / timeout / killed
    pub status: String,
    pub runs: u32,
    pub dropped_lines: u64,
    pub run_id: Option<u64>,
    pub pid: Option<u32>,
    pub started_at_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub exit_code: Option<i32>,
    pub last_seq: u64,
    pub eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleReadDto {
    pub tab: ConsoleTabDto,
    pub lines: Vec<ConsoleLineDto>,
    pub last_seq: u64,
}

impl CoreEvent {
    /// Tauri 事件名。
    ///
    /// **不能带点号**：Tauri 2 的 `EventName` 只允许字母数字和 `- / : _`
    /// （`tauri/src/event/event_name.rs`），带 `.` 的 `emit` 会直接返回
    /// `IllegalEventName`。这里用连字符代替文档里的逻辑名 `link.state` 等（ADR-021）。
    pub fn name(&self) -> &'static str {
        match self {
            Self::LinkState(_) => "link-state",
            Self::FrameBatch(_) => "frame-batch",
            Self::VoiceResult(_) => "voice-result",
            Self::KeyEvent(_) => "key-event",
            Self::KeysState(_) => "keys-state",
            Self::ProfileUpdated(_) => "profile-updated",
            Self::KeyAction(_) => "key-action",
            Self::Console(_) => "console-event",
            Self::Error { .. } => "app-error",
        }
    }

    /// 给 Tauri `emit` 用的 JSON 载荷（字段名与 `docs/interfaces.md` §2.3 一致）。
    pub fn payload(&self) -> serde_json::Value {
        let encoded = match self {
            Self::LinkState(value) => serde_json::to_value(value).ok(),
            Self::FrameBatch(value) => serde_json::to_value(value).ok(),
            Self::VoiceResult(value) => serde_json::to_value(value).ok(),
            Self::KeyEvent(value) => serde_json::to_value(value).ok(),
            Self::KeysState(value) => serde_json::to_value(value).ok(),
            Self::ProfileUpdated(value) => serde_json::to_value(value).ok(),
            Self::KeyAction(value) => serde_json::to_value(value).ok(),
            Self::Console(value) => serde_json::to_value(value).ok(),
            Self::Error { revision, message } => {
                Some(serde_json::json!({ "revision": revision, "message": message }))
            }
        };
        encoded.unwrap_or(serde_json::Value::Null)
    }
}

/// 解析统计的对外形态（`Snapshot.parser`，字段名与 `docs/interfaces.md` §2.4 一致）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ParserSnapshot {
    pub frames: u64,
    pub bytes: u64,
    pub crc_err: u64,
    pub oversize: u64,
    pub unknown_type: u64,
    pub resync: u64,
    pub overflow: u64,
}

/// 传输统计的对外形态（`Snapshot.transport`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TransportSnapshot {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub errors: u64,
    pub reconnects: u64,
    pub dropped: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// 语音统计（`Snapshot.voice`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VoiceSnapshot {
    pub enabled: bool,
    /// 正在启动 ASR sidecar / 加载模型：此时 `enabled` 仍是 `false`。
    ///
    /// 首次启用要 3–60 s，期间 UI 必须能区分「没启用」和「正在启用」，
    /// 否则 1 s 一次的快照会把按钮打回未启用（F12）。
    pub pending: bool,
    pub segments: u64,
    pub interrupted: u64,
    pub failures: u64,
    pub last_text: Option<String>,
}

/// 快照（`docs/interfaces.md` §2.4 的子集；`check`/`recording`/`settings` 属后续阶段）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub revision: u64,
    pub link: LinkSnapshot,
    pub parser: ParserSnapshot,
    pub transport: TransportSnapshot,
    pub voice: VoiceSnapshot,
    /// 设备按键配置镜像（P2f）。
    pub keys: KeysSnapshot,
}

impl Default for LinkSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            state: "idle",
            kind: "usb",
            address: None,
            mtu: None,
            max_payload: None,
            last_error: None,
            reconnect_attempt: None,
            next_retry_ms: None,
        }
    }
}

/// 等 Actor 注入结果的语音段（`session_id` → 待回填的识别结果）。
#[derive(Debug, Clone)]
struct PendingVoice {
    seg_id: i32,
    text: String,
    audio_ms: u64,
    latency_ms: u64,
}

/// 应用核心。
pub struct Core<I: TextInjector = kb_inject::Injector> {
    transport: LinkTransport,
    parser: FrameParser,
    session: VoiceSession,
    voice: Option<VoicePipeline<I>>,
    /// 「启用语音」的启动窗口：sidecar/模型加载在 Core 锁之外进行，
    /// 这个标志让快照能告诉 UI「正在启动」，避免按钮被打回未启用。
    voice_starting: bool,
    /// 注入 Actor 句柄；存在时注入走独立线程，`VoicePipeline` 里的 injector 不再使用。
    injection: Option<InjectionHandle>,
    /// 持有 Actor 线程：`Core` 存活期间注入线程不退出。
    injection_actor: Option<InjectionActor>,
    /// 已提交但还没等到 Actor 结果的语音段。
    pending: HashMap<u64, PendingVoice>,
    /// 注入会话序号：每按一次 PTT +1，保证过期 `Final` 不会串到新会话。
    session_seq: u64,
    current_session: u64,
    link: LinkSnapshot,
    revision: u64,
    segments: u64,
    failures: u64,
    last_text: Option<String>,
    pending_frames: Vec<FrameBrief>,
    /// 设备按键配置桥接（事务会话 + 设备镜像）。
    devcfg: DeviceConfig,
    /// 本地按键 profile；`None` 时相关命令返回 `E_PROFILE_DISABLED`（单测不依赖磁盘）。
    profile: Option<ProfileContext>,
    /// HOST 动作执行器（独立线程；HOST 路由即执行）。
    actions: Dispatcher,
    /// 不在 `poll()` 里产生、但下一次 `poll()` 要带出的事件（例如 `connect_ble` 成功后）。
    pending_dev_events: Vec<DevEvent>,
    /// 上一次控制台输出合批的时间（ADR-024：80 ms 窗口）。
    last_console_flush: Instant,
    /// 取消令牌：命令层可以在**不拿 Core 锁**的情况下置位，从而打断「连接中」的等待。
    cancel: Arc<AtomicBool>,
    connect_timeout: Duration,
    /// USB 链路上设备可能仍在 BLE 模式（COM 口已枚举但 CDC 不响应）：
    /// 首次握手失败时在错误里补一句可操作的提示。
    usb_hint: bool,
}

impl<I: TextInjector> Core<I> {
    /// 手动连接的超时：连不上就自动结束，避免 UI 无限转圈。
    pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

    pub fn new(launch: SidecarLaunch) -> Self {
        Self {
            transport: LinkTransport::new(launch),
            parser: FrameParser::new(MAX_PAYLOAD),
            session: VoiceSession::new(),
            voice: None,
            voice_starting: false,
            injection: None,
            injection_actor: None,
            pending: HashMap::new(),
            session_seq: 0,
            current_session: 0,
            link: LinkSnapshot::default(),
            revision: 0,
            segments: 0,
            failures: 0,
            last_text: None,
            pending_frames: Vec::new(),
            devcfg: DeviceConfig::new(),
            profile: None,
            actions: Dispatcher::start(Box::new(SystemRunner)),
            pending_dev_events: Vec::new(),
            last_console_flush: Instant::now(),
            cancel: Arc::new(AtomicBool::new(false)),
            connect_timeout: Self::DEFAULT_CONNECT_TIMEOUT,
            usb_hint: false,
        }
    }

    /// 取消令牌句柄：命令层保存一份，点「终止连接」时直接置位，不需要抢 Core 锁。
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// 设置手动连接超时（默认 10 s）。
    pub fn set_connect_timeout(&mut self, timeout: Duration) {
        self.connect_timeout = timeout;
        self.transport.set_connect_timeout(timeout);
    }

    /// 挂上语音链路（ASR 客户端 + 注入器）；`None` 表示只收不识别。
    pub fn attach_voice(&mut self, client: AsrClient, injector: I) {
        self.voice = Some(VoicePipeline::new(client, injector));
        self.voice_starting = false;
    }

    pub fn detach_voice(&mut self) {
        self.voice = None;
        self.voice_starting = false;
        // 语音关了就不该再接受注入：Actor 一起停掉。
        self.detach_injection();
    }

    /// 标记「正在启动语音」。命令层在 `spawn_blocking` 前后各调一次。
    pub fn set_voice_starting(&mut self, starting: bool) {
        self.voice_starting = starting;
    }

    pub fn voice_starting(&self) -> bool {
        self.voice_starting
    }

    /// 挂上注入 Actor：之后的 `Final` 由独立线程执行，注入不再占用 `Core` 锁与 poller。
    ///
    /// 注入模式与后端的初始值由调用方（`src-tauri`）决定；运行期切换见后续
    /// `set_injection_mode` 命令（Phase 2）。
    pub fn attach_injection(&mut self, actor: InjectionActor) {
        self.injection = Some(actor.handle());
        self.injection_actor = Some(actor);
    }

    /// 停用 Actor。`shutdown_background` 不等待线程退出，避免 UI 线程被注入的 sleep 拖住。
    pub fn detach_injection(&mut self) {
        self.injection = None;
        self.pending.clear();
        if let Some(actor) = self.injection_actor.take() {
            actor.shutdown_background();
        }
    }

    /// 最近一次的注入状态（Actor 未挂载时为 `None`）。
    pub fn injection_status(&self) -> Option<InjectionStatus> {
        self.injection.as_ref().map(InjectionHandle::status)
    }

    pub fn voice_enabled(&self) -> bool {
        self.voice.is_some()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn link(&self) -> &LinkSnapshot {
        &self.link
    }

    /// `link.connect`（kind=ble）。
    ///
    /// 连接最多等 `connect_timeout`（默认 10 s）；期间用户点「终止连接」会把
    /// [`Self::cancel`] 置位，连接返回后立刻清理并回 `E_CANCELLED`。
    pub fn connect_ble(&mut self, cfg: BleCfg) -> Result<LinkInfo, kb_transport::TransportError> {
        self.connect_with(TransportCfg::Ble(cfg))
    }

    /// `link.connect`（kind=usb）。
    ///
    /// 与 BLE 走同一条握手路径：链路打开后立刻 `INFO → KEYMAP → 20×GET`，
    /// 之后的宏/行为配置与 `EVENT`/`EVENT_ACK` 与 BLE 完全一致（固件复用同一份协议）。
    ///
    /// `cfg` 没有指定端口或过滤条件时按本机键盘的 VID/PID 自动匹配，
    /// 这样拔插后 COM 口号变化也能重新打开。
    pub fn connect_usb(&mut self, cfg: UsbCfg) -> Result<LinkInfo, kb_transport::TransportError> {
        let mut cfg = cfg;
        if cfg.port.is_none() && !cfg.has_filter() {
            cfg = UsbCfg::jnkb();
        }
        self.connect_with(TransportCfg::Usb(cfg))
    }

    fn connect_with(
        &mut self,
        cfg: TransportCfg,
    ) -> Result<LinkInfo, kb_transport::TransportError> {
        let kind = match &cfg {
            TransportCfg::Usb(_) => "usb",
            TransportCfg::Ble(_) => "ble",
        };
        self.cancel.store(false, Ordering::SeqCst);
        self.transport.set_connect_timeout(self.connect_timeout);
        self.bump();
        self.link.state = LinkState::Connecting.as_str();
        self.link.kind = kind;
        self.link.last_error = None;
        self.usb_hint = kind == "usb";

        let result = self.transport.open(&cfg);
        if self.cancel.swap(false, Ordering::SeqCst) {
            let _ = self.transport.close();
            self.bump();
            self.link = LinkSnapshot {
                revision: self.revision,
                state: LinkState::Disconnected.as_str(),
                kind,
                ..LinkSnapshot::default()
            };
            return Err(kb_transport::TransportError::Cancelled);
        }

        match result {
            Ok(link) => {
                self.apply_link(&link);
                self.pending_dev_events
                    .extend(self.devcfg.on_link_up(link.mtu));
                Ok(link)
            }
            Err(error) => {
                self.bump();
                self.link.state = LinkState::Error.as_str();
                self.link.last_error = Some(error.message());
                Err(error)
            }
        }
    }

    /// `link.disconnect`（幂等）。
    pub fn disconnect(&mut self) -> Result<(), kb_transport::TransportError> {
        let kind = self.link.kind;
        let result = self.transport.close();
        self.bump();
        self.link = LinkSnapshot {
            revision: self.revision,
            kind,
            ..LinkSnapshot::default()
        };
        self.usb_hint = false;
        self.pending_dev_events.extend(self.devcfg.on_link_down());
        result
    }

    /// `link.reconnect_policy`。
    pub fn set_auto_reconnect(&mut self, auto: bool) {
        let mut policy = self.transport.reconnect_policy().clone();
        policy.auto = auto;
        self.transport.set_reconnect_policy(policy);
    }

    /// 立即重试（UI 的「立即重试」）。
    pub fn retry_now(&mut self) -> bool {
        self.transport.retry_now()
    }

    /// 驱动一次：把传输层事件转成核心事件。调用方按 10–50 ms 周期调用。
    pub fn poll(&mut self) -> Vec<CoreEvent> {
        // 先收 Actor 的注入结果：它可能在上一次 poll 之后完成。
        let mut events = self.drain_injection_events();
        // `connect_ble` 里已经排好的设备配置事件（拉取握手）。
        let pending = std::mem::take(&mut self.pending_dev_events);
        events.extend(self.emit_dev_events(pending));
        let transport_events = self.transport.events();
        for event in transport_events.into_iter().take(MAX_EVENTS_PER_POLL) {
            match event {
                TransportEvent::Bytes(bytes) => {
                    events.extend(self.ingest(&bytes));
                }
                TransportEvent::Disconnected { reason, detail } => {
                    self.bump();
                    self.link.state = LinkState::Disconnected.as_str();
                    self.link.last_error = detail.clone();
                    let kind = self.link.kind;
                    events.push(CoreEvent::LinkState(LinkSnapshot {
                        revision: self.revision,
                        kind,
                        ..self.link.clone()
                    }));
                    let dev = self.devcfg.on_link_down();
                    events.extend(self.emit_dev_events(dev));
                    let _ = reason;
                }
                TransportEvent::Reconnecting { attempt, delay_ms } => {
                    self.bump();
                    self.link.state = LinkState::Reconnecting.as_str();
                    self.link.reconnect_attempt = Some(attempt);
                    self.link.next_retry_ms = Some(delay_ms);
                    let kind = self.link.kind;
                    events.push(CoreEvent::LinkState(LinkSnapshot {
                        revision: self.revision,
                        kind,
                        ..self.link.clone()
                    }));
                }
                TransportEvent::Reconnected { link } => {
                    self.bump();
                    self.apply_link(&link);
                    let kind = self.link.kind;
                    events.push(CoreEvent::LinkState(LinkSnapshot {
                        revision: self.revision,
                        kind,
                        ..self.link.clone()
                    }));
                    // 重连后先重新拉取设备配置，避免拿旧镜像覆盖。
                    let dev = self.devcfg.on_link_up(link.mtu);
                    events.extend(self.emit_dev_events(dev));
                }
                TransportEvent::Error(error) => {
                    self.bump();
                    self.link.last_error = Some(error.message());
                    events.push(CoreEvent::Error {
                        revision: self.revision,
                        message: error.message(),
                    });
                }
            }
        }

        // 设备配置事务：每次 poll 最多推进一帧（不阻塞音频/语音）。
        let tick = self.devcfg.tick(now_ms());
        if let Some(frame) = tick.tx {
            if let Err(error) = self.transport.write_frame(&frame) {
                // 写失败不致命：会话会在超时后重发或最终失败。
                self.link.last_error = Some(error.message());
            }
        }
        events.extend(self.emit_dev_events(tick.events));

        // 动作执行结果（独立线程跑完的）在这里统一带出。
        while let Some(result) = self.actions.try_recv() {
            let revision = self.bump();
            events.push(CoreEvent::KeyAction(KeyActionPayload {
                revision,
                slot: result.slot,
                action_id: result.action_id,
                pressed: true,
                executed: result.ok,
                note: format!("{}（{} ms）", result.detail, result.elapsed_ms),
            }));
        }

        // 脚本控制台：元事件随时带出；输出仅在页面 attach 后按 80 ms 合批。
        self.pump_console(&mut events);

        if !self.pending_frames.is_empty() {
            events.push(CoreEvent::FrameBatch(FrameBatch {
                revision: self.revision,
                dropped: 0,
                frames: std::mem::take(&mut self.pending_frames),
            }));
        }
        // 本次 poll 里刚完成的识别可能已经把 `Final` 交给 Actor，再收一次。
        events.extend(self.drain_injection_events());
        events
    }

    // ---- 脚本控制台（P2g，ADR-024） ------------------------------------

    /// 该槽当前是否仍是"脚本动作"（键位页改动后 tab 仍保留，但不再产生新运行）。
    fn script_slot(&self, slot: u8) -> bool {
        self.profile
            .as_ref()
            .and_then(|ctx| ctx.profile.keys.get(&slot))
            .map(|key| key.route == "host" && key.action.kind == "script")
            .unwrap_or(false)
    }

    fn tab_dto(&self, tab: &TabInfo) -> ConsoleTabDto {
        ConsoleTabDto {
            slot: tab.slot,
            action_id: tab.action_id,
            title: tab.title.clone(),
            shell: tab.shell.clone(),
            target: tab.target.clone(),
            status: tab.status.as_str().to_string(),
            runs: tab.runs,
            dropped_lines: tab.dropped_lines,
            run_id: tab.run_id,
            pid: tab.pid,
            started_at_ms: tab.started_at_ms,
            elapsed_ms: tab.elapsed_ms,
            exit_code: tab.exit_code,
            last_seq: tab.last_seq,
            eligible: self.script_slot(tab.slot),
        }
    }

    pub fn console_tabs(&self) -> Vec<ConsoleTabDto> {
        self.actions
            .console()
            .list()
            .iter()
            .map(|tab| self.tab_dto(tab))
            .collect()
    }

    pub fn console_read(&self, slot: u8, from_seq: u64) -> Result<ConsoleReadDto, String> {
        let (tab, lines) = self
            .actions
            .console()
            .read(slot, from_seq)
            .ok_or_else(|| "E_NO_RUN: 无此会话".to_string())?;
        Ok(ConsoleReadDto {
            last_seq: tab.last_seq,
            tab: self.tab_dto(&tab),
            lines: lines
                .into_iter()
                .map(|line| ConsoleLineDto {
                    seq: line.seq,
                    stream: line.stream.as_str().to_string(),
                    text: line.text.to_string(),
                })
                .collect(),
        })
    }

    /// 手动试运行：只读本地 profile，不依赖设备在线。
    pub fn console_run(&self, slot: u8) -> Result<u64, String> {
        let action = self
            .profile
            .as_ref()
            .and_then(|ctx| ctx.profile.keys.get(&slot))
            .map(|key| key.action.clone())
            .filter(|action| action.kind == "script" && !action.target.trim().is_empty())
            .ok_or_else(|| "E_NOT_SCRIPT: 该槽不是脚本动作".to_string())?;
        let spec = ActionSpec::new(
            action.kind,
            action.target,
            action.args,
            action.shell,
            action.timeout_ms,
        )
        .with_name(action.name);
        self.actions.run_script(slot, slot, &spec, true)
    }

    pub fn console_input(&self, slot: u8, text: &str) -> Result<(), String> {
        self.actions.console().input(slot, text)
    }

    pub fn console_kill(&self, slot: u8) -> Result<(), String> {
        self.actions.console().kill(slot)
    }

    pub fn console_clear(&self, slot: u8) {
        self.actions.console().clear(slot);
    }

    pub fn console_close(&self, slot: u8) {
        self.actions.console().close(slot);
    }

    pub fn console_attach(&mut self) {
        self.actions.console().set_attach(true);
        self.last_console_flush = Instant::now();
    }

    pub fn console_detach(&mut self) {
        self.actions.console().set_attach(false);
    }

    /// 应用退出：终止全部脚本，避免孤儿进程。
    pub fn shutdown_scripts(&self) {
        self.actions.shutdown();
    }

    fn pump_console(&mut self, events: &mut Vec<CoreEvent>) {
        let console = Arc::clone(self.actions.console());
        if !console.attached() {
            // 页面没打开：只送 opened/closed（导航徽标用），输出留给 console_read。
            if !console.has_pending() {
                return;
            }
            for take in console.take(false) {
                self.emit_console(take, events);
            }
            return;
        }
        if self.last_console_flush.elapsed() < FLUSH_INTERVAL {
            return;
        }
        self.last_console_flush = Instant::now();
        let takes = console.take(true);
        self.emit_console_takes(takes, events);
    }

    /// 把一次 flush 的多组行合并成一条 `output` 事件（stdout/stderr 交错时不刷事件风暴）。
    fn emit_console_takes(&mut self, takes: Vec<Take>, events: &mut Vec<CoreEvent>) {
        let mut chunks: Vec<ConsoleChunk> = Vec::new();
        for take in takes {
            match take {
                Take::Lines {
                    slot,
                    run_id,
                    stream,
                    lines,
                } => {
                    chunks.push(ConsoleChunk {
                        slot,
                        run_id,
                        stream: stream.as_str().to_string(),
                        lines: lines
                            .into_iter()
                            .map(|(seq, text)| ConsoleLineDto {
                                seq,
                                stream: stream.as_str().to_string(),
                                text: text.to_string(),
                            })
                            .collect(),
                    });
                }
                other => {
                    self.flush_console_output(&mut chunks, events);
                    self.emit_console(other, events);
                }
            }
        }
        self.flush_console_output(&mut chunks, events);
    }

    fn flush_console_output(
        &mut self,
        chunks: &mut Vec<ConsoleChunk>,
        events: &mut Vec<CoreEvent>,
    ) {
        if chunks.is_empty() {
            return;
        }
        let revision = self.bump();
        events.push(CoreEvent::Console(ConsoleEventPayload::Output {
            revision,
            chunks: std::mem::take(chunks),
        }));
    }

    fn emit_console(&mut self, take: Take, events: &mut Vec<CoreEvent>) {
        match take {
            Take::Open {
                slot,
                run_id,
                run_no,
                action_id,
                title,
                shell,
                target,
                pid,
                at_ms,
            } => {
                let revision = self.bump();
                events.push(CoreEvent::Console(ConsoleEventPayload::Opened {
                    revision,
                    slot,
                    run_id,
                    run_no,
                    action_id,
                    title,
                    shell,
                    target,
                    pid,
                    at_ms,
                }));
            }
            Take::Lines {
                slot,
                run_id,
                stream,
                lines,
            } => {
                let revision = self.bump();
                events.push(CoreEvent::Console(ConsoleEventPayload::Output {
                    revision,
                    chunks: vec![ConsoleChunk {
                        slot,
                        run_id,
                        stream: stream.as_str().to_string(),
                        lines: lines
                            .into_iter()
                            .map(|(seq, text)| ConsoleLineDto {
                                seq,
                                stream: stream.as_str().to_string(),
                                text: text.to_string(),
                            })
                            .collect(),
                    }],
                }));
            }
            Take::Close {
                slot,
                run_id,
                action_id,
                status,
                exit_code,
                elapsed_ms,
                dropped_lines,
            } => {
                let revision = self.bump();
                events.push(CoreEvent::Console(ConsoleEventPayload::Closed {
                    revision,
                    slot,
                    run_id,
                    status: status.as_str().to_string(),
                    exit_code,
                    elapsed_ms,
                    dropped_lines,
                }));
                let revision = self.bump();
                events.push(CoreEvent::KeyAction(KeyActionPayload {
                    revision,
                    slot,
                    action_id,
                    pressed: true,
                    executed: status == RunStatus::Ok,
                    note: console_close_note(status, exit_code, elapsed_ms),
                }));
            }
            Take::Reset { slot } => {
                let revision = self.bump();
                events.push(CoreEvent::Console(ConsoleEventPayload::Reset {
                    revision,
                    slot,
                    reason: "overflow".to_string(),
                }));
            }
        }
    }

    /// 把设备配置层的内部事件转成 `CoreEvent`（统一在这里加 `revision`）。
    fn emit_dev_events(&mut self, dev_events: Vec<DevEvent>) -> Vec<CoreEvent> {
        let mut events = Vec::new();
        for event in dev_events {
            match event {
                DevEvent::KeyEvent {
                    seq,
                    slot,
                    action_id,
                    pressed,
                    synthetic,
                    dev_ms,
                    duplicate,
                } => {
                    let revision = self.bump();
                    let at_ms = now_ms();
                    events.push(CoreEvent::KeyEvent(KeyEventPayload {
                        revision,
                        seq,
                        slot,
                        action_id,
                        pressed,
                        synthetic,
                        duplicate,
                        dev_ms,
                        at_ms,
                    }));
                }
                DevEvent::PullComplete { cfg_seq, slots } => {
                    events.extend(self.adopt_device_profile(cfg_seq, &slots));
                }
                DevEvent::State => {
                    if self.devcfg.is_online() {
                        // 握手成功：不用再提示「设备可能还在 BLE 模式」。
                        self.usb_hint = false;
                    }
                    let revision = self.bump();
                    let mut keys = self.devcfg.snapshot();
                    keys.revision = revision;
                    events.push(CoreEvent::KeysState(keys));
                }
                DevEvent::Error(message) => {
                    let revision = self.bump();
                    let message = if self.usb_hint {
                        format!(
                            "{message}（USB 链路：COM 口已打开但设备未响应自定义帧，\
                             请确认 HID_MODE(PA40) 已拨到 USB 后重新连接）"
                        )
                    } else {
                        message
                    };
                    events.push(CoreEvent::Error { revision, message });
                }
                DevEvent::Action {
                    slot,
                    action_id,
                    pressed,
                } => {
                    let revision = self.bump();
                    let mut payload = KeyActionPayload {
                        revision,
                        slot,
                        action_id,
                        pressed,
                        executed: false,
                        note: String::new(),
                    };

                    if !pressed {
                        payload.note = "松开事件，不执行动作".to_string();
                    } else {
                        let action = self
                            .profile
                            .as_ref()
                            .and_then(|ctx| ctx.profile.keys.get(&slot))
                            .map(|key| key.action.clone())
                            .filter(|action| !action.target.trim().is_empty());
                        match action {
                            Some(action) => {
                                let spec = ActionSpec::new(
                                    action.kind,
                                    action.target,
                                    action.args,
                                    action.shell,
                                    action.timeout_ms,
                                )
                                .with_name(action.name);
                                // 脚本走控制台会话（不占动作队列），结果由 `console-event` 带出。
                                let outcome = if spec.kind == "script" {
                                    self.actions
                                        .run_script(slot, action_id, &spec, false)
                                        .map(|_| ())
                                } else {
                                    self.actions.dispatch(slot, action_id, spec)
                                };
                                match outcome {
                                    Ok(()) => {
                                        // 结果在下一个 poll 里带出，避免刷两条日志。
                                        continue;
                                    }
                                    Err(reason) => {
                                        payload.note = format!("动作未执行：{reason}");
                                    }
                                }
                            }
                            None => {
                                payload.note = "本地 profile 没有该槽的动作定义".to_string();
                            }
                        }
                    }
                    events.push(CoreEvent::KeyAction(payload));
                }
            }
        }
        events
    }

    /// 完整读回 20 槽后，把设备绑定合并进本地 profile 并原子落盘。
    ///
    /// 设备是绑定关系的权威；本地只保留设备没有的字段（名称、HOST 动作明细）。
    fn adopt_device_profile(
        &mut self,
        cfg_seq: u32,
        slots: &[Option<kb_devcfg::KeyCfg>],
    ) -> Vec<CoreEvent> {
        if slots.len() != kb_devcfg::SLOT_COUNT || slots.iter().any(Option::is_none) {
            let revision = self.bump();
            return vec![CoreEvent::Error {
                revision,
                message: format!(
                    "设备配置未读全（{} 槽，期望 {}），本次不覆盖本地 profile",
                    slots.iter().filter(|slot| slot.is_some()).count(),
                    kb_devcfg::SLOT_COUNT
                ),
            }];
        }

        let Some(context) = self.profile.as_mut() else {
            let revision = self.bump();
            return vec![CoreEvent::Error {
                revision,
                message: "E_PROFILE_DISABLED: 本地 profile 未初始化，跳过设备配置同步".to_string(),
            }];
        };

        let result = adopt::adopt_device_slots(&context.profile, slots, cfg_seq);
        let report = result.report.clone();
        let changed = result.changed;
        let saved = if changed {
            match context.store.save(&result.profile) {
                Ok(()) => {
                    context.profile = result.profile;
                    Ok(())
                }
                Err(error) => Err(error.to_string()),
            }
        } else {
            Ok(())
        };

        if let Err(error) = saved {
            let revision = self.bump();
            return vec![CoreEvent::Error {
                revision,
                message: format!("设备配置已读取，但本地 profile 保存失败：{error}"),
            }];
        }

        let revision = self.bump();
        vec![CoreEvent::ProfileUpdated(ProfileUpdatedPayload {
            revision,
            cfg_seq: report.cfg_seq,
            changed,
            updated_slots: report.updated,
            skipped_slots: report.skipped,
            warnings: report.warnings,
        })]
    }

    /// 处理一段原始字节（`poll()` 与测试共用）。
    pub fn ingest(&mut self, bytes: &[u8]) -> Vec<CoreEvent> {
        let mut events = Vec::new();
        let frames = self.parser.feed(bytes);
        let at_ms = now_ms();
        let mut completed: Vec<VoiceResult> = Vec::new();

        for frame in frames {
            self.pending_frames.push(FrameBrief {
                seq: frame.seq,
                ty: frame.ty,
                flags: frame.flags,
                len: frame.payload.len(),
                at_ms,
            });
            match frame.ty {
                TYPE_KB_CFG_RSP | TYPE_KB_EVENT | TYPE_KB_EVENT_ACK => {
                    let out = self.devcfg.on_frame(&frame);
                    if let Some(ack) = out.ack {
                        if let Err(error) = self.transport.write_frame(&ack) {
                            // ACK 写失败不致命：设备会重发，下次再 ACK。
                            self.link.last_error = Some(error.message());
                        }
                    }
                    events.extend(self.emit_dev_events(out.events));
                }
                TYPE_AUDIO_CTL => {
                    // 录音期间让出链路：只重发在途请求，不发起新的配置请求。
                    let recording = frame.payload.first() == Some(&0);
                    self.devcfg.set_paused(recording);
                    // PTT 按下（ev=0）：开一个新的注入会话。Actor 模式下由它自己记录
                    // 目标窗口；同步模式下仍由 `Injector` 记录。
                    if recording {
                        if self.injection.is_some() {
                            self.session_seq += 1;
                            self.current_session = self.session_seq;
                            let session = self.current_session;
                            if let Some(handle) = &self.injection {
                                if let Err(error) = handle.start(session) {
                                    let revision = self.bump();
                                    events.push(CoreEvent::Error {
                                        revision,
                                        message: format!("注入线程不可用：{error}"),
                                    });
                                }
                            }
                        } else if let Some(pipeline) = self.voice.as_mut() {
                            pipeline.begin_segment();
                        }
                    }
                    if let Some(segment) = self.session.on_ctl_frame(&frame, at_ms) {
                        if let Some(result) = self.handle_segment(&segment) {
                            completed.push(result);
                        }
                    }
                }
                TYPE_AUDIO_DATA => {
                    let _ = self.session.feed(&frame, at_ms);
                }
                _ => {}
            }
        }

        for result in completed {
            events.push(self.voice_event(result));
        }
        // Actor 的注入可能在这次 `ingest()` 内就完成（fake/短文本），顺手收掉。
        events.extend(self.drain_injection_events());
        events
    }

    /// 段结束：同步模式当场识别+注入；Actor 模式只做识别，把文本交给注入线程。
    ///
    /// 返回 `None` 表示「结果稍后由 Actor 事件回填」，这次不产出 `voice.result`。
    fn handle_segment(&mut self, segment: &kb_audio::AudioSegment) -> Option<VoiceResult> {
        self.segments += 1;
        if self.injection.is_none() {
            return Some(self.handle_segment_sync(segment));
        }

        let session = self.current_session;
        let transcription = match self.voice.as_mut() {
            Some(pipeline) => match pipeline.transcribe(segment) {
                Ok(value) => value,
                Err(TranscribeFailure::EmptyAudio) => {
                    self.failures += 1;
                    return Some(VoiceResult::skipped(segment.seg_id, "empty_audio"));
                }
                Err(TranscribeFailure::Asr(error)) => {
                    self.failures += 1;
                    return Some(VoiceResult::failed(segment.seg_id, error));
                }
            },
            None => return Some(VoiceResult::skipped(segment.seg_id, "voice_disabled")),
        };
        let Transcription {
            text,
            audio_ms,
            latency_ms,
            ..
        } = transcription;

        if text.trim().is_empty() {
            self.failures += 1;
            return Some(VoiceResult {
                seg_id: segment.seg_id,
                text,
                audio_ms,
                latency_ms,
                injected: None,
                note: Some("empty_text".to_string()),
            });
        }

        self.pending.insert(
            session,
            PendingVoice {
                seg_id: segment.seg_id,
                text: text.clone(),
                audio_ms,
                latency_ms,
            },
        );
        self.last_text = Some(text.clone());

        match self
            .injection
            .as_ref()
            .map(|handle| handle.final_text(session, &text))
        {
            Some(Err(error)) => {
                self.failures += 1;
                self.pending.remove(&session);
                Some(VoiceResult {
                    seg_id: segment.seg_id,
                    text: text.clone(),
                    audio_ms,
                    latency_ms,
                    injected: Some(kb_inject::InjectOutcome::failure(
                        "none",
                        text.chars().count(),
                        format!("注入队列不可用：{error}"),
                    )),
                    note: None,
                })
            }
            _ => None,
        }
    }

    /// 旧的同步路径（未挂 Actor 时使用，测试与降级用）。
    fn handle_segment_sync(&mut self, segment: &kb_audio::AudioSegment) -> VoiceResult {
        match self.voice.as_mut() {
            Some(pipeline) => {
                let result = pipeline.handle_segment(segment);
                if !result.is_ok() {
                    self.failures += 1;
                }
                if !result.text.is_empty() {
                    self.last_text = Some(result.text.clone());
                }
                result
            }
            None => VoiceResult::skipped(segment.seg_id, "voice_disabled"),
        }
    }

    /// 把 Actor 的 `Injected` 事件回填成 `voice.result`（其余事件留给 Phase 2 的注入状态事件）。
    fn drain_injection_events(&mut self) -> Vec<CoreEvent> {
        let Some(handle) = self.injection.clone() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        for event in handle.try_drain() {
            if let InjectionEvent::Injected(injected) = event {
                let Some(pending) = self.pending.remove(&injected.session_id) else {
                    continue;
                };
                let result = VoiceResult {
                    seg_id: pending.seg_id,
                    text: pending.text,
                    audio_ms: pending.audio_ms,
                    latency_ms: pending.latency_ms,
                    injected: Some(injected.outcome),
                    note: None,
                };
                events.push(self.voice_event(result));
            }
        }
        events
    }

    fn voice_event(&mut self, result: VoiceResult) -> CoreEvent {
        self.bump();
        let inject = match &result.injected {
            Some(outcome) => InjectReport {
                mode: outcome.method,
                ok: outcome.ok,
                error: outcome.error.clone(),
            },
            None => InjectReport {
                mode: "none",
                ok: false,
                error: result.note.clone(),
            },
        };
        CoreEvent::VoiceResult(VoiceEvent {
            revision: self.revision,
            seg_id: result.seg_id,
            text: result.text,
            language: "zh".to_string(),
            audio_ms: result.audio_ms,
            latency_ms: result.latency_ms,
            inject,
            note: result.note,
        })
    }

    fn apply_link(&mut self, link: &LinkInfo) {
        self.link.state = LinkState::Connected.as_str();
        self.link.kind = link.kind.as_str();
        self.link.address = Some(link.address.clone());
        self.link.mtu = Some(link.mtu);
        self.link.max_payload = Some(link.max_payload);
        self.link.last_error = None;
        self.link.reconnect_attempt = None;
        self.link.next_retry_ms = None;
    }

    fn bump(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    /// `app.snapshot`。
    pub fn snapshot(&self) -> Snapshot {
        let parser = self.parser.stats();
        let transport = self.transport.stats();
        let (received, _total, _missing) = self.session.stats();
        let _ = received;
        Snapshot {
            revision: self.revision,
            link: LinkSnapshot {
                revision: self.revision,
                ..self.link.clone()
            },
            parser: ParserSnapshot {
                frames: parser.frames,
                bytes: parser.bytes,
                crc_err: parser.crc_err,
                oversize: parser.oversize,
                unknown_type: parser.unknown_type,
                resync: parser.resync,
                overflow: parser.overflow,
            },
            transport: TransportSnapshot {
                rx_bytes: transport.rx_bytes,
                tx_bytes: transport.tx_bytes,
                errors: transport.errors,
                reconnects: transport.reconnects,
                dropped: transport.dropped,
                last_error: transport.last_error,
            },
            voice: VoiceSnapshot {
                enabled: self.voice.is_some(),
                pending: self.voice_starting,
                segments: self.segments,
                interrupted: self.session.interrupted(),
                failures: self.failures,
                last_text: self.last_text.clone(),
            },
            keys: self.keys_snapshot(),
        }
    }

    /// `keys.get_state` / `keys-state` 的载荷（revision 与核心一致）。
    pub fn keys_snapshot(&self) -> KeysSnapshot {
        let mut keys = self.devcfg.snapshot();
        keys.revision = self.revision;
        keys
    }

    /// `keys.pull`：重新拉取 INFO / KEYMAP / 20×GET。
    pub fn keys_pull(&mut self) -> Result<(), String> {
        self.devcfg.pull().map_err(|error| error.to_string())
    }

    /// `keys.apply`：单槽下发（SET → COMMIT → 回读校验，结果走 `keys-state`）。
    pub fn keys_apply(&mut self, slot: u8, input: &KeyConfigInput) -> Result<(), String> {
        self.devcfg
            .apply(slot, input)
            .map_err(|error| error.to_string())
    }

    /// `keys.commit`：把 RAM 里的配置落盘。
    pub fn keys_commit(&mut self) -> Result<(), String> {
        self.devcfg.commit().map_err(|error| error.to_string())
    }

    /// `keys.reset`：恢复出厂默认（会随后自动 COMMIT）。
    pub fn keys_reset(&mut self) -> Result<(), String> {
        self.devcfg.reset().map_err(|error| error.to_string())
    }

    // -- 本地 profile（profiles/default.json） --------------------------

    /// 挂载 profile 文件并读入内存。返回损坏备份路径（若有），供命令层提示用户。
    ///
    /// 只读不写：首次运行不会凭空创建 `default.json`（用户点「应用」才写）。
    pub fn attach_profile(&mut self, store: ProfileStore) -> Result<Option<PathBuf>, String> {
        let loaded = store.load().map_err(|error| error.to_string())?;
        self.profile = Some(ProfileContext {
            store,
            profile: loaded.profile,
        });
        Ok(loaded.backup)
    }

    /// 当前 profile 副本；未挂载时返回 `E_PROFILE_DISABLED`。
    pub fn profile_snapshot(&self) -> Result<Profile, String> {
        self.profile
            .as_ref()
            .map(|context| context.profile.clone())
            .ok_or_else(|| "E_PROFILE_DISABLED: 本地 profile 未初始化".to_string())
    }

    /// 写入一个槽位并立即落盘（点「应用」时调用）。
    pub fn profile_put_key(&mut self, slot: u8, key: ProfileKey) -> Result<Profile, String> {
        let context = self
            .profile
            .as_mut()
            .ok_or_else(|| "E_PROFILE_DISABLED: 本地 profile 未初始化".to_string())?;
        context
            .profile
            .put_key(slot, key)
            .map_err(|error| error.to_string())?;
        context
            .store
            .save(&context.profile)
            .map_err(|error| error.to_string())?;
        Ok(context.profile.clone())
    }

    /// 保存键位标定表（`key_id -> slot`）并落盘。
    pub fn profile_put_layout(
        &mut self,
        layout: std::collections::BTreeMap<u8, u8>,
    ) -> Result<Profile, String> {
        let context = self
            .profile
            .as_mut()
            .ok_or_else(|| "E_PROFILE_DISABLED: 本地 profile 未初始化".to_string())?;
        context
            .profile
            .put_layout(layout)
            .map_err(|error| error.to_string())?;
        context
            .store
            .save(&context.profile)
            .map_err(|error| error.to_string())?;
        Ok(context.profile.clone())
    }

    /// 替换动作执行后端（单测/调试用；生产用 `SystemRunner`）。
    pub fn set_action_runner(&mut self, runner: Box<dyn kb_action::Runner>) {
        self.actions = Dispatcher::start(runner);
    }

    /// 调试：是否自动回 `EVENT_ACK`（默认开）。
    pub fn keys_set_ack(&mut self, auto: bool) {
        self.devcfg.set_ack_auto(auto);
    }
}

impl<I: TextInjector> Drop for Core<I> {
    fn drop(&mut self) {
        let _ = self.transport.close();
    }
}

/// 轮询周期（`docs/architecture.md` §5.1）。
pub const POLL_INTERVAL: Duration = Duration::from_millis(10);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// 脚本结束时的 `key-action` 摘要（控制台正文里还有完整输出）。
fn console_close_note(status: RunStatus, exit_code: Option<i32>, elapsed_ms: u64) -> String {
    let reason = match status {
        RunStatus::Ok => "脚本完成".to_string(),
        RunStatus::Failed => match exit_code {
            Some(code) => format!("脚本退出码 {code}"),
            None => "脚本失败".to_string(),
        },
        RunStatus::Timeout => "脚本超时，已终止".to_string(),
        RunStatus::Killed => "脚本已终止".to_string(),
        RunStatus::Idle | RunStatus::Running => "脚本运行中".to_string(),
    };
    format!("{reason}（{elapsed_ms} ms）")
}

#[cfg(test)]
mod action_dispatch_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct FakeRunner(Arc<AtomicUsize>);

    impl kb_action::Runner for FakeRunner {
        fn run(&self, spec: &kb_action::ActionSpec) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(format!("fake {}", spec.target))
        }
    }

    fn core_with_profile(label: &str) -> (Core, Arc<AtomicUsize>) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-tmp")
            .join(format!("kb-app-action-{label}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        let mut core: Core = Core::new(SidecarLaunch::default());
        core.attach_profile(ProfileStore::new(dir.join("default.json")))
            .unwrap();
        core.profile_put_key(
            6,
            ProfileKey {
                route: "host".to_string(),
                action: ProfileAction {
                    kind: "launch".to_string(),
                    target: "fake.exe".to_string(),
                    ..ProfileAction::default()
                },
                ..ProfileKey::default()
            },
        )
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        core.set_action_runner(Box::new(FakeRunner(calls.clone())));
        (core, calls)
    }

    #[test]
    fn console_run_streams_output_and_close_event() {
        let (mut core, _) = core_with_profile("console-script");
        core.profile_put_key(
            6,
            ProfileKey {
                route: "host".to_string(),
                action: ProfileAction {
                    kind: "script".to_string(),
                    target: "echo hello-console".to_string(),
                    shell: "cmd".to_string(),
                    timeout_ms: 5_000,
                    ..ProfileAction::default()
                },
                ..ProfileKey::default()
            },
        )
        .unwrap();
        core.console_attach();
        let run_id = core.console_run(6).expect("脚本应启动");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut text = String::new();
        let mut closed = None;
        while std::time::Instant::now() < deadline && closed.is_none() {
            for event in core.poll() {
                if let CoreEvent::Console(payload) = event {
                    match payload {
                        ConsoleEventPayload::Output { chunks, .. } => {
                            for chunk in chunks {
                                for line in chunk.lines {
                                    text.push_str(&line.text);
                                    text.push('\n');
                                }
                            }
                        }
                        ConsoleEventPayload::Closed {
                            run_id: id, status, ..
                        } => closed = Some((id, status)),
                        _ => {}
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let (closed_id, status) = closed.expect("脚本未在 10 s 内结束");
        assert_eq!(closed_id, run_id);
        assert_eq!(status, "ok");
        assert!(text.contains("hello-console"), "未收到输出：{text}");
        assert!(core.console_tabs().iter().any(|tab| tab.slot == 6));
    }

    #[cfg(windows)]
    #[test]
    fn console_input_reaches_read_host_and_decodes_chinese() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let script = std::env::temp_dir().join(format!("jnws-readhost-{nanos}.ps1"));
        std::fs::write(&script, "$x = Read-Host\r\nWrite-Output ('GOT:' + $x)\r\n").unwrap();

        let (mut core, _) = core_with_profile("console-input");
        core.profile_put_key(
            6,
            ProfileKey {
                route: "host".to_string(),
                action: ProfileAction {
                    kind: "script".to_string(),
                    target: script.display().to_string(),
                    shell: "powershell".to_string(),
                    timeout_ms: 15_000,
                    ..ProfileAction::default()
                },
                ..ProfileKey::default()
            },
        )
        .unwrap();
        core.console_attach();
        core.console_run(6).expect("脚本应启动");
        // 等 PowerShell 起来并进入 Read-Host。
        std::thread::sleep(std::time::Duration::from_millis(800));
        core.console_input(6, "你好").expect("stdin 写入失败");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut text = String::new();
        let mut closed = false;
        while std::time::Instant::now() < deadline {
            for event in core.poll() {
                if let CoreEvent::Console(payload) = event {
                    match payload {
                        ConsoleEventPayload::Output { chunks, .. } => {
                            for chunk in chunks {
                                for line in chunk.lines {
                                    text.push_str(&line.text);
                                    text.push('\n');
                                }
                            }
                        }
                        ConsoleEventPayload::Closed { status, .. } => {
                            assert_eq!(status, "ok");
                            closed = true;
                        }
                        _ => {}
                    }
                }
            }
            if closed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        core.console_close(6);
        let _ = std::fs::remove_file(&script);
        assert!(closed, "脚本未在 10 s 内结束：{text}");
        assert!(text.contains("GOT:你好"), "stdin 或中文解码不一致：{text}");
    }

    #[test]
    fn console_run_rejects_non_script_action() {
        let (core, _) = core_with_profile("console-not-script");
        let error = core.console_run(6).unwrap_err();
        assert!(error.contains("E_NOT_SCRIPT"), "{error}");
    }

    #[test]
    fn console_event_payload_is_tagged_with_kind() {
        let event = CoreEvent::Console(ConsoleEventPayload::Reset {
            revision: 1,
            slot: 3,
            reason: "overflow".to_string(),
        });
        assert_eq!(event.name(), "console-event");
        let payload = event.payload();
        assert_eq!(payload["kind"], "reset");
        assert_eq!(payload["slot"], 3);
    }

    #[test]
    fn host_action_is_dispatched_without_blocking() {
        let (mut core, calls) = core_with_profile("enabled");
        let events = core.emit_dev_events(vec![DevEvent::Action {
            slot: 6,
            action_id: 6,
            pressed: true,
        }]);
        assert!(events.is_empty(), "动作结果应异步返回，不阻塞 poll");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut result = None;
        while std::time::Instant::now() < deadline {
            if let Some(next) = core.actions.try_recv() {
                result = Some(next);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let result = result.expect("动作结果超时");
        assert!(result.ok);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn pull_complete_adopts_device_config_and_saves_profile() {
        let (mut core, _) = core_with_profile("adopt");
        let path = core
            .profile
            .as_ref()
            .expect("profile")
            .store
            .path()
            .to_path_buf();

        let mut slots = vec![Some(kb_devcfg::KeyCfg::none()); kb_devcfg::SLOT_COUNT];
        slots[0] = Some(
            kb_devcfg::KeyCfg::hid(vec![kb_devcfg::HidStep::keyboard(0, 0, &[0x1F]).unwrap()])
                .unwrap(),
        );
        slots[6] = Some(kb_devcfg::KeyCfg::behavior(kb_devcfg::TRIG_PRESS, 6));

        let events = core.emit_dev_events(vec![DevEvent::PullComplete { cfg_seq: 77, slots }]);

        let updated = events
            .iter()
            .find_map(|event| match event {
                CoreEvent::ProfileUpdated(payload) => Some(payload),
                _ => None,
            })
            .expect("应产生 profile-updated");
        assert!(updated.changed);
        assert_eq!(updated.cfg_seq, 77);
        assert_eq!(updated.updated_slots.len(), kb_devcfg::SLOT_COUNT);
        assert!(updated.skipped_slots.is_empty());

        let profile = core.profile_snapshot().unwrap();
        assert_eq!(profile.last_synced_cfg_seq, Some(77));
        let passthrough = profile.keys.get(&0).expect("slot 0");
        assert_eq!(passthrough.route, "devicePassthrough");
        assert_eq!(passthrough.usage, "0x1F");
        let host = profile.keys.get(&6).expect("slot 6");
        assert_eq!(host.route, "host");
        assert_eq!(host.action.target, "fake.exe", "匹配的 action 明细必须保留");
        assert!(path.exists(), "adoption 后应写盘：{}", path.display());
    }

    #[test]
    fn missing_local_action_is_reported() {
        let (mut core, calls) = core_with_profile("missing");
        let events = core.emit_dev_events(vec![DevEvent::Action {
            slot: 7,
            action_id: 7,
            pressed: true,
        }]);
        match events.as_slice() {
            [CoreEvent::KeyAction(payload)] => {
                assert!(!payload.executed);
                assert!(payload.note.contains("没有该槽"));
            }
            other => panic!("应只产生一条 key-action，实际 {other:?}"),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
