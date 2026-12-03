//! 设备按键配置的桥接层（P2f）：把 `kb-devcfg` 的事务会话接到 `Core`。
//!
//! - 链路起来后自动：`INFO` → `KEYMAP`（MTU≥202）→ 20×`GET`；
//! - 应用配置：`SET` → `COMMIT` → `GET` 回读比对（按固件改写后的规范化期望）；
//! - 事件：去重后 emit，并立即回 `EVENT_ACK`；
//! - 录音期间暂停发起新请求（固件没有 busy 状态，靠主机让出链路）。
//!
//! 这里不含任何传输代码；`Core` 负责把 [`DevTick::tx`] / [`DevFrame::ack`] 写进链路。

use std::collections::HashMap;

use kb_devcfg::{
    decode_info, decode_key_cfg, decode_keymap, expected_key_cfg, validate_behavior,
    validate_macro, validate_slot, BehaviorSet, DevCfgError, HidStep, Info, KeyCfg, MsgHeader,
    Outcome, Request, Session, KIND_BEHAVIOR, KIND_CLEAR, KIND_MACRO, SLOT_COUNT, SLOT_NAMES,
    ST_OK, TRIG_PRESS, TRIG_RELEASE,
};
use kb_protocol::Frame;
use serde::{Deserialize, Serialize};

/// 下发配置的最小 MTU（宏 SET 帧 111 B，需要 `mtu-3 >= 111`）。
pub const MTU_MIN_CONFIG: u32 = 114;
/// 拉取 KEYMAP 的最小 MTU（响应帧 199 B）。
pub const MTU_MIN_KEYMAP: u32 = 202;

/// UI 下发的按键配置（与 `apps/desktop` 的 `KeyConfig` 对齐，由 Rust 做编码与校验）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyConfigInput {
    /// `none` / `passthrough` / `macro` / `host`（`local` 只读，不能下发）。
    pub route: String,
    #[serde(default)]
    pub usage: Option<u16>,
    #[serde(default)]
    pub modifier: Option<u8>,
    #[serde(default)]
    pub steps: Vec<StepInput>,
    #[serde(default)]
    pub action_id: Option<u8>,
    /// 行为键是否也发"松开"事件（默认只发按下）。
    #[serde(default)]
    pub trigger_release: bool,
}

/// 宏的一个步骤（键盘或消费键）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepInput {
    #[serde(default)]
    pub delay_ms: u16,
    /// `keyboard`（默认）或 `consumer`。
    #[serde(default = "default_report")]
    pub report: String,
    #[serde(default)]
    pub mods: u8,
    #[serde(default)]
    pub keys: Vec<u16>,
    #[serde(default)]
    pub usage: Option<u16>,
}

fn default_report() -> String {
    "keyboard".to_string()
}

/// 一个槽位在设备上的现状。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlotSnapshot {
    pub slot: u8,
    pub name: String,
    /// 是否已从设备读到（离线时为 false）。
    pub present: bool,
    /// 0 none / 1 hid / 2 host / 3 local。
    pub mode: u8,
    pub mode_name: String,
    pub trigger: u8,
    pub step_count: u8,
    pub action_id: u8,
}

/// `keys.state` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeysSnapshot {
    /// 由 `Core` 填写（与其它事件共用同一 revision 语义）。
    pub revision: u64,
    pub online: bool,
    pub link_up: bool,
    pub mtu: u32,
    pub mtu_ok: bool,
    pub cfg_seq: u32,
    pub names_known: bool,
    /// 队列 + 在途请求数。
    pub pending: u32,
    /// 被配置成 `host` 的键数（这些键在上位机离线时没有反应）。
    pub host_keys_count: u32,
    pub last_error: Option<String>,
    pub slots: Vec<SlotSnapshot>,
}

impl Default for KeysSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            online: false,
            link_up: false,
            mtu: 0,
            mtu_ok: false,
            cfg_seq: 0,
            names_known: false,
            pending: 0,
            host_keys_count: 0,
            last_error: None,
            slots: default_slots(None),
        }
    }
}

