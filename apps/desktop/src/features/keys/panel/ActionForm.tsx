import { useCallback, useEffect, useRef, useState } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { useI18n } from "../../../lib/i18n";
import { backend } from "../../../lib/ipc";
import { decideDroppedFile } from "../../../lib/action-drop";
import type { ActionKind, HostAction } from "../../../lib/types";
import { Button, Field } from "../../../components/primitives";
import { Icon } from "../../../components/Icon";

const kinds: ActionKind[] = ["launch", "openPath", "openUrl", "script"];

export function ActionForm({
  action,
  onChange,
  showErrors,
}: {
  action: HostAction;
  onChange: (action: HostAction) => void;
  showErrors: boolean;
}) {
  const { t } = useI18n();
  const [errorText, setErrorText] = useState<string | null>(null);
  const [dragOver, setDragOver] = useState(false);
  const [elevated, setElevated] = useState(false);
  const formRef = useRef<HTMLDivElement>(null);
  const actionRef = useRef(action);
  const changeRef = useRef(onChange);
  actionRef.current = action;
  changeRef.current = onChange;

  useEffect(() => {
    backend
      .appIntegrity()
      .then((info) => setElevated(info.elevated))
      .catch(() => undefined);
  }, []);

  const applyPath = useCallback(async (path: string) => {
    const current = actionRef.current;
    const apply = changeRef.current;
    try {
      const info = await backend.pathInfo(path);
      const decision = decideDroppedFile(current, info);
      if (decision.error === "folder") {
        setErrorText(t("keys.panel.action.dropFolder"));
        return;
      }
      setErrorText(null);
      apply(decision.action);
    } catch (error) {
      setErrorText(
        t("keys.panel.action.dropFailed", {
          reason: error instanceof Error ? error.message : String(error),
        }),
      );
    }
  }, [t]);

  const pastePath = async () => {
    setErrorText(null);
    try {
      const path = await backend.clipboardFilePath();
      if (!path) {
        setErrorText(t("keys.panel.action.clipboardEmpty"));
        return;
      }
      await applyPath(path);
    } catch (error) {
      setErrorText(
        t("keys.panel.action.dropFailed", {
          reason: error instanceof Error ? error.message : String(error),
        }),
      );
    }
  };

  const targetMissing = action.target.trim() === "";
  const needsTarget = action.kind !== "script" || action.target.trim() === "";
  const wantsFolder = action.kind === "openPath";
  const canBrowse = action.kind !== "openUrl";

  const browse = async () => {
    setErrorText(null);
    try {
      const picked = await backend.pickPath(wantsFolder ? "folder" : "file", action.kind);
      if (picked) onChange({ ...action, target: picked });
    } catch (error) {
      setErrorText(error instanceof Error ? error.message : String(error));
    }
  };

  // Tauri 会拦截原生文件拖放并发出 onDragDropEvent（HTML5 drop 在 WebView2 里收不到）。
  // 只接受落在本表单范围内的拖放，避免误改当前键。
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let unlisten: (() => void) | undefined;
    let disposed = false;

    const inside = (position: { x: number; y: number } | undefined) => {
      const node = formRef.current;
      if (!node || !position) return false;
      const rect = node.getBoundingClientRect();
      const ratio = window.devicePixelRatio || 1;
      const x = position.x / ratio;
      const y = position.y / ratio;
      return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
    };

    void getCurrentWebview()
      .onDragDropEvent(async (event) => {
        const payload = event.payload;
        if (payload.type === "leave") {
          setDragOver(false);
          return;
        }
        if (payload.type === "enter" || payload.type === "over") {
          setDragOver(inside(payload.position));
          return;
        }

        setDragOver(false);
        if (!inside(payload.position)) return;
        const first = payload.paths[0];
        if (!first) return;
        await applyPath(first);
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [t, applyPath]);

  return (
    <div className="action-form" ref={formRef}>
      <Field label={t("keys.panel.action.kind")} htmlFor="action-kind">
        <select
          id="action-kind"
          className="select"
          value={action.kind}
          onChange={(event) => onChange({ ...action, kind: event.target.value as ActionKind })}
        >
          {kinds.map((kind) => (
            <option key={kind} value={kind}>{t(`keys.panel.action.${kind}`)}</option>
          ))}
        </select>
      </Field>

      <Field
        label={t("keys.panel.action.target")}
        htmlFor="action-target"
        required
        error={showErrors && targetMissing && needsTarget ? t("keys.panel.action.targetRequired") : undefined}
      >
        <div className="row">
          <input
            id="action-target"
            className="input mono grow"
            value={action.target}
            placeholder={action.kind === "openUrl" ? "https://example.com" : t("keys.panel.action.targetPlaceholder")}
            onChange={(event) => onChange({ ...action, target: event.target.value })}
          />
          {canBrowse ? (
            <Button
              variant="secondary"
              size="sm"
              icon="folder"
              onClick={() => void browse()}
              title={wantsFolder ? t("keys.panel.action.browseFolderHint") : t("keys.panel.action.browseHint")}
            >
              {wantsFolder ? t("keys.panel.action.browseFolder") : t("keys.panel.action.browse")}
            </Button>
          ) : null}
        </div>
      </Field>

      <Field label={t("keys.panel.action.name")} htmlFor="action-name">
        <input
          id="action-name"
          className="input"
          value={action.name ?? ""}
          placeholder={t("keys.panel.action.namePlaceholder")}
          onChange={(event) => onChange({ ...action, name: event.target.value || undefined })}
        />
      </Field>

      <Field label={t("keys.panel.action.args")} htmlFor="action-args">
        <input
          id="action-args"
          className="input mono"
          value={action.args}
          onChange={(event) => onChange({ ...action, args: event.target.value })}
        />
      </Field>

      {action.kind === "script" ? (
        <div className="grid-2">
          <Field label={t("keys.panel.action.shell")} htmlFor="action-shell">
            <select
              id="action-shell"
              className="select"
              value={action.shell}
              onChange={(event) => onChange({ ...action, shell: event.target.value as HostAction["shell"] })}
            >
              <option value="powershell">PowerShell</option>
              <option value="pwsh">pwsh</option>
              <option value="cmd">CMD</option>
            </select>
          </Field>
          <Field
            label={t("keys.panel.action.timeout")}
            htmlFor="action-timeout"
            hint={t("keys.panel.action.timeoutHint")}
          >
            <div className="input-group">
              <input
                id="action-timeout"
                className="input tabular"
                type="number"
                min={0}
                max={60000}
                step={100}
                value={action.timeoutMs}
                onChange={(event) =>
                  onChange({ ...action, timeoutMs: Math.max(0, Number(event.target.value) || 0) })
                }
              />
              <span className="input-group__suffix">ms</span>
            </div>
          </Field>
        </div>
      ) : null}

      <div className={`dropzone${dragOver ? " is-dragging" : ""}`}>
        <Icon name="file" size={20} />
        <span>{t("keys.panel.action.dropzone")}</span>
        <span className="field__hint">
          {elevated
            ? t("keys.panel.action.dropElevated")
            : t("keys.panel.action.dropzoneHint")}
        </span>
        {elevated ? (
          <Button variant="secondary" size="sm" icon="copy" onClick={() => void pastePath()}>
            {t("keys.panel.action.pastePath")}
          </Button>
        ) : null}
        {errorText ? <span className="field__error" role="alert">{errorText}</span> : null}
      </div>
    </div>
  );
}
