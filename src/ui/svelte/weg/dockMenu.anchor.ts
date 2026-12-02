import { invoke, SeelenCommand, Widget } from "@seelen-ui/lib";
import { Alignment, type ContextMenu, SeelenWegSide } from "@seelen-ui/lib/types";
import { settingsState } from "./state/settings.svelte.ts";

type MenuWithoutAlign = Omit<ContextMenu, "alignX" | "alignY">;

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
      meta: anchor ? { ...(isObject(menu.meta) ? menu.meta : {}), anchor } : menu.meta,
      alignX: anchor ? Alignment.Center : alignX,
      alignY,
    },
    forwardTo: null,
  });
}

function isObject(v: unknown): v is Record<string, unknown> {
  return !!v && typeof v === "object" && !Array.isArray(v);
}

async function pillAnchor(from: HTMLElement | null, clientX?: number): Promise<{ x: number; y: number } | null> {
  if (settingsState.position !== SeelenWegSide.Bottom) return null;
  const pill = (from?.closest<HTMLElement>(".taskbar")) ?? document.querySelector<HTMLElement>(".taskbar");
  if (!pill) return null;
  const origin = await Widget.self.window.outerPosition();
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
  const dpr = globalThis.devicePixelRatio;
  return {
    x: origin.x + Math.round((x - slide.m41) * dpr),
    y: origin.y + Math.round((pillRect.top - slide.m42) * dpr),
  };
}