fn default_slots(names: Option<&[String]>) -> Vec<SlotSnapshot> {
    (0..SLOT_COUNT)
        .map(|slot| SlotSnapshot {
            slot: slot as u8,
            name: names
                .and_then(|names| names.get(slot).cloned())
                .unwrap_or_else(|| SLOT_NAMES[slot].to_string()),
            present: false,
            mode: 0,
            mode_name: "none".to_string(),
            trigger: 0,
            step_count: 0,
            action_id: 0,
        })
        .collect()
}

/// 桥接层产出的事件；`Core` 负责加 `revision` 并转成 Tauri 事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevEvent {
    KeyEvent {
        seq: u16,
        slot: u8,
        action_id: u8,
        pressed: bool,
        synthetic: bool,
        dev_ms: u32,
        duplicate: bool,
    },
    /// 需要重新发 `keys-state`。
    State,
    Error(String),
    /// 行为键按下（本期只记录，不执行外部程序）。
    Action {
        slot: u8,
        action_id: u8,
        pressed: bool,
    },
    /// 20 个槽位全部读完；上层可据此把设备配置镜像到本地 profile。
    ///
    /// 每次完整拉取只发一次（`pull_announced` 去重）；部分槽失败不会产生该事件。
    PullComplete {
        cfg_seq: u32,
        slots: Vec<Option<KeyCfg>>,
    },
}

/// 一次 `tick()` 的产出。
#[derive(Debug, Default)]
pub struct DevTick {
    pub tx: Option<Vec<u8>>,
    pub events: Vec<DevEvent>,
}

/// 一次收帧的产出。
#[derive(Debug, Default)]
pub struct DevFrame {
    pub ack: Option<Vec<u8>>,
    pub events: Vec<DevEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    InfoPull,
    InfoRefresh,
    Keymap,
    Get(u8),
    Set(u8),
    Commit,
    Verify(u8),
    Reset,
}

#[derive(Debug, Clone, Copy)]
struct ApplyCtx {
    slot: u8,
    expected: [u8; KeyCfg::LEN],
}

