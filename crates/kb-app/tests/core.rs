//! `kb-app` 的核心测试：喂合成音频帧 → 分段 → fake ASR sidecar → `voice.result`。
//!
//! 需要本机 `python`（可用 `JNWS_PYTHON` 指定）。

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kb_app::{Core, CoreEvent, LinkState, VoiceEvent};
use kb_audio::{build_audio_ctl, build_audio_payload};
use kb_inject::{
    FocusProbe, InjectBackend, InjectMode, InjectOutcome, InjectPlan, InjectionActor,
    InjectionPhase,
};
use kb_protocol::{build_frame, AUDIO_FMT_ADPCM, TYPE_AUDIO_CTL, TYPE_AUDIO_DATA};
use kb_transport::{SidecarLaunch, UsbCfg};
use kb_voice::{AsrClient, AsrLaunch, TextInjector};

fn python() -> String {
    std::env::var("JNWS_PYTHON").unwrap_or_else(|_| "python".to_string())
}

fn python_available() -> bool {
    Command::new(python())
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn repo_path(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join(relative)
}

#[derive(Debug, Default, Clone)]
struct RecordingInjector {
    texts: Arc<Mutex<Vec<String>>>,
}

impl RecordingInjector {
    /// 同步路径实际注入过的文本（Actor 模式下应始终为空）。
    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }
}

impl TextInjector for RecordingInjector {
    fn inject_text(&mut self, text: &str) -> InjectOutcome {
        self.texts.lock().unwrap().push(text.to_string());
        InjectOutcome::success("none", text.chars().count())
    }
}

