import { describe, expect, it } from "vitest";
import { exitLabel, reduceEvent, type ConsoleState } from "../src/lib/console-store";
import type { ConsoleEvent } from "../src/lib/types";

const empty: ConsoleState = { tabs: [], active: null, lines: {}, follow: true };

const opened: ConsoleEvent = {
  kind: "opened",
  slot: 3,
  runId: 7,
  runNo: 2,
  actionId: 3,
  title: "deploy.ps1",
  shell: "powershell",
  target: "D:\\x\\deploy.ps1",
  pid: 8124,
  atMs: 1_700_000_000_000,
};

describe("console-store reduceEvent", () => {
  it("creates a tab on opened and activates it", () => {
    const state = reduceEvent(empty, opened);
    expect(state.tabs).toHaveLength(1);
    expect(state.tabs[0]?.status).toBe("running");
    expect(state.tabs[0]?.runs).toBe(2);
    expect(state.active).toBe(3);
    expect(state.lines[3]?.[0]?.stream).toBe("system");
  });

  it("appends output, ignores duplicate seq, and caps at 2000 lines", () => {
    let state = reduceEvent(empty, opened);
    const lines = Array.from({ length: 2_100 }, (_, index) => ({
      seq: index + 1,
      text: `line ${index + 1}`,
    }));
    state = reduceEvent(state, {
      kind: "output",
      chunks: [{ slot: 3, runId: 7, stream: "stdout", lines }],
    });
    expect(state.lines[3]).toHaveLength(2_000);
    expect(state.tabs[0]?.lastSeq).toBe(2_100);

    // 重复 seq 不应再追加
    state = reduceEvent(state, {
      kind: "output",
      chunks: [{ slot: 3, runId: 7, stream: "stdout", lines: [{ seq: 2_100, text: "dup" }] }],
    });
    expect(state.lines[3]).toHaveLength(2_000);
  });

  it("keeps history when a second run opens the same slot", () => {
    let state = reduceEvent(empty, opened);
    state = reduceEvent(state, {
      kind: "output",
      chunks: [{ slot: 3, runId: 7, stream: "stdout", lines: [{ seq: 1, text: "first" }] }],
    });
    state = reduceEvent(state, { ...opened, runId: 8, runNo: 3, atMs: opened.atMs + 1_000 });
    expect(state.tabs).toHaveLength(1);
    expect(state.tabs[0]?.runs).toBe(3);
    expect(state.lines[3]?.length).toBeGreaterThan(2);
  });

  it("updates status on closed and appends an exit line", () => {
    let state = reduceEvent(empty, opened);
    state = reduceEvent(state, {
      kind: "closed",
      slot: 3,
      runId: 7,
      status: "timeout",
      elapsedMs: 5_000,
      droppedLines: 4,
    });
    expect(state.tabs[0]?.status).toBe("timeout");
    expect(state.tabs[0]?.runId).toBeUndefined();
    expect(state.tabs[0]?.droppedLines).toBe(4);
    expect(state.lines[3]?.at(-1)?.text).toContain("超时");
  });

  it("ignores events for unknown tabs", () => {
    const state = reduceEvent(empty, {
      kind: "output",
      chunks: [{ slot: 9, runId: 1, stream: "stdout", lines: [{ seq: 1, text: "x" }] }],
    });
    expect(state.lines[9]).toBeUndefined();
  });
});

describe("console-store exitLabel", () => {
  it("formats ok / failed / timeout / killed", () => {
    expect(exitLabel("ok", 0, 12)).toContain("退出码 0");
    expect(exitLabel("failed", 1, 12)).toContain("退出码 1");
    expect(exitLabel("timeout", undefined, 12)).toContain("超时");
    expect(exitLabel("killed", undefined, 12)).toContain("终止");
  });
});
