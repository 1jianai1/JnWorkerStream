import type { KeyDisplay } from "../../../lib/keypad";
import type { KeyLayoutEntry } from "./types";
import { useI18n } from "../../../lib/i18n";

const AXIS_ICON: Record<string, string> = {
  press: "⏺",
  cw: "↻",
  ccw: "↺",
};

export function EncoderIsland({
  entries,
  displays,
  selected,
  liveSlots = [],
  dimmedKeyIds = [],
  onSelect,
  describeKey,
}: {
  entries: KeyLayoutEntry[];
  displays: KeyDisplay[];
  selected: number | null;
  liveSlots?: number[];
  dimmedKeyIds?: number[];
  onSelect: (keyId: number | null) => void;
  describeKey: (keyId: number) => string;
}) {
  const { t, locale } = useI18n();
  if (entries.length === 0) return null;

  return (
    <div className="encoder-island" role="group" aria-label={t("keys.stage.encoder")}>
      <div className="encoder-island__knob" aria-hidden="true">
        <span className="encoder-island__ring" />
        <span className="encoder-island__notch" />
      </div>
      <ol className="encoder-island__list">
        {entries.map((entry) => {
          const display = displays[entry.key_id];
          const active = selected === entry.key_id;
          const live = liveSlots.includes(display?.slot ?? entry.slot ?? entry.key_id);
          const dimmed = dimmedKeyIds.length > 0 && !dimmedKeyIds.includes(entry.key_id);
          return (
            <li key={entry.key_id}>
              <button
                type="button"
                className={`encoder-event${active ? " is-selected" : ""}${live ? " is-live" : ""}${dimmed ? " is-dimmed" : ""}`}
                aria-pressed={active}
                aria-label={describeKey(entry.key_id)}
                data-key-id={entry.key_id}
                data-testid={`key-K${entry.key_id}`}
                onClick={() => onSelect(entry.key_id)}
              >
                <span className="encoder-event__axis" aria-hidden="true">{AXIS_ICON[entry.axis ?? "press"]}</span>
                <span className="encoder-event__body">
                  <span className="encoder-event__label">{display?.label ?? t("keys.display.category.none")}</span>
                  <span className="encoder-event__meta">
                    {display?.sublabel || (locale === "zh-CN" ? entry.label_zh : entry.label_en)}
                  </span>
                </span>
                {display?.badges.includes("refMissing") ? <span className="encoder-event__badge encoder-event__badge--danger" /> : null}
                {!display?.badges.includes("refMissing") && display?.badges.includes("dirty") ? <span className="encoder-event__badge encoder-event__badge--dirty" /> : null}
              </button>
            </li>
          );
        })}
      </ol>
    </div>
  );
}
