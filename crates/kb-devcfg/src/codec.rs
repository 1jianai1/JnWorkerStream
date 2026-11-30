//! 逐字节编解码（小端、`__packed` 对应）。
//!
//! 尺寸：step 11、key_cfg 92、behavior 4、info 12、keymap entry 9、event 8。
//! 解码对长度做严格检查，避免把半帧当结构体。

use crate::model::{
    BehaviorSet, DeviceEvent, HidStep, Info, KeyCfg, KeymapEntry, MAX_STEPS, REPORT_CONSUMER,
    REPORT_KEYBOARD,
};

/// `kb_hid_step_t` → 11 B。
pub fn encode_step(step: &HidStep) -> [u8; HidStep::LEN] {
    let mut out = [0u8; HidStep::LEN];
    out[0..2].copy_from_slice(&step.delay_ms.to_le_bytes());
    out[2] = step.report;
    out[3..11].copy_from_slice(&step.data);
    out
}

/// 11 B → `kb_hid_step_t`；report 不在 0/1 时返回 `None`（非法值）。
pub fn decode_step(bytes: &[u8]) -> Option<HidStep> {
    if bytes.len() < HidStep::LEN {
        return None;
    }
    let report = bytes[2];
    if report != REPORT_KEYBOARD && report != REPORT_CONSUMER {
        return None;
    }
    let mut data = [0u8; 8];
    data.copy_from_slice(&bytes[3..11]);
    Some(HidStep {
        delay_ms: u16::from_le_bytes([bytes[0], bytes[1]]),
        report,
        data,
    })
}

/// `kb_key_cfg_t` → 92 B。
pub fn encode_key_cfg(cfg: &KeyCfg) -> [u8; KeyCfg::LEN] {
    let mut out = [0u8; KeyCfg::LEN];
    out[0] = cfg.mode;
    out[1] = cfg.trigger;
    out[2] = cfg.step_count;
    out[3] = cfg.action_id;
    for (index, step) in cfg.steps.iter().enumerate() {
        let offset = 4 + index * HidStep::LEN;
        out[offset..offset + HidStep::LEN].copy_from_slice(&encode_step(step));
    }
    out
}

/// 92 B → `kb_key_cfg_t`。
pub fn decode_key_cfg(bytes: &[u8]) -> Option<KeyCfg> {
    if bytes.len() < KeyCfg::LEN {
        return None;
    }
    let mut cfg = KeyCfg {
        mode: bytes[0],
        trigger: bytes[1],
        step_count: bytes[2],
        action_id: bytes[3],
        ..KeyCfg::default()
    };
    for index in 0..MAX_STEPS {
        let offset = 4 + index * HidStep::LEN;
        cfg.steps[index] = decode_step(&bytes[offset..offset + HidStep::LEN])?;
    }
    Some(cfg)
}

/// `kb_behavior_set_t` → 4 B。
pub fn encode_behavior(cfg: &BehaviorSet) -> [u8; BehaviorSet::LEN] {
    [cfg.mode, cfg.trigger, cfg.action_id, cfg.reserved]
}

/// 4 B → `kb_behavior_set_t`。
pub fn decode_behavior(bytes: &[u8]) -> Option<BehaviorSet> {
    if bytes.len() < BehaviorSet::LEN {
        return None;
    }
    Some(BehaviorSet {
        mode: bytes[0],
        trigger: bytes[1],
        action_id: bytes[2],
        reserved: bytes[3],
    })
}

/// `kb_info_t` → 12 B。
pub fn encode_info(info: &Info) -> [u8; Info::LEN] {
    let mut out = [0u8; Info::LEN];
    out[0] = info.proto_ver;
    out[1] = info.slot_count;
    out[2] = info.max_steps;
    out[3] = info.max_keys;
    out[4..6].copy_from_slice(&info.fw_build.to_le_bytes());
    out[6..8].copy_from_slice(&info.reserved.to_le_bytes());
    out[8..12].copy_from_slice(&info.cfg_seq.to_le_bytes());
    out
}

/// 12 B → `kb_info_t`。
pub fn decode_info(bytes: &[u8]) -> Option<Info> {
    if bytes.len() < Info::LEN {
        return None;
    }
    Some(Info {
        proto_ver: bytes[0],
        slot_count: bytes[1],
        max_steps: bytes[2],
        max_keys: bytes[3],
        fw_build: u16::from_le_bytes([bytes[4], bytes[5]]),
        reserved: u16::from_le_bytes([bytes[6], bytes[7]]),
        cfg_seq: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
    })
}

/// KEYMAP 响应体 → 条目列表（`name[8]` 按 NUL 截断，非 UTF-8 用替换字符）。
pub fn decode_keymap(bytes: &[u8]) -> Vec<KeymapEntry> {
    const ENTRY: usize = 9;
    let mut out = Vec::with_capacity(bytes.len() / ENTRY);
    for chunk in bytes.chunks_exact(ENTRY) {
        let end = chunk[1..9]
            .iter()
            .position(|byte| *byte == 0)
            .map_or(9, |offset| offset + 1);
        let name = String::from_utf8_lossy(&chunk[1..end]).into_owned();
        out.push(KeymapEntry {
            slot: chunk[0],
            name,
        });
    }
    out
}

