//! 协议常量、结构体与错误类型（与固件 `kb_proto.h` 一一对应）。

use std::fmt;

/// 设备配置协议版本（帧里的 `ver` 与 `kb_msg_hdr_t.ver`）。
pub const PROTO_VER: u8 = 0x01;

/// 槽位数：0..16 键盘，17 EC11 按键，18/19 EC11 旋转。
pub const SLOT_COUNT: usize = 20;
/// 单槽最多 8 步。
pub const MAX_STEPS: usize = 8;
/// 单步最多 6 个同时按下的键。
pub const MAX_KEYS_PER_STEP: usize = 6;
/// 所有步骤 `delay_ms` 之和上限。
pub const MAX_TOTAL_DELAY_MS: u32 = 10_000;
/// 设备端每步 HID 保持时间（固定 20 ms，不可配）。
pub const HID_TAP_MS: u16 = 20;

/// 请求 payload 上限（设备 `KB_MSG_PAYLOAD_MAX`；超了直接丢、不回状态）。
pub const MAX_REQUEST_PAYLOAD: usize = 128;

/// 槽位名（与固件 `kb_config_slot_name()` 逐字一致，顺序即 `KEYMAP_KEY_LIST`）。
pub const SLOT_NAMES: [&str; SLOT_COUNT] = [
    "KEY2", "KEY1", "KEY6", "KEY9", "KEY8", "KEY5", "KEY0", "KEY4", "KEY14", "KEY16", "KEY13",
    "KEY15", "KEY11", "KEY12", "KEY7", "KEY10", "KEY3", "EC11-SW", "EC11-CW", "EC11CCW",
];

/// 固件逻辑键名（`KEY0`..`KEY16` / EC11）→ 协议槽位。
///
/// 槽位是 `KEYMAP_KEY_LIST` 的**表序号**，不是 `KEYx` 的数字后缀：
/// 物理 `KEY0` 在表里第 6 行，所以 `slot_for_key_name("KEY0") == Some(6)`。
pub fn slot_for_key_name(name: &str) -> Option<u8> {
    SLOT_NAMES
        .iter()
        .position(|slot| *slot == name)
        .map(|slot| slot as u8)
}

// ---------------------------------------------------------------------------
// kind / op / status / mode / trigger / report
// ---------------------------------------------------------------------------

pub const KIND_MACRO: u8 = 1;
pub const KIND_BEHAVIOR: u8 = 2;
pub const KIND_SYS: u8 = 3;
pub const KIND_CLEAR: u8 = 4;

pub const OP_GET: u8 = 1;
pub const OP_SET: u8 = 2;
pub const OP_COMMIT: u8 = 3;
pub const OP_RESET: u8 = 4;
pub const OP_INFO: u8 = 5;
pub const OP_KEYMAP: u8 = 6;

pub const ST_OK: u8 = 0;
pub const ST_BAD_VERSION: u8 = 1;
pub const ST_BAD_KIND: u8 = 2;
pub const ST_BAD_OP: u8 = 3;
pub const ST_BAD_SLOT: u8 = 4;
pub const ST_BAD_BODY: u8 = 5;
pub const ST_BAD_VALUE: u8 = 6;
pub const ST_NVM_READ_FAIL: u8 = 7;
pub const ST_NVM_WRITE_FAIL: u8 = 8;
pub const ST_BUSY: u8 = 9;
pub const ST_NOT_READY: u8 = 10;

pub const MODE_NONE: u8 = 0;
pub const MODE_HID: u8 = 1;
pub const MODE_HOST: u8 = 2;
pub const MODE_LOCAL: u8 = 3;

pub const TRIG_PRESS: u8 = 0x01;
pub const TRIG_RELEASE: u8 = 0x02;

pub const REPORT_KEYBOARD: u8 = 0;
pub const REPORT_CONSUMER: u8 = 1;

/// 固件状态码名（`kb_config_status_name()`）。
pub fn status_name(status: u8) -> &'static str {
    match status {
        ST_OK => "OK",
        ST_BAD_VERSION => "BAD_VERSION",
        ST_BAD_KIND => "BAD_KIND",
        ST_BAD_OP => "BAD_OP",
        ST_BAD_SLOT => "BAD_SLOT",
        ST_BAD_BODY => "BAD_BODY",
        ST_BAD_VALUE => "BAD_VALUE",
        ST_NVM_READ_FAIL => "NVM_READ_FAIL",
        ST_NVM_WRITE_FAIL => "NVM_WRITE_FAIL",
        ST_BUSY => "BUSY",
        ST_NOT_READY => "NOT_READY",
        _ => "UNKNOWN",
    }
}

