import { getRootContainer } from "libs/ui/react/utils/index.ts";
import { mount } from "svelte";
import App from "./App.svelte";
import { startLiquidGlass } from "libs/ui/glass.ts";
import { SeelenCommand, Widget } from "@seelen-ui/lib";
import { invoke } from "@tauri-apps/api/core";
import { prewarmDockMenu } from "./dockMenu.anchor.ts";

import "./styles/variables.css";
import "@seelen-ui/lib/styles/reset.css";
import "./styles/global.css";

await Widget.getCurrent().init();

mount(App, {
  target: getRootContainer(),
});

startLiquidGlass(".taskbar");

// the first right click must not wait for the menu window to be created
setTimeout(() => requestIdleCallback(prewarmDockMenu, { timeout: 2000 }), 4000);

Widget.self.window.onDragDropEvent(async (e) => {
  if (e.payload.type === "drop") {
    for (const path of e.payload.paths) {
      await invoke(SeelenCommand.WegPinItem, { path });
    }
  }
});