/// Actor 后端的 fake：不需要桌面，可切换「当前前台是不是上位机」。
#[derive(Debug, Default, Clone)]
struct FakeBackend {
    own: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl FakeBackend {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl FocusProbe for FakeBackend {
    fn is_own_process(&mut self, _hwnd: isize) -> bool {
        self.own.load(Ordering::SeqCst)
    }

    fn title(&mut self, _hwnd: isize) -> String {
        "记事本".to_string()
    }
}

impl InjectBackend for FakeBackend {
    fn foreground(&mut self) -> isize {
        if self.own.load(Ordering::SeqCst) {
            0x777
        } else {
            0x1234
        }
    }

    fn inject(&mut self, text: &str, _plan: InjectPlan, _target: isize) -> InjectOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        InjectOutcome::success("sendinput", text.chars().count())
    }
}

fn core() -> Core<RecordingInjector> {
    Core::new(SidecarLaunch::default())
}

fn asr_client() -> AsrClient {
    let fixture = repo_path("crates/kb-voice/tests/fixtures/fake_asr_sidecar.py");
    AsrClient::start(AsrLaunch::new(python(), fixture.display().to_string()))
        .expect("启动 fake ASR sidecar")
}

fn audio_ctl(event: u8, seg_id: u16) -> Vec<u8> {
    build_frame(TYPE_AUDIO_CTL, 0, seg_id, &build_audio_ctl(event, seg_id)).expect("组帧")
}

fn audio_data(block_seq: u16) -> Vec<u8> {
    let payload = build_audio_payload(AUDIO_FMT_ADPCM, block_seq, &[0u8; 160]);
    build_frame(TYPE_AUDIO_DATA, 0, block_seq, &payload).expect("组帧")
}

#[test]
fn link_state_starts_idle() {
    let core = core();
    let snapshot = core.snapshot();
    assert_eq!(snapshot.link.state, LinkState::Idle.as_str());
    assert_eq!(snapshot.voice.segments, 0);
    assert!(!snapshot.voice.enabled);
    assert!(!snapshot.voice.pending);
}

/// USB 连接失败要落到 `link.error`，并把 `kind` 记为 `usb`（UI 据此显示 USB 而不是 BLE）。
#[cfg(windows)]
#[test]
fn connect_usb_missing_port_reports_error_with_usb_kind() {
    let mut core = core();
    let error = core
        .connect_usb(UsbCfg {
            port: Some("COM199".to_string()),
            ..UsbCfg::default()
        })
        .expect_err("COM199 不应存在");
    assert_eq!(error.code(), "E_PORT_NOT_FOUND", "{error}");

    let snapshot = core.snapshot();
    assert_eq!(snapshot.link.state, LinkState::Error.as_str());
    assert_eq!(snapshot.link.kind, "usb");
    assert!(snapshot.link.last_error.is_some());
    assert!(!snapshot.keys.link_up, "连接失败不能把设备配置层标成已连接");
}

/// F12：启用语音要几十秒，快照必须能区分「没启用」和「正在启动」，
/// 否则 UI 的按钮会在下一次 1 s 轮询时被打回未启用。
#[test]
fn voice_pending_is_reported_in_snapshot() {
    let mut core = core();
    core.set_voice_starting(true);
    let snapshot = core.snapshot();
    assert!(snapshot.voice.pending);
    assert!(!snapshot.voice.enabled);
    assert!(core.voice_starting());

    core.set_voice_starting(false);
    assert!(!core.snapshot().voice.pending);
}

#[test]
fn frames_without_voice_produce_frame_batch_only() {
    if !python_available() {
        return;
    }
    let mut core = core();
    let _ = core.ingest(&audio_ctl(0, 1));
    // 帧批由 `poll()` 统一 flush（UI 侧 40 ms 节流的位置）。
    let events = core.poll();
    assert!(events
        .iter()
        .any(|event| matches!(event, CoreEvent::FrameBatch(_))));
    assert!(!events
        .iter()
        .any(|event| matches!(event, CoreEvent::VoiceResult(_))));

    let snapshot = core.snapshot();
    assert_eq!(snapshot.parser.frames, 1);
}

#[test]
fn segment_goes_through_asr_and_injection() {
    if !python_available() {
        eprintln!("skip: python 不可用");
        return;
    }
    let mut core = core();
    core.attach_voice(asr_client(), RecordingInjector::default());

    // 开段 → 2 个数据块 → 封段；fake ASR 回 "len=<body 字节>"。
    let mut events = Vec::new();
    events.extend(core.ingest(&audio_ctl(0, 7)));
    events.extend(core.ingest(&audio_data(0)));
    events.extend(core.ingest(&audio_data(1)));
    events.extend(core.ingest(&audio_ctl(1, 7)));

    let voice: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            CoreEvent::VoiceResult(payload) => Some(payload.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(voice.len(), 1, "封段应产出一次 voice.result");
    let result = &voice[0];
    assert_eq!(result.seg_id, 7);
    // 2 块 × 320 采样 × 2 B = 1280 B。
    assert_eq!(result.text, "len=1280");
    assert_eq!(result.audio_ms, 40);
    assert!(result.inject.ok, "注入应成功：{:?}", result.inject);

    let snapshot = core.snapshot();
    assert_eq!(snapshot.voice.segments, 1);
    assert_eq!(snapshot.voice.failures, 0);
    assert_eq!(snapshot.voice.last_text.as_deref(), Some("len=1280"));
    assert_eq!(snapshot.parser.frames, 4);
    assert_eq!(snapshot.parser.crc_err, 0);

    let event = events
        .iter()
        .find(|event| matches!(event, CoreEvent::VoiceResult(_)))
        .expect("voice.result");
    assert_eq!(event.name(), "voice-result");
    let payload = event.payload();
    assert_eq!(payload["seg_id"], 7);
    assert_eq!(payload["text"], "len=1280");
    assert_eq!(payload["inject"]["ok"], true);
}

#[test]
fn disconnect_resets_link_snapshot() {
    let mut core = core();
    // 没连接时 disconnect 也应幂等，并把状态归到 idle。
    core.disconnect().expect("disconnect 应幂等");
    assert_eq!(core.snapshot().link.state, LinkState::Idle.as_str());
}

#[test]
fn event_names_match_tauri_contract() {
    // Tauri 2 只接受字母数字和 `- / : _`；带 `.` 的 emit 会被拒绝（IllegalEventName）。
    let names = [
        "link-state",
        "frame-batch",
        "voice-result",
        "keys-state",
        "profile-updated",
        "app-error",
    ];
    for name in names {
        assert!(
            name.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '/' | ':' | '_')),
            "事件名 {name} 含 Tauri 不允许的字符"
        );
    }
    assert_eq!(LinkState::Connected.as_str(), "connected");
    assert_eq!(LinkState::Reconnecting.as_str(), "reconnecting");
}

#[test]
fn snapshot_serializes_with_frozen_field_names() {
    let core = core();
    let json = serde_json::to_value(core.snapshot()).expect("snapshot 序列化");
    assert!(json.get("revision").is_some());
    assert!(json.get("parser").is_some());
    assert!(json["parser"].get("crc_err").is_some());
    assert!(json["transport"].get("rx_bytes").is_some());
    assert_eq!(json["link"]["state"], "idle");
    assert_eq!(json["voice"]["enabled"], false);
}

// ---- Actor 接线（ADR-022 Phase 1）----

/// 挂上 fake Actor 的核心：同步 injector 只用于证明「没被调用」。
fn actor_core() -> (Core<RecordingInjector>, RecordingInjector, FakeBackend) {
    let recorder = RecordingInjector::default();
    let backend = FakeBackend::default();
    let mut core = Core::new(SidecarLaunch::default());
    core.attach_voice(asr_client(), recorder.clone());
    core.attach_injection(InjectionActor::spawn(backend.clone(), InjectMode::Auto));
    (core, recorder, backend)
}

