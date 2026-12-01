import { mount } from "svelte";
import { startLiquidGlass } from "libs/ui/glass.ts";
import App from "./app.svelte";
import { Widget } from "@seelen-ui/lib";

import "@seelen-ui/lib/styles/reset.css";

const root = document.getElementById("root")!;

await Widget.self.init({
  autoSizeByContent: root,
  toggleOnTrigger: false,
});

mount(App, {
  target: root,
});

startLiquidGlass(".slu-std-popover");
