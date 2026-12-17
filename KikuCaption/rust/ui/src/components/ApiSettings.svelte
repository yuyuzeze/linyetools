<script lang="ts">
  import { onMount } from "svelte";
  import {
    api,
    ASR_PROTOCOLS,
    errorText,
    FEATURE_FIELD,
    FEATURES,
    isAzureProtocol,
    isStreamingAsr,
    NO_HINT_PROTOCOLS,
    NO_MODEL_PROTOCOLS,
    TTS_PROTOCOLS,
    VOICE_PROTOCOLS,
    type ApiConfigView,
    type ApiFeatures,
    type ApiProvider,
    type FeatureKey,
    type FeaturePresetView,
    type FeatureSettings,
    type PresetView,
  } from "../api";
  import { langName, t } from "../i18n.svelte";
  import { app } from "../store.svelte";

  type Status = { text: string; kind: "ok" | "warn" | "bad" | "" };
  type Editor = { provider: ApiProvider; baseUrl: string; key: string; hasKey: boolean; isNew: boolean; advanced: boolean };

  let cfg = $state<ApiConfigView | null>(null);
  let loadError = $state("");
  let editor = $state<Editor | null>(null);
  let editorStatus = $state<Status | null>(null);
  let providerStatus = $state<Record<string, Status>>({});
  let primary = $state("");
  let features = $state<ApiFeatures | null>(null);
  let featureStatus = $state<Record<string, Status>>({});
  let featuresStatus = $state<Status | null>(null);
  let busy = $state(false);

  onMount(load);

  async function load() {
    try {
      const c = await api.apiConfig();
      cfg = c;
      primary = c.primaryProviderId;
      features = structuredClone(c.features);
      loadError = "";
    } catch (e) {
      loadError = errorText(e);
    }
  }

  async function refreshSettings() {
    app.settings = await api.settings();
    app.keySet = cfg?.status.find((s) => s.feature === "translation")?.ready ?? false;
  }

  function preset(id: string): PresetView | undefined {
    return cfg?.presets.find((p) => p.id === id);
  }

  function presetName(id: string) {
    const key = `Api.Preset.${id}`;
    const text = t(key);
    return text === key ? (preset(id)?.name ?? id) : text;
  }

  function providerName(id: string) {
    const p = cfg?.providers.find((v) => v.provider.Id === id)?.provider;
    if (!p) return "—";
    return p.Name.trim() || presetName(p.Preset);
  }

  function presetFeature(view: PresetView | undefined, f: FeatureKey): FeaturePresetView | null {
    if (!view) return null;
    switch (f) {
      case "asr":
        return view.asr;
      case "translation":
        return view.translation;
      case "summary":
        return view.summary;
      case "tts":
        return view.tts;
      case "speech-translation":
        return view.speechTranslation;
    }
  }

  /** The provider's preset can serve `f` (Azure Speech has no chat models). */
  function serves(p: ApiProvider, f: FeatureKey) {
    return presetFeature(preset(p.Preset), f) !== null;
  }

  /** Same order as `resolve_feature`: its own; else the primary if it serves `f`; else the first
   * provider that does; else the primary or the first (which then shows "not supported"). */
  function resolvedProvider(f: FeatureKey, fs: FeatureSettings): ApiProvider | undefined {
    const list = cfg?.providers.map((v) => v.provider) ?? [];
    const own = list.find((p) => fs.ProviderId && p.Id === fs.ProviderId);
    const prim = list.find((p) => p.Id === primary);
    return own ?? (prim && serves(prim, f) ? prim : undefined) ?? list.find((p) => serves(p, f)) ?? prim ?? list[0];
  }

  /** The preset matching the saved choice: for speech recognition the streaming one when the
   * saved protocol is streaming (an empty protocol means the segmented preset, as in Rust). */
  function featurePreset(f: FeatureKey, fs: FeatureSettings): FeaturePresetView | null {
    const provider = resolvedProvider(f, fs);
    const view = provider ? preset(provider.Preset) : undefined;
    if (f === "asr" && view?.asrStreaming && isStreamingAsr(fs.Protocol)) return view.asrStreaming;
    return presetFeature(view, f);
  }

  /** What "use preset" and a provider change pick: streaming recognition when offered. */
  function defaultPreset(f: FeatureKey, fs: FeatureSettings): FeaturePresetView | null {
    const provider = resolvedProvider(f, fs);
    const view = provider ? preset(provider.Preset) : undefined;
    if (f === "asr" && view?.asrStreaming) return view.asrStreaming;
    return presetFeature(view, f);
  }

  /** The provider's streaming and segmented recognition presets, when it offers both. */
  function asrMethods(fs: FeatureSettings): { stream: FeaturePresetView; segment: FeaturePresetView } | null {
    const provider = resolvedProvider("asr", fs);
    const view = provider ? preset(provider.Preset) : undefined;
    return view?.asrStreaming && view.asr ? { stream: view.asrStreaming, segment: view.asr } : null;
  }

  function setAsrMethod(fs: FeatureSettings, method: string) {
    const m = asrMethods(fs);
    if (!m) return;
    const fp = method === "stream" ? m.stream : m.segment;
    fs.Protocol = fp.protocol;
    fs.Model = fp.model;
  }

  function protocolOf(f: FeatureKey, fs: FeatureSettings) {
    return fs.Protocol || featurePreset(f, fs)?.protocol || (f === "asr" ? "chat-audio" : f === "tts" ? "openai-speech" : f === "speech-translation" ? "pipeline" : "");
  }

  function needsModel(f: FeatureKey, fs: FeatureSettings) {
    const p = protocolOf(f, fs);
    if (f === "speech-translation") return p === "qwen-livetranslate";
    return f !== "translation" && f !== "summary" ? NO_MODEL_PROTOCOLS.indexOf(p) < 0 : true;
  }

  /** The dictionary reaches the recognizer as a prompt or phrase list. */
  function supportsHints(p: string) {
    return NO_HINT_PROTOCOLS.indexOf(p) < 0;
  }

  /** Protocols of the provider's family: Azure ones for Azure Speech, the others otherwise. */
  function protocolsFor(f: FeatureKey, fs: FeatureSettings): string[] {
    const azure = resolvedProvider(f, fs)?.Preset === "azure";
    const all = f === "asr" ? ASR_PROTOCOLS : f === "tts" ? TTS_PROTOCOLS : f === "speech-translation" ? VOICE_PROTOCOLS : [];
    return all.filter((p) => isAzureProtocol(p) === azure);
  }

  function freeRegion(presetId: string) {
    return preset(presetId)?.freeRegion ?? false;
  }

  // ----- base URL from preset ----------------------------------------------------------------

  function presetBaseUrl(p: ApiProvider): string {
    const pr = preset(p.Preset);
    if (!pr || pr.regions.length === 0) return "";
    const ws = p.WorkspaceId.trim();
    if (p.Preset === "bailian" && ws && /^[A-Za-z0-9-]{1,64}$/.test(ws)) {
      if (p.Region === "intl") return `https://${ws}.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1`;
      if (p.Region !== "us") return `https://${ws}.cn-beijing.maas.aliyuncs.com/compatible-mode/v1`;
    }
    return (pr.regions.find((r) => r.id === p.Region) ?? pr.regions[0]).baseUrl;
  }

  function newProvider(presetId: string): ApiProvider {
    const pr = preset(presetId);
    return {
      Id: "",
      Preset: presetId,
      Name: presetName(presetId),
      Region: pr?.regions[0]?.id ?? "",
      WorkspaceId: "",
      AuthMode: pr?.freeRegion ? "ApiKeyHeader" : "Bearer",
      HeaderName: pr?.freeRegion ? "Ocp-Apim-Subscription-Key" : "Authorization",
      Proxy: "",
      ApiVersion: "",
      TimeoutSeconds: 60,
      MaxRetries: 2,
      ExactChatUrl: false,
    };
  }

  function startAdd() {
    const p = newProvider("bailian");
    editor = { provider: p, baseUrl: presetBaseUrl(p), key: "", hasKey: false, isNew: true, advanced: false };
    editorStatus = null;
  }

  function startEdit(id: string) {
    const v = cfg?.providers.find((x) => x.provider.Id === id);
    if (!v) return;
    editor = { provider: { ...v.provider }, baseUrl: v.baseUrl, key: "", hasKey: v.hasKey, isNew: false, advanced: false };
    editorStatus = null;
  }

  function onPresetChange() {
    if (!editor) return;
    const fresh = newProvider(editor.provider.Preset);
    editor.provider = { ...fresh, Id: editor.provider.Id };
    editor.baseUrl = presetBaseUrl(editor.provider);
  }

  function onRegionChange() {
    if (editor) editor.baseUrl = presetBaseUrl(editor.provider);
  }

  async function saveProvider() {
    if (!editor) return;
    busy = true;
    editorStatus = null;
    try {
      const key = editor.key.trim() ? editor.key.trim() : null;
      await api.saveApiProvider(editor.provider, editor.baseUrl.trim(), key);
      editor = null;
      await load();
      await refreshSettings();
      featuresStatus = { text: t("Api.ProviderSaved"), kind: "ok" };
    } catch (e) {
      editorStatus = { text: `${t("Api.SaveFailed")} ${errorText(e)}`, kind: "bad" };
    } finally {
      busy = false;
    }
  }

  async function clearKey() {
    if (!editor || editor.isNew) return;
    try {
      await api.clearApiProviderKey(editor.provider.Id);
      editor.hasKey = false;
      await load();
      editorStatus = { text: t("Api.KeyMissing"), kind: "warn" };
    } catch (e) {
      editorStatus = { text: errorText(e), kind: "bad" };
    }
  }

  async function deleteProvider(id: string) {
    if (!confirm(t("Api.DeleteConfirm", providerName(id)))) return;
    try {
      await api.deleteApiProvider(id);
      if (editor?.provider.Id === id) editor = null;
      await load();
      await refreshSettings();
    } catch (e) {
      providerStatus[id] = { text: errorText(e), kind: "bad" };
    }
  }

  async function setPrimary(id: string) {
    if (!features) return;
    // Features that follow the primary switch with it: a different kind of provider gets its own
    // model and protocol (a Bailian model sent to OpenAI answers 404 model_not_found).
    const before = new Map(FEATURES.map((f) => [f, resolvedProvider(f, fs(f))?.Preset]));
    primary = id;
    for (const f of FEATURES) if (!fs(f).ProviderId) onFeatureProviderChange(f, before.get(f));
    await saveFeatures(false);
  }

  function testMessage(code: string): string {
    const keys: Record<string, string> = {
      Auth: "Api.Test.Auth",
      RateLimited: "Api.Test.RateLimited",
      ServiceUnavailable: "Api.Test.Unavailable",
      Timeout: "Api.Test.Timeout",
      Network: "Api.Test.Network",
      InvalidConfig: "Api.Test.InvalidConfig",
      BadRequest: "Api.Test.BadRequest",
      InvalidResponse: "Api.Test.BadResponse",
      AzureComponent: "Api.Test.AzureComponent",
      AzureRuntime: "Api.Test.AzureRuntime",
    };
    const head = code.split(":")[0].trim();
    const detail = code.includes(":") ? code.slice(code.indexOf(":") + 1).trim() : "";
    const text = t(keys[head] ?? "Api.Test.Failed");
    return detail ? `${text} ${detail}` : keys[head] ? text : `${text} ${code}`;
  }

  async function testProvider(id: string) {
    providerStatus[id] = { text: t("Api.Testing"), kind: "" };
    try {
      const status = await api.testApiProvider(id);
      providerStatus[id] = { text: t("Api.Test.Reachable", status), kind: "ok" };
    } catch (e) {
      providerStatus[id] = { text: testMessage(errorText(e)), kind: "bad" };
    }
  }

  // ----- features ------------------------------------------------------------------------------

  function fs(f: FeatureKey): FeatureSettings {
    return features![FEATURE_FIELD[f]];
  }

  /** A different provider kind: take that preset's model, protocol and voice. */
  function onFeatureProviderChange(f: FeatureKey, previousPreset: string | undefined) {
    const s = fs(f);
    const p = resolvedProvider(f, s);
    if (!p || p.Preset === previousPreset) return;
    const fp = defaultPreset(f, s);
    s.Model = fp?.model ?? "";
    s.Protocol = fp?.protocol ?? "";
    s.Voice = fp?.voice ?? "";
  }

  function applyPreset(f: FeatureKey) {
    const s = fs(f);
    const fp = defaultPreset(f, s);
    if (!fp) return;
    s.Model = fp.model;
    s.Protocol = fp.protocol;
    s.Voice = fp.voice;
  }

  async function saveFeatures(showStatus = true) {
    if (!features) return false;
    busy = true;
    try {
      await api.saveApiFeatures(primary, $state.snapshot(features));
      await load();
      await refreshSettings();
      if (showStatus) featuresStatus = { text: t("Api.FeaturesSaved"), kind: "ok" };
      return true;
    } catch (e) {
      featuresStatus = { text: `${t("Api.SaveFailed")} ${errorText(e)}`, kind: "bad" };
      return false;
    } finally {
      busy = false;
    }
  }

  async function testFeature(f: FeatureKey) {
    featureStatus[f] = { text: t("Api.Testing"), kind: "" };
    if (!(await saveFeatures(false))) {
      featureStatus[f] = { text: featuresStatus?.text ?? t("Api.Test.Failed"), kind: "bad" };
      return;
    }
    try {
      const r = await api.testApiFeature(f);
      if ((f === "tts" || f === "speech-translation") && r.audio) {
        const audio = new Audio(`data:${r.mime ?? "audio/wav"};base64,${r.audio}`);
        await audio.play().catch(() => undefined);
        featureStatus[f] = { text: `${t("Api.Test.Played")} ${r.message}`, kind: "ok" };
      } else if (f === "asr" && !r.message.trim()) {
        featureStatus[f] = { text: t("Api.Test.AsrEmpty"), kind: "warn" };
      } else {
        featureStatus[f] = { text: `${t("Api.Test.Success")} ${r.message}`, kind: "ok" };
      }
    } catch (e) {
      featureStatus[f] = { text: testMessage(errorText(e)), kind: "bad" };
    }
  }

  function uiTarget(ui: string) {
    if (ui === "en-US") return "en";
    if (ui === "ja-JP") return "ja";
    return "zh";
  }

  function statusClass(s: Status | null | undefined) {
    if (!s) return "";
    return s.kind === "bad" ? "bad" : s.kind === "warn" ? "warnc" : s.kind === "ok" ? "okc" : "muted";
  }