/// 开段 → 2 个数据块 → 封段。
fn feed_segment(core: &mut Core<RecordingInjector>, seg_id: u16) {
    let _ = core.ingest(&audio_ctl(0, seg_id));
    let _ = core.ingest(&audio_data(0));
    let _ = core.ingest(&audio_data(1));
    let _ = core.ingest(&audio_ctl(1, seg_id));
}

/// 注入在 Actor 线程异步完成：轮询直到拿到 `voice.result`。
fn wait_voice(core: &mut Core<RecordingInjector>, timeout: Duration) -> Vec<VoiceEvent> {
    let deadline = Instant::now() + timeout;
    let mut found = Vec::new();
    loop {
        for event in core.poll() {
            if let CoreEvent::VoiceResult(payload) = event {
                found.push(payload);
            }
        }
        if !found.is_empty() {
            return found;
        }
        assert!(Instant::now() < deadline, "等待 voice.result 超时");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 等 Actor 处理完 `Start`（保证目标窗口在改前台之前已经记录）。
fn wait_listening(core: &mut Core<RecordingInjector>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while core.injection_status().map(|status| status.phase) != Some(InjectionPhase::Listening) {
        assert!(Instant::now() < deadline, "等待注入会话进入 listening 超时");
        let _ = core.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn actor_injects_and_emits_voice_result() {
    if !python_available() {
        eprintln!("skip: python 不可用");
        return;
    }
    let (mut core, recorder, backend) = actor_core();
    feed_segment(&mut core, 21);

    let voice = wait_voice(&mut core, Duration::from_secs(5));
    assert_eq!(voice.len(), 1, "一次封段只应产生一次 voice.result");
    assert_eq!(voice[0].seg_id, 21);
    assert_eq!(voice[0].text, "len=1280");
    assert!(voice[0].inject.ok, "注入应成功：{:?}", voice[0].inject);
    assert_eq!(voice[0].inject.mode, "sendinput");
    assert_eq!(backend.calls(), 1);
    // 证明注入走的是 Actor，而不是同步 `TextInjector`。
    assert!(recorder.texts().is_empty());

    let snapshot = core.snapshot();
    assert_eq!(snapshot.voice.segments, 1);
    assert_eq!(snapshot.voice.failures, 0);
    assert_eq!(snapshot.voice.last_text.as_deref(), Some("len=1280"));
}

#[test]
fn actor_reports_focus_lost_without_injecting() {
    if !python_available() {
        eprintln!("skip: python 不可用");
        return;
    }
    let (mut core, recorder, backend) = actor_core();

    // PTT 按下（目标=记事本），等 Actor 真的记下目标后再切回上位机。
    let _ = core.ingest(&audio_ctl(0, 22));
    wait_listening(&mut core, Duration::from_secs(5));
    backend.own.store(true, Ordering::SeqCst);

    let _ = core.ingest(&audio_data(0));
    let _ = core.ingest(&audio_data(1));
    let _ = core.ingest(&audio_ctl(1, 22));

    let voice = wait_voice(&mut core, Duration::from_secs(5));
    assert_eq!(voice.len(), 1);
    assert!(!voice[0].inject.ok);
    let error = voice[0].inject.error.clone().unwrap_or_default();
    assert!(error.contains("已不在前台"), "错误文案不对：{error}");
    assert_eq!(backend.calls(), 0, "焦点丢失时不得调用注入后端");
    assert!(recorder.texts().is_empty());
}

/// 点「应用」时本地 profile 必须先落盘：这里只验证 Core 的写路径与文件内容。
#[test]
fn profile_put_key_writes_default_json() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = repo_path("target/test-tmp").join(format!("kb-app-profile-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("profiles").join("default.json");

    let mut core: Core = Core::new(SidecarLaunch::default());
    core.attach_profile(kb_profile::ProfileStore::new(path.clone()))
        .unwrap();
    assert!(!path.exists(), "首次 attach 不应创建文件");

    let key = kb_app::ProfileKey {
        route: "deviceMacro".to_string(),
        name: Some("开发环境".to_string()),
        ..kb_app::ProfileKey::default()
    };
    let saved = core.profile_put_key(3, key.clone()).unwrap();
    assert_eq!(saved.keys.get(&3), Some(&key));
    assert!(path.exists(), "profile_put_key 必须落盘");

    let loaded = kb_profile::ProfileStore::new(path).load().unwrap();
    assert_eq!(loaded.profile.keys.get(&3), Some(&key));
}
