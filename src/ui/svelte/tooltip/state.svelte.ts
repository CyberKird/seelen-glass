import { invoke, SeelenCommand, SeelenEvent, subscribe, Widget } from "@seelen-ui/lib";
import { ZOrder } from "@seelen-ui/lib/types";
import { tick } from "svelte";

let tooltipText = $state<string | null>(null);
// shown only once the window has the size and place of the new text
let placed = $state(false);
const showing = $derived(!!tooltipText && placed);
let request = 0;

Widget.self.onTrigger(async ({ desiredPosition, alignX, alignY, customArgs }) => {
  const ticket = ++request;
  const show = Boolean(customArgs?.show);
  const text = show ? String(customArgs?.text ?? "") || null : null;
  if (!text) {
    // the text stays: clearing it shrank the window while it was still fading out
    placed = false;
    return;
  }

  // Text first, then the window takes its size, then its place: shown the other way round it
  // appeared at the previous tooltip's size and jumped (three resizes of a visible window
  // in ~50 ms, each one a swap chain resize in the shared WebView2 GPU process).
  const wasShowing = showing;
  if (tooltipText !== text) {
    if (!wasShowing) placed = false;
    tooltipText = text;
    await tick();
    // measures the new text right away (the ResizeObserver does not run in a hidden window)
    await (Widget.self as unknown as { executeAutoSize(): Promise<void> }).executeAutoSize();
  }
  if (ticket !== request) return;

  if (desiredPosition) {
    await Widget.self.adjustAndSetPosition(desiredPosition.x, desiredPosition.y, alignX, alignY);
    invoke(SeelenCommand.SetSelfZOrder, { zOrder: ZOrder.Top });
  }
  if (ticket === request) placed = true;
});

// The widget that triggered the tooltip (dock/toolbar) can lose the mouse
// without ever emitting a hide (e.g. `pointerleave` missed).
// As a safety net, close the tooltip whenever the focused app/window changes —
// that always means the user has moved on, regardless of which window (if any)
// held OS focus before.
let focusedAppHwnd = $state<string | null>(null);
subscribe(SeelenEvent.GlobalFocusChanged, ({ payload: focused }) => {
  focusedAppHwnd = focused.id;
});

$effect.root(() => {
  let initialized = false;
  $effect(() => {
    focusedAppHwnd;
    if (!initialized) {
      initialized = true;
      return;
    }
    placed = false;
  });

  $effect(() => {
    if (showing) {
      Widget.self.show();
    } else {
      Widget.self.hide();
    }
  });
});

class State {
  get text() {
    return tooltipText;
  }

  get showing() {
    return showing;
  }
}

export const state = new State();
