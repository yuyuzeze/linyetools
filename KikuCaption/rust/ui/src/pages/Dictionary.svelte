<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorText, type Dictionary } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app } from "../store.svelte";
  import Modal from "../components/Modal.svelte";

  // Limits enforced by kiku-config / kiku-core (UTF-16 code units, like the WPF app).
  const MAX_NAME = 60;
  const MAX_PROMPT = 2000;
  const MAX_COUNT = 64;
  const MAX_TERM = 40;
  const MAX_TOTAL = 1000;

  let language = $state(app.settings?.RecognitionLanguage === "zh" ? "zh" : "ja");
  let list = $state<Dictionary[]>([]);
  let activeId = $state("");
  let selected = $state<Dictionary | null>(null);
  let name = $state("");
  let prompt = $state("");
  let words = $state("");
  let status = $state("");
  let error = $state("");
  let pending = $state<(() => void) | null>(null);
  let confirmDelete = $state(false);

  const terms = $derived(words.split(/\r?\n/).map((w) => w.trim()).filter(Boolean));
  const totalChars = $derived(terms.reduce((n, w) => n + w.length, 0));
  const longest = $derived(terms.reduce((n, w) => Math.max(n, w.length), 0));
  const readOnly = $derived(selected?.isBuiltIn ?? false);
  const dirty = $derived(
    !!selected &&
      !readOnly &&
      (name !== selected.name || prompt !== (selected.initialPrompt ?? "") || words !== selected.hotwords.join("\n")),
  );

  function display(d: Dictionary) {
    return d.isBuiltIn ? t("Dict.BuiltIn." + d.languageCode) : d.name;
  }

  async function reload(selectId?: string) {
    list = await api.dictionaries(language);
    activeId = (await api.activeDictionary(language)).id;
    const next = list.find((d) => d.id === (selectId ?? selected?.id)) ?? list.find((d) => d.id === activeId) ?? list[0] ?? null;
    edit(next);
  }

  function edit(d: Dictionary | null) {
    selected = d;
    name = d?.name ?? "";
    prompt = d?.initialPrompt ?? "";
    words = d?.hotwords.join("\n") ?? "";
    error = "";
  }

  /** Runs `action` now, or after the user resolves unsaved changes. */
  function guard(action: () => void) {
    if (dirty) pending = action;
    else action();
  }

  async function save(): Promise<boolean> {
    if (!selected) return false;
    error = "";
    if (!name.trim()) return ((error = t("Dict.Error.NameRequired")), false);
    if (name.trim().length > MAX_NAME) return ((error = t("Dict.Error.NameLength", name.trim().length, MAX_NAME)), false);
    try {
      const saved = await api.saveDictionary({
        ...selected,
        name: name.trim(),
        initialPrompt: prompt.trim() || null,
        hotwords: terms,
      });
      status = t("Dict.Saved");
      await reload(saved.id);
      return true;
    } catch (e) {
      error = errorText(e);
      return false;
    }
  }

  function create(copyOf?: Dictionary) {
    guard(() => {
      const base = copyOf ?? null;
      const fresh: Dictionary = {
        id: crypto.randomUUID(),
        name: base ? `${display(base)} ${t("Dict.CopySuffix")}` : t("Dict.NewName"),
        languageCode: language,
        initialPrompt: base?.initialPrompt ?? null,
        hotwords: base ? [...base.hotwords] : [],
        isBuiltIn: false,
      };
      list = [...list, fresh];
      selected = fresh;
      name = fresh.name;
      prompt = fresh.initialPrompt ?? "";
      words = fresh.hotwords.join("\n");
      // A new profile is unsaved until Save; mark it dirty by clearing the baseline name.
      selected = { ...fresh, name: "" };
    });
  }

  async function remove() {
    confirmDelete = false;
    if (!selected) return;
    try {
      await api.deleteDictionary(selected.id);
      status = t("Dict.Deleted");
      selected = null;
      await reload();
    } catch (e) {
      error = errorText(e);
    }
  }

  async function activate() {
    if (!selected) return;
    try {
      await api.activateDictionary(language, selected.id);
      activeId = selected.id;
      status = t("Dict.AppliesNextMeeting");
    } catch (e) {
      error = errorText(e);
    }
  }

  async function restore() {
    try {
      await api.restoreDictionaries();
      status = t("Dict.Restored");
      await reload();
    } catch (e) {
      error = errorText(e);
    }
  }

  onMount(() => {
    reload().catch(app.fail.bind(app));
  });
</script>