/// 给 UI 的中文解释（`7/9/10` 固件从不返回，但保留文案以防日志里出现）。
pub fn status_message(status: u8) -> &'static str {
    match status {
        ST_OK => "成功",
        ST_BAD_VERSION => "协议版本不匹配（固件与上位机不一致）",
        ST_BAD_KIND => "消息类型与操作不匹配",
        ST_BAD_OP => "固件不支持该操作",
        ST_BAD_SLOT => "槽位不存在",
        ST_BAD_BODY => "载荷长度不符（通常是版本不一致）",
        ST_BAD_VALUE => "配置取值非法",
        ST_NVM_READ_FAIL => "设备读取配置失败（保留码）",
        ST_NVM_WRITE_FAIL => "设备保存失败，仍使用旧配置",
        ST_BUSY => "设备忙（保留码）",
        ST_NOT_READY => "设备未就绪（保留码）",
        _ => "未知状态码",
    }
}

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

/// 主机侧编解码/校验错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevCfgError {
    /// 取值非法（与固件 `KB_ST_BAD_VALUE` 对应）。
    BadValue(String),
    /// 结构长度/字段长度不对（与 `KB_ST_BAD_BODY` 对应）。
    BadBody(String),
    /// 请求 payload 超过设备上限（`MAX_REQUEST_PAYLOAD`）。
    TooLarge { len: usize, max: usize },
    /// 设备返回非 OK 状态。
    BadStatus(u8),
}

impl fmt::Display for DevCfgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadValue(detail) => write!(f, "配置取值非法：{detail}"),
            Self::BadBody(detail) => write!(f, "载荷长度不符：{detail}"),
            Self::TooLarge { len, max } => {
                write!(f, "请求 {len} B 超过设备上限 {max} B")
            }
            Self::BadStatus(status) => {
                write!(
                    f,
                    "设备返回 {}（{}）",
                    status_name(*status),
                    status_message(*status)
                )
            }
        }
    }
}

impl std::error::Error for DevCfgError {}

// ---------------------------------------------------------------------------
// 消息头
// ---------------------------------------------------------------------------

/// 配置类消息头（8 B，小端）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsgHeader {
    pub ver: u8,
    pub kind: u8,
    pub op: u8,
    pub status: u8,
    pub slot: u16,
    pub body_len: u16,
}

impl MsgHeader {
    pub const LEN: usize = 8;

    pub fn new(kind: u8, op: u8, slot: u16, status: u8, body_len: u16) -> Self {
        Self {
            ver: PROTO_VER,
            kind,
            op,
            status,
            slot,
            body_len,
        }
    }

    pub fn to_bytes(self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0] = self.ver;
        out[1] = self.kind;
        out[2] = self.op;
        out[3] = self.status;
        out[4..6].copy_from_slice(&self.slot.to_le_bytes());
        out[6..8].copy_from_slice(&self.body_len.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::LEN {
            return None;
        }
        Some(Self {
            ver: bytes[0],
            kind: bytes[1],
            op: bytes[2],
            status: bytes[3],
            slot: u16::from_le_bytes([bytes[4], bytes[5]]),
            body_len: u16::from_le_bytes([bytes[6], bytes[7]]),
        })
    }
}

// ---------------------------------------------------------------------------
// 一个 HID 步骤（11 B）
// ---------------------------------------------------------------------------

/// 一个 HID 步骤：`delay_ms(2) + report(1) + union(8)`。
///
/// `data` 保留联合体的原始 8 字节（keyboard 是 `mods/key_count/keys[6]`，
/// consumer 是 `usage(2)/reserved[6]`），这样回读比对可以逐字节无损。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidStep {
    pub delay_ms: u16,
    pub report: u8,
    pub data: [u8; 8],
}

impl Default for HidStep {
    fn default() -> Self {
        Self {
            delay_ms: 0,
            report: REPORT_KEYBOARD,
            data: [0u8; 8],
        }
    }
}

impl HidStep {
    pub const LEN: usize = 11;

