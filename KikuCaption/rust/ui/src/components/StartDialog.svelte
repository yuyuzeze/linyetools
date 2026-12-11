<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { api, errorText, type CaptureDevice, type StartOptions } from "../api";
  import { t } from "../i18n.svelte";
  import { app } from "../store.svelte";
  import Modal from "./Modal.svelte";

  let { onstart, onclose }: { onstart: (options: StartOptions) => void; onclose: () => void } = $props();

  const s = app.settings!;
  let captureType = $state(s.CaptureType?.toLowerCase() === "window" ? "window" : "screen");
  let windowTitle = $state(s.CaptureTarget ?? "");
  let recordSystem = $state(s.RecordSystemAudio);
  let recordMic = $state(s.RecordMicrophone);
  let micId = $state<string | null>(s.MicrophoneDeviceId);
  let windows = $state<string[]>([]);
  let mics = $state<CaptureDevice[]>([]);
  let level = $state(0);
  let micUnavailable = $state(false);
  let error = $state("");
  let timer: ReturnType<typeof setInterval> | undefined;

  async function refreshDevices() {
    try {
      const d = await api.devices();
      windows = d.windows.map((w) => w.title);
      if (windowTitle && !windows.includes(windowTitle)) windows = [windowTitle, ...windows];
      mics = d.inputs;
      if (!micId || !mics.some((m) => m.id === micId)) {
        micId = mics.find((m) => m.isDefaultCommunications)?.id ?? mics[0]?.id ?? null;
      }
    } catch (e) {
      error = errorText(e);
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

  onMount(refreshDevices);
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
    onstart({
      captureType,
      captureTarget: isWindow ? windowTitle : null,
      recordSystemAudio: recordSystem,
      recordMicrophone: recordMic,
      microphoneDeviceId: recordMic ? micId : null,
    });
  }
</script>

<Modal title={t("StartDialog.Title")} width={560} {onclose}>
  <p class="muted">{t("StartDialog.Intro")}</p>

  <section class="group">
    <h3>{t("StartDialog.CaptureTarget")}</h3>
    <div class="row">
      <label class="check"><input type="radio" bind:group={captureType} value="screen" /> {t("StartDialog.WholeScreen")}</label>
      <label class="check"><input type="radio" bind:group={captureType} value="window" /> {t("StartDialog.SpecificWindow")}</label>
    </div>
    {#if isWindow}
      <div class="row">
        <select class="grow" bind:value={windowTitle}>
          <option value="" disabled>—</option>
          {#each windows as w}<option value={w}>{w}</option>{/each}
        </select>
        <button onclick={refreshDevices}>{t("StartDialog.RefreshWindows")}</button>
      </div>
      {#if !windowTitle}<p class="notice warn small">{t("StartDialog.WindowRequired")}</p>{/if}
    {/if}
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
        <button onclick={refreshDevices}>{t("StartDialog.RefreshDevices")}</button>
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
    <h3>{t("StartDialog.OutputLocation")}</h3>
    <p class="mono muted">{app.outputRoot}</p>
  </section>

  {#if error}<p class="notice bad small">{error}</p>{/if}

  {#snippet actions()}
    <button onclick={onclose}>{t("StartDialog.Cancel")}</button>
    <button class="primary" disabled={!canStart} onclick={start}>{t("StartDialog.Start")}</button>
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
