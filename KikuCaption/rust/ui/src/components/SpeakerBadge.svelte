<script lang="ts" module>
  let openSeq = 0;
  /** One editor at a time, shared by every badge in this window. */
  let openId = $state(0);
</script>

<script lang="ts">
  import { t } from "../i18n.svelte";
  import { portal } from "../portal";
  import { speakerColor, speakerLabel, speakerNumber } from "../speaker";

  let {
    speaker,
    name = null,
    editable = false,
    onrename,
  }: {
    speaker?: string | null;
    name?: string | null;
    editable?: boolean;
    onrename?: (speaker: string, name: string | null) => void;
  } = $props();

  const color = $derived(speakerColor(speaker));
  const custom = $derived(name?.trim() ?? "");
  const shown = $derived(custom || speakerLabel(speaker));
  const canEdit = $derived(!!editable && !!speaker && speakerNumber(speaker) != null && !!onrename);
  const mine = ++openSeq;

  let anchor = $state<HTMLButtonElement | null>(null);
  let pop = $state<HTMLDivElement | null>(null);
  let input = $state<HTMLInputElement | null>(null);
  let draft = $state("");
  let left = $state(0);
  let top = $state(0);
  let placed = $state(false);
  const editing = $derived(openId === mine);

  function place(): boolean {
    const el = anchor;
    const box = pop;
    if (!el || !box) return false;
    const r = el.getBoundingClientRect();
    const b = box.getBoundingClientRect();
    const pad = 8;
    const maxLeft = Math.max(pad, window.innerWidth - b.width - pad);
    left = Math.min(Math.max(pad, r.left), maxLeft);
    let y = r.bottom + 6;
    if (y + b.height > window.innerHeight - pad) y = Math.max(pad, r.top - b.height - 6);
    top = y;
    return true;
  }

  function openEditor(e: MouseEvent) {
    if (!canEdit || !speaker) return;
    e.preventDefault();
    e.stopPropagation();
    if (openId === mine) {
      openId = 0;
      return;
    }
    draft = custom;
    placed = false;
    openId = mine;
  }

  function close() {
    if (openId === mine) openId = 0;
  }

  function save() {
    if (!speaker || !onrename) return;
    const next = draft.trim();
    const label = speaker;
    close();
    if (next === custom) return;
    onrename(label, next ? next : null);
  }

  function restore() {
    if (!speaker || !onrename || !custom) return;
    const label = speaker;
    close();
    onrename(label, null);
  }

  function onDraftKey(e: KeyboardEvent) {
    if (e.key === "Enter") {
      e.preventDefault();
      save();
    }
  }

  $effect(() => {
    if (!editing) return;
    const capture = { capture: true };
    const outside = (e: Event) => {
      const target = e.target;
      if (!(target instanceof Node)) {
        close();
        return;
      }
      if (pop?.contains(target) || anchor?.contains(target)) return;
      close();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || openId !== mine) return;
      e.preventDefault();
      close();
    };
    const onScroll = () => {
      const el = anchor;
      if (!el) {
        close();
        return;
      }
      const r = el.getBoundingClientRect();
      const out = r.bottom < 0 || r.top > window.innerHeight || r.right < 0 || r.left > window.innerWidth;
      if (out) close();
      else place();
    };
    if (place()) placed = true;
    input?.focus({ preventScroll: true });
    input?.select();
    document.addEventListener("pointerdown", outside, capture);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", onScroll, capture);
    window.addEventListener("blur", close);
    return () => {
      document.removeEventListener("pointerdown", outside, capture);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", onScroll, capture);
      window.removeEventListener("blur", close);
    };
  });
</script>

{#if speaker}
  {#if canEdit}
    <button
      type="button"
      class="spk"
      style="background: {color}"
      title={custom ? `${shown} · ${speakerLabel(speaker)}` : t("Speaker.Hint")}
      aria-label={t("Speaker.Rename")}
      bind:this={anchor}
      onclick={openEditor}
      oncontextmenu={openEditor}
    >{shown}</button>
  {:else}
    <span class="spk" style="background: {color}">{shown}</span>
  {/if}
{/if}

{#if editing}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="pop"
    class:placed
    style="left: {left}px; top: {top}px"
    bind:this={pop}
    use:portal
    oncontextmenu={(e) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
      e.preventDefault();
    }}
  >
    <input
      bind:this={input}
      bind:value={draft}
      type="text"
      maxlength="40"
      placeholder={speakerLabel(speaker)}
      aria-label={t("Speaker.Rename")}
      autocomplete="off"
      onkeydown={onDraftKey}
    />
    <div class="actions">
      <button type="button" class="ghost" disabled={!custom} onclick={restore}>{t("Speaker.Restore")}</button>
      <button type="button" class="primary" onclick={save}>{t("Common.Confirm")}</button>
    </div>
  </div>
{/if}

<style>
  .spk {
    display: inline-block;
    max-width: 16em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: #fff;
    font-size: 11px;
    font-weight: 650;
    line-height: 1.45;
    padding: 0 6px;
    border: 0;
    border-radius: 999px;
    margin-right: 6px;
    vertical-align: 1px;
    letter-spacing: 0.01em;
    text-shadow: none;
  }
  button.spk {
    cursor: pointer;
  }
  button.spk:hover {
    border: 0;
    filter: brightness(1.08);
  }
  .pop {
    position: fixed;
    z-index: 40;
    width: 220px;
    padding: 8px;
    display: grid;
    gap: 8px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 10px;
    box-shadow: var(--shadow);
    visibility: hidden;
  }
  .pop.placed {
    visibility: visible;
  }
  input {
    width: 100%;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
  }
</style>
