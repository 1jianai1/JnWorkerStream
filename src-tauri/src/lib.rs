//! Tauri 壳（P2c）：只做命令转发与事件 emit，业务全在 `kb-app`。
//!
//! 命令名在 Rust 侧是下划线形式（Tauri 不允许点号标识符），TS 侧按
//! `docs/interfaces.md` §2.1 的冻结名做一层薄映射（`link.connect` → `invoke("link_connect")`）。
//!
//! 注意：本机拉不到 Tauri 依赖，这个文件**未在本机编译验证**；
//! 可验证的部分（状态机、快照、事件载荷）都在 `crates/kb-app` 且有测试。

use std::collections::BTreeMap;
use std::sync::Mutex;

use kb_app::{ConsoleReadDto, ConsoleTabDto, Core, KeyConfigInput, KeysSnapshot, Profile, ProfileKey, Snapshot};
use kb_profile::ProfileStore;
use kb_transport::{BleCfg, TransportError, UsbCfg};
use serde::Serialize;
use tauri::{Emitter, Manager};

#[cfg(windows)]
mod dialogs;

/// 命令错误（`docs/interfaces.md` §1.4）。
#[derive(Debug, Serialize)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

impl CommandError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn lock() -> Self {
        Self::new("E_IO", "状态锁已损坏")
    }
}

impl From<TransportError> for CommandError {
    fn from(error: TransportError) -> Self {
        Self {
            code: error.code(),
            message: error.message(),
        }
    }
}

impl From<kb_sidecar::SidecarError> for CommandError {
    fn from(error: kb_sidecar::SidecarError) -> Self {
        Self {
            code: error.code(),
            message: error.to_string(),
        }
    }
}

