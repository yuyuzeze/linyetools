<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorText, type Settings, type TranslationConfig } from "../api";
  import { langName, setLang, t } from "../i18n.svelte";
  import { app } from "../store.svelte";

  type Tab = "general" | "subtitle" | "translation" | "about";
  let tab = $state<Tab>("general");

  // Each tab edits a draft; Save writes it.
  let draft = $state<Settings>({ ...app.settings! });
  let saving = $state(false);
  let status = $state<{ text: string; kind: "ok" | "bad" } | null>(null);
  let mediumInstalled = $state(false);

  let tr = $state<TranslationConfig | null>(null);
  let apiKey = $state("");
  let testStatus = $state<{ text: string; kind: "ok" | "warn" | "bad" | "" } | null>(null);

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
      mediumInstalled = (await api.modelStatus())[1]?.installed ?? false;
      tr = await api.translationConfig();
    } catch (e) {
      app.fail(e);
    }
  });

  async function saveSettings() {
    saving = true;
    status = null;
    try {
      await api.saveSettings(draft);
      app.settings = { ...draft };
      setLang(draft.UiLanguage);
      status = { text: t("Settings.Saved"), kind: "ok" };
    } catch (e) {
      status = { text: `${t("Settings.SaveFailed")} ${errorText(e)}`, kind: "bad" };
    } finally {
      saving = false;
    }
  }

  async function saveTranslation() {
    if (!tr) return;
    saving = true;
    testStatus = null;
    try {
      await api.saveTranslationConfig(tr);
      // The backend also saved the translation fields into settings.json.
      app.settings = await api.settings();
      draft = { ...app.settings };
      testStatus = { text: t("Tr.SettingsSaved"), kind: "ok" };
    } catch (e) {
      testStatus = { text: `${t("Tr.SettingsSaveFailed")} ${errorText(e)}`, kind: "bad" };
    } finally {
      saving = false;
    }
  }

  async function saveKey() {
    try {
      await api.saveApiKey(apiKey);
      apiKey = "";
      app.keySet = true;
      if (tr) tr.keySet = true;
      testStatus = { text: t("Tr.KeyConfigured"), kind: "ok" };
    } catch (e) {
      testStatus = { text: errorText(e), kind: "bad" };
    }
  }

  async function clearKey() {
    try {
      await api.clearApiKey();
      app.keySet = false;
      if (tr) tr.keySet = false;
      testStatus = { text: t("Tr.KeyNotConfigured"), kind: "warn" };
    } catch (e) {
      testStatus = { text: errorText(e), kind: "bad" };
    }
  }

  async function test() {
    testStatus = { text: t("Tr.Test.Testing"), kind: "" };
    try {
      const result = await api.testTranslation();
      testStatus = result.trim() ? { text: `${t("Tr.Test.Success")} ${result}`, kind: "ok" } : { text: t("Tr.Test.Empty"), kind: "warn" };
    } catch (e) {
      const code = errorText(e);
      const keys: Record<string, string> = {
        SameLanguage: "Tr.TestSameLanguage",
        Auth: "Tr.Test.Auth",
        RateLimited: "Tr.Test.RateLimited",
        ServiceUnavailable: "Tr.Test.Unavailable",
        Timeout: "Tr.Test.Timeout",
        Network: "Tr.Test.Network",
        InvalidConfig: "Tr.Test.InvalidConfig",
      };
      testStatus = { text: t(keys[code] ?? "Tr.Test.Failed"), kind: "bad" };
    }
  }

  const sameLanguage = $derived(!!tr && draft.RecognitionLanguage.toLowerCase() === tr.targetLanguage.toLowerCase());
  const previewBackground = $derived(`rgba(20, 22, 20, ${draft.SubtitleOpacity})`);
</script>

