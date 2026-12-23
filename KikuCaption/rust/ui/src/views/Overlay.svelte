<script lang="ts">
  // Floating subtitle window: transparent, frameless, optionally click-through.
  import { getCurrentWindow } from "@tauri-apps/api/window";

  type ResizeDirection = "East" | "North" | "NorthEast" | "NorthWest" | "South" | "SouthEast" | "SouthWest" | "West";
  import { onMount } from "svelte";
  import { api, on, type Settings } from "../api";
  import SpeakerBadge from "../components/SpeakerBadge.svelte";
  import { setLang, t } from "../i18n.svelte";
  import { speakerName } from "../speaker";

  interface Line {
    id: string;
    text: string;
    translation: string | null;
    speaker: string | null;
  }

  let settings = $state<Settings | null>(null);
  let lines = $state<Line[]>([]);
  let partial = $state("");
  let partialActive = $state(false);
  let partialSpeaker = $state<string | null>(null);
  let hovering = $state(false);
  let meetingId = $state<string | null>(null);
  let speakerNames = $state<Record<string, string>>({});

  const maxLines = $derived(Math.max(1, settings?.SubtitleMaxLines ?? 3));
  const visible = $derived(lines.slice(-maxLines));

  function apply(s: Settings) {
    settings = s;
    setLang(s.UiLanguage);
  }

  async function loadNames(id: string) {
    try {
      const names = await api.speakerNames(id);
      if (meetingId === id) speakerNames = names;
    } catch {
      if (meetingId === id) speakerNames = {};
    }
  }

  onMount(() => {
    api.settings().then(apply).catch(() => {});
    api.bootstrap().then((b) => {
      if (!b.live) return;
      meetingId = b.live.id;
      void loadNames(b.live.id);
    }).catch(() => {});
    const stops = [
      on("settings-changed", apply),
      on("meeting", (m) => {
        if (m.isLive) {
          meetingId = m.id;
          lines = [];
          partial = "";
          partialActive = false;
          partialSpeaker = null;
          speakerNames = {};
          void loadNames(m.id);
        }
      }),
      on("speaker-names-changed", (id) => {
        if (meetingId === id) void loadNames(id);
      }),
      on("segment-changed", (c) => {
        if (meetingId !== c.sessionId) return;
        if (c.deleted) lines = lines.filter((l) => l.id !== c.segmentId);
        else {
          const line = lines.find((l) => l.id === c.segmentId);
          if (line) line.speaker = c.speaker;
        }
      }),
      on("caption", (c) => {
        if (c.kind === "partial") {
          partial = c.text;
          partialActive = true;
          partialSpeaker = c.speaker ?? null;
          return;
        }
        partial = "";
        partialActive = false;
        partialSpeaker = null;
        if (!c.text.trim() || !c.segmentId) return;
        if (c.kind === "extend") {
          const line = lines.find((l) => l.id === c.segmentId);
          if (line) line.text = c.text;
          return;
        }
        lines.push({ id: c.segmentId, text: c.text, translation: null, speaker: c.speaker ?? null });
        // Keep a little history beyond what is shown so late translations still find their line.
        if (lines.length > 20) lines = lines.slice(-20);
      }),
      on("translation", (e) => {
        if (!e.translation) return;
        const line = lines.find((l) => l.id === e.segmentId);
        if (line) line.translation = e.translation;
      }),
    ];
    return () => stops.forEach((stop) => stop());
  });

  // Must run in the mousedown handler itself. A Tauri command round-trip drops the Windows
  // drag gesture, so the window never moves.
  function drag(e: MouseEvent) {
    if (e.button !== 0 || (e.target as HTMLElement).closest("button, .resize")) return;
    getCurrentWindow().startDragging().catch(() => {});
  }

  function resize(direction: ResizeDirection) {
    return (e: MouseEvent) => {
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();
      getCurrentWindow().startResizeDragging(direction).catch(() => {});
    };
  }
</script>

<svelte:head>
  <style>
    :root,
    body {
      background: transparent !important;
    }
  </style>
</svelte:head>

