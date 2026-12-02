import { Widget } from "@seelen-ui/lib";
import { emit, listen } from "@tauri-apps/api/event";

/** Screen rect (physical px) of a toolbar's bar, published for widgets that open out of it. */
export interface BarEdge {
  label: string;
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export const BAR_EDGE_EVENT = "seelen-glass://bar-edge";
export const BAR_EDGE_REQUEST = "seelen-glass://bar-edge-request";

/**
 * Publishes where the bar is (on resize, on move and when asked), so the apps drawer can rest on
 * its edge and the glass engine melts the two into one body. Event driven, nothing polls.
 */
export function publishBarEdge(selector: string): void {
  const widget = Widget.getCurrent();
  let last = "";

  const send = async () => {
    const bar = document.querySelector<HTMLElement>(selector);
    if (!bar) return;
    const origin = await widget.window.outerPosition();
    const r = bar.getBoundingClientRect();
    const dpr = globalThis.devicePixelRatio;
    const edge: BarEdge = {
      label: widget.window.label,
      left: origin.x + Math.round(r.left * dpr),
      top: origin.y + Math.round(r.top * dpr),
      right: origin.x + Math.round(r.right * dpr),
      bottom: origin.y + Math.round(r.bottom * dpr),
    };
    last = JSON.stringify(edge);
    await emit(BAR_EDGE_EVENT, edge);
  };

  const observe = () => {
    const bar = document.querySelector<HTMLElement>(selector);
    if (!bar) {
      requestAnimationFrame(observe);
      return;
    }
    new ResizeObserver(() => void send().catch(console.error)).observe(bar);
  };
  observe();

  widget.window.onMoved(() => void send().catch(console.error));
  listen(BAR_EDGE_REQUEST, () => {
    if (last) void emit(BAR_EDGE_EVENT, JSON.parse(last));
    else void send().catch(console.error);
  });
}
