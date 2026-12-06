import type { ApplyResult, Backend, ConfigIssue } from "../lib/backend";
import type {
  ActionKind,
  AppSettings,
  AppState,
  ConsoleEvent,
  ConsoleLine,
  ConsoleStream,
  ConsoleTab,
  DeepPartial,
  InjectMode,
  KeyConfig,
  KeyPressEvent,
  LogDomain,
  LogEntry,
  LogLevel,
  TransportKind,
  UsbPortInfo,
} from "../lib/types";
import {
  DEFAULT_SETTINGS,
  buildInitialState,
  cloneSettings,
  mergeDeep,
  persistKeys,
  persistSettings,
  type Scenario,
} from "./seed";

function kindAddress(kind: TransportKind, usbPort?: string): string {
  if (kind === "ble") return "SF32";
  return usbPort && usbPort.length > 0 ? usbPort : "USB CDC · 自动匹配";
}

function kindMtu(kind: TransportKind): { mtu: number; max_payload: number } {
  if (kind === "ble") return { mtu: 247, max_payload: 233 };
  return { mtu: 247, max_payload: 236 };
}

const MOCK_RATE_HZ = 20;
const MOCK_PAYLOAD_BYTES = 64;

export class MockBackend implements Backend {
  private state: AppState;
  private issue: ConfigIssue;
  private readonly listeners = new Set<() => void>();
  private statsTimer?: number;
  private logTimer?: number;
  private reconnectTimer?: number;
  private connectTimer?: number;
  private voiceElapsedTimer?: number;
  private voiceTimers: number[] = [];
  /** 语音启动代次：启动期间被停用时，让迟到的「已启用」作废。 */
  private voiceStartSeq = 0;
  private tick = 0;
  private failNext: boolean;

