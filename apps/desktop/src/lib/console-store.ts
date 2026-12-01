//! 脚本控制台状态（P2g，ADR-024）。
//!
//! app 级单例：路由切换不丢会话；页面只订阅渲染。
//! 纯 reducer 导出，方便 vitest 覆盖（不依赖 Tauri / DOM）。

import { useSyncExternalStore } from "react";
import { backend } from "./ipc";
import type { ConsoleEvent, ConsoleLine, ConsoleStatus, ConsoleTab } from "./types";

export interface ConsoleState {
  tabs: ConsoleTab[];
  active: number | null;
  lines: Record<number, ConsoleLine[]>;
  follow: boolean;
}

const MAX_LINES = 2_000;
const EMPTY: ConsoleState = { tabs: [], active: null, lines: {}, follow: true };

let state: ConsoleState = EMPTY;
let started = false;
const listeners = new Set<() => void>();

function publish(next: ConsoleState) {
  state = next;
  for (const listener of listeners) listener();
}

export function getConsoleState(): ConsoleState {
  return state;
}

export function subscribeConsole(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function sortTabs(tabs: ConsoleTab[]): ConsoleTab[] {
  return [...tabs].sort((left, right) => left.slot - right.slot);
}

function nowLabel(atMs: number): string {
  const date = new Date(atMs);
  return date.toTimeString().slice(0, 8);
}

function withLines(lines: ConsoleLine[]): ConsoleLine[] {
  return lines.length > MAX_LINES ? lines.slice(lines.length - MAX_LINES) : lines;
}

function upsertTab(tabs: ConsoleTab[], tab: ConsoleTab): ConsoleTab[] {
  const next = tabs.filter((item) => item.slot !== tab.slot);
  next.push(tab);
  return sortTabs(next);
}

/** 纯 reducer：只处理 opened/output/closed（reset 需要异步重读，由外层处理）。 */
export function reduceEvent(current: ConsoleState, event: ConsoleEvent): ConsoleState {
  if (event.kind === "reset") return current;

  if (event.kind === "opened") {
    const existing = current.tabs.find((tab) => tab.slot === event.slot);
    const tab: ConsoleTab = {
      slot: event.slot,
      actionId: event.actionId,
      title: event.title,
      shell: event.shell,
      target: event.target,
      status: "running",
      runs: event.runNo,
      droppedLines: existing?.droppedLines ?? 0,
      runId: event.runId,
      pid: event.pid,
      startedAtMs: event.atMs,
      elapsedMs: 0,
      lastSeq: existing?.lastSeq ?? 0,
      eligible: true,
    };
    const separator: ConsoleLine = {
      seq: -event.atMs,
      stream: "system",
      text: `── #${event.runNo} · ${nowLabel(event.atMs)} · ${event.shell} ${event.title} ──`,
    };
    return {
      ...current,
      tabs: upsertTab(current.tabs, tab),
      active: current.active ?? event.slot,
      lines: {
        ...current.lines,
        [event.slot]: withLines([...(current.lines[event.slot] ?? []), separator]),
      },
    };
  }

  if (event.kind === "output") {
    const lines = { ...current.lines };
    let tabs = current.tabs;
    for (const chunk of event.chunks) {
      const tab = tabs.find((item) => item.slot === chunk.slot);
      if (!tab) continue;
      const existing = lines[chunk.slot] ?? [];
      const appended: ConsoleLine[] = [];
      let lastSeq = tab.lastSeq;
      for (const line of chunk.lines) {
        if (line.seq <= lastSeq) continue;
        lastSeq = line.seq;
        appended.push({ seq: line.seq, stream: chunk.stream, text: line.text });
      }
      if (appended.length === 0) continue;
      lines[chunk.slot] = withLines([...existing, ...appended]);
      tabs = tabs.map((item) => (item.slot === chunk.slot ? { ...item, lastSeq } : item));
    }
    return { ...current, tabs, lines };
  }

  // closed
  const tab = current.tabs.find((item) => item.slot === event.slot);
  if (!tab) return current;
  const exitLine: ConsoleLine = {
    seq: -Date.now(),
    stream: "system",
    text: exitLabel(event.status, event.exitCode, event.elapsedMs),
  };
  return {
    ...current,
    tabs: upsertTab(
      current.tabs,
      {
        ...tab,
        status: event.status,
        exitCode: event.exitCode,
        elapsedMs: event.elapsedMs,
        droppedLines: event.droppedLines,
        runId: undefined,
      },
    ),
    lines: {
      ...current.lines,
      [event.slot]: withLines([...(current.lines[event.slot] ?? []), exitLine]),
    },
  };
}

export function exitLabel(status: ConsoleStatus, exitCode: number | undefined, elapsedMs: number): string {
  switch (status) {
    case "ok":
      return `✓ 退出码 0 · ${elapsedMs} ms`;
    case "failed":
      return `✗ 退出码 ${exitCode ?? "?"} · ${elapsedMs} ms`;
    case "timeout":
      return `⏱ 超时，已终止 · ${elapsedMs} ms（首次运行较慢时，可在键位页把超时设为 0 = 不限）`;
    case "killed":
      return `■ 已终止 · ${elapsedMs} ms`;
    default:
      return `· ${elapsedMs} ms`;
  }
}

async function loadLines(slot: number): Promise<void> {
  try {
    const result = await backend.consoleRead(slot, 0);
    const current = getConsoleState();
    const tab = result.tab;
    publish({
      ...current,
      tabs: upsertTab(current.tabs, tab),
      lines: { ...current.lines, [slot]: withLines(result.lines) },
    });
  } catch {
    // 会话可能已被 close；忽略即可。
  }
}

function handleEvent(event: ConsoleEvent) {
  if (event.kind === "reset") {
    void loadLines(event.slot);
    return;
  }
  publish(reduceEvent(getConsoleState(), event));
}

/** App 启动时调用一次；重复调用无副作用。 */
export function initConsole(): void {
  if (started) return;
  started = true;
  backend.subscribeConsole(handleEvent);
  void backend
    .consoleTabs()
    .then((tabs) => {
      const current = getConsoleState();
      publish({ ...current, tabs, active: current.active ?? tabs[0]?.slot ?? null });
    })
    .catch(() => undefined);
}

/** 页面挂载：开启推送并补齐当前 tab 的历史。 */
export async function attachConsole(): Promise<void> {
  await backend.consoleAttach().catch(() => undefined);
  const active = getConsoleState().active;
  if (active !== null) await loadLines(active);
}

export async function detachConsole(): Promise<void> {
  await backend.consoleDetach().catch(() => undefined);
}

export async function selectTab(slot: number): Promise<void> {
  publish({ ...getConsoleState(), active: slot });
  if (!getConsoleState().lines[slot]) await loadLines(slot);
}

export async function refreshTabs(): Promise<void> {
  try {
    const tabs = await backend.consoleTabs();
    const current = getConsoleState();
    publish({ ...current, tabs, active: current.active ?? tabs[0]?.slot ?? null });
  } catch {
    // 忽略：页面会显示空态。
  }
}

export async function runSlot(slot: number): Promise<number> {
  const result = await backend.consoleRun(slot);
  return result.runId;
}

export async function sendInput(slot: number, text: string): Promise<void> {
  const trimmed = text.replace(/[\r\n]+$/g, "");
  if (!trimmed.trim()) return;
  await backend.consoleInput(slot, trimmed);
  const current = getConsoleState();
  const echo: ConsoleLine = { seq: -Date.now(), stream: "system", text: `> ${trimmed}` };
  publish({
    ...current,
    lines: { ...current.lines, [slot]: withLines([...(current.lines[slot] ?? []), echo]) },
  });
}

export async function killSlot(slot: number): Promise<void> {
  await backend.consoleKill(slot);
}

export async function clearSlot(slot: number): Promise<void> {
  await backend.consoleClear(slot);
  const current = getConsoleState();
  publish({ ...current, lines: { ...current.lines, [slot]: [] } });
}

export async function closeSlot(slot: number): Promise<void> {
  await backend.consoleClose(slot);
  const current = getConsoleState();
  const tabs = current.tabs.filter((tab) => tab.slot !== slot);
  const lines = { ...current.lines };
  delete lines[slot];
  publish({
    ...current,
    tabs,
    lines,
    active: current.active === slot ? tabs[0]?.slot ?? null : current.active,
  });
}

export function setFollow(follow: boolean): void {
  publish({ ...getConsoleState(), follow });
}

export function useConsole(): ConsoleState {
  return useSyncExternalStore(subscribeConsole, getConsoleState, getConsoleState);
}

export function useConsoleRunningCount(): number {
  return useSyncExternalStore(
    subscribeConsole,
    () => state.tabs.filter((tab) => tab.status === "running").length,
    () => 0,
  );
}
