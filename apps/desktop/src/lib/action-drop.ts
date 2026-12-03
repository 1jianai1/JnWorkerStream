import type { HostAction } from "./types";

/** 拖入路径的元信息（Rust `path_info` 的返回）。 */
export interface DroppedPath {
  path: string;
  isDir: boolean;
  ext: string;
}

export interface DropDecision {
  action: HostAction;
  /** 是否自动切换了动作类型（用于提示，不阻塞）。 */
  changedKind: boolean;
  /** `folder` 表示拖入的是文件夹；调用方显示对应文案。 */
  error?: "folder";
}

const SCRIPT_SHELL: Record<string, HostAction["shell"]> = {
  ps1: "powershell",
  cmd: "cmd",
  bat: "cmd",
};

/**
 * 决定拖入文件后怎么填。
 *
 * - 文件夹：拒绝（`openPath` 请用「浏览」的文件夹选择框）；
 * - `.ps1/.cmd/.bat`：切到「执行脚本」，并按扩展名选 shell；
 * - `.exe/.lnk/.url`：切到「启动应用」；
 * - 其它文件：保持当前动作类型，只替换目标；`openUrl` 装不下文件路径，退回「启动应用」。
 */
export function decideDroppedFile(current: HostAction, info: DroppedPath): DropDecision {
  if (info.isDir) {
    return { action: current, changedKind: false, error: "folder" };
  }
  if (!info.path.trim()) {
    return { action: current, changedKind: false, error: "folder" };
  }

  const ext = info.ext.toLowerCase();
  const shell = SCRIPT_SHELL[ext];
  if (shell) {
    return {
      action: { ...current, kind: "script", shell, target: info.path },
      changedKind: current.kind !== "script",
    };
  }
  if (ext === "exe" || ext === "lnk" || ext === "url") {
    return {
      action: { ...current, kind: "launch", target: info.path },
      changedKind: current.kind !== "launch",
    };
  }

  const kind = "launch";
  return {
    action: { ...current, kind, target: info.path },
    changedKind: current.kind !== kind,
  };
}
