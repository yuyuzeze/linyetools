<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorText, LOCAL_LANGUAGES, localLanguage, type ModelStatus, type Settings } from "../api";
  import ApiSettings from "../components/ApiSettings.svelte";
  import { langName, setLang, t } from "../i18n.svelte";
  import { app } from "../store.svelte";

  type Tab = "general" | "subtitle" | "api" | "about";
  let tab = $state<Tab>("general");

  const DEFAULT_LOCAL_MODEL = "parakeet-tdt_ctc-0.6b-ja";

  /** Older settings files omit the caption fields; fill the same defaults the backend uses. */
  function withCaptionDefaults(s: Settings): Settings {
    const mode = s.CaptionMode === "LlmApi" ? "LlmApi" : "LocalCtc";
    const model = typeof s.LocalAsrModel === "string" && s.LocalAsrModel.trim() ? s.LocalAsrModel.trim() : DEFAULT_LOCAL_MODEL;
    return {
      ...s,
      CaptionMode: mode,
      LocalAsrModel: model,
      LocalRecognitionLanguage: localLanguage(s.LocalRecognitionLanguage),
      SpeakerLabels: s.SpeakerLabels !== false,
    };
  }

  // Each tab edits a draft; Save writes it.
  let draft = $state<Settings>(withCaptionDefaults({ ...app.settings! }));
  let saving = $state(false);
  let status = $state<{ text: string; kind: "ok" | "bad" } | null>(null);
  let models = $state<ModelStatus[]>([]);


  const localModel = $derived(models.find((m) => m.kind === "LocalAsrModel" && m.language === draft.LocalRecognitionLanguage) ?? null);

  const fonts = ["Segoe UI, Microsoft YaHei UI", "Microsoft YaHei UI", "Yu Gothic UI", "Meiryo", "Consolas"];

  const SUBTITLE_DEFAULTS = {
    DefaultShowOverlay: false,
    SubtitleFontSize: 26,
    SubtitleFontFamily: "Segoe UI, Microsoft YaHei UI",
    SubtitleOpacity: 0.85,
    SubtitleMaxLines: 4,
    SubtitleTopmost: true,
    ClickThrough: false,
    SubtitleShowOriginal: true,
    SubtitleShowTranslation: true,
    SubtitleOriginalColor: "#F5F5F5",
    SubtitleTranslationColor: "#6FC3FF",
    SubtitlePartialOpacity: 0.6,
  };

  onMount(async () => {
    try {
      models = await api.modelStatus();
    } catch {
      models = [];
    }
  });

  async function saveSettings() {
    saving = true;
    status = null;
    try {
      const next = withCaptionDefaults(draft);
      draft = next;
      await api.saveSettings(next);
      app.settings = { ...next };
      setLang(draft.UiLanguage);
      status = { text: t("Settings.Saved"), kind: "ok" };
    } catch (e) {
      status = { text: `${t("Settings.SaveFailed")} ${errorText(e)}`, kind: "bad" };
    } finally {
      saving = false;
    }
  }

  const previewBackground = $derived(`rgba(20, 22, 20, ${draft.SubtitleOpacity})`);

</script>

