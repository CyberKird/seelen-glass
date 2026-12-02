import { Widget } from "@seelen-ui/lib";
import type { ContextMenu } from "@seelen-ui/lib/types";
import { emitTo } from "@tauri-apps/api/event";

const CLOSE_CONTEXT_MENU_CHAIN_EVENT = "close-context-menu-chain";

let data = $state<ContextMenu | null>(null);
let owner = $state<string | null>(null);
let forwardTo = $state<string | null>(null);

Widget.self.onTrigger(({ customArgs }) => {
  const menu = (customArgs?.menu as any) || null;
  // a prewarm only creates this window ahead of the first use (see weg/dockMenu.anchor.ts): it
  // shows nothing (empty menu) and goes away as soon as the shared popup logic has shown it
  if (menu?.meta?.prewarm) {
    data = null;
    setTimeout(() => Widget.self.hide(), 60);
    return;
  }
  data = menu;
  owner = (customArgs?.owner as any) || null;
  forwardTo = (customArgs?.forwardTo as any) || null;
});

/** Closes this menu and, if this menu was opened as a submenu, cascades the close up to its parents. */
export function closeContextMenuChain(): void {
  Widget.self.hide();
  if (owner) {
    emitTo(owner, CLOSE_CONTEXT_MENU_CHAIN_EVENT);
  }
}
Widget.self.webview.listen(CLOSE_CONTEXT_MENU_CHAIN_EVENT, closeContextMenuChain);

class State {
  get data() {
    return data;
  }

  get owner() {
    return owner;
  }

  get forwardTo() {
    return forwardTo;
  }
}

export const state = new State();
