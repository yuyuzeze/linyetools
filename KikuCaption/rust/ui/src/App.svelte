<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { convertFileSrc } from "@tauri-apps/api/core";
  import { onMount } from "svelte";
  import { translate, type Lang } from "./i18n";

  type Page = "home" | "environment" | "audio" | "settings" | "dictionary";
  const view = new URLSearchParams(location.search).get("view");

  let lang = $state<Lang>("zh-CN");
  let page = $state<Page>("home");
  let version = $state("");
  let session = $state("Idle");
  let caption = $state("");
  let partial = $state(false);
  let message = $state("");
  let settings = $state<any>({});
  let checks = $state<Array<Record<string, unknown>>>([]);
  let models = $state<Array<Record<string, unknown>>>([]);
  let devices = $state<{ output?: { name: string }; inputs: Array<{ id: string; name: string }>; windows: Array<{ title: string }> }>({ inputs: [], windows: [] });
  let level = $state(0);
  let dictionaries = $state<any[]>([]);
  let dictName = $state("");
  let dictPrompt = $state("");
  let dictWords = $state("");
  let apiKey = $state("");
  let keySet = $state(false);
  let playback = $state("");

  const t = (key: Parameters<typeof translate>[1]) => translate(lang, key);

  function applyLang(value: string) {
    lang = value === "en-US" || value === "ja-JP" ? value : "zh-CN";
    document.documentElement.lang = lang;
  }

  async function refresh() {
    version = await invoke<string>("app_version");
    settings = await invoke("get_settings");
    applyLang(String(settings.UiLanguage ?? "zh-CN"));
    session = await invoke<string>("session_state");
    keySet = await invoke<boolean>("key_status");
    models = await invoke("model_status");
  }

  onMount(() => {
    const stops = [
      listen<string>("session", (e) => (session = e.payload)),
      listen<{ kind: string; text: string }>("caption", (e) => {
        caption = e.payload.text;
        partial = e.payload.kind === "partial";
      }),
      listen<string>("session-fault", (e) => (message = e.payload)),
      listen<string>("playback", (e) => (playback = convertFileSrc(e.payload))),
      listen("model-progress", () => {}),
    ];
    if (view !== "overlay" && view !== "playback") refresh().catch((e) => (message = String(e)));
    return () => stops.forEach((p) => p.then((stop) => stop()));
  });

  async function open(next: Page) {
    page = next;
    message = "";
    if (next === "environment") {
      const report = await invoke<{ checks: Array<Record<string, unknown>> }>("environment");
      checks = report.checks;
      models = await invoke("model_status");
    }
    if (next === "audio") devices = await invoke("audio_devices");
    if (next === "dictionary") dictionaries = await invoke("list_dictionaries", { language: settings.RecognitionLanguage ?? "ja" });
  }

  async function startMeeting() {
    message = "";
    const report = await invoke<{ hasBlocking?: boolean; checks?: Array<{ name: string; severity: string; detail: string }> }>("meeting_start");
    if (report.checks?.some((c) => c.severity === "Block")) message = report.checks.filter((c) => c.severity === "Block").map((c) => c.detail).join(" ");
    session = await invoke("session_state");
  }

  async function saveSettings() {
    await invoke("save_settings", { settings });
    applyLang(String(settings.UiLanguage ?? lang));
    message = t("Settings.Save");
  }
</script>

