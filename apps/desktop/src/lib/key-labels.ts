/**
 * HID usage → 人可读标签。
 *
 * 设备只回读 `usage/modifier/consumer_usage`，没有键名；自动同步到本地 profile 后
 * 如果直接显示 `0x57`，键位页几乎不可读。这里把常用键盘页与消费页 usage 映射成
 * `+`、`1`、`A`、`Enter`、`音量 +` 等键帽/宏文案。
 *
 * 注意：这里只做“显示”，不改变编码。编码仍使用原 usage。
 */

import type { MacroStep } from "./types";

export type Translate = (key: string, params?: Record<string, string | number>) => string;

const KEYBOARD_USAGE: Record<number, string> = {
  0x04: "A", 0x05: "B", 0x06: "C", 0x07: "D", 0x08: "E", 0x09: "F", 0x0a: "G",
  0x0b: "H", 0x0c: "I", 0x0d: "J", 0x0e: "K", 0x0f: "L", 0x10: "M", 0x11: "N",
  0x12: "O", 0x13: "P", 0x14: "Q", 0x15: "R", 0x16: "S", 0x17: "T", 0x18: "U",
  0x19: "V", 0x1a: "W", 0x1b: "X", 0x1c: "Y", 0x1d: "Z",
  0x1e: "1", 0x1f: "2", 0x20: "3", 0x21: "4", 0x22: "5", 0x23: "6", 0x24: "7",
  0x25: "8", 0x26: "9", 0x27: "0",
  0x28: "Enter", 0x29: "Esc", 0x2a: "Backspace", 0x2b: "Tab", 0x2c: "Space",
  0x2d: "-", 0x2e: "=", 0x2f: "[", 0x30: "]", 0x31: "\\", 0x32: "#", 0x33: ";",
  0x34: "'", 0x35: "`", 0x36: ",", 0x37: ".", 0x38: "/",
  0x39: "Caps Lock", 0x3a: "F1", 0x3b: "F2", 0x3c: "F3", 0x3d: "F4", 0x3e: "F5",
  0x3f: "F6", 0x40: "F7", 0x41: "F8", 0x42: "F9", 0x43: "F10", 0x44: "F11", 0x45: "F12",
  0x46: "Print Screen", 0x47: "Scroll Lock", 0x48: "Pause", 0x49: "Insert",
  0x4a: "Home", 0x4b: "Page Up", 0x4c: "Delete", 0x4d: "End", 0x4e: "Page Down",
  0x4f: "→", 0x50: "←", 0x51: "↓", 0x52: "↑",
  0x53: "Num Lock", 0x54: "/", 0x55: "*", 0x56: "-", 0x57: "+", 0x58: "Enter",
  0x59: "1", 0x5a: "2", 0x5b: "3", 0x5c: "4", 0x5d: "5", 0x5e: "6", 0x5f: "7",
  0x60: "8", 0x61: "9", 0x62: "0", 0x63: ".", 0x64: "\\", 0x65: "Menu",
  0x66: "Power", 0x67: "=",
  0x68: "F13", 0x69: "F14", 0x6a: "F15", 0x6b: "F16", 0x6c: "F17", 0x6d: "F18",
  0x6e: "F19", 0x6f: "F20", 0x70: "F21", 0x71: "F22", 0x72: "F23", 0x73: "F24",
  0x74: "Execute", 0x75: "Help", 0x76: "Menu", 0x77: "Select", 0x78: "Stop",
  0x79: "Again", 0x7a: "Undo", 0x7b: "Cut", 0x7c: "Copy", 0x7d: "Paste",
  0x7e: "Find", 0x7f: "Mute", 0x80: "Volume +", 0x81: "Volume -",
  0x82: "Caps Lock", 0x83: "Num Lock", 0x84: "Scroll Lock", 0x85: ",", 0x86: "=",
  0xe0: "Left Ctrl", 0xe1: "Left Shift", 0xe2: "Left Alt", 0xe3: "Left Win",
  0xe4: "Right Ctrl", 0xe5: "Right Shift", 0xe6: "Right Alt", 0xe7: "Right Win",
};

/** 消费页（多媒体）usage → i18n key。 */
const CONSUMER_USAGE: Record<number, string> = {
  0xb0: "keys.display.consumer.play",
  0xb1: "keys.display.consumer.pause",
  0xb2: "keys.display.consumer.record",
  0xb3: "keys.display.consumer.fastForward",
  0xb4: "keys.display.consumer.rewind",
  0xb5: "keys.display.consumer.nextTrack",
  0xb6: "keys.display.consumer.previousTrack",
  0xb7: "keys.display.consumer.stop",
  0xb8: "keys.display.consumer.eject",
  0xcd: "keys.display.consumer.playPause",
  0xe0: "keys.display.consumer.volume",
  0xe2: "keys.display.consumer.mute",
  0xe9: "keys.display.consumer.volumeUp",
  0xea: "keys.display.consumer.volumeDown",
  0x6f: "keys.display.consumer.brightnessUp",
  0x70: "keys.display.consumer.brightnessDown",
};

