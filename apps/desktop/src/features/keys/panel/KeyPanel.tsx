import { useLayoutEffect, useRef, useState } from "react";
import { useI18n } from "../../../lib/i18n";
import { configKeyLabel } from "../../../lib/key-labels";
import type { DeviceSlot, KeyConfig, KeyRoute, KeyTrigger } from "../../../lib/types";
import { deviceMatchesConfig, isConfigured, validateKeyConfig } from "../../../lib/keypad";
import { triggerAvailable } from "../../../lib/status";
import { Banner, Button, Field, Segmented } from "../../../components/primitives";
import { Icon, type IconName } from "../../../components/Icon";
import { MacroEditor } from "./MacroEditor";
import { ActionForm } from "./ActionForm";

const routeMeta: Array<{ value: KeyRoute; icon: IconName; titleKey: string; descKey: string }> = [
  { value: "none", icon: "x", titleKey: "keys.panel.route.none", descKey: "keys.panel.route.noneDesc" },
  { value: "devicePassthrough", icon: "arrowRight", titleKey: "keys.panel.route.devicePassthrough", descKey: "keys.panel.route.devicePassthroughDesc" },
  { value: "deviceMacro", icon: "keyboard", titleKey: "keys.panel.route.deviceMacro", descKey: "keys.panel.route.deviceMacroDesc" },
  { value: "host", icon: "monitor", titleKey: "keys.panel.route.host", descKey: "keys.panel.route.hostDesc" },
];

