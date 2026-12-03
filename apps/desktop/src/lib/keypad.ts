import type { DeviceSlot, HostAction, KeyConfig, KeyRoute, KeyTrigger, MacroStep } from "./types";
import { configKeyLabel, macroStepLabel } from "./key-labels";

export type KeyApplyTarget = "device" | "host" | "both";
export type KeyCategory = "none" | "passthrough" | "macro" | "action" | "local" | "unknown";
export type KeyBadge =
  | "dirty"
  | "pending"
  | "conflict"
  | "mismatch"
  | "refMissing"
  | "needsHost"
  | "offline"
  | "uncalibrated";

export type Translate = (key: string, params?: Record<string, string | number>) => string;

export interface KeyDisplay {
  keyId: number;
  slot: number;
  category: KeyCategory;
  label: string;
  sublabel: string;
  stepCount: number;
  /** 设备槽里记录的 action_id（仅 action 类有意义）。 */
  actionId?: number;
  badges: KeyBadge[];
  source: "device" | "draft";
  tooltip: string;
}

export function emptyAction(): HostAction {
  return {
    kind: "launch",
    target: "",
    args: "",
    shell: "powershell",
    timeoutMs: 15000,
  };
}

export function emptyKeyConfig(route: KeyRoute = "none"): KeyConfig {
  return {
    route,
    usage: "",
    modifier: "none",
    macro: [],
    action: emptyAction(),
    trigger: "press",
  };
}

export function isConfigured(config: KeyConfig | undefined): boolean {
  if (!config) return false;
  if (config.route === "none") return false;
  if (config.route === "devicePassthrough") return config.usage.trim().length > 0;
  if (config.route === "deviceMacro") return config.macro.some((step) => step.kind === "keys");
  return config.action.target.trim().length > 0;
}

/** 参与编码的按键步数（`delay` 步会并入下一键步，不计入固件 step_count）。 */
export function macroStepCount(macro: MacroStep[]): number {
  return macro.filter((step) => step.kind === "keys").length;
}

/** 展示用时长：每步按键固定保持 20 ms + 该步 delay。 */
export function macroDuration(macro: MacroStep[]): number {
  return macro.reduce(
    (total, step) => total + step.delayMs + (step.kind === "keys" ? 20 : 0),
    0,
  );
}

export function macroTotalDelay(macro: MacroStep[]): number {
  return macro.reduce((total, step) => total + Math.max(0, step.delayMs), 0);
}

export interface KeyValidation {
  ok: boolean;
  target: KeyApplyTarget;
  code?: "conflict" | "overLimit" | "targetRequired" | "stepRequired" | "stepLimit" | "usageRequired";
}

/**
 * 与固件 `kb_config.c` 对齐的前端校验（比固件更严，把可预判错误挡在发送前）：
 * - `ROUTE=host` 不能再带宏步骤；
 * - 宏 1..8 步、总延时 ≤ 10 s、每步必须有 usage；
 * - 直通必须有 usage；上位机动作必须有目标。
 */
export function validateKeyConfig(config: KeyConfig): KeyValidation {
  const target: KeyApplyTarget = config.route === "host" ? "host" : "both";

  if (config.route === "host" && config.macro.length > 0) {
    return { ok: false, target, code: "conflict" };
  }
  if (config.route === "host" && config.action.target.trim().length === 0) {
    return { ok: false, target, code: "targetRequired" };
  }
  if (config.route === "devicePassthrough" && config.usage.trim().length === 0) {
    return { ok: false, target, code: "usageRequired" };
  }
  if (config.route === "deviceMacro") {
    const steps = config.macro.filter((step) => step.kind === "keys");
    if (steps.length === 0) return { ok: false, target, code: "stepRequired" };
    if (steps.length > 8) return { ok: false, target, code: "stepLimit" };
    if (steps.some((step) => step.usage === undefined && (step.keys.trim().length === 0))) {
      return { ok: false, target, code: "usageRequired" };
    }
    if (config.macro.some((step) => step.kind === "keys"
      && step.report === "consumer"
      && (!step.consumerUsage || step.consumerUsage < 1 || step.consumerUsage > 0x3ff))) {
      return { ok: false, target, code: "usageRequired" };
    }
    if (macroTotalDelay(config.macro) > 10_000) {
      return { ok: false, target, code: "overLimit" };
    }
  }
  return { ok: true, target };
}

/** 设备槽位是否与本地配置一致（设备不暴露步骤内容，只比 mode/步数/action_id）。 */
export function deviceMatchesConfig(
  device: DeviceSlot | undefined,
  config: KeyConfig | undefined,
  slot: number,
): boolean {
  if (!device?.present || !config) return false;
  if (config.route === "none") return device.mode === 0;
  if (config.route === "host") {
    return device.mode === 2 && device.action_id === (config.actionId ?? slot);
  }
  const expected = config.route === "devicePassthrough" ? 1 : macroStepCount(config.macro);
  return device.mode === 1 && device.step_count === expected;
}

function categoryFromDevice(device: DeviceSlot | undefined): KeyCategory {
  if (!device?.present) return "none";
  if (device.mode === 0) return "none";
  if (device.mode === 2) return "action";
  if (device.mode === 3) return "local";
  if (device.mode === 1) return device.step_count >= 2 ? "macro" : "passthrough";
  return "unknown";
}

function categoryFromConfig(config: KeyConfig | undefined): KeyCategory {
  if (!config) return "none";
  if (config.route === "none") return "none";
  if (config.route === "deviceMacro") return "macro";
  if (config.route === "host") return "action";
  return "passthrough";
}

