import { HideMode, SeelenWegSide, WegAttentionReveal, WindowAttention } from "@seelen-ui/lib/types";
import { classifyCursor, type CursorRegion, type DockGeometry } from "../previewHover.ts";
import { PREVIEW_OWNER, previewItems } from "../previewWidget.ts";
import { mousePos, virtualDesktops } from "./getters.svelte.ts";
import { settingsState } from "./settings.svelte.ts";
import { systemState } from "./system.svelte.ts";
import { windowsState } from "./windows.svelte.ts";
import { isThisWebviewFocused, isTouchPrimary } from "libs/ui/svelte/utils";
import { emit, listen } from "@tauri-apps/api/event";

/**
 * The window preview poured out of this dock (CSS px in this dock's coordinates: it rests on the
 * pill's top edge), reported by the preview itself when it opens, glides or closes. The card is an
 * extension of the pill: the cursor on it keeps the dock up, and the dock never leaves without it.
 */
export interface PreviewCardReport {
  owner?: string;
  left: number;
  width: number;
  height: number;
}
let _previewCard = $state<PreviewCardReport | null>(null);
listen<PreviewCardReport | null>("weg-preview://card", ({ payload }) => {
  // another monitor's dock opened it: not on this pill
  _previewCard = payload && payload.owner === PREVIEW_OWNER && payload.width > 0 && payload.height > 0 ? payload : null;
}).catch(console.error);

const isSwitchingWorkspace = $derived(virtualDesktops.value.switching);

/** px around the dock hitbox where the cursor still counts as "on its way to the dock" */
const NEAR_DOCK_MARGIN = 72;

/**
 * The dock as the cursor sees it (physical screen px): pill, apps and the poured card. The pill's
 * horizontal extent and the apps come from the real layout; the vertical band is the hitbox strip
 * (it does not move with the auto-hide slide).
 */
function dockGeometry(): DockGeometry | null {
  const { hitboxRect: r, webviewRect: w } = settingsState.widgetRect;
  const pill = globalThis.document?.querySelector(".taskbar")?.getBoundingClientRect();
  if (!pill) return null;
  const s = globalThis.devicePixelRatio || 1;
  const across = settingsState.position === SeelenWegSide.Bottom || settingsState.position === SeelenWegSide.Top;
  const box = across
    ? { left: w.left + pill.left * s - 6, right: w.left + pill.right * s + 6, top: r.top - 6, bottom: r.bottom + 2 }
    : { left: r.left - 6, right: r.right + 6, top: w.top + pill.top * s - 6, bottom: w.top + pill.bottom * s + 6 };

  const items: DockGeometry["items"] = [];
  for (const [key, item] of previewItems) {
    if (!item.el.isConnected) continue;
    const e = item.el.getBoundingClientRect();
    if (e.width === 0 && e.height === 0) continue;
    items.push({
      key,
      windows: item.windows().length > 0,
      box: across
        ? { left: w.left + e.left * s, right: w.left + e.right * s, top: box.top, bottom: box.bottom }
        : { left: box.left, right: box.right, top: w.top + e.top * s, bottom: w.top + e.bottom * s },
    });
  }

  let card: DockGeometry["card"] = null;
  if (_previewCard) {
    const bottom = w.top + pill.top * s;
    card = {
      left: w.left + _previewCard.left * s - 4,
      right: w.left + (_previewCard.left + _previewCard.width) * s + 4,
      top: bottom - _previewCard.height * s - 4,
      bottom: bottom + 2,
    };
  }
  return { pill: box, items, card, cardTracked: settingsState.position === SeelenWegSide.Bottom };
}

/**
 * Where the cursor is against the dock, from the global cursor. The webview's own `:hover` is not
 * reliable for this: Chromium does not recompute it for a cursor that stopped while the dock was
 * still sliding in, so the dock used to retract under a resting pointer. One value drives both the
 * dock hiding and the preview card, so they leave on the same sample.
 */
const _cursorRegion = $derived.by<CursorRegion>(() => {
  const { x, y } = mousePos.value;
  const g = dockGeometry();
  return g ? classifyCursor(x, y, g) : { kind: "outside" };
});

const _mouseNearDock = $derived.by(() => {
  const { hitboxRect: r } = settingsState.widgetRect;
  const { x, y } = mousePos.value;
  const near = NEAR_DOCK_MARGIN;
  return x >= r.left - near && x <= r.right + near && y >= r.top - near && y <= r.bottom + near;
});
const _mouseOnDock = $derived(_cursorRegion.kind !== "outside" && _cursorRegion.kind !== "away");

