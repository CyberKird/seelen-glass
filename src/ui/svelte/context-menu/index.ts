import { mount } from "svelte";
import { startLiquidGlass } from "libs/ui/glass.ts";
import App from "./app.svelte";
import { Widget } from "@seelen-ui/lib";

import "@seelen-ui/lib/styles/reset.css";

const root = document.getElementById("root")!;

// The menu renders inside a frame that clips its overflow: #root sizes the window from its scroll
// size, and a menu translated into the dock while hidden (the pour) made #root overflow, so the
// window grew by a menu height on every open and the menu floated above the dock. Margins stay
// inside the frame (flow-root), so the room kept for the spring overshoot still counts.
const frame = document.createElement("div");
frame.style.display = "flow-root";
frame.style.overflow = "clip";
frame.style.width = "fit-content";
root.appendChild(frame);

await Widget.self.init({
  autoSizeByContent: root,
  toggleOnTrigger: false,
});

mount(App, {
  target: frame,
});

startLiquidGlass(".slu-std-popover");
