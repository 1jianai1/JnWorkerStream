import { describe, expect, it } from "vitest";
import { decideDroppedFile } from "../src/lib/action-drop";
import type { HostAction } from "../src/lib/types";

function action(overrides: Partial<HostAction> = {}): HostAction {
  return {
    kind: "launch",
    target: "",
    args: "",
    shell: "powershell",
    timeoutMs: 15_000,
    ...overrides,
  };
}

describe("decideDroppedFile", () => {
  it("rejects folders", () => {
    const result = decideDroppedFile(action(), {
      path: "C:\\Users\\me\\Desktop\\folder",
      isDir: true,
      ext: "",
    });
    expect(result.error).toBe("folder");
    expect(result.action.target).toBe("");
  });

  it("maps .ps1 to a PowerShell script", () => {
    const result = decideDroppedFile(action(), {
      path: "C:\\x\\setup.ps1",
      isDir: false,
      ext: "ps1",
    });
    expect(result.action).toMatchObject({
      kind: "script",
      shell: "powershell",
      target: "C:\\x\\setup.ps1",
    });
    expect(result.changedKind).toBe(true);
  });

  it("maps .bat/.cmd to a CMD script", () => {
    for (const ext of ["bat", "cmd"]) {
      const result = decideDroppedFile(action({ kind: "script" }), {
        path: `C:\\x\\run.${ext}`,
        isDir: false,
        ext,
      });
      expect(result.action).toMatchObject({ kind: "script", shell: "cmd" });
      expect(result.changedKind).toBe(false);
    }
  });

  it("maps .lnk/.exe to launch", () => {
    for (const ext of ["lnk", "exe"]) {
      const result = decideDroppedFile(action({ kind: "script" }), {
        path: `C:\\x\\app.${ext}`,
        isDir: false,
        ext,
      });
      expect(result.action.kind).toBe("launch");
      expect(result.changedKind).toBe(true);
    }
  });

  it("falls back to launch for other files (including .url)", () => {
    for (const ext of ["txt", "url", ""]) {
      const result = decideDroppedFile(action({ kind: "openUrl" }), {
        path: `C:\\x\\file.${ext}`,
        isDir: false,
        ext,
      });
      expect(result.action.kind).toBe("launch");
      expect(result.action.target).toContain("C:\\x\\file.");
    }
  });
});
