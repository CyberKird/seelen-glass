<script lang="ts">
  import { invoke, SeelenCommand, Widget } from "@seelen-ui/lib";
  import type { Rect as PreviewRect } from "@seelen-ui/lib/types";
  import { Icon } from "libs/ui/svelte/components/Icon/index.ts";
  import { onMount, tick } from "svelte";
  import { emit, listen } from "@tauri-apps/api/event";
  import { t } from "./i18n/index.ts";
  import { previewState } from "./state.svelte.ts";
  import {
    contentViewport,
    LivePreviewController,
    type LivePreviewFrame,
    type LivePreviewStatus,
    visiblePreviewTargets,
  } from "./livePreview.ts";

  /** Closest a poured card comes to the edges of its stage (CSS px). */
  const STAGE_EDGE = 8;
  /** Keeps the card's base on the pill's flat top, clear of its rounded ends (CSS px). */
  const PILL_INSET = 14;

  const widget = Widget.getCurrent();

  let stageEl: HTMLDivElement;
  let glideEl: HTMLDivElement;
  let container: HTMLDivElement;
  let list: HTMLDivElement;
  /** Where the card sits in a poured stage (CSS px), and where it sat while shown (null = hidden). */
  let cardLeft = $state(0);
  let placedLeft: number | null = null;
  /** natural width (CSS px) of the card where it was last placed, to morph from */
  let placedWidth: number | null = null;
  /** ends a width morph in progress (the card is gliding to another icon) */
  let morphEnd: (() => void) | null = null;
  /** the running glide came near where it lands once: its spring overshoot no longer hides the pictures */
  let glideLanded = true;
  let shownWindows = "";
  let liveWindows = $state<string[]>([]);
  let previewChecked = $state(false);

  // Layout is measured only when something invalidates it (scroll, resize, new cards, trigger).
  let layoutDirty = true;
  let candidates: LivePreviewFrame["targets"] = [];
  let viewport: PreviewRect = { left: 0, top: 0, right: 0, bottom: 0 };
  let frame = 0;
  /**
   * DWM shows a new picture in the next composition, the webview its new title ~2 frames later: new
   * windows wait two frames so picture and title change together.
   */
  let settleFrames = 0;

  const live = new LivePreviewController({
    update: (session, frame) => invoke(SeelenCommand.UpdateWindowPreviews, { session, ...frame }),
    clear: (session) => invoke(SeelenCommand.ClearWindowPreviews, { session }),
  }, onLiveStatus);

  function onLiveStatus(status: LivePreviewStatus, sent: LivePreviewFrame): void {
    if (!status.visible) {
      // Shown by the lib but the native window is not visible yet: retry on the next frame.
      if (widget.visible) schedule();
      return;
    }
    previewChecked = true;
    if (status.live.join() !== liveWindows.join()) liveWindows = status.live;
    if (sent.targets.some((target) => !status.live.includes(target.id))) {
      previewState.enableSnapshotFallback();
    }
  }

  function schedule(): void {
    if (!frame) frame = requestAnimationFrame(render);
  }

  function invalidate(): void {
    layoutDirty = true;
    if (widget.visible) schedule();
  }

  function release(): void {
    cancelAnimationFrame(frame);
    frame = 0;
    live.clear();
  }

  function measure(): void {
    layoutDirty = false;
    const px = (value: number) => Math.round(value * devicePixelRatio);
    const content = contentViewport(list.getBoundingClientRect(), list);
    // a card growing to a new width clips its list at its edge: so must DWM
    const card = container.getBoundingClientRect();
    content.right = Math.min(content.right, card.right - container.clientLeft);
    // a card pouring out of the dock is partly below the window: DWM must not draw there
    viewport = {
      left: Math.max(0, Math.ceil(content.left * devicePixelRatio)),
      top: Math.max(0, Math.ceil(content.top * devicePixelRatio)),
      right: Math.min(px(innerWidth), Math.floor(content.right * devicePixelRatio)),
      bottom: Math.min(px(innerHeight), Math.floor(content.bottom * devicePixelRatio)),
    };
    candidates = Array.from(list.querySelectorAll<HTMLElement>("[data-preview-hwnd]"), (element) => {
      const rect = element.getBoundingClientRect();
      return {
        id: element.dataset.previewHwnd!,
        rect: { left: px(rect.left), top: px(rect.top), right: px(rect.right), bottom: px(rect.bottom) },
      };
    });
  }

  /** The card pours, glides or tucks: the native surfaces have to follow it every frame. */
  function cardMoving(): boolean {
    return [glideEl, container, list].some((element) =>
      element.getAnimations().some((animation) =>
        animation instanceof CSSTransition &&
        (animation.transitionProperty === "transform" || animation.transitionProperty === "opacity" ||
          animation.transitionProperty === "width") &&
        (animation.pending || animation.playState === "running")
      )
    );
  }

  function render(): void {
    frame = 0;
    if (!container) return;
    if (settleFrames > 0) {
      settleFrames--;
      schedule();
      return;
    }
    // the content fades in a beat after the glass (theme): the pictures fade with it
    const opacity = Math.round(
      Number(getComputedStyle(document.documentElement).opacity) * Number(getComputedStyle(list).opacity) * 255,
    );
    const moving = cardMoving();
    if (moving) layoutDirty = true;
    // A glide along the dock moves the card up to ~80 px a frame. DWM, the webview and the glass
    // plate each show a frame at their own latency, so a picture re-placed every frame drifts off
    // the card: it waits until the card is (nearly) where it lands.
    const far = Math.abs(new DOMMatrixReadOnly(getComputedStyle(glideEl).transform).m41) > 2;
    // only until it first arrives: hiding them again for the spring's overshoot made them blink
    if (!far) glideLanded = true;
    const gliding = far && !glideLanded;
    if (!widget.visible && opacity === 0) {
      release();
      return;
    }
    if (!previewState.liveEnabled) {
      // Performance mode: static snapshots only.
      release();
      liveWindows = [];
      previewChecked = true;
      previewState.enableSnapshotFallback();
      return;
    }
    if (layoutDirty) measure();
    live.update({ targets: visiblePreviewTargets(candidates, viewport), opacity: gliding ? 0 : opacity });
    // Follow show/hide fades and the card's motion frame by frame so the native surfaces stay on it.
    if (opacity < 255 || moving) schedule();
  }

  function onClickPreview(hwnd: string): void {
    invoke(SeelenCommand.WegToggleWindowState, { id: hwnd, wasFocused: false });
    widget.hide();
  }

  function onClosePreview(e: MouseEvent, hwnd: string): void {
    e.stopPropagation();
    invoke(SeelenCommand.WegCloseApp, { id: hwnd });
  }

  function onAuxClickPreview(e: MouseEvent, hwnd: string): void {
    if (e.button === 1) invoke(SeelenCommand.WegCloseApp, { id: hwnd });
  }

  /**
   * Gliding to an icon with a different number of windows, the card does not jump to its new
   * width: it grows (or shrinks) on the glide's spring, the list keeping its final layout inside
   * and the card's edge revealing it, so one thumbnail opens into two as one body.
   */
  function morphWidth(from: number | null, to: number): void {
    morphEnd?.();
    if (from === null || Math.abs(from - to) < 1) return;
    const style = getComputedStyle(container);
    // the inline width is the content box unless the theme sizes the border box
    const extra = style.boxSizing === "border-box"
      ? 0
      : parseFloat(style.paddingLeft) + parseFloat(style.paddingRight) +
        parseFloat(style.borderLeftWidth) + parseFloat(style.borderRightWidth);
    list.style.width = `${list.offsetWidth}px`;
    container.style.width = `${from - extra}px`;
    void container.offsetWidth;
    container.toggleAttribute("data-morph", true);
    container.style.width = `${to - extra}px`;
    const done = () => {
      container.removeEventListener("transitionend", onEnd);
      container.removeEventListener("transitioncancel", onEnd);
      container.toggleAttribute("data-morph", false);
      container.style.removeProperty("width");
      list.style.removeProperty("width");
      morphEnd = null;
      invalidate();
      reportCard();
    };
    const onEnd = (e: TransitionEvent) => {
      if (e.target === container && e.propertyName === "width") done();
    };
    container.addEventListener("transitionend", onEnd);
    container.addEventListener("transitioncancel", onEnd);
    morphEnd = done;
  }

  /**
   * Places the card over the hovered icon. When it is already out (moving from one icon to the
   * next), the card glides there on a spring instead of closing and opening again: it jumps to
   * its new place in layout and starts from the old one through a transform the theme animates.
   */
  async function placeCard(): Promise<void> {
    const stage = previewState.stage;
    if (!stage) {
      cardLeft = 0;
      placedLeft = null;
      return;
    }
    // the width it shows now: mid-morph that is the morph's current width, not the last target
    const shownWidth = container.hasAttribute("data-morph")
      ? container.getBoundingClientRect().width
      : placedWidth;
    await tick();
    morphEnd?.();
    const width = container.offsetWidth;
    // over the icon, but never past the ends of the pill (it would hang off the glass it pours from)
    const low = Math.max(STAGE_EDGE, stage.left + PILL_INSET);
    const high = Math.min(stage.width - STAGE_EDGE, stage.right - PILL_INSET) - width;
    const target = Math.round(
      high >= low ? Math.min(Math.max(stage.anchorX - width / 2, low), high) : (stage.left + stage.right - width) / 2,
    );
    const from = widget.visible ? placedLeft : null;
    placedLeft = target;
    placedWidth = width;
    if (from === null || Math.abs(from - target) < 0.5) {
      cardLeft = target;
      if (from !== null) morphWidth(shownWidth, width);
      reportCard();
      return;
    }
    glideLanded = false;
    glideEl.style.transition = "none";
    glideEl.style.transform = `translateX(${from - target}px)`;
    cardLeft = target;
    await tick();
    void glideEl.offsetWidth;
    glideEl.style.removeProperty("transition");
    glideEl.style.removeProperty("transform");
    morphWidth(shownWidth, width);
    invalidate();
    reportCard();
  }

  /** Tells the dock where the poured card rests (it keeps the dock up and leaves with it). */
  let reportedCard = "";
  function reportCard(): void {
    // always names the dock that opened it: every monitor's dock hears this
    const owner = previewState.owner ?? undefined;
    const card = widget.visible && previewState.stage
      ? { owner, left: cardLeft, width: container.offsetWidth, height: container.offsetHeight }
      : { owner, left: 0, width: 0, height: 0 };
    const key = JSON.stringify(card);
    if (key === reportedCard) return;
    reportedCard = key;
    emit("weg-preview://card", card).catch(console.error);
  }

  onMount(() => {
    // only the dock that opened the card sends it back (each monitor has its own dock)
    const ownedBy = (owner: string | null) => !owner || !previewState.owner || owner === previewState.owner;
    const unlistenDismiss = listen<string | null>("weg-preview://dismiss", ({ payload }) => {
      if (widget.visible && ownedBy(payload)) widget.hide();
    });
    // a context menu opens over the card: it goes in this frame, glass included (no sink)
    const unlistenDrop = listen<string | null>("weg-preview://drop", ({ payload }) => {
      if (!widget.visible || !ownedBy(payload)) return;
      const root = document.documentElement;
      root.toggleAttribute("data-preview-drop", true);
      void widget.hide().finally(() => root.toggleAttribute("data-preview-drop", false));
    });
    // the card, not its transparent stage, keeps the hovered popup open
    widget.setHoverArea((win) => {
      if (!previewState.stage) return win;
      const r = container.getBoundingClientRect();
      const d = devicePixelRatio;
      return {
        left: win.left + Math.round(r.left * d),
        top: win.top + Math.round(r.top * d),
        right: win.left + Math.round(r.right * d),
        bottom: win.top + Math.round(r.bottom * d),
      };
    });
    const observer = new ResizeObserver(() => {
      invalidate();
      reportCard();
    });
    observer.observe(container);
    observer.observe(list);
    const unsubscribe = widget.onVisibilityChange((visible) => {
      if (visible) {
        invalidate();
        reportCard();
        return;
      }
      placedLeft = null;
      placedWidth = null;
      morphEnd?.();
      shownWindows = "";
      reportCard();
      // The live pictures go at once, in the frame the card starts leaving: DWM shows them at its
      // own latency, so a picture that followed the sinking card stayed 1-2 frames after the glass
      // and the dock had gone (a ghost). The card is only glass and a title for its 90 ms exit.
      release();
    });
    return () => {
      observer.disconnect();
      unsubscribe();
      unlistenDismiss.then((unlisten) => unlisten()).catch(console.error);
      unlistenDrop.then((unlisten) => unlisten()).catch(console.error);
      release();
    };
  });

  // A persistent popup can be triggered for a different dock item without remounting.
  $effect(() => {
    if (!previewState.triggerCount) return;
    // Use the monitor's available height, not this autosized popup's own viewport height.
    container.style.setProperty(
      "--weg-preview-available-height",
      `${Math.max(160, Math.floor(screen.availHeight * 0.75))}px`,
    );
    // the same windows again (hovering the same icon): keep their live pictures, no blink
    const windows = previewState.currentInteractables.map((w) => w.id).join();
    if (windows !== shownWindows || !widget.visible) {
      live.clear();
      liveWindows = [];
      previewChecked = false;
      // measured: the webview shows a change ~2 frames after DWM does
      if (widget.visible) settleFrames = 2;
    }
    shownWindows = windows;
    invalidate();
    void placeCard();
  });

  // Performance mode changed while shown: switch between live surfaces and snapshots.
  $effect(() => {
    void previewState.liveEnabled;
    invalidate();
  });

  // Cards were added, removed or replaced: their rectangles moved.
  $effect(() => {
    if (previewState.currentInteractables.length === 0) {
      widget.hide();
      return;
    }
    invalidate();
  });

  $effect(() => {
    widget.ready();
  });