<div class="page">
  <div class="row">
    <h1>{t("Dict.Title")}</h1>
    <span class="spacer"></span>
    <label class="row small">
      {t("Dict.LanguageFilter")}
      <select
        value={language}
        onchange={(e) => {
          const next = e.currentTarget.value;
          e.currentTarget.value = language;
          guard(() => {
            language = next;
            selected = null;
            reload().catch(app.fail.bind(app));
          });
        }}
      >
        <option value="ja">{langName("ja")}</option>
        <option value="zh">{langName("zh")}</option>
      </select>
    </label>
  </div>
  <p class="small muted">{t("Dict.Disclaimer")}</p>

  <div class="layout">
    <aside class="card side">
      <div class="row tools">
        <button onclick={() => create()}>{t("Dict.New")}</button>
        <button disabled={!selected} onclick={() => selected && create(selected)}>{t("Dict.Duplicate")}</button>
      </div>
      <ul>
        {#each list as d (d.id)}
          <li>
            <button class="item" class:on={selected?.id === d.id} onclick={() => guard(() => edit(d))}>
              <span>{display(d)}</span>
              <span class="row">
                {#if d.id === activeId}<span class="chip ok">{t("Dict.ActiveMarker")}</span>{/if}
                {#if d.isBuiltIn}<span class="chip">{t("Dict.BuiltInMarker")}</span>{/if}
              </span>
            </button>
          </li>
        {:else}
          <li class="muted small pad">{t("Dict.Empty")}</li>
        {/each}
      </ul>
      <div class="row tools">
        <button class="ghost small" onclick={restore}>{t("Dict.RestoreBuiltIn")}</button>
      </div>
    </aside>

    <section class="card editor">
      {#if selected}
        {#if readOnly}<p class="notice small">{t("Dict.BuiltInReadOnlyHint")}</p>{/if}
        <label class="field">
          <span>{t("Dict.Name")}</span>
          <input bind:value={name} readonly={readOnly} maxlength={MAX_NAME + 20} />
        </label>
        <label class="field">
          <span>{t("Dict.InitialPrompt")} · {t("Dict.PromptCharsLabel")} {prompt.length}/{MAX_PROMPT}</span>
          <textarea rows="4" bind:value={prompt} readonly={readOnly} class:over={prompt.length > MAX_PROMPT}></textarea>
        </label>
        <label class="field">
          <span>
            {t("Dict.Hotwords")} ({t("Dict.HotwordsHint")}) · {t("Dict.ItemsLabel")} {terms.length}/{MAX_COUNT} · {t("Dict.CharsLabel")}
            {totalChars}/{MAX_TOTAL}
          </span>
          <textarea
            rows="12"
            bind:value={words}
            readonly={readOnly}
            class:over={terms.length > MAX_COUNT || totalChars > MAX_TOTAL || longest > MAX_TERM}
          ></textarea>
        </label>
        {#if longest > MAX_TERM}
          <p class="notice warn small">{t("Dict.Error.HotwordLength", terms.find((w) => w.length > MAX_TERM) ?? "", longest, MAX_TERM)}</p>
        {/if}
        {#if error}<p class="notice bad small">{error}</p>{/if}
        {#if status}<p class="small muted">{status}</p>{/if}
        <div class="row">
          <button disabled={selected.id === activeId || dirty} onclick={activate}>{t("Dict.SetActive")}</button>
          {#if !readOnly}<button class="danger" onclick={() => (confirmDelete = true)}>{t("Dict.Delete")}</button>{/if}
          <span class="spacer"></span>
          {#if !readOnly}<button class="primary" disabled={!dirty} onclick={save}>{t("Dict.Save")}</button>{/if}
        </div>
        <p class="small faint">{t("Dict.LocalStorageNote")}</p>
      {:else}
        <p class="muted">{t("Dict.Select")}</p>
      {/if}
    </section>
  </div>
</div>

{#if pending}
  <Modal title={t("Dict.UnsavedTitle")} width={440} onclose={() => (pending = null)}>
    <p>{t("Dict.UnsavedMessage")}</p>
    {#snippet actions()}
      <button onclick={() => (pending = null)}>{t("Common.Cancel")}</button>
      <button
        onclick={() => {
          const go = pending;
          pending = null;
          go?.();
        }}>{t("Common.Discard")}</button
      >
      <button
        class="primary"
        onclick={async () => {
          const go = pending;
          pending = null;
          if (await save()) go?.();
        }}>{t("Dict.Save")}</button
      >
    {/snippet}
  </Modal>
{/if}

{#if confirmDelete && selected}
  <Modal title={t("Dict.DeleteConfirmTitle")} width={440} onclose={() => (confirmDelete = false)}>
    <p>{selected.id === activeId ? t("Dict.DeleteActiveMessage") : t("Dict.DeleteConfirmMessage")}</p>
    {#snippet actions()}
      <button onclick={() => (confirmDelete = false)}>{t("Common.Cancel")}</button>
      <button class="danger solid" onclick={remove}>{t("Dict.Delete")}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .layout {
    display: grid;
    grid-template-columns: 260px 1fr;
    gap: 12px;
    align-items: start;
  }
  .side {
    display: grid;
    gap: 4px;
    padding: 8px 0;
  }
  .tools {
    padding: 4px 10px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0 6px;
    max-height: 420px;
    overflow: auto;
  }
  .item {
    display: flex;
    justify-content: space-between;
    gap: 6px;
    width: 100%;
    text-align: left;
    border: 0;
    background: transparent;
    padding: 7px 8px;
    border-radius: 8px;
  }
  .item:hover:not(:disabled) {
    background: var(--surface-2);
    border: 0;
  }
  .item.on {
    background: var(--accent-soft);
  }
  .pad {
    padding: 8px;
  }
  .editor {
    padding: 16px;
    display: grid;
    gap: 12px;
  }
  textarea {
    width: 100%;
  }
  .over {
    border-color: var(--danger);
  }
</style>