/// 设备配置状态机。
#[derive(Debug)]
pub struct DeviceConfig {
    session: Session,
    link_up: bool,
    online: bool,
    mtu: u32,
    info: Option<Info>,
    cfg_seq: u32,
    names: Option<Vec<String>>,
    slots: Vec<Option<KeyCfg>>,
    roles: HashMap<u16, Role>,
    pulled: usize,
    apply: Option<ApplyCtx>,
    last_error: Option<String>,
    ack_auto: bool,
    paused: bool,
    pulling: bool,
    /// 本次完整拉取是否已经发过 [`DevEvent::PullComplete`]。
    pull_announced: bool,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceConfig {
    pub fn new() -> Self {
        Self {
            session: Session::default(),
            link_up: false,
            online: false,
            mtu: 0,
            info: None,
            cfg_seq: 0,
            names: None,
            slots: vec![None; SLOT_COUNT],
            roles: HashMap::new(),
            pulled: 0,
            apply: None,
            last_error: None,
            ack_auto: true,
            paused: false,
            pulling: false,
            pull_announced: false,
        }
    }

    pub fn set_ack_auto(&mut self, auto: bool) {
        self.ack_auto = auto;
    }

    /// 录音/识别期间让出链路：只重发在途请求，不启动新请求。
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn is_online(&self) -> bool {
        self.online
    }

    /// 链路就绪：重置会话并开始拉取。
    pub fn on_link_up(&mut self, mtu: u32) -> Vec<DevEvent> {
        let mut events = Vec::new();
        self.session.clear();
        self.roles.clear();
        self.link_up = true;
        self.online = false;
        self.mtu = mtu;
        self.names = None;
        self.slots = vec![None; SLOT_COUNT];
        self.pulled = 0;
        self.apply = None;
        self.pulling = false;
        self.pull_announced = false;
        self.last_error = None;

        if mtu < MTU_MIN_CONFIG {
            self.last_error = Some(format!(
                "ATT MTU={mtu} 太小（<{MTU_MIN_CONFIG}），只能只读/无法下发；请用 USB 或让 PC 重新协商 MTU"
            ));
            events.push(DevEvent::Error(self.last_error.clone().unwrap()));
        }
        match self.session.enqueue(Request::info()) {
            Ok(seq) => {
                self.roles.insert(seq, Role::InfoPull);
                self.pulling = true;
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                events.push(DevEvent::Error(error.to_string()));
            }
        }
        events.push(DevEvent::State);
        events
    }

    pub fn on_link_down(&mut self) -> Vec<DevEvent> {
        self.link_up = false;
        self.online = false;
        self.pulling = false;
        self.apply = None;
        self.roles.clear();
        let mut events: Vec<DevEvent> = self
            .session
            .on_link_down()
            .into_iter()
            .filter_map(|outcome| match outcome {
                Outcome::Failed { .. } => Some(DevEvent::Error("链路已断开，请求作废".to_string())),
                _ => None,
            })
            .collect();
        events.push(DevEvent::State);
        events
    }

    /// 主动重新拉取（断线重连后/UI 刷新）。
    pub fn pull(&mut self) -> Result<(), DevCfgError> {
        if !self.link_up {
            return Err(DevCfgError::BadValue("链路未连接".to_string()));
        }
        if self.pulling {
            return Ok(());
        }
        self.pulling = true;
        let seq = self.session.enqueue(Request::info())?;
        self.roles.insert(seq, Role::InfoPull);
        Ok(())
    }

    /// 应用一个槽位：SET → COMMIT → GET 回读比对。
    pub fn apply(&mut self, slot: u8, input: &KeyConfigInput) -> Result<(), DevCfgError> {
        validate_slot(slot)?;
        if !self.link_up {
            return Err(DevCfgError::BadValue(
                "链路未连接，配置只保存在本机".to_string(),
            ));
        }
        if self.mtu < MTU_MIN_CONFIG {
            return Err(DevCfgError::BadValue(format!(
                "ATT MTU={} 太小（<{MTU_MIN_CONFIG}），无法下发",
                self.mtu
            )));
        }

        let (request, expected, kind) = build_request(slot, input)?;
        let set_seq = self.session.enqueue(request)?;
        self.roles.insert(set_seq, Role::Set(slot));
        let commit_seq = self.session.enqueue(Request::commit())?;
        self.roles.insert(commit_seq, Role::Commit);
        let verify_seq = self.session.enqueue(Request::get(slot))?;
        self.roles.insert(verify_seq, Role::Verify(slot));
        self.apply = Some(ApplyCtx { slot, expected });
        self.last_error = None;
        let _ = kind;
        Ok(())
    }

    pub fn commit(&mut self) -> Result<(), DevCfgError> {
        if !self.link_up {
            return Err(DevCfgError::BadValue("链路未连接".to_string()));
        }
        let seq = self.session.enqueue(Request::commit())?;
        self.roles.insert(seq, Role::Commit);
        Ok(())
    }

    pub fn reset(&mut self) -> Result<(), DevCfgError> {
        if !self.link_up {
            return Err(DevCfgError::BadValue("链路未连接".to_string()));
        }
        let seq = self.session.enqueue(Request::reset())?;
        self.roles.insert(seq, Role::Reset);
        Ok(())
    }

    pub fn tick(&mut self, now_ms: u64) -> DevTick {
        let tick = self.session.tick_gated(now_ms, !self.paused);
        let mut events = Vec::new();
        for outcome in tick.outcomes {
            self.handle_outcome(outcome, &mut events);
        }
        DevTick {
            tx: tick.tx,
            events,
        }
    }

    pub fn on_frame(&mut self, frame: &Frame) -> DevFrame {
        let mut result = DevFrame::default();
        let out = self.session.on_frame(frame);
        for outcome in out.outcomes {
            self.handle_outcome(outcome, &mut result.events);
        }
        if self.ack_auto {
            result.ack = out.ack;
        }
        result
    }

    fn handle_outcome(&mut self, outcome: Outcome, events: &mut Vec<DevEvent>) {
        match outcome {
            Outcome::Response { seq, header, body } => {
                let Some(role) = self.roles.remove(&seq) else {
                    return;
                };
                self.handle_response(role, header, body, events);
            }
            Outcome::Failed { seq, reason, .. } => {
                self.roles.remove(&seq);
                self.fail(format!("{reason}"), events);
            }
            Outcome::Event {
                seq,
                event,
                duplicate,
            } => {
                events.push(DevEvent::KeyEvent {
                    seq,
                    slot: event.slot,
                    action_id: event.action_id,
                    pressed: event.pressed(),
                    synthetic: event.synthetic(),
                    dev_ms: event.dev_ms,
                    duplicate,
                });
                if event.pressed() && !duplicate {
                    events.push(DevEvent::Action {
                        slot: event.slot,
                        action_id: event.action_id,
                        pressed: true,
                    });
                }
            }
        }
    }

    fn handle_response(
        &mut self,
        role: Role,
        header: MsgHeader,
        body: Vec<u8>,
        events: &mut Vec<DevEvent>,
    ) {
        match role {
            Role::InfoPull => {
                if header.status != ST_OK {
                    self.online = false;
                    self.pulling = false;
                    self.fail(status_error(header.status), events);
                    return;
                }
                let Some(info) = decode_info(&body) else {
                    self.pulling = false;
                    self.fail("INFO 响应长度错误".to_string(), events);
                    return;
                };
                self.info = Some(info);
                self.cfg_seq = info.cfg_seq;
                self.online = true;
                self.pulling = false;
                events.push(DevEvent::State);
                if self.mtu >= MTU_MIN_KEYMAP {
                    if let Ok(seq) = self.session.enqueue(Request::keymap()) {
                        self.roles.insert(seq, Role::Keymap);
                    }
                }
                if self.mtu >= MTU_MIN_CONFIG {
                    self.start_pull_slots();
                }
            }
            Role::InfoRefresh => {
                if header.status == ST_OK {
                    if let Some(info) = decode_info(&body) {
                        self.cfg_seq = info.cfg_seq;
                    }
                }
                events.push(DevEvent::State);
            }
            Role::Keymap => {
                if header.status == ST_OK {
                    let entries = decode_keymap(&body);
                    if !entries.is_empty() {
                        let mut names = SLOT_NAMES
                            .iter()
                            .map(|name| (*name).to_string())
                            .collect::<Vec<_>>();
                        for entry in entries {
                            if let Some(slot) = names.get_mut(usize::from(entry.slot)) {
                                if !entry.name.is_empty() {
                                    *slot = entry.name;
                                }
                            }
                        }
                        self.names = Some(names);
                        events.push(DevEvent::State);
                    }
                }
            }
            Role::Get(slot) => {
                if header.status != ST_OK {
                    self.last_error = Some(status_error(header.status));
                    events.push(DevEvent::State);
                    return;
                }
                if let Some(cfg) = decode_key_cfg(&body) {
                    if let Some(target) = self.slots.get_mut(usize::from(slot)) {
                        *target = Some(cfg);
                    }
                }
                self.pulled = self.pulled.saturating_add(1);
                if self.pulled >= SLOT_COUNT {
                    self.pulled = SLOT_COUNT;
                    if !self.pull_announced {
                        self.pull_announced = true;
                        events.push(DevEvent::PullComplete {
                            cfg_seq: self.cfg_seq,
                            slots: self.slots.clone(),
                        });
                    }
                    events.push(DevEvent::State);
                }
            }
            Role::Set(_slot) => {
                if header.status != ST_OK {
                    self.fail(status_error(header.status), events);
                }
            }
            Role::Commit => {
                if header.status != ST_OK {
                    self.fail(status_error(header.status), events);
                    return;
                }
                if let Ok(seq) = self.session.enqueue(Request::info()) {
                    self.roles.insert(seq, Role::InfoRefresh);
                }
            }
            Role::Verify(slot) => {
                if header.status != ST_OK {
                    self.fail(status_error(header.status), events);
                    return;
                }
                let Some(ctx) = self.apply else {
                    return;
                };
                if ctx.slot != slot || body.as_slice() != &ctx.expected[..] {
                    self.fail(
                        "回读不一致：设备未按写入生效（检查协议版本/字段规范化）".to_string(),
                        events,
                    );
                    return;
                }
                if let Some(target) = self.slots.get_mut(usize::from(slot)) {
                    *target = decode_key_cfg(&body);
                }
                self.apply = None;
                self.last_error = None;
                events.push(DevEvent::State);
            }
            Role::Reset => {
                if header.status != ST_OK {
                    self.fail(status_error(header.status), events);
                    return;
                }
                if let Ok(seq) = self.session.enqueue(Request::commit()) {
                    self.roles.insert(seq, Role::Commit);
                }
            }
        }
    }

    fn start_pull_slots(&mut self) {
        self.pulled = 0;
        self.pull_announced = false;
        for slot in 0..SLOT_COUNT {
            if let Ok(seq) = self.session.enqueue(Request::get(slot as u8)) {
                self.roles.insert(seq, Role::Get(slot as u8));
            }
        }
    }

    fn fail(&mut self, message: String, events: &mut Vec<DevEvent>) {
        self.last_error = Some(message.clone());
        self.apply = None;
        self.pulling = false;
        self.session.clear_queue();
        let pending = self.session.pending_seq();
        self.roles.retain(|seq, _| Some(*seq) == pending);
        events.push(DevEvent::Error(message));
        events.push(DevEvent::State);
    }

    pub fn snapshot(&self) -> KeysSnapshot {
        let host_keys_count = self
            .slots
            .iter()
            .filter(|slot| matches!(slot, Some(cfg) if cfg.mode == kb_devcfg::MODE_HOST))
            .count() as u32;
        let mut slots = default_slots(self.names.as_deref());
        for (index, cfg) in self.slots.iter().enumerate() {
            if let Some(cfg) = cfg {
                slots[index].present = true;
                slots[index].mode = cfg.mode;
                slots[index].mode_name = mode_name(cfg.mode).to_string();
                slots[index].trigger = cfg.trigger;
                slots[index].step_count = cfg.step_count;
                slots[index].action_id = cfg.action_id;
            }
        }
        KeysSnapshot {
            revision: 0,
            online: self.online,
            link_up: self.link_up,
            mtu: self.mtu,
            mtu_ok: self.mtu >= MTU_MIN_CONFIG,
            cfg_seq: self.cfg_seq,
            names_known: self.names.is_some(),
            pending: (self.session.queued() + usize::from(self.session.pending_seq().is_some()))
                as u32,
            host_keys_count,
            last_error: self.last_error.clone(),
            slots,
        }
    }

    pub fn info(&self) -> Option<Info> {
        self.info
    }
}

fn mode_name(mode: u8) -> &'static str {
    match mode {
        kb_devcfg::MODE_HID => "hid",
        kb_devcfg::MODE_HOST => "host",
        kb_devcfg::MODE_LOCAL => "local",
        _ => "none",
    }
}