</script>

<div
  bind:this={stageEl}
  class="weg-preview-stage"
  data-poured={previewState.stage ? "" : undefined}
  style:width={previewState.stage ? `${previewState.stage.width}px` : undefined}
>
  <div
    bind:this={glideEl}
    class="weg-preview-glide"
    style:margin-left={previewState.stage ? `${cardLeft}px` : undefined}
  >
    <div bind:this={container} class="weg-item-preview-container slu-std-popover">
      <div bind:this={list} class="weg-item-preview-list" onscroll={invalidate}>
        {#each previewState.currentInteractables as win (win.id)}
          {@const preview = previewState.previews.value[win.id]}
          <div class="weg-item-preview">
            <div class="weg-item-preview-topbar">
              <div class="weg-item-preview-title">{win.title}</div>
              <button
                data-skin="transparent"
                aria-label={$t("preview.close_window")}
                onclick={(e) => onClosePreview(e, win.id)}
              >
                <Icon iconName="IoClose" />
              </button>
            </div>
            <button
              data-skin="transparent"
              class="weg-item-preview-image-container"
              data-preview-hwnd={win.id}
              aria-label={win.title}
              onclick={() => onClickPreview(win.id)}
              onauxclick={(e) => onAuxClickPreview(e, win.id)}
            >
              <!-- Live windows are composed natively by DWM over this area, which stays empty. -->
              {#if liveWindows.includes(win.id)}{:else if preview}
                <img class="weg-item-preview-image" src="data:image/webp;base64,{preview.data}" alt={win.title} />
              {:else}
                <div class="weg-preview-placeholder">
                  <Icon iconName="MdOutlinePreview" />
                  <span>{$t(previewChecked ? "preview.unavailable" : "preview.loading")}</span>
                </div>
              {/if}
            </button>
          </div>
        {/each}
      </div>
    </div>
  </div>
</div>
