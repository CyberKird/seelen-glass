import { Widget } from "@seelen-ui/lib";
import type { PhysicalMonitor } from "@seelen-ui/lib/types";
import { globalState } from "./mod.svelte";
import { StartDisplayMode } from "../constants";
import { emit, listen } from "@tauri-apps/api/event";
import { BAR_EDGE_EVENT, BAR_EDGE_REQUEST, type BarEdge } from "../../fancy-toolbar/barEdge.ts";

// Where the top bars are (published by the toolbars): the drawer rests on the bar's bottom edge,
// so the glass engine melts both into one body and the theme pours the sheet out of the bar.
let barEdges = $state<Record<string, BarEdge>>({});
listen<BarEdge>(BAR_EDGE_EVENT, ({ payload }) => {
  barEdges = { ...barEdges, [payload.label]: payload };
});
emit(BAR_EDGE_REQUEST).catch(console.error);

function barOnTop(monitor: PhysicalMonitor): BarEdge | null {
  const r = monitor.rect;
  for (const edge of Object.values(barEdges)) {
    const cx = (edge.left + edge.right) / 2;
    // a bar along the top of this monitor (not a bottom or side bar)
    if (
      cx >= r.left && cx < r.right && Math.abs(edge.top - r.top) <= 4 && edge.bottom - edge.top < (r.bottom - r.top) / 4
    ) {
      return edge;
    }
  }
  return null;
}

let desiredPosition = $state<{ x: number; y: number } | null>(null);

// Monitor under the cursor position that triggered the menu, falling back to primary
let monitorToShow = $derived.by(() => {
  const pos = desiredPosition;
  let targetMonitor: PhysicalMonitor | undefined;

  if (pos) {
    targetMonitor = globalState.monitors.find(
      (m) =>
        m.rect.left <= pos.x &&
        pos.x < m.rect.right &&
        m.rect.top <= pos.y &&
        pos.y < m.rect.bottom,
    );
  }

  // Fallback to primary monitor if not found or not specified
  if (!targetMonitor) {
    targetMonitor = globalState.monitors.find((m) => m.isPrimary) || globalState.monitors[0];
  }

  return targetMonitor;
});

async function placeCenteredToMonitor(targetMonitor: PhysicalMonitor): Promise<void> {
  const widget = Widget.getCurrent();
  const monitorWidth = targetMonitor.rect.right - targetMonitor.rect.left;
  const monitorHeight = targetMonitor.rect.bottom - targetMonitor.rect.top;

  // globalState.displayMode === StartDisplayMode.Fullscreen
  let x = targetMonitor.rect.left;
  let y = targetMonitor.rect.top;
  let width = monitorWidth;
  let height = monitorHeight;

  if (globalState.displayMode === StartDisplayMode.Normal) {
    width = Math.min(monitorWidth * 0.55, 1200 * targetMonitor.scaleFactor);
    height = Math.min(monitorHeight * 0.55, 1200 * targetMonitor.scaleFactor);

    const monitorCenterX = targetMonitor.rect.left + monitorWidth / 2;
    const monitorCenterY = targetMonitor.rect.top + monitorHeight / 2;

    x = monitorCenterX - width / 2;
    y = monitorCenterY - height / 2;

    const bar = barOnTop(targetMonitor);
    if (bar) y = bar.bottom;
    globalThis.document.documentElement.toggleAttribute("data-poured-from-bar", !!bar);
  } else {
    globalThis.document.documentElement.toggleAttribute("data-poured-from-bar", false);
  }

  await widget.setPosition({
    left: x,
    top: y,
    right: x + width,
    bottom: y + height,
  });
}

$effect.root(() => {
  $effect(() => {
    globalState.displayMode;
    barEdges;
    if (monitorToShow) {
      placeCenteredToMonitor(monitorToShow);
    }
  });
});

export async function onTriggered(cursorPosition?: { x: number; y: number } | null) {
  desiredPosition = cursorPosition ?? null;

  globalState.view = globalState.defaultView;
  globalState.version++; // trigger reactive updates

  await Widget.self.show();
  await Widget.self.focus();
}
