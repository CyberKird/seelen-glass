import { invoke, SeelenCommand, Widget } from "@seelen-ui/lib";
import { Alignment, type ContextMenu, SeelenWegSide } from "@seelen-ui/lib/types";
import { settingsState } from "./state/settings.svelte.ts";

type MenuWithoutAlign = Omit<ContextMenu, "alignX" | "alignY">;

/**
 * Every dock menu (apps, plugins, separators, the dock itself) opens in the same context menu
 * window: each identifier is its own window, created on first use (half a second and a flat
 * frame), so one shared window stays warm and a right click only fills and moves it.
 */
const DOCK_MENU_WINDOW = crypto.randomUUID();

// half the width of a typical menu (min-width 210 + padding, panels.scss) and the margin it keeps
// from the ends of the pill, in CSS px
const MENU_HALF_WIDTH = 118;
const PILL_MARGIN = 14;

// where the dock window is on screen (physical px), kept up to date instead of asked on every click
let origin: { x: number; y: number } | null = null;
Widget.self.window.outerPosition().then((p) => {
  origin ??= { x: p.x, y: p.y };
});
Widget.self.window.onMoved(({ payload }) => {
  origin = { x: payload.x, y: payload.y };
});

/**
 * Opens a dock context menu. On a bottom dock the menu rests on the pill's top edge, centred over
 * the clicked item (or the cursor for the dock itself): the glass engine melts touching glass into
 * one body, so the menu pours out of the dock like the window previews and tucks back on close.
 * Other sides keep the menu at the cursor.
 */
export async function triggerDockMenu(menu: MenuWithoutAlign, from: HTMLElement | null, clientX?: number) {
  const alignX = settingsState.popupAlignX;
  const alignY = settingsState.popupAlignY;
  const anchor = await pillAnchor(from, clientX);
  return invoke(SeelenCommand.TriggerContextMenu, {
    menu: {
      ...menu,
      identifier: DOCK_MENU_WINDOW,
      meta: anchor ? { ...(isObject(menu.meta) ? menu.meta : {}), anchor } : menu.meta,
      alignX: anchor ? Alignment.Center : alignX,
      alignY,
    },
    forwardTo: null,
  });
}

/**
 * Creates the shared menu window ahead of the first right click, without showing anything: the
 * menu is empty, opened as a hover popup (no focus taken) and hides itself at once (context-menu
 * widget, meta.prewarm).
 */
export function prewarmDockMenu(): void {
  invoke(SeelenCommand.TriggerContextMenu, {
    menu: { identifier: DOCK_MENU_WINDOW, items: [], meta: { prewarm: true }, alignX: null, alignY: null },
    forwardTo: null,
  }).catch(console.error);
}

function isObject(v: unknown): v is Record<string, unknown> {
  return !!v && typeof v === "object" && !Array.isArray(v);
}

async function pillAnchor(from: HTMLElement | null, clientX?: number): Promise<{ x: number; y: number } | null> {
  if (settingsState.position !== SeelenWegSide.Bottom) return null;
  const pill = (from?.closest<HTMLElement>(".taskbar")) ?? document.querySelector<HTMLElement>(".taskbar");
  if (!pill) return null;
  const at = origin ?? (await Widget.self.window.outerPosition());
  // without the auto-hide slide that may still be running
  const slide = new DOMMatrixReadOnly(getComputedStyle(document.getElementById("root") ?? document.body).transform);
  const pillRect = pill.getBoundingClientRect();
  let x: number;
  if (from && from !== pill) {
    const r = from.getBoundingClientRect();
    x = (r.left + r.right) / 2;
  } else {
    x = clientX ?? (pillRect.left + pillRect.right) / 2;
  }
  // the menu must stand fully on the pill (its rounded ends included), or the fused join steps
  // where the menu overhangs: keep its centre half a menu plus a margin inside the pill, like the
  // preview card's 14 px clamp
  const inset = MENU_HALF_WIDTH + PILL_MARGIN;
  if (pillRect.width > inset * 2) {
    x = Math.min(Math.max(x, pillRect.left + inset), pillRect.right - inset);
  }
  const dpr = globalThis.devicePixelRatio;
  return {
    x: at.x + Math.round((x - slide.m41) * dpr),
    y: at.y + Math.round((pillRect.top - slide.m42) * dpr),
  };
}
