<script lang="ts">
  import { invoke, SeelenCommand } from "@seelen-ui/lib";
  import { Alignment, type ContextMenuItem } from "@seelen-ui/lib/types";
  import { Icon } from "libs/ui/svelte/components/Icon";
  import { state } from "./state.svelte";

  interface SubmenuProps {
    item: Extract<ContextMenuItem, { type: "Submenu" }>;
  }

  let { item }: SubmenuProps = $props();

  // a submenu opens at the cursor: it must not inherit the anchor its parent was poured from
  function withoutAnchor(meta: unknown): unknown {
    if (!meta || typeof meta !== "object" || Array.isArray(meta) || !("anchor" in meta)) return meta;
    const { anchor: _anchor, ...rest } = meta as Record<string, unknown>;
    return rest;
  }

  function handleClick() {
    invoke(SeelenCommand.TriggerContextMenu, {
      menu: {
        identifier: item.identifier,
        items: item.items,
        alignX: Alignment.Start,
        alignY: state.data?.alignY,
        meta: withoutAnchor(state.data?.meta),
      },
      forwardTo: state.forwardTo || state.owner,
    });
  }
</script>

<button class="menu-item" data-skin="transparent" onclick={handleClick}>
  {#if item.icon?.startsWith("http://asset.localhost")}
    <img class="menu-item-img-icon" src={item.icon} alt="" />
  {:else}
    <Icon iconName={item.icon as any} />
  {/if}
  <span class="menu-item-label">{item.label}</span>
  <Icon class="menu-item-chevron" iconName="IoChevronForward" />
</button>
