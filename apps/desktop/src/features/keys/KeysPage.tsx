import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { KEYPAD_LAYOUT } from "../../lib/layout";
import { useAppState } from "../../lib/store";
import { backend, runtime } from "../../lib/ipc";
import { useI18n } from "../../lib/i18n";
import { useToast } from "../../lib/toast";
import { Banner, Button, Card, EmptyState, IconButton, PageHeader, Segmented } from "../../components/primitives";
import { KeyPanel } from "./panel/KeyPanel";
import { KeyCaptureDialog } from "./KeyCaptureDialog";
import { formatModifierMask, formatUsage, type CapturedCombo } from "../../lib/key-capture";
import { SplitHandle, useResizablePanel } from "../../components/ResizablePanel";
import { KeypadStage2D } from "./stage/KeypadStage2D";
import { KeypadStage3D } from "./stage/KeypadStage3D";
import { keyLabel, keySlot, type KeyLayout } from "./stage/types";
import { keymapMismatches } from "../../lib/device-slots";
import {
  deriveKeyDisplay,
  emptyKeyConfig,
  validateKeyConfig,
  type KeyCategory,
  type KeyDisplay,
} from "../../lib/keypad";
import type { KeyConfig, KeyRoute } from "../../lib/types";

const layout: KeyLayout = KEYPAD_LAYOUT;

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

function webgl2Available(): boolean {
  try {
    const canvas = document.createElement("canvas");
    return Boolean(canvas.getContext("webgl2"));
  } catch {
    return false;
  }
}

function isEditable(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.isContentEditable;
}

type CaptureTarget =
  | { type: "passthrough" }
  | { type: "macroStep"; stepId: string }
  | { type: "sequence" };

type Filter = "all" | KeyCategory | "mismatch" | "refMissing";

const FILTERS: Filter[] = ["all", "none", "passthrough", "macro", "action", "local", "mismatch", "refMissing"];

