import { describe, expect, it } from "vitest";
import { KEYPAD_LAYOUT, KEY_COUNT } from "../src/lib/layout";
import {
  DEVICE_SLOT_NAMES,
  physicalDeviceKey,
  resolveSlotMap,
  slotForDeviceKey,
} from "../src/lib/device-slots";
import {
  edgeKey,
  encoderKeys,
  keyAtPoint,
  keyCenterUnits,
  keyLabel,
  keyRect,
  keySlot,
  keySpan,
  keySubLabel,
  neighborKey,
  physicalKeys,
} from "../src/features/keys/stage/types";

/**
 * 实体键盘几何回归：17 个物理键帽 + 3 个 EC11 事件槽。
 * 不能退回「4×4 均匀网格」；EC11 不占网格单元。KLE 原始数据见仓库根的 `keyboard-layout.json`。
 */
describe("physical keypad layout", () => {
  const layout = KEYPAD_LAYOUT;
  const keys = physicalKeys(layout);

  it("is the 17-key numpad plus 3 encoder slots", () => {
    expect(KEY_COUNT).toBe(20);
    expect(keys).toHaveLength(17);
    expect(encoderKeys(layout).map((entry) => entry.key_id)).toEqual([17, 18, 19]);
    expect(layout.grid).toEqual({ rows: 5, cols: 4 });
    expect(layout.keys.map((key) => key.key_id)).toEqual(Array.from({ length: 20 }, (_, index) => index));
    expect(new Set(layout.keys.map(keySlot)).size).toBe(20);
  });

  it("maps physical KEYx to firmware table slot by name", () => {
    // 固件 slot = KEYMAP_KEY_LIST 表序号；物理 KEYx 必须反查名字，不能用 key_id。
    for (const entry of keys) {
      expect(entry.device_key).toBe(physicalDeviceKey(entry.key_id));
      expect(DEVICE_SLOT_NAMES[keySlot(entry)]).toBe(entry.device_key);
      expect(slotForDeviceKey(entry.device_key!)).toBe(keySlot(entry));
    }
    expect(keySlot(layout.keys[0]!)).toBe(6);   // NumLock -> KEY0，表里第 6 行
    expect(keySlot(layout.keys[3]!)).toBe(16);  // - -> KEY3，表里第 16 行
    expect(keySlot(layout.keys[11]!)).toBe(12); // 1 -> KEY11，表里第 12 行
    expect(keySlot(layout.keys[16]!)).toBe(9);  // . -> KEY16，表里第 9 行
  });

  it("keeps the EC11 slots at 17/18/19", () => {
    for (const entry of encoderKeys(layout)) {
      expect(keySlot(entry)).toBe(entry.key_id);
      expect(DEVICE_SLOT_NAMES[keySlot(entry)]).toBe(entry.device_key);
    }
  });

  it("rejects a stale identity profile layout instead of overriding the corrected map", () => {
    const staticMap = resolveSlotMap(undefined, layout);
    expect(staticMap["0"]).toBe(6);

    // 旧版把 key_id 当 slot 写进 profile：名字校验必须拒绝它。
    const stale: Record<string, number> = {};
    for (let keyId = 0; keyId < 20; keyId += 1) stale[String(keyId)] = keyId;
    const resolved = resolveSlotMap(stale, layout);
    expect(resolved["0"]).toBe(6);
    expect(resolved["11"]).toBe(12);
    expect(resolved["16"]).toBe(9);
  });

  it("covers every grid cell exactly once with physical keys", () => {
    const covered = new Map<string, number>();
    for (const entry of keys) {
      const { w, h } = keySpan(entry);
      for (let row = entry.row; row < entry.row + h; row += 1) {
        for (let col = entry.col; col < entry.col + w; col += 1) {
          expect(row).toBeLessThan(layout.grid.rows);
          expect(col).toBeLessThan(layout.grid.cols);
          const token = `${row}:${col}`;
          expect(covered.has(token)).toBe(false);
          covered.set(token, entry.key_id);
        }
      }
    }
    expect(covered.size).toBe(layout.grid.rows * layout.grid.cols);
  });

  it("keeps the tall and wide keys of the real numpad", () => {
    const plus = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === "+");
    const enter = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === "Enter");
    const zero = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === "0");
    expect(plus && keySpan(plus)).toEqual({ w: 1, h: 2 });
    expect(enter && keySpan(enter)).toEqual({ w: 1, h: 2 });
    expect(zero && keySpan(zero)).toEqual({ w: 2, h: 1 });
    // `+` 与 `Enter` 都在最右列；`0` 在最后一行最左。
    expect(plus?.col).toBe(3);
    expect(enter?.col).toBe(3);
    expect(zero).toMatchObject({ row: 4, col: 0 });
  });

  it("has the dual (numlock / navigation) legends", () => {
    const home = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === "7");
    expect(home && keySubLabel(layout, home.key_id, "en-US")).toBe("Home");
    const dot = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === ".");
    expect(dot && keySubLabel(layout, dot.key_id, "zh-CN")).toBe("Del");
  });

  it("moves by geometry, not by exact row/col match", () => {
    const id = (label: string) => layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === label)?.key_id;
    const plus = id("+")!;
    const enter = id("Enter")!;
    const zero = id("0")!;
    const dot = id(".")!;
    // `+` 高 2u，往下必须落到紧贴的 `Enter`，而不是网格上的空槽。
    expect(neighborKey(layout, plus, "down")).toBe(enter);
    // `0` 宽 2u，往右落到 `.`。
    expect(neighborKey(layout, zero, "right")).toBe(dot);
    // 顶行四颗与 Home/End。
    expect(edgeKey(layout, id("1")!, "start")).toBe(id("1"));
    expect(edgeKey(layout, 0, "end")).toBe(3);
    expect(keyAtPoint(layout, 0.5, 0.5)?.key_id).toBe(0);
    expect(keyAtPoint(layout, 2.5, 4.5)?.key_id).toBe(dot);
    // `Enter` 占满右下两格。
    expect(keyAtPoint(layout, 3.5, 4.5)?.key_id).toBe(enter);
  });

  it("projects the layout into 2D rects and 3D centers", () => {
    const CELL = 148;
    const GAP = 18;
    const MARGIN = 34;
    const plus = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === "+")!;
    const zero = layout.keys.find((key) => keyLabel(layout, key.key_id, "en-US") === "0")!;
    const numlock = layout.keys[0]!;

    // 2D：`+` 高 2u、`0` 宽 2u。
    expect(keyRect(plus, CELL, GAP, MARGIN)).toEqual({
      x: MARGIN + 3 * CELL + GAP / 2,
      y: MARGIN + 1 * CELL + GAP / 2,
      w: CELL - GAP,
      h: 2 * CELL - GAP,
    });
    expect(keyRect(zero, CELL, GAP, MARGIN).w).toBe(2 * CELL - GAP);
    expect(keyRect(numlock, CELL, GAP, MARGIN).h).toBe(CELL - GAP);

    // 3D：中心以整板中心为原点，4 列 × 5 行。
    expect(keyCenterUnits(numlock, layout.grid)).toEqual({ x: -1.5, y: -2 });
    expect(keyCenterUnits(plus, layout.grid)).toEqual({ x: 1.5, y: -0.5 });
    expect(keyCenterUnits(zero, layout.grid)).toEqual({ x: -1, y: 2 });
  });
});
