<script lang="ts">
  import { onMount } from "svelte";
  import { api, bytes, errorText, on, type DependencyCheck, type InstallProgress, type ModelStatus } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app } from "../store.svelte";

  let { onhealth }: { onhealth: (overall: string) => void } = $props();

  let checks = $state<DependencyCheck[]>([]);
  let overall = $state("");
  let checking = $state(false);
  let checkedAt = $state("");
  let models = $state<ModelStatus[]>([]);
  let downloading = $state<string | null>(null);
  let progress = $state<InstallProgress | null>(null);
  let downloadError = $state("");
  let copied = $state("");

  async function recheck() {
    checking = true;
    try {
      const r = await api.environment();
      checks = r.checks;
      overall = r.overall;
      checkedAt = new Date().toLocaleTimeString();
      onhealth(r.overall);
      models = await api.modelStatus();
    } catch (e) {
      app.fail(e);
    } finally {
      checking = false;
    }
  }

  onMount(() => {
    recheck();
    return on("model-progress", (p) => {
      if (p.which === downloading) progress = p.progress;
    });
  });

  async function download(which: string) {
    downloading = which;
    progress = null;
    downloadError = "";
    try {
      await api.downloadModel(which);
      models = await api.modelStatus();
    } catch (e) {
      const text = errorText(e);
      if (!text.toLowerCase().includes("cancel")) downloadError = t("Models.Error", text);
    } finally {
      downloading = null;
      progress = null;
    }
  }

  function message(c: DependencyCheck): string {
    if (!c.messageCode) return c.detail ?? "";
    return t(c.messageCode, c.detail ?? "");
  }

  function remedy(c: DependencyCheck): string {
    if (!c.messageCode || c.status === "Ok" || c.skipped) return "";
    const key = c.messageCode.replace(/^EnvMsg\./, "EnvRem.");
    const text = t(key);
    return text === key ? "" : text;
  }

  function statusClass(c: DependencyCheck) {
    if (c.skipped) return "";
    return c.status === "Ok" ? "ok" : c.status === "Warning" ? "warn" : "bad";
  }

  async function copyDiagnostics() {
    const lines = [
      `KikuCaption ${app.version}`,
      `${t("Env.Title")}: ${overall} @ ${checkedAt}`,
      ...checks.map((c) => `- ${c.kind}: ${c.status}${c.skipped ? " (skipped)" : ""} ${c.messageCode ?? ""} ${c.detail ?? ""}`.trim()),
      ...models.map((m) => `- model ${m.componentId}: ${m.installed ? "installed" : "missing"} ${m.verificationLevel}`),
    ];
    try {
      // Paths are left out on purpose: they can contain the user name.
      await navigator.clipboard.writeText(lines.join("\n"));
      copied = t("Env.Copied");
    } catch {
      copied = t("Env.CopyFailed");
    }
    setTimeout(() => (copied = ""), 4000);
  }

  const KNOWN: ModelStatus[] = [
    { componentId: "parakeet-tdt_ctc-0.6b-ja", kind: "LocalAsrModel", nameKey: "Models.ParakeetJa", installed: false, sizeBytes: 0, totalBytes: 655_571_161, path: null, verificationLevel: "None", language: "ja" },
    { componentId: "parakeet-tdt-0.6b-v3", kind: "LocalAsrModel", nameKey: "Models.ParakeetEn", installed: false, sizeBytes: 0, totalBytes: 671_724_799, path: null, verificationLevel: "None", language: "en" },
    { componentId: "x-asr-zh-en", kind: "LocalAsrModel", nameKey: "Models.XasrZh", installed: false, sizeBytes: 0, totalBytes: 175_693_762, path: null, verificationLevel: "None", language: "zh" },
    { componentId: "silero-vad", kind: "VadModel", nameKey: "Models.SileroVad", installed: false, sizeBytes: 0, totalBytes: 643_854, path: null, verificationLevel: "None" },
    { componentId: "speaker-campplus", kind: "SpeakerModel", nameKey: "Models.SpeakerCampplus", installed: false, sizeBytes: 0, totalBytes: 28_281_139, path: null, verificationLevel: "None" },
  ];

  const rows = $derived(models.length ? models : KNOWN);

  function role(m: ModelStatus): string {
    if (m.kind === "VadModel") return t("Models.Role.Vad");
    if (m.kind === "SpeakerModel") return t("Models.Role.Speaker");
    return m.language ? t("Models.Role.RealtimeLang", langName(m.language)) : t("Models.Role.Realtime");
  }

  function tipKey(nameKey: string): string {
    return `${nameKey}.Tip`;
  }
