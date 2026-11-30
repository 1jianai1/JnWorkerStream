/**
 * 固件槽位名（`kb_config_slot_name()` / `kb-devcfg::SLOT_NAMES` 逐字一致）。
 *
 * **索引 = 协议 slot**，不是物理键号。固件 `keymap.h` 的 `KEYMAP_KEY_LIST` 顺序：
 * `KEY2, KEY1, KEY6, KEY9, KEY8, KEY5, KEY0, KEY4, KEY14, KEY16, KEY13,
 *  KEY15, KEY11, KEY12, KEY7, KEY10, KEY3`，后面接 EC11 三个槽。
 *
 * 物理键 `KEYx`（KEY0 左上角，按行递增）要按**名字**反查这里的下标：
 * 例如物理 KEY0 在表里第 6 行 → slot 6；物理 KEY11 在第 12 行 → slot 12。
 */
export const DEVICE_SLOT_NAMES = [
  "KEY2",
  "KEY1",
  "KEY6",
  "KEY9",
  "KEY8",
  "KEY5",
  "KEY0",
  "KEY4",
  "KEY14",
  "KEY16",
  "KEY13",
  "KEY15",
  "KEY11",
  "KEY12",
  "KEY7",
  "KEY10",
  "KEY3",
  "EC11-SW",
  "EC11-CW",
  "EC11CCW",
] as const;

/** 固件逻辑键名 → 协议 slot；找不到返回 `undefined`。 */
export function slotForDeviceKey(name: string): number | undefined {
  const slot = DEVICE_SLOT_NAMES.indexOf(name as (typeof DEVICE_SLOT_NAMES)[number]);
  return slot >= 0 ? slot : undefined;
}

/** 协议 slot → 固件逻辑键名。 */
export function deviceKeyForSlot(slot: number): string | undefined {
  return DEVICE_SLOT_NAMES[slot];
}

/** 物理键 `key_id`（0..16）对应的固件逻辑键名。 */
export function physicalDeviceKey(keyId: number): string {
  return `KEY${keyId}`;
}

/** 布局条目的期望固件键名（EC11 用显式 `device_key`）。 */
export function expectedDeviceKey(entry: { key_id: number; device_key?: string }): string {
  return entry.device_key ?? physicalDeviceKey(entry.key_id);
}

/**
 * 解析运行时 `key_id → slot` 映射。
 *
 * `profile.layout` 只有通过**名字校验**才生效（防止旧版把 slot 当 key_id 的错误表覆盖正确映射）；
 * 不合法时回退到 `layout.json` 的静态 `slot`。
 */
export function resolveSlotMap(
  profileLayout: Record<string, number> | undefined,
  layout: { keys: Array<{ key_id: number; slot?: number; device_key?: string }> },
): Record<string, number> {
  const map: Record<string, number> = {};
  for (const entry of layout.keys) {
    const keyId = String(entry.key_id);
    const expected = expectedDeviceKey(entry);
    const candidate = profileLayout?.[keyId];
    const fallback = entry.slot ?? entry.key_id;
    map[keyId] = typeof candidate === "number" && DEVICE_SLOT_NAMES[candidate] === expected
      ? candidate
      : fallback;
  }
  return map;
}

/**
 * 校验设备返回的 `KEYMAP` 名字是否与本地布局一致。
 *
 * 返回不一致项；`slots` 来自 `keys-state`。设备没报名字（`names_known=false`）时返回空。
 */
export function keymapMismatches(
  entries: Array<{ key_id: number; slot?: number; device_key?: string }>,
  slots: Array<{ slot: number; name: string }> | undefined,
  namesKnown: boolean,
): Array<{ keyId: number; slot: number; expected: string; actual: string }> {
  if (!namesKnown || !slots) return [];
  const bySlot = new Map(slots.map((slot) => [slot.slot, slot.name]));
  const mismatches: Array<{ keyId: number; slot: number; expected: string; actual: string }> = [];
  for (const entry of entries) {
    const slot = entry.slot ?? entry.key_id;
    const actual = bySlot.get(slot);
    const expected = expectedDeviceKey(entry);
    if (actual && actual !== expected) {
      mismatches.push({ keyId: entry.key_id, slot, expected, actual });
    }
  }
  return mismatches;
}