export function KeysPage() {
  const state = useAppState();
  const { t, locale } = useI18n();
  const { push } = useToast();
  const saved = state.keys.configs;
  const [drafts, setDrafts] = useState<KeyConfig[]>(() => saved.map((config) => clone(config)));
  const savedRef = useRef(saved);
  const [selected, setSelected] = useState<number | null>(null);
  const [saving, setSaving] = useState(false);
  const [captureTarget, setCaptureTarget] = useState<CaptureTarget | null>(null);
  const [force2d, setForce2d] = useState(false);
  const [switchedTo2d, setSwitchedTo2d] = useState(false);
  const [stageNonce, setStageNonce] = useState(0);
  const [filter, setFilter] = useState<Filter>("all");
  const [view, setView] = useState<"draft" | "device">("draft");
  const [liveSlot, setLiveSlot] = useState<number | null>(null);
  const liveTimer = useRef<number | undefined>(undefined);
  const undoRef = useRef<Array<{ keyId: number; config: KeyConfig }>>([]);

  const panel = useResizablePanel({
    storageKey: "keyPanel",
    initial: () => (window.innerWidth >= 1600 ? 440 : 400),
    min: 340,
    max: 460,
    edge: "left",
    label: t("layout.resizeKeyPanel"),
  });

  // profile 异步加载/设备同步后把草稿对齐到已保存配置。
  // 正在编辑但尚未应用（脏）的槽保持草稿，避免自动同步把用户输入冲掉。
  useEffect(() => {
    setDrafts((current) => saved.map((config, index) => {
      const previous = savedRef.current[index];
      const dirty = JSON.stringify(current[index]) !== JSON.stringify(previous);
      return dirty ? current[index]! : clone(config);
    }));
    savedRef.current = saved;
  }, [saved]);

  useEffect(() => {
    const unsubscribe = backend.subscribeKeyEvent((event) => {
      if (!event.pressed) return;
      setLiveSlot(event.slot);
      if (liveTimer.current !== undefined) window.clearTimeout(liveTimer.current);
      liveTimer.current = window.setTimeout(() => setLiveSlot(null), 180);
    });
    return () => {
      unsubscribe();
      if (liveTimer.current !== undefined) window.clearTimeout(liveTimer.current);
    };
  }, []);

  const selectedEntry = selected !== null ? layout.keys[selected] : undefined;
  const slotFor = useCallback((keyId: number) => (
    state.keys.slot_by_key_id?.[String(keyId)]
      ?? (layout.keys[keyId] ? keySlot(layout.keys[keyId]) : keyId)
  ), [state.keys.slot_by_key_id]);
  const selectedSlot = selected !== null ? slotFor(selected) : null;
  const selectedDraft = selected !== null ? drafts[selected] : undefined;
  const selectedSaved = selected !== null ? (saved[selected] ?? emptyKeyConfig()) : undefined;
  const selectedDevice = selectedSlot !== null ? state.keys.device?.slots?.[selectedSlot] : undefined;

  const dirtyCount = useMemo(
    () => drafts.reduce((count, draft, index) => (JSON.stringify(draft) !== JSON.stringify(saved[index]) ? count + 1 : count), 0),
    [drafts, saved],
  );

  const calibrated = state.keys.profile?.calibrated ?? true;
  const displayMode = state.settings.ui.keypad.display ?? "compact";

  // 设备回读的 KEYMAP 名字必须与本地 layout 的 device_key 一致，否则一定是映射错了。
  const namesKnown = state.keys.device?.names_known ?? false;
  const keymapIssues = useMemo(
    () => keymapMismatches(
      layout.keys,
      state.keys.device?.slots,
      namesKnown,
    ),
    [state.keys.device, namesKnown],
  );

  const displays: KeyDisplay[] = useMemo(
    () => drafts.map((draft, keyId) => {
      const slot = slotFor(keyId);
      const display = deriveKeyDisplay(
        {
          keyId,
          slot,
          device: state.keys.device?.slots?.[slot],
          saved: saved[keyId],
          draft,
          online: state.keys.device_online,
          calibrated,
          view,
        },
        t,
      );
      return displayMode === "detailed"
        ? { ...display, sublabel: `${display.sublabel ? `${display.sublabel} · ` : ""}slot ${slot}` }
        : display;
    }),
    [drafts, saved, state.keys.device, state.keys.device_online, calibrated, view, displayMode, t, slotFor],
  );

  const dimmed = useMemo(() => {
    if (filter === "all") return [];
    return displays
      .filter((display) => {
        if (filter === "mismatch") return display.badges.includes("mismatch");
        if (filter === "refMissing") return display.badges.includes("refMissing");
        return display.category === filter;
      })
      .map((display) => display.keyId);
  }, [displays, filter]);

  const urlRenderer = runtime.rendererOverride === "2d" || runtime.rendererOverride === "3d" ? runtime.rendererOverride : null;
  const configuredRenderer = urlRenderer ?? state.settings.ui.keypad.renderer;
  const resolvedRenderer = configuredRenderer === "auto"
    ? (webgl2Available() && !force2d ? "3d" : "2d")
    : force2d ? "2d" : configuredRenderer;

  const pushUndo = (keyId: number) => {
    const config = drafts[keyId];
    if (!config) return;
    undoRef.current = [...undoRef.current.slice(-49), { keyId, config: clone(config) }];
  };

  const patchKey = (patch: Partial<KeyConfig>) => {
    if (selected === null) return;
    pushUndo(selected);
    setDrafts((current) => current.map((config, index) => (index === selected ? { ...config, ...patch } : config)));
  };

  const changeRoute = (route: KeyRoute) => {
    if (selected === null) return;
    pushUndo(selected);
    setDrafts((current) => current.map((config, index) => (
      index === selected
        ? { ...config, route, trigger: route === "host" ? config.trigger : "press" }
        : config
    )));
  };

  const discardCurrent = () => {
    if (selected === null || !selectedSaved) return;
    setDrafts((current) => current.map((config, index) => (index === selected ? clone(selectedSaved) : config)));
  };

  const applyCurrent = async () => {
    if (selected === null || !selectedDraft || selectedSlot === null) return;
    const validation = validateKeyConfig(selectedDraft);
    if (!validation.ok) return;
    setSaving(true);
    try {
      const result = await backend.applyKey(selectedSlot, selected, selectedDraft);
      const target = t(`keys.panel.headerTarget.${result.target}`);
      if (result.error) {
        push({
          level: "danger",
          titleKey: "keys.toast.failedTitle",
          textKey: "keys.toast.failedText",
          params: { key: `K${selected}`, detail: result.error },
        });
      } else if (result.queued) {
        push({
          level: "info",
          titleKey: "keys.toast.queuedTitle",
          textKey: "keys.toast.queuedText",
          params: { key: `K${selected}` },
        });
      } else if (result.applied) {
        push({
          level: "success",
          titleKey: "keys.toast.appliedTitle",
          textKey: "keys.toast.appliedText",
          params: { key: `K${selected}`, target },
        });
      } else {
        push({
          level: "warning",
          titleKey: "keys.toast.savedLocalTitle",
          textKey: "keys.toast.savedLocalText",
          params: { key: `K${selected}` },
        });
      }
    } finally {
      setSaving(false);
    }
  };

  const testCurrent = () => {
    if (selected === null) return;
    push({ level: "info", titleKey: "keys.toast.testTitle", textKey: "keys.toast.testText", params: { key: `K${selected}` } });
  };

  const openPassthroughCapture = () => {
    if (selected === null) return;
    setCaptureTarget({ type: "passthrough" });
  };

  const openStepCapture = (stepId: string) => {
    if (selected === null) return;
    setCaptureTarget({ type: "macroStep", stepId });
  };

  const addMacroStep = () => {
    if (selected === null || !selectedDraft) return;
    const id = `s${Date.now()}-${selectedDraft.macro.length + 1}`;
    pushUndo(selected);
    setDrafts((current) => current.map((config, index) => (
      index === selected
        ? {
            ...config,
            macro: [...config.macro, { id, kind: "keys", keys: "", delayMs: 30, report: "keyboard" }],
          }
        : config
    )));
    setCaptureTarget({ type: "macroStep", stepId: id });
  };

  const openSequenceCapture = () => {
    if (selected === null) return;
    setCaptureTarget({ type: "sequence" });
  };

  const commitSingleCombo = (combo: CapturedCombo) => {
    if (!captureTarget || captureTarget.type === "sequence") return;
    if (captureTarget.type === "passthrough") {
      patchKey({
        usage: formatUsage(combo.usage),
        modifier: formatModifierMask(combo.modifier),
        captureLabel: combo.label,
      });
    } else {
      const macro = (selectedDraft?.macro ?? []).map((step) => (
        step.id === captureTarget.stepId
          ? { ...step, keys: combo.label, usage: combo.usage, modifier: combo.modifier }
          : step
      ));
      patchKey({ macro });
    }
    setCaptureTarget(null);
  };

  const commitSequence = (combos: CapturedCombo[]) => {
    if (!selectedDraft) return;
    const start = selectedDraft.macro.length;
    const steps = combos.map((combo, index) => ({
      id: `s${Date.now()}-${start + index}`,
      kind: "keys" as const,
      keys: combo.label,
      usage: combo.usage,
      modifier: combo.modifier,
      delayMs: 30,
      report: "keyboard" as const,
    }));
    patchKey({ macro: [...selectedDraft.macro, ...steps] });
    setCaptureTarget(null);
  };

  const undo = () => {
    const last = undoRef.current.pop();
    if (!last) return;
    setDrafts((current) => current.map((config, index) => (index === last.keyId ? last.config : config)));
    setSelected(last.keyId);
  };

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
        event.preventDefault();
        if (selected !== null && selectedDraft && validateKeyConfig(selectedDraft).ok && !saving) void applyCurrent();
        return;
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z" && !isEditable(event.target)) {
        event.preventDefault();
        undo();
        return;
      }
      if (event.key === "Escape" && !isEditable(event.target)) {
        setSelected(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const describeKey = (keyId: number) => {
    const display = displays[keyId];
    if (!display) return `K${keyId}`;
    const badgeText = display.badges
      .filter((badge) => badge === "dirty" || badge === "mismatch" || badge === "refMissing")
      .map((badge) => t(`keys.display.badge.${badge}`))
      .join(" ");
    return `${keyLabel(layout, keyId, locale)}, ${display.label}${badgeText ? `, ${badgeText}` : ""}`;
  };

  const changeRenderer = async (value: "auto" | "3d" | "2d") => {
    setForce2d(false);
    setSwitchedTo2d(false);
    setStageNonce((current) => current + 1);
    await backend.updateSettings({ ui: { keypad: { renderer: value } } });
  };

  const changeDisplayMode = async (value: "compact" | "detailed") => {
    await backend.updateSettings({ ui: { keypad: { display: value } } });
  };

  return (
    <div className="page page--keys">
      <PageHeader
        title={t("keys.title")}
        subtitle={t("keys.subtitle")}
        badge={dirtyCount > 0 ? (
          <span className="tag tag--warning" title={t("keys.panel.hints.unsavedAll")}>
            {t("keys.panel.footer.dirty", { count: dirtyCount })}
          </span>
        ) : null}
        actions={
          <>
            <span className="topbar-label">{t("keys.stage.display")}</span>
            <Segmented
              ariaLabel={t("keys.stage.display")}
              value={displayMode}
              options={[
                { value: "compact", label: t("keys.stage.compact") },
                { value: "detailed", label: t("keys.stage.detailed") },
              ]}
              onChange={(value) => void changeDisplayMode(value as "compact" | "detailed")}
            />
            <span className="topbar-label">{t("keys.stage.renderer")}</span>
            <Segmented
              ariaLabel={t("keys.stage.renderer")}
              value={configuredRenderer}
              options={[
                { value: "auto", label: t("keys.stage.auto") },
                { value: "3d", label: t("keys.stage.3d") },
                { value: "2d", label: t("keys.stage.2d") },
              ]}
              onChange={(value) => void changeRenderer(value)}
            />
            <Button variant="secondary" size="sm" icon="refresh" onClick={() => void backend.pullKeys()}>
              {t("keys.stage.pull")}
            </Button>
            <IconButton
              icon="rotate"
              label={t("keys.stage.resetView")}
              bordered
              onClick={() => setStageNonce((current) => current + 1)}
            />
          </>
        }
      />

      <div className="page-body page-body--keys">
        {!state.keys.device_online ? (
          <Banner tone="warning" title={t("keys.panel.hints.offline")} />
        ) : null}
        {!calibrated ? (
          <Banner
            tone="warning"
            title={t("keys.stage.uncalibratedTitle")}
            actions={(
              <Button variant="secondary" size="sm" onClick={() => void backend.confirmLayout()}>
                {t("keys.stage.confirmLayout")}
              </Button>
            )}
          >
            {t("keys.stage.uncalibratedText")}
          </Banner>
        ) : null}
        {state.keys.profile?.error ? (
          <Banner tone="danger" title={t("keys.stage.profileError")}>{state.keys.profile.error}</Banner>
        ) : null}
        {keymapIssues.length > 0 ? (
          <Banner tone="danger" title={t("keys.stage.keymapMismatchTitle")}>
            {t("keys.stage.keymapMismatchText", {
              count: keymapIssues.length,
              key: `KEY${keymapIssues[0]!.keyId}`,
              expected: keymapIssues[0]!.expected,
              actual: keymapIssues[0]!.actual,
              slot: keymapIssues[0]!.slot,
            })}
          </Banner>
        ) : null}
        {switchedTo2d ? <Banner tone="info" title={t("keys.stage.switched")} /> : null}

        <div className="keys-layout" style={panel.style}>
          <Card
            className="stage-card"
            title={t("keys.stage.title")}
            subtitle={t("keys.stage.hint")}
            actions={
              <div className="row" style={{ gap: 6, flexWrap: "wrap" }}>
                <Segmented
                  ariaLabel={t("keys.stage.view")}
                  value={view}
                  options={[
                    { value: "draft", label: t("keys.stage.viewDraft") },
                    { value: "device", label: t("keys.stage.viewDevice") },
                  ]}
                  onChange={(value) => setView(value as "draft" | "device")}
                />
                <span className="tag">{resolvedRenderer === "3d" ? "3D" : "2D"}</span>
              </div>
            }
            bodyClassName="stage-card__body"
            flush
          >
            <div className="stage-filters" role="group" aria-label={t("keys.stage.filter")}>
              {FILTERS.map((option) => (
                <button
                  key={option}
                  type="button"
                  className={`filter-chip${filter === option ? " is-active" : ""}`}
                  aria-pressed={filter === option}
                  onClick={() => setFilter(option)}
                >
                  {t(`keys.filter.${option}`)}
                </button>
              ))}
            </div>
            <div className="stage-frame" key={`${resolvedRenderer}-${stageNonce}`}>
              {resolvedRenderer === "3d" ? (
                <KeypadStage3D
                  layout={layout}
                  displays={displays}
                  selected={selected}
                  onSelect={setSelected}
                  describeKey={describeKey}
                  liveSlots={liveSlot === null ? [] : [liveSlot]}
                  dimmedKeyIds={dimmed}
                  onUnavailable={() => {
                    setForce2d(true);
                    setSwitchedTo2d(true);
                  }}
                />
              ) : (
                <KeypadStage2D
                  layout={layout}
                  displays={displays}
                  selected={selected}
                  onSelect={setSelected}
                  describeKey={describeKey}
                  liveSlots={liveSlot === null ? [] : [liveSlot]}
                  dimmedKeyIds={dimmed}
                />
              )}
            </div>
            <div className="stage-legend">
              <span className="legend-item"><span className="legend-swatch legend-swatch--passthrough" />{t("keys.display.category.passthrough")}</span>
              <span className="legend-item"><span className="legend-swatch legend-swatch--macro" />{t("keys.display.category.macro")}</span>
              <span className="legend-item"><span className="legend-swatch legend-swatch--host" />{t("keys.display.category.action")}</span>
              <span className="legend-item"><span className="legend-swatch legend-swatch--local" />{t("keys.display.category.local")}</span>
              <span className="legend-item"><span className="legend-swatch legend-swatch--none" />{t("keys.display.category.none")}</span>
              <span className="legend-spacer" />
              <span className={`muted mono${keymapIssues.length > 0 ? " text-danger" : ""}`}>
                {namesKnown
                  ? keymapIssues.length > 0
                    ? t("keys.stage.keymapMismatchShort", { count: keymapIssues.length })
                    : t("keys.stage.keymapOk")
                  : t("keys.stage.keymapUnknown")}
              </span>
              <span className="muted mono">· {t("keys.stage.liveHint")}</span>
            </div>
          </Card>

          <div className="resizable-panel key-panel-panel">
          {selected === null || !selectedDraft || !selectedSaved || selectedSlot === null ? (
            <Card className="key-panel key-panel--empty">
              <EmptyState icon="keyboard" title={t("keys.panel.emptyTitle")} text={t("keys.panel.emptyText")} />
            </Card>
          ) : (
            <KeyPanel
              keyId={selected}
              slot={selectedSlot}
              deviceKey={selectedEntry?.device_key}
              device={selectedDevice}
              config={selectedDraft}
              saved={selectedSaved}
              online={state.keys.device_online}
              writable={state.keys.device_online && (state.keys.device?.mtu_ok ?? true)}
              pendingPush={state.keys.pending_push}
              saving={saving}
              onChange={patchKey}
              onRoute={changeRoute}
              onCapture={openPassthroughCapture}
              onCaptureStep={openStepCapture}
              onAddMacroStep={addMacroStep}
              onRecordSequence={openSequenceCapture}
              onApply={() => void applyCurrent()}
              onTest={testCurrent}
              onDiscard={discardCurrent}
            />
          )}
            <SplitHandle edge="left" handleProps={panel.handleProps} />
          </div>
        </div>
      </div>

      {captureTarget ? (
        <KeyCaptureDialog
          mode={captureTarget.type === "sequence" ? "sequence" : "single"}
          onCancel={() => setCaptureTarget(null)}
          onSingle={commitSingleCombo}
          onSequence={commitSequence}
        />
      ) : null}

      <div className="sr-only" aria-live="polite">
        {selected === null ? "" : t("keys.panel.footer.target", { target: t(`keys.panel.headerTarget.${validateKeyConfig(selectedDraft ?? drafts[0]!).target}`) })}
      </div>
    </div>
  );
}
