<script lang="ts">
  import { tick } from "svelte";
  import { clock } from "../api";
  import ContextMenu, { type ContextMenuItem } from "./ContextMenu.svelte";
  import SpeakerBadge from "./SpeakerBadge.svelte";
  import { t } from "../i18n.svelte";
  import { speakerLabel, speakerName, speakerNumber } from "../speaker";
  import { timeline, type Entry } from "../store.svelte";

  let {
    entries,
    partial = "",
    partialActive = false,
    partialSpeaker = null,
    showTranslation = true,
    live = false,
    speakerNames = {},
    onrename,
    onspeaker,
    ondelete,
  }: {
    entries: Entry[];
    partial?: string;
    partialActive?: boolean;
    partialSpeaker?: string | null;
    showTranslation?: boolean;
    live?: boolean;
    speakerNames?: Record<string, string>;
    onrename?: (speaker: string, name: string | null) => void;
    /** Moves a line to another speaker label. Without it (and `ondelete`) lines have no menu. */
    onspeaker?: (entry: Entry, label: string) => void;
    ondelete?: (entry: Entry) => void;
  } = $props();

  let menu = $state<{ x: number; y: number; entry: Entry } | null>(null);

  function openMenu(e: MouseEvent, entry: Entry) {
    if (!onspeaker && !ondelete) return;
    e.preventDefault();
    menu = { x: e.clientX, y: e.clientY, entry };
  }

  /** S1, S2, … seen in this meeting or named for it, in number order. */
  const labels = $derived.by(() => {
    const seen = new Set<string>();
    for (const e of entries) if (e.speaker && speakerNumber(e.speaker) != null) seen.add(e.speaker);
    for (const k of Object.keys(speakerNames)) if (speakerNumber(k) != null) seen.add(k);
    return [...seen].sort((a, b) => speakerNumber(a)! - speakerNumber(b)!);
  });

  function shown(label: string): string {
    const name = speakerName(label, speakerNames);
    return name ? `${name}（${speakerLabel(label)}）` : speakerLabel(label);
  }

  function menuItems(entry: Entry): ContextMenuItem[] {
    const items: ContextMenuItem[] = [];
    if (onspeaker) {
      const set = onspeaker;
      for (const label of labels) {
        if (label !== entry.speaker) items.push({ label: t("Caption.MoveTo", shown(label)), onSelect: () => set(entry, label) });
      }
      // During a live meeting new labels belong to the speaker tracker.
      if (!live) {
        const next = `S${labels.reduce((m, l) => Math.max(m, speakerNumber(l)!), 0) + 1}`;
        items.push({ label: t("Caption.NewSpeaker", speakerLabel(next)), onSelect: () => set(entry, next) });
      }
    }
    if (ondelete) {
      const del = ondelete;
      items.push({ label: t("Caption.Delete"), danger: true, onSelect: () => del(entry) });
    }
    return items;
  }

  let scroller: HTMLDivElement | undefined = $state();
  let atBottom = $state(true);
  let unseen = $state(0);
  let lastCount = 0;

  function onscroll() {
    if (!scroller) return;
    atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 40;
    if (atBottom) unseen = 0;
  }

  async function toBottom() {
    await tick();
    if (scroller) scroller.scrollTop = scroller.scrollHeight;
    atBottom = true;
    unseen = 0;
  }

  // New lines: follow them while the reader is at the bottom, otherwise count them.
  $effect(() => {
    const count = entries.length;
    const added = count - lastCount;
    lastCount = count;
    if (added < 0 || (added > 0 && atBottom) || added === count) {
      toBottom();
    } else if (added > 0) {
      unseen += added;
    }
  });

  // A jump from the minutes: scroll to the line at that time and highlight it for a moment.
  let focusedId = $state<string | null>(null);
  $effect(() => {
    const focus = timeline.focus;
    if (!focus || !scroller) return;
    timeline.focus = null;
    let hit: Entry | undefined;
    for (const e of entries) {
      if (e.startMs > focus.ms) break;
      hit = e;
    }
    hit ??= entries[0];
    if (!hit) return;
    const id = hit.id;
    focusedId = id;
    // After the follow-to-bottom scrolls of a fresh mount (they settle on microtasks).
    setTimeout(() => {
      scroller?.querySelector(`[data-id="${id}"]`)?.scrollIntoView({ block: "center" });
      onscroll();
    }, 0);
    setTimeout(() => {
      if (focusedId === id) focusedId = null;
    }, 2500);
  });

  // The partial line grows in place; keep it visible while following.
  $effect(() => {
    partial;
    partialActive;
    if (atBottom) toBottom();
  });
