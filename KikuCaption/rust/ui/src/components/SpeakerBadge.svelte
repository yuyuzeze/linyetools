<script lang="ts">
  import { speakerColor, speakerLabel } from "../speaker";

  let { speaker }: { speaker?: string | null } = $props();
  const color = $derived(speakerColor(speaker));
</script>

{#if speaker}
  <span class="spk" style="background: {color}">{speakerLabel(speaker)}</span>
{/if}

<style>
  .spk {
    display: inline-block;
    color: #fff;
    font-size: 11px;
    font-weight: 650;
    line-height: 1.45;
    padding: 0 6px;
    border-radius: 999px;
    margin-right: 6px;
    vertical-align: 1px;
    letter-spacing: 0.01em;
    text-shadow: none;
  }
</style>
