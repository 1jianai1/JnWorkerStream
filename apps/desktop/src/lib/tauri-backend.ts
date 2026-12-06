import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type { ApplyResult, Backend, ConfigIssue } from "./backend";
import type {
  ActionKind,
  AppSettings,
  AppState,
  ConsoleEvent,
  ConsoleLine,
  ConsoleStatus,
  ConsoleStream,
  ConsoleTab,
  DeepPartial,
  DeviceKeysState,
  InjectMode,
  InjectOutcome,
  KeyConfig,
  KeyPressEvent,
  LinkState,
  LogDomain,
  LogEntry,
  LogLevel,
  ProfileDto,
  ProfileUpdatedDto,
  UsbPortInfo,
  VoicePhase,
} from "./types";
import { emptyKeyConfig } from "./keypad";
import { KEYPAD_LAYOUT } from "./layout";
import { keySlot } from "../features/keys/stage/types";
import { resolveSlotMap } from "./device-slots";
import {
  DEFAULT_SETTINGS,
  cloneSettings,
  mergeDeep,
  persistSettings,
} from "./settings";
import { buildInitialState } from "../mock/seed";

/** `app.snapshot` 的返回（`crates/kb-app` 的 `Snapshot`，字段名对齐 interfaces.md §2.4）。 */
interface SnapshotDto {
  revision: number;
  link: {
    state: string;
    kind?: string;
    address?: string;
    mtu?: number;
    max_payload?: number;
    last_error?: string;
    reconnect_attempt?: number;
    next_retry_ms?: number;
  };
  parser: {
    frames: number;
    bytes: number;
    crc_err: number;
    oversize: number;
    unknown_type: number;
    resync: number;
    overflow: number;
  };
  transport: {
    rx_bytes: number;
    tx_bytes: number;
    errors: number;
    reconnects: number;
    dropped: number;
    last_error?: string;
  };
  voice: {
    enabled: boolean;
    pending?: boolean;
    segments: number;
    interrupted: number;
    failures: number;
    last_text?: string;
  };
  keys?: DeviceKeysState;
}

interface KeyEventDto {
  revision: number;
  seq: number;
  slot: number;
  action_id: number;
  pressed: boolean;
  synthetic: boolean;
  duplicate: boolean;
  dev_ms: number;
  at_ms: number;
}

interface KeyActionDto {
  revision: number;
  slot: number;
  action_id: number;
  pressed: boolean;
  executed: boolean;
  note: string;
}

interface ConsoleTabDto {
  slot: number;
  action_id: number;
  title: string;
  shell: string;
  target: string;
  status: string;
  runs: number;
  dropped_lines: number;
  run_id?: number;
  pid?: number;
  started_at_ms?: number;
  elapsed_ms: number;
  exit_code?: number;
  last_seq: number;
  eligible: boolean;
}

interface ConsoleLineDto {
  seq: number;
  stream: string;
  text: string;
}

interface ConsoleReadDto {
  tab: ConsoleTabDto;
  lines: ConsoleLineDto[];
  last_seq: number;
}

interface ConsoleEventDto {
  kind: "opened" | "output" | "closed" | "reset";
  revision: number;
  slot?: number;
  run_id?: number;
  run_no?: number;
  action_id?: number;
  title?: string;
  shell?: string;
  target?: string;
  pid?: number;
  at_ms?: number;
  chunks?: Array<{
    slot: number;
    run_id: number;
    stream: string;
    lines: Array<{ seq: number; text: string }>;
  }>;
  status?: string;
  exit_code?: number;
  elapsed_ms?: number;
  dropped_lines?: number;
  reason?: string;
}

interface LinkStateEvent {
  revision: number;
  state: string;
  kind?: string;
  address?: string;
  mtu?: number;
  max_payload?: number;
  last_error?: string;
  reconnect_attempt?: number;
  next_retry_ms?: number;
}

interface FrameBatchEvent {
  revision: number;
  dropped: number;
  frames: Array<{ seq: number; type: number; flags: number; len: number; at_ms: number }>;
}

interface VoiceResultEvent {
  revision: number;
  seg_id: number;
  text: string;
  language: string;
  audio_ms: number;
  latency_ms: number;
  inject: { mode: string; ok: boolean; error?: string };
  note?: string;
}

interface AppErrorEvent {
  revision: number;
  message: string;
}

const LINK_STATES: Record<string, LinkState> = {
  idle: "disconnected",
  connecting: "connecting",
  connected: "connected",
  reconnecting: "reconnecting",
  disconnected: "disconnected",
  error: "error",
};

const MAX_LOGS = 2000;

function commandError(error: unknown): string {
  if (error && typeof error === "object" && "code" in error && "message" in error) {
    const detail = error as { code: string; message: string };
    return `${detail.code}: ${detail.message}`;
  }
  return String(error);
}

