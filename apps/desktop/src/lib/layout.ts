import layoutJson from "../assets/layout.json";
import type { KeyLayout } from "../features/keys/stage/types";

/**
 * 实物键盘布局（17 键小键盘：`keyboard-layout.json` 的 KLE 数据）。
 *
 * 舞台（3D/2D）与键位草稿（`keys.configs`）共用这一份，避免两处各自数键数。
 */
export const KEYPAD_LAYOUT = layoutJson as KeyLayout;

/** 可配置键的数量（= `drafts` 数组长度）。 */
export const KEY_COUNT = KEYPAD_LAYOUT.keys.length;