struct AppState {
    core: Mutex<Core<kb_inject::Injector>>,
    /// 与 `Core` 共享的取消令牌；置位不需要拿 Core 锁，所以「终止连接」不会被连接流程阻塞。
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for AppState {
    fn default() -> Self {
        let mut core = Core::new(kb_transport::SidecarLaunch::default());
        // 本地 profile 必须在启动时挂载：KeysPage 的初始配置与键帽语义都从它来。
        match core.attach_profile(ProfileStore::default_store()) {
            Ok(Some(backup)) => {
                eprintln!("[profile] 原文件损坏，已备份到 {}", backup.display());
            }
            Ok(None) => {}
            Err(error) => {
                // 不阻断启动：UI 会收到 E_PROFILE_DISABLED，按键页转为只读提示。
                eprintln!("[profile] 加载失败：{error}");
            }
        }
        let cancel = core.cancel_handle();
        Self {
            core: Mutex::new(core),
            cancel,
        }
    }
}

#[tauri::command]
fn app_snapshot(state: tauri::State<'_, AppState>) -> Result<Snapshot, CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    Ok(core.snapshot())
}

#[tauri::command]
fn app_ping() -> serde_json::Value {
    serde_json::json!({ "pong": true, "ts_ms": now_ms() })
}

/// `link.connect` 的 USB 参数（`docs/interfaces.md` §2.2 `UsbCfg`）。
#[derive(Debug, Default, serde::Deserialize)]
struct UsbCfgDto {
    #[serde(default)]
    port: Option<String>,
    #[serde(default)]
    vid: Option<u16>,
    #[serde(default)]
    pid: Option<u16>,
    #[serde(default)]
    serial_number: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

impl UsbCfgDto {
    fn into_cfg(self) -> UsbCfg {
        UsbCfg {
            port: self.port.filter(|port| !port.trim().is_empty()),
            vid: self.vid.filter(|value| *value != 0),
            pid: self.pid.filter(|value| *value != 0),
            serial_number: self.serial_number.filter(|value| !value.trim().is_empty()),
            description: self.description.filter(|value| !value.trim().is_empty()),
        }
    }
}

/// `link.connect` 的 BLE 参数（`docs/interfaces.md` §2.2 `BleCfg`）。
#[derive(Debug, Default, serde::Deserialize)]
struct BleCfgDto {
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    paired_only: Option<bool>,
    #[serde(default)]
    scan_timeout_ms: Option<u32>,
}

impl BleCfgDto {
    fn into_cfg(self) -> BleCfg {
        BleCfg {
            address: self.address.filter(|value| !value.trim().is_empty()),
            name: self.name.filter(|value| !value.trim().is_empty()),
            paired_only: self.paired_only.unwrap_or(true),
            scan_timeout_ms: self.scan_timeout_ms.unwrap_or(6_000),
        }
    }
}

/// `usb.list_ports`：按 `device` 排序的 COM 口列表（含 VID/PID，便于前端标出本机键盘）。
///
/// SetupAPI 枚举要跑几十毫秒，放到 `spawn_blocking`，避免同步命令卡住 WebView。
#[tauri::command]
async fn usb_list_ports() -> Result<Vec<serde_json::Value>, CommandError> {
    tauri::async_runtime::spawn_blocking(|| {
        let ports = kb_transport::list_ports()?;
        Ok(ports
            .iter()
            .map(|port| {
                serde_json::json!({
                    "device": port.device,
                    "description": port.description,
                    "vid": port.vid,
                    "pid": port.pid,
                    "serial_number": port.serial_number,
                })
            })
            .collect())
    })
    .await
    .map_err(|error| CommandError::new("E_IO", format!("枚举线程异常：{error}")))?
}

/// `link.connect`：按 `kind` 选择 USB CDC 或 BLE，参数逐字段转成 `kb_transport` 类型。
///
/// 用 `async` + `spawn_blocking`：连接是阻塞调用（BLE 最长 `Core::DEFAULT_CONNECT_TIMEOUT` = 10 s，
/// USB 打开端口是毫秒级），放在主线程会把整个 WebView 卡住（点击无响应）。
/// 同步命令在 Tauri 里默认跑在主线程。
#[tauri::command]
async fn link_connect(
    kind: Option<String>,
    usb: Option<UsbCfgDto>,
    ble: Option<BleCfgDto>,
    app: tauri::AppHandle,
) -> Result<serde_json::Value, CommandError> {
    let kind = match kind.as_deref() {
        Some("usb") => "usb",
        Some("ble") => "ble",
        Some(other) => {
            return Err(CommandError::new(
                "E_INVALID_ARG",
                format!("kind 只能是 usb 或 ble，收到 {other}"),
            ))
        }
        None if usb.is_some() => "usb",
        None if ble.is_some() => "ble",
        None => return Err(CommandError::new("E_INVALID_ARG", "缺少 kind（usb | ble）")),
    };
    let usb = usb.unwrap_or_default().into_cfg();
    let ble = ble.unwrap_or_default().into_cfg();
    let use_usb = kind == "usb";

    let handle = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let mut core = state.core.lock().map_err(|_| CommandError::lock())?;
        let result = if use_usb {
            core.connect_usb(usb)
        } else {
            core.connect_ble(ble)
        };
        result
            .map(|link| {
                serde_json::json!({
                    "kind": link.kind.as_str(),
                    "state": link.state,
                    "address": link.address,
                    "mtu": link.mtu,
                    "max_payload": link.max_payload,
                    "opened_at_ms": link.opened_at_ms,
                })
            })
            .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError::new("E_IO", format!("连接线程异常：{error}")))?;
    joined
}

/// `link.cancel_connect`：连接中由 UI 调用，置位取消令牌。
///
/// 物理连接无法立刻中断，因此这里**立即返回**；连接流程在本次请求结束（≤10 s）后自行清理，
/// 并以 `E_CANCELLED` 结束，UI 先切到「已取消」不需要等它。
#[tauri::command]
fn link_cancel_connect(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
fn link_disconnect(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .disconnect()?;
    Ok(())
}

#[tauri::command]
fn link_reconnect_policy(auto: bool, state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .set_auto_reconnect(auto);
    Ok(())
}

/// `link.retry_now`：把下一次退避提前到当前时刻（UI 的「立即重试」）。
#[tauri::command]
fn link_retry(state: tauri::State<'_, AppState>) -> Result<bool, CommandError> {
    Ok(state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .retry_now())
}

#[tauri::command]
fn transport_stats(state: tauri::State<'_, AppState>) -> Result<serde_json::Value, CommandError> {
    let snapshot = state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .snapshot();
    Ok(serde_json::json!({
        "rx_bytes": snapshot.transport.rx_bytes,
        "tx_bytes": snapshot.transport.tx_bytes,
        "errors": snapshot.transport.errors,
        "reconnects": snapshot.transport.reconnects,
        "dropped": snapshot.transport.dropped,
        "last_error": snapshot.transport.last_error,
    }))
}

/// `voice.set_enabled`：`enabled=false` 只卸载语音链路，不影响收数。
///
/// 启动 ASR sidecar + 加载模型 + 预热最长各 60 s。这些动作**在 Core 锁之外**
/// 用 `spawn_blocking` 做，否则同步命令会卡住主线程、整个窗口无响应（模型 3–6 s）。
///
/// 启动窗口用 `Core::set_voice_starting(true)` 标出来，快照里的 `voice.pending`
/// 让 UI 显示「正在启动」而不是「未启用」；并发请求直接回 `E_BUSY`，避免连点起
/// 多个 python sidecar（每个都要加载一份模型）。
#[tauri::command]
async fn voice_set_enabled(
    enabled: bool,
    model_path: Option<String>,
    python: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), CommandError> {
    if !enabled {
        let state = app.state::<AppState>();
        state
            .core
            .lock()
            .map_err(|_| CommandError::lock())?
            .detach_voice();
        return Ok(());
    }
    {
        let state = app.state::<AppState>();
        let mut core = state.core.lock().map_err(|_| CommandError::lock())?;
        if core.voice_enabled() {
            return Ok(());
        }
        if core.voice_starting() {
            return Err(CommandError::new(
                "E_BUSY",
                "语音正在启动中（ASR 模型加载），请稍候",
            ));
        }
        core.set_voice_starting(true);
    }

    let program = python
        .or_else(|| std::env::var("JNWS_PYTHON").ok())
        .unwrap_or_else(|| "python".to_string());
    let script = asr_script();
    let handle = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || -> Result<(), CommandError> {
        let mut client = kb_voice::AsrClient::start(kb_voice::AsrLaunch::new(program, script))?;
        client.load(model_path.as_deref(), 0)?;
        client.warmup()?;

        let state = handle.state::<AppState>();
        let mut core = state.core.lock().map_err(|_| CommandError::lock())?;
        // 并发点两次「启用」时只挂一条链路；后完成的 client 在这里被 drop。
        if core.voice_enabled() {
            return Ok(());
        }
        core.attach_voice(client, kb_inject::Injector::new());
        // 注入走独立 Actor 线程（ADR-022）：poller 只投递 `Start/Final`，不再阻塞在
        // SendInput/剪贴板上。模式固定 `auto`；运行期切换属 Phase 2 的 set_injection_mode。
        #[cfg(windows)]
        core.attach_injection(kb_inject::InjectionActor::spawn_win32(
            kb_inject::InjectConfig::default(),
            kb_inject::InjectMode::Auto,
        ));
        Ok(())
    })
    .await;

    // 无论成功、失败还是线程 panic，都要关掉「启动中」，否则 UI 永远转圈。
    {
        let state = app.state::<AppState>();
        let mut core = state.core.lock().map_err(|_| CommandError::lock())?;
        core.set_voice_starting(false);
    }

    match joined {
        Ok(result) => result,
        Err(error) => Err(CommandError::new("E_IO", format!("语音线程异常：{error}"))),
    }
}

fn asr_script() -> String {
    std::env::var("JNWS_ASR_SCRIPT").unwrap_or_else(|_| {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.push("sidecars");
        path.push("asr");
        path.push("main.py");
        path.display().to_string()
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// `keys.get_state`：设备按键配置镜像（20 槽 + 在线/cfg_seq/MTU）。
#[tauri::command]
fn keys_get_state(state: tauri::State<'_, AppState>) -> Result<KeysSnapshot, CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    Ok(core.keys_snapshot())
}

/// `keys.pull`：重新拉取 INFO / KEYMAP / 20×GET（结果走 `keys-state` 事件）。
#[tauri::command]
fn keys_pull(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .keys_pull()
        .map_err(|message| CommandError::new("E_CFG", message))
}

/// `keys.apply`：单槽下发（SET → COMMIT → 回读校验）。
///
/// 立即返回 `queued`；最终结果通过 `keys-state` / `app-error` 事件回传。
#[tauri::command]
fn keys_apply(
    slot: u8,
    config: KeyConfigInput,
    state: tauri::State<'_, AppState>,
) -> Result<serde_json::Value, CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .keys_apply(slot, &config)
        .map_err(|message| CommandError::new("E_CFG", message))?;
    Ok(serde_json::json!({ "queued": true, "slot": slot }))
}

/// `keys.commit`：把 RAM 配置落盘。
#[tauri::command]
fn keys_commit(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .keys_commit()
        .map_err(|message| CommandError::new("E_CFG", message))
}

/// `keys.reset`：恢复出厂默认（随后自动 COMMIT）。
#[tauri::command]
fn keys_reset(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .keys_reset()
        .map_err(|message| CommandError::new("E_CFG", message))
}

/// `keys.set_ack`：调试用，关闭后收到事件不回 ACK（设备会重发 3 次）。
#[tauri::command]
fn keys_set_ack(auto: bool, state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .keys_set_ack(auto);
    Ok(())
}

/// `profile.get`：读取本地按键配置（`profiles/default.json`）。
#[tauri::command]
fn profile_get(state: tauri::State<'_, AppState>) -> Result<Profile, CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .profile_snapshot()
        .map_err(|message| CommandError::new("E_PROFILE", message))
}

/// `profile.put_key`：保存一个槽位到本地 profile（点「应用」时调用）。
///
/// 离线/MTU 不足时不允许写本地：本地 profile 只接受“已经能下发”的修改，
/// 避免下次连接被设备配置自动覆盖，造成看似保存成功。
#[tauri::command]
fn profile_put_key(
    slot: u8,
    key: ProfileKey,
    state: tauri::State<'_, AppState>,
) -> Result<Profile, CommandError> {
    let mut core = state.core.lock().map_err(|_| CommandError::lock())?;
    let keys = core.keys_snapshot();
    if !keys.online {
        return Err(CommandError::new(
            "E_OFFLINE",
            "设备未连接，连接后才能配置",
        ));
    }
    if !keys.mtu_ok {
        return Err(CommandError::new(
            "E_MTU_TOO_SMALL",
            "当前 MTU 不足，无法写设备配置",
        ));
    }
    core.profile_put_key(slot, key)
        .map_err(|message| CommandError::new("E_PROFILE", message))
}

/// `profile.put_layout`：保存键位标定表（`key_id -> slot`）。
#[tauri::command]
fn profile_put_layout(
    layout: BTreeMap<u8, u8>,
    state: tauri::State<'_, AppState>,
) -> Result<Profile, CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .profile_put_layout(layout)
        .map_err(|message| CommandError::new("E_PROFILE", message))
}

// ---- 脚本控制台（P2g，ADR-024） ----------------------------------------

fn console_error(message: String) -> CommandError {
    let code = if message.starts_with("E_NO_RUN") {
        "E_NO_RUN"
    } else if message.starts_with("E_BUSY") {
        "E_BUSY"
    } else if message.starts_with("E_NOT_SCRIPT") {
        "E_NOT_SCRIPT"
    } else {
        "E_CONSOLE"
    };
    CommandError::new(code, message)
}

/// `console.list`：全部 tab 元数据（不含行）。
#[tauri::command]
fn console_list(state: tauri::State<'_, AppState>) -> Result<Vec<ConsoleTabDto>, CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    Ok(core.console_tabs())
}

/// `console.read`：取 `seq > fromSeq` 的行（最多 2 000 行）。
#[tauri::command]
fn console_read(
    slot: u8,
    from_seq: Option<u64>,
    state: tauri::State<'_, AppState>,
) -> Result<ConsoleReadDto, CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    core.console_read(slot, from_seq.unwrap_or(0))
        .map_err(console_error)
}

/// `console.run`：手动试运行（跳过冷却，仍受同槽互斥）。
#[tauri::command]
fn console_run(
    slot: u8,
    state: tauri::State<'_, AppState>,
) -> Result<serde_json::Value, CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    let run_id = core.console_run(slot).map_err(console_error)?;
    Ok(serde_json::json!({ "runId": run_id }))
}

