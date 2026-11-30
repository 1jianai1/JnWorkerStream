import { afterEach, describe, expect, it, vi } from "vitest";
import { MockBackend } from "../src/mock/backend";

/**
 * 回归 F12：启用语音要 3–60 s（起 sidecar + 加载模型），期间快照里的
 * `voice.enabled` 仍是 false。以前 UI 只有 enabled 一个状态，按钮会在下一次
 * 轮询时被打回「启用语音」，用户只能反复点，等于起多个 python sidecar。
 *
 * 现在 Mock/真机共用「pending → enabled」两段状态，且并发请求被忽略。
 */
describe("voice enable transition", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("reports pending first and only one start runs", async () => {
    vi.useFakeTimers();
    const backend = new MockBackend("default");
    expect(backend.getState().voice.enabled).toBe(false);

    const first = backend.setVoiceEnabled(true);
    expect(backend.getState().voice.pending).toBe(true);
    expect(backend.getState().voice.enabled).toBe(false);

    // 连点同一次启动：第二次必须被忽略，不能重开一条链路。
    const second = backend.setVoiceEnabled(true);
    await vi.advanceTimersByTimeAsync(700);
    await Promise.all([first, second]);

    expect(backend.getState().voice.enabled).toBe(true);
    expect(backend.getState().voice.pending).toBe(false);
  });

  it("clears pending when disabled mid-startup", async () => {
    vi.useFakeTimers();
    const backend = new MockBackend("default");
    const starting = backend.setVoiceEnabled(true);
    await backend.setVoiceEnabled(false);
    expect(backend.getState().voice).toMatchObject({ enabled: false, pending: false });
    await vi.advanceTimersByTimeAsync(700);
    await starting;
  });
});
