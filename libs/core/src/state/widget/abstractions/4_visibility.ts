import { debounce } from "../../../utils/async.ts";
import { Widget_3 } from "./3_autosize.ts";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { invoke, SeelenCommand } from "../../../handlers/mod.ts";
import { ZOrder } from "@seelen-ui/types";
import { RuntimeStyleSheet } from "../../../utils/DOM.ts";

/** A parked widget (see `keepWindowShown`) paints nothing and reports no glass. */
const PARKED_CSS = `html[data-widget-parked] body { visibility: hidden !important; }`;

/** Max time given to widgets to play their hide animation before the window is really hidden */
const HIDE_ANIMATION_MAX_MS = 220;

const debouncedClose = debounce(async () => {
  const window = getCurrentWindow();
  // safety net, never close a window that the user is looking at
  if (!(await window.isVisible())) {
    await window.close();
  }
}, 15 * 60_000);

export class Widget_4 extends Widget_3 {
  protected _destroyOnHide = false;
  /**
   * Incremented on every show/hide call, so any in-flight call can detect it was superseded
   * by a newer one after each `await` and bail out.
   */
  private _visibilityToken = 0;
  protected _visible = false;
  private _keepShown = false;
  private _parked = false;

  /**
   * Hiding leaves the window on screen, parked: transparent (nothing painted) and click-through.
   * A hidden WebView2 needs ~100 ms to paint again after a show, so a menu showed its glass
   * before its text; a parked one is still awake and paints its first frame with the glass.
   */
  public keepWindowShown(): void {
    if (this._keepShown) return;
    this._keepShown = true;
    const sheet = new RuntimeStyleSheet("@static/parked");
    sheet.addStyle(PARKED_CSS);
    sheet.applyToDocument();
  }

  /**
   * Cached visibility, updated synchronously on `show()`/`hide()` calls (a hide in progress counts as hidden).
   * Windows shown/hidden directly via `window.show()`/`window.hide()` are not tracked.
   */
  public get visible(): boolean {
    return this._visible;
  }

  private _visibilitySubs = new Set<(visible: boolean) => void>();
  /**
   * Called synchronously when `show()`/`hide()` change the cached visibility, before the hide
   * animation plays (so the widget can follow it).
   */
  public onVisibilityChange(cb: (visible: boolean) => void): () => void {
    this._visibilitySubs.add(cb);
    return () => {
      this._visibilitySubs.delete(cb);
    };
  }

  private setVisible(visible: boolean): void {
    if (this._visible === visible) return;
    this._visible = visible;
    this._visibilitySubs.forEach((cb) => cb(visible));
  }

  public async show(): Promise<void> {
    const token = ++this._visibilityToken;
    this.setVisible(true);
    debouncedClose.cancel();
    if (this._keepShown && this._parked) {
      // awake and in place: the open animation starts in this very frame, glass and content
      this._parked = false;
      const root = globalThis.document.documentElement;
      delete root.dataset.widgetParked;
      delete root.dataset.widgetHidden;
      await Promise.all([
        this.window.setIgnoreCursorEvents(false),
        invoke(SeelenCommand.SetSelfZOrder, { zOrder: ZOrder.Top }).catch(() => {}),
      ]);
      return;
    }
    await this.window.show();
    // a hide() was called while showing, it already owns the attribute.
    if (token === this._visibilityToken) {
      delete globalThis.document.documentElement.dataset.widgetHidden;
    }
  }

  /** Leaves the window shown but invisible and click-through (see `keepWindowShown`). */
  private async park(token: number): Promise<void> {
    const root = globalThis.document.documentElement;
    root.dataset.widgetParked = "";
    this._parked = true;
    await this.window.setIgnoreCursorEvents(true);
    if (token !== this._visibilityToken || !(await this.window.isFocused())) return;
    // it had the keyboard (Esc, a click on an item): hand it back like a real hide does, then
    // stand again without taking it
    await this.window.hide();
    await this.window.setFocusable(false);
    if (token === this._visibilityToken) await this.window.show();
    await this.window.setFocusable(true);
  }

  public async hide(): Promise<void> {
    const token = ++this._visibilityToken;
    globalThis.document.documentElement.dataset.widgetHidden = "";
    this.setVisible(false);

    await this.waitHideAnimations();
    if (token !== this._visibilityToken) {
      return;
    }
    if (this._keepShown) {
      await this.park(token);
      return;
    }
    await this.window.hide();
    // a show() may have been called while the window was hiding, don't schedule the close.
    if (this._destroyOnHide && token === this._visibilityToken) {
      debouncedClose();
    }
  }

  /**
   * Resolves once the finite animations/transitions triggered by the visibility change end.
   * Canceled animations (e.g. a transition reversed by a new show) also resolve it.
   */
  private async waitHideAnimations(): Promise<void> {
    // `getAnimations` forces a style recalc, so it already includes the ones just triggered
    const animations = globalThis.document
      .getAnimations()
      .filter((animation) => animation.effect?.getComputedTiming().iterations !== Infinity);
    if (animations.length === 0) {
      return;
    }

    let timeout: ReturnType<typeof setTimeout>;
    await Promise.race([
      Promise.allSettled(animations.map((animation) => animation.finished)),
      new Promise((resolve) => (timeout = setTimeout(resolve, HIDE_ANIMATION_MAX_MS))),
    ]);
    clearTimeout(timeout!);
  }
}
