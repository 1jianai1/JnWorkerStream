//! 把设备回读的 20 个槽位合并进本地 profile。
//!
//! 约定（2026-12-04）：
//! - **设备是绑定关系的权威**：连接成功后完整读到 20 槽，就用设备字段覆盖本地绑定；
//! - **本地字段不属于设备**：自定义键帽名、HOST 动作的路径/参数等，设备没有，必须保留；
//! - 设备 `MODE_LOCAL`（PTT）与未知模式不写入，避免把只读槽误写成 `none`。
//!
//! 本模块只做纯转换，不落盘、不 emit；落盘与事件由 `Core` 负责。

use kb_devcfg::{
    HidStep, KeyCfg, MAX_STEPS, MODE_HID, MODE_HOST, MODE_LOCAL, MODE_NONE, REPORT_CONSUMER,
    SLOT_COUNT, TRIG_RELEASE,
};
use kb_profile::{now_ms, Profile, ProfileAction, ProfileKey, ProfileStep};
use serde::Serialize;

/// 一次 adoption 的结果摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdoptReport {
    pub cfg_seq: u32,
    /// 成功写入本地的槽位。
    pub updated: Vec<u8>,
    /// 设备只读 / 未读到 / 未知模式，未写入。
    pub skipped: Vec<u8>,
    pub warnings: Vec<String>,
}

/// 转换结果：候选 profile + 摘要 + 是否真的有变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptResult {
    pub profile: Profile,
    pub report: AdoptReport,
    /// 绑定字段或 `last_synced_cfg_seq` 有变化；`false` 时 `Core` 可跳过写盘。
    pub changed: bool,
}

/// 把设备槽位合并进 `existing`，返回候选 profile。
///
/// 只覆盖设备拥有的字段；`name`、HOST 动作明细等本地字段尽量保留。
/// 任何槽位没读到时只跳过该槽并记 warning，不把 `None` 当成 `MODE_NONE`。
pub fn adopt_device_slots(
    existing: &Profile,
    slots: &[Option<KeyCfg>],
    cfg_seq: u32,
) -> AdoptResult {
    let mut profile = existing.clone();
    let mut updated = Vec::new();
    let mut skipped = Vec::new();
    let mut warnings = Vec::new();

    for slot in 0..SLOT_COUNT {
        let Some(Some(cfg)) = slots.get(slot) else {
            skipped.push(slot as u8);
            warnings.push(format!("slot {slot} 未读到设备配置，保持本地值"));
            continue;
        };

        let old = profile.keys.get(&(slot as u8)).cloned().unwrap_or_default();

        let next = match cfg.mode {
            MODE_NONE => Some(from_none(old)),
            MODE_HID => from_hid(&old, cfg, slot, &mut warnings),
            MODE_HOST => Some(from_host(&old, cfg, slot, &mut warnings)),
            MODE_LOCAL => {
                skipped.push(slot as u8);
                warnings.push(format!(
                    "slot {slot} 是本机功能（MODE_LOCAL），上位机不覆盖"
                ));
                None
            }
            other => {
                skipped.push(slot as u8);
                warnings.push(format!("slot {slot} 是未知模式 {other}，请升级上位机"));
                None
            }
        };

        if let Some(key) = next {
            profile.keys.insert(slot as u8, key);
            updated.push(slot as u8);
        }
    }

    profile.last_synced_cfg_seq = Some(cfg_seq);
    let changed = profile.keys != existing.keys
        || profile.last_synced_cfg_seq != existing.last_synced_cfg_seq;

    if changed {
        profile.updated_at_ms = now_ms();
    } else {
        profile.updated_at_ms = existing.updated_at_ms;
    }

    AdoptResult {
        profile,
        report: AdoptReport {
            cfg_seq,
            updated,
            skipped,
            warnings,
        },
        changed,
    }
}

fn from_none(mut key: ProfileKey) -> ProfileKey {
    key.route = "none".to_string();
    key.usage.clear();
    key.modifier = "none".to_string();
    key.capture_label = None;
    key.macro_steps.clear();
    key.action_id = None;
    key.trigger = "press".to_string();
    key
}

fn from_hid(
    old: &ProfileKey,
    cfg: &KeyCfg,
    slot: usize,
    warnings: &mut Vec<String>,
) -> Option<ProfileKey> {
    let count = usize::from(cfg.step_count);
    if count == 0 || count > MAX_STEPS {
        warnings.push(format!(
            "slot {slot} 的 HID 步骤数 {count} 非法（1..={MAX_STEPS}），保持本地值"
        ));
        return None;
    }

    let steps: Vec<ProfileStep> = cfg
        .steps
        .iter()
        .take(count)
        .enumerate()
        .map(|(index, step)| step_to_profile(index, step))
        .collect();

    let mut key = old.clone();
    key.trigger = "press".to_string();
    key.action_id = None;

    if is_single_passthrough_step(&cfg.steps[0]) {
        // 单步直通与“单步宏”在设备上无法区分：本地原本明确是宏时保留宏，
        // 否则按直通解释（与键位页现有的设备视图分类一致）。
        if old.route == "deviceMacro" {
            key.route = "deviceMacro".to_string();
            key.macro_steps = steps;
            key.usage.clear();
            key.modifier = "none".to_string();
            key.capture_label = None;
        } else {
            let step = &cfg.steps[0];
            let usage = step.keys()[0];
            key.route = "devicePassthrough".to_string();
            key.usage = hex_byte(usage);
            key.modifier = if step.mods() == 0 {
                "none".to_string()
            } else {
                hex_byte(step.mods())
            };
            key.capture_label = Some(step_label(step.mods(), &[usage]));
            key.macro_steps.clear();
        }
    } else {
        key.route = "deviceMacro".to_string();
        key.macro_steps = steps;
        key.usage.clear();
        key.modifier = "none".to_string();
        key.capture_label = None;
    }

    Some(key)
}