{#if view === "overlay"}
  <div class="overlay" class:partial>
    {caption || "KikuCaption"}
  </div>
{:else if view === "playback"}
  <main class="playback">
    {#if playback}
      <!-- Meeting captions are the overlay, not a text track on this file. -->
      <!-- svelte-ignore a11y_media_has_caption -->
      <video src={playback} controls></video>
    {:else}
      <p>{t("Playback.Open")}</p>
    {/if}
  </main>
{:else}
  <div class="shell">
    <nav>
      <strong>KikuCaption</strong>
      <button class:on={page === "home"} onclick={() => open("home")}>{t("Nav.Home")}</button>
      <button class:on={page === "environment"} onclick={() => open("environment")}>{t("Nav.Environment")}</button>
      <button class:on={page === "audio"} onclick={() => open("audio")}>{t("Nav.Audio")}</button>
      <button class:on={page === "dictionary"} onclick={() => open("dictionary")}>{t("Nav.Dictionary")}</button>
      <button class:on={page === "settings"} onclick={() => open("settings")}>{t("Nav.Settings")}</button>
      <span class="ver">{version}</span>
    </nav>
    <section>
      {#if page === "home"}
        <h1>{t("Session.State." + session.split(" ")[0] as "Session.State.Idle")}</h1>
        <p class="caption" class:partial>{caption}</p>
        <div class="row">
          <label>{t("Home.Language")}
            <select bind:value={settings.RecognitionLanguage}>
              <option value="ja">ja</option>
              <option value="zh">zh</option>
            </select>
          </label>
          <label><input type="checkbox" bind:checked={settings.TranslationEnabled} /> {t("Home.Translation")}</label>
          <button onclick={startMeeting}>{t("Home.Start")}</button>
          <button onclick={() => invoke("meeting_stop")}>{t("Home.Stop")}</button>
          <button onclick={() => invoke("show_overlay", { clickThrough: !!settings.ClickThrough })}>{t("Home.Overlay")}</button>
          <button onclick={() => invoke("summary_generate", { meetingType: "single", language: "zh", versioned: true })}>{t("Summary.Generate")}</button>
          <button onclick={() => invoke("correct_meeting")}>{t("Correction.Run")}</button>
        </div>
      {:else if page === "environment"}
        <h1>{t("Env.Title")}</h1>
        <button onclick={() => open("environment")}>{t("Env.Recheck")}</button>
        <ul>
          {#each checks as check}
            <li><b>{check.name}</b> {check.status} {check.resolvedPath ?? ""}</li>
          {/each}
        </ul>
        <h2>{t("Models.Title")}</h2>
        {#each models as model, i}
          <p>
            {i === 0 ? t("Models.Small") : t("Models.Medium")}
            — {model.installed ? "OK" : "—"} {model.sizeBytes ?? 0}
            <button onclick={() => invoke("download_model", { which: i === 0 ? "small" : "medium" })}>{t("Models.Download")}</button>
          </p>
        {/each}
        <button onclick={() => invoke("cancel_download")}>{t("Models.Cancel")}</button>
      {:else if page === "audio"}
        <h1>{t("Audio.Title")}</h1>
        <p>{t("Audio.Output")}: {devices.output?.name ?? "—"}</p>
        <label>{t("Audio.Input")}
          <select onchange={(e) => invoke("meter_start", { deviceId: e.currentTarget.value })}>
            {#each devices.inputs as input}
              <option value={input.id}>{input.name}</option>
            {/each}
          </select>
        </label>
        <p>{t("Audio.Meter")}: <meter style="width: {Math.round(level * 100)}%"></meter></p>
        <button onclick={async () => (level = await invoke("meter_level"))}>{t("Audio.Meter")}</button>
        <h2>{t("Audio.Windows")}</h2>
        <ul>{#each devices.windows as win}<li>{win.title}</li>{/each}</ul>
      {:else if page === "dictionary"}
        <h1>{t("Dict.Title")}</h1>
        <label>{t("Dict.Name")} <input bind:value={dictName} /></label>
        <label>{t("Dict.Prompt")} <textarea bind:value={dictPrompt}></textarea></label>
        <label>{t("Dict.Hotwords")} <textarea bind:value={dictWords}></textarea></label>
        <button onclick={async () => {
          await invoke("save_dictionary", { profile: { name: dictName, languageCode: settings.RecognitionLanguage ?? "ja", initialPrompt: dictPrompt, hotwords: dictWords.split("\n").filter(Boolean), isBuiltIn: false } });
          dictionaries = await invoke("list_dictionaries", { language: settings.RecognitionLanguage ?? "ja" });
        }}>{t("Dict.Save")}</button>
        <ul>
          {#each dictionaries as dict}
            <li>
              {dict.name}
              <button onclick={() => invoke("activate_dictionary", { language: dict.languageCode, id: dict.id })}>{t("Dict.Use")}</button>
              {#if !dict.isBuiltIn}<button onclick={async () => { await invoke("delete_dictionary", { id: dict.id }); dictionaries = await invoke("list_dictionaries", { language: settings.RecognitionLanguage ?? "ja" }); }}>{t("Dict.Delete")}</button>{/if}
            </li>
          {/each}
        </ul>
      {:else}
        <h1>{t("Settings.Title")}</h1>
        <label>{t("General.UiLanguage")}
          <select bind:value={settings.UiLanguage}><option>zh-CN</option><option>en-US</option><option>ja-JP</option></select>
        </label>
        <label>{t("General.Recognition")}
          <select bind:value={settings.RecognitionLanguage}><option value="ja">ja</option><option value="zh">zh</option></select>
        </label>
        <label><input type="checkbox" bind:checked={settings.EnableSpeechRecognition} /> {t("General.Speech")}</label>
        <label><input type="checkbox" bind:checked={settings.TranslationEnabled} /> {t("General.Translation")}</label>
        <label><input type="checkbox" bind:checked={settings.ClickThrough} /> {t("General.ClickThrough")}</label>
        <label><input type="checkbox" bind:checked={settings.CloseToTray} /> {t("General.CloseToTray")}</label>
        <label>{t("General.Output")} <input bind:value={settings.OutputDirectory} /></label>
        <label>{t("General.Logs")} <input type="number" bind:value={settings.LogRetentionDays} /></label>
        <label>{t("Tr.Key")} <input type="password" bind:value={apiKey} placeholder={keySet ? "••••" : ""} /></label>
        <div class="row">
          <button onclick={saveSettings}>{t("Settings.Save")}</button>
          <button onclick={async () => { await invoke("save_api_key", { key: apiKey }); keySet = true; apiKey = ""; }}>{t("Tr.SaveKey")}</button>
          <button onclick={async () => { await invoke("clear_api_key"); keySet = false; }}>{t("Tr.ClearKey")}</button>
        </div>
      {/if}
      {#if message}<p class="message">{message}</p>{/if}
    </section>
  </div>
{/if}

<style>
  :global(body) { margin: 0; font: 15px/1.45 "Segoe UI", "Yu Gothic UI", "Microsoft YaHei UI", sans-serif; color: #1c1915; background: #f6f3ee; }
  .shell { display: grid; grid-template-columns: 180px 1fr; min-height: 100vh; }
  nav { display: flex; flex-direction: column; gap: 6px; padding: 16px; background: #243126; color: #f6f3ee; }
  nav button { text-align: left; background: transparent; color: inherit; border: 0; padding: 8px; border-radius: 8px; cursor: pointer; }
  nav button.on { background: #3e5c45; }
  .ver { margin-top: auto; opacity: 0.7; font-size: 12px; }
  section { padding: 24px 28px; }
  h1 { font-weight: 600; margin: 0 0 12px; }
  .row, label { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; margin: 8px 0; }
  button { background: #243126; color: #fff; border: 0; border-radius: 8px; padding: 8px 12px; cursor: pointer; }
  input, select, textarea { border: 1px solid #d9d3c8; border-radius: 8px; padding: 6px 8px; background: #fff; }
  textarea { min-width: 320px; min-height: 72px; }
  .caption { font-size: 28px; min-height: 2.2em; }
  .partial { opacity: 0.55; }
  .overlay { min-height: 100vh; display: grid; place-items: center; padding: 16px 28px; color: #f5f5f5; background: rgba(20, 24, 20, 0.72); font-size: 28px; text-align: center; }
  .playback, video { width: 100%; height: 100vh; background: #111; }
  meter { display: inline-block; height: 10px; background: #3e5c45; }
  ul { padding-left: 18px; }
  .message { color: #8a3b12; }
</style>
