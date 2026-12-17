<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { api, errorText, type CaptureDevice, type CapturePreview, type StartOptions } from "../api";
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

  onMount(() => {
    if (initial.length) {
      applyPreviews(initial);
      keepSelection();
      refreshDevices();
    } else {
      refreshPreviews();
    }
  });
  onDestroy(stopMeter);

  $effect(() => {
    recordMic;
    micId;
    startMeter();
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
</style>
