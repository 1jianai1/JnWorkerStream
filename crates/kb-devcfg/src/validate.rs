//! 主机侧校验：与固件 `kb_config_validate_macro()` / `kb_config_set_behavior()`
//! 的规则一一对应（`kb_config.c:338-490`）。主机校验比设备更早、更可读；
//! 但**不能比设备松**，否则会白跑一次超时/错误。

use crate::codec::encode_key_cfg;
use crate::model::{
    BehaviorSet, DevCfgError, HidStep, KeyCfg, MAX_KEYS_PER_STEP, MAX_STEPS, MAX_TOTAL_DELAY_MS,
    MODE_HID, MODE_HOST, REPORT_CONSUMER, REPORT_KEYBOARD, SLOT_COUNT, TRIG_PRESS, TRIG_RELEASE,
};

/// 校验槽位号（0..19）。
pub fn validate_slot(slot: u8) -> Result<(), DevCfgError> {
    if usize::from(slot) >= SLOT_COUNT {
        return Err(DevCfgError::BadValue(format!(
            "槽位必须在 0..={}",
            SLOT_COUNT - 1
        )));
    }
    Ok(())
}

/// 校验一份 HID 宏配置（对应 `kind=MACRO`）。
pub fn validate_macro(cfg: &KeyCfg) -> Result<(), DevCfgError> {
    if cfg.mode != MODE_HID {
        return Err(DevCfgError::BadValue("macros 的 mode 必须是 HID".into()));
    }
    if cfg.trigger & !(TRIG_PRESS | TRIG_RELEASE) != 0 || cfg.trigger & TRIG_PRESS == 0 {
        return Err(DevCfgError::BadValue(
            "trigger 必须包含“按下”(0x01)，且只能有 0x01/0x02".into(),
        ));
    }
    if cfg.step_count == 0 || usize::from(cfg.step_count) > MAX_STEPS {
        return Err(DevCfgError::BadValue(format!(
            "步骤数必须是 1..={MAX_STEPS}，实际 {}",
            cfg.step_count
        )));
    }

    let mut total_delay: u32 = 0;
    for (index, step) in cfg.steps[..usize::from(cfg.step_count)].iter().enumerate() {
        total_delay += u32::from(step.delay_ms);
        validate_step(step).map_err(|error| prefix(error, &format!("第 {} 步：", index + 1)))?;
    }
    if total_delay > MAX_TOTAL_DELAY_MS {
        return Err(DevCfgError::BadValue(format!(
            "所有步骤 delay 之和 {total_delay} ms 超过 {MAX_TOTAL_DELAY_MS} ms"
        )));
    }

    // 未使用的步骤必须是全 0（固件整结构落盘，不清理）。
    for step in &cfg.steps[usize::from(cfg.step_count)..] {
        if *step != HidStep::default() {
            return Err(DevCfgError::BadValue(
                "step_count 之后的步骤必须全 0".into(),
            ));
        }
    }
    Ok(())
}

fn validate_step(step: &HidStep) -> Result<(), DevCfgError> {
    match step.report {
        REPORT_KEYBOARD => {
            let count = usize::from(step.key_count());
            if count > MAX_KEYS_PER_STEP {
                return Err(DevCfgError::BadValue(format!(
                    "key_count {count} 超过 {MAX_KEYS_PER_STEP}"
                )));
            }
            if count == 0 && step.mods() == 0 {
                return Err(DevCfgError::BadValue("这一步既没有修饰键也没有按键".into()));
            }
            let keys = step.keys();
            for key in keys.iter().take(count) {
                if *key == 0 {
                    return Err(DevCfgError::BadValue("按键 usage 不能为 0".into()));
                }
            }
            for (index, key) in keys.iter().take(count).enumerate() {
                if keys[..index].contains(key) {
                    return Err(DevCfgError::BadValue(format!(
                        "同一步不能重复按键（0x{key:02X}）"
                    )));
                }
            }
            if keys[count..].iter().any(|key| *key != 0) {
                return Err(DevCfgError::BadValue(
                    "key_count 之后的按键槽必须为 0".into(),
                ));
            }
            Ok(())
        }
        REPORT_CONSUMER => {
            let usage = step.usage();
            if usage == 0 || usage > 0x03FF {
                return Err(DevCfgError::BadValue(format!(
                    "consumer usage 0x{usage:04X} 必须在 1..=0x03FF"
                )));
            }
            if step.reserved().iter().any(|byte| *byte != 0) {
                return Err(DevCfgError::BadValue(
                    "consumer 的 reserved[6] 必须全 0".into(),
                ));
            }
            Ok(())
        }
        other => Err(DevCfgError::BadValue(format!(
            "report 只能是 0(keyboard)/1(consumer)，实际 {other}"
        ))),
    }
}

