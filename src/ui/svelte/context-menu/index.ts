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
frame.className = "context-menu-frame";
frame.style.display = "flow-root";
frame.style.overflow = "clip";
frame.style.width = "fit-content";
root.appendChild(frame);
// The shared popover rule (body transparent and not scrollable, #root sized to its content) only
// matches a popover that is a direct child of #root, so the frame needs the same here: without it
// the body painted the theme background around the menu, the window kept a stale width and the
// page could show default scrollbars.
document.body.style.backgroundColor = "transparent";
document.body.style.overflow = "hidden";
root.style.width = "min-content";
root.style.height = "min-content";
root.style.overflow = "hidden";

await Widget.self.init({
  autoSizeByContent: root,
  toggleOnTrigger: false,
});
// between uses the menu stays on screen, parked (transparent, click-through), so it opens awake:
// text and glass in the same frame instead of the text ~100 ms after the glass
Widget.self.keepWindowShown();

mount(App, {
  target: frame,
});

startLiquidGlass(".slu-std-popover");