export const cursorRegion = {
  get value(): CursorRegion {
    return _cursorRegion;
  },
};

/** Set while the dock asked for a card that may not have reported itself yet. */
let _previewRequested = false;
export function notePreviewRequested(requested: boolean): void {
  _previewRequested = requested;
}

/**
 * Sends the poured card back (no-op when none is out or on its way). `instant`: it is gone in the
 * same frame, no sink (a context menu opens over it: a sinking card would ghost behind the menu).
 */
export function dismissPreviewCard(instant = false): void {
  if (!_previewCard && !_previewRequested) return;
  _previewRequested = false;
  emit(instant ? "weg-preview://drop" : "weg-preview://dismiss", PREVIEW_OWNER).catch(console.error);
}

/** the cursor has been on the dock since it last hid: leaving it hides at once */
let _enteredDock = $state(false);

/** a window shown on this dock asks for attention and the user wants to see it */
const isRevealedByAttention = $derived.by(() => {
  const reveal = settingsState.value.revealOnAttention;
  if (reveal === WegAttentionReveal.Never) return false;

  return windowsState.dockWindows.some((w) =>
    reveal === WegAttentionReveal.WhileFlashing
      ? w.attention === WindowAttention.Flashing
      : w.attention === WindowAttention.Highlighted
  );
});

let _hiddenByAutohide = $state(false);
let _isDraggingItem = $state(false);

export const dockShouldBeHidden = {
  get value() {
    return _hiddenByAutohide;
  },
};

export function setDockIsDraggingItem(isDragging: boolean): void {
  _isDraggingItem = isDragging;
}

export const dockIsDragging = {
  get value() {
    return _isDraggingItem;
  },
};

$effect.root(() => {
  let timeout: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    if (isSwitchingWorkspace) {
      if (timeout) {
        clearTimeout(timeout);
        timeout = null;
      }
      return;
    }

    const { delayToHide, delayToShow, hideMode, position } = settingsState;
    const isMouseOverEdge = systemState.mouseAtEdge === position;

    let hidden = false;
    let flush = false;

    switch (hideMode) {
      case HideMode.Never:
        hidden = false;
        flush = true;
        break;
      case HideMode.Always:
        hidden = !isTouchPrimary.value && !isThisWebviewFocused.value && !isMouseOverEdge;
        flush = isTouchPrimary.value;
        break;
      case HideMode.OnOverlap:
        hidden = !isTouchPrimary.value &&
          windowsState.isDockOverlapped &&
          !isThisWebviewFocused.value &&
          !isMouseOverEdge;
        flush = isTouchPrimary.value;
        break;
    }

    // Resting on the pill keeps it up even when the webview did not get `:hover`. Only while it is
    // already shown: with the dock hidden, the bottom strip belongs to the app underneath (call
    // controls, status bars) and only the screen edge may reveal the dock.
    if (_mouseOnDock && !_hiddenByAutohide) {
      hidden = false;
      flush = true;
    }

    if (_isDraggingItem) {
      hidden = false;
      flush = true;
    }

    if (hidden && isRevealedByAttention) {
      hidden = false;
    }

    if (hidden) {
      // grace only while still approaching; after being on the dock, leaving hides at once
      const grace = _mouseNearDock && !_enteredDock ? delayToHide : 0;
      const hideNow = () => {
        if (_hiddenByAutohide) return;
        // the poured card goes back with the dock in the same task, not one dismissal later
        dismissPreviewCard();
        _hiddenByAutohide = true;
      };
      // leaving the dock: on this very cursor sample, the same one that sends the card back
      if (grace === 0) hideNow();
      else timeout = setTimeout(hideNow, grace);
    } else {
      if (flush) {
        _hiddenByAutohide = false;
      } else {
        timeout = setTimeout(() => {
          _hiddenByAutohide = false;
        }, delayToShow);
      }
    }

    return () => {
      if (timeout) {
        clearTimeout(timeout);
        timeout = null;
      }
    };
  });
});

$effect.root(() => {
  $effect(() => {
    if (_mouseOnDock) {
      _enteredDock = true;
    } else if (_hiddenByAutohide) {
      _enteredDock = false;
    }
  });
});
