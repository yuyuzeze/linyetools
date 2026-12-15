<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorText, localLanguage, type Dictionary, type HotwordReplacement, type ModelStatus } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app } from "../store.svelte";
  import Modal from "../components/Modal.svelte";

  // Limits enforced by kiku-config / kiku-core (counted in UTF-16 code units).
  const MAX_NAME = 60;
  const MAX_PROMPT = 2000;
  const MAX_COUNT = 64;
  const MAX_TERM = 40;
  const MAX_TOTAL = 1000;

  let language = $state(
    app.settings?.CaptionMode === "LlmApi"
      ? ["zh", "en"].includes(app.settings?.RecognitionLanguage ?? "")
        ? app.settings!.RecognitionLanguage
        : "ja"
      : localLanguage(app.settings?.LocalRecognitionLanguage),
  );
  let models = $state<ModelStatus[]>([]);
  /** The local model of this language decodes greedily: hotwords only drive replacements and API hints. */
  const replacementsOnly = $derived(models.some((m) => m.kind === "LocalAsrModel" && m.language === language && m.supportsHotwords === false));
  let list = $state<Dictionary[]>([]);
  let activeId = $state("");
  let selected = $state<Dictionary | null>(null);
  let name = $state("");
  let prompt = $state("");
  type Row = { hotword: string; replacement: string };
  let rows = $state<Row[]>([]);
  let pasteOpen = $state(false);
  let pasteText = $state("");
  let status = $state("");
  let error = $state("");
  let pending = $state<(() => void) | null>(null);
  let confirmDelete = $state(false);

  /** `term :2.5` -> `term` (same rule as kiku-core `split_score`). */
  function bare(term: string): string {
    const t = term.trim();
    const i = t.lastIndexOf(" :");
    if (i > 0) {
      const score = Number(t.slice(i + 2).trim());
      if (t.slice(i + 2).trim() !== "" && Number.isFinite(score) && score > 0 && t.slice(0, i).trim()) return t.slice(0, i).trim();
    }
    return t;
  }

  /** `hotword`, `hotword<TAB>replacement` or `hotword = replacement` (kiku-core `parse_entry_line`). */
  function parseLine(line: string): Row | null {
    const l = line.replace(/^\uFEFF/, "").trim();
    if (!l || l.startsWith("#")) return null;
    const cut = l.includes("\t") ? l.indexOf("\t") : l.indexOf("=");
    const row = cut >= 0 ? { hotword: l.slice(0, cut).trim(), replacement: l.slice(cut + 1).trim() } : { hotword: l, replacement: "" };
    return row.hotword ? row : null;
  }

  function rowsOf(d: Dictionary | null): Row[] {
    if (!d) return [];
    return d.hotwords.map((h) => ({
      hotword: h,
      replacement: d.replacements?.find((r) => r.hotword === bare(h))?.replacement ?? "",
    }));
  }

  function key(list: Row[]): string {
    return JSON.stringify(list.filter((r) => r.hotword.trim()).map((r) => [r.hotword.trim(), r.replacement.trim()]));
  }

  const terms = $derived(rows.map((r) => r.hotword.trim()).filter(Boolean));
  const replacements = $derived<HotwordReplacement[]>(
    rows.filter((r) => r.hotword.trim() && r.replacement.trim()).map((r) => ({ hotword: bare(r.hotword), replacement: r.replacement.trim() })),
  );
  const totalChars = $derived(terms.reduce((n, w) => n + w.length, 0));
  const longest = $derived(terms.reduce((n, w) => Math.max(n, w.length), 0));
  const longReplacement = $derived(replacements.find((r) => r.replacement.length > MAX_TERM));
  const readOnly = $derived(selected?.isBuiltIn ?? false);
  const dirty = $derived(
    !!selected &&
      !readOnly &&
      (name !== selected.name || prompt !== (selected.initialPrompt ?? "") || key(rows) !== key(rowsOf(selected))),
  );

  /** Appends pasted lines; a hotword already in the table only gets its replacement updated. */
  function addLines(text: string) {
    const next = rows.filter((r) => r.hotword.trim() || r.replacement.trim());
    for (const row of text.split(/\r?\n/).map(parseLine)) {
      if (!row) continue;
      const same = next.find((r) => bare(r.hotword) === bare(row.hotword));
      if (same) {
        if (row.replacement) same.replacement = row.replacement;
      } else next.push(row);
    }
    rows = next;
  }

  /** Pasting several lines into a hotword cell adds them as rows. */
  function pasteIntoCell(e: ClipboardEvent, index: number) {
    const text = e.clipboardData?.getData("text") ?? "";
    if (!/\r?\n/.test(text.trim())) return;
    e.preventDefault();
    if (!rows[index]?.hotword.trim() && !rows[index]?.replacement.trim()) rows = rows.filter((_, i) => i !== index);
    addLines(text);
  }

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
    rows = rowsOf(d);
    pasteOpen = false;
    pasteText = "";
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
    if (longReplacement)
      return ((error = t("Dict.Error.ReplacementLength", longReplacement.replacement, longReplacement.replacement.length, MAX_TERM)), false);
    try {
      const saved = await api.saveDictionary({
        ...selected,
        name: name.trim(),
        initialPrompt: prompt.trim() || null,
        hotwords: terms,
        replacements,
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
        replacements: base?.replacements ? base.replacements.map((r) => ({ ...r })) : [],
        isBuiltIn: false,
      };
      list = [...list, fresh];
      selected = fresh;
      name = fresh.name;
      prompt = fresh.initialPrompt ?? "";
      rows = rowsOf(fresh);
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
    api
      .modelStatus()
      .then((m) => (models = m))
      .catch(() => {});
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
        <option value="en">{langName("en")}</option>
        <option value="zh">{langName("zh")}</option>
      </select>
    </label>
  </div>
  <p class="small muted">{t("Dict.Disclaimer")}</p>
  {#if replacementsOnly}<p class="notice small">{t("Dict.NoHotwordDecoding", langName(language))}</p>{/if}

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
          <span>
            {t("Dict.InitialPrompt")} ({t("Dict.PromptApiOnly")}) · {t("Dict.PromptCharsLabel")} {prompt.length}/{MAX_PROMPT}
          </span>
          <textarea rows="4" bind:value={prompt} readonly={readOnly} class:over={prompt.length > MAX_PROMPT}></textarea>
        </label>
        <div class="field">
          <span>
            {t("Dict.Hotwords")} · {t("Dict.ItemsLabel")} {terms.length}/{MAX_COUNT} · {t("Dict.CharsLabel")}
            {totalChars}/{MAX_TOTAL}
          </span>
          <p class="small muted hint">{t("Dict.HotwordTableHint")}</p>
          <div class="table" class:over={terms.length > MAX_COUNT || totalChars > MAX_TOTAL || longest > MAX_TERM}>
            <div class="head">
              <span>{t("Dict.Col.Hotword")}</span>
              <span>{t("Dict.Col.Replacement")}</span>
              <span></span>
            </div>
            {#each rows as row, i (i)}
              <div class="line">
                <input
                  bind:value={row.hotword}
                  readonly={readOnly}
                  class:over={row.hotword.trim().length > MAX_TERM}
                  onpaste={(e) => !readOnly && pasteIntoCell(e, i)}
                />
                <input bind:value={row.replacement} readonly={readOnly} class:over={row.replacement.trim().length > MAX_TERM} />
                {#if !readOnly}
                  <button class="ghost small" title={t("Dict.RemoveRow")} aria-label={t("Dict.RemoveRow")} onclick={() => (rows = rows.filter((_, j) => j !== i))}
                    >×</button
                  >
                {:else}
                  <span></span>
                {/if}
              </div>
            {/each}
          </div>
          {#if !readOnly}
            <div class="row">
              <button class="small" onclick={() => (rows = [...rows, { hotword: "", replacement: "" }])}>{t("Dict.AddRow")}</button>
              <button class="small" onclick={() => (pasteOpen = !pasteOpen)}>{t("Dict.Paste")}</button>
            </div>
            {#if pasteOpen}
              <p class="small muted">{t("Dict.PasteHint")}</p>
              <textarea rows="5" bind:value={pasteText} placeholder={"ジェミニ = Gemini\nクロードコード\tClaude Code\n施策"}></textarea>
              <div class="row">
                <button
                  class="small primary"
                  disabled={!pasteText.trim()}
                  onclick={() => {
                    addLines(pasteText);
                    pasteText = "";
                    pasteOpen = false;
                  }}>{t("Dict.PasteApply")}</button
                >
              </div>
            {/if}
          {/if}
        </div>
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
  .hint {
    margin: 0;
  }
  .table {
    display: grid;
    gap: 4px;
    max-height: 360px;
    overflow: auto;
    border: 1px solid transparent;
    border-radius: 8px;
  }
  .head,
  .line {
    display: grid;
    grid-template-columns: 1fr 1fr 32px;
    gap: 6px;
    align-items: center;
  }
  .head {
    font-size: 12px;
    color: var(--muted, inherit);
  }
  .line input {
    width: 100%;
    min-width: 0;
  }
  .over {
    border-color: var(--danger);
  }
</style>