export function parseUsage(value: string | number | undefined): number | undefined {
  if (typeof value === "number") return Number.isFinite(value) ? value : undefined;
  if (!value) return undefined;
  const text = value.trim();
  if (!text || text.toLowerCase() === "none") return undefined;
  const parsed = /^0x/i.test(text) ? Number.parseInt(text.slice(2), 16) : Number(text);
  return Number.isFinite(parsed) ? parsed : undefined;
}

export function parseModifier(value: string | number | undefined): number {
  const parsed = parseUsage(value);
  return parsed === undefined ? 0 : parsed;
}

export function modifierLabel(mask: number): string {
  const names: string[] = [];
  if (mask & 0x01) names.push("Ctrl");
  if (mask & 0x02) names.push("Shift");
  if (mask & 0x04) names.push("Alt");
  if (mask & 0x08) names.push("Win");
  return names.join("+");
}

export function keyboardUsageLabel(usage: number | undefined): string | undefined {
  if (usage === undefined) return undefined;
  return KEYBOARD_USAGE[usage] ?? `0x${usage.toString(16).toUpperCase().padStart(2, "0")}`;
}

/** `usage + modifier` → `Ctrl+C` / `+` / `1`。 */
export function bindingLabel(usage: string | undefined, modifier: string | undefined): string {
  const key = keyboardUsageLabel(parseUsage(usage));
  if (!key) return "";
  const mods = modifierLabel(parseModifier(modifier));
  return mods ? `${mods}+${key}` : key;
}

/** 直通键在键帽/右栏上的唯一文案入口。 */
export function configKeyLabel(config: {
  usage?: string;
  modifier?: string;
  captureLabel?: string;
}): string {
  const capture = config.captureLabel?.trim();
  if (capture && !looksLikeHexExpression(capture)) return capture;
  return bindingLabel(config.usage, config.modifier) || config.usage?.trim() || "";
}

export function bindingLabelFromNumbers(usage: number | undefined, modifier: number | undefined): string {
  const key = keyboardUsageLabel(usage);
  if (!key) return "";
  const mods = modifierLabel(modifier ?? 0);
  return mods ? `${mods}+${key}` : key;
}

export function consumerUsageLabel(usage: number | undefined, t: Translate): string {
  if (usage === undefined) return "";
  const key = CONSUMER_USAGE[usage];
  if (key) return t(key);
  return `Consumer 0x${usage.toString(16).toUpperCase().padStart(4, "0")}`;
}

const HEX_TOKEN = /^0x[0-9a-f]+$/i;
const HEX_EXPRESSION = /^(?:(?:Ctrl|Shift|Alt|Win)\+)*0x[0-9a-f]+(?:\+0x[0-9a-f]+)*$/i;

/** 自动同步生成的标签（如 `Ctrl+0x06` / `0x57`）不是用户输入，可再翻译。 */
export function looksLikeHexExpression(value: string): boolean {
  return HEX_EXPRESSION.test(value.trim());
}

function humanizeHexExpression(value: string): string {
  return value
    .split("+")
    .map((part) => {
      const token = part.trim();
      if (!HEX_TOKEN.test(token)) return token;
      const usage = Number.parseInt(token.slice(2), 16);
      return keyboardUsageLabel(usage) ?? token;
    })
    .join("+");
}

/** 宏步骤的显示文案；用户手工捕获的 `Ctrl+C` 原样保留。 */
export function macroStepLabel(step: MacroStep, t: Translate): string {
  if (step.kind === "delay") return "";
  if (step.report === "consumer") {
    // 旧 profile 可能只有 `keys: "Consumer 0x00E9"`，没有 consumerUsage。
    const fromKeys = /0x([0-9a-f]+)/i.exec(step.keys ?? "");
    const fromKey = fromKeys?.[1];
    const usage = step.consumerUsage
      ?? (fromKey ? Number.parseInt(fromKey, 16) : undefined);
    return consumerUsageLabel(usage, t);
  }

  const raw = (step.keys ?? "").trim();
  if (raw && !looksLikeHexExpression(raw)) return raw;
  if (raw && looksLikeHexExpression(raw)) {
    const humanized = humanizeHexExpression(raw);
    if (humanized) return humanized;
  }
  return bindingLabelFromNumbers(step.usage, step.modifier) || t("keys.panel.macro.pressKey");
}
