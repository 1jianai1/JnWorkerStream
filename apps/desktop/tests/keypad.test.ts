import { describe, expect, it } from "vitest";
import type { DeviceSlot, KeyConfig, MacroStep } from "../src/lib/types";
import {
  deriveKeyDisplay,
  deviceMatchesConfig,
  emptyKeyConfig,
  isConfigured,
  macroDuration,
  macroStepCount,
  validateKeyConfig,
} from "../src/lib/keypad";

const t = (key: string, params?: Record<string, string | number>) => {
  if (!params) return key;
  return `${key}:${Object.values(params).join("/")}`;
};

function config(overrides: Partial<KeyConfig> = {}): KeyConfig {
  return { ...emptyKeyConfig(), ...overrides };
}

function keysStep(id: string, keys: string): MacroStep {
  return { id, kind: "keys", keys, delayMs: 30, report: "keyboard" };
}

function slot(overrides: Partial<DeviceSlot> = {}): DeviceSlot {
  return {
    slot: 0,
    name: "KEY2",
    present: true,
    mode: 0,
    mode_name: "none",
    trigger: 1,
    step_count: 0,
    action_id: 0,
    ...overrides,
  };
}

describe("keypad model", () => {
  it("detects configured keys per route", () => {
    expect(isConfigured(config())).toBe(false);
    expect(isConfigured(config({ route: "devicePassthrough", usage: "0x06" }))).toBe(true);
    expect(isConfigured(config({ route: "deviceMacro", macro: [keysStep("a", "Ctrl+C")] }))).toBe(true);
    expect(isConfigured(config({ route: "host", action: { ...emptyKeyConfig().action, target: "notepad.exe" } }))).toBe(true);
  });

  it("derives the write target from the route", () => {
    expect(validateKeyConfig(config({ route: "none" })).target).toBe("both");
    expect(validateKeyConfig(config({ route: "deviceMacro" })).target).toBe("both");
    expect(validateKeyConfig(config({ route: "host" })).target).toBe("host");
  });

  it("rejects host routing that still carries device macro steps", () => {
    const result = validateKeyConfig(config({ route: "host", macro: [keysStep("a", "A")] }));
    expect(result.ok).toBe(false);
    expect(result.code).toBe("conflict");
  });

  it("requires a host action target and a passthrough usage", () => {
    expect(validateKeyConfig(config({ route: "host" })).code).toBe("targetRequired");
    expect(validateKeyConfig(config({ route: "devicePassthrough" })).code).toBe("usageRequired");
    expect(validateKeyConfig(config({ route: "deviceMacro" })).code).toBe("stepRequired");
  });

  it("enforces 8 macro steps and the 10 s delay ceiling", () => {
    const nine = Array.from({ length: 9 }, (_, index) => keysStep(String(index), "A"));
    expect(validateKeyConfig(config({ route: "deviceMacro", macro: nine })).code).toBe("stepLimit");

    const slow = [keysStep("a", "A"), { id: "d", kind: "delay" as const, keys: "", delayMs: 10001 }];
    expect(validateKeyConfig(config({ route: "deviceMacro", macro: slow })).code).toBe("overLimit");
  });

  it("computes firmware duration and step count (hold fixed at 20 ms)", () => {
    expect(macroStepCount([keysStep("a", "A"), { id: "d", kind: "delay", keys: "", delayMs: 30 }])).toBe(1);
    expect(macroDuration([keysStep("a", "A")])).toBe(50);
    expect(macroDuration([{ id: "d", kind: "delay", keys: "", delayMs: 30 }])).toBe(30);
  });

  it("matches device mode/step/action without inventing step content", () => {
    expect(deviceMatchesConfig(slot(), config({ route: "none" }), 0)).toBe(true);
    expect(deviceMatchesConfig(slot({ mode: 1, step_count: 1 }), config({ route: "devicePassthrough", usage: "0x06" }), 0)).toBe(true);
    expect(deviceMatchesConfig(slot({ mode: 1, step_count: 2 }), config({ route: "deviceMacro", macro: [keysStep("a", "A"), keysStep("b", "B")] }), 0)).toBe(true);
    expect(deviceMatchesConfig(slot({ mode: 2, action_id: 3 }), config({ route: "host" }), 3)).toBe(true);
    expect(deviceMatchesConfig(slot({ mode: 2, action_id: 3 }), config({ route: "host", actionId: 3 }), 13)).toBe(true);
    expect(deviceMatchesConfig(slot({ mode: 2, action_id: 3 }), config({ route: "host", actionId: 4 }), 13)).toBe(false);
    expect(deviceMatchesConfig(slot({ mode: 1, step_count: 3 }), config({ route: "devicePassthrough", usage: "0x06" }), 0)).toBe(false);
  });

  it("translates HID usages into readable key labels", () => {
    const plus = config({ route: "devicePassthrough", usage: "0x57", captureLabel: "0x57" });
    expect(deriveKeyDisplay(
      { keyId: 7, slot: 14, device: slot({ slot: 14, mode: 1, step_count: 1 }), saved: plus, draft: plus, online: true, calibrated: true, view: "draft" },
      t,
    ).label).toBe("+");

    const digit = config({ route: "devicePassthrough", usage: "0x59", modifier: "none" });
    expect(deriveKeyDisplay(
      { keyId: 11, slot: 12, device: slot({ slot: 12, mode: 1, step_count: 1 }), saved: digit, draft: digit, online: true, calibrated: true, view: "draft" },
      t,
    ).label).toBe("1");

    const macro = config({
      route: "deviceMacro",
      macro: [{ id: "s1", kind: "keys", keys: "Ctrl+0x06", usage: 0x06, modifier: 0x01, delayMs: 0, report: "keyboard" }],
    });
    expect(deriveKeyDisplay(
      { keyId: 0, slot: 6, device: slot({ slot: 6, mode: 1, step_count: 1 }), saved: macro, draft: macro, online: true, calibrated: true, view: "draft" },
      t,
    ).label).toBe("Ctrl+C");

    const volume = config({
      route: "deviceMacro",
      macro: [{ id: "s1", kind: "keys", keys: "", consumerUsage: 0xe9, delayMs: 0, report: "consumer" }],
    });
    const display = deriveKeyDisplay(
      { keyId: 18, slot: 18, device: slot({ slot: 18, mode: 1, step_count: 1 }), saved: volume, draft: volume, online: true, calibrated: true, view: "draft" },
      t,
    );
    expect(display.label).toBe("keys.display.consumer.volumeUp");
    expect(display.sublabel).toBe("keys.display.sub.consumer");
  });

  it("renders configured labels and dirty badges", () => {
    const draft = config({ route: "host", name: "VS Code", action: { ...emptyKeyConfig().action, target: "Code.exe" } });
    const saved = config();
    const display = deriveKeyDisplay(
      { keyId: 4, slot: 4, device: slot({ slot: 4, mode: 2, action_id: 4 }), saved, draft, online: true, calibrated: true, view: "draft" },
      t,
    );
    expect(display.category).toBe("action");
    expect(display.label).toBe("VS Code");
    expect(display.badges).toContain("dirty");
    expect(display.badges).toContain("needsHost");
  });

  it("never renders a missing action reference as unset", () => {
    const display = deriveKeyDisplay(
      { keyId: 7, slot: 7, device: slot({ slot: 7, mode: 2, action_id: 7 }), saved: config(), draft: config(), online: true, calibrated: true, view: "draft" },
      t,
    );
    expect(display.category).toBe("action");
    expect(display.label).toBe("keys.display.refMissing");
    expect(display.badges).toContain("refMissing");
  });

  it("shows the device truth when there is no local config", () => {
    const display = deriveKeyDisplay(
      { keyId: 9, slot: 9, device: slot({ slot: 9, name: "KEY16", mode: 1, step_count: 3 }), saved: undefined, draft: config(), online: true, calibrated: true, view: "draft" },
      t,
    );
    expect(display.category).toBe("macro");
    expect(display.stepCount).toBe(3);
  });
});
