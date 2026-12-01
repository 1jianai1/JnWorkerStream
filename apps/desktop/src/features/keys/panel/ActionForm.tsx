import { useState } from "react";
import { useI18n } from "../../../lib/i18n";
import { backend } from "../../../lib/ipc";
import type { ActionKind, HostAction } from "../../../lib/types";
import { Button, Field } from "../../../components/primitives";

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
  const [browseError, setBrowseError] = useState<string | null>(null);
  const targetMissing = action.target.trim() === "";
  const needsTarget = action.kind !== "script" || action.target.trim() === "";
  const wantsFolder = action.kind === "openPath";
  const canBrowse = action.kind !== "openUrl";

  const browse = async () => {
    setBrowseError(null);
    try {
      const picked = await backend.pickPath(wantsFolder ? "folder" : "file", action.kind);
      if (picked) onChange({ ...action, target: picked });
    } catch (error) {
      setBrowseError(error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div className="action-form">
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
        {browseError ? <span className="field__error" role="alert">{browseError}</span> : null}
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
    </div>
  );
}