export function KeyPanel({
  keyId,
  slot,
  deviceKey,
  device,
  config,
  saved,
  online,
  writable,
  pendingPush,
  saving,
  onChange,
  onRoute,
  onCapture,
  onCaptureStep,
  onAddMacroStep,
  onRecordSequence,
  onApply,
  onTest,
  onDiscard,
}: {
  keyId: number;
  slot: number;
  /** 本地布局期望的固件键名（`KEY0`..`KEY16` / EC11）。 */
  deviceKey?: string;
  device?: DeviceSlot;
  config: KeyConfig;
  saved: KeyConfig;
  online: boolean;
  /** 链路在线且 MTU 足够；不足时禁止应用（不写本地 profile）。 */
  writable: boolean;
  pendingPush: number;
  saving: boolean;
  onChange: (patch: Partial<KeyConfig>) => void;
  onRoute: (route: KeyRoute) => void;
  onCapture: () => void;
  onCaptureStep: (stepId: string) => void;
  onAddMacroStep: () => void;
  onRecordSequence: () => void;
  onApply: () => void;
  onTest: () => void;
  onDiscard: () => void;
}) {
  const { t } = useI18n();
  const validation = validateKeyConfig(config);
  const target = validation.target;
  const dirty = JSON.stringify(config) !== JSON.stringify(saved);
  const locked = device?.present === true && device.mode === 3;
  const deviceMismatch = Boolean(device?.present) && !locked && !deviceMatchesConfig(device, config, slot);
  const dirtyFields = [config.route, config.usage, JSON.stringify(config.macro), JSON.stringify(config.action), config.trigger]
    .filter((value, index) => {
      const savedValues = [saved.route, saved.usage, JSON.stringify(saved.macro), JSON.stringify(saved.action), saved.trigger];
      return value !== savedValues[index];
    }).length;

  const targetLabel = t(`keys.panel.headerTarget.${target}`);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [canScroll, setCanScroll] = useState(false);
  const [atBottom, setAtBottom] = useState(true);

  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    setCanScroll(element.scrollHeight > element.clientHeight + 4);
    setAtBottom(element.scrollHeight - (element.scrollTop + element.clientHeight) < 8);
  }, [config, online, pendingPush, targetLabel, device]);

  const triggerOptions: Array<{ value: KeyTrigger; label: string; disabled?: boolean }> = [
    { value: "press", label: t("keys.panel.trigger.press") },
    { value: "pressRelease", label: t("keys.panel.trigger.pressRelease") },
  ];

  const deviceModeKey = ["none", "hid", "host", "local"][device?.mode ?? -1] ?? "unknown";
  const deviceModeLabel = device?.present
    ? t(`keys.panel.device.mode.${deviceModeKey}`)
    : t("keys.panel.device.unknown");

  return (
    <div className="key-panel" data-testid="key-panel">
      <header className="key-panel__header">
        <div className="stack" style={{ gap: 2 }}>
          <div className="row" style={{ gap: 8 }}>
            <h2 className="key-panel__title">K{keyId}</h2>
            {deviceKey ? <span className="tag mono">{deviceKey}</span> : null}
            <span className="tag">{t("keys.panel.slotTag", { slot })}</span>
          </div>
          <span className="field__hint">
            {locked
              ? t("keys.panel.local.readOnly")
              : isConfigured(config)
                ? t(`keys.panel.route.${config.route}`)
                : t("keys.display.category.none")}
          </span>
        </div>
        <span className={`tag ${locked ? "tag--info" : target === "host" ? "" : "tag--info"}`}>
          {locked ? t("keys.panel.local.badge") : targetLabel}
        </span>
      </header>

      <div className="key-panel__scroll-wrap">
        <div
          className="key-panel__scroll"
          ref={scrollRef}
          onScroll={(event) => {
            const element = event.currentTarget;
            setAtBottom(element.scrollHeight - (element.scrollTop + element.clientHeight) < 8);
          }}
        >
        {device?.present ? (
          <section className="panel-section">
            <h3 className="panel-section__title">{t("keys.panel.device.title")}</h3>
            <dl className="key-facts">
              <div><dt>{t("keys.panel.device.keymap")}</dt><dd className={`mono${deviceKey && device.name !== deviceKey ? " text-danger" : ""}`}>{device.name}</dd></div>
              <div><dt>{t("keys.panel.device.mode")}</dt><dd className="mono">{deviceModeLabel}</dd></div>
              <div><dt>{t("keys.panel.device.trigger")}</dt><dd className="mono">0x{device.trigger.toString(16).padStart(2, "0")}</dd></div>
              <div><dt>{t("keys.panel.device.steps")}</dt><dd className="mono tabular">{device.step_count}</dd></div>
              <div><dt>{t("keys.panel.device.actionId")}</dt><dd className="mono tabular">{device.action_id}</dd></div>
            </dl>
            {device.mode === 2 ? (
              <p className="field__hint">{t("keys.panel.device.needsHostHint")}</p>
            ) : null}
          </section>
        ) : (
          <p className="field__hint">{t("keys.panel.device.notPulled")}</p>
        )}

        {dirty || deviceMismatch ? (
          <section className="panel-section">
            <h3 className="panel-section__title">{t("keys.panel.diff.title")}</h3>
            <p className="field__hint">
              {t("keys.panel.diff.text", {
                local: t(`keys.panel.route.${config.route}`),
                device: device?.present ? deviceModeLabel : t("keys.panel.device.unknown"),
              })}
            </p>
            <div className="row row--wrap">
              {dirty ? <span className="tag tag--warning">{t("keys.panel.diff.dirty")}</span> : null}
              {deviceMismatch ? <span className="tag tag--warning">{t("keys.panel.diff.mismatch")}</span> : null}
              <Button variant="ghost" size="sm" onClick={onDiscard} disabled={!dirty}>
                {t("common.discard")}
              </Button>
            </div>
          </section>
        ) : null}

        {locked ? (
          <Banner
            tone="info"
            title={t("keys.panel.local.title")}
          >
            {t("keys.panel.local.text")}
          </Banner>
        ) : (
          <>
            <section className="panel-section">
              <h3 className="panel-section__title">{t("keys.panel.route.title")}</h3>
              <div className="route-options" role="radiogroup" aria-label={t("keys.panel.route.title")}>
                {routeMeta.map((meta) => (
                  <button
                    key={meta.value}
                    type="button"
                    role="radio"
                    aria-checked={config.route === meta.value}
                    className={`route-option${config.route === meta.value ? " is-selected" : ""}`}
                    onClick={() => onRoute(meta.value)}
                  >
                    <span className="route-option__icon"><Icon name={meta.icon} size={16} /></span>
                    <span className="route-option__body">
                      <span className="route-option__title">{t(meta.titleKey)}</span>
                      <span className="route-option__desc">{t(meta.descKey)}</span>
                    </span>
                  </button>
                ))}
              </div>
              <p className="field__hint">{t("keys.panel.route.managedHint")}</p>
            </section>

            {validation.code === "conflict" ? <Banner tone="danger" title={t("keys.panel.hints.conflictHostMacro")} /> : null}
            {validation.code === "overLimit" ? <Banner tone="danger" title={t("keys.panel.hints.overLimit")} /> : null}
            {validation.code === "stepLimit" ? <Banner tone="danger" title={t("keys.panel.hints.stepLimit")} /> : null}
            {validation.code === "stepRequired" ? <Banner tone="warning" title={t("keys.panel.hints.stepRequired")} /> : null}
            {validation.code === "usageRequired" ? <Banner tone="warning" title={t("keys.panel.hints.usageRequired")} /> : null}
            {validation.code === "targetRequired" ? <Banner tone="warning" title={t("keys.panel.action.targetRequired")} /> : null}

            {config.route === "none" ? (
              <p className="field__hint">{t("keys.panel.route.noneHint")}</p>
            ) : (
              <section className="panel-section">
                <h3 className="panel-section__title">{t("keys.panel.content.title")}</h3>
                {config.route === "devicePassthrough" ? (
                  <div className="stack">
                    <Field label={t("keys.panel.passthrough.outputKey")}>
                      <button type="button" className="key-binding" onClick={onCapture}>
                        <span className="key-binding__icon"><Icon name="keyboard" size={16} /></span>
                        <span className="key-binding__value">
                          {configKeyLabel(config) || t("keys.panel.passthrough.pressKey")}
                        </span>
                        <span className="key-binding__action">{t("keys.panel.passthrough.capture")}</span>
                      </button>
                    </Field>
                    <div className="key-binding__meta mono">
                      <span>usage {config.usage || "—"}</span>
                      <span>modifier {config.modifier === "none" ? "0x00" : config.modifier || "0x00"}</span>
                    </div>
                    <p className="field__hint">{t("keys.panel.passthrough.hint")}</p>
                  </div>
                ) : null}

                {config.route === "deviceMacro" ? (
                  <MacroEditor
                    macro={config.macro}
                    onChange={(macro) => onChange({ macro })}
                    onCaptureStep={onCaptureStep}
                    onAddStep={onAddMacroStep}
                    onRecordSequence={onRecordSequence}
                  />
                ) : null}

                {config.route === "host" ? (
                  <ActionForm
                    action={config.action}
                    onChange={(action) => onChange({ action })}
                    showErrors={config.action.target.trim() === ""}
                  />
                ) : null}
              </section>
            )}

            <section className="panel-section">
              <h3 className="panel-section__title">{t("keys.panel.trigger.title")}</h3>
              <Segmented
                ariaLabel={t("keys.panel.trigger.title")}
                value={config.trigger}
                options={triggerOptions.map((option) => ({
                  ...option,
                  disabled: !triggerAvailable(config.route) && option.value === "pressRelease",
                }))}
                onChange={(trigger) => onChange({ trigger })}
              />
              <p className="field__hint">
                {triggerAvailable(config.route) ? t("keys.panel.trigger.hint") : t("keys.panel.trigger.deviceOnly")}
              </p>
            </section>

            {dirty ? (
              <p className="field__hint">{t("keys.panel.hints.unsaved", { key: `K${keyId}`, count: Math.max(1, dirtyFields) })}</p>
            ) : null}
          </>
        )}
        </div>
      </div>
      {canScroll && !atBottom ? (
        <button
          type="button"
          className="key-panel__more"
          onClick={() => scrollRef.current?.scrollBy({ top: 180, behavior: "smooth" })}
        >
          {t("common.scrollMore")}
          <Icon name="chevronDown" size={13} />
        </button>
      ) : null}

      <footer className="key-panel__footer">
        <div className="row row--between row--wrap">
          <span className="field__hint">
            {locked
              ? t("keys.panel.local.readOnly")
              : !online
                ? t("keys.panel.footer.offline")
                : !writable
                  ? t("keys.panel.footer.mtuLow")
                  : t("keys.panel.footer.target", { target: targetLabel })}
          </span>
          <span className={`tag ${dirty || pendingPush > 0 ? "tag--warning" : ""}`}>
            {dirty
              ? t("keys.panel.footer.dirty", { count: Math.max(1, dirtyFields) })
              : pendingPush > 0
                ? t("keys.panel.footer.pending", { count: pendingPush })
                : t("keys.panel.footer.clean")}
          </span>
        </div>
        <div className="row key-panel__actions">
          <Button variant="ghost" size="sm" onClick={onDiscard} disabled={!dirty}>
            {t("common.discard")}
          </Button>
          <span className="grow" />
          <Button variant="secondary" icon="play" onClick={onTest} data-testid="key-test">
            {t("keys.panel.footer.test")}
          </Button>
          <Button
            variant={writable ? "primary" : "secondary"}
            icon="check"
            loading={saving}
            disabled={!validation.ok || saving || locked || !writable}
            onClick={onApply}
            data-testid="key-apply"
          >
            {writable
              ? t("keys.panel.footer.apply")
              : online
                ? t("keys.panel.footer.mtuLowApply")
                : t("keys.panel.footer.offlineApply")}
          </Button>
        </div>
      </footer>
    </div>
  );
}
