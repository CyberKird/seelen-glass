import { Widget } from "@seelen-ui/lib";
import { emit, listen } from "@tauri-apps/api/event";
import { untrack } from "svelte";
import { type PreviewAction, PreviewHoverMachine } from "../previewHover.ts";
import { PREVIEW_OWNER, previewItems, triggerPreviewWidget } from "../previewWidget.ts";
import {
  cursorRegion,
  dismissPreviewCard,
  dockIsDragging,
  dockShouldBeHidden,
  notePreviewRequested,
  type PreviewCardReport,
} from "./hidden.svelte.ts";
import { selfWinId } from "./getters.svelte.ts";
import { focused } from "./windows.svelte.ts";

/**
 * Drives the dock's window preview from the hover state machine (previewHover.ts): the cursor
 * region shared with the dock hiding goes in, show/dismiss comes out. Item components only report
 * presses and clicks.
 */
const machine = new PreviewHoverMachine();
/** focus changes this soon after a press on the dock are caused by that press */
const DOCK_PRESS_FOCUS_MS = 400;
let lastDockPress = -Infinity;
globalThis.document?.addEventListener("pointerdown", () => (lastDockPress = performance.now()), {
  capture: true,
  passive: true,
});
let timer: ReturnType<typeof setTimeout> | undefined;
/** a card was opened and has not reported itself yet: an old "gone" report is not about it */
let awaitingCard = false;

function perform(action: PreviewAction, instant = false): void {
  if (!action) return;
  if (action.type === "dismiss") {
    awaitingCard = false;
    dismissPreviewCard(instant);
    return;
  }
  const item = previewItems.get(action.key);
  const windows = item?.windows() ?? [];
  if (!item || windows.length === 0) {
    perform(machine.press(null));
    return;
  }
  if (action.opened) awaitingCard = true;
  notePreviewRequested(true);
  const key = action.key;
  triggerPreviewWidget(item.el, windows, true, () => machine.shownKey === key).catch(console.error);
}

function schedule(): void {
  clearTimeout(timer);
  const at = machine.deadline();
  if (at === null) return;
  timer = setTimeout(() => {
    perform(machine.tick(performance.now()));
    schedule();
  }, Math.max(0, at - performance.now()));
}

/**
 * Context menu, click on a one-window app, drag: the card closes and stays closed on that item.
 * `instant` (right button): the card is dropped without its sink, the menu opens in its place.
 */
export function previewPress(key: string | null, instant = false): void {
  perform(machine.press(key), instant);
  schedule();
}

/** Click on an app with several windows: its card at once. */
export function previewClick(key: string): void {
  perform(machine.click(key));
  schedule();
}

$effect.root(() => {
  // one cursor sample, one decision: the dock hiding reads the same region in the same flush
  $effect(() => {
    const region = cursorRegion.value;
    const away = dockShouldBeHidden.value || dockIsDragging.value;
    untrack(() => {
      if (away) {
        // the dock hid (it sent the card back on this same sample) or an item is being dragged
        if (dockIsDragging.value) perform(machine.press(null));
        // nothing stays blocked while the dock is away: the cursor left it
        else machine.press(null);
        clearTimeout(timer);
        return;
      }
      perform(machine.sample(region, performance.now()));
      schedule();
    });
  });

  // the user switched to another window (Alt+Tab, Win key, a click elsewhere): no card left behind
  let lastFocus: string | null | undefined;
  $effect(() => {
    const app = focused.value;
    // a shell window took the focus: not the user leaving
    if (app && (app.id === selfWinId.value || /[\\/]seelen-ui\.exe$/i.test(app.exe ?? ""))) return;
    const id = app?.id ?? null;
    untrack(() => {
      // a click on the dock moves the focus too (measured: to the desktop); the click decides then
      const fromDockClick = performance.now() - lastDockPress < DOCK_PRESS_FOCUS_MS;
      if (lastFocus !== undefined && id !== lastFocus && machine.shownKey !== null && !fromDockClick) {
        perform(machine.press(machine.shownKey));
        schedule();
      }
      lastFocus = id;
    });
  });
});

listen<PreviewCardReport | null>("weg-preview://card", ({ payload }) => {
  // reports of a card another monitor's dock opened are none of this dock's business
  if (payload?.owner !== PREVIEW_OWNER) return;
  if (payload.width > 0 && payload.height > 0) {
    awaitingCard = false;
    // a trigger that was already on its way when the card was dismissed: send it back
    if (machine.shownKey === null) emit("weg-preview://dismiss", PREVIEW_OWNER).catch(console.error);
    return;
  }
  notePreviewRequested(false);
  if (awaitingCard) return;
  // closed by itself: thumbnail clicked, its windows closed, focus moved
  if (machine.shownKey !== null) {
    machine.closed();
    schedule();
  }
}).catch(console.error);

// The dock itself went away (fullscreen app, monitor change): its card goes with it.
Widget.getCurrent().onVisibilityChange((visible) => {
  if (!visible) previewPress(null);
});