/// `console.input`：向脚本 stdin 写一行。
#[tauri::command]
fn console_input(
    slot: u8,
    text: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    core.console_input(slot, &text).map_err(console_error)
}

/// `console.kill`：终止运行，保留 tab 与输出。
#[tauri::command]
fn console_kill(slot: u8, state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    core.console_kill(slot).map_err(console_error)
}

/// `console.clear`：只清行。
#[tauri::command]
fn console_clear(slot: u8, state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    core.console_clear(slot);
    Ok(())
}

/// `console.close`：杀进程 + 删除会话。
#[tauri::command]
fn console_close(slot: u8, state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    let core = state.core.lock().map_err(|_| CommandError::lock())?;
    core.console_close(slot);
    Ok(())
}

/// `console.attach`：开启输出推送（页面挂载）。
#[tauri::command]
fn console_attach(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .console_attach();
    Ok(())
}

/// `console.detach`：停止输出推送（页面卸载）。
#[tauri::command]
fn console_detach(state: tauri::State<'_, AppState>) -> Result<(), CommandError> {
    state
        .core
        .lock()
        .map_err(|_| CommandError::lock())?
        .console_detach();
    Ok(())
}

/// `pick_path`：原生文件/文件夹选择框（键位页「浏览」）。
///
/// `mode = "folder"` 用于 `openPath`（它要的是路径/目录，不是具体文件）。
#[tauri::command]
fn pick_path(
    app: tauri::AppHandle,
    mode: String,
    kind: Option<String>,
) -> Result<Option<String>, CommandError> {
    #[cfg(windows)]
    {
        let owner = app
            .get_webview_window("main")
            .and_then(|window| window.hwnd().ok())
            .map(|handle| handle.0 as isize)
            .unwrap_or(0);
        let result = if mode == "folder" {
            dialogs::pick_folder(owner)
        } else {
            dialogs::pick_file(kind.as_deref().unwrap_or("all"), owner)
        };
        result.map_err(|message| CommandError::new("E_DIALOG", message))
    }
    #[cfg(not(windows))]
    {
        let _ = (&app, &mode, &kind);
        Err(CommandError::new(
            "E_NOT_IMPLEMENTED",
            "文件选择框目前仅 Windows 支持",
        ))
    }
}