<div class="page">
  <h1>{t("Settings.Title")}</h1>
  <div class="tabs" role="tablist">
    {#each [["general", "Settings.Tab.General"], ["subtitle", "Settings.Tab.Subtitle"], ["translation", "Settings.Tab.Translation"], ["about", "Settings.Tab.About"]] as [id, key]}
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
        <select bind:value={draft.RecognitionLanguage}>
          <option value="ja">{langName("ja")}</option>
          <option value="zh">{langName("zh")}</option>
        </select>
      </label>
      <div class="field">
        <label class="check"><input type="checkbox" bind:checked={draft.EnableSpeechRecognition} /> {t("General.EnableSpeechRecognition")}</label>
        <span>{t("General.EnableSpeechRecognitionHint")}</span>
      </div>
      <div class="field">
        <label class="check">
          <input type="checkbox" bind:checked={draft.AutoCorrectAfterMeeting} disabled={!mediumInstalled && !draft.AutoCorrectAfterMeeting} />
          {t("General.AutoCorrectAfterMeeting")}
        </label>
        <span>{t("General.AutoCorrectHint")} {mediumInstalled ? t("General.AutoCorrectModelReady") : t("General.AutoCorrectModelMissing")}</span>
      </div>
      <div class="field">
        <label class="check"><input type="checkbox" bind:checked={draft.PrewarmWhisperInBackground} /> {t("General.PrewarmWhisper")}</label>
        <span>{t("General.PrewarmWhisperHint")}</span>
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
  {:else if tab === "translation"}
    {#if tr}
      <section class="card form">
        <p class="small muted">{t("Tr.Intro")}</p>
        <label class="check"><input type="checkbox" bind:checked={draft.TranslationEnabled} onchange={saveSettings} /> {t("Tr.Enable")}</label>
        <label class="field">
          <span>{t("Tr.Endpoint")}</span>
          <input bind:value={tr.endpoint} placeholder="https://" />
        </label>
        <div class="grid2">
          <label class="field"><span>{t("Tr.Model")}</span><input bind:value={tr.model} /></label>
          <label class="field"><span>{t("Tr.ApiVersion")}</span><input bind:value={tr.apiVersion} /></label>
          <label class="field">
            <span>{t("Tr.AuthMode")}</span>
            <select bind:value={tr.authMode}>
              <option value="Bearer">{t("Auth.Bearer")}</option>
              <option value="ApiKeyHeader">{t("Auth.ApiKeyHeader")}</option>
              <option value="None">{t("Auth.None")}</option>
            </select>
          </label>
          <label class="field"><span>{t("Tr.HeaderName")}</span><input bind:value={tr.headerName} disabled={tr.authMode === "None"} /></label>
          <label class="field"><span>{t("Tr.Proxy")}</span><input bind:value={tr.proxy} /></label>
          <label class="field">
            <span>{t("Tr.TargetLanguage")}</span>
            <select bind:value={tr.targetLanguage}>
              <option value="zh">{langName("zh")}</option>
              <option value="ja">{langName("ja")}</option>
              <option value="en">{langName("en")}</option>
            </select>
          </label>
          <label class="field"><span>{t("Tr.Timeout")}</span><input type="number" min="5" max="300" bind:value={tr.timeoutSeconds} /></label>
          <label class="field"><span>{t("Tr.MaxRetries")}</span><input type="number" min="0" max="10" bind:value={tr.maxRetries} /></label>
        </div>
        <p class="small">
          {t("Tr.CurrentDirection")}: {langName(draft.RecognitionLanguage)} → {langName(tr.targetLanguage)}
          {#if sameLanguage}<span class="chip warn">{t("Tr.SameLanguageNote")}</span>{/if}
        </p>

        <div class="key card">
          <span class="chip {tr.keySet ? 'ok' : 'warn'}">{tr.keySet ? t("Tr.KeyConfigured") : t("Tr.KeyNotConfigured")}</span>
          <div class="row">
            <input class="grow" type="password" autocomplete="off" bind:value={apiKey} placeholder={t("Tr.KeyPlaceholder")} />
            <button disabled={!apiKey.trim()} onclick={saveKey}>{t("Tr.SaveKey")}</button>
            <button class="danger" disabled={!tr.keySet} onclick={clearKey}>{t("Tr.ClearKey")}</button>
          </div>
        </div>

        <div class="row">
          {#if testStatus}<span class="small {testStatus.kind === 'bad' ? 'bad' : testStatus.kind === 'warn' ? 'warnc' : 'muted'}">{testStatus.text}</span>{/if}
          <span class="spacer"></span>
          <button onclick={test}>{t("Tr.TestConnection")}</button>
          <button class="primary" disabled={saving} onclick={saveTranslation}>{t("Tr.SaveSettings")}</button>
        </div>
      </section>
    {:else}
      <p class="muted">{t("Common.Loading")}</p>
    {/if}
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
  .grid2 {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .key {
    padding: 12px;
    display: grid;
    gap: 8px;
    box-shadow: none;
    background: var(--surface-2);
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
  .warnc {
    color: var(--warn);
  }
</style>
