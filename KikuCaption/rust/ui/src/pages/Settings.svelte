<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorText, LOCAL_LANGUAGES, localLanguage, type CaptureDevice, type ModelStatus, type RenderDevice, type Settings, type VoiceprintInfo } from "../api";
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
      RememberSpeakerVoices: s.RememberSpeakerVoices === true,
      VoiceInstalled: s.VoiceInstalled === true,
      VoiceEnabled: s.VoiceEnabled === true,
      VoiceHotkey: typeof s.VoiceHotkey === "string" && s.VoiceHotkey.trim() ? s.VoiceHotkey : "Ctrl+Alt+Space",
      VoiceSourceLanguage: typeof s.VoiceSourceLanguage === "string" && s.VoiceSourceLanguage ? s.VoiceSourceLanguage : "auto",
      VoiceTargetLanguage: typeof s.VoiceTargetLanguage === "string" && s.VoiceTargetLanguage ? s.VoiceTargetLanguage : "auto",
      VoiceMicrophoneDeviceId: typeof s.VoiceMicrophoneDeviceId === "string" ? s.VoiceMicrophoneDeviceId : "",
      VoiceOutputDeviceId: typeof s.VoiceOutputDeviceId === "string" ? s.VoiceOutputDeviceId : "",
      VoiceMonitorDeviceId: typeof s.VoiceMonitorDeviceId === "string" ? s.VoiceMonitorDeviceId : "",
      VoiceMonitorVolume: (() => {
        const n = typeof s.VoiceMonitorVolume === "number" ? s.VoiceMonitorVolume : Number(s.VoiceMonitorVolume);
        return Number.isFinite(n) ? Math.min(1, Math.max(0, n)) : 0.6;
      })(),
      VoicePassthrough: s.VoicePassthrough !== false,
      VoiceWriteToCaptions: s.VoiceWriteToCaptions !== false,
      VoicePreRollMs: typeof s.VoicePreRollMs === "number" ? s.VoicePreRollMs : 300,
      VoiceMinHoldMs: typeof s.VoiceMinHoldMs === "number" ? s.VoiceMinHoldMs : 300,
      VoiceMaxHoldSeconds: typeof s.VoiceMaxHoldSeconds === "number" ? s.VoiceMaxHoldSeconds : 60,
    };
  }

  // Each tab edits a draft; Save writes it.
  let draft = $state<Settings>(withCaptionDefaults({ ...app.settings! }));
  let saving = $state(false);
  let status = $state<{ text: string; kind: "ok" | "bad" } | null>(null);
  let models = $state<ModelStatus[]>([]);
  let inputs = $state<CaptureDevice[]>([]);
  let outputs = $state<RenderDevice[]>([]);
  let hotkeyWarn = $state("");
  let voiceprints = $state<VoiceprintInfo[]>([]);
  let voiceprintError = $state("");

  function voiceWhen(ms: number): string {
    const date = new Date(ms);
    return Number.isNaN(date.getTime()) ? "" : date.toLocaleString();
  }

  async function loadVoiceprints() {
    try {
      voiceprints = await api.voiceprints();
      voiceprintError = "";
    } catch (e) {
      voiceprintError = errorText(e);
    }
  }

  async function renameVoice(from: string, raw: string) {
    const to = raw.trim();
    if (!to || to === from) {
      await loadVoiceprints();
      return;
    }
    try {
      voiceprints = await api.renameVoiceprint(from, to);
      voiceprintError = "";
    } catch (e) {
      voiceprintError = errorText(e);
      await loadVoiceprints();
    }
  }

  async function deleteVoice(name: string) {
    try {
      voiceprints = await api.deleteVoiceprint(name);
      voiceprintError = "";
    } catch (e) {
      voiceprintError = errorText(e);
    }
  }

  async function deleteAllVoices() {
    if (!confirm(t("Caption.RememberVoicesDeleteAllConfirm"))) return;
    try {
      await api.deleteAllVoiceprints();
      voiceprints = [];
      voiceprintError = "";
    } catch (e) {
      voiceprintError = errorText(e);
      await loadVoiceprints();
    }
  }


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
    void loadVoiceprints();
    try {
      models = await api.modelStatus();
    } catch {
      models = [];
    }
    try {
      inputs = (await api.devices()).inputs;
    } catch {
      inputs = [];
    }
    try {
      outputs = await api.renderDevices();
    } catch {
      outputs = [];
    }
  });

  const MODIFIER_KEYS = new Set(["Control", "Alt", "Shift", "Meta"]);

  function hotkeyName(key: string): string | null {
    const named: Record<string, string> = {
      " ": "Space",
      Spacebar: "Space",
      Backspace: "Backspace",
      Escape: "Esc",
      Enter: "Enter",
      Tab: "Tab",
      ArrowUp: "Up",
      ArrowDown: "Down",
      ArrowLeft: "Left",
      ArrowRight: "Right",
      Delete: "Delete",
    };
    if (named[key]) return named[key];
    if (/^F\d{1,2}$/.test(key)) return key;
    if (key.length === 1) return key.toUpperCase();
    return null;
  }

  function captureHotkey(e: KeyboardEvent) {
    e.preventDefault();
    if (MODIFIER_KEYS.has(e.key)) return;
    const parts: string[] = [];
    if (e.ctrlKey) parts.push("Ctrl");
    if (e.altKey) parts.push("Alt");
    if (e.shiftKey) parts.push("Shift");
    if (e.metaKey) parts.push("Super");
    const key = hotkeyName(e.key);
    if (!key || parts.length === 0) {
      hotkeyWarn = t("Voice.HotkeyNeedModifier");
      return;
    }
    parts.push(key);
    draft.VoiceHotkey = parts.join("+");
    hotkeyWarn = "";
  }

  let testing = $state(false);

  /** Plays one synthesized sentence on the monitor device (or the default speakers), never into CABLE Input. */
  async function testVoice() {
    testing = true;
    try {
      await api.voiceTest();
    } catch (e) {
      status = { text: errorText(e), kind: "bad" };
    } finally {
      testing = false;
    }
  }

  async function saveSettings() {
    saving = true;
    status = null;
    try {
      const next = withCaptionDefaults(draft);
      draft = next;
      await api.saveSettings(next);
      // The backend keeps VoiceInstalled / VoiceEnabled (owned by the environment page's commands).
      const installed = app.settings?.VoiceInstalled ?? next.VoiceInstalled;
      const enabled = app.settings?.VoiceEnabled ?? next.VoiceEnabled;
      app.settings = { ...next, VoiceInstalled: installed, VoiceEnabled: enabled };
      setLang(draft.UiLanguage);
      if (installed) {
        try {
          app.voice = enabled ? await api.voiceReload() : null;
          status = { text: t("Settings.Saved"), kind: "ok" };
        } catch (reloadError) {
          status = { text: `${t("Settings.Saved")} ${errorText(reloadError)}`, kind: "bad" };
        }
      } else {
        status = { text: t("Settings.Saved"), kind: "ok" };
      }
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
        <label class="check" class:off={!draft.SpeakerLabels}>
          <input type="checkbox" bind:checked={draft.RememberSpeakerVoices} disabled={!draft.SpeakerLabels} />
          {t("Caption.RememberVoices")}
        </label>
        <span>{t("Caption.RememberVoicesHint")}</span>
        {#if voiceprintError}<span class="bad">{voiceprintError}</span>{/if}
        {#if voiceprints.length === 0}
          <span>{t("Caption.RememberVoicesEmpty")}</span>
        {:else}
          <div class="voices">
            {#each voiceprints as person (person.name)}
              <div class="row">
                <input
                  value={person.name}
                  aria-label={t("Speaker.Rename")}
                  onchange={(e) => renameVoice(person.name, e.currentTarget.value)}
                />
                <span class="small muted">{voiceWhen(person.updatedAtMs)} · {t("Caption.RememberVoicesMeetings", person.meetingCount)}</span>
                <button type="button" onclick={() => deleteVoice(person.name)}>{t("Caption.RememberVoicesDelete")}</button>
              </div>
            {/each}
            <div>
              <button type="button" class="danger" onclick={deleteAllVoices}>{t("Caption.RememberVoicesDeleteAll")}</button>
            </div>
          </div>
        {/if}
      </div>
      <label class="check"><input type="checkbox" bind:checked={draft.TranslationEnabled} /> {t("General.DefaultTranslationEnabled")}</label>
      <div class="field">
        <label class="check"><input type="checkbox" bind:checked={draft.SentenceSplitEnabled} /> {t("General.SentenceSplit")}</label>
        <span>{t("General.SentenceSplitHint")}</span>
      </div>
      <div class="field">
        <label class="check"><input type="checkbox" bind:checked={draft.MinutesRolling} /> {t("Minutes.RollingSetting")}</label>
        <span>{t("Minutes.RollingSettingHint")}</span>
      </div>
      <label class="field">
        <span>{t("Minutes.OutputLanguage")}</span>
        <select value={draft.SummaryOutputLanguage ?? ""} onchange={(e) => (draft.SummaryOutputLanguage = e.currentTarget.value || null)}>
          <option value="">{t("Minutes.FollowUi")}</option>
          <option value="zh">{langName("zh")}</option>
          <option value="ja">{langName("ja")}</option>
          <option value="en">{langName("en")}</option>
        </select>
      </label>
      <label class="field">
        <span>{t("General.OutputDirectory")}</span>
        <input bind:value={draft.OutputDirectory} placeholder={app.outputRoot} />
      </label>
      <label class="check"><input type="checkbox" bind:checked={draft.CloseToTray} /> {t("General.CloseToTray")}</label>
      <div class="row">
        {#if status}<span class="small {status.kind === 'bad' ? 'bad' : 'muted'}">{status.text}</span>{/if}
        <span class="spacer"></span>
        <button class="primary" disabled={saving} onclick={saveSettings}>{saving ? t("Settings.Saving") : t("Settings.Save")}</button>
      </div>
    </section>
    {#if draft.VoiceInstalled}
      <section class="card form">
        <h2>{t("Voice.Title")}</h2>
        <p class="small muted">{t("Voice.SettingsIntro")}</p>
        <p class="small muted">{t("Voice.EnvHint")}</p>
        <p class="small muted">{t("Voice.Privacy")}</p>
        <label class="field">
          <span>{t("Voice.Hotkey")}</span>
          <input readonly value={draft.VoiceHotkey} placeholder={t("Voice.HotkeyHint")} onkeydown={captureHotkey} />
          <span>{t("Voice.HotkeyHint")}</span>
        </label>
        {#if hotkeyWarn}<span class="small bad">{hotkeyWarn}</span>{/if}
        <div class="row">
          <label class="field">
            <span>{t("Voice.SourceLanguage")}</span>
            <select bind:value={draft.VoiceSourceLanguage}>
              <option value="auto">{langName("auto")}</option>
              <option value="ja">{langName("ja")}</option>
              <option value="en">{langName("en")}</option>
              <option value="zh">{langName("zh")}</option>
            </select>
          </label>
          <label class="field">
            <span>{t("Voice.TargetLanguage")}</span>
            <select bind:value={draft.VoiceTargetLanguage}>
              <option value="auto">{langName("auto")}</option>
              <option value="en">{langName("en")}</option>
              <option value="ja">{langName("ja")}</option>
              <option value="zh">{langName("zh")}</option>
            </select>
            <span>{t("Voice.TargetAutoHint")}</span>
          </label>
        </div>
        <label class="field">
          <span>{t("Voice.Microphone")}</span>
          <select bind:value={draft.VoiceMicrophoneDeviceId}>
            <option value="">{t("Voice.MicFollow")}</option>
            {#each inputs as d (d.id)}<option value={d.id}>{d.name}</option>{/each}
          </select>
        </label>
        <label class="field">
          <span>{t("Voice.Output")}</span>
          <select bind:value={draft.VoiceOutputDeviceId}>
            <option value="">{t("Voice.OutputAuto")}</option>
            {#each outputs as d (d.id)}<option value={d.id}>{d.name}{d.isVbCable ? " · VB-CABLE" : ""}</option>{/each}
          </select>
        </label>
        <label class="field">
          <span>{t("Voice.Monitor")}</span>
          <select bind:value={draft.VoiceMonitorDeviceId}>
            <option value="">{t("Voice.MonitorOff")}</option>
            {#each outputs as d (d.id)}<option value={d.id}>{d.name}</option>{/each}
          </select>
        </label>
        <label class="field">
          <span>{t("Voice.MonitorVolume")} · {Math.round(draft.VoiceMonitorVolume * 100)}%</span>
          <input type="range" min="0" max="1" step="0.05" bind:value={draft.VoiceMonitorVolume} />
        </label>
        <label class="check"><input type="checkbox" bind:checked={draft.VoicePassthrough} /> {t("Voice.Passthrough")}</label>
        <label class="check"><input type="checkbox" bind:checked={draft.VoiceWriteToCaptions} /> {t("Voice.WriteCaptions")}</label>
        <div class="row">
          <button disabled={testing} onclick={testVoice}>{t("Voice.Test")}</button>
          <span class="small muted">{t("Voice.TestHint")}</span>
        </div>
        <div class="row">
          {#if status}<span class="small {status.kind === 'bad' ? 'bad' : 'muted'}">{status.text}</span>{/if}
          <span class="spacer"></span>
          <button class="primary" disabled={saving} onclick={saveSettings}>{saving ? t("Settings.Saving") : t("Settings.Save")}</button>
        </div>
      </section>
    {/if}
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
  .check.off {
    opacity: 0.55;
  }
  .voices {
    display: grid;
    gap: 8px;
  }
  .voices input {
    width: 10rem;
  }
</style>
