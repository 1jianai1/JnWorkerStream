import type { KeyDisplay } from "../../../lib/keypad";

/**
 * 键位布局条目（`assets/layout.json`）。
 *
 * 几何用 KLE 的语义：`row/col` 是左上角所在的网格单元，`w/h` 是占多少个 1u 单元
 * （默认 1）。实物 17 键小键盘里 `+` 与 `Enter` 是 `h: 2`，`0` 是 `w: 2`。
 *
 * 编码器（EC11）不是网格里的键帽：`kind: "encoder"` 的三条记录（按下 / 右旋 / 左旋）
 * 只参与配置与选中，由舞台的"旋钮岛"渲染。
 */
export interface KeyLayoutEntry {
  key_id: number;
  /** 固件逻辑键名（`KEY0`..`KEY16` / `EC11-SW` / `EC11-CW` / `EC11CCW`）。 */
  device_key?: string;
  /** 设备槽位（固件 `KEYMAP` 行号，按 `device_key` 反查）。 */
  slot?: number;
  kind?: "key" | "encoder";
  /** 仅 encoder 使用：按下 / 顺时针 / 逆时针。 */
  axis?: "press" | "cw" | "ccw";
  row: number;
  col: number;
  /** 宽度，单位 1u（默认 1）。 */
  w?: number;
  /** 高度，单位 1u（默认 1）。 */
  h?: number;
  label_zh: string;
  label_en: string;
  /** 键帽下排的小字（NumLock 关时的导航功能）。 */
  sub_zh?: string;
  sub_en?: string;
}

export interface KeyLayout {
  model: string;
  grid: { rows: number; cols: number };
  keys: KeyLayoutEntry[];
}

export interface KeypadStageProps {
  layout: KeyLayout;
  /** 按 `key_id` 索引的语义视图（2D/3D/旋钮岛共用）。 */
  displays: KeyDisplay[];
  selected: number | null;
  onSelect: (keyId: number | null) => void;
  describeKey: (keyId: number) => string;
  /** 正在被设备按下的槽位（`key-event` 实时高亮）。 */
  liveSlots?: number[];
  /** 不匹配当前筛选的键（降到 18% 不透明度，不隐藏）。 */
  dimmedKeyIds?: number[];
  onUnavailable?: () => void;
}

/** 物理键帽（不含 EC11 三个事件槽）。 */
export function physicalKeys(layout: KeyLayout): KeyLayoutEntry[] {
  return layout.keys.filter((entry) => entry.kind !== "encoder");
}

/** 编码器事件槽（按下 / 右旋 / 左旋）。 */
export function encoderKeys(layout: KeyLayout): KeyLayoutEntry[] {
  return layout.keys.filter((entry) => entry.kind === "encoder");
}

/** 键的占位尺寸（单位 u）。 */
export function keySpan(entry: KeyLayoutEntry): { w: number; h: number } {
  return { w: entry.w ?? 1, h: entry.h ?? 1 };
}

/** 键中心相对整块板中心的位置（单位 u，2D 与 3D 共用这套坐标）。 */
export function keyCenterUnits(
  entry: KeyLayoutEntry,
  grid: KeyLayout["grid"],
): { x: number; y: number } {
  const { w, h } = keySpan(entry);
  return {
    x: entry.col + w / 2 - grid.cols / 2,
    y: entry.row + h / 2 - grid.rows / 2,
  };
}

/** 2D 骨架坐标：左上角 + 尺寸（键帽之间留 `gap` 缝，底板外扩 `margin`）。 */
export function keyRect(
  entry: KeyLayoutEntry,
  cell: number,
  gap: number,
  margin: number,
): { x: number; y: number; w: number; h: number } {
  const { w, h } = keySpan(entry);
  return {
    x: margin + entry.col * cell + gap / 2,
    y: margin + entry.row * cell + gap / 2,
    w: w * cell - gap,
    h: h * cell - gap,
  };
}

export function keySlot(entry: KeyLayoutEntry): number {
  return entry.slot ?? entry.key_id;
}

export function keyLabel(layout: KeyLayout, keyId: number, locale: "zh-CN" | "en-US"): string {
  const entry = layout.keys.find((key) => key.key_id === keyId);
  if (!entry) return `K${keyId}`;
  return locale === "zh-CN" ? entry.label_zh : entry.label_en;
}

export function keySubLabel(layout: KeyLayout, keyId: number, locale: "zh-CN" | "en-US"): string {
  const entry = layout.keys.find((key) => key.key_id === keyId);
  const sub = locale === "zh-CN" ? entry?.sub_zh : entry?.sub_en;
  return sub ?? "";
}

/** 点是否落在某个键的矩形内（单位 u，左闭右开）；编码器不参与几何命中。 */
export function keyAtPoint(layout: KeyLayout, x: number, y: number): KeyLayoutEntry | null {
  for (const entry of layout.keys) {
    if (entry.kind === "encoder") continue;
    const { w, h } = keySpan(entry);
    if (x >= entry.col && x < entry.col + w && y >= entry.row && y < entry.row + h) return entry;
  }
  return null;
}

/**
 * 方向键移动：按几何找相邻键，而不是按行/列精确匹配。
 *
 * 精确匹配会在 `+`（h=2）或 `0`（w=2）旁边断掉：从 `+` 往下应该落到 `Enter`，
 * 从 `0` 往右应该落到 `.`。这里把「当前键边缘往外挪半个单元」作为探测点。
 */
export function neighborKey(
  layout: KeyLayout,
  keyId: number,
  direction: "left" | "right" | "up" | "down",
): number | null {
  const entry = layout.keys.find((key) => key.key_id === keyId);
  if (!entry) return null;
  const { w, h } = keySpan(entry);
  const centerX = entry.col + w / 2;
  const centerY = entry.row + h / 2;
  const probe = {
    left: { x: entry.col - 0.5, y: centerY },
    right: { x: entry.col + w + 0.5, y: centerY },
    up: { x: centerX, y: entry.row - 0.5 },
    down: { x: centerX, y: entry.row + h + 0.5 },
  }[direction];
  const hit = keyAtPoint(layout, probe.x, probe.y);
  return hit && hit.key_id !== keyId ? hit.key_id : null;
}

/** 同一行带里最左/最右的键（`Home` / `End`）。 */
export function edgeKey(layout: KeyLayout, keyId: number, edge: "start" | "end"): number | null {
  const entry = layout.keys.find((key) => key.key_id === keyId);
  if (!entry) return null;
  const sameRow = layout.keys.filter((key) => key.row === entry.row && key.kind !== "encoder");
  if (sameRow.length === 0) return null;
  const sorted = [...sameRow].sort((a, b) => (edge === "start" ? a.col - b.col : b.col - a.col));
  return sorted[0]?.key_id ?? null;
}