</script>

{#if loadError}
  <p class="notice bad small">{loadError}</p>
{:else if !cfg || !features}
  <p class="muted">{t("Common.Loading")}</p>
{:else}
  <section class="card form">
    <p class="small muted">{t("Api.Intro")}</p>

    <div class="head">
      <h2>{t("Api.Providers")}</h2>
      <span class="spacer"></span>
      <button onclick={startAdd} disabled={!!editor}>{t("Api.AddProvider")}</button>
    </div>

    {#if cfg.providers.length === 0 && !editor}
      <p class="notice small">{t("Api.NoProviders")}</p>
    {/if}

    {#each cfg.providers as v (v.provider.Id)}
      <div class="provider card">
        <div class="row">
          <strong>{providerName(v.provider.Id)}</strong>
          <span class="chip">{presetName(v.provider.Preset)}</span>
          {#if v.provider.Id === primary}<span class="chip ok">{t("Api.Primary")}</span>{/if}
          <span class="chip {v.hasKey || v.provider.AuthMode === 'None' ? 'ok' : 'warn'}">
            {t("Api.Key")}: {v.hasKey ? t("Api.KeySaved") : t("Api.KeyMissing")}
          </span>
          <span class="spacer"></span>
          {#if v.provider.Id !== primary}<button onclick={() => setPrimary(v.provider.Id)}>{t("Api.SetPrimary")}</button>{/if}
          <button onclick={() => testProvider(v.provider.Id)}>{t("Api.Test")}</button>
          <button onclick={() => startEdit(v.provider.Id)} disabled={!!editor}>{t("Api.Edit")}</button>
          <button class="danger" onclick={() => deleteProvider(v.provider.Id)}>{t("Api.Delete")}</button>
        </div>
        <span class="small muted url">{v.baseUrl || (freeRegion(v.provider.Preset) && v.provider.Region ? v.provider.Region : "—")}</span>
        {#if providerStatus[v.provider.Id]}
          <span class="small {statusClass(providerStatus[v.provider.Id])}">{providerStatus[v.provider.Id].text}</span>
        {/if}
      </div>
    {/each}

    {#if editor}
      <div class="editor card">
        <div class="grid2">
          <label class="field">
            <span>{t("Api.Preset")}</span>
            <select bind:value={editor.provider.Preset} onchange={onPresetChange} disabled={!editor.isNew}>
              {#each cfg.presets as p (p.id)}<option value={p.id}>{presetName(p.id)}</option>{/each}
            </select>
          </label>
          <label class="field"><span>{t("Api.Name")}</span><input bind:value={editor.provider.Name} /></label>
          {#if (preset(editor.provider.Preset)?.regions.length ?? 0) > 1}
            <label class="field">
              <span>{t("Api.Region")}</span>
              <select bind:value={editor.provider.Region} onchange={onRegionChange}>
                {#each preset(editor.provider.Preset)?.regions ?? [] as r (r.id)}<option value={r.id}>{t(`Api.Region.${r.id}`)}</option>{/each}
              </select>
            </label>
          {/if}
          {#if freeRegion(editor.provider.Preset)}
            <label class="field">
              <span>{t("Api.AzureRegion")}</span>
              <input bind:value={editor.provider.Region} placeholder="eastus" />
            </label>
          {/if}
          {#if editor.provider.Preset === "bailian"}
            <label class="field">
              <span>{t("Api.Workspace")}</span>
              <input bind:value={editor.provider.WorkspaceId} oninput={onRegionChange} />
            </label>
          {/if}
        </div>
        {#if editor.provider.Preset === "bailian"}<span class="small muted">{t("Api.WorkspaceHint")}</span>{/if}
        {#if freeRegion(editor.provider.Preset)}
          <span class="small muted">{t("Api.AzureRegionHint")}</span>
          <span class="small muted">{t("Api.AzureOnlySpeech")}</span>
          <label class="field">
            <span>{t("Api.AzureEndpoint")}</span>
            <input bind:value={editor.baseUrl} placeholder="https://<resource>.cognitiveservices.azure.com" />
            <span class="small muted">{t("Api.AzureEndpointHint")}</span>
          </label>
        {:else}
          <label class="field">
            <span>{t("Api.BaseUrl")}</span>
            <input bind:value={editor.baseUrl} placeholder="https://" />
            <span class="small muted">{t("Api.BaseUrlHint")}</span>
          </label>
        {/if}
        <div class="field">
          <span>{t("Api.Key")} · {editor.hasKey ? t("Api.KeySaved") : t("Api.KeyMissing")}</span>
          <div class="row">
            <input class="grow" type="password" autocomplete="off" bind:value={editor.key} placeholder={t("Api.KeyPlaceholder")} />
            {#if !editor.isNew}<button class="danger" disabled={!editor.hasKey} onclick={clearKey}>{t("Api.ClearKey")}</button>{/if}
          </div>
        </div>
        <label class="check"><input type="checkbox" bind:checked={editor.advanced} /> {t("Api.Advanced")}</label>
        {#if editor.advanced}
          <div class="grid2">
            <label class="field">
              <span>{t("Api.AuthMode")}</span>
              <select bind:value={editor.provider.AuthMode}>
                <option value="Bearer">{t("Auth.Bearer")}</option>
                <option value="ApiKeyHeader">{t("Auth.ApiKeyHeader")}</option>
                <option value="None">{t("Auth.None")}</option>
              </select>
            </label>
            <label class="field"><span>{t("Api.HeaderName")}</span><input bind:value={editor.provider.HeaderName} disabled={editor.provider.AuthMode === "None"} /></label>
            <label class="field"><span>{t("Api.Proxy")}</span><input bind:value={editor.provider.Proxy} placeholder="http://127.0.0.1:7890" /></label>
            {#if !freeRegion(editor.provider.Preset)}<label class="field"><span>{t("Api.ApiVersion")}</span><input bind:value={editor.provider.ApiVersion} /></label>{/if}
            <label class="field"><span>{t("Api.Timeout")}</span><input type="number" min="5" max="600" bind:value={editor.provider.TimeoutSeconds} /></label>
            <label class="field"><span>{t("Api.MaxRetries")}</span><input type="number" min="0" max="10" bind:value={editor.provider.MaxRetries} /></label>
          </div>
          {#if !freeRegion(editor.provider.Preset)}<label class="check"><input type="checkbox" bind:checked={editor.provider.ExactChatUrl} /> {t("Api.ExactUrl")}</label>{/if}
        {/if}
        {#if (preset(editor.provider.Preset)?.docs.length ?? 0) > 0}
          <span class="small muted">{t("Api.Docs")}: {preset(editor.provider.Preset)?.docs.join(" · ")}</span>
        {/if}
        <div class="row">
          {#if editorStatus}<span class="small {statusClass(editorStatus)}">{editorStatus.text}</span>{/if}
          <span class="spacer"></span>
          <button onclick={() => (editor = null)}>{t("Api.Cancel")}</button>
          <button
            class="primary"
            disabled={busy || (!editor.baseUrl.trim() && !(freeRegion(editor.provider.Preset) && editor.provider.Region.trim()))}
            onclick={saveProvider}>{t("Api.SaveProvider")}</button
          >
        </div>
      </div>
    {/if}
  </section>

  {#if cfg.providers.length > 0}
    <section class="card form">
      <div class="head">
        <h2>{t("Api.Features")}</h2>
      </div>
      <p class="small muted">{t("Api.FeaturesHint")}</p>
      {#if app.settings?.CaptionMode !== "LlmApi"}<p class="notice small">{t("Api.AsrNotActive")}</p>{/if}

      {#each FEATURES as f (f)}
        {@const s = fs(f)}
        {@const fp = featurePreset(f, s)}
        {@const proto = protocolOf(f, s)}
        {@const methods = f === "asr" ? asrMethods(s) : null}
        {@const streaming = f === "asr" && isStreamingAsr(proto)}
        {@const ready = cfg.status.find((x) => x.feature === f)?.ready}
        {@const compatible = cfg.providers.filter((v) => serves(v.provider, f))}
        {@const prim = cfg.providers.find((v) => v.provider.Id === primary)?.provider}
        {@const followId = prim && serves(prim, f) ? primary : (compatible[0]?.provider.Id ?? primary)}
        <!-- The provider the first option already follows isn't listed again, unless it is pinned. -->
        {@const others = compatible.filter((v) => v.provider.Id !== followId || v.provider.Id === s.ProviderId)}
        <div class="feature card">
          <div class="row">
            <strong>{t(`Api.Feature.${f}`)}</strong>
            <span class="chip {ready ? 'ok' : 'warn'}">{ready ? t("Api.Ready") : t("Api.NotReady")}</span>
            <span class="spacer"></span>
            <button onclick={() => applyPreset(f)} disabled={!fp}>{t("Api.UsePreset")}</button>
            <button onclick={() => testFeature(f)} disabled={busy}>{t("Api.Test")}</button>
          </div>
          <div class="grid3">
            <label class="field">
              <span>{t("Api.Provider")}</span>
              <select
                value={s.ProviderId}
                onchange={(e) => {
                  const previous = resolvedProvider(f, s)?.Preset;
                  s.ProviderId = (e.currentTarget as HTMLSelectElement).value;
                  onFeatureProviderChange(f, previous);
                }}
              >
                <option value="">{t("Api.UsePrimary", providerName(followId))}</option>
                {#each others as v (v.provider.Id)}<option value={v.provider.Id}>{providerName(v.provider.Id)}</option>{/each}
                {#if s.ProviderId && !compatible.some((v) => v.provider.Id === s.ProviderId)}
                  <option value={s.ProviderId}>{providerName(s.ProviderId)}</option>
                {/if}
              </select>
            </label>
            {#if methods}
              <label class="field">
                <span>{t("Api.AsrMethod")}</span>
                <select value={streaming ? "stream" : "segment"} onchange={(e) => setAsrMethod(s, (e.currentTarget as HTMLSelectElement).value)}>
                  <option value="stream">{t("Api.AsrMethod.Stream")}</option>
                  <option value="segment">{t("Api.AsrMethod.Segment")}</option>
                </select>
              </label>
            {/if}
            {#if (f === "asr" && !streaming) || f === "tts" || f === "speech-translation"}
              <label class="field">
                <span>{t("Api.Protocol")}</span>
                <select value={proto} onchange={(e) => (s.Protocol = (e.currentTarget as HTMLSelectElement).value)}>
                  {#each protocolsFor(f, s) as p (p)}<option value={p}>{t(`Api.Protocol.${p}`)}</option>{/each}
                </select>
              </label>
            {/if}
            <label class="field">
              <span>{t("Api.Model")}</span>
              {#if needsModel(f, s)}
                <input bind:value={s.Model} list={`models-${f}`} placeholder={fp?.model ?? ""} />
                <datalist id={`models-${f}`}>
                  {#each fp?.models ?? [] as m (m)}<option value={m}></option>{/each}
                </datalist>
              {:else}
                <span class="small muted">{t("Api.NoModelNeeded")}</span>
              {/if}
            </label>
            {#if f === "tts" || (f === "speech-translation" && (proto === "qwen-livetranslate" || proto === "azure-speech-translation"))}
              <label class="field">
                <span>{t("Api.Voice")}</span>
                <input bind:value={s.Voice} list={`voices-${f}`} placeholder={fp?.voice || (proto === "azure-speech-translation" ? t("Api.AzureVoiceAuto") : "")} />
                <datalist id={`voices-${f}`}>
                  {#each fp?.voices ?? [] as v (v)}<option value={v}></option>{/each}
                </datalist>
              </label>
            {/if}
            {#if f === "asr" && !streaming}
              <label class="field"><span>{t("Api.MaxConcurrency")}</span><input type="number" min="1" max="8" bind:value={s.MaxConcurrency} /></label>
            {/if}
          </div>
          {#if compatible.length === 0}<span class="small warnc">{t("Api.NoCompatibleProvider")}</span>
          {:else if !fp}<span class="small warnc">{t("Api.Unsupported")}</span>{/if}
          {#if f === "asr" && proto === "azure-short-audio" && (app.settings?.RecognitionLanguage ?? "auto") === "auto"}<span class="small warnc">{t("Api.AzureShortAudioAuto")}</span>{/if}
          {#if streaming}<span class="small muted">{t("Api.AsrStreamingHint", methods?.segment.model ?? "")}</span>{/if}
          {#if f === "asr" && !supportsHints(proto)}<span class="small muted">{t("Api.HintsUnsupported")}</span>{/if}
          {#if f === "translation"}<span class="small muted">{t("Api.TranslationTarget", langName(uiTarget(app.settings?.UiLanguage ?? "zh-CN")))}</span>{/if}
          {#if f === "speech-translation" && proto === "pipeline"}<span class="small muted">{t("Api.VoicePipelineHint")}</span>{/if}
          {#if f === "speech-translation" && proto === "qwen-livetranslate"}<span class="small muted">{t("Api.VoiceLiveHint")}</span>{/if}
          {#if f === "speech-translation" && proto === "azure-speech-translation"}<span class="small muted">{t("Api.VoiceAzureHint")}</span>{/if}
          {#if featureStatus[f]}<span class="small {statusClass(featureStatus[f])}">{featureStatus[f].text}</span>{/if}
        </div>
      {/each}

      <div class="row">
        {#if featuresStatus}<span class="small {statusClass(featuresStatus)}">{featuresStatus.text}</span>{/if}
        <span class="spacer"></span>
        <button class="primary" disabled={busy} onclick={() => saveFeatures()}>{t("Api.SaveFeatures")}</button>
      </div>
    </section>
  {/if}
{/if}

<style>
  .form {
    padding: 16px 18px;
    display: grid;
    gap: 12px;
    max-width: 860px;
    margin-bottom: 14px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .head h2 {
    margin: 0;
    font-size: 15px;
  }
  .provider,
  .feature,
  .editor {
    padding: 10px 12px;
    display: grid;
    gap: 8px;
    box-shadow: none;
    background: var(--surface-2);
  }
  .row {
    flex-wrap: wrap;
  }
  .url {
    word-break: break-all;
  }
  .grid2 {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }
  .grid3 {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    gap: 10px;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .bad {
    color: var(--danger);
  }
  .warnc {
    color: var(--warn);
  }
  .okc {
    color: var(--ok, var(--accent));
  }
</style>