</script>

<div class="timeline">
  <div class="scroller" bind:this={scroller} {onscroll}>
    {#if entries.length === 0 && !partialActive}
      <div class="empty">
        <h3>{t("Timeline.EmptyTitle")}</h3>
        {#if !live}<p class="muted">{t("Timeline.EmptyHint")}</p>{/if}
      </div>
    {/if}
    {#each entries as entry (entry.id)}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <article
        class="line"
        class:focused={focusedId === entry.id}
        class:menu-on={menu?.entry.id === entry.id}
        data-id={entry.id}
        oncontextmenu={(e) => openMenu(e, entry)}
      >
        <time class="mono faint">{clock(entry.startMs)}</time>
        <div class="text">
          <p class="original"><SpeakerBadge speaker={entry.speaker} name={speakerName(entry.speaker, speakerNames)} editable={!!onrename} {onrename} />{entry.text}</p>
          {#if showTranslation}
            {#if entry.translationState === "translated" && entry.translation}
              <p class="translation">{entry.translation}</p>
            {:else if entry.translationState === "translating"}
              <p class="translation pending">{t("Timeline.Translating")}</p>
            {:else if entry.translationState === "failed"}
              <p class="translation failed">{t("Timeline.TranslationFailed")}</p>
            {/if}
          {/if}
        </div>
      </article>
    {/each}
    {#if partialActive}
      <article class="line partial">
        <time class="mono faint">…</time>
        <div class="text">
          {#if partial}
            <p class="original"><SpeakerBadge speaker={partialSpeaker} name={speakerName(partialSpeaker, speakerNames)} editable={!!onrename} {onrename} /><span class="label">{t("Timeline.Recognizing")}</span>{partial}</p>
          {:else}
            <p class="original activity">{t("Timeline.Transcribing")}</p>
          {/if}
        </div>
      </article>
    {/if}
  </div>
  {#if menu}
    <ContextMenu x={menu.x} y={menu.y} items={menuItems(menu.entry)} onclose={() => (menu = null)} />
  {/if}
  {#if unseen > 0}
    <button class="new primary" onclick={toBottom}>{t("Timeline.NewMessages", unseen)}</button>
  {/if}
</div>

<style>
  .timeline {
    position: relative;
    min-height: 0;
    display: grid;
  }
  .scroller {
    overflow: auto;
    padding: 6px 4px 12px;
    scroll-behavior: auto;
  }
  .empty {
    display: grid;
    gap: 6px;
    place-content: center;
    text-align: center;
    min-height: 220px;
  }
  .line {
    display: grid;
    grid-template-columns: 64px 1fr;
    gap: 10px;
    padding: 8px 10px;
    border-radius: 8px;
  }
  .line:hover,
  .line.menu-on {
    background: var(--surface-2);
  }
  .line.focused {
    background: var(--accent-soft);
    transition: background 0.3s;
  }
  time {
    padding-top: 3px;
  }
  .original {
    font-size: 16px;
    line-height: 1.55;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .translation {
    margin-top: 2px;
    color: #2b5d8a;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .translation.pending {
    color: var(--faint);
    font-size: 13px;
  }
  .translation.failed {
    color: var(--warn);
    font-size: 13px;
  }
  .partial .original {
    color: var(--muted);
  }
  .activity {
    color: var(--faint);
    font-style: italic;
  }
  .label {
    font-size: 12px;
    color: var(--faint);
    margin-right: 6px;
  }
  .new {
    position: absolute;
    left: 50%;
    bottom: 14px;
    transform: translateX(-50%);
    box-shadow: var(--shadow);
    border-radius: 999px;
  }
</style>
