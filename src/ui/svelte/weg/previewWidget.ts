import { invoke, SeelenCommand, Widget } from "@seelen-ui/lib";
import { Alignment, SeelenWegSide, TriggerSource, type UserAppWindow, type WidgetId } from "@seelen-ui/lib/types";
import { settingsState } from "./state/settings.svelte.ts";

/**
 * Dock apps that can show a preview, by item id. The hover state machine reads their rectangles
 * against the real cursor (previewHover.ts); nothing here depends on `:hover`.
 */
export interface PreviewItem {
  el: HTMLElement;
  windows: () => UserAppWindow[];
}
export const previewItems = new Map<string, PreviewItem>();

/**
 * Which dock opened the preview. Every dock (one per monitor) hears the preview's reports, so the
 * card names its owner and only the owner keeps it, sends it back or tracks it.
 */
export const PREVIEW_OWNER = Widget.getCurrent().decoded.label;

export function registerPreviewItem(key: string, item: PreviewItem): () => void {
  previewItems.set(key, item);
  return () => {
    if (previewItems.get(key) === item) previewItems.delete(key);
  };
}

/**
 * Opens (or moves) the preview over a dock item. `stillWanted` is checked after the async window
 * lookup: the cursor may have moved on meanwhile, and a late trigger must not reopen a card.
 */
export async function triggerPreviewWidget(
  itemEl: HTMLElement,
  windows: UserAppWindow[],
  hover = false,
  stillWanted: () => boolean = () => true,
): Promise<void> {
  const dockSide = settingsState.position;

  const origin = await Widget.self.window.outerPosition();
  if (!itemEl.isConnected || !stillWanted()) return;
  const elRect = itemEl.getBoundingClientRect();

  const toPhysical = (n: number) => Math.round(n * globalThis.devicePixelRatio);
  const viewRect = {
    left: origin.x + toPhysical(elRect.left),
    top: origin.y + toPhysical(elRect.top),
    right: origin.x + toPhysical(elRect.right),
    bottom: origin.y + toPhysical(elRect.bottom),
  };

  let x: number;
  let y: number;
  let alignX: Alignment;
  let alignY: Alignment;
  // A bottom dock pours its preview out of the pill: the preview window spans the monitor and
  // rests on the pill's top edge (the glass engine melts touching glass into one body), and the
  // card is placed inside it over the icon, so moving to another icon glides the card instead of
  // moving the window.
  let stage: { anchorX: number; width: number; left: number; right: number } | null = null;

  switch (dockSide) {
    case SeelenWegSide.Bottom: {
      const pill = itemEl.closest<HTMLElement>(".taskbar");
      // without the auto-hide slide that may still be running
      const slide = new DOMMatrixReadOnly(getComputedStyle(document.getElementById("root") ?? document.body).transform);
      const pillRect = (pill ?? itemEl).getBoundingClientRect();
      const pillTop = pillRect.top - slide.m42;
      x = origin.x + toPhysical(globalThis.innerWidth / 2);
      y = origin.y + toPhysical(pillTop);
      alignX = Alignment.Center;
      alignY = Alignment.End;
      stage = {
        anchorX: (elRect.left + elRect.right) / 2 - slide.m41,
        width: globalThis.innerWidth,
        left: pillRect.left - slide.m41,
        right: pillRect.right - slide.m41,
      };
      break;
    }
    case SeelenWegSide.Top:
      x = Math.round((viewRect.left + viewRect.right) / 2);
      y = viewRect.bottom;
      alignX = Alignment.Center;
      alignY = Alignment.Start;
      break;
    case SeelenWegSide.Left:
      x = viewRect.right;
      y = Math.round((viewRect.top + viewRect.bottom) / 2);
      alignX = Alignment.Start;
      alignY = Alignment.Center;
      break;
    case SeelenWegSide.Right:
      x = viewRect.left;
      y = Math.round((viewRect.top + viewRect.bottom) / 2);
      alignX = Alignment.End;
      alignY = Alignment.Center;
      break;
  }

  // The dock's state machine closes a poured card (it knows the icons under it). The popup's own
  // hover dismissal is only a backstop then: anchored on the whole pill, so it never closes the card
  // while the cursor is still on the dock (anchored on the icon, its bounding box with the wider
  // card used to cover the neighbours' row and kept the card in the air).
  let anchorRect = viewRect;
  if (stage) {
    const pillEl = itemEl.closest<HTMLElement>(".taskbar");
    const p = (pillEl ?? itemEl).getBoundingClientRect();
    // down to the screen edge: the cursor resting at the very bottom is still on the dock
    anchorRect = {
      left: origin.x + toPhysical(p.left) - 6,
      top: Math.min(viewRect.top, origin.y + toPhysical(p.top)),
      right: origin.x + toPhysical(p.right) + 6,
      bottom: Math.max(viewRect.bottom, origin.y + toPhysical(globalThis.innerHeight)),
    };
  }

  return invoke(SeelenCommand.TriggerWidget, {
    payload: {
      id: "@seelen/weg-preview" as WidgetId,
      desiredPosition: { x, y },
      alignX,
      alignY,
      source: hover ? TriggerSource.Hover : TriggerSource.Click,
      anchorRect,
      customArgs: {
        hwnds: windows.map((w) => w.id),
        owner: PREVIEW_OWNER,
        ...(stage && {
          stageAnchorX: stage.anchorX,
          stageWidth: stage.width,
          stageLeft: stage.left,
          stageRight: stage.right,
        }),
      },
    },
  });
}