    /// Keyboard 报告：`mods` 修饰位图 + 最多 6 个 usage。
    pub fn keyboard(delay_ms: u16, mods: u8, keys: &[u8]) -> Result<Self, DevCfgError> {
        if keys.len() > MAX_KEYS_PER_STEP {
            return Err(DevCfgError::BadValue(format!(
                "单步最多 {MAX_KEYS_PER_STEP} 个键，实际 {}",
                keys.len()
            )));
        }
        let mut data = [0u8; 8];
        data[0] = mods;
        data[1] = keys.len() as u8;
        data[2..2 + keys.len()].copy_from_slice(keys);
        Ok(Self {
            delay_ms,
            report: REPORT_KEYBOARD,
            data,
        })
    }

    /// Consumer 报告（音量/静音等）。
    pub fn consumer(delay_ms: u16, usage: u16) -> Self {
        let mut data = [0u8; 8];
        data[0..2].copy_from_slice(&usage.to_le_bytes());
        Self {
            delay_ms,
            report: REPORT_CONSUMER,
            data,
        }
    }

    pub fn mods(&self) -> u8 {
        self.data[0]
    }

    pub fn key_count(&self) -> u8 {
        self.data[1]
    }

    pub fn keys(&self) -> [u8; 6] {
        let mut keys = [0u8; 6];
        keys.copy_from_slice(&self.data[2..8]);
        keys
    }

    pub fn usage(&self) -> u16 {
        u16::from_le_bytes([self.data[0], self.data[1]])
    }

    pub fn reserved(&self) -> [u8; 6] {
        let mut out = [0u8; 6];
        out.copy_from_slice(&self.data[2..8]);
        out
    }
}

// ---------------------------------------------------------------------------
// 一槽配置（92 B）
// ---------------------------------------------------------------------------

/// 一个槽位的完整配置（`kb_key_cfg_t`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCfg {
    pub mode: u8,
    pub trigger: u8,
    pub step_count: u8,
    pub action_id: u8,
    pub steps: [HidStep; MAX_STEPS],
}

impl Default for KeyCfg {
    fn default() -> Self {
        Self {
            mode: MODE_NONE,
            trigger: TRIG_PRESS,
            step_count: 0,
            action_id: 0,
            steps: [HidStep::default(); MAX_STEPS],
        }
    }
}

impl KeyCfg {
    pub const LEN: usize = 92;

    /// `KB_MODE_NONE`（固件 `slot_none()`：`trigger=按下`）。
    pub fn none() -> Self {
        Self::default()
    }

    /// HID 宏。
    pub fn hid(steps: Vec<HidStep>) -> Result<Self, DevCfgError> {
        if steps.is_empty() || steps.len() > MAX_STEPS {
            return Err(DevCfgError::BadValue(format!(
                "步骤数必须是 1..={MAX_STEPS}，实际 {}",
                steps.len()
            )));
        }
        let mut cfg = Self::default();
        cfg.mode = MODE_HID;
        cfg.trigger = TRIG_PRESS;
        cfg.step_count = steps.len() as u8;
        for (index, step) in steps.into_iter().enumerate() {
            cfg.steps[index] = step;
        }
        Ok(cfg)
    }

    /// 行为（只发 `action_id` 给上位机）。
    pub fn behavior(trigger: u8, action_id: u8) -> Self {
        Self {
            mode: MODE_HOST,
            trigger,
            step_count: 0,
            action_id,
            steps: [HidStep::default(); MAX_STEPS],
        }
    }

    /// 固件在 `SET` 成功后会对字段做改写；回读比对必须按这个形态比。
    ///
    /// - `MACRO`：整结构落盘，但强制 `action_id = 0`（`kb_config.c:451-452`）；
    /// - `BEHAVIOR`：清空 `steps`、`step_count = 0`（`kb_config.c:480-485`）；
    /// - `CLEAR`：`slot_none()` → `mode=NONE/trigger=PRESS`（`kb_config.c:53-58`）。
    pub fn canonical_for_set(&self, kind: u8) -> Self {
        let mut cfg = *self;
        match kind {
            KIND_MACRO => {
                cfg.action_id = 0;
            }
            KIND_BEHAVIOR => {
                cfg.step_count = 0;
                cfg.steps = [HidStep::default(); MAX_STEPS];
            }
            KIND_CLEAR => {
                cfg = Self::none();
            }
            _ => {}
        }
        cfg
    }
}

// ---------------------------------------------------------------------------
// 行为配置 / INFO / KEYMAP / EVENT
// ---------------------------------------------------------------------------

