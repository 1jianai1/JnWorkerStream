import type { Locale } from "./i18n-core";

export type { Locale };

export type LinkState = "disconnected" | "connecting" | "connected" | "reconnecting" | "error";
export type TransportKind = "usb" | "ble";

/** `usb.list_ports` 返回的 COM 口（`docs/interfaces.md` §2.2）。 */
export interface UsbPortInfo {
  device: string;
  description: string;
  vid?: number;
  pid?: number;
  serial_number?: string;
}

/** 本机键盘的 USB VID/PID（与固件一致，用于把自动匹配项标出来）。 */
export const JNKB_USB_VID = 0x38f4;
export const JNKB_USB_PID = 0x0001;

export type LogLevel = "trace" | "debug" | "info" | "warn" | "error";
export type LogDomain = "link" | "frame" | "data" | "voice" | "stat" | "echo" | "rec" | "app" | "key";

export type VoicePhase =
  | "idle"
  | "recording"
  | "finalizing"
  | "queued"
  | "transcribing"
  | "injecting"
  | "done"
  | "failed";

export type InjectMode = "auto" | "sendinput" | "clipboard" | "recognize_only";
export type InjectOutcome = "sendinput" | "clipboard" | "blocked" | "none";

export interface LogEntry {
  at_ms: number;
  level: LogLevel;
  domain: LogDomain;
  /** i18n key used by the P1 mock source. Real backend entries use `text`. */
  textKey?: string;
  params?: Record<string, string | number>;
  text?: string;
  data?: Record<string, unknown>;
}

export interface ParserStats {
  frames: number;
  bytes: number;
  crc_err: number;
  oversize: number;
  unknown_type: number;
  resync: number;
  overflow: number;
}

export interface CheckStats {
  recv: number;
  lost: number;
  dup: number;
  order: number;
  pattern_err: number;
  length_err: number;
  length_changes: number;
  malformed: number;
  jitter_ms: number;
  mean_interval_ms: number;
  rate_fps: number;
  throughput_bps: number;
}

export interface TransportStats {
  rx_bytes: number;
  tx_bytes: number;
  errors: number;
  reconnects: number;
  last_error?: string;
}

export interface LinkInfo {
  state: LinkState;
  kind?: TransportKind;
  address?: string;
  mtu?: number;
  max_payload?: number;
  opened_at_ms?: number;
  reconnect_attempt?: number;
  next_retry_ms?: number;
  last_error?: string;
  last_error_detail?: string;
}

export interface VoiceState {
  enabled: boolean;
  /** 正在启动 ASR（首次加载模型 3–60 s）；此期间 `enabled` 仍为 false。 */
  pending?: boolean;
  inject_mode: InjectMode;
  phase: VoicePhase;
  seg_id?: number;
  started_at_ms?: number;
  elapsed_ms?: number;
  text?: string;
  language?: string;
  audio_ms?: number;
  latency_ms?: number;
  inject?: { mode: InjectMode; outcome: InjectOutcome; error?: string };
  queue_depth: number;
  segments: number;
  interrupted: number;
  failures: number;
  wav_path?: string;
  last_error?: string;
}

export interface RecordingState {
  state: "idle" | "recording" | "stopped" | "failed";
  path?: string;
  rows: number;
  bytes: number;
  last_error?: string;
}

export interface AsrStatus {
  ready: boolean;
  model_path?: string;
  device?: string;
  compute_type?: string;
  language?: string;
  last_error?: string;
}

export interface SidecarStatus {
  name: "ble" | "asr";
  state: "starting" | "ready" | "restarting" | "failed";
  version?: string;
  restarts: number;
  last_error?: string;
}

export type KeyRoute = "none" | "devicePassthrough" | "deviceMacro" | "host";
/** 固件只有按下 / 松开两个 bit；`pressRelease` 对应 `0x03`。 */
export type KeyTrigger = "press" | "pressRelease";

export type MacroReport = "keyboard" | "consumer";

export interface MacroStep {
  id: string;
  kind: "keys" | "delay";
  /** 显示用标签（如 `Ctrl+C`），不参与编码。 */
  keys: string;
  usage?: number;
  modifier?: number;
  /** 固件每步按键保持固定 20 ms，UI 不再可配。 */
  delayMs: number;
  report?: MacroReport;
  /** consumer 报告页的 usage（音量/静音等）。 */
  consumerUsage?: number;
}

export type ActionKind = "launch" | "openPath" | "openUrl" | "script";

export interface HostAction {
  kind: ActionKind;
  target: string;
  args: string;
  shell: "powershell" | "pwsh" | "cmd";
  timeoutMs: number;
  /** 键帽优先显示的名称；空则从 target 推断。 */
  name?: string;
}

export interface KeyConfig {
  route: KeyRoute;
  /** 用户自定义键帽名（仅本机，绝不下发设备）。 */
  name?: string;
  usage: string;
  modifier: string;
  /** Captured display label (e.g. "Ctrl+C"). */
  captureLabel?: string;
  macro: MacroStep[];
  action: HostAction;
  /** 设备上的 action_id；缺省表示沿用历史约定 `action_id = slot`。 */
  actionId?: number;
  trigger: KeyTrigger;
}

