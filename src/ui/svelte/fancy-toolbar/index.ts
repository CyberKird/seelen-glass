import { getRootContainer } from "libs/ui/react/utils/index.ts";
import { mount } from "svelte";
import App from "./App.svelte";
import { startLiquidGlass } from "libs/ui/glass.ts";
import { Widget } from "@seelen-ui/lib";
import { publishBarEdge } from "./barEdge.ts";

import "./styles/variables.css";
import "@seelen-ui/lib/styles/reset.css";
import "./styles/global.css";

await Widget.getCurrent().init();

mount(App, {
  target: getRootContainer(),
});

startLiquidGlass(".ft-bar");
publishBarEdge(".ft-bar");

// Where the pointer is over a clickable item (0..1 across it), for the theme's hover lens that
// leans toward the pointer. One listener, it only runs while the pointer is over the bar.
let pointerFrame = 0;
document.addEventListener("pointermove", (event) => {
  if (pointerFrame) return;
  pointerFrame = requestAnimationFrame(() => {
    pointerFrame = 0;
    const item = (event.target as Element | null)?.closest?.(".ft-bar-item-clickable") as HTMLElement | null;
    if (!item) return;
    const rect = item.getBoundingClientRect();
    const x = Math.min(1, Math.max(0, (event.clientX - rect.left) / Math.max(1, rect.width)));
    item.style.setProperty("--pointer-x", x.toFixed(3));
  });
});
