<script lang="ts">
  import Shell from "./views/Shell.svelte";
  import Overlay from "./views/Overlay.svelte";
  import Playback from "./views/Playback.svelte";

  // One bundle, three windows: the overlay and playback windows load index.html?view=….
  const params = new URLSearchParams(location.search);
  const view = params.get("view");
  const session = params.get("session");
</script>

{#if view === "overlay"}
  <Overlay />
{:else if view === "playback"}
  <Playback initialSession={session} />
{:else}
  <Shell />
{/if}
