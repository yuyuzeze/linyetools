<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import { api, clock, errorText, LOCAL_LANGUAGES, localLanguage, type Devices, type WavStatus } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app } from "../store.svelte";

  let devices = $state<Devices>({ output: null, inputs: [], windows: [] });
  let micId = $state<string | null>(app.settings?.MicrophoneDeviceId ?? null);
  let testing = $state(false);
  let level = $state(0);
  let peak = $state(0);
  let timer: ReturnType<typeof setInterval> | undefined;

  async function refresh() {
    try {
      devices = await api.devices();
      if (!micId || !devices.inputs.some((d) => d.id === micId)) {
        micId = devices.inputs.find((d) => d.isDefaultCommunications)?.id ?? devices.inputs[0]?.id ?? null;
      }
    } catch (e) {
      app.fail(e);
    }
  }

  async function startTest() {
    stopTest();
    if (!(await api.meterStart(micId).catch(() => false))) {
      app.notify(t("StartDialog.MicUnavailable"), "warn");
      return;
    }
    testing = true;
    peak = 0;
    timer = setInterval(async () => {
      level = await api.meterLevel().catch(() => 0);
      peak = Math.max(peak * 0.97, level);
    }, 100);
  }

  function stopTest() {
    if (timer) clearInterval(timer);
    timer = undefined;
    if (testing) api.meterStop().catch(() => {});
    testing = false;
    level = 0;
  }

  // System audio → WAV.
  let wav = $state<WavStatus | null>(null);
  let wavTimer: ReturnType<typeof setInterval> | undefined;

  async function pollWav() {
    wav = await api.wavStatus().catch(() => wav);
    if (wav && !wav.capturing) stopWavPolling();
  }

  function stopWavPolling() {
    if (wavTimer) clearInterval(wavTimer);
    wavTimer = undefined;
  }

  async function startWav() {
    try {
      wav = await api.wavStart();
      stopWavPolling();
      wavTimer = setInterval(pollWav, 500);
    } catch (e) {
      app.fail(e);
    }
  }

  async function stopWav() {
    stopWavPolling();
    wav = await api.wavStop().catch((e) => {
      app.fail(e);
      return wav;
    });
    if (wav?.path) wavPath = wav.path;
  }

  // WAV → text with the realtime engine.
  let wavPath = $state("");
  const localMode = app.settings?.CaptionMode !== "LlmApi";
  let language = $state(localMode ? localLanguage(app.settings?.LocalRecognitionLanguage) : (app.settings?.RecognitionLanguage ?? "auto"));
  let recognizing = $state(false);
  let results = $state<Array<{ startMs: number; endMs: number; text: string }> | null>(null);
  let recognizeError = $state("");

  async function recognize() {
    recognizing = true;
    recognizeError = "";
    results = null;
    try {
      results = await api.recognizeWav(wavPath, language);
    } catch (e) {
      recognizeError = errorText(e);
    } finally {
      recognizing = false;
    }
  }

  onMount(() => {
    refresh();
    pollWav().then(() => {
      if (wav?.capturing) wavTimer = setInterval(pollWav, 500);
    });
    // Dropping a .wav anywhere on the window fills the path.
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    getCurrentWebview()
      .onDragDropEvent((e) => {
        if (e.payload.type !== "drop") return;
        const file = e.payload.paths.find((p) => p.toLowerCase().endsWith(".wav"));
        if (file) wavPath = file;
      })
      .then((fn) => (cancelled ? fn() : (unlisten = fn)));
    return () => {
      cancelled = true;
      unlisten?.();
    };
  });
  onDestroy(() => {
    stopTest();
    stopWavPolling();
  });
</script>

