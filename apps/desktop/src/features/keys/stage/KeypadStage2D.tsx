import { useRef } from "react";
import { useI18n } from "../../../lib/i18n";
import type { KeyDisplay } from "../../../lib/keypad";
import { EncoderIsland } from "./EncoderIsland";
import type { KeyLayoutEntry, KeypadStageProps } from "./types";
import { edgeKey, encoderKeys, keyLabel, keyRect, neighborKey, physicalKeys } from "./types";

const MARGIN = 34;
/** 一个 1u 单元的边长（SVG 单位）。 */
const CELL = 148;
/** 键帽之间露出的缝隙。 */
const GAP = 18;
const BASE_MARGIN = 14;

function truncate(text: string, max: number): string {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, max - 1).join("")}…` : text;
}

function badgeOf(display: KeyDisplay | undefined): "refMissing" | "conflict" | "mismatch" | "dirty" | null {
  const badges = display?.badges ?? [];
  if (badges.includes("refMissing")) return "refMissing";
  if (badges.includes("conflict")) return "conflict";
  if (badges.includes("mismatch")) return "mismatch";
  if (badges.includes("dirty")) return "dirty";
  return null;
}

export function KeypadStage2D({
  layout,
  displays,
  selected,
  onSelect,
  describeKey,
  liveSlots = [],
  dimmedKeyIds = [],
}: KeypadStageProps) {
  const { locale, t } = useI18n();
  const containerRef = useRef<HTMLDivElement | null>(null);
  const keys = physicalKeys(layout);
  const encoders = encoderKeys(layout);

  const focusKey = (keyId: number) => {
    const element = containerRef.current?.querySelector<HTMLElement>(`[data-key-id="${keyId}"]`);
    element?.focus();
  };

  const handleKeyDown = (event: React.KeyboardEvent<SVGGElement>, keyId: number) => {
    const map = {
      ArrowLeft: "left",
      ArrowRight: "right",
      ArrowUp: "up",
      ArrowDown: "down",
    } as const;
    if (event.key === "Escape") {
      event.preventDefault();
      onSelect(null);
      return;
    }
    if (event.key === "Home" || event.key === "End") {
      event.preventDefault();
      const target = edgeKey(layout, keyId, event.key === "Home" ? "start" : "end");
      if (target !== null) {
        onSelect(target);
        focusKey(target);
      }
      return;
    }
    const direction = map[event.key as keyof typeof map];
    if (!direction) return;
    event.preventDefault();
    const next = neighborKey(layout, keyId, direction);
    if (next !== null) {
      onSelect(next);
      focusKey(next);
    }
  };

  const rectOf = (entry: KeyLayoutEntry) => keyRect(entry, CELL, GAP, MARGIN);
  const boardWidth = layout.grid.cols * CELL;
  const boardHeight = layout.grid.rows * CELL;

  return (
    <div className="keypad-stage keypad-stage--2d" ref={containerRef}>
      <div className="keypad-stage__board">
        <svg
          className="keypad-svg"
          viewBox={`0 0 ${MARGIN * 2 + boardWidth} ${MARGIN * 2 + boardHeight}`}
          role="group"
          aria-label="keypad"
        >
          <rect
            x={MARGIN - BASE_MARGIN}
            y={MARGIN - BASE_MARGIN}
            width={boardWidth + BASE_MARGIN * 2}
            height={boardHeight + BASE_MARGIN * 2}
            rx={14}
            className="keypad-base"
          />
          {keys.map((entry) => {
            const display = displays[entry.key_id];
            const { x, y, w, h } = rectOf(entry);
            const isSelected = selected === entry.key_id;
            const live = liveSlots.includes(display?.slot ?? entry.slot ?? entry.key_id);
            const badge = badgeOf(display);
            const dimmed = dimmedKeyIds.length > 0 && !dimmedKeyIds.includes(entry.key_id);
            const showDot = display
              && (display.category === "action" || display.category === "local");
            const semantic = truncate(display?.label ?? t("keys.display.category.none"), entry.w === 2 ? 10 : 7);
            const sub = display?.sublabel ? truncate(display.sublabel, entry.w === 2 ? 16 : 10) : "";
            const semanticY = sub ? y + h / 2 + 2 : y + h / 2 + 10;
            return (
              <g
                key={entry.key_id}
                className={`keycap-group${isSelected ? " is-selected" : ""}${live ? " is-live" : ""}${dimmed ? " is-dimmed" : ""}`}
                tabIndex={0}
                role="button"
                aria-pressed={isSelected}
                aria-label={describeKey(entry.key_id)}
                data-key-id={entry.key_id}
                data-testid={`key-K${entry.key_id}`}
                onClick={() => onSelect(entry.key_id)}
                onKeyDown={(event) => handleKeyDown(event, entry.key_id)}
              >
                <rect x={x} y={y} width={w} height={h} rx={8} className="keycap" />
                <rect x={x} y={y} width={w} height={h} rx={8} className="keycap-edge" aria-hidden="true" />
                {isSelected ? (
                  <rect x={x + 2} y={y + 2} width={w - 4} height={h - 4} rx={6} className="keycap-selected" aria-hidden="true" />
                ) : null}
                <text x={x + 14} y={y + 20} textAnchor="start" className="keycap-silkscreen">
                  {truncate(keyLabel(layout, entry.key_id, locale), 10)}
                </text>
                <text x={x + w / 2} y={semanticY} textAnchor="middle" className="keycap-label keycap-label--semantic">
                  {semantic}
                </text>
                {sub ? (
                  <text x={x + w / 2} y={y + h - 18} textAnchor="middle" className="keycap-sublabel">
                    {sub}
                  </text>
                ) : null}
                {showDot ? (
                  <circle
                    cx={x + w - 15}
                    cy={y + h - 15}
                    r={4}
                    className={`keycap-dot keycap-dot--${display.category}`}
                    aria-hidden="true"
                  />
                ) : null}
                {badge === "refMissing" || badge === "conflict" ? (
                  <path
                    d={`M ${x + w - 20} ${y + 12} l 9 16 h -18 z`}
                    className="keycap-conflict"
                    aria-hidden="true"
                  />
                ) : null}
                {badge === "mismatch" ? (
                  <path
                    d={`M ${x + w - 20} ${y + 12} l 9 16 h -18 z`}
                    className="keycap-mismatch"
                    aria-hidden="true"
                  />
                ) : null}
                {badge === "dirty" ? (
                  <circle cx={x + w - 14} cy={y + 14} r={3.5} className="keycap-dirty" aria-hidden="true" />
                ) : null}
              </g>
            );
          })}
        </svg>
        <EncoderIsland
          entries={encoders}
          displays={displays}
          selected={selected}
          liveSlots={liveSlots}
          dimmedKeyIds={dimmedKeyIds}
          onSelect={onSelect}
          describeKey={describeKey}
        />
      </div>
    </div>
  );
}