/**
 * 真实后端：把 `kb-app` 的 snapshot/事件映射成 UI 的 `AppState`。
 *
 * - 连接/语音动作走 Tauri 命令；`kb-app` 每 10 ms 轮询传输层并 emit 事件；
 * - `check` / `queue` / `keys` / `recording` 仍由前端占位（对应 Rust 侧尚未实现的部分）；
 * - 设置暂存 localStorage，并只在 Rust 有对应命令时下推（`link.reconnect_policy`）。
 */
export class TauriBackend implements Backend {
  private state: AppState;
  private readonly listeners = new Set<() => void>();
  private readonly keyEventListeners = new Set<(event: KeyPressEvent) => void>();
  private readonly consoleListeners = new Set<(event: ConsoleEvent) => void>();
  private unlisten: UnlistenFn[] = [];
  private refreshTimer?: number;
  private disposed = false;
  /** 一次「启用语音」请求正在等 ASR sidecar 起来（快照此时仍是 enabled=false）。 */
  private voiceTransition = false;

  constructor() {
    const initial = buildInitialState("default");
    // 真实后端不能先展示 Mock 种子：profile 异步加载前先给 20 个空白槽。
    this.state = {
      ...initial.state,
      link: { state: "disconnected" },
      keys: {
        ...initial.state.keys,
        configs: KEYPAD_LAYOUT.keys.map(() => emptyKeyConfig()),
        profile: { calibrated: false },
      },
    };
    void this.bootstrap();
  }

  private async bootstrap(): Promise<void> {
    // 事件名不能带点号：Tauri 2 只允许字母数字和 `- / : _`，带 `.` 的 listen/emit
    // 会直接报 IllegalEventName（ADR-021）。这里用连字符名，且用 allSettled
    // 保证一个事件订阅失败不影响其余事件。
    const settled = await Promise.allSettled([
      listen<LinkStateEvent>("link-state", (event) => this.onLinkState(event.payload)),
      listen<FrameBatchEvent>("frame-batch", (event) => this.onFrameBatch(event.payload)),
      listen<VoiceResultEvent>("voice-result", (event) => this.onVoiceResult(event.payload)),
      listen<AppErrorEvent>("app-error", (event) => this.onAppError(event.payload)),
      listen<DeviceKeysState>("keys-state", (event) => this.onKeysState(event.payload)),
      listen<ProfileUpdatedDto>("profile-updated", (event) => this.onProfileUpdated(event.payload)),
      listen<KeyEventDto>("key-event", (event) => this.onKeyEvent(event.payload)),
      listen<KeyActionDto>("key-action", (event) => this.onKeyAction(event.payload)),
      listen<ConsoleEventDto>("console-event", (event) => this.onConsoleEvent(event.payload)),
    ]);
    for (const result of settled) {
      if (result.status === "fulfilled") {
        this.unlisten.push(result.value);
      } else {
        this.addLog("error", "app", `事件订阅失败：${commandError(result.reason)}`);
      }
    }
    await this.loadProfile();
    await this.refresh();
    this.refreshTimer = window.setInterval(() => void this.refresh(), 1000);
  }

  /**
   * 读取 `profiles/default.json` 并用它初始化 `keys.configs`。
   *
   * 真实后端以前直接用 Mock 种子，导致重启后配置"变回演示数据"；
   * 现在本地 profile 是唯一基线，读取失败则退回空白配置（不显示演示宏）。
   */
  private async loadProfile(): Promise<void> {
    try {
      const profile = await invoke<ProfileDto>("profile_get");
      const slotMap = resolveSlotMap(profile.layout, KEYPAD_LAYOUT);
      this.commit({
        keys: {
          ...this.state.keys,
          configs: configsFromProfile(profile, slotMap),
          slot_by_key_id: slotMap,
          profile: {
            calibrated: profile.calibrated,
            updated_at_ms: profile.updatedAtMs,
          },
        },
      });
      this.addLog(
        "info",
        "key",
        `本地 profile 已加载：${Object.keys(profile.keys).length} 槽`,
      );
    } catch (error) {
      const detail = commandError(error);
      this.commit({
        keys: {
          ...this.state.keys,
          configs: KEYPAD_LAYOUT.keys.map(() => emptyKeyConfig()),
          slot_by_key_id: resolveSlotMap(undefined, KEYPAD_LAYOUT),
          profile: { calibrated: false, error: detail },
        },
      });
      this.addLog("error", "key", `本地 profile 读取失败：${detail}`);
    }
  }

