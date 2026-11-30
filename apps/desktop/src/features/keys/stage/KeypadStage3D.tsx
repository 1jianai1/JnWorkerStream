import { useEffect, useRef, useState } from "react";
import type * as THREE_NS from "three";
import type { KeypadStageProps } from "./types";
import { encoderKeys, keyCenterUnits, keySpan, physicalKeys } from "./types";
import { useI18n } from "../../../lib/i18n";
import { EncoderIsland } from "./EncoderIsland";

/** 一个 1u 单元的边长（渲染单位，不是毫米）。 */
const UNIT = 1.52;
/** 键帽比单元小一圈，露出的缝隙就是定位板/轴座。 */
const KEY_INSET = 0.18;
/** 底座相对键区外扩一圈。 */
const BASE_MARGIN = 1.32;
const KEY_HEIGHT = 0.56;

interface KeyRuntime {
  mesh: THREE_NS.Mesh;
  edge: THREE_NS.LineSegments;
  label: HTMLButtonElement;
  css: { element: HTMLElement };
}

function cssToken(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

function truncate(text: string, max: number): string {
  const chars = [...text];
  return chars.length > max ? `${chars.slice(0, max - 1).join("")}…` : text;
}

export function KeypadStage3D({
  layout,
  displays,
  selected,
  onSelect,
  describeKey,
  liveSlots = [],
  dimmedKeyIds = [],
  onUnavailable,
}: KeypadStageProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const keysRef = useRef<Map<number, KeyRuntime>>(new Map());
  const applyRef = useRef<(() => void) | null>(null);
  const invalidateRef = useRef<(() => void) | null>(null);
  const selectedRef = useRef(selected);
  const displaysRef = useRef(displays);
  const liveRef = useRef(liveSlots);
  const dimmedRef = useRef(dimmedKeyIds);
  const onSelectRef = useRef(onSelect);
  const describeRef = useRef(describeKey);
  const [failed, setFailed] = useState(false);
  const { t } = useI18n();
  const displaysKey = JSON.stringify(displays);
  const liveKey = liveSlots.join(",");
  const keys = physicalKeys(layout);
  const encoders = encoderKeys(layout);

  useEffect(() => {
    selectedRef.current = selected;
    applyRef.current?.();
    invalidateRef.current?.();
  }, [selected]);

  useEffect(() => {
    displaysRef.current = displays;
    liveRef.current = liveSlots;
    dimmedRef.current = dimmedKeyIds;
    onSelectRef.current = onSelect;
    describeRef.current = describeKey;
    applyRef.current?.();
    invalidateRef.current?.();
  }, [displays, liveSlots, dimmedKeyIds, onSelect, describeKey]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    let disposed = false;
    let cleanup: (() => void) | undefined;

    (async () => {
      try {
        const THREE = await import("three");
        const { RoundedBoxGeometry } = await import("three/examples/jsm/geometries/RoundedBoxGeometry.js");
        const { CSS2DObject, CSS2DRenderer } = await import("three/examples/jsm/renderers/CSS2DRenderer.js");
        if (disposed) return;

        const width = host.clientWidth || 640;
        const height = host.clientHeight || 420;
        const renderer = new THREE.WebGLRenderer({ antialias: true, alpha: true });
        renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
        renderer.setSize(width, height);
        renderer.domElement.className = "keypad-canvas";
        renderer.domElement.setAttribute("aria-hidden", "true");
        host.appendChild(renderer.domElement);

        const labelRenderer = new CSS2DRenderer();
        labelRenderer.setSize(width, height);
        labelRenderer.domElement.className = "keypad-label-layer";
        host.appendChild(labelRenderer.domElement);

        const scene = new THREE.Scene();
        const { cols, rows } = layout.grid;
        const boardWidth = cols * UNIT + BASE_MARGIN;
        const boardDepth = rows * UNIT + BASE_MARGIN;
        // 俯视视角：正交相机高度要装下「底座深度投影到屏幕上的高度」。
        const cameraElevation = Math.atan2(9.4, 8.6);
        const projectedDepth = boardDepth * Math.sin(cameraElevation);
        const aspect = width / height;
        const fitViewSize = (nextAspect: number) =>
          Math.max((projectedDepth + 0.9) / 2, (boardWidth + 0.9) / 2 / Math.max(0.2, nextAspect));
        const viewSize = fitViewSize(aspect);
        const camera = new THREE.OrthographicCamera(
          -viewSize * aspect,
          viewSize * aspect,
          viewSize,
          -viewSize,
          0.1,
          100,
        );
        camera.position.set(0, 9.4, 8.6);
        camera.lookAt(0, 0.2, 0);

        scene.add(new THREE.AmbientLight(0xffffff, 1.35));
        const light = new THREE.DirectionalLight(0xffffff, 1.9);
        light.position.set(4, 9, 6);
        scene.add(light);

        const colors = {
          card: cssToken("--jn-color-surface-card"),
          soft: cssToken("--jn-color-surface-soft"),
          hairline: cssToken("--jn-color-hairline"),
          info: cssToken("--jn-color-info"),
          voice: cssToken("--jn-color-voice"),
          danger: cssToken("--jn-color-danger"),
          body: cssToken("--jn-color-body"),
          ink: cssToken("--jn-color-ink"),
        };

        const baseGeometry = new RoundedBoxGeometry(boardWidth, 0.26, boardDepth, 4, 0.16);
        const baseMaterial = new THREE.MeshLambertMaterial({ color: new THREE.Color(colors.soft) });
        const base = new THREE.Mesh(baseGeometry, baseMaterial);
        base.position.y = -0.13;
        scene.add(base);
        const baseEdges = new THREE.LineSegments(
          new THREE.EdgesGeometry(baseGeometry, 30),
          new THREE.LineBasicMaterial({ color: new THREE.Color(colors.hairline) }),
        );
        baseEdges.position.y = -0.13;
        scene.add(baseEdges);

        // 实物有 1u / 2u 宽（`0`）/ 2u 高（`+`、`Enter`）三种键帽，几何按需缓存。
        const geometries = new Map<string, THREE_NS.BufferGeometry>();
        const geometryFor = (w: number, h: number) => {
          const token = `${w}x${h}`;
          let geometry = geometries.get(token);
          if (!geometry) {
            geometry = new RoundedBoxGeometry(
              w * UNIT - KEY_INSET,
              KEY_HEIGHT,
              h * UNIT - KEY_INSET,
              4,
              0.11,
            );
            geometries.set(token, geometry);
          }
          return geometry;
        };
        const edgeGeometries = new Map<string, THREE_NS.BufferGeometry>();
        const edgeGeometryFor = (w: number, h: number) => {
          const token = `${w}x${h}`;
          let geometry = edgeGeometries.get(token);
          if (!geometry) {
            geometry = new THREE.EdgesGeometry(geometryFor(w, h), 30);
            edgeGeometries.set(token, geometry);
          }
          return geometry;
        };
        const raycaster = new THREE.Raycaster();
        const pointer = new THREE.Vector2();
        let hovered: number | null = null;

        const apply = () => {
          const current = displaysRef.current;
          for (const [keyId, runtime] of keysRef.current) {
            const display = current[keyId];
            const isSelected = selectedRef.current === keyId;
            const isHovered = hovered === keyId;
            const isLive = liveRef.current.includes(display?.slot ?? keyId);
            runtime.edge.visible = isSelected || isHovered;
            const edgeMaterial = runtime.edge.material as THREE_NS.LineBasicMaterial;
            edgeMaterial.color.set(isSelected ? colors.info : colors.body);
            const meshMaterial = runtime.mesh.material as THREE_NS.MeshLambertMaterial;
            meshMaterial.emissive.set(isLive ? colors.voice : colors.info);
            meshMaterial.emissiveIntensity = isLive ? 0.24 : isSelected ? 0.16 : 0;
            runtime.mesh.parent?.position.setY(0.28 + (isSelected ? 0.06 : isLive ? 0.04 : 0));
            runtime.label.className = `key3d-label${isSelected ? " is-selected" : ""}${isLive ? " is-live" : ""}${dimmedRef.current.length > 0 && !dimmedRef.current.includes(keyId) ? " is-dimmed" : ""}`;
            runtime.label.setAttribute("aria-pressed", String(isSelected));
            runtime.label.setAttribute("aria-label", describeRef.current(keyId));
            const text = runtime.label.querySelector<HTMLElement>(".key3d-label__text");
            if (text) text.textContent = truncate(display?.label ?? "", 10);
            const sub = runtime.label.querySelector<HTMLElement>(".key3d-label__sub");
            if (sub) {
              sub.textContent = display?.sublabel ?? "";
              sub.hidden = sub.textContent.length === 0;
            }
            const dot = runtime.label.querySelector<HTMLElement>(".key3d-label__dot");
            if (dot) {
              const category = display?.category ?? "none";
              dot.hidden = category !== "action" && category !== "local" && category !== "macro";
              dot.className = `key3d-label__dot key3d-label__dot--${category}`;
            }
            const badges = display?.badges ?? [];
            const conflict = runtime.label.querySelector<HTMLElement>(".key3d-label__conflict");
            if (conflict) {
              conflict.hidden = !badges.includes("refMissing") && !badges.includes("conflict");
            }
            const mismatch = runtime.label.querySelector<HTMLElement>(".key3d-label__mismatch");
            if (mismatch) {
              mismatch.hidden = !badges.includes("mismatch");
            }
            const dirty = runtime.label.querySelector<HTMLElement>(".key3d-label__dirty");
            if (dirty) dirty.hidden = !badges.includes("dirty");
          }
        };
        applyRef.current = apply;

        for (const entry of keys) {
          const { w, h } = keySpan(entry);
          const group = new THREE.Group();
          group.name = `key_K${entry.key_id}`;
          // 键位中心 = 左上角 + 半个占位；整块板以原点居中。
          const center = keyCenterUnits(entry, layout.grid);
          group.position.set(center.x * UNIT, 0.28, center.y * UNIT);
          const material = new THREE.MeshLambertMaterial({ color: new THREE.Color(colors.card) });
          const mesh = new THREE.Mesh(geometryFor(w, h), material);
          mesh.userData.keyId = entry.key_id;
          group.add(mesh);
          const edge = new THREE.LineSegments(
            edgeGeometryFor(w, h),
            new THREE.LineBasicMaterial({ color: new THREE.Color(colors.body), transparent: true, opacity: 0.9 }),
          );
          edge.visible = false;
          group.add(edge);
          scene.add(group);

          const label = document.createElement("button");
          label.type = "button";
          label.className = "key3d-label";
          label.dataset.testid = `key-K${entry.key_id}`;
          label.dataset.keyId = String(entry.key_id);
          label.innerHTML = [
            '<span class="key3d-label__caption">',
            '<span class="key3d-label__text"></span>',
            '<span class="key3d-label__sub" hidden></span>',
            "</span>",
            '<span class="key3d-label__dot" hidden></span>',
            '<span class="key3d-label__conflict" hidden></span>',
            '<span class="key3d-label__mismatch" hidden></span>',
            '<span class="key3d-label__dirty" hidden></span>',
          ].join("");
          label.addEventListener("click", () => onSelectRef.current(entry.key_id));
          const css = new CSS2DObject(label);
          css.position.set(0, 0.36, 0);
          css.center.set(0.5, 0.5);
          group.add(css);
          keysRef.current.set(entry.key_id, { mesh, edge, label, css });
        }

        const invalidate = () => {
          renderer.render(scene, camera);
          labelRenderer.render(scene, camera);
        };
        invalidateRef.current = invalidate;

        const pick = (event: PointerEvent): number | null => {
          const rect = renderer.domElement.getBoundingClientRect();
          pointer.x = ((event.clientX - rect.left) / rect.width) * 2 - 1;
          pointer.y = -((event.clientY - rect.top) / rect.height) * 2 + 1;
          raycaster.setFromCamera(pointer, camera);
          const meshes: THREE_NS.Mesh[] = [];
          for (const runtime of keysRef.current.values()) meshes.push(runtime.mesh);
          const hit = raycaster.intersectObjects(meshes, false)[0];
          return hit ? (hit.object.userData.keyId as number) : null;
        };

        const onPointerDown = (event: PointerEvent) => {
          const keyId = pick(event);
          if (keyId !== null) onSelectRef.current(keyId);
          else onSelectRef.current(null);
        };
        const onPointerMove = (event: PointerEvent) => {
          const keyId = pick(event);
          if (keyId !== hovered) {
            hovered = keyId;
            renderer.domElement.style.cursor = keyId !== null ? "pointer" : "default";
            apply();
            invalidate();
          }
        };
        const onPointerLeave = () => {
          if (hovered !== null) {
            hovered = null;
            apply();
            invalidate();
          }
        };
        renderer.domElement.addEventListener("pointerdown", onPointerDown);
        renderer.domElement.addEventListener("pointermove", onPointerMove);
        renderer.domElement.addEventListener("pointerleave", onPointerLeave);

        const resize = () => {
          const nextWidth = host.clientWidth || width;
          const nextHeight = host.clientHeight || height;
          const nextAspect = nextWidth / Math.max(1, nextHeight);
          const nextViewSize = fitViewSize(nextAspect);
          camera.left = -nextViewSize * nextAspect;
          camera.right = nextViewSize * nextAspect;
          camera.top = nextViewSize;
          camera.bottom = -nextViewSize;
          camera.updateProjectionMatrix();
          renderer.setSize(nextWidth, nextHeight);
          labelRenderer.setSize(nextWidth, nextHeight);
          invalidate();
        };
        const observer = new ResizeObserver(resize);
        observer.observe(host);

        apply();
        invalidate();

        cleanup = () => {
          observer.disconnect();
          renderer.domElement.removeEventListener("pointerdown", onPointerDown);
          renderer.domElement.removeEventListener("pointermove", onPointerMove);
          renderer.domElement.removeEventListener("pointerleave", onPointerLeave);
          for (const geometry of geometries.values()) geometry.dispose();
          for (const geometry of edgeGeometries.values()) geometry.dispose();
          geometries.clear();
          edgeGeometries.clear();
          baseGeometry.dispose();
          baseMaterial.dispose();
          for (const runtime of keysRef.current.values()) {
            (runtime.mesh.material as THREE_NS.Material).dispose();
            (runtime.edge.material as THREE_NS.Material).dispose();
            runtime.css.element.remove();
          }
          keysRef.current.clear();
          renderer.dispose();
          renderer.domElement.remove();
          labelRenderer.domElement.remove();
          applyRef.current = null;
          invalidateRef.current = null;
        };
      } catch (error) {
        console.warn("[keypad] 3D unavailable, falling back to 2D", error);
        if (!disposed) {
          setFailed(true);
          onUnavailable?.();
        }
      }
    })();

    return () => {
      disposed = true;
      cleanup?.();
    };
    // The scene is created once; visual updates flow through refs.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    applyRef.current?.();
    invalidateRef.current?.();
  }, [displaysKey, liveKey]);

  if (failed) {
    return (
      <div className="keypad-stage keypad-stage--failed" role="status">
        <span>{t("keys.stage.switched")}</span>
      </div>
    );
  }

  return (
    <div className="keypad-stage keypad-stage--3d">
      <div className="keypad-3d-host" ref={hostRef} />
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
  );
}