function actionLabel(action: HostAction): string {
  const named = (action.name ?? "").trim();
  if (named) return named;
  const target = action.target.trim();
  if (!target) return "";
  // URL 取 host；路径取文件名；`C:\...\Code.exe` → `Code`。
  try {
    if (/^https?:\/\//i.test(target)) return new URL(target).hostname;
  } catch {
    /* 非法 URL 走文件名兜底 */
  }
  const base = target.split(/[\\/]/).filter(Boolean).pop() ?? target;
  return base.replace(/\.(exe|lnk|bat|cmd|ps1|url)$/i, "");
}

function passthroughLabel(config: KeyConfig): string {
  return configKeyLabel(config);
}

export interface DisplayInput {
  keyId: number;
  slot: number;
  device?: DeviceSlot;
  saved?: KeyConfig;
  draft?: KeyConfig;
  online: boolean;
  calibrated: boolean;
  /** 审计视图：强制显示设备现状。 */
  view: "device" | "draft";
}

/**
 * 键帽语义派生的唯一入口（2D/3D 共用）。
 *
 * 规则（`docs/ui-keypad-semantic-display.md` §3）：
 * 1. 本地有配置且不是"设备视图"→ 显示草稿/已保存的意图；
 * 2. 本地缺失或强制设备视图 → 显示设备实际类别；
 * 3. 设备 `mode=2` 但本地没有动作定义 → `refMissing`，绝不显示"未配置"。
 */
export function deriveKeyDisplay(input: DisplayInput, t: Translate): KeyDisplay {
  const { keyId, slot, device, saved, draft, online, calibrated } = input;
  const dirty = Boolean(draft && saved && JSON.stringify(draft) !== JSON.stringify(saved));
  const active = dirty ? draft : (saved ?? draft);
  const localConfigured = isConfigured(active);

  let category = input.view === "device" || !localConfigured
    ? categoryFromDevice(device)
    : categoryFromConfig(active);

  // 本机功能只读：设备说了算，不能被本地 route 覆盖。
  if (device?.present && device.mode === 3) category = "local";

  let refMissing = false;
  if (device?.present && device.mode === 2) {
    const hasLocalAction = Boolean(active)
      && active!.route === "host"
      && ((active!.action.target.trim().length > 0) || (active!.action.name ?? "").trim().length > 0);
    if (!hasLocalAction) {
      refMissing = true;
      category = "action";
    }
  }

  const stepCount = device?.present && device.mode === 1
    ? device.step_count
    : macroStepCount(active?.macro ?? []);

  let label: string;
  let sublabel: string;
  switch (category) {
    case "local":
      label = (active?.name ?? "").trim() || t("keys.display.category.local");
      sublabel = t("keys.display.sub.local");
      break;
    case "action":
      if (refMissing) {
        label = t("keys.display.refMissing");
        sublabel = t("keys.display.refMissingSub", { id: device?.action_id ?? 0 });
      } else {
        const action = active?.action;
        label = (active?.name ?? "").trim()
          || (action ? actionLabel(action) : "")
          || t("keys.display.category.action");
        sublabel = t("keys.display.sub.action");
      }
      break;
    case "macro": {
      const onlyStep = active?.macro.length === 1 ? active.macro[0] : undefined;
      const consumer = onlyStep?.kind === "keys" && onlyStep.report === "consumer";
      label = (active?.name ?? "").trim()
        || (onlyStep ? macroStepLabel(onlyStep, t) : "")
        || t("keys.display.macroSteps", { count: stepCount });
      sublabel = consumer
        ? t("keys.display.sub.consumer")
        : t("keys.display.sub.macro", { count: stepCount });
      break;
    }
    case "passthrough":
      label = (active?.name ?? "").trim()
        || (active ? passthroughLabel(active) : "")
        || t("keys.display.category.passthrough");
      sublabel = t("keys.display.sub.passthrough");
      break;
    case "unknown":
      label = t("keys.display.category.unknown", { mode: device?.mode ?? "?" });
      sublabel = device?.mode_name ?? "";
      break;
    case "none":
    default:
      label = (active?.name ?? "").trim() || t("keys.display.category.none");
      sublabel = "";
      break;
  }

  const validation = active ? validateKeyConfig(active) : { ok: true, target: "both" as const };
  const badges: KeyBadge[] = [];
  if (dirty) badges.push("dirty");
  if (device?.present && localConfigured && !deviceMatchesConfig(device, active, slot)) {
    badges.push("mismatch");
  }
  if (!validation.ok) badges.push("conflict");
  if (refMissing) badges.push("refMissing");
  if (device?.present && device.mode === 2) badges.push("needsHost");
  if (!online) badges.push("offline");
  if (!calibrated) badges.push("uncalibrated");

  const tooltipParts = [
    `${device?.name ?? `slot ${slot}`} · slot ${slot}`,
    `${t(`keys.display.category.${category}`)}${sublabel ? ` · ${sublabel}` : ""}`,
  ];
  if (device?.present) {
    tooltipParts.push(`${device.mode_name} · ${t("keys.display.triggerCount", { count: device.step_count })}`);
  }
  if (refMissing) tooltipParts.push(t("keys.display.refMissingHint", { id: device?.action_id ?? 0 }));
  if (dirty) tooltipParts.push(t("keys.display.dirtyHint"));

  return {
    keyId,
    slot,
    category,
    label,
    sublabel,
    stepCount,
    actionId: device?.action_id,
    badges,
    source: dirty ? "draft" : (input.view === "device" ? "device" : "draft"),
    tooltip: tooltipParts.join("\n"),
  };
}

export function nextTrigger(current: KeyTrigger): KeyTrigger {
  return current === "press" ? "pressRelease" : "press";
}
