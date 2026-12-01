import { useEffect, useMemo, useState } from "react";
import { KEYPAD_LAYOUT } from "../../lib/layout";
import { useAppState } from "../../lib/store";
import { useI18n } from "../../lib/i18n";
import { keySlot } from "../keys/stage/types";
import { Button, EmptyState, PageHeader } from "../../components/primitives";
import {
  attachConsole,
  clearSlot,
  closeSlot,
  detachConsole,
  killSlot,
  runSlot,
  selectTab,
  sendInput,
  setFollow,
  useConsole,
} from "../../lib/console-store";
import { ConsoleTabs } from "./ConsoleTabs";
import { TerminalView } from "./TerminalView";
import { ConsoleInputBar } from "./ConsoleInputBar";
import type { ConsoleTab } from "../../lib/types";

const KEY_BY_SLOT = new Map<number, number>(
  KEYPAD_LAYOUT.keys.map((entry) => [keySlot(entry), entry.key_id]),
);

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

export function ActionsPage() {
  const { t } = useI18n();
  const state = useAppState();
  const consoleState = useConsole();
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    void attachConsole();
    return () => {
      void detachConsole();
    };
  }, []);

  const scriptSlots = useMemo(() => {
    const map = state.keys.slot_by_key_id ?? {};
    return state.keys.configs
      .map((config, keyId) => {
        const entry = KEYPAD_LAYOUT.keys[keyId];
        return {
          config,
          keyId,
          slot: map[String(keyId)] ?? (entry ? keySlot(entry) : keyId),
        };
      })
      .filter(
        (item) =>
          item.config.route === "host" &&
          item.config.action.kind === "script" &&
          item.config.action.target.trim() !== "",
      );
  }, [state.keys.configs, state.keys.slot_by_key_id]);

  const tabs = consoleState.tabs;
  const active = consoleState.active ?? tabs[0]?.slot ?? null;
  const activeTab = tabs.find((tab) => tab.slot === active) ?? null;

  const labelFor = (tab: ConsoleTab) => {
    const keyId = KEY_BY_SLOT.get(tab.slot);
    return `${keyId === undefined ? t("actions.tab.slot") + tab.slot : `KEY${keyId}`} · ${tab.title}`;
  };

  const guarded = async (action: () => Promise<unknown>) => {
    setNotice(null);
    try {
      await action();
    } catch (error) {
      setNotice(errorText(error));
    }
  };

  const anyRunning = tabs.some((tab) => tab.status === "running");
  const killAll = async () => {
    await Promise.allSettled(
      tabs.filter((tab) => tab.status === "running").map((tab) => killSlot(tab.slot)),
    );
  };

  // Ctrl+L 清空、Ctrl+W 关闭当前 tab（P2g-4）。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!event.ctrlKey || event.altKey || event.metaKey) return;
      const key = event.key.toLowerCase();
      if (key === "l" && active !== null) {
        event.preventDefault();
        void clearSlot(active);
      } else if (key === "w" && active !== null) {
        event.preventDefault();
        void closeSlot(active);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [active]);

  return (
    <div className="page page--actions">
      <PageHeader
        title={t("actions.title")}
        subtitle={t("actions.subtitle")}
        badge={
          tabs.some((tab) => tab.status === "running") ? (
            <span className="tag tag--ok">
              {t("actions.runningCount", {
                count: tabs.filter((tab) => tab.status === "running").length,
              })}
            </span>
          ) : null
        }
        actions={
          <>
            <Button
              variant="secondary"
              size="sm"
              icon="terminal"
              onClick={() => void guarded(async () => selectTab(active ?? scriptSlots[0]?.slot ?? 0))}
              disabled={tabs.length === 0}
            >
              {t("actions.toolbar.focus")}
            </Button>
            <Button
              variant="danger"
              size="sm"
              icon="x"
              onClick={() => void guarded(killAll)}
              disabled={!anyRunning}
              title={t("actions.toolbar.killAll")}
            >
              {t("actions.toolbar.killAll")}
            </Button>
          </>
        }
      />

      <div className="page-body page-body--actions">
        {notice ? (
          <div className="banner banner--danger" role="alert">
            <span>{notice}</span>
          </div>
        ) : null}

        {tabs.length === 0 ? (
          <EmptyState
            icon="terminal"
            title={t("actions.empty.title")}
            text={scriptSlots.length > 0 ? t("actions.empty.text") : t("actions.empty.noScripts")}
            actions={
              scriptSlots.length > 0 ? (
                <div className="row" style={{ gap: 8, flexWrap: "wrap" }}>
                  {scriptSlots.map((item) => (
                    <Button
                      key={item.slot}
                      variant="secondary"
                      size="sm"
                      icon="play"
                      onClick={() =>
                        void guarded(async () => {
                          await runSlot(item.slot);
                          await selectTab(item.slot);
                        })
                      }
                    >
                      {`KEY${item.keyId} · ${
                        item.config.action.name ||
                        item.config.action.target.split(/[\\/]/).pop() ||
                        t("actions.empty.script")
                      }`}
                    </Button>
                  ))}
                </div>
              ) : undefined
            }
          />
        ) : (
          <div className="console-shell">
            <ConsoleTabs
              tabs={tabs}
              active={active}
              labelFor={labelFor}
              onSelect={(slot) => void guarded(() => selectTab(slot))}
              onClose={(slot) => void guarded(() => closeSlot(slot))}
              onRun={(slot) => void guarded(async () => {
                await runSlot(slot);
                await selectTab(slot);
              })}
            />
            <TerminalView
              key={active ?? "none"}
              lines={active === null ? [] : consoleState.lines[active] ?? []}
              follow={consoleState.follow}
              onFollowChange={setFollow}
              emptyHint={t("actions.terminal.empty")}
            />
            <ConsoleInputBar
              tab={activeTab}
              follow={consoleState.follow}
              onFollowChange={setFollow}
              onSend={(text) => (active === null ? Promise.resolve() : sendInput(active, text))}
              onKill={() => void guarded(() => (active === null ? Promise.resolve() : killSlot(active)))}
              onClear={() => void guarded(() => (active === null ? Promise.resolve() : clearSlot(active)))}
            />
          </div>
        )}
      </div>
    </div>
  );
}