fn from_host(
    old: &ProfileKey,
    cfg: &KeyCfg,
    slot: usize,
    warnings: &mut Vec<String>,
) -> ProfileKey {
    let action_id = cfg.action_id;
    let mut key = old.clone();
    key.route = "host".to_string();
    key.trigger = if cfg.trigger & TRIG_RELEASE != 0 {
        "pressRelease".to_string()
    } else {
        "press".to_string()
    };
    key.usage.clear();
    key.modifier = "none".to_string();
    key.capture_label = None;
    key.macro_steps.clear();

    // 旧 profile 没有 action_id 时按“等于 slot”解释。
    let local_id = old.action_id.unwrap_or(slot as u8);
    if local_id != action_id {
        key.action = ProfileAction::default();
        warnings.push(format!(
            "slot {slot} 的设备 action_id={action_id} 与本地 {local_id} 不一致，动作明细已清空"
        ));
    }
    key.action_id = Some(action_id);
    key
}

fn is_single_passthrough_step(step: &HidStep) -> bool {
    step.delay_ms == 0
        && step.report == kb_devcfg::REPORT_KEYBOARD
        && step.key_count() == 1
        && step.keys()[0] != 0
}

fn step_to_profile(index: usize, step: &HidStep) -> ProfileStep {
    let mut out = ProfileStep {
        id: format!("s{}", index + 1),
        kind: "keys".to_string(),
        delay_ms: u32::from(step.delay_ms),
        ..ProfileStep::default()
    };

    if step.report == REPORT_CONSUMER {
        let usage = step.usage();
        out.report = "consumer".to_string();
        out.consumer_usage = Some(usage);
        out.keys = format!("Consumer 0x{usage:04X}");
        return out;
    }

    out.report = "keyboard".to_string();
    let count = usize::from(step.key_count()).min(6);
    let keys: Vec<u8> = step.keys()[..count]
        .iter()
        .copied()
        .filter(|key| *key != 0)
        .collect();
    out.usage = keys.first().map(|key| u16::from(*key));
    out.modifier = Some(step.mods());
    out.keys = step_label(step.mods(), &keys);
    out
}

fn step_label(mods: u8, keys: &[u8]) -> String {
    let mut parts = Vec::new();
    if mods & 0x01 != 0 {
        parts.push("Ctrl".to_string());
    }
    if mods & 0x02 != 0 {
        parts.push("Shift".to_string());
    }
    if mods & 0x04 != 0 {
        parts.push("Alt".to_string());
    }
    if mods & 0x08 != 0 {
        parts.push("Win".to_string());
    }
    parts.extend(keys.iter().map(|key| hex_byte(*key)));
    if parts.is_empty() {
        "0x00".to_string()
    } else {
        parts.join("+")
    }
}

