<script lang="ts">
  import { onMount } from "svelte";
  import { api, clock, dateTime, errorText, LOCAL_LANGUAGES, localLanguage, type CapturePreview, type Meeting, type StartOptions } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app, history, timeline } from "../store.svelte";
  import Timeline from "../components/Timeline.svelte";
  import StartDialog from "../components/StartDialog.svelte";
  import Minutes from "../components/Minutes.svelte";
  import Modal from "../components/Modal.svelte";
  import ContextMenu, { type ContextMenuItem } from "../components/ContextMenu.svelte";

  let showStart = $state(false);
  let opening = $state(false);
  let startPreviews = $state<CapturePreview[]>([]);
  let deleteTarget = $state<Meeting | null>(null);
  let historyMenu = $state<{ x: number; y: number; meeting: Meeting } | null>(null);
  let blocked = $state<string[]>([]);
  let busy = $state(false);
  let now = $state(Date.now());

  const s = $derived(app.settings!);
  const meeting = $derived(timeline.meeting);
  const running = $derived(app.running);
  const apiMode = $derived(s.CaptionMode === "LlmApi");
  function uiTarget(ui: string) {
    if (ui === "en-US") return "en";
    if (ui === "ja-JP") return "ja";
    return "zh";
  }
  const target = $derived(uiTarget(s.UiLanguage));
  const localLang = $derived(localLanguage(s.LocalRecognitionLanguage));
  const source = $derived(running && meeting?.isLive ? meeting.language : apiMode ? s.RecognitionLanguage : localLang);
  const voiceMeeting = $derived(running && meeting?.isLive && meeting.language ? meeting.language : apiMode ? s.RecognitionLanguage : localLang);
  const voiceTarget = $derived(resolveVoiceTarget(s.VoiceTargetLanguage || "auto", voiceMeeting));
  const sameLanguage = $derived(!!source && source.toLowerCase() !== "auto" && source.toLowerCase() === target);
  const elapsed = $derived(meeting?.isLive && running ? clock(now - new Date(meeting.startedAt).getTime()) : "");

  onMount(() => {
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  async function setLanguage(value: string) {
    await app.update({ RecognitionLanguage: value }).catch(app.fail.bind(app));
  }

  async function setLocalLanguage(value: string) {
    await app.update({ LocalRecognitionLanguage: value }).catch(app.fail.bind(app));
  }

  async function setTranslation(enabled: boolean) {
    try {
      await app.update({ TranslationEnabled: enabled });
      if (running) await api.setLiveTranslation(enabled);
    } catch (e) {
      app.fail(e);
    }
  }

  async function openStart() {
    if (opening || busy) return;
    opening = true;
    try {
      startPreviews = await api.capturePreviews();
    } catch (e) {
      startPreviews = [];
      app.fail(e);
    } finally {
      opening = false;
    }
    showStart = true;
  }

  async function start(options: StartOptions) {
    showStart = false;
    busy = true;
    blocked = [];
    try {
      const report = await api.start({
        ...options,
        recognitionLanguage: s.RecognitionLanguage,
        localRecognitionLanguage: localLang,
        translationEnabled: s.TranslationEnabled,
      });
      const blocks = report.checks.filter((c) => c.severity === "Block");
      if (blocks.length) {
        blocked = blocks.map((c) => c.detail || c.name);
        return;
      }
      const warns = report.checks.filter((c) => c.severity === "Warn");
      if (warns.length) app.notify(warns.map((c) => c.detail || c.name).join(" "), "warn");
      if (s.DefaultShowOverlay && !app.overlayVisible) api.showOverlay().catch(() => {});
    } catch (e) {
      app.notify(`${t("Error.StartFailed")} ${errorText(e)}`, "bad");
    } finally {
      busy = false;
    }
  }

  async function stop() {
    const previous = app.session;
    busy = true;
    app.session = "Stopping";
    try {
      await api.stop();
    } catch (e) {
      if (app.session === "Stopping") app.session = previous;
      app.fail(e);
    } finally {
      busy = false;
    }
  }

  function toggleOverlay() {
    (app.overlayVisible ? api.hideOverlay() : api.showOverlay()).catch(app.fail.bind(app));
  }

  function openHistoryMenu(e: MouseEvent, m: Meeting) {
    e.preventDefault();
    historyMenu = { x: e.clientX, y: e.clientY, meeting: m };
  }

  function historyMenuItems(m: Meeting): ContextMenuItem[] {
    return [
      { label: t("Home.OpenFolder"), onSelect: () => api.openPath(m.directory).catch(app.fail.bind(app)) },
      { label: t("History.Delete"), danger: true, onSelect: () => (deleteTarget = m) },
    ];
  }

  async function remove() {
    const target = deleteTarget;
    if (!target) return;
    deleteTarget = null;
    try {
      await api.deleteMeeting(target.id);
      if (timeline.meeting?.id === target.id) timeline.clear();
      await history.refresh();
    } catch (e) {
      app.notify(`${t("History.DeleteFailed")} ${errorText(e)}`, "bad");
    }
  }

  $effect(() => {
    if (running) historyMenu = null;
  });

  function stateLabel(state: string) {
    return t("Session.State." + state);
  }

  const VOICE_TARGETS = ["en", "ja", "zh"];

  /** Same rules as `kiku_core::resolve_voice_target`: a concrete code, never `auto`. */
  function resolveVoiceTarget(configured: string, meeting: string): { code: string; auto: boolean } {
    const chosen = voiceLanguageTag(configured);
    if (VOICE_TARGETS.includes(chosen)) return { code: chosen, auto: false };
    if (chosen !== "auto") return { code: "en", auto: false };
    const followed = voiceLanguageTag(meeting);
    return { code: VOICE_TARGETS.includes(followed) ? followed : "en", auto: true };
  }

  function voiceLanguageTag(code: string): string {
    const head = code.trim().toLowerCase().split(/[_-]/)[0] ?? "";
    if (head === "" || head === "auto") return "auto";
    if (head === "zh" || head === "cmn") return "zh";
    if (head === "ja" || head === "jp") return "ja";
    if (head === "en") return "en";
    return head;
  }
</script>

<div class="home">
  <header class="bar">
    <label class="field">
      <span>{t("Home.RecognitionLanguage")}</span>
      {#if apiMode}
        <select value={s.RecognitionLanguage} disabled={running} title={t("Home.LanguageTooltip")} onchange={(e) => setLanguage(e.currentTarget.value)}>
          <option value="auto">{langName("auto")}</option>
          <option value="ja">{langName("ja")}</option>
          <option value="en">{langName("en")}</option>
          <option value="zh">{langName("zh")}</option>
        </select>
      {:else}
        <select value={localLang} disabled={running} title={t("Home.LocalLanguageTooltip")} onchange={(e) => setLocalLanguage(e.currentTarget.value)}>
          {#each LOCAL_LANGUAGES as code (code)}
            <option value={code}>{langName(code)}</option>
          {/each}
        </select>
      {/if}
    </label>

    <div class="field">
      <span>{t("Home.Translation")}</span>
      <div class="row">
        <label class="check">
          <input type="checkbox" checked={s.TranslationEnabled} onchange={(e) => setTranslation(e.currentTarget.checked)} />
          <span class:dim={!s.TranslationEnabled || sameLanguage}>{langName(source)} → {langName(target)}</span>
        </label>
        {#if sameLanguage}
          <span class="chip">{t("Home.NoTranslationNeeded")}</span>
        {:else if s.TranslationEnabled && !app.keySet}
          <span class="chip warn">{t("Home.NotConfiguredConfigure")}</span>
        {/if}
      </div>
    </div>

    <span class="spacer"></span>

    <button title={t("Search.ShortcutHint")} onclick={() => app.openSearch()}>{t("Search.Open")}</button>
    <button onclick={toggleOverlay}>{app.overlayVisible ? t("Home.HideOverlay") : t("Home.ShowOverlay")}</button>
    {#if running}
      <button class="danger solid" disabled={busy || app.session === "Stopping"} onclick={stop}>{t("Home.Stop")}</button>
    {:else}
      <button class="primary" disabled={busy || opening} onclick={openStart}>{opening ? t("StartDialog.PreviewLoading") : t("Home.StartMeeting")}</button>
    {/if}
  </header>

  {#if s.VoiceEnabled}
    <section class="card voice">
      <div class="row">
        <strong>{t("Voice.Title")}</strong>
        <span class="chip">{t(`Voice.State.${app.voice?.state ?? "disabled"}`)}</span>
        {#if app.voice}<span class="small muted">{t("Voice.Queue", app.voice.queueLen)}</span>{/if}
        {#if app.voice?.last}<span class="small muted">{t("Voice.Latency", app.voice.last.latencyMs)}</span>{/if}
        <span class="spacer"></span>
      </div>
      <p class="small muted">
        {voiceTarget.auto ? t("Voice.EffectiveTargetAuto", langName(voiceTarget.code)) : t("Voice.EffectiveTarget", langName(voiceTarget.code))}
      </p>
      {#if app.voice?.hotkeyOk === false && app.voice.hotkeyError}
        <p class="notice bad small">{t("Voice.HotkeyError", app.voice.hotkeyError)}</p>
      {/if}
      {#if app.voice?.outputDevice}<p class="small muted">{t("Voice.OutputDevice", app.voice.outputDevice)}</p>{/if}
      {#if app.voice}<p class="small muted">{app.voice.passthrough ? t("Voice.PassthroughOn") : t("Voice.PassthroughOff")}</p>{/if}
      {#if app.voice?.last}
        <p><span class="small muted">{t("Voice.LastSource")}</span> {app.voice.last.sourceText}</p>
        <p><span class="small muted">{t("Voice.LastTranslation")}</span> {app.voice.last.translatedText}</p>
      {:else}
        <p class="small muted">{t("Voice.NoUtterance")}</p>
      {/if}
      {#if app.voice?.error}<p class="notice bad small">{app.voice.error}</p>{/if}
    </section>
  {/if}

  {#if app.recovery}
    <div class="notice warn row">
      <span>{app.recovery}</span>
      <span class="spacer"></span>
      <button class="ghost" onclick={() => (app.recovery = "")}>{t("Common.Close")}</button>
    </div>
  {/if}

  <div class="body" class:running>
    <section class="main card">
      <div class="meta">
        {#if meeting}
          <div class="seg" role="tablist">
            <button role="tab" class:on={timeline.view === "captions"} onclick={() => (timeline.view = "captions")}>{t("Home.ViewCaptions")}</button>
            <button role="tab" class:on={timeline.view === "minutes"} onclick={() => (timeline.view = "minutes")}>{t("Home.ViewMinutes")}</button>
          </div>
        {/if}
        {#if meeting}
          <div class="row">
            {#if meeting.isLive && running}
              <span class="chip live">● {stateLabel(app.session)}</span>
              <span class="mono">{elapsed}</span>
            {:else}
              <strong>{dateTime(meeting.startedAt)}</strong>
            {/if}
            <span class="muted small">{langName(meeting.language)}</span>
            <span class="muted small">{t("Timeline.HeaderPrefix")}{timeline.entries.length}{t("Timeline.HeaderSuffix")}</span>
            <span class="spacer"></span>
            {#if !meeting.isLive || !running}
              {#if meeting.hasRecording}
                <button onclick={() => api.openPlayback(meeting.id).catch(app.fail.bind(app))}>{t("Home.Playback")}</button>
              {/if}
            {/if}
          </div>
        {:else}
          <div class="row">
            <strong>{t("Session.Title")}</strong>
            <span class="muted small">{stateLabel(app.session)}</span>
          </div>
        {/if}
      </div>
      {#if meeting && timeline.view === "minutes"}
        <Minutes {meeting} />
      {:else}
      <Timeline
        entries={timeline.entries}
        partial={timeline.partial}
        partialActive={timeline.partialActive}
        partialSpeaker={timeline.partialSpeaker}
        speakerNames={timeline.speakerNames}
        onrename={(label, name) => timeline.rename(label, name)}
        onspeaker={(entry, label) => timeline.setLineSpeaker(entry, label)}
        ondelete={(entry) => timeline.deleteLine(entry)}
        live={meeting?.isLive && running}
        showTranslation={meeting?.isLive ? s.TranslationEnabled || timeline.entries.some((e) => e.translationState !== "none") : true}
      />
      {/if}
    </section>

    {#if !running}
    <aside class="history card">
      <div class="row head">
        <h3>{t("History.Title")}</h3>
        <span class="spacer"></span>
        <button class="ghost small" title={t("History.Refresh")} onclick={() => history.refresh()}>⟳</button>
      </div>
      {#if history.error}
        <p class="notice bad small">{t("History.LoadFailed")}</p>
      {:else if history.meetings.length === 0 && !history.loading}
        <p class="muted small pad">{t("History.Empty")}</p>
      {/if}
      <ul>
        {#each history.meetings as m (m.id)}
          <li oncontextmenu={(e) => openHistoryMenu(e, m)}>
            <button class="item" class:on={meeting?.id === m.id} disabled={running && !m.isLive} onclick={() => timeline.load(m.id).catch(app.fail.bind(app))}>
              <span class="row">
                <strong>{dateTime(m.startedAt)}</strong>
                {#if m.isLive}<span class="chip live">{t("Home.LiveBadge")}</span>{/if}
              </span>
              <span class="row small muted">
                <span>{langName(m.language)}</span>
                <span>· {m.segmentCount}</span>
                {#if m.hasRecording}<span class="chip">{t("History.HasRecording")}</span>{/if}
                {#if m.summaryExists}<span class="chip ok">{t("History.HasSummary")}</span>{/if}
              </span>
            </button>
          </li>
        {/each}
      </ul>
    </aside>
    {/if}
  </div>
</div>

{#if showStart}
  <StartDialog initial={startPreviews} onstart={start} onclose={() => (showStart = false)} />
{/if}

{#if historyMenu}
  <ContextMenu
    x={historyMenu.x}
    y={historyMenu.y}
    items={historyMenuItems(historyMenu.meeting)}
    onclose={() => (historyMenu = null)}
  />
{/if}

{#if deleteTarget}
  <Modal title={t("History.DeleteTitle")} width={440} onclose={() => (deleteTarget = null)}>
    <p>{t("History.DeleteConfirm")}</p>
    <p class="mono muted">{deleteTarget.directory}</p>
    {#snippet actions()}
      <button onclick={() => (deleteTarget = null)}>{t("Common.Cancel")}</button>
      <button class="danger solid" onclick={remove}>{t("History.Delete")}</button>
    {/snippet}
  </Modal>
{/if}

{#if blocked.length}
  <Modal title={t("Status.PreflightBlocked")} width={480} onclose={() => (blocked = [])}>
    <ul class="blocks">
      {#each blocked as b}<li>{b}</li>{/each}
    </ul>
    {#snippet actions()}
      <button class="primary" onclick={() => (blocked = [])}>{t("Common.Confirm")}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .voice {
    margin: 0 0 12px;
    padding: 12px 16px;
    display: grid;
    gap: 6px;
  }
  .home {
    height: 100vh;
    display: grid;
    grid-template-rows: auto auto 1fr;
    gap: 12px;
    padding: 16px 20px 18px;
  }
  .bar {
    display: flex;
    align-items: end;
    gap: 18px;
    flex-wrap: wrap;
  }
  .dim {
    color: var(--faint);
  }
  .body {
    min-height: 0;
    display: grid;
    grid-template-columns: 1fr 280px;
    gap: 12px;
  }
  .body.running {
    grid-template-columns: 1fr;
  }
  .main {
    min-height: 0;
    display: grid;
    grid-template-rows: auto 1fr;
    overflow: hidden;
  }
  .meta {
    padding: 10px 14px;
    border-bottom: 1px solid var(--line);
  }
  .seg {
    display: inline-flex;
    margin-bottom: 8px;
    border: 1px solid var(--line);
    border-radius: 8px;
    overflow: hidden;
  }
  .seg button {
    border: 0;
    border-radius: 0;
    padding: 4px 14px;
    background: transparent;
  }
  .seg button.on {
    background: var(--accent-soft);
    font-weight: 600;
  }
  .history {
    min-height: 0;
    display: grid;
    grid-template-rows: auto auto 1fr;
    overflow: hidden;
  }
  .head {
    padding: 10px 12px 6px;
  }
  .pad {
    padding: 0 12px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0 6px 8px;
    overflow: auto;
  }
  .item {
    display: grid;
    gap: 2px;
    width: 100%;
    text-align: left;
    border: 0;
    background: transparent;
    padding: 8px;
    border-radius: 8px;
  }
  .item:hover:not(:disabled) {
    background: var(--surface-2);
    border: 0;
  }
  .item.on {
    background: var(--accent-soft);
  }
  .blocks {
    padding-left: 18px;
    list-style: disc;
  }
  @media (max-width: 1000px) {
    .body:not(.running) {
      grid-template-columns: 1fr;
      grid-template-rows: 1fr 200px;
    }
  }
</style>