</script>

<div class="page">
  <div class="row">
    <h1>{t("Env.Title")}</h1>
    {#if overall}
      <span class="chip {overall === 'Ok' ? 'ok' : overall === 'Warning' ? 'warn' : 'bad'}">{t("Env.Overall." + overall)}</span>
    {/if}
    <span class="spacer"></span>
    {#if checkedAt}<span class="small faint">{t("Env.LastChecked", checkedAt)}</span>{/if}
    <button onclick={copyDiagnostics} disabled={!checks.length}>{t("Env.CopyDiagnostics")}</button>
    <button class="primary" onclick={recheck} disabled={checking}>{checking ? t("Env.Health.Checking") : t("Env.Recheck")}</button>
  </div>
  {#if copied}<p class="notice ok small">{copied}</p>{/if}

  <section class="card list">
    {#each checks as c (c.kind)}
      <div class="check-row">
        <span class="chip {statusClass(c)}">{c.skipped ? t("Env.Status.Skipped") : t("Env.Status." + c.status)}</span>
        <div>
          <strong>{t("Env.Dep." + c.kind)}</strong>
          <p class="small">{message(c)}</p>
          {#if remedy(c)}<p class="small remedy">{remedy(c)}</p>{/if}
          {#if c.resolvedPath}<p class="mono faint">{c.resolvedPath}</p>{/if}
        </div>
      </div>
    {:else}
      <p class="muted pad">{checking ? t("Env.Msg.Checking") : t("Env.Msg.NotChecked")}</p>
    {/each}
  </section>

  <h2>{t("Models.Title")}</h2>
  <section class="models">
    {#each rows as m (m.componentId)}
      {@const tip = t(tipKey(m.nameKey))}
      <div class="card model" title={tip === tipKey(m.nameKey) ? "" : tip}>
        <div class="row">
          <strong>{t(m.nameKey)}</strong>
          <span class="spacer"></span>
          <span class="chip {m.verificationLevel === 'Verified' ? 'ok' : ''}">
            {m.verificationLevel === "Verified"
              ? t("Models.Installed")
              : m.installed
                ? t("Models.DownloadedPendingRuntime")
                : t("Models.Missing")}
          </span>
        </div>
        <p class="small muted">
          {role(m)}
          {m.installed ? ` · ${bytes(m.sizeBytes)}` : m.totalBytes ? ` · ${bytes(m.totalBytes)}` : ""}
        </p>
        {#if downloading === m.componentId}
          <div class="bar"><div style="width: {progress?.totalBytes ? Math.round((progress.completedBytes / progress.totalBytes) * 100) : 0}%"></div></div>
          <div class="row small">
            <span>{progress ? t(progress.phaseKey) : t("Install.Preparing")}</span>
            {#if progress?.totalBytes}<span class="muted">{bytes(progress.completedBytes)} / {bytes(progress.totalBytes)}</span>{/if}
            <span class="spacer"></span>
            <button onclick={() => api.cancelDownload()}>{t("Models.Cancel")}</button>
          </div>
        {:else if m.verificationLevel !== "Verified"}
          <div class="row">
            <button class="primary" disabled={downloading !== null} onclick={() => download(m.componentId)}>
              {downloadError ? t("Models.Retry") : t("Models.Download")}
            </button>
          </div>
        {/if}
      </div>
    {/each}
  </section>
  {#if downloadError}<p class="notice bad small">{downloadError}</p>{/if}
</div>

<style>
  .list {
    padding: 4px 0;
  }
  .pad {
    padding: 12px 16px;
  }
  .check-row {
    display: grid;
    grid-template-columns: 76px 1fr;
    gap: 12px;
    padding: 10px 16px;
    border-bottom: 1px solid var(--line);
  }
  .check-row:last-child {
    border-bottom: 0;
  }
  .check-row .chip {
    justify-content: center;
    align-self: start;
    margin-top: 2px;
  }
  .remedy {
    color: var(--warn);
  }
  .models {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
    gap: 12px;
  }
  .model {
    padding: 14px 16px;
    display: grid;
    gap: 8px;
  }
  .bar {
    height: 6px;
    border-radius: 3px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .bar > div {
    height: 100%;
    background: var(--accent);
    transition: width 0.2s;
  }
</style>
