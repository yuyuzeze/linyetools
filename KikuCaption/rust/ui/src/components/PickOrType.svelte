<script lang="ts">
  // A drop-down of known values that still takes any other value: "Other…" turns it into a text
  // box. (An <input list> only offers the entries matching what is typed, so with a value in it
  // the list showed that one entry and looked like a single choice.)
  import { t } from "../i18n.svelte";

  let {
    value = $bindable(""),
    options,
    labels = {},
    emptyLabel = "",
  }: { value: string; options: readonly string[]; labels?: Record<string, string>; emptyLabel?: string } = $props();

  const OTHER = "\u0000other";
  let typing = $state(false);
  const known = $derived(options.includes(value));

  function label(v: string): string {
    const name = labels[v];
    return name ? `${v}（${name}）` : v;
  }

  function pick(v: string) {
    if (v === OTHER) {
      typing = true;
    } else {
      typing = false;
      value = v;
    }
  }
</script>

{#if typing || options.length === 0}
  <span class="row pick">
    <input class="grow" bind:value placeholder={emptyLabel} />
    {#if options.length > 0}
      <button type="button" class="ghost small" title={t("Api.PickFromList")} onclick={() => (typing = false)}>▾</button>
    {/if}
  </span>
{:else}
  <select {value} onchange={(e) => pick((e.currentTarget as HTMLSelectElement).value)}>
    <option value="">{emptyLabel || "—"}</option>
    {#if value && !known}<option value={value}>{value}</option>{/if}
    {#each options as o (o)}<option value={o}>{label(o)}</option>{/each}
    <option value={OTHER}>{t("Api.OtherValue")}</option>
  </select>
{/if}

<style>
  .pick {
    gap: 4px;
  }
</style>
