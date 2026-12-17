<script lang="ts">
  import { portal } from "../portal";

  export interface ContextMenuItem {
    label: string;
    danger?: boolean;
    disabled?: boolean;
    onSelect: () => void;
  }

  let { x, y, items, onclose }: { x: number; y: number; items: ContextMenuItem[]; onclose: () => void } = $props();

  let menu = $state<HTMLDivElement | null>(null);
  let left = $state(0);
  let top = $state(0);
  let ready = $state(false);

  function clamp() {
    const el = menu;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const pad = 8;
    const maxLeft = Math.max(pad, window.innerWidth - rect.width - pad);
    const maxTop = Math.max(pad, window.innerHeight - rect.height - pad);
    left = Math.min(Math.max(pad, x), maxLeft);
    top = Math.min(Math.max(pad, y), maxTop);
  }

  function outside(e: Event) {
    const target = e.target;
    if (menu && target instanceof Node && menu.contains(target)) return;
    onclose();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key !== "Escape") return;
    e.preventDefault();
    onclose();
  }

  function choose(item: ContextMenuItem) {
    if (item.disabled) return;
    item.onSelect();
    onclose();
  }

  // Re-clamp when the anchor moves (a second right-click updates x/y without remounting).
  $effect(() => {
    void x;
    void y;
    void menu;
    if (!menu) return;
    clamp();
    ready = true;
  });

  $effect(() => {
    const close = onclose;
    const capture = { capture: true };
    const dismiss = () => close();
    document.addEventListener("pointerdown", outside, capture);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", dismiss, capture);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("pointerdown", outside, capture);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", dismiss, capture);
      window.removeEventListener("blur", dismiss);
    };
  });
</script>

<div
  bind:this={menu}
  class="menu"
  class:ready
  role="menu"
  tabindex="-1"
  style="left: {left}px; top: {top}px"
  use:portal
  oncontextmenu={(e) => e.preventDefault()}
>
  {#each items as item}
    <button type="button" role="menuitem" class:danger={item.danger} disabled={item.disabled} onclick={() => choose(item)}>
      {item.label}
    </button>
  {/each}
</div>

<style>
  .menu {
    position: fixed;
    z-index: 40;
    min-width: 168px;
    padding: 4px;
    display: grid;
    gap: 2px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 8px;
    box-shadow: var(--shadow);
    visibility: hidden;
  }
  .menu.ready {
    visibility: visible;
  }
  button {
    width: 100%;
    text-align: left;
    border: 0;
    background: transparent;
    padding: 6px 10px;
    border-radius: 6px;
  }
  button.danger {
    color: var(--danger);
  }
  button:hover:not(:disabled) {
    background: var(--surface-2);
    border: 0;
  }
</style>