  dispose(): void {
    this.disposed = true;
    if (this.refreshTimer !== undefined) window.clearInterval(this.refreshTimer);
    this.refreshTimer = undefined;
    for (const un of this.unlisten) un();
    this.unlisten = [];
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getState = (): AppState => this.state;

  getConfigIssue = (): ConfigIssue => ({ corrupt: false });

  // -- 状态更新 ---------------------------------------------------------

  private commit(patch: Partial<AppState>): void {
    this.state = { ...this.state, ...patch, revision: this.state.revision + 1 };
    for (const listener of this.listeners) listener();
  }

  private addLog(
    level: LogLevel,
    domain: LogDomain,
    text: string,
    data?: Record<string, unknown>,
  ): void {
    const entry: LogEntry = { at_ms: Date.now(), level, domain, text, data };
    const logs = [...this.state.logs, entry];
    const overflow = Math.max(0, logs.length - MAX_LOGS);
    this.commit({
      logs: overflow > 0 ? logs.slice(overflow) : logs,
      dropped_logs: this.state.dropped_logs + overflow,
      queue: { ...this.state.queue, log_depth: Math.min(MAX_LOGS, logs.length) },
    });
  }

  private applySnapshot(snapshot: SnapshotDto): void {
    const link = this.state.link;
    this.commit({
      link: {
        ...link,
        state: LINK_STATES[snapshot.link.state] ?? "disconnected",
        kind: (snapshot.link.kind as AppState["link"]["kind"]) ?? link.kind,
        address: snapshot.link.address ?? link.address,
        mtu: snapshot.link.mtu ?? link.mtu,
        max_payload: snapshot.link.max_payload ?? link.max_payload,
        reconnect_attempt: snapshot.link.reconnect_attempt,
        next_retry_ms: snapshot.link.next_retry_ms,
        last_error: snapshot.link.last_error,
      },
      parser: snapshot.parser,
      transport: {
        rx_bytes: snapshot.transport.rx_bytes,
        tx_bytes: snapshot.transport.tx_bytes,
        errors: snapshot.transport.errors,
        reconnects: snapshot.transport.reconnects,
        last_error: snapshot.transport.last_error,
      },
      check: {
        ...this.state.check,
        recv: snapshot.parser.frames,
      },
      voice: {
        ...this.state.voice,
        enabled: snapshot.voice.enabled,
        pending: (snapshot.voice.pending ?? false) || this.voiceTransition,
        segments: snapshot.voice.segments,
        interrupted: snapshot.voice.interrupted,
        failures: snapshot.voice.failures,
        text: snapshot.voice.last_text ?? this.state.voice.text,
        phase: snapshot.voice.enabled ? this.state.voice.phase : "idle",
      },
      asr: {
        ...this.state.asr,
        ready: snapshot.voice.enabled,
        model_path: this.state.asr.model_path || this.state.settings.voice.asr.model_path,
      },
      keys: snapshot.keys
        ? {
            ...this.state.keys,
            device_online: snapshot.keys.online && snapshot.keys.link_up,
            pending_push: snapshot.keys.pending,
            device: snapshot.keys,
          }
        : this.state.keys,
      dropped_logs: this.state.dropped_logs + snapshot.transport.dropped,
    });
  }

  private async refresh(): Promise<void> {
    if (this.disposed) return;
    try {
      this.applySnapshot(await invoke<SnapshotDto>("app_snapshot"));
    } catch (error) {
      this.addLog("warn", "app", `快照刷新失败：${commandError(error)}`);
    }
  }

  // -- 事件 -------------------------------------------------------------

  private onLinkState(payload: LinkStateEvent): void {
    const state = LINK_STATES[payload.state] ?? "disconnected";
    const previous = this.state.link.state;
    this.commit({
      link: {
        ...this.state.link,
        state,
        kind: (payload.kind as AppState["link"]["kind"]) ?? this.state.link.kind,
        address: payload.address ?? this.state.link.address,
        mtu: payload.mtu ?? this.state.link.mtu,
        max_payload: payload.max_payload ?? this.state.link.max_payload,
        reconnect_attempt: payload.reconnect_attempt,
        next_retry_ms: payload.next_retry_ms,
        last_error: payload.last_error,
      },
    });
    if (previous === state) return;
    if (state === "connected") {
      this.addLog("info", "link", `已连接 ${payload.address ?? ""} mtu=${payload.mtu ?? "?"}`);
    } else if (state === "reconnecting") {
      this.addLog(
        "warn",
        "link",
        `链路断开，第 ${payload.reconnect_attempt ?? 1} 次重试（${payload.next_retry_ms ?? 0} ms 后）`,
      );
    } else if (state === "disconnected") {
      this.addLog("info", "link", "链路已断开");
    } else if (state === "error") {
      this.addLog("error", "link", payload.last_error ?? "链路错误");
    }
  }

  private onFrameBatch(payload: FrameBatchEvent): void {
    if (payload.frames.length === 0) return;
    const bytes = payload.frames.reduce((sum, frame) => sum + frame.len + 11, 0);
    const parser = this.state.parser;
    const transport = this.state.transport;
    this.commit({
      parser: { ...parser, frames: parser.frames + payload.frames.length, bytes: parser.bytes + bytes },
      transport: { ...transport, rx_bytes: transport.rx_bytes + bytes },
      check: { ...this.state.check, recv: this.state.check.recv + payload.frames.length },
      queue: { ...this.state.queue, frame_depth: Math.min(payload.frames.length, 200) },
    });
  }

  private onVoiceResult(payload: VoiceResultEvent): void {
    const phase: VoicePhase = payload.note ? "failed" : "done";
    const outcome: InjectOutcome = payload.inject.ok
      ? payload.inject.mode === "clipboard"
        ? "clipboard"
        : payload.inject.mode === "sendinput"
          ? "sendinput"
          : "none"
      : "blocked";
    this.commit({
      voice: {
        ...this.state.voice,
        phase,
        seg_id: payload.seg_id,
        text: payload.text || undefined,
        language: payload.language || undefined,
        audio_ms: payload.audio_ms,
        latency_ms: payload.latency_ms,
        elapsed_ms: payload.audio_ms,
        segments: this.state.voice.segments + (payload.note ? 0 : 1),
        failures: this.state.voice.failures + (payload.note ? 1 : 0),
        queue_depth: 0,
        last_error: payload.note ?? payload.inject.error,
        inject: {
          mode: this.state.voice.inject_mode,
          outcome,
          error: payload.inject.error ?? payload.note,
        },
      },
    });
    if (payload.note) {
      this.addLog("warn", "voice", `段 ${payload.seg_id} 未产出文本：${payload.note}`);
    } else if (!payload.inject.ok) {
      this.addLog(
        "error",
        "voice",
        `识别完成 seg=${payload.seg_id} ${payload.latency_ms}ms「${payload.text}」，但注入失败：${payload.inject.error ?? "未知原因"}`,
      );
    } else {
      this.addLog(
        "info",
        "voice",
        `识别完成 seg=${payload.seg_id} ${payload.latency_ms}ms「${payload.text}」；注入=${payload.inject.mode}`,
      );
    }
  }

  private onAppError(payload: AppErrorEvent): void {
    this.addLog("error", "app", payload.message);
  }

  private slotName(slot: number): string {
    return this.state.keys.device?.slots?.[slot]?.name ?? `K${slot}`;
  }

  private onKeysState(payload: DeviceKeysState): void {
    const previous = this.state.keys.device;
    this.commit({
      keys: {
        ...this.state.keys,
        device_online: payload.online && payload.link_up,
        pending_push: payload.pending,
        device: payload,
      },
    });
    if (payload.last_error && payload.last_error !== previous?.last_error) {
      this.addLog("error", "key", `设备配置：${payload.last_error}`);
    }
    if (payload.online && previous?.cfg_seq !== payload.cfg_seq) {
      const present = payload.slots.filter((slot) => slot.present).length;
      this.addLog("info", "key", `设备配置已同步 cfg_seq=${payload.cfg_seq}（${present}/20 槽）`);
    }
    if (previous && previous.pending > 0 && payload.pending === 0 && !payload.last_error) {
      this.addLog("info", "key", "配置事务完成（SET → COMMIT → 回读一致）");
    }
  }

  /**
   * 连接成功后 Rust 已把设备配置合并进本地 profile；这里重新读一次并刷新界面。
   * 不直接改 `configs`，避免与 `profile_get` 的字段归一化逻辑出现两套。
   */
  private onProfileUpdated(payload: ProfileUpdatedDto): void {
    const updated = payload.updated_slots.length;
    const skipped = payload.skipped_slots.length;
    this.addLog(
      "info",
      "key",
      payload.changed
        ? `已从设备读取并更新本地 profile：${updated} 槽更新${skipped ? `，${skipped} 槽跳过` : ""}（cfg_seq=${payload.cfg_seq}）`
        : `设备配置与本地 profile 一致（cfg_seq=${payload.cfg_seq}）`,
    );
    for (const warning of payload.warnings) {
      this.addLog("warn", "key", `设备配置同步：${warning}`);
    }
    void this.loadProfile();
  }

  private onKeyEvent(payload: KeyEventDto): void {
    const action = payload.pressed ? "按下" : "松开";
    const flags = `${payload.synthetic ? " 合成" : ""}${payload.duplicate ? " 重发" : ""}`;
    for (const listener of this.keyEventListeners) {
      listener({
        slot: payload.slot,
        pressed: payload.pressed,
        actionId: payload.action_id,
        synthetic: payload.synthetic,
        duplicate: payload.duplicate,
      });
    }
    this.addLog(
      "info",
      "key",
      `按键 ${this.slotName(payload.slot)}(slot=${payload.slot}) → action_id=${payload.action_id} ${action}${flags} dev_ms=${payload.dev_ms}`,
    );
  }

  private onKeyAction(payload: KeyActionDto): void {
    this.addLog(
      payload.executed ? "info" : "warn",
      "key",
      `行为键 ${this.slotName(payload.slot)} → action_id=${payload.action_id} · ${payload.executed ? "已执行" : "未执行"} · ${payload.note}`,
    );
  }

  // -- 动作 -------------------------------------------------------------

  connect = async (): Promise<void> => {
    const kind = this.state.settings.link.kind;
    this.commit({ link: { ...this.state.link, state: "connecting", kind } });
    try {
      if (kind === "usb") {
        await invoke("link_connect", {
          kind: "usb",
          usb: { port: this.state.settings.link.usb.port || null },
        });
      } else {
        await invoke("link_connect", {
          kind: "ble",
          ble: {
            name: this.state.settings.link.ble.name,
            paired_only: this.state.settings.link.ble.paired_only,
            scan_timeout_ms: 6000,
          },
        });
      }
      await this.refresh();
    } catch (error) {
      const detail = commandError(error);
      if (detail.startsWith("E_CANCELLED")) {
        this.commit({ link: { ...this.state.link, state: "disconnected", last_error: undefined } });
        this.addLog("info", "link", "已终止连接");
        return;
      }
      this.commit({
        link: { ...this.state.link, state: "error", last_error: detail },
      });
      this.addLog("error", "link", `连接失败：${detail}`);
    }
  };

  listPorts = async (): Promise<UsbPortInfo[]> => {
    return invoke<UsbPortInfo[]>("usb_list_ports");
  };

  cancelConnect = async (): Promise<void> => {
    if (this.state.link.state !== "connecting") return;
    // 物理连接无法立刻中断：先让 UI 回到「已断开」，后台在本次请求结束（≤10 s）后自行清理。
    this.commit({ link: { ...this.state.link, state: "disconnected" } });
    try {
      await invoke("link_cancel_connect");
      this.addLog("warn", "link", "已请求终止连接（后台最多 10 s 内释放）");
    } catch (error) {
      this.addLog("warn", "link", `终止连接失败：${commandError(error)}`);
    }
  };

  disconnect = async (): Promise<void> => {
    try {
      await invoke("link_disconnect");
    } catch (error) {
      this.addLog("warn", "link", `断开失败：${commandError(error)}`);
    }
    await this.refresh();
  };

  retry = async (): Promise<void> => {
    try {
      await invoke("link_retry");
    } catch (error) {
      this.addLog("warn", "link", `重试失败：${commandError(error)}`);
    }
  };

  simulateLinkLoss = async (): Promise<void> => {
    this.addLog("warn", "link", "真实链路不支持模拟断连（仅 Mock 可用）；请直接断开设备");
  };

  stopReconnect = async (): Promise<void> => {
    try {
      await invoke("link_reconnect_policy", { auto: false });
      this.addLog("info", "link", "已停止自动重连");
    } catch (error) {
      this.addLog("warn", "link", `停止重连失败：${commandError(error)}`);
    }
  };

  updateSettings = async (patch: DeepPartial<AppSettings>): Promise<AppSettings> => {
    const settings = mergeDeep(cloneSettings(this.state.settings), patch);
    persistSettings(settings);
    this.commit({ settings });
    if (patch.link?.auto_reconnect !== undefined) {
      await invoke("link_reconnect_policy", { auto: settings.link.auto_reconnect }).catch(
        (error) => this.addLog("warn", "app", `下发重连策略失败：${commandError(error)}`),
      );
    }
    if (patch.voice?.enabled !== undefined) {
      await this.setVoiceEnabled(settings.voice.enabled);
    }
    return settings;
  };

  resetSettings = async (): Promise<AppSettings> => {
    const settings = cloneSettings(DEFAULT_SETTINGS);
    persistSettings(settings);
    this.commit({ settings });
    return settings;
  };

  clearLogs = async (): Promise<void> => {
    this.commit({ logs: [], dropped_logs: 0, queue: { ...this.state.queue, log_depth: 0 } });
  };

  setVoiceEnabled = async (enabled: boolean): Promise<void> => {
    // 关闭：立即生效，快照会确认。
    if (!enabled) {
      this.voiceTransition = false;
      this.commit({ voice: { ...this.state.voice, enabled: false, pending: false } });
      try {
        await invoke("voice_set_enabled", {
          enabled: false,
          modelPath: this.state.settings.voice.asr.model_path || null,
        });
        this.addLog("info", "voice", "语音链路已关闭");
      } catch (error) {
        this.addLog("error", "voice", `语音关闭失败：${commandError(error)}`);
      }
      await this.refresh();
      return;
    }

    // 打开：首次要起 ASR sidecar + 加载模型 + 预热，3–60 s。期间快照里的
    // `enabled` 仍是 false，所以必须单独跟踪「启动中」，否则 1 s 一次的快照
    // 会把按钮瞬间打回未启用，用户以为没点上（F12：连点 4–5 次才成功）。
    if (this.state.voice.enabled || this.state.voice.pending || this.voiceTransition) return;
    this.voiceTransition = true;
    this.commit({ voice: { ...this.state.voice, pending: true, last_error: undefined } });
    try {
      await invoke("voice_set_enabled", {
        enabled: true,
        modelPath: this.state.settings.voice.asr.model_path || null,
      });
      this.addLog("info", "voice", "语音链路已启用");
    } catch (error) {
      const detail = commandError(error);
      if (detail.startsWith("E_BUSY")) {
        // 另一次启动还在进行中（并发点击/第二个窗口）：交给快照收敛。
        this.addLog("info", "voice", "语音正在启动中，忽略重复请求");
      } else {
        this.commit({ voice: { ...this.state.voice, enabled: false, pending: false, last_error: detail } });
        this.addLog("error", "voice", `语音启用失败：${detail}`);
      }
    } finally {
      this.voiceTransition = false;
    }
    await this.refresh();
  };

  setInjectMode = async (mode: InjectMode): Promise<void> => {
    this.commit({ voice: { ...this.state.voice, inject_mode: mode } });
    this.addLog(
      "warn",
      "voice",
      `注入模式 ${mode} 仅保存在本机；Rust 侧当前固定 auto（SendInput 优先，失败回退剪贴板）`,
    );
  };

  simulatePtt = async (): Promise<void> => {
    this.addLog("info", "voice", "真实链路请直接按设备 PTT（Mock 的模拟按键不可用）");
  };

  cancelVoice = async (): Promise<void> => {
    this.addLog("warn", "voice", "取消识别尚未接入 Rust（串行队列，等当前段结束）");
  };

  retryVoice = async (): Promise<void> => {
    this.addLog("warn", "voice", "重试识别尚未接入 Rust");
  };

  subscribeKeyEvent = (listener: (event: KeyPressEvent) => void): (() => void) => {
    this.keyEventListeners.add(listener);
    return () => this.keyEventListeners.delete(listener);
  };

  confirmLayout = async (): Promise<void> => {
    const current = this.state.keys.slot_by_key_id ?? resolveSlotMap(undefined, KEYPAD_LAYOUT);
    const layout: Record<string, number> = {};
    for (const entry of KEYPAD_LAYOUT.keys) {
      layout[String(entry.key_id)] = current[String(entry.key_id)] ?? keySlot(entry);
    }
    const profile = await invoke<ProfileDto>("profile_put_layout", { layout });
    this.commit({
      keys: {
        ...this.state.keys,
        slot_by_key_id: resolveSlotMap(profile.layout, KEYPAD_LAYOUT),
        profile: {
          calibrated: profile.calibrated,
          updated_at_ms: profile.updatedAtMs,
        },
      },
    });
    this.addLog("info", "key", "已确认键位映射（KEYMAP 名字 → slot）");
  };

  applyKey = async (slot: number, keyId: number, config: KeyConfig): Promise<ApplyResult> => {
    const target: ApplyResult["target"] = config.route === "host" ? "host" : "both";
    const device = this.state.keys.device;
    const canPush = this.state.keys.device_online && (device?.mtu_ok ?? false);
    if (!canPush) {
      const detail = this.state.keys.device_online
        ? "E_MTU_TOO_SMALL: 当前 MTU 不足，无法写设备配置"
        : "E_OFFLINE: 设备未连接，连接后才能配置";
      this.addLog("warn", "key", `K${keyId}（slot ${slot}）未保存：${detail}`);
      return {
        target,
        applied: false,
        pending: this.state.keys.pending_push,
        error: detail,
      };
    }

    // 只有设备在线且 MTU 足够才写本地；写盘成功后才下发。
    let profile: ProfileDto;
    try {
      profile = await invoke<ProfileDto>("profile_put_key", { slot, key: config });
    } catch (error) {
      const detail = commandError(error);
      this.addLog("error", "key", `本地 profile 保存失败（K${keyId} / slot ${slot}）：${detail}`);
      return { target, applied: false, pending: this.state.keys.pending_push, error: detail };
    }

    const configs = [...this.state.keys.configs];
    configs[keyId] = cloneKey(config);
    this.commit({
      keys: {
        ...this.state.keys,
        configs,
        profile: {
          calibrated: profile.calibrated,
          updated_at_ms: profile.updatedAtMs,
          error: undefined,
        },
      },
    });
    this.addLog("info", "key", `已保存到本地 profile：K${keyId}（slot ${slot}）`);

    try {
      await invoke("keys_apply", { slot, config: toDeviceInput(slot, config) });
      const pending = this.state.keys.pending_push + 1;
      this.commit({ keys: { ...this.state.keys, pending_push: pending } });
      this.addLog(
        "info",
        "key",
        `已下发 K${keyId}（slot=${slot}）→ 等待 SET / COMMIT / 回读结果`,
      );
      return { target, applied: false, queued: true, pending };
    } catch (error) {
      const detail = commandError(error);
      this.addLog("error", "key", `下发 K${keyId}（slot=${slot}）失败：${detail}`);
      return { target, applied: false, pending: this.state.keys.pending_push, error: detail };
    }
  };

  /** 从设备重新拉取 `INFO / KEYMAP / 20×GET`（结果走 `keys-state`）。 */
  pullKeys = async (): Promise<void> => {
    try {
      await invoke("keys_pull");
      this.addLog("info", "key", "已请求从设备重新拉取配置");
    } catch (error) {
      this.addLog("warn", "key", `拉取设备配置失败：${commandError(error)}`);
    }
  };

  // ---- 脚本控制台（P2g，ADR-024） -------------------------------

  consoleTabs = async (): Promise<ConsoleTab[]> => {
    const tabs = await invoke<ConsoleTabDto[]>("console_list");
    return tabs.map(toConsoleTab);
  };

  consoleRead = async (
    slot: number,
    fromSeq = 0,
  ): Promise<{ tab: ConsoleTab; lines: ConsoleLine[]; lastSeq: number }> => {
    const dto = await invoke<ConsoleReadDto>("console_read", { slot, fromSeq });
    return {
      tab: toConsoleTab(dto.tab),
      lines: dto.lines.map(toConsoleLine),
      lastSeq: dto.last_seq,
    };
  };

  consoleRun = async (slot: number): Promise<{ runId: number }> =>
    invoke<{ runId: number }>("console_run", { slot });

  consoleInput = async (slot: number, text: string): Promise<void> => {
    await invoke("console_input", { slot, text });
  };

  consoleKill = async (slot: number): Promise<void> => {
    await invoke("console_kill", { slot });
  };

  consoleClear = async (slot: number): Promise<void> => {
    await invoke("console_clear", { slot });
  };

  consoleClose = async (slot: number): Promise<void> => {
    await invoke("console_close", { slot });
  };

  consoleAttach = async (): Promise<void> => {
    await invoke("console_attach");
  };

  consoleDetach = async (): Promise<void> => {
    await invoke("console_detach");
  };

  subscribeConsole = (listener: (event: ConsoleEvent) => void): (() => void) => {
    this.consoleListeners.add(listener);
    return () => this.consoleListeners.delete(listener);
  };

  pickPath = async (mode: "file" | "folder", kind?: ActionKind): Promise<string | null> =>
    invoke<string | null>("pick_path", { mode, kind: kind ?? null });

  pathInfo = async (
    path: string,
  ): Promise<{ path: string; isDir: boolean; ext: string }> => {
    const dto = await invoke<{ path: string; is_dir: boolean; ext: string }>("path_info", { path });
    return { path: dto.path, isDir: dto.is_dir, ext: dto.ext };
  };

  appIntegrity = async (): Promise<{ level: number | null; label: string; elevated: boolean }> =>
    invoke<{ level: number | null; label: string; elevated: boolean }>("app_integrity");

  clipboardFilePath = async (): Promise<string | null> =>
    invoke<string | null>("clipboard_file_path");

  private onConsoleEvent(payload: ConsoleEventDto): void {
    const event = toConsoleEvent(payload);
    if (!event) return;
    for (const listener of this.consoleListeners) listener(event);
  }
}

/** 深拷贝一份按键配置（避免草稿与已保存共享引用）。 */
function cloneKey(config: KeyConfig): KeyConfig {
  return JSON.parse(JSON.stringify(config)) as KeyConfig;
}

function toConsoleStatus(value: string | undefined): ConsoleStatus {
  switch (value) {
    case "running":
    case "ok":
    case "failed":
    case "timeout":
    case "killed":
      return value;
    default:
      return "idle";
  }
}

function toConsoleStream(value: string): ConsoleStream {
  return value === "stderr" || value === "system" ? value : "stdout";
}

function toConsoleLine(dto: ConsoleLineDto): ConsoleLine {
  return { seq: dto.seq, stream: toConsoleStream(dto.stream), text: dto.text };
}

function toConsoleTab(dto: ConsoleTabDto): ConsoleTab {
  return {
    slot: dto.slot,
    actionId: dto.action_id,
    title: dto.title,
    shell: dto.shell,
    target: dto.target,
    status: toConsoleStatus(dto.status),
    runs: dto.runs,
    droppedLines: dto.dropped_lines,
    runId: dto.run_id,
    pid: dto.pid,
    startedAtMs: dto.started_at_ms,
    elapsedMs: dto.elapsed_ms,
    exitCode: dto.exit_code,
    lastSeq: dto.last_seq,
    eligible: dto.eligible,
  };
}

function toConsoleEvent(dto: ConsoleEventDto): ConsoleEvent | null {
  switch (dto.kind) {
    case "opened":
      return {
        kind: "opened",
        slot: dto.slot ?? 0,
        runId: dto.run_id ?? 0,
        runNo: dto.run_no ?? 1,
        actionId: dto.action_id ?? 0,
        title: dto.title ?? "",
        shell: dto.shell ?? "",
        target: dto.target ?? "",
        pid: dto.pid ?? 0,
        atMs: dto.at_ms ?? Date.now(),
      };
    case "output":
      return {
        kind: "output",
        chunks: (dto.chunks ?? []).map((chunk) => ({
          slot: chunk.slot,
          runId: chunk.run_id,
          stream: toConsoleStream(chunk.stream),
          lines: chunk.lines,
        })),
      };
    case "closed":
      return {
        kind: "closed",
        slot: dto.slot ?? 0,
        runId: dto.run_id ?? 0,
        status: toConsoleStatus(dto.status),
        exitCode: dto.exit_code,
        elapsedMs: dto.elapsed_ms ?? 0,
        droppedLines: dto.dropped_lines ?? 0,
      };
    case "reset":
      return { kind: "reset", slot: dto.slot ?? 0, reason: "overflow" };
    default:
      return null;
  }
}

/**
 * 把本地 profile 映射成按 `key_id` 索引的 `keys.configs`。
 *
 * profile 以固件 slot 为键；舞台以 `key_id` 索引，二者通过 `layout.json` 的 `slot` 关联。
 * 没有配置的槽返回空白（`route: "none"`），而不是演示数据。
 */
function configsFromProfile(profile: ProfileDto, slotMap: Record<string, number>): KeyConfig[] {
  return KEYPAD_LAYOUT.keys.map((entry) => {
    const slot = slotMap[String(entry.key_id)] ?? keySlot(entry);
    return normalizeKey(profile.keys[String(slot)]);
  });
}

function normalizeKey(raw: KeyConfig | undefined): KeyConfig {
  if (!raw) return emptyKeyConfig();
  const base = emptyKeyConfig(raw.route ?? "none");
  return {
    ...base,
    ...raw,
    route: raw.route ?? "none",
    name: raw.name,
    usage: raw.usage ?? "",
    modifier: raw.modifier ?? "none",
    captureLabel: raw.captureLabel,
    trigger: raw.trigger === "pressRelease" ? "pressRelease" : "press",
    macro: (raw.macro ?? []).map((step) => ({
      ...step,
      keys: step.keys ?? "",
      delayMs: step.delayMs ?? 0,
      report: step.report === "consumer" ? "consumer" : "keyboard",
    })),
    action: { ...base.action, ...(raw.action ?? {}) },
  };
}

/** 十六进制/十进制字符串 → 数字（空串、`none` 返回 undefined）。 */
function parseNumber(value: string | undefined): number | undefined {
  if (!value) return undefined;
  const text = value.trim();
  if (!text || text.toLowerCase() === "none") return undefined;
  const parsed = /^0x/i.test(text) ? Number.parseInt(text.slice(2), 16) : Number(text);
  return Number.isFinite(parsed) ? parsed : undefined;
}

/**
 * UI `KeyConfig` → 下发 DTO（`kb-app` 的 `KeyConfigInput`）。
 *
 * 固件固定每步保持 20 ms；`delay` 步并入下一步的 `delay_ms`。
 * `action_id` 优先用 profile 里从设备读到的值，旧 profile 缺省时沿用 `slot`。
 */
function toDeviceInput(slot: number, config: KeyConfig): Record<string, unknown> {
  const route = config.route === "devicePassthrough"
    ? "passthrough"
    : config.route === "deviceMacro"
      ? "macro"
      : config.route;

  const steps: Array<Record<string, unknown>> = [];
  let pendingDelay = 0;
  for (const step of config.macro) {
    if (step.kind === "delay") {
      // 固件没有"纯等待步"：把等待累加到下一个 keys 步的 delay_ms。
      pendingDelay += step.delayMs || 0;
      continue;
    }
    if (step.report === "consumer") {
      steps.push({
        delay_ms: (step.delayMs ?? 0) + pendingDelay,
        report: "consumer",
        usage: step.consumerUsage ?? 0,
      });
    } else {
      const usage = step.usage ?? parseNumber(step.keys);
      steps.push({
        delay_ms: (step.delayMs ?? 0) + pendingDelay,
        report: "keyboard",
        mods: step.modifier ?? 0,
        keys: usage ? [usage] : [],
      });
    }
    pendingDelay = 0;
  }

  return {
    route,
    usage: parseNumber(config.usage),
    modifier: parseNumber(config.modifier) ?? 0,
    steps,
    action_id: config.actionId ?? slot,
    trigger_release: config.trigger === "pressRelease",
  };
}
