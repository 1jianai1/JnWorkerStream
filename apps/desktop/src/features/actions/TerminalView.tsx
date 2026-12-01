import { useEffect, useRef, useState } from "react";
import { useI18n } from "../../lib/i18n";
import type { ConsoleLine } from "../../lib/types";

/** 默认只渲染最近 600 行；「加载更早」最多回到 2 000 行（与后端缓冲一致）。 */
const DEFAULT_WINDOW = 600;
const MAX_WINDOW = 2_000;
const STEP = 600;

export function TerminalView({
  lines,
  follow,
  onFollowChange,
  emptyHint,
}: {
  lines: ConsoleLine[];
  follow: boolean;
  onFollowChange: (follow: boolean) => void;
  emptyHint: string;
}) {
  const { t } = useI18n();
  const ref = useRef<HTMLDivElement>(null);
  const [limit, setLimit] = useState(DEFAULT_WINDOW);
  const visible = lines.length > limit ? lines.slice(lines.length - limit) : lines;
  const hasEarlier = lines.length > limit;

  useEffect(() => {
    if (!follow) return;
    const node = ref.current;
    if (!node) return;
    node.scrollTop = node.scrollHeight;
  }, [lines, follow]);

  return (
    <div
      className="console-terminal"
      ref={ref}
      role="log"
      aria-live="polite"
      onScroll={(event) => {
        const node = event.currentTarget;
        const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 24;
        if (atBottom !== follow) onFollowChange(atBottom);
      }}
    >
      {hasEarlier ? (
        <button
          type="button"
          className="console-terminal__earlier"
          onClick={() => setLimit((current) => Math.min(MAX_WINDOW, current + STEP))}
        >
          {t("actions.terminal.earlier")}
        </button>
      ) : null}
      {visible.length === 0 ? (
        <div className="console-terminal__empty">{emptyHint}</div>
      ) : (
        visible.map((line, index) => (
          <div
            key={`${line.seq}-${line.stream}-${index}`}
            className={`console-line console-line--${line.stream}`}
          >
            {line.text || "\u00a0"}
          </div>
        ))
      )}
    </div>
  );
}
