<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import {
    api,
    errorText,
    type CaptureDevice,
    type CapturePreview,
    type ExtractedTerm,
    type MaterialInput,
    type MaterialMergePlan,
    type StartOptions,
  } from "../api";
  import { t } from "../i18n.svelte";
  import { app } from "../store.svelte";
  import Modal from "./Modal.svelte";

  let {
    onstart,
    onclose,
    initial = [],
  }: { onstart: (options: StartOptions) => void; onclose: () => void; initial?: CapturePreview[] } = $props();

  const s = app.settings!;
  let captureType = $state(s.CaptureType?.toLowerCase() === "window" ? "window" : "screen");
  let windowTitle = $state(s.CaptureType?.toLowerCase() === "window" ? (s.CaptureTarget ?? "") : "");
  let screenId = $state(s.CaptureType?.toLowerCase() !== "window" && s.CaptureTarget?.startsWith("display:") ? s.CaptureTarget : "desktop");
  let recordSystem = $state(s.RecordSystemAudio);
  let recordMic = $state(s.RecordMicrophone);
  let micId = $state<string | null>(s.MicrophoneDeviceId);
  let meetingType = $state(s.MeetingType === "single" ? "single" : "group");
  let screens = $state<CapturePreview[]>([]);
  let windowCards = $state<CapturePreview[]>([]);
  let mics = $state<CaptureDevice[]>([]);
  let level = $state(0);
  let micUnavailable = $state(false);
  let error = $state("");
  let loading = $state(false);
  let timer: ReturnType<typeof setInterval> | undefined;

  // ---- 会前资料 (pre-meeting materials) ----
  /** Same cap as kiku_ai::materials::MAX_MATERIAL_CHARS; the backend caps again. */
  const MAX_MATERIAL_CHARS = 20_000;
  const MATERIAL_EXTENSIONS = [".txt", ".md", ".docx", ".pptx"];
  type Item = MaterialInput & { ticked: boolean; note?: string };
  let materialsOpen = $state(false);
  let pasted = $state("");
  let fileText = $state("");
  let fileErrors = $state<string[]>([]);
  let manual = $state("");
  let items = $state<Item[]>([]);
  let plan = $state<MaterialMergePlan | null>(null);
  let extracting = $state(false);
  let extractError = $state("");
  let apiReady = $state(true);
  let previewToken = 0;

  /** Pasted text plus the files, capped; what the API would be sent. */
  const materialText = $derived.by(() => {
    const all = [pasted, fileText].filter((part) => part.trim()).join("\n\n");
    const chars = Array.from(all);
    return chars.length > MAX_MATERIAL_CHARS ? chars.slice(0, MAX_MATERIAL_CHARS).join("") : all;
  });
  const materialChars = $derived(Array.from(materialText).length);
  const materialTruncated = $derived(Array.from(pasted + fileText).length > MAX_MATERIAL_CHARS);

  const monitors = $derived(screens.filter((item) => !item.desktop));
  const showDesktop = $derived(monitors.length > 1);
  const screenCards = $derived(showDesktop ? screens : monitors);

  function applyPreviews(list: CapturePreview[]) {
    screens = list.filter((item) => item.kind === "screen");
    let wins = list.filter((item) => item.kind === "window");
    if (windowTitle && !wins.some((item) => item.id === windowTitle)) {
      wins = [{ kind: "window", id: windowTitle, title: windowTitle, primary: false, desktop: false, width: 0, height: 0, thumbnail: null }, ...wins];
    }
    windowCards = wins;
  }

  function keepSelection() {
    const ids = screenCards.map((item) => item.id);
    if (ids.length > 0 && !ids.includes(screenId)) screenId = ids.includes("desktop") ? "desktop" : ids[0];
  }

  async function refreshDevices() {
    try {
      const d = await api.devices();
      mics = d.inputs;
      if (!micId || !mics.some((m) => m.id === micId)) {
        micId = mics.find((m) => m.isDefaultCommunications)?.id ?? mics[0]?.id ?? null;
      }
      if (windowCards.length === 0) {
        windowCards = d.windows.map((w) => ({
          kind: "window",
          id: w.title,
          title: w.title,
          primary: false,
          desktop: false,
          width: 0,
          height: 0,
          thumbnail: null,
        }));
      }
    } catch (e) {
      error = errorText(e);
    }
  }

  async function refreshPreviews() {
    loading = true;
    error = "";
    try {
      applyPreviews(await api.capturePreviews());
      keepSelection();
      await refreshDevices();
    } catch (e) {
      error = errorText(e);
      await refreshDevices();
    } finally {
      loading = false;
    }
  }

  async function startMeter() {
    stopMeter();
    if (!recordMic || !micId) return;
    micUnavailable = !(await api.meterStart(micId).catch(() => false));
    if (micUnavailable) return;
    timer = setInterval(async () => (level = await api.meterLevel().catch(() => 0)), 120);
  }

  function stopMeter() {
    if (timer) clearInterval(timer);
    timer = undefined;
    level = 0;
    api.meterStop().catch(() => {});
  }

  /** Reads dropped / picked files locally; an unreadable one is reported and skipped. */
  async function readFiles(paths: string[]) {
    const errors: string[] = [];
    for (const path of paths) {
      try {
        const read = await api.materialsReadFile(path);
        if (read.text.trim()) fileText = [fileText, read.text].filter((part) => part.trim()).join("\n\n");
      } catch (e) {
        errors.push(`${path.split(/[\\/]/).pop() ?? path}：${errorText(e)}`);
      }
    }
    fileErrors = errors;
  }

  async function pickFiles() {
    try {
      await readFiles(await api.materialsPickFiles());
    } catch (e) {
      fileErrors = [errorText(e)];
    }
  }

  function addItems(terms: Array<{ name: string; heard: string[]; note?: string }>) {
    const key = (name: string) => name.trim().toLowerCase().replace(/\s+/g, "");
    const known = new Set(items.map((item) => key(item.name)));
    const fresh = terms
      .filter((term) => term.name.trim() && !known.has(key(term.name)))
      // Heard forms are hints for the minutes and the translation; they never rewrite a caption.
      .map((term) => ({ name: term.name.trim(), heard: term.heard ?? [], saveToDictionary: false, ticked: true, note: term.note }));
    items = [...items, ...fresh];
  }

  async function extract() {
    extracting = true;
    extractError = "";
    try {
      const found: ExtractedTerm[] = await api.materialsExtractTerms(materialText);
      if (found.length === 0) extractError = t("Materials.NoneFound");
      addItems(found);
    } catch (e) {
      extractError = errorText(e);
    } finally {
      extracting = false;
    }
  }

  async function addManual() {
    if (!manual.trim()) return;
    try {
      addItems(await api.materialsParseLines(manual));
      manual = "";
    } catch (e) {
      extractError = errorText(e);
    }
  }

  /** What the meeting starts with: the ticked terms only. */
  function ticked(): MaterialInput[] {
    return items.filter((item) => item.ticked).map(({ name, heard, saveToDictionary }) => ({ name, heard, saveToDictionary }));
  }

  /** The state of item `index` in the merge preview (the preview only knows the ticked items). */
  function stateLabel(index: number): string {
    if (!plan || !items[index]?.ticked) return "";
    const position = items.slice(0, index).filter((item) => item.ticked).length;
    const state = plan.states[position];
    return state ? t("Materials.State." + state) : "";
  }

  onMount(() => {
    if (initial.length) {
      applyPreviews(initial);
      keepSelection();
      refreshDevices();
    } else {
      refreshPreviews();
    }
    api
      .apiConfig()
      .then((config) => (apiReady = config.status.some((entry) => entry.feature === "summary" && entry.ready)))
      .catch(() => {});
    // Dropping files anywhere on the dialog adds them to the materials.
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    getCurrentWebview()
      .onDragDropEvent((e) => {
        if (e.payload.type !== "drop" || !materialsOpen) return;
        readFiles(e.payload.paths);
      })
      .then((fn) => (cancelled ? fn() : (unlisten = fn)));
    return () => {
      cancelled = true;
      unlisten?.();
    };
  });
  onDestroy(stopMeter);

  $effect(() => {
    recordMic;
    micId;
    startMeter();
  });

  /** The merge preview follows every tick and every edited name. */
  $effect(() => {
    const selected = items
      .filter((item) => item.ticked)
      .map(({ name, heard }) => ({ name, heard, saveToDictionary: false }));
    const token = ++previewToken;
    if (selected.length === 0) {
      plan = null;
      return;
    }
    api
      .materialsPreview(selected)
      .then((next) => {
        if (token === previewToken) plan = next;
      })
      .catch(() => {
        if (token === previewToken) plan = null;
      });
  });

  const isWindow = $derived(captureType === "window");
  const hasInput = $derived(recordSystem || recordMic);
  const canStart = $derived(hasInput && (!isWindow || windowTitle.trim().length > 0));

  function start() {
    stopMeter();
    const target = isWindow ? windowTitle : screenId === "desktop" ? null : screenId;
    onstart({
      captureType,
      captureTarget: target,
      recordSystemAudio: recordSystem,
      recordMicrophone: recordMic,
      microphoneDeviceId: recordMic ? micId : null,
      meetingType,
      materials: ticked(),
    });
  }