<div class="page">
  <div class="row">
    <h1>{t("Audio.Title")}</h1>
    <span class="spacer"></span>
    <button onclick={refresh}>{t("Audio.Refresh")}</button>
  </div>

  <section class="card block">
    <h2>{t("Audio.Output")}</h2>
    {#if devices.output}
      <p>{devices.output.name}</p>
    {:else}
      <p class="notice warn small">{t("Audio.NoOutput")}</p>
    {/if}
  </section>

  <section class="card block">
    <h2>{t("Audio.Input")}</h2>
    {#if devices.inputs.length === 0}
      <p class="notice warn small">{t("Audio.NoInput")}</p>
    {:else}
      <div class="row">
        <select class="grow" bind:value={micId} disabled={testing}>
          {#each devices.inputs as d}<option value={d.id}>{d.name}</option>{/each}
        </select>
        {#if testing}
          <button onclick={stopTest}>{t("Audio.MeterStop")}</button>
        {:else}
          <button class="primary" onclick={startTest}>{t("Audio.MeterStart")}</button>
        {/if}
      </div>
      <div class="row">
        <span class="small muted label">{t("Audio.Meter")}</span>
        <div class="meter">
          <div class="fill" style="width: {Math.min(100, level * 100)}%"></div>
          <div class="peak" style="left: {Math.min(100, peak * 100)}%"></div>
        </div>
      </div>
    {/if}
  </section>

  <section class="card block">
    <h2>{t("Audio.CaptureHeader")}</h2>
    <p class="small muted">{t("Audio.CaptureIntro")}</p>
    <div class="row">
      {#if wav?.capturing}
        <button class="danger" onclick={stopWav}>{t("Audio.Stop")}</button>
        <span class="small">{t("Audio.Capturing", clock(wav.elapsedMs), wav.seconds.toFixed(1))}</span>
      {:else}
        <button class="primary" disabled={!devices.output} onclick={startWav}>{t("Audio.StartCapture")}</button>
        {#if wav?.path}
          <span class="small">{t("Audio.Saved", wav.seconds.toFixed(1))}</span>
        {/if}
      {/if}
    </div>
    {#if wav?.path}
      <div class="row">
        <code class="small grow path">{wav.path}</code>
        <button class="ghost" onclick={() => api.openPath(wav!.path!, true).catch(app.fail.bind(app))}>{t("Home.OpenFolder")}</button>
      </div>
    {/if}
    {#if wav?.error}<p class="notice bad small">{wav.error}</p>{/if}
  </section>

  <section class="card block">
    <h2>{t("Audio.RecognizeHeader")}</h2>
    <p class="small muted">{t("Audio.RecognizeIntro")}</p>
    <div class="row">
      <input class="grow" bind:value={wavPath} placeholder={t("Audio.WavPath")} disabled={recognizing} />
      {#if wav?.path && !wav.capturing && wavPath !== wav.path}
        <button class="ghost" onclick={() => (wavPath = wav!.path!)}>{t("Audio.UseLast")}</button>
      {/if}
    </div>
    <div class="row">
      <label class="field inline">
        <span>{t("Audio.RecognitionLanguage")}</span>
        <select bind:value={language} disabled={recognizing}>
          {#if !localMode}<option value="auto">{langName("auto")}</option>{/if}
          {#each LOCAL_LANGUAGES as code (code)}
            <option value={code}>{langName(code)}</option>
          {/each}
        </select>
      </label>
      <button class="primary" disabled={recognizing || !wavPath.trim()} onclick={recognize}>
        {recognizing ? t("Audio.Recognizing") : t("Audio.Recognize")}
      </button>
      {#if results}<span class="small muted">{t("Audio.RecognizeDone", results.length)}</span>{/if}
    </div>
    {#if recognizeError}<p class="notice bad small">{recognizeError}</p>{/if}
    {#if results && results.length > 0}
      <ol class="results">
        {#each results as r}
          <li><span class="muted">[{clock(r.startMs)}–{clock(r.endMs)}]</span> {r.text}</li>
        {/each}
      </ol>
    {/if}
  </section>

  <section class="card block">
    <h2>{t("Audio.Windows")}</h2>
    <ul>
      {#each devices.windows as w}<li>{w.title}</li>{/each}
    </ul>
  </section>
</div>

<style>
  .block {
    padding: 14px 16px;
    display: grid;
    gap: 10px;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .label {
    min-width: 72px;
  }
  .meter {
    position: relative;
    flex: 1;
    height: 10px;
    border-radius: 5px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .fill {
    height: 100%;
    background: linear-gradient(90deg, var(--accent), #6fae86);
    transition: width 0.08s linear;
  }
  .peak {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 2px;
    background: var(--ink);
    opacity: 0.5;
  }
  .inline {
    display: flex;
    flex-direction: row;
    align-items: center;
    gap: 6px;
  }
  .path {
    overflow-wrap: anywhere;
  }
  .results {
    margin: 0;
    padding-left: 22px;
    max-height: 320px;
    overflow: auto;
    font-family: Consolas, "Microsoft YaHei UI", monospace;
    font-size: 13px;
  }
  ul {
    margin: 0;
    padding-left: 18px;
    max-height: 280px;
    overflow: auto;
  }
</style>