fn status_error(status: u8) -> String {
    format!(
        "设备返回 {}（{}）",
        kb_devcfg::status_name(status),
        kb_devcfg::status_message(status)
    )
}

/// 把 UI 的 `KeyConfigInput` 转成请求 + 回读期望 + `kind`。
fn build_request(
    slot: u8,
    input: &KeyConfigInput,
) -> Result<(Request, [u8; KeyCfg::LEN], u8), DevCfgError> {
    let route = input.route.trim().to_ascii_lowercase();
    match route.as_str() {
        "none" => {
            let cfg = KeyCfg::none();
            Ok((
                Request::clear(slot),
                expected_key_cfg(KIND_CLEAR, &cfg),
                KIND_CLEAR,
            ))
        }
        "passthrough" => {
            let usage = input
                .usage
                .ok_or_else(|| DevCfgError::BadValue("直通模式需要 usage".to_string()))?;
            if usage == 0 || usage > 0xFF {
                return Err(DevCfgError::BadValue(format!(
                    "键盘 usage 0x{usage:04X} 必须在 1..=0xFF"
                )));
            }
            let step = HidStep::keyboard(0, input.modifier.unwrap_or(0), &[usage as u8])?;
            let cfg = KeyCfg::hid(vec![step])?;
            validate_macro(&cfg)?;
            Ok((
                Request::set_macro(slot, &cfg),
                expected_key_cfg(KIND_MACRO, &cfg),
                KIND_MACRO,
            ))
        }
        "macro" => {
            let mut steps = Vec::with_capacity(input.steps.len());
            for step in &input.steps {
                let report = step.report.trim().to_ascii_lowercase();
                if report == "consumer" {
                    let usage = step
                        .usage
                        .ok_or_else(|| DevCfgError::BadValue("消费键步骤需要 usage".to_string()))?;
                    steps.push(HidStep::consumer(step.delay_ms, usage));
                } else {
                    let mut keys = Vec::with_capacity(step.keys.len());
                    for key in &step.keys {
                        if *key == 0 || *key > 0xFF {
                            return Err(DevCfgError::BadValue(format!(
                                "键盘 usage 0x{key:04X} 必须在 1..=0xFF"
                            )));
                        }
                        keys.push(*key as u8);
                    }
                    steps.push(HidStep::keyboard(step.delay_ms, step.mods, &keys)?);
                }
            }
            let cfg = KeyCfg::hid(steps)?;
            validate_macro(&cfg)?;
            Ok((
                Request::set_macro(slot, &cfg),
                expected_key_cfg(KIND_MACRO, &cfg),
                KIND_MACRO,
            ))
        }
        "host" => {
            let action_id = input.action_id.unwrap_or(slot);
            let trigger = TRIG_PRESS
                | if input.trigger_release {
                    TRIG_RELEASE
                } else {
                    0
                };
            let behavior = BehaviorSet::new(trigger, action_id);
            validate_behavior(&behavior)?;
            let cfg = KeyCfg::behavior(trigger, action_id);
            Ok((
                Request::set_behavior(slot, &behavior),
                expected_key_cfg(KIND_BEHAVIOR, &cfg),
                KIND_BEHAVIOR,
            ))
        }
        "local" => Err(DevCfgError::BadValue(
            "LOCAL（本机功能，如 PTT）只读，不能下发".to_string(),
        )),
        other => Err(DevCfgError::BadValue(format!("未知路由：{other}"))),
    }
}

