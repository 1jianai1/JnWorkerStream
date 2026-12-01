import { useI18n } from "../../lib/i18n";
import type { ConsoleTab } from "../../lib/types";

const statusLabel: Record<ConsoleTab["status"], string> = {
  idle: "idle",
  running: "running",
  ok: "ok",
  failed: "failed",
  timeout: "timeout",
  killed: "killed",
};

export function ConsoleTabs({
  tabs,
  active,
  labelFor,
  onSelect,
  onClose,
  onRun,
}: {
  tabs: ConsoleTab[];
  active: number | null;
  labelFor: (tab: ConsoleTab) => string;
  onSelect: (slot: number) => void;
  onClose: (slot: number) => void;
  onRun: (slot: number) => void;
}) {
  const { t } = useI18n();
  return (
    <div className="console-tabs" role="tablist" aria-label={t("actions.tabs.label")}>
      {tabs.map((tab) => (
        <div
          key={tab.slot}
          className={`console-tab${tab.slot === active ? " is-active" : ""}`}
          data-status={tab.status}
        >
          <button
            type="button"
            role="tab"
            aria-selected={tab.slot === active}
            className="console-tab__button"
            onClick={() => onSelect(tab.slot)}
            title={tab.target}
          >
            <span className={`console-dot console-dot--${statusLabel[tab.status]}`} aria-hidden="true" />
            <span className="console-tab__title">{labelFor(tab)}</span>
            {tab.runs > 0 ? <span className="console-tab__runs">×{tab.runs}</span> : null}
          </button>
          <button
            type="button"
            className="console-tab__close"
            aria-label={t("actions.tabs.close")}
            onClick={() => onClose(tab.slot)}
          >
            ×
          </button>
        </div>
      ))}
      {tabs.length > 0 ? (
        <button
          type="button"
          className="console-tab__action"
          onClick={() => active !== null && onRun(active)}
          disabled={active === null}
          title={t("actions.toolbar.run")}
        >
          ▷ {t("actions.toolbar.run")}
        </button>
      ) : null}
    </div>
  );
}
