import { HideMode, WegAttentionReveal, WindowAttention } from "@seelen-ui/lib/types";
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
let _previewCard = $state<{ left: number; width: number; height: number } | null>(null);
listen<{ left: number; width: number; height: number } | null>("weg-preview://card", ({ payload }) => {
  _previewCard = payload && payload.width > 0 && payload.height > 0 ? payload : null;
}).catch(console.error);

const isSwitchingWorkspace = $derived(virtualDesktops.value.switching);

/** px around the dock hitbox where the cursor still counts as "on its way to the dock" */
const NEAR_DOCK_MARGIN = 72;

/**
 * Cursor position against the dock, from the global cursor (physical px). The webview's own
 * `:hover` is not reliable for this: Chromium does not recompute it for a cursor that stopped while
 * the dock was still sliding in, so the dock used to retract under a resting pointer.
 */
const _cursorVsDock = $derived.by(() => {
  const { hitboxRect: r, webviewRect: w } = settingsState.widgetRect;
  const { x, y } = mousePos.value;
  const near = NEAR_DOCK_MARGIN;
  const nearBox = x >= r.left - near && x <= r.right + near && y >= r.top - near && y <= r.bottom + near;

  // the pill itself: its horizontal extent comes from the real layout (vertical position does not
  // depend on the slide, the hitbox strip is where it sits)
  const pill = globalThis.document?.querySelector(".taskbar")?.getBoundingClientRect();
  const scale = globalThis.devicePixelRatio || 1;
  let onPill = false;
  if (pill) {
    const left = w.left + pill.left * scale - 6;
    const right = w.left + pill.right * scale + 6;
    onPill = x >= left && x <= right && y >= r.top - 6 && y <= r.bottom + 2;
    const card = _previewCard;
    if (card && !onPill) {
      const bottom = w.top + pill.top * scale;
      onPill = x >= w.left + card.left * scale - 4 && x <= w.left + (card.left + card.width) * scale + 4 &&
        y >= bottom - card.height * scale - 4 && y <= bottom + 2;
    }
  }
  return { near: nearBox, onPill };
});
const _mouseNearDock = $derived(_cursorVsDock.near);
const _mouseOnDock = $derived(_cursorVsDock.onPill);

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
      timeout = setTimeout(() => {
        _hiddenByAutohide = true;
        // the poured card goes back with the dock in the same frame, not one dismissal later
        if (_previewCard) emit("weg-preview://dismiss").catch(console.error);
      }, grace);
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