/// 校验行为配置（对应 `kind=BEHAVIOR`）。
pub fn validate_behavior(cfg: &BehaviorSet) -> Result<(), DevCfgError> {
    if cfg.mode != MODE_HOST {
        return Err(DevCfgError::BadValue("behavior 的 mode 必须是 HOST".into()));
    }
    if cfg.trigger & !(TRIG_PRESS | TRIG_RELEASE) != 0 || cfg.trigger & TRIG_PRESS == 0 {
        return Err(DevCfgError::BadValue(
            "trigger 必须包含“按下”(0x01)，且只能有 0x01/0x02".into(),
        ));
    }
    Ok(())
}

/// 回读比对用的期望字节：先按固件改写规则规范化，再编码。
pub fn expected_key_cfg(kind: u8, cfg: &KeyCfg) -> [u8; KeyCfg::LEN] {
    encode_key_cfg(&cfg.canonical_for_set(kind))
}

fn prefix(error: DevCfgError, head: &str) -> DevCfgError {
    match error {
        DevCfgError::BadValue(detail) => DevCfgError::BadValue(format!("{head}{detail}")),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KIND_BEHAVIOR, KIND_CLEAR, KIND_MACRO, OP_SET};

    fn single(usage: u8) -> KeyCfg {
        KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[usage]).unwrap()]).unwrap()
    }

    #[test]
    fn accepts_valid_configs() {
        assert!(validate_macro(&single(0x1F)).is_ok());
        assert!(validate_macro(&KeyCfg::hid(vec![HidStep::consumer(0, 0x00E9)]).unwrap()).is_ok());
        // mods-only 步骤固件允许
        assert!(validate_macro(
            &KeyCfg::hid(vec![HidStep::keyboard(0, 0x01, &[]).unwrap()]).unwrap()
        )
        .is_ok());
        assert!(validate_behavior(&BehaviorSet::new(TRIG_PRESS, 7)).is_ok());
        assert!(validate_behavior(&BehaviorSet::new(0x03, 7)).is_ok());
    }

    #[test]
    fn rejects_bad_mode_and_trigger() {
        let mut cfg = single(0x1F);
        cfg.mode = 2;
        assert!(validate_macro(&cfg).is_err());

        let mut cfg = single(0x1F);
        cfg.trigger = 0x02; // 只有松开
        assert!(validate_macro(&cfg).is_err());
        cfg.trigger = 0x04;
        assert!(validate_macro(&cfg).is_err());

        let mut behavior = BehaviorSet::new(TRIG_PRESS, 7);
        behavior.mode = 1;
        assert!(validate_behavior(&behavior).is_err());
    }

    #[test]
    fn rejects_bad_steps() {
        let mut cfg = single(0x1F);
        cfg.step_count = 0;
        assert!(validate_macro(&cfg).is_err());
        cfg.step_count = 9;
        assert!(validate_macro(&cfg).is_err());

        // 重复键
        let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0x1E, 0x1E]).unwrap()]).unwrap();
        assert!(validate_macro(&cfg).is_err());

        // 键 0
        let cfg = KeyCfg::hid(vec![HidStep::keyboard(0, 0, &[0]).unwrap()]).unwrap();
        assert!(validate_macro(&cfg).is_err());

        // consumer usage 越界 / reserved 非 0
        let mut step = HidStep::consumer(0, 0x0400);
        let cfg = KeyCfg::hid(vec![step]).unwrap();
        assert!(validate_macro(&cfg).is_err());
        step = HidStep::consumer(0, 0x00E9);
        step.data[2] = 1;
        let cfg = KeyCfg::hid(vec![step]).unwrap();
        assert!(validate_macro(&cfg).is_err());
    }

    #[test]
    fn rejects_total_delay_over_limit() {
        let steps = vec![
            HidStep::keyboard(6000, 0, &[0x1F]).unwrap(),
            HidStep::keyboard(4001, 0, &[0x20]).unwrap(),
        ];
        let cfg = KeyCfg::hid(steps).unwrap();
        assert!(validate_macro(&cfg).is_err());
    }

    #[test]
    fn rejects_dirty_unused_steps() {
        let mut cfg = single(0x1F);
        cfg.steps[3].delay_ms = 1;
        assert!(validate_macro(&cfg).is_err());
    }

    #[test]
    fn expected_bytes_apply_firmware_rewrites() {
        let mut cfg = single(0x1F);
        cfg.action_id = 9;
        let expected = expected_key_cfg(KIND_MACRO, &cfg);
        assert_eq!(expected[3], 0, "MACRO 期望 action_id=0");

        let behavior = KeyCfg::behavior(TRIG_PRESS, 7);
        let expected = expected_key_cfg(KIND_BEHAVIOR, &behavior);
        assert_eq!(expected[2], 0, "BEHAVIOR 期望 step_count=0");
        assert_eq!(&expected[4..], &[0u8; 88], "BEHAVIOR 期望 steps 全 0");

        let expected = expected_key_cfg(KIND_CLEAR, &behavior);
        assert_eq!(&expected[..4], &[0, TRIG_PRESS, 0, 0]);
        assert_eq!(expected[0], 0);
        let _ = (OP_SET,);
    }
}
