import type {
  ActionKind,
  AppSettings,
  AppState,
  ConsoleEvent,
  ConsoleLine,
  ConsoleTab,
  DeepPartial,
  InjectMode,
  KeyConfig,
  KeyPressEvent,
  UsbPortInfo,
} from "./types";

export interface ConfigIssue {
  corrupt: boolean;
  backup?: string;
}

export interface ApplyResult {
  target: "device" | "host" | "both";
  applied: boolean;
  pending: number;
  /** 已排进设备事务队列，最终结果由 `keys-state` 事件回传。 */
  queued?: boolean;
  /** 本地 profile 保存失败时的可读原因。 */
  error?: string;
}

/**
 * The only surface components may use to reach the backend.
 * P1 implements it with MockBackend; P2a adds a Tauri-backed implementation.
 */
export interface Backend {
  subscribe(listener: () => void): () => void;
  getState(): AppState;
  getConfigIssue(): ConfigIssue;
  connect(): Promise<void>;
  /** 枚举本机 COM 口（`usb.list_ports`），用于 USB 设备选择。 */
  listPorts(): Promise<UsbPortInfo[]>;
  /** 连接中（`link.state === "connecting"`）时终止本次连接。 */
  cancelConnect(): Promise<void>;
  disconnect(): Promise<void>;
  retry(): Promise<void>;
  simulateLinkLoss(): Promise<void>;
  stopReconnect(): Promise<void>;
  updateSettings(patch: DeepPartial<AppSettings>): Promise<AppSettings>;
  resetSettings(): Promise<AppSettings>;
  clearLogs(): Promise<void>;
  setVoiceEnabled(enabled: boolean): Promise<void>;
  setInjectMode(mode: InjectMode): Promise<void>;
  simulatePtt(): Promise<void>;
  cancelVoice(): Promise<void>;
  retryVoice(): Promise<void>;
  /**
   * 下发一颗键。`slot` 是固件 `KEYMAP` 的槽位（`layout.json` 的 `slot` 字段），
   * `keyId` 是舞台上的键（`keys.configs` 下标，只用于日志/提示）。
   */
  applyKey(slot: number, keyId: number, config: KeyConfig): Promise<ApplyResult>;
  /** 从设备重新拉取 20 个槽位的配置（结果走 `keys-state`）。 */
  pullKeys(): Promise<void>;
  /**
   * 订阅设备按键事件（`key-event`）。只有 `mode=host` 的槽会产生事件；
   * 返回取消订阅函数。
   */
  subscribeKeyEvent(listener: (event: KeyPressEvent) => void): () => void;
  /**
   * 确认当前 `layout.json` 的 `key_id → slot` 映射（标定）。
   *
   * 真实标定需要逐键核对；这里先把"用户确认这份人工表"落进 profile，
   * 之后不再显示"未标定"横幅。
   */
  confirmLayout(): Promise<void>;

  // ---- 脚本控制台（P2g，ADR-024） ----
  /** 全部会话 tab（不含行）。 */
  consoleTabs(): Promise<ConsoleTab[]>;
  /** 取 `seq > fromSeq` 的行；`lastSeq` 用于去重。 */
  consoleRead(slot: number, fromSeq?: number): Promise<{ tab: ConsoleTab; lines: ConsoleLine[]; lastSeq: number }>;
  /** 手动试运行（不需要设备）。 */
  consoleRun(slot: number): Promise<{ runId: number }>;
  /** 向脚本 stdin 写一行。 */
  consoleInput(slot: number, text: string): Promise<void>;
  /** 终止运行，保留 tab。 */
  consoleKill(slot: number): Promise<void>;
  /** 只清行。 */
  consoleClear(slot: number): Promise<void>;
  /** 杀进程并删除会话。 */
  consoleClose(slot: number): Promise<void>;
  /** 页面挂载：开始接收 `console-event`（含输出）。 */
  consoleAttach(): Promise<void>;
  /** 页面卸载：停止接收输出（opened/closed 仍会到达）。 */
  consoleDetach(): Promise<void>;
  /** 订阅控制台事件，返回取消订阅函数。 */
  subscribeConsole(listener: (event: ConsoleEvent) => void): () => void;

  /**
   * 原生文件/文件夹选择框（Windows `GetOpenFileNameW` / `SHBrowseForFolderW`）。
   * `openPath` 传 `folder`；取消返回 `null`。
   */
  pickPath(mode: "file" | "folder", kind?: ActionKind): Promise<string | null>;

  /** 拖入路径后确认文件/目录与扩展名（文件夹不允许拖入）。 */
  pathInfo(path: string): Promise<{ path: string; isDir: boolean; ext: string }>;

  /** 当前进程完整性（High 时 Windows 禁止从资源管理器拖入）。 */
  appIntegrity(): Promise<{ level: number | null; label: string; elevated: boolean }>;

  /** 读剪贴板里的第一个文件路径（资源管理器 Ctrl+C 后可用）。 */
  clipboardFilePath(): Promise<string | null>;
}
