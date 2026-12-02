<script lang="ts">
  import { Widget } from "@seelen-ui/lib";
  import { state } from "./state.svelte";
  import MenuItem from "./MenuItem.svelte";
  import Submenu from "./Submenu.svelte";

  $effect(() => {
    Widget.getCurrent().ready();
  });

  // opened with an anchor (e.g. resting on the dock over the clicked icon): the theme pours it out
  const poured = $derived.by(() => {
    const meta = state.data?.meta as { anchor?: unknown } | null | undefined;
    return !!meta && typeof meta === "object" && !!meta.anchor;
  });
</script>

<div class="slu-std-popover context-menu" data-poured={poured ? "" : undefined}>
  {#each state.data?.items || [] as item}
    {#if item.type === "Separator"}
      <hr />
    {:else if item.type === "Item"}
      <MenuItem {item} />
    {:else if item.type === "Submenu"}
      <Submenu {item} />
    {/if}
  {/each}
</div>