fn hex_byte(value: u8) -> String {
    format!("0x{value:02X}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_profile::{Profile, ProfileAction, ProfileKey, ProfileStep};

    fn profile_with(slot: u8, key: ProfileKey) -> Profile {
        let mut profile = Profile::default();
        profile.keys.insert(slot, key);
        profile
    }

    fn hid(steps: Vec<HidStep>) -> KeyCfg {
        KeyCfg::hid(steps).unwrap()
    }

    #[test]
    fn empty_profile_is_filled_from_device() {
        let slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        let out = adopt_device_slots(&Profile::default(), &slots, 42);
        assert!(out.changed);
        assert_eq!(out.report.updated.len(), SLOT_COUNT);
        assert!(out.report.skipped.is_empty());
        assert_eq!(out.profile.last_synced_cfg_seq, Some(42));
        assert_eq!(out.profile.keys.len(), SLOT_COUNT);
        assert!(out.profile.keys.values().all(|key| key.route == "none"));
    }

    #[test]
    fn single_keyboard_step_becomes_passthrough_and_keeps_name() {
        let old = profile_with(
            6,
            ProfileKey {
                route: "none".to_string(),
                name: Some("小键盘 2".to_string()),
                ..ProfileKey::default()
            },
        );
        let cfg = hid(vec![HidStep::keyboard(0, 0x02, &[0x1F]).unwrap()]);
        let mut slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        slots[6] = Some(cfg);

        let out = adopt_device_slots(&old, &slots, 7);
        let key = out.profile.keys.get(&6).unwrap();
        assert_eq!(key.route, "devicePassthrough");
        assert_eq!(key.usage, "0x1F");
        assert_eq!(key.modifier, "0x02");
        assert_eq!(key.capture_label.as_deref(), Some("Shift+0x1F"));
        assert_eq!(key.name.as_deref(), Some("小键盘 2"));
        assert_eq!(key.action_id, None);
    }

    #[test]
    fn multi_step_or_consumer_becomes_macro() {
        let cfg = hid(vec![
            HidStep::keyboard(10, 0x01, &[0x06]).unwrap(),
            HidStep::consumer(20, 0x00E9),
        ]);
        let mut slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        slots[4] = Some(cfg);

        let out = adopt_device_slots(&Profile::default(), &slots, 1);
        let key = out.profile.keys.get(&4).unwrap();
        assert_eq!(key.route, "deviceMacro");
        assert_eq!(key.macro_steps.len(), 2);
        assert_eq!(key.macro_steps[0].keys, "Ctrl+0x06");
        assert_eq!(key.macro_steps[0].delay_ms, 10);
        assert_eq!(key.macro_steps[1].report, "consumer");
        assert_eq!(key.macro_steps[1].consumer_usage, Some(0x00E9));
        assert_eq!(key.macro_steps[1].delay_ms, 20);
    }

    #[test]
    fn explicit_macro_with_single_step_stays_macro() {
        let old = profile_with(
            0,
            ProfileKey {
                route: "deviceMacro".to_string(),
                ..ProfileKey::default()
            },
        );
        let cfg = hid(vec![HidStep::keyboard(0, 0, &[0x04]).unwrap()]);
        let mut slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        slots[0] = Some(cfg);

        let out = adopt_device_slots(&old, &slots, 2);
        let key = out.profile.keys.get(&0).unwrap();
        assert_eq!(key.route, "deviceMacro");
        assert_eq!(key.macro_steps.len(), 1);
    }

    #[test]
    fn host_keeps_matching_action_and_clears_mismatched_one() {
        let action = ProfileAction {
            kind: "launch".to_string(),
            target: "C:\\Windows\\notepad.exe".to_string(),
            ..ProfileAction::default()
        };
        let old = profile_with(
            13,
            ProfileKey {
                route: "host".to_string(),
                action: action.clone(),
                action_id: Some(13),
                ..ProfileKey::default()
            },
        );
        let mut slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        slots[13] = Some(KeyCfg::behavior(kb_devcfg::TRIG_PRESS | TRIG_RELEASE, 13));

        let out = adopt_device_slots(&old, &slots, 3);
        let key = out.profile.keys.get(&13).unwrap();
        assert_eq!(key.route, "host");
        assert_eq!(key.trigger, "pressRelease");
        assert_eq!(key.action_id, Some(13));
        assert_eq!(key.action, action);

        slots[13] = Some(KeyCfg::behavior(kb_devcfg::TRIG_PRESS, 77));
        let out = adopt_device_slots(&old, &slots, 4);
        let key = out.profile.keys.get(&13).unwrap();
        assert_eq!(key.action_id, Some(77));
        assert_eq!(key.action, ProfileAction::default());
        assert!(out
            .report
            .warnings
            .iter()
            .any(|warning| warning.contains("action_id=77")));
    }

    #[test]
    fn local_mode_is_skipped_and_keeps_existing_value() {
        let old_key = ProfileKey {
            route: "devicePassthrough".to_string(),
            usage: "0x06".to_string(),
            ..ProfileKey::default()
        };
        let old = profile_with(16, old_key.clone());
        let mut slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        let mut local = KeyCfg::none();
        local.mode = MODE_LOCAL;
        slots[16] = Some(local);

        let out = adopt_device_slots(&old, &slots, 5);
        assert_eq!(out.profile.keys.get(&16), Some(&old_key));
        assert!(out.report.skipped.contains(&16));
        assert!(out
            .report
            .warnings
            .iter()
            .any(|warning| warning.contains("MODE_LOCAL")));
    }

    #[test]
    fn unread_slot_is_not_treated_as_none() {
        let old = profile_with(
            2,
            ProfileKey {
                route: "deviceMacro".to_string(),
                macro_steps: vec![ProfileStep {
                    id: "s1".to_string(),
                    keys: "Ctrl+C".to_string(),
                    ..ProfileStep::default()
                }],
                ..ProfileKey::default()
            },
        );
        let mut slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        slots[2] = None;

        let out = adopt_device_slots(&old, &slots, 6);
        assert_eq!(out.profile.keys.get(&2), old.keys.get(&2));
        assert!(out.report.skipped.contains(&2));
    }

    #[test]
    fn same_data_is_not_changed() {
        let slots = vec![Some(KeyCfg::none()); SLOT_COUNT];
        let first = adopt_device_slots(&Profile::default(), &slots, 9);
        let second = adopt_device_slots(&first.profile, &slots, 9);
        assert!(!second.changed);
        assert_eq!(second.profile.updated_at_ms, first.profile.updated_at_ms);
    }
}
