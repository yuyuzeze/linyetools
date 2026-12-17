<script lang="ts">
  import { onMount } from "svelte";
  import { api, errorText } from "../api";
  import { t } from "../i18n.svelte";
  import { app, connect } from "../store.svelte";
  import Home from "../pages/Home.svelte";
  import SearchOverlay from "../components/SearchOverlay.svelte";
  import Environment from "../pages/Environment.svelte";
  import Audio from "../pages/Audio.svelte";
  import Dictionary from "../pages/Dictionary.svelte";
  import Settings from "../pages/Settings.svelte";
  import MinutesPrivacy from "../components/MinutesPrivacy.svelte";

  type Page = "home" | "environment" | "audio" | "dictionary" | "settings";
  const pages: Array<{ id: Page; key: string }> = [
    { id: "home", key: "Nav.Home" },
    { id: "audio", key: "Nav.Audio" },
    { id: "dictionary", key: "Nav.Dictionary" },
    { id: "settings", key: "Nav.Settings" },
    { id: "environment", key: "Nav.Environment" },
  ];

  let page = $state<Page>("home");
  let ready = $state(false);
  let loadError = $state("");
  /** Worst environment status from the last check (shown as a dot in the nav). */
  let health = $state<string>("");

  function onSearchKey(e: KeyboardEvent) {
    if (e.repeat || e.altKey || e.shiftKey || e.metaKey || !e.ctrlKey || e.key.toLowerCase() !== "f") return;
    e.preventDefault();
    e.stopPropagation();
    app.openSearch();
  }

  onMount(() => {
    const disconnect = connect();
    window.addEventListener("keydown", onSearchKey, true);
    app
      .load()
      .then(() => (ready = true))
      .catch((e) => (loadError = errorText(e)));
    // A quiet background check so the nav can show the environment status.
    api
      .environment()
      .then((r) => (health = r.overall))
      .catch(() => {});
    return () => {
      window.removeEventListener("keydown", onSearchKey, true);
      disconnect();
    };
  });
</script>

<div class="shell">
  <nav>
    <div class="brand">
      <span class="logo" aria-hidden="true">聴</span>
      <strong>KikuCaption</strong>
    </div>
    {#each pages as p}
      <button class="nav" class:on={page === p.id} onclick={() => (page = p.id)}>
        {t(p.key)}
        {#if p.id === "environment" && health && health !== "Ok"}
          <span class="dot" class:bad={health === "Missing" || health === "Error"} title={t("Env.Overall." + health)}></span>
        {/if}
        {#if p.id === "home" && app.running}
          <span class="dot live" title={t("Home.LiveBadge")}></span>
        {/if}
      </button>
    {/each}
    <span class="spacer"></span>
    <span class="ver">v{app.version}</span>
  </nav>

  <main>
    {#if loadError}
      <div class="page"><p class="notice bad">{t("Common.Error", loadError)}</p></div>
    {:else if !ready}
      <div class="page"><p class="muted">{t("Common.Loading")}</p></div>
    {:else if page === "home"}
      <Home />
    {:else if page === "environment"}
      <Environment onhealth={(h) => (health = h)} />
    {:else if page === "audio"}
      <Audio />
    {:else if page === "dictionary"}
      <Dictionary />
    {:else}
      <Settings />
    {/if}
  </main>

  {#if app.toast}
    <div class="toast notice {app.toast.kind}" role="status">{app.toast.text}</div>
  {/if}
</div>

<MinutesPrivacy />

{#if app.searchOpen}
  <SearchOverlay onopen={() => (page = "home")} />
{/if}

<style>
  .shell {
    display: grid;
    grid-template-columns: 188px 1fr;
    height: 100vh;
    overflow: hidden;
  }
  nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 16px 12px;
    background: var(--nav);
    color: var(--nav-ink);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 2px 8px 16px;
    font-size: 15px;
  }
  .logo {
    display: grid;
    place-items: center;
    width: 26px;
    height: 26px;
    border-radius: 7px;
    background: #e9eee9;
    color: var(--nav);
    font-weight: 700;
    font-size: 15px;
  }
  .nav {
    display: flex;
    align-items: center;
    gap: 8px;
    text-align: left;
    border: 0;
    background: transparent;
    color: inherit;
    padding: 8px 10px;
    border-radius: 8px;
  }
  .nav:hover:not(:disabled) {
    background: rgba(255, 255, 255, 0.07);
    border: 0;
  }
  .nav.on {
    background: var(--nav-on);
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: #e3a535;
    margin-left: auto;
  }
  .dot.bad,
  .dot.live {
    background: #e4664a;
  }
  .ver {
    font-size: 12px;
    opacity: 0.6;
    padding: 0 10px;
  }
  .spacer {
    flex: 1;
  }
  main {
    overflow: auto;
    min-width: 0;
  }
  .toast {
    position: fixed;
    right: 20px;
    bottom: 20px;
    max-width: 480px;
    box-shadow: var(--shadow);
    z-index: 60;
  }
</style>
