<script lang="ts">
  import { onMount, tick } from "svelte";
  import { api, clock, dateTime, errorText, type SearchHit } from "../api";
  import { t } from "../i18n.svelte";
  import { app, timeline } from "../store.svelte";

  let { onopen }: { onopen: () => void } = $props();

  let query = $state("");
  let hits = $state<SearchHit[]>([]);
  let hasMore = $state(false);
  let searching = $state(false);
  let error = $state("");
  let selected = $state(0);
  let liveSessionId = $state<string | null>(null);
  let composing = $state(false);
  let opening = $state(false);
  let inputEl = $state<HTMLInputElement | undefined>();
  let listEl = $state<HTMLDivElement | undefined>();
  let seq = 0;
  let timer = 0;

  interface Row {
    hit: SearchHit;
    index: number;
  }
  interface Group {
    sessionId: string;
    title: string;
    startedAt: string;
    rows: Row[];
  }

  const groups = $derived.by(() => {
    const order: Group[] = [];
    const byId = new Map<string, Group>();
    for (const hit of hits) {
      let group = byId.get(hit.sessionId);
      if (!group) {
        group = { sessionId: hit.sessionId, title: hit.meetingTitle, startedAt: hit.startedAt, rows: [] };
        byId.set(hit.sessionId, group);
        order.push(group);
      } else if (!group.title && hit.meetingTitle) {
        group.title = hit.meetingTitle;
      }
      group.rows.push({ hit, index: 0 });
    }
    let index = 0;
    for (const group of order) {
      group.rows.sort((a, b) => a.hit.startMs - b.hit.startMs || a.hit.kind.localeCompare(b.hit.kind));
      for (const row of group.rows) row.index = index++;
    }
    return order;
  });
  const flat = $derived(groups.flatMap((g) => g.rows));

  function canOpen(hit: SearchHit): boolean {
    if (!app.running) return true;
    if (liveSessionId && hit.sessionId === liveSessionId) return true;
    return timeline.meeting?.isLive === true && timeline.meeting.id === hit.sessionId;
  }

  function showTime(hit: SearchHit): boolean {
    if (hit.kind === "caption" || hit.kind === "translation") return true;
    return hit.kind === "minutes" && hit.startMs > 0;
  }

  function schedule() {
    window.clearTimeout(timer);
    seq += 1;
    const q = query.trim();
    if (!q) {
      hits = [];
      hasMore = false;
      error = "";
      searching = false;
      return;
    }
    searching = true;
    timer = window.setTimeout(() => {
      void run(0, false);
    }, 180);
  }

  async function run(offset: number, append: boolean) {
    const q = query.trim();
    const token = ++seq;
    if (!q) return;
    searching = true;
    error = "";
    try {
      const page = await api.searchMeetings(q, offset);
      if (token !== seq || query.trim() !== q) return;
      hits = append ? hits.concat(page.hits) : page.hits;
      hasMore = page.hasMore;
      liveSessionId = page.liveSessionId;
      if (!append) selected = 0;
    } catch (e) {
      if (token !== seq) return;
      error = errorText(e);
      if (!append) hits = [];
    } finally {
      if (token === seq) searching = false;
    }
  }

  function move(delta: number) {
    const n = flat.length;
    if (!n) return;
    selected = Math.min(n - 1, Math.max(0, selected + delta));
    queueMicrotask(() => listEl?.querySelector(`[data-i="${selected}"]`)?.scrollIntoView({ block: "nearest" }));
  }

  async function openHit(hit: SearchHit) {
    if (opening || !canOpen(hit)) return;
    opening = true;
    onopen();
    try {
      if (timeline.meeting?.id !== hit.sessionId) await timeline.load(hit.sessionId);
      await tick();
      if (hit.kind === "minutes") timeline.view = "minutes";
      else if (hit.kind === "speaker") timeline.view = "captions";
      else timeline.jump(hit.startMs);
      app.closeSearch();
    } catch (e) {
      app.fail(e);
      opening = false;
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      app.closeSearch();
      return;
    }
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      e.stopPropagation();
      move(e.key === "ArrowDown" ? 1 : -1);
      return;
    }
    if (e.key === "Enter") {
      const row = flat[selected];
      if (!row) return;
      e.preventDefault();
      e.stopPropagation();
      void openHit(row.hit);
    }
  }

  function onInput() {
    if (composing) return;
    schedule();
  }

  onMount(() => {
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.clearTimeout(timer);
    };
  });

  $effect(() => {
    app.searchNonce;
    void tick().then(() => {
      inputEl?.focus();
      inputEl?.select();
    });
  });