{#if settings}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="overlay"
    class:hover={hovering}
    style="--bg: rgba(18, 20, 18, {settings.SubtitleOpacity}); font-family: {settings.SubtitleFontFamily}; font-size: {settings.SubtitleFontSize}px"
    onmousedown={drag}
    onmouseenter={() => (hovering = true)}
    onmouseleave={() => (hovering = false)}
  >
    <!-- Frameless windows have no native resize border; these edges call startResizeDragging. -->
    <div class="resize n" onmousedown={resize("North")}></div>
    <div class="resize s" onmousedown={resize("South")}></div>
    <div class="resize e" onmousedown={resize("East")}></div>
    <div class="resize w" onmousedown={resize("West")}></div>
    <div class="resize ne" onmousedown={resize("NorthEast")}></div>
    <div class="resize nw" onmousedown={resize("NorthWest")}></div>
    <div class="resize se" onmousedown={resize("SouthEast")}></div>
    <div class="resize sw" onmousedown={resize("SouthWest")}></div>
    <div class="bar">
      <span class="grip" title={t("Overlay.Drag")}>⋮⋮</span>
      <button class="close" title={t("Overlay.Close")} onclick={() => api.hideOverlay()}>✕</button>
    </div>
    <div class="lines">
      {#if visible.length === 0 && !partialActive}
        <p class="empty">{t("Overlay.Empty")}</p>
      {/if}
      {#each visible as line (line.id)}
        <div class="line">
          {#if settings.SubtitleShowOriginal}
            <p style="color: {settings.SubtitleOriginalColor}"><SpeakerBadge speaker={line.speaker} name={speakerName(line.speaker, speakerNames)} />{line.text}</p>
          {/if}
          {#if settings.SubtitleShowTranslation && line.translation}
            <p class="tr" style="color: {settings.SubtitleTranslationColor}">{line.translation}</p>
          {/if}
        </div>
      {/each}
      {#if partialActive && settings.SubtitleShowOriginal}
        {#if partial}
          <p style="color: {settings.SubtitleOriginalColor}; opacity: {settings.SubtitlePartialOpacity}"><SpeakerBadge speaker={partialSpeaker} name={speakerName(partialSpeaker, speakerNames)} />{partial}</p>
        {:else}
          <p class="activity">{t("Timeline.Transcribing")}</p>
        {/if}
      {/if}
    </div>
  </div>
{/if}

<style>
  .overlay {
    position: fixed;
    inset: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg);
    border-radius: 12px;
    overflow: hidden;
    user-select: none;
    cursor: move;
  }
  .resize {
    position: absolute;
    z-index: 3;
  }
  .n { top: 0; left: 10px; right: 10px; height: 6px; cursor: ns-resize; }
  .s { bottom: 0; left: 10px; right: 10px; height: 6px; cursor: ns-resize; }
  .e { top: 10px; right: 0; bottom: 10px; width: 6px; cursor: ew-resize; }
  .w { top: 10px; left: 0; bottom: 10px; width: 6px; cursor: ew-resize; }
  .ne { top: 0; right: 0; width: 12px; height: 12px; cursor: nesw-resize; }
  .nw { top: 0; left: 0; width: 12px; height: 12px; cursor: nwse-resize; }
  .se { bottom: 0; right: 0; width: 12px; height: 12px; cursor: nwse-resize; }
  .sw { bottom: 0; left: 0; width: 12px; height: 12px; cursor: nesw-resize; }
  .bar {
    position: absolute;
    top: 4px;
    right: 6px;
    left: 6px;
    display: flex;
    justify-content: space-between;
    opacity: 0;
    transition: opacity 0.15s;
    font-size: 13px;
  }
  .overlay.hover .bar {
    opacity: 1;
  }
  .grip {
    color: rgba(255, 255, 255, 0.6);
    letter-spacing: -2px;
  }
  .close {
    border: 0;
    background: rgba(255, 255, 255, 0.15);
    color: #fff;
    border-radius: 6px;
    padding: 0 8px;
    cursor: pointer;
  }
  .close:hover {
    background: rgba(255, 80, 80, 0.7);
  }
  .lines {
    flex: 1;
    display: flex;
    flex-direction: column;
    justify-content: flex-end;
    gap: 4px;
    padding: 14px 20px 12px;
    text-align: center;
    line-height: 1.3;
    overflow: hidden;
  }
  p {
    margin: 0;
    text-shadow: 0 1px 3px rgba(0, 0, 0, 0.8);
    overflow-wrap: anywhere;
  }
  .tr {
    font-size: 0.82em;
  }
  .empty {
    color: rgba(255, 255, 255, 0.5);
    font-size: 0.6em;
  }
  .activity {
    color: rgba(255, 255, 255, 0.55);
    font-style: italic;
    font-size: 0.85em;
  }
</style>
