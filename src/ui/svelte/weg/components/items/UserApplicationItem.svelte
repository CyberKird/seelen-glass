<script lang="ts">
  import { triggerDockMenu } from "../../dockMenu.anchor.ts";
  import { invoke, SeelenCommand } from "@seelen-ui/lib";
  import { type UserAppWindow, WegMiddleClickAction, WindowAttention } from "@seelen-ui/lib/types";
  import { FileIcon } from "libs/ui/svelte/components/Icon/index.ts";
  import { t } from "../../i18n/index.ts";
  import type { AppOrFileWegItem } from "../../types.ts";
  import { settingsState } from "../../state/settings.svelte.ts";
  import { focused, windowsState } from "../../state/windows.svelte.ts";
  import { getUserApplicationContextMenu, launchItem } from "../../appMenu.ts";
  import { registerPreviewItem } from "../../previewWidget.ts";
  import { previewClick, previewPress } from "../../state/previewHover.svelte.ts";
  import { CssHandled } from "libs/ui/svelte/utils/animations.ts";
  import { getBadge } from "../../state/badge.svelte.ts";
  import Icon from "libs/ui/svelte/components/Icon/Icon.svelte";

  interface Props {
    item: AppOrFileWegItem;
    windows: UserAppWindow[];
  }

  let { item, windows }: Props = $props();

  const settings = $derived(settingsState.value as any);

  const badge = $derived(getBadge(item, windows));

  const itemLabel = $derived(
    settings?.showWindowTitle && windows.length ? windows[0]!.title : null,
  );
  const isFocused = $derived(windows.some((w) => w.id === focused.value?.id));
  const isFlashing = $derived(windows.some((w) => w.attention === WindowAttention.Flashing));
  const needsAttention = $derived(
    isFlashing || windows.some((w) => w.attention === WindowAttention.Highlighted),
  );

  let itemEl: HTMLDivElement | null = $state(null);
  // The preview follows the cursor through the dock's hover state machine (previewHover.ts), from
  // the real cursor against this element's rectangle: no pointerenter/leave timers here.
  $effect(() => {
    const el = itemEl;
    if (!el) return;
    return registerPreviewItem(item.id, { el, windows: () => windows });
  });

  function onPointerDown(e: PointerEvent) {
    // a click on an app with several windows opens its card (onClick); any other press closes it
    if (e.button === 0 && windows.length > 1) return;
    previewPress(item.id, e.button === 2);
  }

  function onClick() {
    if (windows.length > 1) {
      // a click-opened card is a hover card too: it follows the cursor like any other
      previewClick(item.id);
      return;
    }

    const win = windows[0];
    if (!win) {
      launchItem(item, false);
    } else {
      invoke(SeelenCommand.WegToggleWindowState, {
        id: win.id,
        wasFocused: windowsState.delayedFocused?.id === win.id,
      });
    }
  }

  function onAuxClick(e: MouseEvent) {
    if (e.button !== 1) return;
    if (settings?.middleClickAction === WegMiddleClickAction.OpenNewInstance) {
      launchItem(item, false);
    } else {
      const win = windows[0];
      if (win) invoke(SeelenCommand.WegCloseApp, { id: win.id });
    }
  }

  function onContextMenu(e: MouseEvent) {
    e.stopPropagation();
    triggerDockMenu(getUserApplicationContextMenu($t, item, windows), e.currentTarget as HTMLElement);
  }
</script>

<div
  bind:this={itemEl}
  role="menu"
  tabindex="0"
  class="weg-item-overlay"
  onpointerdown={onPointerDown}
>
  <div
    role="menuitem"
    tabindex="0"
    class="weg-item"
    data-tooltip={windows.length ? undefined : item.displayName}
    data-tooltip-origin-y={settingsState.tooltipOrigin.y}
    data-tooltip-origin-x={settingsState.tooltipOrigin.x}
    data-tooltip-align-x={settingsState.popupAlignX}
    data-tooltip-align-y={settingsState.popupAlignY}
    onclick={onClick}
    onauxclick={onAuxClick}
    oncontextmenu={onContextMenu}
    onkeypress={() => {}}
  >
    <FileIcon class="weg-item-icon" path={item.relaunch?.icon || item.path} umid={item.umid} />
    {#if itemLabel}
      <div class="weg-item-title">{itemLabel}</div>
    {/if}

    {#if needsAttention}
      <div
        class="weg-item-attention-indicator"
        class:weg-item-attention-indicator-flashing={isFlashing}
      >
      </div>
    {/if}
  </div>

  {#if badge}
    <div class="weg-item-badge" transition:CssHandled>
      {#if badge.type === "count"}
        {badge.count}
      {:else if badge.type === "color"}
        <div class="weg-item-badge-color" style:background-color={badge.color}></div>
      {:else if badge.type === "icon"}
        <Icon name={badge.name} />
      {:else if badge.type === "image"}
        <img src={badge.src} alt="" />
      {/if}
    </div>
  {/if}

  {#if settings?.showInstanceCounter && windows.length > 1}
    <div class="weg-item-instance-counter-badge" transition:CssHandled>
      {windows.length}
    </div>
  {/if}

  {#if !settings?.showWindowTitle}
    <div
      class="weg-item-open-sign"
      class:weg-item-open-sign-active={windows.length > 0}
      class:weg-item-open-sign-focused={isFocused}
      class:weg-item-open-sign-attention={needsAttention}
    >
    </div>
  {/if}
</div>

<style>
  .weg-item-badge-color {
    width: 100%;
    height: 100%;
  }
</style>