/// 行为配置请求体（4 B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BehaviorSet {
    pub mode: u8,
    pub trigger: u8,
    pub action_id: u8,
    pub reserved: u8,
}

impl BehaviorSet {
    pub const LEN: usize = 4;

    pub fn new(trigger: u8, action_id: u8) -> Self {
        Self {
            mode: MODE_HOST,
            trigger,
            action_id,
            reserved: 0,
        }
    }
}

/// INFO 响应体（12 B）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Info {
    pub proto_ver: u8,
    pub slot_count: u8,
    pub max_steps: u8,
    pub max_keys: u8,
    pub fw_build: u16,
    pub reserved: u16,
    pub cfg_seq: u32,
}

impl Info {
    pub const LEN: usize = 12;
}

/// KEYMAP 的一项（9 B：`slot(1) + name[8]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapEntry {
    pub slot: u8,
    pub name: String,
}

/// 行为事件（8 B）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceEvent {
    /// 1 = 按下，0 = 松开。
    pub event: u8,
    pub slot: u8,
    pub action_id: u8,
    /// bit0 = 测试注入（msh `keyevent`）。
    pub flags: u8,
    pub dev_ms: u32,
}

impl DeviceEvent {
    pub const LEN: usize = 8;
    pub const FLAG_SYNTHETIC: u8 = 0x01;

    pub fn pressed(&self) -> bool {
        self.event != 0
    }

    pub fn synthetic(&self) -> bool {
        self.flags & Self::FLAG_SYNTHETIC != 0
    }
}

// ---------------------------------------------------------------------------
// 请求
// ---------------------------------------------------------------------------

/// 一条配置请求（`kind/op/slot/body`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub kind: u8,
    pub op: u8,
    pub slot: u16,
    pub body: Vec<u8>,
}

impl Request {
    pub fn get(slot: u8) -> Self {
        Self {
            kind: KIND_SYS,
            op: OP_GET,
            slot: u16::from(slot),
            body: Vec::new(),
        }
    }

    pub fn info() -> Self {
        Self {
            kind: KIND_SYS,
            op: OP_INFO,
            slot: 0xFFFF,
            body: Vec::new(),
        }
    }

    pub fn keymap() -> Self {
        Self {
            kind: KIND_SYS,
            op: OP_KEYMAP,
            slot: 0xFFFF,
            body: Vec::new(),
        }
    }

    pub fn commit() -> Self {
        Self {
            kind: KIND_SYS,
            op: OP_COMMIT,
            slot: 0xFFFF,
            body: Vec::new(),
        }
    }

    pub fn reset() -> Self {
        Self {
            kind: KIND_SYS,
            op: OP_RESET,
            slot: 0xFFFF,
            body: Vec::new(),
        }
    }

    pub fn set_macro(slot: u8, cfg: &KeyCfg) -> Self {
        Self {
            kind: KIND_MACRO,
            op: OP_SET,
            slot: u16::from(slot),
            body: crate::codec::encode_key_cfg(cfg).to_vec(),
        }
    }

    pub fn set_behavior(slot: u8, cfg: &BehaviorSet) -> Self {
        Self {
            kind: KIND_BEHAVIOR,
            op: OP_SET,
            slot: u16::from(slot),
            body: crate::codec::encode_behavior(cfg).to_vec(),
        }
    }

    pub fn clear(slot: u8) -> Self {
        Self {
            kind: KIND_CLEAR,
            op: OP_SET,
            slot: u16::from(slot),
            body: Vec::new(),
        }
    }

    /// 组装完整 payload：`kb_msg_hdr_t(8) + body`，并检查设备上限。
    pub fn payload(&self) -> Result<Vec<u8>, DevCfgError> {
        if self.body.len() > usize::from(u16::MAX) {
            return Err(DevCfgError::BadBody("body 过长".to_string()));
        }
        let header = MsgHeader::new(self.kind, self.op, self.slot, 0, self.body.len() as u16);
        let mut out = Vec::with_capacity(MsgHeader::LEN + self.body.len());
        out.extend_from_slice(&header.to_bytes());
        out.extend_from_slice(&self.body);
        if out.len() > MAX_REQUEST_PAYLOAD {
            return Err(DevCfgError::TooLarge {
                len: out.len(),
                max: MAX_REQUEST_PAYLOAD,
            });
        }
        Ok(out)
    }

