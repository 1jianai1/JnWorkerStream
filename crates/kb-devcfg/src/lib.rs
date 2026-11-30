//! 下位机按键配置协议（`kb_proto`）的编解码、校验与事务会话。
//!
//! 与固件 `src/proto/kb_proto.h`（尺寸被 `static_assert` 锁死）逐字节一致：
//!
//! - 帧：`A5 5A` + `kb_msg_hdr_t(8) + body`（`0x10/0x11`）；
//! - 事件：`kb_event_t(8)`（`0x12`），ACK 是 `u16 ack_seq`（`0x13`）；
//! - 一槽 92 B：`mode/trigger/step_count/action_id + steps[8] × 11 B`。
//!
//! 本 crate 不依赖任何传输/运行时，只做「字节 ↔ 结构」与「一个未完成请求」的状态机；
//! 上层的 `kb-app` 与 `kbctl` 共用它，保证两处行为一致。

#![deny(missing_debug_implementations)]

pub mod codec;
pub mod model;
pub mod session;
pub mod validate;

pub use codec::{
    decode_behavior, decode_event, decode_info, decode_key_cfg, decode_keymap, decode_step,
    encode_behavior, encode_event, encode_info, encode_key_cfg, encode_step,
};
pub use model::{
    status_message, status_name, BehaviorSet, DevCfgError, DeviceEvent, HidStep, Info, KeyCfg,
    KeymapEntry, MsgHeader, Request, KIND_BEHAVIOR, KIND_CLEAR, KIND_MACRO, KIND_SYS,
    MAX_KEYS_PER_STEP, MAX_REQUEST_PAYLOAD, MAX_STEPS, MAX_TOTAL_DELAY_MS, MODE_HID, MODE_HOST,
    MODE_LOCAL, MODE_NONE, OP_COMMIT, OP_GET, OP_INFO, OP_KEYMAP, OP_RESET, OP_SET, PROTO_VER,
    REPORT_CONSUMER, REPORT_KEYBOARD, SLOT_COUNT, SLOT_NAMES, ST_BAD_BODY, ST_BAD_KIND, ST_BAD_OP,
    ST_BAD_SLOT, ST_BAD_VALUE, ST_BAD_VERSION, ST_BUSY, ST_NOT_READY, ST_NVM_READ_FAIL,
    ST_NVM_WRITE_FAIL, ST_OK, TRIG_PRESS, TRIG_RELEASE,
};
pub use session::{FailReason, Outcome, Session, Tick};
pub use validate::{expected_key_cfg, validate_behavior, validate_macro, validate_slot};
