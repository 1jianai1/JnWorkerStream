import { useState } from "react";
import { useI18n } from "../../lib/i18n";
import type { ConsoleTab } from "../../lib/types";
import { Button } from "../../components/primitives";
import { Icon } from "../../components/Icon";

export function ConsoleInputBar({
  tab,
  follow,
  onFollowChange,
  onSend,
  onKill,
  onClear,
}: {
  tab: ConsoleTab | null;
  follow: boolean;
  onFollowChange: (follow: boolean) => void;
  onSend: (text: string) => Promise<void>;
  onKill: () => void;
  onClear: () => void;
}) {
  const { t } = useI18n();
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const running = tab?.status === "running";
  const disabled = !tab || !running;

  const send = async () => {
    const value = text;
    if (!value.trim() || disabled || sending) return;
    setSending(true);
    setError(null);
    try {
      await onSend(value);
      setText("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="console-input">
      <div className="console-input__row">
        <span className="console-input__prompt" aria-hidden="true">&gt;</span>
        <input
          className="input mono grow"
          value={text}
          disabled={disabled}
          placeholder={
            disabled
              ? t("actions.input.disabled")
              : t("actions.input.placeholder")
          }
          aria-label={t("actions.input.placeholder")}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey) {
              event.preventDefault();
              void send();
            }
          }}
        />
        <Button variant="primary" size="sm" onClick={() => void send()} disabled={disabled || !text.trim()}>
          {t("actions.input.send")}
        </Button>
        <Button
          variant="secondary"
          size="sm"
          icon="power"
          onClick={onKill}
          disabled={!running}
          title={t("actions.toolbar.kill")}
        >
          {t("actions.toolbar.kill")}
        </Button>
        <Button
          variant="ghost"
          size="sm"
          icon="trash"
          onClick={onClear}
          disabled={!tab}
          title={t("actions.toolbar.clear")}
        >
          {t("actions.toolbar.clear")}
        </Button>
      </div>
      <div className="console-input__meta">
        <button
          type="button"
          className={`console-follow${follow ? " is-on" : ""}`}
          aria-pressed={follow}
          onClick={() => onFollowChange(!follow)}
        >
          <Icon name={follow ? "check" : "arrowDown"} size={12} />
          {t("actions.toolbar.follow")}
        </button>
        {tab ? (
          <span className="muted tabular">
            {t("actions.input.meta", {
              runs: tab.runs,
              dropped: tab.droppedLines,
            })}
          </span>
        ) : null}
        {error ? <span className="console-input__error">{error}</span> : null}
      </div>
    </div>
  );
}