// 让 `KIND_SYS/OP_*` 的导入在文档与未来扩展中保持可见（避免 unused 警告）。
#[cfg(test)]
mod tests {
    use super::*;
    use kb_devcfg::{DeviceEvent, KIND_SYS, OP_GET, OP_INFO, OP_KEYMAP};
    use kb_protocol::{
        build_frame, Frame, FrameParser, FRAME_FLAG_ACK, TYPE_KB_CFG_RSP, TYPE_KB_EVENT,
    };

    fn parse(bytes: &[u8]) -> Frame {
        FrameParser::default().feed(bytes).pop().expect("frame")
    }

    fn rsp(seq: u16, kind: u8, op: u8, status: u8, body: &[u8]) -> Vec<u8> {
        let header = MsgHeader::new(kind, op, 0, status, body.len() as u16);
        let mut payload = header.to_bytes().to_vec();
        payload.extend_from_slice(body);
        build_frame(TYPE_KB_CFG_RSP, 0, seq, &payload).unwrap()
    }

    fn slot_hex(usage: u8) -> [u8; 92] {
        let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[usage]).unwrap()]).unwrap();
        kb_devcfg::encode_key_cfg(&cfg)
    }

    /// 自动应答：根据请求 payload 的 `kind/op` 造响应。
    fn auto_respond(frame: &Frame) -> Vec<u8> {
        let header = MsgHeader::from_bytes(&frame.payload).expect("hdr");
        let body = match (header.kind, header.op) {
            (KIND_SYS, OP_INFO) => kb_devcfg::encode_info(&Info {
                proto_ver: 1,
                slot_count: 20,
                max_steps: 8,
                max_keys: 6,
                fw_build: 1,
                reserved: 0,
                cfg_seq: 42,
            })
            .to_vec(),
            (KIND_SYS, OP_KEYMAP) => {
                let mut body = vec![0u8; SLOT_COUNT * 9];
                for slot in 0..SLOT_COUNT {
                    body[slot * 9] = slot as u8;
                    let name = SLOT_NAMES[slot].as_bytes();
                    body[slot * 9 + 1..slot * 9 + 1 + name.len()].copy_from_slice(name);
                }
                body
            }
            (KIND_SYS, OP_GET) => slot_hex(0x1F).to_vec(),
            _ => Vec::new(),
        };
        rsp(frame.seq, header.kind, header.op, ST_OK, &body)
    }

    /// 把一次会话跑到空闲：tick → 取 tx → 自动应答。
    fn run_to_idle(cfg: &mut DeviceConfig, now: &mut u64) -> Vec<DevEvent> {
        let mut events = Vec::new();
        for _ in 0..200 {
            let tick = cfg.tick(*now);
            events.extend(tick.events);
            if let Some(tx) = tick.tx {
                let frame = parse(&tx);
                let response = auto_respond(&frame);
                let out = cfg.on_frame(&parse(&response));
                events.extend(out.events);
                *now += 1;
            } else if cfg.snapshot().pending == 0 {
                break;
            } else {
                *now += 1;
            }
        }
        events
    }

    #[test]
    fn link_up_pulls_info_keymap_and_all_slots() {
        let mut cfg = DeviceConfig::new();
        let events = cfg.on_link_up(247);
        assert!(events.iter().any(|event| matches!(event, DevEvent::State)));
        // 自动拉取已经排队时，手动 pull 不应再排一条。
        cfg.pull().expect("重复拉取应被合并");
        assert_eq!(cfg.snapshot().pending, 1);

        let mut now = 0u64;
        let events = run_to_idle(&mut cfg, &mut now);
        assert!(!events.is_empty());

        let snapshot = cfg.snapshot();
        assert!(snapshot.online);
        assert!(snapshot.names_known);
        assert_eq!(snapshot.mtu, 247);
        assert_eq!(snapshot.cfg_seq, 42);
        assert_eq!(snapshot.slots.len(), SLOT_COUNT);
        assert!(snapshot.slots.iter().all(|slot| slot.present));
        assert_eq!(snapshot.slots[0].name, "KEY2");
        assert_eq!(snapshot.slots[0].mode, kb_devcfg::MODE_HID);
        assert_eq!(snapshot.slots[0].step_count, 1);
        assert_eq!(snapshot.pending, 0);

        let completions: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                DevEvent::PullComplete { cfg_seq, slots } => Some((*cfg_seq, slots)),
                _ => None,
            })
            .collect();
        assert_eq!(completions.len(), 1, "完整拉取只应发一次 PullComplete");
        let (cfg_seq, slots) = completions[0];
        assert_eq!(cfg_seq, 42);
        assert_eq!(slots.len(), SLOT_COUNT);
        assert!(slots.iter().all(Option::is_some));
        assert_eq!(slots[0].expect("slot 0").mode, kb_devcfg::MODE_HID);
    }

    #[test]
    fn mtu_below_114_is_readonly() {
        let mut cfg = DeviceConfig::new();
        cfg.on_link_up(100);
        let input = KeyConfigInput {
            route: "host".into(),
            usage: None,
            modifier: None,
            steps: Vec::new(),
            action_id: Some(7),
            trigger_release: false,
        };
        let error = cfg.apply(13, &input).unwrap_err();
        assert!(error.to_string().contains("MTU"), "{error}");
        assert!(cfg.snapshot().last_error.is_some());
        assert!(!cfg.snapshot().mtu_ok);
    }

    #[test]
    fn apply_host_writes_behavior_and_verifies() {
        let mut cfg = DeviceConfig::new();
        cfg.on_link_up(247);
        let mut now = 0u64;
        run_to_idle(&mut cfg, &mut now);

        let input = KeyConfigInput {
            route: "host".into(),
            usage: None,
            modifier: None,
            steps: Vec::new(),
            action_id: Some(7),
            trigger_release: false,
        };
        cfg.apply(13, &input).unwrap();

        // 期望的回读字节：mode=HOST, trigger=PRESS, action_id=7, steps 全 0。
        let expected = expected_key_cfg(KIND_BEHAVIOR, &KeyCfg::behavior(TRIG_PRESS, 7));
        let mut now = now + 1;
        let mut verified = false;
        for _ in 0..50 {
            let tick = cfg.tick(now);
            if let Some(tx) = tick.tx {
                let frame = parse(&tx);
                let header = MsgHeader::from_bytes(&frame.payload).unwrap();
                let body = match (header.kind, header.op) {
                    (KIND_SYS, OP_GET) => expected.to_vec(),
                    _ => auto_respond(&frame)[9..].to_vec(),
                };
                let out = cfg.on_frame(&parse(&rsp(
                    frame.seq,
                    header.kind,
                    header.op,
                    ST_OK,
                    &body,
                )));
                if out
                    .events
                    .iter()
                    .any(|event| matches!(event, DevEvent::State))
                {
                    verified = true;
                }
            }
            now += 1;
            if cfg.snapshot().pending == 0 {
                break;
            }
        }
        assert!(verified);
        let snapshot = cfg.snapshot();
        assert!(snapshot.last_error.is_none(), "{:?}", snapshot.last_error);
        assert_eq!(snapshot.slots[13].mode, kb_devcfg::MODE_HOST);
        assert_eq!(snapshot.slots[13].action_id, 7);
        assert_eq!(snapshot.host_keys_count, 1);
    }

    #[test]
    fn verify_mismatch_reports_error() {
        let mut cfg = DeviceConfig::new();
        cfg.on_link_up(247);
        let mut now = 0u64;
        run_to_idle(&mut cfg, &mut now);

        cfg.apply(
            1,
            &KeyConfigInput {
                route: "passthrough".into(),
                usage: Some(0x1F),
                modifier: Some(0),
                steps: Vec::new(),
                action_id: None,
                trigger_release: false,
            },
        )
        .unwrap();

        now += 1;
        for _ in 0..50 {
            let tick = cfg.tick(now);
            if let Some(tx) = tick.tx {
                let frame = parse(&tx);
                let header = MsgHeader::from_bytes(&frame.payload).unwrap();
                let body = if (header.kind, header.op) == (KIND_SYS, OP_GET) {
                    slot_hex(0x20).to_vec() // 设备回读不一致
                } else {
                    auto_respond(&frame)[9..].to_vec()
                };
                cfg.on_frame(&parse(&rsp(
                    frame.seq,
                    header.kind,
                    header.op,
                    ST_OK,
                    &body,
                )));
            }
            now += 1;
            if cfg.snapshot().pending == 0 {
                break;
            }
        }
        let snapshot = cfg.snapshot();
        assert!(snapshot
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("回读不一致"));
    }

    #[test]
    fn event_emits_action_once_and_always_acks() {
        let mut cfg = DeviceConfig::new();
        cfg.on_link_up(247);
        let event = DeviceEvent {
            event: 1,
            slot: 13,
            action_id: 7,
            flags: 0,
            dev_ms: 100,
        };
        let raw = build_frame(
            TYPE_KB_EVENT,
            FRAME_FLAG_ACK,
            0x2A,
            &kb_devcfg::encode_event(&event),
        )
        .unwrap();
        let frame = parse(&raw);

        let first = cfg.on_frame(&frame);
        assert!(first.ack.is_some());
        assert!(first
            .events
            .iter()
            .any(|event| matches!(event, DevEvent::KeyEvent { pressed: true, .. })));
        assert!(first
            .events
            .iter()
            .any(|event| matches!(event, DevEvent::Action { action_id: 7, .. })));

        let second = cfg.on_frame(&frame);
        assert!(second.ack.is_some(), "重复事件仍要回 ACK");
        assert!(second.events.iter().any(|event| matches!(
            event,
            DevEvent::KeyEvent {
                duplicate: true,
                ..
            }
        )));
        assert!(!second
            .events
            .iter()
            .any(|event| matches!(event, DevEvent::Action { .. })));
    }

    #[test]
    fn no_ack_mode_drops_ack() {
        let mut cfg = DeviceConfig::new();
        cfg.set_ack_auto(false);
        let event = DeviceEvent {
            event: 1,
            slot: 1,
            action_id: 1,
            flags: 0,
            dev_ms: 1,
        };
        let raw = build_frame(TYPE_KB_EVENT, 0, 5, &kb_devcfg::encode_event(&event)).unwrap();
        let out = cfg.on_frame(&parse(&raw));
        assert!(out.ack.is_none());
    }

    #[test]
    fn local_route_is_rejected() {
        let error = build_request(
            16,
            &KeyConfigInput {
                route: "local".into(),
                usage: None,
                modifier: None,
                steps: Vec::new(),
                action_id: Some(1),
                trigger_release: false,
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("只读"));
    }

    #[test]
    fn link_down_clears_online() {
        let mut cfg = DeviceConfig::new();
        cfg.on_link_up(247);
        let mut now = 0u64;
        run_to_idle(&mut cfg, &mut now);
        assert!(cfg.snapshot().online);
        cfg.on_link_down();
        let snapshot = cfg.snapshot();
        assert!(!snapshot.online);
        assert!(!snapshot.link_up);
    }
}
