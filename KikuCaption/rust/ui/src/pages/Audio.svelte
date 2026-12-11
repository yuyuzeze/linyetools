<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { api, type Devices } from "../api";
  import { t } from "../i18n.svelte";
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

  onMount(refresh);
  onDestroy(stopTest);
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
  ul {
    margin: 0;
    padding-left: 18px;
    max-height: 280px;
    overflow: auto;
  }
</style>