/// `path_info`：拖入文件后确认是文件还是目录，并给出小写扩展名。
#[derive(Debug, serde::Serialize)]
struct PathInfo {
    path: String,
    is_dir: bool,
    ext: String,
}

#[tauri::command]
fn path_info(path: String) -> Result<PathInfo, CommandError> {
    let metadata = std::fs::metadata(&path)
        .map_err(|error| CommandError::new("E_IO", format!("读取路径失败：{error}")))?;
    let ext = std::path::Path::new(&path)
        .extension()
        .map(|value| value.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    Ok(PathInfo {
        path,
        is_dir: metadata.is_dir(),
        ext,
    })
}

/// `app_integrity`：当前进程完整性级别（High 时 Windows 会禁止从资源管理器拖入）。
#[derive(Debug, serde::Serialize)]
struct IntegrityInfo {
    level: Option<u32>,
    label: String,
    elevated: bool,
}

#[tauri::command]
fn app_integrity() -> IntegrityInfo {
    let level = kb_inject::current_integrity();
    IntegrityInfo {
        level,
        label: kb_inject::integrity_label(level).to_string(),
        elevated: level.map(|value| value >= 0x3000).unwrap_or(false),
    }
}

/// `clipboard_file_path`：读剪贴板里的第一个文件路径（管理员模式下的拖入替代方案）。
#[tauri::command]
fn clipboard_file_path() -> Result<Option<String>, CommandError> {
    #[cfg(windows)]
    {
        dialogs::clipboard_file_path()
            .map_err(|message| CommandError::new("E_CLIPBOARD", message))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// 10 ms 轮询核心，把事件按冻结名字 emit 给前端。
fn spawn_poller(app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("kb-app-poller".to_string())
        .spawn(move || loop {
            let events = {
                let state = app.state::<AppState>();
                // guard 先于 `state` 声明，drop 顺序保证它在 `state` 之前释放。
                let mut core = match state.core.lock() {
                    Ok(guard) => guard,
                    Err(_) => break,
                };
                core.poll()
            };
            for event in events {
                // Tauri 会校验事件名（只允许字母数字和 `- / : _`）；失败必须可见，
                // 不能静默吞掉，否则前端只会收到 1 s 一次的快照、看起来“没有动作”。
                if let Err(error) = app.emit(event.name(), event.payload()) {
                    eprintln!("emit {} 失败：{error}", event.name());
                }
            }
            std::thread::sleep(kb_app::POLL_INTERVAL);
        })
        .expect("启动 poller 失败");
}

/// WebView2 用户数据目录：默认放在**可执行文件旁边**（`cargo run` 时即
/// `target\debug\webview2-data`），不写 C 盘的 `%LOCALAPPDATA%`。
///
/// 原因：本机 `%LOCALAPPDATA%` 下建目录会被拒绝（`os error 5`），而工程目录可写；
/// 显式指定也便于排查 “0x800700AA 资源在使用中”（数据目录被占住时会上报）。
///
/// 优先级：`JNWS_WEBVIEW_DATA_DIR` → `<exe 所在目录>/webview2-data` → 系统临时目录。
fn webview_data_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("JNWS_WEBVIEW_DATA_DIR") {
        return std::path::PathBuf::from(dir);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.join("webview2-data");
        }
    }
    std::env::temp_dir().join("jnws-webview2")
}

pub fn run() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            app_snapshot,
            app_ping,
            usb_list_ports,
            link_connect,
            link_disconnect,
            link_reconnect_policy,
            link_retry,
            link_cancel_connect,
            transport_stats,
            voice_set_enabled,
            keys_get_state,
            keys_pull,
            keys_apply,
            keys_commit,
            keys_reset,
            keys_set_ack,
            profile_get,
            profile_put_key,
            profile_put_layout,
            console_list,
            console_read,
            console_run,
            console_input,
            console_kill,
            console_clear,
            console_close,
            console_attach,
            console_detach,
            pick_path,
            path_info,
            app_integrity,
            clipboard_file_path,
        ])
        .setup(|app| {
            #[cfg(windows)]
            {
                let integrity = kb_inject::current_integrity();
                eprintln!(
                    "[app] integrity={:?} ({})",
                    integrity,
                    kb_inject::integrity_label(integrity)
                );
                if integrity == Some(0x1000) {
                    eprintln!(
                        "[app] WARN: 当前进程是 Low 完整性（受限终端/沙箱），\
                         无法向普通应用注入；请从普通 PowerShell 或管理员 PowerShell 启动"
                    );
                }
            }
            let data_dir = webview_data_dir();
            if let Err(error) = std::fs::create_dir_all(&data_dir) {
                eprintln!("创建 WebView2 数据目录失败：{data_dir:?} {error}");
            }
            let _window = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("JnWorkerStream")
            .inner_size(1280.0, 800.0)
            .min_inner_size(900.0, 600.0)
            .center()
            .data_directory(data_dir.clone())
            .build()
            .map_err(|error| {
                eprintln!("创建主窗口失败（data_dir={data_dir:?}）：{error:?}");
                error
            })?;
            spawn_poller(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                if let Some(state) = window.try_state::<AppState>() {
                    if let Ok(core) = state.core.lock() {
                        core.shutdown_scripts();
                    }
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running JnWorkerStream");
}