export interface KeysState {
  device_online: boolean;
  pending_push: number;
  last_applied_at_ms?: number;
  last_target?: "device" | "host" | "both";
  /** `key_id -> slot` 的运行时映射（profile.layout 通过名字校验后生效）。 */
  slot_by_key_id?: Record<string, number>;
  configs: KeyConfig[];
  /** 本地 profile 元信息（标定状态 / 加载错误）。 */
  profile?: {
    calibrated: boolean;
    updated_at_ms?: number;
    error?: string;
  };
  /** 设备配置镜像（`keys-state` 事件；Mock 模式下为 undefined）。 */
  device?: DeviceKeysState;
}

/** 一个槽位在设备上的现状（`keyboard_sf32lb52` 的 20 槽）。 */
export interface DeviceSlot {
  slot: number;
  name: string;
  present: boolean;
  /** 0 none / 1 hid / 2 host / 3 local */
  mode: number;
  mode_name: string;
  trigger: number;
  step_count: number;
  action_id: number;
}

/** `keys-state` / `app.snapshot().keys` 的载荷。 */
export interface DeviceKeysState {
  revision: number;
  online: boolean;
  link_up: boolean;
  mtu: number;
  mtu_ok: boolean;
  cfg_seq: number;
  names_known: boolean;
  pending: number;
  host_keys_count: number;
  last_error?: string;
  slots: DeviceSlot[];
}

export interface AppSettings {
  schema_version: number;
  link: {
    kind: TransportKind;
    auto_reconnect: boolean;
    usb: { port: string; vid?: number; pid?: number; serial_number?: string; description?: string };
    ble: { name: string; paired_only: boolean };
  };
  audio: {
    receive: boolean;
    save_dir: string;
    playback: boolean;
    buf_ms: number;
  };
  voice: {
    enabled: boolean;
    inject_mode: InjectMode;
    asr: { model_path: string; device: "cpu" | "cuda"; compute_type: string; language: string };
  };
  logging: { level_min: LogLevel; max_entries: number };
  window: { width: number; height: number };
  ui: {
    theme: "light";
    locale: Locale;
    keypad: {
      renderer: "auto" | "3d" | "2d";
      /** 语义键帽显示模式（简洁 / 详细）。 */
      display: "compact" | "detailed";
    };
  };
}

export interface AppState {
  revision: number;
  app: { version: string; os: string; started_at_ms: number };
  link: LinkInfo;
  parser: ParserStats;
  check: CheckStats;
  transport: TransportStats;
  queue: { frame_depth: number; frame_capacity: number; log_depth: number; log_capacity: number };
  voice: VoiceState;
  asr: AsrStatus;
  recording: RecordingState;
  sidecars: SidecarStatus[];
  keys: KeysState;
  settings: AppSettings;
  logs: LogEntry[];
  dropped_logs: number;
}

/** `profiles/default.json`（Rust `kb-profile::Profile`）。 */
export interface ProfileDto {
  schemaVersion: number;
  name: string;
  updatedAtMs: number;
  calibrated: boolean;
  /** `key_id -> slot`；空表示用 `layout.json` 的临时映射。 */
  layout: Record<string, number>;
  /** `slot -> config`。 */
  keys: Record<string, KeyConfig>;
  /** 上次从设备同步（或成功下发）时的 `INFO.cfg_seq`。 */
  lastSyncedCfgSeq?: number;
}

/** `profile-updated` 事件：连接后自动把设备配置合并进本地 profile。 */
export interface ProfileUpdatedDto {
  revision: number;
  cfg_seq: number;
  changed: boolean;
  updated_slots: number[];
  skipped_slots: number[];
  warnings: string[];
}

/** `key-event` 的前端视图（只保留舞台实时高亮需要的字段）。 */
export interface KeyPressEvent {
  slot: number;
  pressed: boolean;
  actionId: number;
  synthetic?: boolean;
  duplicate?: boolean;
}

export type DeepPartial<T> = {
  [K in keyof T]?: T[K] extends object ? DeepPartial<T[K]> : T[K];
};

/** ---------------- 脚本控制台（P2g，ADR-024） ---------------- */

export type ConsoleStatus = "idle" | "running" | "ok" | "failed" | "timeout" | "killed";
export type ConsoleStream = "stdout" | "stderr" | "system";

export interface ConsoleLine {
  seq: number;
  stream: ConsoleStream;
  text: string;
}

export interface ConsoleTab {
  slot: number;
  actionId: number;
  title: string;
  shell: string;
  target: string;
  status: ConsoleStatus;
  runs: number;
  droppedLines: number;
  runId?: number;
  pid?: number;
  startedAtMs?: number;
  elapsedMs: number;
  exitCode?: number;
  lastSeq: number;
  /** 该槽当前是否仍是脚本动作（键位页改动后变 false，tab 仍保留）。 */
  eligible: boolean;
}

export type ConsoleEvent =
  | {
      kind: "opened";
      slot: number;
      runId: number;
      runNo: number;
      actionId: number;
      title: string;
      shell: string;
      target: string;
      pid: number;
      atMs: number;
    }
  | {
      kind: "output";
      chunks: Array<{
        slot: number;
        runId: number;
        stream: ConsoleStream;
        lines: Array<{ seq: number; text: string }>;
      }>;
    }
  | {
      kind: "closed";
      slot: number;
      runId: number;
      status: ConsoleStatus;
      exitCode?: number;
      elapsedMs: number;
      droppedLines: number;
    }
  | { kind: "reset"; slot: number; reason: "overflow" };
