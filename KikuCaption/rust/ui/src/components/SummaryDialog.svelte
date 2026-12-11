<script lang="ts">
  import { onMount } from "svelte";
  import { api, clock, dateTime, errorText, on, type Meeting, type SummaryStats } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app, history, timeline } from "../store.svelte";
  import Modal from "./Modal.svelte";

  let { meeting, onclose }: { meeting: Meeting; onclose: () => void } = $props();

  let stats = $state<SummaryStats | null>(null);
  let meetingType = $state("single");
  let language = $state(app.settings?.SummaryOutputLanguage || (app.settings?.UiLanguage === "ja-JP" ? "ja" : app.settings?.UiLanguage === "en-US" ? "en" : "zh"));
  let versioned = $state(true);
  let phase = $state("");
  let busy = $state(false);
  let error = $state("");
  let result = $state("");

  onMount(() => {
    api.summaryStats(meeting.id).then((s) => (stats = s)).catch((e) => (error = errorText(e)));
    return on("summary-progress", (p) => (phase = p));
  });

  function phaseText(p: string): string {
    const name = p.replace(/\(.*$/, "");
    return t("Summary.Phase." + name);
  }

  function errorMessage(raw: string): string {
    const code = raw.split(":")[0];
    if (code === "InvalidConfig" || code === "Auth") return t("Summary.Error.NoApi");
    return `${t("Summary.Error.Failed")} ${raw}`;
  }

  async function generate() {
    busy = true;
    error = "";
    result = "";
    phase = "Preparing";
    try {
      // First summary: the default file name (what "has summary" looks for). Later: keep or replace.
      result = await api.summaryGenerate(meeting.id, meetingType, language, stats?.exists ? versioned : false);
      phase = "Completed";
      app.update({ SummaryOutputLanguage: language }).catch(() => {});
      if (timeline.meeting?.id === meeting.id) timeline.meeting.summaryExists = true;
      history.refresh();
    } catch (e) {
      phase = "Failed";
      error = errorMessage(errorText(e));
    } finally {
      busy = false;
    }
  }
</script>

<Modal title={t("Summary.Title")} width={560} onclose={() => !busy && onclose()}>
  <section class="info">
    <h3>{t("Summary.SessionInfo")}</h3>
    <dl>
      <dt>{t("Summary.Date")}</dt>
      <dd>{dateTime(meeting.startedAt)}</dd>
      <dt>{t("Summary.Count")}</dt>
      <dd>{stats?.count ?? "…"}</dd>
      <dt>{t("Summary.Duration")}</dt>
      <dd>{stats ? clock(stats.endMs - stats.startMs) : "…"}</dd>
      <dt>{t("Summary.SourceLang")}</dt>
      <dd>{langName(meeting.language)}</dd>
      <dt>{t("Summary.Directory")}</dt>
      <dd class="mono">{meeting.directory}</dd>
    </dl>
  </section>

  {#if stats && !stats.canGenerate}
    <p class="notice warn small">{meeting.isLive ? t("Summary.RunningHint") : t("Summary.NoFinalHint")}</p>
  {/if}

  <div class="row">
    <span class="label">{t("Summary.MeetingType")}</span>
    <label class="check"><input type="radio" bind:group={meetingType} value="single" /> {t("Summary.Single")}</label>
    <label class="check"><input type="radio" bind:group={meetingType} value="group" /> {t("Summary.Group")}</label>
  </div>
  <div class="row">
    <span class="label">{t("Summary.OutputLanguage")}</span>
    <select bind:value={language}>
      <option value="zh">{langName("zh")}</option>
      <option value="ja">{langName("ja")}</option>
      <option value="en">{langName("en")}</option>
    </select>
  </div>
  {#if stats?.exists}
    <p class="small muted">{t("Summary.ExistsPrompt")}</p>
    <div class="row">
      <label class="check"><input type="radio" bind:group={versioned} value={true} /> {t("Summary.SaveVersion")}</label>
      <label class="check"><input type="radio" bind:group={versioned} value={false} /> {t("Summary.Overwrite")}</label>
    </div>
  {/if}

  <p class="small faint">{t("Summary.PrivacyNote")}</p>

  {#if phase}
    <p class="notice {phase === 'Failed' ? 'bad' : phase === 'Completed' ? 'ok' : ''} small">{phaseText(phase)}</p>
  {/if}
  {#if error}<p class="notice bad small">{error}</p>{/if}

  {#snippet actions()}
    {#if result}
      <button onclick={() => api.openPath(result).catch(app.fail.bind(app))}>{t("Summary.OpenResult")}</button>
      <button onclick={() => api.openPath(result, true).catch(app.fail.bind(app))}>{t("Summary.ShowInFolder")}</button>
    {/if}
    <button onclick={onclose} disabled={busy}>{t("Summary.Close")}</button>
    <button class="primary" disabled={busy || !stats?.canGenerate} onclick={generate}>{t("Summary.GenerateBtn")}</button>
  {/snippet}
</Modal>

<style>
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 4px 14px;
    margin: 8px 0 0;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .label {
    min-width: 96px;
    color: var(--muted);
  }
</style>