/// `kb_event_t` → 8 B。
pub fn encode_event(event: &DeviceEvent) -> [u8; DeviceEvent::LEN] {
    let mut out = [0u8; DeviceEvent::LEN];
    out[0] = event.event;
    out[1] = event.slot;
    out[2] = event.action_id;
    out[3] = event.flags;
    out[4..8].copy_from_slice(&event.dev_ms.to_le_bytes());
    out
}

/// 8 B → `kb_event_t`。
pub fn decode_event(bytes: &[u8]) -> Option<DeviceEvent> {
    if bytes.len() < DeviceEvent::LEN {
        return None;
    }
    Some(DeviceEvent {
        event: bytes[0],
        slot: bytes[1],
        action_id: bytes[2],
        flags: bytes[3],
        dev_ms: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MODE_HID, OP_SET, TRIG_PRESS};

    #[test]
    fn step_layout_matches_doc_example_1() {
        // 文档 §3.10 示例 1 的 step0：delay=0, report=KBD, mods=0, key_count=1, keys={0x1F}
        let step = HidStep::keyboard(0, 0, &[0x1F]).unwrap();
        assert_eq!(encode_step(&step), [0, 0, 0, 0, 1, 0x1F, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn consumer_step_layout_matches_doc_example_6() {
        let step = HidStep::consumer(0, 0x00E9);
        assert_eq!(encode_step(&step), [0, 0, 1, 0xE9, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn key_cfg_is_92_bytes_and_roundtrips() {
        let cfg = KeyCfg::hid(vec![
            HidStep::keyboard(0, 0, &[0x1F]).unwrap(),
            HidStep::keyboard(20, 0, &[0x20]).unwrap(),
            HidStep::keyboard(30, 0, &[0x21]).unwrap(),
        ])
        .unwrap();
        let bytes = encode_key_cfg(&cfg);
        assert_eq!(bytes.len(), 92);
        assert_eq!(&bytes[..4], &[MODE_HID, TRIG_PRESS, 3, 0]);
        assert_eq!(decode_key_cfg(&bytes), Some(cfg));
    }

    #[test]
    fn unused_steps_are_zero_filled() {
        let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0x1F]).unwrap()]).unwrap();
        let bytes = encode_key_cfg(&cfg);
        assert_eq!(&bytes[4 + 11..], &[0u8; 92 - 4 - 11]);
    }

    #[test]
    fn decode_rejects_short_or_bad_report() {
        assert_eq!(decode_key_cfg(&[0u8; 91]), None);
        let mut step = encode_step(&HidStep::keyboard(0, 0, &[1]).unwrap());
        step[2] = 2; // report 只能是 0/1
        assert_eq!(decode_step(&step), None);
    }

    #[test]
    fn behavior_info_event_roundtrip() {
        let behavior = BehaviorSet::new(TRIG_PRESS, 7);
        assert_eq!(decode_behavior(&encode_behavior(&behavior)), Some(behavior));

        let info = Info {
            proto_ver: 1,
            slot_count: 20,
            max_steps: 8,
            max_keys: 6,
            fw_build: 1,
            reserved: 0,
            cfg_seq: 0x1234_5678,
        };
        assert_eq!(decode_info(&encode_info(&info)), Some(info));

        let event = DeviceEvent {
            event: 1,
            slot: 13,
            action_id: 7,
            flags: 0,
            dev_ms: 100,
        };
        assert_eq!(decode_event(&encode_event(&event)), Some(event));
    }

    #[test]
    fn keymap_entry_is_9_bytes_and_name_is_nul_trimmed() {
        let mut body = vec![0u8; 20 * 9];
        for slot in 0..20usize {
            body[slot * 9] = slot as u8;
            let name = crate::model::SLOT_NAMES[slot].as_bytes();
            body[slot * 9 + 1..slot * 9 + 1 + name.len()].copy_from_slice(name);
        }
        let entries = decode_keymap(&body);
        assert_eq!(entries.len(), 20);
        assert_eq!(entries[0].name, "KEY2");
        assert_eq!(entries[16].name, "KEY3");
        assert_eq!(entries[19].name, "EC11CCW");
    }

    #[test]
    fn request_payload_has_header_and_body() {
        let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0x1F]).unwrap()]).unwrap();
        let request = crate::model::Request::set_macro(1, &cfg);
        let payload = request.payload().unwrap();
        assert_eq!(payload.len(), 100);
        assert_eq!(&payload[..8], &[1, 1, OP_SET, 0, 1, 0, 92, 0]);
        assert_eq!(payload[8..], encode_key_cfg(&cfg));
        assert_eq!(request.expected_body_len(), 0);
        assert_eq!(crate::model::Request::get(1).expected_body_len(), 92);
    }

    #[test]
    fn oversized_request_is_rejected() {
        let request = crate::model::Request {
            kind: crate::model::KIND_MACRO,
            op: OP_SET,
            slot: 0,
            body: vec![0u8; 200],
        };
        assert!(matches!(
            request.payload(),
            Err(crate::model::DevCfgError::TooLarge { .. })
        ));
    }
}