    /// 期望的响应字节数（GET = 92，INFO = 12，KEYMAP = 180，其余 0）。
    pub fn expected_body_len(&self) -> usize {
        match (self.kind, self.op) {
            (KIND_SYS, OP_GET) => KeyCfg::LEN,
            (KIND_SYS, OP_INFO) => Info::LEN,
            (KIND_SYS, OP_KEYMAP) => SLOT_COUNT * 9,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip_is_8_bytes_little_endian() {
        let header = MsgHeader::new(KIND_MACRO, OP_SET, 13, ST_OK, 92);
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), 8);
        assert_eq!(&bytes[..4], &[1, 1, 2, 0]);
        assert_eq!(&bytes[4..8], &[13, 0, 92, 0]);
        assert_eq!(MsgHeader::from_bytes(&bytes), Some(header));
        assert_eq!(MsgHeader::from_bytes(&bytes[..7]), None);
    }

    #[test]
    fn status_names_match_firmware_table() {
        assert_eq!(status_name(ST_OK), "OK");
        assert_eq!(status_name(ST_NVM_WRITE_FAIL), "NVM_WRITE_FAIL");
        assert_eq!(status_name(200), "UNKNOWN");
        // 固件从不返回这三个，但名字表里存在（`kb_config.c`）。
        assert_eq!(status_name(ST_NVM_READ_FAIL), "NVM_READ_FAIL");
        assert_eq!(status_name(ST_BUSY), "BUSY");
        assert_eq!(status_name(ST_NOT_READY), "NOT_READY");
    }

    #[test]
    fn slot_names_match_keymap_order() {
        assert_eq!(SLOT_NAMES.len(), SLOT_COUNT);
        assert_eq!(SLOT_NAMES[0], "KEY2");
        assert_eq!(SLOT_NAMES[12], "KEY11");
        assert_eq!(SLOT_NAMES[16], "KEY3");
        assert_eq!(SLOT_NAMES[19], "EC11CCW");
    }

    #[test]
    fn physical_key_names_resolve_to_table_slots() {
        // 物理 KEY0 在 KEYMAP_KEY_LIST 的第 6 行；KEY11 在第 12 行。
        assert_eq!(slot_for_key_name("KEY0"), Some(6));
        assert_eq!(slot_for_key_name("KEY1"), Some(1));
        assert_eq!(slot_for_key_name("KEY2"), Some(0));
        assert_eq!(slot_for_key_name("KEY3"), Some(16));
        assert_eq!(slot_for_key_name("KEY11"), Some(12));
        assert_eq!(slot_for_key_name("KEY16"), Some(9));
        assert_eq!(slot_for_key_name("EC11-SW"), Some(17));
        assert_eq!(slot_for_key_name("EC11CCW"), Some(19));
        assert_eq!(slot_for_key_name("KEY99"), None);
    }

    #[test]
    fn canonical_modes_follow_firmware_rewrites() {
        let mut macro_cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0x1F]).unwrap()]).unwrap();
        macro_cfg.action_id = 9;
        let canonical = macro_cfg.canonical_for_set(KIND_MACRO);
        assert_eq!(canonical.action_id, 0);
        assert_eq!(canonical.mode, MODE_HID);
        assert_eq!(canonical.step_count, 1);

        let behavior = KeyCfg::behavior(TRIG_PRESS, 7);
        let canonical = behavior.canonical_for_set(KIND_BEHAVIOR);
        assert_eq!(canonical.step_count, 0);
        assert_eq!(canonical.steps[0], HidStep::default());

        let clear = macro_cfg.canonical_for_set(KIND_CLEAR);
        assert_eq!(clear, KeyCfg::none());
        assert_eq!(clear.trigger, TRIG_PRESS);
    }

    #[test]
    fn hid_step_accessors() {
        let step = HidStep::keyboard(20, 0x01, &[0x06]).unwrap();
        assert_eq!(step.delay_ms, 20);
        assert_eq!(step.report, REPORT_KEYBOARD);
        assert_eq!(step.mods(), 0x01);
        assert_eq!(step.key_count(), 1);
        assert_eq!(step.keys()[0], 0x06);
        assert_eq!(step.keys()[1..], [0, 0, 0, 0, 0]);

        let step = HidStep::consumer(0, 0x00E9);
        assert_eq!(step.report, REPORT_CONSUMER);
        assert_eq!(step.usage(), 0x00E9);
        assert_eq!(step.reserved(), [0u8; 6]);
    }
}
