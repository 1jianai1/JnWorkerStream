//! 契约文档（`上位机下位机协议与按键动作配置方案.md`）§3.10 的 8 组报文向量。
//!
//! 这是两端的**字节基准**：改动编码器必须先让这些断言保持通过。

use kb_devcfg::{
    decode_event, decode_key_cfg, encode_key_cfg, encode_step, BehaviorSet, DeviceEvent, HidStep,
    KeyCfg, Request, OP_SET, TRIG_PRESS,
};
use kb_protocol::{build_frame, FRAME_FLAG_ACK, TYPE_KB_CFG_REQ, TYPE_KB_EVENT};

fn hex(text: &str) -> Vec<u8> {
    text.split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("hex"))
        .collect()
}

fn zeros(count: usize) -> Vec<u8> {
    vec![0u8; count]
}

/// 示例 1：slot 1（KEY1）单键映射成 HID `2`（0x1F）。
#[test]
fn example_1_single_key_macro() {
    let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0x1F]).unwrap()]).unwrap();
    let request = Request::set_macro(1, &cfg);
    let payload = request.payload().unwrap();

    let mut expected = hex("01 01 02 00 01 00 5C 00 01 01 01 00");
    expected.extend(hex("00 00 00 00 01 1F 00 00 00 00 00"));
    expected.extend(zeros(7 * 11));
    assert_eq!(payload, expected);
    assert_eq!(payload.len(), 100);

    let frame = build_frame(TYPE_KB_CFG_REQ, FRAME_FLAG_ACK, 0x1234, &payload).unwrap();
    assert_eq!(&frame[..9], &hex("A5 5A 01 10 01 34 12 64 00")[..]);
    assert_eq!(frame.len(), 111);

    // 回读解码一致（§3.10 的 body 部分）。
    let decoded = decode_key_cfg(&payload[8..]).unwrap();
    assert_eq!(decoded, cfg);
}

/// 示例 2：串行映射 `2` →20 ms→ `3` →30 ms→ `4`。
#[test]
fn example_2_serial_macro() {
    let cfg = KeyCfg::hid(vec![
        HidStep::keyboard(0, 0, &[0x1F]).unwrap(),
        HidStep::keyboard(20, 0, &[0x20]).unwrap(),
        HidStep::keyboard(30, 0, &[0x21]).unwrap(),
    ])
    .unwrap();
    assert_eq!(
        encode_step(&cfg.steps[0]),
        hex("00 00 00 00 01 1F 00 00 00 00 00")[..]
    );
    assert_eq!(
        encode_step(&cfg.steps[1]),
        hex("14 00 00 00 01 20 00 00 00 00 00")[..]
    );
    assert_eq!(
        encode_step(&cfg.steps[2]),
        hex("1E 00 00 00 01 21 00 00 00 00 00")[..]
    );

    let payload = Request::set_macro(1, &cfg).payload().unwrap();
    assert_eq!(&payload[8..12], &hex("01 01 03 00")[..]);
}

/// 示例 3：多映射 `1`+`2`（同一步两个键）。
#[test]
fn example_3_multi_key() {
    let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0x1E, 0x1F]).unwrap()]).unwrap();
    assert_eq!(
        encode_step(&cfg.steps[0]),
        hex("00 00 00 00 02 1E 1F 00 00 00 00")[..]
    );
}

/// 示例 4：`Ctrl`+`C`。
#[test]
fn example_4_ctrl_c() {
    let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0x01, &[0x06]).unwrap()]).unwrap();
    assert_eq!(
        encode_step(&cfg.steps[0]),
        hex("00 00 00 01 01 06 00 00 00 00 00")[..]
    );
}

/// 示例 5：slot 13（KEY12）设为行为 ID 7。
#[test]
fn example_5_behavior() {
    let request = Request::set_behavior(13, &BehaviorSet::new(TRIG_PRESS, 7));
    let payload = request.payload().unwrap();
    assert_eq!(payload, hex("01 02 02 00 0D 00 04 00 02 01 07 00"));
    assert_eq!(payload.len(), 12);
}

/// 示例 6：EC11 顺时针 = 音量 +（Consumer 0x00E9，slot 18）。
#[test]
fn example_6_consumer() {
    let cfg = KeyCfg::hid(vec![HidStep::consumer(0, 0x00E9)]).unwrap();
    let request = Request::set_macro(18, &cfg);
    let payload = request.payload().unwrap();
    let mut expected = hex("01 01 02 00 12 00 5C 00 01 01 01 00");
    expected.extend(hex("00 00 01 E9 00 00 00 00 00 00 00"));
    expected.extend(zeros(7 * 11));
    assert_eq!(payload, expected);
}

/// 示例 7：slot 13 清空为 NONE（`body_len=0`）。
#[test]
fn example_7_clear() {
    let payload = Request::clear(13).payload().unwrap();
    assert_eq!(payload, hex("01 04 02 00 0D 00 00 00"));
    assert_eq!(payload.len(), 8);
    let _ = OP_SET;
}

/// 示例 8：行为事件（设备 → 上位机）与 ACK。
#[test]
fn example_8_event_and_ack() {
    let event = DeviceEvent {
        event: 1,
        slot: 13,
        action_id: 7,
        flags: 0,
        dev_ms: 100,
    };
    assert_eq!(
        kb_devcfg::encode_event(&event),
        hex("01 0D 07 00 64 00 00 00")[..]
    );
    let frame = build_frame(
        TYPE_KB_EVENT,
        FRAME_FLAG_ACK,
        0x002A,
        &kb_devcfg::encode_event(&event),
    )
    .unwrap();
    assert_eq!(&frame[..9], &hex("A5 5A 01 12 01 2A 00 08 00")[..]);
    assert_eq!(frame.len(), 19);

    assert_eq!(decode_event(&frame[9..17]), Some(event));

    // 上位机 ACK：type=0x13、payload = 事件 seq（2 B）。
    let ack = build_frame(0x13, 0, 0x002B, &0x002Au16.to_le_bytes()).unwrap();
    assert_eq!(&ack[..9], &hex("A5 5A 01 13 00 2B 00 02 00")[..]);
    assert_eq!(ack.len(), 13);
}