  constructor(scenario: Scenario = "default") {
    const initial = buildInitialState(scenario);
    this.state = initial.state;
    this.issue = initial.issue;
    this.failNext = scenario === "voice-failed";
    if (this.state.link.state === "connected") this.startTimers();
    if (scenario === "reconnecting") {
      this.reconnectTimer = window.setTimeout(() => this.establish(false), 4000);
    }
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getState = (): AppState => this.state;

  getConfigIssue = (): ConfigIssue => this.issue;

  private commit(patch: Partial<AppState>): void {
    this.state = { ...this.state, ...patch, revision: this.state.revision + 1 };
    for (const listener of this.listeners) listener();
  }

  private addLog(level: LogLevel, domain: LogDomain, textKey: string, params?: Record<string, string | number>): void {
    const entry: LogEntry = { at_ms: Date.now(), level, domain, textKey, params };
    const max = this.state.settings.logging.max_entries;
    const merged = [...this.state.logs, entry];
    const overflow = Math.max(0, merged.length - max);
    const logs = overflow > 0 ? merged.slice(overflow) : merged;
    this.commit({
      logs,
      dropped_logs: this.state.dropped_logs + overflow,
      queue: { ...this.state.queue, log_depth: logs.length },
    });
  }

  private startTimers(): void {
    this.stopTimers();
    this.statsTimer = window.setInterval(() => this.statsTick(), 1000);
    this.logTimer = window.setInterval(() => this.logTick(), 1600);
  }

  private stopTimers(): void {
    if (this.statsTimer !== undefined) window.clearInterval(this.statsTimer);
    if (this.logTimer !== undefined) window.clearInterval(this.logTimer);
    this.statsTimer = undefined;
    this.logTimer = undefined;
  }

  private statsTick(): void {
    if (this.state.link.state !== "connected") return;
    this.tick += 1;
    const rate = MOCK_RATE_HZ;
    const size = MOCK_PAYLOAD_BYTES;
    const frameDelta = Math.max(1, Math.round(rate + (this.tick % 3) - 1));
    const byteDelta = frameDelta * (size + 11);
    const parser = this.state.parser;
    const check = this.state.check;
    const transport = this.state.transport;
    const frameDepth = 8 + ((this.tick * 3) % 11);
    this.commit({
      parser: { ...parser, frames: parser.frames + frameDelta, bytes: parser.bytes + byteDelta },
      check: {
        ...check,
        recv: check.recv + frameDelta,
        jitter_ms: Number((0.72 + ((this.tick * 7) % 5) * 0.06).toFixed(2)),
        mean_interval_ms: 50,
        rate_fps: frameDelta,
        throughput_bps: byteDelta,
      },
      transport: { ...transport, rx_bytes: transport.rx_bytes + byteDelta, tx_bytes: transport.tx_bytes + 32 },
      queue: { ...this.state.queue, frame_depth: frameDepth, log_depth: this.state.logs.length },
    });
  }

  private logTick(): void {
    if (this.state.link.state !== "connected") return;
    this.tick += 1;
    const seq = 1000 + this.tick * MOCK_RATE_HZ;
    const kbps = ((MOCK_RATE_HZ * (MOCK_PAYLOAD_BYTES + 11)) / 1024).toFixed(1);
    const variants: Array<() => void> = [
      () => this.addLog("info", "frame", "mock.log.frame", { seq, type: "60", len: 64 }),
      () => this.addLog("debug", "data", "mock.log.debugParser", { size: 128 }),
      () => this.addLog("info", "stat", "mock.log.stats", { fps: 20, kbps, lost: 0 }),
      () => this.addLog("info", "echo", "mock.log.echo", { seq }),
      () => this.addLog("warn", "frame", "mock.log.warnQueue", { percent: 82 }),
    ];
    const variant = variants[this.tick % variants.length];
    variant?.();
  }

  private establish(countReconnect: boolean): void {
    const kind = this.state.settings.link.kind;
    const { mtu, max_payload } = kindMtu(kind);
    const address = kindAddress(kind, this.state.settings.link.usb.port);
    const reconnects = this.state.transport.reconnects + (countReconnect ? 1 : 0);
    this.commit({
      link: {
        state: "connected",
        kind,
        address,
        mtu,
        max_payload,
        opened_at_ms: Date.now(),
      },
      transport: { ...this.state.transport, reconnects, last_error: undefined },
    });
    this.startTimers();
    this.addLog("info", "link", "mock.log.linkUp", { kind, address, mtu });
    this.addLog("info", "frame", "mock.log.frame", { seq: 0, type: "60", len: 64 });
    this.addLog("info", "stat", "mock.log.stats", { fps: 20, kbps: 1.5, lost: 0 });
    this.addLog("info", "echo", "mock.log.echo", { seq: 0 });
  }

  listPorts = async (): Promise<UsbPortInfo[]> => [
    { device: "COM3", description: "USB 串行设备 (COM3)", vid: 0x38f4, pid: 0x0001 },
    { device: "COM4", description: "USB 串行设备 (COM4)", vid: 0x38f4, pid: 0x0001 },
    { device: "COM5", description: "蓝牙串行端口 (COM5)" },
  ];

  connect = async (): Promise<void> => {
    if (this.state.link.state === "connected" || this.state.link.state === "connecting") return;
    const kind = this.state.settings.link.kind;
    const address = kindAddress(kind, this.state.settings.link.usb.port);
    this.commit({ link: { state: "connecting", kind, address } });
    this.addLog("info", "link", "mock.log.linkConnecting", { kind, address });
    this.connectTimer = window.setTimeout(() => this.establish(false), 800);
  };

  cancelConnect = async (): Promise<void> => {
    if (this.state.link.state !== "connecting") return;
    if (this.connectTimer !== undefined) window.clearTimeout(this.connectTimer);
    this.connectTimer = undefined;
    this.commit({ link: { state: "disconnected", kind: this.state.settings.link.kind } });
    this.addLog("warn", "link", "mock.log.linkDown", { reason: "连接已取消" });
  };

  disconnect = async (): Promise<void> => {
    this.stopTimers();
    this.clearVoiceTimers();
    this.commit({
      link: { state: "disconnected", kind: this.state.settings.link.kind },
      voice: { ...this.state.voice, phase: "idle", queue_depth: 0 },
    });
    this.addLog("info", "link", "mock.log.linkDown", { reason: "用户断开" });
  };

  retry = async (): Promise<void> => {
    this.commit({ link: { state: "connecting", kind: this.state.settings.link.kind } });
    window.setTimeout(() => this.establish(false), 700);
  };

  simulateLinkLoss = async (): Promise<void> => {
    if (this.state.link.state !== "connected") return;
    this.stopTimers();
    const kind = this.state.settings.link.kind;
    this.addLog("warn", "link", "mock.log.linkDown", { reason: "模拟断连" });
    if (!this.state.settings.link.auto_reconnect) {
      this.commit({
        link: {
          state: "error",
          kind,
          last_error: "E_WRITE_FAILED",
          last_error_detail: "link lost",
        },
      });
      return;
    }
    this.commit({
      link: {
        state: "reconnecting",
        kind,
        reconnect_attempt: 1,
        next_retry_ms: 2000,
        last_error: "E_WRITE_FAILED",
        last_error_detail: "link lost",
      },
    });
    this.reconnectTimer = window.setTimeout(() => this.establish(true), 2000);
  };

  stopReconnect = async (): Promise<void> => {
    if (this.reconnectTimer !== undefined) window.clearTimeout(this.reconnectTimer);
    this.reconnectTimer = undefined;
    this.commit({ link: { state: "disconnected", kind: this.state.settings.link.kind } });
  };

  updateSettings = async (patch: DeepPartial<AppSettings>): Promise<AppSettings> => {
    const settings = mergeDeep(cloneSettings(this.state.settings), patch);
    const trimmed = this.state.logs.length > settings.logging.max_entries
      ? this.state.logs.slice(-settings.logging.max_entries)
      : this.state.logs;
    persistSettings(settings);
    this.commit({
      settings,
      logs: trimmed,
      queue: { ...this.state.queue, log_depth: trimmed.length },
    });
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
    if (!enabled) {
      this.voiceStartSeq += 1;
      this.clearVoiceTimers();
      this.commit({ voice: { ...this.state.voice, enabled: false, pending: false, phase: "idle", queue_depth: 0 } });
      return;
    }
    if (this.state.voice.enabled || this.state.voice.pending) return;
    // Mock 里同样走「启动中 → 已启用」，让 UI 的禁用/转圈状态可被冒烟测试覆盖。
    this.voiceStartSeq += 1;
    const seq = this.voiceStartSeq;
    this.commit({ voice: { ...this.state.voice, pending: true } });
    await new Promise<void>((resolve) => window.setTimeout(resolve, 600));
    if (seq !== this.voiceStartSeq) return;
    this.commit({ voice: { ...this.state.voice, pending: false, enabled: true } });
  };

  setInjectMode = async (mode: InjectMode): Promise<void> => {
    this.commit({ voice: { ...this.state.voice, inject_mode: mode } });
  };

  simulatePtt = async (): Promise<void> => {
    if (!this.state.voice.enabled) return;
    if (["recording", "finalizing", "transcribing"].includes(this.state.voice.phase)) return;
    this.clearVoiceTimers();
    const seg = (this.state.voice.seg_id ?? 40) + 1;
    const startedAt = Date.now();
    this.commit({
      voice: {
        ...this.state.voice,
        phase: "recording",
        seg_id: seg,
        started_at_ms: startedAt,
        elapsed_ms: 0,
        text: undefined,
        inject: undefined,
        latency_ms: undefined,
        audio_ms: undefined,
        wav_path: undefined,
        last_error: undefined,
        queue_depth: 1,
      },
    });
    this.addLog("info", "voice", "mock.log.voiceSeg", { seg, ms: 1600 });
    this.voiceElapsedTimer = window.setInterval(() => {
      this.commit({
        voice: { ...this.state.voice, elapsed_ms: Date.now() - startedAt },
      });
    }, 200);
    this.voiceTimers.push(
      window.setTimeout(() => this.commit({ voice: { ...this.state.voice, phase: "finalizing" } }), 1600),
      window.setTimeout(() => this.commit({ voice: { ...this.state.voice, phase: "transcribing" } }), 1900),
      window.setTimeout(() => this.finishVoice(seg), 3400),
    );
  };

  private finishVoice(seg: number): void {
    this.clearVoiceTimers();
    if (this.failNext) {
      const wav = `logs/voice/seg_${new Date().toISOString().replace(/[-:TZ.]/g, "").slice(0, 14)}_${seg}.wav`;
      this.commit({
        voice: {
          ...this.state.voice,
          phase: "failed",
          queue_depth: 0,
          failures: this.state.voice.failures + 1,
          last_error: "E_ASR_TIMEOUT",
          wav_path: wav,
          elapsed_ms: 30_000,
        },
      });
      this.addLog("error", "voice", "mock.log.voiceFail", { seg, code: "E_ASR_TIMEOUT" });
      return;
    }
    const zh = this.state.settings.ui.locale === "zh-CN";
    const text = zh
      ? "这是一段来自设备按键的本地识别结果。"
      : "This is a local transcription from a device key press.";
    const mode = this.state.voice.inject_mode;
    const outcome = mode === "recognize_only" ? "none" : mode === "clipboard" ? "clipboard" : "sendinput";
    this.commit({
      voice: {
        ...this.state.voice,
        phase: "done",
        queue_depth: 0,
        text,
        language: zh ? "zh" : "en",
        audio_ms: 1640,
        latency_ms: 1240,
        elapsed_ms: 1640,
        segments: this.state.voice.segments + 1,
        wav_path: "logs/voice/seg_latest.wav",
        inject: { mode, outcome },
      },
    });
    this.addLog("info", "voice", "mock.log.asrDone", { seg, ms: 1240, mode: outcome });
  }

  cancelVoice = async (): Promise<void> => {
    if (!["recording", "finalizing", "transcribing", "queued"].includes(this.state.voice.phase)) return;
    this.clearVoiceTimers();
    this.commit({
      voice: {
        ...this.state.voice,
        phase: "idle",
        queue_depth: 0,
        interrupted: this.state.voice.interrupted + 1,
      },
    });
  };

  retryVoice = async (): Promise<void> => {
    if (this.state.voice.phase !== "failed") return;
    this.failNext = false;
    this.commit({
      voice: { ...this.state.voice, phase: "transcribing", queue_depth: 1, last_error: undefined },
    });
    this.voiceTimers.push(window.setTimeout(() => this.finishVoice(this.state.voice.seg_id ?? 42), 1200));
  };

  applyKey = async (slot: number, keyId: number, config: KeyConfig): Promise<ApplyResult> => {
    const target = config.route === "host" ? "host" : "both";
    const configs = [...this.state.keys.configs];
    configs[keyId] = config;
    persistKeys(configs);
    const online = this.state.keys.device_online;
    const pending = online ? Math.max(0, this.state.keys.pending_push - 1) : this.state.keys.pending_push + 1;
    this.commit({
      keys: {
        ...this.state.keys,
        configs,
        pending_push: pending,
        last_applied_at_ms: online ? Date.now() : this.state.keys.last_applied_at_ms,
        last_target: online ? target : "host",
      },
    });
    if (online) {
      this.addLog("info", "key", "mock.log.cfgApplied", { key: `K${keyId}`, target });
    }
    void slot;
    return { target, applied: online, pending };
  };

  pullKeys = async (): Promise<void> => {
    this.addLog("info", "key", "Mock 模式没有真实设备；`pullKeys` 只记录一次请求。");
  };

  /** Mock 没有设备事件：保留订阅契约，方便页面统一接线。 */
  subscribeKeyEvent = (_listener: (event: KeyPressEvent) => void): (() => void) => () => {};

  confirmLayout = async (): Promise<void> => {
    this.commit({
      keys: {
        ...this.state.keys,
        profile: {
          calibrated: true,
          updated_at_ms: Date.now(),
        },
      },
    });
    this.addLog("info", "key", "已确认键位映射（Mock）");
  };

  // ---- 脚本控制台（Mock 演示，不需要 Rust） ----------------------

  private readonly consoleListeners = new Set<(event: ConsoleEvent) => void>();
  private readonly consoleTabMap = new Map<number, ConsoleTab>();
  private readonly consoleLines = new Map<number, ConsoleLine[]>();
  private readonly consoleTimers = new Map<number, number>();
  private consoleRunId = 1;

  consoleTabs = async (): Promise<ConsoleTab[]> =>
    [...this.consoleTabMap.values()].sort((left, right) => left.slot - right.slot);

  consoleRead = async (
    slot: number,
    fromSeq = 0,
  ): Promise<{ tab: ConsoleTab; lines: ConsoleLine[]; lastSeq: number }> => {
    const tab = this.consoleTabMap.get(slot);
    if (!tab) throw new Error("E_NO_RUN: 无此会话");
    return {
      tab,
      lines: (this.consoleLines.get(slot) ?? []).filter((line) => line.seq > fromSeq),
      lastSeq: tab.lastSeq,
    };
  };

  consoleRun = async (slot: number): Promise<{ runId: number }> => {
    const existing = this.consoleTabMap.get(slot);
    if (existing?.status === "running") throw new Error("E_BUSY: 该脚本正在运行");
    const runId = this.consoleRunId++;
    const tab: ConsoleTab = {
      slot,
      actionId: slot,
      title: "mock-script.ps1",
      shell: "powershell",
      target: "C:\\demo\\mock-script.ps1",
      status: "running",
      runs: (existing?.runs ?? 0) + 1,
      droppedLines: 0,
      runId,
      pid: 4242,
      startedAtMs: Date.now(),
      elapsedMs: 0,
      lastSeq: existing?.lastSeq ?? 0,
      eligible: true,
    };
    this.consoleTabMap.set(slot, tab);
    this.consoleLines.set(slot, []);
    this.emitConsole({
      kind: "opened",
      slot,
      runId,
      runNo: tab.runs,
      actionId: slot,
      title: tab.title,
      shell: tab.shell,
      target: tab.target,
      pid: 4242,
      atMs: tab.startedAtMs ?? Date.now(),
    });
    let count = 0;
    const timer = window.setInterval(() => {
      if (!this.consoleTabMap.has(slot)) {
        window.clearInterval(timer);
        this.consoleTimers.delete(slot);
        return;
      }
      count += 1;
      this.appendMockLine(slot, "stdout", `mock line ${count} · ${new Date().toLocaleTimeString()}`);
      if (count >= 8) {
        window.clearInterval(timer);
        this.consoleTimers.delete(slot);
        const current = this.consoleTabMap.get(slot);
        if (!current) return;
        this.consoleTabMap.set(slot, {
          ...current,
          status: "ok",
          exitCode: 0,
          elapsedMs: 960,
          runId: undefined,
        });
        this.emitConsole({
          kind: "closed",
          slot,
          runId,
          status: "ok",
          exitCode: 0,
          elapsedMs: 960,
          droppedLines: 0,
        });
      }
    }, 120);
    this.consoleTimers.set(slot, timer);
    return { runId };
  };

  consoleInput = async (slot: number, text: string): Promise<void> => {
    const tab = this.consoleTabMap.get(slot);
    if (!tab || tab.status !== "running") throw new Error("E_NO_RUN: 进程已退出");
    this.appendMockLine(slot, "system", `> ${text}`);
    this.appendMockLine(slot, "stdout", `mock 收到输入：${text}`);
  };

  consoleKill = async (slot: number): Promise<void> => {
    this.stopConsoleTimer(slot);
    const tab = this.consoleTabMap.get(slot);
    if (!tab || tab.status !== "running") return;
    this.consoleTabMap.set(slot, { ...tab, status: "killed", runId: undefined });
    this.emitConsole({
      kind: "closed",
      slot,
      runId: tab.runId ?? 0,
      status: "killed",
      elapsedMs: 240,
      droppedLines: tab.droppedLines,
    });
  };

  consoleClear = async (slot: number): Promise<void> => {
    this.consoleLines.set(slot, []);
  };

  consoleClose = async (slot: number): Promise<void> => {
    this.stopConsoleTimer(slot);
    this.consoleTabMap.delete(slot);
    this.consoleLines.delete(slot);
  };

  consoleAttach = async (): Promise<void> => undefined;

  consoleDetach = async (): Promise<void> => undefined;

  subscribeConsole = (listener: (event: ConsoleEvent) => void): (() => void) => {
    this.consoleListeners.add(listener);
    return () => this.consoleListeners.delete(listener);
  };

  /** Mock：不弹系统对话框，直接给一个看起来合理的路径。 */
  pickPath = async (mode: "file" | "folder", kind?: ActionKind): Promise<string | null> => {
    if (mode === "folder") return "C:\\demo\\folder";
    if (kind === "script") return "C:\\demo\\setup.ps1";
    return "C:\\demo\\app.exe";
  };

  pathInfo = async (
    path: string,
  ): Promise<{ path: string; isDir: boolean; ext: string }> => {
    const isDir = !/\.[^\\/]+$/.test(path);
    const ext = isDir ? "" : path.slice(path.lastIndexOf(".") + 1).toLowerCase();
    return { path, isDir, ext };
  };

  appIntegrity = async (): Promise<{ level: number | null; label: string; elevated: boolean }> => ({
    level: 0x2000,
    label: "Medium",
    elevated: false,
  });

  clipboardFilePath = async (): Promise<string | null> => "C:\\demo\\setup.ps1";

  private emitConsole(event: ConsoleEvent): void {
    for (const listener of this.consoleListeners) listener(event);
  }

  private stopConsoleTimer(slot: number): void {
    const timer = this.consoleTimers.get(slot);
    if (timer !== undefined) window.clearInterval(timer);
    this.consoleTimers.delete(slot);
  }

  private appendMockLine(slot: number, stream: ConsoleStream, text: string): void {
    const tab = this.consoleTabMap.get(slot);
    if (!tab) return;
    const line: ConsoleLine = { seq: tab.lastSeq + 1, stream, text };
    this.consoleLines.set(slot, [...(this.consoleLines.get(slot) ?? []), line].slice(-2_000));
    this.consoleTabMap.set(slot, { ...tab, lastSeq: line.seq });
    this.emitConsole({
      kind: "output",
      chunks: [{ slot, runId: tab.runId ?? 0, stream, lines: [{ seq: line.seq, text }] }],
    });
  }

  private clearVoiceTimers(): void {
    if (this.voiceElapsedTimer !== undefined) window.clearInterval(this.voiceElapsedTimer);
    this.voiceElapsedTimer = undefined;
    for (const timer of this.voiceTimers) window.clearTimeout(timer);
    this.voiceTimers = [];
  }
}