</script>

<div class="backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && app.closeSearch()}>
  <div class="panel card" role="dialog" aria-modal="true" aria-label={t("Search.Open")}>
    <input
      bind:this={inputEl}
      bind:value={query}
      placeholder={t("Search.Placeholder")}
      aria-label={t("Search.Placeholder")}
      spellcheck="false"
      oninput={onInput}
      oncompositionstart={() => (composing = true)}
      oncompositionend={() => {
        composing = false;
        schedule();
      }}
    />
    {#if app.running}
      <p class="notice warn small banner">{t("Search.LiveOnly")}</p>
    {/if}
    <div class="results" bind:this={listEl}>
      {#if error}
        <p class="notice bad small pad">{error}</p>
      {:else if hits.length === 0 && searching}
        <p class="muted small pad">{t("Search.Searching")}</p>
      {:else if hits.length === 0 && query.trim()}
        <p class="muted small pad">{t("Search.Empty")}</p>
      {/if}
      {#each groups as group (group.sessionId)}
        <section>
          <h3>
            <span>{group.title || dateTime(group.startedAt)}</span>
            {#if group.title}<span class="small muted">{dateTime(group.startedAt)}</span>{/if}
            {#if liveSessionId === group.sessionId}<span class="chip live">{t("Home.LiveBadge")}</span>{/if}
          </h3>
          {#each group.rows as row (row.hit.kind + row.hit.sourceId + row.hit.section)}
            <button
              class="hit"
              class:on={row.index === selected}
              data-i={row.index}
              disabled={!canOpen(row.hit)}
              title={canOpen(row.hit) ? "" : t("Search.LiveOnly")}
              onmouseenter={() => (selected = row.index)}
              onmousedown={(e) => e.preventDefault()}
              onclick={() => openHit(row.hit)}
            >
              <span class="meta">
                <span class="chip">{t("Search.Kind." + row.hit.kind)}</span>
                {#if row.hit.section}<span class="small muted">{t("Search.Section." + row.hit.section)}</span>{/if}
                {#if showTime(row.hit)}<span class="mono faint">{clock(row.hit.startMs)}</span>{/if}
                {#if row.hit.speakerName}<span class="small">{row.hit.speakerName}</span>{/if}
              </span>
              <p class="snip">{row.hit.before}{#if row.hit.matched}<mark>{row.hit.matched}</mark>{/if}{row.hit.after}</p>
            </button>
          {/each}
        </section>
      {/each}
    </div>
    {#if hasMore || (searching && hits.length > 0)}
      <footer>
        {#if searching && hits.length > 0}<span class="small muted">{t("Search.Searching")}</span>{/if}
        <span class="spacer"></span>
        {#if hasMore}
          <button class="ghost small" disabled={searching} onclick={() => run(hits.length, true)}>{t("Search.More")}</button>
        {/if}
      </footer>
    {/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 80;
    background: rgba(29, 27, 24, 0.32);
    display: flex;
    justify-content: center;
    padding-top: 12vh;
  }
  .panel {
    width: min(680px, calc(100vw - 48px));
    max-height: min(640px, 72vh);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    box-shadow: 0 16px 48px rgba(0, 0, 0, 0.22);
    align-self: flex-start;
  }
  input {
    width: 100%;
    border: 0;
    border-bottom: 1px solid var(--line);
    border-radius: 0;
    font-size: 16px;
    padding: 14px 16px;
  }
  input:focus {
    outline: none;
  }
  .banner {
    margin: 10px 12px 0;
  }
  .results {
    overflow: auto;
    min-height: 0;
  }
  .pad {
    padding: 14px 16px;
  }
  h3 {
    position: sticky;
    top: 0;
    display: flex;
    align-items: baseline;
    gap: 8px;
    padding: 8px 16px 4px;
    background: var(--surface);
    font-size: 13px;
  }
  button.hit {
    display: grid;
    gap: 2px;
    width: 100%;
    text-align: left;
    border: 0;
    border-radius: 0;
    background: transparent;
    padding: 8px 16px;
    white-space: normal;
  }
  button.hit:hover:not(:disabled) {
    background: var(--surface-2);
  }
  button.hit.on,
  button.hit.on:hover:not(:disabled) {
    background: var(--accent-soft);
  }
  .meta {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .snip {
    line-height: 1.45;
  }
  mark {
    background: #f3e2a6;
    color: inherit;
    border-radius: 2px;
    padding: 0 1px;
  }
  footer {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    border-top: 1px solid var(--line);
  }
  .spacer {
    flex: 1;
  }
</style>
