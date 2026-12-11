<script lang="ts">
  import type { Snippet } from "svelte";

  let {
    title,
    width = 520,
    onclose,
    children,
    actions,
  }: { title: string; width?: number; onclose: () => void; children: Snippet; actions?: Snippet } = $props();

  function keydown(e: KeyboardEvent) {
    if (e.key === "Escape") onclose();
  }
</script>

<svelte:window onkeydown={keydown} />

<div class="backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && onclose()}>
  <div class="dialog card" role="dialog" aria-modal="true" aria-label={title} style="width: min({width}px, calc(100vw - 48px))">
    <header>
      <h2>{title}</h2>
    </header>
    <div class="body">
      {@render children()}
    </div>
    {#if actions}
      <footer class="row">
        <span class="spacer"></span>
        {@render actions()}
      </footer>
    {/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgba(29, 27, 24, 0.32);
    display: grid;
    place-items: center;
    z-index: 50;
  }
  .dialog {
    max-height: calc(100vh - 48px);
    display: grid;
    grid-template-rows: auto 1fr auto;
    box-shadow: 0 12px 48px rgba(0, 0, 0, 0.2);
  }
  header {
    padding: 16px 20px 8px;
  }
  .body {
    padding: 8px 20px 12px;
    overflow: auto;
    display: grid;
    gap: 12px;
    align-content: start;
  }
  footer {
    padding: 12px 20px 16px;
    border-top: 1px solid var(--line);
  }
</style>