</script>

<Modal title={t("StartDialog.Title")} width={760} {onclose}>
  <p class="muted">{t("StartDialog.Intro")}</p>

  <section class="group">
    <div class="row">
      <h3>{t("StartDialog.CaptureTarget")}</h3>
      <span class="spacer"></span>
      <button type="button" onclick={refreshPreviews} disabled={loading}>{loading ? t("StartDialog.PreviewLoading") : t("StartDialog.RefreshPreviews")}</button>
    </div>
    <div class="row">
      <label class="check"><input type="radio" bind:group={captureType} value="screen" /> {t("StartDialog.WholeScreen")}</label>
      <label class="check"><input type="radio" bind:group={captureType} value="window" /> {t("StartDialog.SpecificWindow")}</label>
    </div>
    <p class="small muted">{isWindow ? t("StartDialog.PickWindow") : t("StartDialog.PickScreen")}</p>
    <div class="previews">
      {#if loading && (isWindow ? windowCards.length === 0 : screenCards.length === 0)}
        {#each [0, 1, 2] as n (n)}<div class="shot placeholder"></div>{/each}
      {:else if isWindow}
        {#each windowCards as w (w.id)}
          <button type="button" class="shot" class:picked={windowTitle === w.id} onclick={() => (windowTitle = w.id)}>
            {#if w.thumbnail}
              <img src={w.thumbnail} alt="" />
            {:else}
              <span class="ph">{t("StartDialog.NoPreview")}</span>
            {/if}
            <span class="cap" title={w.title}>{w.title}</span>
          </button>
        {/each}
      {:else}
        {#if showDesktop}
          {@const desk = screens.find((item) => item.desktop)}
          {#if desk}
            <button type="button" class="shot" class:picked={screenId === desk.id} onclick={() => (screenId = desk.id)}>
              {#if desk.thumbnail}
                <img src={desk.thumbnail} alt="" />
              {:else}
                <span class="ph">{t("StartDialog.NoPreview")}</span>
              {/if}
              <span class="cap">{t("StartDialog.AllScreens")}</span>
              {#if desk.width > 0}<span class="dim">{desk.width}×{desk.height}</span>{/if}
            </button>
          {/if}
        {/if}
        {#each monitors as item, i (item.id)}
          <button type="button" class="shot" class:picked={screenId === item.id} onclick={() => (screenId = item.id)}>
            {#if item.thumbnail}
              <img src={item.thumbnail} alt="" />
            {:else}
              <span class="ph">{t("StartDialog.NoPreview")}</span>
            {/if}
            <span class="cap">{t("StartDialog.Monitor", i + 1)}{#if item.primary} · {t("StartDialog.Primary")}{/if}</span>
            {#if item.width > 0}<span class="dim">{item.width}×{item.height}</span>{/if}
          </button>
        {/each}
      {/if}
    </div>
    {#if isWindow && !windowTitle}<p class="notice warn small">{t("StartDialog.WindowRequired")}</p>{/if}
  </section>

  <section class="group">
    <h3>{t("StartDialog.AudioSection")}</h3>
    <label class="check"><input type="checkbox" bind:checked={recordSystem} /> {t("StartDialog.RecordSystemAudio")}</label>
    <label class="check" title={t("StartDialog.MicTooltip")}>
      <input type="checkbox" bind:checked={recordMic} /> {t("StartDialog.RecordMicrophone")}
    </label>
    {#if recordMic}
      <div class="row indent">
        <span class="small muted">{t("StartDialog.MicDevice")}</span>
        <select class="grow" bind:value={micId}>
          {#each mics as m}<option value={m.id}>{m.name}</option>{/each}
        </select>
        <button type="button" onclick={refreshDevices}>{t("StartDialog.RefreshDevices")}</button>
      </div>
      <div class="row indent">
        <span class="small muted">{t("StartDialog.InputLevel")}</span>
        <div class="meter"><div style="width: {Math.min(100, Math.round(level * 100))}%"></div></div>
      </div>
      {#if micUnavailable}<p class="notice warn small">{t("StartDialog.MicUnavailable")}</p>{/if}
    {/if}
    {#if !hasInput}<p class="notice warn small">{t("StartDialog.NoAudioInput")}</p>{/if}
  </section>

  <section class="group">
    <h3>{t("StartDialog.MeetingType")}</h3>
    <div class="row">
      <label class="check"><input type="radio" bind:group={meetingType} value="group" /> {t("Summary.Group")}</label>
      <label class="check"><input type="radio" bind:group={meetingType} value="single" /> {t("Summary.Single")}</label>
    </div>
    <p class="small muted">{t("StartDialog.MeetingTypeHint")}</p>
  </section>

  <section class="group">
    <div class="row">
      <h3>{t("Materials.Title")}</h3>
      <span class="spacer"></span>
      <button type="button" class="small ghost" onclick={() => (materialsOpen = !materialsOpen)}>
        {materialsOpen ? t("Materials.Collapse") : t("Materials.Expand")}
      </button>
    </div>
    {#if materialsOpen}
      <p class="small muted">{t("Materials.Intro")}</p>
      <textarea rows="5" bind:value={pasted} placeholder={t("Materials.PastePlaceholder")}></textarea>
      <div class="row">
        <button type="button" class="small" onclick={pickFiles}>{t("Materials.PickFiles")}</button>
        <span class="small muted">{t("Materials.DropHint")}</span>
      </div>
      {#if fileErrors.length}
        <ul class="notice bad small">
          {#each fileErrors as message, i (i)}<li>{message}</li>{/each}
        </ul>
      {/if}
      <p class="small muted">{t("Materials.Chars", materialChars)} · {t("Materials.CloudNote")}</p>
      {#if materialTruncated}<p class="notice warn small">{t("Materials.Truncated", MAX_MATERIAL_CHARS)}</p>{/if}
      <div class="row">
        <button type="button" class="primary" disabled={extracting || !apiReady || !materialText.trim()} onclick={extract}>
          {extracting ? t("Materials.Extracting") : t("Materials.Extract")}
        </button>
        {#if !apiReady}<span class="small muted">{t("Materials.NoApi")}</span>{/if}
      </div>
      {#if extractError}<p class="notice bad small">{extractError}</p>{/if}

      <label class="field">
        <span>{t("Materials.Manual")}</span>
        <textarea rows="3" bind:value={manual} placeholder={t("Materials.ManualPlaceholder")}></textarea>
      </label>
      <div class="row">
        <button type="button" class="small" disabled={!manual.trim()} onclick={addManual}>{t("Materials.AddManual")}</button>
      </div>

      {#if items.length}
        <p class="small">{t("Materials.Capacity", plan?.remaining ?? 0)}</p>
        {#if plan && plan.overLimit > 0}<p class="notice warn small">{t("Materials.OverLimit", plan.overLimit)}</p>{/if}
        <div class="terms">
          {#each items as item, i (i)}
            <div class="term">
              <input type="checkbox" bind:checked={item.ticked} aria-label={t("Materials.UseTerm")} />
              <div class="grow">
                <div class="row">
                  <input class="grow" bind:value={item.name} aria-label={t("Materials.TermName")} />
                  <label class="check small" title={t("Materials.AlsoSaveHint")}>
                    <input type="checkbox" bind:checked={item.saveToDictionary} /> {t("Materials.AlsoSave")}
                  </label>
                  {#if stateLabel(i)}<span class="chip small">{stateLabel(i)}</span>{/if}
                </div>
                {#if item.note}<p class="small muted note">{item.note}</p>{/if}
                {#if item.heard.length}<p class="small muted note">{t("Materials.HeardHint", item.heard.join(" / "))}</p>{/if}
              </div>
            </div>
          {/each}
        </div>
      {:else}
        <p class="small muted">{t("Materials.Empty")}</p>
      {/if}
      <p class="small faint">{t("Materials.EngineNote")}</p>
      <p class="small faint">{t("Materials.TempNote")}</p>
    {/if}
  </section>

  <section class="group">
    <h3>{t("StartDialog.OutputLocation")}</h3>
    <p class="mono muted">{app.outputRoot}</p>
  </section>

  {#if error}<p class="notice bad small">{error}</p>{/if}

  {#snippet actions()}
    <button type="button" onclick={onclose}>{t("StartDialog.Cancel")}</button>
    <button type="button" class="primary" disabled={!canStart} onclick={start}>{t("StartDialog.Start")}</button>
  {/snippet}
</Modal>

<style>
  .group {
    display: grid;
    gap: 8px;
    padding: 12px 0 4px;
    border-top: 1px solid var(--line);
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .indent {
    padding-left: 24px;
  }
  .previews {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(148px, 1fr));
    gap: 8px;
    max-height: 280px;
    overflow: auto;
  }
  .shot {
    display: grid;
    gap: 4px;
    align-content: start;
    padding: 6px;
    text-align: left;
    background: var(--surface-2);
    border: 2px solid transparent;
  }
  .shot.picked {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .shot img,
  .ph,
  .placeholder {
    width: 100%;
    aspect-ratio: 16 / 9;
    border-radius: 4px;
    background: #1c1b19;
  }
  .shot img {
    object-fit: contain;
    display: block;
  }
  .ph {
    display: grid;
    place-items: center;
    color: var(--muted);
    font-size: 12px;
  }
  .placeholder {
    min-height: 108px;
    border: 1px solid var(--line);
    background: var(--surface-2);
  }
  .cap,
  .dim {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cap {
    font-size: 12px;
  }
  .dim {
    font-size: 11px;
    color: var(--muted);
  }
  .meter {
    flex: 1;
    height: 8px;
    border-radius: 4px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .meter > div {
    height: 100%;
    background: var(--accent);
    transition: width 0.1s linear;
  }
  .field {
    display: grid;
    gap: 4px;
  }
  .terms {
    display: grid;
    gap: 4px;
    max-height: 240px;
    overflow: auto;
  }
  .term {
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }
  .term .grow {
    min-width: 0;
  }
  .term > div {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .term .note {
    margin: 0;
  }
  ul.notice {
    margin: 0;
    padding-left: 18px;
  }
</style>