<div class="page">
  <h1>{t("Settings.Title")}</h1>
  <div class="tabs" role="tablist">
    {#each [["general", "Settings.Tab.General"], ["subtitle", "Settings.Tab.Subtitle"], ["api", "Settings.Tab.Api"], ["about", "Settings.Tab.About"]] as [id, key]}
      <button role="tab" class="tab" class:on={tab === id} aria-selected={tab === id} onclick={() => (tab = id as Tab)}>{t(key)}</button>
    {/each}
  </div>

  {#if app.running && tab !== "about"}
    <p class="notice small">{t("Settings.NextMeetingHint")}</p>
  {/if}

  {#if tab === "general"}
    <section class="card form">
      <label class="field">
        <span>{t("General.UiLanguage")}</span>
        <select bind:value={draft.UiLanguage}>
          <option value="zh-CN">简体中文</option>
          <option value="en-US">English</option>
          <option value="ja-JP">日本語</option>
        </select>
      </label>
      <label class="field">
        <span>{t("General.DefaultRecognitionLanguage")}</span>
        <select bind:value={draft.RecognitionLanguage} disabled={draft.CaptionMode !== "LlmApi"}>
          <option value="auto">{langName("auto")}</option>
          <option value="ja">{langName("ja")}</option>
          <option value="en">{langName("en")}</option>
          <option value="zh">{langName("zh")}</option>
        </select>
        {#if draft.CaptionMode !== "LlmApi"}<span>{t("General.LocalLanguageHint")}</span>{/if}
      </label>
      <div class="field">
        <label class="check"><input type="checkbox" bind:checked={draft.EnableSpeechRecognition} /> {t("General.EnableSpeechRecognition")}</label>
        <span>{t("General.EnableSpeechRecognitionHint")}</span>
      </div>
      <label class="field">
        <span>{t("Caption.Mode")}</span>
        <select bind:value={draft.CaptionMode}>
          <option value="LocalCtc">{t("Caption.Mode.LocalCtc")}</option>
          <option value="LlmApi">{t("Caption.Mode.LlmApi")}</option>
        </select>
        <span>{t("Caption.ModeHint")}</span>
      </label>
      {#if draft.CaptionMode === "LocalCtc"}
        <label class="field">
          <span>{t("Caption.LocalLanguage")}</span>
          <select bind:value={draft.LocalRecognitionLanguage}>
            {#each LOCAL_LANGUAGES as code (code)}
              <option value={code}>{langName(code)}</option>
            {/each}
          </select>
          <span>
            {t("Caption.LocalModel")}: {localModel ? t(localModel.nameKey) : "—"}
            · {localModel?.installed ? t("Models.Installed") : t("Models.Missing")}
          </span>
          <span>{t("Caption.LocalModelHint")}</span>
          {#if localModel && localModel.supportsHotwords === false}<span>{t("Caption.NoHotwordDecoding")}</span>{/if}
        </label>
      {/if}
      <div class="field">
        <label class="check"><input type="checkbox" bind:checked={draft.SpeakerLabels} /> {t("Caption.SpeakerLabels")}</label>
        <span>{t("Caption.SpeakerLabelsHint")}</span>
      </div>
      <label class="check"><input type="checkbox" bind:checked={draft.TranslationEnabled} /> {t("General.DefaultTranslationEnabled")}</label>
      <label class="field">
        <span>{t("General.DefaultRecordingTarget")}</span>
        <select bind:value={draft.CaptureType}>
          <option value="screen">{t("Capture.screen")}</option>
          <option value="window">{t("Capture.window")}</option>
        </select>
      </label>
      <label class="field">
        <span>{t("General.OutputDirectory")}</span>
        <input bind:value={draft.OutputDirectory} placeholder={app.outputRoot} />
      </label>
      <label class="check"><input type="checkbox" bind:checked={draft.LoadRecentOnStartup} /> {t("General.LoadRecentOnStartup")}</label>
      <label class="check"><input type="checkbox" bind:checked={draft.MinimizeToTray} /> {t("General.MinimizeToTray")}</label>
      <label class="check"><input type="checkbox" bind:checked={draft.CloseToTray} /> {t("General.CloseToTray")}</label>
      <label class="field narrow">
        <span>{t("General.LogRetentionDays")}</span>
        <input type="number" min="1" max="365" bind:value={draft.LogRetentionDays} />
      </label>
      <div class="row">
        {#if status}<span class="small {status.kind === 'bad' ? 'bad' : 'muted'}">{status.text}</span>{/if}
        <span class="spacer"></span>
        <button class="primary" disabled={saving} onclick={saveSettings}>{saving ? t("Settings.Saving") : t("Settings.Save")}</button>
      </div>
    </section>
  {:else if tab === "subtitle"}
    <div class="subtitle">
      <section class="card form">
        <label class="check"><input type="checkbox" bind:checked={draft.DefaultShowOverlay} /> {t("Subtitle.DefaultShowOverlay")}</label>
        <label class="field">
          <span>{t("Subtitle.FontSize")} · {draft.SubtitleFontSize}</span>
          <input type="range" min="14" max="64" step="1" bind:value={draft.SubtitleFontSize} />
        </label>
        <label class="field">
          <span>{t("Subtitle.FontFamily")}</span>
          <select bind:value={draft.SubtitleFontFamily}>
            {#each fonts as f}<option value={f}>{f}</option>{/each}
          </select>
        </label>
        <label class="field">
          <span>{t("Subtitle.BackgroundOpacity")} · {Math.round(draft.SubtitleOpacity * 100)}%</span>
          <input type="range" min="0" max="1" step="0.05" bind:value={draft.SubtitleOpacity} />
        </label>
        <label class="field">
          <span>{t("Subtitle.MaxLines")} · {draft.SubtitleMaxLines}</span>
          <input type="range" min="1" max="5" step="1" bind:value={draft.SubtitleMaxLines} />
        </label>
        <label class="field">
          <span>{t("Subtitle.PartialOpacity")} · {Math.round(draft.SubtitlePartialOpacity * 100)}%</span>
          <input type="range" min="0.2" max="1" step="0.05" bind:value={draft.SubtitlePartialOpacity} />
        </label>
        <div class="row">
          <label class="check"><input type="checkbox" bind:checked={draft.SubtitleTopmost} /> {t("Subtitle.Topmost")}</label>
          <label class="check"><input type="checkbox" bind:checked={draft.ClickThrough} /> {t("Subtitle.ClickThrough")}</label>
        </div>
        <span class="small muted">{t("Subtitle.ClickThroughHint")}</span>
        <div class="row">
          <label class="check"><input type="checkbox" bind:checked={draft.SubtitleShowOriginal} /> {t("Subtitle.ShowOriginal")}</label>
          <input type="color" bind:value={draft.SubtitleOriginalColor} title={t("Subtitle.OriginalColor")} />
          <label class="check"><input type="checkbox" bind:checked={draft.SubtitleShowTranslation} /> {t("Subtitle.ShowTranslation")}</label>
          <input type="color" bind:value={draft.SubtitleTranslationColor} title={t("Subtitle.TranslationColor")} />
        </div>
        <div class="row">
          <button onclick={() => (draft = { ...draft, ...SUBTITLE_DEFAULTS })}>{t("Subtitle.RestoreDefaults")}</button>
          {#if status}<span class="small {status.kind === 'bad' ? 'bad' : 'muted'}">{status.text}</span>{/if}
          <span class="spacer"></span>
          <button class="primary" disabled={saving} onclick={saveSettings}>{t("Settings.Save")}</button>
        </div>
      </section>
      <section class="preview-wrap">
        <span class="small muted">{t("Subtitle.Preview")}</span>
        <div class="preview" style="background: {previewBackground}; font-family: {draft.SubtitleFontFamily}; font-size: {draft.SubtitleFontSize}px">
          {#if draft.SubtitleShowOriginal}<p style="color: {draft.SubtitleOriginalColor}">{t("Subtitle.SampleOriginal")}</p>{/if}
          {#if draft.SubtitleShowTranslation}<p style="color: {draft.SubtitleTranslationColor}; font-size: 0.82em">{t("Subtitle.SampleTranslation")}</p>{/if}
          <p style="color: {draft.SubtitleOriginalColor}; opacity: {draft.SubtitlePartialOpacity}">{t("Subtitle.SamplePartial")}</p>
        </div>
      </section>
    </div>
  {:else if tab === "api"}
    <ApiSettings />
  {:else}
    <section class="card form">
      <h2>KikuCaption</h2>
      <p class="muted">{t("About.Version", app.version)} · {t("About.Engine")}</p>
      <p>{t("About.Description")}</p>
      <p class="small muted">{t("About.Privacy")}</p>
    </section>
  {/if}
</div>

<style>
  .tabs {
    display: flex;
    gap: 4px;
    border-bottom: 1px solid var(--line);
  }
  .tab {
    border: 0;
    border-bottom: 2px solid transparent;
    border-radius: 0;
    background: transparent;
    padding: 8px 14px;
    color: var(--muted);
  }
  .tab:hover:not(:disabled) {
    border: 0;
    border-bottom: 2px solid var(--line);
    background: transparent;
  }
  .tab.on {
    color: var(--ink);
    border-bottom-color: var(--accent);
  }
  .form {
    padding: 16px 18px;
    display: grid;
    gap: 14px;
    max-width: 760px;
  }
  .narrow {
    max-width: 200px;
  }
  .subtitle {
    display: grid;
    grid-template-columns: minmax(360px, 520px) 1fr;
    gap: 16px;
    align-items: start;
  }
  .preview-wrap {
    display: grid;
    gap: 6px;
    position: sticky;
    top: 0;
  }
  .preview {
    border-radius: 12px;
    padding: 14px 20px;
    display: grid;
    gap: 4px;
    text-align: center;
    line-height: 1.35;
    background-image: linear-gradient(45deg, #ccc 25%, transparent 25%);
  }
  .bad {
    color: var(--danger);
  }
</style>
